//! Game text typed as key presses through the HID driver: `text` with `game: true`.
//!
//! A game that reads the keyboard through raw input sees only keys and ignores `SendInput`'s
//! Unicode text, so a chat line from the viewer's game mode is typed one key at a time, on the PC's
//! own layout, through the FakerInput keyboard. [`super::HidRuntime::admit`] brings text here only
//! when it is marked `game`, the driver is open and HID may drive the desktop.
//!
//! A character becomes a key on the focused window's layout ([`Keyboard::focused_layout`]):
//! `VkKeyScanExW` gives the virtual key and Shift/AltGr, `MapVirtualKeyExW` the scan code,
//! [`scan_to_usage`] the HID usage, and `ToUnicodeEx` (flag 4, state untouched) checks the key really
//! makes it — refusing dead keys and retrying the other Shift under Caps Lock (including a Caps Lock
//! this agent just sent, [`Memory::caps_pressed`]). AltGr goes as left Ctrl + right Alt; keypad and
//! national extra keys count as not producible.
//!
//! A character only another installed layout types switches the window to it, as a person would:
//! `WM_INPUTLANGCHANGEREQUEST` first, then, unconfirmed after [`SWITCH_CONFIRM`], the user's own
//! language hotkey, at most once per layout and never again in a window where it did nothing.
//! Win+Space and the grave accent are never pressed (Start menu, game consoles). When nothing
//! works, the character goes by Unicode in its place.
//!
//! A worker ([`super::HidRuntime::step`]) types with [`MODIFIER_LEAD`], [`KEY_HOLD`] and [`KEY_GAP`];
//! `inject` only queues, so the session's event task never sleeps. Keys, clicks and further text
//! wait behind queued text so an Enter cannot overtake its line; moves and the wheel go at once
//! until a click or key waits, and then everything keeps its order (a wheel waits for held
//! modifiers, [`Typist::held_wheels`]). What waited goes as soon as its turn comes, without the gaps it
//! came with: under a stream of moves the queue would never drain, and every wait would add up.
//!
//! Before every report the worker reads the desktop afresh: on the secure desktop, another session
//! or an unconfirmed desktop, the queue is dropped and everything held released, so a queued Enter
//! never confirms a prompt. Each report carries the panel's held keys and restores them after; with
//! Ctrl, Alt or Win held (or Shift held through `SendInput`) the message goes by Unicode. So does a
//! character whose key would press one of the owner's hotkeys (`afklink_core::owner_hotkeys`): one on
//! AltGr, or any while Ctrl+Alt is held at the PC.
//!
//! The PC's layout following the viewer's keys ([`super::follow`]) presses the hotkey here too: a
//! [`TextJob`] with no text ([`TextJob::switch`]) ahead of the key that needs the layout. While keys
//! wait for it ([`Typist::following`]) moves pass, and nothing is said per switch or per key.
//!
//! Newlines are dropped and iOS typography becomes ASCII; emoji and control characters go by
//! Unicode. A failed write stops typing and, like `ra`, the session's end or a desktop HID may not
//! drive, drops the queue together with a full release, so no key-up is lost while its key is down.
//!
//! Logs never carry a character, key, scan code or usage, nor anything per character or report: a
//! chat line may be a password. Per message and per burst, counts only; path changes, Caps Lock and
//! layout switches at `debug`.

use std::collections::{BTreeSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use afklink_core::owner_hotkeys::HotkeyGuard;
use afklink_core::sync::lock;
use afklink_protocol::InputMessage;

use super::follow::{Follow, LayoutSwitch, NotTaken, Place};
use super::locks::LockKey;
use super::{check_keyboard, key, waiting, Driver, Host, State, Target};
use crate::key_log::{self, Names};
use crate::landing::{a_text, may_land, Own};

/// How far ahead of a key its modifiers change: pressed for it, or released for the next one.
pub(crate) const MODIFIER_LEAD: Duration = Duration::from_millis(10);
/// How long a typed key stays down: long enough for a game that polls the keyboard once a frame.
pub(crate) const KEY_HOLD: Duration = Duration::from_millis(30);
/// The pause after a typed key goes up, before the next character.
pub(crate) const KEY_GAP: Duration = Duration::from_millis(20);
/// How long a layout switch is waited for, per method and per press of the language hotkey.
pub(crate) const SWITCH_CONFIRM: Duration = Duration::from_millis(300);
/// From one press of the language hotkey to the next while a window learns of a layout just put. As
/// measured: it does 0.3 to 1.0 s after, by one to four presses.
pub(crate) const LEARN_GAP: Duration = Duration::from_millis(120);
/// How often the focused window's layout is looked at while a switch is being confirmed.
pub(crate) const SWITCH_POLL: Duration = Duration::from_millis(10);
/// A key or mouse button the viewer releases through the driver sooner than this after pressing it
/// is released this long after the press: a phone's Enter or Backspace tap, or a tap on the
/// trackpad, is down and up in one breath, and a game that polls once a frame never sees it.
pub(crate) const TAP_MIN_HOLD: Duration = Duration::from_millis(30);

/// The earliest time a confirmed HID press may be released. Each caller retains
/// its own queue and any additional policy about when a new press can start.
#[derive(Clone, Copy)]
pub struct PressHold(Instant);

impl PressHold {
    pub const MINIMUM: Duration = TAP_MIN_HOLD;

    pub fn new(at: Instant) -> Self {
        Self(at)
    }

    pub fn release_at(self) -> Instant {
        self.0 + Self::MINIMUM
    }

    pub(super) fn elapsed(self, now: Instant) -> Duration {
        now.saturating_duration_since(self.0)
    }
}
/// Characters the typing queue holds at most (about 13 s of typing); text beyond it goes by
/// Unicode, in its turn.
pub(crate) const MAX_QUEUED_CHARS: usize = 256;
/// Entries (texts and the input waiting behind them) the queue holds at most; past it, everything
/// queued is sent at once, in order, text by Unicode.
pub(crate) const MAX_QUEUED_JOBS: usize = 1024;
/// How long a Caps Lock press sent through the driver is trusted over a read that does not show it
/// yet (the focused window has not read its key message).
pub(crate) const CAPS_SETTLE: Duration = Duration::from_millis(500);
/// Game wheels held for the typing's modifiers at most; past it the oldest is dropped (counted).
const MAX_HELD_WHEELS: usize = 64;
/// Layout switches tried for one character before it goes by Unicode (the focus may move under us).
const MAX_SWITCHES_PER_CHAR: u8 = 2;
/// After the viewer's own Alt+Shift or Ctrl+Shift goes from the queue, how long the next key waits
/// for the window's layout to show it (15 ms measured): what waited has lost the gaps it came with.
const CHORD_SETTLE: Duration = Duration::from_millis(30);
/// How long a key behind a typed line waits after the viewer's own Alt or Win goes up, or a click:
/// Windows brings the other window to the front meanwhile.
const FRONT_SETTLE: Duration = Duration::from_millis(150);
/// How long after the last typed thing went out a click or Tab still has that pause. Later it may be one
/// of a fight: only the first has a pause then, at most the person's own ([`Typist::lands_from`]).
const TYPED_LATELY: Duration = Duration::from_millis(500);
/// Alt and Win, either side.
const WINDOW_MODIFIERS: u8 = 0xCC;

/// HID keyboard modifier bits.
pub(crate) const LCTRL: u8 = 0x01;
pub(crate) const LSHIFT: u8 = 0x02;
pub(crate) const LALT: u8 = 0x04;
pub(crate) const RSHIFT: u8 = 0x20;
pub(crate) const RALT: u8 = 0x40;
pub(super) const SHIFTS: u8 = LSHIFT | RSHIFT;
/// Ctrl, Alt and Win on either side: held, they turn a typed key into a shortcut.
pub(super) const SHORTCUT_MODIFIERS: u8 = !SHIFTS;
/// AltGr, as a keyboard with one sends it.
const ALTGR: u8 = LCTRL | RALT;

/// A keyboard layout (`HKL`), as a number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Hkl(pub(crate) usize);

impl Hkl {
    /// The language id (the low word), which the log names a layout by: `0409` English (US),
    /// `0419` Russian.
    pub(crate) fn lang(self) -> u16 {
        (self.0 & 0xffff) as u16
    }
}

/// The key state [`Keyboard::produces`] asks about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct KeyState {
    pub(crate) shift: bool,
    pub(crate) altgr: bool,
    pub(crate) caps: bool,
}

/// What a key makes, as `ToUnicodeEx` answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Produced {
    /// One UTF-16 unit.
    Char(u16),
    /// A dead key: it would wait for the next key.
    Dead,
    /// Nothing, or more than one unit.
    Other,
}

/// The keys that switch the input language, from `HKCU\Keyboard Layout\Toggle`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LanguageHotkey {
    /// `1`, Windows' default: left Alt + Shift.
    AltShift,
    /// `2`: Ctrl + Shift.
    CtrlShift,
    /// `4`: the grave accent key. Never pressed (it opens games' consoles).
    Grave,
    /// `3` (none), or a value this build does not know.
    Off,
}

impl LanguageHotkey {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::AltShift => "alt+shift",
            Self::CtrlShift => "ctrl+shift",
            Self::Grave => "grave",
            Self::Off => "none",
        }
    }
}

/// The setting as Windows stores it: `Language Hotkey`, else the older `Hotkey`, else Windows'
/// default (Alt+Shift). An unknown value presses nothing.
pub(crate) fn parse_hotkey(language_hotkey: Option<&str>, hotkey: Option<&str>) -> LanguageHotkey {
    match language_hotkey.or(hotkey).map(str::trim) {
        None => LanguageHotkey::AltShift,
        Some("1") => LanguageHotkey::AltShift,
        Some("2") => LanguageHotkey::CtrlShift,
        Some("4") => LanguageHotkey::Grave,
        Some(_) => LanguageHotkey::Off,
    }
}

/// The PC's keyboard layouts. The agent's is `layouts::WinKeyboard`; tests use fakes.
pub(crate) trait Keyboard {
    /// The layout of the thread that owns the focused window — the foreground thread's focus
    /// window, else its active window, else the foreground window. `None` when there is none.
    fn focused_layout(&mut self) -> Option<Hkl>;
    /// The focused window as a number, only to tell one window from another.
    fn focus(&mut self) -> Option<usize>;
    /// The top-level window the focused one is in.
    fn top_level(&mut self) -> Option<usize>;
    /// That top-level window is AFKLink's own.
    fn own_window(&mut self) -> bool;
    /// The installed layouts, in Windows' order (`GetKeyboardLayoutList`).
    fn installed_layouts(&mut self) -> Vec<Hkl>;
    /// `VkKeyScanExW`: the virtual key that types `ch` on `hkl`, and its shift state (1 Shift,
    /// 2 Ctrl, 4 Alt; 6 is AltGr).
    fn vk_for_char(&mut self, ch: u16, hkl: Hkl) -> Option<(u8, u8)>;
    /// `MapVirtualKeyExW(MAPVK_VK_TO_VSC_EX)`: the key's set-1 scan code, an `E0`/`E1` prefix in the
    /// high byte; 0 when it has none.
    fn scan_for_vk(&mut self, vk: u8, hkl: Hkl) -> u16;
    /// `MapVirtualKeyExW(MAPVK_VSC_TO_VK_EX)`: the virtual key of a set-1 scan code; 0 for none.
    fn vk_for_scan(&mut self, scan: u16, hkl: Hkl) -> u8;
    /// `ToUnicodeEx` with flag 4 (the keyboard state untouched): what the key makes in `state`.
    fn produces(&mut self, vk: u8, scan: u16, state: KeyState, hkl: Hkl) -> Produced;
    /// Whether Caps Lock is on, as the focused window's thread sees it.
    fn caps_lock(&mut self) -> bool;
    /// Whether the lock is on, by a plain query that touches no other thread; `None`: not known. May
    /// lag behind a press ([`super::locks`]).
    fn lock_on(&mut self, lock: LockKey) -> Option<bool>;
    /// Ask the focused window (else the foreground one) to switch to `hkl`
    /// (`WM_INPUTLANGCHANGEREQUEST`). An error says why nothing was posted.
    fn request_layout(&mut self, hkl: Hkl) -> Result<(), String>;
    /// The configured language hotkey, or the registry's error code. Never logged here: it is read at
    /// the moment of a switch.
    fn language_hotkey(&mut self) -> Result<LanguageHotkey, u32>;
}

