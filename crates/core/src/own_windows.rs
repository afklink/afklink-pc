//! A guest does not drive AFKLink's own windows: a speed bump, not a boundary.
//!
//! The windows of this process are where access is given and taken: «Разрешить» and «Кто это?» in
//! the request window, «Отвязать» and «Сделать владельцем» in «Доступ», the switches of
//! «Кто видит весь экран» in Settings, the tray menu's «Возобновить» and «Выход». A guest whose
//! clicks reached them could let a second account of his own in, or switch off what limits him. So
//! while a session's viewer is not the PC's owner as the server says
//! (`crate::game_access::ViewerRole::is_owner`: a guest, everyone on a PC with no owner, an account
//! with no role), its input stops short of them:
//!
//! - a key going down, text and a combo: not while the foreground window is one of ours;
//! - a mouse button going down and the wheel: not onto a window of ours, judged at the pixel the
//!   press lands on ([`WindowTarget::UnderPress`]) or the cursor the wheel acts at
//!   ([`WindowTarget::UnderCursor`]) and by its top-level window, whichever window has the front (a
//!   click on a window behind brings it forward and lands on it all the same);
//! - while one of ours has the front, not a press onto a window that never takes the front
//!   (`WS_EX_NOACTIVATE` on its top-level window: the on-screen keyboard and its kin), which types
//!   into whatever has it (ours);
//! - while Windows' Mouse Keys is on (the numeric keypad moves and clicks the pointer), not a key
//!   going down while the pointer is over one of ours either: the key is a click there;
//! - moves and releases always go: moving is how the pointer leaves our window, and a release keeps
//!   nothing stuck.
//!
//! **Judged twice**: when the event comes ([`OwnWindowGuard::admit`]), and again by the injector at the
//! instant it goes to the OS ([`OwnWindows::may_land`]), by the same rules. Between the two it may
//! have waited behind other input while the pointer moved, a window came forward, the role changed
//! or the question of the access reset opened. Where the pointer goes is the viewer's to choose, and so
//! is any place predicted from his moves: at that instant the injector has let its last motion show
//! and answers with the pixel the cursor is really on (and with the one an absolute move named, if
//! the cursor never got there): either being ours is enough. The look at arrival still goes by the
//! prediction, and so does the wheel's second one: it waits for nothing, and in our windows it can only
//! scroll. A press or a wheel held back then is dropped alone, so the moves behind it still take the
//! pointer away; for a key or text the injector drops the rest of its queue and releases what it
//! holds. Lock order: the injector's own locks, then this guard's, which is never held over a read.
//!
//! When a stretch of held-back input begins, what this session holds is released (a key held down
//! into our window would repeat there), and between events the session's watch ([`watch_task`])
//! looks a few times a second whether one of our windows took the front, and releases then too.
//! The stretch releases only this session's own presses (`InputSession::release_own`); the watch
//! everything the injector holds, and with it the driver's whole queue: typed text and what waits
//! behind it would go on into our window otherwise.
//!
//! **This does not stop a determined guest.** Windows has more ways into a window than these
//! looks: an accessibility tool or another program of the guest's choosing that types or clicks for
//! him, a window that sits over ours without taking the front, one of ours coming up in the moment
//! between the last look and Windows taking the input, a key held down through the driver, which
//! Windows repeats by itself until the watch's next look. It makes the obvious path (click
//! «Разрешить», let himself see the whole screen) not work.
//! What protects the owner is that he is told: the new-guest notice in the bot and on this PC (the
//! toast, the journal), so a second account let in this way is seen and removed.
//!
//! The owner's sessions are untouched, and a session whose viewer becomes the owner (or stops being
//! it) is judged so from its next event: the role is read for every event ([`RoleCell`]).
//!
//! **The trust windows** (device keys, spec §3.4 «Органы доверия»): the pairing
//! request window and the main window while its pairing panel is open ([`TrustWindows`]) take
//! input only from a session **signed by a confirmed owner key** ([`RoleCell::owner_key`]). The
//! owner as the server says (an unsigned session, an old Mini App) keeps the rest of the main
//! window; its trust commands are refused by the agent while such a session is live
//! (`crate::trusted`).
//!
//! Where the window cannot be read (the injector cannot tell, no window there) the event goes:
//! holding a guest back whenever a read fails would freeze sessions on the lock screen or a UAC
//! prompt, which are not ours anyway. The first such event of a session is said.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use afklink_protocol::InputMessage;

use crate::game_access::RoleCell;
use crate::input_session::InputSession;
use crate::sync::lock;
use crate::traits::{InputInjector, LandingWindows, OwnWindows, WindowOwner, WindowTarget};

/// How long the question of the access reset can stop every session's input. The page ends it at
/// 120 s; this is for a page that died, or remote input would stay off until somebody at the PC
/// closed the window.
const QUESTION_LIMIT: Duration = Duration::from_secs(130);

/// How often the watch looks at the foreground window between events: as often as game-only mode's
/// focus watch (`crate::game_input::GAME_FOCUS_EVERY`), well inside a held key's first repeat
/// (250–500 ms). One look is `GetForegroundWindow` and the window's process id.
pub const OWN_WINDOW_EVERY: Duration = Duration::from_millis(100);

/// A read of where a guest's event lands that takes this long is said at warn: it is two or three
/// window-manager calls, well under a millisecond, unless the input planner's lock is held by a
/// stuck injection.
const SLOW_READ: Duration = Duration::from_millis(250);

/// Input held back at its last instant is said at most this often, the rest counted.
const LATE_SAY_EVERY: Duration = Duration::from_secs(1);

/// AFKLink's trust windows by their top-level `HWND` (0: not known): the pairing request window,
/// and the main window while the pairing panel is open in it. The desktop app says which windows
/// they are ([`Self::set_pair_request`], [`Self::set_main`]); the orchestrator says when the panel
/// opens and closes ([`Self::set_panel_open`]). Atomics, and a lock held for one read or write only:
/// read for every judged event.
#[derive(Debug, Default)]
pub struct TrustWindows {
    pair_request: AtomicUsize,
    main: AtomicUsize,
    panel_open: AtomicBool,
    /// The question of the access reset is open until then: no session's input goes anywhere
    /// ([`Self::open_question`]). Open is `> Some(now)`: `None`, no question, is less than any time.
    question_until: Mutex<Option<Instant>>,
    /// How often the app took its forgotten main window out of the front in this run
    /// ([`Self::put_away`]): by yielding the front to the desktop, and by minimising the window.
    yielded: AtomicU32,
    minimised: AtomicU32,
}

impl TrustWindows {
    /// The process's one ([`OwnWindowGuard::new`] reads it).
    pub fn global() -> Arc<Self> {
        static ONE: OnceLock<Arc<TrustWindows>> = OnceLock::new();
        Arc::clone(ONE.get_or_init(|| Arc::new(Self::default())))
    }

    /// The pairing request window's `HWND`. 0 (not known) leaves it unguarded: said at `warn`.
    pub fn set_pair_request(&self, hwnd: usize) {
        if hwnd == 0 {
            tracing::warn!(
                "own windows: the pairing request window's handle is not known; remote input is \
                 not kept from it as from a trust window"
            );
        } else {
            tracing::debug!("own windows: the pairing request window is a trust window");
        }
        self.pair_request.store(hwnd, Ordering::Relaxed);
    }

    /// The main window's `HWND` (a trust window while the pairing panel is open). 0 (not known)
    /// leaves it unguarded: said at `warn`.
    pub fn set_main(&self, hwnd: usize) {
        if hwnd == 0 {
            tracing::warn!(
                "own windows: the main window's handle is not known; remote input is not kept \
                 from its pairing panel as from a trust window"
            );
        } else {
            tracing::debug!(
                "own windows: the main window is a trust window while the pairing panel is open"
            );
        }
        self.main.store(hwnd, Ordering::Relaxed);
    }

    /// The pairing panel opened or closed.
    pub fn set_panel_open(&self, open: bool) {
        if self.panel_open.swap(open, Ordering::Relaxed) != open {
            tracing::debug!(
                open,
                "own windows: the pairing panel {}",
                if open {
                    "opened: the main window takes input only from a session signed by a confirmed \
                     owner key"
                } else {
                    "closed: the main window is open to the owner's input again"
                }
            );
        }
    }

    /// The question of the access reset opens: until it closes no session's input goes anywhere but
    /// its releases ([`OwnWindowGuard::admit`]), one signed by a confirmed owner key included. Not by
    /// window: a move alone types through the on-screen keyboard's «hover over keys». For
    /// [`QUESTION_LIMIT`] at most.
    pub fn open_question(&self) {
        *lock(&self.question_until) = Some(Instant::now() + QUESTION_LIMIT);
        tracing::debug!("own windows: the access reset's question opens: no session's input goes");
    }

    /// Whether the open question stops `event`: everything but a release.
    fn question_stops(&self, event: &InputMessage, now: Instant) -> bool {
        !Kind::releases(event) && *lock(&self.question_until) > Some(now)
    }

    /// The question closed; whether it was open (one past its limit was not).
    pub fn close_question(&self) -> bool {
        let was = lock(&self.question_until).take() > Some(Instant::now());
        tracing::debug!(was, "own windows: the access reset's question is closed");
        was
    }

    /// The main window's `HWND`; 0: not known.
    pub fn main(&self) -> usize {
        self.main.load(Ordering::Relaxed)
    }

    /// Whether the pairing panel is open in the main window.
    pub fn panel_is_open(&self) -> bool {
        self.panel_open.load(Ordering::Relaxed)
    }

    /// The app's forgotten main window yielded the front to the desktop: counted for the log line
    /// of a session's summary.
    pub fn note_yielded(&self) {
        self.yielded.fetch_add(1, Ordering::Relaxed);
    }

    /// The app minimised its forgotten main window; as [`Self::note_yielded`].
    pub fn note_minimised(&self) {
        self.minimised.fetch_add(1, Ordering::Relaxed);
    }

    /// The forgotten main window's counts in this run: yielded, minimised.
    pub(crate) fn put_away(&self) -> (u32, u32) {
        let count = |c: &AtomicU32| c.load(Ordering::Relaxed);
        (count(&self.yielded), count(&self.minimised))
    }

