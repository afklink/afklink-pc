//! The wait for a language in the router's queue: the least time a key is held, the steps the queue is
//! worked in, and the pauses behind what may bring another window forward.

use super::*;

const MS: fn(u64) -> Duration = Duration::from_millis;

fn awaits(h: &Harness) -> bool {
    let t = &h.rt.typist;
    assert_eq!(t.awaiting, t.for_language.is_some());
    assert!(!t.awaiting || t.following.is_some());
    t.awaiting
}

/// The keys and modifiers of the reports, with their times.
fn reports(h: &Harness) -> Vec<(u64, u8, Vec<u8>)> {
    h.world().keyboard_reports()
}

const G: u8 = 0x0A;
const S: u8 = 0x16;

/// G is let go 5 ms after its press, while S waits: it is held its least time, S waits on, once.
#[test]
fn a_short_release_ahead_of_the_waiting_key_is_held_its_time() {
    for comes in [true, false] {
        let (mut h, languages) = owner(RU);
        down(&mut h, "KeyG", "п");
        down(&mut h, "KeyS", "і");
        let place = h.rt.typist.for_language;
        assert!(awaits(&h));
        wait(&mut h, 5);
        up(&mut h, "KeyG");
        wait(&mut h, 20);
        assert_eq!(reports(&h), [(0, 0, vec![G])], "25 ms: not yet");
        assert!(awaits(&h) && h.rt.typist.for_language == place);
        wait(&mut h, 15);
        assert_eq!(reports(&h), [(0, 0, vec![G]), (30, 0, vec![])]);
        assert!(awaits(&h) && h.rt.typist.for_language == place);
        if comes {
            arrives(&h, &languages);
        }
        h.run();
        let went = reports(&h);
        assert_eq!(went.len(), 3, "{went:?}");
        assert_eq!(went[2].2, [S]);
        if comes {
            assert!(languages.next().is_none(), "one wait");
            assert_eq!(typed(&h), "пі");
        } else {
            assert_eq!(went[2].0, LIMIT, "neither early nor waited for anew");
            assert_eq!(typed(&h), "пы");
        }
        assert_eq!(
            h.rt.typist
                .lag_max_ms
                .load(std::sync::atomic::Ordering::Relaxed),
            0
        );
        assert!(!awaits(&h));
    }
}

/// Two keys are let go while S waits, and a write takes a whole slice: the lock is free between them,
/// the wait not over. Whatever happens then is met by the next step.
#[test]
fn what_happens_between_two_slices_of_a_wait_is_met_by_the_next() {
    type Happens = fn(&mut Harness, &Languages);
    let arrival: Happens = |h, languages| {
        arrives(h, languages);
    };
    let time: Happens = |h, _| h.now += MS(LIMIT);
    let input: Happens = |h, languages| {
        down(h, "KeyA", "ф");
        arrives(h, languages);
    };
    let field: Happens = |h, languages| {
        h.world().focus_window = 2;
        arrives(h, languages);
    };
    let window: Happens = |h, languages| {
        h.world().foreground = OTHER;
        arrives(h, languages);
    };
    let blocked: Happens = |h, languages| {
        h.world().target = Target::Blocked;
        arrives(h, languages);
    };
    let let_go: Happens = |h, languages| {
        h.release_all();
        arrives(h, languages);
    };
    for (what, happens, goes) in [
        ("the language comes", arrival, "прі"),
        ("the time is up", time, "пры"),
        ("a key comes", input, "пріф"),
        ("another field", field, "пр"),
        ("another window", window, "пр"),
        ("the desktop is blocked", blocked, "пр"),
        ("everything is let go", let_go, "пр"),
    ] {
        let (mut h, languages) = owner(RU);
        down(&mut h, "KeyG", "п");
        down(&mut h, "KeyH", "р");
        wait(&mut h, 60);
        down(&mut h, "KeyS", "і");
        up(&mut h, "KeyG");
        up(&mut h, "KeyH");
        h.world().write_takes = MS(5);
        let next = h.rt.step(h.now);
        assert_eq!(next, Some(h.world().now), "{what}: more is due now");
        assert_eq!(h.rt.state.held.keys.len(), 1, "{what}: H is down yet");
        assert!(awaits(&h), "{what}");
        happens(&mut h, &languages);
        h.run();
        assert_eq!(typed(&h), goes, "{what}");
        assert!(!awaits(&h) && h.rt.typist.following.is_none(), "{what}");
        assert!(!h.rt.typist.has_work(), "{what}");
        if goes == "пр" {
            nothing_held(&h);
        }
        // Nothing of that wait is left for the next key.
        h.world().target = Target::Allowed;
        h.release_all();
        let before = typed(&h);
        down(&mut h, "KeyG", "п");
        assert_eq!(typed(&h), before + "п", "{what}");
    }
}

