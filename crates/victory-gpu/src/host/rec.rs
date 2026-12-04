//! A host list's D3D12 list, with barrier calls joined
//! (`VICTORY_JOIN_BARRIERS=1`; off by default; A/B-able with
//! `VICTORY_AB=<s>,VICTORY_JOIN_BARRIERS`).
//!
//! Ported from `Vice-Tay`/`VIctory-Hydra` `host/rec.rs`. The state changes the
//! host asks for ([`crate::list::ensure_state`], the aliasing before a
//! texture's first upload) and the title's own barriers wait here instead of
//! going to the list at once; they go, in the order they were asked for, in
//! one call, at the next use of the list for anything else. Every use of the
//! list goes through [`Rec`]'s `Deref`, so nothing is recorded before a
//! barrier asked for earlier. In the donor's replay of capture `replay5`
//! joining the calls that had no work between them saved 2.4 ms of 79.5
//! (2,490 calls joined, 1,619 of them a texture's state change after its
//! upload followed by the next texture's aliasing).
//!
//! What is joined are calls, never the barriers inside them: the entries of a
//! held slice keep their order and their contents. Only UAV barriers are ever
//! dropped against each other (a global one makes narrower ones still held
//! redundant, no command having run between them); a transition or aliasing
//! is never coalesced, and a global `UAV_BARRIER` is never dropped against a
//! resource barrier. When a resource is asked for again while its own barrier
//! is still held, what is held goes first: no call ever carries two state
//! changes of one resource.
//!
//! `VICTORY_BARRIER_SKIP=1` goes further and leaves a global `UAV_BARRIER`
//! out when no shader store was recorded in the list since the last global
//! one sent ([`Rec::wrote`]): with nothing written there is nothing for it to
//! order. What cannot be told apart counts as a store. Transitions and
//! resource UAV barriers are never left out.
//!
//! `VICTORY_UAV_FOLD=1` (off by default) folds the unordered access barriers
//! of one title call ([`Rec::fold`]). When something that writes was
//! recorded since our last full wait and the call waits for every resource
//! already (a global `UAV_BARRIER`) or names a buffer (which has no host
//! resource to name, so its barrier becomes a wait for every buffer), the
//! call's UAV barriers fold into that one global wait, recorded after its
//! transitions; when nothing that writes was recorded, its UAV barriers
//! order nothing and none is kept. A transition or an aliasing is never
//! dropped or merged, and a call whose UAV barriers only name resources,
//! with writes before it, keeps them as they are: they name their own
//! resources, and a global wait there would wait for every buffer in the
//! list.
//!
//! `VICTORY_QUIET_WAITS=1` (off by default) leaves out a full wait of ours —
//! the one a title's barrier on buffers becomes, and the one our indirect
//! clamp records before its pass — when nothing that writes was recorded in
//! the list since the last full wait ([`Rec::wait_needed`]): the card had
//! nothing to drain. The first full wait of every recording is kept, as the
//! list may run after writes of other lists that no barrier of ours orders.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;

/// Whether barriers are held now (`VICTORY_JOIN_BARRIERS=1`, or its phase
/// of `VICTORY_AB`).
pub(crate) fn on() -> bool {
    if let Some(on) = crate::ab::pick("VICTORY_JOIN_BARRIERS") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_JOIN_BARRIERS").is_some_and(|v| v == "1"))
}

/// Whether a global UAV barrier nothing wrote before is left out
/// (`VICTORY_BARRIER_SKIP=1`; off by default; A/B-able with
/// `VICTORY_AB=<s>,VICTORY_BARRIER_SKIP`).
///
/// What a global `UAV_BARRIER` orders is the shader stores recorded before
/// it; with no store in this list since the last global UAV barrier sent,
/// there is nothing to order and the barrier is a flush of an empty cache.
pub(crate) fn skipping() -> bool {
    if let Some(on) = crate::ab::pick("VICTORY_BARRIER_SKIP") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_BARRIER_SKIP").is_some_and(|v| v == "1"))
}

