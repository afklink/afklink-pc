//! The «Только игра» game list in config.json (`games`), and the single-game keys it replaced.
//!
//! # The model
//!
//! `games` is the owner's list of games, in his order. Each entry ([`GameEntry`]):
//!
//! - `id` — a random identifier of the game ([`new_id`]: 16 characters of `[A-Za-z0-9_-]`, 96 bits
//!   from the OS), drawn when the game is added. It never goes on the wire: a viewer knows a game
//!   by its position.
//! - the binding (`exe_path`, `window_class`, `display_name`): today's [`GameBinding`], flattened.
//! - `name` — the name the owner typed for it ([`GameEdit::Name`]); never derived from a window
//!   title or a file name.
//! - `rule` — what the PC does when the game's window is closed: `none`, `launch` or `launcher`
//!   ([`GameRule`]). Free-form text like `lang`: a rule a newer build adds reads as `none` and is
//!   written back. `launcher` is set only once the game has a usable launcher binding.
//! - `launcher` — the launcher window the owner picked for the rule `launcher` ([`LauncherBinding`]):
//!   absent until picked; kept when the rule changes, so picking the rule again finds it. One that
//!   cannot be read, or cannot be used ([`LauncherBinding::unusable`]), is no launcher: the place
//!   stays closed, black, and nothing is opened.
//! - `launch_exe`, `launch_learned` — the launch exe the owner chose and the one learned from the
//!   game's parent process, as the single-game keys had them.
//! - `offer_launch` — the main view offers this game's «Если окно закрыто» once: set when the owner
//!   chooses the game, gone for good at the first answer ([`Config::settle_launch_offer`]).
//! - `windows` — the game's window places, `[{id, name?}]`, at least one.
//!
//! Caps, as the places contract's: [`GAMES_MAX`] games, [`GAME_WINDOWS_MAX`] window places in all.
//!
//! # Changing the list
//!
//! A game is added by [`Config::add_game`] and changed by its id through [`Config::edit_game`]:
//! the one place a change is checked against the caps and the list ([`Refused`]). The single-game
//! setters (`set_game`, `set_game_helper`, `set_game_launch_*`) change game 1 as they always did;
//! `set_game` and [`GameEdit::Program`] share one rule for another binding ([`rebind`]).
//!
//! # Migration and precedence
//!
//! With `games` in the file, the list is the truth: the single-game keys are not read. Without it
//! (a file from before the list, or one an older build saved — it drops `games`), game 1 is built
//! from the keys at load ([`Config::settle_games`]): fresh ids, one window place, rule `launch`
//! exactly when `game_helper` is on, the launch exes as they were; saved once.
//!
//! # The mirror
//!
//! The single-game keys (`game`, `game_helper`, `game_launch_exe`, `game_launch_learned`) are
//! write-only here: every change and every load writes them from game 1 ([`Config::mirror`]), so an
//! older build that loads the file shows the same game with the same autostart. The invariant:
//! `game_helper == (game 1's rule == "launch")`; a rule this build does not know mirrors `false`,
//! and a build that adds a rule must do the same — `launcher` does. With an empty list, none of the
//! four is written: no path of a removed game stays in the file.
//!
//! # Reading
//!
//! The list never stops a load: `games` is read as a JSON value, then as the list. A value that is
//! not one — a wrong type anywhere, an id missing, malformed or used twice — makes the list
//! unreadable ([`GamesRead::Unreadable`]): no game, no launch, black frames under «Только игра»;
//! the value is written back as read until the owner chooses a game on the PC. Keys this build does
//! not know and entries past the caps are ignored (one info line) and gone on its next save. A game
//! with no window place gets one.

use std::sync::Mutex;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use super::Config;
use crate::game::GameBinding;
use crate::sync::lock;

#[cfg(test)]
mod tests;

/// Games in the list, at most (the contract's `PLACE_LIMITS.gamesMax`).
pub const GAMES_MAX: usize = 4;
/// Window places of all games together, at most (`PLACE_LIMITS.gamePlacesMax`).
pub const GAME_WINDOWS_MAX: usize = 12;
/// The length of an id this build draws (`PLACE_LIMITS.windowIdMax`), and the longest it reads.
pub const ID_LEN: usize = 16;

/// What the PC does when a game's window is closed (the contract's `GAME_RULES`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameRule {
    /// Nothing: the place says the game is not running.
    None,
    /// The game helper launches the game (its launch exe), as «Запускать игру автоматически» did.
    Launch,
    /// A closed place shows the launcher window the owner picked ([`LauncherBinding`]), and the
    /// game helper opens the launcher when none is there; the person starts the game from it.
    Launcher,
}

impl GameRule {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Launch => "launch",
            Self::Launcher => "launcher",
        }
    }
}

