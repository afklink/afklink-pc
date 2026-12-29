//! Game text typed through the driver, on the fake world (`super::super::fake`): fake layouts, a
//! recording device and SendInput path, a virtual clock. Nothing here touches Windows.
#![allow(clippy::unwrap_used)]

use std::io::Write;
use std::sync::{Arc, Mutex};

use afklink_core::owner_hotkeys::{MOD_ALT, MOD_CONTROL};
use afklink_protocol::InputMessage;

use super::super::fake::{self, is_keyboard, is_mouse, Harness, Out, DE, FR, RU, US, US_INTL};
use super::super::{key as dom_key, Key, Target};
use super::*;
use crate::hotkey_mods;
use crate::keymap::{code_to_vk, vk_to_scan};

// The usages the tests name.
const A: u8 = 0x04;
const B: u8 = 0x05;
const C: u8 = 0x06;
const D: u8 = 0x07;
const E: u8 = 0x08;
const F: u8 = 0x09;
const G: u8 = 0x0A;
const H: u8 = 0x0B;
const I: u8 = 0x0C;
const K: u8 = 0x0E;
const L: u8 = 0x0F;
const N: u8 = 0x11;
const O: u8 = 0x12;
const P: u8 = 0x13;
const Q: u8 = 0x14;
const T: u8 = 0x17;
const W: u8 = 0x1A;
const Y: u8 = 0x1C;
const Z: u8 = 0x1D;
const DIGIT1: u8 = 0x1E;
const DIGIT2: u8 = 0x1F;
const DIGIT6: u8 = 0x23;
const ENTER: u8 = 0x28;
const SPACE: u8 = 0x2C;

fn stroke(usage: u8, shift: bool, altgr: bool) -> Result<Stroke, Unproducible> {
    Ok(Stroke {
        usage,
        shift,
        altgr,
    })
}

/// `stroke_on` against one fake layout.
fn on(layout: fake::FakeLayout, ch: char, caps: bool) -> Result<Stroke, Unproducible> {
    let hkl = layout.hkl;
    let mut h = Harness::with(vec![layout], hkl);
    stroke_on(h.rt.host.keyboard(), ch, hkl, caps)
}

fn rel() -> InputMessage {
    InputMessage::Rel {
        dx: 0.01,
        dy: 0.0,
        s: None,
        x: None,
        y: None,
    }
}

/// Where in the log the first event of a kind is.
fn index_of(h: &Harness, what: impl Fn(&Out) -> bool) -> usize {
    h.world().log.iter().position(|(_, out)| what(out)).unwrap()
}

fn is_unicode(out: &Out) -> bool {
    matches!(out, Out::SendInput(InputMessage::Text { .. }))
}

fn wheel(game: bool) -> InputMessage {
    InputMessage::Wheel {
        dx: 0.0,
        dy: 100.0,
        mode: None,
        game: game.then_some(true),
    }
}

/// The device's mouse side, in order: button changes (`b<bits>`), moves (`r`), wheel turns (`w` with
/// the keyboard modifiers down at the time).
fn mouse_timeline(h: &Harness) -> Vec<(u64, String)> {
    h.world()
        .device_timeline()
        .into_iter()
        .filter(|(_, what)| !what.starts_with('k'))
        .collect()
}

fn line(entries: &[(u64, &str)]) -> Vec<(u64, String)> {
    entries.iter().map(|&(at, s)| (at, s.to_owned())).collect()
}

#[test]
fn the_typing_table_is_the_physical_key_table() {
    // The scan codes the layouts give back are typed as the same HID usages the viewer's physical
    // keys use: one table cannot drift from the other.
    let mut codes: Vec<String> = ('A'..='Z').map(|c| format!("Key{c}")).collect();
    codes.extend(('0'..='9').map(|c| format!("Digit{c}")));
    for code in [
        "Minus",
        "Equal",
        "BracketLeft",
        "BracketRight",
        "Backslash",
        "Semicolon",
        "Quote",
        "Backquote",
        "Comma",
        "Period",
        "Slash",
        "Space",
        "IntlBackslash",
    ] {
        codes.push(code.into());
    }
    for code in codes {
        let (vk, _) = code_to_vk(&code).unwrap();
        let scan = vk_to_scan(vk).unwrap();
        assert_eq!(
            scan_to_usage(scan).map(Key::Usage),
            dom_key(&code),
            "{code}"
        );
    }
    // Not typing keys: Enter, Backspace, Tab, Escape, the keypad (Num Lock changes it), E0 keys,
    // the Japanese and Brazilian extras past the descriptor.
    for scan in [
        0x1C, 0x0E, 0x0F, 0x01, 0x47, 0x4F, 0x52, 0x53, 0x37, 0xE01C, 0xE035, 0x73, 0x7D, 0x7E,
    ] {
        assert_eq!(scan_to_usage(scan), None, "{scan:#x}");
    }
}

#[test]
fn characters_map_to_physical_keys_on_each_layout() {
    // US.
    assert_eq!(on(fake::us(), 'a', false), stroke(A, false, false));
    assert_eq!(on(fake::us(), 'A', false), stroke(A, true, false));
    assert_eq!(on(fake::us(), '@', false), stroke(DIGIT2, true, false));
    assert_eq!(on(fake::us(), ' ', false), stroke(SPACE, false, false));
    assert_eq!(on(fake::us(), 'п', false), Err(Unproducible::NoKey));
    // Russian: its letters on the same physical keys.
    assert_eq!(on(fake::ru(), 'п', false), stroke(G, false, false));
    assert_eq!(on(fake::ru(), 'Т', false), stroke(N, true, false));
    assert_eq!(on(fake::ru(), '.', false), stroke(0x38, false, false));
    // German: Y and Z swap places; AltGr (left Ctrl + right Alt) on Q is '@'.
    assert_eq!(on(fake::de(), 'z', false), stroke(Y, false, false));
    assert_eq!(on(fake::de(), 'y', false), stroke(Z, false, false));
    assert_eq!(on(fake::de(), '@', false), stroke(Q, false, true));
    assert_eq!(on(fake::de(), '€', false), stroke(E, false, true));
    // French: A and Q swap, digits need Shift, 'é' is a key of its own.
    assert_eq!(on(fake::fr(), 'a', false), stroke(Q, false, false));
    assert_eq!(on(fake::fr(), '1', false), stroke(DIGIT1, true, false));
    assert_eq!(on(fake::fr(), 'é', false), stroke(DIGIT2, false, false));
    assert_eq!(on(fake::fr(), '@', false), stroke(0x27, false, true));
    // Beyond the Basic Multilingual Plane there is no key at all.
    assert_eq!(on(fake::us(), '🙂', false), Err(Unproducible::NoKey));
}

#[test]
fn caps_lock_and_dead_keys_are_checked_by_what_the_key_makes() {
    // Caps Lock on: the letter keys' case turns, so a lowercase letter needs Shift and a capital
    // does not; digits and punctuation do not turn.
    assert_eq!(on(fake::us(), 'a', true), stroke(A, true, false));
    assert_eq!(on(fake::us(), 'A', true), stroke(A, false, false));
    assert_eq!(on(fake::us(), '1', true), stroke(DIGIT1, false, false));
    assert_eq!(on(fake::us(), '!', true), stroke(DIGIT1, true, false));
    assert_eq!(on(fake::ru(), 'п', true), stroke(G, true, false));
    assert_eq!(on(fake::fr(), '1', true), stroke(DIGIT1, true, false));
    // Dead keys are never typed: they would wait for the next key.
    assert_eq!(on(fake::fr(), '^', false), Err(Unproducible::DeadKey));
    assert_eq!(on(fake::fr(), '¨', false), Err(Unproducible::DeadKey));
    assert_eq!(on(fake::de(), '^', false), Err(Unproducible::DeadKey));
    // A composed character has no key of its own.
    assert_eq!(on(fake::fr(), 'ê', false), Err(Unproducible::NoKey));
}

#[test]
fn normalisation_drops_newlines_and_makes_ios_typography_ascii() {
    let n = normalize("Hi\n“you” — it’s…\u{a0}ok\r\n‘x’–y");
    assert_eq!(
        n.chars.iter().collect::<String>(),
        "Hi\"you\" - it's... ok'x'-y"
    );
    assert_eq!(n.newlines, 3);
    assert_eq!(n.replaced, 9);
    assert!(normalize("\n\r\n").chars.is_empty());
    // Emoji and other characters stay: they go by Unicode later.
    assert_eq!(normalize("ok 🙂").chars.iter().collect::<String>(), "ok 🙂");
}

#[test]
fn the_language_hotkey_setting_reads_like_windows() {
    assert_eq!(parse_hotkey(None, None), LanguageHotkey::AltShift);
    assert_eq!(parse_hotkey(Some("1"), None), LanguageHotkey::AltShift);
    assert_eq!(
        parse_hotkey(Some("2"), Some("1")),
        LanguageHotkey::CtrlShift
    );
    assert_eq!(parse_hotkey(Some("3"), None), LanguageHotkey::Off);
    assert_eq!(parse_hotkey(Some("4"), None), LanguageHotkey::Grave);
    assert_eq!(parse_hotkey(None, Some("2")), LanguageHotkey::CtrlShift);
    assert_eq!(parse_hotkey(Some(" 1 "), None), LanguageHotkey::AltShift);
    assert_eq!(parse_hotkey(Some("7"), None), LanguageHotkey::Off);
}

#[test]
fn a_message_is_typed_one_paced_key_at_a_time() {
    let mut h = Harness::new();
    h.game_text("ab");
    assert!(
        h.world().log.is_empty(),
        "inject only queues: nothing is typed on the event task"
    );
    let done = h.run();
    let w = h.world();
    assert_eq!(
        w.keyboard_reports(),
        [
            (0, 0, vec![A]),
            (30, 0, vec![]),
            (50, 0, vec![B]),
            (80, 0, vec![]),
        ],
        "each key held KEY_HOLD, KEY_GAP between"
    );
    assert_eq!(done, 100, "the gap after the last key is waited out too");
    assert_eq!(w.unicode(), "");
}

