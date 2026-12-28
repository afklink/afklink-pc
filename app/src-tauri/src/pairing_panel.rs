//! The window's pairing panel (`PairingDialog`, a dialog in the main window): its openings counted
//! (`pairing_panel_closed`), and the page told when the main window is closed. What it shows is
//! decided by `afklink_core::pairing_view`.
//!
//! Everything here runs on the main thread (commands without `async`, and the window's events). The
//! lock is held for the count alone: never with the state's, never across a send or a Tauri call.
//! The event is written to its queue's file on the blocking pool.

use std::sync::Mutex;

use tauri::{AppHandle, Emitter, Runtime};

use afklink_core::pairing_view::{end_of, Openings};
use afklink_protocol::metrics::AgentEventKind;

/// To the main window: it was closed to the tray, and the pairing panel goes with it.
const CLOSED_EVENT: &str = "pairing-window-closed";

/// The panel's managed state.
#[derive(Default)]
pub(crate) struct Panel(Mutex<Openings>);

impl Panel {
    /// A status read, the PC `clean` or not (`TrustedView::clean`).
    pub(crate) fn look(&self, clean: bool) {
        if afklink_core::lock(&self.0).look(clean) {
            tracing::debug!(
                withheld = !clean,
                "pairing code: {}",
                if clean {
                    "may be shown again"
                } else {
                    "withheld from the window — a session other than the owner's from a confirmed \
                     device is live or pending"
                }
            );
        }
    }

    /// The window asks for a code.
    pub(crate) fn opened(&self, clean: bool) {
        let new = afklink_core::lock(&self.0).open(clean);
        tracing::debug!(new, clean, "pairing panel: opened, or its code asked again");
    }

    /// The window closed the panel, `reason` its word for why: counted once an opening.
    pub(crate) fn closed(&self, reason: Option<&str>) {
        let Some(code) = afklink_core::lock(&self.0).close() else {
            tracing::debug!("pairing panel: closed already; not counted again");
            return;
        };
        let end = end_of(reason);
        let at = afklink_core::agent_events::now_ms();
        // The queue writes its file at once: not on this thread.
        tauri::async_runtime::spawn_blocking(move || {
            afklink_core::agent_events::record_at(
                at,
                AgentEventKind::PairingPanelClosed { end, code },
            );
        });
    }
}

/// The main window is being closed to the tray. The page runs on while hidden and keeps what it
/// shows, so it is told: an open panel it closes itself, by `cancel_pairing` as from its own ✕.
pub(crate) fn window_closed<R: Runtime>(app: &AppHandle<R>) {
    match app.emit_to("main", CLOSED_EVENT, ()) {
        Ok(()) => {
            tracing::debug!("main window closed: its page is told to close the pairing panel")
        }
        Err(e) => tracing::warn!("main window not told to close its pairing panel: {e}"),
    }
}
