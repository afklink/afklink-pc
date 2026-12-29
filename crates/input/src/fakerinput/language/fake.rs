//! A Windows of the keeper's own for the tests: the person's language settings and Windows' layout
//! list, which change on a call as measured (`InstallLayoutOrTip` taking away leaves the language's
//! order entries, and may leave the layout listed; every change of the list writes beside it, as on
//! Windows 10), a disk, a clock, and at any step a crash or the
//! person's hand.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use afklink_core::sync::lock;

use super::keeper::{Keeper, Windows};
use super::record::{same, Data, Found, Place, Record, Settings, Store, User};
use super::table::LayoutId;
use super::{Asker, Languages, Order};
use crate::fakerinput::typing::Hkl;

const PROFILE: &str = r"Control Panel\International\User Profile";
const REGION: &str = r"Control Panel\International";
const DESKTOP: &str = r"Control Panel\Desktop";
const WEB: &str = r"Software\Microsoft\Internet Explorer\International";
const PRELOAD: &str = r"Keyboard Layout\Preload";
const SUBSTITUTES: &str = r"Keyboard Layout\Substitutes";
const ORDER: &str = r"Software\Microsoft\CTF\SortOrder\Language";
const ITEMS: &str = r"Software\Microsoft\CTF\SortOrder\AssemblyItem";
const ASSEMBLIES: &str = r"Software\Microsoft\CTF\Assemblies";
/// After its call Windows lists a layout, and lists it no more, so much later: measured up to 48 and 18.
const LISTED_AFTER: Duration = Duration::from_millis(45);
const UNLISTED_AFTER: Duration = Duration::from_millis(18);

pub(crate) const RU: LayoutId = LayoutId(0x0000_0419);
pub(crate) const US: LayoutId = LayoutId(0x0000_0409);
pub(crate) const UK: LayoutId = LayoutId(0x0002_0422);
pub(crate) const BE: LayoutId = LayoutId(0x0000_0423);

/// A panic no hook speaks of.
struct Crash;

fn crash() -> ! {
    std::panic::resume_unwind(Box::new(Crash))
}

/// What happens at a step: a thing the keeper asks for, counted from one.
#[derive(Clone, Copy)]
pub(crate) enum Event {
    CrashBefore,
    CrashAfter,
    Hand(fn(&mut Pc)),
}

pub(crate) struct Pc {
    pub(crate) now: Instant,
    pub(crate) clock: u64,
    pub(crate) settings: Settings,
    /// [`super::record::OUTSIDE`].
    pub(crate) outside: Settings,
    pub(crate) listed: Vec<Hkl>,
    /// What a call has asked of the list and it does not show yet: from when, and whether it is there.
    late: Vec<(Instant, Hkl, bool)>,
    /// Windows' list cannot be read.
    pub(crate) list_unread: bool,
    pub(crate) carried: bool,
    pub(crate) notes: Vec<String>,
    /// What happens as the keeper asks for the notes: past its last look for work, before the clean-up.
    pub(crate) at_the_notes: Option<Box<dyn FnOnce() + Send>>,
    written: BTreeMap<String, u64>,
    pub(crate) user: User,
    /// The file.
    pub(crate) disk: Option<Vec<u8>>,
    pub(crate) disk_full: bool,
    /// Windows refuses to put, or to take away.
    pub(crate) no_put: bool,
    pub(crate) no_take: bool,
    /// So many calls more that take away leave the layout listed.
    pub(crate) traces: u32,
    /// The calls that take away so far, and the one of them that fails.
    takes: u32,
    pub(crate) failing_take: Option<u32>,
    /// The call that takes away loses the person's languages too, all but this many.
    pub(crate) loses: Option<usize>,
    /// Everything asked for that changes something, in order.
    pub(crate) done: Vec<&'static str>,
    pub(crate) steps: usize,
    pub(crate) at: Option<(usize, Event)>,
}

pub(crate) fn hkl(layout: LayoutId) -> Hkl {
    let lang = usize::from(layout.lang());
    Hkl(if layout.0 >> 16 == 0 {
        lang << 16 | lang
    } else {
        0xF0A8_0000 | lang
    })
}

