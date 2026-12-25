//! Second monitor: what monitor capture, window capture and absolute pointer input do on a monitor
//! that is not the primary one. The agent today captures only the primary monitor
//! (`wgc::start`: `Monitor::primary()`) and maps absolute pointer input onto the primary monitor
//! (`MOUSEEVENTF_ABSOLUTE` without `MOUSEEVENTF_VIRTUALDESK`, `afklink-input`). Unattended: nobody
//! needs to be at the PC.
//!
//! ## Run it
//!
//! In the interactive desktop session (not over SSH: that session has no desktop), from `agent\`:
//!
//! ```text
//! cargo test -p afklink-capture --release --lib second_monitor_probe -- --ignored --nocapture
//! ```
//!
//! or the built test exe with the argument line `second_monitor_probe --ignored --nocapture`.
//!
//! - Parameters: an optional JSON file, `agent\target\second-monitor-params.json` (or the path in
//!   `AFK_SM_PARAMS`); without it the defaults of [`Params`] apply. Unknown fields are refused; an
//!   invalid file means the defaults, and the notes say so.
//! - Output: `agent\target\second-monitor-<yyyymmdd-hhmmss>.json` (or `AFK_PROBE_OUT`), a readable
//!   summary next to it (`.txt`), and the host windows' jobs, logs and the optional pictures in a
//!   `-files` folder beside it. Both are rewritten after every phase, so a killed run still leaves
//!   what it measured.
//!
//! ## Phases
//!
//! - `layout` (always runs; the others need it): per-monitor-v2 DPI awareness, then every monitor
//!   from `EnumDisplayMonitors` + `GetMonitorInfoW` + `GetDpiForMonitor` (device, monitor and work
//!   rectangles in virtual-desktop pixels, primary flag, effective DPI), the virtual-screen
//!   metrics, and the same list as the capture crate the agent uses sees it (`windows-capture`'s
//!   `Monitor`), matched to the Win32 list by handle.
//! - `capture_each`: a WGC capture of each monitor on its own for `capture_s`, with the agent's
//!   monitor options (`[Cursor, NoBorder]` through `session_options::start`, as `wgc::start`),
//!   while the probe's host window on that monitor repaints at about 60 Hz.
//! - `capture_both`: a baseline of `capture_s` without capture, then two passes with the primary
//!   and the second monitor captured at the same time for `capture_s` each: frames only counted,
//!   then every arrived frame mapped to the CPU (both hosts repainting throughout). This process's
//!   CPU time and, through PDH, the GPU engine utilisation of this process and of `dwm.exe`, once
//!   a second; a pass's first sample (it spans the starts) is recorded and left out of its means.
//!   The cost over the baseline only when both starts succeeded. The agent maps only the frames its
//!   pacer keeps, so the read-back pass is an upper bound.
//! - `window_capture`: on the second monitor, then on the primary, a fresh plain window of the
//!   probe's own (an ordinary top-level window like a game's: no extended style, shown without
//!   activation, repainting), checked the way the agent's window picker filters windows
//!   (`game::list_windows`), then captured with the agent's window options
//!   (`SessionOption::ALL`, as the game window capture): its frame size against the window's
//!   rectangles in physical pixels. The repainting host there (top-most, never activated) is
//!   offered to `CreateForWindow` once too, its HRESULT recorded.
//! - `pointer`: for each monitor, five targets (the centre and the corners inset by 10 %), one
//!   absolute mouse move each, the agent's way (normalised to the primary monitor) and with
//!   `MOUSEEVENTF_VIRTUALDESK` (normalised to the virtual desktop); where the cursor ended.
//! - `unplug_watch` (off by default): a capture of the second monitor kept for `unplug_watch_s`
//!   while the monitor is removed from outside; what the capture, the monitor list and the host
//!   window on it do, on one clock (ms after the capture start returned), ending with one line:
//!   monitor first seen missing, last frame, `Closed` event, capture thread finished, host moved.
//!
//! Times of a capture are ms after its start returned (the start latency is apart); its fps is
//! (frames - 1) over the span from the first frame to the last. The default run takes about 60 s
//! with two monitors (the overall timeout defaults to 150 s).
//!
//! With one monitor the probe still runs what makes sense on the primary (capture of it, window
//! capture of the host on it, pointer on it) and says so at the top of the summary.
//!
//! ## Roles
//!
//! One test binary, two roles; the test reads `AFK_SM_ROLE` first and re-runs its own exe for the
//! host role (`--exact --ignored --nocapture`, the job in a JSON file named by `AFK_SM_JOB`, the
//! window's facts written to `AFK_SM_OUT`):
//!
//! - `host`: one small window of its own, placed by physical pixels in one monitor's work area,
//!   repainted every 16 ms (a colour of its own and a moving bar), until its stdin closes or its
//!   lifetime cap fires. One top-most, never-activated host per monitor for the whole run; a plain
//!   one (no extended style) per monitor for the window capture only.
//! - the orchestrator (no role): everything else.
//!
//! ## Threads and waits
//!
//! - Orchestrator: the test thread. A watchdog thread sets the abort flag at the overall timeout
//!   (every wait below then ends early and the teardown runs) and, if the run is still not done
//!   [`EMERGENCY_GRACE`] later, writes a line into the summary and exits the process (the hosts
//!   then see their stdin close).
//! - Each capture session runs on the thread `windows-capture` starts for it
//!   (`start_free_threaded`: WinRT initialised there, a dispatcher queue, the frame handler called
//!   on it). The handler only updates atomics and pushes the frame time into a vector under a short
//!   lock; the orchestrator reads the atomics while it runs and the vector after the stop. The
//!   start (which blocks on the crate's channels) runs on a thread of its own and is awaited at most
//!   [`START_LIMIT`]; the stop (which joins the capture thread) likewise, at most [`STOP_LIMIT`].
//! - Host ready 10 s, host exit 3 s, kill 2 s, the cursor settling 300 ms; every other wait is a
//!   sleep in steps of at most 100 ms that ends on the abort flag. No lock is held across a wait.
//!
//! ## What it never does
//!
//! Change a display setting; move, resize, focus or close a window it did not create; click,
//! scroll or type. Its only effects: its own host windows, the pointer moves of `pointer` (the
//! cursor is put back where it was), and capture sessions (without the yellow border where Windows
//! lets it go, so nothing may be visible).

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::fs::File;
use std::io::Read as _;
use std::mem::size_of;
use std::os::windows::process::CommandExt;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use afklink_core::sync::lock;
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use windows::core::{w, PCWSTR};
use windows::Graphics::Capture::{GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Win32::Foundation::{
    COLORREF, FILETIME, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, GetMonitorInfoW,
    InvalidateRect, MonitorFromPoint, MonitorFromWindow, HMONITOR, MONITORINFO, MONITORINFOEXW,
    MONITOR_DEFAULTTONULL, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Performance::{
    PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW,
    PdhOpenQueryW, PDH_CSTATUS_INVALID_DATA, PDH_CSTATUS_NO_COUNTER, PDH_CSTATUS_NO_OBJECT,
    PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA,
    PDH_NO_DATA,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId, GetProcessTimes,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_MOVE,
    MOUSEEVENTF_VIRTUALDESK, MOUSEINPUT, MOUSE_EVENT_FLAGS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetCursorPos,
    GetMessageW, GetSystemMetrics, GetWindowRect, LoadCursorW, PostMessageW, PostQuitMessage,
    RegisterClassW, SetCursorPos, SetTimer, ShowWindow, TranslateMessage, IDC_ARROW, MSG,
    SM_CMONITORS, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN, SM_CYVIRTUALSCREEN,
    SM_SAMEDISPLAYFORMAT, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_SHOWNOACTIVATE, WINDOW_EX_STYLE,
    WM_CLOSE, WM_DESTROY, WM_ERASEBKGND, WM_PAINT, WM_TIMER, WNDCLASSW, WS_EX_NOACTIVATE,
    WS_EX_TOPMOST, WS_OVERLAPPEDWINDOW,
};
use windows_capture::capture::{CaptureControl, Context as WgcContext, GraphicsCaptureApiHandler};
use windows_capture::frame::Frame as WgcFrame;
use windows_capture::graphics_capture_api::InternalCaptureControl;
use windows_capture::monitor::Monitor;
use windows_capture::settings::{
    ColorFormat, DirtyRegionSettings, GraphicsCaptureItemType, MinimumUpdateIntervalSettings,
    Settings,
};
use windows_capture::window::Window;

use super::win::{
    error_text, hwnd_of, local_time, make_dpi_aware, os_version, output_path, own_process,
    snapshot, window_facts, write_json,
};
use super::window_capture::write_png;
use super::{downscale_bgra_to_rgb, fit_width, picture_stats, Rect};
use crate::monitors::system::monitor_handles;
use crate::session_options::{self, Presence, Resolved, SessionOption};

type BoxError = Box<dyn std::error::Error + Send + Sync>;
type Control = CaptureControl<ProbeHandler, BoxError>;
/// One phase of the orchestrator: its record.
type Phase = fn(&mut Orch) -> Value;

const WHO: &str = "second_monitor_probe";
/// The test's path inside this crate's test binary, for re-running it in the host role.
const TEST_PATH: &str = "probe::second_monitor::second_monitor_probe";
const ROLE_ENV: &str = "AFK_SM_ROLE";
const JOB_ENV: &str = "AFK_SM_JOB";
const OUT_ENV: &str = "AFK_SM_OUT";
const PARAMS_ENV: &str = "AFK_SM_PARAMS";
const PARAMS_FILE: &str = "second-monitor-params.json";
/// `CREATE_NO_WINDOW`: a host gets no console window of its own.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// `MONITORINFOF_PRIMARY` in `MONITORINFO::dwFlags`.
const MONITORINFOF_PRIMARY: u32 = 1;
const HOST_CLASS: PCWSTR = w!("AFKLinkSecondMonitorHost");
const HOST_LIFETIME_TIMER: usize = 1;
const HOST_PAINT_TIMER: usize = 2;
/// The host's repaint period: about 60 Hz (the timer's resolution rounds it up to ~15.6 ms).
const HOST_PAINT_MS: u32 = 16;
/// At most this many hosts (one per monitor).
const MAX_HOSTS: usize = 4;
const HOST_READY: Duration = Duration::from_secs(10);
const HOST_STOP: Duration = Duration::from_secs(3);
const KILL_WAIT: Duration = Duration::from_secs(2);
/// How long a capture start may take before the probe gives up on it.
const START_LIMIT: Duration = Duration::from_secs(15);
/// How long a capture stop (which joins the capture thread) may take.
const STOP_LIMIT: Duration = Duration::from_secs(5);
/// Past the overall timeout, how long the teardown may take before the watchdog ends the process.
const EMERGENCY_GRACE: Duration = Duration::from_secs(30);
/// Sleep step of every abortable wait.
const STEP: Duration = Duration::from_millis(100);
/// After one absolute move: poll the cursor this often, until it holds still or this limit.
const SETTLE_POLL: Duration = Duration::from_millis(5);
const SETTLE_LIMIT: Duration = Duration::from_millis(300);
/// Gap between two pointer moves.
const MOVE_GAP: Duration = Duration::from_millis(40);
/// Frame times kept per capture (a cap far above 60 fps for 10 minutes).
const MAX_TIMES: usize = 100_000;
/// The optional pictures' width at most, px.
const PICTURE_W: u32 = 480;
/// Before the end of a capture, the handler is asked for its picture this early.
const PICTURE_LEAD: Duration = Duration::from_millis(500);
/// `MOUSEEVENTF_ABSOLUTE`'s range (`afklink-input`'s `ABS_MAX`).
const ABS_MAX: f64 = 65535.0;
const GPU_COUNTER: &str = "\\GPU Engine(*)\\Utilization Percentage";
/// The capture of the agent's monitor: its options (`wgc::start`).
const MONITOR_OPTIONS: [SessionOption; 2] = [SessionOption::Cursor, SessionOption::NoBorder];
/// Host colours, BGR as `COLORREF` wants: blue, orange, green, magenta.
const HOST_COLOURS: [u32; MAX_HOSTS] = [0x00C0_4010, 0x0010_80E0, 0x0030_B030, 0x00B0_30B0];
/// What the cost of two captures with read-back means.
const READ_BACK_NOTE: &str = "read_back_every_frame maps every frame WGC delivers to the CPU; the \
     agent maps only the frames its pacer keeps, so that pass's CPU/GPU delta is an upper bound. \
     count_only never maps a frame: the capture alone.";
/// The window picker's (`game::list_windows`) shell classes and least untitled area.
const SHELL_CLASSES: [&str; 4] = [
    "Progman",
    "WorkerW",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
];
const UNTITLED_MIN_AREA: i64 = 320 * 240;
/// Extended styles recorded by name.
const WS_EX_TOOLWINDOW_BITS: u32 = 0x0000_0080;
const WS_EX_NOACTIVATE_BITS: u32 = 0x0800_0000;
const WS_EX_TOPMOST_BITS: u32 = 0x0000_0008;
const WS_EX_LAYERED_BITS: u32 = 0x0008_0000;

#[test]
#[ignore = "moves the real pointer for a few seconds and shows small windows on every monitor; run by hand in the desktop session, see the module docs"]
fn second_monitor_probe() -> Result<()> {
    match std::env::var(ROLE_ENV) {
        Ok(role) if role == "host" => run_host(),
        Ok(other) => Err(anyhow!("{ROLE_ENV}={other:?}: unknown role")),
        Err(std::env::VarError::NotPresent) => orchestrate(),
        Err(error) => Err(anyhow!("{ROLE_ENV} is unreadable: {error}")),
    }
}

// ---------------------------------------------------------------------------------------------
// Parameters

/// The params file's fields; every one optional.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct Params {
    /// Capture each monitor on its own.
    capture_each: bool,
    /// Capture the primary and the second monitor at once, against a baseline without capture.
    capture_both: bool,
    /// Capture the host window on the second monitor.
    window_capture: bool,
    /// Absolute pointer moves on every monitor.
    pointer: bool,
    /// Each capture's length, s (1..=60).
    capture_s: u64,
    /// One small PNG per monitor capture (and of the window capture), at most 480 px wide.
    pictures: bool,
    /// Read every frame back to the CPU, as the agent does with the frames it keeps
    /// (`Frame::buffer`): the cost includes the read-back. Off: frames are only counted.
    read_back: bool,
    /// Keep a capture of the second monitor this long while it is removed from outside; 0: off.
    unplug_watch_s: u64,
    /// The whole run's limit, s, without `unplug_watch_s` (which is added to it).
    overall_timeout_s: u64,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            capture_each: true,
            capture_both: true,
            window_capture: true,
            pointer: true,
            capture_s: 6,
            pictures: false,
            read_back: true,
            unplug_watch_s: 0,
            overall_timeout_s: 150,
        }
    }
}

