//! Settings → «Только игра» → «Запускать игру автоматически», and a game's «Если окно закрыто»
//! (`none`, «Запускать игру», «Открывать лаунчер»): the app's half of the game helper
//! (`afklink_game_helper`).
//!
//! - **The owner's choice**: config.json `game_helper` (the switch) and `game_launch_exe` (the exe
//!   to launch, when the default beside the game's exe will not do).
//! - **The launcher learned** ([`Learner`], on the watch thread, with this app's own rights): the
//!   game's own launcher, read from the parent of the game's process, kept as
//!   `game_launch_learned`. The launch exe is the owner's choice, else the one learned, else the
//!   guess by name ([`Wanted`]). The helper itself never learns anything: it launches only what its
//!   record names, and a learned file is only offered, never applied without the setup.
//! - **The setup** (`setup`): this exe again, started elevated through Windows' prompt with
//!   `--game-helper-setup` as its first argument. It alone installs, re-installs and removes the
//!   helper (its exe, the record of what it may launch, its task) and starts the task: one prompt
//!   per change. Turning the helper back on over an installation that still matches needs none.
//! - **The signal** ([`Watch`]): set only while «Только игра» and the helper are on (a game of the
//!   list has «Запускать игру»), the installed record is the list's projection ([`mismatch`]), and
//!   a session that game-only applies to has connected. Every change is logged with its reason. It fails closed: with the app gone the
//!   helper idles. An outdated helper keeps working, because what it may do is the record's, which
//!   this app reads and checks, not the helper exe's.
//! - **The name** ([`Watch::name`]): the game's window the sessions want in front
//!   (`HelperSessions::front`) is named to the helper by an event of its own
//!   (`afklink_game_helper::front_name`). The helper follows it only for a window it matched to its
//!   record itself; a helper of an earlier revision never looks, and brings forward the game's
//!   window of its own choosing.
//! - **The launch** ([`Watch::launch`]): while the signal is on, an event per record game a
//!   session waits on a closed window of (`HelperSessions::launch`, [`launch_wanted`]).
//! - **The launcher** («Открывать лаунчер»): the launcher window the owner picked
//!   ([`GameHelper::pick_launcher`]) and the program that opens it (its own, or a store client's
//!   that started it) go into the record as the game's `launcher`, through the setup like a launch
//!   exe — a record the setup would refuse asks nothing ([`GameHelper::install_wanted`]): the helper
//!   is on for it too ([`Wanted::helper_on`]), and opens it on the same `Launch.<i>`. Its window's
//!   title never leaves the config: not in the record, a log line or the counters.
//! - **The update** ([`outdated_why`]): the installed helper is outdated when its record names
//!   a helper revision this app does not take — older than the record needs (a record with a
//!   launcher needs `HELPER_REVISION`; one without, [`LAUNCHERLESS_SINCE`] or later, so a launcher
//!   alone asks owners without one for nothing), or newer than the one it carries (bumped only when
//!   the helper's behaviour changes — not by every release, whose exe and SHA-256 differ anyway) —
//!   or a task priority other than this build's. Then Settings, and a line on the main view
//!   (`home::GameNote::Update`, [`GameHelper::update_due`]), ask for this build's helper
//!   («Обновить», one Windows prompt: [`Ask::Update`]).
//! - **What the window shows** ([`HelperDto`]): the installation as read from disk and Task
//!   Scheduler (at start and whenever Settings opens, not while a change runs) and the helper's
//!   `state.json`, including the failed-launch mark («Игра не запускается», [`failed_launch`]).
//! - **Keeping the helper alive** ([`GameHelper::revive`]): a helper that stopped is started again,
//!   at most once a minute and less often while it keeps stopping.
//! - **What the viewer is told** ([`launching`]): while the helper launches the game, every live
//!   session's heartbeat says `game.launching` (`AgentControl::set_game_launching`), so the viewer
//!   shows «Игра запускается» rather than «Игра не запущена», within about a second of the change.
//! - **The helper's and the setup's logs** (`helper.log`, `setup.log`), mirrored line by line under
//!   [`HELPER_TARGET`], a system target (`log_route::SYSTEM_TARGETS`): the system log has them, and
//!   a live session's file has what the helper decided during it.

use std::ffi::OsString;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, TryLockError};
use std::time::{Duration, Instant, SystemTime};

use serde::Serialize;
use tauri::{Manager, State};

use afklink_core::config::{
    change_game_line, GameEdit, GameEntry as ListedGame, GameMark, GameRule, GamesRead,
    LauncherBinding, Refused, GAMES_MAX,
};
use afklink_core::game::{GameBinding, GameLaunch};
use afklink_core::game_access::{HelperFront, HelperSessions};
use afklink_core::{lock, AgentControl, Config};
use afklink_game_helper::{
    check_launch_exe, default_launch_exe, file_name, front_name, launch_name, parse_line,
    same_path, share_program, state_file, utc_stamp, GameEntry, GamesRecord, HelperState,
    LauncherEntry, Level, Record, RunLevel, StateFile, HELPER_REVISION, LOG_FILE, LOG_OLD_FILE,
    MAX_FAILED_STARTS, RECORD_FILE, RECORD_FORMAT_GAMES, SETUP_LOG_FILE, SETUP_LOG_OLD_FILE,
    STATE_REFRESH, TASK_PRIORITY, USER_DIR,
};
use afklink_i18n::{Locale, NativeText};
use afklink_protocol::PlaceGaveUp;

use crate::forgotten_window::{self, Forgotten};
use crate::game_only::{self, GameOnlyDto, PickedWindow};

mod setup;
#[cfg(windows)]
mod system;

/// The helper's exe, built and hashed by `build.rs`: what the setup installs.
#[cfg(windows)]
pub(crate) const HELPER: &[u8] = include_bytes!(env!("AFKLINK_GAME_HELPER_EXE"));
/// Its SHA-256, lowercase hex: the record names it, and the logs say which exe is installed. It
/// differs with every build, so it does not make an installation outdated: the revision does
/// ([`outdated_why`]).
#[cfg(windows)]
pub(crate) const HELPER_SHA256: &str = env!("AFKLINK_GAME_HELPER_SHA256");
#[cfg(not(windows))]
const HELPER_SHA256: &str = "";

/// The target the helper's own lines are mirrored under.
const HELPER_TARGET: &str = "afklink_app_lib::game_helper::helper";

/// How often the signal is decided again: the helper's own poll.
const WATCH_EVERY: Duration = afklink_game_helper::POLL;
/// Once off, the signal stays off at least this long — three of the helper's polls — so the helper
/// sees every session change, and a new session starts it afresh (its give-up and pauses forgotten).
const SIGNAL_OFF_MIN: Duration = Duration::from_millis(1500);
/// How often the record is read again from disk (removed by hand, replaced by a setup), and the
/// games' files are looked at again ([`GameHelper::look_again`]).
const RECORD_EVERY: Duration = Duration::from_secs(5);
/// How often `state.json` is read again.
const STATE_EVERY: Duration = Duration::from_secs(2);
/// … and while the signal is on — the helper may launch the game: on every look, so its
/// `launch_pending` reaches the viewer's heartbeat within about a second ([`launching`]). Two small
/// files twice a second, during a session only.
const STATE_EVERY_ALLOWED: Duration = WATCH_EVERY;
/// How often the helper's log is looked at for new lines.
const MIRROR_EVERY: Duration = Duration::from_secs(1);
/// At the app's start, the helper's lines from this long before it are mirrored too: the helper
/// starts at logon, about when the app does.
const MIRROR_BACK: Duration = Duration::from_secs(120);
/// At most this much of the helper's log is mirrored per look.
const MIRROR_MAX_BYTES: u64 = 256 * 1024;
/// The setup is given this long — the owner's answer to the prompt included — before the app stops
/// waiting for it.
const SETUP_WAIT: Duration = Duration::from_secs(180);
/// `state.json` older than this is a helper that is not running.
const STATE_STALE: Duration = Duration::from_secs(3 * STATE_REFRESH.as_secs());
/// A stopped helper's task is started again at most this often ([`GameHelper::revive`]) — and less
/// often, doubling up to [`REVIVE_MAX`], while it keeps stopping again. The first look is this long
/// after the app's start, which starts the task itself when it can ([`GameHelper::keep_running`]).
const REVIVE_EVERY: Duration = Duration::from_secs(60);
const REVIVE_MAX: Duration = Duration::from_secs(16 * 60);
/// The oldest helper revision that serves a record without a launcher as this build's does: a
/// launcher is the only thing revision 4 added (`afklink_game_helper::HELPER_REVISION`).
const LAUNCHERLESS_SINCE: u32 = 3;

/// Game platforms' clients. Steam, GOG Galaxy and Ubisoft Connect keep their games' folders under
/// their own, so the folder rule alone would learn them as the launcher; started with no arguments
/// they open themselves, not the game. Lowercase file names.
const PLATFORM_CLIENTS: &[&str] = &[
    "steam.exe",
    "galaxyclient.exe",
    "upc.exe",
    "ubisoftconnect.exe",
    "epicgameslauncher.exe",
    "battle.net.exe",
    "eadesktop.exe",
    "origin.exe",
    "riotclientservices.exe",
    // Not a client to start, but Steam's windows are its: a Steam window whose parent was not
    // read is still Steam's store, and asks first.
    "steamwebhelper.exe",
];

/// Windows' own hosts and shells, by lowercase file name: never a launcher — started bare, the
/// helper would give the guest a console, a shell or Explorer.
const WINDOWS_HOSTS: &[&str] = &[
    "conhost.exe",
    "openconsole.exe",
    "windowsterminal.exe",
    "cmd.exe",
    "powershell.exe",
    "pwsh.exe",
    "applicationframehost.exe",
    "explorer.exe",
];

/// Console and terminal windows' classes, compared case aside: never a launcher, whatever program
/// the window reports — on Windows 10 a classic console window reports its client (`python.exe`,
/// `ssh.exe`), not `conhost.exe`, and started bare that client gives the guest a shell.
const CONSOLE_CLASSES: &[&str] = &[
    "ConsoleWindowClass",
    "CASCADIA_HOSTING_WINDOW_CLASS",
    "PseudoConsoleWindow",
];

/// Why the installation is not the one the owner's settings need: each takes the signal off. An
/// outdated helper is not one of them ([`outdated`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Mismatch {
    /// No record (or none this app can read), or no task.
    NotInstalled,
    /// Installed for other games: a game added, removed or chosen again, or another number of
    /// windows of one.
    Game,
    /// Installed with another rule, launch exe or launcher for a game.
    Launch,
    /// The helper itself asks for the setup again (Windows refused its launch, 740).
    NeedsSetup,
}

impl Mismatch {
    fn why(self) -> &'static str {
        match self {
            Self::NotInstalled => "the helper is not installed",
            Self::Game => "it is installed for other games or windows",
            Self::Launch => "it is installed with another rule, launch exe or launcher for a game",
            Self::NeedsSetup => "the helper asks for the setup again",
        }
    }
}

/// The helper's row in Settings.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub(crate) struct HelperDto {
    /// The owner's switch.
    enabled: bool,
    /// The exe the helper launches for the bound game — the owner's choice, else the default; `None`
    /// when there is no game or no default: the owner picks one.
    launch_exe: Option<String>,
    launch_name: Option<String>,
    /// The record and the task are both there (for whatever game).
    installed: bool,
    /// What makes the installation not the one needed now; `None`: it is.
    mismatch: Option<Mismatch>,
    /// The installed helper is of another revision than the one this app carries, or its task was
    /// registered at an older priority ([`outdated_why`]): it works on (when nothing else differs),
    /// and Settings asks for this build's («Нужно обновление» → «Обновить», [`Ask::Update`]: the
    /// installed launch exe kept) before anything else it offers.
    outdated: bool,
    /// The launcher learned from the game's parent process, when the helper works on with another
    /// launch exe installed: Settings offers it («Заменить», [`Ask::ApplyFound`]) — while the
    /// helper is outdated, only once «Обновить» has installed this build's.
    found_launch: Option<String>,
    /// The helper's own state, from a fresh `state.json`; `None`: none, or too old.
    state: Option<HelperState>,
    /// «Игра не запускается»: the fresh `state.json`'s failed-launch mark ([`failed_launch`]).
    failed_launch: bool,
}

/// The helper's part of one game of the list, as [`HelperDto`] has it for game 1: the launch exe
/// (chosen, learned or guessed), the learned launcher offered for it, and its failed-launch mark.
#[derive(Serialize, Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct GameLaunchDto {
    launch_exe: Option<String>,
    launch_name: Option<String>,
    found_launch: Option<String>,
    failed_launch: bool,
}

/// The task as last read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TaskSeen {
    Absent,
    Present { running: bool },
}

/// What is installed, as last read.
#[derive(Clone, Debug, Default, PartialEq)]
struct Installed {
    /// As this app reads it ([`read_installed`]).
    record: Option<GamesRecord>,
    /// The record is there and could not be read.
    record_error: Option<String>,
    /// `None`: not read, or not readable — not held against the installation.
    task: Option<TaskSeen>,
}

impl Installed {
    /// Something of it is there — a record or a task: what turning the helper off removes.
    fn present(&self) -> bool {
        self.record.is_some() || matches!(self.task, Some(TaskSeen::Present { .. }))
    }

    /// The record is there and the task too (or the task could not be read).
    fn complete(&self) -> bool {
        self.record.is_some() && self.task != Some(TaskSeen::Absent)
    }

    fn describe(&self) -> String {
        let record = match (&self.record, &self.record_error) {
            (Some(r), _) => format!(
                "record: format {}, games [{}], helper revision {}, exe {}",
                r.format,
                r.games
                    .iter()
                    .map(|g| format!(
                        "{} class {}, {} window(s), launch {}, run level {}{}",
                        g.window_exe,
                        g.window_class,
                        g.slots,
                        g.launch.as_deref().unwrap_or("-"),
                        g.run_level.as_str(),
                        // The program only, as the launch exe: not its window's exe or class.
                        g.launcher.as_ref().map_or(String::new(), |l| format!(
                            ", launcher {} at run level {}",
                            l.program,
                            l.run_level.as_str()
                        ))
                    ))
                    .collect::<Vec<_>>()
                    .join("; "),
                r.helper_revision
                    .map_or_else(|| "- (none: 0)".to_string(), |v| v.to_string()),
                r.helper_sha256
            ),
            (None, Some(e)) => format!("record unreadable ({e})"),
            (None, None) => "no record".to_string(),
        };
        let task = match self.task {
            Some(TaskSeen::Absent) => "no task",
            Some(TaskSeen::Present { running: true }) => "task running",
            Some(TaskSeen::Present { running: false }) => "task not running",
            None => "task not read",
        };
        format!("{record}; {task}")
    }
}

/// Where the launch exe comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LaunchFrom {
    /// The owner chose it in Settings (the game's `launch_exe`).
    Chosen,
    /// Learned from the game's parent process (the game's `launch_learned`).
    Learned,
    /// The guess by name beside the game's exe (`default_launch_exe`).
    Guessed,
}

impl LaunchFrom {
    fn as_str(self) -> &'static str {
        match self {
            Self::Chosen => "chosen by the owner",
            Self::Learned => "learned from the game's parent process",
            Self::Guessed => "guessed beside the game's exe",
        }
    }
}

/// One game of the settings' list as the record should have it. No id, name or title: a renamed
/// game or window is the same game.
#[derive(Clone, Debug, PartialEq, Eq)]
struct WantedGame {
    window_exe: String,
    window_class: String,
    /// Its windows: the clients the helper may run of it.
    slots: u32,
    /// Its rule is «Запускать игру».
    launches: bool,
    /// The launch exe the settings want for it, whatever the rule — the owner's choice, else the
    /// one learned, else the guess by name.
    exe: Option<String>,
    from: Option<LaunchFrom>,
    /// Its launcher: its rule is «Открывать лаунчер» and the launcher window the owner picked is
    /// one it can use (`ListedGame::launcher`). Never with `launches`.
    launcher: Option<setup::Launcher>,
}

impl WantedGame {
    /// As the settings have it, with no file-system call: the guess is [`Self::guessed`]'s.
    fn of(game: &ListedGame) -> Self {
        let binding = game.binding();
        let (exe, from) = match (game.launch_exe(), game.launch_learned()) {
            (Some(chosen), _) => (Some(chosen.to_string()), Some(LaunchFrom::Chosen)),
            (None, Some(learned)) => (Some(learned.to_string()), Some(LaunchFrom::Learned)),
            (None, None) => (None, None),
        };
        Self {
            window_exe: binding.exe_path.clone(),
            window_class: binding.window_class.clone(),
            slots: u32::try_from(game.windows().len()).unwrap_or(u32::MAX),
            launches: game.rule() == GameRule::Launch,
            exe,
            from,
            launcher: game.launcher().map(|l| setup::Launcher {
                program: l.program.clone(),
                window_exe: l.exe.clone(),
                window_class: l.class.clone(),
            }),
        }
    }

    /// With no launch exe chosen or learned, the guess by name beside the window's exe: a
    /// file-system call, never made under the config's lock.
    fn guessed(mut self) -> Self {
        if self.exe.is_none() {
            self.exe = default_launch_exe(&self.window_exe, Path::is_file);
            self.from = self.exe.as_ref().map(|_| LaunchFrom::Guessed);
        }
        self
    }

    /// Its rule needs the helper: «Запускать игру», or «Открывать лаунчер» with a launcher it can
    /// use.
    fn wants_helper(&self) -> bool {
        self.launches || self.launcher.is_some()
    }

    /// As the setup puts it in the record: the launch exe and the launcher only by the rule.
    fn projected(&self) -> setup::Game {
        setup::Game {
            window_exe: self.window_exe.clone(),
            window_class: self.window_class.clone(),
            slots: self.slots,
            launch: self.exe.clone().filter(|_| self.launches),
            launcher: self.launcher.clone(),
        }
    }

    /// Whether the record's launcher for it (`installed`) is the one wanted: the same program,
    /// window exe and class — or none, for none.
    fn launcher_fits(&self, installed: Option<&LauncherEntry>) -> bool {
        match (&self.launcher, installed) {
            (None, None) => true,
            (Some(w), Some(i)) => {
                same_path(&i.program, &w.program)
                    && i.is_window_exe(&w.window_exe)
                    && i.class_matches(&w.window_class)
            }
            _ => false,
        }
    }

    /// Whether the record's launch exe for it (`installed`) is the one wanted. Another one still
    /// is when the one wanted was only learned (the owner chose none): learning never takes a
    /// working helper off; Settings offers the learned exe instead ([`found_launch`]).
    fn fits(&self, installed: Option<&str>) -> bool {
        match (self.launches, self.exe.as_deref(), installed) {
            (false, _, None) => true,
            (true, Some(exe), Some(installed)) => {
                same_path(installed, exe) || self.from == Some(LaunchFrom::Learned)
            }
            _ => false,
        }
    }
}

/// The settings' list as the record should have it, in the owner's order; `games` is `None` when
/// the list is unreadable.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Wanted {
    games: Option<Vec<WantedGame>>,
}

impl Wanted {
    /// The list as read under the config's lock: no file-system call ([`Self::guessed`] after).
    fn listed(config: &Config) -> Self {
        Self::listed_without(config, None)
    }

    /// [`Self::listed`] with the game with id `without` left out.
    fn listed_without(config: &Config, without: Option<&str>) -> Self {
        Self {
            games: match config.games() {
                GamesRead::List(list) => Some(
                    list.iter()
                        .filter(|g| Some(g.id()) != without)
                        .map(WantedGame::of)
                        .collect(),
                ),
                GamesRead::Unreadable => None,
            },
        }
    }

    /// Every game's launch exe guessed where none is chosen or learned: outside the lock.
    fn guessed(self) -> Self {
        Self {
            games: self
                .games
                .map(|games| games.into_iter().map(WantedGame::guessed).collect()),
        }
    }

    /// With the installed launch exe where the one wanted was only learned: applying that takes the
    /// owner's «Заменить» ([`Ask::ApplyFound`]).
    fn keeping(mut self, installed: &Installed) -> Self {
        let Some(record) = &installed.record else {
            return self;
        };
        for game in self.games.iter_mut().flatten() {
            let kept = record_index(record, &game.window_exe, &game.window_class)
                .and_then(|i| record.games[i].launch.clone());
            if game.from == Some(LaunchFrom::Learned) && kept.is_some() {
                game.exe = kept;
            }
        }
        self
    }

    #[cfg(test)]
    fn of(config: &Config) -> Self {
        Self::listed(config).guessed()
    }

    /// A helper is wanted: a game of a readable list needs it ([`WantedGame::wants_helper`]). With
    /// none, the switch shows off and the signal stays off, as with the helper off.
    fn helper_on(&self) -> bool {
        self.games.iter().flatten().any(WantedGame::wants_helper)
    }

    /// The first game: the one Settings shows.
    fn first(&self) -> Option<&WantedGame> {
        self.games.as_ref()?.first()
    }

    fn describe(&self) -> String {
        let Some(games) = &self.games else {
            return "the game list is unreadable".to_string();
        };
        let game = |g: &WantedGame| {
            format!(
                "{} class {}, {} window(s), {}launch {}{}",
                g.window_exe,
                g.window_class,
                g.slots,
                if g.launches {
                    "«Запускать игру», "
                } else {
                    ""
                },
                match (&g.exe, g.from) {
                    (Some(exe), Some(from)) => format!("{exe} ({})", from.as_str()),
                    _ => "-".to_string(),
                },
                // The program only, as the launch exe: not its window's exe, class or title.
                g.launcher.as_ref().map_or(String::new(), |l| format!(
                    ", «Открывать лаунчер» with {}",
                    l.program
                ))
            )
        };
        format!(
            "[{}]",
            games.iter().map(game).collect::<Vec<_>>().join("; ")
        )
    }
}

/// [`Wanted::helper_on`] from the rules alone: no launch exe looked for, for a reader under the
/// config's lock.
fn helper_wanted(config: &Config) -> bool {
    Wanted::listed(config).helper_on()
}

/// A game's programs as its record entry holds them ([`WantedGame::projected`]): the window exe,
/// and the launch exe by the rule — the guess aside: no file-system call under the config's lock.
fn programs(game: &ListedGame) -> (String, Option<String>) {
    let wanted = WantedGame::of(game);
    (wanted.window_exe, wanted.exe.filter(|_| wanted.launches))
}

/// A change of the list (`AgentControl::add_game`, `edit_game`) refused where it makes two games
/// share a program — the record's own rule ([`share_program`]), which the setup would refuse after
/// the prompt: the id of the game that already has it. A launcher is checked with the whole record
/// before the prompt ([`GameHelper::install_wanted`]).
pub(crate) fn programs_apart(before: &Config, after: &Config) -> Result<(), Refused> {
    let (GamesRead::List(old), GamesRead::List(new)) = (before.games(), after.games()) else {
        return Ok(());
    };
    let kept = |g: &ListedGame| {
        old.iter()
            .any(|o| o.id() == g.id() && programs(o) == programs(g))
    };
    for (i, a) in new.iter().enumerate() {
        for b in &new[i + 1..] {
            if share_program(&programs(a), &programs(b)) && !(kept(a) && kept(b)) {
                let owner = if kept(a) { a } else { b };
                return Err(Refused::InList(owner.id().to_string()));
            }
        }
    }
    Ok(())
}

/// The settings' projection the setup installs ([`WantedGame::projected`]), or why there is none.
fn projection(wanted: &Wanted) -> Result<Vec<setup::Game>, (Failure, String)> {
    let failed = |why: &str| Err((Failure::Failed, why.to_string()));
    match &wanted.games {
        None => failed("the game list is unreadable"),
        Some(games) if games.is_empty() => failed("no game is chosen"),
        Some(_) if !wanted.helper_on() => failed(
            "no game of the list has «Запускать игру», or «Открывать лаунчер» with a launcher",
        ),
        Some(games) => match games.iter().find(|g| g.launches && g.exe.is_none()) {
            Some(g) => Err((
                Failure::NotFound,
                format!("no launch exe beside {}, none chosen", g.window_exe),
            )),
            None => Ok(games.iter().map(WantedGame::projected).collect()),
        },
    }
}

/// Whether the record `install` makes has the same games at the same indices as `record`.
fn same_indices(record: &GamesRecord, install: &setup::Install) -> bool {
    let levels = install.uniform(RunLevel::Lua, "");
    install.entries(levels).is_ok_and(|new| {
        new.len() == record.games.len()
            && new
                .iter()
                .enumerate()
                .all(|(i, g)| record_index(record, &g.window_exe, &g.window_class) == Some(i))
    })
}

/// The record's index of the game whose window is `window_exe`'s with `window_class`: the one map
/// from the settings' list, in the owner's order, to the record's, which the setup sorts.
fn record_index(record: &GamesRecord, window_exe: &str, window_class: &str) -> Option<usize> {
    record.games.iter().position(|g| {
        same_path(&g.window_exe, window_exe)
            && g.window_class
                .trim()
                .eq_ignore_ascii_case(window_class.trim())
    })
}

/// What keeps the installation from being the one needed: no record (this app reads and checks it)
/// or no task; the record is not the settings' projection — another set of games or of windows
/// ([`Mismatch::Game`]), another rule, launch exe or launcher for a game ([`Mismatch::Launch`],
/// unless only a learned launch exe differs: [`WantedGame::fits`], [`WantedGame::launcher_fits`]); or the helper asking for the setup again. Which
/// revision of the helper is installed is not one of them ([`outdated`]): the record, not the
/// helper exe, says what the helper may launch and which windows it may bring to the front.
fn mismatch(
    installed: &Installed,
    wanted: &Wanted,
    state: Option<HelperState>,
) -> Option<Mismatch> {
    let Some(record) = &installed.record else {
        return Some(Mismatch::NotInstalled);
    };
    if installed.task == Some(TaskSeen::Absent) {
        return Some(Mismatch::NotInstalled);
    }
    let Some(games) = &wanted.games else {
        return Some(Mismatch::Game);
    };
    let mut matched: Vec<usize> = Vec::new();
    for game in games {
        match record_index(record, &game.window_exe, &game.window_class) {
            Some(i) if record.games[i].slots == game.slots && !matched.contains(&i) => {
                matched.push(i);
            }
            _ => return Some(Mismatch::Game),
        }
    }
    if matched.len() != record.games.len() {
        return Some(Mismatch::Game);
    }
    if !games.iter().zip(&matched).all(|(g, &i)| {
        g.fits(record.games[i].launch.as_deref())
            && g.launcher_fits(record.games[i].launcher.as_ref())
    }) {
        return Some(Mismatch::Launch);
    }
    (state == Some(HelperState::NeedsSetup)).then_some(Mismatch::NeedsSetup)
}

/// The learned launcher Settings offers in place of an installed launch exe — the first in the
/// owner's order, with its game's position in the list: the helper works on with the installed one
/// until the owner applies it. Only where [`mismatch`] found none.
fn found_launch(installed: &Installed, wanted: &Wanted) -> Option<(usize, String)> {
    let record = installed.record.as_ref()?;
    wanted
        .games
        .iter()
        .flatten()
        .enumerate()
        .find_map(|(at, g)| {
            let entry = &record.games[record_index(record, &g.window_exe, &g.window_class)?];
            let (exe, installed) = (g.exe.as_deref()?, entry.launch.as_deref()?);
            (g.launches && g.from == Some(LaunchFrom::Learned) && !same_path(installed, exe))
                .then(|| (at, exe.to_string()))
        })
}

/// The installation as last read, against the settings: one copy of it, judged by [`mismatch`],
/// [`found_launch`] and [`outdated`] with no lock held ([`GameHelper::fit_with`]).
struct Fit {
    installed: Installed,
    wanted: Wanted,
    mismatch: Option<Mismatch>,
    /// [`found_launch`], only where nothing else differs.
    found: Option<String>,
    /// The position in the list of the game `found` is for.
    found_at: Option<usize>,
    /// [`outdated`]: another revision of the helper is installed, or its task at an older priority.
    outdated: bool,
}

impl Fit {
    #[cfg(test)]
    fn of(installed: Installed, config: &Config, state: Option<HelperState>) -> Self {
        Self::with(installed, Wanted::of(config), state)
    }

    fn with(installed: Installed, wanted: Wanted, state: Option<HelperState>) -> Self {
        let mismatch = mismatch(&installed, &wanted, state);
        let (found_at, found) = match mismatch {
            None => found_launch(&installed, &wanted).unzip(),
            Some(_) => (None, None),
        };
        let outdated = outdated(&installed, HELPER_REVISION);
        Self {
            installed,
            wanted,
            mismatch,
            found,
            found_at,
            outdated,
        }
    }
}

/// What the owner asked for when the helper is turned on or set up again ([`GameHelper::turn_on`]).
/// Every setup installs this build's helper; each ask its own games ([`plan`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ask {
    /// The switch on, «Разрешить», a file chosen («Выбрать», «Изменить»): the setup only when the
    /// installation does not match ([`mismatch`]), with the settings' projection.
    Switch,
    /// «Обновить» by «Нужно обновление»: this build's helper in place of an outdated one, with the
    /// games its record names. A learned launcher is not applied with it: Settings offers it
    /// after («Найден другой файл запуска»): the update before the file.
    Update,
    /// «Заменить» by «Найден другой файл запуска»: the settings' projection, the learned launchers
    /// in place of the launch exes the record names.
    ApplyFound,
}

impl Ask {
    fn as_str(self) -> &'static str {
        match self {
            Self::Switch => "the switch on («Разрешить», or a launch exe chosen)",
            Self::Update => "«Обновить»: this build's helper, the installed games kept",
            Self::ApplyFound => {
                "«Заменить»: the learned launcher in place of the installed launch exe"
            }
        }
    }
}

/// What turning the helper on does ([`plan`]).
#[derive(Clone, Debug, PartialEq, Eq)]
enum Plan {
    /// No setup: the installation is what was asked for already — why.
    Ready(&'static str),
    /// The setup, installing `games` — why.
    Setup {
        games: Vec<setup::Game>,
        why: String,
    },
}

/// Which setup `ask` needs over the installation as read (`fit`), and the games it installs. An
/// installation that does not match ([`mismatch`]: none, or no record this app can read, other
/// games, another file chosen, Windows' 740) is set up as the settings want — `wanted`, their
/// projection — whatever was asked: Settings shows «Нужно разрешение» + «Разрешить» there, and a
/// button pressed just before is that. Otherwise only a button runs the setup: «Обновить» while an
/// outdated helper is installed, with the games its record names; «Заменить» while a learned
/// launcher differs from the installed one ([`found_launch`]), with the projection.
fn plan(ask: Ask, fit: &Fit, wanted: &[setup::Game]) -> Plan {
    if let Some(m) = fit.mismatch {
        return Plan::Setup {
            games: wanted.to_vec(),
            why: format!("{}: the helper as the settings want it", m.why()),
        };
    }
    match ask {
        Ask::Switch => Plan::Ready("the installation already matches"),
        Ask::Update => match (&fit.installed.record, fit.outdated) {
            (Some(record), true) => Plan::Setup {
                games: record.games.iter().map(setup::Game::from).collect(),
                why: format!(
                    "the owner asked for this build's helper (installed: {}); the games its record \
                     names are kept{}",
                    outdated_why(&fit.installed, HELPER_REVISION)
                        .unwrap_or_else(|| record.helper_sha256.clone()),
                    match &fit.found {
                        Some(found) => format!(
                            ", the learned launcher ({found}) is not applied with it — Settings \
                             offers it after the update"
                        ),
                        None => String::new(),
                    }
                ),
            },
            _ => Plan::Ready(
                "the installed helper is of this build's revision already: nothing to update",
            ),
        },
        Ask::ApplyFound => match &fit.found {
            Some(found) => Plan::Setup {
                games: wanted.to_vec(),
                why: format!(
                    "the owner applied the launcher learned from the game's parent process \
                     ({found}) in place of the installed launch exe"
                ),
            },
            None => Plan::Ready(
                "no learned launcher differs from the installed launch exe: nothing to apply \
                 (applied already, a file chosen since, or the helper off)",
            ),
        },
    }
}

/// A process in Windows' list (`platform::processes`): its id, its parent's, its exe's file name.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Listed {
    pid: u32,
    parent: u32,
    name: String,
}

/// What the limited query right reads of a process (`platform::process`) — Windows grants it for
/// processes running with rights too (measured).
#[derive(Clone, Debug, PartialEq, Eq)]
struct ProcessSeen {
    path: String,
    /// When it started, in 100 ns units since 1601.
    started: u64,
    session: u32,
    alive: bool,
}

/// Whether the game's parent process is its launcher — the exe to learn — or why not. It has to be
/// alive and older than the game (an id is reused: a «parent» started after the game is another
/// process), an `.exe`, not the game's own exe, not AFKLink's (the helper's launches come from
/// Program Files) nor a game platform's client ([`PLATFORM_CLIENTS`]), and in the window exe's
/// folder or one above it — but not a drive's root: Explorer, consoles and other programs' folders
/// are none of those.
fn launcher_of(
    window_exe: &str,
    game: &ProcessSeen,
    parent: &Result<ProcessSeen, String>,
) -> Result<String, String> {
    let parent = parent
        .as_ref()
        .map_err(|e| format!("its parent not read ({e}): exited, or not readable"))?;
    let path = parent.path.as_str();
    if !parent.alive {
        return Err(format!("its parent ({path}) has exited"));
    }
    if parent.started >= game.started {
        return Err(format!(
            "its parent's id belongs to a process started after the game ({path}): the parent \
             has exited"
        ));
    }
    if !path.to_ascii_lowercase().ends_with(".exe") {
        return Err(format!("its parent is not an .exe ({path})"));
    }
    if same_path(path, window_exe) {
        return Err("its parent is the game's own exe".to_string());
    }
    let name = file_name(path).to_ascii_lowercase();
    if name.starts_with("afklink") {
        return Err(format!("its parent is AFKLink's own ({path})"));
    }
    if PLATFORM_CLIENTS.contains(&name.as_str()) {
        return Err(format!(
            "its parent is a game platform's client ({path}): it starts games by their id, not by \
             itself"
        ));
    }
    if !folder_holds(path, window_exe) {
        return Err(format!(
            "its parent is outside the game's folder and those above it ({path})"
        ));
    }
    Ok(path.to_string())
}

/// `outer`'s folder is `inner`'s folder or one above it — and not a drive's root.
fn folder_holds(outer: &str, inner: &str) -> bool {
    let folder = |path: &str| -> Vec<String> {
        let mut parts: Vec<String> = path
            .trim()
            .replace('/', "\\")
            .to_lowercase()
            .split('\\')
            .filter(|part| !part.is_empty())
            .map(str::to_string)
            .collect();
        parts.pop();
        parts
    };
    let (outer, inner) = (folder(outer), folder(inner));
    outer.len() >= 2 && outer.len() <= inner.len() && inner[..outer.len()] == outer[..]
}

/// A game platform's client ([`PLATFORM_CLIENTS`]), by its exe's file name.
fn platform_client(path: &str) -> bool {
    PLATFORM_CLIENTS.contains(&file_name(path).to_ascii_lowercase().as_str())
}

/// Why the window the owner picked is not a game's launcher: `Game` and `System` have their words
/// in the picker («Это окно самой игры», «Это системное окно Windows»), `Store` asks first
/// («Показывать гостям магазин?»).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LauncherRefused {
    /// The game's own program.
    Game,
    /// Windows' own host or shell ([`WINDOWS_HOSTS`]), as the program or the window's, or a
    /// console or terminal window by its class ([`CONSOLE_CLASSES`]).
    System,
    /// A store's client, not confirmed yet.
    Store,
    /// Anything else the list's rule refuses (`LauncherBinding::unusable`).
    Unusable,
}

impl LauncherRefused {
    /// The window's word for it.
    fn code(self) -> &'static str {
        match self {
            Self::Game => "launcher_game",
            Self::System => "launcher_system",
            Self::Store => "launcher_store",
            Self::Unusable => "failed",
        }
    }
}

/// The launcher binding of the window the owner picked for the game bound to `game`, or why not:
/// not the game's own program, nor Windows' own host or shell, nor a console or terminal window
/// by its class. The program that opens it is its process's parent (`parent`) when that is a store's client —
/// Steam's window is `steamwebhelper.exe`'s, started by `steam.exe` — else the window's own
/// program: a game's updater's parent is a temporary file. A store's client, as either, needs the
/// owner's word first (`confirmed`).
fn launcher_pick(
    game: &GameBinding,
    picked: &PickedWindow,
    parent: Option<&str>,
    confirmed: bool,
) -> Result<LauncherBinding, LauncherRefused> {
    let exe = picked.exe_path.as_str();
    if game.exe_matches(exe) {
        return Err(LauncherRefused::Game);
    }
    let program = parent.filter(|p| platform_client(p)).unwrap_or(exe);
    if [program, exe]
        .iter()
        .any(|p| WINDOWS_HOSTS.contains(&file_name(p).to_ascii_lowercase().as_str()))
    {
        tracing::debug!("game helper: the picked launcher window's program is a Windows host");
        return Err(LauncherRefused::System);
    }
    let class = picked.class.trim();
    if let Some(console) = CONSOLE_CLASSES
        .iter()
        .find(|c| c.eq_ignore_ascii_case(class))
    {
        tracing::debug!(
            class = console,
            "game helper: the picked launcher window is a console or terminal window"
        );
        return Err(LauncherRefused::System);
    }
    let binding = LauncherBinding {
        exe: exe.to_string(),
        class: picked.class.clone(),
        title: picked.title.clone(),
        program: program.to_string(),
    };
    if let Some(why) = binding.unusable(game) {
        tracing::debug!("game helper: the picked launcher window cannot be used: {why}");
        return Err(LauncherRefused::Unusable);
    }
    if !confirmed && (platform_client(program) || platform_client(exe)) {
        return Err(LauncherRefused::Store);
    }
    Ok(binding)
}

