//! `VICTORY_FLUSH_BESIDE=1` (off by default): the host-copy refreshes that end
//! a submission's preparing run on a thread of ours (`victory-flush-beside`)
//! while the submitting thread records the lists' preludes; it waits for them
//! after the preludes, before the landing, the snapshots, the card's plan and
//! `ExecuteCommandLists`. With the switch off the old sequence stands: each
//! prelude is recorded where its list is, then the fill and the flush, one
//! after the other on the submitting thread.
//!
//! What may run side by side here: a flush's copies read title memory and
//! write their own host copies. A prelude records texture states and depth
//! twin copies: it reads no host copy and writes no title memory. The fill
//! (mapped upload buffers) and the texture checks (staging buffers, which a
//! prelude's texture upload reads) run first on the submitting thread, as do
//! every fill and refresh a list's steps ask for in the middle of the
//! submission. Only the last flush's host-copy refreshes move; the writes to
//! title memory (`put_late_all`) and the snapshots stay after the wait.

use super::{Batch, HostList};
#[cfg(feature = "diagnostics")]
use super::{FLUSHES, SPLIT};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Instant;
use windows::Win32::Graphics::Direct3D12::ID3D12CommandList;

/// The switch, read once through `switch::on`: unset and `=0` keep the old path.
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_FLUSH_BESIDE"))
}

/// Whether this submission has work worth overlapping: the switch, preludes
/// to record meanwhile, and copies left for the last flush. The fills and
/// textures a submission may have are not a reason to launch a thread: they
/// stay on the submitting thread either way.
pub(super) fn wanted(batch: &Batch, preludes: bool) -> bool {
    preludes && on() && !batch.refreshes.is_empty()
}

/// Since the last line: [0] overlaps, [1] host-copy refresh us on the beside
/// thread, [2] prelude us here, [3] us waited for them after the preludes.
static STATS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

type Job = Box<dyn FnOnce() + Send>;

/// One job's end: its result once the thread has run it.
#[derive(Default)]
struct Done {
    result: Mutex<Option<std::thread::Result<()>>>,
    cv: Condvar,
}

/// The thread that runs the refreshes, made on first use. `None` if it could
/// not be made: the work then runs on the submitting thread before preludes.
fn thread() -> Option<&'static Mutex<std::sync::mpsc::Sender<(Job, Arc<Done>)>>> {
    static TX: OnceLock<Option<Mutex<std::sync::mpsc::Sender<(Job, Arc<Done>)>>>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<(Job, Arc<Done>)>();
        let made = std::thread::Builder::new()
            .name("victory-flush-beside".into())
            .spawn(move || {
                crate::cores::keep_on_fast_cores("victory-flush-beside");
                while let Ok((job, done)) = rx.recv() {
                    // A panic in one job does not end the thread: the caller
                    // is told, and the next submission gets the same thread.
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
                    *done.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
                    done.cv.notify_one();
                }
            });
        match made {
            Ok(_) => Some(Mutex::new(tx)),
            Err(e) => {
                tracing::warn!(error = %e, "no thread for the refreshes beside the preludes (VICTORY_FLUSH_BESIDE=1): they run before them");
                None
            }
        }
    })
    .as_ref()
}

/// Runs `work` on the beside thread while `beside` runs here, then waits for
/// `work` and returns what `beside` made. The wait is over before this
/// returns. An unsent job runs here; a panic in it reaches the waiter.
fn overlap<G>(work: Job, beside: impl FnOnce() -> G) -> (u64, u64, G) {
    let done = Arc::new(Done::default());
    let sent = match thread() {
        Some(tx) => match tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .send((work, done.clone()))
        {
            Ok(()) => None,
            Err(std::sync::mpsc::SendError((work, _))) => Some(work),
        },
        None => Some(work),
    };
    if let Some(work) = sent {
        work();
        *done.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(Ok(()));
    }
    let at = Instant::now();
    let made = beside();
    let beside_us = at.elapsed().as_micros() as u64;
    let at = Instant::now();
    let result = {
        let mut result = done.result.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(r) = result.take() {
                break r;
            }
            result = done.cv.wait(result).unwrap_or_else(|e| e.into_inner());
        }
    };
    let wait_us = at.elapsed().as_micros() as u64;
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
    (beside_us, wait_us, made)
}

/// Puts the recorded preludes back at their places, in submission order, and
/// moves each run's start past the preludes before it. A prelude that was not
/// recorded leaves no list behind, as in the old submission.
pub(super) fn place<T>(lists: &mut Vec<Option<T>>, firsts: &mut [usize], recorded: Vec<(usize, Option<T>)>) {
    let mut inserted = Vec::with_capacity(recorded.len());
    for (at, prelude) in recorded.into_iter().rev() {
        if let Some(prelude) = prelude {
            inserted.push(at);
            lists.insert(at, Some(prelude));
        }
    }
    for first in firsts {
        *first += inserted.iter().filter(|&&at| at < *first).count();
    }
}

