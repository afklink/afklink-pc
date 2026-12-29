//! Caps Lock and Num Lock set for the viewer's keys, and keys held across a switch.

use super::super::super::locks::{LATE_WITHIN, LOCK_SETTLE, THEIRS_FOR};
use super::super::super::waiting::Waiting;
use super::super::super::{put_locks_back_without_driver, type_without_driver, Own};
use super::*;

const CAPS: u8 = 0x39;
const NUM: u8 = 0x53;

fn presses(h: &Harness, lock: u8) -> usize {
    h.world().usages().iter().filter(|&&u| u == lock).count()
}

/// The PC's Caps Lock and Num Lock.
fn locks(h: &Harness) -> (bool, bool) {
    let w = h.world();
    (w.caps, w.num)
}

/// Shift held for one tap.
fn shifted(h: &mut Harness, code: &str, name: &str) {
    down(h, "ShiftLeft", "Shift");
    wait(h, 40);
    tap(h, code, name);
    up(h, "ShiftLeft");
    wait(h, 40);
}

/// The session begins with the PC's locks so.
fn starts_with(h: &mut Harness, caps: bool, num: bool) {
    end(h);
    {
        let mut w = h.world();
        (w.caps, w.num) = (caps, num);
    }
    let (follow, now) = (Arc::clone(&h.rt.typist.follow), h.now);
    lock(&follow).begin(h.rt.host.keyboard(), now);
}

/// The session's end as the backend has it, the driver still open.
fn finish(h: &mut Harness) {
    h.rt.release_all();
    let now = h.now;
    h.rt.put_locks_back(now);
    end(h);
}

#[test]
fn every_pair_of_caps_locks_types_the_viewers_case() {
    for pc in [false, true] {
        // The viewer's Caps Lock off, a capital first, as a password may begin.
        let mut h = on(US);
        starts_with(&mut h, pc, true);
        shifted(&mut h, "KeyP", "P");
        tap(&mut h, "KeyA", "a");
        tap(&mut h, "Digit1", "1");
        shifted(&mut h, "KeyS", "S");
        assert_eq!(typed(&h), "Pa1S", "off, the PC's {pc}");
        assert_eq!(presses(&h, CAPS), usize::from(pc));
        assert_eq!(totals(&h).caps_set, u32::from(pc));

        // On, a PC's keyboard: Shift makes a small letter.
        let mut h = on(US);
        starts_with(&mut h, pc, true);
        shifted(&mut h, "KeyP", "p");
        tap(&mut h, "KeyA", "A");
        tap(&mut h, "Digit1", "1");
        shifted(&mut h, "KeyS", "s");
        assert_eq!(typed(&h), "pA1s", "on, the PC's {pc}");
        assert_eq!(presses(&h, CAPS), usize::from(!pc));
        nothing_held(&h);
    }
}

#[test]
fn shift_under_a_macs_caps_lock_does_not_turn_it_there_and_back() {
    let mut h = on(US);
    for _ in 0..3 {
        tap(&mut h, "KeyA", "A");
        shifted(&mut h, "KeyS", "S");
    }
    assert_eq!(typed(&h), "AsAsAs", "Windows makes a small one with both");
    assert_eq!(presses(&h, CAPS), 1);
    assert_eq!(totals(&h).lock_left, 1);
    // Caps Lock off on the Mac.
    tap(&mut h, "KeyD", "d");
    shifted(&mut h, "KeyS", "S");
    assert_eq!(typed(&h), "AsAsAsdS");
    assert_eq!(presses(&h, CAPS), 2);
}

#[test]
fn russian_capitals_on_an_english_pc_need_both() {
    for refused in [false, true] {
        let mut h = on(US);
        h.world().request_refused = refused;
        for (code, name) in [("KeyS", "Ы"), ("KeyD", "В"), ("KeyA", "Ф")] {
            tap(&mut h, code, name);
            h.run();
        }
        assert_eq!(typed(&h), "ЫВФ", "refused: {refused}");
        assert_eq!(presses(&h, CAPS), 1);
        assert_eq!(
            (asked(&h), hotkeys(&h)),
            if refused { (0, 1) } else { (1, 0) }
        );
        nothing_held(&h);
    }
}