/// The installation asks for this build's setup, though its record may match the settings:
/// [`outdated_why`].
fn outdated(installed: &Installed, revision: u32) -> bool {
    outdated_why(installed, revision).is_some()
}

/// Why the installed record asks for this build's setup, if it does: it names a helper revision
/// this app does not take — newer than the one it carries (`revision`, `HELPER_REVISION`: after a
/// downgrade), or older than the record needs: `revision` for a record with a launcher (no older
/// helper opens one), [`LAUNCHERLESS_SINCE`] for one without (those serve it as this build's, so
/// the launcher asks for no update where nobody picked one); a record from before revisions names
/// none and counts as 0 — or its task was registered at another priority than
/// [`TASK_PRIORITY`] (an older setup left Task Scheduler's default, 7: below normal). The helper
/// exe's SHA-256 is not a reason: it changes with every build (the exe embeds the app's version),
/// so a release that leaves the helper as it was asks nothing. Either way the helper works on as it
/// is (the signal does not count this), and Settings and the main view ask for the update until the
/// owner installs this build's: «Обновить», through Windows' prompt ([`Ask::Update`]) — the setup
/// puts this build's helper in place, writes its revision and registers its task again, at
/// [`TASK_PRIORITY`].
fn outdated_why(installed: &Installed, revision: u32) -> Option<String> {
    let record = installed.record.as_ref()?;
    let mut why = Vec::new();
    let installed_revision = record.helper_revision.unwrap_or(0);
    let launcher = record.games.iter().any(|g| g.launcher.is_some());
    let needed = if launcher {
        revision
    } else {
        revision.min(LAUNCHERLESS_SINCE)
    };
    if installed_revision < needed || installed_revision > revision {
        why.push(format!(
            "its helper is of revision {installed_revision}{} (exe {}), this app carries revision \
             {revision} and takes {needed} or later for a record {}",
            if record.helper_revision.is_none() {
                " (a setup from before revisions)"
            } else {
                ""
            },
            record.helper_sha256,
            if launcher {
                "with a launcher"
            } else {
                "without a launcher"
            }
        ));
    }
    match record.task_priority {
        Some(p) if p == TASK_PRIORITY => {}
        Some(p) => why.push(format!(
            "its task registered at priority {p} (this build registers {TASK_PRIORITY}, normal)"
        )),
        None => why.push(format!(
            "its task registered by an older setup that set no priority, at Task Scheduler's \
             default priority 7 (below normal; this build registers {TASK_PRIORITY}, normal)"
        )),
    }
    (!why.is_empty()).then(|| why.join("; "))
}

/// `record.json` as this app reads it: this build's setup's as written; an earlier setup's format 1
/// as its one game with one window, launched — so a list of exactly that game matches it, and the
/// helper installed with it works on until its revision asks for «Обновить».
fn read_installed(bytes: &[u8]) -> Result<GamesRecord, String> {
    #[derive(serde::Deserialize)]
    struct Format {
        format: u32,
    }
    let Format { format } =
        serde_json::from_slice(bytes).map_err(|e| format!("{RECORD_FILE} unreadable: {e}"))?;
    if format == RECORD_FORMAT_GAMES {
        return GamesRecord::parse(bytes);
    }
    let one = Record::parse(bytes)?;
    Ok(GamesRecord {
        format: one.format,
        helper_sha256: one.helper_sha256,
        sid: one.sid,
        written_ms: one.written_ms,
        task_priority: one.task_priority,
        helper_revision: one.helper_revision,
        games: vec![GameEntry {
            window_exe: one.window_exe,
            window_class: one.window_class,
            slots: 1,
            run_level: one.run_level,
            run_level_why: one.run_level_why,
            launch: Some(one.launch_exe),
            launcher: None,
        }],
    })
}

/// What [`decide`] takes for «Только игра»: the switch — or, with places served, any armed session
/// on a game slot, whatever the switch (the core lists exactly those in
/// `HelperSessions::game_only`).
fn game_only_or_places(game_only: bool, places: bool) -> bool {
    game_only || places
}

/// Whether the helper may act now; the reason when not. `seen`: the live sessions in one look
/// (`AgentControl::helper_sessions`) — the helper acts only for a **connected** one game-only
/// applies to: with «Только для гостей» on, the owner's own get the whole desktop and never let it
/// act, and a session still connecting (an attempt that may never connect) does not either.
fn decide(
    seen: &HelperSessions,
    game_only: bool,
    enabled: bool,
    mismatch: Option<Mismatch>,
) -> Result<(), String> {
    if !enabled {
        return Err(
            "the helper is off: no game of the list has «Запускать игру» or «Открывать лаунчер»"
                .into(),
        );
    }
    if !game_only {
        return Err("«Только игра» is off".into());
    }
    if let Some(m) = mismatch {
        return Err(format!("the installation does not match: {}", m.why()));
    }
    if seen.game_only.is_empty() {
        let live = seen.live;
        return Err(if live == 0 {
            "no live session".into()
        } else if !seen.game_only_connecting.is_empty() {
            format!(
                "no connected session in game-only yet: {} still connecting ({:?}), {} of {live} \
                 live connected — the helper acts once the viewer receives, and an attempt that \
                 never connects never touches the game",
                seen.game_only_connecting.len(),
                seen.game_only_connecting,
                seen.connected
            )
        } else {
            format!(
                "no live session in game-only: {live} live, all the owner's own with «Только для \
                 гостей» on (the whole desktop never launches the game)"
            )
        });
    }
    Ok(())
}

/// The newest of the states read, if fresh.
fn fresh_state(states: Vec<StateFile>, now: SystemTime) -> Option<StateFile> {
    let newest = states.into_iter().max_by_key(|s| s.updated_ms)?;
    let age = afklink_game_helper::unix_ms(now).saturating_sub(newest.updated_ms);
    (age <= STATE_STALE.as_millis() as u64).then_some(newest)
}

/// «Игра не запускается» in Settings: the helper gave up launching the game and it has not run
/// since — the fresh `state.json`'s failed-launch mark, which the helper keeps across sessions and
/// its own restarts until the game runs a minute with its window. An older helper's file has no
/// mark: then its `gave_up`, which lasts the session only. A stale file is no helper: nothing.
fn failed_launch(state: Option<&StateFile>) -> bool {
    state.is_some_and(|s| s.failed_launch_since_ms.is_some() || s.state == HelperState::GaveUp)
}

/// Whether a stopped helper's task should be started again ([`GameHelper::revive`]): the owner's
/// switch on, a record installed and the task not known gone — and no fresh `state.json`. Whether
/// the installation matches the settings does not count: a helper that does not match acts on
/// nothing, and the window asks for the setup («Нужно разрешение»), which starts the task itself.
fn revive_wanted(enabled: bool, installed: &Installed, fresh: bool) -> bool {
    enabled && !fresh && installed.record.is_some() && installed.task != Some(TaskSeen::Absent)
}

/// How long after the last look the next one is, `tries` restarts in a row having found the helper
/// stopped again: [`REVIVE_EVERY`], doubling to [`REVIVE_MAX`].
fn revive_delay(tries: u32) -> Duration {
    REVIVE_EVERY
        .saturating_mul(1 << tries.min(8))
        .min(REVIVE_MAX)
}

/// Whether the sessions' heartbeats say the helper is launching the game: only while the signal lets
/// the helper act, and its fresh `state.json` ([`fresh_state`]; a stale one is none) says a launch
/// of its own waits for the game's window, or that it is about to launch the game again (its
/// window gone while its process runs, or being closed as hung): `launch_pending`. An older
/// helper's file has no such field and reads as not launching. `state.json` is read on every look
/// while the signal is on, so a change reaches the viewer within about a second.
fn launching(signal_on: bool, state: Option<&StateFile>) -> bool {
    signal_on && state.is_some_and(|s| s.launch_pending)
}

/// What the sessions are told of a game's launch. For places, a held launch request may wait
/// behind another client without the helper setting `launch_pending`. A failed attempt ends
/// that inference. `can_launch` means places are served and the setup matches ([`launchable`]).
fn game_launch(on: bool, state: Option<&StateFile>, can_launch: bool, asked: bool) -> GameLaunch {
    if launching(on, state)
        || (on
            && can_launch
            && asked
            && state.is_some_and(|s| s.failed_starts == 0 && s.state != HelperState::GaveUp))
    {
        GameLaunch::Pending
    } else {
        gave_up_now(state)
            .filter(|_| can_launch && on)
            .map_or(GameLaunch::None, GameLaunch::Failed)
    }
}

/// What `evaluate` tells the sessions of this game, using its own state and held launch event.
fn launch_at<'a>(
    on: bool,
    fit: &Fit,
    states: &'a [Option<StateFile>],
    position: usize,
    places: bool,
    event_held: impl FnOnce(usize) -> bool,
) -> (Option<&'a StateFile>, GameLaunch, bool) {
    let index = record_index_at(fit, position);
    let state = index.and_then(|i| states.get(i)?.as_ref());
    let asked = index.is_some_and(event_held);
    let launch = game_launch(on, state, places && launchable(fit, position), asked);
    (state, launch, asked)
}

/// The helper gave up launching the game in its current period — the session that let it act —
/// and why, as its state says: the period's failed starts in a row at the limit (a second client
/// given up beside a running one too), or `gave_up` with fewer: the loader it started runs on with
/// no window. Not the failed-launch mark, which outlives the session ([`failed_launch`]: the next
/// session launches again).
fn gave_up_now(state: Option<&StateFile>) -> Option<PlaceGaveUp> {
    let state = state?;
    if state.failed_starts >= MAX_FAILED_STARTS {
        Some(PlaceGaveUp::Starts)
    } else {
        (state.state == HelperState::GaveUp).then_some(PlaceGaveUp::Stuck)
    }
}

/// The PC can launch the game at `position` of the settings' list now, or open its launcher —
/// places' `rule`: its rule is «Запускать игру», or «Открывать лаунчер» with a launcher it can use
/// (so the helper is on, [`Wanted::helper_on`]), and the installation is the settings' ([`mismatch`]:
/// installed, the same games with the same launch exe and launcher, and no record game's state
/// asking for the setup). The sessions on its places are not part of it.
fn launchable(fit: &Fit, position: usize) -> bool {
    fit.mismatch.is_none()
        && fit
            .wanted
            .games
            .as_ref()
            .and_then(|games| games.get(position))
            .is_some_and(|game| game.launches || game.launcher.is_some())
}

/// Why the setup would refuse `games` ([`projection`]) before installing anything: the record's
/// own rules, or a file that is not there ([`Failure::NotFound`]). Reads the disk.
fn refused(games: &[setup::Game], is_file: impl Fn(&Path) -> bool) -> Option<(Failure, String)> {
    if let Err(why) = setup::check(games) {
        let why = format!("the record would be refused: {why}");
        return Some((Failure::Failed, why));
    }
    games
        .iter()
        .flat_map(setup::Game::files)
        .find(|path| !is_file(Path::new(path)))
        .map(|path| (Failure::NotFound, format!("{path} does not exist")))
}

/// What the main view may ask the setup for: `games` as the settings want them, and whether they
/// can be set up ([`refused`]); `None` until the disk is looked at ([`GameHelper::check_pending`]).
#[derive(Default)]
struct Settable {
    games: Vec<setup::Game>,
    ok: Option<bool>,
}

/// Why [`launching`] says what it says: for the line that logs a change.
fn launching_why(signal_on: bool, signal_why: &str, state: Option<&StateFile>) -> String {
    match state {
        _ if !signal_on => format!("the helper's signal is off: {signal_why}"),
        None => format!(
            "no fresh state.json from the helper (none read, or none written in the last {} s)",
            STATE_STALE.as_secs()
        ),
        Some(s) => format!(
            "the helper's state.json says {} ({}: {})",
            if s.launch_pending {
                "a launch of its own waits for the game's window"
            } else {
                "no launch of its own waits for the game's window"
            },
            s.state.as_str(),
            s.reason
        ),
    }
}

/// What a failed change tells the window: «Файл не найден» or «Не удалось применить».
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Failure {
    NotFound,
    Failed,
}

impl Failure {
    fn code(self) -> String {
        match self {
            Self::NotFound => "not_found",
            Self::Failed => "failed",
        }
        .to_string()
    }
}

/// How a setup went, from the owner's side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    Done,
    /// The owner did not confirm: not an error, the switch just goes back.
    Cancelled,
    Failed(Failure),
}

/// The setup's exit code (or the prompt's answer) as an outcome.
fn outcome_of(exit: Option<setup::Exit>) -> Outcome {
    match exit {
        Some(setup::Exit::Done) => Outcome::Done,
        Some(setup::Exit::NotFound) => Outcome::Failed(Failure::NotFound),
        _ => Outcome::Failed(Failure::Failed),
    }
}

/// Quote one argument the way `CommandLineToArgvW` reads it back: spaces, quotes, Unicode and
/// trailing backslashes intact.
#[cfg_attr(not(windows), allow(dead_code))]
fn quote_arg(value: &str) -> String {
    let mut out = String::from("\"");
    let mut slashes = 0;
    for ch in value.chars() {
        if ch == '\\' {
            slashes += 1;
            continue;
        }
        if ch == '"' {
            out.push_str(&"\\".repeat(slashes * 2 + 1));
        } else {
            out.push_str(&"\\".repeat(slashes));
        }
        slashes = 0;
        out.push(ch);
    }
    out.push_str(&"\\".repeat(slashes * 2));
    out.push('"');
    out
}

/// Recognize the setup before anything else the app does — the updater's arguments, the log,
/// config, Tauri: as the setup this process ends here.
pub(crate) fn early() {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let Some(parsed) = setup::parse(&args) else {
        return;
    };
    // The setup runs elevated from the folder the owner keeps the portable exe in: before any of
    // its work, DLLs it loads by name come from System32 only. If Windows refuses, nothing is done.
    // The error's text goes nowhere but this exit code (the app logs its meaning): writing it to
    // `setup.log` would first mean finding Program Files — work done with the search unlimited.
    #[cfg(windows)]
    if system::limit_dll_search().is_err() {
        std::process::exit(setup::Exit::DllSearch.code());
    }
    let exit = match parsed {
        Err(_) => setup::Exit::Arguments,
        #[cfg(windows)]
        Ok(action) => setup::run(action),
        #[cfg(not(windows))]
        Ok(_) => setup::Exit::Directory,
    };
    std::process::exit(exit.code());
}

/* ── Windows, behind a few functions ──────────────────────────────────────────────────────── */

#[cfg(windows)]
mod platform {
    use super::system::{self, Elevated, Scheduler, TaskPresence};
    use super::TaskSeen;
    use std::path::{Path, PathBuf};
    use std::time::Duration;
    pub(super) use system::Signal;

    pub(super) fn sid() -> Result<String, String> {
        system::current_sid()
    }

    pub(super) fn dir(sid: &str) -> Result<PathBuf, String> {
        system::install_dir(sid)
    }

    pub(super) fn task(sid: &str) -> Result<TaskSeen, String> {
        let scheduler = Scheduler::connect()?;
        Ok(match system::task_presence(&scheduler, sid)? {
            TaskPresence::Absent => TaskSeen::Absent,
            TaskPresence::Present { running } => TaskSeen::Present { running },
        })
    }

    pub(super) fn run_task(sid: &str) -> Result<(), String> {
        let scheduler = Scheduler::connect()?;
        system::run_task(&scheduler, sid)
    }

    /// `Ok(None)`: the owner did not confirm; `Ok(Some(code))`: the setup's exit code, or `None`
    /// inside when it did not finish in time.
    pub(super) fn elevate(
        args: &[String],
        owner: Option<usize>,
        wait: Duration,
    ) -> Result<Option<Option<u32>>, String> {
        Ok(match system::elevate(args, owner, wait)? {
            Elevated::Cancelled => None,
            Elevated::Exited(code) => Some(Some(code)),
            Elevated::TimedOut => Some(None),
        })
    }

    pub(super) fn pick(
        owner: Option<usize>,
        start: Option<&Path>,
        title: &str,
        filter: &str,
    ) -> Result<Option<String>, String> {
        system::pick_exe(
            owner,
            start.map(Path::to_path_buf),
            title.to_string(),
            filter.to_string(),
        )
    }

    pub(super) fn processes() -> Result<Vec<super::Listed>, String> {
        system::processes()
    }

    pub(super) fn process(pid: u32) -> Result<super::ProcessSeen, String> {
        system::process(pid)
    }

    pub(super) fn this_session() -> Result<u32, String> {
        system::this_session()
    }
}

#[cfg(not(windows))]
mod platform {
    use super::TaskSeen;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    const ONLY: &str = "the game helper needs Windows";

    pub(super) struct Signal;
    impl Signal {
        pub(super) fn create() -> Result<(Self, bool), String> {
            Err(ONLY.into())
        }
        pub(super) fn hold(_: &str) -> Result<(Self, bool), String> {
            Err(ONLY.into())
        }
        pub(super) fn set(&self, _: bool) -> Result<(), String> {
            Err(ONLY.into())
        }
    }

    pub(super) fn sid() -> Result<String, String> {
        Err(ONLY.into())
    }
    pub(super) fn dir(_: &str) -> Result<PathBuf, String> {
        Err(ONLY.into())
    }
    pub(super) fn task(_: &str) -> Result<TaskSeen, String> {
        Err(ONLY.into())
    }
    pub(super) fn run_task(_: &str) -> Result<(), String> {
        Err(ONLY.into())
    }
    pub(super) fn elevate(
        _: &[String],
        _: Option<usize>,
        _: Duration,
    ) -> Result<Option<Option<u32>>, String> {
        Err(ONLY.into())
    }
    pub(super) fn pick(
        _: Option<usize>,
        _: Option<&Path>,
        _: &str,
        _: &str,
    ) -> Result<Option<String>, String> {
        Err(ONLY.into())
    }
    pub(super) fn processes() -> Result<Vec<super::Listed>, String> {
        Err(ONLY.into())
    }
    pub(super) fn process(_: u32) -> Result<super::ProcessSeen, String> {
        Err(ONLY.into())
    }
    pub(super) fn this_session() -> Result<u32, String> {
        Err(ONLY.into())
    }
}

/// What a change, and keeping the helper alive, ask of Windows — the helper's task in Task
/// Scheduler, the setup through Windows' elevation prompt — behind a trait: [`Native`] in the app;
/// in the tests, stand-ins, so [`GameHelper`]'s own methods run with no prompt, no task and no
/// process.
trait Platform: Send + Sync {
    /// As `platform::task`.
    fn task(&self, sid: &str) -> Result<TaskSeen, String>;
    /// As `platform::run_task`.
    fn run_task(&self, sid: &str) -> Result<(), String>;
    /// As `platform::elevate`.
    fn elevate(
        &self,
        args: &[String],
        owner: Option<usize>,
        wait: Duration,
    ) -> Result<Option<Option<u32>>, String>;
    /// Whether `path` is a file.
    fn is_file(&self, path: &Path) -> bool {
        path.is_file()
    }
    /// The live sessions, as the core has them.
    fn sessions(&self, control: &AgentControl) -> HelperSessions {
        control.helper_sessions()
    }
    /// An event that asks the helper by existing: a launch, a named window (`Signal::hold`).
    fn ask(&self, name: &str) -> Result<(platform::Signal, bool), String> {
        platform::Signal::hold(name)
    }
}

/// Windows' own calls (`platform`).
struct Native;

impl Platform for Native {
    fn task(&self, sid: &str) -> Result<TaskSeen, String> {
        platform::task(sid)
    }

    fn run_task(&self, sid: &str) -> Result<(), String> {
        platform::run_task(sid)
    }

    fn elevate(
        &self,
        args: &[String],
        owner: Option<usize>,
        wait: Duration,
    ) -> Result<Option<Option<u32>>, String> {
        platform::elevate(args, owner, wait)
    }
}

/* ── The helper, as the app keeps it ──────────────────────────────────────────────────────── */

/// The signal as last decided. It is on only while «Только игра» and the helper are on, the
/// installed record is the one for the bound game and the launch exe, and a session game-only
/// applies to has connected: with «Только для гостей» on, a guest's, so the owner's whole desktop
/// never launches the game nor brings it back. A session only requested, still connecting, never
/// counts (otherwise attempts that never connected would let the helper launch the game). The
/// sessions are read in one look (`AgentControl::helper_sessions`).
///
/// An outdated helper does not turn it off: the owner is away from the PC, and a helper that
/// stopped until they press a button would fail them. Settings asks for this build's helper
/// («Нужно обновление» → «Обновить», through Windows' prompt: [`Ask::Update`]) with the launch exe
/// its record names; a learned launcher is offered after it: the update first, the file then.
struct Watch {
    on: bool,
    /// The signal is really set: the last write of it was to set it, and succeeded.
    set: bool,
    reason: String,
    off_since: Option<Instant>,
    sessions: Vec<String>,
    /// The game's window named to the helper ([`Watch::name`]).
    front: Option<Named>,
    /// The record's games whose launch is asked for ([`Watch::launch`]), in order, each with the
    /// event held for it — `None`: not made, said once.
    launch: Vec<(usize, Option<platform::Signal>)>,
    /// Everything is off, whatever the sessions want, and why ([`GameHelper::hold`]).
    held: Option<&'static str>,
    /// Moves with each hold's start and end: a decision made from what was read before either is
    /// not carried out.
    turn: u64,
}

/// A hold of the signals ([`GameHelper::hold`]), let go — and everything decided again — when
/// dropped, however the change ended, a panic included.
struct Held(GameHelper);

impl Drop for Held {
    fn drop(&mut self) {
        let was = {
            let mut watch = lock(&self.0 .0.watch);
            watch.turn += 1;
            watch.held.take()
        };
        tracing::info!(was, "game helper: the signals are no longer held off");
        // Unwinding, a second panic would end the app: the watch thread decides within half a second.
        if !std::thread::panicking() {
            self.0.evaluate("the hold ended");
        }
    }
}

/// A window named to the helper, and the event that names it: closing it takes the name away.
/// `None`: the event was not made — said once, not tried again until another window is wanted.
struct Named {
    front: HelperFront,
    event: Option<platform::Signal>,
}

impl Watch {
    /// The window the helper is really told to bring forward: the signal is set, nothing holds it
    /// off, and the event that names the window was made.
    fn signalled(&self) -> Option<HelperFront> {
        let named = self
            .front
            .as_ref()
            .filter(|_| self.set && self.held.is_none())?;
        named.event.as_ref().map(|_| named.front)
    }

    /// The one decision on the name: the window `front` (`HelperSessions::front`) is named to the
    /// helper whatever the signal is — the helper looks at names only while the signal is set —
    /// the old name closed before the new one is made. The helper follows a name only for a window
    /// it matched to its record itself (the helper crate's «A named window»). A name not made is
    /// said once and tried again only for another window. Kernel calls that wait on nothing.
    fn name(&mut self, front: Option<HelperFront>, platform: &dyn Platform) {
        let old = self.front.as_ref().map(|n| n.front);
        if front == old {
            return;
        }
        self.front = None;
        let Some(new) = front else {
            tracing::info!("game helper: named {old:?} → None");
            return;
        };
        let event = match platform.ask(&front_name(new.pid, new.hwnd as usize)) {
            Ok((event, existed)) => {
                if existed {
                    tracing::warn!(
                        "game helper: named {old:?} → {front:?} (the name already existed: \
                         another process made it)"
                    );
                } else {
                    tracing::info!("game helper: named {old:?} → {front:?}");
                }
                Some(event)
            }
            Err(e) => {
                tracing::warn!("game helper: {new:?} not named ({e}): the helper's own choice");
                None
            }
        };
        self.front = Some(Named { front: new, event });
    }

    /// The one decision on the launch events: `Launch.<i>` ([`launch_name`]) is held for exactly
    /// the record's games in `wanted` ([`launch_wanted`], sorted) — its existence is the ask — and
    /// closed once not. An event not made is said once and made again only after a look that did
    /// not want it. Kernel calls that wait on nothing.
    fn launch(&mut self, wanted: Vec<usize>, platform: &dyn Platform) {
        let old: Vec<usize> = self.launch.iter().map(|(i, _)| *i).collect();
        if wanted == old {
            return;
        }
        self.launch.retain(|(i, _)| wanted.contains(i));
        let mut existed = Vec::new();
        for &i in wanted.iter().filter(|i| !old.contains(i)) {
            let event = match platform.ask(&launch_name(i)) {
                Ok((event, before)) => {
                    if before {
                        existed.push(i);
                    }
                    Some(event)
                }
                Err(e) => {
                    tracing::warn!("game helper: the launch of record game {i} not asked ({e})");
                    None
                }
            };
            self.launch.push((i, event));
        }
        self.launch.sort_unstable_by_key(|(i, _)| *i);
        if existed.is_empty() {
            tracing::info!("game helper: a launch asked for record games {old:?} → {wanted:?}");
        } else {
            tracing::warn!(
                "game helper: a launch asked for record games {old:?} → {wanted:?} (the events of \
                 {existed:?} already existed: another process made them)"
            );
        }
    }
}

/// [`HelperState::NeedsSetup`] when any record game's state says it (Windows' 740 for that game's
/// launch): the setup is asked for the whole installation.
fn setup_asked(states: &[Option<StateFile>]) -> Option<HelperState> {
    states
        .iter()
        .flatten()
        .map(|s| s.state)
        .find(|s| *s == HelperState::NeedsSetup)
}

/// The state of the game at `position` of the settings' list: its record game's ([`record_index`]),
/// from `states` in the record's order. `None`: no such game, or no fresh state of it.
fn state_of<'a>(
    fit: &Fit,
    states: &'a [Option<StateFile>],
    position: usize,
) -> Option<&'a StateFile> {
    states.get(record_index_at(fit, position)?)?.as_ref()
}

fn record_index_at(fit: &Fit, position: usize) -> Option<usize> {
    let game = fit.wanted.games.as_ref()?.get(position)?;
    record_index(
        fit.installed.record.as_ref()?,
        &game.window_exe,
        &game.window_class,
    )
}

/// The record's games whose launch the app asks for: those at `positions` of the settings' list
/// (`HelperSessions::launch`), mapped by [`record_index`] — only while the signal is on: with it
/// off the helper looks at nothing, and no ask outlives the sessions that made it.
fn launch_wanted(on: bool, fit: &Fit, positions: &[usize]) -> Vec<usize> {
    let (true, Some(record), Some(games)) = (on, &fit.installed.record, &fit.wanted.games) else {
        return Vec::new();
    };
    let mut wanted: Vec<usize> = positions
        .iter()
        .filter_map(|&p| games.get(p))
        .filter_map(|g| record_index(record, &g.window_exe, &g.window_class))
        .collect();
    wanted.sort_unstable();
    wanted.dedup();
    wanted
}

/// What [`GameHelper::revive`] remembers.
struct Revive {
    /// The last look at the task of a helper found stopped (or the app's start).
    last: Instant,
    /// Restarts in a row that found the helper stopped again; a fresh `state.json` starts over.
    tries: u32,
    /// Why the task was not started, as last logged: each reason once per change.
    noted: Option<String>,
}

/// What the watch thread remembers to learn the game's launcher ([`GameHelper::learn`]): when a
/// process of the game's window exe starts in this Windows session, its parent (alive, older than
/// it, an `.exe` in the game's folder or one above it, not a game platform's client) is the game's
/// own launcher. Learning a file never takes a working helper off: with the helper on and no file
/// chosen, an installation with another launch exe still matches, and Settings offers the learned
/// one («Найден другой файл запуска» → «Заменить», through the setup: [`Ask::ApplyFound`]); while
/// an outdated helper is installed, only after its update.
#[derive(Default)]
struct Learner {
    /// The window exe watched for.
    game: Option<String>,
    /// Processes named like it already looked at, by id (dropped once gone from Windows' list).
    seen: Vec<u32>,
    /// Processes named like it not read yet, and how many times that was tried.
    unread: Vec<(u32, u32)>,
    /// This app's Windows session, read once.
    session: Option<Result<u32, String>>,
    /// Why the process list was last not read, as logged.
    failed: Option<String>,
    /// The mark watched for (`Config::game_mark`).
    marked: Option<GameMark>,
}

/// How many looks in a row try a process that is not read: one just started may not be yet.
const READ_TRIES: u32 = 6;

impl Learner {
    /// Every process is looked at again.
    fn start_over(&mut self) {
        self.seen.clear();
        self.unread.clear();
    }

    /// Process `pid` was not read: whether the next look tries again, or it counts as looked at.
    fn not_read(&mut self, pid: u32) -> bool {
        let at = self.unread.iter().position(|(p, _)| *p == pid);
        let at = at.unwrap_or_else(|| {
            self.unread.push((pid, 0));
            self.unread.len() - 1
        });
        self.unread[at].1 += 1;
        let again = self.unread[at].1 < READ_TRIES;
        if !again {
            self.unread.swap_remove(at);
            self.seen.push(pid);
        }
        again
    }
}

/// Whether `p` is a process of `window_exe` in Windows session `session`.
fn runs(p: &ProcessSeen, window_exe: &str, session: u32) -> bool {
    p.session == session && same_path(&p.path, window_exe)
}

/// [`ProcessSeen::started`] in Unix ms.
fn started_ms(p: &ProcessSeen) -> u64 {
    /// 1601 to 1970.
    const EPOCH_MS: u64 = 11_644_473_600_000;
    (p.started / 10_000).saturating_sub(EPOCH_MS)
}

/// The locks, and the one order they are taken in. `change` first, or not at all: taken blocking
/// only by a command's thread that holds nothing (`set_rule`, `update`, `choose_launch`),
/// otherwise only tried (`refresh_unless_changing`; `revive`, under `revive` — the watch thread's
/// own, taken with nothing held). Under them every other lock — these, and the agent's config and
/// state — is taken alone and let go before the next: a value read under a short `let`, never a
/// guard kept alive by a temporary across a call that takes a lock (otherwise one thread waits on
/// itself for `installed`, holding the config, and the window stops answering). The log's own
/// locks come last, under any of these; logging takes none of them.
struct Shared {
    control: AgentControl,
    /// Task Scheduler and the elevated setup ([`Native`] in the app).
    platform: Arc<dyn Platform>,
    sid: Result<String, String>,
    dir: Result<PathBuf, String>,
    installed: Mutex<Installed>,
    /// Each record game's fresh state, in the record's order ([`Self::reread_state`]); the first,
    /// `state.json`, is also the helper's own: whether it runs, and asks for the setup again.
    state: Mutex<Vec<Option<StateFile>>>,
    /// The newest `state.json` read, fresh or not: when it was written (Unix ms), for the lines on a
    /// stopped helper.
    state_seen_ms: Mutex<Option<u64>>,
    /// Why a `state.json` could not be read, as last logged.
    state_error: Mutex<Option<String>>,
    /// Keeping the helper alive ([`GameHelper::revive`]).
    revive: Mutex<Revive>,
    watch: Mutex<Watch>,
    /// Why the installation is outdated while it works on ([`outdated_why`]): logged once per
    /// change.
    version_note: Mutex<Option<String>>,
    /// The update is asked for ([`GameHelper::update_due`]), as last decided by `note_version`.
    update_due: AtomicBool,
    /// The setup is asked for ([`GameHelper::permission_due`]), as last decided by `note_version`.
    permission_due: AtomicBool,
    settable: Mutex<Settable>,
    /// The learned launcher Settings offers while the helper works on with another: logged once
    /// per change.
    found_note: Mutex<Option<String>>,
    signal: Option<platform::Signal>,
    /// The helper's two logs (the install directory's and `user\`) and the setup's, followed for
    /// new lines.
    mirror: Mutex<Vec<Tail>>,
    /// One change at a time: a setup, a choice of file. Settings opening does not read the
    /// installation while one runs (`refresh_unless_changing`).
    change: Mutex<()>,
}

/// Managed by Tauri; cheap to clone.
#[derive(Clone)]
pub(crate) struct GameHelper(Arc<Shared>);

impl GameHelper {
    /// The signal (not set), and the thread that keeps it, reads the installation and mirrors the
    /// helper's log.
    ///
    /// Takes the built app: a [`tauri::App`] exists only once `Builder::build` has initialised the
    /// plugins — the single-instance one among them, which ends a second launch there — so only the
    /// one instance makes the signal. Made before that, a second launch would reset the running
    /// instance's signal under a live «Только игра» session. `AgentControl` must be
    /// managed already (it is, on the builder). Main thread (`setup`): nothing here waits on another
    /// thread or the event loop.
    pub(crate) fn start(app: &tauri::App) -> Self {
        let control = app.state::<AgentControl>().inner().clone();
        let sid = platform::sid();
        let dir = sid.clone().and_then(|sid| platform::dir(&sid));
        if let Err(e) = &dir {
            tracing::warn!(
                "game helper: its install directory is not known ({e}); it cannot be set up"
            );
        }
        let signal = match platform::Signal::create() {
            Ok((signal, existed)) => {
                if existed {
                    tracing::warn!(
                        "game helper: its signal's name already existed — another process made it \
                         first; it is reset now, but that process could set it (and so make the \
                         helper launch or focus the approved game, nothing else)"
                    );
                } else {
                    tracing::debug!("game helper: signal made, not set");
                }
                Some(signal)
            }
            Err(e) => {
                tracing::error!(
                    "game helper: the signal was not made ({e}); the helper never acts in this run"
                );
                None
            }
        };
        let helper = Self::new(control.clone(), sid, dir, signal, Arc::new(Native));
        let watcher = helper.clone();
        let forgotten = Forgotten::new(Box::new(forgotten_window::App {
            app: app.handle().clone(),
            control,
            helper: helper.clone(),
        }));
        if let Err(e) = std::thread::Builder::new()
            .name("afklink-game-helper".into())
            .spawn(move || watcher.watch(forgotten))
        {
            tracing::error!(
                "game helper: its thread did not start ({e}); the signal stays off in this run"
            );
        }
        helper
    }

    /// The helper as the app keeps it, nothing started: no thread, nothing read. `platform`:
    /// Windows' own calls ([`Native`]), or the tests' stand-ins.
    fn new(
        control: AgentControl,
        sid: Result<String, String>,
        dir: Result<PathBuf, String>,
        signal: Option<platform::Signal>,
        platform: Arc<dyn Platform>,
    ) -> Self {
        // The helper starts at logon, about when the app does: its lines from a little before
        // this start are mirrored too, older ones are only in its file.
        let cutoff = utc_stamp(
            SystemTime::now()
                .checked_sub(MIRROR_BACK)
                .unwrap_or(SystemTime::UNIX_EPOCH),
        );
        let mirror = match &dir {
            Ok(dir) => vec![
                Tail::new(dir, SETUP_LOG_FILE, SETUP_LOG_OLD_FILE, cutoff.clone()),
                Tail::new(dir, LOG_FILE, LOG_OLD_FILE, cutoff.clone()),
                Tail::new(&dir.join(USER_DIR), LOG_FILE, LOG_OLD_FILE, cutoff),
            ],
            Err(_) => Vec::new(),
        };
        Self(Arc::new(Shared {
            control,
            platform,
            sid,
            dir,
            installed: Mutex::new(Installed::default()),
            state: Mutex::new(Vec::new()),
            state_seen_ms: Mutex::new(None),
            state_error: Mutex::new(None),
            revive: Mutex::new(Revive {
                last: Instant::now(),
                tries: 0,
                noted: None,
            }),
            watch: Mutex::new(Watch {
                on: false,
                set: false,
                reason: "not decided yet".into(),
                off_since: None,
                sessions: Vec::new(),
                front: None,
                launch: Vec::new(),
                held: None,
                turn: 0,
            }),
            settable: Mutex::default(),
            version_note: Mutex::new(None),
            update_due: AtomicBool::new(false),
            permission_due: AtomicBool::new(false),
            found_note: Mutex::new(None),
            signal,
            mirror: Mutex::new(mirror),
            change: Mutex::new(()),
        }))
    }

    /// `forgotten`: our main window forgotten in front of the game, looked at after each decision.
    fn watch(self, mut forgotten: Forgotten) {
        self.mirror();
        self.refresh("the app started");
        let (fit, game_only) = self.fit_with(|c| c.game_only);
        let enabled = fit.wanted.helper_on();
        tracing::info!(
            enabled,
            game_only,
            launch = %fit.wanted.describe(),
            mismatch = fit.mismatch.map_or("none", Mismatch::why),
            outdated = fit.outdated,
            "game helper at the app's start"
        );
        if enabled && fit.mismatch.is_none() {
            self.keep_running("the app started");
        }
        let started = Instant::now();
        let (mut record_at, mut state_at, mut mirror_at) = (started, started, started);
        let mut learner = Learner::default();
        loop {
            let now = Instant::now();
            if now.duration_since(record_at) >= RECORD_EVERY {
                record_at = now;
                self.reread_record();
                self.look_again();
            }
            let state_every = if lock(&self.0.watch).on {
                STATE_EVERY_ALLOWED
            } else {
                STATE_EVERY
            };
            if now.duration_since(state_at) >= state_every {
                state_at = now;
                self.reread_state();
                self.revive(now);
            }
            if now.duration_since(mirror_at) >= MIRROR_EVERY {
                mirror_at = now;
                self.mirror();
            }
            // Every look (half a second): Scryde's loader lives about 3.5 s after the game starts.
            self.learn(&mut learner);
            self.check_pending();
            let seen = self.evaluate("");
            forgotten.look(seen.as_ref());
            std::thread::sleep(WATCH_EVERY);
        }
    }

