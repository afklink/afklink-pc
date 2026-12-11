//! A game's program started at its own level from the helper's task: the one rule ([`Start::of`])
//! and the one start (`start`). An ordinary game under a task that runs as administrator is
//! started with the shell's token — the owner's ordinary one, in this session — and never as the
//! task when that fails: the failure is the launch's.

use crate::record::RunLevel;

/// How a game's program is started from the task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    /// As the task: the game needs the task's level.
    AsTask,
    /// With the shell's token: an ordinary game under a task that runs as administrator.
    Unelevated,
}

impl Start {
    /// Below the task's level, the shell's token; otherwise as the task. A game above the task's
    /// level does not exist: the task runs at the highest of the record's games
    /// ([`crate::task_level`]), and a record names no level of the task's own.
    pub fn of(task: RunLevel, game: RunLevel) -> Self {
        if task == RunLevel::Highest && game == RunLevel::Lua {
            Self::Unelevated
        } else {
            Self::AsTask
        }
    }
}

/// A token's elevation type (`TokenElevationType`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Elevation {
    /// No split token: UAC off, or a standard user.
    Default,
    /// The elevated half of a split token.
    Full,
    /// The filtered half: the owner's ordinary programs'.
    Limited,
    Unknown(i32),
}

/// Whether the shell's token may start an ordinary game: of this session (read from the token
/// itself) and this user, not the elevated half of a split token, without UI access. `Default`
/// is taken (UAC off: the owner's programs all run with the full token). The one decision on the
/// token's ceiling: whatever window Windows calls the shell's, no administrator token passes.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn accept_shell_token(
    token_session: u32,
    own_session: u32,
    same_user: bool,
    elevation: Elevation,
    ui_access: bool,
) -> Result<(), String> {
    if token_session != own_session {
        return Err(format!(
            "of session {token_session}, not this one ({own_session})"
        ));
    }
    if !same_user {
        return Err("another user's".into());
    }
    if !matches!(elevation, Elevation::Default | Elevation::Limited) {
        return Err(format!("elevation {elevation:?}: an administrator token"));
    }
    if ui_access {
        return Err("with UI access".into());
    }
    Ok(())
}

#[cfg(windows)]
pub(crate) use imp::{start, Started};

#[cfg(windows)]
mod imp {
    use std::mem::{size_of, size_of_val};
    use std::os::windows::process::CommandExt;
    use std::path::Path;
    use std::process::{Child, Command, Stdio};

