//! (feedcard, #88) `VICTORY_COPIED_SHARED=1`, off by default: the looks at a
//! host copy's page stamps that change nothing take the copy's lock shared.
//!
//! The stamps sit behind one lock per copy. A wide flush cuts a big copy into
//! pieces and refreshes them on several threads at once, and nearly every
//! piece first asks whether anything is new in it (`Shadow::nothing_new`).
//! Under a plain `Mutex` those looks stood in line with one another and with
//! the stale copy's plans of the other pieces. The lock is now a reader-writer
//! lock. Every site that changes the stamps takes it exclusive ([`CopiedLock::lock`],
//! as before). The looks ([`CopiedLock::look`]) take it shared with the switch
//! on and exclusive with it off, so off is the old lock exactly. A look under
//! the shared lock reads the same state as under the exclusive one (no writer
//! runs beside it), so its answer is the same: only looks run beside looks.
//!
//! `VICTORY_CLEAN_LOCKFREE=1`, also off by default, lets the clean checks read
//! the atomic mirror of the stamps ([`CopiedLock::atomic_at`]) with `Acquire`
//! loads and no lock at all. Every write of a stamp publishes to the mirror
//! with `Release` under the exclusive lock ([`CopiedLock::set`]). Nothing here
//! is in the cache key: no shader or pipeline output changes.

use std::ops::Deref;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard};

#[cfg(test)]
thread_local! {
    /// Test-only override: the switches are read for every look, as before.
    static FORCED_SHARED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static FORCED_CLEAN: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Whether looks take the copy's lock shared.
pub(super) fn copied_shared_on() -> bool {
    #[cfg(test)]
    if let Some(forced) = FORCED_SHARED.with(std::cell::Cell::get) {
        return forced;
    }
    // Read once: this is called for every clean check of a copy, and a
    // process-environment lookup there was hundreds of milliseconds a frame.
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_COPIED_SHARED").is_some_and(|v| v == "1"))
}

/// Whether clean checks read the atomic mirror instead of taking a lock.
pub(super) fn clean_lockfree_on() -> bool {
    #[cfg(test)]
    if let Some(forced) = FORCED_CLEAN.with(std::cell::Cell::get) {
        return forced;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_CLEAN_LOCKFREE").is_some_and(|v| v == "1"))
}

/// A copy's page stamps behind a reader-writer lock, paired with an atomic
/// mirror for lock-free clean checks.
pub(super) struct CopiedLock {
    at: RwLock<Vec<u64>>,
    atomic: Arc<[AtomicU64]>,
}

/// A look's hold on the stamps: shared with the switch, exclusive without it.
pub(super) enum Looked<'a> {
    Shared(RwLockReadGuard<'a, Vec<u64>>),
    Alone(RwLockWriteGuard<'a, Vec<u64>>),
}

impl Deref for Looked<'_> {
    type Target = Vec<u64>;
    fn deref(&self) -> &Vec<u64> {
        match self {
            Looked::Shared(g) => g,
            Looked::Alone(g) => g,
        }
    }
}

impl CopiedLock {
    pub(super) fn new(at: Vec<u64>) -> Self {
        let atomic: Arc<[AtomicU64]> = at.iter().copied().map(AtomicU64::new).collect();
        Self { at: RwLock::new(at), atomic }
    }

    /// The lock-free mirror of the stamps (`VICTORY_CLEAN_LOCKFREE=1`).
    #[inline]
    pub(super) fn atomic_at(&self) -> &[AtomicU64] {
        &self.atomic
    }

    /// The stamps to change: exclusive, as the plain lock was.
    pub(super) fn lock(&self) -> std::sync::LockResult<RwLockWriteGuard<'_, Vec<u64>>> {
        self.at.write()
    }

    /// The stamps to read only, shared whatever the switch (`nothing_new`'s
    /// snapshot with the mirror off).
    pub(super) fn read(&self) -> RwLockReadGuard<'_, Vec<u64>> {
        self.at.read().unwrap_or_else(|e| e.into_inner())
    }

    /// The stamps to read only, shared with the switch on and exclusive off.
    pub(super) fn look(&self) -> Looked<'_> {
        if copied_shared_on() {
            Looked::Shared(self.read())
        } else {
            Looked::Alone(self.lock().unwrap_or_else(|e| e.into_inner()))
        }
    }

    /// One stamp, written under the caller's exclusive guard: the `Vec` and
    /// the mirror, published with `Release` for `Acquire` reads of the mirror.
    pub(super) fn set(&self, at: &mut [u64], idx: usize, stamp: u64) {
        set(at, &self.atomic, idx, stamp);
    }
}

