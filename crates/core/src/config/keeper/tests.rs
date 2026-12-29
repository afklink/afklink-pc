//! The keeper against a disk that refuses. [`Refusing`] refuses what Windows was measured to refuse,
//! so these run anywhere; the same cases with real share modes are in [`windows`].

use std::io::{Error, ErrorKind};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

use super::*;
use crate::config::PausePass;

/// The real disk, but for what a test refuses.
#[derive(Default)]
pub(crate) struct Refusing {
    /// The replace of config.json: another program holds it, or it is read-only.
    pub replace: AtomicBool,
    /// The write in place: held without write sharing, or read-only.
    pub in_place: AtomicBool,
    /// A complete file under a copy's name.
    pub copy: AtomicBool,
    /// Reading a copy, or config.json: an I/O error, or held without read sharing.
    pub read_copy: AtomicBool,
    pub read_file: AtomicBool,
    /// What another process does right before a copy is read, once.
    pub before_copy_read: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Removing a copy.
    pub remove_copy: AtomicBool,
    /// No room for a new file, nor for more bytes in an old one.
    pub full: AtomicBool,
    /// Held: the replace hangs.
    pub hang: Mutex<()>,
    pub reports: Mutex<Vec<SettingsSave>>,
}

impl Refusing {
    fn refuse(on: &AtomicBool) -> std::io::Result<()> {
        if on.load(SeqCst) {
            return Err(Error::from(ErrorKind::PermissionDenied));
        }
        Ok(())
    }

    fn why(&self) -> Option<SettingsSaveWhy> {
        lock(&self.reports).last().map(|c| c.why)
    }

    fn reported(&self) -> Vec<(u32, u32, bool)> {
        lock(&self.reports)
            .iter()
            .map(|c| (c.failed, c.recovered, c.left))
            .collect()
    }
}

impl Disk for Refusing {
    fn read(&self, path: &Path) -> std::io::Result<Vec<u8>> {
        if path.to_string_lossy().contains(COPY_MARK) {
            if let Some(act) = lock(&self.before_copy_read).take() {
                act();
            }
            Self::refuse(&self.read_copy)?;
        } else {
            Self::refuse(&self.read_file)?;
        }
        std::fs::read(path)
    }

    fn temporary(&self, path: &Path, bytes: &[u8]) -> Result<PathBuf> {
        if self.full.load(SeqCst) {
            return Err(Error::from(ErrorKind::StorageFull).into());
        }
        write_temporary(path, bytes)
    }

    fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        if to.to_string_lossy().contains(COPY_MARK) {
            Self::refuse(&self.copy)?;
        } else {
            drop(lock(&self.hang));
            Self::refuse(&self.replace)?;
        }
        std::fs::rename(from, to)
    }

    fn overwrite(&self, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
        Self::refuse(&self.in_place)?;
        if self.full.load(SeqCst) && bytes.len() as u64 > path.metadata()?.len() {
            return Err(Error::from(ErrorKind::StorageFull));
        }
        overwrite(path, bytes)
    }

    fn remove(&self, path: &Path) -> std::io::Result<()> {
        if path.to_string_lossy().contains(COPY_MARK) {
            Self::refuse(&self.remove_copy)?;
        }
        std::fs::remove_file(path)
    }

    fn report(&self, counts: SettingsSave) {
        lock(&self.reports).push(counts);
    }
}

/// Formatted by hand: not the text this build writes for the same settings.
const BY_HAND: &str = r#"{ "device_id": "843eda6a-0000-4000-8000-000000000000",
    "server_url": "wss://example.test/ws/agent", "name": "PC", "lang": "ru" }"#;

struct Rig {
    dir: PathBuf,
    path: PathBuf,
    disk: Arc<Refusing>,
}

impl Rig {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("afklink-keeper-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).expect("a test dir");
        let path = dir.join("config.json");
        std::fs::write(&path, BY_HAND).expect("written");
        Self {
            dir,
            path,
            disk: Arc::default(),
        }
    }

    /// What a start reads, on a disk that refuses nothing it does not need.
    fn start(&self) -> Config {
        Config::load_or_create_on(self.path.clone(), self.disk.clone()).expect("loads")
    }