#[test]
fn capitals_share_one_shift_set_ahead_of_the_key() {
    let mut h = Harness::new();
    h.game_text("ABc");
    let done = h.run();
    assert_eq!(
        h.world().keyboard_reports(),
        [
            (0, LSHIFT, vec![]),
            (10, LSHIFT, vec![A]),
            (40, LSHIFT, vec![]),
            (60, LSHIFT, vec![B]),
            (90, LSHIFT, vec![]),
            (110, 0, vec![]),
            (120, 0, vec![C]),
            (150, 0, vec![]),
        ]
    );
    assert_eq!(done, 170);
    // A message that ends on a capital restores the held state, MODIFIER_LEAD before what follows.
    let mut h = Harness::new();
    h.game_text("aB");
    let done = h.run();
    assert_eq!(h.world().keyboard_reports().last(), Some(&(110, 0, vec![])));
    assert_eq!(done, 120);
}

#[test]
fn held_panel_keys_ride_in_every_report_and_a_held_shift_is_lifted_for_lowercase() {
    let mut h = Harness::new();
    h.key("KeyW", true).unwrap();
    h.key("ShiftLeft", true).unwrap();
    h.at(100);
    h.game_text("aB");
    h.run();
    let reports: Vec<_> = h
        .world()
        .keyboard_reports()
        .into_iter()
        .filter(|(at, _, _)| *at >= 100)
        .collect();
    // Shift lifted 10 ms ahead of 'a', W held all along; Shift back for 'B'; at the end the device
    // holds what the panel holds.
    assert_eq!(
        reports,
        [
            (100, 0, vec![W]),
            (110, 0, vec![A, W]),
            (140, 0, vec![W]),
            (160, LSHIFT, vec![W]),
            (170, LSHIFT, vec![B, W]),
            (200, LSHIFT, vec![W]),
        ]
    );
    // The ledger is the panel's and never changed.
    assert_eq!(h.rt.state.held.modifiers, LSHIFT);
    assert_eq!(
        h.rt.state.held.keys.iter().copied().collect::<Vec<_>>(),
        [W]
    );
    assert!(h.rt.state.held.dirty_keyboard, "the panel still holds keys");
    // Its release is its own.
    h.at(300);
    h.key("KeyW", false).unwrap();
    h.key("ShiftLeft", false).unwrap();
    assert_eq!(h.world().keyboard_reports().last(), Some(&(300, 0, vec![])));
}

#[test]
fn ctrl_alt_or_win_held_on_either_path_sends_the_whole_message_by_unicode() {
    for code in ["ControlLeft", "AltRight", "MetaLeft"] {
        let mut h = Harness::new();
        h.key(code, true).unwrap();
        h.game_text("hi");
        h.run();
        let w = h.world();
        assert_eq!(w.unicode(), "hi", "{code} held on HID");
        assert_eq!(
            w.keyboard_reports().len(),
            1,
            "only the held key's own report"
        );
    }
    for mods in [LCTRL, LALT, 0x80, LSHIFT] {
        let mut h = Harness::new();
        h.world().sendinput_mods = mods;
        h.game_text("hi");
        h.run();
        let w = h.world();
        assert_eq!(w.unicode(), "hi", "{mods:#x} held through SendInput");
        assert!(w.keyboard_reports().is_empty());
    }
}

#[test]
fn a_held_key_or_a_full_rollover_sends_that_character_by_unicode() {
    let mut h = Harness::new();
    h.key("KeyA", true).unwrap();
    h.game_text("ab");
    h.run();
    assert_eq!(h.world().unicode(), "a");
    assert!(
        index_of(&h, is_unicode) < h.world().log.len() - 2,
        "'a' goes in its place, before 'b'"
    );
    assert_eq!(h.world().usages(), [A, B], "the held A, then the typed B");

    let mut h = Harness::new();
    for code in ["KeyQ", "KeyW", "KeyE", "KeyR", "KeyT", "KeyY"] {
        h.key(code, true).unwrap();
    }
    let before = h.world().keyboard_reports().len();
    h.game_text("a");
    h.run();
    assert_eq!(
        h.world().unicode(),
        "a",
        "six keys held: no room in the report"
    );
    assert_eq!(h.world().keyboard_reports().len(), before);
}

#[test]
fn caps_lock_on_types_lowercase_with_shift_and_capitals_without() {
    let mut h = Harness::new();
    h.world().caps = true;
    h.game_text("aB1");
    h.run();
    assert_eq!(
        h.world().key_downs(),
        [(10, LSHIFT, A), (70, 0, B), (120, 0, DIGIT1)]
    );
}

#[test]
fn a_dead_key_character_switches_layout_or_goes_by_unicode() {
    // On French '^' is dead; US types it with Shift+6.
    let mut h = Harness::with(vec![fake::fr(), fake::us()], FR);
    h.game_text("^");
    h.run();
    let w = h.world();
    assert_eq!(w.unicode(), "");
    assert_eq!(w.requests(), [(0, US)]);
    assert_eq!(w.key_downs(), [(30, LSHIFT, DIGIT6)]);
    assert_eq!(w.focused, US, "the switch is left in place");
    drop(w);

    // French alone: neither '^' nor 'ê' is typed as a key.
    let mut h = Harness::with(vec![fake::fr()], FR);
    h.game_text("^ê");
    h.run();
    assert_eq!(h.world().unicode(), "^ê");
    assert!(h.world().keyboard_reports().is_empty());
}

#[test]
fn altgr_is_left_ctrl_and_right_alt() {
    let mut h = Harness::with(vec![fake::de()], DE);
    h.game_text("@z");
    h.run();
    assert_eq!(
        h.world().keyboard_reports(),
        [
            (0, LCTRL | RALT, vec![]),
            (10, LCTRL | RALT, vec![Q]),
            (40, LCTRL | RALT, vec![]),
            (60, 0, vec![]),
            (70, 0, vec![Y]),
            (100, 0, vec![]),
        ]
    );
}

/// The PC's modifiers, as the hotkeys' guard reads them.
struct HeldAtPc(u8);

impl afklink_core::owner_hotkeys::KeyboardProbe for HeldAtPc {
    fn modifiers(&self) -> u8 {
        self.0
    }
    fn vk(&self, _: &str) -> Option<u16> {
        unreachable!("typing judges by the virtual key it presses")
    }
}

/// `text` typed with Ctrl+Alt+`vk` registered as the owner's hotkey and `held` down at the PC: the
/// letters pressed as keys, and what went by Unicode.
fn typed_beside_a_hotkey(
    layout: fake::FakeLayout,
    vk: u8,
    held: u8,
    text: &str,
) -> (Vec<u8>, String) {
    use afklink_core::owner_hotkeys::HotkeyAction;
    let hkl = layout.hkl;
    let mut h = Harness::with(vec![layout], hkl);
    let guard = HotkeyGuard::new(Box::new(HeldAtPc(held)));
    guard.set(vec![(
        HotkeyAction::Pause,
        MOD_CONTROL | MOD_ALT,
        u16::from(vk),
    )]);
    h.rt.typist.hotkeys = Some(Arc::new(guard));
    h.game_text(text);
    h.run();
    let w = h.world();
    for (_, mods, keys) in w.keyboard_reports() {
        assert!(
            keys.is_empty()
                || !keys.contains(&P)
                || (hotkey_mods(mods) | held) != MOD_CONTROL | MOD_ALT,
            "the hotkey was pressed"
        );
    }
    let last = w.keyboard_reports().last().map(|r| (r.1, r.2.len()));
    assert!(matches!(last, None | Some((0, 0))), "nothing stays down");
    (w.usages(), w.unicode())
}

/// Negative: a character on AltGr+P is Ctrl+Alt+P to Windows, the owner's pause: it goes by Unicode
/// in its place. The letters on P itself, and AltGr on other keys, are typed as keys.
#[test]
fn text_never_presses_the_owners_hotkey_and_loses_no_letter() {
    let typed = |layout, text| typed_beside_a_hotkey(layout, b'P', 0, text);
    assert_eq!(
        typed(fake::us_intl(), "pöP£p"),
        (vec![P, P, 0x20, P], "ö".to_string())
    );
    assert_eq!(typed(fake::ru(), "зЗ"), (vec![P, P], String::new()));
    // The owner's own choice, on a German keyboard's '@' (AltGr+Q).
    assert_eq!(
        typed_beside_a_hotkey(fake::de(), b'Q', 0, "q@€"),
        (vec![Q, E], "@".to_string())
    );
}

/// Negative: with Ctrl+Alt held at the PC itself, a plain letter of the text would press the hotkey.
#[test]
fn text_typed_while_ctrl_alt_is_held_at_the_pc_does_not_press_the_hotkey() {
    assert_eq!(
        typed_beside_a_hotkey(fake::us(), b'P', MOD_CONTROL | MOD_ALT, "opo"),
        (vec![O, O], "p".to_string())
    );
    assert_eq!(
        typed_beside_a_hotkey(fake::us(), b'P', MOD_CONTROL, "opo"),
        (vec![O, P, O], String::new()),
        "Ctrl alone: not the combination"
    );
}

/// Negative: a key whose virtual key cannot be read as it is about to go might be the hotkey's: the
/// character goes by Unicode.
#[test]
fn a_key_of_an_unreadable_layout_goes_by_unicode() {
    let mut h = Harness::with(vec![fake::de()], fake::de().hkl);
    h.rt.typist.hotkeys = Some(Arc::new(HotkeyGuard::new(Box::new(HeldAtPc(0)))));
    h.game_text("€");
    h.at(5);
    assert_eq!(h.world().keyboard_reports().len(), 1, "AltGr is down");
    h.world().layout_unreadable = true;
    h.run();
    let w = h.world();
    assert_eq!((w.usages(), w.unicode()), (vec![], "€".to_string()));
}

#[test]
fn mixed_text_switches_the_layout_once_and_keeps_its_order() {
    let mut h = Harness::new();
    h.game_text("hi привет");
    h.run();
    {
        let w = h.world();
        assert_eq!(w.unicode(), "");
        assert_eq!(w.usages(), [H, I, SPACE, G, H, B, D, T, N]);
        // The switch is asked for after the space went up, and confirmed by the next poll after the
        // window took it (15 ms): «п» goes down at 170.
        assert_eq!(w.requests(), [(150, RU)]);
        assert_eq!(w.key_downs()[3], (170, 0, G));
        assert_eq!(w.focused, RU, "left switched, as a person would");
    }
    // The next message needs Latin again: back to the most recently used layout that types it.
    let t = h.run();
    h.at(t + 100);
    h.game_text("ok");
    h.run();
    let w = h.world();
    assert_eq!(w.requests().last().map(|r| r.1), Some(US));
    assert_eq!(w.usages()[9..], [O, K]);
    assert_eq!(w.focused, US);
}

