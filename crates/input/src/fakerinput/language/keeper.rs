//! Puts a language and takes it away, one thing at a time, on a thread of its own.
//!
//! | on the disk when the program starts | done |
//! |---|---|
//! | [`Stage::Putting`] | every trace that was not there before and names the language goes, unless the person made it theirs |
//! | [`Stage::Stands`] | the same |
//! | [`Stage::Taking`] | languages of the person's lost by the crash come back; then the same |
//! | any of these, the language gone, the same sign-in | what may be left of it in Windows' memory is mended |
//! | [`Stage::Taken`], the same sign-in | a trace in Windows' memory is mended |
//! | [`Stage::Taken`], a later one | still there (the power went before the registry was written): it goes; else the record does |
//! | not a record, or another account's | nothing is touched, and nothing put |
//!
//! Putting is `InstallLayoutOrTip`, taking away its other flag; what that leaves behind goes back by the
//! two readings of the settings ([`Record::undo`]), and what each call writes beside the languages
//! ([`super::record::OUTSIDE`]) goes back right after it: a sign-in in between would change the language
//! of Windows itself. A layout still listed after it is mended by putting it and taking it away once
//! more. The person's changes stay, and a language the person made something of is the person's. Between
//! the last reading and the call is a moment in which a change goes unseen: Windows has no «take away if
//! nothing changed».
//!
//! Nothing is asked of Windows before the record says so on the disk, the taking away as well: cut short
//! inside it, only the record knows which languages are lost.

use std::sync::Arc;
use std::time::{Duration, Instant};

use super::record::{
    made_of, profile_key, same, Back, Data, Found, Language, Place, Record, Settings, Stage, Store,
    User, Whose, Written,
};
use super::table::LayoutId;
use super::{Languages, NotPut, Order, Standing, Task};
use crate::fakerinput::typing::Hkl;

/// How long a layout is waited for in Windows' list, or out of it. Measured: 1–92 ms.
const LISTED_WITHIN: Duration = Duration::from_millis(600);
const LIST_POLL: Duration = Duration::from_millis(5);
/// When a failed clean-up is tried again, after each failure; then with the next connection and start.
pub(crate) const RETRIES: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(5),
    Duration::from_secs(30),
];
/// How often the clean-up begins anew because the list changed under it.
const READINGS: u32 = 5;
/// Lines kept for the connection's end.
const MOST_UNSAID: usize = 16;

/// What the keeper asks of Windows. Errors carry codes, never names: names are the person's languages.
pub(crate) trait Windows: Send {
    /// `InstallLayoutOrTip`: put, or taken away.
    fn install(&mut self, layout: LayoutId, put: bool) -> Result<(), String>;
    /// A keyboard of the person's, as the settings name it, put back.
    fn install_again(&mut self, tip: &str) -> Result<(), String>;
    fn settings(&mut self) -> Result<Settings, String>;
    /// What there is of [`super::record::OUTSIDE`].
    fn outside(&mut self) -> Result<Settings, String>;
    /// `None` deletes: a value, or a key that is empty.
    fn set(&mut self, place: &Place, data: Option<&Data>) -> Result<(), String>;
    /// When a key was last written, FILETIME.
    fn written(&mut self, key: &str) -> Option<u64>;
    /// The same clock now.
    fn clock(&mut self) -> u64;
    /// The layouts in Windows' list. An error is not an empty list: nothing is known then.
    fn listed(&mut self) -> Result<Vec<Hkl>, String>;
    fn user(&mut self) -> Result<User, String>;
    /// Windows carries the person's language settings to their other PCs.
    fn carried(&mut self) -> bool;
    /// What went wrong and changed nothing, since last asked: said when no keys come.
    fn notes(&mut self) -> Vec<String>;
    fn now(&mut self) -> Instant;
    /// Wait on the keeper's thread, its messages served.
    fn pause(&mut self, duration: Duration);
}

