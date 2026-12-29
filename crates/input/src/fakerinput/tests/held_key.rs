//! The left button while a typing key is held, or just after one: Windows 10 drops it when it comes in
//! the relative report, so there it goes in the absolute one, which names no place then. The fake
//! Windows drops it as the real one does ([`fake::World::drops_left`]), keeps the buttons of the two
//! reports apart, and stops the test when a button is down in both.

use super::*;
use fake::{Harness, Out};

/// The protocol's buttons.
const LEFT: u8 = 0;
const MIDDLE: u8 = 1;
const RIGHT: u8 = 2;

fn harness() -> Harness {
    let mut h = Harness::new();
    h.windows_10();
    h
}

/// With the planner and a cursor to see.
fn planned() -> Harness {
    let mut h = harness();
    h.plan_moves(144);
    h
}

/// The left button's changes Windows took: `(ms, report id, down)`.
fn lefts(h: &Harness) -> Vec<(u64, u8, bool)> {
    let w = h.world();
    let left = w.button_edges.iter().filter(|e| e.2 == 1);
    left.map(|e| (e.0, e.1, e.3)).collect()
}

fn click(h: &mut Harness, at: u64) {
    h.at(at);
    h.button(LEFT, true).unwrap();
    h.button(LEFT, false).unwrap();
    h.at(at + 40);
}

/// The buttons the device has down in report 3 and in report 4.
fn on_device(h: &Harness) -> (u8, u8) {
    let w = h.world();
    (w.device_buttons, w.absolute_buttons)
}

/// An earlier run left them down.
fn leave_down(h: &Harness, buttons: (u8, u8)) {
    let mut w = h.world();
    (w.device_buttons, w.absolute_buttons) = buttons;
    w.windows_buttons = buttons.0 | buttons.1;
}

/// Nothing is down: not in the router's books, not in either report, not in Windows.
fn all_up(h: &Harness, what: &str) {
    assert_eq!(h.rt.state.mouse.buttons(), 0, "{what}: the books");
    assert_eq!(on_device(h), (0, 0), "{what}: the device");
    let w = h.world();
    assert_eq!(w.buttons_in_the_end(), 0, "{what}: Windows");
}

