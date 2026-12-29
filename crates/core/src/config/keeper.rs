//! The one writer of `config.json`, shared by every clone of a [`Config`].
//!
//! A save hands over the whole text of the settings; the keeper remembers the last one and writes
//! only it, so an older value never lands over a newer one. The file may refuse — another program
//! holds it, it is read-only, the disk is full, the folder is gone — and the settings are in one of
//! three places then ([`Saved`]):
//!
//! | state     | on the disk                                              | a restart        |
//! |-----------|----------------------------------------------------------|------------------|
//! | written   | the value in `config.json`, no copy beside it            | keeps the value  |
//! | beside    | the value in our copy beside it                          | keeps the value  |
//! | in memory | anything else                                            | may lose it      |
//!
//! One try ([`Keeper::attempt`]): a complete temporary file renamed over `config.json`. When that is
//! refused, the temporary file becomes the copy `config.json.next-<fingerprint>` at once, named by
//! what `config.json` holds now ([`fingerprint`]): from the first refusal on, a process that dies
//! loses nothing. The copy is what the later tries rename over `config.json`. When the refusals have
//! lasted [`REPLACE_FOR`], when there is no temporary file to be had, and at the exit, `config.json`
//! is also written over in place, without truncating it first ([`overwrite`]). Once the value is in
//! the file, the copy goes.
//!
//! A process that dies anywhere in between leaves either the old file with the copy that names it,
//! or a file cut short with a copy that reads: the next start takes the copy ([`load`]). A
//! `config.json` changed by hand since does not match the copy's name, and stands. A copy that
//! cannot be removed counts as unfinished: it could name what the file holds.
//!
//! Until [`Keeper::claim`] (past the single-instance lock) nothing here touches a copy: a second
//! launch reads the settings before it learns it is the second, and the copy is the first one's.
//!
//! Threads: a save makes one try on the caller's thread, under the config's lock, and never sleeps.
//! The retries run on `afklink-settings`, which lives while something waits, holds only a weak
//! reference and takes no lock but the keeper's. Lock order: the config, the keeper, then the run
//! state's record (the counts), which takes neither.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use afklink_protocol::metrics::{SettingsSave, SettingsSaveWhy};
use anyhow::{Context, Result};

use super::{write_temporary, Config, REPLACE_FOR, REPLACE_PAUSE_FIRST, REPLACE_PAUSE_MAX};
use crate::sync::lock;

/// How long the settings are only in memory before the window says so: a program that holds the
/// file for a moment is no news.
pub const UNSAVED_SHOWN_AFTER: Duration = Duration::from_secs(3);

/// The longest pause between two retries.
const RETRY_PAUSE_MAX: Duration = Duration::from_secs(30);

/// The same while the disk has no room: the window asks for some, and its line should go soon after
/// there is.
const FULL_PAUSE_MAX: Duration = Duration::from_secs(5);

/// How often a start reads a file that changes under it.
const LOAD_ROUNDS: u32 = 3;

/// Between the file's name and the fingerprint in a copy's name.
const COPY_MARK: &str = ".next-";

/// Where the last value handed over is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Saved {
    /// In `config.json`, and no copy is left beside it.
    Written,
    /// In the copy the next start takes; retried.
    Beside,
    /// Not known to outlive this process; retried.
    InMemory,
    /// This config has no file (one parsed from text): nothing was written.
    NoFile,
}

impl Saved {
    /// Whether the next start has the value.
    pub fn durable(self) -> bool {
        matches!(self, Self::Written | Self::Beside)
    }
}

