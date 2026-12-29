//! A fake world for the router's tests: a device that records every report, a SendInput path that
//! records what it is asked (and counts its wheels), the desktop's target, the foreground window's
//! elevation, keyboard layouts — US, Russian, German (AltGr,
//! Y and Z swapped) and French (dead keys, Shift for digits) — that answer as user32 would, and, when
//! a test asks for it, the real cursor-sync planner with a simulated cursor the reports move (which
//! `GetCursorPos` reads too), and a game that hides the cursor while its camera button is held
//! ([`FakeGame`], for the button watch). All on a virtual clock the test moves; nothing here touches
//! Windows.
#![allow(clippy::unwrap_used)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use afklink_core::traits::WindowOwner;
use afklink_protocol::InputMessage;
use anyhow::{bail, Result};

use super::button_watch::ButtonProbe;
use super::follow::{Follow, Person};
use super::locks::LockKey;
use super::typing::{
    usage_to_scan, Hkl, KeyState, Keyboard, LanguageHotkey, Produced, LALT, LCTRL, LSHIFT, RALT,
};
use super::{Driver, HidRuntime, Host, Report, SendInputPath, State, Target, TargetEval};
use crate::cursor_sync::sim::SimCursor;
use crate::cursor_sync::ForegroundInfo;
use crate::cursor_sync::{
    target_pixel, CursorLook, CursorSync, CursorWorld, Elevation, Placement, Plan, RelEvent,
    RelPath, WheelTally,
};
use crate::game_guard::{GuardHost, GuiThread, WindowAt};
use crate::keymap::{code_to_vk, vk_to_scan};
use crate::landing::{Desk, Motion, HID_SETTLES, SENDINPUT_SETTLES};

/// A game that hides the cursor while one of its buttons is held — Lineage 2 turning its camera with
/// the right button — as the device's button reports tell it, [`Self::react`] later; and that does
/// not take the presses or releases a test tells it to lose.
pub(crate) struct FakeGame {
    /// The HID bit that turns the camera (2: the right button).
    pub(crate) bit: u8,
    /// How long after a report the cursor hides or shows.
    pub(crate) react: Duration,
    /// The next releases (presses) of the bit the game does not take.
    pub(crate) lose_releases: u32,
    pub(crate) lose_presses: u32,
    /// What the game believes of its button.
    pub(crate) down: bool,
    /// Whether it shows the cursor now.
    pub(crate) visible: bool,
    pending: VecDeque<(Instant, bool)>,
}

impl FakeGame {
    /// The right button turns the camera; the cursor hides or shows 20 ms after a report.
    pub(crate) fn right_button() -> Self {
        Self {
            bit: 2,
            react: Duration::from_millis(20),
            lose_releases: 0,
            lose_presses: 0,
            down: false,
            visible: true,
            pending: VecDeque::new(),
        }
    }

    /// The device's buttons went from `before` to `buttons` at `now`.
    fn report(&mut self, before: u8, buttons: u8, now: Instant) {
        let (was, is) = (before & self.bit != 0, buttons & self.bit != 0);
        if was == is {
            return;
        }
        if is {
            if self.lose_presses > 0 {
                self.lose_presses -= 1;
                return;
            }
            self.down = true;
            self.pending.push_back((now + self.react, false));
        } else {
            if self.lose_releases > 0 {
                self.lose_releases -= 1;
                return;
            }
            self.down = false;
            self.pending.push_back((now + self.react, true));
        }
    }

    fn settle(&mut self, now: Instant) {
        while let Some(&(at, visible)) = self.pending.front() {
            if at > now {
                break;
            }
            self.visible = visible;
            self.pending.pop_front();
        }
    }
}

/// The real cursor-sync planner and a simulated cursor the device's reports move, for a test that
/// wants its moves planned. Without it (the default) every move is the camera's, as before the
/// planner: the router's other tests see exactly the reports they always did.
pub(crate) struct Cursor {
    pub(crate) sync: CursorSync,
    pub(crate) sim: SimCursor,
}

pub(crate) const US: Hkl = Hkl(0x0409_0409);
pub(crate) const RU: Hkl = Hkl(0x0419_0419);
pub(crate) const DE: Hkl = Hkl(0x0407_0407);
pub(crate) const FR: Hkl = Hkl(0x040C_040C);
/// A top-level window of a process.
pub(crate) fn window(hwnd: usize, pid: u32) -> WindowAt {
    WindowAt {
        hwnd,
        pid,
        root: hwnd,
        root_pid: pid,
    }
}

/// The driver's usage for Numpad6.
const NUMPAD6: u8 = 0x5e;
/// AFKLink's own window, when it is in front.
pub(crate) const OWN_WINDOW: usize = 0xAF;
/// The process of AFKLink's windows, and of everybody else's.
pub(crate) const OURS: u32 = 4242;
pub(crate) const OTHERS: u32 = 7;
/// Another layout of the same language as [`US`] (its language id is 0409 too).
pub(crate) const US_INTL: Hkl = Hkl(0xF001_0409);

/// Something that happened, in order.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Out {
    /// A report went to the device and was taken.
    Report(Report),
    /// The device refused a report: it did nothing.
    Refused(Report),
    /// SendInput was asked to inject this.
    SendInput(InputMessage),
    /// SendInput released everything it held.
    SendInputRelease,
    /// A window was asked to switch its layout.
    Request(Hkl),
}

/// A key of a fake layout: what it makes plain, with Shift and with AltGr.
#[derive(Clone, Copy, Debug)]
pub(crate) enum O {
    N,
    C(char),
    /// A dead key for this character.
    D(char),
}

#[derive(Clone, Copy, Debug)]
struct FakeKey {
    scan: u16,
    vk: u8,
    normal: O,
    shift: O,
    altgr: O,
    /// Caps Lock turns its case.
    caps: bool,
}

pub(crate) struct FakeLayout {
    pub(crate) hkl: Hkl,
    keys: Vec<FakeKey>,
}

fn unit(c: char) -> u16 {
    u16::try_from(u32::from(c)).unwrap()
}

fn makes(o: O, ch: u16) -> bool {
    matches!(o, O::C(c) | O::D(c) if unit(c) == ch)
}

impl FakeLayout {
    /// `VkKeyScanExW`: plain first, then Shift, then AltGr — dead keys found too, as user32 does.
    fn vk_for_char(&self, ch: u16) -> Option<(u8, u8)> {
        for state in [0u8, 1, 6] {
            for key in &self.keys {
                let o = match state {
                    0 => key.normal,
                    1 => key.shift,
                    _ => key.altgr,
                };
                if makes(o, ch) {
                    return Some((key.vk, state));
                }
            }
        }
        None
    }

    fn scan_for_vk(&self, vk: u8) -> u16 {
        self.keys.iter().find(|k| k.vk == vk).map_or(0, |k| k.scan)
    }

    fn produces(&self, vk: u8, scan: u16, state: KeyState) -> Produced {
        let Some(key) = self.keys.iter().find(|k| k.vk == vk && k.scan == scan) else {
            return Produced::Other;
        };
        let shift = state.shift ^ (state.caps && key.caps);
        let o = match (state.altgr, shift) {
            (true, false) => key.altgr,
            (true, true) => O::N,
            (false, true) => key.shift,
            (false, false) => key.normal,
        };
        match o {
            O::C(c) => Produced::Char(unit(c)),
            O::D(_) => Produced::Dead,
            O::N => Produced::Other,
        }
    }

    /// One of Windows' own, by its table.
    pub(crate) fn of_table(layout: &super::language::table::Layout, hkl: Hkl) -> Self {
        let made = |scan, shift, caps| layout.makes(scan, shift, caps).map_or(O::N, O::C);
        let keys = (0x02..=0x56).filter_map(|scan| {
            Some(FakeKey {
                scan,
                vk: layout.vk(scan)?,
                normal: made(scan, false, false),
                shift: made(scan, true, false),
                altgr: O::N,
                caps: layout.makes(scan, false, true) != layout.makes(scan, false, false)
                    || layout.makes(scan, true, true) != layout.makes(scan, true, false),
            })
        });
        Self {
            hkl,
            keys: keys.collect(),
        }
    }

    /// Another letter on the key at `scan`.
    pub(crate) fn set_letter(&mut self, scan: u16, c: char) {
        let key = self.key_mut(scan);
        key.normal = O::C(c);
        key.shift = O::C(c.to_uppercase().next().unwrap());
    }

    /// Another character on Shift of the key at `scan`.
    pub(crate) fn set_shifted(&mut self, scan: u16, c: char) {
        self.key_mut(scan).shift = O::C(c);
    }

    fn key_mut(&mut self, scan: u16) -> &mut FakeKey {
        self.keys.iter_mut().find(|k| k.scan == scan).unwrap()
    }
}

// Key positions with their US virtual keys.
const ROW_Q: [(u16, u8); 10] = [
    (0x10, b'Q'),
    (0x11, b'W'),
    (0x12, b'E'),
    (0x13, b'R'),
    (0x14, b'T'),
    (0x15, b'Y'),
    (0x16, b'U'),
    (0x17, b'I'),
    (0x18, b'O'),
    (0x19, b'P'),
];
const ROW_A: [(u16, u8); 9] = [
    (0x1E, b'A'),
    (0x1F, b'S'),
    (0x20, b'D'),
    (0x21, b'F'),
    (0x22, b'G'),
    (0x23, b'H'),
    (0x24, b'J'),
    (0x25, b'K'),
    (0x26, b'L'),
];
const ROW_Z: [(u16, u8); 7] = [
    (0x2C, b'Z'),
    (0x2D, b'X'),
    (0x2E, b'C'),
    (0x2F, b'V'),
    (0x30, b'B'),
    (0x31, b'N'),
    (0x32, b'M'),
];
const DIGITS: [(u16, u8); 10] = [
    (0x02, b'1'),
    (0x03, b'2'),
    (0x04, b'3'),
    (0x05, b'4'),
    (0x06, b'5'),
    (0x07, b'6'),
    (0x08, b'7'),
    (0x09, b'8'),
    (0x0A, b'9'),
    (0x0B, b'0'),
];

