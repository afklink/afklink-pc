//! A letter no layout of the PC has: its key waits for the language, those after it behind it, and the
//! windows go back in the end. Windows' part is played by hand ([`arrives`]).

use std::cell::Cell;

mod queue;

use super::super::super::language::table::{all, get, LayoutId};
use super::super::super::language::{
    keeper, Languages, NotPut, Results, Standing, Task, PUT_LIMIT,
};
use super::super::super::waiting::{self, Waiting};
use super::super::super::{type_without_driver, GoingBack, Own};
use super::super::WayBack;
use super::*;

const UK_ENHANCED: LayoutId = LayoutId(0x0002_0422);
const BELARUSIAN: LayoutId = LayoutId(0x0000_0423);
/// As Windows gave it on the PC measured: not to be computed.
const PUT: Hkl = Hkl(0xF0A8_0422);
/// One to be replaced: Russian on a PC without it.
const PUT_FIRST: Hkl = RU;
const LIMIT: u64 = PUT_LIMIT.as_millis() as u64;

/// As the agent's own guard: what may not land are presses, never releases.
struct Viewer {
    guest: bool,
    /// Its keys land.
    lands: bool,
}

impl afklink_core::traits::OwnWindows for Viewer {
    fn applies(&self) -> bool {
        false
    }

    fn is_guest(&self) -> bool {
        self.guest
    }

    fn may_land(
        &self,
        event: &InputMessage,
        _: &mut dyn afklink_core::traits::LandingWindows,
    ) -> bool {
        let releases = matches!(
            event,
            InputMessage::Key { d: 0, .. } | InputMessage::Up { .. }
        );
        self.lands || releases
    }
}

fn viewer_who(guest: bool, lands: bool) -> Own {
    Own {
        guard: Some(Arc::new(Viewer { guest, lands })),
        game: None,
    }
}

fn viewer(guest: bool) -> Own {
    viewer_who(guest, true)
}

/// The PC's owner types, and languages are put on this PC.
fn owner_on(layouts: Vec<FakeLayout>, focused: Hkl) -> (Harness, Arc<Languages>) {
    let mut h = Harness::with(layouts, focused);
    let languages = Arc::<Languages>::default();
    languages.kept(Ok(()), Box::new(|| {}));
    {
        let mut follow = lock(&h.rt.typist.follow);
        follow.languages = Arc::clone(&languages);
        follow.begin(&mut fake::FakeKeyboard::of(&h), h.now);
    }
    h.rt.kept_by(viewer(false));
    (h, languages)
}

fn owner(focused: Hkl) -> (Harness, Arc<Languages>) {
    owner_on(vec![us(), ru()], focused)
}

/// Windows has put what was ordered: which layout.
fn arrives(h: &Harness, languages: &Languages) -> LayoutId {
    arrives_as(h, languages, PUT)
}

fn arrives_as(h: &Harness, languages: &Languages, hkl: Hkl) -> LayoutId {
    let Some(Task::Put(order)) = languages.next() else {
        panic!("nothing is ordered");
    };
    let mut w = h.world();
    w.layouts.retain(|l| l.hkl != PUT);
    let layout = get(order.layout).unwrap();
    w.layouts.push(FakeLayout::of_table(layout, hkl));
    let knows = w.learns_after.map(|after| w.now + after);
    w.learning.push((hkl, knows));
    drop(w);
    let standing = Standing {
        layout: order.layout,
        hkl,
    };
    languages.answered(order, Ok(standing));
    order.layout
}

/// Ukrainian stands, by a first letter.
fn ukrainian_stands(h: &mut Harness, languages: &Languages) {
    down(h, "KeyS", "і");
    assert_eq!(arrives(h, languages), UK_ENHANCED);
    h.run();
    wait(h, 40);
    up(h, "KeyS");
    assert_eq!(typed(h), "і");
}

#[test]
fn the_first_letter_waits_for_its_language_and_the_rest_behind_it() {
    let (mut h, languages) = owner(RU);
    tap(&mut h, "KeyG", "п");
    down(&mut h, "KeyS", "і");
    wait(&mut h, 20);
    up(&mut h, "KeyS");
    tap(&mut h, "Quote", "є");
    down(&mut h, "Enter", "Enter");
    up(&mut h, "Enter");
    assert_eq!(typed(&h), "п", "nothing overtakes it");
    wait(&mut h, 60);
    assert_eq!(typed(&h), "п");
    assert_eq!(arrives(&h, &languages), UK_ENHANCED);
    h.run();
    assert_eq!(typed(&h), "піє");
    tap(&mut h, "BracketRight", "ї");
    assert_eq!(typed(&h), "піїє".replace("їє", "єї"));
    assert_eq!(hotkeys(&h), 0);
    nothing_held(&h);
    let counts = lock(&h.rt.typist.follow).counts().unwrap();
    assert_eq!(
        (counts.lang_put, counts.lang_late, counts.lang_not_put),
        (1, 0, 0)
    );
    assert_eq!(counts.no_layout, 0);
}

#[test]
fn whatever_letter_comes_first() {
    for (code, small, capital) in [
        ("KeyS", "і", "І"),
        ("Quote", "є", "Є"),
        ("BracketRight", "ї", "Ї"),
    ] {
        for caps in [false, true] {
            // With Caps Lock on the PC, too.
            let (mut h, languages) = owner(RU);
            end(&mut h);
            h.world().caps = caps;
            lock(&h.rt.typist.follow).begin(&mut fake::FakeKeyboard::of(&h), h.now);
            down(&mut h, "ShiftLeft", "Shift");
            down(&mut h, code, capital);
            arrives(&h, &languages);
            h.run();
            up(&mut h, code);
            up(&mut h, "ShiftLeft");
            tap(&mut h, code, small);
            h.run();
            assert_eq!(typed(&h), format!("{capital}{small}"), "{caps}");
        }
    }
}

#[test]
fn a_window_that_takes_no_request_is_moved_by_the_hotkey_in_the_same_time() {
    let (mut h, languages) = owner(RU);
    h.world().request_refused = true;
    down(&mut h, "KeyS", "і");
    up(&mut h, "KeyS");
    tap(&mut h, "Quote", "є");
    wait(&mut h, 50);
    arrives(&h, &languages);
    let done = h.run();
    assert_eq!(typed(&h), "іє");
    assert!(hotkeys(&h) > 0 && done < LIMIT, "{done}");
    nothing_held(&h);

    // One that takes it for show.
    let (mut h, languages) = owner(RU);
    h.world().takes_request = false;
    down(&mut h, "KeyS", "і");
    arrives(&h, &languages);
    let done = h.run();
    assert_eq!(typed(&h), "і");
    assert!(hotkeys(&h) > 0 && done < LIMIT, "{done}");
}

/// The owner at a window with administrator rights: it refuses the request, learns of a layout just put
/// only `learns_after`, and has Windows' list with the new language at `place`.
struct Admin {
    h: Harness,
    languages: Arc<Languages>,
    place: usize,
}

impl Admin {
    fn new(layouts: Vec<FakeLayout>, focused: Hkl, place: usize, learns: Option<u64>) -> Self {
        let (h, languages) = owner_on(layouts, focused);
        h.world().request_refused = true;
        h.world().learns_after = learns.map(Duration::from_millis);
        Self {
            h,
            languages,
            place,
        }
    }

    /// Windows puts it, 50 ms after the letter.
    fn arrives(&mut self) {
        self.arrives_after(50);
    }

    fn arrives_after(&mut self, ms: u64) {
        wait(&mut self.h, ms);
        arrives(&self.h, &self.languages);
        let mut w = self.h.world();
        let new = w.layouts.pop().unwrap();
        w.layouts.insert(self.place, new);
    }

    fn at_ms(&self) -> u64 {
        u64::try_from(self.h.now.duration_since(self.h.world().t0).as_millis()).unwrap()
    }
}

/// The presses of the hotkey, each as when it began and when it was over.
fn presses(h: &Harness) -> Vec<(u64, u64)> {
    let mut all: Vec<(u64, u64)> = Vec::new();
    let mut began = None;
    for (at, mods, _) in h.world().keyboard_reports() {
        // Left Alt or left Ctrl.
        if mods & 0x05 != 0 {
            began.get_or_insert(at);
        } else if let Some(began) = began.take() {
            all.push((began, at));
        }
    }
    all
}

/// Measured (s14): English in front, Russian first of the list, the new one between them.
#[test]
fn a_window_that_learns_of_the_language_late_is_pressed_on() {
    for hotkey in [LanguageHotkey::AltShift, LanguageHotkey::CtrlShift] {
        let mut pc = Admin::new(vec![ru(), us()], US, 1, Some(500));
        pc.h.world().hotkey = hotkey;
        down(&mut pc.h, "KeyS", "і");
        pc.arrives();
        // Typed meanwhile.
        up(&mut pc.h, "KeyS");
        tap(&mut pc.h, "Quote", "є");
        down(&mut pc.h, "Enter", "Enter");
        up(&mut pc.h, "Enter");
        let done = pc.h.run();
        assert_eq!(typed(&pc.h), "іє", "{hotkey:?}");
        let last = pc.h.world().usages().pop();
        assert_eq!(last, Some(0x28), "Enter after them");
        assert_eq!(pc.h.world().focused, PUT);
        assert!(done < LIMIT, "{done}");
        let all = presses(&pc.h);
        assert!(all.len() > 3, "{all:?}");
        for two in all.windows(2) {
            assert_eq!(two[1].0 - two[0].1, 120, "{all:?}");
        }
        let t = totals(&pc.h);
        assert_eq!((t.by_hotkey, t.lang_late, t.lang_wrong), (1, 0, 0));
        nothing_held(&pc.h);
        // And back, at the end.
        let way = way_back(&mut pc.h).unwrap();
        go_back(&mut pc.h, way);
        assert_eq!(pc.h.world().focused, US, "{hotkey:?}");
        nothing_held(&pc.h);
    }
}

