//! Stills: what one still of a place costs, and whether a second capture of a window the session
//! already captures disturbs it (`afklink_core::stills`, the contract's `places.ts` rule 11). Prints
//! numbers, never a verdict: the measurement list decides the Windows source from them.
//!
//! ## Run it
//!
//! In the interactive desktop session, with the game (or any window that repaints) open and **no
//! live session of the agent** (phase 1's held capture stands in for the session's; a real one
//! would be a third capture of the window), from `agent\`:
//!
//! ```text
//! set AFK_STILLS_HWND=0x1234
//! set AFK_STILLS_HWNDS=0x1234,0x5678,0x9abc
//! cargo test -p afklink-capture --release --lib stills_probe -- --ignored --nocapture
//! ```
//!
//! - `AFK_STILLS_HWND`: the window the "session" holds and the stills are taken of (hex or
//!   decimal); without it, the foreground window when the probe starts.
//! - `AFK_STILLS_HWNDS`: the places for the 4- and 9-place phase, cycled to the count; without it,
//!   that one window again and again.
//! - `AFK_STILLS_N`: stills per phase (1..=200, default 20).
//!
//! `one_still_live` below is apart: one still through the agent's own source, to a file.
//!
//! ## Phases, in the order of the measurement list
//!
//! 1. `held`: a capture of the window with the session's options (cursor on, no border, no other
//!    windows) runs; meanwhile `N` stills of the same window, each its own capture (no cursor, no
//!    border, no other windows) started, its first frame read back, stopped, 250 ms apart. The held
//!    capture's frames before, during and after, its `Closed` event, each still's start error text
//!    (`0x800703EE` among them, if it comes).
//! 2. `a_vs_b` on the same window, `N` requests a second apart in both, each timed from the request
//!    to the finished JPEG: A — a capture per still (as in 1, without the held one), its start and
//!    stop in the time; B — one capture kept, a frame read back only when a still is asked for (the
//!    copy already read, if the window has not repainted since), the frame's lock let go before
//!    the JPEG, and kept 5 s after the last request. CPU and GPU (this process and `dwm.exe`) over
//!    each whole run: A's starts and stops, B's start, idle 5 s and stop.
//! 3. `places`: 1, 4 and 9 places for 10 s each, as the viewer asks: each place due once per 2 s,
//!    one still at a time, 250 ms between stills (A): stills a second, each place's interval, CPU
//!    and GPU as in 2.
//! 4. `border`: the Windows build and whether the session has `IsBorderRequired` (absent on
//!    Windows 10: every still's capture shows the yellow frame).
//!
//! The game's own fps and the agent's `encode_ms` are not measured here: they come from the
//! agent's once-a-second pipeline line in a second run with a session beside the probe (its phase
//! 1 is not taken).
//!
//! ## Threads and waits
//!
//! The test thread runs the phases. Each capture runs on the thread `windows-capture` starts for
//! it; its handler only updates atomics and, when asked, copies a frame under a short lock. A
//! still waits for its first frame at most [`STILL_WITHIN`]; the watchdog thread ends the process
//! with a line after [`OVERALL`]. No lock is held across a wait.
//!
//! ## What it never does
//!
//! Inject input, focus, move, resize or close a window, or touch its process. Its only effects are
//! capture sessions (with the yellow border where Windows draws it).

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use afklink_core::scale::Scaler;
use afklink_core::stills::{encode, picture, StillTarget, PC_GAP, STILL_WITHIN};
use afklink_core::sync::lock;
use afklink_core::types::Frame;
use anyhow::{anyhow, Result};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
use windows_capture::capture::{CaptureControl, Context as WgcContext, GraphicsCaptureApiHandler};
use windows_capture::frame::Frame as WgcFrame;
use windows_capture::graphics_capture_api::InternalCaptureControl;
use windows_capture::settings::{
    ColorFormat, CursorCaptureSettings, DirtyRegionSettings, MinimumUpdateIntervalSettings,
    Settings,
};
use windows_capture::window::Window;

use super::second_monitor::{cpu_time, Gpu};
use super::win::snapshot;
use crate::session_options::{self, Presence, Resolved, SessionOption};

type BoxError = Box<dyn std::error::Error + Send + Sync>;
type Control = CaptureControl<H, BoxError>;

