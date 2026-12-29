//! The owner's hotkeys against a viewer's keys, over a Windows whose keyboard state shows the driver's
//! reports [`LAG`] late while `SendInput` is through at once.

use afklink_core::owner_hotkeys::{HotkeyAction, HotkeyGuard, KeyboardProbe, MOD_ALT, MOD_CONTROL};

use super::fake::{self, keyboard, Harness, Out, World};
use super::*;

const LAG: Duration = Duration::from_millis(2);
const CTRL_ALT: u8 = MOD_CONTROL | MOD_ALT;
const SIX: [&str; 6] = ["KeyQ", "KeyW", "KeyE", "KeyA", "KeyS", "KeyD"];

/// Windows' own keyboard state: the world's reports, and what the person at the PC holds.
struct System(Arc<Mutex<World>>, Arc<Mutex<u8>>);

impl KeyboardProbe for System {
    fn modifiers(&self) -> u8 {
        let w = lock(&self.0);
        *lock(&self.1) | shown(&w, w.now.duration_since(w.t0))
    }
    fn vk(&self, code: &str) -> Option<u16> {
        crate::code_to_vk(code).map(|(vk, _)| vk)
    }
}

/// The modifiers of the driver's reports written by `at`, in order: when, and which.
fn reported(w: &World, at: Duration) -> impl DoubleEndedIterator<Item = (Duration, u8)> + '_ {
    let written = w.log.iter().filter(move |(sent, _)| *sent <= at);
    written.filter_map(|(sent, out)| match out {
        Out::Report(r) => keyboard(r).map(|(mods, _)| (*sent, hotkey_mods(mods))),
        _ => None,
    })
}

/// The modifiers of the driver's reports Windows shows at `at`.
fn shown(w: &World, at: Duration) -> u8 {
    let last = reported(w, at).rfind(|(sent, _)| *sent + LAG <= at);
    last.map_or(0, |(_, mods)| mods)
}

/// The worst a key by `SendInput` can meet at `at`: any report on its way may be in before it.
fn met(w: &World, at: Duration) -> u8 {
    let mut on_its_way = reported(w, at).filter(|(sent, _)| *sent + LAG > at);
    let worst = on_its_way.find(|(_, mods)| mods & CTRL_ALT == CTRL_ALT);
    worst.map_or_else(|| shown(w, at), |(_, mods)| mods)
}

/// The keys that went down, by code: when, by which path, and with which modifiers Windows takes
/// them: a report's own, or the worst `SendInput` can meet.
fn downs(h: &Harness, codes: &[&str]) -> Vec<(u64, &'static str, u8)> {
    let w = h.world();
    let usages: Vec<_> = codes.iter().map(|code| key(code)).collect();
    let mut before = Vec::new();
    let mut downs = Vec::new();
    for (at, out) in &w.log {
        match out {
            Out::Report(r) => {
                let Some((mods, keys)) = keyboard(r) else {
                    continue;
                };
                let new = |k: &&u8| !before.contains(*k) && usages.contains(&Some(Key::Usage(**k)));
                for _ in keys.iter().filter(new) {
                    downs.push((fake::ms(*at), "driver", hotkey_mods(mods)));
                }
                before = keys;
            }
            Out::SendInput(InputMessage::Key { d: 1, code, .. })
                if codes.contains(&code.as_str()) =>
            {
                downs.push((fake::ms(*at), "sendinput", met(&w, *at)));
            }
            _ => {}
        }
    }
    downs
}

fn never_fired(h: &Harness, codes: &[&str]) {
    let downs = downs(h, codes);
    assert!(
        downs.iter().all(|(_, _, mods)| mods & CTRL_ALT != CTRL_ALT),
        "the owner's hotkey was pressed: {downs:?}"
    );
}

/// Backspace, P and F13 with Ctrl+Alt are the owner's; what the person holds is the test's to set.
fn guarded(mut h: Harness) -> (Harness, Arc<Mutex<u8>>) {
    let person = Arc::new(Mutex::new(0));
    let system = System(h.shared.clone(), person.clone());
    let guard = HotkeyGuard::new(Box::new(system));
    guard.set(vec![
        (HotkeyAction::EndSession, CTRL_ALT, 0x08),
        (HotkeyAction::Pause, CTRL_ALT, u16::from(b'P')),
        (HotkeyAction::Pause, CTRL_ALT, 0x7C),
    ]);
    h.rt.typist.hotkeys = Some(Arc::new(guard));
    (h, person)
}

