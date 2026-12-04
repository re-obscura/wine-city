//! Shader writes into copies of write-combined title memory stay on the card
//! (`VICTORY_WC_NO_BACK`).
//!
//! The write-back of shader writes ([`Shadow::shader_writes`](super::Shadow),
//! the snapshots after sends, the compare passes after the lists, the fetches
//! of the pieces that differ and their merge into title memory) keeps title
//! memory the newest for the title's CPU. Write-combined memory is what the
//! CPU writes and the GPU reads: the title's CPU does not read it (reads of
//! such memory are uncached on the console, and results the CPU reads go to
//! cacheable memory), so most of what a frame compares needs no fetching back.
//! Of what the gameplay frame compared (the drive of 2026-11-26), the eight
//! largest ranges — about 360 of 730 MB a frame — lie in the title's
//! write-combined memory (protection 0x2404: 2.2 and 3.2 GB), and 36 MB a
//! frame of it came back.
//!
//! Small copies are what the CPU does read back (exposure and the like), so the
//! rule takes only copies of at least [`VICTORY_WC_NO_BACK_MIN_KB`], 1 MiB
//! unless given (the launcher's value; with every copy left, cutscenes went
//! near black, while most of the saving is in a few ranges of hundreds of MB).
//!
//! What it risks, and why it may hold:
//! - The title's CPU reading what shaders wrote there reads older bytes.
//!   Write-combined memory is not what the CPU reads; results it reads go to
//!   cacheable memory (the copies below the smallest included come back as
//!   before).
//! - A page the CPU writes goes up whole from title memory (as before) and so
//!   takes back what shaders wrote in the same 4 KiB page since: mixed pages
//!   lose the shaders' bytes (with the write-back they were in title memory).
//!   Not the changed dwords alone: the title writing a value it wrote before
//!   (a counter set to 0 again) would not go up.
//! - Another host copy of the same bytes (a texture placed there) does not see
//!   what shaders wrote through title memory.
//!
//! What is never taken by the rule, and whose copy-back stays as it was:
//! copies in the PC's memory (the rule is the card's copies alone), copies the
//! CPU maps (a window on the card: our own reads cross the bus and the bytes
//! may be read there), copies not wholly of write-combined memory, copies of
//! title buffers placed in place (nothing is copied for them anyway), and
//! what the host itself copied into title memory ([`copy_writes`], a
//! `CopyBufferRegion` destination: not a shader write).
//!
//! [`copy_writes`]: super::Shadow::copy_writes

