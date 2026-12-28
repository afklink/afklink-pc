use std::cell::RefCell;
use std::rc::Rc;

use super::*;

const SEC: Duration = Duration::from_secs(1);
const MIN: Duration = Duration::from_secs(60);

/// Watched at `now` with both the setting on and nobody at the PC: the monitor goes black.
fn watched() -> (Facts, Seen) {
    let facts = Facts {
        watching: 1,
        dark_screen: true,
        ..Facts::default()
    };
    let seen = Seen {
        now: Instant::now() + 60 * MIN,
        on_battery: false,
        absent: ABSENT,
        refused: false,
        black: false,
    };
    (facts, seen)
}

/// The decision for [`watched`] after `change`.
fn decided(change: impl FnOnce(&mut Facts, &mut Seen)) -> Decision {
    let (mut facts, mut seen) = watched();
    change(&mut facts, &mut seen);
    decide(&facts, &seen)
}

fn kept(change: impl FnOnce(&mut Facts, &mut Seen)) -> (bool, bool) {
    let d = decided(change);
    (d.display, d.awake)
}

#[test]
fn the_display_and_the_pc_are_kept_on_while_watched_and_ten_minutes_after() {
    assert_eq!(kept(|_, _| {}), (true, true));
    assert_eq!(kept(|f, _| f.watching = 0), (false, false), "never watched");
    for (ago, on) in [(LINGER - SEC, true), (LINGER, false)] {
        let after = kept(|f, seen| {
            f.watching = 0;
            f.watched_at = Some(seen.now - ago);
        });
        assert_eq!(after, (on, on));
    }
}

#[test]
fn keep_awake_holds_the_pc_but_not_the_display_and_not_on_battery() {
    let with = |watching, on_battery| {
        kept(|f, seen| {
            f.keep_awake = true;
            f.watching = watching;
            seen.on_battery = on_battery;
        })
    };
    assert_eq!(with(0, false), (false, true));
    assert_eq!(with(0, true), (false, false));
    assert_eq!(with(1, true), (true, true), "the watching holds both");
}

#[test]
fn nothing_is_held_over_a_sleep() {
    let asleep = kept(|f, _| {
        f.keep_awake = true;
        f.suspended = true;
    });
    assert_eq!(asleep, (false, false));
}

type Change = fn(&mut Facts, &mut Seen);

/// What ends a black screen, and keeps one from starting.
const LIGHTS: [(&str, Change); 5] = [
    ("the setting", |f, _| f.dark_screen = false),
    ("a sleep", |f, _| f.suspended = true),
    ("a person", |_, seen| seen.absent = ABSENT - SEC),
    ("not known: a person", |_, seen| {
        seen.absent = Duration::ZERO
    }),
    ("an event", |f, seen| {
        f.shown_for = Some((seen.now - (ABSENT - SEC), "x"));
    }),
];

#[test]
fn the_monitor_goes_black_only_when_watched_and_unattended() {
    assert!(decided(|_, _| {}).black);
    assert!(!decided(|f, _| f.watching = 0).black, "nobody watches");
    assert!(!decided(|_, seen| seen.refused = true).black, "refused");
    assert!(
        decided(|f, seen| f.shown_for = Some((seen.now - ABSENT, "x"))).black,
        "an event of two minutes ago"
    );
    for (what, change) in LIGHTS {
        assert!(!decided(change).black, "{what}");
    }
}

#[test]
fn a_black_monitor_stays_black_past_the_session_and_ends_on_every_listed_event() {
    let long_after = |f: &mut Facts, seen: &mut Seen| {
        seen.black = true;
        f.watching = 0;
        f.watched_at = Some(seen.now - LINGER * 3);
    };
    assert!(decided(long_after).black);
    for (what, change) in LIGHTS {
        let d = decided(|f, seen| {
            long_after(f, seen);
            change(f, seen);
        });
        assert!(!d.black, "{what}");
    }
}

/// What the fake PC is, and what was asked of it.
#[derive(Default)]
struct World {
    /// Why the input is not on the ordinary desktop, if so.
    secure: Option<&'static str>,
    battery: bool,
    refuses: bool,
    refuses_holds: bool,
    /// The next hold is a defect.
    panics: bool,
    asked: Vec<String>,
}

