//! «Затемнять монитор» and «Не давать ПК засыпать»: the window's two switches, and the Windows calls
//! of `afklink_core::display_power`, all made on its one thread.

use std::sync::Arc;

use afklink_core::display_power::DisplayPower;
use afklink_core::{AgentControl, Config};
use afklink_protocol::metrics::{PcSettingKey, PcSettingValue};
use tauri::State;

#[tauri::command]
pub(crate) fn set_dark_screen(
    control: State<'_, AgentControl>,
    display: State<'_, Arc<DisplayPower>>,
    enabled: bool,
) -> Result<(), String> {
    set(&control, &display, PcSettingKey::DarkScreen, enabled, |c| {
        &mut c.dark_screen
    })
}

#[tauri::command]
pub(crate) fn set_keep_awake(
    control: State<'_, AgentControl>,
    display: State<'_, Arc<DisplayPower>>,
    enabled: bool,
) -> Result<(), String> {
    set(&control, &display, PcSettingKey::KeepAwake, enabled, |c| {
        &mut c.keep_awake
    })
}

/// Applied at once, then saved to config.json (as `set_auto_update` does).
fn set(
    control: &AgentControl,
    display: &DisplayPower,
    key: PcSettingKey,
    enabled: bool,
    field: impl Fn(&mut Config) -> &mut bool,
) -> Result<(), String> {
    let (from, saved, dark_screen, keep_awake) = {
        let mut c = afklink_core::lock(&control.config);
        let from = std::mem::replace(field(&mut c), enabled);
        (from, c.save(), c.dark_screen, c.keep_awake)
    };
    display.settings(dark_screen, keep_awake);
    let key_name = key.as_str();
    tracing::info!(key_name, from, to = enabled, "changed from Settings");
    if from != enabled {
        afklink_core::agent_events::setting_changed(key, PcSettingValue::Flag(enabled));
    }
    saved.map_err(|e| {
        tracing::warn!(key_name, "not saved to config.json: {e:#}");
        e.to_string()
    })
}

#[cfg(windows)]
pub(crate) fn start(display: &Arc<DisplayPower>) {
    let person = Arc::clone(afklink_core::person_at_pc::process());
    afklink_core::display_power::spawn(Arc::clone(display), person, || {
        Box::new(win::ThisPc::default())
    });
}

#[cfg(not(windows))]
pub(crate) fn start(_display: &Arc<DisplayPower>) {
    tracing::debug!("display power: not on Windows; nothing to keep on");
}

#[cfg(windows)]
mod win {
    use std::any::Any;
    use std::time::Instant;