#[test]
fn a_window_that_ignores_the_request_gets_the_language_hotkey() {
    let mut h = Harness::new();
    h.world().takes_request = false;
    h.game_text("да");
    h.run();
    {
        let w = h.world();
        assert_eq!(w.requests(), [(0, RU)]);
        // Nothing changed within SWITCH_CONFIRM: Alt+Shift, alone, pressed and released.
        let hotkey: Vec<_> = w
            .keyboard_reports()
            .into_iter()
            .filter(|(_, _, keys)| keys.is_empty())
            .take(4)
            .collect();
        assert_eq!(
            hotkey,
            [
                (300, LALT, vec![]),
                (310, LALT | LSHIFT, vec![]),
                (340, LALT, vec![]),
                (350, 0, vec![]),
            ]
        );
        assert_eq!(w.key_downs(), [(360, 0, L), (410, 0, F)]);
        assert_eq!(w.unicode(), "");
    }
    // This window ignored the request once: the next switch goes straight to the hotkey.
    let t = h.run();
    h.at(t + 100);
    h.game_text("ok");
    h.run();
    let w = h.world();
    assert_eq!(
        w.requests().len(),
        1,
        "no second request to the same window"
    );
    assert_eq!(w.focused, US);
    assert_eq!(w.usages()[2..], [O, K]);
}

#[test]
fn when_no_switch_works_the_character_goes_by_unicode_in_its_place() {
    let mut h = Harness::new();
    {
        let mut w = h.world();
        w.takes_request = false;
        w.hotkey_works = false;
    }
    h.game_text("aдд b");
    h.run();
    let w = h.world();
    assert_eq!(w.unicode(), "дд");
    assert_eq!(
        w.usages(),
        [A, SPACE, B],
        "Latin still typed as keys, in order"
    );
    assert_eq!(w.requests().len(), 1, "one try per message for a layout");
    assert_eq!(
        w.count(
            |o| matches!(o, Out::Report(r) if fake::keyboard(r) == Some((LALT | LSHIFT, vec![])))
        ),
        1,
        "one hotkey press"
    );
    // The first «д» waited out the request (300 ms) and the hotkey (300 ms more).
    let first = w
        .log
        .iter()
        .find(|(_, o)| is_unicode(o))
        .map(|(at, _)| fake::ms(*at))
        .unwrap();
    assert_eq!(first, 50 + 300 + 50 + 300);
    drop(w);

    // No hotkey set: after the request times out, straight to Unicode.
    let mut h = Harness::new();
    {
        let mut w = h.world();
        w.takes_request = false;
        w.hotkey = LanguageHotkey::Off;
    }
    h.game_text("д");
    h.run();
    assert_eq!(h.world().unicode(), "д");
    assert!(h.world().keyboard_reports().is_empty());
    assert_eq!(
        h.world().last_at(is_unicode),
        Some(300),
        "SWITCH_CONFIRM, then Unicode"
    );

    // A refused request (an administrator window) goes to the hotkey at once.
    let mut h = Harness::new();
    h.world().request_refused = true;
    h.game_text("д");
    h.run();
    assert_eq!(h.world().key_downs(), [(60, 0, L)]);
}

#[test]
fn the_enter_after_a_line_waits_for_it_and_moves_wait_only_behind_a_key() {
    let mut h = Harness::new();
    h.game_text("ab");
    h.at(20);
    // Only text waits: the move goes at once, between typed keys.
    h.inject(rel()).unwrap();
    h.at(45);
    h.key("Enter", true).unwrap();
    h.key("Enter", false).unwrap();
    h.at(60);
    // Now a key waits: the move waits behind it.
    h.inject(rel()).unwrap();
    h.run();
    let w = h.world();
    assert_eq!(
        w.keyboard_reports(),
        [
            (0, 0, vec![A]),
            (30, 0, vec![]),
            (50, 0, vec![B]),
            (80, 0, vec![]),
            // The line is done at 100; the Enter follows, held its minimum.
            (100, 0, vec![ENTER]),
            (130, 0, vec![]),
        ]
    );
    let moves: Vec<_> = w
        .log
        .iter()
        .filter(|(_, o)| is_mouse(o))
        .map(|(at, _)| fake::ms(*at))
        .collect();
    // The second move goes right after the Enter came up.
    assert_eq!(moves, [20, 130]);
}

#[test]
fn further_text_waits_behind_game_text() {
    let mut h = Harness::new();
    h.game_text("ab");
    h.at(1);
    h.inject(InputMessage::Text {
        text: "x".into(),
        game: None,
    })
    .unwrap();
    h.game_text("c");
    h.run();
    let w = h.world();
    assert_eq!(w.unicode(), "x");
    assert_eq!(w.last_at(is_unicode), Some(100), "after 'b', in its turn");
    assert_eq!(w.key_downs().last(), Some(&(100, 0, C)));
}

#[test]
fn release_all_mid_text_drops_the_rest() {
    let mut h = Harness::new();
    h.game_text("abcdef");
    h.at(1);
    h.key("Enter", true).unwrap();
    h.key("Enter", false).unwrap();
    h.at(60);
    h.release_all();
    h.run();
    let w = h.world();
    assert_eq!(
        w.keyboard_reports(),
        [
            (0, 0, vec![A]),
            (30, 0, vec![]),
            (50, 0, vec![B]),
            (60, 0, vec![]),
        ],
        "'b' released by the neutral report; nothing after it, no Enter"
    );
    assert_eq!(w.count(|o| matches!(o, Out::SendInputRelease)), 1);
    assert!(!h.rt.typist.has_work());
}

#[test]
fn a_failed_write_mid_text_stops_typing_without_a_replay() {
    let mut h = Harness::new();
    h.world().failures.extend([false, false, true]);
    h.game_text("abc");
    h.at(1);
    h.key("Enter", true).unwrap();
    h.run();
    {
        let w = h.world();
        assert_eq!(
            w.keyboard_reports(),
            [(0, 0, vec![A]), (30, 0, vec![]), (50, 0, vec![]),],
            "the failed 'b' is never replayed; the neutral cleanup follows at once"
        );
        assert_eq!(w.count(|o| matches!(o, Out::SendInputRelease)), 1);
    }
    assert!(!h.rt.broken && !h.rt.state.failed, "the cleanup worked");

    // The cleanup failing too: the device is unusable, and later game text goes by Unicode.
    let mut h = Harness::new();
    h.world().failures.extend([true; 4]);
    h.game_text("ab");
    h.run();
    assert!(h.rt.broken);
    h.game_text("cd");
    assert_eq!(h.world().unicode(), "cd");
    assert!(!h.rt.typist.has_work());
}

#[test]
fn the_emulated_repeat_is_stopped_once_per_message() {
    let mut h = Harness::new();
    h.game_text("abc");
    h.run();
    assert_eq!(h.world().repeat_stops, 1);
    h.game_text("de");
    h.run();
    assert_eq!(h.world().repeat_stops, 2);
    // A message sent whole by Unicode presses nothing through the driver.
    h.world().sendinput_mods = LCTRL;
    h.game_text("fg");
    h.run();
    assert_eq!(h.world().repeat_stops, 2);
}

#[test]
fn a_secure_desktop_mid_line_gets_nothing_not_even_the_queued_enter() {
    // The worker looks at the desktop afresh before every step: no cache lets a key through.
    for target in [Target::Blocked, Target::Unknown] {
        let mut h = Harness::new();
        h.game_text("abcdef");
        h.at(1);
        h.key("Enter", true).unwrap();
        h.key("Enter", false).unwrap();
        h.at(60);
        h.world().target = target;
        h.run();
        let w = h.world();
        assert_eq!(
            w.keyboard_reports(),
            [
                (0, 0, vec![A]),
                (30, 0, vec![]),
                (50, 0, vec![B]),
                // 'b' was down: released at once, so it cannot repeat into the prompt. Nothing
                // after that: no more letters, and no Enter to confirm anything.
                (60, 0, vec![]),
            ],
            "{target:?}"
        );
        assert_eq!(w.count(|o| matches!(o, Out::SendInputRelease)), 1);
        assert_eq!(w.unicode(), "", "nothing by Unicode either");
        drop(w);
        assert!(!h.rt.typist.has_work());
    }

    // The flip between the step's look and the report's own: the report is refused all the same.
    let mut h = Harness::new();
    h.game_text("abc");
    h.at(1);
    h.key("Enter", true).unwrap();
    h.at(40);
    // At 50 the step looks (allowed), then the report for 'b' looks: blocked by then.
    let looks = h.world().target_looks;
    h.world().flip_at_look = Some((looks + 2, Target::Blocked));
    h.run();
    let w = h.world();
    assert_eq!(
        w.keyboard_reports(),
        [(0, 0, vec![A]), (30, 0, vec![])],
        "'b' is never written, nor the Enter"
    );
    assert_eq!(w.unicode(), "");
    assert_eq!(w.count(|o| matches!(o, Out::SendInputRelease)), 1);
}

/// Game-only mode: the worker types into the game's window only. Another window taking the front
/// mid-line gets nothing — not the rest of the line, not the queued Enter — and what the typing held
/// is released; with the game's window not shown nothing queued goes at all. Outside the mode the
/// foreground window does not matter, as before.
#[test]
fn in_game_only_mode_queued_text_goes_only_while_the_game_has_the_front() {
    use super::super::QueueGate;
    const GAME: usize = 0x40666;
    const NOTEPAD: usize = 0x20;

    let mut h = Harness::new();
    h.world().foreground = GAME;
    h.rt.confine_to(QueueGate::Game(GAME));
    h.game_text("abcdef");
    h.at(1);
    h.key("Enter", true).unwrap();
    h.key("Enter", false).unwrap();
    h.at(60);
    h.world().foreground = NOTEPAD;
    h.run();
    let w = h.world();
    assert_eq!(
        w.keyboard_reports(),
        [
            (0, 0, vec![A]),
            (30, 0, vec![]),
            (50, 0, vec![B]),
            // The worker's next look sees Notepad in front: 'b' comes up at once by the neutral
            // report, and nothing after it goes.
            (60, 0, vec![]),
        ]
    );
    assert_eq!(w.count(|o| matches!(o, Out::SendInputRelease)), 1);
    assert_eq!(w.unicode(), "", "nothing by Unicode either");
    drop(w);
    assert!(!h.rt.typist.has_work());

    // The game's window not shown: nowhere.
    let mut h = Harness::new();
    h.rt.confine_to(QueueGate::Closed);
    h.game_text("ab");
    h.run();
    assert!(h.world().keyboard_reports().is_empty());
    assert_eq!(h.world().unicode(), "");
    assert!(!h.rt.typist.has_work());

    // Back in front: typed.
    let mut h = Harness::new();
    h.world().foreground = GAME;
    h.rt.confine_to(QueueGate::Game(GAME));
    h.game_text("ab");
    h.run();
    assert_eq!(h.world().usages(), vec![A, B]);

    // Outside the mode, as before: whatever window has the front.
    let mut h = Harness::new();
    h.world().foreground = NOTEPAD;
    h.game_text("ab");
    h.run();
    assert_eq!(h.world().usages(), vec![A, B]);
}