const WHO: &str = "stills_probe";
/// The whole run's limit: past it the watchdog ends the process.
const OVERALL: Duration = Duration::from_secs(600);
/// How often the viewer asks for one place (`STILL_LIMITS.placeEveryMs`).
const PLACE_EVERY: Duration = Duration::from_secs(2);
/// One place count's run in phase 3.
const PLACES_RUN: Duration = Duration::from_secs(10);
/// The still capture's options: no border, no other windows; the cursor is turned off apart.
const STILL_OPTIONS: [SessionOption; 2] =
    [SessionOption::NoBorder, SessionOption::NoSecondaryWindows];

/// What a capture's handler counts, and the frame it copied when one was asked for.
struct Shared {
    frames: AtomicU64,
    want: AtomicBool,
    last: Mutex<Option<(u32, u32, Vec<u8>)>>,
    /// `frames` when `last` was copied.
    copied_at: AtomicU64,
    closed: AtomicBool,
    read_errors: AtomicU64,
}

impl Shared {
    fn new(want: bool) -> Arc<Self> {
        Arc::new(Self {
            frames: AtomicU64::new(0),
            want: AtomicBool::new(want),
            last: Mutex::new(None),
            copied_at: AtomicU64::new(0),
            closed: AtomicBool::new(false),
            read_errors: AtomicU64::new(0),
        })
    }

    /// The copy asked for, within [`STILL_WITHIN`] of `t`: its lock held only to take it.
    fn wait_copy(&self, t: Instant, since: u64) -> Option<(u32, u32, Vec<u8>)> {
        while self.copied_at.load(Ordering::SeqCst) == since {
            if t.elapsed() >= STILL_WITHIN {
                return None;
            }
            thread::sleep(Duration::from_millis(2));
        }
        lock(&self.last).clone()
    }
}

struct H(Arc<Shared>);

impl GraphicsCaptureApiHandler for H {
    type Flags = Arc<Shared>;
    type Error = BoxError;

    fn new(ctx: WgcContext<Self::Flags>) -> std::result::Result<Self, Self::Error> {
        Ok(Self(ctx.flags))
    }

    fn on_frame_arrived(
        &mut self,
        frame: &mut WgcFrame,
        _control: InternalCaptureControl,
    ) -> std::result::Result<(), Self::Error> {
        let s = &self.0;
        let at = s.frames.fetch_add(1, Ordering::SeqCst) + 1;
        if s.want.swap(false, Ordering::SeqCst) {
            match frame.buffer() {
                Ok(buffer) => {
                    let (w, h) = (buffer.width(), buffer.height());
                    let mut scratch = Vec::new();
                    let pixels = buffer.as_nopadding_buffer(&mut scratch).to_vec();
                    *lock(&s.last) = Some((w, h, pixels));
                    s.copied_at.store(at, Ordering::SeqCst);
                }
                Err(_) => {
                    s.read_errors.fetch_add(1, Ordering::SeqCst);
                }
            }
        }
        Ok(())
    }

    fn on_closed(&mut self) -> std::result::Result<(), Self::Error> {
        self.0.closed.store(true, Ordering::SeqCst);
        Ok(())
    }
}

/// Start a capture of `hwnd`: the still's options (`still`, no cursor) or the session's.
fn start(hwnd: usize, still: bool, shared: &Arc<Shared>) -> std::result::Result<Control, String> {
    let wanted: &[SessionOption] = if still {
        &STILL_OPTIONS
    } else {
        &SessionOption::ALL
    };
    let flags = shared.clone();
    session_options::start::<H, Window>(WHO, wanted, |o: Resolved| {
        Settings::new(
            Window::from_raw_hwnd(hwnd as *mut c_void),
            if still {
                CursorCaptureSettings::WithoutCursor
            } else {
                o.cursor
            },
            o.border,
            o.secondary,
            MinimumUpdateIntervalSettings::Default,
            DirtyRegionSettings::Default,
            ColorFormat::Bgra8,
            flags.clone(),
        )
    })
    .map_err(|e| e.to_string())
}

/// One still: A's start, picture and stop, and from the request to the finished JPEG.
#[derive(Default)]
struct Took {
    start_ms: f64,
    picture_ms: Option<f64>,
    stop_ms: f64,
    jpeg_ms: Option<f64>,
    jpeg: Option<usize>,
    error: Option<String>,
}