/// The person's layouts: with the new one two, three and four.
const LISTS: [fn() -> Vec<FakeLayout>; 5] = [
    || vec![us()],
    || vec![us(), ru()],
    || vec![ru(), us()],
    || vec![ru(), fake::de(), us()],
    || vec![us(), ru(), fake::de()],
];

/// Two, three and four layouts with the new one, wherever it is in the person's list, whenever the window
/// learns of it: the first letter is right, or as it is with the window on the layout it had.
#[test]
fn a_window_is_on_the_language_or_on_the_layout_it_had() {
    let learns = (0..150).map(|n| Some(n * 10)).chain([None]);
    for after in learns {
        for list in LISTS {
            for from in list().iter().map(|l| l.hkl).filter(|&hkl| hkl != DE) {
                for place in 0..=list().len() {
                    let what = format!("{after:?}, {} and it at {place}, {from:?}", list().len());
                    let mut pc = Admin::new(list(), from, place, after);
                    down(&mut pc.h, "KeyS", "і");
                    pc.arrives();
                    up(&mut pc.h, "KeyS");
                    let done = pc.h.run();
                    let reached = pc.h.world().focused == PUT;
                    let as_is = if from == US { "s" } else { "ы" };
                    assert_eq!(typed(&pc.h), if reached { "і" } else { as_is }, "{what}");
                    let late = u32::from(!reached);
                    let t = totals(&pc.h);
                    assert_eq!((t.lang_late, t.lang_wrong), (late, late), "{what}");
                    assert_eq!(t.same_language, 0, "{what}");
                    if !reached {
                        assert_eq!(pc.h.world().focused, from, "{what}");
                    }
                    // One round more than a window that knew it at once would need.
                    let round = 170 * (list().len() as u64 + 1);
                    if after.is_some_and(|after| 50 + after + round < LIMIT) {
                        assert!(reached, "{what}");
                    }
                    if after.is_none() {
                        assert!(!reached, "{what}");
                    }
                    let known = list().len() as u64 + 1;
                    assert!(done < LIMIT + known * 80 + 100, "{what}: {done}");
                    nothing_held(&pc.h);
                }
            }
        }
    }
}

/// The last press before the deadline is waited for as every other: a game reads its messages once a frame.
#[test]
fn a_window_slow_to_show_a_press_is_not_left_on_a_third_layout() {
    for delay in [0, 8, 12, 20, 33, 50, 100] {
        for learns in (300..1_050).step_by(10).map(Some).chain([None]) {
            // Put at another moment, the deadline falls at another of the presses.
            for put in (0..170).step_by(10) {
                let what = format!("shown after {delay}, learnt after {learns:?}, put at {put}");
                let mut pc = Admin::new(vec![ru(), us()], US, 1, learns);
                pc.h.world().hotkey_delay = Duration::from_millis(delay);
                down(&mut pc.h, "KeyS", "і");
                wait(&mut pc.h, put);
                pc.arrives();
                let done = pc.h.run();
                assert!(done < LIMIT + 400, "{what}: {done}");
                wait(&mut pc.h, 200);
                let on = pc.h.world().focused;
                let made = if on == PUT { "і" } else { "s" };
                assert_eq!(typed(&pc.h), made, "{what}");
                assert!(on == PUT || on == US, "{what}: {on:?}");
                up(&mut pc.h, "KeyS");
                nothing_held(&pc.h);
            }
        }
    }
}

#[test]
fn a_window_that_never_learns_of_the_language_is_left_in_peace() {
    let mut pc = Admin::new(vec![ru(), us(), fake::de()], US, 1, None);
    down(&mut pc.h, "KeyS", "і");
    pc.arrives();
    up(&mut pc.h, "KeyS");
    let done = pc.h.run();
    assert!(done < LIMIT + 200, "{done}");
    assert_eq!((typed(&pc.h).as_str(), pc.h.world().focused), ("s", US));
    let all = presses(&pc.h);
    let (to, back): (Vec<(u64, u64)>, Vec<_>) = all.iter().partition(|p| p.1 < LIMIT);
    assert!(to.len() > 5 && back.len() <= 4, "{all:?}");
    assert!(to.last().unwrap().1 + 10 <= LIMIT, "seen through: {all:?}");
    // The person's own languages are switched to as ever, and by the ordinary round, though the one
    // missed has that letter too and is nearer.
    let round = |pc: &mut Admin| {
        for (code, name, on) in [("KeyG", "п", RU), ("KeyG", "g", US)] {
            let before = pc.at_ms();
            tap(&mut pc.h, code, name);
            pc.h.run();
            assert!(pc.at_ms() - before < 400);
            assert_eq!(pc.h.world().focused, on);
        }
    };
    pc.h.world().layouts.swap(0, 1);
    round(&mut pc);
    assert_eq!(typed(&pc.h), "sпg");
    // The same letter: once more, with a time of its own.
    let (before, pressed) = (pc.at_ms(), presses(&pc.h).len());
    tap(&mut pc.h, "KeyS", "і");
    pc.h.run();
    let took = pc.at_ms() - before;
    assert!((LIMIT - 200..LIMIT + 200).contains(&took), "{took}");
    assert!(presses(&pc.h).len() > pressed + 5);
    assert_eq!((typed(&pc.h).as_str(), pc.h.world().focused), ("sпgs", US));
    // Then it waits for nothing, and presses nothing.
    for made in ["sпgss", "sпgsss"] {
        let (before, pressed) = (pc.at_ms(), presses(&pc.h).len());
        down(&mut pc.h, "KeyS", "і");
        assert_eq!(typed(&pc.h), made);
        assert_eq!((pc.at_ms(), presses(&pc.h).len()), (before, pressed));
        wait(&mut pc.h, 40);
        up(&mut pc.h, "KeyS");
    }
    round(&mut pc);
    assert_eq!(typed(&pc.h), "sпgsssпg");
    let t = totals(&pc.h);
    assert_eq!((t.lang_late, t.lang_wrong), (1, 1));
    assert_eq!((t.not_switched, t.same_language), (0, 0));
    // Another window is asked.
    pc.h.world().foreground = OTHER;
    pc.h.world().learning.clear();
    wait(&mut pc.h, 40);
    tap(&mut pc.h, "KeyS", "і");
    pc.h.run();
    assert_eq!(typed(&pc.h), "sпgsssпgі");
    assert_eq!(totals(&pc.h).lang_wrong, 1, "not there");

    // The layout it had is gone meanwhile: one round, and no more.
    let mut pc = Admin::new(vec![ru(), us(), fake::de()], US, 1, None);
    down(&mut pc.h, "KeyS", "і");
    pc.arrives();
    up(&mut pc.h, "KeyS");
    pc.h.world().learning.push((US, None));
    let done = pc.h.run();
    assert!(done < LIMIT + 400, "{done}");
    let all = presses(&pc.h);
    let back = all.iter().filter(|p| p.0 >= LIMIT - 60).count();
    assert!((1..=4).contains(&back), "{all:?}");
    nothing_held(&pc.h);

    // The session's end finds such a window as it was, and leaves it so.
    let mut pc = Admin::new(vec![ru(), us()], US, 1, None);
    down(&mut pc.h, "KeyS", "і");
    pc.arrives();
    pc.h.run();
    let pressed = presses(&pc.h).len();
    assert_eq!(way_back(&mut pc.h), None);
    assert_eq!(pc.h.world().focused, US);
    assert_eq!(presses(&pc.h).len(), pressed);
}

/// The window learns at the slow end of what was measured, and the first letter may miss it: the next is
/// right, however soon it is typed.
#[test]
fn from_the_second_letter_on_the_text_is_right() {
    let mut missed = 0;
    for learns in [300, 500, 700, 800, 900, 1_000, 1_040] {
        for put in [0, 100, 200] {
            for list in LISTS {
                for from in list().iter().map(|l| l.hkl).filter(|&hkl| hkl != DE) {
                    for place in 0..=list().len() {
                        // After the first was pressed, or after it was typed on the PC.
                        for (gap, typed_first) in [0, 300, 900, 5_000]
                            .into_iter()
                            .flat_map(|gap| [(gap, false), (gap, true)])
                        {
                            let what = format!(
                                "learnt after {learns}, put at {put}, {} and it at {place}, \
                                 {from:?}, {gap} after, {typed_first}",
                                list().len()
                            );
                            let mut pc = Admin::new(list(), from, place, Some(learns));
                            down(&mut pc.h, "KeyS", "і");
                            pc.arrives_after(put);
                            up(&mut pc.h, "KeyS");
                            if typed_first {
                                pc.h.run();
                            }
                            wait(&mut pc.h, gap);
                            down(&mut pc.h, "Quote", "є");
                            up(&mut pc.h, "Quote");
                            down(&mut pc.h, "KeyS", "і");
                            up(&mut pc.h, "KeyS");
                            pc.h.run();
                            let made = typed(&pc.h);
                            let first = made.chars().next().unwrap();
                            assert_eq!(&made[first.len_utf8()..], "єі", "{what}");
                            let t = totals(&pc.h);
                            let late = u32::from(first != 'і');
                            assert_eq!((t.lang_late, t.lang_wrong), (late, late), "{what}");
                            assert_eq!((t.by_hotkey, t.not_switched), (1, 0), "{what}");
                            missed += late;
                            nothing_held(&pc.h);
                        }
                    }
                }
            }
        }
    }
    assert!(missed > 500, "{missed}");

    // Reached, it is a layout like the others: a letter Russian has too goes back to it.
    let mut pc = Admin::new(vec![ru(), us()], US, 1, Some(1_040));
    down(&mut pc.h, "KeyS", "і");
    pc.arrives_after(200);
    up(&mut pc.h, "KeyS");
    for (code, name) in [("KeyS", "і"), ("KeyG", "g"), ("KeyG", "п")] {
        tap(&mut pc.h, code, name);
    }
    pc.h.run();
    assert_eq!((typed(&pc.h).as_str(), pc.h.world().focused), ("sіgп", PUT));
}

