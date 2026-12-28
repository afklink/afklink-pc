//! When a person was last at the PC, told apart from this agent's own input.
//!
//! `GetLastInputInfo` says when the PC last had input and nothing of what it was: no key is read. It
//! works in front of a window run as administrator too, where Raw Input and hooks see nothing. Our own
//! input is taken out by stamps: every place that sends it (`SendInput`, a report written to the input
//! driver) holds a [`Sending`] for the call, stamped before and after, mouse and keys apart. The
//! driver's keyboard report also says whether a key is held: Windows repeats a held one by itself. While
//! a key of ours is held or repeated the input time tells nothing, so the pointer does: it moved, and
//! not by a move of ours. Two such signs within half a second are a person ([`PERSON_WITHIN_MS`]).
//!
//! One thread, `person-watch`, looks while somebody holds a [`Share`], and sleeps without one. Whatever
//! is not known reads as a person at the PC now ([`PersonWatch::absent_for`]). The stamps are atomics on
//! the input path: no lock, no allocation, no log. Times are `GetTickCount`'s, the clock
//! `GetLastInputInfo` answers in; it wraps every 49.7 days, so they are compared by age.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use crate::sync::lock;

const LOOK_EVERY: Duration = Duration::from_millis(30);
/// An answer older than this is none: the thread did not start, died or hangs. Not shorter: a busy
/// PC keeps a live thread from running for over a second.
const ANSWERS_WITHIN: Duration = Duration::from_secs(5);
/// A longer time between two looks is said in the log.
const GAP_SAID: Duration = Duration::from_secs(1);
/// An input time this much past our last send is not that send's.
const OWN_SLACK_MS: u32 = 50;
/// The pointer shows a move of ours at most this long after its stamp.
const MOVE_SLACK_MS: u32 = 20;
/// Two signs of a hand within this are a person: a moving hand gives one every look, a key tap two
/// within some 100 ms. The game helper, a process of its own, sends a key with no stamp, and two of
/// them 0.65 to 1 s apart when the front window changes: those are nobody.
const PERSON_WITHIN_MS: u32 = 500;
/// A person seen after at least this long without one is said in the log.
const SAID_AFTER: Duration = Duration::from_secs(10);
/// Set in a stamp once there is one: a tick may itself be 0.
const STAMPED: u64 = 1 << 32;

/// What a send of ours is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Mouse,
    Keys,
}

/// What this process has sent.
struct OwnInput {
    mouse: AtomicU64,
    keys: AtomicU64,
    key_held: AtomicBool,
}

static OWN: OwnInput = OwnInput::new();

/// [`OwnInput`] as read at one moment: the ticks of the last stamps.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Stamps {
    mouse: Option<u32>,
    keys: Option<u32>,
    /// The driver's last keyboard report holds a key.
    key_held: bool,
}

impl OwnInput {
    const fn new() -> Self {
        Self {
            mouse: AtomicU64::new(0),
            keys: AtomicU64::new(0),
            key_held: AtomicBool::new(false),
        }
    }

    fn stamp(&self, kind: Kind, tick: u32) {
        let cell = match kind {
            Kind::Mouse => &self.mouse,
            Kind::Keys => &self.keys,
        };
        cell.store(STAMPED | u64::from(tick), Ordering::SeqCst);
    }

    fn sending(&self, kind: Kind, held: Option<bool>, tick: fn() -> u32) -> Sending<'_> {
        self.stamp(kind, tick());
        if held == Some(true) {
            self.key_held.store(true, Ordering::SeqCst);
        }
        Sending {
            own: self,
            kind,
            held,
            tick,
        }
    }

    /// The hold first, the stamps after it: a release stamps before it lets go of the hold, so a
    /// reader that finds no hold finds the release's stamp.
    fn read(&self) -> Stamps {
        let key_held = self.key_held.load(Ordering::SeqCst);
        let at = |cell: &AtomicU64| {
            let v = cell.load(Ordering::SeqCst);
            (v & STAMPED != 0).then_some(v as u32)
        };
        Stamps {
            mouse: at(&self.mouse),
            keys: at(&self.keys),
            key_held,
        }
    }
}

/// Input being sent: stamped when made and when dropped.
#[must_use = "held for the send: its drop stamps the time after it"]
pub struct Sending<'a> {
    own: &'a OwnInput,
    kind: Kind,
    held: Option<bool>,
    tick: fn() -> u32,
}

impl Drop for Sending<'_> {
    fn drop(&mut self) {
        self.own.stamp(self.kind, (self.tick)());
        if let Some(held) = self.held {
            self.own.key_held.store(held, Ordering::SeqCst);
        }
    }
}

