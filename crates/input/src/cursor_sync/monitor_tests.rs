//! The planner when the session's picture is a monitor other than the primary, against the
//! simulated Windows (`sim`) with a second monitor of its own scale: the primary's outputs pinned as
//! they were, the three measured layouts, the HID placement's closed loop, the edges, and a change of
//! monitor in the middle of a session. Nothing here touches Windows.
#![allow(clippy::unwrap_used)]

use std::time::{Duration, Instant};

use super::sim::SimCursor;
use super::*;

/// The primary of the measured layouts: 3600×2400 at 150 %.
const PRIMARY_DPI: u32 = 144;

/// A second monitor of 2560×1440: right of the primary at 100 %, left at 125 % (x = −2560), above
/// (y = −1440) — the three layouts measured on the stand.
fn layouts() -> [(Space, u32); 3] {
    [
        (
            Space {
                left: 3600,
                top: 0,
                width: 2560,
                height: 1440,
            },
            96,
        ),
        (
            Space {
                left: -2560,
                top: 0,
                width: 2560,
                height: 1440,
            },
            120,
        ),
        (
            Space {
                left: 0,
                top: -1440,
                width: 2560,
                height: 1440,
            },
            120,
        ),
    ]
}

/// A planner and a simulated PC with `monitor` beside the primary, the session's picture on it.
struct Rig {
    sim: SimCursor,
    sync: CursorSync,
    monitor: Space,
}

impl Rig {
    fn new(monitor: Space, dpi: u32, set: impl FnOnce(&mut SimCursor)) -> Self {
        let now = Instant::now();
        let mut sim = SimCursor::new(PRIMARY_DPI, now);
        sim.monitors.push((monitor, dpi));
        set(&mut sim);
        let mut sync = CursorSync::new();
        sync.begin_session(&mut sim, now);
        sync.set_monitor(Some(monitor));
        Self { sim, sync, monitor }
    }

    fn now(&self) -> Instant {
        self.sim.now
    }

    /// The fraction of the monitor whose pixel is `(px, py)` (monitor-relative), aimed at its centre.
    fn fraction(&self, (px, py): (i32, i32)) -> V {
        (
            (f64::from(px) + 0.5) / f64::from(self.monitor.width),
            (f64::from(py) + 0.5) / f64::from(self.monitor.height),
        )
    }

    /// The most a placement accepted on the monitor may be off: the tolerance, or less than one
    /// count's travel by the settings where one more count would leave the monitor.
    fn accepted_error(&self) -> i32 {
        self.sync
            .place_tolerance()
            .max(self.sync.per_count().ceil() as i32 - 1)
    }

    /// Once on the monitor, the cursor never left it.
    fn assert_stays_on(&self, placed: &Placed, what: &str) {
        if let Some(i) = placed.positions.iter().position(|&p| self.on_monitor(p)) {
            assert!(
                placed.positions[i..].iter().all(|&p| self.on_monitor(p)),
                "{what}: a step left the monitor: {:?}",
                placed.positions
            );
        }
    }

    fn on_monitor(&self, p: (i32, i32)) -> bool {
        self.monitor.contains(p.0, p.1)
    }

    /// An `m` on HID onto monitor pixel `at`, then the placement's loop as the router works it:
    /// a look every 0.5 ms, a step whenever the planner asks for one, within the router's bounds.
    /// The positions the cursor took on the way (after each step showed), the steps written, and
    /// the outcome.
    fn place(&mut self, at: (i32, i32)) -> Placed {
        let t = self.fraction(at);
        let now = self.now();
        let started = now;
        let plan = self.sync.absolute_plan(t, RelPath::Hid, &mut self.sim, now);
        let target = (self.monitor.left + at.0, self.monitor.top + at.1);
        let mut steps = 0u32;
        let mut positions = Vec::new();
        match plan {
            Some(Plan::Place { cx, cy, px, py }) => {
                assert_eq!((px, py), target);
                self.sim.send_counts(cx, cy);
                steps += 1;
            }
            Some(Plan::Nothing) => {}
            other => panic!("{other:?}"),
        }
        loop {
            self.sim.advance(Duration::from_micros(500));
            positions.push(self.sim.position());
            let now = self.now();
            let age = now.saturating_duration_since(started);
            let may_step = age < PLACE_TEST_WAIT && steps < PLACE_TEST_STEPS;
            match self.sync.place(target, may_step, &mut self.sim, now) {
                Placement::There { error } => {
                    return Placed {
                        there: true,
                        steps,
                        error,
                        positions,
                        ms: age.as_secs_f64() * 1000.0,
                    }
                }
                Placement::Off {
                    step: Some((cx, cy)),
                    ..
                } => {
                    self.sim.send_counts(cx, cy);
                    steps += 1;
                }
                Placement::InFlight if age < PLACE_TEST_WAIT => {}
                Placement::InFlight | Placement::Off { step: None, .. } => {
                    let p = self.sim.position();
                    return Placed {
                        there: false,
                        steps,
                        error: (target.0 - p.0, target.1 - p.1),
                        positions,
                        ms: age.as_secs_f64() * 1000.0,
                    };
                }
                Placement::Unreadable => panic!("the simulated cursor is readable"),
            }
        }
    }
}

