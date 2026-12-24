//! What the helper may do: the record the elevated setup writes beside the helper's exe, and the
//! rules both sides use to build and read it (paths, the owner's SID, the run level a launch exe
//! needs).

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::launch::Start;

/// The format of an earlier setup's record, for one game ([`Record`]): the app still reads it, the
/// helper does not.
pub const RECORD_FORMAT: u32 = 1;

/// Longest window class Win32 has (`GetClassNameW` buffers are 256 characters).
const MAX_CLASS_CHARS: usize = 256;

/// The level the helper's task runs at, and with it the game: Task Scheduler's `HighestAvailable`
/// or `LeastPrivilege`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunLevel {
    /// The launch exe asks for administrator (`requireAdministrator`, `highestAvailable`, or the
    /// compatibility layer `RUNASADMIN`): started without, Windows would show its elevation prompt
    /// on the secure desktop, which nobody can answer from afar.
    Highest,
    /// Everything else: the game runs as the owner's ordinary programs do.
    Lua,
}

impl RunLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Highest => "highest",
            Self::Lua => "lua",
        }
    }
}

/// `record.json`: written only by the elevated setup, after Windows' confirmation, into
/// `Program Files\AFKLink\GameHelper\<SID>` — administrators write there, users only read. The
/// helper reads nothing else to decide what to launch and which window is the game.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub format: u32,
    /// SHA-256 (lowercase hex) of the helper exe the setup installed with this record: which exe
    /// it is, for the logs. It changes with every build (the exe embeds the app's version), so the
    /// app does not judge the installation by it: [`Record::helper_revision`] does that.
    pub helper_sha256: String,
    /// The owner: the task runs in this account's session only.
    pub sid: String,
    /// What the helper starts — the game's own exe or its loader (`ScrydeGame.exe`), with no
    /// arguments, in its folder.
    pub launch_exe: String,
    /// The exe that owns the game's window (`ScrydeGame.bin`): with the class, what makes a window
    /// the game.
    pub window_exe: String,
    pub window_class: String,
    pub run_level: RunLevel,
    /// Why that level: the manifest's request and the compatibility layers, for the logs.
    pub run_level_why: String,
    /// When the setup wrote it, Unix ms.
    pub written_ms: u64,
    /// The priority the setup registered the task at ([`crate::TASK_PRIORITY`]). `None`: an older
    /// setup, which left Task Scheduler's default 7 — below normal; the app asks for the setup
    /// again over it, as over another build's helper. A field with a default: an older app
    /// skips it, and this one reads an older record without it.
    #[serde(default)]
    pub task_priority: Option<u8>,
    /// The revision of the helper installed with this record ([`crate::HELPER_REVISION`]): the app
    /// asks for the setup again («Нужно обновление») while it is not the one the app carries — an
    /// older or a newer one alike. `None`: a setup from before revisions, taken as 0, so asked
    /// once. A field with a default, as `task_priority`: an older app or helper skips it, and this
    /// one reads an older record without it.
    #[serde(default)]
    pub helper_revision: Option<u32>,
}

impl Record {
    /// Parse and check a record read from disk.
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        let record: Record =
            serde_json::from_slice(bytes).map_err(|e| format!("record.json unreadable: {e}"))?;
        if record.format != RECORD_FORMAT {
            return Err(format!(
                "record.json has format {}, this build reads {RECORD_FORMAT}",
                record.format
            ));
        }
        record.validate()?;
        Ok(record)
    }

    pub fn validate(&self) -> Result<(), String> {
        check_header(&self.sid, &self.helper_sha256)?;
        check_launch_exe(&self.launch_exe)?;
        check_path(&self.window_exe, "the game window's exe")?;
        check_class(&self.window_class)
    }

    /// The record as written to disk. An error is the caller's to log: no file is written then —
    /// never an empty one.
    pub fn to_json(&self) -> Result<String, String> {
        serde_json::to_string_pretty(self).map_err(|e| format!("the record not serialized: {e}"))
    }

    /// `path` is one of the game's two exes: what the helper counts as the game running (a loader
    /// that is still alive is the game starting, not the game missing).
    pub fn is_game_exe(&self, path: &str) -> bool {
        same_path(path, &self.launch_exe) || same_path(path, &self.window_exe)
    }

    /// `path` is the launch exe and not also the window exe: a loader, which may be patching before
    /// the game starts. A game that is its own launch exe has none.
    pub fn is_loader(&self, path: &str) -> bool {
        same_path(path, &self.launch_exe) && !same_path(path, &self.window_exe)
    }

    pub fn class_matches(&self, class: &str) -> bool {
        class.trim().eq_ignore_ascii_case(self.window_class.trim())
    }
}

/// The format of a record for every game of the list ([`GamesRecord`]).
pub const RECORD_FORMAT_GAMES: u32 = 2;
/// At most this many games, and windows of them all, in a record.
pub const GAMES_MAX: usize = 4;
const SLOTS_MAX: u32 = 12;

