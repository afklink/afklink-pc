//! The elevated setup: this exe started again through Windows' elevation prompt with
//! [`SETUP_ARG`] as its first argument (`system::elevate`), never by anything else. It runs before
//! the app's log, config, Tauri or network (`super::early`): first it limits where Windows looks
//! for DLLs it loads by name to System32 (its static imports are limited the same way by the
//! linker, `build.rs`); then it takes everything — the action, the owner's SID, the language of the
//! task's description, each game's window exe and class, windows, launch exe and launcher — from
//! its arguments and checks them itself with the record's own rules, reads each game's program's
//! and each launcher's program's manifest for its run level (the task runs at the highest of
//! them), writes only into the
//! install directory (`Program Files\AFKLink\GameHelper\<SID>`) and the task, starts the task, logs
//! every step to `setup.log` there (never to the helper's `helper.log`, which a running helper may
//! be rotating), and exits with a code per kind of failure ([`Exit`]).
//!
//! A failed install removes what it put there in the same process: one prompt, never a second one
//! to clean up.

use std::ffi::OsString;

use afklink_game_helper::{
    check_games, default_launch_exe, same_path, sort_games, valid_sid, GameEntry, LauncherEntry,
    RunLevel,
};
use afklink_i18n::Locale;

/// The first argument that makes this exe the setup; anywhere else it is an ordinary start.
pub(crate) const SETUP_ARG: &str = "--game-helper-setup";
/// A game's launch argument when the helper starts nothing for it, and its launcher's three when
/// it has none.
const NO_LAUNCH: &str = "-";
/// A game's arguments: window exe, class, windows, launch exe, launcher's program, window exe,
/// class.
const GAME_ARGS: usize = 7;

/// One game as the setup is asked to put it in the record: the settings' projection of a game of
/// the list. Its level is the setup's to read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Game {
    pub(crate) window_exe: String,
    pub(crate) window_class: String,
    pub(crate) slots: u32,
    /// What the helper starts for it: only when its rule is «Запускать игру».
    pub(crate) launch: Option<String>,
    /// Its launcher: only when its rule is «Открывать лаунчер» (then no `launch`).
    pub(crate) launcher: Option<Launcher>,
}

/// A game's launcher as the setup is asked to put it in the record: the program the helper starts,
/// and what makes a window the launcher's. Its level is the setup's to read, from the program.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Launcher {
    pub(crate) program: String,
    pub(crate) window_exe: String,
    pub(crate) window_class: String,
}

/// The levels read for one game: its own ([`Game::programs`]), and its launcher's program's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Levels {
    pub(crate) game: (RunLevel, String),
    pub(crate) launcher: Option<(RunLevel, String)>,
}

impl Game {
    /// The programs whose manifests and layers give the game's level, the higher of them: what
    /// the helper starts; with nothing started, the window's own exe and what would be started
    /// (the exe guessed beside it) — an administrator game runs the task as administrator even
    /// when the helper starts nothing for it, or its window could not be brought forward.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn programs(&self) -> Vec<String> {
        match &self.launch {
            Some(launch) => vec![launch.clone()],
            None => std::iter::once(self.window_exe.clone())
                .chain(
                    default_launch_exe(&self.window_exe, |p| p.is_file())
                        .filter(|guess| !same_path(guess, &self.window_exe)),
                )
                .collect(),
        }
    }
}

impl Game {
    /// Every file the setup looks for before it installs anything.
    pub(crate) fn files(&self) -> impl Iterator<Item = &String> {
        let launcher = self.launcher.iter();
        std::iter::once(&self.window_exe)
            .chain(&self.launch)
            .chain(launcher.flat_map(|l| [&l.program, &l.window_exe]))
    }
}

