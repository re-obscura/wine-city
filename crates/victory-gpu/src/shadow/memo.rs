//! The copies' memo of ranges taken whole (`VICTORY_RANGE_MEMO`).
//!
//! A copy keeps the last range it took whole and the longest
//! ([`Ranged`](super::Ranged)), two slots that a submission with hundreds of
//! ranges fills long before the same range is asked for again. The memo keeps
//! [`SLOTS`] more, one for each range by the hash of its ends
//! ([`slot`]), so a range asked for again in the next submission, or the next
//! frame, is known as taken whole although other ranges of the copy were
//! taken in between.
//!
//! Why, from the drive of 2026-11-30 (d.log): the frame line read "copies
//! 23.3 ms 82.8 MB" while the copies in the card's memory sent up only
//! 17.0 MB a frame of what was copied — some 60 MB a frame were read from
//! title memory (through the soft views' pages, 1.7 GB/s), compared, and
//! found as they were. 10,687 refreshes a frame in 33 flushes, 8,959 known to
//! copy nothing and 1,727 that copied, some 48 KB each. A page of one of the
//! title's big buffers whose draws each read a few KB of it is never held
//! whole, so `copied` never notes it and every refresh copies it again,
//! written or not, unless the range is one of the two slots.
//!
//! Nothing takes a copy's notes back (`copied` is only ever raised), so a
//! note that lives long is as good as one that lives short; a slot taken by
//! another range only forgets, which copies as before. The memo sits in the
//! same `Mutex` as the two slots (`VICTORY_RANGE_MEMO=1`: on; off, the two
//! slots alone, as before), so a look costs no lock of its own.

use std::sync::atomic::{AtomicU64, Ordering};

/// Whether a copy remembers more of the ranges it took whole than the last
/// one and the longest: a slot each in a small table of its own
/// ([`RangeMemo`]), picked by the hash of the range's ends ([`slot`]), so
/// that a range asked for again in the next submission, or the next frame,
/// is known as taken whole although other ranges of the copy were taken in
/// between (`VICTORY_RANGE_MEMO=1`; unset or `=0`: the two slots alone, as
/// before).
pub(crate) fn range_memo() -> bool {
    #[cfg(test)]
    if let Some(on) = RANGE_MEMO_HERE.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_RANGE_MEMO").is_some_and(|v| v != "0"))
}