fn tag(layout: LayoutId) -> String {
    match layout.lang() {
        0x0409 => "en-US".into(),
        0x0419 => "ru".into(),
        0x0422 => "uk".into(),
        0x0423 => "be".into(),
        lang => format!("x-{lang:04x}"),
    }
}

/// The display language Windows makes of a list's tag.
fn display(tag: &str) -> String {
    match tag {
        "ru" => "ru-RU".into(),
        "uk" => "uk-UA".into(),
        "be" => "be-BY".into(),
        whole => whole.into(),
    }
}

/// The list as a browser tells it: a language of a region's is followed by its own, and each has its
/// weight.
fn web(tags: &[String]) -> String {
    let mut all: Vec<&str> = Vec::new();
    for (i, tag) in tags.iter().enumerate() {
        all.push(tag);
        if let Some((language, _)) = tag.split_once('-') {
            let its = |t: &String| t.split('-').next() == Some(language);
            if !tags[i + 1..].iter().any(its) {
                all.push(language);
            }
        }
    }
    let n = all.len() as f64;
    let weigh = |(i, tag): (usize, &&str)| match i {
        0 => (*tag).to_owned(),
        _ => format!("{tag};q={:.1}", (n - i as f64) / n),
    };
    let all: Vec<String> = all.iter().enumerate().map(weigh).collect();
    all.join(",")
}

fn text(s: &str) -> Data {
    Data {
        kind: 1,
        bytes: s
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect(),
    }
}

fn number(n: u32) -> Data {
    Data {
        kind: 4,
        bytes: n.to_le_bytes().to_vec(),
    }
}

fn parse(tip: &str) -> LayoutId {
    LayoutId(u32::from_str_radix(tip.split(':').nth(1).unwrap(), 16).unwrap())
}

impl Pc {
    /// The person's languages, Russian first and English.
    pub(crate) fn new(now: Instant, person: &[LayoutId]) -> Self {
        let mut pc = Self {
            now,
            clock: 1_000_000_000,
            settings: Settings::default(),
            outside: Settings::default(),
            listed: Vec::new(),
            late: Vec::new(),
            list_unread: false,
            carried: false,
            notes: Vec::new(),
            at_the_notes: None,
            written: BTreeMap::new(),
            user: User {
                sid: "S-1-5-21-1".into(),
                sign_in: "1:100".into(),
                desktop: true,
            },
            disk: None,
            disk_full: false,
            no_put: false,
            no_take: false,
            traces: 0,
            takes: 0,
            failing_take: None,
            loses: None,
            done: Vec::new(),
            steps: 0,
            at: None,
        };
        for &layout in person {
            pc.put(layout);
        }
        pc.assemblies_of_the_first();
        pc.set(REGION, Some("sShortDate"), Some(text("dd.MM.yyyy")));
        // Settled long ago: what waits for a sign-in is gone.
        pc.outside = Settings::default();
        pc.set_outside(WEB, Some("AcceptLanguage"), text("ru,en-US;q=0.7,en;q=0.3"));
        pc
    }

    fn set_outside(&mut self, path: &str, value: Option<&str>, data: Data) {
        let place = Place {
            path: path.to_owned(),
            value: value.map(str::to_owned),
        };
        self.outside.0.insert(place, data);
    }

    /// What Windows makes of a new list beside it.
    fn write_beside(&mut self, tags: &[String]) {
        let Some(first) = tags.first() else { return };
        let first = display(first);
        let name = "PreferredUILanguagesPending";
        let waits = Place {
            path: DESKTOP.to_owned(),
            value: Some(name.to_owned()),
        };
        // The interface is Russian; another that waited already is one of before too.
        let mut previous = vec!["ru".to_owned()];
        if first == "en-US" && self.outside.0.contains_key(&waits) {
            previous.insert(0, first.clone());
        }
        let previous = Data::many(&previous);
        self.set_outside(DESKTOP, Some("PreviousPreferredUILanguages"), previous);
        self.set_outside(DESKTOP, Some(name), text(&first));
        // English has no other to fall back to.
        if first != "en-US" {
            let pending = format!(r"{DESKTOP}\LanguageConfigurationPending");
            self.set_outside(&pending, None, Data::KEY);
            self.set_outside(&pending, Some(&first), text("en-US"));
        }
        self.set_outside(WEB, Some("AcceptLanguage"), text(&web(tags)));
    }

