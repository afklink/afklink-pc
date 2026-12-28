//! The window table ([`WindowTable`]) and a capture made for a slot ([`SlotTarget`]), on fakes.

use std::sync::mpsc;

use super::fakes::*;
use super::*;
use crate::game_access::{GamePolicy, ListedGame};

const OTHER_EXE: &str = r"C:\Games\Other\other.exe";
const OTHER_CLASS: &str = "OtherWindow";

/// Game 1 (the fakes' binding) with slots `a1`, `a2`; game 2 another exe with slot `b1`.
fn games() -> Vec<ListedGame> {
    vec![
        ListedGame {
            id: "g1".into(),
            binding: binding(),
            slots: vec!["a1".into(), "a2".into()],
            shown: Default::default(),
            launcher: None,
        },
        ListedGame {
            id: "g2".into(),
            binding: GameBinding::new(OTHER_EXE, OTHER_CLASS),
            slots: vec!["b1".into()],
            shown: Default::default(),
            launcher: None,
        },
    ]
}

/// Game 1's window `hwnd` of process `pid`, started at `started`.
fn win(hwnd: usize, pid: u32, started: u64) -> WindowInfo {
    WindowInfo {
        started: Some(started),
        ..game_window(hwnd, pid)
    }
}

/// Game 2's window.
fn other(hwnd: usize, pid: u32) -> WindowInfo {
    WindowInfo {
        class: OTHER_CLASS.into(),
        exe_name: "other.exe".into(),
        exe_path: Some(Ok(OTHER_EXE.into())),
        ..win(hwnd, pid, 1)
    }
}

/// A walk for the table, and how often it was asked; the processes are the windows' own unless
/// set. The finder's own list is never asked.
struct Listed {
    read: Result<TableRead, String>,
    asked: usize,
}

impl Listed {
    fn of(windows: Vec<WindowInfo>) -> Self {
        let processes = windows
            .iter()
            .map(|w| (w.pid, w.exe_name.clone()))
            .collect();
        Self::with(windows, processes)
    }

    fn with(windows: Vec<WindowInfo>, processes: Vec<(u32, String)>) -> Self {
        Self {
            read: Ok(TableRead { windows, processes }),
            asked: 0,
        }
    }

    fn failing() -> Self {
        Self {
            read: Err("EnumWindows: 0x80004005".into()),
            asked: 0,
        }
    }
}

impl WindowSource for Listed {
    fn windows(&mut self, _binding: &GameBinding) -> Result<Vec<WindowInfo>, String> {
        panic!("the table reads all games in one walk, never one binding's list")
    }
    fn windows_of(
        &mut self,
        _bindings: &[GameBinding],
        _launchers: &[GameBinding],
    ) -> Result<TableRead, String> {
        self.asked += 1;
        self.read.clone()
    }
    fn geometry(&mut self, _hwnd: usize) -> Result<WindowGeometry, String> {
        panic!("the table never reads a geometry")
    }
}

/// A source that must not be asked at all.
struct Untouchable;

impl WindowSource for Untouchable {
    fn windows(&mut self, _binding: &GameBinding) -> Result<Vec<WindowInfo>, String> {
        panic!("no window list may be read here")
    }
    fn windows_of(
        &mut self,
        _bindings: &[GameBinding],
        _launchers: &[GameBinding],
    ) -> Result<TableRead, String> {
        panic!("no window list may be read here")
    }
    fn geometry(&mut self, _hwnd: usize) -> Result<WindowGeometry, String> {
        panic!("no window list may be read here")
    }
}

/// A source that, while it walks, lets another refresh start and finish first with `newer`.
struct Overtaken {
    table: Arc<WindowTable>,
    newer: Option<Listed>,
    mine: Listed,
}

impl WindowSource for Overtaken {
    fn windows(&mut self, _binding: &GameBinding) -> Result<Vec<WindowInfo>, String> {
        panic!("never one binding's list")
    }
    fn windows_of(
        &mut self,
        bindings: &[GameBinding],
        launchers: &[GameBinding],
    ) -> Result<TableRead, String> {
        if let Some(mut newer) = self.newer.take() {
            self.table.refresh(games, &mut newer);
        }
        self.mine.windows_of(bindings, launchers)
    }
    fn geometry(&mut self, _hwnd: usize) -> Result<WindowGeometry, String> {
        panic!("never a geometry")
    }
}

fn look_with(table: &WindowTable, games: &[ListedGame], source: &mut Listed) {
    table.refresh(|| games.to_vec(), source);
}

fn look(table: &WindowTable, games: &[ListedGame], windows: Vec<WindowInfo>) {
    look_with(table, games, &mut Listed::of(windows));
}

fn filled(table: &WindowTable) -> [Option<usize>; 3] {
    ["a1", "a2", "b1"].map(|s| table.window(s).map(|w| w.0))
}