    /// Whether the question of the access reset is open: past its limit it is not.
    pub fn question_is_open(&self) -> bool {
        *lock(&self.question_until) > Some(Instant::now())
    }

    /// The question's limit passes now.
    #[cfg(test)]
    pub(crate) fn expire_question(&self) {
        *lock(&self.question_until) = Some(Instant::now());
    }

    /// `hwnd` is a trust window now.
    pub fn is_trust(&self, hwnd: usize) -> bool {
        hwnd != 0
            && (hwnd == self.pair_request.load(Ordering::Relaxed)
                || (self.panel_open.load(Ordering::Relaxed)
                    && hwnd == self.main.load(Ordering::Relaxed)))
    }
}

/// Which of our windows a session's input is kept from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    /// Signed by a confirmed owner key: none.
    Nothing,
    /// The owner as the server says, not signed by a confirmed owner key: the trust windows.
    Trust,
    /// Not the owner: every window of ours.
    All,
}

/// What an event is, for the counts and the rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Press,
    Wheel,
    Key,
    Text,
    Combo,
}

impl Kind {
    /// What always goes: releases, and everything not input.
    fn releases(event: &InputMessage) -> bool {
        let moves = matches!(event, InputMessage::Move { .. } | InputMessage::Rel { .. });
        !moves && Self::of(event).is_none()
    }

    /// What `event` is; `None` for what always goes — moves, releases, everything not input.
    fn of(event: &InputMessage) -> Option<Self> {
        match event {
            InputMessage::Down { .. } => Some(Self::Press),
            InputMessage::Wheel { .. } => Some(Self::Wheel),
            InputMessage::Key { d, .. } if *d != 0 => Some(Self::Key),
            InputMessage::Text { .. } => Some(Self::Text),
            InputMessage::Combo { .. } => Some(Self::Combo),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Press => "press",
            Self::Wheel => "wheel",
            Self::Key => "key",
            Self::Text => "text",
            Self::Combo => "combo",
        }
    }
}

/// Why an event is held back: which rule of the module's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Why {
    /// A key, text or a combo while one of our windows has the front.
    OursInFront,
    /// A press or the wheel onto one of our windows.
    OursUnderPress,
    /// A press onto a window that never takes the front, while one of ours has it.
    NoActivateOverOurs,
    /// A key while Mouse Keys is on and the pointer is over one of ours.
    MouseKeysOverOurs,
}

impl Why {
    fn as_str(self) -> &'static str {
        match self {
            Self::OursInFront => "an AFKLink window has the front",
            Self::OursUnderPress => "an AFKLink window is under the press",
            Self::NoActivateOverOurs => {
                "a window that never takes the front (WS_EX_NOACTIVATE) is under the press while an \
                 AFKLink window has it: what it types goes there"
            }
            Self::MouseKeysOverOurs => {
                "Mouse Keys is on and the pointer is over an AFKLink window: the key is a click there"
            }
        }
    }

    fn code(self) -> &'static str {
        match self {
            Self::OursInFront => "ours_in_front",
            Self::OursUnderPress => "ours_under_press",
            Self::NoActivateOverOurs => "no_activate_over_ours",
            Self::MouseKeysOverOurs => "mouse_keys_over_ours",
        }
    }
}

/// Where an event would land, as the guard judges it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lands {
    /// On one of ours, by `Why`.
    Ours(Why),
    /// Elsewhere.
    Elsewhere,
    /// The window it would reach cannot be read.
    Unreadable(WindowTarget),
}

impl Lands {
    /// For the log.
    fn code(&self) -> &'static str {
        match self {
            Self::Ours(why) => why.code(),
            Self::Elsewhere => "elsewhere",
            Self::Unreadable(_) => "unreadable",
        }
    }
}

/// Held-back events by kind, for the line that ends a stretch.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Counts {
    presses: u32,
    wheel: u32,
    keys: u32,
    text: u32,
    combos: u32,
}

impl Counts {
    fn add(&mut self, kind: Kind) {
        let n = match kind {
            Kind::Press => &mut self.presses,
            Kind::Wheel => &mut self.wheel,
            Kind::Key => &mut self.keys,
            Kind::Text => &mut self.text,
            Kind::Combo => &mut self.combos,
        };
        *n = n.saturating_add(1);
    }

    fn total(self) -> u32 {
        self.presses + self.wheel + self.keys + self.text + self.combos
    }
}

/// A stretch of held-back input: since when, why it began, and the counts.
#[derive(Debug)]
struct Stretch {
    since: Instant,
    why: Why,
    counts: Counts,
}

#[derive(Debug, Default)]
struct State {
    stretch: Option<Stretch>,
    /// What the guard keeps the session from, as last said.
    applies: Option<Scope>,
    /// One of our windows had the front at the watch's last look.
    in_front: bool,
    /// An event whose window could not be read went through: said once a session.
    unreadable_said: bool,
    /// Mouse Keys as last read (`None`: not read yet, or unreadable), for the line at each change.
    mouse_keys: Option<bool>,
    /// Held back at the last instant ([`OwnWindows::may_land`]) and not said yet; when it was said.
    late: Counts,
    late_said: Option<Instant>,
}

/// What becomes of one event ([`OwnWindowGuard::admit`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Admit {
    Pass,
    /// Not injected; `release`: a stretch begins — release what this session holds first.
    HoldBack {
        release: bool,
    },
}

/// One session's guard (see the module).
///
/// Logs: one `debug` line when a stretch of held-back input begins (what was held back and why,
/// which of the rules) and one when it ends, with how long it lasted and the counts by kind; one
/// when the guard starts or stops applying to the session (its viewer's role); one when one of our
/// windows takes or leaves the front between events; one when Mouse Keys is seen on or off; at most
/// one a second for input held back at its last instant, by counts. Nothing per event: the session's
/// `input` line counts `held_back` (at arrival only).
pub(crate) struct OwnWindowGuard {
    /// This process: AFKLink's windows are the ones it owns.
    pid: u32,
    role: Arc<RoleCell>,
    sid: String,
    state: Mutex<State>,
    /// Which of ours are the trust windows ([`TrustWindows::global`] but in tests).
    trust: Arc<TrustWindows>,
    /// The session's end is decided: nothing of it that waits in the injector lands any more.
    refused: AtomicBool,
}

impl OwnWindowGuard {
    pub(crate) fn new(role: Arc<RoleCell>, sid: &str) -> Self {
        Self::with_trust(std::process::id(), role, sid, TrustWindows::global())
    }

    /// A guard of process `pid` whose windows the tests place, with no trust window.
    #[cfg(test)]
    fn for_process(pid: u32, role: Arc<RoleCell>, sid: &str) -> Self {
        Self::with_trust(pid, role, sid, Arc::new(TrustWindows::default()))
    }

    fn with_trust(pid: u32, role: Arc<RoleCell>, sid: &str, trust: Arc<TrustWindows>) -> Self {
        Self {
            pid,
            role,
            sid: sid.to_string(),
            state: Mutex::new(State::default()),
            trust,
            refused: AtomicBool::new(false),
        }
    }

    /// The session is refused ([`crate::input_session::InputSession`]). No lock, no wait.
    pub(crate) fn refuse(&self) {
        self.refused.store(true, Ordering::SeqCst);
    }

    /// What the viewer's role keeps the session from now.
    fn role_scope(&self) -> Scope {
        if !self.role.get().is_owner() {
            Scope::All
        } else if self.role.owner_key() {
            Scope::Nothing
        } else {
            Scope::Trust
        }
    }

    /// [`Self::role_scope`], saying a change.
    fn scope(&self, s: &mut State, now: Instant) -> Scope {
        let role = self.role.get();
        let owner_key = self.role.owner_key();
        let scope = self.role_scope();
        if s.applies != Some(scope) {
            tracing::debug!(
                session = %self.sid,
                role = role.as_str(),
                owner_key,
                pid = self.pid,
                "own windows: {}",
                match scope {
                    Scope::All => {
                        "the viewer is not the PC's owner (as the server says): presses, keys and \
                         text do not reach AFKLink's windows"
                    }
                    Scope::Trust => {
                        "the viewer is the owner as the server says, not signed by a confirmed \
                         owner key: presses, keys and text do not reach the trust windows (the \
                         pairing request, the pairing panel); the rest of ours as any other"
                    }
                    Scope::Nothing => {
                        "the viewer is signed by a confirmed owner key: input reaches AFKLink's \
                         windows as any other"
                    }
                }
            );
            let was = s.applies.replace(scope);
            if scope == Scope::Nothing || (was == Some(Scope::All) && scope == Scope::Trust) {
                self.end_stretch(s, now, "the viewer's role changed");
                s.in_front = false;
            }
        }
        scope
    }

    /// Whether the guard applies now (anything is kept from the session).
    fn applies(&self, s: &mut State, now: Instant) -> bool {
        self.scope(s, now) != Scope::Nothing
    }

    /// Whether one of `owners` is ours; `None`: none could be read.
    fn ours(&self, owners: [Option<WindowOwner>; 2], scope: Scope) -> Option<bool> {
        let ours = |o: WindowOwner| {
            o.pid == self.pid && (scope == Scope::All || self.trust.is_trust(o.hwnd))
        };
        owners.into_iter().flatten().map(ours).reduce(|a, b| a || b)
    }

    /// Mouse Keys as the injector read it (`on`, by [`Self::lands`] without the state's lock), its
    /// change said.
    fn note_mouse_keys(&self, s: &mut State, on: Option<bool>) {
        if on != s.mouse_keys {
            tracing::debug!(
                session = %self.sid,
                mouse_keys = ?on,
                "own windows: Mouse Keys {}",
                match on {
                    Some(true) => {
                        "is on: a guest's keys are held back while the pointer is over an AFKLink \
                         window too"
                    }
                    Some(false) => "is off",
                    None => "cannot be read: taken as off",
                }
            );
            s.mouse_keys = on;
        }
    }

