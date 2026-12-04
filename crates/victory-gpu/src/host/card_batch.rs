//! The card's compare and rehash passes batched into one dispatch
//! (`VICTORY_CARD_BATCH`).
//!
//! A range declared by a submission, and the pieces hashed again after ranges
//! were sent up, each had a `Dispatch` of their own ([`super::card_pass`]): a
//! frame had 158 compare passes and 47 to 50 hash passes over the copies in
//! the card's memory, and booking them took the frame's thread about 6.8 to
//! 7.2 ms. The runs of one copy now go as a job list to
//! [`CARD_COMPARE_BATCH`], which takes `[piece, out_at_bytes]` entries from
//! upload memory, so a copy's runs are one dispatch (of one mode).
//!
//! The hashes and the flags are those of the one-pass-per-run shader, bit for
//! bit (`indirect::tests::warp_card_compare_batch_matches_single_pass`), and
//! the runs keep the order they had. `VICTORY_CARD_BATCH=1`: on; unset or
//! `0`: one dispatch per run, as before, and nothing of this is made (no
//! shader, no root signature, no pipeline state, no upload memory).
//!
//! What the frame-rate line says of it ([`line`]) is dispatches against the
//! runs they stand for: [`super::CARD_PASSES`] then counts dispatches, not
//! runs, for the hash passes and the compare passes.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use windows::Win32::Graphics::Direct3D12::*;

/// Whether the runs of a copy go to [`CARD_COMPARE_BATCH`] in one dispatch
/// (`VICTORY_CARD_BATCH=1`; off by default, and off is one `Dispatch` per run,
/// as before).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_CARD_BATCH").is_some_and(|v| v == "1"))
}

/// Batched piece-table variant of [`super::CARD_COMPARE`]: instead of one
/// `Dispatch` per contiguous piece span, one `Dispatch` takes an arbitrary
/// list of `(piece, out_at_bytes)` jobs, each a piece of the copy `now` and
/// `hashes` are bound to. The hash of a piece is made exactly as
/// [`super::CARD_COMPARE`] makes it, so the hashes stored and the dwords of
/// `differs` are the same.
pub(crate) const CARD_COMPARE_BATCH: &str = r#"
#define RS "RootConstants(num32BitConstants=4, b0), SRV(t0), SRV(t1), UAV(u0), UAV(u1)"
cbuffer Batch : register(b0) {
    uint skew;     // where the copy starts in its piece 0
    uint size;     // the copy's buffer, in bytes (a multiple of 64 KiB)
    uint job_base; // byte offset of the first uint2(piece, out_at_bytes) job in `jobs`
    uint compare;  // 0: the hashes are stored; else compared with those stored (2: and then stored)
};
ByteAddressBuffer now : register(t0);
// 8 bytes per job: the piece to hash and the dword of `differs` its flag goes
// to, in bytes (unused by the hash passes).
ByteAddressBuffer jobs : register(t1);
RWByteAddressBuffer hashes : register(u0);
RWByteAddressBuffer differs : register(u1);
groupshared uint4 parts[64];
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_GroupID, uint thread : SV_GroupIndex) {
    uint2 job = jobs.Load2(job_base + id.x * 8u);
    uint piece = job.x;
    uint out_at = job.y;
    uint lo = piece * 65536u;
    lo = lo > skew ? lo - skew : 0u;
    uint hi = min((piece + 1u) * 65536u - skew, size);
    lo = lo & ~15u;
    hi = (hi + 15u) & ~15u;
    uint4 h = uint4(0x9E3779B9u, 0x85EBCA6Bu, 0xC2B2AE35u, 0x27D4EB2Fu) + thread;
    uint at = lo + thread * 16u;
    // Eight loads at once: one after the other, each waits for memory.
    [loop]
    for (; at + 7168u < hi; at += 8192u) {
        uint4 v0 = now.Load4(at + 0u);
        uint4 v1 = now.Load4(at + 1024u);
        uint4 v2 = now.Load4(at + 2048u);
        uint4 v3 = now.Load4(at + 3072u);
        uint4 v4 = now.Load4(at + 4096u);
        uint4 v5 = now.Load4(at + 5120u);
        uint4 v6 = now.Load4(at + 6144u);
        uint4 v7 = now.Load4(at + 7168u);
        h = (h ^ v0) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v1) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v2) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v3) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v4) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v5) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v6) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v7) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
    }
    [loop]
    for (; at < hi; at += 1024u) {
        h = (h ^ now.Load4(at)) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
    }
    parts[thread] = h;
    GroupMemoryBarrierWithGroupSync();
    if (thread != 0u) return;
    h = parts[0];
    [loop]
    for (uint i = 1u; i < 64u; ++i) {
        h = (h ^ parts[i]) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
    }
    if (compare != 0u) {
        // The flag, and above it 31 bits of the hash (`torn`).
        uint folded = h.x ^ (h.y * 3u) ^ (h.z * 5u) ^ (h.w * 7u);
        differs.Store(out_at, (folded << 1u) | (any(h != hashes.Load4(piece * 16u)) ? 1u : 0u));
        // With the copy-back on its own thread: the next compare of the
        // piece finds what is written from here on.
        if (compare == 2u) hashes.Store4(piece * 16u, h);
    } else {
        hashes.Store4(piece * 16u, h);
    }
}
"#;

