//! AFKLink's own windows take nothing of a guest's, however long his input waited: the router with
//! the core's real guard, on the fake world, where every press, wheel, key and text says in whose
//! window it landed (`World::landed`). Each case has its twin with no window of ours, where nothing
//! may be lost.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use afklink_core::game_access::{RoleCell, ViewerRole};
use afklink_core::test_support::{for_process, TrustWindows};
use afklink_protocol::InputMessage;

use super::fake::{FakeDesk, FakeGame, FakeSendInput, Harness, Out, OTHERS, OURS, OWN_WINDOW};
use super::typing::MAX_QUEUED_JOBS;
use super::{may_land, send_without_driver, Own, QueueGate, Target};
use crate::cursor_sync::Space;

/// Another program's window in front, not the harness's first.
const OTHER_WINDOW: usize = 0x20;
/// AFKLink's window on the primary, behind the one in front, and the absolute positions over it and
/// beside it. The cursor starts beside it, at 1000, 1000.
const WINDOW: (i32, i32, i32, i32) = (2000, 500, 3000, 1500);
const OVER: InputMessage = InputMessage::Move { x: 0.7, y: 0.4 };
const BESIDE: InputMessage = InputMessage::Move { x: 0.1, y: 0.4 };
const DOWN: InputMessage = InputMessage::Down { b: 0 };
const UP: InputMessage = InputMessage::Up { b: 0 };

/// A session's viewer: his input is let in as the core lets it in, then goes to the router.
struct Viewer {
    h: Harness,
    role: Arc<RoleCell>,
    trust: Arc<TrustWindows>,
    own: Own,
}

impl Viewer {
    fn new(role: ViewerRole, owner_key: bool) -> Self {
        let mut h = Harness::new();
        h.plan_moves(144);
        h.world().screen = (3600, 2400);
        let role = Arc::new(RoleCell::fixed_key(role, owner_key));
        let trust = Arc::new(TrustWindows::default());
        let own = Own {
            guard: Some(for_process(OURS, role.clone(), trust.clone())),
            game: None,
        };
        Self {
            h,
            role,
            trust,
            own,
        }
    }

    /// A guest, with AFKLink's window on the desktop when `ours`.
    fn guest(ours: bool) -> Self {
        let v = Self::new(ViewerRole::Guest, false);
        if ours {
            v.h.world().ours_at.push(WINDOW);
        }
        v
    }

    /// Let in where the pointer and the windows are now, and routed.
    fn send(&mut self, event: InputMessage) {
        let desk = &mut FakeDesk::of(&self.h);
        assert!(
            may_land(&self.own, &event, desk, None).is_ok(),
            "let in: {event:?}"
        );
        self.route(event).unwrap();
    }

    /// Routed only: it was let in a moment ago, before what the test changed.
    fn route(&mut self, event: InputMessage) -> anyhow::Result<()> {
        self.h.rt.kept_by(self.own.clone());
        self.h.inject(event)
    }

    /// Something the next events wait behind for 30 ms: a key's tap.
    fn queue_opens(&mut self) {
        self.send(key("KeyW", 1));
        self.send(key("KeyW", 0));
        assert!(self.h.rt.typist.has_work());
        self.h.world().landed.clear();
    }

    fn landed(&self, pid: u32) -> Vec<&'static str> {
        self.h.world().landed_in(pid)
    }

    /// Everything went (the queue is worked), nothing of it into our window, and nothing is held.
    fn ends(&mut self, elsewhere: &[&str], what: &str) {
        self.h.run();
        assert_eq!(self.landed(OURS), Vec::<&str>::new(), "{what}: into ours");
        assert_eq!(self.landed(OTHERS), elsewhere, "{what}: elsewhere");
        self.nothing_held(what);
    }

    fn nothing_held(&self, what: &str) {
        let held = &self.h.rt.state.held;
        assert!(held.keys.is_empty() && held.modifiers == 0, "{what}");
        assert_eq!(self.h.rt.state.mouse.buttons(), 0, "{what}");
        let w = self.h.world();
        let device = (w.device_buttons, w.absolute_buttons);
        assert_eq!(device, (0, 0), "{what}: the device's buttons, by report");
        if let Some((_, mods, keys)) = w.keyboard_reports().last() {
            assert!(*mods == 0 && keys.is_empty(), "{what}: the device's keys");
        }
    }
}

fn key(code: &str, d: u8) -> InputMessage {
    InputMessage::Key {
        d,
        code: code.into(),
        key: None,
        mods: None,
        src: None,
    }
}

fn wheel(game: Option<bool>) -> InputMessage {
    InputMessage::Wheel {
        dx: 0.0,
        dy: 240.0,
        mode: None,
        game,
    }
}

fn text(text: &str, game: Option<bool>) -> InputMessage {
    InputMessage::Text {
        text: text.into(),
        game,
    }
}

/// The defect: a key waits for the language hotkey, and behind it a wheel, a move onto our window
/// behind the front one, a press. The press was let in where the cursor was.
#[test]
fn a_press_behind_a_queued_move_onto_our_window_does_not_land_in_it() {
    for ours in [true, false] {
        let mut v = Viewer::guest(ours);
        v.h.world().request_refused = true;
        for event in [
            InputMessage::Key {
                d: 1,
                code: "KeyA".into(),
                key: Some("ф".into()),
                mods: None,
                src: None,
            },
            wheel(None),
            OVER,
            DOWN,
            UP,
            wheel(None),
            wheel(Some(true)),
            // The way out, and what is pressed there.
            BESIDE,
            DOWN,
            UP,
            key("KeyA", 0),
        ] {
            v.send(event);
        }
        assert!(v.landed(OTHERS).is_empty(), "they wait");
        if ours {
            v.ends(&["key", "wheel", "press"], "ours");
        } else {
            let all = ["key", "wheel", "press", "wheel", "wheel", "press"];
            v.ends(&all, "no window of ours");
        }
        assert_eq!(v.h.cursor_at(), (360, 960), "the pointer left");
    }
}

/// A wheel held while a typed capital has its Shift down, as the pointer moves onto our window.
#[test]
fn a_wheel_held_for_the_typings_shift_does_not_turn_our_window() {
    for ours in [true, false] {
        let mut v = Viewer::guest(ours);
        v.send(text("ABC", Some(true)));
        v.h.at(15);
        v.send(wheel(None));
        v.send(wheel(Some(true)));
        assert_eq!(v.h.rt.typist.held_wheels.len(), 2);
        v.send(OVER);
        v.h.run();
        let wheels = |pid| v.landed(pid).iter().filter(|l| **l == "wheel").count();
        assert_eq!(wheels(OURS), 0);
        assert_eq!(wheels(OTHERS), if ours { 0 } else { 2 });
        assert_eq!(v.h.world().typed_text(), "ABC", "the text is not ours");
    }
}

/// Keys that wait when one of our windows takes the front, and those in a queue sent at once.
#[test]
fn a_queued_key_does_not_reach_our_window_that_took_the_front() {
    for flood in [false, true] {
        for front in [OWN_WINDOW, OTHER_WINDOW] {
            let mut v = Viewer::guest(false);
            v.queue_opens();
            v.send(key("Enter", 1));
            v.send(key("Enter", 0));
            v.send(text("é", None));
            v.h.world().foreground = front;
            if flood {
                for _ in 0..=MAX_QUEUED_JOBS {
                    v.route(UP).unwrap();
                }
            }
            let gone: &[&str] = if front == OWN_WINDOW {
                &[]
            } else {
                &["key", "text"]
            };
            v.ends(gone, &format!("flood {flood}, front {front:#x}"));
        }
    }
}

