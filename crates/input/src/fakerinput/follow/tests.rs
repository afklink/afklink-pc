//! The PC's layout following the viewer's keys, on the fake world (`super::super::fake`): what each
//! key made in the window it met (`World::typed`), on a virtual clock.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use afklink_protocol::{KeySource, Mods};

use super::super::fake::{self, ru, us, FakeLayout, Harness, Out, DE, OWN_WINDOW, RU, US, US_INTL};
use super::super::typing::tests::logged;
use super::super::typing::{LanguageHotkey, LSHIFT, MAX_QUEUED_JOBS};
use super::super::{Host, Target};
use super::*;

mod language;
mod locks;

const UK: Hkl = Hkl(0x0422_0422);
/// The harness's first foreground window.
const WINDOW: usize = 0x10;
const OTHER: usize = 0x20;

fn event(code: &str, name: Option<&str>, down: bool) -> InputMessage {
    InputMessage::Key {
        d: u8::from(down),
        code: code.into(),
        key: name.map(Into::into),
        mods: None,
        src: None,
    }
}

fn down(h: &mut Harness, code: &str, name: &str) {
    h.inject(event(code, Some(name), true)).unwrap();
}

fn up(h: &mut Harness, code: &str) {
    h.inject(event(code, None, false)).unwrap();
}

/// A key pressed now and held for 40 ms.
fn tap(h: &mut Harness, code: &str, name: &str) {
    down(h, code, name);
    wait(h, 40);
    up(h, code);
}

fn wait(h: &mut Harness, ms: u64) {
    let now = u64::try_from(h.now.duration_since(h.world().t0).as_millis()).unwrap();
    h.at(now + ms);
    tick(h);
}

/// US and Russian installed, `focused` in front.
fn on(focused: Hkl) -> Harness {
    Harness::with(vec![us(), ru()], focused)
}

/// As the game and an administrator's window: the request is refused.
fn refusing(focused: Hkl) -> Harness {
    let h = on(focused);
    h.world().request_refused = true;
    h
}

fn typed(h: &Harness) -> String {
    h.world().typed_text()
}

fn asked(h: &Harness) -> usize {
    h.world().requests().len()
}

fn totals(h: &Harness) -> Marks<u32> {
    lock(&h.rt.typist.follow).totals()
}

fn hotkeys(h: &Harness) -> usize {
    let reports = h.world().keyboard_reports();
    reports.iter().filter(|(_, mods, _)| *mods == 0x06).count()
}

fn nothing_held(h: &Harness) {
    let last = h.world().keyboard_reports().pop();
    assert!(
        last.as_ref()
            .is_none_or(|(_, m, k)| *m == 0 && k.is_empty()),
        "still held: {last:?}"
    );
    assert!(h.rt.state.held.keys.is_empty());
    assert_eq!(h.rt.state.held.modifiers, 0);
    assert!(!h.rt.typist.has_work());
}

fn end(h: &mut Harness) {
    let follow = Arc::clone(&h.rt.typist.follow);
    let now = h.now;
    lock(&follow).end(h.rt.host.keyboard(), now);
}

fn tick(h: &mut Harness) {
    let follow = Arc::clone(&h.rt.typist.follow);
    let now = h.now;
    lock(&follow).tick(h.rt.host.keyboard(), now);
}

#[test]
fn the_window_is_asked_and_the_key_goes_at_once() {
    let mut h = on(RU);
    down(&mut h, "KeyP", "p");
    assert_eq!(typed(&h), "p", "with no wait");
    assert_eq!(h.world().requests(), [(0, US)]);
    assert_eq!(h.world().key_downs()[0].0, 0);
    wait(&mut h, 40);
    up(&mut h, "KeyP");
    for (code, name) in [("KeyA", "a"), ("KeyS", "s"), ("Digit1", "1")] {
        tap(&mut h, code, name);
    }
    assert_eq!(typed(&h), "pas1");
    assert_eq!(asked(&h), 1, "one request for the line");
    assert_eq!(hotkeys(&h), 0);
    assert_eq!(totals(&h).by_request, 1);
}

#[test]
fn a_symbol_first_chooses_the_layout() {
    // '@' is Shift+2 on US and '"' on Russian; '.' is a letter's key there.
    let mut h = on(RU);
    down(&mut h, "ShiftLeft", "Shift");
    down(&mut h, "Digit2", "@");
    assert_eq!(typed(&h), "@");
    let mut h = on(RU);
    down(&mut h, "Period", ".");
    assert_eq!(typed(&h), ".");
}

#[test]
fn ukrainian_i_is_not_the_russian_letter_of_that_key() {
    let mut layout: FakeLayout = ru();
    layout.hkl = UK;
    layout.set_letter(0x1F, 'і');
    let mut h = Harness::with(vec![us(), ru(), layout], RU);
    down(&mut h, "KeyS", "і");
    assert_eq!(typed(&h), "і");
    assert_eq!(h.world().requests(), [(0, UK)]);
}

#[test]
fn letter_case_is_not_the_layouts() {
    // Caps Lock on the viewer's side.
    let mut h = on(US);
    down(&mut h, "KeyA", "A");
    assert_eq!(h.world().requests(), []);
}

#[test]
fn keys_close_together_are_judged_on_the_layout_they_will_meet() {
    let mut h = on(RU);
    h.world().request_delay = Duration::from_millis(50);
    down(&mut h, "KeyA", "a");
    down(&mut h, "KeyB", "b");
    up(&mut h, "KeyA");
    // Back again before the window shows the first switch.
    down(&mut h, "KeyA", "ф");
    h.run();
    assert_eq!(typed(&h), "abф");
    assert_eq!(hotkeys(&h), 0, "the request on its way is not a failure");

    let mut h = on(RU);
    h.world().request_delay = Duration::from_millis(50);
    down(&mut h, "KeyA", "a");
    down(&mut h, "KeyS", "ы");
    assert_eq!(typed(&h), "aы");
    assert_eq!(h.world().requests(), [(0, US), (0, RU)]);
}