fn press(h: &mut Harness, codes: &[&str]) {
    for code in codes {
        h.key(code, true).unwrap();
    }
}

fn let_up(h: &mut Harness, codes: &[&str]) {
    for code in codes {
        h.key(code, false).unwrap();
    }
}

/// Negative: six keys held, then Ctrl, Alt, their releases and the owner's key in one burst. It would go
/// by `SendInput` (the seventh key; F13, which the driver has not), which overtakes the releases: it is
/// held back, and holds nothing. Once Windows is surely done with them, it goes.
#[test]
fn a_key_by_sendinput_does_not_overtake_the_modifiers_before_it() {
    for (held, code) in [(&SIX[..], "KeyP"), (&SIX, "Backspace"), (&[], "F13")] {
        let (mut h, _) = guarded(Harness::new());
        press(&mut h, held);
        h.at(100);
        press(&mut h, &["ControlLeft", "AltLeft"]);
        let_up(&mut h, &["ControlLeft", "AltLeft"]);
        // Ctrl and Alt are held to the minimum: up at 130.
        for at in [100, 600, 1_129] {
            h.at(at);
            press(&mut h, &[code]);
            let_up(&mut h, &[code]);
        }
        h.at(1_130);
        press(&mut h, &[code]);
        let_up(&mut h, &[code]);
        h.run();
        assert_eq!(downs(&h, &[code]), [(1_130, "sendinput", 0)], "{code}");
        assert!(!h.world().sendinput_down.contains(code));
    }
}

/// One modifier just let up, or two of another combination, are nothing to a seventh P.
#[test]
fn a_seventh_key_goes_at_once_after_other_modifiers() {
    for mods in [&["ControlLeft"][..], &["AltLeft", "ShiftLeft"]] {
        let (mut h, _) = guarded(Harness::new());
        press(&mut h, &SIX);
        press(&mut h, mods);
        h.at(100);
        let_up(&mut h, mods);
        press(&mut h, &["KeyP"]);
        let downs = downs(&h, &["KeyP"]);
        assert_eq!((downs.len(), downs[0].0), (1, 100), "{mods:?}: {downs:?}");
    }
}

/// A Windows that takes the driver's keys one after another, so long each: a slow keyboard hook. When
/// each is taken, when it is through, and the modifiers with it.
fn one_by_one(w: &World, each: Duration) -> Vec<(Duration, Duration, u8)> {
    let (mut before, mut free, mut taken) = ((0, Vec::new()), Duration::ZERO, Vec::new());
    for (sent, out) in &w.log {
        let Out::Report(r) = out else { continue };
        let Some((mods, keys)) = keyboard(r) else {
            continue;
        };
        let mut take = |mods| {
            let start = free.max(*sent);
            free = start + each;
            taken.push((start, free, hotkey_mods(mods)));
        };
        let mut now = before.0;
        for bit in (0..8).map(|bit| 1u8 << bit) {
            if now & !mods & bit != 0 {
                now &= !bit;
                take(now);
            }
        }
        for bit in (0..8).map(|bit| 1u8 << bit) {
            if mods & !now & bit != 0 {
                now |= bit;
                take(now);
            }
        }
        let changed = |a: &[u8], b: &[u8]| a.iter().filter(|key| !b.contains(key)).count();
        for _ in 0..changed(&keys, &before.1) + changed(&before.1, &keys) {
            take(now);
        }
        before = (mods, keys);
    }
    taken
}

struct Slow(Arc<Mutex<World>>, Duration);

impl KeyboardProbe for Slow {
    fn modifiers(&self) -> u8 {
        let w = lock(&self.0);
        let now = w.now.duration_since(w.t0);
        let taken = one_by_one(&w, self.1);
        let last = taken.iter().rfind(|(_, through, _)| *through <= now);
        last.map_or(0, |(.., mods)| *mods)
    }
    fn vk(&self, code: &str) -> Option<u16> {
        crate::code_to_vk(code).map(|(vk, _)| vk)
    }
}

