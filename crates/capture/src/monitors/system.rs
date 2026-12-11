//! The Win32 half of the monitor list: `EnumDisplayMonitors` + `GetMonitorInfoW` +
//! `GetDpiForMonitor` read in a per-monitor-v2 scope, joined by GDI device name with the display
//! configuration (`QueryDisplayConfig`, `DisplayConfigGetDeviceInfo`) for each monitor's device
//! path, friendly name and source rectangle.
//!
//! Every call here blocks on the caller's thread, usually a few ms; the display-configuration calls
//! have no timeout and can block for as long as a display mode change takes. Nothing is cached,
//! no thread is started and no lock is taken. Two process-wide atomics remember what was logged
//! already: the process's DPI awareness (once) and the list's fingerprint (debug lines only when
//! the list changed).

use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use anyhow::{anyhow, Context, Result};
use windows::core::BOOL;
use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig,
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE,
    DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME,
    QDC_ONLY_ACTIVE_PATHS,
};
use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
};
use windows::Win32::UI::HiDpi::{
    AreDpiAwarenessContextsEqual, GetAwarenessFromDpiAwarenessContext, GetDpiForMonitor,
    GetProcessDpiAwareness, GetThreadDpiAwarenessContext, SetThreadDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

use super::{
    assign_ids, assign_numbers, display_number, fingerprint, id_is_stable, order_key,
    scale_percent, IdFrom, Identity, MonitorInfo, Rect, MAX_MONITORS,
};

const MONITORINFOF_PRIMARY: u32 = 1;

/// One listed monitor with the handle a capture starts from. The handle is good only until the
/// next re-arrangement: use it at once, never keep it.
pub(crate) struct Listed {
    pub info: MonitorInfo,
    pub handle: usize,
    /// The GDI device name (`\\.\DISPLAYn`), for logs.
    pub gdi: String,
}

/// One monitor's Win32 facts, read in physical pixels.
#[derive(Clone, Debug)]
pub(crate) struct Facts {
    pub handle: usize,
    pub gdi: String,
    pub rect: Rect,
    pub primary: bool,
    pub scale_percent: u32,
}

/// One active display-configuration path.
#[derive(Clone, Debug)]
struct PathFacts {
    gdi: String,
    device_path: String,
    friendly: String,
    target: u32,
    source_rect: Option<Rect>,
}

/// The fingerprint of the last list logged; 0 before the first.
static LOGGED_LIST: AtomicU64 = AtomicU64::new(0);
/// Whether the process's DPI awareness was logged.
static LOGGED_AWARENESS: AtomicBool = AtomicBool::new(false);

/// The monitors now, ordered, ids keyed by `salt`, at most [`MAX_MONITORS`].
///
/// The list's warnings (display configuration unreadable, a monitor without a device path, a
/// rectangle that disagrees with the display configuration, ids that are not stable, monitors
/// left out) are written once per list layout, with its debug lines, not on every call: callers
/// may list on every request.
pub(crate) fn list(salt: &[u8]) -> Result<Vec<Listed>> {
    debug_assert!(!salt.is_empty(), "monitor ids need a salt");
    note_awareness();
    let mut warnings: Vec<String> = Vec::new();
    if salt.is_empty() {
        warnings.push(
            "monitor ids are derived with an empty salt: they are not keyed to this PC".into(),
        );
    }
    let facts = in_physical_pixels(read_monitors)??;
    let paths = match display_paths() {
        Ok(p) => p,
        Err(e) => {
            warnings.push(format!(
                "display configuration unreadable ({e:#}); monitor ids fall back to device names, \
                 which change when monitors are re-arranged"
            ));
            Vec::new()
        }
    };

    let mut identities = Vec::with_capacity(facts.len());
    let mut names = Vec::with_capacity(facts.len());
    let mut rects = Vec::with_capacity(facts.len());
    for f in &facts {
        let mine: Vec<&PathFacts> = paths
            .iter()
            .filter(|p| p.gdi.eq_ignore_ascii_case(&f.gdi))
            .collect();
        let device_paths: Vec<String> = mine.iter().map(|p| p.device_path.clone()).collect();
        let identity = Identity::of(
            &f.gdi,
            &device_paths,
            mine.iter().map(|p| p.target).min().unwrap_or(0),
        );
        if !identity.from_path {
            warnings.push(format!(
                "monitor {} has no display device path ({} display paths); its id falls back to \
                 the device name and is not stable",
                f.gdi,
                mine.len()
            ));
        } else if identity.text.contains('|') {
            tracing::trace!(gdi = %f.gdi, "monitor is a clone of several displays; its id covers all of them");
        }
        tracing::trace!(gdi = %f.gdi, identity = %identity.text, "monitor identity");
        identities.push(identity);
        names.push(
            mine.iter()
                .map(|p| p.friendly.clone())
                .find(|n| !n.is_empty())
                .unwrap_or_else(|| f.gdi.clone()),
        );
        // The display configuration's source position and size are physical pixels whatever the
        // caller's DPI awareness: they are the check on the per-monitor-v2 read and win over it.
        let source = mine.iter().find_map(|p| p.source_rect);
        rects.push(match source {
            Some(s) if s != f.rect => {
                warnings.push(format!(
                    "monitor {} rectangle {} differs from the display configuration's {}; using \
                     the display configuration's (physical pixels)",
                    f.gdi, f.rect, s
                ));
                s
            }
            Some(s) => s,
            None => {
                tracing::trace!(gdi = %f.gdi, "no display-configuration source for this monitor; its rectangle is the per-monitor-v2 read alone");
                f.rect
            }
        });
    }

    let ids = assign_ids(&identities, salt);
    let mut listed: Vec<Listed> = Vec::with_capacity(facts.len());
    for (n, f) in facts.iter().enumerate() {
        let (id, from) = ids[n].clone();
        match from {
            IdFrom::Identity => {}
            IdFrom::IdentityAndTarget => warnings.push(format!(
                "monitor {} shares its device path with another; the display target id tells them \
                 apart and its id is not stable",
                f.gdi
            )),
            IdFrom::Position => warnings.push(format!(
                "monitor {} shares its device path and target id with another; its id is its list \
                 position and is not stable",
                f.gdi
            )),
        }
        listed.push(Listed {
            info: MonitorInfo {
                id,
                id_stable: id_is_stable(&identities[n], from),
                number: 0,
                rect: rects[n],
                primary: f.primary,
                scale_percent: f.scale_percent,
                name: names[n].clone(),
            },
            handle: f.handle,
            gdi: f.gdi.clone(),
        });
    }
    listed.sort_by_key(|l| order_key(&l.info));
    if listed.len() > MAX_MONITORS {
        warnings.push(format!(
            "{} monitors, more than the list holds; the last {} in list order are left out",
            listed.len(),
            listed.len() - MAX_MONITORS
        ));
        listed.truncate(MAX_MONITORS);
    }
    let display: Vec<Option<u32>> = listed
        .iter()
        .map(|l| {
            let n = display_number(&l.gdi);
            if n.is_none() {
                tracing::trace!(gdi = %l.gdi, id = %l.info.id, "no display number in the device name; the monitor ranks after the numbered ones");
            }
            n
        })
        .collect();
    for (l, number) in listed.iter_mut().zip(assign_numbers(&display)) {
        l.info.number = number;
    }

    log_if_changed(&listed, &warnings);
    Ok(listed)
}

/// The list's debug lines and its warnings, only when the list differs from the last one logged.
fn log_if_changed(listed: &[Listed], warnings: &[String]) {
    let infos: Vec<MonitorInfo> = listed.iter().map(|l| l.info.clone()).collect();
    let print = fingerprint(&infos, warnings).max(1);
    if LOGGED_LIST.swap(print, Ordering::Relaxed) == print {
        tracing::trace!(
            count = infos.len(),
            warnings = warnings.len(),
            "monitor list unchanged"
        );
        return;
    }
    for w in warnings {
        tracing::warn!("{w}");
    }
    tracing::debug!(
        count = infos.len(),
        bounds = %super::bounds(&infos).map(|r| r.to_string()).unwrap_or_else(|| "none".into()),
        "monitor list changed"
    );
    for l in listed {
        let m = &l.info;
        tracing::debug!(
            number = m.number,
            id = %m.id,
            id_stable = m.id_stable,
            gdi = %l.gdi,
            rect = %m.rect,
            scale_percent = m.scale_percent,
            primary = m.primary,
            name = %m.name,
            "monitor"
        );
    }
}

/// The monitor list's handles and facts; called inside [`in_physical_pixels`].
fn read_monitors() -> Result<Vec<Facts>> {
    let mut out = Vec::new();
    for handle in monitor_handles().map_err(|e| anyhow!(e))? {
        match describe(handle) {
            Ok(f) => out.push(f),
            Err(e) => tracing::debug!(
                handle = %format!("{handle:#x}"),
                "monitor left out of the list: {e:#}"
            ),
        }
    }
    Ok(out)
}

/// One monitor's facts from its handle. Call in a per-monitor-v2 scope for physical pixels.
pub(crate) fn describe(handle: usize) -> Result<Facts> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: a live MONITORINFOEXW with its size set; the call takes it as its first member.
    let ok = unsafe { GetMonitorInfoW(hmon(handle), (&raw mut info).cast::<MONITORINFO>()) };
    if !ok.as_bool() {
        return Err(anyhow!(
            "GetMonitorInfoW failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    let gdi = wide_text(&info.szDevice);
    let r = info.monitorInfo.rcMonitor;
    let (mut dx, mut dy) = (0u32, 0u32);
    // SAFETY: two live u32 outputs; a stale handle answers an error.
    let scale = match unsafe { GetDpiForMonitor(hmon(handle), MDT_EFFECTIVE_DPI, &mut dx, &mut dy) }
    {
        Ok(()) => scale_percent(dx),
        Err(e) => {
            tracing::warn!(gdi = %gdi, "GetDpiForMonitor failed ({e}); scale taken as 100 %");
            100
        }
    };
    Ok(Facts {
        handle,
        gdi,
        rect: rect_of(r),
        primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
        scale_percent: scale,
    })
}

/// [`describe`] in physical pixels.
pub(crate) fn describe_physical(handle: usize) -> Result<Facts> {
    in_physical_pixels(|| describe(handle))?
}

/// The virtual desktop's bounding rectangle, read in physical pixels.
pub(crate) fn virtual_screen() -> Result<Rect> {
    in_physical_pixels(|| {
        // SAFETY: plain metric queries.
        unsafe {
            Rect::at(
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                u32::try_from(GetSystemMetrics(SM_CXVIRTUALSCREEN)).unwrap_or(0),
                u32::try_from(GetSystemMetrics(SM_CYVIRTUALSCREEN)).unwrap_or(0),
            )
        }
    })
}

pub(crate) fn hmon(h: usize) -> HMONITOR {
    HMONITOR(h as *mut c_void)
}

fn rect_of(r: RECT) -> Rect {
    Rect {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    }
}

fn wide_text(wide: &[u16]) -> String {
    let len = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
    String::from_utf16_lossy(&wide[..len])
}

unsafe extern "system" fn collect_monitor(h: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
    // SAFETY: `data` is the `Vec<usize>` `monitor_handles` passes, live for the whole enumeration.
    let list = unsafe { &mut *(data.0 as *mut Vec<usize>) };
    list.push(h.0 as usize);
    BOOL::from(true)
}

/// Every monitor's handle, in `EnumDisplayMonitors` order.
pub(crate) fn monitor_handles() -> std::result::Result<Vec<usize>, String> {
    let mut list: Vec<usize> = Vec::new();
    // SAFETY: the callback writes only into `list`, which outlives the call.
    let ok = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(collect_monitor),
            LPARAM(&raw mut list as isize),
        )
    };
    if ok.as_bool() {
        Ok(list)
    } else {
        Err(format!(
            "EnumDisplayMonitors failed: {}",
            std::io::Error::last_os_error()
        ))
    }
}

/// Run `read` with the calling thread per-monitor-v2 DPI aware, so the monitor reads answer
/// physical pixels whatever the process's awareness; the thread's own context is restored after.
/// The process's awareness itself is never changed.
pub(crate) fn in_physical_pixels<T>(read: impl FnOnce() -> T) -> Result<T> {
    let _scope = PhysicalScope::enter()?;
    Ok(read())
}

/// The calling thread made per-monitor-v2 DPI aware until this is dropped; the drop restores the
/// thread's previous context on every exit, unwinding included. A thread already per-monitor-v2
/// aware is left as it is.
struct PhysicalScope {
    /// The context to restore; `None` when the thread needed no change.
    previous: Option<DPI_AWARENESS_CONTEXT>,
}

impl PhysicalScope {
    fn enter() -> Result<Self> {
        let physical = DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2;
        // SAFETY: a query of the calling thread and a comparison with a predefined context.
        let already = unsafe {
            AreDpiAwarenessContextsEqual(GetThreadDpiAwarenessContext(), physical).as_bool()
        };
        if already {
            return Ok(PhysicalScope { previous: None });
        }
        // A failed call returns null; not `is_invalid()`, which also takes -1, the unaware context.
        // SAFETY: changes only this thread; the drop restores the prior context.
        let previous = unsafe { SetThreadDpiAwarenessContext(physical) };
        if previous.0.is_null() {
            return Err(anyhow!(
                "could not enter a per-monitor-v2 DPI scope for the monitor reads"
            ));
        }
        Ok(PhysicalScope {
            previous: Some(previous),
        })
    }
}

impl Drop for PhysicalScope {
    fn drop(&mut self) {
        let Some(previous) = self.previous else {
            return;
        };
        // SAFETY: restores the context `enter` replaced, on the same thread (the guard is not Send:
        // it holds a raw context pointer).
        let restored = unsafe { SetThreadDpiAwarenessContext(previous) };
        if restored.0.is_null() {
            tracing::warn!(
                "could not restore this thread's DPI awareness after the monitor reads ({})",
                std::io::Error::last_os_error()
            );
        }
    }
}

/// Log once per process what DPI awareness it runs with and that monitor reads do not depend on it.
fn note_awareness() {
    if LOGGED_AWARENESS.swap(true, Ordering::Relaxed) {
        return;
    }
    // SAFETY: queries of this process and thread.
    let process = unsafe { GetProcessDpiAwareness(None) };
    // SAFETY: as above.
    let thread = unsafe { GetAwarenessFromDpiAwarenessContext(GetThreadDpiAwarenessContext()) };
    let name = |v: i32| match v {
        0 => "unaware",
        1 => "system aware",
        2 => "per-monitor aware",
        _ => "invalid",
    };
    tracing::debug!(
        process = %process.map(|p| name(p.0).to_owned()).unwrap_or_else(|e| format!("? ({e})")),
        thread = name(thread.0),
        "process DPI awareness; monitor rectangles are read in a per-monitor-v2 thread scope and \
         checked against the display configuration, so they are physical pixels either way"
    );
}

/// The active display-configuration paths: GDI source name, device path, friendly name, target
/// id and source rectangle each.
fn display_paths() -> Result<Vec<PathFacts>> {
    let (paths, modes) = query_config()?;
    let mut out = Vec::with_capacity(paths.len());
    for path in &paths {
        let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                adapterId: path.sourceInfo.adapterId,
                id: path.sourceInfo.id,
            },
            ..Default::default()
        };
        // SAFETY: a live packet with its header's type and size set.
        let status = unsafe { DisplayConfigGetDeviceInfo(&mut source.header) };
        if status != 0 {
            tracing::debug!(
                source = path.sourceInfo.id,
                status,
                "display path skipped: its source name is unreadable"
            );
            continue;
        }
        let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
                size: size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
                adapterId: path.targetInfo.adapterId,
                id: path.targetInfo.id,
            },
            ..Default::default()
        };
        // SAFETY: as above.
        let status = unsafe { DisplayConfigGetDeviceInfo(&mut target.header) };
        let (device_path, friendly) = if status == 0 {
            (
                wide_text(&target.monitorDevicePath),
                wide_text(&target.monitorFriendlyDeviceName),
            )
        } else {
            tracing::debug!(
                target = path.targetInfo.id,
                status,
                "display target name unreadable"
            );
            (String::new(), String::new())
        };
        let source_rect = modes
            .iter()
            .find(|m| {
                m.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE
                    && m.id == path.sourceInfo.id
                    && m.adapterId == path.sourceInfo.adapterId
            })
            .map(|m| {
                // SAFETY: `infoType` says the union holds a source mode.
                let s = unsafe { m.Anonymous.sourceMode };
                Rect::at(s.position.x, s.position.y, s.width, s.height)
            });
        out.push(PathFacts {
            gdi: wide_text(&source.viewGdiDeviceName),
            device_path,
            friendly,
            target: path.targetInfo.id,
            source_rect,
        });
    }
    Ok(out)
}

/// `QueryDisplayConfig` of the active paths, retried when the configuration grew between the size
/// query and the read.
fn query_config() -> Result<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>)> {
    const ATTEMPTS: usize = 3;
    for attempt in 1..=ATTEMPTS {
        let (mut np, mut nm) = (0u32, 0u32);
        // SAFETY: two live u32 outputs.
        unsafe { GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm) }
            .ok()
            .context("GetDisplayConfigBufferSizes")?;
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
        // SAFETY: arrays of the counts passed, live for the call.
        let status = unsafe {
            QueryDisplayConfig(
                QDC_ONLY_ACTIVE_PATHS,
                &mut np,
                paths.as_mut_ptr(),
                &mut nm,
                modes.as_mut_ptr(),
                None,
            )
        };
        if status == ERROR_INSUFFICIENT_BUFFER {
            tracing::debug!(
                attempt,
                "display configuration changed during the read; reading again"
            );
            continue;
        }
        status.ok().context("QueryDisplayConfig")?;
        paths.truncate(np as usize);
        modes.truncate(nm as usize);
        return Ok((paths, modes));
    }
    Err(anyhow!(
        "display configuration kept changing during {ATTEMPTS} reads"
    ))
}

#[cfg(test)]
mod tests;