#[test]
fn a_repeat_decides_nothing() {
    let mut h = on(US);
    down(&mut h, "KeyA", "a");
    for _ in 0..5 {
        wait(&mut h, 30);
        down(&mut h, "KeyA", "ф");
    }
    assert_eq!(h.world().requests(), []);
}

#[test]
fn a_refusing_window_gets_the_hotkey_and_the_keys_wait_in_order() {
    let mut h = refusing(RU);
    down(&mut h, "KeyP", "p");
    wait(&mut h, 5);
    up(&mut h, "KeyP");
    down(&mut h, "KeyA", "a");
    up(&mut h, "KeyA");
    down(&mut h, "Enter", "Enter");
    up(&mut h, "Enter");
    assert_eq!(typed(&h), "", "nothing before the layout");
    h.run();
    assert_eq!(typed(&h), "pa");
    assert_eq!(
        h.world().usages(),
        [0x13, 0x04, 0x28],
        "Enter after the last letter"
    );
    assert_eq!(hotkeys(&h), 1);
    assert_eq!(totals(&h).by_hotkey, 1);
    nothing_held(&h);
}

#[test]
fn a_capital_first_in_a_refusing_window_lifts_our_shift_for_the_hotkey() {
    let mut h = refusing(RU);
    down(&mut h, "ShiftLeft", "Shift");
    wait(&mut h, 60);
    down(&mut h, "KeyP", "P");
    h.run();
    assert_eq!(typed(&h), "P");
    let mods: Vec<u8> = h.world().keyboard_reports().iter().map(|r| r.1).collect();
    assert_eq!(
        mods,
        [LSHIFT, 0, 0x04, 0x06, 0x04, 0, LSHIFT, LSHIFT],
        "Shift up, the hotkey alone, Shift back, the key"
    );
    up(&mut h, "KeyP");
    up(&mut h, "ShiftLeft");
    h.run();
    nothing_held(&h);
}

#[test]
fn a_release_all_while_our_shift_is_lifted_forgets_the_shift() {
    let mut h = refusing(RU);
    down(&mut h, "ShiftLeft", "Shift");
    wait(&mut h, 60);
    down(&mut h, "KeyP", "P");
    wait(&mut h, 5);
    assert_eq!(h.world().keyboard_reports().last().unwrap().1, 0, "lifted");
    h.release_all();
    h.run();
    nothing_held(&h);
    assert_eq!(typed(&h), "");
}

#[test]
fn a_request_that_did_not_take_gets_one_hotkey_try() {
    let mut h = on(RU);
    h.world().takes_request = false;
    tap(&mut h, "KeyP", "p");
    wait(&mut h, 300);
    tap(&mut h, "KeyA", "a");
    h.run();
    assert_eq!(typed(&h), "зa", "the first one as today, then right");
    assert_eq!((asked(&h), hotkeys(&h)), (1, 1));

    let mut h = on(RU);
    h.world().takes_request = false;
    h.world().hotkey_works = false;
    for _ in 0..4 {
        tap(&mut h, "KeyP", "p");
        wait(&mut h, 400);
    }
    h.run();
    assert_eq!(typed(&h), "зззз", "nothing is lost");
    assert_eq!((asked(&h), hotkeys(&h)), (1, 1), "then it is left alone");
    assert_eq!(totals(&h).unchanged, 1);
    assert_eq!(totals(&h).requests_ignored, 1);
}

#[test]
fn a_hotkey_we_never_press_leaves_the_key_as_today() {
    for hotkey in [LanguageHotkey::Grave, LanguageHotkey::Off] {
        let mut h = refusing(RU);
        h.world().hotkey = hotkey;
        tap(&mut h, "KeyP", "p");
        h.run();
        assert_eq!(typed(&h), "з");
        assert_eq!(h.world().usages(), [0x13]);
        assert_eq!(totals(&h).no_hotkey, 1);
    }
}

#[test]
fn another_window_during_the_wait_gets_nothing_and_nothing_stays_held() {
    // At every moment of the wait, and while what waited is replayed.
    let mut in_time = 0;
    for ms in 0..250 {
        let mut h = refusing(RU);
        down(&mut h, "ShiftLeft", "Shift");
        wait(&mut h, 60);
        for (code, name) in [("KeyP", "P"), ("KeyA", "A"), ("Enter", "Enter")] {
            down(&mut h, code, name);
            up(&mut h, code);
        }
        wait(&mut h, ms);
        let before = h.world().usages().len();
        let waited = h.rt.typist.has_work();
        h.world().foreground = OTHER;
        h.run();
        assert_eq!(h.world().usages().len(), before, "a key after {ms} ms");
        assert!(h.world().typed.iter().all(|&(w, _)| w == WINDOW), "{ms} ms");
        if waited {
            nothing_held(&h);
        }
        in_time += u32::from(!waited);
        up(&mut h, "ShiftLeft");
        h.run();
        nothing_held(&h);
    }
    assert!(in_time > 0, "the wait ends within the test");
    let mut h = refusing(RU);
    down(&mut h, "KeyP", "p");
    down(&mut h, "Enter", "Enter");
    h.world().foreground = 0;
    h.run();
    assert!(h.world().usages().is_empty(), "no window has the focus");
    assert_eq!(totals(&h).dropped, 1);
}