/// The wait begins when the key's turn comes, after what the slice wrote before it.
#[test]
fn the_time_of_a_wait_counts_from_the_keys_own_turn() {
    let (mut h, _languages) = owner(RU);
    down(&mut h, "KeyG", "п");
    up(&mut h, "KeyG");
    down(&mut h, "KeyS", "і");
    h.at(29);
    h.world().write_takes = MS(4);
    h.run();
    let went = reports(&h);
    // G comes up at 34, its write done; S goes at the end of its own wait, 4 ms more for its write.
    assert_eq!((went[1].0, went[2].0), (34, 34 + LIMIT + 4), "{went:?}");
}

/// Behind a typed line a button let go during the wait may bring another window forward: the key waits
/// for both, the longer one. The language's own hotkey neither waits for that pause nor starts one.
#[test]
fn a_key_waits_for_its_language_and_for_the_window() {
    for (button, hotkey) in [(true, false), (true, true), (false, true)] {
        let (mut h, languages) = owner(RU);
        if button {
            h.button(0, true).unwrap();
            wait(&mut h, 60);
        }
        let begun = h.now;
        h.game_text("ф");
        down(&mut h, "KeyS", "і");
        wait(&mut h, 60);
        assert!(awaits(&h), "the line is typed");
        // From now on, or a key with a button held would not have waited.
        h.world().request_refused = hotkey;
        let released = 60 + if button { 60 } else { 0 };
        if button {
            h.button(0, false).unwrap();
        }
        arrives(&h, &languages);
        h.run();
        assert!(typed(&h).ends_with('і'), "{}", typed(&h));
        let went = reports(&h);
        let s = went.last().unwrap().0;
        assert_eq!(hotkeys(&h) > 0, hotkey);
        let chord = went.iter().rev().find(|r| r.1 != 0).map(|r| r.0);
        if button {
            assert_eq!(s, released + 150, "{went:?}");
            assert!(chord.is_none_or(|at| at < released + 100), "{went:?}");
        } else {
            assert!(s - chord.unwrap() < 30, "{went:?}");
            assert!(h.now - begun < MS(150));
        }
    }
}

/// Its language there, the key still waits for the window a click brings: a key let go meanwhile goes up at
/// once, or it would repeat.
#[test]
fn a_release_goes_ahead_of_a_key_that_has_its_language_and_waits_for_the_window() {
    let (mut h, languages) = owner(RU);
    h.button(0, true).unwrap();
    down(&mut h, "KeyG", "п");
    wait(&mut h, 60);
    h.game_text("ф");
    down(&mut h, "KeyS", "і");
    h.at(300);
    assert!(awaits(&h));
    h.button(0, false).unwrap();
    arrives(&h, &languages);
    h.at(340);
    assert!(!h.rt.typist.awaiting && h.rt.typist.for_language.is_some());
    up(&mut h, "KeyG");
    h.at(340);
    assert_eq!(reports(&h).last(), Some(&(340, 0, vec![])));
    h.run();
    assert_eq!(reports(&h).last(), Some(&(450, 0, vec![S])));
}

/// A viewer something is kept from: its keys under Mouse Keys wait for the cursor.
struct Kept;

impl afklink_core::traits::OwnWindows for Kept {
    fn applies(&self) -> bool {
        true
    }

