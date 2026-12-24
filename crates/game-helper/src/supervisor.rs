//! The helper's decisions, free of Windows: when to launch the game, when a start failed, when to
//! stop launching, when the game hangs and is closed, and when to bring the game's window back to
//! the front. [`Desktop`] is the Windows half (`windows.rs`); the tests give it a fake desktop and
//! their own clock.
//!
//! Everything here happens only while the app's signal allows it ([`Signal::Allowed`]: a session
//! is live and the owner's settings match the installed record). Without it the helper does
//! nothing at all — the person at the PC can close the game, minimize it, use other windows.
//!
//! # A signal read seconds ago is not a permission
//!
//! A tick reads the signal at its start, then looks at the desktop, which under a full CPU can take
//! 16–25 s; a session may end, and another begin, in that time. So every action — the launch,
//! `WM_CLOSE`, TerminateProcess, bringing the window to the front — reads the signal again right
//! before it ([`Desktop::signal`]); not set any more, the action is not done, the signal's going off
//! is taken in at once (the counts stop with it) and the rest of the tick does nothing. The count
//! toward closing a game whose window went, and a closing begun, count only time the helper
//! watched the signal: two ticks' reads more than [`SIGNAL_GAP_MAX`] apart, and they start over.
//! The count after the helper's launch runs on the clock from the launch («A launch's fate»). A
//! slow tick is logged ([`slow_tick`]).
//!
//! # A launch's fate
//!
//! A launch of the helper's waits for the game's window (`launch_pending`: the viewer's
//! «Игра запускается»). So does a game the helper is about to close as hung and launch again (its
//! window gone while its process runs, counted toward [`WINDOW_LOST_AFTER`], or being closed) as
//! long as a launch follows: the viewer is not told «Игра не запущена» while the helper restarts
//! it. The window up, the launch has come; up at [`FAST_EXIT_WITHIN`] after it, the launch has
//! survived. The game — every process of the record's two exes — gone before that is a failed
//! start, and the next launch waits [`backoff`], counted from when the game went.
//!
//! A loader may hand over to a process the record does not know (Scryde's `ScrydeGame_Lite.exe`
//! starts `ScrydeGame.exe`, an anticheat updater, which starts `ScrydeGame.bin` 3.7 s after the
//! loader exited), and for those seconds nothing of the game runs. So a launch exe that is not the
//! window exe, gone with nothing of the game after it (no process of the window exe seen since the
//! launch, its window never up), is not a failed start yet: for [`HANDOVER_WITHIN`] the launch
//! stays pending and nothing is launched. A process of the game in that time, and the launch goes
//! on; none, and it is a failed start. There is no wait for a game that is its own launch exe, a
//! window exe's process seen and then gone, a game the helper closed as hung, or a launch
//! [`LAUNCHER_WAIT_MAX`] old. The signal off pauses the wait; the next session goes on with it,
//! counted from when the loader went (below).
//!
//! A session's end does not end a launch whose window has not come: a viewer replaced by the next
//! one turns the signal off for a second or two, and that may be right after the helper's launch.
//! The next session keeps such a launch, unless its own session gave up, and the one after it too
//! while its window has not come: pending, its counts going on. Those are anchored on the launch,
//! on the clock, and neither a new session nor a slow tick restarts them — it is the helper's own
//! launch and its window never came, so the lost window's restart (someone at the PC may be at it)
//! does not apply, and viewers coming and going every minute cannot keep it from its count. It
//! stays the launch while one of the game's processes it was last seen as runs; during its
//! loader's handover, at most [`HANDOVER_WITHIN`] after the loader went, any process of the game
//! counts as its; and while it has seen only its loader run, a process of the window exe counts as
//! its, since the loader may have handed over and exited while no session was looking. A game
//! started by hand then — the helper's loader handed over unseen, or died — is taken for the
//! launch. Other processes — the game started by hand between sessions — end it, and
//! nothing is closed for it. It is not the new session's launch: its end, or its closing as hung,
//! is never a failed start, and the launch after it comes at once, as the session's first. After a
//! long stretch with no session the next session's first look may find its counts long over: a
//! game of that launch without its window is closed then — a loader that exited in the gap gets
//! no [`HANDOVER_WITHIN`] after it — and a loader still running past
//! [`LAUNCHER_WAIT_MAX`] is given up on then, with the failed-launch mark. A game that always hangs
//! without its window, under sessions each shorter than [`WINDOW_WITHIN`], is so closed and
//! launched again about every two minutes and never gets the mark. The launch is kept in the
//! helper's memory only, not in `state.json`: a helper restarted forgets it.
//!
//! # A game that hangs
//!
//! The game's processes running with no window is not always a game starting: Scryde's own crash
//! report («Scryde Crash Report») keeps `ScrydeGame.bin` alive until someone closes it, and a viewer
//! who sees only the game's window cannot. The helper calls the game hung when
//!
//! - its window was up and has been gone [`WINDOW_LOST_AFTER`] while the process that showed it
//!   still runs — up in this session or in an earlier one of this helper's run, so a session
//!   started again after the crash still finds it; or
//! - [`WINDOW_WITHIN`] after the helper's launch no window has come at all — counted from the
//!   launch across sessions (above); a game the helper did not launch is never counted so;
//!
//! in both only while no loader is starting the game (it may be patching) and [`HANDOVER_WITHIN`]
//! after the last one exited. It then asks the game's windows to close (`WM_CLOSE`), waits up to
//! [`CLOSE_GRACE`] and ends what is left with TerminateProcess — processes whose path cannot be read
//! are never touched. The usual restart policy follows. A loader still running
//! [`LAUNCHER_WAIT_MAX`] after the helper's launch with no window ever is not closed: the helper
//! gives up until the next session. The closing, the giving up and the 5-minute summary say what
//! the game's processes show instead of its window: the class and title of each of their visible
//! top-level windows.
//!
//! # A game in front, under another window
//!
//! The front is not the top: a game can have the front while another program's window lies over
//! it — in practice one always on top that got there while the game's window was gone — and a
//! press there reaches that window. While the game has the front and is not minimized, each tick
//! walks up the z-order from its window ([`Desktop::covering`]) for windows that take clicks over
//! it ([`over_game`]). One decision ([`Covering::lift`]): covers not always on top (or the game
//! always on top itself), and the game's window goes to the top of its band ([`Lift::Top`]); a
//! cover always on top while the game is not, and the game is made always on top
//! ([`Lift::Topmost`]). Both without activating it, asynchronously. The helper undoes exactly its
//! own always on top ([`Desktop::unpin`]) once the signal goes off, the game leaves the front, its
//! window changes or goes, or an always-on-top window of AFKLink's own comes over it — right below
//! the window in front when that is another program's and not always on top, so a window the
//! person just brought forward stays over the game. A game always on top by itself is never
//! changed. AFKLink's always-on-top windows (its pair request waits for a person) are never
//! covers, and the game is never put above one; AFKLink's main window is an ordinary cover. No
//! other window is ever touched. Raises in a row wait [`focus_delay`] of their count (1 s,
//! doubling, at most 10 s); a look with nothing to lift the game above starts it over. Only the
//! helper can do this for an elevated game (the agent's `SetWindowPos` on it is refused). A helper
//! ended by its task while the game is made always on top cannot undo it: the game stays so until
//! its window closes. Independently, the agent's input guard tells the viewer the game is not in
//! focus while presses land on a cover.
//!
//! # A named window
//!
//! The app names the game's window it wants in front by holding the event [`crate::front_name`]:
//! its existence is the name. The helper never takes a window from the app: each look asks only
//! of the windows it matched to its record itself whether they are named. One decision
//! ([`choose_window`]): exactly one named is the window brought forward, the front judged against
//! its process alone (another client in front is a window to bring it forward from); none or
//! several, and nothing is brought forward — but for the record's only game with one window,
//! whose window comes forward as before names. The launch and hang rules never read the name:
//! they read the game's window as before. Every action checks the window again and reads the
//! signal again; without the signal nothing is looked at.
//!
//! # A game's launcher
//!
//! A game whose rule is «Открывать лаунчер» has a launcher in the record and no launch exe: the
//! helper never launches the game itself, and so never closes it as hung. While the app holds the
//! game's `Launch.<index>` — never on Allow alone, whatever the record — it starts the launcher's
//! program at the launcher's own level ([`crate::Start::of`]) — only while its program still asks
//! for the level the record has (a launcher that updates itself may ask for another) — at most
//! once per [`LAUNCHER_START_INTERVAL`] (across sessions), the signal and `Launch.<index>` read
//! again right before. It does not wait for the launcher's window, counts no start or failure and
//! writes nothing of it into `state.json`: the agent judges by windows, and counts the failures. A window of the
//! launcher's window exe with its class is a candidate like the game's ([`choose_window`]): named,
//! it is brought forward with the same ladder, never raised above another window or made always
//! on top. The launcher's processes are never the game's: not counted as it running, not waited
//! for, closed or ended.
//!
//! # A game with several windows
//!
//! The core decides that a launch is wanted: it holds `Launch.<index>` while a session stands on a
//! closed window of the game. The helper starts one at a time and judges its own launch — by the
//! window of a process that showed none at the launch, and that client's own process and minute
//! ([`Supervisor::may_launch`]). It counts no clients; a game with one window goes as released.
//!
//! # «Игра не запускается»: the failed-launch mark
//!
//! Giving up ends the launches of one session only. The mark the app shows lives longer
//! ([`StateFile::failed_launch_since_ms`]): set when the helper gives up, kept across sessions and
//! across the helper's own restarts ([`Supervisor::carry_over`] reads the last `state.json` back;
//! it launches nothing), and cleared only when the game is seen to run — its window up at
//! [`FAST_EXIT_WITHIN`] after a launch, however it was started. A setup removes `state.json`, so a
//! new installation starts clean.

use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

use crate::log::{unix_ms, Level, Log};
use crate::record::{file_name, LauncherEntry, Record, RunLevel};

/// How often the helper looks: the signal, the game's processes, its window, the front window.
pub const POLL: Duration = Duration::from_millis(500);

/// A tick — the signal read, the look, the actions, `state.json` — longer than this is said, with
/// how long it took ([`slow_tick`]). A tick takes milliseconds; under a full CPU at below-normal
/// task priority it took 16–25 s (see [`crate::TASK_PRIORITY`]).
pub const SLOW_TICK: Duration = Duration::from_secs(2);

/// Two ticks' reads of the signal further apart than this — a [`SLOW_TICK`] and the [`POLL`] after
/// it — and the helper cannot vouch the signal stayed set in between: the app may have ended a
/// session and begun another. The count toward closing a game whose window went, and a closing
/// begun, start over then: time the helper did not see allowed is not counted toward an action.
pub const SIGNAL_GAP_MAX: Duration = Duration::from_millis(2_500);

/// After a launch, the next one waits at least this long (GameGuard's own interval is 30 s): a game
/// that dies on start does not get started twice a second. The first launch of a session is at
/// once.
pub const LAUNCH_MIN_INTERVAL: Duration = Duration::from_secs(30);

/// The game (every one of its processes) gone this soon after a launch is a failed start: it crashed
/// on start or never came up. A minute covers a loader handing over to the game (5 s for Scryde)
/// and an anticheat's update window many times over. Gone later, a run counts as one
/// only if its window was up at this mark: a game that crashed at 10 s and hangs on in its crash
/// report has not run. A loader gone before any process of the window exe ran first gets
/// [`HANDOVER_WITHIN`] for one to come (the module's «A launch's fate»).
pub const FAST_EXIT_WITHIN: Duration = Duration::from_secs(60);

/// No game window this long after the helper's launch, and no loader running (a loader may patch
/// for 60–120 s): the game hangs, and is closed. While a loader runs, it is only
/// said, once.
pub const WINDOW_WITHIN: Duration = Duration::from_secs(120);

/// The game's window gone this long while the process that showed it still runs: the game crashed
/// or hangs. After a normal close Scryde's `ScrydeGame.bin` lives on about 9 s; 30 s leaves room
/// to spare. A window back sooner starts the count over.
pub const WINDOW_LOST_AFTER: Duration = Duration::from_secs(30);

/// A loader that exits hands over to the game: the game's window gets this long after that before
/// the game counts as hung (Scryde's is up 3.8 s after the loader exits).
/// And a loader of the helper's launch gone with nothing of the game after it gets this long, from
/// the look that found the game gone, for a process of the game to come before the launch is a
/// failed start: it may hand over through a process the record does not know (Scryde's
/// `ScrydeGame_Lite.exe`: `ScrydeGame.bin` came 3.7 s after; the module's «A launch's fate»).
pub const HANDOVER_WITHIN: Duration = WINDOW_LOST_AFTER;

/// Asked to close (`WM_CLOSE` to its windows), a hung game gets this long to exit before what is
/// left of it is ended with TerminateProcess.
pub const CLOSE_GRACE: Duration = Duration::from_secs(10);

/// The exit code of a game process the helper ends.
pub const TERMINATE_EXIT_CODE: u32 = 1;

/// A loader still running this long after the helper's launch, with no game window ever: the helper
/// gives up until the next session (and sets the failed-launch mark, «Игра не запускается» in the
/// app until the game runs) and leaves the loader alone — it may be downloading a patch, or waiting
/// for someone to press «Play». Scryde's anticheat update takes seconds; 10 min leaves room for
/// other games' patches.
pub const LAUNCHER_WAIT_MAX: Duration = Duration::from_secs(10 * 60);

/// The pause after the n-th failed start in a row: 30 s, doubling, at most [`BACKOFF_MAX`]
/// counted from when the game went.
pub const BACKOFF_BASE: Duration = Duration::from_secs(30);
pub const BACKOFF_MAX: Duration = Duration::from_secs(5 * 60);

/// A launcher started (or refused for its level) waits this long before the next start: as long
/// as the agent waits for its window before it counts a failure, so a slow launcher (Steam
/// updating, Scryde patching itself) is never started twice mid-startup.
pub const LAUNCHER_START_INTERVAL: Duration = Duration::from_secs(60);

/// Failed starts in a row after which the helper launches nothing more until the next session —
/// otherwise a broken game would loop start-crash for hours.
pub const MAX_FAILED_STARTS: u32 = 3;

/// Focus refused: the next try after 1 s, doubling, at most 10 s — not every half second, which
/// would only make the taskbar button flash. Starts over on success or when another window comes to
/// the front.
pub const FOCUS_RETRY_MIN: Duration = Duration::from_secs(1);
pub const FOCUS_RETRY_MAX: Duration = Duration::from_secs(10);

/// A summary line this often while allowed, so a long session's log shows the helper alive.
pub const SUMMARY_EVERY: Duration = Duration::from_secs(5 * 60);

/// `state.json`'s format.
pub const STATE_FORMAT: u32 = 1;

/// What the app's signal said on a tick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Signal {
    /// Set: a session is live, and the owner's settings are what the record was installed for.
    Allowed,
    /// The app is running and does not allow it now.
    NotSet,
    /// No signal object: the app is not running (or not this build).
    Absent,
    /// Opening or reading it failed: treated as not allowed.
    Unreadable(String),
}

impl Signal {
    pub(crate) fn describe(&self) -> String {
        match self {
            Self::Allowed => "set (a session is live)".to_string(),
            Self::NotSet => "not set (no session, or the settings do not allow it)".to_string(),
            Self::Absent => "absent (the app is not running)".to_string(),
            Self::Unreadable(e) => format!("unreadable ({e})"),
        }
    }
}

/// The helper's state, as `state.json` gives it to the app.
///
/// No value is added for a hung game being closed: an app built before it reads `state.json` with
/// this same enum, and a value it does not know fails the whole file (format 1) — it would show no
/// state at all. That is [`HelperState::Launching`] with a `reason` saying so.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HelperState {
    /// Not allowed: nothing is done.
    Idle,
    /// Allowed, the game is not running, the next launch is not due yet.
    Waiting,
    /// Launched, or the game's processes run with no window: starting, or — `reason` says which —
    /// its loader gone and its handover waited for ([`HANDOVER_WITHIN`]), its window gone and the
    /// count before it is closed running, or a hung game being closed.
    Launching,
    /// The game's window is up.
    Running,
    /// No more launches this session: [`MAX_FAILED_STARTS`] failed starts in a row, or a loader
    /// that ran [`LAUNCHER_WAIT_MAX`] with no game window. What the app shows for it outlives the
    /// session: [`StateFile::failed_launch_since_ms`].
    GaveUp,
    /// Windows refused to start the launch exe at this task's level, or the record is unusable:
    /// the owner has to confirm the setup again.
    NeedsSetup,
}

impl HelperState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Waiting => "waiting",
            Self::Launching => "launching",
            Self::Running => "running",
            Self::GaveUp => "gave_up",
            Self::NeedsSetup => "needs_setup",
        }
    }
}

/// `state.json`, beside the helper's log: what the app shows. Written on every change and every
/// [`crate::STATE_REFRESH`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateFile {
    pub format: u32,
    pub state: HelperState,
    pub reason: String,
    /// When the state began, Unix ms.
    pub since_ms: u64,
    /// When this file was written, Unix ms: an old one means the helper stopped.
    pub updated_ms: u64,
    pub pid: u32,
    pub elevated: bool,
    /// Launches this session, and failed starts in a row.
    pub launches: u32,
    pub failed_starts: u32,
    /// Since the helper started: focus returned by each method, and refused.
    /// `focus_set_foreground` counts SetForegroundWindow with and without the unassigned key before
    /// it ([`FocusMethod::KeyThenSetForeground`]).
    pub focus_set_foreground: u32,
    pub focus_uia: u32,
    pub focus_refused: u32,
    /// The helper launched the game itself in this session and waits for its window: from the
    /// launch until the window comes, the start fails (the game gone — for a loader gone with
    /// nothing of the game after it, once its handover has had [`HANDOVER_WITHIN`] — or closed as
    /// hung) or the helper gives up — and only while the app allows it to act. Also for such a
    /// launch of an earlier session, kept while its window has not come (the module's «A launch's
    /// fate»). Also while the
    /// helper is about to close the game as hung and launch it again: its window gone while its
    /// process runs (a crash report keeping it alive), or the closing itself — when a launch
    /// follows. Never for a game started by hand before its window is up, one Windows refused to
    /// close, one whose closing gives up, or the pause before the next launch. The app tells the
    /// sessions' heartbeats, and the viewer says «Игра запускается» (`game.launching` in the
    /// contract).
    ///
    /// A field with a default, not a state: an app built before it ignores it (no
    /// `deny_unknown_fields`), and this app reads an older helper's file as `false`.
    #[serde(default)]
    pub launch_pending: bool,
    /// The failed-launch mark (the module's «Игра не запускается»): since when, Unix ms — when the
    /// helper gave up, in this run or one before it. `None`: the game has not failed to start, or
    /// has run since. The app shows «Игра не запускается» while it is set.
    ///
    /// A field with a default, like `launch_pending`: an app built before it ignores it, and this
    /// app reads an older helper's file as `None` (and then goes by `state == gave_up` alone).
    #[serde(default)]
    pub failed_launch_since_ms: Option<u64>,
}

impl StateFile {
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        let state: StateFile =
            serde_json::from_slice(bytes).map_err(|e| format!("state.json unreadable: {e}"))?;
        if state.format != STATE_FORMAT {
            return Err(format!("state.json has format {}", state.format));
        }
        Ok(state)
    }
}

/// The game's window: a visible top-level window of one of its processes, with the bound class —
/// or, `launcher`, of its launcher's window exe with the launcher's class.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GameWindow {
    pub id: usize,
    /// The process it belongs to.
    pub pid: u32,
    pub minimized: bool,
    /// A window of the game's launcher: brought forward when named, never raised or pinned.
    pub launcher: bool,
}

/// A window the look matched to the record (a visible top-level window of one of the game's
/// processes, with the bound class), in the order Windows listed it, and whether the app names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub window: usize,
    pub pid: u32,
    /// [`crate::front_name`] of it: `Ok(true)` it exists, `Ok(false)` not, `Err` not read.
    pub named: Result<bool, String>,
    /// A window of the game's launcher (its window exe, its class), not of the game.
    pub launcher: bool,
}

/// The app's names among the candidates, for the choice and the log.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Naming {
    /// The candidates the app names: (window, pid).
    pub named: Vec<(usize, u32)>,
    /// The candidates whose name was not read: (window, why).
    pub unread: Vec<(usize, String)>,
}

impl Naming {
    /// What the helper does with the names, for its log.
    fn describe(&self) -> String {
        let taken = match self.named.len() {
            0 => "none",
            1 => "followed",
            _ => "ignored",
        };
        format!(
            "the app's names: (window, pid) {:?}, not read {:?}: {taken}",
            self.named, self.unread
        )
    }
}

/// Whether a visible top-level window is a candidate: `game` — its process is one of the game's
/// exes; `of_launcher` — of the launcher's window exe. `Some(false)`: the game's, with the bound
/// class; `Some(true)`: the launcher's, with its class; `None`: neither, whatever the app names.
pub fn candidate_of(
    record: &Record,
    launcher: Option<&LauncherEntry>,
    game: bool,
    of_launcher: bool,
    class: &str,
) -> Option<bool> {
    if of_launcher {
        return launcher
            .is_some_and(|l| l.class_matches(class))
            .then_some(true);
    }
    (game && record.class_matches(class)).then_some(false)
}

/// The game's window among `candidates`, and what the front is judged against.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Chosen {
    /// The game's window as before names — the one in front, else the first: what the launch and
    /// the hang rules read. (window, pid)
    pub window: Option<(usize, u32)>,
    /// The one window the app names, if exactly one: what is brought forward.
    pub named: Option<(usize, u32)>,
    /// That window is the launcher's.
    pub launcher: bool,
    /// The processes whose window in front counts as the game's ([`Foreground::Game`]): the named
    /// window's alone, else all the game's.
    pub front_pids: Vec<u32>,
    pub naming: Naming,
}

/// The one decision on the matched windows (the module's «A named window»). `candidates`: the
/// windows matched to the record — the game's, and its launcher's — in Windows' order; `front`:
/// the window in front; `game_pids`: the game's processes. The game's window is chosen as before
/// names, among the game's own; exactly one named, the game's or the launcher's, is the window to
/// bring forward, the front judged against its process alone.
pub fn choose_window(candidates: &[Candidate], front: usize, game_pids: &[u32]) -> Chosen {
    let mut naming = Naming::default();
    let mut named = Vec::new();
    for c in candidates {
        match &c.named {
            Ok(true) => {
                naming.named.push((c.window, c.pid));
                named.push(c);
            }
            Ok(false) => {}
            Err(why) => naming.unread.push((c.window, why.clone())),
        }
    }
    let game = || candidates.iter().filter(|c| !c.launcher);
    let window = game()
        .find(|c| c.window == front)
        .or_else(|| game().next())
        .map(|c| (c.window, c.pid));
    let one = match named.as_slice() {
        [one] => Some(*one),
        _ => None,
    };
    Chosen {
        window,
        named: one.map(|c| (c.window, c.pid)),
        launcher: one.is_some_and(|c| c.launcher),
        front_pids: one.map_or_else(|| game_pids.to_vec(), |c| vec![c.pid]),
        naming,
    }
}

/// The window in front, as far as focus is concerned.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Foreground {
    /// None: the secure desktop (an elevation prompt), the lock screen, a switch in progress.
    #[default]
    Nothing,
    /// A window of one of the game's processes — its splash, a dialog, the game itself.
    Game,
    /// A window or menu of AFKLink itself: never taken from, so the person at the PC can always
    /// turn the mode off.
    AfkLink {
        exe: String,
    },
    /// A menu is open in the front window's thread: someone is using it.
    Menu {
        exe: String,
    },
    Other {
        window: usize,
        exe: String,
    },
    /// Its process could not be read.
    Unreadable {
        window: usize,
        error: String,
    },
}

/// One look at the desktop.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Observation {
    /// Processes in this Windows session whose full path is the launch exe or the window exe.
    pub game_pids: Vec<u32>,
    /// Those of `game_pids` that are the launch exe, when it is not also the window exe: a loader,
    /// which may be patching before the game starts.
    pub loader_pids: Vec<u32>,
    /// Processes in this session named like either exe whose path could not be read (access
    /// denied): maybe the game, so it is not launched next to them — and never closed.
    pub unreadable: Vec<u32>,
    /// The game's window as before names ([`Chosen::window`]).
    pub window: Option<GameWindow>,
    /// The window the app names ([`Chosen::named`]): the one brought forward.
    pub named: Option<GameWindow>,
    /// The window in front, judged against [`Chosen::front_pids`].
    pub foreground: Foreground,
    /// The app's names among the game's windows ([`choose_window`]).
    pub naming: Naming,
    /// The processes with a window of the game: a launch has come when one not among them at the
    /// launch shows one.
    pub window_pids: Vec<u32>,
    /// The process the helper started exited since the last look: its pid and exit code.
    pub launched_exit: Option<(u32, Option<i32>)>,
    /// Why its exit code is not known, when Windows said.
    pub launched_exit_note: Option<String>,
    /// With no game window (`window` is `None`): the visible top-level windows of `game_pids`,
    /// ordered by pid and window — what the game shows instead (a crash report's dialog, a
    /// splash), for the log. Empty while the game's window is up.
    pub shown: Vec<ShownWindow>,
}

/// A visible top-level window of the game's processes that is not the game's window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShownWindow {
    pub pid: u32,
    pub window: usize,
    pub class: String,
    pub title: String,
}

/// What the game's processes show instead of its window, for the log.
fn shown(windows: &[ShownWindow]) -> String {
    if windows.is_empty() {
        return "no visible window of theirs".to_string();
    }
    let each: Vec<String> = windows
        .iter()
        .map(|w| {
            format!(
                "window {:#x} of pid {} (class {:?}, title {:?})",
                w.window, w.pid, w.class, w.title
            )
        })
        .collect();
    format!("what they show: {}", each.join(", "))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaunchError {
    /// `ERROR_ELEVATION_REQUIRED` (740): the exe needs administrator, this task runs without.
    ElevationRequired,
    NotFound(String),
    Other(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusMethod {
    SetForeground,
    /// An unassigned key ([`UNASSIGNED_VK`]) sent by the helper, then SetForegroundWindow: the
    /// helper's own input makes it the process that received the last input event, which Windows
    /// asks of a caller before it hands over the front.
    KeyThenSetForeground,
    Uia,
}

impl FocusMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SetForeground => "SetForegroundWindow",
            Self::KeyThenSetForeground => "an unassigned key (0xE8) and SetForegroundWindow",
            Self::Uia => "UI Automation SetFocus",
        }
    }
}

/// The key of the ladder's second step: VK 0xE8, which Windows leaves unassigned — no layout maps
/// it to a character, no shortcut uses it, and a program that sees it ignores it.
pub const UNASSIGNED_VK: u16 = 0xE8;

/// What one rung of the focus ladder answers ([`focus_ladder`]): whether Windows granted the call,
/// and whether the game's window was in front within the rung's short wait.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Answer {
    pub granted: bool,
    pub in_front: bool,
}

/// The process of the window in front, as the ladder's third rung asks about it: UI Automation's
/// `SetFocus` waits on that process (its timeout, 0x800705B4, every time when the process is
/// suspended), so it is not asked of a suspended one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrontProcess {
    pub pid: u32,
    pub exe: String,
    /// Threads waiting suspended, of all its threads: suspended when all are ([`all_suspended`]).
    pub suspended_threads: u32,
    pub threads: u32,
}

impl FrontProcess {
    pub fn suspended(&self) -> bool {
        all_suspended(self.suspended_threads, self.threads)
    }
}

/// The one predicate of a suspended process: it has threads, and every one waits suspended
/// (`windows.rs` counts a thread so: waiting, reason `Suspended` or `WrSuspended`).
pub fn all_suspended(suspended_threads: u32, threads: u32) -> bool {
    threads > 0 && suspended_threads == threads
}

/// Whether focus may be asked for with this window in front — part of the one check before the
/// ladder (`windows.rs`): from another program's window, and from the game's own process only to
/// restore its bound window while that is minimized (`game_minimized`: one of the game's other
/// windows is in front). Never from AFKLink's own window, a menu, no window, or one that cannot be
/// read.
pub fn front_allows(foreground: &Foreground, game_minimized: bool) -> Result<(), String> {
    match foreground {
        Foreground::Other { .. } => Ok(()),
        Foreground::Game if game_minimized => Ok(()),
        Foreground::Game => Err("the game's process has the front now".into()),
        Foreground::Nothing => Err("no window is in front".into()),
        Foreground::AfkLink { exe } => Err(format!("AFKLink's own window is in front ({exe})")),
        Foreground::Menu { exe } => Err(format!("a menu is open in front ({exe})")),
        Foreground::Unreadable { error, .. } => {
            Err(format!("the window in front cannot be read ({error})"))
        }
    }
}

/// The steps the focus ladder is made of, one Windows call each (`windows.rs`), on the game's
/// window the caller has just checked. No step touches another window or presses anything but
/// [`UNASSIGNED_VK`].
pub trait FocusSteps {
    /// Right before the key and before UI Automation: the app's signal still allows it, and the
    /// window in front is still the one the ladder began with. `Err`: why the ladder stops.
    fn still(&mut self) -> Result<(), String>;
    /// Restore the game's window if it is minimized (`ShowWindowAsync(SW_RESTORE)`): what was done,
    /// or `None` when it is not minimized.
    fn restore(&mut self) -> Option<String>;
    /// SetForegroundWindow on the game's window, then a short wait for it to be in front.
    fn set_foreground(&mut self) -> Answer;
    /// [`UNASSIGNED_VK`] down and up in one SendInput; only the down in, the up once more.
    /// `Ok(resent)`: the pair went in (`resent`: the up needed its second try); `Err` says why not.
    fn unassigned_key(&mut self) -> Result<bool, String>;
    /// The process of the window in front now: `Ok(None)` when no window is in front.
    fn front_process(&mut self) -> Result<Option<FrontProcess>, String>;
    /// UI Automation's SetFocus on the game's window and a short wait: `None` when UI Automation did
    /// not start, else whether the game was in front, or what it answered.
    fn uia_set_focus(&mut self) -> Option<Result<bool, String>>;
}

/// The one decision of how the helper asks for the front, in order, each rung only when the one
/// before left the game behind: (a) SetForegroundWindow; (b) [`UNASSIGNED_VK`] down and up, then
/// SetForegroundWindow again; (c) UI Automation's SetFocus — skipped when the window in front
/// belongs to a suspended process (it would wait out its timeout and answer nothing). Before (b)
/// and (c) the signal and the window in front are looked at again ([`FocusSteps::still`]). `detail`
/// says what each rung answered, or why it was skipped.
pub fn focus_ladder(steps: &mut impl FocusSteps, mut detail: Vec<String>) -> FocusOutcome {
    let done = |method, detail: Vec<String>| FocusOutcome {
        method: Some(method),
        detail: detail.join("; "),
    };
    let refused = |detail: Vec<String>| FocusOutcome {
        method: None,
        detail: detail.join("; "),
    };
    if let Some(restored) = steps.restore() {
        detail.push(restored);
    }
    let first = steps.set_foreground();
    detail.push(format!(
        "SetForegroundWindow={}, {}",
        first.granted,
        front_word(first.in_front)
    ));
    if first.in_front {
        return done(FocusMethod::SetForeground, detail);
    }
    if let Err(why) = steps.still() {
        detail.push(format!("stopped before the key 0xE8: {why}"));
        return refused(detail);
    }
    match steps.unassigned_key() {
        Ok(resent) => {
            let second = steps.set_foreground();
            detail.push(format!(
                "key 0xE8 sent{}, SetForegroundWindow={}, {}",
                if resent {
                    " (its release once more)"
                } else {
                    ""
                },
                second.granted,
                front_word(second.in_front)
            ));
            if second.in_front {
                return done(FocusMethod::KeyThenSetForeground, detail);
            }
        }
        Err(e) => detail.push(format!(
            "key 0xE8 not sent ({e}): SetForegroundWindow not asked again"
        )),
    }
    match steps.front_process() {
        Ok(Some(front)) if front.suspended() => {
            detail.push(format!(
                "UI Automation skipped: the window in front belongs to a suspended process \
                 ({}, pid {}, {}/{} threads suspended), which cannot answer it",
                front.exe, front.pid, front.suspended_threads, front.threads
            ));
            return refused(detail);
        }
        Ok(_) => {}
        // Not known: asked all the same; its timeout bounds the wait.
        Err(e) => detail.push(format!("the front process's threads not read ({e})")),
    }
    if let Err(why) = steps.still() {
        detail.push(format!("stopped before UI Automation: {why}"));
        return refused(detail);
    }
    match steps.uia_set_focus() {
        None => detail.push("UI Automation unavailable".into()),
        Some(Ok(true)) => {
            detail.push("UI Automation SetFocus ok, in front".into());
            return done(FocusMethod::Uia, detail);
        }
        Some(Ok(false)) => detail.push("UI Automation SetFocus ok, not in front".into()),
        Some(Err(e)) => detail.push(format!("UI Automation SetFocus: {e}")),
    }
    refused(detail)
}

fn front_word(in_front: bool) -> &'static str {
    if in_front {
        "in front"
    } else {
        "not in front"
    }
}

/// How a focus try went: the method that brought the game to the front, or `None` when Windows
/// refused every one; `detail` says what each step answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FocusOutcome {
    pub method: Option<FocusMethod>,
    pub detail: String,
}

/// Another program's window above the game's in z-order that takes clicks over part of it
/// ([`over_game`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cover {
    pub window: usize,
    pub pid: u32,
    /// Its exe's file name, or why it was not read.
    pub exe: String,
    pub class: String,
    /// `WS_EX_TOPMOST`: always on top. `HWND_TOP` does not put the game above such a window
    /// unless the game is always on top too.
    pub topmost: bool,
    /// The pixels of the game's frame it covers.
    pub overlap: i64,
}

/// A rectangle on screen, right and bottom exclusive (as Windows' `RECT`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    /// Its pixels: 0 when it is empty or inverted.
    pub fn area(self) -> i64 {
        let w = i64::from(self.right) - i64::from(self.left);
        let h = i64::from(self.bottom) - i64::from(self.top);
        if w <= 0 || h <= 0 {
            0
        } else {
            w.saturating_mul(h)
        }
    }

    /// The pixels it shares with `other`.
    pub fn overlap(self, other: Rect) -> i64 {
        Rect {
            left: self.left.max(other.left),
            top: self.top.max(other.top),
            right: self.right.min(other.right),
            bottom: self.bottom.min(other.bottom),
        }
        .area()
    }
}

/// What the walk up from the game's window reads of one window above it ([`over_game`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Above {
    pub pid: u32,
    pub visible: bool,
    /// `DWMWA_CLOAKED` is not 0: on another virtual desktop, or hidden by the shell.
    pub cloaked: bool,
    /// `WS_EX_LAYERED` with `WS_EX_TRANSPARENT`: clicks go through it (an overlay).
    pub click_through: bool,
    /// The pixels of the game's frame it covers (0 when its frame cannot be read; a minimized
    /// window lies off the screen).
    pub overlap: i64,
}

/// The one rule of a window over the game: visible, not cloaked, not click-through, not of the
/// game's processes, and over the game's frame.
pub fn over_game(above: &Above, game_pids: &[u32]) -> bool {
    above.visible
        && !above.cloaked
        && !above.click_through
        && !game_pids.contains(&above.pid)
        && above.overlap > 0
}

/// AFKLink's own processes: `afklink-app.exe`, the portable `AFKLink-<version>….exe`, the
/// `AFKLink.exe` the bot sends.
pub fn is_afklink(exe: &str) -> bool {
    let name = file_name(exe).to_ascii_lowercase();
    name.starts_with("afklink") && name.ends_with(".exe")
}

/// How the game's window is put above the windows over it ([`Desktop::raise`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lift {
    /// `HWND_TOP`: the top of its band — above every cover not always on top, or above every
    /// cover when the game is always on top itself.
    Top,
    /// `HWND_TOPMOST`: the game made always on top, above a cover always on top. The helper
    /// remembers it did, and undoes it ([`Desktop::unpin`]).
    Topmost,
}

impl Lift {
    pub fn call(self) -> &'static str {
        match self {
            Self::Top => "SetWindowPos HWND_TOP",
            Self::Topmost => "SetWindowPos HWND_TOPMOST",
        }
    }
}

/// Why [`Desktop::unpin`] did not undo the game's always on top.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotUndone {
    /// The window is gone, or not the game's any more: nothing to undo on it.
    Gone(String),
    /// Windows refused the call on the game's window.
    Refused(String),
}

/// The game's window the helper made always on top ([`Lift::Topmost`]), to be undone.
#[derive(Clone, Copy, Debug)]
struct Pinned {
    window: GameWindow,
    at: Instant,
    /// An undo was refused: the next refusal is said at debug.
    refused: bool,
}

/// What lies above the game's window ([`Desktop::covering`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Covering {
    /// The game's own window is always on top (`WS_EX_TOPMOST`).
    pub game_topmost: bool,
    /// The game's frame, in pixels.
    pub game_area: i64,
    /// Windows over it, AFKLink's always-on-top ones aside.
    pub covers: Vec<Cover>,
    /// A window of AFKLink's own that is always on top lies over the game: its pair request, which
    /// waits for a person. The game is never put above it.
    pub ours_on_top: bool,
    /// The walk up the z-order stopped early, and why: the covers found are the ones below that.
    pub stopped: Option<String>,
}

impl Covering {
    /// The one decision of raising the game: nothing over it, `None`; a cover always on top while
    /// the game is not, [`Lift::Topmost`] — `HWND_TOP` would leave the game below it; any other
    /// cover, [`Lift::Top`]. With AFKLink's always-on-top window over the game, the game is never
    /// put above it: only `HWND_TOP` while the game is not always on top, over covers that are not.
    pub fn lift(&self) -> Option<Lift> {
        let topmost_cover = self.covers.iter().any(|c| c.topmost);
        if self.ours_on_top {
            (!self.game_topmost && self.covers.iter().any(|c| !c.topmost)).then_some(Lift::Top)
        } else if self.covers.is_empty() {
            None
        } else if !self.game_topmost && topmost_cover {
            Some(Lift::Topmost)
        } else {
            Some(Lift::Top)
        }
    }

    /// What decides [`Self::lift`], to say a change once.
    fn key(&self) -> (Option<Lift>, Vec<usize>, bool) {
        (
            self.lift(),
            self.covers.iter().map(|c| c.window).collect(),
            self.ours_on_top,
        )
    }

