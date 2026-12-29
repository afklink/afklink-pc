//! Native FakerInput API v1 reports, as documented by Ryochan7/FakerInput's
//! fakerinputcommon.h and Ryochan7/FakerInputDll's fakerinputclient.cpp.
//! No DLL, installer, keyboard hook or reads of the owner's keyboard are involved.
//!
//! [`SessionInputBackend`] (built by `create_input_injector`) opens the FakerInput device only while
//! a session is live, so nothing is held open or sent between sessions. While it is open,
//! [`FakerInputInjector`] routes each event to HID or to `SendInput`.
//! ## Which path an event takes
//!
//! One invariant: **the path that pressed a key or button is the path that releases it.** A press
//! held by an HID report stays down until a neutral HID report clears it, so a press on one path
//! and a release on the other strands state. Therefore:
//!
//! * a new press and any move (`r`, `m`) follow the current target — HID when the Default desktop
//!   of the active console session has the input, SendInput otherwise (the UAC secure desktop, the
//!   lock screen, or a desktop we cannot confirm). HID is deliberately *not* gated by the foreground
//!   window's privilege: the owner controls their own PC, so HID reaches an administrator window
//!   exactly as a physical keyboard would;
//! * a repeat press goes to the path already holding the key, and releases (`u`, key-up, `ra`,
//!   `release_all`) follow whoever holds it, whatever the target is now;
//! * the game-mode wheel (`w` with `game: true`) follows the target in whole HID notches, because
//!   games reading the mouse directly ignore SendInput wheels. Every other wheel stays on smooth
//!   SendInput (the HID descriptor has no Resolution Multiplier, so HID scrolls in steps), except in
//!   game-only mode or to an elevated window (UIPI drops SendInput there), where stepped beats none
//!   ([`super::game_guard::Reach`]);
//! * game text (`text` with `game: true`) is typed as key presses on the PC's layout by a worker
//!   ([`typing`]), and later input waits behind it; other text uses SendInput unless the game guard
//!   routes it here.
//!
//! A move's report comes from the cursor-sync planner (`crate::cursor_sync`). An absolute position
//! (`m`) goes as FakerInput's absolute report (report 4); since that and the buttons' report 3 are
//! two collections with no promised order, a button change right after an absolute move waits (in
//! the queue, never on the caller's thread) until `GetCursorPos` shows the move, at most
//! [`ORDER_WAIT_MAX`]. The left button goes in report 4 itself, which then names no place, where
//! Windows would drop it in report 3: after typing keys on Windows 10 ([`drops_left_after_typing`]).
//! A key or button released sooner than [`typing::TAP_MIN_HOLD`] after its press
//! is released that long after it, so a polling game sees a tap. HID keys auto-repeat in Windows'
//! own HID keyboard driver and end any emulated SendInput repeat (`super::repeat`). In game-only
//! mode [`button_watch`] re-sends a release the game plainly missed.
//!
//! Input that waited is judged again as it goes: whatever is kept from a session's viewer when it
//! comes (`afklink_core::own_windows`) must not land after the pointer moved or a window came
//! forward. `HidRuntime::execute` asks once for every event, after its last wait; the typing before
//! every step ([`super::landing`]). There too, last of all, a key-down is judged for the owner's
//! hotkeys (`HidRuntime::judge_hotkey`).
//!
//! [`HidRuntime`] routes and keeps the held state, generic over [`Driver`] and [`Host`] with time
//! passed in, so tests drive it with fakes on a virtual clock.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(any(windows, test))]
use std::sync::Condvar;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use afklink_core::owner_hotkeys::function_key;
#[cfg(windows)]
use afklink_core::owner_hotkeys::HotkeyGuard;
use afklink_core::owner_hotkeys::Verdict;
use afklink_core::person_at_pc::Kind;
use afklink_core::sync::lock;
#[cfg(windows)]
use afklink_core::traits::{
    CursorSample, CursorShape, DriverPresence, InputReach, InputScope, MonitorTarget, OwnWindows,
    WindowOwner, WindowTarget,
};
use afklink_core::traits::{GameFocus, GameInputWindow, GameScope, InputInjector};
#[cfg(windows)]
use afklink_protocol::metrics::LayoutFollowCounts;
use afklink_protocol::{InputMessage, WheelMode};
use anyhow::{bail, ensure, Result};

use super::cursor_sync::{
    CursorLook, Elevation, Placement, Plan, RelEvent, RelPath, Space, WheelTally,
};
use super::game_guard::Reach;
#[cfg(windows)]
use super::game_guard::{
    sendinput_reaches,
    system::{window_at, window_pid, SystemGuard},
    Activation, WindowAt,
};
use super::game_guard::{GameGuard, GuardHost};
#[cfg(windows)]
use super::landing::owner_at;
use super::landing::{
    a_key, may_land, moved_by_key, settles_in, Desk, Kept, Motion, Own, HID_SETTLES,
    SENDINPUT_SETTLES,
};
#[cfg(windows)]
use super::reach::{Landing, LastRead, Press as FreshPress, ReachWatch};
use super::wheel::{HID_PIXELS_PER_NOTCH, PIXELS_PER_NOTCH, STEPPED_CARRY_PAUSE};
use super::{hotkey_mods, RelCarry, SendInputInjector};
use button_watch::{ButtonProbe, ButtonWatch};
#[cfg(windows)]
use follow::Follow;
use language::Asker;
#[cfg(windows)]
use language::Languages;
use locks::LockKey;
use mouse_kernel::{split_axes, MouseKernel};
use typing::{Gate, Keyboard, PressHold, TextPath, Typist, MAX_QUEUED_CHARS, MAX_QUEUED_JOBS};
#[cfg(any(windows, test))]
use waiting::Waiting;

// Did the game take each button change the driver wrote (game-only mode)? A release it plainly
// missed goes once more.
mod button_watch;
// Direct HID access for a host that runs its own input policy (`direct.rs`).
#[cfg(windows)]
mod direct;
#[cfg(windows)]
pub use direct::{
    DirectHid, HidCursor, HidCursorLook, HidCursorPlan, HidInputPaused, HidKey, HidLanguageSwitch,
    HidLayoutProgress, HidMouse, HidTextStroke,
};
#[cfg(windows)]
pub use typing::PressHold as HidPressHold;
#[cfg(test)]
mod fake;
#[cfg(windows)]
mod layouts;
// Hand-run diagnostics (ignored tests): how the foreground application reacts to each way of moving
// the cursor, and the absolute position's clicks and drags through the router in Notepad; they need
// this module's device, router and report internals.
#[cfg(all(test, windows))]
mod click_probe;
// The PC's layout, Caps Lock and Num Lock follow the viewer's keys: the one decision.
mod follow;
// The viewer's language on the PC for the connection.
pub(crate) mod language;
mod locks;
mod mouse_kernel;
#[cfg(all(test, windows))]
mod mouse_probe;
// Live checks on another monitor than the primary (ignored: they move the real cursor).
#[cfg(all(test, windows))]
mod monitor_live;
#[cfg(windows)]
pub(crate) mod platform;
pub(crate) mod typing;
mod waiting;

type Report = [u8; 65];

/// Only output reports; deliberately no input-reading operation in this interface.
trait Driver: Send {
    fn write(&mut self, report: &Report) -> Result<()>;
    /// The clock (the tests' is virtual).
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// Whether a report moves the pointer: an absolute one that names a place, or a relative one with counts.
fn is_motion(report: &Report) -> bool {
    match report[2] {
        3 => report[4..8] != [0; 4],
        4 => report[4..8] != [0xff; 4],
        _ => false,
    }
}

fn wrap(payload: &[u8]) -> Report {
    let mut report = [0; 65];
    report[0] = 0x40;
    report[1] = payload.len() as u8;
    report[2..2 + payload.len()].copy_from_slice(payload);
    report
}

fn keyboard(modifiers: u8, keys: &BTreeSet<u8>) -> Report {
    let mut payload = [0; 9];
    payload[0] = 1;
    payload[1] = modifiers;
    for (slot, key) in payload[3..].iter_mut().zip(keys) {
        *slot = *key;
    }
    wrap(&payload)
}

/// What a report is to the watch for a person at the PC: keys or mouse, and for the keyboard report
/// whether it holds a key or a modifier (the media keys' report, id 2, says nothing of those).
fn own_input(report: &Report) -> (Kind, Option<bool>) {
    match report[2] {
        1 => (Kind::Keys, Some(report[3..11].iter().any(|b| *b != 0))),
        2 => (Kind::Keys, None),
        _ => (Kind::Mouse, None),
    }
}

/// The relative mouse report: `[3, buttons, x_lo, x_hi, y_lo, y_hi, wheel, pan]`. X and Y are
/// signed 16-bit; Wheel and AC Pan one signed byte each, −127..127 in FakerInput's descriptor
/// (`Device.c`), with no Resolution Multiplier — whole notches. HID signs: Wheel > 0 scrolls up
/// (away from the user), AC Pan > 0 scrolls right.
fn mouse(buttons: u8, x: i16, y: i16, wheel: i8, pan: i8) -> Report {
    let mut payload = [3, buttons, 0, 0, 0, 0, 0, 0];
    payload[2..4].copy_from_slice(&x.to_le_bytes());
    payload[4..6].copy_from_slice(&y.to_le_bytes());
    payload[6] = wheel.to_le_bytes()[0];
    payload[7] = pan.to_le_bytes()[0];
    wrap(&payload)
}

/// FakerInput's absolute mouse report (`FakerInputAbsMouseReport`: id 4, buttons, X and Y as
/// little-endian u16 over `LOGICAL 0..32767`, wheel — upstream `Device.c`, `fakerinputcommon.h`). A
/// separate collection: to Windows a second mouse with its own buttons. The buttons stay on the relative
/// report, held through an absolute move (the cursor-sync planner moves absolutely while one is held
/// only to bring a cursor back from another monitor; an `m` during a drag is absolute too), but for a
/// left Windows would drop there ([`drops_left_after_typing`]); the wheel is always 0.
fn absolute_mouse(buttons: u8, x: u16, y: u16) -> Report {
    let [xl, xh] = x.to_le_bytes();
    let [yl, yh] = y.to_le_bytes();
    wrap(&[4, buttons, xl, xh, yl, yh, 0])
}

/// An absolute report with this for X and Y, past its logical range, names no place: Windows takes its
/// buttons and leaves the cursor where it is (measured on Windows 10 and 11).
const NOWHERE: u16 = 0xffff;

/// The first build of Windows 11.
const WINDOWS_11: u32 = 22_000;

/// Whether this Windows drops a left press of the relative report while a typing key of the driver's is
/// down, or was a moment ago: it never reaches Windows' raw input, let alone a program. In the absolute
/// report it goes through; the right and the middle button go through in either. Measured: build 19044
/// drops it, 26100 does not. One that cannot be read is taken not to.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn drops_left_after_typing(build: Option<u32>) -> bool {
    build.is_some_and(|build| build < WINDOWS_11)
}

/// How long after the last typing key came up a left press may still be dropped: the last one seen was
/// 743 ms after it, and this leaves a margin.
const LEFT_DROPPED_WITHIN: Duration = Duration::from_millis(1000);

/// Whether a key of the keyboard report counts as typing: letters, digits, punctuation, Space, Enter,
/// Escape, Backspace, Tab, the keypad and the key beside the left Shift. Not Caps Lock, the function keys,
/// the arrows and the keys around them.
fn is_typing(usage: u8) -> bool {
    matches!(usage, 0x04..=0x38 | 0x54..=0x64)
}

/// The left button's bit in either mouse report.
const LEFT: u8 = 1;

/// What FakerInput's absolute report carries to put the cursor on pixel `(px, py)` of the primary
/// `width`×`height` monitor.
///
/// Windows maps the report onto the monitor as `floor(X · width / 32768)`. A probe at 3600×2400
/// (sent with the mapping `round(px / width · 32767)`): X 19915 → 2187, 13708 → 1506,
/// 12342 → 1355, 18550 → 2037; Y 11305 → 828, 13353 → 978, 18732 → 1371, 20780 → 1521 — every one
/// fits that formula, while `/ 32767` (floored or rounded) and a detour through `0..65535` each miss
/// at least one. So this aims at the pixel's centre, `(px + 0.5) · 32768 / width`, rounded: the
/// rounding moves the point by at most `width / 65536` px, which keeps it inside `px` for any width
/// under 32768. The old mapping aimed at the pixel's left edge and landed one short about half the
/// time (2188 → 2187).
pub(crate) fn absolute_wire(px: i32, py: i32, width: i32, height: i32) -> (u16, u16) {
    let axis = |p: i32, size: i32| -> u16 {
        let size = size.max(1);
        let centre = f64::from(p.clamp(0, size - 1)) + 0.5;
        (centre * 32768.0 / f64::from(size))
            .round()
            .clamp(0.0, 32767.0) as u16
    };
    (axis(px, width), axis(py, height))
}

/// FakerInput's HID identity, as `HidD_GetAttributes` reports it on each of its collections — what
/// the official client (fakerinputclient.cpp) matches on. The interface *path* does not carry it:
/// the device is root-enumerated (`ROOT\SYSTEM\NNNN`, hardware id `root\FakerInput`), so its
/// collections' paths read `\\?\hid#system&colNN#…`, with no `vid_fe0f&pid_00ff` in them.
const VENDOR_ID: u16 = 0xfe0f;
const PRODUCT_ID: u16 = 0x00ff;
/// The usage page of the two vendor collections the API goes through.
const VENDOR_USAGE_PAGE: u16 = 0xff00;
/// Both vendor collections' output report: the report id and 64 bytes — a [`Report`].
const VENDOR_OUTPUT_LEN: u16 = 65;
const _: () = assert!(VENDOR_OUTPUT_LEN as usize == std::mem::size_of::<Report>());

/// What one HID interface is to us, from its attributes and top-level caps ([`classify`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Collection {
    /// Another device (a real keyboard, a headset, a security key): nothing more is read from it.
    Foreign,
    /// One of FakerInput's own keyboard, mouse or consumer-control collections (or any other of its
    /// collections that is not the API's): Windows owns these; they are never opened for writing.
    Other,
    /// Vendor usage 1: the control collection every input report is written to.
    Control,
    /// Vendor usage 2: the API collection, whose feature report 0x42 carries the API version.
    Api,
    /// A vendor collection whose output report is not [`VENDOR_OUTPUT_LEN`] bytes: a driver build
    /// this client does not speak to.
    Incompatible,
}

impl Collection {
    /// For the log.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Foreign => "foreign",
            Self::Other => "other",
            Self::Control => "control",
            Self::Api => "api",
            Self::Incompatible => "incompatible",
        }
    }
}

/// Whether HID attributes are FakerInput's.
pub(crate) fn is_fakerinput(vendor_id: u16, product_id: u16) -> bool {
    vendor_id == VENDOR_ID && product_id == PRODUCT_ID
}

/// Which collection an HID interface is, from its VID/PID, its top-level usage page and usage, and
/// its output report length — the official client's rule, never the interface path. Pure, so it is
/// tested without a device.
pub(crate) fn classify(
    vendor_id: u16,
    product_id: u16,
    usage_page: u16,
    usage: u16,
    output_len: u16,
) -> Collection {
    if !is_fakerinput(vendor_id, product_id) {
        return Collection::Foreign;
    }
    match (usage_page, usage) {
        (VENDOR_USAGE_PAGE, 1 | 2) if output_len != VENDOR_OUTPUT_LEN => Collection::Incompatible,
        (VENDOR_USAGE_PAGE, 1) => Collection::Control,
        (VENDOR_USAGE_PAGE, 2) => Collection::Api,
        _ => Collection::Other,
    }
}

/// How long a `warn` about a given failure is suppressed after one is emitted.
const WARN_EVERY: Duration = Duration::from_secs(10);

/// A rate limiter for a repeating `warn`: emit the first at once, then at most one every
/// [`WARN_EVERY`], each carrying how many were suppressed in between. Mirrors the `SendInput`
/// `refused` limiter so a stuck condition (a wrong target, a failing write) cannot write sixty
/// lines a second.
struct WarnThrottle {
    last: Mutex<Option<Instant>>,
    suppressed: AtomicU64,
}

impl WarnThrottle {
    const fn new() -> Self {
        Self {
            last: Mutex::new(None),
            suppressed: AtomicU64::new(0),
        }
    }

    /// `Some(n)` when it is time to warn again — `n` is how many were suppressed since the last one
    /// — or `None` while still inside the quiet window.
    fn should_warn(&self) -> Option<u64> {
        let now = Instant::now();
        let mut last = lock(&self.last);
        let suppressed = self.suppressed.fetch_add(1, Ordering::Relaxed);
        if last.is_none_or(|t| now.saturating_duration_since(t) >= WARN_EVERY) {
            *last = Some(now);
            self.suppressed.store(0, Ordering::Relaxed);
            Some(suppressed)
        } else {
            None
        }
    }
}

/// Failed HID writes: throttled so a briefly failing device does not flood the log.
static WRITE_WARN: WarnThrottle = WarnThrottle::new();

#[derive(Default)]
struct Held {
    keys: BTreeSet<u8>,
    modifiers: u8,
    media: u8,
    // An unsuccessful write can still have reached the device. Only a successful neutral
    // report clears uncertainty; never forget a failed key-up or replay relative motion.
    dirty_keyboard: bool,
    dirty_media: bool,
    /// The relative report's buttons...
    dirty_mouse: bool,
    /// ... and the absolute one's: two mice to Windows, each let go by its own neutral report alone.
    dirty_absolute: bool,
}

/// The keyboard's modifiers (HID bits) as the device's reports alone have them, typed text's
/// included.
#[derive(Default)]
struct DeviceModifiers {
    /// Down, or maybe down: a refused report may have reached the device.
    down: u8,
    /// When a report last let each up.
    let_up_at: [Option<Instant>; 8],
}

/// How long Windows may still be busy with the driver's reports, at worst: its keys go one by one
/// through every program's keyboard hook, and a burst of them queues. A key by `SendInput` goes in ahead
/// of that queue, so this long after a modifier came up it counts as down for one.
const HID_OVERTAKEN: Duration = Duration::from_secs(1);

impl DeviceModifiers {
    fn reported(&mut self, modifiers: u8, taken: bool, now: Instant) {
        let gone = self.down & !modifiers;
        self.down = modifiers | if taken { 0 } else { self.down };
        for (bit, at) in self.let_up_at.iter_mut().enumerate() {
            if gone & (1 << bit) != 0 {
                *at = Some(now);
            }
        }
    }

    /// Those let up less than `within` ago, and how long until that is past for the last.
    fn let_up(&self, within: Duration, now: Instant) -> (u8, Duration) {
        let mut let_up = (0, Duration::ZERO);
        for (bit, at) in self.let_up_at.iter().enumerate() {
            let left = at.map_or(Duration::ZERO, |at| {
                within.saturating_sub(now.saturating_duration_since(at))
            });
            if !left.is_zero() {
                let_up = (let_up.0 | (1 << bit), let_up.1.max(left));
            }
        }
        let_up
    }
}

/// The typing keys as the device's reports alone have them, typed text's included.
#[derive(Default)]
struct TypingKeys {
    /// One is down, or maybe: a refused report may have reached the device.
    down: bool,
    /// When a report last let the last of them up.
    let_up_at: Option<Instant>,
}

impl TypingKeys {
    fn reported(&mut self, keys: &[u8], taken: bool, now: Instant) {
        let down = keys.iter().any(|&usage| is_typing(usage));
        if taken && self.down && !down {
            self.let_up_at = Some(now);
        }
        self.down = down || self.down && !taken;
    }

    /// Down now, or let up less than [`LEFT_DROPPED_WITHIN`] ago.
    fn lately(&self, now: Instant) -> bool {
        self.down
            || self
                .let_up_at
                .is_some_and(|at| now.saturating_duration_since(at) < LEFT_DROPPED_WITHIN)
    }
}

/// The two reports a mouse button can go in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MouseReport {
    Relative,
    Absolute,
}

/// The left presses since the device opened, by the report they went in, how many presses and releases
/// waited for a relative move to show, and how many moves waited behind a press or were dropped there.
/// Counted, never said one by one: a line of a click in the absolute report would tell that a typing key
/// was down.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct LeftPresses {
    relative: u64,
    absolute: u64,
    waited: u64,
    moves_waited: u64,
    moves_dropped: u64,
}

impl LeftPresses {
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    fn say(self, why: &'static str) {
        tracing::debug!(
            why,
            relative = self.relative,
            absolute = self.absolute,
            waited = self.waited,
            moves_waited = self.moves_waited,
            moves_dropped = self.moves_dropped,
            "left button: presses by the mouse report they went in, since the device opened"
        );
    }
}

struct State<D> {
    driver: D,
    /// Told of every motion report.
    motion: Motion,
    held: Held,
    modifiers: DeviceModifiers,
    mouse: MouseKernel,
    /// The buttons the device may have down by its relative and its absolute reports alone
    /// ([`MouseReport`]): `mouse` forgets those of a device that stopped answering.
    on_device: [u8; 2],
    /// When a report the driver took last let each button up.
    let_up_at: [Option<Instant>; 3],
    rel: RelCarry,
    failed: bool,
    typing: TypingKeys,
    /// This Windows drops the left button after typing keys ([`drops_left_after_typing`]).
    left_dropped_after_typing: bool,
    /// The last left press went in the absolute report, chosen then: while `mouse` holds the button,
    /// that report has it.
    left_on_absolute: bool,
    /// Which mouse reports ([`MouseReport`]) have gone since the device opened, so that their buttons are
    /// known ([`Self::open_mouse`]).
    opened: [bool; 2],
    /// When a left press last went in the absolute report, refused or not: a relative move right behind
    /// it could overtake it.
    absolute_pressed_at: Option<Instant>,
    lefts: LeftPresses,
}

/// What one HID wheel message did, for the per-second line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct WheelOut {
    /// Whole notches written (Wheel and AC Pan together).
    notches: u32,
    /// It went the other way than the unfinished notch before it, which was dropped.
    reversed: bool,
}

/// Every keyboard report passes these, a key's or a typed one's: six non-modifier keys at most (the
/// descriptor's rollover), and no sequence Windows keeps for itself — the complete candidate state is
/// checked, so pressing a modifier last does not slip past.
fn check_keyboard(modifiers: u8, keys: &BTreeSet<u8>) -> Result<()> {
    ensure!(
        keys.len() <= 6,
        "FakerInput keyboard supports six simultaneous non-modifier keys"
    );
    ensure!(
        !((keys.contains(&0x4c) || keys.contains(&0x63))
            && modifiers & 0x11 != 0
            && modifiers & 0x44 != 0),
        "Ctrl+Alt+Delete is not supported by remote input"
    );
    ensure!(
        !(keys.contains(&0x0f) && modifiers & 0x88 != 0),
        "locking Windows is not supported by remote HID input"
    );
    Ok(())
}

/// The protocol button id (0 = left, 1 = middle, 2 = right) as its HID button bit, or `None` for an
/// unsupported id. Kept in one place so the ledger check and the report use the same mapping.
fn button_bit(button: u8) -> Option<u8> {
    match button {
        0 => Some(1),
        1 => Some(4),
        2 => Some(2),
        _ => None,
    }
}

/// An HID button bit as the protocol's button id: [`button_bit`] backwards.
fn bit_button(bit: u8) -> Option<u8> {
    match bit {
        1 => Some(0),
        4 => Some(1),
        2 => Some(2),
        _ => None,
    }
}

impl<D: Driver> State<D> {
    fn new(driver: D) -> Self {
        Self {
            driver,
            motion: Motion::default(),
            held: Held::default(),
            modifiers: DeviceModifiers::default(),
            mouse: MouseKernel::default(),
            on_device: [0; 2],
            let_up_at: [None; 3],
            rel: RelCarry::default(),
            failed: false,
            typing: TypingKeys::default(),
            left_dropped_after_typing: false,
            left_on_absolute: false,
            opened: [false; 2],
            absolute_pressed_at: None,
            lefts: LeftPresses::default(),
        }
    }

    fn write(&mut self, report: &Report) -> Result<()> {
        if matches!(report[2], 3 | 4) {
            self.open_mouse()?;
        }
        if !is_motion(report) {
            let sent = Self::write_driver(&mut self.driver, &mut self.failed, report);
            if report[2] == 1 {
                let now = self.driver.now();
                self.modifiers.reported(report[3], sent.is_ok(), now);
                self.typing.reported(&report[5..11], sent.is_ok(), now);
            }
            return sent;
        }
        let Self {
            driver,
            failed,
            motion,
            ..
        } = self;
        motion.around(
            HID_SETTLES,
            driver,
            |driver| driver.now(),
            |driver| Self::write_driver(driver, failed, report),
        )
    }

    fn write_driver(driver: &mut D, failed: &mut bool, report: &Report) -> Result<()> {
        if let Err(error) = driver.write(report) {
            *failed = true;
            if let Some(suppressed) = WRITE_WARN.should_warn() {
                tracing::warn!(%error, report_id = report[2], suppressed, "FakerInput report failed; neutral cleanup required before more input");
            }
            return Err(error);
        }
        Ok(())
    }

    /// Is this key/button currently held on the HID path? Routes a release to the same path that
    /// pressed it.
    fn holds_key(&self, key: Key) -> bool {
        match key {
            Key::Usage(usage) => self.held.keys.contains(&usage),
            Key::Modifier(bit) => self.held.modifiers & bit != 0,
            Key::Media(bit) => self.held.media & bit != 0,
        }
    }

    fn holds_button(&self, button: u8) -> bool {
        self.mouse.holds(button)
    }

