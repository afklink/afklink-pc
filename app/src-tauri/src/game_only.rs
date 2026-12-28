//! Settings → «only the game window» (`afklink_core::game`): the switch, the bound game, and the
//! picker's list of windows.
//!
//! The only way the mode or the game changes: these commands, from this app's own window on this PC.
//! Nothing the backend or a viewer sends reaches them. A change is in force at once — a live session
//! switches its capture within a tenth of a second (`afklink_core::pipeline::Supervisor`) — and is
//! saved to config.json.
//!
//! «Кто видит весь экран» (`set_whole_screen`, and `set_game_only_for_guests` for the owner alone)
//! takes the owner and the people he chose out of the mode: whose session is whose is the account and
//! role the server or the session's key gave, decided per session in `afklink_core::game_access` —
//! never anything the viewer says.
//!
//! The game stays bound while the mode is off. The list's `edit_game` removes any game, the only one
//! too: the list is then empty, as on a fresh install, and with the mode on a viewer it applies to
//! gets black frames, never the desktop — the mode is not switched off by the removal. When no game
//! needs the game helper after a removal, the helper is removed with it; while others do, it is set
//! up for them first. Windows' prompt declined, or a setup that failed, leaves the list as it was.

use std::collections::BTreeSet;
use std::sync::Mutex;

use serde::Serialize;
use tauri::State;

use afklink_core::config::{change_game_line, GameEdit, GameEntry, GamesRead, Refused};
use afklink_core::game::GameBinding;
use afklink_core::{AgentControl, Config};
use afklink_game_helper::{check_class, check_path, file_name};
use afklink_protocol::metrics::{AgentEventKind, GameLine, GameLineAct};

use crate::fakerinput_setup::{DriverRead, DriverState};
use crate::game_helper::{self, GameHelper, GameLaunchDto, HelperDto};
use crate::log_route::SYSTEM_TARGET;

/// The bound game, as the window shows it.
#[derive(Serialize, Debug, PartialEq, Eq)]
pub struct GameDto {
    exe_path: String,
    /// The exe's file name: what the window shows for the game.
    exe_name: String,
    window_class: String,
}

/// The section's state.
#[derive(Serialize, Debug, PartialEq, Eq)]
pub struct GameOnlyDto {
    /// The mode is on: every session it applies to shows the game's window only (black while it
    /// cannot be shown), never the desktop.
    enabled: bool,
    /// «Только для гостей» (`Config::game_only_for_guests`): the mode does not apply to the owner's
    /// sessions, they get the whole desktop (`afklink_core::game_access`).
    for_guests: bool,
    /// The accounts the owner chose to see the whole screen (`Config::whole_screen_guests`), whether
    /// or not the window shows them.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    whole_screen_guests: BTreeSet<i64>,
    /// The bound game; `None` with the mode on is black frames only.
    game: Option<GameDto>,
    /// «Запускать игру автоматически» (`game_helper`).
    helper: HelperDto,
    /// The list of games, in the owner's order — only where places are served
    /// (`afklink_core::places::PLACES_ENABLED`): absent where they are not, so the section's state
    /// is what it always was.
    #[serde(skip_serializing_if = "Option::is_none")]
    games: Option<Vec<GameEntryDto>>,
}

/// A game of the list, as Settings shows it. A change of its program may give it a fresh id (another
/// program is another game): it keeps its position.
#[derive(Serialize, Debug, PartialEq, Eq)]
pub struct GameEntryDto {
    id: String,
    /// The name the owner typed; `None`: none.
    name: Option<String>,
    exe_path: String,
    exe_name: String,
    /// Its rule for a closed window: `none`, `launch` or `launcher`.
    rule: &'static str,
    windows: Vec<WindowSlotDto>,
    /// The launcher window the owner picked, when the game can use it (whatever its rule now:
    /// picking the rule again finds it). Never its title.
    launcher: Option<LauncherDto>,
    /// The helper's part: its launch exe, the learned launcher offered, its failed-launch mark.
    #[serde(flatten)]
    launch: GameLaunchDto,
}

/// A game's launcher as Settings shows it: «Лаунчер: <the program that opens it>» (`steam.exe` for
/// Steam), the full path its tooltip.
#[derive(Serialize, Debug, PartialEq, Eq)]
pub struct LauncherDto {
    path: String,
    name: String,
}