    /// The covers, for the log (never a title).
    pub fn describe(&self) -> String {
        let each: Vec<String> = self
            .covers
            .iter()
            .map(|c| {
                format!(
                    "window {:#x} of {} (pid {}, class {:?}), {}always on top, over {} px ({}% of \
                     the game)",
                    c.window,
                    c.exe,
                    c.pid,
                    c.class,
                    if c.topmost { "" } else { "not " },
                    c.overlap,
                    c.overlap.saturating_mul(100) / self.game_area.max(1)
                )
            })
            .collect();
        format!(
            "{}; the game {}always on top{}{}",
            if each.is_empty() {
                "nothing over the game".to_string()
            } else {
                each.join("; ")
            },
            if self.game_topmost { "" } else { "not " },
            if self.ours_on_top {
                "; an always-on-top window of AFKLink's own is over it"
            } else {
                ""
            },
            self.stopped.as_ref().map_or(String::new(), |why| format!(
                "; the walk stopped early: {why}"
            ))
        )
    }
}

/// One of the game's processes as the helper is about to close it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GameProcess {
    pub pid: u32,
    pub path: String,
    /// When it started (`GetProcessTimes`, 100 ns units since 1601): ids are reused, so this tells
    /// the process named here from a later one with the same id.
    pub started: u64,
}

/// A visible top-level window of the game's processes, and how `WM_CLOSE` to it went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClosedWindow {
    pub pid: u32,
    pub window: usize,
    pub class: String,
    pub title: String,
    /// `Err`: what Windows answered (or that the window was gone before the message).
    pub posted: Result<(), String>,
}

/// What [`Desktop::close_windows`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CloseRequest {
    /// The processes confirmed the game's — this session, one of the record's two exes — with
    /// their start times, for [`Desktop::terminate`].
    pub processes: Vec<GameProcess>,
    /// Ids not closed, and why: gone, not the game any more, not readable.
    pub skipped: Vec<(u32, String)>,
    pub windows: Vec<ClosedWindow>,
    /// The windows could not be listed: no `WM_CLOSE` went out.
    pub windows_error: Option<String>,
    /// What Windows says of the processes, for the log (debug): the integrity levels of the game's
    /// processes, once each, and of the helper — why a `WM_CLOSE` or TerminateProcess is refused.
    pub notes: Vec<String>,
}

/// How TerminateProcess on one of the game's processes went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TerminateOutcome {
    /// Ended within the short wait after it: its exit code.
    Ended(Option<u32>),
    /// TerminateProcess went through; the process had not ended by the end of the short wait.
    Requested,
    /// It had ended on its own before: its exit code.
    AlreadyEnded(Option<u32>),
    /// Not the process named any more (gone, or its id another process's): nothing was done.
    NotTheGame(String),
    /// Access denied: a helper without rights, a game with them.
    Denied(String),
    Failed(String),
}

/// The Windows half.
pub trait Desktop {
    /// The app's signal as it is now — read again right before every action: the tick's own read
    /// may be seconds old by then (the module's «A signal read seconds ago…»).
    fn signal(&mut self) -> Signal;
    /// The app's [`crate::launch_name`] of game `index` as it is now: read right before a launch.
    fn launch_signal(&mut self, index: usize) -> Signal;
    /// The level `exe` asks for now, with why — its manifest and the owner's (`sid`) and the
    /// machine's compatibility layers, by [`crate::run_level_for`], as the setup reads it. Read as
    /// data, never run. `Err`: the program or a layer could not be read.
    fn program_level(&mut self, sid: &str, exe: &str) -> Result<(RunLevel, String), String>;
    /// The clock those reads are timed with: how long after the tick's own read an action came.
    fn now(&mut self) -> Instant;
    /// The game's processes and windows — and, with `launcher`, its launcher's windows (never its
    /// processes as the game's).
    fn observe(
        &mut self,
        record: &Record,
        launcher: Option<&LauncherEntry>,
    ) -> Result<Observation, String>;
    /// Start the launch exe, with no arguments, in its folder, the way `how` says
    /// ([`crate::Start`]; never another way after a failure): the new process's id.
    fn launch(
        &mut self,
        exe: &str,
        how: crate::Start,
        log: &mut impl Log,
    ) -> Result<u32, LaunchError>;
    /// Restore the window if it is minimized and bring it to the front ([`focus_ladder`]) — checked
    /// first to be the game's still, or with [`GameWindow::launcher`], `launcher`'s.
    fn focus(
        &mut self,
        record: &Record,
        launcher: Option<&LauncherEntry>,
        window: GameWindow,
    ) -> FocusOutcome;
    /// The window in front, for the log: its class, whether it is visible, its `DWMWA_CLOAKED`,
    /// whether its process is suspended. Read only when a line about it is written.
    fn describe_front(&mut self, window: usize) -> String;
    /// What lies above the game's window in z-order and over it ([`Covering`]), walking up from
    /// it. Reads only. `Err`: the game's window, or its frame, could not be read.
    fn covering(&mut self, window: GameWindow, game_pids: &[u32]) -> Result<Covering, String>;
    /// Raise the game's window — checked first to be the game's still — without activating it:
    /// `SetWindowPos` with `HWND_TOP` or `HWND_TOPMOST` ([`Lift`]) and `SWP_NOMOVE`, `SWP_NOSIZE`,
    /// `SWP_NOACTIVATE`, `SWP_ASYNCWINDOWPOS` (posted to the game's thread: a hung game cannot hold
    /// the helper). No other window is touched. `Err`: why not, or what Windows answered.
    fn raise(&mut self, record: &Record, window: GameWindow, lift: Lift) -> Result<(), String>;
    /// Undo [`Lift::Topmost`] on the game's window, checked first to be the game's still (a window
    /// gone, or another's now, is not touched: [`NotUndone::Gone`]). With another program's window
    /// in front that is not always on top, nor the desktop or the shell — one the person may have
    /// just brought forward — the game goes right below it (`SetWindowPos` after it, which also
    /// drops always on top; refused, `HWND_NOTOPMOST`); otherwise `HWND_NOTOPMOST`. The same flags
    /// as [`Self::raise`]. `Ok`: which call was made.
    fn unpin(&mut self, record: &Record, window: GameWindow) -> Result<String, NotUndone>;
    /// Post `WM_CLOSE` to every visible top-level window of these processes, each process first
    /// checked to be the game's: in this Windows session, its full path one of the record's two
    /// exes. Posted, not sent: a hung window cannot hold the helper.
    fn close_windows(&mut self, record: &Record, pids: &[u32]) -> CloseRequest;
    /// End one process with TerminateProcess, if it is still the one [`Self::close_windows`]
    /// confirmed — the same path and start time, checked on the handle that ends it — then wait a
    /// moment for its exit code.
    fn terminate(&mut self, record: &Record, process: &GameProcess) -> TerminateOutcome;
}

/// The pause after `failed` failed starts in a row.
pub fn backoff(failed: u32) -> Duration {
    if failed == 0 {
        return Duration::ZERO;
    }
    BACKOFF_BASE
        .saturating_mul(1 << (failed - 1).min(16))
        .min(BACKOFF_MAX)
}

/// The pause after `refused` refused focus tries in a row.
pub fn focus_delay(refused: u32) -> Duration {
    FOCUS_RETRY_MIN
        .saturating_mul(1 << refused.saturating_sub(1).min(16))
        .min(FOCUS_RETRY_MAX)
}

/// The warning for a tick that took `took`, when it is longer than [`SLOW_TICK`]; `None` otherwise.
pub fn slow_tick(took: Duration) -> Option<String> {
    (took > SLOW_TICK).then(|| {
        format!(
            "tick took {} (over {}: the PC is loaded, or Windows answered slowly); each action in \
             it read the app's signal again first",
            secs(took),
            secs(SLOW_TICK)
        )
    })
}

fn secs(d: Duration) -> String {
    format!("{:.1} s", d.as_secs_f64())
}

fn mins(d: Duration) -> String {
    format!("{:.1} min", d.as_secs_f64() / 60.0)
}

fn code(code: Option<u32>) -> String {
    code.map_or("unknown".to_string(), |c| c.to_string())
}

/// What one session (one stretch of [`Signal::Allowed`]) has done: a new session starts it over.
#[derive(Debug, Default)]
struct Period {
    last_launch: Option<Instant>,
    launch: Option<Launch>,
    gone_at: Option<Instant>,
    failed_starts: u32,
    gave_up: bool,
    /// Why, with `gave_up`: for `state.json`.
    gave_up_why: String,
    launches: u32,
    waiting_noted: bool,
    focus: FocusRetry,
    raise: RaiseRetry,
    /// The game's processes run with no window, and it is counted against them.
    blind: Option<Blind>,
    /// The last look a loader that is starting the game was running.
    loader_at: Option<Instant>,
    /// Those loaders at the last look of the game running without its window: for
    /// `launch_pending`'s why, and its bound ([`LAUNCHER_WAIT_MAX`]).
    starting_loaders: Vec<u32>,
    closing: Option<Closing>,
    /// Since when the game's window has been up on every look, this session: a minute of it takes
    /// the failed-launch mark off, however the game was started.
    window_since: Option<Instant>,
}

/// Since when the failed-launch mark is set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MarkSince {
    /// Set in this run of the helper.
    Now(Instant),
    /// Carried over from the last run's `state.json`, Unix ms.
    Carried(u64),
}

impl MarkSince {
    fn unix_ms(self, now: Instant, wall: SystemTime) -> u64 {
        match self {
            Self::Now(at) => unix_ms(
                wall.checked_sub(now.saturating_duration_since(at))
                    .unwrap_or(wall),
            ),
            Self::Carried(ms) => ms,
        }
    }
}

#[derive(Debug)]
struct Launch {
    at: Instant,
    pid: u32,
    window_seen: bool,
    survived: bool,
    /// A process of the window exe — one of the game's that is not a loader — seen at a look since
    /// the launch: the loader has handed over, and the game gone from then on is a failed start at
    /// once (no wait for a handover).
    game_seen: bool,
    /// Looks since the launch at which only loaders of the game ran: for the log.
    loader_looks: u32,
    /// The launched process's exit, once seen: its code (`None` inside: Windows gave none).
    exit: Option<Option<i32>>,
    /// The loader gone with nothing of the game after it: since the look that found the game gone,
    /// its handover is waited for ([`HANDOVER_WITHIN`]) — the launch stays, pending, and nothing is
    /// launched (the module's «A launch's fate»).
    handover_since: Option<Instant>,
    /// Waits for a handover this launch has had (a loader back during one, then gone again, gets
    /// another): for the log.
    handovers: u32,
    /// Kept from an earlier session, its window not come (the module's «A launch's fate»).
    from_earlier: bool,
    /// The game's processes at the last look that saw them, else the launched one: what it is
    /// known by in a later session.
    pids: Vec<u32>,
    /// The processes that showed a window of the game at the launch: the launch has come when
    /// another one shows one (empty for a first client: any window).
    before: Vec<u32>,
    /// A client beside others: the process that showed its window — what it is judged by.
    client: Option<u32>,
}

impl Launch {
    fn new(at: Instant, pid: u32, before: Vec<u32>) -> Self {
        Self {
            before,
            from_earlier: false,
            pids: vec![pid],
            at,
            pid,
            window_seen: false,
            survived: false,
            game_seen: false,
            loader_looks: 0,
            exit: None,
            handover_since: None,
            handovers: 0,
            client: None,
        }
    }

    /// How the launched process went, for the log.
    fn exit_note(&self) -> String {
        match self.exit {
            Some(Some(code)) => format!("exited with code {code}"),
            Some(None) => "exited, its exit code unknown".to_string(),
            None => "its exit not seen yet".to_string(),
        }
    }
}

/// [`Supervisor::handover`]: whether a launch whose game is gone waits for its loader's handover.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Handover {
    /// Waited for (begun at this look or before): the launch stays.
    Waiting,
    /// Waited for in vain: a failed start, the game gone at this look.
    RanOut(Instant),
    /// Not waited for: the game's going is judged now.
    No,
}

/// The game's processes running with no window.
#[derive(Debug)]
struct Blind {
    /// Its window was up and went, the process that showed it still running ([`WINDOW_LOST_AFTER`]);
    /// else a launch of the helper's whose window has not come yet ([`WINDOW_WITHIN`]).
    lost: bool,
    /// When the window went (or, in a session begun without it, when that session began); the
    /// launch, for a window that has not come.
    since: Instant,
    /// A loader running past the count: said once.
    loader_noted: bool,
}

/// A hung game being closed.
#[derive(Debug)]
struct Closing {
    at: Instant,
    /// When the game counts as gone for the restart policy: when its window went; for a window
    /// that never came, when the helper decided.
    gone_at: Instant,
    lost: bool,
    /// The game's processes when the helper decided, and those confirmed the game's.
    pids: Vec<u32>,
    processes: Vec<GameProcess>,
    stage: Stage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// `WM_CLOSE` posted; TerminateProcess once [`CLOSE_GRACE`] has passed.
    Asked,
    /// TerminateProcess called then; said once more if the game outlives [`CLOSE_GRACE`] after it.
    Ended { at: Instant, late_noted: bool },
    /// Windows refused (or nothing could be confirmed the game's): nothing more is tried until the
    /// game goes, its window comes back or the session ends.
    Refused,
}

impl Stage {
    fn describe(self) -> &'static str {
        match self {
            Self::Asked => "after WM_CLOSE",
            Self::Ended { .. } => "after TerminateProcess",
            Self::Refused => "after Windows refused to close it",
        }
    }

    fn reason(self) -> String {
        match self {
            Self::Asked => format!(
                "closing the hung game: WM_CLOSE sent to its windows, TerminateProcess if it is \
                 still there after {}",
                secs(CLOSE_GRACE)
            ),
            Self::Ended { .. } => {
                "closing the hung game: TerminateProcess done, waiting for it to exit".to_string()
            }
            Self::Refused => {
                "the game hangs and Windows refused to close it (access denied): waiting"
                    .to_string()
            }
        }
    }
}

#[derive(Debug, Default)]
struct FocusRetry {
    refused: u32,
    retry_at: Option<Instant>,
    /// The window that was in front when focus was last refused, and the window the app named
    /// then: either changed, the tries start over.
    refused_on: Option<(usize, Option<usize>)>,
}

#[derive(Debug, Default, Clone, Copy)]
struct Totals {
    focus_set_foreground: u32,
    focus_key: u32,
    focus_uia: u32,
    focus_refused: u32,
    /// The game raised above the windows over it ([`Desktop::raise`]), and raises refused.
    raised: u32,
    raise_refused: u32,
    /// The game made always on top ([`Lift::Topmost`]).
    pinned: u32,
}

/// Raising the game above the windows over it, while it has the front ([`Supervisor::uncover`]).
#[derive(Debug, Default)]
struct RaiseRetry {
    /// Raises in a row: the next waits [`focus_delay`] of it. Starts over on the first look with
    /// nothing to lift the game above, and when the game leaves the front.
    raises: u32,
    next_at: Option<Instant>,
    /// What decided the last look ([`Covering::key`]), or the last failed read's text: a line when
    /// it changes.
    said: Option<String>,
}

pub struct Supervisor {
    record: Record,
    state: HelperState,
    reason: String,
    since: Instant,
    dirty: bool,
    signal: Option<Signal>,
    allowed: bool,
    /// When a tick last read the signal set, at its start: the next tick's read more than
    /// [`SIGNAL_GAP_MAX`] after it, and the counts toward closing the game start over. Only the
    /// ticks' own reads count — one right before an action says the signal is set then, not that
    /// it stayed set since the tick began.
    signal_seen_at: Option<Instant>,
    needs_setup: Option<String>,
    period: Period,
    running: bool,
    unreadable: Vec<u32>,
    observe_failures: u32,
    left_alone: Option<String>,
    totals: Totals,
    last_summary: Instant,
    /// The process that showed the game's window last, while it runs — kept across sessions: a
    /// session begun after a crash finds it without its window.
    window_owner: Option<u32>,
    /// Since when the helper has seen that process run without the game's window — kept across
    /// sessions like it, for the log only: the count toward closing the game starts over with each
    /// session (`Period`), and a new session says how long the window has been gone in all.
    window_gone_at: Option<Instant>,
    /// Loaders that were running while the game's window was up: they stay beside the game and
    /// start nothing, unlike a loader that comes after.
    resident_loaders: Vec<u32>,
    /// The process the helper started for a launch judged failed, while it lives: no other launch
    /// of a game with several windows until it is gone (a launcher refusing a second instance and
    /// lingering). Across sessions: the helper keeps the process's handle to see it exit.
    lingering: Option<u32>,
    /// `state.json`'s `launch_pending` as last written ([`Self::launch_pending`]): a change is
    /// logged with why, and written at once.
    launch_pending: bool,
    /// `launch_pending` is on for a launch the helper predicts after closing the game as hung
    /// ([`Self::relaunch_after_hang`]): its going off with no launch and no pause is a drift
    /// between that prediction and [`Self::follow_game`], said as a warning.
    pending_relaunch: bool,
    /// The failed-launch mark (the module's «Игра не запускается»): kept across sessions, and
    /// across the helper's restarts through [`Self::carry_over`].
    failed_launch: Option<MarkSince>,
    /// The game's window the helper made always on top: undone ([`Self::unpin`]) when the signal
    /// goes off, the game leaves the front, or its window changes — kept across ticks until then.
    pinned: Option<Pinned>,
    /// The app's names as last said ([`Self::note_naming`]): a change is said once.
    naming: Naming,
    /// The game's index in the record: its launches wait for [`crate::launch_name`] of it.
    index: usize,
    /// The record's only game, with one window: `Allow` alone lets it launch — the one window
    /// closed is the game not running — and its window is brought forward without a name, as
    /// before places. Any other record: `Launch.<index>`, and only a named window.
    alone: bool,
    /// How its program is started from the task.
    start: crate::Start,
    /// Its windows: one goes as released; several, the rule of [`Self::may_launch`].
    slots: usize,
    /// Whether the helper launches it at all (`Served::launches`); else it is never closed as hung.
    launches: bool,
    /// Why a launch is not made, as last said ([`Self::may_launch`]): a change is said once.
    refused: Option<String>,
    /// The game's launcher and how it is started (the module's «A game's launcher»).
    launcher: Option<(LauncherEntry, crate::Start)>,
    /// When the helper last started the launcher — kept across sessions, so viewers coming and
    /// going start it at most once per [`LAUNCHER_START_INTERVAL`]. A start refused for its level
    /// sets it too: the program is read again no sooner.
    launcher_at: Option<Instant>,
    /// Why the launcher is not started, as last said: a change is said once.
    launcher_refused: Option<String>,
}

impl Supervisor {
    /// One game of the record (`Served`): its index, its clients at most, whether launched,
    /// whether it is the record's only game with one window, and how it is started.
    pub fn serve(
        mut self,
        index: usize,
        slots: usize,
        launches: bool,
        alone: bool,
        start: crate::Start,
    ) -> Self {
        (self.index, self.slots, self.launches) = (index, slots, launches);
        (self.alone, self.start) = (alone, start);
        self
    }

    /// The game's launcher (`Served::launcher`): started on `Launch.<index>` only, its named
    /// window brought forward.
    pub fn with_launcher(mut self, launcher: Option<(LauncherEntry, crate::Start)>) -> Self {
        self.launcher = launcher;
        self
    }

    pub fn new(record: Record, now: Instant) -> Self {
        Self {
            record,
            state: HelperState::Idle,
            reason: "started; the app's signal not read yet".to_string(),
            since: now,
            dirty: true,
            signal: None,
            allowed: false,
            signal_seen_at: None,
            needs_setup: None,
            period: Period::default(),
            running: false,
            unreadable: Vec::new(),
            observe_failures: 0,
            left_alone: None,
            totals: Totals::default(),
            last_summary: now,
            window_owner: None,
            window_gone_at: None,
            resident_loaders: Vec::new(),
            lingering: None,
            launch_pending: false,
            pending_relaunch: false,
            failed_launch: None,
            pinned: None,
            naming: Naming::default(),
            index: 0,
            alone: true,
            start: crate::Start::AsTask,
            slots: 1,
            launches: true,
            refused: None,
            launcher: None,
            launcher_at: None,
            launcher_refused: None,
        }
    }

    pub fn state(&self) -> HelperState {
        self.state
    }

    /// Whether the failed-launch mark is set (`state.json`'s `failed_launch_since_ms`).
    pub fn failed_launch(&self) -> bool {
        self.failed_launch.is_some()
    }

    /// At the helper's start: the mark its last run left in `state.json` (`previous`, read back
    /// from its own data directory) is kept — a mark for the app's window only: nothing is launched
    /// for it, and the next session tries as any would. An older helper's file has none.
    pub fn carry_over(&mut self, previous: &StateFile, wall: SystemTime, log: &mut impl Log) {
        let Some(since_ms) = previous.failed_launch_since_ms else {
            log.line(
                Level::Debug,
                &format!(
                    "the last run's {} has no failed-launch mark (it was {}: {})",
                    crate::STATE_FILE,
                    previous.state.as_str(),
                    previous.reason
                ),
            );
            return;
        };
        let ago = Duration::from_millis(unix_ms(wall).saturating_sub(since_ms));
        log.line(
            Level::Info,
            &format!(
                "the last run's failed-launch mark is carried over (set {} ago; that run was {}: \
                 {}): the app shows «Игра не запускается» until the game runs {} with its window; \
                 nothing is launched for it",
                mins(ago),
                previous.state.as_str(),
                previous.reason,
                secs(FAST_EXIT_WITHIN)
            ),
        );
        self.failed_launch = Some(MarkSince::Carried(since_ms));
        self.dirty = true;
    }

    /// The helper gave up (`why`): the mark is set, or stays as it was set first.
    fn mark_failed_launch(&mut self, now: Instant, why: &str, log: &mut impl Log) {
        match self.failed_launch {
            Some(since) => log.line(
                Level::Debug,
                &format!(
                    "the failed-launch mark stays ({}): given up again — {why}",
                    match since {
                        MarkSince::Now(at) => format!(
                            "set {} ago in this run",
                            mins(now.saturating_duration_since(at))
                        ),
                        MarkSince::Carried(ms) => format!("carried over, set at {ms} ms"),
                    }
                ),
            ),
            None => {
                self.failed_launch = Some(MarkSince::Now(now));
                self.dirty = true;
                log.line(
                    Level::Info,
                    &format!(
                        "failed-launch mark set ({why}): the app shows «Игра не запускается» \
                         until the game runs {} with its window — in this session, a later one, \
                         or after the helper restarts",
                        secs(FAST_EXIT_WITHIN)
                    ),
                );
            }
        }
    }

    /// The game ran (`why`): the mark, if set, is taken off.
    fn clear_failed_launch(&mut self, why: &str, log: &mut impl Log) {
        if self.failed_launch.take().is_some() {
            self.dirty = true;
            log.line(
                Level::Info,
                &format!(
                    "failed-launch mark taken off: {why}; the app no longer shows «Игра не \
                     запускается»"
                ),
            );
        }
    }

    /// Whether a launch of the helper's waits for the game's window now (`state.json`'s
    /// `launch_pending`).
    pub fn launch_pending(&self) -> bool {
        self.launch_pending
    }

    /// Whether `state.json` has something new since the last call.
    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    pub fn state_file(
        &self,
        now: Instant,
        wall: SystemTime,
        pid: u32,
        elevated: bool,
    ) -> StateFile {
        let since = wall
            .checked_sub(now.saturating_duration_since(self.since))
            .unwrap_or(wall);
        StateFile {
            format: STATE_FORMAT,
            state: self.state,
            reason: self.reason.clone(),
            since_ms: unix_ms(since),
            updated_ms: unix_ms(wall),
            pid,
            elevated,
            launches: self.period.launches,
            failed_starts: self.period.failed_starts,
            // The state file's count of SetForegroundWindow takes the key-assisted ones too: the
            // app reads the file's format as it is.
            focus_set_foreground: self
                .totals
                .focus_set_foreground
                .saturating_add(self.totals.focus_key),
            focus_uia: self.totals.focus_uia,
            focus_refused: self.totals.focus_refused,
            launch_pending: self.launch_pending,
            failed_launch_since_ms: self.failed_launch.map(|since| since.unix_ms(now, wall)),
        }
    }

    pub fn tick(
        &mut self,
        now: Instant,
        signal: Signal,
        desktop: &mut impl Desktop,
        log: &mut impl Log,
    ) {
        self.step(now, signal, desktop, log);
        self.note_launch_pending(now, log);
    }

    /// Whether a launch of the helper's waits for the game's window — and why, either way. Only
    /// while allowed, with nothing asking for the setup and not given up: a launch of this session
    /// whose window has not come, or a game the helper is about to launch again — its window gone
    /// while its process runs (counted toward [`WINDOW_LOST_AFTER`]) or being closed as hung — when
    /// a launch follows the closing ([`Self::relaunch_after_hang`]; not after Windows refused it).
    fn launch_pending_now(&self, now: Instant) -> (bool, String) {
        if !self.allowed {
            return (false, "not allowed by the app".to_string());
        }
        if self.needs_setup.is_some() {
            return (false, "the setup is needed again".to_string());
        }
        if self.period.gave_up {
            return (false, format!("given up ({})", self.period.gave_up_why));
        }
        if let Some(closing) = &self.period.closing {
            if matches!(closing.stage, Stage::Refused) {
                return (
                    false,
                    "the game hangs and Windows refused to close it: nothing more is tried until \
                     it goes, its window comes back or the session ends"
                        .to_string(),
                );
            }
            // TerminateProcess went through and the game outlived its grace after it: nothing
            // more is tried until it goes — no launch is in sight (said once, by the warning).
            if let Stage::Ended {
                at,
                late_noted: true,
            } = closing.stage
            {
                return (
                    false,
                    format!(
                        "the hung game still runs {} after TerminateProcess: nothing more is \
                         tried until it goes, its window comes back or the session ends",
                        secs(now.saturating_duration_since(at))
                    ),
                );
            }
            return match self.relaunch_after_hang(now, closing.gone_at) {
                Ok(how) => (
                    true,
                    format!(
                        "closing the hung game: {} ({} ago), then launching it again ({how})",
                        closing.stage.describe(),
                        secs(now.saturating_duration_since(closing.at))
                    ),
                ),
                Err(why) => (
                    false,
                    format!(
                        "the game hangs and is being closed ({}), but {why}",
                        closing.stage.describe()
                    ),
                ),
            };
        }
        if let Some(blind) = self.period.blind.as_ref().filter(|b| b.lost) {
            let gone = now.saturating_duration_since(blind.since);
            let owner = self.window_owner.unwrap_or_default();
            let starting = &self.period.starting_loaders;
            // A launch exe started after the window went holds the closing off as long as it
            // runs (`watch_window`) — a patch, a launcher waiting for «Play», someone at the PC:
            // past the bound a loader of the helper's own launch gets, no launch is in sight.
            if !starting.is_empty() && gone >= LAUNCHER_WAIT_MAX {
                return (
                    false,
                    format!(
                        "its window has been gone {} while its process (pid {owner}) runs, and a \
                         launch exe started after it went still runs (pids {starting:?}), past {}: \
                         the closing waits for it, and nothing says the game is starting — it \
                         may be patching, or waiting for someone",
                        mins(gone),
                        mins(LAUNCHER_WAIT_MAX)
                    ),
                );
            }
            let when = if !starting.is_empty() {
                format!(
                    "{} after the launch exe running beside it (pids {starting:?}) exits",
                    secs(HANDOVER_WITHIN)
                )
            } else if let Some(at) = self.period.loader_at.filter(|at| *at >= blind.since) {
                format!(
                    "at {} since it went, and not before {} after the launch exe that ran \
                     meanwhile exited ({} ago)",
                    secs(WINDOW_LOST_AFTER),
                    secs(HANDOVER_WITHIN),
                    secs(now.saturating_duration_since(at))
                )
            } else {
                format!("at {}", secs(WINDOW_LOST_AFTER))
            };
            return match self.relaunch_after_hang(now, blind.since) {
                Ok(how) => (
                    true,
                    format!(
                        "its window is gone {} while its process (pid {owner}) runs: the helper \
                         closes it as hung {when} and launches it again ({how})",
                        secs(gone)
                    ),
                ),
                Err(why) => (
                    false,
                    format!(
                        "the game's window went and its process runs on (counted as maybe hung), \
                         but {why}"
                    ),
                ),
            };
        }
        match &self.period.launch {
            None => (
                false,
                "no launch of the helper's this session waits for the window (none yet, or the \
                 last one is over)"
                    .to_string(),
            ),
            // Come at the launch, or back after it went (a count toward closing the game ended).
            Some(launch) if launch.window_seen => (
                false,
                format!(
                    "the game's window is up, {} after the helper's launch",
                    secs(now.saturating_duration_since(launch.at))
                ),
            ),
            Some(Launch {
                at,
                pid,
                handover_since: Some(since),
                ..
            }) => (
                true,
                format!(
                    "launched pid {pid} {} ago; its loader went {} ago with nothing of the game \
                     after it — the game's process is waited for up to {}",
                    secs(now.saturating_duration_since(*at)),
                    secs(now.saturating_duration_since(*since)),
                    secs(HANDOVER_WITHIN)
                ),
            ),
            Some(launch) => (
                true,
                format!(
                    "launched pid {} {} ago, its window not up yet (game pids running: {})",
                    launch.pid,
                    secs(now.saturating_duration_since(launch.at)),
                    if self.running { "yes" } else { "none yet" }
                ),
            ),
        }
    }

    /// A hung game closed — counted gone at `gone_at`, as [`Self::follow_game`] will count it —
    /// whether the helper launches it again: `Ok` with when, `Err` why not. The closing ends this
    /// session's launch of the helper's, if one runs: as a failed start unless it ran
    /// [`FAST_EXIT_WITHIN`] with its window up at the mark — and the last allowed failed start
    /// gives up ([`MAX_FAILED_STARTS`]), nothing launched after it. (Given up already, or the setup
    /// needed: the caller has said so first. The record always names a launch exe: one without is
    /// refused at load.)
    fn relaunch_after_hang(&self, now: Instant, gone_at: Instant) -> Result<String, String> {
        let Some(launch) = &self.period.launch else {
            return Ok(format!(
                "not launched by the helper this session: {}",
                self.relaunch_when(now, gone_at, self.period.failed_starts)
            ));
        };
        let ran = gone_at.saturating_duration_since(launch.at);
        if launch.from_earlier {
            return Ok(format!(
                "the helper's launch of an earlier session (pid {}), never a failed start: {}",
                launch.pid,
                self.relaunch_when(now, gone_at, self.period.failed_starts)
            ));
        }
        if ran >= FAST_EXIT_WITHIN && launch.window_seen && launch.survived {
            return Ok(format!(
                "a normal run of {} after the helper's launch: {}",
                secs(ran),
                self.relaunch_when(now, gone_at, 0)
            ));
        }
        let n = self.period.failed_starts + 1;
        if n >= MAX_FAILED_STARTS {
            return Err(format!(
                "its closing ends the helper's launch (pid {}, {} before the game went) as failed \
                 start {n} of {MAX_FAILED_STARTS} in a row: the helper gives up then and launches \
                 nothing more this session",
                launch.pid,
                secs(ran)
            ));
        }
        Ok(format!(
            "failed start {n} of {MAX_FAILED_STARTS} in a row for the helper's launch (pid {}, {} \
             before the game went): {}",
            launch.pid,
            secs(ran),
            self.relaunch_when(now, gone_at, n)
        ))
    }

    /// When the launch after a hung game's closing comes — [`Self::next_launch_at`] as it will
    /// be once the game is gone (counted gone at `gone_at`, `failed` failed starts in a row then):
    /// at once, or after what is left of the pause, during which nothing is pending.
    fn relaunch_when(&self, now: Instant, gone_at: Instant, failed: u32) -> String {
        let Some(last) = self.period.last_launch else {
            return "launched as soon as it is gone".to_string();
        };
        let min = last + LAUNCH_MIN_INTERVAL;
        let due = if failed > 0 {
            min.max(gone_at + backoff(failed))
        } else {
            min
        };
        if due <= now {
            return "launched as soon as it is gone".to_string();
        }
        format!(
            "launched again once it is gone, not before {} from now ({}); not pending while it \
             waits",
            secs(due - now),
            if failed > 0 {
                format!(
                    "the pause after {failed} failed start(s) in a row: {} from when it counts as \
                     gone",
                    secs(backoff(failed))
                )
            } else {
                format!("{} after the last launch", secs(LAUNCH_MIN_INTERVAL))
            }
        )
    }

    /// A relaunch predicted while the game was closed did not come: allowed, no setup needed, not
    /// given up, the game gone, no launch of the helper's running and none held off by a pause
    /// ([`Self::next_launch_at`]) — `Some` with what the helper sees. `None` for every way a
    /// prediction legitimately ends: the window back, the signal off, a refusal, the pause.
    fn relaunch_drift(&self, now: Instant) -> Option<String> {
        if !self.allowed || self.needs_setup.is_some() || self.period.gave_up || self.running {
            return None;
        }
        if self.period.launch.is_some() {
            return None;
        }
        if self.next_launch_at().is_some_and(|due| due > now) {
            return None;
        }
        Some(format!(
            "the game is gone, no launch of the helper's runs, no pause holds one (failed starts \
             {}, last launch {})",
            self.period.failed_starts,
            self.period
                .last_launch
                .map_or("none".to_string(), |at| format!(
                    "{} ago",
                    secs(now.saturating_duration_since(at))
                ))
        ))
    }

    /// `launch_pending` for `state.json`: a change is logged with why and written at once — the
    /// viewer's «Игра запускается» begins and ends with it.
    fn note_launch_pending(&mut self, now: Instant, log: &mut impl Log) {
        let (pending, why) = self.launch_pending_now(now);
        let was_relaunch = std::mem::replace(
            &mut self.pending_relaunch,
            pending
                && (self.period.closing.is_some()
                    || self.period.blind.as_ref().is_some_and(|b| b.lost)),
        );
        if pending == self.launch_pending {
            return;
        }
        // On for a launch predicted after closing the game, off now with the game gone, nothing
        // launched and no pause holding the launch: the prediction and what the helper did
        // part ways — a defect to see in the log, not something the viewer should guess at.
        if !pending && was_relaunch {
            if let Some(drift) = self.relaunch_drift(now) {
                log.line(
                    Level::Warn,
                    &format!(
                        "launch pending goes off without the launch it promised ({drift}); now: \
                         {why}"
                    ),
                );
            }
        }
        self.launch_pending = pending;
        self.dirty = true;
        log.line(
            Level::Info,
            &format!(
                "launch pending {} ({why}){}",
                if pending { "on" } else { "off" },
                if pending {
                    ": the viewer is told the game is starting"
                } else {
                    ""
                }
            ),
        );
    }

    fn step(
        &mut self,
        now: Instant,
        signal: Signal,
        desktop: &mut impl Desktop,
        log: &mut impl Log,
    ) {
        self.note_signal(now, signal, log);
        if let Some(why) = self.needs_setup.clone() {
            self.unpin(now, "the helper needs its setup again", desktop, log);
            self.set_state(now, HelperState::NeedsSetup, why, log);
            return;
        }
        if !self.allowed {
            self.idle(now, desktop, log);
            return;
        }
        let launcher = self.launcher.as_ref().map(|(l, _)| l);
        let obs = match desktop.observe(&self.record, launcher) {
            Ok(obs) => {
                if self.observe_failures > 0 {
                    log.line(
                        Level::Info,
                        &format!(
                            "processes and windows read again after {} failed tries",
                            self.observe_failures
                        ),
                    );
                    self.observe_failures = 0;
                }
                obs
            }
            Err(e) => {
                self.observe_failures += 1;
                // Once, then once a minute while it lasts.
                if self.observe_failures % 120 == 1 {
                    log.line(
                        Level::Warn,
                        &format!(
                            "processes and windows not read ({e}); nothing is done on such a tick \
                             (failure {} in a row)",
                            self.observe_failures
                        ),
                    );
                }
                return;
            }
        };
        if let Some((pid, code)) = obs.launched_exit {
            log.line(
                Level::Info,
                &format!(
                    "the process the helper started (pid {pid}) exited with code {}{}",
                    code.map_or("-".to_string(), |c| c.to_string()),
                    obs.launched_exit_note
                        .as_ref()
                        .map_or(String::new(), |note| format!(" ({note})"))
                ),
            );
        }
        self.note_unreadable(&obs, log);
        self.note_naming(&obs, log);
        let running = !obs.game_pids.is_empty() || !obs.unreadable.is_empty();
        self.follow_game(now, running, &obs, log);
        self.note_lingering(&obs, log);
        self.follow_window(now, &obs, log);
        if running {
            self.watch_window(now, &obs, desktop, log);
        }
        if self.allowed {
            self.maybe_launch(now, running, &obs, desktop, log);
        }
        if self.allowed {
            self.maybe_start_launcher(now, desktop, log);
        }
        // The signal went off during this tick, seen right before an action: nothing more on it.
        if !self.allowed {
            self.idle(now, desktop, log);
            return;
        }
        let (state, reason) = self.state_now(running, &obs);
        self.set_state(now, state, reason, log);
        if self.needs_setup.is_none() {
            self.focus(now, &obs, desktop, log);
            if !self.allowed {
                self.idle(now, desktop, log);
                return;
            }
        }
        self.summary(now, &obs, log);
    }

    /// Not allowed: nothing is done — but the helper's own always-on-top of the game is undone.
    fn idle(&mut self, now: Instant, desktop: &mut impl Desktop, log: &mut impl Log) {
        self.unpin(
            now,
            "the app's signal is off: the session is over",
            desktop,
            log,
        );
        self.set_state(
            now,
            HelperState::Idle,
            "not allowed by the app: nothing is done".to_string(),
            log,
        );
    }

    /// Right before an action (`action`, for the log): the app's signal read again — the tick's own
    /// read, at `now`, may be seconds old. Still set: `true`, act. Otherwise the action is not done,
    /// and the signal's going off is taken in at once ([`Self::note_signal`]): a closing begun and
    /// the count toward one stop with it, and the rest of the tick does nothing (`step`).
    fn act_allowed(
        &mut self,
        now: Instant,
        action: &str,
        desktop: &mut impl Desktop,
        log: &mut impl Log,
    ) -> bool {
        let signal = desktop.signal();
        let after = desktop.now().saturating_duration_since(now);
        if signal == Signal::Allowed {
            log.line(
                Level::Debug,
                &format!(
                    "the app's signal read again before {action}: still set ({} after the tick's \
                     read)",
                    secs(after)
                ),
            );
            return true;
        }
        log.line(
            Level::Info,
            &format!(
                "the app's signal went off during this tick (read {} ago): {action} not done",
                secs(after)
            ),
        );
        self.note_signal(now, signal, log);
        false
    }

