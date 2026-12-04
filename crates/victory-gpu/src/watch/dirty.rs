//! Dirty-page scanning through the native helper (`native/dirty`), under
//! `VICTORY_DIRTY_SCAN=1` (off by default: nothing here runs, and
//! [`kernel_written`](super::kernel_written) asks the kernel's write watch as
//! before).
//!
//! The helper is an ELF `.so` preloaded into the same process (`LD_PRELOAD`)
//! with one thread that owns a userfaultfd write-protect context and answers
//! through a shared file of request slots: `VICTORY_DIRTY_SHM` names it (unix
//! path; the layer opens it as a `Z:` path under Wine). The layout and the
//! slot states are in `native/dirty/dirty_proto.h`; this side fills a free
//! slot, waits for its release/acquire handshake, and folds the answer into
//! the layer's `(64 KiB page, 4 KiB parts)` form.
//!
//! Why: under Wine, `GetWriteWatch` walks the title's memory with one
//! `virtual_mutex` held for all of it. A frame's six submitting threads queue
//! on that lock and together spend 24.8-25.0 ms there (10.8 ms on the frame's
//! own thread; the `dirtybit` bench, wave 366). uffd-WP async plus one
//! `PAGEMAP_SCAN(PM_SCAN_WP_MATCHING)` over the committed ranges returns the
//! same 4 KiB page list in a few milliseconds, its cost does not grow with
//! map/unmap churn, and the re-arm is inside the scan.
//!
//! What is asked: the same ranges the asking would hand to the kernel
//! (already filtered of the view ranges the layer leaves to its guards). The
//! helper registers the private writable parts, answers a part it has just
//! registered whole (a scan cannot tell its old writes from new), and scans
//! the rest exactly. If the request names shared writable memory, the helper
//! refuses it before touching anything and the layer's old path answers; the
//! same happens when the helper is missing, dies, or times out.
//!
//! `prefetch` asks for a whole submission once and keeps the answer for the
//! asks of its runs; an asking not covered by it is a request of its own.
//! Anything a prefetched scan consumed but nobody took is still tracked by
//! the kernel's own write watch, so a dropped answer costs an old-path asking,
//! not a missed write.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// The helper's block, from `native/dirty/dirty_proto.h`.
pub(crate) const MAGIC: u32 = 0x4453_4332; /* "DSC2" */
const VERSION: u32 = 2;
const HEADER_BYTES: usize = 4096;
const SLOTS: usize = 8;
const SLOT_BYTES: usize = 128;
const SLOTS_OFF: usize = HEADER_BYTES;
const MAX_RANGES: usize = 1024;
const RANGE_BYTES: usize = 24;
const MAX_PAGES: usize = 65536;
const MAX_ALL: usize = 1024;
const SLOT_BUF_BYTES: usize = MAX_RANGES * RANGE_BYTES + MAX_PAGES * 8 + MAX_ALL * 16;
const BUF_OFF: usize = SLOTS_OFF + SLOTS * SLOT_BYTES;
pub(crate) const FILE_BYTES: u64 = (BUF_OFF + SLOTS * SLOT_BUF_BYTES) as u64;

const S_FREE: u32 = 0;
const S_POSTED: u32 = 1;
const S_DONE: u32 = 3;
const S_UNSUPPORTED: u32 = 4;

/// The kernel page the helper names: the layer's [`PAGE`](super::PAGE) is 64
/// KiB, its parts 4 KiB.
const KERNEL_PAGE: u64 = 4096;

#[repr(C)]
struct Header {
    magic: AtomicU32,
    version: AtomicU32,
    slots: AtomicU32,
    state: AtomicU32,
    helper_pid: AtomicU32,
    owner_pid: AtomicU32,
    stop: AtomicU32,
    err: AtomicU32,
    requests: AtomicU64,
    scan_us: AtomicU64,
    total_us: AtomicU64,
    pages: AtomicU64,
    all: AtomicU64,
    overflows: AtomicU64,
    unsupported: AtomicU64,
    max_ranges: AtomicU32,
    max_pages: AtomicU32,
    pad0: AtomicU64,
    pad1: AtomicU64,
    rest: [u8; HEADER_BYTES - 112],
}