/// How one character is typed on one layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Stroke {
    pub(crate) usage: u8,
    pub(crate) shift: bool,
    pub(crate) altgr: bool,
}

/// Why a layout cannot type a character.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unproducible {
    /// No key makes it (or it is outside the Basic Multilingual Plane).
    NoKey,
    /// Only with Ctrl or Alt alone, or another modifier the driver does not send.
    Modifiers,
    /// The key has no scan code.
    NoScanCode,
    /// The key is not one of the driver's typing keys.
    NotTypingKey,
    /// A dead key.
    DeadKey,
    /// The key does not make the character after all.
    Mismatch,
}

/// The HID usage of the key a set-1 scan code names — only for the keys that type characters: the
/// digit row, the letters, the punctuation, Space and the ISO key beside left Shift. Anything else —
/// an `E0` key, the keypad (whose keys change with Num Lock), the keys past the driver's descriptor
/// (it ends at usage 0x65) — is `None`: not producible.
pub(crate) fn scan_to_usage(scan: u16) -> Option<u8> {
    let usage = match scan {
        0x02..=0x0A => scan - 0x02 + 0x1E, // 1..9
        0x0B => 0x27,                      // 0
        0x0C => 0x2D,                      // Minus
        0x0D => 0x2E,                      // Equal
        0x10 => 0x14,                      // Q
        0x11 => 0x1A,                      // W
        0x12 => 0x08,                      // E
        0x13 => 0x15,                      // R
        0x14 => 0x17,                      // T
        0x15 => 0x1C,                      // Y
        0x16 => 0x18,                      // U
        0x17 => 0x0C,                      // I
        0x18 => 0x12,                      // O
        0x19 => 0x13,                      // P
        0x1A => 0x2F,                      // BracketLeft
        0x1B => 0x30,                      // BracketRight
        0x1E => 0x04,                      // A
        0x1F => 0x16,                      // S
        0x20 => 0x07,                      // D
        0x21 => 0x09,                      // F
        0x22 => 0x0A,                      // G
        0x23 => 0x0B,                      // H
        0x24 => 0x0D,                      // J
        0x25 => 0x0E,                      // K
        0x26 => 0x0F,                      // L
        0x27 => 0x33,                      // Semicolon
        0x28 => 0x34,                      // Quote
        0x29 => 0x35,                      // Backquote
        0x2B => 0x31,                      // Backslash (the ISO key there is scan 2B too)
        0x2C => 0x1D,                      // Z
        0x2D => 0x1B,                      // X
        0x2E => 0x06,                      // C
        0x2F => 0x19,                      // V
        0x30 => 0x05,                      // B
        0x31 => 0x11,                      // N
        0x32 => 0x10,                      // M
        0x33 => 0x36,                      // Comma
        0x34 => 0x37,                      // Period
        0x35 => 0x38,                      // Slash
        0x39 => 0x2C,                      // Space
        0x56 => 0x64,                      // IntlBackslash
        _ => return None,
    };
    Some(usage as u8)
}

/// The scan codes of the keypad's digits and decimal point, whose virtual keys Num Lock chooses: in
/// the order of their usages, 1 to 9, 0 and the point.
pub(crate) const KEYPAD: [u16; 11] = [
    0x4F, 0x50, 0x51, 0x4B, 0x4C, 0x4D, 0x47, 0x48, 0x49, 0x52, 0x53,
];

/// [`scan_to_usage`] backwards, and [`KEYPAD`]'s.
pub(super) fn usage_to_scan(usage: u8) -> Option<u16> {
    let keypad = usage.checked_sub(0x59);
    if let Some(&scan) = keypad.and_then(|i| KEYPAD.get(usize::from(i))) {
        return Some(scan);
    }
    (0x02..=0x56).find(|&scan| scan_to_usage(scan) == Some(usage))
}

/// How to type `ch` on `hkl` with Caps Lock `caps`, or why it cannot be typed there.
pub(crate) fn stroke_on(
    kb: &mut dyn Keyboard,
    ch: char,
    hkl: Hkl,
    caps: bool,
) -> Result<Stroke, Unproducible> {
    let unit = u16::try_from(u32::from(ch)).map_err(|_| Unproducible::NoKey)?;
    let (vk, state) = kb.vk_for_char(unit, hkl).ok_or(Unproducible::NoKey)?;
    let shift = state & 1 != 0;
    let altgr = match state & !1 {
        0 => false,
        6 => true,
        _ => return Err(Unproducible::Modifiers),
    };
    let scan = kb.scan_for_vk(vk, hkl);
    if scan == 0 {
        return Err(Unproducible::NoScanCode);
    }
    let usage = scan_to_usage(scan).ok_or(Unproducible::NotTypingKey)?;
    let mut makes = |shift| kb.produces(vk, scan, KeyState { shift, altgr, caps }, hkl);
    match makes(shift) {
        Produced::Char(c) if c == unit => {
            return Ok(Stroke {
                usage,
                shift,
                altgr,
            })
        }
        Produced::Dead => return Err(Unproducible::DeadKey),
        _ => {}
    }
    // Caps Lock turns the letter keys' case, and `VkKeyScanExW` does not know it is on: the other
    // Shift makes the character.
    if caps {
        match makes(!shift) {
            Produced::Char(c) if c == unit => {
                return Ok(Stroke {
                    usage,
                    shift: !shift,
                    altgr,
                })
            }
            Produced::Dead => return Err(Unproducible::DeadKey),
            _ => {}
        }
    }
    Err(Unproducible::Mismatch)
}

/// Layouts in the order they were last used, most recent first.
#[derive(Debug, Default)]
pub(crate) struct Recent(Vec<Hkl>);

impl Recent {
    const KEEP: usize = 8;

    pub(crate) fn touch(&mut self, hkl: Hkl) {
        self.0.retain(|&h| h != hkl);
        self.0.insert(0, hkl);
        self.0.truncate(Self::KEEP);
    }

    fn rank(&self, hkl: Hkl) -> usize {
        self.0.iter().position(|&h| h == hkl).unwrap_or(usize::MAX)
    }
}

/// The installed layout other than `current` (and those that already failed to switch) that types
/// `ch`: the most recently used first, then Windows' order.
pub(crate) fn find_layout(
    kb: &mut dyn Keyboard,
    ch: char,
    installed: &[Hkl],
    current: Hkl,
    failed: &[Hkl],
    recent: &Recent,
    caps: bool,
) -> Option<Hkl> {
    pick_layout(installed, current, failed, recent, |h| {
        stroke_on(kb, ch, h, caps).is_ok()
    })
}

/// The first installed layout that `fits`, but `current` and `failed`: the most recently used first,
/// then Windows' order.
pub(super) fn pick_layout(
    installed: &[Hkl],
    current: Hkl,
    failed: &[Hkl],
    recent: &Recent,
    mut fits: impl FnMut(Hkl) -> bool,
) -> Option<Hkl> {
    let mut candidates: Vec<(usize, usize, Hkl)> = installed
        .iter()
        .enumerate()
        .filter(|&(_, &h)| h != current && !failed.contains(&h))
        .map(|(i, &h)| (recent.rank(h), i, h))
        .collect();
    candidates.sort_unstable_by_key(|&(rank, i, _)| (rank, i));
    candidates.into_iter().map(|(_, _, h)| h).find(|&h| fits(h))
}

/// Game text after the owner's normalisation.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Normalized {
    pub(crate) chars: Vec<char>,
    /// Line breaks dropped.
    pub(crate) newlines: usize,
    /// Typographic characters replaced with ASCII.
    pub(crate) replaced: usize,
}

/// Drop newlines (a chat line must not be sent early) and turn iOS typography into ASCII.
pub(crate) fn normalize(text: &str) -> Normalized {
    let mut out = Normalized {
        chars: Vec::with_capacity(text.len()),
        ..Normalized::default()
    };
    for c in text.chars() {
        let replacement = match c {
            '\r' | '\n' | '\u{85}' | '\u{2028}' | '\u{2029}' => {
                out.newlines += 1;
                continue;
            }
            '\u{2018}' | '\u{2019}' => "'",
            '\u{201C}' | '\u{201D}' => "\"",
            '\u{2013}' | '\u{2014}' => "-",
            '\u{2026}' => "...",
            '\u{A0}' => " ",
            c => {
                out.chars.push(c);
                continue;
            }
        };
        out.replaced += 1;
        out.chars.extend(replacement.chars());
    }
    out
}

/// Whether typing may use the driver right now, as the runtime sees it at each step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Gate {
    /// HID may drive the desktop.
    Hid,
    /// The desktop could not be confirmed before the message started: the whole message goes by
    /// Unicode (which Windows gates on its own). Mid-message the runtime drops and releases instead.
    Unknown,
    /// The device stopped accepting writes: the rest goes by Unicode, with nothing written.
    Unusable,
}

/// Which way a message went, for the path line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TextPath {
    Hid,
    Unicode(&'static str),
}

/// Says which way game text goes, at `debug` when it changes and at `trace` otherwise: a phone sends
/// text as it is typed, a message a character, so one line per message would be one per keystroke.
#[derive(Debug, Default)]
pub(crate) struct PathLog {
    last: Option<TextPath>,
}

impl PathLog {
    pub(crate) fn note(&mut self, path: TextPath) {
        let (via, reason) = match path {
            TextPath::Hid => ("hid", "keys through the driver"),
            TextPath::Unicode(reason) => ("unicode", reason),
        };
        if self.last == Some(path) {
            tracing::trace!(via, reason, "game text path");
            return;
        }
        self.last = Some(path);
        tracing::debug!(via, reason, "game text path");
    }
}

/// What typing remembers between messages, for the life of the open device (the session).
#[derive(Debug, Default)]
pub(crate) struct Memory {
    pub(crate) recent: Recent,
    /// The window that last ignored `WM_INPUTLANGCHANGEREQUEST`: it gets the hotkey straight away.
    pub(crate) message_ignored_by: Option<usize>,
    /// Windows where the language hotkey changed nothing: never pressed there again.
    hotkey_failed: Vec<usize>,
    /// Those of them already said so at `debug` (then `trace`).
    hotkey_failed_said: Vec<usize>,
    pub(crate) path: PathLog,
    /// The Caps Lock state the last message typed with.
    caps_known: Option<bool>,
    /// Caps Lock presses sent through the driver since, and when the last one went.
    caps_presses: u32,
    caps_pressed_at: Option<Instant>,
    /// The layouts put for the connection ([`super::language`]): the viewer's languages, never named.
    pub(super) connections: Vec<Hkl>,
}