/// The router's bounds (`fakerinput::PLACE_MAX_STEPS`, `PLACE_MAX_WAIT`), restated for the planner's
/// own tests.
const PLACE_TEST_STEPS: u32 = 12;
const PLACE_TEST_WAIT: Duration = Duration::from_millis(80);

#[derive(Debug)]
struct Placed {
    there: bool,
    steps: u32,
    error: (i32, i32),
    positions: Vec<(i32, i32)>,
    ms: f64,
}

// ── Today's outputs on the primary, pinned ──────────────────────────────────────────────────────

/// The pixel a fraction falls in on the primary, as it was computed before other monitors existed:
/// `floor(t · size)` clamped to the screen (a fraction that is not a number on its first pixel).
#[test]
fn the_primary_pixel_of_a_fraction_is_todays() {
    let table: [(V, (i32, i32)); 8] = [
        ((0.0, 0.0), (0, 0)),
        ((0.5, 0.5), (1800, 1200)),
        ((1.0, 1.0), (3599, 2399)),
        ((0.999_99, 0.000_1), (3599, 0)),
        ((-0.2, 1.7), (0, 2399)),
        ((f64::NAN, f64::INFINITY), (0, 2399)),
        ((0.418_055, 0.571_666), (1504, 1371)),
        ((1.0 / 3.0, 2.0 / 3.0), (1200, 1600)),
    ];
    for (t, want) in table {
        assert_eq!(target_pixel(t, 3600, 2400), want, "{t:?}");
        assert_eq!(map_point(t, None, 3600, 2400), want, "{t:?}");
        assert_eq!(pixel_on(t, Space::primary(3600, 2400)), want, "{t:?}");
    }
    assert_eq!(target_pixel((0.5, 0.5), 0, 2400), (0, 0), "unknown size");
    assert_eq!(target_bounds(None, 3600, 2400), (0, 0, 3599, 2399));
    assert_eq!(target_bounds(None, 0, 0), (0, 0, 0, 0));
}

/// A planner that was never told of another monitor plans exactly as before: a point move is the
/// absolute report onto the primary's pixel with its size, an exact move the counts at the scale, an
/// `m` the primary's pixel — and one told of a monitor and then of the primary again plans the
/// same.
#[test]
fn on_the_primary_the_plans_are_todays() {
    for back_from_a_monitor in [false, true] {
        let now = Instant::now();
        let mut sim = SimCursor::new(PRIMARY_DPI, now);
        let mut sync = CursorSync::new();
        sync.begin_session(&mut sim, now);
        if back_from_a_monitor {
            sync.set_monitor(Some(layouts()[1].0));
            sync.set_monitor(None);
        }
        let point = RelEvent {
            dx: 0.0,
            dy: 0.0,
            x: Some(2000.5 / 3600.0),
            y: Some(1500.5 / 2400.0),
            s: None,
        };
        assert_eq!(
            sync.plan(point, false, RelPath::Hid, &mut sim, now),
            Plan::Absolute {
                px: 2000,
                py: 1500,
                width: 3600,
                height: 2400
            }
        );
        sim.warp(2000, 1500);
        let later = now + Duration::from_millis(50);
        sim.now = later;
        let exact = RelEvent {
            dx: 15.0 / 3600.0,
            dy: 0.0,
            x: None,
            y: None,
            s: None,
        };
        assert_eq!(
            sync.plan(exact, false, RelPath::SendInput, &mut sim, later),
            Plan::Relative { cx: 10, cy: 0 },
            "15 px at 150 % is 10 counts"
        );
        assert_eq!(
            sync.absolute_plan((0.25, 0.75), RelPath::SendInput, &mut sim, later),
            Some(Plan::Absolute {
                px: 900,
                py: 1800,
                width: 3600,
                height: 2400
            })
        );
        assert_eq!(
            sync.absolute((0.25, 0.75), RelPath::Hid, &mut sim, later),
            Some((900, 1800, 3600, 2400))
        );
    }
}

// ── The measured layouts ────────────────────────────────────────────────────────────────────────