    /// The game's launcher, from its window exe's parent process: each new process of the window
    /// exe in this Windows session is looked at once ([`launcher_of`]), and a launcher found is
    /// kept in config.json (`game_launch_learned`). Only while a game is chosen; every rejected
    /// parent is a debug line with why. The same look takes the mark off a game with a process
    /// started since it was set.
    fn learn(&self, learner: &mut Learner) {
        let (window_exe, marked) = {
            let config = lock(&self.0.control.config);
            let marked = config
                .game_mark()
                .and_then(|m| Some((m.clone(), config.game_by_id(&m.game)?.1)))
                .map(|(m, g)| (m, g.binding().exe_path.clone()));
            (config.game().map(|g| g.exe_path.clone()), marked)
        };
        let Some(window_exe) = window_exe else {
            if learner.game.take().is_some() {
                learner.start_over();
                tracing::debug!("game helper: no game chosen; no launcher to learn");
            }
            return;
        };
        if learner.game.as_deref() != Some(window_exe.as_str()) {
            tracing::debug!(
                game = %window_exe,
                "game helper: watching the game's processes to learn its launcher"
            );
            learner.game = Some(window_exe.clone());
            learner.start_over();
        }
        // Another mark, or none: every process is judged against it once more.
        let mark = marked.as_ref().map(|(mark, _)| mark);
        if learner.marked.as_ref() != mark {
            learner.marked = mark.cloned();
            learner.start_over();
        }
        let session = match learner.session.get_or_insert_with(platform::this_session) {
            Ok(session) => *session,
            Err(e) => {
                if learner.failed.as_deref() != Some(e.as_str()) {
                    tracing::warn!(
                        "game helper: this app's Windows session not read ({e}); the game's \
                         launcher is not learned in this run"
                    );
                    learner.failed = Some(e.clone());
                }
                return;
            }
        };
        let listed = match platform::processes() {
            Ok(listed) => {
                if learner.failed.take().is_some() {
                    tracing::debug!("game helper: the process list is read again");
                }
                listed
            }
            Err(e) => {
                if learner.failed.as_deref() != Some(e.as_str()) {
                    tracing::warn!(
                        "game helper: the process list not read ({e}); no launcher is learned \
                         meanwhile"
                    );
                }
                learner.failed = Some(e);
                return;
            }
        };
        let name = file_name(&window_exe).to_lowercase();
        let marked_name = marked
            .as_ref()
            .map(|(_, exe)| file_name(exe).to_lowercase());
        learner
            .seen
            .retain(|pid| listed.iter().any(|entry| entry.pid == *pid));
        learner
            .unread
            .retain(|(pid, _)| listed.iter().any(|entry| entry.pid == *pid));
        for entry in &listed {
            let named = entry.name.to_lowercase();
            if (named != name && Some(&named) != marked_name.as_ref())
                || learner.seen.contains(&entry.pid)
            {
                continue;
            }
            let game = match platform::process(entry.pid) {
                Ok(game) => game,
                Err(e) => {
                    let again = learner.not_read(entry.pid);
                    tracing::debug!(
                        pid = entry.pid,
                        again,
                        "game helper: a process named like a game's not read ({e})"
                    );
                    continue;
                }
            };
            learner.seen.push(entry.pid);
            if let Some((mark, exe)) = &marked {
                if runs(&game, exe, session) && started_ms(&game) > mark.at {
                    change_game_line(
                        &self.0.control.config,
                        "the marked game was started since",
                        |c| c.clear_game_mark(&mark.game),
                    );
                }
            }
            if named != name {
                continue;
            }
            if !runs(&game, &window_exe, session) {
                tracing::debug!(
                    pid = entry.pid,
                    path = %game.path,
                    session = game.session,
                    "game helper: a process named like the game's is not it (another folder or \
                     Windows session); its parent is not looked at"
                );
                continue;
            }
            let parent = platform::process(entry.parent);
            match launcher_of(&window_exe, &game, &parent) {
                Ok(launcher) => self.learned(&window_exe, &launcher, entry.pid, entry.parent),
                Err(why) => tracing::debug!(
                    game_pid = entry.pid,
                    parent_pid = entry.parent,
                    "game helper: the game's launcher not learned from its parent: {why}"
                ),
            }
        }
    }

    /// Keep a launcher just found for `window_exe` — if that is still the game.
    fn learned(&self, window_exe: &str, launcher: &str, game_pid: u32, parent_pid: u32) {
        let mut config = lock(&self.0.control.config);
        if !config.game().is_some_and(|g| g.exe_matches(window_exe)) {
            tracing::debug!(
                launcher,
                "game helper: the game changed meanwhile; the launcher found for the last one is \
                 not kept"
            );
            return;
        }
        if config
            .game_launch_learned()
            .is_some_and(|l| same_path(l, launcher))
        {
            tracing::debug!(
                launcher,
                game_pid,
                parent_pid,
                "game helper: the game started by its launcher again, as learned"
            );
            return;
        }
        let was = config.set_game_launch_learned(Some(launcher.to_string()));
        tracing::info!(
            learned = %launcher,
            was = %was.as_deref().unwrap_or("-"),
            chosen = %config.game_launch_exe().unwrap_or("- (none)"),
            helper_on = config.game_helper(),
            game_pid,
            parent_pid,
            "game helper: the game's launcher learned from its parent process{}",
            if config.game_launch_exe().is_some() {
                "; the owner's choice still goes first"
            } else {
                ""
            }
        );
        config.save();
    }

    /// The helper's new lines into this app's log.
    fn mirror(&self) {
        for tail in lock(&self.0.mirror).iter_mut() {
            tail.poll();
        }
    }

    fn read_record(&self) -> Installed {
        let mut installed = Installed {
            task: lock(&self.0.installed).task,
            ..Installed::default()
        };
        let Ok(dir) = &self.0.dir else {
            return installed;
        };
        match std::fs::read(dir.join(RECORD_FILE)) {
            Ok(bytes) => match read_installed(&bytes) {
                Ok(record) => installed.record = Some(record),
                Err(e) => installed.record_error = Some(e),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => installed.record_error = Some(format!("{RECORD_FILE} not read: {e}")),
        }
        installed
    }

    /// Settings opened: read the installation again — unless a change (a setup, a choice of file)
    /// is running, which may have the installation half done; then what is known is shown as it
    /// is, and the change's own reads follow when it ends. Held for the read, so a change does not
    /// start in the middle of it either.
    pub(crate) fn refresh_unless_changing(&self, why: &str) {
        let _one = match self.0.change.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::WouldBlock) => {
                tracing::debug!(
                    "game helper: installation not read again ({why}): a change is running; the \
                     window gets the state as last read"
                );
                return;
            }
            // A change panicked: nothing is half held by a mutex of `()`, read on.
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        };
        self.refresh(why);
    }

    /// Read the record and the task again, and log what is there. Outside a change, from Settings,
    /// only through [`Self::refresh_unless_changing`].
    fn refresh(&self, why: &str) {
        let mut installed = self.read_record();
        installed.task = match &self.0.sid {
            Ok(sid) => match self.0.platform.task(sid) {
                Ok(task) => Some(task),
                Err(e) => {
                    tracing::warn!("game helper: its task not read ({why}): {e}");
                    None
                }
            },
            Err(_) => None,
        };
        self.reread_state();
        let state = self.helper_state();
        tracing::info!(
            dir = %self.0.dir.as_ref().map_or_else(|e| format!("unknown ({e})"), |d| d.display().to_string()),
            carried_revision = HELPER_REVISION,
            carried_exe = HELPER_SHA256,
            state = %state.as_ref().map_or("-".to_string(), |s| format!("{} ({})", s.state.as_str(), s.reason)),
            "game helper installation read ({why}): {}",
            installed.describe()
        );
        *lock(&self.0.installed) = installed;
        if let Ok(games) = projection(&self.fit().wanted) {
            self.check_settable(games);
        }
        self.evaluate(why);
    }

    /// Looks at the disk for [`Settable`], with no lock held: with the installation read again.
    fn check_settable(&self, games: Vec<setup::Game>) {
        let why = refused(&games, |path| self.0.platform.is_file(path)).map(|(_, why)| why);
        tracing::debug!(
            why,
            "game helper: whether the games of the settings can be set up (no reason: they can)"
        );
        *lock(&self.0.settable) = Settable {
            games,
            ok: Some(why.is_none()),
        };
    }

    /// The watch thread's: the list [`Self::settable`] was asked for and does not know.
    fn check_pending(&self) {
        let pending = lock(&self.0.settable).ok.is_none();
        if pending {
            self.look_again();
        }
    }

    /// Looks at the disk again for the list [`Settable`] holds, with no lock held: a file of an
    /// unchanged list may go or come back. A list changed meanwhile keeps its own answer.
    fn look_again(&self) {
        let games = lock(&self.0.settable).games.clone();
        if games.is_empty() {
            return;
        }
        let why = refused(&games, |path| self.0.platform.is_file(path)).map(|(_, why)| why);
        let changed = {
            let mut settable = lock(&self.0.settable);
            let ok = Some(why.is_none());
            let changed = settable.games == games && settable.ok != ok;
            if changed {
                settable.ok = ok;
            }
            changed
        };
        if changed {
            tracing::debug!(
                why,
                "game helper: whether the games of the settings can be set up changed (no reason: \
                 they can)"
            );
        }
    }

    /// Whether `games` can be set up, as last looked at; not known yet: no, until the watch
    /// thread's next look.
    fn settable(&self, games: Vec<setup::Game>) -> bool {
        let mut settable = lock(&self.0.settable);
        if settable.games != games {
            *settable = Settable { games, ok: None };
        }
        settable.ok == Some(true)
    }

    fn reread_record(&self) {
        let fresh = self.read_record();
        let mut installed = lock(&self.0.installed);
        if fresh.record != installed.record || fresh.record_error != installed.record_error {
            tracing::info!(
                "game helper: the installed record changed on disk: {}",
                fresh.describe()
            );
            installed.record = fresh.record;
            installed.record_error = fresh.record_error;
        }
    }

    /// The first record game's state: the helper's own.
    fn helper_state(&self) -> Option<StateFile> {
        lock(&self.0.state).first().cloned().flatten()
    }

    /// Each record game's state file ([`state_file`]) from both data directories, the newest if
    /// fresh; changes logged per game.
    fn reread_state(&self) {
        let Ok(dir) = &self.0.dir else {
            return;
        };
        let games = lock(&self.0.installed)
            .record
            .as_ref()
            .map_or(1, |r| r.games.len());
        let mut fresh = Vec::new();
        let mut seen_ms = None;
        let mut errors = Vec::new();
        for game in 0..games {
            let file = state_file(game);
            let mut states = Vec::new();
            for path in [dir.join(&file), dir.join(USER_DIR).join(&file)] {
                match std::fs::read(&path).map_err(|e| (e.kind(), e.to_string())) {
                    Ok(bytes) => match StateFile::parse(&bytes) {
                        Ok(state) => states.push(state),
                        Err(e) => errors.push(format!("{}: {e}", path.display())),
                    },
                    // Not written yet, or removed by a setup: nothing to show.
                    Err((std::io::ErrorKind::NotFound, _)) => {}
                    Err((_, e)) => errors.push(format!("{}: {e}", path.display())),
                }
            }
            seen_ms = seen_ms.max(states.iter().map(|s| s.updated_ms).max());
            fresh.push(fresh_state(states, SystemTime::now()));
        }
        let errors = (!errors.is_empty()).then(|| errors.join("; "));
        {
            let mut last = lock(&self.0.state_error);
            if *last != errors {
                if let Some(e) = &errors {
                    tracing::debug!("game helper: its state.json not read: {e}");
                }
                *last = errors;
            }
        }
        *lock(&self.0.state_seen_ms) = seen_ms;
        let mut state = lock(&self.0.state);
        for (game, fresh) in fresh.iter().enumerate() {
            let before = state
                .get(game)
                .and_then(Option::as_ref)
                .map(|s| (s.state, s.launch_pending, s.failed_launch_since_ms));
            let after = fresh
                .as_ref()
                .map(|s| (s.state, s.launch_pending, s.failed_launch_since_ms));
            if before == after {
                continue;
            }
            let mark = |s: Option<(HelperState, bool, Option<u64>)>| match s {
                None => "- (no fresh state.json)".to_string(),
                Some((_, _, None)) => "not set".to_string(),
                Some((_, _, Some(ms))) => format!("set since {ms} ms"),
            };
            tracing::debug!(
                from = before.map_or("-", |(s, ..)| s.as_str()),
                to = after.map_or("- (no fresh state.json)", |(s, ..)| s.as_str()),
                launch_pending = after.is_some_and(|(_, pending, _)| pending),
                was_launch_pending = before.is_some_and(|(_, pending, _)| pending),
                failed_launch = %mark(after),
                was_failed_launch = %mark(before),
                shows_failed_launch = failed_launch(fresh.as_ref()),
                reason = %fresh.as_ref().map_or("", |s| s.reason.as_str()),
                "game helper: the state of record game {game}"
            );
        }
        *state = fresh;
    }

    /// The helper is on and installed, but its `state.json` is stale and its task not running: it
    /// stopped — crashed, or ended — and the window would go on as if it worked. Its task is started
    /// again, as the owner may without a prompt ([`revive_wanted`]): at most once a minute, the
    /// pause doubling while it keeps stopping ([`revive_delay`]); never while a change runs (a setup
    /// removes and starts the task itself). Each try is logged with why and how it went; a task
    /// that runs with a stale file (the helper hangs, or cannot write) is said once, not restarted.
    fn revive(&self, now: Instant) {
        // Each read under a lock of its own, let go at once — before `revive` is taken.
        let fresh = self.helper_state().is_some();
        let enabled = helper_wanted(&lock(&self.0.control.config));
        let installed = lock(&self.0.installed).clone();
        let wanted = revive_wanted(enabled, &installed, fresh);
        let mut revive = lock(&self.0.revive);
        if fresh {
            if revive.tries > 0 {
                tracing::info!(
                    restarts = revive.tries,
                    "game helper: its state.json is fresh again after its task was started again"
                );
            }
            revive.tries = 0;
            revive.noted = None;
            return;
        }
        if !wanted || now.duration_since(revive.last) < revive_delay(revive.tries) {
            return;
        }
        let Ok(sid) = &self.0.sid else {
            return;
        };
        // A setup removes the task and starts it again itself: not in its middle.
        let _one = match self.0.change.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::WouldBlock) => {
                tracing::trace!(
                    "game helper: its state.json is stale, but a change is running: its task is \
                     looked at after it"
                );
                return;
            }
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        };
        revive.last = now;
        let seen_ms = *lock(&self.0.state_seen_ms);
        let seen = match seen_ms {
            Some(ms) => format!(
                "its newest state.json was written {} s ago",
                afklink_game_helper::unix_ms(SystemTime::now()).saturating_sub(ms) / 1000
            ),
            None => "no state.json of it is there".to_string(),
        };
        let task = self.0.platform.task(sid);
        if let Ok(task) = &task {
            lock(&self.0.installed).task = Some(*task);
        }
        let (note, why) = match task {
            Ok(TaskSeen::Present { running: false }) => {
                revive.tries += 1;
                let why = format!(
                    "the helper is on and installed, {seen} (stale after {} s) and its task is not \
                     running: it stopped (crashed, or ended)",
                    STATE_STALE.as_secs()
                );
                match self.0.platform.run_task(sid) {
                    Ok(()) => tracing::warn!(
                        restart = revive.tries,
                        next_look_in_s = revive_delay(revive.tries).as_secs(),
                        "game helper: its task started again — {why}"
                    ),
                    Err(e) => tracing::warn!(
                        restart = revive.tries,
                        next_look_in_s = revive_delay(revive.tries).as_secs(),
                        "game helper: its task did not start again ({e}) — {why}"
                    ),
                }
                revive.noted = None;
                return;
            }
            Ok(TaskSeen::Present { running: true }) => (
                "running".to_string(),
                format!(
                    "{seen} (stale after {} s) while its task runs: the helper hangs, or cannot \
                     write its state; not restarted",
                    STATE_STALE.as_secs()
                ),
            ),
            Ok(TaskSeen::Absent) => (
                "absent".to_string(),
                format!(
                    "{seen} and its task is gone: nothing to start (Settings asks for the setup)"
                ),
            ),
            Err(e) => (
                format!("unread: {e}"),
                format!("{seen} and its task not read ({e}): not started"),
            ),
        };
        if revive.noted.as_deref() != Some(note.as_str()) {
            tracing::warn!("game helper: the helper is on and installed, but {why}");
            revive.noted = Some(note);
        }
    }

    /// The installation as last read, against the settings now ([`Fit`]), and `read` of the same
    /// config. Each lock alone — the helper's state, the installation, then the config — and each
    /// let go before the next is taken: nothing here waits for a lock while holding another of the
    /// helper's. `read` runs under the config's lock and takes none. (A guard of the installation,
    /// kept alive by a temporary to the end of a statement, across a call that takes it again,
    /// leaves one thread waiting on itself, the config held: «Установить» hangs the window.)
    fn fit_with<T>(&self, read: impl FnOnce(&Config) -> T) -> (Fit, T) {
        self.fit_without(None, read)
    }

    /// [`Self::fit_with`], against the settings as they will be with the game with id `without`
    /// off the list ([`Wanted::keeping`] what is installed for the others).
    fn fit_without<T>(&self, without: Option<&str>, read: impl FnOnce(&Config) -> T) -> (Fit, T) {
        let state = setup_asked(&lock(&self.0.state));
        let installed = lock(&self.0.installed).clone();
        let (listed, read) = {
            let config = lock(&self.0.control.config);
            (Wanted::listed_without(&config, without), read(&config))
        };
        let mut wanted = listed.guessed();
        if without.is_some() {
            wanted = wanted.keeping(&installed);
        }
        (Fit::with(installed, wanted, state), read)
    }

    /// [`Self::fit_with`], nothing else read.
    fn fit(&self) -> Fit {
        self.fit_with(|_| ()).0
    }

    /// The learned launcher offered in place of the installed launch exe: one line when that
    /// starts, and one when it ends.
    fn note_found(&self, fit: &Fit) {
        let found = fit.found.clone();
        let installed = fit.installed.describe();
        let mut last = lock(&self.0.found_note);
        if *last == found {
            return;
        }
        match (&found, last.as_ref()) {
            (Some(learned), _) => tracing::info!(
                learned = %learned,
                installed = %installed,
                outdated = fit.outdated,
                "game helper: the launcher learned from the game's parent is not the installed \
                 launch exe; the helper works on with the installed one, and Settings offers the \
                 learned one{}",
                if fit.outdated {
                    " once this build's helper is installed («Нужно обновление» goes first)"
                } else {
                    ""
                }
            ),
            (None, Some(was)) => tracing::info!(
                was = %was,
                installed = %installed,
                "game helper: the learned launcher is offered no more (applied, a file chosen, the \
                 helper off, or another game)"
            ),
            (None, None) => {}
        }
        *last = found;
    }

    /// An outdated installation that works on — its record matches (`mismatch` is `None`), but its
    /// helper is of another revision or its task's priority is not this build's
    /// ([`outdated_why`]): one line with why when that starts, and one when it ends. Then whether
    /// the update is asked for ([`Self::update_due`]: that, with the helper on), one line per
    /// change.
    fn note_version(&self, fit: &Fit, enabled: bool) {
        let mismatch = fit.mismatch;
        let record = fit.installed.record.as_ref();
        let installed_exe = record.map_or("- (no record)", |r| r.helper_sha256.as_str());
        let installed_revision = record.map_or_else(
            || "- (no record)".to_string(),
            |r| {
                r.helper_revision
                    .map_or_else(|| "none (0)".to_string(), |v| v.to_string())
            },
        );
        let other = if mismatch.is_none() {
            outdated_why(&fit.installed, HELPER_REVISION)
        } else {
            None
        };
        let due = enabled && other.is_some();
        let was_due = self.0.update_due.swap(due, Ordering::Relaxed);
        {
            let mut last = lock(&self.0.version_note);
            if *last != other {
                match (&other, last.as_ref()) {
                    (Some(why), _) => tracing::info!(
                        installed_revision = %installed_revision,
                        carried_revision = HELPER_REVISION,
                        installed_exe = %installed_exe,
                        carried_exe = HELPER_SHA256,
                        task_priority = TASK_PRIORITY,
                        "game helper: the installation is outdated — {why} — and its record \
                         matches the game and the launch exe: it works on (the signal does not \
                         count this); Settings and the main view ask for the update while the \
                         helper is on («Обновить», Windows' prompt)"
                    ),
                    (None, Some(was)) => tracing::info!(
                        was = %was,
                        installed_revision = %installed_revision,
                        carried_revision = HELPER_REVISION,
                        installed_exe = %installed_exe,
                        carried_exe = HELPER_SHA256,
                        mismatch = mismatch.map_or("none", Mismatch::why),
                        "game helper: the installation is outdated no more (updated), or it no \
                         longer works on"
                    ),
                    (None, None) => {}
                }
                *last = other;
            }
        }
        // Without a launch exe, or with a file gone, the setup would refuse: the game's page says so.
        let asked = fit.mismatch.is_some()
            && projection(&fit.wanted).is_ok_and(|games| self.settable(games));
        if self.0.permission_due.swap(asked, Ordering::Relaxed) != asked {
            tracing::debug!(
                asked,
                mismatch = mismatch.map_or("none", Mismatch::why),
                "game helper: whether the main view asks for the setup"
            );
        }
        if due != was_due {
            tracing::debug!(
                due,
                enabled,
                outdated = fit.outdated,
                mismatch = mismatch.map_or("none", Mismatch::why),
                installed_revision = %installed_revision,
                carried_revision = HELPER_REVISION,
                "game helper: the update {} (Settings' «Нужно обновление» and the main view's line)",
                if due {
                    "is asked for: the helper is on, its record matches, and it is outdated"
                } else if !enabled {
                    "is not asked for: the helper is off"
                } else if mismatch.is_some() {
                    "is not asked for: the installation does not match («Нужно разрешение» instead)"
                } else {
                    "is not asked for: the installed helper is this build's revision"
                }
            );
        }
    }

    /// Whether the main view asks for the setup now: the installation does not match, and the
    /// settings can be set up ([`Self::settable`]). Decided and read as
    /// [`Self::update_due`].
    pub(crate) fn permission_due(&self) -> bool {
        self.0.permission_due.load(Ordering::Relaxed)
    }

    /// Whether the update is asked for now — the helper on, its installation matching, and outdated
    /// ([`outdated_why`]): Settings' «Нужно обновление» and the main view's line
    /// (`home::GameNote::Update`). As decided at the last [`Self::evaluate`] (twice a second,
    /// and after every change): no lock, no read — the status asks it on the main thread every
    /// second.
    pub(crate) fn update_due(&self) -> bool {
        self.0.update_due.load(Ordering::Relaxed)
    }

    /// Hold every signal off — allow, launch, the named window — while a setup changes which game an
    /// index of the record means: the helper reads `Launch.<index>` by the record it runs with. Until
    /// the guard is dropped, no [`Self::evaluate`] turns anything on. `None`: held already. Under
    /// `change`, with no other lock held; the guard is kept across the prompt, a lock is not.
    fn hold(&self, why: &'static str) -> Option<Held> {
        {
            let mut watch = lock(&self.0.watch);
            if watch.held.is_some() {
                return None;
            }
            watch.held = Some(why);
            watch.turn += 1;
        }
        let held = Held(self.clone());
        tracing::info!(why, "game helper: the signals are held off");
        self.evaluate("held off");
        Some(held)
    }

    /// Decide the signal now and set it; log a change with its reason (`why`: what asked). Then what
    /// the sessions' heartbeats say of the helper's launch ([`launch_at`]). The sessions it was
    /// decided from — reading them again would take the launches queued since — or `None` when
    /// nothing was decided here.
    pub(crate) fn evaluate(&self, why: &str) -> Option<HelperSessions> {
        let now = Instant::now();
        // One look at the sessions — the count of live ones and the lists from the same snapshot,
        // so the reason never says «0 live» beside a session in game-only. Only connected
        // sessions game-only applies to: with «Только для гостей» on, the owner's own get the
        // whole desktop, and the game is neither launched nor brought back for them; and nothing
        // is done for a session still connecting (`afklink_core::game_access`). A new one of these
        // starts the helper afresh.
        let turn = lock(&self.0.watch).turn;
        let seen = self.0.platform.sessions(&self.0.control);
        let sessions = seen.game_only.clone();
        // Read before the watch is taken, each under a lock of its own: no lock is held inside
        // another here, and under the watch's nothing else of the helper's is taken.
        let states = lock(&self.0.state).clone();
        let (fit, game_only) = self.fit_with(|c| c.game_only);
        let enabled = fit.wanted.helper_on();
        let game_only = game_only_or_places(game_only, afklink_core::places::PLACES_ENABLED);
        let decision = decide(&seen, game_only, enabled, fit.mismatch);
        self.note_version(&fit, enabled);
        self.note_found(&fit);
        let mut watch = lock(&self.0.watch);
        if watch.turn != turn {
            // Decided from the record or the list as they were: the hold's own decision stands.
            tracing::debug!("game helper: a hold began or ended meanwhile: not decided from here");
            return None;
        }
        let new_session = sessions.iter().any(|id| !watch.sessions.contains(id));
        let held = watch.held;
        let decision = held.map_or(decision, |why| Err(format!("held off: {why}")));
        let (on, reason) = match decision {
            Err(reason) => (false, reason),
            Ok(()) if watch.on && new_session => (
                false,
                "a new session: off for a moment so the helper starts it afresh".to_string(),
            ),
            Ok(())
                if watch
                    .off_since
                    .is_some_and(|at| now.duration_since(at) < SIGNAL_OFF_MIN) =>
            {
                (
                    false,
                    "held off for a moment so the helper sees the change".to_string(),
                )
            }
            Ok(()) => (
                true,
                format!(
                    "{} connected session(s) in game-only, of {} live",
                    sessions.len(),
                    seen.live
                ),
            ),
        };
        let asked = if why.is_empty() {
            String::new()
        } else {
            format!(" [{why}]")
        };
        if on != watch.on {
            let applied = match &self.0.signal {
                Some(signal) => signal.set(on),
                None => Err("no signal in this run".to_string()),
            };
            watch.set = on && applied.is_ok();
            match applied {
                Ok(()) => tracing::info!(
                    sessions = ?sessions,
                    connecting = ?seen.game_only_connecting,
                    live = seen.live,
                    connected = seen.connected,
                    "game helper signal {}: {reason}{asked}",
                    if on { "on" } else { "off" }
                ),
                Err(e) => tracing::error!(
                    sessions = ?sessions,
                    connecting = ?seen.game_only_connecting,
                    live = seen.live,
                    connected = seen.connected,
                    "game helper signal not set {}: {e} ({reason}){asked}",
                    if on { "on" } else { "off" }
                ),
            }
            watch.on = on;
            if !on {
                watch.off_since = Some(now);
            }
        } else if reason != watch.reason {
            tracing::debug!(
                sessions = ?sessions,
                connecting = ?seen.game_only_connecting,
                live = seen.live,
                connected = seen.connected,
                "game helper signal stays {}: {reason}{asked}",
                if on { "on" } else { "off" }
            );
        }
        // Under the watch, as the signal: two callers cannot tell the sessions in the wrong order.
        let platform = &*self.0.platform;
        watch.name(seen.front.filter(|_| held.is_none()), platform);
        watch.launch(launch_wanted(on, &fit, &seen.launch), platform);
        let places = afklink_core::places::PLACES_ENABLED;
        for position in 0..GAMES_MAX {
            let (state, launch, asked_for_launch) =
                launch_at(on, &fit, &states, position, places, |index| {
                    watch
                        .launch
                        .iter()
                        .any(|(i, event)| *i == index && event.is_some())
                });
            if launch != self.0.control.game_launching(position) {
                let told = match (launch, state) {
                    (GameLaunch::Failed(why), Some(s)) => format!(
                        "the helper gave up launching the game in this session ({:?}: {}, {} failed \
                         starts in a row: {})",
                        why,
                        s.state.as_str(),
                        s.failed_starts,
                        s.reason
                    ),
                    (GameLaunch::Pending, Some(s)) if !s.launch_pending => {
                        "waiting its turn (requested, fresh state, setup ready, 0 failures)".into()
                    }
                    (GameLaunch::None, Some(s)) if on && places => format!(
                        "no pending helper launch (requested: {asked_for_launch}, launchable: {}, \
                         state: {}, failed starts: {})",
                        launchable(&fit, position),
                        s.state.as_str(),
                        s.failed_starts
                    ),
                    _ => launching_why(on, &reason, state),
                };
                self.0
                    .control
                    .set_game_launching(position, launch, &format!("{told}{asked}"));
            }
            if places {
                let why = fit.mismatch.map_or("the game's rule", Mismatch::why);
                let can = launchable(&fit, position);
                self.0.control.set_game_launchable(position, can, why);
            }
        }
        watch.reason = reason;
        watch.sessions = sessions;
        Some(seen)
    }

    /// The window the helper is told to bring forward now ([`Watch::signalled`]). A short lock.
    pub(crate) fn signalled(&self) -> Option<HelperFront> {
        lock(&self.0.watch).signalled()
    }

    /// Start the task if it is installed and not running: the owner may run it, no prompt.
    fn keep_running(&self, why: &str) {
        let Ok(sid) = &self.0.sid else {
            return;
        };
        let task = lock(&self.0.installed).task;
        match task {
            Some(TaskSeen::Present { running: false }) => match self.0.platform.run_task(sid) {
                Ok(()) => tracing::info!("game helper: its task started ({why})"),
                Err(e) => tracing::warn!("game helper: its task did not start ({why}): {e}"),
            },
            Some(TaskSeen::Present { running: true }) => {
                tracing::debug!("game helper: its task is running ({why})");
            }
            Some(TaskSeen::Absent) | None => {
                tracing::debug!("game helper: no task to start ({why})");
            }
        }
    }

    /// [`Self::dto_with`]'s [`HelperDto`] alone.
    #[cfg(test)]
    fn dto(&self) -> HelperDto {
        self.dto_with(|_| ()).0
    }

    /// Settings' [`HelperDto`], the helper's part of each game of the list by position ([`GameLaunchDto`]),
    /// and `read` of the config the list was read from — one snapshot, so the positions agree.
    pub(crate) fn dto_with<T>(
        &self,
        read: impl FnOnce(&Config) -> T,
    ) -> (HelperDto, Vec<GameLaunchDto>, T) {
        let (fit, read) = self.fit_with(read);
        let enabled = fit.wanted.helper_on();
        let states = lock(&self.0.state);
        let games = fit
            .wanted
            .games
            .iter()
            .flatten()
            .enumerate()
            .map(|(at, g)| GameLaunchDto {
                launch_name: g.exe.as_deref().map(|l| file_name(l).to_string()),
                launch_exe: g.exe.clone(),
                found_launch: fit.found.clone().filter(|_| fit.found_at == Some(at)),
                failed_launch: failed_launch(state_of(&fit, &states, at)),
            })
            .collect();
        let first = state_of(&fit, &states, 0);
        let (state, failed_launch) = (first.map(|s| s.state), failed_launch(first));
        drop(states);
        let launch = fit.wanted.first().and_then(|g| g.exe.clone());
        let dto = HelperDto {
            enabled,
            launch_name: launch.as_deref().map(|l| file_name(l).to_string()),
            launch_exe: launch,
            installed: fit.installed.complete(),
            mismatch: fit.mismatch,
            outdated: fit.outdated,
            found_launch: fit.found,
            state,
            failed_launch,
        };
        (dto, games, read)
    }

    /// The game a change of the helper is for: the one with id `game`, else game 1 (the single-game
    /// switch and «Выбрать»). `Ok(None)`: the list has no game. An id not in it is refused.
    fn target(&self, game: Option<&str>) -> Result<Option<String>, Failure> {
        let config = lock(&self.0.control.config);
        match game {
            Some(id) if config.game_by_id(id).is_some() => Ok(Some(id.to_string())),
            Some(_) => {
                tracing::warn!("game helper: a change for a game not in the list, refused");
                Err(Failure::Failed)
            }
            None => Ok(config.first_game().map(|g| g.id().to_string())),
        }
    }

    /// The game `game`'s rule. No game: none.
    fn rule_of(&self, game: Option<&str>) -> GameRule {
        let config = lock(&self.0.control.config);
        game.and_then(|id| config.game_by_id(id))
            .map_or(GameRule::None, |(_, g)| g.rule())
    }

    /// `edit` of `game` — its rule or its launch exe — saved as `what` (no game: nothing changed,
    /// the file saved as before).
    fn save_edit(&self, what: &str, game: Option<&str>, edit: GameEdit) -> Result<(), Failure> {
        let mut refused = None;
        self.save(what, |c| {
            if let Some(id) = game {
                refused = c.edit_game(id, edit).err();
            }
        });
        match refused {
            // The game is gone (removed meanwhile): nothing goes on with it.
            Some(why) => {
                tracing::warn!(?why, "game helper: {what} not set: the change stops here");
                Err(Failure::Failed)
            }
            None => Ok(()),
        }
    }

    fn save(&self, what: &str, change: impl FnOnce(&mut Config)) {
        let mut config = lock(&self.0.control.config);
        change(&mut config);
        // A game's rule is what places show of it (`pl.games[].rule`): into the core's policy, as
        // the other game settings go. Places only: with them off the policy needs nothing of it.
        if afklink_core::places::PLACES_ENABLED {
            self.0.control.take_game_policy(&config, what);
        }
        config.save();
    }

    fn run_setup(&self, action: &setup::Action, owner: Option<usize>) -> Outcome {
        tracing::info!(
            "game helper: asking Windows to run the setup elevated: {}",
            action.describe()
        );
        let outcome = match self.0.platform.elevate(&action.args(), owner, SETUP_WAIT) {
            Ok(None) => {
                tracing::info!(
                    "game helper: the owner did not confirm Windows' prompt (ERROR_CANCELLED, \
                     1223): nothing changed"
                );
                Outcome::Cancelled
            }
            Ok(Some(None)) => {
                tracing::warn!(
                    "game helper: the setup did not finish in {} s; left to finish on its own",
                    SETUP_WAIT.as_secs()
                );
                Outcome::Failed(Failure::Failed)
            }
            Ok(Some(Some(code))) => {
                let exit = setup::Exit::from_code(code);
                let outcome = outcome_of(exit);
                match outcome {
                    Outcome::Done => tracing::info!("game helper: the setup is done (exit 0)"),
                    // not-a-key-name: the setup's exit code
                    _ => tracing::warn!(
                        code,
                        "game helper: the setup failed: {} (its steps are in setup.log, mirrored \
                         below)",
                        exit.map_or("an unknown exit code", setup::Exit::meaning)
                    ),
                }
                outcome
            }
            Err(e) => {
                tracing::warn!("game helper: the setup did not run: {e}");
                Outcome::Failed(Failure::Failed)
            }
        };
        // Its steps now, beside these lines, not at the next look.
        self.mirror();
        outcome
    }

    /// The rule of the game with id `game` (none: game 1) — «Запускать игру» or
    /// «Открывать лаунчер» on, after the setup when the installation does not match, the rule before given
    /// back when it does not happen (the same rule again: «Разрешить», the setup only when it does
    /// not match); none at once, then the setup without it while another game wants the helper,
    /// else the removal. `Ok` also when the owner did not confirm.
    fn set_rule(
        &self,
        game: Option<&str>,
        rule: GameRule,
        owner: Option<usize>,
    ) -> Result<(), Failure> {
        let _one = lock(&self.0.change);
        let game = self.target(game)?;
        tracing::info!(
            rule = rule.as_str(),
            "game helper: a game's rule for a closed window chosen in Settings"
        );
        match rule {
            GameRule::None => self.turn_off(game.as_deref(), owner),
            GameRule::Launch | GameRule::Launcher => self
                .turn_on(game.as_deref(), rule, owner, Ask::Switch)
                .map(|_| ()),
        }
    }

    /// «Обновить» by «Нужно обновление» ([`Ask::Update`]: this build's helper, the launch exe its
    /// record names kept) and «Заменить» by «Найден другой файл запуска» ([`Ask::ApplyFound`]: the
    /// learned launcher, this build's helper with it as with any setup) — through the setup (and
    /// Windows' prompt), [`plan`]. Over an installation that does not match, either is «Разрешить»:
    /// the helper as the settings want it. Also turns the helper on, as any setup does — Settings
    /// offers either only while the helper is on. `Ok` also when the owner did not confirm: the
    /// installed helper then works on as it was.
    fn update(&self, owner: Option<usize>, ask: Ask) -> Result<(), Failure> {
        self.update_with(owner, ask, afklink_core::places::PLACES_ENABLED)
    }

    /// [`Self::update`] where places are served (`places`) or not.
    fn update_with(&self, owner: Option<usize>, ask: Ask, places: bool) -> Result<(), Failure> {
        let _one = lock(&self.0.change);
        let fit = self.fit();
        let enabled = fit.wanted.helper_on();
        let record = fit.installed.record.as_ref();
        tracing::info!(
            enabled,
            installed_revision = %record.map_or_else(
                || "- (no record)".to_string(),
                |r| r.helper_revision.map_or_else(|| "none (0)".to_string(), |v| v.to_string())
            ),
            carried_revision = HELPER_REVISION,
            installed_exe = %record.map_or("- (no record)", |r| r.helper_sha256.as_str()),
            carried_exe = HELPER_SHA256,
            installed = %fit.installed.describe(),
            outdated = fit.outdated,
            mismatch = fit.mismatch.map_or("none", Mismatch::why),
            launch = %fit.wanted.describe(),
            found = %fit.found.as_deref().unwrap_or("-"),
            "game helper: the owner pressed {}",
            ask.as_str()
        );
        // The rules stay as they are: with none launching, game 1's goes on, as any setup does —
        // only for the single game; the list's rules are each game's own.
        if enabled {
            return self.install_wanted(owner, ask).map(|_| ());
        }
        if places {
            tracing::info!(
                "game helper: no game launches: «{}» changes no rule",
                ask.as_str()
            );
            return Ok(());
        }
        let first = lock(&self.0.control.config)
            .first_game()
            .map(|g| g.id().to_string());
        self.turn_on(first.as_deref(), GameRule::Launch, owner, ask)
            .map(|_| ())
    }

    /// `Ok(true)`: on; `Ok(false)`: the owner did not confirm. The rule of `game` is set to `rule`
    /// («Запускать игру» or «Открывать лаунчер») before anything, so the settings' projection has
    /// it, and the one before given back — to that game alone — when the helper does not come on
    /// ([`Self::install_wanted`]). «Открывать лаунчер» without a launcher the game can use is
    /// refused here, by the list's own rule (`Config::edit_game`).
    fn turn_on(
        &self,
        game: Option<&str>,
        rule: GameRule,
        owner: Option<usize>,
        ask: Ask,
    ) -> Result<bool, Failure> {
        let was = self.rule_of(game);
        let before = game.and_then(|id| lock(&self.0.control.config).rule_before(id));
        if was != rule {
            tracing::debug!(
                was = was.as_str(),
                rule = rule.as_str(),
                "game helper: the rule goes on before the setup, given back if it does not happen"
            );
            self.save_edit("the helper's switch", game, GameEdit::Rule(rule))?;
        }
        let result = self.install_wanted(owner, ask);
        if was != rule && !matches!(result, Ok(true)) {
            tracing::info!(
                was = was.as_str(),
                rule = rule.as_str(),
                "game helper: the setup for the rule did not happen; the rule before is given back"
            );
            self.save("the helper's switch", |c| {
                if let (Some(id), Some(before)) = (game, before) {
                    if let Err(why) = c.undo_rule(id, before) {
                        tracing::warn!(?why, "game helper: the rule before is not given back");
                    }
                }
            });
            self.evaluate("the helper did not come on");
        }
        result
    }

    /// The helper as the settings want it. `ask`: what the owner pressed — the switch runs the
    /// setup only when the installation does not match, «Обновить» also when only the helper's
    /// revision (or its task's priority) differs, «Заменить» also when only a learned launch exe
    /// does ([`plan`]).
    fn install_wanted(&self, owner: Option<usize>, ask: Ask) -> Result<bool, Failure> {
        self.install_without(owner, ask, None)
    }

    /// [`Self::install_wanted`] for the settings as they will be with the game with id `without`
    /// off the list.
    fn install_without(
        &self,
        owner: Option<usize>,
        ask: Ask,
        without: Option<&str>,
    ) -> Result<bool, Failure> {
        let lang = lock(&self.0.control.config).lang.clone();
        let sid = self.0.sid.clone().map_err(|e| {
            tracing::warn!("game helper: not turned on: the owner's SID is not known ({e})");
            Failure::Failed
        })?;
        self.refresh("before turning the helper on");
        // One copy of the installation, judged with no lock held (`fit_with`): a guard of
        // `installed` kept alive by a temporary to the end of the statement would outlive a call
        // that takes it again — the thread waiting on itself, holding the config; the window hung.
        let fit = self.fit_without(without, |_| ()).0;
        let wanted = projection(&fit.wanted).map_err(|(failure, why)| {
            tracing::warn!(wanted = %fit.wanted.describe(), "game helper: not turned on: {why}");
            failure
        })?;
        let planned = plan(ask, &fit, &wanted);
        tracing::debug!(
            ask = ask.as_str(),
            needed = fit.mismatch.map_or("none", Mismatch::why),
            outdated = fit.outdated,
            installed = %fit.installed.describe(),
            wanted = %fit.wanted.describe(),
            found = %fit.found.as_deref().unwrap_or("-"),
            plan = ?planned,
            "game helper: turning on: the installation against the settings and what was asked"
        );
        let (games, reason) = match planned {
            Plan::Setup { games, why } => (games, why),
            Plan::Ready(why) => {
                tracing::info!(
                    ask = ask.as_str(),
                    outdated = fit.outdated,
                    found = %fit.found.as_deref().unwrap_or("-"),
                    "game helper on without a Windows prompt: {why}{}",
                    match (fit.outdated, &fit.found) {
                        (true, _) => {
                            " (an outdated helper: it works on, Settings asks for this build's)"
                        }
                        (false, Some(_)) => {
                            " (a learned launcher differs from the installed launch exe: Settings \
                             offers it)"
                        }
                        (false, None) => "",
                    }
                );
                self.keep_running("turned on");
                self.evaluate("turned on");
                return Ok(true);
            }
        };
        tracing::info!(
            ask = ask.as_str(),
            "game helper: the setup is needed: {reason}"
        );
        // The task's description in Task Scheduler, in the window's language now: the setting
        // when it names one, Windows' own for «auto» — as the window resolves it.
        let locale = Locale::resolve(Some(lang.as_str()));
        tracing::debug!(
            setting = %lang,
            locale = locale.tag(),
            "game helper: the task will be described in the window's language"
        );
        let install = setup::Install {
            sid,
            locale,
            games: games.clone(),
        };
        // The setup's first steps, before Windows asks the owner: what it would refuse (a launcher
        // that is a game's program, a file that is gone) asks nothing.
        if let Some((failure, why)) = refused(&install.games, |p| self.0.platform.is_file(p)) {
            tracing::warn!("game helper: no setup: {why}");
            self.look_again();
            self.evaluate("the setup would be refused");
            return Err(failure);
        }
        let _held = if fit
            .installed
            .record
            .as_ref()
            .is_some_and(|record| same_indices(record, &install))
        {
            None
        } else {
            self.hold("the setup changes the record's games")
        };
        match self.run_setup(&setup::Action::Install(install), owner) {
            Outcome::Done => {
                self.refresh("after the setup");
                self.check_after_setup(ask, &games, without);
                Ok(true)
            }
            Outcome::Cancelled => {
                self.evaluate("the owner did not confirm");
                Ok(false)
            }
            Outcome::Failed(failure) => {
                self.refresh("after a failed setup");
                Err(failure)
            }
        }
    }

    /// After a setup that went through: whether the installation read again is what was asked —
    /// this build's helper with `games`. Each difference is a warning; a learned launcher still
    /// offered after «Обновить», which keeps the installed games, is a debug line.
    fn check_after_setup(&self, ask: Ask, games: &[setup::Game], without: Option<&str>) {
        let after = self.fit_without(without, |_| ()).0;
        let as_asked = after.installed.record.as_ref().is_some_and(|record| {
            let mut put: Vec<setup::Game> = record.games.iter().map(setup::Game::from).collect();
            put.retain(|p| !games.contains(p));
            put.is_empty() && record.games.len() == games.len()
        });
        if let Some(left) = after.mismatch {
            tracing::warn!(
                ask = ask.as_str(),
                "game helper: after the setup the installation still differs: {}",
                left.why()
            );
        } else if !as_asked {
            tracing::warn!(
                ask = ask.as_str(),
                asked = ?games,
                "game helper: after the setup the record names other games than the ones asked \
                 for: {}",
                after.installed.describe()
            );
        } else if after.outdated {
            tracing::warn!(
                ask = ask.as_str(),
                carried_revision = HELPER_REVISION,
                carried_exe = HELPER_SHA256,
                "game helper: after the setup the installation is still outdated: {}",
                outdated_why(&after.installed, HELPER_REVISION).unwrap_or_default()
            );
        } else if let Some(found) = &after.found {
            if ask == Ask::Update {
                tracing::debug!(
                    found = %found,
                    "game helper: updated to this build's helper with the installed games, as \
                     asked; the learned launcher is offered now («Найден другой файл запуска»)"
                );
            } else {
                tracing::warn!(
                    ask = ask.as_str(),
                    found = %found,
                    "game helper: after the setup the record still names another launch exe than \
                     the learned one"
                );
            }
        } else {
            tracing::debug!(
                ask = ask.as_str(),
                "game helper: after the setup the installation is the one asked for, this build's \
                 helper"
            );
        }
    }

    /// `game`'s rule off at once. Another game still wants the helper: the setup without it
    /// (declined: the rule stays off, and «Нужно разрешение» says the installation differs); none:
    /// the removal.
    fn turn_off(&self, game: Option<&str>, owner: Option<usize>) -> Result<(), Failure> {
        self.save_edit("the helper's switch", game, GameEdit::Rule(GameRule::None))?;
        // The signal first: the helper does nothing from its next look.
        self.evaluate("turned off");
        let others = helper_wanted(&lock(&self.0.control.config));
        if others {
            tracing::info!(
                "game helper: another game still has «Запускать игру» or «Открывать лаунчер»: set \
                 up again without this one"
            );
            return self.install_wanted(owner, Ask::Switch).map(|_| ());
        }
        match self.remove_helper(owner) {
            Some(Outcome::Done) => tracing::info!("game helper off and removed"),
            Some(Outcome::Cancelled) => tracing::info!(
                "game helper off; it stays installed (the owner did not confirm the removal), \
                 and turning it on again needs no prompt while it matches"
            ),
            Some(Outcome::Failed(_)) => tracing::warn!(
                "game helper off; its removal failed, it stays installed and does nothing"
            ),
            None => {}
        }
        Ok(())
    }

    /// The helper's removal by the setup, one Windows prompt — no game needs it any more. `None`:
    /// nothing installed to remove, or the owner's SID unknown; no prompt then.
    fn remove_helper(&self, owner: Option<usize>) -> Option<Outcome> {
        self.refresh("before removing the helper");
        if !lock(&self.0.installed).present() {
            tracing::info!("game helper: nothing installed to remove");
            return None;
        }
        let Ok(sid) = self.0.sid.clone() else {
            tracing::warn!("game helper: not removed: the owner's SID is not known");
            return None;
        };
        let outcome = self.run_setup(&setup::Action::Remove { sid }, owner);
        self.refresh("after removing the helper");
        Some(outcome)
    }

    /// The game with id `game` off the list, the installed helper first: set up for the games that
    /// stay while one of them needs it, else removed. Nothing is asked when it is not installed or
    /// the games that stay cannot be set up ([`refused`]: their page says what is missing).
    /// `remove_declined` (Windows' prompt) and `remove_failed` change nothing — but a game that does
    /// not need the helper goes though the owner keeps a helper no game needs. Ending between the two
    /// steps leaves a record that does not match the list: the helper does nothing, and the setup is
    /// asked for.
    pub(crate) fn remove_game(&self, game: &str, owner: Option<usize>) -> Result<(), String> {
        let _one = lock(&self.0.change);
        self.target(Some(game))
            .map_err(|_| game_only::refusal(Refused::Other("not in the list")))?;
        let (after, (before, needs)) = self.fit_without(Some(game), |config| {
            let needs = config
                .game_by_id(game)
                .is_some_and(|(_, g)| WantedGame::of(g).wants_helper());
            (rule_flags(config), needs)
        });
        let others = after.wanted.helper_on();
        let set_up = others
            && after.mismatch != Some(Mismatch::NotInstalled)
            && projection(&after.wanted)
                .is_ok_and(|games| refused(&games, |p| self.0.platform.is_file(p)).is_none());
        // Until the list is changed too: between the two, the record is of another list.
        let held = (set_up || !others)
            .then(|| self.hold("a game is being removed"))
            .flatten();
        let outcome = if !others {
            self.remove_helper(owner).filter(|_| needs)
        } else if set_up {
            Some(match self.install_without(owner, Ask::Switch, Some(game)) {
                Ok(true) => Outcome::Done,
                Ok(false) => Outcome::Cancelled,
                Err(failure) => Outcome::Failed(failure),
            })
        } else {
            None
        };
        tracing::info!(
            needs,
            others,
            set_up,
            helper = ?outcome,
            "game helper: a game is removed: its helper step answered (none: nothing it depends on)"
        );
        match outcome {
            Some(Outcome::Cancelled) => return Err("remove_declined".to_string()),
            Some(Outcome::Failed(_)) => return Err("remove_failed".to_string()),
            Some(Outcome::Done) | None => {}
        }
        let removed = self
            .0
            .control
            .edit_game(game, GameEdit::Remove, &programs_apart);
        match held {
            Some(held) => drop(held),
            None => {
                self.evaluate("a game was removed");
            }
        }
        // The config's lock let go before the event is written.
        let after = rule_flags(&lock(&self.0.control.config));
        report_rules(before, after);
        removed.map(|_| ()).map_err(game_only::refusal)
    }

    /// Windows' Open dialog in the folder of the game with id `game` (none: game 1); a chosen exe
    /// becomes its launch exe and the setup runs (also to turn its rule on, when it is off). The
    /// owner not confirming keeps the previous exe when the rule was on.
    fn choose_launch(
        &self,
        game: Option<&str>,
        owner: Option<usize>,
        locale: Locale,
    ) -> Result<(), Failure> {
        let _one = lock(&self.0.change);
        let id = self.target(game)?;
        let chosen = {
            let config = lock(&self.0.control.config);
            id.as_deref()
                .and_then(|id| config.game_by_id(id))
                .map(|(_, g)| {
                    (
                        g.binding().clone(),
                        g.rule() == GameRule::Launch,
                        g.launch_exe().map(str::to_string),
                    )
                })
        };
        let Some((game, was_on, previous)) = chosen else {
            tracing::warn!("game helper: no game, so no launch exe to choose");
            return Err(Failure::Failed);
        };
        let id = id.as_deref();
        let start = Path::new(&game.exe_path).parent();
        tracing::info!(
            start = %start.map_or("-".to_string(), |p| p.display().to_string()),
            "game helper: the owner is choosing the launch exe"
        );
        let picked = match platform::pick(
            owner,
            start,
            NativeText::DialogGameLaunchTitle.t(locale),
            NativeText::DialogGameLaunchFilter.t(locale),
        ) {
            Ok(Some(path)) => path,
            Ok(None) => {
                tracing::info!("game helper: the file dialog closed without a choice");
                return Ok(());
            }
            Err(e) => {
                tracing::warn!("game helper: the file dialog failed: {e}");
                return Err(Failure::Failed);
            }
        };
        if let Err(e) = check_launch_exe(&picked) {
            tracing::warn!(picked = %picked, "game helper: the chosen file is refused: {e}");
            return Err(Failure::Failed);
        }
        if !Path::new(&picked).is_file() {
            tracing::warn!(picked = %picked, "game helper: the chosen file is not there");
            return Err(Failure::NotFound);
        }
        let shared = {
            let config = lock(&self.0.control.config);
            let chosen = (game.exe_path.clone(), Some(picked.clone()));
            match config.games() {
                GamesRead::List(list) => list
                    .iter()
                    .any(|g| Some(g.id()) != id && share_program(&chosen, &programs(g))),
                GamesRead::Unreadable => false,
            }
        };
        // The game as the choice leaves it — this launch exe, «Запускать игру» — against the others:
        // the record's rule, as `programs_apart` for a change of the list.
        if shared {
            tracing::warn!(picked = %picked, "game helper: the chosen file is another game's program");
            return Err(Failure::Failed);
        }
        tracing::info!(
            picked = %picked,
            previous = %previous.as_deref().unwrap_or("- (default)"),
            helper_on = was_on,
            "game helper: launch exe chosen"
        );
        self.save_edit(
            "the launch exe",
            id,
            GameEdit::LaunchExe(Some(picked.clone())),
        )?;
        let result = self.turn_on(id, GameRule::Launch, owner, Ask::Switch);
        if was_on && !matches!(result, Ok(true)) {
            tracing::info!(
                previous = %previous.as_deref().unwrap_or("- (default)"),
                "game helper: the setup for the new launch exe did not happen; the previous one is \
                 kept"
            );
            let _ = self.save_edit("the launch exe", id, GameEdit::LaunchExe(previous));
            self.evaluate("the launch exe kept");
        }
        result.map(|_| ())
    }

    /// The window the owner picked as the launcher of the game with id `game` (`picked`, read again
    /// from Windows; `parent`: its process's parent's exe), checked ([`launcher_pick`]), saved as
    /// its launcher, then «Открывать лаунчер» on through the setup ([`Self::turn_on`]): a pick is
    /// choosing that rule. A setup that does not happen gives back another rule; under that rule
    /// already the new launcher stays, and «Нужно разрешение» says the record differs. Errors:
    /// [`LauncherRefused::code`], the list's refusal, else a [`Failure`]'s.
    fn pick_launcher(
        &self,
        game: &str,
        picked: &PickedWindow,
        parent: Option<&str>,
        confirmed: bool,
        owner: Option<usize>,
    ) -> Result<(), String> {
        let _one = lock(&self.0.change);
        let found = lock(&self.0.control.config)
            .game_by_id(game)
            .map(|(_, g)| (g.binding().clone(), g.rule()));
        let Some((binding, rule)) = found else {
            tracing::warn!("game helper: a launcher picked for a game not in the list, refused");
            return Err(Failure::Failed.code());
        };
        let launcher = launcher_pick(&binding, picked, parent, confirmed).map_err(|refused| {
            // Neither the title nor the window's path: its program's file name only.
            tracing::info!(
                window_program = %file_name(&picked.exe_path),
                pid = picked.pid,
                "game helper: the picked launcher window is refused: {}",
                refused.code()
            );
            refused.code().to_string()
        })?;
        tracing::info!(
            program = %launcher.program,
            window_program = %file_name(&launcher.exe),
            confirmed,
            rule = rule.as_str(),
            "game helper: a launcher window picked"
        );
        // The record the pick would make, checked before anything is saved: a launcher the record
        // refuses never reaches the config (nor the window table).
        let wanted = {
            let mut next = lock(&self.0.control.config).clone();
            next.edit_game(game, GameEdit::Launcher(Some(launcher.clone())))
                .and_then(|_| next.edit_game(game, GameEdit::Rule(GameRule::Launcher)))
                .map(|_| Wanted::listed(&next))
                .map_err(game_only::refusal)?
        };
        match projection(&wanted.guessed()) {
            Ok(games) => {
                if let Err(why) = setup::check(&games) {
                    tracing::warn!(
                        "game helper: the picked launcher is refused: the record would be: {why}"
                    );
                    return Err(Failure::Failed.code());
                }
            }
            // No record to check yet (no launch exe beside a launching game, say): the setup's own
            // first step checks it before anything is installed.
            Err((failure, why)) => tracing::debug!(
                ?failure,
                "game helper: the picked launcher's record not checked before the save: {why}"
            ),
        }
        self.0
            .control
            .edit_game(game, GameEdit::Launcher(Some(launcher)), &programs_apart)
            .map_err(|why| {
                tracing::warn!(
                    ?why,
                    "game helper: the launcher not saved: the list refused it"
                );
                game_only::refusal(why)
            })?;
        self.turn_on(Some(game), GameRule::Launcher, owner, Ask::Switch)
            .map(|_| ())
            .map_err(Failure::code)
    }
}

