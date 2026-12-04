//! What the main thread is stuck in, when the stall watch declares it hung (`stall_watch`, its
//! `error` at 30 s): one line, `stall watch: main thread stack`, once per hang.
//!
//! The watch's own thread suspends the main thread, reads its registers, copies the top of its
//! stack (at most [`COPY_MAX`]) and resumes it. While it is suspended the main thread may hold any
//! lock in the process, so in between nothing runs but `SuspendThread`, `GetThreadContext`, one
//! `VirtualQuery` of the stack pointer's region (the copy stays inside it, and nothing is read if it
//! is a guard page or not readable) and `ReadProcessMemory` of this process, page by page, which
//! returns an error where a page cannot be read instead of faulting; then `ResumeThread`, up to
//! three tries, and once more on the way out. No allocation, no lock, no log: the buffers exist
//! before. If the thread does not resume, nothing more is done but one error line.
//!
//! After the resume the copy is read for return addresses: 8-byte values that point into an
//! executable image right after a call instruction ([`after_call`]). The line lists the instruction
//! pointer and up to [`MAX_CANDIDATES`] of them, innermost first, as `module+0xoffset`: the module's
//! file name only (no folder, so no account name), the offset in it, resolved offline with the
//! release's PDBs. Some candidates are stale (left on the stack by calls that returned). A value in
//! no module is never written, only counted (`skipped_non_module`): it may be any of the process's
//! data.

use std::time::Instant;

use crate::log_route::SYSTEM_TARGET;

/// At most this much of the stack is copied, from the stack pointer up.
pub(crate) const COPY_MAX: usize = 64 * 1024;

/// At most this many return addresses are written.
pub(crate) const MAX_CANDIDATES: usize = 64;

/// A module's name is cut to this many characters.
const NAME_MAX: usize = 64;

/// This thread's id as Windows numbers threads (0 off Windows): what the main thread's closures note
/// for [`take`].
pub(crate) fn current_os_thread() -> u32 {
    #[cfg(windows)]
    {
        // SAFETY: no arguments, no state.
        unsafe { windows::Win32::System::Threading::GetCurrentThreadId() }
    }
    #[cfg(not(windows))]
    {
        0
    }
}

/// A module's file name from its path (a device path, `\Device\HarddiskVolume3\…\user32.dll`): the
/// part after the last separator, with anything but ASCII letters, digits and `.` `_` `-` `+`
/// replaced by `_` and cut to [`NAME_MAX`] characters. `?` when nothing is left.
pub(crate) fn base_name(path: &str) -> String {
    let name = path.rsplit(['\\', '/']).next().unwrap_or_default();
    let name: String = name
        .chars()
        .take(NAME_MAX)
        .map(|c| match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '.' | '_' | '-' | '+' => c,
            _ => '_',
        })
        .collect();
    if name.is_empty() {
        "?".to_string()
    } else {
        name
    }
}

/// Whether the 7 bytes before an address end in an x64 call: `E8 rel32`, or `FF /2` with each of
/// its operand forms (register, `[reg]`, SIB, disp8, disp32, RIP-relative).
pub(crate) fn after_call(b: &[u8; 7]) -> bool {
    let ff2 = |len: usize, fits: fn(u8, u8) -> bool| {
        let (op, modrm) = (b[7 - len], b[8 - len]);
        op == 0xFF && (modrm >> 3) & 7 == 2 && fits(modrm >> 6, modrm & 7)
    };
    b[2] == 0xE8
        || ff2(2, |m, r| m == 3 || (m == 0 && r != 4 && r != 5))
        || ff2(3, |m, r| (m == 1 && r != 4) || (m == 0 && r == 4))
        || ff2(4, |m, r| m == 1 && r == 4)
        || ff2(6, |m, r| (m == 2 && r != 4) || (m == 0 && r == 5))
        || ff2(7, |m, r| (m == 0 || m == 2) && r == 4)
}

/// The stack as written: the instruction pointer (`?` in no module), the return addresses with their
/// values (the values for the tests only), and how many values were in no module.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Stack {
    pub(crate) rip: String,
    pub(crate) candidates: Vec<(u64, String)>,
    pub(crate) skipped_non_module: usize,
}

