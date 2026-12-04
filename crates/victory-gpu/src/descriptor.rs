//! Descriptor heaps: zeroed memory, with handles that are plain addresses
//! (CPU and GPU alike, as on the console).
//!
//! Descriptor sizes: views 32 bytes and samplers 16, the size of RDNA 2's
//! image and sampler descriptors, so a title that copies descriptors itself
//! moves whole ones. Render target and depth views are ours alone; 128 bytes
//! leaves room for whatever stride a title assumes.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use crate::object::{self, DESCRIPTOR_HEAP, E_INVALIDARG, HRESULT, Iid, Object, Table, This, guid};
use crate::resource::{Memory, PAGEABLE_IIDS};

#[cfg(windows)]
pub(crate) mod host;

const HEAP_IIDS: [Iid; 4] = [
    guid(
        0x8efb471d,
        0x616c,
        0x4f49,
        [0x90, 0xf7, 0x12, 0x7b, 0xb7, 0x63, 0xfa, 0x51],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct HeapDesc {
    kind: u32,
    count: u32,
    flags: u32,
    nodes: u32,
}

/// Newer titles (the title) pass the description followed by
/// memory of their own for the descriptors: an address and its size in
/// bytes, or a null address to have the heap allocate (inferred from the
/// title's call sites; older titles pass the plain description).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct Placement {
    address: u64,
    size: u64,
}

#[repr(C)]
pub(crate) struct Heap {
    object: Object,
    desc: HeapDesc,
    /// The first descriptor: in `memory`, or in the title's own memory.
    pub(crate) start: u64,
    memory: Option<Memory>,
    /// Shader-visible view and sampler heaps get a host heap with the same
    /// descriptor order when a draw first uses them (decision 0007, step
    /// 3); slots written before wait in `pending`.
    #[cfg(windows)]
    host: std::sync::OnceLock<Option<host::HostHeap>>,
    #[cfg(windows)]
    pending: std::sync::Mutex<Vec<u32>>,
    /// Changed pages of a placed shader-visible heap. Some titles copy
    /// descriptor records into it as bytes, without a descriptor API call.
    #[cfg(windows)]
    written: Option<crate::watch::Tracked>,
}

pub(crate) fn heap<'a>(this: This) -> &'a Heap {
    // SAFETY: called from descriptor heap methods only.
    unsafe { &*this.cast::<Heap>() }
}

impl Heap {
    /// Whether this is a sampler heap.
    pub(crate) fn samplers(&self) -> bool {
        self.desc.kind == SAMPLERS
    }

    /// The host heap, made on first use from what the title wrote so far.
    /// Made late because a host view heap the size of the title's
    /// costs over 100 MB of commit, which its boot needs for its page pool.
    #[cfg(windows)]
    pub(crate) fn host(&self) -> Option<&host::HostHeap> {
        if let Some(h) = self.host.get() {
            return h.as_ref();
        }
        if self.desc.flags & SHADER_VISIBLE == 0 || !matches!(self.desc.kind, VIEWS_KIND | SAMPLERS)
        {
            return None;
        }
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        // A recorder can take the fast path as soon as the OnceLock is
        // initialized. Publish only after replaying the queued writes.
        self.host
            .get_or_init(|| {
                let step = u64::from(increment(self.desc.kind)?);
                let h = host::HostHeap::new(self.samplers(), self.desc.count)?;
                for i in pending.drain(..) {
                    h.mirror(i, self.start + u64::from(i) * step, false);
                }
                Some(h)
            })
            .as_ref()
    }

    /// The handle of descriptor `index` of this heap.
    #[cfg(windows)]
    pub(crate) fn handle(&self, index: u32) -> Option<u64> {
        let step = u64::from(increment(self.desc.kind)?);
        (index < self.desc.count).then(|| self.start + u64::from(index) * step)
    }

    /// The descriptor index of `handle` in this heap, if it lies in it.
    pub(crate) fn index(&self, handle: u64) -> Option<u32> {
        let step = u64::from(increment(self.desc.kind)?);
        let at = handle.checked_sub(self.start)?;
        let index = at / step;
        (index < u64::from(self.desc.count)).then_some(index as u32)
    }
}

const VIEWS_KIND: u32 = 0;
const SAMPLERS: u32 = 1;
const SHADER_VISIBLE: u32 = 1;

/// Shader-visible heaps by address range, for mirroring descriptor writes:
/// start, end, heap.
#[cfg(windows)]
///
/// Held shared while a heap found here is used (by every thread that writes
/// descriptors, and by [`sync_heaps`]), alone only where heaps come and go.
static SHADER_HEAPS: std::sync::RwLock<Vec<(u64, u64, usize)>> = std::sync::RwLock::new(Vec::new());

/// Makes the host descriptor for what the title wrote at `handle`, if it
/// is in a shader-visible heap. Keeps `SHADER_HEAPS` locked for the duration
/// so `Heap::drop` cannot free the heap concurrently.
#[cfg(windows)]
fn mirror(handle: u64) {
    let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
    let Some(&(_, _, at)) = heaps
        .iter()
        .find(|&&(start, end, _)| (start..end).contains(&handle))
    else {
        return;
    };
    // SAFETY: registered heaps stay alive until `Heap::drop`, which takes
    // the `SHADER_HEAPS` lock we hold here.
    let heap = unsafe { &*(at as *const Heap) };
    let Some(index) = heap.index(handle) else {
        return;
    };
    let mut pending = heap.pending.lock().unwrap_or_else(|e| e.into_inner());
    match heap.host.get() {
        None => pending.push(index),
        Some(host) => {
            drop(pending);
            if let Some(host) = host {
                host.mirror(index, handle, false);
            }
        }
    }
}

/// Whether [`sync_heaps`] is done (`VICTORY_HEAP_SYNC=0`: not).
#[cfg(windows)]
fn sync_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_HEAP_SYNC").is_none_or(|v| v != "0"))
}

/// Whether a submission's [`sync_heaps`] is done by a thread of its own
/// beside the rest of the preparing (`VICTORY_HEAP_SYNC_ASIDE=0`: in front of
/// it, as before).
///
/// It took 13 ms a frame of the submitting thread (session play-1125-0203:
/// 230 changed heap pages and 470,000 slots in 30 submissions). What it makes
/// are the host heap's descriptors, which the card reads: it has to be done
/// before the lists go to the queue, and nothing of the preparing looks at
/// them (what a draw reads through a table it made itself, when recorded).
#[cfg(windows)]
fn sync_aside() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| sync_on() && std::env::var_os("VICTORY_HEAP_SYNC_ASIDE").is_none_or(|v| v != "0"))
}

/// How long that thread waits for a submission before it makes a round of its
/// own (`VICTORY_HEAP_SYNC_EARLY=<ms>`, 4 if not given; `0`: none). The title
/// copies its records while it records, and the first submission of a frame
/// found all of them: 8 ms waited for (run cpu-2). A round made meanwhile
/// leaves it those written since.
#[cfg(windows)]
fn sync_early() -> Option<std::time::Duration> {
    static EVERY: std::sync::OnceLock<Option<std::time::Duration>> = std::sync::OnceLock::new();
    *EVERY.get_or_init(|| {
        let ms = std::env::var("VICTORY_HEAP_SYNC_EARLY").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(4u64);
        (ms > 0).then(|| std::time::Duration::from_millis(ms))
    })
}

/// The thread's work: rounds asked for, rounds done.
#[cfg(windows)]
static SYNC_ROUNDS: (std::sync::Mutex<(u64, u64)>, std::sync::Condvar) = (std::sync::Mutex::new((0, 0)), std::sync::Condvar::new());

/// Whether a submission's [`sync_heaps`] is begun before the lists are, one
/// round ahead (`VICTORY_HEAP_SYNC_FIRST=1`; off by default: at the
/// submission's ask, as before).
///
/// Ported from Belobug/VIctory-Belobug-AMD (on by default there, with the
/// round begun as the submission's lock is taken, before the wait for
/// flights, and begun again if that wait came: the round overlapped the
/// wait). The same work, begun earlier, from the side this file owns: the
/// round after a submission's begins at once instead of waiting for the next
/// submission to ask, so what it reads and mirrors is read while the lane
/// still prepares and the title still records, and the submission's own
/// round finds only what was written since. One such round per ask at most
/// (a round per ask would drain the pages the submission's round is for, and
/// that round would then be begun again after nothing).
///
/// Not the whole of the donor's move: the ask itself is made where
/// `Host::submit` makes it, after the wait for flights (`host.rs`); begun
/// there instead, the round would overlap that wait as well.
#[cfg(windows)]
fn heap_sync_first() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| sync_aside() && std::env::var_os("VICTORY_HEAP_SYNC_FIRST").is_some_and(|v| v != "0"))
}

/// Since the last frame line, with [`heap_sync_first`]: rounds begun ahead of
/// a submission (before it asked), and submissions that asked while a round
/// was already begun.
#[cfg(windows)]
static HEAP_SYNC_FIRST: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// [`sync_heaps`], begun; done when it is dropped (with [`sync_aside`]), or
/// when this returns.
#[cfg(windows)]
pub(crate) struct SyncedHeaps(Option<u64>);

