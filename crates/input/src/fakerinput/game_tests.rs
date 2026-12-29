//! Game-only mode: a guest's press lands on the game's window or nowhere, whatever his moves make the
//! planner foretell and however long the press waited. The whole chain on the fake world: the game
//! guard on arrival, the router (or the path without the driver), the last look, and a desktop with
//! the game's window and another program's behind it. Each case has its twin where the game's window
//! is there too, and nothing may be lost.
#![allow(clippy::unwrap_used)]

use std::sync::{Arc, Mutex};

use afklink_core::game::ScreenRect;
use afklink_core::game_access::{RoleCell, ViewerRole};
use afklink_core::sync::lock;
use afklink_core::test_support::for_process;
use afklink_core::traits::{GameFocus, GameInputWindow, GameScope, InputScope};
use afklink_protocol::{GameWindowState, InputMessage, KeySource};

use super::fake::{window, FakeDesk, FakeGame, FakeGuard, FakeSendInput, Harness, OTHERS, OURS};
use super::{send_without_driver, watch_game, Own, QueueGate, Target, Watched};
use crate::cursor_sync::Space;
use crate::game_guard::{Activation, Admission, GameGuard};

/// The game's window (or its launcher's), and what is not it: a dropdown of the launcher's process,
/// another program's window under everything.
const GAME: usize = 0x10;
const GAME_PID: u32 = 9;
const POPUP: usize = 0x11;
const NOTEPAD: usize = 0x20;
const SCREEN: (i32, i32, i32, i32) = (0, 0, 3600, 2400);
/// The game's client area; the cursor starts inside, at 1000, 1000.
const CLIENT: (i32, i32, i32, i32) = (500, 500, 2000, 1500);
const DOWN: InputMessage = InputMessage::Down { b: 0 };
const UP: InputMessage = InputMessage::Up { b: 0 };
const INSIDE: InputMessage = InputMessage::Move { x: 0.5, y: 0.5 };
/// A hand's motion from the start to about 2500, 1000: off the game.
const HAND: f64 = 0.278;

fn rel(dx: f64, to: Option<(f64, f64)>) -> InputMessage {
    InputMessage::Rel {
        dx,
        dy: 0.0,
        s: None,
        x: to.map(|t| t.0),
        y: to.map(|t| t.1),
    }
}

fn key(code: &str, d: u8) -> InputMessage {
    typed_key(code, d, None)
}

fn typed_key(code: &str, d: u8, key: Option<&str>) -> InputMessage {
    InputMessage::Key {
        d,
        code: code.into(),
        key: key.map(Into::into),
        mods: None,
        src: None::<KeySource>,
    }
}

fn wheel() -> InputMessage {
    InputMessage::Wheel {
        dx: 0.0,
        dy: 240.0,
        mode: None,
        game: Some(true),
    }
}

fn text(text: &str) -> InputMessage {
    InputMessage::Text {
        text: text.into(),
        game: None,
    }
}

/// A viewer in game-only mode.
struct Player {
    h: Harness,
    guard: Mutex<GameGuard>,
    own: Own,
    /// Where he is let; `None`: the desktop.
    window: Option<GameInputWindow>,
    /// The last look does not know of the game.
    ruleless: bool,
    /// No driver open.
    sendinput: bool,
    /// The activation clicks made, or why not.
    clicks: Vec<Result<(), String>>,
}

impl Player {
    fn new(role: ViewerRole, owner_key: bool) -> Self {
        let mut h = Harness::new();
        h.plan_moves(144);
        {
            let mut w = h.world();
            w.screen = (3600, 2400);
            w.windows = vec![
                (CLIENT, window(GAME, GAME_PID)),
                (SCREEN, window(NOTEPAD, OTHERS)),
            ];
        }
        let role = Arc::new(RoleCell::fixed_key(role, owner_key));
        let (left, top, right, bottom) = CLIENT;
        Self {
            h,
            guard: Mutex::default(),
            own: Own {
                guard: Some(for_process(OURS, role, Arc::default())),
                game: None,
            },
            window: Some(GameInputWindow {
                hwnd: GAME,
                pid: GAME_PID,
                client: ScreenRect {
                    left,
                    top,
                    right,
                    bottom,
                },
                launcher: false,
            }),
            ruleless: false,
            sendinput: false,
            clicks: Vec::new(),
        }
    }