#[test]
fn game_text_goes_by_unicode_at_once_where_hid_may_not_go() {
    let mut h = Harness::new();
    h.world().target = Target::Blocked;
    h.game_text("hi");
    assert!(!h.rt.typist.has_work(), "nothing queued");
    let w = h.world();
    assert_eq!(w.unicode(), "hi");
    assert!(
        w.log.iter().any(|(_, o)| matches!(
            o,
            Out::SendInput(InputMessage::Text {
                game: Some(true),
                ..
            })
        )),
        "today's path, the message as it came"
    );
    drop(w);

    // Text not marked game keeps today's path with the device open.
    let mut h = Harness::new();
    h.inject(InputMessage::Text {
        text: "hi\n".into(),
        game: None,
    })
    .unwrap();
    assert_eq!(h.world().unicode(), "hi\n", "not normalised either");
    assert!(!h.rt.typist.has_work());
}

#[test]
fn a_newline_alone_types_nothing() {
    let mut h = Harness::new();
    h.game_text("\n");
    assert!(!h.rt.typist.has_work());
    h.run();
    assert!(h.world().log.is_empty());
}

#[test]
fn a_quick_tap_is_held_for_the_minimum_and_keeps_its_order() {
    let mut h = Harness::new();
    h.key("Enter", true).unwrap();
    h.at(2);
    h.key("Enter", false).unwrap();
    h.at(5);
    h.key("KeyA", true).unwrap();
    h.inject(rel()).unwrap();
    h.run();
    {
        let w = h.world();
        assert_eq!(
            w.keyboard_reports(),
            [(0, 0, vec![ENTER]), (30, 0, vec![]), (30, 0, vec![A])],
            "the release waits until the key was down 30 ms; the next key goes right \
             after it"
        );
        assert_eq!(
            w.last_at(is_mouse),
            Some(30),
            "the move waits behind the release too"
        );
    }
    let short_taps = |h: &Harness| lock(&h.rt.typist.follow).totals().short_taps;
    assert_eq!((short_taps(&h), h.rt.tap_deferrals), (1, 0), "only counted");
    // A key held longer is released at once.
    h.at(80);
    h.key("KeyA", false).unwrap();
    assert_eq!(h.world().keyboard_reports().last(), Some(&(80, 0, vec![])));
    assert_eq!(short_taps(&h), 1);

    // `ra` while a release waits: everything is released now, and nothing waits any more.
    h.at(200);
    h.key("Space", true).unwrap();
    h.at(201);
    h.key("Space", false).unwrap();
    h.at(205);
    h.release_all();
    assert!(!h.rt.typist.has_work());
    h.at(300);
    assert_eq!(
        h.world().keyboard_reports()[4..],
        [(200, 0, vec![SPACE]), (205, 0, vec![])]
    );
}

/// The line for taps held to the minimum names the viewer's own keys (`k.src`), counts the buttons, and
/// says the hold the viewer gave: not of what waited in the queue, nor a key of its keyboard by name.
#[test]
fn the_tap_line_names_our_keys_counts_the_buttons_and_says_the_shortest_hold() {
    use afklink_protocol::KeySource;
    let log = logged(|| {
        let mut h = Harness::new();
        h.key_from("F1", true, Some(KeySource::Cell)).unwrap();
        h.at(4);
        h.key_from("F1", false, Some(KeySource::Cell)).unwrap();
        // Behind the waiting release, their holds the queue's: a tap of the viewer's own keyboard, and
        // a click.
        h.at(5);
        h.key("KeyX", true).unwrap();
        h.at(6);
        h.key("KeyX", false).unwrap();
        h.at(7);
        h.button(0, true).unwrap();
        h.at(8);
        h.button(0, false).unwrap();
        h.run();
        // And a click by itself.
        h.at(500);
        h.button(0, true).unwrap();
        h.at(503);
        h.button(0, false).unwrap();
        h.run();
    });
    let click = log.lines().rfind(|l| l.contains("tap_deferrals="));
    let click = click.unwrap_or_default();
    assert!(click.contains("tap_buttons=1 tap_shortest_ms=3"), "{click}");
    let line = log
        .lines()
        .find(|l| l.contains("short taps held to the minimum"))
        .unwrap_or_else(|| panic!("no tap line:\n{log}"));
    assert!(line.contains("tap_deferrals=1"), "{line}");
    assert!(line.contains("tap_keys=F1 "), "{line}");
    assert!(
        !line.contains("tap_keys_other"),
        "its keyboard's are counted in the layout line: {line}"
    );
    assert!(line.contains("tap_buttons=0"), "{line}");
    let shortest: u64 = line
        .split("tap_shortest_ms=")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("no shortest hold: {line}"));
    assert_eq!(shortest, 4, "{line}");
    assert!(
        !log.contains("KeyX"),
        "a key of the viewer's keyboard named:\n{log}"
    );
}

#[test]
fn a_queue_that_cannot_wait_is_sent_at_once_in_order() {
    let mut h = Harness::new();
    h.game_text("Abc");
    h.at(1);
    // Shift is down for 'A': the wheel is held for it; the Enter queues.
    h.inject(wheel(true)).unwrap();
    h.key("Enter", true).unwrap();
    h.at(20);
    let now = h.now;
    h.rt.flush_unpaced(now, "test");
    assert!(!h.rt.typist.has_work());
    assert_eq!(
        mouse_timeline(&h),
        line(&[(30, "w+mods00")]),
        "the wheel goes after the Shift, before the Enter"
    );
    let w = h.world();
    assert_eq!(
        w.unicode(),
        "bc",
        "'A' was down: released and counted as typed"
    );
    let restore = w
        .log
        .iter()
        .position(|(_, o)| matches!(o, Out::Report(r) if fake::keyboard(r) == Some((0, vec![]))))
        .unwrap();
    let unicode = w.log.iter().position(|(_, o)| is_unicode(o)).unwrap();
    let enter = w
        .log
        .iter()
        .position(
            |(_, o)| matches!(o, Out::Report(r) if fake::keyboard(r) == Some((0, vec![ENTER]))),
        )
        .unwrap();
    assert!(restore < unicode && unicode < enter, "in order");
    assert_eq!(
        fake::ms(w.log[unicode].0) - fake::ms(w.log[restore].0),
        10,
        "the Unicode rest waits MODIFIER_LEAD after the modifiers went up"
    );
}

#[test]
fn a_failed_write_ends_a_queue_sent_at_once() {
    // «A» is down with Shift, two wheels wait for it, then Enter and W. Whichever write fails.
    let queued = || {
        let mut h = Harness::new();
        h.game_text("Abc");
        h.at(1);
        h.inject(wheel(true)).unwrap();
        h.inject(wheel(true)).unwrap();
        for code in ["Enter", "KeyW"] {
            h.key(code, true).unwrap();
            h.key(code, false).unwrap();
        }
        h.at(20);
        h
    };
    let reports = |h: &Harness| h.world().count(|o| matches!(o, Out::Report(_)));
    let writes = {
        let mut h = queued();
        let (now, before) = (h.now, reports(&h));
        assert!(h.rt.flush_unpaced(now, "test"));
        reports(&h) - before
    };
    assert_eq!(writes, 7, "the restore, two wheels, two keys down and up");
    for failing in 0..writes {
        let mut h = queued();
        let (now, before) = (h.now, h.world().log.len());
        h.world().failures = (0..=failing).map(|i| i == failing).collect();
        assert!(!h.rt.flush_unpaced(now, "test"), "write {failing}");
        assert!(!h.rt.typist.has_work() && h.rt.typist.held_wheels.is_empty());
        assert!(h.rt.state.held.keys.is_empty() && !h.rt.state.failed);
        assert!(h.rt.defer_taps);
        let w = h.world();
        let sent: Vec<_> = w.log[before..]
            .iter()
            .filter_map(|(_, o)| match o {
                Out::Report(r) => Some(*r),
                _ => None,
            })
            .collect();
        for r in &sent[failing..] {
            let let_go = fake::keyboard(r) == Some((0, vec![])) || r[2] == 3 && r[3..9] == [0; 6];
            assert!(let_go, "after write {failing}: {r:?}");
        }
        let last = w.keyboard_reports().pop().unwrap();
        assert_eq!((last.1, last.2), (0, vec![]), "write {failing}: let go");
        assert_eq!(
            w.log[before..]
                .iter()
                .filter(|(_, o)| matches!(o, Out::SendInput(e) if !matches!(e, InputMessage::Text { .. })))
                .count(),
            0,
            "nothing goes by the other path"
        );
    }
}

#[test]
fn text_over_the_queue_limit_goes_by_unicode_in_its_turn() {
    let mut h = Harness::new();
    h.game_text("ab");
    let long = "x".repeat(MAX_QUEUED_CHARS);
    h.game_text(&long);
    h.run();
    let w = h.world();
    assert_eq!(w.usages(), [A, B]);
    assert_eq!(w.unicode(), long);
    assert_eq!(w.last_at(is_unicode), Some(100), "after 'ab', in its turn");
}

/// A writer the log-capture test reads back.
#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Everything logged, at every level (trace included), while `f` runs on this thread — without
/// timestamps, so two runs compare line for line.
pub(in super::super) fn logged(f: impl FnOnce()) -> String {
    let capture = Capture::default();
    let writer = capture.clone();
    let ours = tracing::Dispatch::new(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .without_time()
            .with_writer(move || writer.clone())
            .finish(),
    );
    // While only one dispatcher exists, tracing asks the registering thread's own default whether a
    // callsite is wanted: a line first reached on another test's thread (which has none) would be
    // cached as unwanted, and missing here. A second live dispatcher — nobody's default, it receives
    // nothing — makes tracing ask every live dispatcher instead.
    let _second = tracing::Dispatch::new(tracing_subscriber::registry());
    tracing::dispatcher::with_default(&ours, f);
    let log = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    log
}

/// Nothing per character or per report reaches the log: the pattern of capitals, AltGr and
/// switches would be the shape of a password.
fn assert_no_per_character_trace(log: &str) {
    for leak in ["index=", "modifiers=", "key_down", "keyboard report"] {
        assert!(!log.contains(leak), "{leak:?} in the log:\n{log}");
    }
}

