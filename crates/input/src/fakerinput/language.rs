//! The viewer's language on the PC for the connection: when no installed layout makes a letter the
//! viewer types, Windows is given a language that does, as a remote desktop would have it, and it is
//! taken away when the last viewer leaves. The key itself stays the same: a game may be walking by it.
//!
//! [`super::follow`] decides that one is needed and orders it ([`Languages::order`]); the key waits in
//! its queue, those after it behind it, for [`PUT_LIMIT`] at most, the window's move to the language
//! included. The [`keeper`] puts it and takes it away on a thread of its own: one language a connection
//! and [`REPLACEMENTS`] of our own by a better one. Before anything is changed the person's settings are
//! on the disk ([`record`]), so a language left by a crash is taken away at the next start.
//!
//! [`Languages`] is all the two share. Its lock is a leaf: held for a look or a note, never over a call
//! of Windows, a file or a wait.
//!
//! Logs and counts: numbers, kinds and reasons. What happens at the moment of a key is said when the
//! connection ends; the languages, the person's and the viewer's, are never named.

pub(crate) mod keeper;
pub(crate) mod record;
#[cfg(windows)]
pub(crate) mod system;
pub(crate) mod table;

#[cfg(test)]
pub(crate) mod fake;
#[cfg(test)]
mod tests;

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use afklink_core::sync::lock;

use super::typing::Hkl;
use super::Own;
use table::LayoutId;

/// Who and where: the one place that says it.
///
/// A guest's key puts one as the owner's does, once it has passed every check of a guest's keys; it is
/// counted apart. On Windows 10, and where the person has one language, taking it away was measured.
pub(crate) const FOR_GUESTS: bool = true;
pub(crate) const ON_WINDOWS_10: bool = true;
pub(crate) const WITH_ONE_LANGUAGE: bool = true;

/// How long the first key waits for its language, the window's move to it included. Measured: put in
/// 28–100 ms, two to four presses of the language hotkey after it.
pub(crate) const PUT_LIMIT: Duration = Duration::from_millis(1200);
/// How often the waiting looks.
pub(crate) const PUT_POLL: Duration = Duration::from_millis(10);
/// How often a language of ours gives way to a better one: on a PC with English alone the first letters
/// of a Ukrainian are Russian ones too.
pub(crate) const REPLACEMENTS: u8 = 1;

/// Whose key it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Asker {
    Owner,
    Guest,
    /// Nothing may wait now, or nothing is known of the session.
    Nobody,
}

impl Asker {
    pub(super) fn of(own: &Own) -> Self {
        match &own.guard {
            None => Self::Nobody,
            Some(guard) if guard.is_guest() => Self::Guest,
            Some(_) => Self::Owner,
        }
    }

    /// Whether a language is put for the key.
    pub(super) fn may_put(self) -> bool {
        match self {
            Self::Owner => true,
            Self::Guest => FOR_GUESTS,
            Self::Nobody => false,
        }
    }
}

/// Why a language was not put.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum NotPut {
    Guest,
    /// Older than Windows 10, or 10 while [`ON_WINDOWS_10`] is off.
    OldWindows,
    OneLanguage,
    /// The desktop is another account's, or whose it is cannot be told.
    OtherUser,
    /// The connection had its language, and its replacement.
    HadOne,
    /// One of before is not taken away yet, or the record cannot be read or written.
    Record,
    /// The window is not moved from its layout: by the hotkey only, and it cannot be pressed; or it left
    /// ours before.
    Window,
    KeysHeld,
    /// A sign alone.
    Waits,
    LettersMove,
    /// No layout but in a language the person has.
    NoLayout,
    /// Windows did not do it.
    Failed,
    /// The connection ended.
    Ended,
}

/// A language of ours that stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Standing {
    pub(crate) layout: LayoutId,
    pub(crate) hkl: Hkl,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Order {
    pub(crate) id: u64,
    pub(crate) connection: u64,
    pub(crate) layout: LayoutId,
    /// By a guest's key.
    pub(crate) guest: bool,
}

/// How many came to stand in a connection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Placed {
    pub(crate) all: u32,
    pub(crate) by_guests: u32,
    /// While Windows carries the person's language settings to their other PCs.
    pub(crate) carried: u32,
}

/// What the connection's end leaves to the keeper: the window's way back, and the driver it goes by.
/// Bounded by its maker.
pub(crate) type Farewell = Box<dyn FnOnce() + Send>;

/// What the keeper does next.
pub(crate) enum Task {
    Farewell(Farewell),
    Put(Order),
}

/// What came of taking languages away, for the next connection's counts: this one's have gone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Results {
    pub(crate) left: u32,
    pub(crate) persons: u32,
}