impl Memory {
    /// For the log: a layout's language.
    fn named(&self, hkl: Hkl) -> Named {
        let ours = self.connections.contains(&hkl);
        if ours {
            Named::Connections
        } else {
            Named::Lang(hkl.lang())
        }
    }

    /// The same of the layout itself.
    fn named_whole(&self, hkl: Hkl) -> Named {
        let ours = self.connections.contains(&hkl);
        if ours {
            Named::Connections
        } else {
            Named::Whole(hkl.0 as u32)
        }
    }

    /// A Caps Lock press went out through the driver: a panel key, queued or not, or the one before a
    /// key that needs it (`super::locks`). Not logged: that one would mark a place in what is typed.
    pub(crate) fn caps_pressed(&mut self, now: Instant) {
        self.caps_presses += 1;
        self.caps_pressed_at = Some(now);
    }

    /// The Caps Lock state to type with: `read` (the focused window's own), unless a Caps Lock press
    /// this agent sent within [`CAPS_SETTLE`] should have toggled it and the window has not read that
    /// press yet — then the expected state.
    fn resolve_caps(&mut self, read: bool, now: Instant) -> (bool, &'static str) {
        let expected = match (self.caps_known, self.caps_pressed_at) {
            (Some(known), Some(at))
                if self.caps_presses > 0 && now.saturating_duration_since(at) < CAPS_SETTLE =>
            {
                Some(known ^ (self.caps_presses % 2 == 1))
            }
            _ => None,
        };
        let resolved = match expected {
            Some(want) if want != read => (
                want,
                "expected: the window has not read the driver's Caps Lock press yet",
            ),
            _ => (read, "read from the focused window"),
        };
        self.caps_known = Some(resolved.0);
        self.caps_presses = 0;
        self.caps_pressed_at = None;
        resolved
    }

    fn hotkey_failed_in(&self, window: Option<usize>) -> bool {
        window.is_some_and(|w| self.hotkey_failed.contains(&w))
    }

    fn note_hotkey_failed(&mut self, window: Option<usize>) {
        if let Some(w) = window {
            if !self.hotkey_failed.contains(&w) {
                self.hotkey_failed.push(w);
            }
        }
    }

    /// Whether this window's dead hotkey is said for the first time (then `debug`, later `trace`).
    fn first_say_hotkey_failed(&mut self, window: Option<usize>) -> bool {
        match window {
            Some(w) if !self.hotkey_failed_said.contains(&w) => {
                self.hotkey_failed_said.push(w);
                true
            }
            _ => false,
        }
    }
}

/// Why one character went by Unicode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Why {
    /// A control character, or one outside the Basic Multilingual Plane (emoji).
    Control,
    /// The focused window's layout could not be read.
    NoLayout,
    /// The panel holds its key.
    Held,
    /// The panel holds six keys: no room in the report.
    Rollover,
    /// The report would be a sequence Windows reserves.
    System,
    /// No installed layout types it, or its key would press the owner's hotkey: counted together,
    /// since a count of the latter alone would name the key.
    Unproducible,
    /// The layout that types it could not be switched to.
    SwitchFailed,
}

/// What typing did, for the burst's line.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Tally {
    /// Characters typed as keys.
    pub(crate) hid: u32,
    /// Characters sent by Unicode, for any reason.
    pub(crate) unicode: u32,
    /// Of those: whole messages (Ctrl/Alt/Win held, target unknown, device unusable).
    pub(crate) whole: u32,
    /// Of those: the rest of a message after the device became unusable, or a queue sent at once.
    pub(crate) abandoned: u32,
    pub(crate) control: u32,
    pub(crate) no_layout: u32,
    pub(crate) held: u32,
    pub(crate) rollover: u32,
    pub(crate) system: u32,
    pub(crate) unproducible: u32,
    pub(crate) switch_failed: u32,
    /// Layout switches confirmed, and the time they took.
    pub(crate) switches: u32,
    pub(crate) switch_ms: u64,
    /// Language hotkey presses among them.
    pub(crate) hotkey_presses: u32,
}

impl Tally {
    fn count(&mut self, why: Why) {
        let slot = match why {
            Why::Control => &mut self.control,
            Why::NoLayout => &mut self.no_layout,
            Why::Held => &mut self.held,
            Why::Rollover => &mut self.rollover,
            Why::System => &mut self.system,
            Why::Unproducible => &mut self.unproducible,
            Why::SwitchFailed => &mut self.switch_failed,
        };
        *slot += 1;
    }

    fn add(&mut self, other: &Tally) {
        self.hid += other.hid;
        self.unicode += other.unicode;
        self.whole += other.whole;
        self.abandoned += other.abandoned;
        self.control += other.control;
        self.no_layout += other.no_layout;
        self.held += other.held;
        self.rollover += other.rollover;
        self.system += other.system;
        self.unproducible += other.unproducible;
        self.switch_failed += other.switch_failed;
        self.switches += other.switches;
        self.switch_ms += other.switch_ms;
        self.hotkey_presses += other.hotkey_presses;
    }
}

fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// Text through the old path. Its error is only ever a log line: the text is not replayed.
fn send_unicode<H: Host>(host: &H, text: String) {
    if let Err(error) = host
        .sendinput()
        .inject(&InputMessage::Text { text, game: None })
    {
        tracing::debug!(%error, "game text: the Unicode fallback failed");
    }
}

/// What the runtime lends a text job for one step.
pub(super) struct Cx<'a, D, H> {
    pub(super) state: &'a mut State<D>,
    pub(super) host: &'a mut H,
    pub(super) memory: &'a mut Memory,
    pub(super) gate: Gate,
    /// The owner's hotkeys, which no typed key may press.
    pub(super) hotkeys: Option<&'a HotkeyGuard>,
    /// A wheel waits for the typing's modifiers: let them up at the next character boundary.
    pub(super) yield_modifiers: bool,
}

/// What a step of a text job came to.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Advance {
    /// Call again at this time.
    Wait(Instant),
    /// The message is typed (the held state is restored).
    Done,
    /// Typing must stop: the caller drops everything queued and releases everything held.
    Stopped(Stop),
}

/// Why typing stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stop {
    /// A driver write failed (it warned already).
    WriteFailed,
    /// A report would have been a sequence Windows reserves (it is never written).
    Refused,
    /// The desktop was no longer one HID may drive, looked at just before a report.
    Target,
    /// The text would go into a window of AFKLink's now, which its session may not type in.
    OwnWindow,
}

impl Stop {
    pub(crate) fn reason(self) -> &'static str {
        match self {
            Self::WriteFailed => "a driver write failed while typing",
            Self::Refused => "a keyboard report was refused (a reserved key sequence)",
            Self::Target => "the desktop changed before a typed report",
            Self::OwnWindow => "kept from an AFKLink window",
        }
    }
}

/// One message being typed.
pub(crate) struct TextJob {
    chars: Vec<char>,
    /// What keeps the text's session from AFKLink's own windows.
    own: Own,
    /// No text: only this switch by the language hotkey, for the key queued behind it.
    switch: Option<LayoutSwitch>,
    /// Whether that switch took, once it was tried.
    taken: Option<Result<(), NotTaken>>,
    /// The hotkey's chord went down.
    chord_sent: bool,
    /// The next character to type.
    next: usize,
    phase: Phase,
    /// When the phase is due.
    due: Instant,
    queued_at: Instant,
    /// The panel's held modifiers and keys when typing began: in every report, restored at the end.
    base_mods: u8,
    base_keys: BTreeSet<u8>,
    /// The modifiers in the last report.
    mods: u8,
    /// The device holds more than the panel's keys: a typed key or modifiers are down.
    extra: bool,
    caps: bool,
    installed: Vec<Hkl>,
    /// Layouts this message could not switch to.
    failed: Vec<Hkl>,
    /// Switches tried for the character at `next`.
    tries: u8,
    /// A key went down in this message (the emulated repeat was stopped).
    pressed: bool,
    tally: Tally,
}

enum Phase {
    Begin,
    Plan,
    /// The modifiers are set; the key goes down at `due`.
    Down(Stroke),
    /// The key is down; it goes up at `due`.
    Up,
    /// The held state is restored; the character at `next` goes by Unicode at `due`.
    Unicode,
    /// The held state is restored; everything from `next` goes by Unicode at `due`.
    Rest,
    Switch(Switch),
    /// Restore the held state.
    Finish,
    Done,
}

struct Switch {
    from: Hkl,
    to: Hkl,
    began: Instant,
    /// The time to a layout just put is up: on the way back to `from`, after this many presses.
    back_after: Option<usize>,
    stage: Stage,
}

enum Stage {
    /// Straight to the hotkey.
    Driver,
    /// Post the request.
    Post,
    /// The request is posted; wait for the layout.
    Message { until: Instant },
    /// Press the hotkey: `report` is the next of its reports.
    Hotkey {
        hotkey: LanguageHotkey,
        report: usize,
        presses: usize,
        before: Option<Hkl>,
    },
    /// The hotkey is pressed; wait for the layout to change.
    HotkeyWait {
        until: Instant,
        hotkey: LanguageHotkey,
        presses: usize,
        before: Option<Hkl>,
    },
}

/// One press of the language hotkey: `(modifiers, wait after)` per report, ending all released.
/// The grave accent is never pressed: it opens the console of many raw-input games.
pub(super) fn hotkey_reports(hotkey: LanguageHotkey) -> &'static [(u8, Duration)] {
    const ALT_SHIFT: [(u8, Duration); 4] = [
        (LALT, MODIFIER_LEAD),
        (LALT | LSHIFT, KEY_HOLD),
        (LALT, MODIFIER_LEAD),
        (0, Duration::ZERO),
    ];
    const CTRL_SHIFT: [(u8, Duration); 4] = [
        (LCTRL, MODIFIER_LEAD),
        (LCTRL | LSHIFT, KEY_HOLD),
        (LCTRL, MODIFIER_LEAD),
        (0, Duration::ZERO),
    ];
    match hotkey {
        LanguageHotkey::AltShift => &ALT_SHIFT,
        LanguageHotkey::CtrlShift => &CTRL_SHIFT,
        LanguageHotkey::Grave | LanguageHotkey::Off => &[],
    }
}

/// For the log: a layout's language id, `0419`, or the whole of it.
enum Named {
    Connections,
    Lang(u16),
    Whole(u32),
}

impl std::fmt::Display for Named {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Connections => f.write_str("the connection's"),
            Self::Lang(lang) => write!(f, "{lang:04x}"),
            Self::Whole(whole) => write!(f, "{whole:08x}"),
        }
    }
}

impl TextJob {
    pub(crate) fn new(chars: Vec<char>, now: Instant) -> Self {
        Self {
            chars,
            own: Own::default(),
            switch: None,
            taken: None,
            chord_sent: false,
            next: 0,
            phase: Phase::Begin,
            due: now,
            queued_at: now,
            base_mods: 0,
            base_keys: BTreeSet::new(),
            mods: 0,
            extra: false,
            caps: false,
            installed: Vec::new(),
            failed: Vec::new(),
            tries: 0,
            pressed: false,
            tally: Tally::default(),
        }
    }

    fn kept_by(mut self, own: &Own) -> Self {
        self.own.clone_from(own);
        self
    }