#[cfg(windows)]
pub(crate) fn begin_sync_heaps() -> SyncedHeaps {
    if !sync_aside() {
        sync_heaps();
        return SyncedHeaps(None);
    }
    static STARTED: std::sync::Once = std::sync::Once::new();
    static THREAD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    STARTED.call_once(|| {
        let made = std::thread::Builder::new().name("victory-heap-sync".into()).spawn(|| {
            crate::cores::keep_on_fast_cores("victory-heap-sync");
            let rounds = || SYNC_ROUNDS.0.lock().unwrap_or_else(|e| e.into_inner());
            /// A round is over, however it ends.
            struct Over;
            impl Drop for Over {
                fn drop(&mut self) {
                    SYNC_ROUNDS.0.lock().unwrap_or_else(|e| e.into_inner()).1 += 1;
                    SYNC_ROUNDS.1.notify_all();
                }
            }
            // Between the rounds asked for, while submissions come.
            let mut last = std::time::Instant::now();
            // With [`heap_sync_first`]: whether a round has been begun ahead
            // since the last submission asked (one per ask at most).
            let mut ahead = false;
            loop {
                let mut r = rounds();
                let mut asked = r.0 != r.1;
                while !asked {
                    // One round ahead of the next submission: its records are
                    // read while the lane is still waiting for flights and
                    // the title records, so what the submission's own round
                    // finds is only what was written since.
                    if heap_sync_first() && !ahead && last.elapsed().as_millis() < 500 {
                        break;
                    }
                    let Some(every) = sync_early().filter(|_| last.elapsed().as_millis() < 500) else {
                        r = SYNC_ROUNDS.1.wait(r).unwrap_or_else(|e| e.into_inner());
                        asked = r.0 != r.1;
                        continue;
                    };
                    let (back, over) = SYNC_ROUNDS.1.wait_timeout(r, every).unwrap_or_else(|e| e.into_inner());
                    r = back;
                    asked = r.0 != r.1;
                    if over.timed_out() {
                        break;
                    }
                }
                drop(r);
                if !asked && heap_sync_first() {
                    ahead = true;
                    HEAP_SYNC_FIRST[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                let _over = asked.then(|| {
                    last = std::time::Instant::now();
                    ahead = false;
                    Over
                });
                let _round =
                    crate::timeline::span(if asked { "the heaps' records, for a submission" } else { "the heaps' records, early" });
                let _ = std::panic::catch_unwind(sync_heaps);
            }
        });
        THREAD.store(made.is_ok(), std::sync::atomic::Ordering::Release);
    });
    if !THREAD.load(std::sync::atomic::Ordering::Acquire) {
        sync_heaps();
        return SyncedHeaps(None);
    }
    let mut rounds = SYNC_ROUNDS.0.lock().unwrap_or_else(|e| e.into_inner());
    // A round begun ahead ([`heap_sync_first`]) is one the lane waits for
    // beside the rest of its preparing.
    if rounds.0 != rounds.1 && heap_sync_first() {
        HEAP_SYNC_FIRST[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    rounds.0 += 1;
    let mine = rounds.0;
    drop(rounds);
    SYNC_ROUNDS.1.notify_all();
    SyncedHeaps(Some(mine))
}

/// Renderer port #7 (`crate::port_journal`, from renderer patch #4): [`begin_sync_heaps`] for a
/// submission that needs round `mark` (one that began after what it waits
/// for was written, `crate::port_journal::round_after`): asked for if it has not
/// been. 0: as [`begin_sync_heaps`].
#[cfg(windows)]
pub(crate) fn begin_sync_heaps_after(mark: u64) -> SyncedHeaps {
    if mark == 0 || !sync_aside() {
        return begin_sync_heaps();
    }
    // (The thread is started by the first `begin_sync_heaps`.)
    let mut rounds = SYNC_ROUNDS.0.lock().unwrap_or_else(|e| e.into_inner());
    if rounds.1 == 0 && rounds.0 == 0 {
        drop(rounds);
        return begin_sync_heaps();
    }
    let asked = rounds.0 < mark;
    rounds.0 = rounds.0.max(mark);
    drop(rounds);
    if asked {
        SYNC_ROUNDS.1.notify_all();
    } else {
        crate::port_journal::STATS[crate::port_journal::EARLY_ROUNDS].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    SyncedHeaps(Some(mark))
}

/// Renderer port #7: the number of a round of the heaps' records that
/// begins after this call, asked for if none is waiting to begin (at the
/// title's submit: the round runs while the submission waits in the line).
/// 0 if the records are not synced by a thread of their own (or it has not
/// started yet).
#[cfg(windows)]
pub(crate) fn round_after_now() -> u64 {
    if !sync_aside() {
        return 0;
    }
    let mut rounds = SYNC_ROUNDS.0.lock().unwrap_or_else(|e| e.into_inner());
    if rounds.1 == 0 && rounds.0 == 0 {
        return 0;
    }
    let (round, ask) = crate::port_journal::round_after(rounds.0, rounds.1);
    if ask {
        rounds.0 = round;
        drop(rounds);
        SYNC_ROUNDS.1.notify_all();
        crate::port_journal::STATS[crate::port_journal::ROUNDS_ASKED].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    round
}

/// Renderer port #7: the number of the first round that begins after this
/// call, not asked for ([`begin_sync_heaps_after`] asks for it if nobody did).
#[cfg(windows)]
pub(crate) fn round_mark() -> u64 {
    if !sync_aside() {
        return 0;
    }
    let rounds = SYNC_ROUNDS.0.lock().unwrap_or_else(|e| e.into_inner());
    if rounds.1 == 0 && rounds.0 == 0 {
        return 0;
    }
    rounds.0 + 1
}

/// Whether `[at, at + len)` touches the title memory of a placed
/// shader-visible heap of descriptors.
#[cfg(windows)]
pub(crate) fn in_shader_heap(at: usize, len: usize) -> bool {
    let (from, to) = (at as u64, at as u64 + len as u64);
    SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner()).iter().any(|&(start, end, _)| from < end && start < to)
}

/// Calls `f` with the shader-visible heap one of whose descriptors is
/// `handle` (as [`mirror`] finds it), `None` if no heap holds it any more.
///
/// `SHADER_HEAPS` is held for the call, so `Heap::drop` waits for it, as it
/// does for [`mirror`]: a pass that runs on a thread of its own names its heap
/// by a handle and outlives the draw that asked for it, and the title may
/// release the heap in between.
#[cfg(windows)]
pub(crate) fn with_shader_heap<R>(handle: u64, f: impl FnOnce(&Heap) -> R) -> Option<R> {
    let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
    let &(_, _, at) = heaps.iter().find(|&&(start, end, _)| (start..end).contains(&handle))?;
    // SAFETY: a registered heap stays alive until `Heap::drop`, which takes
    // the `SHADER_HEAPS` lock held here.
    let heap = unsafe { &*(at as *const Heap) };
    Some(f(heap))
}

#[cfg(windows)]
impl Drop for SyncedHeaps {
    fn drop(&mut self) {
        let Some(mine) = self.0 else {
            return;
        };
        let began = std::time::Instant::now();
        let mut rounds = SYNC_ROUNDS.0.lock().unwrap_or_else(|e| e.into_inner());
        while rounds.1 < mine {
            rounds = SYNC_ROUNDS.1.wait(rounds).unwrap_or_else(|e| e.into_inner());
        }
        drop(rounds);
        SYNCED[6].fetch_add(began.elapsed().as_micros() as u64, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Mirrors records copied directly into placed shader-visible heaps. Calls
/// to `Create*View` are already mirrored by [`mirror`]; raw CPU copies leave
/// only write-watch pages to reveal which slots changed.
///
/// Upstream VIctory 86a5ed6 does the same and counts 1,300 to 14,400 such
/// slots a frame in the world of the title this fork works on, against a
/// few hundred views made by calls; without it those host slots stayed
/// null, or went on showing what they showed before.
/// `VICTORY_HEAP_SYNC=0`: not done, as before. [`SYNCED`] counts.
#[cfg(windows)]
pub(crate) fn sync_heaps() {
    use std::sync::atomic::Ordering::Relaxed;
    if !sync_on() {
        return;
    }
    let started = std::time::Instant::now();
    let (mut pages, mut looked, mut mirrored, mut tabled, mut later) = (0u64, 0u64, 0u64, 0u64, 0u64);
    let (mut views, mut bytes) = (0u64, 0u64);
    let mut spent = [0u64; 3];
    // With `VICTORY_HEAP_PARTS=1` the parts of the pages read (`SYNC_PARTS`).
    let (mut parts_read, mut parts_all) = (0u64, 0u64);
    // Per path of reading a page (`SYNC_PATHS`): in place, into a copy.
    let mut paths = [0u64; 6];
    let mut short = 0u64;
    let since = |at: std::time::Instant| at.elapsed().as_nanos() as u64;
    let mut kinds = [0u64; 5];
    let mut wait: Vec<u32> = Vec::new();
    // Pages and records a thread is given at a time (`VICTORY_SYNC_FINE=1`:
    // two and 64, else eight and 256, as before).
    let (pages_a_job, records_a_job) = sync_jobs();
    // Whether a round reads the parts of a page the journal found written
    // (`VICTORY_HEAP_PARTS=1`) or the page.
    let page_parts = crate::toggled!("VICTORY_HEAP_PARTS");
    let frame = crate::frame::current();
    let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
    for &(start, end, at) in heaps.iter() {
        // SAFETY: registered heaps are live (removed when dropped).
        let heap = unsafe { &*(at as *const Heap) };
        let (Some(Some(host)), Some(written), Some(step)) =
            (heap.host.get(), &heap.written, increment(heap.desc.kind))
        else {
            continue;
        };
        let step = u64::from(step);
        // Capped host heaps have no counterparts for the title slots reserved
        // for per-draw tables; raw writes there must not be mirrored.
        let mirrored_count = heap.desc.count.min(host.count());
        // The records of some frames ago that no draw read through a table
        // since: a shader may pick them by index.
        let before = host.copied_before(frame);
        let of_tables = std::sync::atomic::AtomicU64::new(0);
        crate::land::each_view(true, before.len().div_ceil(records_a_job), &|n| {
            for &index in before.chunks(records_a_job).nth(n).unwrap_or_default() {
                if host.copied_tabled(index, frame) {
                    of_tables.fetch_add(1, Relaxed);
                } else {
                    host.mirror(index, start + u64::from(index) * step, false);
                }
            }
        });
        let of_tables = of_tables.into_inner();
        tabled += of_tables;
        mirrored += before.len() as u64 - of_tables;
        kinds[4] += before.len() as u64 - of_tables;
        // Those of the changed pages, made together at the end.
        let mut make: Vec<u32> = Vec::new();
        let began = std::time::Instant::now();
        let taken = written.take(start as usize, end as usize);
        spent[0] += since(began);
        // The whole records the journal found written, each in one entry, and
        // which of their 4 KiB parts it found (`VICTORY_HEAP_PARTS=1`; off by
        // default: every part, as the round read them before). A record across
        // a watch page's end is an entry of its own, so a write to the second
        // page only finds it (Darner PR #163, foxhound #504).
        let parts_of_page = page_parts && (start as u64).is_multiple_of(step);
        let parts: Vec<SyncPage> = written_pages(&taken, parts_of_page, start as usize, step, mirrored_count);
        parts_all += parts.len() as u64 * crate::watch::PARTS as u64;
        // A few pages a thread at a time: read, compared with what was last
        // seen there and sorted out, beside one another (14 ms a frame of one
        // thread at 160 pages, run faults-6).
        let began = std::time::Instant::now();
        let copied = host.copied_begin(step as usize);
        let samplers = heap.samplers();
        // With [`sync_in_place`] the records are read where they are, 32
        // bytes at a time, and compared as they are read
        // (`host::Copied::changes_in_place`). A page whose records cannot all
        // be read there (the title unmapped it meanwhile) goes through the
        // kernel into a copy, as every page did before.
        let in_place = sync_in_place() && step == 32 && crate::safecopy::on();
        let found: Vec<std::sync::Mutex<SyncPart>> = parts.chunks(pages_a_job).map(|_| Default::default()).collect();
        crate::land::each_view(true, found.len(), &|n| {
            let mut out = SyncPart::default();
            let mut page_bytes: Vec<u8> = Vec::new();
            let mut changed: Vec<u32> = Vec::new();
            let mut bits: Vec<u64> = Vec::new();
            for &unit in parts.chunks(pages_a_job).nth(n).unwrap_or_default() {
                // The parts of the page that were written: read together, in
                // one run of them a time (all of them, one run, as before;
                // a record across a page's end runs into its neighbour).
                let (mut read, mut in_place_page, mut copy_page) = (false, false, false);
                let runs = if unit.crossing {
                    vec![(0, (unit.to - unit.page).div_ceil(crate::watch::KERNEL_PAGE))]
                } else {
                    part_runs(unit.parts)
                };
                for (first_part, past_part) in runs {
                    let from = (unit.page + first_part * crate::watch::KERNEL_PAGE).max(unit.from);
                    let to = (unit.page + past_part * crate::watch::KERNEL_PAGE).min(unit.to);
                    if from >= to {
                        continue;
                    }
                    let slots = changed_slots(from, to, start as usize, step, mirrored_count);
                    if slots.is_empty() {
                        continue;
                    }
                    // The entries hold whole records, so the run begins on the
                    // first of them and ends on the last (before, a record that
                    // straddled a page's start was left to the page holding its
                    // first byte, which a write to the second page alone never
                    // read).
                    let first = slots.start;
                    let lead = from;
                    let to = (start + slots.end * step) as usize;
                    let mut records: &[u8] = &[];
                    let mut here = false;
                    // (Cleared here and not in either path: a page whose records
                    // were read in place in part and then could not be keeps
                    // those it found, and the copy's own changes join them.)
                    changed.clear();
                    if in_place {
                        // Read where they are, each record once, and compared
                        // as it is read (`host::Copied::changes_in_place`).
                        let count = (to.saturating_sub(lead) as u64 / step).min(slots.end.saturating_sub(first));
                        let began = std::time::Instant::now();
                        // SAFETY: as below; title memory is read by a copy that
                        // fails where a page is not there.
                        let whole = unsafe {
                            copied.changes_in_place(first as u32, lead as *const u8, count as usize, &mut bits, &mut changed)
                        };
                        out.in_place += since(began);
                        if whole {
                            read = true;
                            in_place_page = true;
                            out.bytes += (to - from) as u64;
                            out.looked += count;
                            out.here += count;
                            // What was read of the changed records is in the
                            // records last seen now.
                            // SAFETY: this part's records alone, which nothing
                            // else writes meanwhile.
                            records = unsafe { copied.seen(first as u32, count as usize) };
                            here = true;
                        } else {
                            // Not all of them could be read there: the copy
                            // below, as before.
                            out.short += 1;
                        }
                    }
                    if !here {
                        // The page's records are read through the kernel, into a
                        // copy: a page the title unmaps meanwhile fails the read
                        // where 2,048 reads in place would fault.
                        page_bytes.resize(to - from, 0);
                        let began = std::time::Instant::now();
                        let there = crate::host::read_into(from as *const u8, &mut page_bytes);
                        if in_place {
                            out.copied += since(began);
                        }
                        if !there {
                            continue;
                        }
                        read = true;
                        if in_place {
                            copy_page = true;
                        }
                        out.bytes += (to - from) as u64;
                        let Some(copy) = page_bytes.get(lead.wrapping_sub(from)..) else {
                            continue;
                        };
                        let count = (copy.len() as u64 / step).min(slots.end.saturating_sub(first));
                        out.looked += count;
                        out.copies += count;
                        // Only the records that are not the ones last seen
                        // there (`host::Copied::changes`).
                        // SAFETY: the parts are ranges of the heap apart from one
                        // another, and only records that lie whole in one are its.
                        unsafe { copied.changes(first as u32, &copy[..(count * step) as usize], &mut changed) };
                        records = &copy[..(count * step) as usize];
                    }
                    for &index in &changed {
                        let at = (u64::from(index) - first) as usize * step as usize;
                        let word = |n: usize| {
                            records
                                .get(at + 4 * n..at + 4 * n + 4)
                                .and_then(|b| b.try_into().ok())
                                .map_or(0, u32::from_le_bytes)
                        };
                        if !samplers && word(0) == VIEW_TAG {
                            // A draw's own table: the draw makes what it
                            // reads of it (`draw.rs` `tables`).
                            if host.copied_tabled(index, frame) {
                                out.tabled += 1;
                                continue;
                            }
                            // Buffer views and placed textures get no host
                            // slot from this anyway, they wait for a draw
                            // or a pass: noted some frames on, unless a
                            // draw's table turns out to hold them.
                            if matches!(word(2) >> KIND_SHIFT, CONSTANT | PLACED) && host.copied_waits() {
                                out.wait.push(index);
                                continue;
                            }
                        }
                        // No view, in a slot that shows none: nothing to make or
                        // unmake (32,000 of 41,000 a frame on the water, run
                        // b2-water).
                        if word(0) != VIEW_TAG && host.shows_none(index) {
                            out.nothing += 1;
                            continue;
                        }
                        out.make.push(index);
                        out.kinds[if samplers {
                            3
                        } else if word(0) != VIEW_TAG {
                            0
                        } else if word(2) >> KIND_SHIFT == 0 {
                            1
                        } else {
                            2
                        }] += 1;
                    }
                }
                if read {
                    out.pages += 1;
                    out.parts += u64::from(unit.parts.count_ones());
                    out.views += u64::from(crate::watch::guarded(unit.from, unit.to));
                }
                out.here_pages += u64::from(in_place_page);
                out.copy_pages += u64::from(copy_page);
            }
            *found[n].lock().unwrap_or_else(|e| e.into_inner()) = out;
        });
        drop(copied);
        for part in found {
            let mut part = part.into_inner().unwrap_or_else(|e| e.into_inner());
            pages += part.pages;
            views += part.views;
            bytes += part.bytes;
            looked += part.looked;
            tabled += part.tabled;
            kinds[0] += part.nothing;
            later += part.wait.len() as u64;
            mirrored += part.make.len() as u64;
            paths[0] += part.in_place;
            paths[1] += part.copied;
            paths[2] += part.here;
            paths[3] += part.copies;
            paths[4] += part.here_pages;
            paths[5] += part.copy_pages;
            parts_read += part.parts;
            short += part.short;
            wait.append(&mut part.wait);
            make.append(&mut part.make);
            for (kind, n) in kinds.iter_mut().zip(part.kinds) {
                *kind += n;
            }
        }
        spent[1] += since(began);
        let began = std::time::Instant::now();
        crate::land::each_view(true, make.len().div_ceil(records_a_job), &|n| {
            for &index in make.chunks(records_a_job).nth(n).unwrap_or_default() {
                host.mirror(index, start + u64::from(index) * step, false);
            }
        });
        spent[2] += since(began);
        if !wait.is_empty() {
            host.copied_wait(frame, std::mem::take(&mut wait));
        }
    }
    drop(heaps);
    let micros = started.elapsed().as_micros() as u64;
    for (count, n) in SYNCED.iter().zip([pages, looked, mirrored, micros, tabled, later]) {
        count.fetch_add(n, Relaxed);
    }
    let [taking, reading, making] = spent;
    for (count, n) in SYNC_SPLIT.iter().zip([views, bytes, taking, reading, making]) {
        count.fetch_add(n, Relaxed);
    }
    for (count, n) in SYNC_PATHS.iter().zip(paths) {
        count.fetch_add(n, Relaxed);
    }
    SYNC_SHORT.fetch_add(short, Relaxed);
    for (count, n) in SYNCED_KINDS.iter().zip(kinds) {
        count.fetch_add(n, Relaxed);
    }
    if page_parts {
        for (count, n) in SYNC_PARTS.iter().zip([bytes, pages, parts_read, parts_all]) {
            count.fetch_add(n, Relaxed);
        }
        parts_line();
    }
}

/// Of those mirrored, since the last frame line: no view, a view of an object,
/// another, a sampler; waited and no draw came.
#[cfg(windows)]
static SYNCED_KINDS: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

/// What a thread found on its pages of a heap, for [`sync_heaps`].
#[cfg(windows)]
#[derive(Default)]
struct SyncPart {
    pages: u64,
    views: u64,
    bytes: u64,
    looked: u64,
    tabled: u64,
    nothing: u64,
    make: Vec<u32>,
    wait: Vec<u32>,
    kinds: [u64; 5],
    /// Nanoseconds reading the records where they are.
    in_place: u64,
    /// Nanoseconds reading a page into a copy.
    copied: u64,
    /// Records read where they are, and records read of a copy.
    here: u64,
    copies: u64,
    /// Pages read where they are, and pages read of a copy.
    here_pages: u64,
    copy_pages: u64,
    /// 4 KiB parts read ([`SyncPage::parts`]).
    parts: u64,
    /// Pages of which not all records could be read where they are
    /// ([`SYNC_SHORT`]).
    short: u64,
}

/// The records of a placed shader-visible heap the journal found written, and
/// the 4 KiB parts of the page that hold them: what a round of [`sync_heaps`]
/// reads, one entry a run of whole records of one watch page.
#[cfg(windows)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SyncPage {
    /// The page the run starts in.
    page: usize,
    /// The first byte of the run's first record and the end of its last
    /// (`start + n * step`; past the page's end for a record that crosses it).
    from: usize,
    to: usize,
    /// A bit for each part of the page the run covers; every bit without
    /// `VICTORY_HEAP_PARTS=1`.
    parts: u16,
    /// The run is one record that crosses the page's end: read whole, from
    /// the run's start, both pages (Darner PR #163).
    crossing: bool,
}

/// The records the ranges `taken` (what the journal found written) touch of
/// the heap's `count` records of `step` bytes from `start`, each in exactly
/// one entry: a run of whole records within one watch page, or a single
/// record that crosses the page's end. A failed read of one page therefore
/// cannot hide the records of its neighbour, and a record that crosses a
/// page's start is found from either page (foxhound #504: before, it was left
/// to the page holding its first byte, so a write to the second alone was
/// missed). With `parts` off, one run a record's extent of a page (as the
/// round read them before) and every part of the page marked
/// (`VICTORY_HEAP_PARTS=0`).
#[cfg(windows)]
fn written_pages(taken: &[(usize, usize)], parts: bool, start: usize, step: u64, count: u32) -> Vec<SyncPage> {
    // Ranges may overlap and come in any order; the records they touch are
    // what matters, once each.
    let mut sorted: Vec<(usize, usize)> = Vec::new();
    let taken = if taken.is_sorted_by_key(|range| range.0) {
        taken
    } else {
        sorted.extend_from_slice(taken);
        sorted.sort_unstable();
        &sorted
    };
    let mut pages: Vec<SyncPage> = Vec::new();
    // The first record no range has covered yet.
    let mut next = 0u64;
    for &(range_from, range_end) in taken {
        if range_from >= range_end {
            continue;
        }
        let slots = changed_slots(range_from, range_end, start, step, count);
        let mut index = slots.start.max(next);
        while index < slots.end {
            let at = start + (index * step) as usize;
            let page = at & !(crate::watch::PAGE - 1);
            // The records that end on this page, or one that crosses its end.
            let left = crate::watch::PAGE - at % crate::watch::PAGE;
            let n = (left as u64 / step).max(1).min(slots.end - index);
            let to = at + (n * step) as usize;
            let mask = if parts {
                let first = (at - page) / crate::watch::KERNEL_PAGE;
                let past = (to.min(page + crate::watch::PAGE) - page).div_ceil(crate::watch::KERNEL_PAGE);
                let below = if past >= crate::watch::PARTS { u16::MAX } else { (1u16 << past) - 1 };
                below & !((1u16 << first) - 1)
            } else {
                u16::MAX
            };
            pages.push(SyncPage { page, from: at, to, parts: mask, crossing: to > page + crate::watch::PAGE });
            index += n;
        }
        next = next.max(slots.end);
    }
    pages
}

/// The runs of the parts `parts` marks, half-open, in order: `[(0, 1), (15,
/// 16)]` for parts 0 and 15.
#[cfg(windows)]
fn part_runs(mut parts: u16) -> Vec<(usize, usize)> {
    let mut runs = Vec::new();
    while parts != 0 {
        let first = parts.trailing_zeros() as usize;
        let past = first + (!(parts >> first)).trailing_zeros() as usize;
        runs.push((first, past));
        parts &= if past >= crate::watch::PARTS { 0 } else { u16::MAX << past };
    }
    runs
}

/// Pages [`sync_heaps`] gives a thread at a time.
#[cfg(windows)]
const SYNC_PAGES: usize = 8;
/// Records [`sync_heaps`] gives a thread at a time.
#[cfg(windows)]
const SYNC_AT_A_TIME: usize = 256;

/// With `VICTORY_SYNC_FINE=1`: pages and records [`sync_heaps`] gives a
/// thread at a time, so that the heaps' lock is not held long by one job.
#[cfg(windows)]
const SYNC_PAGES_FINE: usize = 2;
#[cfg(windows)]
const SYNC_AT_A_TIME_FINE: usize = 64;

/// Pages and records [`sync_heaps`] gives a thread at a time
/// (`VICTORY_SYNC_FINE=1`: [`SYNC_PAGES_FINE`] and [`SYNC_AT_A_TIME_FINE`];
/// off by default: [`SYNC_PAGES`] and [`SYNC_AT_A_TIME`], as before).
///
/// Ported from Belobug/VIctory-Belobug-AMD a284ca7: a round for a submission
/// finds a dozen pages or so; by eight a job that was two jobs, on two of the
/// six threads, while the submission waited for the round (2 to 3.4 ms at a
/// time, their run city4).
#[cfg(windows)]
fn sync_jobs() -> (usize, usize) {
    #[cfg(feature = "diagnostics")]
    if let Some(fine) = crate::ab::pick("VICTORY_SYNC_FINE") {
        return if fine { (SYNC_PAGES_FINE, SYNC_AT_A_TIME_FINE) } else { (SYNC_PAGES, SYNC_AT_A_TIME) };
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ON.get_or_init(|| std::env::var_os("VICTORY_SYNC_FINE").is_some_and(|v| v != "0")) {
        (SYNC_PAGES_FINE, SYNC_AT_A_TIME_FINE)
    } else {
        (SYNC_PAGES, SYNC_AT_A_TIME)
    }
}

/// Whether [`sync_heaps`] reads a changed page's records where they are, each
/// once, and compares each with the one last seen as it reads it, 32 bytes at
/// a time (`VICTORY_SYNC_IN_PLACE=1`; off by default: into a copy of the page
/// first, through the kernel, then compared, as before).
///
/// Ported from Belobug/VIctory-Belobug-AMD 15ab94e (measured there: the copy
/// and the compare were each a pass over all of the page, 7.4 and 5.3 ms a
/// frame of the six threads for 35 MB, run heapsync-ab1; on by default there
/// since 8822ed4). Here the round's "reading and comparing" was 2.6-3.1 ms a
/// frame (release run 233354), and the submitting thread waits for the
/// round. A page the title unmaps meanwhile fails where the copy failed; the
/// records before the place are taken as they were read, and the page is read
/// into a copy after all, as it was before.
#[cfg(windows)]
fn sync_in_place() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_SYNC_IN_PLACE") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SYNC_IN_PLACE").is_some_and(|v| v != "0"))
}

/// Since the last frame line, of [`sync_heaps`] with [`sync_in_place`]:
/// nanoseconds reading records where they are, nanoseconds reading a page
/// into a copy; records read each way; pages read each way.
#[cfg(windows)]
static SYNC_PATHS: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// Pages [`sync_heaps`] read in place of which a part could not be read
/// ([`sync_in_place`]), since the last frame line.
#[cfg(windows)]
static SYNC_SHORT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// With `VICTORY_HEAP_PARTS=1`, since the last line of [`parts_line`]: bytes
/// read of the changed pages of placed heaps, the pages, the 4 KiB parts
/// read, and the parts those pages have.
#[cfg(windows)]
static SYNC_PARTS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// The millisecond of the last line of [`parts_line`].
#[cfg(windows)]
static PARTS_SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Once a second with `VICTORY_HEAP_PARTS=1`: what the heaps' rounds read of
/// the pages found written, and of how many parts they read them: "heap
/// parts: read 4.7 MB of 71 pages (parts 96 of 1136)".
///
/// The census line of [`sync_heaps`] says what a frame did: this one says
/// what a second did, for the wave that turns the switch on and off (the
/// frame's own line waits for the frame line of a title that runs).
#[cfg(windows)]
fn parts_line() {
    use std::sync::atomic::Ordering::Relaxed;
    let now = crate::host::now_ms();
    let said = PARTS_SAID.load(Relaxed);
    if now < said + 1000 {
        return;
    }
    if PARTS_SAID.compare_exchange(said, now, Relaxed, Relaxed).is_err() {
        return;
    }
    let [bytes, pages, read, all] = [0, 1, 2, 3].map(|i| SYNC_PARTS[i].swap(0, Relaxed));
    if pages == 0 {
        return;
    }
    tracing::info!(
        "heap parts: read {:.1} MB of {pages} pages (parts {read} of {all})",
        bytes as f64 / (1 << 20) as f64
    );
}

/// Since the last frame line, of [`sync_heaps`]: changed pages of placed
/// shader-visible heaps looked at, slots on them, slots whose record was
/// not the one last seen and was mirrored, the microseconds it took; then
/// new records left to the draws that read them through a table, and new
/// records that waited for one ([`host::HostHeap::copied_wait`]); and the
/// microseconds submissions waited for it ([`sync_aside`]).
#[cfg(windows)]
pub(crate) static SYNCED: [std::sync::atomic::AtomicU64; 7] = [const { std::sync::atomic::AtomicU64::new(0) }; 7];

/// The same, of [`SYNCED`]'s pages: those in view memory that was guarded;
/// bytes read; nanoseconds asking what was written, reading it and comparing
/// it with what was last seen, making views.
#[cfg(windows)]
static SYNC_SPLIT: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

/// With the frame line: what [`sync_heaps`] did per frame over `frames`.
/// Nothing while no heap page changed.
#[cfg(windows)]
pub(crate) fn sync_line(frames: f64) {
    crate::draw::in_place_indirect_line(frames);
    crate::draw::multi_line(frames);
    let [twins, moved, lost] = [0, 1, 2].map(|i| host::TWINS[i].swap(0, std::sync::atomic::Ordering::Relaxed));
    if twins > 0 {
        tracing::info!(
            "raw twins of buffer views made per frame (VICTORY_RAW_VIEWS=0: none): {:.0}, of them {:.1} that do not begin on 16 bytes ({:.1} null)",
            twins as f64 / frames,
            moved as f64 / frames,
            lost as f64 / frames
        );
    }
    let [pages, looked, mirrored, micros, tabled, later, waited] = [0, 1, 2, 3, 4, 5, 6].map(|i| SYNCED[i].swap(0, std::sync::atomic::Ordering::Relaxed));
    let split = [0, 1, 2, 3, 4].map(|i| SYNC_SPLIT[i].swap(0, std::sync::atomic::Ordering::Relaxed) as f64);
    let kinds = [0, 1, 2, 3, 4].map(|i| SYNCED_KINDS[i].swap(0, std::sync::atomic::Ordering::Relaxed) as f64 / frames);
    let paths = [0, 1, 2, 3, 4, 5].map(|i| SYNC_PATHS[i].swap(0, std::sync::atomic::Ordering::Relaxed));
    let short = SYNC_SHORT.swap(0, std::sync::atomic::Ordering::Relaxed);
    let quick = [0, 1].map(|i| host::SPANS_QUICK[i].swap(0, std::sync::atomic::Ordering::Relaxed) as f64 / frames);
    let (pages_a_job, records_a_job) = sync_jobs();
    if sync_in_place() || paths[4] + paths[5] > 0 {
        tracing::info!(
            "the heaps' records read where they are (VICTORY_SYNC_IN_PLACE=1): per frame {:.0} records of {:.1} pages read \
             there in {:.2} ms, {:.0} records of {:.1} pages read of a copy in {:.2} ms; {short} pages per frame not all \
             there since the last line, read into a copy after all",
            paths[2] as f64 / frames,
            paths[4] as f64 / frames,
            paths[0] as f64 / 1e6 / frames,
            paths[3] as f64 / frames,
            paths[5] as f64 / frames,
            paths[1] as f64 / 1e6 / frames,
        );
    }
    if quick[0] > 0.0 || quick[1] > 0.0 {
        tracing::info!(
            "writes of view slots per frame (VICTORY_SPANS_QUICK=1): {:.0} leaving the placed views' spans alone, \
             {:.0} under their lock",
            quick[0],
            quick[1]
        );
    }
    if pages_a_job == SYNC_PAGES_FINE {
        tracing::info!(
            "the heaps' records in jobs of {pages_a_job} pages and {records_a_job} records per thread (VICTORY_SYNC_FINE=1)"
        );
    }
    if heap_sync_first() || HEAP_SYNC_FIRST[0].load(std::sync::atomic::Ordering::Relaxed) > 0 {
        let [ahead, in_flight] = [0, 1].map(|i| HEAP_SYNC_FIRST[i].swap(0, std::sync::atomic::Ordering::Relaxed) as f64);
        tracing::info!(
            "the heaps' records begun ahead of a submission, per frame (VICTORY_HEAP_SYNC_FIRST=1): {:.1} rounds, \
             {:.1} submissions that found one already begun",
            ahead / frames,
            in_flight / frames
        );
    }
    if pages == 0 {
        return;
    }
    tracing::info!(
        "descriptor records the title copied into its heap as bytes (VICTORY_HEAP_SYNC=0: not looked for): per frame \
         {:.1} changed heap pages, {:.0} slots looked at, {:.1} whose record was new and was mirrored, {:.1} new ones of \
         draws' tables left to the draws, {:.1} that waited for a draw first, {:.2} ms ({:.2} ms waited for); of the mirrored \
         {:.0} no views (with those of slots that show none), {:.0} of objects, {:.0} others, {:.0} samplers, {:.0} that waited and no draw came; \
         {:.1} of the pages guarded views, {:.1} MB read; {:.2} ms asking, {:.2} reading and comparing, {:.2} making",
        pages as f64 / frames,
        looked as f64 / frames,
        mirrored as f64 / frames,
        tabled as f64 / frames,
        later as f64 / frames,
        micros as f64 / 1000.0 / frames,
        waited as f64 / 1000.0 / frames,
        kinds[0],
        kinds[1],
        kinds[2],
        kinds[3],
        kinds[4],
        split[0] / frames,
        split[1] / (1 << 20) as f64 / frames,
        split[2] / 1e6 / frames,
        split[3] / 1e6 / frames,
        split[4] / 1e6 / frames
    );
}

/// Title descriptor slots in a changed byte range that have host counterparts.
/// `range_end` is exclusive.
#[cfg(windows)]
fn changed_slots(
    range_from: usize,
    range_end: usize,
    heap_start: usize,
    step: u64,
    mirrored_count: u32,
) -> std::ops::Range<u64> {
    let from = (range_from - heap_start) as u64;
    let to = (range_end - heap_start) as u64;
    let first = from / step;
    let last = to.div_ceil(step).min(u64::from(mirrored_count));
    first.min(last)..last
}

/// The title's view heap that shaders of a list without one get their views
/// from (`draw.rs`, `bind`): the title's structure builder binds root views
/// only, and the host shows those, and memory by address, through heap slots.
/// The biggest there is. `VICTORY_LENT_HEAP=0`: none, such a dispatch is
/// dropped, as before.
#[cfg(windows)]
pub(crate) fn lent_heap() -> Option<usize> {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("VICTORY_LENT_HEAP").is_none_or(|v| v != "0")) {
        return None;
    }
    let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
    heaps
        .iter()
        // SAFETY: registered heaps are live (removed when dropped).
        .map(|&(_, _, h)| (h, unsafe { &*(h as *const Heap) }))
        .filter(|(_, heap)| !heap.samplers() && matches!(heap.host.get(), Some(Some(_))))
        .max_by_key(|(_, heap)| heap.desc.count)
        .map(|(h, _)| h)
}

/// `f` of the title heap at `heap`, if that heap still exists; it stays
/// until `f` is done.
#[cfg(windows)]
pub(crate) fn with_heap<T>(heap: usize, f: impl FnOnce(&Heap) -> T) -> Option<T> {
    let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
    // SAFETY: registered heaps are live (removed when dropped).
    heaps.iter().any(|&(_, _, h)| h == heap).then(|| f(unsafe { &*(heap as *const Heap) }))
}

/// Gives back dynamic slots of the host heap behind the title heap at
/// `heap`, if that heap still exists.
#[cfg(windows)]
pub(crate) fn release_dynamic(heap: usize, first: u32, n: u32) {
    let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
    if heaps.iter().any(|&(_, _, h)| h == heap)
        // SAFETY: registered heaps are live (removed when dropped).
        && let Some(Some(host)) = unsafe { &*(heap as *const Heap) }.host.get()
    {
        host.release(first, n);
    }
}

/// Runs `f` with the host heap of the title's largest view heap, if there is
/// one (nothing is waited for).
#[cfg(windows)]
pub(crate) fn with_view_heap<T>(f: impl FnOnce(&host::HostHeap) -> T) -> Option<T> {
    let heaps = SHADER_HEAPS.try_read().ok()?;
    let host = heaps
        .iter()
        // SAFETY: registered heaps are live (removed when dropped).
        .map(|&(_, _, at)| unsafe { &*(at as *const Heap) })
        .filter(|heap| !heap.samplers())
        .filter_map(|heap| heap.host.get()?.as_ref())
        .max_by_key(|host| host.count())?;
    Some(f(host))
}

/// Makes dynamic slot `index` of the host heap behind the title heap at
/// `heap`, if that heap still exists, the constant buffer view of `size`
/// bytes of `buffer` at `gpu`.
#[cfg(windows)]
pub(crate) fn constant_slot(
    heap: usize,
    index: u32,
    buffer: &windows::Win32::Graphics::Direct3D12::ID3D12Resource,
    gpu: u64,
    size: u32,
) {
    let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
    if heaps.iter().any(|&(_, _, h)| h == heap)
        // SAFETY: registered heaps are live (removed when dropped).
        && let Some(Some(host)) = unsafe { &*(heap as *const Heap) }.host.get()
    {
        host.constant_at(index, buffer, gpu, size);
    }
}

/// Makes dynamic slot `index` of each host heap behind the title heap at
/// `heap`, if that heap still exists, the constant buffer view of `size` bytes
/// of `buffer` at `gpu` (`VICTORY_MERGE_STRIPES=1`: [`constant_slot`] over a
/// batch of slots of one buffer): `SHADER_HEAPS` is acquired once for the
/// batch, and the last resolved `HostHeap` cached, where a slot's own
/// [`constant_slot`] takes both again; `buffer`'s GPU address is fetched once.
#[cfg(windows)]
pub(crate) fn constant_slots_batch(
    buffer: &windows::Win32::Graphics::Direct3D12::ID3D12Resource,
    buffer_gpu: u64,
    slots: impl IntoIterator<Item = (usize, u32, u64, u32)>,
) {
    let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
    let mut cached: (usize, Option<&host::HostHeap>) = (0, None);
    for (heap, index, gpu, size) in slots {
        let host = if heap == cached.0 && heap != 0 {
            cached.1
        } else {
            let resolved = if heaps.iter().any(|&(_, _, h)| h == heap) {
                // SAFETY: registered heaps are live while `SHADER_HEAPS` is held.
                unsafe { &*(heap as *const Heap) }.host.get().and_then(|h| h.as_ref())
            } else {
                None
            };
            cached = (heap, resolved);
            resolved
        };
        if let Some(host) = host {
            host.constant_at_with_base(index, buffer, buffer_gpu, gpu, size);
        }
    }
}

#[cfg(windows)]
impl Drop for Heap {
    fn drop(&mut self) {
        let at = std::ptr::from_ref::<Heap>(self) as usize;
        let mut heaps = SHADER_HEAPS.write().unwrap_or_else(|e| e.into_inner());
        heaps.retain(|&(_, _, h)| h != at);
    }
}

/// Bytes per descriptor, by heap type (views, samplers, render targets,
/// depth).
fn increment(kind: u32) -> Option<u32> {
    [32, 16, 128, 128].get(kind as usize).copied()
}

/// Device method.
pub(crate) extern "system" fn increment_size(_: This, kind: u32) -> u32 {
    increment(kind).unwrap_or(0)
}

/// What our render target views hold: the resource and the view
/// description, turned into a host view when a command uses them.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct RtvRecord {
    tag: u32,
    described: u32,
    pub(crate) resource: This,
    desc: [u32; 6],
}
const RTV_TAG: u32 = u32::from_le_bytes(*b"vRTV");
const _: () = assert!(size_of::<RtvRecord>() <= 112);

impl RtvRecord {
    /// All the view it records is made from: records with equal keys have
    /// equal views (of the same host texture).
    #[cfg(windows)]
    pub(crate) fn key(&self) -> (usize, [u32; 7]) {
        let mut words = [self.described; 7];
        words[1..].copy_from_slice(&self.desc);
        (self.resource as usize, words)
    }

    /// The view description in the host's type (the same layout).
    #[cfg(windows)]
    pub(crate) fn desc(
        &self,
    ) -> Option<windows::Win32::Graphics::Direct3D12::D3D12_RENDER_TARGET_VIEW_DESC> {
        const TEXTURE_2D: u32 = 4;
        self.host_desc(TEXTURE_2D)
    }

    /// The depth view description in the host's type (the same layout).
    #[cfg(windows)]
    pub(crate) fn depth_desc(
        &self,
    ) -> Option<windows::Win32::Graphics::Direct3D12::D3D12_DEPTH_STENCIL_VIEW_DESC> {
        const TEXTURE_2D: u32 = 3;
        self.host_desc(TEXTURE_2D)
    }

    /// The description words as a host type, the format as the host has it.
    /// Without one, a typeless host copy gets a 2D view (`dimension`) in
    /// the title's format, which the host needs spelled out.
    #[cfg(windows)]
    fn host_desc<T>(&self, dimension: u32) -> Option<T> {
        assert!(size_of::<T>() <= size_of::<[u32; 6]>());
        let mut words = if self.described != 0 {
            self.desc
        } else {
            [
                crate::resource::view_format(self.resource)?,
                dimension,
                0,
                0,
                0,
                0,
            ]
        };
        // A target or depth view: of a target, in its stand-in format.
        words[0] = crate::resource::target_format(crate::resource::pc_format(words[0]));
        // SAFETY: both host view descriptions are 24 bytes in this layout.
        Some(unsafe { (&raw const words).cast::<T>().read_unaligned() })
    }
}

/// Device method: records the view at `handle` (descriptor memory).
pub(crate) extern "system" fn create_rtv(
    _: This,
    resource: This,
    desc: *const [u32; 6],
    handle: u64,
) {
    if handle == 0 {
        return;
    }
    // SAFETY: the title passes a description or null.
    let described = unsafe { desc.as_ref() };
    let record = RtvRecord {
        tag: RTV_TAG,
        described: u32::from(described.is_some()),
        resource,
        desc: described.copied().unwrap_or_default(),
    };
    // SAFETY: the handle is a descriptor slot, at least 112 bytes.
    unsafe { (handle as *mut RtvRecord).write_unaligned(record) };
}

/// Device method: a depth view, recorded as render target views are.
pub(crate) extern "system" fn create_dsv(
    this: This,
    resource: This,
    desc: *const [u32; 6],
    handle: u64,
) {
    create_rtv(this, resource, desc, handle);
    if handle != 0 {
        // SAFETY: just written by `create_rtv`.
        unsafe { (handle as *mut u32).write_unaligned(DSV_TAG) };
    }
}
const DSV_TAG: u32 = u32::from_le_bytes(*b"vDSV");

/// A shader view or sampler as the title described it (descriptions in the
/// host's layout, kept as words), for the host to build its own from.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum View {
    /// Constant buffer: GPU address and size.
    Constant(u64, u32),
    /// Shader resource: resource, description (none: the resource's own).
    Shader(usize, Option<[u32; 10]>),
    /// Unordered access: resource, counter resource, description.
    Unordered(usize, usize, Option<[u32; 10]>),
    Sampler([u32; 13]),
    /// The console's own sampler description: flags, filters per axis,
    /// addressing, LOD and anisotropy settings, border color, then
    /// console-only tuning words.
    ConsoleSampler([u32; 27]),
    /// A view of memory without a resource object: whether it is unordered
    /// access, the resource description, then the view's (the plain one
    /// followed by the memory address and console fields).
    Placed(bool, [u32; 14], [u32; 16]),
}

impl View {
    /// Whether the view reads buffer memory (constant buffers, buffer views
    /// of resources or of memory) or memory the title placed a texture in
    /// to sample: such views get host slots only for draws. Placed
    /// unordered texture views live on the host alone, as texture objects'
    /// unordered views do, so shader-visible heap writes mirror them.
    #[cfg(windows)]
    fn is_buffer(&self) -> bool {
        const BUFFER: u32 = 1;
        match self {
            View::Constant(..) | View::Placed(false, ..) => true,
            View::Placed(true, resource, _) => resource[0] == BUFFER,
            View::Shader(r, _) | View::Unordered(r, _, _) => {
                crate::resource::buffer_bytes(*r as This).is_some()
            }
            View::Sampler(_) | View::ConsoleSampler(_) => false,
        }
    }
}

/// Every distinct view in use; a descriptor holds a tag, an index into it
/// and the entry's generation, which survive titles copying descriptors as
/// bytes. A view of a resource lives as long as the resource: when the
/// title releases it, its entries are freed for reuse under a new
/// generation, so descriptors (and host slots made from them) naming the
/// old one go stale instead of naming whatever is made at the same address
/// next.
///
/// Views without a resource object have nothing that releases them, and a
/// title copies descriptors as bytes, so nothing says when the last
/// descriptor naming an entry is gone: such entries were kept for the run.
/// The title writes some 14,000 constant buffer views a frame,
/// each at the address its constants have that frame: 2,450,139 entries
/// after four minutes of play, 1,047 MB with the index, and 11,000 more
/// every second (run 65). So the two kinds that carry an address are not
/// entries any more: their records name them whole ([`constant_words`],
/// [`placed_words`]), and the table holds only what is bounded: views of
/// resource objects (freed with the resource), samplers (as many as there
/// are sampler states), and the shapes of placed views (their descriptions
/// without the address: as many as the title has kinds of textures and
/// buffers, however often it moves them).
/// `VICTORY_VIEW_INLINE=0`: every view is an entry, as before.
///
/// Renderer port 666 (`VICTORY_VIEW_FX=1`; off by default): the shapes of
/// placed views are looked up under their own lock ([`ViewShapes`]) in a hash
/// map, so a `PLACED` lookup never waits behind a `VIEWS` write, and `forget`
/// checks for the resource under a read lock before taking one. Both shape
/// tables are written together, so either answers the same number; the flag
/// only chooses which one reads and whether `forget` takes the early check.
///
/// Fast non-cryptographic 64-bit hasher for the view/shape lookup maps (one
/// multiply per word; no new crate). The maps are only looked up, never
/// iterated, so a hash map changes no record, index or generation.
#[derive(Default)]
struct FxHasher(u64);

impl std::hash::Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        const K: u64 = 0x517c_c1b7_2722_0a95;
        let mut h = self.0;
        let mut chunks = bytes.chunks_exact(8);
        for c in &mut chunks {
            let v = u64::from_ne_bytes(c.try_into().expect("8-byte chunk"));
            h = (h.rotate_left(5) ^ v).wrapping_mul(K);
        }
        for &b in chunks.remainder() {
            h = (h.rotate_left(5) ^ u64::from(b)).wrapping_mul(K);
        }
        self.0 = h;
    }
    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.0 = (self.0.rotate_left(5) ^ u64::from(i)).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.write_u64(i as u64);
    }
}