/// What `f` logs at every level, on this thread.
fn logged(f: impl FnOnce()) -> String {
    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Capture {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            lock(&self.0).extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let capture = Capture::default();
    let writer = capture.clone();
    let ours = tracing::Dispatch::new(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .without_time()
            .with_writer(move || writer.clone())
            .finish(),
    );
    // A second live dispatcher keeps tracing from caching "off" for a call site another test's
    // subscriber saw first.
    let _second = tracing::Dispatch::new(tracing_subscriber::registry());
    tracing::dispatcher::with_default(&ours, f);
    let log = String::from_utf8(lock(&capture.0).clone()).expect("utf-8");
    log
}

/// Two windows of a game appearing in one look, alike in start time and rank, fill its slots in
/// the order Windows lists them.
#[test]
fn two_windows_appearing_in_one_look_fill_the_slots_in_order() {
    let table = WindowTable::new();
    look(&table, &games(), vec![]);
    let (first, second) = (game_window(0x20, 20), game_window(0x10, 10));
    look(&table, &games(), vec![first, second]);
    assert_eq!(filled(&table), [Some(0x20), Some(0x10), None]);
    assert_eq!(table.window("a1"), Some((0x20, 20)));
}

/// New windows go in by their process's start time (two orders of listing, one result), then by
/// the finder's rank (on screen first, then the largest), then in the walk's order; a start time
/// not read ranks last.
#[test]
fn new_windows_are_ranked_by_start_then_by_rank() {
    let early = win(0x10, 10, 100);
    let late = win(0x20, 20, 200);
    let unknown = game_window(0x30, 30);
    for order in [
        vec![early.clone(), late.clone(), unknown.clone()],
        vec![unknown.clone(), late.clone(), early.clone()],
    ] {
        let table = WindowTable::new();
        look(&table, &games(), order);
        assert_eq!(filled(&table), [Some(0x10), Some(0x20), None]);
    }
    // Equal start times: the minimized one listed first ranks after the one on screen, which
    // ranks after none but a larger one on screen.
    let minimized = WindowInfo {
        minimized: true,
        ..win(0x40, 40, 7)
    };
    let small = WindowInfo {
        area: 100,
        ..win(0x50, 50, 7)
    };
    let big = win(0x60, 60, 7);
    let table = WindowTable::new();
    look(&table, &games(), vec![minimized, small, big]);
    assert_eq!(filled(&table), [Some(0x60), Some(0x50), None]);
}

/// A window beyond the slots is not a place; once a slot is freed, it fills it at the next look.
#[test]
fn a_window_beyond_the_slots_fills_a_slot_freed_later() {
    let table = WindowTable::new();
    let three = vec![win(0x10, 10, 1), win(0x20, 20, 2), win(0x30, 30, 3)];
    look(&table, &games(), three);
    assert_eq!(filled(&table), [Some(0x10), Some(0x20), None]);
    // The first closes: the one beyond the slots takes the freed slot; the second keeps its own.
    look(&table, &games(), vec![win(0x20, 20, 2), win(0x30, 30, 3)]);
    assert_eq!(filled(&table), [Some(0x30), Some(0x20), None]);
}

fn order(table: &WindowTable, slot: &str) -> bool {
    let (_, sessions) = table.orders([("test", slot, None)], |_, _| Ok(0), &[], Instant::now());
    sessions.contains(&"test".to_string())
}

/// New windows fill their orders in order, including two windows in one look.
#[test]
fn ordered_places_fill_once_in_request_order() {
    let table = WindowTable::new();
    look(&table, &games(), vec![]);
    assert!(!order(&table, "nope"), "no such slot");
    assert!(order(&table, "a2"));
    assert!(order(&table, "a1"));
    assert!(order(&table, "a2"), "a repeat keeps its position");
    look(&table, &games(), vec![win(0x10, 10, 1), win(0x20, 20, 2)]);
    assert_eq!(filled(&table), [Some(0x20), Some(0x10), None]);
    assert!(
        !order(&table, "a2"),
        "a filled slot cannot be ordered again"
    );
    look(&table, &games(), vec![]);
    look(&table, &games(), vec![win(0x30, 30, 3)]);
    assert_eq!(filled(&table), [Some(0x30), None, None]);

    let table = WindowTable::new();
    look(&table, &games(), vec![]);
    assert!(order(&table, "a2"));
    table.end_launches("test");
    look(&table, &games(), vec![win(0x10, 10, 1)]);
    assert_eq!(filled(&table), [Some(0x10), None, None]);
}

/// A slot left out of the list loses its order at that look: its game is asked for no more, the
/// other game's order stays, and the slot back in the list draws no window by the order it lost.
#[test]
fn an_ordered_slot_left_out_of_the_list_loses_its_order() {
    let table = WindowTable::new();
    look(&table, &games(), vec![]);
    assert!(order(&table, "a2"));
    assert!(order(&table, "b1"));
    let mut without_a2 = games();
    without_a2[0].slots.pop();
    look(&table, &without_a2, vec![]);
    let game_of = |_: &str, slot: &str| Ok(usize::from(slot == "b1"));
    assert_eq!(
        table.orders(std::iter::empty(), game_of, &[], Instant::now()),
        (vec![1], vec!["test".to_string()])
    );
    look(&table, &games(), vec![win(0x10, 10, 1)]);
    assert_eq!(filled(&table), [Some(0x10), None, None]);
}

/// A window keeps its slot while it is there when another closes; a handle Windows reuses for
/// another process is another window.
#[test]
fn a_window_keeps_its_slot_while_it_lives() {
    let table = WindowTable::new();
    look(&table, &games(), vec![win(0x10, 10, 1), win(0x20, 20, 2)]);
    look(&table, &games(), vec![win(0x20, 20, 2)]);
    assert_eq!(filled(&table), [None, Some(0x20), None], "not moved up");
    look(&table, &games(), vec![win(0x20, 99, 3)]);
    assert_eq!(table.window("a2"), None, "the slot emptied");
    assert_eq!(
        table.window("a1"),
        Some((0x20, 99)),
        "the new window, first free slot"
    );
}

/// Two refreshers' sources disagree: the one that cannot read the exe path of a window already
/// filling a slot keeps it there (a live handle and process cannot change image); a NEW window
/// whose path cannot be read fills nothing.
#[test]
fn a_filled_slot_survives_a_look_that_cannot_read_its_path() {
    let table = WindowTable::new();
    look(&table, &games(), vec![win(0x10, 10, 1)]);
    let unread = |w: WindowInfo| WindowInfo {
        exe_path: Some(Err("OpenProcess: access denied".into())),
        ..w
    };
    look(
        &table,
        &games(),
        vec![unread(win(0x10, 10, 1)), unread(win(0x20, 20, 2))],
    );
    assert_eq!(filled(&table), [Some(0x10), None, None]);
    look(&table, &games(), vec![win(0x10, 10, 1)]);
    assert_eq!(filled(&table), [Some(0x10), None, None], "no swap");
}

/// The finder's rule decides a new window: the bound class with the exe's file name in another
/// folder fills nothing; game 2's exe with game 1's class fills nothing in either game; two list
/// entries with the same binding never get one window twice.
#[test]
fn only_exe_path_and_class_together_fill_a_slot_and_once() {
    let table = WindowTable::new();
    let elsewhere = WindowInfo {
        exe_path: Some(Ok(r"E:\Copy\ScrydeGame.bin".into())),
        ..win(0x10, 10, 1)
    };
    let crossed = WindowInfo {
        class: CLASS.into(),
        ..other(0x20, 20)
    };
    look(&table, &games(), vec![elsewhere, crossed]);
    assert_eq!(filled(&table), [None, None, None]);

    let twice = vec![
        ListedGame {
            id: String::new(),
            binding: binding(),
            slots: vec!["a1".into()],
            shown: Default::default(),
            launcher: None,
        },
        ListedGame {
            id: String::new(),
            binding: binding(),
            slots: vec!["c1".into()],
            shown: Default::default(),
            launcher: None,
        },
    ];
    look(&table, &twice, vec![win(0x10, 10, 1)]);
    look(&table, &twice, vec![win(0x10, 10, 1)]);
    assert_eq!(
        (table.window("a1"), table.window("c1")),
        (Some((0x10, 10)), None)
    );
}

/// The six states, each from its condition; launching and failed from each game's own launch.
/// "Starting" for an empty slot means the process that last filled it is in the process snapshot
/// under the game's exe name — not merely that it has a window.
#[test]
fn the_six_states_each_from_its_condition() {
    let none: &[GameLaunch] = &[];
    let launching = &[GameLaunch::Pending];
    let failed = &[GameLaunch::Failed(PlaceGaveUp::Starts)];
    let table = WindowTable::new();
    look(&table, &games(), vec![]);
    assert_eq!(table.state("a1", none), Some(SlotState::Closed));
    assert_eq!(table.state("nope", none), None);
    assert!(order(&table, "a1"));
    assert_eq!(table.state("a1", launching), Some(SlotState::Launching));
    assert_eq!(
        table.state("a2", launching),
        Some(SlotState::Closed),
        "not ordered"
    );
    assert!(order(&table, "b1"));
    assert_eq!(
        table.state("b1", launching),
        Some(SlotState::Closed),
        "game 2's launch is its own"
    );
    assert_eq!(
        table.state("b1", &[GameLaunch::None, GameLaunch::Pending]),
        Some(SlotState::Launching)
    );
    assert_eq!(
        table.state("a2", failed),
        Some(SlotState::Failed(Some(PlaceGaveUp::Starts)))
    );
    assert_eq!(table.state("b1", failed), Some(SlotState::Closed));

    look(&table, &games(), vec![win(0x10, 10, 1)]);
    assert_eq!(table.state("a1", failed), Some(SlotState::Open));
    for (w, state) in [
        (
            WindowInfo {
                minimized: true,
                ..win(0x10, 10, 1)
            },
            SlotState::Minimized,
        ),
        (
            WindowInfo {
                cloaked: true,
                ..win(0x10, 10, 1)
            },
            SlotState::Minimized,
        ),
        (
            WindowInfo {
                visible: false,
                ..win(0x10, 10, 1)
            },
            SlotState::Starting,
        ),
    ] {
        look(&table, &games(), vec![w]);
        assert_eq!(table.state("a1", none), Some(state));
    }
    // Its last window gone (Alt+F4), its process still exiting: starting, never launched over.
    let game_process = || vec![(10, "ScrydeGame.bin".to_string())];
    look_with(&table, &games(), &mut Listed::with(vec![], game_process()));
    assert_eq!(table.window("a1"), None);
    assert_eq!(table.state("a1", launching), Some(SlotState::Starting));
    // The pid reused by a program of another name, then gone: closed.
    let reused = vec![(10, "notepad.exe".to_string())];
    look_with(&table, &games(), &mut Listed::with(vec![], reused));
    assert_eq!(table.state("a1", none), Some(SlotState::Closed));
    look_with(&table, &games(), &mut Listed::with(vec![], game_process()));
    assert_eq!(table.state("a1", none), Some(SlotState::Starting));
    look(&table, &games(), vec![]);
    assert_eq!(table.state("a1", none), Some(SlotState::Closed));
}

/// A process that destroys its window and makes a new one (a fullscreen switch) gets its slot back
/// though a lower one is free: no name moves, no slot is left starting.
#[test]
fn a_window_made_again_by_its_process_returns_to_its_slot() {
    let table = WindowTable::new();
    look(&table, &games(), vec![win(0x10, 10, 2), win(0x20, 20, 1)]);
    assert_eq!(filled(&table), [Some(0x20), Some(0x10), None]);
    look_with(
        &table,
        &games(),
        &mut Listed::with(vec![], vec![(10, "ScrydeGame.bin".into())]),
    );
    assert!(
        !order(&table, "a2"),
        "a slot with its own process is starting"
    );
    assert!(order(&table, "a1"));
    look(&table, &games(), vec![win(0x30, 10, 2)]);
    assert_eq!(filled(&table), [None, Some(0x30), None]);
    assert_eq!(
        table.state("a1", &[GameLaunch::Pending]),
        Some(SlotState::Launching)
    );
    assert_eq!(table.state("a2", &[]), Some(SlotState::Open));
    // A manual client is indistinguishable from a launched client and fulfills the next order.
    look(&table, &games(), vec![win(0x30, 10, 2), win(0x40, 40, 3)]);
    assert_eq!(filled(&table), [Some(0x40), Some(0x30), None]);
}

/// A process that fills one slot is no other slot's last process: its other empty slot reads
/// closed, not starting.
#[test]
fn a_process_filling_a_slot_is_no_other_slots_last_process() {
    let table = WindowTable::new();
    look(&table, &games(), vec![win(0x10, 10, 1), win(0x11, 10, 1)]);
    assert_eq!(filled(&table), [Some(0x10), Some(0x11), None]);
    let process = vec![(10, "ScrydeGame.bin".to_string())];
    look_with(&table, &games(), &mut Listed::with(vec![], process));
    assert_eq!(table.state("a2", &[]), Some(SlotState::Starting));
    look(&table, &games(), vec![win(0x12, 10, 1)]);
    assert_eq!(filled(&table), [Some(0x12), None, None]);
    assert_eq!(table.state("a2", &[]), Some(SlotState::Closed));
}

/// A look that cannot read the windows keeps every slot, and says so once.
#[test]
fn a_failed_look_keeps_the_assignment_and_warns_once() {
    let table = WindowTable::new();
    look(&table, &games(), vec![win(0x10, 10, 1)]);
    let log = logged(|| {
        let mut broken = Listed::failing();
        for _ in 0..3 {
            look_with(&table, &games(), &mut broken);
        }
        assert_eq!(broken.asked, 3);
    });
    assert_eq!(log.matches("WARN").count(), 1, "{log}");
    assert_eq!(table.window("a1"), Some((0x10, 10)));
    assert_eq!(table.state("a1", &[]), Some(SlotState::Open));
    let log = logged(|| look(&table, &games(), vec![]));
    assert!(log.contains("reads again"), "{log}");
    assert_eq!(table.window("a1"), None);
}

/// A look that began before another one was applied is dropped — whether the newer one read the
/// windows or failed to.
#[test]
fn a_look_overtaken_by_a_newer_one_is_dropped() {
    for newer in [Listed::of(vec![]), Listed::failing()] {
        let table = Arc::new(WindowTable::new());
        let mut source = Overtaken {
            table: table.clone(),
            newer: Some(newer),
            mine: Listed::of(vec![win(0x10, 10, 1)]),
        };
        table.refresh(games, &mut source);
        assert_eq!(table.window("a1"), None, "the older look is not applied");
    }
}

/// A list that cannot be read is a policy with no game: a table with no slot, and no window list
/// read for it.
#[test]
fn an_unreadable_list_gives_a_table_with_no_slots() {
    let dir =
        std::env::temp_dir().join(format!("afklink-core-test-table-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&dir).expect("a fresh test dir");
    let path = dir.join("config.json");
    Config::load_or_create_at(path.clone()).expect("made");
    let mut file: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
    file["games"] = serde_json::json!({ "not": "a list" });
    std::fs::write(&path, file.to_string()).expect("write");
    let config = Config::load_or_create_at(path).expect("loads");
    std::fs::remove_dir_all(&dir).expect("removed");
    assert_eq!(config.games(), crate::config::GamesRead::Unreadable);
    let policy = GamePolicy::from_config(&config);
    assert!(policy.games.is_empty());

    let table = WindowTable::new();
    table.refresh(|| policy.games.clone(), &mut Untouchable);
    assert_eq!(filled(&table), [None, None, None]);
    assert_eq!(table.state("a1", &[]), None);
}

/// The list edited: a game removed takes its slots; a slot whose game's binding changed empties,
/// as its window does not match the new binding, and that binding's window fills it.
#[test]
fn an_edited_list_empties_the_slots_it_no_longer_matches() {
    let table = WindowTable::new();
    look(&table, &games(), vec![win(0x10, 10, 1), other(0x50, 50)]);
    assert_eq!(filled(&table), [Some(0x10), None, Some(0x50)]);
    let first_only = vec![games().remove(0)];
    look(&table, &first_only, vec![win(0x10, 10, 1), other(0x50, 50)]);
    assert_eq!(filled(&table), [Some(0x10), None, None]);
    let rebound = vec![ListedGame {
        id: String::new(),
        binding: GameBinding::new(OTHER_EXE, OTHER_CLASS),
        slots: vec!["a1".into(), "a2".into()],
        shown: Default::default(),
        launcher: None,
    }];
    look(&table, &rebound, vec![win(0x10, 10, 1), other(0x50, 50)]);
    assert_eq!(table.window("a1"), Some((0x50, 50)));
    assert_eq!(table.window("a2"), None);
}

/// No window title in anything the table logs, at any level — fills, empties, windows beyond the
/// slots, a failed look.
#[test]
fn the_table_logs_no_window_title() {
    let table = WindowTable::new();
    let title = "Scryde Game";
    assert_eq!(game_window(1, 1).title, title, "the fake carries a title");
    let log = logged(|| {
        look(&table, &games(), vec![]);
        assert!(order(&table, "a2"));
        look(
            &table,
            &games(),
            vec![win(0x10, 10, 1), win(0x20, 20, 2), win(0x30, 30, 3)],
        );
        look(&table, &games(), vec![win(0x30, 30, 3)]);
        look_with(&table, &games(), &mut Listed::failing());
        look(&table, &[], vec![]);
    });
    assert!(
        log.contains("a slot filled") && log.contains("beyond its slots"),
        "{log}"
    );
    assert!(!log.contains(title), "{log}");
}

/* ── A capture made for a slot ── */

struct SlotRig {
    director: Director,
    windows: Windows,
    backend: Arc<Mutex<BackendWorld>>,
    status: Arc<GameStatus>,
    frames: mpsc::Receiver<Frame>,
    t0: Instant,
}

/// A game capturer's thread made for slot `slot` of [`games`], with no binding of its own.
fn slot_rig(table: &Arc<WindowTable>, slot: &str) -> SlotRig {
    slot_rig_of(table, slot, Arc::new(games))
}

/// [`slot_rig`] over the list `games` says.
fn slot_rig_of(
    table: &Arc<WindowTable>,
    slot: &str,
    games: Arc<dyn Fn() -> Vec<ListedGame> + Send + Sync>,
) -> SlotRig {
    let windows: Windows = Arc::new(Mutex::new(Ok(Vec::new())));
    let backend = Arc::new(Mutex::new(BackendWorld::default()));
    let status = Arc::new(GameStatus::new());
    status.set_active(true);
    let (tx, frames) = mpsc::channel();
    let mut director = Director::new(
        None,
        Box::new(ScriptedSource::new(windows.clone())),
        Box::new(ScriptedBackend(backend.clone())),
        Arc::new(FrameGate::new(tx)),
        status.clone(),
        Arc::new(QualityTarget::default()),
    );
    director.slot = Some(SlotFinder {
        target: SlotTarget {
            table: table.clone(),
            slot: slot.into(),
            games,
        },
        state: None,
    });
    SlotRig {
        director,
        windows,
        backend,
        status,
        frames,
        t0: Instant::now(),
    }
}

impl SlotRig {
    fn show(&self, windows: Result<Vec<WindowInfo>, String>) {
        *lock(&self.windows) = windows;
    }

    fn step(&mut self, ms: u64) {
        let now = self.t0 + Duration::from_millis(ms);
        lock(&self.backend).clock = Some(now);
        self.director.step(now);
    }

    fn run(&mut self, from: u64, to: u64) {
        for ms in (from..=to).step_by(50) {
            self.step(ms);
        }
    }

    /// Whether every frame since the last call was black (and how many came).
    fn all_black(&self) -> (bool, usize) {
        let frames: Vec<Frame> = self.frames.try_iter().collect();
        (
            frames.iter().all(|f| f.data.iter().all(|&b| b == 0)),
            frames.len(),
        )
    }
}

/// A capture made for a slot shows the window the table puts in it — the second slot the second
/// window, though the binding it was given is none — follows a refill to the window that takes the
/// slot, and is black while the slot is empty. Its polls keep the PC-wide table current.
#[test]
fn a_slot_capture_shows_the_window_filling_its_slot() {
    let table = Arc::new(WindowTable::new());
    let mut r = slot_rig(&table, "a2");
    r.show(Ok(vec![win(0x10, 10, 1), win(0x20, 20, 2)]));
    r.step(0);
    assert_eq!(lock(&r.backend).started, vec![(0x20, 1)]);
    assert_eq!(r.status.snapshot().window, Some((0x20, 20)));
    assert_eq!(table.window("a1"), Some((0x10, 10)), "the table refreshed");

    r.show(Ok(vec![win(0x10, 10, 1)]));
    r.step(FINDER_POLL.as_millis() as u64);
    assert_eq!(lock(&r.backend).stopped, 1);
    assert_eq!(r.status.snapshot().state, GameWindowState::Absent);
    r.show(Ok(vec![win(0x10, 10, 1), win(0x30, 30, 3)]));
    r.step(2 * FINDER_POLL.as_millis() as u64);
    assert_eq!(lock(&r.backend).started, vec![(0x20, 1), (0x30, 2)]);
}

/// A slot of no game in the list (an unreadable list, a slot removed) is black frames only.
#[test]
fn a_slot_not_in_the_list_is_black_frames_only() {
    let table = Arc::new(WindowTable::new());
    let mut r = slot_rig(&table, "gone");
    r.show(Ok(vec![win(0x10, 10, 1)]));
    r.run(0, 1_000);
    assert!(lock(&r.backend).started.is_empty());
    assert_eq!(r.status.snapshot().state, GameWindowState::Absent);
    let (black, count) = r.all_black();
    assert!(black && count >= 2, "black frames: {count}");
}

/// Fail closed: while the windows cannot be read, a slot's capture does not use the window the
/// table keeps — its capture ended by itself is not started again on the kept handle, black
/// frames go out — and the table still keeps the window for when reads come back.
#[test]
fn a_slot_capture_shows_black_while_the_windows_cannot_be_read() {
    let table = Arc::new(WindowTable::new());
    let mut r = slot_rig(&table, "a1");
    r.show(Ok(vec![win(0x10, 10, 1)]));
    r.step(0);
    assert_eq!(lock(&r.backend).started, vec![(0x10, 1)]);
    r.all_black();
    r.show(Err("EnumWindows: 0x80004005".into()));
    lock(&r.backend).finished = true;
    r.run(250, 4_000);
    assert_eq!(lock(&r.backend).started.len(), 1, "not started again");
    let (black, count) = r.all_black();
    assert!(black && count >= 2, "black frames: {count}");
    assert_eq!(table.window("a1"), Some((0x10, 10)), "kept for later");
    r.show(Ok(vec![win(0x10, 10, 1)]));
    r.run(4_050, 6_000);
    assert_eq!(
        lock(&r.backend).started.len(),
        2,
        "captured again once read"
    );
}

/// A capture request carries its slot to the capturer's thread.
#[test]
fn a_capture_request_carries_its_slot_to_the_thread() {
    let table = Arc::new(WindowTable::new());
    let windows: Windows = Arc::new(Mutex::new(Ok(vec![win(0x10, 10, 1)])));
    let backend = Arc::new(Mutex::new(BackendWorld::default()));
    let mut capturer = GameCapturer::new(
        &GameCaptureRequest {
            binding: None,
            status: Arc::new(GameStatus::new()),
            slot: Some(SlotTarget {
                table: table.clone(),
                slot: "a1".into(),
                games: Arc::new(games),
            }),
            picked: None,
        },
        Box::new(ScriptedSource::new(windows)),
        Box::new(ScriptedBackend(backend.clone())),
    );
    let (tx, _rx) = mpsc::channel();
    capturer
        .start(tx, Arc::new(QualityTarget::default()))
        .expect("starts");
    let until = Instant::now() + Duration::from_secs(5);
    while lock(&backend).started.is_empty() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
    capturer.stop();
    assert_eq!(lock(&backend).started.first(), Some(&(0x10, 1)));
    assert_eq!(table.window("a1"), Some((0x10, 10)));
}

/// A session's game capture is made as released: its request carries no slot (nothing produces
/// slot targets yet).
#[test]
fn a_sessions_game_capture_carries_no_slot() {
    use crate::pipeline::fakes::{fake_backends, CaptureWorld, EncoderWorld};
    let inner = fake_backends(
        &Arc::new(Mutex::new(CaptureWorld::default())),
        &Arc::new(Mutex::new(EncoderWorld::default())),
    );
    let slots: Arc<Mutex<Vec<bool>>> = Arc::default();
    let seen = slots.clone();
    let (monitor, game, encoder) = (inner.clone(), inner.clone(), inner.clone());
    let backends = Arc::new(Backends {
        make_capturer: Box::new(move |choice| (monitor.make_capturer)(choice)),
        list_monitors: None,
        make_game_capturer: Box::new(move |request| {
            lock(&seen).push(request.slot.is_some());
            (game.make_game_capturer)(request)
        }),
        make_encoder: Box::new(move || (encoder.make_encoder)()),
        injector: inner.injector.clone(),
        still_source: None,
    });
    let modes = Arc::new(CaptureModeCell::new(CaptureMode::GameWindow {
        binding: Some(binding()),
    }));
    let capture = SessionCapture::new(
        backends,
        modes,
        Arc::new(GameStatus::new()),
        Arc::new(crate::places::PlacesCell::disabled("s")),
    );
    assert!(capture.make().is_ok());
    assert_eq!(*lock(&slots), [false]);
}

/// A pick's capture, `status` as the session's, while `windows` are the PC's.
fn pick_capture(
    status: &Arc<GameStatus>,
    windows: &Windows,
    backend: &Arc<Mutex<BackendWorld>>,
) -> (GameCapturer, impl Sized) {
    let mut capturer = GameCapturer::new(
        &GameCaptureRequest {
            binding: None,
            status: status.clone(),
            slot: None,
            picked: Some((0x500, 50)),
        },
        Box::new(ScriptedSource::new(windows.clone())),
        Box::new(ScriptedBackend(backend.clone())),
    );
    let (tx, rx) = mpsc::channel();
    capturer
        .start(tx, Arc::new(QualityTarget::default()))
        .expect("starts");
    (capturer, rx)
}

fn within(what: &str, cond: impl Fn() -> bool) {
    let until = Instant::now() + Duration::from_secs(5);
    while !cond() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The picked window's handle under another process is not the pick: absent, never captured, and
/// the session's status never gets it; under its own process it is captured.
#[test]
fn a_picks_handle_under_another_process_is_absent() {
    let windows: Windows = Arc::new(Mutex::new(Ok(vec![game_window(0x500, 51)])));
    let backend = Arc::new(Mutex::new(BackendWorld::default()));
    let status = Arc::new(GameStatus::new());
    let (mut capturer, _frames) = pick_capture(&status, &windows, &backend);
    within("the poll", || {
        status.snapshot().state == GameWindowState::Absent
    });
    std::thread::sleep(Duration::from_millis(300));
    assert!(lock(&backend).started.is_empty());
    assert_eq!(status.game_scope().window, None);
    *lock(&windows) = Ok(vec![game_window(0x500, 50)]);
    within("the capture", || !lock(&backend).started.is_empty());
    capturer.stop();
    assert_eq!(lock(&backend).started[0].0, 0x500);
}

/// A pick's capture under a status in game mode (the session turned to game, its capture not yet
/// stopped) never fills the status with the picked window; out of game mode it does.
#[test]
fn a_picks_capture_never_fills_a_game_modes_status() {
    let windows: Windows = Arc::new(Mutex::new(Ok(vec![game_window(0x500, 50)])));
    let backend = Arc::new(Mutex::new(BackendWorld::default()));
    let status = Arc::new(GameStatus::new());
    status.set_active(true);
    let (mut capturer, _frames) = pick_capture(&status, &windows, &backend);
    within("the poll", || {
        status.snapshot().state == GameWindowState::Absent
    });
    std::thread::sleep(Duration::from_millis(300));
    assert!(lock(&backend).started.is_empty());
    assert_eq!(status.game_scope().window, None);
    status.set_active(false);
    within("the capture", || !lock(&backend).started.is_empty());
    capturer.stop();
}

/// A source that turns the session to game kind while the pick's window is being looked at: the
/// status turning active between the capture's poll and its write.
struct TurnsGame {
    inner: ScriptedSource,
    status: Arc<GameStatus>,
}

impl WindowSource for TurnsGame {
    fn windows(&mut self, binding: &GameBinding) -> Result<Vec<WindowInfo>, String> {
        self.inner.windows(binding)
    }
    fn windows_of(
        &mut self,
        bindings: &[GameBinding],
        launchers: &[GameBinding],
    ) -> Result<TableRead, String> {
        self.inner.windows_of(bindings, launchers)
    }
    fn geometry(&mut self, hwnd: usize) -> Result<WindowGeometry, String> {
        self.inner.geometry(hwnd)
    }
    fn window_info(&mut self, hwnd: usize) -> Option<WindowInfo> {
        self.status.set_active(true);
        self.inner.window_info(hwnd)
    }
}

/// The session turns to game kind between the pick's poll and its write: the status never gets the
/// picked window, and it is never captured.
#[test]
fn a_pick_seen_as_the_session_turns_game_never_fills_its_status() {
    let windows: Windows = Arc::new(Mutex::new(Ok(vec![game_window(0x500, 50)])));
    let backend = Arc::new(Mutex::new(BackendWorld::default()));
    let status = Arc::new(GameStatus::new());
    let source = TurnsGame {
        inner: ScriptedSource::new(windows),
        status: status.clone(),
    };
    let mut capturer = GameCapturer::new(
        &GameCaptureRequest {
            binding: None,
            status: status.clone(),
            slot: None,
            picked: Some((0x500, 50)),
        },
        Box::new(source),
        Box::new(ScriptedBackend(backend.clone())),
    );
    let (tx, _frames) = mpsc::channel();
    capturer
        .start(tx, Arc::new(QualityTarget::default()))
        .expect("starts");
    within("the poll", || status.is_active());
    std::thread::sleep(Duration::from_millis(300));
    capturer.stop();
    assert!(lock(&backend).started.is_empty());
    assert_eq!(status.snapshot().window, None);
}

/// A pick's capture already running when the session turns game: the next poll's refused write
/// stops it.
#[test]
fn a_running_picks_capture_stops_when_the_session_turns_game() {
    let windows: Windows = Arc::new(Mutex::new(Ok(vec![game_window(0x500, 50)])));
    let backend = Arc::new(Mutex::new(BackendWorld::default()));
    let status = Arc::new(GameStatus::new());
    let (mut capturer, _frames) = pick_capture(&status, &windows, &backend);
    within("the capture", || !lock(&backend).started.is_empty());
    status.set_active(true);
    within("its stop", || lock(&backend).stopped >= 1);
    capturer.stop();
    assert_eq!(status.snapshot().window, None);
}

/* ── The launcher rule (game-only-list §6) ── */

const L_EXE: &str = r"C:\Games\Scryde\Launcher\Scryde.exe";
const L_CLASS: &str = "Tauri Window";
/// A title with an account's name in it: never logged.
const L_TITLE: &str = "Scryde — Akkaunt-Aleksei";

fn launcher_binding() -> LauncherBinding {
    LauncherBinding {
        exe: L_EXE.into(),
        class: L_CLASS.into(),
        title: L_TITLE.into(),
        program: L_EXE.into(),
    }
}

/// [`games`] with game 1 under the launcher rule.
fn launcher_games() -> Vec<ListedGame> {
    let mut games = games();
    games[0].launcher = Some(launcher_binding());
    games
}

/// A window of the launcher's program and class, titled `title`, on screen.
fn lwin(hwnd: usize, pid: u32, title: &str) -> WindowInfo {
    WindowInfo {
        hwnd,
        pid,
        class: L_CLASS.into(),
        title: title.into(),
        exe_name: "Scryde.exe".into(),
        exe_path: Some(Ok(L_EXE.into())),
        visible: true,
        minimized: false,
        cloaked: false,
        area: 1280 * 720,
        started: Some(1),
    }
}

const L: usize = 0x700;
const L_PID: u32 = 70;

fn slot_states(table: &WindowTable) -> [Option<SlotState>; 3] {
    ["a1", "a2", "b1"].map(|s| table.state(s, &[]))
}

/// An empty slot of a game under the launcher rule shows its launcher only while exactly one
/// visible window of the launcher's program and class is there, with the title picked: then every
/// empty slot of the game shows it (minimized: minimized); none — closed, which may be opened; two
/// or more, none with the title, a window of its class whose program cannot be read, the same
/// handle in another process — closed and black. A slot's own window or running process comes
/// first; another game is untouched. A list that cannot be read is black.
#[test]
fn the_launcher_shown_is_exactly_one_visible_window_with_its_title() {
    use SlotState::{Closed, Launcher, Minimized, Open, Starting};
    let table = WindowTable::new();
    let games = launcher_games();
    let black = |table: &WindowTable, slot: &str| {
        let v = table.verdict(slot);
        (v.state, v.window.map(|w| (w.hwnd, w.pid)), v.launcher)
    };
    look(&table, &games, vec![]);
    assert_eq!(
        slot_states(&table),
        [Some(Closed), Some(Closed), Some(Closed)]
    );
    assert_eq!(black(&table, "a1"), (GameWindowState::Absent, None, false));

    look(&table, &games, vec![lwin(L, L_PID, L_TITLE)]);
    assert_eq!(
        slot_states(&table),
        [Some(Launcher), Some(Launcher), Some(Closed)]
    );
    assert_eq!(
        black(&table, "a2"),
        (GameWindowState::Shown, Some((L, L_PID)), true)
    );
    assert_eq!(table.shown_window("a1"), Some((L, L_PID)));
    assert_eq!(table.window("a1"), None, "the slot itself stays empty");
    assert_eq!(table.shown_window("b1"), None);

    let hidden = WindowInfo {
        visible: false,
        ..lwin(0x701, L_PID, "Steam friends")
    };
    look(&table, &games, vec![lwin(L, L_PID, L_TITLE), hidden]);
    assert_eq!(
        slot_states(&table)[0],
        Some(Launcher),
        "a hidden window is none"
    );

    let minimized = WindowInfo {
        minimized: true,
        ..lwin(L, L_PID, L_TITLE)
    };
    look(&table, &games, vec![minimized]);
    assert_eq!(slot_states(&table)[0], Some(Minimized));
    assert_eq!(
        black(&table, "a1"),
        (GameWindowState::Minimized, Some((L, L_PID)), true)
    );

    let unclear: [(&str, Vec<WindowInfo>); 5] = [
        (
            "a second window of its program and class",
            vec![lwin(L, L_PID, L_TITLE), lwin(0x701, L_PID, "Friends")],
        ),
        (
            "two with the title",
            vec![lwin(L, L_PID, L_TITLE), lwin(0x701, 71, L_TITLE)],
        ),
        (
            "none with the title",
            vec![lwin(L, L_PID, "Scryde — update")],
        ),
        (
            "a window of its class whose program cannot be read",
            vec![
                lwin(L, L_PID, L_TITLE),
                WindowInfo {
                    exe_path: Some(Err("access denied".into())),
                    ..lwin(0x702, 72, "")
                },
            ],
        ),
        (
            "the same handle in another process, not the launcher's program",
            vec![WindowInfo {
                exe_path: Some(Ok(r"C:\Other\tool.exe".into())),
                exe_name: "tool.exe".into(),
                ..lwin(L, 99, L_TITLE)
            }],
        ),
    ];
    for (why, windows) in unclear {
        look(&table, &games, vec![lwin(L, L_PID, L_TITLE)]);
        look(&table, &games, windows);
        // Past the rest a launcher gone leaves (the last case: no window of it any more).
        table.age_launchers(LAUNCHER_REST);
        assert_eq!(
            slot_states(&table)[..2],
            [Some(Closed), Some(Closed)],
            "{why}"
        );
        assert_eq!(
            black(&table, "a1"),
            (GameWindowState::Absent, None, false),
            "{why}"
        );
        assert_eq!(table.shown_window("a1"), None, "{why}");
    }

    // The game's own window fills a slot: that slot is the game's, the other still the launcher.
    look(
        &table,
        &games,
        vec![lwin(L, L_PID, L_TITLE), win(0x10, 10, 1)],
    );
    assert_eq!(
        slot_states(&table),
        [Some(Open), Some(Launcher), Some(Closed)]
    );
    assert_eq!(
        black(&table, "a1"),
        (GameWindowState::Shown, Some((0x10, 10)), false)
    );
    // Its window gone, its process still running: starting, not the launcher.
    look(&table, &games, vec![lwin(L, L_PID, L_TITLE)]);
    let mut running = Listed::of(vec![lwin(L, L_PID, L_TITLE)]);
    if let Ok(read) = running.read.as_mut() {
        read.processes.push((10, "ScrydeGame.bin".into()));
    }
    look(
        &table,
        &games,
        vec![lwin(L, L_PID, L_TITLE), win(0x10, 10, 1)],
    );
    look_with(&table, &games, &mut running);
    assert_eq!(slot_states(&table)[0], Some(Starting));
    assert!(!black(&table, "a1").2);

    // Unreadable: black, whatever was seen.
    look(&table, &games, vec![lwin(L, L_PID, L_TITLE)]);
    look_with(&table, &games, &mut Listed::failing());
    assert_eq!(black(&table, "a2"), (GameWindowState::Absent, None, false));

    // Without the rule (no launcher in the list): the same window is nothing.
    let table = WindowTable::new();
    look(&table, &self::games(), vec![lwin(L, L_PID, L_TITLE)]);
    assert_eq!(
        slot_states(&table),
        [Some(Closed), Some(Closed), Some(Closed)]
    );
}

/// Opening the launcher: a queued place of a game under the rule asks the helper only while no
/// window of the launcher's program and class is there and the PC can open it; launching until a
/// window comes; none [`LAUNCHER_OPEN_WITHIN`] after the ask is one failure, and three in a row stop
/// it (failed) until the failures are forgotten; a window that comes ends the wait and the count.
/// The game started from it fills the queued place.
#[test]
fn the_launcher_opens_only_while_none_is_there_and_three_failures_stop_it() {
    let table = WindowTable::new();
    let games = launcher_games();
    let t0 = Instant::now();
    let at = |s: u64| t0 + Duration::from_secs(s);
    // The games asked, each once (two queued places of one game are one ask).
    let ask = |table: &WindowTable, slot: &str, launchable: bool, now| {
        let (mut games, sessions) =
            table.orders([("s", slot, None)], |_, _| Ok(0), &[launchable], now);
        games.dedup();
        (games, sessions)
    };
    look(&table, &games, vec![]);
    assert_eq!(ask(&table, "a1", true, at(0)).0, vec![0]);
    assert_eq!(table.state("a1", &[]), Some(SlotState::Launching));
    assert_eq!(
        table.state("a2", &[]),
        Some(SlotState::Closed),
        "not queued"
    );
    // The PC cannot open it now: not asked, not launching, nothing counted.
    assert_eq!(ask(&table, "a1", false, at(30)).0, Vec::<usize>::new());
    assert_eq!(table.state("a1", &[]), Some(SlotState::Closed));
    assert_eq!(ask(&table, "a1", true, at(100)).0, vec![0]);
    assert_eq!(ask(&table, "a1", true, at(159)).0, vec![0]);
    assert_eq!(table.state("a1", &[]), Some(SlotState::Launching));
    for (failure, s) in [(1, 160), (2, 220)] {
        assert_eq!(
            ask(&table, "a1", true, at(s)).0,
            vec![0],
            "after failure {failure}"
        );
        assert_eq!(table.state("a1", &[]), Some(SlotState::Launching));
    }
    assert_eq!(
        ask(&table, "a1", true, at(280)).0,
        Vec::<usize>::new(),
        "third failure"
    );
    assert_eq!(table.state("a1", &[]), Some(SlotState::Failed(None)));
    assert_eq!(table.state("a2", &[]), Some(SlotState::Failed(None)));
    assert_eq!(
        ask(&table, "a2", true, at(400)).0,
        Vec::<usize>::new(),
        "stopped"
    );
    table.rest_launchers("test: no session under the rule");
    assert_eq!(
        table.state("a1", &[]),
        Some(SlotState::Launching),
        "still queued: launching again at once"
    );
    assert_eq!(ask(&table, "a1", true, at(500)).0, vec![0]);

    // Two failures, then the launcher's window comes: the count starts again.
    assert_eq!(ask(&table, "a1", true, at(560)).0, vec![0]);
    assert_eq!(ask(&table, "a1", true, at(620)).0, vec![0]);
    look(&table, &games, vec![lwin(L, L_PID, "Scryde — loading")]);
    assert_eq!(
        ask(&table, "a1", true, at(630)).0,
        Vec::<usize>::new(),
        "a window is there"
    );
    assert_eq!(
        table.state("a1", &[]),
        Some(SlotState::Closed),
        "unclear: black"
    );
    look(&table, &games, vec![lwin(L, L_PID, L_TITLE)]);
    assert_eq!(table.state("a1", &[]), Some(SlotState::Launcher));
    let (launch, sessions) = ask(&table, "a2", true, at(640));
    assert!(launch.is_empty());
    assert!(
        sessions.contains(&"s".to_string()),
        "the orders stay for the game to fill"
    );
    assert_eq!(
        table.state("a2", &[]),
        Some(SlotState::Launcher),
        "a2 not queued"
    );
    // Closed again, past its rest: three more failures are needed to stop it.
    look(&table, &games, vec![]);
    table.age_launchers(LAUNCHER_REST);
    for s in [700, 760, 820] {
        assert_eq!(ask(&table, "a1", true, at(s)).0, vec![0], "at {s}");
    }
    assert_eq!(ask(&table, "a1", true, at(880)).0, Vec::<usize>::new());
    table.rest_launchers("test");

    // The game started from the launcher fills the queued place, not the first free one.
    let table = WindowTable::new();
    look(&table, &games, vec![]);
    assert_eq!(ask(&table, "a2", true, at(0)).0, vec![0]);
    look(&table, &games, vec![lwin(L, L_PID, L_TITLE)]);
    look(
        &table,
        &games,
        vec![lwin(L, L_PID, L_TITLE), win(0x20, 20, 2)],
    );
    assert_eq!(filled(&table), [None, Some(0x20), None]);
    assert_eq!(table.state("a1", &[]), Some(SlotState::Launcher));
}

/// A queued place whose own process runs without a window (starting: the game it last held still
/// running, closing or coming back) does not open the launcher, though no launcher window is there:
/// the launcher is opened only for a vacant place, by the same reading as its state.
#[test]
fn a_queued_place_with_its_process_running_does_not_open_the_launcher() {
    let table = WindowTable::new();
    let games = launcher_games();
    let t0 = Instant::now();
    let ask = |table: &WindowTable, now| {
        table
            .orders([("s", "a1", None)], |_, _| Ok(0), &[true], now)
            .0
    };
    // The game's window filled a1, then went with its process: a1 is vacant, its last process 10.
    look(&table, &games, vec![win(0x10, 10, 1)]);
    look(&table, &games, vec![]);
    assert_eq!(ask(&table, t0), vec![0]);
    assert_eq!(table.state("a1", &[]), Some(SlotState::Launching));
    // Process 10 runs again under the game's name with no window: starting, nothing opened, the
    // opening's clock runs on (one failure when it reaches its limit, not three).
    let mut running = Listed::of(vec![]);
    if let Ok(read) = running.read.as_mut() {
        read.processes.push((10, "ScrydeGame.bin".into()));
    }
    look_with(&table, &games, &mut running);
    assert_eq!(table.state("a1", &[]), Some(SlotState::Starting));
    assert!(ask(&table, t0 + Duration::from_secs(1)).is_empty());
    assert!(ask(&table, t0 + LAUNCHER_OPEN_WITHIN * 4).is_empty());
    // Gone again: vacant, the launcher is opened afresh.
    look(&table, &games, vec![]);
    assert_eq!(ask(&table, t0 + LAUNCHER_OPEN_WITHIN * 5), vec![0]);
    assert_eq!(table.state("a1", &[]), Some(SlotState::Launching));
}

/// The launcher closes itself after «Играть» while the game's process is not yet tied to a place:
/// for [`LAUNCHER_REST`] from when it was last seen it is not opened again and the game's vacant
/// places say starting (black, no window); after the rest they are closed and open it again. A
/// launcher never seen has no rest.
#[test]
fn a_launcher_gone_rests_before_it_is_opened_again() {
    let table = WindowTable::new();
    let games = launcher_games();
    let t0 = Instant::now();
    let ask = |table: &WindowTable, now| {
        let (mut games, _) = table.orders([("s", "a1", None)], |_, _| Ok(0), &[true], now);
        games.dedup();
        games
    };
    look(&table, &games, vec![lwin(L, L_PID, L_TITLE)]);
    assert_eq!(table.state("a1", &[]), Some(SlotState::Launcher));
    look(&table, &games, vec![]);
    assert_eq!(slot_states(&table)[..2], [Some(SlotState::Starting); 2]);
    let v = table.verdict("a1");
    assert_eq!(
        (v.state, v.window.is_none(), v.launcher),
        (GameWindowState::Starting, true, false)
    );
    assert!(
        ask(&table, t0).is_empty(),
        "not reopened over the game starting"
    );
    table.age_launchers(LAUNCHER_REST - Duration::from_secs(1));
    assert_eq!(table.state("a1", &[]), Some(SlotState::Starting));
    assert!(ask(&table, Instant::now()).is_empty());
    table.age_launchers(Duration::from_secs(1));
    assert_eq!(
        table.state("a1", &[]),
        Some(SlotState::Launching),
        "queued, the PC can open it: launching at once"
    );
    assert_eq!(table.verdict("a1").state, GameWindowState::Absent);
    assert_eq!(ask(&table, Instant::now()), vec![0], "after the rest");
    assert_eq!(table.state("a1", &[]), Some(SlotState::Launching));

    // Never seen: no rest.
    let table = WindowTable::new();
    look(&table, &games, vec![]);
    assert_eq!(table.state("a1", &[]), Some(SlotState::Closed));
    assert_eq!(ask(&table, t0), vec![0]);
}

/// Nothing of the launcher's binding — its title, its program's path — is ever logged by the
/// table, whatever it sees.
#[test]
fn the_launchers_title_and_path_are_never_logged() {
    let log = logged(|| {
        let table = WindowTable::new();
        let games = launcher_games();
        look(&table, &games, vec![]);
        table.orders([("s", "a1", None)], |_, _| Ok(0), &[true], Instant::now());
        look(&table, &games, vec![lwin(L, L_PID, L_TITLE)]);
        look(
            &table,
            &games,
            vec![lwin(L, L_PID, L_TITLE), lwin(0x701, 71, "x")],
        );
        look(
            &table,
            &games,
            vec![lwin(L, L_PID, L_TITLE), win(0x10, 10, 1)],
        );
        let _ = table.verdict("a2");
        let _ = format!("{:?}", launcher_games());
        tracing::debug!(games = ?launcher_games(), "test: the list's Debug");
    });
    assert!(log.contains("the game's launcher"), "{log}");
    assert!(!log.contains(L_TITLE) && !log.contains("Akkaunt"), "{log}");
    assert!(
        !log.contains(L_EXE) && !log.contains("Launcher\\Scryde"),
        "{log}"
    );
}

/// A slot's capture shows the launcher window in its place — the status says it is the launcher's,
/// for input — and switches to the game's window started from it like any change of the slot's
/// window, the launcher's mark gone.
#[test]
fn a_slot_capture_shows_the_launcher_then_the_game() {
    let table = Arc::new(WindowTable::new());
    let mut r = slot_rig_of(&table, "a1", Arc::new(launcher_games));
    r.show(Ok(vec![lwin(L, L_PID, L_TITLE)]));
    r.step(0);
    assert_eq!(lock(&r.backend).started, vec![(L, 1)]);
    let snap = r.status.snapshot();
    assert_eq!((snap.window, snap.launcher), (Some((L, L_PID)), true));
    r.status.set_geometry(CaptureGeometry {
        hwnd: L,
        client: ScreenRect {
            left: 0,
            top: 0,
            right: 1280,
            bottom: 720,
        },
        source: (1280, 720),
    });
    assert!(r.status.game_scope().window.expect("in scope").launcher);

    r.show(Ok(vec![lwin(L, L_PID, L_TITLE), win(0x10, 10, 1)]));
    r.step(FINDER_POLL.as_millis() as u64);
    assert_eq!(lock(&r.backend).started, vec![(L, 1), (0x10, 2)]);
    let snap = r.status.snapshot();
    assert_eq!((snap.window, snap.launcher), (Some((0x10, 10)), false));

    // A second launcher window with the game gone: black, nothing shown.
    r.show(Ok(vec![
        lwin(L, L_PID, L_TITLE),
        lwin(0x701, 71, "Friends"),
    ]));
    r.run(2 * FINDER_POLL.as_millis() as u64, 2_000);
    assert_eq!(lock(&r.backend).started.len(), 2, "never shown");
    assert_eq!(r.status.snapshot().state, GameWindowState::Absent);
}

/// The queue's look over game 1's `a1` for a session on it (`on`) or one that has left it.
fn ask_a1(table: &WindowTable, on: bool, now: Instant) -> Vec<usize> {
    let (mut games, _) = table.orders(
        on.then_some(("s", "a1", None)),
        |_, _| {
            if on {
                Ok(0)
            } else {
                Err("test: the session left the place")
            }
        },
        &[true],
        now,
    );
    games.dedup();
    games
}

/// Leaving the place and coming back within the wait does not reset the opening's clock: an
/// opening that reaches [`LAUNCHER_OPEN_WITHIN`] without a launcher window is one failure, left or
/// not, and three end in `failed`.
#[test]
fn leaving_and_returning_does_not_dodge_the_three_failures() {
    let table = WindowTable::new();
    let games = launcher_games();
    look(&table, &games, vec![]);
    let t0 = Instant::now();
    let at = |s: u64| t0 + Duration::from_secs(s);
    for round in 0..3u64 {
        let base = round * 70;
        assert_eq!(ask_a1(&table, true, at(base)), vec![0], "round {round}");
        assert!(ask_a1(&table, false, at(base + 30)).is_empty());
        assert_eq!(table.state("a1", &[]), Some(SlotState::Closed), "left");
        assert_eq!(ask_a1(&table, true, at(base + 50)), vec![0], "back");
        assert!(
            ask_a1(&table, false, at(base + 65)).is_empty(),
            "left again"
        );
    }
    assert_eq!(table.state("a1", &[]), Some(SlotState::Failed(None)));
    assert!(ask_a1(&table, true, at(300)).is_empty(), "no more openings");
}

/// A window of the launcher's program and class seen ends the failures even with no opening
/// under way; the game's own window coming ends an opening under way without a failure.
#[test]
fn a_launcher_seen_or_the_game_coming_resets_the_failures() {
    let table = WindowTable::new();
    let games = launcher_games();
    look(&table, &games, vec![]);
    let t0 = Instant::now();
    let at = |s: u64| t0 + Duration::from_secs(s);
    let two_failures = |table: &WindowTable, from: u64| {
        for round in 0..2u64 {
            let base = from + round * 70;
            assert_eq!(ask_a1(table, true, at(base)), vec![0]);
            assert!(ask_a1(table, false, at(base + 61)).is_empty());
        }
    };
    two_failures(&table, 0);
    // The launcher shows up with nothing waited for, and goes again; past its rest.
    look(&table, &games, vec![lwin(L, L_PID, L_TITLE)]);
    assert!(ask_a1(&table, false, at(200)).is_empty());
    look(&table, &games, vec![]);
    table.age_launchers(LAUNCHER_REST);
    two_failures(&table, 300);
    assert_eq!(
        table.state("a1", &[]),
        Some(SlotState::Closed),
        "two, not three"
    );

    // The game's window comes while an opening is under way: no failure from it.
    assert_eq!(ask_a1(&table, true, at(500)), vec![0]);
    look(&table, &games, vec![win(0x10, 10, 1)]);
    look(&table, &games, vec![]);
    two_failures(&table, 600);
    assert_eq!(
        table.state("a1", &[]),
        Some(SlotState::Closed),
        "started again"
    );
    assert_eq!(ask_a1(&table, true, at(800)), vec![0]);
    assert!(ask_a1(&table, false, at(861)).is_empty());
    assert_eq!(table.state("a1", &[]), Some(SlotState::Failed(None)));
}

/// While the windows cannot be read no launcher is asked for and no launcher window is named for
/// the front; after the next good read, as before.
#[test]
fn an_unreadable_window_list_asks_no_launcher_and_names_none() {
    let table = WindowTable::new();
    let games = launcher_games();
    look(&table, &games, vec![lwin(L, L_PID, L_TITLE)]);
    assert_eq!(table.shown_window("a1"), Some((L, L_PID)));
    look_with(&table, &games, &mut Listed::failing());
    assert_eq!(table.shown_window("a1"), None);
    assert_eq!(table.verdict("a1").window, None);

    let table = WindowTable::new();
    look(&table, &games, vec![]);
    let t0 = Instant::now();
    assert_eq!(ask_a1(&table, true, t0), vec![0]);
    look_with(&table, &games, &mut Listed::failing());
    assert!(ask_a1(&table, true, t0 + Duration::from_secs(1)).is_empty());
    assert_eq!(table.state("a1", &[]), Some(SlotState::Closed));
    look(&table, &games, vec![]);
    assert_eq!(ask_a1(&table, true, t0 + Duration::from_secs(2)), vec![0]);
    assert_eq!(table.state("a1", &[]), Some(SlotState::Launching));
}

/// The launcher's failures and rest belong to its game and to that launcher: another game at the
/// same position, or another launcher picked, starts clean.
#[test]
fn another_game_or_launcher_at_the_same_position_starts_clean() {
    let table = WindowTable::new();
    let games = launcher_games();
    look(&table, &games, vec![]);
    let t0 = Instant::now();
    let at = |s: u64| t0 + Duration::from_secs(s);
    for round in 0..3u64 {
        assert_eq!(ask_a1(&table, true, at(round * 61)), vec![0]);
    }
    assert!(ask_a1(&table, true, at(183)).is_empty());
    assert_eq!(table.state("a1", &[]), Some(SlotState::Failed(None)));

    let mut other_launcher = launcher_games();
    if let Some(l) = other_launcher[0].launcher.as_mut() {
        l.exe = r"C:\Games\Scryde\Launcher\Other.exe".into();
    }
    look(&table, &other_launcher, vec![]);
    assert_eq!(
        table.state("a1", &[]),
        Some(SlotState::Closed),
        "another launcher"
    );

    look(&table, &games, vec![lwin(L, L_PID, L_TITLE)]);
    look(&table, &games, vec![]);
    assert_eq!(table.state("a1", &[]), Some(SlotState::Starting), "resting");
    let mut other_game = launcher_games();
    other_game[0].id = "g9".into();
    look(&table, &other_game, vec![]);
    assert_eq!(
        table.state("a1", &[]),
        Some(SlotState::Closed),
        "another game: no rest"
    );
}

/// What the game's page says of its launcher: two or more visible windows of its program and
/// class — by the same reading that leaves the place black — and nothing for one, a hidden second
/// one, or another program's.
#[test]
fn a_launcher_with_several_windows_is_told_from_one() {
    let many = |windows: Vec<WindowInfo>| {
        launcher_has_many(&launcher_binding(), &mut Listed::with(windows, Vec::new()))
    };
    let one = lwin(L, L_PID, L_TITLE);
    let friends = lwin(0x701, L_PID, "Friends");
    let hidden = WindowInfo {
        visible: false,
        ..friends.clone()
    };
    let other = WindowInfo {
        exe_path: Some(Ok(r"C:\Other\other.exe".into())),
        ..friends.clone()
    };
    assert_eq!(many(vec![]), Ok(false));
    assert_eq!(many(vec![friends.clone()]), Ok(false));
    assert_eq!(many(vec![one.clone(), hidden]), Ok(false));
    assert_eq!(many(vec![one.clone(), other]), Ok(false));
    assert_eq!(many(vec![one, friends]), Ok(true));
    assert!(launcher_has_many(&launcher_binding(), &mut Listed::failing()).is_err());
}