/// Since the last frame-rate line, of the batched passes: the `Dispatch`
/// calls made, the passes they stand for, and the jobs they took.
static BATCH: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Room for `pieces` more jobs in a table of `cap` entries with `taken`
/// already out to plans in the air: `None` where the table cannot hold them
/// (the runs then have a pass each, as before).
///
/// A group is never cut to what is left: half its pieces batched and half one
/// pass each would need the same bindings and the same order twice for no
/// gain, so a partial fit is a fallback like no fit at all.
pub(crate) fn room(cap: u32, taken: u32, pieces: u64) -> Option<u32> {
    u32::try_from(pieces).ok().filter(|&n| n <= cap.saturating_sub(taken))
}

/// What makes a dispatch of the compare: the copy the piece hashes are of
/// (`now`), its bytes from before (`hashes`), where the copy starts in its
/// piece 0, the copy's buffer size, and the mode (2: the hash made is stored
/// as well).
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct CompareKey {
    pub(crate) buffer: u64,
    pub(crate) before: u64,
    pub(crate) skew: u32,
    pub(crate) size: u32,
    pub(crate) mode: u32,
}

/// The groups one dispatch takes: maximal stretches of consecutive `keys`
/// that are equal, as `(first, count)`.
///
/// Only consecutive keys join, so the order of the runs, and with it the order
/// of the dispatches that write `differs` and `hashes`, is the one the runs had
/// (a declared run and a looked-at run of one copy may hold the same piece with
/// different modes).
pub(crate) fn consecutive<K: PartialEq>(keys: &[K]) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    let mut from = 0;
    for i in 1..keys.len() {
        if keys[i] != keys[from] {
            out.push((from, i - from));
            from = i;
        }
    }
    if !keys.is_empty() {
        out.push((from, keys.len() - from));
    }
    out
}

/// Writes the `[piece, out_at_bytes]` jobs of `runs` (`(first piece, pieces,
/// the run's first dword in `differs`)`) at job index `first_job`. Returns the
/// jobs written; `at` is unused by the hash passes.
///
/// # Safety
/// `jobs` is the CPU mapping of the job table and `[first_job, first_job +
/// the runs' pieces)` lies in it.
pub(crate) unsafe fn write_jobs(jobs: usize, first_job: u32, runs: impl Iterator<Item = (u32, u32, u32)>) -> u32 {
    let mut count = 0u32;
    // SAFETY: the caller's: every entry written lies in the table.
    unsafe {
        let mut out = (jobs as *mut [u32; 2]).add(first_job as usize);
        for (first, pieces, at) in runs {
            for p in 0..pieces {
                out.write([first + p, (at + p) * 4]);
                out = out.add(1);
                count += 1;
            }
        }
    }
    count
}

/// The `Dispatch` calls `count` jobs from job index `first_job` are cut into:
/// `(the dispatch's first job, its jobs)`, a dispatch holding
/// `D3D12_CS_DISPATCH_MAX_THREAD_GROUPS_PER_DIMENSION` groups at most.
pub(crate) fn cuts(first_job: u32, count: u32) -> impl Iterator<Item = (u32, u32)> {
    const MOST: u32 = D3D12_CS_DISPATCH_MAX_THREAD_GROUPS_PER_DIMENSION;
    let mut done = 0u32;
    std::iter::from_fn(move || {
        if done >= count {
            return None;
        }
        let n = (count - done).min(MOST);
        let first = first_job + done;
        done += n;
        Some((first, n))
    })
}