/// The language stands and the window has not learnt of it: the first letter's presses were dropped, or
/// it was put with no time left. An ordinary switch to it misses at once, and stops nothing else.
#[test]
fn an_ordinary_switch_that_misses_the_language_is_the_first_miss() {
    for learns in [300, 700, 1_040] {
        for list in LISTS {
            for place in 0..=list().len() {
                for gap in [0, 300, 900] {
                    let what = format!(
                        "learnt after {learns}, {} and it at {place}, {gap} after",
                        list().len()
                    );
                    let mut pc = Admin::new(list(), US, place, Some(learns));
                    down(&mut pc.h, "KeyS", "і");
                    pc.arrives();
                    wait(&mut pc.h, 30);
                    pc.h.release_all();
                    wait(&mut pc.h, gap);
                    for (code, name) in [("KeyS", "і"), ("KeyS", "і"), ("Quote", "є")] {
                        down(&mut pc.h, code, name);
                        up(&mut pc.h, code);
                    }
                    pc.h.run();
                    let made = typed(&pc.h);
                    let first = made.chars().next().unwrap();
                    assert_eq!(&made[first.len_utf8()..], "іє", "{what}");
                    let t = totals(&pc.h);
                    let wrong = u32::from(first != 'і');
                    assert_eq!((t.lang_late, t.lang_wrong), (0, wrong), "{what}");
                    assert_eq!(t.not_switched, 0, "{what}");
                    if gap == 0 && learns > 300 {
                        assert_eq!(wrong, 1, "{what}");
                    }
                    nothing_held(&pc.h);

                    // Put with no time for a press.
                    let mut pc = Admin::new(list(), US, place, Some(learns));
                    down(&mut pc.h, "KeyS", "і");
                    pc.arrives_after(LIMIT - 30);
                    up(&mut pc.h, "KeyS");
                    pc.h.run();
                    assert_eq!(typed(&pc.h), "s", "{what}");
                    wait(&mut pc.h, gap);
                    for _ in 0..2 {
                        tap(&mut pc.h, "KeyS", "і");
                    }
                    pc.h.run();
                    assert_eq!(typed(&pc.h), "sіі", "{what}");
                    let t = totals(&pc.h);
                    assert_eq!((t.lang_late, t.lang_wrong), (1, 0), "{what}");
                }
            }
        }
    }

    // It never learns: two tries, and the person's own are switched to all along.
    let mut pc = Admin::new(vec![ru(), us()], US, 1, None);
    down(&mut pc.h, "KeyS", "і");
    pc.arrives();
    wait(&mut pc.h, 30);
    pc.h.release_all();
    let mut pressed = Vec::new();
    for _ in 0..4 {
        tap(&mut pc.h, "KeyG", "g");
        pc.h.run();
        assert_eq!(pc.h.world().focused, US);
        let before = presses(&pc.h).len();
        tap(&mut pc.h, "KeyS", "і");
        pc.h.run();
        pressed.push(presses(&pc.h).len() - before);
    }
    assert!(pressed[0] == 3 && pressed[1] > 5, "{pressed:?}");
    assert_eq!(pressed[2..], [0, 0]);
    let t = totals(&pc.h);
    assert_eq!((t.lang_wrong, t.lang_late, t.not_switched), (1, 1, 0));
    // By the first try the window was left on Russian.
    assert_eq!(typed(&pc.h), "gыgsgsgs");
}

/// The second switch takes as long as the first: it is for its field alone, and dropped it leaves
/// nothing for the next letter.
#[test]
fn the_second_switch_stops_with_the_field() {
    let field: fn(&mut Harness) = |h| h.world().focus_window = 2;
    let let_go: fn(&mut Harness) = |h| h.release_all();
    for leaves in [field, let_go] {
        for ms in (0..1_100).step_by(50) {
            let mut pc = Admin::new(vec![ru(), us()], US, 1, None);
            down(&mut pc.h, "KeyS", "і");
            pc.arrives();
            up(&mut pc.h, "KeyS");
            pc.h.run();
            wait(&mut pc.h, 100);
            down(&mut pc.h, "KeyS", "і");
            wait(&mut pc.h, ms);
            leaves(&mut pc.h);
            let before = pc.h.world().keyboard_reports().len();
            pc.h.run();
            let after = pc.h.world().keyboard_reports().split_off(before);
            assert!(
                after.iter().all(|(_, m, k)| *m == 0 && k.is_empty()),
                "{ms}: {after:?}"
            );
            assert_eq!(typed(&pc.h), "s", "{ms}");
            nothing_held(&pc.h);
            // It was no miss: the language is reached for still.
            pc.h.world().learning.clear();
            tap(&mut pc.h, "KeyS", "і");
            pc.h.run();
            assert_eq!(typed(&pc.h), "sі", "{ms}");
        }
    }
}

/// With no hotkey to press nothing was missed: the window is left alone, as ever.
#[test]
fn no_hotkey_is_no_miss() {
    let mut pc = Admin::new(vec![ru(), us()], US, 1, Some(0));
    down(&mut pc.h, "KeyS", "і");
    pc.arrives();
    up(&mut pc.h, "KeyS");
    pc.h.run();
    pc.h.world().hotkey = LanguageHotkey::Off;
    pc.h.world().foreground = OTHER;
    pc.h.world().focused = US;
    wait(&mut pc.h, 40);
    for _ in 0..3 {
        tap(&mut pc.h, "KeyS", "і");
    }
    pc.h.run();
    assert_eq!(typed(&pc.h), "іsss");
    let t = totals(&pc.h);
    assert_eq!((t.no_hotkey, t.lang_wrong), (1, 0));
}

/// Put too late for a press to be seen through: none begins, and the window may still be switched.
#[test]
fn no_press_begins_that_has_no_time() {
    for (left, shift, pressed) in [
        (30, false, 0),
        (55, false, 0),
        (65, false, 1),
        // The viewer's Shift goes up first, and that takes a time too.
        (65, true, 0),
    ] {
        let mut pc = Admin::new(vec![ru(), us()], US, 1, None);
        if shift {
            down(&mut pc.h, "ShiftLeft", "Shift");
        }
        down(&mut pc.h, "KeyS", if shift { "І" } else { "і" });
        wait(&mut pc.h, LIMIT - left - 50);
        pc.arrives();
        let done = pc.h.run();
        let over = presses(&pc.h);
        let in_time = over.iter().filter(|p| p.0 < LIMIT).count();
        assert_eq!(in_time, pressed, "{left} ms left: {over:?}");
        assert!(done < LIMIT + 300, "{done}");
        assert_eq!(pc.h.world().focused, US);
        let t = totals(&pc.h);
        assert_eq!((t.lang_late, t.lang_wrong), (1, pressed as u32));
    }
    // The round back leads over the language, known by now: the letter is right, a little late.
    let mut pc = Admin::new(vec![ru(), us()], US, 1, Some(0));
    down(&mut pc.h, "KeyS", "і");
    wait(&mut pc.h, LIMIT - 75 - 50);
    pc.arrives();
    let done = pc.h.run();
    assert!(done < LIMIT + 150, "{done}");
    assert_eq!((typed(&pc.h).as_str(), presses(&pc.h).len()), ("і", 2));
    assert_eq!(totals(&pc.h).lang_late, 0);
}

/// At every moment of the presses and of the way back: another window, another field, or everything let
/// go. Nothing is pressed after it, and nothing stays down.
#[test]
fn the_presses_stop_with_the_window() {
    let window: fn(&mut Harness) = |h| h.world().foreground = OTHER;
    let field: fn(&mut Harness) = |h| h.world().focus_window = 2;
    let let_go: fn(&mut Harness) = |h| h.release_all();
    for leaves in [window, field, let_go] {
        let mut stopped = 0;
        for ms in (0..1_400).step_by(7) {
            let mut pc = Admin::new(vec![ru(), us()], US, 1, None);
            down(&mut pc.h, "ShiftLeft", "Shift");
            down(&mut pc.h, "KeyS", "І");
            pc.arrives();
            wait(&mut pc.h, ms);
            if !pc.h.rt.typist.has_work() {
                continue;
            }
            stopped += 1;
            leaves(&mut pc.h);
            let before = pc.h.world().keyboard_reports().len();
            pc.h.run();
            let after = pc.h.world().keyboard_reports().split_off(before);
            assert!(
                after.iter().all(|(_, m, k)| *m == 0 && k.is_empty()),
                "{ms}: {after:?}"
            );
            assert_eq!(typed(&pc.h), "");
            nothing_held(&pc.h);
        }
        assert!(stopped > 150, "{stopped}");
    }
}

