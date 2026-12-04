//! What goes up to copies in the card's memory goes up as it was when its
//! submission was prepared (`VICTORY_SEND_OWN`, on by default; `0`: as
//! before).
//!
//! The sends were copies out of the copies' CPU sides, which the card makes
//! when it comes to the submission. By then later submissions are prepared
//! (two frames of them with `VICTORY_RELAY`), and their refreshes have
//! written the same CPU sides: the earlier submission's shaders then read a
//! later one's bytes. For what the title's CPU writes that is as on the
//! console (it does not write what the card still reads). But the title's
//! own buffer copies are commands in its lists, and those are done by us
//! when a submission is prepared: "a value to a buffer, a draw that reads
//! it" in one submission and the same with another value in the next is
//! ordinary, and both draws read the second value.
//!
//! So each submission's bytes are taken out of the CPU sides into memory of
//! the submission's own when they are taken from the dirty lists, and the
//! card copies them from there. Runs of a few words, which a refresh that
//! sends only what changed makes many of, go as pairs of offset and value,
//! stored by one dispatch per copy; the others as a copy each.
//!
//! The copies of those runs are long (tens of megabytes a frame) and go to
//! memory the card reads once: from 4 KiB up they are made by AVX2 streaming
//! stores, which do not pass the CPU's caches and write 128 bytes a step, on
//! the kept threads a piece of work each ([`copy_runs`]; `VICTORY_STREAM_COPY=0`:
//! as before, plain byte copies).
//!
//! The taking is timed in four parts ([`PHASES`]: the copies and their runs
//! built, the pairs of words made, the runs copied, the memory taken), which
//! the frame line shows beside its total. Two switches are off by default, and
//! byte for byte as before: `VICTORY_SEND_FAST=1` makes a taking the work of
//! the thread that takes it unless there is much of it (the kept threads are
//! woken twice a taking, for some hundreds of `KiB` of work) and asks for
//! memory of the size it needs; `VICTORY_SEND_WB=1` puts the bytes in system
//! memory the CPU writes through its caches instead of the upload heap, whose
//! write-combined mapping the CPU fills at a few hundred MB/s ([`write_back`]).

use super::*;
use crate::shadow::Shadow;

pub(super) fn own() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SEND_OWN").is_none_or(|v| v != "0"))
}

/// Whether a taking keeps to one thread unless there is much of it and asks
/// for memory of the size it needs (`VICTORY_SEND_FAST=1`; off by default:
/// exactly as before, byte for byte).
///
/// What a steady frame takes up is a few hundred runs of about a megabyte a
/// submission, in some sixteen submissions a frame: 12.1 MB a frame in 562
/// runs took 24.52 ms out of the CPU sides, 490 MB/s, ten times what moving
/// the bytes costs. The phases ([`PHASES`]) say which part it is; what this
/// leaves out are the two wakenings of the kept threads a taking (the pairs
/// and the copies), each of which waits for the helpers to come out of their
/// sleep for a piece of work of some tens of microseconds, and the rounding
/// of the memory asked for up to 8 MiB, which makes every submission a buffer
/// of its own size that none of the others fits.
pub(super) fn fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SEND_FAST").is_some_and(|v| v == "1"))
}

/// With [`fast`]: a taking's pairs up to this many words are made on the
/// thread that takes them (a few thousand a taking: the wakening of the
/// helpers costs more than the words).
const INLINE_WORDS: usize = 1 << 18;

/// With [`fast`]: a taking's copies up to this many bytes are made on the
/// thread that takes it (the pieces of work it is cut in are
/// [`COPY_TASK_BYTES`] each, and a wakening is worth some tens of `KiB` of
/// them).
const INLINE_COPY_BYTES: u64 = 1 << 20;

/// Runs up to this many bytes go as pairs.
const SHORT: usize = 256;

/// Whether a run of `len` bytes at offset `at` of a copy goes as pairs.
fn short(at: usize, len: usize) -> bool {
    len <= SHORT && at.is_multiple_of(4) && len.is_multiple_of(4)
}

/// Whether a run of `len` bytes at offset `at` of a copy in the card's memory
/// is no copy command of its own, but pairs of one dispatch.
pub(crate) fn goes_as_words(at: usize, len: usize) -> bool {
    own() && short(at, len)
}

/// Whether the title's bytes that go in under flights' writes
/// (`Shadow::merge_under_writes`) go in by whole words
/// (`VICTORY_UNDER_WORDS=0`: by the bytes that changed, as before).
///
/// By bytes nearly every run (a float's three low bytes) was a copy command
/// of its own, and a submission with more than 4,096 of them stood until the
/// flights had landed: 4 to 14 ms of a steady frame (session play-1125-0203:
/// "more changed runs than a submission sends up"), for some 20 KB. Whole
/// words are pairs of one dispatch, and are not counted.
///
/// A word is taken to be the title's or the shaders', not shared: where the
/// title changed a byte of a word of which a flight's shader writes another
/// byte, that byte is as it was before the flight. The landing rests on the
/// same ([`crate::shadow::exact_back`]).
pub(crate) fn words_under() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| own() && std::env::var_os("VICTORY_UNDER_WORDS").is_none_or(|v| v != "0"))
}