/// Read a copy of the stack: `locate` says of a value which module it is in (`module+0xoffset`) and
/// whether it follows a call, or `None` for no module.
pub(crate) fn analyse(
    copy: &[u8],
    rip: u64,
    mut locate: impl FnMut(u64) -> Option<(String, bool)>,
) -> Stack {
    let mut stack = Stack {
        rip: locate(rip).map_or_else(|| "?".to_string(), |(text, _)| text),
        ..Stack::default()
    };
    for slot in copy.as_chunks::<8>().0 {
        let value = u64::from_le_bytes(*slot);
        if value == 0 {
            continue;
        }
        match locate(value) {
            None => stack.skipped_non_module += 1,
            Some((text, true)) if stack.candidates.len() < MAX_CANDIDATES => {
                stack.candidates.push((value, text));
            }
            Some(_) => {}
        }
    }
    stack
}

/// How the suspended thread came back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Resume {
    First,
    /// At this try (2 or 3).
    Retried(u8),
    /// No try went through (the last one's OS error); the guard tries once more on the way out.
    Failed(i32),
}

/// Resumes a suspended thread with `resume` (true: it went through): up to three tries in
/// [`Self::resume`], and once more when dropped while not resumed, whatever way the code leaves.
pub(crate) struct Suspended<F: FnMut() -> bool> {
    resume: F,
    resumed: bool,
}

impl<F: FnMut() -> bool> Suspended<F> {
    pub(crate) fn new(resume: F) -> Self {
        Self {
            resume,
            resumed: false,
        }
    }

    /// Resume, trying up to three times. Formats and logs nothing.
    pub(crate) fn resume(&mut self) -> Resume {
        for kind in [Resume::First, Resume::Retried(2), Resume::Retried(3)] {
            if (self.resume)() {
                self.resumed = true;
                return kind;
            }
        }
        Resume::Failed(std::io::Error::last_os_error().raw_os_error().unwrap_or(0))
    }
}

impl<F: FnMut() -> bool> Drop for Suspended<F> {
    fn drop(&mut self) {
        if !self.resumed {
            (self.resume)();
        }
    }
}

/// What a capture gives. `stack` is read only when the thread resumed and its registers were read:
/// otherwise it is `None`, and nothing was allocated after the suspend.
#[derive(Debug)]
pub(crate) struct Taken {
    pub(crate) stack: Option<Stack>,
    /// `GetThreadContext`'s error code, when it failed.
    pub(crate) registers_error: Option<i32>,
    pub(crate) copied_bytes: usize,
    pub(crate) suspended_us: u64,
    pub(crate) resume: Resume,
}

/// The buffers a capture writes while the thread is suspended, made before any hang (the watch's
/// start), so the capture allocates nothing then.
pub(crate) struct Snapshot {
    copy: Vec<u8>,
    #[cfg(all(windows, target_arch = "x86_64"))]
    context: Box<win::Context>,
}

impl Snapshot {
    pub(crate) fn new() -> Self {
        Self {
            copy: vec![0; COPY_MAX],
            #[cfg(all(windows, target_arch = "x86_64"))]
            // SAFETY: CONTEXT is plain data; all zeroes is a valid value.
            context: Box::new(win::Context(unsafe { std::mem::zeroed() })),
        }
    }

    /// Suspend `thread`, copy, resume, then read the copy.
    pub(crate) fn capture(&mut self, thread: u32) -> Result<Taken, String> {
        #[cfg(all(windows, target_arch = "x86_64"))]
        {
            let (registers, copied_bytes, suspended_us, resume) =
                win::snapshot(thread, &mut self.copy, &mut self.context)?;
            let stack = match (resume, registers) {
                (Resume::Failed(_), _) | (_, Err(_)) => None,
                (_, Ok(rip)) => {
                    let mut names = Vec::new();
                    Some(analyse(&self.copy[..copied_bytes], rip, |value| {
                        win::locate(value, &mut names)
                    }))
                }
            };
            Ok(Taken {
                stack,
                registers_error: registers.err(),
                copied_bytes,
                suspended_us,
                resume,
            })
        }
        #[cfg(not(all(windows, target_arch = "x86_64")))]
        {
            let _ = thread;
            Err("not supported on this platform".to_string())
        }
    }
}