struct FakePc(Rc<RefCell<World>>);

struct FakeDark(Rc<RefCell<World>>);

impl Drop for FakeDark {
    fn drop(&mut self) {
        self.0.borrow_mut().asked.push("light".into());
    }
}

impl Pc for FakePc {
    fn ordinary_desktop(&mut self) -> Result<(), &'static str> {
        self.0.borrow().secure.map_or(Ok(()), Err)
    }
    fn on_battery(&mut self) -> bool {
        self.0.borrow().battery
    }
    fn hold(&mut self, kind: Keep, on: bool) -> Result<(), String> {
        let (panics, refuses) = (self.0.borrow().panics, self.0.borrow().refuses_holds);
        assert!(!panics, "a defect");
        let asked = format!("{kind:?} {}", if on { "on" } else { "off" });
        self.0.borrow_mut().asked.push(asked);
        if refuses {
            return Err("refused".into());
        }
        Ok(())
    }
    fn wake_display(&mut self) -> Result<(), String> {
        self.0.borrow_mut().asked.push("wake".into());
        Ok(())
    }
    fn darken(&mut self) -> Result<Box<dyn Any>, String> {
        if self.0.borrow().refuses {
            self.0.borrow_mut().asked.push("refused".into());
            return Err("a colour effect is on".into());
        }
        self.0.borrow_mut().asked.push("dark".into());
        Ok(Box::new(FakeDark(self.0.clone())))
    }
}

struct Rig {
    power: Arc<DisplayPower>,
    worker: Worker,
    world: Rc<RefCell<World>>,
    person: Arc<PersonWatch>,
    /// As a live session holds it.
    _watched: Share,
    /// When a person was last at the PC, as the watch finds at each step.
    person_at: Instant,
    now: Instant,
}

impl Rig {
    /// Nobody has touched the PC for `idle`.
    fn new(dark_screen: bool, keep_awake: bool, idle: Duration) -> Self {
        let power = DisplayPower::new(dark_screen, keep_awake);
        let world = Rc::new(RefCell::new(World::default()));
        let person = PersonWatch::unlooked();
        let watched = person.share();
        let now = Instant::now() + 60 * MIN;
        Self {
            person_at: now - idle,
            worker: Worker::new(
                power.clone(),
                Box::new(FakePc(world.clone())),
                person.clone(),
            ),
            power,
            world,
            person,
            _watched: watched,
            now,
        }
    }

    /// One step now; what it asked of Windows, and when the next is due.
    fn step(&mut self) -> (Vec<String>, Duration) {
        self.person.pretend(self.person_at, self.now);
        let facts = self.power.next(Duration::ZERO);
        let next = self.worker.step(facts, self.now);
        (std::mem::take(&mut self.world.borrow_mut().asked), next)
    }

    fn asked(&mut self) -> Vec<String> {
        self.step().0
    }

    fn pass(&mut self, d: Duration) {
        self.now += d;
    }

    /// A person at the PC.
    fn touch(&mut self) -> Vec<String> {
        self.person_at = self.now;
        self.asked()
    }
}

const BOTH_ON: [&str; 2] = ["Display on", "Awake on"];
const BOTH_OFF: [&str; 2] = ["Display off", "Awake off"];

#[test]
fn an_unattended_pc_goes_black_before_its_display_is_woken() {
    let mut r = Rig::new(true, false, 5 * MIN);
    r.power.display(false, r.now);
    let session = r.power.session();
    session.0.connected(r.now);
    assert_eq!(r.asked(), ["dark", "Display on", "Awake on", "wake"]);
}

