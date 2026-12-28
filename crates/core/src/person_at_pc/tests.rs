use std::cell::Cell;

use super::*;

thread_local!(static NOW: Cell<u32> = const { Cell::new(0) });

fn at(tick: u32) {
    NOW.with(|n| n.set(tick));
}

fn now() -> u32 {
    NOW.with(Cell::get)
}

#[test]
fn a_send_is_stamped_before_it_and_after_it_mouse_and_keys_apart() {
    let own = OwnInput::new();
    assert_eq!(own.read(), Stamps::default(), "nothing sent yet");
    at(0);
    let sending = own.sending(Kind::Mouse, None, now);
    assert_eq!(own.read().mouse, Some(0), "tick 0 is a stamp too");
    at(40);
    drop(sending);
    assert_eq!(own.read().mouse, Some(40));
    assert_eq!(own.read().keys, None);
    at(u32::MAX);
    drop(own.sending(Kind::Keys, None, now));
    assert_eq!(own.read().keys, Some(u32::MAX));
    assert_eq!(own.read().mouse, Some(40));
}

#[test]
fn a_driver_key_is_held_from_before_its_press_until_after_its_release() {
    let own = OwnInput::new();
    let press = own.sending(Kind::Keys, Some(true), now);
    assert!(own.read().key_held);
    drop(press);
    assert!(own.read().key_held);
    // A mouse report says nothing of the keys.
    drop(own.sending(Kind::Mouse, None, now));
    assert!(own.read().key_held);
    let release = own.sending(Kind::Keys, Some(false), now);
    assert!(own.read().key_held, "not released until Windows took it");
    drop(release);
    assert!(!own.read().key_held);
}

/// A [`Hand`] with a clock of its own, begun at `tick` with the last input then.
struct Watched {
    hand: Hand,
    look: Look,
    t0: Instant,
    since: u32,
    start: u32,
}

impl Watched {
    fn at(start: u32) -> Self {
        let look = Look {
            input: Some(start),
            pointer: Some((10, 10)),
            tick: start,
            ..Look::default()
        };
        let t0 = Instant::now();
        Self {
            hand: Hand::begin(look, t0),
            look,
            t0,
            since: 0,
            start,
        }
    }

    /// `after` ms later (before the look), the clock and what `change` does at that tick. The looks
    /// between were answered and found nothing new.
    fn look(&mut self, after: u32, change: impl FnOnce(&mut Look, u32)) -> bool {
        self.since += after;
        let tick = self.start.wrapping_add(self.since);
        self.look.tick = tick;
        change(&mut self.look, tick);
        let now = self.t0 + Duration::from_millis(self.since.into());
        self.hand.known_at = now;
        self.hand.look(self.look, now).is_some()
    }
}

#[test]
fn two_inputs_close_together_are_a_person_and_one_is_not() {
    let mut h = Watched::at(1_000);
    // The game helper's single key: one input time, however often it is looked at.
    assert!(!h.look(5_000, |l, t| l.input = Some(t)));
    assert!(!h.look(30, |_, _| {}));
    assert!(!h.look(30, |_, _| {}));
    // Ten seconds later, its next one.
    assert!(!h.look(10_000, |l, t| l.input = Some(t)));
    // A click: down and up.
    assert!(!h.look(20_000, |l, t| l.input = Some(t)));
    assert!(h.look(90, |l, t| l.input = Some(t)));
}

/// The game helper's two keys as the front window changes.
#[test]
fn two_foreign_inputs_650_ms_apart_are_nobody() {
    let mut h = Watched::at(1_000);
    assert!(!h.look(5_000, |l, t| l.input = Some(t)));
    assert!(!h.look(650, |l, t| l.input = Some(t)));
}

#[test]
fn our_own_input_is_never_a_person_whichever_side_of_the_send_windows_dates_it() {
    let mut h = Watched::at(1_000);
    for _ in 0..50 {
        // Dated up to 16 ms before the stamp after the send, or after the one before it.
        assert!(!h.look(30, |l, t| {
            l.input = Some(t - 16);
            l.own.mouse = Some(t);
        }));
        assert!(!h.look(30, |l, t| {
            l.input = Some(t);
            l.own.keys = Some(t - 16);
        }));
    }
}

#[test]
fn a_hand_that_comes_after_our_last_send_is_a_person() {
    let mut h = Watched::at(1_000);
    assert!(!h.look(30, |l, t| {
        l.input = Some(t);
        l.own.mouse = Some(t);
    }));
    assert!(!h.look(60, |l, t| l.input = Some(t)));
    assert!(h.look(30, |l, t| l.input = Some(t)));
}

