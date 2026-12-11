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
            binding: binding(),
            slots: vec!["a1".into(), "a2".into()],
            shown: Default::default(),
        },
        ListedGame {
            binding: GameBinding::new(OTHER_EXE, OTHER_CLASS),
            slots: vec!["b1".into()],
            shown: Default::default(),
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
    fn windows_of(&mut self, _bindings: &[GameBinding]) -> Result<TableRead, String> {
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
    fn windows_of(&mut self, _bindings: &[GameBinding]) -> Result<TableRead, String> {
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
    fn windows_of(&mut self, bindings: &[GameBinding]) -> Result<TableRead, String> {
        if let Some(mut newer) = self.newer.take() {
            self.table.refresh(games, &mut newer);
        }
        self.mine.windows_of(bindings)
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

/// A new window goes to the claimed slot; the claim is used by that fill (a later window takes
/// the first free slot again); a filled slot cannot be claimed; a released claim sends nothing.
#[test]
fn a_new_window_goes_to_the_claimed_slot_once() {
    let table = WindowTable::new();
    look(&table, &games(), vec![]);
    assert!(table.claim("a2"));
    assert!(!table.claim("nope"), "no such slot");
    look(&table, &games(), vec![win(0x10, 10, 1)]);
    assert_eq!(filled(&table), [None, Some(0x10), None]);
    assert!(!table.claim("a2"), "a filled slot is not claimed");
    // Its window closes; the next new one goes to the first free slot, not the old claim.
    look(&table, &games(), vec![]);
    look(&table, &games(), vec![win(0x20, 20, 2)]);
    assert_eq!(filled(&table), [Some(0x20), None, None]);

    let table = WindowTable::new();
    look(&table, &games(), vec![]);
    assert!(table.claim("a2"));
    table.release_claim(0);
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
            binding: binding(),
            slots: vec!["a1".into()],
            shown: Default::default(),
        },
        ListedGame {
            binding: binding(),
            slots: vec!["c1".into()],
            shown: Default::default(),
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
    let failed = &[GameLaunch::Failed];
    let table = WindowTable::new();
    look(&table, &games(), vec![]);
    assert_eq!(table.state("a1", none), Some(SlotState::Closed));
    assert_eq!(table.state("nope", none), None);
    assert!(table.claim("a1"));
    assert_eq!(table.state("a1", launching), Some(SlotState::Launching));
    assert_eq!(
        table.state("a2", launching),
        Some(SlotState::Closed),
        "not claimed"
    );
    assert!(table.claim("b1"));
    assert_eq!(
        table.state("b1", launching),
        Some(SlotState::Closed),
        "game 2's launch is its own"
    );
    assert_eq!(
        table.state("b1", &[GameLaunch::None, GameLaunch::Pending]),
        Some(SlotState::Launching)
    );
    assert_eq!(table.state("a2", failed), Some(SlotState::Failed));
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
    look(&table, &games(), vec![win(0x30, 10, 2)]);
    assert_eq!(filled(&table), [None, Some(0x30), None]);
    assert_eq!(table.state("a1", &[]), Some(SlotState::Closed));
    assert_eq!(table.state("a2", &[]), Some(SlotState::Open));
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
        binding: GameBinding::new(OTHER_EXE, OTHER_CLASS),
        slots: vec!["a1".into(), "a2".into()],
        shown: Default::default(),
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
        assert!(table.claim("a2"));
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
            games: Arc::new(games),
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
    fn windows_of(&mut self, bindings: &[GameBinding]) -> Result<TableRead, String> {
        self.inner.windows_of(bindings)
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
