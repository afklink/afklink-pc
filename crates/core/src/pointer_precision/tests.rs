// The panic test panics a session's task on purpose.
#![allow(clippy::panic)]

use super::*;

pub(crate) const ON: [i32; 3] = [6, 10, 1];
const OFF: [i32; 3] = [0, 0, 0];

/// A PC: the live value, the stored one, the marker, every call in order, and calls told to fail.
#[derive(Default)]
pub(crate) struct Fake {
    pub(crate) live: [i32; 3],
    pub(crate) stored: [i32; 3],
    pub(crate) marker: bool,
    pub(crate) calls: Vec<String>,
    fail_set: bool,
    fail_marker: bool,
    fail_stored: bool,
}

pub(crate) type FakePc = Arc<Mutex<Fake>>;

struct System(FakePc);

impl PrecisionSystem for System {
    fn set_live(&self, value: Acceleration) -> Result<(), String> {
        let mut pc = lock(&self.0);
        pc.calls.push(format!("set_live {:?}", value.0));
        if pc.fail_set {
            return Err("refused".into());
        }
        pc.live = value.0;
        Ok(())
    }

    fn stored(&self) -> Result<Acceleration, String> {
        let mut pc = lock(&self.0);
        pc.calls.push("stored".into());
        if pc.fail_stored {
            return Err("unreadable".into());
        }
        Ok(Acceleration(pc.stored))
    }

    fn write_marker(&self) -> Result<(), String> {
        let mut pc = lock(&self.0);
        pc.calls.push("write_marker".into());
        if pc.fail_marker {
            return Err("disk full".into());
        }
        pc.marker = true;
        Ok(())
    }

    fn delete_marker(&self) -> Result<(), String> {
        let mut pc = lock(&self.0);
        pc.calls.push("delete_marker".into());
        pc.marker = false;
        Ok(())
    }

    fn marker_exists(&self) -> Result<bool, String> {
        let mut pc = lock(&self.0);
        pc.calls.push("marker_exists".into());
        Ok(pc.marker)
    }
}

/// A hold on a PC whose stored and live values are `stored`.
pub(crate) fn rig(stored: [i32; 3]) -> (Arc<PointerPrecisionHold>, FakePc) {
    let pc: FakePc = Arc::new(Mutex::new(Fake {
        live: stored,
        stored,
        ..Fake::default()
    }));
    let hold = Arc::new(PointerPrecisionHold::new(Box::new(System(pc.clone()))));
    (hold, pc)
}

/// The calls since the last look.
pub(crate) fn calls(pc: &FakePc) -> Vec<String> {
    std::mem::take(&mut lock(pc).calls)
}

/// The take that switches off: the stored value read, the marker, then the switch.
const SWITCH: [&str; 3] = ["stored", "write_marker", "set_live [0, 0, 0]"];

#[test]
fn the_first_session_switches_off_the_second_changes_nothing_the_last_gives_back_the_stored_value()
{
    let (hold, pc) = rig(ON);
    let first = hold.acquire();
    // The marker before the switch.
    assert_eq!(calls(&pc), SWITCH);
    assert_eq!(lock(&pc).live, OFF);
    assert!(lock(&pc).marker);

    let second = hold.acquire();
    assert!(calls(&pc).is_empty(), "the second session only counts");

    // The owner changes the setting in Control Panel during the sessions.
    lock(&pc).stored = [4, 8, 1];
    drop(first);
    assert!(calls(&pc).is_empty(), "a session is still connected");
    assert_eq!(lock(&pc).live, OFF);

    drop(second);
    // The stored value as it is now, not the one seen at the start; the marker after it.
    assert_eq!(
        calls(&pc),
        ["stored", "set_live [4, 8, 1]", "delete_marker"]
    );
    assert_eq!(lock(&pc).live, [4, 8, 1]);
    assert!(!lock(&pc).marker);
}

#[test]
fn with_acceleration_stored_off_a_take_reads_it_and_does_nothing_else() {
    let (hold, pc) = rig(OFF);
    lock(&pc).live = [1, 2, 0];
    let guard = hold.acquire();
    assert_eq!(calls(&pc), ["stored"], "a read only: no call, no marker");
    assert_eq!(lock(&pc).live, [1, 2, 0], "the live value untouched");
    assert!(!lock(&pc).marker);
    drop(guard);
    assert!(calls(&pc).is_empty(), "nothing to give back");
    assert_eq!(lock(&pc).live, [1, 2, 0]);
}

#[test]
fn a_take_after_the_owner_turned_acceleration_on_mid_session_switches_it_off() {
    let (hold, pc) = rig(OFF);
    let first = hold.acquire();
    calls(&pc);
    {
        let mut pc = lock(&pc);
        pc.stored = ON;
        pc.live = ON;
    }
    // Nothing switches by itself in between: a re-check finds the hold not switched.
    assert!(!hold.found_on());
    assert!(calls(&pc).is_empty());
    let second = hold.acquire();
    assert_eq!(calls(&pc), SWITCH, "the joining session applies the rule");
    drop(first);
    drop(second);
    assert_eq!(lock(&pc).live, ON);
}

