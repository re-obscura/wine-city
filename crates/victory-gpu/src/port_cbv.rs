//! Renderer port #5: the title's constant buffers read by the card where the
//! title has them (`VICTORY_PORT_CBV=1`, off by default; read in [`on`]).
//!
//! What the console allows: a constant buffer anywhere on 16 bytes. What
//! D3D12 asks: a constant buffer view on 256. So the layer made every
//! constant buffer a draw's tables name afresh at each submission: a copy of
//! its bytes (out of title memory, on the CPU) into upload memory of its own
//! on 256, and a view of that ([`crate::draw`]'s tables, `defer_constants`):
//! ~23,000 a frame of the city, ~9 MB, and as many steps of the submitting
//! thread. With renderer port 1 (`VICTORY_PORT_CONSTANTS=1`) the memory they
//! are copied out of is the card's to read in place already.
//!
//! What is done here instead: shaders are translated to read constant buffers
//! as raw bytes (`victory_shader::emit::constants_raw`): a table's through
//! the raw twin of its slot, a root one as a root SRV. A raw view starts on 16
//! bytes, a root SRV on 4. So a constant buffer of a table in title memory in
//! place is a raw view of the title's bytes, made in the twin of its slot,
//! and nothing is copied or done at submission; a root one is bound at its
//! address as root SRVs are. Constant buffers anywhere else are copied as
//! before (the twin of their slot is a raw view of the copy, as it was).
//! The twin of a title slot that holds a constant buffer view is a raw view
//! of its bytes too (it was a constant buffer view: a raw read through one
//! on AMD has no end).
//!
//! What it assumes: what the card reads of a constant buffer at a draw is
//! what the title's CPU wrote before it submitted, as for every other title
//! buffer in place (renderer port 1): before, the copy at submission was
//! taken then whatever the title wrote after. The title writes its constants
//! into a ring it waits on its fences for.
//!
//! On a tier 2 host (one shader-visible heap of [`crate::descriptor::host`]'s
//! `PORTABLE_VIEWS`), there is no heap of `2 * RAW_TWINS` views, so raw twins
//! are off and no constant buffer can be read in place; the frame line counts
//! every such copy as "no twin heap", not as "not on 16 bytes". The answer
//! there is a root SRV (4-byte alignment, no descriptor), not a raw view.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Whether renderer port #5 is on: the shaders' side
/// (`victory_shader::emit::constants_raw`) and the host's views follow the
/// same switch.
pub(crate) fn on() -> bool {
    victory_shader::emit::constants_raw()
}

/// Whether a table's constant buffer in title memory in place is given to the
/// card where it is (on with the port; `VICTORY_PORT_CBV_PLACE=0`: copied as
/// before, and read through the raw twin all the same). With
/// `VICTORY_AB=<s>,VICTORY_PORT_CBV_PLACE` (diagnostics builds) on and off
/// while the title runs: both sides measured in one run.
pub(crate) fn in_place_on() -> bool {
    on() && crate::toggled!("VICTORY_PORT_CBV_PLACE")
}

/// Why a table's constant buffer was copied as before ([`copied`]): one
/// reason each, so a run's line says what actually stopped the raw view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Why {
    /// In place, on 16 bytes and with bytes to view, but no raw twin heap:
    /// `raw_views()` is 0 because the device would not make a heap of
    /// `2 * RAW_TWINS` views (a tier 2 host caps a shader-visible heap at
    /// `PORTABLE_VIEWS`), so no slot has a twin at all.
    NoTwins,
    /// In place, on 16 bytes and with bytes, and the heap has twins, but the
    /// slot has no twin (an index past their end).
    NoTwin,
    /// The bytes are not in place in the buffer the slot's copy views.
    NotInPlace,
    /// In place, but not on the 16 bytes a raw view starts at.
    Unaligned,
    /// Nothing to view: a zero size, or fewer than four bytes left in the
    /// buffer after the offset.
    Size,
}

/// Since the last line: tables' constant buffers given in place, their bytes;
/// copied as before by reason ([`Why`]); title slots' constant buffers whose
/// twin is a raw view.
static STATS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];

/// A table's constant buffer of `size` bytes was given in place.
pub(crate) fn in_place(size: u32) {
    STATS[0].fetch_add(1, Relaxed);
    STATS[1].fetch_add(u64::from(size), Relaxed);
}

