//! Remote input injection via WinAPI `SendInput`.
//!
//! Mouse coordinates arrive normalized `[0..1]`; we map them to absolute
//! virtual coordinates `0..=65535` on the primary monitor
//! (`MOUSEEVENTF_ABSOLUTE`). Keyboard `KeyboardEvent.code` strings are mapped
//! to Windows Virtual-Key codes via [`code_to_vk`], and pressed by their hardware scan code
//! ([`key_stroke`]) so games reading DirectInput / raw input see them.
//!
//! ## Held state
//!
//! Every press this injector performs is recorded and not forgotten until the matching
//! release is performed. That ledger is the whole reason this type has state: a button
//! down is not an event, it is a *change of state on someone's desktop*, and if the
//! viewer disappears between the down and the up, nothing else in the system knows the
//! left button is still held. [`SendInputInjector::release_all`] unwinds it.
//!
//! ## Held keys repeat
//!
//! Windows does not auto-repeat a key injected through `SendInput` (a physical or HID keyboard's
//! repeat comes from its driver, which injected keys never pass through), so this injector repeats
//! the last key it holds down itself, at Windows' keyboard delay and rate — see `src/repeat.rs`.
//!
//! ## Relative moves
//!
//! What an `r` does to the cursor — the camera's counts as before, an absolute move onto the viewer's
//! pointer, or a move by exactly the intended distance — is decided per event by the cursor-sync
//! planner (`src/cursor_sync.rs`), one per injector family, which the FakerInput path asks too. An
//! `m` is not the planner's to decide (it is always one absolute move), but it is told of every one,
//! on either path, so an `r` after it does not take it for someone else's motion.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use afklink_core::owner_hotkeys::{HotkeyGuard, Verdict};
use afklink_core::sync::lock;
use afklink_core::traits::{CursorSample, CursorShape, InputInjector};
use afklink_protocol::InputMessage;
use anyhow::Result;

mod keymap;
pub use keymap::{code_to_vk, key_stroke, vk_to_scan, KeyStroke};

// The owner's hotkeys' view of the keyboard (`afklink_core::owner_hotkeys`): the layout mapping is
// pure; the reads are Windows'.
mod hotkey_probe;
use hotkey_probe::hotkey_mods;
pub use hotkey_probe::SystemKeyboard;

// Pure (its Win32 reads sit behind a trait); off Windows only the tests use it.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
mod cursor_sync;
use cursor_sync::{CursorSync, Elevation, Plan, RelEvent, RelPath, Space, WheelTally};

// Reads in physical pixels whatever the process's DPI awareness (the cursor, the screen, a monitor's
// rectangle): the pixels the monitor list and the session's monitor rectangles are in.
#[cfg(windows)]
mod physical;

// The cursor's picture and the window under it, for the cursor report's line per new shape; its
// pixel arithmetic is pure and tested everywhere, its reads are Windows'.
#[cfg(any(windows, test))]
mod cursor_shape;

// Game-only mode's input policy: pure (its Win32 reads sit behind a trait); off Windows only the
// tests use it.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
mod game_guard;

// Which keys reached the PC, for the log — ours by name, every other key counted (`k.src`): pure;
// the game guard keeps it. Off Windows only the tests use it.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
mod key_log;

// A per-event debug line a viewer's flood must not repeat per message (KB-6): pure; off Windows
// only the tests use it.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
mod line_gate;

/// The target of every log line that names a key — a key code, a combination, the language
/// hotkey, the lists of the viewer's keys (`key_log`). Whatever the module that writes it: a reader
/// of the log can tell these lines apart by it, and the desktop app's automatic report leaves them
/// out (the privacy policy: «нажатых клавиш там нет»). Under `afklink`, so the log level's filter
/// treats it like the rest of the crate. `key_log`'s tests hold every such line in the workspace to
/// it.
pub const KEY_NAMES_TARGET: &str = "afklink_input::key_names";

// Whether the viewer's presses reach the window in front («Управление не доходит»): pure; off Windows
// only the tests use it.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
mod reach;

// The last look before viewer input goes to Windows: AFKLink's own windows take none of a guest's.
mod landing;

mod repeat;
// Units shared by both wheel paths; off Windows only the tests use them.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
mod wheel;

// "Enhance pointer precision" off while sessions are connected (`afklink_core::pointer_precision`):
// its Windows side and the process's one hold.
#[cfg(windows)]
mod pointer_precision;

#[cfg(any(windows, test))]
mod fakerinput;
#[cfg(windows)]
pub use fakerinput::FakerInputInjector;
#[cfg(windows)]
pub use fakerinput::{
    DirectHid, HidCursor, HidCursorLook, HidCursorPlan, HidInputPaused, HidKey, HidLanguageSwitch,
    HidLayoutProgress, HidMouse, HidPressHold, HidTextStroke,
};

/// A handle to the process-wide input backend that the desktop app keeps in Tauri managed state so
/// it can react to the owner installing or removing the driver *without a restart* (the CLI does not
/// need this and uses [`create_input_injector`]).
///
/// [`Self::injector`] is what goes into `Backends`; the other two switch a live session's backend:
/// after an install the app re-probes and opens the device ([`Self::refresh_driver`]), and before a
/// removal it closes it ([`Self::release_device_for_maintenance`]) so the open handle does not block
/// the driver's removal. Cloning is cheap (it shares the one backend).
#[derive(Clone)]
pub struct InputBackendHandle {
    injector: Arc<dyn InputInjector>,
    #[cfg(windows)]
    backend: Arc<fakerinput::SessionInputBackend>,
}

impl InputBackendHandle {
    /// The injector to hand to `Backends`.
    pub fn injector(&self) -> Arc<dyn InputInjector> {
        self.injector.clone()
    }

    /// Re-probe the driver and, if it is now present and sessions are live, open it and switch those
    /// sessions to HID at once. `patient` waits briefly for PnP to enumerate a just-installed device.
    /// A no-op off Windows.
    pub fn refresh_driver(&self, patient: bool) {
        #[cfg(windows)]
        self.backend.refresh_driver(patient);
        #[cfg(not(windows))]
        {
            let _ = patient;
            tracing::debug!("refresh_driver: no HID driver backend on this platform");
        }
    }

    /// From now on nothing a viewer sends, by either path, presses the owner's hotkeys in `guard`
    /// (`afklink_core::owner_hotkeys`): the one place they are wired in. The desktop app calls it
    /// once, before any session. A no-op off Windows, where there are no hotkeys.
    pub fn keep_hotkeys(&self, guard: Arc<HotkeyGuard>) {
        #[cfg(windows)]
        self.backend.keep_hotkeys(guard);
        #[cfg(not(windows))]
        {
            let _ = guard;
            tracing::debug!("owner hotkeys: none on this platform");
        }
    }

    /// From now on, when no layout of the PC makes a letter a viewer types, Windows gets that language until the last session ends; one left by an earlier run is taken away. The desktop app
    /// calls it once, past its single-instance lock. Without it no language is put: the CLI has no such
    /// lock, and nobody to take one away after a crash. A no-op off Windows.
    pub fn keep_languages(&self) {
        #[cfg(windows)]
        self.backend.keep_languages();
        #[cfg(not(windows))]
        tracing::debug!("the viewer's language: not on this platform");
    }

    /// The program leaves, its sessions ended: that language is taken away, at most `limit` waited for.
    /// Blocks the calling thread, whose windows keep answering. Repeats do nothing. A no-op off Windows.
    pub fn leave_languages(&self, limit: std::time::Duration) {
        #[cfg(windows)]
        self.backend.leave_languages(limit);
        #[cfg(not(windows))]
        {
            let _ = limit;
            tracing::debug!("the viewer's language: not on this platform");
        }
    }

    /// Close the device for any live session (before the owner removes the driver); those sessions
    /// continue on SendInput. A no-op off Windows.
    pub fn release_device_for_maintenance(&self) {
        #[cfg(windows)]
        self.backend.release_device_for_maintenance();
        #[cfg(not(windows))]
        tracing::debug!("release_device_for_maintenance: no HID driver backend on this platform");
    }
}

/// Build the process-wide input backend and a handle to it. It selects a backend *per session*, not
/// once for the process: the returned value opens no device and sends nothing until a session begins.
///
/// On Windows it is a session-aware selector (see [`fakerinput::SessionInputBackend`]): on the first
/// session's `begin_session` it probes for the FakerInput driver (a read-only probe that sends no
/// report) and, if present, opens it; on the last session's `end_session` it closes it. So installing
/// or removing the driver takes effect without a restart — immediately for a live session through the
/// handle, otherwise on the next session — and between sessions no device handle is held open. Off
/// Windows there is only `SendInput`.
pub fn create_input_backend() -> InputBackendHandle {
    #[cfg(windows)]
    {
        tracing::debug!(
            "input backend selector created; the driver is probed and chosen per session"
        );
        let backend = Arc::new(fakerinput::SessionInputBackend::new());
        InputBackendHandle {
            injector: backend.clone(),
            backend,
        }
    }
    #[cfg(not(windows))]
    {
        tracing::debug!("SendInput selected: FakerInput requires Windows");
        InputBackendHandle {
            injector: Arc::new(SendInputInjector::new()),
        }
    }
}

/// The injector alone, for callers that do not manage the driver at runtime (the CLI).
pub fn create_input_injector() -> Arc<dyn InputInjector> {
    create_input_backend().injector()
}

/// At start-up, before any session, in the desktop app past its single-instance lock: pointer precision a previous process left switched
/// off is given back from the stored setting (`afklink_core::pointer_precision`). Without its
/// marker nothing is touched. A no-op off Windows.
pub fn repair_pointer_precision_at_startup() {
    #[cfg(windows)]
    pointer_precision::process_hold().repair_at_startup();
}

/// Whether `SendInput` cannot reach this window: its process runs elevated and this agent does not,
/// so Windows' UIPI drops the input and says it went — what only the driver gets through. Read the
/// way the foreground window's elevation is for every text, wheel and press (`cursor_sync`): the
/// window's process opened for `PROCESS_QUERY_LIMITED_INFORMATION` and its token for `TOKEN_QUERY`,
/// nothing more — no input, no message, no memory read (the owner's game runs a kernel anti-cheat).
/// The desktop app's «Окно игры» asks it for each window it lists while the driver is missing.
/// `Err` says what could not be read; off Windows, `Ok(false)`.
pub fn window_blocks_sendinput(hwnd: usize) -> Result<bool, String> {
    #[cfg(windows)]
    {
        use cursor_sync::CursorWorld;
        let info = cursor_sync::system::SystemCursor.describe_foreground(hwnd);
        let elevated = info.elevated?;
        let agent = info.agent_elevated?;
        Ok(elevated && !agent)
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
        Ok(false)
    }
}

/// Read-only discovery for the installation UI; no virtual key/button/motion is sent.
pub fn fakerinput_available() -> Result<bool> {
    #[cfg(windows)]
    {
        fakerinput::platform::Device::open().map(|device| device.is_some())
    }
    #[cfg(not(windows))]
    {
        Ok(false)
    }
}

/// `MOUSEEVENTF_ABSOLUTE`'s normalisation range, `0..=65535`.
const ABS_MAX: f64 = 65535.0;

/// The `SendInput` coordinates that put the cursor on pixel `(px, py)` of `monitor`, one other than
/// the primary: `MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK`, normalised over the whole virtual
/// desktop `virt` (`SM_XVIRTUALSCREEN` … `SM_CYVIRTUALSCREEN`, physical pixels). The event must be
/// sent from a thread that is per-monitor-v2 aware (`imp::send_desktop_pixel`): Windows reads the
/// coordinates in the sending thread's view of the desktop, and a DPI-unaware thread's view of a
/// desktop with mixed scales is not the physical one (measured: rows landed at 5/6 of their place
/// with a 125 % monitor beside a 150 % primary).
///
/// Per axis ([`desktop_axis`]) the coordinate is one that Windows' measured reading,
/// `floor(d · size / 65536)`, maps onto the pixel, and that no other plausible reading
/// ([`DESKTOP_READINGS`]: `floor(d · size / 65535)`, and `d · (size − 1) / 65535` floored or rounded,
/// the documented corner-to-corner mapping) maps off the monitor: at a monitor's first or last
/// column or row the pixel's centre alone can land on the monitor next door under the last of them.
/// Among those, the one most readings map onto the pixel itself, then the nearest the centre.
///
/// `None` — nothing is sent — when the pixel is not on the monitor, the monitor not on the virtual
/// desktop, the desktop's size unknown, or no coordinate keeps every reading on the monitor (an
/// axis of the desktop wider than 16-bit coordinates can address: fail closed, never the neighbour).
pub(crate) fn desktop_pixel_abs(
    px: i32,
    py: i32,
    virt: Space,
    monitor: Space,
) -> Option<(i32, i32)> {
    if virt.width <= 0 || virt.height <= 0 || monitor.width <= 0 || monitor.height <= 0 {
        return None;
    }
    let axis = |p: i32, origin: i32, size: i32, m_left: i32, m_size: i32| -> Option<i32> {
        let r = i64::from(p) - i64::from(origin);
        let lo = i64::from(m_left) - i64::from(origin);
        let hi = lo + i64::from(m_size) - 1;
        let size = i64::from(size);
        if !(0..size).contains(&r) || lo < 0 || hi >= size || !(lo..=hi).contains(&r) {
            return None;
        }
        desktop_axis(r, size, (lo, hi))
    };
    Some((
        axis(px, virt.left, virt.width, monitor.left, monitor.width)?,
        axis(py, virt.top, virt.height, monitor.top, monitor.height)?,
    ))
}

