//! A simulated Windows cursor for the tests, on a virtual clock: what Windows does with the reports the
//! planner asks for. Relative counts move the cursor by `S × speed factor` physical px each (EPP off,
//! as measured: 1.5 px per count at 150 %) or along a nonlinear curve of the report's size (EPP on),
//! with Windows' sub-pixel remainder kept and the cursor clamped to the screen (and to a
//! monitor on its left, when there is one); an absolute HID report
//! lands where Windows maps FakerInput's `0..32767` (`floor(X · width / 32768)`, the probe's data). Each input
//! shows in [`CursorWorld::look`] only after [`SimCursor::delay`], like `GetCursorPos` ~2 ms after a
//! report. Nothing here touches Windows.
#![allow(clippy::unwrap_used)]

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use super::{
    magnitude, speed_factor, CursorLook, CursorWorld, ForegroundInfo, PointerSettings, Space, V,
};

#[derive(Clone, Copy, Debug)]
enum Input {
    Counts(i32, i32),
    Pixel(i32, i32),
}

#[derive(Clone)]
pub(crate) struct SimCursor {
    pub(crate) width: i32,
    pub(crate) height: i32,
    /// A second monitor of this width to the primary's left (its pixels at negative x, the
    /// primary's rows); 0 for none. Relative counts reach it, the absolute report does not.
    pub(crate) left_monitor: i32,
    /// Other monitors of the virtual desktop, each with its own scale (`dpi`): the cursor goes
    /// anywhere on the union of them and the primary, clamped to the nearest monitor like Windows
    /// clamps it, and a relative count moves it by the scale of the monitor it is on. The absolute
    /// report still covers the primary only (measured). Empty: the primary alone (and
    /// [`Self::left_monitor`]).
    pub(crate) monitors: Vec<(Space, u32)>,
    pub(crate) dpi: u32,
    pub(crate) epp: bool,
    pub(crate) speed: u32,
    /// Windows' own position, with its sub-pixel remainder.
    pos: V,
    pub(crate) showing: bool,
    pub(crate) suppressed: bool,
    /// `GetCursorInfo` fails (another desktop has the input).
    pub(crate) unreadable: bool,
    /// How long an input takes to show.
    pub(crate) delay: Duration,
    pub(crate) now: Instant,
    queue: VecDeque<(Instant, Input)>,
    /// Every relative report applied: its counts and the px it moved (for the tests' own checks).
    pub(crate) applied: Vec<((i32, i32), V)>,
    /// A gain the planner cannot know about (Windows doing something else than the model says).
    pub(crate) extra_gain: f64,
    /// Inputs are dropped without a trace (UIPI: `SendInput` over an elevated window).
    pub(crate) deaf: bool,
    pub(crate) foreground: usize,
    pub(crate) foreground_elevated: bool,
    pub(crate) settings_reads: u32,
}

/// How near a corner where monitors meet Windows holds the cursor ([`SimCursor::cross`]).
const STICKY_CORNER_PX: f64 = 6.0;

/// EPP's gain factor for a report of this size (counts, Windows' magnitude): slow moves slower than
/// linear, fast ones up to 2.6 times — the shape of Windows' default curve, not its numbers.
pub(crate) fn epp_curve(size: f64) -> f64 {
    if size <= 2.0 {
        0.5
    } else if size <= 10.0 {
        0.5 + (size - 2.0) * 0.15
    } else if size <= 40.0 {
        1.7 + (size - 10.0) * 0.03
    } else {
        2.6
    }
}

impl SimCursor {
    /// A 3600×2400 screen at `dpi`, EPP off, speed 10, the cursor showing at (1000, 1000), inputs
    /// showing 2 ms later.
    pub(crate) fn new(dpi: u32, now: Instant) -> Self {
        Self {
            width: 3600,
            height: 2400,
            left_monitor: 0,
            monitors: Vec::new(),
            dpi,
            epp: false,
            speed: 10,
            pos: (1000.0, 1000.0),
            showing: true,
            suppressed: false,
            unreadable: false,
            delay: Duration::from_millis(2),
            now,
            queue: VecDeque::new(),
            applied: Vec::new(),
            extra_gain: 1.0,
            deaf: false,
            foreground: 0x10,
            foreground_elevated: false,
            settings_reads: 0,
        }
    }

    /// The scale (dpi) of the monitor at `p`: an extra monitor's, else the primary's.
    fn dpi_at(&self, p: (i32, i32)) -> u32 {
        self.monitors
            .iter()
            .find(|(m, _)| m.contains(p.0, p.1))
            .map_or(self.dpi, |&(_, dpi)| dpi)
    }

