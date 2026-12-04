//! Host memory for the textures the title fills, and for their staging
//! buffers, cut from blocks made once.
//!
//! Each such texture had an allocation of its own and its staging buffer
//! another. On an RX 7900 XTX an allocation takes about 310 microseconds
//! whatever its size, on one thread (`texture::allocation_costs`), and a
//! texture cut from a block 6: the pass that makes the textures shaders
//! pick by index (`draw.rs` `heap_textures`) got through 350-500 of the
//! 24,000 queued when the world loads in each of its 250 ms turns, some
//! forty seconds of a world without its textures.
//! `VICTORY_TEXTURE_POOL=0` makes every one an allocation of its own again.
//!
//! `VICTORY_POOL_REUSE=1` lets textures the card has no room for (`room`)
//! take free places of partly filled blocks instead of waiting for room that
//! never comes: no block is made and no more of the card's memory is taken
//! ([`Pool::take_for_texture`], ported from dakisback2/VIctory-Nvidia-Linux
//! 85b0b11b). Off by default: as before.
//!
//! A piece given back is used again only two seconds later (nothing the card
//! was told before that is still running: Windows resets a card that takes
//! that long over one submission), and by then no list names it (the owners' rule, as for allocations of their own): a
//! texture's piece comes back when the last reference to the host texture
//! goes (an object of ours the texture holds says so), a staging buffer's
//! when the last list that recorded its copy is reset.

use std::collections::{BTreeMap, VecDeque};
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

/// Bytes of a block; pieces of more than half of one are not pooled (with
/// blocks made ahead, [`ahead`]: of more than one).
const BLOCK: u64 = 64 << 20;
/// Blocks with nothing in them that are kept.
const SPARE: usize = 2;
/// The same while the card has room ([`room`]): 4 GiB of them.
const SPARE_KEPT: usize = 64;
/// The same of blocks of staging buffers, which are the PC's memory: run
/// crash-1 held 5.2 GB of them.
const STAGING_KEPT: usize = 8;
/// How many are kept now.
static SPARES: AtomicUsize = AtomicUsize::new(SPARE);

/// Sets how many empty blocks stay, by the card's memory (budget and use):
/// [`SPARE_KEPT`] below 85 % ([`crate::host::keep_freed`]), else [`SPARE`].
/// Asked once a second.
pub(crate) fn room(memory: Option<[u64; 4]>) {
    let pressure = crate::residency::pressured();
    let limit = spares(memory, crate::host::keep_freed() && !pressure);
    SPARES.store(limit, Ordering::Relaxed);
    let tick = now();
    // A full pool can become idle while another subsystem needs the VRAM.
    // A busy allocator observes the new limit on its next allocation or tick.
    if let Ok(mut pool) = TEXTURES.try_lock() {
        pool.reclaim(tick, limit, true);
    }
    if let Ok(mut pool) = STAGING.try_lock() {
        let staging_limit = if crate::residency::critical_commit() {
            0
        } else if pressure {
            1
        } else {
            limit
        };
        pool.reclaim(tick, staging_limit, true);
    }
}

fn spares(memory: Option<[u64; 4]>, keep: bool) -> usize {
    match memory {
        Some([budget, used, ..]) if keep && u128::from(used) * 100 < u128::from(budget) * 85 => kept_for(budget),
        _ => SPARE,
    }
}

/// Empty blocks kept while the card has room: [`SPARE_KEPT`], or below a
/// 12 GiB budget a tenth of it (an 8 GB card's 5.4 GB: 8 blocks, where 64
/// were 4 GiB of empty blocks on it).
fn kept_for(budget: u64) -> usize {
    if budget >= 12 << 30 {
        return SPARE_KEPT;
    }
    ((budget / 10 / BLOCK) as usize).clamp(SPARE, SPARE_KEPT)
}

/// What a piece given back waits for besides [`REST`]: every submission
/// begun or queued when it came back has finished, [`crate::host::bury_lag`]
/// more after them, and [`SETTLE`] ms. Then
/// nothing the card was told before is still running (as [`REST`] is meant
/// to make sure of) and the piece is used again. With [`REST`] alone, the
/// pieces of the textures and staging buffers of a world loading at some
/// 1 GB/s rested 2.5 s each: 4.1 GB of texture blocks and 2.8 GB of staging
/// on an 8 GB card that also shows a desktop (run vtree4, under Proton, where
/// what does not fit is refused and not moved to the PC's memory).
/// `VICTORY_POOL_FENCED=0`: [`REST`] alone, as before.
#[derive(Clone, Copy)]
struct Resting {
    at: u64,
    begun: u64,
}

/// Milliseconds a piece given back rests at least ([`Resting`]).
const SETTLE: u64 = 100;

impl Resting {
    fn now(at: u64) -> Resting {
        Resting { at, begun: crate::host::submissions().0 + crate::queue::queued() }
    }

    fn over(self, now: u64, finished: u64) -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("VICTORY_POOL_FENCED").is_none_or(|v| v != "0"))
            // (Before any submission there is nothing to wait for, and
            // nothing to tell the timer from: it decides.)
            && self.begun > 0
            && now >= self.at + SETTLE
            // With the same margin as objects let go ([`crate::host::retire`]).
            && finished.saturating_sub(crate::host::bury_lag()) >= self.begun
    }
}

/// Milliseconds until a piece given back is used again. (It was three
/// frames, a tenth of a second while the title shows a loading screen at 30
/// a second, with up to 18 submissions in the air.)
const REST: u64 = 2500;

fn now() -> u64 {
    crate::host::now_ms()
}

pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_TEXTURE_POOL").is_none_or(|v| v != "0"))
}