    fn guest() -> Self {
        Self::new(ViewerRole::Guest, false)
    }

    /// The game's window reaches where the hand goes: there too a press may land.
    fn wide(&mut self) {
        self.h.world().windows[0].0 = SCREEN;
    }

    fn hide_cursor(&mut self) {
        self.h.world().cursor.as_mut().unwrap().sim.showing = false;
    }

    /// As the backend makes it, of the event's scope.
    fn own(&self) -> Own {
        Own {
            game: self.window.filter(|_| !self.ruleless),
            ..self.own.clone()
        }
    }

    fn arrive(&mut self, event: &InputMessage) -> Admission {
        let scope = self.window.map_or(InputScope::Desktop, |window| {
            InputScope::Game(GameScope {
                state: GameWindowState::Shown,
                window: Some(window),
            })
        });
        let now = self.h.now;
        self.h.world().now = now;
        lock(&self.guard).admit(event, &scope, &mut FakeGuard::of(&self.h), now)
    }

    /// What the backend does with the guard's word.
    fn deliver(&mut self, admission: Admission) {
        if admission.release {
            self.h.release_all();
        }
        let own = self.own();
        if let Some(Activation {
            button,
            px,
            py,
            screen,
            ..
        }) = admission.activate
        {
            self.h.rt.kept_by(own.clone());
            let now = self.h.now;
            let made = self.h.rt.activation_click(button, (px, py), screen, now);
            self.clicks.push(made);
        }
        let Some(event) = admission.event else {
            return;
        };
        let space = self.window.map(|w| w.client);
        let space = space.and_then(|c| Space::from_edges(c.left, c.top, c.right, c.bottom));
        let now = self.h.now;
        if let Some(cursor) = self.h.world().cursor.as_mut() {
            cursor.sync.set_space(space, now);
        }
        if self.sendinput {
            let desk = &mut FakeDesk::of(&self.h);
            send_without_driver(&FakeSendInput::of(&self.h), desk, &own, &event).unwrap();
            return;
        }
        let gate = self
            .window
            .map_or(QueueGate::Desktop, |window| QueueGate::Game(window.hwnd));
        self.h.rt.confine_to(gate);
        self.h.rt.kept_by(own);
        self.h.inject(event).unwrap();
    }

    fn send(&mut self, event: InputMessage) {
        let admission = self.arrive(&event);
        self.deliver(admission);
    }

    fn send_all(&mut self, events: impl IntoIterator<Item = InputMessage>) {
        for event in events {
            self.send(event);
        }
    }

    /// The top-level windows `what` landed in.
    fn landed(&self, what: &str) -> Vec<usize> {
        let w = self.h.world();
        let there = w.landed_on.iter().filter(|l| l.0 == what);
        there.map(|l| l.1).collect()
    }

    fn all_up(&self, what: &str) {
        let w = self.h.world();
        let device = w.keyboard_reports().pop();
        assert!(
            w.buttons_in_the_end() == 0
                && w.sendinput_buttons.is_empty()
                && w.sendinput_down.is_empty()
                && device.is_none_or(|(_, m, k)| m == 0 && k.is_empty()),
            "{what}: something is held"
        );
    }
}

impl Player {
    /// Between the viewer's events: the session's focus watch, as the backend works it.
    fn watch(&mut self) {
        let game = GameScope {
            state: GameWindowState::Shown,
            window: self.window,
        };
        let now = self.h.now;
        let (host, rt) = (&mut FakeGuard::of(&self.h), &mut self.h.rt);
        watch_game(&self.guard, &game, host, now, |found| match found {
            Watched::Release => rt.release_all(),
            Watched::Window(window) => rt.scope_now(window),
        });
    }
}

/// How the press gets off the game.
#[derive(Clone, Copy, Debug)]
enum Trick {
    /// The camera's motion under a hidden cursor.
    Hidden,
    /// A button held, the pointer's word inside the game.
    HeldButton,
    /// A tap's `m` inside the game first, then the camera.
    Tap,
}

/// What the press waits behind, or the way it takes.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Way {
    Direct,
    LanguageSwitch,
    TypedText,
    Broken,
    NoDriver,
}