type FastMap<K, V> = std::collections::HashMap<K, V, std::hash::BuildHasherDefault<FxHasher>>;

struct Views {
    /// Each entry's view and generation.
    list: Vec<(View, u32)>,
    index: FastMap<View, u32>,
    /// Entries naming each resource.
    by_resource: FastMap<usize, Vec<u32>>,
    free: Vec<u32>,
    /// The shapes of views of placed memory, and where each is (read when
    /// `VICTORY_VIEW_FX` is off; always written).
    shapes: Vec<Shape>,
    shape_index: std::collections::BTreeMap<Shape, u32>,
}

/// The shapes of views of placed memory, under their own `RwLock` so frequent
/// `PLACED` lookups across recording threads never stall behind `VIEWS`
/// resource-creation or `forget` writes (renderer port 666). Written together
/// with the copies in [`Views`], so both number the shapes alike.
struct ViewShapes {
    shapes: Vec<Shape>,
    shape_index: FastMap<Shape, u32>,
}

/// Read far more often than written: every slot a draw reads through a
/// table is looked up here, on several recording threads at once in the
/// world. Readers share it; only a view not seen before (a new table entry)
/// and a released resource take it alone.
static VIEWS: std::sync::OnceLock<std::sync::RwLock<Views>> = std::sync::OnceLock::new();
static VIEW_SHAPES: std::sync::OnceLock<std::sync::RwLock<ViewShapes>> = std::sync::OnceLock::new();