    fn may_land(&self, _: &InputMessage, _: &mut dyn afklink_core::traits::LandingWindows) -> bool {
        true
    }
}

/// The language there, the key waits some milliseconds more, for the cursor: it is for its field still.
#[test]
fn a_key_that_waits_for_the_cursor_after_its_language_keeps_its_field() {
    for leaves in [false, true] {
        let (mut h, languages) = owner(RU);
        h.plan_moves(144);
        h.world().mouse_keys = true;
        h.rt.kept_by(Own {
            guard: Some(Arc::new(Kept)),
            game: None,
        });
        down(&mut h, "KeyS", "і");
        assert!(awaits(&h));
        arrives(&h, &languages);
        // The pointer moves all the while.
        while h.rt.typist.awaiting {
            h.inject(InputMessage::Move { x: 0.4, y: 0.4 }).unwrap();
            wait(&mut h, 1);
        }
        assert!(h.rt.typist.has_work(), "for the cursor");
        assert_eq!(typed(&h), "");
        if leaves {
            h.world().focus_window = 2;
        }
        h.run();
        assert_eq!(typed(&h), if leaves { "" } else { "і" });
        assert!(h.rt.typist.for_language.is_none());
        if leaves {
            nothing_held(&h);
        }
    }
}

/// The viewer sends Ctrl's press again before every key press and button. On the PC it is nothing.
#[test]
fn a_modifiers_press_sent_again_changes_nothing() {
    // Held all along: a letter with it is a shortcut and waits for no language.
    let (mut h, languages) = owner(RU);
    let ctrl = |h: &mut Harness| down(h, "ControlLeft", "Control");
    ctrl(&mut h);
    down(&mut h, "KeyG", "п");
    wait(&mut h, 5);
    ctrl(&mut h);
    down(&mut h, "KeyS", "і");
    up(&mut h, "KeyG");
    up(&mut h, "KeyS");
    up(&mut h, "ControlLeft");
    h.run();
    assert!(languages.next().is_none());
    let mut went = reports(&h);
    went.dedup_by(|b, a| (a.1, &a.2) == (b.1, &b.2));
    let order: Vec<_> = went.into_iter().map(|r| (r.1, r.2)).collect();
    let c = 0x01;
    let both = vec![G, S];
    let expected = [
        (c, vec![]),
        (c, vec![G]),
        (c, both),
        (c, vec![S]),
        (c, vec![]),
        (0, vec![]),
    ];
    assert_eq!(order, expected);

    // Pressed behind a letter that waits, and again behind that.
    let (mut h, languages) = owner(RU);
    down(&mut h, "KeyG", "п");
    down(&mut h, "KeyS", "і");
    ctrl(&mut h);
    down(&mut h, "KeyA", "a");
    ctrl(&mut h);
    down(&mut h, "KeyQ", "q");
    up(&mut h, "KeyG");
    wait(&mut h, 40);
    assert_eq!(reports(&h), [(0, 0, vec![G]), (30, 0, vec![])]);
    assert!(awaits(&h));
    arrives(&h, &languages);
    h.run();
    assert!(languages.next().is_none());
    let mut went = reports(&h);
    went.dedup_by(|b, a| (a.1, &a.2) == (b.1, &b.2));
    let order: Vec<_> = went.into_iter().skip(2).map(|r| (r.1, r.2.len())).collect();
    assert_eq!(order, [(0, 1), (c, 1), (c, 2), (c, 3)]);
}

/// Nor does it begin the pause behind a language chord again.
#[test]
fn a_modifiers_press_sent_again_does_not_begin_a_pause_anew() {
    let (mut h, _languages) = owner(RU);
    h.world().write_takes = MS(4);
    down(&mut h, "Enter", "Enter");
    up(&mut h, "Enter");
    down(&mut h, "ControlLeft", "Control");
    down(&mut h, "ShiftLeft", "Shift");
    for _ in 0..4 {
        down(&mut h, "ControlLeft", "Control");
    }
    down(&mut h, "Tab", "Tab");
    h.run();
    let went = reports(&h);
    let chord = went.iter().find(|r| r.1 == 0x03).unwrap().0;
    let tab = went.last().unwrap();
    assert_eq!(tab.2.len(), 1);
    // From the chord's write done; the last 4 are its own write.
    assert_eq!(tab.0, chord + 30 + 4, "{went:?}");
}