/// How many blocks of textures are made ahead, so that one has been there
/// for a while when its first piece is taken (`VICTORY_RIPE_BLOCKS`, 12;
/// 0: none, and new blocks are used at once, as before).
///
/// A page fault of lists already on the card, in a texture made the same
/// tenth of a second as the first piece of a block made for it, lost the
/// device in runs n08 and n11 (2026-11-25): the title gives a slot that
/// those lists read by index a new texture. Why the card does not have the
/// new block's addresses yet is not known (n11 waited for `MakeResident`;
/// `indirect::tests::new_blocks_under_readers` never loses it). A block that
/// every submission begun before its making has left behind ([`Ripe`]) has
/// no such lists: pieces are cut from those first.
fn ahead() -> usize {
    static AHEAD: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *AHEAD.get_or_init(|| std::env::var("VICTORY_RIPE_BLOCKS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(12))
}

/// Submissions begun and finished ([`crate::host::submissions`]), and how
/// many blocks to make ahead (0: every block is ripe at once).
#[derive(Clone, Copy)]
struct Ripe {
    started: u64,
    finished: u64,
    ahead: usize,
}

impl Ripe {
    const ALL: Ripe = Ripe { started: 0, finished: 0, ahead: 0 };

    fn now() -> Ripe {
        let (started, finished) = crate::host::submissions();
        // Not more than are kept ([`room`]): they would go and be made again.
        Ripe { started, finished, ahead: ahead().min(SPARES.load(Ordering::Relaxed)) }
    }

    fn is<B>(self, block: &Block<B>) -> bool {
        self.ahead == 0 || block.made <= self.finished
    }
}

/// Pieces cut from blocks that were not ripe, for want of a ripe one.
static UNRIPE: AtomicU64 = AtomicU64::new(0);

/// The free ranges of a block: start and length, never two that touch.
struct Ranges(BTreeMap<u64, u64>);

impl Ranges {
    fn new(size: u64) -> Ranges {
        Ranges(BTreeMap::from([(0, size)]))
    }

    /// The lowest place for `len` bytes at a multiple of `align`.
    fn take(&mut self, len: u64, align: u64) -> Option<u64> {
        let (start, size, at) = self.0.iter().find_map(|(&start, &size)| {
            let at = start.next_multiple_of(align);
            (at + len <= start + size).then_some((start, size, at))
        })?;
        self.0.remove(&start);
        if at > start {
            self.0.insert(start, at - start);
        }
        if at + len < start + size {
            self.0.insert(at + len, start + size - at - len);
        }
        Some(at)
    }

    fn give(&mut self, mut start: u64, mut len: u64) {
        if let Some((&before, &size)) = self.0.range(..start).next_back()
            && before + size == start
        {
            self.0.remove(&before);
            (start, len) = (before, len + size);
        }
        if let Some(size) = self.0.remove(&(start + len)) {
            len += size;
        }
        self.0.insert(start, len);
    }

    fn whole(&self, size: u64) -> bool {
        self.0.get(&0) == Some(&size)
    }

    /// Whether [`Ranges::take`] would find a place for `len` bytes at a
    /// multiple of `align`.
    fn fits(&self, len: u64, align: u64) -> bool {
        self.0.iter().any(|(&start, &size)| start.next_multiple_of(align) + len <= start + size)
    }

    /// The free bytes.
    fn bytes(&self) -> u64 {
        self.0.values().sum()
    }
}

/// A part of a block.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Piece {
    block: usize,
    start: u64,
    len: u64,
}

struct Block<B> {
    memory: B,
    free: Ranges,
    /// The end of the highest piece ever taken: above it the memory is as
    /// it was made (zeros).
    used_to: u64,
    /// The newest submission begun when it was made ([`Ripe`]).
    made: u64,
    /// When that was (ms).
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    since: u64,
    /// A place of it was taken past the card's line, in the free space of a
    /// block already partly filled ([`Pool::take_existing`],
    /// `VICTORY_POOL_REUSE`). It goes with the block: a heap made in its
    /// place is no block of the line until a place of its own is taken.
    reused: bool,
}

struct Pool<B> {
    /// `None`: a block let go, its place to be used again.
    blocks: Vec<Option<Block<B>>>,
    /// Pieces given back: when each may be used again at the latest, the
    /// submissions begun (and queued) when it came back ([`Resting`]), and
    /// the piece.
    resting: VecDeque<(u64, Resting, Piece)>,
    /// The empty blocks it was last told to keep, and the most it keeps.
    spare: usize,
    most: usize,
    retry_growth_at: u64,
}

impl<B: Clone> Pool<B> {
    const fn new(most: usize) -> Pool<B> {
        Pool { blocks: Vec::new(), resting: VecDeque::new(), spare: 0, most, retry_growth_at: 0 }
    }

    /// A piece of `len` bytes and the memory it lies in, and whether that
    /// part was ever used before; `make` makes a block when none has room.
    fn take(&mut self, len: u64, align: u64, now: u64, make: impl FnMut() -> Option<B>) -> Option<(Piece, B, bool)> {
        self.take_ripe(len, align, now, Ripe::ALL, make)
    }

    /// The same from a block that is ripe, if one has room; `make` makes one
    /// ahead too, when few are empty.
    fn take_ripe(
        &mut self,
        len: u64,
        align: u64,
        now: u64,
        ripe: Ripe,
        mut make: impl FnMut() -> Option<B>,
    ) -> Option<(Piece, B, bool)> {
        // With blocks made ahead, what would be an allocation of its own (and
        // new when the card first reads it) lies in one of those too.
        if len == 0 || len > if ripe.ahead > 0 { BLOCK } else { BLOCK / 2 } {
            return None;
        }
        self.rested(now);
        let mut found = None;
        for (i, block) in self.blocks.iter_mut().enumerate() {
            if let Some(block) = block
                && ripe.is(block)
                && let Some(start) = block.free.take(len, align)
            {
                found = Some((i, start));
                break;
            }
        }
        if found.is_none() && ripe.ahead > 0 {
            // The one that has been there the longest.
            let mut unripe: Vec<(u64, usize)> =
                self.blocks.iter().enumerate().filter_map(|(i, b)| Some((b.as_ref()?.made, i))).collect();
            unripe.sort_unstable();
            found = unripe.into_iter().find_map(|(_, i)| Some((i, self.blocks[i].as_mut()?.free.take(len, align)?)));
        }
        // A failed 64 MiB block must not trigger another driver call for each
        // small texture. Existing free ranges remain usable during backoff.
        let (i, start) = match found {
            Some(found) => found,
            None => {
                let memory = self.grow(now, &mut make)?;
                let i = self.add(memory, ripe.started);
                (i, self.blocks[i].as_mut()?.free.take(len, align)?)
            }
        };
        if ripe.ahead > 0 {
            if !ripe.is(self.blocks[i].as_ref()?) {
                let n = UNRIPE.fetch_add(1, Ordering::Relaxed) + 1;
                if n.is_power_of_two() {
                    tracing::info!("textures cut from blocks made while lists ran that still run: {n}");
                }
            }
            let empty = self.blocks.iter().flatten().filter(|b| b.free.whole(BLOCK)).count();
            if empty < ripe.ahead
                && let Some(memory) = self.grow(now, &mut make)
            {
                self.add(memory, ripe.started);
            }
        }
        let block = self.blocks[i].as_mut()?;
        let again = start < block.used_to;
        block.used_to = block.used_to.max(start + len);
        Some((Piece { block: i, start, len }, block.memory.clone(), again))
    }

    /// A piece of `len` bytes from a ripe block that is partly filled
    /// already, the fullest that has room: no block is made, and no empty
    /// block (which [`Pool::reclaim`] may give back to the card) is taken.
    /// `None`: no such block ("the pool's line is the whole of its memory"):
    /// the texture waits, as one the card has no room for
    /// ([`Pool::take_for_texture`]). From dakisback2/VIctory-Nvidia-Linux
    /// 85b0b11b.
    fn take_existing(&mut self, len: u64, align: u64, now: u64, ripe: Ripe) -> Option<(Piece, B, bool)> {
        // Pieces of more than half a block are not cut from a place left in
        // one: a hole that size would be an allocation of its own.
        if len == 0 || len > BLOCK / 2 {
            return None;
        }
        self.rested(now);
        let i = self
            .blocks
            .iter()
            .enumerate()
            .filter_map(|(i, b)| {
                let b = b.as_ref()?;
                (ripe.is(b) && !b.free.whole(BLOCK) && b.free.fits(len, align)).then_some((b.free.bytes(), i))
            })
            .min()?
            .1;
        let block = self.blocks[i].as_mut()?;
        let start = block.free.take(len, align)?;
        let again = start < block.used_to;
        block.used_to = block.used_to.max(start + len);
        block.reused = true;
        Some((Piece { block: i, start, len }, block.memory.clone(), again))
    }

    /// A piece for a texture of `len` bytes: a free place of a partly filled
    /// block while this thread is past the card's line with
    /// `VICTORY_POOL_REUSE=1` ([`take_existing`], [`reuse_only`]), else as
    /// before ([`Pool::take_ripe`], which makes blocks).
    fn take_for_texture(
        &mut self,
        len: u64,
        align: u64,
        now: u64,
        ripe: Ripe,
        make: impl FnMut() -> Option<B>,
    ) -> Option<(Piece, B, bool)> {
        if reuse_only() {
            self.take_existing(len, align, now, ripe)
        } else {
            self.take_ripe(len, align, now, ripe, make)
        }
    }

    fn grow(&mut self, now: u64, make: &mut impl FnMut() -> Option<B>) -> Option<B> {
        if now < self.retry_growth_at {
            return None;
        }
        let block = make();
        if block.is_none() {
            self.retry_growth_at = now.saturating_add(500);
        }
        block
    }

    fn add(&mut self, memory: B, made: u64) -> usize {
        let i = match self.blocks.iter().position(Option::is_none) {
            Some(i) => i,
            None => {
                self.blocks.push(None);
                self.blocks.len() - 1
            }
        };
        self.blocks[i] = Some(Block {
            memory,
            free: Ranges::new(BLOCK),
            used_to: 0,
            made,
            since: crate::host::now_ms(),
            reused: false,
        });
        i
    }

    fn give(&mut self, piece: Piece, now: u64) {
        self.resting.push_back((now + REST, Resting::now(now), piece));
    }

    /// Makes the pieces that rested long enough free, and lets go of empty
    /// blocks past [`SPARE`].
    fn rested(&mut self, now: u64) {
        self.reclaim(now, SPARES.load(Ordering::Relaxed), false);
    }

    fn reclaim(&mut self, now: u64, limit: usize, sweep: bool) {
        let mut any = false;
        let finished = crate::host::submissions().1;
        while let Some(&(ready, resting, piece)) = self.resting.front()
            && (ready <= now || resting.over(now, finished))
        {
            self.resting.pop_front();
            if let Some(block) = self.blocks[piece.block].as_mut() {
                block.free.give(piece.start, piece.len);
                any |= block.free.whole(BLOCK);
            }
        }
        // (Without a piece given back too, once there is less room.)
        let most = limit.min(self.most);
        let previous = std::mem::replace(&mut self.spare, most);
        if sweep || any || most < previous {
            let mut spare = 0;
            for block in &mut self.blocks {
                if block.as_ref().is_some_and(|b| b.free.whole(BLOCK)) {
                    spare += 1;
                    if spare > most {
                        *block = None;
                    }
                }
            }
        }
    }

    fn blocks(&self) -> usize {
        self.blocks.iter().flatten().count()
    }

    /// The blocks that hold a place taken past the card's line
    /// ([`Pool::take_existing`], [`reuse_report`]): they go with them when
    /// the pool gives a block back.
    fn reused_blocks(&self) -> usize {
        self.blocks.iter().flatten().filter(|b| b.reused).count()
    }
}

/// A mapped upload buffer's memory.
#[derive(Clone)]
struct Upload(ID3D12Resource, *mut u8);
// SAFETY: the mapping is written by the owners of its pieces, each its own.
unsafe impl Send for Upload {}

static TEXTURES: Mutex<Pool<ID3D12Heap>> = Mutex::new(Pool::new(SPARE_KEPT));
static STAGING: Mutex<Pool<Upload>> = Mutex::new(Pool::new(STAGING_KEPT));

fn lock<T>(m: &'static Mutex<T>) -> std::sync::MutexGuard<'static, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Bytes of the pieces textures hold now.
static HELD: AtomicU64 = AtomicU64::new(0);

/// Bytes of the texture blocks no texture holds: the card's memory in use
/// by us that new textures take first.
pub(crate) fn texture_room() -> u64 {
    (lock(&TEXTURES).blocks() as u64 * BLOCK).saturating_sub(HELD.load(Ordering::Relaxed))
}

/// Whether textures past the card's line may take free places of partly
/// filled blocks (`VICTORY_POOL_REUSE=1`; off by default: as before). Read
/// once. Ported from dakisback2/VIctory-Nvidia-Linux 85b0b11b through
/// dfmbrollins/victory-linux-nvidia 257e009.
pub(crate) fn reuse_places() -> bool {
    #[cfg(test)]
    if let Some(on) = POOL_REUSE_HERE.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_POOL_REUSE").is_some_and(|v| v == "1"))
}

#[cfg(test)]
thread_local! {
    /// For a test's thread alone: [`reuse_places`].
    pub(crate) static POOL_REUSE_HERE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Free bytes in partly filled ripe blocks of `pool`: room a texture can
/// take without any more of the card's memory. (What has rested long enough
/// is free first, as [`Pool::take_existing`] would find it.)
fn reusable_bytes<B: Clone>(pool: &mut Pool<B>, ripe: Ripe) -> u64 {
    pool.rested(now());
    pool.blocks
        .iter()
        .flatten()
        .filter(|b| ripe.is(b) && !b.free.whole(BLOCK))
        .map(|b| b.free.bytes())
        .sum()
}

/// [`reusable_bytes`] of the texture pool (`VICTORY_POOL_REUSE`): 0 without
/// the pool, which has no blocks then.
pub(crate) fn texture_reusable_bytes() -> u64 {
    if !on() {
        return 0;
    }
    reusable_bytes(&mut lock(&TEXTURES), Ripe::now())
}

/// Whether the texture pass may still make textures past the card's line
/// (`room` false): the switch is on ([`reuse_places`]) and at least 64 KiB
/// lies free in the pool's partly filled blocks
/// ([`texture_reusable_bytes`]). From dakisback2/VIctory-Nvidia-Linux
/// 85b0b11b: the card had no room for new textures while 0.8-1.0 GB of its
/// blocks lay free.
pub(crate) fn reuse_room() -> bool {
    reuse_places() && texture_reusable_bytes() >= 64 << 10
}

thread_local! {
    /// [`reuse_only_while`] on this thread: textures are held to the free
    /// places of partly filled blocks ([`Pool::take_for_texture`]).
    static REUSE_ONLY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// A texture asked for in that mode was not made ([`take_reuse_deferred`]).
    static REUSE_DEFERRED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether this thread's textures are held to the free places of partly
/// filled blocks ([`reuse_only_while`]).
pub(crate) fn reuse_only() -> bool {
    REUSE_ONLY.get()
}

/// Takes this thread's textures into, or out of, the mode in which they may
/// only take free places of partly filled blocks: no block is made, and
/// nothing is made outside the pool. For a card with no room left by its
/// budget whose blocks still have free places ([`reuse_room`], `draw.rs`
/// `heap_textures`). Restores what it was when the guard is dropped.
pub(crate) fn reuse_only_while(on: bool) -> impl Drop {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            REUSE_ONLY.set(self.0);
        }
    }
    Reset(REUSE_ONLY.replace(on))
}

pub(crate) fn note_reuse_deferred() {
    REUSE_DEFERRED.set(true);
}

/// A slot was held back for about four seconds past the card's line, its
/// texture finding no free place in the pool's blocks
/// (`draw.rs` `heap_textures`, [`reuse_report`]).
pub(crate) fn reuse_held() {
    REUSE_HELD.fetch_add(1, Ordering::Relaxed);
}

/// Whether a texture asked for since the last call was not made in that
/// mode; clears it.
pub(crate) fn take_reuse_deferred() -> bool {
    REUSE_DEFERRED.replace(false)
}

/// [`take_reuse_deferred`] without clearing it: whether the texture just
/// asked for was held back (`crate::resource` `hosted`, which must not mark
/// it refused then).
pub(crate) fn reuse_deferred() -> bool {
    REUSE_DEFERRED.get()
}

/// Since the start: bytes placed in free places of partly filled blocks, and
/// slots held back there for want of one. The blocks that hold such places
/// are counted where they are, in the pool ([`Pool::reused_blocks`]), so that
/// one given back to the card is no longer counted.
static REUSE_BYTES: AtomicU64 = AtomicU64::new(0);
static REUSE_HELD: AtomicU64 = AtomicU64::new(0);

/// For the per-frame line, with `VICTORY_POOL_REUSE=1`: what the switch
/// placed past the card's line and what it held back; nothing when it is
/// off, so that the line reads as before.
pub(crate) fn reuse_report() -> String {
    if !reuse_places() {
        return String::new();
    }
    let mb = REUSE_BYTES.load(Ordering::Relaxed) >> 20;
    let blocks = lock(&TEXTURES).reused_blocks();
    let held = REUSE_HELD.load(Ordering::Relaxed);
    format!(
        "; past the card's line in free places of the pool's blocks: {mb} MB placed since the start, \
         {blocks} blocks still holding some, {held} held back as finding none (VICTORY_POOL_REUSE)"
    )
}

/// For the per-frame line, with `VICTORY_POOL_REUSE=1`: how much of the free
/// space in texture blocks lies in partly filled ones, which a texture may
/// take past the line ([`texture_reusable_bytes`]); nothing when the switch
/// is off.
pub(crate) fn reusable_report() -> String {
    if !reuse_places() {
        return String::new();
    }
    let mb = texture_reusable_bytes() >> 20;
    format!("; {mb} MB of it lies in partly filled blocks (VICTORY_POOL_REUSE)")
}

/// For the memory line: blocks of textures and of staging buffers, in MiB.
#[cfg(feature = "diagnostics")]
pub(crate) fn memory() -> [u64; 2] {
    [lock(&TEXTURES).blocks() as u64 * (BLOCK >> 20), lock(&STAGING).blocks() as u64 * (BLOCK >> 20)]
}

/// Part of a block of mapped upload memory, back in the pool when dropped.
pub(crate) struct StagingPiece(Piece);

impl Drop for StagingPiece {
    fn drop(&mut self) {
        lock(&STAGING).give(self.0, now());
    }
}

/// `bytes` of upload memory, all zeros: the buffer it lies in, where in
/// that buffer, and its mapping. `None`: not pooled.
pub(crate) fn staging(host: &crate::host::Host, bytes: u64) -> Option<(StagingPiece, ID3D12Resource, u64, *mut u8)> {
    if !on() {
        return None;
    }
    // Copies from a buffer begin at multiples of 512.
    let bytes = bytes.next_multiple_of(512);
    let (piece, memory, again) = lock(&STAGING).take(bytes, 512, now(), || {
        // Only gate speculative bindless prefetch on staging-pool growth
        // headroom; table-bound textures and decoration bakes are sampled
        // immediately and would otherwise read uninitialized/reused VRAM.
        let speculative = crate::texture::PICKING.get().is_some() && !crate::texture::BAKING.get();
        if speculative && !crate::residency::allow_staging_growth(false) {
            return None;
        }
        let (buffer, data) = host.upload_buffer(BLOCK)?;
        crate::host::name(&buffer, || "staging of textures (a block)".into());
        Some(Upload(buffer, data))
    })?;
    let owned = StagingPiece(piece);
    // SAFETY: the piece lies in the block's mapping.
    let data = unsafe { memory.1.add(piece.start as usize) };
    if again {
        // What is not detiled into it (an unmapped texture) uploads zeros,
        // as from a buffer of its own.
        // SAFETY: the piece is ours alone.
        unsafe { std::ptr::write_bytes(data, 0, bytes as usize) };
    }
    Some((owned, memory.0, piece.start, data))
}

/// An object the host texture holds and releases when it goes: its piece
/// is free then.
#[repr(C)]
struct Reclaim {
    methods: &'static [*const (); 3],
    references: AtomicU32,
    piece: Piece,
}

struct Methods([*const (); 3]);
// SAFETY: function addresses only.
unsafe impl Sync for Methods {}

static RECLAIM: Methods = Methods([query as *const (), add_ref as *const (), release as *const ()]);

unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    const E_NOINTERFACE: HRESULT = HRESULT(0x8000_4002_u32 as i32);
    // SAFETY: COM's arguments.
    unsafe {
        if out.is_null() {
            return HRESULT(0x8000_4003_u32 as i32);
        }
        if iid.as_ref().is_some_and(|iid| *iid == IUnknown::IID) {
            add_ref(this);
            *out = this;
            return HRESULT(0);
        }
        *out = std::ptr::null_mut();
    }
    E_NOINTERFACE
}

unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
    // SAFETY: one of ours, alive while a reference to it is.
    unsafe { (*this.cast::<Reclaim>()).references.fetch_add(1, Ordering::Relaxed) + 1 }
}