/// A game of a record: what makes a window its, how many clients it may have, the level
/// it needs (the task runs at the highest of the games' and their launchers'), and what the helper
/// starts for it — the game only when its rule is «Запускать игру», its launcher only when it is
/// «Открывать лаунчер» (one or the other). No names, no titles, no place in the owner's list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameEntry {
    pub window_exe: String,
    pub window_class: String,
    pub slots: u32,
    pub run_level: RunLevel,
    pub run_level_why: String,
    pub launch: Option<String>,
    /// Absent from a record without one: an earlier setup's record reads the same, and one
    /// written without a launcher is the bytes an earlier setup wrote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launcher: Option<LauncherEntry>,
}

impl GameEntry {
    /// The levels its programs need: the game's, and its launcher's.
    pub fn levels(&self) -> impl Iterator<Item = RunLevel> + '_ {
        std::iter::once(self.run_level).chain(self.launcher.as_ref().map(|l| l.run_level))
    }
}

/// A game's launcher (Steam, a game's own updater): the program the helper starts for the game,
/// at the level that program asks for, and its window — with the class, what makes a window the
/// launcher's. Never the game: its processes are not counted, waited for, closed, killed or
/// pinned as the game's.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LauncherEntry {
    /// Started with no arguments, in its folder.
    pub program: String,
    /// The exe that owns the launcher's window (Steam's `steamwebhelper.exe`).
    pub window_exe: String,
    pub window_class: String,
    pub run_level: RunLevel,
    pub run_level_why: String,
}

impl LauncherEntry {
    /// `path` is the exe of the launcher's window.
    pub fn is_window_exe(&self, path: &str) -> bool {
        same_path(path, &self.window_exe)
    }

    pub fn class_matches(&self, class: &str) -> bool {
        class.trim().eq_ignore_ascii_case(self.window_class.trim())
    }
}

/// `record.json`: as [`Record`], for every game, sorted by window exe and class.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GamesRecord {
    pub format: u32,
    pub helper_sha256: String,
    pub sid: String,
    pub written_ms: u64,
    #[serde(default)]
    pub task_priority: Option<u8>,
    #[serde(default)]
    pub helper_revision: Option<u32>,
    pub games: Vec<GameEntry>,
}

impl GamesRecord {
    /// Parse and check a record read from disk: format 2 only.
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        let record: Self =
            serde_json::from_slice(bytes).map_err(|e| format!("record.json unreadable: {e}"))?;
        record.validate()?;
        Ok(record)
    }

    /// Every rule at once: one entry that fails refuses the whole record.
    pub fn validate(&self) -> Result<(), String> {
        if self.format != RECORD_FORMAT_GAMES {
            return Err(format!("record.json has format {}", self.format));
        }
        check_header(&self.sid, &self.helper_sha256)?;
        check_games(&self.games)
    }

    /// The record as written to disk; an error is the caller's to log, and no file is written.
    pub fn to_json(&self) -> Result<String, String> {
        serde_json::to_string_pretty(self).map_err(|e| format!("the record not serialized: {e}"))
    }
}

/// The order a record keeps its games in: by window exe, then class.
fn order(game: &GameEntry) -> (String, String) {
    (
        normalized(&game.window_exe),
        game.window_class.to_lowercase(),
    )
}

/// Put games in a record's order.
pub fn sort_games(games: &mut [GameEntry]) {
    games.sort_by_key(order);
}

/// The games' part of [`GamesRecord::validate`]: what the setup checks of its arguments too.
pub fn check_games(games: &[GameEntry]) -> Result<(), String> {
    // Each at most the cap, the sum checked: a sum that wraps is never a small count.
    let slots = games.iter().try_fold(0u32, |sum, g| {
        (g.slots <= SLOTS_MAX).then(|| sum.checked_add(g.slots))?
    });
    if games.is_empty() || games.len() > GAMES_MAX || slots.is_none_or(|s| s > SLOTS_MAX) {
        return Err(format!(
            "{} games with {slots:?} windows in all",
            games.len()
        ));
    }
    for (i, game) in games.iter().enumerate() {
        check_path(&game.window_exe, "the game window's exe")?;
        check_class(&game.window_class)?;
        if let Some(exe) = &game.launch {
            check_launch_exe(exe)?;
        }
        if game.slots == 0 {
            return Err(format!("game {i} has no window"));
        }
        if let Some(launcher) = &game.launcher {
            if game.launch.is_some() {
                return Err(format!("game {i} has both a launch exe and a launcher"));
            }
            check_exe(&launcher.program, "the launcher's program")?;
            check_path(&launcher.window_exe, "the launcher window's exe")?;
            check_class(&launcher.window_class)?;
            // Its processes would be counted as a game's, and closed with it as hung.
            let exes = (launcher.program.clone(), Some(launcher.window_exe.clone()));
            if games
                .iter()
                .any(|g| share_program(&exes, &(g.window_exe.clone(), g.launch.clone())))
            {
                return Err(format!("game {i}'s launcher is a game's program"));
            }
        }
    }
    if !games.windows(2).all(|w| order(&w[0]) < order(&w[1])) {
        return Err("the games are not sorted by window exe and class".into());
    }
    for (i, a) in games.iter().enumerate() {
        for b in &games[i + 1..] {
            let program = |g: &GameEntry| (g.window_exe.clone(), g.launch.clone());
            if share_program(&program(a), &program(b)) {
                return Err(format!("two games share {}", file_name(&a.window_exe)));
            }
        }
    }
    Ok(())
}