#[test]
fn release_all_in_the_middle_drops_what_waits() {
    for ms in [0, 5, 15, 45, 60] {
        let mut h = refusing(RU);
        down(&mut h, "KeyP", "p");
        down(&mut h, "Enter", "Enter");
        wait(&mut h, ms);
        let before = h.world().usages().len();
        // `ra`, the session's end and the pause all come to this.
        h.release_all();
        h.run();
        assert_eq!(h.world().usages().len(), before);
        nothing_held(&h);
        end(&mut h);
    }
}

#[test]
fn a_secure_desktop_in_the_middle_gets_nothing() {
    let mut h = refusing(RU);
    down(&mut h, "KeyP", "p");
    down(&mut h, "Enter", "Enter");
    wait(&mut h, 15);
    h.world().target = Target::Blocked;
    h.run();
    assert!(h.world().usages().is_empty());
    nothing_held(&h);
}

#[test]
fn no_hotkey_while_another_key_or_button_is_held() {
    let mut h = refusing(RU);
    down(&mut h, "KeyW", "ц");
    wait(&mut h, 50);
    down(&mut h, "KeyP", "p");
    assert_eq!(typed(&h), "цз", "as today, at once");
    up(&mut h, "KeyP");
    up(&mut h, "KeyW");
    h.run();
    assert_eq!(totals(&h).others_held, 1);
    h.button(2, true).unwrap();
    wait(&mut h, 50);
    tap(&mut h, "KeyP", "p");
    assert_eq!(hotkeys(&h), 0);
    h.button(2, false).unwrap();
    h.run();
    // Not a failure of the window: with nothing held it is tried.
    tap(&mut h, "KeyP", "p");
    h.run();
    assert_eq!((hotkeys(&h), typed(&h).as_str()), (1, "цззp"));
}

#[test]
fn moves_pass_during_the_wait_and_no_lag_stays() {
    let mv = || InputMessage::Rel {
        dx: 0.01,
        dy: 0.0,
        s: None,
        x: None,
        y: None,
    };
    let mut h = refusing(RU);
    // Slow to answer: the wait is long, and the letters come 100 ms apart.
    down(&mut h, "KeyP", "p");
    h.world().hotkey_works = false;
    let mut moves = 0;
    let mut before = "KeyP";
    for (code, name) in [("KeyA", "a"), ("KeyS", "s")] {
        wait(&mut h, 60);
        up(&mut h, before);
        before = code;
        wait(&mut h, 40);
        down(&mut h, code, name);
        h.inject(mv()).unwrap();
        moves += 1;
        assert_eq!(h.world().mouse_reports().len(), moves, "at once");
    }
    assert!(h.rt.typist.has_work(), "still waiting");
    h.world().focused = US;
    let released = h.world().keyboard_reports().len();
    h.run();
    let w = h.world();
    assert_eq!(w.typed_text(), "pas");
    let downs = w.key_downs();
    let spread = downs[2].0 - downs[0].0;
    assert!(spread <= 60, "100 ms gaps are not kept: {spread} ms");
    assert!(w.keyboard_reports().len() > released);
}

#[test]
fn a_move_does_not_overtake_a_click_that_waits() {
    let mut h = refusing(RU);
    down(&mut h, "KeyP", "p");
    h.button(0, true).unwrap();
    h.inject(InputMessage::Move { x: 0.5, y: 0.5 }).unwrap();
    assert!(h.world().device_timeline().is_empty());
    h.run();
    let order: Vec<String> = h
        .world()
        .device_timeline()
        .into_iter()
        .map(|e| e.1)
        .collect();
    assert_eq!(order[order.len() - 2..], ["b1", "a"]);
}

#[test]
fn a_window_that_leaves_our_layout_twice_is_left_alone() {
    let mut h = on(RU);
    for _ in 0..2 {
        tap(&mut h, "KeyP", "p");
        wait(&mut h, 200);
        h.world().focused = RU;
    }
    tap(&mut h, "KeyP", "p");
    assert_eq!(typed(&h), "ppз");
    assert_eq!(asked(&h), 2);
    assert_eq!(totals(&h).window_left, 1);
    // Forgotten once it loses the front, though nothing was typed elsewhere.
    h.world().foreground = OTHER;
    tick(&mut h);
    h.world().foreground = WINDOW;
    tap(&mut h, "KeyP", "p");
    assert_eq!(typed(&h), "ppзp");
}

#[test]
fn leaving_it_slowly_or_by_the_viewers_own_hotkey_does_not_count() {
    let mut h = on(RU);
    for _ in 0..4 {
        tap(&mut h, "KeyP", "p");
        wait(&mut h, 11_000);
        h.world().focused = RU;
    }
    assert_eq!(typed(&h), "pppp");
    let mut h = on(RU);
    for _ in 0..4 {
        tap(&mut h, "KeyP", "p");
        wait(&mut h, 200);
        down(&mut h, "AltLeft", "Alt");
        down(&mut h, "ShiftLeft", "Shift");
        wait(&mut h, 40);
        up(&mut h, "ShiftLeft");
        up(&mut h, "AltLeft");
        h.run();
        assert_eq!(
            h.world().focused,
            RU,
            "the viewer's Alt+Shift works as today"
        );
    }
    assert_eq!(typed(&h), "pppp");
}