unsafe extern "system" fn release(this: *mut c_void) -> u32 {
    // SAFETY: as above; the last reference frees the box it was made as.
    unsafe {
        let left = (*this.cast::<Reclaim>()).references.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            let gone = Box::from_raw(this.cast::<Reclaim>());
            HELD.fetch_sub(gone.piece.len, Ordering::Relaxed);
            lock(&TEXTURES).give(gone.piece, now());
        }
        left
    }
}

/// Textures made in the last second ([`fresh`]), and when.
static RECENT: Mutex<VecDeque<(usize, u64)>> = Mutex::new(VecDeque::new());

/// Whether `texture` was made in a block in the last second.
pub(crate) fn fresh(texture: &ID3D12Resource) -> bool {
    let raw = texture.as_raw() as usize;
    let since = now().saturating_sub(1000);
    RECENT.lock().unwrap_or_else(|e| e.into_inner()).iter().rev().take_while(|r| r.1 >= since).any(|r| r.0 == raw)
}

fn made_now(texture: &ID3D12Resource) {
    let now = now();
    let mut recent = RECENT.lock().unwrap_or_else(|e| e.into_inner());
    while recent.front().is_some_and(|r| r.1 + 1000 < now) {
        recent.pop_front();
    }
    recent.push_back((texture.as_raw() as usize, now));
}

