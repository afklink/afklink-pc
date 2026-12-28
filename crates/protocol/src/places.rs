//! Places: what the viewer can switch between inside one session and which one is active. Mirrors
//! `packages/protocol/src/places.ts` (the rules, the kinds, the refusals, the limits) and the `pl` /
//! `pls` / `plq` / `wl` schemas and the heartbeat's `pl` / `ps` / `input_held` in
//! `packages/protocol/src/datachannel.ts`.
//!
//! On the wire:
//!
//! - the heartbeat's `pl` ([`crate::Heartbeat::pl`]): the list's revision, present only while this
//!   agent serves places to this viewer in this session;
//! - `pl` ([`PlaceList`]), agent -> viewer on `input`: the whole list, the active place, the
//!   revision, and in answer to a select which one it answers (`re`) and why it was not carried out
//!   (`err`);
//! - `pls` and `plq` ([`crate::InputMessage::PlaceSelect`], [`crate::InputMessage::PlacesQuery`]),
//!   viewer -> agent on `input`: switch to a place; send the list again.
//!
//! This agent serves monitors, the game places of the owner's list with the heartbeat's `ps`, and
//! to a screen session the PC's other windows (`wl`, asked by
//! [`crate::InputMessage::WindowListQuery`]) and the windows it picked from them.
//!
//! Stills (rule 11): `sq` ([`crate::InputMessage::StillQuery`]) asks for one still of one place,
//! `st` ([`Still`]) answers it in chunks or with `no`, and `pl.st` ([`PlaceList::st`]) says this
//! agent answers `sq` in this session.
//!
//! This crate parses what a viewer sends strictly ([`crate::InputMessage::validate`]) and builds
//! only what the contract accepts: [`PlaceList::validate`] says whether a list the agent is about to
//! send is one the contract's schema takes, and the agent sends nothing it refuses.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// A place id's longest length (`PLACE_LIMITS.idMaxLength`).
pub const PLACE_ID_MAX_LEN: usize = 64;

/// Places in one `pl`: at least one, at most this (`PLACE_LIMITS.maxPlaces`).
pub const MAX_PLACES: usize = 24;

/// Monitors in one `pl`: the primary, then the lowest-numbered (`PLACE_LIMITS.monitorsMax`).
pub const MONITORS_MAX: usize = 8;

/// A monitor's number: 1..this (`PLACE_LIMITS.monitorNumberMax`).
pub const MONITOR_NUMBER_MAX: u32 = 64;

/// A monitor's width or height in physical pixels: 1..this (`PLACE_LIMITS.monitorPixelsMax`).
pub const MONITOR_PIXELS_MAX: u32 = 16_384;

/// A monitor's origin on the virtual desktop, physical pixels from the primary monitor's top-left:
/// -this..this (`PLACE_LIMITS.originMax`).
pub const ORIGIN_MAX: i32 = 65_536;

/// The longest message of this flow, UTF-8 bytes (`PLACE_LIMITS.messageBytes`).
pub const PLACES_MESSAGE_BYTES: usize = 4 * 1024;

/// A game's or a game place's name, UTF-16 code units (`PLACE_LIMITS.nameMax`).
pub const NAME_MAX: usize = 20;

/// Windows picked from `wl` and kept as places in one session (`PLACE_LIMITS.windowPlacesMax`).
pub const WINDOW_PLACES_MAX: usize = 4;

/// Entries in one `wl`, before the byte cut (`PLACE_LIMITS.windowListMax`).
pub const WINDOW_LIST_MAX: usize = 48;

/// A window's picture, physical pixels: 1..this (`PLACE_LIMITS.windowPixelsMax`).
pub const WINDOW_PIXELS_MAX: u32 = 16_384;

/// A window title in `wl`, UTF-16 code units (`PLACE_LIMITS.titleMax`).
pub const TITLE_MAX: usize = 64;

/// A program's name in `wl`, UTF-16 code units (`PLACE_LIMITS.appMax`).
pub const APP_MAX: usize = 32;

/// A still's longer side, pixels (`STILL_LIMITS.sideMax`).
pub const STILL_SIDE_MAX: u32 = 480;

/// The JPEG's bytes in one `st` chunk; every chunk but the last carries exactly this many
/// (`STILL_LIMITS.chunkBytes`).
pub const STILL_CHUNK_BYTES: usize = 3_000;