#[test]
fn what_is_held_is_no_part_of_the_presses() {
    // A capital: the viewer's Shift is up for the hotkey and down again for the letter.
    for (learns, made) in [(Some(300), "І"), (None, "S")] {
        let mut pc = Admin::new(vec![ru(), us()], US, 1, learns);
        down(&mut pc.h, "ShiftLeft", "Shift");
        down(&mut pc.h, "KeyS", "І");
        pc.arrives();
        pc.h.run();
        assert_eq!(typed(&pc.h), made);
        assert_eq!(pc.h.world().keyboard_reports().pop().unwrap().1, LSHIFT);
        wait(&mut pc.h, 40);
        up(&mut pc.h, "KeyS");
        up(&mut pc.h, "ShiftLeft");
        pc.h.run();
        nothing_held(&pc.h);
    }
    // W pressed meanwhile goes after the letter.
    let mut pc = Admin::new(vec![ru(), us()], US, 1, Some(300));
    down(&mut pc.h, "KeyS", "і");
    pc.arrives();
    down(&mut pc.h, "KeyW", "ц");
    pc.h.run();
    assert_eq!(typed(&pc.h), "іц");
    assert_eq!(
        pc.h.world().keyboard_reports().pop().unwrap().2,
        [0x16, 0x1A]
    );

    // W held before: no hotkey can be pressed alone. Where only it would do, nothing is put.
    let mut pc = Admin::new(vec![ru(), us()], US, 1, Some(300));
    down(&mut pc.h, "KeyW", "w");
    wait(&mut pc.h, 60);
    down(&mut pc.h, "KeyS", "і");
    assert_eq!(typed(&pc.h), "ws", "at once");
    assert!(pc.languages.next().is_none());
    // And where the request was only taken for show, the letter goes as it is, W down all along.
    let mut pc = Admin::new(vec![ru(), us()], US, 1, Some(300));
    pc.h.world().request_refused = false;
    pc.h.world().takes_request = false;
    down(&mut pc.h, "KeyW", "w");
    wait(&mut pc.h, 60);
    down(&mut pc.h, "KeyS", "і");
    pc.arrives();
    let done = pc.h.run();
    assert!(done < 600, "{done}");
    assert_eq!(typed(&pc.h), "ws");
    assert_eq!(presses(&pc.h), []);
    let reports = pc.h.world().keyboard_reports();
    assert!(reports.iter().all(|(_, _, keys)| keys.contains(&0x1A)));
}

/// The person's layout is no news to the window: the way back goes by the round it knows, as before.
#[test]
fn the_way_back_presses_no_slower() {
    for from in [US, RU] {
        let mut pc = Admin::new(vec![fake::de(), us(), ru()], from, 3, Some(0));
        down(&mut pc.h, "KeyS", "і");
        pc.arrives();
        pc.h.run();
        wait(&mut pc.h, 40);
        up(&mut pc.h, "KeyS");
        assert_eq!(typed(&pc.h), "і");
        let way = way_back(&mut pc.h).unwrap();
        let started = pc.h.world().now;
        let pressed = presses(&pc.h).len();
        go_back(&mut pc.h, way);
        assert_eq!(pc.h.world().focused, from);
        assert!(pc.h.world().now - started < Duration::from_millis(300));
        assert!(presses(&pc.h).len() - pressed <= 3);
        nothing_held(&pc.h);
    }
}

/// One line, and only when the connection ends.
#[test]
fn the_log_says_how_a_window_was_taken_to_the_language() {
    let line = "a window taken to it by the language hotkey";
    let let_go: fn(&mut Harness) = |h| h.release_all();
    let nothing: fn(&mut Harness) = |_| {};
    for (learns, does, came) in [
        (Some(500), nothing, "the language"),
        (None, nothing, "not in time: on the layout it had"),
        (None, let_go, "dropped"),
    ] {
        let mut ends = String::new();
        let typing = logged(|| {
            let mut pc = Admin::new(vec![ru(), us()], US, 1, learns);
            down(&mut pc.h, "KeyS", "і");
            pc.arrives();
            wait(&mut pc.h, 300);
            does(&mut pc.h);
            pc.h.run();
            ends = logged(|| {
                way_back(&mut pc.h);
            });
        });
        assert!(!typing.contains(line), "{typing}");
        assert_eq!(ends.matches(line).count(), 1, "{ends}");
        assert!(ends.contains(&format!("came=\"{came}\"")), "{ends}");
        assert!(
            !ends.contains("presses=0") && ends.contains("ms="),
            "{ends}"
        );
        for named in ["0422", "0419", "0409", "і"] {
            assert!(!ends.contains(named), "{named:?}: {ends}");
        }
    }
}

#[test]
fn the_wait_ends_and_the_keys_go_as_they_are() {
    // Windows never answers.
    let (mut h, languages) = owner(RU);
    down(&mut h, "KeyS", "і");
    up(&mut h, "KeyS");
    tap(&mut h, "KeyG", "п");
    wait(&mut h, LIMIT - 60);
    assert_eq!(typed(&h), "");
    let done = h.run();
    assert!((LIMIT..LIMIT + 200).contains(&done), "{done}");
    assert_eq!(typed(&h), "ып", "in order, as on the layout there is");
    assert_eq!(totals(&h).lang_late, 1);
    // The next letter waits for nothing.
    down(&mut h, "Quote", "є");
    assert_eq!(typed(&h), "ыпэ");
    drop(languages);

    // It comes too late for the hotkey to do its part.
    let (mut h, languages) = owner(RU);
    h.world().request_refused = true;
    h.world().hotkey_works = false;
    down(&mut h, "KeyS", "і");
    wait(&mut h, LIMIT - 100);
    arrives(&h, &languages);
    let done = h.run();
    assert!((LIMIT..LIMIT + 200).contains(&done), "{done}");
    assert_eq!(typed(&h), "ы");
    assert_eq!(totals(&h).lang_late, 1);
    wait(&mut h, 40);
    up(&mut h, "KeyS");
    nothing_held(&h);

    // Windows refused.
    let (mut h, languages) = owner(RU);
    down(&mut h, "KeyS", "і");
    let Some(Task::Put(order)) = languages.next() else {
        panic!("nothing is ordered");
    };
    languages.answered(order, Err(NotPut::Failed));
    let done = h.run();
    assert!(done < 100, "{done}");
    assert_eq!(typed(&h), "ы");
    assert_eq!((totals(&h).lang_not_put, totals(&h).lang_late), (1, 0));
}

/// The connection's counts: all, and by guests' keys.
fn put_by(h: &Harness) -> (u64, u64) {
    let counts = lock(&h.rt.typist.follow).counts().unwrap();
    (counts.lang_put, counts.lang_put_guest)
}

#[test]
fn a_guests_key_puts_a_language_as_the_owners_does() {
    for guest in [true, false] {
        let (mut h, languages) = owner(RU);
        h.rt.kept_by(viewer(guest));
        down(&mut h, "KeyS", "і");
        assert_eq!(arrives(&h, &languages), UK_ENHANCED);
        h.run();
        assert_eq!(typed(&h), "і");
        assert_eq!(put_by(&h), (1, u64::from(guest)));

        let mut pc = NoDriver::new();
        pc.own = viewer(guest);
        pc.send(event("KeyS", Some("і"), true));
        arrives(&pc.h, &pc.languages);
        pc.looks(300);
        assert_eq!(typed(&pc.h), "і");
        assert_eq!(put_by(&pc.h), (1, u64::from(guest)));
    }
    // Nobody is known to have sent it.
    let (mut h, languages) = owner(RU);
    h.rt.kept_by(Own::default());
    down(&mut h, "KeyS", "і");
    assert_eq!(typed(&h), "ы", "and waits for nothing");
    assert!(languages.next().is_none());
}

/// One language for all who are connected: a guest's key puts it, the owner types on it and leaves, it
/// stands for the guest still, and the replacement is of the connection, not of each.
#[test]
fn two_viewers_have_one_language() {
    let (mut h, languages) = owner_on(vec![us()], US);
    h.rt.kept_by(viewer(true));
    down(&mut h, "KeyG", "п");
    assert_eq!(arrives(&h, &languages), LayoutId(0x0000_0419));
    h.run();
    wait(&mut h, 40);
    up(&mut h, "KeyG");
    h.rt.kept_by(viewer(false));
    tap(&mut h, "KeyA", "ф");
    down(&mut h, "KeyS", "і");
    assert_eq!(arrives(&h, &languages), UK_ENHANCED);
    h.world().focused = US;
    h.run();
    wait(&mut h, 40);
    up(&mut h, "KeyS");
    assert_eq!(put_by(&h), (2, 1));
    // The owner's session ended: nobody told the keeper, who is told of the last one.
    h.rt.kept_by(viewer(true));
    tap(&mut h, "Quote", "є");
    down(&mut h, "KeyO", "ў");
    assert!(languages.next().is_none(), "no third for the other one");
    assert!(typed(&h).starts_with("пфіє"), "{}", typed(&h));
}