fn parse_params(text: &str) -> std::result::Result<Params, String> {
    let p: Params = serde_json::from_str(text).map_err(|e| e.to_string())?;
    if !(1..=60).contains(&p.capture_s) {
        return Err(format!("capture_s {} is out of 1..=60", p.capture_s));
    }
    if p.unplug_watch_s > 600 {
        return Err(format!("unplug_watch_s {} is above 600", p.unplug_watch_s));
    }
    if !(30..=1800).contains(&p.overall_timeout_s) {
        return Err(format!(
            "overall_timeout_s {} is out of 30..=1800",
            p.overall_timeout_s
        ));
    }
    Ok(p)
}

// ---------------------------------------------------------------------------------------------
// Pure helpers (unit-tested below)

/// The agent's absolute move today, mirrored exactly from `afklink-input` (`imp`):
///
/// ```text
/// pub(crate) fn absolute_pixel_input(px: i32, py: i32, width: i32, height: i32) -> INPUT {
///     let (w, h) = (f64::from(width.max(1)), f64::from(height.max(1)));
///     absolute_input(
///         (f64::from(px.clamp(0, width.max(1) - 1)) + 0.5) / w,
///         (f64::from(py.clamp(0, height.max(1) - 1)) + 0.5) / h,
///     )
/// }
/// pub(crate) fn absolute_input(x: f64, y: f64) -> INPUT {
///     let dx = (x.clamp(0.0, 1.0) * ABS_MAX).round() as i32;
///     let dy = (y.clamp(0.0, 1.0) * ABS_MAX).round() as i32;
///     // dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE
/// }
/// ```
///
/// with `width`, `height` = `GetSystemMetrics(SM_CXSCREEN / SM_CYSCREEN)`, the primary monitor,
/// whose top-left is (0, 0). `px`, `py` are relative to the primary monitor. The `dx`, `dy` sent.
fn product_abs(px: i32, py: i32, width: i32, height: i32) -> (i32, i32) {
    let (w, h) = (f64::from(width.max(1)), f64::from(height.max(1)));
    let x = (f64::from(px.clamp(0, width.max(1) - 1)) + 0.5) / w;
    let y = (f64::from(py.clamp(0, height.max(1) - 1)) + 0.5) / h;
    (
        (x.clamp(0.0, 1.0) * ABS_MAX).round() as i32,
        (y.clamp(0.0, 1.0) * ABS_MAX).round() as i32,
    )
}

/// The same pixel-centre normalisation over the whole virtual desktop, for
/// `MOUSEEVENTF_VIRTUALDESK`: `virt` is `[x, y, width, height]` of the virtual screen
/// (`SM_XVIRTUALSCREEN`, `SM_YVIRTUALSCREEN`, `SM_CXVIRTUALSCREEN`, `SM_CYVIRTUALSCREEN`):
///
/// ```text
/// dx = round((clamp(px - x, 0, width - 1) + 0.5) / width * 65535)
/// dy = round((clamp(py - y, 0, height - 1) + 0.5) / height * 65535)
/// ```
///
/// Where Windows puts it ([`landing`] over the virtual screen) is a hypothesis carried over from
/// the primary monitor's measured mapping; the probe records it as `predicted`, and the measured
/// `end` (`GetCursorPos`) is what counts.
fn virtual_abs(px: i32, py: i32, virt: [i32; 4]) -> (i32, i32) {
    let (w, h) = (virt[2].max(1), virt[3].max(1));
    let rx = (px - virt[0]).clamp(0, w - 1);
    let ry = (py - virt[1]).clamp(0, h - 1);
    (
        ((f64::from(rx) + 0.5) / f64::from(w) * ABS_MAX).round() as i32,
        ((f64::from(ry) + 0.5) / f64::from(h) * ABS_MAX).round() as i32,
    )
}

/// Where Windows puts an absolute coordinate `d` (0..=65535) on a span of `size` pixels from
/// `origin`: `origin + floor(d · size / 65536)` (the measured mapping `afklink-input` relies on).
fn landing(d: i32, origin: i32, size: i32) -> i32 {
    origin + (i64::from(d) * i64::from(size) / 65536) as i32
}

/// The five targets on a monitor: the centre, then the corners inset by 10 % (top-left,
/// top-right, bottom-left, bottom-right).
fn targets(r: Rect) -> [(&'static str, i32, i32); 5] {
    let (w, h) = (r[2] - r[0], r[3] - r[1]);
    let (x0, x1) = (r[0] + w / 10, r[0] + w - w / 10 - 1);
    let (y0, y1) = (r[1] + h / 10, r[1] + h - h / 10 - 1);
    [
        ("centre", r[0] + w / 2, r[1] + h / 2),
        ("top_left", x0, y0),
        ("top_right", x1, y0),
        ("bottom_left", x0, y1),
        ("bottom_right", x1, y1),
    ]
}

/// The host window's rectangle on a monitor: a quarter of the work area each way (at least
/// 320 x 200, at most the work area), an eighth in from its top-left.
fn host_rect(work: Rect) -> [i32; 4] {
    let (w, h) = (work[2] - work[0], work[3] - work[1]);
    let hw = (w / 4).max(320).min(w.max(1));
    let hh = (h / 4).max(200).min(h.max(1));
    [work[0] + w / 8, work[1] + h / 8, hw, hh]
}

/// The plain window's rectangle: the host's size, half-way into the work area (apart from the
/// host, which sits an eighth in).
fn plain_rect(work: Rect) -> [i32; 4] {
    let r = host_rect(work);
    let (w, h) = (work[2] - work[0], work[3] - work[1]);
    [work[0] + w / 2, work[1] + h / 2, r[2], r[3]]
}

/// Median and 95th percentile of `values` (nearest rank); `None` when empty.
fn median_p95(values: &[f64]) -> Option<(f64, f64)> {
    if values.is_empty() {
        return None;
    }
    let mut v = values.to_vec();
    v.sort_by(f64::total_cmp);
    let rank = |q: f64| {
        let i = ((q * v.len() as f64).ceil() as usize).max(1) - 1;
        v[i.min(v.len() - 1)]
    };
    Some((rank(0.5), rank(0.95)))
}

/// The pid in a `GPU Engine` instance name (`pid_1234_luid_0x…_phys_0_eng_0_engtype_3D`).
fn instance_pid(name: &str) -> Option<u32> {
    let rest = &name[name.find("pid_")? + 4..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// The engine type in a `GPU Engine` instance name (`3D`, `Copy`, `VideoDecode`…), or `?`.
fn instance_engtype(name: &str) -> &str {
    name.find("engtype_")
        .map_or("?", |i| &name[i + "engtype_".len()..])
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn us_ms(us: i64) -> f64 {
    round1(us as f64 / 1000.0)
}

// ---------------------------------------------------------------------------------------------
// Win32 reads

/// One monitor as Win32 reports it.
#[derive(Clone, Debug, Serialize)]
struct Mon {
    /// The position in `EnumDisplayMonitors` order, from 0.
    index: usize,
    #[serde(serialize_with = "super::win::hex")]
    handle: usize,
    device: String,
    /// Monitor rectangle in virtual-desktop physical pixels.
    rect: Rect,
    work: Rect,
    primary: bool,
    dpi: Option<u32>,
    scale_pct: Option<u32>,
    dpi_error: Option<String>,
}

fn hmon(h: usize) -> HMONITOR {
    HMONITOR(h as *mut c_void)
}

fn rect_of(r: RECT) -> Rect {
    [r.left, r.top, r.right, r.bottom]
}

/// `GetMonitorInfoW` with the device name: (device, rect, work, primary).
fn monitor_info(h: usize) -> std::result::Result<(String, Rect, Rect, bool), String> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: a live MONITORINFOEXW with its size set; the call takes it as its first member.
    let ok = unsafe { GetMonitorInfoW(hmon(h), (&raw mut info).cast::<MONITORINFO>()) };
    if !ok.as_bool() {
        return Err(format!(
            "GetMonitorInfoW({h:#x}) failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    let len = info
        .szDevice
        .iter()
        .position(|c| *c == 0)
        .unwrap_or(info.szDevice.len());
    Ok((
        String::from_utf16_lossy(&info.szDevice[..len]),
        rect_of(info.monitorInfo.rcMonitor),
        rect_of(info.monitorInfo.rcWork),
        info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
    ))
}

/// The monitors now, with what each call answered; failed ones are left out and named in `errors`.
fn enum_monitors(errors: &mut Vec<String>) -> Vec<Mon> {
    let handles = match monitor_handles() {
        Ok(h) => h,
        Err(e) => {
            errors.push(e);
            return Vec::new();
        }
    };
    let mut out = Vec::new();
    for (index, h) in handles.into_iter().enumerate() {
        let (device, rect, work, primary) = match monitor_info(h) {
            Ok(v) => v,
            Err(e) => {
                errors.push(e);
                continue;
            }
        };
        let (mut dx, mut dy) = (0u32, 0u32);
        // SAFETY: two live u32 outputs.
        let dpi = unsafe { GetDpiForMonitor(hmon(h), MDT_EFFECTIVE_DPI, &mut dx, &mut dy) };
        let (dpi, scale_pct, dpi_error) = match dpi {
            Ok(()) => (
                Some(dx),
                Some(((f64::from(dx) / 96.0) * 100.0).round() as u32),
                None,
            ),
            Err(e) => (
                None,
                None,
                Some(format!("GetDpiForMonitor: {}", error_text(&e))),
            ),
        };
        out.push(Mon {
            index,
            handle: h,
            device,
            rect,
            work,
            primary,
            dpi,
            scale_pct,
            dpi_error,
        });
    }
    out
}

fn virtual_screen() -> [i32; 4] {
    // SAFETY: plain metric queries.
    unsafe {
        [
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        ]
    }
}

fn screen_metrics() -> Value {
    let v = virtual_screen();
    // SAFETY: plain metric queries.
    let (cx, cy, count, same) = unsafe {
        (
            GetSystemMetrics(SM_CXSCREEN),
            GetSystemMetrics(SM_CYSCREEN),
            GetSystemMetrics(SM_CMONITORS),
            GetSystemMetrics(SM_SAMEDISPLAYFORMAT),
        )
    };
    json!({
        "SM_XVIRTUALSCREEN": v[0], "SM_YVIRTUALSCREEN": v[1],
        "SM_CXVIRTUALSCREEN": v[2], "SM_CYVIRTUALSCREEN": v[3],
        "SM_CXSCREEN": cx, "SM_CYSCREEN": cy,
        "SM_CMONITORS": count, "SM_SAMEDISPLAYFORMAT": same,
    })
}

/// The monitor a window is on (`MonitorFromWindow`, no default): its handle, 0 for none.
fn monitor_of_window(hwnd: usize) -> usize {
    // SAFETY: a window handle is any value; a stale one answers null.
    unsafe { MonitorFromWindow(hwnd_of(hwnd), MONITOR_DEFAULTTONULL) }.0 as usize
}

fn monitor_of_point(x: i32, y: i32) -> usize {
    // SAFETY: plain call.
    unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL) }.0 as usize
}

fn window_rect(hwnd: usize) -> std::result::Result<Rect, String> {
    let mut r = RECT::default();
    // SAFETY: a live RECT; a stale handle answers an error.
    unsafe { GetWindowRect(hwnd_of(hwnd), &mut r) }
        .map_err(|e| format!("GetWindowRect: {}", error_text(&e)))?;
    Ok(rect_of(r))
}

fn client_size(hwnd: usize) -> std::result::Result<[i32; 2], String> {
    let mut r = RECT::default();
    // SAFETY: a live RECT; a stale handle answers an error.
    unsafe { GetClientRect(hwnd_of(hwnd), &mut r) }
        .map_err(|e| format!("GetClientRect: {}", error_text(&e)))?;
    Ok([r.right - r.left, r.bottom - r.top])
}

fn frame_bounds(hwnd: usize) -> std::result::Result<Rect, String> {
    let mut r = RECT::default();
    // SAFETY: a live RECT of the size passed.
    unsafe {
        DwmGetWindowAttribute(
            hwnd_of(hwnd),
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut r).cast::<c_void>(),
            size_of::<RECT>() as u32,
        )
    }
    .map_err(|e| {
        format!(
            "DwmGetWindowAttribute(EXTENDED_FRAME_BOUNDS): {}",
            error_text(&e)
        )
    })?;
    Ok(rect_of(r))
}

fn cursor_pos() -> std::result::Result<(i32, i32), String> {
    let mut p = POINT::default();
    // SAFETY: a live POINT.
    unsafe { GetCursorPos(&mut p) }.map_err(|e| format!("GetCursorPos: {}", error_text(&e)))?;
    Ok((p.x, p.y))
}

/// This process's CPU time (kernel + user), 100 ns units. Also the stills probe's.
pub(super) fn cpu_time() -> std::result::Result<u64, String> {
    let (mut c, mut e, mut k, mut u) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: four live FILETIMEs; the pseudo handle of this process.
    unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) }
        .map_err(|err| format!("GetProcessTimes: {}", error_text(&err)))?;
    let ft = |f: FILETIME| (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime);
    Ok(ft(k) + ft(u))
}

// ---------------------------------------------------------------------------------------------
// GPU engine utilisation through PDH

/// A PDH query on `\GPU Engine(*)\Utilization Percentage`, closed on drop. Also the stills probe's.
pub(super) struct Gpu {
    query: PDH_HQUERY,
    counter: PDH_HCOUNTER,
}

impl Drop for Gpu {
    fn drop(&mut self) {
        // SAFETY: the query this struct opened.
        let status = unsafe { PdhCloseQuery(self.query) };
        if status != 0 {
            println!("{WHO}: PdhCloseQuery: status {status:#010x}");
        }
    }
}

/// One second's GPU reading for some pids: per pid, the sum over its valid engine instances and the
/// sum per engine type. A pid with no valid instance in this sample is absent from `total` (read as
/// `None`, not 0). `invalid_items`: instances PDH marked invalid in this sample (any pid).
#[derive(Clone, Debug, Default, Serialize)]
pub(super) struct GpuSample {
    pub(super) total: BTreeMap<u32, f64>,
    by_engtype: BTreeMap<u32, BTreeMap<String, f64>>,
    instances: usize,
    invalid_items: usize,
}

impl Gpu {
    pub(super) fn open() -> std::result::Result<Self, String> {
        Self::open_counter(GPU_COUNTER)
    }

    /// Another per-process GPU counter (`\GPU Process Memory(*)\…`, in bytes), its instances named
    /// by pid as the engines' are. The stills probe's.
    pub(super) fn open_counter(path: &str) -> std::result::Result<Self, String> {
        let mut query = PDH_HQUERY::default();
        // SAFETY: a live output handle; no data source (live counters).
        let status = unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut query) };
        if status != 0 {
            return Err(format!("PdhOpenQueryW: status {status:#010x}"));
        }
        let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
        let mut counter = PDH_HCOUNTER::default();
        // SAFETY: the query just opened; `wide` is NUL-terminated and outlives the call.
        let status =
            unsafe { PdhAddEnglishCounterW(query, PCWSTR(wide.as_ptr()), 0, &mut counter) };
        let gpu = Self { query, counter };
        if status != 0 {
            return Err(format!(
                "PdhAddEnglishCounterW({path}): status {status:#010x}"
            ));
        }
        gpu.collect()?;
        Ok(gpu)
    }

    fn collect(&self) -> std::result::Result<(), String> {
        // SAFETY: the query this struct holds.
        let status = unsafe { PdhCollectQueryData(self.query) };
        if status == 0 {
            Ok(())
        } else {
            Err(format!("PdhCollectQueryData: status {status:#010x}"))
        }
    }

    /// Collect and read every instance; sum those of `pids`.
    pub(super) fn sample(&self, pids: &[u32]) -> std::result::Result<GpuSample, String> {
        self.collect()?;
        for _ in 0..3 {
            let (mut bytes, mut count) = (0u32, 0u32);
            // SAFETY: a size query: no buffer, two live outputs.
            let status = unsafe {
                PdhGetFormattedCounterArrayW(
                    self.counter,
                    PDH_FMT_DOUBLE,
                    &mut bytes,
                    &mut count,
                    None,
                )
            };
            if status != PDH_MORE_DATA {
                return Err(format!(
                    "PdhGetFormattedCounterArrayW (size): {}",
                    pdh_status(status)
                ));
            }
            // u64 elements: aligned for the items, which point at their names in the same buffer.
            let mut buffer = vec![0u64; (bytes as usize).div_ceil(8) + 1];
            let items = buffer.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>();
            // SAFETY: `buffer` holds at least `bytes` bytes, aligned for the items.
            let status = unsafe {
                PdhGetFormattedCounterArrayW(
                    self.counter,
                    PDH_FMT_DOUBLE,
                    &mut bytes,
                    &mut count,
                    Some(items),
                )
            };
            if status == PDH_MORE_DATA {
                continue;
            }
            if status != 0 {
                return Err(format!(
                    "PdhGetFormattedCounterArrayW: {}",
                    pdh_status(status)
                ));
            }
            let mut out = GpuSample::default();
            for i in 0..count as usize {
                // SAFETY: PDH wrote `count` items at the start of `buffer`, which is still live.
                let item = unsafe { &*items.add(i) };
                out.instances += 1;
                if item.FmtValue.CStatus != 0 {
                    out.invalid_items += 1;
                    continue;
                }
                // SAFETY: the name PDH wrote into `buffer`, NUL-terminated.
                let name = unsafe { item.szName.to_string() }.unwrap_or_default();
                let Some(pid) = instance_pid(&name).filter(|p| pids.contains(p)) else {
                    continue;
                };
                // SAFETY: PDH_FMT_DOUBLE was asked for.
                let v = unsafe { item.FmtValue.Anonymous.doubleValue };
                *out.total.entry(pid).or_default() += v;
                *out.by_engtype
                    .entry(pid)
                    .or_default()
                    .entry(instance_engtype(&name).to_owned())
                    .or_default() += v;
            }
            return Ok(out);
        }
        Err("PdhGetFormattedCounterArrayW: the size kept changing (3 tries)".to_owned())
    }
}