/// Take the stack of `thread` (the main thread, `silent_ms` into its silence) and write what came of
/// it. On the stall watch's thread.
pub(crate) fn take(snapshot: &mut Snapshot, thread: u32, silent_ms: u64) {
    if thread == 0 {
        tracing::warn!(
            target: SYSTEM_TARGET,
            silent_ms,
            "stall watch: main thread stack not taken: which thread it is was not noted"
        );
        return;
    }
    tracing::debug!(target: SYSTEM_TARGET, thread, silent_ms, "stall watch: taking the main thread's stack");
    let started = Instant::now();
    let taken = match snapshot.capture(thread) {
        Ok(taken) => taken,
        Err(e) => {
            tracing::warn!(target: SYSTEM_TARGET, silent_ms, "stall watch: main thread stack not taken: {e}");
            return;
        }
    };
    match taken.resume {
        Resume::First => {}
        Resume::Retried(tries) => tracing::warn!(
            target: SYSTEM_TARGET,
            tries,
            "stall watch: the main thread resumed only at a later try after its stack was copied"
        ),
        Resume::Failed(os_error) => {
            // Plain fields only: the thread may still hold the heap's lock.
            tracing::error!(
                target: SYSTEM_TARGET,
                os_error,
                "stall watch: the main thread did not resume after its stack was copied (three \
                 tries, one more on the way out): it may stay suspended"
            );
            return;
        }
    }
    let Some(stack) = &taken.stack else {
        tracing::warn!(
            target: SYSTEM_TARGET,
            silent_ms,
            error_code = taken.registers_error.unwrap_or(0),
            "stall watch: main thread stack not taken: its registers were not read"
        );
        return;
    };
    let frames: Vec<&str> = stack
        .candidates
        .iter()
        .map(|(_, text)| text.as_str())
        .collect();
    tracing::warn!(
        target: SYSTEM_TARGET,
        silent_ms,
        rip = %stack.rip,
        candidates = stack.candidates.len(),
        skipped_non_module = stack.skipped_non_module,
        copied_bytes = taken.copied_bytes,
        suspended_us = taken.suspended_us,
        took_ms = started.elapsed().as_millis() as u64,
        stack = %frames.join(" "),
        "stall watch: main thread stack"
    );
}