#[test]
fn a_key_that_may_not_land_puts_nothing() {
    for guest in [false, true] {
        let own = viewer_who(guest, false);
        let (mut h, languages) = owner(RU);
        h.rt.kept_by(own.clone());
        tap(&mut h, "KeyS", "і");
        h.run();
        assert_eq!(typed(&h), "");
        assert!(languages.next().is_none(), "with the driver");

        let mut pc = NoDriver::new();
        pc.own = own;
        pc.send(event("KeyS", Some("і"), true));
        pc.looks(LIMIT + 100);
        assert_eq!(typed(&pc.h), "");
        assert!(pc.languages.next().is_none(), "without it");
    }
}

#[test]
fn what_puts_no_language() {
    let none = |layouts, focused, code: &str, name: &str, prepare: fn(&mut Harness)| {
        let (mut h, languages) = owner_on(layouts, focused);
        prepare(&mut h);
        down(&mut h, code, name);
        assert!(languages.next().is_none(), "{name} on {code}");
        assert!(!h.rt.typist.has_work(), "{name} waits for nothing");
    };
    let nothing: fn(&mut Harness) = |_| {};
    // A sign; a letter the PC has; a shortcut; a key held that would change.
    none(vec![us(), ru()], RU, "Digit3", "£", nothing);
    none(vec![us(), ru()], RU, "KeyA", "a", nothing);
    none(vec![us(), ru()], RU, "KeyS", "і", |h| {
        down(h, "ControlLeft", "Control")
    });
    // The window is moved by nothing.
    none(vec![us(), ru()], RU, "KeyS", "і", |h| {
        h.world().request_refused = true;
        h.world().hotkey = LanguageHotkey::Off;
    });
    // Its letters are elsewhere.
    let (mut h, languages) = owner_on(vec![fake::de(), us()], DE);
    down(&mut h, "KeyS", "і");
    assert!(languages.next().is_none());
    assert_eq!(totals(&h).lang_not_put, 1);
    assert_eq!(totals(&h).letters_move, 1);
}

#[test]
fn another_window_or_field_gets_nothing_of_what_waited() {
    let window: fn(&mut Harness) = |h| h.world().foreground = OTHER;
    let field: fn(&mut Harness) = |h| h.world().focus_window = 2;
    let let_go: fn(&mut Harness) = |h| h.release_all();
    for leaves in [window, field, let_go] {
        for came in [false, true] {
            let (mut h, languages) = owner(RU);
            down(&mut h, "KeyS", "і");
            down(&mut h, "KeyG", "п");
            wait(&mut h, 30);
            leaves(&mut h);
            if came {
                arrives(&h, &languages);
            }
            h.run();
            assert_eq!(typed(&h), "", "a password's field may be next");
            nothing_held(&h);
            // And the next key waits for nothing that is over.
            up(&mut h, "KeyS");
            up(&mut h, "KeyG");
            down(&mut h, "KeyG", "п");
            assert_eq!(typed(&h), "п");
        }
    }
}

#[test]
fn one_language_gives_way_to_a_better_one_once() {
    // Belarusian by its first letter, then a letter only Ukrainian has.
    let (mut h, languages) = owner(RU);
    down(&mut h, "KeyO", "ў");
    assert_eq!(arrives(&h, &languages), BELARUSIAN);
    h.run();
    wait(&mut h, 40);
    up(&mut h, "KeyO");
    down(&mut h, "BracketRight", "ї");
    let second = languages.next();
    // No layout has both on these keys: the letter of before counts, and nothing is put.
    assert!(second.is_none());
    assert_eq!(totals(&h).lang_wrong, 1);

    // Russian by a letter both have, then one only Ukrainian has, on a PC with neither.
    let mut british = us();
    british.hkl = Hkl(0x0809_0809);
    let (mut h, languages) = owner_on(vec![us(), british], US);
    down(&mut h, "KeyG", "п");
    assert_eq!(arrives(&h, &languages), LayoutId(0x0000_0419));
    h.run();
    wait(&mut h, 40);
    up(&mut h, "KeyG");
    down(&mut h, "KeyS", "і");
    up(&mut h, "KeyS");
    tap(&mut h, "KeyG", "п");
    assert_eq!(typed(&h), "п");
    assert_eq!(arrives(&h, &languages), UK_ENHANCED);
    // The old one goes as the new one comes: the window is on the person's meanwhile.
    h.world().focused = US;
    h.run();
    assert_eq!(typed(&h), "піп");
    // A third is not put.
    down(&mut h, "KeyO", "ў");
    assert!(languages.next().is_none());
    assert_eq!(totals(&h).lang_wrong, 1);

    // A PC with one language, by one layout or two of it.
    for layouts in [vec![us()], vec![us(), fake::us_intl()]] {
        let (mut h, languages) = owner_on(layouts, US);
        down(&mut h, "KeyG", "п");
        assert_eq!(arrives(&h, &languages), LayoutId(0x0000_0419));
        h.run();
        assert_eq!(typed(&h), "п");
    }
}

/// `way` gone to its end, as the keeper's thread does it: the router's lock is anybody's in between.
fn go_back(h: &mut Harness, way: WayBack) {
    let mut going = GoingBack::new(way);
    while let Some(wait) = h.rt.go_way_back(&mut going) {
        assert!(
            wait <= Duration::from_millis(300),
            "{wait:?} without a look"
        );
        h.world().now += wait;
        h.now += wait;
    }
}

/// The last session's end, as the agent has it: its guard refuses from then on, and everything is let go.
fn way_back(h: &mut Harness) -> Option<WayBack> {
    h.rt.typist.own = viewer_who(false, false);
    h.release_all();
    let follow = Arc::clone(&h.rt.typist.follow);
    let now = h.now;
    let way = lock(&follow).end(h.rt.host.keyboard(), now);
    way
}

#[test]
fn the_window_goes_back_whoever_is_at_the_pc() {
    let (mut h, languages) = owner(RU);
    ukrainian_stands(&mut h, &languages);
    h.world().person_absent = Duration::ZERO;
    assert_eq!(h.world().focused, PUT);
    let way = way_back(&mut h).unwrap();
    assert!(way.asked);
    go_back(&mut h, way);
    assert_eq!(h.world().focused, RU);

    // By the hotkey, if it takes no request.
    let (mut h, languages) = owner(RU);
    h.world().request_refused = true;
    ukrainian_stands(&mut h, &languages);
    let way = way_back(&mut h).unwrap();
    assert!(!way.asked);
    let started = h.world().now;
    go_back(&mut h, way);
    assert_eq!(h.world().focused, RU);
    assert!(h.world().now - started < Duration::from_millis(900));
    nothing_held(&h);

    // Not one we did not move, one already elsewhere, nor our own.
    let elsewhere: fn(&mut Harness) = |h| h.world().foreground = OTHER;
    let moved: fn(&mut Harness) = |h| h.world().focused = US;
    let ours: fn(&mut Harness) = |h| h.world().foreground = OWN_WINDOW;
    for change in [elsewhere, moved, ours] {
        let (mut h, languages) = owner(RU);
        ukrainian_stands(&mut h, &languages);
        change(&mut h);
        let (asked_before, focused) = (asked(&h), h.world().focused);
        assert_eq!(way_back(&mut h), None);
        assert_eq!(asked(&h), asked_before, "nor is it asked by the way");
        assert_eq!(h.world().focused, focused);
    }
}

/// Only our own hotkey goes with it: what the viewer had waiting at the end is gone.
#[test]
fn nothing_of_a_viewers_goes_with_the_windows_way_back() {
    let (mut h, languages) = owner(RU);
    h.world().request_refused = true;
    ukrainian_stands(&mut h, &languages);
    h.button(0, true).unwrap();
    h.game_text("абв");
    down(&mut h, "KeyG", "п");
    let way = way_back(&mut h).unwrap();
    let (before, reports) = (typed(&h), h.world().keyboard_reports().len());
    go_back(&mut h, way);
    assert_eq!(h.world().focused, RU);
    assert_eq!(typed(&h), before);
    let went = h.world().keyboard_reports().split_off(reports);
    assert!(went.len() > 1, "the hotkey went");
    for (_, modifiers, keys) in went {
        // Left Alt and left Shift.
        assert!(modifiers & !0x06 == 0 && keys.is_empty());
    }
    nothing_held(&h);
}

/// To the person's layout, not to the one of ours in between.
#[test]
fn the_window_goes_back_to_what_it_had_before_our_first_switch() {
    for refused in [false, true] {
        let (mut h, languages) = owner(US);
        h.world().request_refused = refused;
        tap(&mut h, "KeyG", "п");
        h.run();
        assert_eq!(h.world().focused, RU);
        ukrainian_follows(&mut h, &languages);
        let way = way_back(&mut h).unwrap();
        go_back(&mut h, way);
        assert_eq!(h.world().focused, US, "refused: {refused}");
    }

    // The person chose another one in between: that is theirs.
    let (mut h, languages) = owner_on(vec![us(), ru(), fake::us_intl()], US);
    tap(&mut h, "KeyG", "п");
    h.run();
    h.world().focused = US_INTL;
    wait(&mut h, 400);
    ukrainian_follows(&mut h, &languages);
    let way = way_back(&mut h).unwrap();
    assert_eq!(way.switch.to, US_INTL);

    // A replacement: Windows gave the window the first of the list as the old one went.
    let (mut h, languages) = owner_on(vec![fake::us_intl(), us()], US);
    down(&mut h, "KeyG", "п");
    arrives_as(&h, &languages, PUT_FIRST);
    h.run();
    wait(&mut h, 40);
    up(&mut h, "KeyG");
    down(&mut h, "KeyS", "і");
    arrives(&h, &languages);
    h.world().layouts.retain(|l| l.hkl != PUT_FIRST);
    h.world().focused = US_INTL;
    h.run();
    assert_eq!(typed(&h), "пі");
    assert_eq!(way_back(&mut h).unwrap().switch.to, US);
}