#[test]
fn everything_else_goes_as_today() {
    let key = |code: &str, name: Option<&str>, mods, src| InputMessage::Key {
        d: 1,
        code: code.into(),
        key: name.map(Into::into),
        mods,
        src,
    };
    let ctrl = Mods {
        ctrl: true,
        ..Mods::default()
    };
    for (what, event) in [
        ("no `key`", key("KeyP", None, None, None)),
        ("a long `key`", key("KeyP", Some("pp"), None, None)),
        ("an empty `key`", key("KeyP", Some(""), None, None)),
        ("the keypad", key("NumpadDecimal", Some("."), None, None)),
        (
            "a chord by `mods`",
            key("KeyC", Some("c"), Some(ctrl), None),
        ),
        (
            "our own key",
            key("KeyP", Some("p"), None, Some(KeySource::Cell)),
        ),
        ("no layout for it", key("KeyP", Some("ß"), None, None)),
    ] {
        let mut h = refusing(RU);
        h.inject(event).unwrap();
        assert_eq!(h.world().key_downs().len(), 1, "{what}");
        assert_eq!(h.world().keyboard_reports().len(), 1, "{what}");
    }
    for modifier in ["ControlLeft", "AltLeft", "AltRight", "MetaLeft"] {
        let mut h = on(RU);
        down(&mut h, modifier, "x");
        down(&mut h, "KeyP", "p");
        assert_eq!(h.world().requests(), [], "{modifier}");
    }
}

#[test]
fn without_the_driver_the_request_works_and_a_refusal_changes_nothing() {
    let press = |h: &mut Harness, code: &str, name: &str| {
        let event = event(code, Some(name), true);
        let follow = Arc::clone(&h.rt.typist.follow);
        let now = h.now;
        let sendinput = super::super::fake::FakeSendInput::of(h);
        without_driver(
            &follow,
            h.rt.host.keyboard(),
            &sendinput,
            &event,
            Asker::Nobody,
            now,
        );
        sendinput.inject(&event).unwrap();
        wait(h, 310);
        // Let go of.
        h.world().sendinput_down.clear();
    };
    let mut h = on(RU);
    press(&mut h, "KeyP", "p");
    h.world().sendinput_mods = LSHIFT;
    press(&mut h, "Digit2", "@");
    assert_eq!(typed(&h), "p@");
    assert_eq!(asked(&h), 1);

    let mut h = refusing(RU);
    press(&mut h, "KeyP", "p");
    press(&mut h, "KeyA", "a");
    assert_eq!(typed(&h), "зф");
    assert_eq!(totals(&h).no_driver, 1);

    let mut h = on(RU);
    h.world().takes_request = false;
    for _ in 0..3 {
        press(&mut h, "KeyP", "p");
    }
    assert_eq!(typed(&h), "ззз");
    assert_eq!((asked(&h), totals(&h).unchanged), (1, 1));
}

/// Types one letter that switches Russian to US, and lets 5 s pass.
fn switched() -> Harness {
    let mut h = on(RU);
    tap(&mut h, "KeyP", "p");
    wait(&mut h, 5_000);
    assert_eq!(h.rt.host.keyboard().focused_layout(), Some(US));
    h
}

fn requests_at_end(h: &mut Harness) -> Vec<Hkl> {
    let before = asked(h);
    end(h);
    assert!(!h.world().person_watched, "the share is given back");
    let all = h.world().requests();
    all[before..].iter().map(|r| r.1).collect()
}

#[test]
fn the_layout_is_put_back_by_one_request_decided_before_the_watch_is_let_go() {
    // The fake watch answers «here» once nobody holds it, as the real one.
    let mut h = switched();
    assert!(
        h.world().person_watched,
        "a share of our own, from the session's start"
    );
    h.world().person_absent = Duration::from_millis(5_040);
    assert_eq!(requests_at_end(&mut h), [RU]);
    assert_eq!(requests_at_end(&mut h), [], "once");
}

#[test]
fn the_layout_is_not_put_back_when_it_is_not_ours_to() {
    let mut h = on(US);
    tap(&mut h, "KeyP", "p");
    assert_eq!(requests_at_end(&mut h), [], "never changed");

    let mut h = switched();
    h.world().person_absent = Duration::from_millis(5_000);
    assert_eq!(
        requests_at_end(&mut h),
        [],
        "a person was there since our first change"
    );

    let mut h = switched();
    h.world().focused = DE;
    assert_eq!(requests_at_end(&mut h), [], "another layout by now");

    let mut h = switched();
    tap(&mut h, "KeyP", "з");
    wait(&mut h, 50);
    assert_eq!(requests_at_end(&mut h), [], "back already");

    let mut h = switched();
    h.world().request_refused = true;
    assert_eq!(requests_at_end(&mut h), []);
    assert_eq!(hotkeys(&h), 0, "never the hotkey at the end");
}

#[test]
fn the_time_is_counted_from_the_first_change() {
    let mut h = switched();
    tap(&mut h, "KeyP", "з");
    wait(&mut h, 200);
    tap(&mut h, "KeyP", "p");
    wait(&mut h, 200);
    // Nobody since the last change, but somebody between the first and it.
    h.world().person_absent = Duration::from_millis(400);
    assert_eq!(requests_at_end(&mut h), []);
}

/// Ctrl+Shift+V, or another chord that is not the language one.
fn paste(h: &mut Harness) {
    down(h, "ControlLeft", "Control");
    down(h, "ShiftLeft", "Shift");
    wait(h, 40);
    tap(h, "KeyV", "V");
    up(h, "ShiftLeft");
    up(h, "ControlLeft");
    h.run();
    wait(h, 50);
}

#[test]
fn a_chord_that_changes_no_layout_leaves_the_change_ours() {
    let mut h = switched();
    paste(&mut h);
    assert_eq!(requests_at_end(&mut h), [RU]);
    // And with a switch of ours after it: Russian is what it goes back to, not our own US.
    let mut h = Harness::with(vec![us(), ru(), fake::de()], RU);
    tap(&mut h, "KeyP", "p");
    wait(&mut h, 50);
    paste(&mut h);
    down(&mut h, "ShiftLeft", "Shift");
    tap(&mut h, "Digit3", "§");
    up(&mut h, "ShiftLeft");
    wait(&mut h, 50);
    assert_eq!(h.world().focused, DE);
    assert_eq!(requests_at_end(&mut h), [RU]);
}