/// Makes `texture` give `piece` back when the last reference to it goes.
fn give_back_with(texture: &ID3D12Resource, piece: Piece) {
    const KEY: GUID = GUID::from_u128(0x6f0e2f0c_5a59_4b1e_9a3f_7f4d2c9be713);
    let made = Box::into_raw(Box::new(Reclaim { methods: &RECLAIM.0, references: AtomicU32::new(1), piece }));
    // SAFETY: a COM object of ours with one reference, which this takes and
    // drops at the end; the texture takes its own.
    unsafe {
        let object = IUnknown::from_raw(made.cast());
        if texture.SetPrivateDataInterface(&KEY, &object).is_err() {
            // Never given back: the piece stays taken, nothing is reused
            // under a texture that may be alive.
            std::mem::forget(object);
        }
    }
}

/// A texture of `desc` (no target, depth or unordered access) in a block;
/// `None`: not pooled, or the host refused.
///
/// # Safety
/// `desc` is a valid description.
pub(crate) unsafe fn texture(
    device: &ID3D12Device,
    desc: *const D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
) -> Option<ID3D12Resource> {
    if !on() {
        return None;
    }
    // Small textures lie at multiples of 4 KiB where the host allows it
    // (the top mip is 64 KiB at most): 64 KiB each otherwise.
    // SAFETY: the caller's description.
    let mut d = unsafe { *desc };
    d.Alignment = u64::from(D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT);
    // SAFETY: plain queries.
    let mut info = unsafe { device.GetResourceAllocationInfo(0, &[d]) };
    if info.SizeInBytes == u64::MAX || info.Alignment != d.Alignment {
        d.Alignment = 0;
        info = unsafe { device.GetResourceAllocationInfo(0, &[d]) };
    }
    if info.SizeInBytes == u64::MAX {
        return None;
    }
    let reuse = reuse_only();
    #[cfg_attr(not(feature = "diagnostics"), allow(unused_variables))]
    let (piece, heap, again) = lock(&TEXTURES).take_for_texture(info.SizeInBytes, info.Alignment.max(1), now(), Ripe::now(), || {
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: BLOCK,
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Alignment: 0,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES | crate::host::not_resident(),
        };
        let mut heap: Option<ID3D12Heap> = None;
        // SAFETY: plain creation.
        if let Err(e) = unsafe { device.CreateHeap(&desc, &mut heap) } {
            crate::residency::allocation_error(&e);
            tracing::warn!(error = %e, "no block of texture memory");
        }
        if let Some(h) = &heap
            && let Err(e) = crate::host::resident(device, h).and_then(|()| crate::host::mapped(device))
        {
            tracing::warn!(error = %e, "a block of texture memory is not resident");
            return None;
        }
        heap
    })?;
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: the piece is no one else's; the heap lives while a piece of
    // it is taken.
    let result = unsafe { device.CreatePlacedResource(&heap, piece.start, &d, state, None, &mut made) };
    match (result, made) {
        (Ok(()), Some(made)) => {
            HELD.fetch_add(piece.len, Ordering::Relaxed);
            if reuse {
                // Past the line: the bytes of a place taken in a block
                // (`reuse_report`; the block itself counts the place in
                // `take_existing`).
                REUSE_BYTES.fetch_add(piece.len, Ordering::Relaxed);
            }
            give_back_with(&made, piece);
            made_now(&made);
            #[cfg(feature = "diagnostics")]
            {
                crate::book::made(&made, || "a texture in a block".into());
                crate::book::block(&heap, &made, piece.start, BLOCK);
                crate::book::note(made.as_raw() as usize, || {
                    let block = lock(&TEXTURES).blocks.get(piece.block).and_then(Option::as_ref).map(|b| (b.made, b.since));
                    let (submission, since) = block.unwrap_or_default();
                    format!(
                        "; piece {:#x}+{:#x} of block {} {:#x} made {:.1} s before it at submission {submission}, used before: {again}, made at submissions {:?}",
                        piece.start,
                        piece.len,
                        piece.block,
                        heap.as_raw() as usize,
                        now().saturating_sub(since) as f64 / 1e3,
                        crate::host::submissions()
                    )
                });
            }
            Some(made)
        }
        _ => {
            lock(&TEXTURES).give(piece, now());
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_are_cut_aligned_and_join_again() {
        let mut r = Ranges::new(1024);
        assert_eq!(r.take(100, 64), Some(0));
        assert_eq!(r.take(100, 64), Some(128));
        assert_eq!(r.take(28, 4), Some(100));
        assert_eq!(r.take(2000, 4), None);
        r.give(128, 100);
        r.give(0, 100);
        assert!(!r.whole(1024));
        r.give(100, 28);
        assert!(r.whole(1024));
    }

    #[test]
    fn empty_blocks_stay_while_the_card_has_room() {
        const GB: u64 = 1 << 30;
        assert_eq!(spares(Some([100 * GB, 84 * GB, 0, 0]), true), SPARE_KEPT);
        assert_eq!(spares(Some([100 * GB, 85 * GB, 0, 0]), true), SPARE);
        assert_eq!(spares(Some([100 * GB, 10 * GB, 0, 0]), false), SPARE);
        assert_eq!(spares(None, true), SPARE);
        // A small card keeps a tenth of its budget empty, not 4 GiB.
        assert_eq!(spares(Some([5 * GB + GB / 2, GB, 0, 0]), true), 8);
        assert_eq!(spares(Some([GB, 0, 0, 0]), true), SPARE);
    }

    #[test]
    fn a_failed_block_is_not_retried_for_each_small_upload() {
        let mut pool: Pool<u32> = Pool::new(2);
        let calls = std::cell::Cell::new(0);
        let refuse = || { calls.set(calls.get() + 1); None };
        for size in [704008, 179720, 179720, 24080, 48648, 524288, 89616, 351760] {
            assert!(pool.take(size, 512, 12, refuse).is_none());
        }
        assert_eq!(calls.get(), 1);
        assert!(pool.take(24080, 512, 1012, || Some(1)).is_some());
    }

    /// A block of `pool` with `used` bytes taken from its start.
    fn block(pool: &mut Pool<u32>, memory: u32, used: u64) -> usize {
        let i = pool.add(memory, 0);
        if used > 0 {
            assert_eq!(pool.blocks[i].as_mut().unwrap().free.take(used, 4096), Some(0));
        }
        i
    }

    /// The switch off, the free places of a partly filled block are not
    /// offered; past the line with it, the fullest block that has room is
    /// taken, and never an empty one nor a new one.
    #[test]
    fn free_places_of_partly_filled_blocks_are_taken_only_with_the_switch() {
        let mut pool: Pool<u32> = Pool::new(SPARE_KEPT);
        // 1 MiB used, 32 MiB used, and an empty block.
        let roomy = block(&mut pool, 1, 1 << 20);
        let tight = block(&mut pool, 2, 32 << 20);
        let empty = block(&mut pool, 3, 0);
        assert_eq!(reusable_bytes(&mut pool, Ripe::ALL), BLOCK - (1 << 20) + BLOCK - (32 << 20));
        let made = std::cell::Cell::new(0);
        let make = || {
            made.set(made.get() + 1);
            Some(4)
        };
        // As before: the first block with room.
        let off = reuse_only_while(false);
        assert!(!reuse_only());
        let (before, _, _) = pool.take_for_texture(8 << 20, 4096, 0, Ripe::ALL, make).unwrap();
        assert_eq!(before.block, roomy);
        drop(off);
        // Past the line: the fullest block that has room.
        let on = reuse_only_while(true);
        let (after, _, _) = pool.take_for_texture(8 << 20, 4096, 0, Ripe::ALL, make).unwrap();
        assert_eq!(after.block, tight);
        assert_eq!(after.start, 32 << 20, "a place of the block's own, over nothing that lies in it");
        assert_ne!(after.block, empty);
        assert_eq!(made.get(), 0, "no block is made");
        drop(on);
        assert!(!reuse_only());
        assert!(pool.resting.is_empty());
    }

    /// Nothing is made past the line, an empty block (which may be given
    /// back) is no place, and a block made while lists run is none either.
    #[test]
    fn past_the_line_no_block_is_made_and_only_filled_blocks_with_room_are_places() {
        let made = std::cell::Cell::new(0);
        let make = || {
            made.set(made.get() + 1);
            Some(9)
        };
        let on = reuse_only_while(true);
        // An empty block alone.
        let mut spare: Pool<u32> = Pool::new(SPARE_KEPT);
        spare.add(1, 0);
        assert!(spare.take_for_texture(8 << 20, 4096, 0, Ripe::ALL, make).is_none());
        // A block with too little left, and one whose place was made while
        // lists that still run did.
        let mut full: Pool<u32> = Pool::new(SPARE_KEPT);
        let i = block(&mut full, 1, BLOCK - 4096);
        assert!(full.take_for_texture(8 << 20, 4096, 0, Ripe::ALL, make).is_none());
        assert_eq!(full.blocks[i].as_ref().unwrap().free.bytes(), 4096);
        let mut young: Pool<u32> = Pool::new(SPARE_KEPT);
        let j = young.add(1, 5);
        assert_eq!(young.blocks[j].as_mut().unwrap().free.take(1 << 20, 4096), Some(0));
        assert!(young.take_existing(8 << 20, 4096, 0, Ripe { started: 5, finished: 4, ahead: 1 }).is_none());
        assert!(young.take_existing(8 << 20, 4096, 0, Ripe { started: 6, finished: 5, ahead: 1 }).is_some());
        // Pieces of more than half a block are never cut from a place left
        // in one.
        assert!(young.take_existing(BLOCK / 2 + 4096, 4096, 0, Ripe::ALL).is_none());
        assert_eq!(made.get(), 0, "no block is made");
        drop(on);
    }

    /// A piece given back is no place before it has rested, and a piece no
    /// one gave back is never taken.
    #[test]
    fn a_resting_piece_of_a_block_is_no_place_for_a_texture_past_the_line() {
        let _on = reuse_only_while(true);
        let mut pool: Pool<u32> = Pool::new(SPARE_KEPT);
        let (live, _, _) = pool.take(BLOCK / 2, 4096, 0, || Some(1)).unwrap();
        let (resting, _, _) = pool.take(BLOCK / 4, 4096, 0, || Some(1)).unwrap();
        assert_eq!((live.block, live.start, resting.start), (0, 0, BLOCK / 2));
        pool.give(resting, 100);
        let (p, _, _) = pool.take_existing(BLOCK / 4, 4096, 100 + REST - 1, Ripe::ALL).unwrap();
        assert_eq!((p.block, p.start), (0, 3 * BLOCK / 4), "not the resting place, and never the live one");
        assert!(pool.take_existing(4096, 4096, 100 + REST - 1, Ripe::ALL).is_none());
        let (q, _, again) = pool.take_existing(BLOCK / 4, 4096, 100 + REST, Ripe::ALL).unwrap();
        assert_eq!((q.block, q.start, again), (resting.block, resting.start, true));
    }

    /// The line counts the blocks of the pool that hold such places, not the
    /// addresses of every block that ever held one: a block given back to the
    /// card is no longer counted, and a heap made in its place is no block of
    /// the line until a place of its own is taken.
    #[test]
    fn the_blocks_that_hold_places_taken_past_the_line_go_with_them() {
        let mut pool: Pool<u32> = Pool::new(SPARE_KEPT);
        let (live, _, _) = pool.take(1 << 20, 4096, 0, || Some(1)).unwrap();
        let (p, _, _) = pool.take_existing(8 << 20, 4096, 0, Ripe::ALL).unwrap();
        assert_eq!(p.block, live.block);
        assert_eq!(pool.reused_blocks(), 1);
        // Both pieces come back, and the block, whole and past the spares, is
        // given back to the card.
        pool.give(live, 0);
        pool.give(p, 0);
        pool.reclaim(REST, 0, true);
        assert_eq!(pool.blocks(), 0);
        assert_eq!(pool.reused_blocks(), 0);
        // A block made in its place starts uncounted.
        block(&mut pool, 2, 1 << 20);
        assert_eq!(pool.reused_blocks(), 0);
        assert!(pool.take_existing(8 << 20, 4096, 0, Ripe::ALL).is_some());
        assert_eq!(pool.reused_blocks(), 1);
        // The line's side of it: nothing is counted but what was placed and
        // what was held back, and no hold without `texture_slot_held`.
        POOL_REUSE_HERE.set(Some(true));
        let line = reuse_report();
        assert!(line.contains("0 MB placed since the start"), "{line}");
        assert!(line.contains("0 blocks still holding some"), "{line}");
        assert!(line.contains("0 held back as finding none"), "{line}");
        POOL_REUSE_HERE.set(None);
    }

    /// `VICTORY_POOL_REUSE=1` is what turns any of it on.
    #[test]
    fn the_pool_reuse_switch_is_off_unless_asked() {
        POOL_REUSE_HERE.set(Some(false));
        assert!(!reuse_places());
        assert!(!reuse_room(), "no free place is looked for, and no block is made, with it off");
        POOL_REUSE_HERE.set(Some(true));
        assert!(reuse_places());
        POOL_REUSE_HERE.set(None);
        assert_eq!(reuse_places(), std::env::var_os("VICTORY_POOL_REUSE").is_some_and(|v| v == "1"));
    }

    #[test]
    fn budget_tick_reclaims_idle_blocks_without_reusing_live_or_resting_pieces() {
        let mut pool = Pool::new(STAGING_KEPT);
        let (held, _, _) = pool.take(BLOCK / 2, 1, 0, || Some(1)).unwrap();
        let (resting, _, _) = pool.take(BLOCK / 2, 1, 0, || Some(2)).unwrap();
        pool.give(resting, 0);
        for i in 0..12 {
            pool.add(i, 0);
        }
        pool.reclaim(0, SPARE_KEPT, true);
        assert_eq!(pool.blocks(), STAGING_KEPT + 1);
        pool.reclaim(REST - 1, SPARE, true);
        assert_eq!(pool.blocks(), SPARE + 1);
        assert_eq!(pool.resting.len(), 1);
        pool.reclaim(REST, 0, true);
        assert_eq!(pool.blocks(), 1);
        assert!(pool.resting.is_empty());
        pool.give(held, REST);
        pool.reclaim(2 * REST, 0, true);
        assert_eq!(pool.blocks(), 0);
    }

    #[test]
    fn pieces_never_overlap_and_rest_before_they_are_used_again() {
        let mut pool: Pool<u32> = Pool::new(SPARE);
        let made = std::cell::Cell::new(0);
        let make = || {
            made.set(made.get() + 1);
            Some(made.get())
        };
        let mut taken: Vec<Piece> = Vec::new();
        for i in 0..500u64 {
            let (p, _, again) = pool.take(65536 * (1 + i % 7), 65536, 0, make).unwrap();
            assert!(!again);
            assert!(taken.iter().all(|q| q.block != p.block || p.start + p.len <= q.start || q.start + q.len <= p.start));
            taken.push(p);
        }
        let blocks = pool.blocks();
        assert!(blocks >= 2);
        // Given back at 10: not used again before 10 + REST.
        let first = taken[0];
        pool.give(first, 10);
        let (p, _, _) = pool.take(first.len, 65536, 10 + REST - 1, make).unwrap();
        assert_ne!((p.block, p.start), (first.block, first.start));
        let (q, _, again) = pool.take(first.len, 65536, 10 + REST, make).unwrap();
        assert_eq!((q.block, q.start, again), (first.block, first.start, true));
        // Everything back: the empty blocks past the spare ones go.
        for p in taken.drain(1..).chain([p, q]) {
            pool.give(p, 20);
        }
        pool.rested(20 + REST);
        assert_eq!(pool.blocks(), blocks.min(SPARE));
        // Too big for a block, and a block that cannot be made.
        assert!(pool.take(BLOCK, 65536, 30, make).is_none());
        let mut none: Pool<u32> = Pool::new(SPARE);
        assert!(none.take(65536, 65536, 0, || None).is_none());
    }

    #[test]
    fn pieces_come_from_blocks_older_than_the_lists_that_run() {
        let mut pool: Pool<u64> = Pool::new(SPARE_KEPT);
        let made = std::cell::Cell::new(0);
        let make = || {
            made.set(made.get() + 1);
            Some(made.get())
        };
        let at = |started, finished| Ripe { started, finished, ahead: 2 };
        let take = |pool: &mut Pool<u64>, ripe| pool.take_ripe(BLOCK / 2, 65536, 0, ripe, make).unwrap().1;
        // Nothing runs: at once, and two are made ahead, one a time.
        assert_eq!(take(&mut pool, at(0, 0)), 1);
        assert_eq!(made.get(), 2);
        assert_eq!(take(&mut pool, at(0, 0)), 1);
        assert_eq!(made.get(), 3);
        // 4 is made while submission 5 runs.
        assert_eq!(take(&mut pool, at(5, 4)), 2);
        assert_eq!(made.get(), 4);
        assert_eq!(take(&mut pool, at(5, 4)), 2);
        assert_eq!(take(&mut pool, at(6, 4)), 3);
        assert_eq!(take(&mut pool, at(6, 4)), 3);
        // None is ripe: the oldest; it is ripe once 5 has finished.
        assert_eq!(take(&mut pool, at(7, 4)), 4);
        assert_eq!(take(&mut pool, at(7, 5)), 4);
        // A whole block's worth too.
        assert_eq!(pool.take_ripe(BLOCK, 65536, 0, at(8, 7), make).unwrap().1, 5);
        // Off: the first with room, whatever its age, none ahead.
        let n = made.get();
        assert_eq!(pool.take(BLOCK / 2, 65536, 0, make).unwrap().1, 6);
        assert_eq!(made.get(), n);
        assert!(pool.take(BLOCK, 65536, 0, make).is_none());
    }

    /// A pooled texture's piece comes back when its last reference goes, not
    /// before; its staging piece begins as zeros.
    #[test]
    fn a_texture_gives_its_piece_back_when_it_goes() {
        let Some(host) = crate::host::host() else { return };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 256,
            Height: 256,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        // SAFETY: a valid description.
        let Some(t) = (unsafe { texture(&host.device, &desc, D3D12_RESOURCE_STATE_COMMON) }) else { return };
        assert_eq!(crate::host::references(&t), 1, "what the texture holds is no reference to it");
        let resting = || lock(&TEXTURES).resting.len();
        let before = resting();
        let other = t.clone();
        drop(t);
        assert_eq!(resting(), before);
        drop(other);
        assert_eq!(resting(), before + 1);
        // SAFETY: the piece's mapping, 4096 bytes of it ours.
        unsafe {
            let (piece, _, at, data) = staging(host, 4096).unwrap();
            assert!(at.is_multiple_of(512));
            std::ptr::write_bytes(data, 0xAB, 4096);
            drop(piece);
            lock(&STAGING).rested(u64::MAX);
            let (_piece, _, _, data) = staging(host, 4096).unwrap();
            assert!((0..4096).all(|i| *data.add(i) == 0));
            // SAFETY: plain query.
            assert!(host.device.GetDeviceRemovedReason().is_ok());
        }
    }
}
