//! How long an event of a fight (moves, short key taps, clicks) waits in the router's queue, from its
//! arrival to its turn, on the fake world's virtual clock.
//!
//! An event is told by its arrival, unique to the microsecond here: the queue keeps it
//! (`Job::Event::arrived`, a deferred release too), so an event the queue does not hold has gone.

use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use afklink_core::game_access::{RoleCell, ViewerRole};
use afklink_core::test_support::{for_process, TrustWindows};
use afklink_protocol::InputMessage;

use super::fake::{Harness, OURS, OWN_WINDOW};
use super::typing::Job;
use super::Own;

const SECS: u64 = 60;

fn key(code: String, down: bool) -> InputMessage {
    InputMessage::Key {
        d: u8::from(down),
        code,
        key: None,
        mods: None,
        src: None,
    }
}

/// A minute of a fight as it arrives, µs: 60 moves and a click a second, a key every 100 ms held
/// `hold` ms. Keys and buttons of the last `stall` ms of each second come at its end: a packet of the
/// ordered channel lost and sent again, while the moves of the other keep coming.
fn fight(hold: u64, stall: u64) -> Vec<(u64, InputMessage)> {
    let arrives = |t: u64| {
        if t % 1_000_000 >= 1_000_000 - stall * 1000 {
            (t / 1_000_000 + 1) * 1_000_000
        } else {
            t
        }
    };
    let mut events = Vec::new();
    for i in 1..=SECS * 60 {
        // The hand goes round a circle, twice in three seconds.
        let place = |i: u64| (i as f64 / 90.0 * std::f64::consts::TAU).sin_cos();
        let ((y0, x0), (y, x)) = (place(i - 1), place(i));
        let msg = InputMessage::Rel {
            dx: 0.15 * (x - x0),
            dy: 0.15 * (y - y0),
            s: u32::try_from(i).ok(),
            x: Some(0.5 + 0.15 * x),
            y: Some(0.5 + 0.15 * y),
        };
        events.push((i * 1_000_000 / 60, msg));
    }
    for i in 0..SECS * 10 - 1 {
        let t = i * 100_000 + 7_000;
        let code = format!("Digit{}", i % 10);
        events.push((arrives(t), key(code.clone(), true)));
        events.push((arrives(t + hold * 1000), key(code, false)));
    }
    for i in 0..SECS {
        let t = i * 1_000_000 + 537_000;
        events.push((arrives(t), InputMessage::Down { b: 0 }));
        events.push((arrives(t + 60_000), InputMessage::Up { b: 0 }));
    }
    events.sort_by_key(|e| e.0);
    let mut last = 0;
    for event in &mut events {
        event.0 = event.0.max(last + 1);
        last = event.0;
    }
    events
}

/// Work the queue until `end`, noting when what waited went.
fn work(
    h: &mut Harness,
    end: Instant,
    waiting: &mut BTreeMap<Instant, usize>,
    lags: &mut [Duration],
) {
    loop {
        h.world().now = h.now;
        let next = h.rt.step(h.now);
        let queue = h.rt.typist.queue.iter();
        let queued: HashSet<Instant> = queue
            .filter_map(|job| match job {
                Job::Event { arrived, .. } => Some(*arrived),
                Job::Text(_) => None,
            })
            .collect();
        waiting.retain(|arrived, i| {
            lags[*i] = h.now - *arrived;
            queued.contains(arrived)
        });
        match next {
            Some(next) if next <= end => h.now = next,
            _ => break,
        }
    }
    h.now = end;
}

/// How long each event waited.
fn play(h: &mut Harness, events: &[(u64, InputMessage)]) -> Vec<Duration> {
    h.plan_moves(144);
    h.world().screen = (3600, 2400);
    let t0 = h.now;
    let mut waiting = BTreeMap::new();
    let mut lags = vec![Duration::ZERO; events.len()];
    for (i, (at, msg)) in events.iter().enumerate() {
        let at = t0 + Duration::from_micros(*at);
        work(h, at, &mut waiting, &mut lags);
        waiting.insert(at, i);
        h.inject(msg.clone()).unwrap();
    }
    let end = h.now + Duration::from_secs(60);
    work(h, end, &mut waiting, &mut lags);
    assert!(waiting.is_empty(), "everything went");
    lags
}

