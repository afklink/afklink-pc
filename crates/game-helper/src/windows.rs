//! The helper on Windows: its directory and token, the app's signal, the process snapshot, the
//! windows, the launch, the focus, and closing a hung game.

use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use windows::core::{BOOL, HSTRING, PCWSTR, PWSTR};
use windows::Wdk::System::SystemInformation::{NtQuerySystemInformation, SystemProcessInformation};
use windows::Win32::Foundation::{
    CloseHandle, FreeLibrary, SetLastError, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS,
    ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_FILES, ERROR_SUCCESS, FILETIME, HANDLE, HMODULE, HWND,
    LPARAM, RECT, WAIT_OBJECT_0, WAIT_TIMEOUT, WIN32_ERROR, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, IsValidSid, TokenElevation,
    TokenIntegrityLevel, TOKEN_ELEVATION, TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::LibraryLoader::{
    FindResourceW, LoadLibraryExW, LoadResource, LockResource, SizeofResource,
    LOAD_LIBRARY_AS_DATAFILE, LOAD_LIBRARY_AS_IMAGE_RESOURCE,
};
use windows::Win32::System::Registry::{
    RegGetValueW, HKEY, HKEY_LOCAL_MACHINE, HKEY_USERS, RRF_RT_REG_SZ,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, GetCurrentProcessId, GetExitCodeProcess, GetPriorityClass,
    GetProcessTimes, OpenEventW, OpenProcess, OpenProcessToken, QueryFullProcessImageNameW,
    SetPriorityClass, TerminateProcess, WaitForSingleObject, ABOVE_NORMAL_PRIORITY_CLASS,
    BELOW_NORMAL_PRIORITY_CLASS, HIGH_PRIORITY_CLASS, IDLE_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    SYNCHRONIZATION_SYNCHRONIZE,
};
use windows::Win32::System::WindowsProgramming::{
    SYSTEM_PROCESS_INFORMATION, SYSTEM_THREAD_INFORMATION,
};
use windows::Win32::UI::Accessibility::{CUIAutomation8, IUIAutomation, IUIAutomation2};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP,
    VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetForegroundWindow, GetGUIThreadInfo, GetWindow, GetWindowLongW,
    GetWindowTextW, GetWindowThreadProcessId, IsHungAppWindow, IsIconic, IsWindow, IsWindowVisible,
    PostMessageW, SetForegroundWindow, SetWindowPos, ShowWindowAsync, GUITHREADINFO,
    GUI_INMENUMODE, GUI_POPUPMENUMODE, GUI_SYSTEMMENUMODE, GWL_EXSTYLE, GW_HWNDPREV,
    HWND_NOTOPMOST, HWND_TOP, HWND_TOPMOST, RT_MANIFEST, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SW_RESTORE, WM_CLOSE, WS_EX_LAYERED, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
};

use crate::launch::{Start, Started};
use crate::log::{unix_ms, HelperLog, Level, Log};
use crate::record::{
    file_name, manifest_execution_level, manifest_text, read_games, run_level_for, same_path,
    LauncherEntry, Record, RunLevel,
};
use crate::supervisor::{
    all_suspended, candidate_of, choose_window, focus_ladder, front_allows, is_afklink, over_game,
    slow_tick, Above, Answer, Candidate, CloseRequest, ClosedWindow, Cover, Covering, Desktop,
    FocusOutcome, FocusSteps, Foreground, FrontProcess, GameProcess, GameWindow, HelperState,
    LaunchError, Lift, NotUndone, Observation, Rect, ShownWindow, Signal, StateFile, Supervisor,
    TerminateOutcome, POLL, STATE_FORMAT, TERMINATE_EXIT_CODE, UNASSIGNED_VK,
};
use crate::{RECORD_FILE, SIGNAL_NAME, STATE_FILE, STATE_REFRESH, USER_DIR};

/// Exit codes, for the task's history: the helper otherwise runs until the task stops it.
const EXIT_NO_DIRECTORY: i32 = 3;
const EXIT_NO_RECORD: i32 = 4;
const EXIT_NO_COM: i32 = 5;

/// After TerminateProcess the helper's tick waits at most this long for the exit code: Windows ends
/// a process asynchronously, usually within milliseconds; one stuck in the kernel is seen to go on
/// the following ticks.
const TERMINATE_WAIT: Duration = Duration::from_millis(500);

pub(crate) struct Handle(pub(crate) HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: each Handle owns one open kernel handle; a failed close leaves nothing to do.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

struct Com;
impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: paired on this thread with a successful CoInitializeEx.
        unsafe { CoUninitialize() };
    }
}

/// The token is elevated: the helper runs from a HIGHEST task (or UAC is off altogether).
fn token_elevated() -> Result<bool, String> {
    let mut token = HANDLE::default();
    // SAFETY: this process's own token, query access, a live output.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }
        .map_err(|e| format!("open the process token: {e}"))?;
    let token = Handle(token);
    let mut elevation = TOKEN_ELEVATION::default();
    let mut len = 0;
    // SAFETY: a TOKEN_ELEVATION-sized output for TokenElevation.
    unsafe {
        GetTokenInformation(
            token.0,
            TokenElevation,
            Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        )
    }
    .map_err(|e| format!("read the token's elevation: {e}"))?;
    Ok(elevation.TokenIsElevated != 0)
}

/// A process token's integrity level: the last sub-authority of its mandatory label's SID.
/// `process` needs `PROCESS_QUERY_LIMITED_INFORMATION`.
fn integrity_of(process: HANDLE) -> Result<u32, String> {
    let mut token = HANDLE::default();
    // SAFETY: an open process handle (or the current pseudo-handle), query access, a live output.
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }
        .map_err(|e| format!("open its token: {e}"))?;
    let token = Handle(token);
    // A TOKEN_MANDATORY_LABEL and the SID it points to (at most 68 bytes), 8-byte aligned.
    let mut buffer = [0u64; 16];
    let mut len = 0;
    // SAFETY: a writable buffer of the size given, aligned for TOKEN_MANDATORY_LABEL.
    unsafe {
        GetTokenInformation(
            token.0,
            TokenIntegrityLevel,
            Some(buffer.as_mut_ptr().cast()),
            size_of_val(&buffer) as u32,
            &mut len,
        )
    }
    .map_err(|e| format!("read its integrity level: {e}"))?;
    let size = size_of_val(&buffer);
    let written = len as usize;
    if written < size_of::<TOKEN_MANDATORY_LABEL>() || written > size {
        return Err(format!(
            "its integrity level came as {written} bytes (a label takes {}, the buffer {size})",
            size_of::<TOKEN_MANDATORY_LABEL>()
        ));
    }
    // SAFETY: `written` bytes at the start of the buffer are Windows' TOKEN_MANDATORY_LABEL —
    // checked above to be at least its size and within the buffer, which is 8-byte aligned for it.
    let sid = unsafe { (*buffer.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid };
    let start = buffer.as_ptr() as usize;
    let at = sid.0 as usize;
    if sid.0.is_null() || at < start || at >= start + written {
        return Err(format!(
            "its integrity label's SID is not inside what Windows wrote ({at:#x}, the buffer at \
             {start:#x}, {written} bytes)"
        ));
    }
    // SAFETY: a non-null pointer into the bytes Windows wrote, in the live buffer; IsValidSid
    // only reads the SID's header and sub-authorities, which Windows wrote there with it.
    if !unsafe { IsValidSid(sid) }.as_bool() {
        return Err("its integrity label's SID is not valid".to_string());
    }
    // SAFETY: a SID IsValidSid accepted, in the live buffer: its count and its sub-authorities
    // (indices below the count) are inside it.
    unsafe {
        let count = *GetSidSubAuthorityCount(sid);
        if count == 0 {
            return Err("its integrity label has no sub-authority".to_string());
        }
        Ok(*GetSidSubAuthority(sid, u32::from(count - 1)))
    }
}

fn process_integrity(pid: u32) -> Result<u32, String> {
    // SAFETY: only the limited query right, which OpenProcessToken accepts.
    let process = Handle(
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
            .map_err(|e| format!("not opened ({e})"))?,
    );
    integrity_of(process.0)
}

/// An integrity level as Windows names it, with its value.
fn integrity_name(rid: u32) -> String {
    let name = match rid {
        0x0000 => "untrusted",
        0x1000 => "low",
        0x2000 => "medium",
        0x2100 => "medium plus",
        0x3000 => "high",
        0x4000 => "system",
        0x5000 => "protected process",
        _ => "other",
    };
    format!("{name} ({rid:#x})")
}

/// The app's signal, opened and closed again on every tick: holding it would keep the object alive
/// after the app is gone, and the signal must fail closed.
fn read_signal() -> Signal {
    read_event(SIGNAL_NAME)
}

/// Whether the app names `window` of `pid` ([`crate::front_name`]).
pub(crate) fn front_named(pid: u32, window: usize) -> Result<bool, String> {
    name_exists(&crate::front_name(pid, window))
}

/// Whether an event of the app's exists under `name`: opened for SYNCHRONIZE and closed at once,
/// never waited on — a wait could consume another program's auto-reset event behind a redirected
/// name. Another kind of object under the name: not read.
fn name_exists(name: &str) -> Result<bool, String> {
    let name = HSTRING::from(name);
    // SAFETY: a named object in this session's namespace, opened for waiting only.
    match unsafe { OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, &name) } {
        Ok(handle) => {
            drop(Handle(handle));
            Ok(true)
        }
        Err(e) if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() => Ok(false),
        Err(e) => Err(e.to_string()),
    }
}

/// A named event of this session's `Local\` namespace, opened for waiting only and tested.
fn read_event(name: &str) -> Signal {
    // SAFETY: a named object in this session's namespace, opened for waiting only.
    match unsafe { OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, &HSTRING::from(name)) } {
        Ok(handle) => {
            let handle = Handle(handle);
            // SAFETY: a zero timeout on the handle just opened: a test, not a wait.
            match unsafe { WaitForSingleObject(handle.0, 0) } {
                WAIT_OBJECT_0 => Signal::Allowed,
                WAIT_TIMEOUT => Signal::NotSet,
                other => Signal::Unreadable(format!(
                    "wait answered {:#x}: {}",
                    other.0,
                    std::io::Error::last_os_error()
                )),
            }
        }
        Err(e) if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() => Signal::Absent,
        Err(e) => Signal::Unreadable(e.to_string()),
    }
}

