//! Host pipelines are made by workers, not by the title thread that first
//! records a draw with them. Translating a shader and the host driver's
//! compile take from milliseconds to seconds each (structurisation of the
//! biggest compute programs ~0.4 s, some driver compiles 3.4 s), and
//! the title's first world frame wants over 1,200 new pipelines: made
//! on its recording threads, that frame took more than 30 s and the
//! title's GPU watchdog ended the run (decision 0007, "Pipelines made off
//! the title's threads").
//!
//! A first use queues the pipeline and waits for it within a budget per
//! frame, so the cheap ones (menus, one-off passes such as a colour-grading
//! bake) are there at once as before; past the budget a draw or dispatch
//! whose pipeline is not ready is dropped, as an untranslated one is.
//!
//! The default budget is half a second per title frame. A pass the title
//! runs only once and whose pipeline takes longer is lost. Passes over the
//! screen (no vertex input, no depth) have workers and a longer budget of
//! their own ([`screen_budget`]): the title fills its lighting tables with
//! such draws once, at the world's first frame, and behind a world's worth of
//! pipelines they were dropped; that run had no lamps and no diffuse light to
//! its end (run textures-d2, the first after a new translation; Belobug
//! 18e57db8 found the same).
//! Persistent initialization producers are started at creation and finished
//! before their first dispatch, outside that frame budget: a missed head
//! blendshape mapping leaves subsequent head skinning without its inputs.
//!
//! A pipeline the title's own thread is the first to ask for is made on a
//! thread of its own (`VICTORY_PIPELINE_HANDOFF=1`): a host compile that
//! overflows a title thread's stack ends it without unwinding, and no one
//! would notice (decision 0007's workers are the only threads reaped).

use std::cell::Cell;
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::Shader;
use super::host::{GraphicsState, HostPipeline};

/// What a host pipeline is made from, and the host pipeline once made.
pub(crate) struct Pending {
    shaders: Vec<Arc<Shader>>,
    pub(crate) graphics: Option<Box<GraphicsState>>,
    queue_state: AtomicU8,
    /// Taken by a worker from [`Queue::slow`].
    was_slow: AtomicBool,
    made: OnceLock<Option<HostPipeline>>,
    /// A thread is making it ([`Pending::make_with`]); others wait for `made`
    /// or `failed` instead of making it too.
    building: AtomicBool,
    /// Its making ended the thread making it twice ([`reap`], [`rescue`]):
    /// `made` is then never set, and no one waits for it.
    failed: AtomicBool,
    /// Made again on a thread with [`RESCUE_STACK`] after its worker ended ([`rescue`]).
    rescued: AtomicBool,
    /// When its making began ([`Pending::make`]), for [`wait`].
    began: OnceLock<Instant>,
    /// What identifies it across runs (shader containers and state), and
    /// whether a draw or dispatch has requested it yet.
    key: String,
    used: AtomicBool,
    /// Report the first request that outlived its frame's compile budget.
    reported_pending: AtomicBool,
    /// Distinguishes work created during loading from first-use creation.
    created_at: Instant,
    /// A pass over the screen ([`GraphicsState::screen_pass`]) or a confirmed
    /// opening-scene / bake producer that must never sit behind cold RT shaders.
    screen: bool,
    /// Confirmed first-scene / bake producer prepared early even on a cold cache.
    scene_input: bool,
    /// One-time data initialization must finish before its first dispatch.
    required_initialization: bool,
    /// Why this pipeline is intentionally skipped (e.g. RT resolve without BVH).
    left_out: Option<&'static str>,
    /// The frame a draw first waited for it, plus one; 0: never waited
    /// ([`wait_again_budget`]).
    first_wait: AtomicU64,
    /// Its build went past the library to the driver's compiler, or
    /// translates a shader afresh ([`compile_begins`]): a draw waits no more
    /// ([`grace_of`]).
    compiling: AtomicBool,
    /// When the last of those began (`host::now_ms`), for [`compile_grace`].
    compile_at: AtomicU64,
    /// A wait for it ended at [`compile_grace`] (said once).
    cut_short: AtomicBool,
}

/// (Local, from foxhound 37340776, which took it from VIctory-NVIDIA 79952807
/// and 14490dab.) Whether waits for a pipeline the driver is compiling last as
/// long as the budget (`VICTORY_PIPELINE_WAIT_COMPILES=1`; off by default). A
/// load from the pipeline library takes about 11 ms; a driver compile took 580
/// to 720 ms on average (a 4090): our frame's half second of waiting rarely got
/// it, and its draws were dropped all the same after a frame of about 500 ms,
/// often two in a row, and a pass over the screen waited up to its 10 s. Off,
/// a wait goes through the translation and the library's load as before and
/// ends when the compile begins (a draw) or [`compile_grace`] into it (a pass
/// over the screen, a dispatch); confirmed first-scene and bake producers
/// ([`scene_input`]) wait as before, and so do the dispatches [`ready`] makes
/// on the title's thread.
fn waits_compiles() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PIPELINE_WAIT_COMPILES").is_some_and(|v| v == "1"))
}

/// `VICTORY_PIPELINE_COMPILE_GRACE_MS` (default 50): how long a pass over the
/// screen or a dispatch still waits for its pipeline once the build has gone
/// to the driver's compiler or translates a shader afresh
/// ([`compile_begins`]), counted from then. A pipeline the driver keeps in its
/// cache on disk (`victory warm`) comes within it; a compile of its own does
/// not, and the frame goes on without it.
fn compile_grace() -> Duration {
    static GRACE: OnceLock<Duration> = OnceLock::new();
    *GRACE.get_or_init(|| {
        let ms = std::env::var("VICTORY_PIPELINE_COMPILE_GRACE_MS")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(50);
        tracing::info!(ms, "host pipeline waits end this long into a driver compile (passes over the screen, dispatches; draws at once)");
        Duration::from_millis(ms)
    })
}

/// How long a wait for `p` lasts into its compile: `None`, until it is made
/// (or the budget ends).
fn grace_of(p: &Pending) -> Option<Duration> {
    if waits_compiles() || p.scene_input {
        None
    } else if p.screen || p.graphics.is_none() {
        Some(compile_grace())
    } else {
        Some(Duration::ZERO)
    }
}

/// What is left of `grace` into `p`'s compile; `None` while it is not
/// compiling.
fn grace_left(p: &Pending, grace: Duration) -> Option<Duration> {
    // (`compile_begins` sets it, then notifies under [`DONE`]'s lock: either
    // a waiter sees it, or it is asleep and woken.)
    p.compiling.load(Ordering::SeqCst).then(|| {
        let since = crate::host::now_ms().saturating_sub(p.compile_at.load(Ordering::SeqCst));
        grace.saturating_sub(Duration::from_millis(since))
    })
}

/// Whether `p`'s build went to the compiler (or translates afresh) at least
/// `grace` ago ([`compile_begins`]).
fn compile_over(p: &Pending, grace: Duration) -> bool {
    grace_left(p, grace).is_some_and(|left| left.is_zero())
}

thread_local! {
    /// The pending pipeline this thread is building ([`Pending::make`]).
    static BUILDING: Cell<*const Pending> = const { Cell::new(std::ptr::null()) };
}

/// Clears [`BUILDING`] when a build ends, a panicking one too.
struct Building;

impl Building {
    fn begin(p: &Pending) -> Building {
        BUILDING.with(|b| b.set(p));
        Building
    }
}

impl Drop for Building {
    fn drop(&mut self) {
        BUILDING.with(|b| b.set(std::ptr::null()));
    }
}

/// The library did not have the pipeline this thread is building, and the
/// driver compiles it now, or one of its shaders is translated afresh (not
/// from the translations on disk): those waiting for it are woken
/// ([`grace_of`]).
pub(crate) fn compile_begins() {
    let p = BUILDING.with(|b| b.get());
    if p.is_null() {
        return;
    }
    // SAFETY: set by `make` on this thread for the time of its build, which
    // is under way: the pending pipeline it borrows is alive.
    let p = unsafe { &*p };
    p.compile_at.store(crate::host::now_ms(), Ordering::SeqCst);
    if !p.compiling.swap(true, Ordering::SeqCst) {
        let (lock, done) = &DONE;
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
        done.notify_all();
    }
}

fn named(shaders: &[Arc<Shader>], name: &[u8]) -> bool {
    shaders
        .iter()
        .any(|s| s.stage == "compute" && s.container.windows(name.len()).any(|w| w == name))
}

/// This producer writes head mappings retained for the run. Losing its first
/// dispatch leaves later skinning reading uninitialized data even after the
/// compiler queue has drained.
fn required_initialization(shaders: &[Arc<Shader>]) -> bool {
    named(shaders, b"CS_ComputeBlendshapeMappings")
}