#[test]
fn a_pc_used_a_minute_ago_goes_black_a_minute_later_and_lights_at_a_touch() {
    let mut r = Rig::new(true, false, MIN);
    let session = r.power.session();
    session.0.connected(r.now);
    let (asked, next) = r.step();
    assert_eq!(asked, ["Display on", "Awake on", "wake"]);
    assert_eq!(next, LOOK_EVERY);
    r.pass(MIN - SEC);
    assert!(r.asked().is_empty());
    r.pass(SEC);
    assert_eq!(r.step(), (vec!["dark".into()], LOOK_EVERY));
    r.pass(SEC);
    assert_eq!(r.touch(), ["light"]);
    r.pass(ABSENT - SEC);
    assert!(r.asked().is_empty(), "not before two minutes are up again");
    r.pass(SEC);
    assert_eq!(r.asked(), ["dark"]);
    let late = r.power.session();
    late.0.connected(r.now + SEC);
    let dark = |g: &WatchGuard| g.0.display(r.now + 3 * SEC).expect("live").dark;
    assert_eq!(dark(&session), 4 * SEC, "both spells, the open one so far");
    assert_eq!(dark(&late), 2 * SEC, "from its connect");
}

#[test]
fn a_sessions_end_does_not_light_the_monitor_and_a_touch_after_it_does() {
    let mut r = Rig::new(true, false, 5 * MIN);
    let session = r.power.session();
    session.0.connected(r.now);
    r.asked();
    assert_eq!(
        r.person.shares(),
        2,
        "the monitor's own beside the session's"
    );
    r.pass(SEC);
    session.0.held(true, r.now);
    drop(session);
    assert_eq!(r.step(), (vec![], LOOK_EVERY));
    r.pass(LINGER);
    assert_eq!(r.asked(), BOTH_OFF, "black, and the monitor may sleep");
    assert_eq!(r.touch(), ["light"]);
    assert_eq!(r.person.shares(), 1);
    assert_eq!(r.step().1, Duration::MAX, "until told something");
}

#[test]
fn the_holds_outlive_the_watching_by_ten_minutes_and_a_return_keeps_them() {
    let mut r = Rig::new(false, false, MIN);
    let session = r.power.session();
    assert_eq!(r.step(), (vec![], Duration::MAX), "not connected yet");
    session.0.connected(r.now);
    assert_eq!(r.asked(), ["Display on", "Awake on", "wake"]);
    r.pass(WAKE_AGAIN);
    r.asked();
    session.0.held(true, r.now);
    assert_eq!(r.step(), (vec![], RECHECK_EVERY));
    r.pass(LINGER - SEC);
    session.0.held(false, r.now);
    assert_eq!(r.asked(), ["wake"], "the holds never went");
    session.0.held(true, r.now);
    r.asked();
    r.pass(LINGER);
    let (asked, next) = r.step();
    assert_eq!(asked, BOTH_OFF);
    assert_eq!(next, Duration::MAX);
}

#[test]
fn a_display_still_off_after_three_seconds_is_woken_once_more_and_only_once() {
    for (state, again) in [(Some(false), true), (Some(true), false), (None, false)] {
        let mut r = Rig::new(false, false, MIN);
        if let Some(on) = state {
            r.power.display(on, r.now);
        }
        let session = r.power.session();
        session.0.connected(r.now);
        assert_eq!(r.step().1, WAKE_AGAIN);
        r.pass(WAKE_AGAIN);
        let (asked, next) = r.step();
        assert_eq!(asked.contains(&"wake".to_string()), again, "{state:?}");
        assert_eq!(next, Duration::MAX);
    }
}

#[test]
fn a_sleep_cancels_the_second_wake() {
    let mut r = Rig::new(false, false, MIN);
    r.power.display(false, r.now);
    let session = r.power.session();
    session.0.connected(r.now);
    r.asked();
    r.power.suspending();
    r.pass(WAKE_AGAIN);
    assert_eq!(
        r.step(),
        (BOTH_OFF.map(String::from).to_vec(), Duration::MAX)
    );
    r.power.resumed(r.now);
    assert_eq!(r.asked(), BOTH_ON);
}