/// A fraction of the second monitor falls on its own pixel in each layout — corners, centre, every
/// pixel of its edges — and a fraction outside 0..1 stays on it.
#[test]
fn a_fraction_of_another_monitor_falls_on_its_pixel_in_every_layout() {
    for (m, _) in layouts() {
        for px in 0..m.width {
            for py in [0, m.height / 2, m.height - 1] {
                let t = (
                    (f64::from(px) + 0.5) / f64::from(m.width),
                    (f64::from(py) + 0.5) / f64::from(m.height),
                );
                assert_eq!(
                    map_point_on(t, None, m),
                    (m.left + px, m.top + py),
                    "{m:?} {px},{py}"
                );
            }
        }
        for py in 0..m.height {
            let t = (0.0, (f64::from(py) + 0.5) / f64::from(m.height));
            assert_eq!(map_point_on(t, None, m), (m.left, m.top + py));
        }
        let (x1, y1) = (m.left + m.width - 1, m.top + m.height - 1);
        for (t, want) in [
            ((-3.0, -0.5), (m.left, m.top)),
            ((7.0, 1.0), (x1, m.top + m.height - 1)),
            ((1.0, 0.0), (x1, m.top)),
            ((f64::NAN, 0.5), (m.left, m.top + m.height / 2)),
            ((f64::NEG_INFINITY, f64::INFINITY), (m.left, y1)),
        ] {
            assert_eq!(map_point_on(t, None, m), want, "{m:?} {t:?}");
        }
        assert_eq!(bounds_on(None, m), (m.left, m.top, x1, y1));
    }
}

/// A portrait monitor and one larger than the primary, and the protocol's extremes (16384-wide at
/// ±65536 origins): exact, and no arithmetic overflows.
#[test]
fn portrait_large_and_extreme_monitors_map_without_overflow() {
    let portrait = Space {
        left: 3600,
        top: -400,
        width: 1440,
        height: 2560,
    };
    assert_eq!(map_point_on((0.0, 1.0), None, portrait), (3600, 2159));
    assert_eq!(map_point_on((0.5, 0.5), None, portrait), (4320, 880));
    let large = Space {
        left: -7680,
        top: 0,
        width: 7680,
        height: 4320,
    };
    assert_eq!(map_point_on((1.0, 1.0), None, large), (-1, 4319));
    assert_eq!(map_point_on((0.0, 0.0), None, large), (-7680, 0));
    for (left, top) in [(65_536, 65_536), (-65_536, -65_536), (65_536, -65_536)] {
        let m = Space {
            left,
            top,
            width: 16_384,
            height: 16_384,
        };
        assert_eq!(
            map_point_on((1.0, 1.0), None, m),
            (left + 16_383, top + 16_383)
        );
        assert_eq!(map_point_on((0.0, 0.0), None, m), (left, top));
        assert_eq!(bounds_on(None, m), (left, top, left + 16_383, top + 16_383));
        let share = step_share(
            (f64::from(left), f64::from(top)),
            (16_383.0, 16_383.0),
            m,
            3.0,
        );
        assert!((0.05..=1.0).contains(&share), "{share}");
    }
    // Past `i32`: saturated, never wrapped.
    let edge = Space {
        left: i32::MAX - 10,
        top: 0,
        width: 100,
        height: 10,
    };
    assert_eq!(map_point_on((1.0, 0.0), None, edge).0, i32::MAX);
}

/// The SendInput path on another monitor: a point move and an `m` are its pixel over the virtual
/// desktop, never the primary's absolute event — in each layout, whatever monitor the cursor is on.
#[test]
fn sendinput_on_another_monitor_plans_its_pixel_on_the_desktop() {
    for (m, dpi) in layouts() {
        let mut r = Rig::new(m, dpi, |_| {});
        let at = (m.width - 1, 0);
        let t = r.fraction(at);
        let now = r.now();
        let event = RelEvent {
            dx: 0.0,
            dy: 0.0,
            x: Some(t.0),
            y: Some(t.1),
            s: None,
        };
        // The cursor is on the primary: off the picture's screen, it is put onto the target.
        assert_eq!(
            r.sync
                .plan(event, false, RelPath::SendInput, &mut r.sim, now),
            Plan::Desktop {
                px: m.left + at.0,
                py: m.top
            },
            "{m:?}"
        );
        r.sim.warp(m.left + 10, m.top + 10);
        r.sim.now += Duration::from_millis(50);
        let now = r.now();
        assert_eq!(
            r.sync
                .plan(event, false, RelPath::SendInput, &mut r.sim, now),
            Plan::Desktop {
                px: m.left + at.0,
                py: m.top
            }
        );
        assert_eq!(
            r.sync
                .absolute_plan((0.5, 0.5), RelPath::SendInput, &mut r.sim, now),
            Some(Plan::Desktop {
                px: m.left + m.width / 2,
                py: m.top + m.height / 2
            })
        );
        // The pointer settings are those of the monitor the picture is on.
        assert_eq!(r.sync.settings.map(|s| s.dpi), Some(dpi), "{m:?}");
    }
}

// ── The HID placement's closed loop ─────────────────────────────────────────────────────────────

