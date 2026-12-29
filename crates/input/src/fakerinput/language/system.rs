//! The keeper's Windows: `InstallLayoutOrTip` of System32's `input.dll`, the person's language settings
//! in the registry, and the thread it all runs on.
//!
//! No process is started and nothing outside [`TREES`] and [`OUTSIDE`] is written. The thread is an STA
//! that serves its messages while it waits: the calls talk to the text services and to every window of the
//! desktop.
//!
//! What it works at is a moment of the viewer's typing: nothing is logged here while it does ([`note`]).

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::core::{s, w, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_ITEMS, FILETIME, HANDLE, WIN32_ERROR,
};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteKeyW, RegDeleteValueW, RegEnumKeyExW, RegEnumValueW,
    RegGetValueW, RegOpenKeyExW, RegQueryInfoKeyW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SAM_FLAGS, REG_VALUE_TYPE,
    RRF_RT_REG_DWORD,
};
use windows::Win32::System::RemoteDesktop::{
    WTSFreeMemory, WTSQuerySessionInformationW, WTSSessionInfo, WTSINFOW, WTS_CURRENT_SESSION,
};
use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, OpenProcess, OpenProcessToken, SetEvent,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetShellWindow, GetWindowThreadProcessId, MsgWaitForMultipleObjectsEx,
    PeekMessageW, TranslateMessage, MSG, MWMO_INPUTAVAILABLE, PM_NOREMOVE, PM_QS_SENDMESSAGE,
    PM_REMOVE, QS_ALLINPUT, QS_SENDMESSAGE,
};

use super::keeper::{Keeper, Windows};
use super::record::{Data, File, Place, Settings, User, FILE_NAME, OUTSIDE, TREES};
use super::table::LayoutId;
use super::{Languages, NotPut, ON_WINDOWS_10};
use crate::fakerinput::typing::Hkl;
use crate::fakerinput::WINDOWS_11;

/// The first build of Windows 10.
const WINDOWS_10: u32 = 10_240;
/// Keys nested deeper than these trees ever are.
const DEEPEST: u32 = 16;

/// `BOOL InstallLayoutOrTip(LPCWSTR psz, DWORD dwFlags)`.
type InstallLayoutOrTip = unsafe extern "system" fn(PCWSTR, u32) -> i32;
/// Its flag that takes away.
const ILOT_UNINSTALL: u32 = 0x0000_0001;

thread_local! {
    /// The keeper's thread's: see [`note`].
    static NOTES: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}
const MOST_NOTES: usize = 16;

/// For the keeper to say when no keys come.
fn note(line: String) {
    NOTES.with_borrow_mut(|notes| {
        if notes.len() < MOST_NOTES {
            notes.push(line);
        }
    });
}

/// A code and nothing else: a name in the registry is a language of the person's.
fn code(what: &str, status: WIN32_ERROR) -> String {
    format!("{what}: error {}", status.0)
}

fn done(what: &str, status: WIN32_ERROR) -> Result<(), String> {
    if status.is_ok() {
        Ok(())
    } else {
        Err(code(what, status))
    }
}

/// An open key of the person's registry.
struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: opened by us, closed once.
        let status = unsafe { RegCloseKey(self.0) };
        if status.is_err() {
            note(code("a registry key is not closed", status));
        }
    }
}