/// A send of `kind` begins: hold the answer until it returns. `held`: whether the driver's keyboard
/// report being sent holds a key; `None` for anything else.
pub fn sending(kind: Kind, held: Option<bool>) -> Sending<'static> {
    OWN.sending(kind, held, tick)
}

/// `GetTickCount`; always 0 off Windows, where nothing is sent.
fn tick() -> u32 {
    #[cfg(windows)]
    // SAFETY: a plain call with no arguments.
    unsafe {
        windows::Win32::System::SystemInformation::GetTickCount()
    }
    #[cfg(not(windows))]
    0
}

/// What the PC's input looks like now.
#[derive(Debug, Clone, Copy, Default)]
struct Look {
    /// `GetLastInputInfo`; `None` when Windows would not say.
    input: Option<u32>,
    pointer: Option<(i32, i32)>,
    own: Stamps,
    /// `GetTickCount`.
    tick: u32,
}

impl Look {
    /// This PC's. In this order, so that a send racing the look is taken for ours: the last input
    /// and the pointer, then the stamps, then the clock.
    fn of_this_pc() -> Self {
        let (input, pointer) = input_and_pointer();
        Self {
            input,
            pointer,
            own: OWN.read(),
            tick: tick(),
        }
    }

    fn age(&self, tick: u32) -> u32 {
        self.tick.wrapping_sub(tick)
    }

    /// Whether we sent at `stamp`, and at most `ms` ago.
    fn sent(&self, stamp: Option<u32>, ms: u32) -> bool {
        stamp.is_some_and(|t| self.age(t) <= ms)
    }

    /// The last input's tick, unless it is ours: sent by us, or a held key of ours repeated.
    fn foreign(&self) -> Option<u32> {
        let input = self.input?;
        let near = self.age(input).saturating_add(OWN_SLACK_MS);
        let own = &self.own;
        let ours = own.key_held || self.sent(own.mouse, near) || self.sent(own.keys, near);
        (!ours).then_some(input)
    }
}

#[cfg(windows)]
fn input_and_pointer() -> (Option<u32>, Option<(i32, i32)>) {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
    let mut last = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    let mut at = POINT::default();
    // SAFETY: a sized structure and a point for the calls to fill.
    let (input, pointer) = unsafe { (GetLastInputInfo(&mut last), GetCursorPos(&mut at)) };
    (
        input.as_bool().then_some(last.dwTime),
        pointer.is_ok().then_some((at.x, at.y)),
    )
}

#[cfg(not(windows))]
fn input_and_pointer() -> (Option<u32>, Option<(i32, i32)>) {
    (None, None)
}

/// Finds a person at the PC among this agent's own input.
#[derive(Debug)]
struct Hand {
    /// When a person was last at the PC.
    person_at: Instant,
    /// When Windows last said when the last input was.
    known_at: Instant,
    last: Look,
    /// The tick of the last sign of a hand.
    sign: Option<u32>,
}

impl Hand {
    /// The PC's last input is the first word on when a person was there; if it is ours, or not
    /// known, a person is taken to be there now.
    fn begin(look: Look, now: Instant) -> Self {
        let idle_ms = look.foreign().map_or(0, |at| look.age(at));
        Self {
            person_at: now
                .checked_sub(Duration::from_millis(idle_ms.into()))
                .unwrap_or(now),
            known_at: now,
            last: look,
            sign: None,
        }
    }

    /// What this look adds: `Some` names the sign that made it a person.
    fn look(&mut self, look: Look, now: Instant) -> Option<&'static str> {
        let last = std::mem::replace(&mut self.last, look);
        if look.pointer.is_none() {
            self.last.pointer = last.pointer;
        }
        if look.input.is_none() {
            self.person_at = now;
            return Some("Windows does not say when the last input was");
        }
        let known_at = std::mem::replace(&mut self.known_at, now);
        if now.saturating_duration_since(known_at) > ANSWERS_WITHIN {
            // What happened meanwhile is not known: afresh, from a person here now.
            self.person_at = now;
            self.sign = None;
            return Some("nothing was known for a while");
        }
        let (tick, by) = match look.foreign().filter(|_| look.input != last.input) {
            Some(input) => (input, "an input that is not ours"),
            None => {
                // The input time is a key's of ours, held or repeated: the pointer still tells.
                let since_last = look.age(last.tick);
                let own = &look.own;
                let keys =
                    own.key_held || look.sent(own.keys, since_last.saturating_add(OWN_SLACK_MS));
                let moved = matches!((last.pointer, look.pointer), (Some(a), Some(b)) if a != b);
                if !(keys && moved)
                    || look.sent(own.mouse, since_last.saturating_add(MOVE_SLACK_MS))
                {
                    return None;
                }
                (look.tick, "the pointer moved with no move of ours")
            }
        };
        let before = self.sign.replace(tick);
        let person = before.is_some_and(|b| b != tick && tick.wrapping_sub(b) <= PERSON_WITHIN_MS);
        if person {
            self.person_at = now;
        }
        person.then_some(by)
    }
}