#[test]
fn a_keypad_digit_turns_num_lock_on_and_asks_for_no_layout() {
    for pc in [true, false] {
        let mut h = on(RU);
        starts_with(&mut h, false, pc);
        for (code, name) in [("Numpad7", "7"), ("NumpadDecimal", "."), ("Numpad1", "1")] {
            tap(&mut h, code, name);
        }
        assert_eq!(typed(&h), "71", "Num Lock on: {pc}");
        assert_eq!(presses(&h, NUM), usize::from(!pc));
        assert_eq!(totals(&h).num_set, u32::from(!pc));
        assert_eq!(asked(&h), 0);
        assert!(lock(&h.rt.typist.follow).counts().is_some());
    }
    // The navigation keys do not depend on it; with Shift Windows turns a digit into one anyway.
    let mut h = on(US);
    starts_with(&mut h, false, false);
    tap(&mut h, "ArrowUp", "ArrowUp");
    tap(&mut h, "NumpadAdd", "+");
    shifted(&mut h, "Numpad8", "8");
    assert_eq!(presses(&h, NUM), 0);
}

#[test]
fn an_unknown_state_is_never_pressed_for() {
    let mut h = on(RU);
    h.world().locks_unknown = true;
    starts_with(&mut h, true, false);
    tap(&mut h, "KeyP", "p");
    // It is on: a press would turn it off under a capital.
    tap(&mut h, "KeyA", "A");
    tap(&mut h, "Numpad7", "7");
    // The layout still follows, whatever the case.
    assert_eq!(typed(&h), "PA¤");
    assert_eq!((presses(&h, CAPS), presses(&h, NUM)), (0, 0));
    assert_eq!(asked(&h), 1);
    assert_eq!(totals(&h).lock_left, 1);
}

#[test]
fn our_press_is_believed_until_it_shows() {
    let mut h = on(US);
    h.world().lock_lag = Duration::from_millis(60);
    for (code, name) in [("KeyA", "A"), ("KeyS", "S"), ("KeyD", "D")] {
        down(&mut h, code, name);
        wait(&mut h, 5);
        up(&mut h, code);
    }
    h.run();
    wait(&mut h, 1_000);
    tap(&mut h, "KeyF", "f");
    assert_eq!((typed(&h).as_str(), presses(&h, CAPS)), ("ASDf", 2));
}

#[test]
fn a_window_that_does_not_take_the_press_is_not_pressed_for_again() {
    let mut h = on(US);
    h.world().caps_follows_key = false;
    for _ in 0..4 {
        tap(&mut h, "KeyA", "A");
        wait(&mut h, 300);
    }
    assert_eq!((typed(&h).as_str(), presses(&h, CAPS)), ("aaaa", 1));
    assert_eq!(totals(&h).lock_left, 1);
    // Another window may.
    h.world().foreground = OTHER;
    h.world().caps_follows_key = true;
    tick(&mut h);
    tap(&mut h, "KeyA", "A");
    assert_eq!((typed(&h).as_str(), presses(&h, CAPS)), ("aaaaA", 2));
}

#[test]
fn the_window_changing_in_between_keeps_the_state() {
    let mut h = on(US);
    tap(&mut h, "KeyA", "A");
    h.world().foreground = OTHER;
    // The layout of the new window is another too.
    h.world().focused = RU;
    tap(&mut h, "KeyS", "S");
    assert_eq!(typed(&h), "AS");
    assert_eq!((presses(&h, CAPS), asked(&h)), (1, 1));

    // Between the decision for a refusing window and the key: neither the key nor Caps Lock goes.
    let mut h = refusing(US);
    down(&mut h, "KeyS", "Ы");
    wait(&mut h, 15);
    h.world().foreground = OTHER;
    h.run();
    assert_eq!((typed(&h).as_str(), presses(&h, CAPS)), ("", 0));
    nothing_held(&h);
}