    /// The person chooses another format of dates.
    pub(crate) fn person_formats(&mut self) {
        self.set(REGION, Some("sShortDate"), Some(text("yyyy-MM-dd")));
    }

    fn set(&mut self, path: &str, value: Option<&str>, data: Option<Data>) {
        let place = Place {
            path: path.to_owned(),
            value: value.map(str::to_owned),
        };
        match data {
            Some(data) => {
                let key = Place {
                    path: path.to_owned(),
                    value: None,
                };
                self.settings.0.entry(key).or_insert(Data::KEY);
                self.settings.0.insert(place, data);
            }
            None => {
                self.settings.0.remove(&place);
            }
        }
        self.written.insert(path.to_lowercase(), self.clock);
    }

    /// The person chooses other hotkeys for the languages.
    pub(crate) fn person_hotkeys(&mut self) {
        let hotkeys = r"Keyboard Layout\Toggle";
        self.set(hotkeys, Some("Language Hotkey"), Some(text("3")));
    }

    /// The person chooses the display language of the next sign-in.
    pub(crate) fn person_displays(&mut self, tag: &str) {
        let name = Some("PreferredUILanguagesPending");
        self.set_outside(DESKTOP, name, text(tag));
    }

    /// The call that takes `layout` away, cut short between the language's key and the list.
    pub(crate) fn half_take(&mut self, layout: LayoutId, key_too: bool) {
        let key = format!(r"{PROFILE}\{}", tag(layout));
        if key_too {
            self.drop_key(&key);
            self.written.remove(&key.to_lowercase());
        } else {
            self.set(&key, Some(&layout.tip()), None);
        }
    }

    fn drop_key(&mut self, path: &str) {
        self.settings.0.retain(|p, _| p.path != path);
    }

    pub(crate) fn languages(&self) -> Vec<(String, Vec<String>)> {
        let list = self.settings.languages().into_iter();
        list.map(|l| (l.tag, l.tips)).collect()
    }

    /// The list as Windows writes it whole, the lists that follow it too.
    pub(crate) fn write_list(&mut self, list: &[(String, Vec<String>)]) {
        for (tag, _) in self.languages() {
            if !list.iter().any(|(t, _)| *t == tag) {
                self.drop_key(&format!(r"{PROFILE}\{tag}"));
            }
        }
        for (tag, tips) in list {
            let was = self.languages().into_iter().find(|(t, _)| t == tag);
            if was.is_some_and(|(_, was)| was == *tips) {
                continue;
            }
            let key = format!(r"{PROFILE}\{tag}");
            self.drop_key(&key);
            for (i, tip) in tips.iter().enumerate() {
                self.set(&key, Some(tip), Some(number(i as u32 + 1)));
            }
        }
        let tags: Vec<String> = list.iter().map(|(tag, _)| tag.clone()).collect();
        self.set(PROFILE, Some("Languages"), Some(Data::many(&tags)));
        self.write_beside(&tags);
        for path in [PRELOAD, SUBSTITUTES, ORDER] {
            self.drop_key(path);
            self.settings.0.insert(
                Place {
                    path: path.to_owned(),
                    value: None,
                },
                Data::KEY,
            );
        }
        let tips = list.iter().flat_map(|(_, tips)| tips);
        for (i, layout) in tips.map(|tip| parse(tip)).enumerate() {
            let lang = format!("{:08x}", layout.lang());
            self.set(PRELOAD, Some(&(i + 1).to_string()), Some(text(&lang)));
            self.set(ORDER, Some(&format!("{i:08}")), Some(text(&lang)));
            if layout.0 != u32::from(layout.lang()) {
                let klid = format!("{:08x}", layout.0);
                self.set(SUBSTITUTES, Some(&lang), Some(text(&klid)));
            }
        }
    }

    /// The first language's keyboard, which Windows writes anew with any call of ours, of a language
    /// that was first before too.
    pub(crate) fn assemblies(&mut self, first: LayoutId) {
        self.settings
            .0
            .retain(|p, _| !p.path.starts_with(ASSEMBLIES));
        let key = format!(r"{ASSEMBLIES}\0x{:08x}", first.lang());
        let under = format!(r"{key}\{{34745C63}}");
        for path in [ASSEMBLIES, &key] {
            let place = Place {
                path: path.to_owned(),
                value: None,
            };
            self.settings.0.insert(place, Data::KEY);
        }
        self.set(&under, Some("Default"), Some(text("{0}")));
        self.set(&under, Some("Profile"), Some(text("{0}")));
        let keyboard = number(hkl(first).0 as u32);
        self.set(&under, Some("KeyboardLayout"), Some(keyboard));
    }