/// Our window takes the front at any moment of a typed line: not one more character goes, by key or
/// by Unicode, no window of ours is asked for a layout, and nothing typed stays down.
#[test]
fn a_text_stops_where_our_window_takes_the_front() {
    // Capitals (Shift), a layout's switch, and a character only Unicode has.
    const LINE: &str = "aBфc€d";
    for front in [OWN_WINDOW, OTHER_WINDOW] {
        for ms in 0..450 {
            let mut v = Viewer::guest(false);
            v.send(text(LINE, Some(true)));
            v.send(key("Enter", 1));
            v.send(key("Enter", 0));
            v.h.at(ms);
            v.h.world().foreground = front;
            let asked = v.h.world().requested.len();
            v.h.run();
            let what = format!("{ms} ms, front {front:#x}");
            assert_eq!(v.landed(OURS), Vec::<&str>::new(), "{what}");
            v.nothing_held(&what);
            if front == OWN_WINDOW {
                assert_eq!(v.h.world().requested.len(), asked, "{what}: a request");
            } else {
                assert_eq!(v.landed(OTHERS).len(), LINE.chars().count() + 1, "{what}");
            }
        }
    }
}

/// Text in a queue sent at once: what was typed keeps nothing down, the rest goes nowhere, and
/// what comes after goes on.
#[test]
fn a_text_sent_at_once_does_not_go_into_our_window() {
    for front in [OWN_WINDOW, OTHER_WINDOW] {
        let mut v = Viewer::guest(false);
        v.send(text("ABCDEF", Some(true)));
        v.h.at(25);
        v.send(wheel(None));
        v.h.world().landed.clear();
        v.h.world().foreground = front;
        assert!(v.h.rt.typist.has_work());
        for _ in 0..=MAX_QUEUED_JOBS {
            v.route(UP).unwrap();
        }
        let gone: &[&str] = if front == OWN_WINDOW {
            &[]
        } else {
            &["text", "wheel"]
        };
        v.ends(gone, &format!("front {front:#x}"));
        assert!(v.h.rt.defer_taps, "taps are held to the minimum again");
        v.h.world().foreground = OTHER_WINDOW;
        v.h.world().landed.clear();
        v.send(key("KeyW", 1));
        v.send(key("KeyW", 0));
        v.ends(&["key"], "after it");
    }
}

/// A drag that ends over our window: the button comes up, at once and from the queue.
#[test]
fn a_release_over_our_window_always_arrives() {
    for queued in [false, true] {
        let mut v = Viewer::guest(true);
        v.send(DOWN);
        v.h.at(100);
        if queued {
            v.queue_opens();
        }
        v.send(OVER);
        v.send(key("KeyQ", 1));
        v.send(UP);
        v.send(key("KeyQ", 0));
        v.h.run();
        assert_eq!(v.h.cursor_at(), (2520, 960));
        assert_eq!(v.landed(OURS), Vec::<&str>::new());
        v.nothing_held("a drag");
        let buttons = v.h.world().hid_buttons.clone();
        assert_eq!(buttons, [(1, Some((1, true))), (0, Some((1, false)))]);
    }
}

/// Our window comes up on the other monitor while the press waits for the cursor to be brought to
/// its pixel there.
#[test]
fn a_press_waiting_for_a_placement_is_judged_when_the_cursor_is_there() {
    let left = Space {
        left: -2560,
        top: 0,
        width: 2560,
        height: 1440,
    };
    for ours in [true, false] {
        let mut v = Viewer::guest(false);
        v.h.plan_moves_on(144, left, 120);
        v.send(InputMessage::Move { x: 0.5, y: 0.5 });
        v.send(DOWN);
        v.send(UP);
        assert!(v.h.rt.placement_pending() && v.h.rt.typist.has_work());
        if ours {
            v.h.world().ours_at.push((-2000, 100, -500, 1400));
        }
        v.ends(if ours { &[] } else { &["press"] }, "a placement");
    }
}

/// A press waits for an `m` to show: judged where the cursor is once it does, so leaving our window
/// and clicking beside it goes; and where the cursor still is when it never does.
#[test]
fn a_press_waiting_for_the_cursor_is_judged_where_it_is_then() {
    for ours in [true, false] {
        for deaf in [false, true] {
            let mut v = Viewer::guest(ours);
            {
                let mut w = v.h.world();
                let sim = &mut w.cursor.as_mut().unwrap().sim;
                sim.warp(2500, 1000);
                sim.deaf = deaf;
            }
            v.route(BESIDE).unwrap();
            v.route(DOWN).unwrap();
            v.route(UP).unwrap();
            let goes = !ours || !deaf;
            let gone: &[&str] = if goes { &["press"] } else { &[] };
            v.ends(gone, &format!("ours {ours}, the cursor stays {deaf}"));
        }
    }
}

/// The game mode's relative moves: the press right behind one is judged where it takes the cursor,
/// not where the cursor still shows.
#[test]
fn a_press_right_behind_a_relative_move_is_judged_where_it_takes_the_cursor() {
    let rel = |s, dx: f64| InputMessage::Rel {
        dx,
        dy: 0.0,
        s: Some(s),
        x: None,
        y: None,
    };
    for queued in [false, true] {
        for ours in [true, false] {
            let mut v = Viewer::guest(ours);
            if queued {
                v.queue_opens();
            }
            for s in 1..=2 {
                v.route(rel(s, 0.2)).unwrap();
            }
            v.route(DOWN).unwrap();
            v.route(UP).unwrap();
            v.route(wheel(Some(true))).unwrap();
            let gone: &[&str] = if ours { &[] } else { &["press", "wheel"] };
            v.ends(gone, &format!("ours {ours}, queued {queued}"));
            let (x, _) = v.h.cursor_at();
            assert!((2000..3000).contains(&x), "it was over the window: {x}");
        }
    }
}