const SCATTER: &str = r#"
#define RS "RootConstants(num32BitConstants=2, b0), SRV(t0), UAV(u0)"
cbuffer Part : register(b0) { uint at; uint count; };
ByteAddressBuffer pairs : register(t0);
RWByteAddressBuffer card : register(u0);
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= count) return;
    uint2 p = pairs.Load2(at + id.x * 8u);
    card.Store(p.x, p.y);
}
"#;

struct Pass {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

fn pass(host: &Host) -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| {
        let code = compile(SCATTER, windows::core::s!("main"), windows::core::s!("cs_5_1")).ok()?;
        // SAFETY: the code lives through the calls; the root signature is
        // inside it.
        unsafe {
            let root: ID3D12RootSignature = host.device.CreateRootSignature(0, &code).ok()?;
            let pso: ID3D12PipelineState = host
                .device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: code.as_ptr().cast(),
                        BytecodeLength: code.len(),
                    },
                    ..Default::default()
                })
                .ok()?;
            name(&pso, || "victory: changed words sent to the card".into());
            Some(Pass { root, pso })
        }
    })
    .as_ref()
}

/// Memory a submission's sends come from, mapped.
pub(super) struct Memory {
    buffer: ID3D12Resource,
    data: usize,
    size: u64,
}

// SAFETY: a D3D12 object (free-threaded) and its mapping, with one owner.
unsafe impl Send for Memory {}

/// What submissions that have run gave back.
static SPARE: Mutex<Vec<Memory>> = Mutex::new(Vec::new());

/// At most this much is kept: 768 MiB, or 256 MiB of the card's memory with
/// [`on_card`]. `VICTORY_SEND_SPARE_MB` sets it instead (`0`: none kept, all
/// is freed when its submission has run).
fn kept() -> u64 {
    static ASKED: OnceLock<Option<u64>> = OnceLock::new();
    let asked = *ASKED.get_or_init(|| {
        std::env::var("VICTORY_SEND_SPARE_MB")
            .ok()
            .and_then(|v| v.trim().parse().ok())
    });
    kept_for(asked, on_card())
}

/// [`kept`] for a limit asked in MiB and [`on_card`].
fn kept_for(asked_mb: Option<u64>, card: bool) -> u64 {
    match asked_mb {
        Some(mb) => mb.saturating_mul(1 << 20),
        None if card => 256 << 20,
        None => 768 << 20,
    }
}

/// Whether the memory lies in the card's memory, written by the CPU through
/// the bus (`VICTORY_SEND_BAR=1`): the copies on the card's drawing queue, which
/// nothing overlaps, then cross no bus. In a captured frame they took 5.4 ms of
/// the card's 30 (342 copies), and take 0.4 this way; but filling it takes the
/// submitting thread 8-9 ms a frame instead of 3 (73-93 MB, run card-3 against
/// card-1), so it is a loss while the card waits for that thread: off by
/// default.
fn on_card() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SEND_BAR").is_some_and(|v| v == "1"))
}

/// The bytes asked for, rounded up, of a memory: as before to the next power
/// of two from 8 MiB up to 256 MiB and by steps of 256 MiB past it, or with
/// [`fast`] to the next MiB from one (a taking of 0.7 MB then asks for one
/// that 15 of its kind fit beside, not for eight).
///
/// Doubles stop at 256 MiB: a need just over 1 GiB asked for 2 GiB, which a
/// 16 GB PC refused (foxhound `c06ef76`).
fn memory_size(size: u64) -> u64 {
    if fast() {
        size.max(1 << 20).next_multiple_of(1 << 20)
    } else {
        let base = size.max(8 << 20);
        if base <= 256 << 20 {
            base.next_power_of_two()
        } else {
            base.next_multiple_of(256 << 20)
        }
    }
}

/// Whether the memory of the sends is in system memory the CPU writes through
/// its caches (`host.shared_buffer`) and not the upload heap
/// (`VICTORY_SEND_WB=1`; off by default: as before).
///
/// The upload heap's mapping is write-combined: every byte the CPU puts there
/// is a store into a write-combining buffer, out to memory at the rate of the
/// buffers, 0.5 to 3 GB/s, and not through the cache at the 8-30 GB/s of a
/// copy into memory it may keep. The card reads the memory once, over the bus,
/// and reads a write-back buffer in system memory the same as it reads the
/// upload heap (the copies' CPU sides are such buffers already,
/// `host.shared_buffer`, and the card copies from them). Bytes the card reads
/// once still go by streaming stores ([`copy_runs`]): those want the memory,
/// not the cache.
fn write_back() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SEND_WB").is_some_and(|v| v == "1"))
}

