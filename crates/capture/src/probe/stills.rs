//! Stills: what the tiles' pictures cost on this PC (`afklink_core::stills`, the contract's
//! `places.ts` rule 11), from the captures the agent keeps open and, interleaved with it, from a
//! capture per still, as 0.14.0 took them. Prints numbers, never a verdict.
//!
//! ## Run it
//!
//! In the interactive desktop session, with the windows open and on screen and no live session of
//! the agent, from `agent\`:
//!
//! ```text
//! set AFK_STILLS_MOVING=0x1234,0x5678,…
//! set AFK_STILLS_STILL=0x9abc,0xdef0,…
//! cargo test -p afklink-capture --release --lib stills_probe -- --ignored --nocapture
//! ```
//!
//! - `AFK_STILLS_MOVING`, `AFK_STILLS_STILL`: different windows that repaint all the time, and ones
//!   that do not (handles, hex or decimal; up to nine used). A count with fewer windows given is
//!   skipped and said; at least one of the two lists is needed.
//! - `AFK_STILLS_SECS`: one run's length (2..=120, default 10).
//! - `AFK_STILLS_ROUNDS`: how many times each pair of runs is repeated (1..=10, default 3).
//! - `AFK_STILLS_BORDER=1`: the yellow border is left on where Windows could turn it off, to watch
//!   on Windows 11 whether it is steady. Only here: the agent has no such switch.
//!
//! `one_still_live` below is apart: one still through the agent's own source, to a file.
//!
//! ## The runs
//!
//! For the moving windows, then the still ones; with 1, 4 and 9 of them; round by round, `kept` and
//! `per_still` one after the other, the order turned over every round. Each run asks as the viewer
//! does: a place due once per 2 s, one still at a time, 250 ms between stills. A `kept` picture is
//! the shipped one, checks and all (`Captures::picture`), then the JPEG; a `per_still` one is a
//! capture started, its first frame read back whole, stopped, then the JPEG, with no check. Per run:
//! stills a second, the time from the request to the picture and to the JPEG (p50, p95, max; the
//! first still of each `kept` window opens its capture), CPU (% of one core, this process), GPU
//! engines (%, this process and `dwm.exe`) and their video memory (dedicated and shared: before the
//! run and its peak in it).
//!
//! The game's own fps and the agent's `encode_ms` are not measured here: they come from the agent's
//! once-a-second pipeline line in a run with a session beside the probe.
//!
//! ## Threads and waits
//!
//! The test thread runs everything. Each capture runs on the thread `windows-capture` starts for
//! it; a `per_still` one's handler copies its first frame under a short lock. A still waits for a
//! frame at most [`STILL_WITHIN`]; the watchdog thread ends the process with a line past the time
//! the runs can take. No lock is held across a wait.
//!
//! ## What it never does
//!
//! Inject input, focus, move, resize or close a window, or touch its process. Its only effects are
//! capture sessions (with the yellow border where Windows draws it, or it was asked for).

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::c_void;
use std::ops::RangeInclusive;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use afklink_core::scale::Scaler;
use afklink_core::secure_desktop::SecureDesktop;
use afklink_core::stills::{encode, Captures, StillSource, StillTarget, PC_GAP, STILL_WITHIN};
use afklink_core::types::Frame;
use anyhow::{anyhow, Result};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
use windows_capture::capture::{CaptureControl, Context as WgcContext, GraphicsCaptureApiHandler};
use windows_capture::frame::Frame as WgcFrame;
use windows_capture::graphics_capture_api::InternalCaptureControl;
use windows_capture::settings::{
    ColorFormat, DirtyRegionSettings, MinimumUpdateIntervalSettings, Settings,
};
use windows_capture::window::Window;

use super::second_monitor::{cpu_time, Gpu};
use super::win::snapshot;
use crate::session_options::{self, SessionOption};
use crate::stills::{WgcStills, WANTED};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