/// Readings of a normalised coordinate `d` on an axis of `size` pixels Windows might apply: the pixel
/// offset each maps `d` to, clamped to the axis. The first is the one measured.
pub(crate) const DESKTOP_READINGS: [fn(i64, i64) -> i64; 4] = [
    |d, size| (d * size / 65536).min(size - 1),
    |d, size| (d * size / 65535).min(size - 1),
    |d, size| (d * (size - 1) / 65535).min(size - 1),
    |d, size| ((d * (size - 1) + 32767) / 65535).min(size - 1),
];

/// The coordinate for pixel offset `r` on one axis of `size` pixels whose monitor spans offsets
/// `lo..=hi` ([`desktop_pixel_abs`]). The candidates are the coordinates of a pixel's worth on
/// either side of `r`'s own (a few hundred at most, on a small desktop), checked in integers.
fn desktop_axis(r: i64, size: i64, (lo, hi): (i64, i64)) -> Option<i32> {
    if size <= 1 {
        return Some(0);
    }
    let centre = (((r as f64 + 0.5) / size as f64 * ABS_MAX).round() as i64).clamp(0, 65535);
    let span = 65536 / size + 2;
    let first = ((r * 65536).div_euclid(size) - span).max(0);
    let last = (((r + 1) * 65536).div_euclid(size) + span).min(65535);
    (first..=last)
        .filter(|&d| {
            DESKTOP_READINGS
                .iter()
                .all(|read| (lo..=hi).contains(&read(d, size)))
        })
        .min_by_key(|&d| {
            let measured_off = i64::from(DESKTOP_READINGS[0](d, size) != r);
            let others_off = DESKTOP_READINGS
                .iter()
                .filter(|read| read(d, size) != r)
                .count() as i64;
            (measured_off, others_off, (d - centre).abs())
        })
        .map(|d| d as i32)
}

/// What a monitor's rectangle is checked against before input is mapped onto it: is the monitor
/// still there, with that rectangle? `found` is the rectangle of the monitor that holds the
/// target's centre now (`None`: no monitor does). An empty target never is.
pub(crate) fn monitor_still_there(target: Space, found: Option<Space>) -> bool {
    target.width > 0 && target.height > 0 && found == Some(target)
}

/// What the injector has pressed and not yet released.
#[derive(Debug, Default)]
struct Held {
    /// Mouse buttons, by protocol id (0 = left, 1 = middle, 2 = right).
    buttons: BTreeSet<u8>,
    /// Keys, as the `(vk, extended)` pair actually sent to `SendInput` — the same shape
    /// the release has to use, so a remapped keyboard cannot strand a key.
    keys: BTreeSet<(u16, bool)>,
    /// The code of the last key pressed that repeats: the repeat's, for the owner's hotkeys.
    repeats: String,
}

impl Held {
    /// The modifiers among the keys, as HID keyboard modifier bits.
    fn modifier_bits(&self) -> u8 {
        self.keys
            .iter()
            .map(|&(vk, _)| match vk {
                0xA2 => 0x01, // ControlLeft
                0xA0 => 0x02, // ShiftLeft
                0xA4 => 0x04, // AltLeft
                0x5B => 0x08, // MetaLeft
                0xA3 => 0x10, // ControlRight
                0xA1 => 0x20, // ShiftRight
                0xA5 => 0x40, // AltRight
                0x5C => 0x80, // MetaRight
                _ => 0,
            })
            .fold(0, |bits, bit| bits | bit)
    }

    fn is_empty(&self) -> bool {
        self.buttons.is_empty() && self.keys.is_empty()
    }
}

/// The part of relative moves (`r`) that did not make a whole pixel yet.
///
/// The viewer sends fractions of the screen; `SendInput` moves whole pixels. Rounding every
/// message on its own threw away up to half a pixel each time — and a slow, careful finger stroke
/// is sixty tiny messages a second, most of which rounded to nothing, so the cursor lagged the
/// finger or did not move at all. Carrying the remainder makes the pixels injected over a stroke
/// add up to the fractions sent.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct RelCarry {
    x: f64,
    y: f64,
}

impl RelCarry {
    /// Whole pixels to move for one `r` message on a `w`×`h` screen, keeping what rounding left
    /// over for the next one.
    ///
    /// Each fraction is clamped to one screen, as the wire promises. A fraction that is not a
    /// number moves nothing and leaves the carry untouched — it must not poison every move after
    /// it.
    fn step(&mut self, dx_frac: f64, dy_frac: f64, w: i32, h: i32) -> (i32, i32) {
        if !dx_frac.is_finite() || !dy_frac.is_finite() {
            return (0, 0);
        }
        let fx = dx_frac.clamp(-1.0, 1.0) * f64::from(w) + self.x;
        let fy = dy_frac.clamp(-1.0, 1.0) * f64::from(h) + self.y;
        let (px, py) = (fx.round(), fy.round());
        self.x = fx - px;
        self.y = fy - py;
        (px as i32, py as i32)
    }
}

/// `SendInput`-backed injector (path B: user session, no elevation).
///
/// Cheap to clone: clones share one ledger, which is what makes a release from the
/// session task undo presses performed on any other.
#[derive(Clone)]
pub struct SendInputInjector {
    held: Arc<Mutex<Held>>,
    /// Sub-pixel remainder of relative moves; shared like the ledger.
    rel: Arc<Mutex<RelCarry>>,
    /// Emulated auto-repeat of the last key held down through `SendInput`; shared like the ledger,
    /// so a release through any clone stops it.
    repeat: Arc<repeat::Engine>,
    /// What keeps the session whose key went down last from AFKLink's own windows: the emulated
    /// repeat asks it before each press ([`LedgerSink`]).
    #[cfg_attr(not(windows), allow(dead_code))]
    keys_own: Arc<Mutex<landing::Own>>,
    /// When the cursor will have shown our last motion, by either path.
    motion: landing::Motion,
    /// The cursor-sync planner (`cursor_sync`): what each `r` does to the cursor. Shared like the
    /// ledger — and with the FakerInput path, which plans its moves through this same one, so the
    /// aim, the moves in flight and the learned gain survive a switch between the paths.
    sync: Arc<Mutex<CursorSync>>,
    /// The owner's hotkeys, which no key pressed here may press; empty: none in this process (the
    /// CLI). The driver's path takes them from here too.
    hotkeys: Hotkeys,
}

/// Set once, by the desktop app before any session.
type Hotkeys = Arc<OnceLock<Arc<HotkeyGuard>>>;

/// Whether the owner's hotkeys hold back a key-down of `code` by `SendInput`, about to go with these
/// modifiers of ours down (HID bits). This path's modifiers are in Windows' state as soon as they are
/// sent; those of the driver's reports are judged before a key comes here (`HidRuntime::judge_hotkey`).
fn held_back(hotkeys: &Hotkeys, code: &str, modifiers: u8) -> bool {
    hotkeys
        .get()
        .is_some_and(|guard| guard.judge(code, hotkey_mods(modifiers), 0) != Verdict::Goes)
}

impl Default for SendInputInjector {
    fn default() -> Self {
        let held = Arc::new(Mutex::new(Held::default()));
        #[cfg(windows)]
        let timing: fn() -> repeat::RepeatTiming = repeat::system_timing;
        #[cfg(not(windows))]
        let timing: fn() -> repeat::RepeatTiming = repeat::RepeatTiming::windows_default;
        let sync: Arc<Mutex<CursorSync>> = Arc::default();
        let keys_own: Arc<Mutex<landing::Own>> = Arc::default();
        let motion = landing::Motion::default();
        let hotkeys = Hotkeys::default();
        #[cfg(windows)]
        let desk = Some(Box::new(fakerinput::SystemDesk::new(sync.clone(), motion.clone())) as _);
        #[cfg(not(windows))]
        let desk = None;
        let sink = Arc::new(LedgerSink {
            held: held.clone(),
            own: keys_own.clone(),
            desk: Mutex::new(desk),
            hotkeys: hotkeys.clone(),
            #[cfg(windows)]
            press: Box::new(|key| {
                imp::key(key.0, key.1, true);
            }),
            #[cfg(not(windows))]
            press: Box::new(|_| {}),
        });
        Self {
            held,
            rel: Arc::default(),
            repeat: Arc::new(repeat::Engine::new(sink, timing)),
            keys_own,
            motion,
            sync,
            hotkeys,
        }
    }
}

/// Where the repeat worker presses a key again: through this injector's ledger, so a repeat goes out
/// only for a key still held, and under the ledger lock that every release takes before sending its
/// key-up — a repeat can precede the release, never follow it (see `repeat`).
///
/// Each press is asked about first (`landing`), before the ledger is locked: a window of AFKLink's may
/// have come forward while the key was held.
struct LedgerSink {
    held: Arc<Mutex<Held>>,
    own: Arc<Mutex<landing::Own>>,
    /// The desktop to ask about; `None` off Windows.
    desk: Mutex<Option<Box<dyn landing::Desk + Send>>>,
    hotkeys: Hotkeys,
    press: Box<dyn Fn(repeat::Vk) + Send + Sync>,
}

/// What a repeat that is due comes to.
enum Turn {
    /// Noted there: Mouse Keys may move the cursor by it.
    Press(landing::Motion),
    /// Under Mouse Keys it would click where the cursor is, and that is not known yet: not this time.
    Skip,
    Stop,
}

impl LedgerSink {
    fn turn(&self) -> Turn {
        let own = lock(&self.own).clone();
        let mut desk = lock(&self.desk);
        let (Some(desk), key) = (desk.as_deref_mut(), landing::a_key()) else {
            return Turn::Press(landing::Motion::default());
        };
        if landing::settles_in(&own, &key, desk).is_some() {
            tracing::trace!("key auto-repeat: a turn skipped, our last move has not shown yet");
            Turn::Skip
        } else if landing::may_land(&own, &key, desk, None).is_ok() {
            Turn::Press(landing::moved_by_key(&own, &key, desk))
        } else {
            Turn::Stop
        }
    }
}

impl repeat::Sink for LedgerSink {
    fn repeat(&self, key: repeat::Vk) -> bool {
        let moved = match self.turn() {
            Turn::Stop => return false,
            Turn::Skip => None,
            Turn::Press(moved) => Some(moved),
        };
        let held = lock(&self.held);
        if !held.keys.contains(&key) {
            return false;
        }
        // Under the ledger's lock too: a modifier is booked before it is sent, so none of ours comes
        // down between the question and the press.
        if code_to_vk(&held.repeats) != Some(key)
            || held_back(&self.hotkeys, &held.repeats, held.modifier_bits())
        {
            return false;
        }
        // Pressed with the ledger still locked: that is the ordering guarantee.
        if let Some(motion) = moved {
            motion.around(
                landing::SENDINPUT_SETTLES,
                &mut (),
                |()| Instant::now(),
                |()| (self.press)(key),
            );
        }
        drop(held);
        true
    }
}

impl SendInputInjector {
    pub fn new() -> Self {
        Self::default()
    }

    /// From now on no key of a viewer's presses the hotkeys in `guard`.
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    pub(crate) fn keep_hotkeys(&self, guard: Arc<HotkeyGuard>) {
        let first = self.hotkeys.set(guard).is_ok();
        tracing::debug!(first, "owner hotkeys: no viewer's key presses them");
    }

    /// The hotkeys kept, for the driver's path.
    #[cfg(windows)]
    pub(crate) fn hotkeys(&self) -> Option<Arc<HotkeyGuard>> {
        self.hotkeys.get().cloned()
    }

