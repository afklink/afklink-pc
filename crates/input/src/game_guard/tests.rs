//! The game guard against a fake PC: a foreground window the test sets, a `SetForegroundWindow` that
//! Windows refuses or grants, the windows under each pixel (the game's, an always-on-top window of
//! another program over part of it, a child of another process inside it), and the planner's press
//! target. Nothing here touches Windows.
#![allow(clippy::unwrap_used)]

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use afklink_core::game::ScreenRect;
use afklink_core::traits::{GameFocus, GameInputWindow, GameScope, InputScope};
use afklink_protocol::{GameWindowState, InputMessage, KeySource, Mods};

use super::{
    activation_pixel, sendinput_reaches, Activation, Admission, GameGuard, GuardHost, GuiThread,
    Reach, WindowAt, ACTIVATION_EVERY, FOCUS_ATTEMPT_EVERY, RETURN_SETTLES,
};
use crate::cursor_sync::{Elevation, ForegroundInfo};

const GAME: usize = 0x40666;
const GAME_PID: u32 = 6888;
const NOTEPAD: usize = 0x20;
const NOTEPAD_PID: u32 = 4242;
const OVERLAY: usize = 0x30;
const OVERLAY_PID: u32 = 5151;
/// Another window of the game's own process: a dialog of the game.
const GAME_DIALOG: usize = 0x41000;
/// A game's launcher shown in its place, and a dropdown of the launcher's own process.
const LAUNCHER: usize = 0x60000;
const LAUNCHER_PID: u32 = 7777;
const LAUNCHER_POPUP: usize = 0x61000;

/// The game's client area: a windowed game at +12+47, 3576×2268.
fn client() -> ScreenRect {
    ScreenRect {
        left: 12,
        top: 47,
        right: 3588,
        bottom: 2315,
    }
}

fn game() -> InputScope {
    InputScope::Game(GameScope {
        state: GameWindowState::Shown,
        window: Some(GameInputWindow {
            hwnd: GAME,
            pid: GAME_PID,
            client: client(),
            launcher: false,
        }),
    })
}

fn not_shown(state: GameWindowState) -> InputScope {
    InputScope::Game(GameScope {
        state,
        window: None,
    })
}

struct FakePc {
    foreground: usize,
    /// `SetForegroundWindow` brings the window to the front (else Windows refuses, as it usually
    /// does a background program).
    grants: bool,
    attempts: Vec<usize>,
    /// Windows grants the call that comes after the unassigned key.
    grants_after_key: bool,
    /// Windows' yes changes the front only later, as it does.
    late: bool,
    /// The calls made after the key, and the keys sent.
    again: Vec<usize>,
    keys: u32,
    keyed: bool,
    key_answer: Result<bool, String>,
    raised: Vec<usize>,
    raise_answer: Result<(), String>,
    /// An ordinary window of Notepad's over this rectangle: a raise puts the game above it.
    cover: Option<(i32, i32, i32, i32)>,
    /// The process the game's handle is of now.
    game_pid: u32,
    /// What happens on the PC during a call: the first `SetForegroundWindow` of an attempt, the key,
    /// the one after it, the reads of the window in front.
    on_call: Option<fn(&mut FakePc)>,
    on_key: Option<fn(&mut FakePc)>,
    on_again: Option<fn(&mut FakePc)>,
    on_describe: Option<fn(&mut FakePc)>,
    on_gui: Option<fn(&mut FakePc)>,
    front_mode_error: bool,
    /// The exe of any program's window but the overlay's.
    exe: Result<String, String>,
    target: Option<(i32, i32)>,
    /// An always-on-top window of another program over this rectangle (right, bottom exclusive).
    overlay: Option<(i32, i32, i32, i32)>,
    /// A child window of another process inside the game's window, over this rectangle.
    embedded: Option<(i32, i32, i32, i32)>,
    /// The primary monitor.
    screen: (i32, i32),
    window_error: bool,
    elevation: Option<Elevation>,
    driver_open: bool,
    /// Mouse buttons the paths hold, as their books say.
    buttons: u32,
    /// Windows whose process was opened for a line (`describe`).
    described: u32,
    /// The top-level window, and its process, under every pixel no other window covers.
    main: (usize, u32),
    /// A dropdown of the launcher's own process over this rectangle (its own top-level window).
    popup: Option<(i32, i32, i32, i32)>,
    /// What `GetGUIThreadInfo` answers, and how often it was read.
    gui: Result<GuiThread, String>,
    gui_reads: u32,
    /// The mode of the window in front, where it is not the launcher's.
    front_mode: Option<&'static str>,
}

impl FakePc {
    fn new() -> Self {
        Self {
            foreground: GAME,
            grants: false,
            attempts: Vec::new(),
            grants_after_key: false,
            late: false,
            again: Vec::new(),
            keys: 0,
            keyed: false,
            key_answer: Ok(false),
            raised: Vec::new(),
            raise_answer: Ok(()),
            cover: None,
            game_pid: GAME_PID,
            on_call: None,
            on_key: None,
            on_again: None,
            on_describe: None,
            on_gui: None,
            front_mode_error: false,
            exe: Ok("notepad.exe".into()),
            target: Some((1000, 1000)),
            overlay: None,
            embedded: None,
            screen: (3600, 2400),
            window_error: false,
            elevation: Some(Elevation {
                foreground: false,
                agent: false,
                exe: "notepad.exe".into(),
            }),
            driver_open: true,
            buttons: 0,
            described: 0,
            main: (GAME, GAME_PID),
            popup: None,
            gui: Ok(GuiThread {
                mode: None,
                focus_root: LAUNCHER,
            }),
            gui_reads: 0,
            front_mode: None,
        }
    }
}

fn inside(r: Option<(i32, i32, i32, i32)>, px: i32, py: i32) -> bool {
    r.is_some_and(|(x0, y0, x1, y1)| (x0..x1).contains(&px) && (y0..y1).contains(&py))
}

impl GuardHost for FakePc {
    fn foreground(&mut self) -> usize {
        self.foreground
    }

    fn window_pid(&mut self, window: usize) -> u32 {
        match window {
            GAME => self.game_pid,
            GAME_DIALOG => GAME_PID,
            LAUNCHER | LAUNCHER_POPUP => LAUNCHER_PID,
            OVERLAY => OVERLAY_PID,
            NOTEPAD => NOTEPAD_PID,
            _ => 0,
        }
    }

    fn describe(&mut self, window: usize) -> ForegroundInfo {
        assert!(
            window != GAME && window != GAME_DIALOG,
            "the game's own process is never opened"
        );
        self.described += 1;
        // Not the look's own read, which comes before the attempt.
        if !self.attempts.is_empty() {
            self.on_describe.inspect(|happens| happens(self));
        }
        let exe = if window == OVERLAY {
            Ok("overlay.exe".into())
        } else {
            self.exe.clone()
        };
        ForegroundInfo {
            pid: NOTEPAD_PID,
            exe,
            elevated: Ok(false),
            agent_elevated: Ok(false),
        }
    }

    fn screen(&mut self) -> (i32, i32) {
        self.screen
    }

    fn set_foreground(&mut self, window: usize) -> Result<bool, String> {
        let after_key = std::mem::take(&mut self.keyed);
        if after_key {
            self.again.push(window);
        } else {
            self.attempts.push(window);
        }
        let granted = self.grants || (after_key && self.grants_after_key);
        if granted && !self.late {
            self.foreground = window;
        }
        let happens = if after_key {
            self.on_again
        } else {
            self.on_call
        };
        happens.inspect(|happens| happens(self));
        Ok(granted)
    }

    fn unassigned_key(&mut self) -> Result<bool, String> {
        self.keys += 1;
        self.keyed = self.key_answer.is_ok();
        self.on_key.inspect(|happens| happens(self));
        self.key_answer.clone()
    }

    fn raise(&mut self, window: usize) -> Result<(), String> {
        self.raised.push(window);
        if self.raise_answer.is_ok() {
            self.cover = None;
        }
        self.raise_answer.clone()
    }

    fn window_at(&mut self, px: i32, py: i32) -> Result<WindowAt, String> {
        if self.window_error {
            return Err("WindowFromPoint: no window there".into());
        }
        let (main, main_pid) = self.main;
        Ok(if inside(self.popup, px, py) {
            WindowAt {
                hwnd: LAUNCHER_POPUP,
                pid: LAUNCHER_PID,
                root: LAUNCHER_POPUP,
                root_pid: LAUNCHER_PID,
            }
        } else if inside(self.overlay, px, py) {
            WindowAt {
                hwnd: OVERLAY,
                pid: OVERLAY_PID,
                root: OVERLAY,
                root_pid: OVERLAY_PID,
            }
        } else if inside(self.cover, px, py) {
            WindowAt {
                hwnd: NOTEPAD,
                pid: NOTEPAD_PID,
                root: NOTEPAD,
                root_pid: NOTEPAD_PID,
            }
        } else if inside(self.embedded, px, py) {
            WindowAt {
                hwnd: 0x50,
                pid: OVERLAY_PID,
                root: main,
                root_pid: main_pid,
            }
        } else {
            WindowAt {
                hwnd: main,
                pid: main_pid,
                root: main,
                root_pid: main_pid,
            }
        })
    }

    fn press_target(&mut self) -> Option<(i32, i32)> {
        self.target
    }

    fn foreground_elevation(&mut self) -> Option<Elevation> {
        self.elevation.clone()
    }

    fn driver_open(&self) -> bool {
        self.driver_open
    }

    fn held_buttons(&mut self) -> u32 {
        self.buttons
    }

    fn gui_thread(&mut self, window: usize) -> Result<GuiThread, String> {
        if window != LAUNCHER {
            assert_ne!(window, GAME, "nor the game's");
            if self.front_mode_error {
                return Err("GetGUIThreadInfo: denied".into());
            }
            self.on_gui.inspect(|happens| happens(self));
            return Ok(GuiThread {
                mode: self.front_mode,
                focus_root: window,
            });
        }
        self.gui_reads += 1;
        self.gui.clone()
    }
}

struct Rig {
    guard: GameGuard,
    pc: FakePc,
    t0: Instant,
    now: Instant,
}

impl Rig {
    fn new() -> Self {
        Self::with(GameGuard::default())
    }