/* ── The helper's log in the app's ────────────────────────────────────────────────────────── */

/// New lines of one log (`helper.log` or `setup.log`), followed across its rotation.
struct Tail {
    path: PathBuf,
    old: PathBuf,
    /// Where the next read starts; `None` before the first look.
    offset: Option<u64>,
    /// On the first look, lines older than this are skipped (stamps sort as text).
    cutoff: String,
    failed: Option<String>,
}

impl Tail {
    /// `file` in `dir`, and `old`, its rotated copy there.
    fn new(dir: &Path, file: &str, old: &str, cutoff: String) -> Self {
        Self {
            path: dir.join(file),
            old: dir.join(old),
            offset: None,
            cutoff,
            failed: None,
        }
    }

    fn poll(&mut self) {
        match self.read() {
            Ok(lines) => {
                if self.failed.take().is_some() {
                    tracing::debug!(path = %self.path.display(), "game helper: its log is read again");
                }
                for line in lines {
                    emit(&line);
                }
            }
            Err(e) => {
                let e = e.to_string();
                if self.failed.as_deref() != Some(e.as_str()) {
                    tracing::debug!(path = %self.path.display(), "game helper: its log not read: {e}");
                }
                self.failed = Some(e);
            }
        }
    }

    fn read(&mut self) -> std::io::Result<Vec<String>> {
        let len = match std::fs::metadata(&self.path) {
            Ok(m) => m.len(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // None yet: when it comes, all of it is new.
                if self.offset.is_none() {
                    self.offset = Some(0);
                    self.cutoff.clear();
                }
                return Ok(Vec::new());
            }
            Err(e) => return Err(e),
        };
        let first = self.offset.is_none();
        let mut offset = self.offset.unwrap_or(0);
        let mut bytes = Vec::new();
        if len < offset {
            // Rotated: the rest of the old file first.
            if let Ok(old) = std::fs::metadata(&self.old) {
                if old.len() > offset {
                    bytes.extend(read_range(&self.old, offset, old.len())?);
                }
            }
            offset = 0;
        }
        let to = len.min(offset + MIRROR_MAX_BYTES);
        let chunk = read_range(&self.path, offset, to)?;
        let whole = chunk
            .iter()
            .rposition(|b| *b == b'\n')
            .map_or(0, |at| at + 1);
        bytes.extend_from_slice(&chunk[..whole]);
        self.offset = Some(offset + whole as u64);
        let text = String::from_utf8_lossy(&bytes);
        let cutoff = std::mem::take(&mut self.cutoff);
        Ok(text
            .lines()
            .filter(|l| !l.trim().is_empty())
            .filter(|l| {
                !first
                    || cutoff.is_empty()
                    || l.get(..cutoff.len()).is_some_and(|s| s >= cutoff.as_str())
            })
            .map(str::to_string)
            .collect())
    }
}

fn read_range(path: &Path, from: u64, to: u64) -> std::io::Result<Vec<u8>> {
    let mut file = std::fs::File::open(path)?;
    file.seek(SeekFrom::Start(from))?;
    let mut bytes = Vec::with_capacity(to.saturating_sub(from) as usize);
    file.take(to.saturating_sub(from)).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// One line of the helper's log into the app's, at its level, with the helper's own UTC stamp.
fn emit(line: &str) {
    match parse_line(line) {
        Some((stamp, Level::Error, rest)) => {
            tracing::error!(target: HELPER_TARGET, "{stamp} {rest}")
        }
        Some((stamp, Level::Warn, rest)) => tracing::warn!(target: HELPER_TARGET, "{stamp} {rest}"),
        Some((stamp, Level::Info, rest)) => tracing::info!(target: HELPER_TARGET, "{stamp} {rest}"),
        Some((stamp, Level::Debug, rest)) => {
            tracing::debug!(target: HELPER_TARGET, "{stamp} {rest}")
        }
        None => tracing::info!(target: HELPER_TARGET, "{line}"),
    }
}

/* ── Commands ─────────────────────────────────────────────────────────────────────────────── */

/// Only this app's own main window changes the helper: no remote command reaches here.
pub(crate) fn local_window(window: &tauri::WebviewWindow) -> Result<(), String> {
    main_window_only(window.label())
}

/// [`local_window`] by the window's label.
fn main_window_only(label: &str) -> Result<(), String> {
    if label == "main" {
        Ok(())
    } else {
        tracing::warn!(
            window = label,
            "game helper: a change asked from another window, refused"
        );
        Err(Failure::Failed.code())
    }
}

/// The window Windows' prompt and dialog belong to. Off the main thread its handle is asked from it,
/// and waited for: never on the async runtime, nor with a lock held.
pub(crate) fn owner_of(window: &tauri::WebviewWindow) -> Option<usize> {
    #[cfg(windows)]
    {
        match window.hwnd() {
            Ok(hwnd) => Some(hwnd.0 as usize),
            Err(e) => {
                tracing::debug!("game helper: the main window's handle unknown: {e}");
                None
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = window;
        None
    }
}

/// «Обновить» by «Нужно обновление»: this build's helper in place of an outdated one, with the
/// launch exe its record names — a learned launcher is not applied with it ([`Ask::Update`]) —
/// through the setup. Errors as [`set_game_rule`].
#[tauri::command]
pub(crate) async fn update_game_helper(
    window: tauri::WebviewWindow,
    control: State<'_, AgentControl>,
    helper: State<'_, GameHelper>,
) -> Result<GameOnlyDto, String> {
    reinstall(window, (*control).clone(), (*helper).clone(), Ask::Update).await
}

/// «Заменить» by «Найден другой файл запуска»: the launcher learned from the game's parent in place
/// of the installed launch exe ([`Ask::ApplyFound`]) — this build's helper with it, as with any
/// setup. Errors as [`set_game_rule`].
#[tauri::command]
pub(crate) async fn apply_found_launch(
    window: tauri::WebviewWindow,
    control: State<'_, AgentControl>,
    helper: State<'_, GameHelper>,
) -> Result<GameOnlyDto, String> {
    reinstall(
        window,
        (*control).clone(),
        (*helper).clone(),
        Ask::ApplyFound,
    )
    .await
}

/// [`update_game_helper`] and [`apply_found_launch`]: [`GameHelper::update`] off the async runtime.
async fn reinstall(
    window: tauri::WebviewWindow,
    control: AgentControl,
    helper: GameHelper,
    ask: Ask,
) -> Result<GameOnlyDto, String> {
    local_window(&window)?;
    tauri::async_runtime::spawn_blocking(move || {
        let owner = owner_of(&window);
        helper
            .update(owner, ask)
            .map(|()| game_only::dto(&control, &helper))
            .map_err(Failure::code)
    })
    .await
    .map_err(|e| {
        tracing::warn!("game helper: {} did not finish: {e}", ask.as_str());
        Failure::Failed.code()
    })?
}

/// The counters a rule moves: `game_helper` while some game has «Запускать игру», `game_launcher`
/// while some has «Открывать лаунчер».
const RULE_COUNTERS: [(GameRule, afklink_protocol::metrics::PcSettingKey); 2] = [
    (
        GameRule::Launch,
        afklink_protocol::metrics::PcSettingKey::GameHelper,
    ),
    (
        GameRule::Launcher,
        afklink_protocol::metrics::PcSettingKey::GameLauncher,
    ),
];

/// Whether some game of the list has each of [`RULE_COUNTERS`]' rules; an unreadable list, none.
fn rule_flags(config: &Config) -> [bool; 2] {
    let GamesRead::List(games) = config.games() else {
        return [false; 2];
    };
    RULE_COUNTERS.map(|(rule, _)| games.iter().any(|g| g.rule() == rule))
}

/// The counters that moved from `before` to `after`, with their values now.
fn moved(
    before: [bool; 2],
    after: [bool; 2],
) -> impl Iterator<Item = (afklink_protocol::metrics::PcSettingKey, bool)> {
    RULE_COUNTERS
        .into_iter()
        .zip(before.into_iter().zip(after))
        .filter(|(_, (was, now))| was != now)
        .map(|((_, key), (_, now))| (key, now))
}

/// Each counter that really moved ([`moved`]) sent as `pc_setting_changed`
/// (`afklink_core::agent_events`): the owner may not confirm the setup, and nothing changes then.
fn report_rules(before: [bool; 2], after: [bool; 2]) {
    for (key, on) in moved(before, after) {
        afklink_core::agent_events::setting_changed(
            key,
            afklink_protocol::metrics::PcSettingValue::Flag(on),
        );
    }
}

/// A command's work on the blocking pool, with the counters of the rules it moved
/// ([`report_rules`]) and the section's state after it. `change` is given the window Windows' prompt
/// belongs to ([`owner_of`]).
async fn rule_change(
    window: tauri::WebviewWindow,
    control: AgentControl,
    helper: GameHelper,
    what: &'static str,
    change: impl FnOnce(&GameHelper, Option<usize>) -> Result<(), String> + Send + 'static,
) -> Result<GameOnlyDto, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let owner = owner_of(&window);
        let before = rule_flags(&afklink_core::lock(&control.config));
        let result = change(&helper, owner);
        let after = rule_flags(&afklink_core::lock(&control.config));
        report_rules(before, after);
        result.map(|()| game_only::dto(&control, &helper))
    })
    .await
    .map_err(|e| {
        tracing::warn!("game helper: {what} did not finish: {e}");
        Failure::Failed.code()
    })?
}

/// The rule for a closed window of the game with id `game` — `none`, `launch` or `launcher`
/// ([`GameHelper::set_rule`]): «Если окно закрыто» on a game's page; with no `game`, game 1's —
/// the single-game switch («Запускать игру автоматически»: `launch` or `none`).
/// «Открывать лаунчер» without a launcher picked is refused: the window picks one first
/// ([`pick_game_launcher`]). Errors: `not_found`, `failed`; the owner not confirming is not one.
#[tauri::command]
pub(crate) async fn set_game_rule(
    window: tauri::WebviewWindow,
    control: State<'_, AgentControl>,
    helper: State<'_, GameHelper>,
    game: Option<String>,
    rule: String,
) -> Result<GameOnlyDto, String> {
    local_window(&window)?;
    let rule = match rule.as_str() {
        "none" => GameRule::None,
        "launch" => GameRule::Launch,
        "launcher" => GameRule::Launcher,
        _ => {
            tracing::warn!("game helper: a rule this build does not know, refused");
            return Err(Failure::Failed.code());
        }
    };
    let (control, helper) = ((*control).clone(), (*helper).clone());
    rule_change(
        window,
        control,
        helper,
        "the rule's change",
        move |helper, owner| {
            helper
                .set_rule(game.as_deref(), rule, owner)
                .map_err(Failure::code)
        },
    )
    .await
}

/// «Выбрать» / «Изменить» by «Лаунчер»: the window `hwnd` of process `pid` the owner picked in the
/// window picker, read again from Windows, as the launcher of the game with id `game`
/// ([`GameHelper::pick_launcher`]) — then «Открывать лаунчер» through the setup. `confirmed`: showing
/// guests a store («Показывать») is confirmed. Errors: `launcher_game`, `launcher_system`
/// (Windows' own host or shell, or a console window), `launcher_store` (ask, then again confirmed), a list's refusal (`in_list:<id>`, `refused`),
/// else as [`set_game_rule`].
#[tauri::command]
pub(crate) async fn pick_game_launcher(
    window: tauri::WebviewWindow,
    control: State<'_, AgentControl>,
    helper: State<'_, GameHelper>,
    game: String,
    hwnd: usize,
    pid: u32,
    confirmed: bool,
) -> Result<GameOnlyDto, String> {
    local_window(&window)?;
    let (control, helper) = ((*control).clone(), (*helper).clone());
    rule_change(
        window,
        control,
        helper,
        "the launcher's pick",
        move |helper, owner| {
            let picked = game_only::picked_window(hwnd, pid).map_err(|e| {
                tracing::warn!(pid, "game helper: the picked launcher window not read: {e}");
                Failure::Failed.code()
            })?;
            let parent = parent_exe(pid);
            helper.pick_launcher(&game, &picked, parent.as_deref(), confirmed, owner)
        },
    )
    .await
}

/// The exe of `pid`'s parent process, as read now — or none, said at debug. It matters only when it
/// is a store's client, and that is asked about anyway ([`launcher_pick`]).
fn parent_exe(pid: u32) -> Option<String> {
    let parent = platform::processes()
        .map_err(|e| format!("the process list not read: {e}"))
        .and_then(|list| {
            let p = list
                .iter()
                .find(|p| p.pid == pid)
                .ok_or("the process is gone")?;
            platform::process(p.parent).map(|seen| seen.path)
        });
    parent
        .inspect_err(|e| tracing::debug!(pid, "game helper: no parent of the picked window: {e}"))
        .ok()
}

/// «Выбрать» (by «Нужен файл запуска») / «Изменить»: the launch exe of the game with id `game`
/// (none: game 1), then the setup — which turns its rule on when it is off. Errors as
/// [`set_game_rule`].
#[tauri::command]
pub(crate) async fn choose_game_launch(
    window: tauri::WebviewWindow,
    control: State<'_, AgentControl>,
    helper: State<'_, GameHelper>,
    locale: State<'_, Locale>,
    game: Option<String>,
) -> Result<GameOnlyDto, String> {
    local_window(&window)?;
    let locale = *locale;
    let (control, helper) = ((*control).clone(), (*helper).clone());
    // The setup turns the rule on when it was off: the switch moved, by the owner's choice.
    rule_change(
        window,
        control,
        helper,
        "the choice of file",
        move |helper, owner| {
            helper
                .choose_launch(game.as_deref(), owner, locale)
                .map_err(Failure::code)
        },
    )
    .await
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "tests")]
mod tests {
    use afklink_core::game::GameBinding;
    use afklink_game_helper::{RunLevel, RECORD_FORMAT, STATE_FORMAT};

    use super::*;

    const SHA: &str = "abababababababababababababababababababababababababababababababab";

    fn record() -> Record {
        Record {
            format: RECORD_FORMAT,
            helper_sha256: SHA.into(),
            sid: "S-1-5-21-1-2-3-1001".into(),
            launch_exe: r"D:\Games\Scryde\Scryde\ScrydeGame.exe".into(),
            window_exe: r"D:\Games\Scryde\Scryde\ScrydeGame.bin".into(),
            window_class: "ScrydeGameUnrealWWindowsViewportWindow".into(),
            run_level: RunLevel::Highest,
            run_level_why: "manifest requireAdministrator".into(),
            written_ms: 1,
            task_priority: Some(TASK_PRIORITY),
            helper_revision: Some(HELPER_REVISION),
        }
    }

    fn game() -> GameBinding {
        GameBinding::new(
            r"d:\games\scryde\scryde\ScrydeGame.bin",
            "ScrydeGameUnrealWWindowsViewportWindow",
        )
    }

    /// A format-1 record installed, as this app reads it.
    fn as_installed(record: Record) -> Installed {
        Installed {
            record: Some(read_installed(record.to_json().unwrap().as_bytes()).unwrap()),
            record_error: None,
            task: Some(TaskSeen::Present { running: true }),
        }
    }

    fn installed() -> Installed {
        as_installed(record())
    }

    const LAUNCH: Option<&str> = Some(r"D:\Games\Scryde\Scryde\ScrydeGame.exe");

    /// A list of `game` alone, one window, «Запускать игру» or not.
    fn one(game: &GameBinding, exe: Option<&str>, from: LaunchFrom, launches: bool) -> Wanted {
        Wanted {
            games: Some(vec![WantedGame {
                window_exe: game.exe_path.clone(),
                window_class: game.window_class.clone(),
                slots: 1,
                launches,
                exe: exe.map(str::to_string),
                from: exe.map(|_| from),
                launcher: None,
            }]),
        }
    }

    fn wanted(exe: Option<&str>, from: LaunchFrom, launches: bool) -> Wanted {
        one(&game(), exe, from, launches)
    }

    /// The launch exe as guessed by name, the helper on.
    fn guessed(exe: Option<&str>) -> Wanted {
        wanted(exe, LaunchFrom::Guessed, true)
    }

    /// A second launch of the exe while one runs: everything `run` does before the
    /// single-instance plugin hands it over runs in that second process too, and `GameHelper::start`
    /// there would reset the running instance's signal — its helper would stop reviving and
    /// focusing the game under a live «Только игра» session. So the helper is started once only,
    /// in `setup` (which Tauri runs after `build` has initialised the plugins and the lock has
    /// ended a second launch), first thing there — before the window is fitted and the tray
    /// built — and never managed on the builder. `start` taking `&tauri::App` keeps it out of
    /// `run`; this keeps the order. The kernel's half: `system::tests` (a set signal stays set
    /// unless one is made over it).
    #[test]
    fn the_signal_is_made_only_past_the_single_instance_lock() {
        // Code only: comments may name these calls freely.
        let lib = include_str!("lib.rs")
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        let at = |needle: &str| {
            let found: Vec<usize> = lib.match_indices(needle).map(|(at, _)| at).collect();
            assert_eq!(found.len(), 1, "`{needle}` once in lib.rs: {found:?}");
            found[0]
        };
        let probe = at("instance_probe::check_or_exit(");
        let lock = at(".plugin(tauri_plugin_single_instance::init(");
        let setup = at(".setup(move |app|");
        let start = at("GameHelper::start(");
        let fit = at("window_fit::fit_main_window(");
        let tray = setup
            + lib[setup..]
                .find("MenuItem::with_id(")
                .expect("the tray's menu built in setup");
        assert!(
            probe < lock && lock < setup,
            "probe {probe}, lock {lock}, setup {setup}"
        );
        assert!(
            setup < start && start < fit && start < tray,
            "the helper started first in setup: setup {setup}, start {start}, fit {fit}, tray {tray}"
        );
        assert!(
            !lib.contains(".manage(game_helper)"),
            "never managed on the builder, before the lock"
        );
    }

    #[test]
    fn the_installation_matches_only_the_game_and_the_launch_exe() {
        let g = game();
        assert_eq!(mismatch(&installed(), &guessed(LAUNCH), None), None);
        assert_eq!(
            mismatch(&installed(), &guessed(LAUNCH), Some(HelperState::Running)),
            None
        );
        assert_eq!(
            mismatch(&Installed::default(), &guessed(LAUNCH), None),
            Some(Mismatch::NotInstalled)
        );
        // A record this app cannot read (another format, broken) is no installation.
        let unreadable = Installed {
            record: None,
            record_error: Some("record.json has format 3".into()),
            ..installed()
        };
        assert_eq!(
            mismatch(&unreadable, &guessed(LAUNCH), None),
            Some(Mismatch::NotInstalled)
        );
        let no_task = Installed {
            task: Some(TaskSeen::Absent),
            ..installed()
        };
        assert_eq!(
            mismatch(&no_task, &guessed(LAUNCH), None),
            Some(Mismatch::NotInstalled)
        );
        // A task that could not be read is not held against it.
        let unread = Installed {
            task: None,
            ..installed()
        };
        assert_eq!(mismatch(&unread, &guessed(LAUNCH), None), None);
        let other = GameBinding::new(r"C:\Other\game.exe", "Window");
        assert_eq!(
            mismatch(
                &installed(),
                &one(&other, LAUNCH, LaunchFrom::Guessed, true),
                None
            ),
            Some(Mismatch::Game)
        );
        let other_class = GameBinding::new(&g.exe_path, "NSplashWnd");
        assert_eq!(
            mismatch(
                &installed(),
                &one(&other_class, LAUNCH, LaunchFrom::Guessed, true),
                None
            ),
            Some(Mismatch::Game)
        );
        assert_eq!(
            mismatch(
                &installed(),
                &Wanted {
                    games: Some(Vec::new())
                },
                None
            ),
            Some(Mismatch::Game)
        );
        assert_eq!(
            mismatch(&installed(), &guessed(Some(r"D:\Other.exe")), None),
            Some(Mismatch::Launch)
        );
        assert_eq!(
            mismatch(&installed(), &guessed(None), None),
            Some(Mismatch::Launch)
        );
        assert_eq!(
            mismatch(
                &installed(),
                &guessed(LAUNCH),
                Some(HelperState::NeedsSetup)
            ),
            Some(Mismatch::NeedsSetup)
        );
    }

