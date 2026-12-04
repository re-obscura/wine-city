//! The locks a copy's pieces are landed under (`VICTORY_MERGE_STRIPES`).
//!
//! A copy's landings (`crate::land`, one thread each its own bytes), its
//! merges of title bytes under shader writes and its placed copies were
//! serialized by one lock for the whole copy: two landings of one copy never
//! overlapped more than their parts did, whatever pages of the copy they
//! touched. With the switch the lock is a stripe each for the pages of the
//! copy (`page & (STRIPES - 1)`), and a landing takes only the stripes its
//! pages lie in: two ranges of a copy that share no stripe neither wait for
//! each other nor for a merge of the other's pages.
//!
//! Every set of stripes is taken in ascending stripe order, and a set is
//! never taken while another is held (no path of the copy takes these locks
//! twice), so two sets always come together: nobody holds a higher stripe and
//! waits for a lower one. The stripes are taken ahead of `before`'s lock, as
//! the one lock was.

#[cfg(feature = "diagnostics")]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

/// Number of page-stripes for [`Merging`]: one lock each for the pages of a
/// copy that share a stripe. A power of two, at most 64 ([`mask`] is a
/// `u64`).
pub(crate) const STRIPES: usize = 64;

/// Whether the pieces of a copy are landed under page stripes rather than
/// under one lock for the whole copy (`VICTORY_MERGE_STRIPES=1`; unset or
/// `=0`: one lock a copy, as before).
///
/// Why: of the preparing of a frame, copies & fills took 24.15 ms with the
/// card idle 21.65 ms of it (RTX 3080, 7800X3D, 1440p, FG off), and the one
/// lock of a big copy's landing kept the threads that had little of it
/// waiting for those that had much.
pub(crate) fn merge_stripes() -> bool {
    #[cfg(test)]
    if let Some(on) = MERGE_STRIPES_HERE.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_MERGE_STRIPES").is_some_and(|v| v != "0"))
}

#[cfg(test)]
thread_local! {
    /// For a test's thread alone: [`merge_stripes`].
    pub(crate) static MERGE_STRIPES_HERE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Bitmask of the [`STRIPES`] stripes title pages `[first_page, last_page)`
/// touch (page numbers absolute in title memory, as every caller has them).
pub(crate) fn mask(first_page: usize, last_page: usize) -> u64 {
    if first_page >= last_page {
        return 0;
    }
    if last_page - first_page >= STRIPES {
        return u64::MAX;
    }
    let mut mask = 0u64;
    for page in first_page..last_page {
        mask |= 1u64 << (page & (STRIPES - 1));
    }
    mask
}

/// The locks of a copy's pieces: one for the whole copy, or one a stripe.
pub(crate) enum Merging {
    /// The copy as a whole (`VICTORY_MERGE_STRIPES=0`, as before).
    Whole(RwLock<()>),
    /// A lock each for the stripes of its pages (`VICTORY_MERGE_STRIPES=1`).
    Striped(Box<[RwLock<()>; STRIPES]>),
}

impl Merging {
    /// The locks of a copy, by [`merge_stripes`].
    pub(crate) fn new() -> Merging {
        if merge_stripes() {
            Merging::Striped(Box::new(std::array::from_fn(|_| RwLock::default())))
        } else {
            Merging::Whole(RwLock::default())
        }
    }

    /// Shared locks on every stripe the title pages `[first_page, last_page)`
    /// lie in, in ascending stripe order.
    pub(crate) fn read_pages(&self, first_page: usize, last_page: usize) -> MergingRead<'_> {
        match self {
            Merging::Whole(one) => MergingRead::Whole(one.read().unwrap_or_else(|e| e.into_inner())),
            Merging::Striped(stripes) => {
                let held = mask(first_page, last_page);
                note(last_page.saturating_sub(first_page), held.count_ones() as usize);
                MergingRead::Stripes(locks(stripes, held, |l| l.read().unwrap_or_else(|e| e.into_inner())))
            }
        }
    }

    /// Exclusive locks on every stripe the title pages `[first_page, last_page)`
    /// lie in, in ascending stripe order.
    pub(crate) fn write_pages(&self, first_page: usize, last_page: usize) -> MergingWrite<'_> {
        match self {
            Merging::Whole(one) => MergingWrite::Whole(one.write().unwrap_or_else(|e| e.into_inner())),
            Merging::Striped(stripes) => {
                let held = mask(first_page, last_page);
                note(last_page.saturating_sub(first_page), held.count_ones() as usize);
                MergingWrite::Stripes(locks(stripes, held, |l| l.write().unwrap_or_else(|e| e.into_inner())))
            }
        }
    }
}