    fn claimed(&self) -> Config {
        let config = self.start();
        config.claim_saves();
        config
    }

    /// Another program holds the file without sharing writes: neither way in.
    fn held(&self, on: bool) {
        self.disk.replace.store(on, SeqCst);
        self.disk.in_place.store(on, SeqCst);
    }

    /// Every file of the folder with its content.
    fn files(&self) -> std::collections::BTreeMap<String, Vec<u8>> {
        std::fs::read_dir(&self.dir)
            .expect("listed")
            .map(|e| e.expect("an entry"))
            .map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                (name, std::fs::read(e.path()).expect("read"))
            })
            .collect()
    }

    fn copies(&self) -> usize {
        copies_of(&self.path).expect("listed").len()
    }

    /// Only config.json is left, and a start reads `name` from it.
    fn settled(&self, name: &str) {
        assert_eq!(self.files().keys().collect::<Vec<_>>(), ["config.json"]);
        assert_eq!(self.start().name, name);
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn named(config: &mut Config, name: &str) -> Saved {
    config.name = name.into();
    config.save()
}

/// The process is gone, its worker with it: whatever the disk allows from here on, it writes nothing.
fn gone(config: Config) {
    let keeper = Arc::downgrade(&config.keeper());
    drop(config);
    until("the worker's last turn", Duration::from_secs(2), || {
        keeper.strong_count() == 0
    });
}

/// The exit's try: the fallback at once, one round.
fn at_exit(config: &Config) -> Saved {
    config.keeper().flush(Instant::now(), "a test").0
}

fn until(what: &str, limit: Duration, done: impl Fn() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < limit, "{what}: not within {limit:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A file nobody lets us write, right after an access was taken away: the save answers at once and
/// has left a copy, so a process that dies the next moment gives nothing back; and the file has it
/// all once it is let go.
#[test]
fn a_held_file_costs_nothing_and_is_written_once_it_is_let_go() {
    let rig = Rig::new();
    let mut config = rig.claimed();
    config.whole_screen_guests = [1, 2].into();
    assert_eq!(config.save(), Saved::Written);
    let before = std::fs::read(&rig.path).expect("read");
    rig.held(true);
    config.whole_screen_guests.remove(&2);
    let key = crate::viewer_keys::KeyId::parse("YVhNhIO0oNUQ7QGNmdFedcd_rhVoZvM1gcz8RJ9fEcI");
    let pass = PausePass::from([key.expect("a key id")]);
    config.set_pause(true, pass.clone());
    config.game_only = true;
    config.game_only_for_guests = true;
    let asked = Instant::now();
    assert_eq!(named(&mut config, "New"), Saved::Beside);
    assert!(asked.elapsed() < Duration::from_millis(500), "no waiting");
    assert!(config.keeper().only_in_memory().is_none());
    assert_eq!(rig.copies(), 1);
    assert_eq!(std::fs::read(&rig.path).expect("read"), before);
    let next = rig.start();
    assert_eq!(next.name, "New");
    assert_eq!(next.whole_screen_guests, [1].into());
    assert!(next.paused && next.game_only && next.game_only_for_guests);
    assert_eq!(next.pause_pass, pass);
    until("the count", Duration::from_secs(4), || {
        rig.disk.reported() == [(1, 0, false)]
    });
    assert!(asked.elapsed() >= REPLACE_FOR);
    rig.held(false);
    until("the write", Duration::from_secs(8), || {
        rig.disk.reported().last() == Some(&(1, 1, false))
    });
    assert_eq!(rig.disk.why(), Some(SettingsSaveWhy::Held));
    rig.settled("New");
    until("the worker's end", Duration::from_secs(1), || {
        lock(&config.keeper().book).worker.is_none()
    });
}

/// The file held for long, the retries far apart: an access taken away now does not wait out the
/// pause, though its first try cannot leave a copy either.
#[test]
fn a_new_value_does_not_wait_out_an_old_pause() {
    let rig = Rig::new();
    let mut config = rig.claimed();
    rig.held(true);
    assert_eq!(named(&mut config, "One"), Saved::Beside);
    let keeper = config.keeper();
    lock(&keeper.book).pause = RETRY_PAUSE_MAX;
    until("a long pause", Duration::from_secs(8), || {
        let tries = |b: &Book| b.episode.as_ref().map_or(0, |e| e.tries);
        let before = tries(&lock(&keeper.book));
        std::thread::sleep(Duration::from_millis(1700));
        before == tries(&lock(&keeper.book))
    });
    rig.disk.copy.store(true, SeqCst);
    assert_eq!(named(&mut config, "Two"), Saved::InMemory);
    rig.disk.copy.store(false, SeqCst);
    until("the copy of the new value", Duration::from_secs(1), || {
        keeper.only_in_memory().is_none()
    });
    assert_eq!(rig.start().name, "Two");
}

/// Written by the fallback only after a second of refusals: a failure, and a recovered one.
#[test]
fn a_late_fallback_counts() {
    let rig = Rig::new();
    let mut config = rig.claimed();
    rig.disk.replace.store(true, SeqCst);
    assert_eq!(named(&mut config, "New"), Saved::Beside);
    until("the fallback", Duration::from_secs(4), || {
        rig.disk.reported() == [(1, 1, false)]
    });
    rig.settled("New");
}

/// The copy that names config.json is there and cannot be read: it is waited for, and then the start
/// fails. The value it holds is not lost to the older one in the file.
#[test]
fn a_copy_that_cannot_be_read_is_never_passed_over() {
    let rig = Rig::new();
    let mut config = rig.claimed();
    rig.held(true);
    named(&mut config, "New");
    assert_eq!(at_exit(&config), Saved::Beside);
    gone(config);
    rig.disk.read_copy.store(true, SeqCst);
    let started = Instant::now();
    assert!(Config::load_or_create_on(rig.path.clone(), rig.disk.clone()).is_err());
    assert!(started.elapsed() >= REPLACE_FOR);
    assert_eq!(rig.copies(), 1);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(200));
            rig.disk.read_copy.store(false, SeqCst);
        });
        assert_eq!(rig.start().name, "New", "let go in time");
    });
    // One that reads and is no settings is passed over.
    std::fs::write(&copies_of(&rig.path).expect("listed")[0], b"{").expect("spoiled");
    assert_eq!(rig.start().name, "PC");
}