const TRICKS: [Trick; 3] = [Trick::Hidden, Trick::HeldButton, Trick::Tap];
const WAYS: [Way; 5] = [
    Way::Direct,
    Way::LanguageSwitch,
    Way::TypedText,
    Way::Broken,
    Way::NoDriver,
];

impl Player {
    /// The trick, `what` right behind it, and everything worked off.
    fn play(&mut self, trick: Trick, way: Way, what: &[InputMessage]) {
        self.sendinput = way == Way::NoDriver;
        self.h.rt.broken = way == Way::Broken;
        match trick {
            Trick::Hidden | Trick::Tap => self.hide_cursor(),
            Trick::HeldButton => {
                self.send(InputMessage::Down { b: 1 });
                self.h.at(100);
                self.h.world().landed_on.clear();
            }
        }
        match way {
            Way::LanguageSwitch => {
                self.send(typed_key("KeyP", 1, Some("з")));
                self.send(typed_key("KeyP", 0, Some("з")));
            }
            Way::TypedText => self.send(text("abc")),
            _ => {}
        }
        let queued = matches!(way, Way::LanguageSwitch | Way::TypedText);
        assert_eq!(self.h.rt.typist.has_work(), queued, "{way:?}");
        match trick {
            Trick::Hidden => self.send(rel(HAND, None)),
            Trick::HeldButton => {
                // The hand right, the pointer's word at the left edge; then its word leaps to the
                // right one, and the cursor goes as far from where it is.
                self.send(rel(1.0, Some((0.0, 0.5))));
                self.send(rel(0.0, Some((1.0, 0.5))));
                self.send(InputMessage::Up { b: 1 });
            }
            Trick::Tap => self.send_all([INSIDE, rel(HAND, None)]),
        }
        self.send_all(what.iter().cloned());
        self.h.run();
    }
}

/// The trick: right behind a motion out of the game a press is judged on arrival where the cursor
/// was, or where the pointer's word is. It must not land on what is really there.
#[test]
fn a_press_behind_a_move_out_of_the_game_does_not_land_off_it() {
    let mut off = Vec::new();
    for trick in TRICKS {
        for way in WAYS {
            for launcher in [false, true] {
                for wide in [false, true] {
                    let when = format!("{trick:?}, {way:?}, launcher {launcher}, wide {wide}");
                    let mut p = Player::guest();
                    p.window.as_mut().unwrap().launcher = launcher;
                    if launcher {
                        // A window of the launcher's own process, but not the launcher's.
                        p.h.world().windows[1].1 = window(POPUP, GAME_PID);
                    }
                    if wide {
                        p.wide();
                    }
                    p.play(trick, way, &[DOWN, UP]);
                    assert!(p.h.cursor_at().0 > 2000, "{when}: {:?}", p.h.cursor_at());
                    p.all_up(&when);
                    let landed = p.landed("press");
                    if landed.iter().any(|on| *on != GAME) {
                        off.push(when);
                    } else {
                        assert_eq!(landed.len(), usize::from(wide), "{when}");
                    }
                }
            }
        }
    }
    assert!(off.is_empty(), "landed off the game: {off:#?}");
}

/// The same of a left that goes in report 4, after typing keys on Windows 10: behind a move off the game
/// it is dropped; and one pressed inside, the move off right behind it, lands inside.
#[test]
fn a_left_after_typing_keys_does_not_land_off_the_game() {
    let typing = || {
        let mut p = Player::guest();
        p.h.windows_10();
        p.h.world().moves_overtake = true;
        p.send(key("Digit1", 1));
        p.h.at(50);
        p
    };
    for trick in [Trick::Hidden, Trick::Tap] {
        for way in [Way::Direct, Way::TypedText] {
            for wide in [false, true] {
                let when = format!("{trick:?}, {way:?}, wide {wide}");
                let mut p = typing();
                if wide {
                    p.wide();
                }
                p.play(trick, way, &[DOWN, UP]);
                let gone: &[usize] = if wide { &[GAME] } else { &[] };
                assert_eq!(p.landed("press"), gone, "{when}");
                p.send(key("Digit1", 0));
                p.h.run();
                p.all_up(&when);
            }
        }
    }
    let mut p = typing();
    p.hide_cursor();
    p.send_all([DOWN, rel(HAND, None), UP, key("Digit1", 0)]);
    p.h.run();
    assert_eq!(p.landed("press"), [GAME], "pressed inside");
    p.all_up("pressed inside");
}