#[test]
fn a_held_key_goes_up_as_it_went_down() {
    let codes = |h: &Harness, vk: u8| -> Vec<bool> {
        let w = h.world();
        w.vks.iter().filter(|k| k.0 == vk).map(|k| k.1).collect()
    };
    // W is one virtual key on both: the letter gets its layout and case, W stays down through it.
    let mut h = on(US);
    down(&mut h, "KeyW", "w");
    wait(&mut h, 100);
    tap(&mut h, "KeyS", "Ы");
    let reports = h.world().keyboard_reports();
    assert!(reports.iter().all(|r| r.2.contains(&0x1A)), "{reports:?}");
    up(&mut h, "KeyW");
    h.run();
    assert_eq!((typed(&h).as_str(), presses(&h, CAPS)), ("wЫ", 1));
    assert_eq!(codes(&h, b'W'), [true, false]);
    nothing_held(&h);

    // Y is Z on the German one: not switched while it is down.
    let mut h = Harness::with(vec![us(), fake::de()], US);
    down(&mut h, "KeyY", "y");
    wait(&mut h, 100);
    tap(&mut h, "Minus", "ß");
    up(&mut h, "KeyY");
    h.run();
    assert_eq!(codes(&h, b'Y'), [true, false]);
    assert!(
        codes(&h, b'Z').is_empty(),
        "it would have gone up as another key"
    );
    assert_eq!((asked(&h), totals(&h).others_held), (0, 1));
    tap(&mut h, "Minus", "ß");
    assert_eq!((typed(&h).as_str(), asked(&h)), ("y-ß", 1));

    // The same for a key the other path holds.
    let mut h = Harness::with(vec![us(), fake::de()], US);
    h.world().sendinput_keys.push("KeyY".into());
    tap(&mut h, "Minus", "ß");
    assert_eq!(asked(&h), 0);
}

#[test]
fn a_person_at_the_pc_who_presses_caps_lock_wins() {
    let mut h = on(US);
    tap(&mut h, "KeyP", "p");
    wait(&mut h, 500);
    h.world().person_presses(LockKey::Caps);
    tap(&mut h, "KeyA", "a");
    wait(&mut h, 90_000);
    tap(&mut h, "KeyA", "a");
    assert_eq!((typed(&h).as_str(), presses(&h, CAPS)), ("pAA", 0));
    assert_eq!(totals(&h).lock_left, 1);
    // Gone for long enough.
    h.world().person_absent = THEIRS_FOR;
    tap(&mut h, "KeyA", "a");
    assert_eq!((typed(&h).as_str(), presses(&h, CAPS)), ("pAAa", 1));

    // Right after ours: theirs again.
    let mut h = on(US);
    tap(&mut h, "KeyP", "P");
    h.world().person_presses(LockKey::Caps);
    wait(&mut h, u64::try_from(LOCK_SETTLE.as_millis()).unwrap());
    tap(&mut h, "KeyA", "A");
    assert_eq!((typed(&h).as_str(), presses(&h, CAPS)), ("Pa", 1));
}

#[test]
fn the_viewers_own_caps_lock_key_is_not_undone_by_a_letter() {
    let panel = |h: &mut Harness| {
        h.key_from("CapsLock", true, Some(KeySource::Sheet))
            .unwrap();
        wait(h, 40);
        h.key_from("CapsLock", false, Some(KeySource::Sheet))
            .unwrap();
        wait(h, 40);
    };
    let mut h = on(US);
    panel(&mut h);
    tap(&mut h, "KeyA", "a");
    wait(&mut h, 1_000);
    tap(&mut h, "KeyS", "s");
    assert_eq!((typed(&h).as_str(), presses(&h, CAPS)), ("AS", 1));
    // It stays after the session, as it does today.
    finish(&mut h);
    assert!(h.world().caps);

    // Pressed again, the letters lead again.
    let mut h = on(US);
    panel(&mut h);
    panel(&mut h);
    tap(&mut h, "KeyA", "A");
    assert_eq!((typed(&h).as_str(), presses(&h, CAPS)), ("A", 3));
}