#[test]
fn the_viewers_own_language_is_what_it_goes_back_to() {
    let viewer_switches = |h: &mut Harness| {
        down(h, "AltLeft", "Alt");
        down(h, "ShiftLeft", "Shift");
        wait(h, 40);
        up(h, "ShiftLeft");
        up(h, "AltLeft");
        h.run();
        wait(h, 50);
    };
    let mut h = Harness::with(vec![us(), fake::de(), ru()], RU);
    tap(&mut h, "KeyP", "p");
    wait(&mut h, 50);
    viewer_switches(&mut h);
    assert_eq!(h.world().focused, DE);
    // Then ours again, from theirs.
    tap(&mut h, "KeyP", "з");
    wait(&mut h, 50);
    assert_eq!(requests_at_end(&mut h), [DE]);

    let mut h = switched();
    viewer_switches(&mut h);
    assert_eq!(requests_at_end(&mut h), [], "theirs stays");
}

#[test]
fn a_key_after_a_replayed_chord_waits_for_its_layout() {
    // The viewer presses Alt+Shift and a letter while the first letter waits for the hotkey.
    let mut h = refusing(RU);
    down(&mut h, "KeyP", "p");
    up(&mut h, "KeyP");
    down(&mut h, "AltLeft", "Alt");
    down(&mut h, "ShiftLeft", "Shift");
    up(&mut h, "ShiftLeft");
    up(&mut h, "AltLeft");
    down(&mut h, "KeyA", "ф");
    h.run();
    assert_eq!(typed(&h), "pф");
    let reports = h.world().keyboard_reports();
    let shift_up = reports.iter().rposition(|r| r.1 & LSHIFT != 0).unwrap() + 1;
    let gap = reports.last().unwrap().0 - reports[shift_up].0;
    assert!(gap >= 30, "{gap} ms after the chord");
}

#[test]
fn a_request_landing_late_is_not_answered_by_the_hotkey() {
    let mut h = on(RU);
    h.world().request_delay = Duration::from_millis(200);
    for (code, name) in [("KeyP", "p"), ("KeyA", "a"), ("KeyS", "s"), ("KeyD", "d")] {
        tap(&mut h, code, name);
        wait(&mut h, 40);
    }
    assert_eq!(typed(&h), "pasd");
    assert_eq!((asked(&h), hotkeys(&h)), (1, 0));
    assert_eq!(totals(&h).requests_ignored, 0);
}

#[test]
fn the_end_puts_back_only_what_the_window_shows() {
    let mut h = on(RU);
    h.world().request_delay = Duration::from_millis(200);
    tap(&mut h, "KeyP", "p");
    assert_eq!(requests_at_end(&mut h), [], "still on its way");
}

#[test]
fn a_release_all_between_the_hotkey_and_its_confirmation_leaves_it_ours() {
    let mut h = refusing(RU);
    down(&mut h, "KeyP", "p");
    // Alt at 0, Alt+Shift at 10, Alt at 40, nothing at 50 ms.
    h.at(45);
    h.release_all();
    h.run();
    assert_eq!(h.world().focused, US, "the chord was let go: it switched");
    assert!(h.world().usages().is_empty());
    h.world().request_refused = false;
    assert_eq!(requests_at_end(&mut h), [RU]);

    let mut h = refusing(RU);
    down(&mut h, "KeyP", "p");
    h.at(5);
    h.release_all();
    h.world().request_refused = false;
    assert_eq!(requests_at_end(&mut h), [], "only Alt went down");
}

#[test]
fn an_unreadable_layout_during_the_hotkey_wait_is_not_known_yet() {
    let mut h = refusing(RU);
    down(&mut h, "KeyP", "p");
    h.at(45);
    h.world().layout_unreadable = true;
    h.at(150);
    assert_eq!(typed(&h), "");
    h.world().layout_unreadable = false;
    h.run();
    assert_eq!((typed(&h).as_str(), hotkeys(&h)), ("p", 1));
}

#[test]
fn another_layout_of_the_language_does_not_stop_the_other_languages() {
    // '£' is only on the second US layout's Shift+3 here: the hotkey cannot choose it.
    let mut intl = us();
    intl.hkl = US_INTL;
    intl.set_shifted(0x04, '£');
    let mut h = Harness::with(vec![us(), ru(), intl], US);
    h.world().request_refused = true;
    down(&mut h, "ShiftLeft", "Shift");
    wait(&mut h, 40);
    tap(&mut h, "Digit3", "£");
    tap(&mut h, "Digit3", "£");
    up(&mut h, "ShiftLeft");
    h.run();
    assert_eq!((totals(&h).same_language, hotkeys(&h)), (1, 0));
    tap(&mut h, "KeyA", "ф");
    h.run();
    assert_eq!((typed(&h).as_str(), hotkeys(&h)), ("##ф", 1));
}

#[test]
fn a_full_queue_after_the_window_changed_sends_nothing() {
    for change in [false, true] {
        let mut h = refusing(RU);
        down(&mut h, "KeyP", "p");
        for i in 0..MAX_QUEUED_JOBS {
            if i == 10 && change {
                h.world().foreground = OTHER;
            }
            h.inject(event("KeyA", Some("a"), i % 2 == 1)).unwrap();
            if !h.rt.typist.has_work() {
                break;
            }
        }
        assert!(!h.rt.typist.has_work(), "the last one found it full");
        h.run();
        assert!(h.world().typed.is_empty(), "{change}");
        assert_eq!(h.world().count(|o| matches!(o, Out::SendInput(_))), 0);
        nothing_held(&h);
    }
}

