//! What is on disk while a language of ours stands on the PC (`typing-language.json` in
//! `%LOCALAPPDATA%\AFKLink`: not the roaming folder), the person's settings as read from the registry,
//! and the rule by which only our own changes of them go back.
//!
//! The file holds the person's language settings, so it goes into no report and no log line quotes it;
//! nothing typed is in it.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::table::{self, LayoutId};

pub(crate) const FILE_NAME: &str = "typing-language.json";
const VERSION: u32 = 1;

const LANGUAGES: &str = r"Control Panel\International";
const PROFILE: &str = r"Control Panel\International\User Profile";
const LAYOUTS: &str = r"Keyboard Layout";
const PRELOAD: &str = r"Keyboard Layout\Preload";
const SUBSTITUTES: &str = r"Keyboard Layout\Substitutes";
const ORDER: &str = r"Software\Microsoft\CTF";
const ORDER_LANGUAGE: &str = r"Software\Microsoft\CTF\SortOrder\Language";
/// Where under `HKEY_CURRENT_USER` putting a language changes something (measured). Nothing is
/// written anywhere else but [`OUTSIDE`].
pub(crate) const TREES: [&str; 3] = [LAYOUTS, LANGUAGES, ORDER];
const DESKTOP: &str = r"Control Panel\Desktop";
/// The display language of the next sign-in: each call writes the head of the list into it.
const DISPLAY: &str = "PreferredUILanguagesPending";
/// What each call also writes elsewhere and never clears (measured on Windows 10): the display language
/// of the next sign-in, taken from the head of the list, and the languages web pages are asked for in.
/// A key's one value, or (`None`) the whole key.
pub(crate) const OUTSIDE: [(&str, Option<&str>); 4] = [
    (DESKTOP, Some(DISPLAY)),
    (DESKTOP, Some("PreviousPreferredUILanguages")),
    (r"Control Panel\Desktop\LanguageConfigurationPending", None),
    (
        r"Software\Microsoft\Internet Explorer\International",
        Some("AcceptLanguage"),
    ),
];
/// A key written this soon after a call of ours that was not seen to end was written by it (the call
/// takes 28 to 190 ms), FILETIME. Later, a person adding that very language wrote it.
const PUT_WITHIN: u64 = 10 * 10_000_000;
/// What is written this soon after the clean-up began was written by it (28–59 ms measured), FILETIME.
const OWN_WRITE: u64 = 2 * 10_000_000;

/// A key (`value` is `None`) or a value of one.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(crate) struct Place {
    pub(crate) path: String,
    pub(crate) value: Option<String>,
}

/// A value's type and bytes as the registry has them; of a key, zero and nothing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Data {
    pub(crate) kind: u32,
    pub(crate) bytes: Vec<u8>,
}

impl Data {
    pub(crate) const KEY: Self = Self {
        kind: 0,
        bytes: Vec::new(),
    };
    const REG_MULTI_SZ: u32 = 7;

    /// The strings of a text value, whether it has one or many.
    fn texts(&self) -> Vec<String> {
        let (units, _) = self.bytes.as_chunks::<2>();
        let units: Vec<u16> = units.iter().map(|b| u16::from_le_bytes(*b)).collect();
        let texts = units.split(|&unit| unit == 0);
        texts
            .filter(|text| !text.is_empty())
            .map(String::from_utf16_lossy)
            .collect()
    }

    pub(crate) fn many(texts: &[String]) -> Self {
        let units = texts.iter().flat_map(|t| t.encode_utf16().chain([0]));
        Self {
            kind: Self::REG_MULTI_SZ,
            bytes: units.chain([0]).flat_map(u16::to_le_bytes).collect(),
        }
    }
}

/// The three trees whole, or what there is of [`OUTSIDE`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "Vec<(Place, Data)>", into = "Vec<(Place, Data)>")]
pub(crate) struct Settings(pub(crate) BTreeMap<Place, Data>);

impl From<Vec<(Place, Data)>> for Settings {
    fn from(all: Vec<(Place, Data)>) -> Self {
        Self(all.into_iter().collect())
    }
}

impl From<Settings> for Vec<(Place, Data)> {
    fn from(settings: Settings) -> Self {
        settings.0.into_iter().collect()
    }
}