/// What came of taking one away.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Taken {
    Clean,
    Persons,
}

pub(crate) struct Keeper<W, S> {
    pub(crate) windows: W,
    pub(crate) store: S,
    languages: Arc<Languages>,
    /// What may be on the PC, by the record or by the last thing done; `None`: nothing.
    record: Option<Record>,
    /// The connection it was put for; `None`: left from an earlier program.
    of: Option<u64>,
    /// The record is an earlier program's, cut short: what is in Windows' memory is not known.
    unsure: bool,
    /// Tried once more because the program leaves.
    last_try: bool,
    /// The clean-ups that failed, when the next one is, and the connection the last one was made in.
    failed: usize,
    again_at: Option<Instant>,
    tried_in: u64,
    /// Lines of what was done while keys were coming.
    unsaid: Vec<(bool, String)>,
}

impl<W: Windows, S: Store> Keeper<W, S> {
    pub(crate) fn new(windows: W, store: S, languages: Arc<Languages>) -> Self {
        Self {
            windows,
            store,
            languages,
            record: None,
            of: None,
            unsure: false,
            last_try: false,
            failed: 0,
            again_at: None,
            tried_in: 0,
            unsaid: Vec::new(),
        }
    }

    fn say(&mut self, warn: bool, line: String) {
        if !self.languages.typed_into() {
            emit(warn, &line);
        } else if self.unsaid.len() < MOST_UNSAID {
            self.unsaid.push((warn, line));
        }
    }

    fn say_the_rest(&mut self) {
        for note in self.windows.notes() {
            self.say(false, note);
        }
        if !self.languages.typed_into() {
            for (warn, line) in std::mem::take(&mut self.unsaid) {
                emit(warn, &line);
            }
        }
    }

    /// The program starts: what an earlier one left.
    pub(crate) fn begin(&mut self) {
        let record = match self.store.read() {
            Found::Nothing => {
                tracing::debug!("the viewer's language: nothing left from before");
                return;
            }
            Found::Unknown(why) => return self.block(why),
            Found::Record(record) => *record,
        };
        let user = match self.windows.user() {
            Ok(user) => user,
            Err(why) => return self.block(&why),
        };
        if user.sid != record.sid {
            return self.block("another account's");
        }
        let stage = match record.stage {
            Stage::Putting => "being put",
            Stage::Stands => "standing",
            Stage::Taking { .. } => "being taken away",
            Stage::Taken => "taken away",
        };
        let same_sign_in = user.sign_in == record.sign_in;
        self.say(
            false,
            format!("an earlier run left a record: {stage}, the same sign-in: {same_sign_in}"),
        );
        if record.stage == Stage::Taken {
            self.look_again(record, same_sign_in);
        } else {
            self.unsure = same_sign_in;
            self.keep(Some(record));
        }
    }

    fn block(&mut self, why: &str) {
        self.languages.forbid(NotPut::Record);
        tracing::warn!(
            why,
            "the viewer's language: the record on the disk says nothing sure: the settings are not \
             touched, and no language is put"
        );
    }

    /// One recorded as taken away.
    fn look_again(&mut self, record: Record, same_sign_in: bool) {
        let settings = match self.windows.settings() {
            Ok(settings) => settings,
            Err(why) => {
                self.say(true, format!("the settings are not read: {why}"));
                return self.keep(Some(record));
            }
        };
        let whose = record.whose(&settings, |key| self.windows.written(key));
        // Not known counts as there: it is looked for again.
        let trace = same_sign_in && self.is_listed(record.layout()) != Ok(false);
        match whose {
            Whose::Ours | Whose::Half => self.keep(Some(record)),
            Whose::Gone if trace => self.keep(Some(record)),
            // It is on the disk until the next sign-in.
            Whose::Gone if same_sign_in => {}
            Whose::Gone => self.forget(),
            Whose::Persons(why) => {
                self.say(false, format!("the person added it since, it stays: {why}"));
                self.forget();
            }
        }
    }