/// The launcher window the owner picked on the PC for the rule `launcher`: the program and class
/// of that window and its title at the pick — the launcher window is exactly one visible window of
/// that program and class with that title (game-only-list §6) — and the program the game helper
/// starts to open it (`program`: the window's own program, or its parent's for a store's client).
///
/// Its title and paths never go into a log line or onto the wire: no `Debug` of its fields.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LauncherBinding {
    /// The full path of the exe that owns the launcher's window.
    pub exe: String,
    /// The window's class.
    pub class: String,
    /// The window's title when the owner picked it.
    pub title: String,
    /// The full path of the program the game helper starts to open the launcher.
    pub program: String,
}

impl std::fmt::Debug for LauncherBinding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LauncherBinding { .. }")
    }
}

/// The longest window class a binding holds (Win32's own limit: 256).
const CLASS_MAX_CHARS: usize = 256;

impl LauncherBinding {
    /// The launcher's window as a game binding — its program and class — for the window table's
    /// match ([`GameBinding::exe_matches`], [`GameBinding::class_matches`]).
    pub fn window(&self) -> GameBinding {
        GameBinding::new(&self.exe, &self.class)
    }

    /// Whether `title` is the title the owner picked: compared in memory, exactly.
    pub fn title_is(&self, title: &str) -> bool {
        !title.is_empty() && title == self.title
    }

    /// Why this binding cannot be used for the game bound to `game`, if it cannot: an empty or
    /// broken part, or the game's own window. Never says a value. The paths themselves are checked
    /// by the game helper's record, which refuses a program that is not an absolute `.exe`.
    pub fn unusable(&self, game: &GameBinding) -> Option<&'static str> {
        if self.exe.trim().is_empty() {
            Some("the launcher window's exe is empty")
        } else if self.class.trim().is_empty()
            || self.class.chars().count() > CLASS_MAX_CHARS
            || self.class.chars().any(char::is_control)
        {
            Some("the launcher window's class is empty or not usable")
        } else if self.title.trim().is_empty() {
            Some("the launcher window's title is empty")
        } else if self.program.trim().is_empty() {
            Some("the launcher's program is empty")
        } else if game.exe_matches(&self.exe) && game.class_matches(&self.class) {
            Some("the launcher window is the game's own window")
        } else {
            None
        }
    }
}

/// `launcher` as config.json has it: anything but a launcher binding reads as none (and is gone at
/// the next save), so a broken one never makes the whole list unreadable. Said once, at warn, with
/// no value of the file.
fn lenient_launcher<'de, D: Deserializer<'de>>(d: D) -> Result<Option<LauncherBinding>, D::Error> {
    let Some(raw) = Option::<Value>::deserialize(d)? else {
        return Ok(None);
    };
    let read = serde_json::from_value(raw).ok();
    if read.is_none() {
        tracing::warn!(
            "config: a game's launcher window cannot be read: no launcher for it (its places stay \
             closed, black, and nothing is opened); gone at the next save"
        );
    }
    Ok(read)
}

fn rule_none() -> String {
    GameRule::None.as_str().to_string()
}

/// One window place of a game.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameWindowSlot {
    id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
}

impl GameWindowSlot {
    fn fresh() -> Self {
        Self {
            id: new_id(),
            name: None,
        }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }
}

/// One game of the list. Changed only through [`Config`]'s setters, which keep the single-game
/// keys mirroring the first one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameEntry {
    id: String,
    #[serde(flatten)]
    binding: GameBinding,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(default = "rule_none")]
    rule: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    launch_exe: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    launch_learned: Option<String>,
    #[serde(default)]
    windows: Vec<GameWindowSlot>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_launcher"
    )]
    launcher: Option<LauncherBinding>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    offer_launch: bool,
}

impl GameEntry {
    /// A game the owner has just chosen: [`Self::fresh`], with the launch offered.
    fn chosen(binding: GameBinding) -> Self {
        Self {
            offer_launch: true,
            ..Self::fresh(binding, GameRule::None)
        }
    }