    /// Whether what this job types may still land: asked before everything it sends.
    fn may_land<H: Host>(&self, host: &mut H) -> Result<(), Stop> {
        if may_land(&self.own, &a_text(), host.desk(), None).is_ok() {
            Ok(())
        } else {
            Err(Stop::OwnWindow)
        }
    }

    /// Only a switch by the language hotkey ([`super::follow`]).
    fn switching(switch: LayoutSwitch, now: Instant) -> Self {
        Self {
            switch: Some(switch),
            ..Self::new(Vec::new(), now)
        }
    }

    /// The switch it was made for and whether it took; `None` for text, or when it was not tried.
    pub(super) fn switch_outcome(&self) -> Option<(LayoutSwitch, Result<(), NotTaken>)> {
        self.switch.zip(self.taken)
    }

    /// How often that switch pressed the hotkey, and the milliseconds it took.
    pub(super) fn pressed(&self) -> (u32, u64) {
        (self.tally.hotkey_presses, self.tally.switch_ms)
    }

    /// Until when a window may learn of the layout, if it was put just now.
    fn learns_by(&self) -> Option<Instant> {
        self.switch.filter(|switch| switch.new)?.by
    }

    /// Characters not typed yet (a key down counts as typed).
    pub(crate) fn remaining(&self) -> usize {
        let typing = usize::from(matches!(self.phase, Phase::Up));
        self.chars.len().saturating_sub(self.next + typing)
    }

    pub(crate) fn len(&self) -> usize {
        self.chars.len()
    }

    pub(crate) fn tally(&self) -> &Tally {
        &self.tally
    }

    /// Typing has begun: the held state it types over is taken.
    pub(crate) fn started(&self) -> bool {
        !matches!(self.phase, Phase::Begin)
    }

    /// The device holds only the panel's keys and modifiers: nothing typed is down.
    pub(crate) fn clean(&self) -> bool {
        !self.extra
    }

    /// Everything due by `now`.
    pub(super) fn advance<D: Driver, H: Host>(
        &mut self,
        now: Instant,
        cx: &mut Cx<'_, D, H>,
    ) -> Advance {
        loop {
            if self.due > now {
                return Advance::Wait(self.due);
            }
            // Before every step, a layout's switch and what is held restored included: a stop
            // releases everything, so nothing typed stays down.
            if !matches!(self.phase, Phase::Done) {
                if let Err(stop) = self.may_land(cx.host) {
                    return Advance::Stopped(stop);
                }
            }
            if cx.gate != Gate::Hid
                && !matches!(self.phase, Phase::Begin | Phase::Rest | Phase::Done)
            {
                if let Err(stop) = self.abandon(now, cx) {
                    return Advance::Stopped(stop);
                }
                continue;
            }
            let result = match std::mem::replace(&mut self.phase, Phase::Done) {
                Phase::Begin => {
                    self.begin(now, cx);
                    Ok(())
                }
                Phase::Plan => self.plan(now, cx),
                Phase::Down(stroke) => self.down(now, cx, stroke),
                Phase::Up => self.up(now, cx),
                Phase::Unicode => {
                    self.unicode(now, cx);
                    Ok(())
                }
                Phase::Rest => {
                    self.rest(now, cx);
                    Ok(())
                }
                Phase::Switch(switch) => self.switch(now, cx, switch),
                Phase::Finish => self.finish(now, cx),
                Phase::Done => return Advance::Done,
            };
            if let Err(stop) = result {
                return Advance::Stopped(stop);
            }
        }
    }

    /// Decide the message's path, and take the held state it types over.
    fn begin<D: Driver, H: Host>(&mut self, now: Instant, cx: &mut Cx<'_, D, H>) {
        self.due = now;
        if let Some(LayoutSwitch { from, to, .. }) = self.switch {
            if cx.gate != Gate::Hid {
                self.phase = Phase::Done;
                return;
            }
            self.base_mods = cx.state.held.modifiers;
            self.base_keys = cx.state.held.keys.clone();
            self.mods = self.base_mods;
            self.installed = cx.host.keyboard().installed_layouts();
            self.phase = Phase::Switch(Switch {
                from,
                to,
                began: now,
                back_after: None,
                stage: Stage::Driver,
            });
            return;
        }
        let whole = match cx.gate {
            Gate::Unusable => Some("the device is unusable"),
            Gate::Unknown => Some("HID target unknown"),
            Gate::Hid => {
                let panel = cx.state.held.modifiers;
                let sendinput = cx.host.sendinput().held_modifiers();
                if (panel | sendinput) & SHORTCUT_MODIFIERS != 0 {
                    Some("Ctrl, Alt or Win held")
                } else if sendinput & SHIFTS != 0 {
                    Some("Shift held through SendInput")
                } else {
                    None
                }
            }
        };
        if let Some(reason) = whole {
            cx.memory.path.note(TextPath::Unicode(reason));
            let n = count(self.chars.len());
            send_unicode(cx.host, self.chars.iter().collect());
            self.tally.unicode += n;
            self.tally.whole += n;
            self.next = self.chars.len();
            self.phase = Phase::Done;
            return;
        }
        cx.memory.path.note(TextPath::Hid);
        self.base_mods = cx.state.held.modifiers;
        self.base_keys = cx.state.held.keys.clone();
        self.mods = self.base_mods;
        let kb = cx.host.keyboard();
        let read = kb.caps_lock();
        self.installed = kb.installed_layouts();
        let current = kb.focused_layout();
        let (caps, source) = cx.memory.resolve_caps(read, now);
        self.caps = caps;
        tracing::debug!(caps, source, "game text: Caps Lock");
        if let Some(current) = current {
            cx.memory.recent.touch(current);
        }
        tracing::trace!(
            chars = self.chars.len(),
            waited_ms = millis(now.saturating_duration_since(self.queued_at)),
            layouts = self.installed.len(),
            lang = %cx.memory.named(current.unwrap_or(Hkl(0))),
            held_keys = self.base_keys.len(),
            "game text: typing through the driver"
        );
        self.phase = Phase::Plan;
    }

    /// The next character: how it is typed, or what must happen first.
    fn plan<D: Driver, H: Host>(
        &mut self,
        now: Instant,
        cx: &mut Cx<'_, D, H>,
    ) -> Result<(), Stop> {
        let Some(&ch) = self.chars.get(self.next) else {
            self.phase = Phase::Finish;
            return Ok(());
        };
        if cx.yield_modifiers && self.extra {
            // A wheel waits for the typing's modifiers: they go up now, it goes, and they come
            // back MODIFIER_LEAD ahead of this character.
            self.report(cx, self.base_mods, None)?;
            self.mods = self.base_mods;
            self.due = now + MODIFIER_LEAD;
            self.phase = Phase::Plan;
            return Ok(());
        }
        if ch.is_control() || u32::from(ch) > 0xFFFF {
            return self.by_unicode(now, cx, Why::Control);
        }
        let kb = cx.host.keyboard();
        let Some(current) = kb.focused_layout() else {
            return self.by_unicode(now, cx, Why::NoLayout);
        };
        match stroke_on(kb, ch, current, self.caps) {
            Ok(stroke) => {
                if self.base_keys.contains(&stroke.usage) {
                    return self.by_unicode(now, cx, Why::Held);
                }
                if self.base_keys.len() >= 6 {
                    return self.by_unicode(now, cx, Why::Rollover);
                }
                let need = self.need(stroke);
                let mut keys = self.base_keys.clone();
                keys.insert(stroke.usage);
                if check_keyboard(need, &keys).is_err() {
                    return self.by_unicode(now, cx, Why::System);
                }
                if self.mods != need {
                    self.report(cx, need, None)?;
                    self.mods = need;
                    self.due = now + MODIFIER_LEAD;
                }
                self.phase = Phase::Down(stroke);
                Ok(())
            }
            Err(_) => {
                if self.tries >= MAX_SWITCHES_PER_CHAR {
                    tracing::debug!(
                        tries = self.tries,
                        "game text: the layout keeps changing under the text; a character goes by \
                         Unicode"
                    );
                    return self.by_unicode(now, cx, Why::SwitchFailed);
                }
                let found = find_layout(
                    kb,
                    ch,
                    &self.installed,
                    current,
                    &self.failed,
                    &cx.memory.recent,
                    self.caps,
                );
                match found {
                    Some(to) => self.start_switch(now, cx, current, to),
                    None => {
                        // A layout that types it, but could not be switched to this message.
                        let why = if self
                            .failed
                            .iter()
                            .any(|&h| stroke_on(kb, ch, h, self.caps).is_ok())
                        {
                            Why::SwitchFailed
                        } else {
                            Why::Unproducible
                        };
                        self.by_unicode(now, cx, why)
                    }
                }
            }
        }
    }

    /// The modifiers a stroke needs over the panel's: a held Shift is lifted for a lowercase
    /// character, and kept (not doubled) for a capital.
    fn need(&self, stroke: Stroke) -> u8 {
        let mut mods = if !stroke.shift {
            self.base_mods & !SHIFTS
        } else if self.base_mods & SHIFTS != 0 {
            self.base_mods
        } else {
            self.base_mods | LSHIFT
        };
        if stroke.altgr {
            mods |= ALTGR;
        }
        mods
    }

    fn down<D: Driver, H: Host>(
        &mut self,
        now: Instant,
        cx: &mut Cx<'_, D, H>,
        stroke: Stroke,
    ) -> Result<(), Stop> {
        if self.presses_hotkey(cx, stroke) {
            return self.by_unicode(now, cx, Why::Unproducible);
        }
        self.report(cx, self.mods, Some(stroke.usage))?;
        self.due = now + KEY_HOLD;
        self.phase = Phase::Up;
        Ok(())
    }

    /// Whether the key about to go down would press one of the owner's hotkeys, with the text's own
    /// modifiers and those held at the PC: asked right before it. A key whose layout cannot be read
    /// might. Not logged: it would name the key.
    fn presses_hotkey<D: Driver, H: Host>(&self, cx: &mut Cx<'_, D, H>, stroke: Stroke) -> bool {
        let Some(hotkeys) = cx.hotkeys else {
            return false;
        };
        let kb = cx.host.keyboard();
        let vk = kb
            .focused_layout()
            .zip(usage_to_scan(stroke.usage))
            .map_or(0, |(layout, scan)| kb.vk_for_scan(scan, layout));
        vk == 0
            || hotkeys
                .action_for_vk(u16::from(vk), crate::hotkey_mods(self.mods))
                .is_some()
    }

    fn up<D: Driver, H: Host>(&mut self, now: Instant, cx: &mut Cx<'_, D, H>) -> Result<(), Stop> {
        self.report(cx, self.mods, None)?;
        self.tally.hid += 1;
        self.next += 1;
        self.tries = 0;
        self.due = now + KEY_GAP;
        self.phase = Phase::Plan;
        Ok(())
    }

    /// The character at `next` goes by Unicode: first the held state is restored, so no typing
    /// modifier is down under it, and the Unicode waits MODIFIER_LEAD after that.
    fn by_unicode<D: Driver, H: Host>(
        &mut self,
        now: Instant,
        cx: &mut Cx<'_, D, H>,
        why: Why,
    ) -> Result<(), Stop> {
        self.tally.count(why);
        if self.extra {
            self.report(cx, self.base_mods, None)?;
            self.mods = self.base_mods;
            self.due = now + MODIFIER_LEAD;
        }
        self.phase = Phase::Unicode;
        Ok(())
    }