/// A PDH status with its name where it is one a sample can meet.
fn pdh_status(status: u32) -> String {
    let name = match status {
        PDH_CSTATUS_INVALID_DATA => {
            " PDH_CSTATUS_INVALID_DATA (PDH has no valid data for the counter in this \
             collection); this sample has no GPU numbers and is left out of the means"
        }
        PDH_CSTATUS_NO_OBJECT => " PDH_CSTATUS_NO_OBJECT (no GPU Engine counter set)",
        PDH_CSTATUS_NO_COUNTER => " PDH_CSTATUS_NO_COUNTER",
        PDH_NO_DATA => " PDH_NO_DATA",
        _ => "",
    };
    format!("status {status:#010x}{name}")
}

// ---------------------------------------------------------------------------------------------
// Capture

/// What a capture's frame handler counts. Written on the capture thread; atomics are read while it
/// runs, the vectors after it stopped (or briefly, under their lock).
///
/// One clock: every `_us` value is µs since `t0`, the start request. `base_us` is when the start
/// returned Ok on that clock; the stats report times relative to it (the start latency apart), so
/// the run's length, its fps and the first frame's time do not include the start.
struct Counters {
    t0: Instant,
    /// When `session_options::start` returned Ok, µs after `t0`; -1 until then (or never).
    base_us: AtomicI64,
    read_back: bool,
    frames: AtomicU64,
    first_us: AtomicI64,
    last_us: AtomicI64,
    /// The last frame's size, `w << 32 | h`.
    size: AtomicU64,
    /// Every change of size: (µs, w, h).
    sizes: Mutex<Vec<(i64, u32, u32)>>,
    times: Mutex<Vec<i64>>,
    closed_us: AtomicI64,
    read_errors: AtomicU64,
    last_read_error: Mutex<Option<String>>,
    want_picture: AtomicBool,
    picture: Mutex<Option<(u32, u32, Vec<u8>)>>,
}

impl Counters {
    fn new(read_back: bool) -> Self {
        Self {
            t0: Instant::now(),
            base_us: AtomicI64::new(-1),
            read_back,
            frames: AtomicU64::new(0),
            first_us: AtomicI64::new(-1),
            last_us: AtomicI64::new(-1),
            size: AtomicU64::new(0),
            sizes: Mutex::new(Vec::new()),
            times: Mutex::new(Vec::new()),
            closed_us: AtomicI64::new(-1),
            read_errors: AtomicU64::new(0),
            last_read_error: Mutex::new(None),
            want_picture: AtomicBool::new(false),
            picture: Mutex::new(None),
        }
    }

    fn now_us(&self) -> i64 {
        self.t0.elapsed().as_micros() as i64
    }

    /// The time base: when the start returned Ok, else the request (a failed start).
    fn base(&self) -> i64 {
        self.base_us.load(Ordering::SeqCst).max(0)
    }

    /// A time on this clock as ms after the base; `None` for "never" (-1).
    fn rel_ms(&self, us: i64) -> Option<f64> {
        (us >= 0).then(|| us_ms(us - self.base()))
    }
}

/// The frame handler: counts, optionally reads back, takes one picture when asked.
struct ProbeHandler {
    c: Arc<Counters>,
}

impl GraphicsCaptureApiHandler for ProbeHandler {
    type Flags = Arc<Counters>;
    type Error = BoxError;

    fn new(ctx: WgcContext<Self::Flags>) -> std::result::Result<Self, Self::Error> {
        Ok(Self { c: ctx.flags })
    }

    fn on_frame_arrived(
        &mut self,
        frame: &mut WgcFrame,
        _control: InternalCaptureControl,
    ) -> std::result::Result<(), Self::Error> {
        let c = &self.c;
        let now = c.now_us();
        if c.frames.fetch_add(1, Ordering::SeqCst) == 0 {
            c.first_us.store(now, Ordering::SeqCst);
        }
        c.last_us.store(now, Ordering::SeqCst);
        {
            let mut times = lock(&c.times);
            if times.len() < MAX_TIMES {
                times.push(now);
            }
        }
        let (w, h) = (frame.width(), frame.height());
        let packed = (u64::from(w) << 32) | u64::from(h);
        if c.size.swap(packed, Ordering::SeqCst) != packed {
            lock(&c.sizes).push((now, w, h));
        }
        let picture = c.want_picture.swap(false, Ordering::SeqCst);
        if c.read_back || picture {
            match frame.buffer() {
                Ok(buffer) => {
                    if picture {
                        let mut scratch = Vec::new();
                        let (bw, bh) = (buffer.width(), buffer.height());
                        let pixels = buffer.as_nopadding_buffer(&mut scratch);
                        let (ow, oh) = fit_width(bw, bh, PICTURE_W);
                        let rgb = downscale_bgra_to_rgb(pixels, bw, bh, ow, oh);
                        *lock(&c.picture) = Some((ow, oh, rgb));
                    }
                }
                Err(e) => {
                    c.read_errors.fetch_add(1, Ordering::SeqCst);
                    *lock(&c.last_read_error) = Some(format!("frame buffer: {e}"));
                }
            }
        }
        Ok(())
    }