/// Dispatches `count` jobs from job index `first_job` through
/// [`CARD_COMPARE_BATCH`] (`mode` as the shader's `compare`): the number of
/// `Dispatch` calls, as a dispatch holds `D3D12_CS_DISPATCH_MAX_THREAD_GROUPS_PER_DIMENSION`
/// groups at most ([`cuts`]).
///
/// # Safety
/// The list is open with the batch root signature, its pipeline, and `now`,
/// `jobs`, `hashes`, `differs` bound, and every job lies in those buffers.
pub(crate) unsafe fn pass(
    list: &ID3D12GraphicsCommandList,
    skew: u32,
    size: u32,
    first_job: u32,
    count: u32,
    mode: u32,
) -> u64 {
    let mut dispatches = 0u64;
    for (first, n) in cuts(first_job, count) {
        let constants = [skew, size, first * 8, mode];
        // SAFETY: the caller's.
        unsafe {
            list.SetComputeRoot32BitConstants(0, 4, constants.as_ptr().cast(), 0);
            list.Dispatch(n, 1, 1);
        }
        dispatches += 1;
    }
    BATCH[0].fetch_add(dispatches, Ordering::Relaxed);
    dispatches
}

/// Counts a batched pass: the runs it stands for and the jobs it wrote.
pub(crate) fn took(runs: u64, jobs: u64) {
    BATCH[1].fetch_add(runs, Ordering::Relaxed);
    BATCH[2].fetch_add(jobs, Ordering::Relaxed);
}