impl Key {
    /// `None`: it is not there.
    fn open(path: &str, access: REG_SAM_FLAGS) -> Result<Option<Self>, String> {
        let mut key = HKEY::default();
        // SAFETY: a live NUL-terminated path and a live out value.
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                &HSTRING::from(path),
                None,
                access,
                &mut key,
            )
        };
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        done("a key is not opened", status)?;
        Ok(Some(Self(key)))
    }

    fn create(path: &str) -> Result<Self, String> {
        let mut key = HKEY::default();
        // SAFETY: as in `open`; no class, no security attributes, the disposition not asked for.
        let status = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                &HSTRING::from(path),
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                None,
                &mut key,
                None,
            )
        };
        done("a key is not made", status)?;
        Ok(Self(key))
    }

    /// How many keys and values it holds, and when it was last written.
    fn info(&self) -> Result<(u32, u32, u64), String> {
        let (mut keys, mut values, mut written) = (0, 0, FILETIME::default());
        // SAFETY: live out values; what is not asked for is null.
        let status = unsafe {
            RegQueryInfoKeyW(
                self.0,
                None,
                None,
                None,
                Some(&mut keys),
                None,
                None,
                Some(&mut values),
                None,
                None,
                None,
                Some(&mut written),
            )
        };
        done("a key is not asked", status)?;
        Ok((keys, values, filetime(written)))
    }

    /// `None`: it is not there.
    fn value(&self, name: &str) -> Result<Option<Data>, String> {
        let mut bytes = vec![0u8; 64 * 1024];
        let mut len = bytes.len() as u32;
        let mut kind = REG_VALUE_TYPE::default();
        // SAFETY: a live key and name, a live buffer with its size.
        let status = unsafe {
            RegQueryValueExW(
                self.0,
                &HSTRING::from(name),
                None,
                Some(&mut kind),
                Some(bytes.as_mut_ptr()),
                Some(&mut len),
            )
        };
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        done("a value is not read", status)?;
        bytes.truncate(len as usize);
        let kind = kind.0;
        Ok(Some(Data { kind, bytes }))
    }

    fn values(&self) -> Result<Vec<(String, Data)>, String> {
        let mut all = Vec::new();
        // The longest name of a value there can be, and its NUL.
        let mut name = vec![0u16; 16_384];
        let mut bytes = vec![0u8; 64 * 1024];
        for i in 0.. {
            let (mut name_len, mut len) = (name.len() as u32, bytes.len() as u32);
            let mut kind = 0;
            // SAFETY: live buffers with their sizes.
            let status = unsafe {
                RegEnumValueW(
                    self.0,
                    i,
                    Some(PWSTR(name.as_mut_ptr())),
                    &mut name_len,
                    None,
                    Some(&mut kind),
                    Some(bytes.as_mut_ptr()),
                    Some(&mut len),
                )
            };
            if status == ERROR_NO_MORE_ITEMS {
                break;
            }
            done("a value is not read", status)?;
            let name = String::from_utf16_lossy(&name[..name_len as usize]);
            let bytes = bytes[..len as usize].to_vec();
            all.push((name, Data { kind, bytes }));
        }
        Ok(all)
    }

    fn keys(&self) -> Result<Vec<String>, String> {
        let mut all = Vec::new();
        // The longest name of a key there can be, and its NUL.
        let mut name = [0u16; 256];
        for i in 0.. {
            let mut len = name.len() as u32;
            // SAFETY: a live buffer with its size; what is not asked for is null.
            let status = unsafe {
                RegEnumKeyExW(
                    self.0,
                    i,
                    Some(PWSTR(name.as_mut_ptr())),
                    &mut len,
                    None,
                    None,
                    None,
                    None,
                )
            };
            if status == ERROR_NO_MORE_ITEMS {
                break;
            }
            done("a key is not listed", status)?;
            all.push(String::from_utf16_lossy(&name[..len as usize]));
        }
        Ok(all)
    }
}

fn filetime(time: FILETIME) -> u64 {
    u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime)
}

/// A key and everything under it. One that is not there, or went while it was read, is nothing.
fn walk(path: &str, depth: u32, all: &mut Settings) -> Result<(), String> {
    if depth > DEEPEST {
        return Err("keys nested too deep".to_owned());
    }
    let Some(key) = Key::open(path, KEY_READ)? else {
        return Ok(());
    };
    let place = |value| Place {
        path: path.to_owned(),
        value,
    };
    all.0.insert(place(None), Data::KEY);
    for (name, data) in key.values()? {
        all.0.insert(place(Some(name)), data);
    }
    for name in key.keys()? {
        walk(&format!(r"{path}\{name}"), depth + 1, all)?;
    }
    Ok(())
}