impl LauncherDto {
    fn of(game: &GameEntry) -> Option<Self> {
        let launcher = game
            .launcher_binding()
            .filter(|l| l.unusable(game.binding()).is_none())?;
        Some(Self {
            name: file_name(&launcher.program).to_string(),
            path: launcher.program.clone(),
        })
    }
}

/// A window of a game: its place in the viewer.
#[derive(Serialize, Debug, PartialEq, Eq)]
pub struct WindowSlotDto {
    id: String,
    name: Option<String>,
}

/// The list as the config has it, the helper's part still empty (none when it cannot be read).
fn listed(config: &Config) -> Vec<GameEntryDto> {
    let GamesRead::List(games) = config.games() else {
        return Vec::new();
    };
    games
        .iter()
        .map(|g| GameEntryDto {
            id: g.id().to_string(),
            name: g.name().map(str::to_string),
            exe_path: g.binding().exe_path.clone(),
            exe_name: g.binding().shown_name().to_string(),
            rule: g.rule().as_str(),
            launcher: LauncherDto::of(g),
            windows: g
                .windows()
                .iter()
                .map(|w| WindowSlotDto {
                    id: w.id().to_string(),
                    name: w.name().map(str::to_string),
                })
                .collect(),
            launch: GameLaunchDto::default(),
        })
        .collect()
}

/// A window the picker offers.
#[derive(Serialize, Debug, PartialEq, Eq)]
pub struct GameWindowDto {
    /// The window and its process: what a launcher's pick names, read again from Windows
    /// ([`picked_window`]).
    hwnd: usize,
    pid: u32,
    exe_path: String,
    exe_name: String,
    window_class: String,
    /// For the picker only: the title is not what the game is bound on (it changes in game).
    title: String,
    /// Its program runs as administrator and this agent does not, and the driver is missing (not
    /// installed, or not working): controls will not reach it — «Нужен драйвер» beside it, until
    /// the driver is installed.
    needs_driver: bool,
}

/// Where in the window a change came from, for the log: the main view's «Только игра» row
/// (`home`) or Settings (`settings`, also when the window does not say).
fn origin(from: Option<&str>) -> &'static str {
    match from {
        Some("home") => "the main view",
        _ => "Settings",
    }
}

pub(crate) fn dto(control: &AgentControl, helper: &GameHelper) -> GameOnlyDto {
    let (enabled, game) = control.game_only();
    // The list and the helper's part of each game from one read of the config: the positions agree.
    let (helper, launches, games) =
        helper.dto_with(|c| afklink_core::places::PLACES_ENABLED.then(|| listed(c)));
    let games = games.map(|mut games| {
        for (game, launch) in games.iter_mut().zip(launches) {
            game.launch = launch;
        }
        games
    });
    GameOnlyDto {
        enabled,
        for_guests: control.game_only_for_guests(),
        whole_screen_guests: control.whole_screen_guests(),
        game: game.map(|g| GameDto {
            exe_name: g.shown_name().to_string(),
            exe_path: g.exe_path,
            window_class: g.window_class,
        }),
        helper,
        games,
    }
}

/// A refusal as the window gets it: `in_list:<id>` — the program is that game's already (the window
/// opens its page) — or `refused`.
pub(crate) fn refusal(why: Refused) -> String {
    match why {
        Refused::InList(id) => format!("in_list:{id}"),
        Refused::Other(_) => "refused".to_string(),
    }
}

/// The list's changes are refused while places are not served.
fn served(places: bool) -> Result<(), String> {
    if places {
        return Ok(());
    }
    tracing::warn!(target: SYSTEM_TARGET, "the game list is not changed: places are off in this build");
    Err(refusal(Refused::Other("places are off")))
}

/// A new binding of the list, checked as the helper's record checks its games
/// (`afklink_game_helper::check_path`, `check_class`): what the record refuses is never saved.
fn bindable(exe_path: &str, window_class: &str) -> Result<GameBinding, String> {
    let checked =
        check_path(exe_path, "the game window's exe").and_then(|()| check_class(window_class));
    if let Err(why) = checked {
        tracing::warn!(target: SYSTEM_TARGET, "the game is not bound: {why}");
        return Err(refusal(Refused::Other("not a usable binding")));
    }
    Ok(GameBinding::new(exe_path, window_class))
}

