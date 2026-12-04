//! Two things about title memory, both off by default:
//!
//! * the census (`VICTORY_WATCH_CENSUS=1`): what the runtime asks the system
//!   for on the title's behalf, and what one submission's asking meets. Every
//!   null-base `XMemVirtualAlloc` reservation is write-watched, so a
//!   submission whose refreshes lie in hundreds of them is answered by
//!   `GetWriteWatch` once per reservation (`kernel_written_by_reservation`):
//!   the line says how many calls the frame makes and how many reservations
//!   the title really holds, by kind, size and whether they are watched;
//! * the sub-allotments of the write-watch arena (`VICTORY_WATCH_ARENA=1`):
//!   a reservation of the runtime's cut from one big write-watched
//!   reservation shares that reservation's `AllocationBase`, so the kernel
//!   answers a range across several of them in one call. The map here is what
//!   the rest of the runtime needs of a sub-allotment: its extent
//!   ([`allotment_end`], for the places that ask a `VirtualAlloc` how far it
//!   goes) and what `XMemVirtualQuery` tells the title
//!   ([`allotment`]). The sub-allocator itself is `xmem`'s.
//!
//! Nothing here changes an answer: with both switches off, no counter is
//! touched and no map is consulted (the map is empty unless the arena filled
//! it).

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// What a call of `XMemVirtualAlloc` was, for the census.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AllocKind {
    /// A reservation made at an address of the system's choosing.
    Reserve,
    /// A commit into a reservation the title holds.
    Commit,
    /// A placeholder reservation (`MEM_RESERVE_PLACEHOLDER`).
    Placeholder,
    /// A part of a placeholder replaced in place.
    Replace,
}

impl AllocKind {
    const fn at(self) -> usize {
        match self {
            AllocKind::Reserve => 0,
            AllocKind::Commit => 1,
            AllocKind::Placeholder => 2,
            AllocKind::Replace => 3,
        }
    }

    const fn name(self) -> &'static str {
        match self {
            AllocKind::Reserve => "reserve",
            AllocKind::Commit => "commit",
            AllocKind::Placeholder => "placeholder",
            AllocKind::Replace => "replace",
        }
    }
}

/// Which free of the title's memory was counted, for the census.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FreeVia {
    /// The title's own `VirtualFree` (its import of the kernel's).
    VirtualFree,
    /// `XMemFreeDefault` of a 32-bit block: one whole reservation.
    XMemFree,
}

impl FreeVia {
    const fn at(self) -> usize {
        match self {
            FreeVia::VirtualFree => 0,
            FreeVia::XMemFree => 1,
        }
    }

    const fn name(self) -> &'static str {
        match self {
            FreeVia::VirtualFree => "VirtualFree",
            FreeVia::XMemFree => "XMemFree",
        }
    }
}