#[cfg(all(windows, target_arch = "x86_64"))]
mod win {
    use std::ffi::c_void;
    use std::time::Instant;

    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::Diagnostics::Debug::{
        GetThreadContext, ReadProcessMemory, CONTEXT, CONTEXT_CONTROL_AMD64,
    };
    use windows::Win32::System::Memory::{
        VirtualQuery, MEMORY_BASIC_INFORMATION, MEM_COMMIT, MEM_IMAGE,
    };
    use windows::Win32::System::ProcessStatus::K32GetMappedFileNameW;
    use windows::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentThreadId, OpenThread, ResumeThread, SuspendThread,
        THREAD_GET_CONTEXT, THREAD_SUSPEND_RESUME,
    };

    use super::{after_call, base_name, Resume, Suspended};
    use crate::log_route::SYSTEM_TARGET;

    /// `GetThreadContext` wants the record 16-byte aligned.
    #[repr(C, align(16))]
    pub(crate) struct Context(pub(crate) CONTEXT);

    /// An open thread handle, closed on drop.
    struct Handle(HANDLE);

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: ours, closed once.
            if let Err(e) = unsafe { CloseHandle(self.0) } {
                tracing::debug!(target: SYSTEM_TARGET, "stall watch: a thread handle not closed: {e}");
            }
        }
    }

    /// Whether a region's protection lets it be read without a fault or a side effect: one of the
    /// readable kinds (READONLY, READWRITE, WRITECOPY and their EXECUTE_ forms), and not a guard
    /// page (a read would clear its guard). NOACCESS and EXECUTE alone are not readable.
    fn readable(info: &MEMORY_BASIC_INFORMATION) -> bool {
        const READABLE: u32 = 0x02 | 0x04 | 0x08 | 0x20 | 0x40 | 0x80;
        const GUARD: u32 = 0x100;
        info.Protect.0 & READABLE != 0 && info.Protect.0 & GUARD == 0
    }

    /// Copy `[from, end)` into `buf`, within the one region holding `from` and only if it is
    /// readable ([`readable`]): one `VirtualQuery`, then [`copy_out`]. How many bytes.
    pub(crate) fn read_region(from: u64, end: u64, buf: &mut [u8]) -> usize {
        match region(from).filter(readable) {
            Some(info) => {
                let top = (info.BaseAddress as u64).saturating_add(info.RegionSize as u64);
                copy_out(from, end.min(top), buf)
            }
            None => 0,
        }
    }

    /// The committed region holding `addr`, if any.
    fn region(addr: u64) -> Option<MEMORY_BASIC_INFORMATION> {
        let mut info = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: a query of this process's address space into a record of the right size.
        let got = unsafe {
            VirtualQuery(
                Some(addr as *const c_void),
                &mut info,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        (got != 0 && info.State == MEM_COMMIT).then_some(info)
    }

    /// Copy `[from, end)` of this process into `buf`, page by page, up to the first page that does
    /// not read (an error from the system, not a fault) or `buf`'s end: how many bytes.
    pub(crate) fn copy_out(from: u64, end: u64, buf: &mut [u8]) -> usize {
        let (mut at, mut copied) = (from, 0usize);
        while at < end && copied < buf.len() {
            let len = (((at | 0xFFF) + 1).min(end) - at).min((buf.len() - copied) as u64) as usize;
            // SAFETY: this process (a pseudo handle) and room for `len` bytes in `buf`.
            let read = unsafe {
                ReadProcessMemory(
                    GetCurrentProcess(),
                    at as *const c_void,
                    buf[copied..].as_mut_ptr().cast(),
                    len,
                    None,
                )
            };
            if read.is_err() {
                break;
            }
            (at, copied) = (at + len as u64, copied + len);
        }
        copied
    }

    /// Suspend `thread`, read its registers, copy its stack from the stack pointer into `copy`,
    /// resume it: the instruction pointer (or `GetThreadContext`'s error code), the bytes copied,
    /// how long it was suspended (µs), how it resumed. Between the suspend and the resume only the
    /// calls the module's docs name; after a failed resume, nothing is formatted here.
    pub(crate) fn snapshot(
        thread: u32,
        copy: &mut [u8],
        context: &mut Context,
    ) -> Result<(Result<u64, i32>, usize, u64, Resume), String> {
        // SAFETY: no arguments.
        if thread == unsafe { GetCurrentThreadId() } {
            return Err("a thread cannot copy its own stack this way".to_string());
        }
        // SAFETY: a plain open; the handle is closed by `Handle`.
        let handle =
            unsafe { OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT, false, thread) }
                .map(Handle)
                .map_err(|e| format!("thread {thread} not opened: {e}"))?;
        context.0.ContextFlags = CONTEXT_CONTROL_AMD64;
        let started = Instant::now();
        // SAFETY: a handle opened with THREAD_SUSPEND_RESUME.
        if unsafe { SuspendThread(handle.0) } == u32::MAX {
            return Err(format!(
                "not suspended: {}",
                std::io::Error::last_os_error()
            ));
        }
        let (got, copied, resume) = {
            // SAFETY: as for the suspend.
            let mut suspended = Suspended::new(|| unsafe { ResumeThread(handle.0) } != u32::MAX);
            // SAFETY: an aligned record with its flags set, of a thread opened with
            // THREAD_GET_CONTEXT; it returns once the thread has actually stopped.
            let got = unsafe { GetThreadContext(handle.0, &mut context.0) }.map_err(|e| e.code().0);
            let rsp = context.0.Rsp;
            let copied = match got {
                Ok(()) => read_region(rsp, rsp.saturating_add(copy.len() as u64), copy),
                Err(_) => 0,
            };
            (got, copied, suspended.resume())
        };
        let suspended_us = started.elapsed().as_micros() as u64;
        Ok((got.map(|()| context.0.Rip), copied, suspended_us, resume))
    }

    /// Which module `value` points into (`module+0xoffset`, names read once per module into
    /// `names`) and whether it follows a call in executable code; `None` for no module.
    pub(crate) fn locate(value: u64, names: &mut Vec<(u64, String)>) -> Option<(String, bool)> {
        let info = region(value).filter(|info| info.Type == MEM_IMAGE)?;
        let base = info.AllocationBase as u64;
        let name = match names.iter().find(|(known, _)| *known == base) {
            Some((_, name)) => name.clone(),
            None => {
                let name = module_name(base);
                names.push((base, name.clone()));
                name
            }
        };
        const EXECUTE: u32 = 0x10 | 0x20 | 0x40 | 0x80;
        let mut before = [0u8; 7];
        // Read only within the readable region of the first byte: a page before `value`'s with
        // other attributes (a guard page, no access) is not read, and the probe is then no call.
        let call = info.Protect.0 & EXECUTE != 0
            && value >= 7
            && read_region(value - 7, value, &mut before) == 7
            && after_call(&before);
        Some((format!("{name}+{:#x}", value - base), call))
    }

    /// The file name of the module at `base`; `?` if it cannot be read (logged).
    fn module_name(base: u64) -> String {
        let mut buffer = [0u16; 1024];
        // SAFETY: this process (a pseudo handle) and an address in it; the buffer with its length.
        let len = unsafe {
            K32GetMappedFileNameW(GetCurrentProcess(), base as *const c_void, &mut buffer)
        } as usize;
        if len == 0 {
            tracing::debug!(
                target: SYSTEM_TARGET,
                "stall watch: a module's file name not read ({}); it shows as `?`",
                std::io::Error::last_os_error()
            );
            return "?".to_string();
        }
        if len >= buffer.len() {
            // Possibly cut short: its last part may not be the file's name.
            tracing::debug!(
                target: SYSTEM_TARGET,
                len,
                "stall watch: a module's path fills the buffer; it shows as `?`"
            );
            return "?".to_string();
        }
        base_name(&String::from_utf16_lossy(&buffer[..len]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stall_stack_module_names_keep_only_the_file_name() {
        assert_eq!(
            base_name(r"\Device\HarddiskVolume3\Windows\System32\user32.dll"),
            "user32.dll"
        );
        assert_eq!(
            base_name(r"\Device\HarddiskVolume3\Users\Иван Петров\AppData\Local\x\over lay.dll"),
            "over_lay.dll",
            "no folder, so no account name; a space becomes `_`"
        );
        assert_eq!(base_name("C:/Games/Игра.dll"), "____.dll");
        assert_eq!(base_name(r"\Device\X\"), "?");
        assert_eq!(base_name(""), "?");
        let long = format!(r"\x\{}.dll", "a".repeat(200));
        assert_eq!(base_name(&long).len(), NAME_MAX);
    }

    /// Each call form ends right before the return address; other bytes there are no call.
    #[test]
    fn stall_stack_call_encodings_before_a_return_address() {
        let with_tail = |tail: &[u8]| {
            let mut b = [0x90u8; 7];
            b[7 - tail.len()..].copy_from_slice(tail);
            after_call(&b)
        };
        assert!(with_tail(&[0xE8, 1, 2, 3, 4]), "call rel32");
        assert!(with_tail(&[0xFF, 0xD0]), "call rax");
        assert!(with_tail(&[0x41, 0xFF, 0xD3]), "call r11");
        assert!(with_tail(&[0xFF, 0x10]), "call [rax]");
        assert!(with_tail(&[0xFF, 0x50, 0x08]), "call [rax+8]");
        assert!(with_tail(&[0xFF, 0x14, 0x24]), "call [rsp]");
        assert!(with_tail(&[0xFF, 0x54, 0x24, 0x08]), "call [rsp+8]");
        assert!(with_tail(&[0xFF, 0x15, 1, 2, 3, 4]), "call [rip+disp32]");
        assert!(with_tail(&[0xFF, 0x90, 1, 2, 3, 4]), "call [rax+disp32]");
        assert!(
            with_tail(&[0xFF, 0x94, 0x24, 1, 2, 3, 4]),
            "call [rsp+disp32]"
        );
        assert!(!with_tail(&[]), "nops");
        assert!(!with_tail(&[0xFF, 0xE0]), "jmp rax is no call");
        assert!(!with_tail(&[0xFF, 0x20]), "jmp [rax] is no call");
        assert!(!with_tail(&[0xC3]), "ret");
    }

    /// Values in no module are counted, never written; values in a module that follow no call are
    /// left out; the instruction pointer in no module is `?`; zeroes are skipped.
    #[test]
    fn stall_stack_values_in_no_module_are_only_counted() {
        let values: [u64; 7] = [
            0,
            0x1111_2222,
            0x7ff0_0010,
            0x7ff0_0020,
            0x3333_4444,
            0x7ff0_0030,
            0,
        ];
        let copy: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        let locate = |value: u64| match value {
            0x7ff0_0000..=0x7ff0_ffff => Some((
                format!("m.dll+{:#x}", value - 0x7ff0_0000),
                value != 0x7ff0_0020,
            )),
            _ => None,
        };
        let stack = analyse(&copy, 0x5555_6666, locate);
        assert_eq!(stack.rip, "?");
        assert_eq!(stack.skipped_non_module, 2);
        let written: Vec<&str> = stack.candidates.iter().map(|(_, t)| t.as_str()).collect();
        assert_eq!(written, ["m.dll+0x10", "m.dll+0x30"]);
        let line = format!("{} {}", stack.rip, written.join(" "));
        for secret in ["1111", "2222", "3333", "4444", "5555", "6666"] {
            assert!(!line.contains(secret), "{line}");
        }
        assert_eq!(analyse(&copy, 0x7ff0_0040, locate).rip, "m.dll+0x40");
        // At most MAX_CANDIDATES, innermost first.
        let many: Vec<u8> = (0..100u64)
            .flat_map(|i| (0x7ff0_0100 + i).to_le_bytes())
            .collect();
        let stack = analyse(&many, 0, locate);
        assert_eq!(stack.candidates.len(), MAX_CANDIDATES);
        assert_eq!(stack.candidates[0].0, 0x7ff0_0100);
    }

    /// A resume that fails is tried a second time; if that fails too, the guard tries once more
    /// on the way out; a resume that went through is not repeated.
    #[test]
    fn stall_stack_a_failed_resume_is_retried_and_the_guard_stays_armed() {
        use std::cell::Cell;
        let run = |answers: &[bool]| {
            let calls = Cell::new(0usize);
            let resume = {
                let mut guard = Suspended::new(|| {
                    let n = calls.get();
                    calls.set(n + 1);
                    answers.get(n).copied().unwrap_or(false)
                });
                guard.resume()
            };
            (resume, calls.get())
        };
        assert_eq!(run(&[true]), (Resume::First, 1));
        assert_eq!(run(&[false, true]), (Resume::Retried(2), 2));
        assert_eq!(
            run(&[false, false, true]),
            (Resume::Retried(3), 3),
            "the third try counts"
        );
        let (resume, calls) = run(&[false, false, false, true]);
        assert!(matches!(resume, Resume::Failed(_)), "{resume:?}");
        assert_eq!(calls, 4, "three tries, then the guard's on the way out");
        // Left without a resume (an early return, a panic): the guard resumes.
        let calls = Cell::new(0usize);
        drop(Suspended::new(|| {
            calls.set(calls.get() + 1);
            true
        }));
        assert_eq!(calls.get(), 1);
    }

    #[cfg(all(windows, target_arch = "x86_64"))]
    mod on_windows {
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
        use std::sync::{mpsc, Arc, Mutex};
        use std::time::Duration;

        use windows::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
        use windows::Win32::System::Memory::{
            VirtualAlloc, VirtualFree, VirtualProtect, VirtualQuery, MEMORY_BASIC_INFORMATION,
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_GUARD, PAGE_NOACCESS, PAGE_PROTECTION_FLAGS,
            PAGE_READWRITE,
        };

        use super::super::win::{copy_out, read_region};
        use super::super::*;

        /// The return addresses of the caller's callers, as the calling thread sees them itself.
        #[inline(never)]
        fn own_return_addresses() -> Vec<u64> {
            let mut frames = [std::ptr::null_mut(); 32];
            // SAFETY: a buffer and its length.
            let got = unsafe { RtlCaptureStackBackTrace(0, &mut frames, None) } as usize;
            frames[..got].iter().map(|f| *f as u64).collect()
        }

        /// Blocks in a call of its own until released, having told its id and its callers' return
        /// addresses as it sees them.
        #[inline(never)]
        fn block_here(ready: mpsc::Sender<(u32, Vec<u64>)>, release: mpsc::Receiver<()>) {
            let own = own_return_addresses();
            ready
                .send((current_os_thread(), own))
                .expect("the test waits");
            release
                .recv_timeout(Duration::from_secs(30))
                .expect("released by the test");
        }

        /// A thread blocked in a wait: its stack is copied, its callers' return addresses are among
        /// the candidates, in this test exe, and the thread runs on afterwards.
        #[test]
        fn stall_stack_of_a_blocked_thread_names_its_caller_and_it_runs_on() {
            let (ready_tx, ready_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel();
            let (done_tx, done_rx) = mpsc::channel();
            let blocked = std::thread::spawn(move || {
                block_here(ready_tx, release_rx);
                done_tx.send(()).expect("the test waits");
            });
            let (thread, own) = ready_rx
                .recv_timeout(Duration::from_secs(10))
                .expect("the thread starts");
            std::thread::sleep(Duration::from_millis(300));
            let taken = Snapshot::new().capture(thread).expect("taken");
            release_tx.send(()).expect("the thread waits");
            done_rx
                .recv_timeout(Duration::from_secs(10))
                .expect("resumed: the thread ran on after the capture");
            blocked.join().expect("the thread ends");

            assert_eq!(taken.resume, Resume::First);
            // From the stack pointer to the region's end (the stack's base, for a shallow thread
            // well under a page away) or `COPY_MAX`: some, whole slots, never more.
            assert!(
                taken.copied_bytes > 0
                    && taken.copied_bytes.is_multiple_of(8)
                    && taken.copied_bytes <= COPY_MAX,
                "{}",
                taken.copied_bytes
            );
            println!("blocked thread: {} bytes copied", taken.copied_bytes);
            let stack = taken.stack.as_ref().expect("read");
            let values: Vec<u64> = stack.candidates.iter().map(|(v, _)| *v).collect();
            let texts: Vec<&str> = stack.candidates.iter().map(|(_, t)| t.as_str()).collect();
            // Past `own_return_addresses` (and the binding's wrapper around the system call): the
            // return addresses into `block_here`'s callers.
            assert!(
                own.iter().skip(2).take(3).any(|a| values.contains(a)),
                "{own:x?} in {values:x?} ({texts:?})"
            );
            let exe = std::env::current_exe().expect("the test exe");
            let exe = exe
                .file_name()
                .expect("a name")
                .to_string_lossy()
                .to_ascii_lowercase();
            assert!(
                texts
                    .iter()
                    .any(|t| t.to_ascii_lowercase().starts_with(&exe)),
                "{exe} in {texts:?}"
            );
            assert!(stack.rip.contains(".dll+"), "{}", stack.rip);
        }

        /// A thread that allocates, frees, takes a lock and logs without pause is taken 200 times:
        /// each capture comes back (nothing waits on what the suspended thread holds), and the
        /// thread still runs afterwards.
        #[test]
        fn stall_stack_of_a_thread_busy_with_the_heap_locks_and_logs_never_deadlocks() {
            let stop = Arc::new(AtomicBool::new(false));
            let turns = Arc::new(AtomicU64::new(0));
            let shared = Arc::new(Mutex::new(Vec::<u64>::new()));
            let (ready_tx, ready_rx) = mpsc::channel();
            let busy = {
                let (stop, turns, shared) = (stop.clone(), turns.clone(), shared.clone());
                std::thread::spawn(move || {
                    ready_tx.send(current_os_thread()).expect("the test waits");
                    let mut n = 0u64;
                    while !stop.load(Ordering::Relaxed) {
                        n += 1;
                        let bytes: Vec<u8> = vec![n as u8; 64 + (n % 4096) as usize];
                        let boxed = Box::new(bytes.len());
                        {
                            let mut guard = shared.lock().expect("not poisoned");
                            guard.push(*boxed as u64);
                            if guard.len() > 1024 {
                                guard.clear();
                            }
                        }
                        tracing::debug!(n, len = bytes.len(), "busy thread turn");
                        turns.fetch_add(1, Ordering::Relaxed);
                    }
                })
            };
            let thread = ready_rx
                .recv_timeout(Duration::from_secs(10))
                .expect("the thread starts");
            let mut snapshot = Snapshot::new();
            let started = std::time::Instant::now();
            let mut longest_us = 0;
            for round in 0..200 {
                let taken = snapshot
                    .capture(thread)
                    .unwrap_or_else(|e| panic!("capture {round}: {e}"));
                assert_eq!(taken.resume, Resume::First, "capture {round}");
                assert!(taken.copied_bytes > 0, "capture {round}");
                longest_us = longest_us.max(taken.suspended_us);
            }
            let after = turns.load(Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(100));
            assert!(
                turns.load(Ordering::Relaxed) > after,
                "the thread runs on after 200 captures"
            );
            stop.store(true, Ordering::Relaxed);
            busy.join().expect("the thread ends");
            println!(
                "200 captures of a busy thread in {} ms; longest suspension {longest_us} us",
                started.elapsed().as_millis()
            );
        }

        /// A copy that reaches a page it cannot read stops there, with what it had, and no fault.
        #[test]
        fn stall_stack_copy_stops_cleanly_at_an_unreadable_page() {
            const PAGE: usize = 4096;
            // SAFETY: a fresh allocation of two pages, the second then made unreadable; released.
            unsafe {
                let base = VirtualAlloc(None, 2 * PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
                assert!(!base.is_null());
                std::ptr::write_bytes(base.cast::<u8>(), 0xAB, PAGE);
                let mut old = PAGE_PROTECTION_FLAGS::default();
                VirtualProtect(
                    base.cast::<u8>().add(PAGE).cast(),
                    PAGE,
                    PAGE_NOACCESS,
                    &mut old,
                )
                .expect("protected");
                let start = base as u64;
                let mut buf = vec![0u8; COPY_MAX];
                assert_eq!(copy_out(start, start + 2 * PAGE as u64, &mut buf), PAGE);
                assert!(buf[..PAGE].iter().all(|&b| b == 0xAB));
                assert_eq!(
                    copy_out(start + 100, start + 2 * PAGE as u64, &mut buf),
                    PAGE - 100
                );
                assert_eq!(
                    copy_out(start + PAGE as u64, start + 2 * PAGE as u64, &mut buf),
                    0
                );
                assert_eq!(copy_out(start, start + 2 * PAGE as u64, &mut buf[..10]), 10);
                VirtualFree(base, 0, MEM_RELEASE).expect("released");
            }
        }

        /// A readable page followed by a guard page: the copy stops before the guard page, never
        /// touches it, and the page is still a guard page afterwards; a copy that starts on it
        /// reads nothing.
        #[test]
        fn stall_stack_copy_stops_before_a_guard_page_and_leaves_it_armed() {
            const PAGE: usize = 4096;
            // SAFETY: a fresh allocation of two pages, the second made a guard page; released.
            unsafe {
                let base = VirtualAlloc(None, 2 * PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
                assert!(!base.is_null());
                std::ptr::write_bytes(base.cast::<u8>(), 0xCD, 2 * PAGE);
                let guard = base.cast::<u8>().add(PAGE).cast::<std::ffi::c_void>();
                let mut old = PAGE_PROTECTION_FLAGS::default();
                VirtualProtect(guard, PAGE, PAGE_READWRITE | PAGE_GUARD, &mut old)
                    .expect("protected");
                let start = base as u64;
                let mut buf = vec![0u8; COPY_MAX];
                assert_eq!(read_region(start, start + 2 * PAGE as u64, &mut buf), PAGE);
                assert!(buf[..PAGE].iter().all(|&b| b == 0xCD));
                assert_eq!(
                    read_region(start + PAGE as u64 - 3, start + PAGE as u64 + 4, &mut buf),
                    3,
                    "a probe across the edge reads only its own page"
                );
                assert_eq!(
                    read_region(start + PAGE as u64, start + 2 * PAGE as u64, &mut buf),
                    0
                );
                let mut info = MEMORY_BASIC_INFORMATION::default();
                let got = VirtualQuery(
                    Some(guard.cast_const()),
                    &mut info,
                    std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
                );
                assert_ne!(got, 0);
                assert_ne!(info.Protect.0 & PAGE_GUARD.0, 0, "still a guard page");
                VirtualFree(base, 0, MEM_RELEASE).expect("released");
            }
        }

        #[test]
        fn stall_stack_of_no_such_thread_or_of_itself_is_an_error() {
            let mut snapshot = Snapshot::new();
            let e = snapshot.capture(0).expect_err("no thread 0");
            assert!(e.contains("not opened"), "{e}");
            let e = snapshot
                .capture(current_os_thread())
                .expect_err("not itself");
            assert!(e.contains("its own stack"), "{e}");
        }
    }
}