/// One still, A: start, the first frame read back within [`STILL_WITHIN`], stop, the JPEG.
fn still_a(hwnd: usize) -> Took {
    let t = Instant::now();
    let shared = Shared::new(true);
    let control = match start(hwnd, true, &shared) {
        Ok(c) => c,
        Err(e) => {
            return Took {
                start_ms: ms(t.elapsed()),
                error: Some(e),
                ..Took::default()
            }
        }
    };
    let mut took = Took {
        start_ms: ms(t.elapsed()),
        ..Took::default()
    };
    let picture = shared.wait_copy(Instant::now(), 0);
    took.picture_ms = picture.as_ref().map(|_| ms(t.elapsed()));
    let s = Instant::now();
    if let Err(e) = control.stop() {
        took.error = Some(format!("stop: {e}"));
    }
    took.stop_ms = ms(s.elapsed());
    took.jpeg = picture.and_then(jpeg_of);
    took.jpeg_ms = took.jpeg.map(|_| ms(t.elapsed()));
    took
}

/// One still, B, of the kept capture: the copy already read if the window has not repainted since,
/// else the next frame read back within [`STILL_WITHIN`]; then the JPEG.
fn still_b(kept: &Shared) -> Took {
    let t = Instant::now();
    let since = kept.copied_at.load(Ordering::SeqCst);
    let picture = if since != 0 && kept.frames.load(Ordering::SeqCst) == since {
        lock(&kept.last).clone()
    } else {
        kept.want.store(true, Ordering::SeqCst);
        kept.wait_copy(t, since)
    };
    let mut took = Took {
        picture_ms: picture.as_ref().map(|_| ms(t.elapsed())),
        jpeg: picture.and_then(jpeg_of),
        ..Took::default()
    };
    took.jpeg_ms = took.jpeg.map(|_| ms(t.elapsed()));
    took
}

/// A copied frame's JPEG size.
fn jpeg_of((w, h, data): (u32, u32, Vec<u8>)) -> Option<usize> {
    let frame = Frame {
        data,
        width: w,
        height: h,
        timestamp_ms: 0,
    };
    encode(&frame, &mut Scaler::new())
        .ok()
        .map(|(jpeg, _, _)| jpeg.len())
}

/// `n` requests a second apart, each answered by `still`, the meter sampled after each.
fn schedule(n: usize, meter: &mut Meter, mut still: impl FnMut() -> Took) -> Vec<Took> {
    let t0 = Instant::now();
    (0..n as u32)
        .map(|i| {
            if let Some(wait) =
                (t0 + Duration::from_secs(i.into())).checked_duration_since(Instant::now())
            {
                thread::sleep(wait);
            }
            let took = still();
            meter.sample();
            took
        })
        .collect()
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// p50 and p95 of `v`, and its max.
fn spread(v: &[f64]) -> String {
    if v.is_empty() {
        return "none".into();
    }
    let mut s = v.to_vec();
    s.sort_by(f64::total_cmp);
    let at = |q: f64| s[((s.len() - 1) as f64 * q).round() as usize];
    format!("p50 {:.1} p95 {:.1} max {:.1}", at(0.5), at(0.95), at(1.0))
}

/// CPU and GPU over one span: this process's CPU % of one core, the GPU % of this process and dwm.
struct Meter {
    cpu0: u64,
    t0: Instant,
    gpu: Option<Gpu>,
    pids: Vec<u32>,
    gpu_samples: Vec<f64>,
}

impl Meter {
    fn new(pids: &[u32]) -> Self {
        Self {
            cpu0: cpu_time().unwrap_or(0),
            t0: Instant::now(),
            gpu: Gpu::open().ok(),
            pids: pids.to_vec(),
            gpu_samples: Vec::new(),
        }
    }

    /// One GPU sample (call about once a second).
    fn sample(&mut self) {
        if let Some(s) = self.gpu.as_ref().and_then(|g| g.sample(&self.pids).ok()) {
            self.gpu_samples.push(s.total.values().sum());
        }
    }

    fn line(&self) -> String {
        let wall = self.t0.elapsed().as_secs_f64();
        let cpu = cpu_time().unwrap_or(0).saturating_sub(self.cpu0) as f64 / 1e7;
        let gpu = if self.gpu_samples.is_empty() {
            "n/a".to_string()
        } else {
            format!(
                "{:.1}",
                self.gpu_samples.iter().sum::<f64>() / self.gpu_samples.len() as f64
            )
        };
        format!(
            "wall_s {wall:.1} cpu_s {cpu:.2} cpu_pct_of_core {:.1} gpu_pct(self+dwm) {gpu}",
            cpu / wall * 100.0
        )
    }
}

fn parse_hwnd(text: &str) -> Result<usize> {
    let t = text.trim();
    let v = match t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        Some(hex) => usize::from_str_radix(hex, 16),
        None => t.parse(),
    };
    v.map_err(|e| anyhow!("{t:?} is not a window handle: {e}"))
}