/// One of the person's languages: its tag (`en-US`) and its keyboards.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Language {
    pub(crate) tag: String,
    pub(crate) tips: Vec<String>,
}

pub(crate) fn same(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// The key of a language of the person's list.
pub(crate) fn profile_key(tag: &str) -> String {
    format!(r"{PROFILE}\{tag}")
}

impl Settings {
    fn texts(&self, name: &str) -> Vec<String> {
        let place = Place {
            path: PROFILE.to_owned(),
            value: Some(name.to_owned()),
        };
        self.0.get(&place).map(Data::texts).unwrap_or_default()
    }

    /// The person's list, in its order.
    pub(crate) fn languages(&self) -> Vec<Language> {
        let tags = self.texts("Languages").into_iter();
        tags.map(|tag| {
            let key = profile_key(&tag);
            let names = self.0.keys().filter(|p| same(&p.path, &key));
            let tips = names.filter_map(|p| p.value.clone());
            Language {
                tips: tips.filter(|name| name.contains(':')).collect(),
                tag,
            }
        })
        .collect()
    }

    /// The keyboard chosen to come first whatever the list says.
    fn chosen_first(&self) -> Option<String> {
        self.texts("InputMethodOverride").pop()
    }

    /// The person's list as `goal` has it, languages that came meanwhile after it.
    pub(crate) fn list_as(&self, goal: &[Language]) -> (Place, Data) {
        let mut tags: Vec<String> = goal.iter().map(|l| l.tag.clone()).collect();
        for language in self.languages() {
            if !tags.iter().any(|tag| same(tag, &language.tag)) {
                tags.push(language.tag);
            }
        }
        let place = Place {
            path: PROFILE.to_owned(),
            value: Some("Languages".to_owned()),
        };
        (place, Data::many(&tags))
    }

    /// In how many places it differs from `other`, by tree: the list of languages, the keyboards, their
    /// order. For the log, which names none.
    pub(crate) fn differs(&self, other: &Self) -> Differences {
        let mut n = Differences::default();
        let all = self.0.keys().chain(other.0.keys());
        for place in all.collect::<std::collections::BTreeSet<_>>() {
            if self.0.get(place) != other.0.get(place) {
                n.count(place);
            }
        }
        n
    }
}

/// Places by tree.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Differences {
    pub(crate) list: u32,
    pub(crate) keyboards: u32,
    pub(crate) order: u32,
}

impl Differences {
    pub(crate) fn count(&mut self, place: &Place) {
        *if place.path.starts_with(LANGUAGES) {
            &mut self.list
        } else if place.path.starts_with(LAYOUTS) {
            &mut self.keyboards
        } else {
            &mut self.order
        } += 1;
    }
}

/// Where the work on the language stopped, if it did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Stage {
    /// Being put: whether Windows was asked is not known.
    Putting,
    Stands,
    /// Being taken away, `at` being when the clean-up writes: the languages that are to be left, and
    /// what [`OUTSIDE`] is to be, unless the person changes the languages meanwhile.
    Taking {
        goal: Vec<Language>,
        at: Written,
        outside: Settings,
    },
    /// Taken away: the settings are clean, the registry's file may not be written yet.
    Taken,
}

/// When a call of ours wrote a key (FILETIME), from and to. A key written at any other time is the
/// person's, one written before too: the clock may be set back.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Written {
    from: u64,
    to: u64,
}

impl Written {
    /// Read right after it.
    pub(crate) fn at(at: u64) -> Self {
        Self { from: at, to: at }
    }

    /// About to be asked for at `clock`.
    pub(crate) fn since(clock: u64) -> Self {
        Self {
            from: clock,
            to: clock.saturating_add(PUT_WITHIN),
        }
    }

    /// The clean-up begins at `clock`.
    pub(crate) fn clean_up(clock: u64) -> Self {
        Self {
            from: clock,
            to: clock.saturating_add(OWN_WRITE),
        }
    }

    /// Cut short, it goes on at `clock`, the person not having written there in between.
    pub(crate) fn goes_on(&mut self, clock: u64) {
        self.to = self.to.max(Self::clean_up(clock).to);
    }

    /// The call answered at `clock`, however long it took.
    pub(crate) fn answered(&mut self, clock: u64) {
        self.to = self.to.max(clock.saturating_add(PUT_WITHIN));
    }