    /// `record` is what may be on the PC.
    fn keep(&mut self, record: Option<Record>) {
        self.languages.note_open(record.is_some());
        self.record = record;
        (self.failed, self.again_at) = (0, None);
    }

    fn forget(&mut self) {
        if let Err(why) = self.store.remove() {
            self.say(false, format!("the closed record stays: {why}"));
        }
    }

    fn is_listed(&mut self, layout: LayoutId) -> Result<bool, String> {
        let listed = self.windows.listed()?;
        Ok(listed.iter().any(|hkl| hkl.lang() == layout.lang()))
    }

    /// Everything there is to do now; when to look again, if anything waits.
    pub(crate) fn step(&mut self) -> Option<Instant> {
        while let Some(task) = self.languages.next() {
            match task {
                Task::Farewell(farewell) => {
                    farewell();
                    self.languages.driver_back();
                }
                Task::Put(order) => {
                    let started = self.windows.now();
                    let answer = self.put(order);
                    let took = self.windows.now().saturating_duration_since(started);
                    let line = match answer {
                        Ok(_) => format!("put in {} ms", took.as_millis()),
                        Err(why) => format!("not put in {} ms: {why:?}", took.as_millis()),
                    };
                    self.say(matches!(answer, Err(NotPut::Failed)), line);
                    self.languages.answered(order, answer);
                }
            }
        }
        self.say_the_rest();
        self.record.as_ref()?;
        // A farewell that came since the last look above has woken this thread for another.
        if self.of.is_some_and(|of| self.languages.stays(of)) {
            return None;
        }
        self.clean()
    }

    /// What is on the PC goes, or is tried again later.
    fn clean(&mut self) -> Option<Instant> {
        let now = self.windows.now();
        let connection = self.languages.connection();
        let leaving = self.languages.leaving();
        if leaving && self.last_try {
            return None;
        }
        self.last_try = leaving;
        // Tried enough, a new connection is a new try.
        if self.failed > RETRIES.len() && connection == self.tried_in && !leaving {
            return None;
        }
        if let Some(at) = self.again_at.filter(|at| *at > now && !leaving) {
            return Some(at);
        }
        self.tried_in = connection;
        let attempt = self.failed + 1;
        let why = match self.take() {
            Ok(Taken::Clean) => return None,
            Ok(Taken::Persons) => {
                self.languages.note_persons();
                return None;
            }
            Err(why) => why,
        };
        self.say(true, format!("not taken away, attempt {attempt}: {why}"));
        let pause = RETRIES.get(self.failed).copied();
        self.failed += 1;
        if pause.is_none() && self.failed == RETRIES.len() + 1 {
            self.languages.note_left();
        }
        if leaving {
            // Nobody need wait for it any longer: the next start takes it away.
            self.languages.note_given_up();
        }
        self.again_at = pause.map(|pause| self.windows.now() + pause);
        self.again_at
    }