fn left_out(shaders: &[Arc<Shader>]) -> Option<&'static str> {
    static SKIP_RT_RESOLVE: OnceLock<bool> = OnceLock::new();
    let skip_rt = *SKIP_RT_RESOLVE.get_or_init(|| {
        let builder = std::env::var_os("VICTORY_BVH_BUILDER").is_some_and(|v| v == "1");
        if builder {
            return false;
        }
        // Without BVH, ~1,000 CS_RaytracingResolve shaders shade no hits while
        // clogging the cold compiler queue; skip unless VICTORY_RT_RESOLVE=1.
        std::env::var_os("VICTORY_RT_RESOLVE").is_none_or(|v| v == "0")
    });
    if skip_rt && named(shaders, b"CS_RaytracingResolve") {
        return Some("shades ray-tracing hits without BVH, left out");
    }
    // The screen probes' ray activation runs without the structure builder
    // too: left out, the probes kept stale values and surfaces lit mostly by
    // them took a magenta or violet cast (papers on a wall, irises), at no
    // frame-rate gain (bisected and measured by a tester, issue #2 of the
    // public repository, 2026-11-27; VIctory-NVIDIA and foxhound keep it in).
    // `VICTORY_ACTIVATE_RAYS=0`: left out, as before.
    static SKIP_ACTIVATE_RAYS: OnceLock<bool> = OnceLock::new();
    let skip_activate =
        *SKIP_ACTIVATE_RAYS.get_or_init(|| std::env::var_os("VICTORY_ACTIVATE_RAYS").is_some_and(|v| v == "0"));
    if skip_activate && named(shaders, b"CS_ScreenProbes_ActivateRays") {
        return Some("ray activation shader without BVH, left out");
    }
    // The light in the water's volume, in tiles (`water_shading:CS_TransmissionVolumetrics_*`):
    // on a host of 32-lane waves it leaves whole tiles of open water dark — around boats,
    // along shores, under bridges — and takes about 15 ms of the card a frame (VIctory-NVIDIA,
    // RTX 5070: 25 fps with them, 30 without, the blocks gone). Left out, the water has no
    // light of its own depth: darker and bluer, and no blocks. `VICTORY_WATER_LIGHT=0` leaves
    // them out; unset keeps them, for the folded and paired forms that may make them exact.
    static WATER_ASKED: OnceLock<bool> = OnceLock::new();
    let water_out =
        *WATER_ASKED.get_or_init(|| std::env::var_os("VICTORY_WATER_LIGHT").is_some_and(|v| v == "0"));
    if water_out && named(shaders, b"CS_TransmissionVolumetrics") {
        return Some("the water's tiled light on a host of 32-lane waves, left out (VICTORY_WATER_LIGHT=0)");
    }
    None
}

/// Confirmed first-scene producers. Prepare these at creation even on a cold
/// launch so cutscene lighting, tiling, and bakes never miss their first frame.
fn scene_input(shaders: &[Arc<Shader>]) -> bool {
    shaders.iter().any(|s| {
        matches!(
            s.hash.as_str(),
            "970c4fbb3b017c0e"
                | "068c90badc86f1fd"
                | "e4a7e088c7780ce8"
                | "ebe4e53f031f5249"
                | "2cc4c197ee29e291"
                | "369cbe906ea72764"
        ) || crate::draw::BAKE_PIXEL_SHADERS.contains(&s.hash.as_str())
    })
}

// SAFETY: D3D12 objects are free-threaded; the graphics state (whose input
// elements point into its own names) is only read after creation.
unsafe impl Send for Pending {}
// SAFETY: as above.
unsafe impl Sync for Pending {}

impl Pending {
    pub(crate) fn new(shaders: Vec<Arc<Shader>>, graphics: Option<Box<GraphicsState>>) -> Pending {
        let mut key = blake3::Hasher::new();
        for s in &shaders {
            key.update(s.stage.as_bytes());
            key.update(s.hash.as_bytes());
        }
        key.update(graphics.as_ref().map(|g| g.describe()).unwrap_or_default().as_bytes());
        let required_initialization = required_initialization(&shaders);
        let scene_input = required_initialization || scene_input(&shaders);
        let screen = (graphics.as_ref().is_some_and(|g| g.screen_pass())
            && shaders.iter().all(|s| s.stage != "mesh"))
            || scene_input;
        let key = key.finalize().to_hex()[..32].to_owned();
        let refused = left_out(&shaders).is_none() && super::library::refused(&key);
        let left_out = left_out(&shaders).or(refused.then_some("its making ended a thread in an earlier run, left out"));
        let pending = Pending {
            screen,
            scene_input,
            required_initialization,
            left_out,
            shaders,
            graphics,
            queue_state: AtomicU8::new(NOT_QUEUED),
            was_slow: AtomicBool::new(false),
            made: OnceLock::new(),
            building: AtomicBool::new(false),
            failed: AtomicBool::new(false),
            rescued: AtomicBool::new(false),
            began: OnceLock::new(),
            key,
            used: AtomicBool::new(false),
            reported_pending: AtomicBool::new(false),
            created_at: Instant::now(),
            first_wait: AtomicU64::new(0),
            compiling: AtomicBool::new(false),
            compile_at: AtomicU64::new(0),
            cut_short: AtomicBool::new(false),
        };
        if refused {
            static SAID: Mutex<Option<std::collections::HashSet<String>>> = Mutex::new(None);
            if SAID.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_default().insert(pending.key.clone()) {
                pending.say_refused();
            }
        }
        pending
    }

    /// Says, once a pipeline, that it is left out for having ended a thread.
    fn say_refused(&self) {
        tracing::info!(
            pipeline = %hashes(self),
            names = ?names(self),
            key = %self.key,
            "a pipeline left out: making it ended a thread in an earlier run (VICTORY_REFUSED_RETRY=1: tried again)"
        );
    }

    pub(super) fn key(&self) -> &str {
        &self.key
    }

    fn make(self: &Arc<Self>) {
        let _ = self.began.set(Instant::now());
        // The closure may be made on a thread of its own ([`hand_off`]), so it
        // carries the pipeline rather than borrows it.
        let pipeline = self.clone();
        self.make_with(move || {
            let began = Instant::now();
            let made = {
                let _building = Building::begin(&pipeline);
                HostPipeline::new(&pipeline.shaders, pipeline.graphics.as_deref())
            };
            super::library::note_time(&pipeline.key, began.elapsed().as_millis() as u64);
            made
        });
    }

    /// Makes it with `build` unless made, or waits for the thread making it until it is made
    /// or given up ([`reap`]). Not inside `made`'s initialisation: a thread that ends while
    /// making a pipeline (a stack overflow in vkd3d-proton under Wine ends it without
    /// unwinding) would hold that for good, and every later caller (a dispatch waiting for
    /// its compute pipeline, on the title's own thread) would wait for ever.
    ///
    /// With [`handoff`] on, a thread that is not one of the pipeline's own hands the
    /// pipeline to one of its own ([`hand_off`]) instead of making it here: the title's
    /// threads have stacks of their own that a host compile overflows at once, and a title
    /// thread that ends is in neither [`NOW_MAKING`] nor [`RESCUING`], so nothing would
    /// notice and the frame would never end.
    fn make_with(self: &Arc<Self>, build: impl FnOnce() -> Option<HostPipeline> + Send + 'static) {
        if self.made.get().is_none() {
            if self.building.swap(true, Ordering::AcqRel) {
                self.wait_made();
                return;
            }
            if handoff() && !on_pipeline_thread() {
                if hand_off(self.clone(), build) {
                    tracing::info!(
                        pipeline = %hashes(self),
                        names = ?names(self),
                        key = %self.key,
                        // SAFETY: a plain query of this thread; the number a thread that
                        // overflows its stack is named by.
                        thread = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() },
                        "a pipeline first asked for on this thread is made on a thread of its own with a \
                         stack of 4 GiB, whose end `reap` sees (VICTORY_PIPELINE_HANDOFF=1)"
                    );
                    self.wait_made();
                }
                return;
            }
            make_here(self, build);
            return;
        }
        let (lock, done) = &DONE;
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
        done.notify_all();
    }

    /// Waits for the thread making it until it is made or given up ([`reap`]); the wait of
    /// a second caller, of a pipeline handed off ([`hand_off`]) and of [`ready`]'s.
    fn wait_made(&self) {
        let (lock, done) = &DONE;
        let mut asked = Instant::now();
        while self.made.get().is_none() && !self.failed.load(Ordering::Acquire) {
            {
                let held = lock.lock().unwrap_or_else(|e| e.into_inner());
                if self.made.get().is_some() || self.failed.load(Ordering::Acquire) {
                    break;
                }
                // (timed: a notification may come between the test and the wait)
                let _ = done.wait_timeout(held, Duration::from_millis(50));
            }
            // Whether the thread making it ended is asked here too: with no frame
            // budget (`VICTORY_PIPELINE_WAIT_MS=0`) `wait` never asks, and a dispatch
            // waiting for its compute pipeline would wait for ever. Outside `DONE`,
            // which `give_up` takes.
            if asked.elapsed() >= Duration::from_secs(1) {
                reap();
                asked = Instant::now();
            }
        }
    }
}

/// Makes `p` with `build` on this thread, whatever `build` does, and wakes those waiting
/// for it.
fn make_here(p: &Pending, build: impl FnOnce() -> Option<HostPipeline>) {
    // A failed translation must complete this queue entry and wake its waiters.
    let made = match catch_unwind(AssertUnwindSafe(build)) {
        Ok(pipeline) => pipeline,
        Err(_) => {
            tracing::warn!(shaders = ?p.shaders, "host pipeline build panicked");
            None
        }
    };
    let _ = p.made.set(made);
    let (lock, done) = &DONE;
    let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
    done.notify_all();
}