#[test]
fn the_locks_go_back_at_the_end_unless_a_person_was_there() {
    let switched = || {
        let mut h = on(US);
        starts_with(&mut h, false, false);
        tap(&mut h, "KeyA", "A");
        tap(&mut h, "Numpad7", "7");
        wait(&mut h, 5_000);
        assert!(h.world().caps && h.world().num);
        h
    };
    let mut h = switched();
    finish(&mut h);
    assert_eq!(locks(&h), (false, false));
    nothing_held(&h);
    let sent = h.world().log.len();
    finish(&mut h);
    let keys = h.world().log[sent..]
        .iter()
        .filter(|l| fake::is_keyboard(&l.1))
        .count();
    assert_eq!(keys, 0, "once");

    let mut h = switched();
    h.world().person_absent = Duration::from_millis(5_000);
    finish(&mut h);
    assert_eq!(locks(&h), (true, true), "a person since our change");

    let mut h = switched();
    h.world().foreground = OWN_WINDOW;
    finish(&mut h);
    assert_eq!(locks(&h), (true, true), "nothing into AFKLink's own window");

    let mut h = switched();
    // Not seen as a person, as while a key of ours is held.
    for _ in 0..2 {
        h.world().person_presses(LockKey::Caps);
        h.world().person_absent = Duration::MAX;
        wait(&mut h, 100);
    }
    finish(&mut h);
    assert_eq!(locks(&h), (true, false), "Caps Lock as they left it");

    // Turned there and back by us: nothing to do.
    let mut h = on(US);
    tap(&mut h, "KeyA", "A");
    tap(&mut h, "KeyA", "a");
    finish(&mut h);
    assert_eq!((locks(&h).0, presses(&h, CAPS)), (false, 2));

    // The next session starts afresh.
    starts_with(&mut h, false, true);
    assert_eq!(totals(&h), Marks::default());
}

/// A key's press or release, with what the viewer says of Shift.
fn k(code: &str, name: &str, down: bool, shift: bool, src: Option<KeySource>) -> InputMessage {
    InputMessage::Key {
        d: u8::from(down),
        code: code.into(),
        key: Some(name.into()),
        mods: Some(Mods {
            shift,
            ..Mods::default()
        }),
        src,
    }
}

fn caps_and_presses(h: &Harness) -> (String, usize) {
    (typed(h), presses(h, CAPS))
}

#[test]
fn a_shift_of_the_viewers_own_keys_does_not_touch_caps_lock() {
    for src in [KeySource::Sheet, KeySource::Cell] {
        let mut h = on(US);
        for _ in 0..2 {
            h.inject(k("ShiftLeft", "Shift", true, true, Some(src)))
                .unwrap();
            wait(&mut h, 40);
            // The browser knows of no Shift.
            h.inject(k("KeyW", "w", true, true, None)).unwrap();
            wait(&mut h, 40);
            h.inject(k("KeyW", "w", false, true, None)).unwrap();
            h.inject(k("ShiftLeft", "Shift", false, false, Some(src)))
                .unwrap();
            wait(&mut h, 40);
            h.inject(k("KeyD", "d", true, false, None)).unwrap();
            wait(&mut h, 40);
            h.inject(k("KeyD", "d", false, false, None)).unwrap();
            wait(&mut h, 40);
        }
        assert_eq!(caps_and_presses(&h), ("WdWd".into(), 0), "{src:?}");
        assert_eq!(totals(&h).lock_left, 0, "it is not Caps Lock's");
        // The keyboard's own Shift is judged again.
        tap(&mut h, "KeyA", "A");
        tap(&mut h, "Backspace", "Backspace");
        shifted(&mut h, "KeyP", "P");
        assert_eq!(caps_and_presses(&h), ("WdWdAP".into(), 2));
    }
}

#[test]
fn a_shift_the_pc_does_not_have_teaches_nothing() {
    let mut h = on(US);
    down(&mut h, "ShiftLeft", "Shift");
    h.release_all();
    h.inject(k("KeyA", "A", true, true, None)).unwrap();
    wait(&mut h, 40);
    up(&mut h, "KeyA");
    assert_eq!(caps_and_presses(&h), ("a".into(), 0));
    // Not learnt as a Caps Lock: the capital with Shift turns the PC's off.
    starts_with(&mut h, true, true);
    h.inject(k("KeyA", "A", true, true, None)).unwrap();
    wait(&mut h, 40);
    up(&mut h, "KeyA");
    shifted(&mut h, "KeyP", "P");
    assert_eq!(caps_and_presses(&h), ("aAP".into(), 1));
}