const WHO: &str = "stills_probe";
/// How often the viewer asks for one place (`STILL_LIMITS.placeEveryMs`).
const PLACE_EVERY: Duration = Duration::from_secs(2);
/// Between two runs: the last one's captures close meanwhile.
const REST: Duration = Duration::from_secs(1);
/// [`WANTED`] with the border left on.
const WITH_BORDER: [SessionOption; 2] =
    [SessionOption::NoCursor, SessionOption::NoSecondaryWindows];

/// A `per_still` capture's handler: its first frame, whole, handed over once.
struct H(Option<SyncSender<std::result::Result<Frame, String>>>);

impl GraphicsCaptureApiHandler for H {
    type Flags = SyncSender<std::result::Result<Frame, String>>;
    type Error = BoxError;

    fn new(ctx: WgcContext<Self::Flags>) -> std::result::Result<Self, Self::Error> {
        Ok(Self(Some(ctx.flags)))
    }

    fn on_frame_arrived(
        &mut self,
        frame: &mut WgcFrame,
        _control: InternalCaptureControl,
    ) -> std::result::Result<(), Self::Error> {
        if let Some(tx) = self.0.take() {
            let read = frame.buffer().map(|buffer| Frame {
                data: buffer.as_nopadding_buffer(&mut Vec::new()).to_vec(),
                width: buffer.width(),
                height: buffer.height(),
                timestamp_ms: 0,
            });
            // Given up by now: nobody waits for it.
            let _ = tx.try_send(read.map_err(|e| e.to_string()));
        }
        Ok(())
    }
}

/// One frame of `hwnd` as 0.14.0 took it: a capture started, its first frame, the capture stopped.
fn per_still(hwnd: usize, wanted: &[SessionOption]) -> std::result::Result<Frame, String> {
    let (tx, rx) = sync_channel(1);
    let control: CaptureControl<H, BoxError> =
        session_options::start::<H, Window>(WHO, wanted, |o| {
            Settings::new(
                Window::from_raw_hwnd(hwnd as *mut c_void),
                o.cursor,
                o.border,
                o.secondary,
                MinimumUpdateIntervalSettings::Default,
                DirtyRegionSettings::Default,
                ColorFormat::Bgra8,
                tx.clone(),
            )
        })
        .map_err(|e| format!("start: {e}"))?;
    let frame = rx.recv_timeout(STILL_WITHIN);
    control.stop().map_err(|e| format!("stop: {e}"))?;
    frame.map_err(|e| format!("no first frame: {e}"))?
}

/// How a run takes its pictures.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Way {
    Kept,
    PerStill,
}

