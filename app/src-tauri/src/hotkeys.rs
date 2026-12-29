//! The owner's hotkeys on this PC: «Прервать сеанс» (Ctrl+Alt+Backspace by default) ends every
//! session without pausing, «Приостановить доступ» (Ctrl+Alt+P) is the kill switch.
//! They work whether the window is open, hidden or in the tray: registered with Windows
//! (`RegisterHotKey`), not with the window.
//!
//! One thread of its own holds the registrations — they belong to the thread that made them — and
//! runs a message loop: `WM_HOTKEY` from Windows, and an "apply" message from the window's commands
//! (a new combination, or the capture of one in Settings, during which every registration is
//! lifted so that pressing the current combination records it instead of firing it). The thread
//! never waits on another: on a hotkey it hands a command to the orchestrator, shows a toast and
//! reads the agent's state under its short lock.
//!
//! What the window binds is kept in config.json (`afklink_core::owner_hotkeys::HotkeysConfig`).
//! What the thread has registered — exactly that, nothing while nothing is — goes to the guard
//! that keeps a viewer from pressing it through the agent (`HotkeyGuard`). Key names are never
//! logged: actions and outcomes only.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use afklink_core::owner_hotkeys::{Combo, HotkeyAction, HotkeyGuard, HotkeysConfig, Invalid};
use afklink_core::{lock, AgentCommand, AgentControl};
use afklink_i18n::{Locale, NativeText};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, State};

/// How long a capture in Settings may keep the hotkeys lifted before they are put back by
/// themselves: an owner who walked away must not be left without them.
pub(crate) const CAPTURE_LIMIT: Duration = Duration::from_secs(60);

/// How long a window command waits for the hotkey thread to register what it asked, to answer
/// with the outcome. The thread does nothing slow; past this the answer says the last known
/// state, logged.
const APPLY_WAIT: Duration = Duration::from_millis(500);

/// How a combination's registration went, as the window shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Registration {
    /// Not tried yet (the thread has not started), or registered.
    Ok,
    /// Windows refused it: another program (or Windows) holds the combination.
    InUse,
}

/// What the thread is asked to hold, set by the commands and read by the thread on each apply.
struct Want {
    combos: [Option<Combo>; 2],
    /// A capture in Settings is on: nothing registered until it ends (or [`CAPTURE_LIMIT`]).
    capture: bool,
    /// Told when the next apply is done.
    reply: Option<mpsc::SyncSender<()>>,
}

struct Shared {
    want: Mutex<Want>,
    /// The last registration's outcome per action ([`index`]), written by the thread.
    registered: Mutex<[Registration; 2]>,
    /// The hotkey thread's id once its queue exists; 0 before.
    thread: AtomicU32,
}

/// The desktop app's hotkeys: managed state for the commands, shared with the thread.
pub(crate) struct Hotkeys {
    guard: Arc<HotkeyGuard>,
    shared: Arc<Shared>,
}

fn index(action: HotkeyAction) -> usize {
    match action {
        HotkeyAction::EndSession => 0,
        HotkeyAction::Pause => 1,
    }
}

/// The `RegisterHotKey` id of each action, and back.
fn hotkey_id(action: HotkeyAction) -> i32 {
    index(action) as i32 + 1
}

fn action_of_id(id: usize) -> Option<HotkeyAction> {
    HotkeyAction::ALL
        .into_iter()
        .find(|a| hotkey_id(*a) as usize == id)
}

fn combos_of(cfg: &HotkeysConfig) -> [Option<Combo>; 2] {
    HotkeyAction::ALL.map(|a| cfg.binding(a))
}

impl Hotkeys {
    /// The hotkeys as config.json has them: the thread registers them once started ([`start`])
    /// and hands the guard what it registered.
    pub(crate) fn new(guard: Arc<HotkeyGuard>, cfg: &HotkeysConfig) -> Self {
        // Once a load, here: `binding` reads an unreadable one as the default without a word.
        for action in cfg.unreadable() {
            tracing::warn!(
                action = action.as_str(),
                "hotkeys: config.json has a combination this build cannot read; the default is \
                 used until the owner sets one"
            );
        }
        for action in HotkeyAction::ALL {
            if cfg.displaced(action) {
                tracing::info!(
                    action = action.as_str(),
                    "hotkeys: the other action's own combination is this one's default; this one \
                     takes the other's default"
                );
            }
        }
        let combos = combos_of(cfg);
        Self {
            guard,
            shared: Arc::new(Shared {
                want: Mutex::new(Want {
                    combos,
                    capture: false,
                    reply: None,
                }),
                registered: Mutex::new([Registration::Ok; 2]),
                thread: AtomicU32::new(0),
            }),
        }
    }