#[test]
fn a_password_begun_again_forgets_the_viewers_caps_lock() {
    type Between = fn(&mut Harness);
    let pause = u64::try_from(CAPS_KNOWN_FOR.as_millis()).unwrap();
    let again: [(&str, Between); 5] = [
        ("Backspace", |h| tap(h, "Backspace", "Backspace")),
        ("Tab from the sheet", |h| {
            h.key_from("Tab", true, Some(KeySource::Sheet)).unwrap();
            h.key_from("Tab", false, Some(KeySource::Sheet)).unwrap();
        }),
        ("a click", |h| {
            h.inject(InputMessage::Down { b: 0 }).unwrap();
            wait(h, 60);
            h.inject(InputMessage::Up { b: 0 }).unwrap();
        }),
        ("another window", |h| {
            h.world().foreground = OTHER;
            tick(h);
            h.world().foreground = WINDOW;
        }),
        ("Ctrl+A", |h| {
            down(h, "ControlLeft", "Control");
            wait(h, 40);
            tap(h, "KeyA", "a");
            up(h, "ControlLeft");
            wait(h, 40);
        }),
    ];
    let retyped = |between: &dyn Fn(&mut Harness)| {
        let mut h = on(US);
        for (code, name) in [("KeyP", "P"), ("KeyA", "A"), ("KeyS", "S")] {
            tap(&mut h, code, name);
        }
        between(&mut h);
        h.run();
        h.world().typed.clear();
        // Turned off meanwhile.
        shifted(&mut h, "KeyP", "P");
        tap(&mut h, "KeyA", "a");
        h.run();
        typed(&h)
    };
    for (what, between) in again {
        assert_eq!(retyped(&between), "Pa", "{what}");
    }
    assert_eq!(retyped(&|h| wait(h, pause)), "Pa", "a pause");
    assert_eq!(
        retyped(&|h| wait(h, pause - 500)),
        "pa",
        "known still: a Mac's Caps Lock with Shift"
    );
}

#[test]
fn two_presses_within_the_lag_are_both_ours() {
    let mut h = on(US);
    h.world().lock_lag = Duration::from_millis(60);
    down(&mut h, "KeyA", "A");
    for _ in 0..8 {
        wait(&mut h, 5);
    }
    up(&mut h, "KeyA");
    // The second one 40 ms after the first, looked at every 5 ms until both have shown.
    down(&mut h, "KeyS", "s");
    for _ in 0..60 {
        wait(&mut h, 5);
    }
    up(&mut h, "KeyS");
    tap(&mut h, "KeyD", "D");
    assert_eq!(caps_and_presses(&h), ("AsD".into(), 3));
    assert_eq!(totals(&h).lock_left, 0, "nobody else's change");
    wait(&mut h, 300);
    finish(&mut h);
    assert!(!h.world().caps, "and it goes back");
}

#[test]
fn a_press_shown_late_is_still_ours() {
    let late = |lag: Duration| {
        let mut h = on(US);
        h.world().lock_lag = lag;
        tap(&mut h, "KeyA", "A");
        for _ in 0..60 {
            wait(&mut h, 30);
        }
        h.world().lock_lag = Duration::ZERO;
        h
    };
    let mut h = late(Duration::from_millis(400));
    assert!(LOCK_SETTLE < Duration::from_millis(400));
    tap(&mut h, "KeyS", "s");
    assert_eq!(caps_and_presses(&h), ("As".into(), 2), "ours to change");
    let mut h = late(Duration::from_millis(400));
    finish(&mut h);
    assert!(!h.world().caps, "ours to put back");
    // Later than that it is taken for somebody's.
    let mut h = late(LATE_WITHIN + Duration::from_millis(200));
    finish(&mut h);
    assert!(h.world().caps);
}

#[test]
fn threads_that_read_it_at_different_times_make_nobodys_change() {
    let mut h = on(US);
    tap(&mut h, "KeyA", "A");
    // New, old, new, all within the settle time.
    for caps in [true, false, true] {
        h.world().caps = caps;
        wait(&mut h, 30);
    }
    wait(&mut h, 300);
    assert_eq!(totals(&h).lock_left, 0);
    finish(&mut h);
    assert!(!h.world().caps, "it goes back");
}