#[inline]
fn views_lock() -> &'static std::sync::RwLock<Views> {
    VIEWS.get_or_init(|| {
        std::sync::RwLock::new(Views {
            list: Vec::new(),
            index: FastMap::default(),
            by_resource: FastMap::default(),
            free: Vec::new(),
            shapes: Vec::new(),
            shape_index: std::collections::BTreeMap::new(),
        })
    })
}

#[inline]
fn shapes_lock() -> &'static std::sync::RwLock<ViewShapes> {
    VIEW_SHAPES.get_or_init(|| {
        std::sync::RwLock::new(ViewShapes {
            shapes: Vec::new(),
            shape_index: FastMap::default(),
        })
    })
}
const VIEW_TAG: u32 = u32::from_le_bytes(*b"vVIE");

/// A record is the tag and two words, `i` and `generation` (the host keeps
/// them as one 64-bit key per slot). The top two bits of `generation` say
/// what the other 62 bits are: 0, entry `i` of the table at that
/// generation; [`CONSTANT`], a constant buffer view, whole; [`PLACED`], a
/// view of placed memory: its address and the number of its shape.
const KIND_SHIFT: u32 = 30;
/// Table generations stay below the kind bits (and above 0).
const GENERATIONS: u32 = (1 << KIND_SHIFT) - 1;
const CONSTANT: u32 = 1;
const PLACED: u32 = 2;
/// Bits of a constant buffer view's address in its record: any address a
/// program can have. The 15 bits above them are its size.
const CONSTANT_ADDRESS_BITS: u32 = 47;
/// Bits of a placed view's address in its record: placed memory is title
/// memory, which lies below 1 TiB. The 22 bits above them number its shape.
const PLACED_ADDRESS_BITS: u32 = 40;
const SHAPES: usize = 1 << (62 - PLACED_ADDRESS_BITS);

