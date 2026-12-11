//! Bring forward: which method lets a background, medium-integrity process — one that owns no
//! window and has had no input, like the agent — bring an arbitrary top-level window to the front?
//! For a plain window behind another, a minimised one, an elevated one, and a plain one while an
//! elevated window is in front. Unattended: nobody needs to be at the PC.
//!
//! ## Run it
//!
//! In the interactive desktop session (not over SSH: that session has no desktop), from `agent\`:
//!
//! ```text
//! cargo test -p afklink-capture --release --lib bring_forward_probe -- --ignored --nocapture
//! ```
//!
//! or the built test exe with the argument line `bring_forward_probe --ignored --nocapture`. The
//! probe moves the focus and the z-order for three to five minutes and says so first.
//!
//! - Parameters: an optional JSON file, `agent\target\bring-forward-params.json` (or the path in
//!   `AFK_BF_PARAMS`); without it the defaults of [`Params`] apply. Unknown fields are refused.
//! - Output: `agent\target\bring-forward-<yyyymmdd-hhmmss>.json` (or `AFK_PROBE_OUT`), a readable
//!   copy of the summary next to it (`.txt`), and the helper processes' jobs, results and logs in a
//!   `-files` folder beside it. The JSON is rewritten after every attempt, so a killed run still
//!   leaves what it measured.
//!
//! ## Roles
//!
//! One test binary, three roles; the test reads `AFK_BF_ROLE` first and re-runs its own exe for the
//! helper roles (`--exact --ignored --nocapture`, the job in a JSON file named by `AFK_BF_JOB`, the
//! result written to `AFK_BF_OUT`):
//!
//! - `host`: one plain top-level window of its own class; pumps messages until its stdin closes (the
//!   orchestrator dropping the pipe, or dying) or its lifetime cap fires. Two of them: the ordinary
//!   target and the ordinary cover.
//! - `actor`: exactly one attempt on one window with one method, observed until 1.5 s after the
//!   method's first call, then exits. A fresh process each time: the right to take the foreground
//!   depends on a process's history. It owns no window, has had no input before its method, and is
//!   started by the orchestrator, which is never the foreground process and never injects input
//!   itself. The same role with the method `stage` sets a scene: it is the only process that ever
//!   presses anything to win the foreground for the cover, and it has exited before the quiet
//!   interval that precedes each attempt.
//! - the orchestrator (no role): builds each scene, runs the stager and then the actor, records,
//!   tears everything down.
//!
//! ## Methods (one per actor)
//!
//! - `sfw`: `SetForegroundWindow`.
//! - `key_e8_sfw`: `SendInput` of the unassigned virtual key 0xE8, down and up in one call, then
//!   `SetForegroundWindow` — the game helper's second rung, mirrored (the same input, the same tag).
//! - `uia_setfocus`: UI Automation `ElementFromHandle(hwnd).SetFocus()` (client timeouts 500 ms, as
//!   the helper's).
//! - `mouse_nop_sfw`: `SendInput` of a relative mouse move by (0, 0), then `SetForegroundWindow`.
//! - `ladder`: the helper's three rungs in order, each checked within 150 / 150 / 250 ms, stopping
//!   at the first that works; before the second and third the window in front must still be the one
//!   the ladder began with (the helper's `still`).
//!
//! A minimised target is first restored with `ShowWindowAsync(SW_RESTORE)`; the sampler already
//! runs then, so a target that the restore itself brings to the front is attributed to `restore`
//! (column `by`, and `first` is negative: ms before the method's first call). The minimised scenes
//! also run `no_restore_methods` once without the restore.
//!
//! Deviations from the production ladder, also stated in the JSON and the summary: after the
//! restore the probe waits `restore_wait_ms` before the method (production does not; `ladder` here
//! waits 0 ms, as production); the skip of UI Automation when the front process is suspended is not
//! mirrored; the stager injects the key 0xE8 after setting each scene (`stage_inject_always`), so
//! every attempt runs about `quiet_ms` after an injected input — the condition of an agent being
//! driven remotely. How long ago the last input was decides much: it is a column of the summary.
//!
//! ## Scenes (each × each method)
//!
//! - A: the plain target behind the plain cover, the cover in front.
//! - B: the plain target minimised, the cover in front.
//! - C: an elevated window (Task Manager, started by the probe) behind the cover. A fresh Task
//!   Manager for every attempt: the previous one is closed (and checked gone), the cover is put in
//!   front, Task Manager is started, where it opened (in front or behind) is recorded, then the scene
//!   is set as usual.
//! - Cmin: the same with Task Manager started minimised (`SW_SHOWMINNOACTIVE`); runs by itself when
//!   any attempt of C could not be set, or when the params name it.
//! - E: a window that already exists, matched by exe file name and/or title (params `external`),
//!   the cover over it. The probe never starts, restores, minimises, moves or closes it: its
//!   attempts run without the restore, and a minimised one gets only `no_restore_methods`.
//! - F: a program the probe starts (params `launch`): scenes A and B against its main window, then
//!   that one process is closed (`WM_CLOSE`, then terminated after a grace period). A program that
//!   exits by itself (a launcher handing over) is reported in `left_open`.
//! - D: the plain target while the elevated window is in front. Last, because with an elevated
//!   window in front injected input is dropped and the next scenes might not be set.
//!
//! Task Manager auto-elevates without a prompt only for an administrator with a split token at the
//! default UAC level. It is started only when the token is such (`TokenElevationTypeLimited`), UAC
//! is on (`EnableLUA` = 1), `ConsentPromptBehaviorAdmin` is 0 or 5, Administrator protection is off
//! (`TypeOfAdminApprovalMode` absent or 1), and a process snapshot shows no Task Manager running (a
//! failed snapshot skips the scenes: the probe cannot tell). Closing it from a medium-integrity
//! process: `EndTask` (forced) on its window, after checking the window still belongs to the pid
//! the probe started; then `WM_CLOSE`; then `TerminateProcess` through the handle `ShellExecuteEx`
//! returned. If it stays open the JSON and the summary say `left_open` first.
//!
//! Before every attempt the scene is set (the stager: `SetForegroundWindow`, the 0xE8 key, UI
//! Automation and, for the probe's own windows only, a click on a visible point of the window,
//! the cursor put back after it), checked with `GetForegroundWindow`, left alone for `quiet_ms` and
//! checked again. A scene that cannot be set is recorded as `scene_failed` with the facts.
//!
//! ## Threads and waits
//!
//! - Orchestrator: the test thread runs everything; a watchdog thread sets the abort flag at
//!   `overall_timeout_s` (the matrix then stops and the teardown runs) and, if the run is still not
//!   done 60 s later, terminates the launched program, tries to close Task Manager, notes it in the
//!   summary and exits the process (the hosts then see their stdin close). `ShellExecuteEx` runs on
//!   its own thread with a single-threaded COM apartment; the test thread waits for it at most 15 s.
//!   Every other wait polls with a deadline: host ready 10 s, actor `actor_timeout_ms` + 5 s, host
//!   exit 3 s, kill 2 s, window state 2 s, Task Manager's window 15 s and each closing step 3 s,
//!   the launched program's window `window_timeout_ms` and its close `close_grace_ms`.
//! - Host: the test thread creates the window and pumps it (`GetMessageW`), woken at the latest by
//!   its lifetime timer (`overall_timeout_s` + 120 s); a second thread blocks reading stdin and posts
//!   `WM_CLOSE` when it ends — it ends with the process.
//! - Actor: the test thread initialises COM (multithreaded) only for the methods that use UI
//!   Automation, restores, runs the method and joins the sampler thread, which polls the foreground
//!   every 2 ms from before the restore until 1.5 s after the method's first call (at most 60 s); a
//!   watchdog thread exits the process after `actor_timeout_ms`.
//!
//! ## What it never does
//!
//! `AttachThreadInput`, `SwitchToThisWindow`, `LockSetForegroundWindow`,
//! `AllowSetForegroundWindow`, `SystemParametersInfo` setters, or any other change of a system
//! setting. It minimises, moves and closes only the windows it created (its hosts, the program it
//! launched, and the Task Manager it started); it clicks only on its own host windows. Window titles
//! are recorded for its own windows only.

use std::collections::HashMap;
use std::ffi::c_void;
use std::fs::File;
use std::io::Read as _;
use std::mem::size_of;
use std::os::windows::process::CommandExt;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use windows::core::{w, Interface, BOOL, PCWSTR};
use windows::Win32::Foundation::{
    GetLastError, SetLastError, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, HANDLE, HINSTANCE, HWND,
    LPARAM, LRESULT, POINT, RECT, WIN32_ERROR, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, GetSysColorBrush, MonitorFromPoint, MonitorFromWindow, COLOR_WINDOW,
    MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::Security::{
    GetTokenInformation, TokenElevationType, TOKEN_ELEVATION_TYPE, TOKEN_QUERY,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT,
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, COINIT_MULTITHREADED,
};
use windows::Win32::System::Console::GetConsoleWindow;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId, GetProcessId, OpenProcess,
    OpenProcessToken, TerminateProcess, PROCESS_TERMINATE,
};
use windows::Win32::UI::Accessibility::{CUIAutomation8, IUIAutomation, IUIAutomation2};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetLastInputInfo, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, LASTINPUTINFO, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MOVE, MOUSEINPUT, MOUSE_EVENT_FLAGS, VIRTUAL_KEY,
};
use windows::Win32::UI::Shell::{
    ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS,
    SHELLEXECUTEINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetAncestor, GetCursorPos,
    GetMessageW, GetWindowPlacement, GetWindowRect, IsIconic, IsWindowVisible, LoadCursorW,
    PostMessageW, PostQuitMessage, RegisterClassW, SetCursorPos, SetForegroundWindow, SetTimer,
    SetWindowPos, ShowWindow, ShowWindowAsync, SystemParametersInfoW, TranslateMessage,
    WindowFromPoint, GA_ROOT, IDC_ARROW, MSG, SHOW_WINDOW_CMD, SPI_GETFOREGROUNDFLASHCOUNT,
    SPI_GETFOREGROUNDLOCKTIMEOUT, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOZORDER, SW_MINIMIZE,
    SW_RESTORE, SW_SHOWMINNOACTIVE, SW_SHOWNOACTIVATE, SW_SHOWNORMAL,
    SYSTEM_PARAMETERS_INFO_ACTION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WINDOWPLACEMENT,
    WM_ACTIVATEAPP, WM_CLOSE, WM_DESTROY, WM_TIMER, WNDCLASSW, WS_OVERLAPPEDWINDOW,
};

use super::win::{
    error_text, foreground, hwnd_of, local_time, make_dpi_aware, now_filetime, os_version,
    output_path, own_process, process_facts, snapshot, top_level_windows, window_alive,
    window_facts, window_pid, window_visible, write_json, Owned,
};
use super::{area, clip, Rect};

const WHO: &str = "bring_forward_probe";
/// The test's path inside this crate's test binary, for re-running it in a helper role.
const TEST_PATH: &str = "probe::bring_forward::bring_forward_probe";
const ROLE_ENV: &str = "AFK_BF_ROLE";
const JOB_ENV: &str = "AFK_BF_JOB";
const OUT_ENV: &str = "AFK_BF_OUT";
const PARAMS_ENV: &str = "AFK_BF_PARAMS";
const PARAMS_FILE: &str = "bring-forward-params.json";
/// `CREATE_NO_WINDOW`: a helper role gets no console window of its own (it would show and might
/// take the foreground).
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// The game helper's one key: unassigned, so no program acts on it (`afklink-game-helper`'s
/// `UNASSIGNED_VK`).
const UNASSIGNED_VK: u16 = 0xE8;
/// The game helper's tag in `dwExtraInfo` («AFKH»), mirrored so the key is the same input.
const HELPER_INPUT_TAG: usize = 0x4146_4B48;
const HOST_CLASS: PCWSTR = w!("AFKLinkBringForwardHost");
const HOST_CLASS_NAME: &str = "AFKLinkBringForwardHost";
const HOST_TIMER: usize = 1;
const METHODS: [&str; 5] = [
    "sfw",
    "key_e8_sfw",
    "uia_setfocus",
    "mouse_nop_sfw",
    "ladder",
];
/// The scene-setting method: the ladder, then a click for the probe's own windows.
const STAGE: &str = "stage";
/// Every scene, in the order they run.
const SCENES: [&str; 7] = ["A", "B", "C", "Cmin", "E", "F", "D"];
/// UI Automation client timeouts, ms (the game helper's).
const UIA_TIMEOUT_MS: u32 = 500;
/// The ladder's checks after each rung (the game helper's).
const RUNG_WAIT: Duration = Duration::from_millis(150);
const UIA_WAIT: Duration = Duration::from_millis(250);
const CLICK_WAIT: Duration = Duration::from_millis(250);
const FRONT_POLL: Duration = Duration::from_millis(10);
const SAMPLE_POLL: Duration = Duration::from_millis(2);
/// The sampler's own limit, from its start, ms.
const SAMPLER_LIMIT_MS: f64 = 60_000.0;
const HOST_READY: Duration = Duration::from_secs(10);
const HOST_STOP: Duration = Duration::from_secs(3);
const KILL_WAIT: Duration = Duration::from_secs(2);
const STATE_WAIT: Duration = Duration::from_secs(2);
const SHELL_TIMEOUT: Duration = Duration::from_secs(15);
const TASKMGR_WINDOW: Duration = Duration::from_secs(15);
/// After Task Manager's window appears, before reading where it opened.
const TASKMGR_SETTLE: Duration = Duration::from_millis(500);
const CLOSE_STEP: Duration = Duration::from_secs(3);
/// Past the overall timeout, how long the teardown may take before the watchdog ends the process.
const EMERGENCY_GRACE: Duration = Duration::from_secs(60);
/// How far the cover reaches past the target's frame on each side, px.
const COVER_MARGIN: i32 = 60;
const TASKMGR_EXE: &str = "taskmgr.exe";
const POLICY_KEY: PCWSTR = w!("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Policies\\System");
/// `TokenElevationTypeLimited`: an administrator's filtered token (UAC on, split token).
const ELEVATION_LIMITED: i32 = 3;
/// The sampler's "the method has not started yet".
const NOT_STARTED: u64 = u64::MAX;

#[link(name = "user32")]
unsafe extern "system" {
    /// Closes a window through the window manager (`WM_CLOSE`, then, forced, the process).
    fn EndTask(hwnd: HWND, shutdown: BOOL, force: BOOL) -> BOOL;
}

#[test]
#[ignore = "moves the focus and z-order for minutes and starts Task Manager; run by hand in the desktop session, see the module docs"]
fn bring_forward_probe() -> Result<()> {
    match std::env::var(ROLE_ENV) {
        Ok(role) => run_role(&role),
        Err(std::env::VarError::NotPresent) => orchestrate(),
        Err(error) => Err(anyhow!("{ROLE_ENV} is unreadable: {error}")),
    }
}

// ---------------------------------------------------------------------------------------------
// Parameters

/// A window of the probe's own: title, position relative to the primary monitor's work area, size.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct WindowSpec {
    title: String,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

/// Scene E: a window that already exists. At least one of the two; both must match when both given.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct External {
    /// The process's exe file name, compared whole, case-insensitively (`ScrydeGame.bin`).
    #[serde(default)]
    exe: Option<String>,
    /// A substring of the window's title, case-insensitively.
    #[serde(default)]
    title: Option<String>,
}

/// Scene F: a program the probe starts and closes.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Launch {
    exe: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default = "default_window_timeout")]
    window_timeout_ms: u64,
    #[serde(default = "default_close_grace")]
    close_grace_ms: u64,
}

fn default_window_timeout() -> u64 {
    20_000
}

fn default_close_grace() -> u64 {
    5_000
}