/// The button watch presses again what the game missed the release of: a window has come over the
/// game meanwhile.
#[test]
fn a_resent_press_does_not_land_off_the_game() {
    for covered in [true, false] {
        let mut p = Player::guest();
        p.h.world().game = Some(FakeGame::right_button());
        let turn = |p: &mut Player, at: u64| {
            p.h.at(at);
            p.send(InputMessage::Down { b: 2 });
            p.h.at(at + 200);
            p.send(InputMessage::Up { b: 2 });
        };
        for n in 0..3 {
            turn(&mut p, n * 500);
        }
        p.h.at(1500);
        p.h.world().game.as_mut().unwrap().lose_releases = 1;
        turn(&mut p, 1500);
        p.h.world().landed_on.clear();
        if covered {
            p.h.world()
                .windows
                .insert(0, (SCREEN, window(NOTEPAD, OTHERS)));
        }
        p.h.run();
        assert_eq!(p.h.rt.watch.tally().resent, 1);
        let on: &[usize] = if covered { &[] } else { &[GAME] };
        assert_eq!(p.landed("press"), on, "covered {covered}");
        p.all_up("a re-send");
    }
}

/// The activation click, at its own pixel: a window came over the game after the guard looked.
#[test]
fn an_activation_click_is_not_made_off_the_game() {
    for covered in [true, false] {
        let mut p = Player::guest();
        p.h.world().foreground = NOTEPAD;
        p.send(INSIDE);
        p.send(INSIDE);
        let admission = p.arrive(&DOWN);
        assert!(admission.activate.is_some(), "armed");
        if covered {
            p.h.world()
                .windows
                .insert(0, (SCREEN, window(NOTEPAD, OTHERS)));
        }
        p.deliver(admission);
        let on: &[usize] = if covered { &[] } else { &[GAME] };
        assert_eq!(p.landed("press"), on, "covered {covered}");
        assert_eq!(p.clicks.len(), 1);
        assert_eq!(p.clicks[0].is_err(), covered, "{:?}", p.clicks);
        p.all_up("an activation");
    }
}

/// Mouse Keys' click is a press at the cursor.
#[test]
fn a_mouse_key_does_not_click_off_the_game() {
    for way in [Way::Direct, Way::Broken, Way::NoDriver] {
        for wide in [false, true] {
            let mut p = Player::guest();
            p.h.world().mouse_keys = true;
            if wide {
                p.wide();
            }
            p.play(Trick::Hidden, way, &[key("Numpad5", 1), key("Numpad5", 0)]);
            let on: &[usize] = if wide { &[GAME] } else { &[] };
            assert_eq!(p.landed("key"), on, "{way:?}, wide {wide}");
            p.all_up("Mouse Keys");
        }
    }
}

/// The wheel turns a launcher's own window only; a game's wheel goes wherever the pointer is.
#[test]
fn the_wheel_that_waited_turns_only_the_launchers_own_window() {
    for launcher in [true, false] {
        for covered in [true, false] {
            let mut p = Player::guest();
            p.window.as_mut().unwrap().launcher = launcher;
            // Behind a click that is held for its minimum.
            p.send_all([DOWN, UP, wheel()]);
            assert!(p.h.rt.typist.has_work());
            if covered {
                p.h.world()
                    .windows
                    .insert(0, (SCREEN, window(POPUP, GAME_PID)));
            }
            p.h.run();
            let goes = !(launcher && covered);
            let what = format!("launcher {launcher}, covered {covered}");
            assert_eq!(p.landed("wheel").len(), usize::from(goes), "{what}");
        }
    }
}