/// What the keeper asks of the disk (tests refuse it), and where it reports its counts.
pub(crate) trait Disk: Send + Sync {
    fn read(&self, path: &Path) -> std::io::Result<Vec<u8>> {
        std::fs::read(path)
    }
    /// A complete, flushed temporary file with `bytes` beside `path`.
    fn temporary(&self, path: &Path, bytes: &[u8]) -> Result<PathBuf> {
        write_temporary(path, bytes)
    }
    fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        std::fs::rename(from, to)
    }
    fn overwrite(&self, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
        overwrite(path, bytes)
    }
    fn remove(&self, path: &Path) -> std::io::Result<()> {
        std::fs::remove_file(path)
    }
    fn report(&self, counts: SettingsSave) {
        crate::run_state::record_settings_save(counts);
    }
}

/// The real one.
pub(crate) struct ThisPc;

impl Disk for ThisPc {}

/// Write `bytes`, at least as long as the file, over it in place: the length reserved first, so a
/// full disk refuses before anything of the old content is gone, then one write and a flush.
fn overwrite(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut file = std::fs::File::options().write(true).open(path)?;
    if file.metadata()?.len() > bytes.len() as u64 {
        return Err(std::io::Error::other("the file grew meanwhile"));
    }
    file.set_len(bytes.len() as u64)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Why no new file could be made beside the settings.
fn why_no_file(e: &anyhow::Error) -> SettingsSaveWhy {
    use std::io::ErrorKind;
    match e.downcast_ref::<std::io::Error>().map(std::io::Error::kind) {
        Some(ErrorKind::StorageFull | ErrorKind::QuotaExceeded) => SettingsSaveWhy::NoSpace,
        Some(ErrorKind::PermissionDenied) => SettingsSaveWhy::NoAccess,
        _ => SettingsSaveWhy::Other,
    }
}

/// The drive the folder of `path` is really on («C:»), wherever a link in the path leads; `None` for
/// one without a letter, as a network folder.
fn drive_of(path: &Path) -> Option<String> {
    use std::path::{Component, Prefix};
    let drive = match std::fs::canonicalize(path.parent()?) {
        Ok(folder) => match folder.components().next() {
            Some(Component::Prefix(p)) => match p.kind() {
                Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                    Some(format!("{}:", char::from(letter)))
                }
                _ => None,
            },
            _ => None,
        },
        Err(e) => {
            tracing::debug!("config: the full drive is not known: {e}");
            None
        }
    };
    tracing::debug!(
        drive = drive.as_deref().unwrap_or("-"),
        "config: the disk has no room"
    );
    drive
}

/// The file's text without the zeros a write cut short after the length was reserved leaves.
fn without_zeros(raw: &[u8]) -> &[u8] {
    let end = raw.iter().rposition(|&b| b != 0).map_or(0, |last| last + 1);
    &raw[..end]
}

/// What names a content in a copy's name. Not a secret and no defence: it tells one content of the
/// file from another.
fn fingerprint(text: &[u8]) -> String {
    format!("{:016x}", crate::run_state::fnv1a(text))
}

fn copy_path(path: &Path, fingerprint: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(COPY_MARK);
    name.push(fingerprint);
    path.with_file_name(name)
}

/// The copies beside `path`, the newest first: files named as [`copy_path`] names them, never
/// another `config.json.next-…` a person keeps there.
fn copies_of(path: &Path) -> std::io::Result<Vec<PathBuf>> {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return Ok(Vec::new());
    };
    let start = format!("{}{COPY_MARK}", name.to_string_lossy());
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    let is_copy = |e: &std::fs::DirEntry| {
        let name = e.file_name();
        name.to_string_lossy()
            .strip_prefix(&start)
            .is_some_and(|f| {
                f.len() == 16 && f.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            })
            && e.file_type().is_ok_and(|t| t.is_file())
    };
    let mut copies: Vec<_> = std::fs::read_dir(dir)?
        .flatten()
        .filter(is_copy)
        .map(|e| (e.metadata().and_then(|m| m.modified()).ok(), e.path()))
        .collect();
    copies.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
    Ok(copies.into_iter().map(|(_, copy)| copy).collect())
}

/// Whether no copy is beside `path`, as far as its folder can be listed.
fn no_copies(path: &Path) -> bool {
    copies_of(path).is_ok_and(|copies| copies.is_empty())
}