    /// A tick's read of the signal set, the last one at `seen` and this one at `now`: further apart
    /// than [`SIGNAL_GAP_MAX`] (a slow tick), the helper cannot vouch the signal stayed set — the
    /// app may have ended a session and begun another in between. The count toward closing a game
    /// whose window went starts over, and a closing begun is dropped (counted again from its lost
    /// window): neither counts time the helper did not see allowed. A launch's own count
    /// ([`WINDOW_WITHIN`] after the helper's launch) is anchored on that launch, and stays; so does
    /// a wait for its loader's handover, from the look that found the game gone (a launch after it
    /// reads the signal again, as any).
    fn note_gap(&mut self, now: Instant, seen: Instant, log: &mut impl Log) {
        let gap = now.saturating_duration_since(seen);
        if gap <= SIGNAL_GAP_MAX {
            return;
        }
        let mut restarted = Vec::new();
        if let Some(closing) = self.period.closing.take() {
            restarted.push(format!(
                "the closing of the hung game is dropped ({}, begun {} ago; pids {:?}) — counted \
                 again from its window",
                closing.stage.describe(),
                secs(now.saturating_duration_since(closing.at)),
                closing.pids
            ));
        }
        if let Some(blind) = self.period.blind.take_if(|blind| blind.lost) {
            restarted.push(format!(
                "the count for the game's lost window starts over (it was at {})",
                secs(now.saturating_duration_since(blind.since))
            ));
        }
        if restarted.is_empty() {
            log.line(
                Level::Debug,
                &format!(
                    "the app's signal was not read for {} (over {}: a slow tick); no count toward \
                     closing the game runs",
                    secs(gap),
                    secs(SIGNAL_GAP_MAX)
                ),
            );
            return;
        }
        self.dirty = true;
        log.line(
            Level::Info,
            &format!(
                "the app's signal was not read for {} (over {}: a slow tick) — the app may have \
                 ended a session and begun another meanwhile: {}",
                secs(gap),
                secs(SIGNAL_GAP_MAX),
                restarted.join("; ")
            ),
        );
    }

    fn note_signal(&mut self, now: Instant, signal: Signal, log: &mut impl Log) {
        let allowed = signal == Signal::Allowed;
        if self.signal.as_ref() != Some(&signal) {
            log.line(
                Level::Info,
                &format!(
                    "the app's signal: {} (was {})",
                    signal.describe(),
                    self.signal
                        .as_ref()
                        .map_or("not read yet".to_string(), Signal::describe)
                ),
            );
            self.signal = Some(signal);
        }
        if allowed && self.allowed {
            if let Some(seen) = self.signal_seen_at {
                self.note_gap(now, seen, log);
            }
        }
        if allowed && !self.allowed {
            let before = (self.period.failed_starts, self.period.gave_up);
            // A decision, not an oversight (`nothing_is_closed_outside_a_session_and_a_new_…`,
            // `a_count_toward_closing_starts_over_…`): the count toward closing a game whose
            // window went is the session's — said here, not kept.
            if let (Some(owner), Some(gone)) = (self.window_owner, self.window_gone_at) {
                log.line(
                    Level::Debug,
                    &format!(
                        "the window of pid {owner} has been gone {} (as far as the helper saw); the \
                         count toward closing it starts over: a new session — someone at the PC \
                         may be at it",
                        secs(now.saturating_duration_since(gone))
                    ),
                );
            }
            // A launch whose window has not come goes on (the module's «A launch's fate»).
            let gave_up = self.period.gave_up;
            let mut launch = self
                .period
                .launch
                .take()
                .filter(|l| !l.window_seen && !gave_up);
            if let Some(launch) = launch.as_mut() {
                launch.from_earlier = true;
                log.line(
                    Level::Info,
                    &format!(
                        "the helper's launch of pid {}, {} ago, has not shown the game's window: \
                         kept for this session while its processes (pids {:?}) run, its counts \
                         going on from the launch; never a failed start",
                        launch.pid,
                        secs(now.saturating_duration_since(launch.at)),
                        launch.pids
                    ),
                );
            }
            self.period = Period {
                launch,
                ..Period::default()
            };
            self.dirty = true;
            self.last_summary = now;
            log.line(
                Level::Info,
                &format!(
                    "allowed: the game is launched if it is not running, and brought back to the \
                     front{}{}",
                    match before {
                        (_, true) => "; the last session's give-up is over",
                        (0, false) => "",
                        _ => "; the last session's failed starts are forgotten",
                    },
                    if self.failed_launch.is_some() {
                        "; the failed-launch mark stays until the game runs a minute with its window"
                    } else {
                        ""
                    }
                ),
            );
        }
        if !allowed && self.allowed {
            log.line(
                Level::Info,
                "not allowed any more: nothing is done, the game is left as it is",
            );
            // Nothing is closed outside a session: a closing begun, or a count running, stops here.
            if let Some(closing) = self.period.closing.take() {
                log.line(
                    Level::Info,
                    &format!(
                        "the closing of the hung game stops with it ({}, begun {} ago; pids {:?})",
                        closing.stage.describe(),
                        secs(now.saturating_duration_since(closing.at)),
                        closing.pids
                    ),
                );
            }
            if let Some(blind) = self.period.blind.take() {
                if blind.lost {
                    log.line(
                        Level::Info,
                        &format!(
                            "the count for the game's lost window stops with it, at {}",
                            secs(now.saturating_duration_since(blind.since))
                        ),
                    );
                }
            }
            // A wait for a loader's handover pauses: the next session goes on with it.
            if let Some(launch) = self.period.launch.as_ref() {
                if let Some(since) = launch.handover_since {
                    log.line(
                        Level::Info,
                        &format!(
                            "the wait for the handover of the launched loader (pid {}, {}) pauses \
                             with it, {} after its loader went: a next session goes on with it, \
                             counted from then",
                            launch.pid,
                            launch.exit_note(),
                            secs(now.saturating_duration_since(since))
                        ),
                    );
                }
            }
            self.left_alone = None;
        }
        self.allowed = allowed;
        // Read off (here or right before an action), nothing is watched until a tick reads it set.
        self.signal_seen_at = allowed.then_some(now);
    }

    fn note_unreadable(&mut self, obs: &Observation, log: &mut impl Log) {
        if obs.unreadable == self.unreadable {
            return;
        }
        if obs.unreadable.is_empty() {
            log.line(
                Level::Info,
                &format!(
                    "the unreadable processes named like the game are gone (pids {:?})",
                    self.unreadable
                ),
            );
        } else {
            log.line(
                Level::Warn,
                &format!(
                    "processes named like the game cannot be read (pids {:?}, access denied): \
                     counted as maybe the game, so it is not launched beside them, and never closed",
                    obs.unreadable
                ),
            );
        }
        self.unreadable = obs.unreadable.clone();
    }

    /// A launch's fate — its window, a run long enough, or a failed start — and the game coming or
    /// going without one. A game the helper closed counts as gone when its window went; a loader
    /// gone with nothing of the game after it is first waited for ([`Self::handover`]).
    fn follow_game(&mut self, now: Instant, running: bool, obs: &Observation, log: &mut impl Log) {
        let was = std::mem::replace(&mut self.running, running);
        let closed = if running {
            None
        } else {
            self.period.closing.take()
        };
        let gone_at = closed.as_ref().map_or(now, |c| c.gone_at);
        if let Some(closing) = &closed {
            log.line(
                Level::Info,
                &format!(
                    "the hung game is gone {} after the helper began closing it ({}); it counts \
                     as gone {} ago, when {}",
                    secs(now.saturating_duration_since(closing.at)),
                    closing.stage.describe(),
                    secs(now.saturating_duration_since(closing.gone_at)),
                    if closing.lost {
                        "its window went"
                    } else {
                        "the helper found it hung"
                    }
                ),
            );
        }
        if !running {
            self.period.blind = None;
            self.window_owner = None;
            self.window_gone_at = None;
            self.resident_loaders.clear();
        }
        let closed_note = if closed.is_some() {
            "; closed by the helper: it hung"
        } else {
            ""
        };
        let has_loader = self.record.is_loader(&self.record.launch_exe);
        let pids: Vec<u32> = obs
            .game_pids
            .iter()
            .chain(&obs.unreadable)
            .copied()
            .collect();
        // A launch of an earlier session is the game only while its processes run, or any of the
        // game's within its loader's handover, or the window exe's after only its loader was
        // seen: else the game was started some other way.
        if let Some(launch) = self
            .period
            .launch
            .as_ref()
            .filter(|l| l.from_earlier && running)
        {
            let handing_over = launch
                .handover_since
                .is_some_and(|since| now.saturating_duration_since(since) < HANDOVER_WITHIN)
                // Only its loader seen so far: it may have handed over unseen, between sessions.
                || (!launch.game_seen
                    && obs.game_pids.iter().any(|pid| !obs.loader_pids.contains(pid)));
            if !handing_over && !pids.iter().any(|pid| launch.pids.contains(pid)) {
                log.line(
                    Level::Info,
                    &format!(
                        "the game's processes (pids {pids:?}) are none of those the helper's launch \
                         of an earlier session (pid {}) was last seen as ({:?}): the game was \
                         started some other way, by hand perhaps — that launch is dropped, nothing \
                         is closed for it, no failed start",
                        launch.pid, launch.pids
                    ),
                );
                self.period.launch = None;
                self.dirty = true;
            }
        }
        if let Some(launch) = self.period.launch.as_mut() {
            let after = now.saturating_duration_since(launch.at);
            if let Some((_, code)) = obs.launched_exit.filter(|(pid, _)| *pid == launch.pid) {
                launch.exit = Some(code);
                // Exited between the look's exit check and its process list: seen a look after
                // the wait began.
                if let Some(since) = launch.handover_since {
                    log.line(
                        Level::Debug,
                        &format!(
                            "the launched loader (pid {}) {}: seen {} into the wait for its \
                             handover",
                            launch.pid,
                            launch.exit_note(),
                            secs(now.saturating_duration_since(since))
                        ),
                    );
                }
            }
            if running {
                launch.pids = pids;
                let window_exe: Vec<u32> = obs
                    .game_pids
                    .iter()
                    .copied()
                    .filter(|pid| !obs.loader_pids.contains(pid))
                    .collect();
                if window_exe.is_empty() {
                    if !obs.game_pids.is_empty() {
                        launch.loader_looks += 1;
                    }
                } else if !launch.game_seen {
                    launch.game_seen = true;
                    if has_loader {
                        log.line(
                            Level::Debug,
                            &format!(
                                "a process of the window exe runs {} after the launch (pids \
                                 {window_exe:?}): the loader has handed over — the game gone from \
                                 now on is a failed start at once, with no wait for a handover",
                                secs(after)
                            ),
                        );
                    }
                }
                if let Some(since) = launch.handover_since.take() {
                    log.line(
                        Level::Info,
                        &format!(
                            "the game's process came {} after the launched loader went (pids \
                             {:?}, maybe {:?}; loaders among them {:?}): the wait for the \
                             handover ends — the helper's launch goes on, {} after it, pending \
                             until the game's window",
                            secs(now.saturating_duration_since(since)),
                            obs.game_pids,
                            obs.unreadable,
                            obs.loader_pids,
                            secs(after)
                        ),
                    );
                    self.dirty = true;
                }
            }
            // Its window: of a process that showed none at the launch — not another client's.
            let come = obs.window_pids.iter().any(|p| !launch.before.contains(p));
            if come && !launch.window_seen {
                launch.window_seen = true;
                launch.client = obs
                    .window_pids
                    .iter()
                    .copied()
                    .find(|p| !launch.before.contains(p));
                log.line(
                    Level::Info,
                    &format!("the game's window is up {} after the launch", secs(after)),
                );
            }
            if running {
                // A client beside others: no window of its own in time is a failed start (the
                // count of a windowless launch, `watch_window`, stops at any window of the game).
                // A second-client launch carried over from an earlier session is judged the same
                // here: counted from its launch, a failed start of this session.
                if !launch.before.is_empty() && !launch.window_seen && after >= WINDOW_WITHIN {
                    let what = format!(
                        "no window of a new client {} after the launch (pid {}; clients before it \
                         {:?}): nothing is closed beside them",
                        secs(after),
                        launch.pid,
                        launch.before
                    );
                    // Its program, still running, holds the next launch until it is gone.
                    self.lingering = launch.exit.is_none().then_some(launch.pid);
                    self.period.launch = None;
                    self.period.gone_at = Some(now);
                    self.failed_start(now, what, log);
                    return;
                }
                // A client beside others is judged by its own process: gone, or its window not up
                // at the minute's mark, is a failed start — the others running say nothing of it.
                if !launch.before.is_empty() && launch.window_seen && !launch.survived {
                    let client = launch.client.unwrap_or(launch.pid);
                    // `pids`: the game's processes at this look (set above while it runs).
                    let exited = !launch.pids.contains(&client);
                    if exited || (after >= FAST_EXIT_WITHIN && !come) {
                        let what = format!(
                            "the new client (pid {client}) {} {} after the launch: nothing is \
                             closed beside the others",
                            if exited { "is gone" } else { "has no window" },
                            secs(after)
                        );
                        self.lingering = launch.exit.is_none().then_some(launch.pid);
                        self.period.launch = None;
                        self.period.gone_at = Some(now);
                        self.failed_start(now, what, log);
                        return;
                    }
                }
                // Its window up at the minute's mark, not only once before it.
                if come && !launch.survived && after >= FAST_EXIT_WITHIN {
                    launch.survived = true;
                    if self.period.failed_starts > 0 {
                        log.line(
                            Level::Info,
                            &format!(
                                "the game has run {} with its window: the {} failed start(s) \
                                 before are forgotten",
                                secs(after),
                                self.period.failed_starts
                            ),
                        );
                    }
                    self.period.failed_starts = 0;
                    self.dirty = true;
                    self.clear_failed_launch(
                        &format!(
                            "the helper's launch survived — the game's window is up {} after it",
                            secs(after)
                        ),
                        log,
                    );
                }
                return;
            }
            let (pid, at, window_seen, survived) =
                (launch.pid, launch.at, launch.window_seen, launch.survived);
            let from_earlier = launch.from_earlier;
            // A window that came has shown the game ran: only a launch without one may be waiting
            // for its loader's handover.
            let (gone_at, handover_note) = if window_seen {
                (gone_at, String::new())
            } else {
                match self.handover(now, has_loader, closed.is_some(), log) {
                    Handover::Waiting => return,
                    Handover::RanOut(since) => (
                        since,
                        format!(
                            "; nothing of the game came within {} after its loader went",
                            secs(HANDOVER_WITHIN)
                        ),
                    ),
                    Handover::No => (gone_at, String::new()),
                }
            };
            let ran = gone_at.saturating_duration_since(at);
            self.period.launch = None;
            self.period.gone_at = Some(gone_at);
            if from_earlier {
                log.line(
                    Level::Info,
                    &format!(
                        "the game is gone {} after the helper's launch of an earlier session (pid \
                         {pid}{closed_note}{handover_note}): not a failed start; the next launch is \
                         this session's first",
                        secs(ran)
                    ),
                );
            } else if ran < FAST_EXIT_WITHIN || !window_seen || !survived {
                self.failed_start(
                    now,
                    format!(
                        "the game is gone {} after the launch (pid {pid}; its window \
                         {}{closed_note}{handover_note})",
                        secs(ran),
                        match (window_seen, survived) {
                            (false, _) => "never came",
                            (true, false) => "was up, but not at the minute's mark",
                            (true, true) => "was up",
                        }
                    ),
                    log,
                );
            } else {
                log.line(
                    Level::Info,
                    &format!(
                        "the game exited {} after the launch, after a normal run{closed_note}; it \
                         is launched again when the pause allows",
                        secs(ran)
                    ),
                );
                self.period.failed_starts = 0;
            }
            return;
        }
        if was && !running {
            self.period.gone_at = Some(gone_at);
            log.line(
                Level::Info,
                &format!(
                    "the game is gone (it was not started by the helper this session{closed_note})"
                ),
            );
        } else if !was && running {
            log.line(
                Level::Info,
                &format!(
                    "the game is running (pids {:?}, maybe {:?}), not started by the helper",
                    obs.game_pids, obs.unreadable
                ),
            );
        }
    }

    /// A launch of the helper's whose window never came, its game gone at this look (`closed`: the
    /// helper closed it as hung): whether its loader's handover is waited for — the wait begun at
    /// this look, still within [`HANDOVER_WITHIN`], or run out — or the game's going is judged now
    /// (the module's «A launch's fate»). Said once each: the wait's start, its end, and why none.
    fn handover(
        &mut self,
        now: Instant,
        has_loader: bool,
        closed: bool,
        log: &mut impl Log,
    ) -> Handover {
        let exe = file_name(&self.record.launch_exe).to_string();
        let Some(launch) = self.period.launch.as_mut() else {
            return Handover::No;
        };
        let after = now.saturating_duration_since(launch.at);
        if let Some(since) = launch.handover_since {
            let waited = now.saturating_duration_since(since);
            if waited < HANDOVER_WITHIN {
                return Handover::Waiting;
            }
            log.line(
                Level::Info,
                &format!(
                    "nothing of the game came {} after the launched loader {exe} (pid {}, {}) \
                     went: the wait for its handover is over — the launch failed; the game counts \
                     as gone {} ago, at the look that found it gone, {} after the launch",
                    secs(waited),
                    launch.pid,
                    launch.exit_note(),
                    secs(waited),
                    secs(since.saturating_duration_since(launch.at))
                ),
            );
            return Handover::RanOut(since);
        }
        let no_wait = if !has_loader {
            Some("the launch exe is the window exe: no loader to hand over".to_string())
        } else if closed {
            Some("the helper closed the game as hung".to_string())
        } else if launch.game_seen {
            Some(
                "a process of the window exe ran since the launch: the loader had handed over"
                    .to_string(),
            )
        } else if after >= LAUNCHER_WAIT_MAX {
            Some(format!(
                "the launch was {} ago: its loader has had its {}",
                mins(after),
                mins(LAUNCHER_WAIT_MAX)
            ))
        } else {
            None
        };
        if let Some(why) = no_wait {
            log.line(
                Level::Debug,
                &format!(
                    "the game is gone {} after the launch (pid {}, {}), its window never up: no \
                     wait for a handover — {why}",
                    secs(after),
                    launch.pid,
                    launch.exit_note()
                ),
            );
            return Handover::No;
        }
        launch.handover_since = Some(now);
        launch.handovers += 1;
        log.line(
            Level::Info,
            &format!(
                "nothing of the game runs {} after the launch, and the launched loader {exe} (pid \
                 {}, {}) is gone; no process of the window exe has run since the launch ({}) — the \
                 loader may be handing over to a process the record does not know: waiting up to \
                 {} for the game's process before this counts as a failed start; the launch stays \
                 pending, nothing is launched meanwhile{}",
                secs(after),
                launch.pid,
                launch.exit_note(),
                match launch.loader_looks {
                    0 => "the loader itself not seen running at a look".to_string(),
                    n => format!("only the loader seen running, at {n} look(s)"),
                },
                secs(HANDOVER_WITHIN),
                if launch.handovers > 1 {
                    format!(" (wait {} of this launch)", launch.handovers)
                } else {
                    String::new()
                }
            ),
        );
        self.dirty = true;
        Handover::Waiting
    }

    /// The game's window on every look since when: up [`FAST_EXIT_WITHIN`] on end, the game runs —
    /// the failed-launch mark comes off, however the game was started (a launch of the helper's
    /// usually takes it off sooner, by surviving: [`Self::follow_game`]).
    fn follow_window(&mut self, now: Instant, obs: &Observation, log: &mut impl Log) {
        if obs.window.is_none() {
            self.period.window_since = None;
            return;
        }
        let since = *self.period.window_since.get_or_insert(now);
        let up = now.saturating_duration_since(since);
        // With more windows than one, a window up says nothing of the client given up on: the
        // mark stays while the give-up holds.
        let given_up_beside = self.period.gave_up && self.slots > 1;
        if up >= FAST_EXIT_WITHIN && self.failed_launch.is_some() && !given_up_beside {
            self.clear_failed_launch(
                &format!(
                    "the game's window has been up {} on end ({})",
                    secs(up),
                    if self.period.launch.is_some() {
                        "launched by the helper this session"
                    } else {
                        "not launched by the helper this session: by hand, or before it"
                    }
                ),
                log,
            );
        }
    }

    /// The program of a failed launch is gone: Windows said it exited, or it is no longer among
    /// the game's processes.
    fn note_lingering(&mut self, obs: &Observation, log: &mut impl Log) {
        let Some(pid) = self.lingering else {
            return;
        };
        let exited = obs.launched_exit.is_some_and(|(p, _)| p == pid);
        if exited || !(obs.game_pids.contains(&pid) || obs.unreadable.contains(&pid)) {
            log.line(
                Level::Info,
                &format!(
                    "the program of the failed launch (pid {pid}) is gone: launches may go on"
                ),
            );
            self.lingering = None;
            self.dirty = true;
        }
    }

    fn failed_start(&mut self, now: Instant, what: String, log: &mut impl Log) {
        self.period.failed_starts += 1;
        self.dirty = true;
        let n = self.period.failed_starts;
        if self.period.gave_up {
            log.line(
                Level::Warn,
                &format!(
                    "{what}: failed start {n} in a row; no launches until the next session anyway \
                     ({})",
                    self.period.gave_up_why
                ),
            );
        } else if n >= MAX_FAILED_STARTS {
            log.line(
                Level::Error,
                &format!(
                    "{what}: failed start {n} of {MAX_FAILED_STARTS} in a row — no more launches \
                     until the next session"
                ),
            );
            self.give_up(
                now,
                format!("{MAX_FAILED_STARTS} failed starts in a row"),
                log,
            );
        } else {
            log.line(
                Level::Warn,
                &format!(
                    "{what}: failed start {n} of {MAX_FAILED_STARTS} in a row; the next launch \
                     waits {} after it",
                    secs(backoff(n).max(LAUNCH_MIN_INTERVAL))
                ),
            );
        }
    }

    /// No more launches this session — and the failed-launch mark, which outlives it.
    fn give_up(&mut self, now: Instant, why: String, log: &mut impl Log) {
        self.mark_failed_launch(now, &why, log);
        self.period.gave_up = true;
        self.period.gave_up_why = why;
        self.dirty = true;
    }

    /// When the next launch is due: `None` for the first one of a session — at once.
    fn next_launch_at(&self) -> Option<Instant> {
        let last = self.period.last_launch?;
        let min = last + LAUNCH_MIN_INTERVAL;
        let paused = match self.period.gone_at {
            Some(gone) if self.period.failed_starts > 0 => {
                gone + backoff(self.period.failed_starts)
            }
            _ => min,
        };
        Some(min.max(paused))
    }

    /// The one rule of a launch. The core decides that a launch is wanted (it holds `Launch.<index>`
    /// only while a session stands on a closed window of the game); the helper starts one at a time
    /// and judges its own launch. A game with one window goes as released: only while nothing of
    /// it runs and no loader's handover is awaited — and, unless it is the record's only game,
    /// when asked. A game with several: fewer processes show a window of it than it has windows
    /// (a fuse: a client beyond them serves nobody); its last launch is settled — its client's
    /// window came and its minute is judged, or it failed and the program the helper started is
    /// gone ([`Self::lingering`]); asked. Then for both: the record lets the helper launch it, no
    /// give-up, the pause over. No other process is consulted: a client the person starts at the
    /// same moment may make one client more (an accepted cost). `Some`: why, for the log.
    fn may_launch(
        &mut self,
        now: Instant,
        running: bool,
        obs: &Observation,
        desktop: &mut impl Desktop,
        log: &mut impl Log,
    ) -> Option<String> {
        let launch = self.period.launch.as_ref();
        let windows = obs.window_pids.len();
        let index = self.index;
        let refused = if self.slots == 1 {
            // One window: as released — only while nothing of the game runs, no loader's handover
            // awaited.
            (running || launch.is_some_and(|l| l.handover_since.is_some()))
                .then(|| "the game runs, or its loader's handover is awaited".to_string())
        } else if windows >= self.slots {
            // The fuse: a client beyond the windows is no place and serves nobody.
            Some(format!(
                "the list is full: {windows} windows of {}",
                self.slots
            ))
        } else if let Some(pid) = self.lingering {
            Some(format!(
                "the last launch is not settled: its program (pid {pid}) still runs"
            ))
        } else if launch.is_some_and(|l| !l.survived) {
            // The last launch waits for its window, its loader's handover, or its minute: one at
            // a time, whatever the pause since it ([`LAUNCH_MIN_INTERVAL`] may pass meanwhile).
            Some("the last launch is not settled: its window or its minute awaited".to_string())
        } else {
            None
        }
        .or_else(|| (!self.launches).then(|| "its rule is not «Запускать игру»".to_string()))
        .or_else(|| {
            self.period
                .gave_up
                .then(|| "given up this session".to_string())
        })
        .or_else(|| {
            let asked = (!self.alone).then(|| desktop.launch_signal(index));
            asked.filter(|s| *s != Signal::Allowed).map(|s| match s {
                Signal::Unreadable(e) => format!("Launch.{index} unreadable ({e})"),
                _ => format!("not asked (Launch.{index})"),
            })
        });
        if self.refused != refused {
            if let Some(why) = &refused {
                log.line(Level::Debug, &format!("no launch: {why}"));
            }
            self.refused.clone_from(&refused);
        }
        if refused.is_some() {
            return None;
        }
        let why = match (self.period.last_launch, self.period.failed_starts) {
            (_, 0) if running => format!("a client more: {windows} of {} windows up", self.slots),
            (None, _) => "the first launch this session".to_string(),
            (Some(_), 0) => "the game is not running".to_string(),
            (Some(_), n) => format!("after {n} failed start(s), a pause of {}", secs(backoff(n))),
        };
        if let Some(due) = self.next_launch_at().filter(|due| now < *due) {
            if !self.period.waiting_noted {
                self.period.waiting_noted = true;
                log.line(
                    Level::Info,
                    &format!(
                        "{}the next launch in {} ({why})",
                        if running {
                            ""
                        } else {
                            "the game is not running; "
                        },
                        secs(due - now)
                    ),
                );
            }
            return None;
        }
        self.period.waiting_noted = false;
        Some(why)
    }

    fn maybe_launch(
        &mut self,
        now: Instant,
        running: bool,
        obs: &Observation,
        desktop: &mut impl Desktop,
        log: &mut impl Log,
    ) {
        let Some(why) = self.may_launch(now, running, obs, desktop, log) else {
            return;
        };
        let exe = self.record.launch_exe.clone();
        if !self.act_allowed(now, &format!("launching {exe} ({why})"), desktop, log) {
            return;
        }
        log.line(Level::Info, &format!("launching {exe}: {why}"));
        self.period.last_launch = Some(now);
        self.dirty = true;
        match desktop.launch(&exe, self.start, log) {
            Ok(pid) => {
                self.period.launches += 1;
                // With three windows or more, this may replace the tracking of the last client
                // while its window is up but its minute not over: that one's survival is not
                // judged.
                self.period.launch = Some(Launch::new(now, pid, obs.window_pids.clone()));
                log.line(
                    Level::Info,
                    &format!(
                        "started {} as pid {pid}{} (launch {} this session)",
                        file_name(&exe),
                        match self.start {
                            crate::Start::Unelevated => ", with the shell's token",
                            crate::Start::AsTask => "",
                        },
                        self.period.launches
                    ),
                );
            }
            Err(LaunchError::ElevationRequired) if self.start == crate::Start::Unelevated => {
                self.needs_setup = Some(
                    "Windows needs administrator for the launch exe and refused its start with \
                     the shell's token (ERROR_ELEVATION_REQUIRED, 740)"
                        .to_string(),
                );
                log.line(
                    Level::Error,
                    &format!(
                        "launching {exe}: Windows answered ERROR_ELEVATION_REQUIRED (740) to the \
                         start with the shell's token — the exe asks for administrator now; no \
                         more launches until the owner confirms the setup again"
                    ),
                );
            }
            Err(LaunchError::ElevationRequired) => {
                self.needs_setup = Some(
                    "Windows needs administrator for the launch exe and this task runs without \
                     (ERROR_ELEVATION_REQUIRED, 740)"
                        .to_string(),
                );
                log.line(
                    Level::Error,
                    &format!(
                        "launching {exe}: Windows answered ERROR_ELEVATION_REQUIRED (740) — the \
                         exe needs administrator and this task runs without; no more launches \
                         until the owner confirms the setup again"
                    ),
                );
            }
            Err(LaunchError::NotFound(e) | LaunchError::Other(e)) => {
                self.period.gone_at = Some(now);
                self.failed_start(now, format!("launching {exe} failed ({e})"), log);
            }
        }
    }

    /// The launcher's start (the module's «A game's launcher»): only with its own `Launch.<index>`
    /// — never on Allow alone — at most once per [`LAUNCHER_START_INTERVAL`], across sessions;
    /// only while its program asks for the recorded level ([`Desktop::program_level`]); the signal
    /// and `Launch.<index>` read again right before. Its outcome is said, not counted: the agent judges by the
    /// launcher's window and counts its failures.
    fn maybe_start_launcher(
        &mut self,
        now: Instant,
        desktop: &mut impl Desktop,
        log: &mut impl Log,
    ) {
        let Some((launcher, start)) = self.launcher.clone() else {
            return;
        };
        let index = self.index;
        let refused = if self
            .launcher_at
            .is_some_and(|at| now < at + LAUNCHER_START_INTERVAL)
        {
            Some(format!(
                "started or refused less than {} ago",
                secs(LAUNCHER_START_INTERVAL)
            ))
        } else {
            match desktop.launch_signal(index) {
                Signal::Allowed => None,
                Signal::Unreadable(e) => Some(format!("Launch.{index} unreadable ({e})")),
                _ => Some(format!("not asked (Launch.{index})")),
            }
        };
        if self.launcher_refused != refused {
            if let Some(why) = &refused {
                log.line(Level::Debug, &format!("no launcher start: {why}"));
            }
            self.launcher_refused.clone_from(&refused);
        }
        if refused.is_some() {
            return;
        }
        let program = launcher.program;
        // The setup read its level; a launcher that replaced its own exe may ask for another now.
        let level = desktop.program_level(&self.record.sid, &program);
        if !level
            .as_ref()
            .is_ok_and(|(level, _)| *level == launcher.run_level)
        {
            self.launcher_at = Some(now);
            log.line(
                Level::Warn,
                &format!(
                    "the launcher {program} not started: its level {}, the record's {} ({}); the \
                     setup has to read it again",
                    match &level {
                        Ok((level, why)) => format!("is {} now ({why})", level.as_str()),
                        Err(e) => format!("not read ({e})"),
                    },
                    launcher.run_level.as_str(),
                    launcher.run_level_why
                ),
            );
            return;
        }
        let why = format!("Launch.{index} held");
        if !self.act_allowed(
            now,
            &format!("starting the launcher {program} ({why})"),
            desktop,
            log,
        ) {
            return;
        }
        // `Launch.<index>` too: the session may have left the closed place since the tick's read.
        let asked = desktop.launch_signal(index);
        if asked != Signal::Allowed {
            log.line(
                Level::Info,
                &format!(
                    "Launch.{index} went off during this tick ({}): the launcher not started",
                    match asked {
                        Signal::Unreadable(e) => format!("unreadable: {e}"),
                        _ => "not held".to_string(),
                    }
                ),
            );
            return;
        }
        log.line(
            Level::Info,
            &format!("starting the launcher {program}: {why}"),
        );
        self.launcher_at = Some(now);
        match desktop.launch(&program, start, log) {
            Ok(pid) => log.line(
                Level::Info,
                &format!(
                    "started the launcher {} as pid {pid}{}; its window is the agent's to wait for",
                    file_name(&program),
                    match start {
                        crate::Start::Unelevated => ", with the shell's token",
                        crate::Start::AsTask => "",
                    }
                ),
            ),
            Err(e) => log.line(
                Level::Warn,
                &format!(
                    "the launcher {program} not started ({}); no failed start of the game: the \
                     agent judges by the launcher's window",
                    match e {
                        LaunchError::ElevationRequired => {
                            "Windows needs administrator for it, ERROR_ELEVATION_REQUIRED (740)"
                                .to_string()
                        }
                        LaunchError::NotFound(e) | LaunchError::Other(e) => e,
                    }
                ),
            ),
        }
    }

    /// The game runs: its window up, or how long it has not been, and a hung game closed (the
    /// module's «A game that hangs»).
    fn watch_window(
        &mut self,
        now: Instant,
        obs: &Observation,
        desktop: &mut impl Desktop,
        log: &mut impl Log,
    ) {
        if let Some(window) = obs.window {
            self.window_up(now, window, obs, log);
            return;
        }
        if let Some(owner) = self.window_owner {
            if !obs.game_pids.contains(&owner) && !obs.unreadable.contains(&owner) {
                log.line(
                    Level::Debug,
                    &format!(
                        "the process that showed the game's window (pid {owner}) is gone; game \
                         pids now {:?}",
                        obs.game_pids
                    ),
                );
                self.window_owner = None;
                self.window_gone_at = None;
            }
        }
        let starting: Vec<u32> = obs
            .loader_pids
            .iter()
            .copied()
            .filter(|pid| !self.resident_loaders.contains(pid))
            .collect();
        if !starting.is_empty() {
            self.period.loader_at = Some(now);
        }
        self.period.starting_loaders.clone_from(&starting);
        if self.period.closing.is_some() {
            self.continue_closing(now, obs, desktop, log);
            return;
        }
        // Only processes whose path was read are ever closed: with none, there is nothing to count.
        // A game the helper never launches is never closed either.
        if obs.game_pids.is_empty() || !self.launches {
            self.period.blind = None;
            return;
        }
        let lost = self
            .window_owner
            .is_some_and(|owner| obs.game_pids.contains(&owner));
        let launched = self
            .period
            .launch
            .as_ref()
            .filter(|launch| !launch.window_seen)
            .map(|launch| launch.at);
        match (&self.period.blind, lost, launched) {
            (Some(blind), _, _) if blind.lost == lost && (lost || launched.is_some()) => {}
            (_, true, _) => {
                let first_seen = *self.window_gone_at.get_or_insert(now);
                let in_all = now.saturating_duration_since(first_seen);
                log.line(
                    Level::Info,
                    &format!(
                        "the game's window is gone; the process that showed it (pid {}) runs \
                         (game pids {:?}): closed as hung if the window is not back within {}{}",
                        self.window_owner.unwrap_or_default(),
                        obs.game_pids,
                        secs(WINDOW_LOST_AFTER),
                        if in_all.is_zero() {
                            String::new()
                        } else {
                            format!(
                                " — counted from now; gone {} in all (since an earlier session or \
                                 count)",
                                secs(in_all)
                            )
                        }
                    ),
                );
                self.period.blind = Some(Blind {
                    lost: true,
                    since: now,
                    loader_noted: false,
                });
                self.dirty = true;
            }
            (_, false, Some(at)) => {
                self.period.blind = Some(Blind {
                    lost: false,
                    since: at,
                    loader_noted: false,
                });
            }
            // Started by someone else (or by the game itself) after its window's process went: the
            // person at the PC, or the game, is at it.
            (_, false, None) => {
                self.period.blind = None;
                return;
            }
        }
        let gave_up = self.period.gave_up;
        let loader_at = self.period.loader_at;
        let Some(blind) = self.period.blind.as_mut() else {
            return;
        };
        let waited = now.saturating_duration_since(blind.since);
        let budget = if blind.lost {
            WINDOW_LOST_AFTER
        } else {
            WINDOW_WITHIN
        };
        if !starting.is_empty() {
            if !blind.lost && waited >= LAUNCHER_WAIT_MAX && !gave_up {
                let why = format!(
                    "the launch exe has run {} with no game window (its launcher may be waiting \
                     for «Play»)",
                    mins(waited)
                );
                log.line(
                    Level::Error,
                    &format!(
                        "no game window {} after the launch, and the launch exe still runs (pids \
                         {starting:?}; game pids {:?}; {}): the helper gives up until the next \
                         session; the launch exe is left running — it may be patching, or \
                         waiting for someone",
                        secs(waited),
                        obs.game_pids,
                        shown(&obs.shown)
                    ),
                );
                self.give_up(now, why, log);
                return;
            }
            if waited >= budget && !blind.loader_noted {
                blind.loader_noted = true;
                log.line(
                    Level::Warn,
                    &format!(
                        "no game window {} {}, and the launch exe runs (pids {starting:?}; a \
                         patch, or a launcher waiting for «Play»?): waiting — the game is closed \
                         as hung if its window is not up {} after the launch exe exits{}",
                        secs(waited),
                        if blind.lost {
                            "since it went"
                        } else {
                            "after the launch"
                        },
                        secs(HANDOVER_WITHIN),
                        if blind.lost {
                            String::new()
                        } else {
                            format!(
                                "; the helper gives up if it still runs {} after the launch",
                                mins(LAUNCHER_WAIT_MAX)
                            )
                        }
                    ),
                );
            }
            return;
        }
        if waited < budget {
            return;
        }
        if let Some(at) = loader_at.filter(|at| *at >= blind.since) {
            if now.saturating_duration_since(at) < HANDOVER_WITHIN {
                return;
            }
        }
        if gave_up {
            // Nothing would be launched after it: the game is left as it is.
            return;
        }
        self.begin_closing(now, obs, desktop, log);
    }

    fn window_up(
        &mut self,
        now: Instant,
        window: GameWindow,
        obs: &Observation,
        log: &mut impl Log,
    ) {
        if self.window_owner != Some(window.pid) {
            log.line(
                Level::Debug,
                &format!(
                    "the game's window belongs to pid {} (game pids {:?}, loaders beside it {:?})",
                    window.pid, obs.game_pids, obs.loader_pids
                ),
            );
            self.window_owner = Some(window.pid);
        }
        self.window_gone_at = None;
        if self.resident_loaders != obs.loader_pids {
            self.resident_loaders.clone_from(&obs.loader_pids);
        }
        if let Some(closing) = self.period.closing.take() {
            log.line(
                Level::Info,
                &format!(
                    "the game's window is back {} after the helper began closing it ({}): the \
                     closing stops",
                    secs(now.saturating_duration_since(closing.at)),
                    closing.stage.describe()
                ),
            );
            self.dirty = true;
        }
        if let Some(blind) = self.period.blind.take() {
            if blind.lost {
                log.line(
                    Level::Info,
                    &format!(
                        "the game's window is back after {}: not closed",
                        secs(now.saturating_duration_since(blind.since))
                    ),
                );
                self.dirty = true;
            }
        }
    }