#[repr(C)]
struct Slot {
    seq: AtomicU64,
    state: AtomicU32,
    n_ranges: AtomicU32,
    n_pages: AtomicU32,
    n_all: AtomicU32,
    overflow: AtomicU32,
    status: AtomicU32,
    scan_us: AtomicU64,
    total_us: AtomicU64,
    cookie_addr: AtomicU64,
    cookie: AtomicU64,
    rest: [u8; SLOT_BYTES - 64],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RangeEntry {
    start: u64,
    len: u64,
    flags: u32,
    pad: u32,
}

const _: () = assert!(std::mem::size_of::<Header>() == HEADER_BYTES);
const _: () = assert!(std::mem::size_of::<Slot>() == SLOT_BYTES);
const _: () = assert!(std::mem::size_of::<RangeEntry>() == RANGE_BYTES);

/// Whether the layer should ask the helper (`VICTORY_DIRTY_SCAN=1`; off by
/// default, and without it nothing below runs).
pub(crate) fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_DIRTY_SCAN").is_some_and(|v| v == "1"))
}

/// The answer to one asking, folded for the layer.
struct Snapshot {
    /// 4 KiB pages found written, by 64 KiB page, sorted, one entry a part.
    pages: Vec<(usize, u16)>,
    /// Byte ranges whose every page this asking must take as written: the
    /// helper registered them for the first time, or could not scan them.
    all: Vec<(usize, usize)>,
    /// The byte ranges asked, merged: a later asking for a span outside them
    /// is left to the kernel.
    spans: Vec<(usize, usize)>,
}

impl Snapshot {
    fn answer(&self, start: usize, end: usize) -> Option<Vec<(usize, u16)>> {
        if start >= end || !covered(&self.spans, start, end) {
            return None;
        }
        let mut out = Vec::new();
        let first = start / super::PAGE;
        let last = end.div_ceil(super::PAGE);
        let lo = self.pages.partition_point(|&(page, _)| page < first);
        let hi = self.pages.partition_point(|&(page, _)| page < last);
        out.extend_from_slice(&self.pages[lo..hi]);
        for &(a, b) in &self.all {
            if a < end && start < b {
                expand(a.max(start), b.min(end), &mut out);
            }
        }
        Some(merge_parts(out))
    }
}

/// Whether one merged span holds `[start, end)`.
fn covered(spans: &[(usize, usize)], start: usize, end: usize) -> bool {
    let at = spans.partition_point(|s| s.0 <= start);
    at > 0 && spans[at - 1].1 >= end
}

/// Adds every 64 KiB page of `[a, b)`, with the 4 KiB parts inside it.
fn expand(a: usize, b: usize, out: &mut Vec<(usize, u16)>) {
    if a >= b {
        return;
    }
    let first = a / super::PAGE;
    let last = (b - 1) / super::PAGE;
    for page in first..=last {
        let base = page * super::PAGE;
        let lo = a.max(base);
        let hi = b.min(base + super::PAGE);
        let from = (lo - base) / KERNEL_PAGE as usize;
        let to = (hi - base).div_ceil(KERNEL_PAGE as usize);
        let mut parts = 0u16;
        for part in from..to {
            parts |= 1u16 << part;
        }
        out.push((page, parts));
    }
}

/// Folds the helper's 4 KiB page numbers into the layer's form: one entry a
/// 64 KiB page, the mask of its written 4 KiB parts.
fn fold(pages: &[u64]) -> Vec<(usize, u16)> {
    let mut out: Vec<(usize, u16)> = Vec::with_capacity(pages.len());
    for &at in pages {
        let addr = at as usize * KERNEL_PAGE as usize;
        out.push((
            addr / super::PAGE,
            1u16 << (addr % super::PAGE / KERNEL_PAGE as usize),
        ));
    }
    merge_parts(out)
}

/// Sorts by page and folds equal pages' parts into one entry.
fn merge_parts(mut out: Vec<(usize, u16)>) -> Vec<(usize, u16)> {
    out.sort_unstable_by_key(|&(page, _)| page);
    let mut w = 0;
    for i in 0..out.len() {
        if w > 0 && out[w - 1].0 == out[i].0 {
            out[w - 1].1 |= out[i].1;
        } else {
            out[w] = out[i];
            w += 1;
        }
    }
    out.truncate(w);
    out
}