/// Another window that was on a layout of ours before keeps its own.
#[test]
fn each_window_goes_back_to_its_own() {
    let (mut h, languages) = owner(US);
    tap(&mut h, "KeyG", "п");
    h.run();
    h.world().foreground = OTHER;
    // It was on Russian all along.
    h.world().focused = RU;
    wait(&mut h, 40);
    ukrainian_follows(&mut h, &languages);
    assert_eq!(way_back(&mut h).unwrap().switch.to, RU);
}

/// Ukrainian comes by a letter after others.
fn ukrainian_follows(h: &mut Harness, languages: &Languages) {
    down(h, "KeyS", "і");
    assert_eq!(arrives(h, languages), UK_ENHANCED);
    h.run();
    wait(h, 40);
    up(h, "KeyS");
    assert!(typed(h).ends_with('і'), "{}", typed(h));
    assert_eq!(h.world().focused, PUT);
}

#[test]
fn a_window_that_takes_the_language_after_the_time_is_brought_back_too() {
    let (mut h, languages) = owner(RU);
    h.world().request_delay = Duration::from_millis(LIMIT + 400);
    h.world().hotkey_works = false;
    down(&mut h, "KeyS", "і");
    arrives(&h, &languages);
    h.run();
    assert_ne!(h.world().focused, PUT, "the key has gone");
    wait(&mut h, 2_000);
    up(&mut h, "KeyS");
    assert_eq!(h.rt.host.keyboard().focused_layout(), Some(PUT));
    h.world().request_delay = Duration::ZERO;
    let way = way_back(&mut h).unwrap();
    assert_eq!(way.switch.to, RU);
    go_back(&mut h, way);
    assert_eq!(h.world().focused, RU);
}

/// With no driver there is no hotkey, only the request, and the same.
#[test]
fn a_window_asked_without_the_driver_is_brought_back_too() {
    let mut pc = NoDriver::new();
    pc.h.world().request_delay = Duration::from_millis(500);
    pc.send(event("KeyS", Some("і"), true));
    arrives(&pc.h, &pc.languages);
    pc.looks(LIMIT + 100);
    assert!(!pc.waiting.waits(), "the key has gone");
    wait(&mut pc.h, 600);
    assert_eq!(pc.h.rt.host.keyboard().focused_layout(), Some(PUT));
    assert_eq!(way_back(&mut pc.h).unwrap().switch.to, RU);
}

/// On Windows 10 a window that comes forward may be given the language: it had none of the person's we
/// saw, and goes to the one the PC had.
#[test]
fn a_window_first_met_on_the_language_goes_to_the_persons() {
    let (mut h, languages) = owner(RU);
    ukrainian_stands(&mut h, &languages);
    h.world().foreground = OTHER;
    wait(&mut h, 40);
    // English, then Ukrainian again: both by us.
    tap(&mut h, "KeyP", "p");
    tap(&mut h, "Quote", "є");
    assert_eq!(typed(&h), "іpє");
    assert_eq!(way_back(&mut h).unwrap().switch.to, RU);
}

/// The first letters of the languages measured, by the queue, with Shift and with Caps Lock on the PC.
#[test]
fn the_first_letters_of_the_measured_languages() {
    const KAZAKH: LayoutId = LayoutId(0x0000_043F);
    for (layout, small) in [(UK_ENHANCED, 'і'), (BELARUSIAN, 'ў'), (KAZAKH, 'ұ')] {
        let table = get(layout).unwrap();
        let (code, _) = CODES
            .iter()
            .find(|(_, scan)| table.makes(*scan, false, false) == Some(small))
            .unwrap();
        for (shift, caps) in [(false, false), (false, true), (true, false), (true, true)] {
            let (mut h, languages) = owner(RU);
            end(&mut h);
            h.world().caps = caps;
            lock(&h.rt.typist.follow).begin(&mut fake::FakeKeyboard::of(&h), h.now);
            let name = match shift {
                true => small.to_uppercase().to_string(),
                false => small.to_string(),
            };
            if shift {
                down(&mut h, "ShiftLeft", "Shift");
            }
            down(&mut h, code, &name);
            assert_eq!(arrives(&h, &languages), layout);
            h.run();
            assert_eq!(typed(&h), name, "shift {shift}, caps {caps}");
        }
    }
    // A sign alone waits for nothing; with a second one it is told.
    let (mut h, languages) = owner(US);
    down(&mut h, "ShiftLeft", "Shift");
    tap(&mut h, "Digit3", "£");
    assert_eq!(typed(&h), "#");
    assert!(languages.next().is_none());
    down(&mut h, "Backquote", "¬");
    arrives(&h, &languages);
    h.run();
    wait(&mut h, 40);
    up(&mut h, "Backquote");
    tap(&mut h, "Digit3", "£");
    assert_eq!(typed(&h), "#¬£");
}

/// The keys of those letters, and more: codes and scan codes.
const CODES: [(&str, u16); 14] = [
    ("Digit2", 0x03),
    ("Digit3", 0x04),
    ("Digit4", 0x05),
    ("Digit5", 0x06),
    ("Digit8", 0x09),
    ("Digit9", 0x0A),
    ("Digit0", 0x0B),
    ("Minus", 0x0C),
    ("Equal", 0x0D),
    ("KeyO", 0x18),
    ("BracketRight", 0x1B),
    ("KeyS", 0x1F),
    ("Quote", 0x28),
    ("KeyB", 0x30),
];

#[test]
fn results_of_before_go_with_the_counts_of_the_next_that_types() {
    let (mut h, languages) = owner(RU);
    way_back(&mut h);
    languages.end(None);
    languages.note_left();
    languages.note_persons();
    let begin = |h: &mut Harness| {
        let follow = Arc::clone(&h.rt.typist.follow);
        let now = h.now;
        lock(&follow).begin(h.rt.host.keyboard(), now);
    };
    // One that types nothing reports nothing: they wait.
    begin(&mut h);
    assert!(lock(&h.rt.typist.follow).counts().is_none());
    way_back(&mut h);
    begin(&mut h);
    tap(&mut h, "KeyG", "п");
    let counts = lock(&h.rt.typist.follow).counts().unwrap();
    assert_eq!((counts.lang_left, counts.lang_persons), (1, 1));
    way_back(&mut h);
    assert_eq!(languages.take_results(), Results::default());
}

/// Neither the languages, nor the letters, nor the time of a key.
#[test]
fn the_log_names_no_language_of_the_viewers() {
    let log = logged(|| {
        let (mut h, languages) = owner(RU);
        ukrainian_stands(&mut h, &languages);
        tap(&mut h, "Quote", "є");
        wait(&mut h, 2_000);
        let way = way_back(&mut h);
        go_back(&mut h, way.unwrap());
        // And one not put.
        let (mut h, languages) = owner(RU);
        down(&mut h, "KeyS", "і");
        let Some(Task::Put(order)) = languages.next() else {
            panic!("nothing is ordered");
        };
        languages.answered(order, Err(NotPut::Failed));
        h.run();
        way_back(&mut h);
    });
    assert!(log.contains("languages_put=1"), "{log}");
    assert!(log.contains("languages_not_put={Failed}"), "{log}");
    let lower = log.to_lowercase();
    // The person's neither.
    for named in ["0422", "00020422", "і", "є", "f0a8", "uk", "0419", "0409"] {
        assert!(!lower.contains(named), "{named:?} in the log:\n{log}");
    }
    let said = log.matches("ut in ").count();
    assert_eq!(said, 0, "while keys come nothing is said of it:\n{log}");
}

/// Nor the one that was replaced, nor one a text is typed in.
#[test]
fn the_log_names_no_language_that_was_replaced_or_typed_in() {
    let log = logged(|| {
        let (mut h, languages) = owner_on(vec![us()], US);
        down(&mut h, "KeyG", "п");
        arrives_as(&h, &languages, PUT_FIRST);
        h.run();
        wait(&mut h, 40);
        up(&mut h, "KeyG");
        down(&mut h, "KeyS", "і");
        assert_eq!(arrives(&h, &languages), UK_ENHANCED);
        h.world().layouts.retain(|l| l.hkl != PUT_FIRST);
        h.world().focused = US;
        h.run();
        wait(&mut h, 40);
        up(&mut h, "KeyS");
        assert_eq!(typed(&h), "пі");
        h.world().foreground = OTHER;
        h.world().focused = US;
        wait(&mut h, 40);
        h.inject(InputMessage::Text {
            text: "є".into(),
            game: Some(true),
        })
        .unwrap();
        h.run();
        assert_eq!(typed(&h), "піє");
        way_back(&mut h);
    });
    assert!(log.contains("the connection's"), "{log}");
    let lower = log.to_lowercase();
    for named in ["0422", "0419", "f0a8"] {
        assert!(!lower.contains(named), "{named:?} in the log:\n{log}");
    }
}