/// Whether the census is on (`VICTORY_WATCH_CENSUS=1`; off by default, and
/// then every counter below stays zero and no line is made).
pub fn census() -> bool {
    #[cfg(test)]
    {
        match CENSUS_TEST.with(std::cell::Cell::get) {
            1 => return true,
            2 => return false,
            _ => {}
        }
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WATCH_CENSUS").is_some_and(|v| v == "1"))
}

// [`census`] for the tests: 1 forces it on, 2 off, 0 leaves it to the
// switch. Thread-local: the tests run beside one another.
#[cfg(test)]
thread_local! {
    static CENSUS_TEST: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

/// What a live reservation is, for the census: the size it asked for, the
/// kind and protection it asked with, and whether it was write-watched.
struct Live {
    size: usize,
    kind: u32,
    protect: u32,
    watched: bool,
}

/// Calls of `XMemVirtualAlloc` by [`AllocKind`]: calls, bytes asked.
static CALLS: [[AtomicU64; 2]; 4] = [const { [const { AtomicU64::new(0) }; 2] }; 4];

/// Free calls by [`FreeVia`]: calls, bytes (a free that names no size counts
/// the reservation's, when the census knows it).
static FREED: [[AtomicU64; 2]; 2] = [const { [const { AtomicU64::new(0) }; 2] }; 2];

/// Calls the system refused, of those made.
static REFUSED: AtomicU64 = AtomicU64::new(0);

/// Sizes asked by call, in classes: 64 KiB and under, 64 KiB-1 MiB,
/// 1-16 MiB, 16-256 MiB, over.
static SIZES: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// The reservations live now, by base, for the top list and the watched
/// share of a submission's ranges.
static LIVE: Mutex<BTreeMap<usize, Live>> = Mutex::new(BTreeMap::new());

/// The last submission the census looked at, and when (milliseconds since
/// the process began): once a second is enough, and a walk of a submission's
/// ranges (`VirtualQuery` per region) is not free.
static SAMPLE: Mutex<Option<Sample>> = Mutex::new(None);
static SAMPLED: AtomicU64 = AtomicU64::new(0);

/// The write-watch arenas reserved, and the bytes in them: what the arena
/// switch saved of `AllocationBase`s.
static ARENAS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The arenas reserved, by base: an `AllocationBase` a submission's ranges
/// meet often, and one `GetWriteWatch` call of their own.
static ARENA_BASES: Mutex<BTreeMap<usize, usize>> = Mutex::new(BTreeMap::new());

/// The sub-allotments carved from the arenas: base → size.
static ALLOTMENTS: Mutex<BTreeMap<usize, usize>> = Mutex::new(BTreeMap::new());

/// Whether any allotment was ever carved: with none, [`allotment`] answers
/// without the map's lock (the arena off, or nothing carved yet).
static ANY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// One look at a submission's ranges: the distinct allocations they meet, the
/// bytes asked, and how many of those allocations are watched, private and
/// mapped.
#[derive(Default, Clone)]
struct Sample {
    ranges: usize,
    bytes: usize,
    bases: usize,
    watched: usize,
    private: usize,
    mapped: usize,
}

/// A call of `XMemVirtualAlloc` for the census: `at` and `size` as the system
/// answered (null `at` when it refused), and `watched`: the allocation carries
/// the write watch (what makes it cost a `GetWriteWatch` a range of it needs).
pub fn call(kind: AllocKind, at: usize, size: usize, asked_kind: u32, protect: u32, watched: bool) {
    if !census() {
        return;
    }
    let e = &CALLS[kind.at()];
    e[0].fetch_add(1, Ordering::Relaxed);
    e[1].fetch_add(size as u64, Ordering::Relaxed);
    SIZES[class(size)].fetch_add(1, Ordering::Relaxed);
    if at == 0 {
        REFUSED.fetch_add(1, Ordering::Relaxed);
        return;
    }
    // A reservation at a fixed address replaces whatever the map had of it.
    LIVE.lock().unwrap_or_else(|e| e.into_inner()).insert(
        at,
        Live {
            size,
            kind: asked_kind,
            protect,
            watched,
        },
    );
}

/// The runtime freed (or gave back part of) title memory: `size` 0 means all
/// of the reservation the census holds at `at`.
pub fn freed(at: usize, size: usize, via: FreeVia) {
    if !census() || at == 0 {
        return;
    }
    let gone = {
        let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        let key = live
            .range(..=at)
            .next_back()
            .map(|(&base, entry)| (base, entry.size));
        match key {
            Some((base, held)) if at < base.saturating_add(held) => {
                let size = if size == 0 {
                    // A release of the whole allocation: everything of it at
                    // and above `at` (a partly decommitted one ends here).
                    base.saturating_add(held).saturating_sub(at)
                } else {
                    size
                };
                if size >= held && at == base {
                    live.remove(&base);
                }
                size
            }
            _ => {
                // Not one the census saw: a placeholder or a view. Still a
                // call of the title's, and the line counts it as one.
                size
            }
        }
    };
    let e = &FREED[via.at()];
    e[0].fetch_add(1, Ordering::Relaxed);
    e[1].fetch_add(gone as u64, Ordering::Relaxed);
}

/// An arena was reserved (`VICTORY_WATCH_ARENA=1`), `size` bytes at `base`.
pub fn arena_reserved(base: usize, size: usize) {
    if base == 0 {
        return;
    }
    ARENAS[0].fetch_add(1, Ordering::Relaxed);
    ARENAS[1].fetch_add(size as u64, Ordering::Relaxed);
    ARENA_BASES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(base, size);
}

/// A sub-allotment was carved from an arena: `size` bytes at `base`.
pub fn carved(base: usize, size: usize) {
    ALLOTMENTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(base, size);
}

/// A sub-allotment was given back to its arena: the address holds nothing the
/// title may ask about again until it is carved once more.
pub fn gone(base: usize) {
    ALLOTMENTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&base);
}

/// The sub-allotment holding `at`, as (base, size): what `XMemVirtualQuery`
/// tells the title of memory the arena carved (one allocation of `size`, not
/// the arena around it).
pub fn allotment(at: usize) -> Option<(usize, usize)> {
    if at == 0 || !ANY.load(Ordering::Relaxed) {
        return None;
    }
    let all = ALLOTMENTS.lock().unwrap_or_else(|e| e.into_inner());
    let (&base, &size) = all.range(..=at).next_back()?;
    (at < base.saturating_add(size)).then_some((base, size))
}

/// The end of the sub-allotment holding `at`, for the places that ask a
/// `VirtualAlloc` how far it goes (a release names no size).
pub fn allotment_end(at: usize) -> Option<usize> {
    allotment(at).map(|(base, size)| base.saturating_add(size))
}

/// Whether `at` is any live sub-allotment of an arena.
pub fn in_arena(at: usize) -> bool {
    allotment(at).is_some()
}

/// Milliseconds since this module was first used, for the once-a-second
/// gates.
fn now_ms() -> u64 {
    static START: std::sync::LazyLock<std::time::Instant> =
        std::sync::LazyLock::new(std::time::Instant::now);
    START.elapsed().as_millis() as u64
}

fn class(size: usize) -> usize {
    const MIB: usize = 1 << 20;
    const SMALL: usize = 0x1_0000;
    const MEDIUM: usize = 16 * MIB;
    const LARGE: usize = 256 * MIB;
    match size {
        0..=SMALL => 0,
        ..=MIB => 1,
        ..=MEDIUM => 2,
        ..=LARGE => 3,
        _ => 4,
    }
}

/// One submission's asking, for the census: the distinct allocations its
/// refresh ranges meet, and the bytes, watched allocations and types among
/// them. Once a second at most (`at` is the process's, in milliseconds), so
/// the walk is not a share of a frame.
pub(crate) fn sample(ranges: &[(usize, usize)]) {
    if !census() || ranges.is_empty() {
        return;
    }
    let second = now_ms() / 1000;
    // Taken by one asking of each second at most.
    if SAMPLED.swap(second, Ordering::Relaxed) == second {
        return;
    }
    use windows_sys::Win32::System::Memory::{
        MEM_MAPPED, MEM_PRIVATE, MEMORY_BASIC_INFORMATION, VirtualQuery,
    };
    // By `AllocationBase`: whether it is watched, and its type.
    let mut bases: BTreeMap<usize, (bool, u32)> = BTreeMap::new();
    let (watched, arenas) = {
        let live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        let watched: Vec<usize> = live
            .iter()
            .filter(|(_, e)| e.watched)
            .map(|(&base, _)| base)
            .collect();
        (
            watched,
            ARENA_BASES
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .keys()
                .copied()
                .collect::<Vec<_>>(),
        )
    };
    let mut s = Sample {
        ranges: ranges.len(),
        ..Sample::default()
    };
    for &(start, end) in ranges {
        if start >= end {
            continue;
        }
        s.bytes += end - start;
        let mut cur = start;
        while cur < end {
            // SAFETY: plain data filled in by the query.
            let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
            // SAFETY: a valid out pointer of the right size.
            let n = unsafe { VirtualQuery(cur as *const _, &mut info, size_of_val(&info)) };
            if n == 0 || info.RegionSize == 0 {
                break;
            }
            let base = info.AllocationBase as usize;
            let region_end = (info.BaseAddress as usize).saturating_add(info.RegionSize);
            if region_end <= cur {
                break;
            }
            let watched = watched.contains(&base) || arenas.contains(&base);
            bases.insert(base, (watched, info.Type));
            cur = region_end.min(end);
        }
    }
    s.bases = bases.len();
    for (watched, ty) in bases.values() {
        if *watched {
            s.watched += 1;
        }
        match *ty {
            MEM_PRIVATE => s.private += 1,
            MEM_MAPPED => s.mapped += 1,
            _ => {}
        }
    }
    *SAMPLE.lock().unwrap_or_else(|e| e.into_inner()) = Some(s);
}

/// Once a second, with [`census`] on: what the title asked for and what one
/// submission's ranges met, per frame as the line's other numbers are.
pub(crate) fn census_line(frames: f64) {
    if !census() {
        return;
    }
    let now = now_ms();
    static LAST: AtomicU64 = AtomicU64::new(0);
    if LAST.swap(now, Ordering::Relaxed) / 1000 == now / 1000 {
        return;
    }
    let of = |n: u64| n as f64 / frames.max(1.0);
    let kinds: Vec<String> = [
        AllocKind::Reserve,
        AllocKind::Commit,
        AllocKind::Placeholder,
        AllocKind::Replace,
    ]
    .into_iter()
    .map(|k| {
        let e = &CALLS[k.at()];
        format!(
            "{} {:.0} ({:.0} MB)",
            k.name(),
            of(e[0].load(Ordering::Relaxed)),
            e[1].load(Ordering::Relaxed) as f64 / 1e6
        )
    })
    .collect();
    let sizes: Vec<u64> = SIZES.iter().map(|e| e.load(Ordering::Relaxed)).collect();
    let freed: Vec<String> = [FreeVia::VirtualFree, FreeVia::XMemFree]
        .into_iter()
        .map(|v| {
            let e = &FREED[v.at()];
            format!(
                "{} {:.0} ({:.0} MB)",
                v.name(),
                of(e[0].load(Ordering::Relaxed)),
                e[1].load(Ordering::Relaxed) as f64 / 1e6
            )
        })
        .collect();
    let (live, bases): (Vec<(usize, usize, u32, u32, bool)>, usize) = {
        let live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        let mut all: Vec<(usize, usize, u32, u32, bool)> = live
            .iter()
            .map(|(&base, e)| (base, e.size, e.kind, e.protect, e.watched))
            .collect();
        all.sort_unstable_by_key(|&(_, size, ..)| std::cmp::Reverse(size));
        (all, live.len())
    };
    let watched = live.iter().filter(|e| e.4).count();
    let top: Vec<String> = live
        .iter()
        .take(20)
        .map(|&(base, size, kind, protect, watched)| {
            format!(
                "{base:#x}+{size:#x} kind {kind:#x} protect {protect:#x}{}",
                if watched { " watched" } else { "" }
            )
        })
        .collect();
    let sample = SAMPLE.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let sample = match sample {
        Some(s) => format!(
            "one submission: {} ranges, {:.1} MB, {} allocations (watched {}, MEM_PRIVATE {}, MEM_MAPPED {})",
            s.ranges,
            s.bytes as f64 / 1e6,
            s.bases,
            s.watched,
            s.private,
            s.mapped
        ),
        None => "one submission: not looked at yet".to_owned(),
    };
    tracing::info!(
        "watch census (VICTORY_WATCH_CENSUS=1), per frame: XMemVirtualAlloc {}; refused {:.0}; sizes 64K- {}/64K-1M {}/1-16M {}/16-256M {}/256M+ {}; \
         freed {}. {bases} reservations live, {watched} watched ({:.0} MB); {sample}; arenas {} ({:.0} MB), {} allotments; \
         top: {}",
        kinds.join(", "),
        of(REFUSED.load(Ordering::Relaxed)),
        sizes[0],
        sizes[1],
        sizes[2],
        sizes[3],
        sizes[4],
        freed.join(", "),
        live.iter().map(|e| e.1).sum::<usize>() as f64 / 1e6,
        ARENAS[0].load(Ordering::Relaxed),
        ARENAS[1].load(Ordering::Relaxed) as f64 / 1e6,
        ALLOTMENTS.lock().unwrap_or_else(|e| e.into_inner()).len(),
        top.join("; ")
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_census_is_silent_with_the_switch_off() {
        CENSUS_TEST.with(|v| v.set(2));
        let base = 0x1000_0000;
        call(AllocKind::Reserve, base, 1 << 20, 0x2000, 4, true);
        freed(base, 0, FreeVia::VirtualFree);
        // Nothing of this call reached the map (other tests count beside this
        // one: the counters are the process's, the silence is this call's).
        assert!(
            !LIVE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(&base)
        );
        CENSUS_TEST.with(|v| v.set(0));
    }

    #[test]
    fn the_census_counts_a_call_and_its_free() {
        CENSUS_TEST.with(|v| v.set(1));
        let base = 0x2000_0000;
        call(AllocKind::Reserve, base, 1 << 20, 0x2000, 4, true);
        {
            let live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
            let e = live.get(&base).expect("the reservation is live");
            assert!(e.watched);
            assert_eq!(e.size, 1 << 20);
        }
        freed(base, 0, FreeVia::VirtualFree);
        assert!(
            !LIVE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(&base)
        );
        CENSUS_TEST.with(|v| v.set(0));
    }

    #[test]
    fn a_sub_allotment_reports_its_own_extent() {
        let base = 0x3000_0000;
        carved(base, 3 << 20);
        assert_eq!(allotment(base), Some((base, 3 << 20)));
        assert_eq!(allotment(base + (3 << 20) - 1), Some((base, 3 << 20)));
        assert_eq!(allotment(base + (3 << 20)), None, "past the allotment");
        assert_eq!(allotment_end(base + 0x1000), Some(base + (3 << 20)));
        assert!(!in_arena(base - 1));
        gone(base);
        assert_eq!(allotment(base), None);
    }
}