    fn on_closed(&mut self) -> std::result::Result<(), Self::Error> {
        self.c.closed_us.store(self.c.now_us(), Ordering::SeqCst);
        println!("{WHO}: capture item Closed event at {}", local_time());
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
enum Target {
    Monitor(usize),
    Window(usize),
}

/// What making the capture item gave: its size, or the exact error.
#[derive(Clone, Debug, Default, Serialize)]
struct ItemInfo {
    size: Option<[i32; 2]>,
    size_error: Option<String>,
    error: Option<String>,
}

/// The capture item, made the way the agent makes its own (`IGraphicsCaptureItemInterop`), its
/// size recorded on the way.
#[derive(Clone)]
struct ProbeItem {
    target: Target,
    info: Arc<Mutex<ItemInfo>>,
}

impl TryFrom<ProbeItem> for GraphicsCaptureItemType {
    type Error = windows::core::Error;

    fn try_from(item: ProbeItem) -> std::result::Result<Self, Self::Error> {
        let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>();
        let made = match item.target {
            // SAFETY: a monitor handle is any value; a stale one fails with an error.
            Target::Monitor(h) => {
                interop.and_then(|i| unsafe { i.CreateForMonitor::<GraphicsCaptureItem>(hmon(h)) })
            }
            // SAFETY: a window handle is any value; a stale one fails with an error.
            Target::Window(h) => interop
                .and_then(|i| unsafe { i.CreateForWindow::<GraphicsCaptureItem>(hwnd_of(h)) }),
        };
        match made {
            Ok(capture_item) => {
                {
                    let mut info = lock(&item.info);
                    match capture_item.Size() {
                        Ok(s) => info.size = Some([s.Width, s.Height]),
                        Err(e) => info.size_error = Some(error_text(&e)),
                    }
                }
                Ok(match item.target {
                    Target::Monitor(h) => GraphicsCaptureItemType::Monitor((
                        capture_item,
                        Monitor::from_raw_hmonitor(h as *mut c_void),
                    )),
                    Target::Window(h) => GraphicsCaptureItemType::Window((
                        capture_item,
                        Window::from_raw_hwnd(h as *mut c_void),
                    )),
                })
            }
            Err(e) => {
                lock(&item.info).error = Some(error_text(&e));
                Err(e)
            }
        }
    }
}

/// One capture session the probe started.
struct Live {
    name: String,
    control: Option<Control>,
    counters: Arc<Counters>,
    item: Arc<Mutex<ItemInfo>>,
    options: Arc<Mutex<Vec<String>>>,
    start: Value,
}

/// Start a capture with the agent's start (`session_options::start`) and `wanted`, on a thread of
/// its own, awaited at most [`START_LIMIT`]. `read_back`: map every arrived frame to the CPU.
fn start_capture(
    name: &str,
    target: Target,
    wanted: &'static [SessionOption],
    read_back: bool,
) -> Live {
    let counters = Arc::new(Counters::new(read_back));
    let item = Arc::new(Mutex::new(ItemInfo::default()));
    let options = Arc::new(Mutex::new(Vec::new()));
    let (tx, rx) = mpsc::channel();
    let what = name.to_owned();
    let (c2, i2, o2) = (counters.clone(), item.clone(), options.clone());
    let spawned = thread::Builder::new()
        .name(format!("sm-start-{name}"))
        .spawn(move || {
            let started =
                session_options::start::<ProbeHandler, ProbeItem>(&what, wanted, |o: Resolved| {
                    lock(&o2).push(format!(
                        "cursor {:?}, border {:?}, secondary windows {:?}",
                        o.cursor, o.border, o.secondary
                    ));
                    Settings::new(
                        ProbeItem {
                            target,
                            info: i2.clone(),
                        },
                        o.cursor,
                        o.border,
                        o.secondary,
                        MinimumUpdateIntervalSettings::Default,
                        DirtyRegionSettings::Default,
                        ColorFormat::Bgra8,
                        c2.clone(),
                    )
                })
                .map_err(|e| e.to_string());
            if let Err(mpsc::SendError(late)) = tx.send(started) {
                println!("{WHO}: {what}: the start returned after the probe gave up on it");
                if let Ok(control) = late {
                    let stopped = control.stop().map_err(|e| e.to_string());
                    println!("{WHO}: {what}: the late capture stopped: {stopped:?}");
                }
            }
        });
    let mut live = Live {
        name: name.to_owned(),
        control: None,
        counters,
        item,
        options,
        start: Value::Null,
    };
    if let Err(e) = spawned {
        live.start = json!({ "ok": false, "error": format!("starting the start thread: {e}") });
        return live;
    }
    live.start = match rx.recv_timeout(START_LIMIT) {
        Ok(Ok(control)) => {
            let at = live.counters.now_us();
            live.counters.base_us.store(at, Ordering::SeqCst);
            live.control = Some(control);
            json!({ "ok": true, "latency_ms": us_ms(at) })
        }
        Ok(Err(e)) => {
            // The crate's text is generic ("Failed to convert item…"): the item's own error, with
            // its HRESULT, is what says why.
            let item_error = lock(&live.item).error.clone();
            json!({ "ok": false, "error": e, "item_error": item_error,
                    "latency_ms": us_ms(live.counters.now_us()) })
        }
        Err(_) => json!({ "ok": false,
                          "error": format!("no answer within {} s", START_LIMIT.as_secs()) }),
    };
    live
}

/// Stop a capture (joining its thread) on a thread of its own, awaited at most [`STOP_LIMIT`].
fn stop_capture(live: &mut Live) -> Value {
    let Some(control) = live.control.take() else {
        return json!({ "stopped": "was not running" });
    };
    let finished_before = control.is_finished();
    let (tx, rx) = mpsc::channel();
    let name = live.name.clone();
    let spawned = thread::Builder::new()
        .name(format!("sm-stop-{name}"))
        .spawn(move || {
            let stopped = control.stop().map_err(|e| e.to_string());
            if tx.send(stopped).is_err() {
                println!("{WHO}: {name}: the stop returned after the probe gave up on it");
            }
        });
    if let Err(e) = spawned {
        return json!({ "stopped": false, "error": format!("starting the stop thread: {e}") });
    }
    match rx.recv_timeout(STOP_LIMIT) {
        Ok(Ok(())) => json!({ "stopped": true, "thread_finished_before": finished_before }),
        Ok(Err(e)) => json!({ "stopped": true, "thread_finished_before": finished_before,
                              "error": e }),
        Err(_) => json!({ "stopped": false, "thread_finished_before": finished_before,
                          "error": format!("no answer within {} s", STOP_LIMIT.as_secs()) }),
    }
}

/// The numbers of a stopped capture. `end_us` is when the probe asked it to stop, on the counters'
/// clock; `mode` is the monitor's mode size, when it is a monitor. Times are ms after the start
/// returned (negative: a frame arrived before it returned); `fps` is (frames - 1) over the span from
/// the first frame to the last.
fn capture_stats(live: &Live, end_us: i64, mode: Option<[u32; 2]>) -> Value {
    let c = &live.counters;
    let frames = c.frames.load(Ordering::SeqCst);
    let first = c.first_us.load(Ordering::SeqCst);
    let last = c.last_us.load(Ordering::SeqCst);
    let closed = c.closed_us.load(Ordering::SeqCst);
    let base = c.base_us.load(Ordering::SeqCst);
    let times = lock(&c.times).clone();
    let intervals: Vec<f64> = times
        .windows(2)
        .map(|w| (w[1] - w[0]) as f64 / 1000.0)
        .collect();
    let stats = median_p95(&intervals);
    let max_gap = intervals.iter().copied().fold(0.0f64, f64::max);
    let sizes: Vec<Value> = lock(&c.sizes)
        .iter()
        .map(|(t, w, h)| json!({ "at_ms": c.rel_ms(*t), "w": w, "h": h }))
        .collect();
    let size = c.size.load(Ordering::SeqCst);
    let frame_size = (frames > 0).then_some([(size >> 32) as u32, (size & 0xFFFF_FFFF) as u32]);
    let item = lock(&live.item).clone();
    json!({
        "start": live.start,
        "options": lock(&live.options).clone(),
        "item": item,
        "start_latency_ms": (base >= 0).then(|| us_ms(base)),
        "run_ms": us_ms(end_us - c.base()),
        "frames": frames,
        "fps": (frames >= 2 && last > first)
            .then(|| round1((frames - 1) as f64 * 1_000_000.0 / (last - first) as f64)),
        "first_frame_ms": c.rel_ms(first),
        "last_frame_ms": c.rel_ms(last),
        "interval_median_ms": stats.map(|s| round1(s.0)),
        "interval_p95_ms": stats.map(|s| round1(s.1)),
        "interval_max_ms": (!intervals.is_empty()).then(|| round1(max_gap)),
        "frame_size": frame_size,
        "monitor_mode": mode,
        "frame_matches_mode": match (frame_size, mode) {
            (Some(f), Some(m)) => Some(f == m),
            _ => None,
        },
        "frame_matches_item": match (frame_size, item.size) {
            (Some(f), Some(s)) => Some(i64::from(f[0]) == i64::from(s[0])
                && i64::from(f[1]) == i64::from(s[1])),
            _ => None,
        },
        "sizes_seen": sizes,
        "closed_event_ms": c.rel_ms(closed),
        "read_back": c.read_back,
        "read_errors": c.read_errors.load(Ordering::SeqCst),
        "last_read_error": lock(&c.last_read_error).clone(),
    })
}

// ---------------------------------------------------------------------------------------------
// Host role

#[derive(Clone, Debug, Deserialize, Serialize)]
struct HostJob {
    title: String,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    colour: u32,
    max_s: u64,
    /// An ordinary top-level window (no extended style), for the window capture; otherwise top-most
    /// and never activated.
    plain: bool,
}

static HOST_TICK: AtomicU32 = AtomicU32::new(0);
static HOST_COLOUR: AtomicU32 = AtomicU32::new(0);
static HOST_PAINTS: AtomicU64 = AtomicU64::new(0);
static HOST_PAINT_FAILS: AtomicU64 = AtomicU64::new(0);

/// One frame of the host's picture: its colour, brighter and darker with the tick, and a white bar
/// that moves 8 px a tick.
fn host_paint(hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    // SAFETY: this thread's own window, inside WM_PAINT; a live PAINTSTRUCT.
    let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
    if hdc.is_invalid() {
        HOST_PAINT_FAILS.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let mut client = RECT::default();
    // SAFETY: this thread's own window; a live RECT.
    if unsafe { GetClientRect(hwnd, &mut client) }.is_err() {
        HOST_PAINT_FAILS.fetch_add(1, Ordering::Relaxed);
    }
    let tick = HOST_TICK.load(Ordering::Relaxed);
    let base = HOST_COLOUR.load(Ordering::Relaxed);
    let shade = (tick % 64) as i32 - 32;
    let channel = |shift: u32| -> u32 {
        let v = ((base >> shift) & 0xFF) as i32 + shade;
        (v.clamp(0, 255) as u32) << shift
    };
    let colour = channel(0) | channel(8) | channel(16);
    let width = (client.right - client.left).max(1);
    let bar_x = ((tick as i32).wrapping_mul(8)).rem_euclid(width);
    let bar = RECT {
        left: bar_x,
        top: client.top,
        right: bar_x + 40,
        bottom: client.bottom,
    };
    // SAFETY: brushes this function creates and deletes; the DC of this paint.
    unsafe {
        let fill = CreateSolidBrush(COLORREF(colour));
        let white = CreateSolidBrush(COLORREF(0x00FF_FFFF));
        if FillRect(hdc, &client, fill) == 0 || FillRect(hdc, &bar, white) == 0 {
            HOST_PAINT_FAILS.fetch_add(1, Ordering::Relaxed);
        }
        if !DeleteObject(fill.into()).as_bool() || !DeleteObject(white.into()).as_bool() {
            HOST_PAINT_FAILS.fetch_add(1, Ordering::Relaxed);
        }
        if !EndPaint(hwnd, &ps).as_bool() {
            HOST_PAINT_FAILS.fetch_add(1, Ordering::Relaxed);
        }
    }
    HOST_PAINTS.fetch_add(1, Ordering::Relaxed);
}

unsafe extern "system" fn host_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_TIMER if wparam.0 == HOST_PAINT_TIMER => {
            HOST_TICK.fetch_add(1, Ordering::Relaxed);
            // SAFETY: this thread's own window. The answer says whether it was queued.
            if !unsafe { InvalidateRect(Some(hwnd), None, false) }.as_bool() {
                HOST_PAINT_FAILS.fetch_add(1, Ordering::Relaxed);
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == HOST_LIFETIME_TIMER => {
            println!("host: lifetime cap reached: destroying the window");
            // SAFETY: this thread's own window.
            if let Err(error) = unsafe { DestroyWindow(hwnd) } {
                println!("host: DestroyWindow failed: {}", error_text(&error));
                // SAFETY: ends this thread's loop all the same.
                unsafe { PostQuitMessage(1) };
            }
            LRESULT(0)
        }
        WM_PAINT => {
            host_paint(hwnd);
            LRESULT(0)
        }
        // The paint covers the whole client area: no background erase (no flicker).
        WM_ERASEBKGND => LRESULT(1),
        WM_DESTROY => {
            // SAFETY: plain call on this thread.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        // SAFETY: default handling (WM_CLOSE destroys the window).
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn env_path(name: &str) -> Result<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| anyhow!("{name} is not set"))
}

fn write_atomic(path: &Path, record: &Value) -> Result<()> {
    let tmp = path.with_extension("tmp");
    write_json(&tmp, record)?;
    std::fs::rename(&tmp, path).with_context(|| format!("renaming into {}", path.display()))
}

fn read_json(path: &Path) -> Result<Value> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))
}

/// One repainting window, pumped until stdin closes or the lifetime cap fires.
fn run_host() -> Result<()> {
    let job: HostJob =
        serde_json::from_value(read_json(&env_path(JOB_ENV)?)?).context("host job")?;
    let out = env_path(OUT_ENV)?;
    let mut notes = Vec::new();
    let dpi = make_dpi_aware("host", &mut notes);
    HOST_COLOUR.store(job.colour, Ordering::Relaxed);
    // SAFETY: plain call; this exe's module.
    let module = unsafe { GetModuleHandleW(None) }
        .map_err(|e| anyhow!("GetModuleHandleW: {}", error_text(&e)))?;
    let instance = HINSTANCE(module.0);
    // SAFETY: a predefined cursor.
    let cursor = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
    let class = WNDCLASSW {
        lpfnWndProc: Some(host_proc),
        hInstance: instance,
        lpszClassName: HOST_CLASS,
        hCursor: cursor,
        ..Default::default()
    };
    // SAFETY: a live class description whose strings are static.
    if unsafe { RegisterClassW(&class) } == 0 {
        return Err(anyhow!(
            "RegisterClassW: {}",
            std::io::Error::last_os_error()
        ));
    }
    let title: Vec<u16> = job.title.encode_utf16().chain(Some(0)).collect();
    // SAFETY: the class registered above; `title` is NUL-terminated and outlives the call.
    let hwnd = unsafe {
        CreateWindowExW(
            if job.plain {
                WINDOW_EX_STYLE(0)
            } else {
                WS_EX_TOPMOST | WS_EX_NOACTIVATE
            },
            HOST_CLASS,
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPEDWINDOW,
            job.x,
            job.y,
            job.w,
            job.h,
            None,
            None,
            Some(instance),
            None,
        )
    }
    .map_err(|e| anyhow!("CreateWindowExW: {}", error_text(&e)))?;
    // SAFETY: this thread's own window. The answer is the previous visibility, not an error.
    let _was_visible = unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
    // SAFETY: this thread's own window; no callbacks (WM_TIMER arrives in the queue).
    let (life, paint) = unsafe {
        (
            SetTimer(
                Some(hwnd),
                HOST_LIFETIME_TIMER,
                (job.max_s * 1000).min(u64::from(u32::MAX)) as u32,
                None,
            ),
            SetTimer(Some(hwnd), HOST_PAINT_TIMER, HOST_PAINT_MS, None),
        )
    };
    if life == 0 {
        notes.push(format!(
            "SetTimer(lifetime) failed ({}): only stdin ends it",
            std::io::Error::last_os_error()
        ));
    }
    if paint == 0 {
        notes.push(format!(
            "SetTimer(paint) failed ({}): the window does not repaint",
            std::io::Error::last_os_error()
        ));
    }
    let bits = hwnd.0 as usize;
    // SAFETY: plain calls.
    let (pid, tid, window_dpi) = unsafe {
        (
            GetCurrentProcessId(),
            GetCurrentThreadId(),
            GetDpiForWindow(hwnd),
        )
    };
    write_atomic(
        &out,
        &json!({
            "hwnd": hex_text(bits), "hwnd_raw": bits, "pid": pid, "thread": tid,
            "dpi": dpi, "window_dpi": window_dpi,
            "rect": window_rect(bits).ok(), "client": client_size(bits).ok(),
            "notes": notes,
        }),
    )?;
    println!(
        "host: window {} ({:?}) pid {pid} at {},{} {}x{}, dpi {window_dpi}, cap {} s",
        hex_text(bits),
        job.title,
        job.x,
        job.y,
        job.w,
        job.h,
        job.max_s
    );
    thread::Builder::new()
        .name("sm-host-stdin".to_owned())
        .spawn(move || {
            let mut sink = Vec::new();
            let read = std::io::stdin().read_to_end(&mut sink);
            println!("host: stdin ended ({read:?}): closing the window");
            // SAFETY: posts to a window of this process; a gone window answers an error.
            if let Err(error) =
                unsafe { PostMessageW(Some(hwnd_of(bits)), WM_CLOSE, WPARAM(0), LPARAM(0)) }
            {
                println!(
                    "host: PostMessageW(WM_CLOSE) failed: {}",
                    error_text(&error)
                );
            }
        })
        .context("starting the stdin thread")?;
    let mut msg = MSG::default();
    loop {
        // SAFETY: a live MSG; any window of this thread.
        let got = unsafe { GetMessageW(&mut msg, None, 0, 0) }.0;
        if got == 0 {
            break;
        }
        if got == -1 {
            println!(
                "host: GetMessageW failed: {}",
                std::io::Error::last_os_error()
            );
            break;
        }
        // SAFETY: the message just received. TranslateMessage's answer says whether a character
        // message was made, not an error.
        unsafe {
            let _translated = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    println!(
        "host: message loop ended at {}; {} paints, {} failed paint calls",
        local_time(),
        HOST_PAINTS.load(Ordering::Relaxed),
        HOST_PAINT_FAILS.load(Ordering::Relaxed)
    );
    Ok(())
}

fn hex_text(v: usize) -> String {
    format!("{v:#x}")
}

// ---------------------------------------------------------------------------------------------
// Orchestrator

/// A host process the orchestrator started, and its window.
struct Host {
    monitor: usize,
    child: Child,
    stdin: Option<ChildStdin>,
    log: PathBuf,
    hwnd: usize,
    pid: u32,
}

impl Host {
    fn wait_exit(&mut self, limit: Duration) -> std::result::Result<Option<ExitStatus>, String> {
        let t0 = Instant::now();
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => return Ok(Some(status)),
                Ok(None) if t0.elapsed() >= limit => return Ok(None),
                Ok(None) => thread::sleep(Duration::from_millis(20)),
                Err(e) => return Err(format!("try_wait: {e}")),
            }
        }
    }

    /// Close stdin, wait, then kill: what happened.
    fn stop(&mut self) -> Value {
        drop(self.stdin.take());
        match self.wait_exit(HOST_STOP) {
            Ok(Some(status)) => json!({ "host": self.monitor, "exited": status.code() }),
            other => {
                println!(
                    "{WHO}: host {} did not exit within {} ms ({other:?}): killing it",
                    self.monitor,
                    HOST_STOP.as_millis()
                );
                let kill = self.child.kill().map_err(|e| e.to_string());
                let after = self.wait_exit(KILL_WAIT);
                json!({ "host": self.monitor, "killed": kill.is_ok(), "kill_error": kill.err(),
                        "exited_after_kill": matches!(after, Ok(Some(_))) })
            }
        }
    }

    fn log_tail(&self) -> String {
        let text = std::fs::read_to_string(&self.log).unwrap_or_default();
        let chars: Vec<char> = text.chars().collect();
        chars[chars.len().saturating_sub(1500)..].iter().collect()
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            println!(
                "{WHO}: host {} still runs at drop: killing it",
                self.monitor
            );
            if let Err(e) = self.child.kill() {
                println!("{WHO}: killing host {} failed: {e}", self.monitor);
            }
        }
    }
}

#[derive(Default)]
struct Shared {
    abort: AtomicBool,
    done: AtomicBool,
}