/// A process priority class as Task Manager names it.
fn priority_name(class: u32) -> String {
    [
        (IDLE_PRIORITY_CLASS, "idle"),
        (BELOW_NORMAL_PRIORITY_CLASS, "below normal"),
        (NORMAL_PRIORITY_CLASS, "normal"),
        (ABOVE_NORMAL_PRIORITY_CLASS, "above normal"),
        (HIGH_PRIORITY_CLASS, "high"),
    ]
    .into_iter()
    .find(|(flag, _)| flag.0 == class)
    .map_or_else(|| format!("{class:#x}"), |(_, name)| name.to_string())
}

/// The helper's own priority class, said at its start — and raised to normal when it is below. The
/// setup registers its task at priority 5 (normal); at Task Scheduler's default, 7 (below normal),
/// the helper's ticks took 16–25 s under a full CPU, and the game it launched ran below normal too.
/// A task at 7 is an older setup's or one changed by hand (the app asks for the setup again over a
/// record without the priority).
fn note_priority(log: &mut impl Log) {
    // SAFETY: this process's own pseudo-handle, a read-only query.
    let class = unsafe { GetPriorityClass(GetCurrentProcess()) };
    if class == 0 {
        log.line(
            Level::Warn,
            &format!(
                "this process's priority class not read: {}",
                std::io::Error::last_os_error()
            ),
        );
        return;
    }
    if class != IDLE_PRIORITY_CLASS.0 && class != BELOW_NORMAL_PRIORITY_CLASS.0 {
        log.line(
            Level::Info,
            &format!("priority class {}", priority_name(class)),
        );
        return;
    }
    // SAFETY: this process's own pseudo-handle; raising a class to normal needs no privilege.
    match unsafe { SetPriorityClass(GetCurrentProcess(), NORMAL_PRIORITY_CLASS) } {
        Ok(()) => log.line(
            Level::Warn,
            &format!(
                "priority class {} (its task's priority is below normal): raised to normal, so \
                 ticks stay short on a loaded PC",
                priority_name(class)
            ),
        ),
        Err(e) => log.line(
            Level::Warn,
            &format!(
                "priority class {} (its task's priority is below normal) not raised to normal \
                 ({e}): ticks may take seconds on a loaded PC",
                priority_name(class)
            ),
        ),
    }
}

fn session_of(pid: u32) -> Result<u32, windows::core::Error> {
    let mut id = 0;
    // SAFETY: a query with a live output.
    unsafe { ProcessIdToSessionId(pid, &mut id) }?;
    Ok(id)
}

/// Why a process's path is not known.
enum Unknown {
    /// It ended in the meantime: skip it.
    Gone,
    /// It is there and cannot be read: maybe the game.
    Denied,
}

fn unknown(e: &windows::core::Error) -> Unknown {
    if e.code() == ERROR_ACCESS_DENIED.to_hresult() {
        Unknown::Denied
    } else {
        // ERROR_INVALID_PARAMETER (no such process) and the like: it is not there any more.
        Unknown::Gone
    }
}

fn process_path(pid: u32) -> Result<String, windows::core::Error> {
    // SAFETY: only the limited query right, which Windows grants for most processes.
    let process = Handle(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }?);
    image_path(process.0)
}

/// The full path of an open process's exe.
fn image_path(process: HANDLE) -> Result<String, windows::core::Error> {
    let mut buffer = vec![0u16; 32768];
    let mut len = buffer.len() as u32;
    // SAFETY: the buffer is writable for `len` characters; the caller keeps the process open.
    unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut len,
        )
    }?;
    Ok(String::from_utf16_lossy(&buffer[..len as usize]))
}

/// When an open process started, in 100 ns units since 1601.
fn started_at(process: HANDLE) -> Result<u64, windows::core::Error> {
    let (mut created, mut exited, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: four live outputs; the caller keeps the process open (limited query right).
    unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) }?;
    Ok((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
}

/// An ended process's exit code; `None` when it cannot be read.
fn exit_code(process: HANDLE) -> Option<u32> {
    let mut code = 0;
    // SAFETY: a live output; the caller keeps the process open.
    unsafe { GetExitCodeProcess(process, &mut code) }
        .ok()
        .map(|()| code)
}

fn text(buffer: &[u16]) -> String {
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..len])
}

/// A program loaded as data only, freed when dropped.
struct Module(HMODULE);

impl Drop for Module {
    fn drop(&mut self) {
        // SAFETY: loaded as a data file below; a failed free leaves nothing to do.
        let _ = unsafe { FreeLibrary(self.0) };
    }
}

/// The program's manifest (`RT_MANIFEST` #1, the one Windows reads when it starts the process),
/// read as data — nothing in the file runs. `Ok(None)`: it has none. The setup's own read.
fn read_manifest(exe: &str) -> Result<Option<String>, String> {
    // SAFETY: loaded as an image resource and data file only: no code, no imports, no DllMain.
    let module = Module(
        unsafe {
            LoadLibraryExW(
                &HSTRING::from(exe),
                None,
                LOAD_LIBRARY_AS_DATAFILE | LOAD_LIBRARY_AS_IMAGE_RESOURCE,
            )
        }
        .map_err(|e| e.to_string())?,
    );
    // SAFETY: MAKEINTRESOURCE(1) in the module just loaded.
    let found = unsafe { FindResourceW(Some(module.0), PCWSTR(1 as _), RT_MANIFEST) };
    if found.is_invalid() {
        return Ok(None);
    }
    // SAFETY: the resource found above, in the same module, which stays loaded until the end.
    let bytes = unsafe {
        let size = SizeofResource(Some(module.0), found) as usize;
        let data = LoadResource(Some(module.0), found).map_err(|e| e.to_string())?;
        let ptr = LockResource(data) as *const u8;
        if ptr.is_null() || size == 0 {
            return Ok(None);
        }
        std::slice::from_raw_parts(ptr, size).to_vec()
    };
    Ok(Some(manifest_text(&bytes)))
}

const LAYERS: &str = r"Software\Microsoft\Windows NT\CurrentVersion\AppCompatFlags\Layers";

/// The compatibility layers set for `exe` under `root\key`: `Ok(None)`, none.
fn layers_value(root: HKEY, key: &str, exe: &str) -> Result<Option<String>, String> {
    let (key, exe) = (HSTRING::from(key), HSTRING::from(exe));
    let mut bytes = 0u32;
    // SAFETY: a size query of one string value; no data written.
    let status = unsafe {
        RegGetValueW(
            root,
            &key,
            &exe,
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut bytes),
        )
    };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    if status != ERROR_SUCCESS {
        return Err(format!("RegGetValueW: {}", status.0));
    }
    let mut buffer = vec![0u16; (bytes as usize).div_ceil(2)];
    // SAFETY: the buffer is `bytes` long, as the size query said.
    let status = unsafe {
        RegGetValueW(
            root,
            &key,
            &exe,
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    };
    if status != ERROR_SUCCESS {
        return Err(format!("RegGetValueW: {}", status.0));
    }
    Ok(Some(text(&buffer)))
}

fn class_of(hwnd: HWND) -> String {
    let mut class = [0u16; 256];
    // SAFETY: a writable buffer of its own size.
    let len = unsafe { GetClassNameW(hwnd, &mut class) }.max(0) as usize;
    String::from_utf16_lossy(&class[..len.min(class.len())])
}

/// A window's title. For another process's window Windows reads it without a message to the
/// window: a hung one cannot hold the caller.
fn title_of(hwnd: HWND) -> String {
    let mut title = [0u16; 512];
    // SAFETY: a writable buffer of its own size.
    let len = unsafe { GetWindowTextW(hwnd, &mut title) }.max(0) as usize;
    String::from_utf16_lossy(&title[..len.min(title.len())])
}

fn pid_of(hwnd: HWND) -> (u32, u32) {
    let mut pid = 0;
    // SAFETY: a read-only query with a live output.
    let thread = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    (pid, thread)
}

struct Search<'a> {
    record: &'a Record,
    pids: &'a [u32],
    /// The game's launcher and the processes of its window exe: their windows of its class are
    /// candidates too, marked the launcher's; their other windows are not looked at.
    launcher: Option<&'a LauncherEntry>,
    launcher_pids: &'a [u32],
    /// Their visible windows of the bound class, in Windows' order: the game's window is chosen
    /// among them ([`choose_window`]).
    candidates: Vec<Candidate>,
    /// Their visible windows of another class, with their pid and class: what the game shows when
    /// its window is not up ([`Observation::shown`]).
    others: Vec<(HWND, u32, String)>,
}