/// A copy the settings may be in, `None` when there is none. One that is there but cannot be read is
/// waited for, as long as a held file is, and then fails the start: passed over, it would be removed
/// as stale, and what it says — an access taken away — with it.
fn read_copy(disk: &dyn Disk, copy: &Path) -> Result<Option<Vec<u8>>> {
    let started = Instant::now();
    loop {
        match disk.read(copy) {
            Ok(bytes) => return Ok(Some(bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) if started.elapsed() >= REPLACE_FOR => {
                return Err(e).with_context(|| format!("read {}", copy.display()));
            }
            Err(_) => std::thread::sleep(REPLACE_PAUSE_FIRST),
        }
    }
}

/// The first of `copies` that reads as settings.
fn first_settings(disk: &dyn Disk, copies: Vec<PathBuf>) -> Result<Option<(Config, PathBuf)>> {
    for copy in copies {
        let Some(bytes) = read_copy(disk, &copy)? else {
            continue;
        };
        match serde_json::from_slice::<Config>(&bytes) {
            Ok(config) => return Ok(Some((config, copy))),
            Err(e) => {
                tracing::warn!(copy = %copy.display(), "config: a copy is not settings: {e}");
            }
        }
    }
    Ok(None)
}

/// Whether `path` holds another text than `raw` by now. Held for the moment, it is asked again, a
/// few times; no answer counts as no change, and the start goes on with what it read.
fn changed_since(disk: &dyn Disk, path: &Path, raw: &[u8]) -> bool {
    for _ in 0..LOAD_ROUNDS {
        match disk.read(path) {
            Ok(now) => return now != raw,
            Err(e) => tracing::debug!("config: the file not read again: {e}"),
        }
        std::thread::sleep(REPLACE_PAUSE_FIRST);
    }
    false
}

/// Read the settings at `path`, which exists: `config.json`, or a copy beside it when the copy
/// names what `config.json` holds, or when `config.json` does not read as settings and a copy does.
/// Changes nothing on the disk.
pub(super) fn load(path: &Path, disk: Arc<dyn Disk>) -> Result<(Config, Keeper)> {
    let mut rounds = 0;
    let (held, own, taken) = loop {
        rounds += 1;
        let raw = disk
            .read(path)
            .with_context(|| format!("read {}", path.display()))?;
        let text = without_zeros(&raw);
        let held = fingerprint(text);
        let own = serde_json::from_slice::<Config>(text);
        let mut copies = vec![copy_path(path, &held)];
        if own.is_err() {
            // A folder that cannot be listed: the start fails on config.json itself.
            copies.extend(copies_of(path).unwrap_or_default());
        }
        let taken = first_settings(&*disk, copies)?;
        // No copy, and the file is another one by now: a process still at work put the copy in
        // place between the two reads, and what was read is what it replaced.
        if taken.is_none() && rounds < LOAD_ROUNDS && changed_since(&*disk, path, &raw) {
            tracing::debug!(
                rounds,
                "config: the file changed while it was read; read again"
            );
            continue;
        }
        break (held, own, taken);
    };
    let start = match (&taken, &own) {
        (None, _) => "config.json",
        (Some(_), Ok(_)) => "the copy that names what config.json holds",
        (Some(_), Err(_)) => "a copy, config.json is not settings",
    };
    let (config, copy) = match taken {
        Some((config, copy)) => (config, Some(copy)),
        None => (own.context("parse config.json")?, None),
    };
    let keeper = Keeper::at(path, disk);
    {
        let mut book = lock(&keeper.book);
        book.in_file = copy.is_none();
        book.copy = copy;
        book.held = Some(held);
        book.start = start;
    }
    Ok((config, keeper))
}

/// See the module's docs.
pub struct Keeper {
    /// `None`: a config parsed from text; every save is [`Saved::NoFile`].
    path: Option<PathBuf>,
    disk: Arc<dyn Disk>,
    /// Held for one try's file work, never across a sleep.
    book: Mutex<Book>,
    /// Set while the last value is not known to outlive this process. Its own lock, held to read or
    /// set it, so the window learns of a write that hangs while the write holds the book.
    in_memory: Mutex<Option<InMemory>>,
}

/// The last value is only in this process's memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InMemory {
    pub since: Instant,
    /// The drive that has no room for it («C:»), when that is what keeps it from the disk.
    pub full_drive: Option<String>,
}