/// A view of placed memory without its address: whether it is unordered
/// access, the resource description, and the view's words but the two that
/// hold the address (10 and 11).
type Shape = (bool, [u32; 14], [u32; 14]);

/// Whether constant buffer views and views of placed memory are named whole
/// in their records ([`Views`]). On by default; `VICTORY_VIEW_INLINE=0`
/// makes every view a table entry, as before.
fn inline() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_VIEW_INLINE").is_none_or(|v| v != "0"))
}

#[cfg(test)]
thread_local! {
    /// For a test's thread alone: [`view_fx`].
    static VIEW_FX_HERE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Whether placed-view shapes are read from their own table ([`ViewShapes`])
/// and `forget` checks for the resource before taking a write lock. Renderer
/// port 666: `VICTORY_VIEW_FX=1` (off by default: the old `VIEWS` reads).
fn view_fx() -> bool {
    #[cfg(test)]
    if let Some(on) = VIEW_FX_HERE.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_VIEW_FX").is_some_and(|v| v == "1"))
}

/// Views named whole in their records since the start: constant buffer
/// views, views of placed memory (for the memory line).
static NAMED_WHOLE: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// The two record words of the 62 bits `payload` of kind `kind`.
fn kind_words(kind: u32, payload: u64) -> [u32; 2] {
    [payload as u32, kind << KIND_SHIFT | (payload >> 32) as u32]
}

/// The 62 bits two record words carry beside their kind.
fn payload(i: u32, generation: u32) -> u64 {
    u64::from(generation & GENERATIONS) << 32 | u64::from(i)
}

/// The record words that name the constant buffer view of `size` bytes at
/// `address` whole; `None` if they cannot: an address past 47 bits, or a
/// size of 16 KiB or more that is no multiple of 256 or reaches 4 MiB (the
/// size has 15 bits: bytes below 16 KiB, else units of 256 bytes). Such a
/// view is a table entry.
fn constant_words(address: u64, size: u32) -> Option<[u32; 2]> {
    if address >> CONSTANT_ADDRESS_BITS != 0 {
        return None;
    }
    let code = if size < 1 << 14 {
        u64::from(size)
    } else if size.is_multiple_of(256) && size >> 8 < 1 << 14 {
        1 << 14 | u64::from(size >> 8)
    } else {
        return None;
    };
    Some(kind_words(CONSTANT, code << CONSTANT_ADDRESS_BITS | address))
}

/// The constant buffer view [`constant_words`] named.
fn constant_of(i: u32, generation: u32) -> View {
    let payload = payload(i, generation);
    let code = (payload >> CONSTANT_ADDRESS_BITS) as u32;
    let size = if code >> 14 == 0 { code } else { (code & 0x3fff) << 8 };
    View::Constant(payload & ((1 << CONSTANT_ADDRESS_BITS) - 1), size)
}

/// A placed view's shape and its address.
fn shape_of(unordered: bool, resource: &[u32; 14], desc: &[u32; 16]) -> (Shape, u64) {
    let mut rest = [0u32; 14];
    rest[..10].copy_from_slice(&desc[..10]);
    rest[10..].copy_from_slice(&desc[12..]);
    (
        (unordered, *resource, rest),
        u64::from(desc[10]) | u64::from(desc[11]) << 32,
    )
}

/// The record words that name the view of placed memory at `address` with
/// shape number `shape`.
fn placed_words(shape: u32, address: u64) -> [u32; 2] {
    kind_words(PLACED, u64::from(shape) << PLACED_ADDRESS_BITS | address)
}

impl Views {
    /// The number of `shape`, a new one if it is not there yet; `None` when
    /// the shapes are full (the view is then a table entry).
    fn shape(&mut self, shape: Shape) -> Option<u32> {
        if let Some(&at) = self.shape_index.get(&shape) {
            return Some(at);
        }
        if self.shapes.len() >= SHAPES {
            return None;
        }
        let at = self.shapes.len() as u32;
        self.shapes.push(shape);
        self.shape_index.insert(shape, at);
        Some(at)
    }

    /// The view of placed memory [`placed_words`] named.
    fn placed_of(&self, i: u32, generation: u32) -> Option<View> {
        placed_view(&self.shapes, i, generation)
    }

    /// The record words of `view` as a table entry, if it has one.
    fn entry_of(&self, view: &View) -> Option<[u32; 2]> {
        let &i = self.index.get(view)?;
        Some([i, self.list[i as usize].1])
    }

    /// The record words of `view` as a table entry: its entry (a new or a
    /// freed one if the view is not there yet) and that entry's generation.
    fn entry(&mut self, view: View) -> [u32; 2] {
        let i = match self.index.get(&view) {
            Some(&i) => i,
            None => {
                let i = match self.free.pop() {
                    Some(i) => {
                        self.list[i as usize].0 = view.clone();
                        i
                    }
                    None => {
                        self.list.push((view.clone(), 1));
                        self.list.len() as u32 - 1
                    }
                };
                for r in view.resources().into_iter().filter(|&r| r != 0) {
                    self.by_resource.entry(r).or_default().push(i);
                }
                self.index.insert(view, i);
                i
            }
        };
        [i, self.list[i as usize].1]
    }
}

impl ViewShapes {
    /// The number of `shape`, a new one if it is not there yet; `None` when
    /// the shapes are full (the view is then a table entry).
    fn shape(&mut self, shape: Shape) -> Option<u32> {
        if let Some(&at) = self.shape_index.get(&shape) {
            return Some(at);
        }
        if self.shapes.len() >= SHAPES {
            return None;
        }
        let at = self.shapes.len() as u32;
        self.shapes.push(shape);
        self.shape_index.insert(shape, at);
        Some(at)
    }

    /// The view of placed memory [`placed_words`] named.
    fn placed_of(&self, i: u32, generation: u32) -> Option<View> {
        placed_view(&self.shapes, i, generation)
    }
}

/// The view of placed memory [`placed_words`] named, from the shapes `shapes`.
fn placed_view(shapes: &[Shape], i: u32, generation: u32) -> Option<View> {
    let payload = payload(i, generation);
    let address = payload & ((1 << PLACED_ADDRESS_BITS) - 1);
    let &(unordered, resource, rest) = shapes.get((payload >> PLACED_ADDRESS_BITS) as usize)?;
    let mut desc = [0u32; 16];
    desc[..10].copy_from_slice(&rest[..10]);
    (desc[10], desc[11]) = (address as u32, (address >> 32) as u32);
    desc[12..].copy_from_slice(&rest[10..]);
    Some(View::Placed(unordered, resource, desc))
}

/// The number of `shape`, a new one if neither table has it yet, written to
/// both [`Views`] and [`ViewShapes`] in the same order so they number the
/// shapes alike (a record's number means the same in either); `None` when the
/// shapes are full (the view is then a table entry).
fn shape_entry(shape: Shape) -> Option<u32> {
    let at = views_write().shape(shape);
    // Taken in turn, never both at once (and always `VIEWS` before
    // `VIEW_SHAPES`), so no lookup can hold one and wait for the other.
    let new = shapes_write().shape(shape);
    debug_assert_eq!(at, new, "both shape tables number the shapes alike");
    new.or(at)
}

/// The two words that name `view` in a record: the view itself where its
/// kind allows ([`Views`]), else its table entry.
fn words_for(view: View) -> [u32; 2] {
    use std::sync::atomic::Ordering::Relaxed;
    if inline() {
        match &view {
            View::Constant(address, size) => {
                if let Some(words) = constant_words(*address, *size) {
                    NAMED_WHOLE[0].fetch_add(1, Relaxed);
                    return words;
                }
            }
            View::Placed(unordered, resource, desc) => {
                let (shape, address) = shape_of(*unordered, resource, desc);
                if address >> PLACED_ADDRESS_BITS == 0 {
                    // Nearly every placed view has a shape seen before.
                    let known = if view_fx() {
                        shapes_read().shape_index.get(&shape).copied()
                    } else {
                        views_read().shape_index.get(&shape).copied()
                    };
                    let shape = known.or_else(|| shape_entry(shape));
                    if let Some(shape) = shape {
                        NAMED_WHOLE[1].fetch_add(1, Relaxed);
                        return placed_words(shape, address);
                    }
                }
            }
            _ => {}
        }
    }
    // A view written before keeps its entry and generation.
    if let Some(words) = views_read().entry_of(&view) {
        return words;
    }
    views_write().entry(view)
}

fn views_read() -> std::sync::RwLockReadGuard<'static, Views> {
    views_lock().read().unwrap_or_else(|e| e.into_inner())
}

fn views_write() -> std::sync::RwLockWriteGuard<'static, Views> {
    views_lock().write().unwrap_or_else(|e| e.into_inner())
}

fn shapes_read() -> std::sync::RwLockReadGuard<'static, ViewShapes> {
    shapes_lock().read().unwrap_or_else(|e| e.into_inner())
}

fn shapes_write() -> std::sync::RwLockWriteGuard<'static, ViewShapes> {
    shapes_lock().write().unwrap_or_else(|e| e.into_inner())
}

/// For the memory line: the distinct views kept ([`Views`]), those of them
/// free for reuse, and the bytes the table and its index hold for them (an
/// estimate: an entry of the table, and one of the index with its share of
/// a tree node; the shapes likewise); then the entries that are constant
/// buffer views and views of placed memory (those that did not fit a
/// record, or all of them with `VICTORY_VIEW_INLINE=0`), the shapes of
/// placed views kept, and the views named whole in their records since the
/// start: constant buffer views, views of placed memory.
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn views_kept() -> [u64; 8] {
    use std::sync::atomic::Ordering::Relaxed;
    let views = views_read();
    let shapes = shapes_read();
    let each = size_of::<(View, u32)>() as u64;
    let shape = size_of::<Shape>() as u64;
    let (mut constants, mut placed) = (0, 0);
    for (view, _) in &views.list {
        match view {
            View::Constant(..) => constants += 1,
            View::Placed(..) => placed += 1,
            _ => {}
        }
    }
    [
        views.list.len() as u64,
        views.free.len() as u64,
        views.list.capacity() as u64 * each
            + views.index.len() as u64 * each * 3 / 2
            + shapes.shapes.capacity() as u64 * shape
            + shapes.shape_index.len() as u64 * shape * 3 / 2,
        constants,
        placed,
        shapes.shapes.len() as u64,
        NAMED_WHOLE[0].load(Relaxed),
        NAMED_WHOLE[1].load(Relaxed),
    ]
}

