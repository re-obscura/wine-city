//! The threads that prepare a submission beside the one that sends it
//! (`VICTORY_PREP_THREADS=4`; unset or 1, the path that was there byte for
//! byte).
//!
//! Preparing a frame was 50.6 ms on the submitting thread (wave 380: frame
//! 100 = preparing 50.6 + GPU 9.3 + copy-back 18). Most of it is work that has
//! nothing to do with the order the lists run in: the looks at which host
//! copies have nothing new, the refreshes of the copies that have, the fills
//! of upload memory, the snapshots shader writes need, the textures brought
//! up to date. Each writes memory of its own and reads title memory; the
//! write watch's askings stay on the submitting thread (one Wine lock for
//! all of memory), as do the steps that write title memory and the order of
//! the lists.
//!
//! The pool is `VICTORY_PREP_THREADS` threads, alive from the first
//! submission to the end of the process. A call publishes one batch — a
//! number of ranges to work through — and waits for it; the threads take the
//! next range by a counter, so there is one lock for the queue and none for a
//! range. The submitting thread does not take a share: the batch runs on the
//! pool's threads alone, exactly the number the switch asks for (the
//! recording of commands scales 2.6x on four threads and gets worse on eight,
//! bench vkbench B2).
//!
//! A range's work never depends on another's, and running one twice is
//! harmless (a refresh copies what is new, a fill copies the same bytes, a
//! snapshot copies the same bytes, a look answers the same). So a panicking
//! or failing piece closes the pool, says so once, and the call runs its
//! ranges on the caller's thread from then on, as if the switch were unset.
//!
//! The diagnostics line `prep threads` counts the batches, ranges and bytes
//! of a frame, and the time the submitting thread waited for them.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// How many threads prepare a submission (`VICTORY_PREP_THREADS`, 1 to 8;
/// unset: 1, the submitting thread alone, as before the switch).
///
/// The value is read once; a test may set it for its own thread
/// ([`test_threads`]).
pub(crate) fn threads() -> usize {
    #[cfg(test)]
    if let Some(n) = TEST.with(|t| t.get()) {
        return n;
    }
    static THREADS: OnceLock<usize> = OnceLock::new();
    *THREADS.get_or_init(|| {
        let asked = std::env::var("VICTORY_PREP_THREADS")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok());
        let n = asked.unwrap_or(1).clamp(1, 8);
        if n > 1 {
            tracing::info!(
                threads = n,
                "the preparing of a submission runs on threads of its own (VICTORY_PREP_THREADS)"
            );
        }
        n
    })
}

/// Whether the preparing runs on threads of its own at all.
pub(crate) fn on() -> bool {
    threads() > 1
}

/// Since the last frame-rate line: batches published, ranges of them, bytes
/// of the ranges known to the caller, batches that fell back, and
/// nanoseconds the submitting thread waited for them.
pub(crate) static STATS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// Notes the bytes of a batch whose ranges the caller counted (`each` notes
/// its ranges itself).
pub(crate) fn bytes(n: u64) {
    STATS[2].fetch_add(n, Ordering::Relaxed);
}

/// Counts a batch of `tasks` ranges that the pool took.
fn noted(tasks: usize) {
    STATS[0].fetch_add(1, Ordering::Relaxed);
    STATS[1].fetch_add(tasks as u64, Ordering::Relaxed);
}

/// The line of the frame-rate report: what the preparing threads did for a
/// frame, and what waiting for them cost the submitting thread.
pub(crate) fn line(frames: f64) {
    let [batches, tasks, bytes, falls, ns] =
        STATS.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
    if batches == 0 {
        return;
    }
    tracing::info!(
        "prep threads per frame: {} threads, {:.0} batches, {:.0} ranges over them, {:.1} MB, {:.1} ms \
         waited for them{}, {} fallbacks (VICTORY_PREP_THREADS)",
        threads(),
        batches as f64 / frames,
        tasks as f64 / frames,
        bytes as f64 / 1048576.0 / frames,
        ns as f64 / 1e6 / frames,
        if falls == 0 { "" } else { " (a piece failed: on the caller's thread from then on)" },
        falls,
    );
}

