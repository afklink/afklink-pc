//! Places: the PC's monitors and the game places of the owner's list as the viewer sees them inside
//! one session — which ones it may switch between, which one is active — and the switch itself (the
//! contract's `places.ts`, ten rules; `afklink_protocol::places` for the wire).
//!
//! ## The model
//!
//! One [`PlacesCell`] per session. Its state, under one lock:
//!
//! - `capable` — the session is served places: the build serves them ([`PLACES_ENABLED`], or a
//!   test's own switch) and its offer is not empty — a screen session's holds the primary.
//!   Decided afresh by every caller (`PlacesCell::refresh`: the heartbeat, a select, a query, a
//!   look). Without it a `pls` or a `plq` is ignored, and the heartbeat says no `pl`.
//! - `rev`/`announced` — the revision, raised whenever the `pl` this session would get differs from
//!   the last one it stood for (rule 3).
//! - `offered` — the ONE rule of what a session is offered ([`offer`], made only in `refresh`): a
//!   screen session (game-only not applied) its monitors — the primary, then the lowest-numbered, at
//!   most eight, numbered 1..k — and every slot of the game list; a game session every slot and
//!   nothing else. The monitors are read every [`LIST_EVERY`] off the runtime, with the game list
//!   the window table was refreshed with in the same read ([`Listed`]); a read during a switch is
//!   taken when it ends. An
//!   unreadable game list is no game: a game session is offered nothing — black, no `pl`, no launch.
//! - `choice` — the active place ([`Target`]); `target` and the generation — what the capture is
//!   made for ([`PlacesCell::capture_target`], the ONE rule of what the active place captures). A
//!   frame passes to the encoder only while its capture's generation is the one in force
//!   (`crate::game::SessionCapture::admits_frames`), so no frame of the old place passes after a
//!   switch began — between two slots too. The start place (rule 4): a screen session's primary; a
//!   game session's first slot whose window is open, else its first slot, else black. A change of
//!   kind, and an active place left out of the offer, move the session there.
//! - stills (rule 11) — what one may be taken of ([`PlacesCell::still_target`], the ONE rule, beside
//!   `capture_target`): a place of `offered` only, resolved as the session's own capture resolves
//!   it; `pl.st` only where the session answers them ([`PlacesCell::with_stills`],
//!   `crate::stills`). While a switch is under way no capture is opened of the place left or entered,
//!   and one opened beside the session's own is not kept once that has stopped
//!   ([`PlacesCell::capture_stopped`]).
//! - `armed` — whether the session counts for the closed-window rule: armed by an accepted select,
//!   or [`START_RULE_GRACE`] after `input` opened unless the viewer agreed to offer the choice;
//!   its armed place is the one it is on or switching to ([`PlacesCell::armed_slot`], read by
//!   `crate::game_access::GameAccess::helper_sessions`).
//! - `switch` — none, **selected** (`s = Some`: a `pls` accepted) or **implicit** (`s = None`: the
//!   active monitor gone, another primary, places off while another monitor was active). One
//!   deadline, [`SWITCH_WITHIN`]. It ends on the first keyframe of its generation at the encoder.
//!   It fails on a start error, on a fall-back to the primary, or on the deadline with no first
//!   frame: a selected one goes back to the place it came from if it is still offered, else to the
//!   primary, and is answered `failed` at once. Either way the gate opens when it ends.
//! - `outbox` — the `pl` messages, in order, at most [`OUTBOX_MAX`] (the oldest dropped: each one
//!   carries the whole state), sent by the one sender task ([`places_task`]).
//! - `input_open` — the `input` channel is open; nothing is queued while it is closed, and the state
//!   goes once it opens.
//!
//! **The input gate**: from a switch's start to its end the messages that inject input are
//! discarded ([`PlacesCell::input_target`], read with the active monitor's rectangle in one look).
//! Held input is released at the start: by the event task on its own acceptance, through
//! [`PlacesCell::take_release`] for every other start.
//!
//! **A `pls` while a switch is under way** is refused `failed` at once with the state. A select of
//! the active place is answered at once. Nothing waits for later.
//!
//! **The session's monitor unplugged**: the capture's restart falls back to the primary, and its
//! own enumeration ran without that monitor — so [`PlacesCell::capture_fell_back`] drops it from
//! `offered` there and then, and one `pl` carries both the shorter list and the new active place.
//! A list read that began before that drop is ignored.
//!
//! With the build's switch off the cell does no work at all: every entry returns before its lock.
//!
//! ## Threads and locks
//!
//! `state` is a short critical section (no wait, no Win32 call, no channel send inside); it reads the
//! session's capture-mode cell and the window table's state inside it — the order is this cell,
//! then the mode cell or the table, and nothing takes them the other way. The session's input
//! (`crate::input_session::InputSession`) reads [`PlacesCell::window_place`] under its own state
//! lock: that lock, then this one, taken one after the other — this cell never takes the input's.
//! `generation`, `switching` and `release_due` are atomics the encode loop
//! reads per frame and the event task per message. The monitor list is read by the injected lister
//! on a blocking thread (`spawn_blocking`), never under a lock; a read past [`LIST_WITHIN`] is said
//! once and no other starts until it returns. A `pl` waits at most [`SEND_WITHIN`] for room in the
//! peer's control queue, outside the lock.

use std::collections::hash_map::DefaultHasher;
use std::collections::VecDeque;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use afklink_protocol::{
    is_place_text, AgentDataMessage, GameHeartbeat, GamePlace, GameRule, GameWindowState,
    InputMessage, MonitorPlace, Place, PlaceGame, PlaceGaveUp, PlaceInputHold, PlaceList,
    PlaceRefusal, PlaceState, PlaceStates, WindowList, WindowListEntry, WindowListRefusal,
    WindowPlace, APP_MAX, MONITORS_MAX, MONITOR_NUMBER_MAX, MONITOR_PIXELS_MAX, NAME_MAX,
    ORIGIN_MAX, PLACES_MESSAGE_BYTES, TITLE_MAX, WINDOW_LIST_MAX, WINDOW_PIXELS_MAX,
    WINDOW_PLACES_MAX,
};
use afklink_transport::PeerControl;
use tokio::sync::{mpsc, Notify};

use crate::config::GAMES_MAX;
use crate::game::{
    CaptureModeCell, GameLaunch, GameStatus, HelperLaunch, OtherWindow, OtherWindows, ScreenRect,
    SlotState, SlotTarget, WindowSource, WindowTable,
};
use crate::game_access::{ListedGame, RoleCell};
use crate::stills::{Crossed, StillPlaces, StillTarget};
use crate::sync::lock;
use crate::traits::MonitorTarget;

/// Whether this build serves places: off. The switch is turned on by the commit that releases the
/// feature; tests turn it on for a session of their own ([`PlacesCell::new`]). On, a session's input
/// follows its chosen monitor (pointer coordinates and the cursor planner on that monitor's
/// rectangle), so a switched picture takes the clicks meant for it. Off, a session behaves exactly
/// as before places existed — no heartbeat `pl`, no list read, no `pl` sent, no task, no lock
/// taken; a `pls` or a `plq` (which no viewer sends without having seen `pl`) is ignored.
pub const PLACES_ENABLED: bool = true;

/// The deadline of a switch, from its start to its end: the encode thread's next look, the
/// capture's start, its first frame, its keyframe at the encoder. Measured on the stand (spec
/// §10.1): a monitor capture starts in 47–102 ms and delivers its first frame 6–21 ms after. Past it
/// with no first frame the switch fails; with one, it ends without its keyframe (frames withheld by
/// drain mode or encode errors; the viewer waits for a decoded keyframe in any case). Answered well
/// inside the viewer's 5 s wait.
pub const SWITCH_WITHIN: Duration = Duration::from_millis(2_500);

/// How often [`places_task`] looks at the switch's deadline, whatever the encode thread is doing.
pub const TICK_EVERY: Duration = Duration::from_millis(200);

/// The `pl` messages waiting to be sent, at most; past it the oldest is dropped.
pub const OUTBOX_MAX: usize = 16;

/// The stopped captures remembered for the stills, at most ([`State::stopped`]): a still's capture
/// is looked at every 100 ms, so far fewer are waiting to be seen.
const STOPPED_MAX: usize = 16;

/// The generations whose capture's subject is remembered, at most ([`State::shown`]): selects can go
/// on while one capture runs. Past it the second oldest goes: the oldest is the one that runs
/// ([`PlacesCell::capture_started`]), and one still to be started is made for the newest.
pub(crate) const SHOWN_MAX: usize = 32;

/// How often a capable session reads the monitor list again, to see monitors connected, removed or
/// re-arranged.
pub const LIST_EVERY: Duration = Duration::from_secs(3);

/// A list read that has not returned in this long is said once (the display configuration has no
/// timeout); no other read starts until it returns.
pub const LIST_WITHIN: Duration = Duration::from_secs(5);

/// The longest wait for room in the peer's control queue for a `pl`.
pub const SEND_WITHIN: Duration = Duration::from_secs(2);

/// How long after `input` opens a session counts for the closed-window rule without a `pls`
/// (`PLACE_LIMITS.startRuleGraceMs`): a viewer that remembers another place gets there first.
pub const START_RULE_GRACE: Duration = Duration::from_secs(5);

/// One monitor as the platform lists it, without anything a program on the PC wrote (no names).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MonitorFacts {
    /// The capture's id for it: a keyed hash of its display device path, `[0-9a-f]`.
    pub id: String,
    /// The id names this monitor again after a re-arrangement or a reboot.
    pub id_stable: bool,
    /// 1-based, unique within the list.
    pub number: u32,
    /// Physical pixels on the virtual desktop, origin at the primary's top-left.
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub primary: bool,
}

/// Which monitor a monitor capture starts on.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub enum MonitorChoice {
    /// The primary monitor, as every capture did before monitors could be chosen.
    #[default]
    Primary,
    /// The monitor with this capture id (`MonitorFacts::id`).
    Monitor(String),
}

impl MonitorChoice {
    /// For a log line.
    pub fn describe(&self) -> String {
        match self {
            Self::Primary => "the primary".to_string(),
            Self::Monitor(id) => format!("monitor {id}"),
        }
    }
}

/// What a session's place captures: a monitor, a slot of the game list (the window the PC-wide
/// `crate::game::WindowTable` puts in it; none is black frames), a window a screen session picked
/// (rule 8), or black — a game session offered nothing.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Target {
    Monitor(MonitorChoice),
    /// The slot's id (`crate::config::GameWindowSlot::id`).
    Slot(String),
    /// The picked window's token in this session.
    Picked(String),
    Black,
}

impl Target {
    /// The primary monitor: a screen session's start place, and every session's with places off.
    pub const PRIMARY: Self = Self::Monitor(MonitorChoice::Primary);

    /// For a log line: a slot by its id, never its name.
    pub fn describe(&self) -> String {
        match self {
            Self::Monitor(m) => m.describe(),
            Self::Slot(id) => format!("slot {id}"),
            Self::Picked(token) => format!("picked window {token}"),
            Self::Black => "black frames (no place)".to_string(),
        }
    }
}

impl Default for Target {
    fn default() -> Self {
        Self::PRIMARY
    }
}

/// Reads the monitor list: blocking (Win32 and the display configuration), so only ever on a
/// thread of its own.
pub type MonitorLister = Arc<dyn Fn() -> anyhow::Result<Vec<MonitorFacts>> + Send + Sync>;

/// One read of what a session's places are made from, on the places task's blocking thread: the
/// monitors (`Err`: why they could not be read), and the game list the window table was just
/// refreshed with — so the slots offered and the table always come from the same read. The games
/// are taken whatever became of the monitors. A monitor list alone carries no game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub monitors: Result<Vec<MonitorFacts>, String>,
    pub games: Vec<ListedGame>,
}

impl From<Vec<MonitorFacts>> for Listed {
    fn from(monitors: Vec<MonitorFacts>) -> Self {
        Self {
            monitors: Ok(monitors),
            games: Vec::new(),
        }
    }
}

/// Reads a [`Listed`]: blocking, so only ever on a thread of its own.
pub type PlacesLister = Arc<dyn Fn() -> anyhow::Result<Listed> + Send + Sync>;