    fn unicode<D: Driver, H: Host>(&mut self, now: Instant, cx: &mut Cx<'_, D, H>) {
        if let Some(&ch) = self.chars.get(self.next) {
            send_unicode(cx.host, ch.to_string());
            self.tally.unicode += 1;
        }
        self.next += 1;
        self.tries = 0;
        self.due = now + KEY_GAP;
        self.phase = Phase::Plan;
    }

    /// Everything from `next` by Unicode, in one piece.
    fn rest<D: Driver, H: Host>(&mut self, now: Instant, cx: &mut Cx<'_, D, H>) {
        let n = count(self.chars.len().saturating_sub(self.next));
        if n > 0 {
            send_unicode(cx.host, self.chars.iter().skip(self.next).collect());
            self.tally.unicode += n;
            self.tally.abandoned += n;
        }
        self.next = self.chars.len();
        self.due = now;
        self.phase = Phase::Done;
    }

    /// Restore the held state, and let the modifier change settle before what waits behind.
    fn finish<D: Driver, H: Host>(
        &mut self,
        now: Instant,
        cx: &mut Cx<'_, D, H>,
    ) -> Result<(), Stop> {
        if self.extra {
            self.report(cx, self.base_mods, None)?;
            self.mods = self.base_mods;
            self.due = now + MODIFIER_LEAD;
        }
        self.phase = Phase::Done;
        Ok(())
    }

    /// The device became unusable mid-message: the rest goes by Unicode, in one piece. Nothing is
    /// written to a device that refuses writes; were it writable, the held state would be restored
    /// first and the rest would wait MODIFIER_LEAD after it, as for one character.
    fn abandon<D: Driver, H: Host>(
        &mut self,
        now: Instant,
        cx: &mut Cx<'_, D, H>,
    ) -> Result<(), Stop> {
        if matches!(self.phase, Phase::Up) {
            // The key is down: it was typed (the cleanup that marked the device unusable, or the
            // restore below, lets it up).
            self.tally.hid += 1;
            self.next += 1;
        }
        tracing::debug!(
            unusable = cx.gate == Gate::Unusable,
            rest = self.chars.len().saturating_sub(self.next),
            "game text: the rest of the message goes by Unicode"
        );
        self.due = now;
        if self.extra && cx.gate != Gate::Unusable {
            self.report(cx, self.base_mods, None)?;
            self.mods = self.base_mods;
            self.due = now + MODIFIER_LEAD;
        }
        self.phase = Phase::Rest;
        Ok(())
    }

    fn start_switch<D: Driver, H: Host>(
        &mut self,
        now: Instant,
        cx: &mut Cx<'_, D, H>,
        from: Hkl,
        to: Hkl,
    ) -> Result<(), Stop> {
        self.tries += 1;
        // Nothing typed stays down across a switch: the hotkey needs a clean keyboard, and a Shift
        // left down would ride into the new layout's first character.
        if self.extra {
            self.report(cx, self.base_mods, None)?;
            self.mods = self.base_mods;
            self.due = now + MODIFIER_LEAD;
        }
        self.phase = Phase::Switch(Switch {
            from,
            to,
            began: now,
            back_after: None,
            stage: Stage::Post,
        });
        Ok(())
    }

    fn switch<D: Driver, H: Host>(
        &mut self,
        now: Instant,
        cx: &mut Cx<'_, D, H>,
        mut sw: Switch,
    ) -> Result<(), Stop> {
        // A layout just put has its own end of the time ([`Self::learn`]): no press is cut short.
        let by = self.switch.filter(|switch| !switch.new);
        let by = by.and_then(|switch| switch.by);
        if by.is_some_and(|by| now >= by) && cx.host.keyboard().focused_layout() != Some(sw.to) {
            // What is down of the hotkey comes up with the held state.
            return self.switch_failed(now, cx, sw, NotTaken::Late, "the time is up", false);
        }
        match sw.stage {
            Stage::Driver => self.go_hotkey(now, cx, sw),
            Stage::Post => {
                let kb = cx.host.keyboard();
                let focus = kb.focus();
                if cx.memory.hotkey_failed_in(focus) {
                    // Neither the request nor the hotkey worked in this window before.
                    let loud = cx.memory.first_say_hotkey_failed(focus);
                    return self.switch_failed(
                        now,
                        cx,
                        sw,
                        NotTaken::Unchanged,
                        "neither the request nor the language hotkey changed this window's \
                         layout before: its characters that need another layout go by Unicode \
                         for the rest of the session",
                        loud,
                    );
                }
                if focus.is_some() && focus == cx.memory.message_ignored_by {
                    tracing::debug!(
                        from = %cx.memory.named(sw.from),
                        to = %cx.memory.named(sw.to),
                        "keyboard layout switch: this window ignored the request before; the \
                         language hotkey instead"
                    );
                    return self.go_hotkey(now, cx, sw);
                }
                match kb.request_layout(sw.to) {
                    Ok(()) => {
                        tracing::trace!(
                            from = %cx.memory.named(sw.from),
                            to = %cx.memory.named(sw.to),
                            "keyboard layout switch requested (WM_INPUTLANGCHANGEREQUEST)"
                        );
                        sw.stage = Stage::Message {
                            until: now + SWITCH_CONFIRM,
                        };
                        self.due = now + SWITCH_POLL;
                        self.phase = Phase::Switch(sw);
                        Ok(())
                    }
                    Err(why) => {
                        tracing::debug!(
                            %why,
                            from = %cx.memory.named(sw.from),
                            to = %cx.memory.named(sw.to),
                            "keyboard layout switch: the request was not posted; the language \
                             hotkey instead"
                        );
                        self.go_hotkey(now, cx, sw)
                    }
                }
            }
            Stage::Message { until } => {
                let kb = cx.host.keyboard();
                if kb.focused_layout() == Some(sw.to) {
                    self.switched(now, cx, sw, "message", 0);
                    return Ok(());
                }
                if now >= until {
                    cx.memory.message_ignored_by = kb.focus();
                    tracing::debug!(
                        waited_ms = millis(now.saturating_duration_since(sw.began)),
                        from = %cx.memory.named(sw.from),
                        to = %cx.memory.named(sw.to),
                        "keyboard layout switch: the window did not take the request; the \
                         language hotkey instead"
                    );
                    return self.go_hotkey(now, cx, sw);
                }
                self.due = now + SWITCH_POLL;
                self.phase = Phase::Switch(sw);
                Ok(())
            }
            Stage::Hotkey {
                hotkey,
                report,
                presses,
                before,
            } => {
                if self.mods & SHIFTS != 0 {
                    // The panel's Shift would be part of the chord: up first, back at the end.
                    self.mods &= !SHIFTS;
                    self.report(cx, self.mods, None)?;
                    self.due = now + MODIFIER_LEAD;
                    self.phase = Phase::Switch(sw);
                    return Ok(());
                }
                let reports = hotkey_reports(hotkey);
                let Some(&(mods, after)) = reports.get(report) else {
                    return self.switch_failed(
                        now,
                        cx,
                        sw,
                        NotTaken::NoHotkey,
                        "no language hotkey to press",
                        true,
                    );
                };
                self.report(cx, mods, None)?;
                self.chord_sent |= mods & SHIFTS != 0;
                if report + 1 < reports.len() {
                    sw.stage = Stage::Hotkey {
                        hotkey,
                        report: report + 1,
                        presses,
                        before,
                    };
                    self.due = now + after;
                } else {
                    if self.switch.is_none() {
                        tracing::trace!(
                            target: crate::KEY_NAMES_TARGET,
                            hotkey = hotkey.name(),
                            presses = presses + 1,
                            "language hotkey pressed"
                        );
                    }
                    let mut answers = SWITCH_CONFIRM;
                    if self.learns_by().is_some() {
                        self.tally.hotkey_presses += 1;
                        self.tally.switch_ms = millis(now.saturating_duration_since(sw.began));
                        if sw.back_after.is_none() {
                            answers = LEARN_GAP;
                        }
                    }
                    sw.stage = Stage::HotkeyWait {
                        until: now + answers,
                        hotkey,
                        presses: presses + 1,
                        before,
                    };
                    self.due = now + SWITCH_POLL;
                }
                self.phase = Phase::Switch(sw);
                Ok(())
            }
            Stage::HotkeyWait {
                until,
                hotkey,
                presses,
                before,
            } => {
                let kb = cx.host.keyboard();
                let current = kb.focused_layout();
                if current == Some(sw.to) {
                    self.switched(now, cx, sw, "hotkey", presses);
                    return Ok(());
                }
                if let Some(by) = self.learns_by() {
                    let wait = (until, hotkey, presses, before);
                    return self.learn(now, cx, sw, by, wait, current);
                }
                // Unreadable is not known yet, until the time is up.
                if current.is_some() && current != before {
                    if current.is_some_and(|c| c.lang() == sw.to.lang()) {
                        // The language was reached, but another of its layouts: the language
                        // hotkey chooses languages, not the layouts of one.
                        return self.switch_failed(
                            now,
                            cx,
                            sw,
                            NotTaken::SameLanguage,
                            "the language hotkey reached the layout's language but another of its \
                             layouts: it cannot choose between the layouts of one language",
                            true,
                        );
                    }
                    // The hotkey works but went to another language: press again, up to once per
                    // installed layout.
                    if presses < self.installed.len().max(1) {
                        sw.stage = Stage::Hotkey {
                            hotkey,
                            report: 0,
                            presses,
                            before: current,
                        };
                        self.due = now + KEY_GAP;
                        self.phase = Phase::Switch(sw);
                        return Ok(());
                    }
                    return self.switch_failed(
                        now,
                        cx,
                        sw,
                        NotTaken::Other,
                        "the language hotkey went round without reaching the layout",
                        true,
                    );
                }
                if now >= until {
                    if self.switch.is_none() {
                        let focus = kb.focus();
                        cx.memory.note_hotkey_failed(focus);
                        cx.memory.first_say_hotkey_failed(focus);
                    }
                    return self.switch_failed(
                        now,
                        cx,
                        sw,
                        NotTaken::Unchanged,
                        "the language hotkey did not change the layout: it is not pressed in this \
                         window again this session",
                        true,
                    );
                }
                self.due = now + SWITCH_POLL;
                self.phase = Phase::Switch(sw);
                Ok(())
            }
        }
    }

    /// The hotkey was pressed for a layout just put, and the window is on `current`: it is pressed on
    /// while there is time, as the window does not know the layout at once; then until the window is back
    /// on the one it had.
    fn learn<D: Driver, H: Host>(
        &mut self,
        now: Instant,
        cx: &mut Cx<'_, D, H>,
        mut sw: Switch,
        by: Instant,
        (until, hotkey, presses, before): (Instant, LanguageHotkey, usize, Option<Hkl>),
        current: Option<Hkl>,
    ) -> Result<(), Stop> {
        let home = current == Some(sw.from);
        // Past the deadline too, a press that shows nothing yet has its time: the window may be slow.
        let waits = if now < by {
            now < until || current.is_none()
        } else {
            now < until && current == before
        };
        let press = match sw.back_after {
            None if waits => None,
            None if current.is_some() && self.has_time(now, by, hotkey) => Some(Duration::ZERO),
            None => {
                sw.back_after = Some(presses);
                (current.is_some() && !home).then_some(Duration::ZERO)
            }
            Some(_) if home => None,
            Some(after) if current.is_some() && current != before => {
                (presses - after < self.installed.len()).then_some(KEY_GAP)
            }
            Some(_) => None,
        };
        if let Some(gap) = press {
            sw.stage = Stage::Hotkey {
                hotkey,
                report: 0,
                presses,
                before: current,
            };
            self.due = now + gap;
        } else {
            let unchanged = current.is_none() || current == before;
            if sw.back_after.is_some() && (home || !unchanged || now >= until) {
                return self.switch_failed(now, cx, sw, NotTaken::NotLearnt, "not learnt", false);
            }
            self.due = now + SWITCH_POLL;
        }
        self.phase = Phase::Switch(sw);
        Ok(())
    }