fn memory(host: &Host, size: u64) -> Option<Memory> {
    MEMORY_STATS[0].fetch_add(1, Ordering::Relaxed);
    {
        let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
        let fit = spare.iter().enumerate().filter(|(_, m)| m.size >= size).min_by_key(|(_, m)| m.size).map(|(i, _)| i);
        if let Some(i) = fit {
            MEMORY_STATS[1].fetch_add(1, Ordering::Relaxed);
            return Some(spare.swap_remove(i));
        }
    }
    // By doubles, so that the next of about this size finds it: what
    // submissions send differs from frame to frame.
    let size = memory_size(size);
    let made = if write_back() {
        // (System memory the CPU writes through its caches: the card reads it
        // over the bus as it reads the upload heap.)
        host.shared_buffer(size)
    } else {
        let mapped = if on_card() { host.mapped_card_buffer(size, false) } else { None };
        match mapped {
            Some(made) => Some(made),
            None => Some(host.upload_buffer(size)?),
        }
    };
    let (buffer, data) = made?;
    MEMORY_STATS[2].fetch_add(1, Ordering::Relaxed);
    MEMORY_STATS[3].fetch_add(size, Ordering::Relaxed);
    name(&buffer, || "bytes a submission sends up".into());
    Some(Memory {
        buffer,
        data: data as usize,
        size,
    })
}

/// The submission has run.
pub(super) fn give_back(memory: Memory) {
    let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
    spare.push(memory);
    spare.sort_by_key(|m| std::cmp::Reverse(m.size));
    while spare.iter().map(|m| m.size).sum::<u64>() > kept() {
        spare.remove(0);
    }
}

/// Since the last frame-rate line: bytes copied, runs copied, words stored,
/// microseconds of taking them out of the CPU sides.
pub(super) static STATS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// Which part of a taking a number of [`PHASES`] is.
pub(super) const PHASE_BUILD: usize = 0;
pub(super) const PHASE_PAIRS: usize = 1;
pub(super) const PHASE_COPY: usize = 2;
pub(super) const PHASE_MEMORY: usize = 3;

/// Since the last frame-rate line, the microseconds the parts of a taking
/// took: the copies and their runs (and where they go) built, the pairs of
/// words made, the runs copied, the memory taken (`PHASE_BUILD` and the
/// rest; they are inside `STATS[3]`'s total).
pub(super) static PHASES: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// Since the last line about the copies: takings that asked for memory, of
/// them ones a kept buffer fitted and ones that made a new buffer, and the
/// bytes of the new ones.
static MEMORY_STATS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// Since the last line about the copies: takings whose pairs, and takings
/// whose runs, went to the kept threads (the wakening of them a taking, which
/// a taking of some hundreds of `KiB` pays more for than for the work).
static WAKE_STATS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// One copy's sends: ranges copied (offset in the copy, in the memory,
/// bytes), and its pairs (where in the memory, how many).
struct Copy {
    runs: Vec<(usize, u64, usize)>,
    pairs: (u64, u32),
}

/// Where a submission's bytes are taken to.
pub(super) struct Own {
    memory: Memory,
    copies: Vec<Copy>,
}

/// Runs whose pairs are one piece of work.
const RUNS_AT_A_TIME: usize = 4096;

/// Whether the long copies of a submission's runs go by AVX2 streaming stores
/// (`VICTORY_STREAM_COPY=0`: as before, [`crate::shadow::copy_all`] byte for
/// byte).
///
/// Streams do not pass the CPU's caches: the bytes go out as they come, which
/// is what the memory they go to wants (upload memory is write-combined, and
/// the card reads it once). The foxhound port (PR #36) measured the frame's
/// median at 33.5 ms against 36.8, and 87 frames over 50 ms against 102 in
/// 80 s.
pub(super) fn stream_copy() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_STREAM_COPY").is_none_or(|v| v != "0"))
}

/// The least a run is to be copied by streams to be worth it. A frame sends
/// 73-93 MB up in runs of a few KiB and more, and a stream store is a win from
/// about a page on.
const STREAM_COPY_MIN_BYTES: usize = 4096;

/// [`STREAM_COPY_MIN_BYTES`], or what `VICTORY_STREAM_MIN` bytes asks.
fn stream_min() -> usize {
    static MIN: OnceLock<usize> = OnceLock::new();
    *MIN.get_or_init(|| {
        std::env::var("VICTORY_STREAM_MIN")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(STREAM_COPY_MIN_BYTES)
    })
}