struct Orch {
    p: Params,
    exe: PathBuf,
    out: PathBuf,
    text: PathBuf,
    dir: PathBuf,
    started_at: String,
    shared: Arc<Shared>,
    header: Map<String, Value>,
    /// Loud lines: the top of the summary.
    warnings: Vec<String>,
    notes: Vec<String>,
    monitors: Vec<Mon>,
    layout: Value,
    hosts: Vec<Host>,
    host_facts: Vec<Value>,
    phases: Map<String, Value>,
    /// Readable lines per phase, for the summary.
    lines: Vec<String>,
    teardown: Map<String, Value>,
}

fn orchestrate() -> Result<()> {
    println!(
        "{WHO}: THIS PROBE SHOWS SMALL TOP-MOST WINDOWS ON EVERY MONITOR AND, IN ITS POINTER PHASE, \
         MOVES THE REAL MOUSE POINTER FOR A FEW SECONDS (moves only; the cursor is put back). It \
         changes no display setting and touches no other window."
    );
    let out = output_path("second-monitor")?;
    let text = out.with_extension("txt");
    let stem = out.file_stem().map_or_else(
        || "second-monitor".to_owned(),
        |s| s.to_string_lossy().into_owned(),
    );
    let dir = out.with_file_name(format!("{stem}-files"));
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let mut notes = Vec::new();
    let (p, source) = load_params(&mut notes);
    let exe = std::env::current_exe().context("this test exe's path")?;
    let mut o = Orch {
        p,
        exe,
        out,
        text,
        dir,
        started_at: local_time(),
        shared: Arc::new(Shared::default()),
        header: Map::new(),
        warnings: Vec::new(),
        notes,
        monitors: Vec::new(),
        layout: Value::Null,
        hosts: Vec::new(),
        host_facts: Vec::new(),
        phases: Map::new(),
        lines: Vec::new(),
        teardown: Map::new(),
    };
    o.header.insert("params_source".into(), source);
    o.header.insert(
        "params".into(),
        serde_json::to_value(&o.p).unwrap_or(Value::Null),
    );
    o.note(format!(
        "output {}; summary {}; helper files {}",
        o.out.display(),
        o.text.display(),
        o.dir.display()
    ));
    o.start_watchdog()?;
    let run = std::panic::catch_unwind(AssertUnwindSafe(|| o.run()));
    match run {
        Ok(Ok(())) => {}
        Ok(Err(e)) => o.note(format!("the run stopped early: {e:#}")),
        Err(_) => o.note("the run panicked; tearing down".to_owned()),
    }
    o.tear_down();
    o.shared.done.store(true, Ordering::SeqCst);
    o.save();
    println!("\n{}", o.summary_text());
    Ok(())
}

/// The params file, or the defaults; what was used, for the record.
fn load_params(notes: &mut Vec<String>) -> (Params, Value) {
    let path = std::env::var_os(PARAMS_ENV)
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("..")
                .join("..")
                .join("target")
                .join(PARAMS_FILE)
        });
    let mut say = |line: String| {
        println!("{WHO}: {line}");
        notes.push(line);
    };
    match std::fs::read_to_string(&path) {
        Ok(text) => match parse_params(&text) {
            Ok(p) => {
                say(format!("params from {}", path.display()));
                (p, json!({ "file": path.display().to_string() }))
            }
            Err(e) => {
                say(format!(
                    "PARAMS FILE {} IS INVALID ({e}): using the defaults",
                    path.display()
                ));
                (
                    Params::default(),
                    json!({ "file": path.display().to_string(), "error": e, "used": "defaults" }),
                )
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            say(format!("no params file at {}: defaults", path.display()));
            (
                Params::default(),
                json!({ "file": path.display().to_string(), "absent": true, "used": "defaults" }),
            )
        }
        Err(e) => {
            say(format!(
                "params file {} unreadable ({e}): using the defaults",
                path.display()
            ));
            (
                Params::default(),
                json!({ "file": path.display().to_string(), "error": e.to_string(),
                        "used": "defaults" }),
            )
        }
    }
}

/// The overall timeout: abort; past the grace period, say so in the summary and end the process.
fn watchdog(shared: &Shared, deadline: Duration, text: &Path) {
    let t0 = Instant::now();
    while t0.elapsed() < deadline {
        if shared.done.load(Ordering::SeqCst) {
            return;
        }
        thread::sleep(Duration::from_millis(200));
    }
    println!(
        "{WHO}: overall timeout ({} s): stopping the run",
        deadline.as_secs()
    );
    shared.abort.store(true, Ordering::SeqCst);
    while t0.elapsed() < deadline + EMERGENCY_GRACE {
        if shared.done.load(Ordering::SeqCst) {
            return;
        }
        thread::sleep(Duration::from_millis(200));
    }
    let line = format!(
        "HARD TIMEOUT at {}: the teardown did not finish within {} s of the overall timeout; the \
         process was ended by its watchdog (the host windows close when their stdin does)",
        local_time(),
        EMERGENCY_GRACE.as_secs()
    );
    println!("{WHO}: {line}");
    let before = std::fs::read_to_string(text).unwrap_or_default();
    if let Err(e) = std::fs::write(text, format!("{line}\n\n{before}")) {
        println!("{WHO}: writing {} failed: {e}", text.display());
    }
    std::process::exit(3);
}

impl Orch {
    fn note(&mut self, line: String) {
        println!("{WHO}: {line}");
        self.notes.push(line);
    }

    fn warn(&mut self, line: String) {
        println!("{WHO}: WARNING: {line}");
        self.warnings.push(line);
    }

    fn line(&mut self, line: String) {
        println!("{WHO}: {line}");
        self.lines.push(line);
    }

    fn aborted(&self) -> bool {
        self.shared.abort.load(Ordering::SeqCst)
    }

    /// Sleep `d` in steps; false when the run was aborted meanwhile.
    fn wait(&self, d: Duration) -> bool {
        let t0 = Instant::now();
        while t0.elapsed() < d {
            if self.aborted() {
                return false;
            }
            thread::sleep(STEP.min(d.saturating_sub(t0.elapsed())));
        }
        !self.aborted()
    }

    fn start_watchdog(&mut self) -> Result<()> {
        let shared = Arc::clone(&self.shared);
        let deadline = Duration::from_secs(self.p.overall_timeout_s + self.p.unplug_watch_s);
        self.note(format!(
            "overall timeout {} s (overall_timeout_s {} + unplug_watch_s {})",
            deadline.as_secs(),
            self.p.overall_timeout_s,
            self.p.unplug_watch_s
        ));
        let text = self.text.clone();
        thread::Builder::new()
            .name("sm-watchdog".to_owned())
            .spawn(move || watchdog(&shared, deadline, &text))
            .context("starting the watchdog")?;
        Ok(())
    }

    fn save(&self) {
        if let Err(e) = write_json(&self.out, &self.record()) {
            println!("{WHO}: writing {} failed: {e:#}", self.out.display());
        }
        if let Err(e) = std::fs::write(&self.text, self.summary_text()) {
            println!("{WHO}: writing {} failed: {e}", self.text.display());
        }
    }

    fn record(&self) -> Value {
        let mut r = Map::new();
        r.insert("probe".into(), json!(WHO));
        r.insert("started_at".into(), json!(self.started_at));
        r.insert("written_at".into(), json!(local_time()));
        r.insert("warnings".into(), json!(self.warnings));
        for (k, v) in &self.header {
            r.insert(k.clone(), v.clone());
        }
        r.insert("layout".into(), self.layout.clone());
        r.insert("hosts".into(), json!(self.host_facts));
        r.insert("phases".into(), Value::Object(self.phases.clone()));
        r.insert("teardown".into(), Value::Object(self.teardown.clone()));
        r.insert("notes".into(), json!(self.notes));
        Value::Object(r)
    }

    fn summary_text(&self) -> String {
        let mut s = format!(
            "{WHO}: started {}, written {}\n",
            self.started_at,
            local_time()
        );
        for w in &self.warnings {
            s.push_str(&format!("!!! {w}\n"));
        }
        s.push('\n');
        for l in &self.lines {
            s.push_str(l);
            s.push('\n');
        }
        s.push_str("\nnotes:\n");
        for n in &self.notes {
            s.push_str("  ");
            s.push_str(n);
            s.push('\n');
        }
        s
    }

    fn primary(&self) -> Option<Mon> {
        self.monitors.iter().find(|m| m.primary).cloned()
    }

    /// The second monitor: the first non-primary one in enumeration order.
    fn second(&self) -> Option<Mon> {
        self.monitors.iter().find(|m| !m.primary).cloned()
    }

    fn host_on(&self, monitor: usize) -> Option<(usize, u32)> {
        self.hosts
            .iter()
            .find(|h| h.monitor == monitor)
            .map(|h| (h.hwnd, h.pid))
    }

    /// Is this monitor still there, with the same rectangle? Handles change with the topology.
    fn recheck(&self, m: &Mon) -> std::result::Result<(), String> {
        let handles = monitor_handles()?;
        if !handles.contains(&m.handle) {
            return Err(format!(
                "monitor {} ({}) handle {:#x} is no longer enumerated ({} monitors now)",
                m.index,
                m.device,
                m.handle,
                handles.len()
            ));
        }
        let (_, rect, _, _) = monitor_info(m.handle)?;
        if rect == m.rect {
            Ok(())
        } else {
            Err(format!(
                "monitor {} ({}) moved: {:?} at the start, {rect:?} now",
                m.index, m.device, m.rect
            ))
        }
    }

    /// The host on `m`, checked to still sit on it; why not.
    fn host_checked(&self, m: &Mon) -> std::result::Result<usize, String> {
        let (hwnd, _) = self
            .host_on(m.index)
            .ok_or_else(|| format!("no host window on monitor {}", m.index))?;
        let on = monitor_of_window(hwnd);
        if on == m.handle {
            Ok(hwnd)
        } else {
            Err(format!(
                "host window {hwnd:#x} is on monitor handle {on:#x}, not {:#x}",
                m.handle
            ))
        }
    }

    fn run(&mut self) -> Result<()> {
        self.layout_phase();
        self.save();
        self.start_hosts();
        self.save();
        let phases: [(&str, bool, Phase); 5] = [
            ("capture_each", self.p.capture_each, Self::capture_each),
            ("capture_both", self.p.capture_both, Self::capture_both),
            (
                "window_capture",
                self.p.window_capture,
                Self::window_capture,
            ),
            ("pointer", self.p.pointer, Self::pointer),
            (
                "unplug_watch",
                self.p.unplug_watch_s > 0,
                Self::unplug_watch,
            ),
        ];
        for (name, on, phase) in phases {
            let result = if self.aborted() {
                json!({ "status": "skipped", "reason": "the run was aborted (overall timeout)" })
            } else if !on {
                json!({ "status": "skipped", "reason": "switched off in the params" })
            } else {
                self.line(format!("== {name}"));
                phase(self)
            };
            if result.get("status").and_then(Value::as_str) == Some("skipped") {
                let why = result
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("?")
                    .to_owned();
                self.line(format!("== {name}: SKIPPED: {why}"));
            }
            self.phases.insert(name.to_owned(), result);
            self.save();
        }
        Ok(())
    }

    // --- layout

    fn layout_phase(&mut self) {
        self.line("== layout".to_owned());
        let mut notes = Vec::new();
        let dpi = make_dpi_aware(WHO, &mut notes);
        for n in notes {
            self.note(n);
        }
        self.header.insert("os".into(), os_version());
        self.header.insert("process".into(), own_process());
        self.header.insert("dpi_awareness".into(), dpi);
        let mut errors = Vec::new();
        self.monitors = enum_monitors(&mut errors);
        for e in errors {
            self.note(format!("monitor enumeration: {e}"));
        }
        let metrics = screen_metrics();
        for m in self.monitors.clone() {
            self.line(format!(
                "monitor {} {}{}: rect {:?} ({}x{}), work {:?}, dpi {} ({}%){}",
                m.index,
                m.device,
                if m.primary { " PRIMARY" } else { "" },
                m.rect,
                m.rect[2] - m.rect[0],
                m.rect[3] - m.rect[1],
                m.work,
                m.dpi.map_or("?".to_owned(), |d| d.to_string()),
                m.scale_pct.map_or("?".to_owned(), |d| d.to_string()),
                m.dpi_error
                    .as_ref()
                    .map_or(String::new(), |e| format!(" ({e})"))
            ));
        }
        self.line(format!("virtual screen metrics: {metrics}"));
        match self.monitors.len() {
            0 => self.warn(
                "NO MONITOR ENUMERATED (not the interactive desktop session?): every phase that \
                 needs one is skipped"
                    .to_owned(),
            ),
            1 => self.warn(
                "ONLY ONE MONITOR: nothing about a second monitor is measured in this run; the \
                 phases that make sense on the primary run on it"
                    .to_owned(),
            ),
            n if n > 2 => self.warn(format!(
                "{n} monitors: the second monitor is the first non-primary one in enumeration \
                 order; hosts on the first {MAX_HOSTS} only"
            )),
            _ => {}
        }
        if !self.monitors.is_empty() && self.primary().is_none() {
            self.warn("no monitor has the primary flag".to_owned());
        }
        let crate_view = self.crate_view();
        let session = session_support();
        self.line(format!("capture session support: {session}"));
        self.layout = json!({
            "monitors": self.monitors,
            "metrics": metrics,
            "capture_crate": crate_view,
            "session": session,
        });
    }

    /// The monitor list as `windows-capture` (the agent's capture crate) sees it.
    fn crate_view(&mut self) -> Value {
        let primary = Monitor::primary()
            .map(|m| hex_text(m.as_raw_hmonitor() as usize))
            .map_err(|e| e.to_string());
        let list = match Monitor::enumerate() {
            Ok(list) => list,
            Err(e) => {
                self.note(format!("windows-capture Monitor::enumerate failed: {e}"));
                return json!({ "primary": primary, "enumerate_error": e.to_string() });
            }
        };
        let mut rows = Vec::new();
        let mut index_differs = false;
        for (pos, m) in list.iter().enumerate() {
            let handle = m.as_raw_hmonitor() as usize;
            let by_index = Monitor::from_index(pos + 1)
                .map(|x| x.as_raw_hmonitor() as usize == handle)
                .map_err(|e| e.to_string());
            let index = m.index().map_err(|e| e.to_string());
            if index.as_ref().is_ok_and(|i| *i != pos + 1) {
                index_differs = true;
            }
            let win32 = self.monitors.iter().find(|w| w.handle == handle);
            let show = |v: std::result::Result<String, windows_capture::monitor::Error>| {
                v.unwrap_or_else(|e| format!("? ({e})"))
            };
            let row = json!({
                "position": pos + 1,
                "handle": hex_text(handle),
                "from_index_selects_it": by_index,
                "index": index,
                "device_name": show(m.device_name()),
                "name": show(m.name()),
                "width": m.width().map_err(|e| e.to_string()),
                "height": m.height().map_err(|e| e.to_string()),
                "refresh_hz": m.refresh_rate().map_err(|e| e.to_string()),
                "win32_index": win32.map(|w| w.index),
                "win32_primary": win32.map(|w| w.primary),
            });
            self.line(format!("windows-capture monitor {row}"));
            rows.push(row);
        }
        let how = "The agent selects the monitor in crates/capture/src/wgc.rs with \
                   `Monitor::primary()` (MonitorFromPoint(0,0)). A non-primary monitor would be \
                   `Monitor::from_raw_hmonitor(h)` for an HMONITOR from EnumDisplayMonitors or \
                   MonitorFromWindow, or `Monitor::from_index(n)`, where n is the 1-based position \
                   in EnumDisplayMonitors order (the list above), NOT the n of \\\\.\\DISPLAYn that \
                   `Monitor::index()` parses; `Monitor::enumerate()` is EnumDisplayMonitors in the \
                   same order. Handles change after every display topology change: select at \
                   capture start, never keep across a change.";
        if index_differs {
            self.warn(
                "windows-capture: Monitor::index() (from \\\\.\\DISPLAYn) differs from the \
                 enumeration position that Monitor::from_index() uses"
                    .to_owned(),
            );
        }
        json!({
            "primary": primary,
            "monitors": rows,
            "index_differs_from_position": index_differs,
            "how_to_select": how,
        })
    }