fn hand(dx: f64) -> InputMessage {
    InputMessage::Rel {
        dx,
        dy: 0.0,
        s: None,
        x: None,
        y: None,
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

/// The fake Windows drops what the real one was seen to: the left button in report 3 with a typing key
/// held or let up less than 750 ms ago, whatever other buttons do; not with F5, an arrow or Shift, nor
/// with a key by `SendInput`, nor the right or the middle button; and a press it dropped never shows.
#[test]
fn the_fake_windows_drops_what_windows_10_does() {
    let old = |code: Option<&str>, b: u8, first: Option<u8>| {
        let mut h = Harness::new();
        h.world().drops_left = true;
        if let Some(b) = first {
            h.button(b, true).unwrap();
        }
        if let Some(code) = code {
            h.key(code, true).unwrap();
        }
        h.at(100);
        h.button(b, true).unwrap();
        h.at(2_000);
        h.button(b, false).unwrap();
        let bit = button_bit(b).unwrap();
        let w = h.world();
        let taken = w.button_edges.iter().filter(|e| e.2 == bit).count();
        assert!(taken == 0 || taken == 2);
        taken == 2
    };
    for code in ["Digit1", "KeyW"] {
        assert!(!old(Some(code), LEFT, None), "{code}");
        assert!(!old(Some(code), LEFT, Some(RIGHT)), "{code}, right held");
        assert!(!old(Some(code), LEFT, Some(MIDDLE)), "{code}, middle held");
        assert!(old(Some(code), RIGHT, None), "{code}: the right button");
        assert!(old(Some(code), MIDDLE, None), "{code}: the middle button");
    }
    for code in [
        None,
        Some("F5"),
        Some("ArrowUp"),
        Some("ShiftLeft"),
        Some("ControlLeft"),
    ] {
        assert!(old(code, LEFT, None), "{code:?}");
    }
    for (after, taken) in [(742, false), (835, true)] {
        let mut h = Harness::new();
        h.world().drops_left = true;
        h.key("Digit1", true).unwrap();
        h.at(30);
        h.key("Digit1", false).unwrap();
        h.at(30 + after);
        h.button(LEFT, true).unwrap();
        assert_eq!(!lefts(&h).is_empty(), taken, "{after} ms after");
    }
}

/// With a typing key held every click arrives, once, in report 4, which moves nothing; the first mouse
/// report of an open device has one neutral before it, later ones do not.
#[test]
fn a_click_with_a_typing_key_held_goes_in_the_absolute_report() {
    let mut h = planned();
    h.key("Digit1", true).unwrap();
    click(&mut h, 100);
    click(&mut h, 200);
    assert_eq!(
        mouse_line(&h),
        line(&[
            (100, "B0"),
            (100, "B1"),
            (130, "B0"),
            (200, "B1"),
            (230, "B0")
        ])
    );
    assert_eq!(
        lefts(&h),
        [
            (100, 4, true),
            (130, 4, false),
            (200, 4, true),
            (230, 4, false)
        ]
    );
    assert_eq!(
        reports_with_id(&h, 4)[1][..10],
        [0x40, 7, 4, 1, 0xff, 0xff, 0xff, 0xff, 0, 0]
    );
    assert_eq!(h.cursor_at(), (1000, 1000), "the cursor stays");
    assert_eq!(h.world().lefts_dropped, 0);
    assert_eq!(
        h.world().hid_buttons,
        [
            (1, Some((1, true))),
            (0, Some((1, false))),
            (1, Some((1, true))),
            (0, Some((1, false)))
        ],
        "the planner hears of one button, whichever report has it"
    );
    all_up(&h, "two clicks");
}

/// Which keys count, and for how long: under a second after the last of them came up, by the reports
/// the driver took. Another key's reports do not make it longer, and letting everything up does not
/// end it.
#[test]
fn the_absolute_report_is_for_typing_keys_and_a_second_after_them() {
    for (code, counts) in [
        ("Digit1", true),
        ("KeyW", true),
        ("Space", true),
        ("Enter", true),
        ("Numpad5", true),
        ("IntlBackslash", true),
        ("F5", false),
        ("CapsLock", false),
        ("ArrowUp", false),
        ("Delete", false),
        ("ShiftLeft", false),
        ("ControlLeft", false),
        ("AudioVolumeUp", false),
    ] {
        let mut h = harness();
        h.key(code, true).unwrap();
        click(&mut h, 100);
        let by = if counts { 4 } else { 3 };
        assert_eq!(lefts(&h), [(100, by, true), (130, by, false)], "{code}");
        assert_eq!(h.world().lefts_dropped, 0, "{code}");
    }
    for (after, by) in [(0, 4), (742, 4), (999, 4), (1000, 3)] {
        let mut h = harness();
        h.key("Digit1", true).unwrap();
        h.at(50);
        h.key("Digit1", false).unwrap();
        // Not a typing key's: these reports change nothing of it.
        h.key("ArrowUp", true).unwrap();
        h.at(50 + after);
        h.key("ArrowUp", true).unwrap();
        h.button(LEFT, true).unwrap();
        assert_eq!(lefts(&h), [(50 + after, by, true)], "{after} ms after");
    }
    let mut h = harness();
    h.key("Digit1", true).unwrap();
    h.at(50);
    h.release_all();
    h.at(300);
    h.button(LEFT, true).unwrap();
    assert_eq!(lefts(&h), [(300, 4, true)], "after `ra`");
    // One of two let up: the other is still down.
    let mut h = harness();
    h.key("KeyW", true).unwrap();
    h.key("KeyA", true).unwrap();
    h.at(50);
    h.key("KeyA", false).unwrap();
    h.at(3_000);
    h.button(LEFT, true).unwrap();
    assert_eq!(lefts(&h), [(3_000, 4, true)], "one still held");
}

/// Text the agent types counts; a key by `SendInput` (the seventh) does not.
#[test]
fn typed_text_counts_and_a_key_by_sendinput_does_not() {
    let mut h = harness();
    h.game_text("ab");
    let done = h.run();
    click(&mut h, done + 300);
    assert_eq!(lefts(&h)[0], (done + 300, 4, true));
    assert_eq!(h.world().lefts_dropped, 0);

    let mut h = harness();
    for code in ["F1", "F2", "F3", "F4", "F5", "F6", "KeyW"] {
        h.key(code, true).unwrap();
    }
    assert_eq!(h.world().count(|o| matches!(o, Out::SendInput(_))), 1);
    click(&mut h, 100);
    assert_eq!(lefts(&h), [(100, 3, true), (130, 3, false)]);
}

/// A keyboard report the driver refused may have gone through: its key counts as down, and one it was
/// to let up as still down.
#[test]
fn a_refused_keyboard_report_leaves_its_key_down() {
    let mut state = State::new(FakeDriver::default());
    state.left_dropped_after_typing = true;
    state.driver.failures.push_back(true);
    assert!(state.key(Key::Usage(0x1e), true).is_err());
    state.button(0, true).unwrap();
    assert_eq!(state.driver.reports.last().unwrap()[2..4], [4, 1]);

    let mut state = State::new(FakeDriver::default());
    let later = Instant::now() + LEFT_DROPPED_WITHIN * 2;
    state.key(Key::Usage(0x1e), true).unwrap();
    state.driver.failures.push_back(true);
    assert!(state.key(Key::Usage(0x1e), false).is_err());
    assert!(state.typing.lately(later), "still down");
    state.release().unwrap();
    assert!(state.typing.lately(Instant::now()) && !state.typing.lately(later));
}

/// Where Windows drops nothing, or no typing key was held, every report is what it always was, but for the
/// two opening neutrals where the rule is on.
#[test]
fn elsewhere_every_report_is_what_it_was() {
    let session = |rule: bool, code: &str| {
        let mut h = Harness::new();
        h.rt.state.left_dropped_after_typing = rule;
        h.plan_moves(144);
        h.key(code, true).unwrap();
        for n in 0..5 {
            let at = 100 * (n + 1);
            h.at(at);
            h.inject(m_at((1200, 700))).unwrap();
            h.button(LEFT, true).unwrap();
            h.at(at + 20);
            h.inject(m_at((1300, 700))).unwrap();
            h.inject(rel_toward(8.0, None)).unwrap();
            h.inject(wheel()).unwrap();
            h.button(LEFT, false).unwrap();
            h.at(at + 60);
        }
        h.release_all();
        all_up(&h, code);
        let log = std::mem::take(&mut h.world().log);
        log
    };
    let off = session(false, "KeyW");
    let mouse_only = |log: &[(Duration, Out)]| -> Vec<(Duration, Out)> {
        let keys = |o: &Out| matches!(o, Out::Report(r) if r[2] == 1);
        log.iter().filter(|l| !keys(&l.1)).cloned().collect()
    };
    for (_, out) in &off {
        if let Out::Report(r) = out {
            assert!(r[2] != 4 || r[3] == 0, "no button in report 4: {r:?}");
        }
    }
    let mut other = mouse_only(&session(true, "F5"));
    let opening = [other.remove(0).1, other.remove(0).1];
    let neutrals = [mouse(0, 0, 0, 0, 0), absolute_mouse(0, NOWHERE, NOWHERE)];
    assert_eq!(opening, neutrals.map(Out::Report));
    assert_eq!(mouse_only(&off), other, "no typing key");
    assert_ne!(mouse_only(&off), mouse_only(&session(true, "KeyW")));
}

/// Builds before Windows 11 drop it; a later one, or one that cannot be read, is taken not to.
#[test]
fn the_rule_is_for_builds_before_windows_11() {
    for (build, drops) in [
        (Some(17_763), true),
        (Some(19_044), true),
        (Some(21_999), true),
        (Some(22_000), false),
        (Some(26_100), false),
        (None, false),
    ] {
        assert_eq!(drops_left_after_typing(build), drops, "{build:?}");
    }
}

/// The report is chosen at the press and holds the button to its end: a key going down or up
/// meanwhile, a repeat of the press or the second running out change nothing.
#[test]
fn a_held_left_stays_with_the_report_that_pressed_it() {
    let mut h = harness();
    h.button(LEFT, true).unwrap();
    h.at(100);
    h.key("KeyW", true).unwrap();
    h.button(LEFT, true).unwrap();
    h.at(200);
    h.button(LEFT, false).unwrap();
    assert_eq!(lefts(&h), [(0, 3, true), (200, 3, false)]);
    assert_eq!(reports_with_id(&h, 4).len(), 1, "the opening neutral");

    h.at(300);
    h.button(LEFT, true).unwrap();
    h.at(400);
    h.key("KeyW", false).unwrap();
    h.at(3_000);
    h.button(LEFT, true).unwrap();
    h.at(3_100);
    h.button(LEFT, false).unwrap();
    assert_eq!(lefts(&h)[2..], [(300, 4, true), (3_100, 4, false)]);
    click(&mut h, 3_200);
    assert_eq!(lefts(&h)[4..], [(3_200, 3, true), (3_230, 3, false)]);
    all_up(&h, "the end");
}

/// While report 4 has the left button, moves and wheel turns in report 3 leave it out, and each
/// absolute move has it: the drag goes on till its own release.
#[test]
fn a_drag_keeps_the_left_in_the_absolute_report_alone() {
    let mut h = planned();
    h.key("Digit1", true).unwrap();
    h.at(16);
    h.inject(m_at((1000, 800))).unwrap();
    h.button(LEFT, true).unwrap();
    h.at(60);
    for n in 1..=10 {
        h.at(60 + 16 * n);
        h.inject(m_at((1000 + 20 * n as i32, 800))).unwrap();
        h.inject(rel_toward(6.0, None)).unwrap();
        h.inject(wheel()).unwrap();
    }
    h.at(240);
    h.inject(m_at((1500, 900))).unwrap();
    h.button(LEFT, false).unwrap();
    h.run();
    assert_eq!(h.cursor_at(), (1500, 900));
    assert_eq!(lefts(&h), [(18, 4, true), (242, 4, false)]);
    assert!(reports_with_id(&h, 3).iter().all(|r| r[3] == 0));
    let held: Vec<_> = reports_with_id(&h, 4).iter().map(|r| r[3]).collect();
    let mut expected = vec![0, 0];
    expected.extend([1; 12]);
    expected.push(0);
    assert_eq!(
        held, expected,
        "the neutral, the m, the press and the drag, the release"
    );
    all_up(&h, "a drag");
}

/// A press whose move, the planner's own point move, comes back from another place: it has the left too.
#[test]
fn a_point_move_keeps_the_left_down() {
    let mut state = State::new(FakeDriver::default());
    state.left_dropped_after_typing = true;
    state.key(Key::Usage(0x1a), true).unwrap();
    state.button(0, true).unwrap();
    state.absolute(10, 10, 1000, 1000).unwrap();
    assert_eq!(state.driver.reports.last().unwrap()[2..4], [4, 1]);
    state.button(2, true).unwrap();
    state.position(10, 10, 1000, 1000).unwrap();
    assert_eq!(state.driver.reports.last().unwrap()[2..4], [4, 1]);
    state.movement(5, 5).unwrap();
    assert_eq!(state.driver.reports.last().unwrap()[2..4], [3, 2]);
    state.button(0, false).unwrap();
    state.absolute(10, 10, 1000, 1000).unwrap();
    assert_eq!(state.driver.reports.last().unwrap()[2..4], [4, 0]);
    assert!(state.holds_button(2));
}

/// Run on both buttons with the hand turning: every order of going down and up, each button once in
/// its own report, in the order it was sent.
#[test]
fn both_buttons_go_down_and_up_in_every_order() {
    for down in [[LEFT, RIGHT], [RIGHT, LEFT]] {
        for up in [[LEFT, RIGHT], [RIGHT, LEFT]] {
            let mut h = harness();
            h.key("KeyW", true).unwrap();
            let mut at = 100;
            let mut expected = Vec::new();
            for (buttons, goes) in [(down, true), (up, false)] {
                for b in buttons {
                    h.at(at);
                    h.inject(hand(0.01)).unwrap();
                    h.button(b, goes).unwrap();
                    let id = if b == LEFT { 4 } else { 3 };
                    expected.push((at, id, button_bit(b).unwrap(), goes));
                    h.inject(hand(0.01)).unwrap();
                    h.inject(wheel()).unwrap();
                    at += 50;
                }
            }
            h.at(at);
            assert_eq!(h.world().button_edges, expected, "{down:?}, {up:?}");
            all_up(&h, "both buttons");
        }
    }
}

/// Both buttons go down, and later up, with no time between. The reports go in the order the hand made,
/// each button in its own; Windows sees each button go down once and up once, whichever mouse is late. Of
/// the two buttons it may see the later first: nothing orders the two mice, and nothing waits for it.
#[test]
fn both_buttons_at_once_go_in_order_and_neither_is_lost_when_a_mouse_is_late() {
    const LATE: u64 = 3;
    let none = Duration::ZERO;
    let late = Duration::from_millis(LATE);
    for down in [[LEFT, RIGHT], [RIGHT, LEFT]] {
        for up in [[LEFT, RIGHT], [RIGHT, LEFT]] {
            for lag in [[none, none], [late, none], [none, late]] {
                let what = format!("{down:?}, {up:?}, {lag:?}");
                let mut h = harness();
                h.key("KeyW", true).unwrap();
                h.at(50);
                h.inject(hand(0.01)).unwrap();
                h.world().late = lag;
                let mut sent = Vec::new();
                for (buttons, goes, at) in [(down, true, 100), (up, false, 200)] {
                    h.at(at);
                    for b in buttons {
                        h.button(b, goes).unwrap();
                        let id = if b == LEFT { 4 } else { 3 };
                        sent.push((at, id, button_bit(b).unwrap(), goes));
                    }
                }
                h.at(300);
                let mut before = [0; 2];
                let mut submitted = Vec::new();
                for (at, out) in &h.world().log {
                    let Out::Report(r) = out else { continue };
                    if !matches!(r[2], 3 | 4) {
                        continue;
                    }
                    let was = std::mem::replace(&mut before[usize::from(r[2] == 4)], r[3]);
                    if was != r[3] {
                        submitted.push((fake::ms(*at), r[2], was ^ r[3], r[3] > was));
                    }
                }
                assert_eq!(submitted, sent, "{what}: as sent");
                let mut seen = sent;
                for edge in &mut seen {
                    edge.0 += fake::ms(lag[usize::from(edge.1 == 4)]);
                }
                seen.sort_by_key(|edge| edge.0);
                assert_eq!(h.world().button_edges, seen, "{what}: as Windows took them");
                all_up(&h, &what);
            }
        }
    }
}

/// A left in report 4 right behind an exact move of report 3 could overtake it: it waits out the
/// settling time at the head of the queue, what comes after it behind it, its release too. Behind a
/// move of the camera, long after a move, or in report 3 it does not wait.
#[test]
fn the_left_in_report_4_waits_for_the_relative_move_before_it() {
    let mut h = planned();
    h.key("KeyW", true).unwrap();
    h.at(100);
    h.inject(rel_toward(30.0, None)).unwrap();
    h.at(103);
    h.button(LEFT, true).unwrap();
    assert!(h.rt.typist.has_work(), "it waits, not on this thread");
    h.inject(rel_toward(30.0, None)).unwrap();
    h.at(200);
    assert_eq!(
        mouse_line(&h),
        line(&[(100, "B0"), (100, "r"), (108, "B1"), (108, "r")])
    );
    assert_eq!(h.world().press_positions, [(1030, 1000)]);
    h.inject(rel_toward(30.0, None)).unwrap();
    h.button(LEFT, false).unwrap();
    h.at(300);
    assert_eq!(mouse_line(&h)[4..], line(&[(200, "r"), (208, "B0")]));
    let w = h.world();
    assert_eq!(w.landed_on.last().unwrap().0, "release");
    assert!(w.order_waits.is_empty(), "nothing of it by the second");
    drop(w);
    h.at(320);
    h.button(LEFT, true).unwrap();
    assert!(!h.rt.typist.has_work(), "long after the move");

    // The camera's.
    let mut h = planned();
    h.key("KeyW", true).unwrap();
    h.at(98);
    h.inject(rel_toward(30.0, None)).unwrap();
    h.at(101);
    h.world().cursor.as_mut().unwrap().sim.showing = false;
    h.inject(hand(0.01)).unwrap();
    h.button(LEFT, true).unwrap();
    assert!(!h.rt.typist.has_work(), "the camera and a click");
    assert_eq!(lefts(&h), [(101, 4, true)]);

    // Report 3's, and the right button.
    for (code, b) in [("F5", LEFT), ("KeyW", RIGHT)] {
        let mut h = planned();
        h.key(code, true).unwrap();
        h.at(100);
        h.inject(rel_toward(30.0, None)).unwrap();
        h.button(b, true).unwrap();
        assert!(!h.rt.typist.has_work(), "{code}: one mouse, in order");
    }
}

/// `ra` while the left waits for the move: it never goes.
#[test]
fn ra_drops_a_left_that_waits_for_the_move() {
    let mut h = planned();
    h.key("KeyW", true).unwrap();
    h.at(100);
    h.inject(rel_toward(30.0, None)).unwrap();
    h.button(LEFT, true).unwrap();
    h.release_all();
    h.at(200);
    assert!(lefts(&h).is_empty());
    all_up(&h, "`ra`");
}

/// An activation click right after a typed key goes the same way, down and up.
#[test]
fn an_activation_click_after_a_typing_key_goes_in_the_absolute_report() {
    let mut h = planned();
    h.key("KeyW", true).unwrap();
    h.at(50);
    h.key("KeyW", false).unwrap();
    h.at(300);
    let now = h.now;
    let made = h.rt.activation_click(0, (2600, 400), (3600, 2400), now);
    assert_eq!(made, Ok(()));
    assert_eq!(
        mouse_line(&h),
        line(&[(300, "B0"), (300, "a"), (302, "B1"), (302, "B0")])
    );
    assert_eq!(h.world().press_positions, [(2600, 400)]);
    all_up(&h, "an activation");
}

/// A left the device would not let go in report 3: an activation click right after a typing key has it
/// let go first, and does not press it in report 4 while it may be down in the other.
#[test]
fn an_activation_click_lets_go_what_a_failed_release_left() {
    let mut h = planned();
    h.at(100);
    h.button(LEFT, true).unwrap();
    h.key("KeyW", true).unwrap();
    h.key("KeyW", false).unwrap();
    h.run();
    h.world().failures.extend([true; 3]);
    // Nor does `SendInput`'s up arrive.
    h.world().sendinput_ups_lost = true;
    h.release_all();
    assert_eq!(h.world().device_buttons, 1);
    let now = h.now;
    let made = h.rt.activation_click(0, (2600, 400), (3600, 2400), now);
    assert_eq!(made, Ok(()));
    let taken: Vec<_> = lefts(&h).iter().map(|e| (e.1, e.2)).collect();
    assert_eq!(taken, [(3, true), (3, false), (4, true), (4, false)]);
    all_up(&h, "an activation");
}

/// A button alone in report 4 is no motion: nothing waits for the cursor behind it.
#[test]
fn a_button_in_the_absolute_report_is_no_motion() {
    let mut state = State::new(FakeDriver::default());
    state.left_dropped_after_typing = true;
    state.key(Key::Usage(0x1e), true).unwrap();
    state.button(0, true).unwrap();
    state.button(0, false).unwrap();
    assert_eq!(state.motion.settled_at(), None);
    assert!(state.driver.reports.iter().any(|r| r[2] == 4));
    assert!(!is_motion(&absolute_mouse(1, NOWHERE, NOWHERE)));
    assert!(is_motion(&absolute_mouse(1, 0, 0)));
}

/// The left held in report 4 and the right in report 3, let go every way there is: nothing stays down.
#[test]
fn everything_that_lets_go_lets_both_reports_go() {
    type Way = fn(&mut Harness);
    let ways: [(&str, Way); 5] = [
        ("ra", |h| h.release_all()),
        ("the session's end", |h| h.rt.release_device()),
        ("a blocked desktop", |h| {
            h.world().target = Target::Blocked;
            h.at(300);
            h.inject(hand(0.01)).unwrap();
        }),
        ("a failed write", |h| {
            h.world().failures.push_back(true);
            assert!(h.inject(hand(0.01)).is_err());
            h.inject(hand(0.01)).unwrap();
        }),
        ("the queue is dropped", |h| h.rt.drop_and_release("a test")),
    ];
    for (what, way) in ways {
        let mut h = harness();
        h.key("KeyW", true).unwrap();
        h.at(100);
        h.button(RIGHT, true).unwrap();
        h.button(LEFT, true).unwrap();
        way(&mut h);
        all_up(&h, what);
        let taken = lefts(&h);
        assert_eq!(taken.len(), 2, "{what}: one press and one release");
        // And the next click is one click.
        h.world().target = Target::Allowed;
        click(&mut h, 600);
        assert_eq!(lefts(&h).len(), 4, "{what}");
        assert_eq!(h.world().lefts_dropped, 0, "{what}");
    }
}

/// The neutral reports of the two mice are two: each is tried though the other was refused, one that
/// went is not sent again, and input goes on only once both have.
#[test]
fn each_mouse_is_let_go_by_its_own_neutral_report() {
    for lost in [3, 4] {
        let mut state = State::new(FakeDriver::default());
        state.left_dropped_after_typing = true;
        state.key(Key::Usage(0x1a), true).unwrap();
        state.button(2, true).unwrap();
        state.button(0, true).unwrap();
        state.key(Key::Usage(0x1a), false).unwrap();
        let before = state.driver.reports.len();
        state.driver.failures.extend([lost == 3, lost == 4]);
        state.failed = true;
        assert!(state.release().is_err());
        let ids = |state: &State<FakeDriver>| -> Vec<u8> {
            let sent = &state.driver.reports[before..];
            sent.iter().map(|r| r[2]).collect()
        };
        assert_eq!(ids(&state), [3, 4], "{lost}: both are tried");
        assert!(state.failed, "{lost}");
        let left_down = if lost == 3 { 2 } else { 1 };
        assert_eq!(state.mouse.buttons(), left_down, "{lost}: what may be down");
        let now = Instant::now();
        assert_eq!(state.just_let_up(0, now), lost == 3);
        assert_eq!(state.just_let_up(2, now), lost == 4);
        state.release().unwrap();
        assert_eq!(ids(&state), [3, 4, lost], "only the refused one again");
        assert!(!state.failed);
        assert_eq!(state.mouse.buttons(), 0);
        state.release().unwrap();
        assert_eq!(ids(&state).len(), 3, "nothing left to let go");
    }
}

/// A press or a release refused by the driver, gone through or not: the recovery lets the left up
/// before anything else goes, and never presses it again.
#[test]
fn a_refused_left_is_let_up_and_not_sent_again() {
    for lands in [false, true] {
        for press in [false, true] {
            let what = format!("lands {lands}, press {press}");
            let mut h = harness();
            h.key("KeyW", true).unwrap();
            click(&mut h, 50);
            h.world().refused_lands = lands;
            h.at(100);
            if press {
                h.world().failures.push_back(true);
                assert!(h.button(LEFT, true).is_err(), "{what}");
                assert!(h.rt.state.holds_button(LEFT), "{what}: it may be down");
            } else {
                h.button(LEFT, true).unwrap();
                h.at(150);
                h.world().failures.push_back(true);
                assert!(h.button(LEFT, false).is_err(), "{what}");
            }
            h.at(200);
            h.inject(hand(0.01)).unwrap();
            all_up(&h, &what);
            assert!(!h.rt.state.failed && !h.rt.broken, "{what}");
            let presses = lefts(&h).iter().filter(|e| e.2).count();
            assert_eq!(presses, 1 + usize::from(lands || !press), "{what}");
        }
    }
}

/// An earlier run left its left button down in either report: whatever the first mouse report of an open
/// device is, one neutral of each goes before it and lets that button up, and none later. A key alone sends
/// none; where the rule is off there is none at all.
#[test]
fn the_first_mouse_report_lets_go_what_an_earlier_run_left() {
    let firsts: [(&str, InputMessage); 5] = [
        ("a hand's move", hand(0.01)),
        ("an exact move", rel_toward(20.0, None)),
        ("an m", m_at((1200, 700))),
        ("the wheel", wheel()),
        ("the right button", InputMessage::Down { b: RIGHT }),
    ];
    for (what, first) in firsts {
        for (rule, stale) in [(true, (0, 1)), (true, (1, 0)), (false, (0, 1))] {
            let mut h = planned();
            h.rt.state.left_dropped_after_typing = rule;
            leave_down(&h, stale);
            h.key("F5", true).unwrap();
            assert_eq!(on_device(&h), stale, "{what}: not by a key");
            h.at(100);
            h.inject(first.clone()).unwrap();
            h.at(200);
            h.inject(hand(0.01)).unwrap();
            let line = mouse_line(&h);
            let neutrals = line.iter().filter(|l| l.1 == "B0").count();
            assert_eq!(neutrals, usize::from(rule), "{what}: {line:?}");
            if rule {
                assert_eq!(line[0], (100, "B0".to_owned()), "{what}");
                assert_eq!(on_device(&h).0 & 1, 0, "{what}");
                assert_eq!(on_device(&h).1, 0, "{what}");
                // And the next press in report 3 is one alone.
                click(&mut h, 300);
                h.release_all();
                all_up(&h, what);
            }
        }
    }
}

/// The left an earlier run left down in report 3: a press with a typing key held, the first thing an open
/// device does, is alone in its report, and lets go of everything.
#[test]
fn a_left_an_earlier_run_left_in_report_3_does_not_meet_the_one_in_report_4() {
    let mut h = harness();
    leave_down(&h, (1, 0));
    h.key("KeyW", true).unwrap();
    click(&mut h, 100);
    assert_eq!(
        lefts(&h),
        [(100, 3, false), (100, 4, true), (130, 4, false)]
    );
    all_up(&h, "a click");
}

/// An opening neutral is refused, either of the two: the move behind them does not go, the recovery asks
/// again, and the next one does.
#[test]
fn a_refused_opening_neutral_holds_the_first_move_back() {
    for refused in [3, 4] {
        let mut h = harness();
        leave_down(&h, (2, 1));
        h.at(100);
        h.world().failures.extend([refused == 3, refused == 4]);
        assert!(h.inject(hand(0.01)).is_err());
        let moves = |h: &Harness| {
            h.world()
                .mouse_reports()
                .iter()
                .filter(|r| r.2 != 0)
                .count()
        };
        assert_eq!(moves(&h), 0, "{refused}");
        h.at(200);
        h.world().failures.clear();
        h.inject(hand(0.01)).unwrap();
        assert_eq!(moves(&h), 1, "{refused}");
        for id in [3, 4] {
            let sent = reports_with_id(&h, id);
            let neutral = sent.iter().filter(|r| r[3..9] != [0; 6] || id == 3);
            assert_eq!(neutral.count(), if id == 3 { 2 } else { 1 }, "{refused}");
        }
        all_up(&h, "after it");
    }
}

/// The neutral before the first press is refused: no press goes after it. A device that refuses it for
/// good is found unusable, as by any other report, and the clicks go by `SendInput`.
#[test]
fn a_refused_first_neutral_presses_nothing() {
    let mut h = harness();
    h.key("KeyW", true).unwrap();
    h.at(100);
    h.world().failures.push_back(true);
    assert!(h.button(LEFT, true).is_err());
    assert!(!h.rt.state.holds_button(LEFT));
    h.button(LEFT, false).unwrap();
    assert!(lefts(&h).is_empty());
    click(&mut h, 200);
    assert_eq!(lefts(&h), [(200, 4, true), (230, 4, false)]);
    all_up(&h, "a click after it");

    let mut h = harness();
    h.key("KeyW", true).unwrap();
    h.at(100);
    h.world().failures.extend([true; 10]);
    assert!(h.button(LEFT, true).is_err());
    h.button(LEFT, false).unwrap();
    h.at(200);
    h.button(LEFT, true).unwrap();
    assert!(h.rt.broken);
    let by_sendinput = |o: &Out| matches!(o, Out::SendInput(InputMessage::Down { b: 0 }));
    assert_eq!(h.world().count(by_sendinput), 1);
}

/// The opening neutrals take their time, and Windows gives the input to another desktop meanwhile (a
/// prompt for rights, the lock screen): the press behind them does not go there by the driver.
#[test]
fn the_desktop_is_looked_at_again_after_the_opening_neutrals() {
    for neutral in [1, 2] {
        let mut h = harness();
        h.key("KeyW", true).unwrap();
        h.at(100);
        h.world().then_mouse = Some((neutral, Box::new(|w| w.target = Target::Blocked)));
        h.button(LEFT, true).unwrap();
        assert!(lefts(&h).is_empty(), "{neutral}");
        let by_sendinput = |o: &Out| matches!(o, Out::SendInput(InputMessage::Down { b: 0 }));
        assert_eq!(h.world().count(by_sendinput), 1, "{neutral}");
    }
}

/// The device refuses to let a mouse's buttons go, three times over: `SendInput` lets up those and no
/// other, and that mouse's own neutral is still owed.
#[test]
fn what_the_device_will_not_let_go_comes_up_by_sendinput() {
    for refused in [3, 4] {
        let mut h = harness();
        h.key("F5", true).unwrap();
        h.key("KeyW", true).unwrap();
        h.at(100);
        h.button(RIGHT, true).unwrap();
        h.button(LEFT, true).unwrap();
        // The keyboard and the other mouse go, this one does not.
        h.world().failures.extend(match refused {
            3 => [false, true, false, true, true],
            _ => [false, false, true, true, true],
        });
        h.release_all();
        let w = h.world();
        assert_eq!(w.buttons_in_the_end(), 0, "{refused}: Windows has none");
        let kept = if refused == 3 { (2, 0) } else { (0, 1) };
        assert_eq!((w.device_buttons, w.absolute_buttons), kept);
        let other = if refused == 3 { 1 } else { 2 };
        let edges = w.button_edges.iter().filter(|e| e.2 == other);
        assert_eq!(edges.count(), 2, "{refused}: the other by its own neutral");
        let by_sendinput = |o: &Out| matches!(o, Out::SendInput(InputMessage::Up { .. }));
        assert_eq!(w.count(by_sendinput), 1, "{refused}");
        drop(w);
        let held = h.rt.state.mouse.buttons();
        assert_eq!(held, 0, "{refused}: nothing for a release to go for");
        h.release_all();
        all_up(&h, "in the end");
    }
}

/// The button watch presses a left once more for a release the game missed, but not one that went in
/// report 4, nor one that would go there now, a typing key pressed since: that would be a new click.
#[test]
fn the_button_watch_does_not_press_again_a_left_of_the_absolute_report() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Typing {
        No,
        Before,
        Since,
    }
    const GAME: usize = 0x10;
    let play = |typing: Typing| {
        let mut h = harness();
        let mut game = fake::FakeGame::right_button();
        game.bit = 1;
        h.world().game = Some(game);
        h.rt.confine_to(QueueGate::Game(GAME));
        let mut at = 0;
        for n in 0..5 {
            if n == 4 {
                if typing == Typing::Before {
                    h.key("Digit1", true).unwrap();
                    h.at(at + 40);
                    h.key("Digit1", false).unwrap();
                    at += 50;
                    h.at(at);
                }
                h.world().game.as_mut().unwrap().lose_releases = 1;
            }
            h.button(LEFT, true).unwrap();
            h.at(at + 100);
            h.button(LEFT, false).unwrap();
            if n == 4 && typing == Typing::Since {
                h.at(at + 120);
                h.key("Digit1", true).unwrap();
                h.at(at + 160);
                h.key("Digit1", false).unwrap();
            }
            at += 400;
            h.at(at);
        }
        h.at(at + 2_000);
        let by = lefts(&h).iter().rev().find(|e| e.2).unwrap().1;
        assert_eq!(by, if typing == Typing::Before { 4 } else { 3 });
        let presses = lefts(&h).iter().filter(|e| e.2).count();
        let tally = h.rt.watch.tally();
        let again = typing == Typing::No;
        assert_eq!(tally.missed_releases, 1, "{typing:?}");
        assert_eq!(presses, 5 + usize::from(again), "{typing:?}");
        assert_eq!(tally.not_resent, u32::from(!again), "{typing:?}");
    };
    play(Typing::No);
    for typing in [Typing::Before, Typing::Since] {
        let log = logged(tracing::Level::TRACE, || play(typing));
        let why = log.lines().find(|l| l.contains("not re-sent")).unwrap();
        assert!(why.contains("this press is not one to send again"), "{why}");
        for tells in ["report", "typing", "absolute", "Digit1"] {
            assert!(!why.contains(tells), "{tells}: {why}");
        }
    }
}

/// The log has the counts, and no line at any level tells one report from the other or names a key: with
/// a relative move right before each click, of a session nothing is kept from and of a guest's, all lines
/// are the same whether a typing key is held or F5.
#[test]
fn the_log_counts_the_lefts_and_says_nothing_of_the_key() {
    use afklink_core::game_access::{RoleCell, ViewerRole};
    let clicks = |code: &'static str, guest: bool| {
        // The key's own lines are not of a click.
        let mut h = planned();
        h.key(code, true).unwrap();
        h.at(60);
        if guest {
            let role = std::sync::Arc::new(RoleCell::fixed_key(ViewerRole::Guest, false));
            let guard =
                afklink_core::test_support::for_process(fake::OURS, role, Default::default());
            h.rt.kept_by(Own {
                guard: Some(guard),
                game: None,
            });
        }
        logged(tracing::Level::TRACE, || {
            for at in [100, 200] {
                h.at(at);
                h.inject(rel_toward(30.0, None)).unwrap();
                h.button(LEFT, true).unwrap();
                h.button(LEFT, false).unwrap();
                h.at(at + 60);
            }
            // Held, the move right behind the press.
            h.at(300);
            h.button(LEFT, true).unwrap();
            h.inject(rel_toward(30.0, None)).unwrap();
            h.at(400);
            h.inject(rel_toward(30.0, None)).unwrap();
            h.button(LEFT, false).unwrap();
            h.at(500);
        })
    };
    for guest in [false, true] {
        let (typing, other) = (clicks("KeyW", guest), clicks("F5", guest));
        assert!(typing.contains("deferred"), "{typing}");
        let lines = |log: &str| log.lines().map(str::to_owned).collect::<Vec<_>>();
        assert_eq!(lines(&typing), lines(&other), "guest {guest}");
    }
    // A numbered move behind the left that waits: not a line of either's wait.
    let numbered = logged(tracing::Level::TRACE, || {
        let mut h = planned();
        h.key("KeyW", true).unwrap();
        h.at(100);
        h.inject(rel_toward(30.0, None)).unwrap();
        h.button(LEFT, true).unwrap();
        let mut behind = rel_toward(30.0, None);
        if let InputMessage::Rel { s, .. } = &mut behind {
            *s = Some(7);
        }
        h.inject(behind).unwrap();
        assert_eq!(h.world().queued_moves, [7]);
        h.at(200);
    });
    assert!(!numbered.contains("waits"), "{numbered}");

    let account = logged(tracing::Level::DEBUG, || {
        let mut h = harness();
        click(&mut h, 0);
        h.key("Digit1", true).unwrap();
        click(&mut h, 100);
        click(&mut h, 200);
        h.rt.state.lefts.say("the device closes");
    });
    let line = account.lines().last().unwrap();
    assert!(
        line.contains("relative=1") && line.contains("absolute=2"),
        "{account}"
    );
    assert!(!account.contains("Digit1"), "{account}");
}