    fn with(guard: GameGuard) -> Self {
        let t0 = Instant::now();
        Self {
            guard,
            pc: FakePc::new(),
            t0,
            now: t0,
        }
    }

    fn at(&mut self, ms: u64) {
        self.now = self.t0 + Duration::from_millis(ms);
    }

    fn admit(&mut self, event: InputMessage, scope: &InputScope) -> Admission {
        self.guard.admit(&event, scope, &mut self.pc, self.now)
    }

    /// Whether `event` in game scope goes through (as it is).
    fn passes(&mut self, event: InputMessage) -> bool {
        let admitted = self.admit(event.clone(), &game());
        match admitted.event {
            Some(out) => {
                assert_eq!(out, event, "passed unchanged");
                true
            }
            None => false,
        }
    }

    fn watch(&mut self, scope: &InputScope) -> (GameFocus, bool) {
        let InputScope::Game(game) = scope else {
            unreachable!("the watch runs in game-only mode")
        };
        self.guard.watch(game, &mut self.pc, self.now)
    }
}

fn key(code: &str, down: bool) -> InputMessage {
    key_from(code, down, None)
}

/// A key the viewer tagged as one of its own (`k.src`), or not.
fn key_from(code: &str, down: bool, src: Option<KeySource>) -> InputMessage {
    InputMessage::Key {
        d: u8::from(down),
        code: code.into(),
        key: None,
        mods: None,
        src,
    }
}

const CELL: Option<KeySource> = Some(KeySource::Cell);
const SHEET: Option<KeySource> = Some(KeySource::Sheet);

fn m(x: f64, y: f64) -> InputMessage {
    InputMessage::Move { x, y }
}

fn rel() -> InputMessage {
    InputMessage::Rel {
        dx: 0.01,
        dy: 0.0,
        s: None,
        x: None,
        y: None,
    }
}

fn text(t: &str) -> InputMessage {
    InputMessage::Text {
        text: t.into(),
        game: None,
    }
}

fn wheel() -> InputMessage {
    InputMessage::Wheel {
        dx: 0.0,
        dy: 100.0,
        mode: None,
        game: Some(true),
    }
}

/* ── The foreground gate ── */

/// The game has the front: everything goes. Another window takes it: moves, presses, key-downs,
/// the wheel, text and combos are dropped, everything held is released once, and releases always
/// pass; the game is asked back at most every two seconds, on the viewer's input only. Once Windows
/// has refused (armed), nothing passes either; a press asks for an activation click.
#[test]
fn input_goes_only_while_the_game_has_the_front_and_releases_always_pass() {
    let mut r = Rig::new();
    let first = r.admit(m(0.5, 0.5), &game());
    assert_eq!(first.event, Some(m(0.5, 0.5)));
    assert!(!first.release, "the session's first look: nothing held yet");
    assert!(r.passes(InputMessage::Down { b: 0 }));
    assert!(r.passes(key("KeyW", true)));
    assert!(r.passes(r_up_of_button()));

    // Notepad takes the front.
    r.at(100);
    r.pc.foreground = NOTEPAD;
    let lost = r.admit(rel(), &game());
    assert_eq!(lost.event, None, "a move into Notepad is dropped");
    assert!(lost.release, "what the game held is released at once");
    assert_eq!(r.pc.attempts, vec![GAME], "and the game asked back");
    for event in [
        m(0.2, 0.2),
        rel(),
        InputMessage::Down { b: 0 },
        key("KeyA", true),
        wheel(),
        text("hi"),
        InputMessage::Combo {
            name: "ctrl_alt_del".into(),
        },
    ] {
        let a = r.admit(event.clone(), &game());
        assert_eq!(
            a.event, None,
            "{event:?} goes nowhere until the game has the front"
        );
        assert!(!a.release, "released once, not per event");
    }
    // Releases pass: a button, the key held before, everything.
    for event in [
        InputMessage::Up { b: 0 },
        key("KeyW", false),
        key("KeyA", false),
        InputMessage::ReleaseAll,
    ] {
        assert_eq!(
            r.admit(event.clone(), &game()).event,
            Some(event.clone()),
            "{event:?} always passes"
        );
    }
    assert_eq!(r.pc.attempts.len(), 1, "one attempt per two seconds");

    // The focus watch looks, never asks.
    for ms in [500, 1_000, 3_000, 5_000] {
        r.at(ms);
        assert_eq!(r.watch(&game()), (GameFocus::Unfocused, false));
    }
    assert_eq!(r.pc.attempts.len(), 1, "the watch never asks the game back");

    // The viewer's next input, two seconds on: asked again. Windows grants it this time.
    r.at(5_100);
    r.pc.grants = true;
    assert_eq!(
        r.admit(rel(), &game()).event,
        None,
        "this move is still dropped"
    );
    assert_eq!(r.pc.attempts, vec![GAME, GAME]);
    assert_eq!(r.pc.foreground, GAME);
    let back = r.admit(m(0.5, 0.5), &game());
    assert_eq!(
        back.event,
        Some(m(0.5, 0.5)),
        "the game has the front again"
    );
    assert!(!back.release);
}

fn r_up_of_button() -> InputMessage {
    InputMessage::Up { b: 0 }
}

/// With the viewer idle, the focus watch alone sees the game lose the front and releases what is
/// held (a held W would auto-repeat into Notepad); a window that stops being shown releases too.
#[test]
fn the_focus_watch_releases_when_the_game_loses_the_front_with_no_input() {
    let mut r = Rig::new();
    assert!(r.passes(key("KeyW", true)));
    assert_eq!(r.watch(&game()), (GameFocus::Focused, false));
    r.pc.foreground = NOTEPAD;
    r.at(50);
    assert_eq!(r.watch(&game()), (GameFocus::Unfocused, true));
    assert_eq!(r.watch(&game()), (GameFocus::Unfocused, false), "once");
    // Another window after Notepad: still unfocused, nothing more to release.
    r.pc.foreground = 0;
    assert_eq!(r.watch(&game()), (GameFocus::Unfocused, false));
    r.pc.foreground = GAME;
    assert_eq!(r.watch(&game()), (GameFocus::Focused, false));
    // Minimized while focused.
    let minimized = not_shown(GameWindowState::Minimized);
    assert_eq!(r.watch(&minimized), (GameFocus::NotShown, true));
    assert!(r.pc.attempts.is_empty());
}

/// A dialog of the game's own in front: not the picture the viewer sees, so input is held back all
/// the same — and the game's process is not opened to say so (the fake PC fails the test if it is).
#[test]
fn a_window_of_the_games_own_process_in_front_is_not_the_game() {
    let log = logged(tracing::Level::DEBUG, || {
        let mut r = Rig::new();
        assert!(r.passes(m(0.5, 0.5)));
        r.pc.foreground = GAME_DIALOG;
        let a = r.admit(InputMessage::Down { b: 0 }, &game());
        assert_eq!(a.event, None);
        assert!(a.release);
        assert_eq!(r.watch(&game()), (GameFocus::Unfocused, false));
    });
    assert!(
        log.contains("another window of the game's own process has the front"),
        "{log}"
    );
    assert!(log.contains("game input: press dropped"), "{log}");
}

/// Absent, starting, minimized, not captured yet: nothing but releases, and no attempt to bring a
/// window that is not shown to the front.
#[test]
fn a_window_that_is_not_shown_takes_nothing_but_releases() {
    for state in [
        GameWindowState::Absent,
        GameWindowState::Starting,
        GameWindowState::Minimized,
    ] {
        let mut r = Rig::new();
        let scope = not_shown(state);
        for event in [
            m(0.5, 0.5),
            rel(),
            InputMessage::Down { b: 1 },
            key("KeyW", true),
            text("hi"),
            wheel(),
        ] {
            assert_eq!(r.admit(event, &scope).event, None, "{state:?}");
        }
        for event in [
            InputMessage::Up { b: 1 },
            key("KeyW", false),
            InputMessage::ReleaseAll,
        ] {
            assert_eq!(r.admit(event.clone(), &scope).event, Some(event));
        }
        assert!(r.pc.attempts.is_empty());
    }
}

/// Game-only mode turned on while the viewer holds something on the desktop: released, so a Win or
/// a Shift held there does not act in the game (or open Start on its release).
#[test]
fn entering_game_only_mode_releases_what_the_desktop_held() {
    let mut r = Rig::new();
    let a = r.admit(key("MetaLeft", true), &InputScope::Desktop);
    assert_eq!(
        a.event,
        Some(key("MetaLeft", true)),
        "on the desktop Win is Win"
    );
    assert!(!a.release);
    let a = r.admit(m(0.5, 0.5), &game());
    assert!(a.release, "entering the game releases the desktop's");
    assert_eq!(
        r.admit(key("MetaLeft", false), &game()).event,
        None,
        "that Win was released already: its release goes nowhere (no Start menu)"
    );
    // And back to the desktop: nothing to release.
    assert!(!r.admit(m(0.5, 0.5), &InputScope::Desktop).release);
}

/* ── Escape keys ── */