#[cfg(test)]
thread_local! {
    /// For a test's thread alone: [`range_memo`].
    pub(crate) static RANGE_MEMO_HERE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Slots of a copy's memo: 64 of 24 bytes, some 7 MB for the 4,565 host
/// copies of the drive.
pub(crate) const SLOTS: usize = 64;

/// The shortest copy that keeps a memo: 4 KiB, the kernel's page, the finest
/// the write watch tells of. A copy no longer than that never spans two of
/// them, so `copied` (by the 64 KiB [`PAGE`](super::PAGE)) and the page's
/// parts already say all of it.
const MIN_LEN: u64 = 4096;

/// The memo's slot of `[from, to)` among `slots` (a power of two, or 0).
pub(crate) fn slot(from: usize, to: usize, slots: usize) -> usize {
    if slots == 0 {
        return 0;
    }
    let h = (from as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (to as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
    ((h ^ (h >> 29)) as usize) & (slots - 1)
}

/// Since the last frame-rate line, what the memo saved: looks found to copy
/// nothing only by it, their bytes (each would have been read whole), and
/// bytes of refreshes that did copy something that it kept from being read
/// again.
pub(crate) static MEMO_SAVED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// A copy's memo: `[from, to)` and the asking after which it was taken whole
/// in each slot, [`slot`] of a range saying which (an empty memo when the
/// switch is off).
#[derive(Default)]
pub(crate) struct RangeMemo {
    slots: Box<[(usize, usize, u64)]>,
}

impl RangeMemo {
    /// The memo of a copy of `len` bytes: [`SLOTS`] of them where
    /// [`range_memo`] is on and the copy is longer than a page, none
    /// otherwise.
    pub(crate) fn of(len: u64) -> RangeMemo {
        let slots = if range_memo() && len > MIN_LEN { SLOTS } else { 0 };
        RangeMemo::with(slots)
    }

    /// A memo of `slots` slots, all empty.
    fn with(slots: usize) -> RangeMemo {
        RangeMemo {
            slots: vec![(0, 0, 0); slots].into_boxed_slice(),
        }
    }

    /// The asking after which a range that holds `[from, to)` was taken whole
    /// (0: none is known; the slot holds another range, or there is none).
    pub(crate) fn held(&self, from: usize, to: usize) -> u64 {
        self.slots
            .get(slot(from, to, self.slots.len()))
            .filter(|s| s.0 <= from && to <= s.1)
            .map_or(0, |s| s.2)
    }

    /// Notes `[from, to)` as taken whole as of `now`, in the range's own
    /// slot: the range the next submission's draws ask for again is found
    /// there whatever other ranges of the copy were taken since.
    pub(crate) fn note(&mut self, from: usize, to: usize, now: u64) {
        if let Some(s) = self.slots.get_mut(slot(from, to, self.slots.len())) {
            *s = (from, to, now);
        }
    }
}

/// Counts a look that found `[from, to)` as it was
/// ([`Shadow::nothing_new`](super::Shadow::nothing_new)) only by the memo:
/// with the two slots alone (`slots`) it would have been refreshed, and
/// copied ([`MEMO_SAVED`]).
#[cfg(feature = "diagnostics")]
pub(crate) fn answered(from: usize, to: usize, slots: u64, memo: u64, same_without: impl FnOnce(u64) -> bool) {
    if memo > slots && !same_without(slots) {
        MEMO_SAVED[0].fetch_add(1, Ordering::Relaxed);
        MEMO_SAVED[1].fetch_add((to - from) as u64, Ordering::Relaxed);
    }
}

/// The frame-rate line's part for the memo (`VICTORY_RANGE_MEMO=1`): what it
/// saved a frame. Silent without the switch or when it saved nothing.
pub(crate) fn line(frames: f64) {
    if !range_memo() || frames <= 0.0 {
        return;
    }
    let kept = MEMO_SAVED[2].swap(0, Ordering::Relaxed) as f64 / frames;
    // The looks that the memo alone answered are counted where a second look
    // at the range is worth its cost: diagnostics builds (`answered`).
    #[cfg(feature = "diagnostics")]
    {
        let [looks, look_bytes] = [0, 1].map(|i| MEMO_SAVED[i].swap(0, Ordering::Relaxed) as f64 / frames);
        if looks == 0.0 && kept == 0.0 {
            return;
        }
        tracing::info!(
            "ranges of copies known as taken whole by the memo alone, per frame (VICTORY_RANGE_MEMO=0: the last and the \
             longest only): {looks:.0} refreshes found to copy nothing ({:.1} MB not read again), {:.1} MB more left out \
             of refreshes that copied",
            look_bytes / 1e6,
            kept / 1e6
        );
    }
    #[cfg(not(feature = "diagnostics"))]
    if kept != 0.0 {
        tracing::info!(
            "bytes of refreshes that copied left out as the memo had the ranges taken whole, per frame \
             (VICTORY_RANGE_MEMO=0: the last and the longest only): {:.1} MB",
            kept / 1e6
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{RangeMemo, SLOTS, slot};

    fn at(page: usize) -> usize {
        page * 0x1000
    }

    #[test]
    fn a_range_taken_whole_is_held_for_itself() {
        let mut memo = RangeMemo::with(SLOTS);
        assert_eq!(memo.held(at(2), at(5)), 0);
        memo.note(at(2), at(5), 4);
        assert_eq!(memo.held(at(2), at(5)), 4);
    }

    /// A slot holds one range: asking through it about a range whose ends
    /// hash there but that is not inside the range it holds is answered
    /// nothing, not the other range's asking.
    #[test]
    fn a_range_that_shares_a_slot_but_not_the_range_is_not_held() {
        let mut memo = RangeMemo::with(SLOTS);
        memo.note(at(2), at(5), 4);
        let slot_of = slot(at(2), at(5), SLOTS);
        // A range of the copy whose ends hash to the slot of one noted, and
        // that lies outside it (before it, or past its end).
        let elsewhere = (0..64)
            .flat_map(|i| [(at(i), at(i + 1)), (at(2), at(5 + i + 1)), (at(2 * i), at(5))])
            .find(|&(from, to)| slot(from, to, SLOTS) == slot_of && (from < at(2) || to > at(5)))
            .expect("a range of the same slot outside the one noted");
        assert_eq!(memo.held(elsewhere.0, elsewhere.1), 0, "{:#x}..{:#x}", elsewhere.0, elsewhere.1);
        // And the range noted is still found.
        assert_eq!(memo.held(at(2), at(5)), 4);
    }

    /// A memo of one slot forgets the range it held when another is taken:
    /// the first is copied again as before, the second is not, and another
    /// asking of neither is answered nothing.
    #[test]
    fn a_slot_taken_by_another_range_only_forgets() {
        let mut memo = RangeMemo::with(1);
        memo.note(at(2), at(5), 4);
        assert_eq!(memo.held(at(2), at(5)), 4);
        memo.note(at(7), at(9), 6);
        assert_eq!(memo.held(at(2), at(5)), 0);
        assert_eq!(memo.held(at(7), at(9)), 6);
        assert_eq!(memo.held(at(3), at(4)), 0);
        assert_eq!(memo.held(at(7), at(10)), 0);
    }

    #[test]
    fn a_part_of_a_range_taken_whole_is_not_held() {
        let mut memo = RangeMemo::with(SLOTS);
        memo.note(at(2), at(5), 4);
        assert_eq!(memo.held(at(2), at(6)), 0);
        assert_eq!(memo.held(at(1), at(5)), 0);
        assert_eq!(memo.held(at(1), at(6)), 0);
    }

    #[test]
    fn another_range_is_not_held() {
        let mut memo = RangeMemo::with(SLOTS);
        memo.note(at(2), at(5), 4);
        // Another range whose ends hash elsewhere: neither it nor the one
        // noted is found in its slot.
        let other = (at(9), at(10));
        assert_ne!(slot(other.0, other.1, SLOTS), slot(at(2), at(5), SLOTS));
        assert_eq!(memo.held(other.0, other.1), 0);
        assert_eq!(memo.held(at(2), at(5)), 4);
    }

    #[test]
    fn more_ranges_are_remembered_than_the_two_slots() {
        // The point of the memo: a copy with hundreds of ranges a submission
        // keeps them all, where the two slots of `ranged` keep the last and
        // the longest. Ranges that hash to slots of their own.
        let mut taken: Vec<(usize, usize, usize)> = Vec::new();
        let mut used = [false; SLOTS];
        for page in 0..10 * SLOTS {
            let (from, to) = (at(16 + page * 8), at(16 + page * 8 + 4));
            let s = slot(from, to, SLOTS);
            if used[s] {
                continue;
            }
            used[s] = true;
            taken.push((from, to, s));
            if taken.len() == 10 {
                break;
            }
        }
        assert_eq!(taken.len(), 10);
        let mut memo = RangeMemo::with(SLOTS);
        for (i, &(from, to, _)) in taken.iter().enumerate() {
            memo.note(from, to, 4 + i as u64);
        }
        for (i, &(from, to, _)) in taken.iter().enumerate() {
            assert_eq!(memo.held(from, to), 4 + i as u64, "{from:#x}..{to:#x}");
        }
    }

    #[test]
    fn a_slot_without_a_memo_finds_nothing() {
        let mut memo = RangeMemo::with(0);
        memo.note(at(2), at(5), 4);
        assert_eq!(memo.held(at(2), at(5)), 0);
    }

    #[test]
    fn the_switch_says_whether_a_copy_keeps_a_memo() {
        let was = super::RANGE_MEMO_HERE.get();
        super::RANGE_MEMO_HERE.set(Some(false));
        assert!(RangeMemo::of(1 << 20).slots.is_empty());
        super::RANGE_MEMO_HERE.set(Some(true));
        assert_eq!(RangeMemo::of(1 << 20).slots.len(), SLOTS);
        // A copy no longer than one kernel page has nothing to remember that
        // `copied` and the parts would not say.
        assert!(RangeMemo::of(4096).slots.is_empty());
        assert_eq!(RangeMemo::of(4097).slots.len(), SLOTS);
        super::RANGE_MEMO_HERE.set(was);
    }

    #[test]
    fn the_slot_of_a_range_is_its_ends_alone_in_the_table() {
        assert_eq!(slot(0, 0, 0), 0);
        assert_eq!(slot(at(2), at(5), 8), slot(at(2), at(5), 8));
        for slots in [1, 2, 64] {
            for (from, to) in [(0, 1), (at(2), at(5)), (at(9), at(10)), (usize::MAX - 1, usize::MAX)] {
                assert!(slot(from, to, slots) < slots);
            }
        }
        assert_eq!(slot(at(2), at(5), 1), 0);
    }
}