impl View {
    /// The resource objects the view names.
    fn resources(&self) -> [usize; 2] {
        match *self {
            View::Shader(r, _) => [r, 0],
            View::Unordered(r, counter, _) => [r, counter],
            _ => [0, 0],
        }
    }

    /// The texture object the view is of, if that texture has no host copy
    /// yet (`crate::resource::host_waits`): a slot written with such a
    /// view is left null until the texture is first used.
    #[cfg(windows)]
    fn waiting_texture(&self) -> Option<usize> {
        match *self {
            View::Shader(r, _) | View::Unordered(r, _, _)
                if crate::resource::host_waits(r as This) =>
            {
                Some(r)
            }
            _ => None,
        }
    }
}

/// Title slots (their handles) written with a view of a texture object
/// that had no host copy then, by texture. A title texture gets its host
/// copy on first use (`resource.rs` `Hosted`), and the title
/// writes each texture's views into its view heap when it creates the
/// texture: making those host slots would make every host copy at once.
/// They are made when the texture is: translated shaders index the heap
/// directly, so a slot is not always made again by the draw that reads it.
#[cfg(windows)]
static WAITING: std::sync::Mutex<std::collections::BTreeMap<usize, Vec<u64>>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

/// Textures given their host copy since [`make_waiting`] last ran.
#[cfg(windows)]
static MADE_LATE: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());

/// Title texture `resource` was given its host copy (called under that
/// texture's own lock: nothing else is locked here).
#[cfg(windows)]
pub(crate) fn texture_made(resource: usize) {
    MADE_LATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(resource);
}

/// The slot at `handle` was written with a view of texture `resource`,
/// which has no host copy: it waits for one.
#[cfg(windows)]
fn wait_for(resource: usize, handle: u64) {
    /// A texture with more slots waiting than this is in use for all we
    /// know (its views are being copied about): its host copy is made.
    const MOST: usize = 64;
    let many = {
        let mut waiting = WAITING.lock().unwrap_or_else(|e| e.into_inner());
        let slots = waiting.entry(resource).or_default();
        if !slots.contains(&handle) {
            slots.push(handle);
        }
        slots.len() > MOST
    };
    if many {
        // Makes it, and notes it made.
        let _ = crate::resource::host_copy(resource as This);
    } else if !crate::resource::host_waits(resource as This) {
        // Made by another thread since the slot was looked at: that making
        // may have been taken by `make_waiting` before this slot was noted.
        texture_made(resource);
    }
}

/// Makes the host slots that waited for a texture's host copy, for the
/// textures made since the last call. Called before a submission runs, by
/// the thread that submits: a slot is read when a list runs.
#[cfg(windows)]
pub(crate) fn make_waiting() {
    let made = std::mem::take(&mut *MADE_LATE.lock().unwrap_or_else(|e| e.into_inner()));
    for resource in made {
        let handles = WAITING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&resource);
        for handle in handles.into_iter().flatten() {
            // Only if the slot still holds a view of that texture: the
            // title may have written it since (and a view of another
            // texture without a host copy must go on waiting).
            // (Looked up first: the handle is read only while its heap is
            // there.)
            // (The heap stays while the lock is held: `mirror`.)
            let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
            let Some(&(_, _, at)) = heaps.iter().find(|&&(start, end, _)| (start..end).contains(&handle)) else {
                continue;
            };
            // SAFETY: a registered heap, live while the lock is held.
            let heap = unsafe { &*(at as *const Heap) };
            let Some(index) = heap.index(handle) else {
                continue;
            };
            let same = match view(handle) {
                Some(View::Shader(r, _) | View::Unordered(r, _, _)) => r == resource,
                _ => false,
            };
            if same && let Some(Some(host)) = heap.host.get() {
                host.mirror(index, handle, true);
            }
        }
    }
}

fn record(handle: u64, view: View) {
    if handle == 0 {
        return;
    }
    // For root views, which have no size of their own
    // (`VICTORY_DECLARED_EXACT=1`).
    #[cfg(windows)]
    crate::descriptor::host::note_view(&view);
    let [i, generation] = words_for(view);
    // SAFETY: the handle is a descriptor slot, at least 16 bytes.
    unsafe { (handle as *mut [u32; 3]).write_unaligned([VIEW_TAG, i, generation]) };
    #[cfg(windows)]
    mirror(handle);
}

/// The title released `resource`: the views naming it go stale.
pub(crate) fn forget(resource: usize) {
    #[cfg(windows)]
    WAITING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&resource);
    // Renderer port 666: most releases name no entry (samplers, buffers whose
    // views were named whole). Read first: a write lock here stalls every
    // recording thread's lookup.
    if view_fx() && !views_read().by_resource.contains_key(&resource) {
        return;
    }
    let mut views = views_write();
    let Some(entries) = views.by_resource.remove(&resource) else {
        return;
    };
    for i in entries {
        let (view, generation) = views.list[i as usize].clone();
        // Entries freed through a view's other resource may hold another
        // view by now.
        if views.index.get(&view) != Some(&i) || !view.resources().contains(&resource) {
            continue;
        }
        views.index.remove(&view);
        // (Below the bits that say a record is no table entry.)
        views.list[i as usize].1 = ((generation + 1) & GENERATIONS).max(1);
        // The view's other resource (a counter) keeps a stale entry, which
        // `forget` of that resource skips.
        views.free.push(i);
    }
}

/// The view the record words `i` and `generation` name: the one they hold
/// whole, or the view of entry `i` if `generation` is still its own.
fn view_at(i: u32, generation: u32) -> Option<View> {
    match generation >> KIND_SHIFT {
        0 => {
            let views = views_read();
            let (view, current) = views.list.get(i as usize)?;
            (*current == generation).then(|| view.clone())
        }
        CONSTANT => Some(constant_of(i, generation)),
        PLACED => {
            if view_fx() {
                shapes_read().placed_of(i, generation)
            } else {
                views_read().placed_of(i, generation)
            }
        }
        _ => None,
    }
}

/// The words of the record at `handle`, if they are a view's.
pub(crate) fn record_at(handle: u64) -> Option<[u32; 3]> {
    if handle == 0 {
        return None;
    }
    // SAFETY: the handle is a descriptor slot the title passes back.
    let words = unsafe { (handle as *const [u32; 3]).read_unaligned() };
    (words[0] == VIEW_TAG).then_some(words)
}

/// The view recorded at `handle`, if one is (and its resource is alive).
pub(crate) fn view(handle: u64) -> Option<View> {
    if handle == 0 {
        return None;
    }
    // SAFETY: the handle is a descriptor slot the title passes back.
    let [tag, i, generation] = unsafe { (handle as *const [u32; 3]).read_unaligned() };
    if tag != VIEW_TAG {
        return None;
    }
    view_at(i, generation)
}

/// A description of `N` words, if the title passes one.
fn words<const N: usize>(desc: *const [u32; N]) -> Option<[u32; N]> {
    // SAFETY: the title passes a description or null.
    (!desc.is_null()).then(|| unsafe { desc.read_unaligned() })
}

/// Device method.
///
/// A null `desc` writes a null CBV (`Constant(0, 0)`), matching D3D12's
/// `CreateConstantBufferView` with a null description. Leaving the slot
/// untouched would keep a stale view active.
pub(crate) extern "system" fn create_cbv(_: This, desc: *const [u32; 4], handle: u64) {
    let view = match words(desc) {
        Some([lo, hi, size, _]) => {
            let address = u64::from(lo) | u64::from(hi) << 32;
            View::Constant(address, size)
        }
        None => View::Constant(0, 0),
    };
    record(handle, view);
}

/// Device method.
pub(crate) extern "system" fn create_srv(
    _: This,
    resource: This,
    desc: *const [u32; 10],
    handle: u64,
) {
    record(handle, View::Shader(resource as usize, words(desc)));
}

/// Device method.
pub(crate) extern "system" fn create_uav(
    _: This,
    resource: This,
    counter: This,
    desc: *const [u32; 10],
    handle: u64,
) {
    let view = View::Unordered(resource as usize, counter as usize, words(desc));
    record(handle, view);
}

/// Device methods 0x230 and 0x238: shader resource and unordered access
/// views of memory the title placed itself, `(resource desc, view desc,
/// handle)`.
pub(crate) extern "system" fn create_placed_srv(
    _: This,
    resource: *const [u32; 14],
    desc: *const [u32; 16],
    handle: u64,
) {
    if let (Some(resource), Some(desc)) = (words(resource), words(desc)) {
        record(handle, View::Placed(false, resource, desc));
    }
}

pub(crate) extern "system" fn create_placed_uav(
    _: This,
    resource: *const [u32; 14],
    desc: *const [u32; 16],
    handle: u64,
) {
    if let (Some(resource), Some(desc)) = (words(resource), words(desc)) {
        record(handle, View::Placed(true, resource, desc));
    }
}

/// Device method.
pub(crate) extern "system" fn create_sampler(_: This, desc: *const [u32; 13], handle: u64) {
    if let Some(desc) = words(desc) {
        record(handle, View::Sampler(desc));
    }
}

/// Device method 0x1e8.
pub(crate) extern "system" fn create_sampler_x(_: This, desc: *const [u32; 27], handle: u64) {
    if let Some(desc) = words(desc) {
        record(handle, View::ConsoleSampler(desc));
    }
}

/// Device method: `count` descriptors of `kind` from `src` to `dst`.
pub(crate) extern "system" fn copy_simple(_: This, count: u32, dst: u64, src: u64, kind: u32) {
    let Some(step) = increment(kind).map(u64::from) else {
        return;
    };
    let len = u64::from(count) * step;
    if dst != 0 && src != 0 {
        // SAFETY: both ranges are descriptor slots the title owns.
        #[cfg(windows)]
        unsafe {
            crate::titlewrite::put(dst as *mut u8, src as *const u8, len as usize)
        };
        // SAFETY: as above.
        #[cfg(not(windows))]
        unsafe {
            std::ptr::copy(src as *const u8, dst as *mut u8, len as usize)
        };
        #[cfg(windows)]
        for i in 0..u64::from(count) {
            mirror(dst + i * step);
        }
    }
}

/// Device method: ranges of descriptors (start and count each) gathered
/// from the sources and scattered to the destinations, in order.
#[allow(clippy::too_many_arguments)] // the method's own arguments
pub(crate) extern "system" fn copy(
    _: This,
    dst_ranges: u32,
    dst_starts: *const u64,
    dst_sizes: *const u32,
    src_ranges: u32,
    src_starts: *const u64,
    src_sizes: *const u32,
    kind: u32,
) {
    let Some(step) = increment(kind) else {
        return;
    };
    // Each range as (start, count); a null size array means one descriptor
    // per range.
    let ranges = |n: u32, starts: *const u64, sizes: *const u32| -> Vec<(u64, u32)> {
        (0..n as usize)
            .map(|i| {
                // SAFETY: the title passes `n` starts and sizes (or null sizes).
                unsafe {
                    (
                        *starts.add(i),
                        if sizes.is_null() { 1 } else { *sizes.add(i) },
                    )
                }
            })
            .collect()
    };
    if dst_starts.is_null() || src_starts.is_null() {
        return;
    }
    let src = ranges(src_ranges, src_starts, src_sizes);
    let mut dst = ranges(dst_ranges, dst_starts, dst_sizes).into_iter();
    let (mut to, mut room) = dst.next().unwrap_or((0, 0));
    for (mut from, mut left) in src {
        while left > 0 {
            while room == 0 {
                let Some(next) = dst.next() else { return };
                (to, room) = next;
            }
            let n = left.min(room);
            copy_simple(std::ptr::null(), n, to, from, kind);
            let bytes = u64::from(n) * u64::from(step);
            (to, from, room, left) = (to + bytes, from + bytes, room - n, left - n);
        }
    }
}

/// The view recorded at `handle`, if one is.
pub(crate) fn rtv_record(handle: u64) -> Option<RtvRecord> {
    tagged_record(handle, RTV_TAG)
}

/// The depth view recorded at `handle`, if one is.
pub(crate) fn dsv_record(handle: u64) -> Option<RtvRecord> {
    tagged_record(handle, DSV_TAG)
}

fn tagged_record(handle: u64, tag: u32) -> Option<RtvRecord> {
    if handle == 0 {
        return None;
    }
    // SAFETY: the handle is a descriptor slot the title passes back.
    let record = unsafe { (handle as *const RtvRecord).read_unaligned() };
    (record.tag == tag).then_some(record)
}

