//! The exe paths the window reader has read, each bound to the process instance it was read of.
//! Windows gives a pid out again: a path kept by pid alone would be taken for another program's.

use std::collections::HashMap;

/// A process's full exe path, or why it could not be read.
pub type Read = Result<String, String>;

/// By pid: the instance's start time and its path. `None`: not known to be one instance's; never
/// answered from.
#[derive(Default)]
pub struct ExePaths(HashMap<u32, (Option<u64>, Read)>);

impl ExePaths {
    /// Only the pids `named` keeps: a process that is gone takes its path with it.
    pub fn retain(&mut self, named: impl Fn(u32) -> bool) {
        self.0.retain(|pid, _| named(*pid));
    }

    /// The path of the process `pid` that started at `started`: the kept one while it is of that
    /// instance, else `read` again — and kept for the instance only when `start_now`, asked after
    /// the read, still says the same start. One debug line per instance, and per change where the
    /// start is unreadable.
    pub fn path_of(
        &mut self,
        pid: u32,
        started: Option<u64>,
        read: impl FnOnce() -> Read,
        start_now: impl FnOnce() -> Option<u64>,
    ) -> Read {
        let kept = self.0.get(&pid);
        if let Some((of, path)) = kept {
            if started.is_some() && *of == started {
                return path.clone();
            }
        }
        let path = read();
        let entry = (started.filter(|_| start_now() == started), path.clone());
        if kept != Some(&entry) {
            match &path {
                Ok(p) => tracing::debug!(
                    pid,
                    path = %p,
                    start_known = entry.0.is_some(),
                    "game finder: read the exe path of a process named like the game (limited \
                     information only)"
                ),
                Err(e) => tracing::debug!(
                    pid,
                    start_known = entry.0.is_some(),
                    "game finder: the exe path of a process named like the game could not be \
                     read: {e}"
                ),
            }
        }
        self.0.insert(pid, entry);
        path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = r"C:\A\game.exe";
    const B: &str = r"D:\B\game.exe";

    /// `pid` 7 asked for: its start before the read, its path, its start after it. The answer, and
    /// whether the path was read.
    fn ask(
        paths: &mut ExePaths,
        before: Option<u64>,
        exe: &str,
        after: Option<u64>,
    ) -> (Read, bool) {
        let mut read = false;
        let path = paths.path_of(
            7,
            before,
            || {
                read = true;
                Ok(exe.into())
            },
            || after,
        );
        (path, read)
    }

    /// One instance's path is read once; the pid given to another install's process of the same
    /// name, never seen gone in between, is read again.
    #[test]
    fn a_reused_pid_never_answers_the_old_path() {
        let mut paths = ExePaths::default();
        assert_eq!(ask(&mut paths, Some(1), A, Some(1)), (Ok(A.into()), true));
        assert_eq!(ask(&mut paths, Some(1), B, Some(1)), (Ok(A.into()), false));
        paths.retain(|pid| pid == 7);
        assert_eq!(ask(&mut paths, Some(2), B, Some(2)), (Ok(B.into()), true));
        assert_eq!(ask(&mut paths, Some(2), A, Some(2)), (Ok(B.into()), false));
        paths.retain(|_| false);
        assert_eq!(ask(&mut paths, Some(2), A, Some(2)), (Ok(A.into()), true));
    }

    /// The start unreadable, before the read or after it, or another by then: nothing is kept.
    #[test]
    fn a_path_not_known_to_be_the_instances_is_read_again() {
        for (before, after) in [
            (None, None),
            (None, Some(1)),
            (Some(1), None),
            (Some(1), Some(2)),
        ] {
            let mut paths = ExePaths::default();
            assert_eq!(ask(&mut paths, before, A, after), (Ok(A.into()), true));
            for started in [None, Some(1), Some(2)] {
                let mut paths = ExePaths(paths.0.clone());
                assert_eq!(
                    ask(&mut paths, started, B, started),
                    (Ok(B.into()), true),
                    "{before:?} {after:?}, then {started:?}"
                );
            }
        }
    }
}