    /// Would pressing `usage` exceed the HID keyboard's six-key rollover? A repeat of a key already
    /// held never overflows; the caller sends an overflowing key through SendInput instead of losing
    /// it.
    fn usage_overflows(&self, usage: u8) -> bool {
        !self.held.keys.contains(&usage) && self.held.keys.len() >= 6
    }

    fn release(&mut self) -> Result<()> {
        let keyboard_held =
            self.held.dirty_keyboard || self.held.modifiers != 0 || !self.held.keys.is_empty();
        let mouse_held = self.held.dirty_mouse || self.held.dirty_absolute;
        if keyboard_held || self.held.dirty_media || mouse_held {
            // not-a-key-name: a count of held keys
            tracing::debug!(
                keys = self.held.keys.len(),
                modifiers = self.held.modifiers,
                buttons = self.mouse.buttons(),
                media = self.held.media,
                "releasing held FakerInput state"
            );
        }
        self.rel = RelCarry::default();
        // The unfinished notch belongs to the gesture that just ended; the wheel holds nothing, so
        // there is no report to send for it (the drop is said at trace, not counted: no route
        // dropped it).
        self.drop_wheel_carry("release");
        let mut last_error = None;
        if keyboard_held {
            match self.write(&keyboard(0, &BTreeSet::new())) {
                Ok(()) => {
                    self.held.keys.clear();
                    self.held.modifiers = 0;
                    self.held.dirty_keyboard = false;
                }
                Err(error) => last_error = Some(error),
            }
        }
        if self.held.dirty_media {
            match self.write(&wrap(&[2, 0, 0, 0])) {
                Ok(()) => {
                    self.held.media = 0;
                    self.held.dirty_media = false;
                }
                Err(error) => last_error = Some(error),
            }
        }
        for (by, dirty) in [
            (MouseReport::Relative, self.held.dirty_mouse),
            (MouseReport::Absolute, self.held.dirty_absolute),
        ] {
            if dirty {
                if let Err(error) = self.set_buttons(by, 0) {
                    last_error = Some(error);
                }
            }
        }
        if let Some(error) = last_error {
            return Err(error);
        }
        if self.failed {
            tracing::debug!("FakerInput neutral cleanup recovered; accepting new input");
        }
        self.failed = false;
        Ok(())
    }

    fn key(&mut self, key: Key, down: bool) -> Result<()> {
        match key {
            Key::Media(bit) => {
                if down {
                    self.held.media |= bit;
                } else {
                    self.held.media &= !bit;
                }
                self.held.dirty_media = true;
                self.write(&wrap(&[2, self.held.media, 0, 0]))?;
                self.held.dirty_media = self.held.media != 0;
            }
            _ => {
                let mut keys = self.held.keys.clone();
                let mut modifiers = self.held.modifiers;
                match key {
                    Key::Usage(usage) => {
                        if down {
                            keys.insert(usage);
                        } else {
                            keys.remove(&usage);
                        }
                    }
                    Key::Modifier(bit) => {
                        if down {
                            modifiers |= bit;
                        } else {
                            modifiers &= !bit;
                        }
                    }
                    Key::Media(_) => unreachable!(),
                }
                check_keyboard(modifiers, &keys)?;
                self.held.dirty_keyboard = true;
                self.write(&keyboard(modifiers, &keys))?;
                self.held.keys = keys;
                self.held.modifiers = modifiers;
                self.held.dirty_keyboard = !self.held.keys.is_empty() || modifiers != 0;
            }
        }
        Ok(())
    }

    /// A keyboard report for typing game text ([`typing`]): what the device holds until the next
    /// report — the panel's held keys and modifiers plus a typed key or typing modifiers — while the
    /// ledger (`held.keys`, `held.modifiers`) stays the panel's, which the typing restores at the
    /// end. The same checks as [`Self::key`], and the same uncertainty rule: until the report is
    /// known to have gone out, the keyboard counts as holding something.
    fn typing_report(&mut self, modifiers: u8, keys: &BTreeSet<u8>) -> Result<()> {
        check_keyboard(modifiers, keys)?;
        self.held.dirty_keyboard = true;
        self.write(&keyboard(modifiers, keys))?;
        self.held.dirty_keyboard = !keys.is_empty() || modifiers != 0;
        Ok(())
    }

    /// Before the first mouse report of an open device, where the left may go in the absolute report: one
    /// neutral report of each kind. An earlier run may have left its left down in either, and only that one
    /// lets it up. Refused, nothing goes behind it, and the recovery asks the device again.
    fn open_mouse(&mut self) -> Result<()> {
        if !self.opening_owed() {
            return Ok(());
        }
        for by in [MouseReport::Relative, MouseReport::Absolute] {
            if !self.opened[by as usize] {
                self.set_buttons(by, 0)?;
            }
        }
        Ok(())
    }

    fn opening_owed(&self) -> bool {
        self.left_dropped_after_typing && self.opened != [true; 2]
    }

    fn button(&mut self, button: u8, down: bool) -> Result<()> {
        let Some(buttons) = self.mouse.button_mask(button, down) else {
            bail!("unsupported mouse button {button}");
        };
        self.open_mouse()?;
        let changed = buttons != self.mouse.buttons();
        let left = button_bit(button) == Some(LEFT);
        let fresh_left = left && down && changed;
        if fresh_left {
            self.left_on_absolute = self.left_would_be_dropped();
        }
        let written = if left && self.left_on_absolute {
            self.set_buttons(MouseReport::Absolute, buttons & LEFT)
        } else {
            self.set_buttons(MouseReport::Relative, buttons & !self.on_absolute())
        };
        if fresh_left && self.left_on_absolute {
            self.absolute_pressed_at = Some(self.driver.now());
        }
        if let Err(error) = written {
            if down {
                // It may be down all the same: held, until the neutral report lets it up.
                self.mouse.confirm_buttons(buttons);
            }
            return Err(error);
        }
        if fresh_left {
            let count = if self.left_on_absolute {
                &mut self.lefts.absolute
            } else {
                &mut self.lefts.relative
            };
            *count += 1;
        }
        super::note_button(button, down, changed, "fakerinput");
        Ok(())
    }

    /// Whether a left press now would be dropped in the relative report ([`drops_left_after_typing`]).
    fn left_would_be_dropped(&self) -> bool {
        self.left_dropped_after_typing && self.typing.lately(self.driver.now())
    }

    /// The buttons held in the absolute report, and those in the relative one: each has its own and
    /// never the other's.
    fn on_absolute(&self) -> u8 {
        if self.left_on_absolute {
            self.mouse.buttons() & LEFT
        } else {
            0
        }
    }

    fn on_relative(&self) -> u8 {
        self.mouse.buttons() & !self.on_absolute()
    }

    /// `buttons` are what the report `by` holds from now on; what the other holds stays.
    fn set_buttons(&mut self, by: MouseReport, buttons: u8) -> Result<()> {
        let (report, others, dirty) = match by {
            MouseReport::Relative => (
                mouse(buttons, 0, 0, 0, 0),
                self.on_absolute(),
                &mut self.held.dirty_mouse,
            ),
            MouseReport::Absolute => (
                absolute_mouse(buttons, NOWHERE, NOWHERE),
                self.on_relative(),
                &mut self.held.dirty_absolute,
            ),
        };
        *dirty = true;
        let on_device = &mut self.on_device[by as usize];
        let before = *on_device;
        *on_device |= buttons;
        self.mouse.write_buttons(others | buttons, |_| {
            Self::write_driver(&mut self.driver, &mut self.failed, &report)
        })?;
        *dirty = buttons != 0;
        *on_device = buttons;
        self.opened[by as usize] = true;
        let now = self.driver.now();
        for (b, at) in (0..).zip(&mut self.let_up_at) {
            if button_bit(b).is_some_and(|bit| before & !buttons & bit != 0) {
                *at = Some(now);
            }
        }
        Ok(())
    }

    /// Whether the driver let button `b` up so lately that Windows may still show it down.
    fn just_let_up(&self, b: u8, now: Instant) -> bool {
        let at = self.let_up_at.get(usize::from(b)).copied().flatten();
        at.is_some_and(|at| now.saturating_duration_since(at) < HID_SETTLES)
    }

    fn movement(&mut self, x: i32, y: i32) -> Result<()> {
        for (dx, dy) in split_axes(x, y, 32767) {
            // A failed move never gets replayed: the driver may already have delivered it.
            self.write(&mouse(self.on_relative(), dx as i16, dy as i16, 0, 0))?;
        }
        Ok(())
    }

    /// One game-wheel message as whole HID notches, pixels read at [`HID_PIXELS_PER_NOTCH`] (see
    /// [`Self::wheel_scaled`]).
    fn wheel(&mut self, dx: f64, dy: f64, mode: WheelMode) -> Result<WheelOut> {
        self.wheel_scaled(dx, dy, mode, HID_PIXELS_PER_NOTCH)
    }

    /// One wheel message as whole HID notches: the unit read as on the SendInput path ([`super::wheel::notches`],
    /// pixels at `pixels_per_notch` — the game wheel's knob, or SendInput's own scale for a wheel not
    /// marked `game`), the fraction carried to the next message, a big turn split into reports of at
    /// most ±127. Signs as on the SendInput path: the viewer's `dy` > 0 scrolls down, which is HID
    /// Wheel < 0; `dx` > 0 scrolls right, HID AC Pan > 0.
    fn wheel_scaled(
        &mut self,
        dx: f64,
        dy: f64,
        mode: WheelMode,
        pixels_per_notch: f64,
    ) -> Result<WheelOut> {
        let step = self.mouse.wheel_step(dx, dy, mode, pixels_per_notch)?;
        self.wheel_reports(step.wheel, step.pan)?;
        Ok(WheelOut {
            notches: step
                .wheel
                .unsigned_abs()
                .saturating_add(step.pan.unsigned_abs()),
            reversed: step.reversed,
        })
    }

    /// Whole notches as reports of at most ±127 each (the descriptor's range).
    fn wheel_reports(&mut self, wheel: i32, pan: i32) -> Result<()> {
        for (w, p) in split_axes(wheel, pan, 127) {
            tracing::trace!(wheel = w, pan = p, "HID wheel report");
            // Held buttons ride along — a zero there would release them. A failed report is not
            // replayed: the driver may already have delivered it.
            self.write(&mouse(self.on_relative(), 0, 0, w as i8, p as i8))?;
        }
        Ok(())
    }

    /// Forget the HID wheel's unfinished notch (a release, a change of the wheel's route, a pause of
    /// the stepped wheel). Whether there was one to forget.
    fn drop_wheel_carry(&mut self, why: &'static str) -> bool {
        self.mouse.drop_wheel_carry(why)
    }

    fn relative(&mut self, dx: f64, dy: f64, width: i32, height: i32) -> Result<()> {
        ensure!(
            dx.is_finite() && dy.is_finite(),
            "non-finite relative mouse delta"
        );
        ensure!(width > 0 && height > 0, "primary screen size unavailable");
        let (x, y) = self.rel.step(dx, dy, width, height);
        self.movement(x, y)
    }

    /// Put the cursor on a pixel with the absolute report (the cursor-sync planner's point mode).
    /// It holds nothing but a left that is on it already, so there is nothing more to release; a failed
    /// write marks the device for neutral cleanup like any other.
    fn absolute(&mut self, px: i32, py: i32, width: i32, height: i32) -> Result<()> {
        ensure!(width > 0 && height > 0, "primary screen size unavailable");
        let (x, y) = absolute_wire(px, py, width, height);
        tracing::trace!(px, py, x, y, "HID absolute report");
        self.write(&absolute_mouse(self.on_absolute(), x, y))
    }

    /// The viewer's `m` on HID: the same absolute report as [`Self::absolute`]. It holds nothing
    /// either, but a failed one leaves the mouse dirty, so the recovery before the next input writes
    /// the relative report's neutral report — which moves nothing and, with no button held, changes
    /// nothing — and a device that takes neither is found unusable (the rest of the session on
    /// SendInput) instead of failing every `m` of the tablet mode, whose only way of moving the
    /// cursor it is. The failed position is not replayed: the next `m` replaces it.
    fn position(&mut self, px: i32, py: i32, width: i32, height: i32) -> Result<()> {
        ensure!(width > 0 && height > 0, "primary screen size unavailable");
        // First: its neutral would take the mark below away.
        self.open_mouse()?;
        self.held.dirty_mouse = true;
        self.absolute(px, py, width, height)?;
        self.held.dirty_mouse = self.on_relative() != 0;
        Ok(())
    }
}

/// A physical DOM code maps straight to USB HID usage, independent of the Windows layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Key {
    Usage(u8),
    Modifier(u8),
    Media(u8),
}

/// Caps Lock, whose press typing has to know about (see `typing::Memory::caps_pressed`).
const CAPS_LOCK: Key = Key::Usage(0x39);

/// Whether either path has a key for `code`: the driver's ([`key`]) or `SendInput`'s
/// ([`super::code_to_vk`]). A code neither maps goes nowhere: [`SessionInputBackend`] stops its
/// message before the guard.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn maps_key(code: &str) -> bool {
    key(code).is_some() || super::code_to_vk(code).is_some()
}

fn key(code: &str) -> Option<Key> {
    if let Some(letter) = code.strip_prefix("Key").filter(|s| s.len() == 1) {
        let c = letter.as_bytes()[0];
        if c.is_ascii_uppercase() {
            return Some(Key::Usage(c - b'A' + 4));
        }
    }
    if let Some(digit) = code.strip_prefix("Digit").filter(|s| s.len() == 1) {
        let c = digit.as_bytes()[0];
        if c.is_ascii_digit() {
            return Some(Key::Usage(if c == b'0' { 0x27 } else { c - b'1' + 0x1e }));
        }
    }
    if let Some(n) = function_key(code) {
        if n <= 12 {
            return Some(Key::Usage(0x3a + n - 1));
        }
        // F13..24 are outside upstream's keyboard descriptor Usage Maximum (0x65).
    }
    if let Some(digit) = code.strip_prefix("Numpad").filter(|s| s.len() == 1) {
        let c = digit.as_bytes()[0];
        if c.is_ascii_digit() {
            return Some(Key::Usage(if c == b'0' { 0x62 } else { c - b'1' + 0x59 }));
        }
    }
    let usage = match code {
        "ControlLeft" => return Some(Key::Modifier(1)),
        "ShiftLeft" => return Some(Key::Modifier(2)),
        "AltLeft" => return Some(Key::Modifier(4)),
        "MetaLeft" | "OSLeft" => return Some(Key::Modifier(8)),
        "ControlRight" => return Some(Key::Modifier(16)),
        "ShiftRight" => return Some(Key::Modifier(32)),
        "AltRight" => return Some(Key::Modifier(64)),
        "MetaRight" | "OSRight" => return Some(Key::Modifier(128)),
        "MediaTrackNext" => return Some(Key::Media(1)),
        "MediaTrackPrevious" => return Some(Key::Media(2)),
        "MediaStop" => return Some(Key::Media(4)),
        "MediaPlayPause" => return Some(Key::Media(8)),
        "AudioVolumeMute" => return Some(Key::Media(16)),
        "AudioVolumeDown" => return Some(Key::Media(32)),
        "AudioVolumeUp" => return Some(Key::Media(64)),
        "Enter" => 0x28,
        "Escape" => 0x29,
        "Backspace" => 0x2a,
        "Tab" => 0x2b,
        "Space" => 0x2c,
        "Minus" => 0x2d,
        "Equal" => 0x2e,
        "BracketLeft" => 0x2f,
        "BracketRight" => 0x30,
        "Backslash" => 0x31,
        "Semicolon" => 0x33,
        "Quote" => 0x34,
        "Backquote" => 0x35,
        "Comma" => 0x36,
        "Period" => 0x37,
        "Slash" => 0x38,
        "CapsLock" => 0x39,
        "PrintScreen" => 0x46,
        "ScrollLock" => 0x47,
        "Pause" => 0x48,
        "Insert" => 0x49,
        "Home" => 0x4a,
        "PageUp" => 0x4b,
        "Delete" => 0x4c,
        "End" => 0x4d,
        "PageDown" => 0x4e,
        "ArrowRight" => 0x4f,
        "ArrowLeft" => 0x50,
        "ArrowDown" => 0x51,
        "ArrowUp" => 0x52,
        "NumLock" => 0x53,
        "NumpadDivide" => 0x54,
        "NumpadMultiply" => 0x55,
        "NumpadSubtract" => 0x56,
        "NumpadAdd" => 0x57,
        "NumpadEnter" => 0x58,
        "NumpadDecimal" => 0x63,
        "IntlBackslash" => 0x64,
        "ContextMenu" => 0x65,
        _ => return None,
    };
    Some(Key::Usage(usage))
}

/// How long a target decision is reused before it is re-evaluated.
///
/// Short on purpose: a held HID key auto-repeats into whatever has the input after 250–500 ms, so a
/// switch to a surface we must not drive (the secure desktop, the lock screen) has to be noticed
/// well inside that. Between re-evaluations the cached decision spares a few system calls on every
/// mouse move.
const TARGET_CACHE_TTL: Duration = Duration::from_millis(100);

/// Which path a wheel message or an `m` took.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Via {
    Hid,
    SendInput,
}

impl Via {
    fn name(self) -> &'static str {
        match self {
            Self::Hid => "hid",
            Self::SendInput => "sendinput",
        }
    }
}

/// What one message's path and reason are to the one before, as [`PathLog::note`] saw it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Change {
    Same,
    /// The same path for another reason (the game wheel, then a wheel for an elevated window).
    Reason,
    Path,
}

/// At most one path line at `debug` per this long, per kind of input.
const PATH_LOG_EVERY: Duration = Duration::from_secs(2);

/// Says which path one kind of input takes and why — the wheel (`"wheel"`), the absolute position
/// (`"position (m)"`): on the first one after the device opens, then on every change of path or
/// reason — the viewer entering or leaving game mode, game-only mode, an elevated window taking
/// the front, the target changing, the device breaking. At `debug` as `<what> path` (with the
/// foreground window's exe when that is the reason), but at most one line per [`PATH_LOG_EVERY`]; a
/// change inside that window goes to `trace` and is counted into the next `debug` line, so a viewer
/// alternating game and desktop wheels, or a target flickering, cannot flood the log.
#[derive(Debug)]
struct PathLog {
    what: &'static str,
    last: Option<(Via, &'static str)>,
    logged_at: Option<Instant>,
    quiet: u32,
}

impl PathLog {
    const fn new(what: &'static str) -> Self {
        Self {
            what,
            last: None,
            logged_at: None,
            quiet: 0,
        }
    }

    /// Record the path of one message, and what changed.
    fn note(&mut self, path: Via, reason: &'static str, now: Instant) -> Change {
        self.note_about(path, reason, None, now)
    }

    /// [`Self::note`], naming the foreground window's exe in the line when it is the reason (the
    /// wheel for an elevated window). A change of that window alone is not a change here: the
    /// planner says every change of the foreground window, with its exe and elevation.
    fn note_about(
        &mut self,
        path: Via,
        reason: &'static str,
        foreground: Option<&str>,
        now: Instant,
    ) -> Change {
        if self.last == Some((path, reason)) {
            return Change::Same;
        }
        let change = if self.last.map(|(p, _)| p) == Some(path) {
            Change::Reason
        } else {
            Change::Path
        };
        self.last = Some((path, reason));
        if self
            .logged_at
            .is_some_and(|t| now.saturating_duration_since(t) < PATH_LOG_EVERY)
        {
            self.quiet = self.quiet.saturating_add(1);
            tracing::trace!(
                path = path.name(),
                reason,
                foreground = foreground.unwrap_or("-"),
                "{} path changed",
                self.what
            );
            return change;
        }
        match foreground {
            Some(exe) => tracing::debug!(
                path = path.name(),
                reason,
                foreground = exe,
                changes_since_last_line = self.quiet,
                "{} path",
                self.what
            ),
            None => tracing::debug!(
                path = path.name(),
                reason,
                changes_since_last_line = self.quiet,
                "{} path",
                self.what
            ),
        }
        self.logged_at = Some(now);
        self.quiet = 0;
        change
    }
}

/// The game wheel on HID.
const GAME_WHEEL_HID: &str = "game-mode wheel: whole HID notches, fractions carried";

// Why a wheel the viewer did not mark `game` goes the way it goes (option C). Smooth SendInput
// wherever it reaches — as before; whole HID notches where it cannot.
const WHEEL_ORDINARY: &str = "wheel not marked game, an ordinary window: smooth SendInput";
const WHEEL_BOTH_ELEVATED: &str = "wheel not marked game, the foreground window runs elevated and \
                                   so does the agent: smooth SendInput reaches it";
const WHEEL_UNKNOWN: &str = "wheel not marked game, the foreground window's elevation cannot be \
                             read: smooth SendInput";
const WHEEL_ELEVATED: &str = "wheel not marked game, the foreground window runs elevated and the \
                              agent does not: SendInput cannot reach it (UIPI), so whole HID \
                              notches, fractions carried";
const WHEEL_GAME_ONLY: &str = "wheel not marked game, game-only mode: to the game in whole HID \
                               notches, fractions carried";
const WHEEL_STEPPED_BLOCKED: &str = "wheel not marked game, meant for HID (game-only mode or an \
                                     elevated window), but the HID target is blocked: SendInput";
const WHEEL_STEPPED_UNKNOWN: &str = "wheel not marked game, meant for HID (game-only mode or an \
                                     elevated window), but the HID target is unknown: SendInput";
const WHEEL_BROKEN: &str = "wheel not marked game, the device is unusable: smooth SendInput";
const WHEEL_ELEVATED_NO_DRIVER: &str = "wheel not marked game, the foreground window runs \
                                        elevated and the agent does not, but the driver is not \
                                        open: SendInput, which Windows drops there (UIPI)";

/// Where a wheel the viewer did not mark `game` goes.
#[derive(Clone, Debug, PartialEq, Eq)]
enum WheelRoute {
    /// Smooth SendInput, as before (the reason).
    Smooth(&'static str),
    /// Whole HID notches where the target allows (the reason, and the elevated foreground's exe).
    Stepped(&'static str, Option<String>),
}

/// Why an `m` goes through HID.
const POSITION_HID: &str =
    "target allowed: FakerInput's absolute report (report 4) onto the pixel's centre";

/// How long a mouse button going down or up right after an absolute move (an `m`, or a point move of
/// `r`) waits, at most, for its report to show in `GetCursorPos` before it goes out anyway. The
/// report and the buttons' report are two collections — to Windows two mice, read separately — so
/// a button written right after the report could reach Windows first and click where the cursor was
/// (a tap of the tablet mode is `m`, `d`, `u` back to back; the desktop viewer's press is `m`, `d`;
/// the desktop game mode's click is a point move, then `d`). the probe saw a report show 1.6–1.8 ms after
/// its write; this is several of those, and half a frame of the viewer's.
const ORDER_WAIT_MAX: Duration = HID_SETTLES;

/// Why an activation click does not go through the driver: the caller then clicks by `SendInput`.
const DEVICE_UNUSABLE: &str = "the device is unusable";

/// How long the window in front may take to go back from the connection's language, and how long the
/// next connection waits for the driver meanwhile.
#[cfg_attr(not(windows), allow(dead_code))]
const WAY_BACK_LIMIT: Duration = Duration::from_millis(800);
#[cfg(windows)]
const DRIVER_BACK_WITHIN: Duration = Duration::from_secs(1);

/// A window on its way back from the connection's language ([`HidRuntime::go_way_back`]).
#[cfg_attr(not(windows), allow(dead_code))]
struct GoingBack {
    way: follow::WayBack,
    started: Option<Instant>,
    /// The hotkey is being pressed.
    pressing: bool,
}

impl GoingBack {
    #[cfg_attr(not(windows), allow(dead_code))]
    fn new(way: follow::WayBack) -> Self {
        Self {
            way,
            started: None,
            pressing: false,
        }
    }
}

/// Why an activation click is not made: the session's viewer may not click there.
fn no_click(kept: Kept) -> String {
    match kept {
        Kept::FromOurs => "an AFKLink window is under it",
        Kept::OnGame => "another window than the game's is under it now",
    }
    .to_owned()
}
/// Tries of a neutral release: a queued HID read can transiently be unavailable, and what one refused
/// report leaves down stays down.
const RELEASE_TRIES: u32 = 3;
/// How often the waiting button looks again (the worker's wait rounds it up to the timer's 1 ms
/// while a session raises the resolution).
const ORDER_POLL: Duration = Duration::from_micros(500);
/// A cursor this close to the move's pixel counts as there: a reader that is not per-monitor DPI
/// aware sees scaled coordinates, rounded.
const ORDER_NEAR_PX: i32 = 1;

/// An absolute report (an `m`, a point move) written and not yet seen to have moved the cursor — or,
/// on a monitor other than the primary, the relative placement standing in for it (`place`): the
/// one record of a pending placement — its pixel, when it began, its steps — whose looks the
/// planner answers without keeping any of it (`CursorSync::place`).
#[derive(Clone, Copy, Debug)]
struct Unseen {
    px: i32,
    py: i32,
    at: Instant,
    /// A HID placement on another monitor: the steps written so far, the first one's included.
    place: Option<u32>,
}

/// What a button right after an absolute move (or a placement) does ([`HidRuntime::wait_for_position`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OrderWait {
    /// It goes now.
    Go,
    /// It waits at the head of the queue; the worker brings it back.
    Queued,
    /// A placement on another monitor did not bring the cursor onto its pixel within its bounds: a
    /// press does not go (it would click elsewhere); a release goes all the same.
    Refuse,
}

/// The input target's line ([`SessionInputBackend::note_target`]) can change at the move rate (two
/// sessions on different monitors take turns): said at most this often, with a count of the rest.
#[cfg(windows)]
const SAY_EVERY: Duration = Duration::from_secs(1);

/// The most steps of a HID placement on a monitor other than the primary, the first one included:
/// each one corrects what the last left (Windows' acceleration learned from it), and with the model
/// right two do (the first, and one for the rounding).
const PLACE_MAX_STEPS: u32 = 12;
/// The longest a button waits for a HID placement, from its first step: a step shows 1.6–1.8 ms
/// after its write (measured) and is looked at every 0.5 ms, so a dozen steps take about 30 ms;
/// a step Windows did not apply (the cursor at the desktop's edge) counts as shown after 40 ms.
/// Past it a press is a look only: the cursor seen on the pixel, it goes; not, it is refused.
const PLACE_MAX_WAIT: Duration = Duration::from_millis(80);
/// Why an `m` goes as relative HID steps.
const POSITION_HID_PLACED: &str = "target allowed, another monitor than the primary: relative \
                                   reports closed on the cursor (the absolute report reaches the \
                                   primary only)";

/// Where HID input may go on this desktop.
///
/// The owner controls their own PC, so a physical HID device behaves like a real keyboard and is
/// deliberately *not* gated by the foreground window's privilege: it reaches an administrator window
/// exactly as a physical keyboard would. What it must never drive is a surface Windows keeps for
/// itself — the UAC secure desktop and the lock screen (a non-Default desktop) — or another session.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Target {
    /// The Default desktop of the active console session: HID may drive it, administrator windows
    /// included.
    Allowed,
    /// A surface a physical device must not drive — the secure desktop, the lock screen (a
    /// non-Default desktop), or another session. The router releases held input once on entry (a
    /// held HID key must not stay down across the switch) and routes new input via SendInput.
    Blocked,
    /// The desktop could not be identified — only an internal query failure, which is essentially
    /// never seen. The router routes new input via SendInput but does not disturb held HID, since
    /// this is a transient blip rather than a known-bad surface.
    Unknown,
}

/// A [`Target`] with a short, static reason for the transition log.
pub(crate) struct TargetEval {
    pub(crate) target: Target,
    pub(crate) reason: &'static str,
}

/// The SendInput path as the router uses it. The agent's is [`SendInputInjector`], shared with the
/// selector so both backends keep one held-key ledger; tests record into a fake.
pub(crate) trait SendInputPath {
    fn inject(&self, event: &InputMessage) -> Result<()>;
    fn release_all(&self);
    fn holds_key(&self, code: &str) -> bool;
    fn holds_button(&self, b: u8) -> bool;
    /// Let button `b` up though this path does not hold it: the driver's, which refuses to.
    fn let_up(&self, b: u8);
    /// Whether this path holds any key or button.
    fn holds_any(&self) -> bool;
    /// A key went down through the driver: SendInput's emulated repeat stops, as it would for a
    /// physical keyboard's new key — unless it is a modifier that was already down.
    fn other_key_pressed(&self, modifier: bool, was_held: bool);
    /// The modifiers this path holds down, as HID modifier bits.
    fn held_modifiers(&self) -> u8;
    /// The scan codes of the typing keys and the keypad's digits this path holds down.
    fn held_scans(&self) -> Vec<u16>;
    /// One `r` on the HID path: what the cursor-sync planner — one for both paths, kept with the
    /// SendInput ledger — says to send. `hid_held`: a mouse button is held on HID (the planner adds
    /// this path's own).
    fn plan_rel(&self, event: RelEvent, hid_held: bool, now: Instant) -> Plan;
    /// The HID send a plan asked for failed: the planner expects nothing of it.
    fn rel_failed(&self, why: &'static str);
    /// A numbered move (`r.s`) waits in the queue behind other input: the planner holds the cursor
    /// report's `ack` below it until it is sent (and planned).
    fn rel_queued(&self, s: u32, now: Instant);
    /// Any input event: the planner looks at the foreground window (at most every 200 ms) and says
    /// when it changed — its exe, and whether it runs elevated.
    fn note_input(&self, now: Instant);
    /// One `m` on the HID path: the pixel `(x, y)` falls in and the screen it is on — the planner's,
    /// as for a point move, which keeps its books for it — or `None` when the screen size is
    /// unknown.
    fn plan_abs(&self, x: f64, y: f64, now: Instant) -> Option<Plan>;
    /// A HID placement's look onto pixel `target` of another monitor (`CursorSync::place`): there
    /// yet, a step still showing, or the next step when `step`.
    fn place(&self, target: (i32, i32), step: bool, now: Instant) -> Placement;
    /// A button transition waited `waited` for an absolute move (an `m`, a point move) to show (or
    /// gave up): the planner's per-second line counts it.
    fn order_waited(&self, waited: Duration, timed_out: bool, now: Instant);
    /// The foreground window's elevation, looked at afresh (`CursorSync::foreground_elevation`): a
    /// wheel not marked `game` is routed on it. `None` when it cannot be read.
    fn foreground_elevation(&self, now: Instant) -> Option<Elevation>;
    /// The router's HID wheel messages and the unfinished notches it dropped: the planner's
    /// per-second line counts them (this path counts its own wheels itself).
    fn wheel_tally(&self, tally: WheelTally, now: Instant);
    /// The mouse buttons the router holds on HID changed: `held` (HID bits) after `change` — a
    /// button's bit going down or up, and when — or after a neutral report (`None`). The planner's
    /// line for a change of the cursor's visibility says them.
    fn hid_buttons(&self, held: u8, change: Option<(u8, bool, Instant)>);
}

impl SendInputPath for SendInputInjector {
    fn inject(&self, event: &InputMessage) -> Result<()> {
        InputInjector::inject(self, event)
    }