    /// Whether a press begun now is over, and a look taken at what came of it, by then.
    fn has_time(&self, now: Instant, by: Instant, hotkey: LanguageHotkey) -> bool {
        let reports = hotkey_reports(hotkey).iter().map(|(_, wait)| *wait);
        let mut press = reports.sum::<Duration>() + SWITCH_POLL;
        if self.mods & SHIFTS != 0 {
            press += MODIFIER_LEAD;
        }
        now + press <= by
    }

    /// Switch by the user's language hotkey, pressed through the driver — when it may be.
    fn go_hotkey<D: Driver, H: Host>(
        &mut self,
        now: Instant,
        cx: &mut Cx<'_, D, H>,
        mut sw: Switch,
    ) -> Result<(), Stop> {
        // A switch for a key may lift the panel's Shift; text goes by Unicode instead.
        let in_the_way = if self.switch.is_some() {
            self.base_mods & !SHIFTS
        } else {
            self.base_mods
        };
        let kb = cx.host.keyboard();
        let hotkey = kb
            .language_hotkey()
            .unwrap_or_else(|_| parse_hotkey(None, None));
        let refusal = match hotkey {
            LanguageHotkey::Off => Some("no language hotkey is set"),
            LanguageHotkey::Grave => Some(
                "the language hotkey is the grave accent, which opens the console of many games: \
                 never pressed",
            ),
            LanguageHotkey::AltShift | LanguageHotkey::CtrlShift
                if sw.to.lang() == sw.from.lang() =>
            {
                Some(
                    "the layout is another layout of the same language: the language hotkey \
                     switches languages, not layouts",
                )
            }
            _ if in_the_way != 0 || !self.base_keys.is_empty() => {
                Some("keys are held: the language hotkey would not be pressed alone")
            }
            _ => None,
        };
        if let Some(why) = refusal {
            let kind = match hotkey {
                LanguageHotkey::Off | LanguageHotkey::Grave => NotTaken::NoHotkey,
                _ if sw.to.lang() == sw.from.lang() => NotTaken::SameLanguage,
                _ => NotTaken::KeysHeld,
            };
            return self.switch_failed(now, cx, sw, kind, why, true);
        }
        if let Some(by) = self.learns_by() {
            if !self.has_time(now, by, hotkey) {
                let why = "no time for a press";
                return self.switch_failed(now, cx, sw, NotTaken::Late, why, false);
            }
        }
        // Unreadable now, it may be read later: the old layout is not «another» then.
        let before = kb.focused_layout().or(Some(sw.from));
        if self.switch.is_none() {
            tracing::debug!(
                target: crate::KEY_NAMES_TARGET,
                hotkey = hotkey.name(),
                from = %cx.memory.named(sw.from),
                to = %cx.memory.named(sw.to),
                "keyboard layout switch: pressing the language hotkey through the driver"
            );
        }
        sw.stage = Stage::Hotkey {
            hotkey,
            report: 0,
            presses: 0,
            before,
        };
        self.due = now;
        self.phase = Phase::Switch(sw);
        Ok(())
    }

    fn switched<D: Driver, H: Host>(
        &mut self,
        now: Instant,
        cx: &mut Cx<'_, D, H>,
        sw: Switch,
        method: &'static str,
        presses: usize,
    ) {
        if self.switch.is_some() {
            self.tally.switch_ms = millis(now.saturating_duration_since(sw.began));
            self.taken = Some(Ok(()));
            self.phase = Phase::Finish;
            self.due = now;
            return;
        }
        let ms = millis(now.saturating_duration_since(sw.began));
        cx.memory.recent.touch(sw.to);
        self.tally.switches += 1;
        self.tally.switch_ms += ms;
        self.tally.hotkey_presses += count(presses);
        tracing::debug!(
            method,
            ms,
            presses,
            from = %cx.memory.named(sw.from),
            to = %cx.memory.named(sw.to),
            layout = %cx.memory.named_whole(sw.to),
            "keyboard layout switched for game text"
        );
        self.phase = Phase::Plan;
        self.due = now;
    }

    /// `loud`: said at `debug`; a failure already said for this window goes to `trace`.
    fn switch_failed<D: Driver, H: Host>(
        &mut self,
        now: Instant,
        cx: &mut Cx<'_, D, H>,
        sw: Switch,
        kind: NotTaken,
        why: &'static str,
        loud: bool,
    ) -> Result<(), Stop> {
        if self.switch.is_some() {
            self.tally.switch_ms = millis(now.saturating_duration_since(sw.began));
            self.taken = Some(Err(kind));
            self.phase = Phase::Finish;
            self.due = now;
            return Ok(());
        }
        self.failed.push(sw.to);
        let waited_ms = millis(now.saturating_duration_since(sw.began));
        if loud {
            tracing::debug!(
                why,
                waited_ms,
                from = %cx.memory.named(sw.from),
                to = %cx.memory.named(sw.to),
                "keyboard layout switch failed: characters that need that layout go by Unicode in \
                 this message"
            );
        } else {
            tracing::trace!(
                why,
                waited_ms,
                from = %cx.memory.named(sw.from),
                to = %cx.memory.named(sw.to),
                "keyboard layout switch not tried"
            );
        }
        self.due = now;
        self.by_unicode(now, cx, Why::SwitchFailed)
    }

    /// One keyboard report: the panel's held keys, the typed key if any, and `mods` — after a fresh
    /// look at the desktop. Nothing is logged per report: which reports carry which modifiers is the
    /// shape of the text.
    fn report<D: Driver, H: Host>(
        &mut self,
        cx: &mut Cx<'_, D, H>,
        mods: u8,
        typed: Option<u8>,
    ) -> Result<(), Stop> {
        let mut keys = self.base_keys.clone();
        if let Some(usage) = typed {
            keys.insert(usage);
        }
        if let Err(error) = check_keyboard(mods, &keys) {
            tracing::debug!(
                %error,
                "game text: a keyboard report was refused (a reserved key sequence), not written; \
                 typing stops"
            );
            return Err(Stop::Refused);
        }
        // The worker types unattended: a UAC prompt or the lock screen may have taken the input
        // since the last report.
        let eval = cx.host.evaluate_target();
        if eval.target != Target::Allowed {
            tracing::debug!(
                reason = eval.reason,
                "game text: the desktop is not one HID may drive; nothing more is typed"
            );
            return Err(Stop::Target);
        }
        if !self.pressed && (typed.is_some() || mods & !self.base_mods != 0) {
            // Like a physical keyboard's new key, the first key typed ends SendInput's emulated
            // repeat — once per message.
            self.pressed = true;
            cx.host.sendinput().other_key_pressed(false, false);
        }
        // A failed write has warned already (`State::write`).
        cx.state
            .typing_report(mods, &keys)
            .map_err(|_| Stop::WriteFailed)?;
        self.extra = mods != self.base_mods || typed.is_some();
        Ok(())
    }

    /// Everything left, at once: the held state restored (unless the device is unusable), then —
    /// MODIFIER_LEAD later, as for one character — the rest by Unicode, in one piece. For a queue
    /// that cannot wait for its worker. Stopped: the caller drops the queue and releases everything.
    pub(super) fn flush<D: Driver, H: Host>(&mut self, cx: &mut Cx<'_, D, H>) -> Result<(), Stop> {
        if matches!(self.phase, Phase::Done) {
            return Ok(());
        }
        if matches!(self.phase, Phase::Up) {
            // The key is down: the restore below releases it, and it was typed.
            self.tally.hid += 1;
            self.next += 1;
        }
        if self.extra && cx.gate != Gate::Unusable {
            match self.report(cx, self.base_mods, None) {
                Ok(()) => cx.host.pause(MODIFIER_LEAD),
                Err(stop) => tracing::debug!(
                    reason = stop.reason(),
                    "game text: restoring the held state failed while flushing"
                ),
            }
        }
        let n = count(self.chars.len().saturating_sub(self.next));
        if n > 0 {
            self.may_land(cx.host)?;
            send_unicode(cx.host, self.chars.iter().skip(self.next).collect());
            self.tally.unicode += n;
            self.tally.abandoned += n;
        }
        self.next = self.chars.len();
        self.phase = Phase::Done;
        Ok(())
    }
}

/// What waits in the queue.
pub(crate) enum Job {
    Text(Box<TextJob>),
    /// Input that waited behind text, or a release waiting out [`TAP_MIN_HOLD`]: routed as usual
    /// as soon as its turn comes, but not before `not_before`.
    Event {
        event: InputMessage,
        not_before: Option<Instant>,
        arrived: Instant,
        /// What keeps its session from AFKLink's own windows, asked when it goes.
        own: Own,
    },
}

impl Job {
    /// Text (typed or by Unicode) moves and the wheel may overtake; nothing else.
    fn is_text(&self) -> bool {
        matches!(
            self,
            Job::Text(_)
                | Job::Event {
                    event: InputMessage::Text { .. },
                    ..
                }
        )
    }
}

/// What the queue's head asks for now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Next {
    Empty,
    /// An event waits until then (its minimum hold, the cursor, or what the event before it set off).
    Wait(Instant),
    Event,
    Text,
}

/// What one burst (from the first entry queued until the queue drains) did.
#[derive(Debug, Default)]
struct Burst {
    messages: u32,
    chars: u32,
    tally: Tally,
    /// Short key and button taps held to the minimum.
    taps: u32,
    /// Which of them were keys of the viewer's own (`k.src`), by name.
    tap_keys: Names,
    tap_buttons: u32,
    /// The shortest hold the viewer gave one of them, before it was held to the minimum.
    tap_shortest: Option<Duration>,
    wheels_dropped: u32,
}

impl Burst {
    /// One tap held to the minimum: `event` is its release, `held` how long the viewer held it.
    fn tap(&mut self, event: &InputMessage, held: Duration) {
        self.taps += 1;
        match event {
            InputMessage::Key { code, .. } => self.tap_keys.add(code),
            _ => self.tap_buttons += 1,
        }
        self.tap_shortest = Some(self.tap_shortest.map_or(held, |s| s.min(held)));
    }

    /// The shortest hold, for the line: whole milliseconds, `-` for none.
    fn shortest_ms(&self) -> String {
        self.tap_shortest
            .map_or_else(|| "-".to_owned(), |d| d.as_millis().to_string())
    }
}