    /// Where an event of `kind` would land (the module's rules, in order), and Mouse Keys as read
    /// for it (`None`: not read). The rules for both looks: `windows` answers for the event's
    /// arrival or for its last instant. Reads the window manager and the injector only — the state's lock
    /// is not held here: a read can wait (the input planner's lock for the press target), and
    /// whoever else wants the lock (the watch between events, the next event) must not wait with
    /// it.
    fn lands(
        &self,
        kind: Kind,
        scope: Scope,
        windows: &mut dyn LandingWindows,
    ) -> (Lands, Option<Option<bool>>) {
        match kind {
            Kind::Key | Kind::Text | Kind::Combo => {
                let front = self.ours(windows.owners(WindowTarget::Foreground), scope);
                if front == Some(true) {
                    return (Lands::Ours(Why::OursInFront), None);
                }
                let mut mouse_keys = None;
                if kind == Kind::Key {
                    let on = windows.mouse_keys_on();
                    mouse_keys = Some(on);
                    // Mouse Keys acts where the cursor is.
                    if on == Some(true)
                        && self.ours(windows.owners(WindowTarget::UnderCursor), scope) == Some(true)
                    {
                        return (Lands::Ours(Why::MouseKeysOverOurs), mouse_keys);
                    }
                }
                let lands = match front {
                    Some(_) => Lands::Elsewhere,
                    None => Lands::Unreadable(WindowTarget::Foreground),
                };
                (lands, mouse_keys)
            }
            Kind::Press | Kind::Wheel => {
                // Each where it acts: a press at its pixel, the wheel where the cursor is.
                let target = if kind == Kind::Press {
                    WindowTarget::UnderPress
                } else {
                    WindowTarget::UnderCursor
                };
                let under = windows.owners(target);
                match self.ours(under, scope) {
                    None => return (Lands::Unreadable(target), None),
                    Some(true) => return (Lands::Ours(Why::OursUnderPress), None),
                    Some(false) => {}
                }
                if kind == Kind::Press
                    && under.into_iter().flatten().any(|o| o.no_activate)
                    && self.ours(windows.owners(WindowTarget::Foreground), scope) == Some(true)
                {
                    return (Lands::Ours(Why::NoActivateOverOurs), None);
                }
                (Lands::Elsewhere, None)
            }
        }
    }

    /// One event of the session: whether it may be injected.
    ///
    /// The state's lock is taken twice, each time for a short decision, and never across the
    /// window reads: those can wait on the input planner's lock, and the lock here is also taken by
    /// the watch between events ([`watch_task`]) — a read stuck under it would stall that, and the
    /// next event's wait for it would sit on a runtime worker.
    pub(crate) fn admit(
        &self,
        event: &InputMessage,
        injector: &dyn InputInjector,
        now: Instant,
    ) -> Admit {
        // Under the access reset's question every session's input stops, whatever window it is for;
        // what is held was let go when the question opened, so no stretch begins.
        if self.trust.question_stops(event, now) {
            return Admit::HoldBack { release: false };
        }
        let scope = self.scope(&mut lock(&self.state), now);
        if scope == Scope::Nothing {
            return Admit::Pass;
        }
        let Some(kind) = Kind::of(event) else {
            return Admit::Pass;
        };
        // Window-manager reads and the planner's lock for the press target: off the worker
        // (`block_in_place`) — a stuck holder of that lock must stall this session's events, not
        // the runtime's timers and I/O. Only for the events that are judged (presses, keys, text).
        let read_at = Instant::now();
        let (mut lands, mut mouse_keys) =
            crate::input_session::blocking(|| self.lands(kind, scope, &mut AtArrival(injector)));
        let read = read_at.elapsed();
        if read >= SLOW_READ {
            // A slow answer is an old one: the windows may have changed while it waited — one of
            // ours taking the front (the request window opening) is exactly what must not be
            // missed. So the whole judgement is read again, fresh (the foreground alone would not
            // do: a press is judged by the window under it). Still slow, the windows cannot be
            // known now: the guest's event is held back, without beginning a stretch.
            let again_at = Instant::now();
            let fresh = crate::input_session::blocking(|| {
                self.lands(kind, scope, &mut AtArrival(injector))
            });
            let again = again_at.elapsed();
            tracing::warn!(
                session = %self.sid,
                kind = kind.as_str(),
                took_ms = read.as_millis() as u64,
                again_ms = again.as_millis() as u64,
                first = lands.code(),
                fresh = fresh.0.code(),
                "own windows: reading where a guest's input lands took long (the window manager or \
                 the input planner's lock was busy); read again before deciding"
            );
            if again >= SLOW_READ {
                // The role may have changed meanwhile: an owner's event is never held back.
                if !self.applies(&mut lock(&self.state), now) {
                    return Admit::Pass;
                }
                tracing::warn!(
                    session = %self.sid,
                    kind = kind.as_str(),
                    "own windows: the windows cannot be read in time; the guest's event is held back"
                );
                return Admit::HoldBack { release: false };
            }
            (lands, mouse_keys) = fresh;
        }
        let mut s = lock(&self.state);
        if let Some(on) = mouse_keys {
            self.note_mouse_keys(&mut s, on);
        }
        // The role may have changed while the windows were read: judged by the role now.
        if !self.applies(&mut s, now) {
            return Admit::Pass;
        }
        // Typed while no window of ours had the front: one that has it at the watch's next look came
        // there since, even if it was in front at the last one, and what was typed is dropped.
        s.in_front &= matches!(kind, Kind::Press | Kind::Wheel) || matches!(lands, Lands::Ours(_));
        match lands {
            Lands::Ours(why) => {
                if let Some(stretch) = s.stretch.as_mut() {
                    stretch.counts.add(kind);
                    tracing::trace!(
                        session = %self.sid,
                        kind = kind.as_str(),
                        why = why.code(),
                        "own windows: guest input held back"
                    );
                    return Admit::HoldBack { release: false };
                }
                tracing::debug!(
                    session = %self.sid,
                    kind = kind.as_str(),
                    why = why.code(),
                    role = self.role.get().as_str(),
                    "own windows: a guest's {} would reach an AFKLink window ({}): held back until \
                     it would not, and what this session holds is released",
                    kind.as_str(),
                    why.as_str()
                );
                let mut counts = Counts::default();
                counts.add(kind);
                s.stretch = Some(Stretch {
                    since: now,
                    why,
                    counts,
                });
                Admit::HoldBack { release: true }
            }
            Lands::Elsewhere => {
                self.end_stretch(&mut s, now, "the input reaches another window again");
                Admit::Pass
            }
            Lands::Unreadable(target) => {
                if !s.unreadable_said {
                    s.unreadable_said = true;
                    tracing::debug!(
                        session = %self.sid,
                        kind = kind.as_str(),
                        window = target.as_str(),
                        "own windows: the window this input reaches cannot be read (none there, or \
                         the injector cannot tell): it goes (said once a session)"
                    );
                }
                self.end_stretch(&mut s, now, "the window it reaches cannot be read");
                Admit::Pass
            }
        }
    }

    /// Between events: whether one of our windows just took the front of a guest's session, so what
    /// it holds must be released now. Says each change.
    ///
    /// The window is read without the state's lock (see [`Self::admit`]): a read stuck on the
    /// planner's lock stalls this watch only, never an event waiting for the lock.
    pub(crate) fn watch(&self, injector: &dyn InputInjector, now: Instant) -> bool {
        let scope = self.scope(&mut lock(&self.state), now);
        if scope == Scope::Nothing {
            return false;
        }
        let front = self.ours(AtArrival(injector).owners(WindowTarget::Foreground), scope);
        let front = front == Some(true);
        let mut s = lock(&self.state);
        if !self.applies(&mut s, now) {
            return false;
        }
        if front == s.in_front {
            return false;
        }
        s.in_front = front;
        tracing::debug!(
            session = %self.sid,
            "own windows: an AFKLink window {}",
            if front {
                "took the front during a guest's session: what the viewer holds is released, and \
                 their keys and text are held back while it has it"
            } else {
                "no longer has the front"
            }
        );
        front
    }

    /// The session ended: a stretch still open is said.
    pub(crate) fn finish(&self, now: Instant) {
        let mut s = lock(&self.state);
        self.end_stretch(&mut s, now, "the session ended");
        if s.late.total() > 0 {
            self.say_late(&mut s, "the session ended", now);
        }
    }

    /// Input held back at its last instant, since the line before.
    fn say_late(&self, s: &mut State, why: &str, now: Instant) {
        let c = std::mem::take(&mut s.late);
        s.late_said = Some(now);
        // not-a-key-name: counts of input events
        tracing::debug!(
            session = %self.sid,
            held_back = c.total(),
            presses = c.presses,
            wheel = c.wheel,
            keys = c.keys,
            text = c.text,
            combos = c.combos,
            "own windows: input let in earlier would now reach an AFKLink window: held back at the \
             last instant ({why}; at most one line a second)"
        );
    }

    fn end_stretch(&self, s: &mut State, now: Instant, why: &str) {
        let Some(stretch) = s.stretch.take() else {
            return;
        };
        let c = stretch.counts;
        // not-a-key-name: counts of input events
        tracing::debug!(
            session = %self.sid,
            lasted_ms = now.saturating_duration_since(stretch.since).as_millis() as u64,
            began_by = stretch.why.code(),
            held_back = c.total(),
            presses = c.presses,
            wheel = c.wheel,
            keys = c.keys,
            text = c.text,
            combos = c.combos,
            "own windows: guest input goes again: {why}"
        );
    }
}

impl OwnWindows for OwnWindowGuard {
    fn applies(&self) -> bool {
        self.role_scope() != Scope::Nothing
    }

    fn is_guest(&self) -> bool {
        !self.role.get().is_owner()
    }