/// Add the chosen window's game to the list (`AgentControl::add_game`): last, rule none, one window.
/// Refused while places are not served: the list is the released single game until they are.
#[tauri::command]
pub fn add_game(
    control: State<'_, AgentControl>,
    helper: State<'_, GameHelper>,
    exe_path: String,
    window_class: String,
) -> Result<GameOnlyDto, String> {
    let places = afklink_core::places::PLACES_ENABLED;
    add_in(&control, &helper, places, &exe_path, &window_class)
}

/// [`add_game`] where places are served (`places`) or not.
pub(crate) fn add_in(
    control: &AgentControl,
    helper: &GameHelper,
    places: bool,
    exe_path: &str,
    window_class: &str,
) -> Result<GameOnlyDto, String> {
    tracing::info!(
        target: SYSTEM_TARGET,
        exe = ?exe_path,
        class = ?window_class,
        "a game is added in Settings"
    );
    served(places)?;
    let binding = bindable(exe_path, window_class)?;
    control
        .add_game(binding, &game_helper::programs_apart)
        .map_err(refusal)?;
    // The helper's record lists every game: the list is another one now.
    helper.evaluate("a game was added");
    Ok(dto(control, helper))
}

/// Change the game with id `game` (`AgentControl::edit_game`); the rule and the launch exe are not
/// among the changes the window can send: they run the helper's setup (`set_game_rule`,
/// `choose_game_launch`). Only saved: when the change moves what the helper's record lists,
/// Settings asks for «Разрешить» (`game_helper::mismatch`). A removal may set the helper up again or
/// remove it, behind Windows' prompt (`GameHelper::remove_game`): off the window's thread, main
/// window only. Refused as [`add_game`]; a removal also with `remove_declined` or `remove_failed`.
#[tauri::command]
pub async fn edit_game(
    window: tauri::WebviewWindow,
    control: State<'_, AgentControl>,
    helper: State<'_, GameHelper>,
    game: String,
    edit: GameEdit,
) -> Result<GameOnlyDto, String> {
    game_helper::local_window(&window)?;
    let places = afklink_core::places::PLACES_ENABLED;
    let (control, helper) = ((*control).clone(), (*helper).clone());
    tauri::async_runtime::spawn_blocking(move || {
        // The handle asks the main thread: off the async runtime, and only for the removal's prompt.
        let owner = (edit == GameEdit::Remove)
            .then(|| game_helper::owner_of(&window))
            .flatten();
        edit_in(&control, &helper, places, &game, edit, owner)
    })
    .await
    .map_err(|e| {
        tracing::warn!(target: SYSTEM_TARGET, "the game's change did not finish: {e}");
        refusal(Refused::Other("not finished"))
    })?
}

/// [`edit_game`] where places are served (`places`) or not; `owner`: the window Windows' prompt
/// belongs to.
pub(crate) fn edit_in(
    control: &AgentControl,
    helper: &GameHelper,
    places: bool,
    game: &str,
    edit: GameEdit,
    owner: Option<usize>,
) -> Result<GameOnlyDto, String> {
    if let GameEdit::Program {
        exe_path,
        window_class,
    } = &edit
    {
        tracing::info!(
            target: SYSTEM_TARGET,
            exe = ?exe_path,
            class = ?window_class,
            "a game is changed in Settings: {}",
            edit.what()
        );
        served(places)?;
        bindable(exe_path, window_class)?;
    } else {
        tracing::info!(target: SYSTEM_TARGET, "a game is changed in Settings: {}", edit.what());
        served(places)?;
    }
    if edit == GameEdit::Remove {
        helper.remove_game(game, owner)?;
        return Ok(dto(control, helper));
    }
    control
        .edit_game(game, edit, &game_helper::programs_apart)
        .map_err(refusal)?;
    helper.evaluate("a game was changed");
    Ok(dto(control, helper))
}

/// The section's state, read when Settings opens — with the game helper's installation read again
/// from disk and Task Scheduler (logged), off the window's thread; while a helper change is running,
/// as last read (`GameHelper::refresh_unless_changing`).
#[tauri::command]
pub async fn get_game_only(
    control: State<'_, AgentControl>,
    helper: State<'_, GameHelper>,
) -> Result<GameOnlyDto, String> {
    let (control, helper) = ((*control).clone(), (*helper).clone());
    tauri::async_runtime::spawn_blocking(move || {
        helper.refresh_unless_changing("Settings opened");
        dto(&control, &helper)
    })
    .await
    .map_err(|e| {
        tracing::warn!(target: SYSTEM_TARGET, "game-only state not read: {e}");
        e.to_string()
    })
}

