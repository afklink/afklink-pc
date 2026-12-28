//! The real [`GuardHost`]: this PC's foreground window, the window under a pixel, and the planner the
//! `SendInput` path keeps. Reads, but for three calls, which the guard makes on the viewer's input
//! at most every two seconds: `SetForegroundWindow`, one press of an unassigned key, and
//! `SetWindowPos` that raises the game's window. None of them waits for another program: the raise
//! is only posted to the window's thread (`SWP_ASYNCWINDOWPOS`). No process is opened here but
//! through the planner's foreground description (limited information only), and never the game's.

use std::ffi::c_void;
use std::time::Instant;

use afklink_core::person_at_pc;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP,
    VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetForegroundWindow, GetGUIThreadInfo, GetSystemMetrics, GetWindowThreadProcessId,
    SetForegroundWindow, SetWindowPos, WindowFromPoint, GA_ROOT, GUITHREADINFO, GUI_INMENUMODE,
    GUI_INMOVESIZE, GUI_POPUPMENUMODE, GUI_SYSTEMMENUMODE, HWND_TOP, SM_CXSCREEN, SM_CYSCREEN,
    SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
};

use super::{GuardHost, GuiThread, WindowAt, MOVE_OR_SIZE};
use crate::cursor_sync::system::SystemCursor;
use crate::cursor_sync::{CursorWorld, Elevation, ForegroundInfo};
use crate::SendInputInjector;

/// This PC, for one event (or one look of the focus watch).
pub(crate) struct SystemGuard<'a> {
    /// The `SendInput` path, which keeps the cursor-sync planner both paths share.
    pub(crate) fallback: &'a SendInputInjector,
    /// The driver is open for the session.
    pub(crate) driver_open: bool,
    pub(crate) now: Instant,
}

/// Virtual key 0xE8, which Windows leaves unassigned: no layout maps it to a character, no shortcut
/// uses it, and a program that sees it ignores it. The game helper's key.
const UNASSIGNED_VK: VIRTUAL_KEY = VIRTUAL_KEY(0xE8);

/// `dwExtraInfo` of that key, so that a hook reading it can tell it from a person's and from the
/// game helper's: «AFKL».
const AGENT_INPUT_TAG: usize = 0x4146_4B4C;

/// One keyboard input of [`UNASSIGNED_VK`]: no scan code, so no physical key's code is sent.
fn unassigned_input(flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: UNASSIGNED_VK,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: AGENT_INPUT_TAG,
            },
        },
    }
}

/// The process that owns a window; 0 when it cannot be read (a window that is gone).
pub(crate) fn window_pid(window: HWND) -> u32 {
    let mut pid = 0u32;
    // SAFETY: any window handle may be asked about; a stale one answers 0.
    let thread = unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    if thread == 0 {
        0
    } else {
        pid
    }
}

/// The window at a pixel, and its top-level one.
pub(crate) fn window_at(px: i32, py: i32) -> Result<WindowAt, String> {
    // SAFETY: plain call with a point by value. The point is in physical pixels, like the cursor
    // and the planner's targets: read so whatever the process's DPI awareness
    // (`crate::physical`), on any monitor.
    let window =
        crate::physical::in_physical_pixels(|| unsafe { WindowFromPoint(POINT { x: px, y: py }) });
    if window.0.is_null() {
        return Err(format!("WindowFromPoint({px}, {py}): no window there"));
    }
    // SAFETY: plain call on a live (or stale: then null) handle.
    let root = unsafe { GetAncestor(window, GA_ROOT) };
    let root = if root.0.is_null() { window } else { root };
    Ok(WindowAt {
        hwnd: window.0 as usize,
        pid: window_pid(window),
        root: root.0 as usize,
        root_pid: window_pid(root),
    })
}