#[derive(Default)]
struct State {
    shares: usize,
    /// While somebody holds a share.
    hand: Option<Hand>,
}

/// The watch for a person at the PC. Its lock is a leaf, never held over a call to Windows.
pub struct PersonWatch {
    look: fn() -> Look,
    state: Mutex<State>,
    news: Condvar,
}

/// The process's watch, its thread started at the first call.
pub fn process() -> &'static Arc<PersonWatch> {
    static PROCESS: OnceLock<Arc<PersonWatch>> = OnceLock::new();
    PROCESS.get_or_init(|| {
        let watch = PersonWatch::new(Look::of_this_pc);
        let runs = Arc::clone(&watch);
        let spawned = std::thread::Builder::new()
            .name("person-watch".into())
            .spawn(move || runs.run());
        if let Err(e) = spawned {
            tracing::warn!("person watch: the thread did not start ({e}): a person reads as here");
        }
        watch
    })
}

impl PersonWatch {
    fn new(look: fn() -> Look) -> Arc<Self> {
        Arc::new(Self {
            look,
            state: Mutex::default(),
            news: Condvar::new(),
        })
    }

    /// Have the PC watched until the answer is dropped. The first share's look is made here, so
    /// [`Self::absent_for`] answers from its return on.
    pub fn share(self: &Arc<Self>) -> Share {
        self.share_at(Instant::now())
    }

    fn share_at(self: &Arc<Self>, now: Instant) -> Share {
        let look = (self.look)();
        let shares = {
            let mut s = lock(&self.state);
            s.hand.get_or_insert_with(|| Hand::begin(look, now));
            s.shares += 1;
            s.shares
        };
        self.news.notify_one();
        let absent_ms = self.absent_for(now).as_millis();
        tracing::debug!(shares, absent_ms, "person watch: a share taken");
        Share(Arc::clone(self))
    }

    /// How long nobody has been at the PC. Zero, a person is there now, when it is not known: nobody
    /// holds a share, Windows does not say, or no look has said within [`ANSWERS_WITHIN`]. A short
    /// lock: cheap from anywhere.
    pub fn absent_for(&self, now: Instant) -> Duration {
        let since = |at| now.saturating_duration_since(at);
        match &lock(&self.state).hand {
            Some(h) if since(h.known_at) <= ANSWERS_WITHIN => since(h.person_at),
            _ => Duration::ZERO,
        }
    }

    fn run(&self) {
        loop {
            let idle = self
                .news
                .wait_while(lock(&self.state), |s| s.shares == 0)
                .unwrap_or_else(PoisonError::into_inner);
            drop(idle);
            self.look_once(Instant::now());
            std::thread::sleep(LOOK_EVERY);
        }
    }

    fn look_once(&self, now: Instant) {
        let look = (self.look)();
        let (away, by, gap) = {
            let mut s = lock(&self.state);
            let Some(hand) = s.hand.as_mut() else {
                return;
            };
            let away = now.saturating_duration_since(hand.person_at);
            let known_at = hand.known_at;
            let by = hand.look(look, now);
            // None while Windows does not say: `known_at` stands.
            (away, by, hand.known_at.saturating_duration_since(known_at))
        };
        if gap > GAP_SAID {
            let gap_ms = gap.as_millis();
            tracing::debug!(gap_ms, "person watch: no look for a while");
        }
        if let Some(by) = by.filter(|_| away >= SAID_AFTER) {
            let away_ms = away.as_millis();
            tracing::debug!(by, away_ms, "person watch: a person is at the PC again");
        }
    }
}

/// A holder's share of the watch, given back at its drop.
pub struct Share(Arc<PersonWatch>);

impl Drop for Share {
    fn drop(&mut self) {
        let shares = {
            let mut s = lock(&self.0.state);
            s.shares -= 1;
            if s.shares == 0 {
                s.hand = None;
            }
            s.shares
        };
        tracing::debug!(shares, "person watch: a share given back");
    }
}

#[cfg(test)]
impl PersonWatch {
    /// A watch with no thread, whose looks say nothing.
    pub(crate) fn unlooked() -> Arc<Self> {
        Self::new(Look::default)
    }

    /// A look at `now` found a person last at `person_at`.
    pub(crate) fn pretend(&self, person_at: Instant, now: Instant) {
        if let Some(hand) = &mut lock(&self.state).hand {
            hand.person_at = person_at;
            hand.known_at = now;
        }
    }

    pub(crate) fn shares(&self) -> usize {
        lock(&self.state).shares
    }
}

#[cfg(test)]
mod tests;