    /// Ask the thread to hold `combos` (`None`: as now) with the capture `capture` (`None`: as
    /// now), and wait for it at most [`APPLY_WAIT`] when `wait`. Never holds a lock while waiting.
    fn apply(
        &self,
        combos: Option<[Option<Combo>; 2]>,
        capture: Option<bool>,
        why: &str,
        wait: bool,
    ) {
        let (tx, rx) = mpsc::sync_channel(1);
        {
            let mut want = lock(&self.shared.want);
            if let Some(combos) = combos {
                want.combos = combos;
            }
            if let Some(capture) = capture {
                want.capture = capture;
            }
            want.reply = wait.then_some(tx);
        }
        let thread = self.shared.thread.load(Ordering::SeqCst);
        if thread == 0 {
            tracing::debug!(
                why,
                "hotkeys: the thread has not started; it applies this as it starts"
            );
            return;
        }
        if let Err(e) = post_apply(thread) {
            tracing::warn!(
                why,
                "hotkeys: the change was not handed to the hotkey thread: {e}"
            );
            return;
        }
        if wait {
            match rx.recv_timeout(APPLY_WAIT) {
                Ok(()) => tracing::debug!(why, "hotkeys: applied by the hotkey thread"),
                Err(e) => tracing::warn!(
                    why,
                    wait_ms = APPLY_WAIT.as_millis() as u64,
                    "hotkeys: the hotkey thread did not confirm the change ({e}); the answer says \
                     the last known registration"
                ),
            }
        }
    }

    fn dto(&self, cfg: &HotkeysConfig) -> HotkeysDto {
        let registered = *lock(&self.shared.registered);
        let one = |action: HotkeyAction| {
            let combo = cfg.binding(action);
            HotkeyDto {
                label: combo.as_ref().map(|c| label(c, self.guard.probe())),
                is_default: cfg.is_default_for(action),
                state: match (combo, registered[index(action)]) {
                    (None, _) => "off",
                    (Some(_), Registration::Ok) => "ok",
                    (Some(_), Registration::InUse) => "in_use",
                },
            }
        };
        HotkeysDto {
            end_session: one(HotkeyAction::EndSession),
            pause: one(HotkeyAction::Pause),
        }
    }

    /// Register again any bound combination Windows refused last time (the program holding it may
    /// have let go): before the window is answered, waiting as a change does. Not during a capture.
    fn retry_in_use(&self, cfg: &HotkeysConfig) {
        let registered = *lock(&self.shared.registered);
        let refused = HotkeyAction::ALL
            .into_iter()
            .any(|a| registered[index(a)] == Registration::InUse && cfg.binding(a).is_some());
        if refused && !lock(&self.shared.want).capture {
            self.apply(None, None, "retry in use", true);
        }
    }

    /// A capture in Settings begins or ends.
    pub(crate) fn capture(&self, active: bool) {
        self.apply(None, Some(active), "capture", true);
    }

    /// Whether Settings is recording a hotkey now.
    pub(crate) fn capturing(&self) -> bool {
        lock(&self.shared.want).capture
    }

    /// The window was hidden: a capture still on ends here (the owner cannot finish it).
    pub(crate) fn window_hidden(&self) {
        if self.capturing() {
            tracing::debug!("hotkeys: capture ended by itself: the window was hidden");
            self.apply(None, Some(false), "window hidden during a capture", false);
        }
    }
}

/// A combination as the window shows it: `Ctrl+Shift+F3`, `Ctrl+Alt+Q` — a letter or digit by
/// the key's virtual key on this layout (what is printed on it), else by its code.
fn label(combo: &Combo, probe: &dyn afklink_core::owner_hotkeys::KeyboardProbe) -> String {
    let key = match probe.vk(&combo.code) {
        Some(vk @ (0x30..=0x39 | 0x41..=0x5A)) => char::from(vk as u8).to_string(),
        Some(vk @ 0x70..=0x87) => format!("F{}", vk - 0x6F),
        _ => key_label(&combo.code),
    };
    let mut parts: Vec<&str> = Vec::new();
    for (on, name) in [
        (combo.ctrl, "Ctrl"),
        (combo.alt, "Alt"),
        (combo.shift, "Shift"),
        (combo.win, "Win"),
    ] {
        if on {
            parts.push(name);
        }
    }
    parts.push(&key);
    parts.join("+")
}

