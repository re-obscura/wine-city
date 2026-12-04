//! The write-watch arena (`VICTORY_WATCH_ARENA=1`; off by default): the
//! title's `XMemVirtualAlloc` reservations with an address of the system's
//! choosing are cut from a few big reservations that were made once with
//! `MEM_RESERVE | MEM_WRITE_WATCH`.
//!
//! Why: the kernel's write watch (`GetWriteWatch`) is asked per
//! `AllocationBase`: a range that spans several write-watched reservations
//! cannot be answered in one call, and the fallback
//! (`kernel_written_by_reservation`) walks them one by one. A submission's
//! refresh ranges meet 800-odd reservation bases of the title's in gameplay,
//! so the frame makes 800-odd calls. Every reservation carved from one arena
//! shares the arena's `AllocationBase`, and a range across any of them is one
//! call again.
//!
//! What is carved: null-base requests only (a fixed address is not the
//! arena's to give), not placeholders (their physical-page views are copied
//! whole), and no larger than [`max_allotment`] (the title's two 16 GiB
//! heaps are few bases; a chunk around each would crowd the address space).
//! Anything else, or a request the arena cannot serve, goes to the system as
//! before: the arena is an optimisation, never a new failure.
//!
//! What is kept: a battle of the console's `Alignment` (2 MiB when asked, 64
//! KiB otherwise), `MEM_COMMIT` zeroing (an allotment is committed when it is
//! handed out, and a released one is decommitted so the next commit brings
//! zeroed pages), and `MEM_RELEASE`/`MEM_DECOMMIT` of a sub-range
//! (`XMemVirtualFree`'s and the title's `VirtualFree`, through `xmem`): a
//! release returns the allotment to the arena's free list, the arena stays.
//!
//! `VirtualQuery` of a sub-range answers with the arena (one `AllocationBase`
//! for all of its allotments), which is what the write watch wants; where the
//! rest of the runtime wants the allocation the title asked for,
//! `victory_gpu::title_arena` holds the sub-allotment's extent, and
//! `XMemVirtualQuery` answers the title with it.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::Mutex;