impl GuardHost for SystemGuard<'_> {
    fn foreground(&mut self) -> usize {
        // SAFETY: plain call.
        unsafe { GetForegroundWindow() }.0 as usize
    }

    fn window_pid(&mut self, window: usize) -> u32 {
        window_pid(HWND(window as *mut c_void))
    }

    fn describe(&mut self, window: usize) -> ForegroundInfo {
        SystemCursor.describe_foreground(window)
    }

    fn screen(&mut self) -> (i32, i32) {
        // SAFETY: plain metric queries; no pointers involved. Physical pixels, like the game's
        // client area and the planner's pixels (`crate::physical`).
        crate::physical::in_physical_pixels(|| unsafe {
            (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN))
        })
    }

    fn set_foreground(&mut self, window: usize) -> Result<bool, String> {
        // SAFETY: any window handle may be passed; a stale one is refused.
        Ok(unsafe { SetForegroundWindow(HWND(window as *mut c_void)) }.as_bool())
    }

    fn unassigned_key(&mut self) -> Result<bool, String> {
        let both = [
            unassigned_input(KEYBD_EVENT_FLAGS(0)),
            unassigned_input(KEYEVENTF_KEYUP),
        ];
        let size = std::mem::size_of::<INPUT>() as i32;
        let _ours = person_at_pc::sending(person_at_pc::Kind::Keys, None);
        // SAFETY: two well-formed keyboard inputs of the size given.
        let sent = unsafe { SendInput(&both, size) };
        if sent == 2 {
            return Ok(false);
        }
        let error = windows::core::Error::from_thread();
        if sent != 1 {
            return Err(format!("SendInput inserted {sent} of 2 events ({error})"));
        }
        // SAFETY: one well-formed keyboard input of the size given.
        if unsafe { SendInput(&both[1..], size) } == 1 {
            return Ok(true);
        }
        Err(format!(
            "SendInput inserted 1 of 2 events ({error}), and the release once more did not go in \
             ({}): the key stays down until the next key-up",
            windows::core::Error::from_thread()
        ))
    }

    fn raise(&mut self, window: usize) -> Result<(), String> {
        let flags = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_ASYNCWINDOWPOS;
        // SAFETY: any window handle may be passed; a stale one is refused.
        unsafe {
            SetWindowPos(
                HWND(window as *mut c_void),
                Some(HWND_TOP),
                0,
                0,
                0,
                0,
                flags,
            )
        }
        .map_err(|e| format!("SetWindowPos: {e}"))
    }

    fn window_at(&mut self, px: i32, py: i32) -> Result<WindowAt, String> {
        window_at(px, py)
    }

    fn press_target(&mut self) -> Option<(i32, i32)> {
        self.fallback.press_target(self.now)
    }

    fn foreground_elevation(&mut self) -> Option<Elevation> {
        self.fallback.foreground_elevation(self.now)
    }

    fn driver_open(&self) -> bool {
        self.driver_open
    }

    /// One `GetGUIThreadInfo` of the window's own thread: reads only, nothing sent to the window.
    fn gui_thread(&mut self, window: usize) -> Result<GuiThread, String> {
        let hwnd = HWND(window as *mut c_void);
        // SAFETY: any window handle may be asked about; a stale one answers 0.
        let thread = unsafe { GetWindowThreadProcessId(hwnd, None) };
        if thread == 0 {
            return Err("the window's thread cannot be read (gone?)".to_owned());
        }
        let mut info = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: `info` is a valid, sized GUITHREADINFO for the call to fill.
        unsafe { GetGUIThreadInfo(thread, &mut info) }
            .map_err(|e| format!("GetGUIThreadInfo: {e}"))?;
        let mode = [
            (GUI_SYSTEMMENUMODE, "system menu"),
            (GUI_POPUPMENUMODE, "popup menu"),
            (GUI_INMENUMODE, "menu"),
            (GUI_INMOVESIZE, MOVE_OR_SIZE),
        ]
        .into_iter()
        .find(|(flag, _)| info.flags.0 & flag.0 != 0)
        .map(|(_, name)| name);
        let focus_root = if info.hwndFocus.0.is_null() {
            0
        } else {
            // SAFETY: plain call on a live (or stale: then null) handle.
            let root = unsafe { GetAncestor(info.hwndFocus, GA_ROOT) };
            if root.0.is_null() {
                info.hwndFocus.0 as usize
            } else {
                root.0 as usize
            }
        };
        Ok(GuiThread { mode, focus_root })
    }

    fn held_buttons(&mut self) -> u32 {
        // The paths' own books (the ledger, and the HID router's word to the planner): nothing is
        // read from Windows for it.
        self.fallback.held_button_bits().count_ones()
    }
}
