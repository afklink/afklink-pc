//! Windows toasts without an «AFKLink» title: the event is the bold first line
//! («Вера подключается»), and a second line, where the string has one, is the line under it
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
//! - `tauri-winrt-notification` 0.7 (`create_template`) writes the title as the first `<text>` of the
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
//! Windows the toast is therefore built here as the plugin's notifier builds it — the title, an empty
//! subtitle, the body, no sound, the app id by the plugin's rule
//! ([`toast_identity::toast_sender`](crate::toast_identity::toast_sender)) — and shown on Tauri's
//! blocking pool, which logs how it went and how long it took, never with its text. Handing over
//! never waits.
//!
//! ## A press opens the main window
//!
//! Windows tells the process that sent a toast of a press on it (`Activated`) while that process
//! runs: on Windows 11 on the banner and in the notification centre alike, on Windows 10 on the
//! banner only. A press in Windows 10's Action Center comes through a COM class of ours
//! (`toast_activator`). Where that class is on, Windows tells of one press both ways, a few
//! milliseconds apart; opening the window that is already open changes nothing, so the two are not
//! told apart. However they arrive, at most one press waits for the main thread ([`pressed`]). An
//! elevated AFKLink on Windows 10 has no such class, and there a press in Action Center
//! does nothing.
//!
//! For `Activated` the toast is built with `tauri-winrt-notification`, the crate under
//! `notify-rust`: `notify-rust` hands the press only to a thread blocked on it, and a toast can wait
//! in the centre for days. Its `show` drops its reference to the toast's object as it returns; that
//! does not take the handler's registration back (`notify-rust`, too, waits for the press only after
//! that), and the crate has no way to keep the object. How long Windows keeps it is not in the
//! crate's source. The handler runs on a WinRT thread and only hands the press over. Once
//! AFKLink is closed, a press does nothing.
//!
//! A press told this way does not let AFKLink take the foreground: Windows refuses
//! `SetForegroundWindow`, so a main window already open behind another program's would stay there.
//! It is therefore also raised, made always on top and at once not ([`raise_main`]): that puts it
//! above every ordinary window without the foreground. The keyboard focus may stay where it was. The
//! pairing request's window, which opening the main one brings back if it was closed by hand
//! (`focus_main`), stays above it: it is always on top, and the main window ends below those.

use afklink_i18n::ToastLines;
use tauri::{AppHandle, Runtime};

/// Hand `lines` to Windows: the event as the bold line, the detail, if any, under it. `Ok` means
/// handed over, not seen: on Windows the blocking pool shows it and logs how that went.
pub(crate) fn show<R: Runtime>(app: &AppHandle<R>, lines: &ToastLines) -> Result<(), String> {
    hand_over(
        app,
        lines.event_template,
        &lines.event,
        lines.detail.as_deref(),
    )
}

/// [`show`] for a toast with a title of its own over a body (the pairing request's).
pub(crate) fn show_text<R: Runtime>(
    app: &AppHandle<R>,
    title: &'static str,
    body: Option<&str>,
) -> Result<(), String> {
    hand_over(app, title, title, body)
}

/// `template`: the title before any name went in, to tell the toast by in the log.
fn hand_over<R: Runtime>(
    app: &AppHandle<R>,
    template: &'static str,
    title: &str,
    body: Option<&str>,
) -> Result<(), String> {
    #[cfg(windows)]
    {
        let (title, body) = (title.to_string(), body.map(str::to_string));
        let app = app.clone();
        // Not waited for: the toast's outcome is logged on that thread.
        drop(tauri::async_runtime::spawn_blocking(move || {
            show_now(app, template, &title, body.as_deref());
        }));
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = template;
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
fn show_now<R: Runtime>(
    app: AppHandle<R>,
    template: &'static str,
    title: &str,
    body: Option<&str>,
) {
    use tauri_winrt_notification::{Duration, Toast};
    let exe = match tauri::utils::platform::current_exe() {
        Ok(exe) => exe,
        Err(e) => {
            // The plugin refuses the toast the same way.
            tracing::warn!("toast not shown: this exe's path is unknown ({e})");
            return;
        }
    };
    let sender = crate::toast_identity::toast_sender(&exe);
    let app_id = match sender {
        crate::toast_identity::ToastSender::Identifier => app.config().identifier.clone(),
        crate::toast_identity::ToastSender::PowerShell { .. } => Toast::POWERSHELL_APP_ID.into(),
    };
    let toast = Toast::new(&app_id)
        .title(title)
        .text1("")
        .text2(body.unwrap_or_default())
        .sound(None)
        .duration(Duration::Short)
        .on_activated(move |_| {
            pressed(&app, template);
            Ok(())
        });
    let started = std::time::Instant::now();
    let shown = toast.show();
    let took_ms = started.elapsed().as_millis() as u64;
    match shown {
        Ok(()) => tracing::debug!(took_ms, ?sender, "toast shown by Windows"),
        Err(e) => tracing::warn!(took_ms, "toast not shown by Windows: {e}"),
    }
}

/// A toast was pressed: told on a WinRT thread (`Activated`) or on the main thread, inside Windows'
/// COM call (`toast_activator`). The main window comes forward on the main thread, not waited for;
/// a press that comes while one waits for that is dropped, so any number of calls is one errand.
///
/// Posted from the async runtime: asked on the main thread, `run_on_main_thread` would run the
/// window's calls at once, within the COM call and whatever the main thread was waiting in when it
/// came.
#[cfg(windows)]
pub(crate) fn pressed<R: Runtime>(app: &AppHandle<R>, template: &'static str) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static WAITING: AtomicBool = AtomicBool::new(false);
    if WAITING.swap(true, Ordering::SeqCst) {
        tracing::debug!(toast = template, "toast pressed: one press waits already");
        return;
    }
    tracing::debug!(toast = template, "toast pressed: opening the main window");
    let app = app.clone();
    drop(tauri::async_runtime::spawn(async move {
        let handle = app.clone();
        let posted = app.run_on_main_thread(move || {
            WAITING.store(false, Ordering::SeqCst);
            crate::focus_main(&handle);
            raise_main(&handle);
        });
        if let Err(e) = posted {
            WAITING.store(false, Ordering::SeqCst);
            tracing::warn!("toast pressed, the main window not asked for: {e}");
        }
    }));
}

/// On the main thread, where both calls are `SetWindowPos` in place, in this order. The window is
/// never always on top otherwise, so neither is skipped as no change.
#[cfg(windows)]
fn raise_main<R: Runtime>(app: &AppHandle<R>) {
    use tauri::Manager;
    let Some(w) = app.get_webview_window("main") else {
        // Said by `focus_main`.
        return;
    };
    for on_top in [true, false] {
        if let Err(e) = w.set_always_on_top(on_top) {
            tracing::debug!(on_top, "main window: raise failed: {e}");
        }
    }
}