/// Game text waiting to be typed, with the input queued behind it. Lives in the runtime, under its
/// lock; the runtime's `step` works it.
#[derive(Default)]
pub(crate) struct Typist {
    pub(crate) queue: VecDeque<Job>,
    pub(crate) memory: Memory,
    /// Game wheels waiting for the typing's modifiers to go up, so none carries a capital's Shift.
    pub(crate) held_wheels: VecDeque<(InputMessage, Own)>,
    /// When the queued event being routed now arrived; one that waits again takes it along.
    pub(crate) replaying: Option<Instant>,
    /// What keeps the session of the event being routed now, or replayed, from AFKLink's own
    /// windows: whatever of it waits takes it along.
    pub(super) own: Own,
    /// The event at the head waits for the cursor to settle.
    settling: bool,
    /// The last wait nothing may tell of ([`Self::wait_unsaid`]).
    unsaid_wait: Option<UnsaidWait>,
    burst: Burst,
    /// The longest an event waited from its arrival to its turn, ms, shared with the backend: a time
    /// only, and none of a burst with typed text or a layout switch, which take their time, nor of a
    /// full queue sent at once.
    pub(super) lag_max_ms: Arc<AtomicU64>,
    /// The PC's layout following the viewer's keys: shared with the path without the driver.
    pub(super) follow: Arc<Mutex<Follow>>,
    /// The owner's hotkeys, which no key may press, typed or the viewer's own; `None`: none in this
    /// process (the CLI).
    pub(super) hotkeys: Option<Arc<HotkeyGuard>>,
    /// Keys wait, or are replayed, for a switch of this top-level window's layout; until the queue
    /// drains. What waits is for this window only.
    pub(super) following: Option<usize>,
    /// A key waits for a language ([`super::language`]), long enough for the field to change, and what
    /// waits is for this one only: until that key goes. The viewer's own Tab behind it may lead to
    /// another.
    pub(super) for_language: Option<Place>,
    /// The key at the head still waits for it.
    pub(super) awaiting: bool,
    /// The next key press waits until then ([`Self::settle_after`]).
    keys_from: Option<Instant>,
    /// The first click, Tab, or Alt or Win release past [`TYPED_LATELY`] in a burst with typing: when it went
    /// and when it arrived ([`Self::lands_from`]). Until a key goes behind it.
    led: Option<(Instant, Instant)>,
    /// The queue drained behind a click or a Tab in a burst with typing: `keys_from` and `led` outlive it,
    /// and what waits for them goes on with that burst.
    carried: bool,
    /// The key at the head waits, or waited, for its layout or language: typed, once it goes.
    typed_next: bool,
    /// When the last typed thing went out: a line, a text, or a key that had waited so. The keys and
    /// clicks behind it do not count, or a fight would wait on and on. `None` again once a key went behind
    /// [`Self::led`].
    typed_at: Option<Instant>,
    /// Bumped on every change of the queue, so the glue knows when to wake its worker.
    pub(crate) changes: u64,
}

/// A wait at the head of the queue that would not be there but for a typing key: no line may tell of it,
/// so what comes meanwhile is said, or not, as if nothing waited.
struct UnsaidWait {
    /// When it began, and when the last event behind it came.
    arrivals: (Instant, Instant),
    /// It is still at the head.
    waits: bool,
}

/// A key of the viewer's keyboard, not one of the viewer's own: nothing is logged for it alone, since
/// a line, or its absence beside others, would mark a place in what is typed.
pub(super) fn bare_key(event: &InputMessage) -> bool {
    matches!(event, InputMessage::Key { src, .. } if !key_log::ours(*src))
}

/// A key press or text, which goes to whatever has the focus.
fn lands(event: &InputMessage) -> bool {
    match event {
        InputMessage::Key { d: 1, code, .. } => !key_log::is_modifier(code),
        InputMessage::Text { .. } => true,
        _ => false,
    }
}

/// For the log: which kind of input waits.
fn kind(event: &InputMessage) -> &'static str {
    match event {
        InputMessage::Key { .. } => "k",
        InputMessage::Down { .. } => "d",
        InputMessage::Up { .. } => "u",
        InputMessage::Combo { .. } => "combo",
        InputMessage::Text { .. } => "text",
        InputMessage::Rel { .. } => "r",
        InputMessage::Move { .. } => "m",
        InputMessage::Wheel { .. } => "w",
        _ => "other",
    }
}

impl Typist {
    pub(crate) fn has_work(&self) -> bool {
        !self.queue.is_empty()
    }

    /// Only keys of the viewer's keyboard wait: the worker is not said to run for them.
    pub(super) fn unsaid(&self) -> bool {
        self.following.is_some()
            || (self.has_work()
                && self
                    .queue
                    .iter()
                    .all(|job| matches!(job, Job::Event { event, .. } if bare_key(event))))
    }

    /// Whether `code`, going down or up now with `modifiers` held, is part of a chord that may switch
    /// the layout.
    pub(super) fn language_chord(code: &str, modifiers: u8) -> bool {
        matches!(key(code), Some(super::Key::Modifier(bit))
            if (modifiers | bit) & SHIFTS != 0 && (modifiers | bit) & SHORTCUT_MODIFIERS != 0)
    }

    /// `event` has gone from the queue at `now`, sent or kept back, with `modifiers` held before it.
    /// `fresh`: a key press, and the key was not down.
    pub(super) fn gone(&mut self, event: &InputMessage, fresh: bool, modifiers: u8, now: Instant) {
        if lands(event) && self.led.take().is_some() {
            self.typed_at = None;
        }
        // The key that waited for its language, not a release that went ahead of it.
        if !self.awaiting && matches!(event, InputMessage::Key { d: 1, .. }) {
            self.for_language = None;
            if std::mem::take(&mut self.typed_next) {
                self.typed_at = Some(now);
            }
        } else if matches!(event, InputMessage::Text { .. }) {
            self.typed_at = Some(now);
        }
        self.settle_after(event, fresh, modifiers, now);
    }

    /// `event` went at `now`, with `modifiers` held before it: what lands in a window may have to wait for
    /// the layout or, in a burst with typing, for the window or field it leads to. In a fight a key goes
    /// right behind a click. A modifier's press sent again while it is held is nothing.
    fn settle_after(&mut self, event: &InputMessage, fresh: bool, modifiers: u8, now: Instant) {
        let modifier = match event {
            InputMessage::Key { code, .. } => match key(code) {
                Some(super::Key::Modifier(bit)) => bit,
                _ => 0,
            },
            _ => 0,
        };
        let leads = match event {
            InputMessage::Key { d: 1, .. } if modifiers & modifier != 0 => return,
            InputMessage::Down { .. } | InputMessage::Up { .. } => true,
            InputMessage::Key { d: 0, .. } if modifier & WINDOW_MODIFIERS != 0 => true,
            InputMessage::Key { code, .. } => fresh && code == "Tab",
            _ => false,
        };
        let pause = if leads && self.typed_lately(now) {
            FRONT_SETTLE
        } else {
            if leads && self.typing() && self.typed_at.is_some() {
                // None while the queue is sent at once: nothing waits then.
                self.led = self.replaying.map(|arrived| (now, arrived));
            }
            match event {
                InputMessage::Key { code, .. } if Self::language_chord(code, modifiers) => {
                    CHORD_SETTLE
                }
                _ => return,
            }
        };
        self.keys_from = self.keys_from.max(Some(now + pause));
    }

    /// When a key or text that arrived at `arrived` may land. Behind [`Self::led`], as long after it as the
    /// person had it, [`FRONT_SETTLE`] at most. Behind every click of a fight that would keep it late to its
    /// end: a queue whose gaps are kept does not catch up.
    fn lands_from(&self, arrived: Instant) -> Option<Instant> {
        let led = self
            .led
            .map(|(went, came)| went + arrived.saturating_duration_since(came).min(FRONT_SETTLE));
        self.keys_from.max(led)
    }

    /// Typed text, or keys that wait for a layout or a language, are in this burst, or in the one it
    /// goes on with.
    pub(super) fn typing(&self) -> bool {
        self.burst.messages > 0 || self.following.is_some() || self.carried
    }

    /// The burst's last typed thing went out less than [`TYPED_LATELY`] ago, or is about to.
    fn typed_lately(&self, now: Instant) -> bool {
        let lately = |at| now.saturating_duration_since(at) < TYPED_LATELY;
        self.typing() && (self.typed_next || self.typed_at.is_some_and(lately))
    }

    /// Nothing is queued, but `event` waits all the same: for the window or field that the click or Tab
    /// before the queue drained leads to.
    pub(super) fn still_settling(&mut self, event: &InputMessage, now: Instant) -> bool {
        self.keys_from = self.keys_from.filter(|at| *at > now);
        self.led = self.led.filter(|(went, _)| *went + FRONT_SETTLE > now);
        self.carried &= self.keys_from.is_some() || self.led.is_some();
        self.carried && lands(event) && self.lands_from(now).is_some_and(|at| at > now)
    }

    /// What is next was typed for the window or field that a click or Tab just sent leads to, and may not
    /// go yet: asked while the queue is sent at once, when nothing waits.
    pub(super) fn leads_elsewhere(&self, now: Instant) -> bool {
        self.typing()
            && self.keys_from.is_some_and(|at| at > now)
            && self.queue.front().is_some_and(|job| match job {
                Job::Text(job) => !job.started(),
                Job::Event { event, .. } => lands(event),
            })
    }

    /// Only text waits (or nothing): moves and the wheel may go at once.
    pub(crate) fn only_text(&self) -> bool {
        self.queue.iter().all(Job::is_text)
    }

    /// Moves need not wait behind keys that wait for the layout, unless a click, a wheel or a move does,
    /// or a key waits for the moves to show.
    pub(crate) fn moves_pass(&self) -> bool {
        self.following.is_some()
            && !self.settling
            && !self.queue.iter().any(|job| {
                matches!(
                    job,
                    Job::Event {
                        event: InputMessage::Down { .. }
                            | InputMessage::Up { .. }
                            | InputMessage::Move { .. }
                            | InputMessage::Rel { .. }
                            | InputMessage::Wheel { .. },
                        ..
                    }
                )
            })
    }

    /// `event`, the key press being routed now, waits at the head for the window's layout.
    pub(super) fn wait_for_layout(
        &mut self,
        event: InputMessage,
        switch: LayoutSwitch,
        focus: Option<usize>,
        now: Instant,
    ) {
        self.queue.push_front(Job::Event {
            event,
            not_before: None,
            arrived: self.replaying.take().unwrap_or(now),
            own: self.own.clone(),
        });
        self.typed_next = true;
        let window = switch.window;
        // As long as the wait for a language, and for that field alone as well.
        if switch.new {
            self.for_language = Some(Place { window, focus });
        }
        self.switch_first(switch, now);
    }

    /// The hotkey for `switch` goes ahead of everything queued.
    pub(super) fn switch_first(&mut self, switch: LayoutSwitch, now: Instant) {
        let own = match self.queue.front() {
            Some(Job::Event { own, .. }) => own.clone(),
            _ => self.own.clone(),
        };
        let switching = TextJob::switching(switch, now).kept_by(&own);
        self.queue.push_front(Job::Text(Box::new(switching)));
        self.following = Some(switch.window);
        self.changes += 1;
    }

    /// `event`, the key press being routed now, waits at the head for its language.
    pub(super) fn wait_for_language(&mut self, event: InputMessage, place: Place, now: Instant) {
        self.queue.push_front(Job::Event {
            event,
            not_before: None,
            arrived: self.replaying.take().unwrap_or(now),
            own: self.own.clone(),
        });
        self.following = Some(place.window);
        self.for_language = Some(place);
        self.awaiting = true;
        self.typed_next = true;
        self.changes += 1;
    }

    /// The text at the head holds modifiers (or a key) of its own down right now.
    pub(crate) fn head_holds_modifiers(&self) -> bool {
        matches!(self.queue.front(), Some(Job::Text(job)) if !job.clean())
    }