/// Negative: Windows is slow with the driver's keys, and a modified client makes them queue: the burst
/// above, and releases of everything, which nothing holds to the minimum. P by `SendInput` goes in right
/// behind the key Windows is at; never one with Ctrl+Alt.
#[test]
fn a_slow_windows_does_not_let_a_key_overtake_the_modifiers() {
    for each in [300, 1_000, 2_000, 10_000, 20_000, 36_000].map(Duration::from_micros) {
        for releases in [0, 1, 5, 20] {
            for wait in [0, 9, 40, 200] {
                let mut h = Harness::new();
                let guard = HotkeyGuard::new(Box::new(Slow(h.shared.clone(), each)));
                guard.set(vec![(HotkeyAction::Pause, CTRL_ALT, u16::from(b'P'))]);
                h.rt.typist.hotkeys = Some(Arc::new(guard));
                if releases == 0 {
                    press(&mut h, &SIX);
                    h.at(1_000);
                    press(&mut h, &["ControlLeft", "AltLeft"]);
                    let_up(&mut h, &["ControlLeft", "AltLeft"]);
                }
                for _ in 0..releases {
                    press(&mut h, &["ControlLeft", "AltLeft"]);
                    h.release_all();
                }
                if releases > 0 {
                    press(&mut h, &SIX);
                }
                let at = {
                    let w = h.world();
                    fake::ms(h.now - w.t0) + wait
                };
                h.at(at);
                press(&mut h, &["KeyP"]);
                h.run();
                let w = h.world();
                let taken = one_by_one(&w, each);
                for (at, out) in &w.log {
                    let Out::SendInput(InputMessage::Key { d: 1, .. }) = out else {
                        continue;
                    };
                    let under_way = taken.iter().rfind(|(start, ..)| start <= at);
                    let mods = under_way.map_or(0, |(.., mods)| *mods);
                    assert_ne!(
                        mods & CTRL_ALT,
                        CTRL_ALT,
                        "{each:?} a key, {releases} releases, {wait} ms"
                    );
                }
            }
        }
    }
}

/// A device that dies with Ctrl+Alt down: what its last reports left is Windows' to say, and once that
/// is nothing, the hotkeys' own keys go again; while Windows still has Ctrl+Alt, they do not.
#[test]
fn a_dead_devices_modifiers_do_not_hold_the_keys_back_for_good() {
    let (mut h, person) = guarded(Harness::new());
    press(&mut h, &["ControlLeft", "AltLeft"]);
    h.at(100);
    h.world().failures = std::iter::repeat_n(true, 100).collect();
    let _ = h.key("KeyQ", true);
    // Windows keeps what the device had down, till it lets go.
    h.at(200);
    press(&mut h, &["Backspace"]);
    assert!(h.rt.broken);
    assert_eq!(h.rt.state.modifiers.down, 0x05, "in doubt");
    h.at(2_000);
    press(&mut h, &["Backspace"]);
    assert_eq!(downs(&h, &["Backspace"]), [], "down for Windows");
    let nothing = Out::Report(super::keyboard(0, &BTreeSet::new()));
    h.world().log.push((Duration::from_secs(2), nothing));
    h.at(2_100);
    press(&mut h, &["Backspace"]);
    assert_eq!(downs(&h, &["Backspace"]), [(2_100, "sendinput", 0)]);
    let_up(&mut h, &["Backspace"]);
    *lock(&person) = CTRL_ALT;
    press(&mut h, &["Backspace"]);
    assert_eq!(downs(&h, &["Backspace"]).len(), 1, "the person's own");
}

/// Num Lock is the owner's hotkey: ours is not pressed before a digit, nor booked as pressed.
#[test]
fn a_lock_held_back_is_not_booked() {
    for (mods, pressed) in [(CTRL_ALT, false), (0, true)] {
        let (mut h, person) = guarded(Harness::new());
        let guard = h.rt.typist.hotkeys.clone().unwrap();
        guard.set(vec![(HotkeyAction::Pause, CTRL_ALT, 0x90)]);
        h.world().num = false;
        let (follow, now) = (Arc::clone(&h.rt.typist.follow), h.now);
        lock(&follow).end(h.rt.host.keyboard(), now);
        lock(&follow).begin(h.rt.host.keyboard(), now);
        *lock(&person) = mods;
        h.inject(InputMessage::Key {
            d: 1,
            code: "Numpad1".into(),
            key: Some("1".into()),
            mods: None,
            src: None,
        })
        .unwrap();
        h.run();
        assert_eq!(h.world().num, pressed);
        let booked = lock(&follow).locks_to_put_back(h.rt.host.keyboard(), now);
        assert_eq!(!booked.is_empty(), pressed);
    }
}