/// One batch: `n` ranges, the next to take by a counter (no lock per range).
struct Batch {
    next: AtomicUsize,
    n: usize,
    work: Arc<dyn Fn(usize) + Send + Sync>,
}

struct State {
    batch: Option<Arc<Batch>>,
    /// Threads that finished the batch under way, and those alive to do it.
    finished: usize,
    alive: usize,
    /// Why the pool is no more (a piece failed or panicked); `None` while it
    /// works.
    why: Option<String>,
}

struct Shared {
    state: Mutex<State>,
    work: Condvar,
    done: Condvar,
    /// Bumped for every batch; a thread remembers the last it saw and looks
    /// at this without the queue's lock while it waits.
    generation: AtomicU64,
    /// Set by [`Pool::drop`], looked at without the lock while a thread
    /// waits.
    stop: AtomicBool,
    /// Set by the thread whose range failed, looked at by the others so that
    /// they stop taking ranges of a batch that will be done again.
    failed: AtomicBool,
    said: AtomicBool,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Says the pool is no more, once in the log.
    fn close(&self, why: String) {
        let mut s = self.lock();
        if s.why.is_none() {
            s.why = Some(why);
        }
        drop(s);
        if !self.said.swap(true, Ordering::AcqRel) {
            tracing::error!(
                "a preparing thread could not do its range: the preparing stays on the thread that \
                 sends the lists from here on (VICTORY_PREP_THREADS)"
            );
        }
    }
}

/// The pool, and the threads that live between frames.
pub(crate) struct Pool {
    shared: Arc<Shared>,
    threads: Mutex<Vec<std::thread::JoinHandle<()>>>,
}

impl Pool {
    /// Makes a pool of `threads` threads, each waiting for a batch.
    pub(crate) fn new(threads: usize) -> Result<Pool, String> {
        let threads = threads.clamp(1, 8);
        let shared = Arc::new(Shared {
            state: Mutex::new(State { batch: None, finished: 0, alive: threads, why: None }),
            work: Condvar::new(),
            done: Condvar::new(),
            generation: AtomicU64::new(0),
            stop: AtomicBool::new(false),
            failed: AtomicBool::new(false),
            said: AtomicBool::new(false),
        });
        let mut spawned = Vec::with_capacity(threads);
        for i in 0..threads {
            let thread_shared = shared.clone();
            match std::thread::Builder::new().name(format!("victory-prep-{i}")).spawn(move || work(thread_shared)) {
                Ok(thread) => spawned.push(thread),
                Err(e) => {
                    // (The threads made so far stop with the pool's.)
                    shared.stop.store(true, Ordering::Release);
                    shared.work.notify_all();
                    for thread in spawned {
                        let _ = thread.join();
                    }
                    return Err(format!("no thread {i} for the preparing: {e}"));
                }
            }
        }
        Ok(Pool { shared, threads: Mutex::new(spawned) })
    }

    /// Whether every thread is alive and no piece has failed.
    fn usable(&self) -> bool {
        let s = self.shared.lock();
        !self.shared.stop.load(Ordering::Acquire)
            && s.why.is_none()
            && !self.shared.failed.load(Ordering::Acquire)
    }

    /// Publishes `batch` and waits for every thread to be done with it.
    /// `false` if the pool is no more (the caller does the work itself).
    fn publish(&self, batch: Batch) -> bool {
        let started = Instant::now();
        let mut s = self.shared.lock();
        if self.shared.stop.load(Ordering::Acquire)
            || s.why.is_some()
            || self.shared.failed.load(Ordering::Acquire)
        {
            return false;
        }
        s.finished = 0;
        s.batch = Some(Arc::new(batch));
        self.shared.generation.fetch_add(1, Ordering::AcqRel);
        self.shared.work.notify_all();
        // The threads that were alive when the batch was published take it
        // (a thread that ends lowers `alive` and says why).
        while s.finished < s.alive {
            s = self.shared.done.wait(s).unwrap_or_else(|e| e.into_inner());
        }
        s.batch = None;
        let ok = s.why.is_none() && !self.shared.failed.load(Ordering::Acquire);
        drop(s);
        STATS[4].fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
        ok
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        {
            let mut s = self.shared.lock();
            self.shared.stop.store(true, Ordering::Release);
            s.batch = None;
            self.shared.work.notify_all();
        }
        let threads = std::mem::take(&mut *self.threads.lock().unwrap_or_else(|e| e.into_inner()));
        for thread in threads {
            let _ = thread.join();
        }
    }
}