#[test]
fn a_flood_of_forged_characters_is_bounded_and_leaves_nothing_held() {
    for refuses in [false, true] {
        let mut h = on(RU);
        h.world().request_refused = refuses;
        for i in 0..5_000 {
            let name = if i % 4 == 0 { "p" } else { "з" };
            h.inject(event("KeyP", Some(name), i % 2 == 0)).unwrap();
            assert!(h.rt.typist.queue.len() <= MAX_QUEUED_JOBS + 1);
            if i % 50 == 0 {
                wait(&mut h, 1);
            }
        }
        h.run();
        up(&mut h, "KeyP");
        h.run();
        nothing_held(&h);
        assert!(asked(&h) <= 2_500, "at most one request a press");
        assert_eq!(hotkeys(&h) > 0, refuses);
    }
}

#[test]
fn a_move_waits_behind_a_wheel_that_waits() {
    let mut h = refusing(RU);
    down(&mut h, "KeyP", "p");
    h.inject(InputMessage::Wheel {
        dx: 0.0,
        dy: 100.0,
        mode: None,
        game: Some(true),
    })
    .unwrap();
    h.inject(InputMessage::Move { x: 0.5, y: 0.5 }).unwrap();
    assert!(h.world().device_timeline().is_empty());
    h.run();
    let order: Vec<String> = h
        .world()
        .device_timeline()
        .into_iter()
        .map(|e| e.1)
        .filter(|e| !e.starts_with('k'))
        .collect();
    assert_eq!(order, ["w+mods00", "a"]);
}

#[test]
fn a_replayed_write_that_fails_ends_the_replay() {
    // Whichever write of the replay fails: no press after it, and nothing held.
    let mut h = refusing(RU);
    down(&mut h, "KeyP", "p");
    up(&mut h, "KeyP");
    down(&mut h, "Enter", "Enter");
    up(&mut h, "Enter");
    h.run();
    let writes = h.world().keyboard_reports().len();
    for failing in 4..writes {
        let mut h = refusing(RU);
        h.world().failures = (0..=failing).map(|i| i == failing).collect();
        down(&mut h, "KeyP", "p");
        up(&mut h, "KeyP");
        down(&mut h, "Enter", "Enter");
        up(&mut h, "Enter");
        h.run();
        let reports = h.world().keyboard_reports();
        assert_eq!(
            reports.len(),
            failing + 1,
            "only the release after write {failing}"
        );
        assert_eq!((reports[failing].1, reports[failing].2.len()), (0, 0));
        nothing_held(&h);
    }
}

#[test]
fn the_servers_counts_are_whole_and_absent_without_keys() {
    let counts = |h: &Harness| lock(&h.rt.typist.follow).counts();
    let mut h = on(RU);
    tap(&mut h, "Enter", "Enter");
    assert_eq!(counts(&h), None, "no letter typed as a key");
    tap(&mut h, "KeyP", "p");
    tap(&mut h, "KeyP", "ß");
    let expected = LayoutFollowCounts {
        by_request: 1,
        no_layout: 1,
        ..LayoutFollowCounts::default()
    };
    assert_eq!(counts(&h), Some(expected));
    end(&mut h);
    assert_eq!(counts(&h), None, "the next session starts afresh");
    let mut h = on(RU);
    h.world().takes_request = false;
    h.world().hotkey_works = false;
    tap(&mut h, "KeyP", "p");
    wait(&mut h, 300);
    tap(&mut h, "KeyP", "p");
    h.run();
    let expected = LayoutFollowCounts {
        not_switched: 1,
        ..LayoutFollowCounts::default()
    };
    assert_eq!(counts(&h), Some(expected));
}

#[test]
fn the_log_says_neither_the_text_nor_where_it_switches() {
    // Two passwords with one count of switches in different places, in a window that takes the
    // request and in one that needs the hotkey, with 20 ms taps and long ones, close together and 3 s
    // apart: at every level nothing between the marks around each key, and the same lines after them.
    let one = [
        ("KeyP", "p"),
        ("KeyA", "a"),
        ("KeyS", "ы"),
        ("KeyD", "d"),
        ("KeyF", "f"),
    ];
    let two = [
        ("KeyD", "d"),
        ("KeyF", "а"),
        ("KeyP", "p"),
        ("KeyA", "a"),
        ("KeyS", "s"),
    ];
    for (refuses, hold, gap) in [
        (false, 20, 150),
        (false, 60, 3_000),
        (true, 20, 150),
        (true, 20, 3_000),
        (true, 60, 150),
        (true, 60, 3_000),
    ] {
        let log = |keys: &[(&str, &str)]| {
            logged(|| {
                let mut h = on(RU);
                h.world().request_refused = refuses;
                for (code, name) in keys {
                    tracing::info!("mark");
                    down(&mut h, code, name);
                    wait(&mut h, hold);
                    up(&mut h, code);
                    wait(&mut h, gap);
                }
                tracing::info!("mark");
                h.world().foreground = OTHER;
                tick(&mut h);
                end(&mut h);
            })
        };
        let (a, b) = (log(&one), log(&two));
        let what = format!("refuses {refuses}, hold {hold}, gap {gap}");
        let after = |log: &str| {
            let lines: Vec<&str> = log.lines().collect();
            let last = lines.iter().rposition(|l| l.ends_with("mark")).unwrap();
            let first = lines.iter().position(|l| l.ends_with("mark")).unwrap();
            // The desktop HID may drive is said once, at the first input.
            let within: Vec<&&str> = lines[first..last]
                .iter()
                .filter(|l| !l.ends_with("mark") && !l.contains("HID target allowed"))
                .collect();
            assert!(within.is_empty(), "{what}: said while typing: {within:?}");
            lines[last + 1..].join("\n")
        };
        let (a, b) = (after(&a), after(&b));
        // The short taps are counted at the end; how many waited out a switch differs by nothing.
        assert_eq!(a, b, "{what}");
        assert_eq!(
            a.lines().count(),
            2,
            "{what}: the window and the session\n{a}"
        );
        for c in "ыа".chars() {
            assert!(!a.contains(c), "{a}");
        }
        for leak in ["KeyP", "KeyD", "code=", "usage", "scan"] {
            assert!(!a.contains(leak), "{leak} in the log:\n{a}");
        }
    }
}