use std::sync::OnceLock;
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// Whether what shaders write into copies in the card's memory of
/// write-combined title memory stays there and is not compared, fetched and
/// merged into title memory (`VICTORY_WC_NO_BACK=1`; unset or `=0`: every
/// declared range is copied back, as before — an experiment).
pub(crate) fn no_back() -> bool {
    #[cfg(test)]
    if let Some(on) = NO_BACK_HERE.get() {
        return on;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WC_NO_BACK").is_some_and(|v| v == "1"))
}

#[cfg(test)]
thread_local! {
    /// For a test's thread alone: [`no_back`].
    pub(crate) static NO_BACK_HERE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// For a test's thread alone: [`min_bytes`], in KiB.
    pub(crate) static MIN_KB_HERE: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// The smallest copy whose shader writes [`no_back`] leaves on the card, in
/// bytes (`VICTORY_WC_NO_BACK_MIN_KB`; 1024 KiB, 1 MiB, unless given: `0`
/// takes every copy, which the authors' launcher never does). Small results
/// the title reads back, such as exposure, lie in copies of 64–256 bytes and
/// keep coming back below a floor of a few KiB. The authors' code leaves every
/// copy unless the launcher gives the floor; ours gives it, so the switch alone
/// is the launcher's rule ("skip big copy-backs").
pub(crate) fn min_bytes() -> u64 {
    /// 1 MiB: the floor the authors' launcher gives the switch.
    const DEFAULT_KB: u64 = 1024;
    #[cfg(test)]
    if let Some(kb) = MIN_KB_HERE.get() {
        return kb.saturating_mul(1024);
    }
    static MIN: OnceLock<u64> = OnceLock::new();
    *MIN.get_or_init(|| {
        std::env::var("VICTORY_WC_NO_BACK_MIN_KB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_KB)
            .saturating_mul(1024)
    })
}

/// The smallest copy [`no_back`] takes, when it is on at all.
pub(crate) fn cutoff() -> Option<u64> {
    no_back().then(min_bytes)
}

/// Whether shader writes into a copy stay on the card: the copy is in the
/// card's memory, at least [`min_bytes`] long, and all of its title memory is
/// write-combined. `write_combined` is asked only of a copy the size rule and
/// the memory it is in would take: the hot path asks nothing else.
pub(crate) fn leaves(in_card: bool, copy_len: u64, write_combined: impl FnOnce() -> bool) -> bool {
    cutoff().is_some_and(|min| in_card && copy_len >= min) && write_combined()
}

/// Title memory the title asked for write-combined (the console's 0x400
/// protection bit), as `[start, end)` ([`title_memory_write_combined`]). Noted
/// whether or not the switch is on: a note is data about the title's memory and
/// only [`leaves`] reads it. Few regions (a handful, hundreds of MB to GB
/// each), so a scan is enough.
static WRITE_COMBINED: RwLock<Vec<(u64, u64)>> = RwLock::new(Vec::new());

/// Bumped whenever the notes change ([`title_memory_write_combined`],
/// [`title_memory_write_combined_released`]): a copy's kept answer
/// ([`Shadow::write_combined`](super::Shadow)) is good for the generation it
/// was found in, so memory that stops being write-combined — freed, or
/// committed again with a protection without the bit — cannot stay answered as
/// one.
static GENERATION: AtomicU64 = AtomicU64::new(1);

/// The notes' generation ([`GENERATION`]).
pub(crate) fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

/// Since the last frame-rate line ([`line`]): bytes of shader writes left on
/// the card by [`leaves`], and the declarations (the pieces) they were.
pub(crate) static LEFT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Counts `bytes` of shader writes left on the card in one declaration
/// ([`LEFT`]).
pub(crate) fn left_on_card(bytes: u64) {
    LEFT[0].fetch_add(bytes, Ordering::Relaxed);
    LEFT[1].fetch_add(1, Ordering::Relaxed);
}

/// The title asked for `[at, at + len)` write-combined: its CPU writes the
/// memory and does not read it.
pub fn title_memory_write_combined(at: usize, len: usize) {
    if len == 0 {
        return;
    }
    let (start, end) = (at as u64, (at as u64).saturating_add(len as u64));
    let mut all = WRITE_COMBINED.write().unwrap_or_else(|e| e.into_inner());
    // A title may ask for the same region twice (a re-commit): once is enough.
    if all.contains(&(start, end)) {
        return;
    }
    all.push((start, end));
    drop(all);
    GENERATION.fetch_add(1, Ordering::Release);
}

/// The title's memory `[at, at + len)` is no longer known write-combined: it
/// was let go (`len` 0: the whole allocation at `at` is gone, and what was
/// noted inside it), or committed again with a protection without the bit
/// ([`super::title_memory_gpu_released`], the HLE's `note_gpu_protection`).
/// A region the range crosses is cut, not dropped: the parts outside are
/// still committed write-combined memory (a release from the middle leaves
/// two).
pub fn title_memory_write_combined_released(at: usize, len: usize) {
    let (start, end) = (at as u64, (at as u64).saturating_add(len as u64));
    let mut all = WRITE_COMBINED.write().unwrap_or_else(|e| e.into_inner());
    // Of the whole allocation at `at`: the end of the region it was noted as,
    // whose inside was noted in parts of its own too.
    let whole_end = if len == 0 {
        all.iter()
            .filter(|&&(from, _)| from == start)
            .map(|&(_, to)| to)
            .max()
    } else {
        None
    };
    let mut kept = Vec::with_capacity(all.len() + 1);
    let mut changed = false;
    for &(from, to) in all.iter() {
        if len == 0 {
            // The region noted at `at` itself, and the parts of the allocation
            // noted inside it: their address may be other memory's now.
            let inside = from == start || whole_end.is_some_and(|end| from > start && from < end);
            if inside {
                changed = true;
            } else {
                kept.push((from, to));
            }
            continue;
        }
        if to <= start || from >= end {
            kept.push((from, to));
            continue;
        }
        changed = true;
        if from < start {
            kept.push((from, start));
        }
        if to > end {
            kept.push((end, to));
        }
    }
    if changed {
        *all = kept;
        drop(all);
        GENERATION.fetch_add(1, Ordering::Release);
    }
}

/// Whether all of `[start, start + len)` lies in write-combined title memory
/// (in one region the title asked for so: regions are hundreds of MB to GB).
pub(crate) fn is_write_combined(start: u64, len: u64) -> bool {
    let end = start.saturating_add(len);
    let all = WRITE_COMBINED.read().unwrap_or_else(|e| e.into_inner());
    all.iter().any(|&(from, to)| from <= start && end <= to)
}

/// [`is_write_combined`] of `[at, at + len)` of title memory: a note of the
/// title's memory, read by the HLE's tests (the notes are kept whether or not
/// the switch is on).
pub fn title_memory_is_write_combined(at: usize, len: usize) -> bool {
    is_write_combined(at as u64, len as u64)
}

/// The frame-rate line's part for the switch (`VICTORY_WC_NO_BACK=1`): what
/// its rule left on the card a frame. Silent without the switch or when it
/// left nothing.
pub(crate) fn line(frames: f64) {
    if !no_back() || frames <= 0.0 {
        return;
    }
    let [left, pieces] = [0, 1].map(|i| LEFT[i].swap(0, Ordering::Relaxed));
    if left == 0 {
        return;
    }
    tracing::info!(
        "shader writes left on the card per frame (VICTORY_WC_NO_BACK, copies from {} KiB of write-combined title memory): \
         {:.1} MB declared written in {:.0} pieces, not compared, fetched or merged into title memory",
        min_bytes() / 1024,
        left as f64 / 1e6 / frames,
        pieces as f64 / frames
    );
}

/// For the tests of the notes: one test at a time. The harness runs them on
/// many threads of one process, and the notes, their generation and [`LEFT`]
/// are shared: a test reading one between two of its own calls while another
/// test noted a region, released one or counted a write would see the other
/// test's change (the windows widen on a loaded machine). Every test that
/// touches them holds this, in this module and in
/// [`super::wc_no_back_tests`](super::Shadow).
#[cfg(test)]
pub(crate) fn serial() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::{
        LEFT, MIN_KB_HERE, NO_BACK_HERE, generation, is_write_combined, leaves, min_bytes, no_back,
        title_memory_write_combined, title_memory_write_combined_released,
    };
    use std::sync::atomic::Ordering;

    /// Runs `test` with the switch as `on` says and, when given, a smallest
    /// copy of `min_kb`, then puts the thread's switches back.
    fn with_switch<T>(on: bool, min_kb: Option<u64>, test: impl FnOnce() -> T) -> T {
        let (was_on, was_min) = (NO_BACK_HERE.get(), MIN_KB_HERE.get());
        NO_BACK_HERE.set(Some(on));
        MIN_KB_HERE.set(min_kb);
        let out = test();
        NO_BACK_HERE.set(was_on);
        MIN_KB_HERE.set(was_min);
        out
    }

    /// With the switch on, a copy in the card's memory of write-combined
    /// memory from the smallest on stays on the card; a smaller one comes
    /// back as before.
    #[test]
    fn a_big_write_combined_copy_is_left_on_the_card_and_a_small_one_is_not() {
        let _one = super::serial();
        with_switch(true, Some(1024), || {
            assert!(leaves(true, 1 << 20, || true));
            assert!(leaves(true, 300 << 20, || true));
            assert!(!leaves(true, (1 << 20) - 1, || true));
            assert!(!leaves(true, 4096, || true));
        });
    }

    /// Without the switch nothing is left, whatever the copy: every declared
    /// range is compared, fetched and merged as before.
    #[test]
    fn without_the_switch_every_write_comes_back() {
        let _one = super::serial();
        with_switch(false, Some(0), || {
            assert!(!no_back());
            assert_eq!(min_bytes(), 0);
            for len in [1, 4096, 1 << 20, 1 << 30] {
                assert!(!leaves(true, len, || true), "{len}");
            }
        });
        // And an unset thread's answer is the environment's, which the tests
        // do not set: off, with the authors' launcher floor (1 MiB) rather
        // than every copy.
        let was = NO_BACK_HERE.get();
        NO_BACK_HERE.set(None);
        let (on, min) = (no_back(), min_bytes());
        NO_BACK_HERE.set(was);
        if !on {
            assert!(
                !leaves(true, 1 << 30, || true),
                "off means every write comes back"
            );
            // (A shell may give `VICTORY_WC_NO_BACK_MIN_KB`: only its absence
            // is asserted as the common case.)
            if std::env::var_os("VICTORY_WC_NO_BACK_MIN_KB").is_none() {
                assert_eq!(min, 1024 * 1024, "the launcher's floor is the default");
            }
        }
    }

    /// The smallest copy is read in kilobytes (`VICTORY_WC_NO_BACK_MIN_KB`).
    #[test]
    fn the_smallest_copy_is_read_in_kilobytes() {
        let _one = super::serial();
        with_switch(true, Some(1024), || assert_eq!(min_bytes(), 1024 * 1024));
        with_switch(true, Some(0), || assert_eq!(min_bytes(), 0));
        with_switch(true, Some(3), || assert_eq!(min_bytes(), 3 * 1024));
    }

    /// Copies in the PC's memory, copies of memory that is not
    /// write-combined, and copies below the smallest are declared for
    /// comparison as before.
    #[test]
    fn only_big_write_combined_copies_in_the_cards_memory_are_left() {
        let _one = super::serial();
        with_switch(true, Some(64), || {
            assert!(!leaves(false, 1 << 20, || true), "the PC's memory");
            assert!(!leaves(true, 1 << 20, || false), "not write-combined");
            assert!(!leaves(false, 1 << 20, || false), "neither");
            assert!(leaves(true, 64 * 1024, || true));
            // What is write-combined is only asked of a copy the size rule and
            // the memory would take: the lookup of the registry costs a lock.
            let asked = std::cell::Cell::new(0);
            leaves(false, 1 << 20, || {
                asked.set(asked.get() + 1);
                true
            });
            leaves(true, 1024, || {
                asked.set(asked.get() + 1);
                true
            });
            assert_eq!(asked.get(), 0);
            assert!(leaves(true, 1 << 20, || {
                asked.set(asked.get() + 1);
                true
            }));
            assert_eq!(asked.get(), 1);
        });
    }

    /// A region noted write-combined takes a copy only whole: a copy a byte
    /// past its end is not of it.
    #[test]
    fn a_write_combined_region_takes_only_copies_that_lie_inside_it() {
        let _one = super::serial();
        // Far from the addresses the other tests note.
        let base = 0x7f00_0000_0000usize;
        with_switch(true, Some(0), || {
            title_memory_write_combined(base, 0x100_0000);
            assert!(is_write_combined(base as u64, 0x1000));
            assert!(is_write_combined(base as u64 + 0xff_f000, 0x1000));
            assert!(is_write_combined(base as u64, 0x100_0000));
            assert!(
                !is_write_combined(base as u64 + 0xff_f000, 0x2000),
                "past the end"
            );
            assert!(
                !is_write_combined(base as u64 - 0x1000, 0x2000),
                "from before the start"
            );
            assert!(
                !is_write_combined(base as u64 + 0x100_0000, 0x1000),
                "after it"
            );
        });
    }

    /// A release is cut from the notes, not dropped whole: a part outside the
    /// range stays write-combined (a release from the middle leaves two), and
    /// a whole allocation's release takes what was noted inside it as well.
    #[test]
    fn a_released_region_is_cut_to_what_stays() {
        let _one = super::serial();
        let base = 0x7f00_1000_0000usize;
        with_switch(true, Some(0), || {
            title_memory_write_combined(base, 0x10_0000);
            title_memory_write_combined_released(base + 0x10_0000, 0x1000);
            assert!(
                is_write_combined(base as u64, 0x1000),
                "a page beside it changes nothing"
            );
            title_memory_write_combined_released(base, 0);
            assert!(
                !is_write_combined(base as u64, 0x1000),
                "the whole allocation is gone"
            );
        });
        // The first half freed: the second stays, the first does not, and a
        // range astride the cut is in neither.
        let other = 0x7f00_2000_0000usize;
        with_switch(true, Some(0), || {
            title_memory_write_combined(other, 0x10_0000);
            title_memory_write_combined_released(other, 0x8_0000);
            assert!(!is_write_combined(other as u64, 0x1000), "the freed half");
            assert!(
                is_write_combined(other as u64 + 0x8_0000, 0x1000),
                "the half that stays"
            );
            assert!(
                !is_write_combined(other as u64 + 0x7_f000, 0x2000),
                "across the cut"
            );
        });
        // Freed from the middle: both ends stay, the reach between does not.
        let mid = 0x7f00_3000_0000usize;
        with_switch(true, Some(0), || {
            title_memory_write_combined(mid, 0x10_0000);
            title_memory_write_combined_released(mid + 0x4_0000, 0x8_0000);
            assert!(
                is_write_combined(mid as u64, 0x1000),
                "the first part stays"
            );
            assert!(
                is_write_combined(mid as u64 + 0xc_0000, 0x1000),
                "and the last"
            );
            assert!(
                !is_write_combined(mid as u64 + 0x4_0000, 0x1000),
                "the rest is gone"
            );
        });
        // A part noted inside the allocation (a commit of its own) goes with
        // the whole allocation's release.
        let big = 0x7f00_4000_0000usize;
        with_switch(true, Some(0), || {
            title_memory_write_combined(big, 0x20_0000);
            title_memory_write_combined(big + 0x10_0000, 0x1000);
            title_memory_write_combined_released(big, 0);
            assert!(!is_write_combined(big as u64, 0x1000));
            assert!(
                !is_write_combined(big as u64 + 0x10_0000, 0x1000),
                "noted inside it"
            );
        });
    }

    /// The generation of the notes changes when they do, and only then: a copy
    /// that keeps its answer ([`Shadow::write_combined`]) is told when the
    /// memory it was found in stops being write-combined.
    #[test]
    fn the_generation_of_the_notes_changes_with_them() {
        let _one = super::serial();
        let base = 0x7f00_5000_0000usize;
        with_switch(true, Some(0), || {
            let was = generation();
            assert_eq!(generation(), was);
            title_memory_write_combined(base, 0x1000);
            let noted = generation();
            assert_ne!(noted, was, "a note is a change");
            title_memory_write_combined(base, 0x1000);
            assert_eq!(generation(), noted, "the same region again is none");
            title_memory_write_combined_released(base + 0x10_0000, 0x1000);
            assert_eq!(generation(), noted, "a release beside it is none");
            title_memory_write_combined_released(base, 0);
            assert_ne!(generation(), noted, "a release that cuts is a change");
        });
    }

    /// Without the switch a note is still data about the title's memory, but
    /// nothing is left on the card and nothing is counted: the copy-back is
    /// what it was.
    #[test]
    fn without_the_switch_nothing_is_left_or_counted() {
        let _one = super::serial();
        let base = 0x7f00_6000_0000usize;
        with_switch(false, None, || {
            title_memory_write_combined(base, 0x10_0000);
            assert!(
                is_write_combined(base as u64, 0x1000),
                "the notes are kept, as data"
            );
            assert!(!leaves(true, 1 << 30, || true));
        });
        // The counters are the frame line's: a test that left writes on the
        // card counted them, and the line takes them.
        with_switch(true, Some(0), || {
            let before = LEFT[0].load(Ordering::Relaxed);
            super::left_on_card(4096);
            assert_eq!(LEFT[0].load(Ordering::Relaxed) - before, 4096);
            assert!(
                LEFT[1].load(Ordering::Relaxed) >= 1,
                "a declaration is counted with its bytes"
            );
        });
    }
}