/// The account a process runs as.
fn sid_of(process: HANDLE) -> Result<String, String> {
    let failed = |what: &str| {
        let error = windows::core::Error::from_thread();
        format!("{what}: {:#010x}", error.code().0)
    };
    let mut token = HANDLE::default();
    // SAFETY: a process handle of the caller's and a live out value.
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }
        .map_err(|_| failed("a process' token is not opened"))?;
    // Aligned for the structure it begins with.
    let mut buffer = [0u64; 32];
    let mut len = 0;
    // SAFETY: a live buffer with its size.
    let read = unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            Some(buffer.as_mut_ptr().cast()),
            std::mem::size_of_val(&buffer) as u32,
            &mut len,
        )
    };
    let sid = read
        .map_err(|_| failed("a token is not read"))
        .and_then(|()| {
            // SAFETY: Windows filled the buffer with a TOKEN_USER, whose SID lies in it too.
            let user = unsafe { &*buffer.as_ptr().cast::<TOKEN_USER>() };
            let mut text = PWSTR::null();
            // SAFETY: that SID, and a live out value; the string is freed below.
            unsafe { ConvertSidToStringSidW(user.User.Sid, &mut text) }
                .map_err(|_| failed("a SID is not told"))?;
            // SAFETY: a NUL-terminated string Windows made.
            let sid = unsafe { text.to_string() }.map_err(|_| "a SID is not text".to_owned());
            // SAFETY: allocated by the call above, freed once.
            unsafe {
                windows::Win32::Foundation::LocalFree(Some(windows::Win32::Foundation::HLOCAL(
                    text.0.cast(),
                )))
            };
            sid
        });
    close(token);
    sid
}

fn close(handle: HANDLE) {
    // SAFETY: opened by the caller, closed once.
    if let Err(error) = unsafe { CloseHandle(handle) } {
        note(format!("a handle is not closed: {:#010x}", error.code().0));
    }
}

/// The account of the desktop: its shell's. An error without a shell.
fn desktop_sid() -> Result<String, String> {
    let mut pid = 0;
    // SAFETY: no arguments; a window that may be null, and a live out value.
    unsafe { GetWindowThreadProcessId(GetShellWindow(), Some(&mut pid)) };
    if pid == 0 {
        return Err("no shell on the desktop".to_owned());
    }
    // SAFETY: the least there is to ask of a process.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) };
    let process = process.map_err(|e| format!("the shell is not asked: {:#010x}", e.code().0))?;
    let sid = sid_of(process);
    close(process);
    sid
}

/// The Windows sign-in: its session and when it began.
fn sign_in() -> Result<String, String> {
    let mut info = PWSTR::null();
    let mut len = 0;
    // SAFETY: this session, live out values; the memory is freed below.
    unsafe {
        WTSQuerySessionInformationW(
            None,
            WTS_CURRENT_SESSION,
            WTSSessionInfo,
            &mut info,
            &mut len,
        )
    }
    .map_err(|e| format!("the sign-in is not told: {:#010x}", e.code().0))?;
    let told = (len as usize >= std::mem::size_of::<WTSINFOW>()).then(|| {
        // SAFETY: Windows answered with a WTSINFOW, as its size says; read wherever it lies.
        let info = unsafe { info.0.cast::<WTSINFOW>().read_unaligned() };
        format!("{}:{}", info.SessionId, info.LogonTime)
    });
    // SAFETY: allocated by the call above, freed once.
    unsafe { WTSFreeMemory(info.0.cast()) };
    told.ok_or_else(|| "the sign-in is not told".to_owned())
}

struct ThisPc {
    /// What wakes the thread, waited on with its messages.
    wake: Wake,
    install: Option<InstallLayoutOrTip>,
}