/// A key's name from its code, for keys that are not letters, digits or F-keys.
fn key_label(code: &str) -> String {
    if let Some(rest) = code
        .strip_prefix("Key")
        .or_else(|| code.strip_prefix("Digit"))
    {
        return rest.to_string();
    }
    if let Some(rest) = code.strip_prefix("Numpad") {
        return format!("Num {rest}");
    }
    if let Some(rest) = code.strip_prefix("Arrow") {
        return rest.to_string();
    }
    match code {
        "Escape" => "Esc".into(),
        "Delete" => "Del".into(),
        "Insert" => "Ins".into(),
        "PageUp" => "PgUp".into(),
        "PageDown" => "PgDn".into(),
        other => other.into(),
    }
}

/// Every check a combination from the window passes before it is bound: the rules of
/// [`Combo::check`], a key Windows has, and not the other action's combination. An action standing
/// on this one's default only because this one holds its own (`HotkeysConfig::displaced`) moves
/// with the change, so it is judged by where it ends up: «По умолчанию» here frees both.
fn validate(
    action: HotkeyAction,
    combo: &Combo,
    cfg: &HotkeysConfig,
    probe: &dyn afklink_core::owner_hotkeys::KeyboardProbe,
) -> Result<(), &'static str> {
    combo.check().map_err(Invalid::as_str)?;
    let Some(vk) = probe.vk(&combo.code) else {
        return Err(Invalid::UnknownKey.as_str());
    };
    let other = if cfg.displaced(action.other()) {
        let mut next = cfg.clone();
        next.set(action, Some(combo));
        next.binding(action.other())
    } else {
        cfg.binding(action.other())
    };
    if let Some(other) = other {
        let same_key = probe.vk(&other.code) == Some(vk);
        if same_key && other.mods() == combo.mods() {
            return Err("duplicate");
        }
    }
    Ok(())
}

/// What the window sends after a capture: the key event's modifiers and its `code`.
#[derive(Debug, Deserialize)]
pub(crate) struct KeyComboDto {
    ctrl: bool,
    alt: bool,
    shift: bool,
    win: bool,
    code: String,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub(crate) struct HotkeyDto {
    label: Option<String>,
    is_default: bool,
    state: &'static str,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub(crate) struct HotkeysDto {
    end_session: HotkeyDto,
    pause: HotkeyDto,
}

fn parse_action(action: &str) -> Result<HotkeyAction, String> {
    HotkeyAction::parse(action).ok_or_else(|| {
        tracing::debug!("hotkeys: a command for an action this build does not have; refused");
        "unknown_action".to_string()
    })
}

/// Bind `action` to `combo` (`None`: off) after the checks, save config.json and register it.
/// Refused: nothing changes. The change holds from now on, whenever the file takes it.
fn change(
    control: &AgentControl,
    hotkeys: &Hotkeys,
    action: HotkeyAction,
    combo: Option<Combo>,
    why: &'static str,
) -> Result<HotkeysDto, String> {
    let combos = {
        let mut cfg = lock(&control.config);
        if let Some(combo) = &combo {
            if let Err(refusal) = validate(action, combo, &cfg.hotkeys, hotkeys.guard.probe()) {
                tracing::debug!(
                    action = action.as_str(),
                    why,
                    refusal,
                    "hotkeys: combination refused; the binding stays as it was"
                );
                return Err(refusal.to_string());
            }
        }
        match why {
            "reset" => cfg.hotkeys.reset(action),
            _ => cfg.hotkeys.set(action, combo.as_ref()),
        }
        let off = cfg.hotkeys.binding(action).is_none();
        let default = cfg.hotkeys.is_default_for(action);
        let other_default = cfg.hotkeys.is_default_for(action.other());
        cfg.save();
        tracing::info!(
            action = action.as_str(),
            why,
            off,
            default,
            other_default,
            "hotkeys: the owner changed a combination"
        );
        combos_of(&cfg.hotkeys)
    };
    hotkeys.apply(Some(combos), None, why, true);
    let cfg = lock(&control.config).hotkeys.clone();
    Ok(hotkeys.dto(&cfg))
}

/// Run a command that may wait for the hotkey thread ([`APPLY_WAIT`]) on the blocking pool: a
/// command without `async` runs on the main thread, which the wait must not hold.
async fn off_main<T: Send + 'static>(
    app: AppHandle,
    what: &'static str,
    work: impl FnOnce(&AgentControl, &Hotkeys) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let done = tauri::async_runtime::spawn_blocking(move || {
        let (Some(control), Some(hotkeys)) =
            (app.try_state::<AgentControl>(), app.try_state::<Hotkeys>())
        else {
            tracing::warn!(
                what,
                "hotkeys: a command before the agent is managed; refused"
            );
            return Err("not_ready".to_string());
        };
        work(&control, &hotkeys)
    })
    .await;
    done.unwrap_or_else(|e| {
        tracing::warn!(what, "hotkeys: the command did not finish: {e}");
        Err("failed".to_string())
    })
}