    fn put(&mut self, order: Order) -> Result<Standing, NotPut> {
        self.languages.allowed()?;
        if self.record.is_some() {
            // One replaces another.
            match self.take() {
                Ok(Taken::Clean) => {}
                Ok(Taken::Persons) => self.languages.note_persons(),
                Err(why) => {
                    self.say(true, format!("not taken away for another: {why}"));
                    return Err(NotPut::Record);
                }
            }
        }
        let layout = order.layout;
        let user = self.windows.user().map_err(|why| self.failed_to(&why))?;
        if !user.desktop {
            return Err(NotPut::OtherUser);
        }
        let before = self
            .windows
            .settings()
            .map_err(|why| self.failed_to(&why))?;
        if before.languages().is_empty() {
            // Ours would be the first of the list, and be taken for the person's.
            return Err(self.failed_to("the person's list of languages is empty"));
        }
        let listed = self.windows.listed().map_err(|why| self.failed_to(&why))?;
        let outside = self.windows.outside().map_err(|why| self.failed_to(&why))?;
        let lang = format!("{:04x}:", layout.lang());
        let has = |l: &Language| {
            l.tips.iter().any(|tip| {
                tip.get(..lang.len())
                    .is_some_and(|start| same(start, &lang))
            })
        };
        if before.languages().iter().any(has) || listed.iter().any(|h| h.lang() == layout.lang()) {
            return Err(NotPut::NoLayout);
        }
        let clock = self.windows.clock();
        let mut record = Record::new(&user, layout, before, outside, clock);
        if let Err(why) = self.store.write(&record) {
            self.failed_to(&why);
            return Err(NotPut::Record);
        }
        if !self.languages.goes_on(order.connection) || self.languages.leaving() {
            self.forget();
            return Err(NotPut::Ended);
        }
        self.keep(Some(record.clone()));
        (self.of, self.unsure) = (Some(order.connection), false);
        let put = self.put_and_look(layout, &listed, &mut record);
        // With what is known of it now, whatever came of it.
        self.record = Some(record.clone());
        match put.and_then(|hkl| self.store.write(&record).map(|()| hkl)) {
            Ok(hkl) => {
                if self.windows.carried() {
                    self.languages.note_carried(order.connection);
                }
                return Ok(Standing { layout, hkl });
            }
            Err(why) => self.failed_to(&why),
        };
        // Not what was asked for, or not on the disk: it goes at once.
        self.of = None;
        match self.take() {
            Ok(Taken::Clean) => {}
            Ok(Taken::Persons) => self.languages.note_persons(),
            Err(why) => self.say(true, format!("not taken away at once: {why}")),
        }
        Err(NotPut::Failed)
    }

    fn failed_to(&mut self, why: &str) -> NotPut {
        self.say(true, why.to_owned());
        NotPut::Failed
    }

    /// Windows is asked, and exactly this language with this one keyboard came of it: `record` stands
    /// then.
    fn put_and_look(
        &mut self,
        layout: LayoutId,
        listed: &[Hkl],
        record: &mut Record,
    ) -> Result<Hkl, String> {
        let asked = self.windows.install(layout, true);
        record.written.answered(self.windows.clock());
        asked?;
        let hkl = self.wait_listed(|list| {
            let mut new = list.iter().filter(|hkl| !listed.contains(hkl));
            new.find(|hkl| hkl.lang() == layout.lang()).copied()
        })?;
        let hkl = hkl.ok_or("the layout is not in Windows' list")?;
        let after = self.windows.settings()?;
        let tag = record.tag(&after).ok_or("another language came of it")?;
        // At once, or an edit of the person's in between would go with it.
        let beside = match record.persons_are_as_before(&after) {
            true => self.outside_back(&record.outside)?,
            false => 0,
        };
        let written = self.windows.written(&profile_key(&tag));
        let written = written.ok_or("its key is not there")?;
        let changed = record.before.differs(&after);
        self.say(
            false,
            format!(
                "settings changed by it: {changed:?}, beside them and put back at once: {beside}"
            ),
        );
        record.stands(after, tag, written);
        Ok(hkl)
    }

    /// What a call of ours wrote beside the languages goes back to `goal`: how many places.
    fn outside_back(&mut self, goal: &Settings) -> Result<usize, String> {
        let back = made_of(&self.windows.outside()?, goal);
        self.set_all(&back)
    }

    fn set_all(&mut self, back: &[Back]) -> Result<usize, String> {
        for (place, was) in back {
            self.windows.set(place, was.as_ref())?;
        }
        Ok(back.len())
    }