/// Anything at all, thousands of times over: buttons, keys, moves of every kind, wheels, `ra` and
/// refused writes that went through or did not. The fake itself stops at a left down in both reports;
/// here: Windows never drops one, and once everything is let go nothing is down.
#[test]
fn whatever_comes_no_left_is_dropped_and_nothing_stays_down() {
    let mut seed = 0x2545_f491_4f6c_dd1d_u64;
    let mut next = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let mut absolute = 0;
    for round in 0..150 {
        let mut h = planned();
        let mut at = 0;
        for _ in 0..80 {
            at += next(40);
            h.at(at);
            h.world().refused_lands = next(2) == 0;
            if next(15) == 0 {
                h.world().failures.push_back(true);
            }
            // A refusal is the test's own: what matters is what is down after it.
            let _ = match next(12) {
                0 | 1 => h.button(LEFT, true),
                2 | 3 => h.button(LEFT, false),
                4 => h.button(RIGHT, next(2) == 0),
                5 => h.key("KeyW", next(2) == 0),
                6 => h.key("F5", next(2) == 0),
                7 => h.inject(m_at((500 + next(500) as i32, 700))),
                8 => h.inject(rel_toward(20.0, None)),
                9 => h.inject(wheel()),
                10 => {
                    let showing = next(2) == 0;
                    h.world().cursor.as_mut().unwrap().sim.showing = showing;
                    h.inject(hand(0.01))
                }
                _ => {
                    if next(4) == 0 {
                        h.release_all();
                    }
                    Ok(())
                }
            };
            assert_eq!(h.world().lefts_dropped, 0, "round {round}");
        }
        h.world().failures.clear();
        h.run();
        h.release_all();
        all_up(&h, &format!("round {round}"));
        absolute += lefts(&h).iter().filter(|e| e.1 == 4 && e.2).count();
    }
    assert!(absolute > 100, "both ways were taken: {absolute}");
}
