//! `VICTORY_DMA_UP`: the card copies title memory up to its host copies
//! itself, out of the title's own pages, instead of the CPU reading them into
//! a staging buffer first.
//!
//! A copy of a title buffer in the card's own memory (`crate::shadow`,
//! `VICTORY_CARD_BUFFERS`) has two sides: the CPU's, a buffer in the PC's
//! memory that refresh reads title memory into ([`Shadow::take`]), and the
//! card's, which `Host::card_before` fills from the ranges that changed in
//! the CPU's side. With this switch, a copy whose title pages can be opened
//! as a buffer of the card (a host heap over them, as `crate::inplace` and
//! `crate::port` do for memory read in place) no longer reads them on the
//! CPU: a refresh only notes the ranges the write watch found written, and
//! `Host::card_before` copies those from the opened buffer into the card's
//! side (`CopyBufferRegion`) beside its other sends.
//!
//! What a copy needs to be taken:
//!
//! - a card side (`Shadow::card`), or there is nothing to copy into;
//! - no shader write ever declared (`Shadow::written`): what shaders wrote
//!   is fetched back, compared and landed through the CPU's side, which is
//!   not current while the title's pages are copied from directly; a write
//!   declared later closes the opening (`Shadow::dma_off` brings the CPU's
//!   side up to date first);
//! - not a window outside buffers, and not one read by address
//!   (`Shadow::changes_only`), whose sends are the dwords the title changed;
//! - title memory that is private committed whole, or one run of a section
//!   the runtime showed a view of. A section is opened through a view of
//!   ours, as renderer port 1 does (`crate::port`): the title is then free
//!   to unmap, decommit or protect its own views, which a heap opened on
//!   them would not let it do. The opening is made under
//!   `crate::watch::title_memory_reading`, and it goes when the runtime lets
//!   the section go (`crate::shadow::dma_section_gone`);
//! - its start and length on a dword: `CopyBufferRegion` takes no other, and
//!   its refusal is returned by nothing.
//!
//! What it assumes: the pages stay what they were while the opening stands,
//! or the runtime tells the layer before they do (`title_memory_freed`,
//! `title_memory_allocated`, `title_memory_remapped`); then the opening is
//! let go and the copy goes back to the CPU's path, one line in the log.
//!
//! What it costs: the pages opened are locked into the PC's memory while the
//! opening stands (as `crate::inplace`'s are), so a byte of title memory is
//! in the working set twice. `VICTORY_DMA_UP_MB` (512) is the most opened at
//! once, and `VICTORY_DMA_UP_MIN_KB` (1024) the shortest copy taken.
//!
//! What it does not change: what the title does with the memory, the copies'
//! bookkeeping, the compare of shader writes, and the CPU's path of a copy
//! not taken. With the switch off, nothing is asked, opened or counted.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use windows::Win32::Graphics::Direct3D12::{ID3D12Heap, ID3D12Resource};
use windows_sys::Win32::System::Memory as mem;

/// The unit a heap is opened on, and the block the coalescing looks at.
const K64: u64 = 64 << 10;

/// The share of a 64 KiB block a refresh copies whole: from one eighth the
/// block goes as one command, below it only the written 4 KiB parts do.
const DENSITY: usize = 8;

/// Whether the switch is on (`VICTORY_DMA_UP=1`; unset or anything else:
/// off, everything as before).
pub(crate) fn up() -> bool {
    #[cfg(test)]
    if let Some(on) = UP_HERE.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_DMA_UP").is_some_and(|v| v == "1"))
}