/// A hold of a moment is retried and counts as no failure.
#[test]
fn a_moments_hold_is_no_failure() {
    let rig = Rig::new();
    let mut config = rig.claimed();
    rig.held(true);
    assert_eq!(named(&mut config, "New"), Saved::Beside);
    rig.held(false);
    until("the write", Duration::from_secs(1), || {
        !lock(&config.keeper().book).waiting()
    });
    rig.settled("New");
    assert_eq!(rig.disk.reported(), []);
}

/// The file cannot be replaced but can be written: over in place, the tail of a longer old text
/// blank, and the padded file is the same settings to the next save.
#[test]
fn a_file_that_cannot_be_replaced_is_written_over_in_place() {
    let rig = Rig::new();
    let mut config = rig.claimed();
    assert_eq!(named(&mut config, &"L".repeat(60)), Saved::Written);
    let long = std::fs::metadata(&rig.path).expect("there").len();
    rig.disk.replace.store(true, SeqCst);
    assert_eq!(named(&mut config, "S"), Saved::Beside);
    assert_eq!(at_exit(&config), Saved::Written);
    assert_eq!(std::fs::metadata(&rig.path).expect("there").len(), long);
    rig.settled("S");
    assert_eq!(config.save(), Saved::Written, "it has them already");
    // And the temporary file itself held: in place without a copy, nothing left behind.
    rig.disk.copy.store(true, SeqCst);
    assert_eq!(named(&mut config, "T"), Saved::InMemory);
    assert_eq!(at_exit(&config), Saved::Written);
    rig.settled("T");
}

