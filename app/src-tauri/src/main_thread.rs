//! Which thread is the main thread — Tauri's event loop, where the windows and the tray live and
//! where every command the window calls without `async` runs — so that code called from anywhere can
//! tell whether a Tauri window call would be answered in place or would wait for that thread.
//!
//! From any other thread a window getter (`hwnd()`, `is_visible()`, `current_monitor()`, …) posts a
//! request to the event loop and blocks until the main thread has answered it. Waiting so while
//! holding a lock the main thread takes is a deadlock (`capture_guard`).
//!
//! Recorded once, first thing in `setup`, which Tauri runs on the event loop's thread. Before that —
//! and in the tests, where nothing records it — the thread named `main` counts: Rust names the thread
//! that runs `fn main` so, and Tauri's event loop runs on it.

use std::sync::{Mutex, OnceLock};
use std::thread::ThreadId;
use std::time::Duration;

use tauri::{AppHandle, Runtime};
use tokio::sync::oneshot;

/// The main thread, once [`note`] has recorded it.
static MAIN: OnceLock<ThreadId> = OnceLock::new();

/// Record the calling thread as the main thread. Called from `setup`, on the event loop's thread.
pub(crate) fn note() {
    let current = std::thread::current();
    match MAIN.set(current.id()) {
        Ok(()) => tracing::debug!(
            thread = ?current.id(),
            name = current.name().unwrap_or("-"),
            "main thread recorded: a window call from any other thread waits for it"
        ),
        Err(_) => tracing::debug!(
            thread = ?current.id(),
            "main thread recorded before in this process; the first record stays"
        ),
    }
}

/// Whether the calling thread is the main thread.
pub(crate) fn is_current() -> bool {
    let current = std::thread::current();
    is_main(MAIN.get().copied(), current.id(), current.name())
}

/// The thread `id` (named `name`) is the main thread: the recorded one, or with none recorded, the
/// one named `main`.
fn is_main(recorded: Option<ThreadId>, id: ThreadId, name: Option<&str>) -> bool {
    match recorded {
        Some(main) => main == id,
        None => name == Some("main"),
    }
}

/// One kind of errand for the main thread ([`ask`]): at most one of them posted and not yet run.
pub(crate) struct AskSlot<T> {
    /// The answer of the errand posted last, while it has not run.
    pending: Mutex<Option<oneshot::Receiver<T>>>,
}

impl<T> AskSlot<T> {
    pub(crate) const fn new() -> Self {
        Self {
            pending: Mutex::new(None),
        }
    }
}

/// Run `f` on the main thread — where window getters belong: from a task on the async runtime each
/// would wait for that thread — and wait for its answer at most `timeout`, without blocking the
/// caller's thread. `None` when there is none in time (logged at warn as `what`) or the errand was
/// dropped unrun. At most one errand of `slot` waits on the main thread: asked again while it waits,
/// that one is waited for again rather than a second posted (then `f` is not run); an answer that
/// came after its wait ended is old news and dropped for a fresh errand.
pub(crate) async fn ask<R: Runtime, T: Send + 'static>(
    app: &AppHandle<R>,
    slot: &AskSlot<T>,
    what: &'static str,
    timeout: Duration,
    f: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    ask_with(slot, what, timeout, f, |errand| {
        app.run_on_main_thread(errand).map_err(|e| e.to_string())
    })
    .await
}