fn pid_of(hwnd: usize) -> u32 {
    let mut pid = 0u32;
    // SAFETY: any handle value; a stale one leaves `pid` 0.
    unsafe { GetWindowThreadProcessId(HWND(hwnd as *mut c_void), Some(&mut pid)) };
    pid
}

/// One still of a window through the still source the agent uses, checks, crop, scale and JPEG
/// included, written to a file:
///
/// ```text
/// set AFK_STILLS_HWND=0x1234
/// set AFK_STILLS_OUT=C:\Temp\still.jpg
/// cargo test -p afklink-capture --release --lib one_still_live -- --ignored --nocapture
/// ```
///
/// In the interactive desktop session: elsewhere no secure-desktop watcher runs, and the still is
/// refused as `protected`.
#[test]
#[ignore = "captures a window of this desktop and writes a picture of it; run by hand, see its docs"]
fn one_still_live() -> Result<()> {
    let hwnd = parse_hwnd(&std::env::var("AFK_STILLS_HWND")?)?;
    let out = std::env::var("AFK_STILLS_OUT")?;
    let source = crate::still_source(crate::monitors::TEST_ONLY_SALT.to_vec())
        .ok_or_else(|| anyhow!("no still source on this Windows"))?;
    let _watcher = afklink_core::secure_desktop::start(|| false);
    // The watcher's first look.
    let t = Instant::now();
    while source.ordinary_desktop().is_err() && t.elapsed() < PLACE_EVERY {
        thread::sleep(Duration::from_millis(10));
    }
    let target = StillTarget::Window {
        hwnd,
        pid: pid_of(hwnd),
    };
    let t = Instant::now();
    let frame = picture(
        &*source,
        &mut *source.windows(),
        &target,
        t + STILL_WITHIN,
        &Arc::new(AtomicBool::new(false)),
    )
    .map_err(|why| anyhow!("no still: {why:?}"))?;
    let (jpeg, w, h) = encode(&frame, &mut Scaler::new()).map_err(|e| anyhow!("no JPEG: {e:?}"))?;
    println!(
        "{WHO}: one still: client area {}x{}, JPEG {w}x{h}, {} bytes, {:.1} ms",
        frame.width,
        frame.height,
        jpeg.len(),
        ms(t.elapsed())
    );
    std::fs::write(&out, &jpeg)?;
    Ok(())
}

fn summarise(name: &str, took: &[Took]) {
    let pick = |f: fn(&Took) -> Option<f64>| took.iter().filter_map(f).collect::<Vec<f64>>();
    let errors: Vec<&str> = took.iter().filter_map(|t| t.error.as_deref()).collect();
    println!(
        "{WHO}: {name}: stills {} pictures {} jpegs {} errors {} | start_ms {} | picture_ms {} | stop_ms {} \
         | request_to_jpeg_ms {} | jpeg_bytes {}",
        took.len(),
        took.iter().filter(|t| t.picture_ms.is_some()).count(),
        took.iter().filter(|t| t.jpeg.is_some()).count(),
        errors.len(),
        spread(&pick(|t| Some(t.start_ms))),
        spread(&pick(|t| t.picture_ms)),
        spread(&pick(|t| Some(t.stop_ms))),
        spread(&pick(|t| t.jpeg_ms)),
        spread(&pick(|t| t.jpeg.map(|b| b as f64))),
    );
    for e in errors {
        println!("{WHO}: {name}: error: {e}");
    }
}