#[test]
fn input_is_told_apart_across_the_tick_counters_wrap() {
    let mut h = Watched::at(u32::MAX - 100);
    // Ours, before the wrap and after it.
    assert!(!h.look(90, |l, t| {
        l.input = Some(t);
        l.own.keys = Some(t);
    }));
    assert!(!h.look(30, |l, t| {
        assert!(t < 100, "wrapped");
        l.input = Some(t);
    }));
    // A person's, on both sides of the wrap.
    let mut h = Watched::at(u32::MAX - 1_000);
    assert!(!h.look(990, |l, t| l.input = Some(t)));
    assert!(h.look(60, |l, t| l.input = Some(t)));
}

#[test]
fn a_send_of_ours_from_weeks_ago_does_not_hide_a_person() {
    let mut h = Watched::at(1_000);
    h.look.own.mouse = Some(1_000);
    let weeks = 30 * 24 * 3_600 * 1_000;
    assert!(!h.look(weeks, |l, t| l.input = Some(t)));
    assert!(h.look(100, |l, t| l.input = Some(t)));
}

#[test]
fn a_key_held_by_the_phone_is_no_person_until_the_pointer_moves_by_itself() {
    let mut h = Watched::at(1_000);
    h.look.own.key_held = true;
    // Windows repeats the held key: a new input time at every look, long after our stamp.
    for _ in 0..100 {
        assert!(!h.look(30, |l, t| l.input = Some(t)));
    }
    // The phone moves the mouse meanwhile.
    for x in 0..100 {
        assert!(!h.look(30, |l, t| {
            l.input = Some(t);
            l.own.mouse = Some(t);
            l.pointer = Some((x, 0));
        }));
    }
    // The first look past our move's slack, and then the hand's.
    assert!(!h.look(60, |_, _| {}));
    assert!(!h.look(30, |l, _| l.pointer = Some((500, 1))));
    assert!(h.look(30, |l, _| l.pointer = Some((500, 2))));
}

#[test]
fn a_hand_shows_right_after_the_phones_own_last_move() {
    let mut h = Watched::at(1_000);
    h.look.own.key_held = true;
    h.look.own.mouse = Some(1_000);
    assert!(!h.look(30, |l, _| l.pointer = Some((50, 10))), "ours");
    assert!(!h.look(30, |l, _| l.pointer = Some((51, 10))));
    assert!(h.look(30, |l, _| l.pointer = Some((52, 10))));
}

#[test]
fn a_hand_on_the_mouse_shows_while_our_own_key_repeats() {
    let mut h = Watched::at(1_000);
    let repeat = |l: &mut Look, t: u32| {
        l.input = Some(t);
        l.own.keys = Some(t);
    };
    assert!(!h.look(250, repeat));
    assert!(!h.look(250, |l, t| {
        repeat(l, t);
        l.pointer = Some((11, 10));
    }));
    assert!(h.look(250, |l, t| {
        repeat(l, t);
        l.pointer = Some((12, 10));
    }));
}

#[test]
fn the_pointer_alone_is_no_sign_while_no_key_of_ours_is_down() {
    // A game puts the pointer where it wants it: no input, so nobody.
    let mut h = Watched::at(1_000);
    for x in 0..20 {
        assert!(!h.look(30, |l, _| l.pointer = Some((x, x))));
    }
}

#[test]
fn an_unknown_last_input_is_a_person() {
    let mut h = Watched::at(1_000);
    assert!(h.look(30, |l, _| l.input = None));
    let unknown = Hand::begin(Look::default(), h.t0);
    assert_eq!(unknown.person_at, h.t0);
}

#[test]
fn a_watch_begins_from_the_pcs_last_input_unless_that_was_ours() {
    let now = Instant::now();
    let ago = |ms| now - Duration::from_millis(ms);
    let look = Look {
        input: Some(5_000),
        tick: 9_000,
        ..Look::default()
    };
    assert_eq!(Hand::begin(look, now).person_at, ago(4_000));
    let mut ours = look;
    ours.own.mouse = Some(4_990);
    assert_eq!(Hand::begin(ours, now).person_at, now, "not known");
    ours.own.mouse = Some(3_000);
    assert_eq!(
        Hand::begin(ours, now).person_at,
        ago(4_000),
        "a person after us"
    );
    ours.own.key_held = true;
    assert_eq!(Hand::begin(ours, now).person_at, now, "our key repeats");
    // Across the counter's wrap.
    let wrapped = Look {
        input: Some(u32::MAX - 999),
        tick: 1_000,
        ..Look::default()
    };
    assert_eq!(Hand::begin(wrapped, now).person_at, ago(2_000));
}