/// Whether a pipeline first asked for on a thread that is not one of the pipeline's own
/// is made on a thread of its own ([`hand_off`]); `VICTORY_PIPELINE_HANDOFF=1`; off by
/// default.
///
/// Without it, [`ready`] makes compute pipelines and persistent initialization producers
/// (the ones that cannot be dropped) on the title's thread that first asks for them, and
/// the host's compiler overflows that thread's stack on `CS_Prop_BatchNoCull`
/// (`fdd56d97a806bcca`, the program of the run's 83 and 87): the title's thread ends
/// without unwinding, `building` stays `true`, `made` stays empty, and [`reap`] sees
/// neither (the thread is in neither [`NOW_MAKING`] nor [`RESCUING`]), so `failed` is
/// never set and the frame never ends. Warm, the workers take such a pipeline before the
/// title asks (the early list is built from the last run) and its death is reaped and
/// rescued; any new translation switch empties that list and the title hangs again.
fn handoff() -> bool {
    #[cfg(test)]
    if let Some(on) = HANDOFF_HERE.with(Cell::get) {
        return on;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PIPELINE_HANDOFF").is_some_and(|v| v == "1"))
}

#[cfg(test)]
thread_local! {
    /// For a test's thread alone: [`handoff`].
    static HANDOFF_HERE: Cell<Option<bool>> = const { Cell::new(None) };
}

thread_local! {
    /// Whether this thread makes pipelines: a worker ([`spawn_worker`]) or a thread of
    /// [`start_building`], which [`rescue`] and [`hand_off`] start.
    static ON_PIPELINE_THREAD: Cell<bool> = const { Cell::new(false) };
}

/// Whether this thread is one of the pipeline's own ([`ON_PIPELINE_THREAD`]).
fn on_pipeline_thread() -> bool {
    ON_PIPELINE_THREAD.with(Cell::get)
}

/// Explain a missing host pipeline, including passes skipped before queueing.
/// A completed host pipeline has no missing reason.
#[cfg(feature = "diagnostics")]
pub(crate) fn missing(p: &Pending) -> Option<String> {
    match p.made.get() {
        Some(Some(_)) => None,
        None => Some(p.left_out.unwrap_or("being made").to_owned()),
        Some(None) => {
            let failed: Vec<String> = p
                .shaders
                .iter()
                .filter(|s| matches!(s.translated.get(), Some(None)))
                .map(|s| format!("{} {}", s.stage, s.hash))
                .collect();
            Some(if failed.is_empty() {
                format!("refused {:?}", p.shaders)
            } else {
                failed.join(" + ")
            })
        }
    }
}

/// The hashes of the shaders `p` is made of.
pub(crate) fn hashes(p: &Pending) -> String {
    let hashes: Vec<&str> = p.shaders.iter().map(|s| s.hash.as_str()).collect();
    hashes.join("+")
}

/// Signalled whenever a worker has made a pipeline.
static DONE: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());

/// Waiting allowed per title frame, over all threads.
fn wait_budget() -> Duration {
    static BUDGET: OnceLock<Duration> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let millis = std::env::var("VICTORY_PIPELINE_WAIT_MS")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(500);
        tracing::info!(millis, "host pipeline wait budget per frame");
        Duration::from_millis(millis)
    })
}

/// As [`wait_budget`], for passes over the screen (`VICTORY_SCREEN_WAIT_MS`,
/// 10 s; 0: like the others). Below the title's 30 s watchdog.
fn screen_budget() -> Duration {
    static BUDGET: OnceLock<Duration> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let millis = std::env::var("VICTORY_SCREEN_WAIT_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(10_000);
        Duration::from_millis(millis)
    })
}

/// What a pipeline still being made may take of a frame's budget after the
/// first frame that waited for it (`VICTORY_PIPELINE_WAIT_AGAIN_MS`; unset:
/// [`wait_budget`] every frame, as before). The budget is a frame's, so one
/// 3.4 s compile cost about seven frames of half a second each; with this a
/// draw whose pipeline is not made by then is dropped sooner (it pops in
/// later) instead of holding up each frame. Not for passes over the screen.
fn wait_again_budget() -> Option<Duration> {
    static BUDGET: OnceLock<Option<Duration>> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let millis = std::env::var("VICTORY_PIPELINE_WAIT_AGAIN_MS").ok()?.trim().parse::<u64>().ok()?;
        tracing::info!(millis, "host pipeline wait budget after its first frame");
        Some(Duration::from_millis(millis))
    })
}

/// The most a pipeline may wait in frame `frame`: `full` in the first frame
/// that waited for it (`first_wait` is that frame plus one, 0 if none),
/// `again` in later ones.
fn budget_for(first_wait: u64, frame: u64, full: Duration, again: Option<Duration>) -> Duration {
    if first_wait == 0 || first_wait == frame.wrapping_add(1) {
        full
    } else {
        again.unwrap_or(full)
    }
}

/// Whether passes over the screen go before the others.
fn screens_first() -> bool {
    !screen_budget().is_zero()
}

/// Pipelines queued and not made yet.
static WAITING: AtomicU64 = AtomicU64::new(0);

/// Pipelines queued and not made yet (for the frame line).
pub(crate) fn waiting() -> u64 {
    WAITING.load(Ordering::Relaxed)
}

/// The host pipeline if it is made (or is made within the frame's budget);
/// queues it on first use.
pub(crate) fn ready(p: &Arc<Pending>) -> Option<&HostPipeline> {
    if p.left_out.is_some() || p.failed.load(Ordering::Relaxed) {
        return None;
    }
    // A still-pending pipeline was requested by the title too. Prewarm it
    // on the next launch, even if this run never got to use it.
    let first_use = !p.used.load(Ordering::Relaxed) && !p.used.swap(true, Ordering::Relaxed);
    if first_use {
        super::library::note_used(&p.key);
    }
    let age_at_request = p.made.get().is_none().then(|| p.created_at.elapsed().as_millis() as u64);
    if age_at_request.is_some() {
        start(p, REQUESTED);
        if p.required_initialization || (p.graphics.is_none() && compute_waits()) {
            // OnceLock waits for a worker already compiling this pipeline,
            // or compiles it here if workers have not taken it yet. The
            // ordinary shared frame budget cannot discard a one-time write
            // or a compute dispatch.
            p.make();
        } else {
            wait(p, crate::frame::current());
        }
    }
    if p.made.get().is_none() && !p.reported_pending.swap(true, Ordering::Relaxed) {
        tracing::info!(
            frame = crate::frame::current(),
            pipeline = %p.key,
            shaders = ?p.shaders,
            screen = p.screen,
            scene_input = p.scene_input,
            age_at_request_ms = age_at_request.unwrap_or(0),
            queued = WAITING.load(Ordering::Relaxed),
            "requested pipeline still compiling after its wait budget; its draw or dispatch cannot run"
        );
    }
    if first_use && p.required_initialization {
        tracing::info!(frame = crate::frame::current(), shaders = ?p.shaders,
            ready = p.made.get().is_some_and(|made| made.is_some()),
            "persistent initialization pipeline resolved before its first dispatch");
    }
    p.made.get()?.as_ref()
}

/// Whether a dispatch waits for its compute pipeline until it is made,
/// whatever the frame's budget ([`wait_budget`]); a draw still waits within
/// the budget and is dropped while its pipeline is not there.
///
/// A dropped draw is drawn again in the next frame. A dropped dispatch may
/// not be: the title runs some compute passes once, when a scene changes
/// (a buffer reset or cleared), and what they leave is read for as long as
/// the scene lasts. In the prison corridor a compute program met for the
/// first time took 4.4 s to make on a 16 GB machine; its one dispatch was
/// dropped after the half second of budget, and the windows of the room
/// before stayed blended over the whole picture for minutes (run 195).
/// A wait of seconds once (the pipeline library has it on the next run)
/// against a picture wrong until the scene ends.
/// On by default; `VICTORY_PIPELINE_COMPUTE_WAIT=0`: within the budget, as
/// before.
fn compute_waits() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PIPELINE_COMPUTE_WAIT").is_none_or(|v| v != "0"))
}

/// Makes `p` on this thread if it is not made yet (waiting for a worker
/// that is making it); whether it has a host pipeline.
pub(crate) fn now(p: &Arc<Pending>) -> bool {
    if p.left_out.is_some() || p.failed.load(Ordering::Relaxed) {
        return false;
    }
    p.make();
    p.made.get().is_some_and(|made| made.is_some())
}

/// At the title's creation of a pipeline: starts it at once if an earlier
/// run drew with it (during loading, so the world's first frames find it),
/// or if it is a confirmed opening-scene / bake producer.
pub(crate) fn early(p: &Arc<Pending>) {
    if p.left_out.is_some() {
        return;
    }
    if !p.shaders.is_empty() && (p.scene_input || super::library::wanted_early(&p.key)) {
        super::library::EARLY.fetch_add(1, Ordering::Relaxed);
        start(p, if p.scene_input { REQUESTED } else { EARLY });
    }
}

/// Whether the frame's budget is one for all threads together: a thread
/// that waits takes what is left of it and gives back what it did not
/// use. Counted only when a wait had ended, the budget was one per thread:
/// each of the title's five recording threads began its first wait of a
/// frame with nothing counted yet and waited the whole half second, 2.5 s
/// of waiting in every frame in which pipelines were being made (runs
/// 34-49: "2504 ms waiting for pipelines" in each such frame).
/// On by default; `VICTORY_PIPELINE_WAIT_SHARED=0` counts as before.
fn shared_budget() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PIPELINE_WAIT_SHARED").is_none_or(|v| v != "0"))
}

/// (Local, from foxhound aa50ac36.) Whether a draw waits only for a pipeline
/// a worker is making, or one a worker is free to take at once (off by
/// default, as before; `VICTORY_PIPELINE_WAIT_FREE=1` turns it on). In a burst of new pipelines (a part of the world not
/// seen before: 80 to 140 made in ten seconds, against 2), every worker was
/// in a translation or a driver compile and the pipelines draws asked for
/// queued behind them: each frame then waited its whole half second for one
/// no worker had begun, and dropped its draws all the same (foxhound: frames
/// of 510 to 560 ms for 17 s, and again for 11 s, each time ending as the
/// queue drained). A draw that does not wait is dropped until its pipeline
/// is made, as after a wait that ran out. A wait that began while a worker
/// was free ends once all are busy and none has taken its pipeline. Passes
/// over the screen, dispatches and first-scene and bake producers wait as
/// before. VIctory-NVIDIA has the same rule behind its
/// `VICTORY_PIPELINE_WAIT_FREE=1` (off by default there).
fn waits_for_free_only() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PIPELINE_WAIT_FREE").is_some_and(|v| v == "1"))
}