/// Negative: the driver's keys stay in order: a P that goes by it right behind a release of everything
/// lands, with nothing down.
#[test]
fn a_key_by_the_driver_right_behind_a_release_of_everything_lands() {
    let (mut h, _) = guarded(Harness::new());
    for round in 1..=3 {
        press(&mut h, &["ControlLeft", "AltLeft"]);
        h.release_all();
        press(&mut h, &["KeyP"]);
        h.at(round * 100);
        never_fired(&h, &["KeyP"]);
        assert_eq!(downs(&h, &["KeyP"]).len(), round as usize);
        h.release_all();
    }
}

/// Negative: and in a queue sent at once, where nothing may wait: the owner's key is dropped.
#[test]
fn a_key_in_a_queue_sent_at_once_does_not_press_the_hotkey() {
    let (mut h, _) = guarded(Harness::new());
    // Its release waits, and all behind it.
    press(&mut h, &["KeyZ"]);
    let_up(&mut h, &["KeyZ"]);
    press(&mut h, &["ControlLeft", "AltLeft"]);
    let_up(&mut h, &["ControlLeft", "AltLeft"]);
    press(&mut h, &SIX);
    press(&mut h, &["KeyP"]);
    let_up(&mut h, &["KeyP"]);
    while h.rt.typist.queue.len() < MAX_QUEUED_JOBS {
        let_up(&mut h, &["KeyZ"]);
    }
    let_up(&mut h, &["KeyZ"]);
    h.run();
    assert_eq!(downs(&h, &["KeyP"]), []);
    assert_eq!(downs(&h, &["KeyD"]).len(), 1, "the rest goes");
}

/// The agent's own AltGr under a typed character is not the viewer's: his Backspace and P that come
/// meanwhile wait behind the text and land.
#[test]
fn a_key_that_meets_the_typings_altgr_is_not_lost() {
    let (mut h, _) = guarded(Harness::with(vec![fake::de()], fake::de().hkl));
    h.game_text("@");
    h.at(20);
    assert_eq!(h.world().keyboard_reports().last().unwrap().1, 0x41);
    for code in ["Backspace", "KeyP"] {
        press(&mut h, &[code]);
        let_up(&mut h, &[code]);
    }
    h.run();
    let downs = downs(&h, &["Backspace", "KeyP"]);
    assert_eq!(downs.len(), 2, "{downs:?}");
    assert!(downs
        .iter()
        .all(|(at, by, mods)| *at >= 60 && *by == "driver" && *mods == 0));
}

/// Negative: Ctrl+Alt goes down at the PC while P waits behind a text: it is judged as it goes, not
/// sent, and holds nothing; the keys after it go.
#[test]
fn a_key_that_waited_is_judged_when_it_goes() {
    let (mut h, person) = guarded(Harness::new());
    h.game_text("hello");
    press(&mut h, &["KeyP"]);
    h.at(60);
    *lock(&person) = CTRL_ALT;
    let_up(&mut h, &["KeyP"]);
    press(&mut h, &["KeyW"]);
    h.run();
    assert_eq!(downs(&h, &["KeyP"]), []);
    assert_eq!(downs(&h, &["KeyW"]).len(), 1);
    assert!(!h.rt.state.holds_key(key("KeyP").unwrap()));
    // Alone again, it goes.
    *lock(&person) = 0;
    press(&mut h, &["KeyP"]);
    h.run();
    assert_eq!(downs(&h, &["KeyP"]).len(), 1);
}