/// On HID the absolute report cannot reach another monitor: an `m` is relative steps closed on the
/// cursor. From the primary and from the monitor itself, to its corners and centre, at the speeds
/// a hand leaves the slider at, with Windows' acceleration off and on (a curve up to 2.6 times the
/// linear gain, learned as the steps show): on the pixel within the tolerance, within the router's
/// bounds, and once on the monitor the cursor never leaves it.
#[test]
fn a_hid_placement_on_another_monitor_converges_within_its_bounds() {
    let mut worst = (0u32, 0.0f64);
    for (m, dpi) in layouts() {
        for (epp, speed) in [
            (false, 10),
            (false, 6),
            (false, 14),
            (false, 20),
            (true, 6),
            (true, 10),
            (true, 14),
            (true, 20),
        ] {
            let mut r = Rig::new(m, dpi, |sim| {
                sim.epp = epp;
                sim.speed = speed;
            });
            let corners = [
                (0, 0),
                (m.width - 1, 0),
                (0, m.height - 1),
                (m.width - 1, m.height - 1),
                (m.width / 2, m.height / 2),
                (17, m.height - 3),
            ];
            for at in corners {
                let placed = r.place(at);
                assert!(
                    placed.there,
                    "{m:?} epp={epp} speed={speed} {at:?}: {placed:?}"
                );
                let accepted = r.accepted_error();
                assert!(
                    placed.error.0.abs() <= accepted && placed.error.1.abs() <= accepted,
                    "{placed:?}"
                );
                assert!(r.on_monitor(*placed.positions.last().unwrap()));
                let first_on = placed.positions.iter().position(|&p| r.on_monitor(p));
                if let Some(i) = first_on {
                    assert!(
                        placed.positions[i..].iter().all(|&p| r.on_monitor(p)),
                        "{m:?} epp={epp} {at:?}: a step left the monitor: {:?}",
                        placed.positions
                    );
                }
                worst = (worst.0.max(placed.steps), worst.1.max(placed.ms));
                // The next placement starts a little later, as the next tap would.
                r.sim.advance(Duration::from_millis(50));
            }
            // Back to the primary's side and onto the monitor again: from off it.
            r.sim.warp(1800, 1200);
            r.sim.now += Duration::from_millis(50);
            let placed = r.place((m.width / 3, m.height / 3));
            assert!(placed.there, "{m:?} from the primary: {placed:?}");
        }
    }
    assert!(worst.0 <= PLACE_TEST_STEPS && worst.1 < 80.0, "{worst:?}");
}

/// A placement whose reports Windows drops (a deaf device, an administrator window over it): never
/// there; the steps stop at the bound and the loop ends within its time — nothing spins.
#[test]
fn a_placement_that_cannot_converge_is_bounded() {
    let (m, dpi) = layouts()[1];
    let mut r = Rig::new(m, dpi, |sim| sim.deaf = true);
    let placed = r.place((100, 100));
    assert!(!placed.there, "{placed:?}");
    assert!(placed.steps <= PLACE_TEST_STEPS, "{placed:?}");
    assert!(placed.ms <= 80.5, "{placed:?}");
}

/// A gain Windows applies other than the model says (the model wrong, EPP off), up to twice it: still
/// there within the bounds — every step is computed from where the cursor is seen.
#[test]
fn a_placement_with_a_wrong_gain_still_converges() {
    for extra in [0.6, 1.2, 2.0] {
        let (m, dpi) = layouts()[0];
        let mut r = Rig::new(m, dpi, |sim| sim.extra_gain = extra);
        for at in [(100, 100), (2400, 1300), (1280, 720), (0, 0), (2559, 1439)] {
            let placed = r.place(at);
            // Twice the gain the settings say: one count is two pixels, so an edge pixel may be
            // out of whole counts' reach within the settings' shortfall — refused then, never
            // taken as there farther off.
            let edge = at.0 == 0 || at.1 == 0 || at.0 == m.width - 1 || at.1 == m.height - 1;
            assert!(
                placed.there || (extra > 1.5 && edge),
                "gain ×{extra} {at:?}: {placed:?}"
            );
            if placed.there {
                let accepted = r.accepted_error();
                assert!(
                    placed.error.0.abs() <= accepted && placed.error.1.abs() <= accepted,
                    "gain ×{extra} {at:?}: {placed:?}"
                );
            }
            r.assert_stays_on(&placed, "wrong gain");
            r.sim.advance(Duration::from_millis(50));
        }
    }
}

// ── Exact moves stay on the monitor ─────────────────────────────────────────────────────────────