    /// A game just added: fresh ids, one window place, no name, no launch exe.
    fn fresh(binding: GameBinding, rule: GameRule) -> Self {
        Self {
            id: new_id(),
            binding,
            name: None,
            rule: rule.as_str().to_string(),
            launch_exe: None,
            launch_learned: None,
            windows: vec![GameWindowSlot::fresh()],
            launcher: None,
            offer_launch: false,
        }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn binding(&self) -> &GameBinding {
        &self.binding
    }

    /// The name the owner typed; never a title or a file name.
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// The rule for a closed window; one this build does not know reads as [`GameRule::None`].
    pub fn rule(&self) -> GameRule {
        match self.rule.as_str() {
            "launch" => GameRule::Launch,
            "launcher" => GameRule::Launcher,
            _ => GameRule::None,
        }
    }

    /// The launcher window the owner picked, as stored — usable or not (the desktop app shows it).
    pub fn launcher_binding(&self) -> Option<&LauncherBinding> {
        self.launcher.as_ref()
    }

    /// The launcher the rule `launcher` goes by — the one decision of it: the game's rule is
    /// `launcher` and its binding is usable ([`LauncherBinding::unusable`]). `None` otherwise — no
    /// launcher: the place stays closed, black, and nothing is opened.
    pub fn launcher(&self) -> Option<&LauncherBinding> {
        self.launcher
            .as_ref()
            .filter(|l| self.rule() == GameRule::Launcher && l.unusable(&self.binding).is_none())
    }

    pub fn launch_exe(&self) -> Option<&str> {
        self.launch_exe.as_deref()
    }

    pub fn launch_learned(&self) -> Option<&str> {
        self.launch_learned.as_deref()
    }

    /// The owner chose this game and has not answered whether to launch it.
    pub fn offers_launch(&self) -> bool {
        self.offer_launch
    }

    pub fn windows(&self) -> &[GameWindowSlot] {
        &self.windows
    }
}

/// The mark a session left on the game it was on ([`Config::game_mark`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameMark {
    /// The game's id in the list.
    pub game: String,
    pub kind: GameMarkKind,
    /// When the session ended, Unix ms: a process of the game started later takes the mark off.
    pub at: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GameMarkKind {
    /// Closed, with the rule `none`.
    Closed,
    /// The PC gave up launching it, or opening its launcher.
    Failed,
}

/// A game's rule with what choosing another takes off: its offer and its mark
/// ([`Config::rule_before`]).
#[derive(Debug, Clone)]
pub struct RuleBefore {
    rule: GameRule,
    offered: bool,
    mark: Option<GameMark>,
}

/// The list as this build can use it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GamesRead<'a> {
    /// The games, in the owner's order (maybe none).
    List(&'a [GameEntry]),
    /// `games` is there and cannot be read as a list: no game is shown and none launched.
    Unreadable,
}

/// One change of a game of the list, by [`Config::edit_game`]. The desktop app's window sends it as
/// it is (`{"kind": "add_window"}`, …), all but the rule and the launch exe: those go through the
/// game helper's setup.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GameEdit {
    /// Bind it to another window ([`rebind`]); the binding is made as [`GameBinding::new`] makes it.
    Program {
        exe_path: String,
        window_class: String,
    },
    /// The name the owner typed; blank is no name.
    Name {
        name: Option<String>,
    },
    #[serde(skip_deserializing)]
    Rule(GameRule),
    /// The launch exe the owner chose.
    #[serde(skip_deserializing)]
    LaunchExe(Option<String>),
    /// The launcher window the owner picked, or none ([`Config::set_launcher`]).
    #[serde(skip_deserializing)]
    Launcher(Option<LauncherBinding>),
    AddWindow,
    RemoveWindow {
        window: String,
    },
    /// A window's name; blank is no name.
    NameWindow {
        window: String,
        name: Option<String>,
    },
    /// Take it off the list.
    Remove,
}

impl GameEdit {
    /// What the change is, for the log: never a name or a path.
    pub fn what(&self) -> &'static str {
        match self {
            Self::Program { .. } => "a game bound to another window",
            Self::Name { .. } => "a game renamed",
            Self::Rule(_) => "a game's rule for a closed window changed",
            Self::LaunchExe(_) => "a game's launch exe chosen",
            Self::Launcher(Some(_)) => "a game's launcher window picked",
            Self::Launcher(None) => "a game's launcher window forgotten",
            Self::AddWindow => "a window added to a game",
            Self::RemoveWindow { .. } => "a window removed from a game",
            Self::NameWindow { .. } => "a game's window renamed",
            Self::Remove => "a game removed",
        }
    }
}

/// Why a change of the list was not made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// The program is the game with this id already: one entry per window exe, as the game
    /// helper's record has them.
    InList(String),
    /// Anything else, in a few words for the log.
    Other(&'static str),
}

/// A name as stored: trimmed, and none when blank.
fn named(name: Option<String>) -> Option<String> {
    name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty())
}

/// `slot` set to `value`; true when that changed it.
fn replace<T: PartialEq>(slot: &mut T, value: T) -> bool {
    let changed = *slot != value;
    *slot = value;
    changed
}

/// The `games` key as loaded.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) enum GameList {
    /// Not in the file: [`Config::settle_games`] builds the list from the single-game keys.
    #[default]
    Absent,
    Read(Vec<GameEntry>),
    /// Kept as read and written back so.
    Unreadable(Value),
}

/// What loading the list did, for the binaries to log once their log exists: config.json is read
/// before it ([`Config::games_loaded`], [`GamesLoaded::log`]). Never written to the file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GamesLoaded {
    /// The list was built from the single-game keys, game 1 with this rule.
    pub migrated: Option<GameRule>,
    /// The migrated game had a launch exe the owner chose, and one learned.
    pub launch_chosen: bool,
    pub launch_learned: bool,
    /// The list cannot be read, and why (a fixed category, never a value of the file).
    pub unreadable: Option<&'static str>,
    /// Keys of entries and window places this build does not read.
    pub unknown_keys: usize,
    /// Games past [`GAMES_MAX`].
    pub games_past_cap: usize,
    /// Window places past [`GAME_WINDOWS_MAX`].
    pub windows_past_cap: usize,
    /// Games that had no window place and got one.
    pub windows_drawn: usize,
}