    fn release_all(&self) {
        InputInjector::release_all(self)
    }

    fn holds_key(&self, code: &str) -> bool {
        SendInputInjector::holds_key(self, code)
    }

    fn holds_button(&self, b: u8) -> bool {
        SendInputInjector::holds_button(self, b)
    }

    fn let_up(&self, b: u8) {
        SendInputInjector::let_up(self, b);
    }

    fn holds_any(&self) -> bool {
        self.has_held()
    }

    fn other_key_pressed(&self, modifier: bool, was_held: bool) {
        SendInputInjector::other_key_pressed(self, modifier, was_held)
    }

    fn held_modifiers(&self) -> u8 {
        self.held_modifier_bits()
    }

    fn held_scans(&self) -> Vec<u16> {
        self.held_typing_scans()
    }

    fn plan_rel(&self, event: RelEvent, hid_held: bool, now: Instant) -> Plan {
        SendInputInjector::plan_rel(self, event, hid_held, RelPath::Hid, now)
    }

    fn rel_failed(&self, why: &'static str) {
        SendInputInjector::rel_failed(self, why)
    }

    fn rel_queued(&self, s: u32, now: Instant) {
        SendInputInjector::rel_queued(self, s, now)
    }

    fn note_input(&self, now: Instant) {
        SendInputInjector::note_input(self, now)
    }

    fn plan_abs(&self, x: f64, y: f64, now: Instant) -> Option<Plan> {
        SendInputInjector::plan_abs(self, x, y, RelPath::Hid, now)
    }

    fn place(&self, target: (i32, i32), step: bool, now: Instant) -> Placement {
        SendInputInjector::place(self, target, step, now)
    }

    fn order_waited(&self, waited: Duration, timed_out: bool, now: Instant) {
        SendInputInjector::order_waited(self, waited, timed_out, now)
    }

    fn foreground_elevation(&self, now: Instant) -> Option<Elevation> {
        SendInputInjector::foreground_elevation(self, now)
    }

    fn wheel_tally(&self, tally: WheelTally, now: Instant) {
        self.count_wheel(tally, now)
    }

    fn hid_buttons(&self, held: u8, change: Option<(u8, bool, Instant)>) {
        SendInputInjector::hid_buttons(self, held, change)
    }
}

/// Everything around the device the router touches. The agent's is `System` (the real desktop,
/// `SendInput` and keyboard layouts); tests use a fake world.
pub(crate) trait Host: Send {
    /// Where HID input may go right now.
    fn evaluate_target(&mut self) -> TargetEval;
    /// The primary screen in pixels: relative motion is scaled to it.
    fn screen_size(&mut self) -> (i32, i32);
    /// Where the cursor is (`GetCursorPos`: the virtual screen, whose origin is the primary
    /// monitor's top-left corner), or why it cannot be read (another desktop has the input). The
    /// ordering wait after an absolute move asks.
    fn cursor_pos(&mut self) -> Result<(i32, i32), String>;
    /// The foreground window (`GetForegroundWindow`; 0 for none). In game-only mode the worker asks
    /// before everything it sends unattended.
    fn foreground(&mut self) -> usize;
    /// The monotonic clock: an activation click's wait for the cursor (the tests' is virtual).
    fn now(&mut self) -> Instant;
    fn sendinput(&self) -> &dyn SendInputPath;
    /// Whose windows are where, for the last look before input goes.
    fn desk(&mut self) -> &mut dyn Desk;
    fn keyboard(&mut self) -> &mut dyn Keyboard;
    /// Wait, on the calling thread. Only a queue sent at once without its worker does (once, for a
    /// modifier change to settle); tests move their virtual clock instead.
    fn pause(&mut self, duration: Duration);
    /// The cursor now (`GetCursorInfo`): whether a game hid it. The button watch looks after every
    /// mouse button change in game-only mode.
    fn cursor_look(&mut self) -> Result<CursorLook, String>;
    /// What Windows says of the mouse around a button change, for the button watch's line: the three
    /// buttons' async key state, and with `detail` who has the mouse — the game's (`game`, its window)
    /// thread's capture, the window under the cursor, the foreground window.
    fn button_probe(&mut self, game: usize, detail: bool) -> ButtonProbe;
}

/// A key or a mouse button held on HID, for its minimum hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Press {
    Key(Key),
    Button(u8),
}

/// How long the worker sends a burst under the router's lock before it lets others in…
const STEP_MOST: Duration = Duration::from_millis(5);
/// …and for how long the lock is free then.
#[cfg(any(windows, test))]
const STEP_PAUSE: Duration = Duration::from_millis(1);

/// One open FakerInput device plus the routing state for one session batch.
///
/// Serialized HID writes and held state (`state`), the short-lived foreground decision
/// (`target_cache`/`last_target`), a `broken` latch that sends the rest of the session through
/// SendInput once the device stops accepting writes, and the game text being typed with the input
/// waiting behind it (`typist`). Time comes in as an argument, so tests run it on a virtual clock.
struct HidRuntime<D, H> {
    state: State<D>,
    host: H,
    /// The last foreground decision and when it was taken (valid for [`TARGET_CACHE_TTL`]).
    target_cache: Option<(Target, Instant)>,
    /// The last decision actually acted on, for one-shot transition logging and cleanup.
    last_target: Option<Target>,
    /// The device failed mid-session and could not be recovered; route through SendInput.
    broken: bool,
    /// Which way the wheel went last, for its transition log.
    wheel_path: PathLog,
    /// When the last wheel not marked `game` went as HID notches: after a pause
    /// ([`STEPPED_CARRY_PAUSE`]) its unfinished notch is forgotten.
    stepped_wheel_at: Option<Instant>,
    /// Which way `m` went last, for its transition log.
    position_path: PathLog,
    /// The last absolute report (an `m`, a point move), until the cursor is seen there: a button
    /// going down or up right after it waits for it (see `wait_for_position`).
    unseen: Option<Unseen>,
    /// When the last exact move in relative reports went, unless the camera's came after it: a left
    /// button in the absolute report waits it out (see `wait_for_relative`).
    relative_at: Option<Instant>,
    /// The screen the viewer's picture is: the primary (`None`), or the session's active monitor
    /// when it is another one, set with every event ([`FakerInputInjector::inject_confined`]). The
    /// camera's counts are its size; `m` and point moves onto it go as relative placements.
    monitor: Option<Space>,
    /// When the button waiting for it first waited (for the per-second line's longest wait).
    order_wait_since: Option<Instant>,
    /// The cursor was unreadable for that check once already (said at `debug` once).
    order_blind_said: bool,
    /// Game text being typed, and the input queued behind it.
    typist: Typist,
    /// When each key (`k`) and mouse button (`d`) still held on HID went down: a release sooner
    /// than [`typing::TAP_MIN_HOLD`] after it waits (see `release_held`).
    pressed_at: BTreeMap<Press, PressHold>,
    /// Releases deferred and said so far, for their trace line.
    tap_deferrals: u64,
    /// Off only while the queue is sent at once (`flush_unpaced`): nothing may wait then.
    defer_taps: bool,
    /// A worker thread works the queue (the agent's glue; the tests step by hand).
    #[cfg_attr(not(windows), allow(dead_code))]
    worker_running: bool,
    /// Where the worker may send what is queued — game text, and the input waiting behind it. In
    /// game-only mode only while the game's window is the foreground window; otherwise the queue is
    /// dropped and everything held released, as for a desktop HID may not drive. Set with every
    /// event ([`FakerInputInjector::inject_confined`]).
    queue_gate: QueueGate,
    /// Game-only mode: did the game take each mouse button change ([`button_watch`])? Polled by the
    /// worker, which runs while it watches anything.
    watch: ButtonWatch,
    /// Game-only mode: the window of the last event's scope, which is the scope now.
    game: Option<GameInputWindow>,
    /// Where the last press of each button (`d`'s id) might land: a re-send of it asks the same.
    pressed_by: BTreeMap<u8, Own>,
    /// The per-press lines any viewer can repeat (a seventh key, a key outside the descriptor,
    /// each sent through SendInput): a flood of presses is not a line each (KB-6).
    lines: crate::line_gate::LineGate,
}

/// Where the typing worker may send what is queued.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum QueueGate {
    /// Game-only mode is off: wherever the desktop allows, as before.
    #[default]
    Desktop,
    /// Game-only mode: only while this window — the game's — has the front.
    Game(usize),
    /// Game-only mode, and the game's window is not shown: nowhere.
    Closed,
}

impl std::fmt::Display for QueueGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Desktop => write!(f, "the desktop"),
            Self::Game(window) => {
                write!(f, "the game's window {window:#x}, while it has the front")
            }
            Self::Closed => write!(f, "nowhere (the game's window is not shown)"),
        }
    }
}

/// FakerInput rejections/failures, throttled like [`WRITE_WARN`].
static REJECT_WARN: WarnThrottle = WarnThrottle::new();

/// Placements on another monitor that did not converge, throttled like [`WRITE_WARN`].
static PLACE_WARN: WarnThrottle = WarnThrottle::new();

fn note_rejected(error: &anyhow::Error) {
    if let Some(suppressed) = REJECT_WARN.should_warn() {
        tracing::warn!(%error, suppressed, "FakerInput rejected or failed input");
    }
}

impl<D: Driver, H: Host> HidRuntime<D, H> {
    fn new(state: State<D>, host: H) -> Self {
        Self {
            state,
            host,
            target_cache: None,
            last_target: None,
            broken: false,
            wheel_path: PathLog::new("wheel"),
            stepped_wheel_at: None,
            position_path: PathLog::new("position (m)"),
            unseen: None,
            relative_at: None,
            monitor: None,
            order_wait_since: None,
            order_blind_said: false,
            typist: Typist::default(),
            pressed_at: BTreeMap::new(),
            tap_deferrals: 0,
            defer_taps: true,
            worker_running: false,
            queue_gate: QueueGate::Desktop,
            watch: ButtonWatch::default(),
            game: None,
            pressed_by: BTreeMap::new(),
            lines: crate::line_gate::LineGate::new(),
        }
    }

    /// The screen the viewer's picture is, from the event's scope. A change forgets the absolute
    /// move or placement a button would wait for: it was made for the other screen. A session's own
    /// change of place or of game-only mode released everything held and dropped the queue first;
    /// the change is said where the scope is (the input target's `info` line).
    fn set_monitor(&mut self, monitor: Option<Space>) {
        if self.monitor != monitor {
            self.monitor = monitor;
            self.forget_order_wait();
        }
    }

    /// Where the next event may land; set with every event.
    fn kept_by(&mut self, own: Own) {
        self.game = own.game;
        self.typist.own = own;
    }

    /// Whether `event`, about to go, may land where it would now. A press or a wheel that may not is
    /// dropped alone, and the moves behind it go on: that is how the pointer leaves. A key or text
    /// that may not found a window of AFKLink's in front (or under Mouse Keys' pointer): the rest
    /// of the queue was meant for the window before it, so everything is dropped and released. What
    /// waited while game-only mode came to another window (or took this one for a launcher's) is judged
    /// by the scope now too; a change that gives another window the front has dropped it already.
    fn may_land(&mut self, event: &InputMessage) -> bool {
        let own = &self.typist.own;
        let mut word = may_land(own, event, self.host.desk(), None);
        if word.is_ok() && self.game.is_some() && self.game != own.game {
            let now = Own {
                game: self.game,
                ..own.clone()
            };
            word = may_land(&now, event, self.host.desk(), None);
        }
        let Err(kept) = word else {
            return true;
        };
        if !positional(event) {
            self.drop_and_release(match kept {
                Kept::FromOurs => "a key or text kept from an AFKLink window",
                Kept::OnGame => "a key under Mouse Keys kept on the game's window",
            });
        }
        false
    }

    /// The scope's window as the focus watch finds it between the viewer's events: what waits is
    /// judged by it too.
    fn scope_now(&mut self, window: GameInputWindow) {
        self.game = Some(window);
    }

    /// Where the worker may send what is queued (game-only mode). Said when it changes.
    fn confine_to(&mut self, gate: QueueGate) {
        if self.queue_gate == gate {
            return;
        }
        tracing::debug!(
            from = %self.queue_gate,
            to = %gate,
            "queued input (game text and what waits behind it) goes to"
        );
        self.queue_gate = gate;
    }

    /// Outside game-only mode, always; in it, whether the game's window is the foreground window
    /// now — looked at afresh.
    fn game_in_front(&mut self) -> bool {
        match self.queue_gate {
            QueueGate::Desktop => true,
            QueueGate::Game(game) => self.host.foreground() == game,
            QueueGate::Closed => false,
        }
    }

    /// Log the wheel's path on a change. Any change of its route — the path, or the reason (the game
    /// wheel, game-only mode, an elevated window, back to smooth) — drops the unfinished HID notch:
    /// it was made for the old route, maybe for another window. Whether one was dropped.
    fn note_wheel_path(
        &mut self,
        path: Via,
        reason: &'static str,
        foreground: Option<&str>,
        now: Instant,
    ) -> bool {
        match self.wheel_path.note_about(path, reason, foreground, now) {
            Change::Same => false,
            Change::Reason | Change::Path => {
                self.state.drop_wheel_carry("the wheel's route changed")
            }
        }
    }

    /// Log `m`'s path on a change. Leaving HID forgets the absolute move a button would wait for: the
    /// buttons that follow go by SendInput, or on a desktop HID may not drive.
    fn note_position_path(&mut self, path: Via, reason: &'static str, now: Instant) {
        if self.position_path.note(path, reason, now) == Change::Path && path == Via::SendInput {
            self.unseen = None;
        }
    }

    /// The foreground target for a press/move, cached for [`TARGET_CACHE_TTL`]. Logs only on a
    /// change of state, and releases held HID (and SendInput) input once when it becomes blocked —
    /// dropping queued typing with it.
    fn target(&mut self, now: Instant) -> Target {
        if let Some((target, at)) = self.target_cache {
            if now.saturating_duration_since(at) < TARGET_CACHE_TTL {
                return target;
            }
        }
        let eval = self.host.evaluate_target();
        if self.last_target != Some(eval.target) {
            match eval.target {
                Target::Allowed => {
                    tracing::debug!(reason = eval.reason, "HID target allowed")
                }
                Target::Blocked => tracing::warn!(
                    reason = eval.reason,
                    "HID target blocked: releasing held input; new presses/moves go through SendInput"
                ),
                Target::Unknown => tracing::debug!(
                    reason = eval.reason,
                    "HID target unknown: new presses/moves go through SendInput"
                ),
            }
            if eval.target == Target::Blocked {
                // A physical HID key still held when the input switches to a surface we must not
                // drive (the secure desktop, the lock screen) must not stay down across it. Release
                // everything held, once, on the transition into this state — and never type into it.
                self.typist.drop_all("HID target blocked");
                self.pressed_at.clear();
                self.forget_order_wait();
                self.watch.reset("HID target blocked");
                let buttons = self.state.mouse.buttons();
                if let Err(error) = self.release_hid() {
                    tracing::error!(%error, "HID blocked-target cleanup failed");
                }
                self.tell_buttons(buttons);
                self.host.sendinput().release_all();
            }
            self.last_target = Some(eval.target);
        }
        self.target_cache = Some((eval.target, now));
        eval.target
    }

    /// [`Self::target`] looked at afresh, not from the cache: what the worker asks before anything
    /// it sends unattended.
    fn target_now(&mut self, now: Instant) -> Target {
        self.target_cache = None;
        self.target(now)
    }

    /// Before the worker sends something queued (an event, a held wheel): the desktop, afresh. If
    /// HID may not drive it — a UAC prompt or the lock screen took the input, another session, or a
    /// desktop it cannot confirm — nothing queued goes: everything is dropped and everything held
    /// released (the transition into a blocked desktop has done so already). The device being
    /// unusable is not the desktop's business: then everything goes by SendInput, which Windows
    /// gates on its own.
    fn unattended_allowed(&mut self, now: Instant) -> bool {
        // Game-only mode: nothing queued goes into another window, by either path.
        if !self.game_in_front() {
            if self.typist.has_work() || !self.typist.held_wheels.is_empty() {
                self.drop_and_release("game-only mode: the game's window lost the front");
            }
            return false;
        }
        if self.broken {
            return true;
        }
        let target = self.target_now(now);
        if target == Target::Allowed {
            return true;
        }
        if self.typist.has_work() || !self.typist.held_wheels.is_empty() {
            self.drop_and_release(if target == Target::Blocked {
                "HID target blocked before queued input"
            } else {
                "HID target unknown before queued input"
            });
        }
        false
    }

    /// A wheel message. The game wheel (`game`) follows the target like a move: whole HID notches
    /// where HID may go, SendInput elsewhere. Every other wheel asks where it is going first
    /// ([`Self::wheel_route`]): smooth SendInput wherever that reaches — without a look at the
    /// target, so desktop scrolling stays smooth with the device open — and, in game-only mode and
    /// to a foreground window SendInput cannot reach, whole HID notches by the target like the game
    /// wheel. What went where is counted for the planner's
    /// per-second line.
    fn wheel(
        &mut self,
        event: &InputMessage,
        (dx, dy, mode): (f64, f64, Option<u8>),
        game: bool,
        now: Instant,
    ) -> Result<()> {
        let mode = WheelMode::from_wire(mode);
        let mut tally = WheelTally::default();
        let result = if game {
            self.game_wheel(event, (dx, dy, mode), &mut tally, now)
        } else {
            self.unmarked_wheel(event, (dx, dy, mode), &mut tally, now)
        };
        if tally != WheelTally::default() {
            self.host.sendinput().wheel_tally(tally, now);
        }
        result
    }

    /// The viewer's game-mode wheel (`game: true`): as it always was.
    fn game_wheel(
        &mut self,
        event: &InputMessage,
        (dx, dy, mode): (f64, f64, WheelMode),
        tally: &mut WheelTally,
        now: Instant,
    ) -> Result<()> {
        let (path, reason) = match self.target(now) {
            Target::Allowed => (Via::Hid, GAME_WHEEL_HID),
            Target::Blocked => (Via::SendInput, "game-mode wheel, HID target blocked"),
            Target::Unknown => (Via::SendInput, "game-mode wheel, HID target unknown"),
        };
        tally.resets += u32::from(self.note_wheel_path(path, reason, None, now));
        match path {
            Via::Hid => self.hid_wheel((dx, dy, mode), false, tally),
            Via::SendInput => self.host.sendinput().inject(event),
        }
    }

    /// A wheel the viewer did not mark `game` (the desktop's; any wheel in game-only mode), on the
    /// route [`Self::wheel_route`] gives it. On HID: SendInput's own scale ([`PIXELS_PER_NOTCH`], one
    /// notch a `WHEEL_DELTA` of 120), the fraction carried to the next message — but not across a
    /// pause ([`STEPPED_CARRY_PAUSE`]), a change of route or of direction.
    fn unmarked_wheel(
        &mut self,
        event: &InputMessage,
        (dx, dy, mode): (f64, f64, WheelMode),
        tally: &mut WheelTally,
        now: Instant,
    ) -> Result<()> {
        let (path, reason, foreground) = match self.wheel_route(now) {
            WheelRoute::Smooth(reason) => (Via::SendInput, reason, None),
            WheelRoute::Stepped(reason, foreground) => match self.target(now) {
                Target::Allowed => (Via::Hid, reason, foreground),
                // A surface Windows keeps for itself, or one we cannot confirm: never HID.
                Target::Blocked => (Via::SendInput, WHEEL_STEPPED_BLOCKED, None),
                Target::Unknown => (Via::SendInput, WHEEL_STEPPED_UNKNOWN, None),
            },
        };
        tally.resets += u32::from(self.note_wheel_path(path, reason, foreground.as_deref(), now));
        // Per message, so trace: a scrolling finger is sixty of these a second.
        tracing::trace!(
            path = path.name(),
            reason,
            dx,
            dy,
            ?mode,
            "wheel not marked game"
        );
        if path == Via::SendInput {
            return self.host.sendinput().inject(event);
        }
        let paused = self
            .stepped_wheel_at
            .is_some_and(|at| now.saturating_duration_since(at) >= STEPPED_CARRY_PAUSE);
        if paused && self.state.drop_wheel_carry("a pause in the stepped wheel") {
            tally.resets += 1;
        }
        self.stepped_wheel_at = Some(now);
        self.hid_wheel((dx, dy, mode), true, tally)
    }