/// One chunk's `d`: [`STILL_CHUNK_BYTES`] in base64 (`STILL_LIMITS.chunkChars`).
pub const STILL_CHUNK_CHARS: usize = 4_000;

/// Chunks in one still (`STILL_LIMITS.chunksMax`).
pub const STILL_CHUNKS_MAX: u32 = 32;

/// The largest still, bytes of JPEG (`STILL_LIMITS.bytesMax`): a larger one is answered `no`.
pub const STILL_BYTES_MAX: usize = 96_000;

/// The PC answers a session's `sq` at least this many milliseconds apart (`STILL_LIMITS.pcGapMs`).
pub const STILL_PC_GAP_MS: u64 = 250;

/// Whether `text` is a text this wire may carry (`isPlaceText`): 1..`max` UTF-16 code units, no
/// white space at either end, no control character, none of the direction overrides, embeddings
/// and isolates, and something that is not white space.
#[must_use]
pub fn is_place_text(text: &str, max: usize) -> bool {
    // JavaScript's `trim` and `\s` also take the byte order mark for white space.
    let space = |c: char| c.is_whitespace() || c == '\u{feff}';
    (1..=max).contains(&text.encode_utf16().count())
        && !text.starts_with(space)
        && !text.ends_with(space)
        && text.chars().any(|c| !space(c))
        && !text.chars().any(|c| {
            c.is_control()
                || ('\u{202a}'..='\u{202e}').contains(&c)
                || ('\u{2066}'..='\u{2069}').contains(&c)
        })
}

/// Whether `text` is a place id: 1..[`PLACE_ID_MAX_LEN`] characters of `[A-Za-z0-9_-]`, never
/// `__proto__`, `constructor` or `prototype` (`PLACE_ID_PATTERN`).
#[must_use]
pub fn is_place_id(text: &str) -> bool {
    (1..=PLACE_ID_MAX_LEN).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        && !matches!(text, "__proto__" | "constructor" | "prototype")
}

/// One place, by its `kind` (`PLACE_KINDS`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum Place {
    /// One of the PC's monitors, whole.
    #[serde(rename = "monitor")]
    Monitor(MonitorPlace),
    /// A window place of a game in the owner's list.
    #[serde(rename = "game")]
    Game(GamePlace),
    /// Another window picked from `wl`, for this session only.
    #[serde(rename = "window")]
    Window(WindowPlace),
}

impl Place {
    /// The place's id.
    #[must_use]
    pub fn id(&self) -> &str {
        match self {
            Self::Monitor(m) => &m.id,
            Self::Game(g) => &g.id,
            Self::Window(w) => &w.id,
        }
    }

    /// The rules the contract's schema holds one place to.
    ///
    /// # Errors
    /// Which rule it breaks.
    pub fn validate(&self) -> Result<(), &'static str> {
        match self {
            Self::Monitor(m) => m.validate(),
            // Its id, numbers and caps come from the settings, its name through
            // [`is_place_text`] where the list is built.
            Self::Game(_) => Ok(()),
            // Its token and size come from the agent's own `wl` entry, built in bounds.
            Self::Window(_) => Ok(()),
        }
    }
}

/// One of the PC's monitors as a place (`monitorPlaceSchema`). No name and no title: nothing here
/// comes from a program on the PC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonitorPlace {
    /// An opaque keyed hash, stable for this monitor across sessions, not comparable between PCs.
    pub id: String,
    /// 1-based, unique within the list.
    pub n: u32,
    /// Its size, physical pixels.
    pub w: u32,
    pub h: u32,
    /// Its origin on the virtual desktop, physical pixels from the primary monitor's top-left.
    pub x: i32,
    pub y: i32,
    /// True on the primary monitor; absent (false) on every other.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub primary: bool,
}

impl MonitorPlace {
    /// The bounds `monitorPlaceSchema` puts on each field.
    ///
    /// # Errors
    /// Which bound it breaks.
    pub fn validate(&self) -> Result<(), &'static str> {
        if !is_place_id(&self.id) {
            return Err("monitor: id is 1..64 of [A-Za-z0-9_-]");
        }
        if !(1..=MONITOR_NUMBER_MAX).contains(&self.n) {
            return Err("monitor: n is 1..64");
        }
        if !(1..=MONITOR_PIXELS_MAX).contains(&self.w)
            || !(1..=MONITOR_PIXELS_MAX).contains(&self.h)
        {
            return Err("monitor: w and h are 1..16384");
        }
        if !(-ORIGIN_MAX..=ORIGIN_MAX).contains(&self.x)
            || !(-ORIGIN_MAX..=ORIGIN_MAX).contains(&self.y)
        {
            return Err("monitor: x and y are within 65536 of the primary's top-left");
        }
        Ok(())
    }
}