/// Every way out by which an event goes at once, our window in its way since it was let in: the
/// driver, a broken device, a desktop the driver may not drive, a key past the descriptor, a seventh.
#[test]
fn whichever_path_it_takes_nothing_lands_in_our_window() {
    type Path = (&'static str, fn(&mut Viewer));
    let paths: [Path; 4] = [
        ("driver", |_| {}),
        ("broken", |v| v.h.rt.broken = true),
        ("blocked", |v| v.h.world().target = Target::Blocked),
        ("six keys held", |v| {
            for code in ["KeyQ", "KeyE", "KeyR", "KeyT", "KeyY", "KeyU"] {
                v.send(key(code, 1));
            }
        }),
    ];
    let events = [
        DOWN,
        wheel(None),
        wheel(Some(true)),
        key("KeyW", 1),
        key("F13", 1),
        text("hi", None),
        text("h", Some(true)),
    ];
    for (path, set) in paths {
        for event in &events {
            for ours in [true, false] {
                let what = format!("{path}: {event:?}, ours {ours}");
                let mut v = Viewer::guest(false);
                set(&mut v);
                v.h.at(100);
                {
                    let mut w = v.h.world();
                    w.landed.clear();
                    if ours {
                        w.foreground = OWN_WINDOW;
                        w.ours_at.push((0, 0, 3600, 2400));
                    }
                }
                v.route(event.clone()).unwrap();
                v.h.run();
                assert_eq!(v.landed(OURS), Vec::<&str>::new(), "{what}");
                let went = v.landed(OTHERS);
                if ours {
                    assert!(went.is_empty(), "{what}: {went:?}");
                } else {
                    assert_eq!(went.len(), 1, "{what}: {went:?}");
                }
            }
        }
    }
}

/// No driver open: the same look before `SendInput`. A release goes; a key kept back lets go of
/// everything held.
#[test]
fn without_the_driver_nothing_lands_in_our_window_either() {
    for ours in [true, false] {
        for (event, lands) in [
            (DOWN, Some("press")),
            (wheel(None), Some("wheel")),
            (key("KeyW", 1), Some("key")),
            (text("hi", None), Some("text")),
            (UP, None),
            (key("KeyW", 0), None),
        ] {
            let v = Viewer::guest(false);
            if ours {
                v.h.world().ours_at.push((0, 0, 3600, 2400));
                v.h.world().foreground = OWN_WINDOW;
            }
            // The release is of a press that went.
            v.h.world().sendinput_buttons.insert(0);
            v.h.world().windows_buttons = 1;
            let (sendinput, desk) = (FakeSendInput::of(&v.h), &mut FakeDesk::of(&v.h));
            send_without_driver(&sendinput, desk, &v.own, &event).unwrap();
            let kept = ours && lands.is_some();
            assert_eq!(v.landed(OURS), Vec::<&str>::new());
            let sent = v.h.world().count(|o| matches!(o, Out::SendInput(_)));
            assert_eq!(sent, usize::from(!kept), "{event:?}");
            let released = v.h.world().count(|o| *o == Out::SendInputRelease);
            let typed = matches!(lands, Some("key" | "text"));
            assert_eq!(released, usize::from(kept && typed), "{event:?}");
        }
    }
}

/// The device breaks while input waits: the rest goes by `SendInput`, judged all the same.
#[test]
fn what_waited_when_the_device_broke_is_judged_too() {
    for ours in [true, false] {
        let mut v = Viewer::guest(ours);
        v.queue_opens();
        for event in [DOWN, UP, wheel(None)] {
            v.send(event);
        }
        {
            let mut w = v.h.world();
            w.cursor.as_mut().unwrap().sim.warp(2500, 1000);
        }
        v.h.rt.broken = true;
        v.h.run();
        assert_eq!(v.landed(OURS), Vec::<&str>::new());
        let gone: &[&str] = if ours { &[] } else { &["press", "wheel"] };
        assert_eq!(v.landed(OTHERS), gone);
    }
}

/// The role is the one at the moment the press goes.
#[test]
fn a_role_that_changed_while_input_waited_decides() {
    let click = |v: &mut Viewer| {
        v.queue_opens();
        for event in [OVER, DOWN, UP] {
            v.send(event);
        }
    };
    let mut v = Viewer::new(ViewerRole::Guest, true);
    v.h.world().ours_at.push(WINDOW);
    click(&mut v);
    v.role.put(ViewerRole::Owner);
    v.h.run();
    assert_eq!(v.landed(OURS), ["press"], "the owner by now");

    let mut v = Viewer::new(ViewerRole::Owner, true);
    v.h.world().ours_at.push(WINDOW);
    click(&mut v);
    v.role.put(ViewerRole::Guest);
    v.ends(&[], "a guest by now");
}

/// The owner no confirmed key signed for: our main window is his, but not once the pairing panel
/// opened in it.
#[test]
fn an_unconfirmed_owners_press_does_not_land_on_a_trust_window() {
    for panel in [true, false] {
        let mut v = Viewer::new(ViewerRole::Owner, false);
        v.trust.set_main(OWN_WINDOW);
        v.h.world().ours_at.push(WINDOW);
        v.queue_opens();
        for event in [OVER, DOWN, UP, key("Enter", 1), key("Enter", 0)] {
            v.send(event);
        }
        v.trust.set_panel_open(panel);
        v.h.world().foreground = OWN_WINDOW;
        if panel {
            v.ends(&[], "the panel is open");
        } else {
            v.h.run();
            assert_eq!(v.landed(OURS), ["press", "key"]);
        }
    }
}

/// The question of the access reset opens while input waits: nothing goes, a confirmed owner's
/// moves included, but the releases.
#[test]
fn nothing_that_waited_goes_while_the_reset_question_is_open() {
    for open in [true, false] {
        let mut v = Viewer::new(ViewerRole::Owner, true);
        v.send(InputMessage::Down { b: 2 });
        v.h.at(100);
        v.queue_opens();
        for event in [BESIDE, DOWN, UP, wheel(None), InputMessage::Up { b: 2 }] {
            v.send(event);
        }
        if open {
            v.trust.open_question();
        }
        let gone: &[&str] = if open { &[] } else { &["press", "wheel"] };
        v.ends(gone, "the question");
        let at = if open { (1000, 1000) } else { (360, 960) };
        assert_eq!(v.h.cursor_at(), at);
    }
}

/// Game-only mode's click that asks the game back to the front, made after a wait for the cursor.
#[test]
fn an_activation_click_is_not_made_on_our_window() {
    for ours in [true, false] {
        let mut v = Viewer::guest(ours);
        v.h.at(16);
        v.h.rt.kept_by(v.own.clone());
        let now = v.h.now;
        let made = v.h.rt.activation_click(0, (2600, 700), (3600, 2400), now);
        assert_eq!(made.is_ok(), !ours, "{made:?}");
        v.ends(if ours { &[] } else { &["press"] }, "an activation");
    }
}

/// The button watch's re-send of a press the game missed the release of: our window has come under
/// the pointer meanwhile. It asks what the press was kept by, not the last event's.
#[test]
fn a_resent_press_does_not_land_in_our_window() {
    for ours in [true, false] {
        let mut v = Viewer::guest(false);
        v.h.world().game = Some(FakeGame::right_button());
        v.h.rt.confine_to(QueueGate::Game(0x10));
        let turn = |v: &mut Viewer, at: u64| {
            v.h.at(at);
            v.send(InputMessage::Down { b: 2 });
            v.h.at(at + 200);
            v.send(InputMessage::Up { b: 2 });
        };
        for n in 0..3 {
            turn(&mut v, n * 500);
        }
        v.h.at(1500);
        v.h.world().game.as_mut().unwrap().lose_releases = 1;
        turn(&mut v, 1500);
        v.h.world().landed.clear();
        if ours {
            v.h.world().ours_at.push((0, 0, 3600, 2400));
        }
        // Another session's event since, which nothing keeps.
        v.h.rt.kept_by(Own::default());
        v.h.run();
        assert_eq!(v.h.rt.watch.tally().resent, 1);
        v.ends(if ours { &[] } else { &["press"] }, "a re-send");
    }
}

/// Mouse Keys, and the on-screen keyboard while our window has the front: the core's rules, asked of
/// what waited too.
#[test]
fn mouse_keys_and_the_on_screen_keyboard_are_judged_at_the_last_instant() {
    for on in [true, false] {
        let mut v = Viewer::guest(true);
        v.queue_opens();
        v.send(OVER);
        v.send(key("Numpad5", 1));
        v.send(key("Numpad5", 0));
        v.h.world().mouse_keys = on;
        v.ends(if on { &[] } else { &["key"] }, "Mouse Keys");

        let mut v = Viewer::guest(false);
        v.queue_opens();
        v.send(DOWN);
        v.send(UP);
        v.h.world().no_activate = on;
        v.h.world().foreground = OWN_WINDOW;
        v.ends(if on { &[] } else { &["press"] }, "an on-screen keyboard");
    }
}

/// A confirmed owner pays no window read; a guest in a game loses nothing, nor where the windows
/// cannot be read.
#[test]
fn nobody_loses_anything_while_our_windows_are_elsewhere() {
    let play = |v: &mut Viewer| {
        for round in 0..20_u64 {
            v.h.at(round * 200);
            for event in [
                key("KeyW", 1),
                BESIDE,
                DOWN,
                wheel(None),
                UP,
                key("KeyW", 0),
                text("Hi", Some(true)),
            ] {
                v.send(event);
            }
        }
        v.h.run();
        let w = v.h.world();
        (w.landed.len(), w.typed_text())
    };
    let mut free = Viewer::new(ViewerRole::Guest, false);
    free.own = Own::default();
    let all = play(&mut free);
    assert!(all.0 > 80, "{all:?}");

    let mut owner = Viewer::new(ViewerRole::Owner, true);
    owner.h.world().ours_at.push((0, 0, 3600, 2400));
    assert_eq!(play(&mut owner), all);
    assert_eq!(owner.h.world().window_looks, 0, "no window read for him");

    assert_eq!(play(&mut Viewer::guest(true)), all, "a guest");
    let mut unreadable = Viewer::guest(true);
    unreadable.h.world().windows_unreadable = true;
    assert_eq!(play(&mut unreadable), all, "unreadable windows");
}

/// A key kept back means one of ours has the front: what is held is let go, and what waited behind
/// the key goes nowhere either, a press beside our window included.
#[test]
fn a_key_kept_back_drops_what_waits_behind_it_and_releases() {
    for front in [OWN_WINDOW, OTHER_WINDOW] {
        let mut v = Viewer::guest(false);
        v.send(key("ShiftLeft", 1));
        v.queue_opens();
        for event in [key("KeyE", 1), DOWN, UP, key("KeyE", 0)] {
            v.send(event);
        }
        v.h.world().foreground = front;
        v.h.run();
        let gone: &[&str] = if front == OWN_WINDOW {
            &[]
        } else {
            &["key", "press"]
        };
        assert_eq!(v.landed(OTHERS), gone);
        assert_eq!(v.landed(OURS), Vec::<&str>::new());
        let shift = u8::from(front == OTHER_WINDOW) * 2;
        assert_eq!(v.h.rt.state.held.modifiers, shift, "front {front:#x}");
    }
}

/// Each queued event asks what kept its own session, not the last one's: in turn, and in a queue
/// sent at once, the event that found it full included.
#[test]
fn a_queued_event_keeps_its_own_sessions_guard() {
    /// Another session's event, which nothing keeps.
    fn free(v: &mut Viewer, event: InputMessage) {
        v.h.rt.kept_by(Own::default());
        v.h.inject(event).unwrap();
    }
    let fill = |v: &mut Viewer| {
        while v.h.rt.typist.queue.len() < MAX_QUEUED_JOBS {
            free(v, UP);
        }
    };
    let over = |v: &Viewer| {
        let mut w = v.h.world();
        w.cursor.as_mut().unwrap().sim.warp(2500, 1000);
    };
    for flood in [false, true] {
        let what = format!("flood {flood}");
        let mut v = Viewer::guest(true);
        v.queue_opens();
        for event in [DOWN, UP, wheel(None)] {
            v.send(event);
        }
        over(&v);
        if flood {
            fill(&mut v);
        }
        free(&mut v, UP);
        v.ends(&[], &what);
        free(&mut v, DOWN);
        free(&mut v, UP);
        v.h.run();
        assert_eq!(v.landed(OURS), ["press"], "{what}: the free session's");

        // A wheel held for the typing's Shift.
        let mut v = Viewer::guest(true);
        v.send(text("AB", Some(true)));
        v.h.at(15);
        v.send(wheel(None));
        over(&v);
        free(&mut v, UP);
        if flood {
            fill(&mut v);
            free(&mut v, UP);
        }
        v.h.run();
        assert_eq!(v.landed(OURS), Vec::<&str>::new(), "{what}: a held wheel");
    }

    let mut v = Viewer::guest(true);
    v.queue_opens();
    over(&v);
    fill(&mut v);
    v.route(DOWN).unwrap();
    v.route(UP).unwrap();
    v.ends(&[], "the press that found the queue full");
}

/// One `r`: a hand's motion, and where the viewer says its pointer is.
fn rel(dx: f64, to: Option<(f64, f64)>) -> InputMessage {
    InputMessage::Rel {
        dx,
        dy: 0.0,
        s: None,
        x: to.map(|t| t.0),
        y: to.map(|t| t.1),
    }
}

/// A hand's motion from 1000, 1000 to about 2500, 1000: on 3600 pixels at 1.5 px a count.
const HAND: f64 = 0.278;

/// Moves whose end nothing in our books tells.
#[derive(Clone, Copy, Debug)]
enum Case {
    /// The camera's: a hidden cursor.
    Hidden,
    /// The camera's: the cursor is not on the session's monitor.
    OffTheMonitor,
    /// A button held, and the pointer's word is not where the hand goes.
    HeldButton,
}

const CASES: [Case; 3] = [Case::Hidden, Case::OffTheMonitor, Case::HeldButton];

/// Which way the events take.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Way {
    Driver,
    /// Behind a key's tap.
    Queued,
    /// The device broke: `SendInput` through the router.
    Broken,
    /// No driver open.
    SendInput,
}