#[test]
fn an_unreadable_state_is_never_given_back_into() {
    // Right after our press, while it is remembered, and later.
    for ms in [0, 100, 5_000] {
        let mut h = on(US);
        starts_with(&mut h, false, false);
        down(&mut h, "KeyA", "A");
        tap(&mut h, "Numpad7", "7");
        wait(&mut h, ms);
        up(&mut h, "KeyA");
        let before = (presses(&h, CAPS), presses(&h, NUM));
        assert_eq!(before, (1, 1));
        h.world().locks_unknown = true;
        finish(&mut h);
        assert_eq!((presses(&h, CAPS), presses(&h, NUM)), before, "{ms} ms");
    }
}

#[test]
fn num_lock_is_not_turned_on_under_a_held_keypad_key() {
    for on_sendinput in [false, true] {
        let mut h = on(US);
        starts_with(&mut h, false, false);
        if on_sendinput {
            h.world().sendinput_keys.push("Numpad4".into());
        } else {
            h.key_from("Numpad4", true, Some(KeySource::Cell)).unwrap();
            wait(&mut h, 40);
        }
        tap(&mut h, "Numpad7", "7");
        assert_eq!(presses(&h, NUM), 0, "SendInput: {on_sendinput}");
        let t = totals(&h);
        assert_eq!((t.lock_left, t.not_switched), (1, 0));
        if on_sendinput {
            h.world().sendinput_keys.clear();
        } else {
            h.key_from("Numpad4", false, Some(KeySource::Cell)).unwrap();
            wait(&mut h, 40);
        }
        tap(&mut h, "Numpad7", "7");
        assert_eq!(presses(&h, NUM), 1, "let go");
    }
}

/// One event with no driver open.
fn without(h: &mut Harness, own: &Own, event: &InputMessage) {
    send_without(h, own, event).unwrap();
    wait(h, 310);
}

fn send_without(h: &mut Harness, own: &Own, event: &InputMessage) -> anyhow::Result<()> {
    let follow = Arc::clone(&h.rt.typist.follow);
    let (sendinput, now) = (fake::FakeSendInput::of(h), h.now);
    let mut desk = fake::FakeDesk::of(h);
    let kb = h.rt.host.keyboard();
    type_without_driver(
        &follow,
        &Waiting::default(),
        kb,
        &sendinput,
        &mut desk,
        own,
        event,
        now,
    )
}

#[test]
fn without_the_driver_the_locks_are_the_same_and_go_back() {
    let press = |h: &mut Harness, code: &str, name: &str| {
        without(h, &Own::default(), &event(code, Some(name), true));
    };
    let mut h = on(US);
    starts_with(&mut h, false, false);
    for (code, name) in [("KeyS", "Ы"), ("Numpad7", "7"), ("KeyD", "В")] {
        press(&mut h, code, name);
    }
    assert_eq!(typed(&h), "Ы7В");
    let t = totals(&h);
    assert_eq!((t.caps_set, t.num_set), (1, 1));
    let back = |h: &mut Harness| {
        let follow = Arc::clone(&h.rt.typist.follow);
        let (sendinput, now) = (fake::FakeSendInput::of(h), h.now);
        put_locks_back_without_driver(&follow, h.rt.host.keyboard(), &sendinput, now);
        locks(h)
    };
    assert_eq!(back(&mut h), (false, false));
    // The viewer's own Caps Lock stays.
    let mut h = on(US);
    press(&mut h, "CapsLock", "CapsLock");
    press(&mut h, "KeyD", "d");
    assert_eq!(typed(&h), "D");
    assert_eq!(back(&mut h), (true, true));
    // A click forgets the viewer's Caps Lock here too.
    let mut h = on(US);
    press(&mut h, "KeyA", "A");
    without(&mut h, &Own::default(), &InputMessage::Down { b: 0 });
    h.world().sendinput_mods = LSHIFT;
    press(&mut h, "KeyP", "P");
    assert_eq!(typed(&h), "AP");
}