/// A visible cursor on another monitor moved by the hand (no target, the phone's finger modes):
/// pushed against each edge of the monitor it stops there — not onto the primary next door — and
/// what rounding carried is not kept against the edge: the hand back moves it back at once.
#[test]
fn exact_moves_on_another_monitor_stop_at_each_of_its_edges() {
    for (m, dpi) in layouts() {
        for (path, epp) in [
            (RelPath::Hid, false),
            (RelPath::SendInput, false),
            (RelPath::Hid, true),
            (RelPath::SendInput, true),
        ] {
            for (dir, edge) in [
                ((-1.0, 0.0), 'l'),
                ((1.0, 0.0), 'r'),
                ((0.0, -1.0), 't'),
                ((0.0, 1.0), 'b'),
            ] {
                let mut r = Rig::new(m, dpi, |sim| sim.epp = epp);
                r.sim.warp(m.left + m.width / 2, m.top + m.height / 2);
                r.sim.now += Duration::from_millis(50);
                let hand = |k: f64| RelEvent {
                    dx: dir.0 * k / f64::from(m.width),
                    dy: dir.1 * k / f64::from(m.height),
                    x: None,
                    y: None,
                    s: None,
                };
                // Far past the edge, in strokes of 37.3 px.
                for _ in 0..200 {
                    r.sim.advance(Duration::from_millis(16));
                    let now = r.now();
                    if let Plan::Relative { cx, cy } =
                        r.sync.plan(hand(37.3), false, path, &mut r.sim, now)
                    {
                        r.sim.send_counts(cx, cy);
                    }
                    assert!(
                        r.on_monitor(r.sim.position()),
                        "{m:?} {edge} epp={epp}: left the monitor at {:?}",
                        r.sim.position()
                    );
                }
                // With acceleration on a fast push may stop short; the hand's slow move then reaches
                // the edge row.
                for _ in 0..40 {
                    r.sim.advance(Duration::from_millis(16));
                    let now = r.now();
                    if let Plan::Relative { cx, cy } =
                        r.sync.plan(hand(2.0), false, path, &mut r.sim, now)
                    {
                        r.sim.send_counts(cx, cy);
                    }
                    assert!(r.on_monitor(r.sim.position()));
                }
                r.sim.advance(Duration::from_millis(16));
                let at_edge = r.sim.position();
                // On the edge pixel, or as near as whole counts reach (a count is 1.25 px at 125 %).
                let short = match edge {
                    'l' => at_edge.0 - m.left,
                    'r' => m.left + m.width - 1 - at_edge.0,
                    't' => at_edge.1 - m.top,
                    _ => m.top + m.height - 1 - at_edge.1,
                };
                assert!(
                    (0..=1).contains(&short),
                    "{m:?} {edge} epp={epp}: stopped at {at_edge:?}"
                );
                // Back by 30 px: it moves back by 30 px (within what whole counts allow).
                let now = r.now();
                if let Plan::Relative { cx, cy } =
                    r.sync.plan(hand(-30.0), false, path, &mut r.sim, now)
                {
                    r.sim.send_counts(cx, cy);
                }
                r.sim.advance(Duration::from_millis(16));
                let back = r.sim.position();
                let moved = (back.0 - at_edge.0).abs() + (back.1 - at_edge.1).abs();
                assert!(
                    (28..=32).contains(&moved),
                    "{m:?} {edge} epp={epp}: moved {moved} px back ({at_edge:?} -> {back:?})"
                );
            }
        }
    }
}

// ── A change of monitor in the middle of a session ──────────────────────────────────────────────

/// The picture moves to another monitor and back: nothing in flight or aimed is carried over, the
/// pointer settings are read again for the new screen's scale, and the next plans are the new
/// screen's — the primary's exactly as before.
#[test]
fn a_change_of_monitor_resets_the_planner_and_rereads_the_scale() {
    let (m, dpi) = layouts()[1];
    let now = Instant::now();
    let mut sim = SimCursor::new(PRIMARY_DPI, now);
    sim.monitors.push((m, dpi));
    let mut sync = CursorSync::new();
    sync.begin_session(&mut sim, now);
    // An exact stroke on the primary leaves an aim and sends in flight.
    let hand = RelEvent {
        dx: 20.0 / 3600.0,
        dy: 0.0,
        x: None,
        y: None,
        s: Some(1),
    };
    if let Plan::Relative { cx, cy } = sync.plan(hand, false, RelPath::Hid, &mut sim, now) {
        sim.send_counts(cx, cy);
    }
    assert!(sync.aim.is_some() && !sync.pending.is_empty());
    let reads = sim.settings_reads;
    sync.set_monitor(Some(m));
    assert!(sync.aim.is_none() && sync.pending.is_empty() && sync.last_seen.is_none());
    assert_eq!(sync.mode, None);
    assert_eq!(sync.monitor(), Some(m));
    let later = now + Duration::from_millis(5);
    let plan = sync.absolute_plan((0.5, 0.5), RelPath::SendInput, &mut sim, later);
    assert_eq!(
        plan,
        Some(Plan::Desktop {
            px: m.left + m.width / 2,
            py: m.top + m.height / 2
        })
    );
    assert!(sim.settings_reads > reads, "the scale is read again");
    assert_eq!(sync.settings.map(|s| s.dpi), Some(dpi));
    // The same monitor again changes nothing.
    let pending = sync.pending.len();
    sync.set_monitor(Some(m));
    assert_eq!(sync.pending.len(), pending);
    // Back to the primary: the primary's plans and scale.
    sync.set_monitor(None);
    let back = later + Duration::from_millis(5);
    assert_eq!(
        sync.absolute_plan((0.5, 0.5), RelPath::Hid, &mut sim, back),
        Some(Plan::Absolute {
            px: 1800,
            py: 1200,
            width: 3600,
            height: 2400
        })
    );
    // The next `r` reads the primary's scale again (an `m` on the primary needs none: the absolute
    // report is not scaled).
    let hand = RelEvent {
        dx: 1.0 / 3600.0,
        dy: 0.0,
        x: None,
        y: None,
        s: None,
    };
    let _ = sync.plan(hand, false, RelPath::Hid, &mut sim, back);
    assert_eq!(sync.settings.map(|s| s.dpi), Some(PRIMARY_DPI));
}