#[derive(Default)]
struct Cell {
    /// Languages are put here at all; `Err`: why not. `None`: nobody takes them away (the CLI).
    allowed: Option<Result<(), NotPut>>,
    /// The number of the connection, and whether it goes on.
    connection: u64,
    live: bool,
    /// The program is leaving: nothing is put any more.
    leaving: bool,
    /// Put in this connection, or tried.
    puts: u8,
    orders: u64,
    order: Option<Order>,
    answer: Option<(u64, Result<Standing, NotPut>)>,
    standing: Option<Standing>,
    placed: Placed,
    /// The record is not closed: a language of ours may be on the PC.
    open: bool,
    /// The keeper is inside a task.
    working: bool,
    /// More than one only while the keeper hangs in Windows.
    farewells: VecDeque<Farewell>,
    /// How many farewells are not over: the driver is with them.
    away: usize,
    /// The program is leaving and the last try failed.
    given_up: bool,
    results: Results,
}

/// The connection's language, between the input and the keeper.
#[derive(Default)]
pub(crate) struct Languages {
    cell: Mutex<Cell>,
    /// A farewell is over.
    back: Condvar,
    wake: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>>,
}

impl Languages {
    /// The keeper is there: `wake` tells it to look. `allowed`: whether this Windows is one where a
    /// language is put.
    pub(crate) fn kept(&self, allowed: Result<(), NotPut>, wake: Box<dyn Fn() + Send + Sync>) {
        if self.wake.set(wake).is_err() {
            tracing::warn!("the viewer's language: started twice");
        }
        lock(&self.cell).allowed = Some(allowed);
    }

    fn wake(&self) {
        if let Some(wake) = self.wake.get() {
            wake();
        }
    }

    /// Whether what is typed is looked at for it.
    pub(super) fn looked_at(&self) -> bool {
        lock(&self.cell).allowed.is_some()
    }

    /// The first viewer comes.
    pub(super) fn begin(&self) {
        let mut cell = lock(&self.cell);
        cell.connection += 1;
        cell.live = true;
        (cell.puts, cell.placed) = (0, Placed::default());
        (cell.order, cell.answer, cell.standing) = (None, None, None);
        let open = cell.open;
        drop(cell);
        // One left over is tried again.
        if open {
            self.wake();
        }
    }

    /// The last viewer left: what is ordered is not put, and what stands or comes late goes.
    pub(super) fn end(&self, farewell: Option<Farewell>) {
        let mut cell = lock(&self.cell);
        cell.live = false;
        (cell.order, cell.answer, cell.standing) = (None, None, None);
        // One of before that has not run is not dropped for it: that closes a driver, and waits.
        cell.away += usize::from(farewell.is_some());
        cell.farewells.extend(farewell);
        drop(cell);
        self.wake();
    }

    pub(super) fn standing(&self) -> Option<Standing> {
        lock(&self.cell).standing
    }

    pub(super) fn placed(&self) -> Placed {
        lock(&self.cell).placed
    }

    /// Whether the connection's end is the keeper's too.
    pub(super) fn engaged(&self) -> bool {
        let cell = lock(&self.cell);
        cell.standing.is_some() || cell.order.is_some() || cell.working
    }

    /// Whether another language could be put now.
    pub(super) fn may_order(&self) -> Result<(), NotPut> {
        let cell = lock(&self.cell);
        cell.allowed.unwrap_or(Err(NotPut::Ended))?;
        if !cell.live || cell.leaving {
            Err(NotPut::Ended)
        } else if cell.open && cell.standing.is_none() {
            Err(NotPut::Record)
        } else if cell.puts > REPLACEMENTS || cell.order.is_some() || cell.working {
            Err(NotPut::HadOne)
        } else {
            Ok(())
        }
    }

    /// Order `layout`, in the place of the one that stands. `None`: not any more.
    pub(super) fn order(&self, layout: LayoutId, asker: Asker) -> Option<u64> {
        self.may_order().ok()?;
        let mut cell = lock(&self.cell);
        cell.puts += 1;
        cell.orders += 1;
        let order = Order {
            id: cell.orders,
            connection: cell.connection,
            layout,
            guest: asker == Asker::Guest,
        };
        (cell.order, cell.answer) = (Some(order), None);
        drop(cell);
        self.wake();
        Some(order.id)
    }

    /// `None`: not yet.
    pub(super) fn answer(&self, order: u64) -> Option<Result<Standing, NotPut>> {
        let cell = lock(&self.cell);
        if !cell.live {
            return Some(Err(NotPut::Ended));
        }
        cell.answer.filter(|(id, _)| *id == order).map(|(_, a)| a)
    }

    pub(super) fn take_results(&self) -> Results {
        std::mem::take(&mut lock(&self.cell).results)
    }

    pub(super) fn give_back(&self, results: Results) {
        let mut cell = lock(&self.cell);
        cell.results.left += results.left;
        cell.results.persons += results.persons;
    }