/// About how many bytes of copies are one piece of work on the kept threads.
const COPY_TASK_BYTES: usize = 128 << 10;

/// A submission's copies of this many bytes and more are spread over the kept
/// threads even when no pairs are stored.
const PARALLEL_COPY_MIN_BYTES: u64 = 256 << 10;

/// Since the last line about them: bytes by streams, bytes by plain copies,
/// runs refused for their length, runs whose head went by plain bytes to reach
/// 32, runs streamed.
static COPY_STATS: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

/// Takes between the lines about the copies (`VICTORY_STREAM_LOG_EVERY`,
/// 300; `0`: never).
fn log_every() -> u64 {
    static EVERY: OnceLock<u64> = OnceLock::new();
    *EVERY.get_or_init(|| {
        std::env::var("VICTORY_STREAM_LOG_EVERY")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(300)
    })
}

/// Submissions taken up since the last line about the copies.
static TAKES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Whether this CPU has AVX2, asked once.
#[cfg(target_arch = "x86_64")]
fn avx2() -> bool {
    static HAS: OnceLock<bool> = OnceLock::new();
    *HAS.get_or_init(|| std::arch::is_x86_feature_detected!("avx2"))
}

/// [`avx2`] where there is no such instruction.
#[cfg(not(target_arch = "x86_64"))]
fn avx2() -> bool {
    false
}

/// Copies `len` bytes from `src` to `dst` by streaming (non-temporal) stores.
///
/// The head is plain bytes up to 32, the body 128 bytes a step (four 32-byte
/// stores, a whole line of the memory they go to), then 32, then the tail is
/// plain bytes again: `dst` is 32-byte aligned wherever a stream store writes,
/// which is what `_mm256_stream_si256` requires, and `src` need not be (the
/// loads are unaligned).
///
/// # Safety
/// `src` is valid for reading `len` bytes, `dst` is valid for writing `len`
/// bytes, and the two do not overlap. AVX2 is present (the caller asks
/// [`avx2`]). The caller calls [`stream_fence`] on this thread before the
/// bytes are read.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn stream_copy_avx2(src: *const u8, dst: *mut u8, len: usize) {
    use std::arch::x86_64::*;
    let mut off = 0usize;
    let mis = (dst as usize) & 31;
    if mis != 0 {
        let head = (32 - mis).min(len);
        // SAFETY: the caller's ranges; the head is inside `len`.
        unsafe { std::ptr::copy_nonoverlapping(src, dst, head) };
        off = head;
    }
    while off + 128 <= len {
        // SAFETY: `off + 128 <= len`, `src.add(off)` has 128 bytes to read,
        // and `dst.add(off)` is 32-byte aligned.
        unsafe {
            let v0 = _mm256_loadu_si256(src.add(off).cast());
            let v1 = _mm256_loadu_si256(src.add(off + 32).cast());
            let v2 = _mm256_loadu_si256(src.add(off + 64).cast());
            let v3 = _mm256_loadu_si256(src.add(off + 96).cast());
            _mm256_stream_si256(dst.add(off).cast(), v0);
            _mm256_stream_si256(dst.add(off + 32).cast(), v1);
            _mm256_stream_si256(dst.add(off + 64).cast(), v2);
            _mm256_stream_si256(dst.add(off + 96).cast(), v3);
        }
        off += 128;
    }
    while off + 32 <= len {
        // SAFETY: `off + 32 <= len` and `dst.add(off)` is 32-byte aligned.
        unsafe {
            let v = _mm256_loadu_si256(src.add(off).cast());
            _mm256_stream_si256(dst.add(off).cast(), v);
        }
        off += 32;
    }
    if off < len {
        // SAFETY: the tail is inside `len`.
        unsafe { std::ptr::copy_nonoverlapping(src.add(off), dst.add(off), len - off) };
    }
}

/// Orders this thread's streaming stores before the card reads the memory,
/// as the driver may.
fn stream_fence() {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: a fence of this thread's stores; it touches no memory.
    unsafe {
        std::arch::x86_64::_mm_sfence();
    }
}

/// Copies one run of `len` bytes from the CPU side `src` to `dst` in the
/// memory of the sends, by streams when it is long and there is AVX2.
///
/// Returns whether streams were used, in which case the caller calls
/// [`stream_fence`] on this thread.
///
/// # Safety
/// `src` is valid for reading `len` bytes, `dst` for writing `len` bytes, and
/// the two do not overlap (one is a copy's CPU side, which this thread alone
/// writes in these ranges, the other the memory of the sends).
#[cfg(target_arch = "x86_64")]
unsafe fn copy_run(src: *const u8, dst: *mut u8, len: usize) -> bool {
    let min = stream_min().max(32);
    if len >= min && avx2() {
        if (dst as usize) & 31 != 0 {
            COPY_STATS[3].fetch_add(1, Ordering::Relaxed);
        }
        // SAFETY: AVX2 is present, and the caller's ranges are valid and do
        // not overlap.
        unsafe { stream_copy_avx2(src, dst, len) };
        COPY_STATS[0].fetch_add(len as u64, Ordering::Relaxed);
        COPY_STATS[4].fetch_add(1, Ordering::Relaxed);
        return true;
    }
    if len < min {
        COPY_STATS[2].fetch_add(1, Ordering::Relaxed);
    }
    // SAFETY: the caller's ranges, which do not overlap.
    unsafe { std::ptr::copy_nonoverlapping(src, dst, len) };
    COPY_STATS[1].fetch_add(len as u64, Ordering::Relaxed);
    false
}