unsafe extern "system" fn find_window(hwnd: HWND, data: LPARAM) -> BOOL {
    // SAFETY: EnumWindows is synchronous; `data` points to its caller's live Search.
    let search = unsafe { &mut *(data.0 as *mut Search<'_>) };
    let (pid, _) = pid_of(hwnd);
    let game = search.pids.contains(&pid);
    let of_launcher = search.launcher_pids.contains(&pid);
    // SAFETY: a read-only query.
    if !(game || of_launcher) || !unsafe { IsWindowVisible(hwnd) }.as_bool() {
        return BOOL(1);
    }
    let class = class_of(hwnd);
    match candidate_of(search.record, search.launcher, game, of_launcher, &class) {
        // Whether the app names it is asked after the walk.
        Some(launcher) => search.candidates.push(Candidate {
            window: hwnd.0 as usize,
            pid,
            named: Ok(false),
            launcher,
        }),
        None if game => search.others.push((hwnd, pid, class)),
        None => {}
    }
    BOOL(1)
}

/// The visible top-level windows of some processes: what a hung game's `WM_CLOSE` goes to.
struct Owned<'a> {
    pids: &'a [u32],
    found: Vec<(HWND, u32)>,
}

unsafe extern "system" fn list_owned(hwnd: HWND, data: LPARAM) -> BOOL {
    // SAFETY: EnumWindows is synchronous; `data` points to its caller's live Owned.
    let owned = unsafe { &mut *(data.0 as *mut Owned<'_>) };
    let (pid, _) = pid_of(hwnd);
    // SAFETY: a read-only query.
    if owned.pids.contains(&pid) && unsafe { IsWindowVisible(hwnd) }.as_bool() {
        owned.found.push((hwnd, pid));
    }
    BOOL(1)
}

struct WindowsDesktop {
    session: u32,
    automation: Option<IUIAutomation>,
    launched: Option<Started>,
    /// The game's processes whose integrity level has been said ([`Self::note_integrity`]).
    integrity_noted: Vec<u32>,
}

impl WindowsDesktop {
    /// The caller keeps this thread's COM apartment alive while the desktop lives. UI Automation
    /// that does not start leaves SetForegroundWindow as the only way, and says so.
    fn new(log: &mut impl Log) -> Result<Self, String> {
        // SAFETY: this process's own id.
        let session = session_of(unsafe { GetCurrentProcessId() })
            .map_err(|e| format!("this process's session: {e}"))?;
        let automation = match uia() {
            Ok(a) => Some(a),
            Err(e) => {
                log.line(
                    Level::Warn,
                    &format!(
                        "UI Automation unavailable ({e}): focus can only be tried with \
                         SetForegroundWindow"
                    ),
                );
                None
            }
        };
        Ok(Self {
            session,
            automation,
            launched: None,
            integrity_noted: Vec::new(),
        })
    }

    /// The integrity level of each of the game's processes about to be closed, once per process,
    /// beside the helper's own: a `WM_CLOSE` refused (UIPI) or a TerminateProcess denied is then
    /// told from the log. Kernel queries only — nothing waits on the game.
    fn note_integrity(&mut self, pids: &[u32], notes: &mut Vec<String>) {
        self.integrity_noted.retain(|pid| pids.contains(pid));
        let fresh: Vec<u32> = pids
            .iter()
            .copied()
            .filter(|pid| !self.integrity_noted.contains(pid))
            .collect();
        if fresh.is_empty() {
            return;
        }
        // SAFETY: this process's own pseudo-handle, which needs no closing.
        let own = integrity_of(unsafe { GetCurrentProcess() })
            .map_or_else(|e| format!("not read ({e})"), integrity_name);
        for pid in fresh {
            let game =
                process_integrity(pid).map_or_else(|e| format!("not read ({e})"), integrity_name);
            notes.push(format!(
                "integrity level of pid {pid}: {game}; of the helper: {own}"
            ));
            self.integrity_noted.push(pid);
        }
    }

    /// Wait up to `within` for a window of `pid` to be in front.
    fn front_within(pid: u32, within: Duration) -> bool {
        let until = Instant::now() + within;
        loop {
            // SAFETY: a read-only query.
            let front = unsafe { GetForegroundWindow() };
            if !front.is_invalid() && pid_of(front).0 == pid {
                return true;
            }
            if Instant::now() >= until {
                return false;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    /// One of the game's processes as it is now: in this session, its full path one of the record's
    /// two exes, and when it started. `Err`: why it is not (gone, another session or exe, unread).
    fn game_process(&self, record: &Record, pid: u32) -> Result<GameProcess, String> {
        match session_of(pid) {
            Ok(session) if session == self.session => {}
            Ok(session) => return Err(format!("in another Windows session ({session})")),
            Err(e) => return Err(format!("its session not read ({e})")),
        }
        // SAFETY: only the limited query right.
        let process = Handle(
            unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
                .map_err(|e| format!("not opened ({e})"))?,
        );
        let path = image_path(process.0).map_err(|e| format!("its path not read ({e})"))?;
        if !record.is_game_exe(&path) {
            return Err(format!("not the game's exe any more ({path})"));
        }
        let started = started_at(process.0).map_err(|e| format!("its start not read ({e})"))?;
        Ok(GameProcess { pid, path, started })
    }

    fn foreground(&self, game: &[u32]) -> Foreground {
        // SAFETY: a read-only query.
        let front = unsafe { GetForegroundWindow() };
        if front.is_invalid() {
            return Foreground::Nothing;
        }
        let (pid, thread) = pid_of(front);
        if pid == 0 {
            return Foreground::Nothing;
        }
        if game.contains(&pid) {
            return Foreground::Game;
        }
        let window = front.0 as usize;
        let exe = match process_path(pid) {
            Ok(path) => path,
            Err(e) => {
                return Foreground::Unreadable {
                    window,
                    error: e.to_string(),
                }
            }
        };
        let name = file_name(&exe).to_string();
        if is_afklink(&exe) {
            return Foreground::AfkLink { exe: name };
        }
        let mut info = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: a correctly sized output for the front window's thread.
        if unsafe { GetGUIThreadInfo(thread, &mut info) }.is_ok()
            && info.flags.0 & (GUI_INMENUMODE.0 | GUI_POPUPMENUMODE.0 | GUI_SYSTEMMENUMODE.0) != 0
        {
            return Foreground::Menu { exe: name };
        }
        Foreground::Other { window, exe: name }
    }
}

fn uia() -> Result<IUIAutomation, String> {
    // SAFETY: the in-process UI Automation client; COM is initialized on this thread.
    let automation: IUIAutomation =
        unsafe { CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER) }
            .map_err(|e| e.to_string())?;
    let bounded: IUIAutomation2 =
        windows::core::Interface::cast(&automation).map_err(|e| e.to_string())?;
    // SAFETY: only this client's timeouts: a hung game cannot hold the helper's loop.
    unsafe {
        bounded
            .SetConnectionTimeout(500)
            .map_err(|e| e.to_string())?;
        bounded
            .SetTransactionTimeout(500)
            .map_err(|e| e.to_string())?;
    }
    Ok(automation)
}

impl Desktop for WindowsDesktop {
    fn signal(&mut self) -> Signal {
        read_signal()
    }

    fn launch_signal(&mut self, index: usize) -> Signal {
        match name_exists(&crate::launch_name(index)) {
            Ok(true) => Signal::Allowed,
            Ok(false) => Signal::Absent,
            Err(e) => Signal::Unreadable(e),
        }
    }

    fn now(&mut self) -> Instant {
        Instant::now()
    }

    fn program_level(&mut self, sid: &str, exe: &str) -> Result<(RunLevel, String), String> {
        let manifest = read_manifest(exe).map_err(|e| format!("not read as a program: {e}"))?;
        let level = match &manifest {
            Some(text) => manifest_execution_level(text),
            None => Ok(None),
        };
        let mut layers = Vec::new();
        for (place, root, key) in [
            (
                "the owner's settings",
                HKEY_USERS,
                format!(r"{sid}\{LAYERS}"),
            ),
            (
                "the machine's settings",
                HKEY_LOCAL_MACHINE,
                LAYERS.to_string(),
            ),
        ] {
            let value = layers_value(root, &key, exe)
                .map_err(|e| format!("compatibility layers in {place} not read: {e}"))?;
            layers.extend(value.map(|v| (place.to_string(), v)));
        }
        Ok(run_level_for(
            level.as_ref().copied().map_err(String::as_str),
            &layers,
        ))
    }

    fn observe(
        &mut self,
        record: &Record,
        launcher: Option<&LauncherEntry>,
    ) -> Result<Observation, String> {
        let (launched_exit, launched_exit_note) =
            match self.launched.as_mut().map(|s| (s.id(), s.try_wait())) {
                None | Some((_, Ok(None))) => (None, None),
                Some((pid, Ok(Some((code, note))))) => {
                    self.launched = None;
                    (Some((pid, code)), note)
                }
                // Not known to have exited, nor to run: a look that failed; the process let go.
                Some((pid, Err(e))) => {
                    self.launched = None;
                    return Err(format!("the process the helper started (pid {pid}): {e}"));
                }
            };
        let names = [
            file_name(&record.launch_exe).to_lowercase(),
            file_name(&record.window_exe).to_lowercase(),
        ];
        let launcher_name = launcher.map(|l| file_name(&l.window_exe).to_lowercase());
        // SAFETY: a process snapshot; no process memory is read.
        let snapshot = Handle(
            unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }
                .map_err(|e| format!("process snapshot: {e}"))?,
        );
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut game_pids = Vec::new();
        let mut loader_pids = Vec::new();
        let mut unreadable = Vec::new();
        let mut launcher_pids = Vec::new();
        // SAFETY: a correctly sized entry and a live snapshot.
        let mut next = unsafe { Process32FirstW(snapshot.0, &mut entry) };
        loop {
            match next {
                Ok(()) => {}
                Err(e) if e.code() == ERROR_NO_MORE_FILES.to_hresult() => break,
                Err(e) => return Err(format!("process list: {e}")),
            }
            let pid = entry.th32ProcessID;
            let name = text(&entry.szExeFile).to_lowercase();
            let game_named = names.contains(&name);
            if game_named || launcher_name.as_ref() == Some(&name) {
                let path = session_of(pid)
                    .map_err(|e| unknown(&e))
                    .and_then(|session| {
                        if session == self.session {
                            process_path(pid).map(Some).map_err(|e| unknown(&e))
                        } else {
                            Ok(None)
                        }
                    });
                match path {
                    Ok(Some(path)) if record.is_game_exe(&path) => {
                        game_pids.push(pid);
                        if record.is_loader(&path) {
                            loader_pids.push(pid);
                        }
                    }
                    // Never the game's: only its windows are looked at.
                    Ok(Some(path)) if launcher.is_some_and(|l| l.is_window_exe(&path)) => {
                        launcher_pids.push(pid);
                    }
                    // Another session's, or the same name in another folder: not the game.
                    Ok(_) | Err(Unknown::Gone) => {}
                    Err(Unknown::Denied) if game_named => unreadable.push(pid),
                    // Named like the launcher only: its windows are not looked at.
                    Err(Unknown::Denied) => {}
                }
            }
            // SAFETY: as above.
            next = unsafe { Process32NextW(snapshot.0, &mut entry) };
        }
        game_pids.sort_unstable();
        loader_pids.sort_unstable();
        unreadable.sort_unstable();
        // SAFETY: a read-only query.
        let front = unsafe { GetForegroundWindow() };
        let mut search = Search {
            record,
            pids: &game_pids,
            launcher,
            launcher_pids: &launcher_pids,
            candidates: Vec::new(),
            others: Vec::new(),
        };
        // SAFETY: the callback reads windows and the live Search only.
        unsafe {
            EnumWindows(
                Some(find_window),
                LPARAM((&mut search as *mut Search<'_>) as isize),
            )
        }
        .map_err(|e| format!("window list: {e}"))?;
        for candidate in &mut search.candidates {
            candidate.named = front_named(candidate.pid, candidate.window);
        }
        let chosen = choose_window(&search.candidates, front.0 as usize, &game_pids);
        let window_pids: Vec<u32> = search
            .candidates
            .iter()
            .filter(|c| !c.launcher)
            .map(|c| c.pid)
            .collect();
        let game_window = |(id, pid): (usize, u32)| GameWindow {
            id,
            pid,
            // SAFETY: a read-only query.
            minimized: unsafe { IsIconic(HWND(id as *mut _)) }.as_bool(),
            launcher: false,
        };
        let window = chosen.window.map(game_window);
        let named = chosen.named.map(|w| GameWindow {
            launcher: chosen.launcher,
            ..game_window(w)
        });
        // Titles only while the game's window is not up: then they are what the log says of it.
        let mut shown: Vec<ShownWindow> = if window.is_none() {
            search
                .others
                .into_iter()
                .map(|(hwnd, pid, class)| ShownWindow {
                    pid,
                    window: hwnd.0 as usize,
                    class,
                    title: title_of(hwnd),
                })
                .collect()
        } else {
            Vec::new()
        };
        shown.sort_by_key(|w| (w.pid, w.window));
        let foreground = self.foreground(&chosen.front_pids);
        Ok(Observation {
            game_pids,
            loader_pids,
            unreadable,
            window,
            foreground,
            named,
            naming: chosen.naming,
            window_pids,
            launched_exit,
            launched_exit_note,
            shown,
        })
    }

    fn close_windows(&mut self, record: &Record, pids: &[u32]) -> CloseRequest {
        let mut request = CloseRequest::default();
        for &pid in pids {
            match self.game_process(record, pid) {
                Ok(process) => request.processes.push(process),
                Err(why) => request.skipped.push((pid, why)),
            }
        }
        let confirmed: Vec<u32> = request.processes.iter().map(|p| p.pid).collect();
        if confirmed.is_empty() {
            return request;
        }
        self.note_integrity(&confirmed, &mut request.notes);
        let mut owned = Owned {
            pids: &confirmed,
            found: Vec::new(),
        };
        // SAFETY: the callback reads windows into the live Owned only.
        if let Err(e) = unsafe {
            EnumWindows(
                Some(list_owned),
                LPARAM((&mut owned as *mut Owned<'_>) as isize),
            )
        } {
            request.windows_error = Some(e.to_string());
        }
        for (hwnd, pid) in owned.found {
            let class = class_of(hwnd);
            let title = title_of(hwnd);
            // The supervisor read the signal right before this call; the processes and windows
            // were checked since, which a loaded PC can make slow: read again before each message.
            let signal = read_signal();
            // Handles are reused: still that process's window right before the message.
            let (owner, thread) = pid_of(hwnd);
            let posted = if signal != Signal::Allowed {
                Err(format!(
                    "the app's signal went off right before it: {}",
                    signal.describe()
                ))
            } else if owner == pid {
                // SAFETY: a message posted, not sent, to a window of the game's process just
                // checked: a hung window cannot hold the helper. WM_CLOSE is what its close
                // button does — the game decides.
                unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) }.map_err(|e| {
                    // Why it may be refused, for the next report: whose thread the window is, and
                    // whether Windows takes it for hung (a read of its state, no message to it).
                    // SAFETY: a read-only query.
                    let hung = unsafe { IsHungAppWindow(hwnd) }.as_bool();
                    format!(
                        "{e}; the window's thread {thread} of pid {owner}, IsHungAppWindow: {}",
                        if hung { "yes" } else { "no" }
                    )
                })
            } else {
                Err("the window was gone before the message".to_string())
            };
            request.windows.push(ClosedWindow {
                pid,
                window: hwnd.0 as usize,
                class,
                title,
                posted,
            });
        }
        request
    }

    fn terminate(&mut self, record: &Record, process: &GameProcess) -> TerminateOutcome {
        let pid = process.pid;
        // SAFETY: the rights to end, read and wait for this one process — used only after the
        // checks below, on this same handle: while it is open, its id names no other process.
        let handle = match unsafe {
            OpenProcess(
                PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                false,
                pid,
            )
        } {
            Ok(handle) => Handle(handle),
            // Refused the right to end it. Still the same process: a refusal; else it is gone.
            Err(e) if e.code() == ERROR_ACCESS_DENIED.to_hresult() => {
                return match self.game_process(record, pid) {
                    Ok(now) if now.started == process.started => {
                        TerminateOutcome::Denied(e.to_string())
                    }
                    Ok(now) => TerminateOutcome::NotTheGame(format!(
                        "its id is another process's now ({})",
                        now.path
                    )),
                    Err(why) => TerminateOutcome::NotTheGame(why),
                };
            }
            Err(e) => return TerminateOutcome::NotTheGame(format!("not there any more ({e})")),
        };
        match session_of(pid) {
            Ok(session) if session == self.session => {}
            Ok(session) => {
                return TerminateOutcome::NotTheGame(format!(
                    "in another Windows session ({session})"
                ))
            }
            Err(e) => return TerminateOutcome::NotTheGame(format!("its session not read ({e})")),
        }
        match image_path(handle.0) {
            Ok(path) if same_path(&path, &process.path) && record.is_game_exe(&path) => {}
            Ok(path) => {
                return TerminateOutcome::NotTheGame(format!("another exe now ({path})"));
            }
            Err(e) => return TerminateOutcome::NotTheGame(format!("its path not read ({e})")),
        }
        match started_at(handle.0) {
            Ok(started) if started == process.started => {}
            Ok(_) => {
                return TerminateOutcome::NotTheGame(
                    "its id is another process's now (another start time)".to_string(),
                )
            }
            Err(e) => return TerminateOutcome::NotTheGame(format!("its start not read ({e})")),
        }
        // SAFETY: a zero-timeout test on our own handle.
        if unsafe { WaitForSingleObject(handle.0, 0) } == WAIT_OBJECT_0 {
            return TerminateOutcome::AlreadyEnded(exit_code(handle.0));
        }
        // SAFETY: the game's own process, checked on this very handle just above.
        if let Err(e) = unsafe { TerminateProcess(handle.0, TERMINATE_EXIT_CODE) } {
            return if e.code() == ERROR_ACCESS_DENIED.to_hresult() {
                TerminateOutcome::Denied(e.to_string())
            } else {
                TerminateOutcome::Failed(e.to_string())
            };
        }
        // SAFETY: a short wait on our own handle: the tick is held at most this long.
        match unsafe { WaitForSingleObject(handle.0, TERMINATE_WAIT.as_millis() as u32) } {
            WAIT_OBJECT_0 => TerminateOutcome::Ended(exit_code(handle.0)),
            _ => TerminateOutcome::Requested,
        }
    }

    fn launch(&mut self, exe: &str, how: Start, log: &mut impl Log) -> Result<u32, LaunchError> {
        let started = crate::launch::start(exe, how, log)?;
        let pid = started.id();
        self.launched = Some(started);
        Ok(pid)
    }

    fn focus(
        &mut self,
        record: &Record,
        launcher: Option<&LauncherEntry>,
        window: GameWindow,
    ) -> FocusOutcome {
        let refused = |detail: String| FocusOutcome {
            method: None,
            detail,
        };
        let hwnd = match self.still_game(record, launcher, window) {
            Ok(hwnd) => hwnd,
            Err(why) => return refused(why),
        };
        let pid = window.pid;
        // The window in front is still one focus is asked from — the game's own process only to
        // restore its minimized window.
        if let Err(why) = front_allows(&self.foreground(&[pid]), window.minimized) {
            return refused(format!("not tried: {why}"));
        }
        // SAFETY: a read-only query.
        let front = unsafe { GetForegroundWindow() };
        let mut steps = Steps {
            automation: self.automation.as_ref(),
            hwnd,
            pid,
            minimized: window.minimized,
            front,
        };
        focus_ladder(&mut steps, Vec::new())
    }

    fn describe_front(&mut self, window: usize) -> String {
        describe_window(HWND(window as *mut _))
    }

    fn covering(&mut self, window: GameWindow, game_pids: &[u32]) -> Result<Covering, String> {
        let game = HWND(window.id as *mut _);
        let frame = frame_of(game)?;
        let mut covering = Covering {
            game_topmost: topmost(game),
            game_area: frame.area(),
            ..Covering::default()
        };
        // The game's window's own process too, should the list of its processes lag.
        let mut pids = game_pids.to_vec();
        pids.push(window.pid);
        let mut at = game;
        for _ in 0..ABOVE_MAX {
            // SAFETY: clears this thread's last error, so the end of the list tells itself from a
            // failure.
            unsafe { SetLastError(WIN32_ERROR(0)) };
            // SAFETY: read-only queries, none of which waits on a window's thread; a window gone
            // meanwhile answers no, or nothing.
            at = match unsafe { GetWindow(at, GW_HWNDPREV) } {
                Ok(next) => next,
                Err(e) if e.code().is_ok() => return Ok(covering),
                Err(e) => {
                    covering.stopped = Some(format!("GetWindow: {e}"));
                    return Ok(covering);
                }
            };
            // SAFETY: as above.
            if !unsafe { IsWindowVisible(at) }.as_bool() {
                continue;
            }
            let style = ex_style(at);
            let click_through = WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0;
            let above = Above {
                pid: pid_of(at).0,
                visible: true,
                // Not read: taken as shown, as a window not under DWM is.
                cloaked: cloaked(at).is_ok_and(|v| v != 0),
                click_through: style & click_through == click_through,
                // Not read: not over the game.
                overlap: frame_of(at).map_or(0, |r| frame.overlap(r)),
            };
            if !over_game(&above, &pids) {
                continue;
            }
            let exe = process_path(above.pid);
            let topmost = style & WS_EX_TOPMOST.0 != 0;
            if topmost && exe.as_ref().is_ok_and(|p| is_afklink(p)) {
                covering.ours_on_top = true;
                continue;
            }
            covering.covers.push(Cover {
                window: at.0 as usize,
                pid: above.pid,
                exe: exe.map_or_else(
                    |e| format!("an exe not read ({e})"),
                    |p| file_name(&p).to_string(),
                ),
                class: class_of(at),
                topmost,
                overlap: above.overlap,
            });
        }
        covering.stopped = Some(format!("more than {ABOVE_MAX} windows above the game"));
        Ok(covering)
    }

    fn raise(&mut self, record: &Record, window: GameWindow, lift: Lift) -> Result<(), String> {
        let after = match lift {
            Lift::Top => HWND_TOP,
            Lift::Topmost => HWND_TOPMOST,
        };
        self.place(record, window, after, lift.call())
    }

    fn unpin(&mut self, record: &Record, window: GameWindow) -> Result<String, NotUndone> {
        self.still_game(record, None, window)
            .map_err(NotUndone::Gone)?;
        let notopmost = "SetWindowPos HWND_NOTOPMOST";
        // SAFETY: a read-only query.
        let front = unsafe { GetForegroundWindow() };
        let (front_pid, _) = pid_of(front);
        // Another program's window in front, not always on top and not the desktop or the shell:
        // the person may have just brought it forward, and HWND_NOTOPMOST would put the game above
        // it. Right below it instead (placed after a window not always on top, the game stops
        // being always on top).
        let class = class_of(front);
        if front_pid == 0
            || front_pid == window.pid
            || topmost(front)
            || SHELL_CLASSES.contains(&class.as_str())
        {
            return self
                .place(record, window, HWND_NOTOPMOST, notopmost)
                .map(|()| notopmost.to_string())
                .map_err(NotUndone::Refused);
        }
        let below = format!(
            "SetWindowPos right below the window in front ({:#x}, pid {front_pid}, \
             class {class:?})",
            front.0 as usize
        );
        match self.place(record, window, front, &below) {
            Ok(()) => Ok(below),
            Err(refused) => self
                .place(record, window, HWND_NOTOPMOST, notopmost)
                .map(|()| format!("{notopmost}, as {refused}"))
                .map_err(NotUndone::Refused),
        }
    }
}

impl WindowsDesktop {
    /// The game's window, checked first to be the game's still, put after `after` in the z-order
    /// (`HWND_TOP`, `HWND_TOPMOST`, `HWND_NOTOPMOST`) — its place only: no move, no size, no
    /// activation. Asynchronous: the request is posted to the game's thread, so a hung game cannot
    /// hold the helper. No other window is touched.
    fn place(
        &self,
        record: &Record,
        window: GameWindow,
        after: HWND,
        call: &str,
    ) -> Result<(), String> {
        let hwnd = self.still_game(record, None, window)?;
        // SAFETY: the game's own, just checked, window; flags as above.
        unsafe {
            SetWindowPos(
                hwnd,
                Some(after),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
            )
        }
        .map_err(|e| format!("{call} refused: {e} (code {:#x})", e.code().0))
    }

    /// Handles are reused: the game's window checked to be still the game's right before an action
    /// on it — the same process, in this session, one of the record's exes, the bound class; a
    /// launcher's window ([`GameWindow::launcher`]), `launcher`'s window exe and class — none given
    /// (raising, pinning), never.
    fn still_game(
        &self,
        record: &Record,
        launcher: Option<&LauncherEntry>,
        window: GameWindow,
    ) -> Result<HWND, String> {
        let hwnd = HWND(window.id as *mut _);
        // SAFETY: read-only queries.
        if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
            return Err("the game's window closed before the try".into());
        }
        let (pid, _) = pid_of(hwnd);
        if pid != window.pid {
            return Err(format!(
                "the window is another process's now (pid {pid}, the game's {})",
                window.pid
            ));
        }
        let path = || process_path(pid);
        let class = || class_of(hwnd);
        let still_game = session_of(pid).is_ok_and(|s| s == self.session)
            && match (window.launcher, launcher) {
                (false, _) => {
                    path().is_ok_and(|p| record.is_game_exe(&p)) && record.class_matches(&class())
                }
                (true, Some(l)) => {
                    path().is_ok_and(|p| l.is_window_exe(&p)) && l.class_matches(&class())
                }
                (true, None) => false,
            };
        if !still_game {
            return Err("the window is not the game's any more".into());
        }
        Ok(hwnd)
    }
}

/// The most windows walked above the game's ([`Desktop::covering`]): a bound on a z-order that
/// keeps changing under the walk.
const ABOVE_MAX: u32 = 1024;

/// A window's extended style (`GWL_EXSTYLE`): read without a message to the window.
fn ex_style(hwnd: HWND) -> u32 {
    // SAFETY: a read-only query; 0 for a gone window.
    unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 }
}

/// A window's frame on screen as it is drawn (`DWMWA_EXTENDED_FRAME_BOUNDS`: without the invisible
/// resize borders). Not read: the window is taken as over nothing.
fn frame_of(hwnd: HWND) -> Result<Rect, String> {
    let mut rect = RECT::default();
    // SAFETY: a RECT output of the size given.
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut rect as *mut RECT).cast(),
            size_of::<RECT>() as u32,
        )
    }
    .map_err(|e| format!("frame not read ({e})"))?;
    Ok(Rect {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    })
}

/// `WS_EX_TOPMOST`: always on top.
fn topmost(hwnd: HWND) -> bool {
    ex_style(hwnd) & WS_EX_TOPMOST.0 != 0
}

/// The desktop and the shell's taskbars: a window in front of these is not one the person brought
/// forward over the game.
const SHELL_CLASSES: [&str; 4] = [
    "Progman",
    "WorkerW",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
];

/// The focus ladder's steps on the game's window, checked by the caller right before
/// ([`WindowsDesktop::focus`]). Each step is one call and a wait of at most 250 ms.
struct Steps<'a> {
    automation: Option<&'a IUIAutomation>,
    hwnd: HWND,
    pid: u32,
    minimized: bool,
    /// The window in front when the ladder began.
    front: HWND,
}

