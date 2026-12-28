//! The PC's display and sleep while someone watches, and the monitor blacked out while nobody is at
//! the PC (`docs/design/display-and-sleep.md` of the umbrella is the model).
//!
//! One thread, `display-power`, does everything about them ([`spawn`]). The rest of the agent only
//! tells it facts ([`DisplayPower`]'s methods: a short lock and a notify, never a wait for it), and
//! it decides by one pure function, [`decide`]. The Windows calls sit behind [`Pc`]; none is made
//! under a lock. With nobody watching, nothing black and «Не давать ПК засыпать» off, it sleeps
//! until told something.
//!
//! A session's share ([`WatchGuard`], held by the session) counts as watching from its peer's
//! connection, except while its page is hidden (`crate::bg_hold`), and is gone with the session on
//! any path. The monitor being black is a value too ([`Pc::darken`]): dropped — by a decision, or by
//! a panic of the thread — it gives the ordinary screen back.

use std::any::Any;
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::person_at_pc::{PersonWatch, Share};
use crate::sync::lock;

/// The display and sleep requests outlive the last look by this: as long as the server waits for a
/// hidden page.
const LINGER: Duration = Duration::from_secs(10 * 60);
/// Nobody at the PC for this long: the monitor may go black.
const ABSENT: Duration = Duration::from_secs(2 * 60);
/// A display still off this long after the wake is woken once more.
const WAKE_AGAIN: Duration = Duration::from_secs(3);
/// The secure-desktop watcher's last look stands for this long ([`Pc::ordinary_desktop`]), not only a
/// still's one second: a busy PC keeps the watcher from looking for longer than that, and silence is
/// no secure desktop to light the monitor for. Past this it hangs, and the monitor is lit.
pub const WATCHER_ANSWERS_WITHIN: Duration = Duration::from_secs(5);
/// The next look at the PC while the monitor is black or may go black.
const LOOK_EVERY: Duration = Duration::from_millis(50);
/// And while only the time or the power source can change the decision.
const RECHECK_EVERY: Duration = Duration::from_secs(30);

/// What Windows is asked to hold on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Keep {
    /// The display: its idle timer does not turn it off.
    Display,
    /// The PC: it does not go to sleep by itself.
    Awake,
}

/// The PC, as the thread uses it. Every call is short; an error says what failed.
pub trait Pc {
    /// The input is on the ordinary desktop; else why that is not so, or not known.
    fn ordinary_desktop(&mut self) -> Result<(), &'static str>;
    fn on_battery(&mut self) -> bool;
    /// Hold `kind` on from now, or let it go.
    fn hold(&mut self, kind: Keep, on: bool) -> Result<(), String>;
    /// Turn the display on, once.
    fn wake_display(&mut self) -> Result<(), String>;
    /// The monitor black until the answer is dropped; refused over a colour effect of someone else.
    fn darken(&mut self) -> Result<Box<dyn Any>, String>;
}

/// The display in a session's summary (`afklink_protocol::metrics::AgentSessionSummary`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SessionDisplay {
    /// Whether the display was off when the session connected; `None` while Windows has not said.
    pub off_at_connect: Option<bool>,
    /// How long after the connection it came on, if it was off.
    pub wake: Option<Duration>,
    /// The time with the monitor black.
    pub dark: Duration,
}

#[derive(Default)]
struct Watcher {
    /// When it connected, and the process's dark time then.
    connected: Option<(Instant, Duration)>,
    /// The page is hidden past its grace.
    held: bool,
    off_at_connect: Option<bool>,
    wake: Option<Duration>,
}

/// The facts the thread decides by.
#[derive(Debug, Clone, Copy, Default)]
struct Facts {
    watching: usize,
    /// When `watching` last fell to none.
    watched_at: Option<Instant>,
    dark_screen: bool,
    keep_awake: bool,
    /// Whether the display is on; `None` until Windows has said.
    display_on: Option<bool>,
    suspended: bool,
    /// The last event that shows the ordinary screen whoever is at the PC, and what it was.
    shown_for: Option<(Instant, &'static str)>,
}

#[derive(Default)]
struct State {
    facts: Facts,
    /// Something changed since the thread last read the facts.
    news: bool,
    shares: HashMap<u64, Watcher>,
    next_id: u64,
    /// The time with the monitor black, but for the spell since `black_since`.
    dark: Duration,
    black_since: Option<Instant>,
}

impl State {
    fn dark_time(&self, now: Instant) -> Duration {
        let spell = self.black_since.map(|at| now.saturating_duration_since(at));
        self.dark + spell.unwrap_or_default()
    }
}

/// The facts, for whoever knows one to tell. Its lock is a leaf: held for the note alone.
#[derive(Default)]
pub struct DisplayPower {
    state: Mutex<State>,
    news: Condvar,
}

impl DisplayPower {
    #[must_use]
    pub fn new(dark_screen: bool, keep_awake: bool) -> Arc<Self> {
        let power = Self::default();
        power.settings(dark_screen, keep_awake);
        Arc::new(power)
    }