/// The run's parameters; every field optional in the file.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct Params {
    /// After the scene is set and before the actor starts: no injected input, ms.
    quiet_ms: u64,
    /// After `ShowWindowAsync(SW_RESTORE)` of a minimised target, before the method, ms (`ladder`
    /// always waits 0 ms, as production).
    restore_wait_ms: u64,
    /// When the actor reads the foreground after its method's first call, ms, ascending.
    sample_ms: Vec<u64>,
    methods: Vec<String>,
    /// Which of A, B, C, Cmin, D, E, F run (always in the order A, B, C, Cmin, E, F, D). E and F also
    /// need `external` and `launch`; Cmin runs without being named when an attempt of C failed to
    /// set its scene.
    scenes: Vec<String>,
    /// Methods run once more without the restore on a minimised target.
    no_restore_methods: Vec<String>,
    /// The matrix stops here and the teardown runs, s.
    overall_timeout_s: u64,
    /// One actor's own limit, ms.
    actor_timeout_ms: u64,
    /// The stager may click on a visible point of the probe's own window when nothing else set it.
    stage_click: bool,
    /// The stager presses the key 0xE8 once after setting the scene even when it did not need it,
    /// so every attempt runs about `quiet_ms` after an injected input.
    stage_inject_always: bool,
    /// Scenes C, Cmin and D may start Task Manager (still only after the checks in the module docs).
    elevated: bool,
    target: WindowSpec,
    cover: WindowSpec,
    external: Option<External>,
    launch: Option<Launch>,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            quiet_ms: 3000,
            restore_wait_ms: 300,
            sample_ms: vec![20, 100, 500, 1500],
            methods: METHODS.iter().map(|m| (*m).to_owned()).collect(),
            scenes: ["A", "B", "C", "D", "E", "F"]
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
            no_restore_methods: vec!["sfw".to_owned()],
            overall_timeout_s: 420,
            actor_timeout_ms: 15_000,
            stage_click: true,
            stage_inject_always: true,
            elevated: true,
            target: WindowSpec {
                title: "AFKLink bring-forward target".to_owned(),
                x: 160,
                y: 120,
                w: 640,
                h: 480,
            },
            cover: WindowSpec {
                title: "AFKLink bring-forward cover".to_owned(),
                x: 80,
                y: 80,
                w: 960,
                h: 720,
            },
            external: None,
            launch: None,
        }
    }
}

/// Parse and check the params file's text.
fn parse_params(text: &str) -> std::result::Result<Params, String> {
    let params: Params = serde_json::from_str(text).map_err(|e| format!("params: {e}"))?;
    validate(&params)?;
    Ok(params)
}

fn validate(p: &Params) -> std::result::Result<(), String> {
    for m in p.methods.iter().chain(&p.no_restore_methods) {
        if !METHODS.contains(&m.as_str()) {
            return Err(format!(
                "unknown method {m:?} (known: {})",
                METHODS.join(", ")
            ));
        }
    }
    if p.methods.is_empty() {
        return Err("methods is empty".to_owned());
    }
    for s in &p.scenes {
        if !SCENES.contains(&s.as_str()) {
            return Err(format!(
                "unknown scene {s:?} (known: {})",
                SCENES.join(", ")
            ));
        }
    }
    if p.sample_ms.is_empty() || p.sample_ms.windows(2).any(|w| w[0] >= w[1]) {
        return Err("sample_ms must be non-empty and strictly ascending".to_owned());
    }
    if p.sample_ms.iter().any(|t| *t > 10_000) {
        return Err("sample_ms beyond 10000 ms".to_owned());
    }
    if p.quiet_ms > 60_000 || p.restore_wait_ms > 10_000 {
        return Err("quiet_ms (max 60000) or restore_wait_ms (max 10000) out of range".to_owned());
    }
    if !(30..=3600).contains(&p.overall_timeout_s) {
        return Err("overall_timeout_s must be 30..=3600".to_owned());
    }
    if !(2_000..=120_000).contains(&p.actor_timeout_ms) {
        return Err("actor_timeout_ms must be 2000..=120000".to_owned());
    }
    for (name, spec) in [("target", &p.target), ("cover", &p.cover)] {
        if spec.w < 100 || spec.h < 100 || spec.w > 8000 || spec.h > 8000 {
            return Err(format!("{name}: w and h must be 100..=8000"));
        }
    }
    if let Some(e) = &p.external {
        let given = |o: &Option<String>| o.as_deref().is_some_and(|t| !t.trim().is_empty());
        if !given(&e.exe) && !given(&e.title) {
            return Err("external: give exe, title or both".to_owned());
        }
    }
    if let Some(l) = &p.launch {
        if l.exe.trim().is_empty() {
            return Err("launch: exe is empty".to_owned());
        }
        if l.window_timeout_ms > 120_000 || l.close_grace_ms > 60_000 {
            return Err(
                "launch: window_timeout_ms (max 120000) or close_grace_ms (max 60000) out of range"
                    .to_owned(),
            );
        }
    }
    Ok(())
}

/// The scenes to run, in the probe's fixed order; Cmin comes with C (it then runs only when needed,
/// unless named).
fn scene_order(asked: &[String]) -> Vec<&'static str> {
    let has = |s: &str| asked.iter().any(|a| a == s);
    SCENES
        .iter()
        .copied()
        .filter(|s| has(s) || (*s == "Cmin" && has("C")))
        .collect()
}

/// What a production comparison must know about how this probe differs from the game helper.
fn deviations(p: &Params) -> Vec<String> {
    let mut d = vec![
        format!(
            "after ShowWindowAsync(SW_RESTORE) of a minimised target the probe waits \
             restore_wait_ms ({} ms) before the method; production does not wait (the `ladder` \
             method here waits 0 ms, as production)",
            p.restore_wait_ms
        ),
        "the probe does not skip UI Automation when the front process is suspended; production \
         does"
            .to_owned(),
    ];
    if p.stage_inject_always {
        d.push(format!(
            "the stager presses the key 0xE8 once after setting each scene, so every attempt runs \
             about quiet_ms ({} ms) after an injected input (an agent being driven remotely)",
            p.quiet_ms
        ));
    } else {
        d.push(
            "stage_inject_always is off: the time since the last input differs between attempts \
             (see the age column)"
                .to_owned(),
        );
    }
    d
}

/// How to read the summary table.
const READING_NOTES: [&str; 4] = [
    "age: ms since the session's last input (injected or not) when the actor started. Foreground \
     rights depend on it: after minutes without input plain SetForegroundWindow may succeed, a few \
     seconds after an input it is refused. Compare rows only at similar ages.",
    "first: ms from the method's first call to the target first in front; negative means before \
     it. by=restore: the ShowWindowAsync(SW_RESTORE) before the method brought it (not the method); \
     by=already: it was in front before anything was called. A late activation by the asynchronous \
     restore after the method started shows as by=method; compare first_fg_from_restore_ms in the \
     JSON.",
    "KEY=n / MOVE=n / CLICK=n: how many events SendInput inserted, not whether they arrived: with an \
     elevated window in front (scene D) UIPI drops injected input silently and SendInput still \
     returns 2.",
    "rung: for ladder, the rung that brought the target (none: no rung did); for the other methods -.",
];

// ---------------------------------------------------------------------------------------------
// Small Win32 reads shared by the roles

/// Run one call with the thread's last error cleared before it and read right after it.
fn traced<T>(call: impl FnOnce() -> T) -> (T, u32) {
    // SAFETY: sets this thread's last-error value; no pointers.
    unsafe { SetLastError(WIN32_ERROR(0)) };
    let value = call();
    // SAFETY: reads this thread's last-error value.
    let last_error = unsafe { GetLastError() }.0;
    (value, last_error)
}

fn hex(v: usize) -> String {
    format!("{v:#x}")
}