    /// Where a wheel the viewer did not mark `game` goes, decided when it is sent (it may have waited
    /// behind queued input, and then it goes where the foreground is by then). In game-only mode: to
    /// the game in whole HID notches — the game guard let it through only while the game has the
    /// front, and nothing queued goes unless it does. Otherwise the text's decision ([`Reach`]) on
    /// the foreground window's elevation, looked at afresh, with the driver open (a broken device
    /// sent everything to SendInput before this).
    fn wheel_route(&mut self, now: Instant) -> WheelRoute {
        if self.queue_gate != QueueGate::Desktop {
            return WheelRoute::Stepped(WHEEL_GAME_ONLY, None);
        }
        let elevation = self.host.sendinput().foreground_elevation(now);
        match Reach::of(elevation.as_ref(), true) {
            Reach::Driver => WheelRoute::Stepped(WHEEL_ELEVATED, elevation.map(|e| e.exe)),
            Reach::BothElevated => WheelRoute::Smooth(WHEEL_BOTH_ELEVATED),
            Reach::Ordinary => WheelRoute::Smooth(WHEEL_ORDINARY),
            Reach::Unknown => WheelRoute::Smooth(WHEEL_UNKNOWN),
            // Not with the driver open; the reason says it all the same.
            Reach::ElevatedNoDriver => WheelRoute::Smooth(WHEEL_ELEVATED_NO_DRIVER),
        }
    }

    /// One wheel message as whole HID notches, counted: the game wheel's pixels at its own knob
    /// ([`HID_PIXELS_PER_NOTCH`]), a wheel not marked `game` (`stepped`) at SendInput's scale
    /// ([`PIXELS_PER_NOTCH`]). A failed report is not counted: the failure is said at `warn`, and
    /// the recovery follows.
    fn hid_wheel(
        &mut self,
        (dx, dy, mode): (f64, f64, WheelMode),
        stepped: bool,
        tally: &mut WheelTally,
    ) -> Result<()> {
        let out = if stepped {
            self.state.wheel_scaled(dx, dy, mode, PIXELS_PER_NOTCH)?
        } else {
            self.state.wheel(dx, dy, mode)?
        };
        if stepped {
            tally.hid_stepped += 1;
        } else {
            tally.hid_game += 1;
        }
        tally.notches = tally.notches.saturating_add(out.notches);
        tally.resets += u32::from(out.reversed);
        Ok(())
    }

    /// A prior HID write failed. Try neutral cleanup before touching the device again; if the
    /// cleanup also fails the device is gone, and the rest of the session runs on SendInput. The
    /// event whose write failed is not replayed — it may have reached the driver. With game text
    /// queued the failure also stops the typing: everything queued is dropped and everything held
    /// released, on both paths (see [`typing`]).
    fn recover(&mut self) {
        if self.broken || !self.state.failed {
            return;
        }
        if self.typist.has_work() {
            self.drop_and_release("a driver write failed while game text was queued");
            return;
        }
        // The neutral report lets everything up: no button change of before it is watched any more.
        self.watch.reset("a driver write failed");
        let buttons = self.state.mouse.buttons();
        if let Err(error) = self.release_hid() {
            self.broken = true;
            tracing::warn!(%error, "FakerInput device unusable (write and neutral cleanup both failed); using SendInput for the rest of the session");
            self.host.sendinput().release_all();
            // Nothing goes by HID any more: no button waits for an absolute move.
            self.forget_order_wait();
        }
        self.tell_buttons(buttons);
    }

    /// Stop typing: drop everything queued (counted) and release everything held on both paths —
    /// the queue is never dropped without that release, so a key-up waiting in it cannot strand its
    /// key. A neutral cleanup that fails too marks the device unusable, as `recover` does.
    fn drop_and_release(&mut self, reason: &'static str) {
        self.typist.drop_all(reason);
        self.pressed_at.clear();
        self.forget_order_wait();
        self.watch.reset(reason);
        let buttons = self.state.mouse.buttons();
        let released = self.release_hid();
        if let (Err(error), false) = (released, self.broken) {
            self.broken = true;
            tracing::warn!(%error, "FakerInput device unusable (write and neutral cleanup both failed); using SendInput for the rest of the session");
        }
        self.tell_buttons(buttons);
        self.host.sendinput().release_all();
    }

    /// The driver lets go of everything it holds: the neutral reports, tried [`RELEASE_TRIES`] times
    /// without a pause. What still fails stays in the ledger for the next release — a device found
    /// unusable is asked once each time, as it may take reports again — but the mouse buttons: those
    /// come up by `SendInput` at once (Windows keeps one state of a button for every device), since
    /// the viewer's own release goes only for a button we hold. Nothing held: nothing written.
    fn release_hid(&mut self) -> Result<()> {
        let tries = if self.broken { 1 } else { RELEASE_TRIES };
        let release = |rt: &mut Self| {
            let mut attempt = 1;
            loop {
                match rt.state.release() {
                    Err(error) if attempt < tries => {
                        tracing::warn!(%error, attempt, "FakerInput release failed; trying again");
                        attempt += 1;
                    }
                    released => {
                        if released.is_err() {
                            for b in 0..=2 {
                                if rt.state.holds_button(b) {
                                    rt.host.sendinput().let_up(b);
                                }
                            }
                            rt.state.mouse.confirm_buttons(0);
                        }
                        return released;
                    }
                }
            }
        };
        moved_by_key(&self.typist.own, &a_key(), self.host.desk()).around(
            HID_SETTLES,
            self,
            |rt| rt.host.now(),
            release,
        )
    }

    /// After a neutral report: the planner hears of the buttons it let up (`before`: what was held).
    fn tell_buttons(&self, before: u8) {
        let after = self.state.mouse.buttons();
        if after != before {
            self.host.sendinput().hid_buttons(after, None);
        }
    }

    /// A mouse button through the driver (`b`, the protocol's id), written; when that changed it, the
    /// planner hears of it, and in game-only mode the button watch, with the cursor as it is right
    /// after the report (before the game can react) — when the cursor can be read.
    fn hid_button(&mut self, b: u8, down: bool, now: Instant) -> Result<()> {
        let before = self.state.mouse.buttons();
        self.state.button(b, down)?;
        let changed = before ^ self.state.mouse.buttons();
        if changed == 0 {
            return Ok(());
        }
        self.host
            .sendinput()
            .hid_buttons(self.state.mouse.buttons(), Some((changed, down, now)));
        if matches!(self.queue_gate, QueueGate::Game(_)) {
            match self.host.cursor_look() {
                Ok(look) => self
                    .watch
                    .transition(changed, down, Some(look.showing), now),
                Err(error) => tracing::trace!(
                    %error,
                    "button watch: the cursor is unreadable at a button change; not watched"
                ),
            }
        }
        Ok(())
    }

    /// The button watch's due looks (worked by [`Self::step`]): a release the game seems to have
    /// missed is sent once more — the press now, the release behind it after the minimum hold, both
    /// queued so whatever comes meanwhile waits behind them — when [`Self::may_resend`] allows.
    fn watch_step(&mut self, now: Instant) {
        if self.watch.due().is_none_or(|due| due > now) {
            return;
        }
        let game = match self.queue_gate {
            QueueGate::Game(game) => Some(game),
            QueueGate::Desktop | QueueGate::Closed => None,
        };
        let ours = self.state.mouse.buttons();
        let Some(missed) = self.watch.poll(now, game, ours, &mut self.host) else {
            return;
        };
        let Some(b) = bit_button(missed.bit) else {
            return;
        };
        // What went in the absolute report was taken there, and so would be what goes there now: the press
        // and the release would be a click nobody made.
        let may = if missed.bit == LEFT
            && (self.state.left_on_absolute || self.state.left_would_be_dropped())
        {
            // Said for every such press: the line must not tell that a typing key was down.
            Err("this press is not one to send again")
        } else {
            self.may_resend(game, now)
        };
        match may {
            Ok(()) => {
                self.watch.resend(missed, now);
                self.typist.own = self.pressed_by.get(&b).cloned().unwrap_or_default();
                self.typist.push_event(InputMessage::Down { b }, now);
                self.typist.push_event(InputMessage::Up { b }, now);
            }
            Err(why) => self.watch.not_resent(missed, why),
        }
    }