impl FocusSteps for Steps<'_> {
    fn still(&mut self) -> Result<(), String> {
        let signal = read_signal();
        if signal != Signal::Allowed {
            return Err(format!("the app's signal went off: {}", signal.describe()));
        }
        // SAFETY: a read-only query.
        let now = unsafe { GetForegroundWindow() };
        if now != self.front {
            return Err(format!(
                "another window has the front now ({:#x}, was {:#x})",
                now.0 as usize, self.front.0 as usize
            ));
        }
        Ok(())
    }

    fn restore(&mut self) -> Option<String> {
        if !self.minimized {
            return None;
        }
        // SAFETY: restore the game's own, just checked, window; no input is synthesized.
        let was_visible = unsafe { ShowWindowAsync(self.hwnd, SW_RESTORE) }.as_bool();
        Some(format!("restored (ShowWindowAsync={was_visible})"))
    }

    fn set_foreground(&mut self) -> Answer {
        // SAFETY: activate the game's window. No input queue attached, no foreground lock changed:
        // Windows grants it or refuses (and flashes the taskbar button).
        let granted = unsafe { SetForegroundWindow(self.hwnd) }.as_bool();
        Answer {
            granted,
            in_front: WindowsDesktop::front_within(self.pid, Duration::from_millis(150)),
        }
    }

    fn unassigned_key(&mut self) -> Result<bool, String> {
        unassigned_key()
    }

    fn front_process(&mut self) -> Result<Option<FrontProcess>, String> {
        // SAFETY: a read-only query.
        let front = unsafe { GetForegroundWindow() };
        if front.is_invalid() {
            return Ok(None);
        }
        let (pid, _) = pid_of(front);
        if pid == 0 {
            return Ok(None);
        }
        let (suspended_threads, threads) = thread_states(pid)?;
        let exe = process_path(pid).map_or_else(
            |e| format!("exe not read ({e})"),
            |p| file_name(&p).to_string(),
        );
        Ok(Some(FrontProcess {
            pid,
            exe,
            suspended_threads,
            threads,
        }))
    }

    fn uia_set_focus(&mut self) -> Option<Result<bool, String>> {
        let automation = self.automation?;
        // SAFETY: UI Automation's own focus call on the checked window, with the client's bounded
        // timeouts.
        let set = unsafe { automation.ElementFromHandle(self.hwnd) }
            .and_then(|element| unsafe { element.SetFocus() });
        Some(match set {
            Ok(()) => Ok(WindowsDesktop::front_within(
                self.pid,
                Duration::from_millis(250),
            )),
            Err(e) => Err(e.to_string()),
        })
    }
}