    fn assemblies_of_the_first(&mut self) {
        let first = self.languages().into_iter().next();
        if let Some(tip) = first.and_then(|(_, tips)| tips.into_iter().next()) {
            self.assemblies(parse(&tip));
        }
    }

    /// The list shows what was asked of it by now.
    fn list_settles(&mut self, now: Instant) {
        let (due, late) = self.late.drain(..).partition(|(at, ..)| *at <= now);
        self.late = late;
        let due: Vec<(Instant, Hkl, bool)> = due;
        for (_, layout, there) in due {
            self.listed.retain(|&h| h != layout);
            if there {
                self.listed.push(layout);
            }
        }
    }

    /// Time enough for the list to show whatever was asked of it.
    pub(crate) fn list_is_through(&mut self) {
        self.list_settles(self.now + LISTED_AFTER);
    }

    /// `InstallLayoutOrTip(tip, 0)`, or the person in the settings.
    pub(crate) fn put(&mut self, layout: LayoutId) {
        let mut list = self.languages();
        let (tag, tip) = (tag(layout), layout.tip());
        match list.iter_mut().find(|(t, _)| *t == tag) {
            Some((_, tips)) if tips.iter().any(|t| same(t, &tip)) => {}
            Some((_, tips)) => tips.push(tip),
            None => list.push((tag, vec![tip])),
        }
        self.write_list(&list);
        let item = format!(r"{ITEMS}\0x{:08x}\{{34745C63}}\00000000", layout.lang());
        for path in item.match_indices('\\').map(|(i, _)| &item[..i]) {
            let key = Place {
                path: path.to_owned(),
                value: None,
            };
            if path.starts_with(ITEMS) {
                self.settings.0.entry(key).or_insert(Data::KEY);
            }
        }
        for (name, data) in [("CLSID", text("{0}")), ("Profile", text("{0}"))] {
            self.set(&item, Some(name), Some(data));
        }
        self.set(
            &item,
            Some("KeyboardLayout"),
            Some(number(hkl(layout).0 as u32)),
        );
        if !self.listed.contains(&hkl(layout)) {
            self.listed.push(hkl(layout));
        }
    }

    /// `InstallLayoutOrTip(tip, 1)`.
    fn take(&mut self, layout: LayoutId) {
        let mut list = self.languages();
        for (_, tips) in &mut list {
            tips.retain(|tip| !same(tip, &layout.tip()));
        }
        list.retain(|(_, tips)| !tips.is_empty());
        if let Some(left) = self.loses.take() {
            list.truncate(left);
        }
        self.write_list(&list);
        if self.traces > 0 {
            self.traces -= 1;
        } else {
            self.listed.retain(|&h| h != hkl(layout));
        }
    }

    /// The call, and the list a moment later.
    fn calls(&mut self, call: impl FnOnce(&mut Self)) {
        self.list_is_through();
        let was = self.listed.clone();
        call(self);
        self.assemblies_of_the_first();
        let is = std::mem::replace(&mut self.listed, was.clone());
        let (listed, unlisted) = (self.now + LISTED_AFTER, self.now + UNLISTED_AFTER);
        let new = is.iter().filter(|h| !was.contains(h));
        self.late.extend(new.map(|&h| (listed, h, true)));
        let gone = was.iter().filter(|h| !is.contains(h));
        self.late.extend(gone.map(|&h| (unlisted, h, false)));
    }

    /// The person takes a language out of the list in the settings; its order entries go too.
    pub(crate) fn person_removes(&mut self, layout: LayoutId) {
        let mut list = self.languages();
        list.retain(|(t, _)| *t != tag(layout));
        self.write_list(&list);
        let item = format!(r"{ITEMS}\0x{:08x}", layout.lang());
        self.settings.0.retain(|p, _| !p.path.starts_with(&item));
        self.listed.retain(|h| h.lang() != layout.lang());
    }