impl GamesLoaded {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// The lines of this load: the migration and the counts at info, an unreadable list at warn.
    pub fn log(&self) {
        if let Some(rule) = self.migrated {
            tracing::info!(
                rule = rule.as_str(),
                launch_chosen = self.launch_chosen,
                launch_learned = self.launch_learned,
                "config: the game list was built from the single-game keys (a file from before the \
                 list, or one an older build saved); rule {} because the autostart switch was {}",
                rule.as_str(),
                if rule == GameRule::Launch { "on" } else { "off" }
            );
        }
        if let Some(why) = self.unreadable {
            tracing::warn!(
                why,
                "config: the game list cannot be read: no game is shown and none launched (black \
                 frames under «Только игра»); kept as written until the owner chooses a game"
            );
        }
        if self.unknown_keys + self.games_past_cap + self.windows_past_cap + self.windows_drawn > 0
        {
            tracing::info!(
                unknown_keys = self.unknown_keys,
                games_past_cap = self.games_past_cap,
                windows_past_cap = self.windows_past_cap,
                windows_drawn = self.windows_drawn,
                "config: game list: what this build does not know or holds past its caps is \
                 ignored and goes at its next save; a game with no window place got one"
            );
        }
    }
}

/// The `games` key: the list, and what reading and settling it did ([`GamesLoaded`]; a window
/// place drawn means the file must be written, or the next load draws another).
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct GameField {
    pub(super) list: GameList,
    pub(super) loaded: GamesLoaded,
}

impl GameField {
    pub(super) fn empty() -> Self {
        Self {
            list: GameList::Read(Vec::new()),
            loaded: GamesLoaded::default(),
        }
    }

    /// Nothing to write: no list, or an empty one.
    pub(super) fn writes_nothing(&self) -> bool {
        match &self.list {
            GameList::Absent => true,
            GameList::Read(games) => games.is_empty(),
            GameList::Unreadable(_) => false,
        }
    }
}

impl Serialize for GameField {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match &self.list {
            GameList::Absent => s.serialize_none(),
            GameList::Read(games) => games.serialize(s),
            GameList::Unreadable(raw) => raw.serialize(s),
        }
    }
}

impl<'de> Deserialize<'de> for GameField {
    /// Never fails on a JSON value: see the module's «Reading».
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(match Option::<Value>::deserialize(d)? {
            None | Some(Value::Null) => Self::default(),
            Some(raw) => read_list(raw),
        })
    }
}

/// The keys of an entry and of a window place this build reads.
const ENTRY_KEYS: &[&str] = &[
    "id",
    "exe_path",
    "window_class",
    "display_name",
    "name",
    "rule",
    "launch_exe",
    "launch_learned",
    "windows",
    "launcher",
    "offer_launch",
];
const SLOT_KEYS: &[&str] = &["id", "name"];

/// `raw` read as the list, by the rules of the module's «Reading».
fn read_list(raw: Value) -> GameField {
    let unreadable = |raw: Value, why: &'static str| GameField {
        list: GameList::Unreadable(raw),
        loaded: GamesLoaded {
            unreadable: Some(why),
            ..GamesLoaded::default()
        },
    };
    let mut games = match serde_json::from_value::<Vec<GameEntry>>(raw.clone()) {
        Ok(games) => games,
        // serde's message can quote the value (a path, a name): only its category is said.
        Err(e) => {
            let why = match e.classify() {
                serde_json::error::Category::Data => {
                    "not a list of games: a wrong type or a missing id, exe path or class"
                }
                _ => "not a list of games",
            };
            return unreadable(raw, why);
        }
    };
    let mut ids: Vec<&str> = Vec::new();
    for id in games
        .iter()
        .flat_map(|g| std::iter::once(&g.id).chain(g.windows.iter().map(|w| &w.id)))
    {
        if !is_id(id) {
            return unreadable(raw, "an id is not a valid one");
        }
        if ids.contains(&id.as_str()) {
            return unreadable(raw, "an id is used twice");
        }
        ids.push(id);
    }
    let unknown = unknown_keys(&raw);
    let all_games = games.len();
    let all_windows: usize = games.iter().map(|g| g.windows.len()).sum();
    games.truncate(GAMES_MAX);
    // Every game keeps its first window place; the others go in list order while there is room.
    let mut room = GAME_WINDOWS_MAX.saturating_sub(games.len());
    for game in &mut games {
        let extra = game.windows.len().saturating_sub(1).min(room);
        room -= extra;
        game.windows.truncate(1 + extra);
    }
    let kept_windows: usize = games.iter().map(|g| g.windows.len()).sum();
    let mut windows_drawn = 0;
    for game in games.iter_mut().filter(|g| g.windows.is_empty()) {
        game.windows.push(GameWindowSlot::fresh());
        windows_drawn += 1;
    }
    GameField {
        loaded: GamesLoaded {
            unknown_keys: unknown,
            games_past_cap: all_games - games.len(),
            windows_past_cap: all_windows - kept_windows,
            windows_drawn,
            ..GamesLoaded::default()
        },
        list: GameList::Read(games),
    }
}