const WAYS: [Way; 4] = [Way::Driver, Way::Queued, Way::Broken, Way::SendInput];

impl Viewer {
    /// The case set up, on the way it goes, and its moves by `hand`.
    fn start(&mut self, case: Case, way: Way, hand: f64) -> Vec<InputMessage> {
        match case {
            Case::Hidden => {
                self.h.world().cursor.as_mut().unwrap().sim.showing = false;
                vec![rel(hand, None)]
            }
            Case::OffTheMonitor => {
                let left = Space {
                    left: -2560,
                    top: 0,
                    width: 2560,
                    height: 2400,
                };
                self.h.plan_moves_on(144, left, 144);
                vec![rel(hand * 3600.0 / 2560.0, None)]
            }
            Case::HeldButton => {
                let held = InputMessage::Down { b: 1 };
                // Held long enough for its release to go at once.
                self.burst(if way == Way::Queued { Way::Driver } else { way }, &[held]);
                let now = u64::try_from(self.h.now.duration_since(self.h.world().t0).as_millis());
                self.h.at(now.unwrap() + 100);
                self.h.world().landed.clear();
                vec![rel(hand, Some((0.944, 0.4167))), InputMessage::Up { b: 1 }]
            }
        }
    }

    /// All of it at once, back to back, as a viewer that waits for nothing sends it.
    fn burst(&mut self, way: Way, events: &[InputMessage]) {
        match way {
            Way::Driver => {}
            Way::Queued => self.queue_opens(),
            Way::Broken => self.h.rt.broken = true,
            Way::SendInput => {
                let sendinput = FakeSendInput::of(&self.h);
                for event in events {
                    let desk = &mut FakeDesk::of(&self.h);
                    send_without_driver(&sendinput, desk, &self.own, event).unwrap();
                }
                return;
            }
        }
        for event in events {
            self.route(event.clone()).unwrap();
        }
        self.h.run();
    }