/// Workers that take any pipeline (not those for passes over the screen
/// alone), and how many of them are making one now.
static GENERAL_WORKERS: AtomicUsize = AtomicUsize::new(0);
static GENERAL_BUSY: AtomicUsize = AtomicUsize::new(0);

/// Draws that did not wait for a pipeline queued behind busy workers
/// ([`waits_for_free_only`]), since the last batch was told of.
static NOT_WAITED: AtomicU64 = AtomicU64::new(0);

/// Whether a pipeline in `state` can only sit behind busy workers: no
/// worker is making it, and every one of them is making another.
fn behind_busy_workers(state: u8, busy: usize, workers: usize) -> bool {
    state != MAKING && workers > 0 && busy >= workers
}

/// [`behind_busy_workers`] for `p` now.
fn sits_behind_busy_workers(p: &Pending) -> bool {
    #[cfg(test)]
    if let Some((busy, workers)) = BUSY_HERE.with(Cell::get) {
        return behind_busy_workers(p.queue_state.load(Ordering::Relaxed), busy, workers);
    }
    behind_busy_workers(
        p.queue_state.load(Ordering::Relaxed),
        GENERAL_BUSY.load(Ordering::Relaxed),
        GENERAL_WORKERS.load(Ordering::Relaxed),
    )
}

#[cfg(test)]
thread_local! {
    /// For a test's thread alone: the worker counts [`sits_behind_busy_workers`] reads.
    static BUSY_HERE: Cell<Option<(usize, usize)>> = const { Cell::new(None) };
}

/// Waits on [`DONE`] until `p` is made or `budget` from `started` is over,
/// and no longer than `cap` says when it says something (what is left of a
/// grace into a compile, [`grace_left`]; or a draw's look at the workers).
fn wait_capped(
    p: &Pending,
    started: Instant,
    budget: Duration,
    mut cap: impl FnMut() -> Option<Duration>,
) {
    let (lock, done) = &DONE;
    let mut held = lock.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if p.made.get().is_some() || p.failed.load(Ordering::Relaxed) {
            return;
        }
        let mut rest = budget.saturating_sub(started.elapsed());
        if let Some(cap) = cap() {
            rest = rest.min(cap);
        }
        if rest.is_zero() {
            return;
        }
        held = done.wait_timeout(held, rest).unwrap_or_else(|e| e.into_inner()).0;
    }
}

/// Waits for `p` while frame `frame` has budget left.
fn wait(p: &Pending, frame: u64) {
    let screen = p.screen && screens_first();
    // A draw does not wait for the driver's compile; a pass over the screen
    // or a dispatch only [`compile_grace`] into it ([`grace_of`]).
    let grace = grace_of(p);
    if grace.is_some_and(|g| compile_over(p, g)) {
        return;
    }
    // A draw waits only for a pipeline a worker makes or can take now.
    let free_only = !p.screen && !p.scene_input && p.graphics.is_some() && waits_for_free_only();
    if free_only && sits_behind_busy_workers(p) {
        NOT_WAITED.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let budget = if screen { screen_budget() } else { wait_budget() };
    if budget.is_zero() {
        return;
    }
    // Not for one being made longer than that already: what takes seconds
    // ends in some later frame whatever this one waits, and every frame
    // that drew with it waited the whole budget for nothing (run merged1:
    // one pipeline 91 s in the making, 500 ms of each 684 ms frame).
    // Passes over the screen keep their budget. `VICTORY_PIPELINE_WAIT_LONG=1`:
    // waited for, as before. Asked before the budget is taken, so none of
    // it is held for nothing.
    if !screen && making_long(p) {
        return;
    }
    // The frame the budget belongs to, and what was waited of it (or is
    // taken by a thread waiting now); of the passes over the screen too.
    static SPENT: [Mutex<(u64, Duration)>; 2] = [const { Mutex::new((u64::MAX, Duration::ZERO)) }; 2];
    let spent_of = &SPENT[usize::from(screen)];
    let again = if screen { None } else { wait_again_budget() };
    let shared = shared_budget();
    let left = {
        let mut spent = spent_of.lock().unwrap_or_else(|e| e.into_inner());
        if spent.0 != frame {
            *spent = (frame, Duration::ZERO);
        }
        let mut left = budget.saturating_sub(spent.1);
        // Marked only when it may wait, so one dropped without waiting has
        // its full budget the next frame. Up to five recording threads may
        // wait for it at once. Only what is taken here is given back below.
        if let Some(again) = again.filter(|_| !left.is_zero()) {
            let mine = frame.wrapping_add(1);
            let first = match p.first_wait.compare_exchange(0, mine, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => mine,
                Err(first) => first,
            };
            left = left.min(budget_for(first, frame, budget, Some(again)));
        }
        if shared {
            spent.1 += left;
        }
        left
    };
    if left.is_zero() {
        return;
    }
    let started = Instant::now();
    // (A draw looks again every few ms whether it now sits behind busy
    // workers: a free one may have taken another pipeline.)
    const LOOK_AGAIN: Duration = Duration::from_millis(5);
    wait_capped(p, started, left, || {
        let cap = grace.and_then(|g| grace_left(p, g));
        if !free_only {
            cap
        } else if sits_behind_busy_workers(p) {
            Some(Duration::ZERO)
        } else {
            Some(cap.map_or(LOOK_AGAIN, |c| c.min(LOOK_AGAIN)))
        }
    });
    let elapsed = started.elapsed();
    let waited = elapsed.min(left);
    if let Some(g) = grace
        && !g.is_zero()
        && p.made.get().is_none()
        && compile_over(p, g)
        && !p.cut_short.swap(true, Ordering::Relaxed)
    {
        tracing::info!(
            ms = waited.as_millis() as u64,
            screen = p.screen,
            shaders = %hashes(p),
            "a pipeline's wait ended into its driver compile (VICTORY_PIPELINE_COMPILE_GRACE_MS; dropped until made)"
        );
    }
    if p.made.get().is_none() && waited >= left {
        reap();
        stalled(p, waited);
    }
    if screen && waited > Duration::from_millis(500) {
        tracing::info!(
            ms = waited.as_millis() as u64,
            made = p.made.get().is_some(),
            shaders = ?p.shaders,
            "a pass over the screen was waited for (VICTORY_SCREEN_WAIT_MS=0: dropped past half a second a frame)"
        );
    }
    {
        let mut spent = spent_of.lock().unwrap_or_else(|e| e.into_inner());
        // A frame that began meanwhile has its own budget.
        if spent.0 == frame {
            if shared {
                spent.1 = spent.1.saturating_sub(left - waited);
            } else {
                spent.1 += waited;
            }
        }
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(
        crate::copystat::C::PipelineWaitUs,
        started.elapsed().as_micros() as u64,
    );
}

/// Whether `p` has been in the making for longer than a second.
fn making_long(p: &Pending) -> bool {
    static WAIT_LONG: OnceLock<bool> = OnceLock::new();
    !*WAIT_LONG.get_or_init(|| std::env::var_os("VICTORY_PIPELINE_WAIT_LONG").is_some_and(|v| v == "1"))
        && p.began.get().is_some_and(|t| t.elapsed() > Duration::from_secs(1))
}

const NOT_QUEUED: u8 = 0;
const EARLY: u8 = 1;
const REQUESTED: u8 = 2;
const MAKING: u8 = 3;

/// How many workers may make pipelines at once that are known to take long
/// and that no draw has asked for: a quarter of them. On a fresh cache (a
/// change of the translator or the driver) the early list begins with
/// programs that take tens of seconds each: all 16 workers were in them
/// through the whole of the title's loading, 97 pipelines made in 20 s, and
/// the first minute and a half of the world ran at 0.5 to 1.6 s a frame,
/// dropping up to 2,900 draws a frame (run shaders-1).
/// `VICTORY_PIPELINE_SLOW=0`: in the order the title creates them, as before.
fn slow_limit() -> usize {
    static LIMIT: OnceLock<usize> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        if std::env::var_os("VICTORY_PIPELINE_SLOW").is_some_and(|v| v == "0") {
            usize::MAX
        } else {
            (worker_count(None, std::thread::available_parallelism().map_or(2, |n| n.get())) / 4).max(1)
        }
    })
}

struct Queue {
    /// Requested passes over the screen: before all others, and the only ones
    /// [`SCREEN_WORKERS`] take.
    screen: VecDeque<Arc<Pending>>,
    early: VecDeque<Arc<Pending>>,
    /// Those of the early ones known to take long, and how many of them are
    /// being made ([`slow_limit`]).
    slow: VecDeque<Arc<Pending>>,
    slow_now: usize,
    requested: VecDeque<Arc<Pending>>,
}

impl Queue {
    const fn new() -> Self {
        Self {
            screen: VecDeque::new(),
            early: VecDeque::new(),
            slow: VecDeque::new(),
            slow_now: 0,
            requested: VecDeque::new(),
        }
    }

    /// Queues an unrequested pipeline or promotes one queued at creation.
    /// Returns whether it is new to the queue, or `None` if nothing changed.
    fn push(&mut self, p: &Arc<Pending>, priority: u8) -> Option<bool> {
        self.push_as(p, priority, slow_limit() != usize::MAX && super::library::slow(&p.key))
    }

    fn push_as(&mut self, p: &Arc<Pending>, priority: u8, slow: bool) -> Option<bool> {
        let prev = p.queue_state.load(Ordering::Relaxed);
        if prev >= priority {
            return None;
        }
        p.queue_state.store(priority, Ordering::Relaxed);
        if priority == REQUESTED && p.screen && screens_first() {
            self.screen.push_back(p.clone());
        } else if priority == REQUESTED {
            self.requested.push_back(p.clone());
        } else if slow {
            self.slow.push_back(p.clone());
        } else {
            self.early.push_back(p.clone());
        }
        Some(prev == NOT_QUEUED)
    }