/// Where a session's game places are captured from: the PC-wide window table, and the policy's
/// list a slot capture refreshes it with (`crate::game::SlotTarget::games`); and what the desktop
/// app says of each game's helper — whether the PC can launch it now, for its `rule`.
#[derive(Clone)]
pub struct GamesSource {
    pub table: Arc<WindowTable>,
    pub policy: Arc<dyn Fn() -> Vec<ListedGame> + Send + Sync>,
    /// The policy's list is read and empty (`crate::game_access::GamePolicy::no_game`).
    pub no_game: Arc<dyn Fn() -> bool + Send + Sync>,
    pub launch: Arc<HelperLaunch>,
}

/// One read of a session's offered game places ([`PlacesCell::states`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotStates {
    /// The heartbeat's `ps`: the state of each offered game place that is not open.
    pub ps: PlaceStates,
    /// The active place is a slot whose game's launch is under way (the legacy `game.launching`).
    pub launching: bool,
    /// Why the PC gave the active place's launch up, with the place ([`gave_up_of`]); a launcher
    /// that does not open has no reason.
    pub gave_up: Option<(String, PlaceGaveUp)>,
}

/// `hb.gave_up`: the reason [`PlacesCell::states`] read, only while the place it was read for is
/// still `active` in the revision sent with it ([`PlacesCell::placed`]).
pub(crate) fn gave_up_of(
    read: Option<(String, PlaceGaveUp)>,
    active: Option<&str>,
) -> Option<PlaceGaveUp> {
    read.filter(|(slot, _)| Some(slot.as_str()) == active)
        .map(|(_, why)| why)
}

/// An armed session's place when it is a game slot ([`PlacesCell::armed_slot`]). Its game is
/// found by the slot's id in the list in force when it is read, never by a position kept here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArmedSlot {
    pub slot: String,
    /// The window it shows: the one filling it, else its game's launcher window under the launcher
    /// rule — handle and process (`WindowTable::shown_window`).
    pub window: Option<(usize, u32)>,
    /// `window` is the game's own, not its launcher's, and the windows could be read
    /// (`WindowTable::verdict`).
    pub own_window: bool,
    /// No window and no process of its own: what the closed-window rule acts on (`starting` is not).
    pub closed: bool,
}

pub(crate) type LaunchRequest = (String, Instant, Instant);

/// One place offered to the session.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Offered {
    /// The id the viewer knows it by.
    place: String,
    /// What a capture of it starts on.
    target: Target,
    /// A monitor: 1..k over the monitors offered, in the platform's order of numbers, and where it
    /// is. Zero for a slot.
    number: u32,
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    primary: bool,
    /// A slot: its game's position and its own among the game's, from 1, and its name.
    slot: Option<(u32, u32, Option<String>)>,
}

impl Offered {
    fn wire(&self) -> Place {
        match &self.slot {
            None if matches!(self.target, Target::Picked(_)) => Place::Window(WindowPlace {
                id: self.place.clone(),
                w: self.w,
                h: self.h,
            }),
            Some((g, n, name)) => Place::Game(GamePlace {
                id: self.place.clone(),
                g: *g,
                n: *n,
                name: name.clone(),
                w: None,
                h: None,
            }),
            None => Place::Monitor(MonitorPlace {
                id: self.place.clone(),
                n: self.number,
                w: self.w,
                h: self.h,
                x: self.x,
                y: self.y,
                primary: self.primary,
            }),
        }
    }
}

/// Where one viewer message goes ([`PlacesCell::input_target`]): what it was admitted for, handed
/// on with it to where its scope is chosen (`crate::input_session::InputSession::inject_to`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InputTarget {
    /// A switch is under way: the message is discarded, not injected.
    Discard,
    /// Today's mapping: the primary, or the game's window in game scope.
    #[default]
    Desktop,
    /// A screen session's active place is a game's window: the game scope with the window the
    /// capture shows ([`PlacesCell::window_place`]); never the desktop, also if the place moved
    /// before the scope is read.
    Window,
    /// The active place: a monitor other than the primary.
    Monitor(MonitorTarget),
}

/// The input's view of the active monitor `number` at `(x, y)`, `w`×`h`: `None` when its far edges
/// do not fit the desktop's coordinates, or it is empty.
fn monitor_target(number: u32, x: i32, y: i32, w: u32, h: u32) -> Option<MonitorTarget> {
    let right = i32::try_from(i64::from(x) + i64::from(w)).ok()?;
    let bottom = i32::try_from(i64::from(y) + i64::from(h)).ok()?;
    let rect = ScreenRect {
        left: x,
        top: y,
        right,
        bottom,
    };
    (!rect.is_empty()).then_some(MonitorTarget { number, rect })
}

/// An input target for the log.
fn describe_target(target: InputTarget) -> String {
    match target {
        InputTarget::Desktop => "the primary (or the game's window in game scope)".to_string(),
        InputTarget::Monitor(t) => format!("monitor {} {}", t.number, t.rect),
        InputTarget::Window => "the game window the place shows".to_string(),
        InputTarget::Discard => "nothing".to_string(),
    }
}

/// Whether `m` injects input: what the gate discards during a switch. `ra` passes (releasing again
/// is harmless), and the viewer's reports are no input.
fn injects(m: &InputMessage) -> bool {
    matches!(
        m,
        InputMessage::Move { .. }
            | InputMessage::Rel { .. }
            | InputMessage::Wheel { .. }
            | InputMessage::Down { .. }
            | InputMessage::Up { .. }
            | InputMessage::Key { .. }
            | InputMessage::Text { .. }
            | InputMessage::Combo { .. }
    )
}

/// What a select came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Selected {
    /// The session is served no places: nothing done, nothing sent.
    Ignored,
    /// Refused at once; the answer is queued. The picture never changed.
    Refused(PlaceRefusal),
    /// The place is the active one already: answered at once, nothing replaced.
    Answered,
    /// Accepted: the gate is closed; the caller releases all held input now.
    Accepted,
}

/// Whether a session counts for the closed-window rule (rule 7).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Arming {
    #[default]
    No,
    /// `input` opened: armed once this instant passes ([`START_RULE_GRACE`]).
    Grace(Instant),
    /// The viewer offered the choice: only an accepted select can arm the session now.
    Choosing,
    /// By an accepted select, or the grace passed.
    Armed,
}

/// The switch under way.
#[derive(Debug)]
struct Switch {
    /// The viewer's `pls.s`; `None` for an implicit switch (a change without a select).
    s: Option<u32>,
    to: Target,
    from: Target,
    /// The capture generation it waits on.
    gen: u64,
    accepted_at: Instant,
    /// A frame of its capture came.
    framed: bool,
    /// What the session captured when it began, as a still's targets.
    left: Vec<StillTarget>,
}

/// What a capture for one generation is of, as a still's targets.
#[derive(Debug)]
struct Shown {
    gen: u64,
    target: Target,
    /// As last known, kept past the place's leaving the offer. A game place's window may change
    /// under the capture: the one before is kept too, and so is the primary a capture fell back to.
    stills: Vec<StillTarget>,
}

#[derive(Debug, Default)]
struct State {
    /// Served places now, as last decided.
    capable: bool,
    /// Per session, from 0, raised on every change of the list or the active place (rule 3).
    rev: u32,
    /// The list and the active place the revision stands for.
    announced: Option<(u64, String)>,
    /// The platform's list last taken (`None` before the first), less a monitor a capture fell back
    /// from.
    listed: Option<Vec<MonitorFacts>>,
    /// A changed read during a switch — the monitors that stand, and the games — taken when it ends.
    deferred: Option<(Option<Vec<MonitorFacts>>, Vec<ListedGame>)>,
    /// When a capture's fall-back last dropped a monitor: a read that began before is ignored.
    dropped_at: Option<Instant>,
    offered: Vec<Offered>,
    /// The kind the offer was last made for (`true`: a game session); `None` before the first look.
    game: Option<bool>,
    /// What the offer is made from changed (a list read, a monitor dropped): made again at the next
    /// look.
    reoffer: bool,
    /// The game list of the last read taken; none while it cannot be read.
    games: Vec<ListedGame>,
    /// Whether the PC can launch each game now, by list position, as the cell was made with and
    /// the last heartbeat took it ([`PlacesCell::heartbeat`]): what `place_games` reads, so a `pl`
    /// and its revision agree.
    launchable: [bool; GAMES_MAX],
    /// Whether the session counts for the closed-window rule (rule 7).
    armed: Arming,
    /// Slot, vacancy, and when the select was accepted.
    launch_requests: Vec<LaunchRequest>,
    /// The token the primary goes by when its id is not stable; made once per session.
    primary_token: String,
    /// The active place.
    choice: Target,
    /// What the capture should capture now: the choice, or a switch's target.
    target: Target,
    switch: Option<Switch>,
    /// What the session's own capture is of, by the generation it is made for, oldest first: from
    /// the capture that runs, which may be made for an earlier one than is in force now.
    shown: VecDeque<Shown>,
    /// What the session's own capture was of, and when it stopped: one entry a target, at most
    /// [`STOPPED_MAX`], the oldest dropped.
    stopped: Vec<(StillTarget, Instant)>,
    outbox: VecDeque<PlaceList>,
    input_open: bool,
    /// Where the last input admitted was mapped ([`PlacesCell::input_target`]), for its line on a
    /// change.
    input_target: InputTarget,
    /// The windows this session picked, oldest first: at most [`WINDOW_PLACES_MAX`] (rule 8).
    picks: Vec<Pick>,
    /// The last enumeration of the PC's other windows, with the tokens handed for them.
    windows: Windows,
    /// `wlq`s waiting for the next enumeration, by `s`; and the `wl` answers to send, in order:
    /// each at most [`OUTBOX_MAX`], the oldest dropped.
    wl_queries: Vec<u32>,
    wl_out: Vec<WindowList>,
    /// A `denied` answer was said since the session's kind last changed.
    wl_denied_said: bool,
}

impl State {
    fn primary(&self) -> Option<&Offered> {
        self.offered.iter().find(|o| o.primary)
    }

    /// `target` is offered as the list stands.
    fn has(&self, target: &Target) -> bool {
        match target {
            Target::Monitor(MonitorChoice::Primary) => self.primary().is_some(),
            Target::Black => false,
            _ => self.offered.iter().any(|o| &o.target == target),
        }
    }

    /// The number the viewer knows monitor `target` by, for a log line.
    fn number(&self, target: &Target) -> Option<u32> {
        match target {
            Target::Monitor(MonitorChoice::Primary) => self.primary(),
            _ => self.offered.iter().find(|o| &o.target == target),
        }
        .map(|o| o.number)
    }

    /// `pl.games`: every game of the list, while the list holds its game places. The effective
    /// `rule` is decided here: `launch` while the setting says so and the PC can launch the game
    /// now (`launchable`, the desktop app's word); `launcher` while the setting says so, its
    /// launcher binding is usable and the PC can open it now (the same word); else `none`.
    fn place_games(&self) -> Option<Vec<PlaceGame>> {
        self.offered.iter().any(|o| o.slot.is_some()).then(|| {
            (1..)
                .zip(self.games.iter().enumerate())
                .map(|(g, (position, game))| PlaceGame {
                    g,
                    name: game
                        .shown
                        .name
                        .clone()
                        .filter(|t| is_place_text(t, NAME_MAX)),
                    rule: match self.launchable.get(position) == Some(&true) {
                        true if game.shown.launch => GameRule::Launch,
                        true if game.launcher.is_some() => GameRule::Launcher,
                        _ => GameRule::None,
                    },
                })
                .collect()
        })
    }
}

/// One session's places. See the module.
pub struct PlacesCell {
    session: String,
    enabled: bool,
    /// The session's capture mode: the access decision for this viewer. `None` for a session that
    /// has no monitor (the media-only host).
    modes: Option<Arc<CaptureModeCell>>,
    /// The viewer's role, for the line that says a viewer other than the owner moved to another
    /// monitor.
    role: Option<Arc<RoleCell>>,
    /// Where the game places come from; without it no game place is offered.
    games: Option<GamesSource>,
    /// This session answers `sq` (rule 11): `pl.st`. Set only by [`Self::with_stills`].
    stills: bool,
    state: Mutex<State>,
    /// Raised on every change of the capture target.
    generation: AtomicU64,
    /// A switch is under way: the input gate is closed.
    switching: AtomicBool,
    /// A switch began outside the event task's select: the event task releases all held input
    /// ([`Self::take_release`]).
    release_due: AtomicBool,
    release: Notify,
    /// Input discarded during the switch under way. A count only, never content.
    discarded: AtomicU64,
    /// Wakes [`places_task`]: the outbox has something.
    outbox_ready: Notify,
    /// Wakes the heartbeat: the capability or the revision changed.
    beat: Notify,
}