    /// Whether a release goes ahead of the key that waits for its language, or has it and waits for the
    /// window ([`waiting::lets_up`]): it is at the head then. One held to the minimum
    /// ([`Self::defer_front`]) is there already. None ahead of a key that waits for the cursor, some
    /// milliseconds, nor into the language hotkey, which begins only with nothing held.
    pub(super) fn release_first(
        &mut self,
        holds_key: impl Fn(&str) -> bool,
        holds_button: impl Fn(u8) -> bool,
    ) -> bool {
        if self.settling || matches!(self.queue.front(), Some(Job::Text(_))) {
            return false;
        }
        let jobs = self.queue.iter().enumerate();
        let waits = jobs.filter_map(|(i, job)| match job {
            Job::Event { event, .. } => Some((i, event)),
            Job::Text(_) => None,
        });
        let first = waiting::lets_up(waits, holds_key, holds_button);
        let Some(job) = first.and_then(|at| self.queue.remove(at)) else {
            return false;
        };
        self.queue.push_front(job);
        true
    }

    /// Characters queued and not typed yet.
    pub(crate) fn queued_chars(&self) -> usize {
        self.queue
            .iter()
            .map(|job| match job {
                Job::Text(job) => job.remaining(),
                Job::Event {
                    event: InputMessage::Text { text, .. },
                    ..
                } => text.chars().count(),
                Job::Event { .. } => 0,
            })
            .sum()
    }

    /// What the head asks for at `now`.
    pub(crate) fn next(&self, now: Instant) -> Next {
        match self.queue.front() {
            None => Next::Empty,
            // A line not begun is for that window too; the language hotkey waits for nothing.
            Some(Job::Text(job)) => match self.lands_from(job.queued_at) {
                Some(at) if at > now && !job.started() && job.switch.is_none() => Next::Wait(at),
                _ => Next::Text,
            },
            Some(Job::Event {
                event,
                not_before,
                arrived,
                ..
            }) => match not_before.or(self.lands_from(*arrived).filter(|_| lands(event))) {
                Some(at) if at > now => Next::Wait(at),
                _ => Next::Event,
            },
        }
    }

    pub(crate) fn push_text(&mut self, text: Normalized, now: Instant) {
        tracing::trace!(
            chars = text.chars.len(),
            newlines_dropped = text.newlines,
            replaced = text.replaced,
            queued = self.queue.len(),
            "game text queued"
        );
        self.burst.messages += 1;
        self.burst.chars += count(text.chars.len());
        let job = TextJob::new(text.chars, now).kept_by(&self.own);
        self.queue.push_back(Job::Text(Box::new(job)));
        self.changes += 1;
    }

    /// Input that must not overtake what is queued ahead of it. Whether that may be said.
    pub(crate) fn push_event(&mut self, event: InputMessage, now: Instant) -> bool {
        let unsaid = self.unsaid_wait.as_mut().filter(|wait| wait.waits);
        let said = unsaid.is_none();
        if let Some(wait) = unsaid {
            wait.arrivals.1 = now;
        }
        if said && self.following.is_none() && !bare_key(&event) {
            tracing::trace!(
                kind = kind(&event),
                queued = self.queue.len(),
                "input waits behind queued input"
            );
        }
        self.queue.push_back(Job::Event {
            event,
            not_before: None,
            arrived: now,
            own: self.own.clone(),
        });
        self.changes += 1;
        said
    }

    /// A game wheel that waits for the typing's modifiers to go up.
    pub(crate) fn hold_wheel(&mut self, event: InputMessage) {
        if self.held_wheels.len() >= MAX_HELD_WHEELS {
            self.held_wheels.pop_front();
            self.burst.wheels_dropped += 1;
            tracing::trace!("game wheel dropped: too many wait for the typing's modifiers");
        }
        tracing::trace!(
            held = self.held_wheels.len() + 1,
            "game wheel waits for the typing's modifiers"
        );
        self.held_wheels.push_back((event, self.own.clone()));
        self.changes += 1;
    }

    /// A release that waits until `at`, ahead of everything queued: it is the event being routed
    /// now (the queue's head, or nothing was queued), so nothing may overtake it. `held`: for how long
    /// it was down, for the burst's line. That is the viewer's hold only of what did not wait in the
    /// queue; what did is not counted, or behind a line the count would be the length of a password. Behind
    /// a wait nobody is told of it is.
    pub(crate) fn defer_front(
        &mut self,
        event: InputMessage,
        at: Instant,
        now: Instant,
        held: Duration,
    ) {
        let as_if_at_once = self.replaying.is_none_or(|arrived| {
            let wait = self.unsaid_wait.as_ref();
            wait.is_some_and(|w| (w.arrivals.0..=w.arrivals.1).contains(&arrived))
        });
        if as_if_at_once {
            if bare_key(&event) {
                lock(&self.follow).short_tap();
            } else {
                self.burst.tap(&event, held);
            }
        }
        self.wait_front(event, at, now);
    }

    /// An event that waits until `at` ahead of everything queued, as [`Self::defer_front`] but not a
    /// tap: a mouse button waiting for the absolute move before it to show (the router counts those
    /// itself).
    pub(crate) fn wait_front(&mut self, event: InputMessage, at: Instant, now: Instant) {
        self.queue.push_front(Job::Event {
            event,
            not_before: Some(at),
            arrived: self.replaying.take().unwrap_or(now),
            own: self.own.clone(),
        });
        self.changes += 1;
    }

    /// [`Self::wait_front`] for a wait that would tell that a typing key is down, or was: neither it nor
    /// what comes behind it meanwhile is said.
    pub(super) fn wait_unsaid(&mut self, event: InputMessage, at: Instant, now: Instant) {
        self.wait_front(event, at, now);
        self.unsaid_wait = Some(UnsaidWait {
            arrivals: (now, now),
            waits: true,
        });
    }

    /// An event that waits until `at` for the cursor to show the moves before it, or Windows a
    /// modifier let up.
    pub(super) fn wait_to_settle(&mut self, event: InputMessage, at: Instant, now: Instant) {
        self.settling = true;
        self.wait_front(event, at, now);
    }

    /// The event being routed need not wait for the cursor (any more).
    pub(super) fn settled(&mut self) {
        self.settling = false;
    }

    /// Take the head.
    pub(crate) fn pop(&mut self) -> Option<Job> {
        let job = self.queue.pop_front();
        if let Some(wait) = self.unsaid_wait.as_mut() {
            wait.waits = false;
        }
        if job.is_some() {
            self.changes += 1;
        }
        job
    }

    /// The queued event routed at `now` is done with, unless it waits again.
    /// `typing`: [`Self::typing`] before it went.
    pub(crate) fn note_lag(&mut self, now: Instant, typing: bool) {
        let Some(arrived) = self.replaying.take() else {
            return;
        };
        if !typing {
            let waited = now.saturating_duration_since(arrived);
            self.lag_max_ms.fetch_max(millis(waited), Relaxed);
        }
    }

    /// A message is typed at `now` (the job was popped).
    pub(crate) fn finished(&mut self, job: &TextJob, now: Instant) {
        tracing::trace!(
            chars = job.len(),
            hid = job.tally().hid,
            unicode = job.tally().unicode,
            switches = job.tally().switches,
            "game text: message done"
        );
        self.burst.tally.add(job.tally());
        self.typed_at = Some(now);
        self.led = None;
    }

    /// What a click or Tab set off, for [`Self::pause_goes_on`].
    pub(super) fn pause(&self) -> (Option<Instant>, Option<Instant>) {
        (self.keys_from, self.typed_at)
    }

    /// What was queued behind a click or Tab is dropped, as it leads elsewhere: what comes next waits for
    /// that window or field all the same.
    pub(super) fn pause_goes_on(&mut self, pause: (Option<Instant>, Option<Instant>)) {
        (self.keys_from, self.typed_at) = pause;
        self.carried = true;
    }

    /// Drop everything queued and every held wheel — the caller releases what is held on both
    /// paths — counting it.
    pub(crate) fn drop_all(&mut self, reason: &'static str) {
        self.settling = false;
        self.unsaid_wait = None;
        // The next key is for whatever has the front now.
        self.keys_from = None;
        self.led = None;
        self.carried = false;
        self.typed_next = false;
        self.typed_at = None;
        if self.for_language.is_some() || self.following.is_some() {
            lock(&self.follow).not_awaited();
        }
        if self.queue.is_empty() && self.held_wheels.is_empty() {
            return;
        }
        let (mut texts, mut chars, mut events) = (0_u32, 0_usize, 0_u32);
        if self.following.is_some() {
            let press = |job: &&Job| {
                matches!(
                    job,
                    Job::Event {
                        event: InputMessage::Key { d: 1, .. } | InputMessage::Down { .. },
                        ..
                    }
                )
            };
            lock(&self.follow).dropped(count(self.queue.iter().filter(press).count()));
        }
        for job in self.queue.drain(..) {
            match job {
                Job::Text(job) if job.switch.is_some() => {
                    if let Some(switch) = job.switch.filter(|_| job.chord_sent) {
                        lock(&self.follow).hotkey_dropped(switch, job.pressed(), job.queued_at);
                    }
                }
                Job::Text(job) => {
                    texts += 1;
                    chars += job.remaining();
                    self.burst.tally.add(job.tally());
                }
                Job::Event { .. } => events += 1,
            }
        }
        let wheels = self.held_wheels.len();
        self.held_wheels.clear();
        self.changes += 1;
        // Behind a key that waited for its layout or language they are keys of one line: how many, and
        // when, would be a password's length. The window's line says that some were dropped.
        if self.following.is_none() {
            tracing::debug!(
                reason,
                texts,
                chars,
                events,
                wheels,
                "game text: pending typing and the input queued behind it dropped"
            );
        }
        self.idle();
    }

    /// The queue drained: one line for the burst.
    pub(crate) fn idle(&mut self) {
        self.settling = false;
        self.carried = self.typing() && (self.keys_from.is_some() || self.led.is_some());
        if !self.carried {
            self.keys_from = None;
        }
        self.for_language = None;
        self.awaiting = false;
        self.typed_next = false;
        let followed = self.following.take().is_some();
        let burst = std::mem::take(&mut self.burst);
        let t = burst.tally;
        if burst.messages > 0 {
            tracing::debug!(
                target: crate::KEY_NAMES_TARGET,
                messages = burst.messages,
                chars = burst.chars,
                hid = t.hid,
                unicode = t.unicode,
                whole = t.whole,
                abandoned = t.abandoned,
                control = t.control,
                no_layout = t.no_layout,
                held = t.held,
                rollover = t.rollover,
                reserved = t.system,
                unproducible = t.unproducible,
                switch_failed = t.switch_failed,
                switches = t.switches,
                switch_ms = t.switch_ms,
                hotkey_presses = t.hotkey_presses,
                tap_deferrals = burst.taps,
                tap_keys = %burst.tap_keys,
                tap_buttons = burst.tap_buttons,
                tap_shortest_ms = %burst.shortest_ms(),
                wheels_dropped = burst.wheels_dropped,
                "game text typed"
            );
        } else if burst.taps > 0 && !followed {
            tracing::debug!(
                target: crate::KEY_NAMES_TARGET,
                tap_deferrals = burst.taps,
                tap_keys = %burst.tap_keys,
                tap_buttons = burst.tap_buttons,
                tap_shortest_ms = %burst.shortest_ms(),
                "short taps held to the minimum through the driver (tap_keys: the viewer's own \
                 keys by name; its keyboard's are in the layout line's counts)"
            );
        }
    }
}

#[cfg(test)]
pub(super) mod tests;