/// Two games of one record share a program — the window exe or the launch exe (`None`: it does not
/// launch) of one is either of the other's: their processes would be counted as each other's.
pub fn share_program(a: &(String, Option<String>), b: &(String, Option<String>)) -> bool {
    let exes = |g: &(String, Option<String>)| -> Vec<String> {
        std::iter::once(&g.0).chain(&g.1).cloned().collect()
    };
    exes(a)
        .iter()
        .any(|x| exes(b).iter().any(|y| same_path(x, y)))
}

/// One game as the helper serves it: its window and exes in the fields of a [`Record`] (no launch
/// exe: its window exe, never started), its index in the record, its clients at most, and whether
/// the helper launches it — `Err` says why not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Served {
    pub record: Record,
    pub index: usize,
    pub slots: usize,
    pub launches: Result<(), String>,
    /// How its program is started from the task ([`Start::of`]).
    pub start: Start,
    /// Its launcher, and how that is started ([`Start::of`] at the launcher's own level).
    pub launcher: Option<(LauncherEntry, Start)>,
    /// The task's level: the highest of the record's games' and launchers' ([`task_level`]).
    pub task: RunLevel,
}

/// The record's only game, with one window: served as before places (the supervisor's `alone`).
pub fn alone(served: &[Served]) -> bool {
    matches!(served, [only] if only.slots == 1)
}

/// `record.json` as the helper reads it: its games. Anything else, a format-1 record among them,
/// or any entry that fails, is no record.
pub fn read_games(bytes: &[u8]) -> Result<Vec<Served>, String> {
    let all = GamesRecord::parse(bytes)?;
    let task = task_level(all.games.iter().flat_map(GameEntry::levels));
    let served = all.games.iter().enumerate().map(|(i, game)| Served {
        record: Record {
            format: RECORD_FORMAT,
            helper_sha256: all.helper_sha256.clone(),
            sid: all.sid.clone(),
            launch_exe: game
                .launch
                .clone()
                .unwrap_or_else(|| game.window_exe.clone()),
            window_exe: game.window_exe.clone(),
            window_class: game.window_class.clone(),
            run_level: game.run_level,
            run_level_why: game.run_level_why.clone(),
            written_ms: all.written_ms,
            task_priority: all.task_priority,
            helper_revision: all.helper_revision,
        },
        index: i,
        slots: game.slots as usize,
        launches: match &game.launch {
            None => Err("its rule is not «Запускать игру»".into()),
            Some(_) => Ok(()),
        },
        start: Start::of(task, game.run_level),
        task,
        launcher: game
            .launcher
            .as_ref()
            .map(|l| (l.clone(), Start::of(task, l.run_level))),
    });
    Ok(served.collect())
}

/// Both formats' owner SID and helper hash.
fn check_header(sid: &str, sha256: &str) -> Result<(), String> {
    if !valid_sid(sid) {
        return Err("the record's owner SID is invalid".into());
    }
    if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("the record's helper hash is not SHA-256 hex".into());
    }
    Ok(())
}

/// The level the helper's task runs at: the highest any game, or any game's launcher, needs.
pub fn task_level(levels: impl IntoIterator<Item = RunLevel>) -> RunLevel {
    if levels.into_iter().any(|l| l == RunLevel::Highest) {
        RunLevel::Highest
    } else {
        RunLevel::Lua
    }
}

/// An absolute path with no NUL: what a record or the setup's arguments may carry.
pub fn check_path(path: &str, what: &str) -> Result<(), String> {
    if path.is_empty() || path.contains('\0') || path.trim() != path {
        return Err(format!("{what}: not a usable path"));
    }
    if !Path::new(path).is_absolute() {
        return Err(format!("{what}: not an absolute path"));
    }
    Ok(())
}

/// The launch exe: an absolute path to an `.exe` — never a script, a shortcut or a command line.
pub fn check_launch_exe(path: &str) -> Result<(), String> {
    check_exe(path, "the launch exe")
}