impl ThisPc {
    fn install_tip(&mut self, tip: &str, flags: u32) -> Result<(), String> {
        let install = match self.install {
            Some(install) => install,
            None => *self.install.insert(find_install()?),
        };
        // SAFETY: the documented signature, a live NUL-terminated string.
        if unsafe { install(PCWSTR(HSTRING::from(tip).as_ptr()), flags) } != 0 {
            return Ok(());
        }
        let error = windows::core::Error::from_thread();
        Err(format!(
            "Windows did not {} it: {:#010x}",
            if flags == ILOT_UNINSTALL {
                "take away"
            } else {
                "put"
            },
            error.code().0
        ))
    }
}

fn find_install() -> Result<InstallLayoutOrTip, String> {
    // SAFETY: a system library by its name, from System32 alone. It stays loaded.
    let library = unsafe { LoadLibraryExW(w!("input.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) };
    let library = library.map_err(|e| format!("no input.dll: {:#010x}", e.code().0))?;
    // SAFETY: a live library and a NUL-terminated name.
    let found = unsafe { GetProcAddress(library, s!("InstallLayoutOrTip")) };
    let found = found.ok_or("no InstallLayoutOrTip in input.dll")?;
    // SAFETY: the function of that name has this signature.
    Ok(unsafe {
        std::mem::transmute::<unsafe extern "system" fn() -> isize, InstallLayoutOrTip>(found)
    })
}

impl Windows for ThisPc {
    fn install(&mut self, layout: LayoutId, put: bool) -> Result<(), String> {
        self.install_tip(&layout.tip(), if put { 0 } else { ILOT_UNINSTALL })
    }

    fn install_again(&mut self, tip: &str) -> Result<(), String> {
        self.install_tip(tip, 0)
    }

    fn settings(&mut self) -> Result<Settings, String> {
        let mut all = Settings::default();
        for tree in TREES {
            walk(tree, 0, &mut all)?;
        }
        Ok(all)
    }

    fn outside(&mut self) -> Result<Settings, String> {
        let mut all = Settings::default();
        for (path, name) in OUTSIDE {
            let Some(name) = name else {
                walk(path, 0, &mut all)?;
                continue;
            };
            let Some(key) = Key::open(path, KEY_READ)? else {
                continue;
            };
            if let Some(data) = key.value(name)? {
                let place = Place {
                    path: path.to_owned(),
                    value: Some(name.to_owned()),
                };
                all.0.insert(place, data);
            }
        }
        Ok(all)
    }

    fn set(&mut self, place: &Place, data: Option<&Data>) -> Result<(), String> {
        let (path, name) = (&place.path, place.value.as_deref());
        match (name, data) {
            (None, Some(_)) => Key::create(path).map(drop),
            (Some(name), Some(data)) => {
                let key = Key::create(path)?;
                // SAFETY: a live key, name and bytes.
                let status = unsafe {
                    RegSetValueExW(
                        key.0,
                        &HSTRING::from(name),
                        None,
                        REG_VALUE_TYPE(data.kind),
                        Some(&data.bytes),
                    )
                };
                done("a value is not written", status)
            }
            (Some(name), None) => {
                let Some(key) = Key::open(path, KEY_WRITE)? else {
                    return Ok(());
                };
                // SAFETY: a live key and name.
                let status = unsafe { RegDeleteValueW(key.0, &HSTRING::from(name)) };
                if status == ERROR_FILE_NOT_FOUND {
                    return Ok(());
                }
                done("a value is not deleted", status)
            }
            (None, None) => {
                let Some(key) = Key::open(path, KEY_READ)? else {
                    return Ok(());
                };
                if !matches!(key.info()?, (0, 0, _)) {
                    note("a key of the language's has something else in it: it stays".to_owned());
                    return Ok(());
                }
                drop(key);
                // SAFETY: a live path; a key with keys under it is refused.
                let status = unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, &HSTRING::from(path)) };
                done("a key is not deleted", status)
            }
        }
    }

    fn written(&mut self, key: &str) -> Option<u64> {
        let info = Key::open(key, KEY_READ).and_then(|key| key.map(|key| key.info()).transpose());
        match info {
            Ok(info) => info.map(|(_, _, written)| written),
            Err(why) => {
                note(format!(
                    "when a language's key was written is not known: {why}"
                ));
                None
            }
        }
    }

    fn clock(&mut self) -> u64 {
        // SAFETY: no arguments.
        filetime(unsafe { GetSystemTimeAsFileTime() })
    }

    fn listed(&mut self) -> Result<Vec<Hkl>, String> {
        let listed = crate::fakerinput::layouts::listed();
        listed.map_err(|e| format!("the layouts are not listed: {:#010x}", e.code().0))
    }

    fn user(&mut self) -> Result<User, String> {
        // SAFETY: no arguments; the answer needs no closing.
        let sid = sid_of(unsafe { GetCurrentProcess() })?;
        let desktop = desktop_sid();
        if let Err(why) = &desktop {
            note(format!("whose the desktop is is not known: {why}"));
        }
        Ok(User {
            desktop: desktop.as_ref() == Ok(&sid),
            sign_in: sign_in()?,
            sid,
        })
    }

    /// The switch of the settings' backup: whether anything is sent it does not say.
    fn carried(&mut self) -> bool {
        let mut on = 0u32;
        let mut bytes = std::mem::size_of_val(&on) as u32;
        // SAFETY: a live buffer with its size, static NUL-terminated names.
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                w!(r"Software\Microsoft\Windows\CurrentVersion\SettingSync\Groups\Language"),
                w!("Enabled"),
                RRF_RT_REG_DWORD,
                None,
                Some((&raw mut on).cast()),
                Some(&mut bytes),
            )
        };
        if status.is_err() && status != ERROR_FILE_NOT_FOUND {
            note(code(
                "whether the languages are carried is not known",
                status,
            ));
        }
        status.is_ok() && on != 0
    }

    fn notes(&mut self) -> Vec<String> {
        NOTES.take()
    }

    fn now(&mut self) -> Instant {
        Instant::now()
    }

    fn pause(&mut self, duration: Duration) {
        pause(duration);
    }
}