/// Shared locks of [`Merging::read_pages`]: the whole copy's, or one a stripe.
pub(crate) enum MergingRead<'a> {
    Whole(RwLockReadGuard<'a, ()>),
    Stripes(Vec<RwLockReadGuard<'a, ()>>),
}

/// Exclusive locks of [`Merging::write_pages`]: the whole copy's, or one a
/// stripe.
pub(crate) enum MergingWrite<'a> {
    Whole(RwLockWriteGuard<'a, ()>),
    Stripes(Vec<RwLockWriteGuard<'a, ()>>),
}

/// Takes the locks of `held`'s stripes, ascending.
fn locks<'a, G>(stripes: &'a [RwLock<()>; STRIPES], mut held: u64, take: impl Fn(&'a RwLock<()>) -> G) -> Vec<G> {
    let mut guards = Vec::with_capacity(held.count_ones() as usize);
    while held != 0 {
        let idx = held.trailing_zeros() as usize;
        guards.push(take(&stripes[idx]));
        held &= held - 1;
    }
    guards
}

/// Since the last line ([`line`]): the sets of stripes taken, the pages they
/// covered, and the most stripes one of them held (at most [`STRIPES`]).
/// Counted in diagnostics builds only: a counter of a shared line on every
/// set would take back part of what the stripes save.
#[cfg(feature = "diagnostics")]
pub(crate) static MERGE_STAT: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Counts a set of `stripes` stripes over `pages` pages ([`MERGE_STAT`],
/// diagnostics builds only).
#[cfg(feature = "diagnostics")]
fn note(pages: usize, stripes: usize) {
    if pages == 0 || stripes == 0 {
        return;
    }
    MERGE_STAT[0].fetch_add(1, Ordering::Relaxed);
    MERGE_STAT[1].fetch_add(pages as u64, Ordering::Relaxed);
    MERGE_STAT[2].fetch_max(stripes as u64, Ordering::Relaxed);
}

/// Counts nothing where [`MERGE_STAT`] is not kept (`feature = "diagnostics"`).
#[cfg(not(feature = "diagnostics"))]
fn note(_pages: usize, _stripes: usize) {}

/// The frame-rate line's part for the stripes (`VICTORY_MERGE_STRIPES=1`):
/// how many stripes a set takes at most, of how many. Silent without the
/// switch, and in builds without [`MERGE_STAT`].
pub(crate) fn line() {
    #[cfg(feature = "diagnostics")]
    if merge_stripes() {
        let [sets, pages, most] = [0, 1, 2].map(|i| MERGE_STAT[i].swap(0, Ordering::Relaxed));
        if sets != 0 {
            tracing::info!(
                "landing under {STRIPES} page stripes (VICTORY_MERGE_STRIPES=0: one lock a copy), since the last line: \
                 {sets} sets of stripes over {pages} pages, the most stripes one set held: {most} of {STRIPES}"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{MERGE_STRIPES_HERE, Merging, STRIPES, mask};
    use std::sync::RwLockWriteGuard;

    fn striped(merging: &Merging) -> &[std::sync::RwLock<()>; STRIPES] {
        match merging {
            Merging::Striped(stripes) => stripes,
            Merging::Whole(_) => panic!("the switch is on: the copy is striped"),
        }
    }

    #[test]
    fn the_mask_of_a_range_is_its_pages_in_the_stripes() {
        assert_eq!(mask(5, 5), 0);
        assert_eq!(mask(9, 3), 0);
        assert_eq!(mask(0, 1), 1);
        assert_eq!(mask(3, 4), 1 << 3);
        // A page and the one 64 pages on lie in one stripe.
        assert_eq!(mask(3, 4), mask(67, 68));
        assert_eq!(mask(0, STRIPES), u64::MAX);
        assert_eq!(mask(7, 7 + 5 * STRIPES), u64::MAX);
        // Short of every stripe: those it holds.
        assert_eq!(mask(62, 66), 1 << 62 | 1 << 63 | 1 | 1 << 1);
    }

    /// The stripe a page's lock lies in, as [`mask`] names it.
    fn stripe_of(page: usize) -> usize {
        let held = mask(page, page + 1);
        assert_eq!(held.count_ones(), 1);
        held.trailing_zeros() as usize
    }

    #[test]
    fn ranges_in_different_stripes_do_not_wait_for_each_other() {
        let was = MERGE_STRIPES_HERE.get();
        MERGE_STRIPES_HERE.set(Some(true));
        let merging = Merging::new();
        let stripes = striped(&merging);
        let held: Vec<RwLockWriteGuard<'_, ()>> = match merging.write_pages(3, 4) {
            super::MergingWrite::Stripes(guards) => guards,
            super::MergingWrite::Whole(_) => panic!("striped"),
        };
        // The stripe of page 3 is held; the ones of the pages beside it, and
        // of a page a whole set of stripes on, are free to be taken, as they
        // would not be with one lock for the copy.
        assert!(stripes[stripe_of(3)].try_write().is_err());
        for page in [4, 5, 3 + 2 * STRIPES + 1] {
            assert!(stripes[stripe_of(page)].try_write().is_ok(), "page {page}");
        }
        drop(held);
        assert!(stripes[stripe_of(3)].try_write().is_ok());
        MERGE_STRIPES_HERE.set(was);
    }

    #[test]
    fn ranges_in_one_stripe_wait_for_each_other() {
        let was = MERGE_STRIPES_HERE.get();
        MERGE_STRIPES_HERE.set(Some(true));
        let merging = Merging::new();
        let stripes = striped(&merging);
        let held: Vec<RwLockWriteGuard<'_, ()>> = match merging.write_pages(3, 5) {
            super::MergingWrite::Stripes(guards) => guards,
            super::MergingWrite::Whole(_) => panic!("striped"),
        };
        // Pages 3 and 4 are held, each in its own stripe; a page 64 on lies
        // in the stripe of page 3, and a landing of it waits for it.
        assert_eq!(stripe_of(3 + STRIPES), stripe_of(3));
        assert!(stripes[stripe_of(3)].try_read().is_err());
        assert!(stripes[stripe_of(4)].try_read().is_err());
        assert!(stripes[stripe_of(3 + STRIPES)].try_read().is_err());
        drop(held);
        assert!(stripes[stripe_of(3 + STRIPES)].try_read().is_ok());
        assert!(stripes[stripe_of(4)].try_read().is_ok());
        MERGE_STRIPES_HERE.set(was);
    }

    #[test]
    fn a_range_over_every_stripe_holds_the_copy_as_the_one_lock_did() {
        let was = MERGE_STRIPES_HERE.get();
        MERGE_STRIPES_HERE.set(Some(true));
        let merging = Merging::new();
        let stripes = striped(&merging);
        let held: Vec<RwLockWriteGuard<'_, ()>> = match merging.write_pages(0, 4 * STRIPES) {
            super::MergingWrite::Stripes(guards) => guards,
            super::MergingWrite::Whole(_) => panic!("striped"),
        };
        assert_eq!(held.len(), STRIPES);
        for stripe in stripes.iter() {
            assert!(stripe.try_read().is_err());
        }
        drop(held);
        MERGE_STRIPES_HERE.set(was);
    }

    #[test]
    fn without_the_switch_a_copy_has_one_lock_as_before() {
        let was = MERGE_STRIPES_HERE.get();
        MERGE_STRIPES_HERE.set(Some(false));
        let merging = Merging::new();
        assert!(matches!(merging, Merging::Whole(_)));
        assert!(matches!(merging.read_pages(3, 4), super::MergingRead::Whole(_)));
        assert!(matches!(merging.write_pages(0, 1000), super::MergingWrite::Whole(_)));
        MERGE_STRIPES_HERE.set(was);
    }
}