/// [`copy_run`] where there are no streams.
///
/// # Safety
/// As [`copy_run`].
#[cfg(not(target_arch = "x86_64"))]
unsafe fn copy_run(src: *const u8, dst: *mut u8, len: usize) -> bool {
    // SAFETY: the caller's ranges, which do not overlap.
    unsafe { std::ptr::copy_nonoverlapping(src, dst, len) };
    COPY_STATS[1].fetch_add(len as u64, Ordering::Relaxed);
    false
}

/// The pairs of the whole words of a copy's range `[a, b)` (its CPU side at
/// `from`), written from `to` on: where the next pair goes.
///
/// A pair is the word's offset in the copy and the word. With `four`, four
/// words (16 bytes read once) go as four pairs (32 bytes written once): what
/// a taking of some thousands of words spends half its loads and stores on,
/// as against one of each a word.
///
/// # Safety
/// `from` is valid for reading `b` bytes, `to` for writing `(b - a) / 4`
/// pairs, and the two do not overlap.
unsafe fn pairs_words(from: usize, a: usize, b: usize, to: *mut u8, four: bool) -> *mut u8 {
    let mut at = to;
    let mut off = a;
    if four {
        while off + 16 <= b {
            // SAFETY: inside the range, which has 16 bytes from `off` on.
            let raw = unsafe { ((from + off) as *const u8).cast::<[u8; 16]>().read_unaligned() };
            let word = |i: usize| u32::from_le_bytes([raw[4 * i], raw[4 * i + 1], raw[4 * i + 2], raw[4 * i + 3]]);
            let mut out = [0u8; 32];
            for i in 0..4 {
                out[i * 8..i * 8 + 4].copy_from_slice(&((off + i * 4) as u32).to_le_bytes());
                out[i * 8 + 4..i * 8 + 8].copy_from_slice(&word(i).to_le_bytes());
            }
            // SAFETY: room for four pairs there.
            unsafe { at.cast::<[u8; 32]>().write_unaligned(out) };
            // SAFETY: four pairs further on, inside the room.
            unsafe { at = at.add(32) };
            off += 16;
        }
    }
    while off + 4 <= b {
        // SAFETY: inside the range, which has four bytes from `off` on.
        let word = unsafe { ((from + off) as *const u32).read_unaligned() };
        let mut pair = [0u8; 8];
        pair[..4].copy_from_slice(&(off as u32).to_le_bytes());
        pair[4..].copy_from_slice(&word.to_le_bytes());
        // SAFETY: room for one pair there.
        unsafe { at.cast::<[u8; 8]>().write_unaligned(pair) };
        // SAFETY: one pair further on, inside the room.
        unsafe { at = at.add(8) };
        off += 4;
    }
    at
}

/// The copy runs `moves` (from, to, bytes) cut into pieces of about
/// [`COPY_TASK_BYTES`] and those packed into tasks `(first, end)` of about as
/// much, so the kept threads fill the memory side by side without claiming
/// one run at a time.
fn pack_copy_tasks(moves: &[(usize, usize, usize)]) -> (Vec<(usize, usize, usize)>, Vec<(usize, usize)>) {
    let mut pieces = Vec::with_capacity(moves.len());
    let mut tasks = Vec::new();
    let mut task_start = 0usize;
    let mut task_bytes = 0usize;
    for &(mut from, mut to, mut len) in moves {
        while len > COPY_TASK_BYTES {
            if task_bytes > 0 {
                tasks.push((task_start, pieces.len()));
                task_start = pieces.len();
                task_bytes = 0;
            }
            pieces.push((from, to, COPY_TASK_BYTES));
            tasks.push((task_start, pieces.len()));
            task_start = pieces.len();
            from += COPY_TASK_BYTES;
            to += COPY_TASK_BYTES;
            len -= COPY_TASK_BYTES;
        }
        if len > 0 {
            if task_bytes > 0 && task_bytes + len > COPY_TASK_BYTES {
                tasks.push((task_start, pieces.len()));
                task_start = pieces.len();
                task_bytes = 0;
            }
            pieces.push((from, to, len));
            task_bytes += len;
        }
    }
    if task_start < pieces.len() {
        tasks.push((task_start, pieces.len()));
    }
    (pieces, tasks)
}