impl InMemory {
    fn now() -> Self {
        Self {
            since: Instant::now(),
            full_drive: None,
        }
    }
}

struct Book {
    /// The last value handed over.
    bytes: Vec<u8>,
    /// `config.json` holds the value.
    in_file: bool,
    /// No copy is beside it, and the folder said so.
    clean: bool,
    /// The copy that holds the value, while `config.json` does not.
    copy: Option<PathBuf>,
    /// The fingerprint of what `config.json` held when last read or written.
    held: Option<String>,
    /// What this start read, for the log at the claim.
    start: &'static str,
    claimed: bool,
    episode: Option<Episode>,
    /// The worker's last pause.
    pause: Duration,
    worker: Option<std::thread::Thread>,
    counts: SettingsSave,
    /// Why the last try did not finish.
    errors: String,
}

/// From the first try that did not write a value to the one that did.
struct Episode {
    since: Instant,
    tries: u32,
    /// It counts as a failure in this run's statistics.
    counted: bool,
    /// What the last refused try was refused for.
    why: SettingsSaveWhy,
}

impl Book {
    fn state(&self) -> Saved {
        if self.in_file && self.clean {
            Saved::Written
        } else if self.copy.is_some() {
            Saved::Beside
        } else {
            Saved::InMemory
        }
    }

    fn waiting(&self) -> bool {
        self.state() != Saved::Written
    }

    fn no_room(&self) -> bool {
        self.episode
            .as_ref()
            .is_some_and(|e| e.why == SettingsSaveWhy::NoSpace)
    }

    fn refused_for(&mut self, why: SettingsSaveWhy) {
        if let Some(e) = self.episode.as_mut() {
            e.why = why;
        }
    }

    fn failed(&mut self, what: &str, e: impl std::fmt::Display) {
        if !self.errors.is_empty() {
            self.errors.push_str("; ");
        }
        self.errors.push_str(&format!("{what}: {e}"));
    }
}

impl Default for Keeper {
    fn default() -> Self {
        Self {
            path: None,
            disk: Arc::new(ThisPc),
            book: Mutex::new(Book {
                bytes: Vec::new(),
                in_file: true,
                clean: true,
                copy: None,
                held: None,
                start: "a config.json made now",
                claimed: false,
                episode: None,
                pause: Duration::ZERO,
                worker: None,
                counts: SettingsSave::default(),
                errors: String::new(),
            }),
            in_memory: Mutex::default(),
        }
    }
}

impl std::fmt::Debug for Keeper {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Keeper")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl Keeper {
    fn at(path: &Path, disk: Arc<dyn Disk>) -> Self {
        let keeper = Self {
            path: Some(path.to_path_buf()),
            disk,
            ..Self::default()
        };
        lock(&keeper.book).clean = no_copies(path);
        keeper
    }

    /// The keeper of a `config.json` written just now with `bytes`.
    pub(super) fn of_new(path: &Path, bytes: &[u8]) -> Self {
        let keeper = Self::at(path, Arc::new(ThisPc));
        lock(&keeper.book).held = Some(fingerprint(bytes));
        keeper
    }

    pub(super) fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// The load is over and the settings are `bytes`: what the file means, whatever its formatting.
    /// A value the load saved on the way stands.
    pub(super) fn loaded(&self, bytes: Vec<u8>) {
        let mut b = lock(&self.book);
        if b.bytes.is_empty() {
            b.bytes = bytes;
        }
    }