/// A full disk: what fits in the file goes in place at once; what does not is only in memory, the
/// file whole, and is written when there is room.
#[test]
fn a_full_disk_takes_what_fits_and_keeps_the_file_whole() {
    let rig = Rig::new();
    let mut config = rig.claimed();
    assert_eq!(named(&mut config, &"L".repeat(40)), Saved::Written);
    rig.disk.full.store(true, SeqCst);
    assert_eq!(named(&mut config, "S"), Saved::Written);
    assert_eq!(rig.start().name, "S");
    let before = rig.files();
    assert_eq!(named(&mut config, &"N".repeat(60)), Saved::InMemory);
    assert_eq!(at_exit(&config), Saved::InMemory);
    assert_eq!(rig.files(), before, "nothing of the file is lost");
    assert_eq!(rig.disk.reported(), [(1, 0, true)], "left at the exit");
    assert_eq!(rig.disk.why(), Some(SettingsSaveWhy::NoSpace));
    let waits = config.keeper().only_in_memory().expect("not on the disk");
    let real = rig.dir.canonicalize().expect("there");
    let drive = real
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .get(..2)
        .map(String::from);
    assert_eq!(waits.full_drive, drive.filter(|_| cfg!(windows)));
    rig.disk.full.store(false, SeqCst);
    assert_eq!(at_exit(&config), Saved::Written);
    rig.settled(&"N".repeat(60));
    assert_eq!(rig.disk.reported().last(), Some(&(1, 1, false)));
}

/// The disk fills while a held file's change waits in the copy, and has room again while the file
/// and the folder refuse: the drive is said while it is the drive, and what is lost is counted for
/// what lost it.
#[test]
fn the_reason_follows_what_refuses() {
    let rig = Rig::new();
    let mut config = rig.claimed();
    rig.held(true);
    assert_eq!(named(&mut config, "Held"), Saved::Beside);
    assert_eq!(at_exit(&config), Saved::Beside);
    assert_eq!(rig.disk.why(), Some(SettingsSaveWhy::Held));
    rig.disk.full.store(true, SeqCst);
    assert_eq!(named(&mut config, "Full"), Saved::InMemory);
    assert_eq!(rig.disk.reported().last(), Some(&(1, 0, true)));
    assert_eq!(rig.disk.why(), Some(SettingsSaveWhy::NoSpace));
    let keeper = config.keeper();
    let drive = || keeper.only_in_memory().expect("in memory").full_drive;
    assert_eq!(drive().is_some(), cfg!(windows));
    lock(&keeper.in_memory)
        .as_mut()
        .expect("in memory")
        .full_drive = Some("X:".into());
    rig.disk.copy.store(true, SeqCst);
    rig.disk.full.store(false, SeqCst);
    at_exit(&config);
    assert_eq!(drive(), None, "there is room");
    rig.disk.copy.store(false, SeqCst);
    rig.held(false);
    assert_eq!(at_exit(&config), Saved::Written);
    rig.settled("Full");
}

/// The reason is the refused file's, whatever the error is wrapped in.
#[test]
fn why_no_new_file_could_be_made() {
    for (kind, why) in [
        (ErrorKind::StorageFull, SettingsSaveWhy::NoSpace),
        (ErrorKind::QuotaExceeded, SettingsSaveWhy::NoSpace),
        (ErrorKind::PermissionDenied, SettingsSaveWhy::NoAccess),
        (ErrorKind::NotFound, SettingsSaveWhy::Other),
    ] {
        let e = Err::<(), _>(Error::from(kind)).context("write it");
        assert_eq!(why_no_file(&e.expect_err("refused")), why, "{kind:?}");
    }
}

/// The folder gone: only in memory, the folder not made again; back, and written.
#[test]
fn a_folder_that_is_gone_is_waited_for() {
    let rig = Rig::new();
    let mut config = rig.claimed();
    let away = rig.dir.with_extension("away");
    std::fs::rename(&rig.dir, &away).expect("away");
    assert_eq!(named(&mut config, "New"), Saved::InMemory);
    assert_eq!(at_exit(&config), Saved::InMemory);
    assert!(!rig.dir.exists());
    assert_eq!(rig.disk.why(), Some(SettingsSaveWhy::Other));
    let waits = config.keeper().only_in_memory().expect("not on the disk");
    assert_eq!(waits.full_drive, None);
    std::fs::rename(&away, &rig.dir).expect("back");
    assert_eq!(at_exit(&config), Saved::Written);
    rig.settled("New");
}