#[test]
fn typed_text_never_reaches_the_log() {
    let log = logged(|| {
        let mut h = Harness::new();
        // The window ignores the request, so every switch line and the hotkey are logged too.
        h.world().takes_request = false;
        h.game_text("секрет 🙂");
        h.key("Enter", true).unwrap();
        h.key("Enter", false).unwrap();
        let t = h.run();
        h.game_text("пароль");
        h.at(t + 45);
        h.release_all();
        h.run();
    });
    assert!(
        log.contains("game text typed") && log.contains("keyboard layout switched"),
        "the capture works:\n{log}"
    );
    for c in "секрет🙂пароль".chars() {
        assert!(!log.contains(c), "{c:?} reached the log:\n{log}");
    }
    assert!(
        !log.contains("\\u{"),
        "no escaped characters either:\n{log}"
    );
    assert_no_per_character_trace(&log);
}

#[test]
fn a_passwords_capitals_and_altgr_leave_no_trace_in_the_log() {
    // Two ASCII passwords of one length whose capitals, Shift symbols and AltGr sit in different
    // places: at every level, trace included, their logs are the same line for line.
    let type_on_german = |text: &'static str| {
        logged(move || {
            let mut h = Harness::with(vec![fake::de()], DE);
            h.game_text(text);
            h.run();
        })
    };
    let one = type_on_german("Pa$w0rd@Ex1");
    let other = type_on_german("p@A$W0RdeX1");
    assert!(one.contains("game text typed"), "the capture works:\n{one}");
    assert_no_per_character_trace(&one);
    assert_eq!(one, other, "the log shows the text's shape");
}

#[test]
fn every_report_typing_writes_is_a_keyboard_report() {
    // Typing never touches the mouse or the media keys, and ends where it began.
    let mut h = Harness::new();
    h.game_text("Hi, мир!");
    h.run();
    let w = h.world();
    assert!(w
        .log
        .iter()
        .all(|(_, o)| is_keyboard(o) || matches!(o, Out::Request(_))));
    assert_eq!(
        w.keyboard_reports().last().map(|r| (r.1, r.2.len())),
        Some((0, 0))
    );
    assert!(!h.rt.state.held.dirty_keyboard);
}

// Moves, clicks and the wheel around typing (review finding 1).

#[test]
fn a_tap_during_typing_lands_where_the_pointer_was_before_the_move_after_it() {
    let mut h = Harness::new();
    h.game_text("abc");
    h.at(10);
    h.button(0, true).unwrap();
    h.at(12);
    h.button(0, false).unwrap();
    h.at(15);
    h.inject(rel()).unwrap();
    assert!(
        h.world().mouse_reports().is_empty(),
        "the move waits behind the click"
    );
    h.run();
    // The line ends at 150; the click goes, held its minimum; then the move, right after it.
    assert_eq!(
        mouse_timeline(&h),
        line(&[(150, "b1"), (180, "b0"), (180, "r")])
    );
}

#[test]
fn a_queued_button_release_is_not_outrun_by_a_drag() {
    let mut h = Harness::new();
    h.button(2, true).unwrap();
    h.at(5);
    h.game_text("ab");
    h.at(20);
    h.button(2, false).unwrap();
    h.at(25);
    h.inject(rel()).unwrap();
    h.at(30);
    h.inject(rel()).unwrap();
    h.run();
    // The right button (HID bit 2) comes up when the line is done, and only then do the moves go:
    // no camera turn with the button still down.
    assert_eq!(
        mouse_timeline(&h),
        line(&[(0, "b2"), (105, "b0"), (105, "r"), (105, "r")])
    );
}

#[test]
fn a_wheel_during_a_capital_waits_for_the_shift_to_go_up() {
    let mut h = Harness::new();
    h.game_text("AB");
    h.at(15);
    // 'A' is down with Shift: a game wheel and a desktop wheel come.
    h.inject(wheel(true)).unwrap();
    h.inject(wheel(false)).unwrap();
    h.run();
    let w = h.world();
    assert_eq!(
        w.keyboard_reports(),
        [
            (0, LSHIFT, vec![]),
            (10, LSHIFT, vec![A]),
            (40, LSHIFT, vec![]),
            // At the next character the typing lets Shift up for the wheels…
            (60, 0, vec![]),
            // …and presses it again MODIFIER_LEAD ahead of 'B'.
            (70, LSHIFT, vec![]),
            (80, LSHIFT, vec![B]),
            (110, LSHIFT, vec![]),
            (130, 0, vec![]),
        ]
    );
    drop(w);
    assert_eq!(
        mouse_timeline(&h),
        line(&[(60, "w+mods00")]),
        "the game wheel turns with no modifier down"
    );
    let w = h.world();
    let shift_up = w
        .log
        .iter()
        .position(|(at, o)| fake::ms(*at) == 60 && is_keyboard(o))
        .unwrap();
    let desktop_wheel = w
        .log
        .iter()
        .position(|(_, o)| matches!(o, Out::SendInput(InputMessage::Wheel { .. })))
        .unwrap();
    assert!(
        shift_up < desktop_wheel,
        "the desktop wheel, by SendInput, waits too"
    );
}

// What waited behind a line does not take the time it took on the phone once more.

#[test]
fn a_tap_queued_behind_a_line_is_held_the_minimum() {
    for released in [90, 12] {
        let mut h = Harness::new();
        h.game_text("ab");
        h.at(10);
        h.button(0, true).unwrap();
        h.at(released);
        h.button(0, false).unwrap();
        h.run();
        assert_eq!(mouse_timeline(&h), line(&[(100, "b1"), (130, "b0")]));
    }
}

#[test]
fn a_key_held_while_a_line_was_typed_is_a_tap_after_it() {
    // 25 characters: the line takes 1250 ms. W held 900 ms meanwhile.
    let mut h = Harness::new();
    h.game_text("abcdefghijabcdefghijabcde");
    h.at(10);
    h.key("KeyW", true).unwrap();
    h.at(910);
    h.key("KeyW", false).unwrap();
    h.run();
    let reports = h.world().keyboard_reports();
    assert_eq!(
        reports[reports.len() - 2..],
        [(1250, 0, vec![W]), (1280, 0, vec![])]
    );
}

#[test]
fn a_quick_click_is_held_for_the_minimum_and_a_move_waits_behind_it() {
    let mut h = Harness::new();
    h.button(0, true).unwrap();
    h.at(3);
    h.button(0, false).unwrap();
    h.at(10);
    h.inject(rel()).unwrap();
    h.run();
    assert_eq!(
        mouse_timeline(&h),
        line(&[(0, "b1"), (30, "b0"), (30, "r")])
    );
    assert_eq!(h.rt.tap_deferrals, 1);
    // A click held longer is released at once.
    h.at(100);
    h.button(0, true).unwrap();
    h.at(150);
    h.button(0, false).unwrap();
    assert_eq!(mouse_timeline(&h).last(), Some(&(150, "b0".to_owned())));
    assert_eq!(h.rt.tap_deferrals, 1);
}

// What waited goes in order as soon as its turn comes; only the minimum hold and a chord's pause space it.

#[test]
fn keys_and_moves_behind_a_short_tap_go_in_order_with_no_gap() {
    let mut h = Harness::new();
    h.key("ShiftLeft", true).unwrap();
    h.at(1);
    h.inject(rel()).unwrap();
    h.at(2);
    h.key("KeyQ", true).unwrap();
    h.at(3);
    h.inject(rel()).unwrap();
    h.at(4);
    h.key("KeyQ", false).unwrap();
    h.at(10);
    h.inject(rel()).unwrap();
    h.at(12);
    h.key("ShiftLeft", false).unwrap();
    h.at(20);
    h.inject(rel()).unwrap();
    h.run();
    let q = format!("k02[{Q}]");
    assert_eq!(
        h.world().device_timeline(),
        line(&[
            (0, "k02[]"),
            (1, "r"),
            (2, &q),
            (3, "r"),
            (32, "k02[]"),
            (32, "r"),
            (32, "k00[]"),
            (32, "r"),
        ])
    );
}

#[test]
fn a_click_behind_a_short_tap_lands_after_the_move_before_it() {
    let mut h = Harness::new();
    h.key("KeyW", true).unwrap();
    h.at(2);
    h.key("KeyW", false).unwrap();
    h.at(5);
    h.inject(rel()).unwrap();
    h.at(8);
    h.button(0, true).unwrap();
    h.at(10);
    h.button(0, false).unwrap();
    h.at(12);
    h.inject(rel()).unwrap();
    h.run();
    assert_eq!(
        mouse_timeline(&h),
        line(&[(30, "r"), (30, "b1"), (60, "b0"), (60, "r")])
    );
}

/// The second press goes right after the release before it, in a report of its own.
#[test]
fn the_same_key_twice_is_two_presses_each_held_the_minimum() {
    let mut h = Harness::new();
    for (ms, down) in [(0, true), (5, false), (10, true), (15, false)] {
        h.at(ms);
        h.key("KeyW", down).unwrap();
    }
    h.run();
    assert_eq!(
        h.world().keyboard_reports(),
        [
            (0, 0, vec![W]),
            (30, 0, vec![]),
            (30, 0, vec![W]),
            (60, 0, vec![]),
        ]
    );
}

#[test]
fn a_key_behind_a_queued_language_chord_waits_for_the_layout() {
    let mut h = Harness::new();
    h.key("KeyQ", true).unwrap();
    h.key("KeyQ", false).unwrap();
    h.at(1);
    h.key("AltLeft", true).unwrap();
    h.key("ShiftLeft", true).unwrap();
    h.key("ShiftLeft", false).unwrap();
    h.key("AltLeft", false).unwrap();
    h.key("KeyW", true).unwrap();
    h.run();
    // Q comes up at 30, the chord's keys at 60.
    assert_eq!(h.world().key_downs().last(), Some(&(90, 0, W)));
}