/// Every escape the owner listed is blocked, whichever key of the combination comes second; the
/// blocked key's release is dropped with it, the other key's passes: nothing is stranded.
#[test]
fn escape_keys_are_blocked_and_their_releases_dropped_with_them() {
    /// A key, down or up, and whether it passes.
    type Step = (&'static str, bool, bool);
    let cases: &[(&str, &[Step])] = &[
        (
            "Win alone",
            &[("MetaLeft", true, false), ("MetaLeft", false, false)],
        ),
        (
            "right Win",
            &[("MetaRight", true, false), ("MetaRight", false, false)],
        ),
        (
            "OS key",
            &[("OSLeft", true, false), ("OSLeft", false, false)],
        ),
        (
            "Win+D",
            &[
                ("MetaLeft", true, false),
                ("KeyD", true, false),
                ("KeyD", false, false),
                ("MetaLeft", false, false),
                ("KeyD", true, true),
                ("KeyD", false, true),
            ],
        ),
        (
            "Alt+Tab",
            &[
                ("AltLeft", true, true),
                ("Tab", true, false),
                ("Tab", true, false),
                ("Tab", false, false),
                ("AltLeft", false, true),
                ("Tab", true, true),
                ("Tab", false, true),
            ],
        ),
        (
            "Tab, then Alt",
            &[
                ("Tab", true, true),
                ("AltRight", true, false),
                ("Tab", true, true),
                ("AltRight", false, false),
                ("Tab", false, true),
            ],
        ),
        (
            "Alt+Esc",
            &[
                ("AltRight", true, true),
                ("Escape", true, false),
                ("Escape", false, false),
                ("AltRight", false, true),
            ],
        ),
        (
            "Ctrl+Esc",
            &[
                ("ControlLeft", true, true),
                ("Escape", true, false),
                ("Escape", false, false),
                ("ControlLeft", false, true),
                ("Escape", true, true),
                ("Escape", false, true),
            ],
        ),
        (
            "Ctrl+Shift+Esc",
            &[
                ("ControlRight", true, true),
                ("ShiftLeft", true, true),
                ("Escape", true, false),
                ("Escape", false, false),
                ("ShiftLeft", false, true),
                ("ControlRight", false, true),
            ],
        ),
        (
            "Esc, then Ctrl",
            &[
                ("Escape", true, true),
                ("ControlLeft", true, false),
                ("ControlLeft", false, false),
                ("Escape", false, true),
            ],
        ),
        (
            "Alt+F4 passes (not blocked for anyone)",
            &[
                ("AltLeft", true, true),
                ("F4", true, true),
                ("F4", true, true),
                ("F4", false, true),
                ("AltLeft", false, true),
            ],
        ),
        (
            "F4, then Alt: passes too",
            &[
                ("F4", true, true),
                ("AltRight", true, true),
                ("AltRight", false, true),
                ("F4", false, true),
            ],
        ),
        (
            "ordinary keys and Alt+Shift",
            &[
                ("KeyW", true, true),
                ("AltLeft", true, true),
                ("ShiftLeft", true, true),
                ("ShiftLeft", false, true),
                ("AltLeft", false, true),
                ("KeyW", false, true),
            ],
        ),
    ];
    for (name, steps) in cases {
        let mut r = Rig::new();
        for (i, &(code, down, passes)) in steps.iter().enumerate() {
            assert_eq!(
                r.passes(key(code, down)),
                passes,
                "{name}, step {i}: {code} {}",
                if down { "down" } else { "up" }
            );
        }
    }
}

/// The `combo` message (`ctrl_alt_del`, and any name a newer viewer may send) is blocked.
#[test]
fn combos_are_blocked() {
    let mut r = Rig::new();
    assert!(!r.passes(InputMessage::Combo {
        name: "ctrl_alt_del".into()
    }));
    assert!(!r.passes(InputMessage::Combo {
        name: "something_newer".into()
    }));
}

/// Alt+F4 is the one shortcut of GameGuard's list that passes, for a guest too: either way round, with either Alt, and right after an escape beside it
/// was blocked — the guard has one key list for every session, whoever is connected.
#[test]
fn alt_f4_passes_for_everyone_while_the_other_escapes_stay_blocked() {
    let mut r = Rig::new();
    for alt in ["AltLeft", "AltRight"] {
        assert!(r.passes(key(alt, true)));
        assert!(!r.passes(key("Tab", true)), "{alt}+Tab still blocked");
        assert!(!r.passes(key("Tab", false)));
        assert!(r.passes(key("F4", true)), "{alt}+F4 passes");
        assert!(r.passes(key("F4", false)));
        assert!(!r.passes(key("Escape", true)), "{alt}+Esc still blocked");
        assert!(!r.passes(key("Escape", false)));
        assert!(r.passes(key(alt, false)));
    }
    assert!(r.passes(key("F4", true)));
    assert!(r.passes(key("AltLeft", true)), "F4, then Alt");
    assert!(r.passes(key("AltLeft", false)));
    assert!(r.passes(key("F4", false)));
    assert_eq!(
        r.guard.stats.keys_blocked, 4,
        "Tab and Esc twice, nothing else"
    );
    // Nothing of it was held back as a dropped key either.
    assert_eq!(r.guard.stats.keys_dropped, 0);
}

/// A key's `mods` never decide: what counts is what is down on the PC through us. And `ra` forgets
/// both what was held and what was blocked, so Tab after it is Tab.
#[test]
fn combinations_are_judged_on_what_is_down_and_forgotten_on_release_all() {
    let mut r = Rig::new();
    let with_alt = InputMessage::Key {
        d: 1,
        code: "KeyQ".into(),
        key: None,
        mods: Some(Mods {
            alt: true,
            ..Mods::default()
        }),
        src: None,
    };
    assert!(r.passes(with_alt));
    assert!(r.passes(key("AltLeft", true)));
    assert!(!r.passes(key("Tab", true)));
    assert!(r.passes(InputMessage::ReleaseAll));
    assert!(r.passes(key("Tab", true)), "nothing is down after `ra`");
    assert!(r.passes(key("Tab", false)));
}

/// A Win key blocked in game-only mode whose release comes after the mode was turned off: dropped
/// all the same. A Win pressed on the desktop is the desktop's.
#[test]
fn a_blocked_keys_release_is_dropped_after_the_mode_is_off_too() {
    let mut r = Rig::new();
    assert!(!r.passes(key("MetaLeft", true)));
    assert_eq!(
        r.admit(key("MetaLeft", false), &InputScope::Desktop).event,
        None
    );
    assert_eq!(
        r.admit(key("MetaLeft", true), &InputScope::Desktop).event,
        Some(key("MetaLeft", true))
    );
    assert_eq!(
        r.admit(key("MetaLeft", false), &InputScope::Desktop).event,
        Some(key("MetaLeft", false))
    );
    // A lone Win release on the desktop passes as it always did.
    assert_eq!(
        r.admit(key("MetaRight", false), &InputScope::Desktop).event,
        Some(key("MetaRight", false))
    );
}

/* ── Text ── */

#[test]
fn text_goes_by_the_driver_in_game_only_mode_and_to_an_elevated_window() {
    let game_text = |t: &str| InputMessage::Text {
        text: t.into(),
        game: Some(true),
    };
    // Game-only: always the driver's typing.
    let mut r = Rig::new();
    assert_eq!(r.admit(text("gg"), &game()).event, Some(game_text("gg")));
    r.pc.driver_open = false;
    assert_eq!(
        r.admit(text("gg"), &game()).event,
        Some(game_text("gg")),
        "without the driver it goes by Unicode further down, as game text does"
    );

    let desktop = InputScope::Desktop;
    let elevated = |agent: bool| {
        Some(Elevation {
            foreground: true,
            agent,
            exe: "Taskmgr.exe".into(),
        })
    };
    // An ordinary window: Unicode, as ever.
    let mut r = Rig::new();
    assert_eq!(r.admit(text("hi"), &desktop).event, Some(text("hi")));
    // An elevated window, the driver open: typed through it.
    r.pc.elevation = elevated(false);
    assert_eq!(r.admit(text("hi"), &desktop).event, Some(game_text("hi")));
    // The same, no driver: Unicode (Windows may drop it; nothing else can reach it).
    r.pc.driver_open = false;
    assert_eq!(r.admit(text("hi"), &desktop).event, Some(text("hi")));
    // The agent elevated too: Unicode reaches it.
    r.pc.driver_open = true;
    r.pc.elevation = elevated(true);
    assert_eq!(r.admit(text("hi"), &desktop).event, Some(text("hi")));
    // Unreadable: Unicode.
    r.pc.elevation = None;
    assert_eq!(r.admit(text("hi"), &desktop).event, Some(text("hi")));
    // The viewer's game text stays game text.
    assert_eq!(
        r.admit(game_text("hi"), &desktop).event,
        Some(game_text("hi"))
    );
}

/// The decision text and the wheel share (the wheel takes it in the router): through the driver only
/// for a window that runs elevated while the agent does not, and only with the driver open.
#[test]
fn text_and_the_wheel_share_one_decision_on_the_foreground_windows_elevation() {
    let window = |foreground: bool, agent: bool| Elevation {
        foreground,
        agent,
        exe: "x.exe".into(),
    };
    for (elevation, driver_open, want) in [
        (Some(window(true, false)), true, Reach::Driver),
        (Some(window(true, false)), false, Reach::ElevatedNoDriver),
        (Some(window(true, true)), true, Reach::BothElevated),
        (Some(window(false, false)), true, Reach::Ordinary),
        // An elevated agent reaches an ordinary window too.
        (Some(window(false, true)), true, Reach::Ordinary),
        (None, true, Reach::Unknown),
        (None, false, Reach::Unknown),
    ] {
        assert_eq!(
            Reach::of(elevation.as_ref(), driver_open),
            want,
            "{elevation:?}, driver open: {driver_open}"
        );
    }
}

/// The guard passes the wheel as it comes, marked or not, on the desktop and to the focused game:
/// where it goes is the router's to decide when it is sent.
#[test]
fn the_guard_passes_the_wheel_unchanged() {
    let desktop_wheel = InputMessage::Wheel {
        dx: 0.0,
        dy: 4.0,
        mode: None,
        game: None,
    };
    let mut r = Rig::new();
    r.pc.elevation = Some(Elevation {
        foreground: true,
        agent: false,
        exe: "Taskmgr.exe".into(),
    });
    for event in [desktop_wheel, wheel()] {
        assert_eq!(
            r.admit(event.clone(), &InputScope::Desktop).event,
            Some(event.clone())
        );
        assert!(r.passes(event));
    }
}

/* ── Presses onto the game only ── */

#[test]
fn a_press_lands_only_on_a_window_of_the_games_process() {
    let mut r = Rig::new();
    // An always-on-top window of another program over the game's top-right corner, and a child
    // window of another process embedded in the game's window lower down.
    r.pc.overlay = Some((3000, 47, 3588, 400));
    r.pc.embedded = Some((100, 2000, 600, 2300));

    r.pc.target = Some((1800, 1181));
    assert!(r.passes(InputMessage::Down { b: 0 }), "the game's window");
    assert!(r.passes(InputMessage::Up { b: 0 }));

    r.pc.target = Some((3200, 200));
    assert!(
        !r.passes(InputMessage::Down { b: 0 }),
        "the overlay swallows no click"
    );
    assert!(
        r.passes(InputMessage::Up { b: 0 }),
        "the release passes all the same"
    );

    r.pc.target = Some((300, 2100));
    assert!(
        r.passes(InputMessage::Down { b: 2 }),
        "a child of another process inside the game's window is the game's"
    );
    assert!(r.passes(InputMessage::Up { b: 2 }));

    r.pc.target = None;
    assert!(
        !r.passes(InputMessage::Down { b: 0 }),
        "where it would land is unknown"
    );
    r.pc.target = Some((1800, 1181));
    r.pc.window_error = true;
    assert!(
        !r.passes(InputMessage::Down { b: 0 }),
        "the window there cannot be read"
    );
    // Moves are not presses: they are confined by the planner, not dropped here.
    assert!(r.passes(m(0.99, 0.01)));
}

/* ── The game in front, but covered where the viewer presses ── */

/// The game has the front, but another program's window lies over it at the press point: the
/// press is dropped and from then the focus watch says `unfocused` (no release: the game still has
/// the front), until a press lands on the game.
#[test]
fn a_press_dropped_over_another_window_makes_the_watch_say_unfocused_until_one_lands() {
    let mut r = Rig::new();
    r.pc.overlay = Some((3000, 47, 3588, 400));
    assert_eq!(r.watch(&game()), (GameFocus::Focused, false));

    r.pc.target = Some((3200, 200));
    assert!(
        !r.passes(InputMessage::Down { b: 0 }),
        "the cover swallows no click"
    );
    assert!(r.passes(InputMessage::Up { b: 0 }));
    r.at(100);
    assert_eq!(
        r.watch(&game()),
        (GameFocus::Unfocused, false),
        "covered: told unfocused, nothing released (the game still has the front)"
    );
    // Moves and keys still go to the game: it has the front.
    assert!(r.passes(m(0.5, 0.5)));
    assert!(r.passes(key("KeyQ", true)));
    assert!(r.passes(key("KeyQ", false)));
    r.at(200);
    assert!(!r.passes(InputMessage::Down { b: 0 }), "still covered");
    assert_eq!(r.watch(&game()), (GameFocus::Unfocused, false));

    // The cover is gone (raised above it, or closed): the next press lands, and the mark goes.
    r.pc.overlay = None;
    r.at(300);
    assert!(r.passes(InputMessage::Down { b: 0 }));
    assert!(r.passes(InputMessage::Up { b: 0 }));
    assert_eq!(r.watch(&game()), (GameFocus::Focused, false));
}

/// Covered is not armed: the game has the front, so a press on the cover asks for no activation
/// click and no `SetForegroundWindow`, however often it comes.
#[test]
fn a_covered_game_never_arms_nor_clicks() {
    let mut r = Rig::new();
    r.pc.overlay = Some((3000, 47, 3588, 400));
    r.admit(m(0.95, 0.05), &game());
    r.pc.target = Some((3200, 200));
    for i in 0..10 {
        r.at(i * 1_500);
        let admitted = r.admit(InputMessage::Down { b: 0 }, &game());
        assert_eq!(admitted.event, None, "the cover swallows no click");
        assert_eq!(admitted.activate, None, "no activation click");
        assert!(!admitted.release);
        assert!(r.passes(InputMessage::Up { b: 0 }));
        assert_eq!(r.watch(&game()), (GameFocus::Unfocused, false));
    }
    assert!(
        r.pc.attempts.is_empty(),
        "the game is never asked back: it has the front"
    );
    assert_eq!(r.guard.armed, None);
}

/// A press that is dropped for another reason — where it lands unknown, the window there unreadable
/// — or one that lands on a child window embedded in the game, does not mark the game covered.
#[test]
fn only_another_programs_window_at_the_press_marks_the_game_covered() {
    let mut r = Rig::new();
    r.pc.target = None;
    assert!(!r.passes(InputMessage::Down { b: 0 }));
    assert_eq!(r.watch(&game()), (GameFocus::Focused, false));
    r.pc.target = Some((1800, 1181));
    r.pc.window_error = true;
    assert!(!r.passes(InputMessage::Down { b: 0 }));
    assert_eq!(r.watch(&game()), (GameFocus::Focused, false));
    r.pc.window_error = false;
    r.pc.embedded = Some((100, 2000, 600, 2300));
    r.pc.target = Some((300, 2100));
    assert!(r.passes(InputMessage::Down { b: 0 }));
    assert_eq!(r.watch(&game()), (GameFocus::Focused, false));
}

/// The mark belongs to the look it was found in: the game losing the front, not being shown, or its
/// window changing clears it, and the game back in front is `focused` again.
#[test]
fn the_covered_mark_goes_when_the_look_changes() {
    let mut r = Rig::new();
    r.pc.overlay = Some((3000, 47, 3588, 400));
    r.pc.target = Some((3200, 200));
    assert!(!r.passes(InputMessage::Down { b: 0 }));
    assert_eq!(r.watch(&game()), (GameFocus::Unfocused, false));

    // Another window takes the front, then the game has it again.
    r.pc.foreground = NOTEPAD;
    r.at(100);
    assert_eq!(r.watch(&game()), (GameFocus::Unfocused, true));
    r.pc.foreground = GAME;
    r.at(200);
    assert_eq!(r.watch(&game()), (GameFocus::Focused, false));

    // Covered again, once the return has settled; the game's window goes (not shown), then comes
    // back.
    r.at(600);
    assert!(!r.passes(InputMessage::Down { b: 0 }));
    assert_eq!(r.watch(&game()), (GameFocus::Unfocused, false));
    r.at(700);
    assert_eq!(
        r.watch(&not_shown(GameWindowState::Minimized)),
        (GameFocus::NotShown, true)
    );
    r.at(800);
    assert_eq!(r.watch(&game()), (GameFocus::Focused, false));

    // Covered again; the game relaunched: a new window of its in front.
    assert!(!r.passes(InputMessage::Down { b: 0 }));
    assert_eq!(r.watch(&game()), (GameFocus::Unfocused, false));
    let relaunched = InputScope::Game(GameScope {
        state: GameWindowState::Shown,
        window: Some(GameInputWindow {
            hwnd: GAME_DIALOG,
            pid: GAME_PID,
            client: client(),
            launcher: false,
        }),
    });
    r.pc.foreground = GAME_DIALOG;
    r.at(900);
    assert_eq!(
        r.watch(&relaunched),
        (GameFocus::Focused, true),
        "another window in front for the place: everything held is released"
    );
}

/// The viewer's move brings the game back, and its press comes before Windows has put the game above
/// the other window: the press is dropped, but the game is not taken as covered. Once
/// [`RETURN_SETTLES`] has passed the same press marks it, and each return starts the time afresh.
/// (A game that had the front all along is marked at once: the tests above.)
#[test]
fn a_press_right_behind_the_games_return_is_dropped_but_marks_nothing() {
    let settles = RETURN_SETTLES.as_millis() as u64;
    let log = logged(tracing::Level::DEBUG, || {
        let mut r = Rig::new();
        r.pc.overlay = Some((3000, 47, 3588, 400));
        r.pc.target = Some((3200, 200));
        r.pc.grants = true;
        // The second return comes long after the first has settled.
        for start in [0, 10_000] {
            r.pc.foreground = NOTEPAD;
            r.at(start);
            assert_eq!(r.watch(&game()).0, GameFocus::Unfocused);
            assert!(!r.passes(m(0.95, 0.05)), "the move only asks for the game");
            assert_eq!(r.pc.foreground, GAME, "and Windows gives it the front");

            for ms in [0, 1, settles - 1] {
                r.at(start + ms);
                assert!(!r.passes(InputMessage::Down { b: 0 }), "dropped at {ms} ms");
                assert!(r.passes(InputMessage::Up { b: 0 }));
                assert_eq!(
                    r.watch(&game()),
                    (GameFocus::Focused, false),
                    "not covered at {ms} ms"
                );
            }
            r.at(start + settles);
            assert!(!r.passes(InputMessage::Down { b: 0 }));
            assert_eq!(
                r.watch(&game()),
                (GameFocus::Unfocused, false),
                "a cover that stayed"
            );
        }
        r.guard.reset("test", r.now);
        assert_eq!(r.guard.returned_at, None);
    });
    let line = log
        .lines()
        .find(|l| l.contains("only just come back to the front"))
        .unwrap_or_else(|| panic!("no line for the press that marks nothing: {log}"));
    assert!(line.contains("since_return_us=0"), "{line}");
}

/// The mark's setting names the window over the game (its exe), and its clearing says why; a flood
/// of presses on the cover opens no process past the gated line.
#[test]
fn the_covered_mark_is_said_when_set_and_cleared_and_the_flood_stays_cheap() {
    let mut described = 0;
    let log = logged(tracing::Level::DEBUG, || {
        let mut r = Rig::new();
        r.pc.overlay = Some((3000, 47, 3588, 400));
        r.pc.target = Some((3200, 200));
        assert!(!r.passes(InputMessage::Down { b: 0 }));
        for i in 1..=50 {
            r.at(i * 10);
            assert!(!r.passes(InputMessage::Down { b: 0 }));
            assert!(r.passes(InputMessage::Up { b: 0 }));
        }
        described = r.pc.described;
        // The second's line, while covered.
        r.at(1_000);
        assert_eq!(r.watch(&game()), (GameFocus::Unfocused, false));
        r.pc.overlay = None;
        r.at(1_100);
        assert!(r.passes(InputMessage::Down { b: 0 }));
        r.at(2_200);
        r.admit(m(0.5, 0.5), &game());
    });
    assert_eq!(
        described, 1,
        "one process opened for 51 presses on the same cover"
    );
    let set = log
        .lines()
        .find(|l| l.contains("taken as covered"))
        .unwrap_or_else(|| {
            panic!(
                "no covered line:
{log}"
            )
        });
    for said in ["overlay.exe", "elevated=false", "game_pid=6888"] {
        assert!(set.contains(said), "{said:?} missing: {set}");
    }
    let cleared = log
        .lines()
        .find(|l| l.contains("no longer covered: a press landed"))
        .unwrap_or_else(|| {
            panic!(
                "no clearing line:
{log}"
            )
        });
    assert!(cleared.contains("was_pid=5151"), "{cleared}");
    assert!(
        log.contains("covered=true"),
        "the second's line says it:
{log}"
    );
    // The look, the mark, the gated burst of drops, two seconds' lines, the clearing.
    assert!(log.lines().count() <= 14, "{log}");
}

/* ── Logs ── */

/// A writer the log-capture tests read back.
#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn logged(level: tracing::Level, f: impl FnOnce()) -> String {
    let capture = Capture::default();
    let writer = capture.clone();
    let ours = tracing::Dispatch::new(
        tracing_subscriber::fmt()
            .with_max_level(level)
            .with_ansi(false)
            .without_time()
            .with_writer(move || writer.clone())
            .finish(),
    );
    // See `typing::tests::logged`: a second live dispatcher makes tracing ask every one of them.
    let _second = tracing::Dispatch::new(tracing_subscriber::registry());
    tracing::dispatcher::with_default(&ours, f);
    let log = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    log
}