    /// Everything came up, on whichever path went down.
    fn all_up(&self, what: &str) {
        let w = self.h.world();
        assert!(
            w.buttons_in_the_end() == 0 && w.sendinput_buttons.is_empty(),
            "{what}: buttons"
        );
        let device = w.keyboard_reports().pop();
        assert!(
            w.sendinput_down.is_empty() && device.is_none_or(|(_, m, k)| m == 0 && k.is_empty()),
            "{what}: keys"
        );
    }
}

/// The pointer's motion is the viewer's to choose, and so is any place we would predict from it: a
/// hidden cursor's camera move books nothing, a cursor off the picture's monitor neither, and with
/// a button held the pointer's word (`x`, `y`) may be elsewhere than the hand's motion goes. Whatever
/// comes right behind is judged where the cursor really is.
#[test]
fn what_follows_a_move_is_judged_where_the_cursor_really_went() {
    let mut into_ours = Vec::new();
    for case in CASES {
        for way in WAYS {
            for (what, lands) in [
                (vec![DOWN, UP], "press"),
                (vec![key("Numpad5", 1), key("Numpad5", 0)], "key"),
            ] {
                for ours in [true, false] {
                    let when = format!("{case:?}, {way:?}, {lands}, ours {ours}");
                    let mut v = Viewer::guest(ours);
                    v.h.world().mouse_keys = lands == "key";
                    let mut burst = v.start(case, way, HAND);
                    burst.extend(what.clone());
                    v.burst(way, &burst);
                    let (x, y) = v.h.cursor_at();
                    assert!((2000..3000).contains(&x) && y == 1000, "{when}: {x}, {y}");
                    v.all_up(&when);
                    if !v.landed(OURS).is_empty() {
                        into_ours.push(when);
                        continue;
                    }
                    let there: Vec<_> = (!ours).then_some(lands).into_iter().collect();
                    assert_eq!(v.landed(OTHERS), there, "{when}");
                }
            }
        }
    }
    assert!(into_ours.is_empty(), "landed in our window: {into_ours:#?}");
}

/// The other way round: right after the pointer left our window, by any motion, the click goes,
/// though the cursor still shows over it.
#[test]
fn what_follows_a_move_off_our_window_goes() {
    let mut lost = Vec::new();
    for case in [None].into_iter().chain(CASES.map(Some)) {
        for way in WAYS {
            let when = format!("{case:?}, {way:?}");
            let mut v = Viewer::guest(true);
            let mut burst = match case {
                Some(case) => v.start(case, way, -HAND),
                None => vec![BESIDE],
            };
            {
                let mut w = v.h.world();
                w.cursor.as_mut().unwrap().sim.warp(2500, 1000);
            }
            burst.extend([DOWN, UP]);
            v.burst(way, &burst);
            assert_eq!(v.landed(OURS), Vec::<&str>::new(), "{when}");
            if v.landed(OTHERS) != ["press"] {
                lost.push(when.clone());
            }
            v.all_up(&when);
        }
    }
    assert!(lost.is_empty(), "lost: {lost:#?}");
}

/// A key under Mouse Keys right behind an absolute move off our window, which no button's wait covers.
#[test]
fn a_mouse_key_right_behind_an_absolute_move_is_judged_where_it_went() {
    for way in WAYS {
        for (from, to, lands) in [((1000, 1000), OVER, false), ((2500, 1000), BESIDE, true)] {
            if way == Way::Queued && lands {
                // The key that opens the queue would itself be over our window.
                continue;
            }
            let mut v = Viewer::guest(true);
            {
                let mut w = v.h.world();
                w.mouse_keys = true;
                w.cursor.as_mut().unwrap().sim.warp(from.0, from.1);
            }
            v.burst(way, &[to, key("Numpad5", 1), key("Numpad5", 0)]);
            assert_eq!(v.landed(OURS), Vec::<&str>::new(), "{way:?}");
            assert_eq!(v.landed(OTHERS).len(), usize::from(lands), "{way:?}");
        }
    }
}

/// The wheel waits for nothing: over our window it is dropped, by where the cursor shows or where a
/// move just sent it by the planner's book.
#[test]
fn a_wheel_over_our_window_is_dropped_at_once() {
    for way in WAYS {
        for moved in [
            None,
            Some(OVER),
            Some(rel(HAND, None)),
            Some(rel(HAND, Some((0.7, 0.4167)))),
        ] {
            let what = format!("{way:?}, {moved:?}");
            let mut v = Viewer::guest(true);
            if moved.is_none() {
                v.h.world().cursor.as_mut().unwrap().sim.warp(2500, 1000);
            }
            let burst: Vec<_> = moved.into_iter().chain([wheel(None)]).collect();
            v.burst(way, &burst);
            assert!(v.h.world().landed.is_empty(), "{what}");
        }
    }
}

/// The pointer's word over our window while the hand, a button held, goes nowhere near it: the cursor
/// does not get there, and the click goes.
#[test]
fn a_click_goes_where_the_cursor_is_whatever_the_pointers_word() {
    for way in WAYS {
        let mut v = Viewer::guest(true);
        v.start(Case::HeldButton, way, HAND);
        let up = InputMessage::Up { b: 1 };
        v.burst(way, &[rel(0.001, Some((0.7, 0.4167))), up, DOWN, UP]);
        assert!(v.h.cursor_at().0 < 2000, "{way:?}");
        assert_eq!(v.landed(OTHERS), ["press"], "{way:?}");
    }
}

/// A line is typed for seconds while the camera turns without a pause and the wheel with it: for a
/// guest everything goes when it goes for anybody — the moves at once, the wheel at once or as soon
/// as the typing's Shift is up.
#[test]
fn the_camera_and_the_wheel_keep_going_while_a_line_is_typed() {
    let play = |guarded: bool| {
        let mut v = Viewer::guest(false);
        if !guarded {
            v.own = Own::default();
        }
        v.h.world().cursor.as_mut().unwrap().sim.showing = false;
        v.route(text(&"Abcdefghij".repeat(6), Some(true))).unwrap();
        for n in 1..=100_u64 {
            v.h.at(n * 8);
            v.route(rel(if n % 2 == 0 { 0.01 } else { -0.01 }, None))
                .unwrap();
            if n % 7 == 0 {
                v.route(wheel(Some(true))).unwrap();
            }
        }
        assert!(v.h.rt.typist.has_work(), "the line is still typed");
        let timeline = v.h.world().device_timeline();
        v.h.run();
        timeline
    };
    let timeline = play(true);
    let moves: Vec<_> = timeline
        .iter()
        .filter(|t| t.1 == "r")
        .map(|t| t.0)
        .collect();
    assert_eq!(moves, (1..=100).map(|n| n * 8).collect::<Vec<_>>());
    let wheels: Vec<_> = timeline.iter().filter(|t| t.1.starts_with('w')).collect();
    assert_eq!(wheels.len(), 14, "all of them while it is typed");
    assert!(wheels.iter().all(|w| w.1 == "w+mods00"), "{wheels:?}");
    assert_eq!(timeline, play(false));
}