/// The submission's last fill and texture checks run here, before the launch;
/// the copies' refreshes run on the beside thread while `pending`'s preludes
/// are recorded. `pending` holds each prelude's place among the lists, in
/// order. The wait is over before this returns.
pub(super) fn run(
    batch: &mut Batch,
    pending: &[(usize, &HostList)],
    lists: &mut Vec<Option<ID3D12CommandList>>,
    firsts: &mut [usize],
) {
    batch.fill();
    batch.refresh_textures();
    let mut due = std::mem::take(&mut batch.refreshes);
    let all = due.len();
    batch.index.clear();
    batch.pending_bounds = None;
    let returned = Arc::new(Mutex::new(None));
    let back = returned.clone();
    let refresh_us = Arc::new(AtomicU64::new(0));
    let took = refresh_us.clone();
    let work: Job = Box::new(move || {
        let began = Instant::now();
        let _flush = crate::timeline::span("refreshes of copies");
        Batch::default().flush_due(&mut due);
        took.store(began.elapsed().as_micros() as u64, Ordering::Relaxed);
        *back.lock().unwrap_or_else(|e| e.into_inner()) = Some(due);
    });
    let (beside_us, wait_us, recorded) = overlap(work, || {
        let began = Instant::now();
        let mut recorded = Vec::with_capacity(pending.len());
        for &(at, list) in pending {
            recorded.push((at, list.prelude()));
        }
        STATS[2].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
        recorded
    });
    if let Some(due) = returned.lock().unwrap_or_else(|e| e.into_inner()).take() {
        batch.refreshes = due;
    }
    place(lists, firsts, recorded);
    #[cfg(feature = "diagnostics")]
    {
        SPLIT[6].fetch_add(refresh_us.load(Ordering::Relaxed) * 1000, Ordering::Relaxed);
        FLUSHES[0].fetch_add(1, Ordering::Relaxed);
        FLUSHES[1].fetch_add(all as u64, Ordering::Relaxed);
    }
    let _ = all;
    STATS[0].fetch_add(1, Ordering::Relaxed);
    STATS[1].fetch_add(refresh_us.load(Ordering::Relaxed), Ordering::Relaxed);
    STATS[3].fetch_add(wait_us, Ordering::Relaxed);
    let _ = beside_us;
}

/// The line, per frame, when the switch is on.
pub(super) fn line(frames: f64) {
    let stats: [u64; 4] = std::array::from_fn(|i| STATS[i].swap(0, Ordering::Relaxed));
    let [count, refresh, preludes, waited] = stats;
    if !on() || count == 0 {
        return;
    }
    let ms = |us: u64| us as f64 / (frames * 1000.0);
    tracing::info!(
        "flush beside the preludes per frame (VICTORY_FLUSH_BESIDE=1): {:.2} overlaps, \
         {:.2} ms of host copies refreshed on victory-flush-beside, {:.2} ms of preludes recorded meanwhile, \
         {:.2} ms waited for them after",
        count as f64 / frames,
        ms(refresh),
        ms(preludes),
        ms(waited)
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    #[test]
    fn the_work_runs_beside_and_the_wait_is_before_the_boundary() {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let ran = Arc::new(AtomicUsize::new(0));
        let r = ran.clone();
        let here = std::thread::current().id();
        let work: Job = Box::new(move || {
            assert_ne!(std::thread::current().id(), here, "the work ran on the caller's thread");
            // Done only once the caller's side has run: serially this waits.
            rx.recv_timeout(Duration::from_secs(10)).expect("the work did not run beside");
            std::thread::sleep(Duration::from_millis(20));
            r.store(1, Ordering::SeqCst);
        });
        let (_, waited, ()) = overlap(work, move || tx.send(()).unwrap());
        assert_eq!(ran.load(Ordering::SeqCst), 1, "the boundary came before the work ended");
        assert!(waited >= 10_000, "the wait for the work was not counted ({waited} us)");
    }

    #[test]
    fn a_panic_in_the_work_reaches_the_waiter_and_the_thread_lives() {
        let work: Job = Box::new(|| panic!("refresh failed"));
        let back = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| overlap(work, || ())));
        assert!(back.is_err());
        // No inline re-run of failed work: the next job goes to the same thread.
        let ran = Arc::new(AtomicUsize::new(0));
        let r = ran.clone();
        overlap(Box::new(move || r.store(1, Ordering::SeqCst)), || ());
        assert_eq!(ran.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn the_lists_and_their_starts_are_as_without_the_switch() {
        // The old, off sequence: each prelude before its list; `firsts` name
        // the prelude (or the list where there is none).
        let old: Vec<Option<u32>> = vec![Some(10), Some(11), Some(20), Some(21), Some(30)];
        let old_firsts = [0, 2, 4];
        // The on sequence: only the lists, recorded before the preludes are
        // known; their starts are the lists' places in that shorter vector.
        let mut on: Vec<Option<u32>> = vec![Some(10), Some(11), Some(21), Some(30)];
        let mut on_firsts = [0, 2, 3];
        place(&mut on, &mut on_firsts, vec![(0, Some(0)), (2, Some(20)), (3, None)]);
        assert_eq!(on, old);
        assert_eq!(on_firsts, old_firsts);
    }

    #[test]
    fn off_or_nothing_to_flush_keeps_the_old_path() {
        if on() {
            return;
        }
        let empty = Batch::default();
        assert!(!wanted(&empty, true), "nothing flushable is not worth overlapping");
        let mut batch = Batch::default();
        batch.refreshes.push((crate::shadow::Shadow::unbacked(0, std::ptr::null_mut(), 0, false), 0, 1));
        assert!(!wanted(&batch, true), "the switch is off by default");
        assert!(!wanted(&batch, false), "no preludes to record meanwhile");
    }
}