/// `dwExtraInfo` of the helper's one key, so a hook reading it can tell it from the person's:
/// «AFKH». Windows marks it injected (`LLKHF_INJECTED`) all the same.
const HELPER_INPUT_TAG: usize = 0x4146_4B48;

/// One keyboard input of [`UNASSIGNED_VK`]: by virtual key only — no scan code, so no physical
/// key's code is sent — tagged [`HELPER_INPUT_TAG`].
fn unassigned_input(flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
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
    }
}

/// [`UNASSIGNED_VK`] down and up in one SendInput. The helper's only input, ever: Windows hands
/// the front over to the process that received the last input event, and this makes the helper
/// that process. Only the press in: the release once more (`Ok(true)`); that not in either, the key
/// stays down in Windows' key state until the next key-up (said in the `Err`).
fn unassigned_key() -> Result<bool, String> {
    let both = [
        unassigned_input(KEYBD_EVENT_FLAGS(0)),
        unassigned_input(KEYEVENTF_KEYUP),
    ];
    // SAFETY: two well-formed keyboard inputs of the size given.
    let sent = unsafe { SendInput(&both, size_of::<INPUT>() as i32) };
    if sent as usize == both.len() {
        return Ok(false);
    }
    let error = windows::core::Error::from_thread();
    if sent == 1 {
        // SAFETY: one well-formed keyboard input of the size given.
        let again = unsafe { SendInput(&both[1..], size_of::<INPUT>() as i32) };
        if again == 1 {
            return Ok(true);
        }
        return Err(format!(
            "SendInput inserted 1 of 2 events ({error}), and the release once more did not go in \
             ({}): the key stays down until the next key-up",
            windows::core::Error::from_thread()
        ));
    }
    Err(format!("SendInput inserted {sent} of 2 events ({error})"))
}