    /// A launcher learned while the helper is on does not take the signal off: the installation
    /// with another launch exe still matches, and the learned one is offered. With the helper off,
    /// or a file the owner chose, another launch exe is a mismatch as ever.
    #[test]
    fn a_learned_launcher_is_offered_without_taking_a_working_helper_off() {
        let learned = Some(r"D:\Games\Scryde\Launcher.exe");
        let on = wanted(learned, LaunchFrom::Learned, true);
        assert_eq!(mismatch(&installed(), &on, None), None);
        assert_eq!(decide(&connected(1, 1), true, true, None), Ok(()));
        assert_eq!(
            found_launch(&installed(), &on),
            Some((0, r"D:\Games\Scryde\Launcher.exe".to_string())),
            "the first game's, with its position"
        );
        // Learned the same as installed: nothing to offer.
        let same = wanted(LAUNCH, LaunchFrom::Learned, true);
        assert_eq!(mismatch(&installed(), &same, None), None);
        assert_eq!(found_launch(&installed(), &same), None);
        // The helper off: turning it on installs the learned one.
        let off = wanted(learned, LaunchFrom::Learned, false);
        assert_eq!(mismatch(&installed(), &off, None), Some(Mismatch::Launch));
        assert_eq!(found_launch(&installed(), &off), None);
        // The owner's choice is held to as before.
        let chosen = wanted(learned, LaunchFrom::Chosen, true);
        assert_eq!(
            mismatch(&installed(), &chosen, None),
            Some(Mismatch::Launch)
        );
        assert_eq!(found_launch(&installed(), &chosen), None);
        // Nothing installed: nothing to keep, nothing to offer.
        assert_eq!(
            mismatch(&Installed::default(), &on, None),
            Some(Mismatch::NotInstalled)
        );
        assert_eq!(found_launch(&Installed::default(), &on), None);
        // Another game is another game, learned or not.
        let other = GameBinding::new(r"C:\Other\game.exe", "Window");
        assert_eq!(
            mismatch(
                &installed(),
                &one(&other, learned, LaunchFrom::Learned, true),
                None
            ),
            Some(Mismatch::Game)
        );
    }

    /// Each button installs its own launch exe: «Обновить» the one the record
    /// names, a learned launcher not applied with it; «Заменить» the learned one; the switch none
    /// over a matching installation. Over one that does not match, each is «Разрешить»: what the
    /// settings want.
    #[test]
    fn each_button_installs_its_own_launch_exe() {
        let learned = r"D:\Games\Scryde\Launcher.exe";
        let fit = |installed: Installed, mismatch, found: Option<&str>, outdated| Fit {
            installed,
            wanted: wanted(Some(learned), LaunchFrom::Learned, true),
            mismatch,
            found: found.map(str::to_string),
            found_at: found.map(|_| 0),
            outdated,
        };
        let launch = |p: Plan| match p {
            Plan::Setup { games, .. } => games[0].launch.clone(),
            Plan::Ready(_) => None,
        };
        let projection = projection(&wanted(Some(learned), LaunchFrom::Learned, true)).unwrap();
        // What each of [the switch, «Обновить», «Заменить»] installs; `None`: no setup.
        let run = |f: &Fit| {
            [Ask::Switch, Ask::Update, Ask::ApplyFound].map(|ask| launch(plan(ask, f, &projection)))
        };
        let kept = LAUNCH.map(str::to_string);
        let found = Some(learned.to_string());
        // An outdated helper and a launcher found: the update keeps the installed file.
        assert_eq!(
            run(&fit(installed(), None, Some(learned), true)),
            [None, kept.clone(), found.clone()]
        );
        // This build's: nothing to update; the found file is applied.
        assert_eq!(
            run(&fit(installed(), None, Some(learned), false)),
            [None, None, found.clone()]
        );
        // Another build's, nothing found: nothing to apply.
        assert_eq!(run(&fit(installed(), None, None, true)), [None, kept, None]);
        // Nothing differs: no setup, whatever is pressed.
        assert_eq!(
            run(&fit(installed(), None, None, false)),
            [None, None, None]
        );
        // Not matching — another game or file, 740, no record (or none readable): the helper as
        // the settings want it, whatever was pressed.
        let wanted_by_all = [found.clone(), found.clone(), found.clone()];
        for m in [
            Mismatch::NotInstalled,
            Mismatch::Game,
            Mismatch::Launch,
            Mismatch::NeedsSetup,
        ] {
            assert_eq!(
                run(&fit(installed(), Some(m), None, true)),
                wanted_by_all,
                "{m:?}"
            );
        }
        let nothing = fit(
            Installed::default(),
            Some(Mismatch::NotInstalled),
            None,
            false,
        );
        assert_eq!(run(&nothing), wanted_by_all);
    }

    /// An earlier setup's format-1 record is read as its one game with one window, launched; this
    /// build's as written; anything else is no record.
    #[test]
    fn a_format_1_record_is_read_as_one_game_with_one_window() {
        let one = installed().record.unwrap();
        assert_eq!(one.format, afklink_game_helper::RECORD_FORMAT);
        assert_eq!(one.games.len(), 1);
        assert_eq!(
            (one.games[0].slots, one.games[0].launch.as_deref()),
            (1, LAUNCH)
        );
        let two = GamesRecord {
            format: RECORD_FORMAT_GAMES,
            ..one.clone()
        };
        let bytes = two.to_json().unwrap();
        assert_eq!(read_installed(bytes.as_bytes()), Ok(two.clone()));
        let broken = GamesRecord {
            games: Vec::new(),
            ..two
        };
        assert!(read_installed(broken.to_json().unwrap().as_bytes()).is_err());
        assert!(read_installed(b"{}").is_err());
    }

    /// A format-1 record matches a list of exactly its game with one window and «Запускать игру»
    /// (no prompt; the old helper works on); any other list is a mismatch.
    #[test]
    fn a_format_1_record_matches_only_its_one_game_with_one_window() {
        assert_eq!(mismatch(&installed(), &guessed(LAUNCH), None), None);
        let mut two_windows = guessed(LAUNCH);
        two_windows.games.as_mut().unwrap()[0].slots = 2;
        assert_eq!(
            mismatch(&installed(), &two_windows, None),
            Some(Mismatch::Game)
        );
        let mut two_games = guessed(LAUNCH);
        let other = one(
            &GameBinding::new(r"C:\Other\game.exe", "Window"),
            None,
            LaunchFrom::Guessed,
            false,
        );
        two_games
            .games
            .as_mut()
            .unwrap()
            .extend(other.games.unwrap());
        assert_eq!(
            mismatch(&installed(), &two_games, None),
            Some(Mismatch::Game)
        );
        let nothing = wanted(LAUNCH, LaunchFrom::Guessed, false);
        assert_eq!(
            mismatch(&installed(), &nothing, None),
            Some(Mismatch::Launch)
        );
    }

    /// A record of game A after the list lost it — the list emptied, or holding only game B with
    /// «Запускать игру»: a mismatch, and the signal stays off for a connected game-only session.
    #[test]
    fn a_record_of_a_removed_game_is_a_mismatch_and_the_signal_stays_off() {
        let empty = Wanted {
            games: Some(Vec::new()),
        };
        let only_b = one(
            &GameBinding::new(r"C:\Other\game.exe", "Window"),
            Some(r"C:\Other\game.exe"),
            LaunchFrom::Chosen,
            true,
        );
        assert!(!empty.helper_on() && only_b.helper_on());
        let session = connected(1, 1);
        for wanted in [&empty, &only_b] {
            let found = mismatch(&installed(), wanted, None);
            assert_eq!(found, Some(Mismatch::Game), "{wanted:?}");
            assert!(
                decide(&session, true, wanted.helper_on(), found).is_err(),
                "{wanted:?}"
            );
        }
    }

    /// A config.json with the list `games`, as the app loads it, in a temp dir of its own.
    fn listed(games: serde_json::Value) -> (Config, PathBuf) {
        let dir = std::env::temp_dir().join(format!("afklink-listed-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let text = serde_json::json!({
            "device_id": "843eda6a-0000-4000-8000-000000000000",
            "server_url": "wss://example.test/ws/agent",
            "name": "PC",
            "game_only": true,
            "games": games
        });
        std::fs::write(dir.join("config.json"), text.to_string()).unwrap();
        (
            Config::load_or_create_at(dir.join("config.json")).unwrap(),
            dir,
        )
    }

    /// Game A (two windows, launched) and game B (one window, not launched) in the owner's order;
    /// `names`: the names of the games and their windows.
    fn two_games(names: &str, swap: bool) -> serde_json::Value {
        let window = |id: &str| serde_json::json!({ "id": id, "name": format!("{names} {id}") });
        let a = serde_json::json!({
            "id": "aaaaaaaaaaaaaaaa", "exe_path": r"D:\Games\A\a.bin", "window_class": "A",
            "name": format!("{names} A"), "rule": "launch", "launch_exe": r"D:\Games\A\a.exe",
            "windows": [window("aaaaaaaaaaaaaaa1"), window("aaaaaaaaaaaaaaa2")]
        });
        let b = serde_json::json!({
            "id": "bbbbbbbbbbbbbbbb", "exe_path": r"C:\B\b.exe", "window_class": "B",
            "name": format!("{names} B"), "rule": "none", "windows": [window("bbbbbbbbbbbbbbb1")]
        });
        if swap {
            serde_json::json!([b, a])
        } else {
            serde_json::json!([a, b])
        }
    }

    /// The record the setup writes for [`two_games`]: B first (its window exe sorts first).
    fn two_installed() -> Installed {
        let entry = |exe: &str, class: &str, slots, launch: Option<&str>| GameEntry {
            window_exe: exe.into(),
            window_class: class.into(),
            slots,
            run_level: RunLevel::Highest,
            run_level_why: "test".into(),
            launch: launch.map(str::to_string),
            launcher: None,
        };
        let mut games = vec![
            entry(r"D:\Games\A\a.bin", "A", 2, Some(r"D:\Games\A\a.exe")),
            entry(r"C:\B\b.exe", "B", 1, None),
        ];
        afklink_game_helper::sort_games(&mut games);
        let record = GamesRecord {
            format: RECORD_FORMAT_GAMES,
            helper_sha256: SHA.into(),
            sid: "S-1-5-21-1-2-3-1001".into(),
            written_ms: 1,
            task_priority: Some(TASK_PRIORITY),
            helper_revision: Some(HELPER_REVISION),
            games,
        };
        Installed {
            record: Some(read_installed(record.to_json().unwrap().as_bytes()).unwrap()),
            ..installed()
        }
    }

    /// What the setup would refuse, told before it is asked for: a file that is not there — a game's
    /// that does not launch too — and a launcher that is a listed game's program.
    #[test]
    fn what_the_setup_would_refuse_is_told_before_it() {
        let games = |edit: fn(&mut serde_json::Value)| {
            let mut games = with_launcher_rule("launcher", serde_json::json!({}));
            edit(&mut games);
            let (config, dir) = listed(games);
            let games = projection(&Wanted::of(&config)).unwrap();
            std::fs::remove_dir_all(&dir).unwrap();
            games
        };
        let both = games(|_| {});
        assert_eq!(refused(&both, |_| true), None);
        for gone in [
            r"D:\Games\A\a.bin",
            r"D:\Games\A\a.exe",
            r"C:\B\b.exe",
            STEAM,
            WEBHELPER,
        ] {
            let why = refused(&both, |p| p != Path::new(gone));
            let (failure, why) = why.unwrap();
            assert!(failure == Failure::NotFound && why.contains(gone), "{why}");
        }
        let steam_listed = games(|games| games[0]["launch_exe"] = STEAM.into());
        let why = refused(&steam_listed, |_| true);
        assert!(why.is_some_and(|(failure, _)| failure == Failure::Failed));
    }

    /// A process that is not read is tried again a few looks in a row, then left alone.
    #[test]
    fn a_process_not_read_is_tried_a_few_times() {
        let mut learner = Learner::default();
        for _ in 1..READ_TRIES {
            assert!(learner.not_read(7));
            assert!(!learner.seen.contains(&7));
        }
        assert!(learner.not_read(8), "each its own count");
        assert!(!learner.not_read(7));
        assert_eq!((learner.seen, learner.unread), (vec![7], vec![(8, 1)]));
    }

    /// The marked game's process: of its window exe, in this Windows session; and when it started.
    #[test]
    fn a_process_of_the_marked_game_is_told_by_its_path_session_and_start() {
        const EXE: &str = r"D:\Games\A\a.bin";
        let process = |path: &str, session| ProcessSeen {
            path: path.into(),
            // Unix 1_798_243_200 s, and half a millisecond.
            started: 134_427_168_000_005_000,
            session,
            alive: true,
        };
        assert!(runs(&process(r"d:\games\a\A.BIN", 1), EXE, 1));
        assert!(!runs(&process(r"C:\X\a.bin", 1), EXE, 1), "another folder");
        assert!(!runs(&process(EXE, 2), EXE, 1), "another Windows session");
        assert_eq!(started_ms(&process(EXE, 1)), 1_798_243_200_000);
    }

    /// The learned launcher offered is said with its game's position in the owner's list.
    #[test]
    fn a_found_launcher_comes_with_its_games_position() {
        let game = |exe: &str, class: &str, slots, launch: Option<&str>| WantedGame {
            window_exe: exe.into(),
            window_class: class.into(),
            slots,
            launches: launch.is_some(),
            exe: launch.map(str::to_string),
            from: launch.map(|_| LaunchFrom::Learned),
            launcher: None,
        };
        let learned = r"D:\Games\A\Launcher.exe";
        let wanted = Wanted {
            games: Some(vec![
                game(r"C:\B\b.exe", "B", 1, None),
                game(r"D:\Games\A\a.bin", "A", 2, Some(learned)),
            ]),
        };
        assert_eq!(mismatch(&two_installed(), &wanted, None), None);
        assert_eq!(
            found_launch(&two_installed(), &wanted),
            Some((1, learned.to_string()))
        );
    }

    /// The record against the list: renamed games or windows, or another order, are the same
    /// record; another number of windows, rule, launch exe or class is not. A launch asked for
    /// the game at a position of the list goes to that game's record index, whatever the order,
    /// and only while the signal is on.
    #[test]
    fn the_record_is_the_lists_projection_and_the_launch_map_follows_the_game() {
        let fit = |games: serde_json::Value| {
            let (config, dir) = listed(games);
            let fit = Fit::of(two_installed(), &config, None);
            std::fs::remove_dir_all(&dir).unwrap();
            fit
        };
        let same = fit(two_games("first", false));
        assert_eq!(same.mismatch, None);
        assert!(same.wanted.helper_on());
        let renamed = fit(two_games("other", true));
        assert_eq!(renamed.mismatch, None, "renamed and reordered");
        let changed = |at: usize, key: &str, value: serde_json::Value| {
            let mut games = two_games("first", false);
            games[at][key] = value;
            fit(games).mismatch
        };
        let one_window = serde_json::json!([{ "id": "aaaaaaaaaaaaaaa1" }]);
        assert_eq!(changed(0, "windows", one_window), Some(Mismatch::Game));
        assert_eq!(
            changed(0, "window_class", "A2".into()),
            Some(Mismatch::Game)
        );
        assert_eq!(changed(0, "rule", "none".into()), Some(Mismatch::Launch));
        assert_eq!(changed(1, "rule", "launch".into()), Some(Mismatch::Launch));
        let other_exe = serde_json::Value::from(r"D:\Games\A\other.exe");
        assert_eq!(changed(0, "launch_exe", other_exe), Some(Mismatch::Launch));
        // A is record index 1, B index 0 — in either order of the list.
        assert_eq!(launch_wanted(true, &same, &[0]), [1]);
        assert_eq!(launch_wanted(true, &same, &[1, 0, 9]), [0, 1]);
        assert_eq!(launch_wanted(true, &renamed, &[0]), [0]);
        assert_eq!(launch_wanted(true, &renamed, &[1]), [1]);
        assert!(
            launch_wanted(false, &same, &[0, 1]).is_empty(),
            "signal off"
        );
        let nothing = Fit {
            installed: Installed::default(),
            ..fit(two_games("first", false))
        };
        assert!(launch_wanted(true, &nothing, &[0]).is_empty(), "no record");
    }

    /// The state back per game: the list's position reads its own record game's state, whatever
    /// the order — position 0 is the owner's first game, not the record's first.
    #[test]
    fn each_position_reads_its_own_games_state() {
        let state = |pending: bool| StateFile {
            format: STATE_FORMAT,
            state: HelperState::Running,
            reason: String::new(),
            since_ms: 0,
            updated_ms: 1,
            pid: 1,
            elevated: true,
            launches: 0,
            failed_starts: 0,
            focus_set_foreground: 0,
            focus_uia: 0,
            focus_refused: 0,
            launch_pending: pending,
            failed_launch_since_ms: None,
        };
        // The record: B (index 0) not launching, A (index 1) launching.
        let states = vec![Some(state(false)), Some(state(true))];
        let fit = |swap: bool| {
            let (config, dir) = listed(two_games("x", swap));
            let fit = Fit::of(two_installed(), &config, None);
            std::fs::remove_dir_all(&dir).unwrap();
            fit
        };
        let pending = |fit: &Fit, p: usize| state_of(fit, &states, p).map(|s| s.launch_pending);
        let (a_first, b_first) = (fit(false), fit(true));
        assert_eq!(
            [pending(&a_first, 0), pending(&a_first, 1)],
            [Some(true), Some(false)]
        );
        assert_eq!(
            [pending(&b_first, 0), pending(&b_first, 1)],
            [Some(false), Some(true)]
        );
        assert_eq!(pending(&a_first, 2), None, "no such game");
        assert_eq!(state_of(&a_first, &states[..1], 0), None, "no state of it");
    }

    /// Per position, the game's own launch: pending while its helper state says so and the signal
    /// is on; else failed while the signal is on, the helper gave up in this session and places say
    /// the PC can launch the game — never for a game whose rule is none, nor for a mark an earlier
    /// session left; without places exactly the released `launching`. A reordered list carries
    /// each game's own.
    #[test]
    fn each_position_is_told_its_own_games_launch() {
        let state = |pending: bool, mark: bool, failed: u32, helper: HelperState| StateFile {
            format: STATE_FORMAT,
            state: helper,
            reason: String::new(),
            since_ms: 0,
            updated_ms: 1,
            pid: 1,
            elevated: true,
            launches: 0,
            failed_starts: failed,
            focus_set_foreground: 0,
            focus_uia: 0,
            focus_refused: 0,
            launch_pending: pending,
            failed_launch_since_ms: mark.then_some(5),
        };
        use GameLaunch::{None as Idle, Pending};
        const FAILED: GameLaunch = GameLaunch::Failed(PlaceGaveUp::Starts);
        const STUCK: GameLaunch = GameLaunch::Failed(PlaceGaveUp::Stuck);
        let launching = state(true, false, 0, HelperState::Launching);
        let gave_up = state(false, true, 3, HelperState::GaveUp);
        let retried = state(true, true, 0, HelperState::Launching);
        // Given up with fewer failed starts: its loader runs on with no window.
        let stuck = state(false, true, 1, HelperState::GaveUp);
        // A mark an earlier session left, this session's period not given up: retried, not failed.
        let earlier = state(false, true, 0, HelperState::Waiting);
        // A second client given up beside a running one.
        let beside = state(false, true, MAX_FAILED_STARTS, HelperState::Running);
        for (s, signal, can, want) in [
            (Some(&launching), true, true, Pending),
            (Some(&launching), false, true, Idle),
            (Some(&gave_up), true, true, FAILED),
            (Some(&gave_up), false, true, Idle),
            (Some(&gave_up), true, false, Idle),
            (Some(&retried), true, true, Pending),
            (Some(&stuck), true, true, STUCK),
            (Some(&earlier), true, true, Idle),
            (Some(&beside), true, true, FAILED),
            (None, true, true, Idle),
        ] {
            assert_eq!(
                game_launch(signal, s, can, false),
                want,
                "{s:?} {signal} {can}"
            );
            if !can {
                assert_eq!(want == Pending, super::launching(signal, s), "released");
            }
        }
        // As `evaluate` tells it: A launches, B's rule is none. The record: B (index 0), A (1).
        let told = |states: &[Option<StateFile>], swap: bool| {
            let (config, dir) = listed(two_games("x", swap));
            let fit = Fit::of(two_installed(), &config, None);
            std::fs::remove_dir_all(&dir).unwrap();
            [0, 1, 2]
                .map(|p| game_launch(true, state_of(&fit, states, p), launchable(&fit, p), false))
        };
        let b_launching = [Some(launching), Some(gave_up.clone())];
        assert_eq!(told(&b_launching, false), [FAILED, Pending, Idle]);
        assert_eq!(told(&b_launching, true), [Pending, FAILED, Idle]);
        let both_gave_up = [Some(gave_up.clone()), Some(gave_up)];
        assert_eq!(
            told(&both_gave_up, false),
            [FAILED, Idle, Idle],
            "B's rule is none: closed, not failed"
        );
    }

    /// What `evaluate` tells per position ([`launch_at`]): both games given up in this session —
    /// A (rule launch, the installation the settings') is failed, B (rule none) is not; without
    /// places neither is.
    #[test]
    fn evaluate_says_failed_only_for_a_game_the_pc_can_launch() {
        let gave_up = StateFile {
            format: STATE_FORMAT,
            state: HelperState::GaveUp,
            reason: String::new(),
            since_ms: 0,
            updated_ms: 1,
            pid: 1,
            elevated: true,
            launches: 3,
            failed_starts: MAX_FAILED_STARTS,
            focus_set_foreground: 0,
            focus_uia: 0,
            focus_refused: 0,
            launch_pending: false,
            failed_launch_since_ms: Some(5),
        };
        let (config, dir) = listed(two_games("x", false));
        let fit = Fit::of(two_installed(), &config, None);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(fit.mismatch, None);
        let states = [Some(gave_up.clone()), Some(gave_up)];
        let told =
            |places: bool| [0, 1].map(|p| launch_at(true, &fit, &states, p, places, |_| false).1);
        assert_eq!(
            told(true),
            [GameLaunch::Failed(PlaceGaveUp::Starts), GameLaunch::None]
        );
        assert_eq!(told(false), [GameLaunch::None; 2]);
    }

    #[test]
    fn evaluate_reports_a_queued_launch_only_while_its_own_request_can_run() {
        use GameLaunch::{None as Idle, Pending};
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let waiting = StateFile {
            format: STATE_FORMAT,
            state: HelperState::Running,
            reason: String::new(),
            since_ms: 0,
            updated_ms: afklink_game_helper::unix_ms(now),
            pid: 1,
            elevated: true,
            launches: 1,
            failed_starts: 0,
            focus_set_foreground: 0,
            focus_uia: 0,
            focus_refused: 0,
            launch_pending: false,
            failed_launch_since_ms: None,
        };
        let (config, dir) = listed(two_games("x", false));
        let mut fit = Fit::of(two_installed(), &config, None);
        std::fs::remove_dir_all(&dir).unwrap();
        // The record's order is B, A, and the launch rule belongs to A alone.
        let told = |fit: &Fit, position, on, places, held, file| {
            let state = fresh_state(vec![file], now);
            let states = [state.clone(), state];
            launch_at(on, fit, &states, position, places, |i| held == Some(i)).1
        };
        assert_eq!(told(&fit, 0, true, true, Some(1), waiting.clone()), Pending);
        assert_eq!(told(&fit, 0, true, true, Some(0), waiting.clone()), Idle);
        assert_eq!(told(&fit, 0, true, true, None, waiting.clone()), Idle);
        assert_eq!(told(&fit, 0, false, true, Some(1), waiting.clone()), Idle);
        assert_eq!(told(&fit, 0, true, false, Some(1), waiting.clone()), Idle);
        assert_eq!(told(&fit, 1, true, true, Some(0), waiting.clone()), Idle);
        let gave_up = StateFile {
            state: HelperState::GaveUp,
            ..waiting.clone()
        };
        assert_eq!(
            told(&fit, 0, true, true, Some(1), gave_up),
            GameLaunch::Failed(PlaceGaveUp::Stuck)
        );
        let stale = StateFile {
            updated_ms: 0,
            ..waiting.clone()
        };
        assert_eq!(told(&fit, 0, true, true, Some(1), stale), Idle);
        let retry_wait = StateFile {
            failed_starts: 1,
            ..waiting.clone()
        };
        assert_eq!(told(&fit, 0, true, true, Some(1), retry_wait.clone()), Idle);
        // Once the helper actually starts a retry, its own bit still takes precedence.
        let retrying = StateFile {
            launch_pending: true,
            ..retry_wait
        };
        assert_eq!(told(&fit, 0, true, false, None, retrying), Pending);
        fit.mismatch = Some(Mismatch::NeedsSetup);
        assert_eq!(told(&fit, 0, true, true, Some(1), waiting), Idle);
    }

    /// Places' `rule`: `launch` for a game whose rule is «Запускать игру» while the installation
    /// is the settings'; for no game while it is not (not installed, or a game's state asks for
    /// the setup). Position by position, whatever the order of the list.
    #[test]
    fn a_game_is_launchable_by_its_rule_while_the_installation_matches() {
        let fit = |swap: bool, installed: Installed, asked: Option<HelperState>| {
            let (config, dir) = listed(two_games("x", swap));
            let fit = Fit::of(installed, &config, asked);
            std::fs::remove_dir_all(&dir).unwrap();
            [0, 1, 2].map(|p| launchable(&fit, p))
        };
        assert_eq!(fit(false, two_installed(), None), [true, false, false]);
        assert_eq!(fit(true, two_installed(), None), [false, true, false]);
        assert_eq!(
            fit(false, two_installed(), Some(HelperState::NeedsSetup)),
            [false; 3],
            "a state asks for the setup"
        );
        assert_eq!(
            fit(false, Installed::default(), None),
            [false; 3],
            "not installed"
        );
    }

    /// Any record game's 740 asks for the setup, not only the first one's.
    #[test]
    fn any_games_needs_setup_reaches_the_settings() {
        let state = |state| StateFile {
            format: STATE_FORMAT,
            state,
            reason: String::new(),
            since_ms: 0,
            updated_ms: 1,
            pid: 1,
            elevated: true,
            launches: 0,
            failed_starts: 0,
            focus_set_foreground: 0,
            focus_uia: 0,
            focus_refused: 0,
            launch_pending: false,
            failed_launch_since_ms: None,
        };
        let second = [
            Some(state(HelperState::Running)),
            Some(state(HelperState::NeedsSetup)),
        ];
        assert_eq!(setup_asked(&second), Some(HelperState::NeedsSetup));
        assert_eq!(
            setup_asked(&[Some(state(HelperState::Running)), None]),
            None
        );
        let fit = Fit::with(installed(), guessed(LAUNCH), setup_asked(&second));
        assert_eq!(fit.mismatch, Some(Mismatch::NeedsSetup));
    }

    /// The switch «Только игра» is required as today with places off; with places served, any
    /// armed session on a game slot lets the helper act, whatever the switch.
    #[test]
    fn with_places_the_switch_is_not_required() {
        let one = connected(1, 1);
        let off = decide(&one, game_only_or_places(false, false), true, None);
        assert!(off.unwrap_err().contains("«Только игра» is off"));
        assert_eq!(
            decide(&one, game_only_or_places(false, true), true, None),
            Ok(())
        );
        assert_eq!(
            decide(&one, game_only_or_places(true, false), true, None),
            Ok(())
        );
    }