/// The `STATS` slot `why` counts in.
fn stat_slot(why: Why) -> usize {
    match why {
        Why::NotInPlace => 2,
        Why::Unaligned => 3,
        Why::NoTwins => 7,
        Why::NoTwin => 8,
        Why::Size => 9,
    }
}

/// A table's constant buffer was copied as before, for `why`.
pub(crate) fn copied(why: Why) {
    STATS[stat_slot(why)].fetch_add(1, Relaxed);
}

/// A title slot's constant buffer view got a raw twin.
pub(crate) fn twinned() {
    STATS[4].fetch_add(1, Relaxed);
}

/// A table's constant buffer that a **root SRV** could carry instead
/// (`VICTORY_PORT_CBV=1` counts them whether or not it is on the
/// capturing path): `[5]` the ones within a root view's size, `[6]` their
/// bytes. A root SRV starts on 4 bytes and needs no descriptor at all, so
/// these are the entries the ABI step would take out of the tables — the
/// number says what that step is worth.
pub(crate) fn root_candidate(size: u32) {
    STATS[5].fetch_add(1, Relaxed);
    STATS[6].fetch_add(u64::from(size), Relaxed);
}

/// Whether a constant buffer at host address `gpu` can be a raw view of
/// those bytes: on 16 bytes.
pub(crate) fn raw_ok(gpu: u64) -> bool {
    gpu.is_multiple_of(16)
}

/// The offset of `gpu` in a buffer at `base` of `width` bytes for a raw view,
/// or the reason it has none ([`Why::NotInPlace`], [`Why::Unaligned`]).
pub(crate) fn raw_offset(base: u64, width: u64, gpu: u64) -> Result<u64, Why> {
    let offset = gpu.checked_sub(base).filter(|&o| o < width).ok_or(Why::NotInPlace)?;
    if !raw_ok(offset) {
        return Err(Why::Unaligned);
    }
    Ok(offset)
}

/// For the frame-rate line.
pub(crate) fn log(frames: f64) {
    let candidates = STATS[5].load(Relaxed) > 0;
    if !on() && !candidates {
        return;
    }
    let s: Vec<f64> = STATS.iter().map(|s| s.swap(0, Relaxed) as f64 / frames.max(1e-9)).collect();
    tracing::info!(
        "renderer port 5 (VICTORY_PORT_CBV=1) per frame: {:.0} tables' constant buffers read by the card in place ({:.1} KB not copied, \
         no step at submission); copied as before: {:.0} not in place, {:.0} not on 16 bytes, {:.0} with no twin heap, \
         {:.0} with no twin slot, {:.0} with no bytes; {:.0} title slots' constant buffers with a raw twin",
        s[0],
        s[1] / 1024.0,
        s[2],
        s[3],
        s[7],
        s[8],
        s[9],
        s[4],
    );
    if s[5] > 0.0 {
        tracing::info!(
            "constant buffers a root SRV would carry (the ABI step): {:.0} a frame, {:.1} KB, \
             of the in-place ones {:.0} are not on 16 bytes and cannot be a raw view of the table",
            s[5],
            s[6] / 1024.0,
            s[3],
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_views_need_sixteen_bytes() {
        assert!(raw_ok(0x3500_0010));
        assert!(raw_ok(0x3500_0100));
        assert!(!raw_ok(0x3500_0008));
        assert!(!raw_ok(0x3500_0004));
    }

    #[test]
    fn raw_offset_gives_the_reason() {
        assert_eq!(raw_offset(0x1000, 0x200, 0x1020), Ok(0x20));
        assert_eq!(raw_offset(0x1000, 0x200, 0x1008), Err(Why::Unaligned));
        assert_eq!(raw_offset(0x1000, 0x200, 0xff0), Err(Why::NotInPlace));
        assert_eq!(raw_offset(0x1000, 0x200, 0x1200), Err(Why::NotInPlace));
    }

    #[test]
    fn every_reason_has_its_own_counter() {
        let slots = [
            stat_slot(Why::NotInPlace),
            stat_slot(Why::Unaligned),
            stat_slot(Why::NoTwins),
            stat_slot(Why::NoTwin),
            stat_slot(Why::Size),
        ];
        for (i, slot) in slots.iter().enumerate() {
            assert!(*slot < STATS.len());
            assert!(!slots[..i].contains(slot), "two reasons share counter {slot}");
            // The split must not move a copy into "in place" (0) or its bytes (1).
            assert!(*slot > 1);
        }
    }
}