/// The same with no driver open.
#[test]
fn a_modifiers_press_sent_again_changes_nothing_without_the_driver() {
    let mut pc = NoDriver::new();
    let ctrl = || event("ControlLeft", Some("Control"), true);
    pc.send(event("KeyG", Some("п"), true));
    pc.send(event("KeyS", Some("і"), true));
    pc.send(ctrl());
    pc.send(event("KeyA", Some("a"), true));
    pc.send(ctrl());
    pc.send(event("KeyG", None, false));
    pc.looks(20);
    arrives(&pc.h, &pc.languages);
    pc.looks(300);
    assert!(pc.languages.next().is_none() && !pc.waiting.waits());
    // Whether the window takes one at all, then S's language: no layout is asked for a letter under Ctrl.
    assert_eq!(pc.h.world().requests(), [(0, RU), (20, PUT)]);
    let log = pc.h.world().log.clone();
    let sent = log.into_iter().filter_map(|(_, out)| match out {
        fake::Out::SendInput(InputMessage::Key { d, code, .. }) => Some(format!("{code} {d}")),
        _ => None,
    });
    let order = [
        "KeyG 1",
        "KeyG 0",
        "KeyS 1",
        "ControlLeft 1",
        "KeyA 1",
        "ControlLeft 1",
    ];
    assert_eq!(sent.collect::<Vec<_>>(), order);
}

/// A window that refuses the request, English in front and Russian first of the list.
fn refuses(learns: Option<u64>) -> Admin {
    Admin::new(vec![ru(), us()], US, 1, learns)
}

fn lag(h: &Harness) -> u64 {
    let lag = &h.rt.typist.lag_max_ms;
    lag.load(std::sync::atomic::Ordering::Relaxed)
}

/// Every key and button press that went, in order, without the hotkey's.
fn went(h: &Harness) -> Vec<u8> {
    let w = h.world();
    let keys = w.key_downs();
    let mut all: Vec<(u64, u8)> = keys.into_iter().map(|(at, _, usage)| (at, usage)).collect();
    let mut down = false;
    for report in w.mouse_reports() {
        if report.1 & 1 != 0 && !down {
            all.push((report.0, 0));
        }
        down = report.1 & 1 != 0;
    }
    all.sort_unstable();
    all.into_iter().map(|(_, usage)| usage).collect()
}

/// Through both tries: at once, or one by one while the worker works, with writes that end a slice.
#[test]
fn the_order_is_the_viewers_through_both_tries() {
    const QUOTE: u8 = 0x34;
    let button = |down| match down {
        true => InputMessage::Down { b: 0 },
        false => InputMessage::Up { b: 0 },
    };
    let ctrl = |down| event("ControlLeft", Some("Control"), down);
    let key = |code: &str, name: &str| [event(code, Some(name), true), event(code, None, false)];
    let mut events = Vec::new();
    events.extend(key("KeyS", "і"));
    events.extend(key("Quote", "є"));
    events.extend([button(true), button(false)]);
    events.extend(key("Tab", "Tab"));
    events.extend(key("KeyS", "і"));
    events.extend(key("Quote", "є"));
    events.extend([ctrl(true), ctrl(true), event("KeyA", Some("a"), true)]);
    events.extend([ctrl(true), event("KeyA", None, false), ctrl(false)]);
    events.extend(key("KeyG", "g"));
    for learns in [Some(500), Some(1_040), None] {
        for writes in [0, 3, 6] {
            for apart in [None, Some(3), Some(90), Some(170)] {
                let what = format!("learnt {learns:?}, writes {writes}, {apart:?} apart");
                let mut pc = refuses(learns);
                pc.h.world().write_takes = MS(writes);
                pc.h.world().tab_to = Some(2);
                let mut events = events.clone().into_iter();
                pc.h.inject(events.next().unwrap()).unwrap();
                pc.arrives();
                for event in events {
                    pc.h.inject(event).unwrap();
                    if let Some(ms) = apart {
                        // One slice, and the next event comes in its gap or later.
                        pc.h.sync();
                        pc.h.rt.step(pc.h.now);
                        let now = pc.h.now.max(pc.h.world().now) + MS(ms);
                        pc.h.now = now;
                        pc.h.world().now = now;
                    }
                }
                pc.h.run();
                assert_eq!(
                    went(&pc.h),
                    [S, QUOTE, 0, 0x2B, S, QUOTE, 0x04, G],
                    "{what}"
                );
                nothing_held(&pc.h);
                assert_eq!(pc.h.rt.state.mouse.buttons(), 0, "{what}");
                assert_eq!(totals(&pc.h).dropped, 0, "{what}");
            }
        }
    }
}