/// Behind a typed line, what may bring another window to the front holds the next key back, and the
/// moves behind it; in a fight, with no text, nothing does.
#[test]
fn a_key_behind_a_line_waits_for_the_window_that_comes_to_the_front() {
    for (typed, code, button, waits) in [
        (true, "AltLeft", None, 150),
        (true, "MetaRight", None, 150),
        (true, "ControlLeft", None, 0),
        (true, "", Some(0), 150),
        // From its press: it moves the focus.
        (true, "Tab", None, 120),
        (false, "Tab", None, 0),
        (false, "AltLeft", None, 0),
        (false, "", Some(0), 0),
    ] {
        let mut h = Harness::new();
        if typed {
            h.game_text("ab");
        } else {
            h.key("KeyQ", true).unwrap();
            h.key("KeyQ", false).unwrap();
        }
        for down in [true, false] {
            match button {
                Some(b) => h.button(b, down).unwrap(),
                None => h.key(code, down).unwrap(),
            }
        }
        h.key("KeyW", true).unwrap();
        h.inject(rel()).unwrap();
        h.run();
        // The line ends at 100, the tap at 30; the switch is let go 30 ms later.
        let goes = if typed { 130 } else { 60 } + waits;
        let what = format!("typed {typed}, {code} {button:?}");
        assert_eq!(h.world().key_downs().last(), Some(&(goes, 0, W)), "{what}");
        assert_eq!(
            mouse_timeline(&h).last(),
            Some(&(goes, "r".to_owned())),
            "{what}"
        );
    }
}

/// So does a phone's text: it is for the new window too.
#[test]
fn a_text_waits_for_the_window_that_comes_to_the_front() {
    let mut h = Harness::new();
    h.game_text("ab");
    h.button(0, true).unwrap();
    h.button(0, false).unwrap();
    h.inject(InputMessage::Text {
        text: "hi".into(),
        game: None,
    })
    .unwrap();
    h.run();
    let text = |out: &Out| matches!(out, Out::SendInput(InputMessage::Text { .. }));
    assert_eq!(h.world().last_at(text), Some(280));
}

/// So does the next line, and without a click it goes as ever.
#[test]
fn a_line_waits_for_the_window_that_comes_to_the_front() {
    for (click, goes) in [(true, 280), (false, 100)] {
        let mut h = Harness::new();
        h.game_text("ab");
        if click {
            h.button(0, true).unwrap();
            h.button(0, false).unwrap();
        }
        h.game_text("wq");
        h.run();
        assert_eq!(
            h.world().key_downs()[2..],
            [(goes, 0, W), (goes + 50, 0, Q)],
            "click {click}"
        );
    }
}

/// The click or Tab was the last thing queued: what comes right after it waits all the same, until the end
/// of that pause, and what comes later goes at once. With nothing queued before the click nothing waits.
#[test]
fn the_wait_for_a_window_outlives_the_queue() {
    let text = || InputMessage::Text {
        text: "w".into(),
        game: None,
    };
    let lands = |h: &Harness| {
        let w = h.world();
        let by_unicode = w.last_at(is_unicode);
        by_unicode.or(w.key_downs().last().map(|&(at, ..)| at))
    };
    // The line ends at 100; the click is let go at 130, Tab pressed at 100.
    for (line, tab, comes, goes) in [
        (true, false, 140, 280),
        (true, false, 279, 280),
        (true, false, 280, 280),
        (true, true, 140, 250),
        (false, false, 140, 140),
        (false, true, 140, 140),
    ] {
        for what in ["key", "text", "line"] {
            let mut h = Harness::new();
            if line {
                h.game_text("ab");
            } else {
                h.at(100);
            }
            for down in [true, false] {
                if tab {
                    h.key("Tab", down).unwrap();
                } else {
                    h.button(0, down).unwrap();
                }
            }
            h.at(comes);
            assert!(!h.rt.typist.has_work());
            match what {
                "key" => h.key("KeyW", true).unwrap(),
                "text" => h.inject(text()).unwrap(),
                _ => h.game_text("w"),
            }
            h.run();
            let case = format!("line {line}, tab {tab}, {what} at {comes}");
            assert_eq!(lands(&h), Some(goes), "{case}");
            let lag = h.rt.typist.lag_max_ms.load(Relaxed);
            assert!(lag <= 30, "{case}: only a tap's own hold counts, {lag}");
        }
    }
}

/// What waits in that pause goes on with the typing before it: a click behind it brings a pause of its
/// own. A key held since before is no new press, and a release of everything ends the wait.
#[test]
fn what_waits_after_the_queue_goes_on_with_its_typing() {
    let clicked = || {
        let mut h = Harness::new();
        h.game_text("ab");
        h.button(0, true).unwrap();
        h.button(0, false).unwrap();
        h.at(140);
        h
    };
    let mut h = clicked();
    h.key("KeyW", true).unwrap();
    h.key("KeyW", false).unwrap();
    h.button(0, true).unwrap();
    h.button(0, false).unwrap();
    h.key("KeyQ", true).unwrap();
    h.run();
    // W is let go at 310, the button at 340.
    assert_eq!(h.world().key_downs()[2..], [(280, 0, W), (490, 0, Q)]);

    let mut h = clicked();
    h.release_all();
    h.key("KeyW", true).unwrap();
    assert_eq!(h.world().key_downs().last(), Some(&(140, 0, W)));

    let mut h = Harness::new();
    h.key("KeyW", true).unwrap();
    h.game_text("ab");
    h.button(0, true).unwrap();
    h.button(0, false).unwrap();
    h.at(140);
    h.key("KeyW", true).unwrap();
    assert!(!h.rt.typist.has_work(), "a repeat");
    h.key("KeyW", false).unwrap();
    assert!(h.rt.state.held.keys.is_empty());
}

/// A queue sent at once waits for nothing: the line typed behind a Tab or a click is dropped, not sent to
/// the field before it, and so is everything once the game's window lost the front. Without either all of
/// it goes, as ever.
#[test]
fn a_full_queue_sends_no_line_where_it_was_not_typed() {
    use super::super::QueueGate;
    const GAME: usize = 0x40666;
    for (leads, front, sent) in [
        (Some("Tab"), true, "hello"),
        (Some(""), true, "hello"),
        (None, true, "hellosecret"),
        (None, false, ""),
    ] {
        let mut h = Harness::new();
        h.world().foreground = GAME;
        h.rt.confine_to(QueueGate::Game(GAME));
        h.game_text("hello");
        h.key("KeyQ", true).unwrap();
        match leads {
            Some("") => {
                h.button(0, true).unwrap();
                h.button(0, false).unwrap();
            }
            Some(code) => {
                h.key(code, true).unwrap();
                h.key(code, false).unwrap();
            }
            None => {}
        }
        h.game_text("secret");
        while h.rt.typist.queue.len() < MAX_QUEUED_JOBS {
            h.inject(rel()).unwrap();
        }
        if !front {
            h.world().foreground = 0x20;
        }
        let log = logged(|| h.inject(rel()).unwrap());
        assert_eq!(h.world().unicode(), sent, "{leads:?}, front {front}");
        let dropped = log.contains("the input queued behind it dropped");
        assert_eq!(dropped, sent != "hellosecret", "{log}");
        assert_eq!(log.contains("texts=1 chars=6"), leads.is_some(), "{log}");
        assert!(!h.rt.typist.has_work() && h.rt.defer_taps);
        let held = !h.rt.state.held.keys.is_empty();
        assert_eq!(held, !dropped, "everything is let go with it");
        assert_eq!(h.rt.state.mouse.buttons(), 0);
    }
}

/// More than half a second after the line, with the queue still behind it, the key after a click goes as long
/// after it as the person had it, 150 ms at most. Only the first: the next click may be one of a fight.
#[test]
fn a_click_long_after_typing_has_the_persons_gap_once() {
    // When the first click arrives, how long after each click a key does, and after its click it goes.
    for (click, gap, goes) in [
        (10, 40, [40, 0]),
        (10, 0, [0, 0]),
        (10, 400, [150, 0]),
        // Nothing is queued any more when the key comes, 50 ms after the click went.
        (680, 100, [100, 0]),
    ] {
        let mut h = Harness::new();
        h.game_text("ab");
        for i in 0..20 {
            let code = format!("Digit{}", i % 10);
            h.key(&code, true).unwrap();
            h.key(&code, false).unwrap();
        }
        for at in [click, click + gap + 10] {
            h.at(at);
            h.button(0, true).unwrap();
            h.button(0, false).unwrap();
            h.at(at + gap);
            h.key("KeyW", true).unwrap();
            h.key("KeyW", false).unwrap();
        }
        h.run();
        let w = h.world();
        let ups = w.device_timeline().into_iter().filter(|(_, e)| e == "b0");
        let keys = w.key_downs().into_iter().filter(|(_, _, key)| *key == W);
        let went: Vec<_> = ups.zip(keys).map(|((up, _), (key, ..))| key - up).collect();
        assert_eq!(went, goes, "a click at {click}, a key {gap} behind it");
    }
}

/// A line of two and twenty digits, queued at once and 730 ms long: a click behind them comes more than half a
/// second after the line.
fn behind_a_line() -> Harness {
    let mut h = Harness::new();
    h.game_text("ab");
    for i in 0..20 {
        let code = format!("Digit{}", i % 10);
        h.key(&code, true).unwrap();
        h.key(&code, false).unwrap();
    }
    h.at(10);
    h.button(0, true).unwrap();
    h.button(0, false).unwrap();
    h
}

/// How long after the last button went up `usage` went down.
fn after_the_click(h: &Harness, usage: u8) -> u64 {
    let w = h.world();
    let up = w.device_timeline().into_iter().rfind(|(_, e)| e == "b0");
    let key = w.key_downs().into_iter().rfind(|(_, _, key)| *key == usage);
    key.unwrap().0 - up.unwrap().0
}

/// A line behind such a click has the person's gap as a key does.
#[test]
fn a_line_behind_a_click_long_after_typing_has_the_persons_gap() {
    let mut h = behind_a_line();
    h.at(70);
    h.game_text("c");
    h.run();
    assert_eq!(after_the_click(&h, 0x06), 60);
}

/// A new line begins its own half second: the key that goes behind an older click does not end it.
#[test]
fn a_new_line_gives_the_next_click_its_whole_pause() {
    let mut h = behind_a_line();
    h.game_text("c");
    h.key("KeyE", true).unwrap();
    h.key("KeyE", false).unwrap();
    h.button(0, true).unwrap();
    h.button(0, false).unwrap();
    h.key("KeyW", true).unwrap();
    h.run();
    assert_eq!(after_the_click(&h, W), 150);
}

/// Everything let go forgets the click: what the next session types waits for nothing.
#[test]
fn a_click_long_after_typing_is_forgotten_with_the_queue() {
    let mut h = behind_a_line();
    h.at(200);
    h.key("KeyW", true).unwrap();
    // The click went at 730, and the key would at 880.
    h.at(740);
    h.release_all();
    h.at(760);
    h.game_text("c");
    h.run();
    let w = h.world();
    let clicks = w.device_timeline().into_iter().filter(|(_, e)| e == "b0");
    assert_eq!(clicks.map(|(at, _)| at).collect::<Vec<_>>(), [730]);
    assert_eq!(w.key_downs().last(), Some(&(760, 0, 0x06)));
}