    /// Px per count Windows gives one report of these counts.
    pub(crate) fn gain(&self, counts: (i32, i32)) -> f64 {
        let scale = f64::from(self.dpi_at(self.position())) / 96.0;
        let linear = scale * speed_factor(self.speed) * self.extra_gain;
        if self.epp {
            linear * epp_curve(magnitude((f64::from(counts.0), f64::from(counts.1))))
        } else {
            linear
        }
    }

    pub(crate) fn send_counts(&mut self, cx: i32, cy: i32) {
        if self.deaf {
            return;
        }
        self.queue
            .push_back((self.now + self.delay, Input::Counts(cx, cy)));
    }

    /// FakerInput's absolute report as Windows maps it (measured: `floor(X · width / 32768)`).
    pub(crate) fn send_absolute_wire(&mut self, x: u16, y: u16) {
        if self.deaf {
            return;
        }
        let px = (i64::from(x) * i64::from(self.width) / 32768) as i32;
        let py = (i64::from(y) * i64::from(self.height) / 32768) as i32;
        self.queue
            .push_back((self.now + self.delay, Input::Pixel(px, py)));
    }

    /// `SendInput` onto a pixel, or by counts: it shows sooner than a report (measured: 0.3 ms).
    pub(crate) fn sendinput_pixel(&mut self, px: i32, py: i32) {
        self.push_sendinput(Input::Pixel(px, py));
    }

    pub(crate) fn sendinput_counts(&mut self, cx: i32, cy: i32) {
        self.push_sendinput(Input::Counts(cx, cy));
    }

    fn push_sendinput(&mut self, input: Input) {
        if !self.deaf {
            let at = self.now + Duration::from_micros(300);
            self.queue.push_back((at, input));
        }
    }

    /// Move the clock and apply what has come due.
    pub(crate) fn advance(&mut self, by: Duration) {
        self.now += by;
        self.settle();
    }

    fn settle(&mut self) {
        while let Some(&(at, input)) = self.queue.front() {
            if at > self.now {
                break;
            }
            self.queue.pop_front();
            match input {
                Input::Counts(cx, cy) => {
                    let g = self.gain((cx, cy));
                    let before = self.position();
                    let from = self.pos;
                    self.pos = (
                        self.pos.0 + f64::from(cx) * g,
                        self.pos.1 + f64::from(cy) * g,
                    );
                    if !self.cross(from) {
                        self.clamp();
                    }
                    let after = self.position();
                    self.applied.push((
                        (cx, cy),
                        (f64::from(after.0 - before.0), f64::from(after.1 - before.1)),
                    ));
                }
                Input::Pixel(px, py) => {
                    self.pos = (f64::from(px), f64::from(py));
                    self.clamp();
                }
            }
        }
    }

    /// Windows' rules for a relative move that leaves the monitor it starts on (with other
    /// monitors set): one that would end on no monitor is clamped to the one it is on (it does not
    /// jump onto another), and one that crosses to another monitor within [`STICKY_CORNER_PX`] of a
    /// corner of either is clamped to it too — Windows holds the cursor
    /// there so a corner button is easy to hit (measured: stuck one pixel short of the corner where
    /// a 125 % monitor meets a 150 % primary). `true` when it applied one (the position is set).
    fn cross(&mut self, from: V) -> bool {
        if self.monitors.is_empty() {
            return false;
        }
        let rects: Vec<Space> = std::iter::once(Space::primary(self.width, self.height))
            .chain(self.monitors.iter().map(|&(m, _)| m))
            .collect();
        let on = |r: &Space, p: V| {
            p.0 >= f64::from(r.left)
                && p.0 < f64::from(r.left) + f64::from(r.width)
                && p.1 >= f64::from(r.top)
                && p.1 < f64::from(r.top) + f64::from(r.height)
        };
        let Some(source) = rects.iter().copied().find(|r| on(r, from)) else {
            return false;
        };
        let to = self.pos;
        if on(&source, to) {
            return false;
        }
        let edge = |r: &Space| {
            (
                f64::from(r.left),
                f64::from(r.top),
                f64::from(r.left) + f64::from(r.width),
                f64::from(r.top) + f64::from(r.height),
            )
        };
        let (l, t, r, b) = edge(&source);
        // Where the move leaves the source.
        let d = (to.0 - from.0, to.1 - from.1);
        let leave = |p: f64, dp: f64, lo: f64, hi: f64| {
            if dp > 0.0 {
                (hi - p) / dp
            } else if dp < 0.0 {
                (lo - p) / dp
            } else {
                f64::INFINITY
            }
        };
        let k = leave(from.0, d.0, l, r)
            .min(leave(from.1, d.1, t, b))
            .clamp(0.0, 1.0);
        let exit = (from.0 + d.0 * k, from.1 + d.1 * k);
        let near_corner = |rect: &Space| {
            let (l, t, r, b) = edge(rect);
            let near = |v: f64, a: f64, z: f64| {
                (v - a).abs() <= STICKY_CORNER_PX || (v - z).abs() <= STICKY_CORNER_PX
            };
            near(exit.0, l, r) && near(exit.1, t, b)
        };
        let dest = rects.iter().copied().find(|r| on(r, to));
        let stop = match dest {
            None => true,
            Some(dest) => near_corner(&source) || near_corner(&dest),
        };
        if !stop {
            return false;
        }
        // Kept on the source: clamped to it, as on a single monitor (it slides along the edge).
        self.pos = (to.0.clamp(l, r - 1e-6), to.1.clamp(t, b - 1e-6));
        true
    }