/// A key held before the wait, let go at any moment of it: ahead of the presses, or there are none. The
/// chord goes alone and whole.
#[test]
fn a_release_never_cuts_into_the_hotkey() {
    let mut seen = [0, 0];
    for ms in (0..400).step_by(3) {
        let mut pc = refuses(Some(300));
        pc.h.world().request_refused = false;
        down(&mut pc.h, "KeyG", "g");
        wait(&mut pc.h, 60);
        down(&mut pc.h, "KeyS", "і");
        pc.h.world().request_refused = true;
        pc.arrives_after(200);
        // From before the language comes until after.
        pc.h.world().learning.clear();
        if ms > 0 {
            wait(&mut pc.h, ms);
        }
        up(&mut pc.h, "KeyG");
        pc.h.run();
        up(&mut pc.h, "KeyS");
        pc.h.run();
        let chords = pc.h.world().keyboard_reports();
        assert!(
            chords.iter().all(|r| r.1 == 0 || r.2.is_empty()),
            "{ms}: {chords:?}"
        );
        let pressed = presses(&pc.h);
        seen[usize::from(pressed.is_empty())] += 1;
        assert_eq!(went(&pc.h), [G, S], "{ms}");
        nothing_held(&pc.h);
    }
    assert!(seen[0] > 0 && seen[1] > 0, "{seen:?}");

    // Were anything down all the same, its release waits for the hotkey to end.
    let mut pc = refuses(None);
    down(&mut pc.h, "KeyS", "і");
    pc.arrives();
    while pc
        .h
        .world()
        .keyboard_reports()
        .last()
        .is_none_or(|r| r.1 != 0x06)
    {
        wait(&mut pc.h, 1);
    }
    pc.h.rt.state.held.keys.insert(G);
    let before = reports(&pc.h).len();
    up(&mut pc.h, "KeyG");
    pc.h.at(pc.at_ms());
    assert_eq!(reports(&pc.h).len(), before);
    pc.h.run();
    let all = presses(&pc.h);
    assert!(
        all.iter().all(|p| p.1 - p.0 == all[0].1 - all[0].0),
        "{all:?}"
    );
}

/// Behind a typed line a click or a Tab holds the letter back first; the second try has its whole time.
#[test]
fn the_second_try_begins_after_the_pause() {
    for tab in [false, true] {
        let mut pc = refuses(None);
        tap(&mut pc.h, "KeyS", "і");
        wait(&mut pc.h, 50);
        pc.arrives_after(0);
        pc.h.run();
        assert_eq!(typed(&pc.h), "s");
        wait(&mut pc.h, 100);
        let (first, begun) = (presses(&pc.h).len(), pc.at_ms());
        pc.h.game_text("a");
        if tab {
            down(&mut pc.h, "Tab", "Tab");
            up(&mut pc.h, "Tab");
        } else {
            pc.h.button(0, true).unwrap();
            pc.h.button(0, false).unwrap();
        }
        down(&mut pc.h, "KeyS", "і");
        pc.h.run();
        // The line takes 50, the button comes up 30 after.
        let pause = begun + 50 + if tab { 150 } else { 180 };
        let all = presses(&pc.h).split_off(first);
        assert!((pause..pause + 20).contains(&all[0].0), "{pause}: {all:?}");
        let to = all.iter().filter(|p| p.1 < pause + LIMIT).count();
        assert!(to > 5, "{all:?}");
        let went = pc.h.world().key_downs().pop().unwrap();
        assert!(went.0 > pause + LIMIT - 100 && went.2 == S, "{went:?}");
    }
}