    /// The person puts a language at the head of the list.
    pub(crate) fn person_prefers(&mut self, layout: LayoutId) {
        let mut list = self.languages();
        list.sort_by_key(|(t, _)| *t != tag(layout));
        self.write_list(&list);
    }

    /// Signed out and in, or started again: the list is made of the settings.
    pub(crate) fn sign_in_again(&mut self) {
        self.user.sign_in.push('1');
        self.late.clear();
        let tips = self.languages().into_iter().flat_map(|(_, tips)| tips);
        self.listed = tips.map(|tip| hkl(parse(&tip))).collect();
    }

    pub(crate) fn is_listed(&self, layout: LayoutId) -> bool {
        self.listed.iter().any(|h| h.lang() == layout.lang())
    }

    pub(crate) fn has(&self, layout: LayoutId) -> bool {
        self.languages().iter().any(|(t, _)| *t == tag(layout))
    }
}

/// The keeper's Windows and disk: every call looks that the shared state is not locked meanwhile.
#[derive(Clone)]
pub(crate) struct Fake {
    pub(crate) pc: Arc<Mutex<Pc>>,
    pub(crate) languages: Arc<Languages>,
}

impl Fake {
    pub(crate) fn pc(&self) -> MutexGuard<'_, Pc> {
        self.pc
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// One thing asked for, `what` when it changes something.
    fn asked<T>(&mut self, what: Option<&'static str>, act: impl FnOnce(&mut Pc) -> T) -> T {
        assert!(
            self.languages.cell.try_lock().is_ok(),
            "Windows is asked under the lock"
        );
        let mut pc = self.pc();
        pc.steps += 1;
        pc.clock += 10_000;
        let now = pc.now;
        pc.list_settles(now);
        let step = pc.steps;
        let event = pc.at.filter(|(at, _)| *at == step).map(|(_, event)| event);
        match event {
            Some(Event::CrashBefore) => {
                drop(pc);
                crash()
            }
            Some(Event::Hand(hand)) => {
                pc.clock += 100_000_000;
                hand(&mut pc);
            }
            _ => {}
        }
        pc.done.extend(what);
        let answer = act(&mut pc);
        drop(pc);
        if matches!(event, Some(Event::CrashAfter)) {
            crash()
        }
        answer
    }
}

impl Windows for Fake {
    fn install(&mut self, layout: LayoutId, put: bool) -> Result<(), String> {
        self.asked(Some(if put { "put" } else { "take" }), |pc| {
            if put && pc.no_put || !put && pc.no_take {
                return Err("refused".to_owned());
            }
            pc.now += Duration::from_millis(40);
            if put {
                pc.calls(|pc| pc.put(layout));
                return Ok(());
            }
            pc.takes += 1;
            if pc.failing_take == Some(pc.takes) {
                return Err("refused".to_owned());
            }
            pc.calls(|pc| pc.take(layout));
            Ok(())
        })
    }

    fn install_again(&mut self, tip: &str) -> Result<(), String> {
        self.asked(Some("put again"), |pc| {
            pc.calls(|pc| pc.put(parse(tip)));
            Ok(())
        })
    }

    fn settings(&mut self) -> Result<Settings, String> {
        self.asked(None, |pc| Ok(pc.settings.clone()))
    }

    fn outside(&mut self) -> Result<Settings, String> {
        self.asked(None, |pc| Ok(pc.outside.clone()))
    }