/// A game place (`gamePlaceSchema`): a slot of a game in the owner's list, not a window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GamePlace {
    /// A random token drawn when the owner added the place.
    pub id: String,
    /// Its game: a `g` of `pl.games`.
    pub g: u32,
    /// Its position among that game's places, 1, 2, …
    pub n: u32,
    /// What the owner typed for it on the PC; absent when he typed nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub w: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub h: Option<u32>,
}

/// A picked window as a place (`windowPlaceSchema`): its token and its picture's size; no title.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowPlace {
    pub id: String,
    pub w: u32,
    pub h: u32,
}

/// A game of `pl.games` (`placeGameSchema`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PlaceGame {
    /// Its position in `games`, 1, 2, …
    pub g: u32,
    /// What the owner typed for the game on the PC; absent when he typed nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub rule: GameRule,
}

/// A game's rule for a closed window (`GAME_RULES`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GameRule {
    None,
    Launch,
    /// A closed place shows the game's launcher window, and the PC may open the launcher; sent only
    /// when it would take effect for the session (rule 7).
    Launcher,
}

/// A place's state in the heartbeat's `ps` (`PLACE_STATES`); a game place without one is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaceState {
    Closed,
    Starting,
    Launching,
    Failed,
    Minimized,
    /// A game place with no window and no process of the game shows its game's launcher window
    /// (rule `launcher`); a viewer that predates it reads it as an open window.
    Launcher,
}

/// The heartbeat's places' states, by place id (`hb.ps`).
pub type PlaceStates = BTreeMap<String, PlaceState>;

/// Why the PC gave up launching the active place's game (`hb.gave_up`), while that place is
/// `failed` under the rule `launch`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaceGaveUp {
    /// Its launches failed several times in a row.
    Starts,
    /// The loader the PC started runs on and has opened no window.
    Stuck,
}

/// Why the active window gets no input (`PLACE_INPUT_HOLDS`, `hb.input_held`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaceInputHold {
    Behind,
    Elevated,
}

/// Why the agent did not carry out a `pls` (`PLACE_REFUSALS`); the active place stays.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaceRefusal {
    /// No such place for this session now: answered at once, the picture never changed.
    Unknown,
    /// The switch could not be carried out: the new place could not be captured in time, or another
    /// switch was under way. Answered at once.
    Failed,
}

impl PlaceRefusal {
    /// The wire spelling, for log lines.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Failed => "failed",
        }
    }
}

/// This session's places, agent -> viewer on `input` (`placesSchema`, `t: "pl"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaceList {
    /// The list's revision; the heartbeat's `pl` carries the same number.
    pub rev: u32,
    /// The active place's id, one of `list`.
    pub active: String,
    /// The places, in the order the viewer shows them.
    pub list: Vec<Place>,
    /// The games of the game places: present exactly when there are game places.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub games: Option<Vec<PlaceGame>>,
    /// This session may ask for the PC's other windows (`wlq`): a screen session's only.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wl: bool,
    /// The viewer may take over the initial choice of game place with `plq` (rule 7).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[serde(deserialize_with = "deserialize_choose")]
    pub choose: bool,
    /// This agent answers `sq` in this session (rule 11): a game session too.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub st: bool,
    /// The `s` of the viewer's `pls` this answers; absent when it answers none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub re: Option<u32>,
    /// Why that select was not carried out; only with `re`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub err: Option<PlaceRefusal>,
}

pub(crate) fn deserialize_choose<'de, D: serde::Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    if bool::deserialize(d)? {
        Ok(true)
    } else {
        Err(serde::de::Error::custom("choose must be true when present"))
    }
}

/// The answer to the `sq` whose `n` it carries, agent -> viewer on `input` (`stillSchema`,
/// `t: "st"`, rule 11): one chunk of the still — `i`, `of` and `d` — or `no` alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Still {
    /// The `n` of the `sq` it answers.
    pub n: u32,
    /// This chunk's place, from 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub i: Option<u32>,
    /// How many chunks the still has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub of: Option<u32>,
    /// This chunk's bytes of the JPEG, base64. Never logged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub d: Option<String>,
    /// No still for this request.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no: bool,
}

