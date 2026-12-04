//! The pass over textures picked by index on a thread of its own
//! (`VICTORY_TEXBAG_OFF=1`; off, and off is the path that was there).
//!
//! The pass that uploads the textures shaders pick by a computed index
//! ([`crate::draw`] `heap_textures`) used to run on the thread that records the
//! frame, at the frame's first draw, with a budget of 12 ms
//! (`VICTORY_EARLY_TEXTURES_MS`). In wave328 it took 3.8 ms of every frame and
//! sat in the first draw of the frame's list, which is the draw the title's
//! own timeline waits on; the draws after it were recorded behind that work.
//! The bake path already had a list of its own, run synchronously and with its
//! slots published only after the copy; this is the same for the ordinary
//! pass, on a thread that lives between frames.
//!
//! What is here is the part that needs no device: a bag (thread, mailbox and
//! its counters) and the switch. What a job does to the card is the caller's
//! ([`crate::draw`] `run_pass`): it is handed the job, does the pass with the
//! job's heap and millisecond budget, and returns; only when it has returned
//! does the thread take the next job, so the slots of a frame are published
//! before the next frame's pass begins.
//!
//! Only the newest asking waits. A job is "run the pass", not a list of what
//! to upload: when one is already waiting and a frame's first draw asks again,
//! the new one takes its place, and the slots the dropped one would have
//! served are still due in the queue the passes read — nothing is lost but the
//! frame's turn (late textures, not missing ones).
//!
//! A job is never waited for by the thread that records the frame: [`submit`]
//! takes an uncontended mutex and returns. If the pass fails or panics, the
//! bag closes and says so once in the log, and the caller does the work itself
//! from then on, exactly as before the switch existed.
//!
//! [`submit`]: Bag::submit

use std::any::Any;
use std::sync::{Arc, Condvar, Mutex};

/// How the mailbox took a job ([`Bag::submit`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Taken {
    /// The thread was idle: it begins the pass at once.
    Idle,
    /// The thread is on a pass of an older frame, and none waited: this one
    /// waits behind it.
    Behind,
    /// One was waiting and had not been begun: this one took its place.
    Replaced,
    /// The thread is gone — a pass failed or panicked, it could not be made,
    /// or the bag was stopped. The caller does the work itself, as before.
    Closed,
}

/// Whether the pass goes off the recording thread: `VICTORY_TEXBAG_OFF` set
/// to anything but `0`. Unset, the pass stays where it was, byte for byte.
pub(crate) fn on() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_TEXBAG_OFF") {
        return on;
    }
    asked(std::env::var_os("VICTORY_TEXBAG_OFF").as_deref())
}

/// [`on`] of one value of the switch, apart from the environment: the
/// contract is that nothing but an asking takes the pass off the thread.
pub(crate) fn asked(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_some_and(|v| v != "0")
}

struct Slot<J> {
    job: Option<J>,
    running: bool,
    stop: bool,
    broken: Option<String>,
    /// Askings taken, askings that took the place of one waiting, passes that
    /// returned.
    given: u64,
    replaced: u64,
    run: u64,
}

/// A thread that runs jobs between frames, and the one slot they wait in.
///
/// Dropping the bag stops the thread and waits for the pass under way; the
/// host keeps its bag for the run of the process, so that wait happens at
/// exit and in the tests alone.
pub(crate) struct Bag<J: Send + 'static> {
    inner: Arc<(Mutex<Slot<J>>, Condvar)>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl<J: Send + 'static> Bag<J> {
    /// Makes the bag and its thread (`run` does a job and returns why it could
    /// not, which closes the bag).
    pub(crate) fn start(name: &str, run: impl FnMut(J) -> Result<(), String> + Send + 'static) -> Bag<J> {
        let inner = Arc::new((
            Mutex::new(Slot {
                job: None,
                running: false,
                stop: false,
                broken: None,
                given: 0,
                replaced: 0,
                run: 0,
            }),
            Condvar::new(),
        ));
        let spawned = {
            let inner = Arc::clone(&inner);
            std::thread::Builder::new().name(name.to_owned()).spawn(move || work(&inner, run))
        };
        let bag = Bag { inner, thread: Mutex::new(None) };
        match spawned {
            Ok(thread) => {
                *bag.thread.lock().unwrap_or_else(|e| e.into_inner()) = Some(thread);
            }
            Err(e) => {
                // No thread: every asking is the caller's own, from now on.
                let why = format!("no thread for the texture pass: {e}");
                bag.close(&why);
                tracing::error!(why, "the texture pass stays on the thread that records the frame");
            }
        }
        bag
    }

    /// Gives a job; never waits for a pass. See [`Taken`].
    pub(crate) fn submit(&self, job: J) -> Taken {
        let (lock, ready) = &*self.inner;
        let taken = {
            let mut slot = lock.lock().unwrap_or_else(|e| e.into_inner());
            if slot.stop || slot.broken.is_some() {
                return Taken::Closed;
            }
            slot.given += 1;
            let taken = match (slot.job.is_some(), slot.running) {
                (true, _) => {
                    slot.replaced += 1;
                    Taken::Replaced
                }
                (false, true) => Taken::Behind,
                (false, false) => Taken::Idle,
            };
            slot.job = Some(job);
            taken
        };
        ready.notify_one();
        taken
    }

    /// Askings taken, of them ones that took the place of a waiting job, and
    /// passes that returned.
    pub(crate) fn counts(&self) -> (u64, u64, u64) {
        let slot = self.inner.0.lock().unwrap_or_else(|e| e.into_inner());
        (slot.given, slot.replaced, slot.run)
    }

    /// Why the bag closed (jobs from now on are the caller's own), if it did.
    pub(crate) fn broken(&self) -> Option<String> {
        self.inner.0.lock().unwrap_or_else(|e| e.into_inner()).broken.clone()
    }

    /// Stops the thread: the job waiting is dropped, a pass under way is
    /// waited for. Jobs asked for after it are [`Taken::Closed`].
    pub(crate) fn stop(&self) {
        {
            let mut slot = self.inner.0.lock().unwrap_or_else(|e| e.into_inner());
            slot.stop = true;
            slot.job = None;
        }
        self.inner.1.notify_all();
        let thread = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(thread) = thread {
            let _ = thread.join();
        }
    }

    fn close(&self, why: &str) {
        let mut slot = self.inner.0.lock().unwrap_or_else(|e| e.into_inner());
        slot.broken = Some(why.to_owned());
        slot.job = None;
    }
}