    use afklink_core::display_power::{Keep, Pc, WATCHER_ANSWERS_WITHIN};
    use afklink_core::secure_desktop;
    use windows::core::{w, Error, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::Power::{
        GetSystemPowerStatus, PowerClearRequest, PowerCreateRequest, PowerRequestDisplayRequired,
        PowerRequestSystemRequired, PowerSetRequest, SetThreadExecutionState, ES_DISPLAY_REQUIRED,
        SYSTEM_POWER_STATUS,
    };
    use windows::Win32::System::SystemServices::POWER_REQUEST_CONTEXT_VERSION;
    use windows::Win32::System::Threading::{
        POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0,
    };
    use windows::Win32::UI::Magnification::{
        MagGetFullscreenColorEffect, MagInitialize, MagSetFullscreenColorEffect, MagUninitialize,
        MAGCOLOREFFECT,
    };

    /// The colour matrix with `rgb` on red, green and blue: 1 is the ordinary screen, 0 a black one
    /// (all zeros is not black on newer Windows).
    const fn matrix(rgb: f32) -> MAGCOLOREFFECT {
        let mut transform = [0.0; 25];
        transform[0] = rgb;
        transform[6] = rgb;
        transform[12] = rgb;
        transform[18] = 1.0;
        transform[24] = 1.0;
        MAGCOLOREFFECT { transform }
    }

    fn done(ok: windows::core::BOOL, what: &str) -> Result<(), String> {
        ok.ok().map_err(|e| format!("{what}: {e}"))
    }

    /// The Magnification runtime, and the black screen once `black`. Lives on the thread that made it.
    struct Black {
        black: bool,
    }

    impl Drop for Black {
        fn drop(&mut self) {
            // SAFETY: plain calls on the initialised runtime, with a live matrix.
            let (shown, ended) = unsafe {
                let shown = !self.black || MagSetFullscreenColorEffect(&matrix(1.0)).as_bool();
                (shown, MagUninitialize().as_bool())
            };
            if !(shown && ended) {
                tracing::warn!(
                    shown,
                    ended,
                    "display power: the colour effect's end failed"
                );
            }
        }
    }

    /// The process's one power request, made at the first hold.
    #[derive(Default)]
    pub(super) struct ThisPc(Option<HANDLE>);

    impl Drop for ThisPc {
        fn drop(&mut self) {
            if let Some(handle) = self.0.take() {
                // SAFETY: our own live handle, closed once.
                if let Err(e) = unsafe { CloseHandle(handle) } {
                    tracing::warn!("display power: the power request was not closed ({e})");
                }
            }
        }
    }

    impl Pc for ThisPc {
        fn ordinary_desktop(&mut self) -> Result<(), &'static str> {
            let now = Instant::now();
            secure_desktop::ordinary(secure_desktop::installed(), now, WATCHER_ANSWERS_WITHIN)
        }

        fn on_battery(&mut self) -> bool {
            let mut status = SYSTEM_POWER_STATUS::default();
            // SAFETY: a live structure for the call to fill.
            match unsafe { GetSystemPowerStatus(&mut status) } {
                // 255: not known, as on a PC without a battery.
                Ok(()) => status.ACLineStatus == 0,
                Err(e) => {
                    tracing::debug!("display power: the power source is not known ({e})");
                    false
                }
            }
        }

        fn hold(&mut self, kind: Keep, on: bool) -> Result<(), String> {
            let handle = match self.0 {
                Some(handle) => handle,
                None => {
                    let reason = w!("AFKLink: remote access to this PC");
                    let context = REASON_CONTEXT {
                        Version: POWER_REQUEST_CONTEXT_VERSION,
                        Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
                        Reason: REASON_CONTEXT_0 {
                            SimpleReasonString: PWSTR(reason.as_ptr().cast_mut()),
                        },
                    };
                    // SAFETY: a filled context, read during the call; its string is static.
                    let made = unsafe { PowerCreateRequest(&context) };
                    *self.0.insert(made.map_err(|e| e.to_string())?)
                }
            };
            let kind = match kind {
                Keep::Display => PowerRequestDisplayRequired,
                Keep::Awake => PowerRequestSystemRequired,
            };
            // SAFETY: the process's own live request.
            let done = unsafe {
                if on {
                    PowerSetRequest(handle, kind)
                } else {
                    PowerClearRequest(handle, kind)
                }
            };
            done.map_err(|e| e.to_string())
        }

        fn wake_display(&mut self) -> Result<(), String> {
            // SAFETY: a plain call; without ES_CONTINUOUS it only resets the display's idle timer.
            match unsafe { SetThreadExecutionState(ES_DISPLAY_REQUIRED) }.0 {
                0 => Err(Error::from_thread().to_string()),
                _ => Ok(()),
            }
        }

        fn darken(&mut self) -> Result<Box<dyn Any>, String> {
            let mut now = MAGCOLOREFFECT::default();
            // SAFETY: the runtime is begun first and ended by `Black`'s drop on every path; the
            // matrices are live for the calls.
            unsafe {
                done(MagInitialize(), "MagInitialize")?;
                let mut screen = Black { black: false };
                done(MagGetFullscreenColorEffect(&mut now), "reading the effect")?;
                let mut cells = now.transform.iter().zip(matrix(1.0).transform);
                if cells.any(|(is, ordinary)| (is - ordinary).abs() > 0.001) {
                    return Err("a colour effect is on already; left as it is".into());
                }
                done(
                    MagSetFullscreenColorEffect(&matrix(0.0)),
                    "setting the effect",
                )?;
                screen.black = true;
                Ok(Box::new(screen))
            }
        }
    }
}