/// A full queue drops what was typed behind a Tab, not the Tab's pause: the next key waits for the field too.
#[test]
fn a_full_queue_dropped_behind_a_tab_leaves_its_pause() {
    let mut h = Harness::new();
    h.game_text("ab");
    h.key("Tab", true).unwrap();
    h.key("Tab", false).unwrap();
    h.game_text("secret");
    while h.rt.typist.queue.len() < MAX_QUEUED_JOBS {
        h.inject(rel()).unwrap();
    }
    h.inject(rel()).unwrap();
    assert!(!h.rt.typist.has_work());
    h.at(20);
    h.key("KeyW", true).unwrap();
    h.run();
    // Tab went at 0, with the whole queue.
    assert_eq!(h.world().key_downs().last(), Some(&(150, 0, W)));
}

/// A held Tab, which the viewer sends again and again, moves on by the one pause of its press.
#[test]
fn a_held_tab_makes_one_pause() {
    let mut h = Harness::new();
    h.game_text("ab");
    h.key("Tab", true).unwrap();
    for n in 1..=20 {
        h.at(n * 33);
        h.key("Tab", true).unwrap();
    }
    h.key("Tab", false).unwrap();
    h.key("KeyW", true).unwrap();
    h.run();
    // The line ends at 100, Tab's pause at 250.
    assert_eq!(h.world().key_downs().last(), Some(&(660, 0, W)));
}

/// The window comes once the click is there: a slow write takes nothing off the wait for it.
#[test]
fn the_wait_for_a_window_counts_from_the_end_of_a_slow_write() {
    let mut h = Harness::new();
    h.game_text("ab");
    h.button(0, true).unwrap();
    h.button(0, false).unwrap();
    h.key("KeyW", true).unwrap();
    h.at(125);
    h.world().write_takes = Duration::from_millis(100);
    h.run();
    assert_eq!(mouse_timeline(&h).last(), Some(&(230, "b0".to_owned())));
    // 150 ms, and its own write.
    assert_eq!(h.world().key_downs().last(), Some(&(480, 0, W)));
}

/// How many keys of its keyboard the viewer typed behind a line may be a password's length.
#[test]
fn the_log_does_not_count_the_keys_behind_a_line() {
    let lines = |keys: usize| {
        let log = logged(|| {
            let mut h = Harness::new();
            h.game_text("ab");
            for _ in 0..keys {
                h.key("KeyW", true).unwrap();
                h.key("KeyW", false).unwrap();
            }
            h.run();
            assert_eq!(h.world().key_downs().len(), 2 + keys);
            let short = lock(&h.rt.typist.follow).totals().short_taps;
            assert_eq!(short, 0, "their holds are the queue's");
        });
        let said = log.lines().filter(|l| l.contains("game text typed"));
        let said: Vec<_> = said.map(str::to_owned).collect();
        assert_eq!(said.len(), 1, "{log}");
        said
    };
    assert_eq!(lines(3), lines(8));
}

/// A slow press and a fast release: the hold counts from the press's write done.
#[test]
fn a_hold_counts_from_the_end_of_a_slow_write() {
    let mut h = Harness::new();
    let takes = |h: &Harness, ms| h.world().write_takes = Duration::from_millis(ms);
    takes(&h, 10);
    h.key("KeyW", true).unwrap();
    takes(&h, 1);
    h.key("KeyW", false).unwrap();
    h.run();
    takes(&h, 10);
    h.button(0, true).unwrap();
    takes(&h, 1);
    h.button(0, false).unwrap();
    h.run();
    assert_eq!(
        h.world().keyboard_reports(),
        [(10, 0, vec![W]), (41, 0, vec![])]
    );
    assert_eq!(mouse_timeline(&h), line(&[(51, "b1"), (82, "b0")]));
}

#[test]
fn a_click_after_a_slow_absolute_move_waits_for_the_cursor() {
    let mut h = Harness::new();
    h.plan_moves(144);
    h.world().write_takes = Duration::from_millis(9);
    h.inject(InputMessage::Move { x: 0.2, y: 0.8 }).unwrap();
    h.world().write_takes = Duration::from_micros(1);
    h.button(0, true).unwrap();
    h.run();
    let shown = h.world().cursor.as_ref().unwrap().sim.delay;
    assert_eq!(
        mouse_timeline(&h),
        line(&[(9, "a"), (9 + fake::ms(shown), "b1")])
    );
}

/// The worker's own loop on the real clock: a long burst lets others in, and a release of everything
/// ends it.
#[test]
fn a_release_of_everything_gets_in_during_a_long_burst() {
    let mut h = Harness::new();
    {
        let mut w = h.world();
        w.real = true;
        w.write_takes = Duration::from_millis(1);
    }
    h.key("KeyW", true).unwrap();
    h.key("KeyW", false).unwrap();
    for _ in 0..300 {
        h.inject(rel()).unwrap();
    }
    let rt = Mutex::new(std::mem::replace(&mut h.rt, Harness::new().rt));
    let wake = std::sync::Condvar::new();
    let (waited, sent) = std::thread::scope(|s| {
        s.spawn(|| super::super::work_queue(&rt, &wake));
        while h.world().mouse_reports().len() < 20 {
            std::thread::sleep(Duration::from_millis(1));
        }
        let asked = Instant::now();
        let mut rt = lock(&rt);
        let waited = asked.elapsed();
        rt.release_all();
        let sent = h.world().log.len();
        (waited, sent)
    });
    // About 10 ms; the whole burst takes over 300.
    assert!(waited < Duration::from_millis(100), "{waited:?}");
    assert_eq!(h.world().log.len(), sent, "nothing plays after it");
    assert!(sent < 200, "{sent}");
    assert!(!lock(&rt).typist.has_work());
}

/// Every write takes a millisecond: what is held and awaited late in a burst counts from then.
#[test]
fn a_tap_late_in_a_burst_is_held_the_minimum_by_the_devices_clock() {
    let mut h = Harness::new();
    h.world().write_takes = Duration::from_millis(1);
    h.key("KeyW", true).unwrap();
    h.key("KeyW", false).unwrap();
    for _ in 0..40 {
        h.inject(rel()).unwrap();
    }
    h.key("KeyQ", true).unwrap();
    h.key("KeyQ", false).unwrap();
    h.run();
    let reports = h.world().keyboard_reports();
    let [.., (down, _, held), (up, ..)] = &reports[..] else {
        panic!("{reports:?}");
    };
    assert_eq!(held, &[Q]);
    assert!(*down > 70, "after the moves: {reports:?}");
    assert!(up - down >= 30, "{reports:?}");
}

#[test]
fn a_click_late_in_a_burst_waits_for_the_cursor() {
    let mut h = Harness::new();
    h.plan_moves(144);
    h.world().write_takes = Duration::from_millis(1);
    h.key("KeyW", true).unwrap();
    h.key("KeyW", false).unwrap();
    for _ in 0..40 {
        h.inject(rel()).unwrap();
    }
    h.inject(InputMessage::Move { x: 0.2, y: 0.8 }).unwrap();
    h.button(0, true).unwrap();
    h.button(0, false).unwrap();
    h.run();
    let shown = h.world().cursor.as_ref().unwrap().sim.delay;
    let timeline = mouse_timeline(&h);
    let at = |what: &str| timeline.iter().find(|e| e.1 == what).unwrap().0;
    assert!(!shown.is_zero());
    assert!(at("b1") - at("a") >= fake::ms(shown), "{timeline:?}");
    assert!(h.world().order_waits.iter().all(|w| !w.1), "none timed out");
}

/// Q is held, W's release and ten moves are due, and each write takes a millisecond: the first step
/// ends after five of them.
fn a_burst_due() -> Harness {
    let mut h = Harness::new();
    h.world().write_takes = Duration::from_millis(1);
    h.key("KeyQ", true).unwrap();
    h.key("KeyW", true).unwrap();
    h.key("KeyW", false).unwrap();
    for _ in 0..10 {
        h.inject(rel()).unwrap();
    }
    let due = h.world().t0 + Duration::from_millis(32);
    h.now = due;
    h.world().now = h.now;
    h
}

/// The write that fails is the slice's last: everything is up before the lock is let go.
#[test]
fn a_write_that_fails_at_a_slices_end_is_cleaned_up_in_it() {
    let mut h = a_burst_due();
    h.world()
        .failures
        .extend([false, false, false, false, true]);
    let next = h.rt.step(h.now);
    let w = h.world();
    assert_eq!(w.mouse_reports().iter().filter(|r| r.2 != 0).count(), 3);
    assert!(w.keyboard_reports().last().unwrap().2.is_empty());
    assert_eq!(next, None, "nothing is left to send");
    drop(w);
    assert!(!h.rt.typist.has_work());
}

#[test]
fn what_comes_between_two_slices_goes_behind_what_is_queued() {
    let mut h = a_burst_due();
    let next = h.rt.step(h.now);
    assert_eq!(next, Some(h.world().now), "more is due now");
    assert_eq!(h.world().mouse_reports().len(), 4);
    h.key("KeyE", true).unwrap();
    h.button(0, true).unwrap();
    assert_eq!(
        h.world().mouse_reports().len(),
        4,
        "neither goes past the queue"
    );
    h.run();
    let timeline = h.world().device_timeline();
    let order: Vec<_> = timeline.iter().map(|e| e.1.as_str()).skip(3).collect();
    let (moves, rest) = order.split_at(10);
    assert!(moves.iter().all(|what| *what == "r"), "{order:?}");
    let e = format!("k00{:?}", [E, Q]);
    assert_eq!(rest, [e.as_str(), "b1"], "{order:?}");
}

/// The rest of a burst does not go into the window that took the front in its middle.
#[test]
fn a_burst_stops_where_another_window_takes_the_front() {
    use super::super::QueueGate;
    const GAME: usize = 0x40666;
    let mut h = Harness::new();
    h.world().foreground = GAME;
    h.rt.confine_to(QueueGate::Game(GAME));
    h.game_text("ab");
    for (n, code) in ["KeyQ", "KeyE", "KeyR"].into_iter().enumerate() {
        h.at(10 + 20 * n as u64);
        h.key(code, true).unwrap();
    }
    h.at(70);
    h.button(0, true).unwrap();
    // Right after Q's press: the line has one report to come.
    h.world().then = Some((2, Box::new(|w| w.foreground = 0x20)));
    h.run();
    let reports = h.world().keyboard_reports();
    assert_eq!(
        reports[4..],
        [(100, 0, vec![Q]), (100, 0, vec![])],
        "{reports:?}"
    );
    assert!(h.world().mouse_reports().iter().all(|r| r.1 == 0));
    assert!(!h.rt.typist.has_work());
}