/// Each press and release arrive closer together than the minimum hold: the viewer's own short taps,
/// and the ones a lost packet held back.
#[test]
fn a_minute_of_short_taps_leaves_nothing_behind() {
    let mut behind = Vec::new();
    for (hold, stall) in [(5, 0), (20, 0), (60, 120)] {
        let events = fight(hold, stall);
        let lags = play(&mut Harness::new(), &events);
        let last = events.iter().zip(&lags);
        let last = last.filter(|(event, _)| event.0 >= (SECS - 10) * 1_000_000);
        let worst = last.map(|(_, lag)| *lag).max().unwrap();
        behind.push((hold, stall, worst));
    }
    let limit = Duration::from_millis(60);
    assert!(behind.iter().all(|b| b.2 < limit), "{behind:?}");
}

/// What the server is told is the longest of the waits; the next session starts with nothing, and a line
/// being typed, which takes its time, does not count.
#[test]
fn the_counter_is_the_longest_wait_of_its_own_session() {
    let mut h = Harness::new();
    let lags = play(&mut h, &fight(60, 600));
    let counter = Arc::clone(&h.rt.typist.lag_max_ms);
    let told = || u128::from(counter.load(Ordering::Relaxed));
    let longest = lags.iter().max().unwrap().as_millis();
    assert!(longest > 100);
    assert_eq!(told(), longest);

    // As `begin_session` does.
    counter.store(0, Ordering::Relaxed);
    let mut h = Harness::new();
    h.rt.typist.lag_max_ms = Arc::clone(&counter);
    h.game_text("abcd");
    h.inject(key("Enter".into(), true)).unwrap();
    h.inject(key("Enter".into(), false)).unwrap();
    h.run();
    assert_eq!(told(), 0);
    h.inject(key("KeyW".into(), true)).unwrap();
    h.inject(key("KeyW".into(), false)).unwrap();
    h.run();
    assert_eq!(told(), 30, "its own tap alone");
}

/// A key kept from our window behind a typed line ends the burst: the line's time is still not counted.
#[test]
fn a_key_kept_back_behind_a_line_does_not_count() {
    let mut h = Harness::new();
    let role = Arc::new(RoleCell::fixed_key(ViewerRole::Guest, false));
    h.rt.kept_by(Own {
        guard: Some(for_process(OURS, role, Arc::new(TrustWindows::default()))),
        game: None,
    });
    h.game_text("ab");
    h.inject(key("KeyQ".into(), true)).unwrap();
    h.inject(key("KeyE".into(), true)).unwrap();
    h.inject(key("KeyR".into(), true)).unwrap();
    // Right after the line's four reports and Q's.
    h.world().then = Some((5, Box::new(|w| w.foreground = OWN_WINDOW)));
    h.run();
    assert_eq!(h.world().key_downs().len(), 3, "the second key did not go");
    assert_eq!(h.rt.typist.lag_max_ms.load(Ordering::Relaxed), 0);
}

/// A fight right after typing: the keys and clicks wait for no window once the line is long gone.
#[test]
fn a_fight_after_typing_does_not_wait_on() {
    // A key and a click, each every 170 ms, for 10 s.
    let mut events = Vec::new();
    for i in 0..60 {
        let (t, code) = (30_000 + i * 170_000, format!("Digit{}", i % 10));
        events.push((t, key(code.clone(), true)));
        events.push((t + 5_000, key(code, false)));
        events.push((t + 85_000, InputMessage::Down { b: 0 }));
        events.push((t + 90_000, InputMessage::Up { b: 0 }));
    }
    for line in [true, false] {
        let mut h = Harness::new();
        if line {
            h.game_text("hello");
        } else {
            // A letter of the other layout, which this window takes by the hotkey only.
            h.world().request_refused = true;
            for down in [true, false] {
                h.inject(InputMessage::Key {
                    d: u8::from(down),
                    code: "KeyQ".into(),
                    key: Some("й".into()),
                    mods: None,
                    src: None,
                })
                .unwrap();
            }
        }
        let lags = play(&mut h, &events);
        let waited = |from: u64, to: u64| {
            let lags = events.iter().zip(&lags);
            let lags = lags.filter(|(event, _)| (from..to).contains(&event.0));
            lags.map(|(_, lag)| *lag).max().unwrap()
        };
        let soon = waited(0, 500_000);
        assert!(soon >= Duration::from_millis(150), "line {line}: {soon:?}");
        let later = waited(1_500_000, u64::MAX);
        assert!(later < Duration::from_millis(60), "line {line}: {later:?}");
    }
}
