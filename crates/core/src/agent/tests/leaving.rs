//! What a leaving process hands to the next start (`hand_over_settings`), and how long it waits.

use std::sync::atomic::Ordering::SeqCst;

use super::*;
use crate::config::keeper::tests::Refusing;
use crate::goodbye::GoodbyeReason;

/// An agent on a disk that refuses what the test says, its writes claimed.
fn on_a_disk() -> (Agent, AgentControl, Arc<Refusing>, std::path::PathBuf) {
    let disk = Arc::new(Refusing::default());
    let (agent, control) = test_agent_on(disk.clone(), |_| {});
    let path = {
        let c = lock(&control.config);
        c.claim_saves();
        c.path().expect("a file").to_path_buf()
    };
    (agent, control, disk, path)
}

fn refuse(disk: &Refusing, on: bool) {
    disk.replace.store(on, SeqCst);
    disk.in_place.store(on, SeqCst);
}

fn leave(control: &AgentControl) -> Duration {
    let started = Instant::now();
    control.leave_blocking(GoodbyeReason::Quit, Duration::from_millis(50));
    started.elapsed()
}

fn next_start(path: &std::path::Path) -> Config {
    Config::load_or_create_at(path.to_path_buf()).expect("reloads")
}

/// The kill switch pressed right before the exit, its own save not run yet, and a person whose
/// removal found the config held: both are in force at the next start, on a file held by another
/// program too; handed over at the request to exit as well as on leaving.
#[test]
fn an_exit_hands_over_the_pause_and_the_removals() {
    for (held, at_request) in [(false, false), (true, false), (false, true), (true, true)] {
        let (_agent, control, disk, path) = on_a_disk();
        lock(&control.config).whole_screen_guests = [2, 3].into();
        lock(&control.config).save();
        lock(&control.state).paused = true;
        control.game_access.take_off(|id| id == 2, "a test");
        refuse(&disk, held);
        if at_request {
            control.hand_over_settings_blocking("a test");
        } else {
            leave(&control);
        }
        let next = next_start(&path);
        assert!(next.paused, "held: {held}");
        assert_eq!(next.whole_screen_guests, [3].into(), "held: {held}");
    }
}

/// Nothing changed in the run: a file formatted by hand is left to the byte, a list a pause that is
/// over had included. A sleep is no exit.
#[test]
fn an_exit_leaves_an_unchanged_file_alone() {
    let (agent, control, _, path) = on_a_disk();
    let mut json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).expect("read")).expect("json");
    json["pause_pass"] = serde_json::json!(["k".repeat(43)]);
    let by_hand = json.to_string();
    drop((agent, control));
    let (_agent, control) = {
        let disk = Arc::new(Refusing::default());
        test_agent_from(disk, &by_hand)
    };
    let path = lock(&control.config).path().expect("a file").to_path_buf();
    lock(&control.config).claim_saves();
    leave(&control);
    assert_eq!(std::fs::read_to_string(&path).expect("read"), by_hand);
    lock(&control.state).paused = true;
    control.leave_blocking(GoodbyeReason::Sleep, Duration::from_millis(50));
    assert_eq!(std::fs::read_to_string(&path).expect("read"), by_hand);
}

/// A disk that hangs holds each exit for its bound, not past it, and the window still says that
/// the change is not saved. A file that only refuses is not waited for once the copy stands.
#[test]
fn an_exit_does_not_wait_for_a_disk_that_hangs() {
    let bound = EXIT_END_BUDGET + SETTINGS_BUDGET + Duration::from_millis(400);
    let (_agent, control, disk, path) = on_a_disk();
    let hang = lock(&disk.hang);
    lock(&control.state).paused = true;
    for _ in 0..2 {
        let took = leave(&control);
        assert!(took >= SETTINGS_BUDGET && took < bound, "{took:?}");
    }
    assert_eq!(
        control.keep_pause_blocking("a test"),
        PauseKept::NotSaved("not done in time".into())
    );
    assert!(
        control.settings_unsaved().is_some(),
        "three seconds have passed"
    );
    drop(hang);
    for _ in 0..200 {
        if control.settings_unsaved().is_none() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(next_start(&path).paused);
    // Refused, but beside the file: durable at once.
    refuse(&disk, true);
    lock(&control.config).name = "New".into();
    let took = leave(&control);
    assert!(took < EXIT_END_BUDGET + SETTINGS_BUDGET / 2, "{took:?}");
    assert_eq!(next_start(&path).name, "New");
    assert_eq!(control.keep_pause_blocking("a test"), PauseKept::Saved);
}

/// A write of the pause, the exit's too, waits for the one under way before it reads the state: read
/// earlier, what it writes could be older than what is in the file.
#[test]
fn a_write_of_the_pause_reads_the_state_in_its_turn() {
    for at_exit in [false, true] {
        let (_agent, control, _, path) = on_a_disk();
        lock(&control.state).paused = true;
        std::thread::scope(|scope| {
            let under_way = lock(&control.pause_writes);
            let writer = scope.spawn(|| {
                if at_exit {
                    control.hand_over("a test").wait();
                } else {
                    persist_pause(
                        &control.config,
                        &control.state,
                        &control.pause_writes,
                        "a test",
                    );
                }
            });
            std::thread::sleep(Duration::from_millis(100));
            assert!(!writer.is_finished(), "at exit: {at_exit}");
            lock(&control.state).paused = false;
            drop(under_way);
        });
        assert!(!next_start(&path).paused, "at exit: {at_exit}");
    }
}