fn ms_since(t0: Instant) -> f64 {
    (t0.elapsed().as_secs_f64() * 10_000.0).round() / 10.0
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn iconic(hwnd: usize) -> bool {
    // SAFETY: plain call; any value is accepted.
    unsafe { IsIconic(hwnd_of(hwnd)) }.as_bool()
}

fn visible(hwnd: usize) -> bool {
    // SAFETY: plain call; any value is accepted.
    unsafe { IsWindowVisible(hwnd_of(hwnd)) }.as_bool()
}

fn window_rect(hwnd: usize) -> Option<Rect> {
    let mut r = RECT::default();
    // SAFETY: a live RECT.
    unsafe { GetWindowRect(hwnd_of(hwnd), &mut r) }
        .ok()
        .map(|()| [r.left, r.top, r.right, r.bottom])
}

/// Where the window goes when restored (its rectangle while minimised is off-screen).
fn normal_rect(hwnd: usize) -> Option<Rect> {
    let mut p = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    // SAFETY: a live WINDOWPLACEMENT with `length` set.
    unsafe { GetWindowPlacement(hwnd_of(hwnd), &mut p) }
        .ok()
        .map(|()| {
            let r = p.rcNormalPosition;
            [r.left, r.top, r.right, r.bottom]
        })
}

fn centre(r: Rect) -> (i32, i32) {
    ((r[0] + r[2]) / 2, (r[1] + r[3]) / 2)
}

/// The top-level window under a screen point (`WindowFromPoint`, then its root).
fn root_at(x: i32, y: i32) -> usize {
    // SAFETY: plain calls; a point with no window answers null.
    let hit = unsafe { WindowFromPoint(POINT { x, y }) };
    if hit.0.is_null() {
        return 0;
    }
    // SAFETY: plain call.
    unsafe { GetAncestor(hit, GA_ROOT) }.0 as usize
}

/// The top-level window at the centre of `hwnd`; `None` while it is minimised or has no rectangle.
fn top_at_centre(hwnd: usize) -> Option<usize> {
    if iconic(hwnd) {
        return None;
    }
    let (x, y) = centre(window_rect(hwnd)?);
    Some(root_at(x, y))
}

/// ms since the session's last keyboard or mouse input, injected or not; a read.
fn last_input_age_ms() -> Option<u32> {
    let mut info = LASTINPUTINFO {
        cbSize: size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    // SAFETY: a live LASTINPUTINFO with `cbSize` set.
    if !unsafe { GetLastInputInfo(&mut info) }.as_bool() {
        return None;
    }
    // SAFETY: plain call.
    Some(unsafe { GetTickCount() }.wrapping_sub(info.dwTime))
}

/// `SystemParametersInfoW` read of a one-u32 setting.
fn spi_u32(action: SYSTEM_PARAMETERS_INFO_ACTION) -> Value {
    let mut value = 0u32;
    // SAFETY: `value` is a live u32, which both actions read here write.
    match unsafe {
        SystemParametersInfoW(
            action,
            0,
            Some((&mut value as *mut u32).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    } {
        Ok(()) => json!(value),
        Err(error) => json!({ "error": error_text(&error) }),
    }
}

fn file_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map_or_else(|| path.to_owned(), |n| n.to_string_lossy().into_owned())
}

/// A window as the foreground reads need it: class, exe, integrity; the title only for the probe's
/// own host windows.
fn win_facts(hwnd: usize, epoch: u64) -> Value {
    if hwnd == 0 {
        return json!({ "hwnd": "0x0", "none": true });
    }
    let f = window_facts(hwnd);
    let p = process_facts(f.pid, epoch);
    let exe = p
        .get("path")
        .and_then(Value::as_str)
        .map_or_else(|| "?".to_owned(), file_name);
    let mut facts = json!({
        "hwnd": hex(hwnd),
        "pid": f.pid,
        "class": f.class,
        "exe": exe,
        "integrity": p.get("integrity").cloned().unwrap_or(Value::Null),
        "elevated": p.get("elevated").cloned().unwrap_or(Value::Null),
        "minimized": f.minimized,
        "visible": f.visible,
        "topmost": f.topmost(),
    });
    if f.class == HOST_CLASS_NAME {
        facts["title"] = json!(f.title);
    }
    for key in ["open_error", "token_error", "integrity_error"] {
        if let Some(e) = p.get(key) {
            facts[key] = e.clone();
        }
    }
    facts
}

/// Short text of a window for the printed lines: exe and class.
fn win_short(facts: &Value) -> String {
    let s = |k: &str| facts.get(k).and_then(Value::as_str).unwrap_or("?");
    if facts.get("none").is_some() {
        return "none".to_owned();
    }
    format!(
        "{} {} {}[{}]",
        s("hwnd"),
        s("exe"),
        clip(s("class"), 24),
        s("integrity")
    )
}

/// Whether a window of `pid` is in front within `within`, polled every 10 ms; with when (ms).
fn front_within(pid: u32, within: Duration) -> (bool, Option<f64>) {
    let t0 = Instant::now();
    loop {
        let fg = foreground();
        if fg != 0 && window_pid(fg) == pid {
            return (true, Some(ms_since(t0)));
        }
        if t0.elapsed() >= within {
            return (false, None);
        }
        thread::sleep(FRONT_POLL);
    }
}

/// Write a JSON next to its final path and rename it there, so a reader never sees half of it.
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

fn env_path(name: &str) -> Result<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| anyhow!("{name} is not set"))
}

// ---------------------------------------------------------------------------------------------
// Helper roles

fn run_role(role: &str) -> Result<()> {
    let job = env_path(JOB_ENV)?;
    let out = env_path(OUT_ENV)?;
    let job = read_json(&job)?;
    match role {
        "host" => run_host(serde_json::from_value(job).context("host job")?, &out),
        "actor" => run_actor(serde_json::from_value(job).context("actor job")?, &out),
        other => Err(anyhow!("{ROLE_ENV}={other:?}: unknown role")),
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct HostJob {
    title: String,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    minimized: bool,
    max_s: u64,
}

unsafe extern "system" fn host_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_TIMER if wparam.0 == HOST_TIMER => {
            println!("host: lifetime cap reached: destroying the window");
            // SAFETY: this thread's own window.
            if let Err(error) = unsafe { DestroyWindow(hwnd) } {
                println!("host: DestroyWindow failed: {}", error_text(&error));
                // SAFETY: ends this thread's loop all the same.
                unsafe { PostQuitMessage(1) };
            }
            LRESULT(0)
        }
        WM_ACTIVATEAPP => {
            println!(
                "host: {} at {}",
                if wparam.0 != 0 {
                    "activated"
                } else {
                    "deactivated"
                },
                local_time()
            );
            // SAFETY: default handling of a message of this thread's window.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_DESTROY => {
            // SAFETY: plain call on this thread.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        // SAFETY: default handling (WM_CLOSE destroys the window).
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// One plain window, pumped until stdin closes or the lifetime cap fires.
fn run_host(job: HostJob, out: &Path) -> Result<()> {
    let mut notes = Vec::new();
    let dpi = make_dpi_aware("host", &mut notes);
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
        // SAFETY: a system brush; it needs no freeing.
        hbrBackground: unsafe { GetSysColorBrush(COLOR_WINDOW) },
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
            Default::default(),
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
    let show: SHOW_WINDOW_CMD = if job.minimized {
        SW_SHOWMINNOACTIVE
    } else {
        SW_SHOWNOACTIVATE
    };
    // SAFETY: this thread's own window. The answer is the previous visibility, not an error.
    let _was_visible = unsafe { ShowWindow(hwnd, show) };
    // SAFETY: this thread's own window; no callback (WM_TIMER arrives in the queue).
    if unsafe { SetTimer(Some(hwnd), HOST_TIMER, (job.max_s * 1000) as u32, None) } == 0 {
        println!(
            "host: SetTimer failed ({}): no lifetime cap, only stdin ends it",
            std::io::Error::last_os_error()
        );
    }
    let bits = hwnd.0 as usize;
    // SAFETY: plain calls.
    let (pid, tid) = unsafe { (GetCurrentProcessId(), GetCurrentThreadId()) };
    write_atomic(
        out,
        &json!({
            "hwnd": hex(bits), "hwnd_raw": bits, "pid": pid, "thread": tid,
            "dpi": dpi, "notes": notes,
        }),
    )?;
    println!(
        "host: window {} ({:?}) pid {pid} thread {tid}, lifetime cap {} s",
        hex(bits),
        job.title,
        job.max_s
    );
    thread::Builder::new()
        .name("bf-host-stdin".to_owned())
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
    println!("host: message loop ended at {}", local_time());
    Ok(())
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct ActorJob {
    method: String,
    hwnd: usize,
    /// Restore the target first if it is minimised.
    restore: bool,
    restore_wait_ms: u64,
    sample_ms: Vec<u64>,
    /// Only for `stage` on the probe's own window: a click on a visible point when the ladder failed.
    allow_click: bool,
    /// Only for `stage`: press the key 0xE8 once at the end if the ladder did not press it.
    #[serde(default)]
    inject_after: bool,
    timeout_ms: u64,
}

struct ComGuard;
impl Drop for ComGuard {
    fn drop(&mut self) {
        // SAFETY: paired on this thread with a successful CoInitializeEx.
        unsafe { CoUninitialize() };
    }
}

/// The in-process UI Automation client with the game helper's bounded timeouts.
fn uia_client() -> std::result::Result<IUIAutomation, String> {
    // SAFETY: COM is initialized on this thread.
    let automation: IUIAutomation =
        unsafe { CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER) }
            .map_err(|e| format!("CoCreateInstance(CUIAutomation8): {}", error_text(&e)))?;
    let bounded: IUIAutomation2 = automation
        .cast()
        .map_err(|e| format!("IUIAutomation2: {}", error_text(&e)))?;
    // SAFETY: only this client's timeouts.
    unsafe {
        bounded
            .SetConnectionTimeout(UIA_TIMEOUT_MS)
            .map_err(|e| format!("SetConnectionTimeout: {}", error_text(&e)))?;
        bounded
            .SetTransactionTimeout(UIA_TIMEOUT_MS)
            .map_err(|e| format!("SetTransactionTimeout: {}", error_text(&e)))?;
    }
    Ok(automation)
}

/// One attempt's calls, in order, with their times since the sampler's start (`t0`: right before
/// the restore, or the method when there is none).
struct Ctx<'a> {
    hwnd: usize,
    pid: u32,
    t0: Instant,
    uia: Option<&'a IUIAutomation>,
    allow_click: bool,
    key_sent: bool,
    calls: Vec<Value>,
    short: Vec<String>,
}

impl Ctx<'_> {
    fn push(&mut self, call: Value, short: String) {
        println!("actor: {call}");
        self.calls.push(call);
        self.short.push(short);
    }

    fn sfw(&mut self) -> bool {
        let at = ms_since(self.t0);
        // SAFETY: asks the window manager to activate the target; nothing else is changed.
        let (ok, err) = traced(|| unsafe { SetForegroundWindow(hwnd_of(self.hwnd)) }.as_bool());
        self.push(
            json!({ "api": "SetForegroundWindow", "t_ms": at, "ret": ok, "last_error": err }),
            format!("SFW={}/{err}", u8::from(ok)),
        );
        ok
    }

    fn wait_front(&mut self, within: Duration) -> bool {
        let at = ms_since(self.t0);
        let (in_front, after) = front_within(self.pid, within);
        self.push(
            json!({ "api": "wait_front", "t_ms": at, "within_ms": within.as_millis() as u64,
                    "in_front": in_front, "after_ms": after }),
            format!("front={}", u8::from(in_front)),
        );
        in_front
    }

    /// The game helper's key, mirrored: 0xE8 down and up in one SendInput; only the press in, the
    /// release once more.
    fn key_e8(&mut self) -> bool {
        let at = ms_since(self.t0);
        let key = |flags: KEYBD_EVENT_FLAGS| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(UNASSIGNED_VK),
                    wScan: 0,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: HELPER_INPUT_TAG,
                },
            },
        };
        let both = [key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)];
        // SAFETY: two well-formed keyboard inputs of the size given.
        let (sent, err) = traced(|| unsafe { SendInput(&both, size_of::<INPUT>() as i32) });
        let mut call = json!({ "api": "SendInput(key 0xE8 down+up)", "t_ms": at, "ret": sent,
                               "last_error": err });
        let mut ok = sent == 2;
        if sent == 1 {
            // SAFETY: one well-formed keyboard input.
            let (again, err2) =
                traced(|| unsafe { SendInput(&both[1..], size_of::<INPUT>() as i32) });
            call["release_again"] = json!({ "ret": again, "last_error": err2 });
            ok = again == 1;
        }
        self.key_sent = true;
        self.push(call, format!("KEY={sent}/{err}"));
        ok
    }

    fn mouse_nop(&mut self) -> bool {
        let at = ms_since(self.t0);
        let input = [mouse(MOUSEEVENTF_MOVE)];
        // SAFETY: one well-formed relative mouse move by (0, 0).
        let (sent, err) = traced(|| unsafe { SendInput(&input, size_of::<INPUT>() as i32) });
        self.push(
            json!({ "api": "SendInput(mouse move 0,0)", "t_ms": at, "ret": sent, "last_error": err }),
            format!("MOVE={sent}/{err}"),
        );
        sent == 1
    }

    /// `None` when UI Automation did not start; else whether SetFocus answered ok.
    fn uia_focus(&mut self) -> Option<bool> {
        let at = ms_since(self.t0);
        let Some(uia) = self.uia else {
            self.push(
                json!({ "api": "UIA SetFocus", "t_ms": at, "skipped": "UI Automation unavailable" }),
                "UIA=n/a".to_owned(),
            );
            return None;
        };
        // SAFETY: UI Automation's element for the target, with the client's bounded timeouts.
        let element = unsafe { uia.ElementFromHandle(hwnd_of(self.hwnd)) };
        let (ok, call) = match element {
            Err(e) => (
                false,
                json!({ "api": "UIA ElementFromHandle", "t_ms": at,
                        "hresult": format!("{:#010x}", e.code().0 as u32), "error": error_text(&e) }),
            ),
            Ok(element) => {
                let at2 = ms_since(self.t0);
                // SAFETY: as above.
                match unsafe { element.SetFocus() } {
                    Ok(()) => (
                        true,
                        json!({ "api": "UIA SetFocus", "t_ms": at2, "hresult": "0x00000000" }),
                    ),
                    Err(e) => (
                        false,
                        json!({ "api": "UIA SetFocus", "t_ms": at2,
                                "hresult": format!("{:#010x}", e.code().0 as u32),
                                "error": error_text(&e) }),
                    ),
                }
            }
        };
        let hr = call
            .get("hresult")
            .and_then(Value::as_str)
            .unwrap_or("?")
            .to_owned();
        self.push(call, format!("UIA={hr}"));
        Some(ok)
    }

    /// A click on a visible point of the target (the stager, the probe's own windows only); the
    /// cursor goes back where it was.
    fn click(&mut self) -> bool {
        let at = ms_since(self.t0);
        let Some(r) = window_rect(self.hwnd) else {
            self.push(
                json!({ "api": "click", "t_ms": at, "skipped": "no window rectangle" }),
                "CLICK=n/a".to_owned(),
            );
            return false;
        };
        // A grid over the lower part (below the title bar): the first point where the target is
        // the window on top.
        let mut point = None;
        'grid: for gy in 1..=6 {
            for gx in 1..=6 {
                let x = r[0] + (r[2] - r[0]) * gx / 7;
                let y = r[1] + 48 + (r[3] - r[1] - 48) * gy / 7;
                if root_at(x, y) == self.hwnd {
                    point = Some((x, y));
                    break 'grid;
                }
            }
        }
        let Some((x, y)) = point else {
            self.push(
                json!({ "api": "click", "t_ms": at, "skipped": "no visible point of the window" }),
                "CLICK=hidden".to_owned(),
            );
            return false;
        };
        let mut saved = POINT::default();
        // SAFETY: a live POINT.
        let saved_ok = unsafe { GetCursorPos(&mut saved) }.is_ok();
        // SAFETY: plain call.
        let moved = unsafe { SetCursorPos(x, y) };
        let input = [mouse(MOUSEEVENTF_LEFTDOWN), mouse(MOUSEEVENTF_LEFTUP)];
        // SAFETY: two well-formed mouse inputs at the cursor.
        let (sent, err) = traced(|| unsafe { SendInput(&input, size_of::<INPUT>() as i32) });
        thread::sleep(Duration::from_millis(30));
        let back = if saved_ok {
            // SAFETY: plain call.
            unsafe { SetCursorPos(saved.x, saved.y) }
                .map_or_else(|e| error_text(&e), |()| "ok".to_owned())
        } else {
            "cursor position not read".to_owned()
        };
        self.push(
            json!({ "api": "click", "t_ms": at, "point": [x, y],
                    "set_cursor": moved.map_or_else(|e| error_text(&e), |()| "ok".to_owned()),
                    "send_input": sent, "last_error": err, "cursor_back": back }),
            format!("CLICK={sent}/{err}"),
        );
        sent == 2
    }

    /// Whether the window in front is still `front` (the helper's `still`); records a stop if not.
    fn still(&mut self, front: usize, before: &str) -> bool {
        let now = foreground();
        if now == front {
            return true;
        }
        let at = ms_since(self.t0);
        self.push(
            json!({ "api": "still", "t_ms": at,
                    "stopped": format!("another window has the front now ({}, was {}): stopped before {before}", hex(now), hex(front)) }),
            "STOP".to_owned(),
        );
        false
    }

    /// The game helper's ladder; `stage` adds the click and does not stop on a changed front.
    fn ladder(&mut self, stage: bool) -> Option<&'static str> {
        let front = foreground();
        self.sfw();
        if self.wait_front(RUNG_WAIT) {
            return Some("sfw");
        }
        if !stage && !self.still(front, "the key 0xE8") {
            return None;
        }
        if self.key_e8() {
            self.sfw();
            if self.wait_front(RUNG_WAIT) {
                return Some("key_e8_sfw");
            }
        }
        if !stage && !self.still(front, "UI Automation") {
            return None;
        }
        if self.uia_focus() == Some(true) && self.wait_front(UIA_WAIT) {
            return Some("uia_setfocus");
        }
        if stage && self.allow_click && self.click() && self.wait_front(CLICK_WAIT) {
            return Some("click");
        }
        None
    }
}

fn mouse(flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: HELPER_INPUT_TAG,
            },
        },
    }
}

/// One scheduled read of the foreground during an attempt.
#[derive(Clone, Debug)]
struct Sample {
    /// Scheduled, ms after the method's first call.
    at_ms: u64,
    /// Actual, ms after the method's first call.
    from_method_ms: f64,
    fg: usize,
    fg_pid: u32,
    iconic: bool,
    visible: bool,
    top_at_centre: Option<usize>,
}

#[derive(Debug, Default)]
struct Sampled {
    samples: Vec<Sample>,
    /// Every change of the foreground window: (ms since the sampler's start, hwnd, pid).
    changes: Vec<(f64, usize, u32)>,
    /// ms since the sampler's start.
    first_fg_ms: Option<f64>,
    first_pid_fg_ms: Option<f64>,
    /// The method had not started when the sampler gave up.
    gave_up: bool,
}

/// Poll the foreground every 2 ms from `t0` (before the restore) until the last scheduled read
/// after the method's start, which the test thread stores in `method_start_us` (µs since `t0`).
fn sample(
    target: usize,
    pid: u32,
    t0: Instant,
    at: &[u64],
    method_start_us: &AtomicU64,
) -> Sampled {
    let mut out = Sampled::default();
    let mut last = usize::MAX;
    let mut next = 0usize;
    while next < at.len() {
        let t = ms_since(t0);
        if t > SAMPLER_LIMIT_MS {
            out.gave_up = true;
            break;
        }
        let fg = foreground();
        let fg_pid = if fg == 0 { 0 } else { window_pid(fg) };
        if fg != last {
            out.changes.push((t, fg, fg_pid));
            last = fg;
        }
        if fg == target && out.first_fg_ms.is_none() {
            out.first_fg_ms = Some(t);
        }
        if fg != 0 && fg_pid == pid && out.first_pid_fg_ms.is_none() {
            out.first_pid_fg_ms = Some(t);
        }
        let start = method_start_us.load(Ordering::SeqCst);
        if start != NOT_STARTED {
            let start_ms = start as f64 / 1000.0;
            if t >= start_ms + at[next] as f64 {
                out.samples.push(Sample {
                    at_ms: at[next],
                    from_method_ms: round1(t - start_ms),
                    fg,
                    fg_pid,
                    iconic: iconic(target),
                    visible: visible(target),
                    top_at_centre: top_at_centre(target),
                });
                next += 1;
                continue;
            }
        }
        thread::sleep(SAMPLE_POLL);
    }
    out
}

/// Who brought the target to the front, by when it first was there.
fn attribution(first_fg_ms: Option<f64>, method_start_ms: f64, restored: bool) -> &'static str {
    match first_fg_ms {
        None => "-",
        Some(t) if t < method_start_ms && restored => "restore",
        Some(t) if t < method_start_ms => "already",
        Some(_) => "method",
    }
}