/// Copies a submission's runs `moves` (from, to, bytes) into the memory of the
/// sends: by [`copy_run`], over the kept threads when there is much of it, and
/// as before with `VICTORY_STREAM_COPY=0`.
///
/// With [`fast`], a taking of up to [`INLINE_COPY_BYTES`] goes on this thread:
/// the kept threads sleep between takings, and a taking of a submission is
/// some hundreds of `KiB`, less than the wakening of them is worth.
fn copy_runs(moves: Vec<(usize, usize, usize)>) {
    if !stream_copy() {
        crate::shadow::copy_all(moves);
        return;
    }
    let total: u64 = moves.iter().map(|m| m.2 as u64).sum();
    let one = |group: &[(usize, usize, usize)]| {
        let mut streamed = false;
        for &(from, to, len) in group {
            // SAFETY: inside a copy's CPU side and the memory of the sends,
            // which do not overlap.
            streamed |= unsafe { copy_run(from as *const u8, to as *mut u8, len) };
        }
        if streamed {
            stream_fence();
        }
    };
    let least = if fast() { PARALLEL_COPY_MIN_BYTES.max(INLINE_COPY_BYTES) } else { PARALLEL_COPY_MIN_BYTES };
    if total < least {
        one(&moves);
        return;
    }
    let (pieces, tasks) = pack_copy_tasks(&moves);
    let task = |i: usize| {
        let (lo, hi) = tasks[i];
        one(&pieces[lo..hi]);
    };
    if tasks.len() > 1 {
        WAKE_STATS[1].fetch_add(1, Ordering::Relaxed);
        crate::land::each_under(tasks.len(), &task);
    } else {
        task(0);
    }
}

/// Once every [`log_every`] takes: the bytes that went by streams and by plain
/// copies, and what the streams refused.
fn log_copies() {
    if !stream_copy() {
        return;
    }
    let every = log_every();
    if every == 0 {
        return;
    }
    let takes = TAKES.fetch_add(1, Ordering::Relaxed) + 1;
    if !takes.is_multiple_of(every) {
        return;
    }
    let c: Vec<u64> = COPY_STATS.iter().map(|s| s.swap(0, Ordering::Relaxed)).collect();
    let m: Vec<u64> = MEMORY_STATS.iter().map(|s| s.swap(0, Ordering::Relaxed)).collect();
    let w: Vec<u64> = WAKE_STATS.iter().map(|s| s.swap(0, Ordering::Relaxed)).collect();
    tracing::info!(
        "the copies of submissions' own (VICTORY_STREAM_COPY) over {} takes: {:.1} MB by AVX2 streams in {} runs, \
         {:.1} MB by plain copies; streams refused {} runs shorter than {} bytes, {} runs were led to 32 bytes by plain bytes; \
         the memory of a taking: {} kept, {} made of {:.1} MB; the kept threads woken for the pairs {} times and for the \
         copies {} (VICTORY_SEND_FAST={}, VICTORY_SEND_WB={})",
        takes,
        c[0] as f64 / (1 << 20) as f64,
        c[4],
        c[1] as f64 / (1 << 20) as f64,
        c[2],
        stream_min().max(32),
        c[3],
        m[1],
        m[2],
        m[3] as f64 / (1 << 20) as f64,
        w[0],
        w[1],
        u8::from(fast()),
        u8::from(write_back()),
    );
}

