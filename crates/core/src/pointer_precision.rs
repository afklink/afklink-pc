//! "Enhance pointer precision" (Windows' pointer acceleration) is switched off while a session that
//! may inject input is connected, and the PC owner's own setting is given back when none is left.
//!
//! One hold for the process, with a counter of the sessions' shares (`crate::input_session`: taken
//! when a session's input opens, dropped once it can inject no more, or on any other exit). The
//! rule is applied when a share is taken and the hold has not switched yet: the stored setting
//! (`HKCU\Control Panel\Mouse`) read, and with acceleration on, the marker written and the live
//! value switched off. Stored without acceleration, that take does nothing; a later take applies
//! the rule again. The last share's end gives back the value stored at that moment. Only the live
//! value is ever set, so the stored one always holds the owner's choice.
//!
//! The marker file in the data directory is written only when switching off and deleted only after
//! a give-back that worked: a process that ended without giving the setting back is repaired at the
//! next start ([`PointerPrecisionHold::repair_at_startup`], the desktop app's). Acceleration a program
//! switches on while the hold has it off is switched off again by one call when the planner's
//! settings read (at most once a second) finds it on ([`PointerPrecisionHold::found_on`]).
//!
//! The Windows calls and the marker sit behind [`PrecisionSystem`]; this module is the counter and
//! the rule. Its lock is held for the counter and the calls, never across a wait for another
//! thread: at a take or a give-back one registry read and one `SPI_SETMOUSE`, the marker's write
//! only when switching, its delete only after a give-back; at a re-check one `SPI_SETMOUSE`.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::sync::lock;

/// The marker's file name in the data directory.
pub const MARKER_FILE: &str = "pointer-precision-held";

/// `SPI_GETMOUSE` / `SPI_SETMOUSE`'s three values: the two thresholds and the acceleration
/// (non-zero: "Enhance pointer precision" on).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Acceleration(pub [i32; 3]);

impl Acceleration {
    pub const OFF: Self = Self([0, 0, 0]);

    pub fn is_on(self) -> bool {
        self.0[2] != 0
    }
}

/// What the hold asks of the PC. Every call is short; an error says what failed.
pub trait PrecisionSystem: Send + Sync {
    /// Set the live value for this logon only (`SPI_SETMOUSE`, `fWinIni = 0`).
    fn set_live(&self, value: Acceleration) -> Result<(), String>;
    /// The stored value (`HKCU\Control Panel\Mouse`: `MouseThreshold1`, `MouseThreshold2`,
    /// `MouseSpeed`).
    fn stored(&self) -> Result<Acceleration, String>;
    fn write_marker(&self) -> Result<(), String>;
    fn delete_marker(&self) -> Result<(), String>;
    fn marker_exists(&self) -> Result<bool, String>;
}

/// The marker file: [`MARKER_FILE`] in this directory, or (`None`) in the data directory as it is
/// at each use (`crate::paths::afklink_dir`).
pub struct MarkerFile(pub Option<PathBuf>);

impl MarkerFile {
    fn path(&self) -> Result<PathBuf, String> {
        let dir = match &self.0 {
            Some(dir) => dir.clone(),
            None => crate::paths::afklink_dir().map_err(|e| format!("{e:#}"))?,
        };
        Ok(dir.join(MARKER_FILE))
    }

    /// Written whole (a temporary file renamed over it), as the data directory's other files are.
    pub fn write(&self) -> Result<(), String> {
        let text = b"pointer acceleration is switched off for a session; the stored setting is \
                     applied at the next start\n";
        crate::config::write_whole(&self.path()?, text).map_err(|e| format!("{e:#}"))
    }

    pub fn delete(&self) -> Result<(), String> {
        match std::fs::remove_file(self.path()?) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        }
    }

    pub fn exists(&self) -> Result<bool, String> {
        self.path()?.try_exists().map_err(|e| e.to_string())
    }
}

#[derive(Default)]
struct State {
    holders: usize,
    /// The live value was switched off by this hold, and not given back yet.
    off: bool,
}

pub struct PointerPrecisionHold {
    system: Box<dyn PrecisionSystem>,
    state: Mutex<State>,
}

/// A session's share of the hold; dropping it releases the share (the last gives the setting back).
pub struct PrecisionGuard {
    hold: Arc<PointerPrecisionHold>,
}

impl Drop for PrecisionGuard {
    fn drop(&mut self) {
        self.hold.release();
    }
}