/// The switch — in Settings, or on the main view's row (`from`: `home`). Answers with the state in
/// force — also when the save failed (the change is in force for this run, and the error is in the
/// log).
#[tauri::command]
pub fn set_game_only(
    control: State<'_, AgentControl>,
    helper: State<'_, GameHelper>,
    enabled: bool,
    from: Option<String>,
) -> GameOnlyDto {
    let origin = origin(from.as_deref());
    tracing::info!(target: SYSTEM_TARGET, enabled, origin, "game-only switched");
    if let Err(e) = control.set_game_only(enabled) {
        tracing::warn!(target: SYSTEM_TARGET, enabled, "game-only switch not saved: {e:#}");
    }
    helper.evaluate("game-only switched");
    dto(&control, &helper)
}

/// «Только для гостей» (Settings only: the main view has no switch for it). In force at once — every
/// live session is decided again by its viewer's role (`afklink_core::game_access`) — and saved;
/// answers as [`set_game_only`]. The helper's signal is decided again with it: it acts only while a
/// session game-only applies to is live.
#[tauri::command]
pub fn set_game_only_for_guests(
    control: State<'_, AgentControl>,
    helper: State<'_, GameHelper>,
    enabled: bool,
) -> GameOnlyDto {
    let (game_only, _) = control.game_only();
    tracing::info!(
        target: SYSTEM_TARGET,
        enabled,
        game_only,
        "«Только для гостей» switched{}",
        if game_only {
            ""
        } else {
            " (game-only is off: in force once it is on)"
        }
    );
    if let Err(e) = control.set_game_only_for_guests(enabled) {
        tracing::warn!(
            target: SYSTEM_TARGET,
            enabled,
            "«Только для гостей» switch not saved: {e:#}"
        );
    }
    helper.evaluate("«Только для гостей» switched");
    dto(&control, &helper)
}

/// A person's switch on «Кто видит весь экран» (`AgentControl::set_whole_screen`), the owner's too:
/// in force at once and saved; answers as [`set_game_only`]. `refused` when turned on for someone
/// with no access to this PC now.
#[tauri::command]
pub fn set_whole_screen(
    window: tauri::WebviewWindow,
    control: State<'_, AgentControl>,
    helper: State<'_, GameHelper>,
    telegram_user_id: i64,
    on: bool,
) -> Result<GameOnlyDto, String> {
    game_helper::local_window(&window)?;
    tracing::info!(target: SYSTEM_TARGET, telegram_user_id, on, "«Кто видит весь экран» switched");
    control
        .set_whole_screen(telegram_user_id, on)
        .map_err(refusal)?;
    helper.evaluate("«Кто видит весь экран» switched");
    Ok(dto(&control, &helper))
}

/// The main view's line (`home::GameNote`; `game`: the game it names) came on screen, or was
/// answered: its cross takes the mark or the offer away for good, its button the offer only. Counted.
#[tauri::command]
pub async fn game_line(
    control: State<'_, AgentControl>,
    line: GameLine,
    act: GameLineAct,
    game: Option<String>,
) -> Result<(), String> {
    let config = control.config.clone();
    tauri::async_runtime::spawn_blocking(move || {
        line_act(&config, line, act, game.as_deref().unwrap_or_default());
        afklink_core::agent_events::record(AgentEventKind::GameLine { line, act });
    })
    .await
    .map_err(|e| e.to_string())
}

/// What `act` on `line` changes of the game with id `game`.
fn line_act(config: &Mutex<Config>, line: GameLine, act: GameLineAct, game: &str) {
    tracing::info!(
        target: SYSTEM_TARGET,
        line = line.as_str(),
        act = act.as_str(),
        "the main view's line about a game"
    );
    match (line, act) {
        (GameLine::Closed | GameLine::Failed, GameLineAct::Dismissed) => {
            change_game_line(config, "the line's cross", |c| c.clear_game_mark(game));
        }
        (GameLine::Offer, GameLineAct::Pressed | GameLineAct::Dismissed) => {
            change_game_line(config, "the offer to launch it answered", |c| {
                c.settle_launch_offer(game)
            });
        }
        _ => {}
    }
}