/// The hotkeys for Settings; a combination Windows refused before is tried again first.
#[tauri::command]
pub(crate) async fn get_hotkeys(app: AppHandle) -> Result<HotkeysDto, String> {
    off_main(app, "get", |control, hotkeys| {
        let cfg = lock(&control.config).hotkeys.clone();
        hotkeys.retry_in_use(&cfg);
        Ok(hotkeys.dto(&cfg))
    })
    .await
}

#[tauri::command]
pub(crate) async fn set_hotkey(
    app: AppHandle,
    action: String,
    combo: Option<KeyComboDto>,
) -> Result<HotkeysDto, String> {
    let action = parse_action(&action)?;
    let combo = combo.map(|c| Combo {
        ctrl: c.ctrl,
        alt: c.alt,
        shift: c.shift,
        win: c.win,
        code: c.code,
    });
    let why = if combo.is_some() { "set" } else { "clear" };
    off_main(app, why, move |control, hotkeys| {
        change(control, hotkeys, action, combo, why)
    })
    .await
}

#[tauri::command]
pub(crate) async fn reset_hotkey(app: AppHandle, action: String) -> Result<HotkeysDto, String> {
    let action = parse_action(&action)?;
    off_main(app, "reset", move |control, hotkeys| {
        change(
            control,
            hotkeys,
            action,
            Some(action.default_combo()),
            "reset",
        )
    })
    .await
}

/// Settings records a new combination: every registration is lifted while `active`, put back when
/// it ends — by this, by [`CAPTURE_LIMIT`] (counted from the latest `true`), or by the window
/// hiding. Answers with the hotkeys as they stand after the thread applied it: on `false`, the
/// outcome of registering them again.
#[tauri::command]
pub(crate) async fn hotkey_capture(app: AppHandle, active: bool) -> Result<HotkeysDto, String> {
    off_main(app, "capture", move |control, hotkeys| {
        tracing::debug!(
            active,
            limit_s = CAPTURE_LIMIT.as_secs(),
            "hotkeys: capture {} in Settings",
            if active {
                "begins: registrations lifted"
            } else {
                "ends: registrations back"
            }
        );
        hotkeys.capture(active);
        let cfg = lock(&control.config).hotkeys.clone();
        Ok(hotkeys.dto(&cfg))
    })
    .await
}

/// «Прервать сеанс» in the window, under the status line.
#[tauri::command]
pub(crate) fn end_sessions(control: State<'_, AgentControl>) {
    let live = lock(&control.state).sessions.len();
    tracing::info!(live, "owner pressed «Прервать сеанс» in the window");
    crate::send_command(&control, AgentCommand::EndSessions, "window");
}

/// What a hotkey does, decided from the agent's state: `live` sessions, `paused`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fired {
    /// End every session: someone is connected, and each one's «{user} отключается» answers.
    EndSessions,
    /// Nobody is connected (at most someone still connecting, whose end shows no toast): ended all
    /// the same, answered by «Нет активных сеансов».
    NothingToEnd,
    /// Pause: answered by the pause's own toast, once it is in force (`PauseToast` in lib.rs). On a
    /// paused PC with someone connected — the pause again: it ends every session and takes the
    /// devices cut off the ones it lets in; each session's «{user} отключается» answers.
    Pause,
    /// Paused already and nobody connected. Sent all the same: someone still connecting, or a
    /// request waiting for its offer, ends at no cost; answered by «Доступ уже приостановлен».
    AlreadyPaused,
}

/// `connected`: the sessions whose peer is connected — the ones the session-ended toast is shown
/// for (`SessionToasts` in lib.rs) — not every session in the state.
fn decide(action: HotkeyAction, connected: usize, paused: bool) -> Fired {
    match action {
        HotkeyAction::EndSession if connected > 0 => Fired::EndSessions,
        HotkeyAction::EndSession => Fired::NothingToEnd,
        HotkeyAction::Pause if paused && connected == 0 => Fired::AlreadyPaused,
        HotkeyAction::Pause => Fired::Pause,
    }
}