    /// Nothing of ours is there at `clock`: what is written from here on is not ours.
    pub(crate) fn over(&mut self, clock: u64) {
        if clock >= self.from {
            self.to = self.to.min(clock);
        }
    }

    pub(crate) fn is_ours(self, written: Option<u64>) -> bool {
        written.is_some_and(|w| (self.from..=self.to).contains(&w))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Record {
    v: u32,
    /// Whose settings: the account's SID, and its sign-in.
    pub(crate) sid: String,
    pub(crate) sign_in: String,
    /// `LayoutId`.
    layout: u32,
    /// The settings before anything of ours, and [`OUTSIDE`].
    pub(crate) before: Settings,
    pub(crate) outside: Settings,
    /// The settings right after it was put, if the person's languages were the same in both: else what
    /// changed in between is not known to be ours.
    after: Option<Settings>,
    /// Its tag, once it stood.
    tag: Option<String>,
    pub(crate) written: Written,
    pub(crate) stage: Stage,
}

/// Whose the language is now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Whose {
    Ours,
    /// Ours, and a clean-up cut short left it with no keyboard.
    Half,
    /// The person made something of it: it is never touched again.
    Persons(&'static str),
    /// It is in the list no more.
    Gone,
}

impl Record {
    /// About to be put, at `clock`.
    pub(crate) fn new(
        user: &User,
        layout: LayoutId,
        before: Settings,
        outside: Settings,
        clock: u64,
    ) -> Self {
        Self {
            v: VERSION,
            sid: user.sid.clone(),
            sign_in: user.sign_in.clone(),
            layout: layout.0,
            before,
            outside,
            after: None,
            tag: None,
            written: Written::since(clock),
            stage: Stage::Putting,
        }
    }

    pub(crate) fn layout(&self) -> LayoutId {
        LayoutId(self.layout)
    }

    /// It stands: the settings right after, its tag, when Windows wrote its key.
    pub(crate) fn stands(&mut self, after: Settings, tag: String, written: u64) {
        self.tag = Some(tag);
        self.written = Written::at(written);
        self.stage = Stage::Stands;
        self.after = self.persons_are_as_before(&after).then_some(after);
    }

    /// Whether the person's languages, ours left out, are the ones of before.
    pub(crate) fn persons_are_as_before(&self, now: &Settings) -> bool {
        self.goal(now) == self.before.languages()
            && now.chosen_first() == self.before.chosen_first()
    }

    /// Its tag: as recorded, or, when it was not seen to stand, the one that has our keyboard alone and
    /// was not there before.
    pub(crate) fn tag(&self, now: &Settings) -> Option<String> {
        if self.tag.is_some() {
            return self.tag.clone();
        }
        let was = self.before.languages();
        let ours = |l: &Language| {
            matches!(&l.tips[..], [tip] if same(tip, &self.layout().tip()))
                && !was.iter().any(|w| same(&w.tag, &l.tag))
        };
        now.languages().into_iter().find(ours).map(|l| l.tag)
    }

    /// What [`OUTSIDE`] is to be once the language is gone; `is`: as it is before the call.
    pub(crate) fn outside_after(&self, now: &Settings, is: &Settings) -> Settings {
        let cut_short = match &self.stage {
            Stage::Putting => Some(&self.outside),
            // Tried before: what is there may be our call's by now.
            Stage::Taking { outside, .. } => Some(outside),
            Stage::Stands | Stage::Taken => None,
        };
        if let Some(was) = cut_short {
            let mut goal = was.clone();
            if persons_display(now, is) {
                goal.0.retain(|place, _| !under(&place.path, DESKTOP));
                let display = is.0.iter().filter(|(p, _)| under(&p.path, DESKTOP));
                goal.0.extend(display.map(|(p, d)| (p.clone(), d.clone())));
            }
            return goal;
        }
        // It was put back when the language came: another value is somebody else's, unless Windows
        // wrote ours into it later.
        let tag = self.tag(now);
        let names_ours = |data: &Data| {
            let texts = data.texts();
            let mut words = texts.iter().flat_map(|t| t.split([',', ';', '|']));
            words.any(|word| tag.as_ref().is_some_and(|tag| same(tag, word.trim())))
        };
        let mut goal = is.clone();
        for (place, data) in &is.0 {
            if names_ours(data) {
                match self.outside.0.get(place) {
                    Some(was) => goal.0.insert(place.clone(), was.clone()),
                    None => goal.0.remove(place),
                };
            }
        }
        goal
    }

    /// Whether the language has a keyboard we did not put: it had none before.
    pub(crate) fn persons_keyboard(&self, now: &Settings) -> bool {
        let (tip, lang) = (
            self.layout().tip(),
            format!("{:04x}:", self.layout().lang()),
        );
        let of_it = |t: &String| t.get(..lang.len()).is_some_and(|l| same(l, &lang));
        let mut tips = now.languages().into_iter().flat_map(|l| l.tips);
        tips.any(|t| of_it(&t) && !same(&t, &tip))
    }

    /// `written`: when a key was last written (FILETIME).
    pub(crate) fn whose(&self, now: &Settings, written: impl FnOnce(&str) -> Option<u64>) -> Whose {
        let tip = self.layout().tip();
        let list = now.languages();
        if self.persons_keyboard(now) {
            return Whose::Persons("it has a keyboard of the person's");
        }
        let Some(tag) = self.tag(now) else {
            return Whose::Gone;
        };
        let Some(at) = list.iter().position(|l| same(&l.tag, &tag)) else {
            return Whose::Gone;
        };
        if at == 0 {
            return Whose::Persons("it is the first of the list");
        }
        if now.chosen_first().is_some_and(|first| same(&first, &tip)) {
            return Whose::Persons("it is the chosen keyboard");
        }
        let written = written(&profile_key(&tag));
        if list[at].tips.is_empty() {
            if let Stage::Taking { at, .. } = self.stage {
                // No key at all, of a language still in the list: nobody but a call leaves that.
                if written.is_none() || at.is_ours(written) || self.written.is_ours(written) {
                    return Whose::Half;
                }
            }
        }
        if !matches!(&list[at].tips[..], [only] if same(only, &tip)) {
            return Whose::Persons("its keyboards are others");
        }
        if self.written.is_ours(written) {
            Whose::Ours
        } else {
            Whose::Persons("it was written after us")
        }
    }

    /// The person's list without ours.
    pub(crate) fn goal(&self, now: &Settings) -> Vec<Language> {
        let ours = self.tag(now);
        let mut list = now.languages();
        list.retain(|l| !ours.as_ref().is_some_and(|tag| same(tag, &l.tag)));
        list
    }

    /// Whether a place names our language: only looked at for one that was not there before.
    fn names_ours(&self, place: &Place, data: &Data, tag: Option<&str>) -> bool {
        let lang = format!("{:08x}", self.layout().lang());
        let mut parts = place.path.split('\\');
        if parts.any(|part| same(part, &format!("0x{lang}"))) {
            return true;
        }
        let key = tag.map(profile_key);
        let under = |key: &String| {
            let head = place.path.get(..key.len());
            head.is_some_and(|head| same(head, key))
                && matches!(place.path.as_bytes().get(key.len()), None | Some(b'\\'))
        };
        if key.as_ref().is_some_and(under) {
            return true;
        }
        // `Substitutes` names it by a value's name, the lists of languages by a value's text.
        let Some(name) = &place.value else {
            return false;
        };
        let is_list = [PRELOAD, ORDER_LANGUAGE]
            .iter()
            .any(|l| same(l, &place.path));
        place.path.starts_with(LAYOUTS) && !is_list && same(name, &lang)
            || is_list && data.texts().iter().any(|text| same(text, &lang))
    }

    /// Our changes that are still there, and how each goes back (`None`: it was not there); and the
    /// places somebody else changed meanwhile, which stay.
    pub(crate) fn undo(&self, now: &Settings) -> Undo {
        let after = self.after.as_ref().unwrap_or(&self.before);
        let tag = self.tag(now);
        let mut undo = Undo::default();
        let places = self.before.0.keys().chain(after.0.keys());
        let places: std::collections::BTreeSet<_> = places.chain(now.0.keys()).collect();
        for place in places {
            let was = self.before.0.get(place);
            let (put, is) = (after.0.get(place), now.0.get(place));
            if is == was {
                continue;
            }
            // The formats of dates and numbers lie beside the languages, the hotkeys that change them
            // beside the keyboards: no call of ours writes those.
            let formats = place.path.starts_with(LANGUAGES) && !place.path.starts_with(PROFILE);
            let keyboards = [PRELOAD, SUBSTITUTES].iter().any(|k| under(&place.path, k));
            let hotkeys = place.path.starts_with(LAYOUTS) && !keyboards;
            let ours = was != put && is == put && !formats && !hotkeys;
            let named = |data| was.is_none() && self.names_ours(place, data, tag.as_deref());
            if ours || is.is_some_and(named) {
                undo.back.push((place.clone(), was.cloned()));
            } else {
                undo.left.count(place);
            }
        }
        undo.back.sort_by_key(last_the_keys);
        undo
    }

    /// Read from disk, it is one this program wrote: only then is anything done by it.
    fn sound(&self) -> bool {
        let in_trees = |place: &Place| TREES.iter().any(|tree| under(&place.path, tree));
        let outside = |place: &Place| {
            OUTSIDE.iter().any(|(path, value)| match value {
                Some(_) => place.path == *path && place.value.as_deref() == *value,
                None => under(&place.path, path),
            })
        };
        let all =
            |settings: &Settings, there: &dyn Fn(&Place) -> bool| settings.0.keys().all(there);
        let is_tag = |tag: &str| {
            let plain = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
            !tag.is_empty() && tag.chars().all(plain)
        };
        let taking = match &self.stage {
            Stage::Taking {
                goal, outside: o, ..
            } => {
                goal.iter()
                    .all(|l| is_tag(&l.tag) && l.tips.iter().all(|tip| is_tip(tip)))
                    && all(o, &outside)
            }
            _ => true,
        };
        self.v == VERSION
            && table::get(self.layout()).is_some()
            && all(&self.before, &in_trees)
            && self
                .after
                .as_ref()
                .is_none_or(|after| all(after, &in_trees))
            && all(&self.outside, &outside)
            && self.tag.as_deref().is_none_or(is_tag)
            && taking
    }
}

/// Whether the display language of the next sign-in is one the person chose: not the head of the list,
/// which is what a call of ours writes.
fn persons_display(now: &Settings, is: &Settings) -> bool {
    let place = Place {
        path: DESKTOP.to_owned(),
        value: Some(DISPLAY.to_owned()),
    };
    let chosen =
        is.0.get(&place)
            .and_then(|data| data.texts().into_iter().next());
    let head = now.languages().into_iter().next();
    let is_head = |tag: &String| head.is_some_and(|head| same_language(&head.tag, tag));
    chosen.is_some_and(|chosen| !is_head(&chosen))
}

/// Whether two tags name one language, as the list has it and as Windows writes its display language:
/// `ru` and `ru-RU`, `zh-Hans-CN` and `zh-CN`. Two scripts are two languages.
pub(crate) fn same_language(a: &str, b: &str) -> bool {
    // Chinese is written with the region alone, too, which says the script.
    fn script(tag: &str) -> Option<&str> {
        tag.split('-').skip(1).find_map(|part| match part {
            "TW" | "HK" | "MO" => Some("Hant"),
            "CN" | "SG" => Some("Hans"),
            part => (part.len() == 4).then_some(part),
        })
    }
    let language = |tag: &str| tag.split('-').next().map(str::to_ascii_lowercase);
    let scripts = script(a).zip(script(b));
    language(a) == language(b) && scripts.is_none_or(|(a, b)| same(a, b))
}

/// `tree` itself or a key under it.
fn under(path: &str, tree: &str) -> bool {
    let rest = path.strip_prefix(tree);
    rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('\\'))
}

/// A keyboard as Windows names it: `0422:00020422`, or a text service's `0411:{…}{…}`.
fn is_tip(tip: &str) -> bool {
    let hex = |s: &str, len| s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit());
    let guid = |s: &str| {
        let parts: Vec<&str> = s.split('-').collect();
        parts.len() == 5
            && parts
                .iter()
                .zip([8, 4, 4, 4, 12])
                .all(|(p, len)| hex(p, len))
    };
    let Some((lang, rest)) = tip.split_once(':') else {
        return false;
    };
    let service = || {
        let inside = rest.strip_prefix('{')?.strip_suffix('}')?;
        let (a, b) = inside.split_once("}{")?;
        Some(guid(a) && guid(b))
    };
    hex(lang, 4) && (hex(rest, 8) || service() == Some(true))
}