#[test]
fn a_release_of_everything_between_two_taps_of_a_burst_ends_it() {
    let mut h = Harness::new();
    for (n, code) in ["KeyW", "KeyQ", "KeyA"].into_iter().enumerate() {
        let n = n as u64;
        h.at(n * 9);
        h.key(code, true).unwrap();
        h.at(n * 9 + 2);
        h.key(code, false).unwrap();
        h.at(n * 9 + 5);
        h.inject(rel()).unwrap();
    }
    h.at(45);
    assert_eq!(h.world().keyboard_reports().last(), Some(&(30, 0, vec![Q])));
    h.release_all();
    let sent = h.world().log.len();
    assert_eq!(h.world().keyboard_reports().last(), Some(&(45, 0, vec![])));
    h.run();
    assert_eq!(h.world().log.len(), sent);
}

#[test]
fn nothing_of_a_full_queue_plays_after_a_release_of_everything() {
    let mut h = Harness::new();
    h.game_text(&"ab".repeat(110));
    // The line takes 11 s; what comes behind it, 10 ms apart, fills the queue in 10.2.
    for n in 1..MAX_QUEUED_JOBS as u64 {
        h.at(n * 10);
        match n % 4 {
            1 => h.key("KeyQ", true).unwrap(),
            _ => h.inject(rel()).unwrap(),
        }
    }
    assert_eq!(h.rt.typist.queue.len(), MAX_QUEUED_JOBS);
    h.world().write_takes = Duration::from_millis(1);
    h.at(11_300);
    assert!(h.rt.typist.has_work());
    let moves = h.world().mouse_reports().len();
    assert!(moves > 100, "in the middle of the burst: {moves}");
    h.release_all();
    assert!(h.world().keyboard_reports().last().unwrap().2.is_empty());
    let sent = h.world().log.len();
    h.run();
    assert_eq!(h.world().log.len(), sent);
}

// Caps Lock (review finding 4).

#[test]
fn a_caps_lock_press_the_worker_sent_counts_for_the_next_message() {
    for window_read_it in [false, true] {
        let mut h = Harness::new();
        h.world().caps_follows_key = window_read_it;
        h.game_text("a");
        h.at(1);
        h.key("CapsLock", true).unwrap();
        h.at(2);
        h.key("CapsLock", false).unwrap();
        h.at(3);
        h.game_text("b");
        h.run();
        let downs = h.world().key_downs();
        // 'a' before the press, lowercase; Caps Lock down at 50, up at 80 (its minimum hold);
        // then 'b' with Caps Lock on: lowercase needs Shift.
        assert_eq!(
            downs,
            [(0, 0, A), (50, 0, 0x39), (90, LSHIFT, B)],
            "window read it: {window_read_it}"
        );
    }
}

// The language hotkey (review finding 7).

#[test]
fn the_grave_accent_hotkey_is_never_pressed() {
    let mut h = Harness::new();
    {
        let mut w = h.world();
        w.takes_request = false;
        w.hotkey = LanguageHotkey::Grave;
    }
    h.game_text("д");
    h.run();
    let w = h.world();
    assert!(
        w.keyboard_reports().is_empty(),
        "no grave key, no report at all"
    );
    assert_eq!(w.unicode(), "д");
    assert_eq!(
        w.last_at(is_unicode),
        Some(300),
        "the request's wait, then Unicode"
    );
}

#[test]
fn a_window_where_the_hotkey_changed_nothing_gets_unicode_straight_away() {
    let mut h = Harness::new();
    {
        let mut w = h.world();
        w.takes_request = false;
        w.hotkey_works = false;
    }
    h.game_text("д");
    let t = h.run();
    assert_eq!(t, 670);
    assert_eq!(h.world().last_at(is_unicode), Some(650));
    h.at(800);
    h.game_text("д");
    h.run();
    let w = h.world();
    assert_eq!(w.unicode(), "дд");
    assert_eq!(
        w.last_at(is_unicode),
        Some(800),
        "no request, no hotkey: at once"
    );
    assert_eq!(w.requests().len(), 1);
    assert_eq!(
        w.count(
            |o| matches!(o, Out::Report(r) if fake::keyboard(r) == Some((LALT | LSHIFT, vec![])))
        ),
        1,
        "the hotkey was pressed once, in the first message only"
    );
}

#[test]
fn another_layout_of_the_same_language_is_out_of_the_hotkeys_reach() {
    let mut h = Harness::with(vec![fake::us(), fake::us_intl()], US);
    h.world().takes_request = false;
    h.game_text("£");
    h.run();
    let w = h.world();
    assert_eq!(w.requests(), [(0, US_INTL)]);
    assert!(
        w.keyboard_reports().is_empty(),
        "no Alt+Shift: it switches languages"
    );
    assert_eq!(w.unicode(), "£");
    drop(w);

    // The request itself can reach it.
    let mut h = Harness::with(vec![fake::us(), fake::us_intl()], US);
    h.game_text("£");
    h.run();
    let w = h.world();
    assert_eq!(w.unicode(), "");
    assert_eq!(w.key_downs(), [(30, LCTRL | RALT, 0x20)]);
}

#[test]
fn characters_needing_a_layout_that_failed_to_switch_count_as_switch_failures() {
    let log = logged(|| {
        let mut h = Harness::new();
        {
            let mut w = h.world();
            w.takes_request = false;
            w.hotkey_works = false;
        }
        h.game_text("дд");
        h.run();
    });
    assert!(
        log.contains("switch_failed=2") && log.contains("unproducible=0"),
        "{log}"
    );
}

// The router without game text: as before (review finding 9).

#[test]
fn keys_buttons_moves_and_wheels_route_as_before() {
    let mut h = Harness::new();
    h.key("KeyW", true).unwrap();
    h.at(50);
    h.key("KeyW", false).unwrap();
    h.at(60);
    h.button(0, true).unwrap();
    h.at(100);
    h.button(0, false).unwrap();
    h.at(110);
    h.inject(rel()).unwrap();
    h.at(120);
    h.inject(wheel(true)).unwrap();
    h.at(130);
    h.inject(wheel(false)).unwrap();
    h.inject(InputMessage::Move { x: 0.5, y: 0.5 }).unwrap();
    h.inject(InputMessage::Text {
        text: "hi".into(),
        game: None,
    })
    .unwrap();
    assert!(h
        .inject(InputMessage::Combo {
            name: "ctrl_alt_del".into()
        })
        .is_err());
    h.key("F13", true).unwrap();
    h.key("F13", false).unwrap();
    assert!(!h.rt.typist.has_work(), "nothing ever waited");
    let w = h.world();
    assert_eq!(w.keyboard_reports(), [(0, 0, vec![W]), (50, 0, vec![])]);
    drop(w);
    // The absolute position goes as the absolute report.
    assert_eq!(
        mouse_timeline(&h),
        line(&[
            (60, "b1"),
            (100, "b0"),
            (110, "r"),
            (120, "w+mods00"),
            (130, "a")
        ])
    );
    let w = h.world();
    let sent: Vec<&str> = w
        .log
        .iter()
        .filter_map(|(_, o)| match o {
            Out::SendInput(InputMessage::Wheel { .. }) => Some("w"),
            Out::SendInput(InputMessage::Move { .. }) => Some("m"),
            Out::SendInput(InputMessage::Text { .. }) => Some("text"),
            Out::SendInput(InputMessage::Key { d: 1, .. }) => Some("F13 down"),
            Out::SendInput(InputMessage::Key { d: 0, .. }) => Some("F13 up"),
            _ => None,
        })
        .collect();
    assert_eq!(sent, ["w", "text", "F13 down", "F13 up"]);
}

#[test]
fn the_seventh_key_goes_by_sendinput_and_is_released_there() {
    let mut h = Harness::new();
    for code in ["KeyQ", "KeyW", "KeyE", "KeyR", "KeyT", "KeyY"] {
        h.key(code, true).unwrap();
    }
    h.key("KeyU", true).unwrap();
    h.at(100);
    h.key("KeyU", false).unwrap();
    let w = h.world();
    assert_eq!(w.keyboard_reports().len(), 6, "six keys on HID");
    let by_sendinput =
        w.count(|o| matches!(o, Out::SendInput(InputMessage::Key { code, .. }) if code == "KeyU"));
    assert_eq!(by_sendinput, 2, "the seventh, down and up, by SendInput");
}

#[test]
fn a_blocked_desktop_sends_presses_by_sendinput_and_releases_what_hid_held() {
    let mut h = Harness::new();
    h.key("KeyW", true).unwrap();
    h.world().target = Target::Blocked;
    // The desktop is looked at again once the cached look is 100 ms old.
    h.at(150);
    h.key("KeyA", true).unwrap();
    h.inject(rel()).unwrap();
    h.key("KeyW", false).unwrap();
    let w = h.world();
    assert_eq!(
        w.keyboard_reports(),
        [(0, 0, vec![W]), (150, 0, vec![])],
        "W released on the way into the blocked desktop; nothing pressed there"
    );
    assert_eq!(w.count(|o| matches!(o, Out::SendInputRelease)), 1);
    let sent = w.count(|o| {
        matches!(
            o,
            Out::SendInput(InputMessage::Key { .. } | InputMessage::Rel { .. })
        )
    });
    assert_eq!(sent, 3, "A, the move and W's (stray) release, by SendInput");
}

#[test]
fn a_device_that_stops_taking_writes_leaves_everything_to_sendinput() {
    let mut h = Harness::new();
    h.world().failures.extend([true; 4]);
    h.key("KeyW", true).unwrap_err();
    h.at(10);
    h.key("KeyA", true).unwrap();
    assert!(h.rt.broken);
    h.inject(rel()).unwrap();
    h.button(0, true).unwrap();
    let w = h.world();
    assert_eq!(
        w.count(|o| matches!(o, Out::Refused(_))),
        4,
        "the failed W and the failed cleanup, three times"
    );
    assert_eq!(
        w.count(|o| matches!(o, Out::SendInput(_))),
        3,
        "A, the move and the click by SendInput"
    );
}