    fn pop(&mut self, screens_only: bool, slow_limit: usize) -> Option<Arc<Pending>> {
        // An early entry can have been promoted and claimed already.
        let unclaimed = |list: &mut VecDeque<Arc<Pending>>| {
            std::iter::from_fn(|| list.pop_front()).find(|p| p.queue_state.load(Ordering::Relaxed) == EARLY)
        };
        let mut p = self.screen.pop_front();
        if p.is_none() && !screens_only {
            p = self.requested.pop_front().or_else(|| unclaimed(&mut self.early));
            if p.is_none() && self.slow_now < slow_limit {
                p = unclaimed(&mut self.slow);
                if let Some(p) = &p {
                    p.was_slow.store(true, Ordering::Relaxed);
                    self.slow_now += 1;
                }
            }
        }
        let p = p?;
        p.queue_state.store(MAKING, Ordering::Relaxed);
        Some(p)
    }
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue::new());
static AVAILABLE: Condvar = Condvar::new();

/// Start or promote work for a draw without waiting behind the entire early
/// list. Queue changes and worker claims happen under the same lock.
fn start(p: &Arc<Pending>, priority: u8) {
    if p.queue_state.load(Ordering::Relaxed) >= priority {
        return;
    }
    if !workers() {
        if p.queue_state.swap(MAKING, Ordering::Relaxed) == NOT_QUEUED {
            p.make();
        }
        return;
    }
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(new) = queue.push(p, priority) {
        if new {
            PEAK.fetch_max(WAITING.fetch_add(1, Ordering::Relaxed) + 1, Ordering::Relaxed);
        }
        // (One woken could be a worker that takes passes over the screen
        // alone: it would leave the pipeline to nobody.)
        AVAILABLE.notify_all();
    }
}

/// Workers that make passes over the screen alone, besides the others.
const SCREEN_WORKERS: usize = 2;

fn next(screens_only: bool) -> Arc<Pending> {
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if let Some(p) = queue.pop(screens_only, slow_limit()) {
            if !screens_only {
                GENERAL_BUSY.fetch_add(1, Ordering::Relaxed);
            }
            return p;
        }
        queue = AVAILABLE.wait(queue).unwrap_or_else(|e| e.into_inner());
    }
}

/// How many workers make pipelines: `asked` (`VICTORY_PIPELINE_WORKERS`, 1 to
/// 64), else two thirds of the logical processors, 2 to 16. They run below the
/// title's own threads, and a cold cache queues hundreds at once.
fn worker_count(asked: Option<usize>, processors: usize) -> usize {
    worker_count_for(asked, processors, false)
}

fn worker_count_for(asked: Option<usize>, processors: usize, limited_ram: bool) -> usize {
    match asked {
        Some(n) => n.clamp(1, 64),
        None if limited_ram => (processors * 3 / 4).clamp(2, 8),
        None => (processors * 2 / 3).clamp(2, 16),
    }
}

/// Starts the workers ([`worker_count`]) on first use.
fn workers() -> bool {
    static RUNNING: OnceLock<bool> = OnceLock::new();
    *RUNNING.get_or_init(|| {
        let mut running = false;
        let workers = worker_count_for(
            std::env::var("VICTORY_PIPELINE_WORKERS")
                .ok()
                .and_then(|v| v.trim().parse().ok()),
            std::thread::available_parallelism().map_or(2, |n| n.get()),
            crate::residency::limited_host_ram(),
        );
        tracing::info!(workers, "pipeline workers");
        let screens = if screens_first() { SCREEN_WORKERS } else { 0 };
        WORKERS.store(workers, Ordering::Relaxed);
        for i in 0..workers + screens {
            running |= spawn_worker(i);
        }
        running
    })
}

/// Workers that take any pipeline (the rest, up to [`SCREEN_WORKERS`] more,
/// take passes over the screen alone).
static WORKERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Starts worker `i` (its slot in [`NOW_MAKING`]); whether it started.
fn spawn_worker(i: usize) -> bool {
    {
        {
            let screens_only = i >= WORKERS.load(Ordering::Relaxed);
            let spawned = std::thread::Builder::new()
                .name(format!("victory-pipelines-{i}"))
                .stack_size(victory_shader::emit::PIPELINE_STACK)
                .spawn(move || {
                    // A worker makes pipelines here; a pipeline first asked for on this
                    // thread is not handed off again ([`handoff`]).
                    ON_PIPELINE_THREAD.with(|on| on.set(true));
                    // Below the title's own threads (loading, recording),
                    // and the streaming one, which is below normal itself
                    // (`VICTORY_PIPELINE_LOWEST=0`: level with it, as before).
                    let lowest = !screens_only && std::env::var_os("VICTORY_PIPELINE_LOWEST").is_none_or(|v| v != "0");
                    // SAFETY: a plain call on our own thread.
                    unsafe {
                        use windows::Win32::System::Threading::*;
                        let priority = if lowest { THREAD_PRIORITY_LOWEST } else { THREAD_PRIORITY_BELOW_NORMAL };
                        let _ = SetThreadPriority(GetCurrentThread(), priority);
                    }
                    loop {
                        let p = next(screens_only);
                        // SAFETY: a plain query of this thread.
                        let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
                        *NOW_MAKING[i.min(NOW_MAKING.len() - 1)].lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(Making { pipeline: p.clone(), thread: tid, since: Instant::now() });
                        p.make();
                        if !screens_only {
                            GENERAL_BUSY.fetch_sub(1, Ordering::Relaxed);
                        }
                        *NOW_MAKING[i.min(NOW_MAKING.len() - 1)].lock().unwrap_or_else(|e| e.into_inner()) = None;
                        if p.was_slow.load(Ordering::Relaxed) {
                            let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                            queue.slow_now -= 1;
                            AVAILABLE.notify_all();
                        }
                        if WAITING.fetch_sub(1, Ordering::Relaxed) == 1 {
                            drained();
                        } else {
                            super::library::save(false);
                        }
                    }
                });
            match spawned {
                Err(e) => {
                    tracing::warn!(error = %e, "no pipeline worker");
                    false
                }
                Ok(_) => {
                    if !screens_only {
                        GENERAL_WORKERS.fetch_add(1, Ordering::Relaxed);
                    }
                    true
                }
            }
        }
    }
}

/// What a worker is making, on which thread, since when.
struct Making {
    pipeline: Arc<Pending>,
    thread: u32,
    since: Instant,
}

/// What each worker is making ([`stalled`], [`reap`]).
static NOW_MAKING: [Mutex<Option<Making>>; 80] = [const { Mutex::new(None) }; 80];

/// Whether the thread with id `tid` has ended (or is no more).
fn ended(tid: u32) -> bool {
    use windows::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows::Win32::System::Threading::{GetExitCodeThread, OpenThread, THREAD_QUERY_LIMITED_INFORMATION};
    // SAFETY: plain queries of a thread of this process, its handle closed.
    unsafe {
        let Ok(thread) = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, false, tid) else {
            return true;
        };
        let mut code = 0u32;
        let ok = GetExitCodeThread(thread, &mut code).is_ok();
        let _ = CloseHandle(thread);
        ok && code != STILL_ACTIVE.0 as u32
    }
}

/// The names the title's shader containers carry (`CS_..._1234abcd`), for
/// the log: printable runs of a stage prefix, an underscore and more.
fn names(p: &Pending) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for shader in &p.shaders {
        for name in super::container_names(&shader.container) {
            if !found.contains(&name) {
                found.push(name);
            }
        }
    }
    found
}

/// Pipelines whose worker ended while making them (a stack overflow in the
/// host's compiler ends a thread under Wine without an exception anyone can
/// catch): made once more on a thread with [`RESCUE_STACK`] ([`rescue`]), and the
/// worker started again. A pipeline whose second making ends its thread too is
/// failed, so draws go without it at once and no frame waits for it, and noted,
/// so no later run makes it. Before this, the pipeline stayed "being made" for
/// good, and every frame that drew with it waited the whole half second (run 6:
/// 500 ms of each 525 ms frame); then it was failed at the first death, and its
/// dispatch dropped (#39: `CS_Prop_BatchNoCull` under Proton, right before the
/// title's write to 0 at +0x23cf683).
fn reap() {
    for (i, slot) in NOW_MAKING.iter().enumerate() {
        let dead = {
            let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
            match slot.as_ref() {
                Some(m) if m.since.elapsed() > Duration::from_secs(2) && ended(m.thread) => slot.take(),
                _ => None,
            }
        };
        let Some(m) = dead else { continue };
        let p = &m.pipeline;
        if p.was_slow.load(Ordering::Relaxed) {
            let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            queue.slow_now = queue.slow_now.saturating_sub(1);
        }
        if i < WORKERS.load(Ordering::Relaxed) {
            // The worker that ended was one of the general ones: make the
            // counts say so until its replacement is started below.
            let _ = GENERAL_BUSY.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |b| Some(b.saturating_sub(1)));
            let _ = GENERAL_WORKERS.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |w| Some(w.saturating_sub(1)));
        }
        let _ = WAITING.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |w| Some(w.saturating_sub(1)));
        let again = rescues() && !p.rescued.swap(true, Ordering::AcqRel) && rescue(p.clone());
        tracing::warn!(
            pipeline = %hashes(p),
            names = ?names(p),
            key = %p.key,
            thread = m.thread,
            after_ms = m.since.elapsed().as_millis() as u64,
            again,
            "a pipeline worker ended while making a pipeline (a stack overflow in the host's compiler?): \
             made again on a thread with a larger stack if `again` (VICTORY_PIPELINE_RESCUE=0: not), \
             and the worker is started again"
        );
        if !again {
            give_up(p);
        }
        spawn_worker(i);
    }
    let gone: Vec<Making> = {
        let mut rescuing = RESCUING.lock().unwrap_or_else(|e| e.into_inner());
        let (gone, alive) = std::mem::take(&mut *rescuing).into_iter().partition(|m| m.pipeline.made.get().is_some() || ended(m.thread));
        *rescuing = alive;
        gone
    };
    for m in gone {
        if m.pipeline.made.get().is_none() {
            tracing::warn!(
                pipeline = %hashes(&m.pipeline),
                names = ?names(&m.pipeline),
                key = %m.pipeline.key,
                after_ms = m.since.elapsed().as_millis() as u64,
                "making a pipeline on a thread of its own ended that thread, with a stack of 4 GiB: \
                 its draws and dispatches go without it, later runs leave it out (VICTORY_REFUSED_RETRY=1: tried again)"
            );
            give_up(&m.pipeline);
        }
    }
}