/// AFKLink's window got no key, no chord and no request; only what lets everything go.
fn ours_got_nothing(h: &Harness, when: &str) {
    let w = h.world();
    assert!(!w.requested.contains(&OWN_WINDOW), "{when}: a request");
    let into = w.reported.iter().filter(|r| r.0 == OWN_WINDOW);
    for (_, mods, keys) in into {
        assert!(*mods == 0 && keys.is_empty(), "{when}: {mods:#x} {keys:?}");
    }
    assert!(w.typed.iter().all(|r| r.0 != OWN_WINDOW), "{when}: typed");
}

/// A capital, a letter and Enter that wait for the hotkey, the viewer's Shift held.
fn waiting() -> Harness {
    let mut h = refusing(RU);
    down(&mut h, "ShiftLeft", "Shift");
    wait(&mut h, 60);
    for (code, name) in [("KeyP", "P"), ("KeyA", "A"), ("Enter", "Enter")] {
        down(&mut h, code, name);
        up(&mut h, code);
    }
    h
}

#[test]
fn our_window_coming_forward_gets_neither_the_keys_nor_the_hotkey() {
    // At every moment, and right after each report; the core's look comes up to 100 ms later.
    let whole = {
        let mut h = waiting();
        h.run();
        assert_eq!(typed(&h), "PA");
        let reports = h.world().reported.len();
        reports
    };
    let moments = (0..250).map(|ms| (ms, None));
    let reports = (1..whole).map(|n| (0, Some(n)));
    for (ms, after) in moments.chain(reports) {
        for look in [0, 1, 37, 100] {
            let when = format!("{ms} ms, report {after:?}, the look {look} ms later");
            let mut h = waiting();
            let shift_only = h.world().reported.len();
            if let Some(n) = after {
                h.world().own_after = Some(n);
                while h.world().foreground != OWN_WINDOW && h.rt.typist.has_work() {
                    wait(&mut h, 1);
                }
            } else {
                wait(&mut h, ms);
                h.world().foreground = OWN_WINDOW;
            }
            // A release by itself (the viewer's finger) may come before the look.
            wait(&mut h, look);
            h.release_all();
            assert_eq!(h.rt.state.held.modifiers, 0, "{when}: a lifted Shift");
            nothing_held(&h);
            let sent = h.world().reported.len();
            assert!(sent >= shift_only);
            wait(&mut h, 1_000);
            assert_eq!(h.world().reported.len(), sent, "{when}: nothing later");
            ours_got_nothing(&h, &when);
        }
    }
}

#[test]
fn nothing_goes_while_the_reset_question_is_open_and_the_layout_is_not_asked_back_there() {
    for ms in 0..150 {
        let mut h = waiting();
        wait(&mut h, ms);
        // The core stops every event, drops the queue, and only then draws the question.
        h.release_all();
        let out = |h: &Harness| h.world().log.len();
        let sent = out(&h);
        h.world().foreground = OWN_WINDOW;
        h.world().request_refused = false;
        wait(&mut h, 2_000);
        assert_eq!(out(&h), sent, "{ms} ms");
        assert_eq!(
            requests_at_end(&mut h),
            [],
            "{ms} ms: a session ending under it"
        );
        assert_eq!(out(&h), sent, "{ms} ms");
    }
}

#[test]
fn the_layout_goes_back_once_after_a_drop_before_the_end() {
    let mut mid_switch = 0;
    for ms in 0..200 {
        let mut h = refusing(RU);
        down(&mut h, "KeyP", "p");
        down(&mut h, "Enter", "Enter");
        wait(&mut h, ms);
        h.world().foreground = OWN_WINDOW;
        wait(&mut h, 1);
        // Our window's drop, then the pause's or the session's own.
        h.release_all();
        h.release_all();
        wait(&mut h, 500);
        h.world().foreground = WINDOW;
        h.world().request_refused = false;
        let switched = h.world().focused == US;
        mid_switch += u32::from(switched && typed(&h).is_empty());
        let expected: &[Hkl] = if switched { &[RU] } else { &[] };
        assert_eq!(requests_at_end(&mut h), expected, "{ms} ms");
        wait(&mut h, 100);
        assert_eq!(h.world().focused, RU, "{ms} ms");
        assert_eq!(requests_at_end(&mut h), [], "{ms} ms: once");
    }
    assert!(
        mid_switch > 0,
        "some drops fell after the chord, before the key"
    );

    // By the request too.
    let mut h = switched();
    h.world().foreground = OWN_WINDOW;
    h.release_all();
    wait(&mut h, 100);
    h.world().foreground = WINDOW;
    assert_eq!(requests_at_end(&mut h), [RU]);
    assert_eq!(requests_at_end(&mut h), []);
}

#[test]
fn our_window_is_never_asked_for_a_layout() {
    // A key that waited behind a text, in turn and with the queue sent at once; and the owner's own,
    // which comes with our window in front. It goes as the window's layout has it.
    for (waited, flood) in [(true, false), (true, true), (false, false)] {
        for front in [OWN_WINDOW, OTHER] {
            let mut h = on(US);
            h.game_text(if waited { "ab" } else { "" });
            if !waited {
                h.world().foreground = front;
            }
            down(&mut h, "KeyA", "ф");
            h.world().foreground = front;
            if flood {
                for _ in 0..=MAX_QUEUED_JOBS {
                    h.inject(InputMessage::Up { b: 0 }).unwrap();
                }
            }
            h.run();
            let what = format!("waited {waited}, flood {flood}, front {front:#x}");
            let asked: &[usize] = if front == OWN_WINDOW { &[] } else { &[OTHER] };
            assert_eq!(h.world().requested, asked, "{what}");
            assert_eq!(hotkeys(&h), 0, "{what}");
            assert!(h.world().usages().contains(&0x04), "{what}: it goes");
        }
    }
}

