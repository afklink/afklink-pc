//! The game list: its round trip, the migration from the single-game keys, the mirror an older
//! build reads, the precedence when an older build wrote the file, and the lenient read.

use std::path::PathBuf;

use serde_json::{json, Value};

use super::super::{Saved, WHOLE_WRITES};
use super::*;
use crate::game::CaptureMode;

/// A config.json path of its own under the temp dir, removed on drop.
struct TempConfig(PathBuf);

impl TempConfig {
    fn with(contents: &Value) -> Self {
        let dir = std::env::temp_dir().join(format!("afklink-games-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let path = dir.join("config.json");
        std::fs::write(&path, serde_json::to_string_pretty(contents).unwrap()).expect("write");
        Self(path)
    }

    fn text(&self) -> String {
        std::fs::read_to_string(&self.0).expect("read")
    }

    fn json(&self) -> Value {
        serde_json::from_str(&self.text()).expect("json")
    }

    fn write(&self, value: &Value) {
        std::fs::write(&self.0, serde_json::to_string_pretty(value).unwrap()).expect("write");
    }

    /// Load it, counting the writes the load made.
    fn load(&self) -> (Config, u32) {
        WHOLE_WRITES.with(|n| n.set(0));
        let cfg = Config::load_or_create_at(self.0.clone()).expect("loads");
        (cfg, WHOLE_WRITES.with(|n| n.get()))
    }
}

impl Drop for TempConfig {
    fn drop(&mut self) {
        if let Some(dir) = self.0.parent() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

const EXE: &str = r"D:\Games\Scryde\Scryde\ScrydeGame.bin";
const CLASS: &str = "ScrydeGameUnrealWWindowsViewportWindow";
const CHOSEN: &str = r"D:\Games\Scryde\Scryde\ScrydeGame.exe";
const LEARNED: &str = r"D:\Games\Scryde\Launcher.exe";

/// A config.json as a build before the list wrote it, with `extra` keys added.
fn old_file(extra: Value) -> Value {
    let mut base = json!({
        "device_id": "843eda6a-0000-4000-8000-000000000000",
        "server_url": "wss://example.test/ws/agent",
        "name": "PC",
        "lang": "ru",
        "autostart": true
    });
    for (k, v) in extra.as_object().expect("an object") {
        base[k] = v.clone();
    }
    base
}

fn game_key() -> Value {
    json!({ "exe_path": EXE, "window_class": CLASS, "display_name": "ScrydeGame.bin" })
}

fn binding() -> GameBinding {
    GameBinding::new(EXE, CLASS)
}

fn list(cfg: &Config) -> &[GameEntry] {
    match cfg.games() {
        GamesRead::List(games) => games,
        GamesRead::Unreadable => panic!("the list is unreadable"),
    }
}

/// The single-game keys as a build before the list reads them: its `Config`'s game fields, same
/// types and defaults, every other key ignored.
#[derive(Debug, serde::Deserialize, PartialEq)]
struct OldReader {
    #[serde(default)]
    game_only: bool,
    #[serde(default)]
    game_helper: bool,
    #[serde(default)]
    game_launch_exe: Option<String>,
    #[serde(default)]
    game_launch_learned: Option<String>,
    #[serde(default)]
    game: Option<GameBinding>,
}

fn old_reader(tmp: &TempConfig) -> OldReader {
    serde_json::from_str(&tmp.text()).expect("an older build parses the new file")
}

/// What an older build sees equals the first game of the list.
fn assert_mirrors(tmp: &TempConfig, cfg: &Config) {
    let old = old_reader(tmp);
    let first = cfg.first_game();
    assert_eq!(old.game.as_ref(), first.map(GameEntry::binding), "game");
    if let Some(first) = first {
        assert_eq!(
            old.game_helper,
            first.rule() == GameRule::Launch,
            "game_helper"
        );
        assert_eq!(
            old.game_launch_exe.as_deref(),
            first.launch_exe(),
            "launch exe"
        );
        assert_eq!(
            old.game_launch_learned.as_deref(),
            first.launch_learned(),
            "learned launch exe"
        );
    }
    assert_eq!(old.game_only, cfg.game_only);
}

fn assert_fresh_ids(entry: &GameEntry) {
    assert!(
        is_id(entry.id()) && entry.id().len() == ID_LEN,
        "{}",
        entry.id()
    );
    assert_eq!(entry.windows().len(), 1);
    let w = entry.windows()[0].id();
    assert!(is_id(w) && w.len() == ID_LEN, "{w}");
    assert_ne!(entry.id(), w);
}

/* ── Round trip ───────────────────────────────────────────────────────────────────────────────── */
/* ── Round trip ───────────────────────────────────────────────────────────────────────────────── */

#[test]
fn the_list_round_trips_with_names_rules_windows_and_launch_exes() {
    let games = json!([
        {
            "id": "gameAAAAAAAAAAAA", "exe_path": EXE, "window_class": CLASS,
            "display_name": "ScrydeGame.bin", "name": "Основа", "rule": "launch",
            "launch_exe": CHOSEN, "launch_learned": LEARNED,
            "windows": [{ "id": "winAAAAAAAAAAAAA", "name": "Бафер" }, { "id": "win2" }]
        },
        {
            "id": "gameB", "exe_path": r"C:\Other\other.exe", "window_class": "Other",
            "display_name": "", "rule": "none", "windows": [{ "id": "winB" }]
        }
    ]);
    let file = old_file(json!({
        "game_only": true, "game_helper": true, "game_launch_exe": CHOSEN,
        "game_launch_learned": LEARNED, "game": game_key(), "games": games
    }));
    let tmp = TempConfig::with(&file);
    let (cfg, writes) = tmp.load();
    assert_eq!(writes, 0, "a readable list is not written at load");
    let read = list(&cfg);
    assert_eq!(read.len(), 2);
    assert_eq!(read[0].id(), "gameAAAAAAAAAAAA");
    assert_eq!(read[0].name(), Some("Основа"));
    assert_eq!(read[0].rule(), GameRule::Launch);
    assert_eq!(read[0].launch_exe(), Some(CHOSEN));
    assert_eq!(read[0].launch_learned(), Some(LEARNED));
    assert_eq!(read[0].windows().len(), 2);
    assert_eq!(read[0].windows()[0].name(), Some("Бафер"));
    assert_eq!(read[1].rule(), GameRule::None);
    assert_eq!(cfg.save(), Saved::Written);
    assert_eq!(tmp.json()["games"], games, "written back as read");
    let (again, writes) = tmp.load();
    assert_eq!(writes, 0);
    assert_eq!(list(&again), read);
}

#[test]
fn a_game_bound_and_changed_through_the_setters_round_trips() {
    let tmp = TempConfig::with(&old_file(json!({})));
    let (mut cfg, _) = tmp.load();
    assert!(!cfg.set_game_helper(true), "no game, no autostart");
    assert!(cfg.set_game(Some(binding())));
    assert!(
        !cfg.set_game(Some(binding())),
        "the same game again changes nothing"
    );
    assert_eq!(cfg.first_game().map(GameEntry::rule), Some(GameRule::None));
    assert!(cfg.set_game_helper(true));
    assert_eq!(cfg.set_game_launch_exe(Some(CHOSEN.into())), None);
    assert_eq!(cfg.save(), Saved::Written);
    assert_mirrors(&tmp, &cfg);
    let (again, writes) = tmp.load();
    assert_eq!(writes, 0);
    assert_eq!(list(&again), list(&cfg));
    assert_fresh_ids(&list(&again)[0]);
    assert_eq!(
        again.first_game().map(GameEntry::rule),
        Some(GameRule::Launch)
    );
}

/* ── Migration ────────────────────────────────────────────────────────────────────────────────── */

/// Migrate `extra` (a file from before the list) and check what every migration shares: one write,
/// one game with fresh ids and no name, the launch keys moved in, the same keys for an older build,
/// and nothing more on the next load. The first game's rule is returned.
fn migrate(extra: Value) -> (Config, GameRule) {
    let before = old_file(extra);
    let tmp = TempConfig::with(&before);
    let old_before: OldReader = serde_json::from_value(before.clone()).unwrap();
    let (cfg, writes) = tmp.load();
    assert_eq!(writes, 1, "the migration is written once");
    let games = list(&cfg);
    assert_eq!(games.len(), 1);
    let game = &games[0];
    assert_fresh_ids(game);
    assert_eq!(game.binding(), &binding());
    assert_eq!(game.name(), None, "a migrated game has no name");
    assert_eq!(game.launch_exe(), old_before.game_launch_exe.as_deref());
    assert_eq!(
        game.launch_learned(),
        old_before.game_launch_learned.as_deref()
    );
    assert_eq!(
        old_reader(&tmp),
        old_before,
        "an older build reads the same as before"
    );
    let text = tmp.text();
    let (again, writes) = tmp.load();
    assert_eq!(writes, 0, "a migrated file is not written again");
    assert_eq!(tmp.text(), text);
    assert_eq!(list(&again), games);
    let rule = game.rule();
    (cfg, rule)
}

#[test]
fn autostart_on_with_a_chosen_exe_migrates_to_launch() {
    let (cfg, rule) = migrate(json!({
        "game_only": true, "game_helper": true, "game_launch_exe": CHOSEN, "game": game_key()
    }));
    assert_eq!(rule, GameRule::Launch);
    assert!(cfg.game_helper());
    assert_eq!(cfg.game_launch_exe(), Some(CHOSEN));
}

#[test]
fn autostart_on_with_a_learned_exe_migrates_to_launch() {
    let (cfg, rule) = migrate(json!({
        "game_only": true, "game_helper": true, "game_launch_learned": LEARNED, "game": game_key()
    }));
    assert_eq!(rule, GameRule::Launch);
    assert_eq!(cfg.game_launch_learned(), Some(LEARNED));
    assert_eq!(cfg.game_launch_exe(), None);
}

/// No launch exe stored: today's build guesses one beside the game's exe and starts it.
#[test]
fn autostart_on_with_a_guessed_exe_migrates_to_launch() {
    let (cfg, rule) = migrate(json!({
        "game_only": true, "game_helper": true, "game": game_key()
    }));
    assert_eq!(rule, GameRule::Launch);
    assert_eq!(
        (cfg.game_launch_exe(), cfg.game_launch_learned()),
        (None, None)
    );
}

#[test]
fn autostart_off_migrates_to_none_and_keeps_the_launch_exes() {
    let (cfg, rule) = migrate(json!({
        "game_only": true, "game_launch_exe": CHOSEN, "game_launch_learned": LEARNED,
        "game": game_key()
    }));
    assert_eq!(rule, GameRule::None);
    assert!(!cfg.game_helper());
    assert_eq!(
        cfg.game_launch_exe(),
        Some(CHOSEN),
        "kept for when it is turned on"
    );
}

#[test]
fn a_game_without_the_helper_migrates_to_none() {
    let (cfg, rule) = migrate(json!({ "game": game_key() }));
    assert_eq!(rule, GameRule::None);
    assert_eq!(CaptureMode::from_config(&cfg), CaptureMode::Monitor);
}

/// No game: an empty list and nothing written. A switch left on with no game is no autostart.
#[test]
fn no_game_migrates_to_an_empty_list_without_a_write() {
    let tmp = TempConfig::with(&old_file(json!({ "game_helper": true })));
    let text = tmp.text();
    let (cfg, writes) = tmp.load();
    assert_eq!(writes, 0);
    assert_eq!(tmp.text(), text);
    assert_eq!(cfg.games(), GamesRead::List(&[]));
    assert!(!cfg.game_helper());
    assert_eq!(cfg.save(), Saved::Written);
    assert!(
        !tmp.text().contains("\"games\""),
        "an empty list is not written"
    );
}

#[test]
fn game_only_on_with_no_game_is_black_frames_and_an_empty_list() {
    let tmp = TempConfig::with(&old_file(json!({ "game_only": true })));
    let (cfg, writes) = tmp.load();
    assert_eq!(writes, 0);
    assert_eq!(cfg.games(), GamesRead::List(&[]));
    assert_eq!(
        CaptureMode::from_config(&cfg),
        CaptureMode::GameWindow { binding: None }
    );
}

/// A migration and a log-level repair in one load: each fix writes once, two in all.
#[test]
fn a_migration_and_a_log_level_repair_write_twice_in_all() {
    let tmp = TempConfig::with(&old_file(
        json!({ "log_level": "warn", "game": game_key() }),
    ));
    let (cfg, writes) = tmp.load();
    assert_eq!(writes, 2);
    assert_eq!(cfg.log_level.as_deref(), Some("info"));
    assert_eq!(list(&cfg).len(), 1);
    assert_eq!(tmp.load().1, 0);
}

/* ── Precedence and the mirror ────────────────────────────────────────────────────────────────── */

#[test]
fn every_save_mirrors_the_first_game_for_an_older_build() {
    let tmp = TempConfig::with(&old_file(json!({ "game_only": true })));
    let (mut cfg, _) = tmp.load();
    let steps: [&dyn Fn(&mut Config); 6] = [
        &|c| assert!(c.set_game(Some(binding()))),
        &|c| assert!(c.set_game_helper(true)),
        &|c| assert!(c.set_game_launch_learned(Some(LEARNED.into())).is_none()),
        &|c| assert!(c.set_game_launch_exe(Some(CHOSEN.into())).is_none()),
        &|c| assert!(c.set_game(Some(GameBinding::new(EXE, "AnotherClass")))),
        &|c| assert!(c.set_game(Some(GameBinding::new(r"C:\Other\other.exe", "Other")))),
    ];
    for step in steps {
        step(&mut cfg);
        assert_eq!(cfg.save(), Saved::Written);
        assert_mirrors(&tmp, &cfg);
    }
    let old = old_reader(&tmp);
    assert!(
        old.game_helper && old.game_only,
        "the rule stays across a change of game"
    );
    assert_eq!((old.game_launch_exe, old.game_launch_learned), (None, None));
    // Cleared: an older build sees no game.
    cfg.set_game(None);
    assert_eq!(cfg.save(), Saved::Written);
    assert_eq!(old_reader(&tmp).game, None);
    assert!(!tmp.text().contains("\"games\""));
}

/// An older build saved the file: it dropped `games` and wrote its keys. The list is built from
/// them again — the same game, new ids.
#[test]
fn a_file_an_older_build_saved_is_migrated_again() {
    let tmp = TempConfig::with(&old_file(json!({
        "game_only": true, "game_helper": true, "game": game_key()
    })));
    let (cfg, _) = tmp.load();
    let first = list(&cfg)[0].clone();
    let mut file = tmp.json();
    file.as_object_mut().unwrap().remove("games");
    file["game_helper"] = json!(false);
    tmp.write(&file);
    let (again, writes) = tmp.load();
    assert_eq!(writes, 1);
    let game = &list(&again)[0];
    assert_eq!(game.binding(), first.binding());
    assert_eq!(game.rule(), GameRule::None, "the older build's switch");
    assert_ne!(game.id(), first.id(), "the list's ids went with it");
    assert_mirrors(&tmp, &again);
}

/// With `games` in the file the keys are not read: whatever they say (here: no game, autostart
/// on, another launch exe), the list is the truth and the next save writes them from game 1.
/// `"games": null` is no list: built from the keys; `[]` is an empty list.
#[test]
fn with_a_list_the_keys_are_ignored_and_rewritten() {
    let entry = json!({
        "id": "g1", "exe_path": EXE, "window_class": CLASS, "display_name": "ScrydeGame.bin",
        "rule": "teleport", "windows": [{ "id": "w1" }]
    });
    for keys in [
        json!({ "game_helper": true, "game_launch_exe": LEARNED }),
        json!({ "game": { "exe_path": r"C:\Other\o.exe", "window_class": "O" } }),
    ] {
        let mut file = old_file(keys.clone());
        file["games"] = json!([entry.clone()]);
        let tmp = TempConfig::with(&file);
        let (cfg, writes) = tmp.load();
        assert_eq!(writes, 0, "{keys}");
        assert_eq!(cfg.game(), Some(&binding()));
        assert_eq!(
            list(&cfg)[0].rule(),
            GameRule::None,
            "an unknown rule reads as none"
        );
        assert!(!cfg.game_helper());
        assert_eq!(cfg.game_launch_exe(), None);
        assert_eq!(cfg.save(), Saved::Written);
        assert_mirrors(&tmp, &cfg);
        assert_eq!(
            tmp.json()["games"][0]["rule"],
            "teleport",
            "kept as written"
        );
        assert!(
            !old_reader(&tmp).game_helper,
            "an unknown rule mirrors false"
        );
    }
    let mut file = old_file(json!({ "game_helper": true, "game": game_key() }));
    file["games"] = Value::Null;
    let tmp = TempConfig::with(&file);
    let (cfg, writes) = tmp.load();
    assert_eq!(
        (writes, cfg.first_game().map(GameEntry::rule)),
        (1, Some(GameRule::Launch))
    );
    file["games"] = json!([]);
    let tmp = TempConfig::with(&file);
    let (cfg, writes) = tmp.load();
    assert_eq!((writes, cfg.game()), (0, None));
}

/// Removing game 1 of two: game 2 comes first, and the keys an older build reads are game 2's.
#[test]
fn removing_the_first_of_two_games_makes_the_second_first() {
    let mut file = old_file(json!({}));
    file["games"] = json!([
        { "id": "g1", "exe_path": EXE, "window_class": CLASS, "windows": [{ "id": "w1" }] },
        {
            "id": "g2", "exe_path": r"C:\Two\two.exe", "window_class": "Two", "rule": "launch",
            "launch_exe": CHOSEN, "launch_learned": LEARNED, "windows": [{ "id": "w2" }]
        }
    ]);
    let tmp = TempConfig::with(&file);
    let (mut cfg, _) = tmp.load();
    assert!(cfg.set_game(None));
    assert_eq!(list(&cfg).len(), 1);
    assert_eq!(list(&cfg)[0].id(), "g2");
    assert!(cfg.game_helper());
    assert_eq!(cfg.save(), Saved::Written);
    assert_mirrors(&tmp, &cfg);
    assert_eq!(
        old_reader(&tmp).game.map(|g| g.exe_path),
        Some(r"C:\Two\two.exe".to_string())
    );
}

/// Removing the only game — autostart on, a chosen and a learned launch exe — leaves a file with no
/// key of it: no list, and none of the single-game keys an older build would read it from.
#[test]
fn removing_the_only_game_leaves_no_key_of_it_in_the_file() {
    let tmp = TempConfig::with(&old_file(json!({ "game_only": true })));
    let (mut cfg, _) = tmp.load();
    assert!(cfg.set_game(Some(binding())));
    assert!(cfg.set_game_helper(true));
    cfg.set_game_launch_exe(Some(CHOSEN.into()));
    cfg.set_game_launch_learned(Some(LEARNED.into()));
    assert_eq!(cfg.save(), Saved::Written);
    assert!(tmp.text().contains("game_launch_learned"), "{}", tmp.text());
    let only = list(&cfg)[0].id().to_string();
    assert_eq!(cfg.edit_game(&only, GameEdit::Remove), Ok(true));
    assert_eq!(cfg.save(), Saved::Written);
    let file = tmp.json();
    for key in [
        "games",
        "game",
        "game_helper",
        "game_launch_exe",
        "game_launch_learned",
    ] {
        assert!(file.get(key).is_none(), "{key} left: {file}");
    }
    let text = tmp.text();
    for path in [EXE, CHOSEN, LEARNED] {
        assert!(!text.contains(&path.replace('\\', "\\\\")), "{text}");
    }
    assert_eq!(
        file["game_only"],
        json!(true),
        "the mode is not switched off"
    );
    assert_eq!(
        old_reader(&tmp),
        OldReader {
            game_only: true,
            game_helper: false,
            game_launch_exe: None,
            game_launch_learned: None,
            game: None,
        }
    );
    let (again, writes) = tmp.load();
    assert_eq!((writes, list(&again).len(), again.game()), (0, 0, None));
}

/// The same exe and class keep the ids and name; another class of the same exe is another game
/// (fresh ids, no name) that keeps the rule and the launch exe, as the switch always did.
#[test]
fn another_binding_is_another_game() {
    let mut file = old_file(json!({}));
    file["games"] = json!([{
        "id": "g1", "exe_path": EXE, "window_class": CLASS, "name": "Основа", "rule": "launch",
        "launch_exe": CHOSEN, "windows": [{ "id": "w1", "name": "Окно" }]
    }]);
    let tmp = TempConfig::with(&file);
    let (mut cfg, _) = tmp.load();
    assert!(cfg.set_game(Some(GameBinding::new(&EXE.to_lowercase(), CLASS))));
    assert_eq!(
        (list(&cfg)[0].id(), list(&cfg)[0].name()),
        ("g1", Some("Основа"))
    );
    assert!(cfg.set_game(Some(GameBinding::new(EXE, "AnotherClass"))));
    let game = &list(&cfg)[0];
    assert_ne!(game.id(), "g1");
    assert_ne!(game.windows()[0].id(), "w1");
    assert_eq!((game.name(), game.windows()[0].name()), (None, None));
    assert_eq!(game.rule(), GameRule::Launch);
    assert_eq!(game.launch_exe(), Some(CHOSEN));
}

/* ── Lenient reading ──────────────────────────────────────────────────────────────────────────── */

/// A file whose `games` is `value`, beside a mirror and the rest of the settings.
fn with_games(value: Value) -> TempConfig {
    let mut file = old_file(json!({
        "game_only": true, "game_helper": true, "game_launch_exe": CHOSEN, "game": game_key(),
        "log_level": "debug"
    }));
    file["games"] = value;
    TempConfig::with(&file)
}

/// The list cannot be read: the load goes on, every other setting is there, no game is shown or
/// launched, and the value is written back untouched.
fn assert_unreadable(value: Value) {
    let tmp = with_games(value.clone());
    let (cfg, writes) = tmp.load();
    assert_eq!(writes, 0, "{value}");
    assert_eq!(cfg.games(), GamesRead::Unreadable, "{value}");
    assert_eq!(cfg.device_id, "843eda6a-0000-4000-8000-000000000000");
    assert_eq!((cfg.name.as_str(), cfg.lang.as_str()), ("PC", "ru"));
    assert!(cfg.autostart && cfg.game_only);
    assert_eq!(cfg.log_level.as_deref(), Some("debug"));
    assert_eq!(cfg.game(), None, "{value}");
    assert!(!cfg.game_helper(), "no launch: {value}");
    assert_eq!(
        CaptureMode::from_config(&cfg),
        CaptureMode::GameWindow { binding: None },
        "black frames, never the desktop: {value}"
    );
    let policy = crate::game_access::GamePolicy::from_config(&cfg);
    assert_eq!(policy.binding(), None);
    assert_eq!(cfg.save(), Saved::Written);
    assert_eq!(tmp.json()["games"], value, "kept as written");
    assert_eq!(
        old_reader(&tmp).game,
        Some(binding()),
        "the keys as they were"
    );
}

#[test]
fn a_list_that_cannot_be_read_is_unreadable_and_nothing_else_is_lost() {
    let windows = json!([{ "id": "w1" }]);
    let entry = |id: &str, win: &str| json!({ "id": id, "exe_path": EXE, "window_class": CLASS, "windows": [{ "id": win }] });
    for value in [
        json!("Scryde"),
        json!({ "0": {} }),
        json!(["not an object"]),
        json!([{ "exe_path": EXE, "window_class": CLASS, "windows": windows }]),
        json!([{ "id": "has space", "exe_path": EXE, "window_class": CLASS }]),
        json!([{ "id": "__proto__", "exe_path": EXE, "window_class": CLASS }]),
        json!([{ "id": "g", "window_class": CLASS }]),
        json!([{ "id": "g", "exe_path": EXE }]),
        json!([{ "id": "g", "exe_path": EXE, "window_class": CLASS, "windows": [{}] }]),
        json!([{ "id": "g", "exe_path": EXE, "window_class": CLASS, "launch_exe": 1 }]),
        json!([{ "id": "g", "exe_path": EXE, "window_class": CLASS, "rule": true }]),
        json!([{ "id": "g", "exe_path": EXE, "window_class": CLASS, "name": 17 }]),
        json!([{ "id": "g", "exe_path": EXE, "window_class": CLASS, "windows": "w1" }]),
        json!([entry("g1", "w1"), entry("g1", "w2")]),
        json!([entry("g1", "w1"), entry("g2", "w1")]),
        json!([entry("g1", "g1")]),
    ] {
        assert_unreadable(value);
    }
}

/// Optional fields missing: rule none, no launch exes, no name — and a game with no window place
/// gets one, written once so its id stays.
#[test]
fn an_entry_missing_optional_fields_is_read_and_its_window_place_drawn_once() {
    let tmp = with_games(json!([{ "id": "g1", "exe_path": EXE, "window_class": CLASS }]));
    let (cfg, writes) = tmp.load();
    assert_eq!(writes, 1, "the drawn window place");
    let game = &list(&cfg)[0];
    assert_eq!(
        (game.id(), game.rule(), game.name()),
        ("g1", GameRule::None, None)
    );
    assert_eq!(game.windows().len(), 1);
    let window = game.windows()[0].id().to_string();
    assert!(is_id(&window));
    let (again, writes) = tmp.load();
    assert_eq!(writes, 0);
    assert_eq!(
        list(&again)[0].windows()[0].id(),
        window,
        "drawn once, kept"
    );
    assert_mirrors(&tmp, &again);
}

/// Entries past the caps and keys this build does not know are ignored, and gone at its next save.
#[test]
fn what_is_past_the_caps_or_unknown_is_ignored() {
    let games: Vec<Value> = (0..6)
        .map(|i| {
            json!({
                "id": format!("g{i}"), "exe_path": format!(r"C:\G{i}\g.exe"), "window_class": "W",
                "launcher": { "exe_path": "x" },
                "windows": (0..5).map(|w| json!({ "id": format!("g{i}w{w}"), "x": 1 }))
                    .collect::<Vec<_>>()
            })
        })
        .collect();
    let mut file = old_file(json!({}));
    file["games"] = Value::Array(games);
    let tmp = TempConfig::with(&file);
    let (cfg, writes) = tmp.load();
    assert_eq!(writes, 0);
    let read = list(&cfg);
    assert_eq!(read.len(), GAMES_MAX);
    assert_eq!(
        read.iter().map(|g| g.windows().len()).sum::<usize>(),
        GAME_WINDOWS_MAX
    );
    assert_eq!((read[0].windows().len(), read[3].windows().len()), (5, 1));
    assert_eq!(cfg.save(), Saved::Written);
    let written = tmp.json();
    assert_eq!(written["games"].as_array().map(Vec::len), Some(GAMES_MAX));
    assert!(written["games"][0].get("launcher").is_none());
    assert!(written["games"][0]["windows"][0].get("x").is_none());
}

/// The owner choosing a game on this PC ends an unreadable list: the game starts with autostart
/// off, whatever the stale keys say; nothing else changes the list.
#[test]
fn the_owners_choice_replaces_an_unreadable_list() {
    let tmp = with_games(json!("broken"));
    let (mut cfg, _) = tmp.load();
    assert!(!cfg.set_game_helper(true));
    assert_eq!(cfg.set_game_launch_exe(Some(LEARNED.into())), None);
    assert_eq!(cfg.games(), GamesRead::Unreadable);
    let other = GameBinding::new(r"C:\Other\other.exe", "Other");
    assert!(cfg.set_game(Some(other.clone())));
    assert_eq!(cfg.game(), Some(&other));
    assert_eq!(list(&cfg)[0].rule(), GameRule::None);
    assert!(!cfg.game_helper());
    assert_eq!(cfg.save(), Saved::Written);
    assert_mirrors(&tmp, &cfg);
    assert!(
        !old_reader(&tmp).game_helper,
        "an older build does not autostart it either"
    );
    assert_eq!(tmp.load().1, 0, "settled");
}

#[test]
fn ids_are_random_valid_and_distinct() {
    let mut seen = std::collections::HashSet::new();
    for _ in 0..2000 {
        let id = new_id();
        assert_eq!(id.len(), ID_LEN);
        assert!(is_id(&id), "{id}");
        assert!(seen.insert(id), "drawn twice");
    }
}

/// What a load did is carried for the binaries to log once their log exists: a migration with its
/// rule, an unreadable list with its reason, the repairs — and nothing when the load changed
/// nothing.
#[test]
fn the_load_carries_what_it_did_for_the_startup_lines() {
    let tmp = TempConfig::with(&old_file(json!({
        "game_helper": true, "game_launch_learned": LEARNED, "game": game_key()
    })));
    let (cfg, _) = tmp.load();
    let loaded = cfg.games_loaded().expect("a migration to say");
    assert_eq!(loaded.migrated, Some(GameRule::Launch));
    assert!(loaded.launch_learned && !loaded.launch_chosen);
    assert_eq!(loaded.unreadable, None);
    let (again, _) = tmp.load();
    assert_eq!(
        again.games_loaded(),
        None,
        "a load that changed nothing says nothing"
    );

    let (cfg, _) = with_games(json!("broken")).load();
    let loaded = cfg.games_loaded().expect("an unreadable list to say");
    assert!(loaded.unreadable.is_some());
    assert_eq!(loaded.migrated, None);

    let (cfg, _) = with_games(json!([{
        "id": "g1", "exe_path": EXE, "window_class": CLASS, "extra": 1
    }]))
    .load();
    let loaded = cfg.games_loaded().expect("repairs to say");
    assert_eq!((loaded.unknown_keys, loaded.windows_drawn), (1, 1));
}

/* ── Changing the list by id ──────────────────────────────────────────────────────────────────── */

const OTHER: &str = r"C:\Other\other.exe";

/// The program edit for `binding`'s window, as the desktop app's window sends it.
fn program(binding: GameBinding) -> GameEdit {
    GameEdit::Program {
        exe_path: binding.exe_path,
        window_class: binding.window_class,
    }
}

/// The window's edit message is the core's [`GameEdit`]; the rule and the launch exe cannot be
/// sent, and the program is bound as [`GameBinding::new`] binds it (trimmed).
#[test]
fn the_windows_edit_message_is_a_game_edit() {
    let edit = |v: Value| serde_json::from_value::<GameEdit>(v);
    assert_eq!(
        edit(json!({ "kind": "add_window" })).ok(),
        Some(GameEdit::AddWindow)
    );
    assert_eq!(
        edit(json!({ "kind": "name_window", "window": "w1", "name": "Бафер" })).ok(),
        Some(GameEdit::NameWindow {
            window: "w1".into(),
            name: Some("Бафер".into())
        })
    );
    assert_eq!(
        edit(json!({ "kind": "name", "name": null })).ok(),
        Some(GameEdit::Name { name: None })
    );
    for kind in ["rule", "launch_exe"] {
        assert!(edit(json!({ "kind": kind })).is_err(), "{kind}");
    }
    let tmp = TempConfig::with(&old_file(json!({})));
    let (mut cfg, _) = tmp.load();
    assert!(cfg.set_game(Some(binding())));
    let first = list(&cfg)[0].id().to_string();
    let sent = json!({ "kind": "program", "exe_path": " C:\\G\\g.exe ", "window_class": " W " });
    assert_eq!(
        cfg.edit_game(&first, edit(sent).expect("an edit")),
        Ok(true)
    );
    assert_eq!(
        list(&cfg)[0].binding(),
        &GameBinding::new(r"C:\G\g.exe", "W")
    );
}

/// A config with [`EXE`] as game 1 (rule launch, a chosen launch exe) and [`OTHER`] as game 2.
fn two_games() -> (TempConfig, Config) {
    let tmp = TempConfig::with(&old_file(json!({})));
    let (mut cfg, _) = tmp.load();
    assert!(cfg.set_game(Some(binding())));
    assert!(cfg.set_game_helper(true));
    cfg.set_game_launch_exe(Some(CHOSEN.into()));
    cfg.add_game(GameBinding::new(OTHER, "Other"))
        .expect("added");
    (tmp, cfg)
}

fn ids(cfg: &Config) -> Vec<(String, Vec<String>)> {
    list(cfg)
        .iter()
        .map(|g| {
            let windows = g.windows().iter().map(|w| w.id().to_string()).collect();
            (g.id().to_string(), windows)
        })
        .collect()
}

/// A game added goes last with fresh ids, rule none, one window; game 1 and its mirror stay.
#[test]
fn a_game_is_added_last_and_game_1_stays() {
    let (tmp, cfg) = two_games();
    let games = list(&cfg);
    assert_eq!(games.len(), 2);
    assert_eq!(games[1].binding().exe_path, OTHER);
    assert_eq!(games[1].rule(), GameRule::None);
    assert_fresh_ids(&games[1]);
    assert_eq!(cfg.game(), Some(&binding()));
    assert_eq!(cfg.save(), Saved::Written);
    assert_mirrors(&tmp, &cfg);
    assert_eq!(old_reader(&tmp).game_launch_exe.as_deref(), Some(CHOSEN));
}

/// One entry per exe: a window of a listed program answers with that game's id, whatever its
/// class — added, or bound in place of another game.
#[test]
fn a_listed_program_answers_with_its_game() {
    let (_tmp, mut cfg) = two_games();
    let (first, second) = (
        list(&cfg)[0].id().to_string(),
        list(&cfg)[1].id().to_string(),
    );
    let before = list(&cfg).to_vec();
    assert_eq!(
        cfg.add_game(GameBinding::new(&EXE.to_lowercase(), "AnotherClass")),
        Err(Refused::InList(first.clone()))
    );
    assert_eq!(
        cfg.edit_game(&second, program(binding())),
        Err(Refused::InList(first))
    );
    assert_eq!(list(&cfg), before, "nothing written");
}

/// The caps, a game's only window, an unknown id, a binding that matches nothing, and an
/// unreadable list are refused, and nothing changes. The only game is not refused.
#[test]
fn what_cannot_be_is_refused() {
    let (_tmp, mut cfg) = two_games();
    let first = list(&cfg)[0].id().to_string();
    let before = list(&cfg).to_vec();
    let refused = |r: Result<bool, Refused>| matches!(r, Err(Refused::Other(_)));
    assert!(refused(cfg.edit_game("nope", GameEdit::AddWindow)));
    assert!(refused(cfg.edit_game(
        &first,
        GameEdit::RemoveWindow {
            window: "nope".into()
        }
    )));
    let window = list(&cfg)[0].windows()[0].id().to_string();
    assert!(refused(
        cfg.edit_game(&first, GameEdit::RemoveWindow { window })
    ));
    assert!(refused(cfg.edit_game(
        &first,
        GameEdit::NameWindow {
            window: "nope".into(),
            name: Some("x".into())
        }
    )));
    assert!(refused(
        cfg.edit_game(&first, program(GameBinding::new("", "W")))
    ));
    assert!(matches!(
        cfg.add_game(GameBinding::new(r"C:\X\x.exe", " ")),
        Err(Refused::Other(_))
    ));
    assert_eq!(list(&cfg), before);
    // The only game goes as one of several does: the list is then empty.
    let second = list(&cfg)[1].id().to_string();
    assert_eq!(cfg.edit_game(&second, GameEdit::Remove), Ok(true));
    assert_eq!(cfg.edit_game(&first, GameEdit::Remove), Ok(true));
    assert!(list(&cfg).is_empty());
    assert!(refused(cfg.edit_game(&first, GameEdit::Remove)));
    // An unreadable list: no edit; an added game gives it up, as the owner's choice does.
    let (mut broken, _) = with_games(json!("broken")).load();
    assert!(refused(broken.edit_game("g1", GameEdit::AddWindow)));
    assert!(broken.add_game(GameBinding::new(OTHER, "Other")).is_ok());
    assert_eq!(list(&broken).len(), 1);
}

/// At most [`GAMES_MAX`] games and [`GAME_WINDOWS_MAX`] windows in all: past either, adding a game
/// or a window is refused.
#[test]
fn the_caps_hold() {
    let (_tmp, mut cfg) = two_games();
    for i in 3..=GAMES_MAX {
        cfg.add_game(GameBinding::new(&format!(r"C:\G{i}\g.exe"), "W"))
            .expect("under the cap");
    }
    assert!(matches!(
        cfg.add_game(GameBinding::new(r"C:\Past\p.exe", "W")),
        Err(Refused::Other(_))
    ));
    let first = list(&cfg)[0].id().to_string();
    while list(&cfg).iter().map(|g| g.windows().len()).sum::<usize>() < GAME_WINDOWS_MAX {
        assert_eq!(cfg.edit_game(&first, GameEdit::AddWindow), Ok(true));
    }
    assert!(matches!(
        cfg.edit_game(&first, GameEdit::AddWindow),
        Err(Refused::Other(_))
    ));
    let last = list(&cfg)[GAMES_MAX - 1].id().to_string();
    assert_eq!(cfg.edit_game(&last, GameEdit::Remove), Ok(true));
    assert_eq!(cfg.edit_game(&first, GameEdit::AddWindow), Ok(true));
    assert!(
        matches!(
            cfg.add_game(GameBinding::new(r"C:\Past\p.exe", "W")),
            Err(Refused::Other(_))
        ),
        "a game needs a window, and the windows are at the cap"
    );
}

/// Windows and names added, renamed and removed by id: a blank name is no name, a name is
/// trimmed, the same name again changes nothing, and every untouched id stays.
#[test]
fn windows_and_names_change_by_id_and_other_ids_stay() {
    let (tmp, mut cfg) = two_games();
    let first = list(&cfg)[0].id().to_string();
    let second_ids = ids(&cfg)[1].clone();
    assert_eq!(cfg.edit_game(&first, GameEdit::AddWindow), Ok(true));
    let windows: Vec<String> = ids(&cfg)[0].1.clone();
    assert_eq!(windows.len(), 2);
    assert_ne!(windows[0], windows[1]);
    let name = |n: &str| Some(n.to_string());
    assert_eq!(
        cfg.edit_game(
            &first,
            GameEdit::NameWindow {
                window: windows[1].clone(),
                name: name("  Бафер ")
            }
        ),
        Ok(true)
    );
    assert_eq!(
        cfg.edit_game(
            &first,
            GameEdit::NameWindow {
                window: windows[1].clone(),
                name: name("Бафер")
            }
        ),
        Ok(false),
        "the same name again"
    );
    assert_eq!(
        cfg.edit_game(
            &first,
            GameEdit::Name {
                name: name(" Lineage 2 ")
            }
        ),
        Ok(true)
    );
    assert_eq!(list(&cfg)[0].name(), Some("Lineage 2"));
    assert_eq!(list(&cfg)[0].windows()[1].name(), Some("Бафер"));
    assert_eq!(
        cfg.edit_game(&first, GameEdit::Name { name: name("   ") }),
        Ok(true)
    );
    assert_eq!(list(&cfg)[0].name(), None, "blank is no name");
    assert_eq!(
        cfg.edit_game(
            &first,
            GameEdit::RemoveWindow {
                window: windows[0].clone()
            }
        ),
        Ok(true)
    );
    assert_eq!(ids(&cfg)[0], (first.clone(), vec![windows[1].clone()]));
    assert_eq!(ids(&cfg)[1], second_ids, "game 2 untouched");
    assert_eq!(cfg.save(), Saved::Written);
    let (again, writes) = tmp.load();
    assert_eq!(writes, 0);
    assert_eq!(list(&again), list(&cfg));
}

/// The rule and the launch exe by id: game 2's change leaves game 1 and the keys an older build
/// reads as they were; game 1's goes to those keys.
#[test]
fn the_rule_and_the_launch_exe_change_by_id() {
    let (tmp, mut cfg) = two_games();
    let (first, second) = (
        list(&cfg)[0].id().to_string(),
        list(&cfg)[1].id().to_string(),
    );
    assert_eq!(
        cfg.edit_game(&second, GameEdit::Rule(GameRule::Launch)),
        Ok(true)
    );
    assert_eq!(
        cfg.edit_game(&second, GameEdit::Rule(GameRule::Launch)),
        Ok(false)
    );
    assert_eq!(
        cfg.edit_game(&second, GameEdit::LaunchExe(Some(LEARNED.into()))),
        Ok(true)
    );
    assert_eq!(list(&cfg)[1].launch_exe(), Some(LEARNED));
    assert_eq!(
        (cfg.game_helper(), cfg.game_launch_exe()),
        (true, Some(CHOSEN))
    );
    assert_eq!(
        cfg.edit_game(&first, GameEdit::Rule(GameRule::None)),
        Ok(true)
    );
    assert_eq!(cfg.save(), Saved::Written);
    assert_mirrors(&tmp, &cfg);
    assert!(!old_reader(&tmp).game_helper);
}

/// Removing game 1 by id: game 2 is first, and the keys an older build reads are game 2's.
#[test]
fn removing_game_1_by_id_makes_the_next_first() {
    let (tmp, mut cfg) = two_games();
    let first = list(&cfg)[0].id().to_string();
    let second = ids(&cfg)[1].clone();
    assert_eq!(cfg.edit_game(&first, GameEdit::Remove), Ok(true));
    assert_eq!(ids(&cfg), vec![second]);
    assert_eq!(cfg.game().map(|g| g.exe_path.as_str()), Some(OTHER));
    assert_eq!(cfg.save(), Saved::Written);
    assert_mirrors(&tmp, &cfg);
    assert_eq!(old_reader(&tmp).game_launch_exe, None);
}

/// The released single-game setter and the edit by id rebind by one rule: the same exe and class
/// keep everything; another class is another game (fresh ids, no names, one window, the rule and
/// the launch exe kept); another exe also forgets the launch exes.
#[test]
fn set_game_and_the_program_edit_rebind_alike() {
    let (_tmp, base) = two_games();
    let first = list(&base)[0].id().to_string();
    let mut named = base.clone();
    named
        .edit_game(
            &first,
            GameEdit::Name {
                name: Some("Основа".into()),
            },
        )
        .expect("named");
    named
        .edit_game(&first, GameEdit::AddWindow)
        .expect("a window");
    let cases = [
        GameBinding::new(&EXE.to_lowercase(), CLASS),
        GameBinding::new(EXE, "AnotherClass"),
        GameBinding::new(r"D:\Games\Moved\ScrydeGame.bin", CLASS),
    ];
    for binding in cases {
        let (mut released, mut by_id) = (named.clone(), named.clone());
        let changed = released.set_game(Some(binding.clone()));
        assert_eq!(
            by_id.edit_game(&first, program(binding.clone())),
            Ok(changed)
        );
        let (a, b) = (&list(&released)[0], &list(&by_id)[0]);
        assert_eq!(a.binding(), b.binding(), "{binding:?}");
        assert_eq!(
            (a.name(), a.rule(), a.launch_exe()),
            (b.name(), b.rule(), b.launch_exe())
        );
        assert_eq!(a.windows().len(), b.windows().len());
        assert_eq!(
            a.id() == first,
            b.id() == first,
            "ids kept alike: {binding:?}"
        );
        assert_eq!(list(&released)[1], list(&by_id)[1], "game 2 untouched");
        assert_eq!(released.game_launch_exe(), by_id.game_launch_exe());
    }
    // Game 2 by id, by the same rule.
    let second = list(&base)[1].id().to_string();
    let mut other = base.clone();
    let moved = GameBinding::new(r"C:\Moved\other.exe", "Other");
    assert_eq!(other.edit_game(&second, program(moved.clone())), Ok(true));
    assert_eq!(list(&other)[1].binding(), &moved);
    assert_ne!(list(&other)[1].id(), second);
    assert_eq!(list(&other)[0], list(&base)[0], "game 1 untouched");
}

/// The released picker on a list: game 1 is never bound to another listed game's program — the
/// list stays as it was, and so do the single-game keys.
#[test]
fn the_picker_never_binds_game_1_to_another_listed_game() {
    let (_tmp, mut cfg) = two_games();
    let state = |cfg: &Config| {
        (
            ids(cfg),
            cfg.game().cloned(),
            cfg.game_launch_exe().map(str::to_string),
            list(cfg)[1].binding().clone(),
        )
    };
    let before = state(&cfg);
    assert!(!cfg.set_game(Some(GameBinding::new(OTHER, "Other"))));
    assert!(!cfg.set_game(Some(GameBinding::new(&OTHER.to_uppercase(), "Another"))));
    assert_eq!(state(&cfg), before);
}

/// The released picker on one game, each case's outcome said on its own: the same binding changes
/// nothing; the same program spelled otherwise keeps the id, the name and the windows; another
/// class is another game (fresh ids, no name, one window; the rule and the launch exe kept);
/// another exe also forgets the launch exe, the single-game key with it.
#[test]
fn the_picker_on_one_game_rebinds_as_released() {
    let tmp = TempConfig::with(&old_file(json!({})));
    let (mut one, _) = tmp.load();
    assert!(one.set_game(Some(binding())));
    assert!(one.set_game_helper(true));
    one.set_game_launch_exe(Some(CHOSEN.into()));
    let first = list(&one)[0].id().to_string();
    let name = GameEdit::Name {
        name: Some("Основа".into()),
    };
    assert_eq!(one.edit_game(&first, name), Ok(true));
    assert_eq!(one.edit_game(&first, GameEdit::AddWindow), Ok(true));
    let rebound = |binding: GameBinding| {
        let mut cfg = one.clone();
        let changed = cfg.set_game(Some(binding));
        let g = list(&cfg)[0].clone();
        let shown = (
            g.id() == first,
            g.name().map(str::to_string),
            g.windows().len(),
            g.rule(),
            g.launch_exe().map(str::to_string),
        );
        (changed, shown, cfg.game_launch_exe().map(str::to_string))
    };
    let kept = |id, name: Option<&str>, windows, launch: Option<&str>| {
        (
            id,
            name.map(str::to_string),
            windows,
            GameRule::Launch,
            launch.map(str::to_string),
        )
    };
    let chosen = Some(CHOSEN.to_string());
    assert_eq!(
        rebound(binding()),
        (
            false,
            kept(true, Some("Основа"), 2, Some(CHOSEN)),
            chosen.clone()
        )
    );
    assert_eq!(
        rebound(GameBinding::new(&EXE.to_lowercase(), CLASS)),
        (
            true,
            kept(true, Some("Основа"), 2, Some(CHOSEN)),
            chosen.clone()
        )
    );
    assert_eq!(
        rebound(GameBinding::new(EXE, "AnotherClass")),
        (true, kept(false, None, 1, Some(CHOSEN)), chosen)
    );
    assert_eq!(
        rebound(GameBinding::new(r"D:\Games\Moved\ScrydeGame.bin", CLASS)),
        (true, kept(false, None, 1, None), None)
    );
}

/* ── The launcher rule ─────────────────────────────────────────────────────────────────────── */

const LAUNCHER_EXE: &str = r"C:\Program Files (x86)\Steam\bin\cef\cef.win7x64\steamwebhelper.exe";
const LAUNCHER_PROGRAM: &str = r"C:\Program Files (x86)\Steam\steam.exe";

fn launcher() -> LauncherBinding {
    LauncherBinding {
        exe: LAUNCHER_EXE.into(),
        class: "SDL_app".into(),
        title: "Steam".into(),
        program: LAUNCHER_PROGRAM.into(),
    }
}

/// A launcher is picked by id, and the rule follows it: the rule only with a usable launcher, the
/// launcher kept when the rule changes; forgotten under the rule, the game has no launcher. The
/// rule `launcher` mirrors `false` for an older build, and the binding round-trips.
#[test]
fn the_launcher_rule_goes_only_with_its_launcher() {
    let (tmp, mut cfg) = two_games();
    let second = list(&cfg)[1].id().to_string();
    assert!(matches!(
        cfg.edit_game(&second, GameEdit::Rule(GameRule::Launcher)),
        Err(Refused::Other(_))
    ));
    assert_eq!(list(&cfg)[1].rule(), GameRule::None);
    assert_eq!(cfg.set_launcher(&second, Some(launcher())), Ok(true));
    assert_eq!(cfg.set_launcher(&second, Some(launcher())), Ok(false));
    assert_eq!(list(&cfg)[1].launcher(), None, "not the rule yet");
    assert_eq!(
        cfg.edit_game(&second, GameEdit::Rule(GameRule::Launcher)),
        Ok(true)
    );
    assert_eq!(list(&cfg)[1].launcher(), Some(&launcher()));
    assert_eq!(cfg.set_launcher(&second, None), Ok(true));
    assert_eq!(list(&cfg)[1].launcher(), None, "forgotten: no launcher");
    assert_eq!(list(&cfg)[1].rule(), GameRule::Launcher);
    assert_eq!(cfg.set_launcher(&second, Some(launcher())), Ok(true));
    assert_eq!(
        cfg.edit_game(&second, GameEdit::Rule(GameRule::None)),
        Ok(true)
    );
    assert_eq!(list(&cfg)[1].launcher_binding(), Some(&launcher()), "kept");
    assert_eq!(
        cfg.edit_game(&second, GameEdit::Rule(GameRule::Launcher)),
        Ok(true)
    );
    assert_eq!(cfg.save(), Saved::Written);
    let written = tmp.json();
    assert_eq!(written["games"][1]["rule"], "launcher");
    assert_eq!(written["games"][1]["launcher"]["title"], "Steam");
    assert!(
        written["games"][0].get("launcher").is_none(),
        "none: not written"
    );
    let (again, _) = tmp.load();
    assert_eq!(list(&again)[1].launcher(), Some(&launcher()));

    // Game 1 under the rule: the single-game keys an older build reads say no autostart.
    let first = list(&cfg)[0].id().to_string();
    cfg.set_launcher(&first, Some(launcher())).expect("picked");
    assert_eq!(
        cfg.edit_game(&first, GameEdit::Rule(GameRule::Launcher)),
        Ok(true)
    );
    assert!(!cfg.game_helper());
    assert_eq!(cfg.save(), Saved::Written);
    assert_mirrors(&tmp, &cfg);
    assert!(!old_reader(&tmp).game_helper, "launcher mirrors false");
}

/// A launcher binding that cannot be used is refused, and one in the file is no launcher: an empty
/// title, class, exe or program, the game's own window.
#[test]
fn a_broken_launcher_is_refused_and_read_as_none() {
    let (_tmp, mut cfg) = two_games();
    let first = list(&cfg)[0].id().to_string();
    let broken = [
        LauncherBinding {
            title: " ".into(),
            ..launcher()
        },
        LauncherBinding {
            class: String::new(),
            ..launcher()
        },
        LauncherBinding {
            exe: " ".into(),
            ..launcher()
        },
        LauncherBinding {
            program: String::new(),
            ..launcher()
        },
        LauncherBinding {
            exe: EXE.to_lowercase(),
            class: CLASS.into(),
            ..launcher()
        },
    ];
    for b in &broken {
        assert!(b.unusable(&binding()).is_some());
        assert!(matches!(
            cfg.set_launcher(&first, Some(b.clone())),
            Err(Refused::Other(_))
        ));
    }
    assert_eq!(format!("{:?}", launcher()), "LauncherBinding { .. }");

    // In the file: rule `launcher` with a broken or unreadable launcher is no launcher; the list
    // and the game stay.
    for bad in [
        json!({ "exe": LAUNCHER_EXE, "class": "SDL_app", "title": "", "program": LAUNCHER_PROGRAM }),
        json!({ "exe": EXE, "class": CLASS, "title": "Steam", "program": LAUNCHER_PROGRAM }),
        json!({ "exe": LAUNCHER_EXE }),
        json!("steam"),
    ] {
        let tmp = with_games(json!([{
            "id": "g1", "exe_path": EXE, "window_class": CLASS, "rule": "launcher",
            "launcher": bad.clone(), "windows": [{ "id": "w1" }]
        }]));
        let (cfg, _) = tmp.load();
        let game = &list(&cfg)[0];
        assert_eq!(game.rule(), GameRule::Launcher, "{bad}");
        assert_eq!(game.launcher(), None, "{bad}");
        assert!(!cfg.game_helper());
        let policy = crate::game_access::GamePolicy::from_config(&cfg);
        assert!(policy.games[0].launcher.is_none(), "{bad}");
        assert!(!policy.games[0].shown.launch, "{bad}");
    }
}

/// Another program bound to the game forgets its launcher, and the rule `launcher` becomes `none`;
/// the same program keeps it. The migration from the single-game keys never yields `launcher`.
#[test]
fn another_program_forgets_the_launcher_and_migration_never_yields_it() {
    let (_tmp, mut cfg) = two_games();
    let first = list(&cfg)[0].id().to_string();
    cfg.set_launcher(&first, Some(launcher())).expect("picked");
    cfg.edit_game(&first, GameEdit::Rule(GameRule::Launcher))
        .expect("rule");
    assert!(cfg.set_game(Some(GameBinding::new(&EXE.to_lowercase(), CLASS))));
    assert_eq!(list(&cfg)[0].launcher(), Some(&launcher()), "same program");
    assert!(cfg.set_game(Some(GameBinding::new(r"D:\Games\Moved\g.exe", CLASS))));
    let game = &list(&cfg)[0];
    assert_eq!(
        (game.rule(), game.launcher_binding()),
        (GameRule::None, None)
    );

    for helper in [true, false] {
        let (cfg, rule) = migrate(json!({ "game_helper": helper, "game": game_key() }));
        assert_ne!(rule, GameRule::Launcher);
        assert_eq!(list(&cfg)[0].launcher_binding(), None);
    }
}

/* ── The main view's line about a game: the mark and the offer ───────────────────────────────── */

fn id_of(cfg: &Config, at: usize) -> String {
    list(cfg)[at].id().to_string()
}

/// The mark: one, the latest, kept across a restart; gone with a rule's change or by itself being
/// taken off — and never on a game not listed.
#[test]
fn the_mark_is_one_and_goes_with_its_games_rule() {
    let (tmp, mut cfg) = two_games();
    let (a, b) = (id_of(&cfg, 0), id_of(&cfg, 1));
    assert_eq!(cfg.save(), Saved::Written);
    assert!(!tmp.text().contains("game_mark"), "nothing written without");
    assert!(!cfg.mark_game("nope", GameMarkKind::Closed, 7));
    assert!(cfg.mark_game(&a, GameMarkKind::Failed, 7));
    assert!(
        !cfg.mark_game(&a, GameMarkKind::Failed, 7),
        "the same again"
    );
    assert!(cfg.mark_game(&b, GameMarkKind::Failed, 7), "the latest");
    assert_eq!(cfg.save(), Saved::Written);
    let (mut again, writes) = tmp.load();
    assert_eq!(writes, 0);
    assert_eq!(
        again.game_mark(),
        Some(&GameMark {
            game: b.clone(),
            kind: GameMarkKind::Failed,
            at: 7
        })
    );
    assert!(!again.clear_game_mark(&a), "another game's");
    assert!(again.clear_game_mark(&b));
    assert_eq!(again.game_mark(), None);

    again.mark_game(&b, GameMarkKind::Closed, 7);
    again
        .edit_game(&a, GameEdit::Rule(GameRule::Launch))
        .unwrap();
    assert!(again.game_mark().is_some(), "another game's rule");
    again
        .edit_game(&b, GameEdit::Rule(GameRule::Launch))
        .unwrap();
    assert_eq!(again.game_mark(), None);
}

/// A rule change that did not happen: the rule, the offer and the mark as before it; a mark
/// written since stays. And a game with a rule is never marked closed.
#[test]
fn a_rule_undone_brings_its_mark_and_offer_back() {
    let tmp = TempConfig::with(&old_file(json!({ "game": game_key() })));
    let (mut cfg, _) = tmp.load();
    let id = cfg.add_game(GameBinding::new(r"C:\B\b.exe", "B")).unwrap();
    for since in [None, Some((GameMarkKind::Failed, 9))] {
        cfg.mark_game(&id, GameMarkKind::Closed, 7);
        let before = cfg.rule_before(&id).unwrap();
        cfg.edit_game(&id, GameEdit::Rule(GameRule::Launch))
            .unwrap();
        assert!(!cfg.mark_game(&id, GameMarkKind::Closed, 8));
        assert_eq!(cfg.game_mark(), None);
        if let Some((kind, at)) = since {
            assert!(cfg.mark_game(&id, kind, at));
        }
        cfg.undo_rule(&id, before).unwrap();
        assert_eq!(list(&cfg)[1].rule(), GameRule::None);
        assert!(list(&cfg)[1].offers_launch());
        let mark = cfg.game_mark().map(|m| (m.kind, m.at));
        assert_eq!(mark, since.or(Some((GameMarkKind::Closed, 7))));
    }
}

/// A mark this build cannot read is none; the config loads.
#[test]
fn a_mark_that_does_not_read_is_none() {
    for mark in [
        json!("closed"),
        json!({ "game": "x", "kind": "later", "at": 1 }),
        json!({ "game": "x", "kind": "closed" }),
        json!(null),
    ] {
        let tmp = TempConfig::with(&old_file(json!({ "game": game_key(), "game_mark": mark })));
        let (cfg, _) = tmp.load();
        assert_eq!(cfg.game_mark(), None);
        assert_eq!(list(&cfg).len(), 1);
    }
}

/// The launch is offered for a game the owner chooses, once: not for one already in the list, nor
/// again after an answer or a rule.
#[test]
fn the_launch_is_offered_once_for_a_game_just_chosen() {
    let tmp = TempConfig::with(&old_file(json!({ "game": game_key() })));
    let (mut cfg, _) = tmp.load();
    assert!(!list(&cfg)[0].offers_launch(), "there before");
    cfg.set_game(Some(binding()));
    assert!(!list(&cfg)[0].offers_launch(), "the same game");
    let b = cfg.add_game(GameBinding::new(r"C:\B\b.exe", "B")).unwrap();
    assert!(list(&cfg)[1].offers_launch());
    assert_eq!(cfg.save(), Saved::Written);
    let (mut cfg, _) = tmp.load();
    assert!(list(&cfg)[1].offers_launch(), "kept across a restart");
    assert_eq!(cfg.games_loaded(), None, "a key this build knows");
    assert!(cfg.settle_launch_offer(&b));
    assert!(!cfg.settle_launch_offer(&b));
    assert!(!cfg.settle_launch_offer("nope"));
    assert!(!list(&cfg)[1].offers_launch());

    let c = cfg.add_game(GameBinding::new(r"C:\C\c.exe", "C")).unwrap();
    cfg.edit_game(&c, GameEdit::Rule(GameRule::Launch)).unwrap();
    cfg.edit_game(&c, GameEdit::Rule(GameRule::None)).unwrap();
    assert!(!list(&cfg)[2].offers_launch(), "a rule was chosen");

    let empty = TempConfig::with(&old_file(json!({})));
    let (mut cfg, _) = empty.load();
    cfg.set_game(Some(binding()));
    assert!(list(&cfg)[0].offers_launch(), "the main view's choice");
}

/// «No game» is said for a list that is read and empty, never for one that cannot be read.
#[test]
fn an_unreadable_list_is_not_no_game() {
    let no_game = |games: Value| {
        let tmp = with_games(games);
        crate::game_access::GamePolicy::from_config(&tmp.load().0).no_game
    };
    assert!(no_game(json!([])));
    assert!(!no_game(json!("broken")));
    let (_tmp, cfg) = two_games();
    assert!(!crate::game_access::GamePolicy::from_config(&cfg).no_game);
}