/// The stack of the thread that makes a pipeline again after its worker ended ([`rescue`]):
/// reserved only, its pages committed as they are used. vkd3d-proton converts DXIL
/// recursively over its control flow, and one compute program used all 256 MiB of
/// a worker's ([`victory_shader::emit::PIPELINE_STACK`]).
const RESCUE_STACK: usize = 4 << 30;

/// Pipelines being made again on a thread of their own ([`rescue`]), for [`reap`].
static RESCUING: Mutex<Vec<Making>> = Mutex::new(Vec::new());

/// Whether a pipeline whose worker ended is made again ([`rescue`]); `VICTORY_PIPELINE_RESCUE=0`: not.
fn rescues() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PIPELINE_RESCUE").is_none_or(|v| v != "0"))
}

/// Makes `p` again on a thread with [`RESCUE_STACK`]; whether that thread started.
fn rescue(p: Arc<Pending>) -> bool {
    rescue_with(p, |p| {
        let _building = Building::begin(p);
        HostPipeline::new(&p.shaders, p.graphics.as_deref())
    })
}

fn rescue_with(p: Arc<Pending>, build: impl FnOnce(&Pending) -> Option<HostPipeline> + Send + 'static) -> bool {
    start_building(p, "victory-pipeline-rescue", build)
}

/// Makes `p` on a thread of its own named `name`, with [`RESCUE_STACK`]; whether that thread
/// started. Its tid and its end go where [`reap`] looks for them ([`RESCUING`]), and that is
/// the whole point: the thread that ends while making a pipeline is seen, and its pipeline
/// made again ([`rescue`]) or given up, not left "being made" for ever.
fn start_building(p: Arc<Pending>, name: &str, build: impl FnOnce(&Pending) -> Option<HostPipeline> + Send + 'static) -> bool {
    let (tell, told) = std::sync::mpsc::channel();
    let pipeline = p.clone();
    let started = std::thread::Builder::new()
        .name(name.to_owned())
        .stack_size(RESCUE_STACK)
        .spawn(move || {
            ON_PIPELINE_THREAD.with(|on| on.set(true));
            // SAFETY: a plain query of this thread.
            let _ = tell.send(unsafe { windows::Win32::System::Threading::GetCurrentThreadId() });
            let made = catch_unwind(AssertUnwindSafe(|| build(&pipeline))).unwrap_or(None);
            let _ = pipeline.made.set(made);
            let (lock, done) = &DONE;
            let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
            done.notify_all();
        });
    if started.is_err() {
        return false;
    }
    let Ok(thread) = told.recv() else { return false };
    RESCUING.lock().unwrap_or_else(|e| e.into_inner()).push(Making { pipeline: p, thread, since: Instant::now() });
    true
}

/// Makes `p` on a thread of its own with [`RESCUE_STACK`], as [`rescue`] does, but for a
/// pipeline that is not in the making yet: the one a thread that is not one of the
/// pipeline's own was the first to ask for ([`handoff`]); whether that thread started.
/// `p.rescued` is left alone: this is its first making.
///
/// A caller's thread of the title has a stack a host compile overflows at once, and its end
/// is seen by nothing: not in [`NOW_MAKING`] (workers only), not in [`RESCUING`], so
/// [`reap`] never gives its pipeline up. The thread started here is registered before it is
/// given `build`, so an ended one is given up by the existing [`reap`] (its `RESCUING`
/// branch, `give_up`, `note_refused`), and the caller waiting in [`Pending::wait_made`]
/// returns.
fn hand_off(p: Arc<Pending>, build: impl FnOnce() -> Option<HostPipeline> + Send + 'static) -> bool {
    // `build` crosses only once the thread runs: one that could not be started leaves it
    // here, and the caller makes the pipeline itself, as it would without the switch.
    let (give, given) = std::sync::mpsc::channel::<Box<dyn FnOnce() -> Option<HostPipeline> + Send>>();
    let pipeline = p.clone();
    let started = std::thread::Builder::new()
        .name("victory-pipeline-handoff".to_owned())
        .stack_size(RESCUE_STACK)
        .spawn(move || {
            ON_PIPELINE_THREAD.with(|on| on.set(true));
            // SAFETY: a plain query of this thread.
            let thread = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
            RESCUING.lock().unwrap_or_else(|e| e.into_inner()).push(Making {
                pipeline: pipeline.clone(),
                thread,
                since: Instant::now(),
            });
            let made = match given.recv() {
                Ok(build) => catch_unwind(AssertUnwindSafe(build)).unwrap_or(None),
                // The caller ended between starting this thread and giving it the
                // pipeline: made as a pipeline that has no host pipeline, not for ever
                // "being made".
                Err(_) => None,
            };
            let _ = pipeline.made.set(made);
            let (lock, done) = &DONE;
            let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
            done.notify_all();
        });
    if started.is_err() {
        make_here(&p, build);
        return false;
    }
    let build: Box<dyn FnOnce() -> Option<HostPipeline> + Send> = Box::new(build);
    let _ = give.send(build);
    true
}

/// `p` is not made: its draws and dispatches go without it, no one waits for it, and no
/// later run makes it.
fn give_up(p: &Pending) {
    p.failed.store(true, Ordering::Release);
    super::library::note_refused(&p.key, &hashes(p));
    let (lock, done) = &DONE;
    let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
    done.notify_all();
}

/// A wait used up what was left of the frame's budget and `p` is still not
/// made: said, at most every 2 s, with what the workers are making, so a
/// pipeline that nobody makes (or whose making does not end) is named.
fn stalled(p: &Pending, waited: Duration) {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
            return;
        }
        *last = Some(Instant::now());
    }
    let workers: Vec<String> = NOW_MAKING
        .iter()
        .enumerate()
        .filter_map(|(i, w)| {
            let w = w.lock().unwrap_or_else(|e| e.into_inner());
            w.as_ref().map(|m| {
                format!("{i}: {} on thread {} for {} ms", hashes(&m.pipeline), m.thread, m.since.elapsed().as_millis())
            })
        })
        .collect();
    let queued = {
        let q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        format!(
            "screen {}, requested {}, early {}, slow {} ({} of them being made)",
            q.screen.len(),
            q.requested.len(),
            q.early.len(),
            q.slow.len(),
            q.slow_now
        )
    };
    tracing::warn!(
        pipeline = %hashes(p),
        key = %p.key,
        screen = p.screen,
        queue_state = p.queue_state.load(Ordering::Relaxed),
        waited_ms = waited.as_millis() as u64,
        waiting = WAITING.load(Ordering::Relaxed),
        %queued,
        making = ?workers,
        "a pipeline waited for the whole of the frame's budget and is not made"
    );
}

/// The most pipelines waiting at once since the workers last ran out.
static PEAK: AtomicU64 = AtomicU64::new(0);