/// A key pressed behind a press that settled is let go when the viewer lets it go: its hold is shorter
/// by what it waited, never longer, and never under the minimum.
#[test]
fn a_hold_behind_a_press_that_settled_ends_on_time() {
    for typed in [true, false] {
        let mut v = Viewer::guest(false);
        v.h.world().cursor.as_mut().unwrap().sim.showing = false;
        v.route(rel(0.01, None)).unwrap();
        v.route(DOWN).unwrap();
        assert!(v.h.rt.typist.has_work(), "it settles");
        v.route(UP).unwrap();
        if typed {
            v.route(text("abcdefghij", Some(true))).unwrap();
        }
        v.route(key("KeyW", 1)).unwrap();
        v.route(rel(0.01, None)).unwrap();
        for ms in (10..250).step_by(10) {
            v.h.at(ms);
            v.route(rel(0.001, None)).unwrap();
        }
        v.h.at(250);
        v.route(key("KeyW", 0)).unwrap();
        v.h.run();
        let reports = v.h.world().keyboard_reports();
        let w = reports.iter().find(|r| r.2 == [0x1a]).unwrap().0;
        let up = reports.last().unwrap().0;
        if typed {
            assert_eq!(up - w, 30, "both waited behind the line");
        } else {
            assert_eq!(up, 250);
            assert!(w <= 38, "after the settling and the click's hold: {w} ms");
        }
    }
}

/// Presses that settle one after another, each behind a move, do not push what follows ever later.
#[test]
fn waits_to_settle_do_not_add_up() {
    let play = |guarded: bool| {
        let mut v = Viewer::guest(false);
        if !guarded {
            v.own = Own::default();
        }
        v.h.world().cursor.as_mut().unwrap().sim.showing = false;
        for n in 0..300_u64 {
            v.h.at(n * 5);
            v.route(rel(0.001, None)).unwrap();
            match n % 12 {
                0 => v.route(DOWN).unwrap(),
                8 => v.route(UP).unwrap(),
                _ => {}
            }
        }
        v.h.run();
        let reports = v.h.world().mouse_reports();
        reports.iter().map(|r| r.0).collect::<Vec<_>>()
    };
    let (late, free) = (play(true), play(false));
    assert_eq!(late.len(), free.len());
    for (late, free) in late.iter().zip(&free) {
        assert!(late - free <= 8, "{late} for {free}");
    }
}

/// Under Mouse Keys Windows moves the cursor by itself, from Numpad6 going down until its release is
/// seen. What comes right behind is judged where that took it; without Mouse Keys nothing waits.
#[test]
fn what_follows_a_mouse_keys_step_is_judged_after_it() {
    let mut into_ours = Vec::new();
    for way in WAYS {
        for steps in [(40, 0), (0, 40)] {
            for (what, lands) in [
                (vec![DOWN, UP], "press"),
                (vec![key("Numpad5", 1), key("Numpad5", 0)], "key"),
            ] {
                for ours in [true, false] {
                    let when = format!("{way:?}, {steps:?}, {lands}, ours {ours}");
                    let mut v = Viewer::guest(ours);
                    {
                        let mut w = v.h.world();
                        w.cursor.as_mut().unwrap().sim.warp(1980, 1000);
                        w.mouse_keys = true;
                        w.mouse_key_steps = steps;
                    }
                    let (down, up) = (key("Numpad6", 1), key("Numpad6", 0));
                    let mut burst = what.clone();
                    if steps.0 != 0 {
                        burst.insert(0, down);
                        burst.push(up);
                    } else {
                        // Held long enough for its release to go at once.
                        v.burst(way, &[down]);
                        v.h.at(400);
                        v.h.world().landed.clear();
                        burst.insert(0, up);
                    }
                    v.burst(way, &burst);
                    assert!(v.h.cursor_at().0 > 2000, "{when}: it moved");
                    v.all_up(&when);
                    if !v.landed(OURS).is_empty() {
                        into_ours.push(when);
                        continue;
                    }
                    let mut there = vec!["key"; usize::from(steps.0 != 0)];
                    there.extend((!ours).then_some(lands));
                    assert_eq!(v.landed(OTHERS), there, "{when}");
                }
            }
        }
    }
    assert!(into_ours.is_empty(), "landed in our window: {into_ours:#?}");

    let timeline = |guarded: bool| {
        let mut v = Viewer::guest(false);
        if !guarded {
            v.own = Own::default();
        }
        v.burst(Way::Driver, &[key("Numpad6", 1), DOWN, key("Numpad5", 1)]);
        let timeline = v.h.world().device_timeline();
        timeline
    };
    assert_eq!(timeline(true), timeline(false), "no Mouse Keys: no wait");
}

/// A move onto our window by name and one by hand off it, back to back: the first names nothing any
/// more.
#[test]
fn a_click_after_a_named_move_and_a_hands_way_back_goes() {
    for way in WAYS {
        let mut v = Viewer::guest(true);
        v.burst(way, &[OVER, rel(-HAND, None), DOWN, UP]);
        assert!(v.h.cursor_at().0 < 2000, "{way:?}: off it");
        assert_eq!(v.landed(OTHERS), ["press"], "{way:?}");
        assert_eq!(v.landed(OURS), Vec::<&str>::new(), "{way:?}");
    }
}

/// A camera turned without a pause, with clicks and the wheel in it: a guest loses none, in order,
/// and falls behind by no more than one wait. A confirmed owner, and a guest whose pointer rests,
/// wait for nothing at all.
#[test]
fn a_stream_of_moves_with_clicks_loses_none() {
    let play = |v: &mut Viewer, moving: bool, typing: bool| {
        v.h.world().cursor.as_mut().unwrap().sim.showing = false;
        if typing {
            v.windows_10_typing();
        }
        let mut button = false;
        for n in 0..408_u64 {
            v.h.at(100 + n * 8);
            if moving {
                v.route(rel(if n % 2 == 0 { 0.01 } else { -0.01 }, None))
                    .unwrap();
            }
            if n % 6 == 0 {
                button = !button;
                v.route(if button { DOWN } else { UP }).unwrap();
            }
            v.route(wheel(Some(true))).unwrap();
        }
        v.h.at(100 + 408 * 8 + 10);
        assert!(!v.h.rt.typist.has_work(), "it kept up");
        if typing {
            v.route(key("Digit1", 0)).unwrap();
        }
        v.all_up("the stream");
        let timeline = v.h.world().device_timeline();
        let order: Vec<_> = timeline.iter().map(|t| t.1.clone()).collect();
        (timeline, order)
    };
    for (moving, typing) in [(true, false), (false, false), (true, true), (false, true)] {
        let mut free = Viewer::guest(false);
        free.own = Own::default();
        let (timeline, order) = play(&mut free, moving, typing);
        let mut owner = Viewer::new(ViewerRole::Owner, true);
        let owners = play(&mut owner, moving, typing).0;
        assert_eq!(owners, timeline, "the owner: no wait");
        let mut guest = Viewer::guest(false);
        let (late, kept) = play(&mut guest, moving, typing);
        assert_eq!(kept, order, "a guest, moving {moving}, typing {typing}");
        if !moving {
            assert_eq!(late, timeline, "nothing of ours moved: no wait");
        }
    }
}

/// The same when it is we who let the key go: a key kept from our window releases everything.
#[test]
fn a_press_after_we_let_a_mouse_key_go_is_judged_after_its_step() {
    let mut v = Viewer::guest(true);
    {
        let mut w = v.h.world();
        w.cursor.as_mut().unwrap().sim.warp(1980, 1000);
        w.mouse_keys = true;
        w.mouse_key_steps = (0, 40);
    }
    v.route(key("Numpad6", 1)).unwrap();
    v.h.at(400);
    let front = std::mem::replace(&mut v.h.world().foreground, OWN_WINDOW);
    v.route(key("KeyE", 1)).unwrap();
    v.h.world().foreground = front;
    v.route(DOWN).unwrap();
    v.route(UP).unwrap();
    v.ends(&["key"], "Numpad6 alone");
}