#[cfg(test)]
thread_local! {
    /// For a test's thread alone: [`up`].
    pub(crate) static UP_HERE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// The most title memory opened at once, in bytes (`VICTORY_DMA_UP_MB`,
/// 512): the pages are locked into the PC's memory while the opening stands.
fn most() -> u64 {
    static MOST: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MOST.get_or_init(|| {
        std::env::var("VICTORY_DMA_UP_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(512) << 20
    })
}

/// The shortest copy taken, in bytes (`VICTORY_DMA_UP_MIN_KB`, 1024): the
/// opening costs a heap, and a small copy's pages change too little to be
/// worth one.
fn least() -> u64 {
    static LEAST: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *LEAST.get_or_init(|| {
        std::env::var("VICTORY_DMA_UP_MIN_KB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(1024) << 10
    })
}

/// Whether a copy of `len` bytes at title address `start` may be taken: the
/// switch is on, the copy ends up in the card's memory, no shader was
/// declared to write it, it is a title buffer's own copy (not a window read
/// by address), it is long enough, and both its start and its length are on
/// a dword: `CopyBufferRegion` takes no other.
pub(crate) fn wanted(start: u64, len: usize, written: bool, changes_only: bool, window: bool, in_place: bool) -> bool {
    up() && start.is_multiple_of(4)
        && len.is_multiple_of(4)
        && !written
        && !changes_only
        && !window
        && !in_place
        && (len as u64) >= least()
        && !crate::host::upcheck::on()
}

/// A buffer of the card over title memory, which the card copies out of.
pub(crate) struct Source {
    /// The buffer, placed over the title's pages.
    pub(crate) buffer: ID3D12Resource,
    /// The heap it is placed in, opened on the title's pages or on a view of
    /// ours of their section. Kept alive with the buffer.
    _heap: ID3D12Heap,
    /// Bytes from the buffer's first byte (a 64 KiB line) to the copy's.
    pub(crate) bias: u64,
    /// The bytes opened: the copy's rounded up to 64 KiB lines.
    pub(crate) bytes: u64,
    /// The section our view is of, when the opening is over one
    /// ([`crate::inplace::beside`]): the copy goes when the runtime lets the
    /// section go ([`crate::shadow::dma_section_gone`]).
    pub(crate) section: Option<usize>,
}

impl Drop for Source {
    fn drop(&mut self) {
        PINNED.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

/// Title memory opened at once, in bytes.
static PINNED: AtomicU64 = AtomicU64::new(0);

/// Microseconds spent in [`crate::shadow::Shadow::dma_off`] since the start,
/// on the threads the runtime's notices come by: what closing an opening
/// costs the title's own threads. Read by [`line`].
static OFF_US: AtomicU64 = AtomicU64::new(0);

/// Since the last frame line: copy commands written for opened memory, their
/// bytes, and the microseconds the thread spent writing them. Since the
/// start: copies opened and their bytes, copies let go, reasons an opening
/// was turned down.
static STATS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// A copying opening was made for a copy.
pub(crate) fn attached(bytes: u64) {
    STATS[3].fetch_add(1, Ordering::Relaxed);
    STATS[4].fetch_add(bytes, Ordering::Relaxed);
}

/// A copying opening was let go (`Source::drop` takes its bytes off [`PINNED`]).
pub(crate) fn released() {
    STATS[6].fetch_add(1, Ordering::Relaxed);
}

/// A closing took `took` on the thread the runtime's notice came by
/// ([`crate::shadow::Shadow::dma_off`]).
pub(crate) fn off_took(took: Duration) {
    OFF_US.fetch_add(took.as_micros() as u64, Ordering::Relaxed);
}

/// A reason an opening was not made, for the one line the log gets.
pub(crate) fn refused(start: u64, len: u64, why: &str) {
    let n = STATS[5].fetch_add(1, Ordering::Relaxed) + 1;
    // One line: a run has thousands of copies, and the same reason for all.
    if n <= 4 {
        tracing::info!(
            start = format_args!("{start:#x}"),
            len,
            why,
            "VICTORY_DMA_UP: title memory not opened for the card to copy out of; the copy stays on the CPU's path"
        );
    }
}

/// Commands were written for `bytes` of title memory, in `took` on the
/// thread that wrote them.
pub(crate) fn recorded(commands: u64, bytes: u64, took: Duration) {
    STATS[0].fetch_add(commands, Ordering::Relaxed);
    STATS[1].fetch_add(bytes, Ordering::Relaxed);
    STATS[2].fetch_add(took.as_micros() as u64, Ordering::Relaxed);
}

/// A card copy's ranges would not be a dword-aligned `CopyBufferRegion`
/// (the start or a length off a dword, which the call refuses with
/// `E_INVALIDARG` and nothing else says): the copy goes back to the CPU's
/// path, one line the first times.
pub(crate) fn misaligned(start: u64, len: u64, bias: u64) {
    static SAID: AtomicU64 = AtomicU64::new(0);
    let n = SAID.fetch_add(1, Ordering::Relaxed) + 1;
    if n <= 4 {
        tracing::warn!(
            start = format_args!("{start:#x}"),
            len,
            bias,
            "VICTORY_DMA_UP: a card copy's start, length or command offsets are not on a dword; the copy goes back to the CPU's path"
        );
    }
}

/// The line of what the switch did, every frame line while it is on.
pub(crate) fn line(_frames: f64) {
    if !up() {
        return;
    }
    let [commands, bytes, us] = [0, 1, 2].map(|i| STATS[i].swap(0, Ordering::Relaxed));
    let [copies, opened, refused, released] = [3, 4, 5, 6].map(|i| STATS[i].load(Ordering::Relaxed));
    let off_ms = OFF_US.load(Ordering::Relaxed) as f64 / 1e3;
    tracing::info!(
        "title memory copied up by the card (VICTORY_DMA_UP=1): {} copies {} MB opened from the title's own pages ({} let go in {:.1} ms on the hook threads, {} left on the CPU's path since the start); per frame: {} copy commands, {} MB, {} us of the thread writing them",
        copies,
        opened >> 20,
        released,
        off_ms,
        refused,
        commands,
        bytes >> 20,
        us
    );
}

/// Opens title memory `[start, start + len)` as a buffer of the card, if the
/// switch is on: a heap over a view of ours of its section when it is one
/// run of one, else over the private memory itself. `Err` says why not, for
/// the one line the log gets. The caller holds
/// `crate::watch::title_memory_reading`, as `inplace::beside` wants.
pub(crate) fn open(start: u64, len: u64) -> Result<Source, &'static str> {
    // `CopyBufferRegion` takes no offset or length off a dword: the copy's
    // start decides every source offset (`bias + a`), so it must be one.
    if !start.is_multiple_of(4) || !len.is_multiple_of(4) {
        return Err("its start or length is not on a dword");
    }
    let Some(host) = crate::host::host() else {
        return Err("no host device");
    };
    let device = &host.device;
    let at = start & !(K64 - 1);
    let bytes = (start + len.max(1)).next_multiple_of(K64) - at;
    if PINNED.load(Ordering::Relaxed).saturating_add(bytes) > most() {
        return Err("over VICTORY_DMA_UP_MB");
    }
    // One run of a section the title showed a view of: a view of ours of the
    // same pages, as renderer port 1 does, so that the title keeps its own
    // views free to unmap, decommit or protect.
    let section = match crate::inplace::cover(at as usize, bytes as usize) {
        crate::inplace::Cover::Run(section, _) => Some(section),
        _ => None,
    };
    if let Some(view) = crate::inplace::beside(at as usize, bytes as usize) {
        if !pages_committed(view as usize, bytes as usize) {
            return Err("the pages of the section are not committed");
        }
        // SAFETY: a view of ours of a section the title has; the runtime
        // keeps the section open while a view of it is there.
        let heap = crate::inplace::open(device, crate::inplace::From::Part(view as usize, bytes as usize))
            .map_err(|_| "the host refused the view's pages")?;
        let buffer = crate::inplace::place(device, &heap, 0, bytes).map_err(|_| "no buffer placed over the view")?;
        if !reserve(bytes) {
            return Err("over VICTORY_DMA_UP_MB");
        }
        return Ok(Source { buffer, _heap: heap, bias: start - at, bytes, section });
    }
    // Private memory committed whole: a heap over the title's own pages.
    if !crate::inplace::private_whole(at as usize, bytes as usize) {
        return Err("not private memory committed whole, nor one run of a section");
    }
    let heap = crate::inplace::open(device, crate::inplace::From::Part(at as usize, bytes as usize))
        .map_err(|_| "the host refused the pages")?;
    let buffer = crate::inplace::place(device, &heap, 0, bytes).map_err(|_| "no buffer placed over the pages")?;
    if !reserve(bytes) {
        return Err("over VICTORY_DMA_UP_MB");
    }
    Ok(Source { buffer, _heap: heap, bias: start - at, bytes, section: None })
}

/// Keeps `bytes` of [`PINNED`] for an opening about to be made: `false`
/// when it would go over [`most`]. A compare-exchange, so that two threads
/// opening at once cannot both pass the line.
fn reserve(bytes: u64) -> bool {
    let mut pinned = PINNED.load(Ordering::Relaxed);
    loop {
        if pinned.saturating_add(bytes) > most() {
            return false;
        }
        match PINNED.compare_exchange_weak(pinned, pinned + bytes, Ordering::AcqRel, Ordering::Relaxed) {
            Ok(_) => return true,
            Err(now) => pinned = now,
        }
    }
}

/// Whether every page of `[at, at + len)` is committed, as a heap over a
/// view needs (renderer port 1's own check).
fn pages_committed(at: usize, len: usize) -> bool {
    let mut here = at;
    while here < at + len {
        // SAFETY: plain data filled in by the query.
        let mut info: mem::MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        if unsafe { mem::VirtualQuery(here as *const _, &mut info, size_of_val(&info)) } == 0 || info.State != mem::MEM_COMMIT {
            return false;
        }
        here = (info.BaseAddress as usize).saturating_add(info.RegionSize);
    }
    true
}

/// The copy commands a refresh of `dirty` (offset ranges inside a copy of
/// `len` bytes of title memory at `start`) writes: a 64 KiB block of title
/// memory whose written share is at least one eighth ([`DENSITY`]) whole,
/// otherwise only its written 4 KiB parts, rounded out to dwords and kept
/// inside the card's side (`cap` bytes, the copy's length rounded to its
/// allocation).
pub(crate) fn coalesce(start: u64, len: usize, cap: usize, dirty: &[(usize, usize)]) -> Vec<(usize, usize)> {
    debug_assert!(start.is_multiple_of(4), "a copy whose start is off a dword goes by the CPU");
    let len = len.min(cap);
    let mut merged: Vec<(usize, usize)> = Vec::new();
    let mut sorted: Vec<(usize, usize)> = dirty.iter().copied().filter(|&(a, b)| a < b).map(|(a, b)| (a.min(len), b.min(len))).collect();
    sorted.sort_unstable();
    for (a, b) in sorted {
        if a >= b {
            continue;
        }
        match merged.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => merged.push((a, b)),
        }
    }
    let mut out: Vec<(usize, usize)> = Vec::new();
    let mut at = 0usize;
    while at < len {
        // The block of title memory `at` lies in, in the copy's offsets.
        let block = ((start + at as u64) / K64) * K64;
        let lo = block.saturating_sub(start) as usize;
        let hi = ((block + K64 - start) as usize).min(len);
        if hi <= at {
            // (A copy that does not begin on a 64 KiB line: the block's part
            // in it starts at 0 and the next block follows.)
            at += 1;
            continue;
        }
        let first = merged.partition_point(|r| r.1 <= lo);
        let pieces: Vec<(usize, usize)> = merged[first..]
            .iter()
            .take_while(|r| r.0 < hi)
            .map(|&(a, b)| (a.max(lo), b.min(hi)))
            .filter(|&(a, b)| a < b)
            .collect();
        let written: usize = pieces.iter().map(|&(a, b)| b - a).sum();
        if written * DENSITY >= hi - lo {
            // (A part of a block shorter than a dword, at the copy's end,
            // rounds out within the card's side too.)
            let hi = ((hi + 3) & !3).min(cap & !3);
            if lo < hi {
                push(&mut out, lo, hi);
            }
        } else {
            for (a, b) in pieces {
                // A dword at a time: `CopyBufferRegion` wants both ends on
                // one, and the card's side has room for the rounded tail.
                let a = a & !3;
                let b = ((b + 3) & !3).min(cap & !3);
                if a < b {
                    push(&mut out, a, b);
                }
            }
        }
        at = hi;
    }
    debug_assert!(out.iter().all(|&(a, b)| a.is_multiple_of(4) && b.is_multiple_of(4)), "CopyBufferRegion takes dwords only");
    out
}

/// [`coalesce`]'s output: `(a, b)` appended, joined where it touches.
fn push(out: &mut Vec<(usize, usize)>, a: usize, b: usize) {
    match out.last_mut() {
        Some(last) if a <= last.1 => last.1 = last.1.max(b),
        _ => out.push((a, b)),
    }
}

#[cfg(test)]
mod tests {
    use super::{coalesce, up, UP_HERE};

    const K64: usize = 64 << 10;

    /// A block with a written share of one eighth goes whole; below that,
    /// only its written 4 KiB parts do; the ends are rounded out to dwords,
    /// and nothing goes past the card's side.
    #[test]
    fn a_block_goes_whole_at_an_eighth_and_by_parts_below() {
        let start = 0x1_0000u64;
        let page = K64;
        let eighth = page / 8;
        let whole = coalesce(start, 3 * page, 3 * page, &[(0x1000, 0x1000 + eighth)]);
        assert_eq!(whole, vec![(0, page)], "an eighth of the first block: the block whole");
        let part = coalesce(start, 3 * page, 3 * page, &[(0x1000, 0x1000 + eighth - 4)]);
        assert_eq!(part, vec![(0x1000, 0x1000 + eighth - 4)], "one dword short of an eighth: the part alone");
        let parts = coalesce(start, 3 * page, 3 * page, &[(0x2000, 0x3000), (page + 0x100, page + 0x180)]);
        assert_eq!(parts, vec![(0x2000, 0x3000), (page + 0x100, page + 0x180)]);
        // Rounded out to dwords, and a tail past the copy cut at its side
        // (the card's side is the copy's length rounded to its allocation).
        let tail = coalesce(start, page + 3, page + 4, &[(page - 5, page + 3)]);
        assert_eq!(tail, vec![(page - 8, page + 4)]);
        let cut = coalesce(start, page + 1, page + 4, &[(page - 5, page + 1)]);
        assert_eq!(cut, vec![(page - 8, page + 4)], "the card's side has the rounded tail");
    }

    /// A copy off the 64 KiB lines cuts its first and last blocks to itself;
    /// with its start on a dword, every command is.
    #[test]
    fn a_copy_off_the_lines_keeps_its_blocks_inside_it() {
        let start = 0x1_2344u64;
        let len = K64 + 0x400;
        let runs = coalesce(start, len, len, &[(0, 0x40), (len - 0x40, len)]);
        assert_eq!(runs, vec![(0, 0x40), (len - 0x40, len)]);
        assert!(runs.iter().all(|&(a, b)| a.is_multiple_of(4) && b.is_multiple_of(4)));
    }

    /// A start or a length off a dword is turned down before the host is
    /// asked: `CopyBufferRegion` takes no other, and nothing returns its
    /// refusal.
    #[test]
    fn a_copy_off_a_dword_is_turned_down() {
        let why = super::open(0x1_0001, 0x1000 << 10).err();
        assert_eq!(why, Some("its start or length is not on a dword"));
        let why = super::open(0x1_0000, (0x1000 << 10) + 1).err();
        assert_eq!(why, Some("its start or length is not on a dword"));
    }

    /// The switch is off unless asked for, and a test's thread can say
    /// otherwise without leaving it on for the others.
    #[test]
    fn the_switch_is_off_unless_asked_for() {
        let was = UP_HERE.get();
        UP_HERE.set(Some(true));
        assert!(up());
        UP_HERE.set(Some(false));
        assert!(!up());
        UP_HERE.set(was);
    }
}