/// The workers ran out of work: logged after a batch of 10 or more, and
/// the cache saved (at most every 20 s).
fn drained() {
    use super::library::{EARLY, LOADED, MADE};
    if PEAK.swap(0, Ordering::Relaxed) >= 10 {
        tracing::info!(
            made = MADE.load(Ordering::Relaxed),
            loaded = LOADED.load(Ordering::Relaxed),
            started_early = EARLY.load(Ordering::Relaxed),
            draws_not_waited = NOT_WAITED.swap(0, Ordering::Relaxed),
            "host pipelines all made (draws_not_waited: draws that did not wait behind busy workers, VICTORY_PIPELINE_WAIT_FREE)"
        );
    }
    super::library::save(false);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [`handoff`] and [`ON_PIPELINE_THREAD`] for one test's thread, reset when it ends: a
    /// test does not depend on the environment or on the order tests run in.
    struct Switches;

    impl Switches {
        fn new(handoff: Option<bool>, pipeline_thread: bool) -> Switches {
            HANDOFF_HERE.with(|here| here.set(handoff));
            ON_PIPELINE_THREAD.with(|on| on.set(pipeline_thread));
            Switches
        }
    }

    impl Drop for Switches {
        fn drop(&mut self) {
            HANDOFF_HERE.with(|here| here.set(None));
            ON_PIPELINE_THREAD.with(|on| on.set(false));
        }
    }

    #[test]
    fn initialization_producers_are_started_early_without_classifying_recurring_skinning() {
        let pending = |stage: &'static str, text: &[u8]| {
            // Real containers identify their stage. Keep the synthetic
            // containers distinct too: the shader factory deduplicates bytes.
            let data = [stage.as_bytes(), b":", text].concat();
            Pending::new(vec![super::super::shader(stage, &data)], None)
        };
        let name = b"CS_ComputeBlendshapeMappings";
        let p = pending("compute", name);
        assert!(p.required_initialization && p.scene_input && p.screen);
        assert!(!pending("pixel", name).required_initialization);
        assert!(!pending("compute", b"CS_PedStandardSkinning_0").required_initialization);
    }

    #[cfg(feature = "diagnostics")]
    #[test]
    fn an_intentionally_skipped_pipeline_reports_its_reason() {
        let mut pending = Pending::new(Vec::new(), None);
        assert_eq!(missing(&pending).as_deref(), Some("being made"));
        pending.left_out = Some("sample pass disabled");
        let pending = Arc::new(pending);
        assert!(ready(&pending).is_none());
        assert_eq!(pending.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
        assert_eq!(missing(&pending).as_deref(), pending.left_out);
    }

    #[test]
    fn first_initialization_dispatch_waits_for_the_compiler_past_the_frame_budget() {
        let mut p = Pending::new(Vec::new(), None);
        p.required_initialization = true;
        // A worker has already claimed this pipeline, but its driver compile
        // has not finished. No real GPU or proprietary shader is needed.
        p.queue_state.store(MAKING, Ordering::Relaxed);
        let p = Arc::new(p);
        let entered = Arc::new(std::sync::Barrier::new(2));
        let (release, gate) = std::sync::mpsc::channel();
        let (returned, result) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let worker = p.clone();
            let worker_entered = entered.clone();
            scope.spawn(move || {
                let _switches = Switches::new(Some(false), false);
                // `make_with` may hand the making to a thread of its own: the
                // compile's gates cross with it.
                worker.make_with(move || {
                    worker_entered.wait();
                    gate.recv().unwrap();
                    None
                });
            });
            entered.wait();
            scope.spawn(|| returned.send(ready(&p).is_some()).unwrap());
            // The default frame budget is 500 ms. The dispatch must still
            // be waiting after that budget, rather than returning pending.
            let early = result.recv_timeout(Duration::from_millis(650));
            release.send(()).unwrap();
            assert!(matches!(early, Err(std::sync::mpsc::RecvTimeoutError::Timeout)));
            assert!(!result.recv_timeout(Duration::from_secs(10)).unwrap());
        });
        assert!(p.made.get().is_some());
        assert!(!p.reported_pending.load(Ordering::Relaxed));
    }

    #[test]
    fn worker_count_follows_the_processors_and_the_switch() {
        assert_eq!(worker_count(None, 1), 2);
        assert_eq!(worker_count(None, 24), 16);
        assert_eq!(worker_count(None, 64), 16);
        assert_eq!(worker_count(Some(0), 24), 1);
        assert_eq!(worker_count(Some(20), 24), 20);
        assert_eq!(worker_count_for(None, 8, true), 6);
        assert_eq!(worker_count_for(None, 16, true), 8);
        assert_eq!(worker_count_for(None, 24, true), 8);
        assert_eq!(worker_count_for(Some(12), 8, true), 12);
    }

    /// A thread that ends while making a pipeline without unwinding (ExitThread: what a
    /// stack overflow in vkd3d-proton does under Wine) leaves it "being made". A second
    /// caller waits instead of making it too or waiting for ever; [`rescue_with`] makes it
    /// and wakes it, and a rescue that ends its thread too has [`reap`] give it up.
    #[test]
    fn a_pipeline_whose_maker_ended_is_made_again_or_given_up() {
        fn ends_its_thread(p: Arc<Pending>) {
            std::thread::spawn(move || {
                let _switches = Switches::new(Some(false), false);
                p.make_with(|| {
                    // SAFETY: ends this test thread, which holds nothing but `p`'s claim.
                    unsafe { windows::Win32::System::Threading::ExitThread(0) }
                })
            });
        }
        let waits_for = |p: &Arc<Pending>| {
            let (tell, told) = std::sync::mpsc::channel();
            let q = p.clone();
            std::thread::spawn(move || {
                let _switches = Switches::new(Some(false), false);
                q.make_with(|| panic!("the second caller must not make it too"));
                let _ = tell.send(q.made.get().is_some());
            });
            told
        };
        for rescue_ends_too in [false, true] {
            let mut p = Pending::new(Vec::new(), None);
            p.key = format!("rescue-test-{rescue_ends_too}");
            let p = Arc::new(p);
            ends_its_thread(p.clone());
            let started = Instant::now();
            while !p.building.load(Ordering::Acquire) && started.elapsed() < Duration::from_secs(10) {
                std::thread::yield_now();
            }
            let told = waits_for(&p);
            assert!(told.recv_timeout(Duration::from_millis(300)).is_err(), "the second caller waits");
            assert!(rescue_with(p.clone(), move |_| {
                if rescue_ends_too {
                    // SAFETY: as above, the rescue thread.
                    unsafe { windows::Win32::System::Threading::ExitThread(0) }
                }
                None
            }));
            if rescue_ends_too {
                let started = Instant::now();
                while !p.failed.load(Ordering::Acquire) && started.elapsed() < Duration::from_secs(10) {
                    reap();
                    std::thread::sleep(Duration::from_millis(20));
                }
                assert!(p.failed.load(Ordering::Acquire), "given up once the rescue ended too");
                assert_eq!(told.recv_timeout(Duration::from_secs(10)), Ok(false));
            } else {
                assert_eq!(told.recv_timeout(Duration::from_secs(10)), Ok(true), "made by the rescue");
                assert!(!p.failed.load(Ordering::Acquire));
            }
        }
    }

    /// A thread that is not one of the pipeline's own hands a pipeline it is the first to
    /// ask for to a thread of its own (`VICTORY_PIPELINE_HANDOFF=1`), which is named, makes
    /// it, and is waited for: the title's thread then only waits.
    #[test]
    fn a_thread_that_is_not_a_pipeline_thread_hands_the_pipeline_off() {
        let p = Arc::new(Pending::new(Vec::new(), None));
        let caller = p.clone();
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("test-title-thread".to_owned())
            .spawn(move || {
                let _switches = Switches::new(Some(true), false);
                let (tell, told) = std::sync::mpsc::channel();
                caller.make_with(move || {
                    let _ = tell.send(std::thread::current().name().map(str::to_owned));
                    None
                });
                let _ = done.send((
                    told.recv_timeout(Duration::from_secs(10)).unwrap(),
                    caller.made.get().is_some(),
                    caller.failed.load(Ordering::Acquire),
                ));
            })
            .unwrap();
        let (made_by, made, failed) = finished.recv_timeout(Duration::from_secs(30)).expect("the caller returned");
        assert_eq!(made_by.as_deref(), Some("victory-pipeline-handoff"), "made on a thread of its own");
        assert!(made, "the caller waited for it");
        assert!(!failed);
    }

    /// Without the switch the calling thread makes it itself, as before.
    #[test]
    fn without_the_switch_the_calling_thread_makes_the_pipeline_itself() {
        let p = Arc::new(Pending::new(Vec::new(), None));
        let caller = p.clone();
        std::thread::Builder::new()
            .name("test-title-thread".to_owned())
            .spawn(move || {
                let _switches = Switches::new(Some(false), false);
                let (tell, told) = std::sync::mpsc::channel();
                caller.make_with(move || {
                    let _ = tell.send(std::thread::current().name().map(str::to_owned));
                    None
                });
                let made_by = told.recv_timeout(Duration::from_secs(10)).unwrap();
                assert_eq!(made_by.as_deref(), Some("test-title-thread"));
                assert!(caller.made.get().is_some());
            })
            .unwrap()
            .join()
            .expect("the caller made it itself");
    }

    /// A thread of the pipeline's own makes the pipeline where it is called, whatever the
    /// switch: handing off again (a worker asking for a pipeline it took, a rescue) would
    /// only start another thread to do what this one does.
    #[test]
    fn a_pipeline_thread_makes_the_pipeline_where_it_is_called() {
        let p = Arc::new(Pending::new(Vec::new(), None));
        let caller = p.clone();
        std::thread::Builder::new()
            .name("test-title-thread".to_owned())
            .spawn(move || {
                let _switches = Switches::new(Some(true), true);
                let (tell, told) = std::sync::mpsc::channel();
                caller.make_with(move || {
                    let _ = tell.send(std::thread::current().name().map(str::to_owned));
                    None
                });
                let made_by = told.recv_timeout(Duration::from_secs(10)).unwrap();
                assert_eq!(made_by.as_deref(), Some("test-title-thread"));
                assert!(caller.made.get().is_some());
            })
            .unwrap()
            .join()
            .expect("the pipeline thread made it itself");
    }

    /// The thread handed off to ends without unwinding (ExitThread: a stack overflow in the
    /// host's compiler): the calling thread returns (not waiting for ever), and [`reap`]
    /// gives the pipeline up, so no frame waits for it and later runs leave it out.
    #[test]
    fn a_handed_off_pipeline_whose_thread_ends_is_given_up() {
        let p = Arc::new(Pending::new(Vec::new(), None));
        let caller = p.clone();
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("test-title-thread".to_owned())
            .spawn(move || {
                let _switches = Switches::new(Some(true), false);
                caller.make_with(|| {
                    // SAFETY: ends the thread making it, which holds nothing but the
                    // pipeline's claim.
                    unsafe { windows::Win32::System::Threading::ExitThread(0) }
                });
                let _ = done.send(());
            })
            .unwrap();
        assert!(
            finished.recv_timeout(Duration::from_secs(30)).is_ok(),
            "the calling thread returned instead of waiting for ever"
        );
        assert!(p.failed.load(Ordering::Acquire), "given up once its making ended its thread");
        assert!(p.made.get().is_none(), "no host pipeline");
    }

    #[test]
    fn a_panicking_pipeline_is_refused_and_the_worker_continues() {
        let bad = Arc::new(Pending::new(Vec::new(), None));
        let good = Arc::new(Pending::new(Vec::new(), None));
        let failed = bad.clone();
        let next = good.clone();
        let worker = std::thread::spawn(move || {
            let _switches = Switches::new(Some(false), false);
            failed.make_with(|| panic!("synthetic pipeline build panic"));
            next.make_with(|| None);
        });

        worker.join().expect("the pipeline worker should survive");
        assert!(matches!(bad.made.get(), Some(None)));
        assert!(matches!(good.made.get(), Some(None)));

        bad.make_with(|| panic!("the refused pipeline should stay complete"));
    }

    /// A first use queues the pipeline and, within the budget, gets the
    /// worker's answer (here: no host pipeline for no shaders).
    #[test]
    fn first_use_is_made_by_a_worker() {
        let p = Arc::new(Pending::new(Vec::new(), None));
        assert!(ready(&p).is_none());
        assert_ne!(p.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
        let started = Instant::now();
        while p.made.get().is_none() && started.elapsed() < Duration::from_secs(10) {
            std::thread::yield_now();
        }
        assert!(matches!(p.made.get(), Some(None)));
    }

    #[test]
    fn pending_pipeline_is_recorded_for_the_next_launch() {
        let mut p = Pending::new(Vec::new(), None);
        p.key = "pending-pipeline-test".to_owned();
        // Simulate a worker that has taken the job but cannot finish it yet.
        p.queue_state.store(MAKING, Ordering::Relaxed);
        let p = Arc::new(p);

        assert!(!super::super::library::wanted_early(&p.key));
        // A compute pipeline is made at once when dispatches wait for theirs
        // (#1312, the default; it has no shaders here, so nothing comes of
        // it); either way it is noted for the next launch.
        assert!(ready(&p).is_none());
        assert!(super::super::library::wanted_early(&p.key));
    }

    #[test]
    fn draws_promote_early_pipelines_without_claiming_them_twice() {
        let earlier = Arc::new(Pending::new(Vec::new(), None));
        let promoted = Arc::new(Pending::new(Vec::new(), None));
        let requested = Arc::new(Pending::new(Vec::new(), None));
        let mut queue = Queue::new();

        assert_eq!(queue.push(&earlier, EARLY), Some(true));
        assert_eq!(queue.push(&promoted, EARLY), Some(true));
        assert_eq!(queue.push(&requested, REQUESTED), Some(true));
        assert_eq!(queue.push(&promoted, REQUESTED), Some(false));
        assert_eq!(queue.push(&promoted, REQUESTED), None);

        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &requested));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &promoted));
        assert_eq!(queue.push(&promoted, REQUESTED), None);
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &earlier));
        assert!(queue.pop(false, 1).is_none());
    }

    #[test]
    fn pipelines_known_to_take_long_leave_workers_for_the_others() {
        let new = || Arc::new(Pending::new(Vec::new(), None));
        let (long, longer, asked, quick) = (new(), new(), new(), new());
        let mut queue = Queue::new();
        for p in [&long, &longer, &asked] {
            assert_eq!(queue.push_as(p, EARLY, true), Some(true));
        }
        assert_eq!(queue.push_as(&quick, EARLY, false), Some(true));
        // The quick one first, then one long one at a time; one a draw asks
        // for waits for nobody.
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &quick));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &long));
        assert!(queue.pop(false, 1).is_none());
        assert_eq!(queue.push_as(&asked, REQUESTED, true), Some(false));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &asked));
        assert!(!asked.was_slow.load(Ordering::Relaxed));
        assert!(queue.pop(false, 1).is_none());
        queue.slow_now -= 1;
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &longer));
        assert!(queue.pop(false, 1).is_none());
    }

    /// A pipeline still being made waits the full budget in the first frame
    /// that waits for it, and `VICTORY_PIPELINE_WAIT_AGAIN_MS` in later ones.
    #[test]
    fn later_frames_wait_the_again_budget() {
        let full = Duration::from_millis(500);
        let again = Some(Duration::from_millis(8));
        assert_eq!(budget_for(0, 7, full, again), full);
        assert_eq!(budget_for(8, 7, full, again), full);
        assert_eq!(budget_for(8, 9, full, again), Duration::from_millis(8));
        assert_eq!(budget_for(8, 9, full, None), full);
    }

    /// Passes over the screen go before all others, and workers of their own
    /// take nothing else.
    #[test]
    fn passes_over_the_screen_go_first() {
        let of = |screen| {
            let mut p = Pending::new(Vec::new(), None);
            p.screen = screen;
            Arc::new(p)
        };
        let (world, screen) = (of(false), of(true));
        let mut queue = Queue::new();
        assert_eq!(queue.push(&world, REQUESTED), Some(true));
        assert_eq!(queue.push(&screen, REQUESTED), Some(true));
        assert!(Arc::ptr_eq(&queue.pop(true, 1).unwrap(), &screen));
        assert!(queue.pop(true, 1).is_none());
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &world));
    }

    /// (Local, from foxhound 37340776 and VIctory-NVIDIA 79952807.) A draw
    /// waits while its pipeline is translated or loaded and is woken when the
    /// driver's compile begins; outside a build, nothing happens.
    #[test]
    fn a_draw_stops_waiting_when_the_compile_begins() {
        let p = Arc::new(Pending::new(Vec::new(), None));
        let (entered, waiting) = std::sync::mpsc::channel();
        let waiter = {
            let p = p.clone();
            std::thread::spawn(move || {
                let at = Instant::now();
                let mut entered = Some(entered);
                wait_capped(&p, at, Duration::from_secs(5), || {
                    if let Some(entered) = entered.take() {
                        entered.send(()).unwrap();
                    }
                    grace_left(&p, Duration::ZERO)
                });
                at.elapsed()
            })
        };
        waiting.recv_timeout(Duration::from_secs(2)).unwrap();
        // The waiter has released the lock at least once (asleep).
        drop(DONE.0.lock().unwrap_or_else(|e| e.into_inner()));
        compile_begins();
        assert!(!p.compiling.load(Ordering::SeqCst), "outside a build: nothing");
        {
            let _building = Building::begin(&p);
            compile_begins();
            compile_begins();
        }
        assert!(BUILDING.with(|b| b.get()).is_null(), "the build's thread forgot it");
        let waited = waiter.join().unwrap();
        assert!(waited < Duration::from_secs(2), "woken by the compile, not by the end of the budget ({waited:?})");
        assert!(p.made.get().is_none(), "the compile is still running");
        let _ = p.made.set(None);
        assert!(matches!(p.made.get(), Some(None)), "made all the same");
    }

    /// (Local, from foxhound 37340776 and VIctory-NVIDIA 14490dab.) A pass
    /// over the screen or a dispatch waits [`compile_grace`] into a compile,
    /// not for the compile; a later wait has no grace of its own.
    #[test]
    fn a_wait_ends_its_grace_into_the_compile() {
        let p = Arc::new(Pending::new(Vec::new(), None));
        if !waits_compiles() {
            assert_eq!(grace_of(&p), Some(compile_grace()), "a dispatch waits the grace");
        }
        let (begun, began) = std::sync::mpsc::channel::<()>();
        let (finish, finished) = std::sync::mpsc::channel::<()>();
        let builder = {
            let p = p.clone();
            std::thread::spawn(move || {
                {
                    let _building = Building::begin(&p);
                    compile_begins();
                    begun.send(()).unwrap();
                    finished.recv().unwrap();
                }
                let _ = p.made.set(None);
            })
        };
        began.recv().unwrap();
        let grace = Duration::from_millis(50);
        let at = Instant::now();
        wait_capped(&p, at, Duration::from_secs(5), || grace_left(&p, grace));
        let waited = at.elapsed();
        assert!(waited < Duration::from_secs(1), "the grace, not the compile ({waited:?})");
        assert!(p.made.get().is_none(), "the compile is still running");
        assert!(compile_over(&p, grace));
        let at = Instant::now();
        wait_capped(&p, at, Duration::from_secs(5), || grace_left(&p, grace));
        assert!(at.elapsed() < Duration::from_millis(200), "a later wait has no grace of its own");
        finish.send(()).unwrap();
        builder.join().unwrap();
        assert!(matches!(p.made.get(), Some(None)), "made all the same");
    }

    /// (Local, from foxhound aa50ac36.) A draw waits for a pipeline being
    /// made, or one a free worker can take, never for one queued behind busy
    /// workers; `wait` therefore returns at once and counts it.
    #[test]
    fn a_draw_does_not_wait_behind_busy_workers() {
        assert!(behind_busy_workers(REQUESTED, 14, 14));
        assert!(behind_busy_workers(EARLY, 14, 14));
        assert!(!behind_busy_workers(MAKING, 14, 14), "being made");
        assert!(!behind_busy_workers(REQUESTED, 13, 14), "a worker is free");
        assert!(!behind_busy_workers(REQUESTED, 0, 0), "no workers: made by the asking thread");

        /// The thread's worker counts for one test, reset when it ends.
        struct Counts;
        impl Counts {
            fn of(busy: usize, workers: usize) -> Counts {
                BUSY_HERE.with(|b| b.set(Some((busy, workers))));
                Counts
            }
        }
        impl Drop for Counts {
            fn drop(&mut self) {
                BUSY_HERE.with(|b| b.set(None));
            }
        }
        let _counts = Counts::of(4, 4);
        let mut p = Pending::new(Vec::new(), None);
        p.graphics = Some(Box::new(GraphicsState::default()));
        p.queue_state.store(REQUESTED, Ordering::Relaxed);
        let p = Arc::new(p);
        if !waits_for_free_only() {
            return;
        }
        let counted = NOT_WAITED.load(Ordering::Relaxed);
        let at = Instant::now();
        wait(&p, 9_000_001);
        assert!(at.elapsed() < Duration::from_millis(200), "no wait behind busy workers ({:?})", at.elapsed());
        assert!(NOT_WAITED.load(Ordering::Relaxed) > counted, "the draw that did not wait is counted");
    }
}