    /// `None`: not in time. An error: the list cannot be read to the end of it.
    fn wait_listed<T>(
        &mut self,
        mut look: impl FnMut(&[Hkl]) -> Option<T>,
    ) -> Result<Option<T>, String> {
        let until = self.windows.now() + LISTED_WITHIN;
        loop {
            let list = self.windows.listed();
            if let Some(found) = list.as_ref().ok().and_then(|list| look(list)) {
                return Ok(Some(found));
            }
            if self.windows.now() >= until {
                return list.map(|_| None);
            }
            self.windows.pause(LIST_POLL);
        }
    }

    fn wait_unlisted(&mut self, layout: LayoutId) -> Result<bool, String> {
        let gone = self.wait_listed(|list| {
            let there = list.iter().any(|hkl| hkl.lang() == layout.lang());
            (!there).then_some(())
        });
        Ok(gone?.is_some())
    }

    /// Our language goes, the person's settings as they were but for what the person changed.
    fn take(&mut self) -> Result<Taken, String> {
        let Some(mut record) = self.record.clone() else {
            return Ok(Taken::Clean);
        };
        let started = self.windows.now();
        self.bring_back_lost(&mut record)?;
        let mut goal = Vec::new();
        let (mut called, mut half) = (false, false);
        for reading in 1.. {
            let settings = self.windows.settings()?;
            let whose = record.whose(&settings, |key| self.windows.written(key));
            if let Whose::Persons(why) = whose {
                return Ok(self.leave_it(why));
            }
            half = whose == Whose::Half;
            if half {
                // As that clean-up left it: this one begins at another time.
                let key = record.tag(&settings).map(|tag| profile_key(&tag));
                if let Some(at) = key.and_then(|key| self.windows.written(&key)) {
                    record.written = Written::at(at);
                }
            }
            let outside = record.outside_after(&settings, &self.windows.outside()?);
            goal = record.goal(&settings);
            record.stage = Stage::Taking {
                goal: goal.clone(),
                at: Written::clean_up(self.windows.clock()),
                outside,
            };
            self.write_down(&record)?;
            if whose != Whose::Ours {
                break;
            }
            // Read again right before the call: the person may be in these very settings, and may have
            // put the very same back.
            let still = record.whose(&settings, |key| self.windows.written(key));
            if still != whose || self.windows.settings()? != settings {
                if reading < READINGS {
                    continue;
                }
                return Err("the settings keep changing".to_owned());
            }
            self.windows.install(record.layout(), false)?;
            called = true;
            break;
        }
        if called {
            self.bring_back(&goal)?;
        }
        // The settings may be clean and the layout still in reach of the language hotkey; of a run cut
        // short not even the list tells.
        let listed = !self.wait_unlisted(record.layout())?;
        // Since the last reading the person may have added it, or a keyboard to it.
        let settings = self.windows.settings()?;
        match record.whose(&settings, |key| self.windows.written(key)) {
            Whose::Persons(why) => return Ok(self.leave_it(why)),
            now => half |= now == Whose::Half,
        }
        let mended = !called && self.unsure || half || listed;
        if mended {
            self.mend(&mut record)?;
        }
        self.unsure = false;
        record.written.over(self.windows.clock());
        let settings = self.windows.settings()?;
        match record.whose(&settings, |key| self.windows.written(key)) {
            Whose::Gone => {}
            Whose::Persons(why) => return Ok(self.leave_it(why)),
            Whose::Ours | Whose::Half => return Err("the language is still in the list".to_owned()),
        }
        let beside = match &record.stage {
            // The person may have changed the languages since: what Windows made of that is theirs.
            Stage::Taking { outside, .. } if record.persons_are_as_before(&settings) => {
                self.outside_back(outside)?
            }
            _ => 0,
        };
        let undo = record.undo(&settings);
        let (put_back, left) = (self.set_all(&undo.back)?, undo.left);
        let after = self.windows.settings()?;
        if record.whose(&after, |_| None) != Whose::Gone {
            return Err("the language is still in the list".to_owned());
        }
        record.stage = Stage::Taken;
        if let Err(why) = self.store.write(&record) {
            // Nothing is there any more, so neither need the record be.
            self.say(false, format!("the clean-up's end is not written: {why}"));
            self.forget();
        }
        self.keep(None);
        self.of = None;
        let took = self.windows.now().saturating_duration_since(started);
        self.say(
            false,
            format!(
                "taken away in {} ms: by the call {called}, mended {mended}, settings put back \
                 {put_back}, beside them {beside}, changed by others and left {left:?}",
                took.as_millis()
            ),
        );
        Ok(Taken::Clean)
    }