/// A program the helper starts (`what`, for the error): as [`check_launch_exe`].
fn check_exe(path: &str, what: &str) -> Result<(), String> {
    check_path(path, what)?;
    if !path.to_ascii_lowercase().ends_with(".exe") {
        return Err(format!("{what} is not an .exe"));
    }
    Ok(())
}

pub fn check_class(class: &str) -> Result<(), String> {
    if class.trim().is_empty()
        || class.chars().count() > MAX_CLASS_CHARS
        || class.chars().any(char::is_control)
    {
        return Err("the window class is not usable".into());
    }
    Ok(())
}

/// A string SID (`S-1-5-21-…`) — the one thing that names the install directory and the task, so
/// nothing in it can step out of either.
pub fn valid_sid(sid: &str) -> bool {
    sid.len() < 185
        && sid.strip_prefix("S-1-").is_some_and(|rest| {
            !rest.is_empty()
                && rest
                    .split('-')
                    .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        })
}

/// Windows paths: case-insensitive, either slash a separator.
pub fn same_path(a: &str, b: &str) -> bool {
    normalized(a) == normalized(b)
}

fn normalized(path: &str) -> String {
    path.trim().replace('/', "\\").to_lowercase()
}

/// The file name at the end of a Windows path.
pub fn file_name(path: &str) -> &str {
    let path = path.trim();
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// The exe to launch when the owner chose none: the window's exe if it is an `.exe`; else an `.exe`
/// of the same name beside it (`ScrydeGame.bin` → `ScrydeGame.exe`, the loader that starts it,
/// for Scryde); else none — the owner has to pick one.
pub fn default_launch_exe(window_exe: &str, is_file: impl Fn(&Path) -> bool) -> Option<String> {
    let window_exe = window_exe.trim();
    if window_exe.is_empty() {
        return None;
    }
    if window_exe.to_ascii_lowercase().ends_with(".exe") {
        return Some(window_exe.to_string());
    }
    let sibling = Path::new(window_exe).with_extension("exe");
    is_file(&sibling).then(|| sibling.to_string_lossy().into_owned())
}

/* ── The level a launch exe needs ─────────────────────────────────────────────────────────── */

/// A manifest's `requestedExecutionLevel`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecutionLevel {
    AsInvoker,
    HighestAvailable,
    RequireAdministrator,
}

impl ExecutionLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AsInvoker => "asInvoker",
            Self::HighestAvailable => "highestAvailable",
            Self::RequireAdministrator => "requireAdministrator",
        }
    }
}

/// The text of an embedded manifest (`RT_MANIFEST` #1): UTF-8, or UTF-16 with its byte order mark.
pub fn manifest_text(bytes: &[u8]) -> String {
    match bytes {
        [0xFF, 0xFE, rest @ ..] => {
            let units: Vec<u16> = rest
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c))
                .collect();
            String::from_utf16_lossy(&units)
        }
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// The level a manifest asks for: `None` when it asks for none (Windows runs it as invoked).
/// Comments are skipped — Visual Studio's template lists every level inside one.
pub fn manifest_execution_level(manifest: &str) -> Result<Option<ExecutionLevel>, String> {
    let text = strip_comments(manifest);
    let lower = text.to_ascii_lowercase();
    let Some(at) = lower.find("requestedexecutionlevel") else {
        return Ok(None);
    };
    let tag_end = lower[at..].find('>').map_or(lower.len(), |end| at + end);
    let tag = &text[at..tag_end];
    let lower_tag = &lower[at..tag_end];
    let mut from = 0;
    while let Some(found) = lower_tag[from..].find("level") {
        let start = from + found;
        from = start + "level".len();
        // `level` as an attribute of its own, not the tail of the element's name.
        if !lower_tag[..start].ends_with(|c: char| c.is_ascii_whitespace()) {
            continue;
        }
        let rest = tag[from..].trim_start();
        let Some(rest) = rest.strip_prefix('=') else {
            continue;
        };
        let rest = rest.trim_start();
        let Some(quote) = rest.chars().next().filter(|c| *c == '"' || *c == '\'') else {
            return Err("the manifest's execution level is not quoted".into());
        };
        let value = &rest[1..];
        let Some(end) = value.find(quote) else {
            return Err("the manifest's execution level is not closed".into());
        };
        let value = value[..end].trim();
        return match value.to_ascii_lowercase().as_str() {
            "asinvoker" => Ok(Some(ExecutionLevel::AsInvoker)),
            "highestavailable" => Ok(Some(ExecutionLevel::HighestAvailable)),
            "requireadministrator" => Ok(Some(ExecutionLevel::RequireAdministrator)),
            _ => Err(format!("the manifest asks for an unknown level {value:?}")),
        };
    }
    Err("the manifest's requestedExecutionLevel has no level".into())
}