/// Transitions, attempts, blocks, dropped presses and the text's route at `debug`, and one
/// aggregate a second — never a line per event: three seconds of a moving finger with Notepad in
/// front are a handful of lines.
#[test]
fn every_decision_is_said_once_and_the_drops_are_aggregated() {
    let log = logged(tracing::Level::DEBUG, || {
        let mut r = Rig::new();
        r.pc.overlay = Some((3000, 47, 3588, 400));
        r.admit(m(0.5, 0.5), &game());
        r.pc.foreground = NOTEPAD;
        for i in 0..180 {
            r.at(i * 16);
            r.admit(rel(), &game());
        }
        r.pc.foreground = GAME;
        r.at(3_000);
        r.admit(key("MetaLeft", true), &game());
        r.admit(key("MetaLeft", false), &game());
        r.admit(key("AltLeft", true), &game());
        r.admit(key("Tab", true), &game());
        // Past the game's return: the window over it is a cover.
        r.at(3_000 + RETURN_SETTLES.as_millis() as u64);
        r.pc.target = Some((3200, 200));
        r.admit(InputMessage::Down { b: 0 }, &game());
        // A text no log word contains ("gg" is in `src="untagged"`).
        r.admit(text("qz9"), &game());
        r.admit(text("qz9"), &game());
        r.at(4_400);
        r.admit(m(0.5, 0.5), &game());
    });
    let lines = log.lines().count();
    // Notepad's refusal arms the guard: the arming, its look and the game's return are a line each,
    // and each of the two attempts says its key and its raise.
    assert!(lines <= 22, "{lines} debug lines:\n{log}");
    // The key log's line for the second of keys: the viewer's keyboard's only counted.
    assert!(log.contains("keys: presses"), "{log}");
    assert!(log.contains("other=1 dropped=2"), "{log}");
    for said in [
        "the game's window has the front",
        "another window has the front",
        "notepad.exe",
        "SetForegroundWindow",
        "key=MetaLeft",
        "combo=\"Win\"",
        "combo=\"Alt+Tab\"",
        "press dropped: another program's window is over the game",
        "overlay.exe",
        "text route",
        "moves_dropped=",
        "focus_attempts=",
        "an unassigned key, and SetForegroundWindow again window=0x40666 foreground=0x20 \
         answer=Ok(false) release_sent_again=false",
        "the game's window raised above the windows not always on top",
        "keys_blocked=2",
        "presses_off_game=1",
    ] {
        assert!(log.contains(said), "{said:?} missing:\n{log}");
    }
    assert_eq!(
        log.matches("text route").count(),
        1,
        "said on a change only:\n{log}"
    );
    assert!(
        !log.contains("game input: held back"),
        "a drop at debug:\n{log}"
    );
    assert!(!log.contains("qz9"), "never the text:\n{log}");

    let trace = logged(tracing::Level::TRACE, || {
        let mut r = Rig::new();
        r.pc.foreground = NOTEPAD;
        r.admit(rel(), &game());
    });
    assert!(trace.contains("game input: held back"), "{trace}");
}