    /// Whether `bytes` are not the last value handed over.
    pub(super) fn differs(&self, bytes: &[u8]) -> bool {
        lock(&self.book).bytes != bytes
    }

    /// Since when the last value has been only in memory; `None` when a restart keeps it. Never waits
    /// for a write.
    pub fn only_in_memory(&self) -> Option<InMemory> {
        lock(&self.in_memory).clone()
    }

    /// Take `bytes` as the value and try to write them, once. The rest is the worker's.
    pub(super) fn save(self: &Arc<Self>, bytes: Vec<u8>) -> Saved {
        if self.path.is_none() {
            return Saved::NoFile;
        }
        // Before the book, which a write that hangs holds; and again after it, since that write may
        // have ended the wait of the value before this one.
        lock(&self.in_memory).get_or_insert_with(InMemory::now);
        let mut b = lock(&self.book);
        lock(&self.in_memory).get_or_insert_with(InMemory::now);
        let new = b.bytes != bytes;
        if new {
            b.copy = None;
            b.bytes = bytes;
        }
        // Looked at again: the file may have been changed by hand since.
        b.in_file = false;
        let saved = self.attempt(&mut b, false);
        if new {
            // It does not wait out the pause an older value has come to.
            b.pause = Duration::ZERO;
            if let Some(worker) = &b.worker {
                worker.unpark();
            }
        }
        self.keep_trying(&mut b);
        saved
    }

    /// This process is the one instance: the copies are its own to remove, and what waits is
    /// retried from here on. Says what the load took, which happened before the log.
    pub(super) fn claim(self: &Arc<Self>) {
        let mut b = lock(&self.book);
        if self.path.is_none() || std::mem::replace(&mut b.claimed, true) {
            tracing::debug!("config: nothing to claim (no file, or claimed already)");
            return;
        }
        tracing::info!(
            state = ?b.state(),
            a_copy_is_there = !b.clean,
            errors = %b.errors,
            "config: the settings come from {}",
            b.start
        );
        // Counted before the run state was this process's.
        if b.counts != SettingsSave::default() {
            self.disk.report(b.counts);
        }
        self.keep_trying(&mut b);
    }

    /// Try until the next start has the value, or `deadline`, with the fallback at once: for a
    /// process about to go. A value it has already gets one more try. Sleeps between the tries, so
    /// never under a lock; a write that hangs is not bounded here. Also why it did not finish.
    pub fn flush(&self, deadline: Instant, why: &str) -> (Saved, String) {
        if self.path.is_none() {
            return (Saved::NoFile, "this config has no file".to_string());
        }
        let mut pause = REPLACE_PAUSE_FIRST;
        loop {
            {
                let mut b = lock(&self.book);
                if b.waiting() {
                    self.attempt(&mut b, true);
                }
                let saved = b.state();
                if saved.durable() || Instant::now() + pause >= deadline {
                    tracing::info!(why, ?saved, errors = %b.errors, "config: left for the next start");
                    return (saved, b.errors.clone());
                }
            }
            std::thread::sleep(pause);
            pause = (pause * 2).min(REPLACE_PAUSE_MAX);
        }
    }

    /// One try to finish; `now`: the process is about to go, so with the fallback at once.
    fn attempt(&self, b: &mut Book, now: bool) -> Saved {
        let Some(path) = &self.path else {
            return Saved::NoFile;
        };
        b.errors.clear();
        b.episode.get_or_insert_with(|| Episode {
            since: Instant::now(),
            tries: 0,
            counted: false,
            why: SettingsSaveWhy::Other,
        });
        if !b.claimed && !no_copies(path) {
            // Perhaps another process's: it is running, and this one is a second launch.
            b.clean = false;
            b.failed("not claimed", "a copy may stand beside the file");
        } else {
            if !b.in_file {
                self.put(b, path, now);
            }
            if b.in_file {
                // From here on a copy only stands in the way, this value's too.
                b.copy = None;
                if b.claimed {
                    self.remove_copies(b, path);
                } else {
                    // One made since the look above is another process's.
                    b.clean = no_copies(path);
                }
            }
        }
        self.conclude(b, now)
    }