/// The token an unstable primary goes by in one session.
fn session_token() -> String {
    random_hex(12).map_or_else(
        || {
            tracing::debug!(
                "places: no OS randomness for the primary's session token; a fixed one"
            );
            "primary".to_string()
        },
        |hex| format!("s-{hex}"),
    )
}

/// `bytes` random bytes in hex; `None` without the OS's randomness. A window's token is 8 of them
/// (`PLACE_LIMITS.windowIdMax`: 16 characters).
fn random_hex(bytes: usize) -> Option<String> {
    let mut buf = vec![0u8; bytes];
    getrandom::getrandom(&mut buf).ok()?;
    Some(buf.iter().map(|b| format!("{b:02x}")).collect())
}

/// The ONE rule of what a session is offered (rule 1), made only by `PlacesCell::refresh`: a screen
/// session its monitors ([`offer_monitors`]) and every slot of the list, game by game; a game
/// session every slot and nothing else.
fn offer(
    game: bool,
    monitors: Option<&[MonitorFacts]>,
    games: &[ListedGame],
    picks: &[Pick],
    primary_token: &str,
    sid: &str,
) -> Vec<Offered> {
    let mut out = match monitors {
        Some(monitors) if !game => offer_monitors(monitors, primary_token, sid),
        _ => Vec::new(),
    };
    for (g, entry) in (1..).zip(games) {
        for (n, (i, id)) in (1..).zip(entry.slots.iter().enumerate()) {
            // Filtered here, so the revision's print is of what goes on the wire.
            let name = entry.shown.slot_names.get(i).cloned().flatten();
            let name = name.filter(|t| is_place_text(t, NAME_MAX));
            out.push(Offered {
                place: id.clone(),
                target: Target::Slot(id.clone()),
                number: 0,
                x: 0,
                y: 0,
                w: 0,
                h: 0,
                primary: false,
                slot: Some((g, n, name)),
            });
        }
    }
    // A screen session's picked windows, last (rule 8); never a game session's.
    for pick in picks.iter().filter(|_| !game) {
        out.push(Offered {
            place: pick.entry.id.clone(),
            target: Target::Picked(pick.entry.id.clone()),
            number: 0,
            x: 0,
            y: 0,
            w: pick.entry.w,
            h: pick.entry.h,
            primary: false,
            slot: None,
        });
    }
    out
}

/// How often at most the PC's other windows are enumerated for one session (rule 8).
pub const WINDOWS_EVERY: Duration = Duration::from_secs(1);

/// Lists the PC's other windows for `wl` ([`crate::game::WindowSource::other_windows`]): blocking,
/// so only ever on a thread of its own.
pub type WindowsLister = Arc<dyn Fn() -> Result<OtherWindows, String> + Send + Sync>;

/// A window this session was handed in `wl`, or picked: the window and its entry, whose `id` is
/// its token in both.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Pick {
    hwnd: usize,
    pid: u32,
    entry: WindowListEntry,
}

/// The last enumeration of the PC's other windows for this session: when it was made, the windows
/// handed with their entries, and whether any were left out.
#[derive(Debug, Default)]
struct Windows {
    at: Option<Instant>,
    handed: Vec<Pick>,
    cut: bool,
}

/// `text` as the contract's text rule takes it (`isPlaceText`): control characters and direction
/// controls removed, the white space it trims (the byte order mark too) trimmed, shortened by whole
/// code points to `max` UTF-16 units and trimmed again; none when nothing visible is left. One rule
/// for a window's title and its program's name.
fn wire_text(text: &str, max: usize) -> Option<String> {
    let space = |c: char| c.is_whitespace() || c == '\u{feff}';
    let direction =
        |c: char| ('\u{202a}'..='\u{202e}').contains(&c) || ('\u{2066}'..='\u{2069}').contains(&c);
    let clean: String = text
        .chars()
        .filter(|&c| !c.is_control() && !direction(c))
        .collect();
    let mut units = 0;
    let cut: String = (clean.trim_matches(space).chars())
        .take_while(|c| {
            units += c.len_utf16();
            units <= max
        })
        .collect();
    let cut = cut.trim_matches(space);
    is_place_text(cut, max).then(|| cut.to_string())
}

/// The `wl` answering `re` to a session that is not a screen session: `denied`, an empty list.
fn denied(re: u32) -> WindowList {
    WindowList {
        re,
        list: Vec::new(),
        cut: false,
        err: Some(WindowListRefusal::Denied),
    }
}

/// `item` queued last, the oldest dropped past [`OUTBOX_MAX`] (rule 8: a viewer takes only the
/// answer to its latest `wlq`); whether one was.
fn queue<T>(queue: &mut Vec<T>, item: T) -> bool {
    queue.push(item);
    let over = queue.len() > OUTBOX_MAX;
    if over {
        queue.remove(0);
    }
    over
}

/// The places a platform list offers: monitors with a stable id, and the primary always (by
/// `primary_token` when its id is not stable); a monitor outside the contract's bounds is left out
/// with a warning; at most [`MONITORS_MAX`] — the primary, then the lowest-numbered. Kept in the
/// list's order, numbered 1..k in the order of the platform's numbers.
fn offer_monitors(monitors: &[MonitorFacts], primary_token: &str, sid: &str) -> Vec<Offered> {
    let mut out = Vec::with_capacity(monitors.len());
    for m in monitors {
        if !m.id_stable && !m.primary {
            tracing::debug!(
                session = sid,
                number = m.number,
                "places: monitor not offered: its id is not stable (it could not be chosen again \
                 after a re-arrangement)"
            );
            continue;
        }
        let in_bounds = (1..=MONITOR_PIXELS_MAX).contains(&m.w)
            && (1..=MONITOR_PIXELS_MAX).contains(&m.h)
            && (-ORIGIN_MAX..=ORIGIN_MAX).contains(&m.x)
            && (-ORIGIN_MAX..=ORIGIN_MAX).contains(&m.y);
        if !in_bounds {
            tracing::warn!(
                session = sid,
                number = m.number,
                rect = %format!("{}x{} at ({},{})", m.w, m.h, m.x, m.y),
                "places: monitor left out of the list: outside the protocol's bounds"
            );
            continue;
        }
        if !afklink_protocol::is_place_id(&m.id) {
            tracing::warn!(
                session = sid,
                number = m.number,
                "places: monitor left out of the list: its id is not a place id"
            );
            continue;
        }
        out.push(Offered {
            place: if m.id_stable {
                m.id.clone()
            } else {
                primary_token.to_string()
            },
            target: Target::Monitor(if m.primary {
                MonitorChoice::Primary
            } else {
                MonitorChoice::Monitor(m.id.clone())
            }),
            number: m.number,
            x: m.x,
            y: m.y,
            w: m.w,
            h: m.h,
            primary: m.primary,
            slot: None,
        });
    }
    // The ranks by (not primary, number): the first MONITORS_MAX stay.
    let mut order: Vec<usize> = (0..out.len()).collect();
    order.sort_by_key(|&i| (!out[i].primary, out[i].number, i));
    if out.len() > MONITORS_MAX {
        let mut keep = vec![false; out.len()];
        for &i in &order[..MONITORS_MAX] {
            keep[i] = true;
        }
        let left_out: Vec<u32> = order[MONITORS_MAX..]
            .iter()
            .map(|&i| out[i].number)
            .collect();
        tracing::debug!(
            session = sid,
            max = MONITORS_MAX,
            left_out = ?left_out,
            "places: monitors left out of the list: the primary and the lowest-numbered are offered"
        );
        let mut at = 0;
        out.retain(|_| {
            at += 1;
            keep[at - 1]
        });
    }
    // 1..k with no gap for a monitor left out, in the order of the platform's numbers.
    let mut order: Vec<usize> = (0..out.len()).collect();
    order.sort_by_key(|&i| (out[i].number, i));
    for (rank, i) in order.into_iter().enumerate() {
        out[i].number = u32::try_from(rank + 1)
            .unwrap_or(MONITOR_NUMBER_MAX)
            .min(MONITOR_NUMBER_MAX);
    }
    out
}

fn print_of<T: Hash>(value: &T) -> u64 {
    let mut h = DefaultHasher::new();
    value.hash(&mut h);
    h.finish()
}

fn ms(from: Instant, to: Instant) -> u64 {
    u64::try_from(to.saturating_duration_since(from).as_millis()).unwrap_or(u64::MAX)
}

impl StillPlaces for PlacesCell {
    fn rights(&self) -> u64 {
        self.modes.as_ref().map_or(0, |m| m.generation())
    }

    fn crossed(&self) -> Crossed {
        if !self.enabled {
            return Crossed::default();
        }
        let st = self.st();
        let mut crossed = Crossed {
            under_way: Vec::new(),
            stopped: st.stopped.clone(),
        };
        if let Some(sw) = &st.switch {
            crossed.under_way.clone_from(&sw.left);
            crossed.under_way.extend(self.still_of(&st, &sw.to));
        }
        crossed
    }
}

impl PlacesCell {
    /// Session `session`'s places, served when `enabled` (the build's [`PLACES_ENABLED`], or a
    /// test's), following the session's capture mode `modes`.
    pub fn new(session: &str, enabled: bool, modes: Arc<CaptureModeCell>) -> Self {
        Self::build(session, enabled, Some(modes))
    }

    /// A cell that never serves places (a session with no monitor of its own).
    pub fn disabled(session: &str) -> Self {
        Self::build(session, false, None)
    }

    /// The viewer's role, read when a switch takes it to a monitor other than the primary.
    #[must_use]
    pub fn with_role(mut self, role: Arc<RoleCell>) -> Self {
        self.role = Some(role);
        self
    }

    /// Where the game places come from ([`GamesSource`]).
    #[must_use]
    pub fn with_games(mut self, games: GamesSource) -> Self {
        self.st().launchable = games.launch.launchable();
        self.games = Some(games);
        self
    }

    /// This session answers `sq`: its `pl` says `st` (rule 11). Called only where the session has a
    /// still source (`crate::agent`, the one place that decides it).
    #[must_use]
    pub fn with_stills(mut self) -> Self {
        self.stills = true;
        self
    }

    fn build(session: &str, enabled: bool, modes: Option<Arc<CaptureModeCell>>) -> Self {
        tracing::debug!(
            session,
            enabled,
            "places: {}",
            if enabled {
                "served to this session once its lists are read; a session that sees the whole \
                 screen starts on the primary, a game session on its game places"
            } else {
                "not served in this build; the session captures the primary, as always"
            }
        );
        // A game session never starts on a monitor, not even before its first look.
        let start = if enabled && modes.as_ref().is_some_and(|m| m.is_game()) {
            Target::Black
        } else {
            Target::PRIMARY
        };
        Self {
            session: session.to_string(),
            enabled,
            modes,
            role: None,
            games: None,
            stills: false,
            state: Mutex::new(State {
                primary_token: if enabled {
                    session_token()
                } else {
                    String::new()
                },
                choice: start.clone(),
                target: start,
                ..State::default()
            }),
            generation: AtomicU64::new(0),
            switching: AtomicBool::new(false),
            release_due: AtomicBool::new(false),
            release: Notify::new(),
            discarded: AtomicU64::new(0),
            outbox_ready: Notify::new(),
            beat: Notify::new(),
        }
    }