/// Keys of entries and window places this build does not read, counted.
fn unknown_keys(raw: &Value) -> usize {
    let count = |v: &Value, known: &[&str]| {
        v.as_object().map_or(0, |o| {
            o.keys().filter(|k| !known.contains(&k.as_str())).count()
        })
    };
    raw.as_array().map_or(0, |games| {
        games
            .iter()
            .map(|g| {
                count(g, ENTRY_KEYS)
                    + g["windows"]
                        .as_array()
                        .map_or(0, |w| w.iter().map(|s| count(s, SLOT_KEYS)).sum())
            })
            .sum()
    })
}

/// An id this build accepts: 1..=[`ID_LEN`] characters of `[A-Za-z0-9_-]`, none of the names
/// JavaScript gives objects (the contract's `PLACE_ID_PATTERN`, at the length the agent sends).
pub fn is_id(id: &str) -> bool {
    (1..=ID_LEN).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        && !matches!(id, "__proto__" | "constructor" | "prototype")
}

/// A fresh id: [`ID_LEN`] characters of `[A-Za-z0-9_-]` from 12 random bytes of the OS.
pub fn new_id() -> String {
    use base64::Engine as _;
    let mut bytes = [0u8; 12];
    getrandom::getrandom(&mut bytes).expect("OS RNG");
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// Make `change` of what the main view's line about a game goes by — the mark, a game's offer — and
/// save it when it changed anything (`why`: what for). Holds the config's lock across the file's
/// write, as every save does: never on the async runtime, and with no other lock held.
pub fn change_game_line(
    config: &Mutex<Config>,
    why: &str,
    change: impl FnOnce(&mut Config) -> bool,
) -> bool {
    let mut c = lock(config);
    let was = c.game_mark.as_ref().map(|m| m.kind);
    let changed = change(&mut c);
    tracing::debug!(
        changed,
        from = ?was,
        to = ?c.game_mark.as_ref().map(|m| m.kind),
        why,
        "config: the main view's line about a game: its mark"
    );
    if changed {
        if let Err(e) = c.save() {
            tracing::warn!(
                "the main view's line about a game not saved to config.json: {e:#}; in force until \
                 exit"
            );
        }
    }
    changed
}

impl Config {
    /// The single-game keys written from game 1 (see the module's «The mirror»).
    fn mirror(&mut self) {
        let GameList::Read(games) = &self.games.list else {
            return;
        };
        match games.first() {
            Some(first) => {
                self.game = Some(first.binding.clone());
                self.game_helper = first.rule() == GameRule::Launch;
                self.game_launch_exe = first.launch_exe.clone();
                self.game_launch_learned = first.launch_learned.clone();
            }
            None => {
                self.game = None;
                self.game_helper = false;
                self.game_launch_exe = None;
                self.game_launch_learned = None;
            }
        }
    }

    /// What this load did to the game list, when it did anything worth a line: config.json is read
    /// before the binaries' log exists, so they log it ([`GamesLoaded::log`]) on their first lines.
    pub fn games_loaded(&self) -> Option<&GamesLoaded> {
        (!self.games.loaded.is_empty()).then_some(&self.games.loaded)
    }

    /// The list as this build reads it.
    pub fn games(&self) -> GamesRead<'_> {
        match &self.games.list {
            GameList::Read(games) => GamesRead::List(games),
            GameList::Absent => GamesRead::List(&[]),
            GameList::Unreadable(_) => GamesRead::Unreadable,
        }
    }

    /// The first game — the one every reader of the single game goes by. `None`: no game, or the
    /// list is unreadable.
    pub fn first_game(&self) -> Option<&GameEntry> {
        match &self.games.list {
            GameList::Read(games) => games.first(),
            _ => None,
        }
    }

    /// The game «Только игра» shows: game 1's binding (`None`: black frames, never the desktop).
    pub fn game(&self) -> Option<&GameBinding> {
        self.first_game().map(GameEntry::binding)
    }

    /// «Запускать игру автоматически»: game 1's rule is `launch`.
    pub fn game_helper(&self) -> bool {
        self.first_game()
            .is_some_and(|g| g.rule() == GameRule::Launch)
    }

    /// The launch exe the owner chose for game 1.
    pub fn game_launch_exe(&self) -> Option<&str> {
        self.first_game().and_then(GameEntry::launch_exe)
    }

    /// The launch exe learned for game 1.
    pub fn game_launch_learned(&self) -> Option<&str> {
        self.first_game().and_then(GameEntry::launch_learned)
    }

    fn first_mut(&mut self) -> Option<&mut GameEntry> {
        match &mut self.games.list {
            GameList::Read(games) => games.first_mut(),
            _ => None,
        }
    }

    /// Bind game 1, or remove it with `None` (the next game becomes game 1). The same exe and
    /// class keep its ids and name; another binding gets fresh ids and no name. The rule stays;
    /// another exe forgets the launch exes (each said with its path, as before the list). A game
    /// added to an empty list has rule `none`. An unreadable list is given up for the owner's
    /// choice. True when anything changed.
    pub fn set_game(&mut self, binding: Option<GameBinding>) -> bool {
        let mut changed = self.given_up();
        let GameList::Read(games) = &mut self.games.list else {
            unreachable!("made readable above");
        };
        match (games.is_empty(), binding) {
            (true, None) => {}
            (false, Some(binding)) => match rebind(games, 0, binding) {
                Ok(true) => changed = true,
                Ok(false) => return changed,
                // Not two games of one program: the helper's record cannot hold them.
                Err(why) => {
                    tracing::warn!(
                        ?why,
                        "config: game 1 not bound: another game is this program"
                    );
                    return changed;
                }
            },
            (true, Some(binding)) => {
                games.push(GameEntry::chosen(binding));
                tracing::debug!("config: game 1 added with fresh ids, rule none");
                changed = true;
            }
            (false, None) => {
                let mut removed = games.remove(0);
                forget_launch(&mut removed);
                tracing::debug!(left = games.len(), "config: game 1 removed");
                changed = true;
            }
        }
        self.mirror();
        changed
    }

    /// Turn game 1's autostart on or off (its rule: `launch` or `none`). Nothing without a game.
    /// True when it changed.
    pub fn set_game_helper(&mut self, on: bool) -> bool {
        if self.game_helper() == on {
            return false;
        }
        let Some(first) = self.first_mut() else {
            tracing::debug!(on, "config: no game, so no autostart to switch");
            return false;
        };
        first.rule = if on { GameRule::Launch } else { GameRule::None }
            .as_str()
            .to_string();
        self.mirror();
        true
    }

    /// Set the launch exe the owner chose for game 1; the one it had is returned. Nothing without a
    /// game.
    pub fn set_game_launch_exe(&mut self, exe: Option<String>) -> Option<String> {
        let was = std::mem::replace(&mut self.first_mut()?.launch_exe, exe);
        self.mirror();
        was
    }

    /// Set the launch exe learned for game 1, as [`Self::set_game_launch_exe`].
    pub fn set_game_launch_learned(&mut self, exe: Option<String>) -> Option<String> {
        let was = std::mem::replace(&mut self.first_mut()?.launch_learned, exe);
        self.mirror();
        was
    }

    /// The list made one to change, for the owner's choice: none becomes empty, and an unreadable
    /// one is given up (true then).
    fn given_up(&mut self) -> bool {
        if matches!(self.games.list, GameList::Read(_)) {
            return false;
        }
        let unreadable = matches!(self.games.list, GameList::Unreadable(_));
        if unreadable {
            tracing::warn!("config: the unreadable game list is given up for the owner's choice");
        }
        self.games.list = GameList::Read(Vec::new());
        unreadable
    }

    /// The game with id `id`, and its position in the list.
    pub fn game_by_id(&self, id: &str) -> Option<(usize, &GameEntry)> {
        match &self.games.list {
            GameList::Read(games) => games.iter().enumerate().find(|(_, g)| g.id == id),
            _ => None,
        }
    }

    /// Add the game of `binding` at the end of the list: rule `none`, one window, fresh ids; its id
    /// is returned. An unreadable list is given up for it, as by [`Self::set_game`]. Refused: a
    /// binding that matches nothing, an exe already in the list ([`Refused::InList`]), or a cap.
    pub fn add_game(&mut self, binding: GameBinding) -> Result<String, Refused> {
        if let Some(why) = binding.unusable() {
            return Err(Refused::Other(why));
        }
        self.given_up();
        let GameList::Read(games) = &mut self.games.list else {
            unreachable!("made readable above");
        };
        if let Some(listed) = games
            .iter()
            .find(|g| g.binding.exe_matches(&binding.exe_path))
        {
            return Err(Refused::InList(listed.id.clone()));
        }
        if games.len() >= GAMES_MAX {
            return Err(Refused::Other("the list holds the most games it may"));
        }
        if games.iter().map(|g| g.windows.len()).sum::<usize>() >= GAME_WINDOWS_MAX {
            return Err(Refused::Other("the games hold the most windows they may"));
        }
        let game = GameEntry::chosen(binding);
        let id = game.id.clone();
        games.push(game);
        tracing::debug!(
            games = games.len(),
            "config: a game added with fresh ids, rule none"
        );
        self.mirror();
        Ok(id)
    }

    /// Change the game with id `game`; true when anything changed. Refused: an unreadable list, an
    /// id not in it, a cap, a game's only window removed, another game's exe
    /// ([`Refused::InList`]), a binding that matches nothing. Removing game 1 makes the next one
    /// game 1, and the single-game keys follow it ([`Self::mirror`]); removing the only game leaves
    /// the list empty, as on a fresh install, and clears them.
    pub fn edit_game(&mut self, game: &str, edit: GameEdit) -> Result<bool, Refused> {
        let GameList::Read(games) = &mut self.games.list else {
            return Err(Refused::Other("the game list cannot be read"));
        };
        let Some(at) = games.iter().position(|g| g.id == game) else {
            return Err(Refused::Other("no game with this id"));
        };
        let windows: usize = games.iter().map(|g| g.windows.len()).sum();
        let what = edit.what();
        let changed = match edit {
            GameEdit::Program {
                exe_path,
                window_class,
            } => {
                let binding = GameBinding::new(&exe_path, &window_class);
                if let Some(why) = binding.unusable() {
                    return Err(Refused::Other(why));
                }
                rebind(games, at, binding)?
            }
            GameEdit::Name { name } => replace(&mut games[at].name, named(name)),
            // A rule this build does not know reads as `none`, and is left as written for it.
            GameEdit::Rule(rule) if games[at].rule() == rule => false,
            // The launcher rule only with a launcher the game can use.
            GameEdit::Rule(GameRule::Launcher)
                if games[at]
                    .launcher
                    .as_ref()
                    .is_none_or(|l| l.unusable(&games[at].binding).is_some()) =>
            {
                return Err(Refused::Other(
                    "the launcher rule needs a usable launcher window picked first",
                ));
            }
            GameEdit::Rule(rule) => {
                games[at].rule = rule.as_str().to_string();
                games[at].offer_launch = false;
                if self.game_mark.as_ref().is_some_and(|m| m.game == game) {
                    tracing::debug!("config: the game's mark is gone: its rule changed");
                    self.game_mark = None;
                }
                true
            }
            GameEdit::LaunchExe(exe) => replace(&mut games[at].launch_exe, exe),
            GameEdit::Launcher(Some(launcher)) => {
                if let Some(why) = launcher.unusable(&games[at].binding) {
                    return Err(Refused::Other(why));
                }
                replace(&mut games[at].launcher, Some(launcher))
            }
            GameEdit::Launcher(None) => replace(&mut games[at].launcher, None),
            GameEdit::AddWindow => {
                if windows >= GAME_WINDOWS_MAX {
                    return Err(Refused::Other("the games hold the most windows they may"));
                }
                games[at].windows.push(GameWindowSlot::fresh());
                true
            }
            GameEdit::RemoveWindow { window } => {
                let slots = &mut games[at].windows;
                let Some(i) = slots.iter().position(|w| w.id == window) else {
                    return Err(Refused::Other("no window with this id"));
                };
                if slots.len() == 1 {
                    return Err(Refused::Other("a game keeps one window at least"));
                }
                slots.remove(i);
                true
            }
            GameEdit::NameWindow { window, name } => {
                let Some(slot) = games[at].windows.iter_mut().find(|w| w.id == window) else {
                    return Err(Refused::Other("no window with this id"));
                };
                replace(&mut slot.name, named(name))
            }
            GameEdit::Remove => {
                games.remove(at);
                if games.is_empty() {
                    tracing::debug!("config: the game removed was the last one: the list is empty");
                }
                true
            }
        };
        tracing::debug!(
            position = at + 1,
            "config: {what}{}",
            if changed { "" } else { ": nothing to change" }
        );
        if changed {
            self.mirror();
        }
        Ok(changed)
    }

    /// The mark the last sessions left ([`GameMark`]).
    pub fn game_mark(&self) -> Option<&GameMark> {
        self.game_mark.as_ref()
    }

    /// The rule of the game with id `game` as it is now, for [`Self::undo_rule`].
    pub fn rule_before(&self, game: &str) -> Option<RuleBefore> {
        let (_, g) = self.game_by_id(game)?;
        Some(RuleBefore {
            rule: g.rule(),
            offered: g.offer_launch,
            mark: self.game_mark.clone().filter(|m| m.game == game),
        })
    }

    /// A change of the rule of the game with id `game` did not happen: the rule `before` it, the
    /// offer and the mark back — but not over a mark written since.
    pub fn undo_rule(&mut self, game: &str, before: RuleBefore) -> Result<(), Refused> {
        let since = self.game_mark.clone();
        self.edit_game(game, GameEdit::Rule(before.rule))?;
        if let GameList::Read(games) = &mut self.games.list {
            for g in games.iter_mut().filter(|g| g.id == game) {
                g.offer_launch = before.offered;
            }
        }
        self.game_mark = since.or(before.mark);
        Ok(())
    }

    /// Mark the listed game with id `game`, in place of any mark before — closed only under the
    /// rule `none`, whether or not another rule can be carried out. True when that changed it.
    pub fn mark_game(&mut self, game: &str, kind: GameMarkKind, at: u64) -> bool {
        let Some((_, listed)) = self.game_by_id(game) else {
            return false;
        };
        if kind == GameMarkKind::Closed && listed.rule() != GameRule::None {
            return false;
        }
        let mark = GameMark {
            game: game.to_string(),
            kind,
            at,
        };
        replace(&mut self.game_mark, Some(mark))
    }

    /// Take the mark off the game with id `game`. True when it had one.
    pub fn clear_game_mark(&mut self, game: &str) -> bool {
        self.game_mark.take_if(|m| m.game == game).is_some()
    }

    /// The owner answered the offer to launch the game with id `game`: never offered again. True
    /// when it was offered.
    pub fn settle_launch_offer(&mut self, game: &str) -> bool {
        let GameList::Read(games) = &mut self.games.list else {
            return false;
        };
        games
            .iter_mut()
            .find(|g| g.id == game)
            .is_some_and(|g| std::mem::take(&mut g.offer_launch))
    }

    /// Pick the launcher window of the game with id `game` for the rule `launcher`, or forget it
    /// (`None`; under the rule the game then has no launcher: its places stay closed, black, and
    /// nothing is opened — [`GameEntry::launcher`]). A binding that cannot be used is refused
    /// ([`LauncherBinding::unusable`]). True when it changed. The rule is set apart, by
    /// [`GameEdit::Rule`], and only once the game has a usable launcher.
    pub fn set_launcher(
        &mut self,
        game: &str,
        launcher: Option<LauncherBinding>,
    ) -> Result<bool, Refused> {
        self.edit_game(game, GameEdit::Launcher(launcher))
    }

    /// The list made what this build goes by, once per load: built from the single-game keys when
    /// the file has none (see the module's «Migration and precedence»), the keys written from game 1
    /// again. Saved when the list was built or an id drawn, so the next load changes nothing.
    pub(super) fn settle_games(&mut self) {
        // Logged by the binaries once their log exists (`games_loaded`): not here.
        let mut changed = self.games.loaded.windows_drawn > 0;
        match &self.games.list {
            GameList::Unreadable(_) => return,
            GameList::Read(_) => {}
            GameList::Absent => {
                let mut games = Vec::new();
                if let Some(binding) = self.game.clone() {
                    let rule = if self.game_helper {
                        GameRule::Launch
                    } else {
                        GameRule::None
                    };
                    let mut game = GameEntry::fresh(binding, rule);
                    game.launch_exe = self.game_launch_exe.clone();
                    game.launch_learned = self.game_launch_learned.clone();
                    self.games.loaded.migrated = Some(rule);
                    self.games.loaded.launch_chosen = game.launch_exe.is_some();
                    self.games.loaded.launch_learned = game.launch_learned.is_some();
                    games.push(game);
                    changed = true;
                }
                self.games.list = GameList::Read(games);
            }
        }
        self.mirror();
        if changed {
            // In force for this run either way; not saved only means the migration repeats.
            if let Err(e) = self.save() {
                tracing::warn!("config: the settled game list not saved: {e:#}");
            }
        }
    }
}