thread_local!(static LOOK: Cell<Look> = const { Cell::new(Look {
    input: None,
    pointer: None,
    own: Stamps { mouse: None, keys: None, key_held: false },
    tick: 0,
}) });

fn input_at(input: u32, tick: u32) {
    LOOK.with(|l| {
        l.set(Look {
            input: Some(input),
            tick,
            ..Look::default()
        });
    });
}

#[test]
fn a_person_is_present_while_nobody_holds_a_share_and_told_apart_from_the_first_one_on() {
    let sec = Duration::from_secs(1);
    let watch = PersonWatch::new(|| LOOK.with(Cell::get));
    let now = Instant::now();
    input_at(1_000, 61_000);
    assert_eq!(watch.absent_for(now), Duration::ZERO);
    let share = watch.share_at(now);
    let later = watch.share_at(now);
    assert_eq!(watch.absent_for(now), 60 * sec, "with no thread's look");
    drop(share);
    input_at(61_500, 61_510);
    watch.look_once(now + sec);
    assert_eq!(watch.absent_for(now + sec), 61 * sec, "one sign");
    input_at(61_600, 61_610);
    watch.look_once(now + sec);
    assert_eq!(watch.absent_for(now + 2 * sec), sec);
    drop(later);
    assert_eq!(watch.absent_for(now + 2 * sec), Duration::ZERO);
}

/// The watch's thread did not start, died or hangs: nothing looks any more.
#[test]
fn a_watch_that_no_longer_looks_says_a_person_is_here() {
    let ms = Duration::from_millis;
    let watch = PersonWatch::new(|| LOOK.with(Cell::get));
    let now = Instant::now();
    input_at(1_000, 301_000);
    // No thread was ever started for this one: the share's own look is all there is.
    let _share = watch.share_at(now);
    assert_eq!(watch.absent_for(now + ms(5_000)), ms(305_000));
    assert_eq!(watch.absent_for(now + ms(5_001)), Duration::ZERO);
    assert_eq!(watch.absent_for(now + ms(600_000)), Duration::ZERO);
    // Looks that Windows does not answer are no better; one that it does is.
    LOOK.with(|l| l.set(Look::default()));
    watch.look_once(now + ms(6_000));
    assert_eq!(watch.absent_for(now + ms(6_010)), Duration::ZERO);
    input_at(1_000, 308_000);
    watch.look_once(now + ms(7_000));
    assert_eq!(watch.absent_for(now + ms(8_000)), ms(1_000));
}

/// The watch hung and looks again: one new input is all it sees of a person who came meanwhile.
#[test]
fn a_look_after_a_hang_begins_afresh_from_a_person_here_now() {
    let ms = Duration::from_millis;
    let watch = PersonWatch::new(|| LOOK.with(Cell::get));
    let now = Instant::now();
    input_at(1_000, 301_000);
    let _share = watch.share_at(now);
    input_at(301_010, 301_020);
    watch.look_once(now + ms(20));
    assert_eq!(watch.absent_for(now + ms(20)), ms(300_020), "one sign");
    // A busy PC kept it from looking for a while: nothing is lost by that.
    input_at(301_010, 304_020);
    watch.look_once(now + ms(3_020));
    assert_eq!(watch.absent_for(now + ms(3_020)), ms(303_020), "no hang");
    let after = now + ms(9_020);
    input_at(301_100, 310_020);
    watch.look_once(after);
    assert_eq!(watch.absent_for(after), Duration::ZERO);
    assert_eq!(watch.absent_for(after + ms(1_000)), ms(1_000));
    let pending = lock(&watch.state).hand.as_ref().and_then(|h| h.sign);
    assert_eq!(
        pending, None,
        "the sign before the hang is no half of a new pair"
    );
}

/// The real loop: it looks while a share is held, and not at all without one.
#[test]
fn the_thread_looks_only_while_a_share_is_held() {
    static LOOKS: AtomicU64 = AtomicU64::new(0);
    let watch = PersonWatch::new(|| {
        LOOKS.fetch_add(1, Ordering::SeqCst);
        Look::default()
    });
    let runs = watch.clone();
    std::thread::spawn(move || runs.run());
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(LOOKS.load(Ordering::SeqCst), 0);
    let share = watch.share();
    let until = Instant::now() + Duration::from_secs(10);
    while LOOKS.load(Ordering::SeqCst) < 4 {
        assert!(Instant::now() < until, "the thread does not look");
        std::thread::sleep(Duration::from_millis(5));
    }
    drop(share);
    // A look under way may still end.
    std::thread::sleep(Duration::from_millis(100));
    let after = LOOKS.load(Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(LOOKS.load(Ordering::SeqCst), after);
}