/// Sleeps on the keeper's thread, its messages served.
pub(crate) fn pause(duration: Duration) {
    let until = Instant::now() + duration;
    while let Some(left) = until.checked_duration_since(Instant::now()) {
        if left.is_zero() {
            break;
        }
        wait(&[], left);
        serve();
    }
}

/// Until one of `handles` is set, a message comes or `limit` is over.
fn wait(handles: &[HANDLE], limit: Duration) {
    let ms = u32::try_from(limit.as_micros().div_ceil(1000)).unwrap_or(u32::MAX - 1);
    // SAFETY: live handles.
    unsafe {
        MsgWaitForMultipleObjectsEx(Some(handles), ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
    }
}

/// This thread's messages, all there are.
fn serve() {
    let mut message = MSG::default();
    // SAFETY: a live message; this thread's own queue.
    unsafe {
        while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
            // Whether it made a character message is of no interest: nobody types here.
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

/// An auto-reset event.
#[derive(Clone, Copy)]
struct Wake(HANDLE);
// SAFETY: an event handle may be used from any thread; it is never closed.
unsafe impl Send for Wake {}
// SAFETY: as above.
unsafe impl Sync for Wake {}

impl Wake {
    fn set(self) {
        // SAFETY: a live event.
        if let Err(error) = unsafe { SetEvent(self.0) } {
            tracing::warn!(%error, "the viewer's language: its thread was not woken");
        }
    }
}

pub(crate) fn windows_build() -> Option<u32> {
    let mut buffer = [0u16; 16];
    let mut bytes = std::mem::size_of_val(&buffer) as u32;
    // SAFETY: a live buffer with its size, static NUL-terminated names.
    let status = unsafe {
        RegGetValueW(
            windows::Win32::System::Registry::HKEY_LOCAL_MACHINE,
            w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion"),
            w!("CurrentBuildNumber"),
            windows::Win32::System::Registry::RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    };
    status.is_ok().then_some(())?;
    let text = String::from_utf16_lossy(&buffer);
    text.split('\0').next()?.parse().ok()
}

/// The keeper on its thread, for the life of the process: idle, it waits for a word. What an earlier run
/// left goes first.
pub(crate) fn start(languages: &Arc<Languages>) {
    let Some(folder) = std::env::var_os("LOCALAPPDATA") else {
        tracing::warn!("the viewer's language: LOCALAPPDATA is not set, so none is put");
        return;
    };
    let file = PathBuf::from(folder).join("AFKLink").join(FILE_NAME);
    // SAFETY: no name, no attributes; the event lives as long as the process.
    let wake = match unsafe { CreateEventW(None, false, false, PCWSTR::null()) } {
        Ok(event) => Wake(event),
        Err(error) => {
            tracing::warn!(%error, "the viewer's language: no event to wake its thread by, so none is put");
            return;
        }
    };
    let build = windows_build();
    let first = if ON_WINDOWS_10 {
        WINDOWS_10
    } else {
        WINDOWS_11
    };
    let allowed = if build.is_some_and(|build| build >= first) {
        Ok(())
    } else {
        Err(NotPut::OldWindows)
    };
    tracing::debug!(
        ?build,
        ?allowed,
        "the viewer's language: may one be put here"
    );
    // Before the thread runs: what it finds on the disk may forbid it.
    languages.kept(allowed, Box::new(move || wake.set()));
    let shared = Arc::clone(languages);
    let started = std::thread::Builder::new()
        .name("afklink-typing-language".into())
        .spawn(move || run(shared, file, wake));
    if let Err(error) = started {
        tracing::warn!(%error, "the viewer's language: its thread did not start, so none is put");
        languages.forbid(NotPut::Failed);
    }
}

fn run(languages: Arc<Languages>, file: PathBuf, wake: Wake) {
    // SAFETY: this thread's own apartment, for the life of the process.
    let apartment = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    if apartment.is_err() {
        tracing::warn!(
            status = apartment.0,
            "the viewer's language: no apartment, so none is put"
        );
        languages.forbid(NotPut::Failed);
        return;
    }
    let pc = ThisPc {
        wake,
        install: None,
    };
    let mut keeper = Keeper::new(pc, File(file), languages);
    keeper.begin();
    loop {
        let due = keeper.step();
        let left = due.map(|at| at.saturating_duration_since(Instant::now()));
        wait(&[keeper.windows.wake.0], left.unwrap_or(Duration::MAX));
        serve();
    }
}

/// [`Languages::leave`] on a thread that may have windows: what other threads send them is answered
/// meanwhile, and nothing else.
pub(crate) fn leave(languages: &Languages, limit: Duration) {
    let started = Instant::now();
    let gone = languages.leave(limit, Instant::now, |pause| {
        // SAFETY: no handles; then a look that serves sent messages and takes none.
        unsafe {
            MsgWaitForMultipleObjectsEx(
                None,
                pause.as_millis() as u32,
                QS_SENDMESSAGE,
                MWMO_INPUTAVAILABLE,
            );
            let mut message = MSG::default();
            let _ = PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE | PM_QS_SENDMESSAGE);
        }
    });
    let ms = started.elapsed().as_millis() as u64;
    if gone {
        tracing::debug!(
            ms,
            "the viewer's language: none of ours is left on the way out"
        );
    } else {
        tracing::warn!(
            ms,
            "the viewer's language: not taken away on the way out; the next start does it"
        );
    }
}