    fn set(&mut self, place: &Place, data: Option<&Data>) -> Result<(), String> {
        let beside = place.path.starts_with(DESKTOP) || place.path == WEB;
        self.asked(Some(if beside { "beside" } else { "set" }), |pc| {
            if beside {
                match data {
                    Some(data) => pc.outside.0.insert(place.clone(), data.clone()),
                    None => pc.outside.0.remove(place),
                };
                return Ok(());
            }
            match (&place.value, data) {
                (Some(name), data) => pc.set(&place.path, Some(name), data.cloned()),
                (None, Some(_)) => {
                    pc.settings.0.insert(place.clone(), Data::KEY);
                }
                (None, None) => {
                    let inside = format!(r"{}\", place.path);
                    let empty = !pc.settings.0.keys().any(|p| {
                        p.path.starts_with(&inside) || p.path == place.path && p.value.is_some()
                    });
                    if empty {
                        pc.settings.0.remove(place);
                    }
                }
            }
            Ok(())
        })
    }

    fn written(&mut self, key: &str) -> Option<u64> {
        self.asked(None, |pc| pc.written.get(&key.to_lowercase()).copied())
    }

    fn clock(&mut self) -> u64 {
        self.pc().clock
    }

    fn listed(&mut self) -> Result<Vec<Hkl>, String> {
        self.asked(None, |pc| match pc.list_unread {
            true => Err("unread".to_owned()),
            false => Ok(pc.listed.clone()),
        })
    }

    fn carried(&mut self) -> bool {
        self.pc().carried
    }

    fn notes(&mut self) -> Vec<String> {
        let happens = self.pc().at_the_notes.take();
        if let Some(happens) = happens {
            happens();
        }
        std::mem::take(&mut self.pc().notes)
    }

    fn user(&mut self) -> Result<User, String> {
        self.asked(None, |pc| Ok(pc.user.clone()))
    }

    fn now(&mut self) -> Instant {
        self.pc().now
    }

    fn pause(&mut self, duration: Duration) {
        assert!(
            self.languages.cell.try_lock().is_ok(),
            "a wait under the lock"
        );
        // Tenfold: a crash at each of the looks of one wait is the same crash.
        self.pc().now += 10 * duration;
    }
}

impl Store for Fake {
    fn read(&mut self) -> Found {
        self.asked(None, |pc| match &pc.disk {
            None => Found::Nothing,
            Some(bytes) => match serde_json::from_slice::<Record>(bytes) {
                Ok(record) => Found::Record(Box::new(record)),
                Err(_) => Found::Unknown("not a record"),
            },
        })
    }

    fn write(&mut self, record: &Record) -> Result<(), String> {
        self.asked(Some("record"), |pc| {
            if pc.disk_full {
                return Err("full".to_owned());
            }
            pc.disk = Some(serde_json::to_vec(record).unwrap());
            Ok(())
        })
    }

    fn remove(&mut self) -> Result<(), String> {
        self.asked(Some("forget"), |pc| {
            pc.disk = None;
            Ok(())
        })
    }
}

/// The program with its keeper, stepped by hand.
pub(crate) struct Program {
    pub(crate) languages: Arc<Languages>,
    keeper: Option<Keeper<Fake, Fake>>,
}

impl Program {
    /// The program starts on that PC. `None`: it crashed before it was up.
    pub(crate) fn start(pc: &Arc<Mutex<Pc>>) -> Self {
        // Whatever was asked of Windows before has come by now.
        lock(pc).list_is_through();
        let languages = Arc::<Languages>::default();
        languages.kept(Ok(()), Box::new(|| {}));
        let fake = Fake {
            pc: Arc::clone(pc),
            languages: Arc::clone(&languages),
        };
        let keeper = Keeper::new(fake.clone(), fake.clone(), Arc::clone(&languages));
        let mut program = Self {
            languages,
            keeper: Some(keeper),
        };
        program.run(|keeper| {
            keeper.begin();
            keeper.step();
        });
        program
    }

    /// The keeper works, unless a crash took the program: false.
    pub(crate) fn run(&mut self, work: impl FnOnce(&mut Keeper<Fake, Fake>)) -> bool {
        let Some(mut keeper) = self.keeper.take() else {
            return false;
        };
        let worked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            work(&mut keeper);
            keeper
        }));
        match worked {
            Ok(keeper) => self.keeper = Some(keeper),
            Err(why) if why.is::<Crash>() => {}
            Err(why) => std::panic::resume_unwind(why),
        }
        self.keeper.is_some()
    }

    /// Everything due now; when to come again.
    pub(crate) fn step(&mut self) -> Option<Instant> {
        let mut due = None;
        self.run(|keeper| due = keeper.step());
        due
    }

    /// Order a language and let it come: the order's number.
    pub(crate) fn order(&mut self, layout: LayoutId) -> u64 {
        let id = self.languages.order(layout, Asker::Owner).unwrap();
        self.step();
        id
    }

    /// The last viewer leaves.
    pub(crate) fn end(&mut self) -> Option<Instant> {
        self.languages.end(None);
        self.step()
    }

    pub(crate) fn an_order(&self, layout: LayoutId) -> Order {
        Order {
            id: 1,
            connection: self.languages.connection(),
            layout,
            guest: false,
        }
    }
}
