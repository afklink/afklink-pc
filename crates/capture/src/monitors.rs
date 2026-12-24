//! The monitors of this PC: the list with a stable identity for each, and the choice of the monitor
//! a capture starts on.
//!
//! ## Identity
//!
//! A monitor's [`MonitorId`] is a keyed hash of its display device path, the one the display
//! configuration reports for the monitor (`DISPLAYCONFIG_TARGET_DEVICE_NAME::monitorDevicePath`).
//! That path names the monitor's device instance on its adapter's output, so it survives
//! re-arrangement, a change of the primary, a reboot and the handle changes that come with each
//! (an `HMONITOR` and a `\\.\DISPLAYn` name do not). Two identical monitors still differ: the
//! instance part of the path carries the output (`UID…`). The key is a salt the caller supplies,
//! so the same monitor has unrelated ids on two PCs and an id carries no part of the path. The
//! raw path stays in this module and its debug lines.
//!
//! ## Geometry
//!
//! Rectangles are physical pixels on the virtual desktop, origin at the primary monitor's top-left
//! (Windows' own desktop coordinates). They are read whatever the process's DPI awareness: the
//! monitor reads run inside a per-monitor-v2 scope on the calling thread (restored after), and each
//! rectangle is checked against the display configuration's source position and size, which are
//! physical by definition.
//!
//! The platform-free half (ids, numbers, order, the capture's choice) lives here and is unit-tested
//! on every platform; the Win32 reads are in `monitors/system.rs`.

use std::collections::hash_map::DefaultHasher;
use std::fmt;
use std::hash::{Hash, Hasher};

use sha2::{Digest, Sha256};

#[cfg(windows)]
pub(crate) mod system;

/// The most monitors a list holds (the viewer protocol's list limit); more are logged and dropped.
pub const MAX_MONITORS: usize = 32;

/// A salt for tests and hand-run checks only. Production callers pass a per-PC secret-derived
/// value, so ids are not comparable between PCs.
pub const TEST_ONLY_SALT: &[u8] = b"afklink-monitor-id-test-only-salt";

/// An opaque, stable identifier of one monitor on this PC: 32 characters of `[0-9a-f]`.
/// Parsed ids from elsewhere may use `[A-Za-z0-9_-]`, 1 to [`MonitorId::MAX_LEN`] characters.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MonitorId(String);

/// Bytes of the SHA-256 digest an id keeps (128 bits, 32 hex characters).
const ID_BYTES: usize = 16;

impl MonitorId {
    /// The longest id [`MonitorId::parse`] accepts.
    pub const MAX_LEN: usize = 64;

    /// An id from its text, if it has the id alphabet and length; `None` otherwise.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let ok = (1..=Self::MAX_LEN).contains(&text.len())
            && text
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        ok.then(|| MonitorId(text.to_owned()))
    }

    /// The id's text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The id of a monitor whose identity text is `identity`, keyed by `salt`.
    ///
    /// SHA-256 over `len(salt) as u64 LE || salt || 0x00 || identity`: the length prefix keeps one
    /// salt from ever reading as the start of another's input. The identity is compared without
    /// regard to ASCII case (device instance paths are case-insensitive).
    #[must_use]
    pub fn derive(identity: &str, salt: &[u8]) -> Self {
        let mut hash = Sha256::new();
        hash.update((salt.len() as u64).to_le_bytes());
        hash.update(salt);
        hash.update([0u8]);
        hash.update(identity.to_ascii_lowercase().as_bytes());
        let digest = hash.finalize();
        let mut text = String::with_capacity(ID_BYTES * 2);
        for byte in &digest[..ID_BYTES] {
            text.push(char::from(HEX[usize::from(byte >> 4)]));
            text.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
        MonitorId(text)
    }
}

const HEX: &[u8; 16] = b"0123456789abcdef";

impl fmt::Display for MonitorId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for MonitorId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "MonitorId({})", self.0)
    }
}