    fn st(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    /// This cell serves places at all (the build's switch, or a test's).
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// The capture generation in force.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// The ONE rule of what the active place captures: the target now — looked at again first, so
    /// it follows the session's kind — and the generation that is. With places off, the primary.
    pub fn capture_target(&self) -> (Target, u64) {
        if !self.enabled {
            return (Target::PRIMARY, self.generation());
        }
        let mut st = self.st();
        self.refresh(&mut st, Instant::now());
        // Under the lock: whoever changes the target raises the generation under it too.
        (st.target.clone(), self.generation())
    }

    /// The ONE rule of what a still may be taken of (rule 11c), asked before the still is taken and
    /// again before it is sent: the place `id` among the places this session is offered now (looked
    /// at again first, as [`Self::capture_target`] does, so it follows the session's kind) — a
    /// monitor whole, only by its stable id (so another monitor made the primary meanwhile is never
    /// taken for it); a game place's window as the window table has it (handle and process), the
    /// table looked at again first through `windows` with the policy's list as it is now, as the
    /// session's own slot capture does at each poll; a picked window with the process it was
    /// picked with. `None` — the viewer gets `no` — for anything else, said at trace: the still
    /// task counts them.
    ///
    /// Blocking for a game place (it walks the windows, outside every lock of this cell's and the
    /// table's): only on a blocking thread.
    pub fn still_target(&self, id: &str, windows: &mut dyn WindowSource) -> Option<StillTarget> {
        self.look_at_stills(Some(id), windows)
            .pop()
            .map(|(_, target)| target)
    }

    /// [`Self::still_target`] of every place offered now that has one, by place id, from one look
    /// at the window table: what the open captures are kept by (`crate::stills`).
    pub fn still_targets(&self, windows: &mut dyn WindowSource) -> Vec<(String, StillTarget)> {
        self.look_at_stills(None, windows)
    }

    fn look_at_stills(
        &self,
        only: Option<&str>,
        windows: &mut dyn WindowSource,
    ) -> Vec<(String, StillTarget)> {
        let none = |why: &str| {
            tracing::trace!(session = %self.session, why, "places: no still target");
        };
        let mut found = Vec::new();
        if !self.enabled {
            none("this cell serves no places");
            return found;
        }
        let mut slots = Vec::new();
        {
            let mut st = self.st();
            self.refresh(&mut st, Instant::now());
            if !st.capable {
                none("the session has no places now");
                return found;
            }
            self.note_shown(&mut st);
            for offered in &st.offered {
                let place = &offered.place;
                if only.is_some_and(|id| id != place) {
                    continue;
                }
                if let Target::Slot(slot) = &offered.target {
                    slots.push((place.clone(), slot.clone()));
                } else if let Some(target) = self.still_of(&st, &offered.target) {
                    found.push((place.clone(), target));
                } else {
                    none("a monitor with no stable id, or a picked window that left the list");
                }
            }
        }
        if slots.is_empty() {
            return found;
        }
        // Outside this cell's lock, as the session's slot capture does it (`SlotFinder::poll`): the
        // look drops a slot the policy does not list now and a launcher it does not name now.
        let Some(games) = self.games.as_ref() else {
            none("the game place has no window");
            return found;
        };
        games.table.refresh(&*games.policy, windows);
        for (place, slot) in slots {
            match games.table.verdict(&slot).window {
                Some(w) => found.push((
                    place,
                    StillTarget::Window {
                        hwnd: w.hwnd,
                        pid: w.pid,
                    },
                )),
                None => {
                    none("the game place left the list or has no window, or the window list fails");
                }
            }
        }
        found
    }

    /// What a still of `target` is taken of as the session stands: a monitor by its stable id, the
    /// primary by the one it has now; a picked window; a game place's window as the window table
    /// last had it. `None` where there is none. Reads the table's state, no window.
    fn still_of(&self, st: &State, target: &Target) -> Option<StillTarget> {
        let window = |hwnd, pid| StillTarget::Window { hwnd, pid };
        match target {
            Target::Monitor(choice) => {
                let id = match choice {
                    MonitorChoice::Primary => &st.primary()?.place,
                    MonitorChoice::Monitor(id) => id,
                };
                (*id != st.primary_token).then(|| StillTarget::Monitor(id.clone()))
            }
            Target::Picked(token) => (st.picks.iter())
                .find(|p| p.entry.id == *token)
                .map(|p| window(p.hwnd, p.pid)),
            Target::Slot(slot) => (self.games.as_ref())
                .and_then(|g| g.table.verdict(slot).window)
                .map(|w| window(w.hwnd, w.pid)),
            Target::Black => None,
        }
    }

    /// Remember what the capture for the generation in force is of, while that can be told. The
    /// primary's stays what it was: another monitor made the primary raises the generation, and by
    /// then the offer has the new one already.
    fn note_shown(&self, st: &mut State) {
        let gen = self.generation();
        let now = self.still_of(st, &st.target);
        if st.shown.back().is_none_or(|last| last.gen != gen) {
            if st.shown.len() >= SHOWN_MAX {
                st.shown.remove(1);
            }
            st.shown.push_back(Shown {
                gen,
                target: st.target.clone(),
                stills: Vec::new(),
            });
        }
        let (Some(shown), Some(now)) = (st.shown.back_mut(), now) else {
            return;
        };
        if shown.target != Target::PRIMARY || shown.stills.is_empty() {
            shown.stills.retain(|still| *still != now);
            let old = shown.stills.len().saturating_sub(1);
            shown.stills.drain(..old);
            shown.stills.push(now);
        }
    }

    /// The session's capture made for generation `gen` runs now: what was remembered for the ones
    /// before it is let go. Takes this cell's lock for a short section.
    pub fn capture_started(&self, gen: u64) {
        if self.enabled {
            tracing::trace!(session = %self.session, gen, "places: the session's capture runs");
            self.st().shown.retain(|shown| shown.gen >= gen);
        }
    }

    /// The session's capture made for generation `gen` really stopped, at `at`: the ONE record of a
    /// place's leaving the session's own capture ([`Crossed::stopped`]), whatever stopped it — a
    /// switch, the background hold, a restart. Takes this cell's lock for a short section.
    pub fn capture_stopped(&self, gen: u64, at: Instant) {
        if !self.enabled {
            return;
        }
        let mut st = self.st();
        if gen == self.generation() {
            self.note_shown(&mut st);
        }
        let of = st.shown.iter().find(|shown| shown.gen == gen);
        let stills = of.map(|shown| shown.stills.clone()).unwrap_or_default();
        tracing::debug!(session = %self.session, gen, ?stills, "places: the session's capture stopped; stills opened beside it are not kept");
        for still in stills {
            st.stopped.retain(|(known, _)| *known != still);
            if st.stopped.len() >= STOPPED_MAX {
                st.stopped.remove(0);
            }
            st.stopped.push((still, at));
        }
        st.shown.retain(|shown| shown.gen >= gen);
    }

    /// A capture of `slot`: through the window table, with the game list as the policy has it now.
    pub fn slot_target(&self, slot: &str) -> Option<SlotTarget> {
        self.games.as_ref().map(|g| SlotTarget {
            table: g.table.clone(),
            slot: slot.to_string(),
            games: g.policy.clone(),
        })
    }

    /// A switch is under way (the input gate is closed).
    pub fn switching(&self) -> bool {
        self.enabled && self.switching.load(Ordering::SeqCst)
    }

    /// Wakes the heartbeat on a change of what it says.
    pub fn beat(&self) -> &Notify {
        &self.beat
    }

    /// Wakes the event task when everything held is to be released ([`Self::take_release`]).
    pub fn release_wanted(&self) -> &Notify {
        &self.release
    }

    /// A switch began that the event task did not accept itself: release all held input now.
    pub fn take_release(&self) -> bool {
        self.enabled && self.release_due.swap(false, Ordering::SeqCst)
    }

    /// The session could have places now: on in this build, a capture of its own (game sessions
    /// too: their game places). What the list read waits for.
    pub fn wants_list(&self) -> bool {
        self.enabled && self.modes.is_some()
    }

    /// The heartbeat's `pl`: the revision while the session has places, `None` otherwise (rule 2).
    /// Outside a switch it takes what the desktop app says the PC can launch now (the heartbeat is
    /// woken by its change, and by a switch's end): a change of a game's `rule` raises the revision
    /// and sends the list. During a switch every `pl` keeps the rules its revision stands for.
    pub fn heartbeat(&self) -> Option<u32> {
        self.placed().map(|(rev, _)| rev)
    }

    /// [`Self::heartbeat`], with the slot active in that revision (`None`: on no game place).
    pub(crate) fn placed(&self) -> Option<(u32, Option<String>)> {
        if !self.enabled {
            return None;
        }
        let mut st = self.st();
        let launchable = (self.games.as_ref())
            .filter(|_| st.switch.is_none())
            .map(|g| g.launch.launchable());
        let taken = launchable.is_some_and(|l| std::mem::replace(&mut st.launchable, l) != l);
        self.refresh(&mut st, Instant::now());
        if taken && st.capable && st.switch.is_none() && self.announce(&mut st) {
            self.send_state(&mut st, None, None);
        }
        st.capable.then(|| (st.rev, Self::slot_of(&st)))
    }

    /// The active monitor's rectangle `(x, y, w, h)` on the virtual desktop when it is not the
    /// primary; `None` on the primary, while the session has no places, and in game mode whatever
    /// the cell last decided — reports in the primary's own coordinates, as before places.
    pub fn active_rect(&self) -> Option<(i32, i32, u32, u32)> {
        if !self.enabled || self.modes.as_ref().is_none_or(|m| m.is_game()) {
            return None;
        }
        let st = self.st();
        Self::active_of(&st).map(|o| (o.x, o.y, o.w, o.h))
    }

    /// The active place when the session has places and it is a monitor other than the primary.
    fn active_of(st: &State) -> Option<&Offered> {
        if !st.capable {
            return None;
        }
        let Target::Monitor(MonitorChoice::Monitor(_)) = &st.choice else {
            return None;
        };
        st.offered
            .iter()
            .find(|o| o.target == st.choice && !o.primary)
    }

    /// Where the event task's message `m` goes, read once where input is admitted: the one accessor
    /// for "where input goes now". The gate and the rectangle come from one look under the state
    /// lock, where every switch closes the gate and changes the active place — so a message is never
    /// mapped with the previous place's rectangle after a switch began, nor with the next one's
    /// before its gate opened.
    ///
    /// - [`InputTarget::Discard`]: a switch is under way and `m` injects input (rule 5b); counted
    ///   for the switch's line.
    /// - [`InputTarget::Desktop`]: today's mapping — the build serves no places (no lock taken),
    ///   the session has none (game mode included: game scope is decided by the session's mode, and
    ///   it wins), the active place is the primary, or `m` needs no place (`ra`, the viewer's
    ///   reports).
    /// - [`InputTarget::Monitor`]: the active place is that monitor, not the primary.
    /// - [`InputTarget::Window`]: a screen session's active place is a game's window.
    pub fn input_target(&self, m: &InputMessage) -> InputTarget {
        if !self.enabled || !injects(m) {
            return InputTarget::Desktop;
        }
        let mut st = self.st();
        if self.switching.load(Ordering::SeqCst) {
            self.discarded.fetch_add(1, Ordering::Relaxed);
            return InputTarget::Discard;
        }
        let game = self.modes.as_ref().is_none_or(|modes| modes.is_game());
        let monitor = if game {
            None
        } else {
            Self::active_of(&st).map(|o| (o.number, o.x, o.y, o.w, o.h))
        };
        let target = match monitor {
            None if !game
                && st.capable
                && matches!(st.choice, Target::Slot(_) | Target::Picked(_)) =>
            {
                InputTarget::Window
            }
            None => InputTarget::Desktop,
            // A rectangle that does not fit is unreachable (the list's bounds, `offer`): discarded,
            // counted with the rest.
            Some((number, x, y, w, h)) => match monitor_target(number, x, y, w, h) {
                None => {
                    self.discarded.fetch_add(1, Ordering::Relaxed);
                    tracing::trace!(
                        session = %self.session,
                        number,
                        "places: the active place's rectangle does not fit; input discarded"
                    );
                    return InputTarget::Discard;
                }
                Some(t) => InputTarget::Monitor(t),
            },
        };
        if st.input_target != target {
            tracing::debug!(
                session = %self.session,
                from = %describe_target(st.input_target),
                to = %describe_target(target),
                game,
                "places: input maps onto another place"
            );
            st.input_target = target;
        }
        drop(st);
        target
    }

    /// The ONE rule of a screen session's input on a window place, read by
    /// `crate::game_input::InputScopeSource::scope` for everything that asks for the scope (the
    /// injector, the cursor report, the focus watch, the own release): `None` — the place is a
    /// monitor (or places are off, before any lock): the desktop's scope as ever; `Some(true)` — the
    /// active place is a window (a slot or a picked window) and its switch is done: the game scope
    /// with the window the capture shows (`crate::game::GameStatus`); `Some(false)` — a switch to or
    /// from a window is under way: nothing but releases, never the desktop. A game session's scope
    /// is its mode's, read first.
    pub fn window_place(&self) -> Option<bool> {
        if !self.enabled {
            return None;
        }
        let st = self.st();
        if !st.capable {
            return None;
        }
        let window = |t: &Target| matches!(t, Target::Slot(_) | Target::Picked(_));
        match &st.switch {
            Some(sw) => (window(&sw.from) || window(&sw.to)).then_some(false),
            None => window(&st.choice).then_some(true),
        }
    }

    /// The `input` channel opened: the list goes once now, when the session has places (rule 3).
    pub fn input_opened(&self) {
        if !self.enabled {
            return;
        }
        let mut st = self.st();
        st.input_open = true;
        let now = Instant::now();
        if st.armed == Arming::No {
            st.armed = Arming::Grace(now + START_RULE_GRACE);
        }
        self.refresh(&mut st, now);
        tracing::debug!(
            session = %self.session,
            capable = st.capable,
            rev = st.rev,
            arming = ?st.armed,
            "places: input open{}",
            if st.capable { "; the list goes" } else { "" }
        );
        if st.capable {
            self.send_state(&mut st, None, None);
        }
    }

    /// The `input` channel closed: nothing goes until it opens again, and what waited is dropped —
    /// the state goes when it opens.
    pub fn input_closed(&self) {
        if !self.enabled {
            return;
        }
        let mut st = self.st();
        st.input_open = false;
        let dropped = std::mem::take(&mut st.outbox).len();
        let wl = std::mem::take(&mut st.wl_out).len() + std::mem::take(&mut st.wl_queries).len();
        tracing::debug!(
            session = %self.session,
            dropped,
            wl,
            "places: input closed; the pl and wl waiting are dropped (the state goes when it opens)"
        );
    }

    /// The viewer's `plq`: the current `pl`, optionally taking over the initial choice (rule 7).
    pub fn query(&self, choose: bool) {
        if !self.enabled {
            tracing::trace!(session = %self.session, "places: plq ignored: this build serves no places");
            return;
        }
        let mut st = self.st();
        self.refresh(&mut st, Instant::now());
        // The acknowledgement may arrive after a newer list shrinks the offer.
        if choose
            && st.game == Some(true)
            && st.armed != Arming::Choosing
            && !self.armed(&mut st, Instant::now())
        {
            st.armed = Arming::Choosing;
            tracing::debug!(
                session = %self.session,
                places = st.offered.len(),
                "places: viewer accepted the choice; only a select can arm the session"
            );
        }
        if st.capable {
            tracing::trace!(
                session = %self.session, rev = st.rev, choose, game = ?st.game,
                arming = ?st.armed, "places: plq answered with the list"
            );
            self.send_state(&mut st, None, None);
        } else {
            tracing::trace!(session = %self.session, "places: plq ignored: this session has no places");
        }
    }

    /// The viewer's `pls` (rule 5). See [`Selected`]. The id a viewer sent is never logged.
    pub fn select(&self, id: &str, s: u32, now: Instant) -> Selected {
        if !self.enabled {
            tracing::trace!(session = %self.session, s, "places: pls ignored: this build serves no places");
            return Selected::Ignored;
        }
        let mut st = self.st();
        self.refresh(&mut st, now);
        if !st.capable {
            tracing::trace!(session = %self.session, s, "places: pls ignored: this session has no places");
            return Selected::Ignored;
        }
        if st.switch.is_some() {
            tracing::trace!(session = %self.session, s, "places: pls refused (failed): a switch is under way");
            self.send_state(&mut st, Some(s), Some(PlaceRefusal::Failed));
            return Selected::Refused(PlaceRefusal::Failed);
        }
        let offered = st.offered.iter().find(|o| o.place == id);
        let Some(to) = offered
            .map(|o| o.target.clone())
            .or_else(|| self.pick(&mut st, id, now))
        else {
            tracing::trace!(
                session = %self.session,
                s,
                offered = st.offered.len(),
                "places: pls refused (unknown): no such place in this session's list"
            );
            self.send_state(&mut st, Some(s), Some(PlaceRefusal::Unknown));
            return Selected::Refused(PlaceRefusal::Unknown);
        };
        if let Target::Slot(slot) = &to {
            self.record_launch(&mut st, slot, s);
        }
        if to == st.choice {
            tracing::trace!(session = %self.session, s, "places: pls of the active place: answered at once");
            self.arm(&mut st, s);
            self.send_state(&mut st, Some(s), None);
            return Selected::Answered;
        }
        self.arm(&mut st, s);
        self.begin(&mut st, to, Some(s), now, true, "a select");
        Selected::Accepted
    }

    /// A `pls` of `token` that is no place yet (rule 8): a window this screen session was handed in
    /// its last `wl` becomes a place — one more than [`WINDOW_PLACES_MAX`] drops the oldest pick
    /// that is not active — and its target is returned; `None` (`unknown`) for anything else.
    fn pick(&self, st: &mut State, token: &str, now: Instant) -> Option<Target> {
        if st.game != Some(false) {
            return None;
        }
        let pick = st
            .windows
            .handed
            .iter()
            .find(|p| p.entry.id == token)?
            .clone();
        if st.picks.len() >= WINDOW_PLACES_MAX {
            let active = |p: &Pick| st.choice == Target::Picked(p.entry.id.clone());
            let oldest = st.picks.iter().position(|p| !active(p))?;
            let left = st.picks.remove(oldest);
            tracing::debug!(
                session = %self.session,
                token = %left.entry.id,
                max = WINDOW_PLACES_MAX,
                "places: one pick past the most: the oldest that is not active leaves the list"
            );
        }
        let (hwnd, pid) = (pick.hwnd, pick.pid);
        st.picks.push(pick);
        tracing::debug!(
            session = %self.session,
            token,
            hwnd = %format!("{hwnd:#x}"),
            pid,
            picks = st.picks.len(),
            "places: a window of wl picked: a place of this session from now"
        );
        st.reoffer = true;
        self.refresh(st, now);
        Some(Target::Picked(token.to_string()))
    }

    /// The viewer's `wlq` `s` (rule 8): answered from an enumeration at most [`WINDOWS_EVERY`] old —
    /// at once when there is one, else when the places task's next one returns
    /// ([`Self::set_windows`]). A session that is not a screen session with places is answered
    /// `denied`, and nothing is enumerated for it.
    pub fn window_query(&self, s: u32, now: Instant) {
        if !self.enabled {
            tracing::trace!(session = %self.session, s, "places: wlq ignored: this build serves no places");
            return;
        }
        let mut st = self.st();
        self.refresh(&mut st, now);
        let fresh = st.windows.at.is_some_and(|at| now < at + WINDOWS_EVERY);
        if fresh || !Self::screen(&st) {
            self.answer_windows(&mut st, s);
        } else {
            if queue(&mut st.wl_queries, s) {
                tracing::trace!(session = %self.session, s, "places: wlq waiting: the oldest dropped");
            }
            self.outbox_ready.notify_one();
        }
    }

    /// A screen session with places: the only one that asks for and picks other windows.
    fn screen(st: &State) -> bool {
        st.capable && st.game == Some(false)
    }

    /// The `wl` answering `re`, from the last enumeration — `denied` to a session that is not a
    /// screen session now (said once per change of kind) — queued for the places task.
    fn answer_windows(&self, st: &mut State, re: u32) {
        let screen = Self::screen(st);
        let list = if screen {
            WindowList {
                re,
                list: st.windows.handed.iter().map(|p| p.entry.clone()).collect(),
                cut: st.windows.cut,
                err: None,
            }
        } else {
            if !st.wl_denied_said {
                st.wl_denied_said = true;
                tracing::debug!(
                    session = %self.session,
                    re,
                    "places: wlq answered denied: not a screen session with places (said once \
                     until its kind changes)"
                );
            }
            denied(re)
        };
        tracing::trace!(session = %self.session, re, windows = list.list.len(), "places: wl answered");
        if queue(&mut st.wl_out, list) {
            tracing::trace!(session = %self.session, "places: wl waiting: the oldest dropped");
        }
        self.outbox_ready.notify_one();
    }

    /// Every `wlq` waiting answered from the last enumeration; how many.
    fn answer_queries(&self, st: &mut State) -> usize {
        let waiting = std::mem::take(&mut st.wl_queries);
        for &re in &waiting {
            self.answer_windows(st, re);
        }
        waiting.len()
    }

    /// Whether the places task enumerates the other windows now: a screen session with a `wlq`
    /// waiting, or with picks to look after, and the last enumeration [`WINDOWS_EVERY`] old.
    pub fn windows_due(&self, now: Instant) -> bool {
        let st = self.st();
        Self::screen(&st)
            && !(st.wl_queries.is_empty() && st.picks.is_empty())
            && st.windows.at.is_none_or(|at| now >= at + WINDOWS_EVERY)
    }

    /// The places task's enumeration is overdue: the `wlq` waiting are answered from the last one,
    /// by the session's kind now; how many.
    pub fn answer_waiting(&self) -> usize {
        let mut st = self.st();
        if st.wl_queries.is_empty() {
            return 0;
        }
        self.refresh(&mut st, Instant::now());
        self.answer_queries(&mut st)
    }

    /// The `wl` answers to send, in order — by the session's kind now: to a session that is not a
    /// screen session each goes `denied`, with its `re`.
    pub fn take_window_lists(&self) -> Vec<WindowList> {
        let mut st = self.st();
        self.refresh(&mut st, Instant::now());
        let screen = Self::screen(&st);
        let lists = std::mem::take(&mut st.wl_out);
        lists
            .into_iter()
            .map(|l| if screen { l } else { denied(l.re) })
            .collect()
    }

    /// An enumeration of the other windows made at `at` returned (`Err`: why it could not be
    /// made; an attempt all the same): the `wl` entries — no window filling a game place, sizes in
    /// bounds, at most [`WINDOW_LIST_MAX`] and cut to one message — each with this session's token
    /// (the same window keeps its token); a picked window gone (not alive in the walk), or filling
    /// a game place now, leaves the list, and one that is listed takes its size now — not while a switch is
    /// under way (the next enumeration does it). Every `wlq` waiting is answered. A failed read
    /// keeps the last list.
    pub fn set_windows(&self, read: Result<OtherWindows, String>, at: Instant) {
        let mut st = self.st();
        st.windows.at = Some(at);
        match read {
            Ok(OtherWindows { listed, alive }) => {
                let table = self.games.as_ref().map(|g| g.table.clone());
                let filled: Vec<usize> = st
                    .games
                    .iter()
                    .flat_map(|g| g.slots.iter())
                    .filter_map(|id| table.as_ref()?.window(id).map(|(hwnd, _)| hwnd))
                    .collect();
                let in_bounds = |v: u32| (1..=WINDOW_PIXELS_MAX).contains(&v);
                let found: Vec<OtherWindow> = listed
                    .into_iter()
                    .filter(|w| !filled.contains(&w.hwnd) && in_bounds(w.w) && in_bounds(w.h))
                    .collect();
                let mut handed = Vec::new();
                let mut untokened = 0usize;
                for w in found.iter().take(WINDOW_LIST_MAX) {
                    let known = (st.windows.handed.iter().chain(&st.picks))
                        .find(|p| p.hwnd == w.hwnd && p.pid == w.pid);
                    let Some(id) = known.map(|p| p.entry.id.clone()).or_else(|| random_hex(8))
                    else {
                        untokened += 1;
                        continue;
                    };
                    let app = w.exe_name.rsplit_once('.').map_or(&*w.exe_name, |(s, _)| s);
                    let entry = WindowListEntry {
                        id,
                        title: wire_text(&w.title, TITLE_MAX),
                        app: wire_text(app, APP_MAX),
                        w: w.w,
                        h: w.h,
                        min: w.minimized,
                    };
                    handed.push(Pick {
                        hwnd: w.hwnd,
                        pid: w.pid,
                        entry,
                    });
                }
                if untokened > 0 {
                    tracing::debug!(
                        session = %self.session,
                        untokened,
                        "places: no OS randomness for new windows' tokens; they are left out of wl"
                    );
                }
                let mut cut = found.len() > handed.len();
                // As sent: the message's own `"t":"wl",` in front of these fields.
                let bytes = |handed: &[Pick]| {
                    let list: Vec<&WindowListEntry> = handed.iter().map(|p| &p.entry).collect();
                    serde_json::to_string(&list).map_or(usize::MAX, |j| j.len() + 64)
                };
                while bytes(&handed) > PLACES_MESSAGE_BYTES {
                    handed.pop();
                    cut = true;
                }
                st.windows = Windows {
                    at: Some(at),
                    handed,
                    cut,
                };
                tracing::trace!(
                    session = %self.session,
                    windows = st.windows.handed.len(),
                    cut,
                    "places: the other windows listed"
                );
                if st.switch.is_none() {
                    let picks = st.picks.len();
                    st.picks
                        .retain(|p| !filled.contains(&p.hwnd) && alive.contains(&(p.hwnd, p.pid)));
                    let left = picks - st.picks.len();
                    let mut resized = 0;
                    for p in &mut st.picks {
                        let now = found.iter().find(|w| w.hwnd == p.hwnd && w.pid == p.pid);
                        if let Some(w) = now.filter(|w| (w.w, w.h) != (p.entry.w, p.entry.h)) {
                            (p.entry.w, p.entry.h) = (w.w, w.h);
                            resized += 1;
                        }
                    }
                    if left + resized > 0 {
                        tracing::debug!(
                            session = %self.session,
                            left,
                            resized,
                            "places: picked windows gone or filling a game place now leave the \
                             list; those resized take their size now"
                        );
                        st.reoffer = true;
                        self.refresh(&mut st, at);
                        if self.announce(&mut st) {
                            self.send_state(&mut st, None, None);
                        }
                    }
                }
            }
            Err(why) => tracing::debug!(
                session = %self.session,
                "places: the other windows could not be listed ({why}); the last list stands"
            ),
        }
        self.answer_queries(&mut st);
    }

    /// A picked window to capture, by its token: its handle and process; `None` once it left the
    /// list.
    pub fn picked(&self, token: &str) -> Option<(usize, u32)> {
        let st = self.st();
        let pick = st.picks.iter().find(|p| p.entry.id == token)?;
        Some((pick.hwnd, pick.pid))
    }

    /// An accepted select (`s`) arms the session for the closed-window rule (rule 7).
    fn arm(&self, st: &mut State, s: u32) {
        if st.armed != Arming::Armed {
            tracing::debug!(session = %self.session, s, "places: a select accepted; the session is armed");
            st.armed = Arming::Armed;
        }
    }

    /// Armed now (rule 7): by an accepted select, or by grace when the viewer is not choosing.
    /// Said once, when it is first seen.
    fn armed(&self, st: &mut State, now: Instant) -> bool {
        match st.armed {
            Arming::Armed => true,
            Arming::Grace(at) if now >= at => {
                tracing::debug!(
                    session = %self.session,
                    grace_s = START_RULE_GRACE.as_secs(),
                    "places: the grace since input opened passed; the session is armed"
                );
                st.armed = Arming::Armed;
                true
            }
            // The list was cut to one place: there is nothing to choose from, and the viewer shows no
            // switcher to choose in. As any session with one place.
            Arming::Choosing if st.offered.len() < 2 => {
                tracing::debug!(
                    session = %self.session,
                    "places: one place left to choose from; the session is armed after the grace"
                );
                st.armed = Arming::Grace(now + START_RULE_GRACE);
                false
            }
            _ => false,
        }
    }

    /// The `pl` messages to send now, in order.
    pub fn take_outbox(&self) -> Vec<PlaceList> {
        if !self.enabled {
            return Vec::new();
        }
        self.st().outbox.drain(..).collect()
    }

    /// The outbox has something.
    pub fn outbox_ready(&self) -> &Notify {
        &self.outbox_ready
    }

    /// A read of the monitors and the game list that began at `started` returned (`Err`: why it
    /// could not be read). A read during a switch is taken when it ends.
    pub fn set_list(&self, read: Result<impl Into<Listed>, String>, started: Instant) {
        if !self.enabled {
            return;
        }
        let mut st = self.st();
        if st.dropped_at.is_some_and(|at| started < at) {
            tracing::debug!(
                session = %self.session,
                "places: a list read that began before a monitor was dropped is ignored"
            );
            return;
        }
        let listed: Listed = match read {
            Ok(l) => l.into(),
            Err(why) => {
                tracing::debug!(
                    session = %self.session,
                    "places: the lists could not be read ({why}); the last ones stand"
                );
                return;
            }
        };
        // The monitors that stand; the games are taken whatever became of them: a game session's
        // offer needs no monitor.
        let monitors = match listed.monitors {
            Ok(m) if m.iter().any(|m| m.primary) => Some(m),
            Ok(m) => {
                // Windows passes through a list without a primary while monitors are re-arranged.
                tracing::debug!(
                    session = %self.session,
                    count = m.len(),
                    "places: a monitor list with no primary (a re-arrangement in progress, or no \
                     display on); the last one stands"
                );
                st.listed.clone()
            }
            Err(why) => {
                tracing::debug!(
                    session = %self.session,
                    "places: the monitor list could not be read ({why}); the last one stands"
                );
                st.listed.clone()
            }
        };
        let listed = (monitors, listed.games);
        if st.listed == listed.0 && st.games == listed.1 {
            tracing::trace!(session = %self.session, "places: monitor and game lists unchanged");
            return;
        }
        if st.switch.is_some() {
            tracing::debug!(
                session = %self.session,
                "places: the lists changed during a switch; taken when it ends"
            );
            st.deferred = Some(listed);
            return;
        }
        self.take_list(&mut st, listed, started);
    }

    /// The PC's list of games is read and empty, for the heartbeat's `game.no_game`. Called with
    /// none of this cell's locks held: it reads the policy.
    pub fn no_game(&self) -> bool {
        self.enabled && self.games.as_ref().is_some_and(|g| (g.no_game)())
    }

    /// The slot the session is on: the active place, not the one a select under way goes to.
    pub(crate) fn active_slot(&self) -> Option<String> {
        Self::slot_of(&self.st())
    }

    fn slot_of(st: &State) -> Option<String> {
        match &st.choice {
            Target::Slot(id) if st.capable => Some(id.clone()),
            _ => None,
        }
    }

    /// What the heartbeat says of the offered game places (rule 6), by value from
    /// [`WindowTable::state`] with each game's launch `launches`. `None` with places off or no game
    /// source.
    pub fn states(&self, launches: &[GameLaunch]) -> Option<SlotStates> {
        let table = self.games.as_ref().filter(|_| self.enabled)?.table.clone();
        let st = self.st();
        let slots: Vec<String> = st
            .offered
            .iter()
            .filter(|o| st.capable && o.slot.is_some())
            .map(|o| o.place.clone())
            .collect();
        let active = match &st.choice {
            Target::Slot(id) => Some(id.clone()),
            _ => None,
        };
        drop(st);
        let mut gave_up = None;
        let ps: PlaceStates = slots
            .into_iter()
            .filter_map(|id| {
                let state = match table.state(&id, launches) {
                    Some(SlotState::Open) => return None,
                    Some(SlotState::Minimized) => PlaceState::Minimized,
                    Some(SlotState::Starting) => PlaceState::Starting,
                    Some(SlotState::Launching) => PlaceState::Launching,
                    Some(SlotState::Failed(why)) => {
                        if active.as_ref() == Some(&id) {
                            gave_up = why.map(|why| (id.clone(), why));
                        }
                        PlaceState::Failed
                    }
                    Some(SlotState::Launcher) => PlaceState::Launcher,
                    Some(SlotState::Closed) | None => PlaceState::Closed,
                };
                Some((id, state))
            })
            .collect();
        let launching = active.is_some_and(|id| ps.get(&id) == Some(&PlaceState::Launching));
        Some(SlotStates {
            ps,
            launching,
            gave_up,
        })
    }

    /// `hb.input_held` (rule 6): `behind` while the active place is a window — a slot or a pick, in
    /// either kind of session — shown but another has the front (`unfocused`). Told by a game
    /// session's legacy `game`, so that `legacyGameState(ps, input_held)` is that `game` (one read);
    /// a screen session has none, and its `status` is read once here. `elevated` is not sent.
    pub fn input_held(
        &self,
        game: Option<&GameHeartbeat>,
        status: &GameStatus,
    ) -> Option<PlaceInputHold> {
        if !self.enabled {
            return None;
        }
        let st = self.st();
        let told = match game {
            Some(g) => g.state,
            // Its status only for a screen session, by the kind now: a game session hears its
            // legacy `game` or nothing (never what a picked window left there).
            None if self.modes.as_ref().is_some_and(|m| !m.is_game()) => {
                status.snapshot().told_state()
            }
            None => return None,
        };
        if told != GameWindowState::Unfocused {
            return None;
        }
        let window = matches!(st.choice, Target::Slot(_) | Target::Picked(_));
        (st.capable && window).then_some(PlaceInputHold::Behind)
    }

    /// The PC-wide window table this cell's game places are read from (none with places off).
    pub fn table(&self) -> Option<Arc<WindowTable>> {
        self.games
            .as_ref()
            .filter(|_| self.enabled)
            .map(|g| g.table.clone())
    }

    pub(crate) fn helper_launch(&self) -> Option<&HelperLaunch> {
        self.games.as_ref().map(|g| &*g.launch)
    }

    fn record_launch(&self, st: &mut State, slot: &str, s: u32) {
        let Some(at) = self.games.as_ref().and_then(|g| g.table.vacancy(slot)) else {
            return;
        };
        if !st
            .launch_requests
            .iter()
            .any(|(id, vacancy, _)| id == slot && *vacancy == at)
        {
            // Keep the first ask for this vacancy, even when more selects follow before a look.
            st.launch_requests.retain(|(id, _, _)| id != slot);
            st.launch_requests
                .push((slot.to_string(), at, Instant::now()));
            tracing::debug!(session = %self.session, s, slot, "places: launch request buffered");
        }
    }

    pub(crate) fn helper_places(
        &self,
        now: Instant,
    ) -> (bool, Option<ArmedSlot>, Vec<LaunchRequest>) {
        let mut st = self.st();
        let armed = self.armed_slot_in(&mut st, now);
        (st.capable, armed, std::mem::take(&mut st.launch_requests))
    }

    /// The session's place for the game helper, when the session is armed (an accepted select, or
    /// [`START_RULE_GRACE`] passed since `input` opened without the viewer opting to choose) and
    /// that place is a game slot: the place
    /// it is on, or the one a switch under way goes to — never the one it is leaving (the capture's
    /// target, not the active place, which a select moves only when its switch ends).
    pub fn armed_slot(&self, now: Instant) -> Option<ArmedSlot> {
        self.armed_slot_in(&mut self.st(), now)
    }

    fn armed_slot_in(&self, st: &mut State, now: Instant) -> Option<ArmedSlot> {
        let table = self.table()?;
        if !st.capable || !self.armed(st, now) {
            return None;
        }
        let Target::Slot(slot) = st.target.clone() else {
            return None;
        };
        let window = table.shown_window(&slot);
        let seen = table.verdict(&slot);
        let own = seen.window.filter(|_| !seen.launcher);
        Some(ArmedSlot {
            window,
            own_window: window.is_some() && window == own.map(|w| (w.hwnd, w.pid)),
            closed: table.state(&slot, &[]) == Some(SlotState::Closed),
            slot,
        })
    }

    /// The encode thread's look, and [`places_task`]'s every [`TICK_EVERY`]: the switch's deadline,
    /// and the capability (a policy change is seen here within its interval).
    pub fn tick(&self, now: Instant) {
        if !self.enabled {
            return;
        }
        let mut st = self.st();
        self.refresh(&mut st, now);
        if st.capable {
            self.armed(&mut st, now);
        }
        let Some((s, accepted_at, framed)) = st
            .switch
            .as_ref()
            .map(|sw| (sw.s, sw.accepted_at, sw.framed))
        else {
            return;
        };
        if now < accepted_at + SWITCH_WITHIN {
            return;
        }
        let within_ms = SWITCH_WITHIN.as_millis() as u64;
        if framed {
            tracing::warn!(
                session = %self.session,
                s = ?s,
                within_ms,
                "places: no keyframe of the switch's capture reached the encoder in time (frames \
                 withheld by drain mode, or encode errors); the switch ends without it"
            );
            self.end_switch(&mut st, now, None);
        } else {
            let why = format!("no first frame within {within_ms} ms");
            self.end_switch(&mut st, now, Some(&why));
        }
    }

    /// The capture for generation `gen` could not start (`why`). True when a newer capture target is
    /// in force now (a failed select goes back to its place; the caller's next look captures it);
    /// false when the caller's restarts are to take over.
    pub fn capture_start_failed(&self, gen: u64, why: &str, now: Instant) -> bool {
        if !self.enabled {
            return false;
        }
        let mut st = self.st();
        if !st.switch.as_ref().is_some_and(|sw| sw.gen == gen) {
            return false;
        }
        self.end_switch(
            &mut st,
            now,
            Some(&format!("the capture did not start: {why}")),
        );
        self.generation() != gen
    }

    /// The capture for generation `gen` started on the primary in place of the monitor it was made
    /// for, which is not connected; `listed`: the capture's own monitor list was read, and it is
    /// not in it. Then that monitor leaves `offered` now. A switch to it fails; outside a switch, the
    /// session moves to the primary. Either way one `pl` carries the shorter list and the active
    /// place.
    pub fn capture_fell_back(&self, gen: u64, listed: bool, now: Instant) {
        if !self.enabled {
            return;
        }
        let mut st = self.st();
        if gen != self.generation() {
            tracing::trace!(session = %self.session, gen, "places: a fall-back of an earlier capture; nothing to do");
            return;
        }
        let gone = st.target.clone();
        let Target::Monitor(MonitorChoice::Monitor(id)) = &gone else {
            return;
        };
        self.note_shown(&mut st);
        let primary = self.still_of(&st, &Target::PRIMARY);
        if let Some(shown) = st.shown.back_mut() {
            shown.stills.extend(primary);
        }
        let dropped = listed && st.offered.iter().any(|o| o.target == gone);
        let switch = st.switch.as_ref().is_some_and(|sw| sw.gen == gen);
        if dropped {
            let mut facts = st.listed.take().unwrap_or_default();
            facts.retain(|m| &m.id != id);
            st.listed = Some(facts);
            st.reoffer = true;
            st.deferred = None;
            st.dropped_at = Some(now);
            // The offer without it now; outside a switch the session leaves it there and then.
            self.refresh(&mut st, now);
        }
        tracing::warn!(
            session = %self.session,
            gone = %gone.describe(),
            listed,
            dropped,
            switch,
            "places: the monitor the capture was made for is not connected (it fell back to the \
             primary){}",
            if dropped { "; dropped from the list" } else { "" }
        );
        if switch {
            self.end_switch(
                &mut st,
                now,
                Some("the monitor was not connected at the start"),
            );
        } else if st.capable && st.choice == gone {
            self.begin(
                &mut st,
                Target::PRIMARY,
                None,
                now,
                false,
                "the active monitor is not connected",
            );
        } else if st.capable && self.announce(&mut st) {
            self.send_state(&mut st, None, None);
        }
    }

    /// A frame of the capture for generation `gen` came at `now`.
    pub fn first_frame(&self, gen: u64, now: Instant) {
        if !self.enabled {
            return;
        }
        let mut st = self.st();
        let Some(sw) = st.switch.as_mut().filter(|sw| sw.gen == gen && !sw.framed) else {
            return;
        };
        sw.framed = true;
        tracing::debug!(
            session = %self.session,
            s = ?sw.s,
            first_frame_ms = ms(sw.accepted_at, now),
            "places: the switch's capture delivered its first frame"
        );
    }

    /// A frame of the capture for generation `gen` was encoded (`keyframe`: as a keyframe). True when
    /// the switch still needs a keyframe and the caller must ask for one.
    pub fn keyframe_encoded(&self, gen: u64, keyframe: bool, now: Instant) -> bool {
        if !self.enabled {
            return false;
        }
        let mut st = self.st();
        if !st.switch.as_ref().is_some_and(|sw| sw.gen == gen) {
            return false;
        }
        if !keyframe {
            tracing::debug!(
                session = %self.session,
                "places: the switch's capture encoded a frame that is no keyframe; asking for one"
            );
            return true;
        }
        self.end_switch(&mut st, now, None);
        false
    }

    // ── Inside the lock ─────────────────────────────────────────────────────────────────────────

    /// The active place's id: the choice, or the primary when the choice is not in the list.
    fn active_id(st: &State) -> Option<String> {
        let chosen = match &st.choice {
            Target::Monitor(MonitorChoice::Primary) | Target::Black => None,
            _ => st.offered.iter().find(|o| o.target == st.choice),
        };
        chosen.or_else(|| st.primary()).map(|o| o.place.clone())
    }

    /// The start place (rule 4): a screen session's primary; a game session's first slot whose
    /// window is open, else its first slot, else black.
    fn start(&self, st: &State, game: bool) -> Target {
        if !game {
            return Target::PRIMARY;
        }
        let slots = || {
            st.offered
                .iter()
                .filter(|o| o.slot.is_some())
                .map(|o| &o.target)
        };
        let open = |t: &&Target| match (t, &self.games) {
            (Target::Slot(id), Some(g)) => g.table.state(id, &[]) == Some(SlotState::Open),
            _ => false,
        };
        slots()
            .find(open)
            .or_else(|| slots().next())
            .cloned()
            .unwrap_or(Target::Black)
    }

    /// Make the offer again when the kind or what it is made from changed ([`offer`], made only
    /// here), decide the capability and say a change of it, then the ONE rule of the implicit
    /// switch (rules 1, 2 and 4): the session is on an offered place, else it goes to its start
    /// place ([`Self::go_start`]); a change of kind always does, and answers a select under way
    /// `failed`.
    fn refresh(&self, st: &mut State, now: Instant) {
        let game = self.modes.as_ref().is_none_or(|m| m.is_game());
        let kind_changed = st.game.is_some_and(|was| was != game);
        if kind_changed {
            st.wl_denied_said = false;
        }
        if st.game != Some(game) || st.reoffer {
            let monitors = st.listed.as_deref();
            st.offered = offer(
                game,
                monitors,
                &st.games,
                &st.picks,
                &st.primary_token,
                &self.session,
            );
            st.game = Some(game);
            st.reoffer = false;
            let before = st.launch_requests.len();
            st.launch_requests
                .retain(|(id, _, _)| st.offered.iter().any(|o| o.place == *id));
            if st.launch_requests.len() != before {
                tracing::debug!(session = %self.session, removed = before - st.launch_requests.len(), "places: buffered launch requests removed: slots left the offer");
            }
        }
        let capable = if game {
            !st.offered.is_empty()
        } else {
            st.primary().is_some()
        };
        let turned = capable != st.capable;
        if turned {
            st.capable = capable;
            if capable {
                tracing::info!(
                    session = %self.session,
                    game,
                    places = st.offered.len(),
                    "places on for this session: its places are listed; the heartbeat says pl"
                );
            } else {
                tracing::info!(
                    session = %self.session,
                    game,
                    switch_dropped = st.switch.is_some(),
                    "places off for this session (a game session offered no game, or no primary \
                     listed): no heartbeat pl, no pl; the session goes to its start place (the \
                     primary, or black frames in a game session)"
                );
                st.outbox.clear();
                st.switch = None;
                self.switching.store(false, Ordering::SeqCst);
            }
        }
        let answer = if kind_changed && capable {
            st.switch.take().and_then(|sw| sw.s)
        } else {
            None
        };
        let on_offered = capable && st.has(&st.choice);
        if kind_changed || (st.switch.is_none() && !on_offered) {
            let why = if kind_changed {
                "the session's kind changed"
            } else {
                "the active place is not offered"
            };
            self.go_start(st, game, now, why);
        }
        if turned && capable {
            self.announce(st);
            self.send_state(st, None, None);
        }
        if let Some(s) = answer {
            tracing::debug!(
                session = %self.session,
                s,
                "places: the select under way is answered failed: the session's kind changed"
            );
            self.send_state(st, Some(s), Some(PlaceRefusal::Failed));
        }
        if turned {
            self.beat.notify_one();
        }
        // A `wlq` waiting is never stranded: one that is not a screen session's now is `denied`.
        if !Self::screen(st) && !st.wl_queries.is_empty() {
            self.answer_queries(st);
        }
    }

    /// To the start place: a gated switch while the session has places, or when it leaves a
    /// monitor other than the primary (held input released, discarded until the primary's
    /// keyframe; game-only has its own release and capture); otherwise the capture is simply
    /// retargeted.
    fn go_start(&self, st: &mut State, game: bool, now: Instant, why: &str) {
        let start = self.start(st, game);
        let leaves_monitor =
            !game && matches!(st.choice, Target::Monitor(MonitorChoice::Monitor(_)));
        if st.capable || leaves_monitor {
            self.begin(st, start, None, now, false, why);
        } else if st.choice != start {
            if start == Target::Black {
                tracing::debug!(
                    session = %self.session,
                    why,
                    "places: the session has no place; black frames until it has one"
                );
            }
            st.choice = start.clone();
            self.retarget(st, start, false);
        }
    }

    /// Take a changed platform list (`at`: when its read began): the offer and the capability
    /// again — the active place against it — then the primary and the revision.
    fn take_list(
        &self,
        st: &mut State,
        (monitors, games): (Option<Vec<MonitorFacts>>, Vec<ListedGame>),
        at: Instant,
    ) {
        let old_primary = st.primary().map(|o| o.place.clone());
        let first = st.listed.is_none();
        let count = monitors.as_ref().map_or(0, Vec::len);
        st.listed = monitors;
        st.games = games;
        let games = st.games.len();
        st.reoffer = true;
        let was = st.capable;
        self.refresh(st, at);
        let new_primary = st.primary().map(|o| o.place.clone());
        let primary_changed = old_primary.is_some() && new_primary != old_primary;
        let numbers: Vec<u32> = st
            .offered
            .iter()
            .filter(|o| o.slot.is_none())
            .map(|o| o.number)
            .collect();
        tracing::debug!(
            session = %self.session,
            first,
            monitors = count,
            numbers = ?numbers,
            games,
            primary_changed,
            "places: monitor and game lists taken"
        );
        if !(was && st.capable) || st.switch.is_some() {
            return;
        }
        if st.choice == Target::PRIMARY && primary_changed {
            self.begin(
                st,
                Target::PRIMARY,
                None,
                at,
                false,
                "another monitor is the primary now",
            );
        } else if self.announce(st) {
            self.send_state(st, None, None);
        }
    }

    /// The `pl` this session would get, as it stands now; the revision raised when it differs from
    /// what the revision stood for (rule 3). True when it was raised. Nothing while the session has
    /// no places: it is compared with the last one it stood for once it has them again.
    fn announce(&self, st: &mut State) -> bool {
        if !st.capable {
            return false;
        }
        let now = (
            print_of(&(&st.offered, st.place_games())),
            Self::active_id(st).unwrap_or_default(),
        );
        match &st.announced {
            Some(was) if *was == now => false,
            Some(_) => {
                st.rev = st.rev.wrapping_add(1);
                st.announced = Some(now);
                self.beat.notify_one();
                tracing::debug!(session = %self.session, rev = st.rev, "places: revision raised");
                true
            }
            None => {
                st.announced = Some(now);
                false
            }
        }
    }

    /// Move the capture to `target`, raising the generation (`force`: even when it is the same).
    /// True when it moved.
    fn retarget(&self, st: &mut State, target: Target, force: bool) -> bool {
        if !force && st.target == target {
            return false;
        }
        self.note_shown(st);
        st.target = target;
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.note_shown(st);
        true
    }

    /// A switch to `to`: by select `s`, or (`None`) an implicit one, whose place is the active one
    /// from now. `by_caller`: the event task accepted it and releases held input itself; otherwise
    /// it is asked to ([`Self::take_release`]).
    fn begin(
        &self,
        st: &mut State,
        to: Target,
        s: Option<u32>,
        now: Instant,
        by_caller: bool,
        why: &str,
    ) {
        let from = st.choice.clone();
        self.note_shown(st);
        let left = (st.shown.back()).map_or_else(Vec::new, |shown| shown.stills.clone());
        self.retarget(st, to.clone(), true);
        if s.is_none() {
            st.choice = to.clone();
            self.announce(st);
        }
        let gen = self.generation();
        tracing::debug!(
            session = %self.session,
            s = ?s,
            from = %from.describe(),
            to = %to.describe(),
            gen,
            why,
            "places: a switch begins: held input is released, input is discarded until it ends, \
             and no frame of the old capture passes from now"
        );
        st.switch = Some(Switch {
            s,
            to,
            from,
            gen,
            accepted_at: now,
            framed: false,
            left,
        });
        self.discarded.store(0, Ordering::Relaxed);
        self.switching.store(true, Ordering::SeqCst);
        if !by_caller {
            self.release_due.store(true, Ordering::SeqCst);
            self.release.notify_one();
        }
        self.beat.notify_one();
    }

    /// The switch under way ends — done, or `failed` with why — the gate opens and its answer or its
    /// state goes; then a list read meanwhile is taken. A failed select goes back to the place it
    /// came from if it is still offered, else to the start place — in a game session never a
    /// monitor; a failed implicit switch stays where it went, its capture left to the pipeline's
    /// restarts.
    fn end_switch(&self, st: &mut State, now: Instant, failed: Option<&str>) {
        let Some(sw) = st.switch.take() else {
            return;
        };
        self.switching.store(false, Ordering::SeqCst);
        let discarded = self.discarded.swap(0, Ordering::Relaxed);
        let total_ms = ms(sw.accepted_at, now);
        match (sw.s, failed) {
            (Some(s), None) => {
                st.choice = sw.to.clone();
                self.announce(st);
                let number = st.number(&sw.to);
                tracing::info!(
                    session = %self.session,
                    s,
                    from = %sw.from.describe(),
                    to = ?number,
                    place = %sw.to.describe(),
                    total_ms,
                    framed = sw.framed,
                    rev = st.rev,
                    discarded,
                    "places: switched"
                );
                if matches!(sw.to, Target::Monitor(MonitorChoice::Monitor(_))) {
                    let role = self.role.as_ref().map(|r| r.get());
                    if let Some(role) = role.filter(|r| !r.is_owner()) {
                        tracing::info!(
                            session = %self.session,
                            role = ?role,
                            monitor = ?number,
                            "places: a viewer who is not this PC's owner now sees a monitor other \
                             than the primary"
                        );
                    }
                }
                self.send_state(st, Some(s), None);
            }
            (Some(s), Some(why)) => {
                let back = if st.has(&sw.from) {
                    sw.from.clone()
                } else {
                    self.start(st, st.game == Some(true))
                };
                st.choice = back.clone();
                let moved = self.retarget(st, back.clone(), false);
                self.announce(st);
                tracing::warn!(
                    session = %self.session,
                    s,
                    why,
                    to = %sw.to.describe(),
                    back = %back.describe(),
                    moved,
                    total_ms,
                    rev = st.rev,
                    discarded,
                    "places: switch failed; answered failed at once, input flows again"
                );
                self.send_state(st, Some(s), Some(PlaceRefusal::Failed));
            }
            (None, why) => {
                self.announce(st);
                match why {
                    Some(why) => tracing::warn!(
                        session = %self.session,
                        why,
                        to = %sw.to.describe(),
                        total_ms,
                        discarded,
                        "places: the active place's new capture did not come; input flows again, \
                         the capture is left to the pipeline's restarts"
                    ),
                    None => tracing::debug!(
                        session = %self.session,
                        to = %sw.to.describe(),
                        total_ms,
                        rev = st.rev,
                        discarded,
                        "places: the active place changed without a select; input flows again"
                    ),
                }
                if st.capable {
                    self.send_state(st, None, None);
                }
            }
        }
        self.beat.notify_one();
        if let Some(list) = st.deferred.take() {
            self.take_list(st, list, now);
        }
    }

    /// The state as a `pl` — answering select `re` with `err`, when given — queued when the
    /// contract accepts it (fail closed: never send an invalid one) and `input` is open.
    fn send_state(&self, st: &mut State, re: Option<u32>, err: Option<PlaceRefusal>) {
        let Some(active) = Self::active_id(st) else {
            tracing::warn!(
                session = %self.session,
                answers = re.is_some(),
                "places: a pl could not be built (no active place); not sent"
            );
            return;
        };
        let list = PlaceList {
            rev: st.rev,
            active,
            list: st.offered.iter().map(Offered::wire).collect(),
            games: st.place_games(),
            // A screen session may ask for the other windows (rule 8).
            wl: st.game == Some(false),
            // The size of the current offer controls the hint, even after the viewer accepted it.
            choose: st.game == Some(true)
                && st.offered.len() >= 2
                && !self.armed(st, Instant::now()),
            // Stills, where this session answers them (rule 11).
            st: self.stills,
            re,
            err,
        };
        if let Err(why) = list.validate() {
            tracing::warn!(
                session = %self.session,
                rev = list.rev,
                "places: a pl that breaks the contract ({why}) is not sent"
            );
            return;
        }
        if !st.input_open {
            tracing::trace!(
                session = %self.session,
                answers = re.is_some(),
                "places: input not open; the pl is not sent (the state goes when it opens)"
            );
            return;
        }
        st.outbox.push_back(list);
        if st.outbox.len() > OUTBOX_MAX {
            st.outbox.pop_front();
        } else if st.outbox.len() == OUTBOX_MAX {
            // Once per fill: it stays full until the sender takes it all.
            tracing::debug!(
                session = %self.session,
                max = OUTBOX_MAX,
                "places: the outbox is full; until it is sent each new pl drops the oldest (each \
                 one carries the whole state)"
            );
        }
        self.outbox_ready.notify_one();
    }
}

/// A list read in flight on a blocking thread, and when it started.
type Reading = (tokio::task::JoinHandle<anyhow::Result<Listed>>, Instant);

/// An enumeration of the other windows in flight on a blocking thread, and when it started.
type WindowsReading = (
    tokio::task::JoinHandle<Result<OtherWindows, String>>,
    Instant,
);

/// The session's places: reads the monitor list every [`LIST_EVERY`] while the session could have
/// places, looks at the switch's deadline every [`TICK_EVERY`], and sends what the cell queues, in
/// order, on the reliable `input` channel — the one writer of `pl`. Ends with the session (`stop`)
/// or the peer. Not started for a session whose cell is off.
///
/// The list is read by `lister` on a blocking thread (`spawn_blocking`); this task never blocks.
/// A read past [`LIST_WITHIN`] is said once and none other starts until it returns. The other
/// windows are enumerated by `windows` the same way, one at a time, only while
/// [`PlacesCell::windows_due`]; and the `wl` answers go with the `pl` messages.
pub async fn places_task(
    cell: Arc<PlacesCell>,
    lister: Option<PlacesLister>,
    windows: Option<WindowsLister>,
    control_tx: mpsc::Sender<PeerControl>,
    stop: Arc<AtomicBool>,
    sid: String,
) {
    let mut windows_reading: Option<WindowsReading> = None;
    let mut windows_slow_said = false;
    let mut list_tick = tokio::time::interval(LIST_EVERY);
    list_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut look = tokio::time::interval(TICK_EVERY);
    look.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut reading: Option<Reading> = None;
    let mut slow_said = false;
    tracing::debug!(
        session = %sid,
        every_ms = LIST_EVERY.as_millis() as u64,
        lister = lister.is_some(),
        "places task: started"
    );
    loop {
        let deadline = reading
            .as_ref()
            .map(|(_, at)| *at + LIST_WITHIN)
            .unwrap_or_else(|| Instant::now() + LIST_EVERY);
        tokio::select! {
            _ = list_tick.tick() => {
                if reading.is_none() && cell.wants_list() {
                    if let Some(lister) = lister.clone() {
                        reading = Some((tokio::task::spawn_blocking(move || lister()), Instant::now()));
                        slow_said = false;
                    }
                }
            }
            _ = look.tick() => cell.tick(Instant::now()),
            joined = async {
                match reading.as_mut() {
                    Some((handle, _)) => handle.await,
                    None => std::future::pending().await,
                }
            } => {
                let started = reading.take().map_or_else(Instant::now, |(_, at)| at);
                match joined {
                    Ok(read) => {
                        tracing::trace!(session = %sid, took_ms = ms(started, Instant::now()), "places: list read returned");
                        cell.set_list(read.map_err(|e| format!("{e:#}")), started);
                    }
                    Err(e) => tracing::warn!(session = %sid, "places: the list read did not finish: {e}"),
                }
            }
            () = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)), if reading.is_some() && !slow_said => {
                slow_said = true;
                tracing::warn!(
                    session = %sid,
                    within_ms = LIST_WITHIN.as_millis() as u64,
                    "places: the monitor list read has not returned (the display configuration has \
                     no timeout); no other read starts until it does"
                );
            }
            () = tokio::time::sleep_until(tokio::time::Instant::from_std(
                windows_reading.as_ref().map_or_else(Instant::now, |(_, at)| *at + LIST_WITHIN),
            )), if windows_reading.is_some() && !windows_slow_said => {
                windows_slow_said = true;
                tracing::warn!(
                    session = %sid,
                    within_ms = LIST_WITHIN.as_millis() as u64,
                    "places: the other windows' list has not returned; no other starts until it \
                     does, and until then each wlq is answered from the last list"
                );
            }
            joined = async {
                match windows_reading.as_mut() {
                    Some((handle, _)) => handle.await,
                    None => std::future::pending().await,
                }
            } => {
                let started = windows_reading.take().map_or_else(Instant::now, |(_, at)| at);
                match joined {
                    Ok(read) => cell.set_windows(read, started),
                    Err(e) => {
                        tracing::warn!(session = %sid, "places: the window list did not finish: {e}");
                        cell.set_windows(Err(format!("it did not finish: {e}")), started);
                    }
                }
            }
            () = cell.outbox_ready().notified() => {}
        }
        if stop.load(Ordering::SeqCst) {
            tracing::debug!(session = %sid, "places task: the session is ending");
            break;
        }
        // Past the overdue point (this wake, and each after it until the read returns).
        if windows_reading.is_some() && windows_slow_said {
            let answered = cell.answer_waiting();
            if answered > 0 {
                tracing::debug!(session = %sid, answered, "places: wlq answered from the last list: the read is overdue");
            }
        }
        if windows_reading.is_none() && cell.windows_due(Instant::now()) {
            if let Some(windows) = windows.clone() {
                windows_reading = Some((
                    tokio::task::spawn_blocking(move || windows()),
                    Instant::now(),
                ));
                windows_slow_said = false;
            }
        }
        let out = cell.take_outbox();
        let lists = cell.take_window_lists();
        if out.is_empty() && lists.is_empty() {
            continue;
        }
        let wl = lists.len();
        let mut texts = Vec::with_capacity(out.len() + lists.len());
        for list in lists {
            match AgentDataMessage::WindowList(list).to_json() {
                Ok(json) => texts.push(json),
                Err(e) => {
                    tracing::warn!(session = %sid, "places: a wl could not be serialised: {e}")
                }
            }
        }
        for list in &out {
            match AgentDataMessage::Places(list.clone()).to_json() {
                Ok(json) => {
                    tracing::trace!(
                        session = %sid,
                        rev = list.rev,
                        choose = list.choose,
                        re = ?list.re,
                        err = list.err.map_or("-", PlaceRefusal::as_str),
                        "places: pl sent"
                    );
                    texts.push(json);
                }
                Err(e) => {
                    tracing::warn!(session = %sid, "places: a pl could not be serialised: {e}")
                }
            }
        }
        if texts.is_empty() {
            continue;
        }
        match tokio::time::timeout(
            SEND_WITHIN,
            control_tx.send(PeerControl::SendReliable(texts)),
        )
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(_)) => {
                tracing::debug!(session = %sid, "places task: the peer is gone");
                break;
            }
            Err(_) => tracing::warn!(
                session = %sid,
                within_ms = SEND_WITHIN.as_millis() as u64,
                lost = out.len(),
                lost_wl = wl,
                "places: the peer's control queue stayed full; the pl and wl are lost (the \
                 viewer's plq asks again for a pl; a wl is answered once)"
            ),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