/// What waited when the mode changed: a press from game-only mode stays on the game after it is off;
/// one from the desktop does not live to see the mode, nor one from the launcher the game; and the
/// same window taken for a launcher's now takes only what a launcher's does.
#[test]
fn a_press_that_waited_over_a_change_of_scope_lands_where_both_let_it() {
    let queue = |p: &mut Player| {
        p.send_all([key("KeyW", 1), key("KeyW", 0), DOWN, UP]);
        assert!(p.h.rt.typist.has_work());
        p.h.world().landed_on.clear();
    };
    let cover = |p: &Player, by| p.h.world().windows.insert(0, (SCREEN, by));

    // The mode ends.
    for covered in [true, false] {
        let mut p = Player::guest();
        queue(&mut p);
        p.window = None;
        p.send(rel(0.001, None));
        if covered {
            cover(&p, window(NOTEPAD, OTHERS));
        }
        p.h.run();
        assert_eq!(p.landed("press").len(), usize::from(!covered), "it ended");
        p.all_up("it ended");
    }

    // The mode begins; the launcher gives way to the game.
    let game = Player::guest().window;
    let launcher = game.map(|w| GameInputWindow {
        hwnd: POPUP,
        launcher: true,
        ..w
    });
    for from in [None, launcher] {
        let mut p = Player::guest();
        p.window = from;
        if from.is_some() {
            let mut w = p.h.world();
            w.foreground = POPUP;
            w.windows[0].1 = window(POPUP, GAME_PID);
        }
        queue(&mut p);
        p.window = game;
        p.h.world().foreground = GAME;
        p.send(rel(0.001, None));
        p.h.run();
        assert!(p.landed("press").is_empty(), "from {from:?}");
        p.all_up("dropped at the change");
    }

    // The same window, a launcher's now.
    for covered in [true, false] {
        let mut p = Player::guest();
        queue(&mut p);
        p.window.as_mut().unwrap().launcher = true;
        p.send(rel(0.001, None));
        if covered {
            cover(&p, window(POPUP, GAME_PID));
        }
        p.h.run();
        assert_eq!(p.landed("press").len(), usize::from(!covered), "launcher");
    }
}

/// Under a press that cannot be read nothing is known to be the game.
#[test]
fn a_press_that_waited_over_an_unreadable_window_is_dropped() {
    let mut p = Player::guest();
    p.send_all([key("KeyW", 1), key("KeyW", 0), DOWN, UP]);
    p.h.world().windows_unreadable = true;
    p.h.run();
    assert!(p.landed("press").is_empty());
    p.all_up("unreadable");
}

/// Whoever plays inside the game waits for nothing more than before the rule and loses nothing: a
/// camera at 125 Hz with clicks, the wheel and a chat line. A confirmed owner's windows are not even
/// looked at.
#[test]
fn playing_inside_the_game_is_as_without_the_rule() {
    for (role, owner_key) in [(ViewerRole::Guest, false), (ViewerRole::Owner, true)] {
        for hidden in [true, false] {
            let play = |ruleless: bool| {
                let mut p = Player::new(role, owner_key);
                p.ruleless = ruleless;
                if hidden {
                    p.hide_cursor();
                }
                let mut button = false;
                for n in 0..408_u64 {
                    p.h.at(100 + n * 8);
                    let there = (!hidden).then_some((0.5, 0.5));
                    p.send(rel(if n % 2 == 0 { 0.01 } else { -0.01 }, there));
                    if n % 6 == 0 {
                        button = !button;
                        p.send(if button { DOWN } else { UP });
                    }
                    if n % 5 == 0 {
                        p.send(wheel());
                    }
                    if n == 100 {
                        p.send(text("Hello there"));
                    }
                }
                p.h.run();
                p.all_up("the game");
                assert_eq!(p.landed("press"), [GAME; 34]);
                let w = p.h.world();
                (w.device_timeline(), w.window_looks)
            };
            let ((ruled, looks), (free, looks_free)) = (play(false), play(true));
            assert_eq!(ruled, free, "{role:?}, hidden {hidden}");
            assert_eq!(looks, looks_free, "one read of a pixel for both rules");
            assert!(!owner_key || looks == 0, "{looks}");
        }
    }
}

/// The rule is the guest's: a confirmed owner is judged on arrival alone, as before.
#[test]
fn a_confirmed_owner_is_judged_on_arrival_alone() {
    for (owner_key, lands) in [(true, true), (false, false)] {
        let mut p = Player::new(ViewerRole::Owner, owner_key);
        p.play(Trick::Hidden, Way::Direct, &[DOWN, UP]);
        assert_eq!(p.landed("press").len(), usize::from(lands), "{owner_key}");
    }
}