/// A rectangle in physical pixels on the virtual desktop; right and bottom exclusive.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    /// The rectangle at `(x, y)` of `width` by `height`.
    #[must_use]
    pub fn at(x: i32, y: i32, width: u32, height: u32) -> Self {
        Rect {
            left: x,
            top: y,
            right: x.saturating_add(i32::try_from(width).unwrap_or(i32::MAX)),
            bottom: y.saturating_add(i32::try_from(height).unwrap_or(i32::MAX)),
        }
    }

    #[must_use]
    pub fn width(&self) -> u32 {
        u32::try_from(i64::from(self.right) - i64::from(self.left)).unwrap_or(0)
    }

    #[must_use]
    pub fn height(&self) -> u32 {
        u32::try_from(i64::from(self.bottom) - i64::from(self.top)).unwrap_or(0)
    }

    /// The smallest rectangle holding both.
    #[must_use]
    pub fn union(self, other: Rect) -> Rect {
        Rect {
            left: self.left.min(other.left),
            top: self.top.min(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }
}

impl fmt::Display for Rect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}x{} at ({},{})",
            self.width(),
            self.height(),
            self.left,
            self.top
        )
    }
}

/// One monitor as [`enumerate`] lists it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MonitorInfo {
    pub id: MonitorId,
    /// Whether `id` names this monitor again after a re-arrangement, a reboot or a driver update:
    /// true when it comes from the monitor's display device path alone. False for an id that falls
    /// back to the GDI device name (no device path readable) or that had to be told apart from
    /// another monitor sharing its path; such a monitor can be captured now but must not be offered
    /// as a choice to remember.
    pub id_stable: bool,
    /// 1-based and unique within one list, never above its length: the monitor's rank by its
    /// Windows display number (`\\.\DISPLAYn`) among the monitors listed, which is what Windows
    /// shows in the common case (`DISPLAY1` and `DISPLAY6` are 1 and 2). Monitors whose number
    /// cannot be read come after the others, in list order.
    pub number: u32,
    /// Physical pixels on the virtual desktop, origin at the primary monitor's top-left.
    pub rect: Rect,
    pub primary: bool,
    /// The effective scale Windows applies on this monitor, percent (100, 125, 150 …).
    pub scale_percent: u32,
    /// The monitor's friendly name, for logs only (two identical monitors share it).
    pub name: String,
}

/// Which monitor a capture starts on.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum CaptureTarget {
    /// The primary monitor, as every capture did before monitors could be chosen.
    #[default]
    Primary,
    /// The monitor with this id; the primary when it is not connected (see [`CapturedMonitor`]).
    Monitor(MonitorId),
}

/// What a running capture captures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapturedMonitor {
    /// What the capture was asked for.
    pub requested: CaptureTarget,
    /// The monitor it captures; `None` when the list could not be read and the primary was taken
    /// by its handle alone.
    pub monitor: Option<MonitorInfo>,
    /// True when a chosen monitor was not connected at the start and the primary was captured
    /// instead. The caller tells the viewer.
    pub fell_back: bool,
}

/// The monitors now, ordered left to right, then top to bottom; ids keyed by `salt` (a per-PC
/// value; an empty salt leaves the ids unkeyed and is refused in debug builds).
///
/// Blocking Win32 and display-configuration reads: usually a few ms, but the display-configuration
/// calls have no timeout and can block for as long as a display mode change takes. Not for an async
/// worker, and never while holding a lock another thread waits on (enumerate first, then lock).
///
/// # Errors
/// The monitor list cannot be read, or this is not Windows.
pub fn enumerate(salt: &[u8]) -> anyhow::Result<Vec<MonitorInfo>> {
    #[cfg(windows)]
    {
        Ok(system::list(salt)?.into_iter().map(|m| m.info).collect())
    }
    #[cfg(not(windows))]
    {
        let _ = salt;
        Err(anyhow::anyhow!(
            "monitor enumeration is only available on Windows"
        ))
    }
}

/// The monitor with `id` now, read afresh (handles change after every re-arrangement, so nothing
/// is cached between calls); `Ok(None)` when it is not connected.
///
/// # Errors
/// As [`enumerate`].
pub fn find(id: &MonitorId, salt: &[u8]) -> anyhow::Result<Option<MonitorInfo>> {
    Ok(enumerate(salt)?.into_iter().find(|m| &m.id == id))
}

/// The virtual desktop: the bounding rectangle of every monitor, in physical pixels.
///
/// # Errors
/// As [`enumerate`].
pub fn virtual_screen() -> anyhow::Result<Rect> {
    #[cfg(windows)]
    {
        system::virtual_screen()
    }
    #[cfg(not(windows))]
    {
        Err(anyhow::anyhow!(
            "the virtual screen is only available on Windows"
        ))
    }
}

