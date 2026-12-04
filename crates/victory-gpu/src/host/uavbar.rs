//! UAV barriers of our own passes by the buffers they order
//! (`VICTORY_ADDRESS_UAV_BARRIERS=1`; off by default).
//!
//! A global `UAV_BARRIER` (`pResource` null) waits for every shader store
//! recorded before it on the queue; one that names a buffer waits for that
//! buffer's stores and no other's. Two of our passes start with one: the
//! compare of copies in the card's memory ([`crate::host`]'s `card_before`),
//! and the steps done on the card in front of a submission
//! ([`crate::host::card_steps`]). In a camera frame the first is 158 passes,
//! and the frame asks for 1 450–1 850 barrier calls in all.
//!
//! What those two passes touch is known where they are recorded: the card
//! side of each compared copy, its bytes from before and the results, or the
//! buffers a step copies between. A global wait at the head of each costs a
//! flush of the card's UAV caches for buffers nothing of ours wrote;
//! `VICTORY_BARRIER_SKIP` (−0.3 %) only showed that an *empty* global wait is
//! free, and said nothing of the non-empty ones. Under the flag the barriers
//! name their buffers; off, they stay global and nothing else changes.
//!
//! `VICTORY_ADDRESS_UAV_BARRIERS` is read once, like the other switches of
//! this kind, and can also be picked for a stretch of a run with
//! `VICTORY_AB=<s>,VICTORY_ADDRESS_UAV_BARRIERS`.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;

/// Whether UAV barriers of our own passes name the buffers they order
/// (`VICTORY_ADDRESS_UAV_BARRIERS=1`; off by default; A/B-able with
/// `VICTORY_AB=<s>,VICTORY_ADDRESS_UAV_BARRIERS`).
pub(crate) fn on() -> bool {
    if let Some(on) = crate::ab::pick("VICTORY_ADDRESS_UAV_BARRIERS") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_ADDRESS_UAV_BARRIERS").is_some_and(|v| v == "1"))
}

/// Since the last frame-rate line: addressed UAV barriers recorded, global
/// ones, and the barrier calls the two went in (one call a batch, none for
/// an empty one).
pub(crate) static STATS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// A `UAV_BARRIER` on every buffer: what our two passes asked for before the
/// flag.
pub(crate) fn global() -> D3D12_RESOURCE_BARRIER {
    STATS[1].fetch_add(1, Relaxed);
    STATS[2].fetch_add(1, Relaxed);
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                pResource: std::mem::ManuallyDrop::new(None),
            }),
        },
    }
}

/// A `UAV_BARRIER` on one buffer, by its COM pointer: it waits for the shader
/// stores recorded to that buffer before it and no other's.
///
/// A raw pointer and not a `&ID3D12Resource` because the buffers of a pass
/// come from several places: a copy's card side lives in its [`Shadow`] (a
/// field, borrowed for as long as it lives), while its bytes from before are
/// a clone out of a lock (`Shadow::card_sides`): a reference to that clone
/// dies as soon as the clone does, and a barrier built from it would name
/// freed memory. The clone is held in a `Vec` by the caller until the list is
/// recorded, so the pointer is of a live object.
///
/// [`Shadow`]: crate::shadow::Shadow
fn addressed(raw: *mut std::ffi::c_void) -> D3D12_RESOURCE_BARRIER {
    STATS[0].fetch_add(1, Relaxed);
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                // SAFETY: a borrowed pointer the barrier never releases (its
                // field is `ManuallyDrop`): no `AddRef`, no `Release`. The
                // object is alive through the recording of the list. A null
                // pointer is not passed here ([`scoped_raw`] skips it).
                pResource: unsafe { std::mem::transmute_copy(&raw) },
            }),
        },
    }
}

/// `resources` as addressed barriers, each buffer once, in first-seen order.
/// A null pointer is no buffer at all and is skipped: an addressed batch must
/// never turn into a global wait, which would order every buffer there is.
pub(crate) fn scoped_raw(
    resources: impl IntoIterator<Item = *mut std::ffi::c_void>,
) -> Vec<D3D12_RESOURCE_BARRIER> {
    let mut seen: Vec<*mut std::ffi::c_void> = Vec::new();
    let mut barriers = Vec::new();
    for raw in resources {
        if raw.is_null() || seen.contains(&raw) {
            continue;
        }
        seen.push(raw);
        barriers.push(addressed(raw));
    }
    if !barriers.is_empty() {
        STATS[2].fetch_add(1, Relaxed);
    }
    barriers
}

/// A range the compare pass takes on: the copy's card side, and its bytes
/// from before (`None`: no twin was made, and the pass skips the range).
pub(crate) struct CompareRange {
    pub(crate) side: *mut std::ffi::c_void,
    pub(crate) before: Option<*mut std::ffi::c_void>,
}