/// Merges the ranges asked into disjoint spans, in order: the request the
/// helper gets, and what [`Snapshot::answer`] checks a later span against.
fn merge_spans(ranges: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut spans: Vec<(usize, usize)> = ranges.iter().copied().filter(|r| r.0 < r.1).collect();
    spans.sort_unstable();
    let mut out: Vec<(usize, usize)> = Vec::with_capacity(spans.len());
    for (start, end) in spans {
        match out.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => out.push((start, end)),
        }
    }
    out
}

/// Statistics for the frame line: requests, pages, the helper's own time,
/// the time the submitting thread waited, timeouts, requests it refused.
static STATS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
const ST_REQUESTS: usize = 0;
const ST_PAGES: usize = 1;
const ST_SCAN_US: usize = 2;
const ST_WAIT_US: usize = 3;
const ST_TIMEOUTS: usize = 4;
const ST_REFUSED: usize = 5;

/// Since the last frame line: what the helper answered, per frame.
pub(crate) fn line(frames: f64) {
    if !enabled() {
        return;
    }
    let [req, pages, scan, wait, timeouts, refused]: [u64; 6] =
        std::array::from_fn(|i| STATS[i].swap(0, Ordering::Relaxed));
    if req == 0 && timeouts == 0 && refused == 0 {
        return;
    }
    let of = |n: u64| n as f64 / frames;
    tracing::info!(
        "dirty scan (VICTORY_DIRTY_SCAN=1), per frame: {:.1} requests, {:.0} pages of 4 KiB, {:.2} ms in the helper, \
         {:.2} ms waited, {:.1} outside its ranges, {:.1} timeouts",
        of(req),
        of(pages),
        scan as f64 / 1e3 / frames,
        wait as f64 / 1e3 / frames,
        of(refused),
        of(timeouts),
    );
}

/// A request whose answer the helper did not give in this long: the caller
/// falls back, and three in a row stop asking for good.
const TIMEOUT: std::time::Duration = std::time::Duration::from_millis(50);
/// How long a request waits for a slot to come free (a stuck helper).
const SLOT_WAIT: std::time::Duration = std::time::Duration::from_millis(2);

/// Asks the helper about `ranges` before the asking that follows; the answer
/// stands until [`clear`]. Does nothing when the switch is off.
pub(crate) fn prefetch(ranges: &[(usize, usize)]) {
    #[cfg(windows)]
    imp::prefetch(ranges);
    #[cfg(not(windows))]
    let _ = ranges;
}

/// The pages of `[start, end)` the standing asking found written, in the
/// layer's form; `None` when the helper did not answer for that span (the
/// caller asks `GetWriteWatch` as before).
pub(crate) fn written(start: usize, end: usize) -> Option<Vec<(usize, u16)>> {
    #[cfg(windows)]
    {
        imp::written(start, end)
    }
    #[cfg(not(windows))]
    {
        let _ = (start, end);
        None
    }
}

/// The asking's answer stands no longer.
pub(crate) fn clear() {
    if !enabled() {
        return;
    }
    if let Ok(mut snap) = SNAP.lock() {
        *snap = None;
    }
}

static SNAP: Mutex<Option<Snapshot>> = Mutex::new(None);

/// The value the helper reads at [`COOKIE`]'s address to know the request is
/// its own process's (see the ownership note in `dirty_proto.h`).
static COOKIE: AtomicU64 = AtomicU64::new(0xD157_A5EE_0000_0001);