impl Still {
    /// No still for request `n`.
    #[must_use]
    pub fn none(n: u32) -> Self {
        Self {
            n,
            i: None,
            of: None,
            d: None,
            no: true,
        }
    }
}

impl PlaceList {
    /// The rules `placesSchema` holds a `pl` to that this agent checks before it sends one:
    /// 1..[`MAX_PLACES`] places, at most [`MONITORS_MAX`] valid monitors, each id once, each monitor
    /// number once, at most one primary, `active` one of the list, `re` at least 1, `err` only with
    /// `re`, and the whole within [`PLACES_MESSAGE_BYTES`]. How the game places agree with `games`,
    /// and the picked windows with their bound, is the list builder's own construction.
    ///
    /// # Errors
    /// The first rule it breaks.
    pub fn validate(&self) -> Result<(), &'static str> {
        let monitors = self
            .list
            .iter()
            .filter(|p| matches!(p, Place::Monitor(_)))
            .count();
        if self.list.is_empty() || self.list.len() > MAX_PLACES || monitors > MONITORS_MAX {
            return Err("pl: the list holds 1..8 monitors");
        }
        let mut numbers = Vec::with_capacity(self.list.len());
        for (i, place) in self.list.iter().enumerate() {
            place.validate()?;
            if self.list[..i].iter().any(|p| p.id() == place.id()) {
                return Err("pl: each place id once");
            }
            if let Place::Monitor(m) = place {
                if numbers.contains(&m.n) {
                    return Err("pl: each monitor number once");
                }
                numbers.push(m.n);
            }
        }
        let primaries = self
            .list
            .iter()
            .filter(|p| matches!(p, Place::Monitor(m) if m.primary))
            .count();
        if primaries > 1 {
            return Err("pl: at most one primary monitor");
        }
        if !self.list.iter().any(|p| p.id() == self.active) {
            return Err("pl: the active place is one of the list");
        }
        if self.re == Some(0) {
            return Err("pl: re is at least 1");
        }
        if self.err.is_some() && self.re.is_none() {
            return Err("pl: err only with re");
        }
        // As sent: the message's own `"t":"pl",` in front of these fields.
        match serde_json::to_string(self) {
            Ok(j) if j.len() + r#""t":"pl","#.len() <= PLACES_MESSAGE_BYTES => Ok(()),
            _ => Err("pl: fits one DataChannel message"),
        }
    }
}

/// The PC's other windows, agent -> viewer on `input` (`windowListSchema`, `t: "wl"`): the answer
/// to the `wlq` whose `s` is `re`. Built in bounds and cut to [`PLACES_MESSAGE_BYTES`] by the agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowList {
    pub re: u32,
    pub list: Vec<WindowListEntry>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cut: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub err: Option<WindowListRefusal>,
}

/// One window of `wl` (`windowListEntrySchema`). Its title and program name are never logged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowListEntry {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    pub w: u32,
    pub h: u32,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub min: bool,
}