#[test]
#[ignore = "captures a window of this desktop for a few minutes; run by hand in the desktop session, see the module docs"]
fn stills_probe() -> Result<()> {
    thread::Builder::new()
        .name("stills-watchdog".into())
        .spawn(|| {
            thread::sleep(OVERALL);
            println!(
                "{WHO}: the run passed {} s; ending the process",
                OVERALL.as_secs()
            );
            std::process::exit(2);
        })?;
    let hwnd = match std::env::var("AFK_STILLS_HWND") {
        Ok(text) => parse_hwnd(&text)?,
        // SAFETY: no arguments.
        Err(_) => unsafe { GetForegroundWindow() }.0 as usize,
    };
    let places: Vec<usize> = match std::env::var("AFK_STILLS_HWNDS") {
        Ok(list) => list.split(',').map(parse_hwnd).collect::<Result<_>>()?,
        Err(_) => vec![hwnd],
    };
    let n: usize = std::env::var("AFK_STILLS_N")
        .ok()
        .and_then(|t| t.parse().ok())
        .filter(|n| (1..=200).contains(n))
        .unwrap_or(20);
    let dwm = snapshot()
        .ok()
        .and_then(|list| {
            list.into_iter()
                .find(|e| e.exe.eq_ignore_ascii_case("dwm.exe"))
        })
        .map(|e| e.pid);
    let pids: Vec<u32> = std::iter::once(std::process::id()).chain(dwm).collect();
    println!(
        "{WHO}: window {hwnd:#x} of process {}, places {:?}, n {n}, dwm {dwm:?}",
        pid_of(hwnd),
        places.iter().map(|h| format!("{h:#x}")).collect::<Vec<_>>()
    );

    // 1. A still of a window the session holds.
    let held = Shared::new(false);
    match start(hwnd, false, &held) {
        Ok(control) => {
            thread::sleep(Duration::from_secs(1));
            let before = held.frames.load(Ordering::SeqCst);
            let t = Instant::now();
            let mut took = Vec::new();
            for _ in 0..n {
                took.push(still_a(hwnd));
                thread::sleep(PC_GAP);
            }
            let during = held.frames.load(Ordering::SeqCst) - before;
            let span = t.elapsed().as_secs_f64();
            thread::sleep(Duration::from_secs(1));
            let after = held.frames.load(Ordering::SeqCst) - before - during;
            println!(
                "{WHO}: held: frames in the first 1 s {before}, during the stills {during} \
                 ({:.1}/s over {span:.1} s), in the 1 s after {after}, closed {}, read errors {}",
                during as f64 / span,
                held.closed.load(Ordering::SeqCst),
                held.read_errors.load(Ordering::SeqCst)
            );
            summarise("held: stills beside it", &took);
            if let Err(e) = control.stop() {
                println!("{WHO}: held: stop: {e}");
            }
        }
        Err(e) => println!("{WHO}: held: the session-like capture did not start: {e}"),
    }

    // 2. The same requests, A then B; each meter over the whole run.
    let mut meter = Meter::new(&pids);
    let took = schedule(n, &mut meter, || still_a(hwnd));
    summarise("a_vs_b: A (a capture per still)", &took);
    println!("{WHO}: a_vs_b: A: {}", meter.line());
    let mut meter = Meter::new(&pids);
    let kept = Shared::new(false);
    match start(hwnd, true, &kept) {
        Ok(control) => {
            let took = schedule(n, &mut meter, || still_b(&kept));
            for _ in 0..5 {
                thread::sleep(Duration::from_secs(1));
                meter.sample();
            }
            if let Err(e) = control.stop() {
                println!("{WHO}: a_vs_b: B: stop: {e}");
            }
            summarise("a_vs_b: B (one capture kept)", &took);
            println!(
                "{WHO}: a_vs_b: B: frames {} | start, requests, 5 s idle, stop: {}",
                kept.frames.load(Ordering::SeqCst),
                meter.line()
            );
        }
        Err(e) => println!("{WHO}: a_vs_b: B did not start: {e}"),
    }

    // 3. 1, 4 and 9 places as the viewer asks: each place due once per 2 s, one still at a time,
    // 250 ms between stills.
    for count in [1usize, 4, 9] {
        let targets: Vec<usize> = places.iter().copied().cycle().take(count).collect();
        let mut meter = Meter::new(&pids);
        let t = Instant::now();
        let mut due = vec![t; count];
        let mut took = Vec::new();
        let mut last_sample = Instant::now();
        while t.elapsed() < PLACES_RUN {
            let (next, at) = due
                .iter()
                .copied()
                .enumerate()
                .min_by_key(|(_, at)| *at)
                .expect("at least one place");
            if let Some(wait) = at.checked_duration_since(Instant::now()) {
                thread::sleep(wait);
            }
            due[next] = Instant::now() + PLACE_EVERY;
            took.push(still_a(targets[next]));
            if last_sample.elapsed() >= Duration::from_secs(1) {
                meter.sample();
                last_sample = Instant::now();
            }
            thread::sleep(PC_GAP);
        }
        let per_s = took.len() as f64 / t.elapsed().as_secs_f64();
        println!(
            "{WHO}: places {count}: stills/s {per_s:.2}, each place every {:.2} s | {}",
            count as f64 / per_s,
            meter.line()
        );
        summarise(&format!("places {count}"), &took);
    }

    // 4. The border.
    let build = session_options::windows_build();
    let border = session_options::presence(SessionOption::NoBorder);
    println!(
        "{WHO}: border: windows build {build:?}, IsBorderRequired {}",
        match border {
            Presence::Present => "present".to_string(),
            Presence::Absent => "absent".to_string(),
            Presence::Unknown(e) => format!("unknown ({e})"),
        }
    );
    Ok(())
}