/// The game at `at` bound to `binding` — the rule of [`Config::set_game`] and
/// [`GameEdit::Program`]. Another game's exe is refused ([`Refused::InList`]). The same binding
/// changes nothing; another exe forgets the launch exes; another exe or class is another game:
/// fresh ids, no names, one window. The rule stays. True when anything changed.
fn rebind(games: &mut [GameEntry], at: usize, binding: GameBinding) -> Result<bool, Refused> {
    if let Some((_, other)) = games
        .iter()
        .enumerate()
        .find(|(i, g)| *i != at && g.binding.exe_matches(&binding.exe_path))
    {
        return Err(Refused::InList(other.id.clone()));
    }
    let game = &mut games[at];
    if game.binding == binding {
        return Ok(false);
    }
    if !game.binding.exe_matches(&binding.exe_path) {
        forget_launch(game);
        // Another program is another game: its launcher is not this one's.
        if game.launcher.take().is_some() {
            tracing::debug!(
                rule_was_launcher = game.rule() == GameRule::Launcher,
                "config: the game's launcher window is forgotten: another game"
            );
        }
        if game.rule() == GameRule::Launcher {
            game.rule = GameRule::None.as_str().to_string();
        }
        game.offer_launch = game.rule() == GameRule::None;
    }
    if !(game.binding.exe_matches(&binding.exe_path)
        && game.binding.class_matches(&binding.window_class))
    {
        game.id = new_id();
        game.name = None;
        game.windows = vec![GameWindowSlot::fresh()];
        tracing::debug!("config: the game is bound to another game: fresh ids, no name");
    }
    game.binding = binding;
    Ok(true)
}

/// The launch exes of `game` forgotten: another game's exe is bound in its place. Each said with
/// its path, as the single-game keys' forgetting always was.
fn forget_launch(game: &mut GameEntry) {
    if let Some(launch) = game.launch_exe.take() {
        tracing::info!(
            launch = %launch,
            "the launch exe chosen for the last game is forgotten: another game"
        );
    }
    if let Some(learned) = game.launch_learned.take() {
        tracing::info!(
            learned = %learned,
            "the launch exe learned for the last game is forgotten: another game"
        );
    }
}