    /// Read `config.json`: whether it has the value already, and what a copy must name. Its length
    /// when it could be read; held without read sharing, what it held last still names it.
    fn look(&self, b: &mut Book, path: &Path) -> Option<usize> {
        match self.disk.read(path) {
            Ok(raw) => {
                let text = without_zeros(&raw);
                b.in_file = text.trim_ascii_end() == b.bytes;
                b.held = Some(fingerprint(text));
                Some(raw.len())
            }
            Err(e) => {
                tracing::debug!("config: the file not read before the write: {e}");
                None
            }
        }
    }

    /// Put the value into `config.json`: the replace; refused, the copy, and the write in place when
    /// it is due.
    fn put(&self, b: &mut Book, path: &Path, now: bool) {
        let length = self.look(b, path);
        if b.in_file {
            tracing::debug!("config: the file has these settings already");
            return;
        }
        let made = b.copy.is_none();
        let mut ready = match b.copy.clone() {
            Some(copy) => Some(copy),
            None => self
                .disk
                .temporary(path, &b.bytes)
                .map_err(|e| {
                    b.refused_for(why_no_file(&e));
                    b.failed("temporary file", format!("{e:#}"));
                })
                .ok(),
        };
        if let Some(complete) = &ready {
            // A copy this start took may be another build's text: what the file holds then is that.
            let text = if made {
                Ok(b.bytes.clone())
            } else {
                self.disk.read(complete)
            };
            match text.and_then(|text| self.disk.rename(complete, path).map(|()| text)) {
                Ok(text) => {
                    b.held = Some(fingerprint(&text));
                    b.in_file = true;
                    return;
                }
                Err(e) => {
                    b.refused_for(SettingsSaveWhy::Held);
                    b.failed("replace", &e);
                    if e.kind() == std::io::ErrorKind::NotFound {
                        // Removed by someone: the next try makes another.
                        b.copy = None;
                        ready = None;
                    }
                }
            }
        }
        if b.claimed {
            if let (Some(complete), Some(held)) = (&ready, &b.held) {
                let copy = copy_path(path, held);
                let named = if *complete == copy {
                    Ok(())
                } else {
                    self.disk.rename(complete, &copy)
                };
                b.copy = named.map_err(|e| b.failed("copy", e)).ok().map(|()| copy);
            }
            let refused = b
                .episode
                .as_ref()
                .is_some_and(|e| e.since.elapsed() >= REPLACE_FOR);
            if now || refused || ready.is_none() {
                self.write_in_place(b, path, length);
            }
        }
        if let Some(tmp) = ready.filter(|_| made && b.copy.is_none()) {
            super::remove_temporary(&tmp, "not put in place");
        }
    }

    /// Write `config.json`, `length` bytes long when it could be read, over in place.
    fn write_in_place(&self, b: &mut Book, path: &Path, length: Option<usize>) {
        let Some(length) = length else {
            b.failed("in place", "the file cannot be read");
            return;
        };
        let mut padded = b.bytes.clone();
        padded.resize(padded.len().max(length), b' ');
        match self.disk.overwrite(path, &padded) {
            Ok(()) => {
                tracing::debug!("config: written over in place");
                b.held = Some(fingerprint(&padded));
                b.in_file = true;
            }
            Err(e) => b.failed("in place", e),
        }
    }