/// Letter keys: Shift and Caps Lock make the capital.
fn letters(keys: &mut Vec<FakeKey>, positions: &[(u16, u8)], chars: &str) {
    for (&(scan, vk), c) in positions.iter().zip(chars.chars()) {
        keys.push(FakeKey {
            scan,
            vk,
            normal: O::C(c),
            shift: O::C(c.to_uppercase().next().unwrap()),
            altgr: O::N,
            caps: true,
        });
    }
}

/// Keys Caps Lock does not touch.
fn row(keys: &mut Vec<FakeKey>, positions: &[(u16, u8)], normal: &str, shifted: &str) {
    for ((&(scan, vk), n), s) in positions.iter().zip(normal.chars()).zip(shifted.chars()) {
        keys.push(FakeKey {
            scan,
            vk,
            normal: O::C(n),
            shift: O::C(s),
            altgr: O::N,
            caps: false,
        });
    }
}

fn key(keys: &mut Vec<FakeKey>, scan: u16, vk: u8, normal: O, shift: O) {
    keys.push(FakeKey {
        scan,
        vk,
        normal,
        shift,
        altgr: O::N,
        caps: false,
    });
}

pub(crate) fn us() -> FakeLayout {
    let mut k = Vec::new();
    letters(&mut k, &ROW_Q, "qwertyuiop");
    letters(&mut k, &ROW_A, "asdfghjkl");
    letters(&mut k, &ROW_Z, "zxcvbnm");
    row(&mut k, &DIGITS, "1234567890", "!@#$%^&*()");
    row(
        &mut k,
        &[
            (0x0C, 0xBD),
            (0x0D, 0xBB),
            (0x1A, 0xDB),
            (0x1B, 0xDD),
            (0x27, 0xBA),
            (0x28, 0xDE),
            (0x29, 0xC0),
            (0x2B, 0xDC),
            (0x33, 0xBC),
            (0x34, 0xBE),
            (0x35, 0xBF),
            (0x39, 0x20),
        ],
        "-=[];'`\\,./ ",
        "_+{}:\"~|<>? ",
    );
    FakeLayout { hkl: US, keys: k }
}

/// A second layout of US English (as US-International is): '£' on AltGr+3 and 'ö' on AltGr+P,
/// which US lacks.
pub(crate) fn us_intl() -> FakeLayout {
    let mut layout = us();
    layout.hkl = US_INTL;
    layout.key_mut(0x04).altgr = O::C('£');
    layout.key_mut(0x19).altgr = O::C('ö');
    layout
}

pub(crate) fn ru() -> FakeLayout {
    let mut k = Vec::new();
    let q: Vec<_> = ROW_Q
        .iter()
        .copied()
        .chain([(0x1A, 0xDB), (0x1B, 0xDD)])
        .collect();
    letters(&mut k, &q, "йцукенгшщзхъ");
    let a: Vec<_> = ROW_A
        .iter()
        .copied()
        .chain([(0x27, 0xBA), (0x28, 0xDE)])
        .collect();
    letters(&mut k, &a, "фывапролджэ");
    let z: Vec<_> = ROW_Z
        .iter()
        .copied()
        .chain([(0x33, 0xBC), (0x34, 0xBE)])
        .collect();
    letters(&mut k, &z, "ячсмитьбю");
    letters(&mut k, &[(0x29, 0xC0)], "ё");
    row(&mut k, &DIGITS, "1234567890", "!\"№;%:?*()");
    row(
        &mut k,
        &[(0x0C, 0xBD), (0x35, 0xBF), (0x39, 0x20)],
        "-. ",
        "_, ",
    );
    FakeLayout { hkl: RU, keys: k }
}

pub(crate) fn de() -> FakeLayout {
    let mut k = Vec::new();
    let mut q = ROW_Q;
    q[5] = (0x15, b'Z');
    letters(&mut k, &q, "qwertzuiop");
    letters(&mut k, &ROW_A, "asdfghjkl");
    let mut z = ROW_Z;
    z[0] = (0x2C, b'Y');
    letters(&mut k, &z, "yxcvbnm");
    row(&mut k, &DIGITS, "1234567890", "!\"§$%&/()=");
    row(
        &mut k,
        &[
            (0x0C, 0xDB),
            (0x33, 0xBC),
            (0x34, 0xBE),
            (0x35, 0xBD),
            (0x39, 0x20),
        ],
        "ß,.- ",
        "?;:_ ",
    );
    key(&mut k, 0x29, 0xDC, O::D('^'), O::C('°'));
    let mut layout = FakeLayout { hkl: DE, keys: k };
    for (scan, c) in [
        (0x10, '@'),
        (0x12, '€'),
        (0x08, '{'),
        (0x09, '['),
        (0x0A, ']'),
        (0x0B, '}'),
    ] {
        layout.key_mut(scan).altgr = O::C(c);
    }
    layout
}

pub(crate) fn fr() -> FakeLayout {
    let mut k = Vec::new();
    let mut q = ROW_Q;
    q[0] = (0x10, b'A');
    q[1] = (0x11, b'Z');
    letters(&mut k, &q, "azertyuiop");
    let a: Vec<_> = [(0x1E, b'Q')]
        .into_iter()
        .chain(ROW_A.iter().copied().skip(1))
        .chain([(0x27, b'M')])
        .collect();
    letters(&mut k, &a, "qsdfghjklm");
    let mut z: Vec<_> = ROW_Z.iter().copied().take(6).collect();
    z[0] = (0x2C, b'W');
    letters(&mut k, &z, "wxcvbn");
    // The digit row: symbols plain, digits with Shift.
    row(&mut k, &DIGITS, "&é\"'(-è_çà", "1234567890");
    key(&mut k, 0x1A, 0xDD, O::D('^'), O::D('¨'));
    row(
        &mut k,
        &[
            (0x1B, 0xBA),
            (0x28, 0xC0),
            (0x32, 0xBC),
            (0x33, 0xBE),
            (0x34, 0xBF),
            (0x35, 0xDF),
            (0x39, 0x20),
        ],
        "$ù,;:! ",
        "£%?./§ ",
    );
    let mut layout = FakeLayout { hkl: FR, keys: k };
    layout.key_mut(0x0B).altgr = O::C('@');
    layout
}

/// What a test has happen in the middle of a burst.
pub(crate) type Happens = Box<dyn FnOnce(&mut World) + Send>;