/* ── Which keys: the key log (`crate::key_log`) ── */

/// The game's window goes away a moment after the viewer's key cells.
/// The transition line says what was really down then (`released=true` alone is not "a key was
/// held"), and the flight recorder says which keys of ours came last — the viewer's own keyboard's
/// only counted.
#[test]
fn when_the_game_goes_away_the_log_says_what_was_held_and_which_of_our_keys_came_last() {
    let log = logged(tracing::Level::DEBUG, || {
        let mut r = Rig::new();
        assert!(r.passes(m(0.5, 0.5)));
        // The `l2` preset: the Alt+B cell, F1, and the fixed Ctrl held; a tap of the viewer's own
        // keyboard among them.
        r.at(100);
        for (code, down) in [
            ("AltLeft", true),
            ("KeyB", true),
            ("KeyB", false),
            ("AltLeft", false),
            ("F1", true),
            ("F1", false),
            ("ControlLeft", true),
        ] {
            assert!(r.passes(key_from(code, down, CELL)));
        }
        r.at(200);
        assert!(r.passes(key("KeyQ", true)));
        assert!(r.passes(key("KeyQ", false)));
        // A mouse button held too, on the paths' books.
        r.pc.buttons = 1;
        // The game quits: its window is gone.
        r.at(1_100);
        assert_eq!(
            r.watch(&not_shown(GameWindowState::Absent)),
            (GameFocus::NotShown, true)
        );
        // Shown again later, nothing held: released=false, and held_* all naught.
        r.pc.buttons = 0;
        r.at(9_000);
        assert_eq!(r.watch(&game()), (GameFocus::Focused, false));
    });
    let gone = log
        .lines()
        .find(|l| l.contains("cannot take input"))
        .unwrap_or_else(|| panic!("no transition line:\n{log}"));
    for said in [
        "from=\"focused\"",
        "state=\"absent\"",
        "released=true",
        "held_keys=0",
        "held_mods=1",
        "held_buttons=1",
        "held_ours=ControlLeft",
        "held_other=0",
        "releases were sent whether or not anything was held",
    ] {
        assert!(gone.contains(said), "{said:?} missing: {gone}");
    }
    let recorder = log
        .lines()
        .find(|l| l.contains("keys: the last of ours"))
        .unwrap_or_else(|| panic!("no recorder line:\n{log}"));
    for said in [
        "no longer shown",
        "recorded=7",
        "cell AltLeft down -1000ms, cell KeyB down -1000ms",
        "cell ControlLeft down -1000ms",
        "untagged_since_oldest=2",
        "untagged_last_ms=900",
    ] {
        assert!(recorder.contains(said), "{said:?} missing: {recorder}");
    }
    let back = log
        .lines()
        .find(|l| l.contains("the game's window has the front") && l.contains("not_shown"))
        .unwrap_or_else(|| panic!("no line for the window back:\n{log}"));
    for said in [
        "released=false",
        "held_keys=0",
        "held_mods=0",
        "held_ours=-",
    ] {
        assert!(back.contains(said), "{said:?} missing: {back}");
    }
    assert!(
        !log.contains("KeyQ"),
        "a key of the viewer's keyboard named:\n{log}"
    );
    assert_eq!(log.matches("keys: the last of ours").count(), 1, "{log}");
}

/// The game losing the front writes the recorder out too (the viewer may go on pressing while it is
/// held back, and push the keys before it out of the recorder); so does Alt+F4 let through, with the
/// F4 that made it.
#[test]
fn losing_the_front_and_alt_f4_write_the_recorder_out() {
    let log = logged(tracing::Level::DEBUG, || {
        let mut r = Rig::new();
        assert!(r.passes(key_from("Tab", true, SHEET)));
        assert!(r.passes(key_from("Tab", false, SHEET)));
        r.pc.foreground = NOTEPAD;
        r.at(50);
        assert_eq!(r.watch(&game()), (GameFocus::Unfocused, true));
        r.pc.foreground = GAME;
        r.at(100);
        assert_eq!(r.watch(&game()), (GameFocus::Focused, false));
        assert!(r.passes(key_from("AltLeft", true, CELL)));
        assert!(r.passes(key_from("F4", true, CELL)));
    });
    let lines: Vec<&str> = log
        .lines()
        .filter(|l| l.contains("keys: the last of ours"))
        .collect();
    assert_eq!(lines.len(), 2, "{log}");
    assert!(lines[0].contains("lost the front"), "{}", lines[0]);
    assert!(
        lines[0].contains("sheet Tab down -50ms, sheet Tab up -50ms"),
        "{}",
        lines[0]
    );
    assert!(lines[1].contains("Alt+F4 let through"), "{}", lines[1]);
    assert!(
        lines[1].contains("cell AltLeft down -0ms, cell F4 down -0ms"),
        "{}",
        lines[1]
    );
    let passes = log
        .lines()
        .find(|l| l.contains("Alt+F4 passes"))
        .unwrap_or_else(|| panic!("{log}"));
    assert!(
        passes.contains("key=F4") && passes.contains("src=\"cell\""),
        "{passes}"
    );
}

