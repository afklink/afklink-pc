//! Windows' keyboard as the owner's hotkeys see it (`afklink_core::owner_hotkeys`): the modifiers
//! down in the system's state and the virtual key a physical key makes on the current layout.
//!
//! Both are what `RegisterHotKey` goes by. A key reaches Windows by its scan code ([`key_stroke`]),
//! and Windows makes the virtual key from it through the layout of the window in front; so the
//! key's virtual key here comes the same way — the US position's scan code ([`vk_to_scan`]) through
//! that layout — falling back to the US position's virtual key for a key sent by virtual key. Both
//! reads are non-blocking Win32 calls, from any thread.
//!
//! [`key_stroke`]: crate::key_stroke

use afklink_core::owner_hotkeys::KeyboardProbe;

use crate::{code_to_vk, vk_to_scan};

/// The system's keyboard ([`KeyboardProbe`]).
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemKeyboard;

/// The virtual key of `code` given a scan-to-key mapping (`map`: the layout's, `None` when it has
/// none): the scan code's key when the key goes by scan code and the layout maps it, else the US
/// position's virtual key.
fn layout_vk(code: &str, map: impl Fn(u32) -> Option<u16>) -> Option<u16> {
    let (vk, extended) = code_to_vk(code)?;
    let Some(scan) = vk_to_scan(vk) else {
        return Some(vk);
    };
    let scan = u32::from(scan) | if extended { 0xE000 } else { 0 };
    Some(map(scan).unwrap_or(vk))
}

#[cfg(windows)]
impl KeyboardProbe for SystemKeyboard {
    fn modifiers(&self) -> u8 {
        use afklink_core::owner_hotkeys::{MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN};
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            GetAsyncKeyState, VIRTUAL_KEY, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
        };
        // The high bit: down now.
        let down =
            |vk: VIRTUAL_KEY| (unsafe { GetAsyncKeyState(i32::from(vk.0)) } as u16) & 0x8000 != 0;
        let mut m = 0;
        if down(VK_CONTROL) {
            m |= MOD_CONTROL;
        }
        if down(VK_MENU) {
            m |= MOD_ALT;
        }
        if down(VK_SHIFT) {
            m |= MOD_SHIFT;
        }
        if down(VK_LWIN) || down(VK_RWIN) {
            m |= MOD_WIN;
        }
        m
    }

    fn vk(&self, code: &str) -> Option<u16> {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            GetKeyboardLayout, MapVirtualKeyExW, MAPVK_VSC_TO_VK_EX,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            GetForegroundWindow, GetWindowThreadProcessId,
        };
        // SAFETY: no arguments; a null window when nothing is in front.
        let front = unsafe { GetForegroundWindow() };
        // SAFETY: a window handle checked by Win32 (null gives 0), no output pointer.
        let thread = unsafe { GetWindowThreadProcessId(front, None) };
        // SAFETY: a thread id or 0 (this thread's layout).
        let layout = unsafe { GetKeyboardLayout(thread) };
        layout_vk(code, |scan| {
            // SAFETY: plain values; the layout handle Windows gave.
            let vk = unsafe { MapVirtualKeyExW(scan, MAPVK_VSC_TO_VK_EX, Some(layout)) };
            u16::try_from(vk).ok().filter(|vk| *vk != 0)
        })
    }
}

/// Off Windows nothing is down and keys are where the US layout has them: hotkeys exist only there.
#[cfg(not(windows))]
impl KeyboardProbe for SystemKeyboard {
    fn modifiers(&self) -> u8 {
        0
    }

    fn vk(&self, code: &str) -> Option<u16> {
        layout_vk(code, |_| None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_takes_its_virtual_key_from_the_layout_by_its_scan_code() {
        // No layout mapping: the US position's key.
        assert_eq!(layout_vk("F3", |_| None), Some(0x72));
        assert_eq!(layout_vk("KeyQ", |_| None), Some(u16::from(b'Q')));
        // AZERTY: the key at Q's position makes VK_A.
        assert_eq!(
            layout_vk("KeyQ", |scan| (scan == 0x10).then_some(u16::from(b'A'))),
            Some(u16::from(b'A'))
        );
        // The extended flag goes with the scan code: NumpadEnter is E0 1C.
        assert_eq!(
            layout_vk("NumpadEnter", |scan| (scan == 0xE01C).then_some(0x0D)),
            Some(0x0D)
        );
        assert_eq!(layout_vk("NoSuchKey", |_| Some(1)), None);
    }
}