/// Negative: the viewer's own Ctrl+Alt, not in Windows' state yet, by any side and order; and one of
/// them by the other path.
#[test]
fn the_viewers_own_modifiers_make_the_combination() {
    for mods in [
        &["ControlLeft", "AltLeft"][..],
        &["AltLeft", "ControlRight"],
        &["AltRight"],
        &["ShiftLeft", "AltRight"],
    ] {
        let (mut h, _) = guarded(Harness::new());
        press(&mut h, mods);
        press(&mut h, &["KeyP", "Backspace", "KeyP"]);
        h.run();
        assert_eq!(downs(&h, &["KeyP", "Backspace"]), [], "{mods:?}");
    }
    let (mut h, _) = guarded(Harness::new());
    h.world().sendinput_mods = 0x04;
    press(&mut h, &["ControlLeft", "KeyP"]);
    h.run();
    assert_eq!(downs(&h, &["KeyP"]), []);
}

/// The viewer's own Ctrl+Alt+F1 and a P right behind it: a chat, not the hotkey. It lands.
#[test]
fn a_key_right_after_another_combination_lands() {
    let (mut h, _) = guarded(Harness::new());
    press(&mut h, &["ControlLeft", "AltLeft", "F1"]);
    h.at(50);
    let_up(&mut h, &["F1", "AltLeft", "ControlLeft"]);
    press(&mut h, &["KeyP"]);
    h.run();
    assert_eq!(downs(&h, &["KeyP"]), [(58, "driver", 0)]);
}

/// Ordinary play and typing go at the very times they go with no hotkeys at all: keys no combination
/// uses beside Ctrl and Alt, and the hotkeys' own keys with nothing or another modifier.
#[test]
fn ordinary_play_is_as_without_hotkeys() {
    let play = |mut h: Harness| {
        for (at, code, down) in [
            (0, "KeyW", true),
            (3, "ShiftLeft", true),
            (4, "ShiftLeft", false),
            (4, "KeyP", true),
            (9, "KeyP", false),
            (50, "ControlLeft", true),
            (51, "Digit1", true),
            (52, "ControlLeft", false),
            (52, "Digit2", true),
            (90, "Digit1", false),
            (90, "Digit2", false),
            (100, "ControlLeft", true),
            (100, "AltLeft", true),
            (101, "F1", true),
            (150, "F1", false),
            (150, "AltLeft", false),
            (150, "ControlLeft", false),
            (150, "KeyE", true),
            (200, "Backspace", true),
            (230, "Backspace", true),
            (260, "Backspace", false),
        ] {
            h.at(at);
            h.key(code, down).unwrap();
        }
        h.run();
        let timeline = h.world().device_timeline();
        timeline
    };
    assert_eq!(play(guarded(Harness::new()).0), play(Harness::new()));
}

/// A refused report may have reached the device: its modifiers count as down until a report the device
/// takes lets them up, and then as let up a moment ago.
#[test]
fn a_refused_report_leaves_its_modifiers_in_doubt() {
    let t0 = Instant::now();
    let mut mods = DeviceModifiers::default();
    mods.reported(0x05, false, t0);
    assert_eq!((mods.down, mods.let_up(HID_SETTLES, t0).0), (0x05, 0));
    let later = t0 + Duration::from_secs(1);
    mods.reported(0x04, true, later);
    mods.reported(0, true, later + LAG);
    assert_eq!(mods.down, 0);
    assert_eq!(mods.let_up(HID_SETTLES, later + LAG), (0x05, HID_SETTLES));
    assert_eq!(mods.let_up(HID_SETTLES, later + HID_SETTLES).0, 0x04);
    let settled = later + LAG + HID_SETTLES;
    assert_eq!(mods.let_up(HID_SETTLES, settled), (0, Duration::ZERO));
    assert_eq!(mods.let_up(HID_OVERTAKEN, settled).0, 0x05);
}

/// The one place the app hands the guard over to: the path both the driver's and the other take it from.
#[cfg(windows)]
#[test]
fn the_backend_keeps_the_hotkeys_where_both_paths_find_them() {
    let backend = SessionInputBackend::new();
    let guard = Arc::new(HotkeyGuard::new(Box::new(crate::SystemKeyboard)));
    backend.keep_hotkeys(Arc::clone(&guard));
    let kept = backend.fallback.hotkeys().expect("kept");
    assert!(Arc::ptr_eq(&kept, &guard));
}