/// How many keys waited, and when they were dropped, is not said: only that some were.
#[test]
fn the_log_counts_no_keys_that_waited() {
    let type_ = |h: &mut Harness| {
        down(h, "KeyS", "і");
        up(h, "KeyS");
        for _ in 0..3 {
            tap(h, "KeyG", "п");
        }
    };
    let dropped = logged(|| {
        let (mut h, _languages) = owner(RU);
        type_(&mut h);
        h.world().focus_window = 2;
        h.run();
        assert_eq!(typed(&h), "");
        assert_eq!(totals(&h).dropped, 1);

        let mut pc = NoDriver::new();
        for _ in 0..4 {
            pc.send(event("KeyS", Some("і"), true));
            pc.send(event("KeyS", None, false));
        }
        pc.looks(20);
        pc.h.world().focus_window = 2;
        pc.looks(LIMIT);
        assert_eq!(totals(&pc.h).dropped, 1);
    });
    for said in ["drop", "events", "chars"] {
        assert!(!dropped.contains(said), "{dropped}");
    }
}

/// The same with no driver open.
struct NoDriver {
    h: Harness,
    languages: Arc<Languages>,
    waiting: Waiting,
    own: Own,
}

impl NoDriver {
    fn new() -> Self {
        Self::on(owner(RU))
    }

    fn on((h, languages): (Harness, Arc<Languages>)) -> Self {
        Self {
            h,
            languages,
            waiting: Waiting::default(),
            own: viewer(false),
        }
    }

    fn send(&mut self, event: InputMessage) {
        let h = &mut self.h;
        let follow = Arc::clone(&h.rt.typist.follow);
        let sendinput = fake::FakeSendInput::of(h);
        if self.waiting.takes(&follow, &event, &self.own) {
            return;
        }
        let (mut desk, now) = (fake::FakeDesk::of(h), h.now);
        let kb = h.rt.host.keyboard();
        let (own, waiting) = (self.own.clone(), &self.waiting);
        type_without_driver(
            &follow, waiting, kb, &sendinput, &mut desk, &own, &event, now,
        )
        .unwrap();
    }

    /// The thread's looks for so long, or until nothing waits.
    fn looks(&mut self, ms: u64) {
        let until = self.h.now + Duration::from_millis(ms);
        while self.h.now < until {
            let follow = Arc::clone(&self.h.rt.typist.follow);
            let sendinput = fake::FakeSendInput::of(&self.h);
            let mut desk = fake::FakeDesk::of(&self.h);
            let now = self.h.now;
            let kb = self.h.rt.host.keyboard();
            let at = waiting::step(&self.waiting, &follow, kb, &sendinput, &mut desk, now);
            let Some(at) = at else { return };
            self.h.now = at;
            self.h.world().now = at;
        }
    }
}

#[test]
fn without_the_driver_the_keys_wait_the_same_way() {
    let mut pc = NoDriver::new();
    pc.send(event("KeyS", Some("і"), true));
    assert!(pc.waiting.start(), "somebody has to send it");
    assert!(!pc.waiting.start(), "and one is enough");
    pc.send(event("KeyS", None, false));
    pc.send(event("Quote", Some("є"), true));
    pc.looks(50);
    assert_eq!(typed(&pc.h), "");
    arrives(&pc.h, &pc.languages);
    pc.looks(300);
    assert_eq!(typed(&pc.h), "іє");
    assert!(!pc.waiting.waits());
    pc.send(event("KeyG", Some("п"), true));
    assert_eq!(typed(&pc.h), "ієп", "at once again");

    // The time is up.
    let mut pc = NoDriver::new();
    pc.send(event("KeyS", Some("і"), true));
    pc.send(event("KeyG", Some("п"), true));
    pc.looks(LIMIT + 100);
    assert_eq!(typed(&pc.h), "ып");

    // Another field, and everything let go.
    for let_go in [false, true] {
        let mut pc = NoDriver::new();
        pc.send(event("KeyS", Some("і"), true));
        pc.send(event("KeyG", Some("п"), true));
        pc.looks(20);
        if let_go {
            pc.waiting.drop_all(&pc.h.rt.typist.follow);
        } else {
            pc.h.world().focus_window = 2;
        }
        arrives(&pc.h, &pc.languages);
        pc.looks(LIMIT);
        assert_eq!(typed(&pc.h), "", "let go: {let_go}");
        assert!(pc.h.world().sendinput_down.is_empty());
        assert!(!pc.waiting.waits());
    }
}

/// The session ends while a key that waited is on its way: that key has gone when the drop returns, and
/// nothing after it. The same if that key, instead of going, comes back to wait for a language itself.
#[test]
fn nothing_is_sent_once_what_waited_is_dropped() {
    for orders in [false, true] {
        dropped_on_its_way(orders);
    }
}

fn dropped_on_its_way(orders: bool) {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;

    /// Its keys land, once armed the S key as soon as the test says.
    struct Slow {
        armed: AtomicBool,
        at_it: Mutex<mpsc::Sender<()>>,
        go: Mutex<mpsc::Receiver<()>>,
    }
    impl afklink_core::traits::OwnWindows for Slow {
        fn applies(&self) -> bool {
            false
        }
        fn may_land(
            &self,
            event: &InputMessage,
            _: &mut dyn afklink_core::traits::LandingWindows,
        ) -> bool {
            let its = matches!(event, InputMessage::Key { d: 1, code, .. } if code == "KeyS");
            if its && self.armed.load(Ordering::SeqCst) {
                lock(&self.at_it).send(()).unwrap();
                let _ = lock(&self.go).recv_timeout(Duration::from_secs(20));
            }
            true
        }
    }
    let ((at_it, comes), (go, goes)) = (mpsc::channel(), mpsc::channel());
    let guard = Arc::new(Slow {
        armed: AtomicBool::new(false),
        at_it: Mutex::new(at_it),
        go: Mutex::new(goes),
    });
    let mut pc = NoDriver::on(match orders {
        true => owner_on(vec![us()], US),
        false => owner(RU),
    });
    pc.own = Own {
        guard: Some(guard.clone()),
        game: None,
    };
    if orders {
        // Russian comes for the first letter; the second wants Ukrainian in its place.
        pc.send(event("KeyG", Some("п"), true));
        pc.send(event("KeyG", None, false));
        arrives_as(&pc.h, &pc.languages, PUT_FIRST);
    }
    pc.send(event("KeyS", Some("і"), true));
    pc.send(event("KeyS", None, false));
    pc.send(event("KeyG", Some("п"), true));
    if orders {
        pc.looks(10);
        assert_eq!(typed(&pc.h), "", "the window is asked");
        pc.h.now += Duration::from_millis(30);
        pc.h.world().now = pc.h.now;
    }
    guard.armed.store(true, Ordering::SeqCst);
    let follow = Arc::clone(&pc.h.rt.typist.follow);
    let (h, waiting) = (&pc.h, &pc.waiting);
    let late = match orders {
        true => h.now,
        false => h.now + PUT_LIMIT + Duration::from_millis(1),
    };
    let (mut kb, sendinput, mut desk) = (
        fake::FakeKeyboard::of(h),
        fake::FakeSendInput::of(h),
        fake::FakeDesk::of(h),
    );
    let dropped = AtomicBool::new(false);
    std::thread::scope(|threads| {
        let follow = &follow;
        threads.spawn(move || {
            waiting::step(waiting, follow, &mut kb, &sendinput, &mut desk, late);
        });
        comes.recv_timeout(Duration::from_secs(20)).unwrap();
        threads.spawn(|| {
            waiting.drop_all(follow);
            dropped.store(true, Ordering::SeqCst);
        });
        std::thread::sleep(Duration::from_millis(100));
        assert!(!dropped.load(Ordering::SeqCst), "a key is on its way yet");
        go.send(()).unwrap();
    });
    guard.armed.store(false, Ordering::SeqCst);
    pc.looks(LIMIT + 100);
    let went = if orders { "п" } else { "ы" };
    assert_eq!(typed(&pc.h), went, "and the one behind it never goes");
    assert!(!pc.waiting.waits());
}

/// The viewer's own Tab among what waits leads to another field: the keys behind it are for that one.
#[test]
fn the_viewers_own_tab_takes_what_is_behind_it_along() {
    let keys = |mut send: Box<dyn FnMut(InputMessage) + '_>| {
        for (code, name) in [("KeyS", "і"), ("Tab", "Tab"), ("KeyG", "п"), ("KeyA", "ф")] {
            send(event(code, Some(name), true));
            send(event(code, None, false));
        }
    };
    let (mut h, languages) = owner(RU);
    h.world().tab_to = Some(2);
    keys(Box::new(|event| h.inject(event).unwrap()));
    arrives(&h, &languages);
    h.run();
    assert_eq!(typed(&h), "іпф");

    let mut pc = NoDriver::new();
    pc.h.world().tab_to = Some(2);
    keys(Box::new(|event| pc.send(event)));
    arrives(&pc.h, &pc.languages);
    pc.looks(300);
    assert_eq!(typed(&pc.h), "іпф");
    assert_eq!(pc.h.world().focus_window, 2);
}