/// The path flips with the monitor: on the primary HID has its absolute report; on another monitor
/// the same `m` is a relative placement on HID and a desktop-wide event on `SendInput`.
#[test]
fn the_path_of_an_absolute_move_follows_the_monitor() {
    let (m, dpi) = layouts()[0];
    let mut r = Rig::new(m, dpi, |_| {});
    let now = r.now();
    assert!(matches!(
        r.sync
            .absolute_plan((0.5, 0.5), RelPath::Hid, &mut r.sim, now),
        Some(Plan::Place { .. })
    ));
    assert!(matches!(
        r.sync
            .absolute_plan((0.5, 0.5), RelPath::SendInput, &mut r.sim, now),
        Some(Plan::Desktop { .. })
    ));
    r.sync.set_monitor(None);
    assert!(matches!(
        r.sync
            .absolute_plan((0.5, 0.5), RelPath::Hid, &mut r.sim, now),
        Some(Plan::Absolute { .. })
    ));
    // The primary-only helper says nothing for another monitor (a caller that does not know of it).
    r.sync.set_monitor(Some(m));
    assert_eq!(
        r.sync.absolute((0.5, 0.5), RelPath::Hid, &mut r.sim, now),
        None
    );
}

/// The ray toward a target is cut where a gain `ceiling` times the model's would carry the cursor
/// off the screen; a target in the middle of the screen takes the whole step.
#[test]
fn a_step_never_overshoots_the_screen_at_its_ceiling() {
    let (m, _) = layouts()[1];
    let centre = (f64::from(m.left + 1280), f64::from(m.top + 720));
    // From the centre to 10 px from the right edge (x = -11): at 3× it would go 2·1269 px further.
    let to = (f64::from(m.left + m.width - 11), centre.1);
    let error = (to.0 - centre.0, 0.0);
    let share = step_share(centre, error, m, 3.0);
    let landed = centre.0 + error.0 * share * 3.0;
    assert!(landed <= f64::from(m.left + m.width - 1) + 1e-9, "{landed}");
    assert!(share > 0.3, "{share}");
    // A short hop in the middle: whole.
    assert!((step_share(centre, (10.0, 10.0), m, 3.0) - 1.0).abs() < 1e-12);
    // From the primary into the monitor on its left: not past its far (left) edge.
    let from = (1800.0, 700.0);
    let target = (f64::from(m.left + 5), 700.0);
    let error = (target.0 - from.0, 0.0);
    let share = step_share(from, error, m, 1.25);
    assert!(from.0 + error.0 * share * 1.25 >= f64::from(m.left) - 1e-9);
}

/// Whole counts never round a step past the monitor's edge: cut to what keeps the cursor on it, on
/// either side; a cursor off the monitor (coming in) is cut only at the far edge.
#[test]
fn whole_counts_are_cut_at_the_monitors_edge() {
    let above = layouts()[2].0;
    // 3 px under the bottom edge pixel (y = -1), 1.25 px a count: 2 counts would land at -0.5.
    assert_eq!(keep_on((5, -3), (0, 2), 1.25, above), (0, 1));
    assert_eq!(keep_on((5, -1), (0, 1), 1.25, above), (0, 0));
    // Away from that edge: not cut.
    assert_eq!(keep_on((5, -3), (-4, -2), 1.25, above), (-4, -2));
    // From the primary below, coming up: cut only past the top edge (y = -1440).
    assert_eq!(keep_on((5, 10), (0, -900), 1.25, above), (0, -900));
    assert_eq!(keep_on((5, 10), (0, -2000), 1.25, above), (0, -1160));
    // Extremes and a gain that is not a number: nothing overflows, nothing is invented.
    let far = Space {
        left: 65_536,
        top: -65_536,
        width: 16_384,
        height: 16_384,
    };
    assert_eq!(
        keep_on((65_536, -65_536), (i32::MAX, i32::MIN), 1.0, far),
        (16_383, 0)
    );
    assert_eq!(keep_on((0, 0), (7, 7), f64::NAN, far), (7, 7));
}