/// Why no window list was given (`WINDOW_LIST_REFUSALS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowListRefusal {
    Denied,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(id: &str, n: u32, x: i32, primary: bool) -> Place {
        Place::Monitor(MonitorPlace {
            id: id.into(),
            n,
            w: 1920,
            h: 1080,
            x,
            y: 0,
            primary,
        })
    }

    fn list() -> PlaceList {
        PlaceList {
            rev: 0,
            active: "a".into(),
            list: vec![monitor("a", 1, 0, true), monitor("b", 2, 1920, false)],
            games: None,
            wl: false,
            choose: false,
            st: false,
            re: None,
            err: None,
        }
    }

    /// The largest chunk, as sent, fits one DataChannel message.
    #[test]
    fn the_largest_still_chunk_fits_one_message() {
        let biggest = crate::AgentDataMessage::Still(Still {
            n: u32::MAX,
            i: Some(STILL_CHUNKS_MAX - 2),
            of: Some(STILL_CHUNKS_MAX),
            d: Some("A".repeat(STILL_CHUNK_CHARS)),
            no: false,
        });
        assert!(biggest.to_json().unwrap().len() <= PLACES_MESSAGE_BYTES);
    }

    /// The limits as the contract's `STILL_LIMITS` sets them.
    #[test]
    fn still_limits_agree() {
        assert_eq!(STILL_CHUNK_CHARS, STILL_CHUNK_BYTES / 3 * 4);
        assert_eq!(
            STILL_BYTES_MAX,
            STILL_CHUNKS_MAX as usize * STILL_CHUNK_BYTES
        );
        assert_eq!((STILL_SIDE_MAX, STILL_PC_GAP_MS), (480, 250));
    }

    #[test]
    fn place_ids_follow_the_contracts_pattern() {
        assert!(is_place_id("mon-1a90f3e5"));
        assert!(is_place_id("A_z-9"));
        assert!(is_place_id(&"x".repeat(64)));
        assert!(!is_place_id(""));
        assert!(!is_place_id(&"x".repeat(65)));
        assert!(!is_place_id("mon 1"));
        assert!(!is_place_id("mon/1"));
        assert!(!is_place_id("монитор"));
        for name in ["__proto__", "constructor", "prototype"] {
            assert!(!is_place_id(name), "{name}");
        }
    }

    #[test]
    fn a_valid_list_passes_and_round_trips() {
        let l = list();
        assert_eq!(l.validate(), Ok(()));
        let json = serde_json::to_string(&l).unwrap();
        assert!(
            !json.contains("\"re\"") && !json.contains("\"err\""),
            "{json}"
        );
        assert_eq!(json.matches("\"primary\"").count(), 1, "{json}");
        let back: PlaceList = serde_json::from_str(&json).unwrap();
        assert_eq!(back, l);
    }

    #[test]
    fn choose_rejects_values_other_than_true() {
        let mut wire = serde_json::to_value(list()).unwrap();
        assert!(wire.get("choose").is_none());
        for bad in [serde_json::json!(false), serde_json::Value::Null] {
            wire["choose"] = bad;
            assert!(serde_json::from_value::<PlaceList>(wire.clone()).is_err());
        }
    }

    #[test]
    fn every_rule_of_the_schema_is_held() {
        let mut empty = list();
        empty.list.clear();
        assert!(empty.validate().is_err());

        let mut many = list();
        many.list = (0..9)
            .map(|i| monitor(&format!("m{i}"), i + 1, i32::try_from(i).unwrap(), false))
            .collect();
        many.active = "m0".into();
        assert_eq!(many.validate(), Err("pl: the list holds 1..8 monitors"));
        many.list.pop();
        assert_eq!(many.validate(), Ok(()), "eight monitors fit");

        let mut window = list();
        window.list.push(Place::Window(WindowPlace {
            id: "w-1".into(),
            w: 640,
            h: 480,
        }));
        window.wl = true;
        assert_eq!(
            window.validate(),
            Ok(()),
            "a screen session's picked window and wl"
        );

        let mut twice = list();
        twice.list.push(monitor("a", 3, 0, false));
        assert_eq!(twice.validate(), Err("pl: each place id once"));

        let mut numbers = list();
        numbers.list.push(monitor("c", 2, 3840, false));
        assert_eq!(numbers.validate(), Err("pl: each monitor number once"));

        let mut primaries = list();
        primaries.list.push(monitor("c", 3, 3840, true));
        assert_eq!(primaries.validate(), Err("pl: at most one primary monitor"));

        let mut stranger = list();
        stranger.active = "z".into();
        assert_eq!(
            stranger.validate(),
            Err("pl: the active place is one of the list")
        );

        let mut lone_err = list();
        lone_err.err = Some(PlaceRefusal::Failed);
        assert_eq!(lone_err.validate(), Err("pl: err only with re"));

        let mut zero = list();
        zero.re = Some(0);
        assert_eq!(zero.validate(), Err("pl: re is at least 1"));

        for bad in [
            MonitorPlace {
                id: "bad id".into(),
                ..base()
            },
            MonitorPlace { n: 0, ..base() },
            MonitorPlace { n: 65, ..base() },
            MonitorPlace { w: 0, ..base() },
            MonitorPlace {
                h: 16_385,
                ..base()
            },
            MonitorPlace {
                x: -65_537,
                ..base()
            },
            MonitorPlace {
                y: 65_537,
                ..base()
            },
        ] {
            assert!(bad.validate().is_err(), "{bad:?}");
        }
        assert_eq!(
            MonitorPlace {
                x: -65_536,
                y: 65_536,
                w: 16_384,
                h: 1,
                n: 64,
                ..base()
            }
            .validate(),
            Ok(())
        );
    }

    fn base() -> MonitorPlace {
        MonitorPlace {
            id: "a".into(),
            n: 1,
            w: 1920,
            h: 1080,
            x: 0,
            y: 0,
            primary: false,
        }
    }

    fn slot(id: &str, g: u32, n: u32) -> Place {
        Place::Game(GamePlace {
            id: id.into(),
            g,
            n,
            name: None,
            w: None,
            h: None,
        })
    }

    fn game(g: u32) -> PlaceGame {
        PlaceGame {
            g,
            name: None,
            rule: GameRule::None,
        }
    }

    /// Game places pass, with or without monitors: their agreement with `games` is the agent's
    /// list builder's (pinned in the agent's places tests).
    #[test]
    fn game_places_are_sent() {
        let mut l = list();
        l.list.extend([slot("g-a1", 1, 1), slot("g-a2", 1, 2)]);
        l.games = Some(vec![game(1)]);
        assert_eq!(l.validate(), Ok(()));
        l.list.drain(..2);
        l.active = "g-a2".into();
        assert_eq!(
            l.validate(),
            Ok(()),
            "a game session's list: game places only"
        );
    }

    #[test]
    fn a_place_text_is_what_is_place_text_accepts() {
        for ok in ["Основа", "Бафер 2", "x", &"я".repeat(20), "a\u{00a0}b"] {
            assert!(is_place_text(ok, NAME_MAX), "{ok:?}");
        }
        for bad in [
            "",
            " Основа",
            "Основа ",
            "\u{feff}a",
            "   ",
            "a\nb",
            "a\u{202e}b",
            "a\u{2068}b",
            &"я".repeat(21),
            &"😀".repeat(11),
        ] {
            assert!(!is_place_text(bad, NAME_MAX), "{bad:?}");
        }
    }

    /// Rule 10: the heartbeat's `game` for the active game place as a viewer that predates places reads
    /// it — the state and `launching` — from that place's `ps` entry (`None`: open) and whether
    /// `input_held` is set. The contract's `legacyGameState`, mirrored: a place showing its launcher
    /// reads as an open window. The agent's own `game` comes from the window it captures, which is the
    /// launcher's then; this says what that must equal.
    fn legacy_game_state(
        state: Option<PlaceState>,
        held: bool,
    ) -> (crate::heartbeat::GameWindowState, bool) {
        use crate::heartbeat::GameWindowState as G;
        match state {
            None | Some(PlaceState::Launcher) if held => (G::Unfocused, false),
            None | Some(PlaceState::Launcher) => (G::Shown, false),
            Some(PlaceState::Minimized) => (G::Minimized, false),
            Some(PlaceState::Starting) => (G::Starting, false),
            Some(PlaceState::Launching) => (G::Absent, true),
            Some(PlaceState::Closed | PlaceState::Failed) => (G::Absent, false),
        }
    }

    /// The launcher rule and state are spelled as the contract's `GAME_RULES` and `PLACE_STATES`,
    /// and the legacy `game` of each state is the contract's `legacyGameState`: a place showing its
    /// launcher reads as an open window.
    #[test]
    fn the_launcher_is_spelled_and_read_as_the_contract_says() {
        use crate::heartbeat::GameWindowState as G;
        assert_eq!(
            serde_json::to_string(&GameRule::Launcher).unwrap(),
            "\"launcher\""
        );
        assert_eq!(
            serde_json::to_string(&PlaceState::Launcher).unwrap(),
            "\"launcher\""
        );
        for (state, held, want) in [
            (None, false, (G::Shown, false)),
            (None, true, (G::Unfocused, false)),
            (Some(PlaceState::Launcher), false, (G::Shown, false)),
            (Some(PlaceState::Launcher), true, (G::Unfocused, false)),
            (Some(PlaceState::Minimized), true, (G::Minimized, false)),
            (Some(PlaceState::Starting), false, (G::Starting, false)),
            (Some(PlaceState::Launching), false, (G::Absent, true)),
            (Some(PlaceState::Closed), true, (G::Absent, false)),
            (Some(PlaceState::Failed), false, (G::Absent, false)),
        ] {
            assert_eq!(legacy_game_state(state, held), want, "{state:?} {held}");
        }
    }

    #[test]
    fn refusals_have_their_wire_spelling() {
        for (r, s) in [
            (PlaceRefusal::Unknown, "unknown"),
            (PlaceRefusal::Failed, "failed"),
        ] {
            assert_eq!(r.as_str(), s);
            assert_eq!(serde_json::to_string(&r).unwrap(), format!("\"{s}\""));
        }
    }
}