/// Takes what `dirty` sends up out of the CPU sides.
pub(super) fn take(host: &Host, dirty: &[(std::sync::Arc<Shadow>, Vec<(usize, usize)>)]) -> Option<Own> {
    let began = std::time::Instant::now();
    pass(host)?;
    let mut phase = std::time::Instant::now();
    // Runs of whole words of the copy: only those are pairs. (A byte beside
    // them in a word may be the card's.)
    let pair = |&(a, b): &(usize, usize)| short(a, b - a);
    let mut at = 0u64;
    let mut copies = Vec::with_capacity(dirty.len());
    for (_, ranges) in dirty {
        // (The ranges once: which are runs, which are words.)
        let mut runs = Vec::with_capacity(ranges.len().min(4096));
        let mut words = 0usize;
        for &(a, b) in ranges {
            if short(a, b - a) {
                words += (b - a) / 4;
            } else {
                runs.push((a, at, b - a));
                // To 32: a stream store writes 32 bytes at a time and the
                // memory is mapped 32-byte aligned and more, so every run that
                // starts here starts aligned.
                at += ((b - a) as u64).next_multiple_of(32);
            }
        }
        copies.push(Copy { runs, pairs: (at, words as u32) });
        at += (words as u64 * 8).next_multiple_of(16);
    }
    let mut build = phase.elapsed();
    if at == 0 {
        return None;
    }
    phase = std::time::Instant::now();
    let memory = memory(host, at)?;
    let took = phase.elapsed();
    phase = std::time::Instant::now();
    let mut moves: Vec<(usize, usize, usize)> = Vec::with_capacity(copies.iter().map(|c| c.runs.len()).sum());
    let mut work: Vec<(usize, &[(usize, usize)], usize)> = Vec::new();
    for ((shadow, ranges), copy) in dirty.iter().zip(&copies) {
        let from = shadow.card_data() as usize;
        moves.extend(copy.runs.iter().map(|&(a, to, n)| (from + a, memory.data + to as usize, n)));
        // (80,000 runs of some words a frame: in pieces of work.)
        let mut to = memory.data + copy.pairs.0 as usize;
        for ranges in ranges.chunks(RUNS_AT_A_TIME) {
            let words: usize = ranges.iter().filter(|r| pair(r)).map(|r| (r.1 - r.0) / 4).sum();
            if words > 0 {
                work.push((from, ranges, to));
                to += words * 8;
            }
        }
    }
    build += phase.elapsed();
    phase = std::time::Instant::now();
    let one = |i: usize| {
        let (from, ranges, to) = work[i];
        let mut to = to as *mut u8;
        for &(a, b) in ranges.iter().filter(|r| pair(r)) {
            // SAFETY: inside the copy's mapping (its CPU side, which the
            // thread that asked, and waits, alone writes in these ranges)
            // and inside the memory, which has room for every pair, a piece
            // of work's behind the last one's.
            to = unsafe { pairs_words(from, a, b, to, fast()) };
        }
    };
    let words: usize = copies.iter().map(|c| c.pairs.1 as usize).sum();
    if fast() && words <= INLINE_WORDS {
        (0..work.len()).for_each(one);
    } else {
        if work.len() > 1 {
            WAKE_STATS[0].fetch_add(1, Ordering::Relaxed);
        }
        crate::land::each_under(work.len(), &one);
    }
    let paired = phase.elapsed();
    STATS[0].fetch_add(moves.iter().map(|m| m.2 as u64).sum(), Ordering::Relaxed);
    STATS[1].fetch_add(moves.len() as u64, Ordering::Relaxed);
    STATS[2].fetch_add(copies.iter().map(|c| u64::from(c.pairs.1)).sum(), Ordering::Relaxed);
    phase = std::time::Instant::now();
    copy_runs(moves);
    let copied = phase.elapsed();
    log_copies();
    for (which, spent) in [(PHASE_BUILD, build), (PHASE_PAIRS, paired), (PHASE_COPY, copied), (PHASE_MEMORY, took)] {
        PHASES[which].fetch_add(spent.as_micros() as u64, Ordering::Relaxed);
    }
    STATS[3].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
    Some(Own { memory, copies })
}

impl Own {
    /// Records the sends into `list`; the copies that `looked` says are in
    /// `COPY_DEST`, the others in the common state. Those with a "before" are
    /// left readable by compute shaders.
    ///
    /// # Safety
    /// An open list of ours, whose compute state is set anew behind this.
    pub(super) unsafe fn record(
        &self,
        host: &Host,
        list: &ID3D12GraphicsCommandList,
        dirty: &[(std::sync::Arc<Shadow>, Vec<(usize, usize)>)],
        looked: impl Fn(&Shadow) -> bool,
    ) {
        let read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        let write = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let dest = D3D12_RESOURCE_STATE_COPY_DEST;
        let (mut first, mut last) = (Vec::new(), Vec::new());
        for ((shadow, _), copy) in dirty.iter().zip(&self.copies) {
            for &(a, from, n) in &copy.runs {
                // SAFETY: the caller's; live buffers, ranges inside them.
                unsafe { list.CopyBufferRegion(&shadow.buffer, a as u64, &self.memory.buffer, from, n as u64) };
            }
            let mut state = (looked(shadow) || !copy.runs.is_empty()).then_some(dest);
            if copy.pairs.1 > 0 {
                if let Some(was) = state {
                    first.push(transition(&shadow.buffer, was, write));
                }
                state = Some(write);
            }
            let hashed = shadow.card_sides().is_some_and(|(_, before, _)| before.is_some());
            if let Some(was) = state
                && hashed
                && (!copy.runs.is_empty() || copy.pairs.1 > 0)
            {
                last.push(transition(&shadow.buffer, was, read));
            }
        }
        // SAFETY: the caller's; live objects.
        unsafe {
            if !first.is_empty() {
                list.ResourceBarrier(&first);
            }
            if let Some(pass) = pass(host)
                && self.copies.iter().any(|c| c.pairs.1 > 0)
            {
                list.SetComputeRootSignature(&pass.root);
                list.SetPipelineState(&pass.pso);
                list.SetComputeRootShaderResourceView(1, self.memory.buffer.GetGPUVirtualAddress());
                for ((shadow, _), copy) in dirty.iter().zip(&self.copies).filter(|(_, c)| c.pairs.1 > 0) {
                    list.SetComputeRootUnorderedAccessView(2, shadow.buffer.GetGPUVirtualAddress());
                    const MOST: u32 = 64 * D3D12_CS_DISPATCH_MAX_THREAD_GROUPS_PER_DIMENSION;
                    let (at, words) = copy.pairs;
                    let mut done = 0;
                    while done < words {
                        let n = (words - done).min(MOST);
                        let constants = [at as u32 + done * 8, n];
                        list.SetComputeRoot32BitConstants(0, 2, constants.as_ptr().cast(), 0);
                        list.Dispatch(n.div_ceil(64), 1, 1);
                        done += n;
                    }
                }
            }
            if !last.is_empty() {
                list.ResourceBarrier(&last);
            }
        }
    }