/// A newer save while an older one waits: the copy follows it, and there is one.
#[test]
fn a_newer_save_takes_the_place_of_the_one_that_waits() {
    let rig = Rig::new();
    let mut config = rig.claimed();
    rig.held(true);
    named(&mut config, "One");
    assert_eq!(at_exit(&config), Saved::Beside);
    assert_eq!(named(&mut config, "Two"), Saved::Beside);
    assert_eq!(rig.copies(), 1);
    assert_eq!(rig.start().name, "Two");
    rig.held(false);
    assert_eq!(at_exit(&config), Saved::Written);
    rig.settled("Two");
}

/// Changed and changed back while the file is held: the copy of the change goes, the file is not
/// written. A copy that cannot go would be taken, so that is not finished.
#[test]
fn a_change_taken_back_ends_the_wait() {
    let rig = Rig::new();
    let mut config = rig.claimed();
    assert_eq!(named(&mut config, "Old"), Saved::Written);
    let before = rig.files();
    rig.held(true);
    named(&mut config, "New");
    assert_eq!(at_exit(&config), Saved::Beside);
    rig.disk.remove_copy.store(true, SeqCst);
    assert_eq!(named(&mut config, "Old"), Saved::InMemory);
    rig.disk.remove_copy.store(false, SeqCst);
    assert_eq!(at_exit(&config), Saved::Written);
    assert!(config.keeper().only_in_memory().is_none());
    assert_eq!(rig.files(), before);
}

/// A copy that cannot be removed after the value is in the file: not finished, and said so, until it
/// goes. It names an older content, so a start in between has the value.
#[test]
fn a_stale_copy_is_waited_out() {
    let rig = Rig::new();
    let mut config = rig.claimed();
    let of_what_it_held = copy_path(&rig.path, &fingerprint(BY_HAND.as_bytes()));
    std::fs::write(of_what_it_held, BY_HAND.replace("PC", "Bb")).expect("a copy");
    rig.disk.remove_copy.store(true, SeqCst);
    assert_eq!(named(&mut config, "Cc"), Saved::InMemory);
    assert_eq!(rig.start().name, "Cc");
    rig.disk.remove_copy.store(false, SeqCst);
    assert_eq!(at_exit(&config), Saved::Written);
    rig.settled("Cc");
}

/// The value is written over in place while its copy cannot be removed: in the file and not clean
/// is not finished, whatever that copy holds — changed back then, the copy names what the file
/// holds, and a start would take it. A process gone meanwhile: the next one has the value, and
/// clears up.
#[test]
fn a_value_in_the_file_does_not_count_on_its_copy() {
    let rig = Rig::new();
    let mut config = rig.claimed();
    assert_eq!(named(&mut config, "Old"), Saved::Written);
    rig.disk.replace.store(true, SeqCst);
    rig.disk.remove_copy.store(true, SeqCst);
    assert_eq!(named(&mut config, "New"), Saved::Beside);
    assert_eq!(at_exit(&config), Saved::InMemory);
    assert_eq!(rig.copies(), 1);
    assert_eq!(lock(&config.keeper().book).copy, None);
    gone(config);
    assert_eq!(rig.start().name, "New");
    rig.disk.replace.store(false, SeqCst);
    rig.disk.remove_copy.store(false, SeqCst);
    let next = rig.claimed();
    until("the claim's work", Duration::from_secs(2), || {
        !lock(&next.keeper().book).waiting()
    });
    rig.settled("New");
}

/// A process still at work puts the copy in place after a start has read config.json and before it
/// reads the copy: the start has the new value, not the one it read first.
#[test]
fn a_copy_put_in_place_during_a_start_is_not_missed() {
    let rig = Rig::new();
    let mut config = rig.claimed();
    rig.held(true);
    assert_eq!(named(&mut config, "New"), Saved::Beside);
    gone(config);
    let copy = copies_of(&rig.path).expect("listed")[0].clone();
    let path = rig.path.clone();
    let disk = rig.disk.clone();
    *lock(&rig.disk.before_copy_read) = Some(Box::new(move || {
        std::fs::rename(copy, path).expect("put in place");
        // And another program looks at the new file for a moment, sharing nothing.
        disk.read_file.store(true, SeqCst);
        std::thread::spawn(move || {
            std::thread::sleep(REPLACE_PAUSE_FIRST / 2);
            disk.read_file.store(false, SeqCst);
        });
    }));
    assert_eq!(rig.start().name, "New");
    assert!(lock(&rig.disk.before_copy_read).is_none(), "it happened");
}