/// `NtQuerySystemInformation` answers this when the buffer is too small (the list grew).
const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004_u32 as i32;
/// `KTHREAD_STATE::Waiting`.
const THREAD_WAITING: u32 = 5;
/// `KWAIT_REASON::Suspended` and `WrSuspended` (the same wait, entered from user mode). .NET's
/// `ProcessThread.WaitReason` reads both as `Suspended`
/// (dotnet/runtime, `ProcessManager.Windows.cs`, `GetThreadWaitReason`: `case 5: case 12`).
const WAIT_SUSPENDED: [u32; 2] = [5, 12];

/// Whether one thread waits suspended.
fn waits_suspended(thread: &SYSTEM_THREAD_INFORMATION) -> bool {
    thread.ThreadState == THREAD_WAITING && WAIT_SUSPENDED.contains(&thread.WaitReason)
}
/// The process list is never read into more than this (a PC with thousands of threads needs a few
/// megabytes).
const PROCESS_LIST_MAX: usize = 64 << 20;

/// How many of a process's threads wait suspended, and how many it has: suspended — frozen by
/// Windows' process lifetime manager, as a Start or Search host in the background is — when all
/// are. One `NtQuerySystemInformation(SystemProcessInformation)`: a copy of the process and thread
/// list the kernel keeps (some hundred kilobytes, about a millisecond), nothing opened, no message
/// to anyone, so a suspended or hung process cannot hold the caller.
fn thread_states(pid: u32) -> Result<(u32, u32), String> {
    let mut words = vec![0u64; 64 * 1024];
    for _ in 0..4 {
        let bytes = words.len() * 8;
        let mut needed = 0u32;
        // SAFETY: the buffer is writable for `bytes` and 8-byte aligned.
        let status = unsafe {
            NtQuerySystemInformation(
                SystemProcessInformation,
                words.as_mut_ptr().cast(),
                u32::try_from(bytes).unwrap_or(u32::MAX),
                &mut needed,
            )
        };
        if status.0 == STATUS_INFO_LENGTH_MISMATCH {
            let want = (needed as usize).max(bytes * 2) + 64 * 1024;
            if want > PROCESS_LIST_MAX {
                return Err(format!("the process list needs {want} bytes"));
            }
            words = vec![0u64; want.div_ceil(8)];
            continue;
        }
        if status.0 < 0 {
            return Err(format!(
                "NtQuerySystemInformation: {:#010x}",
                status.0 as u32
            ));
        }
        // SAFETY: the u64 buffer seen as the bytes the call wrote.
        let list =
            unsafe { std::slice::from_raw_parts(words.as_ptr().cast::<u8>(), words.len() * 8) };
        let filled = (needed as usize).min(list.len());
        return threads_of(&list[..filled], pid);
    }
    Err("the process list kept growing".into())
}

/// One process's threads in a `SystemProcessInformation` list: (waiting suspended, all).
fn threads_of(list: &[u8], pid: u32) -> Result<(u32, u32), String> {
    let process_size = size_of::<SYSTEM_PROCESS_INFORMATION>();
    let thread_size = size_of::<SYSTEM_THREAD_INFORMATION>();
    let mut at = 0usize;
    loop {
        let Some(end) = at.checked_add(process_size).filter(|&e| e <= list.len()) else {
            return Err("the process list ends inside an entry".into());
        };
        // SAFETY: `at..end` lies in the list (checked); read unaligned, a copy.
        let process = unsafe {
            list[at..end]
                .as_ptr()
                .cast::<SYSTEM_PROCESS_INFORMATION>()
                .read_unaligned()
        };
        if process.UniqueProcessId.0 as usize == pid as usize {
            let mut suspended = 0u32;
            for i in 0..process.NumberOfThreads as usize {
                let from = end + i * thread_size;
                let Some(to) = from.checked_add(thread_size).filter(|&t| t <= list.len()) else {
                    return Err("the thread list ends inside an entry".into());
                };
                // SAFETY: `from..to` lies in the list (checked); read unaligned, a copy.
                let thread = unsafe {
                    list[from..to]
                        .as_ptr()
                        .cast::<SYSTEM_THREAD_INFORMATION>()
                        .read_unaligned()
                };
                if waits_suspended(&thread) {
                    suspended += 1;
                }
            }
            return Ok((suspended, process.NumberOfThreads));
        }
        if process.NextEntryOffset == 0 {
            return Err(format!("pid {pid} is not in the process list (it ended)"));
        }
        at += process.NextEntryOffset as usize;
    }
}

/// `DWMWA_CLOAKED`: 0 shown; 1 cloaked by its app, 2 by the shell, 4 inherited from its owner.
fn cloaked(hwnd: HWND) -> Result<u32, String> {
    let mut value = 0u32;
    // SAFETY: a u32 output of the size given; any window handle may be asked about.
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&mut value as *mut u32).cast(),
            size_of::<u32>() as u32,
        )
    }
    .map(|()| value)
    .map_err(|e| e.to_string())
}

/// The window in front, for the log: what tells a cloaked Start or Search window of a suspended
/// process (the field's stuck case) from an ordinary one. Reads only; nothing waits on the window.
fn describe_window(hwnd: HWND) -> String {
    let (pid, _) = pid_of(hwnd);
    // SAFETY: a read-only query.
    let visible = unsafe { IsWindowVisible(hwnd) }.as_bool();
    let cloak = cloaked(hwnd).map_or_else(|e| format!("not read ({e})"), |v| v.to_string());
    let suspended = if pid == 0 {
        "not read (the window is gone)".to_owned()
    } else {
        match thread_states(pid) {
            Ok((s, n)) if all_suspended(s, n) => format!("yes ({s}/{n} threads)"),
            Ok((s, n)) => format!("no ({s}/{n} threads)"),
            Err(e) => format!("not read ({e})"),
        }
    };
    format!(
        "window {:#x} class {}, visible {}, DWMWA_CLOAKED {cloak}, process {pid} suspended \
         {suspended}",
        hwnd.0 as usize,
        class_of(hwnd),
        if visible { "yes" } else { "no" }
    )
}

/// The directory the helper writes in: its install directory when it runs elevated (only
/// administrators write there), else `user\` beside it, which the setup made writable for the
/// owner — a helper without rights cannot write into Program Files, and an elevated one never
/// writes where the owner's other programs could.
fn data_dir(install: &Path, elevated: bool) -> PathBuf {
    if elevated {
        install.to_path_buf()
    } else {
        install.join(USER_DIR)
    }
}

/// Where the helper writes, and whether it counts itself elevated there: by its token; when the
/// token cannot be read, by the run level the record gives its task (HIGHEST → the install
/// directory, the only one such an installation has; LUA → `user\`). With neither, `user\`, where
/// an unelevated helper writes. The third value is the line that says so in the log, when the
/// token was not read.
fn data_place(
    install: &Path,
    token: &Result<bool, String>,
    record_level: Option<RunLevel>,
) -> (PathBuf, bool, Option<String>) {
    match (token, record_level) {
        (Ok(elevated), _) => (data_dir(install, *elevated), *elevated, None),
        (Err(e), Some(level)) => {
            let elevated = level == RunLevel::Highest;
            let dir = data_dir(install, elevated);
            let why = format!(
                "the token's elevation not read ({e}): writes in {} by the record's run level {}",
                dir.display(),
                level.as_str()
            );
            (dir, elevated, Some(why))
        }
        (Err(e), None) => {
            let dir = data_dir(install, false);
            let why = format!(
                "the token's elevation not read ({e}) and no readable record: writes in {}, where \
                 a helper without rights would",
                dir.display()
            );
            (dir, false, Some(why))
        }
    }
}

/// A state file (`file`: [`crate::state_file`]), through a temporary file. A state that cannot be
/// serialized writes no file — an empty one would read as a broken state — and comes back as the
/// error the caller logs.
fn write_state(dir: &Path, file: &str, state: &StateFile) -> std::io::Result<()> {
    let bytes = serde_json::to_vec_pretty(state)
        .map_err(|e| std::io::Error::other(format!("the state not serialized: {e}")))?;
    let tmp = dir.join(format!("{file}.tmp"));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, dir.join(file))
}

/// The state file the helper's last run left in `dir`: `Ok(None)` when there is none (the first
/// start after a setup, which removes it).
fn previous_state(dir: &Path, file: &str) -> Result<Option<StateFile>, String> {
    match std::fs::read(dir.join(file)) {
        Ok(bytes) => StateFile::parse(&bytes).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{file} not read: {e}")),
    }
}

/// One game the helper serves, and what is kept to write its state.
struct Game {
    supervisor: Supervisor,
    desktop: WindowsDesktop,
    file: String,
    /// `game <index>: ` before its lines, with several games.
    tag: String,
    last_write: Option<Instant>,
    write_failed: bool,
}

/// A log that puts a game's tag before each line.
struct Tagged<'a, L>(&'a mut L, &'a str);