    fn may_land(&self, event: &InputMessage, windows: &mut dyn LandingWindows) -> bool {
        if self.refused.load(Ordering::SeqCst) && !Kind::releases(event) {
            tracing::trace!(
                session = %self.sid,
                "own windows: the session is refused: its input that waited goes nowhere"
            );
            return false;
        }
        let now = Instant::now();
        if self.trust.question_stops(event, now) {
            tracing::trace!(
                session = %self.sid,
                "own windows: the access reset's question is open: input that waited goes nowhere"
            );
            return false;
        }
        let Some(kind) = Kind::of(event) else {
            return true;
        };
        let scope = self.scope(&mut lock(&self.state), now);
        if scope == Scope::Nothing {
            return true;
        }
        let (Lands::Ours(why), _) = self.lands(kind, scope, windows) else {
            return true;
        };
        let mut s = lock(&self.state);
        // The role may have changed while the windows were read.
        if !self.applies(&mut s, now) {
            return true;
        }
        s.late.add(kind);
        let quiet = s
            .late_said
            .is_some_and(|at| now.saturating_duration_since(at) < LATE_SAY_EVERY);
        if quiet {
            tracing::trace!(
                session = %self.sid,
                kind = kind.as_str(),
                why = why.code(),
                "own windows: held back at the last instant"
            );
        } else {
            self.say_late(&mut s, why.as_str(), now);
        }
        false
    }
}

/// The windows at an event's arrival, by the injector's own answer: one a target.
struct AtArrival<'a>(&'a dyn InputInjector);

impl LandingWindows for AtArrival<'_> {
    fn owners(&mut self, target: WindowTarget) -> [Option<WindowOwner>; 2] {
        [self.0.window_owner(target), None]
    }

    fn mouse_keys_on(&mut self) -> Option<bool> {
        self.0.mouse_keys_on()
    }
}

/// The guard of a session with `role` over the windows of process `pid`, for the input crate's tests.
#[cfg(feature = "test-support")]
pub fn for_process(pid: u32, role: Arc<RoleCell>, trust: Arc<TrustWindows>) -> Arc<dyn OwnWindows> {
    Arc::new(OwnWindowGuard::with_trust(pid, role, "test", trust))
}