    /// A key went down through the HID driver. Like a physical keyboard's new key, it ends this
    /// injector's emulated repeat (Windows repeats the HID key itself) — unless it is a modifier that
    /// was already down.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn other_key_pressed(&self, modifier: bool, was_held: bool) {
        self.repeat.other_path_press(modifier, was_held);
    }

    /// Stop the emulated key repeat, if one runs (its worker thread exits).
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn stop_key_repeat(&self, reason: &'static str) {
        self.repeat.stop(reason);
    }

    /// True while anything is pressed — lets callers skip a pointless release.
    pub fn has_held(&self) -> bool {
        !lock(&self.held).is_empty()
    }

    /// Whether this injector currently holds the given protocol button down. The FakerInput backend
    /// asks so a repeat press routes to the path that pressed, and a release follows the holder.
    pub fn holds_button(&self, b: u8) -> bool {
        lock(&self.held).buttons.contains(&b)
    }

    /// Button `b` up, whoever holds it: the driver's, when the device refuses its reports.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn let_up(&self, b: u8) {
        note_button(b, false, true, "the driver's, by SendInput");
        #[cfg(windows)]
        imp::mouse_button(b, false);
    }

    /// Whether this injector currently holds the key for `code` down — matched on the same
    /// `(vk, extended)` the press recorded, so a remapped keyboard cannot fool it.
    pub fn holds_key(&self, code: &str) -> bool {
        code_to_vk(code).is_some_and(|vk| lock(&self.held).keys.contains(&vk))
    }

    /// One `r`: what the cursor-sync planner says to send. A button counts as held when `hid_held`
    /// (the FakerInput path holds one) or this injector's own ledger holds one.
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    pub(crate) fn plan_rel(
        &self,
        event: RelEvent,
        hid_held: bool,
        path: RelPath,
        now: Instant,
    ) -> Plan {
        #[cfg(windows)]
        {
            let held = hid_held || !lock(&self.held).buttons.is_empty();
            lock(&self.sync).plan(
                event,
                held,
                path,
                &mut cursor_sync::system::SystemCursor,
                now,
            )
        }
        #[cfg(not(windows))]
        {
            // No cursor to look at: the camera's counts, as before.
            let _ = (event, hid_held, path, now);
            Plan::Camera
        }
    }

    /// One `m` at `(x, y)` (fractions of the picture's screen): on the primary, the pixel it falls in
    /// and the screen it is on (a [`Plan::Absolute`]); on another monitor, that monitor's pixel — a
    /// [`Plan::Desktop`] for `SendInput`, a HID placement's first step ([`Plan::Place`]) — with the
    /// planner's books kept for it (`CursorSync::absolute_plan`). `path` says which path carries the
    /// move. `None` when nothing can be aimed (the screen size unknown; on HID, another monitor and
    /// an unreadable cursor), and off Windows (no cursor there).
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    pub(crate) fn plan_abs(&self, x: f64, y: f64, path: RelPath, now: Instant) -> Option<Plan> {
        #[cfg(windows)]
        {
            lock(&self.sync).absolute_plan(
                (x, y),
                path,
                &mut cursor_sync::system::SystemCursor,
                now,
            )
        }
        #[cfg(not(windows))]
        {
            let _ = (x, y, path, now);
            None
        }
    }

    /// A button transition waited for an absolute report (an `m`, a point move) to show (the FakerInput router's
    /// ordering wait): into the planner's aggregate line.
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    pub(crate) fn order_waited(&self, waited: std::time::Duration, timed_out: bool, now: Instant) {
        lock(&self.sync).order_waited(waited, timed_out, now);
    }

    /// Wheel messages and the HID wheel's dropped remainders, into the planner's aggregate line (the
    /// FakerInput router tells its own; this path's are counted in `inject`).
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    pub(crate) fn count_wheel(&self, tally: WheelTally, now: Instant) {
        lock(&self.sync).count_wheel(tally, now);
    }

    /// The send a plan asked for failed.
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    pub(crate) fn rel_failed(&self, why: &'static str) {
        lock(&self.sync).failed(why);
    }

    /// The HID router queued numbered move `s` behind other input: the planner holds the cursor
    /// report's `ack` below it until it is sent (`CursorSync::queued`).
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    pub(crate) fn rel_queued(&self, s: u32, now: Instant) {
        lock(&self.sync).queued(s, now);
    }

    /// The HID router's mouse buttons changed (`CursorSync::hid_buttons`): for the cursor's
    /// visibility line, which says what was held when a game hid or showed the cursor.
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    pub(crate) fn hid_buttons(&self, held: u8, change: Option<(u8, bool, Instant)>) {
        lock(&self.sync).hid_buttons(held, change);
    }

    /// Any input event: the planner says when the foreground window changed.
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    pub(crate) fn note_input(&self, now: Instant) {
        #[cfg(windows)]
        lock(&self.sync).note_input(&mut cursor_sync::system::SystemCursor, now);
        #[cfg(not(windows))]
        let _ = now;
    }

    /// Where the viewer's picture is: the primary monitor (`None`), or in game-only mode the game's
    /// client area — the planner maps targets into it and keeps the cursor in it.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn set_space(&self, space: Option<Space>, now: Instant) {
        lock(&self.sync).set_space(space, now);
    }

    /// The screen the viewer's picture is: the primary monitor (`None`), or the session's active
    /// monitor when it is another one — set before every event from its own scope
    /// (`CursorSync::set_monitor`). One lock, the planner's.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn set_monitor(&self, monitor: Option<Space>) {
        lock(&self.sync).set_monitor(monitor);
    }

    /// A HID placement's look (`CursorSync::place`): is the cursor on `target` yet, and the next
    /// step when `step`. `Unreadable` off Windows.
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    pub(crate) fn place(
        &self,
        target: (i32, i32),
        step: bool,
        now: Instant,
    ) -> cursor_sync::Placement {
        #[cfg(windows)]
        {
            lock(&self.sync).place(target, step, &mut cursor_sync::system::SystemCursor, now)
        }
        #[cfg(not(windows))]
        {
            let _ = (target, step, now);
            cursor_sync::Placement::Unreadable
        }
    }

    /// Where a mouse button pressed now would land (`CursorSync::press_target`). `None` when the
    /// cursor cannot be read, and off Windows.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn press_target(&self, now: Instant) -> Option<(i32, i32)> {
        #[cfg(windows)]
        {
            lock(&self.sync).press_target(&mut cursor_sync::system::SystemCursor, now)
        }
        #[cfg(not(windows))]
        {
            let _ = now;
            None
        }
    }

    /// The desktop as the last look before input goes reads it (`landing`).
    #[cfg(windows)]
    pub(crate) fn desk(&self) -> fakerinput::SystemDesk {
        fakerinput::SystemDesk::new(self.sync.clone(), self.motion.clone())
    }

    /// Where either path notes its motions.
    #[cfg(windows)]
    pub(crate) fn motion(&self) -> landing::Motion {
        self.motion.clone()
    }

    /// The keys pressed from now on are a session's that `own` keeps from AFKLink's own windows.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn keys_kept_by(&self, own: landing::Own) {
        *lock(&self.keys_own) = own;
    }

    /// An activation click of game-only mode (`game_guard::Activation`) by `SendInput`: the cursor
    /// onto the pixel, the button down and up, in one call — nothing can come between them
    /// ([`activation_sent`] for a call Windows took only part of). Not booked in the ledger.
    #[cfg(windows)]
    pub(crate) fn activation_click(
        &self,
        button: u8,
        px: i32,
        py: i32,
        screen: (i32, i32),
    ) -> Result<(), String> {
        self.note_input(Instant::now());
        self.moving(|| imp::activation_click(button, px, py, screen))
    }

    /// What the ledger has booked, to Windows. False: a key it did not take; of anything else it is not
    /// told.
    fn put(&self, event: &InputMessage) -> bool {
        #[cfg(windows)]
        {
            let now = Instant::now();
            self.note_input(now);
            match event {
                InputMessage::Rel { dx, dy, x, y, s } => self.relative(
                    RelEvent {
                        dx: *dx,
                        dy: *dy,
                        x: *x,
                        y: *y,
                        s: *s,
                    },
                    now,
                ),
                InputMessage::Move { x, y } => self.position(event, *x, *y, now),
                InputMessage::Wheel { .. } => {
                    // Every wheel that reaches SendInput, whoever routed it: the per-second line.
                    self.count_wheel(
                        WheelTally {
                            sendinput: 1,
                            ..WheelTally::default()
                        },
                        now,
                    );
                    imp::execute(event, &self.rel);
                }
                _ => return imp::execute(event, &self.rel),
            }
        }
        #[cfg(not(windows))]
        let _ = (event, &self.rel);
        true
    }

    /// A `send` that moves the cursor, noted in the one book of motions.
    fn moving<T>(&self, send: impl FnOnce() -> T) -> T {
        self.motion.around(
            landing::SENDINPUT_SETTLES,
            &mut (),
            |()| Instant::now(),
            |()| send(),
        )
    }

    /// The foreground window's elevation, looked at afresh (`CursorSync::foreground_elevation`).
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn foreground_elevation(&self, now: Instant) -> Option<Elevation> {
        #[cfg(windows)]
        {
            lock(&self.sync).foreground_elevation(&mut cursor_sync::system::SystemCursor, now)
        }
        #[cfg(not(windows))]
        {
            let _ = now;
            None
        }
    }

    /// The first session begins: the planner starts afresh and says the pointer settings.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn cursor_sync_begin(&self) {
        #[cfg(windows)]
        lock(&self.sync).begin_session(&mut cursor_sync::system::SystemCursor, Instant::now());
    }

    /// The last session ended: the planner's last aggregate line, and nothing kept.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn cursor_sync_end(&self) {
        lock(&self.sync).end_session(Instant::now());
    }

    /// One `r` on the SendInput path, as the planner decides it.
    #[cfg(windows)]
    fn relative(&self, event: RelEvent, now: Instant) {
        match self.plan_rel(event, false, RelPath::SendInput, now) {
            // Exactly the code every `r` took before the planner — on another monitor, the same
            // counts scaled to that monitor's size (the picture's).
            Plan::Camera => {
                let size = lock(&self.sync).monitor().map(|m| (m.width, m.height));
                imp::mouse_move_rel(event.dx, event.dy, &self.rel, size)
            }
            Plan::Absolute {
                px,
                py,
                width,
                height,
            } => {
                if !imp::send_one(imp::absolute_pixel_input(px, py, width, height)) {
                    self.rel_failed("SendInput refused the absolute move");
                }
            }
            Plan::Desktop { px, py } => match imp::send_desktop_pixel(px, py) {
                Some(sent) => {
                    if !sent {
                        self.rel_failed("SendInput refused the absolute move on another monitor");
                    }
                }
                None => {
                    note_off_desktop(px, py);
                    self.rel_failed("the target pixel is not on the virtual desktop");
                }
            },
            Plan::Relative { cx, cy } => {
                if !imp::send_one(imp::relative_counts_input(cx, cy)) {
                    self.rel_failed("SendInput refused the relative move");
                }
            }
            // Planned for HID only: nothing is sent, said as a failed send.
            Plan::Place { .. } => {
                if cfg!(debug_assertions) {
                    unreachable!("a HID placement planned for SendInput");
                }
                self.rel_failed("a HID placement reached SendInput");
            }
            Plan::Nothing => {}
        }
    }

    /// One `m` on the SendInput path: the planner keeps its books (the move in flight, exact mode's
    /// aim forgotten, the count per path) before the event goes out. Outside game-only mode the
    /// event itself is exactly today's (`imp::absolute_input`, the pixel's left edge); in it, the
    /// fractions are of the game's client area, so the event goes to the planner's pixel — mapped
    /// into that area — aimed at its centre (`imp::absolute_pixel_input`).
    #[cfg(windows)]
    fn position(&self, event: &InputMessage, x: f64, y: f64, now: Instant) {
        if !(x.is_finite() && y.is_finite()) {
            // JSON cannot carry one. Mapped as it always was outside game-only mode; nowhere in it.
            tracing::trace!(
                x,
                y,
                "absolute position (m): not a number; the planner is not told"
            );
            let sync = lock(&self.sync);
            let (confined, monitor) = (sync.confined(), sync.monitor().is_some());
            drop(sync);
            if !confined && !monitor {
                imp::execute(event, &self.rel);
            }
            return;
        }
        let planned = self.plan_abs(x, y, RelPath::SendInput, now);
        let confined = lock(&self.sync).confined();
        match planned {
            Some(Plan::Absolute {
                px,
                py,
                width,
                height,
            }) if confined => {
                if !imp::send_one(imp::absolute_pixel_input(px, py, width, height)) {
                    self.rel_failed("SendInput refused the absolute position");
                }
            }
            // Another monitor: its pixel over the whole virtual desktop, never the primary's mapping.
            Some(Plan::Desktop { px, py }) => match imp::send_desktop_pixel(px, py) {
                Some(sent) => {
                    if !sent {
                        self.rel_failed(
                            "SendInput refused the absolute position on another monitor",
                        );
                    }
                }
                None => {
                    note_off_desktop(px, py);
                    self.rel_failed("the target pixel is not on the virtual desktop");
                }
            },
            Some(Plan::Absolute { .. }) => {
                imp::execute(event, &self.rel);
            }
            // An `m` on `SendInput` plans only the two above: nothing is sent, said as a failed send.
            Some(other) => {
                if cfg!(debug_assertions) {
                    unreachable!("no absolute plan for an m on SendInput: {other:?}");
                }
                tracing::debug!(plan = ?other, "absolute position (m): no absolute plan; not sent");
                self.rel_failed("an m with no SendInput plan");
            }
            None if lock(&self.sync).monitor().is_some() => {
                tracing::trace!("absolute position (m) on another monitor: nothing to aim at");
            }
            None => {
                tracing::trace!("absolute position (m): the screen size is unknown to the planner");
                if !confined {
                    imp::execute(event, &self.rel);
                }
            }
        }
    }

    /// The modifiers this injector holds down, as HID keyboard modifier bits (left Ctrl, Shift, Alt,
    /// Win = 1, 2, 4, 8; the right ones 16, 32, 64, 128). Typing game text through the driver asks,
    /// because a modifier held here changes what a key typed there makes.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn held_modifier_bits(&self) -> u8 {
        lock(&self.held).modifier_bits()
    }

    /// The scan codes of the typing keys and the keypad's digits this injector holds down.
    #[cfg(any(windows, test))]
    pub(crate) fn held_typing_scans(&self) -> Vec<u16> {
        let held = lock(&self.held);
        let plain = held.keys.iter().filter(|&&(_, extended)| !extended);
        plain
            .filter_map(|&(vk, _)| keymap::vk_to_scan(vk))
            .filter(|scan| {
                fakerinput::typing::scan_to_usage(*scan).is_some()
                    || fakerinput::typing::KEYPAD.contains(scan)
            })
            .collect()
    }

    /// The mouse buttons held on either path, as HID button bits: this injector's ledger, and what
    /// the HID router last told the planner it holds (`CursorSync::hid_buttons`). For the game
    /// guard's transition line. The ledger's lock is let go before the planner's is taken, as in
    /// [`InputInjector::cursor`].
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn held_button_bits(&self) -> u8 {
        let sendinput = hid_bits(&lock(&self.held).buttons);
        sendinput | lock(&self.sync).hid_buttons_held()
    }
}