    /// The router's part of a re-send's conditions (the watch's own are its): game-only mode with the
    /// game's window in front, a working device on a desktop HID may drive, nothing waiting in the
    /// queue, and nothing held on either path — no button, key or modifier.
    fn may_resend(&mut self, game: Option<usize>, now: Instant) -> Result<(), &'static str> {
        let Some(game) = game else {
            return Err("game-only mode is off");
        };
        if self.broken {
            return Err("the device is unusable");
        }
        if self.host.foreground() != game {
            return Err("the game's window does not have the front");
        }
        if self.typist.has_work() || !self.typist.held_wheels.is_empty() {
            return Err("input waits in the queue");
        }
        let held = &self.state.held;
        if self.state.mouse.buttons() != 0
            || !held.keys.is_empty()
            || held.modifiers != 0
            || held.media != 0
        {
            return Err("something is held through the driver");
        }
        let sendinput = self.host.sendinput();
        if sendinput.held_modifiers() != 0 || (0..=2).any(|b| sendinput.holds_button(b)) {
            return Err("something is held through SendInput");
        }
        if self.target_now(now) != Target::Allowed {
            return Err("HID may not drive the desktop now");
        }
        Ok(())
    }

    /// A viewer event, in order. Game text is queued for the worker ([`Self::step`]); while anything
    /// is queued, the keys, buttons, combos and text that must not overtake it wait behind it.
    /// Positional input (`r`, `m`, `w`) goes at once only while nothing but text waits: once a
    /// click, a key or a combo waits, a move after it waits too — a click lands where the pointer
    /// was, and a queued button release is not outrun by a drag. A game wheel that comes while the
    /// typing holds a modifier down (a capital's Shift) waits for it to go up. Everything else is
    /// routed now.
    fn admit(&mut self, event: &InputMessage, now: Instant) -> Result<()> {
        let busy = self.typist.has_work()
            || self.typist.still_settling(event, now)
                && (matches!(event, InputMessage::Text { .. }) || self.is_fresh_key(event));
        match event {
            InputMessage::Text {
                text,
                game: Some(true),
            } => {
                if !busy {
                    self.recover();
                    let unicode = if self.broken {
                        Some("the device is unusable")
                    } else {
                        match self.target(now) {
                            Target::Allowed => None,
                            Target::Blocked => Some("HID target blocked"),
                            Target::Unknown => Some("HID target unknown"),
                        }
                    };
                    if let Some(reason) = unicode {
                        if !self.may_land(event) {
                            return Ok(());
                        }
                        // Today's path, exactly: the whole text by Unicode, now.
                        self.typist.memory.path.note(TextPath::Unicode(reason));
                        return self.host.sendinput().inject(event);
                    }
                }
                self.queue_text(text, now);
                Ok(())
            }
            // Behind a queued click, key or combo, positional input waits its turn.
            InputMessage::Move { .. } | InputMessage::Rel { .. } | InputMessage::Wheel { .. }
                if busy
                    && !self.typist.only_text()
                    && (matches!(event, InputMessage::Wheel { .. })
                        || !self.typist.moves_pass()) =>
            {
                self.queue_event(event, now)
            }
            // Only text waits, or keys for the window's layout: the camera keeps turning while a line is typed.
            InputMessage::Move { .. } | InputMessage::Rel { .. } => self.execute(event, now),
            // A wheel under the typing's Shift would be a Shift+wheel (modifier state is one for
            // every input path): it waits for the modifiers to go up — the typing lets them up at
            // the next character for it — and so does every wheel after it, in order.
            InputMessage::Wheel { .. }
                if self.typist.head_holds_modifiers() || !self.typist.held_wheels.is_empty() =>
            {
                self.typist.hold_wheel(event.clone());
                Ok(())
            }
            InputMessage::Wheel { .. } => self.execute(event, now),
            InputMessage::Key { .. }
            | InputMessage::Down { .. }
            | InputMessage::Up { .. }
            | InputMessage::Combo { .. }
            | InputMessage::Text { .. }
                if busy =>
            {
                self.queue_event(event, now)
            }
            _ => self.execute(event, now),
        }
    }

    fn queue_text(&mut self, text: &str, now: Instant) {
        let normalized = typing::normalize(text);
        if normalized.chars.is_empty() {
            tracing::trace!(
                newlines_dropped = normalized.newlines,
                "game text: nothing left to type after normalisation"
            );
            return;
        }
        if self.typist.queue.len() >= MAX_QUEUED_JOBS
            && !self.flush_unpaced(now, "the typing queue is full")
        {
            return;
        }
        let queued = self.typist.queued_chars();
        if queued + normalized.chars.len() > MAX_QUEUED_CHARS {
            tracing::debug!(
                chars = normalized.chars.len(),
                queued,
                limit = MAX_QUEUED_CHARS,
                "game text over the typing queue's limit: it goes by Unicode, in its turn"
            );
            self.typist.push_event(
                InputMessage::Text {
                    text: normalized.chars.into_iter().collect(),
                    game: None,
                },
                now,
            );
            return;
        }
        self.typist.push_text(normalized, now);
    }

    fn queue_event(&mut self, event: &InputMessage, now: Instant) -> Result<()> {
        if self.typist.queue.len() >= MAX_QUEUED_JOBS {
            if !self.flush_unpaced(now, "the typing queue is full") {
                return Ok(());
            }
            // Nothing is queued now.
            return self.admit(event, now);
        }
        let said = self.typist.push_event(event.clone(), now);
        // A numbered move behind a click or a key is not on the cursor yet: the cursor report's
        // `ack` must not claim it until it goes (the planner hears of it then).
        if let InputMessage::Rel { s: Some(s), .. } = event {
            if said {
                tracing::trace!(s, "a numbered move waits in the queue");
            }
            self.host.sendinput().rel_queued(*s, now);
        }
        Ok(())
    }

    /// Route one event now: the rules in the module docs. The barrier is `admit`'s; this is also
    /// what a queued event goes through when its turn comes. What still has to wait goes back to the
    /// queue first; what goes is judged once more, here and nowhere else, whichever path it takes.
    fn execute(&mut self, event: &InputMessage, now: Instant) -> Result<()> {
        self.host.sendinput().note_input(now);
        self.recover();
        if ends_a_line(event) {
            lock(&self.typist.follow).clicked();
        }
        let fresh = self.is_fresh_key(event);
        let press = if fresh {
            self.before_press(event, now)
        } else {
            follow::Press::Go
        };
        let first = match press {
            follow::Press::Go => None,
            follow::Press::After(lock) => Some(lock),
            follow::Press::Switch(switch) => {
                let focus = self.host.keyboard().focus();
                self.typist
                    .wait_for_layout(event.clone(), switch, focus, now);
                return Ok(());
            }
            follow::Press::Await(wanted) => {
                // A key that will not land changes nothing on the PC.
                if self.waits_to_settle(event, now) || !self.may_land(event) {
                    return Ok(());
                }
                let asker = Asker::of(&self.typist.own);
                if lock(&self.typist.follow).order(wanted, asker, now) {
                    self.typist
                        .wait_for_language(event.clone(), wanted.place, now);
                    return Ok(());
                }
                None
            }
        };
        if self.waits_for_cursor(event, now)?
            || self.waits_to_settle(event, now)
            || self.waits_for_left(event, now)
        {
            return Ok(());
        }
        if let InputMessage::Key { d: 1.., code, .. } = event {
            match self.judge_hotkey(code, now) {
                (Verdict::Goes, _) => {}
                (Verdict::Settles, left) => {
                    // Of a key of the viewer's keyboard no line marks the moment.
                    if !typing::bare_key(event) {
                        tracing::trace!(
                            wait_us = left.as_micros(),
                            "a key waits for a modifier just let up to show, for the owner's hotkeys"
                        );
                    }
                    self.settle(event, left, now);
                    return Ok(());
                }
                (Verdict::HeldBack, _) => return Ok(()),
            }
        }
        self.open_mouse(event, now)?;
        if !self.may_land(event) {
            return Ok(());
        }
        moved_by_key(&self.typist.own, event, self.host.desk()).around(
            HID_SETTLES,
            self,
            |rt| rt.host.now(),
            |rt| {
                // Booked before they go: the follow is looked at from another thread meanwhile.
                if let Some(pressed) = first.filter(|&pressed| rt.can_press(pressed, now)) {
                    lock(&rt.typist.follow).lock_sent(pressed, false, now);
                    rt.press_lock(pressed, now).inspect_err(|_| {
                        lock(&rt.typist.follow).lock_not_sent(pressed, false);
                    })?;
                }
                let viewers = match event {
                    InputMessage::Key { code, .. } => LockKey::of(code).filter(|_| fresh),
                    _ => None,
                };
                if let Some(pressed) = viewers {
                    lock(&rt.typist.follow).lock_sent(pressed, true, now);
                }
                let sent = rt.send(event, now);
                if let (Some(pressed), Err(_)) = (viewers, &sent) {
                    lock(&rt.typist.follow).lock_not_sent(pressed, true);
                }
                sent
            },
        )
    }

    /// The device's opening neutral reports ([`State::open_mouse`]) before the first event that may go by
    /// its mouse. Their writes take time, so they go before it is judged where it lands, not between that
    /// and its own report. A release is of a press that went.
    fn open_mouse(&mut self, event: &InputMessage, now: Instant) -> Result<()> {
        let mouse = matches!(
            event,
            InputMessage::Down { .. }
                | InputMessage::Move { .. }
                | InputMessage::Rel { .. }
                | InputMessage::Wheel { .. }
        );
        if !mouse
            || !self.state.opening_owed()
            || self.broken
            || self.target(now) != Target::Allowed
        {
            return Ok(());
        }
        let opened = self.state.open_mouse();
        // Those writes took time: another desktop may have the input by now.
        self.target_cache = None;
        opened
    }

    /// Whether a key-down of `code` may go now for the owner's hotkeys ([`HotkeyGuard::judge`]), and how
    /// long a modifier just let up needs yet to show. The driver's reports stay in order: for a key that
    /// goes by it only Windows' late state is waited for, not to lose the key. One by `SendInput`
    /// overtakes them, by how much nothing tells: a modifier let up within [`HID_OVERTAKEN`] is down.
    ///
    /// [`HotkeyGuard::judge`]: afklink_core::owner_hotkeys::HotkeyGuard::judge
    fn judge_hotkey(&mut self, code: &str, now: Instant) -> (Verdict, Duration) {
        let hotkeys = self.typist.hotkeys.clone();
        let Some(hotkeys) = hotkeys.filter(|hotkeys| hotkeys.binds_key(code)) else {
            return (Verdict::Goes, Duration::ZERO);
        };
        // Asked first: a target found blocked lets everything up.
        let overtakes = self.goes_by_sendinput(code, now);
        let at = self.state.driver.now();
        let device = &self.state.modifiers;
        // What a dead device's last reports left stays in doubt for good: Windows' state has it.
        let down = if self.broken { 0 } else { device.down };
        let own = down | self.host.sendinput().held_modifiers();
        if overtakes {
            let (let_up, _) = device.let_up(HID_OVERTAKEN, at);
            let verdict = hotkeys.judge(code, hotkey_mods(own | let_up), 0);
            return (verdict, Duration::ZERO);
        }
        let (let_up, left) = device.let_up(HID_SETTLES, at);
        let verdict = hotkeys.judge(code, hotkey_mods(own), hotkey_mods(let_up));
        (verdict, left)
    }

    /// Whether [`Self::send`] gives a key-down of `code` to `SendInput` now.
    fn goes_by_sendinput(&mut self, code: &str, now: Instant) -> bool {
        let mapped = key(code);
        if self.broken {
            return true;
        }
        if mapped.is_some_and(|k| self.state.holds_key(k)) {
            return false;
        }
        self.host.sendinput().holds_key(code)
            || self.target(now) != Target::Allowed
            || match mapped {
                Some(Key::Usage(usage)) => self.state.usage_overflows(usage),
                Some(_) => false,
                None => true,
            }
    }

    /// Whether that lock's key may be pressed for the viewer: he does not hold it down already, and it
    /// presses none of the owner's hotkeys.
    fn can_press(&mut self, pressed: LockKey, now: Instant) -> bool {
        !self.state.holds_key(pressed.key())
            && !self.host.sendinput().holds_key(pressed.code())
            && self.judge_hotkey(pressed.code(), now).0 == Verdict::Goes
    }

    /// Caps Lock or Num Lock down and up, by the path the key that goes next takes. Windows takes the
    /// three in order: nothing waits.
    fn press_lock(&mut self, pressed: LockKey, now: Instant) -> Result<()> {
        if self.broken || self.target(now) != Target::Allowed || self.state.held.keys.len() >= 6 {
            tap_lock(self.host.sendinput(), pressed)?;
        } else {
            self.host.sendinput().other_key_pressed(false, false);
            self.state.key(pressed.key(), true)?;
            self.state.key(pressed.key(), false)?;
            if pressed == LockKey::Caps {
                self.typist.memory.caps_pressed(now);
            }
        }
        Ok(())
    }

    /// The last session ends, everything released: the locks the viewer's keys changed go back.
    fn put_locks_back(&mut self, now: Instant) {
        let kb = self.host.keyboard();
        let back = lock(&self.typist.follow).locks_to_put_back(kb, now);
        for pressed in back {
            if self.judge_hotkey(pressed.code(), now).0 != Verdict::Goes {
                tracing::debug!(
                    "Caps Lock or Num Lock not put back: it would press an owner's hotkey"
                );
                continue;
            }
            if let Err(error) = self.press_lock(pressed, now) {
                tracing::debug!(%error, "putting Caps Lock or Num Lock back failed");
                self.recover();
            }
        }
    }

    /// What was let go of the queue and may land, by the path it takes.
    fn send(&mut self, event: &InputMessage, now: Instant) -> Result<()> {
        if let InputMessage::Up { b } = event {
            if self.is_stray(*b) {
                tracing::trace!(button = b, "a release of a button nobody holds: not sent");
                return Ok(());
            }
        }
        if self.broken {
            // The device failed earlier this session; everything goes through SendInput now.
            match event {
                InputMessage::Wheel { game, .. } => {
                    let reason = if *game == Some(true) {
                        "game-mode wheel, but the device is unusable"
                    } else {
                        WHEEL_BROKEN
                    };
                    if self.note_wheel_path(Via::SendInput, reason, None, now) {
                        let dropped = WheelTally {
                            resets: 1,
                            ..WheelTally::default()
                        };
                        self.host.sendinput().wheel_tally(dropped, now);
                    }
                }
                InputMessage::Move { .. } => {
                    self.note_position_path(Via::SendInput, "the device is unusable", now);
                }
                // No placement is pending here: the one there was went when the device failed
                // (`forget_order_wait`), and none starts without the driver.
                _ => {}
            }
            return self.host.sendinput().inject(event);
        }

        // Always SendInput: IME text (game text the driver types never gets here: `admit` queues
        // it; nor does text the game guard sent to the driver). The wheel: see `wheel`.
        match event {
            InputMessage::Text { .. } => return self.host.sendinput().inject(event),
            InputMessage::Wheel { dx, dy, mode, game } => {
                return self.wheel(event, (*dx, *dy, *mode), *game == Some(true), now);
            }
            InputMessage::Combo { .. } => {
                bail!("system key combinations are not supported by FakerInput")
            }
            _ => {}
        }

        // Releases follow whoever holds the key/button, never the current target: a press and its
        // release must not split across backends.
        match event {
            InputMessage::Up { b } => {
                return if self.state.holds_button(*b) {
                    self.release_held(Press::Button(*b), event, now)
                } else {
                    // Held by SendInput.
                    self.host.sendinput().inject(event)
                };
            }
            InputMessage::Key { d: 0, code, .. } => {
                return match key(code) {
                    Some(k) if self.state.holds_key(k) => {
                        self.release_held(Press::Key(k), event, now)
                    }
                    Some(_) => self.host.sendinput().inject(event),
                    None if super::code_to_vk(code).is_some() => {
                        self.host.sendinput().inject(event)
                    }
                    None => bail!("key has no supported physical mapping"),
                };
            }
            _ => {}
        }

        // Presses (down / key-down) and moves. A repeat of something already held goes to the path
        // that holds it: routing a repeat by target instead would press a SendInput-held key a
        // second time on HID, and its release (routed above by who holds it) would then free only one
        // copy and strand the other. A genuinely new press, or a move, follows the current target.
        match event {
            InputMessage::Down { b } => {
                if self.state.holds_button(*b) {
                    return self.state.button(*b, true);
                }
                if self.host.sendinput().holds_button(*b) {
                    return self.host.sendinput().inject(event);
                }
                match self.target(now) {
                    Target::Allowed => {
                        self.pressed_by.insert(*b, self.typist.own.clone());
                        self.hid_button(*b, true, now)?;
                        // A new press: its release waits out the minimum hold.
                        let down = self.host.now().max(now);
                        self.pressed_at
                            .insert(Press::Button(*b), PressHold::new(down));
                        Ok(())
                    }
                    // `SendInput` would press where the cursor is now, short of the pixel the press
                    // was judged at: not while a placement is on its way there.
                    _ if self.placement_pending() => {
                        self.cancel_placement("a press the driver may not send now");
                        bail!(
                            "press refused: a placement on another monitor is on its way and \
                             the driver may not finish it now"
                        )
                    }
                    _ => self.host.sendinput().inject(event),
                }
            }
            InputMessage::Key { code, .. } => {
                // d == 1 here (key-up returned above).
                let mapped = key(code);
                if let Some(k) = mapped {
                    if self.state.holds_key(k) {
                        // A press on HID ends SendInput's emulated repeat, as a physical keyboard's
                        // new key would; a re-press of a modifier already down does not.
                        self.host
                            .sendinput()
                            .other_key_pressed(matches!(k, Key::Modifier(_)), true);
                        return self.state.key(k, true);
                    }
                }
                if self.host.sendinput().holds_key(code) {
                    return self.host.sendinput().inject(event);
                }
                match self.target(now) {
                    Target::Allowed => match mapped {
                        Some(Key::Usage(usage)) if self.state.usage_overflows(usage) => {
                            // The seventh simultaneous non-modifier key: the HID descriptor holds
                            // six. Send it through SendInput rather than drop it; its release follows
                            // the same path (routed above by who holds it), so nothing strands.
                            if self.lines.admit(now, "seventh key") {
                                tracing::debug!("seventh simultaneous key routed via SendInput");
                            } else {
                                tracing::trace!("seventh simultaneous key routed via SendInput");
                            }
                            self.host.sendinput().inject(event)
                        }
                        Some(k) => {
                            self.host
                                .sendinput()
                                .other_key_pressed(matches!(k, Key::Modifier(_)), false);
                            self.state.key(k, true)?;
                            // A new press: its release waits out the minimum hold.
                            let down = self.host.now().max(now);
                            self.pressed_at.insert(Press::Key(k), PressHold::new(down));
                            if k == CAPS_LOCK {
                                // Typing reads Caps Lock as the focused window sees it, which may
                                // not have read this press yet.
                                self.typist.memory.caps_pressed(now);
                            }
                            Ok(())
                        }
                        None if super::code_to_vk(code).is_some() => {
                            if self.lines.admit(now, "key outside the descriptor") {
                                tracing::debug!(
                                    "key outside FakerInput descriptor; using SendInput"
                                );
                            } else {
                                tracing::trace!(
                                    "key outside FakerInput descriptor; using SendInput"
                                );
                            }
                            self.host.sendinput().inject(event)
                        }
                        None => bail!("key has no supported physical mapping"),
                    },
                    // Blocked (the secure desktop, the lock screen, another session) or unknown (a
                    // rare internal query failure): never drive HID at a surface Windows keeps for
                    // itself or one we cannot confirm. SendInput, which Windows gates on its own.
                    _ => self.host.sendinput().inject(event),
                }
            }
            InputMessage::Rel { dx, dy, x, y, s } => match self.target(now) {
                Target::Allowed => self.relative(
                    RelEvent {
                        dx: *dx,
                        dy: *dy,
                        x: *x,
                        y: *y,
                        s: *s,
                    },
                    now,
                ),
                // The SendInput path asks the same planner itself.
                _ => {
                    self.cancel_placement("a move by SendInput");
                    self.host.sendinput().inject(event)
                }
            },
            // The absolute position follows the target like any move: report 4 where HID may go,
            // today's SendInput event elsewhere (which tells the same planner itself).
            InputMessage::Move { x, y } => match self.target(now) {
                Target::Allowed => self.position(*x, *y, now),
                target => {
                    let reason = if target == Target::Blocked {
                        "HID target blocked"
                    } else {
                        "HID target unknown"
                    };
                    self.note_position_path(Via::SendInput, reason, now);
                    self.cancel_placement("an m by SendInput");
                    self.host.sendinput().inject(event)
                }
            },
            // ReleaseAll is handled in `inject`; non-input variants reach here as no-ops.
            _ => Ok(()),
        }
    }

    /// Whether a new press on HID waits for the absolute move before it to show
    /// ([`Self::wait_for_position`]): it is judged, and goes, only once it need not.
    fn waits_for_cursor(&mut self, event: &InputMessage, now: Instant) -> Result<bool> {
        let InputMessage::Down { b } = event else {
            return Ok(false);
        };
        if self.broken
            || self.state.holds_button(*b)
            || self.host.sendinput().holds_button(*b)
            || self.target(now) != Target::Allowed
        {
            return Ok(false);
        }
        match self.wait_for_position(event, now) {
            OrderWait::Queued => Ok(true),
            OrderWait::Refuse => bail!(
                "press refused: the cursor could not be placed on its pixel of the other monitor"
            ),
            OrderWait::Go => Ok(*b == 0
                && self.state.left_would_be_dropped()
                && self.wait_for_relative(event, now)),
        }
    }

    /// Whether `event` presses where the cursor is and our last motion may not show there yet
    /// (`super::landing`): it waits at the head of the queue, everything after it behind it, until it
    /// does — or goes nowhere, when the queue is sent at once. Nothing waits when nothing moved just
    /// now, nor in a confirmed owner's session.
    fn waits_to_settle(&mut self, event: &InputMessage, now: Instant) -> bool {
        let Some(left) = settles_in(&self.typist.own, event, self.host.desk()) else {
            self.typist.settled();
            return false;
        };
        self.settle(event, left, now);
        true
    }

    /// `event` waits `left` at the head of the queue — or goes nowhere, when the queue is sent at once.
    fn settle(&mut self, event: &InputMessage, left: Duration, now: Instant) {
        if self.defer_taps {
            if self.is_fresh_key(event) {
                lock(&self.typist.follow).judged_again();
            }
            let at = self.host.now() + left;
            self.typist.wait_to_settle(event.clone(), at, now);
            return;
        }
        self.typist.settled();
        if self
            .lines
            .admit(now, "input before what it follows settled")
        {
            tracing::debug!(
                "a press right behind a move or a modifier dropped, the queue is sent at once: \
                 what it would do is not known yet"
            );
        } else {
            tracing::trace!("a press dropped before it settled: the queue is sent at once");
        }
    }

    /// Whether a release of button `b` is one of no press ([`stray_up`]). Right behind the driver's own
    /// Windows is not asked: it still says down, and `SendInput` would be a second release.
    fn is_stray(&mut self, b: u8) -> bool {
        let held = self.state.holds_button(b) || self.host.sendinput().holds_button(b);
        let now = self.host.now();
        !held && self.state.just_let_up(b, now) || stray_up(held, self.host.desk(), b)
    }

    /// A key press of a key neither path holds down.
    fn is_fresh_key(&self, event: &InputMessage) -> bool {
        matches!(event, InputMessage::Key { d: 1, code, .. }
            if !key(code).is_some_and(|k| self.state.holds_key(k))
                && !self.host.sendinput().holds_key(code))
    }

    /// The window's layout and the PC's locks follow a fresh key press ([`follow`]).
    fn before_press(&mut self, event: &InputMessage, now: Instant) -> follow::Press {
        let hotkey = self.hotkey(now);
        let mut keys = self.host.sendinput().held_scans();
        let on_hid = self.state.held.keys.iter();
        keys.extend(on_hid.filter_map(|&usage| typing::usage_to_scan(usage)));
        let around = follow::Around {
            modifiers: self.state.held.modifiers | self.host.sendinput().held_modifiers(),
            keys,
            hotkey,
            asker: if self.defer_taps {
                Asker::of(&self.typist.own)
            } else {
                Asker::Nobody
            },
        };
        let kb = self.host.keyboard();
        lock(&self.typist.follow).before_press(kb, event, &around, now)
    }

    /// Whether the language hotkey may be pressed now.
    fn hotkey(&mut self, now: Instant) -> follow::Hotkey {
        // Not while the queue is sent at once: nothing may wait then.
        if self.broken || !self.defer_taps || self.target(now) != Target::Allowed {
            follow::Hotkey::NoDriver
        } else if !self.state.held.keys.is_empty()
            || self.state.held.media != 0
            || self.state.mouse.buttons() != 0
            || self.host.sendinput().holds_any()
        {
            follow::Hotkey::KeysHeld
        } else {
            follow::Hotkey::Ready
        }
    }

    /// Whether a release goes ahead of the key that waits for its language ([`Typist::release_first`]).
    fn release_first(&mut self) -> bool {
        let (state, sendinput) = (&self.state, self.host.sendinput());
        self.typist.release_first(
            |code| key(code).is_some_and(|k| state.holds_key(k)) || sendinput.holds_key(code),
            |b| state.holds_button(b) || sendinput.holds_button(b),
        )
    }

    /// The key at the head waits for its language: when to look again, or `None` when the queue goes on.
    fn await_language(&mut self, now: Instant) -> Option<Instant> {
        let hotkey = self.hotkey(now);
        let kb = self.host.keyboard();
        let arrival = lock(&self.typist.follow).arrival(kb, hotkey, now);
        match arrival {
            follow::Arrival::Wait(at) => return Some(at),
            follow::Arrival::Go => {}
            follow::Arrival::Switch(switch) => self.typist.switch_first(switch, now),
        }
        self.typist.awaiting = false;
        None
    }

    /// The last session ended, everything let go and nobody else at the driver: one look at the window
    /// on its way back from the connection's language, by the hotkey if it does not take the request.
    /// How long to wait, the router's lock let go, before the next; `None`: it is over.
    #[cfg_attr(not(windows), allow(dead_code))]
    fn go_way_back(&mut self, way: &mut GoingBack) -> Option<Duration> {
        let now = self.host.now();
        let started = *way.started.get_or_insert(now);
        let to = way.way.switch.to;
        let there = self.host.keyboard().focused_layout() == Some(to);
        if way.way.asked && !way.pressing && !there && now < started + typing::SWITCH_CONFIRM {
            return Some(typing::SWITCH_POLL);
        }
        if !there && !way.pressing {
            way.pressing = true;
            // A follow of its own: the session's may be another connection's by now.
            self.typist.follow = Arc::default();
            // Nor is it kept by the last session's guard, which refuses everything since its end. No
            // viewer's input is here to go with it: all of it was dropped, and the next session's
            // goes by a driver of its own.
            self.typist.own = Own::default();
            let switch = follow::LayoutSwitch {
                by: Some(started + WAY_BACK_LIMIT),
                ..way.way.switch
            };
            self.typist.switch_first(switch, now);
        }
        if way.pressing {
            if let Some(at) = self.step(now) {
                return Some(at.saturating_duration_since(now));
            }
        }
        tracing::debug!(
            back = self.host.keyboard().focused_layout() == Some(to),
            asked = way.way.asked,
            ms = now.saturating_duration_since(started).as_millis() as u64,
            "the viewer's language: the window in front goes back from it"
        );
        None
    }

    /// An `m` on HID: FakerInput's absolute report onto the pixel the planner gives — the point
    /// move's pixel and mapping (`cursor_sync::target_pixel`, [`absolute_wire`]) — with a button
    /// held as well (a drag). The report is remembered until the cursor is seen there, so a button
    /// right after it cannot overtake it (see [`Self::wait_for_position`]).
    fn position(&mut self, x: f64, y: f64, now: Instant) -> Result<()> {
        ensure!(
            x.is_finite() && y.is_finite(),
            "non-finite absolute position"
        );
        match self.host.sendinput().plan_abs(x, y, now) {
            Some(Plan::Absolute {
                px,
                py,
                width,
                height,
            }) => {
                self.note_position_path(Via::Hid, POSITION_HID, now);
                let result = self.state.position(px, py, width, height);
                self.absolute_written(&result, (px, py), now, "the HID absolute report (m) failed");
                result
            }
            // Another monitor: relative steps toward its pixel, closed on the cursor before a button
            // may go ([`Self::wait_for_position`]).
            Some(Plan::Place { cx, cy, px, py }) => {
                self.note_position_path(Via::Hid, POSITION_HID_PLACED, now);
                self.write_placement((cx, cy), (px, py), now)
            }
            Some(Plan::Nothing) => {
                // Already there: a button after it needs no wait for this one, nor for one before.
                self.cancel_placement("an m onto where the cursor already is");
                self.note_position_path(Via::Hid, POSITION_HID_PLACED, now);
                Ok(())
            }
            // An `m` on HID plans only the three above: refused, nothing waited for.
            Some(other) => {
                if cfg!(debug_assertions) {
                    unreachable!("no HID plan for an absolute position: {other:?}");
                }
                self.cancel_placement("an m with no HID plan");
                bail!("no HID plan for an absolute position: {other:?}")
            }
            None if self.monitor.is_some() => {
                // No placement without a cursor to close on; none before it is waited for either.
                self.cancel_placement("an m with an unreadable cursor");
                bail!("absolute position on another monitor: the cursor is unreadable")
            }
            None => bail!("primary screen size unavailable"),
        }
    }

    /// A placement's first step: written — or none, a step still on its way (`(0, 0)`: the planner
    /// keeps the placement pending; nothing is written) — and remembered as what a button waits for.
    fn write_placement(
        &mut self,
        (cx, cy): (i32, i32),
        pixel: (i32, i32),
        now: Instant,
    ) -> Result<()> {
        let result = if (cx, cy) == (0, 0) {
            Ok(())
        } else {
            self.state.movement(cx, cy)
        };
        self.placement_written(&result, pixel, now);
        result
    }

    /// The first step of a HID placement on another monitor was written, or failed. Written, it is
    /// remembered as the move a button waits for — the placement's loop runs in that wait; failed,
    /// nothing is expected of it.
    fn placement_written(&mut self, result: &Result<()>, (px, py): (i32, i32), now: Instant) {
        if result.is_ok() {
            self.unseen = Some(Unseen {
                px,
                py,
                at: now,
                place: Some(1),
            });
        } else {
            self.unseen = None;
            self.host
                .sendinput()
                .rel_failed("the HID placement's report failed");
        }
    }

    /// An absolute report (an `m`, or a point move of `r`) was written, or its write failed. Written,
    /// it is remembered until the cursor is seen on its pixel, so a button right after it waits for
    /// it ([`Self::wait_for_position`]); failed, there is nothing to wait for, and the planner
    /// expects nothing of it either.
    fn absolute_written(
        &mut self,
        result: &Result<()>,
        (px, py): (i32, i32),
        now: Instant,
        failed: &'static str,
    ) {
        if result.is_ok() {
            self.unseen = Some(Unseen {
                px,
                py,
                // Once the write returned: it may have taken longer than the button waits.
                at: self.host.now().max(now),
                place: None,
            });
        } else {
            self.unseen = None;
            self.host.sendinput().rel_failed(failed);
        }
    }

    /// Whether a mouse button going down or up on HID (the relative report's collection) must wait
    /// for the absolute move written just before it — an `m`, or a point move of `r`; if so, it is
    /// put at the head of the queue for a moment (`true`) and the worker brings it back here then.
    /// The move's report 4 is another collection — to Windows another mouse, read on its own — so a
    /// button written right behind it may reach Windows first and click where the cursor was. It
    /// waits until `GetCursorPos` shows the move (within [`ORDER_NEAR_PX`]), at most
    /// [`ORDER_WAIT_MAX`] after the move was written; whatever comes after it waits behind it in
    /// order, moves too. Never on the caller's thread: the queue's worker waits. A button long after
    /// the move, or one when the cursor is already there, goes at once; so does one when the cursor
    /// cannot be read, or while the queue is being sent at once.
    fn wait_for_position(&mut self, event: &InputMessage, now: Instant) -> OrderWait {
        let Some(unseen) = self.unseen else {
            return OrderWait::Go;
        };
        if let Some(steps) = unseen.place {
            return self.wait_for_placement(event, unseen, steps, now);
        }
        let age = now.saturating_duration_since(unseen.at);
        let cursor = match self.host.cursor_pos() {
            Ok(cursor) => cursor,
            Err(error) => {
                if self.order_blind_said {
                    tracing::trace!(
                        %error,
                        "button after an absolute move: the cursor is unreadable; not waiting"
                    );
                } else {
                    self.order_blind_said = true;
                    tracing::debug!(
                        %error,
                        "button after an absolute move: the cursor is unreadable, so the button \
                         goes without waiting for the move to show (said once; further ones at \
                         trace)"
                    );
                }
                self.finish_order_wait(now, false);
                return OrderWait::Go;
            }
        };
        let there = (cursor.0 - unseen.px).abs() <= ORDER_NEAR_PX
            && (cursor.1 - unseen.py).abs() <= ORDER_NEAR_PX;
        if there {
            tracing::trace!(
                age_us = age.as_micros(),
                waited = self.order_wait_since.is_some(),
                "button after an absolute move: the cursor is there; it goes"
            );
            self.finish_order_wait(now, false);
            return OrderWait::Go;
        }
        if age >= ORDER_WAIT_MAX {
            match self.order_wait_since {
                Some(since) => tracing::debug!(
                    waited_ms = %format!("{:.1}", now.saturating_duration_since(since).as_secs_f64() * 1000.0),
                    move_age_ms = %format!("{:.1}", age.as_secs_f64() * 1000.0),
                    px = unseen.px,
                    py = unseen.py,
                    cursor_x = cursor.0,
                    cursor_y = cursor.1,
                    "button after an absolute move: the cursor did not show the move in time; \
                     the button goes anyway (a clipped cursor, the PC's own mouse, another \
                     desktop?)"
                ),
                // It came long after the move: that one has shown, or never will (the PC's own
                // mouse moved the cursor since). Not a wait.
                None => tracing::trace!(
                    move_age_ms = %format!("{:.1}", age.as_secs_f64() * 1000.0),
                    "button long after an absolute move, the cursor elsewhere; it goes"
                ),
            }
            let timed_out = self.order_wait_since.is_some();
            self.finish_order_wait(now, timed_out);
            return OrderWait::Go;
        }
        if !self.defer_taps {
            // The queue is being sent at once (`flush_unpaced`): nothing may wait.
            tracing::trace!(
                "button after an absolute move: the queue is sent at once; not waiting"
            );
            self.finish_order_wait(now, false);
            return OrderWait::Go;
        }
        let first = self.order_wait_since.is_none();
        let since = *self.order_wait_since.get_or_insert(now);
        let at = (now + ORDER_POLL).min(unseen.at + ORDER_WAIT_MAX);
        tracing::trace!(
            first,
            move_age_us = age.as_micros(),
            waited_us = now.saturating_duration_since(since).as_micros(),
            px = unseen.px,
            py = unseen.py,
            cursor_x = cursor.0,
            cursor_y = cursor.1,
            "button after an absolute move waits for it to show"
        );
        self.typist.wait_front(event.clone(), at, now);
        OrderWait::Queued
    }

    /// The same for the left button in the absolute report, going down or up right after an exact move
    /// in relative ones: now those are the other mouse, and the button could overtake them. It waits
    /// out the settling time after the last ([`HID_SETTLES`]) at the head of the queue (`true`); not
    /// after a move of the camera's, which has no place to click at, nor while the queue is sent at once.
    /// Nor does a press here that waits for the same move in either report ([`Self::waits_to_settle`]).
    /// Counted for the device's account only ([`LeftPresses`]).
    fn wait_for_relative(&mut self, event: &InputMessage, now: Instant) -> bool {
        let settled = self.relative_at.map(|at| at + HID_SETTLES);
        let Some(settled) = settled.filter(|&at| at > now && self.defer_taps) else {
            return false;
        };
        if settles_in(&self.typist.own, event, self.host.desk()).is_some() {
            return false;
        }
        self.state.lefts.waited += 1;
        self.typist.wait_unsaid(event.clone(), settled, now);
        true
    }

    /// The other way round, in a session something is kept from: a move right behind a left press in the
    /// absolute report could overtake it, and the press would land where nobody judged it. The move waits
    /// out the settling time after the press at the head of the queue (`true`), by whichever path it goes.
    /// In a queue sent at once nothing may wait, and it goes nowhere; what presses right behind it was
    /// meant for where it led, and is dropped as behind a move that went. Counted as
    /// [`Self::wait_for_relative`] is.
    fn waits_for_left(&mut self, event: &InputMessage, now: Instant) -> bool {
        let (InputMessage::Move { .. } | InputMessage::Rel { .. }) = event else {
            return false;
        };
        let Some(pressed) = self.state.absolute_pressed_at else {
            return false;
        };
        let now = self.host.now().max(now);
        let settled = pressed + HID_SETTLES;
        if settled <= now || !self.typist.own.applies() {
            return false;
        }
        if !self.defer_taps {
            self.state.lefts.moves_dropped += 1;
            self.state.motion.sent(now, HID_SETTLES);
            return true;
        }
        self.state.lefts.moves_waited += 1;
        // Not on the cursor yet, as a move that waits behind other input.
        if let InputMessage::Rel { s: Some(s), .. } = event {
            if self.typist.replaying.is_none() {
                self.host.sendinput().rel_queued(*s, now);
            }
        }
        self.typist.wait_unsaid(event.clone(), settled, now);
        true
    }

    /// [`Self::wait_for_position`] after a HID placement on a monitor other than the primary: the
    /// placement's closed loop, worked at the head of the queue by its worker (never on the
    /// caller's thread). Each look asks the planner whether the cursor is on the pixel yet (within
    /// [`crate::cursor_sync::CursorSync::place_tolerance`]); while a step is still showing it looks
    /// again in [`ORDER_POLL`], else it writes the next step — at most [`PLACE_MAX_STEPS`] in all
    /// and [`PLACE_MAX_WAIT`] from the first. There: the button goes (a placement that needed more
    /// than its first step is said at `debug` with its steps and error). Not there within the
    /// bounds, the cursor unreadable, or the queue sent at once (nothing may wait): the press is
    /// refused (`warn`, throttled) and the cursor is left where it is.
    fn wait_for_placement(
        &mut self,
        event: &InputMessage,
        unseen: Unseen,
        steps: u32,
        now: Instant,
    ) -> OrderWait {
        let age = now.saturating_duration_since(unseen.at);
        let in_time = age < PLACE_MAX_WAIT && self.defer_taps;
        let may_step = in_time && steps < PLACE_MAX_STEPS;
        let target = (unseen.px, unseen.py);
        let look = self.host.sendinput().place(target, may_step, now);
        // A press does not go; a release goes all the same (`Self::release_held`): nothing may stay
        // down.
        let outcome = if matches!(event, InputMessage::Down { .. }) {
            "the press is refused"
        } else {
            "the release goes where the cursor is"
        };
        let give_up = |why: &str, error: Option<(i32, i32)>| {
            if let Some(suppressed) = PLACE_WARN.should_warn() {
                tracing::warn!(
                    px = target.0,
                    py = target.1,
                    steps,
                    error = ?error,
                    waited_ms = %format!("{:.1}", age.as_secs_f64() * 1000.0),
                    suppressed,
                    "placement on another monitor did not converge ({why}): {outcome}; the cursor \
                     is left where it is"
                );
            }
        };
        match look {
            Placement::There { error } => {
                if steps > 1 || self.order_wait_since.is_some() {
                    tracing::debug!(
                        px = target.0,
                        py = target.1,
                        steps,
                        error = ?error,
                        waited_ms = %format!("{:.1}", age.as_secs_f64() * 1000.0),
                        "placement on another monitor: the cursor is there; the button goes"
                    );
                }
                self.finish_order_wait(now, false);
                OrderWait::Go
            }
            Placement::Off {
                step: Some((cx, cy)),
                ..
            } => {
                if let Err(error) = self.state.movement(cx, cy) {
                    self.host
                        .sendinput()
                        .rel_failed("the HID placement's report failed");
                    give_up("a step's report failed", None);
                    tracing::debug!(%error, "placement on another monitor: a step's report failed");
                    self.finish_order_wait(now, true);
                    return OrderWait::Refuse;
                }
                self.unseen = Some(Unseen {
                    place: Some(steps + 1),
                    ..unseen
                });
                self.queue_placement_look(event, unseen.at, now);
                OrderWait::Queued
            }
            Placement::InFlight if in_time => {
                self.queue_placement_look(event, unseen.at, now);
                OrderWait::Queued
            }
            Placement::InFlight => {
                give_up(
                    if self.defer_taps {
                        "a step did not show in time"
                    } else {
                        "the queue is sent at once"
                    },
                    None,
                );
                self.finish_order_wait(now, true);
                OrderWait::Refuse
            }
            Placement::Off { error, step: None } => {
                give_up(
                    if !self.defer_taps {
                        "the queue is sent at once"
                    } else if steps >= PLACE_MAX_STEPS {
                        "the most steps were sent"
                    } else if !in_time {
                        "its time is up"
                    } else {
                        "no whole count gets nearer"
                    },
                    Some(error),
                );
                self.finish_order_wait(now, true);
                OrderWait::Refuse
            }
            Placement::Unreadable => {
                give_up("the cursor is unreadable", None);
                self.finish_order_wait(now, true);
                OrderWait::Refuse
            }
        }
    }

    /// The button waits at the head of the queue for the placement's next look.
    fn queue_placement_look(&mut self, event: &InputMessage, first: Instant, now: Instant) {
        self.order_wait_since.get_or_insert(now);
        let at = (now + ORDER_POLL).min(first + PLACE_MAX_WAIT).max(now);
        self.typist.wait_front(event.clone(), at, now);
    }

    /// The button stops waiting for the absolute move (it showed, the time is up, or the cursor
    /// could not be read): forget the move, and count the wait if there was one.
    fn finish_order_wait(&mut self, now: Instant, timed_out: bool) {
        self.unseen = None;
        if let Some(since) = self.order_wait_since.take() {
            self.host.sendinput().order_waited(
                now.saturating_duration_since(since),
                timed_out,
                now,
            );
        }
    }

    /// The pixel of the HID placement on another monitor on its way, if one is: a press now lands
    /// there or not at all (what the guard of AFKLink's own windows judges a press at).
    fn placement_target(&self) -> Option<(i32, i32)> {
        self.unseen
            .filter(|u| u.place.is_some())
            .map(|u| (u.px, u.py))
    }

    /// A HID placement on another monitor is on its way, a press would wait for it.
    fn placement_pending(&self) -> bool {
        self.placement_target().is_some()
    }

    /// The pending placement ends without a press waiting for it (a later move took its place, or
    /// a press that cannot wait for it): forgotten, so no later press is taken to it, and nothing
    /// judged where it was going.
    fn cancel_placement(&mut self, why: &'static str) {
        if self.placement_pending() {
            self.unseen = None;
            tracing::trace!(why, "HID router: the pending placement is cancelled");
        }
    }

    /// The absolute move and a button waiting for it are forgotten with what was queued (`ra`, a
    /// blocked desktop, a failure): the button was dropped with the queue.
    fn forget_order_wait(&mut self) {
        self.unseen = None;
        if self.order_wait_since.take().is_some() {
            tracing::trace!("a button waiting for an absolute move was dropped with the queue");
        }
    }

    /// A move on HID, as the cursor-sync planner decides it (`crate::cursor_sync`): the camera's
    /// relative counts exactly as before, an absolute report onto the target, or exact relative
    /// counts.
    fn relative(&mut self, event: RelEvent, now: Instant) -> Result<()> {
        let hid_held = self.state.mouse.buttons() != 0;
        let plan = self.host.sendinput().plan_rel(event, hid_held, now);
        // For a press the button watch looks at: the moves made while it is held, by kind.
        match plan {
            Plan::Camera => self.watch.moved(false),
            Plan::Relative { .. } | Plan::Place { .. } => self.watch.moved(true),
            Plan::Absolute { .. } | Plan::Desktop { .. } | Plan::Nothing => {}
        }
        // Any move but a new placement ends a pending one (`Plan::Place` replaces it below).
        if !matches!(plan, Plan::Place { .. }) {
            self.cancel_placement("a later move");
        }
        match plan {
            Plan::Camera => {
                // The picture's screen: the primary as always, or the active monitor's size.
                let (width, height) = match self.monitor {
                    Some(m) => (m.width, m.height),
                    None => self.host.screen_size(),
                };
                self.relative_at = None;
                self.state.relative(event.dx, event.dy, width, height)
            }
            // A point move onto another monitor: relative steps, closed on the cursor before a
            // click right after it goes (the desktop game mode's press is a point move, then `d`).
            Plan::Place { cx, cy, px, py } => self.write_placement((cx, cy), (px, py), now),
            // Planned for `SendInput` only: the absolute report cannot reach another monitor.
            Plan::Desktop { .. } => {
                if cfg!(debug_assertions) {
                    unreachable!("an absolute move on another monitor planned for HID");
                }
                self.host
                    .sendinput()
                    .rel_failed("an absolute move on another monitor reached the HID path");
                bail!("an absolute move on another monitor cannot go by HID")
            }
            Plan::Absolute {
                px,
                py,
                width,
                height,
            } => {
                // A click right after it waits for it, as after an `m` (the desktop game mode's
                // press is a point move, then `d`).
                let result = self.state.absolute(px, py, width, height);
                self.absolute_written(&result, (px, py), now, "the HID absolute report failed");
                result
            }
            Plan::Relative { cx, cy } => {
                let result = self.state.movement(cx, cy);
                if (cx, cy) != (0, 0) {
                    self.relative_at = Some(self.host.now().max(now));
                }
                if result.is_err() {
                    self.host
                        .sendinput()
                        .rel_failed("the HID relative report failed");
                }
                result
            }
            Plan::Nothing => Ok(()),
        }
    }

    /// Release a key or button held on HID — but not sooner than [`typing::TAP_MIN_HOLD`] after its press:
    /// a phone's tap sends the down and the up back to back, and a game that polls once a frame
    /// would never see it. Such a release waits at the head of the queue, so everything after it —
    /// the next key, a click, and a move too — waits behind it. A button's release right after an
    /// absolute move (an `m`, a point move) also waits for it to show ([`Self::wait_for_position`]).
    fn release_held(&mut self, press: Press, event: &InputMessage, now: Instant) -> Result<()> {
        if let Some(&pressed) = self.pressed_at.get(&press) {
            let at = pressed.release_at();
            if at > now && self.defer_taps {
                if self.typist.following.is_none() && !typing::bare_key(event) {
                    self.tap_deferrals += 1;
                    tracing::trace!(
                        button = matches!(press, Press::Button(_)),
                        held_ms = pressed.elapsed(now).as_millis(),
                        wait_ms = at.saturating_duration_since(now).as_millis(),
                        deferred = self.tap_deferrals,
                        "HID release deferred: a tap shorter than the minimum hold"
                    );
                }
                self.typist
                    .defer_front(event.clone(), at, now, pressed.elapsed(now));
                return Ok(());
            }
        }
        // A drag's end right after its last `m`: the button comes up where the `m` put the cursor.
        // A release refused by a placement that did not converge goes all the same: nothing may
        // stay down.
        if matches!(press, Press::Button(_))
            && self.wait_for_position(event, now) == OrderWait::Queued
        {
            return Ok(());
        }
        if press == Press::Button(0)
            && self.state.on_absolute() != 0
            && self.wait_for_relative(event, now)
        {
            return Ok(());
        }
        self.pressed_at.remove(&press);
        match press {
            Press::Key(k) => self.state.key(k, false),
            Press::Button(b) => self.hid_button(b, false, now),
        }
    }

    /// Work the queue: everything due by `now`, after the button watch's due looks (which may queue
    /// a re-send). Returns when the next step is due — the queue's or the watch's — or `None` when the
    /// queue is empty and nothing is watched. Nothing is sent without a fresh look at the desktop
    /// first.
    fn step(&mut self, now: Instant) -> Option<Instant> {
        self.watch_step(now);
        let queue = self.step_queue(now);
        match (queue, self.watch.due()) {
            (Some(queue), Some(watch)) => Some(queue.min(watch)),
            (queue, watch) => queue.or(watch),
        }
    }

    /// [`Self::step`]'s queue: everything due by `now`, or [`STEP_MOST`] of it; when its next step is due
    /// (now, with more of it due), or `None` when it is empty.
    fn step_queue(&mut self, now: Instant) -> Option<Instant> {
        let began = self.host.now().max(now);
        loop {
            // Every write takes time: a burst's later holds and waits count from the clock as it is.
            let now = self.host.now().max(now);
            // A write that failed on the event before ends the replay: a press must not go out without
            // the release behind it, and none may stay down after the last.
            self.recover();
            // Between two events only: each goes whole, with what is noted of it. Not said: a line
            // here would tell of keys that wait for a language, and the moment.
            if now - began >= STEP_MOST && self.typist.has_work() {
                return Some(now);
            }
            // What waited for a window's layout is for that window alone: a password must not go on
            // in the one that took the front.
            if self.typist.has_work()
                && self
                    .typist
                    .following
                    .is_some_and(|window| self.host.keyboard().top_level() != Some(window))
            {
                self.drop_and_release("the window lost the front while keys waited for its layout");
            }
            if self.typist.has_work()
                && self
                    .typist
                    .for_language
                    .is_some_and(|place| !place.holds(self.host.keyboard()))
            {
                self.drop_and_release("another field has the focus while keys waited");
            }
            if self.typist.has_work()
                && self.typist.for_language.is_some()
                && !self.release_first()
                && self.typist.awaiting
            {
                if !self.unattended_allowed(now) {
                    continue;
                }
                if let Some(at) = self.await_language(now) {
                    return Some(at);
                }
            }
            match self.typist.next(now) {
                typing::Next::Empty => {
                    // Wheels are held only while text is queued; one left over goes now.
                    self.release_held_wheels(now);
                    self.typist.idle();
                    return None;
                }
                typing::Next::Wait(at) => return Some(at),
                typing::Next::Event => {
                    if !self.unattended_allowed(now) {
                        continue;
                    }
                    if let Some(typing::Job::Event {
                        event,
                        arrived,
                        own,
                        ..
                    }) = self.typist.pop()
                    {
                        self.typist.own = own;
                        self.typist.replaying = Some(arrived);
                        let modifiers = self.state.held.modifiers;
                        let fresh = self.is_fresh_key(&event);
                        // Asked before it goes: a key kept back ends the burst.
                        let typing = self.typist.typing();
                        let result = self.execute(&event, now);
                        // One that went back to wait has taken it along.
                        if self.typist.replaying.is_some() {
                            // The write may have taken long.
                            let sent = self.host.now().max(now);
                            self.typist.gone(&event, fresh, modifiers, sent);
                        }
                        self.typist.note_lag(now, typing);
                        if let Err(error) = result {
                            note_rejected(&error);
                        }
                    }
                }
                typing::Next::Text => {
                    if let Some(at) = self.step_text(now) {
                        return Some(at);
                    }
                }
            }
        }
    }

    /// Send the wheels that waited for the typing's modifiers, in order.
    fn release_held_wheels(&mut self, now: Instant) {
        if self.typist.held_wheels.is_empty() || !self.unattended_allowed(now) {
            return;
        }
        let wheels = std::mem::take(&mut self.typist.held_wheels);
        tracing::trace!(
            wheels = wheels.len(),
            "held wheels sent: the typing's modifiers are up"
        );
        for (wheel, own) in wheels {
            self.typist.own = own;
            if let Err(error) = self.execute(&wheel, now) {
                note_rejected(&error);
            }
        }
    }

    /// One step of the text at the head of the queue: when to come back, or `None` to look at the
    /// queue again.
    fn step_text(&mut self, now: Instant) -> Option<Instant> {
        // A write that failed since the last step (a move between two typed keys) stops typing.
        self.recover();
        // Game-only mode: not a character into another window — the chat line is dropped, and
        // what the typing holds released.
        if !self.game_in_front() {
            if self.typist.has_work() {
                self.drop_and_release(
                    "game-only mode: the game's window lost the front while text was typed",
                );
            }
            return None;
        }
        let connections = lock(&self.typist.follow).connection_layouts();
        if !connections.is_empty() {
            self.typist.memory.connections = connections;
        }
        let Some(typing::Job::Text(job)) = self.typist.queue.front() else {
            return None;
        };
        let started = job.started();
        let gate = if self.broken {
            Gate::Unusable
        } else {
            // Afresh, not from the cache: the worker types unattended.
            match self.target_now(now) {
                Target::Allowed => Gate::Hid,
                // Not begun: the whole message by Unicode, which Windows gates on its own.
                Target::Unknown if !started => Gate::Unknown,
                target => {
                    // Blocked (the transition dropped and released already, unless the queue grew
                    // since), or unknown mid-message: nothing more is typed.
                    if self.typist.has_work() {
                        self.drop_and_release(if target == Target::Blocked {
                            "HID target blocked"
                        } else {
                            "HID target unknown while typing"
                        });
                    }
                    return None;
                }
            }
        };
        let yield_modifiers = !self.typist.held_wheels.is_empty();
        let Self {
            state,
            host,
            typist,
            ..
        } = self;
        let Some(typing::Job::Text(job)) = typist.queue.front_mut() else {
            return None;
        };
        let mut cx = typing::Cx {
            state,
            host,
            memory: &mut typist.memory,
            gate,
            hotkeys: typist.hotkeys.as_deref(),
            yield_modifiers,
        };
        match job.advance(now, &mut cx) {
            typing::Advance::Wait(at) => {
                if self.typist.queue.front().is_some_and(|job| match job {
                    typing::Job::Text(job) => job.clean(),
                    typing::Job::Event { .. } => true,
                }) {
                    self.release_held_wheels(now);
                }
                Some(at)
            }
            typing::Advance::Done => {
                if let Some(typing::Job::Text(job)) = self.typist.pop() {
                    if let Some((switch, taken)) = job.switch_outcome() {
                        let kb = self.host.keyboard();
                        let pressed = job.pressed();
                        lock(&self.typist.follow).hotkey_tried(kb, switch, taken, pressed, now);
                    } else if job.len() > 0 {
                        let done = self.host.now().max(now);
                        self.typist.finished(&job, done);
                    }
                }
                self.release_held_wheels(now);
                None
            }
            typing::Advance::Stopped(stop) => {
                if stop == typing::Stop::Target {
                    // Say the change (and release, for a blocked desktop) as any look would.
                    self.target_now(now);
                }
                if self.typist.has_work() {
                    self.drop_and_release(stop.reason());
                }
                None
            }
        }
    }

    /// Everything queued, at once and in order: text by Unicode (after restoring what typing holds),
    /// the rest routed as usual, releases not deferred. For when the worker cannot run (its thread
    /// did not start) or the queue is full. False: what was left was dropped and everything released,
    /// and the event that found the queue full goes nowhere either: keys waited for a window's layout,
    /// which may be in front no more, what is left was typed for another window or field, or a write
    /// failed.
    fn flush_unpaced(&mut self, now: Instant, why: &'static str) -> bool {
        if self.typist.following.is_some() {
            self.drop_and_release(why);
            return false;
        }
        tracing::warn!(
            why,
            queued = self.typist.queue.len(),
            "game text: everything queued is sent at once, text by Unicode"
        );
        self.defer_taps = false;
        // The event that found the queue full comes after it.
        let own = self.typist.own.clone();
        // Held wheels go right after the head (the text whose modifiers they waited for lets them
        // up first), before whatever was queued after them.
        let mut wheels = std::mem::take(&mut self.typist.held_wheels);
        loop {
            if self.flush_stopped(&mut wheels) {
                return false;
            }
            let Some(job) = self.typist.pop() else {
                break;
            };
            match job {
                typing::Job::Text(mut job) => {
                    let gate = if self.broken {
                        Gate::Unusable
                    } else {
                        Gate::Hid
                    };
                    let Self {
                        state,
                        host,
                        typist,
                        ..
                    } = self;
                    let sent = job.flush(&mut typing::Cx {
                        state,
                        host,
                        memory: &mut typist.memory,
                        gate,
                        hotkeys: typist.hotkeys.as_deref(),
                        yield_modifiers: false,
                    });
                    self.typist.finished(&job, self.host.now().max(now));
                    if let Err(stop) = sent {
                        self.typist.held_wheels.append(&mut wheels);
                        self.drop_and_release(stop.reason());
                        self.defer_taps = true;
                        return false;
                    }
                }
                typing::Job::Event { event, own, .. } => {
                    self.typist.own = own;
                    let modifiers = self.state.held.modifiers;
                    let fresh = self.is_fresh_key(&event);
                    if let Err(error) = self.execute(&event, now) {
                        note_rejected(&error);
                    }
                    let sent = self.host.now().max(now);
                    self.typist.gone(&event, fresh, modifiers, sent);
                }
            }
            self.send_wheels(&mut wheels, now);
        }
        self.send_wheels(&mut wheels, now);
        if self.flush_stopped(&mut wheels) {
            return false;
        }
        self.defer_taps = true;
        self.typist.idle();
        self.typist.own = own;
        true
    }

    /// Nothing more of a queue sent at once goes, `wheels` included: a write failed, the game's window
    /// lost the front, or what is next was typed for a window or field that is not there yet.
    fn flush_stopped(
        &mut self,
        wheels: &mut std::collections::VecDeque<(InputMessage, Own)>,
    ) -> bool {
        let now = self.host.now();
        let mut pause = None;
        let why = if !self.broken && self.state.failed {
            "a driver write failed while the queue was sent at once"
        } else if !self.game_in_front() {
            "game-only mode: the game's window lost the front while the queue was sent at once"
        } else if self.typist.leads_elsewhere(now) {
            pause = Some(self.typist.pause());
            "the queue is sent at once, and what is left was typed for another window or field"
        } else {
            return false;
        };
        self.typist.held_wheels.append(wheels);
        self.drop_and_release(why);
        if let Some(pause) = pause {
            self.typist.pause_goes_on(pause);
        }
        self.defer_taps = true;
        true
    }

    /// Up to the first failed write.
    fn send_wheels(
        &mut self,
        wheels: &mut std::collections::VecDeque<(InputMessage, Own)>,
        now: Instant,
    ) {
        while self.broken || !self.state.failed {
            let Some((wheel, own)) = wheels.pop_front() else {
                return;
            };
            self.typist.own = own;
            if let Err(error) = self.execute(&wheel, now) {
                note_rejected(&error);
            }
        }
    }

    /// An activation click of game-only mode (`game_guard::Activation`) through the driver, at once
    /// on the caller's thread: the absolute report onto `px`, `py` of the `width`×`height` primary
    /// monitor, then — only once `GetCursorPos` shows exactly that pixel, within [`ORDER_WAIT_MAX`]
    /// of a monotonic deadline — `button` down and up, by the usual reports. Nothing queued,
    /// nothing held and HID allowed on this desktop, or no click; a device that is unusable makes
    /// none ([`DEVICE_UNUSABLE`]: the caller clicks by `SendInput`). A report that fails goes
    /// through the usual recovery ([`Self::recover`]) and the click stops. `Err`: why no click.
    #[cfg_attr(not(windows), allow(dead_code))]
    fn activation_click(
        &mut self,
        button: u8,
        (px, py): (i32, i32),
        (width, height): (i32, i32),
        now: Instant,
    ) -> Result<(), String> {
        // A button a failed write may have left down in one mouse report must not be pressed in the other.
        self.recover();
        if self.broken {
            return Err(DEVICE_UNUSABLE.to_owned());
        }
        if self.typist.has_work() {
            return Err("input is queued on the device".to_owned());
        }
        if self.state.mouse.buttons() != 0 {
            return Err("a mouse button is held on the device".to_owned());
        }
        if self.target_now(now) != Target::Allowed {
            return Err("the driver may not drive this desktop now".to_owned());
        }
        // A motion still on its way would carry the click off its pixel.
        let press = InputMessage::Down { b: button };
        if let Some(left) = settles_in(&self.typist.own, &press, self.host.desk()) {
            self.host.pause(left);
        }
        if let Err(error) = self.state.position(px, py, width, height) {
            self.recover();
            return Err(format!("the absolute report failed ({error})"));
        }
        let deadline = self.host.now() + ORDER_WAIT_MAX;
        loop {
            let cursor = self.host.cursor_pos();
            if cursor == Ok((px, py)) {
                break;
            }
            let at = self.host.now();
            if at >= deadline {
                return Err(match cursor {
                    Ok((cx, cy)) => format!(
                        "the cursor did not show {px},{py} within {} ms (it is at {cx},{cy})",
                        ORDER_WAIT_MAX.as_millis()
                    ),
                    Err(e) => format!("the cursor is unreadable ({e})"),
                });
            }
            self.host.pause(ORDER_POLL.min(deadline - at));
        }
        may_land(&self.typist.own, &press, self.host.desk(), Some((px, py))).map_err(no_click)?;
        let clicked = self
            .state
            .button(button, true)
            .and_then(|()| self.state.button(button, false));
        if let Err(error) = clicked {
            let buttons = self.state.mouse.buttons();
            self.recover();
            return Err(format!(
                "a button report failed ({error}); the usual recovery ran (buttons held before \
                 it: {buttons:#04b}, after: {:#04b}, device unusable: {})",
                self.state.mouse.buttons(),
                self.broken
            ));
        }
        Ok(())
    }

    /// `ra`, `release_all`, the session's end: drop what is queued (counted) and release everything
    /// held on both paths.
    fn release_all(&mut self) {
        self.release_device();
        self.host.sendinput().release_all();
    }

    /// The same of what goes by the driver alone.
    fn release_device(&mut self) {
        self.typist.drop_all("release_all");
        self.pressed_at.clear();
        self.forget_order_wait();
        // Not a release the button watch judges (a neutral report, maybe the session's end): its
        // watches end, and nothing is re-sent after it.
        self.watch.reset("release_all");
        let buttons = self.state.mouse.buttons();
        tracing::trace!("FakerInput release requested");
        if let Err(error) = self.release_hid() {
            tracing::warn!(%error, "FakerInput release_all failed; retaining pending releases");
        }
        self.tell_buttons(buttons);
    }
}