/// Caps Lock's press fails on its way and turned nothing round: the end, right after it, does not turn
/// the person's round either.
#[test]
fn a_lock_whose_press_failed_is_not_put_back() {
    for reports in [1, 2] {
        // The driver refuses the first report of it, or the first and the neutral one after it.
        let mut h = on(US);
        starts_with(&mut h, false, true);
        h.world().failures = [true, reports == 2].into();
        let _ = h.inject(event("KeyP", Some("P"), true));
        finish(&mut h);
        assert_eq!(locks(&h), (false, true), "with the driver, {reports}");
    }

    // The viewer's own press of it.
    let mut h = on(US);
    starts_with(&mut h, false, true);
    h.world().failures = [true].into();
    let _ = h.key_from("CapsLock", true, Some(KeySource::Cell));
    // Their keyboard's letters turn it, as if it had never been.
    wait(&mut h, 300);
    tap(&mut h, "KeyP", "P");
    assert!(typed(&h).ends_with('P'), "{}", typed(&h));

    // With none.
    let mut h = on(US);
    starts_with(&mut h, false, true);
    h.world().sendinput_fails = true;
    let follow = Arc::clone(&h.rt.typist.follow);
    let (sendinput, now) = (fake::FakeSendInput::of(&h), h.now);
    let mut desk = fake::FakeDesk::of(&h);
    let press = event("KeyP", Some("P"), true);
    let own = Own::default();
    let waiting = Waiting::default();
    let kb = h.rt.host.keyboard();
    type_without_driver(
        &follow, &waiting, kb, &sendinput, &mut desk, &own, &press, now,
    )
    .unwrap_err();
    h.world().sendinput_fails = false;
    put_locks_back_without_driver(&follow, h.rt.host.keyboard(), &sendinput, now);
    assert_eq!(locks(&h), (false, true), "without it");
}

/// Windows refused Caps Lock's press by `SendInput`: it is not taken for a key held down, and the next
/// letter has its case.
#[test]
fn a_refused_lock_is_not_taken_for_held() {
    for driver_open in [true, false] {
        let mut h = on(US);
        starts_with(&mut h, false, true);
        // With the driver open, a target it may not be used at.
        h.world().target = Target::Unknown;
        let press = |h: &mut Harness, down: bool| {
            let key = event("KeyP", Some("P"), down);
            match driver_open {
                true => drop(h.inject(key)),
                false => drop(send_without(h, &Own::default(), &key)),
            }
        };
        h.world().sendinput_fails = true;
        press(&mut h, true);
        press(&mut h, false);
        assert_eq!(locks(&h), (false, true), "refused");
        let held = h.world().sendinput_down.clone();
        assert!(held.is_empty(), "driver open {driver_open}: {held:?}");
        h.world().sendinput_fails = false;
        press(&mut h, true);
        assert_eq!(locks(&h), (true, true), "driver open {driver_open}");
        assert!(typed(&h).ends_with('P'), "{}", typed(&h));
    }
}

/// Keeps every press from landing.
struct Nowhere;

impl afklink_core::traits::OwnWindows for Nowhere {
    fn applies(&self) -> bool {
        true
    }

    fn may_land(
        &self,
        event: &InputMessage,
        _: &mut dyn afklink_core::traits::LandingWindows,
    ) -> bool {
        !matches!(event, InputMessage::Key { d: 1, .. })
    }
}

#[test]
fn a_key_that_may_not_land_takes_its_lock_with_it() {
    let own = Own {
        guard: Some(Arc::new(Nowhere)),
        game: None,
    };
    for driver in [true, false] {
        for (code, name) in [("KeyA", "A"), ("Numpad7", "7"), ("CapsLock", "CapsLock")] {
            let mut h = on(US);
            starts_with(&mut h, false, false);
            if driver {
                h.rt.kept_by(own.clone());
                tap(&mut h, code, name);
                h.rt.kept_by(Own::default());
            } else {
                without(&mut h, &own, &event(code, Some(name), true));
            }
            assert_eq!(locks(&h), (false, false), "{code}");
            assert_eq!(presses(&h, CAPS) + presses(&h, NUM), 0);
            let t = totals(&h);
            assert_eq!((t.caps_set, t.num_set), (0, 0), "nor is it booked");
            // A viewer's Caps Lock that did not go has chosen nothing.
            tap(&mut h, "KeyS", "S");
            assert_eq!(typed(&h), "S", "{code}, driver {driver}");
        }
    }
}