/// The bounding rectangle of the monitors' rectangles; `None` for none.
#[must_use]
pub fn bounds(monitors: &[MonitorInfo]) -> Option<Rect> {
    monitors.iter().map(|m| m.rect).reduce(Rect::union)
}

// ---------------------------------------------------------------------------------------------
// Pure decisions, shared by the Win32 half and the tests.

/// How a monitor's id was made unique within one list.
///
/// Only [`IdFrom::Identity`] is stable. The display target id that [`IdFrom::IdentityAndTarget`]
/// adds is the driver's number for an output on its adapter; the display configuration does not
/// document it as stable across driver updates or adapter changes, so an id that needs it is not
/// counted as stable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    not(windows),
    allow(dead_code, reason = "used by the Win32 half and the tests")
)]
pub(crate) enum IdFrom {
    /// From its identity alone: the normal case.
    Identity,
    /// Its identity matched another monitor's; the display target id was added.
    IdentityAndTarget,
    /// Identity and target id both matched another's; the list position was added (not stable).
    Position,
}

/// One monitor's identity before its id: the text the id hashes, the display target id that
/// tells two monitors apart if their texts ever matched, and whether the text is the device path
/// (stable) or the GDI-name fallback (not).
#[derive(Clone, Debug)]
#[cfg_attr(
    not(windows),
    allow(dead_code, reason = "used by the Win32 half and the tests")
)]
pub(crate) struct Identity {
    pub text: String,
    pub target: u32,
    pub from_path: bool,
}

impl Identity {
    /// The identity of a monitor whose source is `gdi_name` and whose display device paths are
    /// `device_paths` (several in clone mode; none when unreadable).
    #[cfg_attr(
        not(windows),
        allow(dead_code, reason = "used by the Win32 half and the tests")
    )]
    pub(crate) fn of(gdi_name: &str, device_paths: &[String], target: u32) -> Self {
        let mut paths: Vec<String> = device_paths
            .iter()
            .filter(|p| !p.is_empty())
            .map(|p| p.to_ascii_lowercase())
            .collect();
        paths.sort();
        paths.dedup();
        if paths.is_empty() {
            Identity {
                text: format!("gdi:{}", gdi_name.to_ascii_lowercase()),
                target,
                from_path: false,
            }
        } else {
            Identity {
                text: paths.join("|"),
                target,
                from_path: true,
            }
        }
    }
}

/// Whether an id made from `identity` as `from` is stable (see [`IdFrom`]).
#[cfg_attr(
    not(windows),
    allow(dead_code, reason = "used by the Win32 half and the tests")
)]
pub(crate) fn id_is_stable(identity: &Identity, from: IdFrom) -> bool {
    identity.from_path && from == IdFrom::Identity
}

/// Ids for a list of identities, unique within the list.
#[cfg_attr(
    not(windows),
    allow(dead_code, reason = "used by the Win32 half and the tests")
)]
pub(crate) fn assign_ids(identities: &[Identity], salt: &[u8]) -> Vec<(MonitorId, IdFrom)> {
    let first: Vec<MonitorId> = identities
        .iter()
        .map(|i| MonitorId::derive(&i.text, salt))
        .collect();
    let mut out: Vec<(MonitorId, IdFrom)> = Vec::with_capacity(identities.len());
    for (n, identity) in identities.iter().enumerate() {
        let shared = first.iter().filter(|id| **id == first[n]).count() > 1;
        if !shared {
            out.push((first[n].clone(), IdFrom::Identity));
            continue;
        }
        let with_target = format!("{}#target{}", identity.text, identity.target);
        let same_target = identities
            .iter()
            .enumerate()
            .filter(|(m, other)| {
                *m != n && first[*m] == first[n] && other.target == identity.target
            })
            .count()
            > 0;
        if same_target {
            out.push((
                MonitorId::derive(&format!("{with_target}#position{n}"), salt),
                IdFrom::Position,
            ));
        } else {
            out.push((
                MonitorId::derive(&with_target, salt),
                IdFrom::IdentityAndTarget,
            ));
        }
    }
    out
}

/// The display number in a GDI device name (`\\.\DISPLAY6` → 6); `None` when it has none.
#[cfg_attr(
    not(windows),
    allow(dead_code, reason = "used by the Win32 half and the tests")
)]
pub(crate) fn display_number(gdi_name: &str) -> Option<u32> {
    const PREFIX: &str = "\\\\.\\DISPLAY";
    let head = gdi_name.get(..PREFIX.len())?;
    if !head.eq_ignore_ascii_case(PREFIX) {
        return None;
    }
    gdi_name[PREFIX.len()..]
        .parse::<u32>()
        .ok()
        .filter(|n| *n >= 1)
}