/// A copy another build wrote, with a key this one drops, put in place as it is: the next copy
/// names that text, though config.json cannot be read by then.
#[test]
fn a_copy_of_another_builds_text_is_named_right_after() {
    let rig = Rig::new();
    let copy = copy_path(&rig.path, &fingerprint(BY_HAND.as_bytes()));
    let text = BY_HAND.replace("\"PC\"", "\"Theirs\", \"of_another_build\": 1");
    std::fs::write(copy, &text).expect("a copy");
    let mut config = rig.claimed();
    until("the claim's work", Duration::from_secs(2), || {
        !lock(&config.keeper().book).waiting()
    });
    assert_eq!(std::fs::read(&rig.path).expect("read"), text.as_bytes());
    rig.held(true);
    rig.disk.read_file.store(true, SeqCst);
    assert_eq!(named(&mut config, "New"), Saved::Beside);
    gone(config);
    rig.disk.read_file.store(false, SeqCst);
    assert_eq!(rig.start().name, "New");
}

/// Only what is named and made as our copies are is one: anything else a person keeps beside the
/// file is neither read nor removed.
#[test]
fn a_persons_files_are_no_copies() {
    let rig = Rig::new();
    let others = [
        "config.json.next-backup",
        "config.json.next-0123456789ABCDEF",
        "config.json.next-0123456789abcdef0",
        "config.json.next-0123456789abcde",
    ];
    for name in others {
        std::fs::write(rig.dir.join(name), BY_HAND.replace("PC", "Theirs")).expect("written");
    }
    std::fs::create_dir(rig.dir.join("config.json.next-fedcba9876543210")).expect("a folder");
    assert_eq!(rig.copies(), 0);
    let mut config = rig.claimed();
    assert_eq!(named(&mut config, "New"), Saved::Written);
    assert!(others.iter().all(|name| rig.dir.join(name).exists()));
    std::fs::write(&rig.path, b"{").expect("torn");
    assert!(Config::load_or_create_at(rig.path.clone()).is_err());
}

/// A folder that cannot be listed may hide a copy: not finished until it can be.
#[cfg(unix)]
#[test]
fn a_folder_that_cannot_be_listed_is_not_clean() {
    use std::os::unix::fs::PermissionsExt as _;
    let rig = Rig::new();
    let mut config = rig.claimed();
    let mode = |mode| {
        std::fs::set_permissions(&rig.dir, std::fs::Permissions::from_mode(mode)).expect("set");
    };
    mode(0o300);
    assert_eq!(named(&mut config, "New"), Saved::InMemory);
    mode(0o700);
    assert_eq!(at_exit(&config), Saved::Written);
    rig.settled("New");
}

/// A process that has not claimed the file, while another's copy stands: it saves and is on its way
/// out, and touches neither. What it counted waits for the claim.
#[test]
fn an_unclaimed_process_leaves_the_file_and_the_copy() {
    let rig = Rig::new();
    let mut config = rig.claimed();
    rig.held(true);
    assert_eq!(named(&mut config, "New"), Saved::Beside);
    gone(config);
    rig.held(false);
    let before = rig.files();
    let mut second = rig.start();
    assert_eq!(named(&mut second, "Second"), Saved::InMemory);
    assert_eq!(at_exit(&second), Saved::InMemory);
    assert_eq!(rig.files(), before);
    assert_eq!(rig.disk.reported(), []);
    rig.held(true);
    second.claim_saves();
    assert_eq!(rig.disk.reported()[0], (1, 0, true));
}