/// Whether two or more windows of the launcher of the game with id `game` are open now, so the viewer
/// gets black in its place: read for the game's page while it is open. False without a launcher in
/// use, and when the windows are not read.
#[tauri::command]
pub async fn launcher_has_many_windows(
    control: State<'_, AgentControl>,
    game: String,
) -> Result<bool, String> {
    let config = control.config.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let launcher = afklink_core::lock(&config)
            .game_by_id(&game)
            .and_then(|(_, g)| g.launcher().cloned());
        let Some(launcher) = launcher else {
            return false;
        };
        let mut source = afklink_capture::window_source();
        let many = afklink_core::game::launcher_has_many(&launcher, &mut *source);
        tracing::debug!(target: SYSTEM_TARGET, ?many, "a launcher's windows counted for its game's page");
        many == Ok(true)
    })
    .await
    .map_err(|e| e.to_string())
}

/// The visible windows the owner can bind, with the app each belongs to.
#[tauri::command]
pub fn list_game_windows() -> Result<Vec<GameWindowDto>, String> {
    list().inspect_err(|e| {
        tracing::warn!(target: SYSTEM_TARGET, "game picker: windows not listed: {e}");
    })
}

/// The driver is missing, for the picker's «Нужен драйвер»: read not installed or not working, where
/// the embedded installer runs. Not read yet, or the read failed: not known, so no label.
#[cfg_attr(not(windows), allow(dead_code))]
fn driver_missing(install_supported: bool, read: DriverRead) -> bool {
    install_supported
        && matches!(
            read,
            DriverRead::Read(DriverState::NotInstalled | DriverState::Broken)
        )
}

/// The windows, each with «Нужен драйвер» when the driver is missing and its program runs as
/// administrator while this agent does not — read the way the foreground window's elevation is
/// (`afklink_input::window_blocks_sendinput`: its process opened for limited information and its
/// token for a query, nothing more), and only while the driver is missing.
#[cfg(windows)]
fn list() -> Result<Vec<GameWindowDto>, String> {
    let windows = afklink_capture::game::list_windows()?;
    let read = crate::fakerinput_setup::last_read();
    let missing = driver_missing(crate::fakerinput_setup::install_supported(), read);
    let (mut labelled, mut unreadable) = (0u32, 0u32);
    let out = windows
        .into_iter()
        .map(|w| {
            let needs_driver = missing
                && match afklink_input::window_blocks_sendinput(w.hwnd) {
                    Ok(true) => {
                        labelled += 1;
                        tracing::debug!(
                            target: SYSTEM_TARGET,
                            exe = %w.exe_name,
                            pid = w.pid,
                            "game picker: «Нужен драйвер» beside a window that runs as \
                             administrator (this agent does not, and the driver is missing)"
                        );
                        true
                    }
                    Ok(false) => false,
                    Err(e) => {
                        unreadable += 1;
                        tracing::debug!(
                            target: SYSTEM_TARGET,
                            exe = %w.exe_name,
                            pid = w.pid,
                            "game picker: whether the window runs as administrator could not be \
                             read ({e}); no label"
                        );
                        false
                    }
                };
            GameWindowDto {
                hwnd: w.hwnd,
                pid: w.pid,
                exe_path: w.exe_path,
                exe_name: w.exe_name,
                window_class: w.class,
                title: w.title,
                needs_driver,
            }
        })
        .collect::<Vec<_>>();
    tracing::debug!(
        target: SYSTEM_TARGET,
        driver = ?read,
        driver_missing = missing,
        listed = out.len(),
        labelled,
        unreadable,
        "game picker: «Нужен драйвер» decided{}",
        if missing {
            ""
        } else {
            " (the driver is not known to be missing: no labels, no process looked at)"
        }
    );
    Ok(out)
}

#[cfg(not(windows))]
fn list() -> Result<Vec<GameWindowDto>, String> {
    Err("windows can only be listed on Windows".into())
}

