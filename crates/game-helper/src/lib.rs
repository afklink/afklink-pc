//! The game helper of «Только игра»: during a session it launches the game the owner approved,
//! closes it when it hangs without its window (a crash report of its own) so it can be launched
//! again, and brings its window back to the front — and above another program's window that lies
//! over it while it has the front, making it always on top for the session when that window is
//! (the supervisor's «A game that hangs» and «A game in front, under another window»).
//!
//! # Trust
//!
//! It runs from a Task Scheduler task, at the level the launch exe needs: HIGHEST for a game whose
//! manifest (or compatibility layer) asks for administrator, LUA for any other — an ordinary game
//! never runs as administrator. What it launches and which window is the game come only from the
//! [`Record`] beside its exe in `Program Files\AFKLink\GameHelper\<SID>`, written by the app's
//! elevated setup after Windows' confirmation; users read that directory and cannot write it.
//! Nothing else configures the helper: no arguments, no config.json. It closes nothing but
//! processes of the record's two exes in its own Windows session — a game that hangs, during a
//! session — and never one whose path it cannot read.
//!
//! The app's one say is the signal ([`SIGNAL_NAME`]): an event in the session's `Local\` namespace
//! that the helper opens and closes again on every tick. Absent (the app is not running),
//! unreadable or not set: nothing is done. It is a permission, not a command — a process that
//! forges it can only make the helper launch, focus or raise the game the owner approved, or close
//! that game when it runs with no window, or start the launcher the owner approved for a game
//! (at most once per 60 s) and bring its window forward. A name the app adds
//! ([`front_name`]) only chooses which of the record's own windows — the game's or its
//! launcher's — comes forward, and never permits anything by itself.
//!
//! Its log ([`log`]) and `state.json` go to the install directory when it runs elevated, and to
//! `user\` there (writable by the owner) when it does not: an elevated helper never writes where
//! the owner's other programs could. The elevated setup logs to `setup.log` in the install
//! directory, never to the helper's file.
//!
//! # Revision
//!
//! [`HELPER_REVISION`] says which behaviour this helper has. The setup writes it into the record
//! ([`Record::helper_revision`]), and the app asks the owner to update the installed helper
//! («Нужно обновление» → «Обновить», one Windows prompt) only when the installed revision is not the
//! one it carries — not on every release: the exe embeds the app's version, so its SHA-256 changes
//! with every build even when nothing here did. Bump the revision with every change to what the
//! helper does (its supervisor, how it reads the record, launches, closes, focuses or raises the
//! game, its log or `state.json` as the app reads them), and only then.
//!
//! Revision 4 adds a game's launcher (the record's `launcher`, «Открывать лаунчер»). For a record
//! without one it behaves exactly as revision 3, so the app asks for revision 4 only where the
//! record has a launcher; anywhere else a revision-3 helper is not asked to update.

mod launch;
mod log;
mod record;
mod supervisor;
#[cfg(windows)]
mod windows;

use std::time::Duration;

pub use launch::Start;
pub use log::{
    format_line, parse_line, unix_ms, utc_stamp, HelperLog, Level, Log, LOG_FILE, LOG_MAX_BYTES,
    LOG_OLD_FILE, SETUP_LOG_FILE, SETUP_LOG_OLD_FILE,
};
pub use record::{
    check_class, check_games, check_launch_exe, check_path, default_launch_exe, file_name,
    layers_require_admin, manifest_execution_level, manifest_text, run_level_for, same_path,
    share_program, sort_games, task_level, valid_sid, ExecutionLevel, GameEntry, GamesRecord,
    LauncherEntry, Record, RunLevel, GAMES_MAX, RECORD_FORMAT, RECORD_FORMAT_GAMES,
};
pub use supervisor::{
    backoff, focus_delay, slow_tick, CloseRequest, ClosedWindow, Desktop, FocusMethod,
    FocusOutcome, Foreground, GameProcess, GameWindow, HelperState, LaunchError, Observation,
    Signal, StateFile, Supervisor, TerminateOutcome, BACKOFF_BASE, BACKOFF_MAX, CLOSE_GRACE,
    FAST_EXIT_WITHIN, FOCUS_RETRY_MAX, FOCUS_RETRY_MIN, HANDOVER_WITHIN, LAUNCHER_WAIT_MAX,
    LAUNCH_MIN_INTERVAL, MAX_FAILED_STARTS, POLL, SIGNAL_GAP_MAX, SLOW_TICK, STATE_FORMAT,
    TERMINATE_EXIT_CODE, WINDOW_LOST_AFTER, WINDOW_WITHIN,
};