    // --- hosts

    fn start_hosts(&mut self) {
        let monitors: Vec<Mon> = self.monitors.iter().take(MAX_HOSTS).cloned().collect();
        for m in monitors {
            if self.aborted() {
                return;
            }
            match self.start_host(&m) {
                Ok(facts) => self.host_facts.push(facts),
                Err(e) => {
                    self.note(format!("host on monitor {}: {e:#}", m.index));
                    self.host_facts
                        .push(json!({ "monitor": m.index, "error": format!("{e:#}") }));
                }
            }
        }
    }

    fn start_host(&mut self, m: &Mon) -> Result<Value> {
        let (host, facts) = self.spawn_host(m, false)?;
        self.hosts.push(host);
        Ok(facts)
    }

    /// Start a host on `m` and wait for its window: the repainting host (`plain` false) or a plain
    /// window for the window capture, placed apart from it.
    fn spawn_host(&mut self, m: &Mon, plain: bool) -> Result<(Host, Value)> {
        let r = if plain {
            plain_rect(m.work)
        } else {
            host_rect(m.work)
        };
        let kind = if plain { "plain" } else { "host" };
        let job = HostJob {
            plain,
            title: format!("AFKLink second monitor probe: {kind} {}", m.index),
            x: r[0],
            y: r[1],
            w: r[2],
            h: r[3],
            colour: HOST_COLOURS[m.index % MAX_HOSTS],
            max_s: self.p.overall_timeout_s + self.p.unplug_watch_s + EMERGENCY_GRACE.as_secs(),
        };
        let name = format!("{kind}-{}", m.index);
        let job_path = self.dir.join(format!("{name}-job.json"));
        let out_path = self.dir.join(format!("{name}-out.json"));
        let log = self.dir.join(format!("{name}.log"));
        write_json(&job_path, &serde_json::to_value(&job)?)?;
        let file = File::create(&log).with_context(|| format!("creating {}", log.display()))?;
        let err = file.try_clone().context("cloning the log handle")?;
        let mut child = Command::new(&self.exe)
            .args([
                TEST_PATH,
                "--exact",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(ROLE_ENV, "host")
            .env(JOB_ENV, &job_path)
            .env(OUT_ENV, &out_path)
            .env_remove("AFK_PROBE_OUT")
            .env_remove(PARAMS_ENV)
            .creation_flags(CREATE_NO_WINDOW)
            .stdout(Stdio::from(file))
            .stderr(Stdio::from(err))
            .stdin(Stdio::piped())
            .spawn()
            .with_context(|| format!("starting {name}"))?;
        let stdin = child.stdin.take();
        let mut host = Host {
            monitor: m.index,
            pid: child.id(),
            child,
            stdin,
            log,
            hwnd: 0,
        };
        let t0 = Instant::now();
        let ready = loop {
            if out_path.exists() {
                break read_json(&out_path)?;
            }
            if let Ok(Some(status)) = host.child.try_wait() {
                return Err(anyhow!(
                    "{name} exited ({status}) before its window was ready; log: {}",
                    host.log_tail()
                ));
            }
            if t0.elapsed() >= HOST_READY || self.aborted() {
                let stopped = host.stop();
                return Err(anyhow!(
                    "{name}: no window within {} s ({stopped}); log: {}",
                    HOST_READY.as_secs(),
                    host.log_tail()
                ));
            }
            thread::sleep(Duration::from_millis(50));
        };
        host.hwnd = ready
            .get("hwnd_raw")
            .and_then(Value::as_u64)
            .ok_or_else(|| anyhow!("{name}: no hwnd in {}", out_path.display()))?
            as usize;
        let on = monitor_of_window(host.hwnd);
        let landed = on == m.handle;
        let rect = window_rect(host.hwnd);
        self.line(format!(
            "{kind} {} window {:#x} pid {}: asked {:?}, window rect {:?}, client {:?}, window dpi \
             {}, on monitor {:#x} ({}), ready after {} ms",
            m.index,
            host.hwnd,
            host.pid,
            r,
            rect,
            client_size(host.hwnd),
            ready.get("window_dpi").unwrap_or(&Value::Null),
            on,
            if landed {
                "the intended one"
            } else {
                "NOT the intended one"
            },
            t0.elapsed().as_millis()
        ));
        if !landed {
            self.warn(format!(
                "{kind} {} landed on monitor handle {on:#x}, not {:#x}",
                m.index, m.handle
            ));
        }
        let facts = json!({
            "kind": kind, "monitor": m.index, "hwnd": hex_text(host.hwnd), "pid": host.pid,
            "asked": r, "rect": rect.ok(), "on_monitor": hex_text(on),
            "on_intended_monitor": landed, "ready": ready,
            "ready_ms": t0.elapsed().as_millis() as u64,
        });
        Ok((host, facts))
    }

    // --- captures

    /// One capture for `capture_s`, a picture near the end when asked; its stats. `mode` is the
    /// monitor's mode size, for a monitor.
    fn timed_capture(
        &mut self,
        name: &str,
        target: Target,
        wanted: &'static [SessionOption],
        mode: Option<[u32; 2]>,
    ) -> Value {
        let p = self.p.clone();
        let mut live = start_capture(name, target, wanted, p.read_back);
        let ok = live.control.is_some();
        if !ok {
            self.note(format!("{name}: start failed: {}", live.start));
        }
        let length = Duration::from_secs(p.capture_s);
        let mut run_us = live.counters.now_us();
        if ok {
            let finished = if p.pictures {
                let first = self.wait(length.saturating_sub(PICTURE_LEAD));
                live.counters.want_picture.store(true, Ordering::SeqCst);
                first && self.wait(PICTURE_LEAD)
            } else {
                self.wait(length)
            };
            if !finished {
                self.note(format!("{name}: cut short by the overall timeout"));
            }
            run_us = live.counters.now_us();
        }
        let stop = stop_capture(&mut live);
        let mut stats = capture_stats(&live, run_us, mode);
        stats["stop"] = stop;
        if p.pictures && ok {
            stats["picture"] = self.save_picture(name, &live);
        }
        stats
    }

    fn save_picture(&mut self, name: &str, live: &Live) -> Value {
        let Some((w, h, rgb)) = lock(&live.counters.picture).take() else {
            return json!({ "error": "no frame arrived after the picture was asked for" });
        };
        let path = self.dir.join(format!("{name}.png"));
        match write_png(&path, w, h, &rgb) {
            Ok(()) => json!({ "file": path.display().to_string(), "w": w, "h": h,
                              "stats": picture_stats(&rgb) }),
            Err(e) => {
                self.note(format!("{name}: writing {}: {e}", path.display()));
                json!({ "error": e })
            }
        }
    }

    fn mode_of(m: &Mon) -> Option<[u32; 2]> {
        let mon = Monitor::from_raw_hmonitor(m.handle as *mut c_void);
        match (mon.width(), mon.height()) {
            (Ok(w), Ok(h)) => Some([w, h]),
            _ => None,
        }
    }

    fn capture_line(&mut self, label: &str, s: &Value) {
        self.line(format!(
            "{label}: start {}, first frame {} ms, {} frames ({} fps), interval median {} / p95 \
             {} / max {} ms, frame {} vs mode {} (item {}), closed event {}, read errors {}, stop {}",
            s["start"],
            s["first_frame_ms"],
            s["frames"],
            s["fps"],
            s["interval_median_ms"],
            s["interval_p95_ms"],
            s["interval_max_ms"],
            s["frame_size"],
            s["monitor_mode"],
            s["item"]["size"],
            s["closed_event_ms"],
            s["read_errors"],
            s["stop"],
        ));
    }

    fn capture_each(&mut self) -> Value {
        if self.monitors.is_empty() {
            return json!({ "status": "skipped", "reason": "no monitor enumerated" });
        }
        let mut runs = Vec::new();
        for m in self.monitors.clone() {
            if self.aborted() {
                break;
            }
            let label = format!("monitor {} {}", m.index, m.device);
            if let Err(e) = self.recheck(&m) {
                self.note(format!("capture_each {label}: skipped: {e}"));
                runs.push(json!({ "monitor": m.index, "status": "skipped", "reason": e }));
                continue;
            }
            let host = self.host_checked(&m);
            if let Err(e) = &host {
                self.note(format!(
                    "capture_each {label}: {e}; capturing anyway (frames then come only from \
                     whatever else changes on it)"
                ));
            }
            let mut s = self.timed_capture(
                &format!("each-mon{}", m.index),
                Target::Monitor(m.handle),
                &MONITOR_OPTIONS,
                Self::mode_of(&m),
            );
            s["monitor"] = json!(m.index);
            s["primary"] = json!(m.primary);
            s["host_on_it"] = json!(host.is_ok());
            self.capture_line(&label, &s);
            runs.push(s);
        }
        json!({ "status": "ran", "options": "Cursor, NoBorder (as wgc::start)", "runs": runs })
    }

    fn capture_both(&mut self) -> Value {
        let (Some(primary), Some(second)) = (self.primary(), self.second()) else {
            return json!({ "status": "skipped",
                           "reason": format!("needs two monitors ({} enumerated)",
                                             self.monitors.len()) });
        };
        for m in [&primary, &second] {
            if let Err(e) = self.recheck(m) {
                return json!({ "status": "skipped", "reason": e });
            }
            if let Err(e) = self.host_checked(m) {
                self.note(format!("capture_both: {e}"));
            }
        }
        let mut pids = vec![
            // SAFETY: plain call.
            unsafe { GetCurrentProcessId() },
        ];
        let dwm = match snapshot() {
            Ok(list) => list
                .iter()
                .find(|e| e.exe.eq_ignore_ascii_case("dwm.exe"))
                .map(|e| e.pid),
            Err(e) => {
                self.note(format!("process snapshot for dwm.exe failed: {e}"));
                None
            }
        };
        match dwm {
            Some(pid) => pids.push(pid),
            None => self.note("dwm.exe not found: no GPU numbers for it".to_owned()),
        }
        let gpu = match Gpu::open() {
            Ok(g) => Some(g),
            Err(e) => {
                self.note(format!(
                    "PDH GPU counters unavailable: {e}; CPU numbers only"
                ));
                None
            }
        };
        let length = Duration::from_secs(self.p.capture_s);
        self.line(format!(
            "baseline: {} s, no capture, both hosts repainting",
            length.as_secs()
        ));
        let baseline = self.measure("baseline", length, gpu.as_ref(), &pids, false);
        self.line(format!("baseline: {}", baseline["mean"]));
        let mut passes = Map::new();
        // Two passes: frames only counted, then every arrived frame mapped to the CPU.
        for (key, read_back) in [("count_only", false), ("read_back_every_frame", true)] {
            if self.aborted() {
                passes.insert(key.to_owned(), json!({ "status": "aborted" }));
                continue;
            }
            let pass = self.both_pass(
                key,
                read_back,
                &primary,
                &second,
                gpu.as_ref(),
                &pids,
                &baseline,
            );
            passes.insert(key.to_owned(), pass);
            self.save_partial("capture_both", &passes);
        }
        json!({
            "status": "ran",
            "pids": { "self": pids[0], "dwm": dwm },
            "baseline": baseline,
            "passes": passes,
            "upper_bound_note": READ_BACK_NOTE,
        })
    }

    /// Keep a phase's partial record in the JSON while it runs.
    fn save_partial(&mut self, phase: &str, partial: &Map<String, Value>) {
        self.phases.insert(
            phase.to_owned(),
            json!({ "status": "running", "partial": partial }),
        );
        self.save();
    }

    /// Both monitors captured at once for `capture_s`, CPU and GPU measured; the cost over
    /// `baseline` only when both starts succeeded.
    #[allow(clippy::too_many_arguments)]
    fn both_pass(
        &mut self,
        key: &str,
        read_back: bool,
        primary: &Mon,
        second: &Mon,
        gpu: Option<&Gpu>,
        pids: &[u32],
        baseline: &Value,
    ) -> Value {
        let length = Duration::from_secs(self.p.capture_s);
        let mut a = start_capture(
            &format!("both-{key}-primary"),
            Target::Monitor(primary.handle),
            &MONITOR_OPTIONS,
            read_back,
        );
        let mut b = start_capture(
            &format!("both-{key}-second"),
            Target::Monitor(second.handle),
            &MONITOR_OPTIONS,
            read_back,
        );
        let both_started = a.control.is_some() && b.control.is_some();
        // The first sample spans the two starts: it is recorded and left out of the means.
        let load = self.measure(key, length, gpu, pids, true);
        let (ea, eb) = (a.counters.now_us(), b.counters.now_us());
        let (sa, sb) = (stop_capture(&mut a), stop_capture(&mut b));
        let mut stats_a = capture_stats(&a, ea, Self::mode_of(primary));
        let mut stats_b = capture_stats(&b, eb, Self::mode_of(second));
        stats_a["stop"] = sa;
        stats_b["stop"] = sb;
        self.capture_line(
            &format!("both ({key}): primary {}", primary.device),
            &stats_a,
        );
        self.capture_line(&format!("both ({key}): second {}", second.device), &stats_b);
        self.line(format!("both ({key}) load: {}", load["mean"]));
        let what = if read_back {
            "every arrived frame mapped to the CPU (an upper bound: the agent maps only the frames \
             its pacer keeps)"
        } else {
            "frames counted only, never mapped (the capture itself; the agent's read-back of the \
             frames it keeps comes on top)"
        };
        let cost = if both_started {
            let delta = |k: &str| match (baseline["mean"][k].as_f64(), load["mean"][k].as_f64()) {
                (Some(x), Some(y)) => json!(round1(y - x)),
                _ => Value::Null,
            };
            json!({
                "cpu_pct_of_one_core": delta("cpu_pct"),
                "gpu_self_pct": delta("gpu_self"),
                "gpu_dwm_pct": delta("gpu_dwm"),
                "frames": what,
            })
        } else {
            Value::Null
        };
        let cost_reason = (!both_started).then(|| {
            format!(
                "not computed: a start failed (primary {}, second {})",
                a.start, b.start
            )
        });
        match &cost_reason {
            Some(why) => self.line(format!("both ({key}) cost: {why}")),
            None => self.line(format!(
                "both ({key}) cost over the baseline: {cost} — {what}"
            )),
        }
        json!({
            "read_back": read_back,
            "load": load,
            "cost": cost,
            "cost_reason": cost_reason,
            "primary": stats_a,
            "second": stats_b,
        })
    }

    /// CPU and GPU once a second for `length`. With `drop_first`, the first sample is recorded but
    /// left out of the means (its interval spans the capture starts). A sample whose GPU read
    /// failed has no GPU numbers and is left out of the GPU means; the error is in `errors`.
    fn measure(
        &mut self,
        label: &str,
        length: Duration,
        gpu: Option<&Gpu>,
        pids: &[u32],
        drop_first: bool,
    ) -> Value {
        let mut samples = Vec::new();
        let t0 = Instant::now();
        let mut cpu0 = cpu_time();
        let mut tick = Instant::now();
        let mut errors = Vec::new();
        while t0.elapsed() < length {
            if !self.wait(Duration::from_secs(1).min(length.saturating_sub(t0.elapsed()))) {
                break;
            }
            let wall = tick.elapsed().as_secs_f64();
            tick = Instant::now();
            let cpu1 = cpu_time();
            let cpu_pct = match (&cpu0, &cpu1) {
                (Ok(a), Ok(b)) if wall > 0.0 => Some(round1((b - a) as f64 / 1e7 / wall * 100.0)),
                (_, Err(e)) | (Err(e), _) => {
                    errors.push(e.clone());
                    None
                }
                _ => None,
            };
            cpu0 = cpu1;
            let t_s = round1(t0.elapsed().as_secs_f64());
            let g = gpu.map(|g| g.sample(pids));
            let (gs, gd, by, invalid, gpu_error) = match g {
                Some(Ok(s)) => (
                    s.total.get(&pids[0]).copied().map(round1),
                    pids.get(1)
                        .and_then(|p| s.total.get(p))
                        .copied()
                        .map(round1),
                    json!(s.by_engtype),
                    Some(s.invalid_items),
                    None,
                ),
                Some(Err(e)) => {
                    errors.push(format!("{label} sample at {t_s} s: {e}"));
                    (None, None, Value::Null, None, Some(e))
                }
                None => (None, None, Value::Null, None, None),
            };
            if let Some(n) = invalid.filter(|n| *n > 0) {
                self.note(format!(
                    "measure {label} at {t_s} s: {n} GPU engine instance(s) marked invalid by PDH \
                     (left out of the sums)"
                ));
            }
            let dropped = drop_first && samples.is_empty();
            samples.push(json!({
                "t_s": t_s, "cpu_pct": cpu_pct, "gpu_self": gs, "gpu_dwm": gd,
                "by_engtype": by, "invalid_items": invalid, "gpu_error": gpu_error,
                "dropped": dropped,
            }));
        }
        let mean = |k: &str| {
            let v: Vec<f64> = samples
                .iter()
                .filter(|s| s["dropped"] != json!(true))
                .filter_map(|s| s[k].as_f64())
                .collect();
            (!v.is_empty()).then(|| round1(v.iter().sum::<f64>() / v.len() as f64))
        };
        for e in &errors {
            self.note(format!("measure: {e}"));
        }
        json!({
            "mean": { "cpu_pct": mean("cpu_pct"), "gpu_self": mean("gpu_self"),
                      "gpu_dwm": mean("gpu_dwm") },
            "first_sample_dropped": drop_first && !samples.is_empty(),
            "samples": samples,
            "errors": errors,
        })
    }

    /// The window capture: on the second monitor and then on the primary, a fresh plain window of
    /// its own (an ordinary top-level window, as a game's) is checked the way the agent's window
    /// picker filters windows, then captured. The repainting host there (top-most, never
    /// activated) is also offered to `CreateForWindow` once, to tell its style apart.
    fn window_capture(&mut self) -> Value {
        if self.monitors.is_empty() {
            return json!({ "status": "skipped", "reason": "no monitor enumerated" });
        }
        let mut order = Vec::new();
        match self.second() {
            Some(s) => order.push(s),
            None => self.line("window_capture: no second monitor: the PRIMARY only".to_owned()),
        }
        if let Some(p) = self.primary() {
            order.push(p);
        }
        let mut runs = Map::new();
        for m in order {
            if self.aborted() {
                break;
            }
            let key = format!(
                "monitor_{}{}",
                m.index,
                if m.primary { "_primary" } else { "" }
            );
            if let Err(e) = self.recheck(&m) {
                runs.insert(key, json!({ "status": "skipped", "reason": e }));
                continue;
            }
            let styled = match self.host_checked(&m) {
                Ok(h) => self.styled_attempt(&m, h),
                Err(e) => json!({ "skipped": e }),
            };
            let run = match self.spawn_host(&m, true) {
                Ok((mut host, facts)) => {
                    let checks = capturable_checks(host.hwnd);
                    self.line(format!(
                        "plain window {:#x} on monitor {}: capturable checks {}",
                        host.hwnd, m.index, checks["verdict"]
                    ));
                    let s = self.window_run(&m, host.hwnd);
                    let stopped = host.stop();
                    json!({ "window": facts, "checks": checks, "capture": s,
                            "window_stop": stopped })
                }
                Err(e) => {
                    self.note(format!("plain window on monitor {}: {e:#}", m.index));
                    json!({ "error": format!("{e:#}") })
                }
            };
            runs.insert(
                key,
                json!({ "monitor": m.index, "primary": m.primary, "dpi": m.dpi,
                        "plain_window": run, "styled_host_attempt": styled }),
            );
            self.save_partial("window_capture", &runs);
        }
        json!({ "status": "ran", "options": "Cursor, NoBorder, NoSecondaryWindows (as the game \
                window capture)", "runs": runs })
    }

    /// Offer the repainting host (top-most, `WS_EX_NOACTIVATE`) to a window capture once: does WGC
    /// take it? Stopped at once when it does.
    fn styled_attempt(&mut self, m: &Mon, hwnd: usize) -> Value {
        let checks = capturable_checks(hwnd);
        let mut live = start_capture(
            &format!("styled-host-{}", m.index),
            Target::Window(hwnd),
            &SessionOption::ALL,
            false,
        );
        let stop = stop_capture(&mut live);
        let item = lock(&live.item).clone();
        self.line(format!(
            "styled host {hwnd:#x} (top-most, no-activate) on monitor {}: start {}, item {}",
            m.index,
            live.start,
            json!(item)
        ));
        json!({ "checks": checks, "start": live.start, "item": item, "stop": stop })
    }

    /// One window capture of `hwnd` for `capture_s`, its frame size against the window's
    /// rectangles in physical pixels.
    fn window_run(&mut self, m: &Mon, hwnd: usize) -> Value {
        // SAFETY: plain call; a stale handle answers 0.
        let window_dpi = unsafe { GetDpiForWindow(hwnd_of(hwnd)) };
        let geometry = json!({
            "window_rect": window_rect(hwnd),
            "frame_bounds": frame_bounds(hwnd),
            "client_size": client_size(hwnd),
            "window_dpi": window_dpi,
            "monitor_dpi": m.dpi,
            "on_monitor": hex_text(monitor_of_window(hwnd)),
            "on_intended_monitor": monitor_of_window(hwnd) == m.handle,
        });
        let mut s = self.timed_capture(
            &format!("window-mon{}", m.index),
            Target::Window(hwnd),
            &SessionOption::ALL,
            None,
        );
        s["geometry"] = geometry.clone();
        let fs = s["frame_size"].clone();
        let size_of_rect = |v: &Value| -> Option<[i64; 2]> {
            let r = v.get("Ok")?.as_array()?;
            Some([
                r.get(2)?.as_i64()? - r.first()?.as_i64()?,
                r.get(3)?.as_i64()? - r.get(1)?.as_i64()?,
            ])
        };
        let frame = fs
            .as_array()
            .and_then(|f| Some([f.first()?.as_i64()?, f.get(1)?.as_i64()?]));
        let bounds = size_of_rect(&geometry["frame_bounds"]);
        let wrect = size_of_rect(&geometry["window_rect"]);
        let client = geometry["client_size"]["Ok"]
            .as_array()
            .and_then(|c| Some([c.first()?.as_i64()?, c.get(1)?.as_i64()?]));
        s["frame_equals"] = json!({
            "frame_bounds": frame.zip(bounds).map(|(a, b)| a == b),
            "window_rect": frame.zip(wrect).map(|(a, b)| a == b),
            "client": frame.zip(client).map(|(a, b)| a == b),
        });
        s["frame_minus_client"] = json!(frame.zip(client).map(|(a, b)| [a[0] - b[0], a[1] - b[1]]));
        self.capture_line(
            &format!(
                "plain window on monitor {} ({}, dpi {:?})",
                m.index, m.device, m.dpi
            ),
            &s,
        );
        self.line(format!(
            "window geometry (physical px): {geometry}; frame {fs} equals: {}; frame - client {}",
            s["frame_equals"], s["frame_minus_client"]
        ));
        s
    }

    // --- pointer

    /// One absolute move; where the cursor settled.
    fn one_move(&mut self, dx: i32, dy: i32, flags: MOUSE_EVENT_FLAGS) -> Value {
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: 0,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        // SAFETY: one live mouse INPUT and its size.
        let sent = unsafe { SendInput(&[input], size_of::<INPUT>() as i32) };
        if sent != 1 {
            return json!({ "sent": sent, "error": format!("SendInput: {}",
                                                          std::io::Error::last_os_error()) });
        }
        let t0 = Instant::now();
        let mut last = cursor_pos();
        let mut still = 0;
        while t0.elapsed() < SETTLE_LIMIT {
            thread::sleep(SETTLE_POLL);
            let now = cursor_pos();
            if now == last && t0.elapsed() >= Duration::from_millis(20) {
                still += 1;
                if still >= 2 {
                    break;
                }
            } else {
                still = 0;
            }
            last = now;
        }
        match last {
            Ok((x, y)) => json!({ "sent": 1, "end": [x, y],
                                  "settled_ms": t0.elapsed().as_millis() as u64 }),
            Err(e) => json!({ "sent": 1, "error": e }),
        }
    }

    fn pointer(&mut self) -> Value {
        if self.monitors.is_empty() {
            return json!({ "status": "skipped", "reason": "no monitor enumerated" });
        }
        let start = match cursor_pos() {
            Ok(p) => p,
            Err(e) => {
                return json!({ "status": "skipped",
                               "reason": format!("{e}: no cursor to read (not the interactive \
                                                  desktop?)") })
            }
        };
        println!(
            "{WHO}: THE POINTER MOVES NOW for a few seconds (absolute moves only, no buttons)"
        );
        // Puts the cursor back even if this phase panics (the run catches the panic).
        let mut guard = CursorRestore {
            to: start,
            done: false,
        };
        let virt = virtual_screen();
        // SAFETY: plain metric queries; what the agent reads (`SM_CXSCREEN`, `SM_CYSCREEN`).
        let (pw, ph) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
        let porigin = self.primary().map_or([0, 0], |m| [m.rect[0], m.rect[1]]);
        self.line(format!(
            "pointer: start {start:?}, virtual screen {virt:?}, primary {pw}x{ph} at {porigin:?}"
        ));
        let mut rows = Vec::new();
        'monitors: for m in self.monitors.clone() {
            if let Err(e) = self.recheck(&m) {
                rows.push(json!({ "monitor": m.index, "status": "skipped", "reason": e }));
                continue;
            }
            for (label, x, y) in targets(m.rect) {
                if self.aborted() {
                    break 'monitors;
                }
                let (adx, ady) = product_abs(x - porigin[0], y - porigin[1], pw, ph);
                let a = self.one_move(adx, ady, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE);
                thread::sleep(MOVE_GAP);
                let (vdx, vdy) = virtual_abs(x, y, virt);
                let b = self.one_move(
                    vdx,
                    vdy,
                    MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                );
                thread::sleep(MOVE_GAP);
                let judge = |r: &Value, predicted: [i32; 2]| -> Value {
                    let Some(end) = r["end"].as_array() else {
                        return json!({ "move": r, "predicted": predicted });
                    };
                    let (ex, ey) = (
                        end.first().and_then(Value::as_i64).unwrap_or(0) as i32,
                        end.get(1).and_then(Value::as_i64).unwrap_or(0) as i32,
                    );
                    let on = monitor_of_point(ex, ey);
                    let on_index = self
                        .monitors
                        .iter()
                        .find(|w| w.handle == on)
                        .map(|w| w.index);
                    json!({
                        "move": r, "predicted": predicted,
                        "error_px": [ex - x, ey - y],
                        "error_dist": round1(f64::from(ex - x).hypot(f64::from(ey - y))),
                        "ended_on_monitor": on_index,
                        "on_target_monitor": on_index == Some(m.index),
                    })
                };
                let pa = [landing(adx, porigin[0], pw), landing(ady, porigin[1], ph)];
                let pb = [
                    landing(vdx, virt[0], virt[2]),
                    landing(vdy, virt[1], virt[3]),
                ];
                let ja = judge(&a, pa);
                let jb = judge(&b, pb);
                self.line(format!(
                    "pointer mon {} {label} ({x},{y}): agent way dx,dy {adx},{ady} -> end {} \
                     err {} on mon {} | virtualdesk dx,dy {vdx},{vdy} -> end {} err {} on mon {}",
                    m.index,
                    a["end"],
                    ja["error_dist"],
                    ja["ended_on_monitor"],
                    b["end"],
                    jb["error_dist"],
                    jb["ended_on_monitor"],
                ));
                rows.push(json!({
                    "monitor": m.index, "target": label, "intended": [x, y],
                    "agent_way": { "dx": adx, "dy": ady, "flags": "MOVE|ABSOLUTE",
                                   "result": ja },
                    "virtualdesk": { "dx": vdx, "dy": vdy, "flags": "MOVE|ABSOLUTE|VIRTUALDESK",
                                     "result": jb },
                }));
            }
        }
        let put = guard.restore();
        thread::sleep(Duration::from_millis(30));
        let after = cursor_pos();
        let restored = put.is_ok() && after.as_ref().ok() == Some(&start);
        self.line(format!(
            "pointer: put back to {start:?}: {put:?}, now {after:?} ({})",
            if restored { "restored" } else { "NOT restored" }
        ));
        if !restored {
            self.warn(format!(
                "the cursor was not put back to {start:?} ({after:?})"
            ));
        }
        json!({
            "status": "ran",
            "virtual_screen": virt,
            "primary_metrics": [pw, ph],
            "start": [start.0, start.1],
            "restore": { "set": put, "after": after, "restored": restored },
            "moves": rows,
        })
    }

    // --- unplug watch

    /// One clock for the whole timeline: the capture's counters (ms after its start returned).
    fn unplug_watch(&mut self) -> Value {
        let Some(second) = self.second() else {
            return json!({ "status": "skipped", "reason": format!(
                "needs a second monitor ({} enumerated)", self.monitors.len()) });
        };
        if let Err(e) = self.recheck(&second) {
            return json!({ "status": "skipped", "reason": e });
        }
        let host = self.host_on(second.index).map(|h| h.0);
        let host_rect_at_start = host.map(window_rect);
        let p = self.p.clone();
        self.line(format!(
            "unplug_watch: capturing monitor {} ({}) for {} s; remove it from outside now",
            second.index, second.device, p.unplug_watch_s
        ));
        let mut live = start_capture(
            "unplug",
            Target::Monitor(second.handle),
            &MONITOR_OPTIONS,
            p.read_back,
        );
        let length = Duration::from_secs(p.unplug_watch_s);
        let wall = Instant::now();
        let mut events = Vec::new();
        let mut last_state = Value::Null;
        let mut last_frames = 0u64;
        let mut frames_stopped_logged = false;
        // First times on the counters' clock (µs after the request; -1: not yet).
        let (mut missing_us, mut finished_us, mut moved_us) = (-1i64, -1i64, -1i64);
        let mut moved_to = Value::Null;
        while wall.elapsed() < length && !self.aborted() {
            let c = Arc::clone(&live.counters);
            let now = c.now_us();
            let frames = c.frames.load(Ordering::SeqCst);
            let handles = monitor_handles();
            let still_listed = handles.as_ref().ok().map(|h| h.contains(&second.handle));
            if still_listed == Some(false) && missing_us < 0 {
                missing_us = now;
            }
            let finished = live.control.as_ref().map(Control::is_finished);
            if finished == Some(true) && finished_us < 0 {
                finished_us = now;
            }
            let host_rect_now = host.map(window_rect);
            if host_rect_now != host_rect_at_start && moved_us < 0 {
                moved_us = now;
                moved_to = json!({
                    "rect": host_rect_now,
                    "on_monitor": host.map(|h| hex_text(monitor_of_window(h))),
                });
            }
            let info_ok = monitor_info(second.handle).map(|(_, r, _, _)| r);
            let state = json!({
                "monitors": handles.as_ref().map(Vec::len).map_err(Clone::clone),
                "second_listed": still_listed,
                "second_info": info_ok,
                "closed_event": c.closed_us.load(Ordering::SeqCst) >= 0,
                "capture_thread_finished": finished,
                "host_rect": host_rect_now,
                "host_on_monitor": host.map(|h| hex_text(monitor_of_window(h))),
            });
            let t_ms = c.rel_ms(now);
            let last_frame_ms = c.rel_ms(c.last_us.load(Ordering::SeqCst));
            if state != last_state {
                self.line(format!(
                    "unplug_watch t={} ms: {state}, frames {frames}, last frame {} ms",
                    json!(t_ms),
                    json!(last_frame_ms)
                ));
                events.push(json!({ "t_ms": t_ms, "state": state, "frames": frames,
                                    "last_frame_ms": last_frame_ms }));
                last_state = state;
            }
            let since_frame_ms = (now - c.last_us.load(Ordering::SeqCst).max(c.base())) / 1000;
            if frames == last_frames && since_frame_ms > 2000 && !frames_stopped_logged {
                frames_stopped_logged = true;
                self.line(format!(
                    "unplug_watch t={} ms: no frame for {since_frame_ms} ms (last at {} ms)",
                    json!(t_ms),
                    json!(last_frame_ms)
                ));
                events.push(json!({ "t_ms": t_ms, "frames_stopped": true,
                                    "last_frame_ms": last_frame_ms }));
            } else if frames != last_frames {
                frames_stopped_logged = false;
            }
            last_frames = frames;
            thread::sleep(Duration::from_millis(200));
        }
        let end_us = live.counters.now_us();
        let stop = stop_capture(&mut live);
        let mut stats = capture_stats(&live, end_us, None);
        stats["stop"] = stop;
        self.capture_line("unplug_watch capture", &stats);
        let c = Arc::clone(&live.counters);
        let timeline = json!({
            "clock": "ms after the capture start returned (the counters' clock)",
            "monitor_first_seen_missing_ms": c.rel_ms(missing_us),
            "last_frame_ms": c.rel_ms(c.last_us.load(Ordering::SeqCst)),
            "closed_event_ms": c.rel_ms(c.closed_us.load(Ordering::SeqCst)),
            "capture_thread_finished_ms": c.rel_ms(finished_us),
            "host_window_moved_ms": c.rel_ms(moved_us),
            "host_window_moved_to": moved_to,
            "watched_until_ms": c.rel_ms(end_us),
            "poll_ms": 200,
        });
        self.line(format!(
            "unplug_watch timeline (ms after the start returned, polled every 200 ms): monitor \
             first seen missing at {}, last frame at {}, Closed event at {}, capture thread \
             finished at {}, host window moved at {} to {}",
            timeline["monitor_first_seen_missing_ms"],
            timeline["last_frame_ms"],
            timeline["closed_event_ms"],
            timeline["capture_thread_finished_ms"],
            timeline["host_window_moved_ms"],
            timeline["host_window_moved_to"],
        ));
        let mut errors = Vec::new();
        let after = enum_monitors(&mut errors);
        let host_end = host.map(|h| {
            let on = monitor_of_window(h);
            json!({
                "rect": window_rect(h),
                "on_monitor": hex_text(on),
                "on_monitor_index": after.iter().find(|m| m.handle == on).map(|m| m.index),
            })
        });
        let gone = !after.iter().any(|m| m.handle == second.handle);
        self.line(format!(
            "unplug_watch end: {} monitors now, the watched one {}; host window: {}",
            after.len(),
            if gone { "GONE" } else { "still there" },
            host_end.clone().unwrap_or(Value::Null)
        ));
        json!({
            "status": "ran",
            "monitor": second.index,
            "timeline": timeline,
            "events": events,
            "capture": stats,
            "monitors_after": after,
            "enumeration_errors": errors,
            "monitor_gone": gone,
            "host_at_start": host_rect_at_start,
            "host_at_end": host_end,
        })
    }

    // --- teardown

    fn tear_down(&mut self) {
        let mut stopped = Vec::new();
        for mut h in std::mem::take(&mut self.hosts) {
            let log = h.log_tail();
            let mut r = h.stop();
            r["log_tail"] = json!(log);
            stopped.push(r);
        }
        self.teardown.insert("hosts".into(), json!(stopped));
        let mut errors = Vec::new();
        let now = enum_monitors(&mut errors);
        self.teardown.insert(
            "monitors_at_end".into(),
            json!({ "count": now.len(), "monitors": now, "errors": errors }),
        );
        self.note(format!(
            "teardown at {}: {} host(s) stopped",
            local_time(),
            stopped.len()
        ));
    }
}

/// Puts the cursor back where the pointer phase found it, on drop too (a panic mid-phase).
struct CursorRestore {
    to: (i32, i32),
    done: bool,
}

impl CursorRestore {
    fn restore(&mut self) -> std::result::Result<(), String> {
        self.done = true;
        // SAFETY: plain call; physical pixels (this process is per-monitor aware).
        unsafe { SetCursorPos(self.to.0, self.to.1) }.map_err(|e| error_text(&e))
    }
}

impl Drop for CursorRestore {
    fn drop(&mut self) {
        if !self.done {
            let put = self.restore();
            println!(
                "{WHO}: pointer phase ended early: cursor put back to {:?}: {put:?}",
                self.to
            );
        }
    }
}

/// The window picker's filter (`game::list_windows`) asked of one window, each answer recorded,
/// plus the extended styles that might matter to `CreateForWindow`.
fn capturable_checks(hwnd: usize) -> Value {
    let f = window_facts(hwnd);
    // SAFETY: plain call.
    let own = unsafe { GetCurrentProcessId() };
    let frame_area = f.bounds().map_or(0, super::area);
    let checks = json!({
        "visible": f.visible,
        "not_owned": f.owner == 0,
        "not_tool_window": f.ex_style & WS_EX_TOOLWINDOW_BITS == 0,
        "not_cloaked": f.cloaked.unwrap_or(0) == 0,
        "pid_not_zero_nor_this_process": f.pid != 0 && f.pid != own,
        "not_a_shell_class": !SHELL_CLASSES.contains(&f.class.as_str()),
        "titled_or_large": !f.title.trim().is_empty() || frame_area >= UNTITLED_MIN_AREA,
    });
    let passes = checks
        .as_object()
        .is_some_and(|o| o.values().all(|v| v == &json!(true)));
    json!({
        "checks": checks,
        "verdict": if passes { "the picker would list it" } else { "the picker would NOT list it" },
        "ex_style": format!("{:#010x}", f.ex_style),
        "style": format!("{:#010x}", f.style),
        "topmost": f.ex_style & WS_EX_TOPMOST_BITS != 0,
        "noactivate": f.ex_style & WS_EX_NOACTIVATE_BITS != 0,
        "layered": f.ex_style & WS_EX_LAYERED_BITS != 0,
        "minimized": f.minimized,
        "class": f.class,
    })
}

/// Whether WGC exists here, and what `ApiInformation` answers about each session property (the
/// agent asks the same before every start).
fn session_support() -> Value {
    let supported = GraphicsCaptureSession::IsSupported().map_err(|e| error_text(&e));
    let presence = |o: SessionOption| match session_options::presence(o) {
        Presence::Present => json!("present"),
        Presence::Absent => json!("absent"),
        Presence::Unknown(e) => json!(format!("unknown: {e}")),
    };
    json!({
        "IsSupported": supported,
        "windows_build": session_options::windows_build(),
        "IsCursorCaptureEnabled": presence(SessionOption::Cursor),
        "IsBorderRequired": presence(SessionOption::NoBorder),
        "IncludeSecondaryWindows": presence(SessionOption::NoSecondaryWindows),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_params_are_the_defaults_and_unknown_fields_are_refused() {
        assert_eq!(parse_params("{}").unwrap(), Params::default());
        assert!(parse_params(r#"{"capture_seconds": 5}"#).is_err());
        assert!(parse_params(r#"{"capture_s": 0}"#).is_err());
        assert!(parse_params(r#"{"unplug_watch_s": 601}"#).is_err());
        let p = parse_params(r#"{"unplug_watch_s": 40, "pictures": true}"#).unwrap();
        assert_eq!(p.unplug_watch_s, 40);
        assert!(p.pictures);
        assert_eq!(p.capture_s, 6);
    }

    #[test]
    fn the_agent_way_lands_on_the_primary_pixel_and_clamps_off_it() {
        for (size, p) in [(3600, 0), (3600, 1505), (3600, 3599), (2400, 1200)] {
            let (dx, _) = product_abs(p, 0, size, size);
            assert_eq!(landing(dx, 0, size), p, "{p} of {size}");
        }
        // A target right of a 3600 px primary ends on its last column.
        let (dx, _) = product_abs(3600 + 960, 0, 3600, 2400);
        assert_eq!(landing(dx, 0, 3600), 3599);
        // Left of it (negative x): its first column.
        let (dx, _) = product_abs(-1280, 0, 3600, 2400);
        assert_eq!(landing(dx, 0, 3600), 0);
    }

    #[test]
    fn virtualdesk_lands_on_every_pixel_of_a_mixed_layout() {
        // Primary 3600x2400 at 0,0 with a 2560x1440 monitor on its left: virtual -2560,0 6160x2400.
        let virt = [-2560, 0, 6160, 2400];
        for x in (-2560..3600).step_by(7) {
            let (dx, _) = virtual_abs(x, 0, virt);
            assert_eq!(landing(dx, virt[0], virt[2]), x, "x {x}");
        }
        // Above: 0,-1080 1920x1080 over a 3600x2400 primary: virtual 0,-1080 3600x3480.
        let virt = [0, -1080, 3600, 3480];
        for y in (-1080..2400).step_by(5) {
            let (_, dy) = virtual_abs(0, y, virt);
            assert_eq!(landing(dy, virt[1], virt[3]), y, "y {y}");
        }
    }

    #[test]
    fn targets_sit_inside_the_monitor() {
        let r = [3600, 0, 5520, 1080];
        for (_, x, y) in targets(r) {
            assert!(x >= r[0] && x < r[2] && y >= r[1] && y < r[3]);
        }
        assert_eq!(targets(r)[0], ("centre", 4560, 540));
        assert_eq!(targets(r)[1], ("top_left", 3792, 108));
        assert_eq!(targets(r)[4], ("bottom_right", 5327, 971));
    }

    #[test]
    fn the_host_fits_the_work_area() {
        let work = [-2560, 0, 0, 1392];
        let r = host_rect(work);
        assert_eq!(r, [-2240, 174, 640, 348]);
        assert!(r[0] >= work[0] && r[0] + r[2] <= work[2]);
        assert!(r[1] >= work[1] && r[1] + r[3] <= work[3]);
    }

    #[test]
    fn the_plain_window_sits_apart_from_the_host_and_inside_the_work_area() {
        let work = [3600, 0, 5520, 1032];
        let (h, p) = (host_rect(work), plain_rect(work));
        assert_eq!(p, [4560, 516, 480, 258]);
        assert!(p[0] >= h[0] + h[2] || p[1] >= h[1] + h[3]);
        assert!(p[0] + p[2] <= work[2] && p[1] + p[3] <= work[3]);
    }

    #[test]
    fn interval_median_and_p95() {
        assert_eq!(median_p95(&[]), None);
        let v: Vec<f64> = (1..=100).map(f64::from).collect();
        assert_eq!(median_p95(&v), Some((50.0, 95.0)));
        assert_eq!(median_p95(&[16.7]), Some((16.7, 16.7)));
    }

    #[test]
    fn gpu_instance_names() {
        let n = "pid_1234_luid_0x00000000_0x0000D1A5_phys_0_eng_0_engtype_3D";
        assert_eq!(instance_pid(n), Some(1234));
        assert_eq!(instance_engtype(n), "3D");
        assert_eq!(instance_pid("luid_0x0_phys_0"), None);
        assert_eq!(instance_engtype("pid_1_x"), "?");
    }
}