impl<L: Log> Log for Tagged<'_, L> {
    fn line(&mut self, level: Level, message: &str) {
        self.0.line(level, &format!("{}{message}", self.1));
    }
}

fn state_only(state: HelperState, reason: &str, elevated: bool) -> StateFile {
    let now = unix_ms(SystemTime::now());
    StateFile {
        format: STATE_FORMAT,
        state,
        reason: reason.to_string(),
        since_ms: now,
        updated_ms: now,
        pid: std::process::id(),
        elevated,
        launches: 0,
        failed_starts: 0,
        focus_set_foreground: 0,
        focus_uia: 0,
        focus_refused: 0,
        launch_pending: false,
        failed_launch_since_ms: None,
    }
}

pub(crate) fn run() -> i32 {
    let Some(install) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
    else {
        return EXIT_NO_DIRECTORY;
    };
    // The record first — it is in the install directory, which everyone reads: when the token
    // cannot be read, its run level says where this helper can write (a HIGHEST installation has
    // no `user\`, so guessing «unelevated» would leave it without a log and a state).
    let record = std::fs::read(install.join(RECORD_FILE))
        .map_err(|e| format!("{RECORD_FILE} not read: {e}"))
        .and_then(|bytes| read_games(&bytes));
    let token = token_elevated();
    // The task's level: the highest any game, or its launcher, needs.
    let level = record
        .as_ref()
        .ok()
        .and_then(|games| games.first().map(|g| g.task));
    let (dir, elevated, place_note) = data_place(&install, &token, level);
    let mut log = HelperLog::new(&dir);
    log.line(
        Level::Info,
        &format!(
            "started: pid {}, version {}, revision {}, elevated {}, exe dir {}, writes in {}",
            std::process::id(),
            env!("CARGO_PKG_VERSION"),
            crate::HELPER_REVISION,
            match &token {
                Ok(elevated) => elevated.to_string(),
                Err(_) => format!("unknown (taken as {elevated})"),
            },
            install.display(),
            dir.display()
        ),
    );
    if let Some(note) = place_note {
        log.line(Level::Warn, &note);
    }
    // One helper per Windows session (the task's IgnoreNew covers the task; this covers the exe
    // started by hand). Held until the process ends.
    // SAFETY: a session-local named mutex with default security, owned by this process.
    let _instance = match unsafe {
        CreateMutexW(
            None,
            false,
            &HSTRING::from(r"Local\AFKLink.GameHelper.Instance"),
        )
    } {
        Ok(handle) => {
            let existed = std::io::Error::last_os_error().raw_os_error()
                == Some(ERROR_ALREADY_EXISTS.0 as i32);
            let handle = Handle(handle);
            if existed {
                log.line(
                    Level::Info,
                    "another helper runs in this Windows session: this one exits",
                );
                return 0;
            }
            Some(handle)
        }
        Err(e) => {
            log.line(
                Level::Warn,
                &format!("single-instance lock not taken ({e}); running without it"),
            );
            None
        }
    };
    note_priority(&mut log);
    let served = match record {
        Ok(served) => served,
        Err(e) => {
            log.line(
                Level::Error,
                &format!("{e}: nothing can be launched; the owner has to confirm the setup again"),
            );
            let state = state_only(HelperState::NeedsSetup, &e, elevated);
            if let Err(e) = write_state(&dir, STATE_FILE, &state) {
                log.line(Level::Warn, &format!("{STATE_FILE} not written: {e}"));
            }
            return EXIT_NO_RECORD;
        }
    };
    // SAFETY: COM for this thread, paired with Com's drop.
    if let Err(e) = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok() {
        log.line(Level::Error, &format!("COM not initialized: {e}"));
        return EXIT_NO_COM;
    }
    let _com = Com;
    let alone = crate::record::alone(&served);
    let mut games = Vec::new();
    for game in served {
        let tag = format!("game {}: ", game.index);
        let mut log = Tagged(&mut log, &tag);
        let record = &game.record;
        log.line(
            Level::Info,
            &format!(
                "record: launch {}, game window {} with class {}, run level {} ({}), written at {} \
                 ms{}",
                record.launch_exe,
                record.window_exe,
                record.window_class,
                record.run_level.as_str(),
                record.run_level_why,
                record.written_ms,
                match &game.launches {
                    Ok(()) => format!("; {} window(s), launched by its rule", game.slots),
                    Err(why) => format!("; {} window(s), never launched: {why}", game.slots),
                }
            ),
        );
        let desktop = match WindowsDesktop::new(&mut log) {
            Ok(desktop) => desktop,
            Err(e) => {
                log.line(Level::Error, &format!("desktop not readable: {e}"));
                return EXIT_NO_COM;
            }
        };
        let file = crate::state_file(game.index);
        if let Some((launcher, _)) = &game.launcher {
            log.line(
                Level::Info,
                &format!("launcher: program {}", launcher.program),
            );
        }
        let mut supervisor = Supervisor::new(game.record, Instant::now())
            .serve(
                game.index,
                game.slots,
                game.launches.is_ok(),
                alone,
                game.start,
            )
            .with_launcher(game.launcher);
        // What the last run left for the app's window — «Игра не запускается» lasts until the game
        // runs, not until this process ends. Read before this run's first write replaces it.
        match previous_state(&dir, &file) {
            Ok(Some(previous)) => supervisor.carry_over(&previous, SystemTime::now(), &mut log),
            Ok(None) => log.line(
                Level::Debug,
                &format!(
                    "no {file} from a last run in {} (the first start after the setup): no \
                     failed-launch mark to carry over",
                    dir.display()
                ),
            ),
            Err(e) => log.line(
                Level::Warn,
                &format!(
                    "the last run's state not read ({e}): no failed-launch mark carried over; the \
                     app shows «Игра не запускается» again only if the helper gives up again"
                ),
            ),
        }
        games.push(Game {
            supervisor,
            desktop,
            file,
            tag,
            last_write: None,
            write_failed: false,
        });
    }
    loop {
        let now = Instant::now();
        // One read for every game's tick; each action reads it again.
        let signal = read_signal();
        for game in &mut games {
            let mut log = Tagged(&mut log, &game.tag);
            let supervisor = &mut game.supervisor;
            supervisor.tick(now, signal.clone(), &mut game.desktop, &mut log);
            let due = game
                .last_write
                .is_none_or(|at| now.duration_since(at) >= STATE_REFRESH);
            if supervisor.take_dirty() || due {
                let state =
                    supervisor.state_file(now, SystemTime::now(), std::process::id(), elevated);
                match write_state(&dir, &game.file, &state) {
                    Ok(()) => {
                        if game.write_failed {
                            log.line(Level::Info, &format!("{} written again", game.file));
                        }
                        game.write_failed = false;
                    }
                    Err(e) if !game.write_failed => {
                        game.write_failed = true;
                        log.line(
                            Level::Warn,
                            &format!(
                                "{} not written in {}: {e}; the app shows an old state",
                                game.file,
                                dir.display()
                            ),
                        );
                    }
                    Err(_) => {}
                }
                game.last_write = Some(now);
            }
        }
        // Its actions read the signal again each; the line says how stale the tick's own read got.
        if let Some(line) = slow_tick(now.elapsed()) {
            log.line(Level::Warn, &line);
        }
        std::thread::sleep(POLL);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "tests")]
mod tests {
    use super::*;
    use crate::record::RECORD_FORMAT;