/// The window the owner picked as a game's launcher, as Windows has it now: its process, its
/// program and class, and its title — read for this one window, kept only in the launcher binding
/// (no `Debug` of it: never in a log line).
pub(crate) struct PickedWindow {
    pub(crate) pid: u32,
    pub(crate) exe_path: String,
    pub(crate) class: String,
    pub(crate) title: String,
}

/// The window `hwnd` of process `pid`, as the picker lists it now (not what the window sent): a
/// window gone, or now another process's, is none.
#[cfg(windows)]
pub(crate) fn picked_window(hwnd: usize, pid: u32) -> Result<PickedWindow, String> {
    afklink_capture::game::list_windows()?
        .into_iter()
        .find(|w| w.hwnd == hwnd && w.pid == pid)
        .map(|w| PickedWindow {
            pid: w.pid,
            exe_path: w.exe_path,
            class: w.class,
            title: w.title,
        })
        .ok_or_else(|| "the picked window is gone, or not the picker's any more".to_string())
}

#[cfg(not(windows))]
pub(crate) fn picked_window(_: usize, _: u32) -> Result<PickedWindow, String> {
    Err("windows can only be listed on Windows".into())
}

/// Bind the chosen window's game: its exe path and its class. Refused when either is empty.
///
/// `enable`: also turn the mode on — the main view's «Выбрать игру», whose choice puts «Только игра»
/// in force at once; Settings' «Выбрать» leaves the switch as it is.
#[tauri::command]
pub fn set_game_window(
    control: State<'_, AgentControl>,
    helper: State<'_, GameHelper>,
    exe_path: String,
    window_class: String,
    enable: Option<bool>,
    from: Option<String>,
) -> Result<GameOnlyDto, String> {
    let origin = origin(from.as_deref());
    let binding = GameBinding::new(&exe_path, &window_class);
    if let Some(why) = binding.unusable() {
        tracing::debug!(
            target: SYSTEM_TARGET,
            exe = %exe_path,
            class = %window_class,
            origin,
            "game picker: choice refused ({why})"
        );
        return Err(why.to_string());
    }
    let enable = enable == Some(true);
    tracing::info!(
        target: SYSTEM_TARGET,
        game = %binding.shown_name(),
        exe = %binding.exe_path,
        class = %binding.window_class,
        origin,
        enable,
        "a game was chosen{}",
        if enable {
            "; game-only goes on with it"
        } else {
            ""
        }
    );
    if let Err(e) = control.set_game_binding(Some(binding)) {
        tracing::warn!(target: SYSTEM_TARGET, "chosen game not saved: {e:#}");
    }
    if enable {
        if let Err(e) = control.set_game_only(true) {
            tracing::warn!(target: SYSTEM_TARGET, "game-only switch not saved: {e:#}");
        }
    }
    // Another game is not what the helper was installed for: its signal goes off now.
    helper.evaluate("a game was chosen");
    Ok(dto(&control, &helper))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// «Нужен драйвер» only where the driver is read missing — not installed, or not working — and
    /// the installer runs; not before the first read, nor after a failed one.
    #[test]
    fn the_picker_label_waits_for_a_missing_driver() {
        use DriverRead::{Failed, NotYet, Read};
        assert!(driver_missing(true, Read(DriverState::NotInstalled)));
        assert!(driver_missing(true, Read(DriverState::Broken)));
        assert!(!driver_missing(true, Read(DriverState::Installed)));
        assert!(!driver_missing(true, Read(DriverState::InstalledExternal)));
        assert!(!driver_missing(true, NotYet));
        assert!(!driver_missing(true, Failed));
        assert!(!driver_missing(false, Read(DriverState::NotInstalled)));
    }

    /// A refusal reaches the window as a code: the listed program with its game's id.
    #[test]
    fn a_refusal_is_a_code() {
        assert_eq!(refusal(Refused::InList("g1".into())), "in_list:g1");
        assert_eq!(refusal(Refused::Other("a cap")), "refused");
    }

    /// The main view's line changes only what it is about: the cross takes the mark, the offer's
    /// button and cross the offer, each of the game named; every other act changes nothing.
    #[test]
    fn a_line_changes_only_what_it_is_about() {
        use afklink_core::config::GameMarkKind;
        use GameLineAct::{Dismissed, Pressed, Shown};
        let dir = std::env::temp_dir().join(format!("afklink-game-line-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("a temp dir");
        let mut config = Config::load_or_create_at(dir.join("config.json")).expect("a config");
        let mut add = |exe: &str| config.add_game(GameBinding::new(exe, "W")).expect("added");
        let (a, b) = (add(r"C:\A\a.exe"), add(r"C:\B\b.exe"));
        assert!(config.mark_game(&a, GameMarkKind::Closed, 1));
        let config = Mutex::new(config);
        let state = || {
            let c = afklink_core::lock(&config);
            let offers = |id: &str| c.game_by_id(id).is_some_and(|(_, g)| g.offers_launch());
            (c.game_mark().is_some(), offers(&a), offers(&b))
        };
        for (line, act, game) in [
            (GameLine::Closed, Shown, &a),
            (GameLine::Closed, Pressed, &a),
            (GameLine::Failed, Pressed, &a),
            (GameLine::Closed, Pressed, &b),
            (GameLine::Failed, Pressed, &b),
            (GameLine::Closed, Dismissed, &b),
            (GameLine::Failed, Dismissed, &b),
            (GameLine::Offer, Shown, &a),
            (GameLine::Permission, Shown, &a),
            (GameLine::Permission, Pressed, &a),
            (GameLine::Permission, Dismissed, &a),
        ] {
            line_act(&config, line, act, game);
            assert_eq!(state(), (true, true, true), "{line:?} {act:?}");
        }
        line_act(&config, GameLine::Closed, Dismissed, "");
        assert_eq!(state(), (true, true, true), "no game named");
        line_act(&config, GameLine::Offer, Pressed, &b);
        assert_eq!(state(), (true, true, false));
        line_act(&config, GameLine::Closed, Dismissed, &a);
        assert_eq!(state(), (false, true, false));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The list as Settings shows it: ids, names, rules and windows in the owner's order.
    #[test]
    fn the_list_is_shown_in_order() {
        let dir = std::env::temp_dir().join(format!("afklink-game-only-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("a temp dir");
        let mut config = Config::load_or_create_at(dir.join("config.json")).expect("a config");
        config.set_game(Some(GameBinding::new(r"D:\Games\A\a.exe", "A")));
        let second = config
            .add_game(GameBinding::new(r"C:\B\b.bin", "B"))
            .expect("added");
        config
            .edit_game(
                &second,
                GameEdit::Rule(afklink_core::config::GameRule::Launch),
            )
            .expect("rule");
        config
            .edit_game(
                &second,
                GameEdit::Name {
                    name: Some("Основа".into()),
                },
            )
            .expect("name");
        let shown = listed(&config);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(shown.len(), 2);
        assert_eq!(
            (shown[0].exe_name.as_str(), shown[0].rule),
            ("a.exe", "none")
        );
        assert_eq!(shown[1].id, second);
        assert_eq!(
            (shown[1].name.as_deref(), shown[1].rule),
            (Some("Основа"), "launch")
        );
        assert_eq!(shown[1].windows.len(), 1);
        assert_eq!(shown[1].launcher, None);
        assert_eq!(
            shown[1].launch,
            GameLaunchDto::default(),
            "the helper's part comes after"
        );
    }

    /// A launcher is shown by the program that opens it, never by its title.
    #[test]
    fn a_launcher_is_shown_by_its_program_never_its_title() {
        use afklink_core::config::LauncherBinding;
        let dir = std::env::temp_dir().join(format!("afklink-game-only-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("a temp dir");
        let mut config = Config::load_or_create_at(dir.join("config.json")).expect("a config");
        config.set_game(Some(GameBinding::new(r"D:\Games\A\a.exe", "A")));
        let id = config.first_game().expect("a game").id().to_string();
        let steam = LauncherBinding {
            exe: r"C:\Steam\bin\cef\steamwebhelper.exe".into(),
            class: "SDL_app".into(),
            title: "A private title".into(),
            program: r"C:\Steam\steam.exe".into(),
        };
        config
            .edit_game(&id, GameEdit::Launcher(Some(steam)))
            .expect("picked");
        let shown = listed(&config);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            shown[0].launcher,
            Some(LauncherDto {
                path: r"C:\Steam\steam.exe".into(),
                name: "steam.exe".into(),
            })
        );
        let json = serde_json::to_string(&shown[0]).expect("serialised");
        assert!(!json.contains("private"), "{json}");
    }
}