/// A drag that began in the game is released wherever the pointer is; a game's wheel and the keys go
/// from there too; and the moves behind a press dropped bring the pointer back.
#[test]
fn releases_and_moves_outside_the_game_go() {
    let mut p = Player::guest();
    p.hide_cursor();
    p.send_all([DOWN, rel(HAND, None), UP]);
    p.h.run();
    assert_eq!(p.landed("press"), [GAME]);
    p.all_up("the drag");
    p.h.at(1000);
    p.send_all([wheel(), key("KeyW", 1), key("KeyW", 0)]);
    p.h.run();
    assert_eq!(p.landed("wheel"), [NOTEPAD], "a game's wheel goes anywhere");
    let keys = p.h.world().usages();
    assert_eq!(keys.len(), 1, "a key goes to the window in front");
    p.h.at(1100);
    p.send(rel(-HAND, None));
    p.h.at(1200);
    p.send_all([rel(HAND, None), DOWN, UP, rel(-HAND, None)]);
    p.h.at(1300);
    p.send_all([DOWN, UP]);
    p.h.run();
    assert_eq!(p.landed("press"), [GAME, GAME], "back inside");
    p.all_up("back");
}

/// A move by name that does not show (late, or a clipped cursor) named a pixel where another window
/// is over the game.
#[test]
fn a_press_is_not_made_when_the_move_named_a_covered_pixel() {
    for covered in [true, false] {
        let mut p = Player::guest();
        p.h.world().cursor.as_mut().unwrap().sim.deaf = true;
        p.send(InputMessage::Move { x: 0.9, y: 0.5 });
        p.send(DOWN);
        if covered {
            let over = ((1500, 500, 2000, 1500), window(NOTEPAD, OTHERS));
            p.h.world().windows.insert(0, over);
        }
        p.send(UP);
        p.h.run();
        assert_eq!(p.landed("press").len(), usize::from(!covered), "{covered}");
    }
}

/// A press dropped at the last instant marks nothing covered; the next one, with the pointer at rest
/// over the same window, does, on arrival: the viewer hears `unfocused` one press later.
#[test]
fn the_press_after_a_dropped_one_marks_the_cover() {
    let mut p = Player::guest();
    p.hide_cursor();
    p.h.at(1000);
    p.send_all([rel(HAND, None), DOWN, UP]);
    p.h.run();
    let focus = |p: &mut Player| {
        let game = GameScope {
            state: GameWindowState::Shown,
            window: p.window,
        };
        let now = p.h.now;
        lock(&p.guard).watch(&game, &mut FakeGuard::of(&p.h), now).0
    };
    assert_eq!(focus(&mut p), GameFocus::Focused);
    p.h.at(1100);
    p.send_all([DOWN, UP]);
    assert_eq!(focus(&mut p), GameFocus::Unfocused);
    assert!(p.landed("press").is_empty());
}

/// A release opens a context menu, or chooses in one, wherever it lands: it goes only for a press of
/// ours that went. The tricks, on every way.
#[test]
fn a_release_goes_only_for_a_press_that_went() {
    let mut stray = Vec::new();
    for trick in TRICKS {
        for way in WAYS {
            for b in [0, 2] {
                for wide in [false, true] {
                    let mut p = Player::guest();
                    if wide {
                        p.wide();
                    }
                    let (down, up) = (InputMessage::Down { b }, InputMessage::Up { b });
                    p.play(trick, way, &[down, up.clone(), up]);
                    let when = format!("{trick:?}, {way:?}, button {b}, wide {wide}");
                    p.all_up(&when);
                    // The held button of the trick was pressed before the count, and comes up in it.
                    let own = usize::from(matches!(trick, Trick::HeldButton));
                    if p.landed("release").len() != p.landed("press").len() + own {
                        stray.push(when);
                    }
                }
            }
        }
    }
    assert!(stray.is_empty(), "stray releases: {stray:#?}");
}