/// The helper's exe in its install directory.
pub const EXE_NAME: &str = "afklink-game-helper.exe";
/// What it may do: written by the setup only (see [`Record`]).
pub const RECORD_FILE: &str = "record.json";
/// Its state for the app (see [`StateFile`]).
pub const STATE_FILE: &str = "state.json";
/// The subdirectory a helper without rights writes its log and state in.
pub const USER_DIR: &str = "user";
/// The app's signal: set while the helper may act.
pub const SIGNAL_NAME: &str = r"Local\AFKLink.GameHelper.Allow";
/// The start of the names the app marks the game's window it wants in front with ([`front_name`]).
pub const FRONT_PREFIX: &str = r"Local\AFKLink.GameHelper.Front.";

/// The event whose existence names window `window` of process `pid` as the one the app wants
/// forward. The helper only asks this of windows it matched to its record itself, so a name is a
/// yes or no about one of the game's windows, never a handle it is given (the supervisor's «A
/// named window»).
pub fn front_name(pid: u32, window: usize) -> String {
    format!("{FRONT_PREFIX}{pid}.{window:x}")
}

/// The event the app holds — its existence is the word — while a session waits on a closed window
/// of game `index` of the record (its place in the record's list): with [`SIGNAL_NAME`], what lets
/// the helper launch that game. A yes or no, never a path. Not read for a record of one game with
/// one window: there `Allow` alone is the word, as before places — but always for a game's
/// launcher, which `Allow` alone never starts.
pub fn launch_name(index: usize) -> String {
    format!(r"Local\AFKLink.GameHelper.Launch.{index}")
}

/// The state file of game `index`: [`STATE_FILE`] for the first (the name an earlier helper's
/// one game wrote, which the app reads as before), `state.<index>.json` for the others.
pub fn state_file(index: usize) -> String {
    if index == 0 {
        STATE_FILE.to_string()
    } else {
        format!("state.{index}.json")
    }
}
/// `state.json` is rewritten at least this often, so the app can tell a stopped helper by its age.
pub const STATE_REFRESH: Duration = Duration::from_secs(30);
/// The helper task's priority in Task Scheduler: 5, a normal-priority process (as programs started
/// from Explorer). Without it a task gets Task Scheduler's default 7 — below normal: under a full
/// CPU the helper's ticks then took 16–25 s (it acted on a signal read that long ago), and the game
/// it launched inherited the class. The setup writes it into the
/// record ([`Record::task_priority`]); a record without it is an older setup's, and the app asks
/// for the setup again («Нужно обновление»).
pub const TASK_PRIORITY: u8 = 5;

/// The helper's behaviour revision: bump it with every change to what the helper does, and only
/// then (see the crate's «Revision»). The setup writes it into the record; the app asks for the
/// setup again («Нужно обновление») while the installed record has another — older, newer, or none
/// (an older setup's, read as 0). A release that leaves the helper as it was keeps it, and the
/// helper installed by an earlier release works on without a prompt.
///
/// 2: the game raised above another program's window that lies over it while it has the front.
/// 4: a game's launcher — started on `Launch.<index>`, its named window brought forward; a record
/// without a launcher is served exactly as by revision 3, and the app asks for 4 only where the
/// record has one.
pub const HELPER_REVISION: u32 = 4;

/// Whether the app names `window` of `pid` now ([`front_name`]), as the helper reads it on each look:
/// `Ok(true)` the event exists, `Ok(false)` it does not, `Err` not read (another kind of object).
#[cfg(windows)]
#[doc(hidden)]
pub fn front_named(pid: u32, window: usize) -> Result<bool, String> {
    windows::front_named(pid, window)
}

/// The helper's process: runs until its task stops it; the exit code says why it could not start.
pub fn run() -> i32 {
    #[cfg(windows)]
    {
        windows::run()
    }
    #[cfg(not(windows))]
    {
        1
    }
}