/// The agent's host: this PC's desktop, its SendInput path and its keyboard layouts.
#[cfg(windows)]
struct System {
    sendinput: SendInputInjector,
    desk: SystemDesk,
    keyboard: layouts::WinKeyboard,
}

#[cfg(windows)]
impl Host for System {
    fn evaluate_target(&mut self) -> TargetEval {
        platform::evaluate_target()
    }

    fn screen_size(&mut self) -> (i32, i32) {
        platform::screen_size()
    }

    fn cursor_pos(&mut self) -> Result<(i32, i32), String> {
        platform::cursor_pos()
    }

    fn foreground(&mut self) -> usize {
        // SAFETY: plain call.
        unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() }.0 as usize
    }

    fn now(&mut self) -> Instant {
        Instant::now()
    }

    fn sendinput(&self) -> &dyn SendInputPath {
        &self.sendinput
    }

    fn desk(&mut self) -> &mut dyn Desk {
        &mut self.desk
    }

    fn keyboard(&mut self) -> &mut dyn Keyboard {
        &mut self.keyboard
    }

    fn pause(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }

    fn cursor_look(&mut self) -> Result<CursorLook, String> {
        use super::cursor_sync::CursorWorld;
        super::cursor_sync::system::SystemCursor.look()
    }

    fn button_probe(&mut self, game: usize, detail: bool) -> ButtonProbe {
        platform::button_probe(game, detail)
    }
}

#[cfg(windows)]
type Runtime = HidRuntime<platform::Device, System>;

/// What the injector and its typing worker share.
#[cfg(windows)]
struct Shared {
    rt: Mutex<Runtime>,
    /// Wakes the worker when the queue changes.
    wake: Condvar,
}

/// An open FakerInput device with HID⇄SendInput routing (see the module docs).
///
/// Held as `Some` inside [`SessionInputBackend`] while a session batch keeps the device open, and
/// also used standalone by the manual acceptance test and the click probe. Unrepresentable keys and
/// committed IME text take the shared SendInput fallback, and so does the desktop wheel wherever
/// SendInput reaches (not in game-only mode, nor to an elevated window). Game text is
/// typed by a worker thread that lives only while something is queued; the same worker sends a
/// button that waits for the absolute move before it to show, and in game-only mode looks at the
/// cursor after each button change for the button watch (it lives while that watches anything).
#[cfg(windows)]
pub struct FakerInputInjector {
    shared: Arc<Shared>,
    /// For the cursor, which is read thirty times a second and must not wait behind a report.
    fallback: SendInputInjector,
    /// The last typing worker started, joined when the injector goes so no thread outlives it.
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
}

#[cfg(windows)]
impl FakerInputInjector {
    /// Open the device with a private SendInput fallback. Used by the manual acceptance test.
    pub fn connect() -> Result<Option<Self>> {
        Self::connect_with(SendInputInjector::new(), Arc::default(), Arc::default())
    }

    /// Open the device, sharing `fallback` with the selector so the HID path and the SendInput path
    /// keep one held-key ledger between them.
    fn connect_with(
        fallback: SendInputInjector,
        follow: Arc<Mutex<Follow>>,
        queue_lag: Arc<AtomicU64>,
    ) -> Result<Option<Self>> {
        Ok(platform::Device::open()?.map(|device| {
            let host = System {
                sendinput: fallback.clone(),
                desk: fallback.desk(),
                keyboard: layouts::WinKeyboard,
            };
            let mut state = State::new(device);
            state.motion = fallback.motion();
            let build = language::system::windows_build();
            state.left_dropped_after_typing = drops_left_after_typing(build);
            tracing::debug!(
                ?build,
                rule = state.left_dropped_after_typing,
                "left button: whether this Windows drops it in the relative report after typing keys, \
                 and it goes in the absolute one then"
            );
            let mut rt = HidRuntime::new(state, host);
            rt.typist.follow = follow;
            rt.typist.hotkeys = fallback.hotkeys();
            rt.typist.lag_max_ms = queue_lag;
            Self {
                shared: Arc::new(Shared {
                    rt: Mutex::new(rt),
                    wake: Condvar::new(),
                }),
                fallback,
                worker: Mutex::new(None),
            }
        }))
    }

    /// What the worker follows: the queue's changes and the button watch's.
    fn changes(rt: &Runtime) -> (u64, u64) {
        (rt.typist.changes, rt.watch.changes())
    }

    /// After the runtime took an event: a changed queue or a new button watch wakes the worker, and
    /// work — something queued, or watched — with no worker starts one.
    fn after(&self, rt: &mut Runtime, before: (u64, u64)) {
        if Self::changes(rt) == before {
            return;
        }
        if (rt.typist.has_work() || rt.watch.due().is_some()) && !rt.worker_running {
            self.start_worker(rt);
        }
        self.shared.wake.notify_all();
    }

    fn start_worker(&self, rt: &mut Runtime) {
        let shared = Arc::clone(&self.shared);
        // Spawned under the runtime's lock: the thread's first act is to take it, so it starts only
        // after this event is fully recorded.
        match std::thread::Builder::new()
            .name("afklink-typing".into())
            .spawn(move || type_queued(&shared))
        {
            Ok(handle) => {
                rt.worker_running = true;
                if !rt.typist.unsaid() {
                    tracing::trace!("typing worker started");
                }
                let previous = lock(&self.worker).replace(handle);
                if let Some(previous) = previous {
                    // It cleared the flag as its last act under the runtime's lock, which it has
                    // let go since (we hold it): it is only finishing, and needs no lock of ours.
                    if previous.join().is_err() {
                        tracing::warn!("the previous typing worker had panicked");
                    }
                }
            }
            Err(error) => {
                tracing::warn!(%error, "game text: the typing thread did not start");
                if rt.typist.has_work() {
                    rt.flush_unpaced(Instant::now(), "the typing thread did not start");
                }
                // Nobody would look for the button watch: it ends.
                rt.watch.reset("the typing thread did not start");
            }
        }
    }
}

/// The typing worker: works the queue and the button watch's looks, sleeping until its next step is
/// due, and exits when the queue is empty and nothing is watched. Its sleep releases the lock, so
/// input keeps flowing between steps.
#[cfg(windows)]
fn type_queued(shared: &Shared) {
    let _exit = WorkerExit(shared);
    work_queue(&shared.rt, &shared.wake);
}