/// One run: the windows asked for as the viewer asks for places, for `secs`.
fn run(name: &str, way: Way, windows: &[usize], secs: u64, border: bool, pids: &[u32]) {
    let wanted: &'static [SessionOption] = if border { &WITH_BORDER } else { &WANTED };
    let source = Arc::new(WgcStills::wanting(
        crate::monitors::TEST_ONLY_SALT.to_vec(),
        wanted,
    ));
    let mut reader = source.windows();
    let captures = Captures::new(
        source,
        Arc::new(AtomicBool::new(false)),
        Arc::new(()),
        WHO.into(),
    );
    let targets: Vec<StillTarget> = windows.iter().map(|h| target_of(*h)).collect();
    let mut meter = Meter::new(pids);
    let t0 = Instant::now();
    let mut due = vec![t0; windows.len()];
    let (mut picture_ms, mut jpeg_ms, mut asked) = (Vec::new(), Vec::new(), 0u32);
    let mut misses: BTreeMap<String, u32> = BTreeMap::new();
    let mut sampled = t0;
    while t0.elapsed() < Duration::from_secs(secs) {
        let (next, at) = due
            .iter()
            .copied()
            .enumerate()
            .min_by_key(|(_, at)| *at)
            .expect("at least one window");
        if let Some(wait) = at.checked_duration_since(Instant::now()) {
            thread::sleep(wait);
        }
        let t = Instant::now();
        due[next] = t + PLACE_EVERY;
        asked += 1;
        let frame = match way {
            Way::Kept => captures
                .picture(&mut *reader, &targets[next], 0, t)
                .map_err(|why| format!("{why:?}")),
            Way::PerStill => per_still(windows[next], wanted),
        };
        let took = ms(t.elapsed());
        match frame.and_then(|f| encode(&f, &mut Scaler::new()).map_err(|e| format!("{e:?}"))) {
            Ok(_) => {
                picture_ms.push(took);
                jpeg_ms.push(ms(t.elapsed()));
            }
            Err(why) => *misses.entry(why).or_default() += 1,
        }
        if sampled.elapsed() >= Duration::from_secs(1) {
            meter.sample();
            sampled = Instant::now();
        }
        thread::sleep(PC_GAP);
    }
    println!(
        "{WHO}: {name} x{} {way:?}: asked {asked} answered {} ({:.2}/s) | picture_ms {} | \
         request_to_jpeg_ms {} | {} | misses {misses:?}",
        windows.len(),
        jpeg_ms.len(),
        jpeg_ms.len() as f64 / t0.elapsed().as_secs_f64(),
        spread(&picture_ms),
        spread(&jpeg_ms),
        meter.line(),
    );
    captures.close_all();
    thread::sleep(REST);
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

/// CPU, GPU and video memory over one span: this process's CPU % of one core, the GPU % and the
/// memory of this process and dwm.
struct Meter {
    cpu0: u64,
    t0: Instant,
    gpu: Option<Gpu>,
    pids: Vec<u32>,
    gpu_samples: Vec<f64>,
    /// Each memory counter: its name, the bytes at the start and the most since.
    memory: Vec<(&'static str, Gpu, f64, f64)>,
}

impl Meter {
    fn new(pids: &[u32]) -> Self {
        let memory = ["Dedicated", "Shared"].into_iter().filter_map(|kind| {
            let path = format!("\\GPU Process Memory(*)\\{kind} Usage");
            let counter = Gpu::open_counter(&path)
                .map_err(|e| println!("{WHO}: no {kind} video memory: {e}"))
                .ok()?;
            let now = Self::sum(&counter, pids)?;
            Some((kind, counter, now, now))
        });
        let memory = memory.collect();
        Self {
            memory,
            cpu0: cpu_time().unwrap_or(0),
            t0: Instant::now(),
            gpu: Gpu::open().ok(),
            pids: pids.to_vec(),
            gpu_samples: Vec::new(),
        }
    }

    fn sum(counter: &Gpu, pids: &[u32]) -> Option<f64> {
        let sample = counter.sample(pids).ok()?;
        Some(sample.total.values().sum())
    }

    /// One sample of the GPU and its memory (call about once a second).
    fn sample(&mut self) {
        let used = self.gpu.as_ref().and_then(|g| Self::sum(g, &self.pids));
        self.gpu_samples.extend(used);
        for (_, counter, _, most) in &mut self.memory {
            *most = Self::sum(counter, &self.pids).map_or(*most, |now| most.max(now));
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
        let mb = |bytes: f64| bytes / 1_048_576.0;
        let memory: String = (self.memory.iter())
            .map(|(kind, _, at_start, most)| {
                format!(
                    " {kind} {:.0} -> {:.0} (+{:.0})",
                    mb(*at_start),
                    mb(*most),
                    mb(most - at_start)
                )
            })
            .collect();
        format!(
            "wall_s {wall:.1} cpu_s {cpu:.2} cpu_pct_of_core {:.1} gpu_pct(self+dwm) {gpu} \
             video_memory_mb(self+dwm){memory}",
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

fn target_of(hwnd: usize) -> StillTarget {
    StillTarget::Window {
        hwnd,
        pid: pid_of(hwnd),
    }
}

/// The secure-desktop watcher the shipped captures ask, past its first look.
fn watcher(source: &dyn StillSource) -> Option<Arc<SecureDesktop>> {
    let watcher = afklink_core::secure_desktop::start(|| false);
    let t = Instant::now();
    while source.ordinary_desktop().is_err() && t.elapsed() < PLACE_EVERY {
        thread::sleep(Duration::from_millis(10));
    }
    watcher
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
    let _watcher = watcher(&*source);
    let stop = Arc::new(AtomicBool::new(false));
    let captures = Captures::new(source.clone(), stop, Arc::new(()), WHO.into());
    let t = Instant::now();
    let frame = captures
        .picture(&mut *source.windows(), &target_of(hwnd), 0, t)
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

/// `name`'s number, within `range`, else `default`.
fn number(name: &str, range: RangeInclusive<u64>, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|t| t.trim().parse().ok())
        .filter(|n| range.contains(n))
        .unwrap_or(default)
}

/// `name`'s windows: none without it; one given twice is an error.
fn windows_of(name: &str) -> Result<Vec<usize>> {
    let Ok(list) = std::env::var(name) else {
        return Ok(Vec::new());
    };
    let windows: Vec<usize> = list.split(',').map(parse_hwnd).collect::<Result<_>>()?;
    let different: BTreeSet<usize> = windows.iter().copied().collect();
    if different.len() != windows.len() {
        return Err(anyhow!("{name}: a window is given twice"));
    }
    Ok(windows)
}

#[test]
#[ignore = "captures windows of this desktop for a few minutes; run by hand in the desktop session, see the module docs"]
fn stills_probe() -> Result<()> {
    let kinds = [
        ("moving", windows_of("AFK_STILLS_MOVING")?),
        ("still", windows_of("AFK_STILLS_STILL")?),
    ];
    if kinds.iter().all(|(_, windows)| windows.is_empty()) {
        return Err(anyhow!(
            "no windows: set AFK_STILLS_MOVING, AFK_STILLS_STILL or both"
        ));
    }
    let secs = number("AFK_STILLS_SECS", 2..=120, 10);
    let rounds = number("AFK_STILLS_ROUNDS", 1..=10, 3);
    let border = std::env::var("AFK_STILLS_BORDER").is_ok_and(|v| v.trim() == "1");
    // Two kinds, three counts, two ways, with room for each run's rest and its last still.
    let overall = Duration::from_secs(60 + 12 * rounds * (secs + 5));
    thread::Builder::new()
        .name("stills-watchdog".into())
        .spawn(move || {
            thread::sleep(overall);
            println!(
                "{WHO}: the run passed {} s; ending the process",
                overall.as_secs()
            );
            std::process::exit(2);
        })?;
    let dwm = snapshot()
        .ok()
        .and_then(|list| {
            list.into_iter()
                .find(|e| e.exe.eq_ignore_ascii_case("dwm.exe"))
        })
        .map(|e| e.pid);
    let pids: Vec<u32> = std::iter::once(std::process::id()).chain(dwm).collect();
    println!(
        "{WHO}: windows build {:?}, IsBorderRequired {:?}, border left on {border}, {secs} s a run, \
         {rounds} rounds, dwm {dwm:?}",
        session_options::windows_build(),
        session_options::presence(SessionOption::NoBorder),
    );
    let _watcher = watcher(&WgcStills::new(crate::monitors::TEST_ONLY_SALT.to_vec()));
    for (name, windows) in &kinds {
        for count in [1usize, 4, 9] {
            let Some(windows) = windows.get(..count) else {
                println!("{WHO}: {name} x{count}: skipped, {} given", windows.len());
                continue;
            };
            for round in 0..rounds {
                let mut ways = [Way::Kept, Way::PerStill];
                if round % 2 == 1 {
                    ways.reverse();
                }
                for way in ways {
                    run(name, way, windows, secs, border, &pids);
                }
            }
        }
    }
    Ok(())
}