/// Moves pass the keys that wait for a layout: a key under Mouse Keys still waits for the last of them,
/// and is not put off for ever.
#[test]
fn a_mouse_key_the_moves_pass_goes_after_the_last_of_them() {
    let mut v = Viewer::guest(true);
    v.h.world().cursor.as_mut().unwrap().sim.showing = false;
    v.h.world().mouse_keys = true;
    v.h.world().request_refused = true;
    v.route(InputMessage::Key {
        d: 1,
        code: "KeyA".into(),
        key: Some("ф".into()),
        mods: None,
        src: None,
    })
    .unwrap();
    for n in 0..200_u64 {
        v.h.at(20 + n * 3);
        v.route(rel(HAND / 40.0 * f64::from(u8::from(n < 40)), None))
            .unwrap();
        v.route(rel(if n % 2 == 0 { 0.002 } else { -0.002 }, None))
            .unwrap();
    }
    assert_eq!(v.landed(OURS), Vec::<&str>::new());
    assert_eq!(
        v.landed(OTHERS),
        ["key"],
        "before the pointer was over ours"
    );
}

/// An absolute move that never shows (late, or a clipped cursor): the click after it was meant for the
/// pixel it named. The next one, sent beside our window, goes.
#[test]
fn a_click_is_not_made_when_the_move_named_our_window_and_does_not_show() {
    for way in [Way::Driver, Way::Broken, Way::SendInput] {
        let mut v = Viewer::guest(true);
        v.h.world().cursor.as_mut().unwrap().sim.deaf = true;
        v.burst(way, &[OVER, DOWN, UP]);
        assert_eq!(v.landed(OTHERS), Vec::<&str>::new(), "{way:?}");
        v.burst(way, &[BESIDE, DOWN, UP]);
        assert_eq!(v.landed(OTHERS), ["press"], "{way:?}");
    }
}

/// A queue sent at once can wait for nothing: what comes right behind a move is dropped, not guessed.
#[test]
fn a_press_behind_a_move_in_a_queue_sent_at_once_is_dropped() {
    for ours in [true, false] {
        let mut v = Viewer::guest(ours);
        let mut burst = v.start(Case::Hidden, Way::Queued, HAND);
        v.queue_opens();
        burst.extend([DOWN, UP]);
        for event in burst {
            v.route(event).unwrap();
        }
        while v.h.rt.typist.queue.len() < MAX_QUEUED_JOBS {
            v.route(UP).unwrap();
        }
        v.route(UP).unwrap();
        v.ends(&[], "sent at once");
    }
}

impl Viewer {
    /// Windows 10, a typing key held: the left button goes in report 4, and a relative move right behind
    /// a press may overtake it.
    fn windows_10_typing(&mut self) {
        self.h.windows_10();
        self.h.world().moves_overtake = true;
        self.route(key("Digit1", 1)).unwrap();
        self.h.at(50);
        self.h.world().landed.clear();
    }

    /// The key comes up, and [`Self::ends`].
    fn ends_typing(&mut self, elsewhere: &[&str], what: &str) {
        self.route(key("Digit1", 0)).unwrap();
        self.ends(elsewhere, what);
        assert_eq!(self.h.world().lefts_dropped, 0, "{what}");
    }

    /// The left presses Windows took: the report each came in.
    fn lefts(&self) -> Vec<u8> {
        let w = self.h.world();
        let presses = w.button_edges.iter().filter(|e| e.2 == 1 && e.3);
        presses.map(|e| e.1).collect()
    }

    /// `events` in a queue that is full, so all of it is sent at once.
    fn flood(&mut self, events: &[InputMessage]) {
        self.queue_opens();
        for event in events {
            self.route(event.clone()).unwrap();
        }
        while self.h.rt.typist.queue.len() < MAX_QUEUED_JOBS {
            self.route(UP).unwrap();
        }
        self.route(UP).unwrap();
    }
}

/// The ways from beside our window onto it: by hand, in two steps, and by name.
fn onto_it() -> [Vec<InputMessage>; 3] {
    let half = rel(HAND / 2.0, None);
    [vec![rel(HAND, None)], vec![half.clone(), half], vec![OVER]]
}

/// A left in report 4 is judged as any other press: right behind a move onto our window it is dropped,
/// with no window of ours there it lands.
#[test]
fn a_left_after_typing_keys_behind_a_move_onto_our_window_does_not_land_in_it() {
    for way in [Way::Driver, Way::Queued] {
        for moves in onto_it() {
            for ours in [true, false] {
                let what = format!("{way:?}, {moves:?}, ours {ours}");
                let mut v = Viewer::guest(ours);
                v.windows_10_typing();
                let mut burst = moves.clone();
                burst.extend([DOWN, UP]);
                v.burst(way, &burst);
                let (x, _) = v.h.cursor_at();
                assert!((2000..3000).contains(&x), "{what}: {x}");
                let gone: &[&str] = if ours { &[] } else { &["press"] };
                v.ends_typing(gone, &what);
                let by: &[u8] = if ours { &[] } else { &[4] };
                assert_eq!(v.lefts(), by, "{what}");
            }
        }
    }
}

/// The other way round: a press beside our window, and right behind it the move onto it, which could
/// overtake a press of the other report. It waits, so the press lands where it was judged; and it still
/// goes. Where nothing is kept from the session nothing waits.
#[test]
fn a_move_onto_our_window_does_not_overtake_the_left_before_it() {
    for way in [Way::Driver, Way::Queued] {
        for moves in onto_it() {
            let what = format!("{way:?}, {moves:?}");
            let play = |v: &mut Viewer| {
                v.windows_10_typing();
                let mut burst = vec![DOWN];
                burst.extend(moves.clone());
                burst.push(UP);
                v.burst(way, &burst);
                let (x, _) = v.h.cursor_at();
                assert!((2000..3000).contains(&x), "{what}: {x}");
                let w = v.h.world();
                let press = w.button_edges.iter().find(|e| e.2 == 1).unwrap().0;
                let line = w.device_timeline();
                let moved = line
                    .iter()
                    .find(|t| t.0 >= press && (t.1 == "r" || t.1 == "a1"));
                moved.unwrap().0 - press
            };
            let mut v = Viewer::guest(true);
            assert_eq!(play(&mut v), 8, "{what}: the settling time");
            v.ends_typing(&["press"], &what);
            assert_eq!(v.lefts(), [4], "{what}");

            let mut owner = Viewer::new(ViewerRole::Owner, true);
            assert_eq!(play(&mut owner), 0, "{what}: the owner");
        }
    }
    // A numbered one is not said to show before it goes.
    let mut v = Viewer::guest(true);
    v.windows_10_typing();
    let numbered = InputMessage::Rel {
        dx: 0.001,
        dy: 0.0,
        s: Some(7),
        x: None,
        y: None,
    };
    v.burst(Way::Driver, &[DOWN, numbered]);
    assert_eq!(v.h.world().queued_moves, [7], "once");
}