/// One attempt, written to `out`; the process then exits.
fn run_actor(job: ActorJob, out: &Path) -> Result<()> {
    if !(METHODS.contains(&job.method.as_str()) || job.method == STAGE) {
        return Err(anyhow!("unknown method {:?}", job.method));
    }
    let limit = Duration::from_millis(job.timeout_ms);
    thread::Builder::new()
        .name("bf-actor-watchdog".to_owned())
        .spawn(move || {
            thread::sleep(limit);
            eprintln!(
                "actor: still running after {} ms: exiting (code 4)",
                limit.as_millis()
            );
            std::process::exit(4);
        })
        .context("starting the actor's watchdog")?;
    let mut notes = Vec::new();
    let dpi = make_dpi_aware("actor", &mut notes);
    let epoch = now_filetime();
    let target = job.hwnd;
    let pid = window_pid(target);
    println!(
        "actor: method {} on {} (pid {pid}), restore {}",
        job.method,
        hex(target),
        job.restore
    );
    let input_age = last_input_age_ms();
    let before = json!({
        "foreground": win_facts(foreground(), epoch),
        "target_alive": window_alive(target),
        "target_iconic": iconic(target),
        "target_visible": visible(target),
        "target_rect": window_rect(target),
        "top_at_target_centre": top_at_centre(target).map(hex),
        "last_input_age_ms": input_age,
    });
    // COM and UI Automation only for the methods that use it; started before the method, as the
    // helper starts it before its ladder.
    let needs_uia = matches!(job.method.as_str(), "uia_setfocus" | "ladder" | STAGE);
    let mut com_note = Value::Null;
    let mut _com = None;
    let mut automation = None;
    if needs_uia {
        // SAFETY: plain call on this thread; paired by ComGuard.
        match unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok() {
            Ok(()) => {
                _com = Some(ComGuard);
                match uia_client() {
                    Ok(a) => {
                        automation = Some(a);
                        com_note = json!("COM multithreaded, UI Automation started");
                    }
                    Err(e) => {
                        println!("actor: UI Automation unavailable: {e}");
                        com_note = json!({ "uia_error": e });
                    }
                }
            }
            Err(e) => {
                println!("actor: CoInitializeEx failed: {}", error_text(&e));
                com_note = json!({ "com_error": error_text(&e) });
            }
        }
    }
    // The sampler starts before the restore, so a restore that brings the target forward is seen
    // as such.
    let t0 = Instant::now();
    let method_start = Arc::new(AtomicU64::new(NOT_STARTED));
    let at = job.sample_ms.clone();
    let start_flag = Arc::clone(&method_start);
    let sampler = thread::Builder::new()
        .name("bf-actor-sampler".to_owned())
        .spawn(move || sample(target, pid, t0, &at, &start_flag))
        .context("starting the sampler")?;
    let was_iconic = iconic(target);
    let mut restored = false;
    let restore = if was_iconic {
        if job.restore {
            let call_ms = ms_since(t0);
            // SAFETY: asks the target's thread to restore its window; no input is synthesized.
            let (was, err) = traced(|| unsafe { ShowWindowAsync(hwnd_of(target), SW_RESTORE) });
            restored = true;
            thread::sleep(Duration::from_millis(job.restore_wait_ms));
            let end_ms = ms_since(t0);
            let fg = foreground();
            json!({
                "ShowWindowAsync(SW_RESTORE)": was.as_bool(), "last_error": err,
                "call_ms": call_ms,
                "wait_ms": job.restore_wait_ms,
                "end_ms": end_ms,
                "iconic_after": iconic(target),
                "target_in_front_after_restore": fg == target,
                "foreground_after_restore": hex(fg),
            })
        } else {
            json!("minimised; not restored (the attempt without restore)")
        }
    } else {
        Value::Null
    };
    let in_front_before_method = foreground() == target;
    let method_start_ms = ms_since(t0);
    method_start.store(
        (t0.elapsed().as_micros() as u64).min(NOT_STARTED - 1),
        Ordering::SeqCst,
    );
    let mut ctx = Ctx {
        hwnd: target,
        pid,
        t0,
        uia: automation.as_ref(),
        allow_click: job.allow_click,
        key_sent: false,
        calls: Vec::new(),
        short: Vec::new(),
    };
    let rung = match job.method.as_str() {
        "sfw" => {
            ctx.sfw();
            None
        }
        "key_e8_sfw" => {
            ctx.key_e8();
            ctx.sfw();
            None
        }
        "uia_setfocus" => {
            ctx.uia_focus();
            None
        }
        "mouse_nop_sfw" => {
            ctx.mouse_nop();
            ctx.sfw();
            None
        }
        "ladder" => Some(ctx.ladder(false)),
        _ => Some(ctx.ladder(true)),
    };
    // The stager's uniform input: the key once, if the ladder did not press it.
    if job.method == STAGE && job.inject_after && !ctx.key_sent {
        ctx.key_e8();
    }
    let method_end_ms = ms_since(t0);
    let (calls, short) = (std::mem::take(&mut ctx.calls), ctx.short.join(" "));
    drop(ctx);
    // The sampler ends by itself after the last scheduled read (or 60 s); the watchdog bounds it
    // all.
    let sampled = sampler
        .join()
        .map_err(|_| anyhow!("the sampler thread panicked"))?;
    drop(automation);
    drop(_com);
    let mut facts_cache: HashMap<usize, Value> = HashMap::new();
    let mut facts = |hwnd: usize| {
        facts_cache
            .entry(hwnd)
            .or_insert_with(|| win_facts(hwnd, epoch))
            .clone()
    };
    let samples: Vec<Value> = sampled
        .samples
        .iter()
        .map(|s| {
            json!({
                "at_ms": s.at_ms, "from_method_ms": s.from_method_ms,
                "foreground": facts(s.fg),
                "target_is_fg": s.fg == target,
                "target_pid_is_fg": s.fg != 0 && s.fg_pid == pid,
                "target_iconic": s.iconic, "target_visible": s.visible,
                "top_at_target_centre": s.top_at_centre.map(hex),
                "target_on_top_at_centre": s.top_at_centre == Some(target),
            })
        })
        .collect();
    let changes: Vec<Value> = sampled
        .changes
        .iter()
        .map(|(t, h, p)| json!({ "t_ms": t, "hwnd": hex(*h), "pid": p }))
        .collect();
    let fg_at: Map<String, Value> = sampled
        .samples
        .iter()
        .map(|s| (s.at_ms.to_string(), json!(s.fg == target)))
        .collect();
    let last = sampled.samples.last();
    let from_method = sampled.first_fg_ms.map(|t| round1(t - method_start_ms));
    let from_restore = if restored { sampled.first_fg_ms } else { None };
    let verdict = json!({
        "target_fg_at": fg_at,
        "first_fg_from_method_ms": from_method,
        "first_fg_from_restore_ms": from_restore,
        "first_pid_fg_from_method_ms": sampled.first_pid_fg_ms.map(|t| round1(t - method_start_ms)),
        "by": attribution(sampled.first_fg_ms, method_start_ms, restored),
        "in_front_before_method": in_front_before_method,
        "restored": restored,
        "input_age_ms": input_age,
        "on_top_at_end": last.map(|s| s.top_at_centre == Some(target)),
        "iconic_at_end": last.map(|s| s.iconic),
        "rung": rung.map(|r| json!(r.unwrap_or("none"))),
        "calls": short,
    });
    let record = json!({
        "role": "actor",
        "method": job.method,
        "restore_asked": job.restore,
        "target": hex(target),
        "target_pid": pid,
        "target_process": process_facts(pid, epoch),
        "target_window": win_facts(target, epoch),
        "actor_process": own_process(),
        "dpi": dpi,
        "com": com_note,
        "foreground_lock_timeout_ms": spi_u32(SPI_GETFOREGROUNDLOCKTIMEOUT),
        "before": before,
        "timeline_ms": {
            "note": "ms since the sampler started (right before the restore, or the method)",
            "method_start": method_start_ms,
            "method_end": method_end_ms,
            "first_fg": sampled.first_fg_ms,
            "sampler_gave_up": sampled.gave_up,
        },
        "restore": restore,
        "calls": calls,
        "samples": samples,
        "foreground_changes": changes,
        "verdict": verdict,
        "last_input_age_ms_after": last_input_age_ms(),
        "notes": notes,
    });
    write_atomic(out, &record)?;
    println!("actor: done: {}", record["verdict"]);
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// The orchestrator

/// A window in a scene.
#[derive(Clone, Debug)]
struct Win {
    hwnd: usize,
    pid: u32,
    kind: String,
}

/// A helper process the orchestrator started.
struct Kid {
    name: String,
    child: Child,
    stdin: Option<ChildStdin>,
    log: PathBuf,
}

impl Kid {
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
    fn stop(&mut self, graceful: Duration) -> Value {
        drop(self.stdin.take());
        match self.wait_exit(graceful) {
            Ok(Some(status)) => json!({ "exited": status.code() }),
            Ok(None) | Err(_) => {
                println!(
                    "{WHO}: {} did not exit within {} ms: killing it",
                    self.name,
                    graceful.as_millis()
                );
                let kill = self.child.kill().map_err(|e| e.to_string());
                let after = self.wait_exit(KILL_WAIT);
                json!({ "killed": kill.is_ok(), "kill_error": kill.err(),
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

impl Drop for Kid {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            println!("{WHO}: {} still runs at drop: killing it", self.name);
            if let Err(e) = self.child.kill() {
                println!("{WHO}: killing {} failed: {e}", self.name);
            }
        }
    }
}

/// What the watchdog needs to clean up without the test thread.
#[derive(Default)]
struct Shared {
    abort: AtomicBool,
    done: AtomicBool,
    launched_pid: AtomicU32,
    taskmgr_pid: AtomicU32,
    taskmgr_hwnd: AtomicUsize,
    taskmgr_handle: AtomicUsize,
}

/// One scene's frame: which window must be in front, which is the target, and in what state.
#[derive(Clone, Debug)]
struct Scene {
    name: String,
    about: String,
    target: Win,
    front: Win,
    /// Whether the target must be minimised; `None`: left as it is.
    minimized: Option<bool>,
    /// The probe may minimise and restore the target (it created it).
    own_target: bool,
    /// Run `no_restore_methods` once more without the restore.
    extra_no_restore: bool,
    /// The actor may restore the target (false: a window the probe does not own).
    restore_allowed: bool,
    /// Run only `no_restore_methods`, without the restore (a minimised window not the probe's).
    only_no_restore: bool,
    /// Start a fresh Task Manager with this `nShow` before each attempt; it is the target.
    fresh_taskmgr: Option<i32>,
}

impl Scene {
    fn plain(name: &str, about: &str, target: Win, front: Win, minimized: Option<bool>) -> Self {
        Self {
            name: name.to_owned(),
            about: about.to_owned(),
            target,
            front,
            minimized,
            own_target: true,
            extra_no_restore: minimized == Some(true),
            restore_allowed: true,
            only_no_restore: false,
            fresh_taskmgr: None,
        }
    }
}

/// The elevated window the probe started.
struct Taskmgr {
    win: Win,
    handle: Option<Owned>,
}

struct Orch {
    p: Params,
    exe: PathBuf,
    out: PathBuf,
    text: PathBuf,
    dir: PathBuf,
    epoch: u64,
    started: Instant,
    shared: Arc<Shared>,
    header: Map<String, Value>,
    notes: Vec<String>,
    scenes: Vec<Value>,
    attempts: Vec<Value>,
    rows: Vec<String>,
    elevated: Map<String, Value>,
    teardown: Map<String, Value>,
    left_open: Vec<String>,
    seq: u32,
    target_host: Option<(Kid, Win)>,
    cover_host: Option<(Kid, Win)>,
    taskmgr: Option<Taskmgr>,
    /// The elevation checks' verdict, once taken: `Err` is why the elevated scenes are skipped.
    taskmgr_gate: Option<std::result::Result<(), String>>,
    /// How many Task Managers the probe started.
    taskmgr_starts: u32,
    launched: Option<(Child, Win)>,
}

fn orchestrate() -> Result<()> {
    println!(
        "{WHO}: THIS PROBE MOVES THE FOCUS AND THE Z-ORDER OF WINDOWS FOR THREE TO FIVE MINUTES, \
         clicks on its own windows, presses the unassigned key 0xE8 and may start Task Manager \
         several times; it closes everything it started."
    );
    let out = output_path("bring-forward")?;
    let text = out.with_extension("txt");
    let stem = out.file_stem().map_or_else(
        || "bring-forward".to_owned(),
        |s| s.to_string_lossy().into_owned(),
    );
    let dir = out.with_file_name(format!("{stem}-files"));
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let mut notes = Vec::new();
    let (p, source) = load_params(&mut notes);
    let exe = std::env::current_exe().context("this test exe's path")?;
    let shared = Arc::new(Shared::default());
    let mut o = Orch {
        p,
        exe,
        out,
        text,
        dir,
        epoch: now_filetime(),
        started: Instant::now(),
        shared,
        header: Map::new(),
        notes,
        scenes: Vec::new(),
        attempts: Vec::new(),
        rows: Vec::new(),
        elevated: Map::new(),
        teardown: Map::new(),
        left_open: Vec::new(),
        seq: 0,
        target_host: None,
        cover_host: None,
        taskmgr: None,
        taskmgr_gate: None,
        taskmgr_starts: 0,
        launched: None,
    };
    o.header.insert("params_source".into(), source);
    o.note(format!(
        "output {}; summary {}; helper files {}",
        o.out.display(),
        o.text.display(),
        o.dir.display()
    ));
    o.start_watchdog()?;
    o.facts_at_start();
    let run = std::panic::catch_unwind(AssertUnwindSafe(|| o.run_matrix()));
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
                    "params file {} is invalid ({e}): using the defaults",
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
                json!({ "file": path.display().to_string(), "error": e.to_string(), "used": "defaults" }),
            )
        }
    }
}

impl Orch {
    fn note(&mut self, line: String) {
        println!("{WHO}: {line}");
        self.notes.push(line);
    }

    fn aborted(&self) -> bool {
        self.shared.abort.load(Ordering::SeqCst)
    }

    fn start_watchdog(&mut self) -> Result<()> {
        let shared = Arc::clone(&self.shared);
        let deadline = Duration::from_secs(self.p.overall_timeout_s);
        let text = self.text.clone();
        thread::Builder::new()
            .name("bf-watchdog".to_owned())
            .spawn(move || watchdog(&shared, deadline, &text))
            .context("starting the watchdog")?;
        Ok(())
    }

    fn facts_at_start(&mut self) {
        let mut notes = Vec::new();
        let dpi = make_dpi_aware(WHO, &mut notes);
        for n in notes {
            self.notes.push(n);
        }
        let me = own_process();
        if me.get("integrity").and_then(Value::as_str) != Some("medium") {
            self.note(format!(
                "WARNING: this process is not medium integrity ({}): the actors inherit it, so the \
                 results do not stand for the agent",
                me.get("integrity").and_then(Value::as_str).unwrap_or("unknown")
            ));
        }
        // SAFETY: plain call.
        let console = unsafe { GetConsoleWindow() }.0 as usize;
        let fg = foreground();
        let start_fg = win_facts(fg, self.epoch);
        if fg != 0 && fg == console {
            self.note("this probe's own console window is in front at the start".to_owned());
        }
        self.note(format!("in front at the start: {}", win_short(&start_fg)));
        let lock = spi_u32(SPI_GETFOREGROUNDLOCKTIMEOUT);
        let flash = spi_u32(SPI_GETFOREGROUNDFLASHCOUNT);
        self.note(format!(
            "ForegroundLockTimeout {lock} ms, ForegroundFlashCount {flash}; last input {:?} ms ago",
            last_input_age_ms()
        ));
        self.header.insert("probe".into(), json!("bring_forward"));
        self.header.insert("started".into(), json!(local_time()));
        self.header.insert(
            "deviations_from_production".into(),
            json!(deviations(&self.p)),
        );
        self.header
            .insert("reading_notes".into(), json!(READING_NOTES));
        self.header.insert("os".into(), os_version());
        self.header.insert("process".into(), me);
        self.header
            .insert("exe".into(), json!(self.exe.display().to_string()));
        self.header.insert("dpi".into(), dpi);
        self.header
            .insert("console_window".into(), json!(hex(console)));
        self.header.insert("start_foreground".into(), start_fg);
        self.header.insert("start_foreground_raw".into(), json!(fg));
        self.header
            .insert("foreground_lock_timeout_ms".into(), lock);
        self.header.insert("foreground_flash_count".into(), flash);
        self.header.insert(
            "last_input_age_ms_at_start".into(),
            json!(last_input_age_ms()),
        );
        self.header.insert(
            "params".into(),
            serde_json::to_value(&self.p).unwrap_or(Value::Null),
        );
    }

    // --- helper processes

    fn spawn_role(&self, role: &str, name: &str, job: &Value, with_stdin: bool) -> Result<Kid> {
        let job_path = self.dir.join(format!("{name}-job.json"));
        let out_path = self.dir.join(format!("{name}-out.json"));
        let log = self.dir.join(format!("{name}.log"));
        write_json(&job_path, job)?;
        let file = File::create(&log).with_context(|| format!("creating {}", log.display()))?;
        let err = file.try_clone().context("cloning the log handle")?;
        let mut cmd = Command::new(&self.exe);
        cmd.args([
            TEST_PATH,
            "--exact",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(ROLE_ENV, role)
        .env(JOB_ENV, &job_path)
        .env(OUT_ENV, &out_path)
        .env_remove("AFK_PROBE_OUT")
        .env_remove(PARAMS_ENV)
        .creation_flags(CREATE_NO_WINDOW)
        .stdout(Stdio::from(file))
        .stderr(Stdio::from(err))
        .stdin(if with_stdin {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        let mut child = cmd
            .spawn()
            .with_context(|| format!("starting the {role} {name}"))?;
        let stdin = child.stdin.take();
        Ok(Kid {
            name: name.to_owned(),
            child,
            stdin,
            log,
        })
    }

    fn start_host(&mut self, name: &str, spec: &WindowSpec, work: Rect) -> Result<(Kid, Win)> {
        let job = HostJob {
            title: spec.title.clone(),
            x: work[0] + spec.x,
            y: work[1] + spec.y,
            w: spec.w,
            h: spec.h,
            minimized: false,
            max_s: self.p.overall_timeout_s + 120,
        };
        let mut kid = self.spawn_role("host", name, &serde_json::to_value(&job)?, true)?;
        let out = self.dir.join(format!("{name}-out.json"));
        let t0 = Instant::now();
        loop {
            if out.exists() {
                let ready = read_json(&out)?;
                let hwnd = ready
                    .get("hwnd_raw")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| anyhow!("{name}: no hwnd in {}", out.display()))?
                    as usize;
                let pid = kid.child.id();
                self.note(format!(
                    "{name}: window {} pid {pid}, ready after {:.0} ms",
                    hex(hwnd),
                    ms_since(t0)
                ));
                return Ok((
                    kid,
                    Win {
                        hwnd,
                        pid,
                        kind: name.to_owned(),
                    },
                ));
            }
            if let Ok(Some(status)) = kid.child.try_wait() {
                return Err(anyhow!(
                    "{name} exited ({status}) before its window was ready; log: {}",
                    kid.log_tail()
                ));
            }
            if t0.elapsed() >= HOST_READY {
                let stopped = kid.stop(HOST_STOP);
                return Err(anyhow!(
                    "{name}: no window within {} s ({stopped}); log: {}",
                    HOST_READY.as_secs(),
                    kid.log_tail()
                ));
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// Run one actor (or stager) to its end: its record, or why there is none.
    fn run_actor_child(&mut self, name: &str, job: &ActorJob) -> std::result::Result<Value, Value> {
        let value = serde_json::to_value(job).map_err(|e| json!({ "error": e.to_string() }))?;
        let mut kid = self
            .spawn_role("actor", name, &value, false)
            .map_err(|e| json!({ "error": format!("{e:#}") }))?;
        let limit = Duration::from_millis(job.timeout_ms) + Duration::from_secs(5);
        let status = kid.wait_exit(limit);
        let out = self.dir.join(format!("{name}-out.json"));
        match status {
            Ok(Some(status)) if out.exists() => read_json(&out).map_err(|e| {
                json!({ "error": format!("{e:#}"), "exit": status.code(), "log": kid.log_tail() })
            }),
            Ok(Some(status)) => Err(json!({
                "error": "the actor exited without a result",
                "exit": status.code(), "log": kid.log_tail(),
            })),
            Ok(None) => {
                let stopped = kid.stop(Duration::ZERO);
                Err(json!({
                    "error": format!("no exit within {} ms", limit.as_millis()),
                    "stopped": stopped, "log": kid.log_tail(),
                }))
            }
            Err(e) => {
                let stopped = kid.stop(Duration::ZERO);
                Err(json!({ "error": e, "stopped": stopped, "log": kid.log_tail() }))
            }
        }
    }

    /// The stager on `front`: the ladder, the click for the probe's own windows, and the uniform
    /// key when `inject`.
    fn stage(&mut self, name: &str, front: usize, inject: bool) -> Value {
        let allow_click = self.p.stage_click
            && [&self.target_host, &self.cover_host]
                .iter()
                .any(|h| h.as_ref().is_some_and(|(_, w)| w.hwnd == front));
        let job = ActorJob {
            method: STAGE.to_owned(),
            hwnd: front,
            restore: true,
            restore_wait_ms: self.p.restore_wait_ms,
            sample_ms: vec![300],
            allow_click,
            inject_after: inject,
            timeout_ms: self.p.actor_timeout_ms,
        };
        match self.run_actor_child(name, &job) {
            Ok(v) => json!({ "rung": v["verdict"]["rung"], "calls": v["verdict"]["calls"],
                             "in_front_from_method_ms": v["verdict"]["first_fg_from_method_ms"] }),
            Err(e) => json!({ "failed": e }),
        }
    }

    // --- the matrix

    fn run_matrix(&mut self) -> Result<()> {
        let work = primary_work_area();
        self.header.insert("primary_work_area".into(), json!(work));
        let target_spec = self.p.target.clone();
        let cover_spec = self.p.cover.clone();
        let target = self.start_host("host-target", &target_spec, work)?;
        self.target_host = Some(target);
        let cover = self.start_host("host-cover", &cover_spec, work)?;
        self.cover_host = Some(cover);
        self.save();
        for scene in scene_order(&self.p.scenes) {
            if self.aborted() {
                self.note(format!(
                    "overall timeout ({} s): scene {scene} and the rest not run",
                    self.p.overall_timeout_s
                ));
                break;
            }
            let t0 = Instant::now();
            match scene {
                "A" | "B" => self.scene_host(scene, work),
                "C" => self.scene_c(false),
                "Cmin" => self.scene_c(true),
                "E" => self.scene_e(),
                "F" => self.scene_f(),
                "D" => self.scene_d(),
                _ => {}
            }
            self.note(format!("scene {scene} took {:.1} s", ms_since(t0) / 1000.0));
            self.save();
        }
        Ok(())
    }

    fn hosts(&self) -> Option<(Win, Win)> {
        Some((
            self.target_host.as_ref()?.1.clone(),
            self.cover_host.as_ref()?.1.clone(),
        ))
    }

    fn scene_skipped(&mut self, name: &str, reason: String) {
        self.note(format!("scene {name} skipped: {reason}"));
        self.scenes
            .push(json!({ "scene": name, "skipped": reason }));
        self.rows.push(format!("{name:<3} skipped: {reason}"));
    }

    fn scene_host(&mut self, name: &str, work: Rect) {
        let Some((target, cover)) = self.hosts() else {
            return self.scene_skipped(name, "the host windows are not running".to_owned());
        };
        let spec = self.p.target.clone();
        let mut setup = Map::new();
        setup.insert(
            "show_target".into(),
            json!(self.show_own(target.hwnd, false)),
        );
        setup.insert("show_cover".into(), json!(self.show_own(cover.hwnd, false)));
        setup.insert(
            "place_target".into(),
            json!(place(
                target.hwnd,
                [
                    work[0] + spec.x,
                    work[1] + spec.y,
                    work[0] + spec.x + spec.w,
                    work[1] + spec.y + spec.h
                ]
            )),
        );
        thread::sleep(Duration::from_millis(100));
        setup.insert(
            "place_cover".into(),
            json!(cover_over(cover.hwnd, target.hwnd)),
        );
        let minimized = name == "B";
        let about = if minimized {
            "the plain target minimised, the plain cover in front"
        } else {
            "the plain target behind the plain cover, the cover in front"
        };
        self.scenes
            .push(json!({ "scene": name, "about": about, "setup": setup }));
        self.run_scene(&Scene::plain(name, about, target, cover, Some(minimized)));
    }

    /// Scene C (Task Manager started normally) or Cmin (started minimised): a fresh Task Manager for
    /// every attempt.
    fn scene_c(&mut self, minimised: bool) {
        let name = if minimised { "Cmin" } else { "C" };
        if minimised && !self.p.scenes.iter().any(|s| s == "Cmin") {
            let failed = self
                .attempts
                .iter()
                .filter(|a| a["scene"] == "C" && a["status"] == "scene_failed")
                .count();
            let ran = self.attempts.iter().filter(|a| a["scene"] == "C").count();
            if ran > 0 && failed == 0 {
                self.note(format!(
                    "scene Cmin not needed: all {ran} attempts of C had their scene set"
                ));
                return;
            }
            if ran == 0 {
                return self.scene_skipped(name, "scene C did not run".to_owned());
            }
            self.note(format!(
                "scene Cmin runs: {failed} of {ran} attempts of C could not set their scene"
            ));
        }
        let Some((target, cover)) = self.hosts() else {
            return self.scene_skipped(name, "the host windows are not running".to_owned());
        };
        if let Err(why) = self.taskmgr_allowed() {
            return self.scene_skipped(name, why);
        }
        let mut setup = Map::new();
        setup.insert(
            "minimise_plain_target".into(),
            json!(self.show_own(target.hwnd, true)),
        );
        setup.insert("show_cover".into(), json!(self.show_own(cover.hwnd, false)));
        let about = if minimised {
            "the elevated window (a fresh Task Manager per attempt, started minimised) behind the \
             plain cover, the cover in front"
        } else {
            "the elevated window (a fresh Task Manager per attempt) behind the plain cover, the \
             cover in front"
        };
        self.scenes
            .push(json!({ "scene": name, "about": about, "setup": setup }));
        let placeholder = Win {
            hwnd: 0,
            pid: 0,
            kind: "taskmgr".to_owned(),
        };
        let nshow = if minimised {
            SW_SHOWMINNOACTIVE.0
        } else {
            SW_SHOWNORMAL.0
        };
        self.run_scene(&Scene {
            name: name.to_owned(),
            about: about.to_owned(),
            target: placeholder,
            front: cover,
            minimized: Some(minimised),
            own_target: false,
            extra_no_restore: minimised,
            restore_allowed: true,
            only_no_restore: false,
            fresh_taskmgr: Some(nshow),
        });
    }

    fn scene_d(&mut self) {
        let Some((target, cover)) = self.hosts() else {
            return self.scene_skipped("D", "the host windows are not running".to_owned());
        };
        if let Err(why) = self.taskmgr_allowed() {
            return self.scene_skipped("D", why);
        }
        let mut setup = Map::new();
        if self.taskmgr.is_some() {
            let closed = self.close_taskmgr();
            setup.insert("closed_previous".into(), closed);
        }
        let tm = match self.start_taskmgr_window(SW_SHOWNORMAL.0) {
            Ok(w) => w,
            Err(why) => return self.scene_skipped("D", why),
        };
        setup.insert(
            "show_target".into(),
            json!(self.show_own(target.hwnd, false)),
        );
        // The target's centre inside Task Manager's frame, so "on top at its centre" means
        // something.
        if let Some(r) = window_facts(tm.hwnd).bounds() {
            let (cx, cy) = centre(r);
            let (w, h) = (self.p.target.w, self.p.target.h);
            setup.insert(
                "place_target".into(),
                json!(place(
                    target.hwnd,
                    [cx - w / 2, cy - h / 2, cx - w / 2 + w, cy - h / 2 + h]
                )),
            );
        }
        setup.insert(
            "minimise_cover".into(),
            json!(self.show_own(cover.hwnd, true)),
        );
        let about = "the plain target while the elevated window (Task Manager) is in front";
        self.scenes
            .push(json!({ "scene": "D", "about": about, "setup": setup }));
        self.run_scene(&Scene::plain("D", about, target, tm, Some(false)));
    }

    fn scene_e(&mut self) {
        let Some(spec) = self.p.external.clone() else {
            return self.scene_skipped("E", "params name no external window".to_owned());
        };
        let Some((target, cover)) = self.hosts() else {
            return self.scene_skipped("E", "the host windows are not running".to_owned());
        };
        let ours = [target.pid, cover.pid];
        let Some(ext) = find_external(&spec, &ours) else {
            return self.scene_skipped(
                "E",
                format!(
                    "no visible top-level window matches exe {:?} title {:?}",
                    spec.exe, spec.title
                ),
            );
        };
        let ext_minimised = iconic(ext.hwnd);
        let mut setup = Map::new();
        setup.insert("external".into(), win_facts(ext.hwnd, self.epoch));
        if ext_minimised {
            self.note(
                "E: external target is minimised: not restored; only no_restore_methods run"
                    .to_owned(),
            );
            setup.insert(
                "external_minimised".into(),
                json!("external target is minimised: not restored"),
            );
        }
        setup.insert(
            "minimise_plain_target".into(),
            json!(self.show_own(target.hwnd, true)),
        );
        setup.insert("show_cover".into(), json!(self.show_own(cover.hwnd, false)));
        setup.insert(
            "place_cover".into(),
            json!(cover_over(cover.hwnd, ext.hwnd)),
        );
        let about = "an existing window (params external), the plain cover in front; the probe \
                     never restores, minimises or moves it: every attempt runs without the restore";
        self.scenes
            .push(json!({ "scene": "E", "about": about, "setup": setup }));
        self.run_scene(&Scene {
            name: "E".to_owned(),
            about: about.to_owned(),
            target: ext,
            front: cover,
            minimized: None,
            own_target: false,
            extra_no_restore: false,
            restore_allowed: false,
            only_no_restore: ext_minimised,
            fresh_taskmgr: None,
        });
    }

    /// A launched program that exited by itself may have handed over to another process.
    fn launched_closed(&mut self, closed: Value, pid: u32) {
        if closed.get("running_after").and_then(Value::as_bool) == Some(true) {
            self.left_open.push(format!("launched program pid {pid}"));
        }
        if closed.get("exited_by_itself").and_then(Value::as_bool) == Some(true) {
            self.left_open.push(format!(
                "launched program pid {pid} exited by itself (a launcher?): a process it handed \
                 over to, if any, was not closed"
            ));
        }
        self.shared.launched_pid.store(0, Ordering::SeqCst);
        self.teardown.insert("launched".into(), closed);
    }

    fn scene_f(&mut self) {
        let Some(spec) = self.p.launch.clone() else {
            return self.scene_skipped("F", "params name no program to launch".to_owned());
        };
        let Some((target, cover)) = self.hosts() else {
            return self.scene_skipped("F", "the host windows are not running".to_owned());
        };
        let mut setup = Map::new();
        let started = Command::new(&spec.exe)
            .args(&spec.args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        let mut child = match started {
            Ok(c) => c,
            Err(e) => {
                return self.scene_skipped("F", format!("starting {:?} failed: {e}", spec.exe));
            }
        };
        let pid = child.id();
        self.shared.launched_pid.store(pid, Ordering::SeqCst);
        self.note(format!(
            "F: started {:?} {:?}, pid {pid}",
            spec.exe, spec.args
        ));
        let t0 = Instant::now();
        let limit = Duration::from_millis(spec.window_timeout_ms);
        let found = loop {
            if let Some(w) = main_window_of(pid) {
                break Some(w);
            }
            if let Ok(Some(status)) = child.try_wait() {
                self.note(format!(
                    "F: the program exited ({status}) before showing a window (a launcher that \
                     hands over to another process is not followed)"
                ));
                break None;
            }
            if t0.elapsed() >= limit || self.aborted() {
                break None;
            }
            thread::sleep(Duration::from_millis(100));
        };
        let Some(hwnd) = found else {
            let closed = close_launched(&mut child, Duration::ZERO);
            self.launched_closed(closed, pid);
            return self.scene_skipped(
                "F",
                format!(
                    "no main window of pid {pid} within {} ms",
                    spec.window_timeout_ms
                ),
            );
        };
        let win = Win {
            hwnd,
            pid,
            kind: "launched".to_owned(),
        };
        self.note(format!(
            "F: main window {} after {:.0} ms",
            hex(hwnd),
            ms_since(t0)
        ));
        setup.insert("launched".into(), win_facts(hwnd, self.epoch));
        setup.insert(
            "minimise_plain_target".into(),
            json!(self.show_own(target.hwnd, true)),
        );
        setup.insert("show_cover".into(), json!(self.show_own(cover.hwnd, false)));
        setup.insert("place_cover".into(), json!(cover_over(cover.hwnd, hwnd)));
        self.launched = Some((child, win.clone()));
        for (name, minimized) in [("FA", false), ("FB", true)] {
            if self.aborted() {
                break;
            }
            let about = if minimized {
                "the launched program's window minimised, the plain cover in front"
            } else {
                "the launched program's window behind the plain cover, the cover in front"
            };
            self.scenes
                .push(json!({ "scene": name, "about": about, "setup": setup }));
            self.run_scene(&Scene::plain(
                name,
                about,
                win.clone(),
                cover.clone(),
                Some(minimized),
            ));
        }
        if let Some((mut child, _)) = self.launched.take() {
            let closed = close_launched(&mut child, Duration::from_millis(spec.close_grace_ms));
            self.note(format!("F: closing the launched program: {closed}"));
            self.launched_closed(closed, pid);
        }
    }

    fn run_scene(&mut self, scene: &Scene) {
        self.note(format!(
            "scene {}: {} (target {} {}, in front {} {})",
            scene.name,
            scene.about,
            scene.target.kind,
            hex(scene.target.hwnd),
            scene.front.kind,
            hex(scene.front.hwnd)
        ));
        if scene.only_no_restore {
            let methods = self.p.no_restore_methods.clone();
            for method in &methods {
                self.attempt(scene, method, false);
            }
            return;
        }
        let methods = self.p.methods.clone();
        for method in &methods {
            self.attempt(scene, method, scene.restore_allowed);
        }
        if scene.extra_no_restore && scene.restore_allowed {
            let extra = self.p.no_restore_methods.clone();
            for method in &extra {
                self.attempt(scene, method, false);
            }
        }
    }

    /// Minimise (`true`) or show without activating (`false`) one of the probe's own windows, and
    /// wait for it.
    fn show_own(&mut self, hwnd: usize, minimise: bool) -> Value {
        if iconic(hwnd) == minimise {
            return json!("already");
        }
        let cmd = if minimise {
            SW_MINIMIZE
        } else {
            SW_SHOWNOACTIVATE
        };
        // SAFETY: a window this probe created (or the program it started); no input synthesized.
        let (posted, err) = traced(|| unsafe { ShowWindowAsync(hwnd_of(hwnd), cmd) });
        let t0 = Instant::now();
        while iconic(hwnd) != minimise && t0.elapsed() < STATE_WAIT {
            thread::sleep(Duration::from_millis(20));
        }
        let ok = iconic(hwnd) == minimise;
        if !ok {
            self.note(format!(
                "window {} did not {} within {} ms (ShowWindowAsync={}, last error {err})",
                hex(hwnd),
                if minimise { "minimise" } else { "restore" },
                STATE_WAIT.as_millis(),
                posted.as_bool()
            ));
        }
        json!({ "posted": posted.as_bool(), "last_error": err, "done": ok, "ms": ms_since(t0) })
    }

    /// Whether the scene stands: the front window in front, the target in its state.
    fn verify(&self, scene: &Scene) -> (bool, Value, String) {
        let fg = foreground();
        let alive = window_alive(scene.target.hwnd);
        let is_iconic = iconic(scene.target.hwnd);
        let top = top_at_centre(scene.target.hwnd);
        let facts = json!({
            "foreground": win_facts(fg, self.epoch),
            "front_expected": hex(scene.front.hwnd),
            "target_alive": alive,
            "target_iconic": is_iconic,
            "top_at_target_centre": top.map(hex),
            "target_covered_at_centre": top.map(|t| t != scene.target.hwnd),
            "last_input_age_ms": last_input_age_ms(),
        });
        let reason = if !alive {
            "the target window is gone".to_owned()
        } else if fg != scene.front.hwnd {
            format!(
                "{} is in front, not the {} {}",
                win_short(&facts["foreground"]),
                scene.front.kind,
                hex(scene.front.hwnd)
            )
        } else if scene.minimized.is_some_and(|m| m != is_iconic) {
            format!(
                "the target is {}minimised",
                if is_iconic { "" } else { "not " }
            )
        } else {
            String::new()
        };
        (reason.is_empty(), facts, reason)
    }

    /// Scenes C and Cmin: close the previous Task Manager, put the cover in front, start a fresh one
    /// and record where it opened. The new window, or why there is none.
    fn fresh_taskmgr(
        &mut self,
        n: u32,
        nshow: i32,
        cover: &Win,
        rec: &mut Map<String, Value>,
    ) -> std::result::Result<Win, String> {
        if self.taskmgr.is_some() {
            let closed = self.close_taskmgr();
            let ok = closed.get("closed").and_then(Value::as_bool) == Some(true);
            rec.insert("closed_previous".into(), closed);
            if !ok {
                return Err("the previous Task Manager did not close".to_owned());
            }
        }
        let staged = self.stage(&format!("a{n:02}-prestage"), cover.hwnd, false);
        let cover_in_front = foreground() == cover.hwnd;
        rec.insert(
            "cover_before_start".into(),
            json!({ "stage": staged, "in_front": cover_in_front }),
        );
        let win = self.start_taskmgr_window(nshow)?;
        thread::sleep(TASKMGR_SETTLE);
        let fg = foreground();
        let opened = json!({
            "nshow": nshow,
            "in_front_after_start": fg == win.hwnd,
            "foreground_after_start": win_facts(fg, self.epoch),
            "cover_was_in_front_at_start": cover_in_front,
            "minimised_after_start": iconic(win.hwnd),
            "top_at_its_centre": top_at_centre(win.hwnd).map(hex),
        });
        self.note(format!(
            "#{n:02}: Task Manager {} opened {} (minimised {})",
            hex(win.hwnd),
            if fg == win.hwnd { "IN FRONT" } else { "behind" },
            iconic(win.hwnd)
        ));
        rec.insert("taskmgr_opened".into(), opened);
        rec.insert("place_cover".into(), cover_over(cover.hwnd, win.hwnd));
        Ok(win)
    }

    fn attempt(&mut self, scene: &Scene, method: &str, restore: bool) {
        self.seq += 1;
        let n = self.seq;
        let mut rec = Map::new();
        rec.insert("n".into(), json!(n));
        rec.insert("scene".into(), json!(scene.name));
        rec.insert("method".into(), json!(method));
        rec.insert("restore".into(), json!(restore));
        rec.insert("t_s".into(), json!(ms_since(self.started) / 1000.0));
        let label = format!(
            "#{n:02} {}/{method}{}",
            scene.name,
            if restore { "" } else { " (no restore)" }
        );
        if self.aborted() {
            rec.insert("status".into(), json!("skipped: overall timeout"));
            self.finish_attempt(rec, scene, method, restore, None, "timeout");
            return;
        }
        println!("\n{WHO}: {label}: setting the scene");
        // 0. Scenes C and Cmin: a fresh Task Manager is this attempt's target.
        let mut scene = scene.clone();
        if let Some(nshow) = scene.fresh_taskmgr {
            let front = scene.front.clone();
            match self.fresh_taskmgr(n, nshow, &front, &mut rec) {
                Ok(win) => scene.target = win,
                Err(why) => {
                    rec.insert("status".into(), json!("scene_failed"));
                    rec.insert("reason".into(), json!(why));
                    self.note(format!("{label}: scene_failed: {why}"));
                    self.finish_attempt(rec, &scene, method, restore, None, "scene_failed");
                    return;
                }
            }
        }
        // 1. The target's state.
        if let Some(m) = scene.minimized {
            if iconic(scene.target.hwnd) != m && scene.own_target {
                rec.insert("target_state".into(), self.show_own(scene.target.hwnd, m));
            }
        }
        // 2. The front window in front, then the uniform key.
        let stage = self.stage(
            &format!("a{n:02}-stage"),
            scene.front.hwnd,
            self.p.stage_inject_always,
        );
        rec.insert("stage".into(), stage);
        // 3. Check, wait quietly, check again.
        let (ok, facts, why) = self.verify(&scene);
        rec.insert("scene_check".into(), facts);
        if !ok {
            rec.insert("status".into(), json!("scene_failed"));
            rec.insert("reason".into(), json!(why));
            self.note(format!("{label}: scene_failed: {why}"));
            self.finish_attempt(rec, &scene, method, restore, None, "scene_failed");
            return;
        }
        let t0 = Instant::now();
        let quiet = Duration::from_millis(self.p.quiet_ms);
        while t0.elapsed() < quiet && !self.aborted() {
            thread::sleep(Duration::from_millis(50));
        }
        let (ok, facts, why) = self.verify(&scene);
        rec.insert("scene_check_after_quiet".into(), facts);
        if !ok {
            rec.insert("status".into(), json!("scene_failed"));
            rec.insert(
                "reason".into(),
                json!(format!("changed during the quiet interval: {why}")),
            );
            self.note(format!(
                "{label}: scene_failed after the quiet interval: {why}"
            ));
            self.finish_attempt(rec, &scene, method, restore, None, "scene_failed");
            return;
        }
        // 4. The attempt. `ladder` waits 0 ms after the restore, as production.
        println!("{WHO}: {label}: actor");
        let job = ActorJob {
            method: method.to_owned(),
            hwnd: scene.target.hwnd,
            restore,
            restore_wait_ms: if method == "ladder" {
                0
            } else {
                self.p.restore_wait_ms
            },
            sample_ms: self.p.sample_ms.clone(),
            allow_click: false,
            inject_after: false,
            timeout_ms: self.p.actor_timeout_ms,
        };
        match self.run_actor_child(&format!("a{n:02}-actor"), &job) {
            Ok(actor) => {
                rec.insert("status".into(), json!("ran"));
                let verdict = actor["verdict"].clone();
                rec.insert("verdict".into(), verdict.clone());
                rec.insert("actor".into(), actor);
                self.finish_attempt(rec, &scene, method, restore, Some(&verdict), "ran");
            }
            Err(e) => {
                rec.insert("status".into(), json!("actor_failed"));
                self.note(format!("{label}: actor_failed: {e}"));
                rec.insert("actor_error".into(), e);
                self.finish_attempt(rec, &scene, method, restore, None, "actor_failed");
            }
        }
    }

    fn finish_attempt(
        &mut self,
        mut rec: Map<String, Value>,
        scene: &Scene,
        method: &str,
        restore: bool,
        verdict: Option<&Value>,
        status: &str,
    ) {
        rec.insert(
            "cover_or_front".into(),
            win_facts(scene.front.hwnd, self.epoch),
        );
        if scene.target.hwnd != 0 {
            rec.insert("target".into(), win_facts(scene.target.hwnd, self.epoch));
        }
        let row = row_text(
            &scene.name,
            method,
            restore,
            &self.p.sample_ms,
            verdict,
            status,
        );
        println!("{WHO}: {row}");
        self.rows.push(row);
        self.attempts.push(Value::Object(rec));
        self.save();
    }

    // --- the elevated window

    /// The elevation checks, taken once: `Err` is why the elevated scenes are skipped.
    fn taskmgr_allowed(&mut self) -> std::result::Result<(), String> {
        if let Some(gate) = &self.taskmgr_gate {
            return gate.clone();
        }
        let checks = elevation_checks();
        let skip = elevation_skip_reason(&checks, self.p.elevated);
        self.elevated.insert("checks".into(), checks);
        let gate = match skip {
            Some(why) => {
                self.note(format!("elevated window: not started: {why}"));
                self.elevated.insert("skipped".into(), json!(why));
                Err(why)
            }
            None => Ok(()),
        };
        self.taskmgr_gate = Some(gate.clone());
        gate
    }

    /// Start a Task Manager (none of the probe's may be open) and wait for its window. Only an
    /// elevated one is returned; any started one is kept for closing.
    fn start_taskmgr_window(&mut self, nshow: i32) -> std::result::Result<Win, String> {
        self.taskmgr_allowed()?;
        // Fail closed: a Task Manager the probe did not start, or a snapshot that failed.
        match taskmgr_pids() {
            Ok(pids) if pids.is_empty() => {}
            Ok(pids) => {
                return Err(format!(
                    "a Task Manager runs (pids {pids:?}) that is not the probe's current one: not \
                     starting another"
                ))
            }
            Err(e) => return Err(format!("cannot tell whether a Task Manager runs: {e}")),
        }
        self.taskmgr_starts += 1;
        let k = self.taskmgr_starts;
        let started = start_taskmgr(nshow);
        let mut starts = self
            .elevated
            .get("starts")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let (handle, start_rec) = match started {
            Ok((h, rec)) => (h, rec),
            Err(rec) => {
                starts.push(rec.clone());
                self.elevated.insert("starts".into(), json!(starts));
                self.elevated.insert("start_given_up".into(), json!(true));
                return Err(format!("starting Task Manager failed: {rec}"));
            }
        };
        let handle = handle.map(|h| Owned(HANDLE(h as *mut c_void)));
        // SAFETY: a live process handle (or none).
        let mut pid = handle.as_ref().map_or(0, |h| unsafe { GetProcessId(h.0) });
        let t0 = Instant::now();
        let mut hwnd = None;
        while t0.elapsed() < TASKMGR_WINDOW {
            if pid == 0 {
                pid = taskmgr_pids()
                    .ok()
                    .and_then(|p| p.first().copied())
                    .unwrap_or(0);
            }
            if pid != 0 {
                hwnd = main_window_of(pid);
                if hwnd.is_some() {
                    break;
                }
            }
            thread::sleep(Duration::from_millis(100));
        }
        let window_ms = ms_since(t0);
        self.shared.taskmgr_pid.store(pid, Ordering::SeqCst);
        self.shared.taskmgr_handle.store(
            handle.as_ref().map_or(0, |h| h.0 .0 as usize),
            Ordering::SeqCst,
        );
        self.shared
            .taskmgr_hwnd
            .store(hwnd.unwrap_or(0), Ordering::SeqCst);
        let facts = hwnd.map_or(Value::Null, |h| win_facts(h, self.epoch));
        let integrity = facts
            .get("integrity")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_owned();
        let mut start_rec = start_rec;
        start_rec["n"] = json!(k);
        start_rec["pid"] = json!(pid);
        start_rec["window_ms"] = json!(window_ms);
        start_rec["window"] = facts;
        starts.push(start_rec);
        self.elevated.insert("starts".into(), json!(starts));
        let win = Win {
            hwnd: hwnd.unwrap_or(0),
            pid,
            kind: "taskmgr".to_owned(),
        };
        self.taskmgr = Some(Taskmgr {
            win: win.clone(),
            handle,
        });
        if hwnd.is_none() {
            return Err(format!(
                "Task Manager (pid {pid}) showed no window within {} s",
                TASKMGR_WINDOW.as_secs()
            ));
        }
        if integrity != "high" {
            let why = format!(
                "Task Manager runs at {integrity} integrity, not elevated: the elevated scenes \
                 would not test an elevated window"
            );
            self.taskmgr_gate = Some(Err(why.clone()));
            self.elevated.insert("skipped".into(), json!(why));
            return Err(why);
        }
        self.note(format!(
            "elevated window: Task Manager #{k} pid {pid}, window {} after {window_ms:.0} ms",
            hex(win.hwnd)
        ));
        Ok(win)
    }

    /// Close the probe's Task Manager; it stays recorded (for the teardown and `left_open`) when
    /// it did not close.
    fn close_taskmgr(&mut self) -> Value {
        let Some(tm) = self.taskmgr.take() else {
            return json!({ "closed": true, "steps": ["none started"] });
        };
        let handle = tm.handle.as_ref().map_or(0, |h| h.0 .0 as usize);
        let closed = close_elevated(tm.win.pid, tm.win.hwnd, handle);
        println!("{WHO}: closing Task Manager pid {}: {closed}", tm.win.pid);
        if closed.get("closed").and_then(Value::as_bool) == Some(true) {
            self.shared.taskmgr_pid.store(0, Ordering::SeqCst);
            self.shared.taskmgr_hwnd.store(0, Ordering::SeqCst);
            self.shared.taskmgr_handle.store(0, Ordering::SeqCst);
        } else {
            self.note(format!(
                "Task Manager pid {} did not close: {closed}",
                tm.win.pid
            ));
            self.taskmgr = Some(tm);
        }
        closed
    }

    // --- teardown and records

    fn tear_down(&mut self) {
        println!("\n{WHO}: tearing down");
        if let Some((mut child, win)) = self.launched.take() {
            let grace = self.p.launch.as_ref().map_or(Duration::from_secs(5), |l| {
                Duration::from_millis(l.close_grace_ms)
            });
            let closed = close_launched(&mut child, grace);
            self.launched_closed(closed, win.pid);
        }
        // A Task Manager whose start call outlived its wait is looked for too.
        if self.taskmgr.is_none() && self.elevated.contains_key("start_given_up") {
            match taskmgr_pids() {
                Ok(pids) => {
                    if let Some(pid) = pids.first().copied() {
                        self.note(format!(
                            "a Task Manager (pid {pid}) appeared after its start was given up: \
                             closing it"
                        ));
                        self.taskmgr = Some(Taskmgr {
                            win: Win {
                                hwnd: main_window_of(pid).unwrap_or(0),
                                pid,
                                kind: "taskmgr".to_owned(),
                            },
                            handle: None,
                        });
                    }
                }
                Err(e) => self.left_open.push(format!(
                    "cannot tell whether a Task Manager started late is open ({e}): look"
                )),
            }
        }
        if self.taskmgr.is_some() {
            let closed = self.close_taskmgr();
            if let Some(tm) = &self.taskmgr {
                self.left_open.push(format!(
                    "taskmgr (elevated Task Manager, pid {}): close it by hand or from an elevated \
                     shell",
                    tm.win.pid
                ));
            }
            self.teardown.insert("taskmgr".into(), closed);
        }
        for slot in ["target", "cover"] {
            let host = if slot == "target" {
                self.target_host.take()
            } else {
                self.cover_host.take()
            };
            if let Some((mut kid, win)) = host {
                let stopped = kid.stop(HOST_STOP);
                let gone = !window_alive(win.hwnd);
                if !gone {
                    self.left_open
                        .push(format!("host window {} ({slot})", hex(win.hwnd)));
                }
                self.teardown.insert(
                    format!("host_{slot}"),
                    json!({ "stop": stopped, "window_gone": gone }),
                );
            }
        }
        self.restore_start_foreground();
        if !self.left_open.is_empty() {
            self.note(format!("LEFT OPEN: {}", self.left_open.join("; ")));
        }
    }

    /// Give the foreground back to the window that had it at the start, through a stager.
    fn restore_start_foreground(&mut self) {
        let start = self
            .header
            .get("start_foreground_raw")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize;
        let rec = if start == 0 {
            json!({ "skipped": "no window was in front at the start" })
        } else if !window_alive(start) {
            json!({ "skipped": "the window in front at the start is gone" })
        } else if foreground() == start {
            json!({ "already_in_front": true })
        } else {
            let job = ActorJob {
                method: STAGE.to_owned(),
                hwnd: start,
                restore: false,
                restore_wait_ms: 0,
                sample_ms: vec![300],
                allow_click: false,
                inject_after: false,
                timeout_ms: self.p.actor_timeout_ms,
            };
            let run = self.run_actor_child("restore-foreground", &job);
            thread::sleep(Duration::from_millis(200));
            let back = foreground() == start;
            json!({
                "stager": run.map_or_else(|e| e, |v| v["verdict"].clone()),
                "in_front_again": back,
                "foreground_now": win_facts(foreground(), self.epoch),
            })
        };
        self.note(format!("foreground back to the start window: {rec}"));
        self.teardown.insert("restore_foreground".into(), rec);
    }

    fn record(&self) -> Value {
        let mut r = self.header.clone();
        r.insert("left_open".into(), json!(self.left_open));
        r.insert("finished".into(), json!(local_time()));
        r.insert("elapsed_s".into(), json!(ms_since(self.started) / 1000.0));
        r.insert(
            "elevated_window".into(),
            Value::Object(self.elevated.clone()),
        );
        r.insert("scenes".into(), json!(self.scenes));
        r.insert("attempts".into(), json!(self.attempts));
        r.insert("summary".into(), json!(self.rows));
        r.insert("teardown".into(), Value::Object(self.teardown.clone()));
        r.insert("notes".into(), json!(self.notes));
        Value::Object(r)
    }

    fn summary_text(&self) -> String {
        let mut s = String::new();
        if !self.left_open.is_empty() {
            s.push_str(&format!(
                "LEFT OPEN — CLOSE THESE: {}\n\n",
                self.left_open.join("; ")
            ));
        }
        s.push_str(&format!(
            "bring_forward_probe {} ({:.0} s); build {}; integrity {}; lock timeout {} ms; last \
             input {} ms before the start\n",
            self.header
                .get("started")
                .and_then(Value::as_str)
                .unwrap_or("?"),
            ms_since(self.started) / 1000.0,
            self.header
                .get("os")
                .and_then(|o| o.get("build"))
                .map_or_else(|| "?".to_owned(), Value::to_string),
            self.header
                .get("process")
                .and_then(|p| p.get("integrity"))
                .and_then(Value::as_str)
                .unwrap_or("?"),
            self.header
                .get("foreground_lock_timeout_ms")
                .map_or_else(|| "?".to_owned(), Value::to_string),
            self.header
                .get("last_input_age_ms_at_start")
                .map_or_else(|| "?".to_owned(), Value::to_string),
        ));
        s.push_str("deviations from the production ladder:\n");
        for d in deviations(&self.p) {
            s.push_str("- ");
            s.push_str(&d);
            s.push('\n');
        }
        if let Some(why) = self.elevated.get("skipped") {
            s.push_str(&format!("elevated scenes: skipped: {why}\n"));
        }
        s.push('\n');
        s.push_str(&header_row(&self.p.sample_ms));
        s.push('\n');
        for row in &self.rows {
            s.push_str(row);
            s.push('\n');
        }
        s.push_str("\nhow to read it:\n");
        for n in READING_NOTES {
            s.push_str("- ");
            s.push_str(n);
            s.push('\n');
        }
        s.push_str("\nnotes:\n");
        for n in &self.notes {
            s.push_str("- ");
            s.push_str(n);
            s.push('\n');
        }
        s
    }

    fn save(&self) {
        if let Err(e) = write_json(&self.out, &self.record()) {
            println!("{WHO}: writing {} failed: {e:#}", self.out.display());
        }
        if let Err(e) = std::fs::write(&self.text, self.summary_text()) {
            println!("{WHO}: writing {} failed: {e}", self.text.display());
        }
    }
}

/// The overall timeout: abort the matrix; past the grace period, clean up what can be cleaned up
/// without the test thread and end the process.
fn watchdog(shared: &Shared, deadline: Duration, text: &Path) {
    let t0 = Instant::now();
    while t0.elapsed() < deadline {
        if shared.done.load(Ordering::SeqCst) {
            return;
        }
        thread::sleep(Duration::from_millis(200));
    }
    println!(
        "{WHO}: overall timeout ({} s): stopping the matrix",
        deadline.as_secs()
    );
    shared.abort.store(true, Ordering::SeqCst);
    while t0.elapsed() < deadline + EMERGENCY_GRACE {
        if shared.done.load(Ordering::SeqCst) {
            return;
        }
        thread::sleep(Duration::from_millis(200));
    }
    println!("{WHO}: the teardown did not finish in time: emergency cleanup and exit");
    let mut lines = vec![format!(
        "HARD TIMEOUT at {}: the run was ended by its watchdog",
        local_time()
    )];
    let launched = shared.launched_pid.load(Ordering::SeqCst);
    if launched != 0 {
        lines.push(format!(
            "launched program pid {launched}: {}",
            terminate_pid(launched)
        ));
    }
    let tm = shared.taskmgr_pid.load(Ordering::SeqCst);
    if tm != 0 {
        let closed = close_elevated(
            tm,
            shared.taskmgr_hwnd.load(Ordering::SeqCst),
            shared.taskmgr_handle.load(Ordering::SeqCst),
        );
        if closed.get("closed").and_then(Value::as_bool) == Some(true) {
            lines.push(format!("Task Manager pid {tm}: closed"));
        } else {
            lines.push(format!(
                "LEFT OPEN: taskmgr (elevated Task Manager, pid {tm}): {closed}"
            ));
        }
    }
    lines.push("the host windows close when this process ends (their stdin closes)".to_owned());
    let mut text_now = std::fs::read_to_string(text).unwrap_or_default();
    text_now = format!("{}\n\n{text_now}", lines.join("\n"));
    if let Err(e) = std::fs::write(text, text_now) {
        println!("{WHO}: writing {} failed: {e}", text.display());
    }
    for l in &lines {
        println!("{WHO}: {l}");
    }
    std::process::exit(3);
}

// ---------------------------------------------------------------------------------------------
// Orchestrator helpers

fn primary_work_area() -> Rect {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: plain call, then a live MONITORINFO with `cbSize` set.
    let ok = unsafe {
        GetMonitorInfoW(
            MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY),
            &mut info,
        )
    }
    .as_bool();
    if ok {
        let r = info.rcWork;
        [r.left, r.top, r.right, r.bottom]
    } else {
        println!(
            "{WHO}: GetMonitorInfoW(primary) failed ({}): assuming 1280x720 at 0,0",
            std::io::Error::last_os_error()
        );
        [0, 0, 1280, 720]
    }
}

fn work_area_of(hwnd: usize) -> Option<Rect> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: plain call, then a live MONITORINFO with `cbSize` set.
    unsafe {
        GetMonitorInfoW(
            MonitorFromWindow(hwnd_of(hwnd), MONITOR_DEFAULTTONEAREST),
            &mut info,
        )
    }
    .as_bool()
    .then(|| {
        let r = info.rcWork;
        [r.left, r.top, r.right, r.bottom]
    })
}

/// Move one of the probe's own windows, without activating it or changing its z-order.
fn place(hwnd: usize, r: Rect) -> Value {
    // SAFETY: a window this probe created; asynchronous, so a busy owner thread cannot block us.
    let set = unsafe {
        SetWindowPos(
            hwnd_of(hwnd),
            None,
            r[0],
            r[1],
            r[2] - r[0],
            r[3] - r[1],
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
        )
    };
    match set {
        Ok(()) => json!({ "rect": r }),
        Err(e) => {
            println!(
                "{WHO}: SetWindowPos({}) failed: {}",
                hex(hwnd),
                error_text(&e)
            );
            json!({ "rect": r, "error": error_text(&e) })
        }
    }
}

/// The cover over the target: the target's frame (its restored place if minimised) and a margin,
/// inside the target monitor's work area.
fn cover_over(cover: usize, target: usize) -> Value {
    let frame = if iconic(target) {
        normal_rect(target)
    } else {
        window_facts(target).bounds()
    };
    let Some(f) = frame else {
        return json!({ "error": "the target has no rectangle" });
    };
    let mut r = [
        f[0] - COVER_MARGIN,
        f[1] - COVER_MARGIN,
        f[2] + COVER_MARGIN,
        f[3] + COVER_MARGIN,
    ];
    if let Some(work) = work_area_of(target) {
        r = [
            r[0].max(work[0]),
            r[1].max(work[1]),
            r[2].min(work[2]),
            r[3].min(work[3]),
        ];
    }
    if area(r) == 0 {
        return json!({ "error": "the cover's rectangle is empty", "target_frame": f });
    }
    place(cover, r)
}

/// The largest visible, unowned, uncloaked top-level window of `pid`.
fn main_window_of(pid: u32) -> Option<usize> {
    let list = top_level_windows().ok()?;
    list.into_iter()
        .filter(|h| window_visible(*h) && window_pid(*h) == pid)
        .map(window_facts)
        .filter(|f| f.owner == 0 && f.cloaked.unwrap_or(0) == 0)
        .max_by_key(|f| {
            if f.minimized {
                normal_rect(f.hwnd).map_or(0, area)
            } else {
                f.bounds().map_or(0, area)
            }
        })
        .map(|f| f.hwnd)
}

/// Scene E's window: visible, unowned, not the probe's; exe name whole and title substring, both
/// case-insensitive; on screen before minimised, then the largest.
fn find_external(spec: &External, ours: &[u32]) -> Option<Win> {
    let exes: HashMap<u32, String> = snapshot()
        .ok()?
        .into_iter()
        .map(|p| (p.pid, p.exe))
        .collect();
    let exe = spec
        .exe
        .as_deref()
        .map(|e| e.trim().to_lowercase())
        .filter(|e| !e.is_empty());
    let title = spec
        .title
        .as_deref()
        .map(|t| t.trim().to_lowercase())
        .filter(|t| !t.is_empty());
    top_level_windows()
        .ok()?
        .into_iter()
        .filter(|h| window_visible(*h))
        .map(window_facts)
        .filter(|f| f.owner == 0 && !ours.contains(&f.pid) && f.pid != std::process::id())
        .filter(|f| {
            exe.as_ref().is_none_or(|e| {
                exes.get(&f.pid)
                    .is_some_and(|name| name.to_lowercase() == *e)
            }) && title
                .as_ref()
                .is_none_or(|t| f.title.to_lowercase().contains(t))
        })
        .max_by_key(|f| (!f.minimized, f.bounds().map_or(0, area)))
        .map(|f| Win {
            hwnd: f.hwnd,
            pid: f.pid,
            kind: "external".to_owned(),
        })
}

/// `WM_CLOSE` to the launched program's top-level windows, then terminate it after `grace`. A
/// program that already exited by itself is said so (`exited_by_itself`).
fn close_launched(child: &mut Child, grace: Duration) -> Value {
    let pid = child.id();
    if let Ok(Some(status)) = child.try_wait() {
        return json!({ "already_exited": status.code(), "exited_by_itself": true,
                       "running_after": false });
    }
    let mut posted = Vec::new();
    if let Ok(list) = top_level_windows() {
        for h in list
            .into_iter()
            .filter(|h| window_pid(*h) == pid && window_visible(*h))
        {
            // SAFETY: a window of the program this probe started.
            let r = unsafe { PostMessageW(Some(hwnd_of(h)), WM_CLOSE, WPARAM(0), LPARAM(0)) };
            posted.push(json!({ "hwnd": hex(h), "ok": r.is_ok(),
                                "error": r.err().map(|e| error_text(&e)) }));
        }
    }
    let t0 = Instant::now();
    let mut exited = None;
    while t0.elapsed() < grace {
        if let Ok(Some(status)) = child.try_wait() {
            exited = Some(status);
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    if let Some(status) = exited {
        return json!({ "wm_close": posted, "exited": status.code(), "ms": ms_since(t0),
                       "running_after": false });
    }
    let kill = child.kill().map_err(|e| e.to_string());
    let t1 = Instant::now();
    let mut gone = false;
    while t1.elapsed() < KILL_WAIT {
        if let Ok(Some(_)) = child.try_wait() {
            gone = true;
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    json!({ "wm_close": posted, "terminated": kill.is_ok(), "terminate_error": kill.err(),
            "running_after": !gone })
}

fn terminate_pid(pid: u32) -> String {
    // SAFETY: plain call; the handle is owned below.
    match unsafe { OpenProcess(PROCESS_TERMINATE, false, pid) } {
        Ok(h) => {
            let h = Owned(h);
            // SAFETY: a live handle opened for termination.
            match unsafe { TerminateProcess(h.0, 1) } {
                Ok(()) => "terminated".to_owned(),
                Err(e) => format!("TerminateProcess: {}", error_text(&e)),
            }
        }
        Err(e) => format!("OpenProcess(TERMINATE): {}", error_text(&e)),
    }
}

/// Every running Task Manager's pid; `Err` when the process snapshot failed (cannot tell).
fn taskmgr_pids() -> std::result::Result<Vec<u32>, String> {
    snapshot().map(|list| {
        list.into_iter()
            .filter(|p| p.exe.eq_ignore_ascii_case(TASKMGR_EXE))
            .map(|p| p.pid)
            .collect()
    })
}

fn policy_dword(name: PCWSTR) -> std::result::Result<Option<u32>, String> {
    let mut data = 0u32;
    let mut bytes = size_of::<u32>() as u32;
    // SAFETY: `data` is a live u32 and `bytes` its size.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            POLICY_KEY,
            name,
            RRF_RT_REG_DWORD,
            None,
            Some((&mut data as *mut u32).cast()),
            Some(&mut bytes),
        )
    };
    if status == ERROR_SUCCESS {
        Ok(Some(data))
    } else if status == ERROR_FILE_NOT_FOUND {
        Ok(None)
    } else {
        Err(format!("RegGetValueW: {}", status.0))
    }
}

fn elevation_type() -> std::result::Result<i32, String> {
    let mut token = HANDLE::default();
    // SAFETY: this process's pseudo handle; `token` receives a handle owned below.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }
        .map_err(|e| format!("OpenProcessToken: {}", error_text(&e)))?;
    let token = Owned(token);
    let mut kind = TOKEN_ELEVATION_TYPE::default();
    let mut len = 0u32;
    // SAFETY: `kind` is a live TOKEN_ELEVATION_TYPE of the size given.
    unsafe {
        GetTokenInformation(
            token.0,
            TokenElevationType,
            Some((&mut kind as *mut TOKEN_ELEVATION_TYPE).cast()),
            size_of::<TOKEN_ELEVATION_TYPE>() as u32,
            &mut len,
        )
    }
    .map_err(|e| {
        format!(
            "GetTokenInformation(TokenElevationType): {}",
            error_text(&e)
        )
    })?;
    Ok(kind.0)
}

/// Everything the decision to start Task Manager rests on.
fn elevation_checks() -> Value {
    let dword = |name: PCWSTR| match policy_dword(name) {
        Ok(Some(v)) => json!(v),
        Ok(None) => json!("absent"),
        Err(e) => json!({ "error": e }),
    };
    json!({
        "token_elevation_type": elevation_type().map_or_else(|e| json!({ "error": e }), |t| json!(t)),
        "process": own_process(),
        "EnableLUA": dword(w!("EnableLUA")),
        "ConsentPromptBehaviorAdmin": dword(w!("ConsentPromptBehaviorAdmin")),
        "PromptOnSecureDesktop": dword(w!("PromptOnSecureDesktop")),
        "TypeOfAdminApprovalMode": dword(w!("TypeOfAdminApprovalMode")),
        "taskmgr_running": taskmgr_pids().map_or_else(|e| json!({ "error": e }), |p| json!(p)),
    })
}

/// Why Task Manager must not be started, or `None` when it may. Anything not read for certain is
/// a reason: a consent prompt left on someone's screen is the one outcome this probe must never
/// cause.
fn elevation_skip_reason(c: &Value, allowed: bool) -> Option<String> {
    if !allowed {
        return Some("params.elevated is false".to_owned());
    }
    if c["token_elevation_type"].as_i64() != Some(i64::from(ELEVATION_LIMITED)) {
        return Some(format!(
            "this process's token is not an administrator's filtered token (TokenElevationType {}): \
             auto-elevation would not be silent, or the probe is elevated itself",
            c["token_elevation_type"]
        ));
    }
    if c["process"]["integrity"].as_str() != Some("medium") {
        return Some(format!(
            "this process is not medium integrity ({})",
            c["process"]["integrity"]
        ));
    }
    if c["EnableLUA"].as_u64() != Some(1) {
        return Some(format!("EnableLUA is {} (not 1)", c["EnableLUA"]));
    }
    match c["ConsentPromptBehaviorAdmin"].as_u64() {
        Some(0 | 5) => {}
        _ => {
            return Some(format!(
                "ConsentPromptBehaviorAdmin is {}: only 0 and 5 elevate Windows tools without a \
                 prompt",
                c["ConsentPromptBehaviorAdmin"]
            ))
        }
    }
    let aamode = &c["TypeOfAdminApprovalMode"];
    if !(aamode.as_str() == Some("absent") || aamode.as_u64() == Some(1)) {
        return Some(format!(
            "TypeOfAdminApprovalMode is {aamode}: Administrator protection prompts for every \
             elevation"
        ));
    }
    match c["taskmgr_running"].as_array() {
        Some(pids) if pids.is_empty() => None,
        Some(_) => Some(format!(
            "a Task Manager already runs (pids {}): the probe never closes one it did not start",
            c["taskmgr_running"]
        )),
        None => Some(format!(
            "cannot tell whether a Task Manager runs (process snapshot: {})",
            c["taskmgr_running"]
        )),
    }
}

/// `ShellExecuteEx("taskmgr.exe")` with `nshow` on its own thread with a single-threaded COM
/// apartment, waited for at most 15 s: the process handle (when one came back) and the record.
fn start_taskmgr(nshow: i32) -> std::result::Result<(Option<usize>, Value), Value> {
    let (tx, rx) = mpsc::channel();
    let spawned = thread::Builder::new()
        .name("bf-shellexecute".to_owned())
        .spawn(move || {
            // SAFETY: plain call on this thread; uninitialized below when it succeeded.
            let com = unsafe {
                CoInitializeEx(
                    None,
                    COINIT(COINIT_APARTMENTTHREADED.0 | COINIT_DISABLE_OLE1DDE.0),
                )
            }
            .ok();
            let mut info = SHELLEXECUTEINFOW {
                cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
                fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC,
                lpVerb: w!("open"),
                lpFile: w!("taskmgr.exe"),
                nShow: nshow,
                ..Default::default()
            };
            let t0 = Instant::now();
            // SAFETY: a live SHELLEXECUTEINFOW with `cbSize` set and static strings.
            let result = unsafe { ShellExecuteExW(&mut info) }
                .map(|()| info.hProcess.0 as usize)
                .map_err(|e| error_text(&e));
            let ms = ms_since(t0);
            if com.is_ok() {
                // SAFETY: paired with the successful CoInitializeEx above.
                unsafe { CoUninitialize() };
            }
            let com = com.map_err(|e| error_text(&e)).err();
            if tx.send((result, ms, com)).is_err() {
                println!("{WHO}: ShellExecuteEx answered after its wait was given up");
            }
        });
    if let Err(e) = spawned {
        return Err(json!({ "error": format!("starting the ShellExecuteEx thread: {e}") }));
    }
    match rx.recv_timeout(SHELL_TIMEOUT) {
        Ok((Ok(handle), ms, com)) => {
            let handle = (handle != 0).then_some(handle);
            Ok((
                handle,
                json!({ "shell_execute": "ok", "nshow": nshow, "ms": ms,
                        "process_handle": handle.is_some(), "com_error": com }),
            ))
        }
        Ok((Err(e), ms, com)) => Err(json!({ "shell_execute": e, "ms": ms, "com_error": com })),
        Err(_) => Err(json!({
            "error": format!(
                "ShellExecuteEx did not return within {} s: a prompt may be showing — LOOK AT THE \
                 SCREEN",
                SHELL_TIMEOUT.as_secs()
            )
        })),
    }
}

/// Whether the Task Manager `pid` still runs; `Err` when the snapshot failed (cannot tell).
fn running(pid: u32) -> std::result::Result<bool, String> {
    snapshot().map(|l| {
        l.iter()
            .any(|p| p.pid == pid && p.exe.eq_ignore_ascii_case(TASKMGR_EXE))
    })
}

/// `Ok(true)`: seen gone within `limit`; `Ok(false)`: still running; `Err`: the last snapshot
/// failed, so it cannot be told.
fn wait_gone(pid: u32, limit: Duration) -> std::result::Result<bool, String> {
    let t0 = Instant::now();
    loop {
        let now = running(pid);
        if now == Ok(false) {
            return Ok(true);
        }
        if t0.elapsed() >= limit {
            return now.map(|r| !r);
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// Close the elevated Task Manager the probe started, from this medium-integrity process: each way
/// in turn, each given 3 s. What each answered, and whether it is seen gone (a failed snapshot is
/// never "closed").
fn close_elevated(pid: u32, hwnd: usize, handle: usize) -> Value {
    let mut steps = Vec::new();
    if pid == 0 {
        return json!({ "closed": false, "steps": ["its pid is unknown"] });
    }
    match running(pid) {
        Ok(false) => return json!({ "closed": true, "steps": ["not running"] }),
        Ok(true) => {}
        Err(e) => {
            return json!({ "closed": false, "steps": [format!("cannot tell whether it runs: {e}")] })
        }
    }
    let gone_text = |g: &std::result::Result<bool, String>| match g {
        Ok(v) => json!(v),
        Err(e) => json!({ "cannot_tell": e }),
    };
    let ours = hwnd != 0 && window_alive(hwnd) && window_pid(hwnd) == pid;
    if ours {
        // SAFETY: Task Manager's window, which this probe started, checked to still belong to its
        // pid; the window manager closes it (forced: ends the process).
        let (r, err) = traced(|| unsafe { EndTask(hwnd_of(hwnd), BOOL(0), BOOL(1)) }.as_bool());
        let gone = wait_gone(pid, CLOSE_STEP);
        steps.push(
            json!({ "step": "EndTask(force)", "ret": r, "last_error": err,
                           "gone": gone_text(&gone) }),
        );
        if gone == Ok(true) {
            return json!({ "closed": true, "by": "EndTask", "steps": steps });
        }
        // SAFETY: as above. Expected to be refused (UIPI).
        let (r, err) =
            traced(|| unsafe { PostMessageW(Some(hwnd_of(hwnd)), WM_CLOSE, WPARAM(0), LPARAM(0)) });
        let gone = wait_gone(pid, CLOSE_STEP);
        steps.push(json!({ "step": "PostMessageW(WM_CLOSE)", "ok": r.is_ok(),
                           "error": r.err().map(|e| error_text(&e)), "last_error": err,
                           "gone": gone_text(&gone) }));
        if gone == Ok(true) {
            return json!({ "closed": true, "by": "WM_CLOSE", "steps": steps });
        }
    } else {
        steps.push(json!({
            "step": "window steps skipped",
            "why": format!("window {} is gone or no longer belongs to pid {pid}", hex(hwnd)),
        }));
    }
    if handle != 0 {
        // SAFETY: the handle ShellExecuteEx returned for this Task Manager, still open.
        let r = unsafe { TerminateProcess(HANDLE(handle as *mut c_void), 1) };
        let gone = wait_gone(pid, CLOSE_STEP);
        steps.push(
            json!({ "step": "TerminateProcess(ShellExecuteEx handle)", "ok": r.is_ok(),
                           "error": r.err().map(|e| error_text(&e)), "gone": gone_text(&gone) }),
        );
        if gone == Ok(true) {
            return json!({ "closed": true, "by": "TerminateProcess(handle)", "steps": steps });
        }
    }
    let t = terminate_pid(pid);
    let gone = wait_gone(pid, CLOSE_STEP);
    steps.push(
        json!({ "step": "OpenProcess(TERMINATE)+TerminateProcess", "result": t,
                       "gone": gone_text(&gone) }),
    );
    let closed = gone == Ok(true);
    json!({ "closed": closed,
            "by": if closed { json!("OpenProcess+TerminateProcess") } else { Value::Null },
            "steps": steps })
}

// ---------------------------------------------------------------------------------------------
// The summary table

fn header_row(sample_ms: &[u64]) -> String {
    let mut s = format!("{:<3} {:<14} {:<4} {:>7}", "sc", "method", "rest", "age");
    for t in sample_ms {
        s.push_str(&format!(" {:>6}", format!("fg@{t}")));
    }
    s.push_str(&format!(
        " {:>7} {:<7} {:>4} {:>4} {:<12} calls",
        "first", "by", "top", "icon", "rung"
    ));
    s
}

fn yn(v: &Value) -> &'static str {
    match v.as_bool() {
        Some(true) => "Y",
        Some(false) => "n",
        None => "-",
    }
}

fn row_text(
    scene: &str,
    method: &str,
    restore: bool,
    sample_ms: &[u64],
    verdict: Option<&Value>,
    status: &str,
) -> String {
    let mut s = format!(
        "{scene:<3} {method:<14} {:<4}",
        if restore { "yes" } else { "no" }
    );
    let Some(v) = verdict else {
        s.push_str(&format!(" {status}"));
        return s;
    };
    let age = v["input_age_ms"]
        .as_u64()
        .map_or_else(|| "?".to_owned(), |a| a.to_string());
    s.push_str(&format!(" {age:>7}"));
    for t in sample_ms {
        s.push_str(&format!(" {:>6}", yn(&v["target_fg_at"][t.to_string()])));
    }
    let first = v["first_fg_from_method_ms"]
        .as_f64()
        .map_or_else(|| "-".to_owned(), |m| format!("{m:.0}"));
    let rung = match &v["rung"] {
        Value::Null => "-".to_owned(),
        r => r.as_str().unwrap_or("none").to_owned(),
    };
    s.push_str(&format!(
        " {first:>7} {:<7} {:>4} {:>4} {rung:<12} {}",
        v["by"].as_str().unwrap_or("-"),
        yn(&v["on_top_at_end"]),
        yn(&v["iconic_at_end"]),
        v["calls"].as_str().unwrap_or("")
    ));
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_params_are_the_defaults() {
        let p = parse_params("{}").unwrap();
        assert_eq!(p, Params::default());
        assert_eq!(p.methods.len(), 5);
        assert!(p.stage_inject_always);
        assert_eq!(
            scene_order(&p.scenes),
            vec!["A", "B", "C", "Cmin", "E", "F", "D"]
        );
    }

    #[test]
    fn params_refuse_unknown_fields_methods_and_scenes() {
        assert!(parse_params(r#"{"quiet":1}"#).is_err());
        assert!(parse_params(r#"{"methods":["alt_key"]}"#).is_err());
        assert!(parse_params(r#"{"scenes":["G"]}"#).is_err());
        assert!(parse_params(r#"{"sample_ms":[100,20]}"#).is_err());
        assert!(parse_params(r#"{"external":{}}"#).is_err());
        let p = parse_params(
            r#"{"scenes":["D","A"],"external":{"exe":"game.exe"},
                "launch":{"exe":"C:\\Windows\\System32\\charmap.exe"}}"#,
        )
        .unwrap();
        assert_eq!(scene_order(&p.scenes), vec!["A", "D"]);
        assert_eq!(p.launch.unwrap().close_grace_ms, 5000);
        let c2 = parse_params(r#"{"scenes":["Cmin"]}"#).unwrap();
        assert_eq!(scene_order(&c2.scenes), vec!["Cmin"]);
    }

    #[test]
    fn task_manager_starts_only_at_a_silent_uac_level() {
        let ok = json!({
            "token_elevation_type": 3, "process": { "integrity": "medium" },
            "EnableLUA": 1, "ConsentPromptBehaviorAdmin": 5, "TypeOfAdminApprovalMode": "absent",
            "taskmgr_running": [],
        });
        assert_eq!(elevation_skip_reason(&ok, true), None);
        assert!(elevation_skip_reason(&ok, false).is_some());
        let with = |key: &str, v: Value| {
            let mut c = ok.clone();
            c[key] = v;
            elevation_skip_reason(&c, true)
        };
        assert!(with("ConsentPromptBehaviorAdmin", json!(2)).is_some());
        assert!(with("ConsentPromptBehaviorAdmin", json!("absent")).is_some());
        assert!(with("EnableLUA", json!(0)).is_some());
        assert!(with("token_elevation_type", json!(2)).is_some());
        assert!(with("TypeOfAdminApprovalMode", json!(2)).is_some());
        assert!(with("taskmgr_running", json!([1234])).is_some());
        // A failed snapshot fails closed.
        let snap = with("taskmgr_running", json!({ "error": "snapshot failed" }));
        assert!(snap.is_some_and(|s| s.contains("cannot tell")));
        assert_eq!(with("ConsentPromptBehaviorAdmin", json!(0)), None);
    }

    #[test]
    fn the_restore_gets_the_credit_when_the_target_came_before_the_method() {
        assert_eq!(attribution(Some(12.0), 300.0, true), "restore");
        assert_eq!(attribution(Some(0.0), 0.5, false), "already");
        assert_eq!(attribution(Some(340.0), 300.0, true), "method");
        assert_eq!(attribution(None, 300.0, true), "-");
    }

    #[test]
    fn rows_show_each_read() {
        let v = json!({
            "target_fg_at": { "20": false, "100": true },
            "first_fg_from_method_ms": -288.4, "by": "restore", "input_age_ms": 3120,
            "on_top_at_end": true, "iconic_at_end": false,
            "rung": "key_e8_sfw", "calls": "SFW=0/0",
        });
        let row = row_text("B", "ladder", true, &[20, 100], Some(&v), "ran");
        assert!(row.contains("   3120      n      Y"), "{row}");
        assert!(row.contains("-288 restore"), "{row}");
        assert!(row.contains("key_e8_sfw"), "{row}");
        let failed = row_text("C", "sfw", true, &[20], None, "scene_failed");
        assert!(failed.ends_with("scene_failed"), "{failed}");
    }
}