impl InputInjector for SendInputInjector {
    fn inject(&self, event: &InputMessage) -> Result<()> {
        if matches!(event, InputMessage::ReleaseAll) {
            // Logged by `release_all` when it actually releases something.
            self.release_all();
            return Ok(());
        }

        if let InputMessage::Key { d: 1, code, .. } = event {
            if held_back(&self.hotkeys, code, self.held_modifier_bits()) {
                return Ok(());
            }
        }

        // Record before injecting: if `SendInput` partially succeeds we would rather
        // hold a key we did not press (harmless, the release is idempotent) than lose
        // one we did (a key stuck down on the owner's desktop).
        // A mouse button transition comes out of the block for its debug line, written once
        // the ledger is unlocked; a key transition for the auto-repeat, told once the key went out.
        let (button, key) = {
            let mut held = lock(&self.held);
            match event {
                InputMessage::Down { b } => (Some((*b, true, held.buttons.insert(*b))), None),
                InputMessage::Up { b } => (Some((*b, false, held.buttons.remove(b))), None),
                InputMessage::Key { d, code, .. } => {
                    let key = code_to_vk(code).map(|vk| {
                        let down = *d == 1;
                        // For a press: was it already down (a repeat of a held key)?
                        let was_held = if down {
                            if repeat::auto_repeats(vk.0) {
                                held.repeats.clone_from(code);
                            }
                            !held.keys.insert(vk)
                        } else {
                            held.keys.remove(&vk)
                        };
                        (vk, down, was_held)
                    });
                    (None, key)
                }
                // `Rel` moves nothing held; `Text` presses and releases each unit
                // immediately, so neither can strand state. They are listed here so a
                // future variant has to decide explicitly which side it is on.
                InputMessage::Rel { .. } | InputMessage::Text { .. } => (None, None),
                _ => (None, None),
            }
        };
        if let Some((b, down, changed)) = button {
            note_button(b, down, changed, "viewer");
        }

        let taken = if matches!(event, InputMessage::Rel { .. } | InputMessage::Move { .. }) {
            self.moving(|| self.put(event))
        } else {
            self.put(event)
        };
        #[cfg(windows)]
        {
            // After the key itself went out. A key-up's ledger entry is already gone, so the worker
            // cannot press it again whatever the order here; stopping just ends its timer.
            if let Some((vk, down, was_held)) = key {
                if down {
                    self.repeat.press(vk, repeat::auto_repeats(vk.0), was_held);
                } else {
                    self.repeat.release(vk);
                }
            }
        }
        #[cfg(not(windows))]
        {
            // SendInput is Windows-only, and so is repeating what it did not press.
            let _ = key;
        }
        // Why has been said where it was refused.
        anyhow::ensure!(taken, "Windows did not take the key");
        Ok(())
    }

    /// The default rule for the scope (this injector cannot confine input nor map it onto another
    /// monitor: in game scope and on another monitor it drops every press — the agent's backend on
    /// Windows is `SessionInputBackend`, which does both), and a key whose code has no Windows
    /// mapping holds nothing: it is never pressed (`note_unmapped`).
    fn press_may_hold(
        &self,
        event: &InputMessage,
        scope: &afklink_core::traits::InputScope,
    ) -> bool {
        if !matches!(scope, afklink_core::traits::InputScope::Desktop) {
            return false;
        }
        match event {
            InputMessage::Key { d: 1, code, .. } => code_to_vk(code).is_some(),
            _ => true,
        }
    }

    fn release_all(&self) {
        // The repeat first, so its worker is not left pressing a key this release is about to
        // take out of the ledger (it would find the key gone and stop anyway).
        self.repeat.stop("release_all");

        // The sub-pixel remainder belongs to the stroke that just ended (mode switch, hidden
        // viewer, silence): the next stroke starts from a whole pixel. Under half a pixel either
        // way, so there is nothing worth logging.
        *lock(&self.rel) = RelCarry::default();
        // So do the planner's aim and moves in flight; its aggregate line goes out now.
        lock(&self.sync).release(Instant::now());

        // Take the ledger rather than iterating it: a concurrent inject must not see a
        // half-unwound state, and if the release itself fails we still want the entries
        // gone — a stale "held" that is no longer held would suppress the next real
        // press's release.
        let mut held = lock(&self.held);
        if held.is_empty() {
            return;
        }
        let taken = std::mem::take(&mut *held);
        drop(held);

        // not-a-key-name: a count of held keys
        tracing::debug!(
            buttons = taken.buttons.len(),
            keys = taken.keys.len(),
            "releasing held input"
        );
        for b in &taken.buttons {
            note_button(*b, false, true, "release_all");
        }

        #[cfg(windows)]
        {
            // Keys first: releasing a modifier before the button means the click that
            // was in flight cannot land as Ctrl+click on whatever is under the cursor.
            for (vk, extended) in &taken.keys {
                imp::key(*vk, *extended, false);
            }
            for b in &taken.buttons {
                imp::mouse_button(*b, false);
            }
        }
        #[cfg(not(windows))]
        {
            let _ = &taken;
        }
    }

    /// The OS cursor against the primary monitor — the one WGC captures and the one `m` and `r`
    /// are scaled to — for the viewer's cursor marker, with the lowest numbered move it does not
    /// show yet (`CursorSync::unshown`).
    fn cursor(&self) -> Option<CursorSample> {
        let now = Instant::now();
        // The buttons this path holds, for the visibility line: read before the planner's lock is
        // taken, never under it (a plan takes this ledger's lock and lets it go before the planner's).
        let sendinput = hid_bits(&lock(&self.held).buttons);
        // The look and the question are one reading under the planner's lock, which every plan
        // holds for its own look: no move is planned between them, so a move in flight is never
        // matched against a look taken before it was planned. The lock is held for a few Win32
        // reads at most (never across a HID write), so the wait is microseconds.
        let mut sync = lock(&self.sync);
        // Polled ~30 times a second while a session runs: the planner's per-second line goes out
        // on time even after the last move of a stroke.
        sync.flush_if_due(now);
        #[cfg(windows)]
        {
            let mut sample = imp::cursor_sample()?;
            sample.unshown = sync.unshown((sample.x, sample.y), now);
            sync.note_visibility(sample.visible, sendinput, now);
            Some(sample)
        }
        #[cfg(not(windows))]
        {
            let _ = sendinput;
            drop(sync);
            None
        }
    }

    /// The cursor's picture and the window under it (`cursor_shape`), once per new shape.
    fn cursor_shape(&self, sample: &CursorSample) -> Option<CursorShape> {
        #[cfg(windows)]
        {
            Some(cursor_shape::describe(sample))
        }
        #[cfg(not(windows))]
        {
            let _ = sample;
            None
        }
    }
}

/// A move onto another monitor refused: its pixel is not on the virtual desktop (the monitor was
/// unplugged or re-arranged before the session's places noticed). A `warn` at once, then at most one
/// every 10 s with how many were refused since; nothing is sent.
#[cfg_attr(not(windows), allow(dead_code))]
fn note_off_desktop(px: i32, py: i32) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SAID_AT: Mutex<Option<Instant>> = Mutex::new(None);
    static SINCE: AtomicU64 = AtomicU64::new(0);
    let now = Instant::now();
    let mut said = lock(&SAID_AT);
    let quiet = SINCE.fetch_add(1, Ordering::Relaxed);
    if said.is_none_or(|t| now.saturating_duration_since(t) >= std::time::Duration::from_secs(10)) {
        *said = Some(now);
        SINCE.store(0, Ordering::Relaxed);
        tracing::warn!(
            px,
            py,
            refused_since_last_warning = quiet,
            "move onto another monitor refused: the pixel is on no monitor of the virtual \
             desktop (the monitor is gone?), or this thread has no physical-pixel view; nothing \
             sent"
        );
    }
}

/// One debug line per mouse button press or release.
///
/// Button transitions are discrete — a tap is one press and one release — and moves (`m`, `r`)
/// never come here, so this is not the per-frame path. No position: which button, who asked
/// (`viewer` for the viewer's `d`/`u`, `release_all` for a release the agent makes on its own or
/// on the viewer's `ra`), and whether it changed the ledger. A press of a button already down, or
/// a release of one that was not, is the viewer and the desktop disagreeing — which is what a stuck
/// button looks like from here.
fn note_button(b: u8, down: bool, changed: bool, source: &'static str) {
    let button = button_name(b);
    if down {
        tracing::debug!(button, source, changed, "mouse button down");
    } else {
        tracing::debug!(button, source, changed, "mouse button up");
    }
}

/// The protocol's button ids (0 = left, 1 = middle, 2 = right) as HID button bits (1 left, 2 right,
/// 4 middle), the planner's and the button watch's words for them.
fn hid_bits(buttons: &BTreeSet<u8>) -> u8 {
    buttons.iter().fold(0, |bits, b| {
        bits | match b {
            0 => 1,
            1 => 4,
            2 => 2,
            _ => 0,
        }
    })
}

/// The protocol's button id (0 = left, 1 = middle, 2 = right) in words, for the log.
fn button_name(b: u8) -> &'static str {
    match b {
        0 => "left",
        1 => "middle",
        2 => "right",
        _ => "other",
    }
}

/// What an activation click's one `SendInput` call of three — the move, the press, the release —
/// came to (`sent`: how many Windows took). The move and the press only: the release once more
/// (`up_again`), with a warning; if that does not go in either, the button stays down until the
/// next release or `ra`.
#[cfg_attr(not(windows), allow(dead_code))]
fn activation_sent(sent: usize, up_again: impl FnOnce() -> bool) -> Result<(), String> {
    match sent {
        3 => Ok(()),
        2 => {
            let went_in = up_again();
            tracing::warn!(
                went_in,
                "activation click: SendInput took the press and not its release; the release sent \
                 once more"
            );
            if went_in {
                Ok(())
            } else {
                Err(
                    "SendInput took the press and not its release, twice: the button stays down \
                     until the next release"
                        .to_owned(),
                )
            }
        }
        n => Err(format!(
            "SendInput took {n} of the move, the press and the release: no click"
        )),
    }
}