/// A queue sent at once can wait for nothing: a left behind a move goes nowhere, whoever's the window
/// is; nor does a move behind a left, nor what was pressed behind that move.
#[test]
fn a_left_after_typing_keys_in_a_queue_sent_at_once_lands_nowhere() {
    for moves in onto_it() {
        for ours in [true, false] {
            let what = format!("{moves:?}, ours {ours}");
            let mut v = Viewer::guest(ours);
            v.windows_10_typing();
            let mut burst = moves.clone();
            burst.extend([DOWN, UP]);
            v.flood(&burst);
            v.ends_typing(&[], &what);

            let mut v = Viewer::guest(ours);
            v.windows_10_typing();
            let mut burst = vec![DOWN];
            burst.extend(moves.clone());
            burst.extend([UP, DOWN, UP]);
            v.flood(&burst);
            v.ends_typing(&["press"], &format!("{what}, the press first"));
            assert_eq!(v.h.cursor_at(), (1000, 1000), "{what}: the move is dropped");
            assert_eq!(v.lefts(), [4], "{what}");
        }
    }
}

/// An activation click right behind a camera move: a motion not shown yet would carry it off its
/// pixel. It waits that out.
#[test]
fn an_activation_click_waits_for_the_last_move_to_show() {
    let mut v = Viewer::guest(true);
    let burst = v.start(Case::Hidden, Way::Driver, HAND);
    v.burst(Way::Driver, &burst);
    let sent = v.h.now;
    v.h.rt.kept_by(v.own.clone());
    let made = v.h.rt.activation_click(0, (1000, 700), (3600, 2400), sent);
    assert_eq!(made, Ok(()));
    let positioned =
        v.h.world()
            .last_at(|o| matches!(o, Out::Report(r) if r[2] == 4));
    let start = v.h.world().t0;
    let at = u64::try_from(sent.duration_since(start).as_millis()).unwrap();
    assert!(positioned.unwrap() >= at + 8, "{positioned:?} after {at}");
    v.ends(&["press"], "an activation");
}

/// The driver refuses a report or two while a text is held back: Shift, a key and a button still come
/// up; and what a dead device kept is let go of when it takes reports again.
#[test]
fn a_refused_neutral_report_leaves_nothing_down() {
    for refusals in 1..=4 {
        for drag in [false, true] {
            let what = format!("{refusals} refusals, drag {drag}");
            let mut v = Viewer::guest(false);
            v.send(text("ABC", Some(true)));
            v.h.at(5);
            if drag {
                v.h.rt.typist.queue.clear();
                v.send(DOWN);
                v.h.at(40);
                v.send(key("ShiftLeft", 1));
                v.queue_opens();
                v.send(key("KeyE", 1));
            }
            let shift = v.h.world().keyboard_reports().last().unwrap().1;
            assert_eq!(shift, 2, "{what}: Shift is down");
            v.h.world().foreground = OWN_WINDOW;
            if drag {
                // The deferred key-up goes first.
                v.h.world().failures.push_back(false);
            }
            v.h.world().failures.extend(vec![true; refusals]);
            v.h.run();
            if refusals > 2 {
                v.h.release_all();
                v.h.release_all();
            }
            v.nothing_held(&what);
        }
    }
}

/// A release nobody's press stands behind does nothing to our window either; one of a press that went
/// still arrives over it.
#[test]
fn a_bare_release_over_our_window_is_not_sent() {
    for way in WAYS {
        for b in [0, 2] {
            let (down, up) = (InputMessage::Down { b }, InputMessage::Up { b });
            let mut v = Viewer::guest(true);
            v.burst(way, &[OVER, up.clone(), down.clone(), up.clone()]);
            let released = |v: &Viewer| {
                let w = v.h.world();
                let ups = w.landed_on.iter().filter(|l| l.0 == "release");
                ups.map(|l| l.1).collect::<Vec<_>>()
            };
            assert!(released(&v).is_empty(), "{way:?}, button {b}");
            v.burst(way, &[BESIDE, down, OVER, up]);
            assert_eq!(released(&v), [OWN_WINDOW], "{way:?}, button {b}: a drag's");
            v.all_up("a drag");
        }
    }
}

/// Behind a typed line, keys that came 20 ms apart go in one step. What changes right after the first
/// of them is seen before the second: it does not go, and the first is let go.
#[test]
fn a_change_in_the_middle_of_one_step_stops_the_rest_of_it() {
    use super::fake::{Happens, World};
    let burst = |mut v: Viewer, happens: Happens, stops: bool, what: &str| {
        v.send(text("ab", Some(true)));
        for (n, code) in ["KeyQ", "KeyE", "KeyR"].into_iter().enumerate() {
            v.h.at(10 + 20 * n as u64);
            v.send(key(code, 1));
        }
        v.h.at(70);
        v.send(DOWN);
        // The line has one report to come; then the first key.
        v.h.world().then = Some((2, happens));
        v.h.at(100);
        let w = v.h.world();
        let downs: Vec<_> = w.key_downs().into_iter().skip(2).collect();
        let all = [(100, 0, 0x14), (100, 0, 0x08), (100, 0, 0x15)];
        assert_eq!(downs, all[..if stops { 1 } else { 3 }], "{what}");
        assert_eq!(w.landed.contains(&("press", OTHERS)), !stops, "{what}");
        assert_eq!(w.device_buttons, u8::from(!stops), "{what}");
        drop(w);
        assert!(!v.h.rt.typist.has_work(), "{what}");
        if stops {
            v.nothing_held(what);
        }
    };
    let guest = || Viewer::guest(false);
    burst(guest(), Box::new(|_| ()), false, "nothing changes");
    let blocked = |w: &mut World| w.target = Target::Blocked;
    burst(guest(), Box::new(blocked), true, "the desktop is blocked");
    let ours = |w: &mut World| w.foreground = OWN_WINDOW;
    burst(guest(), Box::new(ours), true, "our window comes forward");
    let fails = |w: &mut World| w.failures.push_back(true);
    burst(guest(), Box::new(fails), true, "a write fails");
    for drops in [false, true] {
        let v = Viewer::new(ViewerRole::Owner, true);
        v.h.world().foreground = OWN_WINDOW;
        let role = v.role.clone();
        let happens = move |w: &mut super::fake::World| {
            if drops {
                role.put(ViewerRole::Guest);
            } else {
                w.foreground = 0x10;
            }
        };
        burst(v, Box::new(happens), drops, "the role");
    }
    let v = Viewer::new(ViewerRole::Owner, true);
    let trust = v.trust.clone();
    let opens = move |_: &mut World| trust.open_question();
    burst(v, Box::new(opens), true, "the reset question");
}

/// The first press of an open device sends the opening neutrals, and the driver may take its time: what is
/// under the cursor by then is what counts. Our window comes there meanwhile: the press is dropped. Nothing
/// comes: it lands.
#[test]
fn the_first_press_is_judged_after_the_opening_neutrals() {
    for neutral in [1, 2] {
        for comes in [true, false] {
            let what = format!("neutral {neutral}, comes {comes}");
            let mut v = Viewer::guest(false);
            v.windows_10_typing();
            {
                let mut w = v.h.world();
                w.write_takes = std::time::Duration::from_millis(40);
                let over = move |w: &mut super::fake::World| {
                    if comes {
                        w.ours_at = vec![(0, 0, 3600, 2400)];
                    }
                };
                w.then_mouse = Some((neutral, Box::new(over)));
            }
            v.burst(Way::Driver, &[DOWN, UP]);
            let gone: &[&str] = if comes { &[] } else { &["press"] };
            v.ends_typing(gone, &what);
            assert_eq!(v.lefts().len(), gone.len(), "{what}");
        }
    }
}