/// The barriers one compare pass over copies in the card's memory starts
/// with: the card side and the bytes from before of every range it takes,
/// then `differs`, the results it stores into. Each buffer once, and no
/// barrier at all when the pass takes no range (it then touches nothing).
pub(crate) fn compare_targets(
    ranges: impl IntoIterator<Item = CompareRange>,
    differs: *mut std::ffi::c_void,
) -> Vec<D3D12_RESOURCE_BARRIER> {
    let mut raws: Vec<*mut std::ffi::c_void> = Vec::new();
    for range in ranges {
        let Some(before) = range.before else {
            continue;
        };
        raws.push(range.side);
        raws.push(before);
    }
    if !raws.is_empty() {
        raws.push(differs);
    }
    scoped_raw(raws)
}

/// For the frame-rate line: addressed against global UAV barriers of our own
/// passes a frame. Nothing is logged with the flag off, so the line reads as
/// it did.
pub(crate) fn line(frames: f64) {
    if !on() {
        return;
    }
    let [addressed, global, calls] = [0, 1, 2].map(|i| STATS[i].swap(0, Relaxed));
    if addressed + global > 0 {
        tracing::info!(
            "UAV barriers of our own passes per frame (VICTORY_ADDRESS_UAV_BARRIERS=1): {:.0} naming their buffer, {:.0} on \
             every buffer, in {:.0} barrier calls",
            addressed as f64 / frames,
            global as f64 / frames,
            calls as f64 / frames,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::Interface;

    /// A pointer the barriers never dereference: the tests read back the
    /// addresses the barriers name, and no D3D12 call is made.
    fn fake(address: usize) -> *mut std::ffi::c_void {
        address as *mut std::ffi::c_void
    }

    fn named(barrier: &D3D12_RESOURCE_BARRIER) -> Option<*mut std::ffi::c_void> {
        // SAFETY: `Type == UAV` selects the `UAV` variant of the union.
        let resource = unsafe { &barrier.Anonymous.UAV.pResource };
        resource.as_ref().map(|r| r.as_raw())
    }

    /// Off, the pass asks for one barrier and it names no buffer.
    #[test]
    fn a_global_barrier_names_no_resource() {
        let global = global();
        assert_eq!(global.Type, D3D12_RESOURCE_BARRIER_TYPE_UAV);
        assert_eq!(named(&global), None);
    }

    /// On, the barriers name exactly the buffers of the pass: the card side
    /// and the bytes from before of each range it takes, then the results,
    /// each once and in that order.
    #[test]
    fn compare_barriers_name_the_buffers_the_pass_writes() {
        let (side_a, before_a) = (fake(0x1000), fake(0x2000));
        let (side_b, before_b) = (fake(0x3000), fake(0x4000));
        let differs = fake(0x5000);
        let barriers = compare_targets(
            [
                CompareRange {
                    side: side_a,
                    before: Some(before_a),
                },
                // No twin: the recording skips the range, and so does this.
                CompareRange {
                    side: side_b,
                    before: None,
                },
                // A repeat of the first (two declared ranges, one piece).
                CompareRange {
                    side: side_a,
                    before: Some(before_a),
                },
                // A second copy that is taken, after the one that is not.
                CompareRange {
                    side: side_b,
                    before: Some(before_b),
                },
            ],
            differs,
        );
        let named: Vec<_> = barriers.iter().map(named).collect();
        assert_eq!(
            named,
            [
                Some(side_a),
                Some(before_a),
                Some(side_b),
                Some(before_b),
                Some(differs)
            ]
        );
        assert!(
            barriers
                .iter()
                .all(|b| b.Type == D3D12_RESOURCE_BARRIER_TYPE_UAV)
        );
    }

    /// A pass that takes nothing asks for no barrier, and a null pointer is
    /// never named (a null `pResource` is a wait on every buffer).
    #[test]
    fn an_empty_pass_asks_for_nothing_and_nulls_are_skipped() {
        assert!(compare_targets([], fake(0x5000)).is_empty());
        let barriers = scoped_raw([
            std::ptr::null_mut(),
            fake(0x6000),
            std::ptr::null_mut(),
            fake(0x6000),
        ]);
        let named: Vec<_> = barriers.iter().map(named).collect();
        assert_eq!(named, [Some(fake(0x6000))]);
    }

    /// The orders of a step's sources and destinations and of what only later
    /// levels touch come out as one batch, each buffer once.
    #[test]
    fn scoped_barriers_dedup_in_first_seen_order() {
        let (source, dest, later) = (fake(0x7000), fake(0x8000), fake(0x9000));
        let barriers = scoped_raw([source, dest, source, later, dest]);
        let named: Vec<_> = barriers.iter().map(named).collect();
        assert_eq!(named, [Some(source), Some(dest), Some(later)]);
    }
}