    /// The list is read under the config's lock with no file-system call; the guess beside the
    /// game's exe comes after, outside it.
    #[test]
    fn the_list_is_read_without_the_file_system_and_guessed_after() {
        let dir = std::env::temp_dir().join(format!("afklink-listed-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("Game.bin");
        std::fs::write(&bin, b"fixture, never run").unwrap();
        std::fs::write(dir.join("Game.exe"), b"fixture, never run").unwrap();
        let mut config = Config::load_or_create_at(dir.join("config.json")).unwrap();
        config.set_game(Some(GameBinding::new(&bin.to_string_lossy(), "Window")));
        let listed = Wanted::listed(&config);
        assert_eq!(listed.first().unwrap().exe, None, "nothing looked for");
        let guessed = listed.guessed();
        assert_eq!(guessed.first().unwrap().from, Some(LaunchFrom::Guessed));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The launch events end to end: held for exactly the games wanted, closed once not. Record
    /// indices past any record's (at most four games), so no helper reads them.
    #[cfg(windows)]
    #[test]
    fn a_launch_event_is_held_exactly_while_wanted() {
        let mut watch = Watch {
            on: false,
            set: false,
            reason: String::new(),
            off_since: None,
            sessions: Vec::new(),
            front: None,
            launch: Vec::new(),
            held: None,
            turn: 0,
        };
        // Held: making it again finds the name; closed: it does not.
        let held = |i: usize| platform::Signal::hold(&launch_name(i)).unwrap().1;
        watch.launch(vec![5, 6], &Native);
        assert!(held(5) && held(6));
        watch.launch(vec![6], &Native);
        assert!(!held(5) && held(6));
        watch.launch(Vec::new(), &Native);
        assert!(!held(6));
        assert!(watch.launch.is_empty());
    }

    fn seen(path: &str, started: u64) -> ProcessSeen {
        ProcessSeen {
            path: path.into(),
            started,
            session: 1,
            alive: true,
        }
    }

    /// The game's parent is its launcher only when it is alive, older than the game, an `.exe` in
    /// the game's folder or one above it — not Explorer, a platform's client, AFKLink, a drive's
    /// root, or a process that took a dead parent's id.
    #[test]
    fn the_games_parent_is_learned_only_as_its_own_launcher() {
        let bin = r"D:\Games\Scryde\Scryde\ScrydeGame.bin";
        let game = seen(bin, 2_000);
        let parent = |path: &str| Ok(seen(path, 1_000));
        // The same folder: Scryde's loader.
        assert_eq!(
            launcher_of(
                bin,
                &game,
                &parent(r"d:\games\scryde\scryde\ScrydeGame.exe")
            ),
            Ok(r"d:\games\scryde\scryde\ScrydeGame.exe".to_string())
        );
        // A folder above: a launcher at the game's root, the binary deeper.
        let shipping = r"D:\Games\X\X\Binaries\Win64\X-Win64-Shipping.exe";
        assert_eq!(
            launcher_of(
                shipping,
                &seen(shipping, 2_000),
                &parent(r"D:\Games\X\Launcher.exe")
            ),
            Ok(r"D:\Games\X\Launcher.exe".to_string())
        );
        let refused = |path: &str, game: &ProcessSeen, parent: &Result<ProcessSeen, String>| {
            launcher_of(path, game, parent).unwrap_err()
        };
        // Explorer, a console, another program's folder.
        for other in [
            r"C:\Windows\explorer.exe",
            r"C:\Windows\System32\cmd.exe",
            r"D:\Tools\run.exe",
            r"D:\Games\Other\Launcher.exe",
        ] {
            assert!(
                refused(bin, &game, &parent(other)).contains("outside the game's folder"),
                "{other}"
            );
        }
        // Steam's folder holds its games: refused by name.
        let steam_game = r"C:\Program Files (x86)\Steam\steamapps\common\G\g.exe";
        assert!(refused(
            steam_game,
            &seen(steam_game, 2_000),
            &parent(r"C:\Program Files (x86)\Steam\steam.exe")
        )
        .contains("game platform's client"));
        // AFKLink's own — the helper launches from Program Files, but not even beside the game.
        assert!(refused(bin, &game, &parent(r"D:\Games\Scryde\AFKLink.exe")).contains("AFKLink"));
        assert!(refused(
            bin,
            &game,
            &parent(r"C:\Program Files\AFKLink\GameHelper\S-1-5-21-1\afklink-game-helper.exe")
        )
        .contains("AFKLink"));
        // A drive's root is above every game on it: not a launcher's place.
        assert!(refused(bin, &game, &parent(r"D:\launcher.exe")).contains("outside"));
        // The game's own exe (a game restarting itself), and something not an .exe.
        let own = r"D:\Games\Plain\game.exe";
        assert!(refused(own, &seen(own, 2_000), &parent(own)).contains("the game's own exe"));
        assert!(refused(bin, &game, &parent(r"D:\Games\Scryde\run.com")).contains("not an .exe"));
        // The parent's id reused: the process there now started after the game.
        assert!(refused(
            bin,
            &game,
            &Ok(seen(r"D:\Games\Scryde\Scryde\ScrydeGame.exe", 3_000))
        )
        .contains("started after the game"));
        // The parent has exited — still open somewhere, or gone altogether.
        let dead = ProcessSeen {
            alive: false,
            ..seen(r"D:\Games\Scryde\Scryde\ScrydeGame.exe", 1_000)
        };
        assert!(refused(bin, &game, &Ok(dead)).contains("has exited"));
        assert!(refused(
            bin,
            &game,
            &Err("pid 7 not opened: invalid parameter".into())
        )
        .contains("not read"));
    }

    /// The launch exe: the owner's choice, else the one learned, else the guess beside the game.
    #[test]
    fn the_launch_exe_is_the_owners_choice_then_the_learned_one_then_the_guess() {
        let dir = std::env::temp_dir().join(format!("afklink-launch-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("Game.bin");
        std::fs::write(&bin, b"fixture, never run").unwrap();
        std::fs::write(dir.join("Game.exe"), b"fixture, never run").unwrap();
        let mut config = Config::load_or_create_at(dir.join("config.json")).unwrap();
        config.set_game(Some(GameBinding::new(&bin.to_string_lossy(), "Window")));
        let first = |config: &Config| Wanted::of(config).first().unwrap().clone();
        assert_eq!(first(&config).from, Some(LaunchFrom::Guessed));
        config.set_game_launch_learned(Some(r"D:\Learned\Launcher.exe".into()));
        let w = first(&config);
        assert_eq!(
            (w.exe.as_deref(), w.from),
            (Some(r"D:\Learned\Launcher.exe"), Some(LaunchFrom::Learned))
        );
        config.set_game_launch_exe(Some(r"D:\Chosen\Run.exe".into()));
        let w = first(&config);
        assert_eq!(
            (w.exe.as_deref(), w.from),
            (Some(r"D:\Chosen\Run.exe"), Some(LaunchFrom::Chosen))
        );
        // No game: nothing, whatever is stored.
        config.set_game(None);
        assert_eq!(Wanted::of(&config).first(), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn with_revision(revision: Option<u32>) -> Installed {
        as_installed(Record {
            helper_revision: revision,
            ..record()
        })
    }

    /// Another build's exe of the same revision — every release, whose exe embeds its version — is
    /// not outdated: no update is asked for, and the record's hash is only said.
    #[test]
    fn the_same_revision_from_another_build_is_not_outdated() {
        let another_exe = as_installed(Record {
            helper_sha256: "cd".repeat(32),
            ..record()
        });
        assert_eq!(outdated_why(&another_exe, HELPER_REVISION), None);
        assert!(!outdated(&another_exe, HELPER_REVISION));
        // «Обновить» pressed all the same (a status a moment old): no setup.
        let fit = Fit {
            installed: another_exe,
            wanted: guessed(LAUNCH),
            mismatch: None,
            found: None,
            found_at: None,
            outdated: false,
        };
        assert!(matches!(plan(Ask::Update, &fit, &[]), Plan::Ready(_)));
    }

    /// Another revision installed — older than any this build takes, after the app updated itself
    /// over a changed helper; none at all from a setup before revisions (0: asked once); newer
    /// after a downgrade — is outdated and says both revisions; nothing installed is not.
    #[test]
    fn another_revision_is_outdated_either_way() {
        let older = with_revision(Some(LAUNCHERLESS_SINCE - 1));
        let why = outdated_why(&older, HELPER_REVISION).unwrap();
        assert!(
            why.contains(&format!("revision {}", LAUNCHERLESS_SINCE - 1))
                && why.contains(&format!("carries revision {HELPER_REVISION}"))
                && why.contains(SHA),
            "{why}"
        );
        let none = with_revision(None);
        let why = outdated_why(&none, HELPER_REVISION).unwrap();
        assert!(
            why.contains("revision 0") && why.contains("before revisions"),
            "{why}"
        );
        assert!(outdated(
            &with_revision(Some(HELPER_REVISION + 1)),
            HELPER_REVISION
        ));
        assert!(!outdated(
            &with_revision(Some(HELPER_REVISION)),
            HELPER_REVISION
        ));
        assert!(!outdated(&Installed::default(), HELPER_REVISION));
        // A record from before revisions is outdated against any revision but 0.
        assert!(!outdated(&none, 0));
    }

    /// [`record`]'s one game, of a helper of `revision`, as this app reads it — given Steam as its
    /// launcher in place of its launch exe when `launcher`.
    fn with_launcher(revision: u32, launcher: bool) -> Installed {
        let mut record = read_installed(
            Record {
                helper_revision: Some(revision),
                ..record()
            }
            .to_json()
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        if launcher {
            record.games[0].launch = None;
            record.games[0].launcher = Some(LauncherEntry {
                program: STEAM.into(),
                window_exe: WEBHELPER.into(),
                window_class: "SDL_app".into(),
                run_level: RunLevel::Lua,
                run_level_why: "test".into(),
            });
        }
        Installed {
            record: Some(record),
            ..installed()
        }
    }

    /// Revision 4 only opens a launcher: a record without one takes revision 3 as this build's
    /// helper — the owners who never picked a launcher are asked for no update — and one with a
    /// launcher takes 4 alone. Newer is outdated either way (a downgrade); the task's priority
    /// rule is untouched.
    #[test]
    fn the_revision_a_record_needs_goes_by_its_launcher() {
        assert_eq!(HELPER_REVISION, 4, "the revision that added the launcher");
        assert!(!outdated(&with_launcher(3, false), HELPER_REVISION));
        let why = outdated_why(&with_launcher(3, true), HELPER_REVISION).unwrap();
        assert!(
            why.contains("revision 3") && why.contains("with a launcher"),
            "{why}"
        );
        assert!(!outdated(&with_launcher(4, false), HELPER_REVISION));
        assert!(!outdated(&with_launcher(4, true), HELPER_REVISION));
        assert!(outdated(&with_launcher(2, false), HELPER_REVISION));
        assert!(outdated(&with_launcher(5, false), HELPER_REVISION));
        assert!(outdated(&with_launcher(5, true), HELPER_REVISION));
        let mut old_task = with_launcher(3, false);
        old_task.record.as_mut().unwrap().task_priority = None;
        let why = outdated_why(&old_task, HELPER_REVISION).unwrap();
        assert!(
            why.contains("priority 7") && !why.contains("revision"),
            "{why}"
        );
    }

    /// After the app updated itself over a changed helper the installed one is outdated: it is
    /// offered for an update, and — its record matching — it still gets the signal during a session.
    #[test]
    fn an_outdated_helper_is_offered_an_update_and_works_on() {
        let older = with_revision(Some(LAUNCHERLESS_SINCE - 1));
        assert!(!outdated(&installed(), HELPER_REVISION));
        assert!(outdated(&older, HELPER_REVISION));
        let matching = mismatch(&older, &guessed(LAUNCH), None);
        assert_eq!(matching, None);
        assert_eq!(decide(&connected(1, 1), true, true, matching), Ok(()));
        // Anything else that differs still takes the signal off, whatever the revision.
        let other = GameBinding::new(r"C:\Other\game.exe", "Window");
        let differs = mismatch(
            &installed(),
            &one(&other, LAUNCH, LaunchFrom::Guessed, true),
            None,
        );
        assert!(decide(&connected(1, 1), true, true, differs).is_err());
    }

    /// An older setup registered the task at Task Scheduler's default priority 7 (below
    /// normal): its record has no priority, and the installation is outdated — Settings asks for
    /// the update («Нужно обновление» → «Обновить», Windows' prompt) while the helper works on, as
    /// for another revision. So is a record naming another priority. Each says why.
    #[test]
    fn a_task_registered_below_normal_is_offered_the_update_and_works_on() {
        let old = as_installed(Record {
            task_priority: None,
            ..record()
        });
        assert!(outdated(&old, HELPER_REVISION));
        let why = outdated_why(&old, HELPER_REVISION).unwrap();
        assert!(
            why.contains("an older setup") && why.contains("priority 7"),
            "{why}"
        );
        assert!(!why.contains("revision"), "the same revision: {why}");
        let other = as_installed(Record {
            task_priority: Some(7),
            ..record()
        });
        assert!(outdated_why(&other, HELPER_REVISION).is_some_and(|w| w.contains("priority 7")));
        // Both at once: both said.
        let both = outdated_why(
            &as_installed(Record {
                task_priority: None,
                helper_revision: Some(LAUNCHERLESS_SINCE - 1),
                ..record()
            }),
            HELPER_REVISION,
        )
        .unwrap();
        assert!(
            both.contains("carries revision") && both.contains("an older setup"),
            "{both}"
        );
        // This build's revision, at this build's priority: up to date.
        assert_eq!(outdated_why(&installed(), HELPER_REVISION), None);
        // It works on: the signal does not count it.
        let matching = mismatch(&old, &guessed(LAUNCH), None);
        assert_eq!(matching, None);
        assert_eq!(decide(&connected(1, 1), true, true, matching), Ok(()));
        // «Обновить» runs the setup, with the launch exe its record names.
        let fit = Fit {
            installed: old,
            wanted: guessed(LAUNCH),
            mismatch: None,
            found: None,
            found_at: None,
            outdated: true,
        };
        assert!(matches!(
            plan(Ask::Update, &fit, &[]),
            Plan::Setup { games, .. } if games[0].launch.as_deref() == LAUNCH
        ));
    }

    /// `n` connected sessions in game-only, of `live`.
    fn connected(n: usize, live: usize) -> HelperSessions {
        HelperSessions {
            live,
            connected: live,
            game_only: (0..n).map(|i| format!("s{i}")).collect(),
            ..HelperSessions::default()
        }
    }

    #[test]
    fn the_signal_needs_a_session_the_mode_the_switch_and_a_matching_installation() {
        assert_eq!(decide(&connected(1, 1), true, true, None), Ok(()));
        assert_eq!(decide(&connected(2, 2), true, true, None), Ok(()));
        let no = |r: Result<(), String>| r.unwrap_err();
        let one = connected(1, 1);
        assert!(no(decide(&connected(0, 0), true, true, None)).contains("no live session"));
        assert!(no(decide(&one, false, true, None)).contains("«Только игра» is off"));
        assert!(no(decide(&one, true, false, None)).contains("no game of the list"));
        assert!(no(decide(&one, true, true, Some(Mismatch::Game))).contains("other games"));
        assert!(no(decide(&one, true, true, Some(Mismatch::Launch))).contains("launch exe"));
        assert!(
            no(decide(&one, true, true, Some(Mismatch::NotInstalled))).contains("not installed")
        );
        assert!(
            no(decide(&one, true, true, Some(Mismatch::NeedsSetup))).contains("asks for the setup")
        );
    }

    /// A config.json as a released build wrote it — the single-game keys, no list — in a temp dir
    /// of its own, loaded the way the app loads it (the migration runs), with `files` created there.
    fn released_config(keys: serde_json::Value, files: &[&str]) -> (Config, PathBuf) {
        let dir = std::env::temp_dir().join(format!("afklink-released-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        for file in files {
            std::fs::write(dir.join(file), b"fixture, never run").unwrap();
        }
        let mut text = serde_json::json!({
            "device_id": "843eda6a-0000-4000-8000-000000000000",
            "server_url": "wss://example.test/ws/agent",
            "name": "PC",
            "game_only": true,
            "game_helper": true
        });
        for (k, v) in keys.as_object().unwrap() {
            text[k] = v.clone();
        }
        let text = text
            .to_string()
            .replace("{dir}", &dir.to_string_lossy().replace('\\', "\\\\"));
        std::fs::write(dir.join("config.json"), text).unwrap();
        let config = Config::load_or_create_at(dir.join("config.json")).unwrap();
        assert_eq!(
            config.first_game().map(|g| g.rule()),
            Some(afklink_core::config::GameRule::Launch),
            "migrated to the list with autostart"
        );
        (config, dir)
    }

    /// After the update, a helper installed by a released build for its game and launch exe still
    /// matches the migrated settings and may act: no new setup, so no UAC prompt — with a learned
    /// launch exe and with a guessed one.
    #[test]
    fn a_helper_installed_by_a_released_build_matches_after_the_migration() {
        // Learned: the record's launch exe is the learned one.
        let (config, dir) = released_config(
            serde_json::json!({
                "game": { "exe_path": record().window_exe, "window_class": record().window_class,
                          "display_name": "ScrydeGame.bin" },
                "game_launch_learned": record().launch_exe
            }),
            &[],
        );
        let fit = Fit::of(installed(), &config, None);
        assert_eq!(fit.mismatch, None);
        assert_eq!(
            decide(
                &connected(1, 1),
                config.game_only,
                config.game_helper(),
                fit.mismatch
            ),
            Ok(())
        );
        std::fs::remove_dir_all(&dir).unwrap();

        // Guessed: no launch key; the `.exe` beside the game's `.bin` is what was installed.
        let (config, dir) = released_config(
            serde_json::json!({
                "game": { "exe_path": "{dir}\\Game.bin", "window_class": "Window" }
            }),
            &["Game.bin", "Game.exe"],
        );
        let game = config.game().cloned().expect("a game");
        let exe = dir.join("Game.exe").to_string_lossy().into_owned();
        let mut record = record();
        record.window_exe = game.exe_path.clone();
        record.window_class = "Window".into();
        record.launch_exe = exe.clone();
        let fit = Fit::of(as_installed(record), &config, None);
        let first = fit.wanted.first().unwrap();
        assert_eq!(first.from, Some(LaunchFrom::Guessed));
        assert_eq!(first.exe.as_deref(), Some(exe.as_str()));
        assert_eq!(fit.mismatch, None);
        assert_eq!(
            decide(
                &connected(1, 1),
                config.game_only,
                config.game_helper(),
                fit.mismatch
            ),
            Ok(())
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// An unreadable game list: no game, the switch reads off — the signal stays off, whatever is
    /// installed.
    #[test]
    fn an_unreadable_game_list_keeps_the_signal_off() {
        let (config, dir) = {
            let dir =
                std::env::temp_dir().join(format!("afklink-unreadable-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            let text = serde_json::json!({
                "device_id": "843eda6a-0000-4000-8000-000000000000",
                "server_url": "wss://example.test/ws/agent",
                "name": "PC",
                "game_only": true,
                "game_helper": true,
                "game_launch_exe": record().launch_exe,
                "game": { "exe_path": record().window_exe, "window_class": record().window_class },
                "games": "broken"
            });
            std::fs::write(dir.join("config.json"), text.to_string()).unwrap();
            (
                Config::load_or_create_at(dir.join("config.json")).unwrap(),
                dir,
            )
        };
        assert!(matches!(
            config.games(),
            afklink_core::config::GamesRead::Unreadable
        ));
        let fit = Fit::of(installed(), &config, None);
        assert_eq!(fit.mismatch, Some(Mismatch::Game));
        assert!(!fit.wanted.helper_on(), "nothing wanted");
        assert!(launch_wanted(true, &fit, &[0]).is_empty(), "nothing held");
        assert!(decide(
            &connected(1, 1),
            config.game_only,
            config.game_helper(),
            fit.mismatch
        )
        .is_err());
        assert!(!config.game_helper());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// «Только для гостей»: the helper acts only for sessions game-only applies to. The owner's own
    /// session, with the whole desktop, never lets it launch or bring back the game; a guest's
    /// beside it does.
    #[test]
    fn the_signal_waits_for_a_session_in_game_only() {
        let no = |r: Result<(), String>| r.unwrap_err();
        // Only the owner is connected, with the whole desktop.
        let owner_only = no(decide(&connected(0, 1), true, true, None));
        assert!(
            owner_only.contains("no live session in game-only"),
            "{owner_only}"
        );
        assert!(owner_only.contains("«Только для гостей»"), "{owner_only}");
        // A guest's session beside the owner's: the helper acts.
        assert_eq!(decide(&connected(1, 2), true, true, None), Ok(()));
    }

    /// A session in game-only acts on the game only once it has
    /// connected — requested and still connecting (or never connecting), it does not; the reason
    /// says so, with the counts from the same look.
    #[test]
    fn the_signal_waits_for_the_session_to_connect() {
        let connecting = HelperSessions {
            live: 2,
            connected: 1,
            game_only: Vec::new(),
            game_only_connecting: vec!["guest".to_string()],
            ..HelperSessions::default()
        };
        let why = decide(&connecting, true, true, None).unwrap_err();
        assert!(
            why.contains("no connected session in game-only yet")
                && why.contains("1 still connecting")
                && why.contains("1 of 2 live connected"),
            "{why}"
        );
        let connected_now = HelperSessions {
            connected: 2,
            game_only: vec!["guest".to_string()],
            game_only_connecting: Vec::new(),
            ..connecting
        };
        assert_eq!(decide(&connected_now, true, true, None), Ok(()));
    }

    /// The name end to end through the helper's own read (`afklink_game_helper::front_named`): a
    /// window wanted is named; a change takes the old name away and makes the new one; no window
    /// wanted, and nothing is named. A name that cannot be made (a mutex squats on it) is not tried
    /// again for the same window, and is when another one is wanted. The pids and windows are made
    /// up: no game window carries them.
    #[cfg(windows)]
    #[test]
    fn the_wanted_window_is_named_and_a_change_replaces_the_name() {
        use afklink_game_helper::{front_name, front_named};
        use windows::core::HSTRING;
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::CreateMutexW;
        let a = HelperFront {
            hwnd: 0x7ff0_0a01,
            pid: 4_000_000_001,
        };
        let b = HelperFront {
            hwnd: 0x7ff0_0b01,
            pid: 4_000_000_005,
        };
        let named = |f: HelperFront| front_named(f.pid, f.hwnd as usize).unwrap();
        let mut watch = Watch {
            on: false,
            set: false,
            reason: String::new(),
            off_since: None,
            sessions: Vec::new(),
            front: None,
            launch: Vec::new(),
            held: None,
            turn: 0,
        };
        assert!(!named(a));
        watch.name(Some(a), &Native);
        assert!(named(a));
        watch.name(Some(a), &Native);
        assert!(named(a), "the same window: kept");
        watch.name(Some(b), &Native);
        assert!(!named(a) && named(b), "the old name gone, the new one made");
        watch.name(None, &Native);
        assert!(!named(b), "no window wanted: no name");
        assert!(watch.front.is_none());
        // A mutex on a's name: not made, held as tried; not tried again until another is wanted.
        let name = HSTRING::from(front_name(a.pid, a.hwnd as usize));
        // SAFETY: a named mutex with the default security, not owned; closed below.
        let squat = unsafe { CreateMutexW(None, false, &name) }.unwrap();
        watch.name(Some(a), &Native);
        assert!(watch.front.as_ref().is_some_and(|n| n.event.is_none()));
        // SAFETY: the test's own handle.
        unsafe { CloseHandle(squat) }.unwrap();
        watch.name(Some(a), &Native);
        assert!(!named(a), "the same window: not tried again");
        watch.name(Some(b), &Native);
        watch.name(Some(a), &Native);
        assert!(named(a), "tried again once another window was wanted");
        watch.name(None, &Native);
    }

    #[test]
    fn only_a_fresh_state_is_shown() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let at = |secs_ago: u64, state: HelperState| StateFile {
            format: STATE_FORMAT,
            state,
            reason: String::new(),
            since_ms: 0,
            updated_ms: afklink_game_helper::unix_ms(now) - secs_ago * 1000,
            pid: 1,
            elevated: true,
            launches: 0,
            failed_starts: 0,
            focus_set_foreground: 0,
            focus_uia: 0,
            focus_refused: 0,
            launch_pending: false,
            failed_launch_since_ms: None,
        };
        assert_eq!(
            fresh_state(
                vec![at(50, HelperState::Idle), at(5, HelperState::GaveUp)],
                now
            )
            .map(|s| s.state),
            Some(HelperState::GaveUp)
        );
        assert_eq!(fresh_state(vec![at(600, HelperState::Running)], now), None);
        assert_eq!(fresh_state(Vec::new(), now), None);
    }

    /// «Игра не запускается» goes by the helper's failed-launch mark, which outlives the session
    /// (the helper idle between sessions still has it) — and by `gave_up` for an older helper's
    /// file without the mark; a stale file shows nothing.
    #[test]
    fn the_failed_launch_line_goes_by_the_mark_and_by_an_older_helpers_give_up() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let file = |secs_ago: u64, state: HelperState, mark: Option<u64>| StateFile {
            format: STATE_FORMAT,
            state,
            reason: String::new(),
            since_ms: 0,
            updated_ms: afklink_game_helper::unix_ms(now) - secs_ago * 1000,
            pid: 1,
            elevated: true,
            launches: 0,
            failed_starts: 0,
            focus_set_foreground: 0,
            focus_uia: 0,
            focus_refused: 0,
            launch_pending: false,
            failed_launch_since_ms: mark,
        };
        let shows = |f: StateFile| failed_launch(fresh_state(vec![f], now).as_ref());
        // Between sessions: idle, the mark kept.
        assert!(shows(file(5, HelperState::Idle, Some(1))));
        assert!(shows(file(5, HelperState::GaveUp, Some(1))));
        // Taken off: the game ran.
        assert!(!shows(file(5, HelperState::Running, None)));
        assert!(!shows(file(5, HelperState::Idle, None)));
        // An older helper: no mark, its give-up for the session.
        let mut old = serde_json::to_value(file(5, HelperState::GaveUp, None)).unwrap();
        old.as_object_mut()
            .unwrap()
            .remove("failed_launch_since_ms");
        assert!(shows(StateFile::parse(old.to_string().as_bytes()).unwrap()));
        // A stale file is no helper.
        assert!(!shows(file(600, HelperState::GaveUp, Some(1))));
        assert!(!failed_launch(None));
    }

    /// A stopped helper's task is started again only while the helper is on, a record installed,
    /// the task not known gone and no fresh `state.json`; at most once a minute, less often while it
    /// keeps stopping.
    #[test]
    fn a_stopped_helper_is_started_again_only_when_on_installed_and_stale() {
        let stopped = Installed {
            task: Some(TaskSeen::Present { running: false }),
            ..installed()
        };
        assert!(revive_wanted(true, &stopped, false));
        // Its task not read yet: looked at all the same.
        let unread = Installed {
            task: None,
            ..installed()
        };
        assert!(revive_wanted(true, &unread, false));
        assert!(!revive_wanted(true, &stopped, true), "a fresh state.json");
        assert!(!revive_wanted(false, &stopped, false), "the switch off");
        let no_task = Installed {
            task: Some(TaskSeen::Absent),
            ..installed()
        };
        assert!(!revive_wanted(true, &no_task, false));
        assert!(!revive_wanted(true, &Installed::default(), false));
        let unreadable = Installed {
            record: None,
            record_error: Some("record.json unreadable".into()),
            ..stopped
        };
        assert!(!revive_wanted(true, &unreadable, false));
        assert_eq!(revive_delay(0), Duration::from_secs(60));
        assert_eq!(revive_delay(1), Duration::from_secs(120));
        assert_eq!(revive_delay(3), Duration::from_secs(480));
        assert_eq!(revive_delay(4), REVIVE_MAX);
        assert_eq!(revive_delay(40), REVIVE_MAX);
    }

    /// The viewer hears «Игра запускается» only while the signal is on and a fresh `state.json`
    /// says a launch of the helper's waits for the window; a stale file, or an older helper's
    /// without the field, says nothing of the kind.
    #[test]
    fn the_sessions_are_told_of_a_launch_only_from_a_fresh_state_while_the_signal_is_on() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let file = |secs_ago: u64, launch_pending: bool| StateFile {
            format: STATE_FORMAT,
            state: HelperState::Launching,
            reason: "launched; its process not seen yet".into(),
            since_ms: 0,
            updated_ms: afklink_game_helper::unix_ms(now) - secs_ago * 1000,
            pid: 1,
            elevated: true,
            launches: 1,
            failed_starts: 0,
            focus_set_foreground: 0,
            focus_uia: 0,
            focus_refused: 0,
            launch_pending,
            failed_launch_since_ms: None,
        };
        let pending = fresh_state(vec![file(1, true)], now);
        assert!(launching(true, pending.as_ref()));
        assert!(launching_why(true, "1 live session(s)", pending.as_ref())
            .contains("a launch of its own waits for the game's window (launching: launched"));
        // The signal off: the helper does nothing, whatever its file still says.
        assert!(!launching(false, pending.as_ref()));
        assert!(launching_why(false, "no live session", pending.as_ref())
            .contains("signal is off: no live session"));
        // Not pending, stale, none.
        let done = fresh_state(vec![file(1, false)], now);
        assert!(!launching(true, done.as_ref()));
        assert!(launching_why(true, "", done.as_ref()).contains("no launch of its own"));
        let stale = fresh_state(vec![file(600, true)], now);
        assert!(!launching(true, stale.as_ref()));
        assert!(launching_why(true, "", stale.as_ref()).contains("no fresh state.json"));
        // An older helper's file: no `launch_pending` at all.
        let mut old = serde_json::to_value(file(1, true)).unwrap();
        old.as_object_mut().unwrap().remove("launch_pending");
        let old = StateFile::parse(old.to_string().as_bytes()).unwrap();
        assert!(!launching(true, Some(&old)));
    }

    #[test]
    fn a_setup_outcome_tells_cancel_missing_file_and_failure_apart() {
        assert_eq!(outcome_of(Some(setup::Exit::Done)), Outcome::Done);
        assert_eq!(
            outcome_of(Some(setup::Exit::NotFound)),
            Outcome::Failed(Failure::NotFound)
        );
        assert_eq!(
            outcome_of(Some(setup::Exit::Scheduler)),
            Outcome::Failed(Failure::Failed)
        );
        assert_eq!(outcome_of(None), Outcome::Failed(Failure::Failed));
        assert_eq!(Failure::NotFound.code(), "not_found");
        assert_eq!(Failure::Failed.code(), "failed");
    }

    #[test]
    fn windows_arguments_keep_spaces_unicode_quotes_and_trailing_slashes() {
        assert_eq!(
            quote_arg(r"C:\Users\Иван Петров\game.exe"),
            "\"C:\\Users\\Иван Петров\\game.exe\""
        );
        assert_eq!(quote_arg("a\"b\\"), "\"a\\\"b\\\\\"");
        assert_eq!(quote_arg(""), "\"\"");
        assert_eq!(quote_arg(r"C:\dir\"), "\"C:\\dir\\\\\"");
    }

    #[test]
    fn the_launch_exe_is_the_owners_choice_else_the_default() {
        let dir = std::env::temp_dir().join(format!("afklink-launch-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("Game.bin");
        let exe = dir.join("Game.exe");
        std::fs::write(&bin, b"fixture, never run").unwrap();
        let mut config = Config::load_or_create_at(dir.join("config.json")).unwrap();
        config.set_game(Some(GameBinding::new(&bin.to_string_lossy(), "Window")));
        let launch_for = |c: &Config| Wanted::of(c).first().and_then(|g| g.exe.clone());
        assert_eq!(launch_for(&config), None, "no .exe beside the .bin");
        std::fs::write(&exe, b"fixture, never run").unwrap();
        assert_eq!(
            launch_for(&config),
            Some(exe.to_string_lossy().into_owned())
        );
        config.set_game_launch_exe(Some(r"D:\Chosen\Launcher.exe".into()));
        assert_eq!(
            launch_for(&config).as_deref(),
            Some(r"D:\Chosen\Launcher.exe")
        );
        config.set_game(None);
        assert_eq!(launch_for(&config), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The mirror: on its first look only recent lines, then each new line once, across a rotation.
    #[test]
    fn the_mirror_reads_each_new_line_once_across_a_rotation() {
        let dir = std::env::temp_dir().join(format!("afklink-mirror-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join(LOG_FILE);
        std::fs::write(
            &log,
            "2020-01-01T00:00:00.000Z INFO helper: old\n2026-10-02T10:00:00.000Z INFO helper: recent\n",
        )
        .unwrap();
        let mut tail = Tail::new(
            &dir,
            LOG_FILE,
            LOG_OLD_FILE,
            "2026-01-01T00:00:00.000Z".into(),
        );
        assert_eq!(
            tail.read().unwrap(),
            vec!["2026-10-02T10:00:00.000Z INFO helper: recent".to_string()]
        );
        assert!(tail.read().unwrap().is_empty());
        // A half-written line waits for its end.
        let mut text = std::fs::read_to_string(&log).unwrap();
        text.push_str(
            "2026-10-02T10:00:01.000Z INFO helper: next\n2026-10-02T10:00:02.000Z INFO hel",
        );
        std::fs::write(&log, &text).unwrap();
        assert_eq!(tail.read().unwrap().len(), 1);
        // Rotated: the old file's rest, then the new file.
        text.push_str("per: rest\n");
        std::fs::write(dir.join(LOG_OLD_FILE), &text).unwrap();
        std::fs::write(&log, "2026-10-02T10:00:03.000Z INFO setup: new\n").unwrap();
        assert_eq!(
            tail.read().unwrap(),
            vec![
                "2026-10-02T10:00:02.000Z INFO helper: rest".to_string(),
                "2026-10-02T10:00:03.000Z INFO setup: new".to_string()
            ]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Only the main window changes the helper or the list: the pairing request's is refused.
    #[test]
    fn only_the_main_window_changes_the_helper() {
        assert!(main_window_only("main").is_ok());
        assert_eq!(
            main_window_only("pair-request"),
            Err(Failure::Failed.code())
        );
    }

    const STEAM: &str = r"C:\Program Files (x86)\Steam\steam.exe";
    const WEBHELPER: &str = r"C:\Program Files (x86)\Steam\bin\cef\steamwebhelper.exe";
    /// A launcher window's title: never in a line the app logs.
    const TITLE: &str = "Steam — private title";

    /// [`two_games`] with B's rule «Открывать лаунчер» and Steam's window picked for it
    /// (`launcher`: its fields, over Steam's).
    fn with_launcher_rule(rule: &str, launcher: serde_json::Value) -> serde_json::Value {
        let mut games = two_games("x", false);
        let mut picked = serde_json::json!({
            "exe": WEBHELPER, "class": "SDL_app", "title": TITLE, "program": STEAM
        });
        for (k, v) in launcher.as_object().unwrap() {
            picked[k] = v.clone();
        }
        games[1]["rule"] = rule.into();
        games[1]["launcher"] = picked;
        games
    }

    /// [`two_installed`] with Steam as B's launcher (`program`: what opens it).
    fn two_installed_with(program: &str) -> Installed {
        let mut installed = two_installed();
        let record = installed.record.as_mut().unwrap();
        let b = record_index(record, r"C:\B\b.exe", "B").unwrap();
        record.games[b].launcher = Some(LauncherEntry {
            program: program.into(),
            window_exe: WEBHELPER.into(),
            window_class: "sdl_APP".into(),
            run_level: RunLevel::Lua,
            run_level_why: "test".into(),
        });
        installed
    }

    fn fit_of(games: serde_json::Value, installed: Installed) -> Fit {
        let (config, dir) = listed(games);
        let fit = Fit::of(installed, &config, None);
        std::fs::remove_dir_all(&dir).unwrap();
        fit
    }

    /// «Открывать лаунчер» with a launcher the game can use: the record gets the launcher — its
    /// program, its window's exe and class, never its title — and no launch exe; the helper is on
    /// for it alone. Another rule, or a launcher it cannot use, puts none in the record.
    #[test]
    fn a_launcher_rule_projects_its_launcher_and_no_launch_exe() {
        let fit = fit_of(
            with_launcher_rule("launcher", serde_json::json!({})),
            two_installed_with(STEAM),
        );
        let b = &fit.wanted.games.as_ref().unwrap()[1];
        let projected = b.projected();
        assert_eq!(projected.launch, None);
        assert_eq!(
            projected.launcher,
            Some(setup::Launcher {
                program: STEAM.into(),
                window_exe: WEBHELPER.into(),
                window_class: "SDL_app".into(),
            })
        );
        assert!(!b.launches);
        assert!(!fit.wanted.describe().contains(TITLE));
        assert!(!fit.installed.describe().contains(TITLE));
        // A alone launches; with A's rule off the launcher keeps the helper on.
        let mut games = with_launcher_rule("launcher", serde_json::json!({}));
        games[0]["rule"] = "none".into();
        let (config, dir) = listed(games);
        assert!(Wanted::of(&config).helper_on());
        std::fs::remove_dir_all(&dir).unwrap();
        for (rule, launcher) in [
            ("none", serde_json::json!({})),
            ("launch", serde_json::json!({})),
            ("launcher", serde_json::json!({ "title": " " })),
            (
                "launcher",
                serde_json::json!({ "exe": r"C:\B\b.exe", "class": "B" }),
            ),
        ] {
            let mut games = with_launcher_rule(rule, launcher.clone());
            games[0]["rule"] = "none".into();
            let (config, dir) = listed(games);
            let wanted = Wanted::of(&config);
            std::fs::remove_dir_all(&dir).unwrap();
            let b = &wanted.games.as_ref().unwrap()[1];
            assert_eq!(b.projected().launcher, None, "{rule} {launcher}");
            assert_eq!(wanted.helper_on(), rule == "launch", "{rule} {launcher}");
        }
    }

    /// The record matches a launcher game only with its launcher — the same program, window exe
    /// and class (case aside) — and only then can the PC open it: places' `rule` and the core's
    /// `launchable`, as for a launch.
    #[test]
    fn a_launcher_matches_only_as_installed_and_only_then_opens() {
        let games = || with_launcher_rule("launcher", serde_json::json!({}));
        let same = fit_of(games(), two_installed_with(STEAM));
        assert_eq!(same.mismatch, None);
        assert_eq!([0, 1, 2].map(|p| launchable(&same, p)), [true, true, false]);
        let without = fit_of(games(), two_installed());
        assert_eq!(without.mismatch, Some(Mismatch::Launch));
        assert_eq!([0, 1].map(|p| launchable(&without, p)), [false, false]);
        let other = fit_of(
            games(),
            two_installed_with(r"C:\Program Files (x86)\Steam\other.exe"),
        );
        assert_eq!(other.mismatch, Some(Mismatch::Launch));
        // The rule off while the record still has it: set up again, without it.
        let off = fit_of(
            with_launcher_rule("none", serde_json::json!({})),
            two_installed_with(STEAM),
        );
        assert_eq!(off.mismatch, Some(Mismatch::Launch));
        assert!(!launchable(&off, 1));
        // A launch asked for the launcher's game goes to its record index, as a game's.
        assert_eq!(launch_wanted(true, &same, &[1]), [0]);
    }

    /// A launcher that is one of a game's programs — another game's, or its own game's — is the
    /// record's to refuse, before Windows' prompt: the setup's own check of the projection.
    #[test]
    fn a_launcher_never_is_a_games_program() {
        let check = |launcher: serde_json::Value| {
            let fit = fit_of(with_launcher_rule("launcher", launcher), two_installed());
            setup::check(&projection(&fit.wanted).unwrap())
        };
        assert_eq!(check(serde_json::json!({})), Ok(()));
        assert!(check(serde_json::json!({ "program": r"D:\Games\A\a.exe" })).is_err());
        assert!(check(serde_json::json!({ "exe": r"C:\B\b.exe" })).is_err());
        assert!(check(serde_json::json!({ "program": "steam.exe" })).is_err());
    }

    fn picked(exe: &str, title: &str) -> PickedWindow {
        PickedWindow {
            pid: 7,
            exe_path: exe.into(),
            class: "SDL_app".into(),
            title: title.into(),
        }
    }

    /// The pick: never the game's own program's window, nor one the list cannot use; Steam's
    /// window is opened by its parent `steam.exe`, any other by its own program — a game's
    /// updater's parent (a temporary file) is not what opens it; a store's client is asked about
    /// first.
    #[test]
    fn a_launcher_pick_takes_the_store_parent_and_refuses_the_rest() {
        let game = GameBinding::new(r"D:\Games\A\a.bin", "A");
        let pick = |w: &PickedWindow, parent: Option<&str>, confirmed| {
            launcher_pick(&game, w, parent, confirmed)
        };
        let steam = picked(WEBHELPER, TITLE);
        assert_eq!(
            pick(&steam, Some(STEAM), false),
            Err(LauncherRefused::Store)
        );
        let bound = pick(&steam, Some(STEAM), true).unwrap();
        assert_eq!(
            (
                bound.program.as_str(),
                bound.exe.as_str(),
                bound.title.as_str()
            ),
            (STEAM, WEBHELPER, TITLE)
        );
        let updater = picked(r"D:\Games\A\Updater.exe", "Scryde");
        let temp = r"C:\Users\x\AppData\Local\Temp\Scryde-update-1.exe";
        assert_eq!(
            pick(&updater, Some(temp), false).unwrap().program,
            updater.exe_path
        );
        assert_eq!(
            pick(&updater, None, false).unwrap().program,
            updater.exe_path
        );
        // A store's own window, its parent Explorer: still a store's client.
        let launcher = picked(r"C:\Battle.net\Battle.net.exe", "Battle.net");
        assert_eq!(
            pick(&launcher, Some(r"C:\Windows\explorer.exe"), false),
            Err(LauncherRefused::Store)
        );
        let game_own = picked(r"d:\games\a\A.BIN", "Launcher");
        assert_eq!(pick(&game_own, None, true), Err(LauncherRefused::Game));
        let untitled = picked(r"D:\Games\A\Updater.exe", "  ");
        assert_eq!(pick(&untitled, None, true), Err(LauncherRefused::Unusable));
        // Windows' own hosts and shells, as the window's program or the one started: never, the
        // owner's word or not.
        for (exe, parent) in [
            (r"C:\Windows\System32\conhost.exe", None),
            (
                r"C:\Program Files\WindowsApps\Terminal\WindowsTerminal.exe",
                None,
            ),
            (
                r"C:\Windows\System32\WindowsPowerShell\v1.0\PowerShell.exe",
                None,
            ),
            (r"C:\Windows\explorer.exe", None),
            (r"C:\Windows\System32\ApplicationFrameHost.exe", None),
            (r"D:\Tools\OpenConsole.exe", Some(STEAM)),
            (r"D:\Tools\cmd.exe", None),
            (r"C:\Program Files\PowerShell\7\pwsh.exe", None),
        ] {
            assert_eq!(
                pick(&picked(exe, "Shell"), parent, true),
                Err(LauncherRefused::System),
                "{exe}"
            );
        }
        // A console or terminal window by its class, case aside, whatever program it reports:
        // Windows 10's classic console reports its client, not conhost.
        for class in [
            "ConsoleWindowClass",
            "cascadia_hosting_window_class",
            " PseudoConsoleWindow ",
        ] {
            let console = PickedWindow {
                class: class.into(),
                ..picked(r"C:\Python312\python.exe", "Shell")
            };
            assert_eq!(
                pick(&console, None, true),
                Err(LauncherRefused::System),
                "{class}"
            );
        }
        assert!(pick(&picked(r"C:\Python312\python.exe", "Shell"), None, true).is_ok());
        // Steam's window with its parent not read: still Steam's store, asked first.
        assert_eq!(pick(&steam, None, false), Err(LauncherRefused::Store));
        assert_eq!(pick(&steam, None, true).unwrap().program, WEBHELPER);
        assert_eq!(
            [
                LauncherRefused::Game,
                LauncherRefused::System,
                LauncherRefused::Store,
                LauncherRefused::Unusable
            ]
            .map(LauncherRefused::code),
            [
                "launcher_game",
                "launcher_system",
                "launcher_store",
                "failed"
            ]
        );
    }

    /// The counters: `game_helper` while some game has «Запускать игру», `game_launcher` while
    /// some has «Открывать лаунчер» — each sent only when it moved.
    #[test]
    fn the_rules_counters_move_with_the_list() {
        use afklink_protocol::metrics::PcSettingKey::{GameHelper, GameLauncher};
        let flags = |games: serde_json::Value| {
            let (config, dir) = listed(games);
            let flags = rule_flags(&config);
            std::fs::remove_dir_all(&dir).unwrap();
            flags
        };
        let plain = flags(two_games("x", false));
        let launcher = flags(with_launcher_rule("launcher", serde_json::json!({})));
        let mut games = with_launcher_rule("launcher", serde_json::json!({}));
        games[0]["rule"] = "none".into();
        let only_launcher = flags(games);
        assert_eq!((plain, launcher), ([true, false], [true, true]));
        let moved = |a, b| moved(a, b).collect::<Vec<_>>();
        assert!(moved(plain, plain).is_empty());
        assert_eq!(moved(plain, launcher), [(GameLauncher, true)]);
        assert_eq!(moved(launcher, only_launcher), [(GameHelper, false)]);
        assert_eq!(
            moved(only_launcher, plain),
            [(GameHelper, true), (GameLauncher, false)]
        );
    }

    /// [`GameHelper`]'s own methods against stand-ins for Task Scheduler and the setup: none of them
    /// may wait for a lock its own thread or another holds (`turn_on` waiting on itself for
    /// `installed`, holding the config, hangs the window on «Установить»).
    #[cfg(windows)]
    mod locks {
        use std::sync::atomic::{AtomicU32, Ordering};
        use std::sync::mpsc::{self, RecvTimeoutError};

        use afklink_core::game::GameBinding;
        use afklink_core::{Agent, Backends, Identity};
        use afklink_game_helper::RunLevel;

        use super::super::*;
        use super::{STEAM, TITLE, WEBHELPER};

        const SID: &str = "S-1-5-21-1-2-3-1001";
        const CLASS: &str = "GameWindowClass";
        /// The game's window exe, an `.exe`: its own launch exe when none is chosen or learned.
        const GAME: &str = r"D:\Games\Test\Game.exe";
        const LEARNED: &str = r"D:\Games\Test\Launcher.exe";
        /// Ample for calls of a few milliseconds each: past it, a thread waits for a lock for good.
        const LIMIT: Duration = Duration::from_secs(10);

        /// Task Scheduler and the elevated setup, stood in for: the task as last set, each setup's
        /// arguments kept, and a setup that does to what the app reads what the real one does — an
        /// install writes this build's record and starts the task, a removal takes both away.
        struct Fake {
            dir: PathBuf,
            task: Mutex<TaskSeen>,
            setups: Mutex<Vec<Vec<String>>>,
            runs: AtomicU32,
            /// The owner declines Windows' prompt: the setup is asked for, and nothing runs.
            declines: AtomicBool,
            /// The setup runs and fails (exit «Remove»), changing nothing.
            fails: AtomicBool,
            /// Called once, at the next prompt, before it is answered: what a test looks at then.
            at_prompt: Mutex<Option<Box<dyn FnOnce() + Send>>>,
            /// Files that are not there; every other is.
            missing: Mutex<Vec<&'static str>>,
            /// The live sessions; none unless a test says so.
            sessions: Mutex<HelperSessions>,
            /// Called once, when the sessions are next read, after they are.
            at_sessions: Mutex<Option<Box<dyn FnOnce() + Send>>>,
        }

        impl Fake {
            fn setups(&self) -> Vec<Vec<String>> {
                lock(&self.setups).clone()
            }
        }

        impl Platform for Fake {
            fn task(&self, _: &str) -> Result<TaskSeen, String> {
                Ok(*lock(&self.task))
            }

            fn run_task(&self, _: &str) -> Result<(), String> {
                self.runs.fetch_add(1, Ordering::SeqCst);
                *lock(&self.task) = TaskSeen::Present { running: true };
                Ok(())
            }

            fn is_file(&self, path: &Path) -> bool {
                !lock(&self.missing).iter().any(|m| Path::new(m) == path)
            }

            fn sessions(&self, _: &AgentControl) -> HelperSessions {
                let seen = lock(&self.sessions).clone();
                let then = lock(&self.at_sessions).take();
                if let Some(then) = then {
                    then();
                }
                seen
            }

            /// Under a name of its own, which no helper installed on this PC looks at.
            fn ask(&self, name: &str) -> Result<(platform::Signal, bool), String> {
                platform::Signal::hold(&format!("{name}.{}", uuid::Uuid::new_v4()))
            }

            fn elevate(
                &self,
                args: &[String],
                _: Option<usize>,
                _: Duration,
            ) -> Result<Option<Option<u32>>, String> {
                lock(&self.setups).push(args.to_vec());
                let look = lock(&self.at_prompt).take();
                if let Some(look) = look {
                    look();
                }
                if self.declines.load(Ordering::SeqCst) {
                    return Ok(None);
                }
                if self.fails.load(Ordering::SeqCst) {
                    return Ok(Some(Some(
                        u32::try_from(setup::Exit::Remove.code()).unwrap(),
                    )));
                }
                let parsed: Vec<OsString> = args.iter().map(OsString::from).collect();
                let path = self.dir.join(RECORD_FILE);
                let exit = match setup::parse(&parsed) {
                    Some(Ok(setup::Action::Install(install))) => {
                        let levels = install.uniform(RunLevel::Lua, "a stand-in");
                        let record = GamesRecord {
                            format: RECORD_FORMAT_GAMES,
                            helper_sha256: HELPER_SHA256.into(),
                            games: install.entries(levels)?,
                            sid: install.sid,
                            written_ms: 2,
                            task_priority: Some(TASK_PRIORITY),
                            helper_revision: Some(HELPER_REVISION),
                        };
                        std::fs::write(&path, record.to_json()?).map_err(|e| e.to_string())?;
                        *lock(&self.task) = TaskSeen::Present { running: true };
                        setup::Exit::Done
                    }
                    Some(Ok(setup::Action::Remove { .. })) => {
                        match std::fs::remove_file(&path) {
                            Ok(()) => {}
                            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                            Err(e) => return Err(e.to_string()),
                        }
                        *lock(&self.task) = TaskSeen::Absent;
                        setup::Exit::Done
                    }
                    _ => setup::Exit::Arguments,
                };
                Ok(Some(Some(u32::try_from(exit.code()).unwrap())))
            }
        }

        struct Rig {
            helper: GameHelper,
            control: AgentControl,
            fake: Arc<Fake>,
            base: PathBuf,
        }

        impl Drop for Rig {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.base);
            }
        }

        /// A helper over a scratch install directory — `record` there, or none; the task as
        /// `task` — and a config with [`GAME`] bound, as `set` leaves it. Nothing started: no
        /// watch thread, no signal.
        fn rig(record: Option<Record>, task: TaskSeen, set: impl FnOnce(&mut Config)) -> Rig {
            let base =
                std::env::temp_dir().join(format!("afklink-helper-locks-{}", uuid::Uuid::new_v4()));
            let dir = base.join("install");
            std::fs::create_dir_all(&dir).unwrap();
            if let Some(record) = record {
                std::fs::write(dir.join(RECORD_FILE), record.to_json().unwrap()).unwrap();
            }
            let mut config = Config::load_or_create_at(base.join("config.json")).unwrap();
            config.set_game(Some(GameBinding::new(GAME, CLASS)));
            set(&mut config);
            let identity = Identity::load_or_create_at(base.join("identity.json")).unwrap();
            let backends = Backends {
                make_capturer: Box::new(|_| {
                    Err(std::io::Error::other("no capture in a test").into())
                }),
                list_monitors: None,
                make_game_capturer: Box::new(|_| {
                    Err(std::io::Error::other("no capture in a test").into())
                }),
                make_encoder: Box::new(
                    || Err(std::io::Error::other("no encoder in a test").into()),
                ),
                injector: Arc::new(afklink_input::SendInputInjector::default()),
                // A media host's session has no places and no tiles.
                still_source: None,
            };
            let (_agent, control) = Agent::new(config, Arc::new(identity), backends);
            let fake = Arc::new(Fake {
                dir: dir.clone(),
                task: Mutex::new(task),
                setups: Mutex::default(),
                runs: AtomicU32::new(0),
                declines: AtomicBool::new(false),
                fails: AtomicBool::new(false),
                at_prompt: Mutex::new(None),
                missing: Mutex::default(),
                sessions: Mutex::default(),
                at_sessions: Mutex::new(None),
            });
            let helper =
                GameHelper::new(control.clone(), Ok(SID.into()), Ok(dir), None, fake.clone());
            // The installation read, as the watch thread reads it at the app's start.
            let reader = helper.clone();
            within("the first read", LIMIT, move || {
                reader.refresh("a test's start")
            });
            Rig {
                helper,
                control,
                fake,
                base,
            }
        }

        /// A record for [`GAME`] with `launch`, of the helper revision `revision` (this build's
        /// exe: the hash decides nothing).
        fn record_of(revision: Option<u32>, launch: &str) -> Record {
            Record {
                format: afklink_game_helper::RECORD_FORMAT,
                helper_sha256: HELPER_SHA256.into(),
                sid: SID.into(),
                launch_exe: launch.into(),
                window_exe: GAME.into(),
                window_class: CLASS.into(),
                run_level: RunLevel::Lua,
                run_level_why: "a test's".into(),
                written_ms: 1,
                task_priority: Some(TASK_PRIORITY),
                helper_revision: revision,
            }
        }

        /// A revision older than any this build takes: an installation the app's update left
        /// behind.
        fn older() -> Option<u32> {
            Some(LAUNCHERLESS_SINCE - 1)
        }

        /// A second game's window exe, an `.exe`: its own launch exe.
        const OTHER: &str = r"D:\Games\Other\Other.exe";

        fn id_at(rig: &Rig, position: usize) -> String {
            let config = lock(&rig.control.config);
            let GamesRead::List(list) = config.games() else {
                unreachable!("a test's list is readable");
            };
            list[position].id().to_string()
        }

        fn first_id(rig: &Rig) -> String {
            id_at(rig, 0)
        }

        fn rules(rig: &Rig) -> Vec<GameRule> {
            let config = lock(&rig.control.config);
            let GamesRead::List(list) = config.games() else {
                unreachable!("a test's list is readable");
            };
            list.iter().map(ListedGame::rule).collect()
        }

        /// [`GAME`] launching over its matching installation, and [`OTHER`] added with `rule`.
        fn two_game_rig(rule: GameRule) -> Rig {
            rig(
                Some(record_of(Some(HELPER_REVISION), GAME)),
                TaskSeen::Present { running: true },
                |c| {
                    c.set_game_helper(true);
                    let id = c.add_game(GameBinding::new(OTHER, "OtherWindow")).unwrap();
                    c.edit_game(&id, GameEdit::Rule(rule)).unwrap();
                },
            )
        }

        fn set_rule(rig: &Rig, position: usize, launch: bool) -> Result<(), Failure> {
            let (helper, id) = (rig.helper.clone(), id_at(rig, position));
            within("set_rule", LIMIT, move || {
                let rule = if launch {
                    GameRule::Launch
                } else {
                    GameRule::None
                };
                helper.set_rule(Some(&id), rule, None)
            })
        }

        /// The second game's rule on by its id: the record lacks it — what `mismatch` says — and one
        /// setup installs both games; game 1's rule is untouched.
        #[test]
        fn a_second_games_rule_goes_on_through_one_setup() {
            let rig = two_game_rig(GameRule::None);
            assert_eq!(dto(&rig).mismatch, Some(Mismatch::Game));
            assert_eq!(set_rule(&rig, 1, true), Ok(()));
            let setups = rig.fake.setups();
            assert_eq!(setups.len(), 1, "{setups:?}");
            assert_eq!(setups[0][1], "install");
            assert!(setups[0].iter().any(|a| a == OTHER), "{setups:?}");
            assert_eq!(rules(&rig), [GameRule::Launch, GameRule::Launch]);
            assert_eq!(dto(&rig).mismatch, None);
        }

        /// The owner declines the prompt: the rule goes back for that game alone.
        #[test]
        fn a_declined_prompt_gives_the_rule_back_to_that_game_alone() {
            let rig = two_game_rig(GameRule::None);
            rig.fake.declines.store(true, Ordering::SeqCst);
            assert_eq!(set_rule(&rig, 1, true), Ok(()));
            assert_eq!(rig.fake.setups().len(), 1, "the prompt was asked for");
            assert_eq!(rules(&rig), [GameRule::Launch, GameRule::None]);
        }

        /// One game's rule off while another launches: the setup without it, not the removal.
        #[test]
        fn a_rule_off_beside_another_launching_sets_up_again() {
            let rig = two_game_rig(GameRule::Launch);
            assert_eq!(set_rule(&rig, 1, false), Ok(()));
            let setups = rig.fake.setups();
            assert_eq!(setups.len(), 1, "{setups:?}");
            assert_eq!(setups[0][1], "install", "not the removal");
            assert_eq!(rules(&rig), [GameRule::Launch, GameRule::None]);
            let shown = dto(&rig);
            assert!(shown.enabled && shown.mismatch.is_none(), "{shown:?}");
        }

        /// Edits only save: a game added and a window added wait together, and one «Разрешить»
        /// (the switch's setup) installs both.
        #[test]
        fn one_setup_covers_several_edits() {
            let rig = rig(
                Some(record_of(Some(HELPER_REVISION), GAME)),
                TaskSeen::Present { running: true },
                |c| {
                    c.set_game_helper(true);
                },
            );
            assert_eq!(dto(&rig).mismatch, None);
            let first = first_id(&rig);
            rig.control
                .add_game(GameBinding::new(OTHER, "OtherWindow"), &programs_apart)
                .unwrap();
            assert_eq!(
                rig.control
                    .edit_game(&first, GameEdit::AddWindow, &programs_apart),
                Ok(true)
            );
            assert!(rig.fake.setups().is_empty(), "edits run no setup");
            assert_eq!(dto(&rig).mismatch, Some(Mismatch::Game));
            // «Разрешить» in the list: the switch of a game that launches.
            assert_eq!(rules(&rig)[0], GameRule::Launch);
            assert_eq!(set_rule(&rig, 0, true), Ok(()));
            assert_eq!(rig.fake.setups().len(), 1);
            assert_eq!(dto(&rig).mismatch, None);
        }

        /// A change for a game: by id, or game 1 when none is named (the single-game calls); an id
        /// not in the list is refused. The helper's part of each game comes by its position.
        #[test]
        fn a_change_is_for_the_named_game_or_game_1() {
            let rig = two_game_rig(GameRule::None);
            let second = id_at(&rig, 1);
            let helper = rig.helper.clone();
            let targets = within("target", LIMIT, move || {
                [
                    helper.target(None),
                    helper.target(Some(&second)),
                    helper.target(Some("nope")),
                ]
            });
            assert_eq!(
                targets,
                [
                    Ok(Some(first_id(&rig))),
                    Ok(Some(id_at(&rig, 1))),
                    Err(Failure::Failed)
                ]
            );
            let helper = rig.helper.clone();
            let (_, games, ()) = within("dto_with", LIMIT, move || helper.dto_with(|_| ()));
            assert_eq!(games.len(), 2);
            assert_eq!(games[1].launch_exe.as_deref(), Some(OTHER));
            assert!(!games[1].failed_launch && games[1].found_launch.is_none());
            // The section's list only where places are served: absent otherwise, so the state the
            // window reads is the single game's, as it always was.
            let (control, helper) = (rig.control.clone(), rig.helper.clone());
            let shown = within("game_only::dto", LIMIT, move || {
                serde_json::to_value(game_only::dto(&control, &helper)).unwrap()
            });
            assert_eq!(
                shown.get("games").is_some(),
                afklink_core::places::PLACES_ENABLED,
                "{shown}"
            );
        }

        /// `games` — window exe, class, launch exe — installed as the setup writes them (the
        /// record's order, one window each), the task running, and the installation read again.
        fn install(rig: &Rig, games: &[(&str, &str, Option<&str>)]) {
            let mut entries: Vec<GameEntry> = games
                .iter()
                .map(|&(exe, class, launch)| GameEntry {
                    window_exe: exe.into(),
                    window_class: class.into(),
                    slots: 1,
                    run_level: RunLevel::Lua,
                    run_level_why: "a test's".into(),
                    launch: launch.map(str::to_string),
                    launcher: None,
                })
                .collect();
            afklink_game_helper::sort_games(&mut entries);
            let record = GamesRecord {
                format: RECORD_FORMAT_GAMES,
                helper_sha256: HELPER_SHA256.into(),
                sid: SID.into(),
                written_ms: 1,
                task_priority: Some(TASK_PRIORITY),
                helper_revision: Some(HELPER_REVISION),
                games: entries,
            };
            std::fs::write(rig.fake.dir.join(RECORD_FILE), record.to_json().unwrap()).unwrap();
            *lock(&rig.fake.task) = TaskSeen::Present { running: true };
            let helper = rig.helper.clone();
            within("a read", LIMIT, move || helper.refresh("a test's record"));
        }

        /// [`two_game_rig`] over a record that lists both games as the settings have them.
        fn both(rule: GameRule) -> Rig {
            let rig = two_game_rig(rule);
            let other = (rule == GameRule::Launch).then_some(OTHER);
            install(
                &rig,
                &[(GAME, CLASS, Some(GAME)), (OTHER, "OtherWindow", other)],
            );
            assert_eq!(dto(&rig).mismatch, None);
            rig
        }

        fn fit(rig: &Rig) -> Fit {
            let helper = rig.helper.clone();
            within("fit", LIMIT, move || helper.fit())
        }

        /// A connected session in game-only: what lets the signal on.
        fn a_session() -> HelperSessions {
            HelperSessions {
                live: 1,
                connected: 1,
                game_only: vec!["s1".into()],
                ..HelperSessions::default()
            }
        }

        /// The launch arguments the setup was given for the game whose window exe is `exe`.
        fn launch_arg<'a>(setup: &'a [String], exe: &str) -> Option<&'a str> {
            let at = setup.iter().position(|a| a == exe)?;
            setup.get(at + 3).map(String::as_str)
        }

        fn config_bytes(rig: &Rig) -> Vec<u8> {
            std::fs::read(rig.base.join("config.json")).unwrap()
        }

        /// A rule off beside another launching game, from a record of both: the prompt declined,
        /// the rule stays off and the record still launches it — the signal stays off, and the
        /// other game waits too.
        #[test]
        fn a_declined_rule_off_pauses_the_list() {
            let rig = both(GameRule::Launch);
            rig.fake.declines.store(true, Ordering::SeqCst);
            assert_eq!(set_rule(&rig, 1, false), Ok(()));
            assert_eq!(rig.fake.setups().len(), 1, "the prompt was asked for");
            assert_eq!(rules(&rig), [GameRule::Launch, GameRule::None]);
            let fit = fit(&rig);
            assert_eq!(fit.mismatch, Some(Mismatch::Launch));
            assert!(decide(&a_session(), true, true, fit.mismatch).is_err());
            assert!(!launchable(&fit, 0), "the other game waits");
        }

        /// A rule on from a matching record, the prompt declined: the rule goes back, and the
        /// other game works on.
        #[test]
        fn a_declined_rule_on_leaves_the_other_game_working() {
            let rig = both(GameRule::None);
            rig.fake.declines.store(true, Ordering::SeqCst);
            assert_eq!(set_rule(&rig, 1, true), Ok(()));
            assert_eq!(rig.fake.setups().len(), 1, "the prompt was asked for");
            assert_eq!(rules(&rig), [GameRule::Launch, GameRule::None]);
            let fit = fit(&rig);
            assert_eq!(fit.mismatch, None);
            assert_eq!(decide(&a_session(), true, true, fit.mismatch), Ok(()));
            assert!(launchable(&fit, 0));
        }

        /// A rule off confirmed: the setup's arguments carry no launch for that game, and still
        /// the other's.
        #[test]
        fn a_rule_off_sets_up_that_game_without_launch() {
            let rig = both(GameRule::Launch);
            assert_eq!(set_rule(&rig, 1, false), Ok(()));
            let setups = rig.fake.setups();
            assert_eq!(setups.len(), 1, "{setups:?}");
            assert_eq!(launch_arg(&setups[0], OTHER), Some("-"), "{setups:?}");
            assert_eq!(launch_arg(&setups[0], GAME), Some(GAME), "{setups:?}");
            assert_eq!(dto(&rig).mismatch, None);
        }

        /// Another program for a launching game: another game for the record — nothing launched
        /// until the setup, whose arguments carry the new program and not the old launch exe.
        #[test]
        fn another_program_drops_the_old_launch_exe() {
            const CHOSEN: &str = r"D:\Games\Other\OtherLauncher.exe";
            const NEW: &str = r"D:\Games\New\New.exe";
            let rig = two_game_rig(GameRule::Launch);
            let second = id_at(&rig, 1);
            rig.control
                .edit_game(
                    &second,
                    GameEdit::LaunchExe(Some(CHOSEN.into())),
                    &programs_apart,
                )
                .unwrap();
            install(
                &rig,
                &[
                    (GAME, CLASS, Some(GAME)),
                    (OTHER, "OtherWindow", Some(CHOSEN)),
                ],
            );
            assert_eq!(dto(&rig).mismatch, None);
            let program = GameEdit::Program {
                exe_path: NEW.into(),
                window_class: "NewWindow".into(),
            };
            let (control, helper, id) = (rig.control.clone(), rig.helper.clone(), second.clone());
            let edited = within("edit", LIMIT, move || {
                game_only::edit_in(&control, &helper, true, &id, program, None).map(|_| ())
            });
            assert_eq!(edited, Ok(()));
            let fit = fit(&rig);
            assert_eq!(fit.mismatch, Some(Mismatch::Game));
            assert!(
                !launchable(&fit, 0) && !launchable(&fit, 1),
                "nothing launched"
            );
            assert_eq!(set_rule(&rig, 0, true), Ok(()), "«Разрешить»");
            let setups = rig.fake.setups();
            assert_eq!(setups.len(), 1, "{setups:?}");
            assert!(!setups[0].iter().any(|a| a == CHOSEN), "{setups:?}");
            assert!(setups[0].iter().any(|a| a == NEW), "{setups:?}");
        }

        /// The learned launcher Settings offers goes to its own game's entry, not game 1's.
        #[test]
        fn a_found_launcher_is_offered_on_its_game_alone() {
            let (listed, dir) = super::listed(serde_json::json!([
                {
                    "id": "aaaaaaaaaaaaaaaa", "exe_path": OTHER, "window_class": "OtherWindow",
                    "rule": "none", "windows": [{ "id": "aaaaaaaaaaaaaaa1" }]
                },
                {
                    "id": "bbbbbbbbbbbbbbbb", "exe_path": GAME, "window_class": CLASS,
                    "rule": "launch", "launch_learned": LEARNED,
                    "windows": [{ "id": "bbbbbbbbbbbbbbb1" }]
                }
            ]));
            let rig = rig(None, TaskSeen::Absent, |c| *c = listed);
            install(
                &rig,
                &[(OTHER, "OtherWindow", None), (GAME, CLASS, Some(GAME))],
            );
            let helper = rig.helper.clone();
            let (shown, games, ()) = within("dto_with", LIMIT, move || helper.dto_with(|_| ()));
            std::fs::remove_dir_all(&dir).unwrap();
            assert_eq!(shown.mismatch, None);
            assert_eq!(games[0].found_launch, None);
            assert_eq!(games[1].found_launch.as_deref(), Some(LEARNED));
        }

        /// A change refused by the app's check is neither in force nor saved.
        #[test]
        fn a_refused_list_change_is_not_made() {
            let rig = two_game_rig(GameRule::None);
            let shown = |rig: &Rig| serde_json::to_value(&*lock(&rig.control.config)).unwrap();
            let before = (config_bytes(&rig), shown(&rig));
            let second = id_at(&rig, 1);
            let refuse = |_: &Config, _: &Config| Err(Refused::Other("a test's"));
            assert_eq!(
                rig.control.edit_game(&second, GameEdit::AddWindow, &refuse),
                Err(Refused::Other("a test's"))
            );
            assert!(rig
                .control
                .add_game(GameBinding::new(r"D:\Games\Third\Third.exe", "W"), &refuse)
                .is_err());
            assert_eq!(config_bytes(&rig), before.0, "not saved");
            assert_eq!(shown(&rig), before.1, "not in force");
        }

        /// A program another game launches, or a launch exe that is another game's program: the
        /// record could not hold both, so the list refuses it with that game's id — nothing
        /// saved, no prompt.
        #[test]
        fn two_games_never_share_a_program() {
            let rig = rig(None, TaskSeen::Absent, |c| {
                c.set_game_helper(true);
                c.set_game_launch_exe(Some(LEARNED.into()));
                c.add_game(GameBinding::new(OTHER, "OtherWindow")).unwrap();
            });
            let (first, second) = (first_id(&rig), id_at(&rig, 1));
            let before = config_bytes(&rig);
            let (control, helper) = (rig.control.clone(), rig.helper.clone());
            let other_id = second.clone();
            let answers = within("the list's commands", LIMIT, move || {
                let program = |exe: &str| GameEdit::Program {
                    exe_path: exe.into(),
                    window_class: "Elsewhere".into(),
                };
                [
                    // Game 1 launches LEARNED: no other game may be that program.
                    game_only::add_in(&control, &helper, true, LEARNED, "Elsewhere").map(|_| ()),
                    game_only::edit_in(&control, &helper, true, &other_id, program(LEARNED), None)
                        .map(|_| ()),
                ]
            });
            assert_eq!(answers, [0, 1].map(|_| Err(format!("in_list:{first}"))));
            // The other way: game 1's launch exe set to game 2's program.
            assert_eq!(
                rig.control.edit_game(
                    &first,
                    GameEdit::LaunchExe(Some(OTHER.into())),
                    &programs_apart
                ),
                Err(Refused::InList(second))
            );
            assert_eq!(config_bytes(&rig), before);
            assert!(rig.fake.setups().is_empty(), "no prompt");
        }

        /// A list that already has two games sharing a program (written before the rule) stays
        /// editable, so the owner can repair it: only a pair that newly shares one is refused.
        #[test]
        fn a_list_already_sharing_a_program_can_be_repaired() {
            let shared = || {
                let (listed, dir) = super::listed(serde_json::json!([
                    {
                        "id": "aaaaaaaaaaaaaaaa", "exe_path": GAME, "window_class": CLASS,
                        "rule": "launch", "launch_exe": LEARNED,
                        "windows": [{ "id": "aaaaaaaaaaaaaaa1" }]
                    },
                    {
                        "id": "bbbbbbbbbbbbbbbb", "exe_path": LEARNED, "window_class": "W",
                        "rule": "none", "windows": [{ "id": "bbbbbbbbbbbbbbb1" }]
                    }
                ]));
                (rig(None, TaskSeen::Absent, |c| *c = listed), dir)
            };
            let (a, b) = ("aaaaaaaaaaaaaaaa", "bbbbbbbbbbbbbbbb");
            let (rig, dir) = shared();
            let edit = |id: &str, edit| rig.control.edit_game(id, edit, &programs_apart);
            let name = GameEdit::Name {
                name: Some("Основа".into()),
            };
            assert_eq!(edit(a, name), Ok(true), "a rename");
            assert_eq!(edit(b, GameEdit::AddWindow), Ok(true), "a window");
            let third = rig
                .control
                .add_game(GameBinding::new(OTHER, "OtherWindow"), &programs_apart)
                .unwrap();
            assert_eq!(
                edit(a, GameEdit::LaunchExe(Some(OTHER.into()))),
                Err(Refused::InList(third)),
                "a newly sharing pair"
            );
            let program = GameEdit::Program {
                exe_path: r"D:\Games\New\New.exe".into(),
                window_class: "NewWindow".into(),
            };
            assert_eq!(edit(b, program), Ok(true), "rebound apart");
            std::fs::remove_dir_all(&dir).unwrap();
            let (rig, dir) = shared();
            assert_eq!(
                rig.control.edit_game(b, GameEdit::Remove, &programs_apart),
                Ok(true),
                "one of the two removed"
            );
            std::fs::remove_dir_all(&dir).unwrap();
        }

        /// A new binding is checked as the record checks its games — the released picker's is
        /// not: what it always took, it takes.
        #[test]
        fn a_new_binding_is_checked_as_the_record_is() {
            let rig = two_game_rig(GameRule::None);
            let second = id_at(&rig, 1);
            let before = config_bytes(&rig);
            let (control, helper) = (rig.control.clone(), rig.helper.clone());
            let answers = within("the list's commands", LIMIT, move || {
                let bad = [
                    (r"Games\Third.exe", "W"),
                    ("D:\\Games\\Th\0ird.exe", "W"),
                    (r"D:\Games\Third\Third.exe", "W\nX"),
                ];
                bad.map(|(exe, class)| {
                    let program = GameEdit::Program {
                        exe_path: exe.into(),
                        window_class: class.into(),
                    };
                    (
                        game_only::add_in(&control, &helper, true, exe, class).map(|_| ()),
                        game_only::edit_in(&control, &helper, true, &second, program, None)
                            .map(|_| ()),
                    )
                })
            });
            let refused = || Err("refused".to_string());
            assert_eq!(answers, [0, 1, 2].map(|_| (refused(), refused())));
            assert_eq!(config_bytes(&rig), before);
            rig.control
                .set_game_binding(Some(GameBinding::new(r"Games\Third.exe", "W\nX")));
            let config = lock(&rig.control.config);
            assert_eq!(config.game().unwrap().exe_path, r"Games\Third.exe");
        }

        /// The list's commands while places are off: refused, nothing changed.
        #[test]
        fn the_list_is_not_changed_without_places() {
            let rig = two_game_rig(GameRule::None);
            let second = id_at(&rig, 1);
            let before = config_bytes(&rig);
            let (control, helper) = (rig.control.clone(), rig.helper.clone());
            let answers = within("the list's commands", LIMIT, move || {
                [
                    game_only::add_in(&control, &helper, false, r"D:\Games\Third\Third.exe", "W")
                        .map(|_| ()),
                    game_only::edit_in(
                        &control,
                        &helper,
                        false,
                        &second,
                        GameEdit::AddWindow,
                        None,
                    )
                    .map(|_| ()),
                ]
            });
            assert_eq!(answers, [0, 1].map(|_| Err("refused".to_string())));
            assert_eq!(config_bytes(&rig), before);
            assert_eq!(rules(&rig).len(), 2);
        }

        /// «Обновить» never turns a rule on in the list: with game 2 launching it sets up as the
        /// rules are; with none launching it changes nothing — and without places, game 1's goes
        /// on, as it always did.
        #[test]
        fn update_changes_no_rule_in_the_list() {
            let update = |rig: &Rig, places: bool| {
                let helper = rig.helper.clone();
                within("update", LIMIT, move || {
                    helper.update_with(None, Ask::Update, places)
                })
            };
            let rig = both(GameRule::Launch);
            let first = first_id(&rig);
            rig.control
                .edit_game(&first, GameEdit::Rule(GameRule::None), &programs_apart)
                .unwrap();
            assert_eq!(update(&rig, true), Ok(()));
            assert_eq!(rules(&rig), [GameRule::None, GameRule::Launch]);
            assert_eq!(rig.fake.setups().len(), 1, "set up as the rules are");
            let second = id_at(&rig, 1);
            rig.control
                .edit_game(&second, GameEdit::Rule(GameRule::None), &programs_apart)
                .unwrap();
            assert_eq!(update(&rig, true), Ok(()));
            assert_eq!(rules(&rig), [GameRule::None, GameRule::None]);
            assert_eq!(rig.fake.setups().len(), 1, "nothing asked");
            assert_eq!(update(&rig, false), Ok(()));
            assert_eq!(rules(&rig), [GameRule::Launch, GameRule::None]);
            assert_eq!(rig.fake.setups().len(), 2, "the released «Обновить»");
        }

        /// A change for a game gone meanwhile stops before the setup: `failed`, no prompt.
        #[test]
        fn a_change_for_a_gone_game_runs_no_setup() {
            let rig = two_game_rig(GameRule::Launch);
            let helper = rig.helper.clone();
            let answers = within("gone", LIMIT, move || {
                [
                    helper
                        .turn_on(Some("gone"), GameRule::Launch, None, Ask::Switch)
                        .map(|_| ()),
                    helper.turn_off(Some("gone"), None),
                ]
            });
            assert_eq!(answers, [Err(Failure::Failed), Err(Failure::Failed)]);
            assert!(rig.fake.setups().is_empty(), "no prompt");
            assert_eq!(rules(&rig), [GameRule::Launch, GameRule::Launch]);
        }

        /// A game not yet installed removed, so the list is the record again: a launch asked for a
        /// position goes to the game now there, by its program — not to the record's game at the
        /// old position.
        #[test]
        fn a_launch_follows_the_game_when_one_before_it_is_removed() {
            let rig = rig(None, TaskSeen::Absent, |c| {
                c.set_game_helper(true);
                c.add_game(GameBinding::new(r"D:\Games\New\New.exe", "NewWindow"))
                    .unwrap();
                let id = c.add_game(GameBinding::new(OTHER, "OtherWindow")).unwrap();
                c.edit_game(&id, GameEdit::Rule(GameRule::Launch)).unwrap();
            });
            install(
                &rig,
                &[
                    (GAME, CLASS, Some(GAME)),
                    (OTHER, "OtherWindow", Some(OTHER)),
                ],
            );
            assert_eq!(dto(&rig).mismatch, Some(Mismatch::Game));
            let new = id_at(&rig, 1);
            let (control, helper) = (rig.control.clone(), rig.helper.clone());
            let removed = within("remove", LIMIT, move || {
                game_only::edit_in(&control, &helper, true, &new, GameEdit::Remove, None)
                    .map(|_| ())
            });
            assert_eq!(removed, Ok(()));
            let fit = fit(&rig);
            assert_eq!(fit.mismatch, None);
            let record = fit.installed.record.as_ref().unwrap();
            let other = record_index(record, OTHER, "OtherWindow").unwrap();
            assert_ne!(other, 1, "the record's order is not the list's");
            assert_eq!(launch_wanted(true, &fit, &[1]), [other]);
        }

        /// [`GAME`] launching over its matching installation, the only game.
        fn one_launching() -> Rig {
            rig(
                Some(record_of(Some(HELPER_REVISION), GAME)),
                TaskSeen::Present { running: true },
                |c| {
                    c.set_game_helper(true);
                },
            )
        }

        /// The list's removal of the game at `position`, as the window sends it.
        fn remove(rig: &Rig, position: usize) -> Result<(), String> {
            let (control, helper, id) = (
                rig.control.clone(),
                rig.helper.clone(),
                id_at(rig, position),
            );
            within("remove", LIMIT, move || {
                game_only::edit_in(&control, &helper, true, &id, GameEdit::Remove, None).map(|_| ())
            })
        }

        /// The signal as last decided, and why.
        fn signal(rig: &Rig) -> (bool, String) {
            let watch = lock(&rig.helper.0.watch);
            (watch.on, watch.reason.clone())
        }

        const OFF: &str = "the helper is off";

        /// A helper installed for [`GAME`], whose rule is off, and `more` games added, none
        /// launching: an orphaned helper.
        fn orphan(more: &[&'static str]) -> Rig {
            let more = more.to_vec();
            rig(
                Some(record_of(Some(HELPER_REVISION), GAME)),
                TaskSeen::Present { running: true },
                move |c| {
                    c.set_game_helper(false);
                    for exe in more {
                        c.add_game(GameBinding::new(exe, "W")).unwrap();
                    }
                },
            )
        }

        /// The last launching game removed: one setup, the removal for the owner's SID alone, with
        /// the config not held and the game still listed with its rule at the prompt; then the
        /// game is gone, the helper too, and the signal is off.
        #[test]
        fn removing_the_last_launching_game_removes_the_helper() {
            let rig = one_launching();
            let seen = Arc::new(Mutex::new(None));
            let (control, into) = (rig.control.clone(), seen.clone());
            *lock(&rig.fake.at_prompt) = Some(Box::new(move || {
                let free = control.config.try_lock().is_ok();
                let config = lock(&control.config);
                let GamesRead::List(list) = config.games() else {
                    unreachable!("a test's list is readable");
                };
                let rules: Vec<_> = list.iter().map(ListedGame::rule).collect();
                *lock(&into) = Some((free, rules));
            }));
            assert_eq!(remove(&rig, 0), Ok(()));
            let setups = rig.fake.setups();
            assert_eq!(setups.len(), 1, "{setups:?}");
            assert_eq!(setups[0][1..], ["remove", SID], "{setups:?}");
            let (free, then) = lock(&seen).take().expect("the prompt was asked for");
            assert!(free, "the config is not held through the prompt");
            assert_eq!(
                then,
                [GameRule::Launch],
                "listed with its rule at the prompt"
            );
            assert!(rules(&rig).is_empty(), "the game is gone");
            assert!(!dto(&rig).installed, "the helper is gone");
            let (on, why) = signal(&rig);
            assert!(!on && why.starts_with(OFF), "{why}");
        }

        /// The prompt declined for a launching game: the game, its rule, the saved file and the
        /// signal exactly as before; the helper installed.
        #[test]
        fn a_declined_removal_of_a_launching_game_changes_nothing() {
            let rig = one_launching();
            let helper = rig.helper.clone();
            within("evaluate", LIMIT, move || helper.evaluate("a test's start"));
            let before = (config_bytes(&rig), signal(&rig));
            rig.fake.declines.store(true, Ordering::SeqCst);
            assert_eq!(remove(&rig, 0), Err("remove_declined".to_string()));
            assert_eq!(rig.fake.setups().len(), 1, "the prompt was asked for");
            assert_eq!(rules(&rig), [GameRule::Launch]);
            assert_eq!((config_bytes(&rig), signal(&rig)), before);
            assert!(dto(&rig).installed);
        }

        /// The removal's setup failed: as declined, and the window is told which it was.
        #[test]
        fn a_failed_removal_changes_nothing() {
            let rig = one_launching();
            let before = config_bytes(&rig);
            rig.fake.fails.store(true, Ordering::SeqCst);
            assert_eq!(remove(&rig, 0), Err("remove_failed".to_string()));
            assert_eq!(rig.fake.setups().len(), 1);
            assert_eq!(rules(&rig), [GameRule::Launch]);
            assert_eq!(config_bytes(&rig), before);
            assert!(dto(&rig).installed);
        }

        /// The record's games by their window exes.
        fn recorded(rig: &Rig) -> Vec<String> {
            let record = fit(rig).installed.record.expect("a record");
            record.games.into_iter().map(|g| g.window_exe).collect()
        }

        /// Another game still launches: one prompt sets the helper up for it while the removed one
        /// is still listed, then the list is changed, and the installation matches it.
        #[test]
        fn a_removal_beside_another_launching_game_sets_the_helper_up_for_it() {
            // Last: a game that does not launch is in the record too.
            for (removed, rule) in [
                (0, GameRule::Launch),
                (1, GameRule::Launch),
                (1, GameRule::None),
            ] {
                let rig = both(rule);
                let (control, seen) = (rig.control.clone(), Arc::new(Mutex::new(0)));
                let into = seen.clone();
                *lock(&rig.fake.at_prompt) = Some(Box::new(move || {
                    let config = lock(&control.config);
                    if let GamesRead::List(list) = config.games() {
                        *lock(&into) = list.len();
                    }
                }));
                assert_eq!(remove(&rig, removed), Ok(()));
                let setups = rig.fake.setups();
                assert_eq!(setups.len(), 1, "{setups:?}");
                assert_eq!(setups[0][1], "install", "{setups:?}");
                assert_eq!(*lock(&seen), 2, "both listed at the prompt");
                assert_eq!(recorded(&rig), [[OTHER, GAME][removed]]);
                assert_eq!(rules(&rig), [GameRule::Launch]);
                assert_eq!(fit(&rig).mismatch, None);
            }
        }

        /// The installation already is the one for the games that stay: no prompt.
        #[test]
        fn a_removal_of_a_game_not_installed_asks_nothing() {
            let rig = two_game_rig(GameRule::Launch);
            assert_eq!(dto(&rig).mismatch, Some(Mismatch::Game));
            assert_eq!(remove(&rig, 1), Ok(()));
            assert!(rig.fake.setups().is_empty(), "no prompt");
            assert_eq!(fit(&rig).mismatch, None);
        }

        /// The installation does not match before the removal either: the same one prompt for the
        /// games that stay, and nothing changes without it.
        #[test]
        fn a_removal_over_an_installation_that_does_not_match_asks_too() {
            let rig = two_game_rig(GameRule::Launch);
            assert_eq!(dto(&rig).mismatch, Some(Mismatch::Game));
            let before = config_bytes(&rig);
            rig.fake.declines.store(true, Ordering::SeqCst);
            assert_eq!(remove(&rig, 0), Err("remove_declined".to_string()));
            assert_eq!(config_bytes(&rig), before);
            assert_eq!(recorded(&rig), [GAME]);
            rig.fake.declines.store(false, Ordering::SeqCst);
            assert_eq!(remove(&rig, 0), Ok(()));
            assert_eq!(rig.fake.setups().len(), 2, "one prompt each");
            assert_eq!(recorded(&rig), [OTHER]);
            assert_eq!(fit(&rig).mismatch, None);
        }

        /// Whether the main view asks for the setup, after the watch thread's look.
        fn permission(rig: &Rig) -> bool {
            rig.helper.check_pending();
            rig.helper.evaluate("a test's look");
            rig.helper.permission_due()
        }

        /// The games that stay cannot be set up — a file is gone, or one's launcher is another
        /// listed game: the other goes with no prompt, and the main view does not ask for a setup
        /// that would be refused.
        #[test]
        fn a_removal_beside_a_game_that_cannot_be_set_up_asks_nothing() {
            let gone = both(GameRule::Launch);
            lock(&gone.fake.missing).push(GAME);
            let refused = two_game_rig(GameRule::None);
            {
                let mut config = lock(&refused.control.config);
                with_launcher(&mut config, 0);
                config.add_game(GameBinding::new(STEAM, "Steam")).unwrap();
            }
            for (rig, left) in [(gone, 1), (refused, 2)] {
                let record = || std::fs::read(rig.fake.dir.join(RECORD_FILE)).unwrap();
                let before = record();
                assert_eq!(remove(&rig, 1), Ok(()));
                assert!(rig.fake.setups().is_empty(), "no prompt");
                assert_eq!(rules(&rig).len(), left);
                assert_eq!(record(), before);
                assert!(fit(&rig).mismatch.is_some());
                assert!(!permission(&rig));
            }
        }

        /// A file goes under an unchanged list: no prompt for a setup that would be refused, and the
        /// main view stops asking for it; the file back, it asks again.
        #[test]
        fn a_file_gone_under_an_unchanged_list_asks_nothing_until_it_is_back() {
            let rig = two_game_rig(GameRule::Launch);
            assert!(permission(&rig));
            lock(&rig.fake.missing).push(OTHER);
            assert_eq!(set_rule(&rig, 1, true), Err(Failure::NotFound));
            assert!(rig.fake.setups().is_empty(), "no prompt");
            assert!(!rig.helper.permission_due());
            lock(&rig.fake.missing).clear();
            assert!(!permission(&rig), "not looked at again yet");
            rig.helper.look_again();
            assert!(permission(&rig));
            lock(&rig.fake.missing).push(OTHER);
            rig.helper.look_again();
            assert!(!permission(&rig));
        }

        /// The record there and its task gone is not an installed helper: no prompt.
        #[test]
        fn a_removal_with_the_task_gone_asks_nothing() {
            let rig = both(GameRule::Launch);
            *lock(&rig.fake.task) = TaskSeen::Absent;
            let helper = rig.helper.clone();
            within("a read", LIMIT, move || helper.refresh("a test's task"));
            assert_eq!(remove(&rig, 1), Ok(()));
            assert!(rig.fake.setups().is_empty(), "no prompt");
        }

        /// A connected session that asks for the game at position 0 and names its window.
        fn live(rig: &Rig) {
            *lock(&rig.fake.sessions) = HelperSessions {
                front: Some(HelperFront { hwnd: 1, pid: 1 }),
                launch: vec![0],
                ..a_session()
            };
        }

        /// What the helper is told: allowed, the record games to launch, whether a window is named.
        type Told = (bool, Vec<usize>, bool);

        /// What the helper is told now, nothing decided for it.
        fn told(helper: &GameHelper) -> Told {
            let watch = lock(&helper.0.watch);
            let launch = watch.launch.iter().map(|(i, _)| *i).collect();
            (watch.on, launch, watch.front.is_some())
        }

        /// What the helper is told after another look, the signal's shortest pause over.
        fn told_anew(helper: &GameHelper) -> Told {
            lock(&helper.0.watch).off_since = None;
            helper.evaluate("a test's look");
            told(helper)
        }

        /// Wanted on is not set: only a write that succeeded, with the window's name made and no
        /// hold, says the helper brings that window forward; one that turned it off
        /// does not, though the window is still named. The sessions come back from the look.
        #[test]
        fn the_helper_is_signalled_only_by_a_write_that_succeeded() {
            let rig = both(GameRule::Launch);
            live(&rig);
            let helper = rig.helper.clone();
            // No signal in this run: every write of it fails.
            assert!(told_anew(&helper).0, "wanted on");
            assert_eq!(helper.signalled(), None);
            let seen = helper.evaluate("a test's look").expect("decided");
            assert_eq!(seen.front, Some(HelperFront { hwnd: 1, pid: 1 }));

            // The same over a signal, under a name of its own that no helper looks at.
            let name = format!(r"Local\AFKLink.Test.{}", uuid::Uuid::new_v4());
            let (signal, _) = platform::Signal::hold(&name).unwrap();
            let helper = GameHelper::new(
                rig.control.clone(),
                Ok(SID.into()),
                Ok(rig.fake.dir.clone()),
                Some(signal),
                rig.fake.clone(),
            );
            helper.refresh("a test's start");
            assert!(told_anew(&helper).0, "wanted on");
            assert_eq!(helper.signalled(), Some(HelperFront { hwnd: 1, pid: 1 }));
            lock(&helper.0.watch).held = Some("a test's hold");
            assert_eq!(helper.signalled(), None);
            lock(&helper.0.watch).held = None;
            *lock(&rig.fake.sessions) = HelperSessions {
                front: Some(HelperFront { hwnd: 1, pid: 1 }),
                ..HelperSessions::default()
            };
            assert_eq!(told_anew(&helper), (false, Vec::new(), true));
            assert_eq!(helper.signalled(), None);
        }

        /// What the helper is told at the next prompt: as it opens, and after another look.
        fn told_at_prompt(rig: &Rig) -> Arc<Mutex<Vec<Told>>> {
            let seen = Arc::new(Mutex::new(Vec::new()));
            let (helper, into) = (rig.helper.clone(), seen.clone());
            *lock(&rig.fake.at_prompt) = Some(Box::new(move || {
                let at_once = told(&helper);
                *lock(&into) = vec![at_once, told_anew(&helper)];
            }));
            seen
        }

        /// A removal that moves a game's index in the record, a session asking for that game: the
        /// helper is told nothing from before the prompt until the list is changed too, whatever
        /// is decided meanwhile; then its new index — or the old one, when nothing changed.
        #[test]
        fn a_removal_tells_the_helper_nothing_until_the_list_is_the_records() {
            const OFF: Told = (false, Vec::new(), false);
            for (declines, fails, then) in [(true, false, 1), (false, true, 1), (false, false, 0)] {
                let rig = both(GameRule::Launch);
                live(&rig);
                assert_eq!(told_anew(&rig.helper), (true, vec![1], true));
                rig.fake.declines.store(declines, Ordering::SeqCst);
                rig.fake.fails.store(fails, Ordering::SeqCst);
                let seen = told_at_prompt(&rig);
                assert_eq!(remove(&rig, 1).is_ok(), !declines && !fails);
                assert_eq!(*lock(&seen), [OFF, OFF], "at the prompt");
                // The look at the prompt ended the pause: on again as the hold ends.
                assert_eq!(told(&rig.helper), (true, vec![then], true));
            }
        }

        /// «Обновить» installs the same games at the same indices: a live session's game keeps its
        /// helper through the prompt.
        #[test]
        fn an_update_of_the_same_games_holds_nothing() {
            let rig = rig(
                Some(record_of(older(), GAME)),
                TaskSeen::Present { running: true },
                |c| {
                    c.set_game_helper(true);
                },
            );
            live(&rig);
            assert_eq!(told_anew(&rig.helper), (true, vec![0], true));
            let seen = told_at_prompt(&rig);
            let helper = rig.helper.clone();
            let updated = within("«Обновить»", LIMIT, move || {
                helper.update(None, Ask::Update)
            });
            assert_eq!(updated, Ok(()));
            assert_eq!(rig.fake.setups().len(), 1);
            assert_eq!(*lock(&seen), vec![(true, vec![0], true); 2]);
        }

        /// A hold is one at a time, ends when its change panics, and a decision begun before it is
        /// not carried out after it.
        #[test]
        fn a_hold_ends_with_its_change_and_outdates_what_was_read_before() {
            const PANIC: &str = "a test's panic in a change";
            let rig = both(GameRule::Launch);
            live(&rig);
            let helper = rig.helper.clone();
            assert!(told_anew(&helper).0);
            let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _held = helper.hold("a test's change").expect("not held");
                assert!(helper.hold("another").is_none());
                assert!(!told(&helper).0, "at once");
                assert!(!told_anew(&helper).0);
                panic!("{PANIC}");
            }));
            // Not an assertion of the change's that failed.
            let panic = ended.unwrap_err();
            assert_eq!(panic.downcast_ref::<String>().unwrap(), PANIC);
            assert!(told_anew(&helper).0, "decided again");

            // The sessions are read as live; then a hold comes and goes, and they are over.
            let (inside, fake) = (helper.clone(), rig.fake.clone());
            *lock(&rig.fake.at_sessions) = Some(Box::new(move || {
                drop(inside.hold("a test's change"));
                *lock(&fake.sessions) = HelperSessions::default();
                lock(&inside.0.watch).off_since = None;
            }));
            helper.evaluate("begun before the hold");
            assert!(!lock(&helper.0.watch).on, "what it read is outdated");
        }

        /// The prompt of a rule not confirmed, or its setup failed: the game's mark and offer come
        /// back with its rule — but not over a mark written meanwhile.
        #[test]
        fn a_rule_given_back_brings_its_mark_and_offer() {
            use afklink_core::config::GameMarkKind::{Closed, Failed};
            for (declined, newer) in [(true, false), (false, false), (true, true)] {
                let rig = two_game_rig(GameRule::None);
                let (first, second) = (id_at(&rig, 0), id_at(&rig, 1));
                assert!(lock(&rig.control.config).mark_game(&second, Closed, 5));
                rig.fake.declines.store(declined, Ordering::SeqCst);
                rig.fake.fails.store(!declined, Ordering::SeqCst);
                if newer {
                    let (control, first) = (rig.control.clone(), first.clone());
                    *lock(&rig.fake.at_prompt) = Some(Box::new(move || {
                        lock(&control.config).mark_game(&first, Failed, 9);
                    }));
                }
                assert_eq!(set_rule(&rig, 1, true).is_ok(), declined);
                assert_eq!(rules(&rig)[1], GameRule::None);
                let config = lock(&rig.control.config);
                let mark = config.game_mark().map(|m| (m.game.as_str(), m.at));
                let expected = if newer { (&*first, 9) } else { (&*second, 5) };
                assert_eq!(mark, Some(expected));
                let (_, game) = config.game_by_id(&second).unwrap();
                assert!(game.offers_launch());
            }
        }

        /// The game that stays launches and has no launch exe, so no setup can be made for it: the
        /// other one goes with no prompt, the record as it was.
        #[test]
        fn a_removal_beside_a_game_with_no_launch_exe_asks_nothing() {
            let rig = rig(
                Some(record_of(Some(HELPER_REVISION), GAME)),
                TaskSeen::Present { running: true },
                |c| {
                    c.set_game_helper(true);
                    let bare = GameBinding::new(r"D:\Games\Bare\Bare.bin", "BareWindow");
                    let id = c.add_game(bare).unwrap();
                    c.edit_game(&id, GameEdit::Rule(GameRule::Launch)).unwrap();
                },
            );
            assert_eq!(dto(&rig).mismatch, Some(Mismatch::Game));
            assert_eq!(remove(&rig, 0), Ok(()));
            assert!(rig.fake.setups().is_empty(), "no prompt");
            assert_eq!(rules(&rig), [GameRule::Launch]);
            assert_eq!(recorded(&rig), [GAME]);
        }

        /// The game that stays keeps the launch exe installed for it: the launcher learned since is
        /// not applied with a removal, only offered.
        #[test]
        fn a_removal_keeps_the_installed_launch_exe_of_a_game_that_stays() {
            let rig = both(GameRule::Launch);
            lock(&rig.control.config).set_game_launch_learned(Some(LEARNED.into()));
            assert_eq!(fit(&rig).mismatch, None);
            assert_eq!(remove(&rig, 1), Ok(()));
            assert_eq!(rig.fake.setups().len(), 1);
            let after = fit(&rig);
            let record = after.installed.record.expect("a record");
            assert_eq!(record.games[0].launch.as_deref(), Some(GAME));
            assert_eq!(after.mismatch, None);
            assert_eq!(after.found.as_deref(), Some(LEARNED), "still offered");
        }

        /// Nothing installed (the permission not given yet): the removal asks nothing, and the main
        /// view still asks for the setup.
        #[test]
        fn a_removal_before_the_permission_asks_nothing() {
            let rig = two_game_rig(GameRule::Launch);
            std::fs::remove_file(rig.fake.dir.join(RECORD_FILE)).unwrap();
            *lock(&rig.fake.task) = TaskSeen::Absent;
            let helper = rig.helper.clone();
            within("a read", LIMIT, move || helper.refresh("a test's removal"));
            assert_eq!(fit(&rig).mismatch, Some(Mismatch::NotInstalled));
            assert_eq!(remove(&rig, 1), Ok(()));
            assert!(rig.fake.setups().is_empty(), "no prompt");
            assert_eq!(rules(&rig), [GameRule::Launch]);
            assert!(permission(&rig));
        }

        /// The prompt for the games that stay declined, or its setup failed: the saved list, the
        /// record and the signal exactly as before, and the window is told which it was.
        #[test]
        fn a_removal_not_confirmed_or_failed_leaves_list_and_record() {
            for (declined, code) in [(true, "remove_declined"), (false, "remove_failed")] {
                let rig = both(GameRule::Launch);
                let helper = rig.helper.clone();
                within("evaluate", LIMIT, move || helper.evaluate("a test's start"));
                let record = || std::fs::read(rig.fake.dir.join(RECORD_FILE)).unwrap();
                let before = (config_bytes(&rig), record(), signal(&rig));
                rig.fake.declines.store(declined, Ordering::SeqCst);
                rig.fake.fails.store(!declined, Ordering::SeqCst);
                assert_eq!(remove(&rig, 0), Err(code.to_string()));
                assert_eq!(rig.fake.setups().len(), 1);
                assert_eq!(rules(&rig), [GameRule::Launch; 2]);
                assert_eq!((config_bytes(&rig), record(), signal(&rig)), before);
                assert_eq!(fit(&rig).mismatch, None, "both games work on");
            }
        }

        /// The app gone between the two steps: the record without the game, the list still with it.
        /// The setup is asked for, on the main view too, and nothing is launched — neither the game
        /// being removed nor the other; the next removal needs no prompt.
        #[test]
        fn a_removal_cut_between_its_steps_launches_nothing_and_says_so() {
            let rig = both(GameRule::Launch);
            install(&rig, &[(OTHER, "OtherWindow", Some(OTHER))]);
            let after = fit(&rig);
            assert_eq!(after.mismatch, Some(Mismatch::Game));
            assert!(rig.helper.permission_due());
            let signal = decide(&a_session(), true, true, after.mismatch);
            assert!(signal.is_err(), "the signal is off with a live session");
            assert!(!launchable(&after, 0) && !launchable(&after, 1));
            assert!(launch_wanted(signal.is_ok(), &after, &[0, 1]).is_empty());
            assert_eq!(remove(&rig, 0), Ok(()));
            assert!(rig.fake.setups().is_empty(), "no prompt");
            assert_eq!(fit(&rig).mismatch, None);
            assert!(!rig.helper.permission_due());
        }

        /// The rule of the game at `position` made «Открывать лаунчер», Steam's window its launcher.
        fn with_launcher(c: &mut Config, position: usize) {
            let GamesRead::List(list) = c.games() else {
                unreachable!("a test's list is readable");
            };
            let id = list[position].id().to_string();
            c.set_launcher(
                &id,
                Some(LauncherBinding {
                    exe: WEBHELPER.into(),
                    class: "SDL_app".into(),
                    title: TITLE.into(),
                    program: STEAM.into(),
                }),
            )
            .unwrap();
            c.edit_game(&id, GameEdit::Rule(GameRule::Launcher))
                .unwrap();
        }

        /// [`GAME`] with a launcher over an installed helper, the only game.
        fn one_with_launcher() -> Rig {
            rig(
                Some(record_of(Some(HELPER_REVISION), GAME)),
                TaskSeen::Present { running: true },
                |c| with_launcher(c, 0),
            )
        }

        /// The launching game removed while the other, with a launcher, stays, both installed: the
        /// same one prompt, and the launcher stays in the record.
        #[test]
        fn a_removal_beside_a_launcher_game_keeps_the_launcher() {
            let rig = two_game_rig(GameRule::None);
            with_launcher(&mut lock(&rig.control.config), 1);
            let helper = rig.helper.clone();
            let installed = within("the setup", LIMIT, move || {
                helper.update_with(None, Ask::Update, true)
            });
            assert_eq!(installed, Ok(()));
            assert_eq!(rig.fake.setups().len(), 1, "both set up");
            assert_eq!(fit(&rig).mismatch, None);

            assert_eq!(remove(&rig, 0), Ok(()));
            assert_eq!(rules(&rig), [GameRule::Launcher]);
            assert_eq!(rig.fake.setups().len(), 2, "one prompt");
            let after = fit(&rig);
            assert_eq!(after.mismatch, None);
            assert!(launchable(&after, 0), "the launcher opens");
        }

        /// The only game, with a launcher, removed: the helper goes with it.
        #[test]
        fn removing_the_only_launcher_game_removes_the_helper() {
            let rig = one_with_launcher();
            assert_eq!(remove(&rig, 0), Ok(()));
            let setups = rig.fake.setups();
            assert_eq!(setups.len(), 1, "{setups:?}");
            assert_eq!(setups[0][1..], ["remove", SID], "{setups:?}");
            assert!(rules(&rig).is_empty(), "the game is gone");
            assert!(!dto(&rig).installed, "the helper is gone");
        }

        /// Nothing installed: the last launching game is removed with no prompt.
        #[test]
        fn a_removal_with_nothing_installed_asks_nothing() {
            let rig = rig(None, TaskSeen::Absent, |c| {
                c.set_game_helper(true);
            });
            assert_eq!(remove(&rig, 0), Ok(()));
            assert!(rig.fake.setups().is_empty(), "no prompt");
            assert!(rules(&rig).is_empty());
        }

        /// A helper left installed with no game launching goes with the next removal of any game.
        #[test]
        fn an_orphaned_helper_goes_with_the_next_removal() {
            let rig = orphan(&[OTHER]);
            assert_eq!(remove(&rig, 1), Ok(()));
            let setups = rig.fake.setups();
            assert_eq!(setups.len(), 1, "{setups:?}");
            assert_eq!(setups[0][1..], ["remove", SID], "{setups:?}");
            assert_eq!(rules(&rig), [GameRule::None]);
            assert!(!dto(&rig).installed);
        }

        /// The orphan's prompt declined: a game that does not launch is removed still, the helper
        /// stays installed, and the next removal asks again.
        #[test]
        fn a_declined_orphan_prompt_removes_a_game_that_does_not_launch() {
            let rig = orphan(&[OTHER, r"D:\Games\Third\Third.exe"]);
            rig.fake.declines.store(true, Ordering::SeqCst);
            assert_eq!(remove(&rig, 2), Ok(()));
            assert_eq!(rig.fake.setups().len(), 1);
            assert_eq!(rules(&rig).len(), 2, "the game is gone");
            assert!(dto(&rig).installed, "the helper stays");
            assert_eq!(remove(&rig, 1), Ok(()));
            let setups = rig.fake.setups();
            assert_eq!(setups.len(), 2, "asked again: {setups:?}");
            assert_eq!(setups[1][1..], ["remove", SID], "{setups:?}");
            assert_eq!(rules(&rig).len(), 1);
        }

        /// An id not in the list: refused, no prompt, nothing changed.
        #[test]
        fn a_removal_of_an_unknown_game_is_refused_with_no_prompt() {
            let rig = orphan(&[]);
            let before = config_bytes(&rig);
            let (control, helper) = (rig.control.clone(), rig.helper.clone());
            let answer = within("remove", LIMIT, move || {
                game_only::edit_in(&control, &helper, true, "nope", GameEdit::Remove, None)
                    .map(|_| ())
            });
            assert_eq!(answer, Err("refused".to_string()));
            assert!(rig.fake.setups().is_empty(), "no prompt");
            assert_eq!(config_bytes(&rig), before);
        }

        /// While places are not served the list's removal is refused before any prompt, even with
        /// an orphaned helper installed.
        #[test]
        fn a_removal_without_places_is_refused_with_no_prompt() {
            let rig = orphan(&[OTHER]);
            let before = config_bytes(&rig);
            let (control, helper, id) = (rig.control.clone(), rig.helper.clone(), id_at(&rig, 1));
            let answer = within("remove", LIMIT, move || {
                game_only::edit_in(&control, &helper, false, &id, GameEdit::Remove, None)
                    .map(|_| ())
            });
            assert_eq!(answer, Err("refused".to_string()));
            assert!(rig.fake.setups().is_empty(), "no prompt");
            assert_eq!(config_bytes(&rig), before);
        }

        /// The only launching game removed while others that do not launch stay: the helper goes,
        /// the others stay listed.
        #[test]
        fn the_only_launching_game_removed_beside_others_removes_the_helper() {
            let rig = two_game_rig(GameRule::None);
            assert_eq!(remove(&rig, 0), Ok(()));
            let setups = rig.fake.setups();
            assert_eq!(setups.len(), 1, "{setups:?}");
            assert_eq!(setups[0][1..], ["remove", SID], "{setups:?}");
            assert_eq!(rules(&rig), [GameRule::None], "the other game stays");
            assert!(!dto(&rig).installed);
        }

        /// The switch of the last launching game off (`turn_off`, through the shared removal):
        /// exactly one `remove <SID>`; declined, the rule stays off and the helper installed;
        /// nothing installed, no prompt.
        #[test]
        fn turning_the_last_launching_game_off_removes_the_helper() {
            let off = one_launching();
            assert_eq!(set_rule(&off, 0, false), Ok(()));
            let setups = off.fake.setups();
            assert_eq!(setups.len(), 1, "{setups:?}");
            assert_eq!(setups[0][1..], ["remove", SID], "{setups:?}");
            assert_eq!(rules(&off), [GameRule::None]);
            assert!(!dto(&off).installed);

            let declined = one_launching();
            declined.fake.declines.store(true, Ordering::SeqCst);
            assert_eq!(set_rule(&declined, 0, false), Ok(()));
            assert_eq!(declined.fake.setups().len(), 1, "the prompt was asked for");
            assert_eq!(rules(&declined), [GameRule::None], "the rule stays off");
            assert!(dto(&declined).installed, "the helper stays");

            let bare = rig(None, TaskSeen::Absent, |c| {
                c.set_game_helper(true);
            });
            assert_eq!(set_rule(&bare, 0, false), Ok(()));
            assert!(bare.fake.setups().is_empty(), "no prompt");
            assert_eq!(rules(&bare), [GameRule::None]);
        }

        /// A launcher pick the record would refuse — its program not an `.exe` — is refused before
        /// anything is saved: the list keeps no launcher and its rule, and no setup is asked for.
        #[test]
        fn a_pick_the_record_refuses_never_reaches_the_config() {
            let rig = rig(None, TaskSeen::Absent, |_| {});
            let (id, before) = (first_id(&rig), rules(&rig));
            let picked = PickedWindow {
                pid: 7,
                exe_path: r"D:\Games\Test\Updater.bin".into(),
                class: "UpdaterWindow".into(),
                title: "Updater".into(),
            };
            let (helper, game) = (rig.helper.clone(), id.clone());
            let refused = within("pick_launcher", LIMIT, move || {
                helper.pick_launcher(&game, &picked, None, false, None)
            });
            assert_eq!(refused, Err(Failure::Failed.code()));
            let config = lock(&rig.control.config);
            let (_, game) = config.game_by_id(&id).unwrap();
            assert!(game.launcher_binding().is_none());
            drop(config);
            assert_eq!(rules(&rig), before);
            assert!(rig.fake.setups().is_empty());
        }

        /// `f` on a thread of its own, waited for at most `limit`: a lock that never comes fails the
        /// test instead of hanging the run (the thread stays blocked until the test binary exits).
        fn within<T: Send + 'static>(
            what: &str,
            limit: Duration,
            f: impl FnOnce() -> T + Send + 'static,
        ) -> T {
            let (tx, rx) = mpsc::channel();
            std::thread::Builder::new()
                .name(format!("game helper test: {what}"))
                .spawn(move || {
                    let _ = tx.send(f());
                })
                .unwrap();
            let got = rx.recv_timeout(limit);
            assert!(
                !matches!(got, Err(RecvTimeoutError::Timeout)),
                "{what} did not finish in {} s: it waits for a lock its own thread, or another, \
                 holds",
                limit.as_secs()
            );
            got.expect("the call panicked on its thread")
        }

        fn dto(rig: &Rig) -> HelperDto {
            let helper = rig.helper.clone();
            within("dto", LIMIT, move || helper.dto())
        }

        /// The switch on over an installation that matches — this build's, the same launch exe:
        /// no prompt, its stopped task started, and the call returns. «Обновить» and «Заменить»
        /// there (nothing to update, nothing to apply) are the same.
        #[test]
        fn turning_on_over_a_matching_installation_returns_without_a_prompt() {
            let rig = rig(
                Some(record_of(Some(HELPER_REVISION), GAME)),
                TaskSeen::Present { running: false },
                |c| {
                    c.set_game_helper(false);
                },
            );
            let helper = rig.helper.clone();
            assert_eq!(
                within("set_rule(game 1, on)", LIMIT, move || helper.set_rule(
                    None,
                    GameRule::Launch,
                    None
                )),
                Ok(())
            );
            assert!(
                rig.fake.setups().is_empty(),
                "no prompt over a matching installation"
            );
            assert_eq!(
                rig.fake.runs.load(Ordering::SeqCst),
                1,
                "its stopped task started"
            );
            assert!(lock(&rig.control.config).game_helper());
            let shown = dto(&rig);
            assert!(
                shown.enabled && shown.installed && !shown.outdated,
                "{shown:?}"
            );
            assert_eq!((shown.mismatch, shown.found_launch), (None, None));
            for ask in [Ask::Update, Ask::ApplyFound] {
                let helper = rig.helper.clone();
                assert_eq!(
                    within("update", LIMIT, move || helper.update(None, ask)),
                    Ok(()),
                    "{ask:?}"
                );
            }
            assert!(
                rig.fake.setups().is_empty(),
                "nothing to update, nothing to apply"
            );
        }

        /// Another release's helper of this build's revision — its exe, and so its hash, differs —
        /// is not outdated: Settings and the main view ask nothing, and «Обновить» pressed all the
        /// same runs no setup.
        #[test]
        fn the_same_revision_from_another_release_asks_nothing() {
            let rig = rig(
                Some(Record {
                    helper_sha256: "cd".repeat(32),
                    ..record_of(Some(HELPER_REVISION), GAME)
                }),
                TaskSeen::Present { running: true },
                |c| {
                    c.set_game_helper(true);
                },
            );
            let shown = dto(&rig);
            assert!(shown.installed && !shown.outdated, "{shown:?}");
            assert_eq!(shown.mismatch, None);
            assert!(!rig.helper.update_due());
            let helper = rig.helper.clone();
            assert_eq!(
                within("«Обновить»", LIMIT, move || helper
                    .update(None, Ask::Update)),
                Ok(())
            );
            assert!(rig.fake.setups().is_empty(), "nothing to update");
        }

        /// An outdated helper with the helper off: Settings shows no line for it, and the main view
        /// none either.
        #[test]
        fn an_outdated_helper_turned_off_asks_nothing() {
            let rig = rig(
                Some(record_of(older(), GAME)),
                TaskSeen::Present { running: true },
                |c| {
                    c.set_game_helper(false);
                },
            );
            assert!(dto(&rig).outdated);
            assert!(!rig.helper.update_due());
        }

        /// An outdated helper whose installation does not match either — another game chosen
        /// since, or its task gone — is not asked to update: Settings shows «Нужно разрешение» →
        /// «Разрешить» (which installs this build's anyway), and the main view no line.
        #[test]
        fn an_outdated_helper_that_does_not_match_asks_nothing() {
            let other_game = rig(
                Some(record_of(older(), GAME)),
                TaskSeen::Present { running: true },
                |c| {
                    c.set_game_helper(true);
                    c.set_game(Some(GameBinding::new(
                        r"D:\Games\Other\other.exe",
                        "OtherWindow",
                    )));
                },
            );
            let shown = dto(&other_game);
            assert_eq!(shown.mismatch, Some(Mismatch::Game), "{shown:?}");
            assert!(!other_game.helper.update_due());
            let no_task = rig(Some(record_of(older(), GAME)), TaskSeen::Absent, |c| {
                c.set_game_helper(true);
            });
            let shown = dto(&no_task);
            assert_eq!(shown.mismatch, Some(Mismatch::NotInstalled), "{shown:?}");
            assert!(!no_task.helper.update_due());
        }

        /// «Нужно обновление» → «Обновить»: an outdated helper, its record matching, is replaced
        /// by this build's through the setup — by `update`, and by `turn_on` asked to. The main
        /// view's line is there before and gone after.
        #[test]
        fn an_outdated_helper_is_replaced_through_the_setup() {
            for by_update in [true, false] {
                // The task's description goes in the window's language: the setting's.
                let lang = if by_update { "ru" } else { "en" };
                let rig = rig(
                    Some(record_of(older(), GAME)),
                    TaskSeen::Present { running: true },
                    |c| {
                        c.set_game_helper(true);
                        c.lang = lang.into();
                    },
                );
                let shown = dto(&rig);
                assert!(shown.outdated && shown.mismatch.is_none(), "{shown:?}");
                assert!(rig.helper.update_due(), "the main view asks for it");
                let helper = rig.helper.clone();
                let first = first_id(&rig);
                let done = within("update", LIMIT, move || {
                    if by_update {
                        helper.update(None, Ask::Update)
                    } else {
                        helper
                            .turn_on(Some(&first), GameRule::Launch, None, Ask::Update)
                            .map(|_| ())
                    }
                });
                assert_eq!(done, Ok(()), "by update: {by_update}");
                let setups = rig.fake.setups();
                assert_eq!(setups.len(), 1, "{setups:?}");
                assert_eq!(setups[0][..2], [setup::SETUP_ARG, "install"]);
                assert_eq!(setups[0][7], GAME);
                assert_eq!(setups[0][3], lang);
                let shown = dto(&rig);
                assert!(shown.installed && !shown.outdated, "{shown:?}");
                assert_eq!(shown.mismatch, None);
                assert!(!rig.helper.update_due(), "the main view's line is gone");
            }
        }

        /// «Найден другой файл запуска» → «Заменить»: the launcher learned is installed through the
        /// setup in place of the launch exe the record names — this build's helper with it, when
        /// an outdated one was there.
        #[test]
        fn a_learned_launcher_is_applied_through_the_setup() {
            for revision in [Some(HELPER_REVISION), older()] {
                let rig = rig(
                    Some(record_of(revision, GAME)),
                    TaskSeen::Present { running: true },
                    |c| {
                        c.set_game_helper(true);
                        c.set_game_launch_learned(Some(LEARNED.into()));
                    },
                );
                let shown = dto(&rig);
                assert_eq!(shown.found_launch.as_deref(), Some(LEARNED));
                assert_eq!(
                    (shown.mismatch, shown.outdated),
                    (None, revision != Some(HELPER_REVISION))
                );
                let helper = rig.helper.clone();
                assert_eq!(
                    within("«Заменить»", LIMIT, move || helper
                        .update(None, Ask::ApplyFound)),
                    Ok(())
                );
                let setups = rig.fake.setups();
                assert_eq!(setups.len(), 1, "{setups:?}");
                assert_eq!(setups[0][1], "install");
                assert_eq!(setups[0][7], LEARNED, "the learned launcher installed");
                let shown = dto(&rig);
                assert!(!shown.outdated, "this build's helper with it: {shown:?}");
                assert_eq!((shown.mismatch, shown.found_launch), (None, None));
            }
        }

        /// «Обновить» installs this build's helper with the launch exe the record
        /// names, the learned launcher not applied with it; Settings offers that one after, and
        /// «Заменить» then installs it. Nothing the owner chose or the app learned is changed.
        #[test]
        fn the_update_keeps_the_installed_launch_exe_and_the_found_one_is_offered_after() {
            let rig = rig(
                Some(record_of(older(), GAME)),
                TaskSeen::Present { running: true },
                |c| {
                    c.set_game_helper(true);
                    c.set_game_launch_learned(Some(LEARNED.into()));
                },
            );
            let shown = dto(&rig);
            assert!(shown.outdated && shown.mismatch.is_none(), "{shown:?}");
            assert_eq!(shown.found_launch.as_deref(), Some(LEARNED));
            let helper = rig.helper.clone();
            assert_eq!(
                within("«Обновить»", LIMIT, move || helper
                    .update(None, Ask::Update)),
                Ok(())
            );
            let setups = rig.fake.setups();
            assert_eq!(setups.len(), 1, "{setups:?}");
            assert_eq!(setups[0][1], "install");
            assert_eq!(
                setups[0][7], GAME,
                "the installed launch exe kept, not the learned one"
            );
            let shown = dto(&rig);
            assert!(!shown.outdated && shown.enabled, "{shown:?}");
            assert_eq!(shown.mismatch, None);
            assert_eq!(
                shown.found_launch.as_deref(),
                Some(LEARNED),
                "the learned launcher offered after the update"
            );
            {
                let config = lock(&rig.control.config);
                assert_eq!(config.game_launch_exe(), None);
                assert_eq!(config.game_launch_learned(), Some(LEARNED));
            }
            // «Обновить» again: this build's is there, nothing to update.
            let helper = rig.helper.clone();
            assert_eq!(
                within("«Обновить» again", LIMIT, move || helper
                    .update(None, Ask::Update)),
                Ok(())
            );
            assert_eq!(rig.fake.setups().len(), 1);
            // Then «Заменить».
            let helper = rig.helper.clone();
            assert_eq!(
                within("«Заменить»", LIMIT, move || helper
                    .update(None, Ask::ApplyFound)),
                Ok(())
            );
            let setups = rig.fake.setups();
            assert_eq!(setups.len(), 2, "{setups:?}");
            assert_eq!(setups[1][7], LEARNED);
            let shown = dto(&rig);
            assert_eq!((shown.mismatch, shown.found_launch), (None, None));
        }

        /// «Обновить» or «Заменить» pressed as the record went (removed, or one this app cannot
        /// read): there is no installed launch exe to keep — each is «Разрешить», the helper as the
        /// settings want it (here the learned launcher).
        #[test]
        fn with_no_record_to_read_either_button_sets_the_helper_up_as_the_settings_want() {
            for ask in [Ask::Update, Ask::ApplyFound] {
                for unreadable in [false, true] {
                    let rig = rig(None, TaskSeen::Present { running: true }, |c| {
                        c.set_game_helper(true);
                        c.set_game_launch_learned(Some(LEARNED.into()));
                    });
                    if unreadable {
                        std::fs::write(rig.base.join("install").join(RECORD_FILE), b"{ half")
                            .unwrap();
                    }
                    let helper = rig.helper.clone();
                    assert_eq!(
                        within("update", LIMIT, move || helper.update(None, ask)),
                        Ok(()),
                        "{ask:?}, unreadable: {unreadable}"
                    );
                    let setups = rig.fake.setups();
                    assert_eq!(
                        setups.len(),
                        1,
                        "{ask:?}, unreadable: {unreadable}: {setups:?}"
                    );
                    assert_eq!(setups[0][7], LEARNED, "{ask:?}, unreadable: {unreadable}");
                    let shown = dto(&rig);
                    assert!(shown.installed && !shown.outdated, "{shown:?}");
                    assert_eq!((shown.mismatch, shown.found_launch), (None, None));
                }
            }
        }

        /// The watch thread, Settings and changes, all at once, over and over: none waits for
        /// another for good — the locks are taken in one order (`Shared`).
        #[test]
        fn the_watch_settings_and_changes_at_once_never_wait_on_each_other() {
            const ROUNDS: u64 = 40;
            let rig = rig(
                Some(record_of(older(), GAME)),
                TaskSeen::Present { running: false },
                |c| {
                    c.set_game_helper(true);
                    c.game_only = true;
                },
            );
            let (watch, settings, change) =
                (rig.helper.clone(), rig.helper.clone(), rig.helper.clone());
            let control = rig.control.clone();
            within(
                "the watch, Settings and changes at once",
                3 * LIMIT,
                move || {
                    let start = Instant::now();
                    let threads = [
                        std::thread::spawn(move || {
                            for round in 0..ROUNDS {
                                watch.reread_record();
                                watch.reread_state();
                                // Far enough on that each look may start the task again.
                                watch.revive(start + Duration::from_secs(3600 * (round + 1)));
                                watch.mirror();
                                let launcher = if round % 2 == 0 {
                                    LEARNED
                                } else {
                                    r"D:\Games\Test\Other.exe"
                                };
                                watch.learned(GAME, launcher, 1, 2);
                                watch.evaluate("");
                            }
                        }),
                        std::thread::spawn(move || {
                            for round in 0..ROUNDS {
                                settings.refresh_unless_changing("a test's Settings");
                                let _ = game_only::dto(&control, &settings);
                                control.set_game_only(round % 2 == 0);
                                settings.evaluate("a test's game-only switch");
                            }
                        }),
                        std::thread::spawn(move || {
                            for round in 0..ROUNDS {
                                let _ = match round % 4 {
                                    0 => change.update(None, Ask::Update),
                                    1 => change.update(None, Ask::ApplyFound),
                                    2 => change.set_rule(None, GameRule::None, None),
                                    _ => change.set_rule(None, GameRule::Launch, None),
                                };
                            }
                        }),
                    ];
                    for thread in threads {
                        thread.join().unwrap();
                    }
                },
            );
            let setups = rig.fake.setups();
            assert!(
                setups.iter().any(|a| a[1] == "install") && setups.iter().any(|a| a[1] == "remove"),
                "the changes went through the setup both ways: {setups:?}"
            );
        }
    }
}