pub(crate) struct World {
    pub(crate) t0: Instant,
    pub(crate) now: Instant,
    pub(crate) log: Vec<(Duration, Out)>,
    /// How long a write to the device takes: the clock goes on by it.
    pub(crate) write_takes: Duration,
    /// On the real clock, for tests with threads.
    pub(crate) real: bool,
    /// What happens right after this many more keyboard reports.
    pub(crate) then: Option<(usize, Happens)>,
    /// The same of its mouse reports.
    pub(crate) then_mouse: Option<(usize, Happens)>,
    /// The next writes fail when `true`.
    pub(crate) failures: VecDeque<bool>,
    /// `SendInput` fails.
    pub(crate) sendinput_fails: bool,
    pub(crate) target: Target,
    /// Modifiers SendInput holds (HID bits) and keys it holds (DOM codes).
    pub(crate) sendinput_mods: u8,
    pub(crate) sendinput_keys: Vec<String>,
    /// The keys that went down by SendInput and not up (`sendinput_keys` is the tests' to set).
    pub(crate) sendinput_down: std::collections::BTreeSet<String>,
    /// The mouse buttons SendInput holds.
    pub(crate) sendinput_buttons: std::collections::BTreeSet<u8>,
    /// Where Tab leads the focus.
    pub(crate) tab_to: Option<usize>,
    /// `other_key_pressed` calls that stopped the emulated repeat.
    pub(crate) repeat_stops: u32,
    /// Installed layouts, in Windows' order.
    pub(crate) layouts: Vec<FakeLayout>,
    pub(crate) focused: Hkl,
    pub(crate) focus_window: usize,
    pub(crate) caps: bool,
    /// The window takes `WM_INPUTLANGCHANGEREQUEST`, after this long.
    pub(crate) takes_request: bool,
    pub(crate) request_delay: Duration,
    /// Posting fails outright (an administrator window).
    pub(crate) request_refused: bool,
    pending: Option<(Hkl, Instant)>,
    pub(crate) hotkey: LanguageHotkey,
    /// The hotkey, pressed alone, moves to the next installed layout.
    pub(crate) hotkey_works: bool,
    /// The window shows the hotkey's move this long after.
    pub(crate) hotkey_delay: Duration,
    /// How long the window does not know of a layout just put: until then the hotkey goes past it.
    /// `None`: for good.
    pub(crate) learns_after: Option<Duration>,
    /// Those put, and when it knows them.
    pub(crate) learning: Vec<(Hkl, Option<Instant>)>,
    chord: bool,
    /// The focused window reads a Caps Lock press at once (else never, in these tests).
    pub(crate) caps_follows_key: bool,
    pub(crate) num: bool,
    /// How long a read of the locks does not show a press.
    pub(crate) lock_lag: Duration,
    /// The last press, and Caps Lock and Num Lock before it.
    locks_before: Option<(Instant, bool, bool)>,
    pub(crate) locks_unknown: bool,
    /// The typing keys' virtual keys as they went down (`true`) and up through the driver.
    pub(crate) vks: Vec<(u8, bool)>,
    /// At this look at the desktop, the input has gone to this desktop (a UAC prompt appearing
    /// between two looks).
    pub(crate) flip_at_look: Option<(usize, Target)>,
    /// Looks at the desktop so far.
    pub(crate) target_looks: usize,
    /// The keys of the last keyboard report, to see a key go down.
    last_keys: Vec<u8>,
    /// Moves planned by the real planner against a simulated cursor (see [`Cursor`]).
    pub(crate) cursor: Option<Cursor>,
    /// The ordering waits the router reported: how long a button waited for an absolute move, and
    /// whether it gave up.
    pub(crate) order_waits: Vec<(Duration, bool)>,
    /// The foreground window (`GetForegroundWindow`), for game-only mode's queue gate.
    pub(crate) foreground: usize,
    /// Whether the foreground window runs elevated, and the agent; `None`: unreadable. An ordinary
    /// window unless a test says otherwise.
    pub(crate) elevation: Option<Elevation>,
    /// The wheel as the paths counted it for the planner's per-second line: SendInput's own count
    /// and what the router told.
    pub(crate) wheels: WheelTally,
    /// The numbered moves the router said it queued behind other input, in order.
    pub(crate) queued_moves: Vec<u32>,
    /// A game hiding the cursor for its camera button (the button watch's tests).
    pub(crate) game: Option<FakeGame>,
    /// The buttons of the last relative-mouse report (report 3).
    pub(crate) device_buttons: u8,
    /// Those of the last absolute one (report 4): another mouse to Windows, let up by its own reports
    /// alone.
    pub(crate) absolute_buttons: u8,
    /// This Windows drops a left press that comes in report 3 while a typing key the driver holds is
    /// down or was within [`DROPS_WITHIN`], as Windows 10 does.
    pub(crate) drops_left: bool,
    /// When a report last let the last typing key up.
    typing_let_up_at: Option<Instant>,
    /// The left press report 3 holds was dropped: it never shows, however long it is held, nor does its
    /// release. How many were.
    left_lost: bool,
    pub(crate) lefts_dropped: u32,
    /// The device's button changes Windows took: `(ms, report id, HID bit, down)`.
    pub(crate) button_edges: Vec<(u64, u8, u8, bool)>,
    /// Windows takes a relative move that comes within [`HID_SETTLES`] of a left press in report 4 before
    /// that press, as nothing orders the two mice.
    pub(crate) moves_overtake: bool,
    /// When that press came, until another one does.
    left_by_absolute_at: Option<Instant>,
    /// How late Windows takes the reports of each mouse, 3 and 4: each keeps its own order, nothing
    /// orders the two. Those on their way: when, and the report.
    pub(crate) late: [Duration; 2],
    on_the_way: VecDeque<(Instant, Report)>,
    /// A report the device refuses reaches Windows all the same.
    pub(crate) refused_lands: bool,
    /// Windows' own state of the mouse buttons (HID bits), whoever changed them; and `SendInput`'s
    /// ups lost on the way (an administrator's window, the secure desktop), its book none the wiser.
    pub(crate) windows_buttons: u8,
    pub(crate) sendinput_ups_lost: bool,
    /// The device's button reports Windows shows later, as it does the cursor: when, up, down.
    pub(crate) button_reports: Vec<(Instant, u8, u8)>,
    /// Where the simulated cursor was when a button went down on the device (with a planner).
    pub(crate) press_positions: Vec<(i32, i32)>,
    /// The button watch's probes: `(ms, game window, detail)`.
    pub(crate) probes: Vec<(u64, usize, bool)>,
    /// What the router told the planner of its buttons: `(held, change)`.
    pub(crate) hid_buttons: Vec<(u8, Option<(u8, bool)>)>,
    /// The window in front at each keyboard report and at each request for a layout.
    pub(crate) reported: Vec<(usize, u8, Vec<u8>)>,
    pub(crate) requested: Vec<usize>,
    /// AFKLink's window takes the front right after this many more keyboard reports.
    pub(crate) own_after: Option<usize>,
    /// The window does not say its layout.
    pub(crate) layout_unreadable: bool,
    /// Somebody holds the watch for a person at the PC, and what it answers then.
    pub(crate) person_watched: bool,
    pub(crate) person_absent: Duration,
    /// What each key that went down made: the window in front, and the character on the layout the
    /// key met there (a request posted before it is read before it).
    pub(crate) typed: Vec<(usize, char)>,
    /// When the cursor has shown our last motion: the router's and SendInput's one book.
    pub(crate) motion: Motion,
    /// The primary screen, which a camera's counts are a share of.
    pub(crate) screen: (i32, i32),
    /// AFKLink's windows on the desktop, in front or not: left, top, right, bottom.
    pub(crate) ours_at: Vec<(i32, i32, i32, i32)>,
    /// Other programs' windows, the topmost first (game-only mode's tests): left, top, right, bottom.
    pub(crate) windows: Vec<((i32, i32, i32, i32), WindowAt)>,
    /// The top-level window of each press, release, wheel or Mouse Keys' click.
    pub(crate) landed_on: Vec<(&'static str, usize)>,
    /// What landed, and in whose window: presses and the wheel where the cursor was when Windows
    /// took them, keys and text in the window in front.
    pub(crate) landed: Vec<(&'static str, u32)>,
    /// The window under every pixel never takes the front (the on-screen keyboard).
    pub(crate) no_activate: bool,
    pub(crate) mouse_keys: bool,
    /// The counts Mouse Keys moves the cursor by at Numpad6 going down, and before its release is
    /// seen: Windows' own motion, which nothing of ours sent.
    pub(crate) mouse_key_steps: (i32, i32),
    /// The windows cannot be read.
    pub(crate) windows_unreadable: bool,
    /// Looks at the windows so far.
    pub(crate) window_looks: usize,
}

impl World {
    /// A lock's key went down: the state turns round, and reads show it `lock_lag` later.
    fn press_lock(&mut self, lock: LockKey) {
        if !self.caps_follows_key {
            return;
        }
        self.locks_before = Some((self.now, self.caps, self.num));
        let state = match lock {
            LockKey::Caps => &mut self.caps,
            LockKey::Num => &mut self.num,
        };
        *state = !*state;
    }

    /// A person at the PC presses it.
    pub(crate) fn person_presses(&mut self, lock: LockKey) {
        self.press_lock(lock);
        self.locks_before = None;
        self.person_absent = Duration::ZERO;
    }

    /// The keypad key of an HID usage or a code's digit: a digit, or `¤` for what moves the caret.
    fn note_keypad(&mut self, digit: char) {
        let c = if self.num { digit } else { '¤' };
        self.typed.push((self.foreground, c));
    }

    /// The window at a pixel.
    pub(crate) fn window_at(&self, (x, y): (i32, i32)) -> WindowAt {
        let there = |&(l, t, r, b): &(i32, i32, i32, i32)| x >= l && x < r && y >= t && y < b;
        if self.ours_at.iter().any(there) {
            window(OWN_WINDOW, OURS)
        } else if let Some((_, at)) = self.windows.iter().find(|(place, _)| there(place)) {
            *at
        } else {
            window(0x10, OTHERS)
        }
    }

    fn pid_in_front(&self) -> u32 {
        if self.foreground == OWN_WINDOW {
            OURS
        } else {
            OTHERS
        }
    }

    /// `what` landed where the cursor is once every motion sent before it has shown: Windows takes
    /// them in order.
    fn land_at_cursor(&mut self, what: &'static str) {
        let now = self.now;
        let Some(cursor) = self.cursor.as_mut() else {
            return;
        };
        cursor.sim.now = cursor.sim.now.max(now);
        let at = cursor.sim.position_after_sent();
        self.land_at(what, at);
    }

    fn land_at(&mut self, what: &'static str, at: (i32, i32)) {
        let at = self.window_at(at);
        // A release is no press: the tests of who lost what do not count it.
        if what != "release" {
            self.landed.push((what, at.root_pid));
        }
        self.landed_on.push((what, at.root));
    }

    /// The device's buttons as Windows took them.
    fn taken(&self) -> u8 {
        self.device_buttons & !u8::from(self.left_lost) | self.absolute_buttons
    }

    /// The buttons of the last report the device took from us for its mouse `id`, there yet or not.
    fn sent_buttons(&self, id: u8) -> u8 {
        let last = self.on_the_way.iter().rev().find(|r| r.1[2] == id);
        last.map_or(
            if id == 4 {
                self.absolute_buttons
            } else {
                self.device_buttons
            },
            |r| r.1[3],
        )
    }

    /// The device took a mouse report: Windows takes it now, or [`Self::late`].
    fn send_mouse(&mut self, report: &Report) {
        let due = self.now + self.late[usize::from(report[2] == 4)];
        let at = self.on_the_way.partition_point(|r| r.0 <= due);
        self.on_the_way.insert(at, (due, *report));
        assert_eq!(
            self.sent_buttons(3) & self.sent_buttons(4),
            0,
            "a button is never down on both mice"
        );
        self.arrive(self.now);
    }

    /// The clock goes to `now`: what is due by then reaches Windows, each report at its own time.
    fn arrive(&mut self, now: Instant) {
        while let Some((due, report)) = self.on_the_way.pop_front_if(|r| r.0 <= now) {
            self.now = due;
            self.take_mouse(&report);
        }
        self.now = now;
    }

    /// A mouse report reaches Windows.
    fn take_mouse(&mut self, report: &Report) {
        self.take_buttons(report[2], report[3]);
        if report[2] == 3 && report[8] != 0 {
            self.land_at_cursor("wheel");
        }
        self.step_cursor(|sim| match report[2] {
            // The simulated Windows shows it a moment later.
            3 => sim.send_counts(
                i32::from(i16::from_le_bytes([report[4], report[5]])),
                i32::from(i16::from_le_bytes([report[6], report[7]])),
            ),
            4 if names_a_place(report) => sim.send_absolute_wire(
                u16::from_le_bytes([report[4], report[5]]),
                u16::from_le_bytes([report[6], report[7]]),
            ),
            _ => {}
        });
        if report[2] == 3 && report[4..8] != [0; 4] {
            self.overtake();
        }
    }

    /// A mouse report's buttons reach Windows.
    fn take_buttons(&mut self, id: u8, buttons: u8) {
        let now = self.now;
        let all_before = self.taken();
        let (before, after) = if id == 4 {
            (
                std::mem::replace(&mut self.absolute_buttons, buttons),
                buttons,
            )
        } else {
            let lost = u8::from(self.left_lost);
            let was = std::mem::replace(&mut self.device_buttons, buttons);
            if buttons & !was & 1 != 0 {
                let typing = self.last_keys.iter().any(|&k| is_typing(k))
                    || self
                        .typing_let_up_at
                        .is_some_and(|at| now.saturating_duration_since(at) < DROPS_WITHIN);
                self.left_lost = self.drops_left && typing;
                self.lefts_dropped += u32::from(self.left_lost);
            } else if buttons & 1 == 0 {
                self.left_lost = false;
            }
            (was & !lost, buttons & !u8::from(self.left_lost))
        };
        // A button `SendInput` has let up already: the device's neutral report is no second release.
        let released = before & !after & self.buttons_in_the_end();
        let delay = self.cursor.as_ref().map_or(Duration::ZERO, |c| c.sim.delay);
        self.button_reports
            .push((now + delay, before & !after, after));
        let at = ms(now.saturating_duration_since(self.t0));
        for bit in [1, 2, 4] {
            if (before ^ after) & bit != 0 {
                self.button_edges.push((at, id, bit, after & bit != 0));
            }
        }
        let all_after = self.taken();
        if let Some(game) = self.game.as_mut() {
            game.report(all_before, all_after, now);
        }
        for _ in 0..released.count_ones() {
            self.land_button("release", id);
        }
        if after & !before != 0 {
            self.left_by_absolute_at = (id == 4).then_some(now);
            if let Some(at) = self.land_button("press", id) {
                self.press_positions.push(at);
            }
        }
    }

    /// A relative move went: a left press of report 4 just before it lands where the move takes the
    /// cursor, when Windows takes the move first ([`Self::moves_overtake`]).
    fn overtake(&mut self) {
        let just = |at: Instant| self.now.saturating_duration_since(at) < HID_SETTLES;
        if !self.moves_overtake || !self.left_by_absolute_at.is_some_and(just) {
            return;
        }
        if let Some(n) = self.landed.iter().rposition(|l| l.0 == "press") {
            self.landed.remove(n);
        }
        if let Some(n) = self.landed_on.iter().rposition(|l| l.0 == "press") {
            self.landed_on.remove(n);
        }
        self.press_positions.pop();
        if let Some(at) = self.land_button("press", 3) {
            self.press_positions.push(at);
        }
    }

    /// A button of report `id` lands where the cursor is: with every move sent before it when they are
    /// one mouse's (or its report 3 waited for them), as the device applies its reports in order; one of
    /// report 4 may overtake the relative moves, so those not shown yet do not count (nor may it be
    /// overtaken itself, but for [`Self::overtake`]).
    fn land_button(&mut self, what: &'static str, id: u8) -> Option<(i32, i32)> {
        let now = self.now;
        let cursor = self.cursor.as_mut()?;
        cursor.sim.now = cursor.sim.now.max(now);
        let at = if id == 4 {
            cursor.sim.advance(Duration::ZERO);
            cursor.sim.position()
        } else {
            cursor.sim.position_after_sent()
        };
        self.land_at(what, at);
        Some(at)
    }

    /// The buttons down as Windows shows them at `at`.
    pub(crate) fn buttons_at(&self, at: Instant) -> u8 {
        let shown = self.button_reports.iter().filter(|r| r.0 <= at);
        shown.fold(self.windows_buttons, |held, &(_, up, down)| {
            held & !up | down
        })
    }

    /// ... and once everything sent has shown.
    pub(crate) fn buttons_in_the_end(&self) -> u8 {
        self.buttons_at(self.now + Duration::from_secs(1))
    }

    /// `SendInput`'s button shows at once.
    fn show_button(&mut self, up: u8, down: u8) {
        let now = self.now;
        self.windows_buttons = self.buttons_at(now) & !up | down;
        self.button_reports.retain(|r| r.0 > now);
    }

    /// A button's up by `SendInput`, if it gets through.
    fn sendinput_up(&mut self, b: u8) {
        if !self.sendinput_ups_lost {
            // Windows' state alone: either mouse of the device holds what its last report said.
            self.show_button(super::button_bit(b).unwrap(), 0);
            self.land_at_cursor("release");
        }
    }

    /// A key lands in the window in front; under Mouse Keys it is a click where the cursor is.
    fn land_key(&mut self) {
        if self.mouse_keys {
            self.land_at_cursor("key");
        } else {
            let pid = self.pid_in_front();
            self.landed.push(("key", pid));
        }
    }

    /// The step Mouse Keys makes as Numpad6 goes from `was` down to `is` down.
    fn mouse_key_step(&self, was: bool, is: bool) -> i32 {
        match (was, is) {
            _ if !self.mouse_keys => 0,
            (false, true) => self.mouse_key_steps.0,
            (true, false) => self.mouse_key_steps.1,
            _ => 0,
        }
    }

    fn step_cursor(&mut self, step: impl FnOnce(&mut SimCursor)) {
        let now = self.now;
        if let Some(cursor) = self.cursor.as_mut() {
            cursor.sim.now = cursor.sim.now.max(now);
            step(&mut cursor.sim);
        }
    }

    /// A move by `SendInput`, planned as the real path plans it, moves the simulated cursor.
    fn move_by_sendinput(&mut self, event: &InputMessage) {
        let now = self.now;
        let held = !self.sendinput_buttons.is_empty();
        self.motion.sent(now, SENDINPUT_SETTLES);
        let Some(Cursor { sync, sim }) = self.cursor.as_mut() else {
            return;
        };
        sim.now = sim.now.max(now);
        let plan = match *event {
            InputMessage::Rel { dx, dy, s, x, y } => {
                let event = RelEvent { dx, dy, x, y, s };
                match sync.plan(event, held, RelPath::SendInput, sim, now) {
                    Plan::Camera => {
                        let counts = |d: f64, size: i32| (d * f64::from(size)).round() as i32;
                        let picture = sync.monitor().map(|m| (m.width, m.height));
                        let (w, h) = picture.unwrap_or((sim.width, sim.height));
                        sim.sendinput_counts(counts(dx, w), counts(dy, h));
                        return;
                    }
                    plan => Some(plan),
                }
            }
            InputMessage::Move { x, y } => sync.absolute_plan((x, y), RelPath::SendInput, sim, now),
            _ => None,
        };
        match plan {
            Some(Plan::Relative { cx, cy }) => sim.sendinput_counts(cx, cy),
            Some(Plan::Absolute { px, py, .. } | Plan::Desktop { px, py }) => {
                sim.sendinput_pixel(px, py);
            }
            _ => {}
        }
    }

    /// What landed in AFKLink's windows, and what elsewhere.
    pub(crate) fn landed_in(&self, pid: u32) -> Vec<&'static str> {
        let there = self.landed.iter().filter(|l| l.1 == pid);
        there.map(|l| l.0).collect()
    }

    fn clock(&self) -> Instant {
        if self.real {
            Instant::now()
        } else {
            self.now
        }
    }

    fn record(&mut self, out: Out) {
        let at = self.now.saturating_duration_since(self.t0);
        self.log.push((at, out));
    }

    /// The game's cursor at the world's time; the simulated cursor, if any, shows what the game does.
    fn settle_game(&mut self) {
        let now = self.now;
        if let Some(game) = self.game.as_mut() {
            game.settle(now);
            let visible = game.visible;
            if let Some(cursor) = self.cursor.as_mut() {
                cursor.sim.showing = visible;
            }
        }
    }

    fn settle(&mut self) {
        if let Some((hkl, at)) = self.pending {
            if self.now >= at {
                self.focused = hkl;
                self.pending = None;
            }
        }
    }

    fn layout(&self, hkl: Hkl) -> Option<&FakeLayout> {
        self.layouts.iter().find(|l| l.hkl == hkl)
    }

    fn note_typed(&mut self, scan: u16, shift: bool) {
        let hkl = self.pending.map_or(self.focused, |(hkl, _)| hkl);
        let made = self.layout(hkl).and_then(|l| {
            let vk = l.keys.iter().find(|k| k.scan == scan)?.vk;
            let state = KeyState {
                shift,
                altgr: false,
                caps: self.caps,
            };
            match l.produces(vk, scan, state) {
                Produced::Char(unit) => char::from_u32(u32::from(unit)),
                _ => None,
            }
        });
        if let Some(c) = made {
            self.typed.push((self.foreground, c));
        }
    }

    /// The characters of the keys that went down in the driver's report.
    fn watch_typed(&mut self, report: &Report) {
        let Some((mods, keys)) = keyboard(report) else {
            return;
        };
        for &usage in &keys {
            if self.last_keys.contains(&usage) {
                continue;
            }
            if usage == 0x2B {
                self.focus_window = self.tab_to.unwrap_or(self.focus_window);
            } else if (0x59..=0x61).contains(&usage) {
                self.note_keypad(char::from(b'1' + usage - 0x59));
            } else if let Some(scan) = usage_to_scan(usage) {
                self.note_typed(scan, mods & LSHIFT != 0);
                self.note_vk(scan, true);
            }
        }
        for usage in self.last_keys.clone() {
            if let (false, Some(scan)) = (keys.contains(&usage), usage_to_scan(usage)) {
                self.note_vk(scan, false);
            }
        }
    }

    /// The virtual key Windows makes of a typing key as the layout is now.
    fn note_vk(&mut self, scan: u16, down: bool) {
        let hkl = self.pending.map_or(self.focused, |(hkl, _)| hkl);
        let key = self
            .layout(hkl)
            .and_then(|l| l.keys.iter().find(|k| k.scan == scan));
        if let Some(vk) = key.map(|k| k.vk) {
            self.vks.push((vk, down));
        }
    }

    /// Everything typed, whatever the window.
    pub(crate) fn typed_text(&self) -> String {
        self.typed.iter().map(|&(_, c)| c).collect()
    }

    /// A lock key going down toggles it, if the focused window reads it.
    fn watch_locks(&mut self, report: &Report) {
        let Some((_, keys)) = keyboard(report) else {
            return;
        };
        for (usage, lock) in [(0x39, LockKey::Caps), (0x53, LockKey::Num)] {
            if keys.contains(&usage) && !self.last_keys.contains(&usage) {
                self.press_lock(lock);
            }
        }
        self.last_keys = keys;
    }

    /// Windows' language hotkey: its chord pressed with no other key, then everything released.
    fn watch_hotkey(&mut self, report: &Report) {
        let Some((mods, keys)) = keyboard(report) else {
            return;
        };
        let chord = match self.hotkey {
            LanguageHotkey::AltShift => LALT | LSHIFT,
            LanguageHotkey::CtrlShift => LCTRL | LSHIFT,
            LanguageHotkey::Grave => 0,
            LanguageHotkey::Off => return,
        };
        let pressed = if chord == 0 {
            mods == 0 && keys == [0x35]
        } else {
            keys.is_empty() && mods & chord == chord && mods & RALT == 0
        };
        if pressed {
            self.chord = true;
        } else if chord != 0 && !keys.is_empty() {
            // Another key in between: not the hotkey.
            self.chord = false;
        } else if self.chord && mods == 0 && keys.is_empty() {
            self.chord = false;
            if self.hotkey_works {
                let unknown = |hkl| {
                    let learnt = self.learning.iter().find(|(new, _)| *new == hkl);
                    learnt.is_some_and(|&(_, at)| at.is_none_or(|at| self.now < at))
                };
                let round: Vec<Hkl> = self.layouts.iter().map(|l| l.hkl).collect();
                let at = round.iter().position(|&hkl| hkl == self.focused);
                let after = (1..=round.len()).map(|n| round[(at.unwrap_or(0) + n) % round.len()]);
                if let Some(next) = after.into_iter().find(|&hkl| !unknown(hkl)) {
                    self.pending = Some((next, self.now + self.hotkey_delay));
                    self.settle();
                }
            }
        }
    }

    /// Every keyboard report so far: `(ms, modifiers, keys)`.
    pub(crate) fn keyboard_reports(&self) -> Vec<(u64, u8, Vec<u8>)> {
        self.log
            .iter()
            .filter_map(|(at, out)| match out {
                Out::Report(r) => keyboard(r).map(|(m, k)| (ms(*at), m, k)),
                _ => None,
            })
            .collect()
    }

    /// Every relative-mouse report so far: `(ms, buttons, x, y, wheel)`.
    pub(crate) fn mouse_reports(&self) -> Vec<(u64, u8, i16, i16, i8)> {
        self.log
            .iter()
            .filter_map(|(at, out)| match out {
                Out::Report(r) if r[0] == 0x40 && r[2] == 3 => Some((
                    ms(*at),
                    r[3],
                    i16::from_le_bytes([r[4], r[5]]),
                    i16::from_le_bytes([r[6], r[7]]),
                    i8::from_le_bytes([r[8]]),
                )),
                _ => None,
            })
            .collect()
    }

    /// Everything the device got, in order, as `(ms, what)`: `k` for a keyboard report with its
    /// keys, `b` for a button change, `r` for a move, `w` for a wheel turn with the modifiers of the
    /// keyboard report before it, `a` for an absolute report (report 4) with the buttons it holds, if
    /// any, `B` for one that names no place, with its buttons.
    pub(crate) fn device_timeline(&self) -> Vec<(u64, String)> {
        let mut mods = 0u8;
        let mut buttons = 0u8;
        let mut out = Vec::new();
        for (at, o) in &self.log {
            let Out::Report(r) = o else { continue };
            if let Some((m, keys)) = keyboard(r) {
                mods = m;
                out.push((ms(*at), format!("k{m:02x}{keys:?}")));
            } else if r[0] == 0x40 && r[2] == 4 && !names_a_place(r) {
                out.push((ms(*at), format!("B{}", r[3])));
            } else if r[0] == 0x40 && r[2] == 4 {
                let held = if r[3] == 0 {
                    String::new()
                } else {
                    format!("{}", r[3])
                };
                out.push((ms(*at), format!("a{held}")));
            } else if r[0] == 0x40 && r[2] == 3 {
                if r[3] != buttons {
                    buttons = r[3];
                    out.push((ms(*at), format!("b{buttons}")));
                }
                if r[4..8] != [0; 4] {
                    out.push((ms(*at), "r".to_owned()));
                }
                if r[8] != 0 {
                    out.push((ms(*at), format!("w+mods{mods:02x}")));
                }
            }
        }
        out
    }

    /// Keys that went down, in order, with the modifiers of the report that pressed them:
    /// `(ms, modifiers, usage)`.
    pub(crate) fn key_downs(&self) -> Vec<(u64, u8, u8)> {
        let mut before: Vec<u8> = Vec::new();
        let mut downs = Vec::new();
        for (at, mods, keys) in self.keyboard_reports() {
            for &k in &keys {
                if !before.contains(&k) {
                    downs.push((at, mods, k));
                }
            }
            before = keys;
        }
        downs
    }

    pub(crate) fn usages(&self) -> Vec<u8> {
        self.key_downs().into_iter().map(|(_, _, k)| k).collect()
    }

    /// What went by Unicode, in order.
    pub(crate) fn unicode(&self) -> String {
        self.log
            .iter()
            .filter_map(|(_, out)| match out {
                Out::SendInput(InputMessage::Text { text, .. }) => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    pub(crate) fn requests(&self) -> Vec<(u64, Hkl)> {
        self.log
            .iter()
            .filter_map(|(at, out)| match out {
                Out::Request(h) => Some((ms(*at), *h)),
                _ => None,
            })
            .collect()
    }

    pub(crate) fn count(&self, what: impl Fn(&Out) -> bool) -> usize {
        self.log.iter().filter(|(_, out)| what(out)).count()
    }

    /// When the last event of a kind happened, in ms.
    pub(crate) fn last_at(&self, what: impl Fn(&Out) -> bool) -> Option<u64> {
        self.log
            .iter()
            .filter(|(_, out)| what(out))
            .map(|(at, _)| ms(*at))
            .last()
    }
}

pub(crate) fn ms(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap()
}

/// A keyboard report's `(modifiers, keys)`.
pub(crate) fn keyboard(report: &Report) -> Option<(u8, Vec<u8>)> {
    (report[0] == 0x40 && report[2] == 1).then(|| {
        (
            report[3],
            report[5..11].iter().copied().filter(|&k| k != 0).collect(),
        )
    })
}

/// Whether an absolute report names a place on the screen: past the descriptor's range it moves nothing.
fn names_a_place(report: &Report) -> bool {
    report[5] < 0x80 && report[7] < 0x80
}

/// How long after a typing key came up Windows 10 still drops a left press (742 ms measured).
pub(crate) const DROPS_WITHIN: Duration = Duration::from_millis(750);

/// The keys Windows 10 takes for typing: `1` and `W` measured; F5, Up, Shift and Ctrl are not.
fn is_typing(usage: u8) -> bool {
    matches!(usage, 0x04..=0x38 | 0x54..=0x64)
}

/// Is this a relative mouse report?
pub(crate) fn is_mouse(out: &Out) -> bool {
    matches!(out, Out::Report(r) if r[0] == 0x40 && r[2] == 3)
}

pub(crate) fn is_keyboard(out: &Out) -> bool {
    matches!(out, Out::Report(r) if keyboard(r).is_some())
}

type Shared = Arc<Mutex<World>>;

fn world(shared: &Shared) -> MutexGuard<'_, World> {
    shared.lock().unwrap()
}

/// One report more of those `then` counts: what happens now, if this was the last.
fn count_down(then: &mut Option<(usize, Happens)>) -> Option<Happens> {
    let (left, happens) = then.take()?;
    if left == 1 {
        return Some(happens);
    }
    *then = Some((left - 1, happens));
    None
}

pub(crate) struct FakeDevice(Shared);

impl Driver for FakeDevice {
    fn now(&self) -> Instant {
        world(&self.0).now
    }

    fn write(&mut self, report: &Report) -> Result<()> {
        let mut w = world(&self.0);
        let takes = w.write_takes;
        if w.real {
            std::thread::sleep(takes);
        }
        let now = w.clock() + if w.real { Duration::ZERO } else { takes };
        w.arrive(now);
        let refused = w.failures.pop_front().unwrap_or(false);
        if refused {
            w.record(Out::Refused(*report));
            if !w.refused_lands {
                bail!("simulated driver refusal");
            }
        } else {
            w.record(Out::Report(*report));
        }
        if let Some((mods, keys)) = keyboard(report) {
            let window = w.foreground;
            if keys.iter().any(|k| !w.last_keys.contains(k)) {
                w.land_key();
            }
            w.reported.push((window, mods, keys));
            w.own_after = w.own_after.map(|left| left.saturating_sub(1));
            if let Some(happens) = count_down(&mut w.then) {
                happens(&mut w);
            }
        }
        if let Some((_, keys)) = keyboard(report) {
            let (was, is) = (w.last_keys.contains(&NUMPAD6), keys.contains(&NUMPAD6));
            let step = w.mouse_key_step(was, is);
            w.step_cursor(|sim| sim.send_counts(step, 0));
        }
        if let Some((_, keys)) = keyboard(report) {
            let typing = |keys: &[u8]| keys.iter().any(|&k| is_typing(k));
            if typing(&w.last_keys) && !typing(&keys) {
                w.typing_let_up_at = Some(w.now);
            }
        }
        w.watch_hotkey(report);
        w.watch_typed(report);
        w.watch_locks(report);
        if w.own_after == Some(0) {
            w.own_after = None;
            w.foreground = OWN_WINDOW;
        }
        if matches!(report[2], 3 | 4) {
            w.send_mouse(report);
            if let Some(happens) = count_down(&mut w.then_mouse) {
                happens(&mut w);
            }
        }
        if refused {
            bail!("simulated driver refusal, after the report went through");
        }
        Ok(())
    }
}

pub(crate) struct FakeSendInput(Shared);

impl FakeSendInput {
    pub(crate) fn of(h: &Harness) -> Self {
        Self(h.shared.clone())
    }
}

impl World {
    /// The modifiers SendInput holds: a test's own, and those pressed through it.
    fn sendinput_modifiers(&self) -> u8 {
        let pressed = self
            .sendinput_down
            .iter()
            .filter_map(|code| super::key(code));
        pressed.fold(self.sendinput_mods, |held, key| match key {
            super::Key::Modifier(bit) => held | bit,
            _ => held,
        })
    }
}

impl SendInputPath for FakeSendInput {
    /// Recorded; a wheel is counted as the real path counts its own. What is held is booked before
    /// Windows is asked, as the real path books it: a refused press stays in the book.
    fn inject(&self, event: &InputMessage) -> Result<()> {
        let mut w = world(&self.0);
        match event {
            InputMessage::Down { b } => _ = w.sendinput_buttons.insert(*b),
            InputMessage::Up { b } => _ = w.sendinput_buttons.remove(b),
            InputMessage::Key { d: 0, code, .. } => _ = w.sendinput_down.remove(code),
            InputMessage::Key { code, .. } => _ = w.sendinput_down.insert(code.clone()),
            _ => {}
        }
        if w.sendinput_fails {
            bail!("simulated SendInput refusal");
        }
        w.record(Out::SendInput(event.clone()));
        let front = w.pid_in_front();
        match event {
            InputMessage::Down { b } => {
                w.show_button(0, super::button_bit(*b).unwrap());
                w.land_at_cursor("press");
            }
            InputMessage::Up { b } => w.sendinput_up(*b),
            InputMessage::Wheel { .. } => w.land_at_cursor("wheel"),
            InputMessage::Move { .. } | InputMessage::Rel { .. } => w.move_by_sendinput(event),
            InputMessage::Key { d: 1, .. } => w.land_key(),
            InputMessage::Text { .. } => w.landed.push(("text", front)),
            _ => {}
        }
        if let InputMessage::Key { d, code, .. } = event {
            if *d != 0 && code == "Tab" {
                w.focus_window = w.tab_to.unwrap_or(w.focus_window);
            }
            if code == "Numpad6" {
                let step = w.mouse_key_step(*d == 0, *d != 0);
                w.step_cursor(|sim| sim.sendinput_counts(step, 0));
            }
        }
        if let InputMessage::Key { d: 1, code, .. } = event {
            if let Some(lock) = LockKey::of(code) {
                w.press_lock(lock);
            }
            let digit = code.strip_prefix("Numpad").and_then(|d| d.parse().ok());
            if let Some(digit) = digit {
                w.note_keypad(digit);
            }
            let shift = w.sendinput_modifiers() & LSHIFT != 0;
            if let Some(scan) = code_to_vk(code).and_then(|(vk, _)| vk_to_scan(vk)) {
                w.note_typed(scan, shift);
            }
        }
        if matches!(event, InputMessage::Wheel { .. }) {
            let one = WheelTally {
                sendinput: 1,
                ..WheelTally::default()
            };
            w.wheels.add(one);
            let now = w.now;
            if let Some(cursor) = w.cursor.as_mut() {
                cursor.sync.count_wheel(one, now);
            }
        }
        Ok(())
    }

    fn release_all(&self) {
        let mut w = world(&self.0);
        w.sendinput_mods = 0;
        w.sendinput_keys.clear();
        w.sendinput_down.clear();
        for b in std::mem::take(&mut w.sendinput_buttons) {
            w.sendinput_up(b);
        }
        w.record(Out::SendInputRelease);
    }

    fn holds_key(&self, code: &str) -> bool {
        let w = world(&self.0);
        w.sendinput_down.contains(code) || w.sendinput_keys.iter().any(|k| k == code)
    }

    fn holds_button(&self, b: u8) -> bool {
        world(&self.0).sendinput_buttons.contains(&b)
    }

    fn let_up(&self, b: u8) {
        let mut w = world(&self.0);
        w.record(Out::SendInput(InputMessage::Up { b }));
        w.sendinput_up(b);
    }

    fn holds_any(&self) -> bool {
        let w = world(&self.0);
        w.sendinput_modifiers() != 0 || !w.sendinput_keys.is_empty()
    }

    fn other_key_pressed(&self, modifier: bool, was_held: bool) {
        if !(modifier && was_held) {
            world(&self.0).repeat_stops += 1;
        }
    }

    fn held_modifiers(&self) -> u8 {
        world(&self.0).sendinput_modifiers()
    }

    fn held_scans(&self) -> Vec<u16> {
        let w = world(&self.0);
        let vks = w.sendinput_keys.iter().filter_map(|code| code_to_vk(code));
        vks.filter_map(|(vk, _)| vk_to_scan(vk)).collect()
    }

    fn plan_rel(&self, event: RelEvent, hid_held: bool, now: Instant) -> Plan {
        let mut w = world(&self.0);
        w.settle_game();
        match w.cursor.as_mut() {
            Some(Cursor { sync, sim }) => {
                sim.now = sim.now.max(now);
                sync.plan(event, hid_held, RelPath::Hid, sim, now)
            }
            None => Plan::Camera,
        }
    }

    fn rel_failed(&self, why: &'static str) {
        if let Some(cursor) = world(&self.0).cursor.as_mut() {
            cursor.sync.failed(why);
        }
    }

    /// Recorded; the planner, when there is one, holds the report's `ack` below it.
    fn rel_queued(&self, s: u32, now: Instant) {
        let mut w = world(&self.0);
        w.queued_moves.push(s);
        if let Some(cursor) = w.cursor.as_mut() {
            cursor.sync.queued(s, now);
        }
    }

    fn note_input(&self, now: Instant) {
        if let Some(Cursor { sync, sim }) = world(&self.0).cursor.as_mut() {
            sync.note_input(sim, now);
        }
    }

    /// With a planner, the planner's pixel on the simulated screen; without one, the pixel on the
    /// fake host's 1000×1000 screen, by the same function.
    fn plan_abs(&self, x: f64, y: f64, now: Instant) -> Option<Plan> {
        let mut w = world(&self.0);
        match w.cursor.as_mut() {
            Some(Cursor { sync, sim }) => {
                sim.now = sim.now.max(now);
                sync.absolute_plan((x, y), RelPath::Hid, sim, now)
            }
            None => {
                let (px, py) = target_pixel((x.clamp(0.0, 1.0), y.clamp(0.0, 1.0)), 1000, 1000);
                Some(Plan::Absolute {
                    px,
                    py,
                    width: 1000,
                    height: 1000,
                })
            }
        }
    }

    /// The planner's look on the simulated cursor; without one, nothing to read.
    fn place(&self, target: (i32, i32), step: bool, now: Instant) -> Placement {
        let mut w = world(&self.0);
        match w.cursor.as_mut() {
            Some(Cursor { sync, sim }) => {
                sim.now = sim.now.max(now);
                sync.place(target, step, sim, now)
            }
            None => Placement::Unreadable,
        }
    }

    fn order_waited(&self, waited: Duration, timed_out: bool, now: Instant) {
        let mut w = world(&self.0);
        w.order_waits.push((waited, timed_out));
        if let Some(cursor) = w.cursor.as_mut() {
            cursor.sync.order_waited(waited, timed_out, now);
        }
    }

    fn foreground_elevation(&self, _now: Instant) -> Option<Elevation> {
        world(&self.0).elevation.clone()
    }

    fn wheel_tally(&self, tally: WheelTally, now: Instant) {
        let mut w = world(&self.0);
        w.wheels.add(tally);
        if let Some(cursor) = w.cursor.as_mut() {
            cursor.sync.count_wheel(tally, now);
        }
    }

    /// Recorded; the planner, when there is one, keeps them for its visibility line.
    fn hid_buttons(&self, held: u8, change: Option<(u8, bool, Instant)>) {
        let mut w = world(&self.0);
        w.hid_buttons
            .push((held, change.map(|(bit, down, _)| (bit, down))));
        if let Some(cursor) = w.cursor.as_mut() {
            cursor.sync.hid_buttons(held, change);
        }
    }
}

pub(crate) struct FakeKeyboard(Shared);

impl FakeKeyboard {
    pub(crate) fn of(h: &Harness) -> Self {
        Self(h.shared.clone())
    }
}

impl Keyboard for FakeKeyboard {
    fn focused_layout(&mut self) -> Option<Hkl> {
        let mut w = world(&self.0);
        w.settle();
        (!w.layout_unreadable).then_some(w.focused)
    }

    fn focus(&mut self) -> Option<usize> {
        Some(world(&self.0).focus_window)
    }

    fn top_level(&mut self) -> Option<usize> {
        let window = world(&self.0).foreground;
        (window != 0).then_some(window)
    }

    fn own_window(&mut self) -> bool {
        world(&self.0).foreground == OWN_WINDOW
    }

    fn installed_layouts(&mut self) -> Vec<Hkl> {
        world(&self.0).layouts.iter().map(|l| l.hkl).collect()
    }

    fn vk_for_char(&mut self, ch: u16, hkl: Hkl) -> Option<(u8, u8)> {
        world(&self.0).layout(hkl)?.vk_for_char(ch)
    }

    fn scan_for_vk(&mut self, vk: u8, hkl: Hkl) -> u16 {
        world(&self.0).layout(hkl).map_or(0, |l| l.scan_for_vk(vk))
    }

    fn vk_for_scan(&mut self, scan: u16, hkl: Hkl) -> u8 {
        world(&self.0).layout(hkl).map_or(0, |l| {
            l.keys.iter().find(|k| k.scan == scan).map_or(0, |k| k.vk)
        })
    }

    fn produces(&mut self, vk: u8, scan: u16, state: KeyState, hkl: Hkl) -> Produced {
        world(&self.0)
            .layout(hkl)
            .map_or(Produced::Other, |l| l.produces(vk, scan, state))
    }

    fn caps_lock(&mut self) -> bool {
        world(&self.0).caps
    }

    fn lock_on(&mut self, lock: LockKey) -> Option<bool> {
        let w = world(&self.0);
        let before = w
            .locks_before
            .filter(|&(at, ..)| w.now.saturating_duration_since(at) < w.lock_lag);
        let (caps, num) = before.map_or((w.caps, w.num), |(_, caps, num)| (caps, num));
        (!w.locks_unknown).then_some(match lock {
            LockKey::Caps => caps,
            LockKey::Num => num,
        })
    }

    fn request_layout(&mut self, hkl: Hkl) -> std::result::Result<(), String> {
        let mut w = world(&self.0);
        if w.request_refused {
            return Err("refused".to_owned());
        }
        w.record(Out::Request(hkl));
        let window = w.foreground;
        w.requested.push(window);
        if w.takes_request {
            let at = w.now + w.request_delay;
            w.pending = Some((hkl, at));
        }
        Ok(())
    }

    fn language_hotkey(&mut self) -> Result<LanguageHotkey, u32> {
        Ok(world(&self.0).hotkey)
    }
}

/// The watch for a person at the PC: like the real one, it answers «here» while nobody holds it.
struct FakePerson(Shared);

impl Person for FakePerson {
    fn watch(&mut self) {
        world(&self.0).person_watched = true;
    }

    fn absent_for(&self, _: Instant) -> Duration {
        let w = world(&self.0);
        if w.person_watched {
            w.person_absent
        } else {
            Duration::ZERO
        }
    }

    fn let_go(&mut self) {
        world(&self.0).person_watched = false;
    }
}

/// Whose windows are where: AFKLink's top-level windows are their own handles, [`OWN_WINDOW`] the
/// one in front.
pub(crate) struct FakeDesk(Shared);

impl FakeDesk {
    pub(crate) fn of(h: &Harness) -> Self {
        Self(h.shared.clone())
    }
}

impl Desk for FakeDesk {
    fn owner_in_front(&mut self) -> Option<WindowOwner> {
        let mut w = world(&self.0);
        let pid = w.pid_in_front();
        w.window_looks += 1;
        (!w.windows_unreadable).then_some(WindowOwner {
            pid,
            no_activate: false,
            hwnd: if pid == OURS { OWN_WINDOW } else { 0x10 },
        })
    }

    fn window_at(&mut self, pixel: (i32, i32)) -> Option<WindowAt> {
        let mut w = world(&self.0);
        w.window_looks += 1;
        (!w.windows_unreadable).then(|| w.window_at(pixel))
    }

    fn never_activates(&mut self, _: usize) -> bool {
        world(&self.0).no_activate
    }

    fn cursor(&mut self) -> Option<(i32, i32)> {
        let mut w = world(&self.0);
        let now = w.now;
        let cursor = w.cursor.as_mut()?;
        cursor.sim.now = cursor.sim.now.max(now);
        cursor.sim.look().ok().map(|look| (look.x, look.y))
    }

    fn sent_onto(&mut self) -> Option<(i32, i32)> {
        let w = world(&self.0);
        w.cursor.as_ref()?.sync.sent_onto(w.now)
    }

    fn headed_to(&mut self) -> Option<(i32, i32)> {
        let mut w = world(&self.0);
        let now = w.now;
        let cursor = w.cursor.as_mut()?;
        cursor.sim.now = cursor.sim.now.max(now);
        cursor.sync.press_target(&mut cursor.sim, now)
    }

    fn motion(&mut self) -> Motion {
        world(&self.0).motion.clone()
    }

    fn now(&mut self) -> Instant {
        world(&self.0).now
    }

    fn pause(&mut self, duration: Duration) {
        world(&self.0).now += duration;
    }

    fn mouse_keys_on(&mut self) -> Option<bool> {
        Some(world(&self.0).mouse_keys)
    }

    fn button_down(&mut self, b: u8) -> bool {
        let w = world(&self.0);
        w.buttons_at(w.now) & super::button_bit(b).unwrap() != 0
    }
}

/// The PC as the game guard reads it on arrival. It refuses the game the front.
pub(crate) struct FakeGuard(Shared);

impl FakeGuard {
    pub(crate) fn of(h: &Harness) -> Self {
        Self(h.shared.clone())
    }
}

impl GuardHost for FakeGuard {
    fn foreground(&mut self) -> usize {
        world(&self.0).foreground
    }
    fn window_pid(&mut self, window: usize) -> u32 {
        let w = world(&self.0);
        let of = w.windows.iter().find(|(_, at)| at.hwnd == window);
        of.map_or(OTHERS, |(_, at)| at.pid)
    }
    fn describe(&mut self, _: usize) -> ForegroundInfo {
        ForegroundInfo {
            pid: OTHERS,
            exe: Ok("notepad.exe".into()),
            elevated: Ok(false),
            agent_elevated: Ok(false),
        }
    }
    fn set_foreground(&mut self, _: usize) -> std::result::Result<bool, String> {
        Ok(false)
    }
    fn unassigned_key(&mut self) -> std::result::Result<bool, String> {
        Ok(false)
    }
    fn raise(&mut self, _: usize) -> std::result::Result<(), String> {
        Ok(())
    }
    fn screen(&mut self) -> (i32, i32) {
        world(&self.0).screen
    }
    fn window_at(&mut self, px: i32, py: i32) -> std::result::Result<WindowAt, String> {
        let w = world(&self.0);
        if w.windows_unreadable {
            return Err("no window there".into());
        }
        Ok(w.window_at((px, py)))
    }
    fn press_target(&mut self) -> Option<(i32, i32)> {
        FakeDesk(self.0.clone()).headed_to()
    }
    fn foreground_elevation(&mut self) -> Option<Elevation> {
        world(&self.0).elevation.clone()
    }
    fn driver_open(&self) -> bool {
        true
    }
    fn held_buttons(&mut self) -> u32 {
        world(&self.0).taken().count_ones()
    }
    fn gui_thread(&mut self, window: usize) -> std::result::Result<GuiThread, String> {
        Ok(GuiThread {
            mode: None,
            focus_root: window,
        })
    }
}

pub(crate) struct FakeHost {
    world: Shared,
    desk: FakeDesk,
    sendinput: FakeSendInput,
    keyboard: FakeKeyboard,
}

impl Host for FakeHost {
    fn evaluate_target(&mut self) -> TargetEval {
        let mut w = world(&self.world);
        w.target_looks += 1;
        if let Some((look, target)) = w.flip_at_look {
            if w.target_looks >= look {
                w.target = target;
            }
        }
        TargetEval {
            target: w.target,
            reason: "fake desktop",
        }
    }

    fn screen_size(&mut self) -> (i32, i32) {
        world(&self.world).screen
    }

    /// The simulated cursor, as `GetCursorPos` would say at the world's time; without one, nothing
    /// to read (the router then does not wait for an absolute move).
    fn cursor_pos(&mut self) -> Result<(i32, i32), String> {
        let mut w = world(&self.world);
        let now = w.now;
        match w.cursor.as_mut() {
            Some(cursor) => {
                cursor.sim.now = cursor.sim.now.max(now);
                cursor.sim.look().map(|look| (look.x, look.y))
            }
            None => Err("no simulated cursor in this test".to_owned()),
        }
    }

    fn foreground(&mut self) -> usize {
        world(&self.world).foreground
    }

    fn now(&mut self) -> Instant {
        world(&self.world).clock()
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

    /// The virtual clock moves on; what is recorded after carries the later time.
    fn pause(&mut self, duration: Duration) {
        world(&self.world).now += duration;
    }

    /// The game's cursor (on the simulated one when there is one, else at 500,500), or the simulated
    /// cursor; with neither, nothing to read (the button watch then watches nothing).
    fn cursor_look(&mut self) -> Result<CursorLook, String> {
        let mut w = world(&self.world);
        w.settle_game();
        let now = w.now;
        let game = w.game.as_ref().map(|g| g.visible);
        match (w.cursor.as_mut(), game) {
            (Some(cursor), _) => {
                cursor.sim.now = cursor.sim.now.max(now);
                cursor.sim.look()
            }
            (None, Some(showing)) => Ok(CursorLook {
                x: 500,
                y: 500,
                showing,
                suppressed: false,
            }),
            (None, None) => Err("no simulated cursor in this test".to_owned()),
        }
    }

    /// Windows' async key state is the device's buttons it took; the rest is canned. Recorded.
    fn button_probe(&mut self, game: usize, detail: bool) -> ButtonProbe {
        let mut w = world(&self.world);
        let at = ms(w.now.saturating_duration_since(w.t0));
        w.probes.push((at, game, detail));
        let foreground = w.foreground;
        ButtonProbe {
            windows: w.taken(),
            capture: detail.then(|| "none".to_owned()),
            under: detail.then(|| format!("{game:#x} FakeGameWindow (the game's window)")),
            foreground: detail.then(|| format!("{foreground:#x} FakeGameWindow")),
        }
    }
}

pub(crate) type Rt = HidRuntime<FakeDevice, FakeHost>;

/// The router over the fake world, and the virtual clock.
pub(crate) struct Harness {
    pub(crate) shared: Shared,
    pub(crate) rt: Rt,
    pub(crate) now: Instant,
    t0: Instant,
}

impl Harness {
    /// US and Russian installed, US focused; the window takes a layout request after 15 ms;
    /// Alt+Shift switches.
    pub(crate) fn new() -> Self {
        Self::with(vec![us(), ru()], US)
    }

    pub(crate) fn with(layouts: Vec<FakeLayout>, focused: Hkl) -> Self {
        let t0 = Instant::now();
        let shared = Arc::new(Mutex::new(World {
            t0,
            now: t0,
            log: Vec::new(),
            failures: VecDeque::new(),
            sendinput_fails: false,
            target: Target::Allowed,
            sendinput_mods: 0,
            sendinput_keys: Vec::new(),
            sendinput_down: std::collections::BTreeSet::new(),
            sendinput_buttons: std::collections::BTreeSet::new(),
            tab_to: None,
            repeat_stops: 0,
            layouts,
            focused,
            focus_window: 1,
            caps: false,
            takes_request: true,
            request_delay: Duration::from_millis(15),
            request_refused: false,
            pending: None,
            hotkey: LanguageHotkey::AltShift,
            hotkey_works: true,
            hotkey_delay: Duration::ZERO,
            learns_after: Some(Duration::ZERO),
            learning: Vec::new(),
            chord: false,
            caps_follows_key: true,
            num: true,
            lock_lag: Duration::ZERO,
            locks_before: None,
            locks_unknown: false,
            vks: Vec::new(),
            flip_at_look: None,
            target_looks: 0,
            last_keys: Vec::new(),
            cursor: None,
            order_waits: Vec::new(),
            foreground: 0x10,
            elevation: Some(Elevation {
                foreground: false,
                agent: false,
                exe: "notepad.exe".into(),
            }),
            wheels: WheelTally::default(),
            queued_moves: Vec::new(),
            game: None,
            device_buttons: 0,
            absolute_buttons: 0,
            drops_left: false,
            typing_let_up_at: None,
            left_lost: false,
            lefts_dropped: 0,
            button_edges: Vec::new(),
            moves_overtake: false,
            left_by_absolute_at: None,
            late: [Duration::ZERO; 2],
            on_the_way: VecDeque::new(),
            refused_lands: false,
            windows_buttons: 0,
            button_reports: Vec::new(),
            sendinput_ups_lost: false,
            press_positions: Vec::new(),
            probes: Vec::new(),
            hid_buttons: Vec::new(),
            reported: Vec::new(),
            requested: Vec::new(),
            own_after: None,
            write_takes: Duration::ZERO,
            real: false,
            then: None,
            then_mouse: None,
            layout_unreadable: false,
            person_watched: false,
            person_absent: Duration::MAX,
            typed: Vec::new(),
            motion: Motion::default(),
            screen: (1000, 1000),
            ours_at: Vec::new(),
            windows: Vec::new(),
            landed_on: Vec::new(),
            landed: Vec::new(),
            no_activate: false,
            mouse_keys: false,
            mouse_key_steps: (0, 0),
            windows_unreadable: false,
            window_looks: 0,
        }));
        let host = FakeHost {
            world: shared.clone(),
            desk: FakeDesk(shared.clone()),
            sendinput: FakeSendInput(shared.clone()),
            keyboard: FakeKeyboard(shared.clone()),
        };
        let mut state = State::new(FakeDevice(shared.clone()));
        state.motion = shared.lock().unwrap().motion.clone();
        let mut rt = HidRuntime::new(state, host);
        let mut follow = Follow::with(Box::new(FakePerson(shared.clone())));
        follow.begin(&mut FakeKeyboard(shared.clone()), t0);
        rt.typist.follow = Arc::new(Mutex::new(follow));
        Self {
            rt,
            shared,
            now: t0,
            t0,
        }
    }

    pub(crate) fn world(&self) -> MutexGuard<'_, World> {
        world(&self.shared)
    }

    /// Windows 10: it drops the left button after typing keys, and the router knows.
    pub(crate) fn windows_10(&mut self) {
        self.world().drops_left = true;
        self.rt.state.left_dropped_after_typing = true;
    }

    /// Plan moves with the real planner against a simulated 3600×2400 cursor at `dpi` (see
    /// [`Cursor`]).
    pub(crate) fn plan_moves(&mut self, dpi: u32) {
        let mut sim = SimCursor::new(dpi, self.now);
        let mut sync = CursorSync::new();
        sync.begin_session(&mut sim, self.now);
        self.world().cursor = Some(Cursor { sync, sim });
    }

    /// [`Self::plan_moves`] with `monitor` beside the primary at `monitor_dpi`, and the session's
    /// picture on it — for the router and the planner both, as the backend sets them per event.
    pub(crate) fn plan_moves_on(
        &mut self,
        dpi: u32,
        monitor: crate::cursor_sync::Space,
        monitor_dpi: u32,
    ) {
        let mut sim = SimCursor::new(dpi, self.now);
        sim.monitors.push((monitor, monitor_dpi));
        let mut sync = CursorSync::new();
        sync.begin_session(&mut sim, self.now);
        sync.set_monitor(Some(monitor));
        self.world().cursor = Some(Cursor { sync, sim });
        self.rt.set_monitor(Some(monitor));
    }

    /// Where a press sent now would land, as the guard of AFKLink's own windows judges it: the
    /// router's pending placement's pixel, else the planner's press target.
    pub(crate) fn press_target(&mut self) -> Option<(i32, i32)> {
        if let Some(pixel) = self.rt.placement_target() {
            return Some(pixel);
        }
        let now = self.now;
        let mut w = self.world();
        let cursor = w.cursor.as_mut()?;
        cursor.sim.now = cursor.sim.now.max(now);
        cursor.sync.press_target(&mut cursor.sim, now)
    }

    /// Where the wheel or Mouse Keys sent now would act, as the guard of AFKLink's own windows
    /// judges them: the planner's press target alone.
    pub(crate) fn cursor_target(&mut self) -> Option<(i32, i32)> {
        let now = self.now;
        let mut w = self.world();
        let cursor = w.cursor.as_mut()?;
        cursor.sim.now = cursor.sim.now.max(now);
        cursor.sync.press_target(&mut cursor.sim, now)
    }

    /// The session's picture moves to `monitor` (`None`: the primary), as the backend tells the
    /// router and the planner with the next event.
    pub(crate) fn set_monitor(&mut self, monitor: Option<crate::cursor_sync::Space>) {
        if let Some(cursor) = self.world().cursor.as_mut() {
            cursor.sync.set_monitor(monitor);
        }
        self.rt.set_monitor(monitor);
    }

    /// The lowest numbered move a cursor report taken now would say does not show yet: the
    /// planner's answer for a fresh look at the simulated cursor, at the world's time.
    pub(crate) fn unshown(&self) -> Option<u32> {
        let mut w = self.world();
        let now = w.now;
        let cursor = w.cursor.as_mut().unwrap();
        cursor.sim.now = cursor.sim.now.max(now);
        let look = cursor.sim.look().unwrap();
        cursor.sync.unshown((look.x, look.y), now)
    }

    /// Where the simulated cursor is, everything sent having shown.
    pub(crate) fn cursor_at(&self) -> (i32, i32) {
        let mut w = self.world();
        let now = w.now;
        let cursor = w.cursor.as_mut().unwrap();
        cursor.sim.now = cursor.sim.now.max(now);
        cursor.sim.drain();
        cursor.sim.position()
    }

    pub(crate) fn sync(&mut self) {
        let mut now = self.now;
        let mut w = self.world();
        if !w.write_takes.is_zero() {
            now = now.max(w.now);
        }
        w.arrive(now);
        w.settle();
        drop(w);
        self.now = now;
    }

    /// Move the clock to `ms` after the start, working the queue on the way.
    pub(crate) fn at(&mut self, ms: u64) {
        let end = self.t0 + Duration::from_millis(ms);
        assert!(end >= self.now, "the clock only goes forward");
        loop {
            self.sync();
            match self.rt.step(self.now) {
                Some(next) if next <= end => self.now = next,
                _ => break,
            }
        }
        self.now = end;
        self.sync();
    }

    /// Work the queue until it is empty; returns when that was, in ms.
    pub(crate) fn run(&mut self) -> u64 {
        loop {
            self.sync();
            match self.rt.step(self.now) {
                Some(next) => {
                    assert!(
                        next.saturating_duration_since(self.t0) < Duration::from_secs(600),
                        "the queue never drains"
                    );
                    self.now = next;
                }
                None => return ms(self.now.saturating_duration_since(self.t0)),
            }
        }
    }

    /// An event from the viewer, now.
    pub(crate) fn inject(&mut self, event: InputMessage) -> Result<()> {
        self.sync();
        self.rt.admit(&event, self.now)
    }

    pub(crate) fn game_text(&mut self, text: &str) {
        self.inject(InputMessage::Text {
            text: text.into(),
            game: Some(true),
        })
        .unwrap();
    }

    pub(crate) fn key(&mut self, code: &str, down: bool) -> Result<()> {
        self.key_from(code, down, None)
    }

    /// A key the viewer tagged as one of its own (`k.src`), or not (`None`).
    pub(crate) fn key_from(
        &mut self,
        code: &str,
        down: bool,
        src: Option<afklink_protocol::KeySource>,
    ) -> Result<()> {
        self.inject(InputMessage::Key {
            d: u8::from(down),
            code: code.into(),
            key: None,
            mods: None,
            src,
        })
    }

    pub(crate) fn button(&mut self, b: u8, down: bool) -> Result<()> {
        self.inject(if down {
            InputMessage::Down { b }
        } else {
            InputMessage::Up { b }
        })
    }

    pub(crate) fn release_all(&mut self) {
        self.sync();
        self.rt.release_all();
    }
}