use windows_sys::Win32::System::Memory::{
    MEM_ADDRESS_REQUIREMENTS, MEM_COMMIT, MEM_DECOMMIT, MEM_EXTENDED_PARAMETER, MEM_RESERVE,
    MEMORY_BASIC_INFORMATION, MemExtendedParameterAddressRequirements, PAGE_NOACCESS, VirtualAlloc,
    VirtualAlloc2, VirtualFree, VirtualQuery,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

const MIB: usize = 1 << 20;
/// What `VirtualAlloc` hands out at least: every allotment is a whole number
/// of these, so no two share a page.
const GRANULARITY: usize = 64 << 10;
/// The host's write watching, not in windows-sys' memory module.
const MEM_WRITE_WATCH: u32 = 0x20_0000;
/// A reservation of the arena is 2 MiB aligned: an allotment that asks 2 MiB
/// pages keeps its alignment from the offset alone.
const ARENA_ALIGN: usize = 2 * MIB;
/// The first reservation of each class. Later ones are the same size, or the
/// request's, when a request is bigger.
const LOW_CHUNK: usize = 512 * MIB;
const HIGH_CHUNK: usize = 1024 * MIB;

/// One big write-watched reservation and what is carved from it.
struct Arena {
    base: usize,
    size: usize,
    /// Below 4 GiB (32-bit requests) or above (40-bit ones).
    low: bool,
    /// Everything below this offset was handed out at least once.
    bump: usize,
    /// Given back, by offset, in address order.
    free: Vec<(usize, usize)>,
    /// The allotments live, by offset.
    allots: BTreeMap<usize, usize>,
}

static ARENAS: Mutex<Vec<Arena>> = Mutex::new(Vec::new());

/// Whether the arena serves requests (`VICTORY_WATCH_ARENA=1`; off by
/// default, and then [`alloc`] answers `None` and nothing else here runs).
pub(super) fn enabled() -> bool {
    #[cfg(test)]
    {
        match TEST.with(std::cell::Cell::get) {
            1 => return true,
            2 => return false,
            _ => {}
        }
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WATCH_ARENA").is_some_and(|v| v == "1"))
}

// [`enabled`] for the tests: 1 forces it on, 2 off, 0 leaves it to the
// switch. Thread-local: the tests run beside one another.
#[cfg(test)]
thread_local! {
    static TEST: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

/// The largest reservation the arena takes (`VICTORY_WATCH_ARENA_MAX`, MiB;
/// 64 by default): a bigger one is a base of its own, not a crowd.
fn max_allotment() -> usize {
    static MAX: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *MAX.get_or_init(|| {
        let asked = std::env::var("VICTORY_WATCH_ARENA_MAX")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .map(|mib| mib.saturating_mul(MIB));
        asked
            .filter(|&bytes| bytes >= GRANULARITY)
            .unwrap_or(64 * MIB)
    })
}

fn align_up(at: usize, align: usize) -> usize {
    at.saturating_add(align - 1) & !(align - 1)
}

impl Arena {
    /// A fresh reservation of `size` bytes at an address the system picks
    /// inside the class's window, watched from the start.
    fn reserve(size: usize, low: bool) -> Option<Arena> {
        let (lowest, highest) = if low {
            (0usize, u32::MAX as usize)
        } else {
            (1 << 32, (1 << 40) - 1)
        };
        let mut requirements = MEM_ADDRESS_REQUIREMENTS {
            LowestStartingAddress: lowest as *mut c_void,
            HighestEndingAddress: highest as *mut c_void,
            Alignment: ARENA_ALIGN,
        };
        let mut parameter = MEM_EXTENDED_PARAMETER::default();
        parameter.Anonymous1._bitfield = MemExtendedParameterAddressRequirements as u64;
        parameter.Anonymous2.Pointer = (&raw mut requirements).cast();
        // SAFETY: the title's memory, asked for with no address of ours; the
        // parameter points at `requirements`, which outlives the call.
        let at = unsafe {
            VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null_mut(),
                size,
                MEM_RESERVE | MEM_WRITE_WATCH,
                PAGE_NOACCESS,
                &mut parameter,
                1,
            )
        };
        if at.is_null() {
            return None;
        }
        victory_gpu::title_arena::arena_reserved(at as usize, size);
        Some(Arena {
            base: at as usize,
            size,
            low,
            bump: 0,
            free: Vec::new(),
            allots: BTreeMap::new(),
        })
    }

    /// `size` bytes, `align`-aligned, out of the free list or the bump.
    fn carve(&mut self, size: usize, align: usize) -> Option<usize> {
        let align = align.max(GRANULARITY);
        for i in 0..self.free.len() {
            let (off, len) = self.free[i];
            let start = align_up(off, align);
            let Some(end) = start.checked_add(size) else {
                continue;
            };
            if end > off.saturating_add(len) {
                continue;
            }
            self.free.remove(i);
            if start > off {
                self.free.push((off, start - off));
            }
            if end < off + len {
                self.free.push((end, off + len - end));
            }
            self.free.sort_unstable();
            return Some(start);
        }
        let start = align_up(self.bump, align);
        let end = start.checked_add(size)?;
        if end > self.size {
            return None;
        }
        self.bump = end;
        Some(start)
    }

    /// `[off, off + size)` back to the free list, worth a whole allotment.
    fn give_back(&mut self, off: usize, size: usize) {
        self.free.push((off, size));
        self.free.sort_unstable();
        // Join neighbours: a free list of a few entries is what keeps the
        // arena from filling with crumbs.
        let mut merged: Vec<(usize, usize)> = Vec::with_capacity(self.free.len());
        for &(start, len) in &self.free {
            match merged.last_mut() {
                Some((_, last)) if *last == start => *last = start + len,
                _ => merged.push((start, len)),
            }
        }
        self.free = merged;
    }

    /// The allotment holding `at`, if any.
    fn allotment_at(&self, at: usize) -> Option<usize> {
        let off = at.checked_sub(self.base)?;
        if off >= self.size {
            return None;
        }
        self.allots
            .range(..=off)
            .next_back()
            .and_then(|(&start, &size)| (off >= start && off < start + size).then_some(start))
    }
}

/// A reservation of `size` bytes, `align`-aligned, `low` (below 4 GiB) or not,
/// committed with `protect` when `commit`: what `XMemVirtualAlloc` hands out,
/// or `None` (the caller asks the system as before).
pub(super) fn alloc(
    size: usize,
    align: usize,
    low: bool,
    commit: bool,
    protect: u32,
) -> Option<*mut c_void> {
    if !enabled() {
        return None;
    }
    let size = size.checked_next_multiple_of(GRANULARITY)?;
    if size == 0 || size > max_allotment() {
        return None;
    }
    let mut arenas = ARENAS.lock().unwrap_or_else(|e| e.into_inner());
    let mut home: Option<(usize, usize)> = None;
    for (i, arena) in arenas.iter_mut().enumerate() {
        if arena.low != low {
            continue;
        }
        if let Some(off) = arena.carve(size, align) {
            home = Some((i, off));
            break;
        }
    }
    let (i, off) = match home {
        Some(home) => home,
        None => {
            let chunk = if size <= LOW_CHUNK.min(HIGH_CHUNK) / 8 {
                if low { LOW_CHUNK } else { HIGH_CHUNK }
            } else {
                size
            };
            let mut fresh = Arena::reserve(chunk.next_multiple_of(ARENA_ALIGN), low)?;
            let off = fresh.carve(size, align)?;
            arenas.push(fresh);
            (arenas.len() - 1, off)
        }
    };
    let at = arenas[i].base + off;
    if commit {
        // SAFETY: an address inside our own reservation and a size inside it.
        let committed = unsafe { VirtualAlloc(at as *const c_void, size, MEM_COMMIT, protect) };
        if committed.is_null() {
            let arena = &mut arenas[i];
            arena.give_back(off, size);
            return None;
        }
    }
    arenas[i].allots.insert(off, size);
    victory_gpu::title_arena::carved(at, size);
    Some(at as *mut c_void)
}

/// [`enabled`] for the tests of the module above: on or off for this thread.
#[cfg(test)]
pub(crate) fn test_on(on: bool) {
    TEST.with(|v| v.set(if on { 1 } else { 0 }));
}

/// Whether `at` is inside an allotment of an arena.
pub(super) fn own(at: usize) -> bool {
    if !enabled() {
        return false;
    }
    let arenas = ARENAS.lock().unwrap_or_else(|e| e.into_inner());
    arenas.iter().any(|arena| arena.allotment_at(at).is_some())
}

/// The title releases the allotment at `at` (`MEM_RELEASE`): decommitted (so
/// the next commit of it is zeroed) and back to the arena's free list.
/// `false`: `at` is no allotment base, and the caller asks the system as
/// before.
pub(super) fn release(at: usize) -> bool {
    if !enabled() {
        return false;
    }
    let mut arenas = ARENAS.lock().unwrap_or_else(|e| e.into_inner());
    for arena in arenas.iter_mut() {
        let Some(off) = arena.allotment_at(at) else {
            continue;
        };
        if at != arena.base + off {
            return false;
        }
        let size = arena.allots.remove(&off).unwrap_or(0);
        scrub(at, size);
        arena.give_back(off, size);
        victory_gpu::title_arena::gone(at);
        return true;
    }
    false
}

/// The title decommits `[at, at + size)` (`MEM_DECOMMIT`): the pages go, the
/// allotment stays.
pub(super) fn decommit(at: usize, size: usize) -> bool {
    // SAFETY: the title's own arguments, inside our reservation.
    unsafe { VirtualFree(at as *mut c_void, size, MEM_DECOMMIT) != 0 }
}

/// Makes `[at, at + size)` read as fresh memory before it is handed out
/// again: decommit what is committed, and zero what the system would not
/// decommit (a partly committed allotment, where a decommit of the whole
/// fails).
fn scrub(at: usize, size: usize) {
    let mut off = 0;
    while off < size {
        let here = at + off;
        // SAFETY: plain data filled in by the query.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        let n = unsafe { VirtualQuery(here as *const _, &mut info, size_of_val(&info)) };
        if n == 0 || info.RegionSize == 0 {
            return;
        }
        let region_end = (info.BaseAddress as usize).saturating_add(info.RegionSize);
        let take = region_end.saturating_sub(here).min(size - off);
        if take == 0 {
            return;
        }
        if info.State == MEM_COMMIT {
            // The next allotment here must not be told of this one's writes:
            // the watch's state of the pages goes with them.
            // SAFETY: a committed range inside our own write-watched
            // reservation; a refused reset is no worse than not asking.
            unsafe { windows_sys::Win32::System::Memory::ResetWriteWatch(here as *const _, take) };
            // SAFETY: a committed range inside our own reservation.
            let decommitted = unsafe { VirtualFree(here as *mut c_void, take, MEM_DECOMMIT) };
            if decommitted == 0 {
                // SAFETY: committed pages of ours, about to be another
                // allotment's.
                unsafe { (here as *mut u8).write_bytes(0, take) };
            }
        }
        off += take;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{MEM_RELEASE, PAGE_READWRITE};

    /// One test at a time: the arenas are the process's, and a test that
    /// frees what another carved would read the other's addresses.
    static ONE: Mutex<()> = Mutex::new(());

    fn carve(size: usize, align: usize, commit: bool) -> usize {
        alloc(size, align, true, commit, PAGE_READWRITE).expect("the arena serves it") as usize
    }

    #[test]
    fn allotments_are_aligned_and_committed_zeroed() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        TEST.with(|v| v.set(1));
        let a = carve(0x12345, 0, true);
        assert_eq!(a % GRANULARITY, 0);
        // SAFETY: the allotment is committed and ours.
        unsafe {
            assert!(
                (0..0x12345)
                    .step_by(4096)
                    .all(|o| (a as *const u8).add(o).read() == 0)
            )
        };
        // SAFETY: committed pages.
        unsafe { (a as *mut u8).write_bytes(0xa5, 0x12345) };
        assert!(release(a));
        // The same request again: the free list's first fit is the same
        // address, and the commit brings zeroed pages.
        let b = carve(0x12345, 0, true);
        assert_eq!(b, a);
        // SAFETY: committed and ours.
        unsafe {
            assert!(
                (0..0x12345)
                    .step_by(4096)
                    .all(|o| (b as *const u8).add(o).read() == 0)
            )
        };
        assert!(release(b));
        TEST.with(|v| v.set(0));
    }

    #[test]
    fn a_two_mib_request_keeps_its_alignment() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        TEST.with(|v| v.set(1));
        let a = carve(2 * MIB + 0x1000, ARENA_ALIGN, true);
        assert_eq!(a % ARENA_ALIGN, 0);
        assert!(release(a));
        TEST.with(|v| v.set(0));
    }

    #[test]
    fn allotments_do_not_overlap_and_release_returns_them() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        TEST.with(|v| v.set(1));
        let size = 0x50000;
        let a = carve(size, 0, true);
        let b = carve(size, 0, true);
        assert!(a + size <= b || b + size <= a, "{a:#x} {b:#x}");
        // SAFETY: both are committed and ours: the pattern of one stays out
        // of the other.
        unsafe {
            (a as *mut u8).write_bytes(0x11, size);
            (b as *mut u8).write_bytes(0x22, size);
            assert_eq!((a as *const u8).read(), 0x11);
            assert_eq!((b as *const u8).read(), 0x22);
        }
        assert!(release(a));
        assert!(!own(a), "a released allotment is nobody's");
        assert!(own(b));
        assert!(release(b));
        TEST.with(|v| v.set(0));
    }

    #[test]
    fn one_watch_covers_every_allotment_of_an_arena() {
        const KERNEL_PAGE: usize = 4096;
        let mut arena = Arena::reserve(8 * MIB, true).expect("a reservation of ours");
        let size = 0x20000;
        let off_a = arena.carve(size, GRANULARITY).expect("a");
        let off_b = arena.carve(size, GRANULARITY).expect("b");
        assert_eq!(off_b, off_a + size, "bump: neighbours");
        let a = arena.base + off_a;
        let b = arena.base + off_b;
        for at in [a, b] {
            // SAFETY: inside the reservation.
            let committed =
                unsafe { VirtualAlloc(at as *const c_void, size, MEM_COMMIT, PAGE_READWRITE) };
            assert_eq!(committed as usize, at, "commit {at:#x}");
        }
        // The span is write-watched memory of one allocation: a single
        // `GetWriteWatch` answers it, which is the point of the arena. Before
        // the arena these were two reservations, and the kernel refused a
        // range across them.
        let mut found = vec![0usize; 2 * size / KERNEL_PAGE];
        let mut count = found.len();
        let mut granularity = 0;
        // SAFETY: committed memory of our write-watched reservation.
        let asked = unsafe {
            (a as *mut u8).write(1);
            (b as *mut u8).write(1);
            windows_sys::Win32::System::Memory::GetWriteWatch(
                0,
                a as *const _,
                b + size - a,
                found.as_mut_ptr().cast(),
                &mut count,
                &mut granularity,
            )
        };
        assert_eq!(asked, 0, "one call for the whole span");
        assert!(count >= 2, "both first pages found: {count}");
        let found = found[..count].to_vec();
        // The same pages come from asking each allotment on its own (the
        // old path's calls): one call changes the count, not the bytes.
        // SAFETY: the pages just asked about.
        let reset = unsafe {
            windows_sys::Win32::System::Memory::ResetWriteWatch(a as *const _, b + size - a)
        };
        assert_eq!(reset, 0);
        // SAFETY: committed memory of ours.
        unsafe {
            (a as *mut u8).write(1);
            (b as *mut u8).write(1);
        }
        let mut each = Vec::new();
        for at in [a, b] {
            let mut one = vec![0usize; size / KERNEL_PAGE];
            let mut count = one.len();
            let mut granularity = 0;
            // SAFETY: committed memory of ours.
            let asked = unsafe {
                windows_sys::Win32::System::Memory::GetWriteWatch(
                    0,
                    at as *const _,
                    size,
                    one.as_mut_ptr().cast(),
                    &mut count,
                    &mut granularity,
                )
            };
            assert_eq!(asked, 0);
            each.extend_from_slice(&one[..count]);
        }
        each.sort_unstable();
        let mut span = found.clone();
        span.sort_unstable();
        assert_eq!(each, span, "the same pages, from two calls instead of one");
        // One reset for the span, and the next ask is clean.
        // SAFETY: the pages just asked about.
        let reset = unsafe {
            windows_sys::Win32::System::Memory::ResetWriteWatch(a as *const _, b + size - a)
        };
        assert_eq!(reset, 0);
        let mut buf = vec![0usize; found.len()];
        let mut count = buf.len();
        // SAFETY: as above.
        let asked = unsafe {
            windows_sys::Win32::System::Memory::GetWriteWatch(
                0,
                a as *const _,
                b + size - a,
                buf.as_mut_ptr().cast(),
                &mut count,
                &mut granularity,
            )
        };
        assert_eq!(asked, 0);
        assert_eq!(count, 0, "nothing written since the reset");
        // SAFETY: our own reservation.
        unsafe { VirtualFree(arena.base as *mut c_void, 0, MEM_RELEASE) };
    }

    #[test]
    fn a_request_over_the_limit_is_not_the_arena_s() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        TEST.with(|v| v.set(1));
        assert!(alloc(max_allotment() + GRANULARITY, 0, true, true, PAGE_READWRITE).is_none());
        TEST.with(|v| v.set(0));
    }
}