/// A thread of the pool: waits for a batch, takes ranges by the counter until
/// there are none, and waits again.
fn work(shared: Arc<Shared>) {
    let _ = catch_unwind(AssertUnwindSafe(|| work_loop(&shared)));
    // (Stop, or a panic outside a range: the caller must not wait for this
    // thread any more.)
    let mut s = shared.lock();
    s.alive = s.alive.saturating_sub(1);
    if !shared.stop.load(Ordering::Acquire) && s.why.is_none() {
        s.why = Some("a preparing thread ended unexpectedly".into());
    }
    shared.done.notify_all();
}

fn work_loop(shared: &Arc<Shared>) {
    let mut seen = 0u64;
    loop {
        // Awake a little while first: the next batch comes within
        // microseconds more often than not. (Shorter than the submitting
        // thread's wait: a batch is followed by a phase that is not the
        // pool's, and four threads spinning through it would take the
        // processors the title's own threads want.) The generation and the
        // stop are read without the queue's lock.
        let until = Instant::now() + Duration::from_micros(crate::shadow::wait_spin().min(30));
        loop {
            let now = shared.generation.load(Ordering::Acquire);
            if now != seen || shared.stop.load(Ordering::Acquire) || Instant::now() >= until {
                break;
            }
            std::hint::spin_loop();
        }
        let batch = {
            let mut s = shared.lock();
            loop {
                if shared.stop.load(Ordering::Acquire) {
                    return;
                }
                let now = shared.generation.load(Ordering::Acquire);
                if now != seen {
                    seen = now;
                    break s.batch.clone();
                }
                s = shared.work.wait(s).unwrap_or_else(|e| e.into_inner());
                // (Woken for a batch or to stop: looked at again.)
                if shared.stop.load(Ordering::Acquire) {
                    return;
                }
            }
        };
        let Some(batch) = batch else {
            continue;
        };
        while !shared.failed.load(Ordering::Relaxed) {
            let i = batch.next.fetch_add(1, Ordering::Relaxed);
            if i >= batch.n {
                break;
            }
            if catch_unwind(AssertUnwindSafe(|| (batch.work)(i))).is_err() {
                shared.failed.store(true, Ordering::Release);
                shared.close("a piece of the preparing panicked".into());
                break;
            }
        }
        let mut s = shared.lock();
        s.finished += 1;
        shared.done.notify_all();
    }
}

/// The process's pool, made the first time a batch is asked for and kept for
/// the run.
fn global() -> Option<&'static Pool> {
    static POOL: OnceLock<Option<Pool>> = OnceLock::new();
    POOL.get_or_init(|| {
        let n = threads();
        if n <= 1 {
            return None;
        }
        match Pool::new(n) {
            Ok(pool) => Some(pool),
            Err(why) => {
                tracing::error!(why, "the preparing stays on the thread that sends the lists (VICTORY_PREP_THREADS)");
                None
            }
        }
    })
    .as_ref()
}

/// Calls `work` with every number under `n` on the pool's threads, or on this
/// one when the pool is off or cannot be had. `work` must give the same
/// answer if it is called again (a panic makes it be, on this thread).
pub(crate) fn each(n: usize, work: impl Fn(usize) + Send + Sync + 'static) {
    if n == 0 || !on() {
        (0..n).for_each(work);
        return;
    }
    let Some(pool) = global().filter(|p| n > 1 && p.usable()) else {
        (0..n).for_each(work);
        return;
    };
    let work = Arc::new(work);
    noted(n);
    let batch = Batch { next: AtomicUsize::new(0), n, work: work.clone() };
    if !pool.publish(batch) {
        STATS[3].fetch_add(1, Ordering::Relaxed);
        (0..n).for_each(|i| work(i));
    }
}