    fn remove_copies(&self, b: &mut Book, path: &Path) {
        let copies = copies_of(path);
        b.clean = copies.is_ok();
        if let Err(e) = &copies {
            b.failed("copies not looked for", e);
        }
        for copy in copies.unwrap_or_default() {
            match self.disk.remove(&copy) {
                Ok(()) => {
                    tracing::debug!(copy = %copy.display(), "config: a copy no longer needed removed");
                }
                Err(e) => {
                    b.clean = false;
                    b.failed("a copy no longer needed", e);
                }
            }
        }
    }

    /// Say and count how a try went. A value that took [`REPLACE_FOR`], or is not written as the
    /// process goes, is a failure, written in this very try or not. Before the claim the counts wait:
    /// the run state is not this process's yet.
    fn conclude(&self, b: &mut Book, now: bool) -> Saved {
        let saved = b.state();
        let was = b.counts;
        if let Some(e) = b.episode.as_mut() {
            e.tries += 1;
            let took = e.since.elapsed();
            let took_ms = took.as_millis() as u64;
            let written = saved == Saved::Written;
            if !e.counted && (took >= REPLACE_FOR || (now && !written)) {
                e.counted = true;
                b.counts.failed += 1;
                b.counts.why = e.why;
                tracing::warn!(state = ?saved, tries = e.tries, took_ms, errors = %b.errors, "config: not written in time");
            } else if !written {
                tracing::debug!(state = ?saved, tries = e.tries, took_ms, errors = %b.errors, "config: not written");
            }
            if e.counted {
                b.counts.left = saved == Saved::InMemory;
                if b.counts.left {
                    // It may have changed since the count: what is lost is lost for this.
                    b.counts.why = e.why;
                }
            }
            if e.counted && written {
                b.counts.recovered += 1;
                tracing::info!(tries = e.tries, took_ms, "config: written after all");
            }
        }
        if b.claimed && b.counts != was {
            self.disk.report(b.counts);
        }
        if saved == Saved::Written {
            b.episode = None;
            b.pause = Duration::ZERO;
        }
        // Asked of the disk before the lock: the window waits for that one.
        let full_drive = match &self.path {
            Some(path) if b.no_room() && !b.in_file && !saved.durable() => drive_of(path),
            _ => None,
        };
        let mut in_memory = lock(&self.in_memory);
        if saved.durable() {
            *in_memory = None;
        } else {
            in_memory.get_or_insert_with(InMemory::now).full_drive = full_drive;
        }
        saved
    }

    /// Start the worker when something waits and none runs.
    fn keep_trying(self: &Arc<Self>, b: &mut Book) {
        if !b.claimed || !b.waiting() || b.worker.is_some() {
            return;
        }
        let keeper = Arc::downgrade(self);
        let spawned = std::thread::Builder::new()
            .name("afklink-settings".into())
            .spawn(move || work(&keeper));
        match spawned {
            Ok(thread) => b.worker = Some(thread.thread().clone()),
            Err(e) => tracing::warn!(
                "config: no thread to retry on ({e}); the next save or the exit tries"
            ),
        }
    }

    /// The worker's turn: a try, and the pause before the next one; `None`: nothing waits, and the
    /// worker is no longer this keeper's.
    fn turn(&self) -> Option<Duration> {
        let mut b = lock(&self.book);
        if b.waiting() {
            self.attempt(&mut b, false);
        }
        if !b.waiting() {
            b.worker = None;
            return None;
        }
        let longest = if b.no_room() {
            FULL_PAUSE_MAX
        } else {
            RETRY_PAUSE_MAX
        };
        b.pause = (b.pause * 2).clamp(REPLACE_PAUSE_FIRST, longest);
        Some(b.pause)
    }
}

/// The worker: turns with pauses between them, until nothing waits or the keeper is gone.
fn work(keeper: &Weak<Keeper>) {
    while let Some(keeper) = keeper.upgrade() {
        let Some(pause) = keeper.turn() else {
            return;
        };
        drop(keeper);
        std::thread::park_timeout(pause);
    }
    tracing::debug!("config: the settings are gone; the retries end");
}

#[cfg(test)]
pub(crate) mod tests;