/// How a place goes back; `None`: it is not to be there.
pub(crate) type Back = (Place, Option<Data>);

/// Values before the keys that hold them, the deepest key first.
fn last_the_keys((place, to): &Back) -> (bool, std::cmp::Reverse<usize>) {
    let key_goes = place.value.is_none() && to.is_none();
    (key_goes, std::cmp::Reverse(place.path.len()))
}

/// What makes `goal` of `is`.
pub(crate) fn made_of(is: &Settings, goal: &Settings) -> Vec<Back> {
    let places: std::collections::BTreeSet<_> = is.0.keys().chain(goal.0.keys()).collect();
    let other = places.into_iter().filter(|p| is.0.get(p) != goal.0.get(p));
    let mut back: Vec<Back> = other.map(|p| (p.clone(), goal.0.get(p).cloned())).collect();
    back.sort_by_key(last_the_keys);
    back
}

#[derive(Debug, Default)]
pub(crate) struct Undo {
    pub(crate) back: Vec<Back>,
    pub(crate) left: Differences,
}

/// Whose desktop and settings this process works with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct User {
    pub(crate) sid: String,
    pub(crate) sign_in: String,
    /// The desktop is this account's.
    pub(crate) desktop: bool,
}

/// What the disk has.
#[derive(Debug)]
pub(crate) enum Found {
    Nothing,
    Record(Box<Record>),
    /// Not a record of ours, or not readable: nothing is known of the settings.
    Unknown(&'static str),
}

/// The record's file; the tests' is in memory.
pub(crate) trait Store: Send {
    fn read(&mut self) -> Found;
    /// Whole and on the disk when it returns, or an error and the old one.
    fn write(&mut self, record: &Record) -> Result<(), String>;
    fn remove(&mut self) -> Result<(), String>;
}

pub(crate) struct File(pub(crate) PathBuf);

impl Store for File {
    fn read(&mut self) -> Found {
        let bytes = match std::fs::read(&self.0) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Found::Nothing,
            Err(e) => {
                tracing::debug!(kind = ?e.kind(), "the viewer's language: its record is not read");
                return Found::Unknown("unreadable");
            }
        };
        match serde_json::from_slice::<Record>(&bytes) {
            Ok(record) if record.sound() => Found::Record(Box::new(record)),
            _ => Found::Unknown("not a record of this version"),
        }
    }