/// A key down before the wait goes up during it, or it would repeat; Shift, which the waiting letter was
/// typed with, does not, nor a key pressed again behind it.
#[test]
fn a_key_held_before_the_wait_goes_up_during_it() {
    // Held for less than the least time, and for long.
    for held in [5, 60] {
        let (mut h, languages) = owner(RU);
        down(&mut h, "KeyG", "п");
        wait(&mut h, held);
        down(&mut h, "ShiftLeft", "Shift");
        down(&mut h, "KeyS", "І");
        up(&mut h, "KeyG");
        up(&mut h, "ShiftLeft");
        wait(&mut h, 60);
        let last = h.world().reported.last().cloned().unwrap();
        assert_eq!((last.1, last.2), (LSHIFT, vec![]), "held {held}");
        down(&mut h, "KeyG", "п");
        up(&mut h, "KeyG");
        assert_eq!(typed(&h), "п");
        arrives(&h, &languages);
        h.run();
        assert_eq!(typed(&h), "пІп");
        up(&mut h, "KeyS");
        h.run();
        nothing_held(&h);
    }

    let mut pc = NoDriver::new();
    let held = |pc: &NoDriver| {
        pc.h.world()
            .sendinput_down
            .clone()
            .into_iter()
            .collect::<Vec<_>>()
    };
    pc.send(event("KeyG", Some("п"), true));
    pc.send(event("ShiftLeft", Some("Shift"), true));
    pc.h.world().sendinput_mods = LSHIFT;
    pc.send(event("KeyS", Some("І"), true));
    pc.send(event("KeyG", None, false));
    pc.send(event("ShiftLeft", None, false));
    pc.looks(20);
    assert_eq!(held(&pc), ["ShiftLeft"]);
    pc.send(event("KeyS", None, false));
    pc.looks(20);
    assert_eq!(held(&pc), ["ShiftLeft"], "its own release waits behind it");
}

/// The same when that release waits already, behind a key that begins to wait only now: English alone on
/// the PC, two letters typed one over the other, and the second replaces the first one's language.
#[test]
fn a_release_that_waits_already_goes_ahead_of_the_second_wait() {
    let keys = [
        event("KeyG", Some("п"), true),
        event("KeyS", Some("і"), true),
        event("KeyG", None, false),
        event("KeyG", Some("п"), true),
        event("KeyG", None, false),
        event("KeyS", None, false),
    ];
    let replaced = |h: &Harness| {
        h.world().layouts.retain(|l| l.hkl != PUT_FIRST);
        h.world().focused = US;
    };
    let (mut h, languages) = owner_on(vec![us()], US);
    for key in keys.clone() {
        h.inject(key).unwrap();
    }
    arrives_as(&h, &languages, PUT_FIRST);
    // The language comes in some ten milliseconds, and the least time a key is held is thirty.
    wait(&mut h, 100);
    assert_eq!(typed(&h), "п");
    let last = h.world().keyboard_reports().pop().unwrap();
    assert_eq!((last.1, last.2), (0, vec![]), "up while the second waits");
    assert_eq!(arrives(&h, &languages), UK_ENHANCED);
    replaced(&h);
    h.run();
    assert_eq!(typed(&h), "піп");
    nothing_held(&h);

    let mut pc = NoDriver::on(owner_on(vec![us()], US));
    for key in keys {
        pc.send(key);
    }
    arrives_as(&pc.h, &pc.languages, PUT_FIRST);
    pc.looks(100);
    assert_eq!(typed(&pc.h), "п");
    assert!(pc.h.world().sendinput_down.is_empty());
    assert_eq!(arrives(&pc.h, &pc.languages), UK_ENHANCED);
    replaced(&pc.h);
    pc.looks(300);
    assert_eq!(typed(&pc.h), "піп");
    assert!(pc.h.world().sendinput_down.is_empty() && !pc.waiting.waits());
}

/// Pressed again among what waits, without a release between, it stays down: its release ahead of that
/// press would leave it held for good.
#[test]
fn a_release_never_overtakes_a_press_of_the_same_key() {
    let keys = [
        event("KeyG", Some("п"), true),
        event("KeyS", Some("і"), true),
        event("KeyG", Some("п"), true),
        event("KeyG", None, false),
        event("KeyS", None, false),
    ];
    let (mut h, languages) = owner(RU);
    let mut pc = NoDriver::new();
    for key in keys {
        h.inject(key.clone()).unwrap();
        pc.send(key);
    }
    wait(&mut h, 60);
    arrives(&h, &languages);
    h.run();
    nothing_held(&h);
    pc.looks(60);
    arrives(&pc.h, &pc.languages);
    pc.looks(300);
    assert!(pc.h.world().sendinput_down.is_empty() && !pc.waiting.waits());
}

/// A mouse button held before the wait goes up during it, and the moves behind it keep their order; one
/// pressed among what waits comes up after that press.
#[test]
fn a_mouse_button_goes_up_during_the_wait() {
    let to = |x| InputMessage::Move { x, y: 0.5 };
    let (right, left) = (2, 0);
    let (mut h, languages) = owner(RU);
    h.button(right, true).unwrap();
    wait(&mut h, 60);
    down(&mut h, "KeyS", "і");
    h.button(right, false).unwrap();
    h.button(left, true).unwrap();
    h.button(left, false).unwrap();
    wait(&mut h, 60);
    assert_eq!(h.rt.state.mouse.buttons(), 0);
    let presses = |h: &Harness| {
        let reports = h.world().mouse_reports();
        reports.iter().filter(|r| r.1 & 1 != 0).count()
    };
    assert_eq!((presses(&h), typed(&h).as_str()), (0, ""));
    arrives(&h, &languages);
    h.run();
    assert_eq!((presses(&h) > 0, typed(&h).as_str()), (true, "і"));
    assert_eq!(h.rt.state.mouse.buttons(), 0);

    let mut pc = NoDriver::new();
    pc.send(InputMessage::Down { b: right });
    pc.send(event("KeyS", Some("і"), true));
    pc.send(InputMessage::Up { b: right });
    pc.send(to(0.1));
    pc.looks(20);
    assert!(pc.h.world().sendinput_buttons.is_empty());
    // It came behind the release: what comes now does not overtake it.
    pc.send(to(0.2));
    pc.send(InputMessage::Down { b: left });
    pc.send(InputMessage::Up { b: left });
    pc.looks(20);
    arrives(&pc.h, &pc.languages);
    pc.looks(300);
    let log = pc.h.world().log.clone();
    let sent = log.into_iter().filter_map(|(_, out)| match out {
        fake::Out::SendInput(InputMessage::Move { x, .. }) => Some(format!("{x}")),
        fake::Out::SendInput(InputMessage::Down { b }) => Some(format!("down {b}")),
        fake::Out::SendInput(InputMessage::Up { b }) => Some(format!("up {b}")),
        fake::Out::SendInput(InputMessage::Key { d: 1, .. }) => Some("key".to_owned()),
        _ => None,
    });
    let sent: Vec<String> = sent.collect();
    let order = ["down 2", "up 2", "key", "0.1", "0.2", "down 0", "up 0"];
    assert_eq!(sent, order);
}

/// Windows' refusal of a key that waited is one of the window's drops: a line would mark its moment.
#[test]
fn a_refused_key_that_waited_is_said_with_the_window() {
    let log = logged(|| {
        let mut pc = NoDriver::new();
        pc.send(event("KeyS", Some("і"), true));
        pc.h.world().sendinput_fails = true;
        pc.looks(LIMIT + 100);
        assert_eq!(totals(&pc.h).dropped, 1);
    });
    assert!(!log.contains("not sent"), "{log}");
}

/// A driver that closes late lets go of its own keys, not of the next session's by the other path.
#[test]
fn a_closing_driver_leaves_what_sendinput_holds() {
    let (mut h, _languages) = owner(RU);
    down(&mut h, "KeyG", "п");
    h.world().sendinput_down.insert("KeyW".into());
    h.rt.release_device();
    assert!(h.world().reported.last().unwrap().2.is_empty());
    assert_eq!(h.world().sendinput_down.len(), 1);
}

/// Another window, never switched by us, on the layout ours was switched from last: it keeps it.
#[test]
fn a_window_of_the_persons_on_a_layout_we_left_is_not_asked() {
    let (mut h, languages) = owner(US);
    tap(&mut h, "KeyG", "п");
    h.run();
    ukrainian_follows(&mut h, &languages);
    h.world().foreground = OTHER;
    h.world().focused = RU;
    h.world().person_absent = Duration::from_secs(3600);
    let before = asked(&h);
    assert_eq!(way_back(&mut h), None);
    assert_eq!((asked(&h), h.world().focused), (before, RU));
}

/// No lock of the typing is held while Windows works, however long that is: the queue's step ends.
#[test]
fn nothing_waits_under_a_lock() {
    let (mut h, languages) = owner(RU);
    down(&mut h, "KeyS", "і");
    let looks = Cell::new(0);
    while h
        .rt
        .step(h.now)
        .is_some_and(|at| at < h.now + Duration::from_millis(11))
    {
        assert!(h.rt.typist.follow.try_lock().is_ok());
        assert_eq!(languages.standing(), None);
        looks.set(looks.get() + 1);
        h.now += Duration::from_millis(10);
        h.world().now = h.now;
        if looks.get() > 50 {
            break;
        }
    }
    assert!(looks.get() > 50, "a look each 10 ms, {}", looks.get());
}

#[test]
fn the_limit_and_the_retries_are_as_decided() {
    assert_eq!(PUT_LIMIT, Duration::from_millis(1200));
    assert_eq!(keeper::RETRIES.map(|d| d.as_secs()), [1, 5, 30]);
    assert!(all().iter().any(|l| l.id == UK_ENHANCED));
}
