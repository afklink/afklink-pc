//! The pointer-precision hold's Windows side (`afklink_core::pointer_precision`): the live value
//! through `SPI_SETMOUSE` with `fWinIni = 0` (nothing written to the registry, nothing broadcast),
//! the stored one read from `HKCU\Control Panel\Mouse`, and the marker file. One hold for the
//! process: every session's input and the planner's settings read ask this one.

use std::sync::{Arc, OnceLock};

use afklink_core::pointer_precision::{
    Acceleration, MarkerFile, PointerPrecisionHold, PrecisionSystem,
};
use windows::core::{w, PCWSTR};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};
use windows::Win32::UI::WindowsAndMessaging::{
    SystemParametersInfoW, SPI_SETMOUSE, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
};

/// This PC's pointer settings and a marker file.
pub(crate) struct SystemPrecision(pub(crate) MarkerFile);

/// One `REG_SZ` value of `HKCU\Control Panel\Mouse`, as a number.
fn stored_value(name: PCWSTR) -> Result<i32, String> {
    let mut buffer = [0u16; 32];
    let mut bytes = std::mem::size_of_val(&buffer) as u32;
    // SAFETY: `buffer` and `bytes` describe a live buffer; the names are NUL-terminated literals.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Control Panel\\Mouse"),
            name,
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    };
    if status.is_err() {
        return Err(format!("RegGetValueW: {}", status.0));
    }
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    let text = String::from_utf16_lossy(&buffer[..len]);
    text.trim()
        .parse()
        .map_err(|_| format!("not a number: {text:?}"))
}

impl PrecisionSystem for SystemPrecision {
    fn set_live(&self, value: Acceleration) -> Result<(), String> {
        let mut mouse = value.0;
        // SAFETY: SPI_SETMOUSE reads three ints from `mouse`, live for the call.
        unsafe {
            SystemParametersInfoW(
                SPI_SETMOUSE,
                0,
                Some(mouse.as_mut_ptr().cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
        }
        .map_err(|e| format!("SPI_SETMOUSE: {e}"))
    }

    fn stored(&self) -> Result<Acceleration, String> {
        Ok(Acceleration([
            stored_value(w!("MouseThreshold1"))?,
            stored_value(w!("MouseThreshold2"))?,
            stored_value(w!("MouseSpeed"))?,
        ]))
    }

    fn write_marker(&self) -> Result<(), String> {
        self.0.write()
    }

    fn delete_marker(&self) -> Result<(), String> {
        self.0.delete()
    }

    fn marker_exists(&self) -> Result<bool, String> {
        self.0.exists()
    }
}

/// The process's hold, its marker in the data directory.
pub(crate) fn process_hold() -> &'static Arc<PointerPrecisionHold> {
    static HOLD: OnceLock<Arc<PointerPrecisionHold>> = OnceLock::new();
    HOLD.get_or_init(|| {
        Arc::new(PointerPrecisionHold::new(Box::new(SystemPrecision(
            MarkerFile(None),
        ))))
    })
}