/// [`type_queued`]'s loop.
#[cfg(any(windows, test))]
fn work_queue<D: Driver, H: Host>(shared: &Mutex<HidRuntime<D, H>>, wake: &Condvar) {
    let mut rt = lock(shared);
    let quiet = rt.typist.unsaid();
    loop {
        let Some(due) = rt.step(Instant::now()) else {
            rt.worker_running = false;
            if !quiet {
                tracing::trace!("typing worker exits: nothing queued");
            }
            return;
        };
        let now = Instant::now();
        if due > now {
            // Woken early by any change (a new event, a release): the next step looks again.
            rt = match wake.wait_timeout(rt, due - now) {
                Ok((guard, _)) => guard,
                Err(poisoned) => poisoned.into_inner().0,
            };
        } else {
            // More is due. The mutex is not fair: taken again at once it would go past whoever waits
            // for it (a release of everything), so it stays free while this thread sleeps.
            drop(rt);
            std::thread::sleep(STEP_PAUSE);
            rt = lock(shared);
        }
    }
}

/// If the worker panics, nothing typed may stay down and nothing may wait forever behind it.
#[cfg(windows)]
struct WorkerExit<'a>(&'a Shared);

#[cfg(windows)]
impl Drop for WorkerExit<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let mut rt = lock(&self.0.rt);
            rt.worker_running = false;
            tracing::error!(
                "the typing worker panicked: what it had queued is dropped and held input released"
            );
            rt.release_all();
        }
    }
}

#[cfg(windows)]
impl FakerInputInjector {
    /// An activation click through the driver ([`HidRuntime::activation_click`]), under the
    /// router's lock.
    pub(crate) fn activation_click(
        &self,
        button: u8,
        pixel: (i32, i32),
        screen: (i32, i32),
        own: Own,
    ) -> Result<(), String> {
        let mut rt = lock(&self.shared.rt);
        rt.kept_by(own);
        let changes = Self::changes(&rt);
        let result = rt.activation_click(button, pixel, screen, Instant::now());
        self.after(&mut rt, changes);
        result
    }

    /// The pixel of the HID placement on another monitor on its way, if one is
    /// ([`HidRuntime::placement_target`]), under the router's lock.
    fn placement_target(&self) -> Option<(i32, i32)> {
        lock(&self.shared.rt).placement_target()
    }

    /// One event, with where the typing worker may send what it queues ([`QueueGate`]): in
    /// game-only mode, game text and the input queued behind it go only while the game's window
    /// has the front.
    pub(crate) fn inject_confined(
        &self,
        event: &InputMessage,
        gate: QueueGate,
        monitor: Option<Space>,
        own: Own,
    ) -> Result<()> {
        if matches!(event, InputMessage::ReleaseAll) {
            self.release_all();
            return Ok(());
        }
        let mut rt = lock(&self.shared.rt);
        rt.confine_to(gate);
        rt.set_monitor(monitor);
        rt.kept_by(own);
        let changes = Self::changes(&rt);
        let result = rt.admit(event, Instant::now());
        if let Err(error) = &result {
            note_rejected(error);
        }
        self.after(&mut rt, changes);
        result
    }
}

#[cfg(windows)]
impl InputInjector for FakerInputInjector {
    fn inject(&self, event: &InputMessage) -> Result<()> {
        if matches!(event, InputMessage::ReleaseAll) {
            self.release_all();
            return Ok(());
        }
        let mut rt = lock(&self.shared.rt);
        rt.kept_by(Own::default());
        let changes = Self::changes(&rt);
        let result = rt.admit(event, Instant::now());
        if let Err(error) = &result {
            note_rejected(error);
        }
        self.after(&mut rt, changes);
        result
    }

    fn release_all(&self) {
        let mut rt = lock(&self.shared.rt);
        rt.release_all();
        drop(rt);
        // A worker, if one runs, finds the queue empty and exits.
        self.shared.wake.notify_all();
    }

    fn cursor(&self) -> Option<CursorSample> {
        self.fallback.cursor()
    }

    fn cursor_shape(&self, sample: &CursorSample) -> Option<CursorShape> {
        InputInjector::cursor_shape(&self.fallback, sample)
    }
}

#[cfg(windows)]
impl Drop for FakerInputInjector {
    fn drop(&mut self) {
        // Not what `SendInput` holds: its book is the whole program's, and a driver that closes late
        // would let go of the keys of the session after. Who closes one releases that path himself.
        lock(&self.shared.rt).release_device();
        self.shared.wake.notify_all();
        // The worker exits as soon as it sees the empty queue; wait for it, so no thread — and no
        // reference to the device — outlives the injector.
        let handle = lock(&self.worker).take();
        if let Some(handle) = handle {
            if handle.join().is_err() {
                tracing::warn!("the typing worker had panicked");
            }
        }
        // The device's open period was the session (or the batch of sessions): its button watch's
        // account, and the left button's.
        let mut rt = lock(&self.shared.rt);
        rt.watch.account("the device closes");
        rt.state.lefts.say("the device closes");
    }
}

/// The process-wide injector: it opens the FakerInput device only while a session is live and
/// chooses the backend per session (see the module docs and `create_input_injector`). It also keeps
/// the reach watch (`crate::reach`): every fresh press either path takes, and whether it got to the
/// window in front — through the driver always; by `SendInput`, unless that window runs elevated and
/// the agent does not.
#[cfg(windows)]
pub struct SessionInputBackend {
    /// Shared with the open device's [`FakerInputInjector`] so both keep one SendInput ledger, and
    /// used directly when no device is open.
    fallback: SendInputInjector,
    hid: Mutex<HidSlot>,
    /// Game-only mode's policy (`crate::game_guard`), asked for every event before either path
    /// sees it. Locked after `hid`, never before.
    guard: Mutex<GameGuard>,
    /// Whether the viewer's presses reach the window in front (`crate::reach`): told of every fresh
    /// press either path takes, read by [`InputInjector::input_reach`]. Locked after `hid` (and
    /// never with `guard`), never before.
    reach: Mutex<ReachWatch>,
    /// Whether the device is open and the layout counts, as [`InputInjector::input_reach`] last
    /// read them.
    open_seen: LastRead<bool>,
    layout_seen: LastRead<Option<LayoutFollowCounts>>,
    /// The line for a key message whose code neither path maps ([`Self::inject_scoped`]): a flood of
    /// them is not a line each. Locked alone, before any other lock.
    unmapped: Mutex<crate::line_gate::LineGate>,
    /// The PC's layout following the viewer's keys, on both paths. Locked last, after the router's.
    follow: Arc<Mutex<Follow>>,
    /// What waits for the viewer's language with no driver open. Its locks: after `hid`, before `follow`.
    waiting: Arc<Waiting>,
    /// The viewer's language on the PC: a leaf, after `follow`.
    languages: Arc<Languages>,
    /// The longest input waited in the router's queue, ms, since the last session began
    /// ([`InputReach::queue_max_ms`]); no lock.
    queue_lag: Arc<AtomicU64>,
}

/// The driver can be installed here: the desktop app's embedded installer is the x64 build
/// (`fakerinput_setup` in the app). Elsewhere a missing driver is nothing to ask for, and the
/// heartbeat says nothing about it.
#[cfg(windows)]
const DRIVER_INSTALLABLE: bool = cfg!(target_arch = "x86_64");

/// The open device and how many sessions are keeping it open.
#[cfg(windows)]
#[derive(Default)]
struct HidSlot {
    sessions: usize,
    backend: Option<FakerInputInjector>,
    /// A game-mode wheel was already said to go through SendInput for want of the device; cleared
    /// whenever the device opens or closes, so each stretch without it says so once.
    game_wheel_noted: bool,
    /// The same for game text, which then goes by Unicode.
    game_text_noted: bool,
    /// The same for the absolute position (`m`), which then goes by SendInput.
    position_noted: bool,
    /// Why the last wheel not marked `game` went by SendInput without the device, as said; a new
    /// reason (an elevated window took the front, game-only mode) is said again.
    wheel_noted: Option<&'static str>,
    /// Where input was last mapped and by which path, as said at `info` ([`SessionInputBackend::note_target`]).
    target_noted: Option<(Option<MonitorTarget>, &'static str)>,
    /// When the target's line was last said, and the changes not said since (at most one a second).
    target_said_at: Option<Instant>,
    target_quiet: u32,
}

#[cfg(windows)]
impl HidSlot {
    /// The device opened or closed: the next game wheel, game text, `m` and wheel without it say so
    /// again.
    fn forget_notes(&mut self) {
        self.game_wheel_noted = false;
        self.game_text_noted = false;
        self.position_noted = false;
        self.wheel_noted = None;
    }
}

/// Whether a window has `WS_EX_NOACTIVATE`: a click on it does not bring it forward, and what it
/// types goes to the window that has the front (the on-screen keyboard). False for a window that
/// cannot be read (gone: `GetWindowLongPtrW` answers 0).
#[cfg(windows)]
fn never_activates(window: usize) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowLongPtrW, GWL_EXSTYLE, WS_EX_NOACTIVATE,
    };
    // SAFETY: any window handle may be asked about; a stale one answers 0.
    let style = unsafe {
        GetWindowLongPtrW(
            windows::Win32::Foundation::HWND(window as *mut std::ffi::c_void),
            GWL_EXSTYLE,
        )
    };
    (style as u32) & WS_EX_NOACTIVATE.0 != 0
}