// ── Onto the monitor from just beside it, and every pixel of its border ─────────────────────────

/// The live finding the simulator now models: where a 125 % monitor meets a 150 % primary, a move
/// that crosses within a few pixels of their corner does not cross — Windows holds the cursor
/// there. A step aimed straight from one pixel short of the corner at the top row (what the
/// planner did) leaves the cursor where it is, every time.
#[test]
fn the_simulated_windows_holds_the_cursor_at_a_corner_where_monitors_meet() {
    let (m, dpi) = layouts()[0];
    let now = Instant::now();
    let mut sim = SimCursor::new(PRIMARY_DPI, now);
    sim.monitors.push((m, dpi));
    sim.warp(3599, 1);
    for _ in 0..5 {
        sim.send_counts(1, 0);
        sim.advance(Duration::from_millis(5));
        assert_eq!(sim.position(), (3599, 1));
    }
    // Away from the corner the same count crosses.
    sim.warp(3599, 300);
    sim.send_counts(1, 0);
    sim.advance(Duration::from_millis(5));
    assert_eq!(sim.position(), (3600, 300));
}

/// The border pixels a placement is checked on: the corners, the pixels next to them along both
/// edges, and a few along each edge (`every` pixels apart; 1: all of them).
fn border(m: Space, every: i32) -> Vec<(i32, i32)> {
    let (w, h) = (m.width, m.height);
    let mut out = Vec::new();
    for x in (0..w)
        .step_by(every as usize)
        .chain([1, 2, w - 3, w - 2, w - 1])
    {
        out.push((x, 0));
        out.push((x, h - 1));
    }
    for y in (0..h)
        .step_by(every as usize)
        .chain([1, 2, h - 3, h - 2, h - 1])
    {
        out.push((0, y));
        out.push((w - 1, y));
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// From one pixel beside each edge and each corner of the monitor (where that pixel is on the
/// primary), with the primary and the monitor at either scale (150 % beside 125 % and the reverse)
/// and the pointer speed at the middle and the fastest: every border pixel tried is placed on,
/// within the bounds; no accepted placement ends off the monitor; once on it the cursor never left.
#[test]
fn a_placement_from_just_beside_the_monitor_reaches_its_border() {
    for (m, _) in layouts() {
        let (x1, y1) = (m.left + m.width, m.top + m.height);
        let beside = [
            (m.left - 1, m.top),
            (m.left - 1, m.top + m.height / 2),
            (m.left - 1, y1 - 1),
            (x1, m.top),
            (x1, m.top + m.height / 2),
            (x1, y1 - 1),
            (m.left, m.top - 1),
            (m.left + m.width / 2, m.top - 1),
            (x1 - 1, m.top - 1),
            (m.left, y1),
            (m.left + m.width / 2, y1),
            (x1 - 1, y1),
            (m.left - 1, m.top - 1),
            (x1, y1),
        ];
        for (primary_dpi, monitor_dpi) in [(144, 120), (120, 144)] {
            for speed in [10, 20] {
                for start in beside {
                    if !Space::primary(3600, 2400).contains(start.0, start.1) {
                        continue;
                    }
                    let mut r = Rig::new(m, monitor_dpi, |sim| {
                        sim.dpi = primary_dpi;
                        sim.speed = speed;
                    });
                    for at in border(m, 97) {
                        r.sim.warp(start.0, start.1);
                        r.sim.advance(Duration::from_millis(50));
                        let placed = r.place(at);
                        let what = format!(
                            "{m:?} {primary_dpi}/{monitor_dpi} dpi speed {speed} from {start:?} \
                             to {at:?}"
                        );
                        assert!(placed.there, "{what}: {placed:?}");
                        let accepted = r.accepted_error();
                        assert!(
                            placed.error.0.abs() <= accepted && placed.error.1.abs() <= accepted,
                            "{what}: {placed:?}"
                        );
                        assert!(r.on_monitor(*placed.positions.last().unwrap()), "{what}");
                        r.assert_stays_on(&placed, &what);
                        assert!(
                            placed.steps <= PLACE_TEST_STEPS && placed.ms < 80.0,
                            "{what}"
                        );
                    }
                }
            }
        }
    }
}

/// Every pixel of the monitor's border rows and columns, from the middle of the primary, at either
/// scale order: placed on, on the monitor, within the bounds (every pixel at the middle speed;
/// every fifth at the fastest).
#[test]
fn every_border_pixel_of_the_monitor_is_placed_on() {
    for (m, _) in layouts() {
        for (primary_dpi, monitor_dpi) in [(144, 120), (120, 144)] {
            for (speed, every) in [(10, 1), (20, 5)] {
                let mut r = Rig::new(m, monitor_dpi, |sim| {
                    sim.dpi = primary_dpi;
                    sim.speed = speed;
                });
                for at in border(m, every) {
                    r.sim.warp(1800, 1200);
                    r.sim.advance(Duration::from_millis(50));
                    let placed = r.place(at);
                    let what = format!("{m:?} {primary_dpi}/{monitor_dpi} speed {speed} {at:?}");
                    assert!(placed.there, "{what}: {placed:?}");
                    let accepted = r.accepted_error();
                    assert!(
                        placed.error.0.abs() <= accepted && placed.error.1.abs() <= accepted,
                        "{what}: {placed:?}"
                    );
                    assert!(r.on_monitor(*placed.positions.last().unwrap()), "{what}");
                    assert!(
                        placed.steps <= PLACE_TEST_STEPS && placed.ms < 80.0,
                        "{what}"
                    );
                }
            }
        }
    }
}

/// The PC's own mouse moves the cursor away in the middle of a placement: the loop follows it
/// within its bounds — there, or refused at its bounds; never a step off its count.
#[test]
fn the_pcs_own_mouse_during_a_placement_is_bounded() {
    let (m, dpi) = layouts()[1];
    let mut r = Rig::new(m, dpi, |_| {});
    let t = r.fraction((1000, 700));
    let now = r.now();
    let Some(Plan::Place { cx, cy, .. }) = r.sync.absolute_plan(t, RelPath::Hid, &mut r.sim, now)
    else {
        panic!("a placement");
    };
    r.sim.send_counts(cx, cy);
    r.sim.advance(Duration::from_millis(1));
    // Someone else's mouse: somewhere else entirely, before the step shows.
    r.sim.warp(200, 2000);
    let target = (m.left + 1000, m.top + 700);
    let started = now;
    let mut steps = 1;
    let outcome = loop {
        r.sim.advance(Duration::from_micros(500));
        let now = r.now();
        let age = now - started;
        let may = age < PLACE_TEST_WAIT && steps < PLACE_TEST_STEPS;
        match r.sync.place(target, may, &mut r.sim, now) {
            Placement::There { .. } => break true,
            Placement::Off {
                step: Some((cx, cy)),
                ..
            } => {
                r.sim.send_counts(cx, cy);
                steps += 1;
            }
            Placement::InFlight if age < PLACE_TEST_WAIT => {}
            _ => break false,
        }
        assert!(age < PLACE_TEST_WAIT + Duration::from_millis(1), "bounded");
    };
    if outcome {
        let p = r.sim.position();
        assert!(r.on_monitor(p) && (p.0 - target.0).abs() <= 1 && (p.1 - target.1).abs() <= 1);
    }
    assert!(steps <= PLACE_TEST_STEPS);
}

// ── Three monitors ──────────────────────────────────────────────────────────────────────────────

fn sp(left: i32, top: i32, width: i32, height: i32) -> Space {
    Space {
        left,
        top,
        width,
        height,
    }
}

/// A placement onto `m` among `others` (each with its scale) from `start`: placed, on the monitor,
/// within the bounds.
fn place_among(m: Space, dpi: u32, others: &[(Space, u32)], start: (i32, i32), at: (i32, i32)) {
    let others = others.to_vec();
    let mut r = Rig::new(m, dpi, move |sim| sim.monitors.extend(others));
    r.sim.warp(start.0, start.1);
    r.sim.advance(Duration::from_millis(50));
    let placed = r.place(at);
    let what = format!("{m:?} from {start:?} to {at:?}");
    assert!(placed.there, "{what}: {placed:?}");
    assert!(r.on_monitor(*placed.positions.last().unwrap()), "{what}");
    let accepted = r.accepted_error();
    assert!(
        placed.error.0.abs() <= accepted && placed.error.1.abs() <= accepted,
        "{what}: {placed:?}"
    );
    assert!(
        placed.steps <= PLACE_TEST_STEPS && placed.ms < 80.0,
        "{what}: {placed:?}"
    );
}

/// Three monitors in a row (the primary, one at 100 %, one at 125 %): from the far end of the
/// primary to the far end of the last one (over the middle one), from the last one back onto the
/// middle one, and from the primary onto the middle one.
#[test]
fn a_placement_across_three_monitors_in_a_row_converges() {
    let middle = (sp(3600, 0, 2560, 1440), 96);
    let last = (sp(6160, 0, 1920, 1080), 120);
    for at in [(1919, 540), (1900, 10), (0, 1079)] {
        place_among(last.0, last.1, &[middle], (100, 500), at);
    }
    for at in [(0, 0), (1280, 720), (2559, 1439), (2559, 5)] {
        place_among(middle.0, middle.1, &[last], (8000, 500), at);
        place_among(middle.0, middle.1, &[last], (100, 2300), at);
    }
}