/// Device method.
pub(crate) extern "system" fn create_heap(
    _: This,
    desc_ptr: *const HeapDesc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(&desc) = (unsafe { desc_ptr.as_ref() }) else {
        return E_INVALIDARG;
    };
    let Some(size) = increment(desc.kind).map(|i| u64::from(i) * u64::from(desc.count.max(1)))
    else {
        return E_INVALIDARG;
    };
    // SAFETY: read only as a hint: a title that passes the plain
    // description has its own stack or data after it.
    let placement = unsafe { desc_ptr.add(1).cast::<Placement>().read_unaligned() };
    // shortcut: a placement is recognised by its size matching the count,
    // since the plain and extended descriptions share the slot and the
    // interface version; find the flag that tells them apart if a title
    // trips over this.
    let placed = placement.address != 0 && placement.size == size;
    tracing::debug!(?desc, placed, "descriptor heap");
    let (start, memory) = if placed {
        if placement.address.checked_add(size).is_none() {
            return E_INVALIDARG;
        }
        (placement.address, None)
    } else {
        match Memory::zeroed(size, 64) {
            Ok(memory) => (memory.address(), Some(memory)),
            Err(hr) => return hr,
        }
    };
    let visible = desc.flags & SHADER_VISIBLE != 0 && matches!(desc.kind, VIEWS_KIND | SAMPLERS);
    let heap = Box::new(Heap {
        object: Object::new(&FUNCTIONS),
        desc,
        start,
        memory,
        #[cfg(windows)]
        host: std::sync::OnceLock::new(),
        #[cfg(windows)]
        pending: Default::default(),
        #[cfg(windows)]
        written: (placed && visible)
            .then(|| crate::watch::track(start as usize, size as usize, true))
            .flatten(),
    });
    #[cfg(windows)]
    if visible {
        let at = std::ptr::from_ref::<Heap>(&heap) as usize;
        let mut heaps = SHADER_HEAPS.write().unwrap_or_else(|e| e.into_inner());
        heaps.push((start, start + size, at));
    }
    #[cfg(not(windows))]
    let _ = visible;
    object::hand_out(DESCRIPTOR_HEAP, heap, iid, &HEAP_IIDS, out)
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = object::is(iid, &HEAP_IIDS).then_some(this);
    object::answer(DESCRIPTOR_HEAP, iid, found, out)
}
extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Heap>(this)
}
extern "system" fn desc(this: This, out: *mut HeapDesc) {
    if !out.is_null() {
        // SAFETY: checked non-null; the title passes room for a description.
        unsafe { out.write(heap(this).desc) };
    }
}
/// The same address for the CPU and the GPU start.
extern "system" fn start(this: This) -> u64 {
    heap(this).start
}