#[cfg(windows)]
mod imp {
    use super::*;
    use std::os::windows::fs::FileExt;
    use std::sync::atomic::AtomicBool;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_ALL_ACCESS, MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile,
    };

    /// The helper's block and doorbell, once opened in this process.
    struct Shared {
        file: std::fs::File,
        mapping: windows_sys::Win32::Foundation::HANDLE,
        base: *mut u8,
        bell: std::fs::File,
        seq: u64,
        timeouts: u32,
    }

    // SAFETY: the view is owned by this process and only touched under the
    // `SHARED` lock; the helper writes the same pages in another thread.
    unsafe impl Send for Shared {}

    impl Shared {
        fn header(&self) -> &Header {
            // SAFETY: `base` is the start of a mapping of at least FILE_BYTES.
            unsafe { &*self.base.cast::<Header>() }
        }

        fn slot(&self, i: usize) -> &Slot {
            // SAFETY: slots live at SLOTS_OFF, SLOT_BYTES apart, inside the map.
            unsafe { &*self.base.add(SLOTS_OFF + i * SLOT_BYTES).cast::<Slot>() }
        }

        fn ranges(&self, i: usize) -> *mut RangeEntry {
            // SAFETY: the slot's range array starts its buffer; the caller
            // writes at most `MAX_RANGES` entries there.
            unsafe {
                self.base
                    .add(BUF_OFF + i * SLOT_BUF_BYTES)
                    .cast::<RangeEntry>()
            }
        }

        fn pages(&self, i: usize) -> &[u64] {
            // SAFETY: the page array follows the range array in the buffer.
            unsafe {
                std::slice::from_raw_parts(
                    self.base
                        .add(BUF_OFF + i * SLOT_BUF_BYTES + MAX_RANGES * RANGE_BYTES)
                        .cast::<u64>(),
                    MAX_PAGES,
                )
            }
        }

        fn all(&self, i: usize) -> &[(u64, u64)] {
            // SAFETY: the whole-range array follows the page array.
            unsafe {
                std::slice::from_raw_parts(
                    self.base
                        .add(
                            BUF_OFF + i * SLOT_BUF_BYTES + MAX_RANGES * RANGE_BYTES + MAX_PAGES * 8,
                        )
                        .cast::<(u64, u64)>(),
                    MAX_ALL,
                )
            }
        }

        /// One request of at most `MAX_RANGES` ranges: the pages found
        /// written and the ranges to take whole; `None` on a refusal.
        fn ask(
            &mut self,
            ranges: &[(usize, usize)],
        ) -> Option<(Vec<u64>, Vec<(usize, usize)>, bool)> {
            let began = std::time::Instant::now();
            let mut slot = None;
            while began.elapsed() < SLOT_WAIT {
                let at = self.seq as usize % SLOTS;
                for k in 0..SLOTS {
                    let i = (at + k) % SLOTS;
                    let state = self.slot(i).state.load(Ordering::Acquire);
                    // A DONE slot nobody is waiting for is an abandoned
                    // request (its timeout passed): the answer is stale, the
                    // slot reusable.
                    if state == S_DONE {
                        self.slot(i).state.store(S_FREE, Ordering::Release);
                    }
                    if self.slot(i).state.load(Ordering::Acquire) == S_FREE {
                        slot = Some(i);
                        break;
                    }
                }
                if slot.is_some() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_micros(50));
            }
            let i = slot?;
            let seq = self.seq;
            self.seq = seq.wrapping_add(1);
            {
                // SAFETY: `ranges` holds at most MAX_RANGES entries, and the
                // slot's array has room for that many.
                let entries = unsafe { std::slice::from_raw_parts_mut(self.ranges(i), MAX_RANGES) };
                for (k, &(start, end)) in ranges.iter().enumerate() {
                    entries[k] = RangeEntry {
                        start: start as u64,
                        len: (end - start) as u64,
                        flags: 0,
                        pad: 0,
                    };
                }
            }
            let cookie_addr = std::ptr::addr_of!(COOKIE) as u64;
            let cookie = COOKIE.load(Ordering::Relaxed);
            {
                let s = self.slot(i);
                s.n_ranges.store(ranges.len() as u32, Ordering::Relaxed);
                s.n_pages.store(0, Ordering::Relaxed);
                s.n_all.store(0, Ordering::Relaxed);
                s.overflow.store(0, Ordering::Relaxed);
                s.status.store(0, Ordering::Relaxed);
                s.scan_us.store(0, Ordering::Relaxed);
                s.total_us.store(0, Ordering::Relaxed);
                s.cookie_addr.store(cookie_addr, Ordering::Relaxed);
                s.cookie.store(cookie, Ordering::Relaxed);
                s.seq.store(seq, Ordering::Relaxed);
                s.state.store(S_POSTED, Ordering::Release);
            }
            // The helper blocks in inotify on this file; its write is the
            // wake, the state above is the truth if the wake is lost.
            let _ = self.bell.seek_write(&seq.to_le_bytes(), 0);
            let mut spins = 0u32;
            loop {
                let state = self.slot(i).state.load(Ordering::Acquire);
                if state == S_DONE {
                    break;
                }
                if state == S_UNSUPPORTED {
                    self.slot(i).state.store(S_FREE, Ordering::Release);
                    STATS[ST_REFUSED].fetch_add(1, Ordering::Relaxed);
                    return None;
                }
                if began.elapsed() >= TIMEOUT {
                    STATS[ST_TIMEOUTS].fetch_add(1, Ordering::Relaxed);
                    self.timeouts += 1;
                    // The slot stays posted: the helper may still answer it,
                    // and a later request picks another; never reuse it.
                    if self.timeouts >= 3 {
                        DEAD.store(true, Ordering::Relaxed);
                        tracing::info!(
                            "dirty scan: the helper did not answer three times; GetWriteWatch answers from now on"
                        );
                    }
                    return None;
                }
                spins = spins.wrapping_add(1);
                if spins < 4096 {
                    std::hint::spin_loop();
                } else {
                    std::thread::sleep(std::time::Duration::from_micros(20));
                }
            }
            self.timeouts = 0;
            STATS[ST_WAIT_US].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
            let s = self.slot(i);
            let n_pages = s.n_pages.load(Ordering::Relaxed) as usize;
            let n_all = s.n_all.load(Ordering::Relaxed) as usize;
            let overflow = s.overflow.load(Ordering::Relaxed) != 0;
            let scan_us = s.scan_us.load(Ordering::Relaxed);
            let status = s.status.load(Ordering::Relaxed);
            s.state.store(S_FREE, Ordering::Release);
            if status != 0 {
                STATS[ST_REFUSED].fetch_add(1, Ordering::Relaxed);
                return None;
            }
            let pages = self.pages(i)[..n_pages.min(MAX_PAGES)].to_vec();
            let mut all = Vec::with_capacity(n_all.min(MAX_ALL));
            let list = self.all(i);
            for &(start, len) in list.iter().take(n_all.min(MAX_ALL)) {
                // (start, len) in the block; a snapshot keeps ends.
                all.push((start as usize, start as usize + len as usize));
            }
            STATS[ST_PAGES].fetch_add(pages.len() as u64, Ordering::Relaxed);
            STATS[ST_SCAN_US].fetch_add(scan_us, Ordering::Relaxed);
            STATS[ST_REQUESTS].fetch_add(1, Ordering::Relaxed);
            Some((pages, all, overflow))
        }
    }

    impl Drop for Shared {
        fn drop(&mut self) {
            // SAFETY: both handles and the view came from the calls below.
            unsafe {
                UnmapViewOfFile(
                    windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS {
                        Value: self.base.cast(),
                    },
                );
                CloseHandle(self.mapping);
            }
            let _ = &self.file;
        }
    }

    static SHARED: Mutex<Option<Shared>> = Mutex::new(None);
    static TRIED: AtomicBool = AtomicBool::new(false);
    static DEAD: AtomicBool = AtomicBool::new(false);

    /// `VICTORY_DIRTY_SHM` as the layer can open it: a unix path becomes the
    /// `Z:` path Wine maps `/` to.
    fn win_path(path: &std::ffi::OsStr) -> Option<std::path::PathBuf> {
        let s = path.to_str()?;
        if s.starts_with('/') {
            Some(std::path::PathBuf::from(format!(
                "Z:{}",
                s.replace('/', "\\")
            )))
        } else if s.len() > 2 && s.as_bytes()[1] == b':' {
            Some(std::path::PathBuf::from(s))
        } else {
            None
        }
    }

    fn connect() -> Option<Shared> {
        use std::os::windows::io::AsRawHandle;
        let raw = std::env::var_os("VICTORY_DIRTY_SHM")?;
        let path = win_path(&raw)?;
        let bell_path = win_path(std::ffi::OsStr::new(&format!(
            "{}.bell",
            raw.to_string_lossy()
        )))?;
        let mut file = None;
        // The helper creates and sizes the block at load, before the layer
        // runs; a short wait covers the order of constructors.
        for _ in 0..200 {
            if let Ok(f) = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                && f.metadata().is_ok_and(|m| m.len() >= FILE_BYTES)
            {
                file = Some(f);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let file = file?;
        let bell = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&bell_path)
            .ok()?;
        let mapping = unsafe {
            // SAFETY: `file` is open for read and write; the helper sized it.
            CreateFileMappingW(
                file.as_raw_handle() as _,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                0,
                std::ptr::null(),
            )
        };
        if mapping.is_null() {
            tracing::info!("dirty scan: the block could not be mapped; GetWriteWatch answers");
            return None;
        }
        let view = unsafe {
            // SAFETY: `mapping` is a live file mapping of at least FILE_BYTES.
            MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0, FILE_BYTES as usize)
        };
        let base = view.Value.cast::<u8>();
        if base.is_null() {
            unsafe {
                // SAFETY: the mapping handle came from CreateFileMappingW.
                CloseHandle(mapping);
            }
            tracing::info!("dirty scan: the block could not be mapped; GetWriteWatch answers");
            return None;
        }
        // The cookie lives in this process's data. Every Wine process the
        // preload reached has the same static at the same address, so a fixed
        // value would read the same in all of them and any helper could claim
        // the ring: the Windows pid, the mapped address and the clock make it
        // this process's alone.
        let nonce = (base as u64).rotate_left(17)
            ^ ((std::process::id() as u64) << 32)
            ^ 0x9e37_79b9_7f4a_7c15
            ^ std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos() as u64)
            | 1;
        COOKIE.store(nonce, Ordering::Relaxed);
        let sh = Shared {
            file,
            mapping,
            base,
            bell,
            seq: 0,
            timeouts: 0,
        };
        let h = sh.header();
        let mut ok = false;
        for _ in 0..200 {
            if h.magic.load(Ordering::Acquire) == MAGIC
                && h.version.load(Ordering::Relaxed) == VERSION
                && h.state.load(Ordering::Acquire) == 1
            {
                ok = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        if !ok {
            tracing::info!("dirty scan: the block is not the helper's; GetWriteWatch answers");
            return None;
        }
        tracing::info!(
            "dirty scan: the helper answers (pid {}, {} slots, {} pages a request)",
            h.helper_pid.load(Ordering::Relaxed),
            h.slots.load(Ordering::Relaxed),
            h.max_pages.load(Ordering::Relaxed)
        );
        Some(sh)
    }

    /// Takes the shared block, connecting on the first call.
    fn shared() -> std::sync::MutexGuard<'static, Option<Shared>> {
        let mut sh = SHARED.lock().unwrap_or_else(|e| e.into_inner());
        if sh.is_none() && !TRIED.swap(true, Ordering::Relaxed) {
            *sh = connect();
            if sh.is_none() {
                DEAD.store(true, Ordering::Relaxed);
            }
        }
        sh
    }

    fn ask_once(ranges: &[(usize, usize)]) -> Option<(Vec<u64>, Vec<(usize, usize)>, bool)> {
        let mut sh = shared();
        sh.as_mut()?.ask(ranges)
    }

    pub(super) fn prefetch(ranges: &[(usize, usize)]) {
        let spans = merge_spans(ranges);
        *SNAP.lock().unwrap_or_else(|e| e.into_inner()) = None;
        if spans.is_empty() || DEAD.load(Ordering::Relaxed) {
            return;
        }
        // Ask chunk by chunk so a refusal late in the list keeps what the
        // earlier chunks answered (each scan's pages are lost otherwise, and
        // GetWriteWatch would have to find them again).
        let mut answered: Vec<(usize, usize)> = Vec::new();
        let mut pages = Vec::new();
        let mut all = Vec::new();
        let mut overflow = false;
        for chunk in spans.chunks(MAX_RANGES) {
            let Some((p, a, o)) = ask_once(chunk) else {
                continue;
            };
            pages.extend_from_slice(&p);
            all.extend_from_slice(&a);
            overflow |= o;
            answered.extend_from_slice(chunk);
        }
        if answered.is_empty() {
            return;
        }
        if overflow {
            for &(start, end) in &answered {
                all.push((start, end));
            }
            pages.clear();
        }
        let spans = merge_spans(&answered);
        *SNAP.lock().unwrap_or_else(|e| e.into_inner()) = Some(Snapshot {
            pages: fold(&pages),
            all,
            spans,
        });
    }

    pub(super) fn written(start: usize, end: usize) -> Option<Vec<(usize, u16)>> {
        if DEAD.load(Ordering::Relaxed) {
            return None;
        }
        if let Some(pages) = SNAP
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|s| s.answer(start, end))
        {
            return Some(pages);
        }
        let (pages, all, overflow) = ask_once(&[(start, end)])?;
        if overflow {
            let mut out = Vec::new();
            expand(start, end, &mut out);
            return Some(merge_parts(out));
        }
        let mut out = fold(&pages);
        for &(a, b) in &all {
            if a < end && start < b {
                expand(a.max(start), b.min(end), &mut out);
            }
        }
        Some(merge_parts(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_matches_the_helper() {
        assert_eq!(std::mem::size_of::<Header>(), HEADER_BYTES);
        assert_eq!(std::mem::size_of::<Slot>(), SLOT_BYTES);
        assert_eq!(SLOTS_OFF, 4096);
        assert_eq!(BUF_OFF, 4096 + 8 * 128);
        assert_eq!(SLOT_BUF_BYTES, 1024 * 24 + 65536 * 8 + 1024 * 16);
        assert_eq!(FILE_BYTES, (BUF_OFF + 8 * SLOT_BUF_BYTES) as u64);
        assert_eq!(MAGIC, 0x4453_4332);
        assert_eq!(VERSION, 2);
    }

    #[test]
    fn pages_fold_into_parts() {
        let out = fold(&[0, 1, 2, 16]);
        assert_eq!(out, vec![(0, 0b111), (1, 0b1)]);
        // The helper answers in page order; folding is not order-bound.
        let out = fold(&[16, 0]);
        assert_eq!(out, vec![(0, 0b1), (1, 0b1)]);
    }

    #[test]
    fn whole_ranges_expand_to_their_pages() {
        const P: usize = crate::watch::PAGE;
        let mut out = Vec::new();
        expand(3 * P + 4096, 4 * P + 2 * 4096, &mut out);
        assert_eq!(out, vec![(3, 0xFFFE), (4, 0b11)]);
        assert_eq!(merge_parts(out), vec![(3, 0xFFFE), (4, 0b11)]);
    }

    #[test]
    fn spans_merge_overlaps_not_gaps() {
        let merged = merge_spans(&[(0, 10), (10, 20), (40, 50), (5, 7), (60, 60)]);
        assert_eq!(merged, vec![(0, 20), (40, 50)]);
    }

    #[test]
    fn a_snapshot_answers_only_inside_its_spans() {
        const P: usize = crate::watch::PAGE;
        let snap = Snapshot {
            pages: vec![(10, 0b11), (11, 0b1)],
            all: vec![(12 * P, 13 * P + 4096)],
            spans: vec![(10 * P, 14 * P)],
        };
        assert_eq!(snap.answer(10 * P, 11 * P).unwrap(), vec![(10, 0b11)]);
        assert_eq!(
            snap.answer(11 * P, 13 * P).unwrap(),
            vec![(11, 0b1), (12, 0xFFFF)]
        );
        // A page half in the whole range keeps only the parts in it.
        assert_eq!(snap.answer(13 * P, 14 * P).unwrap(), vec![(13, 0b1)]);
        assert!(snap.answer(9 * P, 10 * P).is_none());
        assert!(snap.answer(10 * P, 15 * P).is_none());
        // A gap between the asked ranges is not claimed.
        let split = Snapshot {
            pages: vec![],
            all: vec![],
            spans: vec![(0, P), (2 * P, 3 * P)],
        };
        assert!(split.answer(P, 2 * P).is_none());
        assert!(split.answer(0, P).is_some());
    }

    /// The end-to-end smoke: needs the `.so` preloaded and the switch on
    /// (`LD_PRELOAD=native/dirty/libvictory_dirty.so VICTORY_DIRTY_SCAN=1
    /// VICTORY_DIRTY_SHM=/dev/shm/victory-dirty-test`), which `cargo test`
    /// alone does not do; without them the test is a no-op.
    #[cfg(windows)]
    #[test]
    fn the_helper_answers_the_pages_written() {
        use std::ptr::null_mut;
        use windows_sys::Win32::System::Memory::{
            GetWriteWatch, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc,
            VirtualFree,
        };
        /// `MEM_WRITE_WATCH`, from `Win32::System::SystemServices` (not a
        /// feature this crate enables); the value the SDK has.
        const MEM_WRITE_WATCH: u32 = 0x0020_0000;
        if !enabled() || std::env::var_os("VICTORY_DIRTY_SHM").is_none() {
            return;
        }
        let len = 16 * super::super::PAGE;
        // SAFETY: a plain private allocation, freed below.
        let base =
            unsafe { VirtualAlloc(null_mut(), len, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) }
                .cast::<u8>();
        assert!(!base.is_null());
        for at in (0..len).step_by(4096) {
            // SAFETY: inside the allocation.
            unsafe { *base.add(at) = 1 };
        }
        let (start, end) = (base as usize, base as usize + len);
        prefetch(&[(start, end)]);
        clear();
        let writes = [5usize, 6, 70];
        for &page in &writes {
            // SAFETY: inside the allocation, a 4 KiB page each.
            unsafe { *base.add(page * 4096) = 2 };
        }
        let got = written(start, end).expect("the helper answers its own process");
        let mut pages: Vec<usize> = got
            .iter()
            .flat_map(|&(page, parts)| {
                (0..super::super::PARTS)
                    .filter(move |k| parts >> k & 1 != 0)
                    .map(move |k| page * super::super::PARTS + k)
            })
            .collect();
        pages.sort_unstable();
        pages.dedup();
        let want: Vec<usize> = writes.iter().map(|&p| start / 4096 + p).collect();
        assert_eq!(pages, want, "the scan's pages: {got:?}");
        // The scan re-arms: nothing was written since.
        assert!(
            written(start, end).unwrap().is_empty(),
            "a page reported once is not written any more"
        );
        // The kernel's write watch still sees the same memory (the fallback
        // path when the helper is gone): registering it must not hide writes.
        let wlen = 8 * super::super::PAGE;
        // SAFETY: a second private allocation, write-watched, freed below.
        let w = unsafe {
            VirtualAlloc(
                null_mut(),
                wlen,
                MEM_COMMIT | MEM_RESERVE | MEM_WRITE_WATCH,
                PAGE_READWRITE,
            )
        }
        .cast::<u8>();
        assert!(!w.is_null());
        for at in (0..wlen).step_by(4096) {
            // SAFETY: inside the allocation.
            unsafe { *w.add(at) = 1 };
        }
        prefetch(&[(w as usize, w as usize + wlen)]);
        clear();
        // Drain what the touch left dirty in the kernel's own watch.
        let mut found = [0usize; 4096];
        let mut count = 4096usize;
        let mut granularity = 0u32;
        // SAFETY: `found` holds `count` entries; the range is this allocation.
        let rc = unsafe {
            GetWriteWatch(
                1,
                w.cast(),
                wlen,
                found.as_mut_ptr().cast(),
                &mut count,
                &mut granularity,
            )
        };
        assert_eq!(rc, 0);
        // SAFETY: inside the allocation.
        unsafe { *w.add(3 * 4096) = 7 };
        let mut count = 4096usize;
        // SAFETY: as above; one write after the reset.
        let rc = unsafe {
            GetWriteWatch(
                1,
                w.cast(),
                wlen,
                found.as_mut_ptr().cast(),
                &mut count,
                &mut granularity,
            )
        };
        assert_eq!(rc, 0);
        assert_eq!(count, 1, "GetWriteWatch after registration: {count} pages");
        assert_eq!(found[0], w as usize + 3 * 4096);
        // SAFETY: both came from VirtualAlloc above.
        unsafe {
            VirtualFree(base.cast(), 0, MEM_RELEASE);
            VirtualFree(w.cast(), 0, MEM_RELEASE);
        }
    }
}
