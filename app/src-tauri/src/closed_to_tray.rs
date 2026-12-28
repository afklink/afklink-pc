//! The cross on the main window hides it, and AFKLink runs on in the tray: a toast says so the first
//! time on this PC, with the way back to the window ([`NativeText::NotifyClosedToTray`]).
//!
//! The check, the save and the toast run on Tauri's blocking pool, and the close does not wait for
//! them: the save waits for the disk, and for up to about a second while an antivirus holds the
//! file. It runs under the config's lock, which that thread waits for and which keeps two closes one
//! after the other.

use afklink_core::AgentControl;
use afklink_i18n::{Locale, NativeText};
use tauri::{AppHandle, Manager, Runtime};

/// The main window was closed by its cross: tell this PC once (`Config::closed_to_tray_told`).
/// Never waits.
pub(crate) fn main_closed<R: Runtime>(app: &AppHandle<R>) {
    let app = app.clone();
    // Not waited for: each outcome is logged there.
    drop(tauri::async_runtime::spawn_blocking(move || tell(&app)));
}

/// On the blocking pool. The config's lock is let go before the toast, which is only handed over.
fn tell<R: Runtime>(app: &AppHandle<R>) {
    {
        let control = app.state::<AgentControl>();
        let mut config = afklink_core::lock(&control.config);
        if config.closed_to_tray_told {
            tracing::debug!("tray toast: not shown, this PC was told already");
            return;
        }
        config.closed_to_tray_told = true;
        if let Err(e) = config.save() {
            tracing::warn!("tray toast: not saved, the next run may show it again: {e:#}");
        }
    }
    let lines = NativeText::NotifyClosedToTray.toast(*app.state::<Locale>(), &[]);
    match crate::toast::show(app, &lines) {
        Ok(()) => tracing::debug!("tray toast handed to Windows: the first close on this PC"),
        Err(e) => tracing::warn!("tray toast not shown: {e}"),
    }
}