impl<J: Send + 'static> Drop for Bag<J> {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The thread's side: takes a job, runs it to its end (the pass publishes its
/// slots before returning), and logs once why it stops.
fn work<J: Send + 'static>(
    inner: &Arc<(Mutex<Slot<J>>, Condvar)>,
    mut run: impl FnMut(J) -> Result<(), String>,
) {
    let (lock, ready) = &**inner;
    loop {
        let job = {
            let mut slot = lock.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if slot.stop {
                    return;
                }
                if let Some(job) = slot.job.take() {
                    slot.running = true;
                    break job;
                }
                slot = ready.wait(slot).unwrap_or_else(|e| e.into_inner());
            }
        };
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(job)));
        let closed = {
            let mut slot = lock.lock().unwrap_or_else(|e| e.into_inner());
            slot.running = false;
            let closed = match outcome {
                Ok(Ok(())) => {
                    slot.run += 1;
                    None
                }
                Ok(Err(why)) => Some(why),
                Err(payload) => Some(format!("the pass panicked: {}", panic_text(payload.as_ref()))),
            };
            if let Some(why) = &closed {
                slot.broken = Some(why.clone());
                slot.job = None;
            }
            closed
        };
        ready.notify_all();
        if let Some(why) = closed {
            tracing::error!(
                why,
                "the texture pass on its own thread stopped; the frame's pass runs on the thread that records the frame, as before"
            );
            return;
        }
    }
}