#[test]
fn start_up_with_a_marker_applies_the_stored_value_and_deletes_it_without_one_touches_nothing() {
    let (hold, pc) = rig(ON);
    {
        let mut pc = lock(&pc);
        pc.live = OFF;
        pc.marker = true;
    }
    hold.repair_at_startup();
    assert_eq!(
        calls(&pc),
        [
            "marker_exists",
            "stored",
            "set_live [6, 10, 1]",
            "delete_marker"
        ]
    );
    assert_eq!(lock(&pc).live, ON);
    assert!(!lock(&pc).marker);

    hold.repair_at_startup();
    assert_eq!(calls(&pc), ["marker_exists"], "no marker: nothing touched");
}

#[test]
fn a_failed_switch_leaves_the_marker_and_a_joining_session_tries_again() {
    let (hold, pc) = rig(ON);
    lock(&pc).fail_set = true;
    let first = hold.acquire();
    assert_eq!(calls(&pc), SWITCH);
    assert!(lock(&pc).marker, "a marker without a switch is harmless");
    assert_eq!(lock(&pc).live, ON);
    // Not switched: a re-check does nothing.
    assert!(!hold.found_on());
    assert!(calls(&pc).is_empty());

    lock(&pc).fail_set = false;
    let second = hold.acquire();
    assert_eq!(calls(&pc), SWITCH, "the rule applied again");
    assert_eq!(lock(&pc).live, OFF);
    drop(first);
    drop(second);
    assert_eq!(
        calls(&pc),
        ["stored", "set_live [6, 10, 1]", "delete_marker"]
    );
    assert!(!lock(&pc).marker);
}

#[test]
fn a_failed_switch_gives_nothing_back_and_the_next_take_tries_again() {
    let (hold, pc) = rig(ON);
    lock(&pc).fail_set = true;
    let guard = hold.acquire();
    calls(&pc);
    lock(&pc).fail_set = false;
    drop(guard);
    assert!(
        calls(&pc).is_empty(),
        "nothing was switched off: nothing given back"
    );
    assert!(lock(&pc).marker, "left for the next start or give-back");

    let next = hold.acquire();
    assert_eq!(calls(&pc), SWITCH);
    drop(next);
    assert!(!lock(&pc).marker);
}

#[test]
fn a_marker_that_cannot_be_written_leaves_acceleration_on() {
    let (hold, pc) = rig(ON);
    lock(&pc).fail_marker = true;
    let guard = hold.acquire();
    assert_eq!(calls(&pc), ["stored", "write_marker"]);
    assert_eq!(lock(&pc).live, ON);
    drop(guard);
    assert!(calls(&pc).is_empty());
}

#[test]
fn a_give_back_that_fails_leaves_the_marker_for_the_next_start() {
    let (hold, pc) = rig(ON);
    let guard = hold.acquire();
    calls(&pc);
    lock(&pc).fail_stored = true;
    drop(guard);
    assert_eq!(calls(&pc), ["stored"]);
    assert!(lock(&pc).marker, "the next start repairs it");
    assert_eq!(lock(&pc).live, OFF);
    lock(&pc).fail_stored = false;
    hold.repair_at_startup();
    assert_eq!(lock(&pc).live, ON);
    assert!(!lock(&pc).marker);
}

#[test]
fn a_recheck_is_one_call_and_only_while_switched_off() {
    let (hold, pc) = rig(ON);
    assert!(!hold.found_on(), "no session holds: nothing");
    assert!(calls(&pc).is_empty());

    let guard = hold.acquire();
    calls(&pc);
    // A game switches it on again.
    lock(&pc).live = ON;
    assert!(hold.found_on());
    assert_eq!(
        calls(&pc),
        ["set_live [0, 0, 0]"],
        "one call: no stored read, no marker"
    );
    assert_eq!(lock(&pc).live, OFF);

    // A failed re-check is one call too, and the next read tries again.
    lock(&pc).fail_set = true;
    assert!(!hold.found_on());
    assert_eq!(calls(&pc), ["set_live [0, 0, 0]"]);
    lock(&pc).fail_set = false;
    assert!(hold.found_on());
    assert!(lock(&pc).marker);
    calls(&pc);

    drop(guard);
    assert_eq!(lock(&pc).live, ON, "the stored value given back");
    assert!(!lock(&pc).marker);
}

#[test]
fn a_recheck_does_nothing_when_the_hold_did_not_switch() {
    let (hold, pc) = rig(OFF);
    let guard = hold.acquire();
    calls(&pc);
    lock(&pc).live = ON;
    assert!(!hold.found_on());
    assert!(
        calls(&pc).is_empty(),
        "a program's own change is left to it"
    );
    drop(guard);
    assert!(calls(&pc).is_empty());
    assert_eq!(lock(&pc).live, ON);
}

#[test]
fn a_panic_in_a_sessions_task_releases_its_share() {
    let (hold, pc) = rig(ON);
    let shared = hold.clone();
    let task = std::thread::spawn(move || {
        let _guard = shared.acquire();
        panic!("the session's task fails");
    });
    assert!(task.join().is_err());
    assert_eq!(lock(&pc).live, ON, "given back by the guard's drop");
    assert!(!lock(&pc).marker);
    assert_eq!(lock(&hold.state).holders, 0);
}