/// [`CopiedLock::set`] with the mirror at hand (`copy_stale_parts`).
pub(super) fn set(at: &mut [u64], atomic: &[AtomicU64], idx: usize, stamp: u64) {
    at[idx] = stamp;
    if let Some(a) = atomic.get(idx) {
        a.store(stamp, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Flags;
    impl Drop for Flags {
        fn drop(&mut self) {
            FORCED_SHARED.with(|c| c.set(None));
            FORCED_CLEAN.with(|c| c.set(None));
        }
    }

    fn force(shared: bool, clean: bool) {
        FORCED_SHARED.with(|c| c.set(Some(shared)));
        FORCED_CLEAN.with(|c| c.set(Some(clean)));
    }

    #[test]
    fn the_switches_are_read_at_each_look() {
        let _flags = Flags;
        force(false, false);
        assert!(!copied_shared_on());
        assert!(!clean_lockfree_on());
        force(true, true);
        assert!(copied_shared_on());
        assert!(clean_lockfree_on());
        // Without the test override each reads its own environment flag.
        FORCED_SHARED.with(|c| c.set(None));
        FORCED_CLEAN.with(|c| c.set(None));
        assert_eq!(
            copied_shared_on(),
            std::env::var_os("VICTORY_COPIED_SHARED").is_some_and(|v| v == "1")
        );
        assert_eq!(
            clean_lockfree_on(),
            std::env::var_os("VICTORY_CLEAN_LOCKFREE").is_some_and(|v| v == "1")
        );
    }

    /// Random writes through the exclusive lock leave the mirror equal to the
    /// `Vec` after every one.
    #[test]
    fn mirror_matches_vec_after_random_writes() {
        let lock = CopiedLock::new(vec![0; 96]);
        let mut seed = 0x5eed_c0de_1234_5678_u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..2000 {
            let idx = (next() % 96) as usize;
            let stamp = next();
            {
                let mut g = lock.lock().unwrap();
                lock.set(&mut g, idx, stamp);
            }
            let g = lock.read();
            assert_eq!(g[idx], stamp);
            assert_eq!(lock.atomic_at()[idx].load(Ordering::Acquire), stamp);
            assert!(g.iter().zip(lock.atomic_at()).all(|(&a, b)| a == b.load(Ordering::Acquire)));
        }
    }

    /// Readers (both shared looks and lock-free mirror reads) beside writers
    /// never lose a stamp: each writer's increment is the only one of its kind.
    #[test]
    fn concurrent_readers_and_writers_keep_every_stamp() {
        force(true, true);
        let _flags = Flags;
        const WRITERS: u64 = 8;
        const ROUNDS: u64 = 400;
        let lock = std::sync::Arc::new(CopiedLock::new(vec![0; 32]));
        std::thread::scope(|sc| {
            for w in 0..WRITERS {
                let lock = &lock;
                sc.spawn(move || {
                    for _ in 0..ROUNDS {
                        let mut g = lock.lock().unwrap();
                        let at = g[0];
                        lock.set(&mut g, 0, at + 1);
                        let other = ((w + at) % 31 + 1) as usize;
                        let value = g[other].wrapping_add(1);
                        lock.set(&mut g, other, value);
                    }
                });
            }
            for _ in 0..4 {
                let lock = &lock;
                sc.spawn(move || {
                    for _ in 0..ROUNDS * WRITERS {
                        let seen = {
                            let g = lock.look();
                            g[0]
                        };
                        let atomic = lock.atomic_at()[0].load(Ordering::Acquire);
                        assert!(atomic >= seen, "the mirror must not go back");
                        for (a, b) in lock.read().iter().zip(lock.atomic_at()) {
                            assert_eq!(*a, b.load(Ordering::Acquire), "mirror diverged under readers");
                        }
                    }
                });
            }
        });
        let g = lock.read();
        assert_eq!(g[0], WRITERS * ROUNDS, "no increment was lost");
        assert!(g.iter().zip(lock.atomic_at()).all(|(&a, b)| a == b.load(Ordering::Acquire)));
    }

    /// With the switches off a look takes the exclusive lock, as before, and
    /// the mirror is not what answers the look.
    #[test]
    fn flags_off_is_the_old_exclusive_lock() {
        force(false, false);
        let _flags = Flags;
        let lock = CopiedLock::new(vec![7; 4]);
        assert!(matches!(lock.look(), Looked::Alone(_)));
        assert!(matches!(lock.look(), Looked::Alone(_)));
        assert!(!clean_lockfree_on());
        let g = lock.read();
        assert_eq!(&*g, &[7, 7, 7, 7]);
    }
}