/// Runs `jobs` on the pool's threads, each once, and returns whether all of
/// them ran. `false`: the caller does the work itself (what is left of it;
/// a job that failed is lost, so the caller's fallback must be able to do it
/// again, as a copy of bytes can).
pub(crate) fn run(jobs: Vec<Box<dyn FnOnce() + Send>>) -> bool {
    if jobs.is_empty() {
        return true;
    }
    if !on() {
        for job in jobs {
            job();
        }
        return true;
    }
    let Some(pool) = global().filter(|p| jobs.len() > 1 && p.usable()) else {
        for job in jobs {
            job();
        }
        return true;
    };
    noted(jobs.len());
    // Each number is taken by one thread only (the counter), so the job of
    // that number is touched by that thread alone: a cell a job, not a lock.
    struct Jobs(Vec<std::cell::UnsafeCell<Option<Box<dyn FnOnce() + Send>>>>);
    // SAFETY: a job is taken with `Option::take` by the one thread the
    // counter gave its number to, and no other thread looks at its cell.
    unsafe impl Send for Jobs {}
    unsafe impl Sync for Jobs {}
    let jobs = Arc::new(Jobs(jobs.into_iter().map(|job| std::cell::UnsafeCell::new(Some(job))).collect()));
    let count = jobs.0.len();
    let work = {
        let jobs = jobs.clone();
        move |i: usize| {
            // SAFETY: the counter gives every number to one thread.
            let cell = unsafe { &*jobs.0.as_ptr().add(i) };
            let job = unsafe { (*cell.get()).take() };
            if let Some(job) = job {
                job();
            }
        }
    };
    let batch = Batch { next: AtomicUsize::new(0), n: count, work: Arc::new(work) };
    if pool.publish(batch) {
        return true;
    }
    STATS[3].fetch_add(1, Ordering::Relaxed);
    // SAFETY: the batch is over, no thread of the pool is in it.
    for cell in &jobs.0 {
        let job = unsafe { (*cell.get()).take() };
        if let Some(job) = job {
            job();
        }
    }
    false
}

#[cfg(test)]
impl Pool {
    /// [`each`] of this pool, without the process's switch: what the host's
    /// tests compare one thread against four with.
    pub(crate) fn each_and_wait(&self, n: usize, work: impl Fn(usize) + Send + Sync + 'static) {
        if n == 0 {
            return;
        }
        if !self.usable() {
            (0..n).for_each(work);
            return;
        }
        let work = Arc::new(work);
        let batch = Batch { next: AtomicUsize::new(0), n, work: work.clone() };
        if !self.publish(batch) {
            (0..n).for_each(|i| work(i));
        }
    }

    /// [`run`] of this pool.
    pub(crate) fn run_and_wait(&self, jobs: Vec<Box<dyn FnOnce() + Send>>) -> bool {
        if jobs.is_empty() {
            return true;
        }
        struct Jobs(Vec<std::cell::UnsafeCell<Option<Box<dyn FnOnce() + Send>>>>);
        unsafe impl Send for Jobs {}
        unsafe impl Sync for Jobs {}
        let jobs = Arc::new(Jobs(jobs.into_iter().map(|job| std::cell::UnsafeCell::new(Some(job))).collect()));
        let count = jobs.0.len();
        let work = {
            let jobs = jobs.clone();
            move |i: usize| {
                let cell = unsafe { &*jobs.0.as_ptr().add(i) };
                let job = unsafe { (*cell.get()).take() };
                if let Some(job) = job {
                    job();
                }
            }
        };
        let batch = Batch { next: AtomicUsize::new(0), n: count, work: Arc::new(work) };
        if self.publish(batch) {
            return true;
        }
        for cell in &jobs.0 {
            let job = unsafe { (*cell.get()).take() };
            if let Some(job) = job {
                job();
            }
        }
        false
    }
}

