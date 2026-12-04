//! (feedcard, #88) `VICTORY_PENDING_SHARED=1`, off by default: read-only looks
//! at a host copy's pending shader-write ranges take the lock shared.
//!
//! A wide flush cuts a large host copy across several threads at once. While
//! shaders have pending writes on that copy, every chunk's refresh and every
//! clean check reads `Shadow::pending` before touching the copy, though no
//! writer mutates it during a chunk pass. Under a plain `Mutex` all those
//! threads stood in line. The lock is now a reader-writer lock: mutations
//! (`writing`'s insert, `copy_back_done`'s retain) still take it exclusive
//! ([`PendingLock::lock`]), read-only looks ([`PendingLock::look`]) take it
//! shared with the switch on and exclusive with it off, so off matches the
//! old lock. `pending_count` still tells a fast refresh of an empty copy
//! without either lock. Not in the cache key.

use std::ops::Deref;
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

#[cfg(test)]
thread_local! {
    /// Test-only override, read at each look.
    static FORCED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Whether read-only looks take the lock shared.
pub(super) fn on() -> bool {
    #[cfg(test)]
    if let Some(forced) = FORCED.with(std::cell::Cell::get) {
        return forced;
    }
    // Read once: taken for every look at a copy's pending ranges.
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PENDING_SHARED").is_some_and(|v| v == "1"))
}

/// A copy's pending shader-write ranges behind a reader-writer lock.
#[derive(Default)]
pub(super) struct PendingLock(RwLock<Vec<(usize, usize)>>);

/// A look's hold on the ranges: shared with the switch, exclusive without it.
pub(super) enum Looked<'a> {
    Shared(RwLockReadGuard<'a, Vec<(usize, usize)>>),
    Alone(RwLockWriteGuard<'a, Vec<(usize, usize)>>),
}

impl Deref for Looked<'_> {
    type Target = Vec<(usize, usize)>;
    fn deref(&self) -> &Vec<(usize, usize)> {
        match self {
            Looked::Shared(g) => g,
            Looked::Alone(g) => g,
        }
    }
}

impl PendingLock {
    /// Exclusive lock for mutations (`writing`, `copy_back_done`).
    pub(super) fn lock(&self) -> std::sync::LockResult<RwLockWriteGuard<'_, Vec<(usize, usize)>>> {
        self.0.write()
    }

    /// Read-only look: shared with `VICTORY_PENDING_SHARED=1`, exclusive off.
    pub(super) fn look(&self) -> Looked<'_> {
        if on() {
            Looked::Shared(self.0.read().unwrap_or_else(|e| e.into_inner()))
        } else {
            Looked::Alone(self.0.write().unwrap_or_else(|e| e.into_inner()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            FORCED.with(|c| c.set(None));
        }
    }

    #[test]
    fn the_switch_is_read_at_each_look() {
        let _g = Guard;
        FORCED.with(|c| c.set(Some(false)));
        assert!(!on());
        FORCED.with(|c| c.set(Some(true)));
        assert!(on());
        FORCED.with(|c| c.set(None));
        assert_eq!(
            on(),
            std::env::var_os("VICTORY_PENDING_SHARED").is_some_and(|v| v == "1")
        );
    }

    #[test]
    fn shared_and_exclusive_looks_see_the_same_ranges() {
        let _g = Guard;
        let p = PendingLock::default();
        p.lock().unwrap().push((0x1000, 0x3000));
        p.lock().unwrap().push((0x8000, 0x9000));

        FORCED.with(|c| c.set(Some(false)));
        let off = p.look();
        assert!(matches!(off, Looked::Alone(_)));
        let got_off: Vec<_> = off.iter().copied().filter(|&(a, b)| a < 0x8500 && b > 0x2000).collect();
        drop(off);

        FORCED.with(|c| c.set(Some(true)));
        let (a, b) = (p.look(), p.look());
        assert!(matches!(a, Looked::Shared(_)));
        assert!(matches!(b, Looked::Shared(_)));
        let got_a: Vec<_> = a.iter().copied().filter(|&(x, y)| x < 0x8500 && y > 0x2000).collect();
        let got_b: Vec<_> = b.iter().copied().filter(|&(x, y)| x < 0x8500 && y > 0x2000).collect();
        assert!(p.0.try_write().is_err(), "no writer beside shared looks");
        drop((a, b));

        assert_eq!(got_off, [(0x1000, 0x3000), (0x8000, 0x9000)]);
        assert_eq!(got_a, got_off);
        assert_eq!(got_b, got_off);
    }

    /// Inserts, retains and reads: the answer of a shared look is the answer
    /// the exclusive lock gave at that point, every time.
    #[test]
    fn shared_looks_match_exclusive_over_random_ops() {
        let _g = Guard;
        let mut seed = 0x5eed_cafe_1234_u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let p = PendingLock::default();
        for _ in 0..400 {
            match next() % 5 {
                0 | 1 => {
                    let a = ((next() as usize) % (64 << 20)) & !0xff;
                    p.lock().unwrap().push((a, a + 256 + (next() as usize % (256 << 10))));
                }
                2 => {
                    let cutoff = (next() as usize) % (64 << 20);
                    p.lock().unwrap().retain(|&(a, _)| a >= cutoff);
                }
                _ => {
                    let a = ((next() as usize) % (64 << 20)) & !0xfff;
                    let b = a + (1 << 20);
                    FORCED.with(|c| c.set(Some(false)));
                    let off: Vec<_> = p.look().iter().copied().filter(|&(x, y)| x < b && y > a).collect();
                    FORCED.with(|c| c.set(Some(true)));
                    let shared: Vec<_> = p.look().iter().copied().filter(|&(x, y)| x < b && y > a).collect();
                    FORCED.with(|c| c.set(None));
                    assert_eq!(off, shared);
                }
            }
        }
    }
}
