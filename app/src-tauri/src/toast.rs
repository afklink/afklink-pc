//! Windows toasts without an «AFKLink» title: the event is the bold first line
//! («Вера управляет ПК»), and a second line, where the string has one, is the line under it
//! («Управление не доходит до игры» over «Установи драйвер в окне AFKLink»). Windows already names
//! the app, with its icon, at the top of every toast, so a bold «AFKLink» would say it twice and
//! take the line the event belongs on. Each line stands alone, without a full stop, so the lines
//! are parted by a line break written into the string, not by a sentence's end, and cut there by
//! `afklink_i18n` ([`NativeText::toast`](afklink_i18n::NativeText::toast),
//! [`TOAST_LINE_BREAK`](afklink_i18n::TOAST_LINE_BREAK)) — before any name goes in.
//!
//! The event goes in as the toast's *title*; a toast given only a body would still get «AFKLink»:
//! - `tauri-plugin-notification` 2.4 (`desktop.rs`, `NotificationBuilder::show`) puts the config's
//!   `productName` in as the title when none is given;
//! - `notify-rust` 4.18 (`windows.rs`, `build_toast`) writes the title as the first `<text>` of the
//!   `ToastGeneric` binding — the one Windows draws bold — then the subtitle (empty here), then the
//!   body. An empty `<text>` takes no line: every toast with a title and a body has had that empty
//!   subtitle between them.
//!
//! The pairing request's toast (`pair_prompt`) has a title of its own, «Запрос на доступ», over
//! «Вера просит доступ к этому ПК» (the request window's heading), and keeps it.
//!
//! Each caller logs what it handed over (the lines' templates — never a name) and a failure.
//!
//! ## Which thread shows it
//!
//! Windows' toast API is a blocking COM call. The plugin (2.5.1, `desktop.rs`) makes it on a task of
//! Tauri's async runtime, where one slow call holds a worker the app's timers and sockets share. On
//! Windows the toast is therefore built here the way the plugin builds it — the same notifier
//! (`notify-rust`), the title, the body, `auto_icon`, the app id by the plugin's rule
//! ([`toast_identity::toast_sender`](crate::toast_identity::toast_sender)) — and shown on Tauri's
//! blocking pool, which logs how it went and how long it took, never with its text. Handing over
//! never waits. A click does what it did through the plugin: nothing (`toast_identity`: no
//! activator).

use afklink_i18n::ToastLines;
use tauri::{AppHandle, Runtime};

/// Hand `lines` to Windows: the event as the bold line, the detail, if any, under it. `Ok` means
/// handed over, not seen: on Windows the blocking pool shows it and logs how that went.
pub(crate) fn show<R: Runtime>(app: &AppHandle<R>, lines: &ToastLines) -> Result<(), String> {
    show_text(app, &lines.event, lines.detail.as_deref())
}

/// [`show`] for a toast with a title of its own over a body (the pairing request's).
pub(crate) fn show_text<R: Runtime>(
    app: &AppHandle<R>,
    title: &str,
    body: Option<&str>,
) -> Result<(), String> {
    #[cfg(windows)]
    {
        let (title, body) = (title.to_string(), body.map(str::to_string));
        let identifier = app.config().identifier.clone();
        // Not waited for: the toast's outcome is logged on that thread.
        drop(tauri::async_runtime::spawn_blocking(move || {
            show_now(&title, body.as_deref(), &identifier);
        }));
        Ok(())
    }
    #[cfg(not(windows))]
    {
        use tauri_plugin_notification::NotificationExt;
        let toast = app.notification().builder().title(title);
        let toast = match body {
            Some(body) => toast.body(body),
            None => toast,
        };
        toast.show().map_err(|e| e.to_string())
    }
}

/// On the blocking pool: show the toast as the plugin would, and log how it went.
#[cfg(windows)]
fn show_now(title: &str, body: Option<&str>, identifier: &str) {
    let exe = match tauri::utils::platform::current_exe() {
        Ok(exe) => exe,
        Err(e) => {
            // The plugin refuses the toast the same way.
            tracing::warn!("toast not shown: this exe's path is unknown ({e})");
            return;
        }
    };
    let mut notification = notify_rust::Notification::new();
    if let Some(body) = body {
        notification.body(body);
    }
    notification.summary(title);
    notification.auto_icon();
    let sender = crate::toast_identity::toast_sender(&exe);
    if sender == crate::toast_identity::ToastSender::Identifier {
        notification.app_id(identifier);
    }
    let started = std::time::Instant::now();
    let shown = notification.show();
    let took_ms = started.elapsed().as_millis() as u64;
    match shown {
        // The handle only reports a click or a dismissal, and nothing acts on either.
        Ok(_) => tracing::debug!(took_ms, ?sender, "toast shown by Windows"),
        Err(e) => tracing::warn!(took_ms, "toast not shown by Windows: {e}"),
    }
}