/// A hotkey fired: on the hotkey thread. A command handed over without waiting, a toast handed to
/// Windows, the agent's state read under its short lock.
fn fired(app: &AppHandle, locale: Locale, action: HotkeyAction) {
    let Some(control) = app.try_state::<AgentControl>() else {
        tracing::warn!(
            action = action.as_str(),
            "hotkey: fired, but the agent is not running"
        );
        return;
    };
    let (live, connected, paused) = {
        let s = lock(&control.state);
        let connected = s.sessions.iter().filter(|x| x.connected).count();
        (s.sessions.len(), connected, s.paused)
    };
    let fired = decide(action, connected, paused);
    tracing::info!(
        action = action.as_str(),
        live,
        connected,
        paused,
        outcome = ?fired,
        "hotkey pressed"
    );
    let text = match fired {
        Fired::EndSessions => {
            crate::send_command(&control, AgentCommand::EndSessions, "hotkey");
            // The session-ended toast of each («{user} отключается») is the answer: one per press.
            return;
        }
        Fired::NothingToEnd => {
            // Someone still connecting, or a request waiting for its offer (not in the state):
            // ended too, at no cost.
            crate::send_command(&control, AgentCommand::EndSessions, "hotkey");
            NativeText::NotifyNoSessions
        }
        Fired::Pause | Fired::AlreadyPaused => {
            crate::send_command(
                &control,
                AgentCommand::KillSwitch(afklink_core::PauseSource::Hotkey),
                "hotkey",
            );
            if fired == Fired::Pause {
                // No toast from here: whom the pause lets in is known only once it is in force.
                return;
            }
            NativeText::NotifyAlreadyPaused
        }
    };
    let lines = text.toast(locale, &[]);
    match crate::toast::show(app, &lines) {
        Ok(()) => tracing::debug!(
            action = action.as_str(),
            bold = lines.event_template,
            "hotkey toast handed to Windows"
        ),
        Err(e) => tracing::warn!(action = action.as_str(), "hotkey toast not shown: {e}"),
    }
}

#[cfg(windows)]
fn post_apply(thread: u32) -> Result<(), String> {
    win::post_apply(thread)
}

#[cfg(not(windows))]
fn post_apply(_thread: u32) -> Result<(), String> {
    Err("no hotkey thread off Windows".into())
}

/// Start the hotkey thread: it registers what config.json binds and listens for the rest of the
/// process. Failing to start (which only a broken system does) is warned and costs the hotkeys.
#[cfg(windows)]
pub(crate) fn start(app: AppHandle, locale: Locale) {
    let Some(hotkeys) = app.try_state::<Hotkeys>() else {
        tracing::warn!("hotkeys: not managed; no hotkeys this run");
        return;
    };
    let shared = Arc::clone(&hotkeys.shared);
    let guard = Arc::clone(&hotkeys.guard);
    let spawned = std::thread::Builder::new()
        .name("afklink-hotkeys".into())
        .spawn(move || win::run(&app, locale, &shared, &guard));
    if let Err(e) = spawned {
        tracing::warn!("hotkeys: the hotkey thread did not start ({e}): no hotkeys this run");
    }
}

#[cfg(not(windows))]
pub(crate) fn start(_app: AppHandle, _locale: Locale) {
    tracing::debug!("hotkeys: not on Windows; nothing registered");
}

#[cfg(windows)]
mod win {
    use std::sync::atomic::Ordering;