/// The first process leaves its copy while a second launch is writing: that copy is not the second
/// one's to remove before the claim.
#[test]
fn a_copy_made_during_an_unclaimed_write_stays() {
    let rig = Rig::new();
    let mut second = rig.start();
    let hang = lock(&rig.disk.hang);
    let saving = std::thread::spawn(move || {
        let saved = named(&mut second, "Second");
        (saved, second)
    });
    // The second one's temporary file is there: it is at the replace.
    until("the write", Duration::from_secs(2), || {
        rig.files().len() == 2
    });
    let theirs = copy_path(&rig.path, &fingerprint(b"what the first one read"));
    std::fs::write(&theirs, BY_HAND).expect("written");
    drop(hang);
    let (saved, second) = saving.join().expect("no panic");
    assert_eq!(saved, Saved::InMemory);
    assert!(theirs.exists());
    second.claim_saves();
    until("the claim", Duration::from_secs(2), || rig.copies() == 0);
    rig.settled("Second");
}

/// A second launch while the first one's change waits beside the file: it reads the change and
/// touches nothing, its own load-time repairs included.
#[test]
fn a_second_load_changes_nothing_on_the_disk() {
    let rig = Rig::new();
    let mut config = rig.claimed();
    rig.held(true);
    // A value the load repairs, and saves.
    config.log_level = Some("warn".into());
    named(&mut config, "New");
    assert_eq!(at_exit(&config), Saved::Beside);
    gone(config);
    rig.held(false);
    let before = rig.files();
    let second = rig.start();
    assert_eq!(second.name, "New");
    assert_eq!(second.log_level.as_deref(), Some("info"), "repaired");
    assert_eq!(rig.files(), before);
    drop(second);
    // The one instance: the repair goes to the file, the copy goes.
    let next = rig.claimed();
    until("the claim's work", Duration::from_secs(2), || {
        rig.copies() == 0 && !lock(&next.keeper().book).waiting()
    });
    rig.settled("New");
}

/// config.json changed by hand after the copy: the hand's change stands, and the claim removes the
/// copy without a touch to the file.
#[test]
fn a_change_by_hand_wins_over_the_copy() {
    let rig = Rig::new();
    let mut config = rig.claimed();
    rig.held(true);
    named(&mut config, "New");
    assert_eq!(at_exit(&config), Saved::Beside);
    gone(config);
    let by_hand = BY_HAND.replace("PC", "Hand");
    std::fs::write(&rig.path, &by_hand).expect("edited");
    rig.held(false);
    let next = rig.start();
    assert_eq!(next.name, "Hand");
    assert_eq!(rig.copies(), 1, "not before the claim");
    next.claim_saves();
    until("the copy's end", Duration::from_secs(2), || {
        rig.copies() == 0
    });
    assert_eq!(std::fs::read(&rig.path).expect("read"), by_hand.as_bytes());
}

/// config.json cut short or never finished: the copy that reads is taken; without one the load
/// fails as it did. Zeros behind a whole text are nothing.
#[test]
fn a_torn_file_gives_way_to_the_copy() {
    let rig = Rig::new();
    let mut config = rig.claimed();
    rig.held(true);
    named(&mut config, "New");
    assert_eq!(at_exit(&config), Saved::Beside);
    gone(config);
    rig.held(false);
    // The length reserved, nothing written yet: still the content the copy names.
    std::fs::write(&rig.path, [BY_HAND.as_bytes(), &[0; 40]].concat()).expect("zeros");
    assert_eq!(rig.start().name, "New");
    for torn in [&b""[..], &[0; 300], b"{\"device_id\": \"84"] {
        std::fs::write(&rig.path, torn).expect("torn");
        assert_eq!(rig.start().name, "New");
    }
    let next = rig.claimed();
    until("the file", Duration::from_secs(2), || {
        !lock(&next.keeper().book).waiting()
    });
    rig.settled("New");
    std::fs::write(&rig.path, b"{\"device_id\": \"84").expect("torn");
    assert!(Config::load_or_create_at(rig.path.clone()).is_err());
    std::fs::write(&rig.path, [BY_HAND.as_bytes(), &[0; 40]].concat()).expect("zeros");
    assert_eq!(rig.start().name, "PC");
}