/// In every gap of both tries, the way back and the moment between them.
#[test]
fn whoever_leaves_in_a_gap_of_the_tries_gets_nothing() {
    let window: fn(&mut Harness) = |h| h.world().foreground = OTHER;
    let field: fn(&mut Harness) = |h| h.world().focus_window = 2;
    let let_go: fn(&mut Harness) = |h| h.release_all();
    for (what, leaves) in [("window", window), ("field", field), ("let go", let_go)] {
        let (mut tries, mut between) = ([0, 0], 0);
        for gap in 0.. {
            let mut pc = refuses(None);
            down(&mut pc.h, "KeyS", "і");
            pc.arrives();
            up(&mut pc.h, "KeyS");
            down(&mut pc.h, "Quote", "є");
            up(&mut pc.h, "Quote");
            pc.h.world().write_takes = MS(6);
            for _ in 0..gap {
                pc.h.sync();
                if let Some(at) = pc.h.rt.step(pc.h.now) {
                    let at = at.max(pc.h.world().now);
                    pc.h.now = at;
                }
            }
            pc.h.sync();
            if !pc.h.rt.typist.has_work() {
                break;
            }
            let first_went = went(&pc.h).len();
            let waits = pc.h.rt.typist.for_language.is_some();
            if waits {
                tries[first_went.min(1)] += 1;
            } else if first_went < 2 {
                between += 1;
                // The first letter has gone: as behind any key, the next is for the field it finds.
                if what == "field" {
                    continue;
                }
            }
            leaves(&mut pc.h);
            let before = pc.h.world().keyboard_reports().len();
            pc.h.run();
            let after = pc.h.world().keyboard_reports().split_off(before);
            let quiet = after.iter().all(|(_, m, k)| *m == 0 && k.is_empty());
            assert!(quiet, "{what}, gap {gap}: {after:?}");
            assert_eq!(went(&pc.h).len(), first_went, "{what}, gap {gap}");
            nothing_held(&pc.h);
            assert!(!awaits(&pc.h) && pc.h.rt.typist.following.is_none());
            // The next input works.
            down(&mut pc.h, "KeyG", "g");
            pc.h.run();
            assert_eq!(went(&pc.h).len(), first_went + 1, "{what}, gap {gap}");
            assert!(typed(&pc.h).ends_with('g'), "{what}, gap {gap}");
        }
        assert!(
            tries[0] > 20 && tries[1] > 20 && between > 0,
            "{tries:?} {between}"
        );
    }
}

/// However a try ended, its key goes and the field is nobody's: what comes next in another one lands.
#[test]
fn a_try_that_ended_leaves_no_field_behind() {
    for how in ["not learnt", "late", "keys held"] {
        let mut pc = refuses(None);
        if how == "keys held" {
            pc.h.world().request_refused = false;
            pc.h.world().takes_request = false;
            down(&mut pc.h, "KeyW", "w");
            wait(&mut pc.h, 60);
        }
        down(&mut pc.h, "KeyS", "і");
        pc.arrives_after(if how == "late" { LIMIT - 30 } else { 50 });
        up(&mut pc.h, "KeyS");
        down(&mut pc.h, "KeyG", "g");
        // The key goes, its release is held the least time, and the field changes in between.
        while !went(&pc.h).contains(&S) {
            wait(&mut pc.h, 1);
        }
        let t = &pc.h.rt.typist;
        assert!(
            t.has_work() && t.for_language.is_none() && !t.awaiting,
            "{how}"
        );
        pc.h.world().focus_window = 2;
        pc.h.run();
        assert!(typed(&pc.h).ends_with("sg"), "{how}: {}", typed(&pc.h));
        assert_eq!(totals(&pc.h).dropped, 0, "{how}");
    }
}