/// `VICTORY_UAV_FOLD=1`: the unordered access barriers of one title call
/// fold into one on every resource when it has one (or names a buffer), and
/// none is kept when nothing that writes was recorded in the list since our
/// last full wait. Off by default; read once.
pub(crate) fn folding() -> bool {
    #[cfg(test)]
    if let Some(on) = FOLD_TEST.with(std::cell::Cell::get) {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_UAV_FOLD").is_some_and(|v| v == "1"))
}

/// Whether a full wait of ours is left out when nothing that writes was
/// recorded since the last one (`VICTORY_QUIET_WAITS=1`; off by default;
/// read once).
///
/// Every barrier group and clamp pass is a wait for every earlier shader
/// write, where the card drains its work; the title waits after each of its
/// compute passes, often two or three times in a row with nothing between.
pub(crate) fn quiet_waits() -> bool {
    #[cfg(test)]
    if let Some(on) = QUIET_TEST.with(std::cell::Cell::get) {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_QUIET_WAITS").is_some_and(|v| v == "1"))
}

/// Whether anything that writes is being watched (the join and skip flags,
/// `VICTORY_UAV_FOLD`, `VICTORY_QUIET_WAITS`): the answer a command that
/// writes asks before it notes itself.
pub(crate) fn watches_writes() -> bool {
    skipping() || folding() || quiet_waits()
}

#[cfg(test)]
thread_local! {
    /// [`folding`]'s answer while a test says so (`None`: the environment's).
    static FOLD_TEST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// [`quiet_waits`]'s answer while a test says so (`None`: the environment's).
    static QUIET_TEST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Barriers held. Their resources are borrowed: the list's states hold the
/// textures (`HostList::transition`), and the title's barriers name what the
/// title keeps alive until the list has run.
struct Held(Vec<D3D12_RESOURCE_BARRIER>);

// SAFETY: borrowed interface pointers of free-threaded objects.
unsafe impl Send for Held {}

/// Since the last frame-rate line, while holding: barrier calls asked for,
/// calls made of them, barriers asked for, barriers made of them, and the
/// nanoseconds spent inside `ResourceBarrier`; then (with
/// `VICTORY_BARRIER_SKIP`) global UAV barriers left out as nothing wrote
/// before them, and global UAV barriers asked for at all; (with
/// `VICTORY_UAV_FOLD`) the calls whose UAV barriers folded, the barriers
/// that went, and those left; (with `VICTORY_QUIET_WAITS`) full waits left
/// out as nothing wrote since the last, and those kept as a list's first.
pub(crate) static STATS: [AtomicU64; 12] = [const { AtomicU64::new(0) }; 12];

/// Whether anything that writes was recorded in a recording since its last
/// full wait, and whether one was recorded there yet
/// (`VICTORY_UAV_FOLD`, `VICTORY_QUIET_WAITS`).
struct Waits {
    /// A dispatch, a draw whose shaders store, a copy or a clear was
    /// recorded.
    wrote: AtomicBool,
    /// No full wait was recorded in this recording yet: the first one is
    /// always kept, as the list may run after writes of other lists that no
    /// barrier of ours orders.
    first: AtomicBool,
}

impl Waits {
    fn new() -> Self {
        Self {
            wrote: AtomicBool::new(false),
            first: AtomicBool::new(true),
        }
    }

    /// A new recording: nothing wrote in it, and it has no full wait yet.
    fn forget(&self) {
        self.wrote.store(false, Relaxed);
        self.first.store(true, Relaxed);
    }

    /// A command that may write memory a full wait orders was recorded.
    fn wrote(&self) {
        self.wrote.store(true, Relaxed);
    }

    /// Whether `wrote` was noted since the last full wait, without counting
    /// one (and without taking a recording's first wait for one: a call
    /// whose barriers are kept on its account records no wait).
    fn wrote_since_wait(&self) -> bool {
        self.first.load(Relaxed) || self.wrote.load(Relaxed)
    }

    /// Whether a full wait recorded now has anything to wait for. The first
    /// one of a recording always has: the list may run after writes of
    /// other lists that no barrier of ours orders. Asked before the wait is
    /// recorded ([`Waits::waited`]), so that one left out for want of a
    /// clamp leaves the question as it was.
    fn needed(&self) -> bool {
        self.first.load(Relaxed) || self.wrote.load(Relaxed)
    }

    /// Whether this recording has no full wait yet ([`Waits::needed`]).
    fn first(&self) -> bool {
        self.first.load(Relaxed)
    }

    /// A full wait was recorded: what was written before it is ordered.
    fn waited(&self) {
        self.wrote.store(false, Relaxed);
        self.first.store(false, Relaxed);
    }
}

pub(crate) struct Rec {
    list: ID3D12GraphicsCommandList,
    /// The list as `ID3D12GraphicsCommandList7`, for the enhanced barriers a
    /// scoped wait is recorded as (`None`: this D3D12 runtime has no `7`, and
    /// such a wait goes as a global `UAV_BARRIER` instead). Made once.
    seven: std::sync::OnceLock<Option<ID3D12GraphicsCommandList7>>,
    /// Whether anything is held (read on every use of the list, so a barrier
    /// held is never recorded after what was asked for after it).
    any: AtomicBool,
    held: Mutex<Held>,
    /// Whether a shader store was recorded in this list since the last global
    /// UAV barrier sent ([`Rec::wrote`], [`crate::host::rec::skipping`]).
    wrote: AtomicBool,
    /// The same question for the full waits of `VICTORY_UAV_FOLD` and
    /// `VICTORY_QUIET_WAITS` (not asked for the join or skip flags).
    waits: Waits,
}

impl Rec {
    pub(crate) fn new(list: ID3D12GraphicsCommandList) -> Self {
        Self {
            list,
            seven: std::sync::OnceLock::new(),
            any: AtomicBool::new(false),
            held: Mutex::new(Held(Vec::new())),
            wrote: AtomicBool::new(false),
            waits: Waits::new(),
        }
    }

    /// Records an enhanced barrier group now, behind what [`Rec`] holds;
    /// `false` if the list cannot be recorded as a `7` (nothing recorded).
    ///
    /// # Safety
    /// As `ID3D12GraphicsCommandList7::Barrier`'s: an open list, and the
    /// resources the group names alive until the list has run.
    pub(crate) unsafe fn barrier_group(&self, group: &D3D12_BARRIER_GROUP) -> bool {
        use windows::core::Interface;
        let Some(seven) = self
            .seven
            .get_or_init(|| self.list.cast::<ID3D12GraphicsCommandList7>().ok())
        else {
            return false;
        };
        // What was held was asked for before this: it goes first.
        if self.any.load(Relaxed) {
            self.flush();
        }
        // SAFETY: the caller's.
        unsafe { seven.Barrier(&[*group]) };
        true
    }

    /// A command whose shaders may store to memory was recorded: the next
    /// global UAV barrier has something to order. (With
    /// `VICTORY_BARRIER_SKIP` off nothing reads the flag, and nothing is
    /// written either.)
    pub(crate) fn wrote(&self) {
        if skipping() {
            self.wrote.store(true, Relaxed);
        }
        if folding() || quiet_waits() {
            self.waits.wrote();
        }
    }

    /// A command that copies, clears or resolves into memory was recorded
    /// ([`Rec::wrote`] for the flags that wait for such writes: the skip
    /// flag asks of shader stores only, as before).
    pub(crate) fn wrote_copy(&self) {
        if folding() || quiet_waits() {
            self.waits.wrote();
        }
    }

    /// Whether a store was recorded since the last global UAV barrier, and
    /// the flag's clearing (the barrier that goes orders them).
    fn took_writes(&self) -> bool {
        self.wrote.swap(false, Relaxed)
    }

    /// A new recording on this list ([`crate::list`]'s `Reset` and `Close`):
    /// nothing wrote in it yet.
    pub(crate) fn forget_writes(&self) {
        self.wrote.store(false, Relaxed);
        self.waits.forget();
    }

    /// A full wait of ours was recorded (`VICTORY_UAV_FOLD`,
    /// `VICTORY_QUIET_WAITS`): what was written before it is ordered.
    pub(crate) fn waited(&self) {
        self.waits.waited();
    }

    /// Whether a full wait recorded now has anything to wait for
    /// ([`Rec::waited`], `VICTORY_QUIET_WAITS`; `true` off, and when on and
    /// the list is the first to wait in its recording).
    pub(crate) fn wait_needed(&self) -> bool {
        wait_needed(&self.waits)
    }

    /// Records `barriers` now, or holds them for the next use of the list.
    ///
    /// With `VICTORY_BARRIER_SKIP`, a global `UAV_BARRIER` in them is left
    /// out when no shader store was recorded in this list since the last one
    /// sent ([`Rec::without_unneeded_globals`]); everything else goes as it
    /// is.
    ///
    /// # Safety
    /// As `ResourceBarrier`'s: an open list, live resources.
    pub(crate) unsafe fn barriers(&self, barriers: &[D3D12_RESOURCE_BARRIER]) {
        if barriers.is_empty() {
            return;
        }
        let asked = barriers.len() as u64;
        // (Only when `VICTORY_BARRIER_SKIP` is on: off, this is `None` and the
        // slice goes as it came. While folding, the fold has already decided
        // which UAV barriers stay and records one global wait of its own:
        // the skip flag would drop that one, the writes it was made for
        // already counted as ordered.)
        let unneeded = if folding() {
            None
        } else {
            self.without_unneeded_globals(barriers)
        };
        let barriers = unneeded.as_deref().unwrap_or(barriers);
        if !on() {
            // (What was held while it was on goes first.)
            if self.any.load(Relaxed) {
                self.flush();
            }
            if !barriers.is_empty() {
                // SAFETY: the caller's.
                unsafe { self.list.ResourceBarrier(barriers) };
            }
            return;
        }
        STATS[0].fetch_add(1, Relaxed);
        STATS[2].fetch_add(asked, Relaxed);
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        // A resource whose state changes again: what is held goes first, so
        // that no call holds two changes of one resource.
        if barriers
            .iter()
            .filter_map(named)
            .any(|r| held.0.iter().filter_map(named).any(|h| h == r))
        {
            // SAFETY: as in `flush`.
            self.emit(&mut held);
        }
        for b in barriers {
            if let Some(uav) = uav_resource(b) {
                // A global UAV barrier already held makes any later one
                // redundant: nothing ran between them.
                if held.0.iter().any(|h| uav_resource(h) == Some(0)) {
                    continue;
                }
                if uav == 0 {
                    // A global one supersedes the narrower ones held: no
                    // command ran between them either.
                    held.0.retain(|h| uav_resource(h).is_none());
                } else if held.0.iter().any(|h| uav_resource(h) == Some(uav)) {
                    continue;
                }
            }
            // SAFETY: a plain copy of the description; nothing is released
            // through it (its pointers are borrowed, `ManuallyDrop`).
            held.0.push(unsafe { std::ptr::read(b) });
        }
        if !held.0.is_empty() {
            self.any.store(true, Relaxed);
        }
    }

    /// `VICTORY_UAV_FOLD=1`: how many of a title call's host barriers stay,
    /// and whether one wait for every resource goes after them
    /// ([`fold_call`]).
    pub(crate) fn fold(&self, host: &mut [D3D12_RESOURCE_BARRIER], on_buffers: bool) -> (usize, bool) {
        fold_call(&self.waits, host, on_buffers)
    }

    /// `barriers` without its global UAV barriers when no shader store was
    /// recorded in this list since the last global one sent; `None` when
    /// nothing is left out, and with `VICTORY_BARRIER_SKIP` off.
    ///
    /// Only a global `UAV_BARRIER` (type UAV, `pResource` null) is ever left
    /// out: a transition or an aliasing is not a wait, and a barrier on one
    /// resource is narrower than the wait it asks for and is never dropped
    /// here. Anything doubtful counts as a store (the flag is set by
    /// [`Rec::wrote`]).
    fn without_unneeded_globals(
        &self,
        barriers: &[D3D12_RESOURCE_BARRIER],
    ) -> Option<Vec<D3D12_RESOURCE_BARRIER>> {
        if !skipping() {
            return None;
        }
        let globals = barriers.iter().filter(|b| uav_resource(b) == Some(0)).count() as u64;
        if globals == 0 {
            return None;
        }
        STATS[6].fetch_add(globals, Relaxed);
        if self.took_writes() {
            // What was recorded wrote, and the barrier that goes orders it.
            return None;
        }
        STATS[5].fetch_add(globals, Relaxed);
        // SAFETY: a plain copy of each description; nothing is released
        // through them (their pointers are borrowed, `ManuallyDrop`).
        let kept = barriers
            .iter()
            .filter(|b| uav_resource(b) != Some(0))
            .map(|b| unsafe { std::ptr::read(b) })
            .collect();
        Some(kept)
    }

    /// What is held goes to the list, in one call.
    fn flush(&self) {
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        self.any.store(false, Relaxed);
        if held.0.is_empty() {
            return;
        }
        // SAFETY: the barriers were asked for on this open list, in order;
        // their resources are alive (`Held`).
        self.emit(&mut held);
    }

    /// Records what is held, and empties it. The lock is the caller's.
    fn emit(&self, held: &mut Held) {
        if held.0.is_empty() {
            return;
        }
        let started = Instant::now();
        // SAFETY: as in `flush`.
        unsafe { self.list.ResourceBarrier(&held.0) };
        STATS[4].fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
        STATS[3].fetch_add(held.0.len() as u64, Relaxed);
        STATS[1].fetch_add(1, Relaxed);
        held.0.clear();
    }
}

/// The resource a state change or aliasing names (its interface pointer).
fn named(b: &D3D12_RESOURCE_BARRIER) -> Option<usize> {
    // SAFETY: the union's member is the one `Type` says; a pointer read.
    unsafe {
        let p: Option<&ID3D12Resource> = match b.Type {
            D3D12_RESOURCE_BARRIER_TYPE_TRANSITION => b.Anonymous.Transition.pResource.as_ref(),
            D3D12_RESOURCE_BARRIER_TYPE_ALIASING => b.Anonymous.Aliasing.pResourceAfter.as_ref(),
            _ => None,
        };
        p.map(|r| windows::core::Interface::as_raw(r) as usize)
    }
}

/// How many of a title call's host barriers stay, and whether one wait for
/// every resource goes after them (`VICTORY_UAV_FOLD`; off: `(len, false)`).
/// `on_buffers`: the call names a buffer, whose barrier the host cannot
/// name, so the call asks for a wait on every buffer already.
fn fold_call(waits: &Waits, host: &mut [D3D12_RESOURCE_BARRIER], on_buffers: bool) -> (usize, bool) {
    if !folding() {
        return (host.len(), false);
    }
    let named = on_buffers || host.iter().any(|b| uav_resource(b).is_some());
    // (Nothing that writes was recorded: the call's UAV barriers order
    // nothing and none is kept.)
    let wrote = !named || waits.wrote_since_wait();
    let asked = host.len() as u64;
    let (kept, all) = fold_uavs(host, wrote, on_buffers);
    let left = kept as u64 + u64::from(all);
    STATS[8].fetch_add(asked - left, Relaxed);
    STATS[9].fetch_add(left, Relaxed);
    if asked > left {
        STATS[7].fetch_add(1, Relaxed);
    }
    if all {
        // The one wait that goes orders every write before it.
        waits.waited();
        #[cfg(feature = "diagnostics")]
        if on_buffers {
            crate::copystat::add(crate::copystat::C::WaitsForBuffers, 1);
        }
    }
    (kept, all)
}

/// Whether a full wait recorded now has anything to wait for
/// (`VICTORY_QUIET_WAITS`; `true` off, and when on and the recording has
/// none yet: its first full wait is always kept).
fn wait_needed(waits: &Waits) -> bool {
    let needed = waits.needed();
    if needed && waits.first() {
        STATS[11].fetch_add(1, Relaxed);
    }
    if !needed {
        STATS[10].fetch_add(1, Relaxed);
    }
    needed || !quiet_waits()
}

/// Leaves out the unordered access barriers of `host` that `wrote` (a
/// shader, copy or clear since the last full wait) and `all` (a wait for
/// every resource asked for besides) make needless, keeping the rest in
/// order at the front. How many stay, and whether one on every resource
/// goes after them.
fn fold_uavs(host: &mut [D3D12_RESOURCE_BARRIER], wrote: bool, all: bool) -> (usize, bool) {
    let all = wrote && (all || host.iter().any(|b| uav_resource(b) == Some(0)));
    let len = host.len();
    let base = host.as_mut_ptr();
    let mut n = 0;
    for i in 0..len {
        // SAFETY: `i < len`, and `n <= i`: both inside `host`.
        let barrier = unsafe { &*base.add(i) };
        if uav_resource(barrier).is_some() && (all || !wrote) {
            continue;
        }
        if n != i {
            // SAFETY: as above; a plain copy of the description, nothing
            // released through it (its pointers are borrowed).
            unsafe { std::ptr::copy_nonoverlapping(barrier, base.add(n), 1) };
        }
        n += 1;
    }
    (n, all)
}

/// For a UAV barrier, returns `Some(ptr)` (`0` for a global `NULL` UAV
/// barrier); `None` for transition/aliasing barriers.
fn uav_resource(b: &D3D12_RESOURCE_BARRIER) -> Option<usize> {
    if b.Type != D3D12_RESOURCE_BARRIER_TYPE_UAV {
        return None;
    }
    // SAFETY: `Type == UAV` selects the `UAV` union field; read raw pointer
    // without cloning.
    unsafe {
        Some(
            b.Anonymous
                .UAV
                .pResource
                .as_ref()
                .map_or(0, |r| windows::core::Interface::as_raw(r) as usize),
        )
    }
}

impl std::ops::Deref for Rec {
    type Target = ID3D12GraphicsCommandList;

    /// The list, with what is held recorded first.
    fn deref(&self) -> &ID3D12GraphicsCommandList {
        if self.any.load(Relaxed) {
            self.flush();
        }
        &self.list
    }
}

/// For the frame-rate line: barrier calls per frame, asked for and made, what
/// `VICTORY_BARRIER_SKIP` left out, what `VICTORY_UAV_FOLD` folded, and what
/// `VICTORY_QUIET_WAITS` left out.
pub(crate) fn line(frames: f64) {
    let [asked, made, wanted, barriers, nanos, skipped, globals, folded_calls, folded, left, quiet, first] =
        [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11].map(|i| STATS[i].swap(0, Relaxed));
    // (Asked for none while the flag was off: nothing to say, and the line
    // would read the same numbers as with it on.)
    if asked > 0 && on() {
        tracing::info!(
            "barrier calls per frame (VICTORY_JOIN_BARRIERS): {:.0} asked for, {:.0} made of them ({:.0} barriers, then {:.0}), \
             {:.2} ms in the calls",
            asked as f64 / frames,
            made as f64 / frames,
            wanted as f64 / frames,
            barriers as f64 / frames,
            nanos as f64 / 1e6 / frames,
        );
    }
    if skipping() {
        tracing::info!(
            "global UAV barriers left out as nothing wrote since the last (VICTORY_BARRIER_SKIP=1): {:.0} of them, \
             of {:.0} asked for a frame",
            skipped as f64 / frames,
            globals as f64 / frames,
        );
    }
    if folding() {
        tracing::info!(
            "UAV barriers of title calls folded (VICTORY_UAV_FOLD=1): {:.0} calls a frame, {:.0} barriers of them \
             folded away, {:.0} kept ({:.0} asked for in all)",
            folded_calls as f64 / frames,
            folded as f64 / frames,
            left as f64 / frames,
            (folded + left) as f64 / frames,
        );
    }
    if quiet_waits() {
        tracing::info!(
            "full waits left out as nothing wrote since the last (VICTORY_QUIET_WAITS=1): {:.0} a frame, \
             {:.0} kept as the first of their list",
            quiet as f64 / frames,
            first as f64 / frames,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A barrier on `address`: a borrowed pointer the tests read back and
    /// never dereference (no D3D12 call is made here).
    fn uav(address: usize) -> D3D12_RESOURCE_BARRIER {
        let raw = address as *mut std::ffi::c_void;
        D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                // SAFETY: a borrowed pointer the barrier never releases.
                UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                    pResource: unsafe { std::mem::transmute_copy(&raw) },
                }),
            },
        }
    }

    /// A wait for every resource.
    fn global() -> D3D12_RESOURCE_BARRIER {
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

    /// A state change of `address`, which no UAV fold may drop or merge.
    fn transition(address: usize) -> D3D12_RESOURCE_BARRIER {
        let raw = address as *mut std::ffi::c_void;
        D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                // SAFETY: a borrowed pointer the barrier never releases.
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: unsafe { std::mem::transmute_copy(&raw) },
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: D3D12_RESOURCE_STATE_COMMON,
                    StateAfter: D3D12_RESOURCE_STATE_COPY_DEST,
                }),
            },
        }
    }

    /// What each barrier names, as the fold sees it: `Some(0)` for a wait on
    /// every resource, `Some(p)` for one on a resource, `None` for a
    /// transition.
    fn named(barriers: &[D3D12_RESOURCE_BARRIER]) -> Vec<Option<usize>> {
        barriers.iter().map(uav_resource).collect()
    }

    /// The two flags as this thread sees them, put back on drop.
    struct Flags(Option<bool>, Option<bool>);

    impl Flags {
        fn set(fold: Option<bool>, quiet: Option<bool>) -> Self {
            let was = (FOLD_TEST.with(std::cell::Cell::get), QUIET_TEST.with(std::cell::Cell::get));
            FOLD_TEST.with(|f| f.set(fold));
            QUIET_TEST.with(|q| q.set(quiet));
            Self(was.0, was.1)
        }
    }

    impl Drop for Flags {
        fn drop(&mut self) {
            FOLD_TEST.with(|f| f.set(self.0));
            QUIET_TEST.with(|q| q.set(self.1));
        }
    }

    /// A list that has waited once: nothing that writes since.
    fn waited() -> Waits {
        let waits = Waits::new();
        assert!(wait_needed(&waits), "a recording's first full wait is kept");
        waits.waited();
        waits
    }

    /// Nothing that writes since the last full wait: the call's UAV barriers
    /// order nothing, so none stays. The transition is not touched.
    #[test]
    fn fold_leaves_out_the_uavs_of_a_call_that_nothing_wrote_before() {
        let _flags = Flags::set(Some(true), None);
        let waits = waited();
        let mut host = [uav(0x1000), transition(0x1000), uav(0x2000), global()];
        let (kept, all) = fold_call(&waits, &mut host, false);
        assert_eq!((kept, all), (1, false));
        assert_eq!(named(&host[..kept]), [None]);
    }

    /// Writes before a call that has a global wait: its UAV barriers become
    /// that one, recorded after the call's transitions.
    #[test]
    fn fold_makes_one_global_wait_of_a_call_that_has_one() {
        let _flags = Flags::set(Some(true), None);
        let waits = waited();
        waits.wrote();
        let mut host = [uav(0x1000), transition(0x2000), global(), uav(0x3000)];
        let (kept, all) = fold_call(&waits, &mut host, false);
        assert_eq!((kept, all), (1, true));
        assert_eq!(named(&host[..kept]), [None]);
        assert!(!waits.wrote_since_wait(), "the one wait that goes orders the writes before it");
    }

    /// UAV barriers on different resources, with writes before them and no
    /// global wait: kept, in their order. A global wait here would wait for
    /// every buffer in the list.
    #[test]
    fn fold_keeps_the_named_barriers_of_a_call_with_no_global_wait() {
        let _flags = Flags::set(Some(true), None);
        let waits = waited();
        waits.wrote();
        let mut host = [transition(0x10), uav(0x1000), uav(0x2000)];
        let (kept, all) = fold_call(&waits, &mut host, false);
        assert_eq!((kept, all), (3, false));
        assert_eq!(named(&host), [None, Some(0x1000), Some(0x2000)]);
        assert!(waits.wrote_since_wait(), "the writes are not ordered by these");
    }

    /// A call that names a buffer waits for every buffer already: its UAV
    /// barriers fold into that one wait, and its transitions stay.
    #[test]
    fn fold_asks_for_one_global_wait_when_the_call_names_a_buffer() {
        let _flags = Flags::set(Some(true), None);
        let waits = waited();
        waits.wrote();
        let mut host = [uav(0x1000), transition(0x10), uav(0x2000)];
        let (kept, all) = fold_call(&waits, &mut host, true);
        assert_eq!((kept, all), (1, true));
        assert_eq!(named(&host[..kept]), [None]);
    }

    /// A call of transitions alone is as it was, whatever was written.
    #[test]
    fn fold_never_drops_or_merges_a_transition() {
        let _flags = Flags::set(Some(true), None);
        let waits = waited();
        waits.wrote();
        let mut host = [transition(0x10), transition(0x20)];
        let (kept, all) = fold_call(&waits, &mut host, false);
        assert_eq!((kept, all), (2, false));
        assert_eq!(named(&host), [None, None]);
    }

    /// A call whose named UAV barriers are kept on the account of a
    /// recording's first wait records no wait of its own: that wait is still
    /// to come, kept and counted as the first (`fold_`, `quiet_waits_`).
    #[test]
    fn fold_a_named_call_does_not_take_the_first_wait() {
        let _flags = Flags::set(Some(true), Some(true));
        let waits = Waits::new();
        let mut host = [uav(0x1000), transition(0x10)];
        let (kept, all) = fold_call(&waits, &mut host, false);
        assert_eq!((kept, all), (2, false), "the named barrier stays");
        assert!(waits.first(), "no full wait was recorded: the first one is still to come");
        assert!(wait_needed(&waits), "and it is kept");
        waits.waited();
        assert!(!waits.first());
    }

    /// Off, the call is what it was: same barriers, same order, no wait
    /// added, and the wait bookkeeping untouched.
    #[test]
    fn fold_off_leaves_the_call_as_it_was() {
        let _flags = Flags::set(Some(false), None);
        let waits = Waits::new();
        let mut host = [uav(0x1000), transition(0x10), global()];
        let (kept, all) = fold_call(&waits, &mut host, false);
        assert_eq!((kept, all), (3, false));
        assert_eq!(named(&host), [Some(0x1000), None, Some(0)]);
        assert!(waits.wrote_since_wait(), "off, the fold leaves the wait bookkeeping as it was");
    }

    /// The first full wait of a recording is kept; after it, a wait with
    /// nothing written since is left out.
    #[test]
    fn quiet_waits_leaves_out_a_wait_with_nothing_written() {
        let _flags = Flags::set(None, Some(true));
        let waits = Waits::new();
        assert!(wait_needed(&waits), "the list may run after writes of others");
        waits.waited();
        assert!(!wait_needed(&waits), "nothing wrote since the last full wait");
        waits.wrote();
        assert!(wait_needed(&waits), "a write since it has to be ordered");
        waits.waited();
        assert!(!wait_needed(&waits));
    }

    /// Off, every full wait is recorded, as before.
    #[test]
    fn quiet_waits_off_keeps_every_wait() {
        let _flags = Flags::set(None, Some(false));
        let waits = Waits::new();
        waits.waited();
        assert!(wait_needed(&waits));
        assert!(wait_needed(&waits));
    }
}