    /// It is the person's now: nothing is done to it again.
    fn leave_it(&mut self, why: &str) -> Taken {
        self.say(false, format!("the person's now, it stays: {why}"));
        self.forget();
        self.keep(None);
        Taken::Persons
    }

    /// `record` is on the disk before what it says is done.
    fn write_down(&mut self, record: &Record) -> Result<(), String> {
        let written = self.store.write(record);
        written.map_err(|why| format!("the clean-up is not written down: {why}"))?;
        self.record = Some(record.clone());
        Ok(())
    }

    /// Windows' memory lets go of a layout put and taken away once more. The key is ours by this call
    /// then, and the record says so first.
    fn mend(&mut self, record: &mut Record) -> Result<(), String> {
        let layout = record.layout();
        record.written = Written::since(self.windows.clock());
        self.write_down(record)?;
        self.windows.install(layout, true)?;
        record.written.answered(self.windows.clock());
        let listed = self.wait_listed(|list| {
            let there = list.iter().any(|h| h.lang() == layout.lang());
            there.then_some(())
        })?;
        if listed.is_none() {
            self.say(false, "put to be mended, and not listed".to_owned());
        }
        self.windows.install(layout, false)?;
        if self.wait_unlisted(layout)? {
            Ok(())
        } else {
            Err("the layout is still in Windows' list".to_owned())
        }
    }

    /// A clean-up was cut short: a list its call left half written, or this did, cut short itself.
    fn bring_back_lost(&mut self, record: &mut Record) -> Result<(), String> {
        let Stage::Taking { goal, at, .. } = &mut record.stage else {
            return Ok(());
        };
        let list = self.windows.written(profile_key("").trim_end_matches('\\'));
        // At another time the person wrote it.
        if !at.is_ours(list) || lost(&self.windows.settings()?, goal).is_none() {
            return Ok(());
        }
        // What is written now is ours as well, should this be cut short too.
        at.goes_on(self.windows.clock());
        let goal = goal.clone();
        self.write_down(record)?;
        self.bring_back(&goal)
    }

    /// Languages and keyboards of the person's that are gone come back, the languages in their order.
    fn bring_back(&mut self, goal: &[Language]) -> Result<(), String> {
        let Some(tips) = lost(&self.windows.settings()?, goal) else {
            return Ok(());
        };
        self.say(true, format!("the person's keyboards lost: {}", tips.len()));
        for tip in tips {
            self.windows.install_again(tip)?;
        }
        let (place, list) = self.windows.settings()?.list_as(goal);
        self.windows.set(&place, Some(&list))
    }
}

/// The keyboards of `goal` that are not there; `None`: every language and keyboard is.
fn lost<'a>(now: &Settings, goal: &'a [Language]) -> Option<Vec<&'a str>> {
    let list = now.languages();
    let (mut whole, mut tips) = (true, Vec::new());
    for language in goal {
        let there = list.iter().find(|l| same(&l.tag, &language.tag));
        whole &= there.is_some();
        let gone = |tip: &&String| !there.is_some_and(|l| l.tips.iter().any(|t| same(t, tip)));
        tips.extend(language.tips.iter().filter(gone).map(String::as_str));
    }
    (!whole || !tips.is_empty()).then_some(tips)
}

fn emit(warn: bool, line: &str) {
    if warn {
        tracing::warn!("the viewer's language: {line}");
    } else {
        tracing::debug!("the viewer's language: {line}");
    }
}