/// Numbers for a list in its order: the 1-based rank of each monitor by its display number
/// (`display`); equal numbers keep list order, and monitors without one rank after the others, in
/// list order.
#[cfg_attr(
    not(windows),
    allow(dead_code, reason = "used by the Win32 half and the tests")
)]
pub(crate) fn assign_numbers(display: &[Option<u32>]) -> Vec<u32> {
    let mut by_rank: Vec<usize> = (0..display.len()).collect();
    by_rank.sort_by_key(|&i| (display[i].is_none(), display[i].unwrap_or(0), i));
    let mut out = vec![0u32; display.len()];
    for (rank, i) in by_rank.into_iter().enumerate() {
        out[i] = u32::try_from(rank + 1).unwrap_or(u32::MAX);
    }
    out
}

/// Effective DPI as a scale in percent, rounded (96 → 100, 120 → 125, 144 → 150).
#[cfg_attr(
    not(windows),
    allow(dead_code, reason = "used by the Win32 half and the tests")
)]
pub(crate) fn scale_percent(dpi: u32) -> u32 {
    (dpi.saturating_mul(100) + 48) / 96
}

/// The list order: left to right, then top to bottom; the id breaks a tie.
#[cfg_attr(
    not(windows),
    allow(dead_code, reason = "used by the Win32 half and the tests")
)]
pub(crate) fn order_key(info: &MonitorInfo) -> (i32, i32, MonitorId) {
    (info.rect.left, info.rect.top, info.id.clone())
}

/// What a capture start takes from the list.
#[derive(Debug, PartialEq, Eq)]
#[cfg_attr(
    not(windows),
    allow(dead_code, reason = "used by the Win32 half and the tests")
)]
pub(crate) enum Selection<'a, T> {
    /// This monitor; `fell_back` when it is the primary standing in for a monitor not connected.
    Listed { item: &'a T, fell_back: bool },
    /// No usable monitor in the list (empty or unreadable): the primary by its handle alone.
    Unlisted { fell_back: bool },
}

/// The monitor a capture of `target` starts on, from the list `items`.
#[cfg_attr(
    not(windows),
    allow(dead_code, reason = "used by the Win32 half and the tests")
)]
pub(crate) fn select<'a, T>(
    target: &CaptureTarget,
    items: &'a [T],
    info: impl Fn(&T) -> &MonitorInfo,
) -> Selection<'a, T> {
    let primary = items.iter().find(|i| info(i).primary);
    match target {
        CaptureTarget::Primary => match primary {
            Some(item) => Selection::Listed {
                item,
                fell_back: false,
            },
            None => Selection::Unlisted { fell_back: false },
        },
        CaptureTarget::Monitor(id) => {
            if let Some(item) = items.iter().find(|i| &info(i).id == id) {
                return Selection::Listed {
                    item,
                    fell_back: false,
                };
            }
            match primary {
                Some(item) => Selection::Listed {
                    item,
                    fell_back: true,
                },
                None => Selection::Unlisted { fell_back: true },
            }
        }
    }
}

/// The monitor in `items` with the stable id `id`, for a still: exactly it, or none — never the
/// primary standing in for it, as [`select`] does for a session's capture.
#[cfg_attr(
    not(windows),
    allow(dead_code, reason = "used by the Win32 half and the tests")
)]
pub(crate) fn connected<'a, T>(
    id: &str,
    items: &'a [T],
    info: impl Fn(&T) -> &MonitorInfo,
) -> Option<&'a T> {
    (items.iter()).find(|i| info(i).id_stable && info(i).id.as_str() == id)
}

/// A fingerprint of a list and of the warnings its read produced, so its lines are written only
/// when either changed: a new warning on an unchanged list is written too.
#[cfg_attr(
    not(windows),
    allow(dead_code, reason = "used by the Win32 half and the tests")
)]
pub(crate) fn fingerprint(monitors: &[MonitorInfo], warnings: &[String]) -> u64 {
    let mut h = DefaultHasher::new();
    monitors.hash(&mut h);
    warnings.hash(&mut h);
    h.finish()
}

#[cfg(test)]
mod tests;