fn panic_text(payload: &(dyn Any + Send)) -> String {
    let text = payload
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "not text".to_owned());
    text.chars().take(300).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    fn wait_for(what: impl Fn() -> bool) -> bool {
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(5) {
            if what() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        false
    }

    /// Jobs run one at a time, in the order the passes that got them asked
    /// for them: a pass publishes its slots (its last act) before the next
    /// frame's pass begins.
    #[test]
    fn a_pass_ends_before_the_next_begins() {
        let log = Arc::new(Mutex::new(Vec::<String>::new()));
        let mine = Arc::clone(&log);
        let bag = Bag::start("test pass", move |job: u32| {
            mine.lock().unwrap().push(format!("begin {job}"));
            mine.lock().unwrap().push(format!("publish {job}"));
            Ok(())
        });
        for job in 0..4 {
            assert_ne!(bag.submit(job), Taken::Closed);
            // One at a time: the frame after this one asks only once this
            // pass has returned, as the title's first draw does.
            assert!(wait_for(|| bag.counts().2 == u64::from(job) + 1));
        }
        assert_eq!(
            *log.lock().unwrap(),
            (0..4).flat_map(|job| [format!("begin {job}"), format!("publish {job}")]).collect::<Vec<_>>()
        );
        bag.stop();
    }

    /// The pass under way is not interrupted and the newest asking waits
    /// alone: a job is the pass, so the one it replaced is no loss (its slots
    /// stay due).
    #[test]
    fn only_the_newest_asking_waits() {
        let ran = Arc::new(Mutex::new(Vec::<u32>::new()));
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let (mine, my_gate) = (Arc::clone(&ran), Arc::clone(&gate));
        let bag = Bag::start("test pass", move |job: u32| {
            mine.lock().unwrap().push(job);
            if job == 1 {
                let (lock, ready) = &*my_gate;
                let mut open = lock.lock().unwrap();
                while !*open {
                    open = ready.wait(open).unwrap();
                }
            }
            Ok(())
        });
        assert_eq!(bag.submit(1), Taken::Idle);
        // The thread is on 1 and has not finished it.
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(5) && ran.lock().unwrap().is_empty() {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(*ran.lock().unwrap(), vec![1]);
        assert_eq!(bag.submit(2), Taken::Behind);
        assert_eq!(bag.submit(3), Taken::Replaced);
        {
            let (lock, ready) = &*gate;
            *lock.lock().unwrap() = true;
            ready.notify_all();
        }
        assert!(wait_for(|| bag.counts().2 == 2));
        assert_eq!(*ran.lock().unwrap(), vec![1, 3]);
        assert_eq!(bag.counts(), (3, 1, 2));
        bag.stop();
    }

    /// A pass that says why it could not closes the bag: the caller's own
    /// work from then on, and one line.
    #[test]
    fn a_failed_pass_closes_the_bag() {
        let bag = Bag::start("test pass", |_: u32| Err("the list would not close".to_owned()));
        assert_eq!(bag.submit(0), Taken::Idle);
        assert!(wait_for(|| bag.broken().is_some()));
        assert_eq!(bag.broken().as_deref(), Some("the list would not close"));
        assert_eq!(bag.submit(1), Taken::Closed);
        bag.stop();
    }

    /// A panic is a failure too, and the thread ends rather than unwinding
    /// through a job it did not finish.
    #[test]
    fn a_panicking_pass_closes_the_bag() {
        let bag = Bag::start("test pass", |_: u32| -> Result<(), String> { panic!("no heap") });
        assert_eq!(bag.submit(0), Taken::Idle);
        assert!(wait_for(|| bag.broken().is_some()));
        assert!(bag.broken().unwrap_or_default().contains("no heap"));
        assert_eq!(bag.submit(1), Taken::Closed);
        // The thread is gone: the join at the end returns and no pass ran.
        bag.stop();
        assert_eq!(bag.counts().2, 0);
    }

    /// Stopping takes no more passes and closes the mailbox, and the join
    /// waits for the pass under way rather than cutting it short.
    #[test]
    fn stopping_ends_the_thread() {
        let runs = Arc::new(AtomicU64::new(0));
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let (mine, my_gate) = (Arc::clone(&runs), Arc::clone(&gate));
        let bag = Arc::new(Bag::start("test pass", move |_: u32| {
            mine.fetch_add(1, Ordering::Relaxed);
            let (lock, ready) = &*my_gate;
            let mut open = lock.lock().unwrap();
            while !*open {
                open = ready.wait(open).unwrap();
            }
            Ok(())
        }));
        assert_eq!(bag.submit(0), Taken::Idle);
        assert!(wait_for(|| runs.load(Ordering::Relaxed) == 1));
        // The stop blocks on the gate the pass waits at; the gate opens and
        // both return.
        let stopping = {
            let bag = Arc::clone(&bag);
            std::thread::spawn(move || bag.stop())
        };
        std::thread::sleep(Duration::from_millis(20));
        assert!(!stopping.is_finished(), "the stop did not wait for the pass under way");
        {
            let (lock, ready) = &*gate;
            *lock.lock().unwrap() = true;
            ready.notify_all();
        }
        stopping.join().unwrap();
        assert_eq!(runs.load(Ordering::Relaxed), 1);
        assert_eq!(bag.submit(1), Taken::Closed);
        assert!(bag.broken().is_none(), "a stop is not a failure");
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(runs.load(Ordering::Relaxed), 1, "a pass began after the stop");
    }

    /// The millisecond budget a frame's first draw worked out reaches its pass
    /// unchanged, and a job that replaces a waiting one carries its own.
    #[test]
    fn the_budget_of_a_frame_reaches_its_pass() {
        let seen = Arc::new(Mutex::new(Vec::<(u32, u64)>::new()));
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let (mine, my_gate) = (Arc::clone(&seen), Arc::clone(&gate));
        let bag = Bag::start("test pass", move |(frame, ms): (u32, u64)| {
            mine.lock().unwrap().push((frame, ms));
            if frame == 1 {
                let (lock, ready) = &*my_gate;
                let mut open = lock.lock().unwrap();
                while !*open {
                    open = ready.wait(open).unwrap();
                }
            }
            Ok(())
        });
        assert_eq!(bag.submit((1, 12)), Taken::Idle);
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(5) && seen.lock().unwrap().is_empty() {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(bag.submit((2, 12)), Taken::Behind);
        assert_eq!(bag.submit((3, 12)), Taken::Replaced);
        {
            let (lock, ready) = &*gate;
            *lock.lock().unwrap() = true;
            ready.notify_all();
        }
        assert!(wait_for(|| bag.counts().2 == 2));
        assert_eq!(*seen.lock().unwrap(), vec![(1, 12), (3, 12)]);
        bag.stop();
    }

    /// Nothing but an asking takes the pass off the thread that records the
    /// frame.
    #[test]
    fn the_switch_is_off_unless_asked() {
        use std::ffi::OsStr;
        assert!(!asked(None));
        assert!(!asked(Some(OsStr::new("0"))));
        assert!(asked(Some(OsStr::new("1"))));
        assert!(asked(Some(OsStr::new("yes"))));
    }
}