/// A blocked key is said with the combination for every source, and with where it came from; the key
/// itself only when it is ours or a key of the combination — under a held Win, any key of the
/// viewer's keyboard is `-`.
#[test]
fn a_blocked_key_names_its_combination_and_source_but_not_a_key_of_the_viewers_keyboard() {
    let log = logged(tracing::Level::TRACE, || {
        let mut r = Rig::new();
        assert!(!r.passes(key("MetaLeft", true)));
        assert!(!r.passes(key("KeyR", true)));
        assert!(!r.passes(key("KeyR", true)), "its repeat");
        assert!(!r.passes(key("KeyR", false)));
        assert!(!r.passes(key_from("KeyE", true, CELL)));
        assert!(!r.passes(key("MetaLeft", false)));
        assert!(r.passes(key_from("AltLeft", true, CELL)));
        assert!(!r.passes(key_from("Tab", true, CELL)));
    });
    assert!(
        log.contains(r#"key=MetaLeft combo="Win" src="untagged""#),
        "{log}"
    );
    assert!(
        log.contains(r#"key=- combo="Win+key" src="untagged""#),
        "{log}"
    );
    assert!(
        log.contains(r#"key=KeyE combo="Win+key" src="cell""#),
        "{log}"
    );
    assert!(
        log.contains(r#"key=Tab combo="Alt+Tab" src="cell""#),
        "{log}"
    );
    assert!(
        !log.contains("KeyR"),
        "a key of the viewer's keyboard named:\n{log}"
    );
}

/// The key log's line a second, in any mode: on the desktop too, and between events when the cursor
/// poll asks.
#[test]
fn the_keys_line_goes_out_once_a_second_in_any_mode() {
    let log = logged(tracing::Level::DEBUG, || {
        let mut r = Rig::new();
        for code in ["KeyW", "KeyA"] {
            r.admit(key(code, true), &InputScope::Desktop);
            r.admit(key(code, false), &InputScope::Desktop);
        }
        r.admit(key_from("F5", true, CELL), &InputScope::Desktop);
        r.admit(key_from("F5", false, CELL), &InputScope::Desktop);
        r.at(999);
        r.guard.flush_keys_if_due(r.now);
        r.at(1_000);
        r.guard.flush_keys_if_due(r.now);
    });
    assert_eq!(log.matches("keys: presses").count(), 1, "{log}");
    let line = log
        .lines()
        .find(|l| l.contains("keys: presses"))
        .unwrap_or_else(|| panic!("no keys line:\n{log}"));
    assert!(line.contains("cells=F5 "), "{line}");
    assert!(line.contains("other=2"), "{line}");
    assert!(line.contains("ups=3"), "{line}");
    assert!(line.contains("window_ms=1000"), "{line}");
    assert!(!log.contains("KeyW") && !log.contains("KeyA"), "{log}");
}

/// Two seconds between attempts, whatever the viewer sends in between.
#[test]
fn the_game_is_asked_back_at_most_every_two_seconds() {
    let mut r = Rig::new();
    r.pc.foreground = NOTEPAD;
    let every = u64::try_from(FOCUS_ATTEMPT_EVERY.as_millis()).unwrap();
    for ms in (0..10_000).step_by(16) {
        r.at(ms);
        r.admit(rel(), &game());
    }
    let expected = usize::try_from(10_000 / every + 1).unwrap();
    assert!(
        (expected - 1..=expected).contains(&r.pc.attempts.len()),
        "{} attempts in 10 s",
        r.pc.attempts.len()
    );
}

/* ── A flood of distinct keys (KB-6) ── */

/// Ten thousand distinct key codes, on the desktop and then in game-only mode under a held Win
/// (where every new key is blocked as `Win+key`): the guard's books and its key log's stay at the
/// cap, the full book is warned once, and the per-event lines stop at the line gate's burst — the
/// rest are counted in the aggregate.
#[test]
fn a_flood_of_distinct_keys_keeps_the_books_and_the_lines_bounded() {
    use super::MAX_GUARD_KEYS;
    use crate::line_gate::LineGate;
    let mut books = Vec::new();
    let log = logged(tracing::Level::DEBUG, || {
        let mut r = Rig::new();
        for i in 0..10_000 {
            r.admit(key(&format!("C{i}"), true), &InputScope::Desktop);
        }
        books.push(r.guard.books());
        r.admit(InputMessage::ReleaseAll, &InputScope::Desktop);

        let mut r = Rig::new();
        assert!(!r.passes(key("MetaLeft", true)), "Win is blocked");
        for i in 0..10_000 {
            assert!(!r.passes(key(&format!("C{i}"), true)), "Win+key is blocked");
        }
        books.push(r.guard.books());
        // Past the cap a blocked key is not booked, so its release passes: nothing of it was down.
        assert!(r.passes(key("C9999", false)));
    });
    assert_eq!(
        books[0],
        (MAX_GUARD_KEYS, 0, MAX_GUARD_KEYS),
        "desktop: held at the cap"
    );
    assert_eq!(books[1], (0, MAX_GUARD_KEYS, 0), "game: blocked at the cap");
    assert_eq!(
        log.matches("book of keys is full").count(),
        2,
        "once a guard:\n{log}"
    );
    let blocked_lines = log.matches("game input: key blocked").count();
    assert!(
        blocked_lines <= LineGate::BURST as usize,
        "{blocked_lines} key-blocked lines"
    );
    let lines = log.lines().count();
    assert!(
        lines <= 40,
        "{lines} debug lines for 20 000 key messages:\n{log}"
    );
}

/* ── The activation click: the viewer's click asks for the game ── */

fn down(b: u8) -> InputMessage {
    InputMessage::Down { b }
}

/// Armed by a refused attempt: nothing of the viewer's passes but releases; a press asks for one
/// activation click at the viewer's last target (its pixel in the game's client area) and goes
/// nowhere itself — at most one a second. The viewer is told `unfocused` all along.
#[test]
fn armed_nothing_passes_and_a_press_asks_for_one_activation_click() {
    let mut r = Rig::new();
    assert!(r.passes(m(0.5, 0.5)));
    r.pc.foreground = NOTEPAD;
    assert!(!r.passes(m(0.5, 0.5)), "the move that asks the game back");
    assert_eq!(r.pc.attempts, vec![GAME]);
    for event in [
        m(0.5, 0.5),
        rel(),
        key("KeyW", true),
        wheel(),
        text("hi"),
        InputMessage::Combo {
            name: "ctrl_alt_del".into(),
        },
    ] {
        let a = r.admit(event.clone(), &game());
        assert_eq!((a.event, a.activate), (None, None), "{event:?}");
    }
    let a = r.admit(down(0), &game());
    assert_eq!(a.event, None, "the press itself goes nowhere");
    assert_eq!(
        a.activate,
        Some(Activation {
            button: 0,
            px: 12 + 1788,
            py: 47 + 1134,
            screen: (3600, 2400),
            game: GAME,
        }),
        "one click at the viewer's target"
    );
    assert!(
        r.passes(InputMessage::Up { b: 0 }),
        "its release passes, as every release"
    );
    r.at(500);
    let again = r.admit(down(2), &game());
    assert_eq!(
        (again.event, again.activate),
        (None, None),
        "not within a second"
    );
    r.at(1_000 + u64::try_from(ACTIVATION_EVERY.as_millis()).unwrap());
    assert!(
        r.admit(down(2), &game()).activate.is_some(),
        "a second later"
    );
    assert_eq!(r.watch(&game()).0, GameFocus::Unfocused);
    // The click brought the game: input goes as usual.
    r.pc.foreground = GAME;
    assert!(r.passes(key("KeyW", true)));
    assert!(r.passes(down(0)));
}

/// No click — the press goes nowhere all the same, the reason said — with no target yet, a target
/// off the primary monitor or outside the picture, another program's window over the pixel, or the
/// window there unreadable. A child window of another process inside the game's passes the press
/// rule, as a press would.
#[test]
fn no_activation_click_off_the_monitor_off_the_game_or_without_a_target() {
    let log = logged(tracing::Level::DEBUG, || {
        let arm = |r: &mut Rig| {
            r.pc.foreground = NOTEPAD;
            r.admit(text("x"), &game());
        };
        let mut r = Rig::new();
        arm(&mut r);
        assert_eq!(r.admit(down(0), &game()).activate, None, "no target");

        // The game's window across the monitor's right edge: 0.9 of it lies off the monitor.
        let mut r = Rig::new();
        arm(&mut r);
        let wide = InputScope::Game(GameScope {
            state: GameWindowState::Shown,
            window: Some(GameInputWindow {
                hwnd: GAME,
                pid: GAME_PID,
                client: ScreenRect {
                    left: 3000,
                    top: 0,
                    right: 4000,
                    bottom: 1000,
                },
                launcher: false,
            }),
        });
        r.admit(m(0.9, 0.5), &wide);
        assert_eq!(r.admit(down(0), &wide).activate, None, "off the monitor");

        for (overlay, error) in [(Some((1700, 1100, 1900, 1300)), false), (None, true)] {
            let mut r = Rig::new();
            arm(&mut r);
            r.admit(m(0.5, 0.5), &game());
            r.pc.overlay = overlay;
            r.pc.window_error = error;
            assert_eq!(r.admit(down(0), &game()).activate, None);
        }
        let mut r = Rig::new();
        arm(&mut r);
        r.admit(m(0.5, 0.5), &game());
        r.pc.embedded = Some((1700, 1100, 1900, 1300));
        assert!(
            r.admit(down(0), &game()).activate.is_some(),
            "embedded child"
        );
    });
    for why in [
        "no target of the viewer's pointer yet",
        "the pixel is off the primary monitor",
        "not the game's (pid 6888)",
        "cannot be read",
    ] {
        assert!(log.contains(why), "{why:?} missing:\n{log}");
    }
    assert_eq!(
        log.matches("no activation click for the viewer's press")
            .count(),
        4,
        "{log}"
    );
}

/// The pixel: the target in the game's client area, never past its edges; nothing off the primary
/// monitor, outside the picture or not a number.
#[test]
fn the_activation_pixel_is_in_the_game_and_on_the_monitor() {
    let area = client();
    let screen = (3600, 2400);
    assert_eq!(activation_pixel((0.0, 0.0), area, screen), Ok((12, 47)));
    assert_eq!(activation_pixel((1.0, 1.0), area, screen), Ok((3587, 2314)));
    assert_eq!(activation_pixel((0.5, 0.5), area, screen), Ok((1800, 1181)));
    assert!(activation_pixel((1.2, 0.5), area, screen).is_err());
    assert!(activation_pixel((f64::NAN, 0.5), area, screen).is_err());
    let off = ScreenRect {
        left: -800,
        top: 0,
        right: 800,
        bottom: 600,
    };
    assert!(
        activation_pixel((0.1, 0.5), off, screen).is_err(),
        "left of the monitor"
    );
    assert_eq!(activation_pixel((0.75, 0.5), off, screen), Ok((400, 300)));
    let empty = ScreenRect {
        left: 5,
        top: 5,
        right: 5,
        bottom: 9,
    };
    assert!(activation_pixel((0.5, 0.5), empty, screen).is_err());
}

/// `SendInput` does not click a game that runs elevated while the agent does not (UIPI); otherwise,
/// or not known, it does.
#[test]
fn sendinput_does_not_click_an_elevated_game_from_an_ordinary_agent() {
    let info = |elevated: Result<bool, String>, agent: Result<bool, String>| ForegroundInfo {
        pid: GAME_PID,
        exe: Ok("game.exe".into()),
        elevated,
        agent_elevated: agent,
    };
    assert!(sendinput_reaches(&info(Ok(true), Ok(false))).is_err());
    assert!(sendinput_reaches(&info(Ok(true), Ok(true))).is_ok());
    assert!(sendinput_reaches(&info(Ok(false), Ok(false))).is_ok());
    assert!(sendinput_reaches(&info(Err("denied".into()), Ok(false))).is_ok());
}

/// No exe is looked at for the arming: any other program's window that keeps the front after a
/// refused attempt — Notepad, a window whose process cannot be read — arms it alike. No window in
/// front (the secure desktop, the lock screen, a switch) and a dialog of the game's own never do;
/// an attempt Windows grants arms nothing.
#[test]
fn any_other_programs_window_arms_the_guard_alike() {
    for front in [NOTEPAD, 0x99] {
        let mut r = Rig::new();
        r.admit(m(0.5, 0.5), &game());
        r.pc.foreground = front;
        assert!(
            r.admit(down(0), &game()).activate.is_none(),
            "{front:#x}: before"
        );
        assert!(
            r.admit(down(0), &game()).activate.is_some(),
            "{front:#x}: armed"
        );
    }
    for front in [GAME_DIALOG, 0] {
        let mut r = Rig::new();
        r.admit(m(0.5, 0.5), &game());
        r.pc.foreground = front;
        for ms in [0, 2_100, 4_200] {
            r.at(ms);
            assert!(
                r.admit(down(0), &game()).activate.is_none(),
                "{front:#x}: never"
            );
        }
        assert_eq!(
            r.pc.attempts.len(),
            3,
            "{front:#x}: still asked for, as before"
        );
    }
    let mut r = Rig::new();
    r.admit(m(0.5, 0.5), &game());
    r.pc.foreground = NOTEPAD;
    r.pc.grants = true;
    assert!(r.admit(down(0), &game()).activate.is_none());
    assert!(
        r.passes(key("KeyW", true)),
        "the game has the front: no spell"
    );
}

/// The spell is one window's: another window taking the front starts a new one, asked for first
/// (at most every two seconds, as before); the game coming back ends it.
#[test]
fn the_spell_ends_when_another_window_or_the_game_takes_the_front() {
    let mut r = Rig::new();
    r.admit(m(0.5, 0.5), &game());
    r.pc.foreground = NOTEPAD;
    r.admit(text("x"), &game());
    r.at(500);
    r.pc.foreground = OVERLAY;
    assert!(
        r.admit(down(0), &game()).activate.is_none(),
        "not armed on the overlay"
    );
    r.at(2_100);
    r.admit(text("x"), &game());
    assert_eq!(r.pc.attempts.len(), 2);
    assert!(
        r.admit(down(0), &game()).activate.is_some(),
        "armed on the overlay"
    );
    r.pc.foreground = GAME;
    assert!(r.passes(key("KeyW", true)));
    r.pc.foreground = OVERLAY;
    r.at(5_000);
    assert!(
        r.admit(down(0), &game()).activate.is_none(),
        "asked for again first"
    );
}

/// Windows' yes is the end of it, also while the front has not changed yet: no key, no raise.
#[test]
fn a_call_windows_accepts_sends_no_key_and_raises_nothing() {
    for late in [false, true] {
        let mut r = Rig::new();
        r.pc.foreground = NOTEPAD;
        (r.pc.grants, r.pc.late) = (true, late);
        r.admit(rel(), &game());
        assert_eq!(r.pc.attempts, vec![GAME]);
        assert_eq!((r.pc.keys, r.pc.raised.len()), (0, 0), "late: {late}");
    }
}

/// Refused, then granted after the key, whether or not its release had to be sent again: the
/// window is not raised, also while the front has not changed yet.
#[test]
fn a_refused_call_is_made_again_after_the_key() {
    for (resent, late) in [(false, false), (true, false), (false, true)] {
        let mut r = Rig::new();
        r.pc.foreground = NOTEPAD;
        (r.pc.grants_after_key, r.pc.late) = (true, late);
        r.pc.key_answer = Ok(resent);
        r.admit(rel(), &game());
        assert_eq!((r.pc.keys, &r.pc.again), (1, &vec![GAME]));
        assert!(r.pc.raised.is_empty(), "late: {late}");
        assert_eq!(r.passes(key("KeyW", true)), !late, "the game has the front");
    }
}

/// Refused twice under another window: the game is raised, and the viewer's next press clicks it
/// where the other window lay before. Not raised (an elevated game), the press finds that window.
#[test]
fn a_window_refused_twice_is_raised_and_the_next_press_clicks_it() {
    for raise_answer in [Ok(()), Err("access denied".to_string())] {
        let raises = raise_answer.is_ok();
        let mut r = Rig::new();
        r.admit(m(0.5, 0.5), &game());
        r.pc.foreground = OVERLAY;
        r.pc.cover = Some((0, 0, 3600, 2400));
        r.pc.raise_answer = raise_answer;
        assert!(r.admit(down(0), &game()).activate.is_none(), "asked first");
        assert_eq!((r.pc.keys, &r.pc.again), (1, &vec![GAME]));
        assert_eq!(r.pc.raised, vec![GAME]);
        r.at(300);
        let click = r.admit(down(0), &game()).activate;
        assert_eq!(click.is_some(), raises);
        assert_eq!(click.map_or(GAME, |c| c.game), GAME);
        assert_eq!(r.pc.foreground, OVERLAY, "only a click activates it");
    }
}

/// The key did not go in: the call is not made again, and the window is raised.
#[test]
fn without_the_key_the_window_is_raised_all_the_same() {
    let mut r = Rig::new();
    r.pc.foreground = NOTEPAD;
    r.pc.key_answer = Err("SendInput inserted 0 of 2 events".into());
    r.admit(rel(), &game());
    assert!(r.pc.again.is_empty());
    assert_eq!(r.pc.raised, vec![GAME]);
}

/// AFKLink's own window, an open menu, no window, a window of the game's process or one that cannot
/// be read in front: one plain call, no key, no raise. A window being moved is no menu.
#[test]
fn no_key_and_no_raise_over_what_is_not_another_programs_window() {
    let asked = |front: usize, exe: Result<&str, &str>, mode: Option<&'static str>| {
        let mut r = Rig::new();
        r.pc.foreground = front;
        r.pc.exe = exe.map(Into::into).map_err(Into::into);
        r.pc.front_mode = mode;
        r.admit(rel(), &game());
        assert_eq!(r.pc.attempts, vec![GAME]);
        assert_eq!(r.pc.keys as usize, r.pc.raised.len());
        r.pc.keys == 1
    };
    let notepad = Ok("notepad.exe");
    assert!(asked(NOTEPAD, notepad, None));
    assert!(asked(NOTEPAD, notepad, Some(super::MOVE_OR_SIZE)));
    for exe in ["afklink-app.exe", "AFKLink.exe", "AFKLink-0.14.0.exe"] {
        assert!(!asked(NOTEPAD, Ok(exe), None), "{exe}");
    }
    assert!(!asked(NOTEPAD, Err("denied"), None), "unreadable");
    for menu in ["menu", "system menu", "popup menu"] {
        assert!(!asked(NOTEPAD, notepad, Some(menu)), "{menu}");
    }
    assert!(!asked(0, notepad, None), "no window");
    assert!(!asked(GAME_DIALOG, notepad, None), "the game's own");
    assert!(!asked(0x99, notepad, None), "a window that is gone");
}

/// Whether a menu is open in front cannot be read: no key, no raise.
#[test]
fn a_front_whose_thread_cannot_be_read_gets_no_key() {
    let mut r = Rig::new();
    r.pc.foreground = NOTEPAD;
    r.pc.front_mode_error = true;
    r.admit(rel(), &game());
    assert_eq!((r.pc.attempts.len(), r.pc.keys), (1, 0));
    assert!(r.pc.raised.is_empty());
}

/// Another window takes the front during the refused call, or while the one in front is read: no
/// key. On the key: the call after it is made, and nothing is raised over that window.
#[test]
fn a_front_that_changes_stops_the_steps() {
    let changes: fn(&mut FakePc) = |pc| pc.foreground = OVERLAY;
    let steps = |set: fn(&mut FakePc, fn(&mut FakePc))| {
        let mut r = Rig::new();
        r.pc.foreground = NOTEPAD;
        set(&mut r.pc, changes);
        r.admit(rel(), &game());
        assert_eq!(r.pc.foreground, OVERLAY);
        (r.pc.keys, r.pc.again.len(), r.pc.raised.len())
    };
    assert_eq!(steps(|pc, f| pc.on_call = Some(f)), (0, 0, 0));
    assert_eq!(steps(|pc, f| pc.on_describe = Some(f)), (0, 0, 0));
    assert_eq!(steps(|pc, f| pc.on_gui = Some(f)), (0, 0, 0));
    assert_eq!(steps(|pc, f| pc.on_key = Some(f)), (1, 1, 0));
    assert_eq!(steps(|pc, f| pc.on_again = Some(f)), (1, 1, 0));
}

/// The game's handle is another process's window: before the first call nothing is asked; after
/// each step, nothing more is.
#[test]
fn a_reused_handle_is_not_asked_for_nor_raised() {
    let reused: fn(&mut FakePc) = |pc| pc.game_pid = OVERLAY_PID;
    let steps = |set: fn(&mut FakePc, fn(&mut FakePc))| {
        let mut r = Rig::new();
        r.pc.foreground = NOTEPAD;
        set(&mut r.pc, reused);
        r.admit(rel(), &game());
        (
            r.pc.attempts.len(),
            r.pc.keys,
            r.pc.again.len(),
            r.pc.raised.len(),
        )
    };
    assert_eq!(steps(|pc, f| f(pc)), (0, 0, 0, 0));
    assert_eq!(steps(|pc, f| pc.on_call = Some(f)), (1, 0, 0, 0));
    assert_eq!(steps(|pc, f| pc.on_key = Some(f)), (1, 1, 0, 0));
    assert_eq!(steps(|pc, f| pc.on_again = Some(f)), (1, 1, 1, 0));
}

/// The interval is the whole ladder's: whatever the viewer sends, one key and one raise in it, and
/// none from the focus watch.
#[test]
fn the_interval_holds_for_the_key_and_the_raise() {
    let mut r = Rig::new();
    r.pc.foreground = NOTEPAD;
    for ms in (0..2_000).step_by(50) {
        r.at(ms);
        r.admit(rel(), &game());
        r.admit(down(0), &game());
        r.watch(&game());
    }
    assert_eq!(
        (r.pc.attempts.len(), r.pc.keys, r.pc.raised.len()),
        (1, 1, 1)
    );
    r.at(2_000);
    r.watch(&game());
    assert_eq!(r.pc.keys, 1, "the watch asks for nothing");
    r.admit(rel(), &game());
    assert_eq!(
        (r.pc.attempts.len(), r.pc.keys, r.pc.raised.len()),
        (2, 2, 2)
    );
}

/// The window a place shows is the one asked for, a launcher's as well: no other is raised.
#[test]
fn a_launchers_window_is_raised_alike() {
    let mut r = launcher_rig();
    r.pc.foreground = NOTEPAD;
    r.send_launcher(rel());
    assert_eq!((r.pc.keys, &r.pc.raised), (1, &vec![LAUNCHER]));
}

/// The arming says the refused attempt, the line of the window in front `armed`; the activation
/// click its pixel and the window under it; the game's return whether one came first.
#[test]
fn the_activation_click_is_said_with_what_brought_the_game_back() {
    let log = logged(tracing::Level::DEBUG, || {
        let mut r = Rig::new();
        r.admit(m(0.5, 0.5), &game());
        r.pc.foreground = NOTEPAD;
        r.at(100);
        r.admit(rel(), &game());
        r.at(150);
        r.admit(rel(), &game());
        r.at(400);
        assert!(r.admit(down(0), &game()).activate.is_some());
        r.pc.foreground = GAME;
        r.at(450);
        assert_eq!(r.watch(&game()).0, GameFocus::Focused);
        // Again, and this time the game comes back with no click of ours.
        r.pc.foreground = NOTEPAD;
        r.at(3_000);
        r.admit(rel(), &game());
        r.admit(rel(), &game());
        r.pc.foreground = GAME;
        r.watch(&game());
    });
    for said in [
        "game input: armed for an activation click: the game was not brought back",
        "refused=Ok(false)",
        "exe=notepad.exe elevated=false armed=true",
        "game input: activation click: the viewer's press asks for the game",
        "px=1800 py=1181 window=0x40666 top_level=0x40666",
        "after_activation=true click_ms_before=50",
        "after_activation=false",
        "from=\"armed\"",
        "activations=1",
    ] {
        assert!(log.contains(said), "{said:?} missing:\n{log}");
    }
}

/* ── A game's launcher shown in its place (game-only-list §6.2) ── */

fn launcher() -> InputScope {
    InputScope::Game(GameScope {
        state: GameWindowState::Shown,
        window: Some(GameInputWindow {
            hwnd: LAUNCHER,
            pid: LAUNCHER_PID,
            client: client(),
            launcher: true,
        }),
    })
}

/// A rig on the launcher: in front, the window under every free pixel.
fn launcher_rig() -> Rig {
    let mut r = Rig::new();
    r.pc.foreground = LAUNCHER;
    r.pc.main = (LAUNCHER, LAUNCHER_PID);
    r
}

impl Rig {
    fn send_launcher(&mut self, event: InputMessage) -> Option<InputMessage> {
        self.admit(event, &launcher()).event
    }
}

/// A press or the wheel onto a dropdown or a dialog of the launcher's own process — its own
/// top-level window, which the picture does not show — goes nowhere and marks nothing covered; onto
/// the launcher's window itself, or a child of another process inside it (a browser's), it goes.
/// A game's own dialog under a press still takes it (the press rule by process).
#[test]
fn a_press_onto_the_launchers_dropdown_or_dialog_does_not_pass() {
    let mut r = launcher_rig();
    assert!(r.send_launcher(InputMessage::Down { b: 0 }).is_some());
    assert!(r.send_launcher(wheel()).is_some());
    r.pc.embedded = Some((900, 900, 1100, 1100));
    assert!(
        r.send_launcher(InputMessage::Down { b: 0 }).is_some(),
        "a child of another process inside the launcher's window is the launcher's"
    );
    r.pc.embedded = None;
    r.pc.popup = Some((900, 900, 1100, 1100));
    assert_eq!(r.send_launcher(InputMessage::Down { b: 0 }), None);
    assert_eq!(r.send_launcher(wheel()), None, "nor the wheel");
    assert_eq!(r.pc.described, 0, "its own process: nothing opened");
    assert_eq!(
        r.watch(&launcher()),
        (GameFocus::Focused, false),
        "a dropdown of its own is no cover"
    );
    r.pc.target = None;
    assert_eq!(
        r.send_launcher(wheel()),
        None,
        "an unreadable cursor: nothing"
    );
    r.pc.target = Some((1000, 1000));
    r.pc.window_error = true;
    assert_eq!(r.send_launcher(InputMessage::Down { b: 0 }), None);
    assert!(
        r.admit(InputMessage::Up { b: 0 }, &launcher())
            .event
            .is_some(),
        "releases always pass"
    );

    // The same window of the same process, but another process under that handle: not it.
    let mut r = launcher_rig();
    r.pc.main = (LAUNCHER, GAME_PID);
    assert_eq!(r.send_launcher(InputMessage::Down { b: 0 }), None);
}

/// Keys and text go into the launcher only while its thread is in no menu, system-menu,
/// popup-menu, move or size mode and its keyboard focus is inside it — one read per key; a read
/// that fails drops them. Releases pass. A game's window is never read so.
#[test]
fn keys_do_not_pass_in_menu_mode_or_with_focus_outside_the_launcher() {
    let mut r = launcher_rig();
    assert!(r.send_launcher(key("KeyA", true)).is_some());
    assert!(r.send_launcher(text("login")).is_some());
    assert_eq!(r.pc.gui_reads, 2, "one read per key or text");
    for gui in [
        Ok(GuiThread {
            mode: Some("menu"),
            focus_root: LAUNCHER,
        }),
        Ok(GuiThread {
            mode: Some("system menu"),
            focus_root: LAUNCHER,
        }),
        Ok(GuiThread {
            mode: Some("move or size"),
            focus_root: LAUNCHER,
        }),
        Ok(GuiThread {
            mode: None,
            focus_root: LAUNCHER_POPUP,
        }),
        Ok(GuiThread {
            mode: None,
            focus_root: 0,
        }),
        Err("GetGUIThreadInfo: access denied".into()),
    ] {
        r.pc.gui = gui.clone();
        assert_eq!(r.send_launcher(key("KeyB", true)), None, "{gui:?}");
        assert_eq!(
            r.send_launcher(key("KeyA", true)),
            None,
            "a repeat too: {gui:?}"
        );
        assert_eq!(r.send_launcher(text("x")), None, "{gui:?}");
        assert!(
            r.send_launcher(key("KeyA", false)).is_some(),
            "a release passes: {gui:?}"
        );
    }

    let mut r = Rig::new();
    assert!(r.passes(key("KeyA", true)));
    assert!(r.passes(InputMessage::Down { b: 0 }));
    assert_eq!(r.pc.gui_reads, 0, "a game's thread is never read");
}

/// F12, Ctrl+Shift+I/J/C and Alt+Space never reach the launcher, whichever key comes second, and
/// their releases go with them; Alt+F4 still passes. In a game they all pass, as before.
#[test]
fn developer_tools_and_the_system_menu_keys_do_not_pass_in_the_launcher() {
    let combos: [&[&str]; 7] = [
        &["F12"],
        &["ControlLeft", "F12"],
        &["ControlLeft", "ShiftLeft", "KeyI"],
        &["KeyI", "ShiftRight", "ControlRight"],
        &["ControlLeft", "ShiftLeft", "KeyJ"],
        &["ShiftLeft", "ControlLeft", "KeyC"],
        &["AltLeft", "Space"],
    ];
    for keys in combos {
        let mut r = launcher_rig();
        let (last, first) = keys.split_last().unwrap();
        for k in first {
            assert!(r.send_launcher(key(k, true)).is_some(), "{k} of {keys:?}");
        }
        assert_eq!(r.send_launcher(key(last, true)), None, "{keys:?}");
        assert_eq!(
            r.send_launcher(key(last, false)),
            None,
            "its release goes with it: {keys:?}"
        );
        // In a game: the same keys pass.
        let mut g = Rig::new();
        for k in keys.iter() {
            assert!(g.passes(key(k, true)), "{k} of {keys:?} in a game");
        }
    }
    let mut r = launcher_rig();
    assert!(r.send_launcher(key("AltLeft", true)).is_some());
    assert!(r.send_launcher(key("F4", true)).is_some(), "Alt+F4 passes");
    assert!(
        r.send_launcher(key("KeyI", true)).is_some(),
        "I alone passes"
    );
}

/// Every spelling of F12 the keymaps take is one the launcher's table names: another one (`F012`,
/// `F+12`) is no key, and the backend stops it before the guard.
#[test]
fn no_other_spelling_of_f12_passes_the_guard_and_the_keymaps() {
    for code in ["F12", "F012", "F0012", "F+12", "F12 ", "f12"] {
        let mapped = crate::fakerinput::maps_key(code);
        assert_eq!(mapped, code == "F12", "{code:?}");
        let reaches = mapped && launcher_rig().send_launcher(key(code, true)).is_some();
        assert!(!reaches, "{code:?} reaches the launcher");
    }
}

/// The window filling the place changes while it has the front — the launcher's, then the game's
/// started from it, or back: everything held is released, for the launcher and a game alike.
#[test]
fn a_launcher_to_game_window_change_releases_held_input() {
    let mut r = launcher_rig();
    assert!(r.send_launcher(key("ShiftLeft", true)).is_some());
    assert!(!r.admit(m(0.5, 0.5), &launcher()).release);
    r.pc.foreground = GAME;
    r.pc.main = (GAME, GAME_PID);
    let changed = r.admit(m(0.5, 0.5), &game());
    assert!(changed.release, "launcher → game releases");
    assert_eq!(r.guard.books().0, 0, "nothing held any more");
    assert!(!r.admit(m(0.5, 0.5), &game()).release, "once");
    assert!(r.passes(key("KeyW", true)));
    r.pc.foreground = LAUNCHER;
    r.pc.main = (LAUNCHER, LAUNCHER_PID);
    assert!(r.admit(m(0.5, 0.5), &launcher()).release, "game → launcher");
    // The focus watch sees the change too.
    r.pc.foreground = GAME;
    let InputScope::Game(g) = game() else {
        unreachable!()
    };
    assert_eq!(
        r.guard.watch(&g, &mut r.pc, r.now),
        (GameFocus::Focused, true)
    );
}