    fn clamp(&mut self) {
        if !self.monitors.is_empty() {
            // The union of the monitors: a point on none of them goes to the nearest point of one.
            let primary = Space::primary(self.width, self.height);
            let all = std::iter::once(primary).chain(self.monitors.iter().map(|&(m, _)| m));
            let (x, y) = self.pos;
            let mut best: Option<(f64, V)> = None;
            for m in all {
                let cx = x.clamp(f64::from(m.left), f64::from(m.left + m.width) - 1e-6);
                let cy = y.clamp(f64::from(m.top), f64::from(m.top + m.height) - 1e-6);
                let d = (cx - x).hypot(cy - y);
                if best.is_none_or(|(bd, _)| d < bd) {
                    best = Some((d, (cx, cy)));
                }
            }
            if let Some((_, p)) = best {
                self.pos = p;
            }
            return;
        }
        self.pos = (
            self.pos
                .0
                .clamp(-f64::from(self.left_monitor), f64::from(self.width - 1)),
            self.pos.1.clamp(0.0, f64::from(self.height - 1)),
        );
    }

    /// Someone else puts the cursor here (the PC's own mouse, a game's warp): at once.
    pub(crate) fn warp(&mut self, x: i32, y: i32) {
        self.pos = (f64::from(x), f64::from(y));
        self.clamp();
    }

    /// Where the cursor will be once everything sent so far has shown (the clock untouched): where
    /// a button report sent now lands, the device applying its reports in order.
    pub(crate) fn position_after_sent(&self) -> (i32, i32) {
        let mut ahead = self.clone();
        ahead.now = ahead
            .queue
            .back()
            .map_or(ahead.now, |&(at, _)| ahead.now.max(at));
        ahead.settle();
        ahead.position()
    }

    /// Where `GetCursorPos` says the cursor is.
    pub(crate) fn position(&self) -> (i32, i32) {
        (
            (self.pos.0 + 1e-9).floor() as i32,
            (self.pos.1 + 1e-9).floor() as i32,
        )
    }

    /// Everything sent has shown.
    pub(crate) fn drain(&mut self) {
        self.advance(self.delay + Duration::from_millis(1));
    }
}

impl CursorWorld for SimCursor {
    fn look(&mut self) -> Result<CursorLook, String> {
        self.settle();
        if self.unreadable {
            return Err("simulated: another desktop has the input".to_owned());
        }
        let (x, y) = self.position();
        Ok(CursorLook {
            x,
            y,
            showing: self.showing,
            suppressed: self.suppressed,
        })
    }

    fn screen(&mut self) -> (i32, i32) {
        (self.width, self.height)
    }

    fn settings(&mut self) -> Result<PointerSettings, String> {
        self.settings_at((0, 0))
    }

    fn settings_at(&mut self, at: (i32, i32)) -> Result<PointerSettings, String> {
        self.settings_reads += 1;
        Ok(PointerSettings {
            dpi: self.dpi_at(at),
            epp: self.epp,
            speed: self.speed,
            thresholds: if self.epp { (6, 10) } else { (0, 0) },
            awareness: "per-monitor aware",
        })
    }

    fn foreground(&mut self) -> usize {
        self.foreground
    }

    fn describe_foreground(&mut self, _window: usize) -> ForegroundInfo {
        ForegroundInfo {
            pid: 4242,
            exe: Ok("ScrydeGame.bin".to_owned()),
            elevated: Ok(self.foreground_elevated),
            agent_elevated: Ok(false),
        }
    }
}