    fn tell<R>(&self, change: impl FnOnce(&mut State) -> R) -> R {
        let mut state = lock(&self.state);
        let answer = change(&mut state);
        state.news = true;
        drop(state);
        self.news.notify_one();
        answer
    }

    pub fn settings(&self, dark_screen: bool, keep_awake: bool) {
        self.tell(|s| {
            s.facts.dark_screen = dark_screen;
            s.facts.keep_awake = keep_awake;
        });
    }

    /// Windows says the display went on or off.
    pub fn display(&self, on: bool, now: Instant) {
        self.tell(|s| {
            s.facts.display_on = Some(on);
            for share in s.shares.values_mut().filter(|_| on) {
                if let (Some((at, _)), Some(true)) = (share.connected, share.off_at_connect) {
                    let took = now.saturating_duration_since(at);
                    share.wake.get_or_insert(took);
                }
            }
        });
        tracing::debug!(on, "display power: Windows says the display's state");
    }

    pub fn suspending(&self) {
        self.tell(|s| s.facts.suspended = true);
    }

    pub fn resumed(&self, now: Instant) {
        self.tell(|s| {
            s.facts.suspended = false;
            s.facts.shown_for = Some((now, "the PC woke up"));
        });
    }

    /// The ordinary screen, now and for the next [`ABSENT`]: `why` needs a person's eyes.
    pub fn show(&self, why: &'static str, now: Instant) {
        self.tell(|s| s.facts.shown_for = Some((now, why)));
        tracing::debug!(why, "display power: the ordinary screen asked for");
    }

    /// A session's share: not watching until [`WatchShare::connected`].
    pub fn session(self: &Arc<Self>) -> WatchGuard {
        let id = {
            let mut s = lock(&self.state);
            let id = s.next_id;
            s.next_id += 1;
            s.shares.insert(id, Watcher::default());
            id
        };
        WatchGuard(Arc::new(WatchShare {
            power: Arc::clone(self),
            id,
        }))
    }

    /// Change the shares and count them again.
    fn share(&self, what: &'static str, now: Instant, change: impl FnOnce(&mut State)) {
        let (was, watching) = self.tell(|s| {
            change(s);
            let was = s.facts.watching;
            let watching = s
                .shares
                .values()
                .filter(|x| x.connected.is_some() && !x.held)
                .count();
            s.facts.watching = watching;
            if was > 0 && watching == 0 {
                s.facts.watched_at = Some(now);
            }
            (was, watching)
        });
        tracing::debug!(what, was, watching, "display power: who watches");
    }

    /// The facts at the next news, or after `timeout` ([`Duration::MAX`]: only at news).
    fn next(&self, timeout: Duration) -> Facts {
        let mut state = self
            .news
            .wait_timeout_while(lock(&self.state), timeout, |s| !s.news)
            .unwrap_or_else(PoisonError::into_inner)
            .0;
        state.news = false;
        state.facts
    }

    #[cfg(test)]
    pub(crate) fn watching(&self) -> usize {
        lock(&self.state).facts.watching
    }

    /// Why the ordinary screen was last asked for.
    #[cfg(test)]
    pub(crate) fn shown_for(&self) -> Option<&'static str> {
        lock(&self.state).facts.shown_for.map(|(_, why)| why)
    }

    /// The monitor went black, or came back.
    fn black(&self, black: bool, now: Instant) {
        let mut s = lock(&self.state);
        s.dark = s.dark_time(now);
        s.black_since = black.then_some(now);
    }
}

/// One session, for whoever tells or asks of it.
pub struct WatchShare {
    power: Arc<DisplayPower>,
    id: u64,
}