/// [`ask`] with the main thread's queue given (`post`).
async fn ask_with<T: Send + 'static>(
    slot: &AskSlot<T>,
    what: &'static str,
    timeout: Duration,
    f: impl FnOnce() -> T + Send + 'static,
    post: impl FnOnce(Box<dyn FnOnce() + Send>) -> Result<(), String>,
) -> Option<T> {
    let earlier = afklink_core::lock(&slot.pending).take();
    let earlier = earlier.and_then(|mut rx| match rx.try_recv() {
        Err(oneshot::error::TryRecvError::Empty) => {
            tracing::debug!(
                what,
                "main thread: the last errand has not run yet; waiting for that one"
            );
            Some(rx)
        }
        // Answered after its wait ended (old news), or dropped: a fresh errand.
        _ => None,
    });
    let mut rx = match earlier {
        Some(rx) => rx,
        None => {
            let (tx, rx) = oneshot::channel();
            let errand: Box<dyn FnOnce() + Send> = Box::new(move || {
                // An error here is the waiter gone; its timeout was logged.
                let _ = tx.send(f());
            });
            if let Err(e) = post(errand) {
                tracing::warn!(what, "main thread: the errand not posted: {e}");
                return None;
            }
            rx
        }
    };
    match tokio::time::timeout(timeout, &mut rx).await {
        Ok(Ok(answer)) => Some(answer),
        Ok(Err(_)) => {
            tracing::debug!(what, "main thread: the errand was dropped unrun");
            None
        }
        Err(_) => {
            // Still posted: the next ask of this slot waits for it instead of adding another.
            *afklink_core::lock(&slot.pending) = Some(rx);
            tracing::warn!(
                what,
                timeout_ms = timeout.as_millis() as u64,
                "main thread: no answer in time"
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The recorded thread is the main thread, whatever the names say; with none recorded, the one
    /// named `main` is.
    #[test]
    fn the_recorded_thread_is_the_main_one_else_the_one_named_main() {
        let here = std::thread::current().id();
        let other = std::thread::spawn(|| std::thread::current().id())
            .join()
            .expect("a thread");
        assert!(is_main(Some(here), here, None));
        assert!(!is_main(Some(here), other, Some("main")), "the record wins");
        assert!(is_main(None, other, Some("main")));
        assert!(!is_main(None, here, Some("tokio-runtime-worker")));
        assert!(!is_main(None, here, None));
    }

    type Errand = Box<dyn FnOnce() + Send>;

    fn block_on<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(f)
    }

    const WAIT: Duration = Duration::from_millis(50);

    /// The errand runs where it is posted (another thread here), and its answer comes back.
    #[test]
    fn an_errand_runs_where_posted_and_its_answer_comes_back() {
        let slot = AskSlot::new();
        let elsewhere = |errand: Errand| {
            std::thread::spawn(errand);
            Ok(())
        };
        let caller = std::thread::current().id();
        let ran_on = block_on(ask_with(
            &slot,
            "a test",
            Duration::from_secs(10),
            || std::thread::current().id(),
            elsewhere,
        ));
        assert!(ran_on.is_some_and(|on| on != caller));
    }

    /// No answer in time: `None`, and while that errand waits no second one is posted — the next
    /// ask waits for it; once it has run, a fresh errand is posted.
    #[test]
    fn one_errand_at_a_time_waits_on_a_main_thread_that_does_not_answer() {
        let slot = AskSlot::new();
        let queue: Mutex<Vec<Errand>> = Mutex::new(Vec::new());
        let stuck = |errand: Errand| {
            queue.lock().unwrap().push(errand);
            Ok(())
        };
        assert_eq!(block_on(ask_with(&slot, "a test", WAIT, || 1, stuck)), None);
        let not_posted = |_: Errand| -> Result<(), String> { panic!("a second errand was posted") };
        assert_eq!(
            block_on(ask_with(&slot, "a test", WAIT, || 2, not_posted)),
            None
        );
        assert_eq!(queue.lock().unwrap().len(), 1);
        // The main thread comes back: the old errand runs (its answer is old news).
        let old = queue.lock().unwrap().pop().unwrap();
        old();
        let here = |errand: Errand| {
            errand();
            Ok(())
        };
        assert_eq!(
            block_on(ask_with(&slot, "a test", WAIT, || 3, here)),
            Some(3)
        );
    }

    /// The errand while it still waits is the one answered: asked again, its answer is taken.
    #[test]
    fn a_late_answer_to_the_waiting_errand_is_taken_by_the_next_ask() {
        let slot = AskSlot::new();
        let (hand_tx, hand_rx) = std::sync::mpsc::channel::<Errand>();
        let held = |errand: Errand| {
            hand_tx.send(errand).unwrap();
            Ok(())
        };
        assert_eq!(block_on(ask_with(&slot, "a test", WAIT, || 1, held)), None);
        let errand = hand_rx.recv().unwrap();
        // Runs while the next ask waits on it.
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            errand();
        });
        let not_posted = |_: Errand| -> Result<(), String> { panic!("a second errand was posted") };
        assert_eq!(
            block_on(ask_with(
                &slot,
                "a test",
                Duration::from_secs(10),
                || 2,
                not_posted
            )),
            Some(1)
        );
    }

    /// An errand that cannot be posted, or is dropped unrun: `None`, and nothing is left waiting.
    #[test]
    fn an_errand_not_posted_or_dropped_is_none_and_leaves_nothing_waiting() {
        let slot = AskSlot::new();
        let refused = |_: Errand| Err("the event loop is gone".to_string());
        assert_eq!(
            block_on(ask_with(&slot, "a test", WAIT, || 1, refused)),
            None
        );
        let dropped = |errand: Errand| {
            drop(errand);
            Ok(())
        };
        assert_eq!(
            block_on(ask_with(&slot, "a test", WAIT, || 2, dropped)),
            None
        );
        let here = |errand: Errand| {
            errand();
            Ok(())
        };
        assert_eq!(
            block_on(ask_with(&slot, "a test", WAIT, || 3, here)),
            Some(3)
        );
    }
}