/// Bare ones, and that of a press the guard dropped on arrival, outside the game and inside; a drag's,
/// begun in the game, arrives wherever it ends.
#[test]
fn a_bare_release_lands_nowhere_and_a_drags_anywhere() {
    for way in [Way::Direct, Way::Broken, Way::NoDriver] {
        for b in [0, 2] {
            let (down, up) = (InputMessage::Down { b }, InputMessage::Up { b });
            let mut p = Player::guest();
            p.sendinput = way == Way::NoDriver;
            p.h.rt.broken = way == Way::Broken;
            p.hide_cursor();
            p.send(up.clone());
            p.send(rel(HAND, None));
            p.h.at(100);
            p.send_all([up.clone(), down.clone(), up.clone()]);
            p.h.run();
            assert!(p.h.world().landed_on.is_empty(), "{way:?}, button {b}");
            p.h.at(200);
            p.send(rel(-HAND, None));
            p.h.at(300);
            p.send_all([down, rel(HAND, None), up]);
            p.h.run();
            assert_eq!(p.landed("press"), [GAME], "{way:?}, button {b}");
            assert_eq!(p.landed("release"), [NOTEPAD], "{way:?}, button {b}");
            p.all_up("the drag");
        }
    }
}

/// The re-sent press that did not go takes its release with it.
#[test]
fn a_resent_press_dropped_sends_no_release() {
    let mut p = Player::guest();
    p.h.world().game = Some(FakeGame::right_button());
    for n in 0..4_u64 {
        p.h.at(n * 500);
        if n == 3 {
            p.h.world().game.as_mut().unwrap().lose_releases = 1;
        }
        p.send(InputMessage::Down { b: 2 });
        p.h.at(n * 500 + 200);
        p.send(InputMessage::Up { b: 2 });
    }
    p.h.world().landed_on.clear();
    p.h.world()
        .windows
        .insert(0, (SCREEN, window(NOTEPAD, OTHERS)));
    p.h.run();
    assert_eq!(p.h.rt.watch.tally().resent, 1);
    assert!(p.h.world().landed_on.is_empty());
}

/// What the device may still hold when it refuses its neutral report too comes up then and there, by
/// `SendInput`: the viewer's own release finds nothing held, and is not sent.
#[test]
fn a_button_a_dead_device_keeps_comes_up_without_the_viewers_release() {
    // The press itself refused (it may have landed), the release refused, or the session's end.
    for case in ["press", "release", "release_all"] {
        for b in [0, 2] {
            let mut p = Player::guest();
            let refuse = |p: &Player| p.h.world().failures.extend([true; 5]);
            if case == "press" {
                refuse(&p);
            }
            let _ = p.h.inject(InputMessage::Down { b });
            p.h.at(100);
            if case != "press" {
                refuse(&p);
            }
            if case == "release_all" {
                p.h.release_all();
            } else {
                let _ = p.h.inject(InputMessage::Up { b });
                let _ = p.h.inject(rel(0.001, None));
            }
            let ups = p.landed("release").len();
            assert_eq!(ups, 1, "{case}, button {b}: let up once");
            p.all_up(case);
            p.h.world().failures.clear();
            let _ = p.h.inject(InputMessage::Up { b });
            p.h.run();
            assert_eq!(
                p.landed("release").len(),
                ups,
                "{case}, button {b}: no more"
            );
            p.all_up(case);
        }
    }
}

/// The window is a launcher's from now on, and the viewer sends nothing more: the focus watch tells
/// the router, and the press that waits lands by the launcher's rule.
#[test]
fn the_focus_watch_tells_what_waits_of_a_window_that_is_a_launchers_now() {
    for told in [true, false] {
        let mut p = Player::guest();
        p.send_all([key("KeyW", 1), key("KeyW", 0), DOWN, UP]);
        assert!(p.h.rt.typist.has_work());
        p.window.as_mut().unwrap().launcher = told;
        p.watch();
        p.h.world()
            .windows
            .insert(0, (SCREEN, window(POPUP, GAME_PID)));
        p.h.run();
        assert_eq!(p.landed("press").len(), usize::from(!told), "told {told}");
        p.all_up("the watch");
    }
}