#[test]
fn a_second_viewer_wakes_nothing_and_the_last_one_out_ends_the_watching() {
    let mut r = Rig::new(false, false, MIN);
    let (a, b) = (r.power.session(), r.power.session());
    a.0.connected(r.now);
    r.asked();
    b.0.connected(r.now);
    a.0.connected(r.now);
    assert!(r.asked().is_empty());
    drop(a);
    let facts = r.power.next(Duration::ZERO);
    assert_eq!((facts.watching, facts.watched_at), (1, None));
    drop(b);
    let facts = r.power.next(Duration::ZERO);
    assert!(facts.watching == 0 && facts.watched_at.is_some());
}

#[test]
fn a_refusal_is_not_tried_again_until_the_next_watching() {
    let mut r = Rig::new(true, false, 5 * MIN);
    r.world.borrow_mut().refuses = true;
    r.world.borrow_mut().refuses_holds = true;
    let session = r.power.session();
    session.0.connected(r.now);
    let first = ["refused", "Display on", "Awake on", "wake"];
    assert_eq!(r.asked(), first);
    for _ in 0..5 {
        r.pass(MIN);
        assert!(r.asked().is_empty());
    }
    session.0.held(true, r.now);
    r.asked();
    r.world.borrow_mut().refuses = false;
    r.world.borrow_mut().refuses_holds = false;
    session.0.held(false, r.now);
    assert_eq!(r.asked(), ["dark", "Display on", "Awake on", "wake"]);
}

#[test]
fn a_hold_windows_refused_is_not_let_go() {
    let mut r = Rig::new(false, true, MIN);
    r.world.borrow_mut().refuses_holds = true;
    assert_eq!(r.asked(), ["Awake on"]);
    r.power.settings(false, false);
    assert!(r.asked().is_empty());
    r.world.borrow_mut().refuses_holds = false;
    r.power.settings(false, true);
    assert_eq!(r.asked(), ["Awake on"]);
}

#[test]
fn an_event_for_a_persons_eyes_lights_the_monitor_for_two_minutes() {
    type Event = fn(&Rig);
    let events: [(&str, Event); 2] = [
        ("the pause, a device's request", |r| {
            r.power.show("x", r.now)
        }),
        ("a secure desktop", |r| {
            r.world.borrow_mut().secure = Some("secure")
        }),
    ];
    for (what, event) in events {
        let mut r = Rig::new(true, false, 5 * MIN);
        let session = r.power.session();
        session.0.connected(r.now);
        r.asked();
        event(&r);
        assert_eq!(r.asked(), ["light"], "{what}");
        // Gone at once: whoever dealt with it may have touched nothing (a sign-in by face).
        r.world.borrow_mut().secure = None;
        r.pass(ABSENT - SEC);
        assert!(!r.asked().contains(&"dark".to_string()), "{what}");
        r.pass(SEC);
        assert_eq!(r.asked(), ["dark"], "{what}");
    }
}

/// The watcher for a secure desktop, kept from looking on a busy PC, is not one found.
#[test]
fn a_watcher_silent_for_a_moment_does_not_light_the_monitor_and_a_secure_desktop_does() {
    use crate::secure_desktop::{ordinary, SecureDesktop};
    let watcher = SecureDesktop::new(|| false);
    let mut r = Rig::new(true, false, 5 * MIN);
    let session = r.power.session();
    session.0.connected(r.now);
    let looked = |r: &mut Rig| {
        let said = ordinary(Some(&watcher), r.now, WATCHER_ANSWERS_WITHIN);
        r.world.borrow_mut().secure = said.err();
        r.asked()
    };
    watcher.observe(r.now, 0, None);
    assert_eq!(looked(&mut r)[0], "dark");
    r.pass(3 * SEC);
    assert!(looked(&mut r).is_empty(), "3 s old");
    r.pass(3 * SEC);
    assert_eq!(looked(&mut r), ["light"], "6 s old: it hangs");
    r.pass(ABSENT);
    watcher.observe(r.now, 0, None);
    assert_eq!(looked(&mut r), ["dark"]);
    let lock_screen = afklink_protocol::SecureDesktopKind::Lock;
    watcher.observe(r.now, 0, Some(lock_screen));
    assert_eq!(looked(&mut r), ["light"], "found: at once");
}