#[cfg(windows)]
mod imp {
    use afklink_core::person_at_pc;
    use afklink_protocol::{InputMessage, WheelMode};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYBD_EVENT_FLAGS,
        KEYEVENTF_KEYUP, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN,
        MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE,
        MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL, MOUSEINPUT,
        MOUSE_EVENT_FLAGS, VIRTUAL_KEY,
    };

    use super::keymap::{code_to_vk, key_stroke, KeyStroke};
    use super::RelCarry;
    use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    /// Absolute-coordinate normalization range for `MOUSEEVENTF_ABSOLUTE`.
    const ABS_MAX: f64 = 65535.0;

    /// `rel` is the injector's sub-pixel remainder for relative moves.
    /// False: a key Windows did not take.
    pub fn execute(event: &InputMessage, rel: &Mutex<RelCarry>) -> bool {
        match event {
            InputMessage::Move { x, y } => mouse_move(*x, *y),
            // The injector plans every `r` (`cursor_sync`) before it gets here; this is its camera
            // path, the one every `r` took before the planner.
            InputMessage::Rel { dx, dy, .. } => mouse_move_rel(*dx, *dy, rel, None),
            InputMessage::Down { b } => mouse_button(*b, true),
            InputMessage::Up { b } => mouse_button(*b, false),
            // `game` does not matter here: every wheel that reaches SendInput scrolls smoothly.
            InputMessage::Wheel { dx, dy, mode, .. } => {
                mouse_wheel(*dx, *dy, WheelMode::from_wire(*mode))
            }
            InputMessage::Key { d, code, src, .. } => match code_to_vk(code) {
                Some((vk, extended)) => return key(vk, extended, *d == 1),
                None => note_unmapped(code, *src),
            },
            // `game` does not matter here: text that reaches SendInput is typed as Unicode. Game
            // text the driver can type never gets here (`fakerinput::typing`).
            InputMessage::Text { text, .. } => send_text(text),
            InputMessage::Combo { name } => handle_combo(name),
            // Handled by the injector before it reaches the platform layer, which has
            // no ledger of its own to unwind.
            InputMessage::ReleaseAll => {}
            // Not input at all: the session task intercepts these and adjusts the quality ladder,
            // records a measurement, or forces a keyframe. Reaching here would mean that
            // interception was removed, and injecting nothing is the right answer either way —
            // this layer moves a mouse, it does not pick bitrates or keep statistics.
            InputMessage::Quality { .. }
            | InputMessage::ViewerLatency { .. }
            | InputMessage::ViewerVideo(_)
            | InputMessage::KeyframeRequest { .. }
            | InputMessage::Visibility { .. }
            | InputMessage::ClipboardSync { .. }
            | InputMessage::ClipboardSet(_)
            | InputMessage::PlaceSelect { .. }
            | InputMessage::PlacesQuery { .. }
            | InputMessage::WindowListQuery { .. }
            | InputMessage::StillQuery { .. } => {}
        }
        true
    }

    /// # Safety
    ///
    /// `inputs` must be a valid, live slice of `INPUT`, and `cbsize` must be the size
    /// of a single `INPUT`. `SendInput` copies the data synchronously, so the slice
    /// does not need to outlive the call.
    unsafe fn send(inputs: &[INPUT]) -> bool {
        let kind = match inputs.first() {
            Some(i) if i.r#type == INPUT_KEYBOARD => person_at_pc::Kind::Keys,
            _ => person_at_pc::Kind::Mouse,
        };
        let _ours = person_at_pc::sending(kind, None);
        // Explicit block rather than relying on the enclosing `unsafe fn`: it marks
        // exactly which call carries the obligation above, and it is what edition 2024
        // requires.
        let sent = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
        if sent as usize != inputs.len() {
            // Read at once, before anything else can overwrite it. Access denied here is UIPI:
            // an elevated window has focus and a non-elevated agent may not type into it.
            let os_error = std::io::Error::last_os_error();
            refused(sent, inputs.len(), &os_error);
            return false;
        }
        true
    }

    /// One mouse event through `SendInput`: whether Windows took it. (Over an elevated window UIPI
    /// takes it and drops it, answering yes — measured; the planner notices a move that moved nothing.)
    pub(crate) fn send_one(input: INPUT) -> bool {
        // SAFETY: one live, fully initialised INPUT; `send` passes its size.
        unsafe { send(&[input]) }
    }

    /// When `SendInput` refused events, and how many refusals since the last warning.
    ///
    /// A refusal is per event, and the usual cause — an elevated window in the foreground — refuses
    /// every event for as long as it has focus: sixty warnings a second of a moving mouse. So the
    /// first is a warning at once, and after it at most one every [`REFUSED_WARN_EVERY`], saying
    /// how many were refused in between.
    static REFUSED_WARNED_AT: Mutex<Option<Instant>> = Mutex::new(None);
    static REFUSED_SINCE: AtomicU64 = AtomicU64::new(0);
    const REFUSED_WARN_EVERY: Duration = Duration::from_secs(10);

    fn refused(sent: u32, wanted: usize, os_error: &std::io::Error) {
        let now = Instant::now();
        let mut at = afklink_core::sync::lock(&REFUSED_WARNED_AT);
        let held = REFUSED_SINCE.fetch_add(1, Ordering::Relaxed);
        if at.is_none_or(|t| now.saturating_duration_since(t) >= REFUSED_WARN_EVERY) {
            *at = Some(now);
            REFUSED_SINCE.store(0, Ordering::Relaxed);
            tracing::warn!(
                refused_since_last_warning = held,
                "SendInput injected {sent}/{wanted} events: {os_error}"
            );
        }
    }

    /// The OS cursor for the viewer's marker: position relative to the primary monitor (its
    /// top-left corner is the virtual screen's origin), the primary's size in the same pixels —
    /// physical ones, whatever the process's DPI awareness — whether the cursor is drawn at all,
    /// and its shape (`HCURSOR`). The moves it does not show yet are the planner's to fill in.
    ///
    /// `GetCursorInfo` rather than `GetCursorPos` because it also says whether the cursor shows —
    /// a game hides it, and touch input suppresses it — and one call answers both. It fails while
    /// another desktop has the input (the secure desktop of a UAC prompt or the lock screen); that
    /// is said once per streak at debug, and the report simply pauses.
    pub fn cursor_sample() -> Option<super::CursorSample> {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetCursorInfo, GetSystemMetrics, CURSORINFO, CURSOR_SHOWING, SM_CXSCREEN, SM_CYSCREEN,
        };
        static FAILING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

        let mut info = CURSORINFO {
            cbSize: std::mem::size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        // In physical pixels whatever the process's awareness (`crate::physical`): the monitor
        // list's rectangles, which the report rebases the position onto, are.
        // SAFETY: `info` is a live CURSORINFO we own, with `cbSize` set as the API requires; the
        // metric queries take no pointers.
        let (read, width, height) = crate::physical::in_physical_pixels(|| unsafe {
            (
                GetCursorInfo(&mut info),
                GetSystemMetrics(SM_CXSCREEN),
                GetSystemMetrics(SM_CYSCREEN),
            )
        });
        if let Err(e) = read {
            if !FAILING.swap(true, Ordering::Relaxed) {
                tracing::debug!("cursor position unavailable (another desktop has input?): {e}");
            }
            return None;
        }
        if FAILING.swap(false, Ordering::Relaxed) {
            tracing::debug!("cursor position available again");
        }
        Some(super::CursorSample {
            x: info.ptScreenPos.x,
            y: info.ptScreenPos.y,
            width,
            height,
            visible: info.flags.0 & CURSOR_SHOWING.0 != 0,
            shape: info.hCursor.0 as usize,
            unshown: None,
        })
    }

    /// A key code with no Windows mapping: once per distinct code in a row, since a held key
    /// repeats its keydown thirty times a second. Debug, because it is the viewer asking for a key
    /// this build cannot press — a gap in the keymap, not a fault. The code is named only for one of
    /// the viewer's own keys (`k.src`): one from its keyboard may be part of a password.
    ///
    /// A flood of distinct codes (or two alternating) is not a line each (KB-6): past the line
    /// gate's burst they go to `trace`, and the next window says how many did.
    fn note_unmapped(code: &str, src: Option<afklink_protocol::KeySource>) {
        static LAST: Mutex<(String, crate::line_gate::LineGate)> =
            Mutex::new((String::new(), crate::line_gate::LineGate::new()));
        let mut last = afklink_core::sync::lock(&LAST);
        if last.0 != code {
            if last.1.admit(Instant::now(), "unmapped key") {
                tracing::debug!(
                    target: crate::KEY_NAMES_TARGET,
                    code = crate::key_log::loggable(code, src),
                    src = crate::key_log::source_name(src),
                    "unmapped key code: not injected"
                );
            } else {
                tracing::trace!("unmapped key code: not injected");
            }
            code.clone_into(&mut last.0);
        }
    }

    fn mouse_move(x: f64, y: f64) {
        unsafe { send(&[absolute_input(x, y)]) };
    }

    /// The `SendInput` event of an absolute move (`m`): `x`, `y` are fractions of the primary
    /// monitor, clamped to it and scaled to `MOUSEEVENTF_ABSOLUTE`'s `0..=65535` — without
    /// `MOUSEEVENTF_VIRTUALDESK`, so Windows maps them onto the primary monitor.
    ///
    /// Built apart from the call so the mouse probe (`fakerinput::mouse_probe`, an ignored test)
    /// injects exactly this event and still sees what `SendInput` answered.
    pub(crate) fn absolute_input(x: f64, y: f64) -> INPUT {
        let dx = (x.clamp(0.0, 1.0) * ABS_MAX).round() as i32;
        let dy = (y.clamp(0.0, 1.0) * ABS_MAX).round() as i32;
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: 0,
                    dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    /// The cursor-sync planner's point move on this path: the pixel's centre as a fraction of the
    /// screen, through the same event `m` uses. `MOUSEEVENTF_ABSOLUTE` maps `0..65535` onto the
    /// monitor as `floor(dx · width / 65536)` (measured: 27415 → 1505 on 3600 px), so the centre lands on
    /// the pixel where its left edge — `m`'s mapping — lands one short about half the time.
    pub(crate) fn absolute_pixel_input(px: i32, py: i32, width: i32, height: i32) -> INPUT {
        let (w, h) = (f64::from(width.max(1)), f64::from(height.max(1)));
        absolute_input(
            (f64::from(px.clamp(0, width.max(1) - 1)) + 0.5) / w,
            (f64::from(py.clamp(0, height.max(1) - 1)) + 0.5) / h,
        )
    }

    /// The `SendInput` event that puts the cursor on pixel `(px, py)` of a monitor other than the
    /// primary: [`super::desktop_pixel_abs`] over the virtual desktop as it is now (read in physical
    /// pixels, like the monitor list), with `MOUSEEVENTF_VIRTUALDESK`. A second helper beside
    /// [`absolute_pixel_input`], which maps onto the primary and is left as it is. `None` when the
    /// pixel is not on the virtual desktop (the monitor is gone): nothing is to be sent.
    ///
    /// Built only; it must be sent from a per-monitor-v2 thread ([`send_desktop_pixel`] does both).
    /// The tests' (the live check sends it from other contexts to compare).
    #[cfg(test)]
    pub(crate) fn desktop_pixel_input(px: i32, py: i32) -> Option<INPUT> {
        crate::physical::in_physical_pixels(|| {
            desktop_pixel_input_on(px, py, virtual_screen(), monitor_of(px, py)?)
        })
    }

    /// The monitor that holds `(px, py)` now, in the calling thread's view.
    fn monitor_of(px: i32, py: i32) -> Option<super::Space> {
        let (l, t, r, b) = crate::physical::monitor_at(px, py)?;
        super::Space::from_edges(l, t, r, b)
    }

    /// Put the cursor on pixel `(px, py)` of a monitor other than the primary: the virtual desktop
    /// read, the event built and sent, all in one per-monitor-v2 scope of this thread
    /// (`crate::physical`), so Windows reads the coordinates in the same physical view they were
    /// computed in, whatever the process's own awareness. `None`: the pixel is not on a monitor of the
    /// virtual desktop — nothing was sent; `Some(sent)` otherwise.
    pub(crate) fn send_desktop_pixel(px: i32, py: i32) -> Option<bool> {
        crate::physical::in_physical_pixels(|| {
            let input = desktop_pixel_input_on(px, py, virtual_screen(), monitor_of(px, py)?)?;
            Some(send_one(input))
        })
    }

    /// The virtual desktop in the calling thread's view of it.
    pub(crate) fn virtual_screen() -> super::Space {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
            SM_YVIRTUALSCREEN,
        };
        // SAFETY: plain metric queries; no pointers involved.
        unsafe {
            super::Space {
                left: GetSystemMetrics(SM_XVIRTUALSCREEN),
                top: GetSystemMetrics(SM_YVIRTUALSCREEN),
                width: GetSystemMetrics(SM_CXVIRTUALSCREEN),
                height: GetSystemMetrics(SM_CYVIRTUALSCREEN),
            }
        }
    }

    fn desktop_pixel_input_on(
        px: i32,
        py: i32,
        virt: super::Space,
        monitor: super::Space,
    ) -> Option<INPUT> {
        use windows::Win32::UI::Input::KeyboardAndMouse::MOUSEEVENTF_VIRTUALDESK;
        let (dx, dy) = super::desktop_pixel_abs(px, py, virt, monitor)?;
        Some(INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: 0,
                    dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        })
    }

    /// The cursor-sync planner's exact move on this path: these counts, as they are. Windows scales
    /// and accelerates them exactly as it does a HID report's, which the planner has taken out.
    pub(crate) fn relative_counts_input(cx: i32, cy: i32) -> INPUT {
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: cx,
                    dy: cy,
                    mouseData: 0,
                    dwFlags: MOUSEEVENTF_MOVE,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    /// The camera's relative move: the fraction times the screen, the remainder carried. `size`:
    /// the picture's monitor when it is not the primary (its size scales the fraction), `None`
    /// for the primary as always.
    pub(crate) fn mouse_move_rel(
        dx_frac: f64,
        dy_frac: f64,
        rel: &Mutex<RelCarry>,
        size: Option<(i32, i32)>,
    ) {
        if let Some(input) = relative_input_on(dx_frac, dy_frac, rel, size) {
            unsafe { send(&[input]) };
        }
    }

    /// Relative move for trackpad / MMO-look deltas: the `SendInput` event for one `r`
    /// message, or `None` when it moves nothing (yet).
    ///
    /// Deliberately *without* `MOUSEEVENTF_ABSOLUTE`: an absolute warp is what makes
    /// game cameras hit the screen edge, and raw-input games ignore warps entirely.
    /// Fractions are scaled by the primary monitor size, matching what `mouse_move`
    /// targets, so one full-screen swipe is one screen of travel at any resolution.
    /// What does not make a whole pixel is carried to the next message ([`RelCarry`]).
    ///
    /// Built apart from the call, like [`absolute_input`], for the mouse probe.
    #[cfg(test)]
    pub(crate) fn relative_input(
        dx_frac: f64,
        dy_frac: f64,
        rel: &Mutex<RelCarry>,
    ) -> Option<INPUT> {
        relative_input_on(dx_frac, dy_frac, rel, None)
    }

    /// [`relative_input`] scaled to `size` — the picture's monitor when it is not the primary — or,
    /// `None`, to the primary as always.
    pub(crate) fn relative_input_on(
        dx_frac: f64,
        dy_frac: f64,
        rel: &Mutex<RelCarry>,
        size: Option<(i32, i32)>,
    ) -> Option<INPUT> {
        use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
        let (w, h) = size.unwrap_or_else(|| unsafe {
            (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN))
        });
        if w <= 0 || h <= 0 {
            tracing::debug!(
                w,
                h,
                "relative move dropped: the screen size is unavailable"
            );
            return None;
        }
        if !dx_frac.is_finite() || !dy_frac.is_finite() {
            // JSON cannot carry one, so this is a bug upstream; moving on it would poison the carry.
            tracing::debug!(dx_frac, dy_frac, "relative move dropped: not a number");
            return None;
        }
        let (dx, dy) = afklink_core::sync::lock(rel).step(dx_frac, dy_frac, w, h);
        // Per message, so trace: a moving finger is sixty of these a second.
        tracing::trace!(dx_frac, dy_frac, dx, dy, "relative move");
        if dx == 0 && dy == 0 {
            // Under a pixel so far: the carry holds it until the next message.
            return None;
        }
        Some(INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: 0,
                    dwFlags: MOUSEEVENTF_MOVE,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        })
    }

    /// Committed IME text as Unicode keystrokes.
    ///
    /// `KEYEVENTF_UNICODE` carries the UTF-16 unit in `wScan` and needs no layout
    /// mapping — which is exactly why it works for mobile keyboards that report no
    /// `code`. Surrogate pairs go as two units, in order; each unit is pressed and
    /// released immediately, so text never lands in the held ledger.
    fn send_text(text: &str) {
        let units: Vec<u16> = text.encode_utf16().collect();
        if units.is_empty() {
            return;
        }
        let inputs: Vec<INPUT> = units
            .iter()
            .flat_map(|&u| [key_unicode(u, true), key_unicode(u, false)])
            .collect();
        unsafe { send(&inputs) };
    }

    fn key_unicode(scan: u16, down: bool) -> INPUT {
        use windows::Win32::UI::Input::KeyboardAndMouse::KEYEVENTF_UNICODE;
        let mut flags = KEYEVENTF_UNICODE;
        if !down {
            flags |= KEYEVENTF_KEYUP;
        }
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: scan,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    /// [`activation_inputs`], sent as one `SendInput` call; a call Windows took only part of as
    /// [`super::activation_sent`] says.
    pub(crate) fn activation_click(
        b: u8,
        px: i32,
        py: i32,
        (width, height): (i32, i32),
    ) -> Result<(), String> {
        let Some(inputs) = activation_inputs(b, px, py, width, height) else {
            return Err(format!("button {b} has no SendInput flag"));
        };
        let _ours = person_at_pc::sending(person_at_pc::Kind::Mouse, None);
        // SAFETY: three live, fully initialised INPUTs of the size given.
        let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
        if sent as usize != inputs.len() {
            refused(sent, inputs.len(), &std::io::Error::last_os_error());
        }
        // SAFETY: one live, fully initialised INPUT; `send` passes its size.
        super::activation_sent(sent as usize, || unsafe { send(&inputs[2..]) })
    }

    /// The three events of an activation click: the point move onto `px`, `py` of the
    /// `width`×`height` primary monitor ([`absolute_pixel_input`]; the caller has checked the pixel
    /// lies on it), button `b` down, and up. `None` for a button with no flag.
    pub(crate) fn activation_inputs(
        b: u8,
        px: i32,
        py: i32,
        width: i32,
        height: i32,
    ) -> Option<[INPUT; 3]> {
        let (down, up) = match b {
            0 => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
            1 => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
            2 => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
            _ => return None,
        };
        let button = |flags: MOUSE_EVENT_FLAGS| INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: 0,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        Some([
            absolute_pixel_input(px, py, width, height),
            button(down),
            button(up),
        ])
    }

    pub fn mouse_button(b: u8, down: bool) {
        let flags = match (b, down) {
            (0, true) => MOUSEEVENTF_LEFTDOWN,
            (0, false) => MOUSEEVENTF_LEFTUP,
            (1, true) => MOUSEEVENTF_MIDDLEDOWN,
            (1, false) => MOUSEEVENTF_MIDDLEUP,
            (2, true) => MOUSEEVENTF_RIGHTDOWN,
            (2, false) => MOUSEEVENTF_RIGHTUP,
            _ => {
                tracing::debug!(button = b, down, "unknown mouse button: not injected");
                return;
            }
        };
        emit_mouse(flags, 0);
    }

    /// One Windows wheel notch. `WHEEL_DELTA` from `winuser.h`.
    const WHEEL_DELTA: f64 = 120.0;

    fn mouse_wheel(dx: f64, dy: f64, mode: WheelMode) {
        // The viewer's delta is meaningless without its unit: a Chrome notch is ~100
        // pixels, Firefox reports 3 lines, and a two-finger phone scroll reports single
        // digits. Convert to notches first (`crate::wheel`, shared with the HID path), then to
        // Windows' 120-per-notch units, so all three feel the same on the desktop.
        let to_windows = |d: f64| {
            (crate::wheel::notches(d, mode, crate::wheel::PIXELS_PER_NOTCH) * WHEEL_DELTA).round()
                as i32
        };

        // WheelEvent sign: down > 0. Windows wheel: positive = forward/up, so
        // vertical wheelData = -deltaY.
        // A small pixel nudge can round to zero; forward one unit rather than
        // swallow the gesture, or slow trackpad scrolling does nothing at all.
        let v = (dy != 0.0).then(|| match to_windows(-dy) {
            0 => sign(-dy),
            v => v,
        });
        let h = (dx != 0.0).then(|| match to_windows(dx) {
            0 => sign(dx),
            h => h,
        });
        // Per message, so trace: a scrolling finger is sixty of these a second.
        tracing::trace!(dx, dy, ?mode, wheel_data = ?v, hwheel_data = ?h, "SendInput wheel");
        if let Some(v) = v {
            emit_mouse(MOUSEEVENTF_WHEEL, v as u32);
        }
        if let Some(h) = h {
            emit_mouse(MOUSEEVENTF_HWHEEL, h as u32);
        }
    }

    fn sign(v: f64) -> i32 {
        if v < 0.0 {
            -1
        } else {
            1
        }
    }

    fn emit_mouse(flags: MOUSE_EVENT_FLAGS, mouse_data: u32) {
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: mouse_data,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        unsafe { send(&[input]) };
    }

    /// Press or release a key by its hardware scan code where it has one ([`key_stroke`]): games
    /// reading DirectInput or raw input see the scan code, and a Virtual-Key sent with `wScan = 0`
    /// never reached them. The ledger and `release_all` go through here too, so a release always
    /// names the key exactly as its press did. Whether Windows took it.
    pub fn key(vk: u16, extended: bool, down: bool) -> bool {
        let stroke = key_stroke(vk, extended, down);
        note_stroke(&stroke);
        let input = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(stroke.vk),
                    wScan: stroke.scan,
                    dwFlags: KEYBD_EVENT_FLAGS(stroke.flags),
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        unsafe { send(&[input]) }
    }

    /// How keys are pressed, said once per process; and a key that has to go by Virtual-Key alone
    /// (no single-byte scan code: Pause, media keys — games may not see it), once per such key in a
    /// row, since a held key repeats. Never which key was pressed — not even which of those: the
    /// press may come from the viewer's own keyboard, whose keys are never named.
    fn note_stroke(stroke: &KeyStroke) {
        static SAID_SCAN: AtomicBool = AtomicBool::new(false);
        static LAST_VK_ONLY: AtomicU16 = AtomicU16::new(0);
        if stroke.by_scan_code() {
            if !SAID_SCAN.swap(true, Ordering::Relaxed) {
                tracing::debug!(
                    "keys are pressed by their hardware scan code (KEYEVENTF_SCANCODE): games \
                     reading DirectInput or raw input see them"
                );
            }
        } else if LAST_VK_ONLY.swap(stroke.vk, Ordering::Relaxed) != stroke.vk {
            tracing::debug!(
                kind = "pause_or_media",
                "key has no single-byte scan code (Pause or a media key): pressed by Virtual-Key \
                 only, games reading the keyboard directly may not see it"
            );
        }
    }

    fn handle_combo(name: &str) {
        match name {
            // Ctrl+Alt+Del is a Secure Attention Sequence: it can only be
            // synthesized by a SYSTEM process (SendSAS). In path B (user
            // session) this is a no-op.
            "ctrl_alt_del" => tracing::warn!(
                target: crate::KEY_NAMES_TARGET,
                "ctrl_alt_del requested but requires SYSTEM privileges (path A)"
            ),
            other => tracing::debug!(target: crate::KEY_NAMES_TARGET, "unhandled combo: {other}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::atomic::{AtomicU8, Ordering};

    use afklink_core::owner_hotkeys::{HotkeyAction, KeyboardProbe, MOD_ALT, MOD_CONTROL};

    const CTRL_ALT: u8 = MOD_CONTROL | MOD_ALT;

    /// Windows' keyboard: the modifiers the test puts down, the US layout.
    #[derive(Clone, Default)]
    struct AtPc(Arc<AtomicU8>);

    impl KeyboardProbe for AtPc {
        fn modifiers(&self) -> u8 {
            self.0.load(Ordering::SeqCst)
        }
        fn vk(&self, code: &str) -> Option<u16> {
            code_to_vk(code).map(|(vk, _)| vk)
        }
    }

    const PAUSE: (HotkeyAction, u8, u16) = (HotkeyAction::Pause, CTRL_ALT, 0x50);

    fn guard() -> (Arc<HotkeyGuard>, AtPc) {
        let pc = AtPc::default();
        let guard = Arc::new(HotkeyGuard::new(Box::new(pc.clone())));
        guard.set(vec![(HotkeyAction::EndSession, CTRL_ALT, 0x08), PAUSE]);
        (guard, pc)
    }

    /// Presses `code` with no driver, and says whether it went; it is let up again. Not on Windows,
    /// where it would really go.
    #[cfg(not(windows))]
    fn goes(injector: &SendInputInjector, code: &str) -> bool {
        let key = |d| InputMessage::Key {
            d,
            code: code.into(),
            key: None,
            mods: None,
            src: None,
        };
        injector.inject(&key(1)).unwrap();
        let went = injector.holds_key(code);
        injector.inject(&key(0)).unwrap();
        assert!(!injector.holds_key(code), "never left down");
        went
    }

    /// Negative: with no driver a viewer's Backspace or P is not sent, nor booked, while Ctrl+Alt is
    /// down: at the PC (whatever else is), or through us — any side, any order, whichever session, and
    /// Windows' state not showing it yet.
    #[cfg(not(windows))]
    #[test]
    fn a_viewers_press_of_the_owners_hotkey_is_not_sent() {
        let (guard, pc) = guard();
        let injector = SendInputInjector::new();
        injector.keep_hotkeys(guard.clone());
        for key in ["Backspace", "KeyP"] {
            for (mods, sent) in [
                (0, true),
                (MOD_CONTROL, true),
                (MOD_ALT, true),
                (CTRL_ALT, false),
                (CTRL_ALT | afklink_core::owner_hotkeys::MOD_WIN, false),
            ] {
                pc.0.store(mods, Ordering::SeqCst);
                assert_eq!(goes(&injector, key), sent, "{key} {mods:#x}");
            }
            assert!(goes(&injector, "KeyW"), "no combination's key");
            pc.0.store(0, Ordering::SeqCst);
            for (held, sent) in [
                (["ControlLeft", "ShiftLeft"], true),
                (["ControlLeft", "AltLeft"], false),
                (["AltLeft", "ControlRight"], false),
                (["ShiftRight", "AltRight"], false),
            ] {
                let keys = held.map(|code| code_to_vk(code).unwrap());
                lock(&injector.held).keys.extend(keys);
                assert_eq!(goes(&injector.clone(), key), sent, "{key} {held:?}");
                injector.release_all();
            }
        }
        // The owner chooses another: at once.
        pc.0.store(CTRL_ALT, Ordering::SeqCst);
        guard.set(vec![(HotkeyAction::Pause, CTRL_ALT, u16::from(b'Q'))]);
        assert!(goes(&injector, "KeyP") && !goes(&injector, "KeyQ"));
        guard.set(Vec::new());
        assert!(goes(&injector, "KeyQ"), "none registered");
    }

    /// Negative: the agent's own repeat of a held P stops once Ctrl+Alt is down, at the PC or through
    /// us (booked, not yet sent); another key's goes on.
    #[test]
    fn the_emulated_repeat_never_presses_the_owners_hotkey() {
        use repeat::Sink;
        for (code, at_pc, ours, goes_on) in [
            ("KeyP", 0, None, true),
            ("KeyP", CTRL_ALT, None, false),
            ("KeyP", 0, Some("AltRight"), false),
            ("KeyW", CTRL_ALT, None, true),
        ] {
            let (guard, pc) = guard();
            pc.0.store(at_pc, Ordering::SeqCst);
            let key = code_to_vk(code).unwrap();
            let mut held = Held {
                repeats: code.into(),
                ..Held::default()
            };
            held.keys.insert(key);
            held.keys.extend(ours.and_then(code_to_vk));
            let presses = Arc::new(AtomicU8::new(0));
            let count = presses.clone();
            let sink = LedgerSink {
                held: Arc::new(Mutex::new(held)),
                own: Arc::default(),
                desk: Mutex::new(None),
                hotkeys: Arc::new(OnceLock::from(guard)),
                press: Box::new(move |_| {
                    count.fetch_add(1, Ordering::SeqCst);
                }),
            };
            assert_eq!(sink.repeat(key), goes_on, "{code} {at_pc} {ours:?}");
            assert_eq!(presses.load(Ordering::SeqCst), u8::from(goes_on));
        }
    }

    /// A key held through `SendInput` is pressed again by the real worker, through the real sink: not
    /// once our window has the front, where the repeat stops; and under Mouse Keys not in the moment
    /// after a move, nor over our window. Another window's, or a confirmed owner's, goes on.
    #[test]
    fn the_emulated_repeat_stops_at_our_window() {
        use std::sync::atomic::AtomicU64;
        use std::time::Duration;

        use afklink_core::game_access::{RoleCell, ViewerRole};
        use afklink_core::test_support::for_process;
        use afklink_core::traits::WindowOwner;

        #[derive(Clone, Copy)]
        struct Now {
            front: u32,
            under: u32,
            mouse_keys: bool,
        }
        struct Fake(Arc<Mutex<Now>>, landing::Motion);
        impl landing::Desk for Fake {
            fn owner_in_front(&mut self) -> Option<WindowOwner> {
                let pid = lock(&self.0).front;
                Some(WindowOwner {
                    pid,
                    no_activate: false,
                    hwnd: 1,
                })
            }
            fn window_at(&mut self, _: (i32, i32)) -> Option<game_guard::WindowAt> {
                let pid = lock(&self.0).under;
                Some(game_guard::WindowAt {
                    hwnd: 2,
                    pid,
                    root: 2,
                    root_pid: pid,
                })
            }
            fn never_activates(&mut self, _: usize) -> bool {
                false
            }
            fn cursor(&mut self) -> Option<(i32, i32)> {
                Some((0, 0))
            }
            fn sent_onto(&mut self) -> Option<(i32, i32)> {
                None
            }
            fn headed_to(&mut self) -> Option<(i32, i32)> {
                None
            }
            fn motion(&mut self) -> landing::Motion {
                self.1.clone()
            }
            fn now(&mut self) -> Instant {
                Instant::now()
            }
            fn pause(&mut self, _: Duration) {
                unreachable!("the repeat waits for nothing");
            }
            fn mouse_keys_on(&mut self) -> Option<bool> {
                Some(lock(&self.0).mouse_keys)
            }
            fn button_down(&mut self, _: u8) -> bool {
                false
            }
        }

        const OURS: u32 = 4242;
        const KEY: repeat::Vk = (0x65, false);
        const LONG: Duration = Duration::from_secs(10);
        let elsewhere = Now {
            front: 7,
            under: 7,
            mouse_keys: false,
        };
        let keyed = Now {
            mouse_keys: true,
            ..elsewhere
        };
        let cases = [
            (ViewerRole::Guest, elsewhere, false, true),
            (
                ViewerRole::Guest,
                Now {
                    front: OURS,
                    ..elsewhere
                },
                false,
                false,
            ),
            (
                ViewerRole::Owner,
                Now {
                    front: OURS,
                    ..elsewhere
                },
                false,
                true,
            ),
            (
                ViewerRole::Guest,
                Now {
                    under: OURS,
                    ..elsewhere
                },
                true,
                true,
            ),
            (ViewerRole::Guest, keyed, false, true),
            (ViewerRole::Guest, keyed, true, false),
            (ViewerRole::Owner, keyed, true, true),
            (ViewerRole::Owner, keyed, false, true),
            (
                ViewerRole::Guest,
                Now {
                    under: OURS,
                    ..keyed
                },
                false,
                false,
            ),
        ];
        for (n, (role, then, moved, goes_on)) in cases.into_iter().enumerate() {
            let now = Arc::new(Mutex::new(elsewhere));
            let motion = landing::Motion::default();
            let presses = Arc::new(AtomicU64::new(0));
            let held: Arc<Mutex<Held>> = Arc::default();
            lock(&held).keys.insert(KEY);
            lock(&held).repeats = "Numpad5".into();
            let guest = role == ViewerRole::Guest;
            let role = Arc::new(RoleCell::fixed_key(role, true));
            let count = presses.clone();
            let sink = LedgerSink {
                held: held.clone(),
                own: Arc::new(Mutex::new(landing::Own {
                    guard: Some(for_process(OURS, role, Arc::default())),
                    game: None,
                })),
                desk: Mutex::new(Some(Box::new(Fake(now.clone(), motion.clone())))),
                hotkeys: Hotkeys::default(),
                press: Box::new(move |_| {
                    count.fetch_add(1, Ordering::SeqCst);
                }),
            };
            let engine = Arc::new(repeat::Engine::new(Arc::new(sink), || {
                repeat::RepeatTiming {
                    delay: Duration::from_millis(1),
                    interval: Duration::from_millis(1),
                }
            }));
            let pressed = || presses.load(Ordering::SeqCst);
            let until = |what: &str, done: &dyn Fn() -> bool| {
                let deadline = Instant::now() + LONG;
                while !done() {
                    assert!(Instant::now() < deadline, "case {n}: {what}");
                    std::thread::sleep(Duration::from_millis(1));
                }
            };
            engine.press(KEY, true, false);
            until("it repeats", &|| pressed() >= 3);
            if moved {
                motion.sent(Instant::now(), LONG * 100);
            }
            *lock(&now) = then;
            // The turn already due when it changed may have gone.
            std::thread::sleep(Duration::from_millis(5));
            let before = pressed();
            if goes_on {
                until("it goes on", &|| pressed() >= before + 3);
            } else {
                std::thread::sleep(Duration::from_millis(30));
                assert_eq!(pressed(), before, "case {n}: nothing more");
                // A skipped turn is not the end; a window of ours is.
                assert_eq!(engine.worker_running(), moved, "case {n}");
            }
            // Its own press may move the cursor under Mouse Keys: noted, where anything is kept.
            let noted = moved || (guest && then.mouse_keys && goes_on);
            assert_eq!(motion.settled_at().is_some(), noted, "case {n}");
            lock(&held).keys.clear();
            until("the worker exits", &|| !engine.worker_running());
        }
    }

    /// The real injector notes its moves in the book the router and the desk read. Off Windows, where
    /// it sends nothing.
    #[cfg(not(windows))]
    #[test]
    fn a_move_by_sendinput_is_noted_as_our_motion() {
        let rel = InputMessage::Rel {
            dx: 0.1,
            dy: 0.0,
            s: None,
            x: None,
            y: None,
        };
        for (event, noted) in [
            (rel, true),
            (InputMessage::Move { x: 0.5, y: 0.5 }, true),
            (InputMessage::Down { b: 0 }, false),
        ] {
            let injector = SendInputInjector::new();
            let before = Instant::now();
            injector.inject(&event).unwrap();
            let settled = injector.motion.settled_at();
            assert_eq!(
                settled.is_some_and(|at| at >= before + landing::SENDINPUT_SETTLES),
                noted
            );
        }
    }

    // Why most of these are `#[ignore]`d: `inject` and `release_all` reach the real `SendInput`
    // on Windows, so a plain `cargo test` would click the left and right buttons wherever the
    // developer's cursor is, hold Ctrl, move the pointer and type «привет» into whichever window
    // has focus. Run them on purpose, with nothing important focused:
    // `cargo test -p afklink-input -- --ignored`. Only tests that never reach `SendInput` stay
    // in the default run.

    /// The ledger is the contract; the `SendInput` calls under it are Windows-only, so
    /// these assert the bookkeeping, which is where the stuck-key bug actually lives.
    #[test]
    #[ignore = "drives the real cursor and keyboard; run manually with --ignored"]
    fn a_press_without_a_release_stays_held() {
        let inj = SendInputInjector::new();
        inj.inject(&InputMessage::Down { b: 0 }).unwrap();
        assert!(inj.has_held());
        inj.inject(&InputMessage::Up { b: 0 }).unwrap();
        assert!(!inj.has_held(), "the matching up must clear the ledger");
    }

    #[test]
    #[ignore = "drives the real cursor and keyboard; run manually with --ignored"]
    fn release_all_unwinds_buttons_and_keys() {
        let inj = SendInputInjector::new();
        inj.inject(&InputMessage::Down { b: 0 }).unwrap();
        inj.inject(&InputMessage::Key {
            d: 1,
            code: "ControlLeft".into(),
            key: None,
            mods: None,
            src: None,
        })
        .unwrap();
        assert!(inj.has_held());
        inj.release_all();
        assert!(!inj.has_held());
        inj.release_all(); // idempotent
        assert!(!inj.has_held());
    }

    #[test]
    #[ignore = "drives the real cursor and keyboard; run manually with --ignored"]
    fn the_release_all_message_is_handled_like_the_call() {
        let inj = SendInputInjector::new();
        inj.inject(&InputMessage::Down { b: 2 }).unwrap();
        inj.inject(&InputMessage::ReleaseAll).unwrap();
        assert!(!inj.has_held());
    }

    #[test]
    #[ignore = "drives the real cursor and keyboard; run manually with --ignored"]
    fn clones_share_one_ledger() {
        // The session task releases through its own handle; it has to undo presses the
        // event task performed.
        let a = SendInputInjector::new();
        let b = a.clone();
        a.inject(&InputMessage::Down { b: 0 }).unwrap();
        assert!(b.has_held());
        b.release_all();
        assert!(!a.has_held());
    }

    #[test]
    #[ignore = "drives the real cursor and keyboard; run manually with --ignored"]
    fn relative_moves_and_text_leave_nothing_held() {
        // Neither carries a transition, so neither may pollute the ledger that
        // release_all unwinds.
        let inj = SendInputInjector::new();
        inj.inject(&InputMessage::Rel {
            dx: 0.02,
            dy: -0.01,
            s: None,
            x: None,
            y: None,
        })
        .unwrap();
        inj.inject(&InputMessage::Text {
            text: "привет".into(),
            game: None,
        })
        .unwrap();
        assert!(!inj.has_held());
        inj.release_all(); // must stay a no-op, not a crash
        assert!(!inj.has_held());
    }

    // `RelCarry` is plain arithmetic: these never reach `SendInput`, so they run by default.

    #[test]
    fn slow_relative_moves_add_up_instead_of_rounding_away() {
        // A careful stroke: a hundred messages of 0.384 px each on a 1920-wide screen. Rounded one
        // by one every message is 0 px and the cursor never moves; carried, they make 38 px.
        let mut carry = RelCarry::default();
        let mut total = 0;
        for _ in 0..100 {
            let (dx, dy) = carry.step(0.0002, 0.0, 1920, 1080);
            assert_eq!(dy, 0);
            total += dx;
        }
        assert_eq!(total, 38, "0.0002 × 1920 × 100 = 38.4 px");
        assert!(carry.x.abs() <= 0.5, "what is left is under half a pixel");
    }

    #[test]
    fn the_carry_works_in_both_directions_and_on_both_axes() {
        let mut carry = RelCarry::default();
        let (mut sx, mut sy) = (0, 0);
        for _ in 0..10 {
            let (dx, dy) = carry.step(-0.0003, 0.0004, 1920, 1080);
            sx += dx;
            sy += dy;
        }
        // -0.0003 × 1920 × 10 = -5.76 px; 0.0004 × 1080 × 10 = 4.32 px.
        assert_eq!(sx, -6);
        assert_eq!(sy, 4);
    }

    #[test]
    fn a_relative_step_is_clamped_to_one_screen() {
        let mut carry = RelCarry::default();
        assert_eq!(carry.step(3.0, -3.0, 1920, 1080), (1920, -1080));
        assert_eq!(
            carry,
            RelCarry::default(),
            "whole pixels leave no remainder"
        );
    }

    #[test]
    fn a_non_number_moves_nothing_and_keeps_the_carry() {
        let mut carry = RelCarry::default();
        carry.step(0.0001, 0.0, 1920, 1080); // 0.192 px carried
        let before = carry;
        assert_eq!(carry.step(f64::NAN, 0.0, 1920, 1080), (0, 0));
        assert_eq!(carry.step(0.0, f64::INFINITY, 1920, 1080), (0, 0));
        assert_eq!(carry, before);
    }

    #[test]
    fn an_unmapped_key_is_not_recorded_as_held() {
        // Nothing was sent, so nothing can be stuck — recording it would make
        // release_all emit a key-up for a key that was never pressed. Safe to run by default:
        // an unmapped code stops at `code_to_vk` and never reaches `SendInput`, and the ledger
        // stays empty so `release_all` has nothing to send either.
        let inj = SendInputInjector::new();
        inj.inject(&InputMessage::Key {
            d: 1,
            code: "NoSuchKey".into(),
            key: None,
            mods: None,
            src: None,
        })
        .unwrap();
        assert!(!inj.has_held());
    }

    #[test]
    fn held_modifiers_read_as_hid_bits() {
        // The ledger alone, never `SendInput`: what typing game text asks before it types.
        let inj = SendInputInjector::new();
        assert_eq!(inj.held_modifier_bits(), 0);
        for code in ["ShiftLeft", "AltRight", "KeyA", "MetaLeft"] {
            lock(&inj.held).keys.insert(code_to_vk(code).unwrap());
        }
        assert_eq!(inj.held_modifier_bits(), 0x02 | 0x40 | 0x08);
        for code in [
            "ControlLeft",
            "ControlRight",
            "ShiftRight",
            "AltLeft",
            "MetaRight",
        ] {
            lock(&inj.held).keys.insert(code_to_vk(code).unwrap());
        }
        assert_eq!(inj.held_modifier_bits(), 0xFF);
    }

    /// The planner's point move on the SendInput path lands on the pixel: `MOUSEEVENTF_ABSOLUTE`'s
    /// `0..65535` maps onto the monitor as `floor(dx · width / 65536)` (measured: 27415 → 1505 on 3600
    /// px, where `m`'s edge mapping aimed at 1506). Builds the events only; nothing is sent.
    #[cfg(windows)]
    #[test]
    fn a_point_move_through_sendinput_lands_on_every_pixel() {
        for size in [3600, 2400, 1920, 1080, 2560, 3840, 5120, 1366] {
            for p in 0..size {
                let input = imp::absolute_pixel_input(p, p.min(size - 1), size, size);
                // SAFETY: `absolute_pixel_input` builds a mouse event; this reads its own fields.
                let (dx, dy) = unsafe { (input.Anonymous.mi.dx, input.Anonymous.mi.dy) };
                assert_eq!(
                    i64::from(dx) * i64::from(size) / 65536,
                    i64::from(p),
                    "{p} of {size}"
                );
                assert_eq!(dx, dy);
            }
        }
        // SAFETY: as above.
        let dx = unsafe {
            imp::absolute_pixel_input(1506, 0, 3600, 2400)
                .Anonymous
                .mi
                .dx
        };
        assert_eq!(i64::from(dx) * 3600 / 65536, 1506, "E1's 1505 is 1506 now");
    }

    /// Where a reading of the absolute coordinate `d` puts the cursor on a span of `size` pixels
    /// from `origin` ([`DESKTOP_READINGS`]; the first is the one measured).
    fn landing(read: fn(i64, i64) -> i64, d: i32, origin: i32, size: i32) -> i64 {
        i64::from(origin) + read(i64::from(d), i64::from(size))
    }

    /// The virtual desktops of the measured layouts (the primary 3600×2400 at the origin; a second
    /// monitor of 2560×1440 right of it, left of it at x = −2560, above it at y = −1440), a portrait
    /// monitor, and one larger than the primary — with both monitors of each.
    fn desktops() -> Vec<(Space, [Space; 2])> {
        let sp = |left, top, width, height| Space {
            left,
            top,
            width,
            height,
        };
        let primary = sp(0, 0, 3600, 2400);
        vec![
            (sp(0, 0, 6160, 2400), [sp(3600, 0, 2560, 1440), primary]),
            (
                sp(-2560, 0, 6160, 2400),
                [sp(-2560, 0, 2560, 1440), primary],
            ),
            (
                sp(0, -1440, 3600, 3840),
                [sp(0, -1440, 2560, 1440), primary],
            ),
            (
                sp(0, -400, 5040, 2800),
                [sp(3600, -400, 1440, 2560), primary],
            ),
            (
                sp(-7680, 0, 11_280, 4320),
                [sp(-7680, 0, 7680, 4320), primary],
            ),
        ]
    }

    /// Every pixel of each monitor (its first and last columns and rows included), through the
    /// virtual desktop's normalisation and back: the measured reading lands on the pixel itself, 0 px
    /// off, and no other plausible reading lands off the monitor — never on the one next door.
    #[test]
    fn a_pixel_of_a_monitor_lands_on_itself_and_never_on_its_neighbour() {
        for (virt, monitors) in desktops() {
            for m in monitors {
                let rows = [m.top, m.top + 1, m.top + m.height / 2, m.top + m.height - 1];
                for x in m.left..m.left + m.width {
                    for y in rows {
                        let (dx, dy) = desktop_pixel_abs(x, y, virt, m).unwrap();
                        assert!((0..=65535).contains(&dx) && (0..=65535).contains(&dy));
                        assert_eq!(
                            landing(DESKTOP_READINGS[0], dx, virt.left, virt.width),
                            i64::from(x),
                            "{m:?} x {x}"
                        );
                        for read in DESKTOP_READINGS {
                            let lx = landing(read, dx, virt.left, virt.width);
                            let ly = landing(read, dy, virt.top, virt.height);
                            assert!(
                                m.contains(lx as i32, ly as i32),
                                "{m:?} {x},{y} -> {lx},{ly}"
                            );
                        }
                    }
                }
                for y in m.top..m.top + m.height {
                    let (_, dy) = desktop_pixel_abs(m.left, y, virt, m).unwrap();
                    assert_eq!(
                        landing(DESKTOP_READINGS[0], dy, virt.top, virt.height),
                        i64::from(y),
                        "{m:?} y {y}"
                    );
                    for read in DESKTOP_READINGS {
                        let ly = landing(read, dy, virt.top, virt.height);
                        assert!((i64::from(m.top)..i64::from(m.top + m.height)).contains(&ly));
                    }
                }
            }
        }
    }

    /// Why aiming at the pixel's centre alone was not enough: it is exact under the measured
    /// reading, but at the first column of a monitor right of the primary the corner-to-corner
    /// reading puts it one pixel left — on the primary (the live run's 3600 → 3599).
    #[test]
    fn the_centre_alone_lands_on_the_neighbour_under_another_reading() {
        let (virt, x) = (6160, 3600i64);
        let centre = ((x as f64 + 0.5) / 6160.0 * ABS_MAX).round() as i64;
        assert_eq!(DESKTOP_READINGS[0](centre, virt), x);
        assert_eq!(DESKTOP_READINGS[2](centre, virt), x - 1);
    }

    /// Off the monitor or off the virtual desktop — the monitor is gone, or a size is unknown —
    /// nothing is sent: the pixel just past each edge, an empty desktop or monitor.
    #[test]
    fn a_pixel_off_its_monitor_or_the_virtual_desktop_is_refused() {
        for (virt, [m, primary]) in desktops() {
            let (x1, y1) = (m.left + m.width, m.top + m.height);
            for (x, y) in [
                (m.left - 1, m.top),
                (x1, m.top),
                (m.left, m.top - 1),
                (m.left, y1),
                (i32::MIN, i32::MAX),
            ] {
                assert_eq!(desktop_pixel_abs(x, y, virt, m), None, "{m:?} {x},{y}");
            }
            assert!(desktop_pixel_abs(x1 - 1, y1 - 1, virt, m).is_some());
            // A monitor the virtual desktop does not hold: refused.
            let outside = Space {
                left: virt.left + virt.width,
                ..m
            };
            assert_eq!(desktop_pixel_abs(outside.left, m.top, virt, outside), None);
            assert!(desktop_pixel_abs(primary.left, primary.top, virt, primary).is_some());
        }
        let empty = Space {
            left: 0,
            top: 0,
            width: 0,
            height: 2400,
        };
        let m = Space { width: 10, ..empty };
        assert_eq!(desktop_pixel_abs(0, 0, empty, m), None);
        assert_eq!(desktop_pixel_abs(0, 0, m, empty), None);
        let negative = Space { width: -5, ..empty };
        assert_eq!(desktop_pixel_abs(0, 0, negative, m), None);
    }

    /// The protocol's extremes: monitors 16384 wide at origins of ±65536. Nothing overflows. Past
    /// 21845 px a 16-bit coordinate step is more than a third of a pixel and cannot reach every
    /// pixel exactly — but no reading of the coordinate chosen ever lands off the monitor (a
    /// pixel with no such coordinate is refused); below that span the measured reading is exact.
    #[test]
    fn the_virtual_desktop_at_the_protocols_extremes_never_lands_off_the_monitor() {
        let virt = Space {
            left: -65_536,
            top: -65_536,
            width: 65_536 + 65_536 + 16_384,
            height: 65_536 + 65_536 + 16_384,
        };
        for m in [
            Space {
                left: -65_536,
                top: -65_536,
                width: 16_384,
                height: 16_384,
            },
            Space {
                left: 65_536,
                top: 65_536,
                width: 16_384,
                height: 16_384,
            },
        ] {
            for (x, y) in [
                (m.left, m.top),
                (m.left + m.width - 1, m.top + m.height - 1),
                (m.left + 1, m.top + m.height / 2),
            ] {
                let Some((dx, dy)) = desktop_pixel_abs(x, y, virt, m) else {
                    continue;
                };
                for read in DESKTOP_READINGS {
                    let lx = landing(read, dx, virt.left, virt.width) as i32;
                    let ly = landing(read, dy, virt.top, virt.height) as i32;
                    assert!(m.contains(lx, ly), "{m:?} {x},{y} -> {lx},{ly}");
                }
            }
        }
        let narrow = Space {
            left: -16_384,
            top: 0,
            width: 21_845,
            height: 100,
        };
        for x in narrow.left..narrow.left + narrow.width {
            let (dx, _) = desktop_pixel_abs(x, 0, narrow, narrow).unwrap();
            assert_eq!(
                landing(DESKTOP_READINGS[0], dx, narrow.left, narrow.width),
                i64::from(x)
            );
        }
    }

    /// A monitor's rectangle is mapped onto only while a monitor still has exactly that rectangle;
    /// an empty or negative one never is.
    #[test]
    fn a_monitor_is_there_only_with_its_very_rectangle() {
        let m = Space {
            left: -2560,
            top: 0,
            width: 2560,
            height: 1440,
        };
        assert!(monitor_still_there(m, Some(m)));
        assert!(!monitor_still_there(m, None), "unplugged");
        let moved = Space { left: 3600, ..m };
        assert!(!monitor_still_there(m, Some(moved)), "re-arranged");
        let empty = Space { width: 0, ..m };
        assert!(!monitor_still_there(empty, Some(empty)));
        let negative = Space { height: -1, ..m };
        assert!(!monitor_still_there(negative, Some(negative)));
    }

    /// Today's outputs, pinned: the relative move's whole pixels and carry for a table of fractions
    /// (the camera on the primary), and the wheel's notches — values taken from the code before
    /// other monitors existed.
    #[test]
    fn the_primary_relative_and_wheel_outputs_are_todays() {
        let mut carry = RelCarry::default();
        let table = [
            ((0.01, 0.0), (36, 0)),
            ((0.000_1, 0.000_1), (0, 0)),
            ((0.000_1, 0.000_1), (1, 0)),
            ((-0.5, 0.25), (-1800, 600)),
            ((2.0, -3.0), (3600, -2400)),
            ((f64::NAN, 0.1), (0, 0)),
        ];
        for ((dx, dy), want) in table {
            assert_eq!(carry.step(dx, dy, 3600, 2400), want, "{dx},{dy}");
        }
        use afklink_protocol::WheelMode;
        let per = wheel::PIXELS_PER_NOTCH;
        for (delta, mode, want) in [
            (100.0, WheelMode::Pixel, 1.0),
            (3.0, WheelMode::Line, 1.0),
            (-250.0, WheelMode::Pixel, -2.5),
        ] {
            let notches = wheel::notches(delta, mode, per);
            assert!((notches - want).abs() < 1e-12, "{delta}: {notches}");
        }
    }

    /// Today's `SendInput` events on the primary, pinned byte for byte: `m`'s absolute event, the
    /// point move's pixel-centre event, both without `MOUSEEVENTF_VIRTUALDESK` — values taken from
    /// the code before other monitors existed — and the other monitors' event is the only one with
    /// it. Builds the events only; nothing is sent.
    #[cfg(windows)]
    #[test]
    fn the_primary_sendinput_events_are_todays() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_MOVE, MOUSEEVENTF_VIRTUALDESK,
        };
        let fields = |input: windows::Win32::UI::Input::KeyboardAndMouse::INPUT| {
            // SAFETY: the helpers build mouse events; this reads their own fields.
            unsafe {
                (
                    input.Anonymous.mi.dx,
                    input.Anonymous.mi.dy,
                    input.Anonymous.mi.dwFlags,
                )
            }
        };
        let primary = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE;
        for ((x, y), want) in [
            ((0.0, 0.0), (0, 0)),
            ((1.0, 1.0), (65535, 65535)),
            ((0.5, 0.5), (32768, 32768)),
            ((0.25, 0.75), (16384, 49151)),
            ((0.1234, 0.9876), (8087, 64722)),
            ((-0.3, 1.4), (0, 65535)),
        ] {
            assert_eq!(
                fields(imp::absolute_input(x, y)),
                (want.0, want.1, primary),
                "{x},{y}"
            );
        }
        for ((px, py, w, h), want) in [
            ((0, 0, 3600, 2400), (9, 14)),
            ((1505, 828, 3600, 2400), (27406, 22623)),
            ((3599, 2399, 3600, 2400), (65526, 65521)),
            ((2187, 1371, 3600, 2400), (39822, 37451)),
        ] {
            assert_eq!(
                fields(imp::absolute_pixel_input(px, py, w, h)),
                (want.0, want.1, primary)
            );
        }
        // The primary's top-left pixel is on any virtual desktop: the event exists, and it alone
        // carries `MOUSEEVENTF_VIRTUALDESK`.
        let (_, _, flags) = fields(imp::desktop_pixel_input(0, 0).unwrap());
        assert_eq!(flags, primary | MOUSEEVENTF_VIRTUALDESK);
        let rel = Mutex::new(RelCarry::default());
        let input = imp::relative_input_on(0.01, -0.02, &rel, Some((3600, 2400))).unwrap();
        assert_eq!(fields(input), (36, -48, MOUSEEVENTF_MOVE));
        let on_monitor = imp::relative_input_on(0.01, -0.02, &rel, Some((2560, 1440))).unwrap();
        assert_eq!(
            fields(on_monitor),
            (26, -29, MOUSEEVENTF_MOVE),
            "its own size"
        );
    }

    /// An activation click is one array of three: the point move onto the checked pixel, the button
    /// down, the button up. Builds the events only; nothing is sent.
    #[cfg(windows)]
    #[test]
    fn an_activation_click_is_one_array_of_move_down_up() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
        };
        let [mv, down, up] = imp::activation_inputs(0, 1506, 700, 3600, 2400).unwrap();
        let point = imp::absolute_pixel_input(1506, 700, 3600, 2400);
        // SAFETY: all are mouse events; this reads their own fields.
        let (mv, pm, down, up) = unsafe {
            (
                mv.Anonymous.mi,
                point.Anonymous.mi,
                down.Anonymous.mi,
                up.Anonymous.mi,
            )
        };
        assert_eq!(
            (mv.dx, mv.dy, mv.dwFlags),
            (pm.dx, pm.dy, pm.dwFlags),
            "onto the pixel"
        );
        assert_eq!(down.dwFlags, MOUSEEVENTF_LEFTDOWN);
        assert_eq!(up.dwFlags, MOUSEEVENTF_LEFTUP);
        let [_, down, up] = imp::activation_inputs(2, 0, 0, 3600, 2400).unwrap();
        // SAFETY: as above.
        let (down, up) = unsafe { (down.Anonymous.mi, up.Anonymous.mi) };
        assert_eq!(
            (down.dwFlags, up.dwFlags),
            (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP)
        );
        assert!(imp::activation_inputs(7, 0, 0, 3600, 2400).is_none());
    }

    /// An activation click's one `SendInput` call taken only in part: the move and the press — the
    /// release once more (one extra up); less — no click, nothing sent again.
    #[test]
    fn a_partial_activation_click_sends_one_extra_release() {
        let mut ups = 0;
        assert_eq!(activation_sent(3, || unreachable!()), Ok(()));
        assert_eq!(
            activation_sent(2, || {
                ups += 1;
                true
            }),
            Ok(())
        );
        assert_eq!(ups, 1, "one extra up");
        assert!(activation_sent(2, || false).is_err_and(|e| e.contains("stays down")));
        assert!(activation_sent(1, || unreachable!()).is_err_and(|e| e.contains("no click")));
        assert!(activation_sent(0, || unreachable!()).is_err());
    }

    /// The planner's exact move goes as its counts, a plain relative move.
    #[cfg(windows)]
    #[test]
    fn an_exact_move_through_sendinput_is_its_counts() {
        use windows::Win32::UI::Input::KeyboardAndMouse::MOUSEEVENTF_MOVE;
        let input = imp::relative_counts_input(-7, 12);
        // SAFETY: `relative_counts_input` builds a mouse event; this reads its own fields.
        let mi = unsafe { input.Anonymous.mi };
        assert_eq!((mi.dx, mi.dy), (-7, 12));
        assert_eq!(mi.dwFlags, MOUSEEVENTF_MOVE);
    }

    #[test]
    fn button_log_names_follow_the_protocol_ids() {
        assert_eq!(super::button_name(0), "left");
        assert_eq!(super::button_name(1), "middle");
        assert_eq!(super::button_name(2), "right");
        assert_eq!(super::button_name(7), "other");
    }

    /// `SendInput` cannot confine input, so in game scope its default drops every press — none can
    /// hold — and on the desktop a key holds only when it has a Windows mapping. Pure: nothing is
    /// injected.
    #[test]
    fn sendinput_says_a_press_can_hold_only_on_the_desktop_and_only_for_a_mapped_key() {
        use afklink_core::traits::{GameScope, InputScope};
        let inj = SendInputInjector::new();
        let key = |code: &str| InputMessage::Key {
            d: 1,
            code: code.into(),
            key: None,
            mods: None,
            src: None,
        };
        let game = InputScope::Game(GameScope {
            state: afklink_protocol::GameWindowState::Shown,
            window: None,
        });
        assert!(inj.press_may_hold(&key("KeyA"), &InputScope::Desktop));
        assert!(inj.press_may_hold(&InputMessage::Down { b: 0 }, &InputScope::Desktop));
        for code in ["", "Bogus"] {
            assert!(
                !inj.press_may_hold(&key(code), &InputScope::Desktop),
                "{code:?}"
            );
        }
        assert!(!inj.press_may_hold(&key("KeyA"), &game));
        assert!(!inj.press_may_hold(&InputMessage::Down { b: 0 }, &game));
    }
}