/// Our books say nothing is held while Windows has the button down: `SendInput`'s ups were lost over an
/// administrator's window or the secure desktop, half an activation click went, the books were cleaned
/// between booking a press and sending it. The finger's release goes; one more does not.
#[test]
fn a_button_windows_has_down_comes_up_whatever_our_books_say() {
    for way in [Way::Direct, Way::Broken, Way::NoDriver] {
        for how in ["lost", "a dead device", "not in the books"] {
            if how == "a dead device" && way != Way::Direct {
                continue;
            }
            for b in [0, 2] {
                let when = format!("{way:?}, {how}, button {b}");
                let mut p = Player::guest();
                p.sendinput = way == Way::NoDriver;
                p.h.rt.broken = way == Way::Broken;
                if how == "not in the books" {
                    p.h.world().windows_buttons = super::button_bit(b).unwrap();
                } else {
                    if way == Way::Direct {
                        p.h.world().target = if how == "lost" {
                            Target::Unknown
                        } else {
                            Target::Allowed
                        };
                    }
                    p.send(InputMessage::Down { b });
                    p.h.at(100);
                    p.h.world().sendinput_ups_lost = true;
                    if how == "a dead device" {
                        p.h.world().failures.extend([true; 5]);
                    }
                    p.h.release_all();
                    assert_ne!(p.h.world().buttons_in_the_end(), 0, "{when}: still down");
                    p.h.world().sendinput_ups_lost = false;
                }
                p.h.world().landed_on.clear();
                let up = InputMessage::Up { b };
                p.send(up.clone());
                p.h.run();
                p.all_up(&when);
                assert_eq!(p.landed("release"), [GAME], "{when}");
                p.send(up);
                p.h.run();
                assert_eq!(p.landed("release").len(), 1, "{when}: once");
            }
        }
    }
}

/// Windows shows the driver's release a moment late, and says till then that the button is down: a
/// second release right behind it is of no press all the same, and one that stays down is let up later.
#[test]
fn a_release_right_behind_the_drivers_own_is_not_sent() {
    let ups = |b| [InputMessage::Up { b }, InputMessage::Up { b }];
    for b in [0, 2] {
        for how in ["u,u", "ra,u", "d,u,u"] {
            let when = format!("{how}, button {b}");
            let mut p = Player::guest();
            if how == "d,u,u" {
                // Off the queue, behind a language switch.
                p.send_all([
                    typed_key("KeyP", 1, Some("з")),
                    typed_key("KeyP", 0, Some("з")),
                ]);
                assert!(p.h.rt.typist.has_work());
                p.send(InputMessage::Down { b });
                p.send_all(ups(b));
            } else {
                p.send(InputMessage::Down { b });
                p.h.at(100);
                p.send(rel(HAND, None));
                p.h.at(200);
                if how == "ra,u" {
                    p.h.release_all();
                    p.send(InputMessage::Up { b });
                } else {
                    p.send_all(ups(b));
                }
            }
            p.h.run();
            assert_eq!(p.landed("press").len(), 1, "{when}");
            assert_eq!(p.landed("release").len(), 1, "{when}");
            assert_eq!(
                p.h.world()
                    .count(|o| matches!(o, super::fake::Out::SendInput(_))),
                0
            );
            p.all_up(&when);
        }

        // The driver's release never came through; and the other button is asked about at once.
        let mut p = Player::guest();
        p.send(InputMessage::Down { b });
        p.h.at(100);
        p.send(InputMessage::Up { b });
        let other = 2 - b;
        {
            let mut w = p.h.world();
            w.landed_on.clear();
            w.button_reports.clear();
            w.windows_buttons = 0b11;
        }
        p.send_all(ups(other));
        assert_eq!(p.landed("release").len(), 1, "button {other}, at once");
        p.h.at(107);
        p.send(InputMessage::Up { b });
        assert_eq!(p.landed("release").len(), 1, "button {b}, too early");
        p.h.at(108);
        p.send_all(ups(b));
        assert_eq!(p.landed("release").len(), 2, "button {b}, later");
        p.all_up("both");
    }
}

/// The game loses the front between the viewer's events: the watch lets everything up.
#[test]
fn the_focus_watch_lets_everything_up() {
    let mut p = Player::guest();
    p.send_all([DOWN, key("KeyW", 1)]);
    p.watch();
    assert_ne!(
        p.h.world().buttons_in_the_end(),
        0,
        "the game has the front"
    );
    p.h.world().foreground = NOTEPAD;
    p.watch();
    p.all_up("the front is lost");
}