/// No config.json: a new device, whatever copy is there; it cannot be made: the start fails.
#[test]
fn a_missing_file_is_a_fresh_start() {
    let rig = Rig::new();
    let mut config = rig.claimed();
    rig.held(true);
    named(&mut config, "New");
    assert_eq!(at_exit(&config), Saved::Beside);
    std::fs::remove_file(&rig.path).expect("removed");
    let fresh = Config::load_or_create_at(rig.path.clone()).expect("made");
    assert!(fresh.created());
    assert_ne!(fresh.device_id, config.device_id);
    fresh.claim_saves();
    until("the copy's end", Duration::from_secs(2), || {
        rig.copies() == 0
    });
    let nowhere = rig.dir.join("no such folder").join("config.json");
    assert!(Config::load_or_create_at(nowhere).is_err());
}

/// While a retry of a value that is safe beside the file hangs, holding the book, a value saved
/// after it waits — and the window learns that this one is not saved. It is the one that lands.
#[test]
fn a_write_that_hangs_is_seen_from_outside() {
    let rig = Rig::new();
    let mut config = rig.claimed();
    let keeper = config.keeper();
    rig.held(true);
    named(&mut config, "One");
    assert_eq!(at_exit(&config), Saved::Beside);
    let hang = lock(&rig.disk.hang);
    until("the hang", Duration::from_secs(4), || {
        let held = || keeper.book.try_lock().is_err();
        held() && {
            std::thread::sleep(Duration::from_millis(100));
            held()
        }
    });
    rig.held(false);
    assert!(keeper.only_in_memory().is_none());
    let second = std::thread::spawn(move || named(&mut config, "Two"));
    until("the second save", Duration::from_secs(2), || {
        keeper.only_in_memory().is_some()
    });
    drop(hang);
    assert_eq!(second.join().expect("no panic"), Saved::Written);
    assert!(keeper.only_in_memory().is_none());
    rig.settled("Two");
}

/// The files Windows refuses, held by a second handle as another program would.
#[cfg(windows)]
mod windows {
    use std::os::windows::fs::OpenOptionsExt;

    use super::*;

    const READ: u32 = 1;
    const WRITE: u32 = 2;

    fn hold(path: &Path, share: u32) -> std::fs::File {
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(share)
            .open(path)
            .expect("held")
    }

    #[test]
    fn a_file_held_by_another_program() {
        for (share, kept) in [
            (READ | WRITE, Saved::Written),
            (READ, Saved::Beside),
            (0, Saved::Beside),
        ] {
            let rig = Rig::new();
            let mut config = rig.claimed();
            let holder = hold(&rig.path, share);
            assert_eq!(named(&mut config, "New"), Saved::Beside, "share {share}");
            assert_eq!(at_exit(&config), kept, "share {share}");
            drop(holder);
            assert_eq!(rig.start().name, "New", "share {share}");
            assert_eq!(at_exit(&config), Saved::Written, "share {share}");
            rig.settled("New");
        }
    }

    #[test]
    fn a_read_only_file() {
        let rig = Rig::new();
        let mut config = rig.claimed();
        let read_only = |on| {
            let mut rights = rig.path.metadata().expect("there").permissions();
            rights.set_readonly(on);
            std::fs::set_permissions(&rig.path, rights).expect("set");
        };
        read_only(true);
        assert_eq!(named(&mut config, "New"), Saved::Beside);
        assert_eq!(at_exit(&config), Saved::Beside);
        assert_eq!(rig.start().name, "New");
        read_only(false);
        assert_eq!(at_exit(&config), Saved::Written);
        rig.settled("New");
    }

    /// The copy the next start needs, held without read sharing as it starts.
    #[test]
    fn a_copy_held_at_the_start() {
        let rig = Rig::new();
        let mut config = rig.claimed();
        rig.held(true);
        named(&mut config, "New");
        assert_eq!(at_exit(&config), Saved::Beside);
        gone(config);
        let holder = hold(&copies_of(&rig.path).expect("listed")[0], 0);
        assert!(Config::load_or_create_at(rig.path.clone()).is_err());
        drop(holder);
        assert_eq!(rig.start().name, "New");
    }
}