    /// The memory, to be kept until the submission has run.
    pub(super) fn memory(self) -> Memory {
        self.memory
    }
}

#[cfg(test)]
mod tests {
    use super::{COPY_TASK_BYTES, kept_for, pack_copy_tasks};

    /// Unset, as before: 768 MiB, 256 MiB in the card's memory. An asked
    /// limit wins.
    #[test]
    fn kept_is_as_before_unless_asked() {
        assert_eq!(kept_for(None, false), 768 << 20);
        assert_eq!(kept_for(None, true), 256 << 20);
        for card in [false, true] {
            assert_eq!(kept_for(Some(64), card), 64 << 20);
            assert_eq!(kept_for(Some(0), card), 0);
        }
    }

    /// The copies are the same bytes whatever the destination's alignment and
    /// however the length falls out of 128, and no byte beside them is
    /// written.
    #[test]
    fn stream_copy_handles_unaligned_dst_and_tails() {
        if !super::avx2() {
            return;
        }
        let sizes = [4096usize, 4096 + 17, 8192 + 131];
        let max_len = *sizes.iter().max().expect("sizes");
        let src: Vec<u8> = (0..(max_len + 64)).map(|i| ((i * 131 + 17) & 0xff) as u8).collect();
        for dst_mis in [0usize, 1, 16, 31] {
            for &len in &sizes {
                let guard = 64usize;
                let mut dst = vec![0xA5u8; len + guard * 2 + 64];
                let base = dst.as_ptr() as usize;
                let aligned = (32 - (base & 31)) & 31;
                let start = aligned + guard + dst_mis;
                // SAFETY: `src` has `len` bytes to read, and `dst` from
                // `start` has `len` to write; they are different buffers.
                let streamed = unsafe { super::copy_run(src.as_ptr(), dst.as_mut_ptr().add(start), len) };
                assert!(streamed, "no stream for len={len} dst_mis={dst_mis}");
                super::stream_fence();
                assert_eq!(&dst[start..start + len], &src[..len], "len={len} dst_mis={dst_mis}");
                assert!(dst[..start].iter().all(|&b| b == 0xA5));
                assert!(dst[start + len..].iter().all(|&b| b == 0xA5));
            }
        }
    }

    /// Pieces cover every run once, in order, and no task is empty.
    #[test]
    fn pack_copy_tasks_splits_large_and_groups_small() {
        let moves = vec![
            (0x1000, 0x2000, 4096),
            (0x3000, 0x4000, 8192),
            (0x10_0000, 0x20_0000, COPY_TASK_BYTES * 2 + 5000),
            (0x90_0000, 0xa0_0000, 1024),
        ];
        let (pieces, tasks) = pack_copy_tasks(&moves);
        assert!(tasks.len() >= 3);
        let mut covered = 0usize;
        let mut reconstructed = Vec::new();
        for &(lo, hi) in &tasks {
            assert!(lo < hi);
            assert_eq!(lo, covered);
            covered = hi;
            reconstructed.extend_from_slice(&pieces[lo..hi]);
        }
        assert_eq!(covered, pieces.len());
        let expected: usize = moves.iter().map(|m| m.2).sum();
        assert_eq!(reconstructed.iter().map(|m| m.2).sum::<usize>(), expected);
        assert_eq!(reconstructed[2], (0x10_0000, 0x20_0000, COPY_TASK_BYTES));
        assert_eq!(reconstructed[3], (0x10_0000 + COPY_TASK_BYTES, 0x20_0000 + COPY_TASK_BYTES, COPY_TASK_BYTES));
        assert_eq!(reconstructed[4], (0x10_0000 + COPY_TASK_BYTES * 2, 0x20_0000 + COPY_TASK_BYTES * 2, 5000));
    }
}