fn strip_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find("<!--") {
        out.push_str(&rest[..open]);
        match rest[open..].find("-->") {
            Some(close) => rest = &rest[open + close + 3..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

/// A compatibility-layers value (`AppCompatFlags\Layers`, «Запускать от имени администратора» in
/// the exe's properties) asks for administrator.
pub fn layers_require_admin(value: &str) -> bool {
    value
        .split_whitespace()
        .any(|layer| layer.eq_ignore_ascii_case("RUNASADMIN"))
}

/// The task's level for a launch exe, with why: administrator asked for, by the manifest or a
/// layer, is HIGHEST; anything else is LUA, so an ordinary game never runs as administrator.
pub fn run_level_for(
    manifest: Result<Option<ExecutionLevel>, &str>,
    layers: &[(String, String)],
) -> (RunLevel, String) {
    let manifest_says = match manifest {
        Ok(Some(level)) => format!("manifest {}", level.as_str()),
        Ok(None) => "no execution level in a manifest".to_string(),
        Err(e) => format!("manifest not read ({e})"),
    };
    let admin_layer = layers
        .iter()
        .find(|(_, value)| layers_require_admin(value))
        .map(|(place, value)| format!("compatibility layer {value:?} in {place}"));
    let level = match (manifest, &admin_layer) {
        (Ok(Some(ExecutionLevel::RequireAdministrator | ExecutionLevel::HighestAvailable)), _)
        | (_, Some(_)) => RunLevel::Highest,
        _ => RunLevel::Lua,
    };
    let why = match admin_layer {
        Some(layer) => format!("{manifest_says}; {layer}"),
        None => format!("{manifest_says}; no RUNASADMIN layer"),
    };
    (level, why)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "tests")]
pub(crate) mod tests {
    use super::*;

    /// Scryde's Lineage 2, for the tests here and the supervisor's.
    pub(crate) fn record() -> Record {
        Record {
            format: RECORD_FORMAT,
            helper_sha256: "ab".repeat(32),
            sid: "S-1-5-21-123-456-789-1001".into(),
            launch_exe: r"D:\Games\Scryde\Scryde\ScrydeGame.exe".into(),
            window_exe: r"D:\Games\Scryde\Scryde\ScrydeGame.bin".into(),
            window_class: "ScrydeGameUnrealWWindowsViewportWindow".into(),
            run_level: RunLevel::Highest,
            run_level_why: "manifest requireAdministrator; no RUNASADMIN layer".into(),
            written_ms: 1_790_000_000_000,
            task_priority: Some(crate::TASK_PRIORITY),
            helper_revision: Some(crate::HELPER_REVISION),
        }
    }

    #[test]
    fn a_record_round_trips_and_is_checked() {
        let r = record();
        assert_eq!(Record::parse(r.to_json().unwrap().as_bytes()).unwrap(), r);
        // An older setup's record has no task priority: read all the same, as `None`.
        let mut old: serde_json::Value = serde_json::from_str(&r.to_json().unwrap()).unwrap();
        old.as_object_mut().unwrap().remove("task_priority");
        assert_eq!(
            Record::parse(old.to_string().as_bytes()).unwrap(),
            Record {
                task_priority: None,
                ..record()
            }
        );
        // A record from before revisions has none: read all the same, as `None`.
        let mut old: serde_json::Value = serde_json::from_str(&r.to_json().unwrap()).unwrap();
        old.as_object_mut().unwrap().remove("helper_revision");
        assert_eq!(
            Record::parse(old.to_string().as_bytes()).unwrap(),
            Record {
                helper_revision: None,
                ..record()
            }
        );
        // A newer setup's record, with a field this build does not know: read all the same (an
        // app downgraded over a newer helper reads it, and asks for its own setup by revision).
        let mut newer: serde_json::Value = serde_json::from_str(&r.to_json().unwrap()).unwrap();
        newer
            .as_object_mut()
            .unwrap()
            .insert("a_later_field".into(), serde_json::json!({ "any": [1, 2] }));
        assert_eq!(Record::parse(newer.to_string().as_bytes()).unwrap(), r);
        for broken in [
            Record {
                format: 2,
                ..record()
            },
            Record {
                launch_exe: r"ScrydeGame.exe".into(),
                ..record()
            },
            Record {
                launch_exe: r"D:\Games\run.bat".into(),
                ..record()
            },
            Record {
                window_exe: "".into(),
                ..record()
            },
            Record {
                window_class: " ".into(),
                ..record()
            },
            Record {
                sid: "S-1-5-21/../x".into(),
                ..record()
            },
            Record {
                helper_sha256: "nothex".into(),
                ..record()
            },
        ] {
            assert!(
                Record::parse(serde_json::to_vec(&broken).unwrap().as_slice()).is_err(),
                "{broken:?}"
            );
        }
        assert!(Record::parse(b"{\"format\":1}").is_err());
        assert!(Record::parse(b"not json").is_err());
    }

    #[test]
    fn the_loader_and_the_window_exe_are_both_the_game() {
        let r = record();
        assert!(r.is_game_exe(r"d:/games/scryde/scryde/scrydegame.EXE"));
        assert!(r.is_game_exe(r"D:\Games\Scryde\Scryde\ScrydeGame.bin"));
        assert!(!r.is_game_exe(r"C:\Other\ScrydeGame.bin"));
        assert!(r.is_loader(r"d:/games/scryde/scryde/scrydegame.EXE"));
        assert!(!r.is_loader(r"D:\Games\Scryde\Scryde\ScrydeGame.bin"));
        // A game that is its own launch exe has no loader.
        let own = Record {
            launch_exe: r"C:\Games\Plain\game.exe".into(),
            window_exe: r"C:\Games\Plain\game.exe".into(),
            ..record()
        };
        assert!(own.is_game_exe(r"C:\Games\Plain\game.exe"));
        assert!(!own.is_loader(r"C:\Games\Plain\game.exe"));
        assert!(r.class_matches("scrydegameunrealwwindowsviewportwindow"));
        assert!(!r.class_matches("NSplashWnd"));
    }

    #[test]
    fn a_sid_cannot_step_out_of_its_task_or_directory() {
        assert!(valid_sid("S-1-5-21-123-456-789-1001"));
        for invalid in [
            "",
            "S-1-",
            "S-1-5/../../",
            "S-1-5-21-",
            "S-1-5-21\" extra",
            "S-1-5-21;command",
            "s-1-5-21",
        ] {
            assert!(!valid_sid(invalid), "{invalid}");
        }
    }

    #[test]
    fn the_default_launch_exe_is_the_window_exe_or_its_loader() {
        let none = |_: &Path| false;
        let loader = |p: &Path| p == Path::new(r"D:\Games\Scryde\Scryde\ScrydeGame.exe");
        assert_eq!(
            default_launch_exe(r"C:\Games\Plain\game.EXE", none).as_deref(),
            Some(r"C:\Games\Plain\game.EXE")
        );
        assert_eq!(
            default_launch_exe(r"D:\Games\Scryde\Scryde\ScrydeGame.bin", loader).as_deref(),
            Some(r"D:\Games\Scryde\Scryde\ScrydeGame.exe")
        );
        assert_eq!(
            default_launch_exe(r"D:\Games\Scryde\Scryde\ScrydeGame.bin", none),
            None
        );
        assert_eq!(default_launch_exe("", loader), None);
    }

    #[test]
    fn the_manifest_decides_the_level() {
        let manifest = |level: &str| {
            format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security><requestedPrivileges>
      <requestedExecutionLevel uiAccess="false" level = '{level}' />
    </requestedPrivileges></security>
  </trustInfo>
</assembly>"#
            )
        };
        assert_eq!(
            manifest_execution_level(&manifest("requireAdministrator")),
            Ok(Some(ExecutionLevel::RequireAdministrator))
        );
        assert_eq!(
            manifest_execution_level(&manifest("highestAvailable")),
            Ok(Some(ExecutionLevel::HighestAvailable))
        );
        assert_eq!(
            manifest_execution_level(&manifest("asInvoker")),
            Ok(Some(ExecutionLevel::AsInvoker))
        );
        assert!(manifest_execution_level(&manifest("root")).is_err());
        // Visual Studio's template: every level inside a comment, the real one after it.
        let template = r#"<assembly><!-- UAC Manifest Options
            <requestedExecutionLevel  level="requireAdministrator" uiAccess="false" />
            <requestedExecutionLevel  level="highestAvailable" uiAccess="false" />
          --><ms_asmv3:requestedExecutionLevel level="asInvoker" uiAccess="false"/></assembly>"#;
        assert_eq!(
            manifest_execution_level(template),
            Ok(Some(ExecutionLevel::AsInvoker))
        );
        // Common Controls only: no level asked.
        assert_eq!(
            manifest_execution_level(
                "<assembly><dependency><dependentAssembly/></dependency></assembly>"
            ),
            Ok(None)
        );
        // UTF-16 with its byte order mark, as some linkers write it.
        let utf16: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain(
                manifest("requireAdministrator")
                    .encode_utf16()
                    .flat_map(u16::to_le_bytes),
            )
            .collect();
        assert_eq!(
            manifest_execution_level(&manifest_text(&utf16)),
            Ok(Some(ExecutionLevel::RequireAdministrator))
        );
    }

    #[test]
    fn the_level_is_highest_only_when_administrator_is_asked_for() {
        let none: Vec<(String, String)> = Vec::new();
        assert_eq!(
            run_level_for(Ok(Some(ExecutionLevel::RequireAdministrator)), &none).0,
            RunLevel::Highest
        );
        assert_eq!(
            run_level_for(Ok(Some(ExecutionLevel::HighestAvailable)), &none).0,
            RunLevel::Highest
        );
        assert_eq!(
            run_level_for(Ok(Some(ExecutionLevel::AsInvoker)), &none).0,
            RunLevel::Lua
        );
        assert_eq!(run_level_for(Ok(None), &none).0, RunLevel::Lua);
        assert_eq!(run_level_for(Err("no resources"), &none).0, RunLevel::Lua);
        let layer = vec![("HKCU".to_string(), "~ RUNASADMIN WIN8RTM".to_string())];
        let (level, why) = run_level_for(Ok(None), &layer);
        assert_eq!(level, RunLevel::Highest);
        assert!(why.contains("RUNASADMIN") && why.contains("HKCU"), "{why}");
        let other = vec![("HKLM".to_string(), "~ HIGHDPIAWARE".to_string())];
        assert_eq!(run_level_for(Ok(None), &other).0, RunLevel::Lua);
    }

    fn games() -> GamesRecord {
        let entry = |dir: &str, slots, level, launch: bool| GameEntry {
            window_exe: format!(r"D:\Games\{dir}\game.bin"),
            window_class: "GameWindow".into(),
            slots,
            run_level: level,
            run_level_why: "test".into(),
            launch: launch.then(|| format!(r"D:\Games\{dir}\game.exe")),
            launcher: None,
        };
        GamesRecord {
            format: RECORD_FORMAT_GAMES,
            helper_sha256: "ab".repeat(32),
            sid: "S-1-5-21-123-456-789-1001".into(),
            written_ms: 1,
            task_priority: Some(crate::TASK_PRIORITY),
            helper_revision: Some(crate::HELPER_REVISION),
            games: vec![
                entry("A", 2, RunLevel::Highest, true),
                entry("B", 1, RunLevel::Highest, false),
                entry("C", 1, RunLevel::Lua, true),
            ],
        }
    }

    fn read(record: &GamesRecord) -> Result<Vec<Served>, String> {
        read_games(serde_json::to_string(record).unwrap().as_bytes())
    }

    /// A record is its games, indexed in its order, each launched only by its rule and never below
    /// the task's level. A format-1 record is no record for this helper: the setup writes format 2.
    #[test]
    fn a_record_is_its_games_and_a_format_1_one_is_none() {
        assert!(read_games(record().to_json().unwrap().as_bytes()).is_err());
        let all = read(&games()).unwrap();
        let indices: Vec<usize> = all.iter().map(|g| g.index).collect();
        assert_eq!(indices, [0, 1, 2], "no index past the record's games");
        assert_eq!((all[0].slots, &all[0].launches), (2, &Ok(())));
        assert_eq!(all[0].record.launch_exe, r"D:\Games\A\game.exe");
        // No «Запускать игру»: never started; its window exe stands for its launch exe.
        assert!(all[1].launches.is_err());
        assert_eq!(all[1].record.launch_exe, all[1].record.window_exe);
        assert!(!all[1].record.is_loader(&all[1].record.launch_exe));
        // Ordinary, under a task that runs as administrator: launched with the shell's token; an
        // administrator game, and an ordinary one under an ordinary task, as the task.
        assert_eq!(
            (&all[2].launches, all[2].start),
            (&Ok(()), Start::Unelevated)
        );
        assert_eq!(all[0].start, Start::AsTask);
        assert!(!alone(&all));
        let mut lua_only = games();
        lua_only.games = vec![games().games[2].clone()];
        let lua = read(&lua_only).unwrap();
        assert!(alone(&lua), "one game with one window");
        let mut two = lua_only.clone();
        two.games[0].slots = 2;
        assert!(!alone(&read(&two).unwrap()), "one game with two windows");
        assert_eq!((&lua[0].launches, lua[0].start), (&Ok(()), Start::AsTask));
    }

    fn steam(level: RunLevel) -> LauncherEntry {
        LauncherEntry {
            program: r"C:\Program Files (x86)\Steam\steam.exe".into(),
            window_exe: r"C:\Program Files (x86)\Steam\bin\cef\steamwebhelper.exe".into(),
            window_class: "SDL_app".into(),
            run_level: level,
            run_level_why: "test".into(),
        }
    }

    /// Game B (no launch exe) with a launcher at `level`.
    fn with_launcher(level: RunLevel) -> GamesRecord {
        let mut record = games();
        record.games[1].launcher = Some(steam(level));
        record
    }

    /// A launcher round-trips; a record without one is written without the field — the bytes an
    /// earlier setup wrote — and an earlier setup's record reads as one without.
    #[test]
    fn a_launcher_round_trips_and_is_absent_from_a_record_without_one() {
        let record = with_launcher(RunLevel::Lua);
        let json = record.to_json().unwrap();
        assert_eq!(GamesRecord::parse(json.as_bytes()).unwrap(), record);
        let plain = games().to_json().unwrap();
        assert!(!plain.contains("launcher"), "{plain}");
        assert_eq!(GamesRecord::parse(plain.as_bytes()).unwrap(), games());
        let served = read(&record).unwrap();
        assert_eq!(
            served[1].launcher.as_ref().map(|(l, _)| l),
            Some(&steam(RunLevel::Lua))
        );
        assert!(served[0].launcher.is_none() && served[2].launcher.is_none());
        // Its game is still not launched by the helper, and its programs are never the game's.
        assert!(served[1].launches.is_err());
        for exe in [
            &steam(RunLevel::Lua).program,
            &steam(RunLevel::Lua).window_exe,
        ] {
            assert!(!served[1].record.is_game_exe(exe) && !served[1].record.is_loader(exe));
        }
    }

    /// The task runs at the highest of the games' and the launchers' levels; each program is
    /// started at its own: an ordinary launcher under an administrator task with the shell's
    /// token, an administrator launcher as the task — which lifts the task, and the ordinary
    /// games with it go with the shell's token.
    #[test]
    fn a_launcher_is_started_at_its_own_level_and_lifts_the_task() {
        let ordinary = read(&with_launcher(RunLevel::Lua)).unwrap();
        assert_eq!(ordinary[1].launcher.as_ref().unwrap().1, Start::Unelevated);
        let mut lua = with_launcher(RunLevel::Highest);
        lua.games = vec![lua.games[1].clone(), lua.games[2].clone()];
        lua.games[0].run_level = RunLevel::Lua;
        let admin = read(&lua).unwrap();
        assert_eq!(admin[0].task, RunLevel::Highest);
        assert_eq!(admin[0].launcher.as_ref().unwrap().1, Start::AsTask);
        assert_eq!(
            (admin[0].start, admin[1].start),
            (Start::Unelevated, Start::Unelevated)
        );
        lua.games[0].launcher = Some(steam(RunLevel::Lua));
        let none = read(&lua).unwrap();
        assert_eq!(none[0].task, RunLevel::Lua);
        assert_eq!(none[0].launcher.as_ref().unwrap().1, Start::AsTask);
    }

    /// A launcher beside a launch exe, with a path or class the record refuses, or that is one of
    /// a game's programs, refuses the whole record.
    #[test]
    fn a_bad_launcher_refuses_the_whole_record() {
        let bad: Vec<fn(&mut LauncherEntry)> = vec![
            |l| l.program = "steam.exe".into(),
            |l| l.program = r"C:\Steam\steam.bat".into(),
            |l| l.program = String::new(),
            |l| l.window_exe = r"bin\steamwebhelper.exe".into(),
            |l| l.window_exe = r" C:\Steam\x.exe".into(),
            |l| l.window_class = " ".into(),
            |l| l.window_class = "a\u{7}b".into(),
            |l| l.window_exe = r"D:\Games\B\game.bin".into(),
            |l| l.program = r"d:\games\a\GAME.EXE".into(),
        ];
        for (i, spoil) in bad.into_iter().enumerate() {
            let mut record = with_launcher(RunLevel::Lua);
            spoil(record.games[1].launcher.as_mut().unwrap());
            assert!(read(&record).is_err(), "case {i}");
        }
        let mut both = with_launcher(RunLevel::Lua);
        both.games[1].launch = Some(r"D:\Games\B\game.exe".into());
        assert!(read(&both).is_err(), "a launch exe and a launcher");
        assert!(read(&with_launcher(RunLevel::Lua)).is_ok());
    }

    /// One entry that fails refuses the whole record: no game is served from it.
    #[test]
    fn one_bad_entry_refuses_the_whole_record() {
        let bad: Vec<fn(&mut GamesRecord)> = vec![
            |r| r.games[2].window_class = String::new(),
            |r| r.games[0].launch = Some(r"D:\Games\A\game.cmd".into()),
            |r| r.games[1].slots = 0,
            |r| r.games[0].slots = 11,
            // 4294967295 + 1 + 1 wraps to 1 in a release build: refused, not one window.
            |r| r.games[0].slots = u32::MAX,
            |r| r.games.clear(),
            |r| {
                r.games.extend(games().games.into_iter().map(|mut g| {
                    g.window_exe = g.window_exe.replace("Games", "More");
                    g.launch = None;
                    g
                }))
            },
            |r| r.games.swap(0, 1),
            |r| r.games[1].launch = Some(r"D:\Games\A\game.exe".into()),
            |r| r.games[2].launch = Some(r"D:\Games\B\GAME.BIN".into()),
            |r| r.sid = "S-1-5-21-1-..\\x".into(),
            |r| r.format = 3,
        ];
        for (i, spoil) in bad.into_iter().enumerate() {
            let mut record = games();
            spoil(&mut record);
            assert!(read(&record).is_err(), "case {i}");
        }
        assert!(read(&games()).is_ok());
    }
}