impl WatchShare {
    /// The session's peer connected: someone watches from now.
    pub fn connected(&self, now: Instant) {
        let id = self.id;
        self.power.share("a session connected", now, |s| {
            let (on, dark) = (s.facts.display_on, s.dark_time(now));
            if let Some(share) = s.shares.get_mut(&id) {
                if share.connected.is_none() {
                    share.connected = Some((now, dark));
                    share.off_at_connect = on.map(|on| !on);
                }
            }
        });
    }

    /// The session's page is hidden past its grace, or back.
    pub fn held(&self, held: bool, now: Instant) {
        let id = self.id;
        self.power
            .share("a session's page hidden or back", now, |s| {
                if let Some(share) = s.shares.get_mut(&id) {
                    share.held = held;
                }
            });
    }

    /// The session's numbers so far; `None` once it has ended.
    pub fn display(&self, now: Instant) -> Option<SessionDisplay> {
        let s = lock(&self.power.state);
        let share = s.shares.get(&self.id)?;
        let before = share.connected.map(|(_, dark)| dark);
        Some(SessionDisplay {
            off_at_connect: share.off_at_connect,
            wake: share.wake,
            dark: before.map_or(Duration::ZERO, |d| s.dark_time(now).saturating_sub(d)),
        })
    }
}

/// The session's hold on its share: dropped with the session, on any path, the share is gone.
pub struct WatchGuard(pub Arc<WatchShare>);

impl Drop for WatchGuard {
    fn drop(&mut self) {
        let id = self.0.id;
        self.0.power.share("a session ended", Instant::now(), |s| {
            s.shares.remove(&id);
        });
    }
}

/// What the thread itself knows at a step.
#[derive(Debug, Clone, Copy)]
struct Seen {
    now: Instant,
    on_battery: bool,
    /// How long nobody has been at the PC.
    absent: Duration,
    /// Windows refused the black screen since the watching began.
    refused: bool,
    /// The monitor is black now.
    black: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Decision {
    display: bool,
    awake: bool,
    black: bool,
    /// Why black, or why not.
    why: &'static str,
}

/// The model's table.
fn decide(f: &Facts, seen: &Seen) -> Decision {
    let within = |at: Instant, d| seen.now.saturating_duration_since(at) < d;
    let watched = f.watching > 0 || f.watched_at.is_some_and(|at| within(at, LINGER));
    let (black, why) = if !f.dark_screen {
        (false, "the setting is off")
    } else if f.suspended {
        (false, "the PC goes to sleep")
    } else if let Some((_, why)) = f.shown_for.filter(|(at, _)| within(*at, ABSENT)) {
        (false, why)
    } else if !seen.black && f.watching == 0 {
        (false, "nobody watches")
    } else if !seen.black && seen.refused {
        (false, "refused since the watching began")
    } else if seen.absent < ABSENT {
        (false, "someone is at the PC, or was less than 2 min ago")
    } else {
        (true, "nobody is at the PC")
    };
    Decision {
        display: watched && !f.suspended,
        awake: (watched || (f.keep_awake && !seen.on_battery)) && !f.suspended,
        black,
        why,
    }
}

/// One of the holds: whether it was asked for, and whether Windows refused.
#[derive(Clone, Copy, Default)]
struct Held {
    on: bool,
    refused: bool,
}

/// The thread's side: what it holds, and one step.
struct Worker {
    power: Arc<DisplayPower>,
    pc: Box<dyn Pc>,
    person: Arc<PersonWatch>,
    /// The monitor is black while this is held, and the PC watched for a person, session or not.
    dark: Option<(Box<dyn Any>, Share)>,
    held: [Held; 2],
    was_watching: bool,
    wake_again_at: Option<Instant>,
    refused: bool,
    said: Option<Decision>,
}

impl Worker {
    fn new(power: Arc<DisplayPower>, pc: Box<dyn Pc>, person: Arc<PersonWatch>) -> Self {
        Self {
            power,
            pc,
            person,
            dark: None,
            held: Default::default(),
            was_watching: false,
            wake_again_at: None,
            refused: false,
            said: None,
        }
    }