#[cfg(test)]
thread_local! {
    /// [`threads`] as a test sets it, on its own thread.
    static TEST: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// Sets [`threads`] for the calling thread until the guard is dropped.
#[cfg(test)]
pub(crate) fn test_threads(n: usize) -> TestThreads {
    let was = TEST.with(|t| t.replace(Some(n)));
    TestThreads(was)
}

#[cfg(test)]
pub(crate) struct TestThreads(Option<usize>);

#[cfg(test)]
impl Drop for TestThreads {
    fn drop(&mut self) {
        TEST.with(|t| t.set(self.0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every number is given to one thread, once; the answers are in their
    /// places.
    #[test]
    fn each_runs_every_range_once_and_writes_by_its_number() {
        let pool = Pool::new(4).expect("a pool of four");
        let n = 10_000;
        let at: Vec<AtomicUsize> = (0..n).map(|_| AtomicUsize::new(0)).collect();
        let at = Arc::new(at);
        let seen = at.clone();
        pool.each_and_wait(n, move |i| {
            seen[i].fetch_add(1, Ordering::Relaxed);
        });
        assert!(at.iter().all(|c| c.load(Ordering::Relaxed) == 1));
    }

    /// Four ranges are under way at once: the pool's threads, not the
    /// caller's, and no fewer than asked for.
    #[test]
    fn four_ranges_run_at_the_same_time() {
        let pool = Pool::new(4).expect("a pool of four");
        let started = Arc::new(AtomicUsize::new(0));
        let together = Arc::new(AtomicUsize::new(0));
        let (s, t) = (started.clone(), together.clone());
        pool.each_and_wait(4, move |_| {
            s.fetch_add(1, Ordering::AcqRel);
            let until = Instant::now() + Duration::from_secs(5);
            while s.load(Ordering::Acquire) < 4 && Instant::now() < until {
                std::hint::spin_loop();
            }
            if s.load(Ordering::Acquire) == 4 {
                t.fetch_add(1, Ordering::AcqRel);
            }
        });
        assert_eq!(together.load(Ordering::Acquire), 4, "four ranges were not under way together");
    }

    /// A job each, once.
    #[test]
    fn run_does_every_job_once() {
        let pool = Pool::new(4).expect("a pool of four");
        let at: Arc<Vec<AtomicUsize>> = Arc::new((0..100).map(|_| AtomicUsize::new(0)).collect());
        let jobs: Vec<Box<dyn FnOnce() + Send>> = (0..100)
            .map(|i| {
                let at = at.clone();
                Box::new(move || {
                    at[i].fetch_add(1, Ordering::Relaxed);
                }) as Box<dyn FnOnce() + Send>
            })
            .collect();
        assert!(pool.run_and_wait(jobs));
        assert!(at.iter().all(|c| c.load(Ordering::Relaxed) == 1));
    }

    /// A range that panics closes the pool, says so once, and the batch is
    /// done again on the caller's thread (a refresh may be run twice).
    #[test]
    fn a_panicking_range_falls_back_to_the_caller() {
        let pool = Pool::new(4).expect("a pool of four");
        let panic_once = Arc::new(AtomicBool::new(true));
        let ran: Arc<Vec<AtomicUsize>> = Arc::new((0..64).map(|_| AtomicUsize::new(0)).collect());
        let at = ran.clone();
        let first = pool.publish(Batch {
            next: AtomicUsize::new(0),
            n: 64,
            work: {
                let panic_once = panic_once.clone();
                let at = at.clone();
                Arc::new(move |i: usize| {
                    if i == 7 && panic_once.swap(false, Ordering::AcqRel) {
                        panic!("the seventh range");
                    }
                    at[i].fetch_add(1, Ordering::Relaxed);
                })
            },
        });
        assert!(!first, "a panicking batch is not done");
        assert!(!pool.usable(), "the pool is closed");
        // The caller's path: the same work again, which does not panic now.
        let work = |i: usize| {
            if i == 7 && panic_once.swap(false, Ordering::AcqRel) {
                panic!("the seventh range");
            }
            ran[i].fetch_add(1, Ordering::Relaxed);
        };
        (0..64).for_each(work);
        assert!(ran.iter().all(|c| c.load(Ordering::Relaxed) >= 1));
    }

    /// One thread in the switch is the caller's own: nothing is woken.
    #[test]
    fn one_thread_is_the_callers_own() {
        let _one = test_threads(1);
        assert!(!on());
        let caller = std::thread::current().id();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let out = seen.clone();
        each(3, move |_| {
            out.lock().unwrap_or_else(|e| e.into_inner()).push(std::thread::current().id());
        });
        assert!(seen.lock().unwrap_or_else(|e| e.into_inner()).iter().all(|&id| id == caller));
    }
}