    /// A failed flush stops it, unlike the run state's: without the record on the disk a crash would
    /// leave a language nobody takes away.
    fn write(&mut self, record: &Record) -> Result<(), String> {
        use std::io::Write as _;
        let bytes = serde_json::to_vec(record).map_err(|e| format!("not written down: {e}"))?;
        if let Some(dir) = self.0.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("no folder: {e}"))?;
        }
        let new = self.0.with_extension("new");
        let written = std::fs::File::create(&new).and_then(|mut file| {
            file.write_all(&bytes)?;
            file.sync_all()
        });
        let placed = written.and_then(|()| place(&new, &self.0));
        placed.map_err(|e| {
            // Said by the caller, who may have to wait with it.
            match std::fs::remove_file(&new) {
                Err(left) => format!(
                    "not on the disk: {e}; the half of it stays: {:?}",
                    left.kind()
                ),
                Ok(()) => format!("not on the disk: {e}"),
            }
        })
    }

    fn remove(&mut self) -> Result<(), String> {
        match std::fs::remove_file(&self.0) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("not removed: {e}")),
            _ => Ok(()),
        }
    }
}

/// `new` takes the place of `old`; back only when the change of names is on the disk too.
#[cfg(windows)]
fn place(new: &std::path::Path, old: &std::path::Path) -> std::io::Result<()> {
    use windows::core::HSTRING;
    use windows::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };
    let flags = MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH;
    // SAFETY: two live NUL-terminated paths.
    let moved = unsafe { MoveFileExW(&HSTRING::from(new), &HSTRING::from(old), flags) };
    moved.map_err(std::io::Error::from)
}

#[cfg(not(windows))]
fn place(new: &std::path::Path, old: &std::path::Path) -> std::io::Result<()> {
    std::fs::rename(new, old)
}