    /// Decide and act on the facts; how long until the next step without news
    /// ([`Duration::MAX`]: none is due).
    fn step(&mut self, mut facts: Facts, now: Instant) -> Duration {
        let watching = facts.watching > 0;
        let was_watching = std::mem::replace(&mut self.was_watching, watching);
        let began = watching && !was_watching;
        self.refused &= !began;
        let may_be_black = facts.dark_screen && (watching || self.dark.is_some());
        if let Some(Err(why)) = may_be_black.then(|| self.pc.ordinary_desktop()) {
            // Kept with the other such events, and no news: this step acts on it.
            facts.shown_for = Some((now, why));
            lock(&self.power.state).facts.shown_for = facts.shown_for;
        }
        let seen = Seen {
            now,
            on_battery: facts.keep_awake && self.pc.on_battery(),
            absent: self.person.absent_for(now),
            refused: self.refused,
            black: self.dark.is_some(),
        };
        let decision = decide(&facts, &seen);
        self.screen(decision.black, now);
        self.hold(Keep::Display, decision.display, began);
        self.hold(Keep::Awake, decision.awake, began);
        if self.said.replace(decision) != Some(decision) {
            tracing::info!(
                black = decision.black,
                why = decision.why,
                keep_display = decision.display,
                keep_awake = decision.awake,
                absent_ms = seen.absent.as_millis(),
                watching = facts.watching,
                display_on = ?facts.display_on,
                "display power: decided"
            );
        }
        self.wake(began, &facts, now);
        self.pause(&facts, now)
    }

    /// The light comes before any log or other call.
    fn screen(&mut self, black: bool, now: Instant) {
        if self.dark.is_some() && !black {
            self.dark = None;
            self.power.black(false, now);
        } else if self.dark.is_none() && black {
            match self.pc.darken() {
                Ok(dark) => {
                    self.dark = Some((dark, self.person.share()));
                    self.power.black(true, now);
                }
                Err(error) => {
                    self.refused = true;
                    tracing::warn!(%error, "display power: not black; tried again at the next watch");
                }
            }
        }
    }

    /// A refused hold is asked for again when the watching next begins.
    fn hold(&mut self, kind: Keep, on: bool, began: bool) {
        let held = &mut self.held[kind as usize];
        let was = std::mem::replace(held, Held { on, ..*held });
        let holds = was.on && !was.refused;
        if on == holds || (on && was.on && !began) {
            held.refused &= on;
            return;
        }
        let done = self.pc.hold(kind, on);
        held.refused = on && done.is_err();
        if let Err(error) = done {
            tracing::warn!(?kind, on, %error, "display power: Windows refused the hold");
        }
    }

    /// A hold does not wake a display that is off; this does.
    fn wake(&mut self, began: bool, facts: &Facts, now: Instant) {
        if facts.suspended {
            self.wake_again_at = None;
            return;
        }
        let again = self.wake_again_at.is_some_and(|at| now >= at);
        if !began && !again {
            return;
        }
        self.wake_again_at = began.then(|| now + WAKE_AGAIN);
        let display_on = facts.display_on;
        if began || (facts.watching > 0 && display_on == Some(false)) {
            let done = self.pc.wake_display();
            tracing::debug!(
                began,
                ?display_on,
                ?done,
                "display power: the display woken"
            );
        }
    }

    fn pause(&self, facts: &Facts, now: Instant) -> Duration {
        let may_darken = facts.dark_screen && facts.watching > 0;
        let lingers = facts
            .watched_at
            .is_some_and(|at| now.saturating_duration_since(at) < LINGER);
        if self.dark.is_some() || (may_darken && !self.refused && !facts.suspended) {
            LOOK_EVERY
        } else if let Some(at) = self.wake_again_at {
            at.saturating_duration_since(now)
        } else if facts.keep_awake || (lingers && facts.watching == 0) {
            RECHECK_EVERY
        } else {
            Duration::MAX
        }
    }
}

/// The thread, for the process's life; `pc` is made on it.
pub fn spawn(
    power: Arc<DisplayPower>,
    person: Arc<PersonWatch>,
    pc: impl FnOnce() -> Box<dyn Pc> + Send + 'static,
) {
    let spawned = std::thread::Builder::new()
        .name("display-power".into())
        .spawn(move || {
            let mut worker = Worker::new(Arc::clone(&power), pc(), person);
            tracing::debug!("display power: the thread runs");
            let mut timeout = Duration::ZERO;
            loop {
                let facts = power.next(timeout);
                timeout = worker.step(facts, Instant::now());
            }
        });
    if let Err(e) = spawned {
        tracing::warn!(
            "display power: the thread did not start ({e}): the display and sleep stay Windows' own"
        );
    }
}

#[cfg(test)]
mod tests;