    fn begin_closing(
        &mut self,
        now: Instant,
        obs: &Observation,
        desktop: &mut impl Desktop,
        log: &mut impl Log,
    ) {
        if self.period.blind.is_none() {
            return;
        }
        // Before the count is taken: a signal gone off stops it (`note_signal`), at its figure.
        if !self.act_allowed(
            now,
            &format!(
                "closing the hung game (WM_CLOSE to the windows of pids {:?})",
                obs.game_pids
            ),
            desktop,
            log,
        ) {
            return;
        }
        let Some(blind) = self.period.blind.take() else {
            return;
        };
        let waited = now.saturating_duration_since(blind.since);
        let what = if blind.lost {
            format!(
                "its window has been gone {} and the process that showed it (pid {}) runs",
                secs(waited),
                self.window_owner.unwrap_or_default()
            )
        } else {
            format!(
                "no game window {} after the launch, {}",
                secs(waited),
                match self.period.loader_at.filter(|at| *at >= blind.since) {
                    Some(at) => format!(
                        "its launch exe gone {} ago",
                        secs(now.saturating_duration_since(at))
                    ),
                    None => "no launch exe seen running".to_string(),
                }
            )
        };
        log.line(
            Level::Warn,
            &format!(
                "the game hangs: {what} (game pids {:?}{}; {}) — closing it: WM_CLOSE to its \
                 windows, TerminateProcess if it is still there after {}",
                obs.game_pids,
                if obs.unreadable.is_empty() {
                    String::new()
                } else {
                    format!("; unreadable pids {:?} are not touched", obs.unreadable)
                },
                shown(&obs.shown),
                secs(CLOSE_GRACE)
            ),
        );
        let request = desktop.close_windows(&self.record, &obs.game_pids);
        log.line(
            Level::Info,
            &format!(
                "closing: {}{}",
                if request.processes.is_empty() {
                    "no process confirmed the game's".to_string()
                } else {
                    request
                        .processes
                        .iter()
                        .map(|p| format!("pid {} ({})", p.pid, p.path))
                        .collect::<Vec<_>>()
                        .join(", ")
                },
                if request.skipped.is_empty() {
                    String::new()
                } else {
                    format!(
                        "; left alone: {}",
                        request
                            .skipped
                            .iter()
                            .map(|(pid, why)| format!("pid {pid} ({why})"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                }
            ),
        );
        for note in &request.notes {
            log.line(Level::Debug, &format!("closing: {note}"));
        }
        if let Some(e) = &request.windows_error {
            log.line(
                Level::Warn,
                &format!("the windows were not listed ({e}): no WM_CLOSE went out"),
            );
        }
        for window in &request.windows {
            log.line(
                match window.posted {
                    Ok(()) => Level::Info,
                    Err(_) => Level::Warn,
                },
                &format!(
                    "WM_CLOSE to window {:#x} of pid {} (class {:?}, title {:?}): {}",
                    window.window,
                    window.pid,
                    window.class,
                    window.title,
                    match &window.posted {
                        Ok(()) => "posted".to_string(),
                        Err(e) => format!("not posted ({e})"),
                    }
                ),
            );
        }
        if request.windows.is_empty() && !request.processes.is_empty() {
            log.line(
                Level::Info,
                &format!(
                    "no visible window of the game's processes to send WM_CLOSE to: \
                     TerminateProcess after {}",
                    secs(CLOSE_GRACE)
                ),
            );
        }
        let stage = if request.processes.is_empty() {
            log.line(
                Level::Warn,
                "none of the game's processes was confirmed for closing: nothing more is tried \
                 until they go, its window comes back or the session ends",
            );
            Stage::Refused
        } else {
            Stage::Asked
        };
        self.period.closing = Some(Closing {
            at: now,
            gone_at: if blind.lost { blind.since } else { now },
            lost: blind.lost,
            pids: obs.game_pids.clone(),
            processes: request.processes,
            stage,
        });
        self.dirty = true;
    }

    fn continue_closing(
        &mut self,
        now: Instant,
        obs: &Observation,
        desktop: &mut impl Desktop,
        log: &mut impl Log,
    ) {
        let Some(closing) = self.period.closing.as_mut() else {
            return;
        };
        let alive = |pid: &u32| obs.game_pids.contains(pid) || obs.unreadable.contains(pid);
        if !closing.pids.iter().any(alive) {
            log.line(
                Level::Info,
                &format!(
                    "the hung game's processes {:?} are gone {} after the helper began closing it \
                     ({}); others of the game's run now (pids {:?}, maybe {:?})",
                    closing.pids,
                    secs(now.saturating_duration_since(closing.at)),
                    closing.stage.describe(),
                    obs.game_pids,
                    obs.unreadable
                ),
            );
            self.period.closing = None;
            self.dirty = true;
            return;
        }
        match closing.stage {
            Stage::Asked if now.saturating_duration_since(closing.at) >= CLOSE_GRACE => {
                let left: Vec<GameProcess> = closing
                    .processes
                    .iter()
                    .filter(|p| obs.game_pids.contains(&p.pid))
                    .cloned()
                    .collect();
                log.line(
                    Level::Info,
                    &format!(
                        "the hung game is still there {} after WM_CLOSE (pids {:?}): \
                         TerminateProcess",
                        secs(now.saturating_duration_since(closing.at)),
                        left.iter().map(|p| p.pid).collect::<Vec<_>>()
                    ),
                );
                let mut gone = false;
                for process in &left {
                    // Each one right after the signal is read again: gone off, the closing goes
                    // with it (`note_signal`) and what is left is not ended.
                    if !self.act_allowed(
                        now,
                        &format!("TerminateProcess on pid {} ({})", process.pid, process.path),
                        desktop,
                        log,
                    ) {
                        return;
                    }
                    let outcome = desktop.terminate(&self.record, process);
                    let (level, said) = match &outcome {
                        TerminateOutcome::Ended(c) => (
                            Level::Info,
                            format!("ended by TerminateProcess, exit code {}", code(*c)),
                        ),
                        TerminateOutcome::Requested => (
                            Level::Info,
                            "TerminateProcess done; not ended within the short wait".to_string(),
                        ),
                        TerminateOutcome::AlreadyEnded(c) => (
                            Level::Info,
                            format!("had already ended on its own, exit code {}", code(*c)),
                        ),
                        TerminateOutcome::NotTheGame(why) => {
                            (Level::Info, format!("not ended: {why}"))
                        }
                        TerminateOutcome::Denied(e) => (
                            Level::Warn,
                            format!(
                                "not ended: Windows refused (access denied: {e}) — a helper \
                                 without rights and a game with them?"
                            ),
                        ),
                        TerminateOutcome::Failed(e) => (
                            Level::Warn,
                            format!("not ended: TerminateProcess failed ({e})"),
                        ),
                    };
                    log.line(
                        level,
                        &format!("pid {} ({}): {said}", process.pid, process.path),
                    );
                    gone |= !matches!(
                        outcome,
                        TerminateOutcome::Denied(_) | TerminateOutcome::Failed(_)
                    );
                }
                // The signal held for each: the closing is still there.
                let Some(closing) = self.period.closing.as_mut() else {
                    return;
                };
                closing.stage = if gone {
                    Stage::Ended {
                        at: now,
                        late_noted: false,
                    }
                } else {
                    log.line(
                        Level::Warn,
                        &format!(
                            "the hung game could not be ended (pids {:?}): waiting as before; \
                             nothing more is tried until it goes, its window comes back or the \
                             session ends",
                            closing.pids
                        ),
                    );
                    Stage::Refused
                };
                self.dirty = true;
            }
            Stage::Ended {
                at,
                late_noted: false,
            } if now.saturating_duration_since(at) >= CLOSE_GRACE => {
                closing.stage = Stage::Ended {
                    at,
                    late_noted: true,
                };
                log.line(
                    Level::Warn,
                    &format!(
                        "the hung game still runs {} after TerminateProcess (pids {:?}): waiting \
                         for it to exit",
                        secs(now.saturating_duration_since(at)),
                        closing
                            .pids
                            .iter()
                            .filter(|pid| alive(pid))
                            .collect::<Vec<_>>()
                    ),
                );
            }
            _ => {}
        }
    }

    fn state_now(&self, running: bool, obs: &Observation) -> (HelperState, String) {
        if let Some(why) = &self.needs_setup {
            return (HelperState::NeedsSetup, why.clone());
        }
        if running && obs.window.is_some() {
            return (HelperState::Running, "the game's window is up".to_string());
        }
        if self.period.gave_up {
            return (HelperState::GaveUp, self.period.gave_up_why.clone());
        }
        if let Some(closing) = &self.period.closing {
            return (HelperState::Launching, closing.stage.reason());
        }
        if self.period.blind.as_ref().is_some_and(|b| b.lost) {
            return (
                HelperState::Launching,
                format!(
                    "the game's window is gone and the process that showed it runs: closed as \
                     hung if the window is not back within {}",
                    secs(WINDOW_LOST_AFTER)
                ),
            );
        }
        if running && obs.game_pids.is_empty() {
            (
                HelperState::Launching,
                "a process named like the game cannot be read: maybe the game".to_string(),
            )
        } else if running {
            (
                HelperState::Launching,
                "the game's processes run, its window is not up yet".to_string(),
            )
        } else if self
            .period
            .launch
            .as_ref()
            .is_some_and(|launch| launch.handover_since.is_some())
        {
            (
                HelperState::Launching,
                format!(
                    "the launched loader is gone with nothing of the game after it: its handover \
                     is waited for, up to {} for the game's process, then a failed start",
                    secs(HANDOVER_WITHIN)
                ),
            )
        } else if self.period.launch.is_some() {
            (
                HelperState::Launching,
                "launched; its process not seen yet".to_string(),
            )
        } else {
            (
                HelperState::Waiting,
                "the game is not running; the next launch is not due yet".to_string(),
            )
        }
    }

    fn set_state(&mut self, now: Instant, state: HelperState, reason: String, log: &mut impl Log) {
        if state != self.state {
            log.line(
                Level::Info,
                &format!(
                    "state {} -> {} ({reason}), after {} in {}",
                    self.state.as_str(),
                    state.as_str(),
                    secs(now.saturating_duration_since(self.since)),
                    self.state.as_str()
                ),
            );
            self.state = state;
            self.since = now;
            self.reason = reason;
            self.dirty = true;
        } else if reason != self.reason {
            self.reason = reason;
            self.dirty = true;
        }
    }

    /// The app's names among the game's windows, said once per change: several named or a name not
    /// read is unexpected (another process made a name, or a name is not an event).
    fn note_naming(&mut self, obs: &Observation, log: &mut impl Log) {
        if obs.naming == self.naming {
            return;
        }
        let level = if obs.naming.named.len() > 1 || !obs.naming.unread.is_empty() {
            Level::Warn
        } else {
            Level::Debug
        };
        log.line(level, &obs.naming.describe());
        self.naming = obs.naming.clone();
    }

    fn left_alone(&mut self, why: Option<String>, log: &mut impl Log) {
        if why == self.left_alone {
            return;
        }
        if let Some(why) = &why {
            log.line(Level::Debug, &format!("focus left alone: {why}"));
        }
        self.left_alone = why;
    }

    fn focus(
        &mut self,
        now: Instant,
        obs: &Observation,
        desktop: &mut impl Desktop,
        log: &mut impl Log,
    ) {
        // The window brought forward: the one the app names; the game's window without a name only
        // when it is `alone` — several games, or clients of one, would take the front from each
        // other.
        let target = obs.named.or(obs.window.filter(|_| self.alone));
        if let Some(pinned) = &self.pinned {
            let why = match target {
                None => Some("the game's window is gone"),
                Some(w) if w.id != pinned.window.id => Some("the game's window changed"),
                Some(_) if obs.foreground != Foreground::Game => Some("the game left the front"),
                Some(_) => None,
            };
            if let Some(why) = why {
                self.unpin(now, why, desktop, log);
            }
        }
        if !(target.is_some_and(|w| !w.minimized) && obs.foreground == Foreground::Game) {
            // Raising starts over when the game is in front again.
            self.period.raise = RaiseRetry::default();
        }
        let Some(window) = target else {
            let why = if obs.window.is_some() {
                "no window of this game is named"
            } else {
                "no game window to bring forward"
            };
            self.left_alone(Some(why.to_string()), log);
            return;
        };
        let who = if window.launcher {
            "the launcher"
        } else {
            "the game"
        };
        let (front, front_exe) = match &obs.foreground {
            Foreground::Game if !window.minimized => {
                let retry = &mut self.period.focus;
                if retry.refused > 0 {
                    log.line(
                        Level::Info,
                        &format!(
                            "{who} is in front again after {} refused tries",
                            retry.refused
                        ),
                    );
                }
                *retry = FocusRetry::default();
                self.left_alone(None, log);
                // In front, and maybe still under another window: raised above it — the game's
                // window only, never the launcher's.
                if !window.launcher {
                    self.uncover(now, obs, window, desktop, log);
                }
                return;
            }
            // Its own window minimized while one of its others is in front: restore it.
            Foreground::Game => (window.id, "the game itself".to_string()),
            Foreground::Nothing => {
                return self.left_alone(
                    Some(
                        "no window is in front (the secure desktop, the lock screen or a switch)"
                            .to_string(),
                    ),
                    log,
                );
            }
            Foreground::AfkLink { exe } => {
                return self.left_alone(
                    Some(format!("AFKLink's own window is in front ({exe})")),
                    log,
                );
            }
            Foreground::Menu { exe } => {
                return self.left_alone(Some(format!("a menu is open in front ({exe})")), log);
            }
            Foreground::Unreadable { error, .. } => {
                return self.left_alone(
                    Some(format!("the window in front cannot be read ({error})")),
                    log,
                );
            }
            Foreground::Other { window, exe } => (*window, exe.clone()),
        };
        self.left_alone(None, log);
        let retry = &mut self.period.focus;
        // Keyed on the front and the NAMED window only: a game window chosen as before names may
        // change under a refusing front without the tries starting over.
        let named = obs.named.map(|w| w.id);
        if let Some((was_front, was_named)) = retry.refused_on {
            let changed = if was_front != front {
                Some(format!("another window is in front now ({front_exe})"))
            } else if was_named != named {
                Some(format!("the app names another window ({named:x?})"))
            } else {
                None
            };
            if let Some(changed) = changed {
                log.line(
                    Level::Debug,
                    &format!(
                        "{changed}: focus tries start over after {} refused",
                        retry.refused
                    ),
                );
                *retry = FocusRetry::default();
            }
        }
        if retry.retry_at.is_some_and(|at| now < at) {
            return;
        }
        let restored = if window.minimized {
            ", the game minimized"
        } else {
            ""
        };
        if !self.act_allowed(
            now,
            &format!("bringing {who}'s window to the front ({front_exe} in front{restored})"),
            desktop,
            log,
        ) {
            return;
        }
        let launcher = self.launcher.as_ref().map(|(l, _)| l);
        let outcome = desktop.focus(&self.record, launcher, window);
        let retry = &mut self.period.focus;
        self.dirty = true;
        match outcome.method {
            Some(method) => {
                // The state file's counts are the game's: nothing of the launcher goes there.
                match method {
                    _ if window.launcher => {}
                    FocusMethod::SetForeground => self.totals.focus_set_foreground += 1,
                    FocusMethod::KeyThenSetForeground => self.totals.focus_key += 1,
                    FocusMethod::Uia => self.totals.focus_uia += 1,
                }
                log.line(
                    Level::Info,
                    &format!(
                        "focus back on {who} via {} ({front_exe} was in front{restored}; {} \
                         refused tries before): {}",
                        method.as_str(),
                        retry.refused,
                        outcome.detail
                    ),
                );
                *retry = FocusRetry::default();
            }
            None => {
                retry.refused += 1;
                let delay = focus_delay(retry.refused);
                retry.retry_at = Some(now + delay);
                retry.refused_on = Some((front, named));
                if !window.launcher {
                    self.totals.focus_refused += 1;
                }
                let refused = retry.refused;
                // What held the front, for the next field report: a cloaked shell window of a
                // suspended process tells itself apart here.
                let described = desktop.describe_front(front);
                log.line(
                    if refused == 1 {
                        Level::Warn
                    } else {
                        Level::Info
                    },
                    &format!(
                        "focus refused (try {refused}, {front_exe} in front{restored}): {}; in \
                         front: {described}; next try in {}",
                        outcome.detail,
                        secs(delay)
                    ),
                );
            }
        }
    }

    /// The game has the front and is not minimized, yet another program's window may lie over it
    /// — a press there reaches that window, not the game. The one decision is
    /// [`Covering::lift`]; never activated, and no other window is ever touched. Lifts in a row
    /// wait [`focus_delay`] of their count; the first look with nothing to lift the game above
    /// starts it over. An always-on-top window of AFKLink's own over the game undoes the helper's
    /// pin at once.
    fn uncover(
        &mut self,
        now: Instant,
        obs: &Observation,
        window: GameWindow,
        desktop: &mut impl Desktop,
        log: &mut impl Log,
    ) {
        let covering = match desktop.covering(window, &obs.game_pids) {
            Ok(covering) => covering,
            Err(e) => {
                let said = format!("what lies over the game's window not read: {e}");
                if self.period.raise.said.as_ref() != Some(&said) {
                    log.line(Level::Debug, &said);
                    self.period.raise.said = Some(said);
                }
                return;
            }
        };
        let key = format!("{:?}", covering.key());
        if self.period.raise.said.as_ref() != Some(&key) {
            log.line(
                Level::Debug,
                &format!(
                    "over the game's window now: {}; {}",
                    covering.describe(),
                    match covering.lift() {
                        None => "nothing to do",
                        Some(Lift::Top) => "it goes to the top of its band (HWND_TOP)",
                        Some(Lift::Topmost) => "it is made always on top (HWND_TOPMOST)",
                    }
                ),
            );
            self.period.raise.said = Some(key);
        }
        if covering.ours_on_top {
            self.unpin(
                now,
                "an always-on-top window of AFKLink's own is over the game",
                desktop,
                log,
            );
        }
        let r = &mut self.period.raise;
        let Some(lift) = covering.lift() else {
            if r.raises > 0 {
                log.line(
                    Level::Info,
                    &format!(
                        "the game is on top again after {} raise(s) above the windows over it",
                        r.raises
                    ),
                );
            }
            r.raises = 0;
            r.next_at = None;
            return;
        };
        if r.next_at.is_some_and(|at| now < at) {
            return;
        }
        if !self.act_allowed(now, "raising the game's window", desktop, log) {
            return;
        }
        let raised = desktop.raise(&self.record, window, lift);
        let r = &mut self.period.raise;
        r.raises += 1;
        let next = focus_delay(r.raises);
        r.next_at = Some(now + next);
        let raises = r.raises;
        let described = covering.describe();
        match (raised, lift) {
            (Ok(()), Lift::Top) => {
                self.totals.raised += 1;
                log.line(
                    Level::Debug,
                    &format!(
                        "the game's window raised above the windows over it (raise {raises} in a \
                         row; SetWindowPos HWND_TOP without activating it, asynchronously: ok): \
                         {described}; the next raise not before {}",
                        secs(next)
                    ),
                );
            }
            (Ok(()), Lift::Topmost) => {
                self.totals.pinned += 1;
                self.pinned = Some(Pinned {
                    window,
                    at: now,
                    refused: false,
                });
                log.line(
                    Level::Info,
                    &format!(
                        "the game's window made always on top: a window always on top lies over \
                         it (raise {raises} in a row; SetWindowPos HWND_TOPMOST without \
                         activating it, asynchronously: ok): {described}; undone when the session \
                         ends, the game leaves the front, its window changes, or an always-on-top \
                         window of AFKLink's own comes over it"
                    ),
                );
            }
            (Err(e), lift) => {
                self.totals.raise_refused += 1;
                log.line(
                    if raises == 1 {
                        Level::Warn
                    } else {
                        Level::Debug
                    },
                    &format!(
                        "raising the game's window ({}) failed (raise {raises} in a row): {e}; \
                         {described}; next try in {}",
                        lift.call(),
                        secs(next)
                    ),
                );
            }
        }
    }

    /// Undo the helper's own always-on-top of the game's window ([`Lift::Topmost`]), if it made
    /// one (`why`: the session is over, the game left the front, its window changed, AFKLink's own
    /// window came over it). A game always on top by itself was never made so by the helper, and is
    /// left as it is. A refused undo is kept and tried again; a window that is not the game's now
    /// is not touched.
    fn unpin(&mut self, now: Instant, why: &str, desktop: &mut impl Desktop, log: &mut impl Log) {
        let Some(pinned) = self.pinned else {
            return;
        };
        let held = secs(now.saturating_duration_since(pinned.at));
        let undone = desktop.unpin(&self.record, pinned.window);
        // Refused: kept, and tried again on the next tick that calls for it (said once).
        let refused_before = pinned.refused;
        match &undone {
            Err(NotUndone::Refused(_)) => {
                self.pinned = Some(Pinned {
                    refused: true,
                    ..pinned
                })
            }
            _ => self.pinned = None,
        }
        match undone {
            Ok(call) => log.line(
                Level::Info,
                &format!(
                    "the game's window is not always on top any more ({why}; {call}, without \
                     activating it, asynchronously: ok); the helper had made it so {held} before"
                ),
            ),
            Err(NotUndone::Gone(e)) => log.line(
                Level::Debug,
                &format!(
                    "the game's window made always on top {held} before: nothing to undo ({why}): \
                     {e}"
                ),
            ),
            Err(NotUndone::Refused(e)) => log.line(
                if refused_before {
                    Level::Debug
                } else {
                    Level::Warn
                },
                &format!(
                    "the game's window made always on top {held} before not undone ({why}): {e}; \
                     tried again on the next tick"
                ),
            ),
        }
    }

    fn summary(&mut self, now: Instant, obs: &Observation, log: &mut impl Log) {
        if now.saturating_duration_since(self.last_summary) < SUMMARY_EVERY {
            return;
        }
        self.last_summary = now;
        log.line(
            Level::Info,
            &format!(
                "summary: {} for {}; game pids {:?}{}; this session {} launch(es), {} failed \
                 start(s) in a row; failed-launch mark {}; focus returned {} time(s) via \
                 SetForegroundWindow, {} via an unassigned key and SetForegroundWindow, {} via UI \
                 Automation, refused {}; the game raised above windows over it {} time(s), \
                 made always on top {} time(s), refused {} (since the helper started)",
                self.state.as_str(),
                secs(now.saturating_duration_since(self.since)),
                obs.game_pids,
                if obs.window.is_none() && !obs.game_pids.is_empty() {
                    format!(" without the game's window, {}", shown(&obs.shown))
                } else {
                    String::new()
                },
                self.period.launches,
                self.period.failed_starts,
                if self.failed_launch.is_some() {
                    "set"
                } else {
                    "not set"
                },
                self.totals.focus_set_foreground,
                self.totals.focus_key,
                self.totals.focus_uia,
                self.totals.focus_refused,
                self.totals.raised,
                self.totals.pinned,
                self.totals.raise_refused
            ),
        );
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "tests")]
mod tests {
    use super::*;
    use crate::record::tests::record;

    #[derive(Default)]
    struct Lines(Vec<(Level, String)>);

    impl Log for Lines {
        fn line(&mut self, level: Level, message: &str) {
            self.0.push((level, message.to_string()));
        }
    }

    impl Lines {
        fn count(&self, needle: &str) -> usize {
            self.0.iter().filter(|(_, l)| l.contains(needle)).count()
        }
        fn count_at(&self, level: Level, needle: &str) -> usize {
            self.0
                .iter()
                .filter(|(at, l)| *at == level && l.contains(needle))
                .count()
        }
    }

    #[derive(Default)]
    struct Fake {
        obs: Observation,
        observe_error: Option<String>,
        observed: u32,
        launches: Vec<String>,
        launch_error: Option<LaunchError>,
        focuses: Vec<GameWindow>,
        focus_works: Option<FocusMethod>,
        /// The windows described for a line.
        described: Vec<usize>,
        /// The pids each `close_windows` was asked about.
        closes: Vec<Vec<u32>>,
        /// Pids `close_windows` cannot confirm the game's.
        not_the_game: Vec<u32>,
        terminated: Vec<u32>,
        terminate_reply: Option<TerminateOutcome>,
        /// What `PostMessageW(WM_CLOSE)` answers for every window; `None`: posted.
        close_refused: Option<String>,
        /// The tick's own signal and clock, as `Run::at` gives them: what a read again before an
        /// action answers unless a test says otherwise.
        tick_signal: Option<Signal>,
        tick_at: Option<Instant>,
        /// How long the tick has run by the time an action reads the signal again.
        tick_takes: Duration,
        /// What those reads answer, in turn; none left: the tick's own signal.
        rereads: std::collections::VecDeque<Signal>,
        /// Reads made before actions.
        reread: u32,
        /// The windows above the game, with their exe and whether always on top — run through the
        /// real rule ([`over_game`]); `covering_error` answers instead when set.
        above: Vec<(Above, &'static str, bool)>,
        game_topmost: bool,
        covering_error: Option<String>,
        coverings: u32,
        raises: Vec<(GameWindow, Lift)>,
        raise_error: Option<String>,
        unpins: Vec<GameWindow>,
        unpin_refused: bool,
        /// The games whose `Launch.<index>` is set.
        launch_signals: Vec<usize>,
        /// How each launch was started.
        started_as: Vec<crate::Start>,
        /// What `Launch.<index>` reads answer, in turn, before `launch_signals` does.
        launch_answers: std::collections::VecDeque<Signal>,
        /// What reading a program's level answers; `None`: ordinary (Steam's in the tests).
        program_level: Option<Result<RunLevel, String>>,
        /// The programs whose level was read.
        levels_read: Vec<String>,
    }

    impl Desktop for Fake {
        fn signal(&mut self) -> Signal {
            self.reread += 1;
            self.rereads
                .pop_front()
                .or_else(|| self.tick_signal.clone())
                .unwrap_or(Signal::Absent)
        }
        fn launch_signal(&mut self, index: usize) -> Signal {
            if let Some(answer) = self.launch_answers.pop_front() {
                return answer;
            }
            if self.launch_signals.contains(&index) {
                Signal::Allowed
            } else {
                Signal::Absent
            }
        }
        fn now(&mut self) -> Instant {
            self.tick_at.unwrap() + self.tick_takes
        }
        fn program_level(&mut self, _: &str, exe: &str) -> Result<(RunLevel, String), String> {
            self.levels_read.push(exe.to_string());
            let level = self.program_level.clone().unwrap_or(Ok(RunLevel::Lua));
            level.map(|l| (l, "manifest asInvoker; no RUNASADMIN layer".to_string()))
        }
        fn observe(
            &mut self,
            _: &Record,
            _: Option<&LauncherEntry>,
        ) -> Result<Observation, String> {
            self.observed += 1;
            match &self.observe_error {
                Some(e) => Err(e.clone()),
                // The exit of the process the helper started is said once, as Windows' is.
                None => {
                    let mut obs = self.obs.clone();
                    // As the look: the window chosen is one of those with a window.
                    if obs.window_pids.is_empty() {
                        obs.window_pids = obs.window.iter().map(|w| w.pid).collect();
                    }
                    self.obs.launched_exit = None;
                    Ok(obs)
                }
            }
        }
        fn launch(
            &mut self,
            exe: &str,
            how: crate::Start,
            _: &mut impl Log,
        ) -> Result<u32, LaunchError> {
            self.launches.push(exe.to_string());
            self.started_as.push(how);
            match &self.launch_error {
                Some(e) => Err(e.clone()),
                None => Ok(1000 + self.launches.len() as u32),
            }
        }
        fn focus(
            &mut self,
            _: &Record,
            _: Option<&LauncherEntry>,
            window: GameWindow,
        ) -> FocusOutcome {
            self.focuses.push(window);
            FocusOutcome {
                method: self.focus_works,
                detail: "fake".into(),
            }
        }
        fn describe_front(&mut self, window: usize) -> String {
            self.described.push(window);
            format!("window {window:#x} class Windows.UI.Core.CoreWindow, visible yes, cloaked 2")
        }
        fn close_windows(&mut self, record: &Record, pids: &[u32]) -> CloseRequest {
            self.closes.push(pids.to_vec());
            let mut request = CloseRequest::default();
            for &pid in pids {
                if self.not_the_game.contains(&pid) {
                    request
                        .skipped
                        .push((pid, "not the game's exe any more".into()));
                    continue;
                }
                request.processes.push(GameProcess {
                    pid,
                    path: record.window_exe.clone(),
                    started: 5000 + u64::from(pid),
                });
                request.windows.push(ClosedWindow {
                    pid,
                    window: 0x500 + pid as usize,
                    class: "#32770".into(),
                    title: "Scryde Crash Report".into(),
                    posted: self.close_refused.clone().map_or(Ok(()), Err),
                });
                request
                    .notes
                    .push(format!("integrity level of pid {pid}: medium (0x2000)"));
            }
            request
        }
        fn terminate(&mut self, _: &Record, process: &GameProcess) -> TerminateOutcome {
            self.terminated.push(process.pid);
            self.terminate_reply
                .clone()
                .unwrap_or(TerminateOutcome::Ended(Some(TERMINATE_EXIT_CODE)))
        }
        fn covering(&mut self, window: GameWindow, game_pids: &[u32]) -> Result<Covering, String> {
            self.coverings += 1;
            if let Some(e) = &self.covering_error {
                return Err(e.clone());
            }
            let mut pids = game_pids.to_vec();
            pids.push(window.pid);
            let mut covering = Covering {
                game_topmost: self.game_topmost,
                game_area: 1920 * 1080,
                ..Covering::default()
            };
            // As the walk: the same rule, and AFKLink's always-on-top windows aside.
            for (i, (above, exe, topmost)) in self.above.iter().enumerate() {
                if !over_game(above, &pids) {
                    continue;
                }
                if *topmost && is_afklink(exe) {
                    covering.ours_on_top = true;
                    continue;
                }
                covering.covers.push(Cover {
                    window: 0x900 + i,
                    pid: above.pid,
                    exe: (*exe).to_string(),
                    class: "Qt51517QWindowIcon".into(),
                    topmost: *topmost,
                    overlap: above.overlap,
                });
            }
            Ok(covering)
        }
        fn raise(&mut self, _: &Record, window: GameWindow, lift: Lift) -> Result<(), String> {
            self.raises.push((window, lift));
            if let Some(e) = &self.raise_error {
                return Err(e.clone());
            }
            // As Windows does: the game is always on top from then.
            if lift == Lift::Topmost {
                self.game_topmost = true;
            }
            Ok(())
        }
        fn unpin(&mut self, _: &Record, window: GameWindow) -> Result<String, NotUndone> {
            self.unpins.push(window);
            if self.unpin_refused {
                return Err(NotUndone::Refused("SetWindowPos refused: denied".into()));
            }
            self.game_topmost = false;
            Ok("SetWindowPos HWND_NOTOPMOST".into())
        }
    }

    struct Run {
        sup: Supervisor,
        fake: Fake,
        log: Lines,
        t0: Instant,
    }

    impl Run {
        fn new() -> Self {
            Self::with(record())
        }
        /// The record's only game, with one window: no `Launch.0`, no name — as released.
        fn with(record: Record) -> Self {
            let t0 = Instant::now();
            Self {
                sup: Supervisor::new(record, t0),
                fake: Fake::default(),
                log: Lines::default(),
                t0,
            }
        }
        fn at(&mut self, secs: f64, signal: Signal) {
            let now = self.t0 + Duration::from_secs_f64(secs);
            self.fake.tick_signal = Some(signal.clone());
            self.fake.tick_at = Some(now);
            self.sup.tick(now, signal, &mut self.fake, &mut self.log);
        }
        fn on(&mut self, secs: f64) {
            self.at(secs, Signal::Allowed);
        }
        /// Every half second from `from` to `to`, both included.
        fn on_through(&mut self, from: f64, to: f64) {
            let mut t = from;
            while t <= to + 1e-9 {
                self.on(t);
                t += 0.5;
            }
        }
        fn game(&mut self, pids: &[u32], window: bool) {
            self.fake.obs.game_pids = pids.to_vec();
            self.fake.obs.window = window.then(|| GameWindow {
                id: 77,
                pid: pids.last().copied().unwrap_or_default(),
                minimized: false,
                launcher: false,
            });
        }
        /// `loaders` (the launch exe) and `bins` (the window exe) run; the window is `bins`' last's.
        fn game_with_loader(&mut self, loaders: &[u32], bins: &[u32], window: bool) {
            self.game(&[loaders, bins].concat(), false);
            self.fake.obs.loader_pids = loaders.to_vec();
            self.fake.obs.window = window.then(|| GameWindow {
                id: 77,
                pid: bins.last().copied().unwrap_or_default(),
                minimized: false,
                launcher: false,
            });
        }
        /// Scryde's game, launched at 0 s: the loader (10) until 5 s, then the `.bin` (11) with
        /// its window from 9 s, up until `until`.
        fn launched_and_running(&mut self, until: f64) {
            self.on(0.0);
            self.game_with_loader(&[10], &[], false);
            self.on(0.5);
            self.game_with_loader(&[10], &[11], false);
            self.on(1.5);
            self.game_with_loader(&[], &[11], false);
            self.on(5.0);
            self.game(&[11], true);
            self.on_through(9.0, until);
            assert_eq!(self.sup.state(), HelperState::Running);
            assert_eq!(self.fake.launches.len(), 1);
        }
    }

    #[test]
    fn without_the_signal_nothing_is_looked_at_or_done() {
        let mut run = Run::new();
        for (i, signal) in [
            Signal::Absent,
            Signal::NotSet,
            Signal::Unreadable("denied".into()),
        ]
        .into_iter()
        .enumerate()
        {
            run.at(i as f64, signal);
        }
        assert_eq!(run.fake.observed, 0);
        assert!(run.fake.launches.is_empty() && run.fake.focuses.is_empty());
        assert_eq!(run.sup.state(), HelperState::Idle);
        assert_eq!(run.log.count("the app's signal:"), 3);
    }

    #[test]
    fn the_first_launch_is_at_once_and_a_normal_exit_relaunches_after_the_minimum() {
        let mut run = Run::new();
        run.on(0.0);
        assert_eq!(run.fake.launches, vec![record().launch_exe]);
        assert_eq!(run.sup.state(), HelperState::Launching);
        // The loader, then the game's window: running, nothing launched twice.
        run.game(&[10], false);
        run.on(0.5);
        run.game(&[11], true);
        run.on(9.0);
        assert_eq!(run.sup.state(), HelperState::Running);
        run.on(70.0);
        // Closed by the user after a normal run: launched again at once (30 s since the last).
        run.game(&[], false);
        run.on(80.0);
        assert_eq!(run.fake.launches.len(), 2);
        assert_eq!(run.log.count("after a normal run"), 1);
        // Gone right after this launch: not before 30 s after it.
        run.on(80.5);
        run.on(109.0);
        assert_eq!(run.fake.launches.len(), 2);
        run.on(110.5);
        assert_eq!(run.fake.launches.len(), 3);
        assert!(run.fake.closes.is_empty());
    }

    #[test]
    fn failed_starts_back_off_and_three_stop_launches_until_the_next_session() {
        let mut run = Run::new();
        run.on(0.0);
        run.game(&[10], true);
        run.on(1.0);
        // Crashed 10 s after the launch: the first failed start, a 30 s pause from then.
        run.game(&[], false);
        run.on(10.0);
        assert_eq!(run.sup.period.failed_starts, 1);
        run.on(39.5);
        assert_eq!(run.fake.launches.len(), 1);
        run.on(40.0);
        assert_eq!(run.fake.launches.len(), 2);
        run.game(&[12], true);
        run.on(41.0);
        run.game(&[], false);
        run.on(50.0);
        // The second: 60 s from 50 s.
        run.on(109.5);
        assert_eq!(run.fake.launches.len(), 2);
        run.on(110.0);
        assert_eq!(run.fake.launches.len(), 3);
        run.on(115.0);
        // Its process never showed up at all: the loader may be handing over to a process the
        // record does not know — waited for 30 s from this look, still launching.
        assert_eq!(run.sup.period.failed_starts, 2);
        assert_eq!(run.sup.state(), HelperState::Launching);
        run.on(144.5);
        assert_eq!(run.sup.period.failed_starts, 2);
        // Nothing came: the third failed start, and the end of launches.
        run.on(145.0);
        assert_eq!(run.sup.period.failed_starts, 3);
        assert_eq!(run.sup.state(), HelperState::GaveUp);
        for s in 0..20 {
            run.on(150.0 + f64::from(s) * 60.0);
        }
        assert_eq!(run.fake.launches.len(), 3);
        assert_eq!(run.log.count("no more launches until the next session"), 1);
        // The next session starts afresh: launched at once.
        run.at(1400.0, Signal::NotSet);
        assert_eq!(run.sup.state(), HelperState::Idle);
        run.on(1401.0);
        assert_eq!(run.fake.launches.len(), 4);
        assert_eq!(run.log.count("the last session's give-up is over"), 1);
    }

    #[test]
    fn a_run_with_its_window_past_a_minute_forgets_failed_starts() {
        let mut run = Run::new();
        run.on(0.0);
        run.game(&[], false);
        // Nothing of the game at 5 s: its loader's handover is waited for 30 s, then a failed
        // start, the pause counted from 5 s — launched again at once.
        run.on(5.0);
        assert_eq!(run.sup.period.failed_starts, 0);
        run.on(35.0);
        assert_eq!(run.sup.period.failed_starts, 1);
        assert_eq!(run.fake.launches.len(), 2);
        run.game(&[10], true);
        run.on(36.0);
        run.on(96.0);
        assert_eq!(run.sup.period.failed_starts, 0);
    }

    #[test]
    fn a_launch_whose_loader_runs_long_is_waited_for_and_dying_without_a_window_is_a_failed_start()
    {
        let mut run = Run::new();
        run.on(0.0);
        run.game_with_loader(&[10], &[], false);
        run.on(1.0);
        // Still loading at two minutes: said once, and not launched again, nothing closed.
        for s in 2..=130 {
            run.on(f64::from(s));
        }
        assert_eq!(run.fake.launches.len(), 1);
        assert!(run.fake.closes.is_empty());
        assert_eq!(run.sup.state(), HelperState::Launching);
        assert_eq!(
            run.log.count_at(
                Level::Warn,
                "no game window 120.0 s after the launch, and the launch exe runs"
            ),
            1
        );
        // Gone without ever showing its window, well after a minute, and nothing of the game after
        // it: its handover is waited for 30 s — then still a failed start.
        run.game(&[], false);
        run.fake.obs.loader_pids.clear();
        run.on_through(131.0, 160.5);
        assert_eq!(run.sup.period.failed_starts, 0);
        assert_eq!(run.fake.launches.len(), 1);
        assert_eq!(
            run.log.count(
                "no process of the window exe has run since the launch (only the loader seen \
                 running, at 130 look(s))"
            ),
            1
        );
        run.on(161.0);
        assert_eq!(run.sup.period.failed_starts, 1);
        assert_eq!(run.log.count("its window never came"), 1);
    }

    #[test]
    fn an_unreadable_process_named_like_the_game_is_maybe_the_game() {
        let mut run = Run::new();
        run.fake.obs.unreadable = vec![42];
        for s in 0..10 {
            run.on(f64::from(s));
        }
        assert!(run.fake.launches.is_empty());
        assert_eq!(run.sup.state(), HelperState::Launching);
        assert_eq!(run.log.count("cannot be read (pids [42]"), 1);
        run.fake.obs.unreadable.clear();
        run.on(10.0);
        assert_eq!(
            run.log
                .count("the unreadable processes named like the game are gone"),
            1
        );
        // It was maybe the game and is gone; nothing was launched yet this session: at once.
        assert_eq!(run.fake.launches.len(), 1);
    }

    #[test]
    fn elevation_required_stops_launches_and_asks_for_setup() {
        let mut run = Run::new();
        run.fake.launch_error = Some(LaunchError::ElevationRequired);
        run.on(0.0);
        assert_eq!(run.sup.state(), HelperState::NeedsSetup);
        run.at(1.0, Signal::NotSet);
        run.on(2.0);
        run.on(100.0);
        assert_eq!(run.fake.launches.len(), 1);
        assert_eq!(run.sup.state(), HelperState::NeedsSetup);
        assert_eq!(run.log.count("ERROR_ELEVATION_REQUIRED (740)"), 1);
    }

    #[test]
    fn a_launch_that_fails_counts_as_a_failed_start() {
        let mut run = Run::new();
        run.fake.launch_error = Some(LaunchError::NotFound("file not found".into()));
        for s in 0..400 {
            run.on(f64::from(s));
        }
        assert_eq!(run.fake.launches.len(), 3);
        assert_eq!(run.sup.state(), HelperState::GaveUp);
    }

    #[test]
    fn a_failed_look_skips_the_tick_and_is_said_once() {
        let mut run = Run::new();
        run.fake.observe_error = Some("snapshot failed".into());
        for s in 0..20 {
            run.on(f64::from(s) * 0.5);
        }
        assert!(run.fake.launches.is_empty());
        assert_eq!(run.log.count("processes and windows not read"), 1);
        run.fake.observe_error = None;
        run.on(11.0);
        assert_eq!(run.log.count("read again after 20 failed tries"), 1);
        assert_eq!(run.fake.launches.len(), 1);
    }

    /* ── A game that hangs ────────────────────────────────────────────────────────────────── */

    /// (a) A crash report keeps the `.bin` alive without the game's window.
    /// 30 s later its windows get WM_CLOSE, it exits, and the game is launched again — after a run
    /// of 100 s, a normal one: at once.
    #[test]
    fn a_crash_report_that_keeps_the_game_alive_is_closed_and_the_game_launched_again() {
        let mut run = Run::new();
        run.launched_and_running(99.5);
        run.game(&[11], false);
        run.on_through(100.0, 129.5);
        assert!(run.fake.closes.is_empty(), "not before 30 s");
        assert_eq!(run.sup.state(), HelperState::Launching);
        assert!(
            run.sup.reason.contains("closed as hung"),
            "{}",
            run.sup.reason
        );
        run.on(130.0);
        assert_eq!(run.fake.closes, vec![vec![11]]);
        assert_eq!(
            run.log.count_at(
                Level::Warn,
                "the game hangs: its window has been gone 30.0 s and the process that showed it (pid 11) runs"
            ),
            1
        );
        assert_eq!(
            run.log
                .count("closing: pid 11 (D:\\Games\\Scryde\\Scryde\\ScrydeGame.bin)"),
            1
        );
        assert_eq!(
            run.log
                .count("of pid 11 (class \"#32770\", title \"Scryde Crash Report\"): posted"),
            1
        );
        assert!(
            run.sup.reason.contains("WM_CLOSE sent"),
            "{}",
            run.sup.reason
        );
        // The report closed, the process exits: launched again at once, nothing terminated.
        run.game(&[], false);
        run.on(131.0);
        assert!(run.fake.terminated.is_empty());
        assert_eq!(run.fake.launches.len(), 2);
        assert_eq!(
            run.log
                .count("it counts as gone 31.0 s ago, when its window went"),
            1
        );
        assert_eq!(
            run.log
                .count("after a normal run; closed by the helper: it hung"),
            1
        );
        assert_eq!(run.sup.period.failed_starts, 0);
    }

    /// (b) The report does not close within 10 s: TerminateProcess, then the launch.
    #[test]
    fn a_hung_game_that_outlives_wm_close_is_terminated_and_launched_again() {
        let mut run = Run::new();
        run.launched_and_running(99.5);
        run.game(&[11], false);
        run.on_through(100.0, 139.5);
        assert_eq!(run.fake.closes.len(), 1);
        assert!(run.fake.terminated.is_empty(), "WM_CLOSE gets 10 s");
        run.on(140.0);
        assert_eq!(run.fake.terminated, vec![11]);
        assert_eq!(run.log.count("ended by TerminateProcess, exit code 1"), 1);
        assert!(
            run.sup.reason.contains("TerminateProcess done"),
            "{}",
            run.sup.reason
        );
        run.game(&[], false);
        run.on(140.5);
        assert_eq!(run.fake.launches.len(), 2);
        assert_eq!(
            run.log.count("began closing it (after TerminateProcess)"),
            1
        );
    }

    /// (c) An ordinary close: the window goes, the `.bin` follows 9 s later. Nothing is closed,
    /// the game is launched again as after any normal run.
    #[test]
    fn a_normal_close_is_not_taken_for_a_hang() {
        let mut run = Run::new();
        run.launched_and_running(99.5);
        run.game(&[11], false);
        run.on_through(100.0, 108.5);
        run.game(&[], false);
        run.on(109.0);
        assert!(run.fake.closes.is_empty() && run.fake.terminated.is_empty());
        assert_eq!(run.fake.launches.len(), 2);
        assert_eq!(run.log.count("after a normal run; it is launched again"), 1);
    }

    /// (d) The window back after 15 s: the count starts over, nothing is closed.
    #[test]
    fn a_window_back_within_the_count_is_left_alone() {
        let mut run = Run::new();
        run.launched_and_running(99.5);
        run.game(&[11], false);
        run.on_through(100.0, 114.5);
        assert!(run.sup.launch_pending(), "the window gone, a restart ahead");
        run.game(&[11], true);
        run.on_through(115.0, 120.0);
        assert_eq!(
            run.log
                .count("the game's window is back after 15.0 s: not closed"),
            1
        );
        // Back: «Игра запускается» ends with it, on the same tick.
        assert!(!run.sup.launch_pending());
        assert!(!pending_in_file(&run, 120.0));
        assert_eq!(
            run.log.count_at(
                Level::Info,
                "launch pending off (the game's window is up, 115.0 s after the helper's launch)"
            ),
            1
        );
        // Gone again: a new count of its own.
        run.game(&[11], false);
        run.on_through(120.5, 150.0);
        assert!(run.fake.closes.is_empty());
        run.on(150.5);
        assert_eq!(run.fake.closes.len(), 1);
    }

    /// (e) After the helper's launch: no window at 120 s while the loader runs — waited for; the
    /// loader gone and the `.bin` without a window — closed once the handover has had its 30 s.
    #[test]
    fn a_launch_without_a_window_is_closed_only_once_its_loader_is_gone() {
        let mut run = Run::new();
        run.on(0.0);
        run.game_with_loader(&[10], &[], false);
        run.on_through(0.5, 100.0);
        run.game_with_loader(&[10], &[11], false);
        run.on_through(100.5, 199.5);
        assert!(run.fake.closes.is_empty(), "the loader may be patching");
        assert_eq!(run.log.count("and the launch exe runs (pids [10]"), 1);
        run.game_with_loader(&[], &[11], false);
        run.on_through(200.0, 229.0);
        assert!(run.fake.closes.is_empty(), "the handover gets its 30 s");
        run.on(229.5);
        assert_eq!(run.fake.closes, vec![vec![11]]);
        assert_eq!(
            run.log
                .count("the game hangs: no game window 229.5 s after the launch, its launch exe gone 30.0 s ago"),
            1
        );
        // Closed: a failed start (its window never came), the pause, then the next launch.
        run.game(&[], false);
        run.on(230.0);
        assert_eq!(run.sup.period.failed_starts, 1);
        assert_eq!(
            run.log
                .count("its window never came; closed by the helper: it hung"),
            1
        );
        run.on(259.0);
        assert_eq!(run.fake.launches.len(), 1);
        run.on(259.5);
        assert_eq!(run.fake.launches.len(), 2);
    }

    /// (f) The launch exe is the window exe (no loader): 120 s without a window is a hang.
    #[test]
    fn a_game_that_is_its_own_launch_exe_hangs_at_two_minutes() {
        let mut run = Run::new();
        run.on(0.0);
        run.game(&[11], false);
        run.on_through(0.5, 119.5);
        assert!(run.fake.closes.is_empty());
        run.on(120.0);
        assert_eq!(run.fake.closes, vec![vec![11]]);
        assert_eq!(run.log.count("no launch exe seen running"), 1);
    }

    /// (B) The loader still runs 10 min after the launch with no window: given up until the next
    /// session, the loader left running; nothing more is launched.
    #[test]
    fn a_loader_running_ten_minutes_without_a_window_gives_up_and_is_left_alone() {
        let mut run = Run::new();
        run.on(0.0);
        run.game_with_loader(&[10], &[], false);
        for s in 1..=599 {
            run.on(f64::from(s));
        }
        assert_eq!(run.sup.state(), HelperState::Launching);
        run.on(600.0);
        assert_eq!(run.sup.state(), HelperState::GaveUp);
        assert!(
            run.sup
                .reason
                .contains("has run 10.0 min with no game window")
                && run.sup.reason.contains("«Play»"),
            "{}",
            run.sup.reason
        );
        assert_eq!(
            run.log
                .count_at(Level::Error, "the helper gives up until the next session"),
            1
        );
        for s in 601..=900 {
            run.on(f64::from(s));
        }
        assert!(run.fake.closes.is_empty() && run.fake.terminated.is_empty());
        // The loader exits at last, with nothing after it: no launch until the next session — and
        // no wait for a handover, the loader has had its 10 min.
        run.game(&[], false);
        run.fake.obs.loader_pids.clear();
        run.on(901.0);
        assert_eq!(
            run.log.count_at(
                Level::Debug,
                "no wait for a handover — the launch was 15.0 min ago: its loader has had its \
                 10.0 min"
            ),
            1
        );
        run.on(1000.0);
        assert_eq!(run.fake.launches.len(), 1);
        assert_eq!(run.sup.state(), HelperState::GaveUp);
        // The next session starts afresh.
        run.at(1001.0, Signal::NotSet);
        run.on(1003.0);
        assert_eq!(run.fake.launches.len(), 2);
    }

    /// (g) The session ends during the count, or during the closing: nothing is closed or ended
    /// outside it. A new session that finds the same process still without its window counts
    /// afresh — the full 30 s again — and closes it then.
    #[test]
    fn nothing_is_closed_outside_a_session_and_a_new_session_counts_afresh() {
        let mut run = Run::new();
        run.launched_and_running(99.5);
        run.game(&[11], false);
        run.on_through(100.0, 120.0);
        for s in 121..=200 {
            run.at(f64::from(s), Signal::NotSet);
        }
        assert!(run.fake.closes.is_empty());
        assert_eq!(
            run.log
                .count("the count for the game's lost window stops with it, at 21.0 s"),
            1
        );
        // Back: the same process, still without its window.
        run.on_through(201.0, 230.5);
        assert!(run.fake.closes.is_empty());
        run.on(231.0);
        assert_eq!(run.fake.closes.len(), 1);
        // Taken off between WM_CLOSE and TerminateProcess: nothing is ended.
        run.at(235.0, Signal::NotSet);
        assert_eq!(
            run.log
                .count("the closing of the hung game stops with it (after WM_CLOSE"),
            1
        );
        for s in 236..=300 {
            run.at(f64::from(s), Signal::NotSet);
        }
        assert!(run.fake.terminated.is_empty());
    }

    /// (h) A process whose path cannot be read is never closed: neither counted nor named in a
    /// closing.
    #[test]
    fn an_unreadable_process_is_never_closed() {
        let mut run = Run::new();
        run.launched_and_running(99.5);
        // The window's process cannot be read any more: nothing to count against.
        run.game(&[], false);
        run.fake.obs.unreadable = vec![11];
        run.on_through(100.0, 200.0);
        assert!(run.fake.closes.is_empty());
        // Readable again beside an unreadable one: only the readable one is closed.
        run.game(&[11], false);
        run.fake.obs.unreadable = vec![42];
        run.on_through(200.5, 230.5);
        assert_eq!(run.fake.closes, vec![vec![11]]);
        assert_eq!(run.log.count("unreadable pids [42] are not touched"), 1);
        run.on_through(231.0, 241.0);
        assert_eq!(run.fake.terminated, vec![11]);
    }

    /// (i) Windows refuses TerminateProcess: said once, then waited for as before — no try on
    /// every tick.
    #[test]
    fn a_refused_terminate_is_said_once_and_not_tried_again() {
        let mut run = Run::new();
        run.launched_and_running(99.5);
        run.fake.terminate_reply = Some(TerminateOutcome::Denied("access denied".into()));
        run.game(&[11], false);
        run.on_through(100.0, 400.0);
        assert_eq!(run.fake.closes.len(), 1);
        assert_eq!(run.fake.terminated, vec![11]);
        assert_eq!(
            run.log
                .count_at(Level::Warn, "Windows refused (access denied"),
            1
        );
        assert_eq!(run.log.count("the hung game could not be ended"), 1);
        assert_eq!(run.sup.state(), HelperState::Launching);
        assert!(
            run.sup.reason.contains("refused to close it"),
            "{}",
            run.sup.reason
        );
        // Nothing more is tried: no launch follows until it goes — not pending from the refusal.
        assert!(!run.sup.launch_pending());
        assert_eq!(
            run.log.count(
                "launch pending off (the game hangs and Windows refused to close it: nothing more \
                 is tried"
            ),
            1
        );
        // It exits by itself at last (someone closed the report at the PC): launched again.
        run.game(&[], false);
        run.on(400.5);
        assert_eq!(run.fake.launches.len(), 2);
    }

    /// A process that stopped being confirmed the game's is left alone, and with none confirmed
    /// nothing is tried again on the next ticks.
    #[test]
    fn a_process_not_confirmed_the_games_is_left_alone() {
        let mut run = Run::new();
        run.launched_and_running(99.5);
        run.fake.not_the_game = vec![11];
        run.game(&[11], false);
        run.on_through(100.0, 300.0);
        assert_eq!(run.fake.closes.len(), 1);
        assert!(run.fake.terminated.is_empty());
        assert_eq!(
            run.log
                .count("left alone: pid 11 (not the game's exe any more)"),
            1
        );
    }

    /// A crash 10 s after its window came, the crash report open past the minute: the run did not
    /// survive, so it is a failed start, and three of them stop the launches.
    #[test]
    fn a_crash_soon_after_the_window_is_a_failed_start_however_long_the_report_stays() {
        let mut run = Run::new();
        let mut t = 0.0;
        for n in 1..=3_u32 {
            // Up to the n-th launch (the pause after a failed start counts from when the window
            // went): then its window from +1 s, gone at +8 s, the report staying.
            while run.fake.launches.len() < n as usize {
                run.on(t);
                t += 0.5;
            }
            run.game(&[11], true);
            run.on_through(t + 0.5, t + 7.5);
            run.game(&[11], false);
            run.on_through(t + 8.0, t + 38.0);
            assert_eq!(run.fake.closes.len(), n as usize);
            run.game(&[], false);
            t += 38.5;
            run.on(t);
            t += 0.5;
            assert_eq!(run.sup.period.failed_starts, n);
        }
        assert_eq!(run.sup.state(), HelperState::GaveUp);
        assert_eq!(
            run.log
                .count("its window was up, but not at the minute's mark; closed by the helper"),
            3
        );
    }

    /// A launcher that stays beside the game is not a loader starting it: the game's lost window
    /// is counted, and the launcher closed with the game.
    #[test]
    fn a_launcher_that_stays_beside_the_game_does_not_hold_the_count() {
        let mut run = Run::new();
        run.on(0.0);
        run.game_with_loader(&[10], &[11], false);
        run.on(1.0);
        run.game_with_loader(&[10], &[11], true);
        run.on_through(2.0, 99.5);
        run.game_with_loader(&[10], &[11], false);
        run.on_through(100.0, 130.0);
        assert_eq!(run.fake.closes, vec![vec![10, 11]]);
    }

    /// A loader that starts after the window went — the game restarting itself, or someone at the
    /// PC — holds the count; its handover gets its 30 s after it exits.
    #[test]
    fn a_loader_that_comes_after_the_window_went_holds_the_count() {
        let mut run = Run::new();
        run.launched_and_running(99.5);
        run.game(&[11], false);
        run.on_through(100.0, 110.0);
        run.game_with_loader(&[20], &[11], false);
        run.on_through(110.5, 200.0);
        assert!(run.fake.closes.is_empty());
        assert_eq!(
            run.log
                .count("no game window 30.0 s since it went, and the launch exe runs"),
            1
        );
        run.game(&[11], false);
        run.fake.obs.loader_pids.clear();
        run.on_through(200.5, 229.5);
        assert!(run.fake.closes.is_empty());
        run.on(230.0);
        assert_eq!(run.fake.closes, vec![vec![11]]);
    }

    /// The window back while the game is being closed: the closing stops, nothing is ended.
    #[test]
    fn a_window_back_during_the_closing_stops_it() {
        let mut run = Run::new();
        run.launched_and_running(99.5);
        run.game(&[11], false);
        run.on_through(100.0, 130.0);
        assert_eq!(run.fake.closes.len(), 1);
        run.game(&[11], true);
        run.on_through(130.5, 200.0);
        assert!(run.fake.terminated.is_empty());
        assert_eq!(run.log.count("the closing stops"), 1);
        assert_eq!(run.sup.state(), HelperState::Running);
    }

    #[test]
    fn focus_is_never_taken_from_afklink_a_menu_nothing_or_the_game_itself() {
        let mut run = Run::new();
        run.game(&[10], true);
        for (i, front) in [
            Foreground::Game,
            Foreground::Nothing,
            Foreground::AfkLink {
                exe: "AFKLink.exe".into(),
            },
            Foreground::Menu {
                exe: "explorer.exe".into(),
            },
            Foreground::Unreadable {
                window: 5,
                error: "denied".into(),
            },
        ]
        .into_iter()
        .enumerate()
        {
            run.fake.obs.foreground = front;
            run.on(i as f64);
            run.on(i as f64 + 0.5);
        }
        assert!(run.fake.focuses.is_empty());
        assert_eq!(run.log.count("AFKLink's own window is in front"), 1);
        // Neither is a window outside the session's: nothing in front while not allowed.
        run.fake.obs.foreground = Foreground::Other {
            window: 5,
            exe: "notepad.exe".into(),
        };
        run.at(10.0, Signal::NotSet);
        assert!(run.fake.focuses.is_empty());
        run.fake.focus_works = Some(FocusMethod::SetForeground);
        run.on(11.0);
        assert_eq!(run.fake.focuses.len(), 1);
        assert_eq!(
            run.log
                .count("focus back on the game via SetForegroundWindow"),
            1
        );
    }

    #[test]
    fn refused_focus_backs_off_and_starts_over_on_another_window() {
        let mut run = Run::new();
        run.game(&[10], true);
        run.fake.obs.foreground = Foreground::Other {
            window: 5,
            exe: "notepad.exe".into(),
        };
        // Tries at 0, 1, 3, 7, 15, 25, 35: 1 s, doubling, at most 10 s.
        for tick in 0..=72 {
            run.on(f64::from(tick) * 0.5);
        }
        assert_eq!(run.fake.focuses.len(), 7);
        assert_eq!(run.sup.totals.focus_refused, 7);
        // Another window in front: at once.
        run.fake.obs.foreground = Foreground::Other {
            window: 6,
            exe: "explorer.exe".into(),
        };
        run.on(36.5);
        assert_eq!(run.fake.focuses.len(), 8);
        // A minimized game is restored by the next try, and UI Automation's success is said so.
        run.fake.obs.window = Some(GameWindow {
            id: 77,
            pid: 10,
            minimized: true,
            launcher: false,
        });
        run.fake.focus_works = Some(FocusMethod::Uia);
        run.on(37.5);
        assert_eq!(run.fake.focuses.len(), 9);
        assert!(run.fake.focuses.last().unwrap().minimized);
        assert_eq!(run.log.count("via UI Automation SetFocus"), 1);
        assert_eq!(run.sup.totals.focus_uia, 1);
        // Success starts over: the next refusal waits one second again.
        run.fake.focus_works = None;
        run.fake.obs.window = Some(GameWindow {
            id: 77,
            pid: 10,
            minimized: false,
            launcher: false,
        });
        run.on(38.0);
        run.on(38.5);
        run.on(39.0);
        assert_eq!(run.fake.focuses.len(), 11);
    }

    /// The window in front is described on each refusal — never on a left-alone line, nor on a
    /// tick that writes nothing.
    #[test]
    fn the_window_in_front_is_described_where_focus_is_refused() {
        let mut run = Run::new();
        run.game(&[10], true);
        run.fake.obs.foreground = Foreground::Other {
            window: 5,
            exe: "SearchHost.exe".into(),
        };
        run.on(0.0);
        run.on(0.5);
        assert_eq!(run.fake.focuses.len(), 1);
        assert_eq!(run.fake.described, vec![5], "one refusal, one description");
        assert_eq!(
            run.log
                .count("in front: window 0x5 class Windows.UI.Core.CoreWindow, visible yes"),
            1
        );
        run.fake.obs.foreground = Foreground::Menu {
            exe: "explorer.exe".into(),
        };
        run.on(1.0);
        assert_eq!(run.fake.described, vec![5], "not on a left-alone line");
    }

    /// A visible window of another program over half the game's frame.
    fn over(pid: u32) -> Above {
        Above {
            pid,
            visible: true,
            cloaked: false,
            click_through: false,
            overlap: 1920 * 1080 / 2,
        }
    }

    /// A game in front, its window 77 of pid 10.
    fn in_front() -> Run {
        let mut run = Run::new();
        run.game(&[10], true);
        run.fake.obs.foreground = Foreground::Game;
        run
    }

    /// The game in front, under a window of another program that is not always on top: raised at
    /// once, never activated; the next look with nothing over it says it is on top again.
    #[test]
    fn a_game_in_front_under_another_window_is_raised_above_it() {
        let mut run = in_front();
        run.on(0.0);
        assert_eq!(run.fake.coverings, 1);
        assert!(run.fake.raises.is_empty(), "nothing over it");
        run.fake.above = vec![(over(40), "Telegram.exe", false)];
        run.on(0.5);
        assert_eq!(run.fake.raises.len(), 1);
        assert_eq!(run.fake.raises[0].0.id, 77);
        assert_eq!(run.fake.raises[0].1, Lift::Top);
        assert!(run.fake.focuses.is_empty(), "the game has the front");
        assert_eq!(run.sup.totals.raised, 1);
        let said = run
            .log
            .0
            .iter()
            .find(|(_, l)| l.contains("raised above the windows over it"))
            .map(|(level, l)| (*level, l.clone()))
            .unwrap();
        assert_eq!(said.0, Level::Debug);
        for part in [
            "window 0x900 of Telegram.exe (pid 40, class \"Qt51517QWindowIcon\")",
            "not always on top, over 1036800 px (50% of the game)",
            "the game not always on top",
        ] {
            assert!(said.1.contains(part), "{part:?} missing: {}", said.1);
        }
        assert_eq!(
            run.log.count("it goes to the top of its band (HWND_TOP)"),
            1
        );
        run.fake.above.clear();
        run.on(1.0);
        run.on(1.5);
        assert_eq!(
            run.log
                .count_at(Level::Info, "the game is on top again after 1 raise(s)"),
            1
        );
        assert_eq!(run.fake.raises.len(), 1);
        run.on(301.0);
        assert_eq!(
            run.log.count(
                "raised above windows over it 1 time(s), made always on top 0 time(s), refused 0"
            ),
            1
        );
    }

    /// A cover always on top while the game is not: the game is made always on top, said at info;
    /// from then any cover is above it in the same band, so HWND_TOP.
    #[test]
    fn a_cover_always_on_top_makes_the_game_always_on_top() {
        let mut run = in_front();
        run.fake.above = vec![
            (over(40), "overlay.exe", true),
            (over(41), "Telegram.exe", false),
        ];
        run.on(0.0);
        assert_eq!(run.fake.raises.len(), 1);
        assert_eq!(run.fake.raises[0].1, Lift::Topmost);
        assert_eq!(run.sup.totals.pinned, 1);
        assert_eq!(
            run.log.count_at(
                Level::Info,
                "made always on top: a window always on top lies over it"
            ),
            1
        );
        run.on(0.5);
        run.on(1.0);
        assert_eq!(run.fake.raises.len(), 2);
        assert_eq!(run.fake.raises[1].1, Lift::Top);
        assert!(
            run.fake.unpins.is_empty(),
            "kept while the game is in front"
        );
    }

    /// The helper's always-on-top is undone when the session ends (the signal off), once.
    #[test]
    fn the_games_always_on_top_is_undone_when_the_signal_goes_off() {
        let mut run = in_front();
        run.fake.above = vec![(over(40), "overlay.exe", true)];
        run.on(0.0);
        assert_eq!(run.sup.totals.pinned, 1);
        run.fake.above.clear();
        run.on(5.0);
        assert!(
            run.fake.unpins.is_empty(),
            "uncovered is not a reason to undo"
        );
        run.at(5.5, Signal::NotSet);
        assert_eq!(run.fake.unpins.len(), 1);
        assert_eq!(run.fake.unpins[0].id, 77);
        assert!(!run.fake.game_topmost);
        assert_eq!(
            run.log.count_at(
                Level::Info,
                "is not always on top any more (the app's signal is off"
            ),
            1
        );
        assert_eq!(run.log.count("made it so 5.5 s before"), 1);
        run.at(6.0, Signal::Absent);
        assert_eq!(run.fake.unpins.len(), 1, "undone once");
    }

    /// An undo Windows refuses is kept and tried again on the next tick (a warning once), until it
    /// takes.
    #[test]
    fn a_refused_undo_is_tried_again() {
        let mut run = in_front();
        run.fake.above = vec![(over(40), "overlay.exe", true)];
        run.on(0.0);
        assert_eq!(run.sup.totals.pinned, 1);
        run.fake.unpin_refused = true;
        run.at(0.5, Signal::NotSet);
        run.at(1.0, Signal::NotSet);
        assert_eq!(run.fake.unpins.len(), 2, "tried again");
        assert!(run.fake.game_topmost);
        assert_eq!(run.log.count_at(Level::Warn, "not undone"), 1);
        assert_eq!(run.log.count_at(Level::Debug, "not undone"), 1);
        run.fake.unpin_refused = false;
        run.at(1.5, Signal::NotSet);
        assert_eq!(run.fake.unpins.len(), 3);
        assert!(!run.fake.game_topmost);
        run.at(2.0, Signal::NotSet);
        assert_eq!(run.fake.unpins.len(), 3, "done: not again");
    }

    /// The game leaving the front, or its window changing or gone: undone, on the window it made
    /// so.
    #[test]
    fn the_games_always_on_top_is_undone_when_it_leaves_the_front_or_its_window_changes() {
        for (case, change) in [
            ("the game left the front", 0),
            ("the game's window changed", 1),
            ("the game's window is gone", 2),
        ] {
            let mut run = in_front();
            run.fake.above = vec![(over(40), "overlay.exe", true)];
            run.on(0.0);
            assert_eq!(run.sup.totals.pinned, 1, "{case}");
            match change {
                0 => {
                    run.fake.obs.foreground = Foreground::Other {
                        window: 5,
                        exe: "notepad.exe".into(),
                    }
                }
                1 => run.fake.obs.window.as_mut().unwrap().id = 78,
                _ => run.fake.obs.window = None,
            }
            run.on(0.5);
            assert_eq!(run.fake.unpins.len(), 1, "{case}");
            assert_eq!(run.fake.unpins[0].id, 77, "{case}: the window it made so");
            assert_eq!(run.log.count(&format!("any more ({case}")), 1, "{case}");
            run.on(1.0);
            assert_eq!(run.fake.unpins.len(), 1, "{case}: once");
        }
    }

    /// A game always on top by itself is never made so, nor undone: HWND_TOP raises it among the
    /// windows always on top.
    #[test]
    fn a_game_always_on_top_by_itself_is_never_undone() {
        let mut run = in_front();
        run.fake.game_topmost = true;
        run.fake.above = vec![(over(40), "overlay.exe", true)];
        run.on(0.0);
        assert_eq!(run.fake.raises.len(), 1);
        assert_eq!(run.fake.raises[0].1, Lift::Top);
        run.fake.obs.foreground = Foreground::Other {
            window: 5,
            exe: "notepad.exe".into(),
        };
        run.on(0.5);
        run.at(1.0, Signal::NotSet);
        assert!(run.fake.unpins.is_empty());
        assert!(run.fake.game_topmost);
        assert_eq!(run.sup.totals.pinned, 0);
    }

    /// Windows above the game that take no click there are not covers: hidden, cloaked,
    /// click-through, the game's own, or beside it.
    #[test]
    fn windows_that_take_no_click_over_the_game_are_not_covers() {
        let mut run = in_front();
        run.game(&[10, 11], true);
        let passed = [
            Above {
                visible: false,
                ..over(40)
            },
            Above {
                cloaked: true,
                ..over(42)
            },
            Above {
                click_through: true,
                ..over(43)
            },
            over(10),
            over(11),
            Above {
                overlap: 0,
                ..over(44)
            },
        ];
        for above in &passed {
            assert!(!over_game(above, &[10, 11]), "{above:?}");
        }
        assert!(over_game(&over(45), &[10, 11]));
        run.fake.above = passed.iter().map(|a| (*a, "x.exe", false)).collect();
        run.on_through(0.0, 2.0);
        assert!(run.fake.raises.is_empty());
    }

    /// While not allowed, nothing is looked at or raised; nor while the game is not in front; nor
    /// when the signal read again right before the raise is off.
    #[test]
    fn nothing_is_raised_while_not_allowed_or_not_in_front() {
        let mut run = in_front();
        run.fake.above = vec![(over(40), "Telegram.exe", false)];
        run.at(0.0, Signal::NotSet);
        run.at(0.5, Signal::Absent);
        assert_eq!(run.fake.coverings, 0);
        run.fake.obs.foreground = Foreground::Other {
            window: 5,
            exe: "notepad.exe".into(),
        };
        run.on(1.0);
        assert_eq!(run.fake.coverings, 0);
        run.fake.obs.foreground = Foreground::Game;
        run.fake.obs.window.as_mut().unwrap().minimized = true;
        run.on(2.0);
        assert_eq!(run.fake.coverings, 0);
        run.fake.obs.window.as_mut().unwrap().minimized = false;
        run.fake.rereads.push_back(Signal::NotSet);
        run.on(3.0);
        assert_eq!(run.fake.coverings, 1);
        assert!(run.fake.raises.is_empty());
    }

    /// A cover that stays is not fought every tick: raises 1 s apart, doubling, at most 10 s. A
    /// look with nothing over the game starts the count over; the cover back, it is raised at once.
    #[test]
    fn raises_back_off_while_the_cover_stays() {
        let mut run = in_front();
        run.fake.above = vec![(over(40), "Telegram.exe", false)];
        run.on_through(0.0, 25.0);
        assert_eq!(run.fake.raises.len(), 6, "at 0, 1, 3, 7, 15 and 25 s");
        run.fake.above.clear();
        run.on(25.5);
        run.fake.above = vec![(over(40), "Telegram.exe", false)];
        run.on(26.0);
        assert_eq!(run.fake.raises.len(), 7);
        // The game out of the front starts it over too.
        run.fake.obs.foreground = Foreground::Other {
            window: 5,
            exe: "notepad.exe".into(),
        };
        run.on(26.5);
        run.fake.obs.foreground = Foreground::Game;
        run.on(27.0);
        assert_eq!(run.fake.raises.len(), 8);
    }

    /// A raise Windows refuses is a warning once, then debug; a failed read of what lies above is
    /// said once until it changes.
    #[test]
    fn a_refused_raise_and_an_unread_z_order_are_said() {
        let mut run = in_front();
        run.fake.above = vec![(over(40), "Telegram.exe", false)];
        run.fake.raise_error =
            Some("SetWindowPos refused: Access is denied. (code 0x80070005)".into());
        run.on_through(0.0, 3.0);
        assert_eq!(run.fake.raises.len(), 3);
        assert_eq!(run.sup.totals.raise_refused, 3);
        assert_eq!(
            run.log.count_at(Level::Warn, "failed (raise 1 in a row)"),
            1
        );
        assert_eq!(
            run.log.count_at(Level::Debug, "failed (raise 2 in a row)"),
            1
        );
        run.fake.covering_error = Some("the game's window is gone".into());
        run.on_through(3.5, 5.0);
        assert_eq!(
            run.log.count("what lies over the game's window not read"),
            1
        );
    }

    /// AFKLink's always-on-top window over the game — its pair request, waiting for a person — is
    /// never a cover and never buried: the game is not made always on top over it, a pin is undone
    /// as it comes, and only HWND_TOP over covers not always on top remains. AFKLink's main window
    /// (not always on top) is an ordinary cover.
    #[test]
    fn afklinks_always_on_top_window_is_never_buried() {
        let mut run = in_front();
        let pair_request = (over(50), "AFKLink.exe", true);
        run.fake.above = vec![pair_request];
        run.on_through(0.0, 2.0);
        assert!(run.fake.raises.is_empty());
        assert_eq!(
            run.log
                .count("an always-on-top window of AFKLink's own is over it; nothing to do"),
            1,
            "said once"
        );
        run.fake.above.push((over(40), "overlay.exe", true));
        run.on_through(2.5, 5.0);
        assert!(
            run.fake.raises.is_empty(),
            "never made always on top over it"
        );
        run.fake.above.push((over(41), "Telegram.exe", false));
        run.on(5.5);
        assert_eq!(run.fake.raises, vec![(run.fake.raises[0].0, Lift::Top)]);
        // The pair request answered: the game is made always on top over the other one.
        run.fake.above = vec![(over(40), "overlay.exe", true)];
        run.on(7.0);
        assert_eq!(run.sup.totals.pinned, 1);
        // It comes up again: the pin is undone at once, and nothing is raised over it.
        run.fake.above = vec![pair_request, (over(40), "overlay.exe", true)];
        run.on(7.5);
        assert_eq!(run.fake.unpins.len(), 1);
        assert!(!run.fake.game_topmost);
        assert_eq!(
            run.log
                .count("any more (an always-on-top window of AFKLink's own is over the game"),
            1
        );
        run.on_through(8.0, 20.0);
        assert_eq!(
            run.fake.raises.len(),
            2,
            "nothing raised over the pair request"
        );
        // AFKLink's main window, not always on top, is an ordinary cover.
        let mut run = in_front();
        run.fake.above = vec![(over(50), "AFKLink.exe", false)];
        run.on(0.0);
        assert_eq!(run.fake.raises.len(), 1);
        assert_eq!(run.fake.raises[0].1, Lift::Top);
    }

    /// The overlap of two frames: shared pixels; none for frames apart, touching edges, or an
    /// empty or inverted frame.
    #[test]
    fn frames_overlap_by_their_shared_pixels() {
        let game = Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        assert_eq!(game.area(), 1920 * 1080);
        assert_eq!(game.overlap(game), 1920 * 1080);
        let corner = Rect {
            left: 1820,
            top: 980,
            right: 2020,
            bottom: 1180,
        };
        assert_eq!(game.overlap(corner), 100 * 100, "partly over it");
        assert_eq!(corner.overlap(game), 100 * 100);
        let beside = Rect {
            left: 1920,
            top: 0,
            right: 2400,
            bottom: 1080,
        };
        assert_eq!(game.overlap(beside), 0, "touching is not over");
        let empty = Rect {
            left: 100,
            top: 100,
            right: 100,
            bottom: 500,
        };
        assert_eq!(empty.area(), 0);
        assert_eq!(game.overlap(empty), 0);
        let inverted = Rect {
            left: 500,
            top: 500,
            right: 100,
            bottom: 100,
        };
        assert_eq!(inverted.area(), 0);
        assert_eq!(game.overlap(inverted), 0);
        let far = Rect {
            left: i32::MIN,
            top: i32::MIN,
            right: i32::MAX,
            bottom: i32::MAX,
        };
        assert_eq!(game.overlap(far), 1920 * 1080, "no overflow");
        assert!(far.area() > 0);
    }

    /// The key-assisted rung counts on its own in the summary, and with SetForegroundWindow in the
    /// state file the app reads.
    #[test]
    fn the_key_assisted_rung_is_counted_and_said() {
        let mut run = Run::new();
        run.game(&[10], true);
        run.fake.obs.foreground = Foreground::Other {
            window: 5,
            exe: "explorer.exe".into(),
        };
        run.fake.focus_works = Some(FocusMethod::KeyThenSetForeground);
        run.on(0.0);
        assert_eq!(run.sup.totals.focus_key, 1);
        assert_eq!(
            run.log.count(
                "focus back on the game via an unassigned key (0xE8) and SetForegroundWindow"
            ),
            1
        );
        let state = run.sup.state_file(
            run.t0 + Duration::from_secs(1),
            SystemTime::UNIX_EPOCH + Duration::from_secs(1_790_000_000),
            7,
            true,
        );
        assert_eq!(state.focus_set_foreground, 1);
        assert_eq!(state.focus_uia, 0);
    }

    /// A scripted ladder: what each step answers, and the order the steps were asked in.
    #[derive(Default)]
    struct Ladder {
        /// What each look before a rung answers, in turn; none left: fine.
        stills: std::collections::VecDeque<Result<(), String>>,
        /// What each SetForegroundWindow answers, in turn; none left: refused.
        set: std::collections::VecDeque<Answer>,
        key: Option<String>,
        front: Option<Result<Option<FrontProcess>, String>>,
        /// What SetFocus answers; `None`: UI Automation did not start.
        uia: Option<Result<bool, String>>,
        /// The game's window is minimized: restored first.
        minimized: bool,
        calls: Vec<&'static str>,
    }

    impl FocusSteps for Ladder {
        fn still(&mut self) -> Result<(), String> {
            self.calls.push("still");
            self.stills.pop_front().unwrap_or(Ok(()))
        }
        fn restore(&mut self) -> Option<String> {
            self.minimized.then(|| {
                self.calls.push("restore");
                "restored (ShowWindowAsync=true)".to_owned()
            })
        }
        fn set_foreground(&mut self) -> Answer {
            self.calls.push("set");
            self.set.pop_front().unwrap_or(Answer {
                granted: false,
                in_front: false,
            })
        }
        fn unassigned_key(&mut self) -> Result<bool, String> {
            self.calls.push("key");
            self.key.clone().map_or(Ok(false), Err)
        }
        fn front_process(&mut self) -> Result<Option<FrontProcess>, String> {
            self.calls.push("front");
            self.front.clone().unwrap_or(Ok(None))
        }
        fn uia_set_focus(&mut self) -> Option<Result<bool, String>> {
            self.calls.push("uia");
            self.uia.clone()
        }
    }

    /// The steps that act, in order: the looks between them left out.
    fn acts(ladder: &Ladder) -> Vec<&'static str> {
        ladder
            .calls
            .iter()
            .copied()
            .filter(|&c| c != "still")
            .collect()
    }

    fn front(suspended_threads: u32, threads: u32) -> FrontProcess {
        FrontProcess {
            pid: 812,
            exe: "SearchHost.exe".into(),
            suspended_threads,
            threads,
        }
    }

    const IN_FRONT: Answer = Answer {
        granted: true,
        in_front: true,
    };

    #[test]
    fn the_ladder_stops_at_the_first_rung_that_brings_the_game_forward() {
        let mut first = Ladder::default();
        first.set.push_back(IN_FRONT);
        let outcome = focus_ladder(&mut first, Vec::new());
        assert_eq!(outcome.method, Some(FocusMethod::SetForeground));
        assert_eq!(first.calls, ["set"]);
        assert_eq!(outcome.detail, "SetForegroundWindow=true, in front");

        let mut second = Ladder::default();
        second.set.push_back(Answer {
            granted: false,
            in_front: false,
        });
        second.set.push_back(IN_FRONT);
        let outcome = focus_ladder(&mut second, Vec::new());
        assert_eq!(outcome.method, Some(FocusMethod::KeyThenSetForeground));
        assert_eq!(second.calls, ["set", "still", "key", "set"]);
        assert!(
            outcome
                .detail
                .contains("key 0xE8 sent, SetForegroundWindow=true, in front"),
            "{}",
            outcome.detail
        );

        let mut third = Ladder {
            front: Some(Ok(Some(front(3, 40)))),
            uia: Some(Ok(true)),
            ..Ladder::default()
        };
        let outcome = focus_ladder(&mut third, Vec::new());
        assert_eq!(outcome.method, Some(FocusMethod::Uia));
        assert_eq!(
            third.calls,
            ["set", "still", "key", "set", "front", "still", "uia"]
        );
    }

    /// The signal gone or another window in front: the ladder stops before the key, or before UI
    /// Automation, and says why.
    #[test]
    fn the_ladder_looks_again_before_the_key_and_before_ui_automation() {
        let mut before_key = Ladder::default();
        before_key
            .stills
            .push_back(Err("another window has the front now".into()));
        let outcome = focus_ladder(&mut before_key, Vec::new());
        assert_eq!(outcome.method, None);
        assert_eq!(acts(&before_key), ["set"], "no key pressed");
        assert!(
            outcome
                .detail
                .ends_with("stopped before the key 0xE8: another window has the front now"),
            "{}",
            outcome.detail
        );

        let mut before_uia = Ladder {
            uia: Some(Ok(true)),
            ..Ladder::default()
        };
        before_uia.stills.push_back(Ok(()));
        before_uia
            .stills
            .push_back(Err("the app's signal went off: not set".into()));
        let outcome = focus_ladder(&mut before_uia, Vec::new());
        assert_eq!(outcome.method, None);
        assert_eq!(acts(&before_uia), ["set", "key", "set", "front"], "no UIA");
        assert!(
            outcome
                .detail
                .ends_with("stopped before UI Automation: the app's signal went off: not set"),
            "{}",
            outcome.detail
        );
    }

    /// The key not sent (the input desktop is another, SendInput blocked): SetForegroundWindow is
    /// not asked again for nothing, and UI Automation still is. Its release needing a second try is
    /// said.
    #[test]
    fn a_key_not_sent_skips_the_second_call_and_goes_on() {
        let mut ladder = Ladder {
            key: Some("SendInput inserted 0 of 2 events".into()),
            uia: Some(Ok(false)),
            ..Ladder::default()
        };
        let outcome = focus_ladder(&mut ladder, Vec::new());
        assert_eq!(outcome.method, None);
        assert_eq!(acts(&ladder), ["set", "key", "front", "uia"]);
        assert_eq!(
            outcome.detail,
            "SetForegroundWindow=false, not in front; key 0xE8 not sent (SendInput inserted 0 of \
             2 events): SetForegroundWindow not asked again; UI Automation SetFocus ok, not in \
             front"
        );

        struct Resent(Ladder);
        impl FocusSteps for Resent {
            fn still(&mut self) -> Result<(), String> {
                self.0.still()
            }
            fn restore(&mut self) -> Option<String> {
                self.0.restore()
            }
            fn set_foreground(&mut self) -> Answer {
                self.0.set_foreground()
            }
            fn unassigned_key(&mut self) -> Result<bool, String> {
                Ok(true)
            }
            fn front_process(&mut self) -> Result<Option<FrontProcess>, String> {
                self.0.front_process()
            }
            fn uia_set_focus(&mut self) -> Option<Result<bool, String>> {
                self.0.uia_set_focus()
            }
        }
        let mut resent = Resent(Ladder::default());
        let outcome = focus_ladder(&mut resent, Vec::new());
        assert!(
            outcome
                .detail
                .contains("key 0xE8 sent (its release once more)"),
            "{}",
            outcome.detail
        );
    }

    /// The field's stuck case: a suspended process's window in front. UI Automation would wait out
    /// its timeout every try; it is skipped and the reason said. Only a process with every thread
    /// suspended counts; one that cannot be read is asked as before.
    #[test]
    fn ui_automation_is_skipped_only_when_the_front_process_is_suspended() {
        let mut stuck = Ladder {
            front: Some(Ok(Some(front(41, 41)))),
            uia: Some(Err("0x800705B4".into())),
            ..Ladder::default()
        };
        let outcome = focus_ladder(&mut stuck, Vec::new());
        assert_eq!(outcome.method, None);
        assert_eq!(acts(&stuck), ["set", "key", "set", "front"], "no UIA");
        assert!(
            outcome.detail.contains(
                "UI Automation skipped: the window in front belongs to a suspended process \
                 (SearchHost.exe, pid 812, 41/41 threads suspended)"
            ),
            "{}",
            outcome.detail
        );

        for (front, why) in [
            (Ok(Some(front(40, 41))), "one thread runs"),
            (Ok(Some(front(0, 0))), "no threads read"),
            (Ok(None), "no window in front"),
            (
                Err("NtQuerySystemInformation: 0xC0000004".into()),
                "not read",
            ),
        ] {
            let mut ladder = Ladder {
                front: Some(front),
                uia: Some(Err("0x800705B4".into())),
                ..Ladder::default()
            };
            let outcome = focus_ladder(&mut ladder, Vec::new());
            assert_eq!(acts(&ladder).last(), Some(&"uia"), "{why}");
            assert!(
                outcome
                    .detail
                    .contains("UI Automation SetFocus: 0x800705B4"),
                "{why}"
            );
        }
        let mut unavailable = Ladder::default();
        let outcome = focus_ladder(&mut unavailable, Vec::new());
        assert!(
            outcome.detail.ends_with("UI Automation unavailable"),
            "{}",
            outcome.detail
        );
    }

    /// The game's own process in front with its bound window minimized: focus may be asked, the
    /// window is restored first and brought forward. Not minimized, nothing is asked.
    #[test]
    fn a_minimized_game_whose_process_has_the_front_is_restored() {
        assert_eq!(front_allows(&Foreground::Game, true), Ok(()));
        assert!(front_allows(&Foreground::Game, false)
            .is_err_and(|e| e.contains("the game's process has the front")));
        let mut ladder = Ladder {
            minimized: true,
            ..Ladder::default()
        };
        ladder.set.push_back(IN_FRONT);
        let outcome = focus_ladder(&mut ladder, Vec::new());
        assert_eq!(outcome.method, Some(FocusMethod::SetForeground));
        assert_eq!(ladder.calls, ["restore", "set"]);
        assert_eq!(
            outcome.detail,
            "restored (ShowWindowAsync=true); SetForegroundWindow=true, in front"
        );
    }

    /// Focus is asked only with another program's window in front, or to restore the game; never
    /// with AFKLink, a menu, no window or an unreadable one in front.
    #[test]
    fn the_front_allows_focus_only_from_another_window_or_to_restore_the_game() {
        let other = Foreground::Other {
            window: 5,
            exe: "SearchHost.exe".into(),
        };
        assert_eq!(front_allows(&other, false), Ok(()));
        for refused in [
            Foreground::Nothing,
            Foreground::AfkLink {
                exe: "AFKLink.exe".into(),
            },
            Foreground::Menu {
                exe: "explorer.exe".into(),
            },
            Foreground::Unreadable {
                window: 4,
                error: "denied".into(),
            },
        ] {
            assert!(front_allows(&refused, true).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn the_state_file_says_what_the_app_shows() {
        let mut run = Run::new();
        run.on(0.0);
        let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(1_790_000_000);
        let state = run
            .sup
            .state_file(run.t0 + Duration::from_secs(5), wall, 7, true);
        assert_eq!(state.state, HelperState::Launching);
        assert_eq!(state.launches, 1);
        assert_eq!(state.updated_ms - state.since_ms, 5000);
        let parsed = StateFile::parse(serde_json::to_string(&state).unwrap().as_bytes()).unwrap();
        assert_eq!(parsed, state);
        assert!(serde_json::to_string(&state)
            .unwrap()
            .contains("\"state\":\"launching\""));
        assert!(StateFile::parse(b"{}").is_err());
    }

    /// Closing a hung game writes no state an app built before it cannot read: the state is
    /// `launching`, the reason says what goes on.
    #[test]
    fn the_closing_is_a_state_older_apps_read() {
        let mut run = Run::new();
        run.launched_and_running(99.5);
        run.game(&[11], false);
        run.on_through(100.0, 130.0);
        let state = run.sup.state_file(
            run.t0 + Duration::from_secs(130),
            SystemTime::UNIX_EPOCH + Duration::from_secs(1_790_000_000),
            7,
            true,
        );
        let json = serde_json::to_string(&state).unwrap();
        assert!(json.contains("\"state\":\"launching\""), "{json}");
        assert!(
            state.reason.contains("closing the hung game"),
            "{}",
            state.reason
        );
        for known in [
            "idle",
            "waiting",
            "launching",
            "running",
            "gave_up",
            "needs_setup",
        ] {
            let other = json.replace("\"launching\"", &format!("\"{known}\""));
            assert!(StateFile::parse(other.as_bytes()).is_ok(), "{known}");
        }
    }

    /* ── «Игра запускается»: launch_pending ─────────────────────────────────────────────────── */

    fn pending_in_file(run: &Run, secs: f64) -> bool {
        run.sup
            .state_file(
                run.t0 + Duration::from_secs_f64(secs),
                SystemTime::UNIX_EPOCH + Duration::from_secs(1_790_000_000),
                7,
                true,
            )
            .launch_pending
    }

    /// Scryde's game launched by the helper: pending from the launch — the loader, then the
    /// `.bin` without its window — until the window is up; said once each way, and written at once.
    #[test]
    fn a_launch_of_the_helpers_is_pending_until_the_games_window_comes() {
        let mut run = Run::new();
        run.on(0.0);
        assert!(
            run.sup.launch_pending(),
            "launched; its process not seen yet"
        );
        assert!(pending_in_file(&run, 0.0));
        assert!(run.sup.take_dirty(), "written at once");
        run.game_with_loader(&[10], &[], false);
        run.on(0.5);
        run.game_with_loader(&[10], &[11], false);
        run.on(1.5);
        run.game_with_loader(&[], &[11], false);
        run.on_through(5.0, 8.5);
        assert!(
            run.sup.launch_pending(),
            "the .bin runs, its window not yet"
        );
        run.game(&[11], true);
        run.on(9.0);
        assert!(!run.sup.launch_pending());
        assert!(!pending_in_file(&run, 9.0));
        assert_eq!(
            run.log
                .count_at(Level::Info, "launch pending on (launched pid 1001"),
            1
        );
        assert_eq!(
            run.log.count(
                "launch pending off (the game's window is up, 9.0 s after the helper's launch)"
            ),
            1
        );
        // Closed by the user after a normal run: gone, then launched again — pending again.
        run.on_through(9.5, 80.0);
        run.game(&[], false);
        run.on(80.5);
        assert_eq!(run.fake.launches.len(), 2);
        assert!(run.sup.launch_pending());
        assert_eq!(run.log.count("launch pending on"), 2);
    }

    /// A game started by hand is not a launch of the helper's while its window has not come. Once
    /// its window was up and went, its process lingering, the helper launches it again either way
    /// — once it is gone, or after closing it as hung — so the viewer is told the game is starting
    /// from then on, through the helper's own launch.
    #[test]
    fn a_game_started_by_hand_is_not_pending_but_its_restart_is() {
        let mut run = Run::new();
        run.game(&[11], false);
        run.on_through(0.0, 20.0);
        assert!(run.fake.launches.is_empty());
        assert!(
            !run.sup.launch_pending(),
            "started by hand, its window not up yet"
        );
        assert_eq!(run.log.count("launch pending"), 0);
        run.game(&[11], true);
        run.on_through(20.5, 99.5);
        // Closed by hand: the `.bin` lives on 9 s without its window.
        run.game(&[11], false);
        run.on(100.0);
        assert!(run.sup.launch_pending(), "its window gone, a restart ahead");
        assert_eq!(
            run.log.count_at(
                Level::Info,
                "launch pending on (its window is gone 0.0 s while its process (pid 11) runs: the \
                 helper closes it as hung at 30.0 s and launches it again (not launched by the \
                 helper this session: launched as soon as it is gone))"
            ),
            1
        );
        run.on_through(100.5, 108.5);
        assert!(run.sup.launch_pending());
        // Gone: the session's first launch, at once — pending on without a break.
        run.game(&[], false);
        run.on(109.0);
        assert_eq!(run.fake.launches.len(), 1);
        assert!(run.sup.launch_pending());
        assert_eq!(run.log.count("launch pending on"), 1);
        assert_eq!(run.log.count("launch pending off"), 0);
    }

    /// A start that fails stops being pending: not during the pause before the next launch, and
    /// pending again only from that launch.
    #[test]
    fn a_failed_start_ends_the_pending_launch_until_the_next_one() {
        let mut run = Run::new();
        run.on(0.0);
        run.game(&[10], false);
        run.on(1.0);
        assert!(run.sup.launch_pending());
        // Gone 10 s after the launch without its window: a failed start, a 30 s pause.
        run.game(&[], false);
        run.on(10.0);
        assert!(!run.sup.launch_pending());
        assert_eq!(
            run.log
                .count("launch pending off (no launch of the helper's this session waits"),
            1
        );
        run.on_through(10.5, 39.5);
        assert!(
            !run.sup.launch_pending(),
            "the pause before the next launch"
        );
        run.on(40.0);
        assert_eq!(run.fake.launches.len(), 2);
        assert!(run.sup.launch_pending());
    }

    /// A launch with no window by 120 s, its loader gone, is closed as hung: still pending while it
    /// is closed — a launch follows — then not during the pause its failed start brings, and
    /// pending again from the next launch.
    #[test]
    fn a_launch_closed_as_hung_stays_pending_until_its_failed_start() {
        let mut run = Run::new();
        run.on(0.0);
        run.game(&[11], false);
        run.on_through(0.5, 119.5);
        assert!(run.sup.launch_pending());
        run.on(120.0);
        assert_eq!(run.fake.closes, vec![vec![11]]);
        assert!(run.sup.launch_pending());
        assert!(pending_in_file(&run, 120.0));
        let (pending, why) = run
            .sup
            .launch_pending_now(run.t0 + Duration::from_secs(125));
        assert!(pending);
        assert!(
            why.starts_with(
                "closing the hung game: after WM_CLOSE (5.0 s ago), then launching it again \
                 (failed start 1 of 3 in a row for the helper's launch (pid 1001, 120.0 s before \
                 the game went): launched again once it is gone, not before 25.0 s from now (the \
                 pause after 1 failed start(s) in a row: 30.0 s from when it counts as gone); not \
                 pending while it waits)"
            ),
            "{why}"
        );
        assert_eq!(run.log.count("launch pending off"), 0);
        // Gone: the failed start — the pause, 30 s from the closing, not pending.
        run.game(&[], false);
        run.on(121.0);
        assert_eq!(run.sup.period.failed_starts, 1);
        assert!(!run.sup.launch_pending());
        assert_eq!(
            run.log
                .count("launch pending off (no launch of the helper's this session waits"),
            1
        );
        run.on_through(121.5, 149.5);
        assert_eq!(run.fake.launches.len(), 1);
        run.on(150.0);
        assert_eq!(run.fake.launches.len(), 2);
        assert!(run.sup.launch_pending());
    }

    /// A crash report: the game's window went, its process stayed. Pending from
    /// that look — through the 30 s count, `WM_CLOSE`, TerminateProcess — into the helper's own
    /// launch after it, with no «off» between: the viewer reads «Игра запускается» throughout.
    #[test]
    fn a_lost_window_is_pending_while_the_helper_closes_and_launches_the_game_again() {
        let mut run = Run::new();
        run.launched_and_running(99.5);
        run.game(&[11], false);
        run.on(100.0);
        assert!(run.sup.launch_pending());
        assert!(pending_in_file(&run, 100.0));
        assert_eq!(
            run.log.count_at(
                Level::Info,
                "launch pending on (its window is gone 0.0 s while its process (pid 11) runs: the \
                 helper closes it as hung at 30.0 s and launches it again (a normal run of 100.0 s \
                 after the helper's launch: launched as soon as it is gone))"
            ),
            1
        );
        run.on_through(100.5, 139.5);
        assert_eq!(run.fake.closes.len(), 1);
        assert!(run.sup.launch_pending(), "after WM_CLOSE");
        assert_eq!(
            run.log.count_at(
                Level::Debug,
                "closing: integrity level of pid 11: medium (0x2000)"
            ),
            1
        );
        run.on(140.0);
        assert_eq!(run.fake.terminated, vec![11]);
        assert!(run.sup.launch_pending(), "after TerminateProcess");
        run.game(&[], false);
        run.on(140.5);
        assert_eq!(run.fake.launches.len(), 2);
        assert!(run.sup.launch_pending(), "the new launch's own");
        // On at the launch, off at its window (9 s), on when it went: nothing between.
        assert_eq!(run.log.count("launch pending on"), 2);
        assert_eq!(run.log.count("launch pending off"), 1);
    }

    /// `WM_CLOSE` to «Scryde Crash Report» refused (access
    /// denied) — TerminateProcess still follows, so still pending, the refusal said with the
    /// window's thread and whether Windows takes it for hung. The viewer leaving first, nothing is
    /// ended and not pending; the next session starts the count over (said, with how long the
    /// window has been gone), pending at once, and the game is ended and launched again.
    #[test]
    fn a_crash_report_refusing_wm_close_is_pending_until_terminated_across_sessions() {
        let mut run = Run::new();
        run.fake.close_refused = Some(
            "Access is denied. (0x80070005); the window's thread 7 of pid 11, IsHungAppWindow: no"
                .into(),
        );
        run.launched_and_running(99.5);
        run.game(&[11], false);
        run.on_through(100.0, 130.0);
        assert_eq!(run.fake.closes.len(), 1);
        assert_eq!(
            run.log.count_at(
                Level::Warn,
                "(class \"#32770\", title \"Scryde Crash Report\"): not posted (Access is denied. \
                 (0x80070005); the window's thread 7 of pid 11, IsHungAppWindow: no)"
            ),
            1
        );
        assert!(run.sup.launch_pending(), "TerminateProcess still follows");
        // The viewer leaves a second later, before TerminateProcess.
        run.at(131.0, Signal::NotSet);
        assert!(!run.sup.launch_pending());
        assert_eq!(
            run.log.count("launch pending off (not allowed by the app)"),
            1
        );
        for s in 132..=600 {
            run.at(f64::from(s), Signal::NotSet);
        }
        assert!(run.fake.terminated.is_empty());
        // The next session: the same process, still without its window.
        run.on(601.0);
        assert_eq!(
            run.log.count_at(
                Level::Debug,
                "the window of pid 11 has been gone 501.0 s (as far as the helper saw); the count \
                 toward closing it starts over: a new session — someone at the PC may be at it"
            ),
            1
        );
        assert_eq!(
            run.log
                .count("counted from now; gone 501.0 s in all (since an earlier session or count)"),
            1
        );
        assert!(
            run.sup.launch_pending(),
            "pending from the session's first look"
        );
        run.on_through(601.5, 630.5);
        assert_eq!(run.fake.closes.len(), 1, "the count starts over");
        run.on_through(631.0, 641.0);
        assert_eq!(run.fake.closes.len(), 2);
        assert_eq!(run.fake.terminated, vec![11]);
        assert!(run.sup.launch_pending());
        run.game(&[], false);
        run.on(641.5);
        assert_eq!(run.fake.launches.len(), 2);
        assert!(run.sup.launch_pending());
        // The window back: the next session does not say a lost window.
        run.game(&[12], true);
        run.on(650.0);
        run.at(651.0, Signal::NotSet);
        run.on(652.0);
        assert_eq!(run.log.count("the window of pid"), 1);
    }

    /// A lost window whose closing would be the last failed start allowed — the helper gives up
    /// then, nothing launched after it — is not pending: «Игра запускается» would be untrue.
    #[test]
    fn a_lost_window_whose_closing_would_give_up_is_not_pending() {
        let mut run = Run::new();
        let mut t = 0.0;
        for n in 1..=MAX_FAILED_STARTS {
            while run.fake.launches.len() < n as usize {
                run.on(t);
                t += 0.5;
            }
            run.game(&[11], true);
            run.on_through(t + 0.5, t + 7.5);
            // Crashed 8 s after its launch, the report staying.
            run.game(&[11], false);
            run.on_through(t + 8.0, t + 20.0);
            let (pending, why) = run
                .sup
                .launch_pending_now(run.t0 + Duration::from_secs_f64(t + 20.0));
            assert_eq!(pending, n < MAX_FAILED_STARTS, "crash {n}: {why}");
            assert_eq!(run.sup.launch_pending(), pending, "crash {n}");
            if n == MAX_FAILED_STARTS {
                assert!(
                    why.contains(
                        "as failed start 3 of 3 in a row: the helper gives up then and launches \
                         nothing more this session"
                    ),
                    "{why}"
                );
            }
            run.on_through(t + 20.5, t + 38.0);
            assert_eq!(run.fake.closes.len(), n as usize);
            assert_eq!(run.sup.launch_pending(), pending, "closing {n}");
            run.game(&[], false);
            t += 38.5;
            run.on(t);
            t += 0.5;
        }
        assert_eq!(run.sup.state(), HelperState::GaveUp);
        assert!(!run.sup.launch_pending());
        assert_no_drift(&run);
    }

    const DRIFT: &str = "launch pending goes off without the launch it promised";

    fn assert_no_drift(run: &Run) {
        assert_eq!(run.log.count_at(Level::Warn, DRIFT), 0);
    }

    /// The `launch pending` lines in order, each cut to `width` characters after the word.
    fn pending_lines(run: &Run, width: usize) -> Vec<String> {
        run.log
            .0
            .iter()
            .filter_map(|(_, l)| l.strip_prefix("launch pending "))
            .map(|l| l.chars().take(width).collect())
            .collect()
    }

    /// After failed starts, a game started by hand whose window went is launched again when the
    /// pause after them allows — as `next_launch_at` counts it, from when its window went — and
    /// `launch_pending` says so: on from the window's going, on through a launch the pause
    /// already allows (1 failed start), off for what is left of a longer one (2).
    #[test]
    fn a_hand_started_game_after_failed_starts_is_launched_when_the_pause_allows() {
        let mut run = Run::new();
        run.on(0.0);
        run.game(&[10], true);
        run.on(1.0);
        // Crashed: failed start 1, the next launch at 40 s.
        run.game(&[], false);
        run.on(10.0);
        assert_eq!(run.sup.period.failed_starts, 1);
        // Started by hand meanwhile; its window up, then gone, its process staying.
        run.game(&[20], false);
        run.on(12.0);
        run.game(&[20], true);
        run.on(15.0);
        run.game(&[20], false);
        run.on(20.0);
        let (pending, why) = run.sup.launch_pending_now(run.t0 + Duration::from_secs(20));
        assert!(pending);
        assert!(
            why.ends_with(
                "(not launched by the helper this session: launched again once it is gone, not \
                 before 30.0 s from now (the pause after 1 failed start(s) in a row: 30.0 s from \
                 when it counts as gone); not pending while it waits)"
            ),
            "{why}"
        );
        run.on_through(20.5, 50.0);
        assert_eq!(run.fake.closes.len(), 1);
        // Gone at 51 s: the pause (30 s from 20 s) is over — launched at once, pending throughout.
        run.game(&[], false);
        run.on(51.0);
        assert_eq!(run.fake.launches.len(), 2);
        assert!(run.sup.launch_pending());

        // That launch crashes too: failed start 2, the next launch at 120 s.
        run.game(&[30], true);
        run.on(52.0);
        run.game(&[], false);
        run.on(60.0);
        assert_eq!(run.sup.period.failed_starts, 2);
        run.game(&[40], false);
        run.on(62.0);
        run.game(&[40], true);
        run.on(65.0);
        run.game(&[40], false);
        run.on(70.0);
        let (pending, why) = run.sup.launch_pending_now(run.t0 + Duration::from_secs(70));
        assert!(pending);
        assert!(
            why.contains(
                "not before 60.0 s from now (the pause after 2 failed start(s) in a row: 60.0 s"
            ),
            "{why}"
        );
        run.on_through(70.5, 100.0);
        assert_eq!(run.fake.closes.len(), 2);
        // Gone at 101 s: 60 s from 70 s is 130 s — not pending meanwhile, launched then.
        run.game(&[], false);
        run.on_through(101.0, 129.5);
        assert_eq!(run.fake.launches.len(), 2);
        assert!(!run.sup.launch_pending());
        run.on(130.0);
        assert_eq!(run.fake.launches.len(), 3);
        assert!(run.sup.launch_pending());
        assert_eq!(
            pending_lines(&run, 32),
            vec![
                "on (launched pid 1001 0.0 s ago,",
                "off (the game's window is up, 1.",
                "on (its window is gone 0.0 s whi",
                "off (the game's window is up, 1.",
                "on (its window is gone 0.0 s whi",
                "off (no launch of the helper's t",
                "on (launched pid 1003 0.0 s ago,",
            ]
        );
        assert_no_drift(&run);
    }

    /// TerminateProcess went through and the game outlives its grace after it: nothing more is
    /// tried, so nothing is pending — not «Игра запускается» for ever. Gone at last, it is
    /// launched again, pending from that launch.
    #[test]
    fn a_game_that_outlives_terminate_process_is_no_longer_pending() {
        let mut run = Run::new();
        run.launched_and_running(99.5);
        run.fake.terminate_reply = Some(TerminateOutcome::Requested);
        run.game(&[11], false);
        run.on_through(100.0, 149.5);
        assert_eq!(run.fake.terminated, vec![11]);
        assert!(run.sup.launch_pending(), "within the grace after it");
        run.on(150.0);
        assert!(!run.sup.launch_pending());
        assert_eq!(
            run.log.count(
                "launch pending off (the hung game still runs 10.0 s after TerminateProcess: \
                 nothing more is tried"
            ),
            1
        );
        run.on_through(150.5, 300.0);
        assert!(!run.sup.launch_pending());
        assert_eq!(run.log.count("launch pending off"), 2);
        run.game(&[], false);
        run.on(300.5);
        assert_eq!(run.fake.launches.len(), 2);
        assert!(run.sup.launch_pending());
        assert_no_drift(&run);
    }

    /// A launch exe started after the window went holds the closing off while it runs: pending,
    /// saying so, up to the bound a loader gets ([`LAUNCHER_WAIT_MAX`]) — then not, for as long as
    /// it runs. Gone, the closing is due again 30 s after it, and pending with it.
    #[test]
    fn a_lost_window_held_off_by_a_loader_is_pending_only_up_to_the_loaders_bound() {
        let mut run = Run::new();
        run.launched_and_running(99.5);
        run.game(&[11], false);
        run.on_through(100.0, 109.5);
        assert!(run.sup.launch_pending());
        run.game_with_loader(&[20], &[11], false);
        run.on(110.0);
        let (pending, why) = run
            .sup
            .launch_pending_now(run.t0 + Duration::from_secs(110));
        assert!(pending);
        assert!(
            why.contains(
                "the helper closes it as hung 30.0 s after the launch exe running beside it (pids \
                 [20]) exits and launches it again"
            ),
            "{why}"
        );
        run.on_through(110.5, 699.5);
        assert!(run.sup.launch_pending());
        run.on(700.0);
        assert!(!run.sup.launch_pending());
        assert_eq!(
            run.log.count(
                "launch pending off (its window has been gone 10.0 min while its process (pid 11) \
                 runs, and a launch exe started after it went still runs (pids [20]), past 10.0 \
                 min"
            ),
            1
        );
        run.on_through(700.5, 749.5);
        assert!(run.fake.closes.is_empty());
        // The loader exits: the closing is due 30 s after it.
        run.game(&[11], false);
        run.fake.obs.loader_pids.clear();
        run.on(750.0);
        assert!(run.sup.launch_pending());
        let (_, why) = run
            .sup
            .launch_pending_now(run.t0 + Duration::from_secs(750));
        assert!(
            why.contains(
                "closes it as hung at 30.0 s since it went, and not before 30.0 s after the launch \
                 exe that ran meanwhile exited (0.5 s ago)"
            ),
            "{why}"
        );
        run.on_through(750.5, 779.0);
        assert!(run.fake.closes.is_empty());
        run.on(779.5);
        assert_eq!(run.fake.closes.len(), 1);
        assert!(run.sup.launch_pending());
        assert_no_drift(&run);
    }

    /// The drift guard: pending on for a predicted relaunch, then off with the game gone, nothing
    /// launched and no pause — said once as a warning.
    #[test]
    fn a_predicted_relaunch_that_does_not_come_is_warned_about_once() {
        let mut run = Run::new();
        run.sup.allowed = true;
        run.sup.launch_pending = true;
        run.sup.pending_relaunch = true;
        run.sup.note_launch_pending(run.t0, &mut run.log);
        assert!(!run.sup.launch_pending());
        assert_eq!(run.log.count_at(Level::Warn, DRIFT), 1);
        run.sup.note_launch_pending(run.t0, &mut run.log);
        assert_eq!(run.log.count_at(Level::Warn, DRIFT), 1);
    }

    /// The loader running 10 min without the game's window: given up, and not pending.
    #[test]
    fn a_launch_given_up_on_is_no_longer_pending() {
        let mut run = Run::new();
        run.on(0.0);
        run.game_with_loader(&[10], &[], false);
        for s in 1..=599 {
            run.on(f64::from(s));
        }
        assert!(run.sup.launch_pending());
        run.on(600.0);
        assert_eq!(run.sup.state(), HelperState::GaveUp);
        assert!(!run.sup.launch_pending());
        assert_eq!(run.log.count("launch pending off (given up"), 1);
    }

    /// The session over: not pending, whatever the game does. The next session, the loader still
    /// running and the window not come, keeps the launch (the module's «A launch's fate»): pending
    /// again, nothing launched twice, and not counted among this session's launches.
    #[test]
    fn a_launch_is_pending_only_during_a_session_and_kept_into_the_next() {
        let mut run = Run::new();
        run.on(0.0);
        run.game_with_loader(&[10], &[], false);
        run.on(1.0);
        assert!(run.sup.launch_pending());
        run.at(2.0, Signal::NotSet);
        assert!(!run.sup.launch_pending());
        assert_eq!(
            run.log.count("launch pending off (not allowed by the app)"),
            1
        );
        run.at(3.0, Signal::Absent);
        assert!(!run.sup.launch_pending());
        run.on(4.0);
        assert!(run.sup.launch_pending());
        assert_eq!(
            run.log.count(
                "launch pending on (launched pid 1001 4.0 s ago, its window not up yet (game pids \
                 running: yes)"
            ),
            1
        );
        assert_eq!(run.fake.launches.len(), 1);
        assert_eq!(file_at(&run, 4.0).launches, 0);
    }

    /// `launch_pending` is a field older apps skip and this app reads as `false` from an older
    /// helper: neither fails the file, the format stays 1.
    #[test]
    fn launch_pending_is_read_by_old_and_new_apps_alike() {
        let mut run = Run::new();
        run.on(0.0);
        let state = run.sup.state_file(
            run.t0,
            SystemTime::UNIX_EPOCH + Duration::from_secs(1_790_000_000),
            7,
            true,
        );
        let json = serde_json::to_string(&state).unwrap();
        assert!(json.contains("\"launch_pending\":true"), "{json}");
        assert_eq!(state.format, STATE_FORMAT);
        // An older helper's file: no such field.
        let mut value: serde_json::Value = serde_json::from_str(&json).unwrap();
        value.as_object_mut().unwrap().remove("launch_pending");
        let old = StateFile::parse(value.to_string().as_bytes()).unwrap();
        assert!(!old.launch_pending);
        // A newer helper's file with a field this build does not know: read all the same, as an
        // app built before `launch_pending` reads this one.
        value
            .as_object_mut()
            .unwrap()
            .insert("something_newer".into(), serde_json::json!(1));
        assert!(StateFile::parse(value.to_string().as_bytes()).is_ok());
    }

    /* ── A loader's handover ────────────────────────────────────────────────────────────────── */

    /// The record's launch exe is the loader `ScrydeGame_Lite.exe`; it starts
    /// `ScrydeGame.exe` (an anticheat updater the record does not know) and is gone at the first
    /// look, code 0; that one starts `ScrydeGame.bin` at 4.3 s — a splash first, the game's window
    /// at 17.2 s. For 3.7 s nothing of the game ran: not a failed start — the launch waits for the
    /// handover, pending all along (the viewer's «Игра запускается», never «Игра не запущена»), and
    /// once the `.bin` comes it is the helper's launch as any: pending until its window, surviving
    /// at the minute's mark.
    #[test]
    fn a_loader_handing_over_through_a_process_the_record_does_not_know_is_waited_for() {
        let mut run = Run::with(Record {
            launch_exe: r"C:\Scryde-Client\Scryde\ScrydeGame_Lite.exe".into(),
            window_exe: r"C:\Scryde-Client\Scryde\ScrydeGame.bin".into(),
            ..record()
        });
        // A mark from an earlier run: the launch surviving takes it off, as any of the helper's.
        let previous = StateFile {
            failed_launch_since_ms: Some(WALL_MS - 600_000),
            ..file_at(&Run::new(), 0.0)
        };
        run.sup.carry_over(
            &previous,
            SystemTime::UNIX_EPOCH + Duration::from_millis(WALL_MS),
            &mut run.log,
        );
        run.on(0.0);
        assert_eq!(run.fake.launches.len(), 1);
        assert!(run.sup.launch_pending());
        // The first look after the launch: the loader gone (code 0), nothing of the game runs.
        run.fake.obs.launched_exit = Some((1001, Some(0)));
        run.on(0.5);
        assert!(run.sup.launch_pending());
        assert_eq!(run.sup.state(), HelperState::Launching);
        assert!(
            run.sup
                .reason
                .contains("its handover is waited for, up to 30.0 s for the game's process"),
            "{}",
            run.sup.reason
        );
        assert_eq!(
            run.log.count_at(
                Level::Info,
                "nothing of the game runs 0.5 s after the launch, and the launched loader \
                 ScrydeGame_Lite.exe (pid 1001, exited with code 0) is gone; no process of the \
                 window exe has run since the launch (the loader itself not seen running at a \
                 look) — the loader may be handing over to a process the record does not know: \
                 waiting up to 30.0 s for the game's process before this counts as a failed \
                 start; the launch stays pending, nothing is launched meanwhile"
            ),
            1
        );
        // Nothing of the game for 3.7 s: pending, launching, nothing launched, no failed start.
        let mut t = 1.0;
        while t <= 4.0 {
            run.on(t);
            assert!(run.sup.launch_pending(), "at {t} s");
            assert_eq!(run.sup.state(), HelperState::Launching, "at {t} s");
            t += 0.5;
        }
        // The `.bin`, started by a process the record does not know: the wait ends.
        run.game_with_loader(&[], &[1248], false);
        run.on(4.5);
        assert!(run.sup.launch_pending());
        assert_eq!(
            run.log.count_at(
                Level::Info,
                "the game's process came 4.0 s after the launched loader went (pids [1248], maybe \
                 []; loaders among them []): the wait for the handover ends — the helper's launch \
                 goes on, 4.5 s after it, pending until the game's window"
            ),
            1
        );
        // Its splash — no game window — until 17.2 s: pending, as any launch of the helper's.
        let mut t = 5.0;
        while t <= 17.0 {
            run.on(t);
            assert!(run.sup.launch_pending(), "at {t} s");
            assert_eq!(run.sup.state(), HelperState::Launching, "at {t} s");
            t += 0.5;
        }
        run.game(&[1248], true);
        run.on(17.5);
        assert!(!run.sup.launch_pending());
        assert_eq!(run.sup.state(), HelperState::Running);
        run.on_through(18.0, 60.0);
        assert_eq!(run.fake.launches.len(), 1);
        assert_eq!(run.sup.period.failed_starts, 0);
        assert!(!run.sup.failed_launch());
        assert_eq!(
            run.log.count(
                "failed-launch mark taken off: the helper's launch survived — the game's window \
                 is up 60.0 s after it"
            ),
            1
        );
        assert_eq!(run.log.count_at(Level::Warn, "failed start"), 0);
        assert_eq!(run.log.count("-> waiting"), 0);
        assert_eq!(
            run.log
                .count_at(Level::Info, "launch pending on (launched pid 1001"),
            1
        );
        assert_eq!(
            run.log.count(
                "launch pending off (the game's window is up, 17.5 s after the helper's launch)"
            ),
            1
        );
        assert_eq!(run.log.count("launch pending"), 2);
    }

    /// The loader gone and nothing of the game for 30 s: a failed start then, the game counted gone
    /// at the look that found it gone — the pause runs from there, so the first launch after it is
    /// due as the wait ends. Nothing is launched during a wait, though the 30 s since the launch
    /// pass in it. The second such start pauses 60 s from its look: not pending for the rest.
    #[test]
    fn a_handover_that_never_comes_is_a_failed_start_counted_from_when_the_loader_went() {
        let mut run = Run::new();
        run.on(0.0);
        run.game_with_loader(&[10], &[], false);
        run.on(0.5);
        run.game_with_loader(&[], &[], false);
        run.fake.obs.launched_exit = Some((1001, Some(0)));
        run.on(1.0);
        let mut t = 1.5;
        while t <= 30.5 {
            run.on(t);
            assert!(run.sup.launch_pending(), "at {t} s");
            t += 0.5;
        }
        assert_eq!(run.fake.launches.len(), 1);
        assert_eq!(run.sup.period.failed_starts, 0);
        assert_eq!(run.log.count("the next launch in"), 0);
        assert_eq!(
            run.log.count(
                "no process of the window exe has run since the launch (only the loader seen \
                 running, at 1 look(s))"
            ),
            1
        );
        run.on(31.0);
        assert_eq!(run.sup.period.failed_starts, 1);
        assert_eq!(
            run.log.count_at(
                Level::Info,
                "nothing of the game came 30.0 s after the launched loader ScrydeGame.exe (pid \
                 1001, exited with code 0) went: the wait for its handover is over — the launch \
                 failed; the game counts as gone 30.0 s ago, at the look that found it gone, 1.0 s \
                 after the launch"
            ),
            1
        );
        assert_eq!(
            run.log.count_at(
                Level::Warn,
                "the game is gone 1.0 s after the launch (pid 1001; its window never came; \
                 nothing of the game came within 30.0 s after its loader went): failed start 1 of \
                 3 in a row"
            ),
            1
        );
        // The pause (30 s) counted from 1.0 s is over: launched again at once, pending again.
        assert_eq!(run.fake.launches.len(), 2);
        assert!(run.sup.launch_pending());
        // The second loader gone at its first look too, code 1: another wait, nothing launched.
        run.fake.obs.launched_exit = Some((1002, Some(1)));
        run.on(31.5);
        run.on_through(32.0, 61.0);
        assert_eq!(run.fake.launches.len(), 2);
        assert!(run.sup.launch_pending());
        assert_eq!(run.sup.state(), HelperState::Launching);
        run.on(61.5);
        assert_eq!(run.sup.period.failed_starts, 2);
        assert_eq!(
            run.sup.period.gone_at,
            Some(run.t0 + Duration::from_secs_f64(31.5))
        );
        assert!(!run.sup.launch_pending());
        assert_eq!(
            run.log
                .count("launch pending off (no launch of the helper's this session waits"),
            1
        );
        assert_eq!(run.sup.state(), HelperState::Waiting);
        assert_eq!(
            run.log
                .count("(pid 1002, exited with code 1) went: the wait for its handover is over"),
            1
        );
        // 60 s from 31.5 s, the look that found it gone — not from the wait's end.
        run.on_through(62.0, 91.0);
        assert_eq!(run.fake.launches.len(), 2);
        assert!(!run.sup.launch_pending());
        run.on(91.5);
        assert_eq!(run.fake.launches.len(), 3);
        assert!(run.sup.launch_pending());
        assert_eq!(run.log.count_at(Level::Warn, "failed start"), 2);
    }

    /// A game that is its own launch exe has no loader to hand over: gone at once after the
    /// launch, it is a failed start at once, as ever.
    #[test]
    fn a_game_that_is_its_own_launch_exe_gone_at_once_is_a_failed_start_at_once() {
        let plain = r"C:\Games\Plain\game.exe".to_string();
        let mut run = Run::with(Record {
            launch_exe: plain.clone(),
            window_exe: plain,
            ..record()
        });
        run.on(0.0);
        run.fake.obs.launched_exit = Some((1001, Some(0)));
        run.on(0.5);
        assert_eq!(run.sup.period.failed_starts, 1);
        assert!(!run.sup.launch_pending());
        assert_eq!(run.sup.state(), HelperState::Waiting);
        assert_eq!(
            run.log.count_at(
                Level::Debug,
                "the game is gone 0.5 s after the launch (pid 1001, exited with code 0), its \
                 window never up: no wait for a handover — the launch exe is the window exe: no \
                 loader to hand over"
            ),
            1
        );
        assert_eq!(
            run.log.count_at(
                Level::Warn,
                "the game is gone 0.5 s after the launch (pid 1001; its window never came): \
                 failed start 1 of 3"
            ),
            1
        );
        assert_eq!(run.log.count("handover is waited for"), 0);
        assert_eq!(run.log.count("waiting up to"), 0);
        // The pause from 0.5 s.
        run.on_through(1.0, 30.0);
        assert_eq!(run.fake.launches.len(), 1);
        run.on(30.5);
        assert_eq!(run.fake.launches.len(), 2);
    }

    /// The loader handed over — a process of the window exe seen — and then everything gone: the
    /// game crashed on start. A failed start at once, no wait.
    #[test]
    fn a_game_gone_after_its_loader_handed_over_is_a_failed_start_at_once() {
        let mut run = Run::new();
        run.on(0.0);
        run.game_with_loader(&[10], &[], false);
        run.on(0.5);
        run.game_with_loader(&[10], &[11], false);
        run.on(1.0);
        run.game_with_loader(&[], &[11], false);
        run.on_through(1.5, 2.5);
        run.game_with_loader(&[], &[], false);
        run.on(3.0);
        assert_eq!(run.sup.period.failed_starts, 1);
        assert!(!run.sup.launch_pending());
        assert_eq!(
            run.log.count_at(
                Level::Debug,
                "a process of the window exe runs 1.0 s after the launch (pids [11]): the loader \
                 has handed over"
            ),
            1
        );
        assert_eq!(
            run.log.count_at(
                Level::Debug,
                "no wait for a handover — a process of the window exe ran since the launch"
            ),
            1
        );
        assert_eq!(
            run.log.count_at(
                Level::Warn,
                "the game is gone 3.0 s after the launch (pid 1001; its window never came): \
                 failed start 1 of 3"
            ),
            1
        );
        assert_eq!(run.log.count("waiting up to"), 0);
        // Its pause: 30 s from 3.0 s.
        run.on_through(3.5, 32.5);
        assert_eq!(run.fake.launches.len(), 1);
        run.on(33.0);
        assert_eq!(run.fake.launches.len(), 2);
    }

    /// The loader back during the wait (a launcher that restarts itself): the wait ends and the
    /// launch goes on; gone again with still nothing of the window exe, a wait of its own. Its exit
    /// seen only after the wait began is said then.
    #[test]
    fn a_loader_back_during_the_wait_ends_it_and_gone_again_is_waited_for_again() {
        let mut run = Run::new();
        run.on(0.0);
        run.on(0.5);
        assert_eq!(
            run.log.count(
                "the launched loader ScrydeGame.exe (pid 1001, its exit not seen yet) is gone"
            ),
            1
        );
        run.fake.obs.launched_exit = Some((1001, Some(0)));
        run.on(1.0);
        assert_eq!(
            run.log.count_at(
                Level::Debug,
                "the launched loader (pid 1001) exited with code 0: seen 0.5 s into the wait for \
                 its handover"
            ),
            1
        );
        run.on_through(1.5, 9.5);
        run.game_with_loader(&[20], &[], false);
        run.on_through(10.0, 20.0);
        assert_eq!(
            run.log.count(
                "the game's process came 9.5 s after the launched loader went (pids [20], maybe \
                 []; loaders among them [20])"
            ),
            1
        );
        assert!(run.sup.launch_pending());
        run.game_with_loader(&[], &[], false);
        run.on(20.5);
        assert_eq!(
            run.log.count(
                "(pid 1001, exited with code 0) is gone; no process of the window exe has run \
                 since the launch (only the loader seen running, at 21 look(s))"
            ),
            1
        );
        assert_eq!(run.log.count("(wait 2 of this launch)"), 1);
        run.on_through(21.0, 50.0);
        assert_eq!(run.sup.period.failed_starts, 0);
        assert_eq!(run.fake.launches.len(), 1);
        assert!(run.sup.launch_pending());
        run.on(50.5);
        assert_eq!(run.sup.period.failed_starts, 1);
        assert_eq!(
            run.log
                .count("the game is gone 20.5 s after the launch (pid 1001; its window never came"),
            1
        );
        // The pause from 20.5 s is over with the wait: launched again at once.
        assert_eq!(run.fake.launches.len(), 2);
    }

    /// The session ends during the wait for a handover: the wait pauses — nothing pending while
    /// no session allows it — and the next session goes on with it, counted from when the loader
    /// went: nothing is launched beside the handover, and with nothing come by its 30 s the launch
    /// is over, not a failed start, and the session launches as its first.
    #[test]
    fn a_wait_for_a_handover_goes_on_into_the_next_session() {
        let mut run = Run::new();
        run.on(0.0);
        run.fake.obs.launched_exit = Some((1001, Some(0)));
        run.on(0.5);
        run.on_through(1.0, 5.0);
        assert!(run.sup.launch_pending());
        run.at(5.5, Signal::NotSet);
        assert_eq!(run.sup.state(), HelperState::Idle);
        assert!(!run.sup.launch_pending());
        assert_eq!(
            run.log.count_at(
                Level::Info,
                "the wait for the handover of the launched loader (pid 1001, exited with code 0) \
                 pauses with it, 5.0 s after its loader went"
            ),
            1
        );
        for s in 6..=20 {
            run.at(f64::from(s), Signal::NotSet);
        }
        run.on_through(21.0, 30.0);
        assert_eq!(run.fake.launches.len(), 1, "the handover has until 30.5 s");
        assert!(run.sup.launch_pending());
        assert_eq!(run.sup.state(), HelperState::Launching);
        run.on(30.5);
        assert_eq!(run.fake.launches.len(), 2);
        assert_eq!(
            run.log.count(
                "the game is gone 0.5 s after the helper's launch of an earlier session (pid 1001; \
                 nothing of the game came within 30.0 s after its loader went): not a failed start"
            ),
            1
        );
        assert_eq!(
            run.log
                .count_at(Level::Info, ": the first launch this session"),
            2
        );
        run.game(&[11], true);
        run.on_through(31.0, 100.0);
        assert_eq!(run.sup.period.failed_starts, 0);
        assert_eq!(run.sup.state(), HelperState::Running);
        assert_eq!(run.log.count_at(Level::Warn, "failed start"), 0);
    }

    /// A viewer change while the loader hands over through a process the record does not know:
    /// the game's process comes in the next session within the wait — the launch goes on, and
    /// nothing is launched twice.
    #[test]
    fn a_viewer_change_during_a_loaders_handover_launches_nothing_twice() {
        let mut run = Run::new();
        run.on(0.0);
        run.fake.obs.launched_exit = Some((1001, Some(0)));
        run.on_through(0.5, 1.5);
        for t in [2.0, 2.5, 3.0, 3.5] {
            run.at(t, Signal::NotSet);
        }
        run.on_through(4.0, 4.5);
        assert_eq!(run.fake.launches.len(), 1);
        run.game(&[11], false);
        run.on_through(5.0, 16.5);
        assert_eq!(
            run.log
                .count("the game's process came 4.5 s after the launched loader went"),
            1
        );
        run.game(&[11], true);
        run.on_through(17.0, 100.0);
        assert_eq!(run.fake.launches.len(), 1);
        assert!(run.fake.closes.is_empty());
        assert_eq!(run.sup.state(), HelperState::Running);
    }

    /* ── A launch kept across sessions ───────────────────────────────────────────────────────── */

    /// A dialog of the `.bin`'s in its window's place.
    fn dialog(title: &str) -> ShownWindow {
        ShownWindow {
            pid: 11,
            window: 0x900,
            class: "#32770".into(),
            title: title.into(),
        }
    }

    /// Signal off from `from` to `to`, every half second.
    fn off_through(run: &mut Run, from: f64, to: f64) {
        let mut t = from;
        while t <= to + 1e-9 {
            run.at(t, Signal::NotSet);
            t += 0.5;
        }
    }

    /// A real case: the helper launches the game (its loader, pid 10), and 1.2 s later the viewer is
    /// replaced by the next one — the signal off for 1.5 s. From 3 s the new session sees the
    /// loader with the `.bin` (11), which keeps a dialog where its window should be; the loader
    /// still runs at 7.5 s.
    fn launched_then_handed_over(run: &mut Run) {
        run.on(0.0);
        run.game_with_loader(&[10], &[], false);
        run.on_through(0.5, 1.0);
        off_through(run, 1.5, 2.5);
        run.game_with_loader(&[10], &[11], false);
        run.fake.obs.shown = vec![dialog("LineageII")];
        run.on_through(3.0, 7.5);
    }

    /// The incident: the launch kept by the next session, its count going on from the launch; the
    /// `.bin` still without its window at 120 s — closed as hung, saying what it showed, and
    /// launched again at once as the session's first, no failed start; pending throughout.
    #[test]
    fn a_launch_whose_viewer_is_replaced_at_once_is_closed_as_hung_in_the_next_session() {
        let mut run = Run::new();
        launched_then_handed_over(&mut run);
        assert_eq!(run.log.count("not allowed any more"), 1);
        assert_eq!(
            run.log.count_at(
                Level::Info,
                "the helper's launch of pid 1001, 3.0 s ago, has not shown the game's window: kept \
                 for this session while its processes (pids [10]) run"
            ),
            1
        );
        assert!(run.sup.launch_pending());
        // The loader exits at 8 s; the `.bin` runs on behind its dialog.
        run.game_with_loader(&[], &[11], false);
        run.on_through(8.0, 119.5);
        assert!(run.fake.closes.is_empty(), "120 s from the launch");
        assert_eq!(run.sup.state(), HelperState::Launching);
        assert!(run.sup.launch_pending());
        run.on(120.0);
        assert_eq!(run.fake.closes, vec![vec![11]]);
        assert_eq!(
            run.log.count_at(
                Level::Warn,
                "the game hangs: no game window 120.0 s after the launch, its launch exe gone \
                 112.5 s ago (game pids [11]; what they show: window 0x900 of pid 11 (class \
                 \"#32770\", title \"LineageII\"))"
            ),
            1
        );
        assert!(run.sup.launch_pending(), "closed, then launched again");
        run.game(&[], false);
        run.fake.obs.shown.clear();
        run.on(120.5);
        assert_eq!(run.fake.launches.len(), 2);
        assert_eq!(
            run.log.count(
                "the game is gone 120.0 s after the helper's launch of an earlier session (pid \
                 1001; closed by the helper: it hung): not a failed start"
            ),
            1
        );
        assert_eq!(
            run.log
                .count_at(Level::Info, ": the first launch this session"),
            2
        );
        assert_eq!(run.sup.period.failed_starts, 0);
        assert!(run.sup.launch_pending());
        assert_eq!(run.log.count("launch pending on"), 2);
        assert_eq!(run.log.count("launch pending off"), 1);
        assert_no_drift(&run);
    }

    /// The window comes in the new session: nothing is closed, it is not pending, and a later
    /// session keeps nothing.
    #[test]
    fn a_kept_launch_whose_window_comes_is_not_closed() {
        let mut run = Run::new();
        launched_then_handed_over(&mut run);
        run.game_with_loader(&[], &[11], false);
        run.on_through(8.0, 40.0);
        run.fake.obs.shown.clear();
        run.game(&[11], true);
        run.on(40.5);
        assert_eq!(
            run.log
                .count("the game's window is up 40.5 s after the launch"),
            1
        );
        assert!(!run.sup.launch_pending());
        run.on_through(41.0, 400.0);
        assert!(run.fake.closes.is_empty());
        assert_eq!(run.sup.state(), HelperState::Running);
        assert_eq!(run.fake.launches.len(), 1);
        run.at(400.5, Signal::NotSet);
        run.on(401.0);
        assert_eq!(run.log.count("kept for this session"), 1);
        assert!(!run.sup.launch_pending());
    }

    /// No session after the launch's: nothing is looked at, closed or launched, however long. The
    /// next session's first look finds the count long over and closes the game, still without its
    /// window (an accepted risk: the module's «A launch's fate»).
    #[test]
    fn a_kept_launch_is_left_alone_while_no_session_allows_it() {
        let mut run = Run::new();
        run.on(0.0);
        run.game_with_loader(&[10], &[11], false);
        run.on(0.5);
        let observed = run.fake.observed;
        for s in 1..=900 {
            run.at(f64::from(s), Signal::NotSet);
        }
        assert_eq!(run.fake.observed, observed);
        assert!(run.fake.closes.is_empty() && run.fake.terminated.is_empty());
        assert_eq!(run.fake.launches.len(), 1);
        assert!(!run.sup.launch_pending());
        assert_eq!(run.sup.state(), HelperState::Idle);
        run.game_with_loader(&[], &[11], false);
        run.on(901.0);
        assert_eq!(run.fake.closes, vec![vec![11]]);
    }

    /// A game started by hand that runs without its window is no launch of the helper's: never
    /// closed, never pending, nothing kept — in its session or the next.
    #[test]
    fn a_game_started_by_hand_without_its_window_is_never_closed() {
        let mut run = Run::new();
        run.game_with_loader(&[10], &[11], false);
        run.on_through(0.0, 10.0);
        run.game_with_loader(&[], &[11], false);
        run.fake.obs.shown = vec![dialog("LineageII Crash Report")];
        run.on_through(10.5, 300.0);
        off_through(&mut run, 300.5, 301.0);
        run.on_through(302.0, 700.0);
        assert!(run.fake.launches.is_empty());
        assert!(run.fake.closes.is_empty());
        assert!(!run.sup.launch_pending());
        assert_eq!(run.log.count("launch pending"), 0);
        assert_eq!(run.log.count("kept for this session"), 0);
    }

    /// The stuck auto-launch killed between sessions and the game started by hand, without its
    /// window in the next session for long: not the launch's processes — the launch is dropped,
    /// said, and nothing is closed.
    #[test]
    fn a_game_restarted_by_hand_between_sessions_is_not_closed() {
        let mut run = Run::new();
        run.on(0.0);
        run.game_with_loader(&[10], &[11], false);
        run.on_through(0.5, 1.0);
        off_through(&mut run, 1.5, 60.0);
        run.game_with_loader(&[], &[21], false);
        run.on_through(61.0, 400.0);
        assert!(run.fake.closes.is_empty());
        assert_eq!(run.fake.launches.len(), 1);
        assert!(!run.sup.launch_pending());
        assert_eq!(
            run.log.count_at(
                Level::Info,
                "the game's processes (pids [21]) are none of those the helper's launch of an \
                 earlier session (pid 1001) was last seen as ([10, 11]): the game was started \
                 some other way, by hand perhaps — that launch is dropped, nothing is closed for \
                 it, no failed start"
            ),
            1
        );
    }

    /// The loader hands over and exits while no session looks (a game's loader started its
    /// `.bin` 3.5 s after the launch and exited at 8.5 s): the next session sees only the `.bin`,
    /// a pid the launch never saw — still its own, as it had seen only its loader. Closed at 120 s
    /// from the launch, launched again at once, no failed start.
    #[test]
    fn a_handover_during_the_gap_is_still_the_kept_launch() {
        let mut run = Run::new();
        run.on(0.0);
        run.game_with_loader(&[10], &[], false);
        run.on_through(0.5, 1.0);
        off_through(&mut run, 1.5, 20.0);
        run.game_with_loader(&[], &[11], false);
        run.on_through(20.5, 119.5);
        assert_eq!(
            run.log
                .count("are none of those the helper's launch of an earlier session"),
            0
        );
        assert!(run.fake.closes.is_empty());
        assert!(run.sup.launch_pending());
        run.on(120.0);
        assert_eq!(run.fake.closes, vec![vec![11]]);
        run.game(&[], false);
        run.on(120.5);
        assert_eq!(run.fake.launches.len(), 2);
        assert_eq!(run.sup.period.failed_starts, 0);
        assert_eq!(
            run.log
                .count("of an earlier session (pid 1001; closed by the helper: it hung): not a failed start"),
            1
        );
    }

    /// The kept launch's loader still runs: not closed while it does — said once — and closed once
    /// its handover has had its 30 s, as in the launch's own session.
    #[test]
    fn a_kept_launch_is_not_closed_while_its_loader_runs() {
        let mut run = Run::new();
        launched_then_handed_over(&mut run);
        run.on_through(8.0, 299.5);
        assert!(run.fake.closes.is_empty(), "the loader may be patching");
        assert_eq!(
            run.log.count_at(
                Level::Warn,
                "no game window 120.0 s after the launch, and the launch exe runs (pids [10]"
            ),
            1
        );
        assert!(run.sup.launch_pending());
        run.game_with_loader(&[], &[11], false);
        run.on_through(300.0, 329.0);
        assert!(run.fake.closes.is_empty(), "the handover gets its 30 s");
        run.on(329.5);
        assert_eq!(run.fake.closes, vec![vec![11]]);
    }

    /// Short sessions after the launch (a real case: 34, 1.5, 0.5 s…): the launch is kept
    /// through each, and closed at the first look with the signal set once 120 s have passed since it.
    #[test]
    fn short_sessions_after_the_launch_end_in_a_close_once_its_count_is_over() {
        let mut run = Run::new();
        launched_then_handed_over(&mut run);
        run.game_with_loader(&[], &[11], false);
        run.on_through(8.0, 33.0);
        off_through(&mut run, 33.5, 35.0);
        run.on_through(35.5, 69.5);
        off_through(&mut run, 70.0, 71.5);
        run.on_through(72.0, 73.5);
        off_through(&mut run, 74.0, 75.5);
        run.on_through(76.0, 76.5);
        // No session at 120 s.
        off_through(&mut run, 77.0, 124.5);
        assert!(run.fake.closes.is_empty());
        run.on(125.0);
        assert_eq!(run.fake.closes, vec![vec![11]]);
        assert_eq!(run.log.count("kept for this session"), 5);
        assert_eq!(run.fake.launches.len(), 1);
    }

    /// A launch its session gave up on (its loader ran 10 min) is not kept: the next session
    /// neither counts nor closes it, nor says it is starting.
    #[test]
    fn a_launch_given_up_on_is_not_kept() {
        let mut run = Run::new();
        run.on(0.0);
        run.game_with_loader(&[10], &[], false);
        for s in 1..=600 {
            run.on(f64::from(s));
        }
        assert_eq!(run.sup.state(), HelperState::GaveUp);
        off_through(&mut run, 600.5, 602.0);
        run.on_through(602.5, 700.0);
        run.game_with_loader(&[], &[11], false);
        run.on_through(700.5, 900.0);
        assert_eq!(run.log.count("kept for this session"), 0);
        assert!(run.fake.closes.is_empty());
        assert!(!run.sup.launch_pending());
        assert_eq!(run.fake.launches.len(), 1);
    }

    /// A kept launcher (waiting for «Play», maybe) gets 10 min from the launch, not 10 min with
    /// every viewer: it gives up once, with the failed-launch mark, and the session after does
    /// not keep it.
    #[test]
    fn a_kept_launcher_gives_up_once_at_ten_minutes_after_the_launch() {
        let mut run = Run::new();
        run.on(0.0);
        run.game_with_loader(&[10], &[], false);
        for s in 1..=300 {
            run.on(f64::from(s));
        }
        off_through(&mut run, 301.0, 302.0);
        for s in 303..=599 {
            run.on(f64::from(s));
        }
        assert_eq!(run.sup.state(), HelperState::Launching);
        assert!(run.sup.launch_pending());
        run.on(600.0);
        assert_eq!(run.sup.state(), HelperState::GaveUp);
        assert!(run.sup.failed_launch());
        assert!(!run.sup.launch_pending());
        assert_eq!(
            run.log.count_at(
                Level::Error,
                "no game window 600.0 s after the launch, and the launch exe still runs (pids \
                 [10]; game pids [10]; no visible window of theirs)"
            ),
            1
        );
        run.at(601.0, Signal::NotSet);
        for s in 602..=900 {
            run.on(f64::from(s));
        }
        assert_eq!(run.log.count("kept for this session"), 1);
        assert_eq!(
            run.log
                .count_at(Level::Error, "the helper gives up until the next session"),
            1
        );
        assert!(run.fake.closes.is_empty());
        assert!(!run.sup.launch_pending());
    }

    /* ── «Игра не запускается»: the failed-launch mark ─────────────────────────────────────── */

    /// The wall clock at the run's start, Unix ms.
    const WALL_MS: u64 = 1_790_000_000_000;

    /// `state.json` at `secs` into the run, the wall clock going with the run's.
    fn file_at(run: &Run, secs: f64) -> StateFile {
        let after = Duration::from_secs_f64(secs);
        run.sup.state_file(
            run.t0 + after,
            SystemTime::UNIX_EPOCH + Duration::from_millis(WALL_MS) + after,
            7,
            true,
        )
    }

    /// Three failed starts: given up, and the mark set — it outlives the session (the next one
    /// launches as ever) and comes off only when a launch survives: its window up a minute after it.
    #[test]
    fn giving_up_sets_the_mark_which_outlives_the_session_until_a_launch_survives() {
        let mut run = Run::new();
        run.fake.launch_error = Some(LaunchError::NotFound("file not found".into()));
        for s in 0..400 {
            run.on(f64::from(s));
        }
        assert_eq!(run.sup.state(), HelperState::GaveUp);
        assert!(run.sup.failed_launch());
        // Since when: the third failed start (the starts at 0 s, 30 s and 90 s).
        assert_eq!(
            file_at(&run, 400.0).failed_launch_since_ms,
            Some(WALL_MS + 90_000)
        );
        assert_eq!(
            run.log.count_at(
                Level::Info,
                "failed-launch mark set (3 failed starts in a row)"
            ),
            1
        );
        // The session over: idle, and still marked.
        run.at(400.5, Signal::NotSet);
        assert_eq!(run.sup.state(), HelperState::Idle);
        assert!(file_at(&run, 400.5).failed_launch_since_ms.is_some());
        // The next session launches at once; the game comes up and its window stays.
        run.fake.launch_error = None;
        run.on(500.0);
        assert_eq!(run.fake.launches.len(), 4);
        assert_eq!(
            run.log
                .count("the failed-launch mark stays until the game runs a minute"),
            1
        );
        run.game(&[11], true);
        run.on_through(509.0, 559.5);
        assert!(run.sup.failed_launch(), "not before the minute's mark");
        run.on(560.0);
        assert!(!run.sup.failed_launch());
        assert_eq!(file_at(&run, 560.0).failed_launch_since_ms, None);
        assert_eq!(
            run.log.count(
                "failed-launch mark taken off: the helper's launch survived — the game's window \
                 is up 60.0 s after it"
            ),
            1
        );
    }

    /// The loader that runs 10 min without the game's window sets the mark too; given up again in
    /// a later session, the mark keeps when it was first set.
    #[test]
    fn a_loader_given_up_on_sets_the_mark_and_a_second_give_up_keeps_it() {
        let mut run = Run::new();
        run.on(0.0);
        run.game_with_loader(&[10], &[], false);
        for s in 1..=600 {
            run.on(f64::from(s));
        }
        assert_eq!(run.sup.state(), HelperState::GaveUp);
        let first = file_at(&run, 600.0).failed_launch_since_ms;
        assert_eq!(first, Some(WALL_MS + 600_000));
        run.game(&[], false);
        run.fake.obs.loader_pids.clear();
        run.at(601.0, Signal::NotSet);
        run.on(603.0);
        run.game_with_loader(&[20], &[], false);
        for s in 604..=1203 {
            run.on(f64::from(s));
        }
        assert_eq!(run.sup.state(), HelperState::GaveUp);
        assert_eq!(file_at(&run, 1203.0).failed_launch_since_ms, first);
        assert_eq!(run.log.count("the failed-launch mark stays (set"), 1);
    }

    /// The game started by hand (or before the session), its window up a minute on end: the mark
    /// comes off. A window gone in between starts the minute over; nothing is launched meanwhile.
    #[test]
    fn a_game_run_by_hand_a_minute_with_its_window_takes_the_mark_off() {
        let mut run = Run::new();
        let previous = StateFile {
            failed_launch_since_ms: Some(WALL_MS - 3_600_000),
            ..file_at(&Run::new(), 0.0)
        };
        run.sup.carry_over(
            &previous,
            SystemTime::UNIX_EPOCH + Duration::from_millis(WALL_MS),
            &mut run.log,
        );
        assert!(run.sup.failed_launch());
        run.game(&[11], true);
        run.on_through(0.0, 40.0);
        run.game(&[11], false);
        run.on(40.5);
        run.game(&[11], true);
        run.on_through(41.0, 100.5);
        assert!(run.sup.failed_launch(), "the minute starts over at 41 s");
        run.on(101.0);
        assert!(!run.sup.failed_launch());
        assert!(run.fake.launches.is_empty());
        assert_eq!(
            run.log.count(
                "failed-launch mark taken off: the game's window has been up 60.0 s on end (not \
                 launched by the helper this session"
            ),
            1
        );
    }

    /// At its start the helper keeps its last run's mark, as it was — and launches nothing for it;
    /// a file without one (an older helper's, or none set) carries nothing over.
    #[test]
    fn the_last_runs_mark_is_carried_over_and_launches_nothing() {
        let wall = SystemTime::UNIX_EPOCH + Duration::from_millis(WALL_MS);
        let mut run = Run::new();
        let previous = StateFile {
            state: HelperState::Idle,
            reason: "not allowed by the app: nothing is done".into(),
            failed_launch_since_ms: Some(WALL_MS - 30 * 60 * 1000),
            ..file_at(&Run::new(), 0.0)
        };
        run.sup.take_dirty();
        run.sup.carry_over(&previous, wall, &mut run.log);
        assert_eq!(
            file_at(&run, 0.0).failed_launch_since_ms,
            Some(WALL_MS - 30 * 60 * 1000)
        );
        // Kept as it was, whenever the file is written.
        assert_eq!(
            file_at(&run, 3600.0).failed_launch_since_ms,
            Some(WALL_MS - 30 * 60 * 1000)
        );
        assert!(run.sup.take_dirty(), "written at once");
        assert_eq!(
            run.log
                .count("the last run's failed-launch mark is carried over (set 30.0 min ago"),
            1
        );
        // Outside a session nothing is looked at or launched.
        run.at(1.0, Signal::NotSet);
        assert_eq!(run.fake.observed, 0);
        assert!(run.fake.launches.is_empty());
        // None to carry.
        let mut fresh = Run::new();
        let none = StateFile {
            failed_launch_since_ms: None,
            ..previous
        };
        fresh.sup.carry_over(&none, wall, &mut fresh.log);
        assert!(!fresh.sup.failed_launch());
        assert_eq!(
            fresh
                .log
                .count_at(Level::Debug, "has no failed-launch mark"),
            1
        );
    }

    /// `failed_launch_since_ms` is a field an app built before it skips, and this app reads an
    /// older helper's file without it as `None`: the format stays 1.
    #[test]
    fn the_mark_is_read_by_old_and_new_apps_alike() {
        let mut run = Run::new();
        run.fake.launch_error = Some(LaunchError::NotFound("file not found".into()));
        for s in 0..400 {
            run.on(f64::from(s));
        }
        let json = serde_json::to_string(&file_at(&run, 400.0)).unwrap();
        assert!(json.contains("\"failed_launch_since_ms\":"), "{json}");
        // An older app, from before `launch_pending` and the mark: its struct, as it was.
        #[derive(Deserialize)]
        #[allow(dead_code, reason = "only parsed")]
        struct StateFile020 {
            format: u32,
            state: HelperState,
            reason: String,
            since_ms: u64,
            updated_ms: u64,
            pid: u32,
            elevated: bool,
            launches: u32,
            failed_starts: u32,
            focus_set_foreground: u32,
            focus_uia: u32,
            focus_refused: u32,
        }
        let old: StateFile020 = serde_json::from_str(&json).unwrap();
        assert_eq!(old.state, HelperState::GaveUp);
        // An older helper's file, read here: no mark.
        let mut value: serde_json::Value = serde_json::from_str(&json).unwrap();
        value
            .as_object_mut()
            .unwrap()
            .remove("failed_launch_since_ms");
        let older = StateFile::parse(value.to_string().as_bytes()).unwrap();
        assert_eq!(older.failed_launch_since_ms, None);
        assert_eq!(older.format, STATE_FORMAT);
    }

    /* ── A signal read seconds ago is not a permission ──────────────────────────────────────── */

    /// The session that allowed the tick ended while the tick looked (20 s
    /// under a full CPU) — the game is not launched, the signal's going off is taken in at once, and
    /// the next session launches at once, as any does.
    #[test]
    fn a_launch_is_not_done_when_the_signal_went_off_during_the_tick() {
        let mut run = Run::new();
        run.fake.tick_takes = Duration::from_secs(20);
        run.fake.rereads.push_back(Signal::NotSet);
        run.on(0.0);
        assert!(run.fake.launches.is_empty());
        assert_eq!(run.fake.reread, 1);
        assert_eq!(
            run.log.count_at(
                Level::Info,
                &format!(
                    "the app's signal went off during this tick (read 20.0 s ago): launching {} \
                     (the first launch this session) not done",
                    record().launch_exe
                )
            ),
            1
        );
        assert_eq!(run.log.count("not allowed any more"), 1);
        assert_eq!(run.sup.state(), HelperState::Idle);
        assert!(!run.sup.launch_pending());
        // Off on the next tick too: nothing new is said or done.
        run.fake.tick_takes = Duration::ZERO;
        run.at(20.5, Signal::NotSet);
        assert_eq!(run.log.count("not allowed any more"), 1);
        assert!(run.fake.launches.is_empty());
        // The next session: the signal read again before the launch, still set — launched at once.
        run.on(30.0);
        assert_eq!(run.fake.launches.len(), 1);
        assert_eq!(run.fake.reread, 2);
        assert_eq!(
            run.log
                .count_at(Level::Debug, "the app's signal read again before launching"),
            1
        );
    }

    /// The count for the lost window reached 30 s at a tick's start, and the signal went off while
    /// the tick looked: no WM_CLOSE, the count stops at its figure — and a later session counts
    /// afresh, the full 30 s.
    #[test]
    fn a_hung_game_is_not_closed_when_the_signal_went_off_during_the_tick() {
        let mut run = Run::new();
        run.launched_and_running(99.5);
        run.game(&[11], false);
        run.on_through(100.0, 129.5);
        run.fake.rereads.push_back(Signal::NotSet);
        run.fake.tick_takes = Duration::from_secs(16);
        run.on(130.0);
        assert!(run.fake.closes.is_empty());
        assert_eq!(
            run.log.count_at(
                Level::Info,
                "the app's signal went off during this tick (read 16.0 s ago): closing the hung \
                 game (WM_CLOSE to the windows of pids [11]) not done"
            ),
            1
        );
        assert_eq!(
            run.log
                .count("the count for the game's lost window stops with it, at 30.0 s"),
            1
        );
        assert_eq!(run.log.count("the game hangs:"), 0);
        assert_eq!(run.sup.state(), HelperState::Idle);
        run.fake.tick_takes = Duration::ZERO;
        for s in 131..=200 {
            run.at(f64::from(s), Signal::NotSet);
        }
        assert!(run.fake.closes.is_empty());
        // A session again, the same process still without its window: 30 s from its start.
        run.on_through(201.0, 230.5);
        assert!(run.fake.closes.is_empty());
        run.on(231.0);
        assert_eq!(run.fake.closes, vec![vec![11]]);
    }

    /// WM_CLOSE went out during the session; the signal went off before TerminateProcess, between
    /// two of the game's processes: the first is ended, the second is not, and the closing stops.
    #[test]
    fn terminate_process_reads_the_signal_again_before_each_process() {
        let mut run = Run::new();
        run.launched_and_running(99.5);
        run.game(&[11, 12], false);
        run.on_through(100.0, 139.5);
        assert_eq!(run.fake.closes, vec![vec![11, 12]]);
        assert!(run.fake.terminated.is_empty());
        run.fake.rereads.extend([Signal::Allowed, Signal::NotSet]);
        run.fake.tick_takes = Duration::from_secs(3);
        run.on(140.0);
        assert_eq!(run.fake.terminated, vec![11]);
        assert_eq!(
            run.log.count_at(
                Level::Info,
                &format!(
                    "the app's signal went off during this tick (read 3.0 s ago): \
                     TerminateProcess on pid 12 ({}) not done",
                    record().window_exe
                )
            ),
            1
        );
        assert_eq!(
            run.log
                .count("the closing of the hung game stops with it (after WM_CLOSE"),
            1
        );
        run.fake.tick_takes = Duration::ZERO;
        for s in 141..=200 {
            run.at(f64::from(s), Signal::NotSet);
        }
        assert_eq!(run.fake.terminated, vec![11]);
    }

    /// Another window in front of the game's: the signal gone off before the try — the game is not
    /// brought forward, nor is it counted as refused; set again, it is, as ever.
    #[test]
    fn the_game_is_not_brought_forward_when_the_signal_went_off_during_the_tick() {
        let mut run = Run::new();
        run.game(&[10], true);
        run.fake.obs.foreground = Foreground::Other {
            window: 5,
            exe: "notepad.exe".into(),
        };
        run.fake.focus_works = Some(FocusMethod::SetForeground);
        run.fake.rereads.push_back(Signal::NotSet);
        run.fake.tick_takes = Duration::from_secs(5);
        run.on(0.0);
        assert!(run.fake.focuses.is_empty());
        assert_eq!(run.sup.totals.focus_refused, 0);
        assert_eq!(
            run.log.count_at(
                Level::Info,
                "the app's signal went off during this tick (read 5.0 s ago): bringing the game's \
                 window to the front (notepad.exe in front) not done"
            ),
            1
        );
        assert_eq!(run.sup.state(), HelperState::Idle);
        run.fake.tick_takes = Duration::ZERO;
        run.at(0.5, Signal::NotSet);
        run.on(1.0);
        assert_eq!(run.fake.focuses.len(), 1);
        assert_eq!(
            run.log
                .count("focus back on the game via SetForegroundWindow"),
            1
        );
    }

    /// Ticks seconds apart (a loaded PC): the time between their reads of the signal is not counted
    /// toward closing the game — the app may have ended a session and begun another — so the count
    /// starts over; with ticks on time it runs its 30 s and the game is closed as ever. A closing
    /// begun and a gap before its TerminateProcess: dropped, counted again from the lost window.
    #[test]
    fn a_count_toward_closing_starts_over_after_a_gap_between_the_signals_reads() {
        let mut run = Run::new();
        run.launched_and_running(99.5);
        run.game(&[11], false);
        run.on_through(100.0, 120.0);
        // The next tick reads it 9 s after the last (slow ticks took 16–25 s): 29 s would count
        // otherwise.
        run.on(129.0);
        assert_eq!(
            run.log.count_at(
                Level::Info,
                "the app's signal was not read for 9.0 s (over 2.5 s: a slow tick) — the app may \
                 have ended a session and begun another meanwhile: the count for the game's lost \
                 window starts over (it was at 29.0 s)"
            ),
            1
        );
        run.on_through(129.5, 158.5);
        assert!(run.fake.closes.is_empty(), "30 s are counted from 129 s");
        run.on(159.0);
        assert_eq!(run.fake.closes, vec![vec![11]]);
        run.on(175.0);
        assert!(run.fake.terminated.is_empty());
        assert_eq!(
            run.log
                .count("the closing of the hung game is dropped (after WM_CLOSE, begun 16.0 s ago"),
            1
        );
        assert_eq!(run.sup.state(), HelperState::Launching);
        // On time again: 30 s, WM_CLOSE, 10 s, TerminateProcess.
        run.on_through(175.5, 215.0);
        assert_eq!(run.fake.closes.len(), 2);
        assert_eq!(run.fake.terminated, vec![11]);
    }

    /// The normal path reads the signal again once per action, and acts as it always did.
    #[test]
    fn each_action_reads_the_signal_again_once() {
        let mut run = Run::new();
        run.launched_and_running(99.5);
        run.game(&[11], false);
        run.on_through(100.0, 140.0);
        run.game(&[], false);
        run.on(140.5);
        // The launch, WM_CLOSE, TerminateProcess, the launch again.
        assert_eq!(run.fake.reread, 4);
        assert_eq!(
            (
                run.fake.launches.len(),
                run.fake.closes.len(),
                run.fake.terminated.len()
            ),
            (2, 1, 1)
        );
        assert_eq!(run.log.count("went off during this tick"), 0);
    }

    #[test]
    fn a_slow_tick_is_said_with_how_long_it_took() {
        assert_eq!(slow_tick(Duration::from_millis(30)), None);
        assert_eq!(slow_tick(SLOW_TICK), None);
        let line = slow_tick(Duration::from_millis(16_300)).unwrap();
        assert!(line.starts_with("tick took 16.3 s (over 2.0 s"), "{line}");
        assert_eq!(SIGNAL_GAP_MAX, SLOW_TICK + POLL);
    }

    #[test]
    fn the_pauses_double_to_their_ceilings() {
        assert_eq!(backoff(0), Duration::ZERO);
        assert_eq!(backoff(1), Duration::from_secs(30));
        assert_eq!(backoff(2), Duration::from_secs(60));
        assert_eq!(backoff(4), Duration::from_secs(240));
        assert_eq!(backoff(5), BACKOFF_MAX);
        assert_eq!(backoff(40), BACKOFF_MAX);
        assert_eq!(focus_delay(1), Duration::from_secs(1));
        assert_eq!(focus_delay(4), Duration::from_secs(8));
        assert_eq!(focus_delay(5), FOCUS_RETRY_MAX);
        assert_eq!(focus_delay(99), FOCUS_RETRY_MAX);
    }

    fn candidate(window: usize, pid: u32, named: Result<bool, String>) -> Candidate {
        Candidate {
            window,
            pid,
            named,
            launcher: false,
        }
    }

    /// The rule before names, as `find_window` had it: the first match, replaced by the one in
    /// front if a later match is it.
    fn before_names(candidates: &[Candidate], front: usize) -> Option<(usize, u32)> {
        let mut window = None;
        for c in candidates {
            if window.is_none() || c.window == front {
                window = Some((c.window, c.pid));
            }
        }
        window
    }

    /// With no name — the app's `front: None`, an older app — the choice and the front's judgment
    /// are exactly what they were before names, for every order of windows and every front.
    #[test]
    fn with_no_name_the_choice_is_the_one_before_names() {
        let windows = [(0x10, 7), (0x20, 8), (0x30, 7)];
        let game_pids = [7, 8, 9];
        for len in 0..=windows.len() {
            for start in 0..windows.len() {
                let candidates: Vec<Candidate> = (0..len)
                    .map(|i| {
                        let (w, p) = windows[(start + i) % windows.len()];
                        candidate(w, p, Ok(false))
                    })
                    .collect();
                for front in [0, 0x10, 0x20, 0x30, 0x99] {
                    let chosen = choose_window(&candidates, front, &game_pids);
                    assert_eq!(chosen.window, before_names(&candidates, front));
                    assert_eq!(chosen.named, None);
                    assert_eq!(chosen.front_pids, game_pids);
                    assert_eq!(chosen.naming, Naming::default());
                }
            }
        }
    }

    /// One named window is the one brought forward, whatever is in front, and the front is judged
    /// against its process alone: the other client in front is a window to bring it forward from.
    /// The game's window the other rules read stays the one before names.
    #[test]
    fn one_named_window_is_brought_forward_and_the_front_is_judged_by_its_process() {
        let candidates = [candidate(0x10, 7, Ok(false)), candidate(0x20, 8, Ok(true))];
        for front in [0x10, 0x20, 0x99] {
            let chosen = choose_window(&candidates, front, &[7, 8]);
            assert_eq!(chosen.window, before_names(&candidates, front));
            assert_eq!(chosen.named, Some((0x20, 8)));
            assert_eq!(chosen.front_pids, [8]);
            assert_eq!(chosen.naming.named, [(0x20, 8)]);
        }
    }

    /// Several named (another process made a name), or a name not read: the names are ignored —
    /// the choice before names — and the naming says why.
    #[test]
    fn several_names_or_an_unread_one_are_ignored() {
        let two = [candidate(0x10, 7, Ok(true)), candidate(0x20, 8, Ok(true))];
        let chosen = choose_window(&two, 0x20, &[7, 8]);
        assert_eq!(chosen.named, None);
        assert_eq!(chosen.front_pids, [7, 8]);
        assert_eq!(chosen.naming.named.len(), 2);
        assert!(chosen.naming.describe().ends_with(": ignored"));
        let unread = [
            candidate(0x10, 7, Ok(false)),
            candidate(0x20, 8, Err("not an event".into())),
        ];
        let chosen = choose_window(&unread, 0x99, &[7, 8]);
        assert_eq!(chosen.named, None);
        assert_eq!(chosen.front_pids, [7, 8]);
        assert_eq!(chosen.naming.unread, [(0x20, "not an event".to_string())]);
        assert!(chosen.naming.describe().contains("not an event"));
        // An unread name beside a read one: the read one is followed.
        let beside = [
            candidate(0x10, 7, Ok(true)),
            candidate(0x20, 8, Err("denied".into())),
        ];
        assert_eq!(choose_window(&beside, 0x20, &[7, 8]).named, Some((0x10, 7)));
        assert_eq!(
            Naming::default().describe(),
            "the app's names: (window, pid) [], not read []: none"
        );
    }

    /// The helper with a named window: the other client in front is left for it (the focus ladder
    /// on the named one, the signal read again first); the game's window as before names stays the
    /// one the other rules read; the names said once per change; a refused try on one named window
    /// does not hold back the next named one, said so.
    #[test]
    fn the_named_window_is_brought_forward_from_under_the_other_client() {
        let mut run = Run::new();
        run.fake.obs.game_pids = vec![7, 8];
        let named = GameWindow {
            id: 0x20,
            pid: 8,
            minimized: false,
            launcher: false,
        };
        let other = GameWindow {
            id: 0x10,
            pid: 7,
            minimized: false,
            launcher: false,
        };
        // Client 7's window in front, as before names; judged against pid 8 alone.
        run.fake.obs.window = Some(other);
        run.fake.obs.named = Some(named);
        run.fake.obs.foreground = Foreground::Other {
            window: 0x10,
            exe: "ScrydeGame.bin".into(),
        };
        run.fake.obs.naming.named = vec![(0x20, 8)];
        run.on(0.0);
        assert_eq!(run.fake.focuses, [named]);
        assert_eq!(
            run.log.count_at(
                Level::Debug,
                "(window, pid) [(32, 8)], not read []: followed"
            ),
            1
        );
        // Refused under an administrator's window: the next try waits a second …
        run.fake.obs.foreground = Foreground::Other {
            window: 0x5,
            exe: "elevated.exe".into(),
        };
        run.on(0.5);
        assert_eq!(
            run.fake.focuses.len(),
            2,
            "another window in front: at once"
        );
        run.on(1.0);
        assert_eq!(
            run.fake.focuses.len(),
            2,
            "refused at 0.5 s: the next at 1.5 s"
        );
        // … unless the app names another window: tried at once, under the same front.
        run.fake.obs.named = Some(other);
        run.fake.obs.naming.named = vec![(0x10, 7)];
        run.on(1.2);
        assert_eq!(run.fake.focuses, [named, named, other]);
        assert_eq!(
            run.log
                .count("another window is in front now (elevated.exe)"),
            1
        );
        assert_eq!(run.log.count("the app names another window"), 1);
        // The signal off right before the action: nothing is done.
        run.fake.rereads.push_back(Signal::NotSet);
        run.on(10.0);
        assert_eq!(run.fake.focuses.len(), 3);
        // The name gone: said once, and the game's window as before is brought forward again.
        run.fake.obs.named = None;
        run.fake.obs.naming = Naming::default();
        run.on(20.0);
        run.on(20.5);
        assert_eq!(run.log.count("(window, pid) [], not read []: none"), 1);
        assert_eq!(run.fake.focuses.last(), Some(&other));
        // Never a line while no name ever came: today's helper's log.
        let mut plain = Run::new();
        plain.game(&[10], true);
        plain.on(0.0);
        assert_eq!(plain.log.count("the app's names"), 0);
    }

    /// With no names, the game's window changing under a refusing front does not start the tries
    /// over: the released back-off (1 s, 2 s, …) and no line about another window.
    #[test]
    fn without_names_a_new_game_window_keeps_the_back_off() {
        let mut run = Run::new();
        run.game(&[10, 11], true);
        run.fake.obs.foreground = Foreground::Other {
            window: 5,
            exe: "elevated.exe".into(),
        };
        run.on(0.0);
        assert_eq!(run.fake.focuses.len(), 1, "refused at 0: the next at 1 s");
        run.fake.obs.window = Some(GameWindow {
            id: 78,
            pid: 10,
            minimized: false,
            launcher: false,
        });
        run.on(0.5);
        assert_eq!(run.fake.focuses.len(), 1);
        run.on(1.0);
        run.on(1.5);
        run.on(2.5);
        assert_eq!(run.fake.focuses.len(), 2, "refused at 1 s: the next at 3 s");
        assert_eq!(run.log.count("focus tries start over"), 0);
    }

    /// Two names, or one not read: said once as a warning.
    #[test]
    fn several_names_are_said_once_as_a_warning() {
        let mut run = Run::new();
        run.game(&[7, 8], true);
        run.fake.obs.naming = Naming {
            named: vec![(0x10, 7), (0x20, 8)],
            unread: vec![(0x30, "not an event".into())],
        };
        run.on(0.0);
        run.on(0.5);
        assert_eq!(run.log.count_at(Level::Warn, ": ignored"), 1);
        assert_eq!(run.log.count("not an event"), 1);
    }

    /// Game `index` of the record with `slots` windows, launched by its rule or not.
    fn served(index: usize, slots: usize, launches: bool) -> Run {
        let mut run = Run::new();
        run.sup = Supervisor::new(record(), run.t0).serve(
            index,
            slots,
            launches,
            false,
            crate::Start::AsTask,
        );
        run
    }

    #[test]
    fn a_new_allowed_period_is_dirty_even_when_the_state_file_is_unchanged() {
        let mut run = served(0, 2, true);
        run.game(&[10, 11], true);
        run.fake.obs.window_pids = vec![10, 11];
        run.on(0.0);
        assert_eq!(run.sup.state(), HelperState::Running);
        assert!(run.sup.take_dirty());
        run.at(0.5, Signal::NotSet);
        assert!(run.sup.take_dirty());

        let now = run.t0 + Duration::from_secs(1);
        let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        let before = run.sup.state_file(now, wall, 7, true);

        // A failed snapshot leaves the last published state and counters intact.
        run.fake.observe_error = Some("snapshot failed".into());
        run.on(1.0);
        assert_eq!(run.sup.state_file(now, wall, 7, true), before);
        assert!(run.sup.take_dirty(), "a new allowed period is dirty");

        run.on(1.5);
        assert!(!run.sup.take_dirty(), "a continuing period stays clean");
    }

    /// The per-game signal: game 1's launch is asked for — game 0 is never launched for it, nor
    /// with the app's Allow alone; with Allow off nothing is looked at, whatever the per-game
    /// events say.
    #[test]
    fn a_game_launches_only_on_its_own_signal_and_allow() {
        let mut zero = served(0, 1, true);
        zero.fake.launch_signals = vec![1];
        zero.on_through(0.0, 40.0);
        assert!(
            zero.fake.launches.is_empty(),
            "Launch.1 never launches game 0"
        );
        assert_eq!(zero.log.count("no launch: not asked (Launch.0)"), 1);
        let mut one = served(1, 1, true);
        one.fake.launch_signals = vec![1];
        one.at(0.0, Signal::NotSet);
        one.at(0.5, Signal::Absent);
        assert_eq!((one.fake.observed, one.fake.launches.len()), (0, 0));
        one.on(1.0);
        assert_eq!(one.fake.launches.len(), 1);
    }

    /// The record's only game with one window launches on Allow alone and is brought forward
    /// without a name, as released (what an app that names nothing and asks no launch gets); a
    /// game with two windows, or one of several games, needs its `Launch.<index>` and a name.
    #[test]
    fn only_a_lone_game_with_one_window_goes_by_allow_alone() {
        let mut alone = Run::new();
        alone.on(0.0);
        assert_eq!(alone.fake.launches.len(), 1, "Allow alone launches it");
        let mut alone = Run::new();
        alone.game(&[10], true);
        alone.fake.obs.foreground = Foreground::Other {
            window: 5,
            exe: "elevated.exe".into(),
        };
        alone.on(0.0);
        assert_eq!(alone.fake.focuses.len(), 1, "its window without a name");
        for strict in [served(0, 2, true), served(0, 1, true)] {
            let mut run = strict;
            run.on_through(0.0, 40.0);
            assert!(run.fake.launches.is_empty(), "no launch on Allow alone");
            run.game(&[10], true);
            run.fake.obs.foreground = Foreground::Other {
                window: 5,
                exe: "elevated.exe".into(),
            };
            run.on_through(40.5, 45.0);
            assert!(run.fake.focuses.is_empty(), "no focus without a name");
            assert!(run.fake.launches.is_empty());
        }
    }

    /// Each game's program at its own level: an ordinary game under an administrator task only
    /// through the shell's token — never as the task — and the pid that start returns is the one
    /// tracked; an administrator game as the task. A failed token start is a failed launch,
    /// counted, with its reason, and nothing else is tried.
    #[test]
    fn an_ordinary_game_under_an_administrator_task_starts_only_unelevated() {
        use crate::{RunLevel, Start};
        assert_eq!(
            [
                Start::of(RunLevel::Highest, RunLevel::Lua),
                Start::of(RunLevel::Highest, RunLevel::Highest),
                Start::of(RunLevel::Lua, RunLevel::Lua),
            ],
            [Start::Unelevated, Start::AsTask, Start::AsTask]
        );
        let as_served = |start| {
            let mut run = Run::new();
            run.sup = Supervisor::new(record(), run.t0).serve(0, 1, true, true, start);
            run
        };
        let mut ordinary = as_served(Start::Unelevated);
        ordinary.on(0.0);
        assert_eq!(ordinary.fake.started_as, [Start::Unelevated]);
        let tracked = ordinary.sup.period.launch.as_ref().map(|l| l.pid);
        assert_eq!(tracked, Some(1001), "the pid the token start returned");
        assert_eq!(ordinary.log.count("as pid 1001, with the shell's token"), 1);
        let mut admin = as_served(Start::AsTask);
        admin.on(0.0);
        assert_eq!(admin.fake.started_as, [Start::AsTask]);
        let mut failing = as_served(Start::Unelevated);
        failing.fake.launch_error = Some(LaunchError::Other(
            "CreateProcessWithTokenW: access denied (0x80070005)".into(),
        ));
        failing.on(0.0);
        failing.on(0.5);
        assert_eq!(
            failing.fake.started_as,
            [Start::Unelevated],
            "nothing else tried"
        );
        assert_eq!(failing.sup.period.failed_starts, 1);
        assert!(failing.sup.needs_setup.is_none());
        assert_eq!(
            failing.log.count("CreateProcessWithTokenW: access denied"),
            1
        );
        // Windows asking for elevation (740) is the setup's to answer, as with the task's start.
        let mut needs_admin = as_served(Start::Unelevated);
        needs_admin.fake.launch_error = Some(LaunchError::ElevationRequired);
        needs_admin.on(0.0);
        assert!(needs_admin.sup.needs_setup.is_some() && needs_admin.sup.period.failed_starts == 0);
        let said = needs_admin.sup.needs_setup.clone().unwrap_or_default();
        assert!(
            said.contains("the shell's token") && !said.contains("runs without"),
            "{said}"
        );
    }

    /// A game the record does not let the helper launch (no «Запускать игру») is never launched,
    /// never closed as hung and never pending, whatever is asked.
    #[test]
    fn a_game_not_launched_by_its_record_is_never_launched_or_closed() {
        let mut run = served(0, 2, false);
        run.fake.launch_signals = vec![0];
        run.on_through(0.0, 40.0);
        run.game(&[11], true);
        run.on_through(40.5, 50.0);
        run.game(&[11], false);
        run.on_through(50.5, 400.0);
        assert!(run.fake.launches.is_empty() && run.fake.closes.is_empty());
        assert!(!run.sup.launch_pending());
    }

    /// A second client: launched beside a running one only on its signal; one at a time and never
    /// more clients than windows (a forged signal held set, or two sessions asking at once, is
    /// one bit); not again before the pause; and judged by a window of a NEW process, never by
    /// the client that already runs.
    #[test]
    fn a_second_client_is_bounded_by_the_slots_and_the_pause() {
        let mut run = served(0, 2, true);
        run.fake.launch_signals = vec![0];
        run.game(&[10], true);
        run.on(0.0);
        assert_eq!(
            run.fake.launches.len(),
            1,
            "one client of two: the second launched"
        );
        assert!(run.log.count("a client more: 1 of 2 windows up") >= 1);
        // Client 10's window is up all along: that is not the new client's.
        run.on_through(0.5, 61.0);
        assert_eq!(run.fake.launches.len(), 1, "one launch at a time");
        assert!(
            run.sup.launch_pending(),
            "the old client's window is not the launch's"
        );
        // The new client's window: two of two run, nothing more whatever is asked.
        run.game(&[10, 11], true);
        run.fake.obs.window_pids = vec![10, 11];
        run.on_through(61.5, 200.0);
        assert_eq!(run.fake.launches.len(), 1);
        assert!(!run.sup.launch_pending());
        // It closes: one of two again — the next launch at once, the pause long over.
        run.game(&[10], true);
        run.fake.obs.window_pids = Vec::new();
        run.on(200.5);
        assert_eq!(run.fake.launches.len(), 2);
        // That one comes and exits at once: judged by its own process — a failed start, counted;
        // the next waits out its pause.
        run.game(&[10, 12], true);
        run.fake.obs.window_pids = vec![10, 12];
        run.on(201.0);
        run.game(&[10], true);
        run.fake.obs.window_pids = Vec::new();
        run.on_through(201.5, 230.0);
        assert_eq!(run.log.count("the new client (pid 12) is gone"), 1);
        assert_eq!(run.sup.period.failed_starts, 1);
        assert_eq!(run.fake.launches.len(), 2);
        run.on_through(230.5, 300.0);
        assert_eq!(run.fake.launches.len(), 3);
    }

    /// One window, as released: the game restarted between sessions with a launcher that stays,
    /// and its window gone in the next session — closed at the released time, the launcher not a
    /// loader starting it.
    #[test]
    fn a_launcher_restarted_between_sessions_does_not_hold_the_count() {
        let mut run = Run::new();
        run.game_with_loader(&[10], &[11], true);
        run.on_through(0.0, 10.0);
        run.at(10.5, Signal::NotSet);
        run.game_with_loader(&[20], &[21], true);
        run.on_through(12.0, 99.5);
        run.game_with_loader(&[20], &[21], false);
        run.on_through(100.0, 130.0);
        assert_eq!(run.fake.closes, vec![vec![20, 21]]);
    }

    /// Two windows, asked, one up, nothing pending: launched. Its program living windowless past
    /// the window wait is ONE failed start, and nothing more is launched while it lives — also
    /// across Allow off and on; its client's window coming late fills the list, no third client;
    /// the program gone, the next launch after the pause.
    #[test]
    fn a_failed_launch_holds_the_next_while_its_program_lives() {
        let mut run = served(0, 2, true);
        run.fake.launch_signals = vec![0];
        run.game(&[10], true);
        run.on(0.0);
        assert_eq!(run.fake.launches.len(), 1, "asked, one window of two");
        run.fake.obs.game_pids = vec![10, 1001];
        run.fake.obs.loader_pids = vec![1001];
        run.on_through(0.5, 400.0);
        assert_eq!(run.sup.period.failed_starts, 1);
        assert_eq!(run.fake.launches.len(), 1, "held while its program lives");
        for cycle in 0..3 {
            let at = 401.0 + 100.0 * f64::from(cycle);
            run.at(at, Signal::NotSet);
            run.on_through(at + 2.0, at + 90.0);
        }
        assert_eq!(run.fake.launches.len(), 1, "not one more per Allow cycle");
        assert_eq!(run.sup.lingering, Some(1001));
        // Its client comes late: two windows of two — full, no third client.
        run.fake.obs.game_pids = vec![10, 1001, 13];
        run.fake.obs.window_pids = vec![10, 13];
        run.on_through(800.0, 900.0);
        assert_eq!(run.fake.launches.len(), 1);
        assert!(run.sup.period.launch.is_none() && !run.sup.launch_pending());
        // The client closes and its program goes: the next launch after the pause.
        run.fake.obs.game_pids = vec![10];
        run.fake.obs.loader_pids.clear();
        run.fake.obs.window_pids = Vec::new();
        run.on_through(900.5, 1000.0);
        assert_eq!(run.sup.lingering, None);
        assert_eq!(run.fake.launches.len(), 2);
    }

    /// All windows up and the app still asking: nothing launched, said once.
    #[test]
    fn a_full_list_launches_nothing_whatever_is_asked() {
        let mut run = served(0, 2, true);
        run.fake.launch_signals = vec![0];
        run.game(&[10, 11], true);
        run.fake.obs.window_pids = vec![10, 11];
        run.on_through(0.0, 100.0);
        assert!(run.fake.launches.is_empty());
        assert_eq!(
            run.log.count("no launch: the list is full: 2 windows of 2"),
            1
        );
    }

    /// A client replaced by the person — between two sessions or within one — needs no case of
    /// its own: one window of two, asked, launched.
    #[test]
    fn a_client_replaced_by_hand_is_no_special_case() {
        for between_sessions in [true, false] {
            let mut run = served(0, 2, true);
            run.game_with_loader(&[5], &[10], true);
            run.on_through(0.0, 10.0);
            if between_sessions {
                run.at(10.5, Signal::NotSet);
            }
            run.game_with_loader(&[6], &[20], true);
            run.on(12.0);
            run.fake.launch_signals = vec![0];
            run.on_through(12.5, 20.0);
            assert_eq!(
                run.fake.launches.len(),
                1,
                "between sessions: {between_sessions}"
            );
        }
    }

    /// A new client whose window came and is gone at the minute's mark, its process still
    /// running: a failed start, counted.
    #[test]
    fn a_new_client_without_its_window_at_the_minute_is_a_failed_start() {
        let mut run = served(0, 2, true);
        run.fake.launch_signals = vec![0];
        run.game(&[10], true);
        run.on(0.0);
        assert_eq!(run.fake.launches.len(), 1);
        run.game(&[10, 12], true);
        run.fake.obs.window_pids = vec![10, 12];
        run.on(1.0);
        run.fake.obs.window_pids = vec![10];
        run.on_through(1.5, 59.5);
        assert_eq!(run.sup.period.failed_starts, 0, "not before the minute");
        run.on(60.0);
        assert_eq!(run.log.count("the new client (pid 12) has no window"), 1);
        assert_eq!(run.sup.period.failed_starts, 1);
    }

    /// The lone game as released: anything of it running — a loader alone, or the game with its
    /// window — and nothing is launched.
    #[test]
    fn a_lone_game_launches_only_while_nothing_of_it_runs() {
        let mut loader = Run::new();
        loader.game_with_loader(&[5], &[], false);
        loader.on_through(0.0, 400.0);
        let mut up = Run::new();
        up.game(&[10], true);
        up.on_through(0.0, 400.0);
        assert!(loader.fake.launches.is_empty() && up.fake.launches.is_empty());
    }

    /// Second clients that never show a window: each a failed start after `WINDOW_WITHIN`, the
    /// first client never closed; three stop the launches, and the failed-launch mark stays while
    /// the give-up holds though the other client's window stays up.
    #[test]
    fn failing_second_clients_stop_at_three_and_keep_the_mark() {
        let mut run = served(0, 2, true);
        run.fake.launch_signals = vec![0];
        run.game(&[10], true);
        run.on_through(0.0, 1000.0);
        assert_eq!(run.fake.launches.len(), MAX_FAILED_STARTS as usize);
        assert_eq!(run.log.count("no window of a new client"), 3);
        assert!(run.sup.period.gave_up && run.sup.failed_launch());
        assert!(run.fake.closes.is_empty() && run.fake.terminated.is_empty());
        assert_eq!(
            run.sup.state(),
            HelperState::Running,
            "client 10's window is up"
        );
    }

    /* ── A game's launcher ─────────────────────────────────────────────────────────────────── */

    const STEAM: &str = r"C:\Program Files (x86)\Steam\steam.exe";

    fn steam() -> LauncherEntry {
        LauncherEntry {
            program: STEAM.into(),
            window_exe: r"C:\Program Files (x86)\Steam\bin\cef\steamwebhelper.exe".into(),
            window_class: "SDL_app".into(),
            run_level: crate::RunLevel::Lua,
            run_level_why: "test".into(),
        }
    }

    /// The record's only game, with one window — `alone` — never launched itself, with Steam as
    /// its launcher, started `start`.
    fn with_launcher(start: crate::Start) -> Run {
        let mut run = Run::new();
        run.sup = Supervisor::new(record(), run.t0)
            .serve(0, 1, false, true, crate::Start::AsTask)
            .with_launcher(Some((steam(), start)));
        run
    }

    fn launcher_window(id: usize, pid: u32) -> GameWindow {
        GameWindow {
            id,
            pid,
            minimized: false,
            launcher: true,
        }
    }

    /// The launcher is started only while its own `Launch.<index>` is held and the signal set —
    /// never on Allow alone, though the game is the record's only one with one window; another
    /// game's `Launch.<index>` does not start it; the signal off right before, it is not started.
    #[test]
    fn a_launcher_starts_only_on_its_own_launch_signal() {
        let mut run = with_launcher(crate::Start::AsTask);
        run.on_through(0.0, 40.0);
        assert!(run.fake.launches.is_empty(), "Allow alone starts nothing");
        assert_eq!(
            run.log
                .count_at(Level::Debug, "no launcher start: not asked (Launch.0)"),
            1
        );
        run.fake.launch_signals = vec![1];
        run.on_through(40.5, 45.0);
        assert!(run.fake.launches.is_empty(), "Launch.1 is another game's");
        run.fake.launch_signals = vec![0];
        run.at(45.5, Signal::NotSet);
        assert!(run.fake.launches.is_empty(), "Launch.0 without Allow");
        run.fake.rereads.push_back(Signal::NotSet);
        run.on(46.0);
        assert!(run.fake.launches.is_empty(), "the signal off right before");
        assert_eq!(run.log.count("starting the launcher"), 1, "the read before");
        run.on(46.5);
        assert_eq!(run.fake.launches, [STEAM]);
        assert_eq!(run.fake.started_as, [crate::Start::AsTask]);
        assert_eq!(
            run.log
                .count_at(Level::Info, "started the launcher steam.exe as pid"),
            1
        );
        // Nothing of it in the game's state: no launch pending, no failed start, no mark.
        assert!(!run.sup.launch_pending() && !run.sup.failed_launch());
        assert_eq!(run.sup.period.failed_starts, 0);
        assert_ne!(run.sup.state(), HelperState::Launching);
    }

    /// One start per 60 s — across sessions too, so viewers coming and going cannot start it
    /// faster — and no cap of the helper's own: the agent counts the failures. A start Windows
    /// refuses is said, and is no failed start of the game.
    #[test]
    fn a_launcher_starts_at_most_once_per_60_s() {
        let mut run = with_launcher(crate::Start::AsTask);
        run.fake.launch_signals = vec![0];
        run.on(0.0);
        run.at(1.0, Signal::NotSet);
        run.on_through(2.0, 59.5);
        assert_eq!(run.fake.launches.len(), 1, "a new session within 60 s");
        assert_eq!(
            run.log
                .count("no launcher start: started or refused less than 60.0 s ago"),
            1
        );
        run.fake.launch_error = Some(LaunchError::NotFound("the file is gone".into()));
        run.on_through(60.0, 400.0);
        assert_eq!(run.fake.launches.len(), 7, "0 s; then every 60 s to 360 s");
        assert_eq!(
            run.log
                .count_at(Level::Warn, "not started (the file is gone)"),
            6
        );
        assert!(run.sup.needs_setup.is_none() && !run.sup.failed_launch());
        assert_eq!(run.sup.period.failed_starts, 0);
    }

    /// `Launch.<index>` read held by the tick and gone right before the start (the session left
    /// the closed place): nothing is started, and the next tick asks again.
    #[test]
    fn a_launcher_is_not_started_when_its_launch_signal_went_off_during_the_tick() {
        let mut run = with_launcher(crate::Start::AsTask);
        run.fake.launch_signals = vec![0];
        run.fake.launch_answers = [Signal::Allowed, Signal::Absent].into();
        run.on(0.0);
        assert!(run.fake.launches.is_empty());
        assert_eq!(
            run.log.count_at(
                Level::Info,
                "Launch.0 went off during this tick (not held): the launcher not started"
            ),
            1
        );
        run.on(0.5);
        assert_eq!(run.fake.launches, [STEAM], "still asked: started");
    }

    /// The program's level read right before each start: the recorded one, started; another
    /// either way (a launcher that updated itself), or not read, never started — said, and read
    /// again no sooner than the interval.
    #[test]
    fn a_launcher_whose_level_changed_or_is_unread_is_not_started() {
        use crate::RunLevel;
        let mut same = with_launcher(crate::Start::AsTask);
        same.fake.launch_signals = vec![0];
        same.on(0.0);
        assert_eq!(same.fake.levels_read, [STEAM]);
        assert_eq!(same.fake.launches, [STEAM]);
        let admin = |level: RunLevel| {
            let mut run = Run::new();
            let mut launcher = steam();
            launcher.run_level = level;
            run.sup = Supervisor::new(record(), run.t0)
                .serve(0, 1, false, true, crate::Start::AsTask)
                .with_launcher(Some((launcher, crate::Start::AsTask)));
            run.fake.launch_signals = vec![0];
            run
        };
        for (recorded, now, said) in [
            (
                RunLevel::Lua,
                Ok(RunLevel::Highest),
                "its level is highest now",
            ),
            (RunLevel::Highest, Ok(RunLevel::Lua), "its level is lua now"),
            (
                RunLevel::Lua,
                Err("access denied".to_string()),
                "its level not read (access denied)",
            ),
        ] {
            let mut run = admin(recorded);
            run.fake.program_level = Some(now);
            run.on_through(0.0, 59.5);
            assert!(run.fake.launches.is_empty(), "{said}");
            assert_eq!(
                run.fake.levels_read.len(),
                1,
                "read again no sooner than 60 s"
            );
            assert_eq!(run.log.count_at(Level::Warn, said), 1);
            run.on(60.0);
            assert_eq!(run.fake.levels_read.len(), 2);
            assert!(run.fake.launches.is_empty());
        }
        let mut admin_same = admin(RunLevel::Highest);
        admin_same.fake.program_level = Some(Ok(RunLevel::Highest));
        admin_same.on(0.0);
        assert_eq!(admin_same.fake.launches, [STEAM]);
    }

    /// Each launcher at its own level: an ordinary one under an administrator task with the
    /// shell's token; a refusal asking for administrator is said, and asks for no setup.
    #[test]
    fn a_launcher_is_started_at_its_level_and_a_refusal_needs_no_setup() {
        let mut run = with_launcher(crate::Start::Unelevated);
        run.fake.launch_signals = vec![0];
        run.fake.launch_error = Some(LaunchError::ElevationRequired);
        run.on(0.0);
        assert_eq!(run.fake.started_as, [crate::Start::Unelevated]);
        assert_eq!(
            run.log
                .count_at(Level::Warn, "ERROR_ELEVATION_REQUIRED (740)"),
            1
        );
        assert!(run.sup.needs_setup.is_none());
        assert_eq!(run.sup.state(), HelperState::Waiting);
    }

    /// The launcher's processes are never the game: they are not in the look's game processes,
    /// so the launcher running is not the game running. The game itself, never launched by the
    /// helper, is never closed as hung — with the launcher beside it nothing at all is closed or
    /// ended, whatever the counts.
    #[test]
    fn a_launcher_is_never_the_game_nor_closed_with_it() {
        let mut run = with_launcher(crate::Start::AsTask);
        run.on_through(0.0, 5.0);
        assert!(run.fake.obs.game_pids.is_empty());
        assert_ne!(
            run.sup.state(),
            HelperState::Running,
            "the launcher is not the game"
        );
        // The game comes, then hangs in its crash report beside the running launcher.
        run.game(&[11], true);
        run.on_through(5.5, 20.0);
        assert_eq!(run.sup.state(), HelperState::Running);
        run.game(&[11], false);
        run.fake.obs.shown = vec![dialog("Scryde Crash Report")];
        run.on_through(20.5, 600.0);
        assert!(run.fake.closes.is_empty() && run.fake.terminated.is_empty());
        assert!(run.fake.launches.is_empty() && !run.sup.launch_pending());
    }

    /// The candidates: the game's windows with the bound class, the launcher's with its class —
    /// a window of the launcher's program that is not its window exe, or of another class, is
    /// none, whatever names it.
    #[test]
    fn only_the_launchers_window_exe_and_class_make_a_candidate() {
        let (r, l) = (record(), steam());
        let class = r.window_class.clone();
        assert_eq!(
            candidate_of(&r, Some(&l), false, true, "SDL_app"),
            Some(true)
        );
        assert_eq!(
            candidate_of(&r, Some(&l), false, true, "sdl_APP"),
            Some(true)
        );
        assert_eq!(
            candidate_of(&r, Some(&l), false, true, "Chrome_WidgetWin_1"),
            None
        );
        assert_eq!(candidate_of(&r, Some(&l), false, true, &class), None);
        assert_eq!(candidate_of(&r, None, false, true, "SDL_app"), None);
        // steam.exe's own window: not of its window exe, not the game's — no candidate.
        assert_eq!(candidate_of(&r, Some(&l), false, false, "SDL_app"), None);
        assert_eq!(candidate_of(&r, Some(&l), true, false, &class), Some(false));
        assert_eq!(candidate_of(&r, Some(&l), true, false, "SDL_app"), None);
        assert_eq!(candidate_of(&r, None, true, false, &class), Some(false));
    }

    /// A named launcher window is the one brought forward, the front judged by its process; the
    /// game's window the other rules read is never the launcher's; unnamed, it is not chosen.
    #[test]
    fn a_named_launcher_window_is_chosen_and_never_the_games_window() {
        let launcher = |named| Candidate {
            window: 0x50,
            pid: 20,
            named: Ok(named),
            launcher: true,
        };
        let game = candidate(0x10, 7, Ok(false));
        let chosen = choose_window(&[launcher(true), game.clone()], 0x50, &[7]);
        assert_eq!(chosen.named, Some((0x50, 20)));
        assert!(chosen.launcher);
        assert_eq!(
            chosen.window,
            Some((0x10, 7)),
            "the game's, though the launcher is in front"
        );
        assert_eq!(chosen.front_pids, [20]);
        let alone = choose_window(&[launcher(false)], 0x50, &[]);
        assert_eq!(
            (alone.window, alone.named, alone.launcher),
            (None, None, false)
        );
        // The game's window named as well: two names, neither followed.
        let both = choose_window(&[launcher(true), candidate(0x10, 7, Ok(true))], 0, &[7]);
        assert_eq!((both.named, both.launcher), (None, false));
        assert_eq!(both.front_pids, [7]);
    }

    /// The helper with a named launcher window: brought forward with the ladder, the signal read
    /// again first, counted nowhere in the state file; in front, never raised above a cover;
    /// unnamed, never brought forward though the game is the record's only one.
    #[test]
    fn a_named_launcher_window_is_brought_forward_and_never_raised() {
        let mut run = with_launcher(crate::Start::AsTask);
        let window = launcher_window(0x50, 20);
        run.fake.obs.foreground = Foreground::Other {
            window: 5,
            exe: "elevated.exe".into(),
        };
        run.on_through(0.0, 2.0);
        assert!(run.fake.focuses.is_empty(), "unnamed");
        run.fake.obs.named = Some(window);
        run.fake.obs.naming.named = vec![(0x50, 20)];
        run.fake.focus_works = Some(FocusMethod::SetForeground);
        run.on(2.5);
        assert_eq!(run.fake.focuses, [window]);
        assert_eq!(
            run.log.count("bringing the launcher's window to the front"),
            1
        );
        assert_eq!(
            run.log
                .count_at(Level::Info, "focus back on the launcher via"),
            1
        );
        let now = run.t0 + Duration::from_secs(3);
        let file = run.sup.state_file(now, SystemTime::UNIX_EPOCH, 7, true);
        assert_eq!((file.focus_set_foreground, file.focus_refused), (0, 0));
        // In front, under another program's window always on top: left as it is.
        run.fake.obs.foreground = Foreground::Game;
        run.fake.above = vec![(over(99), "overlay.exe", true)];
        run.on_through(3.0, 30.0);
        assert_eq!(run.fake.coverings, 0);
        assert!(run.fake.raises.is_empty() && run.fake.unpins.is_empty());
        assert_eq!(run.fake.focuses.len(), 1);
    }

    /// A record without a launcher: no `Launch.<index>` read for it, no line about one.
    #[test]
    fn a_game_without_a_launcher_says_and_starts_nothing_of_one() {
        let mut run = served(0, 1, false);
        run.fake.launch_signals = vec![0];
        run.game(&[11], true);
        run.on_through(0.0, 60.0);
        assert!(run.fake.launches.is_empty());
        assert_eq!(run.log.count("launcher"), 0);
    }
}