#[test]
fn without_the_driver_our_window_is_not_asked_for_a_layout_either() {
    for front in [OWN_WINDOW, OTHER] {
        let mut h = on(US);
        h.world().foreground = front;
        let follow = h.rt.typist.follow.clone();
        let event = event("KeyA", Some("ф"), true);
        let sendinput = fake::FakeSendInput::of(&h);
        let now = h.now;
        without_driver(
            &follow,
            h.rt.host.keyboard(),
            &sendinput,
            &event,
            Asker::Nobody,
            now,
        );
        let asked: &[usize] = if front == OWN_WINDOW { &[] } else { &[OTHER] };
        assert_eq!(h.world().requested, asked);
    }
}

#[test]
fn a_request_back_that_did_not_take_does_not_change_the_way_back() {
    let mut h = switched();
    h.world().takes_request = false;
    tap(&mut h, "KeyP", "з");
    wait(&mut h, 400);
    tap(&mut h, "KeyA", "ф");
    h.run();
    assert_eq!((hotkeys(&h), totals(&h).by_hotkey), (1, 1));
    assert_eq!(h.world().focused, RU);
    // On US again: Russian is still where it began.
    let mut again = h;
    let h = &mut again;
    tap(h, "KeyA", "a");
    h.run();
    wait(h, 50);
    assert_eq!(h.world().focused, US);
    h.world().takes_request = true;
    assert_eq!(requests_at_end(h), [RU]);

    let mut h = switched();
    h.world().takes_request = false;
    tap(&mut h, "KeyP", "з");
    wait(&mut h, 400);
    tap(&mut h, "KeyA", "ф");
    h.run();
    assert_eq!(
        requests_at_end(&mut h),
        [],
        "it is on Russian: back already"
    );
}

#[test]
fn a_chord_whose_report_failed_is_not_ours() {
    let mut h = refusing(RU);
    h.world().hotkey_works = false;
    // Alt, then Alt+Shift.
    h.world().failures = [false, true].into();
    down(&mut h, "KeyP", "p");
    h.run();
    nothing_held(&h);
    h.world().focused = US;
    h.world().request_refused = false;
    assert_eq!(requests_at_end(&mut h), [], "the person's own US stays");
}

#[test]
fn an_unreadable_layout_before_the_hotkey_is_the_one_it_was() {
    let mut h = refusing(RU);
    h.world().hotkey_works = false;
    down(&mut h, "KeyP", "p");
    h.world().layout_unreadable = true;
    h.at(45);
    h.world().layout_unreadable = false;
    h.run();
    assert_eq!((hotkeys(&h), totals(&h).unchanged), (1, 1), "pressed once");
    assert_eq!(typed(&h), "з");
}

#[test]
fn the_language_hotkey_is_said_once_at_the_sessions_start() {
    let log = logged(|| {
        let mut h = refusing(RU);
        for (code, name) in [("KeyP", "p"), ("KeyA", "ф"), ("KeyS", "s")] {
            tap(&mut h, code, name);
            h.run();
        }
        // Changed meanwhile: read, not said.
        h.world().hotkey = LanguageHotkey::Off;
        tap(&mut h, "KeyD", "в");
        h.run();
        assert_eq!((hotkeys(&h), totals(&h).no_hotkey), (3, 1));
    });
    let said: Vec<_> = log.lines().filter(|l| l.contains("hotkey")).collect();
    assert_eq!(said.len(), 1, "{log}");
    assert!(said[0].contains("the PC's language hotkey") && log.starts_with(said[0]));
}

#[test]
fn the_layout_is_put_back_when_our_switch_back_did_not_land() {
    // The chord back, dropped as the window changed.
    let mut h = refusing(US);
    tap(&mut h, "KeyA", "ф");
    h.run();
    assert_eq!(h.world().focused, RU);
    h.world().hotkey_works = false;
    down(&mut h, "KeyA", "a");
    // Alt at 0, Alt+Shift at 10 ms.
    wait(&mut h, 15);
    assert_eq!(hotkeys(&h), 2, "the chord is down");
    h.world().foreground = OTHER;
    h.run();
    nothing_held(&h);
    assert_eq!((typed(&h).as_str(), h.world().focused), ("ф", RU));
    h.world().request_refused = false;
    assert_eq!(requests_at_end(&mut h), [US]);
    wait(&mut h, 50);
    assert_eq!(h.world().focused, US);

    // A request back that the window did not take, noticed or not yet.
    for ms in [50, 400] {
        let mut h = on(US);
        tap(&mut h, "KeyA", "ф");
        wait(&mut h, 50);
        h.world().takes_request = false;
        tap(&mut h, "KeyA", "a");
        wait(&mut h, ms);
        assert_eq!((asked(&h), h.world().focused), (2, RU));
        assert_eq!(requests_at_end(&mut h), [US], "{ms} ms");
    }

    // A third layout, chosen by a person meanwhile.
    let mut h = on(US);
    tap(&mut h, "KeyA", "ф");
    wait(&mut h, 50);
    h.world().takes_request = false;
    tap(&mut h, "KeyA", "a");
    wait(&mut h, 400);
    h.world().focused = DE;
    assert_eq!(requests_at_end(&mut h), []);
}