/// What the log and the report say of `keys` typed in one window, each key's time marked: nothing
/// between the marks, and the lines after them.
fn said(prepare: fn(&mut Harness), keys: &[(&str, &str)]) -> (String, Option<LayoutFollowCounts>) {
    let mut counts = None;
    let log = logged(|| {
        let mut h = on(US);
        prepare(&mut h);
        for (code, name) in keys {
            tracing::info!("mark");
            tap(&mut h, code, name);
            wait(&mut h, 150);
        }
        tracing::info!("mark");
        h.world().foreground = OTHER;
        tick(&mut h);
        counts = lock(&h.rt.typist.follow).counts();
        finish(&mut h);
    });
    let lines: Vec<&str> = log.lines().collect();
    let last = lines.iter().rposition(|l| l.ends_with("mark")).unwrap();
    let first = lines.iter().position(|l| l.ends_with("mark")).unwrap();
    let said = |l: &&&str| !l.ends_with("mark") && !l.contains("HID target allowed");
    let within: Vec<&&str> = lines[first..last].iter().filter(said).collect();
    assert!(within.is_empty(), "said while typing: {within:?}");
    (lines[last + 1..].join("\n"), counts)
}

#[test]
fn the_log_tells_no_key_of_the_locks() {
    let prepare = |h: &mut Harness| starts_with(h, false, false);
    let (a, one) = said(
        prepare,
        &[
            ("KeyA", "A"),
            ("KeyD", "D"),
            ("Numpad7", "7"),
            ("KeyF", "f"),
        ],
    );
    let (b, two) = said(
        prepare,
        &[
            ("Numpad1", "1"),
            ("KeyP", "P"),
            ("KeyA", "A"),
            ("KeyD", "d"),
        ],
    );
    assert_eq!((&a, one), (&b, two), "the same whichever keys they were");
    assert!(
        a.contains("caps_set: true") && a.contains("num_set: 1"),
        "{a}"
    );
    for leak in ["KeyA", "Numpad", "CapsLock", "NumLock", "usage", "scan"] {
        assert!(!a.contains(leak), "{leak} in the log:\n{a}");
    }
}

#[test]
fn the_log_and_the_report_tell_no_length() {
    let panel_caps = |h: &mut Harness| {
        for down in [true, false] {
            h.key_from("CapsLock", down, Some(KeySource::Sheet))
                .unwrap();
            wait(h, 40);
        }
    };
    type Case = (
        &'static str,
        fn(&mut Harness),
        [(&'static str, &'static str); 2],
    );
    let cases: [Case; 8] = [
        ("a lock left", panel_caps, [("KeyA", "a"), ("KeyS", "s")]),
        (
            "a PIN with Num Lock unknown",
            |h| h.world().locks_unknown = true,
            [("Numpad1", "1"), ("Numpad2", "2")],
        ),
        ("no layout", |_| {}, [("KeyA", "ß"), ("KeyS", "ß")]),
        ("switches", |_| {}, [("KeyA", "ф"), ("KeyS", "s")]),
        (
            "switches by the hotkey",
            |h| h.world().request_refused = true,
            [("KeyA", "ф"), ("KeyS", "s")],
        ),
        (
            "no hotkey",
            |h| {
                h.world().request_refused = true;
                h.world().hotkey = LanguageHotkey::Off;
            },
            [("KeyA", "ф"), ("KeyS", "ы")],
        ),
        (
            "a hotkey that does nothing",
            |h| {
                h.world().takes_request = false;
                h.world().hotkey_works = false;
            },
            [("KeyA", "ф"), ("KeyS", "ы")],
        ),
        ("Caps Lock", |_| {}, [("KeyA", "A"), ("KeyS", "s")]),
    ];
    for (what, prepare, pair) in cases {
        let short = said(prepare, &pair.repeat(3));
        let long = said(prepare, &pair.repeat(5));
        assert_eq!(short, long, "{what}");
        assert!(short.1.is_some(), "{what}: typed");
        assert!(short.0.contains("seen="), "{what}:\n{}", short.0);
    }
}