impl PointerPrecisionHold {
    pub fn new(system: Box<dyn PrecisionSystem>) -> Self {
        Self {
            system,
            state: Mutex::new(State::default()),
        }
    }

    /// A session's input opens: its share is counted, and while the hold has not switched, the
    /// rule is applied.
    pub fn acquire(self: &Arc<Self>) -> PrecisionGuard {
        {
            let mut state = lock(&self.state);
            state.holders += 1;
            if state.off {
                tracing::debug!(
                    holders = state.holders,
                    "pointer precision: another session joins the hold (switched off already)"
                );
            } else {
                self.apply_rule(&mut state);
            }
        }
        // Made with the lock let go: its drop takes it.
        PrecisionGuard { hold: self.clone() }
    }

    /// The rule, for a share being taken: the stored setting read now; with acceleration on, the
    /// marker written and the live value switched off.
    fn apply_rule(&self, state: &mut State) {
        let stored = match self.system.stored() {
            Ok(stored) => stored,
            Err(error) => {
                tracing::warn!(
                    holders = state.holders,
                    %error,
                    "pointer precision: the stored setting could not be read; left as it is"
                );
                return;
            }
        };
        if !stored.is_on() {
            tracing::debug!(
                holders = state.holders,
                stored = ?stored.0,
                "pointer precision: the stored setting has no acceleration; nothing to do"
            );
            return;
        }
        if let Err(error) = self.system.write_marker() {
            tracing::warn!(
                %error,
                "pointer precision: the marker could not be written; acceleration left on"
            );
            return;
        }
        if let Err(error) = self.system.set_live(Acceleration::OFF) {
            tracing::warn!(
                %error,
                "pointer precision: could not be switched off; acceleration left on (the marker \
                 stays)"
            );
            return;
        }
        state.off = true;
        tracing::info!(
            holders = state.holders,
            stored = ?stored.0,
            "pointer precision: acceleration switched off for the sessions (the stored setting is \
             not changed)"
        );
    }

    /// The planner read acceleration on (at most once a second): while the hold has it off, one
    /// call switches it off again. True when it did.
    pub fn found_on(&self) -> bool {
        let state = lock(&self.state);
        if !state.off {
            return false;
        }
        match self.system.set_live(Acceleration::OFF) {
            Ok(()) => {
                tracing::info!(
                    "pointer precision: acceleration found on during a session; switched off again"
                );
                true
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    "pointer precision: acceleration found on during a session; could not be \
                     switched off again"
                );
                false
            }
        }
    }

    fn release(&self) {
        let mut state = lock(&self.state);
        state.holders -= 1;
        let holders = state.holders;
        tracing::debug!(holders, "pointer precision: a session's share ended");
        if holders > 0 {
            return;
        }
        if !std::mem::take(&mut state.off) {
            tracing::debug!(
                "pointer precision: the last share went; nothing was switched off, nothing to give \
                 back"
            );
            return;
        }
        self.give_back("the last session that may inject input ended");
    }

    /// The stored value applied as the live one, then the marker deleted. A failure leaves the
    /// marker for the next start.
    fn give_back(&self, why: &str) {
        let applied = self.system.stored().and_then(|stored| {
            self.system.set_live(stored)?;
            Ok(stored)
        });
        let stored = match applied {
            Ok(stored) => stored,
            Err(error) => {
                tracing::warn!(
                    why,
                    %error,
                    "pointer precision: the stored setting could not be given back; the marker \
                     stays for the next start"
                );
                return;
            }
        };
        tracing::info!(
            why,
            applied = ?stored.0,
            "pointer precision: the stored setting given back"
        );
        if let Err(error) = self.system.delete_marker() {
            tracing::warn!(
                %error,
                "pointer precision: the marker could not be deleted after the give-back (the next \
                 start applies the stored setting again)"
            );
        }
    }

    /// At start-up, before any session: a marker left by a process that did not give the setting
    /// back has the stored value applied and is deleted. Without one nothing is touched.
    pub fn repair_at_startup(&self) {
        let _state = lock(&self.state);
        match self.system.marker_exists() {
            Ok(true) => self.give_back("a previous process left it switched off"),
            Ok(false) => tracing::debug!("pointer precision: no marker at start-up; nothing to do"),
            Err(error) => tracing::warn!(
                %error,
                "pointer precision: the marker could not be looked for at start-up"
            ),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