/// The frame-rate line's part for the switch (`VICTORY_CARD_BATCH=1`):
/// dispatches made a frame against the runs they stand for. Silent without
/// the switch or when it batched nothing.
pub(crate) fn line(frames: f64) {
    if !on() || frames <= 0.0 {
        return;
    }
    let [dispatches, runs, jobs] = [0, 1, 2].map(|i| BATCH[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if dispatches == 0.0 {
        return;
    }
    tracing::info!(
        "our passes over copies in the card's memory batched (VICTORY_CARD_BATCH=1), per frame: {dispatches:.0} dispatches \
         where {runs:.0} runs had a pass each, over {jobs:.0} jobs"
    );
}

#[cfg(test)]
mod tests {
    use super::{CompareKey, cuts, consecutive, room, write_jobs};

    /// A table holds what is left of it, and not a job more. A partial fit is
    /// no fit: the caller then takes the one-pass-per-run route whole.
    #[test]
    fn room_counts_what_the_table_holds() {
        assert_eq!(room(10, 0, 10), Some(10));
        assert_eq!(room(10, 4, 6), Some(6));
        assert_eq!(room(10, 4, 7), None);
        assert_eq!(room(10, 8, 3), None, "two left for three jobs: a fallback, not a cut");
        assert_eq!(room(10, 10, 0), Some(0));
        assert_eq!(room(10, 10, 1), None);
        // A table taken beyond its end (which the callers never make) holds
        // nothing rather than wrapping.
        assert_eq!(room(10, 12, 1), None);
        assert_eq!(room(0, 0, 1), None);
        assert_eq!(room(u32::MAX, 0, u64::MAX), None);
    }

    /// Jobs are cut into dispatches of at most the dimension's most, each
    /// naming where its first job lies, and a count of none makes no dispatch.
    #[test]
    fn cuts_hold_every_job_once_with_a_dispatch_at_a_time() {
        const MOST: u32 = 65_535;
        assert_eq!(cuts(0, 0).count(), 0);
        assert_eq!(cuts(7, 1).collect::<Vec<_>>(), [(7, 1)]);
        assert_eq!(cuts(0, MOST).collect::<Vec<_>>(), [(0, MOST)]);
        assert_eq!(cuts(0, MOST + 1).collect::<Vec<_>>(), [(0, MOST), (MOST, 1)]);
        assert_eq!(
            cuts(9, MOST * 2 + 5).collect::<Vec<_>>(),
            [(9, MOST), (9 + MOST, MOST), (9 + MOST * 2, 5)]
        );
        // Every job is in exactly one dispatch, in order, `(first, n)` back to
        // back.
        let mut at = 0;
        for (first, n) in cuts(3, MOST * 2 + 17) {
            assert_eq!(first, 3 + at);
            assert!(n > 0 && n <= MOST);
            at += n;
        }
        assert_eq!(at, MOST * 2 + 17);
    }

    /// The key of the compare holds a copy, its bytes from before, where the
    /// copy starts in its piece 0, its size, and the mode: a declared run and
    /// a looked-at run of one copy that hold the same piece are two groups
    /// (modes 2 and 1), each in the order the runs had.
    #[test]
    fn groups_follow_the_compare_keys_in_the_order_of_the_runs() {
        let key = |before: u64, skew: u32, size: u32, mode: u32| CompareKey {
            buffer: 0x7f00_0000,
            before,
            skew,
            size,
            mode,
        };
        let declared = key(0x9000_0000, 4096, 1 << 20, 2);
        let looked = key(0x9000_0000, 4096, 1 << 20, 1);
        let other = key(0x9000_1000, 4096, 1 << 20, 1);
        // Declared ranges of one copy, then the looked-at ones, then another
        // copy's: three changes of key, never a jump back.
        let keys = [
            Some(declared.clone()),
            Some(declared.clone()),
            Some(looked.clone()),
            Some(other.clone()),
            None,
            Some(other.clone()),
        ];
        assert_eq!(consecutive(&keys), [(0, 2), (2, 1), (3, 1), (4, 1), (5, 1)]);
        // The same piece under modes 2 and 1 does not join: the store mode 2
        // makes must stay where it was among the reads mode 1 makes.
        assert_ne!(declared, looked);
        assert_eq!(declared.buffer, looked.buffer);
        // A copy seen again after a looked-at one is a group of its own (and
        // gets its binds back): the order of the dispatches is the runs'.
        let keys = [Some(declared.clone()), Some(looked.clone()), Some(declared.clone())];
        assert_eq!(consecutive(&keys), [(0, 1), (1, 1), (2, 1)]);
        // A run with no sides to bind is a group on its own that the caller
        // skips.
        assert_eq!(consecutive(&[None, None, Some(declared)]), [(0, 2), (2, 1)]);
    }

    /// Groups are the stretches of consecutive equal keys: in order, covering
    /// every entry once, and only equal keys join.
    #[test]
    fn groups_are_consecutive_stretches_of_one_key() {
        assert!(consecutive::<u32>(&[]).is_empty());
        assert_eq!(consecutive(&[7]), [(0, 1)]);
        assert_eq!(consecutive(&[7, 7, 7]), [(0, 3)]);
        assert_eq!(consecutive(&[1, 2, 2, 3, 2, 2]), [(0, 1), (1, 2), (3, 1), (4, 2)]);
        // A copy seen again after another does not join its first group: the
        // order of the runs stands.
        let keys = [(1u64, 0u32), (1, 0), (2, 0), (1, 0)];
        assert_eq!(consecutive(&keys), [(0, 2), (2, 1), (3, 1)]);
        // Every entry is in exactly one group.
        let keys: Vec<usize> = (0..100).map(|i| i / 7).collect();
        let groups = consecutive(&keys);
        let mut seen = 0;
        for &(first, count) in &groups {
            assert_eq!(first, seen);
            assert!(keys[first..first + count].windows(2).all(|w| w[0] == w[1]));
            seen += count;
        }
        assert_eq!(seen, keys.len());
    }

    /// The jobs name every piece of the runs once, in the runs' order, and
    /// the dword of `differs` each piece's flag goes to.
    #[test]
    fn jobs_cover_every_piece_in_the_order_of_the_runs() {
        let mut table = vec![[u32::MAX; 2]; 8];
        // SAFETY: the table holds the jobs written (three pieces).
        let written = unsafe {
            write_jobs(table.as_mut_ptr() as usize, 2, [(3u32, 2u32, 10u32), (9, 1, 12)].into_iter())
        };
        assert_eq!(written, 3);
        assert_eq!(table[0], [u32::MAX; 2], "the table keeps what stands before the jobs");
        assert_eq!(table[1], [u32::MAX; 2]);
        assert_eq!(table[2..5], [[3, 40], [4, 44], [9, 48]]);
        assert_eq!(table[5], [u32::MAX; 2]);
        // The hash passes write no flag: their dwords are harmless there.
        let mut table = vec![[u32::MAX; 2]; 2];
        // SAFETY: the table holds the job written (one piece).
        let written = unsafe { write_jobs(table.as_mut_ptr() as usize, 0, [(0u32, 1u32, 0u32)].into_iter()) };
        assert_eq!((written, table[0]), (1, [0, 0]));
    }
}