impl From<&GameEntry> for Game {
    /// A game as an installed record has it: what «Обновить» installs again.
    fn from(entry: &GameEntry) -> Self {
        Self {
            window_exe: entry.window_exe.clone(),
            window_class: entry.window_class.clone(),
            slots: entry.slots,
            launch: entry.launch.clone(),
            launcher: entry.launcher.as_ref().map(|l| Launcher {
                program: l.program.clone(),
                window_exe: l.window_exe.clone(),
                window_class: l.window_class.clone(),
            }),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Install {
    pub(crate) sid: String,
    /// The language of the task's description in Task Scheduler (`task.gameHelper.native`): the
    /// window's when the owner asked for the setup; `ru` or `en` exactly.
    pub(crate) locale: Locale,
    /// In the settings' order; the record keeps its own ([`Install::entries`]).
    pub(crate) games: Vec<Game>,
}

impl Install {
    /// The record's games at `levels` (one per game, in [`Install::games`]' order), in the
    /// record's order — or why the record would be refused (the helper crate's own check).
    pub(crate) fn entries(&self, levels: Vec<Levels>) -> Result<Vec<GameEntry>, String> {
        let mut entries = self
            .games
            .iter()
            .zip(levels)
            .map(|(g, levels)| {
                let launcher = match (&g.launcher, levels.launcher) {
                    (None, _) => None,
                    (Some(l), Some((run_level, run_level_why))) => Some(LauncherEntry {
                        program: l.program.clone(),
                        window_exe: l.window_exe.clone(),
                        window_class: l.window_class.clone(),
                        run_level,
                        run_level_why,
                    }),
                    (Some(_), None) => return Err("a launcher's level was not read".to_string()),
                };
                let (run_level, run_level_why) = levels.game;
                Ok(GameEntry {
                    window_exe: g.window_exe.clone(),
                    window_class: g.window_class.clone(),
                    slots: g.slots,
                    run_level,
                    run_level_why,
                    launch: g.launch.clone(),
                    launcher,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        sort_games(&mut entries);
        check_games(&entries)?;
        Ok(entries)
    }

    /// Every game's levels, and every launcher's, `level` with `why`: a stand-in for the levels
    /// read.
    pub(crate) fn uniform(&self, level: RunLevel, why: &str) -> Vec<Levels> {
        self.games
            .iter()
            .map(|g| Levels {
                game: (level, why.to_string()),
                launcher: g.launcher.as_ref().map(|_| (level, why.to_string())),
            })
            .collect()
    }
}

/// The record `games` would make, checked by the helper crate's own rules — the one check of them:
/// before a launcher pick is saved, before Windows' prompt, and the setup's first step. The owner's
/// SID and the task's language play no part in it.
pub(crate) fn check(games: &[Game]) -> Result<(), String> {
    let install = Install {
        sid: String::new(),
        locale: Locale::En,
        games: games.to_vec(),
    };
    install
        .entries(install.uniform(RunLevel::Lua, ""))
        .map(|_| ())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    /// Install (or re-install over) the helper for this game and launch exe, and start it.
    Install(Install),
    /// Stop and remove the task and the files; the log stays.
    Remove { sid: String },
}

impl Action {
    pub(crate) fn sid(&self) -> &str {
        match self {
            Self::Install(install) => &install.sid,
            Self::Remove { sid } => sid,
        }
    }

    /// The setup's command line after the exe, one argument each.
    pub(crate) fn args(&self) -> Vec<String> {
        match self {
            Self::Install(i) => {
                let mut args = vec![
                    SETUP_ARG.into(),
                    "install".into(),
                    i.sid.clone(),
                    i.locale.tag().into(),
                ];
                for g in &i.games {
                    let launcher = g.launcher.as_ref().map_or_else(
                        || [NO_LAUNCH.into(), NO_LAUNCH.into(), NO_LAUNCH.into()],
                        |l| {
                            [
                                l.program.clone(),
                                l.window_exe.clone(),
                                l.window_class.clone(),
                            ]
                        },
                    );
                    args.extend([
                        g.window_exe.clone(),
                        g.window_class.clone(),
                        g.slots.to_string(),
                        g.launch.clone().unwrap_or_else(|| NO_LAUNCH.into()),
                    ]);
                    args.extend(launcher);
                }
                args
            }
            Self::Remove { sid } => vec![SETUP_ARG.into(), "remove".into(), sid.clone()],
        }
    }

    /// For the logs.
    pub(crate) fn describe(&self) -> String {
        match self {
            Self::Install(i) => format!(
                "install: {}; owner {}, the task described in {}",
                i.games
                    .iter()
                    .map(|g| format!(
                        "game window {} with class {}, {} window(s), launch {}{}",
                        g.window_exe,
                        g.window_class,
                        g.slots,
                        g.launch.as_deref().unwrap_or(NO_LAUNCH),
                        // Its window's exe and class are not said: the program only, as a launch
                        // exe is.
                        g.launcher
                            .as_ref()
                            .map_or(String::new(), |l| format!(", launcher {}", l.program))
                    ))
                    .collect::<Vec<_>>()
                    .join("; "),
                i.sid,
                i.locale.tag()
            ),
            Self::Remove { sid } => format!("remove, owner {sid}"),
        }
    }
}

/// `Some` when this process is the setup — [`SETUP_ARG`] as the first argument; `None`
/// otherwise, whatever the other arguments hold.
pub(crate) fn parse(args: &[OsString]) -> Option<Result<Action, String>> {
    if args.first()? != SETUP_ARG {
        return None;
    }
    Some(parse_action(&args[1..]))
}

fn parse_action(rest: &[OsString]) -> Result<Action, String> {
    let text = rest
        .iter()
        .map(|a| a.to_str().ok_or("an argument is not Unicode"))
        .collect::<Result<Vec<_>, _>>()?;
    match text.as_slice() {
        ["install", sid, lang, games @ ..] if !games.is_empty() && games.len() % GAME_ARGS == 0 => {
            if !valid_sid(sid) {
                return Err("invalid owner SID".into());
            }
            let games = games
                .chunks(GAME_ARGS)
                .map(|g| {
                    let given = |a: &str| (a != NO_LAUNCH).then(|| a.to_string());
                    Ok(Game {
                        window_exe: g[0].to_string(),
                        window_class: g[1].to_string(),
                        slots: g[2].parse().map_err(|_| "a game's windows: not a number")?,
                        launch: given(g[3]),
                        launcher: match (given(g[4]), given(g[5]), given(g[6])) {
                            (None, None, None) => None,
                            // A part left out is no part: the record's check refuses it.
                            (program, exe, class) => Some(Launcher {
                                program: program.unwrap_or_default(),
                                window_exe: exe.unwrap_or_default(),
                                window_class: class.unwrap_or_default(),
                            }),
                        },
                    })
                })
                .collect::<Result<Vec<_>, String>>()?;
            let install = Install {
                sid: (*sid).to_string(),
                locale: description_locale(lang)?,
                games,
            };
            // The record these would make, checked before anything is touched.
            check(&install.games)?;
            Ok(Action::Install(install))
        }
        ["remove", sid] => {
            if !valid_sid(sid) {
                return Err("invalid owner SID".into());
            }
            Ok(Action::Remove {
                sid: (*sid).to_string(),
            })
        }
        _ => Err("unknown setup action, or the wrong number of arguments".into()),
    }
}

/// The description's language as [`Action::args`] writes it: `ru` or `en`, nothing else — not
/// `Locale::from_tag`, which takes anything (as English).
fn description_locale(tag: &str) -> Result<Locale, String> {
    [Locale::Ru, Locale::En]
        .into_iter()
        .find(|l| l.tag() == tag)
        .ok_or_else(|| "unknown language for the task's description".to_string())
}

/// The setup's exit code, by what went wrong; the app tells the owner «Файл не найден» for
/// [`Exit::NotFound`] and «Не удалось применить» for the rest, and logs the code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Exit {
    Done = 0,
    /// The arguments did not pass the checks.
    Arguments = 2,
    /// The launch exe or the game window's exe does not exist.
    NotFound = 3,
    /// Writing the exe, the record or the owner's directory failed.
    Files = 4,
    /// The launch exe could not be read as a program (its manifest).
    Program = 5,
    /// Task Scheduler refused (connect, remove the old task, register).
    Scheduler = 6,
    /// The task was registered but did not start.
    Start = 7,
    /// Removing the task or the files failed.
    Remove = 8,
    /// The install directory could not be found or made: no log either.
    Directory = 9,
    /// Windows did not limit the DLL search to System32 (`SetDefaultDllDirectories`): nothing is
    /// done elevated with a search path that includes the exe's own folder.
    DllSearch = 10,
}

impl Exit {
    pub(crate) fn code(self) -> i32 {
        self as i32
    }

    pub(crate) fn from_code(code: u32) -> Option<Self> {
        [
            Self::Done,
            Self::Arguments,
            Self::NotFound,
            Self::Files,
            Self::Program,
            Self::Scheduler,
            Self::Start,
            Self::Remove,
            Self::Directory,
            Self::DllSearch,
        ]
        .into_iter()
        .find(|e| e.code() as u32 == code)
    }

    pub(crate) fn meaning(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Arguments => "the arguments did not pass the checks",
            Self::NotFound => "the launch exe, the game's exe or its launcher's does not exist",
            Self::Files => "a file in the install directory could not be written",
            Self::Program => "the launch exe could not be read as a program",
            Self::Scheduler => "Task Scheduler refused",
            Self::Start => "the task was registered but did not start",
            Self::Remove => "the task or the files could not be removed",
            Self::Directory => "the install directory could not be found or made",
            Self::DllSearch => "the DLL search could not be limited to System32",
        }
    }
}

#[cfg(windows)]
pub(crate) use steps::run;

#[cfg(windows)]
mod steps {
    use std::path::Path;
    use std::time::{Duration, Instant, SystemTime};

    use afklink_game_helper::{
        manifest_execution_level, run_level_for, state_file, task_level, unix_ms, GameEntry,
        GamesRecord, HelperLog, Level, Log, RunLevel, EXE_NAME, GAMES_MAX, HELPER_REVISION,
        RECORD_FILE, RECORD_FORMAT_GAMES, TASK_PRIORITY, USER_DIR,
    };
    use afklink_i18n::NativeText;

    use super::{Action, Exit, Install, Levels};
    use crate::game_helper::system::{self, Scheduler};
    use crate::game_helper::{HELPER, HELPER_SHA256};

    /// How long a file the stopped helper still holds may take to let go.
    const UNLOCK_WAIT: Duration = Duration::from_secs(10);

    /// The setup's log: `setup.log` in the install directory, or nowhere when there is none yet
    /// (a removal of nothing). Its own file: a helper still running from the previous install
    /// keeps appending to (and rotating) `helper.log` until the task is stopped below.
    struct SetupLog(Option<HelperLog>);

    impl Log for SetupLog {
        fn line(&mut self, level: Level, message: &str) {
            if let Some(log) = self.0.as_mut() {
                log.line(level, message);
            }
        }
    }

    /// Called with the DLL search already limited to System32 (`super::super::early`).
    pub(crate) fn run(action: Action) -> Exit {
        let Ok(dir) = system::install_dir(action.sid()) else {
            return Exit::Directory;
        };
        let mut log = SetupLog(None);
        let exit = match &action {
            Action::Install(install) => {
                if std::fs::create_dir_all(&dir).is_err() {
                    return Exit::Directory;
                }
                log = SetupLog(Some(HelperLog::setup(&dir)));
                started(&mut log, &action);
                install_in(&dir, install, &mut log)
            }
            Action::Remove { sid } => {
                if dir.is_dir() {
                    log = SetupLog(Some(HelperLog::setup(&dir)));
                }
                started(&mut log, &action);
                remove_in(&dir, sid, &mut log)
            }
        };
        log.line(
            if exit == Exit::Done {
                Level::Info
            } else {
                Level::Error
            },
            &format!("exits with code {} ({})", exit.code(), exit.meaning()),
        );
        exit
    }

    fn started(log: &mut SetupLog, action: &Action) {
        log.line(
            Level::Info,
            &format!(
                "started elevated, DLLs from System32 only: {}; pid {}, app {} {}",
                action.describe(),
                std::process::id(),
                env!("CARGO_PKG_VERSION"),
                std::env::current_exe()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|e| format!("(exe path not read: {e})"))
            ),
        );
    }

    fn install_in(dir: &Path, install: &Install, log: &mut SetupLog) -> Exit {
        for game in &install.games {
            let launcher = game.launcher.as_ref();
            for (what, path) in [
                ("the launch exe", game.launch.as_ref()),
                ("the game window's exe", Some(&game.window_exe)),
                ("the launcher's program", launcher.map(|l| &l.program)),
                ("the launcher window's exe", launcher.map(|l| &l.window_exe)),
            ] {
                if let Some(path) = path.filter(|p| !Path::new(p).is_file()) {
                    log.line(Level::Error, &format!("{what} {path} does not exist"));
                    return Exit::NotFound;
                }
            }
        }
        let mut levels = Vec::new();
        for game in &install.games {
            let mut level = (RunLevel::Lua, Vec::new());
            for program in game.programs() {
                match level_of(&install.sid, &program, log) {
                    Ok((run_level, why)) => {
                        level.0 = task_level([level.0, run_level]);
                        level.1.push(format!("{program}: {why}"));
                    }
                    Err(exit) => return exit,
                }
            }
            // The launcher at its own program's level: started at it, whatever the game needs.
            let launcher = match &game.launcher {
                Some(l) => match level_of(&install.sid, &l.program, log) {
                    Ok(level) => Some(level),
                    Err(exit) => return exit,
                },
                None => None,
            };
            levels.push(Levels {
                game: (level.0, level.1.join("; ")),
                launcher,
            });
        }
        let entries = match install.entries(levels) {
            Ok(entries) => entries,
            Err(e) => {
                log.line(Level::Error, &format!("the record would not be valid: {e}"));
                return Exit::Arguments;
            }
        };
        let run_level = task_level(entries.iter().flat_map(GameEntry::levels));
        let scheduler = match Scheduler::connect() {
            Ok(s) => s,
            Err(e) => {
                log.line(Level::Error, &format!("Task Scheduler not reached: {e}"));
                return Exit::Scheduler;
            }
        };
        match system::remove_task(&scheduler, &install.sid) {
            Ok(true) => log.line(Level::Info, "the previous task stopped and removed"),
            Ok(false) => log.line(Level::Debug, "no previous task"),
            Err(e) => {
                log.line(Level::Error, &format!("the previous task not removed: {e}"));
                return Exit::Scheduler;
            }
        }
        if let Err(e) = clear_files(dir, log) {
            log.line(
                Level::Error,
                &format!("the previous files not removed: {e}"),
            );
            return Exit::Files;
        }
        let result = put(dir, install, entries, run_level, &scheduler, log);
        if let Err(exit) = result {
            log.line(
                Level::Warn,
                &format!(
                    "install failed ({}): removing what it put there",
                    exit.meaning()
                ),
            );
            match system::remove_task(&scheduler, &install.sid) {
                Ok(existed) => log.line(
                    Level::Info,
                    &format!(
                        "cleanup: task {}",
                        if existed { "removed" } else { "was not there" }
                    ),
                ),
                Err(e) => log.line(Level::Error, &format!("cleanup: task not removed: {e}")),
            }
            if let Err(e) = clear_files(dir, log) {
                log.line(Level::Error, &format!("cleanup: files not removed: {e}"));
            }
            return exit;
        }
        log.line(
            Level::Info,
            &format!(
                "installed and started: task {:?}, run level {} for {} game(s), helper revision \
                 {}, exe {}",
                system::task_name(&install.sid).to_string(),
                run_level.as_str(),
                install.games.len(),
                HELPER_REVISION,
                HELPER_SHA256
            ),
        );
        Exit::Done
    }

    /// The level `program` needs: its manifest's request and its compatibility layers.
    fn level_of(sid: &str, program: &str, log: &mut SetupLog) -> Result<(RunLevel, String), Exit> {
        let manifest = system::read_manifest(Path::new(program)).map_err(|e| {
            log.line(
                Level::Error,
                &format!("{program} is not a program Windows can read: {e}"),
            );
            Exit::Program
        })?;
        let level = match &manifest {
            Some(text) => manifest_execution_level(text),
            None => Ok(None),
        };
        let (layers, notes) = system::compat_layers(sid, program);
        for note in notes {
            log.line(Level::Debug, &format!("compatibility layers: {note}"));
        }
        let (run_level, why) =
            run_level_for(level.as_ref().copied().map_err(String::as_str), &layers);
        log.line(
            Level::Info,
            &format!(
                "run level {} for {program}: {why}{}",
                run_level.as_str(),
                if manifest.is_none() {
                    " (no manifest)"
                } else {
                    ""
                }
            ),
        );
        Ok((run_level, why))
    }

    /// `run_level`: the task's, the highest of `games`'.
    fn put(
        dir: &Path,
        install: &Install,
        games: Vec<GameEntry>,
        run_level: RunLevel,
        scheduler: &Scheduler,
        log: &mut SetupLog,
    ) -> Result<(), Exit> {
        let exe = dir.join(EXE_NAME);
        std::fs::write(&exe, HELPER).map_err(|e| {
            log.line(Level::Error, &format!("{} not written: {e}", exe.display()));
            Exit::Files
        })?;
        log.line(
            Level::Info,
            &format!("{} written ({} bytes)", exe.display(), HELPER.len()),
        );
        let record = GamesRecord {
            format: RECORD_FORMAT_GAMES,
            helper_sha256: HELPER_SHA256.to_string(),
            sid: install.sid.clone(),
            games,
            written_ms: unix_ms(SystemTime::now()),
            // What `register_task` below sets: the app reads it back to tell this setup's task
            // from an older one, left below normal.
            task_priority: Some(TASK_PRIORITY),
            // What the app compares with the revision it carries to tell whether to ask for this
            // setup again (`outdated_why`); the hash above only names the exe.
            helper_revision: Some(HELPER_REVISION),
        };
        record.validate().map_err(|e| {
            log.line(Level::Error, &format!("the record would not be valid: {e}"));
            Exit::Files
        })?;
        // Not serialized: no file at all, never an empty one.
        let json = record.to_json().map_err(|e| {
            log.line(Level::Error, &format!("{RECORD_FILE} not written: {e}"));
            Exit::Files
        })?;
        let tmp = dir.join(format!("{RECORD_FILE}.tmp"));
        std::fs::write(&tmp, json)
            .and_then(|()| std::fs::rename(&tmp, dir.join(RECORD_FILE)))
            .map_err(|e| {
                log.line(Level::Error, &format!("{RECORD_FILE} not written: {e}"));
                Exit::Files
            })?;
        log.line(Level::Info, &format!("{RECORD_FILE} written"));
        if run_level == RunLevel::Lua {
            // A helper without rights cannot write into Program Files: its own subdirectory, the
            // owner's to write — and never written by anything elevated.
            system::create_user_dir(&dir.join(USER_DIR), &install.sid).map_err(|e| {
                log.line(Level::Error, &format!("{USER_DIR}\\ not made: {e}"));
                Exit::Files
            })?;
            log.line(
                Level::Info,
                &format!("{USER_DIR}\\ made: the helper runs without rights and writes there"),
            );
        }
        // What anyone checking what starts at logon reads in Task Scheduler: one sentence in the
        // window's language when the owner asked for this setup.
        let description = NativeText::TaskGameHelper.t(install.locale);
        system::register_task(scheduler, &install.sid, dir, run_level, description).map_err(
            |e| {
                log.line(Level::Error, &format!("the task not registered: {e}"));
                Exit::Scheduler
            },
        )?;
        log.line(
            Level::Info,
            &format!(
                "the task registered: at the owner's logon, in their session, at priority \
                 {TASK_PRIORITY} (a normal-priority process, as from Explorer); described in {} \
                 ({}): {description}",
                install.locale.tag(),
                NativeText::TaskGameHelper.key()
            ),
        );
        system::run_task(scheduler, &install.sid).map_err(|e| {
            log.line(Level::Error, &format!("the task did not start: {e}"));
            Exit::Start
        })?;
        Ok(())
    }

    fn remove_in(dir: &Path, sid: &str, log: &mut SetupLog) -> Exit {
        let scheduler = match Scheduler::connect() {
            Ok(s) => s,
            Err(e) => {
                log.line(Level::Error, &format!("Task Scheduler not reached: {e}"));
                return Exit::Scheduler;
            }
        };
        match system::remove_task(&scheduler, sid) {
            Ok(existed) => log.line(
                Level::Info,
                &format!(
                    "task {}",
                    if existed {
                        "stopped and removed"
                    } else {
                        "was not there"
                    }
                ),
            ),
            Err(e) => {
                log.line(Level::Error, &format!("the task not removed: {e}"));
                return Exit::Remove;
            }
        }
        if dir.is_dir() {
            if let Err(e) = clear_files(dir, log) {
                log.line(Level::Error, &format!("files not removed: {e}"));
                return Exit::Remove;
            }
        }
        log.line(
            Level::Info,
            "removed: the task and the files; this log stays for diagnostics",
        );
        Exit::Done
    }

    /// Everything but the log: the exe (waiting for a just-stopped helper to let go of it), the
    /// record, every game's state, `user\`. Each removal is logged.
    fn clear_files(dir: &Path, log: &mut SetupLog) -> Result<(), String> {
        let files = [EXE_NAME.to_string(), RECORD_FILE.to_string()]
            .into_iter()
            .chain((0..GAMES_MAX).map(state_file));
        for name in files.flat_map(|f| [format!("{f}.tmp"), f]) {
            let path = dir.join(&name);
            let until = Instant::now() + UNLOCK_WAIT;
            loop {
                match std::fs::remove_file(&path) {
                    Ok(()) => {
                        log.line(Level::Debug, &format!("{name} removed"));
                        break;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
                    Err(_) if Instant::now() < until => {
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    Err(e) => return Err(format!("{name}: {e}")),
                }
            }
        }
        // Its contents are the owner's to write: removed without following any link in it.
        match std::fs::remove_dir_all(dir.join(USER_DIR)) {
            Ok(()) => log.line(Level::Debug, &format!("{USER_DIR}\\ removed")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{USER_DIR}\\: {e}")),
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "tests")]
mod tests {
    use super::*;

    fn os(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    const SID: &str = "S-1-5-21-123-456-789-1001";
    const LAUNCH: &str = r"D:\Games\Scryde\Scryde\ScrydeGame.exe";
    const WINDOW: &str = r"D:\Games\Scryde\Scryde\ScrydeGame.bin";
    const CLASS: &str = "ScrydeGameUnrealWWindowsViewportWindow";
    const OTHER: &str = r"C:\Games\Other\other.exe";

    fn install(locale: Locale) -> Action {
        Action::Install(Install {
            sid: SID.into(),
            locale,
            games: vec![
                Game {
                    window_exe: WINDOW.into(),
                    window_class: CLASS.into(),
                    slots: 2,
                    launch: Some(LAUNCH.into()),
                    launcher: None,
                },
                Game {
                    window_exe: OTHER.into(),
                    window_class: "Other".into(),
                    slots: 1,
                    launch: None,
                    launcher: None,
                },
            ],
        })
    }

    #[test]
    fn the_setup_is_only_the_first_argument() {
        assert_eq!(parse(&os(&[])), None);
        assert_eq!(parse(&os(&["--hidden"])), None);
        // Anywhere but first: an ordinary start, not a setup that failed.
        assert_eq!(parse(&os(&["--hidden", SETUP_ARG, "remove", SID])), None);
        assert_eq!(parse(&os(&["x", SETUP_ARG])), None);
        assert_eq!(
            parse(&os(&[SETUP_ARG, "remove", SID])),
            Some(Ok(Action::Remove { sid: SID.into() }))
        );
        assert_eq!(
            parse(&os(&[
                SETUP_ARG, "install", SID, "ru", WINDOW, CLASS, "2", LAUNCH, "-", "-", "-", OTHER,
                "Other", "1", "-", "-", "-", "-"
            ])),
            Some(Ok(install(Locale::Ru)))
        );
        // What the app passes is what the setup reads, in either language.
        for action in [install(Locale::Ru), install(Locale::En)] {
            let args: Vec<OsString> = action.args().into_iter().map(OsString::from).collect();
            assert_eq!(parse(&args), Some(Ok(action)));
        }
        // The record keeps its own order, whatever the settings' is.
        let Action::Install(two) = install(Locale::Ru) else {
            unreachable!()
        };
        let level = |run_level| Levels {
            game: (run_level, String::new()),
            launcher: None,
        };
        let entries = two
            .entries(vec![level(RunLevel::Highest), level(RunLevel::Lua)])
            .unwrap();
        assert_eq!(entries[0].window_exe, OTHER);
        assert_eq!(entries[1].run_level, RunLevel::Highest);
    }

    /// A game's level comes from what the helper starts; with nothing started, from the higher of
    /// its window's exe and the exe that would be started (guessed beside it).
    #[test]
    fn a_game_not_started_is_judged_by_its_window_exe_and_the_would_be_launch() {
        let dir = std::env::temp_dir().join(format!("afklink-setup-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("Game.bin").to_string_lossy().into_owned();
        let exe = dir.join("Game.exe").to_string_lossy().into_owned();
        std::fs::write(&bin, b"fixture, never run").unwrap();
        let none = Game {
            window_exe: bin.clone(),
            window_class: "W".into(),
            slots: 1,
            launch: None,
            launcher: None,
        };
        assert_eq!(
            none.programs(),
            std::slice::from_ref(&bin),
            "nothing beside it"
        );
        std::fs::write(&exe, b"fixture, never run").unwrap();
        assert_eq!(none.programs(), [bin.clone(), exe.clone()]);
        let launched = Game {
            launch: Some(LAUNCH.into()),
            ..none
        };
        assert_eq!(launched.programs(), [LAUNCH.to_string()]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Every argument is checked, and the record they would make by the helper crate's own rules:
    /// a setup that would write a record its helper refuses refuses before touching anything.
    #[test]
    fn the_setup_checks_every_argument_itself() {
        let game = [WINDOW, CLASS, "1", LAUNCH, "-", "-", "-"];
        let other = [OTHER, "Other", "1", "-", "-", "-", "-"];
        let with = |head: &[&'static str], games: &[[&'static str; 7]]| -> Vec<&'static str> {
            let mut args = vec![SETUP_ARG, "install"];
            args.extend_from_slice(head);
            args.extend(games.iter().flatten());
            args
        };
        let spoilt = |at: usize, value: &'static str| {
            let mut g = game;
            g[at] = value;
            with(&[SID, "ru"], &[g])
        };
        // Steam as the other game's launcher, a part of it spoilt.
        let steam = |at: usize, value: &'static str| {
            let mut g = [OTHER, "Other", "1", "-", STEAM, WEBHELPER, "SDL_app"];
            g[at] = value;
            with(&[SID, "ru"], &[g])
        };
        let fifth = |i: usize| -> [&'static str; 7] {
            [
                [r"C:\a\a.exe", r"C:\b\b.exe", r"C:\c\c.exe", r"C:\d\d.exe"][i],
                "C",
                "1",
                "-",
                "-",
                "-",
                "-",
            ]
        };
        for args in [
            vec![SETUP_ARG],
            vec![SETUP_ARG, "launch-anything", SID],
            vec![SETUP_ARG, "remove", "../escape"],
            vec![SETUP_ARG, "remove", SID, "extra"],
            with(&[SID, "ru"], &[]),
            with(&[SID, "ru", WINDOW], &[game]),
            // Without the description's language (an older build wrote none), or another one.
            with(&[SID], &[game]),
            with(&[SID, "de"], &[game]),
            with(&[SID, "ru-RU"], &[game]),
            with(&[SID, "RU"], &[game]),
            with(&["S-1-5-21;x", "ru"], &[game]),
            spoilt(3, "ScrydeGame.exe"),
            spoilt(3, r"D:\Games\run.cmd"),
            spoilt(3, r"D:\Games\game.exe --x"),
            spoilt(0, "ScrydeGame.bin"),
            spoilt(1, " "),
            spoilt(1, "Class\nwith a break"),
            spoilt(2, "0"),
            spoilt(2, "two"),
            spoilt(2, "13"),
            // A launcher beside a launch exe, with a part missing, not an absolute .exe, no
            // class, or a game's own program.
            steam(3, r"C:\Games\Other\run.exe"),
            steam(4, "-"),
            steam(6, "-"),
            steam(4, r"C:\Steam\steam.bat"),
            steam(4, "steam.exe"),
            steam(6, " "),
            steam(4, OTHER),
            // Seven arguments a game, no fewer.
            with(&[SID, "ru"], &[game])[..10].to_vec(),
            // Two games of one exe, the same game twice, five games, 13 windows in all.
            with(
                &[SID, "ru"],
                &[game, [OTHER, "Other", "1", LAUNCH, "-", "-", "-"]],
            ),
            with(&[SID, "ru"], &[game, game]),
            with(
                &[SID, "ru"],
                &[other, fifth(0), fifth(1), fifth(2), fifth(3)],
            ),
            with(
                &[SID, "ru"],
                &[[WINDOW, CLASS, "12", LAUNCH, "-", "-", "-"], other],
            ),
        ] {
            assert!(
                matches!(parse(&os(&args)), Some(Err(_))),
                "{args:?} should be refused"
            );
        }
        assert!(matches!(
            parse(&os(&with(&[SID, "ru"], &[game, other]))),
            Some(Ok(_))
        ));
        assert!(matches!(parse(&os(&steam(0, OTHER))), Some(Ok(_))));
    }

    const STEAM: &str = r"C:\Program Files (x86)\Steam\steam.exe";
    const WEBHELPER: &str = r"C:\Program Files (x86)\Steam\bin\cef\steamwebhelper.exe";

    /// A game's launcher goes to the setup in its game's last three arguments and comes back as it
    /// went; its level is its program's own, and the task's the highest of all.
    #[test]
    fn a_launcher_goes_through_the_arguments_at_its_own_level() {
        let Action::Install(mut install) = install(Locale::Ru) else {
            unreachable!()
        };
        install.games[1].launcher = Some(Launcher {
            program: STEAM.into(),
            window_exe: WEBHELPER.into(),
            window_class: "SDL_app".into(),
        });
        let action = Action::Install(install.clone());
        let args = action.args();
        assert_eq!(&args[args.len() - 3..], [STEAM, WEBHELPER, "SDL_app"]);
        let parsed: Vec<OsString> = args.iter().map(OsString::from).collect();
        assert_eq!(parse(&parsed), Some(Ok(action)));
        let levels = vec![
            Levels {
                game: (RunLevel::Lua, "game".into()),
                launcher: None,
            },
            Levels {
                game: (RunLevel::Lua, "other".into()),
                launcher: Some((RunLevel::Highest, "steam".into())),
            },
        ];
        let entries = install.entries(levels).unwrap();
        let other = entries.iter().find(|e| e.window_exe == OTHER).unwrap();
        let launcher = other.launcher.as_ref().unwrap();
        assert_eq!(
            (launcher.run_level, launcher.run_level_why.as_str()),
            (RunLevel::Highest, "steam")
        );
        assert_eq!(other.run_level, RunLevel::Lua);
        assert_eq!(
            afklink_game_helper::task_level(entries.iter().flat_map(GameEntry::levels)),
            RunLevel::Highest
        );
        let unread = install
            .uniform(RunLevel::Lua, "")
            .into_iter()
            .map(|l| Levels {
                launcher: None,
                ..l
            });
        assert!(
            install.entries(unread.collect()).is_err(),
            "no launcher's level"
        );
    }

    #[test]
    fn exit_codes_read_back() {
        for exit in [
            Exit::Done,
            Exit::Arguments,
            Exit::NotFound,
            Exit::Files,
            Exit::Program,
            Exit::Scheduler,
            Exit::Start,
            Exit::Remove,
            Exit::Directory,
            Exit::DllSearch,
        ] {
            assert_eq!(Exit::from_code(exit.code() as u32), Some(exit));
        }
        assert_eq!(Exit::from_code(1), None);
        assert_eq!(Exit::from_code(1223), None);
    }
}