/// Neither wait is the queue's delay, the taps in it are not the viewer's short ones, and the log is the
/// same however many keys waited.
#[test]
fn neither_wait_is_counted_and_no_line_tells_how_many_waited() {
    let log = |keys: usize| {
        logged(|| {
            let mut pc = refuses(None);
            down(&mut pc.h, "KeyS", "і");
            pc.arrives();
            up(&mut pc.h, "KeyS");
            for _ in 0..keys {
                down(&mut pc.h, "Quote", "є");
                up(&mut pc.h, "Quote");
            }
            pc.h.run();
            assert_eq!(went(&pc.h).len(), 1 + keys);
            assert_eq!(lag(&pc.h), 0);
            assert_eq!(totals(&pc.h).short_taps, 0);
            way_back(&mut pc.h);
        })
    };
    assert_eq!(log(3), log(8));
}

/// Behind a click or Tab the keys that wait for a language wait for its window or field too: typed for the
/// window that comes 80 ms after, none goes to the one before it.
#[test]
fn keys_behind_a_click_during_the_wait_do_not_go_to_the_window_before() {
    for (moves, made) in [(true, "і"), (false, "іпп")] {
        let (mut h, languages) = owner(RU);
        down(&mut h, "KeyS", "і");
        up(&mut h, "KeyS");
        wait(&mut h, 100);
        h.button(0, true).unwrap();
        h.button(0, false).unwrap();
        wait(&mut h, 300);
        tap(&mut h, "KeyG", "п");
        tap(&mut h, "KeyG", "п");
        arrives(&h, &languages);
        let up_at = |h: &Harness| {
            let w = h.world();
            let reports = w.mouse_reports();
            reports.iter().rfind(|r| r.1 == 0).map(|r| r.0)
        };
        while up_at(&h).is_none() {
            wait(&mut h, 1);
        }
        wait(&mut h, 80);
        if moves {
            h.world().foreground = OTHER;
        }
        h.run();
        assert_eq!(typed(&h), made, "moves {moves}");
        if !moves {
            let first = reports(&h).into_iter().find(|r| r.2 == [G]).unwrap();
            assert_eq!(first.0, up_at(&h).unwrap() + 150);
        }
        nothing_held(&h);
    }
}

/// Nobody holds anything at the PC.
struct Alone;

impl afklink_core::owner_hotkeys::KeyboardProbe for Alone {
    fn modifiers(&self) -> u8 {
        0
    }
    fn vk(&self, code: &str) -> Option<u16> {
        crate::code_to_vk(code).map(|(vk, _)| vk)
    }
}

/// The owner's hotkey is Alt+S: the letter that goes as it is after a missed try waits for the language
/// hotkey's Alt to show, and does not begin the second try by itself.
#[test]
fn a_key_let_through_that_waits_for_a_modifier_is_not_tried_anew() {
    use afklink_core::owner_hotkeys::{HotkeyAction, HotkeyGuard, MOD_ALT};
    let play = |guarded: bool| {
        let mut pc = Admin::new(vec![ru(), us()], US, 1, None);
        if guarded {
            let guard = HotkeyGuard::new(Box::new(Alone));
            guard.set(vec![(HotkeyAction::Pause, MOD_ALT, u16::from(b'S'))]);
            pc.h.rt.typist.hotkeys = Some(Arc::new(guard));
        }
        pc.h.world().write_takes = MS(5);
        down(&mut pc.h, "KeyS", "і");
        pc.arrives();
        pc.h.run();
        let first = presses(&pc.h).len();
        assert_eq!(typed(&pc.h), "s");
        up(&mut pc.h, "KeyS");
        // The next letter has the second try.
        tap(&mut pc.h, "KeyS", "і");
        pc.h.run();
        assert_eq!(typed(&pc.h), "ss");
        nothing_held(&pc.h);
        (first, presses(&pc.h).len())
    };
    let without = play(false);
    assert!(without.0 > 3 && without.1 > without.0 + 3, "{without:?}");
    assert_eq!(play(true), without);
}