    /// Before the driver is opened or removed: `slot`, whose holder ends the connections, once the
    /// farewells of before have let the driver go. `limit` is waited at most, and never with `slot`
    /// held. False: they still have it.
    pub(super) fn past_farewells<'a, T>(
        &self,
        slot: &'a Mutex<T>,
        limit: Duration,
    ) -> (MutexGuard<'a, T>, bool) {
        let until = Instant::now() + limit;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            let back = self.wait_for_driver(left);
            let guard = lock(slot);
            // Another connection may have ended while the slot was waited for.
            if !back || lock(&self.cell).away == 0 {
                return (guard, back);
            }
            drop(guard);
        }
    }

    fn wait_for_driver(&self, limit: Duration) -> bool {
        let cell = lock(&self.cell);
        let waited = self
            .back
            .wait_timeout_while(cell, limit, |cell| cell.away > 0);
        match waited {
            Ok((_, timeout)) => !timeout.timed_out(),
            Err(poisoned) => poisoned.into_inner().0.away == 0,
        }
    }

    /// The program is leaving: nothing is put any more, and what stands goes, whether the connection's
    /// end has come or not. Looks until it has, `limit` at most; `pause` waits between the looks. False:
    /// it has not, and the next start does it.
    pub(crate) fn leave(
        &self,
        limit: Duration,
        mut now: impl FnMut() -> Instant,
        mut pause: impl FnMut(Duration),
    ) -> bool {
        let deadline = now() + limit;
        // The connection's end brings the window back first: it is given a moment to come.
        let ends_by = now() + limit / 5;
        lock(&self.cell).leaving = true;
        loop {
            let mut cell = lock(&self.cell);
            let late = now() >= ends_by;
            if late && cell.live {
                cell.live = false;
                (cell.order, cell.answer, cell.standing) = (None, None, None);
            }
            let busy = cell.open || cell.working || cell.order.is_some() || cell.away > 0;
            let given_up = cell.given_up;
            drop(cell);
            if given_up {
                return false;
            }
            if !busy {
                return true;
            }
            self.wake();
            if now() >= deadline {
                return false;
            }
            pause(PUT_POLL);
        }
    }

    // What the keeper asks and tells.

    pub(crate) fn next(&self) -> Option<Task> {
        let mut cell = lock(&self.cell);
        let task = match cell.farewells.pop_front() {
            Some(farewell) => Task::Farewell(farewell),
            None => Task::Put(cell.order.take()?),
        };
        cell.working = true;
        Some(task)
    }

    /// The farewell is over, the driver closed.
    pub(crate) fn driver_back(&self) {
        let mut cell = lock(&self.cell);
        cell.working = false;
        cell.away = cell.away.saturating_sub(1);
        drop(cell);
        self.back.notify_all();
    }

    pub(crate) fn answered(&self, order: Order, answer: Result<Standing, NotPut>) {
        let mut cell = lock(&self.cell);
        cell.working = false;
        if cell.live && cell.connection == order.connection {
            cell.standing = answer.ok();
            cell.placed.all += u32::from(answer.is_ok());
            cell.placed.by_guests += u32::from(answer.is_ok() && order.guest);
            cell.answer = Some((order.id, answer));
        }
    }

    /// One put for connection `of` stands where Windows carries the languages to other PCs.
    pub(crate) fn note_carried(&self, of: u64) {
        let mut cell = lock(&self.cell);
        if cell.live && cell.connection == of {
            cell.placed.carried += 1;
        }
    }

    /// Whether connection `of` goes on.
    pub(crate) fn goes_on(&self, of: u64) -> bool {
        let cell = lock(&self.cell);
        cell.live && cell.connection == of
    }

    /// Whether what connection `of` had put stays: it goes on, or a farewell has not run yet. On the
    /// program's way out too, until its end has come or has been waited for enough ([`Self::leave`]):
    /// the window goes back first.
    pub(crate) fn stays(&self, of: u64) -> bool {
        let cell = lock(&self.cell);
        cell.live && cell.connection == of || !cell.farewells.is_empty()
    }

    /// The connection now, whether it goes on or not.
    pub(crate) fn connection(&self) -> u64 {
        lock(&self.cell).connection
    }

    /// Whether keys may be coming now: a line would mark a moment among them.
    pub(crate) fn typed_into(&self) -> bool {
        lock(&self.cell).live
    }

    pub(crate) fn leaving(&self) -> bool {
        lock(&self.cell).leaving
    }

    pub(crate) fn allowed(&self) -> Result<(), NotPut> {
        lock(&self.cell).allowed.unwrap_or(Err(NotPut::Ended))
    }

    /// No language is put by this program, for this reason.
    pub(crate) fn forbid(&self, why: NotPut) {
        lock(&self.cell).allowed = Some(Err(why));
    }

    pub(crate) fn note_open(&self, open: bool) {
        lock(&self.cell).open = open;
    }

    /// The program leaves, and the last try failed.
    pub(crate) fn note_given_up(&self) {
        lock(&self.cell).given_up = true;
    }

    pub(crate) fn note_left(&self) {
        lock(&self.cell).results.left += 1;
    }

    pub(crate) fn note_persons(&self) {
        lock(&self.cell).results.persons += 1;
    }
}

/// A [`Languages`] nobody keeps: nothing is ever put (the CLI, the tests of the rest).
pub(super) fn unkept() -> Arc<Languages> {
    Arc::default()
}