/// While the secure desktop is up each step says so again, without making news of its own.
#[test]
fn a_secure_desktop_that_stays_keeps_the_light_and_the_pace() {
    let mut r = Rig::new(true, false, 5 * MIN);
    r.world.borrow_mut().secure = Some("secure");
    let session = r.power.session();
    session.0.connected(r.now);
    r.asked();
    for _ in 0..5 {
        r.pass(MIN);
        assert_eq!(r.step(), (vec![], LOOK_EVERY));
        assert!(!lock(&r.power.state).news);
    }
}

#[test]
fn a_sleep_lifts_the_black_and_the_holds_and_a_resume_sets_the_holds_again() {
    let mut r = Rig::new(true, false, 5 * MIN);
    let session = r.power.session();
    session.0.connected(r.now);
    r.asked();
    r.power.suspending();
    assert_eq!(r.asked(), ["light", "Display off", "Awake off"]);
    r.power.resumed(r.now);
    assert_eq!(r.asked(), BOTH_ON, "the ordinary screen for who woke it");
}

#[test]
fn keep_awake_follows_the_power_source() {
    let mut r = Rig::new(false, true, MIN);
    assert_eq!(r.step(), (vec!["Awake on".into()], RECHECK_EVERY));
    r.world.borrow_mut().battery = true;
    r.pass(RECHECK_EVERY);
    assert_eq!(r.asked(), ["Awake off"]);
    r.power.settings(false, false);
    assert_eq!(r.step(), (vec![], Duration::MAX));
}

#[test]
fn a_session_knows_whether_the_display_was_off_and_how_long_it_took_to_wake() {
    let r = Rig::new(false, false, MIN);
    let unknown = r.power.session();
    unknown.0.connected(r.now);
    r.power.display(false, r.now);
    let off = r.power.session();
    off.0.connected(r.now);
    r.power.display(true, r.now + SEC);
    r.power.display(false, r.now + 2 * SEC);
    r.power.display(true, r.now + 3 * SEC);
    let on = r.power.session();
    on.0.connected(r.now + 3 * SEC);
    let of = |g: &WatchGuard| {
        let d = g.0.display(r.now).expect("live");
        (d.off_at_connect, d.wake)
    };
    assert_eq!(of(&unknown), (None, None));
    assert_eq!(of(&off), (Some(true), Some(SEC)));
    assert_eq!(of(&on), (Some(false), None));
    let share = on.0.clone();
    drop(on);
    assert_eq!(share.display(r.now), None, "ended");
    // The hold's word after the end counts nobody.
    share.held(false, r.now);
    assert_eq!(r.power.next(Duration::ZERO).watching, 2);
}

/// A step made the monitor black, and its next call to Windows is a defect.
#[test]
fn a_panic_of_the_thread_gives_the_ordinary_screen_back() {
    let mut r = Rig::new(true, false, 5 * MIN);
    let session = r.power.session();
    session.0.connected(r.now);
    let world = r.world.clone();
    world.borrow_mut().panics = true;
    let died = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        r.step();
    }));
    assert!(died.is_err());
    assert_eq!(world.borrow().asked, ["dark", "light"]);
}

/// The real thread hears a fact at once, from its sleep without a timeout.
#[test]
fn the_thread_wakes_at_news() {
    struct Tells(std::sync::mpsc::Sender<(Keep, bool)>);
    impl Pc for Tells {
        fn ordinary_desktop(&mut self) -> Result<(), &'static str> {
            Ok(())
        }
        fn on_battery(&mut self) -> bool {
            false
        }
        fn hold(&mut self, kind: Keep, on: bool) -> Result<(), String> {
            self.0.send((kind, on)).map_err(|e| e.to_string())
        }
        fn wake_display(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn darken(&mut self) -> Result<Box<dyn Any>, String> {
            Err("none here".into())
        }
    }
    let power = DisplayPower::new(false, false);
    let (tx, rx) = std::sync::mpsc::channel();
    spawn(power.clone(), PersonWatch::unlooked(), move || {
        Box::new(Tells(tx))
    });
    assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
    power.settings(false, true);
    assert_eq!(rx.recv_timeout(10 * SEC), Ok((Keep::Awake, true)));
}