    use windows::core::{HSTRING, PWSTR};
    use windows::Win32::Foundation::{
        ERROR_ELEVATION_REQUIRED, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows::Win32::Security::{
        DuplicateTokenEx, EqualSid, GetTokenInformation, SecurityImpersonation, TokenElevationType,
        TokenPrimary, TokenSessionId, TokenUIAccess, TokenUser, PSID, TOKEN_ADJUST_DEFAULT,
        TOKEN_ADJUST_SESSIONID, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_INFORMATION_CLASS,
        TOKEN_QUERY, TOKEN_USER,
    };
    use windows::Win32::System::Threading::{
        CreateProcessWithTokenW, GetCurrentProcess, GetExitCodeProcess, OpenProcess,
        OpenProcessToken, WaitForSingleObject, CREATE_PROCESS_LOGON_FLAGS, NORMAL_PRIORITY_CLASS,
        PROCESS_INFORMATION, PROCESS_QUERY_INFORMATION, STARTF_USESHOWWINDOW, STARTUPINFOW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetShellWindow, GetWindowThreadProcessId, SW_SHOWNORMAL,
    };

    use super::{accept_shell_token, Elevation, Start};
    use crate::log::{Level, Log};
    use crate::supervisor::LaunchError;
    use crate::windows::Handle;

    /// An exit: its code, else why it is not known.
    pub(crate) type Exit = (Option<i32>, Option<String>);

    /// A process the helper started, kept for its exit code only; dropping it does not end it.
    pub(crate) enum Started {
        Child(Child),
        Process(u32, Handle),
    }

    impl Started {
        pub(crate) fn id(&self) -> u32 {
            match self {
                Self::Child(child) => child.id(),
                Self::Process(pid, _) => *pid,
            }
        }

        /// `Ok(None)`: still running; `Ok(Some((code, note)))`: exited — its code if read, else
        /// why not; `Err`: the wait failed, nothing known.
        pub(crate) fn try_wait(&mut self) -> Result<Option<Exit>, String> {
            match self {
                Self::Child(child) => Ok(match child.try_wait() {
                    Ok(status) => status.map(|s| (s.code(), None)),
                    Err(_) => Some((None, None)),
                }),
                Self::Process(_, process) => {
                    // SAFETY: a zero timeout on the handle this owns: a test, not a wait.
                    match unsafe { WaitForSingleObject(process.0, 0) } {
                        WAIT_TIMEOUT => return Ok(None),
                        WAIT_OBJECT_0 => {}
                        other => {
                            return Err(format!(
                                "the wait answered {:#x}: {}",
                                other.0,
                                std::io::Error::last_os_error()
                            ))
                        }
                    }
                    let mut code = 0u32;
                    // SAFETY: the process handle CreateProcessWithTokenW returned, a live output.
                    Ok(Some(
                        match unsafe { GetExitCodeProcess(process.0, &mut code) } {
                            Ok(()) => (Some(code as i32), None),
                            Err(e) => (
                                None,
                                Some(format!("its code not read: {e} ({:#x})", e.code().0)),
                            ),
                        },
                    ))
                }
            }
        }
    }

    /// Start `exe` with no arguments, in its folder, at normal priority (as from Explorer), the way
    /// `how` says. Nothing else is tried after a failure.
    pub(crate) fn start(exe: &str, how: Start, log: &mut impl Log) -> Result<Started, LaunchError> {
        let path = Path::new(exe);
        if how == Start::Unelevated {
            return unelevated(path, log);
        }
        let mut command = Command::new(path);
        if let Some(folder) = path.parent() {
            command.current_dir(folder);
        }
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            // A process started without a priority class takes the helper's own when that is
            // below normal, and a task registered at the default priority runs below normal.
            .creation_flags(NORMAL_PRIORITY_CLASS.0);
        match command.spawn() {
            Ok(child) => Ok(Started::Child(child)),
            Err(e) if e.raw_os_error() == Some(ERROR_ELEVATION_REQUIRED.0 as i32) => {
                Err(LaunchError::ElevationRequired)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Err(LaunchError::NotFound(e.to_string()))
            }
            Err(e) => Err(LaunchError::Other(e.to_string())),
        }
    }

    /// With the shell's token, if [`accept_shell_token`] takes it. Each step's failure says the
    /// step and Windows' error; Windows asking for elevation (740) is the start at the task's
    /// level's own outcome.
    fn unelevated(path: &Path, log: &mut impl Log) -> Result<Started, LaunchError> {
        let mut pid = 0;
        // SAFETY: queries with live outputs.
        unsafe { GetWindowThreadProcessId(GetShellWindow(), Some(&mut pid)) };
        if pid == 0 {
            return Err(LaunchError::Other(
                "no shell window to take the ordinary token from".into(),
            ));
        }
        // SAFETY: a process opened for query; closed by Handle.
        let shell = Handle(
            unsafe { OpenProcess(PROCESS_QUERY_INFORMATION, false, pid) }
                .map_err(step("the shell's process"))?,
        );
        let mut token = HANDLE::default();
        // SAFETY: the shell's process handle just opened, a live output.
        unsafe { OpenProcessToken(shell.0, TOKEN_DUPLICATE, &mut token) }
            .map_err(step("the shell's token"))?;
        let token = Handle(token);
        let mut primary = HANDLE::default();
        let access = TOKEN_ASSIGN_PRIMARY
            | TOKEN_DUPLICATE
            | TOKEN_QUERY
            | TOKEN_ADJUST_DEFAULT
            | TOKEN_ADJUST_SESSIONID;
        // SAFETY: the token just opened, a live output.
        unsafe {
            DuplicateTokenEx(
                token.0,
                access,
                None,
                SecurityImpersonation,
                TokenPrimary,
                &mut primary,
            )
        }
        .map_err(step("DuplicateTokenEx"))?;
        let primary = Handle(primary);
        let mut own = HANDLE::default();
        // SAFETY: this process's own pseudo-handle, query access, a live output.
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut own) }
            .map_err(step("this process's token"))?;
        let own = Handle(own);
        let (mut theirs, mut ours) = ([0u64; 16], [0u64; 16]);
        let (theirs, ours) = (user_of(&primary, &mut theirs)?, user_of(&own, &mut ours)?);
        // SAFETY: two SIDs inside the buffers just filled, alive for the call.
        let same_user = unsafe { EqualSid(theirs, ours) }.is_ok();
        let elevation = match token_u32(&primary, TokenElevationType, "its elevation")? {
            1 => Elevation::Default,
            2 => Elevation::Full,
            3 => Elevation::Limited,
            other => Elevation::Unknown(other as i32),
        };
        let verdict = accept_shell_token(
            token_u32(&primary, TokenSessionId, "its session")?,
            token_u32(&own, TokenSessionId, "this process's session")?,
            same_user,
            elevation,
            token_u32(&primary, TokenUIAccess, "its UI access")? != 0,
        );
        log.line(
            Level::Debug,
            &format!(
                "the shell's token (pid {pid}): elevation {elevation:?}, {}",
                match &verdict {
                    Ok(()) => "accepted".to_string(),
                    Err(why) => format!("refused: {why}"),
                }
            ),
        );
        verdict.map_err(|why| {
            LaunchError::Other(format!("the shell's token (pid {pid}) refused: {why}"))
        })?;
        let mut desktop: Vec<u16> = "winsta0\\default\0".encode_utf16().collect();
        let mut line: Vec<u16> = format!("\"{}\"\0", path.display()).encode_utf16().collect();
        let startup = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            lpDesktop: PWSTR(desktop.as_mut_ptr()),
            dwFlags: STARTF_USESHOWWINDOW,
            wShowWindow: SW_SHOWNORMAL.0 as u16,
            ..Default::default()
        };
        let mut started = PROCESS_INFORMATION::default();
        let folder = HSTRING::from(path.parent().unwrap_or(path));
        // SAFETY: a primary token, NUL-terminated strings and structures alive for the call.
        unsafe {
            CreateProcessWithTokenW(
                primary.0,
                CREATE_PROCESS_LOGON_FLAGS(0),
                &HSTRING::from(path),
                Some(PWSTR(line.as_mut_ptr())),
                NORMAL_PRIORITY_CLASS,
                None,
                &folder,
                &startup,
                &mut started,
            )
        }
        .map_err(|e| {
            if e.code() == ERROR_ELEVATION_REQUIRED.to_hresult() {
                LaunchError::ElevationRequired
            } else {
                step("CreateProcessWithTokenW")(e)
            }
        })?;
        drop(Handle(started.hThread));
        Ok(Started::Process(
            started.dwProcessId,
            Handle(started.hProcess),
        ))
    }

    /// A failed step, with Windows' error.
    fn step(what: &'static str) -> impl Fn(windows::core::Error) -> LaunchError {
        move |e| LaunchError::Other(format!("{what}: {e} ({:#x})", e.code().0))
    }

    /// A DWORD-sized piece of `token`'s information.
    fn token_u32(
        token: &Handle,
        class: TOKEN_INFORMATION_CLASS,
        what: &'static str,
    ) -> Result<u32, LaunchError> {
        let (mut value, mut len) = (0u32, 0);
        // SAFETY: a u32 output for a DWORD-sized class.
        unsafe {
            GetTokenInformation(
                token.0,
                class,
                Some((&mut value as *mut u32).cast()),
                size_of::<u32>() as u32,
                &mut len,
            )
        }
        .map_err(step(what))?;
        Ok(value)
    }

    /// The user SID of `token`, inside `buffer`.
    fn user_of(token: &Handle, buffer: &mut [u64; 16]) -> Result<PSID, LaunchError> {
        let mut len = 0;
        // SAFETY: a writable buffer of the size given, aligned for TOKEN_USER and its SID.
        unsafe {
            GetTokenInformation(
                token.0,
                TokenUser,
                Some(buffer.as_mut_ptr().cast()),
                size_of_val(buffer) as u32,
                &mut len,
            )
        }
        .map_err(step("GetTokenInformation"))?;
        // SAFETY: GetTokenInformation filled a TOKEN_USER at the buffer's start.
        Ok(unsafe { (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shell's token passes only of this session and user, not the elevated half of a split
    /// token, without UI access; UAC off (`Default`) and the filtered half pass.
    #[test]
    fn only_an_ordinary_shell_token_of_this_session_and_user_passes() {
        let check =
            |session, user, elevation, ui| accept_shell_token(session, 1, user, elevation, ui);
        for (elevation, accepted) in [
            (Elevation::Limited, true),
            (Elevation::Default, true),
            (Elevation::Full, false),
            (Elevation::Unknown(7), false),
        ] {
            assert_eq!(
                check(1, true, elevation, false).is_ok(),
                accepted,
                "{elevation:?}"
            );
        }
        assert!(
            check(2, true, Elevation::Limited, false).is_err(),
            "another session"
        );
        assert!(
            check(1, false, Elevation::Limited, false).is_err(),
            "another user"
        );
        assert!(
            check(1, true, Elevation::Limited, true).is_err(),
            "UI access"
        );
        assert!(
            check(1, true, Elevation::Default, true).is_err(),
            "UI access, UAC off"
        );
    }
}