/// The session's watch between events (see the module): every [`OWN_WINDOW_EVERY`] while it runs,
/// whether one of our windows took the front of a guest's session — then what this session holds is
/// released and the injector's queue dropped. Ends with the session, saying a stretch still open.
pub(crate) async fn watch_task(
    guard: Arc<OwnWindowGuard>,
    input: Arc<InputSession>,
    injector: Arc<dyn InputInjector>,
    stop: Arc<AtomicBool>,
) {
    let mut tick = tokio::time::interval(OWN_WINDOW_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    tracing::debug!(
        session = %guard.sid,
        every_ms = OWN_WINDOW_EVERY.as_millis() as u64,
        "own windows: watch started (it looks only while the viewer is not the owner)"
    );
    loop {
        tick.tick().await;
        if stop.load(Ordering::SeqCst) || !input.is_active() {
            break;
        }
        // Off the worker (`block_in_place`): the window read can wait on the input planner's lock,
        // and a stuck holder must stall this task only, not the worker's timers and I/O. The
        // guard's own lock is not held across the read (`OwnWindowGuard::watch`). A few times a
        // second: the hand-off's cost is nothing.
        let took_front = crate::input_session::blocking(|| guard.watch(&*injector, Instant::now()));
        if took_front {
            // Everything, not this session's own presses alone: with it the driver drops its queue
            // (typed text, what waits behind it), which would otherwise go on into our window. One
            // live session a PC is the product's rule.
            input.release_all();
        }
    }
    crate::input_session::blocking(|| guard.finish(Instant::now()));
    tracing::debug!(session = %guard.sid, "own windows: watch stopped: the session is ending");
}

#[cfg(test)]
pub(crate) mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::game_access::ViewerRole;
    use std::sync::Mutex as StdMutex;

    /// What the session's viewer is. The owner here is a session signed by a confirmed owner key
    /// (untouched); the owner as the server says without one has its own test
    /// (`trust_windows_take_input_only_from_a_confirmed_owner_key`).
    fn role(role: ViewerRole) -> Arc<RoleCell> {
        Arc::new(RoleCell::fixed_key(role, true))
    }

    const OURS: u32 = 4242;
    const OTHER: u32 = 7;

    /// An injector whose windows the test places: who owns the foreground window and the one under
    /// the press (and whether that one never takes the front), whether Mouse Keys is on; what it
    /// was asked, what it injected and how often everything was released.
    #[derive(Default)]
    pub(crate) struct Desk {
        foreground: StdMutex<Option<u32>>,
        under: StdMutex<Option<WindowOwner>>,
        /// The window under the cursor, where the wheel and Mouse Keys act: the one under the press
        /// ([`Self::place`]) unless a test puts a press on its way elsewhere.
        under_cursor: StdMutex<Option<WindowOwner>>,
        /// The top-level window placed in front and under the press (0: none of note).
        hwnd: StdMutex<usize>,
        mouse_keys: StdMutex<Option<bool>>,
        asked: StdMutex<Vec<WindowTarget>>,
        pub(crate) injected: StdMutex<Vec<String>>,
        pub(crate) releases: StdMutex<u32>,
    }

    impl Desk {
        pub(crate) fn place(&self, foreground: Option<u32>, under: Option<u32>) {
            *self.foreground.lock().unwrap() = foreground;
            let hwnd = *self.hwnd.lock().unwrap();
            let under = under.map(|pid| WindowOwner {
                pid,
                no_activate: false,
                hwnd,
            });
            *self.under.lock().unwrap() = under;
            *self.under_cursor.lock().unwrap() = under;
        }

        /// Our window `hwnd` in front and under the press.
        fn place_ours(&self, hwnd: usize) {
            *self.hwnd.lock().unwrap() = hwnd;
            self.place(Some(OURS), Some(OURS));
        }

        fn under_no_activate(&self, pid: u32) {
            *self.under.lock().unwrap() = Some(WindowOwner {
                pid,
                no_activate: true,
                hwnd: 0,
            });
        }

        fn mouse_keys(&self, on: Option<bool>) {
            *self.mouse_keys.lock().unwrap() = on;
        }
    }

    impl InputInjector for Desk {
        fn inject(&self, event: &InputMessage) -> anyhow::Result<()> {
            self.injected.lock().unwrap().push(format!("{event:?}"));
            Ok(())
        }
        fn release_all(&self) {
            *self.releases.lock().unwrap() += 1;
        }
        fn window_owner(&self, target: WindowTarget) -> Option<WindowOwner> {
            self.asked.lock().unwrap().push(target);
            match target {
                WindowTarget::Foreground => {
                    let hwnd = *self.hwnd.lock().unwrap();
                    self.foreground.lock().unwrap().map(|pid| WindowOwner {
                        pid,
                        no_activate: false,
                        hwnd,
                    })
                }
                WindowTarget::UnderPress => *self.under.lock().unwrap(),
                WindowTarget::UnderCursor => *self.under_cursor.lock().unwrap(),
            }
        }
        fn mouse_keys_on(&self) -> Option<bool> {
            *self.mouse_keys.lock().unwrap()
        }
    }

    fn key(d: u8) -> InputMessage {
        key_of("KeyA", d)
    }

    fn key_of(code: &str, d: u8) -> InputMessage {
        InputMessage::Key {
            d,
            code: code.into(),
            key: None,
            mods: None,
            src: None,
        }
    }

    fn down() -> InputMessage {
        InputMessage::Down { b: 0 }
    }

    /// A guest's presses, keys, text, combos and wheel stop short of our windows — keys by the
    /// foreground window, presses and the wheel by the window under the press, whichever has the
    /// front — while moves and releases always go; the stretch releases what is held once, at its
    /// start, and ends when input reaches another window again.
    #[test]
    fn a_guests_input_stops_short_of_afklinks_windows() {
        let desk = Desk::default();
        let guard = OwnWindowGuard::for_process(OURS, role(ViewerRole::Guest), "s1");
        let now = Instant::now();

        // Another window in front and under the pointer: everything goes.
        desk.place(Some(OTHER), Some(OTHER));
        for e in [
            key(1),
            down(),
            InputMessage::Text {
                text: "hi".into(),
                game: None,
            },
        ] {
            assert_eq!(guard.admit(&e, &desk, now), Admit::Pass, "{e:?}");
        }

        // Our window in front: keys, text and combos are held back; the first releases what is held.
        desk.place(Some(OURS), Some(OTHER));
        assert_eq!(
            guard.admit(&key(1), &desk, now),
            Admit::HoldBack { release: true }
        );
        assert_eq!(
            guard.admit(
                &InputMessage::Text {
                    text: "x".into(),
                    game: None
                },
                &desk,
                now
            ),
            Admit::HoldBack { release: false }
        );
        assert_eq!(
            guard.admit(
                &InputMessage::Combo {
                    name: "ctrl_alt_del".into()
                },
                &desk,
                now
            ),
            Admit::HoldBack { release: false }
        );
        // A press on another window, behind ours, goes: that is how the guest leaves it.
        assert_eq!(guard.admit(&down(), &desk, now), Admit::Pass);
        // Moves and releases always go, and judge nothing.
        desk.asked.lock().unwrap().clear();
        for e in [
            InputMessage::Move { x: 0.5, y: 0.5 },
            InputMessage::Rel {
                dx: 0.1,
                dy: 0.0,
                s: None,
                x: None,
                y: None,
            },
            InputMessage::Up { b: 0 },
            key(0),
            InputMessage::ReleaseAll,
        ] {
            assert_eq!(guard.admit(&e, &desk, now), Admit::Pass, "{e:?}");
        }
        assert!(
            desk.asked.lock().unwrap().is_empty(),
            "nothing read for them"
        );

        // A press or the wheel onto our window — the request window over another one in front —
        // is held back.
        desk.place(Some(OTHER), Some(OURS));
        assert_eq!(
            guard.admit(&down(), &desk, now),
            Admit::HoldBack { release: true }
        );
        assert_eq!(
            guard.admit(
                &InputMessage::Wheel {
                    dx: 0.0,
                    dy: 1.0,
                    mode: None,
                    game: None
                },
                &desk,
                now
            ),
            Admit::HoldBack { release: false }
        );
        // But a key goes to the window in front, which is not ours.
        assert_eq!(guard.admit(&key(1), &desk, now), Admit::Pass);
    }

    /// 6a: while one of ours has the front, a press onto a window that never takes it (the
    /// on-screen keyboard) is held back — it would type into ours; with another window in front it
    /// goes, and so does the wheel over it.
    #[test]
    fn a_press_on_a_no_activate_window_is_held_back_while_ours_is_in_front() {
        let desk = Desk::default();
        let guard = OwnWindowGuard::for_process(OURS, role(ViewerRole::Guest), "s1");
        let now = Instant::now();
        desk.place(Some(OURS), None);
        desk.under_no_activate(OTHER);
        assert_eq!(
            guard.admit(&down(), &desk, now),
            Admit::HoldBack { release: true }
        );
        let wheel = InputMessage::Wheel {
            dx: 0.0,
            dy: 1.0,
            mode: None,
            game: None,
        };
        assert_eq!(
            guard.admit(&wheel, &desk, now),
            Admit::Pass,
            "a wheel types nothing"
        );
        // Another window in front: what it types goes there, not to us.
        *desk.foreground.lock().unwrap() = Some(OTHER);
        assert_eq!(guard.admit(&down(), &desk, now), Admit::Pass);
        // An ordinary window under the press with ours in front: the press brings it forward.
        desk.place(Some(OURS), Some(OTHER));
        assert_eq!(guard.admit(&down(), &desk, now), Admit::Pass);
    }

    /// 6b: while Mouse Keys is on, a key going down while the pointer is over one of ours is held
    /// back whatever has the front; off or unreadable, keys are judged by the front alone.
    #[test]
    fn with_mouse_keys_on_a_key_over_our_window_is_held_back() {
        let desk = Desk::default();
        let guard = OwnWindowGuard::for_process(OURS, role(ViewerRole::Guest), "s1");
        let now = Instant::now();
        desk.place(Some(OTHER), Some(OURS));
        for off in [None, Some(false)] {
            desk.mouse_keys(off);
            assert_eq!(guard.admit(&key(1), &desk, now), Admit::Pass, "{off:?}");
        }
        desk.mouse_keys(Some(true));
        assert_eq!(
            guard.admit(&key_of("Numpad5", 1), &desk, now),
            Admit::HoldBack { release: true }
        );
        // Text is not a numpad key: judged by the front as ever.
        assert_eq!(
            guard.admit(
                &InputMessage::Text {
                    text: "5".into(),
                    game: None
                },
                &desk,
                now
            ),
            Admit::Pass
        );
        // The pointer elsewhere: the key goes.
        desk.place(Some(OTHER), Some(OTHER));
        assert_eq!(guard.admit(&key(1), &desk, now), Admit::Pass);
    }

    /// A press on its way to another pixel (a HID placement pending on another monitor) is judged
    /// where it will land; the wheel and Mouse Keys where the cursor is, which they act at.
    #[test]
    fn a_press_is_judged_at_its_pixel_the_wheel_and_mouse_keys_at_the_cursor() {
        let desk = Desk::default();
        let now = Instant::now();
        let wheel = InputMessage::Wheel {
            dx: 0.0,
            dy: 100.0,
            mode: None,
            game: None,
        };
        desk.mouse_keys(Some(true));
        for (pixel, cursor) in [(OTHER, OURS), (OURS, OTHER)] {
            desk.place(Some(OTHER), Some(pixel));
            *desk.under_cursor.lock().unwrap() = Some(WindowOwner {
                pid: cursor,
                no_activate: false,
                hwnd: 0,
            });
            for (event, at) in [
                (down(), pixel),
                (wheel.clone(), cursor),
                (key_of("Numpad5", 1), cursor),
            ] {
                let guard = OwnWindowGuard::for_process(OURS, role(ViewerRole::Guest), "s1");
                let held = guard.admit(&event, &desk, now) != Admit::Pass;
                assert_eq!(held, at == OURS, "{event:?} at {pixel}, cursor at {cursor}");
            }
        }
    }

    /// The owner's sessions are untouched — nothing is even read — and the role is read for every
    /// event: a guest made the owner mid-session is let through from the next one, and back.
    #[test]
    fn the_owner_is_untouched_and_the_role_is_read_per_event() {
        let desk = Desk::default();
        desk.place(Some(OURS), Some(OURS));
        desk.mouse_keys(Some(true));
        let cell = role(ViewerRole::Owner);
        let guard = OwnWindowGuard::for_process(OURS, cell.clone(), "s1");
        let now = Instant::now();
        for e in [key(1), down()] {
            assert_eq!(guard.admit(&e, &desk, now), Admit::Pass);
        }
        assert!(
            desk.asked.lock().unwrap().is_empty(),
            "nothing read for the owner"
        );
        assert!(!guard.watch(&desk, now), "nor watched");

        for not_owner in [
            ViewerRole::Guest,
            ViewerRole::GuestNoOwner,
            ViewerRole::Unknown,
        ] {
            cell.put(not_owner);
            assert_eq!(
                guard.admit(&key(1), &desk, now),
                Admit::HoldBack { release: true },
                "{not_owner:?}"
            );
            cell.put(ViewerRole::Owner);
            assert_eq!(guard.admit(&key(1), &desk, now), Admit::Pass);
        }
    }

    /// A window that cannot be read lets the input go — nothing ours can be told there.
    #[test]
    fn an_unreadable_window_lets_the_input_go() {
        let desk = Desk::default();
        let guard = OwnWindowGuard::for_process(OURS, role(ViewerRole::Guest), "s1");
        desk.place(None, None);
        let now = Instant::now();
        assert_eq!(guard.admit(&key(1), &desk, now), Admit::Pass);
        assert_eq!(guard.admit(&down(), &desk, now), Admit::Pass);
        // The default injector cannot tell either.
        struct Blind;
        impl InputInjector for Blind {
            fn inject(&self, _: &InputMessage) -> anyhow::Result<()> {
                Ok(())
            }
            fn release_all(&self) {}
        }
        assert_eq!(guard.admit(&key(1), &Blind, now), Admit::Pass);
        assert_eq!(guard.admit(&down(), &Blind, now), Admit::Pass);
    }

    /// Between events: our window taking the front of a guest's session releases what is held,
    /// once per change.
    #[test]
    fn our_window_taking_the_front_releases_once() {
        let desk = Desk::default();
        let guard = OwnWindowGuard::for_process(OURS, role(ViewerRole::Guest), "s1");
        let now = Instant::now();
        desk.place(Some(OTHER), None);
        assert!(!guard.watch(&desk, now));
        desk.place(Some(OURS), None);
        assert!(guard.watch(&desk, now), "took the front: release");
        assert!(!guard.watch(&desk, now), "still in front: nothing more");
        desk.place(Some(OTHER), None);
        assert!(!guard.watch(&desk, now));
        desk.place(Some(OURS), None);
        assert!(guard.watch(&desk, now), "again");
    }

    /// End to end through the session's gate: a held-back event is not injected, and the stretch's
    /// start releases what this session held — as its own key-up, not the injector's release of
    /// everything — once.
    #[test]
    fn the_session_gate_holds_back_and_releases_its_own() {
        let desk = Arc::new(Desk::default());
        let guard = Arc::new(OwnWindowGuard::for_process(
            OURS,
            role(ViewerRole::Guest),
            "s1",
        ));
        let session = InputSession::new(desk.clone()).with_own_window_guard(guard);
        desk.place(Some(OTHER), Some(OTHER));
        assert!(!session.held_back(&key(1)));
        session.inject(&key(1)).unwrap();
        desk.place(Some(OURS), Some(OURS));
        assert!(session.held_back(&key(1)));
        assert!(session.held_back(&down()));
        let injected = desk.injected.lock().unwrap().clone();
        assert_eq!(injected.len(), 2, "the key, then its release: {injected:?}");
        assert!(
            injected[1].contains("d: 0") && injected[1].contains("KeyA"),
            "{injected:?}"
        );
        assert_eq!(*desk.releases.lock().unwrap(), 0, "nothing else released");
        // Without a guard (the owner's sessions as built before, the tests'): nothing is held back.
        let plain = InputSession::new(desk.clone());
        assert!(!plain.held_back(&key(1)));
    }

    /// The owner's concurrent session keeps what it holds when a guest's stretch begins: only the
    /// guest's own presses are released.
    #[test]
    fn a_guests_release_leaves_the_owners_held_keys() {
        let desk = Arc::new(Desk::default());
        let owner = InputSession::new(desk.clone()).with_own_window_guard(Arc::new(
            OwnWindowGuard::for_process(OURS, role(ViewerRole::Owner), "s-owner"),
        ));
        let guest = InputSession::new(desk.clone()).with_own_window_guard(Arc::new(
            OwnWindowGuard::for_process(OURS, role(ViewerRole::Guest), "s-guest"),
        ));
        desk.place(Some(OTHER), Some(OTHER));
        owner.inject(&key_of("ShiftLeft", 1)).unwrap();
        owner.inject(&InputMessage::Down { b: 2 }).unwrap();
        guest.inject(&key_of("KeyW", 1)).unwrap();
        guest.inject(&InputMessage::Down { b: 0 }).unwrap();
        desk.injected.lock().unwrap().clear();
        desk.place(Some(OURS), Some(OURS));
        assert!(guest.held_back(&key(1)));
        let released = desk.injected.lock().unwrap().clone();
        assert_eq!(released.len(), 2, "{released:?}");
        assert!(released
            .iter()
            .any(|e| e.contains("KeyW") && e.contains("d: 0")));
        assert!(released.iter().any(|e| e.contains("Up { b: 0 }")));
        assert!(!released
            .iter()
            .any(|e| e.contains("ShiftLeft") || e.contains("b: 2")));
        assert_eq!(
            *desk.releases.lock().unwrap(),
            0,
            "no release of everything"
        );
        // The owner's session still holds them, and passes.
        assert!(!owner.held_back(&key(1)));
    }

    /// The watch task stops with the session and releases everything when our window
    /// takes the front.
    #[tokio::test]
    async fn the_watch_task_releases_and_stops_with_the_session() {
        let desk = Arc::new(Desk::default());
        let guard = Arc::new(OwnWindowGuard::for_process(
            OURS,
            role(ViewerRole::Guest),
            "s1",
        ));
        let input = Arc::new(InputSession::new(desk.clone()));
        input.inject(&key(1)).unwrap();
        desk.place(Some(OTHER), None);
        let stop = Arc::new(AtomicBool::new(false));
        let task = tokio::spawn(watch_task(
            guard,
            input.clone(),
            desk.clone() as Arc<dyn InputInjector>,
            stop.clone(),
        ));
        let released = || *desk.releases.lock().unwrap();
        tokio::time::sleep(OWN_WINDOW_EVERY * 2).await;
        assert_eq!(released(), 0, "only the key so far");
        desk.place(Some(OURS), None);
        for _ in 0..50 {
            if released() > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(released(), 1, "everything let go, the queue with it");
        stop.store(true, Ordering::SeqCst);
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .expect("stops with the session")
            .expect("no panic");
    }

    /// A [`Desk`] whose window reads wait at a gate while `stuck`, and then `slow` more: a read
    /// behind the input planner's lock, held by an injection that does not come back. What it
    /// returns is what it saw before the wait — as old as the wait.
    #[derive(Default)]
    struct GatedDesk {
        desk: Desk,
        stuck: AtomicBool,
        /// Injections wait at the gate too: an injection stuck on the driver, holding the input
        /// session's gate.
        stuck_inject: AtomicBool,
        gate: crate::offload::tests::Gate,
        slow: StdMutex<Duration>,
    }

    impl InputInjector for GatedDesk {
        fn inject(&self, event: &InputMessage) -> anyhow::Result<()> {
            if self.stuck_inject.load(Ordering::SeqCst) {
                self.gate.wait();
            }
            self.desk.inject(event)
        }
        fn release_all(&self) {
            self.desk.release_all();
        }
        fn window_owner(&self, target: WindowTarget) -> Option<WindowOwner> {
            let seen = self.desk.window_owner(target);
            if self.stuck.load(Ordering::SeqCst) {
                self.gate.wait();
            }
            let slow = *self.slow.lock().unwrap();
            if !slow.is_zero() {
                std::thread::sleep(slow);
            }
            seen
        }
        fn mouse_keys_on(&self) -> Option<bool> {
            self.desk.mouse_keys_on()
        }
    }

    /// The watch between events is stuck reading the front (the planner's lock held): it does not
    /// hold the guard's lock meanwhile, and the guest's next key — whose own read waits too — waits
    /// off the runtime's only worker, so its timers keep going. Once let go, both finish, the key
    /// goes, and the slow read is said.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn a_stuck_window_read_holds_neither_the_guards_lock_nor_the_runtime() {
        let gated = Arc::new(GatedDesk::default());
        gated.desk.place(Some(OTHER), Some(OTHER));
        let guard = Arc::new(OwnWindowGuard::for_process(
            OURS,
            role(ViewerRole::Guest),
            "s1",
        ));
        let input = Arc::new(
            InputSession::new(gated.clone() as Arc<dyn InputInjector>)
                .with_own_window_guard(guard.clone()),
        );
        let ticks = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let t = ticks.clone();
        let ticker = tokio::spawn(async move {
            let mut every = tokio::time::interval(Duration::from_millis(10));
            loop {
                every.tick().await;
                t.fetch_add(1, Ordering::SeqCst);
            }
        });
        // Waits on the test's own thread, never on the runtime's worker.
        let wait_for = |what: &str, cond: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !cond() {
                assert!(Instant::now() < deadline, "timed out waiting for {what}");
                std::thread::sleep(Duration::from_millis(5));
            }
        };

        gated.stuck.store(true, Ordering::SeqCst);
        let (g, d) = (guard.clone(), gated.clone());
        let watching = std::thread::spawn(move || g.watch(&*d, Instant::now()));
        wait_for("the watch's read to hang", &|| {
            gated.gate.waiting.load(Ordering::SeqCst) == 1
        });
        assert!(
            guard.state.try_lock().is_ok(),
            "the guard's lock is not held across a window read"
        );

        let i = input.clone();
        let keyed = tokio::spawn(async move { i.held_back(&key(1)) });
        wait_for("the key's read to hang", &|| {
            gated.gate.waiting.load(Ordering::SeqCst) == 2
        });
        let before = ticks.load(Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(200));
        let after = ticks.load(Ordering::SeqCst);
        assert!(
            after - before >= 2,
            "the runtime stalled while the key waited: {} ticks in 200 ms",
            after - before
        );

        gated.stuck.store(false, Ordering::SeqCst);
        gated.gate.open();
        let held = tokio::time::timeout(Duration::from_secs(5), keyed)
            .await
            .expect("the key's judgement comes back once let go")
            .expect("no panic");
        assert!(!held, "another window in front: the key goes");
        assert!(
            !watching.join().expect("no panic"),
            "ours did not take the front"
        );
        ticker.abort();
    }

    /// KB-3: an injection stuck on the driver holds the input session's gate. The watch between
    /// events, on the runtime's only worker, keeps looking — it does not wait for that gate to know
    /// whether the session still goes — so the runtime's timers keep going; and once the session
    /// is refused the watch ends within a tick or two, the injection still stuck.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn the_watch_neither_waits_for_nor_stalls_on_an_injection_stuck_on_the_driver() {
        let gated = Arc::new(GatedDesk::default());
        gated.desk.place(Some(OTHER), Some(OTHER));
        let guard = Arc::new(OwnWindowGuard::for_process(
            OURS,
            role(ViewerRole::Guest),
            "s1",
        ));
        let input = Arc::new(InputSession::new(gated.clone() as Arc<dyn InputInjector>));
        let ticks = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let t = ticks.clone();
        let ticker = tokio::spawn(async move {
            let mut every = tokio::time::interval(Duration::from_millis(10));
            loop {
                every.tick().await;
                t.fetch_add(1, Ordering::SeqCst);
            }
        });
        // Waits on the test's own thread, never on the runtime's worker; false when out of time.
        let wait_for = |cond: &dyn Fn() -> bool, within: Duration| {
            let deadline = Instant::now() + within;
            while !cond() {
                if Instant::now() >= deadline {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            true
        };

        gated.stuck_inject.store(true, Ordering::SeqCst);
        let i = input.clone();
        let injecting = std::thread::spawn(move || i.inject(&key(1)));
        assert!(
            wait_for(
                &|| gated.gate.waiting.load(Ordering::SeqCst) == 1,
                Duration::from_secs(5)
            ),
            "the injection hangs on the driver"
        );

        let stop = Arc::new(AtomicBool::new(false));
        let watch = tokio::spawn(watch_task(
            guard,
            input.clone(),
            gated.clone() as Arc<dyn InputInjector>,
            stop.clone(),
        ));
        let looked = || gated.desk.asked.lock().unwrap().len();
        let before = ticks.load(Ordering::SeqCst);
        std::thread::sleep(OWN_WINDOW_EVERY * 4 + Duration::from_millis(50));
        let ticked = ticks.load(Ordering::SeqCst) - before;
        let watched = looked();
        input.refuse("test: the session's end is decided");
        let ended = wait_for(&|| watch.is_finished(), Duration::from_secs(2));

        // Let the stuck injection go before judging, so a failure fails rather than hangs.
        gated.stuck_inject.store(false, Ordering::SeqCst);
        gated.gate.open();
        let landed = injecting.join().expect("no panic");
        ticker.abort();
        assert!(
            ticked >= 10,
            "the runtime stalled behind the watch: {ticked} ticks in 450 ms"
        );
        assert!(watched >= 3, "the watch looked {watched} times in 4 ticks");
        assert!(ended, "the watch ends once the session is refused");
        assert!(
            landed.expect("no error"),
            "the event already inside the injector lands"
        );
        input.close();
    }

    /// A guest's key whose read is stuck (the planner's lock), and during the stall one of our
    /// windows takes the front: the stale answer ("another window") is not trusted — read again,
    /// the key is held back. `role_during` flips the viewer's role while it waits.
    fn key_after_a_stuck_read(role_during: &[ViewerRole]) -> Admit {
        let gated = Arc::new(GatedDesk::default());
        gated.desk.place(Some(OTHER), Some(OTHER));
        let cell = role(ViewerRole::Guest);
        let guard = Arc::new(OwnWindowGuard::for_process(OURS, cell.clone(), "s1"));
        gated.stuck.store(true, Ordering::SeqCst);
        let (g, d) = (guard.clone(), gated.clone());
        let keyed = std::thread::spawn(move || g.admit(&key(1), &*d, Instant::now()));
        let deadline = Instant::now() + Duration::from_secs(5);
        while gated.gate.waiting.load(Ordering::SeqCst) == 0 {
            assert!(Instant::now() < deadline, "the key's read hangs");
            std::thread::sleep(Duration::from_millis(5));
        }
        // During the stall: our window takes the front, the role changes as asked.
        gated.desk.place(Some(OURS), Some(OTHER));
        for r in role_during {
            cell.put(*r);
        }
        std::thread::sleep(SLOW_READ + Duration::from_millis(30));
        gated.stuck.store(false, Ordering::SeqCst);
        gated.gate.open();
        keyed.join().expect("no panic")
    }

    #[test]
    fn a_guests_key_after_a_stale_read_is_judged_on_a_fresh_one() {
        assert_eq!(
            key_after_a_stuck_read(&[]),
            Admit::HoldBack { release: true },
            "our window took the front during the stall: held back"
        );
    }

    /// The role changes during a stuck read: judged by the role at the decision. Became the owner:
    /// the key goes, our window in front or not. Owner and back to guest: held back.
    #[test]
    fn a_role_change_during_a_stuck_read_is_judged_by_the_role_at_the_decision() {
        assert_eq!(
            key_after_a_stuck_read(&[ViewerRole::Owner]),
            Admit::Pass,
            "guest -> owner: an owner's key is never held back"
        );
        assert_eq!(
            key_after_a_stuck_read(&[ViewerRole::Owner, ViewerRole::Guest]),
            Admit::HoldBack { release: true },
            "guest -> owner -> guest: a guest's again"
        );
    }

    /// Both reads slow (the planner's lock busy throughout): the windows cannot be known in time,
    /// so a guest's key is held back without beginning a stretch; an owner's goes.
    #[test]
    fn a_guests_key_is_held_back_when_the_windows_cannot_be_read_in_time() {
        let gated = Arc::new(GatedDesk::default());
        gated.desk.place(Some(OTHER), Some(OTHER));
        *gated.slow.lock().unwrap() = SLOW_READ + Duration::from_millis(20);
        let guard = OwnWindowGuard::for_process(OURS, role(ViewerRole::Guest), "s1");
        assert_eq!(
            guard.admit(&key(1), &*gated, Instant::now()),
            Admit::HoldBack { release: false }
        );
        assert!(
            guard.state.lock().unwrap().stretch.is_none(),
            "no stretch begun"
        );
        let owner = OwnWindowGuard::for_process(OURS, role(ViewerRole::Owner), "s2");
        assert_eq!(owner.admit(&key(1), &*gated, Instant::now()), Admit::Pass);
    }

    const MAIN: usize = 0x100;
    const PAIR: usize = 0x200;

    pub(crate) fn trust_guard(cell: RoleCell, trust: &Arc<TrustWindows>) -> OwnWindowGuard {
        OwnWindowGuard::with_trust(OURS, Arc::new(cell), "s1", Arc::clone(trust))
    }

    /// The trust windows (spec §3.4 «Органы доверия»): the pairing request window, and the main
    /// window while the pairing panel is open, take no press, key or text from the owner as the
    /// server says (unsigned) nor from a guest; a session signed by a confirmed owner key reaches
    /// them. The unsigned owner keeps the main window while the panel is closed.
    #[test]
    fn trust_windows_take_input_only_from_a_confirmed_owner_key() {
        let trust = Arc::new(TrustWindows::default());
        trust.set_pair_request(PAIR);
        trust.set_main(MAIN);
        let desk = Desk::default();
        let now = Instant::now();
        let unsigned_owner = trust_guard(RoleCell::fixed_key(ViewerRole::Owner, false), &trust);
        let guest = trust_guard(RoleCell::fixed_key(ViewerRole::Guest, false), &trust);
        let signed_owner = trust_guard(RoleCell::fixed_key(ViewerRole::Owner, true), &trust);

        // The pairing request window: refused to the unsigned owner and to a guest, whatever the
        // input is.
        desk.place_ours(PAIR);
        for e in [
            down(),
            key(1),
            key_of("Enter", 1),
            key_of("Space", 1),
            InputMessage::Wheel {
                dx: 0.0,
                dy: 120.0,
                mode: None,
                game: None,
            },
            InputMessage::Text {
                text: "\n".into(),
                game: None,
            },
            InputMessage::Combo {
                name: "alt_tab".into(),
            },
        ] {
            assert!(
                matches!(unsigned_owner.admit(&e, &desk, now), Admit::HoldBack { .. }),
                "unsigned owner {e:?}"
            );
            assert!(
                matches!(guest.admit(&e, &desk, now), Admit::HoldBack { .. }),
                "guest {e:?}"
            );
            assert_eq!(
                signed_owner.admit(&e, &desk, now),
                Admit::Pass,
                "signed {e:?}"
            );
        }

        // The main window, the panel closed: the unsigned owner's input goes; a guest's does not.
        desk.place_ours(MAIN);
        assert_eq!(unsigned_owner.admit(&down(), &desk, now), Admit::Pass);
        assert!(matches!(
            guest.admit(&down(), &desk, now),
            Admit::HoldBack { .. }
        ));

        // The panel open: the main window is a trust window.
        trust.set_panel_open(true);
        assert!(matches!(
            unsigned_owner.admit(&down(), &desk, now),
            Admit::HoldBack { .. }
        ));
        assert!(matches!(
            unsigned_owner.admit(&key(1), &desk, now),
            Admit::HoldBack { .. }
        ));
        assert_eq!(signed_owner.admit(&down(), &desk, now), Admit::Pass);
        assert_eq!(signed_owner.admit(&key(1), &desk, now), Admit::Pass);

        // Closed again: the unsigned owner's input reaches it.
        trust.set_panel_open(false);
        assert_eq!(unsigned_owner.admit(&down(), &desk, now), Admit::Pass);
        // Another window altogether: everyone's goes.
        desk.place(Some(OTHER), Some(OTHER));
        assert_eq!(guest.admit(&down(), &desk, now), Admit::Pass);
    }

    /// The question of the access reset stops every session's input — the owner's from a confirmed
    /// device too — whatever window is in front, one that cannot be read included, and moves and the
    /// wheel as well; no window is asked and no stretch begins. Releases go. Closed, it is as before.
    #[test]
    fn the_reset_question_stops_every_sessions_input() {
        let trust = Arc::new(TrustWindows::default());
        assert!(!trust.close_question(), "it is not open");
        trust.set_main(MAIN);
        let desk = Desk::default();
        let now = Instant::now();
        let guard = |role, key| trust_guard(RoleCell::fixed_key(role, key), &trust);
        let guest = guard(ViewerRole::Guest, false);
        let unsigned = guard(ViewerRole::Owner, false);
        let signed = guard(ViewerRole::Owner, true);
        let text = InputMessage::Text {
            text: "hi".into(),
            game: None,
        };
        let combo = InputMessage::Combo {
            name: "alt_tab".into(),
        };
        let wheel = InputMessage::Wheel {
            dx: 0.0,
            dy: 120.0,
            mode: None,
            game: None,
        };
        let rel = InputMessage::Rel {
            dx: 1.0,
            dy: 1.0,
            s: Some(1),
            x: None,
            y: None,
        };
        let input = [
            InputMessage::Move { x: 0.5, y: 0.5 },
            rel,
            wheel,
            down(),
            key(1),
            text,
            combo,
        ];
        let releases = [key(0), InputMessage::Up { b: 0 }, InputMessage::ReleaseAll];
        for in_front in [Some(OURS), Some(OTHER), None] {
            *desk.hwnd.lock().unwrap() = MAIN;
            desk.place(in_front, in_front);
            trust.open_question();
            desk.asked.lock().unwrap().clear();
            for guard in [&guest, &unsigned, &signed] {
                for e in &input {
                    let held = Admit::HoldBack { release: false };
                    assert_eq!(guard.admit(e, &desk, now), held, "{in_front:?} {e:?}");
                }
                for e in &releases {
                    assert_eq!(guard.admit(e, &desk, now), Admit::Pass, "{e:?}");
                }
                assert!(lock(&guard.state).stretch.is_none());
            }
            assert!(desk.asked.lock().unwrap().is_empty(), "no window asked");
            assert!(trust.close_question());
            for guard in [&guest, &unsigned, &signed] {
                for e in &input {
                    let moves = matches!(e, InputMessage::Move { .. } | InputMessage::Rel { .. });
                    let goes = moves || in_front != Some(OURS) || !std::ptr::eq(guard, &guest);
                    let went = guard.admit(e, &desk, now) == Admit::Pass;
                    assert_eq!(went, goes, "{in_front:?} {e:?}");
                }
            }
            lock(&guest.state).stretch = None;
        }
    }

    /// The question nobody closed (its page died) holds input back up to its limit only;
    /// past it a press finds no question. Opened again, it has its whole time again.
    #[test]
    fn the_reset_question_ends_by_itself_at_its_limit() {
        let trust = Arc::new(TrustWindows::default());
        let guest = trust_guard(RoleCell::fixed_key(ViewerRole::Guest, false), &trust);
        let desk = Desk::default();
        desk.place(Some(OTHER), Some(OTHER));
        let limit = Duration::from_secs(130);
        for _ in 0..2 {
            let before = Instant::now();
            trust.open_question();
            let after = Instant::now();
            for e in [InputMessage::Move { x: 0.5, y: 0.5 }, down(), key(1)] {
                let admit = |now| guest.admit(&e, &desk, now);
                let held = Admit::HoldBack { release: false };
                assert_eq!(admit(after), held);
                assert_eq!(admit(before + limit - Duration::from_millis(1)), held);
                assert_eq!(admit(after + limit), Admit::Pass, "{e:?}");
            }
            assert!(trust.question_is_open());
            trust.expire_question();
            assert!(!trust.question_is_open(), "past its limit it is over");
            assert!(!trust.close_question(), "a press finds no question");
        }
        trust.open_question();
        assert!(trust.close_question());
    }

    /// The windows at an event's last instant, by the test's word: whose has the front, whose is
    /// under the cursor as it shows, and whose where a move takes it.
    struct Now {
        front: Option<WindowOwner>,
        under: [Option<WindowOwner>; 2],
        mouse_keys: bool,
        reads: u32,
    }

    impl Now {
        fn new(front: Option<WindowOwner>, under: [Option<WindowOwner>; 2]) -> Self {
            Self {
                front,
                under,
                mouse_keys: false,
                reads: 0,
            }
        }
    }

    impl LandingWindows for Now {
        fn owners(&mut self, target: WindowTarget) -> [Option<WindowOwner>; 2] {
            self.reads += 1;
            match target {
                WindowTarget::Foreground => [self.front, None],
                WindowTarget::UnderPress | WindowTarget::UnderCursor => self.under,
            }
        }
        fn mouse_keys_on(&mut self) -> Option<bool> {
            Some(self.mouse_keys)
        }
    }

    fn window(pid: u32) -> Option<WindowOwner> {
        Some(WindowOwner {
            pid,
            no_activate: false,
            hwnd: MAIN,
        })
    }

    fn a_wheel() -> InputMessage {
        InputMessage::Wheel {
            dx: 0.0,
            dy: 120.0,
            mode: None,
            game: None,
        }
    }

    /// At the last instant either pixel being ours is enough, for a press, the wheel and Mouse Keys;
    /// keys go by the front; one pixel that cannot be read does not hide the other; nothing read,
    /// it goes.
    #[test]
    fn at_the_last_instant_either_pixel_is_enough() {
        let guest = OwnWindowGuard::for_process(OURS, role(ViewerRole::Guest), "s1");
        let (other, ours) = (window(OTHER), window(OURS));
        for (under, held) in [
            ([other, None], false),
            ([other, other], false),
            ([ours, None], true),
            ([ours, other], true),
            ([other, ours], true),
            ([None, ours], true),
            ([None, other], false),
            ([None, None], false),
        ] {
            for (event, mouse_keys) in [(down(), false), (a_wheel(), false), (key(1), true)] {
                let mut now = Now::new(other, under);
                now.mouse_keys = mouse_keys;
                let lands = guest.may_land(&event, &mut now);
                assert_eq!(lands, !held, "{under:?} {event:?}");
                assert!(guest.may_land(&InputMessage::Up { b: 0 }, &mut now));
                assert!(guest.may_land(&key(0), &mut now));
            }
        }
        // The on-screen keyboard under either pixel, ours in front.
        let keyboard = other.map(|o| WindowOwner {
            no_activate: true,
            ..o
        });
        for under in [[keyboard, None], [other, keyboard]] {
            for (front, lands) in [(ours, false), (other, true)] {
                let now = &mut Now::new(front, under);
                assert_eq!(guest.may_land(&down(), now), lands, "{under:?}");
            }
        }
    }

    /// The last instant's scope, role and question are those of [`OwnWindowGuard::admit`], read
    /// then; a confirmed owner's session reads no window.
    #[test]
    fn at_the_last_instant_the_role_the_trust_windows_and_the_question_are_read_afresh() {
        let trust = Arc::new(TrustWindows::default());
        trust.set_main(MAIN);
        let cell = Arc::new(RoleCell::fixed_key(ViewerRole::Guest, false));
        let guard = OwnWindowGuard::with_trust(OURS, cell.clone(), "s1", trust.clone());
        let confirmed = trust_guard(RoleCell::fixed_key(ViewerRole::Owner, true), &trust);
        let mut now = Now::new(window(OURS), [window(OURS), None]);
        assert!(!guard.may_land(&down(), &mut now), "a guest");
        cell.put(ViewerRole::Owner);
        assert!(guard.may_land(&down(), &mut now), "the owner by now");
        trust.set_panel_open(true);
        for event in [down(), key(1), a_wheel()] {
            assert!(!guard.may_land(&event, &mut now), "the panel: {event:?}");
        }
        now.reads = 0;
        assert!(confirmed.may_land(&down(), &mut now) && confirmed.may_land(&key(1), &mut now));
        assert_eq!(now.reads, 0, "no window read");
        trust.open_question();
        let mut now = Now::new(window(OTHER), [window(OTHER), None]);
        for guard in [&guard, &confirmed] {
            for event in [down(), key(1), InputMessage::Move { x: 0.5, y: 0.5 }] {
                assert!(!guard.may_land(&event, &mut now), "{event:?}");
            }
            assert!(guard.may_land(&key(0), &mut now));
        }
        trust.close_question();
        assert!(guard.may_land(&down(), &mut now));
    }

    /// The session's end is decided while its input waits in the injector: nothing of it lands from that
    /// moment, whoever's session it is, but its releases.
    #[test]
    fn nothing_of_a_refused_session_lands_at_the_last_instant() {
        for who in [ViewerRole::Guest, ViewerRole::Owner] {
            let guard = Arc::new(OwnWindowGuard::for_process(OURS, role(who), "s1"));
            let session =
                InputSession::new(Arc::new(Desk::default())).with_own_window_guard(guard.clone());
            let mut now = Now::new(window(OTHER), [window(OTHER), None]);
            assert!(guard.may_land(&key(1), &mut now));
            session.refuse("test: the session's end is decided");
            for event in [down(), key(1), InputMessage::Move { x: 0.5, y: 0.5 }] {
                assert!(!guard.may_land(&event, &mut now), "{event:?}");
            }
            for event in [key(0), InputMessage::Up { b: 0 }] {
                assert!(guard.may_land(&event, &mut now), "{event:?}");
            }
        }
    }

    /// A flood held back at its last instant is one line, and what it did not say comes at the end;
    /// a stretch at arrival still begins with its release.
    #[test]
    fn what_is_held_back_at_the_last_instant_is_counted_not_said_one_by_one() {
        let guest = OwnWindowGuard::for_process(OURS, role(ViewerRole::Guest), "s1");
        let mut now = Now::new(window(OURS), [window(OURS), None]);
        let begun = Instant::now();
        for _ in 0..100 {
            assert!(!guest.may_land(&down(), &mut now));
        }
        if begun.elapsed() < LATE_SAY_EVERY {
            assert_eq!(lock(&guest.state).late.total(), 99, "the first was said");
        }
        let desk = Desk::default();
        desk.place(Some(OURS), Some(OURS));
        let begins = Admit::HoldBack { release: true };
        assert_eq!(guest.admit(&key(1), &desk, Instant::now()), begins);
        guest.finish(Instant::now());
        assert_eq!(lock(&guest.state).late.total(), 0, "the rest at the end");
    }

    /// The session hands its guard to the injector with every event.
    #[test]
    fn the_injector_gets_the_sessions_guard() {
        #[derive(Default)]
        struct Asks(StdMutex<Vec<Option<bool>>>);
        impl InputInjector for Asks {
            fn inject(&self, _: &InputMessage) -> anyhow::Result<()> {
                unreachable!("handed over with the guard")
            }
            fn inject_guarded(
                &self,
                event: &InputMessage,
                _: &crate::traits::InputScope,
                own: Option<Arc<dyn OwnWindows>>,
            ) -> anyhow::Result<()> {
                let mut now = Now::new(window(OURS), [None, None]);
                let lands = own.map(|own| own.may_land(event, &mut now));
                self.0.lock().unwrap().push(lands);
                Ok(())
            }
            fn release_all(&self) {}
        }
        let asks = Arc::new(Asks::default());
        for (who, lands) in [(ViewerRole::Guest, false), (ViewerRole::Owner, true)] {
            let guard = Arc::new(OwnWindowGuard::for_process(OURS, role(who), "s1"));
            let session = InputSession::new(asks.clone()).with_own_window_guard(guard);
            session.inject(&key(1)).unwrap();
            assert_eq!(asks.0.lock().unwrap().pop(), Some(Some(lands)));
            session.release_own("test");
            assert_eq!(asks.0.lock().unwrap().pop(), Some(Some(true)), "a release");
        }
        InputSession::new(asks.clone()).inject(&key(1)).unwrap();
        assert_eq!(asks.0.lock().unwrap().pop(), Some(None), "no guard");
    }

    /// Our window goes and comes back between two looks of the watch: what was typed meanwhile, into
    /// another window or one that cannot be read, may still wait in the injector's queue, so the
    /// next look releases again. A click beside our window while it has the front does not.
    #[test]
    fn what_was_typed_between_two_looks_is_released_at_the_next() {
        let desk = Desk::default();
        let guard = OwnWindowGuard::for_process(OURS, role(ViewerRole::Guest), "s1");
        let now = Instant::now();
        desk.place(Some(OURS), Some(OURS));
        assert!(guard.watch(&desk, now));
        for away in [Some(OTHER), None] {
            assert!(!guard.watch(&desk, now), "it is still there");
            for e in [
                key(1),
                InputMessage::Text {
                    text: "hi".into(),
                    game: None,
                },
                InputMessage::Combo {
                    name: "alt_tab".into(),
                },
            ] {
                desk.place(away, away);
                assert_eq!(guard.admit(&e, &desk, now), Admit::Pass);
                desk.place(Some(OURS), Some(OURS));
                assert!(guard.watch(&desk, now), "{away:?} {e:?}: released again");
            }
            desk.place(Some(OURS), Some(OTHER));
            assert_eq!(guard.admit(&down(), &desk, now), Admit::Pass);
            assert!(!guard.watch(&desk, now), "a click beside it");
            assert_ne!(guard.admit(&key(1), &desk, now), Admit::Pass);
            assert!(!guard.watch(&desk, now), "a key held back");
            desk.place(Some(OURS), Some(OURS));
        }
    }

    /// Our window comes to the front and goes at every tick of the watch, two hundred times: each
    /// time everything is let go, a guest's keys are held back while it is there and go while it is
    /// not, nothing stays noted as held, and the session never ends. With no window of ours in
    /// front not one event is lost and nothing is released.
    #[tokio::test(start_paused = true)]
    async fn a_window_coming_and_going_every_tick_ends_and_loses_nothing() {
        let desk = Arc::new(Desk::default());
        desk.place(Some(OTHER), Some(OTHER));
        let guest = role(ViewerRole::Guest);
        let guard = Arc::new(OwnWindowGuard::for_process(OURS, guest, "s1"));
        let input = InputSession::new(desk.clone()).with_own_window_guard(guard.clone());
        let input = Arc::new(input);
        let stop = Arc::new(AtomicBool::new(false));
        let watch = watch_task(guard, input.clone(), desk.clone(), stop.clone());
        let watch = tokio::spawn(watch);
        let send = |e: InputMessage| {
            let held = input.held_back(&e);
            if !held {
                assert!(input.inject(&e).expect("injected"), "the session goes on");
            }
            !held
        };
        let releases = || *desk.releases.lock().unwrap();
        tokio::time::sleep(OWN_WINDOW_EVERY / 2).await;
        // Elsewhere: everything goes.
        for _ in 0..200 {
            assert!(
                send(key(1)) && send(down()) && send(InputMessage::Up { b: 0 }) && send(key(0))
            );
            tokio::time::sleep(OWN_WINDOW_EVERY).await;
        }
        assert_eq!(desk.injected.lock().unwrap().len(), 800, "not one lost");
        assert_eq!(releases(), 0);
        for n in 1..=200 {
            assert!(send(key(1)) && send(down()), "round {n}: it goes");
            desk.place(Some(OURS), Some(OURS));
            tokio::time::sleep(OWN_WINDOW_EVERY).await;
            assert_eq!(releases(), n, "round {n}: let go");
            // Nothing is left for the session's own release.
            let before = desk.injected.lock().unwrap().len();
            assert!(!send(key(1)) && !send(down()), "round {n}: held back");
            assert_eq!(desk.injected.lock().unwrap().len(), before, "round {n}");
            desk.place(Some(OTHER), Some(OTHER));
            tokio::time::sleep(OWN_WINDOW_EVERY).await;
            assert!(input.is_active() && !watch.is_finished());
        }
        assert!(send(key(1)), "and it goes on");
        stop.store(true, Ordering::SeqCst);
        tokio::time::sleep(OWN_WINDOW_EVERY * 2).await;
        assert!(watch.is_finished());
    }
}