    /// Reads processes and windows only: nothing is launched, focused or registered.
    #[test]
    fn the_snapshot_matches_the_full_path_and_the_signal_fails_closed() {
        // SAFETY: COM for this test thread, paired with Com's drop.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .unwrap();
        let _com = Com;
        let mut lines = Vec::new();
        struct Lines<'a>(&'a mut Vec<String>);
        impl Log for Lines<'_> {
            fn line(&mut self, _: Level, message: &str) {
                self.0.push(message.to_string());
            }
        }
        let mut desktop = WindowsDesktop::new(&mut Lines(&mut lines)).unwrap();
        let exe = std::env::current_exe().unwrap();
        let mut record = Record {
            format: RECORD_FORMAT,
            helper_sha256: "0".repeat(64),
            sid: "S-1-5-21-1-2-3-1001".into(),
            launch_exe: exe
                .with_file_name("not-the-test.exe")
                .to_string_lossy()
                .into_owned(),
            window_exe: exe.to_string_lossy().into_owned(),
            window_class: "AFKLink.Nonexistent.TestWindow".into(),
            run_level: RunLevel::Lua,
            run_level_why: "test".into(),
            written_ms: 0,
            task_priority: Some(crate::TASK_PRIORITY),
            helper_revision: Some(crate::HELPER_REVISION),
        };
        let seen = desktop.observe(&record, None).unwrap();
        assert!(seen.game_pids.contains(&std::process::id()));
        assert!(seen.loader_pids.is_empty(), "the window exe is no loader");
        assert!(seen.window.is_none());
        // What a closing would be about: read only — nothing is posted or ended here.
        let me = desktop.game_process(&record, std::process::id()).unwrap();
        assert!(same_path(&me.path, &exe.to_string_lossy()), "{me:?}");
        assert!(me.started > 0);
        // As the launch exe of another window exe: a loader.
        let as_loader = Record {
            launch_exe: exe.to_string_lossy().into_owned(),
            window_exe: exe
                .with_file_name("not-the-test.bin")
                .to_string_lossy()
                .into_owned(),
            ..record.clone()
        };
        let seen = desktop.observe(&as_loader, None).unwrap();
        assert!(seen.loader_pids.contains(&std::process::id()));
        assert!(desktop
            .game_process(
                &Record {
                    window_exe: as_loader.window_exe.clone(),
                    launch_exe: exe
                        .with_file_name("also-not-the-test.exe")
                        .to_string_lossy()
                        .into_owned(),
                    ..record.clone()
                },
                std::process::id()
            )
            .is_err_and(|why| why.contains("not the game's exe")));
        record.window_exe = exe
            .parent()
            .unwrap()
            .join("another-directory")
            .join(exe.file_name().unwrap())
            .to_string_lossy()
            .into_owned();
        assert!(
            !desktop
                .observe(&record, None)
                .unwrap()
                .game_pids
                .contains(&std::process::id()),
            "the same exe name in another folder is not the game"
        );
        // The app is not running in a test: no signal object, nothing allowed.
        assert!(matches!(read_signal(), Signal::Absent | Signal::NotSet));
        assert!(is_afklink(
            r"C:\Users\Player\Downloads\AFKLink-0.2.0-dev-3a3bc46.exe"
        ));
        assert!(is_afklink("afklink-app.exe"));
        assert!(!is_afklink("notepad.exe"));
        assert_eq!(priority_name(NORMAL_PRIORITY_CLASS.0), "normal");
        assert_eq!(priority_name(BELOW_NORMAL_PRIORITY_CLASS.0), "below normal");
        assert_eq!(priority_name(0x1234), "0x1234");
        assert_eq!(data_dir(Path::new(r"C:\h"), true), PathBuf::from(r"C:\h"));
        assert_eq!(
            data_dir(Path::new(r"C:\h"), false),
            PathBuf::from(r"C:\h\user")
        );
    }

    /// An event of the app's kind under `name`, not set (a name is its existence): held while the
    /// guard lives.
    fn name_made(name: &str) -> Handle {
        use windows::Win32::System::Threading::CreateEventW;
        // SAFETY: a named event with the default security.
        Handle(unsafe { CreateEventW(None, true, false, &HSTRING::from(name)) }.unwrap())
    }

    /// The probe and the choice on real kernel objects, as `observe` runs them over the windows it
    /// matched (made-up windows here: a test over ssh has no visible desktop to match on). A name
    /// with another process's pid is not this window's; one name is followed — the game's window
    /// stays the one before names; two are ignored; a name gone is none; another kind of object
    /// under the name is not read.
    #[test]
    fn the_probe_answers_only_for_the_window_and_process_it_names() {
        let me = std::process::id();
        let (first, second) = (0x7ff1_0a01_usize, 0x7ff1_0a05_usize);
        let look = |front: usize| {
            let candidates: Vec<Candidate> = [first, second]
                .into_iter()
                .map(|window| Candidate {
                    window,
                    pid: me,
                    named: front_named(me, window),
                    launcher: false,
                })
                .collect();
            choose_window(&candidates, front, &[me])
        };
        let chosen = look(second);
        assert_eq!((chosen.window, chosen.named), (Some((second, me)), None));
        assert_eq!(look(0).window, Some((first, me)), "no name: the first");
        // Another process's pid on this window: not its name.
        let _foreign = name_made(&crate::front_name(me.wrapping_add(4), second));
        assert_eq!(front_named(me, second), Ok(false));
        assert_eq!(look(0).named, None);
        // The second named: brought forward whatever is in front; the game's window as before.
        let named = name_made(&crate::front_name(me, second));
        assert_eq!(front_named(me, second), Ok(true));
        let chosen = look(first);
        assert_eq!(
            (chosen.window, chosen.named),
            (Some((first, me)), Some((second, me)))
        );
        assert_eq!(chosen.naming.named, [(second, me)]);
        // Both named: ignored.
        let both = name_made(&crate::front_name(me, first));
        let chosen = look(second);
        assert_eq!((chosen.named, chosen.naming.named.len()), (None, 2));
        drop(both);
        // Gone: not named.
        drop(named);
        assert_eq!(front_named(me, second), Ok(false));
        assert_eq!(look(0).named, None);
        // Another kind of object under the name: not read, so not named.
        // SAFETY: a named mutex with the default security, not owned.
        let _mutex = Handle(
            unsafe { CreateMutexW(None, false, &HSTRING::from(crate::front_name(me, second))) }
                .unwrap(),
        );
        assert!(front_named(me, second).is_err());
        let chosen = look(0);
        assert_eq!((chosen.named, chosen.naming.unread.len()), (None, 1));
    }

    /// The token decides where the helper writes; unread, the record's run level does — a HIGHEST
    /// installation has no `user\` — and the log says so.
    #[test]
    fn an_unread_token_writes_where_the_records_run_level_says() {
        let install = Path::new(r"C:\h");
        let user = PathBuf::from(r"C:\h\user");
        assert_eq!(
            data_place(install, &Ok(true), Some(RunLevel::Lua)),
            (install.to_path_buf(), true, None)
        );
        assert_eq!(
            data_place(install, &Ok(false), Some(RunLevel::Highest)),
            (user.clone(), false, None)
        );
        let unread: Result<bool, String> = Err("access denied".into());
        let (dir, elevated, note) = data_place(install, &unread, Some(RunLevel::Highest));
        assert_eq!((dir, elevated), (install.to_path_buf(), true));
        assert!(
            note.as_deref()
                .is_some_and(|n| n.contains("access denied") && n.contains("highest")),
            "{note:?}"
        );
        let (dir, elevated, note) = data_place(install, &unread, Some(RunLevel::Lua));
        assert_eq!((dir, elevated), (user.clone(), false));
        assert!(note.is_some_and(|n| n.contains("lua")));
        let (dir, elevated, note) = data_place(install, &unread, None);
        assert_eq!((dir, elevated), (user, false));
        assert!(note.is_some_and(|n| n.contains("no readable record")));
    }

    /// A state is written whole through its temporary file, which does not stay behind.
    #[test]
    fn the_state_is_written_whole() {
        let dir = std::env::temp_dir().join(format!(
            "afklink-helper-state-{}-{}",
            std::process::id(),
            unix_ms(SystemTime::now())
        ));
        std::fs::create_dir_all(&dir).unwrap();
        // None yet: the first start after a setup.
        assert_eq!(previous_state(&dir, STATE_FILE), Ok(None));
        let state = state_only(HelperState::NeedsSetup, "test", false);
        write_state(&dir, STATE_FILE, &state).unwrap();
        let read = StateFile::parse(&std::fs::read(dir.join(STATE_FILE)).unwrap()).unwrap();
        assert_eq!(read, state);
        assert!(!dir.join(format!("{STATE_FILE}.tmp")).exists());
        // The next run reads it back, the failed-launch mark with it.
        let marked = StateFile {
            state: HelperState::GaveUp,
            failed_launch_since_ms: Some(1_790_000_000_000),
            ..state
        };
        write_state(&dir, STATE_FILE, &marked).unwrap();
        assert_eq!(previous_state(&dir, STATE_FILE), Ok(Some(marked)));
        std::fs::write(dir.join(STATE_FILE), b"{ half").unwrap();
        assert!(previous_state(&dir, STATE_FILE).is_err_and(|e| e.contains("unreadable")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// This test process's own integrity level, read both ways: through its pseudo-handle and
    /// through its id, as a game's is read before it is closed.
    #[test]
    fn the_integrity_level_of_this_process_is_read_both_ways() {
        // SAFETY: this process's own pseudo-handle.
        let own = integrity_of(unsafe { GetCurrentProcess() }).unwrap();
        assert!(
            [0x2000, 0x2100, 0x3000, 0x4000].contains(&own),
            "{}",
            integrity_name(own)
        );
        // SAFETY: this process's own id.
        assert_eq!(process_integrity(unsafe { GetCurrentProcessId() }), Ok(own));
        // No such process: said, not a level.
        assert!(process_integrity(u32::MAX - 2).is_err_and(|e| e.starts_with("not opened")));
    }

    #[test]
    fn integrity_levels_are_named_as_windows_names_them() {
        for (rid, name) in [
            (0x0000, "untrusted (0x0)"),
            (0x1000, "low (0x1000)"),
            (0x2000, "medium (0x2000)"),
            (0x2100, "medium plus (0x2100)"),
            (0x3000, "high (0x3000)"),
            (0x4000, "system (0x4000)"),
            (0x5000, "protected process (0x5000)"),
            (0x2010, "other (0x2010)"),
        ] {
            assert_eq!(integrity_name(rid), name);
        }
    }

    /// The thread states are read from the kernel's list: this test's own process runs (its
    /// thread is not suspended), and a process that is not there is said so.
    #[test]
    fn a_running_process_is_not_suspended_and_a_gone_one_is_said() {
        // SAFETY: this process's own id.
        let own = unsafe { GetCurrentProcessId() };
        let (suspended, threads) = thread_states(own).unwrap();
        assert!(threads >= 1, "{threads} threads");
        assert!(suspended < threads, "{suspended}/{threads} suspended");
        assert!(thread_states(u32::MAX - 2).is_err_and(|e| e.contains("not in the process list")));
        // A list cut short is an error, not a read past its end.
        assert!(threads_of(&[0u8; 16], own).is_err());
    }

    /// The window line reads a window without failing on one that is gone.
    #[test]
    fn a_gone_window_is_described_without_failing() {
        let line = describe_window(HWND(std::ptr::null_mut()));
        assert!(line.starts_with("window 0x0 class "), "{line}");
        assert!(line.contains("DWMWA_CLOAKED"), "{line}");
        assert!(
            line.ends_with("suspended not read (the window is gone)"),
            "{line}"
        );
    }

    /// A thread counts as suspended when it waits with reason `Suspended` (5) or `WrSuspended`
    /// (12), as .NET's `ThreadWaitReason.Suspended` reads both; any other wait, or not waiting, does
    /// not.
    #[test]
    fn suspended_waits_are_both_reasons() {
        let thread = |state: u32, reason: u32| SYSTEM_THREAD_INFORMATION {
            ThreadState: state,
            WaitReason: reason,
            ..Default::default()
        };
        assert!(waits_suspended(&thread(5, 5)));
        assert!(waits_suspended(&thread(5, 12)));
        assert!(!waits_suspended(&thread(5, 6)), "UserRequest");
        assert!(!waits_suspended(&thread(5, 13)), "WrUserRequest");
        assert!(!waits_suspended(&thread(2, 5)), "running");
        assert!(all_suspended(3, 3));
        assert!(!all_suspended(2, 3));
        assert!(!all_suspended(0, 0), "no threads read");
    }
}