    use afklink_core::lock;
    use afklink_core::owner_hotkeys::{HotkeyAction, HotkeyGuard};
    use afklink_i18n::Locale;
    use tauri::AppHandle;
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_NOREPEAT,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetMessageW, KillTimer, PeekMessageW, PostThreadMessageW, SetTimer, MSG, PM_NOREMOVE,
        WM_APP, WM_HOTKEY, WM_TIMER,
    };

    use super::{action_of_id, fired, hotkey_id, index, Registration, Shared, CAPTURE_LIMIT};

    /// "Apply what `Shared::want` says": from the window's commands.
    const WM_APPLY: u32 = WM_APP + 0x48;

    pub(super) fn post_apply(thread: u32) -> Result<(), String> {
        // SAFETY: plain values; a thread id that had a queue (it may have ended: then an error).
        unsafe { PostThreadMessageW(thread, WM_APPLY, WPARAM(0), LPARAM(0)) }
            .map_err(|e| e.to_string())
    }

    /// The thread's own state: which ids are registered now, and the capture's timer.
    struct Held {
        registered: [bool; 2],
        timer: usize,
    }

    pub(super) fn run(app: &AppHandle, locale: Locale, shared: &Shared, guard: &HotkeyGuard) {
        let mut msg = MSG::default();
        // The queue exists once the thread has peeked: only then can a command post to it.
        // SAFETY: our own MSG; nothing is removed.
        let _ = unsafe { PeekMessageW(&mut msg, None, WM_APP, WM_APP, PM_NOREMOVE) };
        // SAFETY: no arguments.
        shared
            .thread
            .store(unsafe { GetCurrentThreadId() }, Ordering::SeqCst);
        let mut held = Held {
            registered: [false; 2],
            timer: 0,
        };
        apply(shared, guard, &mut held, "start");
        tracing::info!("hotkeys: listening (window open, hidden or in the tray)");
        loop {
            // SAFETY: a message for this thread into our own MSG.
            let got = unsafe { GetMessageW(&mut msg, None, 0, 0) };
            match got.0 {
                0 => {
                    tracing::debug!("hotkeys: WM_QUIT; the hotkey thread ends");
                    unregister_all(guard, &mut held, "the thread ends");
                    return;
                }
                -1 => {
                    tracing::warn!(
                        "hotkeys: GetMessageW failed ({}); the hotkey thread ends, no hotkeys",
                        std::io::Error::last_os_error()
                    );
                    unregister_all(guard, &mut held, "the thread fails");
                    return;
                }
                _ => {}
            }
            match msg.message {
                WM_HOTKEY => match action_of_id(msg.wParam.0) {
                    Some(action) => fired(app, locale, action),
                    None => {
                        tracing::debug!(id = msg.wParam.0, "hotkeys: WM_HOTKEY for no id of ours")
                    }
                },
                WM_APPLY => apply(shared, guard, &mut held, "window"),
                WM_TIMER if held.timer != 0 && msg.wParam.0 == held.timer => {
                    tracing::info!(
                        limit_s = CAPTURE_LIMIT.as_secs(),
                        "hotkeys: a capture in Settings ran past its limit; the hotkeys are back"
                    );
                    lock(&shared.want).capture = false;
                    apply(shared, guard, &mut held, "capture limit");
                }
                other => tracing::trace!(message = other, "hotkeys: another thread message"),
            }
        }
    }

    /// Lift every registration; the guard holds nothing back after it (nothing can fire).
    fn unregister_all(guard: &HotkeyGuard, held: &mut Held, why: &str) {
        for action in HotkeyAction::ALL {
            let i = index(action);
            if !std::mem::take(&mut held.registered[i]) {
                continue;
            }
            // SAFETY: an id this thread registered, on this thread.
            if let Err(e) = unsafe { UnregisterHotKey(None, hotkey_id(action)) } {
                tracing::warn!(
                    action = action.as_str(),
                    why,
                    "hotkeys: UnregisterHotKey failed: {e}"
                );
            }
        }
        // Only now: never a live registration while the guard is empty.
        guard.set(Vec::new());
    }

    /// Hold what `shared.want` says: lift every registration, then — unless a capture is on —
    /// register each bound combination, record how it went and hand the guard exactly what was
    /// registered; answer the command that asked.
    fn apply(shared: &Shared, guard: &HotkeyGuard, held: &mut Held, why: &str) {
        let (combos, capture, reply) = {
            let mut want = lock(&shared.want);
            (want.combos.clone(), want.capture, want.reply.take())
        };
        unregister_all(guard, held, why);
        if capture {
            if held.timer == 0 {
                // SAFETY: a thread timer (no window, no procedure): WM_TIMER to this queue.
                held.timer = unsafe { SetTimer(None, 0, CAPTURE_LIMIT.as_millis() as u32, None) };
                if held.timer == 0 {
                    tracing::warn!(
                        "hotkeys: the capture's timer was not set ({}); the hotkeys come back when \
                         the capture ends or the window hides",
                        std::io::Error::last_os_error()
                    );
                }
            }
            tracing::debug!(why, "hotkeys: lifted for a capture in Settings");
        } else {
            if held.timer != 0 {
                // SAFETY: the thread timer set above, on this thread.
                if let Err(e) = unsafe { KillTimer(None, std::mem::take(&mut held.timer)) } {
                    tracing::debug!("hotkeys: the capture's timer was not killed: {e}");
                }
            }
            let mut outcome = [Registration::Ok; 2];
            // Each combination with the virtual key its key makes on this layout now: the one it
            // is registered with, and what Windows fires on whatever the layout does later.
            let mut wanted = Vec::new();
            for action in HotkeyAction::ALL {
                let i = index(action);
                let Some(combo) = &combos[i] else {
                    tracing::debug!(
                        action = action.as_str(),
                        why,
                        "hotkeys: off; not registered"
                    );
                    continue;
                };
                let Some(vk) = guard.probe().vk(&combo.code) else {
                    tracing::warn!(
                        action = action.as_str(),
                        "hotkeys: the combination's key has no virtual key; not registered"
                    );
                    outcome[i] = Registration::InUse;
                    continue;
                };
                wanted.push((action, combo.mods(), vk));
            }
            // Held back from the moment one may fire: the guard first, narrowed below to what
            // Windows took.
            guard.set(wanted.clone());
            let mut registered = Vec::new();
            for (action, mods_bits, vk) in wanted {
                let i = index(action);
                let mods = HOT_KEY_MODIFIERS(u32::from(mods_bits)) | MOD_NOREPEAT;
                // SAFETY: plain values; registered to this thread's queue (no window).
                match unsafe { RegisterHotKey(None, hotkey_id(action), mods, u32::from(vk)) } {
                    Ok(()) => {
                        held.registered[i] = true;
                        registered.push((action, mods_bits, vk));
                        tracing::debug!(action = action.as_str(), why, "hotkeys: registered");
                    }
                    Err(e) => {
                        outcome[i] = Registration::InUse;
                        tracing::warn!(
                            action = action.as_str(),
                            why,
                            hresult = e.code().0,
                            "hotkeys: Windows refused the combination ({e}): another program or \
                             Windows holds it; Settings says «Сочетание уже используется»"
                        );
                    }
                }
            }
            guard.set(registered);
            *lock(&shared.registered) = outcome;
        }
        if let Some(reply) = reply {
            // The command may have stopped waiting: nothing to tell then.
            let _ = reply.try_send(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use afklink_core::owner_hotkeys::KeyboardProbe;

    struct UsKeyboard;
    impl KeyboardProbe for UsKeyboard {
        fn modifiers(&self) -> u8 {
            0
        }
        /// The US positions' keys, whatever this machine's layout.
        fn vk(&self, code: &str) -> Option<u16> {
            afklink_input::code_to_vk(code).map(|(vk, _)| vk)
        }
    }

    fn combo(text: &str) -> Combo {
        Combo::parse(text).expect("a combination")
    }

    #[test]
    fn labels_say_the_keys_as_printed() {
        assert_eq!(label(&combo("Ctrl+Shift+F3"), &UsKeyboard), "Ctrl+Shift+F3");
        assert_eq!(label(&combo("Ctrl+Alt+KeyQ"), &UsKeyboard), "Ctrl+Alt+Q");
        assert_eq!(
            label(&HotkeyAction::EndSession.default_combo(), &UsKeyboard),
            "Ctrl+Alt+Backspace"
        );
        assert_eq!(
            label(&HotkeyAction::Pause.default_combo(), &UsKeyboard),
            "Ctrl+Alt+P"
        );
        assert_eq!(label(&combo("Win+Digit1"), &UsKeyboard), "Win+1");
        assert_eq!(label(&combo("Ctrl+ArrowUp"), &UsKeyboard), "Ctrl+Up");
        assert_eq!(label(&combo("Alt+Numpad5"), &UsKeyboard), "Alt+Num 5");
    }

    #[test]
    fn a_combination_is_checked_before_it_is_bound() {
        let cfg = HotkeysConfig::default();
        let ok = |text: &str| validate(HotkeyAction::EndSession, &combo(text), &cfg, &UsKeyboard);
        assert_eq!(ok("Ctrl+Alt+KeyQ"), Ok(()));
        assert_eq!(ok("F9"), Ok(()));
        assert_eq!(ok("Ctrl+F3"), Ok(()), "free for the owner to choose");
        assert_eq!(ok("Ctrl+Alt+KeyP"), Err("duplicate"), "the pause's default");
        let shift_q = Combo {
            ctrl: false,
            alt: false,
            shift: true,
            win: false,
            code: "KeyQ".into(),
        };
        assert_eq!(
            validate(HotkeyAction::Pause, &shift_q, &cfg, &UsKeyboard),
            Err("needs_modifier")
        );
        let nothing = Combo {
            code: "Teleport".into(),
            ..combo("Ctrl+F3")
        };
        assert_eq!(
            validate(HotkeyAction::Pause, &nothing, &cfg, &UsKeyboard),
            Err("unknown_key")
        );
        let modifier = Combo {
            code: "ControlLeft".into(),
            ..combo("Ctrl+F3")
        };
        assert_eq!(
            validate(HotkeyAction::Pause, &modifier, &cfg, &UsKeyboard),
            Err("unknown_key")
        );
    }

    /// «Прервать сеанс» was set to what is the pause's default now, so the pause stands on the
    /// free one. From there: recording the same again and «По умолчанию» are taken (the pause goes
    /// back to its own); the pause cannot go back while its default is held.
    #[test]
    fn an_action_moved_by_the_others_choice_does_not_block_the_way_back() {
        let mut cfg = HotkeysConfig::default();
        cfg.set(
            HotkeyAction::EndSession,
            Some(&HotkeyAction::Pause.default_combo()),
        );
        assert_eq!(
            combos_of(&cfg),
            [
                Some(HotkeyAction::Pause.default_combo()),
                Some(HotkeyAction::EndSession.default_combo())
            ]
        );
        let ok = |action, combo: &Combo| validate(action, combo, &cfg, &UsKeyboard);
        assert_eq!(
            ok(
                HotkeyAction::EndSession,
                &HotkeyAction::Pause.default_combo()
            ),
            Ok(()),
            "what it has already"
        );
        assert_eq!(
            ok(
                HotkeyAction::EndSession,
                &HotkeyAction::EndSession.default_combo()
            ),
            Ok(()),
            "back to its default"
        );
        assert_eq!(
            ok(HotkeyAction::Pause, &HotkeyAction::Pause.default_combo()),
            Err("duplicate")
        );
        cfg.reset(HotkeyAction::EndSession);
        assert_eq!(
            combos_of(&cfg),
            HotkeyAction::ALL.map(|a| Some(a.default_combo()))
        );
    }

    #[test]
    fn a_hotkey_does_what_the_state_allows() {
        assert_eq!(
            decide(HotkeyAction::EndSession, 1, false),
            Fired::EndSessions,
            "someone connected: their session-ended toast answers"
        );
        assert_eq!(
            decide(HotkeyAction::EndSession, 0, false),
            Fired::NothingToEnd,
            "nobody connected (a guest only connecting gets no session-ended toast): its own toast"
        );
        assert_eq!(decide(HotkeyAction::Pause, 0, false), Fired::Pause);
        assert_eq!(decide(HotkeyAction::Pause, 2, false), Fired::Pause);
        assert_eq!(
            decide(HotkeyAction::Pause, 0, true),
            Fired::AlreadyPaused,
            "a second press does not resume"
        );
        assert_eq!(
            decide(HotkeyAction::Pause, 1, true),
            Fired::Pause,
            "the owner's device let in on pause: the press cuts it, never «already paused»"
        );
        assert_eq!(
            decide(HotkeyAction::EndSession, 1, true),
            Fired::EndSessions
        );
    }

    #[test]
    fn ids_map_to_actions_and_back() {
        for action in HotkeyAction::ALL {
            assert_eq!(action_of_id(hotkey_id(action) as usize), Some(action));
        }
        assert_eq!(action_of_id(0), None);
    }

    #[test]
    fn the_dto_says_off_default_and_in_use() {
        let guard = Arc::new(HotkeyGuard::new(Box::new(UsKeyboard)));
        let mut cfg = HotkeysConfig::default();
        let hotkeys = Hotkeys::new(guard, &cfg);
        let dto = hotkeys.dto(&cfg);
        assert_eq!(
            dto.end_session,
            HotkeyDto {
                label: Some("Ctrl+Alt+Backspace".into()),
                is_default: true,
                state: "ok"
            }
        );
        cfg.set(HotkeyAction::Pause, None);
        *lock(&hotkeys.shared.registered) = [Registration::InUse, Registration::Ok];
        let dto = hotkeys.dto(&cfg);
        assert_eq!(dto.end_session.state, "in_use");
        assert_eq!(
            dto.pause,
            HotkeyDto {
                label: None,
                is_default: false,
                state: "off"
            }
        );
    }
}