/// Windows' Mouse Keys is on (`SPI_GETMOUSEKEYS`): the numeric keypad moves and clicks the pointer.
/// `None` when it cannot be read, said at `debug`.
#[cfg(windows)]
fn mouse_keys_on() -> Option<bool> {
    use windows::Win32::UI::WindowsAndMessaging::{
        SystemParametersInfoW, SPI_GETMOUSEKEYS, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    };
    /// `MOUSEKEYS` (winuser.h), laid out here: the `windows` crate keeps it behind its whole
    /// accessibility feature.
    #[repr(C)]
    #[derive(Default)]
    struct MouseKeys {
        cb_size: u32,
        dw_flags: u32,
        i_max_speed: u32,
        i_time_to_max_speed: u32,
        i_ctrl_speed: u32,
        dw_reserved1: u32,
        dw_reserved2: u32,
    }
    /// `MKF_MOUSEKEYSON`.
    const ON: u32 = 0x1;
    let mut keys = MouseKeys {
        cb_size: std::mem::size_of::<MouseKeys>() as u32,
        ..MouseKeys::default()
    };
    // SAFETY: a MOUSEKEYS-sized, -laid-out buffer with its size set, as SPI_GETMOUSEKEYS asks.
    let read = unsafe {
        SystemParametersInfoW(
            SPI_GETMOUSEKEYS,
            keys.cb_size,
            Some(std::ptr::addr_of_mut!(keys).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    match read {
        Ok(()) => Some(keys.dw_flags & ON != 0),
        Err(e) => {
            tracing::debug!("Mouse Keys not read: {e}");
            None
        }
    }
}

/// This PC's desktop, for the last look before input goes (`super::landing`) and for the look at its
/// arrival ([`InputInjector::window_owner`]). Window-manager reads, and the planner's lock for a
/// moment; nothing opened, no other lock.
#[cfg(windows)]
pub(crate) struct SystemDesk {
    sync: Arc<Mutex<super::cursor_sync::CursorSync>>,
    motion: Motion,
}

#[cfg(windows)]
impl SystemDesk {
    pub(crate) fn new(sync: Arc<Mutex<super::cursor_sync::CursorSync>>, motion: Motion) -> Self {
        Self { sync, motion }
    }
}

#[cfg(windows)]
impl Desk for SystemDesk {
    fn owner_in_front(&mut self) -> Option<WindowOwner> {
        // SAFETY: plain call.
        let window = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
        match window_pid(window) {
            0 => None,
            pid => Some(WindowOwner {
                pid,
                no_activate: false,
                hwnd: window.0 as usize,
            }),
        }
    }

    fn window_at(&mut self, (x, y): (i32, i32)) -> Option<WindowAt> {
        window_at(x, y)
            .inspect_err(|why| tracing::trace!(x, y, "window owner: nothing read there: {why}"))
            .ok()
    }

    fn never_activates(&mut self, hwnd: usize) -> bool {
        never_activates(hwnd)
    }

    fn cursor(&mut self) -> Option<(i32, i32)> {
        platform::cursor_pos().ok()
    }

    fn sent_onto(&mut self) -> Option<(i32, i32)> {
        lock(&self.sync).sent_onto(Instant::now())
    }

    fn headed_to(&mut self) -> Option<(i32, i32)> {
        let mut world = super::cursor_sync::system::SystemCursor;
        lock(&self.sync).press_target(&mut world, Instant::now())
    }

    fn motion(&mut self) -> Motion {
        self.motion.clone()
    }

    fn now(&mut self) -> Instant {
        Instant::now()
    }

    fn pause(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }

    fn mouse_keys_on(&mut self) -> Option<bool> {
        mouse_keys_on()
    }

    fn button_down(&mut self, b: u8) -> bool {
        button_bit(b).is_some_and(|bit| platform::buttons_down() & bit != 0)
    }
}

/// Why a wheel not marked `game` goes by SendInput without the device.
#[cfg(windows)]
const WHEEL_NO_DRIVER: &str = "wheel not marked game, the driver is not open: smooth SendInput";
#[cfg(windows)]
const WHEEL_GAME_ONLY_NO_DRIVER: &str = "wheel not marked game, game-only mode, but the driver is \
                                         not open: smooth SendInput (a game reading the mouse \
                                         directly may not see it)";

#[cfg(windows)]
impl SessionInputBackend {
    pub fn new() -> Self {
        let languages = Arc::<Languages>::default();
        let follow = Follow::default().with_languages(Arc::clone(&languages));
        Self {
            fallback: SendInputInjector::new(),
            hid: Mutex::new(HidSlot::default()),
            guard: Mutex::new(GameGuard::default()),
            reach: Mutex::new(ReachWatch::default()),
            open_seen: LastRead::default(),
            layout_seen: LastRead::default(),
            unmapped: Mutex::new(crate::line_gate::LineGate::new()),
            follow: Arc::new(Mutex::new(follow)),
            waiting: Arc::default(),
            languages,
            queue_lag: Arc::default(),
        }
    }

    /// From now on nothing by either path presses the hotkeys in `guard`: kept with the `SendInput`
    /// path, where the driver's takes them as it opens ([`FakerInputInjector::connect_with`]).
    pub(crate) fn keep_hotkeys(&self, guard: Arc<HotkeyGuard>) {
        self.fallback.keep_hotkeys(guard);
    }

    /// Open the device, with what this selector shares with it.
    fn connect(&self) -> Result<Option<FakerInputInjector>> {
        FakerInputInjector::connect_with(
            self.fallback.clone(),
            Arc::clone(&self.follow),
            Arc::clone(&self.queue_lag),
        )
    }

    /// From now on a language the PC lacks is put for the connection, and one left by an earlier run is
    /// taken away: the one instance of the app calls it, once, past its lock.
    pub(crate) fn keep_languages(&self) {
        language::system::start(&self.languages);
    }

    /// The program leaves: the language goes, `limit` at most. The calling thread's windows keep
    /// answering: taking a language away asks every window of the desktop.
    pub(crate) fn leave_languages(&self, limit: Duration) {
        language::system::leave(&self.languages, limit);
    }

    /// The slot, once the last connection's end has let the driver go: it may still be bringing its
    /// window back. Waited for before the driver is opened or removed, with no lock held.
    fn slot_past_farewells(&self, why: &'static str) -> std::sync::MutexGuard<'_, HidSlot> {
        let (slot, back) = self.languages.past_farewells(&self.hid, DRIVER_BACK_WITHIN);
        if !back {
            tracing::debug!(
                why,
                waited_ms = DRIVER_BACK_WITHIN.as_millis() as u64,
                "the viewer's language: the connection before is still being ended; the driver is not \
                 waited for any longer"
            );
        }
        slot
    }

    /// The thread that sends what waits, once something does.
    fn start_waiting(&self) {
        let (waiting, follow) = (Arc::clone(&self.waiting), Arc::clone(&self.follow));
        let sendinput = self.fallback.clone();
        let sent = std::thread::Builder::new()
            .name("afklink-held-keys".into())
            .spawn(move || {
                let (kb, mut desk) = (&mut layouts::WinKeyboard, sendinput.desk());
                loop {
                    let now = Instant::now();
                    let at = waiting::step(&waiting, &follow, kb, &sendinput, &mut desk, now);
                    let Some(at) = at else { return };
                    std::thread::sleep(at.saturating_duration_since(now));
                }
            });
        if let Err(error) = sent {
            tracing::warn!(%error, "the viewer's language: the thread of the keys that wait for it did not start; they are dropped");
            self.waiting.abandon(&self.follow);
            InputInjector::release_all(&self.fallback);
        }
    }

    /// The guard's activation click (`game_guard::Activation`) — the one place it is made, at once:
    /// through the driver when it is open and usable ([`FakerInputInjector::activation_click`]),
    /// else by one `SendInput` call ([`SendInputInjector::activation_click`]) — but not into a game
    /// that runs elevated while the agent does not (UIPI would drop it). Said with its path and
    /// result. Under the slot's lock; the driver's waits for the cursor are at most twice
    /// [`ORDER_WAIT_MAX`]: for a guarded session's last motion to settle, then for its own pixel.
    fn activation_click(&self, slot: &HidSlot, activation: Activation, own: &Own) {
        let Activation {
            button,
            px,
            py,
            screen,
            game,
        } = activation;
        let driver = slot
            .backend
            .as_ref()
            .map(|backend| backend.activation_click(button, (px, py), screen, own.clone()));
        let (path, result) = match driver {
            Some(result) if !matches!(&result, Err(e) if e == DEVICE_UNUSABLE) => {
                ("driver", result)
            }
            _ => {
                use super::cursor_sync::CursorWorld;
                // The game's process, opened with limited information for its elevation only.
                let info = super::cursor_sync::system::SystemCursor.describe_foreground(game);
                let press = InputMessage::Down { b: button };
                let result = sendinput_reaches(&info)
                    .map_err(str::to_owned)
                    .and_then(|()| {
                        may_land(own, &press, &mut self.fallback.desk(), Some((px, py)))
                            .map_err(no_click)
                    })
                    .and_then(|()| self.fallback.activation_click(button, px, py, screen));
                ("sendinput", result)
            }
        };
        match result {
            Ok(()) => tracing::debug!(
                button,
                px,
                py,
                path,
                game = %format!("{game:#x}"),
                "game input: activation click made"
            ),
            Err(why) => tracing::debug!(
                button,
                px,
                py,
                path,
                game = %format!("{game:#x}"),
                %why,
                "game input: activation click not made"
            ),
        }
    }

    /// Release everything held on both paths (the slot's lock held by the caller).
    fn release_both(&self, slot: &HidSlot) {
        if let Some(backend) = slot.backend.as_ref() {
            backend.release_all();
        }
        self.waiting.drop_all(&self.follow);
        InputInjector::release_all(&self.fallback);
    }

    /// Re-probe the driver and, if it is now present and sessions are live, open it and switch those
    /// sessions to HID at once — no restart. `patient` retries briefly (~3 s), for a caller that has
    /// not waited for PnP itself; the desktop app waits for the device after an install on its own
    /// (up to 10 s, `fakerinput_setup`) and then asks for a single look, as it does for «Проверить».
    /// A no-op when there is no live session (the next session's `begin_session` probes anyway) or
    /// the device is already open.
    pub fn refresh_driver(&self, patient: bool) {
        {
            let slot = lock(&self.hid);
            if slot.sessions == 0 {
                tracing::debug!(
                    "driver refresh: no live session; the driver opens on the next session"
                );
                return;
            }
            if slot.backend.is_some() {
                tracing::debug!("driver refresh: device already open");
                return;
            }
        }
        let attempts = if patient { 10 } else { 1 };
        for attempt in 1..=attempts {
            match self.connect() {
                Ok(Some(backend)) => {
                    let mut slot = lock(&self.hid);
                    if slot.sessions == 0 {
                        tracing::info!(
                            "driver refresh: the last session ended during the probe; not opening"
                        );
                        return;
                    }
                    if slot.backend.is_some() {
                        tracing::debug!("driver refresh: another path already opened the device");
                        return;
                    }
                    // Release everything held on SendInput before the switch, so a key pressed via
                    // SendInput is not later released through HID (see the module invariant).
                    self.waiting.drop_all(&self.follow);
                    InputInjector::release_all(&self.fallback);
                    slot.backend = Some(backend);
                    self.open_seen.set(true);
                    slot.forget_notes();
                    tracing::info!(
                        attempt,
                        sessions = slot.sessions,
                        "driver refresh: device opened; live sessions switched to HID"
                    );
                    return;
                }
                Ok(None) => tracing::debug!(attempt, "driver refresh: driver not present yet"),
                Err(error) => tracing::debug!(attempt, %error, "driver refresh: probe failed"),
            }
            if attempt < attempts {
                std::thread::sleep(Duration::from_millis(300));
            }
        }
        if patient {
            tracing::warn!(
                attempts,
                "driver refresh: the driver did not appear in time; staying on SendInput"
            );
        } else {
            tracing::debug!("driver refresh: driver not present; staying on SendInput");
        }
    }

    /// A wheel not marked `game` with no device open goes by SendInput whatever happens; say why when
    /// that changes — above all when the foreground window runs elevated and the agent does not, the
    /// text's decision ([`Reach`]) without the driver: Windows drops the wheel there (UIPI).
    fn note_wheel_without_driver(&self, slot: &mut HidSlot, scope: &InputScope, now: Instant) {
        let (reason, foreground) = match scope {
            InputScope::Game(_) => (WHEEL_GAME_ONLY_NO_DRIVER, None),
            InputScope::Desktop | InputScope::Monitor(_) => {
                let elevation = self.fallback.foreground_elevation(now);
                match Reach::of(elevation.as_ref(), false) {
                    Reach::ElevatedNoDriver => (WHEEL_ELEVATED_NO_DRIVER, elevation.map(|e| e.exe)),
                    _ => (WHEEL_NO_DRIVER, None),
                }
            }
        };
        if slot.wheel_noted == Some(reason) {
            tracing::trace!(reason, "wheel not marked game, without the driver");
            return;
        }
        slot.wheel_noted = Some(reason);
        tracing::debug!(
            path = "sendinput",
            reason,
            foreground = foreground.as_deref().unwrap_or("-"),
            "wheel path"
        );
    }

    /// Close the device for any live session (before the owner removes the driver, or on demand),
    /// after releasing everything held on both paths. Those sessions continue on SendInput; the
    /// session count is untouched, so the next `end_session` still balances. Our open handle would
    /// otherwise make Windows ask for a reboot to remove the driver.
    pub fn release_device_for_maintenance(&self) {
        let mut slot = self.slot_past_farewells("the driver's maintenance");
        slot.forget_notes();
        self.open_seen.set(false);
        match slot.backend.take() {
            Some(backend) => {
                // Release held on both paths before the handle closes (dropping `backend` closes it).
                backend.release_all();
                drop(backend);
                tracing::info!(
                    sessions = slot.sessions,
                    "driver maintenance: device closed; live sessions continue on SendInput"
                );
            }
            None => tracing::debug!("driver maintenance: the device was not open"),
        }
    }
}

#[cfg(windows)]
impl SessionInputBackend {
    /// One `info` line when where input maps changes — the primary, the game's window, or another
    /// monitor (its number and rectangle) — with the path the pointer takes there: the driver's
    /// absolute report or its relative placement, `SendInput` onto the primary or over the whole
    /// virtual desktop. Nothing per event: the slot keeps what was said.
    fn note_target(&self, slot: &mut HidSlot, scope: &InputScope) {
        let monitor = match scope {
            InputScope::Monitor(target) => Some(*target),
            _ => None,
        };
        let path = match (scope, slot.backend.is_some()) {
            (InputScope::Monitor(_), true) => {
                "hid: relative reports closed on the cursor (sendinput where hid may not go)"
            }
            (InputScope::Monitor(_), false) => {
                "sendinput: absolute events over the whole virtual desktop"
            }
            (InputScope::Game(_), _) => "the game's window (game-only mode)",
            (InputScope::Desktop, true) => {
                "hid: the absolute report (sendinput where hid may not go)"
            }
            (InputScope::Desktop, false) => "sendinput: absolute events onto the primary",
        };
        if slot.target_noted == Some((monitor, path)) {
            return;
        }
        slot.target_noted = Some((monitor, path));
        // Two sessions on different monitors take turns at the move rate: at most one line a
        // second, with how many changes it did not say.
        let now = Instant::now();
        if slot
            .target_said_at
            .is_some_and(|at| now.saturating_duration_since(at) < SAY_EVERY)
        {
            slot.target_quiet = slot.target_quiet.saturating_add(1);
            return;
        }
        slot.target_said_at = Some(now);
        let unsaid = std::mem::take(&mut slot.target_quiet);
        match monitor {
            Some(target) => tracing::info!(
                monitor = target.number,
                rect = %target.rect,
                path,
                changes_unsaid = unsaid,
                "input target: another monitor than the primary"
            ),
            None => tracing::info!(
                path,
                changes_unsaid = unsaid,
                "input target: the primary monitor"
            ),
        }
    }
}

/// A monitor target as the planner's screen.
#[cfg(windows)]
fn target_space(target: &MonitorTarget) -> Space {
    let r = target.rect;
    let size = |v: i64| i32::try_from(v).unwrap_or(0);
    Space {
        left: r.left,
        top: r.top,
        width: size(r.width()),
        height: size(r.height()),
    }
}

/// [`land_without_driver`] with nothing before the event.
#[cfg(test)]
fn send_without_driver(
    sendinput: &dyn SendInputPath,
    desk: &mut dyn Desk,
    own: &Own,
    event: &InputMessage,
) -> Result<()> {
    land_without_driver(sendinput, desk, own, event, || sendinput.inject(event))
}

/// An event with no driver open, judged once more. Nothing is queued on this path, but the event may
/// have waited for the slot's lock behind another session opening or closing the driver. One that
/// presses at the cursor right behind a move first sleeps until that shows (`super::landing`: about 2 ms, on
/// the injecting thread, without the slot's lock). One that may not land is dropped as the
/// router drops it ([`HidRuntime::may_land`]). `send` sends it, and what goes with it.
#[cfg_attr(not(windows), allow(dead_code))]
fn land_without_driver(
    sendinput: &dyn SendInputPath,
    desk: &mut dyn Desk,
    own: &Own,
    event: &InputMessage,
    send: impl FnOnce() -> Result<()>,
) -> Result<()> {
    if let InputMessage::Up { b } = event {
        if stray_up(sendinput.holds_button(*b), desk, *b) {
            return Ok(());
        }
    }
    if let Some(left) = settles_in(own, event, desk) {
        desk.pause(left);
        if settles_in(own, event, desk).is_some() {
            tracing::debug!("input right behind a move dropped: the pointer keeps being moved");
            return Ok(());
        }
    }
    if may_land(own, event, desk, None).is_ok() {
        return moved_by_key(own, event, desk).around(
            SENDINPUT_SETTLES,
            desk,
            |desk| desk.now(),
            |_| send(),
        );
    }
    if !positional(event) {
        sendinput.release_all();
    }
    Ok(())
}

/// [`land_without_driver`], a key press after what [`follow`] decides for it. The lock's key goes only
/// with the key it is for, and only then is it booked. A key that needs a language put first waits in
/// `waiting`.
#[cfg_attr(not(windows), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
fn type_without_driver(
    follow: &Mutex<follow::Follow>,
    waiting: &Waiting,
    kb: &mut dyn Keyboard,
    sendinput: &dyn SendInputPath,
    desk: &mut dyn Desk,
    own: &Own,
    event: &InputMessage,
    now: Instant,
) -> Result<()> {
    if ends_a_line(event) {
        lock(follow).clicked();
    }
    let by_viewer = match event {
        InputMessage::Key { d: 1, code, .. } if !sendinput.holds_key(code) => LockKey::of(code),
        _ => None,
    };
    let asker = Asker::of(own);
    let first = match follow::without_driver(follow, kb, sendinput, event, asker, now) {
        follow::Press::Await(wanted) => {
            if let Some(left) = settles_in(own, event, desk) {
                desk.pause(left);
            }
            // A key that will not land changes nothing on the PC.
            let lands =
                settles_in(own, event, desk).is_none() && may_land(own, event, desk, None).is_ok();
            if lands && lock(follow).order(wanted, asker, now) {
                waiting.wait(event, own, wanted.place);
                return Ok(());
            }
            None
        }
        follow::Press::After(pressed) if !sendinput.holds_key(pressed.code()) => Some(pressed),
        _ => None,
    };
    land_without_driver(sendinput, desk, own, event, || {
        if let Some(pressed) = first {
            lock(follow).lock_sent(pressed, false, now);
            tap_lock(sendinput, pressed)
                .inspect_err(|_| lock(follow).lock_not_sent(pressed, false))?;
        }
        if let Some(pressed) = by_viewer {
            lock(follow).lock_sent(pressed, true, now);
        }
        let sent = sendinput.inject(event);
        if let (Some(pressed), Err(_)) = (by_viewer, &sent) {
            lock(follow).lock_not_sent(pressed, true);
        }
        sent
    })
}

/// Caps Lock or Num Lock down and up by `SendInput`: up whatever came of down, or a refused press would
/// stay booked as held.
fn tap_lock(sendinput: &dyn SendInputPath, pressed: LockKey) -> Result<()> {
    let [down, up] = [true, false].map(|down| sendinput.inject(&pressed.event(down)));
    down.and(up)
}

/// The last session ends with no driver open, everything released: the locks the viewer's keys changed
/// go back.
#[cfg_attr(not(windows), allow(dead_code))]
fn put_locks_back_without_driver(
    follow: &Mutex<follow::Follow>,
    kb: &mut dyn Keyboard,
    sendinput: &dyn SendInputPath,
    now: Instant,
) {
    let back = lock(follow).locks_to_put_back(kb, now);
    for event in back.iter().flat_map(|l| [l.event(true), l.event(false)]) {
        if let Err(error) = sendinput.inject(&event) {
            tracing::debug!(%error, "putting Caps Lock or Num Lock back failed");
        }
    }
}

/// The window in front goes back from the connection's language, [`WAY_BACK_LIMIT`] at most: looked at
/// under the router's lock, waited for without it.
#[cfg(windows)]
fn bring_window_back(way: follow::WayBack, rt: Option<&Mutex<Runtime>>, pause: fn(Duration)) {
    if let Some(rt) = rt {
        let mut going = GoingBack::new(way);
        loop {
            let wait = lock(rt).go_way_back(&mut going);
            let Some(wait) = wait else { return };
            pause(wait);
        }
    }
    let has = || layouts::WinKeyboard.focused_layout() == Some(way.switch.to);
    let back = wait_for_layout(has, Instant::now, pause);
    tracing::debug!(
        back,
        "the viewer's language: the window in front goes back from it"
    );
}

/// Looks until the window has its layout, as long as one that takes the request needs.
#[cfg(windows)]
fn wait_for_layout(
    mut has: impl FnMut() -> bool,
    mut now: impl FnMut() -> Instant,
    mut pause: impl FnMut(Duration),
) -> bool {
    let until = now() + typing::SWITCH_CONFIRM;
    loop {
        if has() {
            return true;
        }
        if now() >= until {
            return false;
        }
        pause(typing::SWITCH_POLL);
    }
}

/// Whether what is typed after `event` may be another line ([`follow::Follow::clicked`]).
fn ends_a_line(event: &InputMessage) -> bool {
    matches!(
        event,
        InputMessage::Down { .. } | InputMessage::Combo { .. }
    )
}

/// Whether a release of button `b` is one of no press: neither book has it (`held`), nor Windows. It
/// is not sent. A lone release acts on the window under the cursor (the right one opens a context
/// menu), and its press may have been kept from that very window. Windows is asked because our books
/// can be wrong: an up of ours lost over an administrator's window or refused on the secure desktop,
/// half an activation click, a cleanup between booking a press and sending it.
///
/// A held button's release always goes, wherever the cursor is: Windows gives it to the thread of the
/// window the button was pressed in, and another process's window under it hears nothing (measured on
/// Windows 11, with a game that lets go of its capture at once).
fn stray_up(held: bool, desk: &mut dyn Desk, b: u8) -> bool {
    !held && !desk.button_down(b)
}

/// What the session's focus watch found.
enum Watched {
    /// Everything held is to be released: the game lost the front.
    Release,
    /// The scope's window, by which what waits is judged too.
    Window(GameInputWindow),
}

/// The session's focus watch: the guard looks at the foreground window (never asking the game back to
/// the front from here), and the paths are told (`tell`, with the guard's lock let go) what it found.
#[cfg_attr(not(windows), allow(dead_code))]
fn watch_game(
    guard: &Mutex<GameGuard>,
    game: &GameScope,
    host: &mut dyn GuardHost,
    now: Instant,
    mut tell: impl FnMut(Watched),
) -> GameFocus {
    let (focus, release) = lock(guard).watch(game, host, now);
    if release {
        tell(Watched::Release);
    }
    if let Some(window) = game.window {
        tell(Watched::Window(window));
    }
    focus
}

/// Input that lands where the pointer is: moves, presses and the wheel. Releases, keys and text go
/// to whatever holds them or has the focus, wherever the pointer is.
fn positional(event: &InputMessage) -> bool {
    matches!(
        event,
        InputMessage::Move { .. }
            | InputMessage::Rel { .. }
            | InputMessage::Down { .. }
            | InputMessage::Wheel { .. }
    )
}

/// Whether an event onto the monitor `space` is refused because that monitor is gone: a positional
/// one, when no monitor has that very rectangle now (`found`: the one at its centre, read only for
/// a positional event). Checked for every event, whatever path it takes and whatever came before
/// it: a press with no fresh `m` would otherwise land wherever Windows left the cursor.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn refused_off_monitor(
    event: &InputMessage,
    space: Space,
    found: impl FnOnce() -> Option<Space>,
) -> bool {
    positional(event) && !super::monitor_still_there(space, found())
}

/// The monitor that holds the centre of `space` now, in physical pixels.
#[cfg(windows)]
fn monitor_at_centre(space: Space) -> Option<Space> {
    let centre = (
        (i64::from(space.left) + i64::from(space.width) / 2) as i32,
        (i64::from(space.top) + i64::from(space.height) / 2) as i32,
    );
    crate::physical::monitor_at(centre.0, centre.1)
        .and_then(|(l, t, r, b)| Space::from_edges(l, t, r, b))
}

/// A positional event onto a monitor that is gone: refused, said at `warn` (throttled).
#[cfg(windows)]
fn refuse_off_monitor(target: &MonitorTarget) -> Result<()> {
    if let Some(suppressed) = MONITOR_GONE_WARN.should_warn() {
        tracing::warn!(
            monitor = target.number,
            rect = %target.rect,
            suppressed,
            "input onto another monitor refused: no monitor has that rectangle now (unplugged or \
             re-arranged); nothing moved or clicked"
        );
    }
    bail!("the session's monitor is not on the desktop any more")
}

/// Positional input refused because the session's monitor is gone, throttled like [`WRITE_WARN`].
#[cfg(windows)]
static MONITOR_GONE_WARN: WarnThrottle = WarnThrottle::new();

#[cfg(windows)]
impl InputInjector for SessionInputBackend {
    fn inject(&self, event: &InputMessage) -> Result<()> {
        self.inject_scoped(event, &InputScope::Desktop)
    }

    fn inject_scoped(&self, event: &InputMessage, scope: &InputScope) -> Result<()> {
        self.inject_guarded(event, scope, None)
    }

    /// The game guard first (`crate::game_guard`): it may release everything held (the game lost
    /// the front), drop the event, or rewrite text to the driver's typing. Then the planner is told
    /// where the viewer's picture is — the game's client area in game-only mode — and the event
    /// takes the path it always took, asking `own` and the game's rule at its last instant
    /// (`crate::landing`).
    fn inject_guarded(
        &self,
        event: &InputMessage,
        scope: &InputScope,
        own: Option<Arc<dyn OwnWindows>>,
    ) -> Result<()> {
        let own = Own {
            guard: own,
            game: match scope {
                InputScope::Game(game) => game.window,
                InputScope::Desktop | InputScope::Monitor(_) => None,
            },
        };
        if matches!(event, InputMessage::ReleaseAll) {
            self.release_all();
            return Ok(());
        }
        let now = Instant::now();
        // A key no path has (KB-6): nothing to press or release on the PC, so it goes no further —
        // not to the guard and its key log, whose books would otherwise take every distinct code a
        // viewer sends. Before any lock but the line's own.
        if let InputMessage::Key { d, code, src, .. } = event {
            if !maps_key(code) {
                if lock(&self.unmapped).admit(now, "unmapped key") {
                    tracing::debug!(
                        target: crate::KEY_NAMES_TARGET,
                        code = crate::key_log::loggable(code, *src),
                        src = crate::key_log::source_name(*src),
                        down = *d == 1,
                        "unmapped key code: neither the driver nor SendInput has it; not injected"
                    );
                } else {
                    tracing::trace!("unmapped key code: not injected");
                }
                return Ok(());
            }
        }
        let mut slot = lock(&self.hid);
        if matches!(event, InputMessage::Key { d: 1, .. }) {
            self.fallback.keys_kept_by(own.clone());
        }
        let mut host = SystemGuard {
            fallback: &self.fallback,
            driver_open: slot.backend.is_some(),
            now,
        };
        let admission = lock(&self.guard).admit(event, scope, &mut host, now);
        if admission.release {
            self.release_both(&slot);
        }
        if let Some(activation) = admission.activate {
            self.activation_click(&slot, activation, &own);
        }
        let Some(event) = admission.event else {
            return Ok(());
        };
        let event = &event;
        // A fresh press, for the reach watch: judged before this event changes the `SendInput`
        // path's ledger, so a repeat of a key it holds is not a new press.
        let press = FreshPress::of(
            event,
            |b| self.fallback.holds_button(b),
            |code| self.fallback.holds_key(code),
        );
        // Where `m` and `r.x/y` point, and where the cursor is kept: the game's client area, the
        // primary monitor, or the session's active monitor when it is another one. A window not
        // shown takes only releases, which need no space.
        let monitor = match scope {
            InputScope::Monitor(target) => Some(target_space(target)),
            InputScope::Desktop | InputScope::Game(_) => None,
        };
        match scope {
            InputScope::Desktop | InputScope::Monitor(_) => self.fallback.set_space(None, now),
            InputScope::Game(game) => {
                if let Some(window) = game.window {
                    let c = window.client;
                    self.fallback
                        .set_space(Space::from_edges(c.left, c.top, c.right, c.bottom), now);
                }
            }
        }
        self.fallback.set_monitor(monitor);
        self.note_target(&mut slot, scope);
        // Before anything lands on another monitor: is it still there, with that rectangle? A move,
        // a press or a wheel onto one that is gone (unplugged, re-arranged, before the session's
        // places saw it) is refused — nothing is clicked elsewhere; releases, keys and text pass.
        if let InputScope::Monitor(target) = scope {
            let space = target_space(target);
            if refused_off_monitor(event, space, || monitor_at_centre(space)) {
                drop(slot);
                return refuse_off_monitor(target);
            }
        }
        let gate = match scope {
            InputScope::Desktop | InputScope::Monitor(_) => QueueGate::Desktop,
            InputScope::Game(game) => game
                .window
                .map_or(QueueGate::Closed, |window| QueueGate::Game(window.hwnd)),
        };
        match slot.backend.as_ref() {
            Some(backend) => {
                let result = backend.inject_confined(event, gate, monitor, own);
                // Through the driver, a press reaches an administrator's window as a physical one
                // would (where the router sends it by `SendInput` instead — the secure desktop, IME
                // text — the window in front is not what blocks it).
                if let (Some(press), Ok(())) = (press, &result) {
                    lock(&self.reach).note(press, Landing::Reached, None, now);
                }
                result
            }
            None => {
                if matches!(
                    event,
                    InputMessage::Wheel {
                        game: Some(true),
                        ..
                    }
                ) && !slot.game_wheel_noted
                {
                    slot.game_wheel_noted = true;
                    tracing::debug!(
                        "game-mode wheel via SendInput: the HID driver is not open (games reading \
                         the mouse directly may not see it)"
                    );
                }
                if matches!(
                    event,
                    InputMessage::Text {
                        game: Some(true),
                        ..
                    }
                ) && !slot.game_text_noted
                {
                    slot.game_text_noted = true;
                    tracing::debug!(
                        "game text by Unicode: the HID driver is not open (games reading the \
                         keyboard directly may not see it)"
                    );
                }
                if matches!(event, InputMessage::Move { .. }) && !slot.position_noted {
                    slot.position_noted = true;
                    tracing::debug!(
                        "position (m) path: sendinput, the HID driver is not open (an \
                         administrator window does not see it)"
                    );
                }
                if let InputMessage::Wheel { game, .. } = event {
                    if *game != Some(true) {
                        self.note_wheel_without_driver(&mut slot, scope, now);
                    }
                }
                drop(slot);
                if self.waiting.takes(&self.follow, event, &own) {
                    return Ok(());
                }
                if let Some(press) = press {
                    // The text's and the wheel's decision ([`Reach`]), for a click and a key as well:
                    // into a window that runs elevated while the agent does not, `SendInput` is
                    // dropped. Looked at before the press goes, like the text's route.
                    let elevation = self.fallback.foreground_elevation(now);
                    let landing = Landing::of(Reach::of(elevation.as_ref(), false));
                    lock(&self.reach).note(
                        press,
                        landing,
                        elevation.as_ref().map(|e| e.exe.as_str()),
                        now,
                    );
                }
                let sent = type_without_driver(
                    &self.follow,
                    &self.waiting,
                    &mut layouts::WinKeyboard,
                    &self.fallback,
                    &mut self.fallback.desk(),
                    &own,
                    event,
                    now,
                );
                if self.waiting.start() {
                    self.start_waiting();
                }
                sent
            }
        }
    }

    fn release_all(&self) {
        let slot = lock(&self.hid);
        if let Some(backend) = slot.backend.as_ref() {
            backend.release_all();
        }
        // Nothing is down through us any more: a combination is judged afresh.
        lock(&self.guard).released();
        drop(slot);
        self.waiting.drop_all(&self.follow);
        InputInjector::release_all(&self.fallback);
    }

    /// This injector confines input to the game's window rather than dropping it, so the scope does
    /// not decide: a press can hold something whenever either path has a key for its code — the
    /// driver's ([`key`]) or `SendInput`'s ([`super::code_to_vk`]). A code neither maps goes
    /// nowhere (the driver path refuses its key-up, `SendInput` notes it unmapped). Buttons: always.
    fn press_may_hold(&self, event: &InputMessage, _scope: &InputScope) -> bool {
        match event {
            InputMessage::Key { d: 1, code, .. } => maps_key(code),
            _ => true,
        }
    }

    fn cursor(&self) -> Option<CursorSample> {
        // Polled ~30 times a second while a session runs: the key log's line for a second goes out
        // on time even after the last key of a burst. The guard's lock alone, taken and let go
        // before the planner's.
        let now = Instant::now();
        lock(&self.guard).flush_keys_if_due(now);
        lock(&self.follow).tick(&mut layouts::WinKeyboard, now);
        self.fallback.cursor()
    }

    fn cursor_shape(&self, sample: &CursorSample) -> Option<CursorShape> {
        InputInjector::cursor_shape(&self.fallback, sample)
    }

    /// The session's focus watch ([`watch_game`]).
    fn game_focus(&self, game: &GameScope) -> GameFocus {
        let now = Instant::now();
        let slot = lock(&self.hid);
        let mut host = SystemGuard {
            fallback: &self.fallback,
            driver_open: slot.backend.is_some(),
            now,
        };
        watch_game(&self.guard, game, &mut host, now, |found| match found {
            Watched::Release => self.release_both(&slot),
            Watched::Window(window) => {
                if let Some(backend) = slot.backend.as_ref() {
                    lock(&backend.shared.rt).scope_now(window);
                }
            }
        })
    }

    /// The process owning the foreground window, or the top-level window under the pixel a press
    /// (or the wheel, or Mouse Keys) sent now acts at and whether that top-level window never takes
    /// the front (`WS_EX_NOACTIVATE`): for the guard on AFKLink's own windows (`afklink_core`'s
    /// `own_windows`). The cursor — where it is, or where a move of ours on its way puts it (the
    /// planner's press target, as game-only mode's press check reads it) — for the wheel and Mouse
    /// Keys; for a press, the pixel of the HID placement it waits for when one is on its way (it
    /// lands there or not at all), else the same. Window-manager reads; for the placement the slot's
    /// lock, held while the router's is taken (hid → rt, the order `inject_scoped` takes them), both
    /// let go before the planner's is taken for the press target; never across a wait; nothing
    /// opened.
    fn window_owner(&self, target: WindowTarget) -> Option<WindowOwner> {
        let mut desk = self.fallback.desk();
        let placing = match target {
            WindowTarget::Foreground => return desk.owner_in_front(),
            WindowTarget::UnderCursor => None,
            WindowTarget::UnderPress => lock(&self.hid)
                .backend
                .as_ref()
                .and_then(FakerInputInjector::placement_target),
        };
        let pixel = placing.or_else(|| self.fallback.press_target(Instant::now()))?;
        owner_at(&mut desk, pixel)
    }

    /// Mouse Keys (`SPI_GETMOUSEKEYS`, `MKF_MOUSEKEYSON`): one `SystemParametersInfoW`.
    fn mouse_keys_on(&self) -> Option<bool> {
        mouse_keys_on()
    }

    /// The driver as the live sessions have it — open, or missing where it could be installed —
    /// and the reach watch's word (`crate::reach`). Waits for nobody: `hid` and `follow` are held
    /// across Win32 calls, so they are only tried.
    fn input_reach(&self) -> InputReach {
        let now = Instant::now();
        // The slot's lock is let go before the watch's is taken.
        let open = self
            .open_seen
            .read("driver slot", &self.hid, |slot| slot.backend.is_some());
        let driver = if open {
            DriverPresence::Open
        } else if DRIVER_INSTALLABLE {
            DriverPresence::Missing
        } else {
            DriverPresence::Unknown
        };
        let layout = self
            .layout_seen
            .read("layout follow", &self.follow, Follow::counts);
        InputReach {
            layout,
            queue_max_ms: Some(self.queue_lag.load(Ordering::Relaxed)).filter(|ms| *ms > 0),
            ..lock(&self.reach).snapshot(driver, now)
        }
    }

    fn begin_session(&self) {
        let mut slot = self.slot_past_farewells("a session begins");
        slot.sessions += 1;
        self.queue_lag.store(0, Ordering::Relaxed);
        if slot.sessions > 1 {
            let backend = if slot.backend.is_some() {
                "fakerinput"
            } else {
                "sendinput"
            };
            tracing::info!(
                backend,
                sessions = slot.sessions,
                "input backend for new session: joining the active backend"
            );
            return;
        }
        // First concurrent session: the cursor-sync planner starts afresh and says the pointer
        // settings it works with; then probe (read-only, sends no report) and open the device.
        self.fallback.cursor_sync_begin();
        lock(&self.guard).reset("first session", Instant::now());
        lock(&self.reach).reset("first session", Instant::now());
        lock(&self.follow).begin(&mut layouts::WinKeyboard, Instant::now());
        slot.forget_notes();
        match self.connect() {
            Ok(Some(backend)) => {
                slot.backend = Some(backend);
                self.open_seen.set(true);
                tracing::info!(
                    backend = "fakerinput",
                    "input backend for session: compatible HID driver found and opened"
                );
            }
            Ok(None) => tracing::info!(
                backend = "sendinput",
                reason = "driver_not_installed",
                "input backend for session: FakerInput is not installed"
            ),
            Err(error) => {
                tracing::warn!(%error, "FakerInput probe failed");
                tracing::info!(
                    backend = "sendinput",
                    reason = "probe_error",
                    "input backend for session: FakerInput probe failed, using SendInput"
                );
            }
        }
    }

    fn end_session(&self) {
        let mut slot = lock(&self.hid);
        if slot.sessions == 0 {
            // The count is driven by `InputSession`, which brackets begin/end one-to-one; a zero
            // here would be a bug in that bracketing, not a normal path.
            tracing::warn!("end_session with no active input session; ignoring");
            return;
        }
        slot.sessions -= 1;
        // Since the device opened, which the sessions share.
        let backend = slot.backend.as_ref();
        let lefts = backend.map(|backend| lock(&backend.shared.rt).state.lefts);
        let lefts = lefts.unwrap_or_default();
        if slot.sessions > 0 {
            tracing::debug!(
                sessions = slot.sessions,
                left_relative = lefts.relative,
                left_absolute = lefts.absolute,
                "input session ended; device stays open for the remaining sessions"
            );
            return;
        }
        // The session's final release already stopped it; this is the guarantee that no repeat
        // (and no repeat thread) outlives the last session, whatever that release did.
        self.fallback.stop_key_repeat("last session ended");
        self.fallback.cursor_sync_end();
        lock(&self.guard).reset("last session ended", Instant::now());
        lock(&self.reach).reset("last session ended", Instant::now());
        slot.forget_notes();
        self.open_seen.set(false);
        self.waiting.drop_all(&self.follow);
        let mut driver = None;
        match slot.backend.take() {
            Some(backend) => {
                // Final neutral release before the handle closes; dropping the backend closes it.
                backend.release_all();
                lock(&backend.shared.rt).put_locks_back(Instant::now());
                driver = Some(backend);
            }
            None => {
                put_locks_back_without_driver(
                    &self.follow,
                    &mut layouts::WinKeyboard,
                    &self.fallback,
                    Instant::now(),
                );
                tracing::debug!(backend = "sendinput", "last input session ended");
            }
        }
        let way_back = lock(&self.follow).end(&mut layouts::WinKeyboard, Instant::now());
        // The window's way back is waited for, which is not done here under the slot's lock: the
        // keeper's thread has the driver until then.
        let keepers = self.languages.engaged() || way_back.is_some();
        let languages = Arc::clone(&self.languages);
        let farewell = move || {
            if let Some(way) = way_back {
                if languages.typed_into() {
                    // That thread hung meanwhile: the hotkey would go among another viewer's keys.
                    tracing::debug!(
                        "the viewer's language: the window does not go back: another session is on"
                    );
                } else {
                    let rt = driver.as_ref().map(|driver| &driver.shared.rt);
                    bring_window_back(way, rt, language::system::pause);
                }
            }
            if let Some(driver) = driver {
                drop(driver);
                tracing::info!(
                    backend = "fakerinput",
                    left_relative = lefts.relative,
                    left_absolute = lefts.absolute,
                    "input device closed: the last session ended"
                );
            }
        };
        if keepers {
            self.languages.end(Some(Box::new(farewell)));
        } else {
            // Nothing is waited for but the driver's own worker, as ever.
            farewell();
            self.languages.end(None);
        }
    }

    /// Either path moves the real pointer by relative counts, which Windows accelerates alike.
    fn hold_pointer_precision(&self) -> Option<afklink_core::pointer_precision::PrecisionGuard> {
        Some(crate::pointer_precision::process_hold().acquire())
    }
}

#[cfg(test)]
mod game_tests;
#[cfg(test)]
mod hotkey_tests;
#[cfg(test)]
mod landing_tests;
#[cfg(test)]
mod queue_latency;
#[cfg(test)]
mod tests;