/// IUnknown 3, object 4, device child 1, heap 3.
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<DESCRIPTOR_HEAP, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    f[8] = desc as *const (); // 0x40
    f[9] = start as *const (); // 0x48 CPU
    f[10] = start as *const (); // 0x50 GPU
    Table(f)
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::{S_OK, slot};

    /// What newer titles pass; tests use it throughout, so that reading the
    /// placement stays inside the value.
    #[repr(C)]
    struct Extended(HeapDesc, Placement);

    fn create(desc: HeapDesc, placement: Placement, out: &mut This) -> HRESULT {
        let extended = Extended(desc, placement);
        create_heap(std::ptr::null(), &extended.0, &HEAP_IIDS[0], out)
    }

    #[cfg(windows)]
    #[test]
    fn raw_heap_sync_stops_before_dynamic_host_slots() {
        let start = 0x1000usize;
        let step = 32;
        let capped = 5;
        assert_eq!(
            changed_slots(
                start + 3 * step + 4,
                start + 4 * step + 8,
                start,
                step as u64,
                capped
            ),
            3..5
        );
        assert_eq!(
            changed_slots(
                start + 6 * step,
                start + 9 * step,
                start,
                step as u64,
                capped
            ),
            5..5
        );
    }

    #[test]
    fn heaps_hold_count_descriptors_from_their_start() {
        let null = std::ptr::null();
        let desc = HeapDesc {
            kind: 0,
            count: 1000,
            flags: 1,
            nodes: 0,
        };
        let none = Placement {
            address: 0,
            size: 0,
        };
        let mut h = null;
        assert_eq!(create(desc, none, &mut h), S_OK);
        let cpu = slot::<extern "system" fn(This) -> u64>(h, 0x48)(h);
        assert_eq!(cpu % 64, 0);
        assert_eq!(slot::<extern "system" fn(This) -> u64>(h, 0x50)(h), cpu);
        assert_eq!(increment_size(null, 0), 32);
        // SAFETY: the heap holds 1000 descriptors of 32 bytes.
        unsafe { (cpu as *mut u8).add(999 * 32 + 31).write(1) };
        assert_eq!(increment_size(null, 9), 0);
        let bad = HeapDesc { kind: 9, ..desc };
        assert_eq!(create(bad, none, &mut h), E_INVALIDARG);
    }

    /// A descriptor copied into a placed heap as bytes is mirrored before
    /// the next submission, even though no descriptor method saw the copy.
    #[cfg(windows)]
    #[test]
    fn records_copied_as_bytes_are_made_at_the_next_sync() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        const MEM_WRITE_WATCH: u32 = 0x20_0000;
        let memory = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                crate::watch::PAGE,
                MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH,
                PAGE_READWRITE,
            )
        };
        assert!(!memory.is_null());
        let desc = HeapDesc {
            kind: SAMPLERS,
            count: 64,
            flags: SHADER_VISIBLE,
            nodes: 1,
        };
        let placement = Placement {
            address: memory as u64,
            size: 64 * 16,
        };
        let mut h: This = std::ptr::null();
        assert_eq!(create(desc, placement, &mut h), S_OK);
        if let Some(host) = heap(h).host() {
            let mut elsewhere = [0u64; 2];
            let source = elsewhere.as_mut_ptr() as u64;
            let sampler = [21, 3, 3, 3, 0, 1, 0, 0, 0, 0, 0, 0x7f7f_ffff, 0];
            create_sampler(std::ptr::null(), &sampler, source);
            // SAFETY: the heap slot and source both hold 16 descriptor bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    source as *const u8,
                    memory.cast::<u8>().add(5 * 16),
                    16,
                )
            };
            assert!(!host.made(5));
            sync_heaps();
            assert!(host.made(5));
        }
        slot::<extern "system" fn(This) -> u32>(h, 0x10)(h);
        // SAFETY: this allocation belongs to the test.
        unsafe { VirtualFree(memory, 0, MEM_RELEASE) };
    }

    /// The records of the pages the journal found written: their runs are
    /// what a round reads, and a page written in two parts apart is read in
    /// those two, not in its 64 KiB (`VICTORY_HEAP_PARTS=1`).
    #[cfg(windows)]
    #[test]
    fn written_pages_keep_the_parts_the_journal_found() {
        use crate::watch::{KERNEL_PAGE as PART, PAGE};
        let page = 0x20_0000usize;
        let count = (2 * PAGE / 32) as u32;
        // Parts 0 and 15 of a page: a run of records for each, read in that
        // part only.
        let apart = [(page, page + PART), (page + 15 * PART, page + 16 * PART)];
        let pages = written_pages(&apart, true, page, 32, count);
        assert_eq!(
            pages,
            vec![
                SyncPage { page, from: page, to: page + PART, parts: 0b1, crossing: false },
                SyncPage { page, from: page + 15 * PART, to: page + PAGE, parts: 0x8000, crossing: false },
            ]
        );
        assert_eq!(part_runs(pages[0].parts), vec![(0, 1)]);
        assert_eq!(part_runs(pages[1].parts), vec![(15, 16)]);
        let read: usize = pages.iter().flat_map(|unit| part_runs(unit.parts)).map(|(first, past)| (past - first) * PART).sum();
        assert_eq!(read, 2 * PART, "of the page's {PAGE}");
        // Without the switch, every part of each run of the page, as the
        // round read them before.
        let whole = written_pages(&apart, false, page, 32, count);
        assert_eq!(
            whole,
            vec![
                SyncPage { page, from: page, to: page + PART, parts: u16::MAX, crossing: false },
                SyncPage { page, from: page + 15 * PART, to: page + PAGE, parts: u16::MAX, crossing: false },
            ]
        );
        assert_eq!(part_runs(whole[0].parts), vec![(0, crate::watch::PARTS)]);
        // A range that begins inside a part marks it (the journal's parts are
        // what it was asked, not what the round's cut asks), and one across
        // two pages gives one run each.
        let half = written_pages(&[(page + PART / 2, page + 2 * PART)], true, page, 32, count);
        assert_eq!(
            half,
            vec![SyncPage { page, from: page + PART / 2, to: page + 2 * PART, parts: 0b11, crossing: false }]
        );
        let across = written_pages(&[(page + 15 * PART, page + PAGE + PART)], true, page, 32, count);
        assert_eq!(
            across,
            vec![
                SyncPage { page, from: page + 15 * PART, to: page + PAGE, parts: 0x8000, crossing: false },
                SyncPage { page: page + PAGE, from: page + PAGE, to: page + PAGE + PART, parts: 0b1, crossing: false },
            ]
        );
        assert!(written_pages(&[], true, page, 32, count).is_empty());
        assert_eq!(part_runs(0), vec![]);
    }

    /// A record across a watch page's end is an entry of its own and is read
    /// whole, so a write to the second page alone still finds it (Darner PR
    /// #163, foxhound #504; before, it was left to the page holding its first
    /// byte). Runs of whole records on one page are as before.
    #[cfg(windows)]
    #[test]
    fn a_record_across_a_page_is_read_from_the_second_page_alone() {
        use crate::watch::PAGE;
        let page = 0x20_0000usize;
        for step in [16usize, 32] {
            let start = page - 8;
            let count = 4;
            for parts in [true, false] {
                // Only the second page's first byte was written.
                let units = written_pages(&[(page, page + 1)], parts, start, step as u64, count);
                assert_eq!(units.len(), 1);
                assert_eq!((units[0].from, units[0].to), (start, start + step));
                assert!(units[0].crossing, "the record crosses the page");
                assert_eq!(units[0].page, page - PAGE);
                // The round reads slot 0, whole: its first and last records.
                let slots = changed_slots(units[0].from, units[0].to, start, step as u64, count);
                assert_eq!(slots, 0..1, "the record across the page is slot 0");
                assert_eq!(start + (slots.end * step as u64) as usize, units[0].to);
                // A write inside a record that lies on its page is read as
                // before: one entry, one record, no crossing.
                let inside = written_pages(&[(page + 1, page + 2)], parts, page, step as u64, count);
                assert_eq!(inside.len(), 1);
                assert_eq!((inside[0].from, inside[0].to), (page, page + step));
                assert!(!inside[0].crossing, "the record lies on the page");
            }
        }
    }

    /// Written ranges become runs of whole records, each record touched in
    /// exactly one entry, none across a watch page unless it is that one
    /// record (Darner PR #163's test, over `written_pages`).
    #[cfg(windows)]
    #[test]
    fn written_pages_cover_only_touched_records_once() {
        use crate::watch::PAGE;
        let page = 0x20_0000usize;
        for step in [16usize, 32] {
            for offset in [0usize, 1, 8, step - 1] {
                let start = page - offset;
                let count = page / step + 3;
                let end = start + count * step;
                let dirty = vec![
                    (end - 1, end + 1),
                    (start + 1, start + 2),
                    (start + 5, start + 8),
                    (2 * page - 1, 2 * page + 1),
                    // Overlapping ranges: the records they share come once.
                    ((page - 8).max(start), page + 2),
                    (page, page + 1),
                ];
                let expected: Vec<_> = (0..count)
                    .filter(|&i| {
                        let (a, b) = (start + i * step, start + (i + 1) * step);
                        dirty.iter().any(|&(from, to)| from < b && a < to)
                    })
                    .collect();
                let mut seen = Vec::new();
                for unit in written_pages(&dirty, true, start, step as u64, count as u32) {
                    assert_eq!(((unit.from - start) % step, (unit.to - start) % step), (0, 0));
                    assert!(
                        unit.from / PAGE == (unit.to - 1) / PAGE || unit.to - unit.from == step,
                        "an entry across a page is one record"
                    );
                    assert_eq!(unit.crossing, unit.from / PAGE != (unit.to - 1) / PAGE);
                    seen.extend((unit.from - start) / step..(unit.to - start) / step);
                }
                assert_eq!(seen, expected, "records touched once, none missed ({step} bytes, {offset} before a page)");
            }
        }
    }

    /// A sampler written as bytes across a watch page's boundary (eight bytes
    /// each side) is mirrored at the next sync, and its neighbour is not
    /// (Darner PR #163: before, it was left to the first page and never made).
    /// It needs a host GPU; without one it says it was skipped.
    #[cfg(windows)]
    #[test]
    fn a_record_across_two_watch_pages_is_mirrored() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        const MEM_WRITE_WATCH: u32 = 0x20_0000;
        let page = crate::watch::PAGE;
        let memory = unsafe {
            VirtualAlloc(std::ptr::null(), 2 * page, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        };
        assert!(!memory.is_null());
        // SAFETY: inside the two pages just allocated.
        let at = unsafe { memory.cast::<u8>().add(page - 8) };
        let desc = HeapDesc { kind: SAMPLERS, count: 2, flags: SHADER_VISIBLE, nodes: 1 };
        let placement = Placement { address: at as u64, size: 32 };
        let mut h: This = std::ptr::null();
        assert_eq!(create(desc, placement, &mut h), S_OK);
        if let Some(host) = heap(h).host() {
            let mut source = [0u64; 2];
            let sampler = [21, 3, 3, 3, 0, 1, 0, 0, 0, 0, 0, 0x7f7f_ffff, 0];
            create_sampler(std::ptr::null(), &sampler, source.as_mut_ptr() as u64);
            // SAFETY: the heap's slot 0 and the source both hold 16 bytes.
            unsafe { std::ptr::copy_nonoverlapping(source.as_ptr().cast::<u8>(), at, 16) };
            assert!(!host.made(0));
            sync_heaps();
            assert_eq!((host.made(0), host.made(1)), (true, false), "the record across both pages, once");
        } else {
            eprintln!("skipped: no hardware heap here");
        }
        slot::<extern "system" fn(This) -> u32>(h, 0x10)(h);
        // SAFETY: this allocation belongs to the test.
        unsafe { VirtualFree(memory, 0, MEM_RELEASE) };
    }

    /// From the journal to the ranges a round reads: a page written in one
    /// 4 KiB part of it is read in that part, not in its 64 KiB
    /// (`VICTORY_HEAP_PARTS=1`), and in the whole page as before without it.
    #[cfg(windows)]
    #[test]
    fn a_round_reads_the_parts_the_journal_found() {
        use crate::watch::{KERNEL_PAGE as PART, PAGE};
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        const MEM_WRITE_WATCH: u32 = 0x20_0000;
        // SAFETY: a fresh write-watched allocation, freed at the end.
        let p = unsafe {
            VirtualAlloc(std::ptr::null(), 2 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        } as usize;
        assert_ne!(p, 0);
        let write = |at: usize| {
            // SAFETY: committed pages of ours.
            unsafe { ((p + at) as *mut u8).write_volatile(1) }
        };
        let tracked = crate::watch::track(p, 2 * PAGE, false).expect("watched");
        // The first take is what the journal knew of the address before.
        write(5);
        write(PAGE + 5);
        assert!(!tracked.take(p, p + 2 * PAGE).is_empty());
        // Now a record's worth of two parts of the first page, apart, and one
        // of the second: what a round reads is those parts.
        write(5);
        write(15 * PART + 7);
        write(PAGE);
        let taken = tracked.take(p, p + 2 * PAGE);
        let count = (2 * PAGE / 32) as u32;
        let units = written_pages(&taken, true, p, 32, count);
        let read: Vec<(usize, usize)> = units
            .iter()
            .flat_map(|unit| {
                part_runs(unit.parts).into_iter().map(move |(first, past)| {
                    ((unit.page + first * PART).max(unit.from), (unit.page + past * PART).min(unit.to))
                })
            })
            .collect();
        // (The journal's ranges are cut to the page here, not before.)
        assert_eq!(read, [(p, p + PART), (p + 15 * PART, p + PAGE), (p + PAGE, p + PAGE + PART)]);
        // Without the switch the same bytes of the page, every part marked:
        // what the round read before.
        let whole = written_pages(&taken, false, p, 32, count);
        assert_eq!(
            whole.iter().map(|unit| unit.to - unit.from).sum::<usize>(),
            taken.iter().map(|&(from, to)| to - from).sum::<usize>()
        );
        assert!(whole.iter().all(|unit| unit.parts == u16::MAX));
        // SAFETY: our allocation.
        unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
    }

    #[test]
    fn views_survive_copies() {
        let null = std::ptr::null();
        let mut heap = vec![0u64; 4 * 8]; // four 32-byte slots
        let at = |i: usize| heap.as_ptr() as u64 + 32 * i as u64;
        let (s0, s1, s2, s3) = (at(0), at(1), at(2), at(3));
        create_cbv(null, &[0x1000, 1, 256, 0], s0);
        assert_eq!(view(s0), Some(View::Constant(0x1_0000_1000, 256)));
        create_srv(null, null, std::ptr::null(), s1);
        assert_eq!(view(s1), Some(View::Shader(0, None)));
        // The same view twice is one entry.
        create_srv(null, null, std::ptr::null(), s2);
        // SAFETY: both slots are in `heap`.
        assert_eq!(unsafe { *(s1 as *const [u32; 3]) }, unsafe {
            *(s2 as *const [u32; 3])
        });
        // Two ranges of one into one range of two.
        let (dst, dst_n, src, src_n) = ([s2], [2u32], [s0, s1], [1u32, 1]);
        copy(
            null,
            1,
            dst.as_ptr(),
            dst_n.as_ptr(),
            2,
            src.as_ptr(),
            src_n.as_ptr(),
            0,
        );
        assert_eq!(view(s2), view(s0));
        assert_eq!(view(s3), view(s1));
        assert_eq!(view(at(0) + 8), None);
        heap[0] = 0;
    }

    /// Constant buffer views are named whole in their records: any address
    /// a program can have, any size below 16 KiB, multiples of 256 bytes
    /// up to 4 MiB; what does not fit says so.
    #[test]
    fn constant_views_fit_their_records() {
        let top = (1u64 << CONSTANT_ADDRESS_BITS) - 1;
        for address in [0u64, 0x100, 0x2602_0000, 0xd_6b60_0000, 0x7ffd_a34f_0000, top] {
            for size in [0u32, 1, 255, 256, 4000, (1 << 14) - 1, 1 << 14, 65536, (1 << 22) - 256] {
                let [i, generation] = constant_words(address, size).expect("fits");
                assert_eq!(generation >> KIND_SHIFT, CONSTANT);
                assert_eq!(view_at(i, generation), Some(View::Constant(address, size)), "{address:#x} {size}");
            }
        }
        assert_eq!(constant_words(top + 1, 256), None, "an address past 47 bits");
        assert_eq!(constant_words(0x1000, (1 << 14) + 1), None, "16 KiB or more, no multiple of 256");
        assert_eq!(constant_words(0x1000, 1 << 22), None, "4 MiB");
        // Different views never share their words.
        assert_ne!(constant_words(0x1000, 256), constant_words(0x1000, 512));
        assert_ne!(constant_words(0x1000, 256), constant_words(0x1100, 256));
        assert_ne!(constant_words(0x1000, 1 << 14), constant_words(0x1000, 64));
    }

    /// The leak of run 65: a title that writes constant buffer views and
    /// views of placed memory at ever new addresses adds nothing to the
    /// table; one shape stands for all the placed views alike.
    #[test]
    fn views_at_new_addresses_add_no_entries() {
        // Both shape tables answer, and answer alike, either way.
        for (n, on) in [false, true].into_iter().enumerate() {
            with_view_fx(on, || views_add_no_entries(n as u32));
        }
    }

    /// Runs `f` with [`view_fx`] answering `on` on this test's thread.
    fn with_view_fx(on: bool, f: impl FnOnce()) {
        let before = VIEW_FX_HERE.get();
        VIEW_FX_HERE.set(Some(on));
        f();
        VIEW_FX_HERE.set(before);
    }

    fn views_add_no_entries(offset: u32) {
        if !inline() {
            return;
        }
        let null = std::ptr::null();
        let slots = [0u64; 4];
        let at = slots.as_ptr() as u64;
        // A resource description and a view no other test uses.
        let resource: [u32; 14] = std::array::from_fn(|k| 0x5ee0_0000 + k as u32 + offset);
        let mut desc: [u32; 16] = std::array::from_fn(|k| 0x7a70_0000 + k as u32);
        let mine = |v: &View| match v {
            View::Constant(address, _) => (0x6_0000_0000..0x6_1000_0000).contains(address),
            View::Placed(_, r, _) => *r == resource,
            _ => false,
        };
        let entries = || views_read().list.iter().filter(|(v, _)| mine(v)).count();
        let shapes = || shapes_read().shapes.iter().filter(|s| s.1 == resource).count();
        for n in 0..20_000u64 {
            let address = 0x6_0000_0000 + n * 0x100;
            create_cbv(null, &[address as u32, (address >> 32) as u32, 512, 0], at);
            assert_eq!(view(at), Some(View::Constant(address, 512)));
            let placed = 0xd_4940_0000 + n * 0x1_0000;
            (desc[10], desc[11]) = (placed as u32, (placed >> 32) as u32);
            create_placed_srv(null, &resource, &desc, at);
            assert_eq!(view(at), Some(View::Placed(false, resource, desc)));
        }
        assert_eq!(entries(), 0, "no table entries");
        assert_eq!(shapes(), 1, "one shape for 20,000 placed views");
        // The same shape, unordered: another shape.
        create_placed_uav(null, &resource, &desc, at);
        assert_eq!(view(at), Some(View::Placed(true, resource, desc)));
        assert_eq!(shapes(), 2);
        // Placed memory past 1 TiB (not title memory) is a table entry.
        (desc[10], desc[11]) = (0, 0x100);
        create_placed_srv(null, &resource, &desc, at);
        assert_eq!(view(at), Some(View::Placed(false, resource, desc)));
        assert_eq!(entries(), 1);
        // A record's words are the same for the same view (the host knows
        // a slot's view by them), and differ with the address.
        // SAFETY: both handles are slots of 32 bytes above.
        let words = |handle: u64| unsafe { *(handle as *const [u32; 3]) };
        let other = [0u64; 4];
        create_cbv(null, &[0x40, 6, 512, 0], at);
        create_cbv(null, &[0x40, 6, 512, 0], other.as_ptr() as u64);
        assert_eq!(words(at), words(other.as_ptr() as u64));
        create_cbv(null, &[0x140, 6, 512, 0], other.as_ptr() as u64);
        assert_ne!(words(at), words(other.as_ptr() as u64));
    }

    /// A null CBV description overwrites the slot (D3D12 null CBV), so a
    /// later read does not see the previous view.
    #[test]
    fn null_cbv_clears_a_stale_view() {
        let null = std::ptr::null();
        let slots = [0u64; 2 * 4];
        let a = slots.as_ptr() as u64;
        create_cbv(null, &[0x1000, 1, 256, 0], a);
        assert_eq!(view(a), Some(View::Constant(0x1_0000_1000, 256)));
        create_cbv(null, std::ptr::null(), a);
        assert_eq!(view(a), Some(View::Constant(0, 0)));
        create_srv(null, null, std::ptr::null(), a);
        assert_eq!(view(a), Some(View::Shader(0, None)));
        create_cbv(null, std::ptr::null(), a);
        assert_eq!(view(a), Some(View::Constant(0, 0)));
    }

    /// A released resource's views go stale; the same view of a new
    /// resource at the same address is a new record.
    #[test]
    fn views_die_with_their_resource() {
        // The early read check of port 666 finds it: the view still goes.
        for (n, on) in [false, true].into_iter().enumerate() {
            with_view_fx(on, || views_die_once(0x7777_0000usize + 0x10 * n));
        }
    }

    fn views_die_once(resource: usize) {
        let null = std::ptr::null();
        let slots = [0u64; 2 * 4];
        let (a, b) = (slots.as_ptr() as u64, slots.as_ptr() as u64 + 32);
        let resource = resource as This;
        create_srv(null, resource, std::ptr::null(), a);
        assert_eq!(view(a), Some(View::Shader(resource as usize, None)));
        forget(resource as usize);
        assert_eq!(view(a), None, "stale after release");
        create_srv(null, resource, std::ptr::null(), b);
        assert_eq!(view(b), Some(View::Shader(resource as usize, None)));
        // SAFETY: both slots are in `slots`.
        let (old, new) = unsafe { (*(a as *const [u32; 3]), *(b as *const [u32; 3])) };
        assert_ne!(old, new, "a new generation");
    }

    /// Both shape tables number the shapes alike, so a record made with
    /// `VICTORY_VIEW_FX` on reads the same view with it off and back.
    #[test]
    fn shape_tables_number_alike() {
        let null = std::ptr::null();
        let slots = [0u64; 4];
        let at = slots.as_ptr() as u64;
        let resource: [u32; 14] = std::array::from_fn(|k| 0x5150_0000 + k as u32);
        let mut desc: [u32; 16] = std::array::from_fn(|k| 0x6160_0000 + k as u32);
        let mut descs = Vec::new();
        for n in 0..40u32 {
            desc[0] = n; // a distinct shape each time
            desc[1] = n % 3;
            let placed = 0xd_4940_0000 + u64::from(n) * 0x1_0000;
            (desc[10], desc[11]) = (placed as u32, (placed >> 32) as u32);
            create_placed_srv(null, &resource, &desc, at);
            assert_eq!(view(at), Some(View::Placed(false, resource, desc)));
            descs.push((shape_of(false, &resource, &desc).0, desc));
        }
        for (shape, desc) in &descs {
            // Read the two tables one at a time: taking both at once is what
            // a writer does in turn, and nesting them could deadlock.
            let old = views_read().shape_index.get(shape).copied();
            let new = shapes_read().shape_index.get(shape).copied();
            assert_eq!(old, Some(new.expect("a shape in the new table")), "the same number in both");
            let (_, address) = shape_of(false, &resource, desc);
            let words = placed_words(new.unwrap(), address);
            assert_eq!(view_at(words[0], words[1]), Some(View::Placed(false, resource, *desc)));
            with_view_fx(false, || {
                assert_eq!(view_at(words[0], words[1]), Some(View::Placed(false, resource, *desc)))
            });
            with_view_fx(true, || {
                assert_eq!(view_at(words[0], words[1]), Some(View::Placed(false, resource, *desc)))
            });
        }
        // Every shape of both tables is numbered alike, as far as the two
        // tables are read one after another.
        let all = {
            let views = views_read();
            views
                .shapes
                .iter()
                .enumerate()
                .filter(|(_, s)| s.1[0] == resource[0])
                .map(|(i, s)| (i as u32, *s))
                .collect::<Vec<_>>()
        };
        for (i, shape) in all {
            assert_eq!(views_read().shape_index.get(&shape).copied(), Some(i));
            assert_eq!(shapes_read().shape_index.get(&shape).copied(), Some(i));
            assert_eq!(shapes_read().shapes[i as usize], shape);
        }
    }

    /// `forget` of a resource with no views returns on a read lock, so it
    /// never stalls the recording threads (renderer port 666).
    #[test]
    fn forget_of_an_unknown_resource_takes_no_write_lock() {
        let (tx, rx) = std::sync::mpsc::channel();
        let held = views_read(); // a write lock would wait for this
        let forgetting = std::thread::spawn(move || {
            VIEW_FX_HERE.set(Some(true));
            forget(0x6666_0000usize);
            let _ = tx.send(());
        });
        let done = rx.recv_timeout(std::time::Duration::from_secs(30));
        drop(held);
        assert!(done.is_ok(), "forget took a write lock for an unknown resource");
        forgetting.join().expect("the forgetting thread");
    }

    /// The title places its shader-visible heap in its own memory
    /// and checks that the heap starts there.
    #[test]
    fn placed_heaps_start_at_the_title_memory() {
        let mut memory = vec![0u8; 64 * 32];
        let address = memory.as_mut_ptr() as u64;
        let desc = HeapDesc {
            kind: 0,
            count: 64,
            flags: 1,
            nodes: 1,
        };
        let mut h = std::ptr::null();
        assert_eq!(
            create(
                desc,
                Placement {
                    address,
                    size: 64 * 32
                },
                &mut h
            ),
            S_OK
        );
        assert_eq!(slot::<extern "system" fn(This) -> u64>(h, 0x48)(h), address);
        assert_eq!(slot::<extern "system" fn(This) -> u64>(h, 0x50)(h), address);
        // A size that does not match the count is not a placement.
        assert_eq!(create(desc, Placement { address, size: 7 }, &mut h), S_OK);
        assert_ne!(slot::<extern "system" fn(This) -> u64>(h, 0x48)(h), address);
    }
}
