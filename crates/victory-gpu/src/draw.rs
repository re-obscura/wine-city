//! Draws on the host GPU (decision 0007, step 3). A list keeps the state
//! the title sets for its draws (pipeline, descriptor heaps, root
//! arguments, vertex and index buffers, targets); each draw then brings the
//! host list up to date: the host pipeline and our root signature, the
//! user data the translated shaders read, the host copies of the buffers
//! and descriptors they read, and the states of the textures involved.
//! State the host keeps across draws (viewports, scissors, blend factor,
//! stencil reference, topology, targets) is set on the host list as the
//! title sets it.

use std::sync::atomic::{AtomicU64, Ordering};

/// How many draws in a row share one PSO: the upper bound on what can be
/// merged into one batch. `[draws, runs, longest run, current run]`.
static MERGE: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static LAST_PSO: AtomicU64 = AtomicU64::new(u64::MAX);

/// Notes one draw with PSO `pso`: a change of PSO starts a new run.
fn note_merge(pso: u64) {
    let last = LAST_PSO.swap(pso, Ordering::Relaxed);
    MERGE[0].fetch_add(1, Ordering::Relaxed);
    if last == pso {
        let cur = MERGE[3].fetch_add(1, Ordering::Relaxed) + 1;
        MERGE[2].fetch_max(cur, Ordering::Relaxed);
    } else {
        let cur = MERGE[3].swap(1, Ordering::Relaxed);
        MERGE[2].fetch_max(cur, Ordering::Relaxed);
        MERGE[1].fetch_add(1, Ordering::Relaxed);
    }
}

/// What runs of one PSO the frame's draws made, per frame, and how much a
/// batch would save if a run went as one.
pub(crate) fn merge_line(frames: f64) {
    let draws = MERGE[0].swap(0, Ordering::Relaxed) as f64;
    let runs = MERGE[1].swap(0, Ordering::Relaxed) as f64;
    let longest = MERGE[2].swap(0, Ordering::Relaxed);
    MERGE[3].store(0, Ordering::Relaxed);
    LAST_PSO.store(u64::MAX, Ordering::Relaxed);
    if draws > 0.0 {
        tracing::info!(
            draws = draws / frames,
            runs = runs / frames,
            per_run = if runs > 0.0 { draws / runs } else { 0.0 },
            longest,
            "draw merge: draws per frame, runs of one PSO, draws per run, longest run"
        );
    }
}

/// The stages a draw's time is split into ([`parts_line`]), in the order a
/// draw goes through them. `bind_state` and `tables` were the two walls a
/// first pass found (10.8 and 12.5 of 28.1 microseconds a draw); they are
/// split here into what a fix could touch one by one. A second pass found
/// the two walls again inside them: `bags` and `slots` were 70 % of a draw
/// (10.5 and 13.2 of 33.8 us), so `bags` is three stages now and `slots`
/// four.
const PART_NAMES: [&str; 18] = [
    "lookup",
    "bagcheck",
    "bagwork",
    "bagcensus",
    "heaps",
    "rootsig",
    "pso",
    "extents",
    "slotkey",
    "slotfind",
    "slotcopy",
    "slotread",
    "rootargs",
    "tableset",
    "vertices",
    "states",
    "record",
    "drew",
];
const PART_STAGES: usize = PART_NAMES.len();
const _: () = assert!(PART_STAGES == 18);
/// The pipeline lookup of `State::prepare_for`, and the one
/// `State::completes_rects` makes in `State::draw`.
const PART_LOOKUP: usize = 0;
/// `State::bind` into `early_textures`: the budgets of the texture pass
/// (`early_budgets`), whether the draw is a bake one (`is_bake_draw`: the
/// stages of its pipeline against the title's bake programs, which a
/// pipeline now keeps, and the structural test on its targets), and whether
/// it is the frame's first draw (`crate::frame::current` and the frame
/// line's swap). What the pass then uploads is `bagwork`.
const PART_BAGCHECK: usize = 1;
/// Every upload of the texture pass the check above let in
/// (`State::heap_textures`: the slots due by index, their textures made and
/// copied), the synchronous list of a bake, and the title's own view heap
/// lent to a dispatch that binds none, with `TESTED_DEPTH` (set with the
/// rest of the bind's bags because the heaps block sits between them in the
/// code, and nothing in it depends on which came first).
const PART_BAGWORK: usize = 2;
/// `State::walls_census`, when the walls trace is on.
const PART_BAGCENSUS: usize = 3;
/// `SetDescriptorHeaps` and the `list.keep`s of the view and sampler heaps,
/// when the bound heaps changed.
const PART_HEAPS: usize = 4;
/// `SetGraphics/ComputeRootSignature`, when it changed.
const PART_ROOTSIG: usize = 5;
/// `SetPipelineState` and `HostList::bind_pipeline`, when it changed.
const PART_PSO: usize = 6;
/// `State::table_extents` (only for pipelines of more than one stage).
const PART_EXTENTS: usize = 7;
/// The key of a fresh table: the record hash of its title slots, read one by
/// one (`State::tables_with_extents`).
const PART_SLOTKEY: usize = 8;
/// Which free dynamic slots a table's copy goes into: `HostHeap::dynamic`
/// (a linear search of the run in the heap's bitmap, under its lock) and
/// `settle_for_fence` when there is none left, with the lookups that lead
/// there (the group's root view, its heap, the slots it names).
const PART_SLOTFIND: usize = 9;
/// The slots themselves: `CopyDescriptors` (`make_at`), `make_listed` (a
/// slot this list made before, copied again), `make_null`, and the one-slot
/// tables of the title's own entries (`table_entry`).
const PART_SLOTCOPY: usize = 10;
/// What the descriptors' views need of the host: `readable` and the states
/// it moves the textures to, and the title slots the draw has read now
/// (`slot_tabled`, `mirror_after`, `texture_slot_tabled`).
const PART_SLOTREAD: usize = 11;
/// Everything a stage's tables cost besides: `STORES`/`picked`, title memory
/// by address (`memory_ready`, `SLOT_MEMORY`), the user data
/// (`Set*Root32BitConstants`, with the table offsets and the words the host
/// computes), the root CBVs and SRVs (`Set*RootConstantBufferView`,
/// `Set*RootShaderResourceView`, `SLOT_STRIDES`, `SLOT_TABLE_STRIDES`,
/// `SLOT_VIEW_ADDRESSES`, `heap_buffers`, `root_srv_table`), and the root
/// UAVs (`root_uav`).
const PART_ROOTARGS: usize = 12;
/// The `SetGraphics/ComputeRootDescriptorTable` of a root SRV or UAV bound as
/// a one-view table (`root_srv_table`, `root_uav`). The title's own tables
/// have none: their shaders index the view heap directly, so a table is bound
/// as a root constant (its dynamic offset) and belongs to `rootargs`.
const PART_TABLESET: usize = 13;
/// The 32 vertex buffer slots and the index buffer (`shadow::find_any`,
/// `shadow::refresh`), and `HostList::twins_written` after the tables.
const PART_VERTICES: usize = 14;
/// The host states of the bound targets and depth (`list::ensure_state`,
/// `HostList::twin_use`).
const PART_STATES: usize = 15;
/// The `DrawInstanced`/`DrawIndexedInstanced` itself, and for the title's
/// rectangle topology the rectangles expanded just before it.
const PART_RECORD: usize = 16;
/// What follows the record: `note_merge` and `State::drew`.
const PART_DREW: usize = 17;

/// Whether a draw's time is broken down by stage at all
/// (`VICTORY_DRAW_PARTS=1`; off by default, and then, after this one cached
/// look, no clock is read and no counter is touched for the rest of the run).
fn draw_parts() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_DRAW_PARTS").is_some_and(|v| v == "1"))
}

thread_local! {
    /// The clock of the draw this thread is recording (none: no timed draw is
    /// open, which is every draw with [`draw_parts`] off), and the
    /// nanoseconds its stages have taken so far.
    static PART_CLOCK: std::cell::Cell<Option<std::time::Instant>> =
        const { std::cell::Cell::new(None) };
    static PART_NS: [std::cell::Cell<u64>; PART_STAGES] =
        const { [const { std::cell::Cell::new(0) }; PART_STAGES] };
}

/// Nanoseconds the draws since the last frame line spent in each of
/// [`PART_NAMES`], and how many of them were issued.
static PART_NANOS: [AtomicU64; PART_STAGES] = [const { AtomicU64::new(0) }; PART_STAGES];
static PART_DRAWS: AtomicU64 = AtomicU64::new(0);

/// The window's table caches ([`tables_line`]): entries of tables not made
/// afresh that [`table_same`] left as they were and entries it went through,
/// tables made afresh that [`shared_tables`] found and that were made, with
/// the slots of each, tables a draw was refused for want of slots, and runs
/// of shared tables given back from their park.
static TABLE_ENTRIES: AtomicU64 = AtomicU64::new(0);
static TABLES_SAME: AtomicU64 = AtomicU64::new(0);
static TABLES_SHARED: AtomicU64 = AtomicU64::new(0);
static TABLES_SLOTS_SHARED: AtomicU64 = AtomicU64::new(0);
static TABLES_MADE: AtomicU64 = AtomicU64::new(0);
/// Fresh tables whose copy held a constant buffer view, which keeps them out
/// of the frame's shared pool (`!constants`), and the tables looked for in
/// that pool and not found.
static TABLES_CONST_BLOCKED: AtomicU64 = AtomicU64::new(0);
static TABLES_SHARE_MISSED: AtomicU64 = AtomicU64::new(0);
/// Table slots not copied because the constant buffer in them is read as a
/// root SRV (`VICTORY_TABLE_CBV_SRV=1`).
static PROMOTED_SLOTS: AtomicU64 = AtomicU64::new(0);
/// Constants a stage's tables named: how many in all, and the most one
/// stage's tables named (`VICTORY_DRAW_PARTS=1`, for the ABI question: a
/// table's constant buffers bound as root descriptors need two dwords each
/// of the root signature's sixty-four).
static CONST_PER_STAGE_MOST: AtomicU64 = AtomicU64::new(0);
static CONST_PER_STAGE_ALL: AtomicU64 = AtomicU64::new(0);
static CONST_STAGES: AtomicU64 = AtomicU64::new(0);
static TABLES_SLOTS_MADE: AtomicU64 = AtomicU64::new(0);
static TABLES_REFUSED: AtomicU64 = AtomicU64::new(0);
static TABLES_UNPARKED: AtomicU64 = AtomicU64::new(0);
static TABLES_SLOTS_UNPARKED: AtomicU64 = AtomicU64::new(0);

/// The window's vertex binding caches ([`vertices_line`]): views of buffers
/// [`vert_same`] found again, refreshes it did not ask for, and vertex and
/// index bindings [`vert_set`] did not set again.
static VERT_FOUND: AtomicU64 = AtomicU64::new(0);
static VERT_REFRESH_SAME: AtomicU64 = AtomicU64::new(0);
static VERT_SET_SAME: AtomicU64 = AtomicU64::new(0);
static VERT_INDEX_SET_SAME: AtomicU64 = AtomicU64::new(0);
static VERT_INDEX_REFRESH_SAME: AtomicU64 = AtomicU64::new(0);

/// Opens the clock of a draw. With [`draw_parts`] off nothing is timed and no
/// mark below reads a clock.
fn part_begin() {
    if draw_parts() {
        PART_CLOCK.set(Some(std::time::Instant::now()));
        PART_NS.with(|ns| ns.iter().for_each(|part| part.set(0)));
    }
}

/// Closes the stage `stage` the open draw is in: the time since the mark
/// before it goes to that stage, and the clock runs on from here.
fn part_mark(stage: usize) {
    // `None`: no timed draw is open on this thread (a dispatch, an indirect
    // execution, or [`draw_parts`] off): not a clock is read.
    let Some(from) = PART_CLOCK.get() else {
        return;
    };
    let now = std::time::Instant::now();
    PART_NS.with(|ns| ns[stage].set(ns[stage].get() + (now - from).as_nanos() as u64));
    PART_CLOCK.set(Some(now));
}

/// Closes the draw's clock. `ran` false: the draw was not issued on the host
/// and its time is dropped, so the line averages over the draws the frame
/// line counts.
fn part_end(ran: bool) {
    if PART_CLOCK.take().is_none() {
        return;
    }
    PART_NS.with(|ns| {
        for (i, part) in ns.iter().enumerate() {
            if !ran {
                part.set(0);
                continue;
            }
            let nanos = part.replace(0);
            if nanos > 0 {
                PART_NANOS[i].fetch_add(nanos, Ordering::Relaxed);
            }
        }
    });
    if ran {
        PART_DRAWS.fetch_add(1, Ordering::Relaxed);
    }
}

/// The draws the wide structural test called bakes but the shader lists did
/// not ([`parts_line`], `VICTORY_DRAW_PARTS=1`): logged, a few of them,
/// with what they are, for the run that tells whether the test is too wide.
static BAKE_STRUCTURAL: AtomicU64 = AtomicU64::new(0);

/// Logs a draw that only the structural half of the bake test called a bake
/// (none of its stages is one of the title's programs), the first few of the
/// process: its shaders, the targets it has and whether its shaders name
/// textures in tables at all. Tells a real bake permutation still missing
/// from the lists from a pass of the world that the wide test caught by its
/// four targets and no depth.
fn bake_note(p: &HostPipeline, targets: &[usize], depth: usize) {
    const SHOWN: u64 = 8;
    if BAKE_STRUCTURAL.fetch_add(1, Ordering::Relaxed) >= SHOWN {
        return;
    }
    let first = targets.first().and_then(|&t| crate::resource::texture_kind(t as This));
    let shaders: Vec<&str> = p.stages.iter().map(|s| s.shader.hash.as_str()).collect();
    let tabless = p.stages.iter().all(|s| s.translated().tables.groups.is_empty());
    tracing::info!(
        targets = targets.len(),
        depth,
        ?first,
        tabless,
        ?shaders,
        "a draw the bake test's targets alone called a bake (VICTORY_DRAW_PARTS=1): none of its stages is one of the title's bake programs"
    );
}

/// With the frame line: what the window's two table caches kept
/// (`VICTORY_TABLE_SAME=1`, `VICTORY_SHARED_TABLES=1`: the entries of
/// tables not made afresh left as they were, and the tables made afresh
/// another list had made, of those made), the slots each saved, the tables
/// a draw was refused for want of slots, and the parked runs given back.
/// One line a window, and none while both switches are off.
fn tables_line() {
    let (same, shared) = (table_same(), shared_tables());
    if !same && !shared {
        return;
    }
    let read = |c: &AtomicU64| c.swap(0, Ordering::Relaxed);
    // The ABI question: a stage's table constant buffers bound as root
    // descriptors would take two dwords each of the root signature's 64.
    let most = read(&CONST_PER_STAGE_MOST);
    let all = read(&CONST_PER_STAGE_ALL);
    let stages = read(&CONST_STAGES);
    if stages > 0 {
        tracing::info!(
            "a stage's tables name {:.2} constant buffers on average, {most} at most ({stages} stages): \
             bound as root descriptors they would take {} dwords of the root signature's 64",
            all as f64 / stages as f64,
            most * 2
        );
    }
    let [entries, kept, found, found_slots, made, made_slots, refused, unparked, unparked_slots] = [
        &TABLE_ENTRIES, &TABLES_SAME, &TABLES_SHARED, &TABLES_SLOTS_SHARED, &TABLES_MADE,
        &TABLES_SLOTS_MADE, &TABLES_REFUSED, &TABLES_UNPARKED, &TABLES_SLOTS_UNPARKED,
    ]
    .map(read);
    let (promoted_shaders, promoted_entries) = crate::shader_cache::promoted_counts();
    let kept_by_budget = victory_shader::emit::promotion_loads()[4];
    if promoted_shaders > 0 || victory_shader::emit::table_cbv_srv() {
        tracing::info!(
            "table constant buffers as root SRVs (VICTORY_TABLE_CBV_SRV={}): {promoted_shaders} \
             shaders promoted, {promoted_entries} entries in all; {kept_by_budget} reads left in \
             their table by the root signature's 64-dword budget",
            u8::from(victory_shader::emit::table_cbv_srv())
        );
    }
    let skips = crate::pipeline::host::skip_counts();
    let (const_blocked, share_missed, promoted) = (
        read(&TABLES_CONST_BLOCKED),
        read(&TABLES_SHARE_MISSED),
        read(&PROMOTED_SLOTS),
    );
    tracing::info!(
        "descriptor tables (TABLE_SAME={}, SHARED_TABLES={}, PARK_TABLES={}): \
         not-fresh entries left as they were {kept} of {entries} ({:.0}%: {kept} slots not copied or \
         read); fresh tables {found} found ready and {made} made ({:.0}% found), their slots \
         {found_slots} reused of {made_slots} made; {refused} tables refused; {unparked} parked runs \
         ({unparked_slots} slots) given back; {const_blocked} fresh tables kept out of the pool by a \
         constant view, {share_missed} looked for and not found; {promoted} slots not copied, read as \
         root SRVs; {skip_lines} pipelines hold {skip_entries} skippable constant entries (kept: \
         {kept_descriptor} read as a descriptor by a stage, {kept_off_grid} off the descriptor grid); \
         {roots} bound as root SRVs; {inplace} tables with a constant buffer read where the title has them, \
         {skipped_tables} made afresh with a constant buffer's slot left null",
        u8::from(same),
        u8::from(shared),
        u8::from(shared && park_tables()),
        if entries == 0 { 0.0 } else { 100.0 * kept as f64 / entries as f64 },
        if found + made == 0 { 0.0 } else { 100.0 * found as f64 / (found + made) as f64 },
        skip_lines = skips.pipelines,
        skip_entries = skips.entries,
        kept_descriptor = skips.kept_descriptor,
        kept_off_grid = skips.kept_off_grid,
        roots = read(&PROMOTED_ROOTS),
        inplace = read(&TABLES_INPLACE_CBV),
        skipped_tables = read(&TABLES_FRESH_SKIPPED),
    );
    {
        let [fresh, place, known] = [&SLOTS_FRESH, &SLOTS_INPLACE, &SLOTS_KNOWN]
            .map(|counts| -> [u64; SLOT_KINDS] { std::array::from_fn(|i| counts[i].swap(0, Ordering::Relaxed)) });
        let said = |counts: &[u64; SLOT_KINDS]| {
            SLOT_NAMES.iter().enumerate().filter(|&(i, _)| counts[i] > 0).map(|(i, name)| format!("{name} {}", counts[i])).collect::<Vec<_>>().join(", ")
        };
        tracing::info!(
            "table slots by what they hold: made afresh [{}]; read where the title has them [{}]; read again from a copy the list made before [{}]",
            said(&fresh), said(&place), said(&known)
        );
    }
    if table_why() {
        let [plain_in, plain_out, cbv_in, cbv_out] = std::array::from_fn(|i| FRESH_WHY[i].swap(0, Ordering::Relaxed));
        let mut places = TABLE_PLACES.lock().unwrap_or_else(|e| e.into_inner());
        let count = places.len() as u64;
        places.clear();
        drop(places);
        let (same, new) = (
            TABLE_CONTENT_SAME.swap(0, Ordering::Relaxed),
            TABLE_CONTENT_NEW.swap(0, Ordering::Relaxed),
        );
        let kinds = {
            let mut content = TABLE_CONTENT.lock().unwrap_or_else(|e| e.into_inner());
            let kinds = content.len() as u64;
            content.clear();
            kinds
        };
        let [within, nearer, farther, nowhere] = std::array::from_fn(|i| FRESH_BEYOND[i].swap(0, Ordering::Relaxed));
        tracing::info!(
            "tables made afresh, and why (VICTORY_TABLE_WHY=1): {plain_in} within the host heap and {plain_out} beyond it \
             with no constant buffer; {cbv_in} within it and {cbv_out} beyond it holding one; {count} distinct table \
             addresses; of the tables holding a constant buffer {same} are like one made before in the window without them \
             ({new} are not, {kinds} kinds); of all of them {within} lie within 868,728, {nearer} between that and \
             1,000,000, {farther} at or past 1,000,000, {nowhere} in no heap of the host"
        );
    }
}

/// With the frame line: what the vertex binding caches kept
/// (`VICTORY_VERT_SAME=1`, `VICTORY_VERT_SET=1`) — the views of buffers a
/// list found again, the refreshes it did not ask for, and the vertex and
/// index bindings it did not set again. One line a window, and none while
/// both switches are off.
fn vertices_line() {
    let (same, set) = (vert_same(), vert_set());
    if !same && !set {
        return;
    }
    let read = |c: &AtomicU64| c.swap(0, Ordering::Relaxed);
    let [found, refreshed, bound, index_bound, index_refreshed] = [
        &VERT_FOUND,
        &VERT_REFRESH_SAME,
        &VERT_SET_SAME,
        &VERT_INDEX_SET_SAME,
        &VERT_INDEX_REFRESH_SAME,
    ]
    .map(read);
    tracing::info!(
        "vertex buffers (VERT_SAME={}, VERT_SET={}): {found} views found again, {refreshed} refreshes \
         not asked for; {bound} vertex bindings and {index_bound} index bindings not set again \
         ({index_refreshed} index refreshes not asked for)",
        u8::from(same),
        u8::from(set),
    );
}

/// With the frame line: how the draws of the window spent their time, stage
/// by stage (`VICTORY_DRAW_PARTS=1`). The stages are clocked by one
/// `Instant::now()` at each boundary: a draw of a pipeline of one stage makes
/// some 17 of them (`State::draw` looks its pipeline up a second time for
/// rectangles, which makes 18; a pipeline of two stages counts two more, and
/// a root SRV or UAV bound as a one-view table two more again). The table
/// stages add one clock a slot of a table the list makes afresh (`slotcopy`
/// and `slotread`, per slot), so a draw of a big table reads some 200 more:
/// 4-5 us of its own 33, to be taken off the stages they explain. They cover
/// the draw from the first line of `State::draw`/`State::draw_indexed` to the
/// mark after `State::drew`, and leave out the counters added after it. The
/// draws the two functions dropped are not counted, as neither are they in
/// the draw merge line.
pub(crate) fn parts_line() {
    tables_line();
    vertices_line();
    if !draw_parts() {
        return;
    }
    let draws = PART_DRAWS.swap(0, Ordering::Relaxed);
    let nanos: [u64; PART_STAGES] = std::array::from_fn(|i| PART_NANOS[i].swap(0, Ordering::Relaxed));
    if draws == 0 {
        return;
    }
    let each = |i: usize| nanos[i] as f64 / draws as f64 / 1e3;
    let sum: f64 = (0..PART_STAGES).map(each).sum();
    let parts: Vec<String> = PART_NAMES
        .iter()
        .enumerate()
        .map(|(i, name)| format!("{:.1} {name}", each(i)))
        .collect();
    // The two stages this split began with, for the run before it.
    let bind_state: f64 = (PART_BAGCHECK..=PART_EXTENTS).map(each).sum();
    let tables: f64 = (PART_SLOTKEY..=PART_TABLESET).map(each).sum();
    // Whether the bags are many cheap tests or a few expensive uploads: the
    // draws the bake predicate called bakes, of them those that ran the
    // pass of a bake, the passes of a frame's first draw, and the time
    // `bagwork` took in all.
    let [bakes, passes, firsts] =
        BAKE_COUNTS.each_ref().map(|count| count.swap(0, Ordering::Relaxed));
    let bagwork_ms = nanos[PART_BAGWORK] as f64 / 1e6;
    // The descriptor copies of the window's tables (one a table with
    // `VICTORY_TABLE_BATCH=1`, one a slot without it) and the slabs the
    // recording threads took (`VICTORY_DYNAMIC_SLAB=1`).
    let (copy_calls, copy_slots) = crate::descriptor::host::copy_calls();
    let (slabs, slab_slots) = (
        TABLE_SLABS.swap(0, Ordering::Relaxed),
        TABLE_SLAB_SLOTS.swap(0, Ordering::Relaxed),
    );
    tracing::info!(
        "a draw's parts (VICTORY_DRAW_PARTS=1): {draws} draws, {sum:.1} us each: {} \
         (bind_state {bind_state:.1}, tables {tables:.1} of the first split); \
         descriptor copies {copy_slots} slots in {copy_calls} calls, dynamic slabs {slabs} \
         of {slab_slots} slots; \
         bagwork {bagwork_ms:.1} ms in the window; {bakes} draws called bake, \
         {passes} of them ran a pass, {firsts} passes of a first draw",
        parts.join(", ")
    );
}

/// Direct dispatches of CS_DefragHeap_ComputeRelocations, the groups they named,
/// and indirect dispatches whose group count is not known here.
static DEFRAG_DISPATCHES: AtomicU64 = AtomicU64::new(0);
static DEFRAG_GROUPS: AtomicU64 = AtomicU64::new(0);
static DEFRAG_INDIRECT: AtomicU64 = AtomicU64::new(0);

const DEFRAG_HASH: &str = "02384a60fda6f2d0";

pub(crate) fn defrag_counts() -> (u64, u64, u64) {
    (
        DEFRAG_DISPATCHES.load(Ordering::Relaxed),
        DEFRAG_GROUPS.load(Ordering::Relaxed),
        DEFRAG_INDIRECT.load(Ordering::Relaxed),
    )
}

fn note_defrag(p: &HostPipeline, groups: Option<u64>) {
    let Some(stage) = p.stages.first() else {
        return;
    };
    if stage.shader.hash != DEFRAG_HASH {
        return;
    }
    if let Some(groups) = groups {
        DEFRAG_DISPATCHES.fetch_add(1, Ordering::Relaxed);
        DEFRAG_GROUPS.fetch_add(groups, Ordering::Relaxed);
    } else {
        DEFRAG_INDIRECT.fetch_add(1, Ordering::Relaxed);
    }
}

use victory_shader::resource::RootIndexedView;
use victory_shader::{ResourceType, RootType, UsedResource};

use crate::descriptor::View;
use crate::descriptor::host::TextureRecheck;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::Interface;

use crate::host::HostList;
use crate::object::This;
use crate::pipeline::host::HostPipeline;

/// Shader interface metadata shared by every pipeline variant and draw.
pub(crate) struct TablePlan {
    groups: Vec<TableGroup>,
    // Direct entries can interleave slots. Preserve their declaration order
    // when recording resource reads, writes, and transitions.
    direct: Vec<(usize, usize)>,
}

struct TableGroup {
    slot: u8,
    has_cbv: bool,
    has_uav: bool,
    max_dword: u32,
    entries: Vec<UsedResource>,
    indexed: Vec<RootIndexedView>,
    // Descriptor number -> first declaration, matching the bind-time search.
    by_descriptor: Vec<(u32, usize)>,
}

impl TablePlan {
    /// The constant buffers its tables name: (root parameter, descriptor
    /// offset in the table, in dwords).
    pub(crate) fn cbv_offsets(&self) -> impl Iterator<Item = (u8, u32)> + '_ {
        self.groups.iter().flat_map(|g| {
            g.entries
                .iter()
                .filter(|u| matches!(u.kind, ResourceType::Cbv))
                .map(move |u| (g.slot, u.table_offset_dwords))
        })
    }
}

impl TablePlan {
    pub(crate) fn new(used: &[UsedResource], indexed: &[RootIndexedView]) -> Self {
        let mut slots: Vec<_> = used
            .iter()
            .filter(|u| u.root == RootType::Table)
            .map(|u| u.slot)
            .collect();
        slots.sort_unstable();
        slots.dedup();
        let mut groups: Vec<_> = slots
            .iter()
            .map(|&slot| TableGroup {
                slot,
                has_cbv: false,
                has_uav: false,
                max_dword: 0,
                entries: Vec::new(),
                by_descriptor: Vec::new(),
                indexed: indexed.iter().filter(|v| v.table_slot == slot).copied().collect(),
            })
            .collect();
        let mut direct = Vec::new();
        for &u in used.iter().filter(|u| u.root == RootType::Table) {
            let i = slots
                .binary_search(&u.slot)
                .expect("table slot collected from these declarations");
            let group = &mut groups[i];
            group.has_cbv |= u.kind == ResourceType::Cbv;
            group.has_uav |= u.kind == ResourceType::Uav;
            group.max_dword = group.max_dword.max(u.table_offset_dwords);
            direct.push((i, group.entries.len()));
            group
                .by_descriptor
                .push((u.table_offset_dwords / 8, group.entries.len()));
            group.entries.push(u);
        }
        for group in &mut groups {
            group.by_descriptor.sort_unstable();
            group.by_descriptor.dedup_by_key(|item| item.0);
        }
        Self { groups, direct }
    }
}

/// The constant buffers of a table a pipeline reads as descriptors, a bit a
/// descriptor (`u64::MAX` if one lies past bit 63): the entries it does not
/// skip ([`skipped_constant`]) and a descriptor a stage picks by an index
/// ([`TableGroup::indexed`]) that holds one.
fn needs_mask(group: &TableGroup, selected: &[u32], table: u64, skip_constants: &[(u8, u32)]) -> u64 {
    let mut needs = 0u64;
    for u in group.entries.iter().filter(|u| u.kind == ResourceType::Cbv) {
        if !skipped_constant(group.slot, u, skip_constants) {
            let k = u.table_offset_dwords / 8;
            if k >= 64 {
                return u64::MAX;
            }
            needs |= 1 << k;
        }
    }
    for &k in selected {
        if k >= 64 {
            return u64::MAX;
        }
        if group.entry(k).is_none()
            && matches!(crate::descriptor::view(table + u64::from(k) * 32), Some(View::Constant(..)))
        {
            needs |= 1 << k;
        }
    }
    needs
}

/// Whether the table entry `u` (of root parameter `slot`) is a constant
/// buffer no stage of the pipeline reads as a descriptor: it is skipped in
/// the table's copy, and the title's slot is not made for the draw.
fn skipped_constant(slot: u8, u: &UsedResource, skip_constants: &[(u8, u32)]) -> bool {
    u.kind == ResourceType::Cbv && skip_constants.iter().any(|&(s, off)| s == slot && off == u.table_offset_dwords)
}

impl TableGroup {
    /// Whether a draw's copy of the table is made in dynamic slots. A
    /// constant buffer of it is a reason only while a stage of the pipeline
    /// reads one as a descriptor: a buffer every stage reads as a root SRV
    /// (`VICTORY_TABLE_CBV_SRV=1`, [`Self::constants_skipped`]) is bound
    /// from the title's own slot, and the table is used where the title has
    /// it, as one without constant buffers is.
    fn snapshot_required(&self, state: &State, compute: bool, skip_constants: &[(u8, u32)]) -> bool {
        (self.has_cbv && !self.constants_skipped(skip_constants))
            || match state.roots_ref(compute).get(usize::from(self.slot)) {
                Some(&Root::Table(table)) => state.heap_of(table).is_some_and(|heap| {
                    heap.host().is_some_and(|host| self.needs_snapshot(heap, host.count(), table))
                }),
                _ => false,
            }
    }

    /// Whether every constant buffer the table names is skipped for this
    /// pipeline: read as a root SRV, and by no stage as a descriptor.
    fn constants_skipped(&self, skip_constants: &[(u8, u32)]) -> bool {
        self.entries
            .iter()
            .filter(|u| u.kind == ResourceType::Cbv)
            .all(|u| skipped_constant(self.slot, u, skip_constants))
    }

    fn indexed_descriptor(&self, state: &State, compute: bool, index: &RootIndexedView) -> u32 {
        let constant = state.user_value(compute, index.constant_slot, RootType::Constants, index.constant_dword);
        // Match the shader's wrapping i32 byte offset and shift by five.
        index.byte_offset.wrapping_add(constant << index.shift) / 32
    }

    fn snapshot_count(&self, state: &State, compute: bool) -> u32 {
        self.indexed.iter().map(|index| self.indexed_descriptor(state, compute, index))
            .fold(self.max_dword / 8, u32::max) + 1
    }

    fn entry(&self, descriptor: u32) -> Option<&UsedResource> {
        let i = self
            .by_descriptor
            .binary_search_by_key(&descriptor, |item| item.0)
            .ok()?;
        Some(&self.entries[self.by_descriptor[i].1])
    }

    fn needs_snapshot(&self, heap: &crate::descriptor::Heap, host_count: u32, table: u64) -> bool {
        let index_at = |dword: u32| {
            table
                .checked_add(u64::from(dword) * 4)
                .and_then(|end| heap.index(end))
        };
        match index_at(self.max_dword) {
            Some(i) => i >= host_count,
            None => self
                .entries
                .iter()
                .any(|u| index_at(u.table_offset_dwords).is_some_and(|i| i >= host_count)),
        }
    }
}

/// A root argument as the title set it.
#[derive(Debug, Clone, Default)]
enum Root {
    #[default]
    None,
    /// A descriptor table's first descriptor (an address in a heap).
    Table(u64),
    Constants(Vec<u32>),
    /// A root view's GPU address.
    View(u64),
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct VertexView {
    address: u64,
    size: u32,
    stride: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct IndexView {
    address: u64,
    size: u32,
    format: u32,
}

/// Host states of a depth target, and of a texture shaders read.
const DEPTH_WRITE: u32 = 0x10;
const DEPTH_READ: u32 = 0x20;
const SHADER_RESOURCE: u32 = 0x40 | 0x80;

thread_local! {
    /// While a draw is prepared (`State::bind`, then its targets' states):
    /// the depth target the draw only tests (0: none, or one it writes),
    /// and whether a view its shaders read is of that same texture.
    static TESTED_DEPTH: std::cell::Cell<(usize, bool)> =
        const { std::cell::Cell::new((0, false)) };
    /// While a stage's tables are walked (`State::tables`): whether that
    /// stage's shader can store to buffers (`Translated::stores`).
    static STORES: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
    /// While `State::early_textures` runs the texture pass: the
    /// milliseconds and the bytes that run may take, in place of the
    /// pass's own per frame.
    static PASS_BUDGET: std::cell::Cell<Option<(u64, u64, bool)>> = const { std::cell::Cell::new(None) };
    /// Entries of tables not made afresh that the list of this epoch
    /// ([`HostList::epoch`]) brought up to date, and whether that read the
    /// tested depth target ([`table_same`]).
    static SAME_ENTRIES: std::cell::RefCell<(u64, Vec<(SameEntry, bool)>)> =
        const { std::cell::RefCell::new((0, Vec::new())) };
}

/// A table entry as [`SAME_ENTRIES`] knows it: its handle, the heap, read as
/// what, the record, the depth target the draw only tests.
type SameEntry = (u64, usize, ResourceType, [u64; 4], usize);

/// The most entries one epoch's list of [`SAME_ENTRIES`] keeps: past them,
/// the entry is brought up to date as before (the list asks for fewer than
/// that by far: some 20 a draw).
const SAME_ENTRIES_MAX: usize = 256;

/// Whether a list finds a draw's vertex and index buffer copies once and
/// keeps what it found while nothing that makes them stale has happened
/// (`VICTORY_VERT_SAME=1`; off by default, and then every draw of a slot
/// finds its copy, asks for its refresh and makes its view, as before).
///
/// The copy's refresh is a deferred step of the list, taken once a range
/// and epoch (`HostList::defer_refresh`), and it copies title memory when
/// the list is submitted: a second ask of the same range in the same list
/// and epoch would find its step queued already and change nothing. The
/// list's epoch ([`HostList::epoch`]) changes whenever the list records a
/// title memory write, which is what clears that step
/// (`Deferred::title_written`). So an entry refreshed at this epoch is
/// still refreshed here, unless the buffer's registry changed under the
/// address ([`crate::shadow::registry_generation`]).
fn vert_same() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_VERT_SAME").is_some_and(|v| v == "1"))
}

/// Whether a draw sets its vertex and index buffers on the host list only
/// when they differ from the ones it has (`VICTORY_VERT_SET=1`; off by
/// default, and then every draw sets them, as before).
fn vert_set() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_VERT_SET").is_some_and(|v| v == "1"))
}

/// The most views one list keeps ([`State::vertices`], [`State::indexes`]):
/// past them the oldest goes, and the draw that binds it finds its copy
/// again. A draw meets some 2-4 streams, and consecutive draws of a list
/// ask for the same ones (`VICTORY_VERT_SAME`).
const VERT_ENTRIES: usize = 16;

/// A vertex buffer view a list made for a title buffer range, with what
/// makes it still right: the range, the copy it names, the view itself, and
/// the list epoch the copy was last refreshed at ([`vert_same`]).
struct VertEntry {
    address: u64,
    size: u32,
    stride: u32,
    shadow: std::sync::Arc<crate::shadow::Shadow>,
    location: u64,
    bytes: u32,
    refreshed: u64,
}

/// As [`VertEntry`], for the index buffer.
struct IndexEntry {
    address: u64,
    size: u32,
    format: u32,
    shadow: std::sync::Arc<crate::shadow::Shadow>,
    location: u64,
    bytes: u32,
    refreshed: u64,
}

/// The milliseconds of every frame the pass that uploads textures picked
/// by index takes before a shader that picks by index has asked for it
/// (`VICTORY_EARLY_TEXTURES_MS`, 12; 0: never, as before), and the
/// milliseconds it may take just before a draw of the title's decoration
/// bake (`VICTORY_BAKE_TEXTURES_MS`, 1500; 0: nothing special).
///
/// The pass ran only from the first world frame on, where it met some
/// 24,000 slots at once and needed 60-80 frames for them. The title bakes
/// its characters' skin and decorations into textures of its own while it
/// loads, 159-1,165 frames before that (runs 156-174), with a pixel shader
/// that picks its sources by index: whatever was not on the card then was
/// baked as nothing, once, for the run. On the console a texture is there
/// when its bytes are.
fn early_budgets() -> (u64, u64) {
    static MS: std::sync::OnceLock<(u64, u64)> = std::sync::OnceLock::new();
    *MS.get_or_init(|| {
        let ms = |name: &str, default: u64| {
            std::env::var(name).ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(default)
        };
        (ms("VICTORY_EARLY_TEXTURES_MS", 12), ms("VICTORY_BAKE_TEXTURES_MS", 1500))
    })
}

/// Whether a draw of the title's bake finds the textures it picks by index
/// as title memory has them at that moment (`VICTORY_BAKE_EXACT=0`: as the
/// pass leaves them, as before). The pass looks at a slot whose memory was
/// written or mapped a frame or two later, by when the rest of it has
/// landed, and at one uploaded whole a few frames later again, for a title
/// that fills memory unnoticed: a bake in between took the bytes from before
/// (another texture's), and what it bakes stays: coloured specks all over
/// the waitress's face for the whole diner scene (run n01), none in other
/// runs. So the pass ahead of a bake takes those slots too, and its uploads
/// wait for title memory that is being remapped (`crate::texture` `BAKING`).
fn bake_exact() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_BAKE_EXACT").is_none_or(|v| v != "0"))
}

/// Whether a texture found changed with nothing to tell of it is looked at
/// again in the next frame (`VICTORY_RECHECK_SOON=0`: after four, as
/// before).
fn recheck_soon() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_RECHECK_SOON").is_none_or(|v| v != "0"))
}

/// Frames ahead the pass before a bake takes slots from that are due only
/// then ([`bake_exact`]): those of notices (1 and 2), and the first looks
/// again ([`RECHECK_FRAMES`]), these at the frame's first bake alone (a
/// look reads 48 KiB, and a frame bakes up to sixteen times).
const BAKE_AHEAD: [u64; 2] = [12, 2];

/// What [`crate::descriptor::host::HostHeap::texture_news`] said when the
/// pass before a bake last served all there was, plus one (0: it did not):
/// until something is new, the next bakes of the frame need no pass.
static BAKE_SERVED: AtomicU64 = AtomicU64::new(0);

/// Free-threaded wrapper around a reusable upload-only [`HostList`] protected
/// by [`BAKE_UPLOAD`]. D3D12 command allocators, lists, and retained COM
/// resources are free-threaded when externally synchronized.
struct BakeList(HostList);
// SAFETY: accessed exclusively under `BAKE_UPLOAD`'s mutex.
unsafe impl Send for BakeList {}

/// Serializes synchronous one-shot ped/decoration bake uploads across
/// concurrent `VICTORY_THIN=1` recording threads and owns the reusable
/// upload-only host command list.
static BAKE_UPLOAD: std::sync::Mutex<Option<BakeList>> = std::sync::Mutex::new(None);

/// Pending descriptor publications for a synchronous bake upload pass: slots
/// stay on `neutral()` (or their previous compatible view) until the dedicated
/// upload list has finished executing on the host GPU.
struct BakeSync {
    publish: Vec<(u32, u64, u64)>,
    keep: Vec<std::sync::Arc<crate::resource::HostTexture>>,
}

/// The pixel shaders of the title's decoration bake (the title:
/// `PS_BakeDecorations_*`), by the first 16 hex digits of their hash as the
/// frame listings print it. They draw into a 256x256 corner of 2048x2048
/// targets and name no texture in a table.
pub(crate) const BAKE_PIXEL_SHADERS: [&str; 7] = [
    "c0a7fe77b1862e10",
    "0d1575a396dfe513",
    "b7cfd8dda91ebb6b",
    "280967ad158cee0b",
    "fa455c8a3c32577b",
    "d126bcae5d5d8d26",
    "fcee612943c008e0",
];

/// Geometry stages shared by every ped texture compositor / decoration bake
/// permutation (`vertex 089d6271be6650ef` fullscreen-triangle ped baker and
/// `mesh d4111a6e6ea49d91` decoration projection mesh), catching pixel-shader
/// permutations beyond `BAKE_PIXEL_SHADERS`.
const BAKE_GEOMETRY_SHADERS: [&str; 2] = ["089d6271be6650ef", "d4111a6e6ea49d91"];

/// Whether `hash` (the first 16 hex digits of a shader's, as the listings
/// print them) is one of the title's decoration bake programs, pixel or
/// geometry stage. A pipeline works it out once and keeps it
/// (`HostPipeline::bake_shader`): every draw of the frame asked, and the two
/// short lists were compared stage by stage on each.
pub(crate) fn bake_shader(hash: &str) -> bool {
    BAKE_PIXEL_SHADERS.contains(&hash) || BAKE_GEOMETRY_SHADERS.contains(&hash)
}

/// Since the start: early runs of the texture pass, and those of them
/// made for a bake draw.
pub(crate) static EARLY_TEXTURE_PASSES: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// What the window's draws made of the bake test and of the texture pass of
/// a bake ([`parts_line`]): the draws `is_bake_draw` called bakes, of them
/// those that ran the pass (`EARLY_TEXTURE_PASSES[1]` rose), and the passes
/// the frame's first draw ran. Counted only with `VICTORY_DRAW_PARTS=1`: it
/// tells the cost of many cheap tests of the predicate from that of a few
/// expensive uploads.
static BAKE_COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// The draws of the window that the predicate called bakes.
const BAKE_PREDICATE: usize = 0;
/// Of them, those that ran the texture pass of a bake.
const BAKE_PASSES: usize = 1;
/// The passes of the frame's first draw (`EARLY_TEXTURE_PASSES[0]`).
const BAKE_FIRST: usize = 2;

/// A job of the thread the ordinary texture pass runs on
/// (`VICTORY_TEXBAG_OFF=1`; [`texbag_job`]): the view heap it reads, by the
/// handle the frame's draw named it with, and the milliseconds the budget of
/// the frame's first draw gives the pass.
///
/// The handle and not the reference: the pass runs after that draw has gone on
/// recording, so the heap is found again on the thread, under the lock that
/// keeps a title's release of it waiting (`descriptor::with_shader_heap`).
#[derive(Clone, Copy)]
struct BagJob {
    handle: usize,
    frame: u64,
    ms: u64,
}

/// The pass' list, kept between frames: one allocator and one list, as the
/// bake path's [`BakeList`], made by the thread's first pass.
struct PassList(Option<HostList>);
// SAFETY: the list is moved into the bag's thread when the bag is made and no
// other thread has it: the pass records into it there and nowhere else.
unsafe impl Send for PassList {}

/// The thread of the ordinary pass and the one slot a frame's asking waits in
/// ([`crate::texbag`]). Made at the first frame's first draw that asks; off
/// without the switch, and then nothing here is read.
static TEXBAG: std::sync::OnceLock<Option<crate::texbag::Bag<BagJob>>> = std::sync::OnceLock::new();

/// Since the start: slots published after their copy, askings let go (the
/// title's heap was released by the time the thread looked), and the
/// milliseconds the passes took, in all.
static TEXBAG_COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
const TEXBAG_PUBLISHED: usize = 0;
const TEXBAG_LET_GO: usize = 1;
const TEXBAG_MS: usize = 2;

/// The job the frame's first draw gives the thread
/// (`VICTORY_TEXBAG_OFF=1`), `None` when the pass is the drawing thread's own
/// — the switch is off, there is no host GPU or no thread, or the thread has
/// closed (it failed or panicked, and said so once in the log).
fn texbag_job(handle: usize, ms: u64) -> Option<BagJob> {
    if !crate::texbag::on() {
        return None;
    }
    let bag = TEXBAG
        .get_or_init(|| {
            crate::host::host()?;
            let mut pass = PassList(None);
            Some(crate::texbag::Bag::start("texture bag", move |job| run_pass(&mut pass, job)))
        })
        .as_ref()?;
    let job = BagJob { handle, frame: crate::frame::current(), ms };
    match bag.submit(job) {
        crate::texbag::Taken::Closed => None,
        _ => Some(job),
    }
}

/// One pass of the ordinary texture pass on the thread of its own: the same
/// work the drawing thread did at the frame's first draw
/// (`State::heap_textures`), recorded into a list of its own, run on the host
/// GPU, and the slots published only after the copy has run — as the bake path
/// does it (`State::early_textures`, `BAKE_UPLOAD`).
///
/// `Err` closes the thread for the run of the process, and the pass returns to
/// the thread that records the frame: the caller does it itself from then on.
fn run_pass(pass: &mut PassList, job: BagJob) -> Result<(), String> {
    let began = std::time::Instant::now();
    let mut sync = BakeSync { publish: Vec::new(), keep: Vec::new() };
    // The recording, under the lock that keeps the title's release of the heap
    // waiting (`descriptor::with_shader_heap`); it ends with the pass' own
    // budget (12 ms for a frame's first draw), not with the GPU's wait below,
    // which can be a frame long and is the thread's own.
    let recorded = crate::descriptor::with_shader_heap(job.handle as u64, |heap| {
        let Some(host) = heap.host() else {
            return Err("the view heap has no host heap".to_owned());
        };
        let Some(gpu) = crate::host::host() else {
            return Err("no host GPU".to_owned());
        };
        if pass.0.is_none() {
            let list = gpu.new_list().map_err(|e| format!("no host list for the pass: {e}"))?;
            pass.0 = Some(list);
        }
        let Some(list) = pass.0.as_ref() else {
            return Err("the pass has no list".to_owned());
        };
        // What the pass on the recording thread sets before it runs, and what
        // a bake of the frame reads afterwards: nothing is known to be served.
        BAKE_SERVED.store(0, Ordering::Relaxed);
        PASS_BUDGET.set(Some((job.ms, 64 << 20, false)));
        let _ = State::heap_textures(list, heap, host, Some(&mut sync));
        PASS_BUDGET.set(None);
        Ok(())
    });
    let published = match recorded {
        None => {
            // The title released the heap between the draw that asked and this
            // pass: nothing to do, and nothing lost — the slots stay due in
            // the queue the next pass reads.
            TEXBAG_COUNTS[TEXBAG_LET_GO].fetch_add(1, Ordering::Relaxed);
            tracing::debug!(frame = job.frame, "the pass found its view heap released; skipped");
            return Ok(());
        }
        Some(Err(why)) => return Err(why),
        Some(Ok(())) => sync.publish.len() as u64,
    };
    // The list has the copies; it runs here, and this thread waits for it —
    // the frame's recording does not.
    if let Some(list) = pass.0.as_ref() {
        if list.has_recorded_work() {
            list.close();
            if let Some(gpu) = crate::host::host() {
                gpu.execute_sync_internal(list);
            }
            list.reset();
        } else if !sync.publish.is_empty() {
            crate::host::settle_for_fence();
        }
    }
    // The slots show their texture now that the copy has run. The heap is
    // found again rather than held since the recording: the release waited for
    // that, not for the GPU.
    crate::descriptor::with_shader_heap(job.handle as u64, |heap| {
        let Some(host) = heap.host() else {
            return;
        };
        for (index, handle, key) in sync.publish.drain(..) {
            let _ = host.publish_uploaded_slot(index, handle, key);
        }
        // Those whose copy was in a list before this one (`show_after`, a
        // flip) show their texture now, as they would at the next pass.
        host.texture_views_remade();
        host.texture_slots_flip();
    });
    // The staging buffers and host copies the list named live until it has run:
    // past the wait, not before.
    drop(sync.keep);
    TEXBAG_COUNTS[TEXBAG_PUBLISHED].fetch_add(published, Ordering::Relaxed);
    TEXBAG_COUNTS[TEXBAG_MS]
        .fetch_add(began.elapsed().as_millis() as u64, Ordering::Relaxed);
    tracing::trace!(frame = job.frame, published, "the pass published its slots");
    Ok(())
}

/// The line of the pass that runs on its own thread
/// (`VICTORY_TEXBAG_OFF=1`), after the frame's own in the five-second report:
/// askings taken, of them ones that took the place of a job still waiting,
/// passes run, slots published after their copy, askings let go, and the
/// milliseconds a pass took. Nothing when the switch was never on.
pub(crate) fn texbag_line() {
    let Some(Some(bag)) = TEXBAG.get() else {
        return;
    };
    let (given, replaced, run) = bag.counts();
    if given == 0 {
        return;
    }
    let [published, let_go, ms] = TEXBAG_COUNTS.each_ref().map(|c| c.load(Ordering::Relaxed));
    let each = ms as f64 / run.max(1) as f64;
    tracing::info!(
        "the pass over textures picked by index runs on a thread of its own (VICTORY_TEXBAG_OFF=1): \
         {given} askings, {replaced} of them took the place of one still waiting, {run} passes run \
         ({each:.1} ms each), {published} slots published after their copy, {let_go} askings let go \
         (the heap was released); closed: {}",
        bag.broken().unwrap_or_else(|| "no".to_owned())
    );
}


/// Whether a buffer range a shader names through an unordered access view
/// is given to shaders as written (snapshot before the submission, compare
/// and write back after) only if that shader's code can store to buffers.
/// The title binds buffers its shaders only read through such views, and
/// every range declared costs a snapshot and a compare of its bytes: 3.97
/// GB a frame in 31 submissions, 0.49 s of snapshots and 0.28 s of
/// comparing (run 28). On by default; `VICTORY_WRITE_SKIP=0` declares
/// every such range, as before.
fn write_skip() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WRITE_SKIP").is_none_or(|v| v != "0"))
}

/// A run of indirect records clamped in one pass ([`windows`]): the host
/// copy they came from (its number), their kind and stride, the offset of
/// the first in that copy, how many, and the list's scratch buffer that
/// holds them clamped, record `i` at `i * step`.
#[derive(Clone)]
struct Window {
    copy: u64,
    kind: u32,
    stride: u32,
    /// How far apart the records are in the copy, and in the scratch
    /// buffer: what the title walks them by ([`windows`]).
    step: u32,
    base: u64,
    records: u32,
    scratch: ID3D12Resource,
}

/// The most records clamped in one pass ([`windows`]).
const WINDOW_MOST: u64 = 64;

/// Whether indirect draws that read record after record of one argument
/// buffer are clamped a window at a time (`VICTORY_INDIRECT_WINDOW=1`; off
/// by default).
///
/// The title issues its mesh draws one record per call, each from the next
/// slot of the same argument buffer: 3,460 a frame in gameplay, and before
/// each our clamp ran as a compute dispatch of its own between two waits,
/// so the card went from drawing to compute and back for every record. In
/// the timing run of the lit scene (run 79) a shadow draw of next to
/// nothing cost 14-16 microseconds, 4,126 records a frame.
///
/// With the switch, when a draw asks for a record a short step after the
/// one drawn before, the clamp takes that record and the ones that step
/// apart after it (16, then twice as many each time, [`WINDOW_MOST`] at
/// most, never past the buffer) into
/// the list's scratch buffer in one pass, and the draws that follow read
/// their record there with no pass of ours and no barrier (the scratch
/// buffer stays readable as arguments until the next clamp), until one of
/// these: a compute
/// dispatch, a direct draw, an indirect call with a count buffer or more
/// than one record, a draw whose shaders can store to buffers, a record
/// outside the window, another host list.
///
/// The step is the one the title is seen to take, not the stride its
/// command signature names: it draws one record a call, for which the
/// stride means nothing, and the title names 12 bytes (the three
/// words of a mesh dispatch) for records it keeps 32 bytes apart (2,173 of
/// a frame's 3,349 mesh records in run 87's listed frame; 283 are 16
/// apart, which ends a window). Walked by the named stride the window
/// never opened: run 87, with the switch, still clamped 5,068 records a
/// frame one at a time.
///
/// What it costs the guard against garbage records: nothing against a
/// hang (every record is bounded as before and charged to the list's
/// budget as before), but the budget is charged when a window is clamped,
/// so also for records of the window's tail that are never drawn. Those
/// hold garbage in this title (slots of all ones: run 93 spent lists'
/// budgets on them and emptied the draws after), so in a window a record
/// that asks for more than can run is left empty and charges nothing
/// (`crate::indirect::bound_ahead`); a tail record that looks real is
/// charged what it asks, a few thousand of 2^27. And arguments the title's CPU side changes are seen as
/// before, at the next submission.
fn windows() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_INDIRECT_WINDOW").is_some_and(|v| v == "1"))
}

/// `VICTORY_SKIP_DRAWS=1`: every draw is still made ready (translated, bound,
/// its data copied) and counted, but no DrawInstanced, DrawIndexedInstanced,
/// DispatchMesh or ExecuteIndirect of draws reaches the card; compute runs,
/// as the title reads some of it back. The frame rate is then what the CPU's
/// side allows, the title's and ours: the most a faster card could give.
/// For measuring only: the picture is gone.
pub(crate) fn skip_draws() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_SKIP_DRAWS").is_some_and(|v| v == "1");
        if on {
            tracing::warn!("VICTORY_SKIP_DRAWS=1: no draw reaches the card (measuring the CPU's side)");
        }
        on
    })
}

/// Whether indirect executions whose arguments or count lie in title memory
/// the card reads in place (renderer port 1, `VICTORY_PORT_CONSTANTS=1`) are
/// clamped alone, right before they run (`VICTORY_PORT_CONSTANTS_ORDER`; `=0`:
/// in batches and windows as any other).
///
/// A batch or a window clamps records ahead: in the pass recorded where it
/// was opened, before the commands between it and the execution that reads
/// the record. For a host copy that is fine, its bytes are the title's of
/// the submission. Where the card reads the title's memory in place, the
/// records the title's culling passes write between the two are read before
/// they are written: the execution draws the records of an earlier frame,
/// or none. With port 1 on, palms and trees in the boat mission's cutscene
/// were missing for runs of frames while the camera moved (runs pop-5,
/// pop-11 to pop-13), and with ports 1 and 5 off they were not (pop-10;
/// POPIN.md).
fn in_place_order() -> bool {
    crate::toggled!("VICTORY_PORT_CONSTANTS_ORDER")
}

/// With [`in_place_order`]: such executions never in a batch (unset or
/// `VICTORY_PORT_CONSTANTS_ORDER_ALONE=1`: the palms stayed in every frame,
/// run pop-14). `=0`: in a batch opened after the last shader that may
/// write buffers; not enough, the palms still came and went (run pop-15).
fn in_place_alone() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PORT_CONSTANTS_ORDER_ALONE").is_none_or(|v| v != "0"))
}

/// Since the last line: indirect executions with arguments in place, those
/// clamped alone for it, and the 1 MiB ranges they came from (diagnostics).
static IN_PLACE_INDIRECT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static IN_PLACE_RANGES: std::sync::Mutex<std::collections::BTreeMap<u64, [u64; 3]>> = std::sync::Mutex::new(std::collections::BTreeMap::new());

/// An indirect execution of `kind` with its arguments at `arguments` in place.
fn in_place_indirect(arguments: u64, kind: u32) {
    IN_PLACE_INDIRECT[0].fetch_add(1, Ordering::Relaxed);
    IN_PLACE_INDIRECT[1].fetch_add(u64::from(in_place_order()), Ordering::Relaxed);
    let slot = match kind {
        2 => 1,
        10 => 2,
        _ => 0,
    };
    let mut ranges = IN_PLACE_RANGES.lock().unwrap_or_else(|e| e.into_inner());
    ranges.entry(arguments >> 20).or_default()[slot] += 1;
}

/// With the frame line: indirect executions with arguments in place per
/// frame over `frames`, and the ranges most of them came from.
pub(crate) fn in_place_indirect_line(frames: f64) {
    let [all, alone] = [0, 1].map(|i| IN_PLACE_INDIRECT[i].swap(0, Ordering::Relaxed));
    if all == 0 {
        return;
    }
    let ranges = std::mem::take(&mut *IN_PLACE_RANGES.lock().unwrap_or_else(|e| e.into_inner()));
    let mut by: Vec<(u64, [u64; 3])> = ranges.into_iter().collect();
    by.sort_by_key(|(_, n)| std::cmp::Reverse(n.iter().sum::<u64>()));
    let top: Vec<String> = by
        .iter()
        .take(6)
        .map(|(mb, n)| format!("{:#x}+1MiB: {:.0} draws {:.0} dispatches {:.0} mesh", mb << 20, n[0] as f64 / frames, n[1] as f64 / frames, n[2] as f64 / frames))
        .collect();
    tracing::info!(
        "renderer port 1: indirect executions with arguments or count in place per frame: {:.0}, of them {:.0} clamped after every shader write before them (VICTORY_PORT_CONSTANTS_ORDER); from {} ranges of 1 MiB, the busiest: {}",
        all as f64 / frames,
        alone as f64 / frames,
        by.len(),
        top.join("; ")
    );
}

/// Whether indirect executions of one record are clamped in batches
/// (`crate::indirect::batch`; `VICTORY_INDIRECT_BATCH=0`: each on its own,
/// or in windows ([`windows`])).
///
/// A frame of gameplay has 4,809 indirect executions (a capture: 3,523 mesh
/// draws, 948 dispatches, 338 draws), and with the windows still 2,355
/// clamps: each a dispatch between two full waits, with the scratch buffer
/// moved twice. The replayed frame's 84.6 ms are 75.3 ms with the clamps in
/// 133 passes, and 77.7 ms in the 980 of this.
///
/// A batch is opened by the first execution after a point where arguments
/// may have changed, and all executions up to the next such point read
/// theirs from it, each exactly the record it asks for (windows guess which
/// are next, and clamp what they do not know). Arguments in buffers change
/// by dispatches and by draws whose shaders store to buffers; those end the
/// batch, so the record an execution reads is clamped after all that was
/// recorded before it, and the pass waits for all of it, exactly as the
/// clamp of its own did. Between two executions of a batch is no wait of
/// ours: there is nothing between them to wait for but draws that store to
/// no buffer.
///
/// `VICTORY_INDIRECT_BATCH=2`: a dispatch does not end the batch before the
/// title waits for it (a barrier, or a pipeline sync) or draws: what a
/// dispatch writes is not there for a later command without a wait, and
/// dispatches the title runs side by side (its tile classes, up to 92 at a
/// time) are not held up by waits of ours. Off: whether the title has ways
/// to wait that do not pass through its lists' methods is not known.
fn batches() -> u8 {
    static ON: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *ON.get_or_init(|| match std::env::var("VICTORY_INDIRECT_BATCH").as_deref() {
        Ok("0") => 0,
        Ok("2") => 2,
        _ => 1,
    })
}

/// The records clamped by the pass opened last ([`batches`]).
struct Batch {
    table: crate::indirect::batch::Table,
    scratch: ID3D12Resource,
    /// Dispatches since, which may have written arguments
    /// (`VICTORY_INDIRECT_BATCH=2`).
    wrote: bool,
}

/// The host copies arguments were read from last: what a batch opens with,
/// as the executions after the first may read theirs from another one.
static ARGUMENT_COPIES: std::sync::Mutex<Vec<std::sync::Weak<crate::shadow::Shadow>>> = std::sync::Mutex::new(Vec::new());

/// [`ARGUMENT_COPIES`] that live, and `first` put in front of them.
fn argument_copies(first: &std::sync::Arc<crate::shadow::Shadow>) -> Vec<(u64, ID3D12Resource)> {
    let mut copies = ARGUMENT_COPIES.lock().unwrap_or_else(|e| e.into_inner());
    let live: Vec<_> = copies.iter().filter_map(std::sync::Weak::upgrade).filter(|s| s.id() != first.id()).collect();
    *copies = std::iter::once(first)
        .chain(&live)
        .take(crate::indirect::batch::SOURCES)
        .map(std::sync::Arc::downgrade)
        .collect();
    live.iter().map(|s| (s.id(), s.buffer.clone())).collect()
}

/// Whether consecutive indirect draws of one batch are recorded as one
/// `ExecuteIndirect` (`VICTORY_INDIRECT_MULTI=1`; off by default: each is
/// recorded as it is called).
///
/// The title asks for one record a call (`crates/victory-gpu/src/list.rs`,
/// `execute_indirect`): 4,809 executions a frame in a capture, 3,577 of them
/// timed at 86.8 ms of 182 (25 to 50 microseconds each). Every call is a
/// command of its own on the host list: vkd3d-proton begins the render pass
/// again, updates pipeline, dynamic state and descriptors, and hands the card
/// one `vkCmdDraw*Indirect` of count 1
/// (`vkd3d-debug/src/libs/vkd3d/command.c`, `d3d12_command_list_ExecuteIndirect`).
/// Consecutive draws of one pipeline that differ in nothing but their record
/// are one command of `k` records there (`vkCmdDrawIndirect`'s draw count and
/// stride), if the records lie one stride apart in one argument buffer.
///
/// They do: the batched clamp (`crate::indirect::batch`) lays every record of
/// a batch in a [`crate::indirect::batch::SLOT`]-byte slot of the list's batch
/// buffer, one after the other, and the executions that follow read them
/// there. So a run of merged draws is one `ExecuteIndirect` of a signature
/// whose stride is that slot, one record each.
///
/// Why a flag and not always: the draws of a run are not recorded as they are
/// called but when the next command of the list is (the first of them cannot
/// be extended otherwise), and every call of the list that records anything
/// first records the run ([`State::flush_multi`]); the title's calls reach the
/// list through `crate::list`'s `with_state`, which does that. That is a
/// change in when a command is recorded, not in what runs: nothing is
/// recorded between the draws of a run, so the run's first command still
/// follows exactly what it followed before.
///
/// What a run does not cover: a mesh draw the launch stage takes
/// (`crate::launch`, one dispatch of ours a record) and a compute dispatch
/// (a dispatch that may write arguments ends its batch, so the next opens
/// another and its records are elsewhere), a record clamped alone or in a
/// window (`windows`), and a draw whose shaders can store to buffers (its
/// batch ends with it). All of these are recorded as before.
fn multi() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_INDIRECT_MULTI").is_some_and(|v| v == "1"))
}

/// The most records one `ExecuteIndirect` of a run holds: a batch has no more
/// places ([`crate::indirect::batch::JOBS`]).
const MULTI_MOST: u32 = crate::indirect::batch::JOBS;

/// One indirect execution as [`extends`] compares it: the signature, where
/// its record lies, how many records the run has, and the state of the list.
/// A run of merged draws is recorded when the list is given its next command,
/// so the state is the same for all of them by construction; the fields are
/// a check of that, not a restore.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Record {
    /// The kind of argument (PC numbering: 0 draw, 1 indexed draw).
    kind: u32,
    /// The stride of the signature the records are read with
    /// ([`crate::indirect::batch::SLOT`]).
    stride: u32,
    /// The GPU address of the buffer the records lie in.
    buffer: u64,
    /// The offset of the run's first record in it, and the records it holds.
    at: u64,
    count: u32,
    /// The title's pipeline, the host list's pipeline and its topology
    /// ([`State::stamp`]).
    ///
    /// Root arguments and descriptor tables need no field of their own:
    /// every call that sets one is a list method, and a list method records
    /// the run before it does anything (`crate::list`'s `with_state`), so a
    /// draw that found a run open found the roots as the run's first draw
    /// left them.
    stamp: [usize; 3],
}

/// Whether `next`, the record at `at` of the same buffer, can be one more
/// command of `run`: the same signature, the same state, the slot right after
/// the run's last. Pure, so the decision is tested without a card
/// ([`tests::a_record_joins_a_run_only_in_the_slot_after_it`]).
fn extends(run: Record, next: Record) -> bool {
    next.kind == run.kind
        && next.stride == run.stride
        && next.buffer == run.buffer
        && next.stamp == run.stamp
        && next.count == 1
        && run.count < MULTI_MOST
        && next.at == run.at + u64::from(run.stride) * u64::from(run.count)
}

/// A run of merged indirect draws not recorded yet ([`multi`]): the record
/// the first of them was clamped to, the buffer that holds it, and the
/// signature its records are read with (the slot's stride, made when the run
/// starts).
struct Run {
    record: Record,
    scratch: ID3D12Resource,
    signature: ID3D12CommandSignature,
}

/// Since the last line: the runs recorded ([`multi`]), the draws they hold,
/// the longest, and the runs of one that no draw could join.
static MULTI_STATS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// Of [`MULTI_STATS`]: the runs, the draws, the longest, the runs of one.
const MULTI_RUNS: usize = 0;
const MULTI_DRAWS: usize = 1;
const MULTI_LONGEST: usize = 2;
const MULTI_ALONE: usize = 3;

/// With the frame line: the runs of merged indirect draws (`multi`) per frame
/// over `frames`, the draws in them and the runs of one. A run of one is a
/// draw no other could join: the run before it ended in the meantime, its
/// record did not land right after that run's, or its state differed.
pub(crate) fn multi_line(frames: f64) {
    let [runs, draws, longest, alone] = [0, 1, 2, 3].map(|i| MULTI_STATS[i].swap(0, Ordering::Relaxed));
    if runs == 0 {
        return;
    }
    tracing::info!(
        "indirect runs (VICTORY_INDIRECT_MULTI=1): {:.0} runs a frame of {:.0} draws, {:.2} a run, the longest {longest}, {:.2} of them of one draw",
        runs as f64 / frames,
        draws as f64 / frames,
        draws as f64 / runs as f64,
        alone as f64 / runs as f64,
    );
}

/// What one title list has set, and what its host list was last given.
#[derive(Default)]
pub(crate) struct State {
    pipeline: usize,
    /// View heap, sampler heap.
    heaps: [usize; 2],
    graphics: Vec<Root>,
    compute: Vec<Root>,
    vertex: [VertexView; 32],
    index: IndexView,
    /// Bound render target and depth resources, for their host states.
    targets: Vec<usize>,
    depth: usize,
    /// The host state the bound depth view needs ([`depth_state`]).
    depth_state: u32,
    /// Whether the bound targets are the ones a bake of the title's draws
    /// into ([`State::is_bake_draw`]): no depth, four targets or more, the
    /// first a square texture of 512 or more. Worked out where the targets
    /// are set ([`State::set_targets`]), not on every draw: the kind of a
    /// texture is read out of the title's resource, which the title writes,
    /// and comparing shader hashes stage by stage (the other half of that
    /// test) is the pipeline's to keep.
    bake_targets: bool,
    /// The title's primitive topology (the host's may differ).
    topology: u32,
    /// What the title set that goes straight onto the host list, kept for
    /// the host list that continues this one after a cut ([`State::replay`]):
    /// whether a topology was set, the render target and depth handles, the
    /// viewports, the scissors, the blend factor and the stencil reference.
    topology_set: bool,
    target_handles: Vec<u64>,
    depth_handle: u64,
    targets_set: bool,
    /// The render target views and the depth view the host list has, once
    /// it has any ([`State::set_targets`]): per view the host texture (0:
    /// a null view) and what its descriptor says.
    host_targets: Option<(Vec<TargetKey>, Option<TargetKey>)>,
    viewports: Vec<D3D12_VIEWPORT>,
    scissors: Vec<RECT>,
    blend: Option<[f32; 4]>,
    stencil: Option<u32>,
    depth_bounds: Option<[f32; 2]>,
    /// The indirect records clamped last, if later draws may still read
    /// them ([`windows`]).
    window: Option<Window>,
    /// The records clamped in a batch, if later executions may still read
    /// them ([`batches`]).
    batch: Option<Batch>,
    /// The run of merged indirect draws not recorded yet ([`multi`]).
    multi: Option<Run>,
    /// The mesh draws one dispatch waits to launch (`VICTORY_MESH_BATCH`,
    /// `crate::launch::Batch`): recorded when the list is given its next
    /// command ([`State::flush_mesh`]).
    mesh_batch: Option<crate::launch::Batch>,
    /// Bumped whenever the run of mesh draws is recorded ([`State::flush_mesh`]):
    /// a draw state that moved on starts a run of its own.
    mesh_epoch: u64,
    /// The next block slot of the list (`VICTORY_MESH_BATCH`): a slot is
    /// never given twice in one recording, since a recorded dispatch reads
    /// its block when the list runs.
    mesh_block_next: u32,
    /// The mesh stage's user data as `bind` computed it, for the run's block
    /// (`VICTORY_MESH_BATCH`).
    mesh_values: Vec<u32>,
    /// The user data bound last, of the last stage that has some (for the
    /// report of a removed device, `crate::host::indirects`).
    #[cfg(feature = "diagnostics")]
    user: Vec<u32>,
    /// The tables the last bind made afresh for a program the stand-in for
    /// the indirect light follows (`crate::ambient`): root parameter, bytes
    /// into the view heap.
    ambient_tables: Vec<(u8, u32)>,
    /// What the host list has: pipeline, root signature, heaps.
    host_pipeline: usize,
    /// Graphics, compute.
    host_roots: [usize; 2],
    host_heaps: [usize; 2],
    host_heaps_set: bool,
    /// Tables made afresh in this list: (table, slot count, contents) → first
    /// dynamic slot.
    fresh_tables: std::collections::HashMap<(u64, u32, u64), FreshTable, std::hash::BuildHasherDefault<crate::host::AddressHash>>,
    /// The dynamic slots the list holds: title heap, first, count; given
    /// back when the list has run, is reset or released.
    dynamic: Vec<(usize, u32, u32)>,
    /// The dynamic slots this recording thread took at once
    /// (`VICTORY_DYNAMIC_SLAB=1`) and is handing out: title heap, host heap
    /// id, first, how many were taken, how many are used. The unused tail
    /// goes back with [`State::flush_slab`].
    slab: Option<(usize, u64, u32, u32, u32)>,
    /// The runs of the frame's shared tables this list uses as they are
    /// ([`SharedTables`]): title heap, host heap id, first dynamic slot; let
    /// go when the run has been used (with the list's own slots, above).
    shared: Vec<(usize, u64, u32)>,
    /// Root SRVs bound as one-view tables in this list: (title heap, title
    /// address; 0 for none) → dynamic slot, and the host copy the slot
    /// shows: later draws of the list bring that one up to date, whatever
    /// copy the address would find by then (`shadow.rs` `tails`).
    root_srv_slots: std::collections::HashMap<(usize, u64), RootSlot, std::hash::BuildHasherDefault<crate::host::AddressHash>>,
    /// Root UAVs bound as one-view tables in this list, likewise.
    root_uav_slots: std::collections::HashMap<(usize, u64), RootSlot, std::hash::BuildHasherDefault<crate::host::AddressHash>>,
    /// The list ran and its dynamic slots were given back.
    tables_gone: bool,
    /// This recording, for [`crate::descriptor::host::HostHeap::make_listed`]
    /// (0: it has none yet).
    recording: u64,
    /// Vertex buffer views this list made and may make again while they stay
    /// right ([`vert_same`]), oldest first, and the buffer registry
    /// generation they were found at (change: all of them are looked at
    /// again).
    vertices: Vec<VertEntry>,
    vertices_generation: u64,
    /// Index buffer views likewise.
    indexes: Vec<IndexEntry>,
    /// What the host list was last given ([`vert_set`]): the vertex views of
    /// its first `set_vertices_count` slots as (location, bytes, stride), and
    /// the index view as (location, bytes, format), if any. A host list that
    /// begins with nothing set ([`State::replay`]) has none.
    set_vertices: [(u64, u32, u32); 32],
    set_vertices_count: usize,
    set_index: Option<(u64, u32, u32)>,
}

impl Drop for State {
    fn drop(&mut self) {
        self.flush_slab();
        for &(heap, first, n) in &self.dynamic {
            crate::descriptor::release_dynamic(heap, first, n);
        }
        for &(heap, id, first) in &self.shared {
            SharedTables::let_go(heap, id, first);
        }
    }
}

impl State {
    /// The list's submission has run (submissions are waited for): the
    /// dynamic slots its tables were made in are given back, not kept
    /// until the title resets the list. A frame of the opening cutscene
    /// asks for 12,500 tables; held until the resets they ran the 131,072
    /// slots out, and up to 4,900 draws a frame went without their tables.
    /// shortcut: a list the title runs a second time without a reset then
    /// reads slots others may have taken (logged once).
    pub(crate) fn tables_done(&mut self) {
        // The slots of the slab this list is still handing out are the
        // list's now (and its unused tail goes back) before any of them is
        // given back below.
        self.flush_slab();
        if self.tables_gone && self.dynamic.is_empty() && self.shared.is_empty() {
            return;
        }
        if self.tables_gone {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!("a list ran again after its descriptor tables were given back"));
        }
        for (heap, first, n) in self.dynamic.drain(..) {
            crate::descriptor::release_dynamic(heap, first, n);
        }
        // A shared run goes back when the last list using it has run (or to
        // the frame's park, `VICTORY_PARK_TABLES=1`): this list's submission
        // has run, so its draws read it already.
        for (heap, id, first) in self.shared.drain(..) {
            SharedTables::let_go(heap, id, first);
        }
        self.fresh_tables.clear();
        self.recording = 0;
        self.root_srv_slots.clear();
        self.root_uav_slots.clear();
        self.tables_gone = true;
    }

    /// Commits the part of the slab this thread took that tables were made
    /// in to the slots the list holds, and gives the unused tail back to the
    /// heap ([`State::alloc_dynamic`]).
    fn flush_slab(&mut self) {
        if let Some((heap, _, first, len, used)) = self.slab.take() {
            if used > 0 {
                self.dynamic.push((heap, first, used));
            }
            if used < len {
                crate::descriptor::release_dynamic(heap, first + used, len - used);
            }
        }
    }

    /// `n` consecutive dynamic slots of `host`, the host heap behind the
    /// title heap at `heap`, for a table this list makes afresh: the first
    /// slot, and whether it came from this thread's slab (the list holds
    /// those with the slab, not one by one).
    ///
    /// With [`dynamic_slab_on`] the thread takes 256 of them (a frame's
    /// draws hold 3.3 slots a table, so 77 tables) and hands them out here:
    /// the heap's lock is taken once for those instead of once a table. The
    /// unused tail goes back when the next slab is taken, and when the list
    /// has run ([`State::flush_slab`], [`State::tables_done`], [`Drop`]).
    /// A table longer than a slab is allocated exactly
    /// ([`crate::descriptor::host::HostHeap::dynamic_slab`] falls back to
    /// the length asked for), and one with no room takes the path without a
    /// slab.
    fn alloc_dynamic(
        &mut self,
        heap: usize,
        host: &crate::descriptor::host::HostHeap,
        n: u32,
    ) -> Option<(u32, bool)> {
        let id = host.id();
        if dynamic_slab_on() && n > 0 {
            if let Some((h, hid, first, len, used)) = &mut self.slab
                && *h == heap
                && *hid == id
                && used.checked_add(n).is_some_and(|end| end <= *len)
            {
                let out = *first + *used;
                *used += n;
                return Some((out, true));
            }
            self.flush_slab();
            let (first, got) = host
                .dynamic_slab(n, DYNAMIC_SLAB)
                .or_else(|| {
                    // (A parked run of a shared table takes the room: given
                    // back, the slab is asked for again.)
                    unpark_room(heap, host);
                    host.dynamic_slab(n, DYNAMIC_SLAB)
                })
                .or_else(|| {
                    crate::host::settle_for_fence();
                    host.dynamic_slab(n, DYNAMIC_SLAB)
                })?;
            self.slab = Some((heap, id, first, got, n));
            TABLE_SLABS.fetch_add(1, Ordering::Relaxed);
            TABLE_SLAB_SLOTS.fetch_add(u64::from(got), Ordering::Relaxed);
            return Some((first, true));
        }
        let first = host
            .dynamic(n)
            .or_else(|| unparked_room(heap, host, n))
            .or_else(|| {
                crate::host::settle_for_fence();
                host.dynamic(n)
            })?;
        Some((first, false))
    }

    /// The list's copy of the table `key` a pipeline that reads the constant
    /// buffers `needs` ([`needs_mask`]) as descriptors can use: which copy
    /// (0: the first made, 1: the other) and its first dynamic slot. A copy
    /// that left a slot it needs null is passed over.
    fn fresh_find(&self, key: &(u64, u32, u64), needs: u64) -> Option<(usize, u32)> {
        let first = self.fresh_tables.get(key)?;
        if needs & first.unwritten == 0 {
            return Some((0, first.first));
        }
        first.other.as_deref().filter(|other| needs & other.unwritten == 0).map(|other| (1, other.first))
    }

    /// Copy `variant` ([`State::fresh_find`]) of the table `key` in this list.
    fn fresh_at(&mut self, key: &(u64, u32, u64), variant: usize) -> Option<&mut FreshTable> {
        let first = self.fresh_tables.get_mut(key)?;
        if variant == 0 {
            Some(first)
        } else {
            first.other.as_deref_mut()
        }
    }

    /// The run at `first` of `n`, taken from this thread's slab, went to
    /// [`SharedTables`]: what the slab handed out before it is the list's,
    /// the run is the shared tables' (given back when its last list has run,
    /// not with this one), and the slab goes on after it.
    fn slab_handed(&mut self, heap: usize, first: u32, n: u32) {
        // The caller registered the run with the shared tables already: if
        // this list's own runs hold it (a slab closed between the taking and
        // the hand-over), it must not stay there as well, or `tables_done`
        // and the shared tables' last user would both give it back.
        let held = self.dynamic.iter().position(|&(h, f, len)| h == heap && first >= f && first + n <= f + len);
        let Some((h, id, slab_first, len, used)) = self.slab else {
            if let Some(at) = held {
                self.dynamic.remove(at);
            }
            return;
        };
        let end = slab_first + used;
        if h != heap || first < slab_first || first + n > end {
            if let Some(at) = held {
                self.dynamic.remove(at);
            }
            return;
        }
        let before = first - slab_first;
        if before > 0 {
            self.dynamic.push((h, slab_first, before));
        }
        // (The run was the table made last from the slab: nothing of it
        // comes after, but the slab goes on soundly if that changes.)
        // What the slab gave before the run handed over is this list's own
        // (it may hold tables still in the list); what came after it was
        // given to no one and stays in the slab, which goes on from the end
        // of everything it has given.
        let after = end - (first + n);
        if after > 0 {
            self.dynamic.push((h, first + n, after));
        }
        let tail = slab_first + len - end;
        self.slab = (tail > 0).then_some((h, id, end, tail, 0));
    }
}

/// An experiment on the title's scissor rectangles (`VICTORY_SCISSOR_TEST=full`):
/// they are all widened to the whole target. The title's room at
/// the start of the prologue lost its walls in five runs of seven, and in
/// those runs the player's body and the world outside were cut by one
/// rectangle around the window (run 85, frame 2046): one run with this on
/// says whether the walls are drawn and cut away by such a rectangle, or
/// not drawn at all. Off by default: a rectangle the title sets is part of
/// its picture.
fn scissor_test() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_SCISSOR_TEST").as_deref() == Ok("full"))
}

/// An experiment on mesh draws (`VICTORY_MESH_TEST`): 1 for `skip` (none
/// is issued), 2 for `scissor` (each runs its shaders but rasterises one
/// pixel), 0 otherwise. It tells a card hung by a mesh shader from one hung
/// by what the shader's triangles cover.
fn mesh_test() -> u8 {
    static ON: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *ON.get_or_init(|| match std::env::var("VICTORY_MESH_TEST").as_deref() {
        Ok("skip") => 1,
        Ok("scissor") => 2,
        _ => 0,
    })
}

/// `VICTORY_MESH_TEST=keep:<hex digits>[:<hex digits>]`: only the mesh
/// draws whose mesh shader's hash ends in one of the first digits (and
/// whose digit before it is one of the second, if given) are issued: a
/// search for the shaders that stop the card.
fn mesh_kept(pipeline: usize) -> bool {
    static KEEP: std::sync::OnceLock<Option<(String, String)>> = std::sync::OnceLock::new();
    let Some((last, before)) = KEEP.get_or_init(|| {
        let value = std::env::var("VICTORY_MESH_TEST").ok()?;
        let mut parts = value.strip_prefix("keep:")?.split(':');
        Some((parts.next()?.to_owned(), parts.next().unwrap_or("").to_owned()))
    }) else {
        return true;
    };
    let Some(p) = crate::pipeline::host_pipeline(pipeline as This) else {
        return true;
    };
    let Some(at) = p.name.find("mesh ") else {
        return true;
    };
    let hash = p.name[at + 5..].as_bytes();
    if hash.len() < 16 {
        return true;
    }
    last.as_bytes().contains(&hash[15]) && (before.is_empty() || before.as_bytes().contains(&hash[14]))
}

/// Draws recorded on the host GPU since the last frame line.
static DRAWN: AtomicU64 = AtomicU64::new(0);

/// Draws run on the host so far.
pub(crate) fn drawn() -> u64 {
    DRAWN.load(Ordering::Relaxed)
}

/// The draws traced since the last present (diagnostics builds, with
/// debug logging for this module): logged when the frame comes out black.
#[cfg(feature = "diagnostics")]
static FRAME: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// The draws traced since the last call.
#[cfg(feature = "diagnostics")]
pub(crate) fn take_frame() -> Vec<String> {
    std::mem::take(&mut *FRAME.lock().unwrap_or_else(|e| e.into_inner()))
}

/// The draws dropped since [`take_dropped`].
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn dropped_now() -> u64 {
    DROPPED.load(Ordering::Relaxed)
}

/// Draws, mesh dispatches and dispatches recorded but not run on the host
/// (no host pipeline) since the last call.
pub(crate) fn take_dropped() -> u64 {
    DROPPED.swap(0, Ordering::Relaxed)
}
/// A root SRV's dynamic slot in a list, and the host copy it shows.
type RootSlot = (u32, Option<std::sync::Arc<crate::shadow::Shadow>>);

/// Buffer views of the heap whose slot showed another host buffer than
/// the copy the pass brought up to date for them, since the start
/// (diagnostics; for the memory line). It stays 0 while the pass and the
/// slots agree; with `VICTORY_VIEW_EXTENT=0` it counts the views that were
/// read stale.
#[cfg(feature = "diagnostics")]
pub(crate) static HEAP_VIEWS_ELSEWHERE: AtomicU64 = AtomicU64::new(0);
/// Passes over the view heap's buffer views for shaders that pick them by
/// index ([`State::heap_buffers`]), and the microseconds they took.
pub(crate) static HEAP_BUFFER_PASSES: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_BUFFER_MICROS: AtomicU64 = AtomicU64::new(0);
/// Of the passes, nanoseconds since the last frame line: looking at slots,
/// the spans and refreshes of their copies, the texture side.
#[cfg(feature = "diagnostics")]
pub(crate) static HEAP_SPLIT: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Passes after which every buffer slot of the heap was looked at again.
const HEAP_ROUND: u64 = 16;

/// Whether the slots looked at again for no write are a part of them at
/// every pass, each slot at every sixteenth (`VICTORY_HEAP_SPREAD=0`: all of
/// them at every sixteenth pass, as before).
///
/// All at once was some 115 ms on a thread that records the frame, every
/// sixteenth frame (72,000 slots; run record-1: 11 ms a pass in the lines
/// without such a pass, 22 in those of ten frames with one). A slot is
/// looked at as often as before.
fn heap_spread() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_HEAP_SPREAD").is_none_or(|v| v != "0"))
}

/// The host copy and range the buffer view of each of a heap's slots reads
/// ([`State::heap_buffers`]), by slot.
#[derive(Default)]
struct HeapRanges<T>(Vec<Option<(T, u64, u64)>>);

/// Descriptor-derived references belong to the heap that produced them.
pub(crate) struct BufferSweep {
    passes: u64,
    ranges: HeapRanges<std::sync::Arc<crate::shadow::Shadow>>,
    // Last refresh frame and covered interval for throttled, unwatched copies.
    unwatched: std::collections::HashMap<u64, (u64, u64, u64)>,
}

impl Default for BufferSweep {
    fn default() -> Self {
        Self { passes: 0, ranges: HeapRanges(Vec::new()), unwatched: Default::default() }
    }
}

impl<T> HeapRanges<T> {
    fn set(&mut self, slot: u32, range: Option<(T, u64, u64)>) {
        let slot = slot as usize;
        if range.is_none() && slot >= self.0.len() {
            return;
        }
        if slot >= self.0.len() {
            self.0.resize_with(slot + 1, || None);
        }
        self.0[slot] = range;
    }

    /// Forgets the slots of one of `parts` parts
    /// (`HostHeap::buffer_slots_of`).
    fn forget_part(&mut self, part: u32, parts: u32) {
        self.0.iter_mut().skip(part as usize).step_by(parts as usize).for_each(|r| *r = None);
    }

    fn ranges(&self) -> impl Iterator<Item = &(T, u64, u64)> {
        self.0.iter().flatten()
    }
}

#[cfg(test)]
mod heap_range_tests {
    use super::{HEAP_ROUND, HeapRanges};

    /// Round by round every slot is looked at again once, whatever was
    /// written between, and what a slot holds is what was found last.
    #[test]
    fn every_slot_is_looked_at_again_in_a_round() {
        const SLOTS: u32 = 1000;
        let mut ranges = HeapRanges(Vec::new());
        ranges.set(7, None);
        assert_eq!(ranges.ranges().count(), 0);
        for slot in (0..SLOTS).step_by(3) {
            ranges.set(slot, Some(((), 0, 1)));
        }
        let parts = HEAP_ROUND as u32;
        for pass in 1..=HEAP_ROUND {
            let part = (pass % HEAP_ROUND) as u32;
            ranges.forget_part(part, parts);
            for slot in (0..SLOTS).step_by(3).filter(|slot| slot % parts == part) {
                assert!(ranges.0[slot as usize].is_none(), "slot {slot} not forgotten");
                ranges.set(slot, Some(((), pass, pass)));
            }
            assert_eq!(ranges.ranges().count(), SLOTS.div_ceil(3) as usize);
        }
        assert!(ranges.ranges().all(|r| r.1 != 0), "a slot not looked at in a round");
        ranges.set(3, None);
        assert_eq!(ranges.ranges().count(), SLOTS.div_ceil(3) as usize - 1);
    }

    /// The spans of 4,400 copies from the ranges of 72,000 slots, as a pass
    /// makes them, by slot and from the table they were in. Run with
    /// `--ignored --nocapture`.
    #[test]
    #[ignore]
    fn spans_of_a_pass() {
        use std::collections::HashMap;
        use std::sync::Arc;
        let copies: Vec<Arc<u64>> = (0..4400).map(Arc::new).collect();
        let (mut table, mut slots) = (HashMap::new(), HeapRanges(Vec::new()));
        for slot in 0..72_000u32 {
            let copy = &copies[slot as usize * 7919 % 4400];
            table.insert(slot, (copy.clone(), u64::from(slot), u64::from(slot) + 64));
            slots.set(slot, Some((copy.clone(), u64::from(slot), u64::from(slot) + 64)));
        }
        fn join<S: std::hash::BuildHasher + Default>(ranges: &mut dyn Iterator<Item = &(Arc<u64>, u64, u64)>) -> usize {
            let mut spans: HashMap<usize, (Arc<u64>, u64, u64), S> = HashMap::default();
            for (copy, from, to) in ranges {
                let span = spans.entry(Arc::as_ptr(copy) as usize).or_insert_with(|| (copy.clone(), *from, *to));
                span.1 = span.1.min(*from);
                span.2 = span.2.max(*to);
            }
            spans.len()
        }
        let best = |f: &mut dyn FnMut() -> usize| {
            (0..30)
                .map(|_| {
                    let t = std::time::Instant::now();
                    assert_eq!(f(), 4400);
                    t.elapsed().as_secs_f64() * 1e3
                })
                .fold(f64::MAX, f64::min)
        };
        println!(
            "{:.2} ms from the table, {:.2} ms by slot",
            best(&mut || join::<std::hash::RandomState>(&mut table.values())),
            best(&mut || join::<std::hash::BuildHasherDefault<crate::host::AddressHash>>(&mut slots.ranges())),
        );
    }
}

/// Textures brought up to date for shaders that pick them by index
/// ([`State::heap_textures`]), the bytes of their memory, and the slots
/// still waiting.
pub(crate) static HEAP_TEXTURES: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_TEXTURE_BYTES: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_TEXTURES_WAITING: AtomicU64 = AtomicU64::new(0);
/// Passes that made no texture because the card had no room
/// (`crate::resource::room`), for the memory line.
pub(crate) static HEAP_TEXTURES_FULL: AtomicU64 = AtomicU64::new(0);

/// Frames after a whole upload of a texture picked by index at which its
/// memory is looked at again, each counted from the look before.
const RECHECK_FRAMES: [u64; 5] = [4, 12, 40, 120, 400];

fn next_texture_recheck(unchanged_looks: u8, changed_in_place: bool) -> Option<(u8, u64)> {
    let next = usize::from(unchanged_looks) + 1;
    if let Some(&wait) = RECHECK_FRAMES.get(next) {
        Some((next as u8, wait))
    } else {
        changed_in_place.then_some((unchanged_looks, RECHECK_FRAMES[RECHECK_FRAMES.len() - 1]))
    }
}

/// Looks at uploaded textures picked by index that found the memory as it
/// was, and that found it changed (uploaded again), since the start.
pub(crate) static HEAP_TEXTURES_RECHECKED: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// Uploads of textures already on the card made while it had no room for
/// new ones, since the start.
pub(crate) static HEAP_TEXTURES_REUPLOADED_FULL: AtomicU64 = AtomicU64::new(0);

/// Whether a pass over the textures picked by index on a full card holds
/// back the slots that need a new host copy (`VICTORY_FULL_CARD_PASS=0`:
/// no, as before: they stay due, each pass looks at the same ones again
/// and stops at the 257th). Held back, such a slot is looked at again
/// after about four seconds or as soon as the card has room, and the pass
/// goes on to the slots behind it: the ones whose host copy exists and
/// only wants bringing up to date, and the ones whose memory went (letting
/// their host copies go is what makes room). What is uploaded while the
/// card has room is the same either way.
fn full_card_pass() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_FULL_CARD_PASS").is_none_or(|v| v != "0"))
}

/// Whether a texture that has its host copy is still brought up to date
/// while the card has no room for new ones (`VICTORY_REUPLOAD_WHEN_FULL=0`:
/// no).
fn reupload_when_full() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_REUPLOAD_WHEN_FULL").is_none_or(|v| v != "0"))
}

/// Whether textures picked by index are looked at again after their upload
/// (`VICTORY_HEAP_RECHECK=0`: no).
fn heap_recheck() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_HEAP_RECHECK").is_none_or(|v| v != "0"))
}

/// The most uploads a pass over the textures picked by index starts
/// (`VICTORY_TEXTURE_STAGE_COUNT`; 0, the default: no count, bytes and time
/// alone bound a pass, as before). The bytes and the time did not bound one
/// case: 2,163 slots waiting for the memory the card had no room for were
/// all taken by the first pass that found room, and that pass held a frame
/// for 648 ms (one percent low 1.9 fps). A count of eight spreads them over
/// the frames behind, each pass starting where the one before it stopped:
/// the slots it leaves stay due, in the queue's order, for the next pass
/// (the one early in the next frame, or the frame's own). A bake draw reads
/// its inputs at once and cannot retry, so a bake's pass is never counted.
fn stage_count_per_pass() -> u64 {
    static ASKED: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| {
        std::env::var("VICTORY_TEXTURE_STAGE_COUNT")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(0)
    })
}
/// Times a placed texture's slot was passed over because its memory is not
/// mapped.
pub(crate) static HEAP_TEXTURES_SAME: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_TEXTURES_AWAY: AtomicU64 = AtomicU64::new(0);
/// Slots the pass found up to date already: their texture is uploaded by
/// the draws that read it through a table (it has a staging buffer).
pub(crate) static HEAP_TEXTURES_TABLED: AtomicU64 = AtomicU64::new(0);
/// The queue of textures picked by index at the last pass
/// (`TextureQueue::census`): slots in it, due, waiting for their memory,
/// uploaded in part, and the frames the oldest due one has waited.
pub(crate) static HEAP_TEXTURES_QUEUE: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
/// Since the start: looks at a slot uploaded in part that found no more of
/// its memory mapped; uploads of textures not all mapped; and of those,
/// the ones whose first page was not there (asked by the first page alone,
/// as before, they counted as not there at all).
pub(crate) static HEAP_TEXTURES_PARTLY: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// Since the start: passes a count held back (`VICTORY_TEXTURE_STAGE_COUNT`),
/// and the due slots they left for the passes behind them.
pub(crate) static HEAP_TEXTURES_LIMITED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// The last pass under a count: the uploads it started, and the due slots it
/// left for the next pass.
pub(crate) static HEAP_TEXTURES_PASS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static DROPPED: AtomicU64 = AtomicU64::new(0);

/// Marks the last traced draw as not run on the host.
#[cfg(feature = "diagnostics")]
fn dropped(pipeline: usize) {
    crate::pipeline::note_drop(pipeline as This);
    if let Some(last) = FRAME.lock().unwrap_or_else(|e| e.into_inner()).last_mut() {
        last.push_str(" DROPPED");
    }
}

/// Dispatches run on the host so far.
static DISPATCHED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn dispatched() -> u64 {
    DISPATCHED.load(Ordering::Relaxed)
}

/// Since the start: a table's constant view given on the title memory's host
/// copy, and one filled into upload memory as before (the second of the two,
/// [`direct_constant`]).
pub(crate) static CONSTANT_VIEWS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Since the start: the bytes (rounded up to 256) the views given on the
/// host copy would have been copied by.
static CONSTANT_BYTES: AtomicU64 = AtomicU64::new(0);

/// Since the last line: table constant views a direct binding refused, by
/// the reason in [`CONSTANT_REFUSED_WHY`]. Those take the copy path (unless
/// upload memory ran out), so they are why a view was filled.
static CONSTANT_REFUSED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// The reasons in [`CONSTANT_REFUSED`], in order.
const CONSTANT_REFUSED_WHY: [&str; 4] = [
    "size 0 or over 64 KiB",
    "no host copy of the memory",
    "not 256-byte aligned in the copy",
    "the copy ends before the rounded size",
];

/// Whether a table's constant view is bound on the host copy of the title
/// memory it names, the range refreshed before the list runs, rather than
/// copied into upload memory at submission (`VICTORY_DIRECT_CONSTANTS=1`;
/// off by default: every view is filled as before).
///
/// A fill reads the constants out of title memory on the CPU when the list
/// is submitted, so it reads what the title wrote before, not what shaders
/// queued before the draw wrote (`fill_ahead` saw fills read bytes a flight
/// then changed), and it waits for the card where that happened. Bound on
/// the copy, the view reads what the copy holds when the draw runs: the
/// title's bytes (the range is refreshed before the list runs) and what
/// shaders queued before it wrote, in the queue's order, with nothing to
/// wait for.
/// Whether the window's tables made afresh are counted by what made them
/// so, and by whether their slots lie within the host heap
/// (`VICTORY_TABLE_WHY=1`; off: nothing of it is read).
fn table_why() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_TABLE_WHY"))
}

/// Tables made afresh this window by what made them so and whether the
/// title's slots lie within the host heap ([`tables_why`]): no constant
/// buffer within and beyond, then a constant buffer within and beyond.
static FRESH_WHY: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// The tables made afresh this window whose title slots lie beyond what the
/// host heap mirrors, by where: below 868,728 (what it mirrors with
/// `VICTORY_DYNAMIC_FLOOR=131072`), below 1,000,000 (the most a view heap
/// holds here), at or past that, and of none of its heaps.
static FRESH_BEYOND: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// The addresses of the tables made afresh this window.
static TABLE_PLACES: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<u64>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashSet::new()));
/// The tables holding a constant buffer made afresh this window by what
/// they hold without them: (title heap, slots, hash of the other slots).
static TABLE_CONTENT: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<(usize, u32, u64), u32>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));
/// Of those: like one made before in the window, and unlike any.
static TABLE_CONTENT_SAME: AtomicU64 = AtomicU64::new(0);
static TABLE_CONTENT_NEW: AtomicU64 = AtomicU64::new(0);

/// Counts a table made afresh for [`tables_line`] (`VICTORY_TABLE_WHY=1`).
fn tables_why(
    table: u64,
    n: u32,
    own_count: u32,
    title_first: Option<u32>,
    constants: bool,
    title_heap: usize,
) {
    let beyond = |bound: u32| title_first.is_none_or(|first| first + own_count > bound);
    FRESH_WHY[usize::from(constants) * 2 + usize::from(beyond(u32::MAX))].fetch_add(1, Ordering::Relaxed);
    let place = if title_first.is_none() {
        3
    } else if beyond(1_000_000) {
        2
    } else if beyond(868_728) {
        1
    } else {
        0
    };
    FRESH_BEYOND[place].fetch_add(1, Ordering::Relaxed);
    TABLE_PLACES.lock().unwrap_or_else(|e| e.into_inner()).insert(table);
    if !constants {
        return;
    }
    // What the table is without its constant buffers: read as root SRVs they
    // would leave exactly this, and a table like it made this window could
    // be bound as it is.
    let mut h = RecordHash::default();
    for k in 0..n {
        let at = table + u64::from(k) * 32;
        if matches!(crate::descriptor::view(at), Some(View::Constant(..))) {
            continue;
        }
        // SAFETY: a descriptor slot in title memory.
        let [a, b, c] = unsafe { (at as *const [u32; 3]).read_unaligned() };
        h.add([k, a, b]);
        h.add([c, 0, 0]);
    }
    let mut seen = TABLE_CONTENT.lock().unwrap_or_else(|e| e.into_inner());
    if seen.insert((title_heap, n, h.0), 0).is_some() {
        TABLE_CONTENT_NEW.fetch_add(1, Ordering::Relaxed);
    } else {
        TABLE_CONTENT_SAME.fetch_add(1, Ordering::Relaxed);
    }
}

/// Whether the host goes with the promotion: a table whose constant buffers
/// every stage reads as root SRVs is not copied for them
/// (`VICTORY_TABLE_CBV_SRV=1`). Off, the tables are copied as without the
/// promotion (the copies' constant slots read by no stage), which is the
/// other side of the A/B (`VICTORY_AB=<s>,VICTORY_TABLE_INPLACE`).
fn table_inplace() -> bool {
    // A/B-able in one run: the bit once, then a load.
    static BIT: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    if let Some(bit) = *BIT.get_or_init(|| crate::ab::bit("VICTORY_TABLE_INPLACE")) {
        return crate::ab::on(bit);
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_TABLE_INPLACE").is_none_or(|v| v != "0"))
}

/// Tables with a constant buffer that a draw read where the title has them,
/// their constant buffers bound as root SRVs (`table_inplace`): the window's.
static TABLES_INPLACE_CBV: AtomicU64 = AtomicU64::new(0);
/// Tables made afresh with a constant buffer's slot left null: beyond the
/// host heap (`table_inplace`).
static TABLES_FRESH_SKIPPED: AtomicU64 = AtomicU64::new(0);

/// What the slots of tables hold ([`slot_of`]): a constant buffer, textures
/// and buffers by kind of access, samplers, others, slots with nothing, and
/// a constant buffer left null (read as a root SRV).
const SLOT_CONST: usize = 0;
const SLOT_TEX_SRV: usize = 1;
const SLOT_BUF_SRV: usize = 2;
const SLOT_TEX_UAV: usize = 3;
const SLOT_BUF_UAV: usize = 4;
const SLOT_SAMPLER: usize = 5;
const SLOT_OTHER: usize = 6;
const SLOT_NOTHING: usize = 7;
const SLOT_CONST_SKIPPED: usize = 8;
const SLOT_KINDS: usize = 9;
const SLOT_NAMES: [&str; SLOT_KINDS] = [
    "const", "tex SRV", "buf SRV", "tex UAV", "buf UAV", "sampler", "other", "nothing", "const skipped",
];

fn slot_of(kind: Option<ResourceType>, texture: bool) -> usize {
    match kind {
        Some(ResourceType::Cbv) => SLOT_CONST,
        Some(ResourceType::Srv) if texture => SLOT_TEX_SRV,
        Some(ResourceType::Srv) => SLOT_BUF_SRV,
        Some(ResourceType::Uav) if texture => SLOT_TEX_UAV,
        Some(ResourceType::Uav) => SLOT_BUF_UAV,
        Some(ResourceType::Sampler) => SLOT_SAMPLER,
        Some(_) => SLOT_OTHER,
        None => SLOT_OTHER,
    }
}

/// The window's table slots by what they hold: made afresh in dynamic slots,
/// read where the title has them (`table_entry`), and read again from a copy
/// the list made before.
static SLOTS_FRESH: [AtomicU64; SLOT_KINDS] = [const { AtomicU64::new(0) }; SLOT_KINDS];
static SLOTS_INPLACE: [AtomicU64; SLOT_KINDS] = [const { AtomicU64::new(0) }; SLOT_KINDS];
static SLOTS_KNOWN: [AtomicU64; SLOT_KINDS] = [const { AtomicU64::new(0) }; SLOT_KINDS];

enum Slots {
    Fresh,
    InPlace,
    Known,
}

fn slot_count(at: Slots, kind: Option<ResourceType>, texture: bool) {
    let counts = match at {
        Slots::Fresh => &SLOTS_FRESH,
        Slots::InPlace => &SLOTS_INPLACE,
        Slots::Known => &SLOTS_KNOWN,
    };
    counts[slot_of(kind, texture)].fetch_add(1, Ordering::Relaxed);
}

/// Bytes left zero past a table's constant buffer read as a root SRV
/// ([`table_constant`]): a load past the buffer's end reads 0 there, as it
/// does through a descriptor. A root SRV is not bounded, so without this it
/// would read what lies after the bytes in the scratch.
const CONSTANT_TAIL: u64 = 128;

/// Root SRVs bound to table constant buffers this window (`tables_line`).
static PROMOTED_ROOTS: AtomicU64 = AtomicU64::new(0);

/// The GPU address a table's constant buffer of `size` bytes at title
/// address `address` is read at as a root SRV (`VICTORY_TABLE_CBV_SRV=1`).
/// The bytes go where a table slot's copy of them goes ([`HostList`]'s
/// scratch, filled when the list is submitted: the title's as of then, as a
/// fill's are), with [`CONSTANT_TAIL`] bytes zeroed past them. `None`: no
/// scratch (as a table's copy is refused then).
fn table_constant(list: &HostList, address: u64, size: u32) -> Option<u64> {
    let size = u64::from(size);
    let held = HostList::scratch_rounded(size + CONSTANT_TAIL);
    // The buffer is the list's to hold (its scratch), as long as the list's.
    let (_buffer, gpu, to) = list.scratch_held(size + CONSTANT_TAIL)?;
    // SAFETY: the list's scratch, this allocation's, to write now: the card
    // reads it only once the list is submitted, after the fill below.
    unsafe { std::ptr::write_bytes(to.add(size as usize), 0, (held - size) as usize) };
    list.defer_fill(to, address as *const u8, size as usize);
    PROMOTED_ROOTS.fetch_add(1, Ordering::Relaxed);
    Some(gpu)
}

fn direct_constants() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_DIRECT_CONSTANTS").is_some_and(|v| v == "1"))
}

/// The host copy and the GPU address a table's constant view of `size` bytes
/// at title address `address` reads there, with the range refreshed before
/// the list runs; `None`: it is filled as before ([`direct_constants`]).
fn direct_constant(list: &HostList, address: u64, size: u32) -> Option<(std::sync::Arc<crate::shadow::Shadow>, u64)> {
    fn refused(why: usize) -> Option<(std::sync::Arc<crate::shadow::Shadow>, u64)> {
        CONSTANT_REFUSED[why].fetch_add(1, Ordering::Relaxed);
        None
    }
    if !direct_constants() {
        return None;
    }
    if size == 0 || size > 1 << 16 {
        return refused(0);
    }
    let Some(shadow) = crate::shadow::find(address, u64::from(size)) else {
        return refused(1);
    };
    let gpu = shadow.gpu(address);
    // What `constant_bytes` makes of it: the card's view must end in the copy.
    let rounded = u64::from(size.next_multiple_of(256));
    if !gpu.is_multiple_of(256) {
        return refused(2);
    }
    if shadow.left(address) < rounded {
        return refused(3);
    }
    shadow.refresh(list, address, rounded);
    CONSTANT_VIEWS[0].fetch_add(1, Ordering::Relaxed);
    CONSTANT_BYTES.fetch_add(rounded, Ordering::Relaxed);
    Some((shadow, gpu))
}

/// For the frame-rate line: what [`direct_constant`] did since the last one
/// (`VICTORY_DIRECT_CONSTANTS=1`).
pub(crate) fn constants_line(frames: f64) {
    if !direct_constants() {
        return;
    }
    static SEEN: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
    let now = [
        CONSTANT_VIEWS[0].load(Ordering::Relaxed),
        CONSTANT_VIEWS[1].load(Ordering::Relaxed),
        CONSTANT_BYTES.load(Ordering::Relaxed),
    ];
    let [direct, filled, bytes] = [0, 1, 2].map(|i| now[i] - SEEN[i].swap(now[i], Ordering::Relaxed));
    let refused: Vec<u64> = CONSTANT_REFUSED.iter().map(|r| r.swap(0, Ordering::Relaxed)).collect();
    if direct + filled == 0 && refused.iter().all(|&n| n == 0) {
        return;
    }
    let why = refused.iter().any(|&n| n > 0).then(|| {
        CONSTANT_REFUSED_WHY
            .iter()
            .zip(&refused)
            .filter(|(_, n)| **n > 0)
            .map(|(why, n)| format!("{n} {why}"))
            .collect::<Vec<_>>()
            .join(", ")
    });
    tracing::info!(
        "table constant views per frame (VICTORY_DIRECT_CONSTANTS=1): {:.0} given on the title memory's host copy ({:.1} KB not \
         copied, no fill step), {:.0} filled into upload memory{}; since the start: {} given, {} filled, {:.1} KB not copied",
        direct as f64 / frames,
        bytes as f64 / 1024.0 / frames,
        filled as f64 / frames,
        why.map_or_else(String::new, |why| format!(" (refused: {why})")),
        now[0],
        now[1],
        now[2] as f64 / 1024.0,
    );
}

/// What a render target or depth view of the host is made from: the host
/// texture, and [`crate::descriptor::RtvRecord::key`].
type TargetKey = (usize, (usize, [u32; 7]));

/// The host address of a root view: its buffer's host copy, or for a
/// constant buffer not 256-byte aligned there (the console needs 16) a
/// copy in upload memory.
/// shortcut: a root view has no size; constant buffers are taken as 64 KiB
/// (cut at their buffer's end), other views as all that is left of their
/// buffer. (They were taken as 1 MiB: 1,452 of the 2,021 mesh vertex
/// streams of a cutscene frame reach further, and what lay past the first
/// megabyte was never brought up to date - meshes without bodies, exploded
/// triangles. `VICTORY_ROOT_VIEW_MB` sets a limit again.)
fn root_view(list: &HostList, address: u64, srv: bool) -> Option<u64> {
    static LIMIT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let limit = *LIMIT.get_or_init(|| {
        std::env::var("VICTORY_ROOT_VIEW_MB")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .map_or(u64::MAX, |mb| mb << 20)
    });
    let shadow = crate::shadow::find(address, 1)?;
    let len = shadow
        .left(address)
        .min(if srv { limit } else { 1 << 16 });
    let gpu = shadow.gpu(address);
    if srv || gpu % 256 == 0 {
        shadow.refresh(list, address, len);
        #[cfg(feature = "diagnostics")]
        crate::book::root(gpu, len);
        return Some(gpu);
    }
    list.fill_scratch(address as *const u8, len)
}

macro_rules! once {
    ($($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!($($arg)*));
    }};
}

fn set(roots: &mut Vec<Root>, slot: u32, root: Root) {
    let slot = slot as usize;
    if roots.len() <= slot {
        roots.resize(slot + 1, Root::None);
    }
    roots[slot] = root;
}

/// The pass over the buffer views of `heap` that shaders pick by index
/// ([`State::heap_buffers`]): their host slots are made, and the host copies
/// they show are to be refreshed.
fn heap_buffer_pass(heap: &crate::descriptor::Heap, host: &crate::descriptor::host::HostHeap, frame: u64) -> Vec<crate::host::aside::Refresh> {
    let started = std::time::Instant::now();
    // Per host heap: the host copy and range each slot's buffer view
    // reads, kept from pass to pass. Only the slots written since the
    // last pass are looked at again (83,000 slots a pass otherwise, 0.1 s
    // at best); all of them every 16 passes, because a view of a
    // released resource goes stale without a write, and a slot written
    // before its memory had a host copy is only made then.
    let mut kept = host.buffer_sweep.lock().unwrap_or_else(|e| e.into_inner());
    let BufferSweep { passes, ranges, unwatched } = &mut *kept;
    let changed = host.buffer_changes();
    let all = *passes == 0 || (*passes % HEAP_ROUND == 0 && !heap_spread());
    let slots = if all {
        ranges.0.clear();
        host.buffer_slots()
    } else if heap_spread() {
        // The written ones, and this pass's part of the others.
        let (part, parts) = ((*passes % HEAP_ROUND) as u32, HEAP_ROUND as u32);
        ranges.forget_part(part, parts);
        let mut slots = host.buffer_slots_of(part, parts);
        slots.extend(changed);
        slots
    } else {
        changed
    };
    *passes += 1;
    // Whether the device was there before the pass: a view that removes
    // it is named below.
    static GONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let alive = !GONE.load(Ordering::Relaxed) && crate::descriptor::host::device_removed().is_none();
    let mut unordered = Vec::new();
    /// The title's heap, for the threads that look.
    struct Shared<'a>(&'a crate::descriptor::Heap);
    // SAFETY: a heap is free-threaded (its methods are called by any thread of
    // the title's), and it lives until all of them have looked.
    unsafe impl Sync for Shared<'_> {}
    impl Shared<'_> {
        fn handle(&self, index: u32) -> Option<u64> {
            self.0.handle(index)
        }
    }
    let heap = Shared(heap);
    // What a slot of the title's shows: its copy and range, and whether it is
    // an unordered view.
    let look = |index: u32| {
        // A draw's table's: the draw brings what it reads up to date.
        if host.copied_tabled(index, frame) {
            return None;
        }
        let view = host.mirror(index, heap.handle(index)?, true)?;
        // The copy the slot shows (`buffer_copy`), not the one the
        // view's range alone would find.
        let (shadow, address, len) = crate::descriptor::host::buffer_copy(&view)?;
        #[cfg(feature = "diagnostics")]
        if host.shows(index, &shadow.buffer) == Some(false) {
            HEAP_VIEWS_ELSEWHERE.fetch_add(1, Ordering::Relaxed);
        }
        let written = crate::picked::on() && view_kind(&view) == Some(ResourceType::Uav);
        Some(((shadow, address, address + len), written))
    };
    // Some slots at a time, on several threads.
    const AT_A_TIME: usize = 256;
    let parts: Vec<&[u32]> = slots.chunks(AT_A_TIME).collect();
    let found: Vec<std::sync::OnceLock<Vec<_>>> = parts.iter().map(|_| Default::default()).collect();
    crate::land::each_view(false, parts.len(), &|n| {
        let looked: Vec<_> = parts[n].iter().map(|&index| (index, look(index))).collect();
        // (After each piece while the device lives: a cheap query.)
        if alive
            && let Some(why) = crate::descriptor::host::device_removed()
            && !GONE.swap(true, Ordering::Relaxed)
        {
            let last: Vec<String> = parts[n]
                .iter()
                .filter_map(|&i| crate::descriptor::view(heap.handle(i)?).map(|v| format!("{i}: {v:?}")))
                .map(|s| s.chars().take(200).collect())
                .collect();
            tracing::error!(why, "the host device went while buffer views of the heap were made; perhaps one of: {last:#?}");
            crate::host::log_removal_context();
        }
        let _ = found[n].set(looked);
    });
    for (index, shows) in found.into_iter().filter_map(std::sync::OnceLock::into_inner).flatten() {
        let range = shows.map(|(range, written)| {
            if written {
                unordered.push(range.clone());
            }
            range
        });
        ranges.set(index, range);
    }
    if crate::picked::on() {
        crate::picked::shown(unordered, all);
    }
    #[cfg(feature = "diagnostics")]
    let looked = std::time::Instant::now();
    // Per host copy, the span its picked views cover.
    let mut spans: crate::host::ByCopy<(std::sync::Arc<crate::shadow::Shadow>, u64, u64)> = Default::default();
    let mut views = 0u32;
    for (shadow, from, to) in ranges.ranges() {
        views += 1;
        let key = std::sync::Arc::as_ptr(shadow) as usize;
        let span = spans.entry(key).or_insert_with(|| (shadow.clone(), *from, *to));
        span.1 = span.1.min(*from);
        span.2 = span.2.max(*to);
    }
    let bytes: u64 = spans.values().map(|s| s.2 - s.1).sum();
    // Memory that is not write-watched is copied whole by every refresh.
    // It was once refreshed only every 120 frames (unmapped pages read
    // one by one cost 14 GB a frame in run 11, before they were
    // remembered): streamed geometry then drew from stale buffers, and
    // the garbage ended runs (the card stopped answering 14-90 frames
    // into the opening cutscene; with every frame it ran on). The pass
    // costs some 30 ms a frame this way.
    static EVERY: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let every = *EVERY.get_or_init(|| {
        std::env::var("VICTORY_UNWATCHED_FRAMES").ok().and_then(|v| v.parse().ok()).unwrap_or(1)
    });
    let mut found = Vec::with_capacity(spans.len());
    let mut next_unwatched = std::collections::HashMap::new();
    for (shadow, from, to) in spans.values() {
        if every > 1 && shadow.unwatched() {
            let id = shadow.id();
            if let Some(&(last, low, high)) = unwatched.get(&id)
                && frame >= last && frame - last < every && low <= *from && *to <= high
            {
                next_unwatched.insert(id, (last, low, high));
                continue;
            }
            next_unwatched.insert(id, (frame, *from, *to));
        }
        found.push((shadow.clone(), *from, (*to).min(*from + shadow.left(*from))));
    }
    *unwatched = next_unwatched;
    drop(kept);
    #[cfg(feature = "diagnostics")]
    let refreshed = std::time::Instant::now();
    crate::watch::look_at_holes();
    #[cfg(feature = "diagnostics")]
    for (sum, time) in HEAP_SPLIT.iter().zip([looked - started, refreshed - looked]) {
        sum.fetch_add(time.as_nanos() as u64, Ordering::Relaxed);
    }
    static LOGGED: AtomicU64 = AtomicU64::new(0);
    // The first pass and every growth of the set by half.
    let seen = LOGGED.load(Ordering::Relaxed);
    if u64::from(views) > seen + seen / 2 {
        LOGGED.store(u64::from(views), Ordering::Relaxed);
        tracing::info!(
            slots = slots.len(),
            views,
            copies = spans.len(),
            mb = bytes >> 20,
            ms = started.elapsed().as_millis(),
            "buffer views of the heap made ready for shaders that pick them by index"
        );
    }
    found
}

impl State {
    pub(crate) fn reset(&mut self, pipeline: This) {
        *self = State::default();
        self.pipeline = pipeline as usize;
    }

    /// The title's topology; console-only ones become host lists (see
    /// [`crate::primitive`]).
    pub(crate) fn set_topology(&mut self, list: &HostList, topology: u32) {
        self.topology = topology;
        self.topology_set = true;
        let host = match topology {
            RECTANGLES => 4,
            TRIANGLE_FAN | LINE_LOOP | QUADS | QUAD_STRIP => {
                once!(topology, "console topology drawn as a triangle list");
                4
            }
            t => t,
        };
        // SAFETY: an open list.
        unsafe {
            list.list
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY(host as i32))
        };
    }

    pub(crate) fn set_pipeline(&mut self, pipeline: This) {
        self.pipeline = pipeline as usize;
    }

    pub(crate) fn set_heaps(&mut self, heaps: &[This]) {
        self.heaps = [0; 2];
        for &h in heaps {
            if !h.is_null() {
                let samplers = crate::descriptor::heap(h).samplers();
                self.heaps[usize::from(samplers)] = h as usize;
            }
        }
    }

    fn roots(&mut self, compute: bool) -> &mut Vec<Root> {
        if compute {
            &mut self.compute
        } else {
            &mut self.graphics
        }
    }

    pub(crate) fn set_table(&mut self, compute: bool, slot: u32, handle: u64) {
        set(self.roots(compute), slot, Root::Table(handle));
    }

    pub(crate) fn set_view(&mut self, compute: bool, slot: u32, address: u64) {
        set(self.roots(compute), slot, Root::View(address));
    }

    pub(crate) fn set_constants(&mut self, compute: bool, slot: u32, values: &[u32], offset: u32) {
        let roots = self.roots(compute);
        let s = slot as usize;
        if !matches!(roots.get(s), Some(Root::Constants(_))) {
            set(roots, slot, Root::Constants(Vec::new()));
        }
        if let Root::Constants(c) = &mut roots[s] {
            let end = offset as usize + values.len();
            if c.len() < end {
                c.resize(end, 0);
            }
            c[offset as usize..end].copy_from_slice(values);
        }
    }

    pub(crate) fn set_vertex_buffers(&mut self, start: u32, views: &[VertexView]) {
        for (i, v) in views.iter().enumerate() {
            if let Some(slot) = self.vertex.get_mut(start as usize + i) {
                *slot = *v;
            }
        }
    }

    pub(crate) fn clear_vertex_buffers(&mut self, start: u32, count: u32) {
        for slot in self.vertex.iter_mut().skip(start as usize).take(count as usize) {
            *slot = VertexView::default();
        }
    }

    pub(crate) fn set_index_buffer(&mut self, view: Option<&IndexView>) {
        self.index = view.copied().unwrap_or_default();
    }

    /// Render targets and depth, set on the host list at once, unless it has
    /// the same ones already: the title sets the same targets again and
    /// again, each time a host view per target and a call of the driver
    /// (25,662 times in a frame of another fork). `VICTORY_BIND_CACHE=0`
    /// sets them every time.
    pub(crate) fn set_targets(&mut self, list: &HostList, handles: &[u64], depth: u64) {
        let Some(host) = crate::host::host() else {
            return;
        };
        self.target_handles.clear();
        self.target_handles.extend_from_slice(handles);
        self.depth_handle = depth;
        self.targets_set = true;
        self.targets.clear();
        let mut views = Vec::with_capacity(handles.len());
        let mut keys = Vec::with_capacity(handles.len());
        for &h in handles {
            let Some(record) = crate::descriptor::rtv_record(h) else {
                once!(
                    handle = format_args!("{h:#x}"),
                    "render target without a recorded view"
                );
                continue;
            };
            let Some(texture) = crate::resource::host_resource(record.resource) else {
                // A typed null view (or a target without a host copy) still
                // takes its slot: left out, the next live target would move
                // into it and the pixel shader's outputs reach the wrong
                // targets.
                // shortcut: a view without a description or a format has no
                // null view to stand for it and is left out, as before.
                let null = record
                    .desc()
                    .filter(|d| d.Format.0 != 0 && d.ViewDimension.0 != 0);
                if let Some(desc) = null {
                    views.push((None, Some(desc)));
                    keys.push((0, record.key()));
                }
                continue;
            };
            self.targets.push(record.resource as usize);
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(record.resource);
            views.push((Some(texture), record.desc()));
            keys.push((texture.as_raw() as usize, record.key()));
        }
        self.depth = 0;
        self.depth_state = DEPTH_WRITE;
        let dsv = crate::descriptor::dsv_record(depth).and_then(|record| {
            let texture = crate::resource::host_resource(record.resource)?;
            self.depth = record.resource as usize;
            self.depth_state = depth_state(texture, record.depth_desc().as_ref());
            if crate::resource::depth_and_unordered(record.resource) {
                crate::resource::DEPTH_UNORDERED[1].fetch_add(1, Ordering::Relaxed);
            }
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(record.resource);
            Some((texture, record))
        });
        // Whether a bake of the title's draws into these targets
        // (`is_bake_draw`): the test reads the title's texture kinds, so it
        // is made once here, where the targets change, and not by every
        // draw of the list. The same test, on the same `targets` and
        // `depth` it reads now, and before the bind cache gives up below.
        self.bake_targets = self.depth == 0
            && self.targets.len() >= 4
            && self
                .targets
                .first()
                .and_then(|&t| crate::resource::texture_kind(t as This))
                .is_some_and(|(w, h, _)| w >= 512 && w == u64::from(h));
        let now = (keys, dsv.as_ref().map(|(texture, record)| (texture.as_raw() as usize, record.key())));
        static CACHE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *CACHE.get_or_init(|| std::env::var("VICTORY_BIND_CACHE").map_or(true, |v| v != "0"))
            && self.host_targets.as_ref() == Some(&now)
        {
            return;
        }
        self.host_targets = Some(now);
        let rtvs: Vec<_> = views.iter().map(|(texture, desc)| host.rtv(*texture, desc.as_ref())).collect();
        let dsv = dsv.map(|(texture, record)| host.dsv(texture, record.depth_desc().as_ref()));
        // SAFETY: an open list; the views were just made.
        unsafe {
            list.list.OMSetRenderTargets(
                rtvs.len() as u32,
                (!rtvs.is_empty()).then_some(rtvs.as_ptr()),
                false,
                dsv.as_ref().map(std::ptr::from_ref),
            )
        };
    }

    /// Viewports, scissors, the blend factor and the stencil reference: set
    /// on the host list at once, and kept for [`State::replay`].
    pub(crate) fn set_viewports(&mut self, list: &HostList, viewports: &[D3D12_VIEWPORT]) {
        #[cfg(feature = "diagnostics")]
        if let Some(v) = viewports.first() {
            crate::host::spans::viewport(v.Width as u32, v.Height as u32);
        }
        self.viewports.clear();
        self.viewports.extend_from_slice(viewports);
        crate::draw::viewports(list, viewports);
    }

    pub(crate) fn set_scissors(&mut self, list: &HostList, rects: &[RECT]) {
        self.scissors.clear();
        self.scissors.extend_from_slice(rects);
        if scissor_test() {
            // The experiment: every rectangle the title sets is widened to
            // the largest target there is, so nothing is cut by one. What
            // the listing shows (`op_text`) stays the title's own.
            let full = RECT {
                left: 0,
                top: 0,
                right: 16384,
                bottom: 16384,
            };
            crate::draw::scissors(list, &vec![full; rects.len()]);
            return;
        }
        crate::draw::scissors(list, rects);
    }

    pub(crate) fn set_blend_factor(&mut self, list: &HostList, factor: Option<&[f32; 4]>) {
        self.blend = factor.copied();
        crate::draw::blend_factor(list, factor);
    }

    pub(crate) fn set_stencil_ref(&mut self, list: &HostList, reference: u32) {
        self.stencil = Some(reference);
        crate::draw::stencil_ref(list, reference);
    }

    pub(crate) fn set_depth_bounds(&mut self, list: &HostList, min: f32, max: f32) {
        self.depth_bounds = Some([min, max]);
        crate::draw::depth_bounds(list, min, max);
    }

    /// `list` is a new host list that continues the title's list (it was
    /// cut at a wait for a memory value, `crate::list::cut`): a new host
    /// list has nothing set, so what the title set so far is set again.
    /// The pipeline, the root signatures and the heaps are set by the next
    /// draw or dispatch (`bind`, which is told here that the host list has
    /// none); root arguments, vertex and index buffers are set by every
    /// draw anyway (or, with `VICTORY_VERT_SET=1`, by the first draw that
    /// finds the list's binding other than its own). The dynamic descriptor
    /// slots and the tables made in them stay: the parts before the cut have
    /// not run yet, and they are given back when the title's list is reset.
    /// shortcut: the render target views are made again from the handles'
    /// descriptors as they are now, not as they were when the title set
    /// the targets (a descriptor rewritten in between names another view).
    pub(crate) fn replay(&mut self, list: &HostList) {
        self.host_pipeline = 0;
        self.host_roots = [0; 2];
        self.host_heaps = [0; 2];
        self.host_heaps_set = false;
        // The run the list before it waited to launch is not this list's
        // (the cut records it before it makes the new one), and the new list
        // has blocks of its own: its slots may start again.
        self.mesh_batch = None;
        self.mesh_block_next = 0;
        self.mesh_epoch = self.mesh_epoch.wrapping_add(1);
        // The new host list has no vertex or index buffer set, whatever the
        // list before it had ([`State::set_vertices`], [`vert_set`]).
        self.set_vertices_count = 0;
        self.set_index = None;
        if self.topology_set {
            self.set_topology(list, self.topology);
        }
        self.host_targets = None;
        if self.targets_set {
            let handles = std::mem::take(&mut self.target_handles);
            self.set_targets(list, &handles, self.depth_handle);
        }
        if !self.viewports.is_empty() {
            crate::draw::viewports(list, &self.viewports);
        }
        if !self.scissors.is_empty() {
            let rects = std::mem::take(&mut self.scissors);
            self.set_scissors(list, &rects);
        }
        if let Some(factor) = self.blend {
            crate::draw::blend_factor(list, Some(&factor));
        }
        if let Some(reference) = self.stencil {
            crate::draw::stencil_ref(list, reference);
        }
        if let Some([min, max]) = self.depth_bounds {
            crate::draw::depth_bounds(list, min, max);
        }
    }

    /// The user-data value of a root argument, as translated shaders read
    /// it: a table's byte offset in its heap, a constant's value.
    fn user_value(&self, compute: bool, slot: u8, root: RootType, dword: u32) -> u32 {
        match (self.roots_ref(compute).get(usize::from(slot)), root) {
            (Some(Root::Table(handle)), RootType::Table) => match self.heap_of(*handle) {
                Some(heap) => (handle - heap.start) as u32,
                None => {
                    once!(
                        handle = format_args!("{handle:#x}"),
                        "descriptor table outside the bound heaps"
                    );
                    0
                }
            },
            (Some(Root::Constants(c)), RootType::Constants) => {
                c.get(dword as usize).copied().unwrap_or(0)
            }
            // The host's own ([`Self::host_word`]): no root argument.
            (_, RootType::Other(_)) => 0,
            _ => {
                once!(
                    slot,
                    ?root,
                    "a shader reads a root argument the title did not set"
                );
                0
            }
        }
    }

    /// A user-data dword the host computes for a translated shader
    /// (`victory_shader::emit::USER_MEMORY_BASE`, `USER_VIEW_ADDRESS`).
    fn host_word(
        &self,
        compute: bool,
        kind: u32,
        slot: u8,
        dword: u32,
        memory: Option<&crate::memory::Ready>,
        srv_bias: bool,
    ) -> u32 {
        use victory_shader::emit::{USER_MEMORY_BASE, USER_ROOT_ADDRESS, USER_VIEW_ADDRESS, USER_VIEW_BIAS};
        if kind == USER_MEMORY_BASE {
            return memory.map_or(0, |m| m.base);
        }
        // All of every group, unless the dispatch says otherwise.
        if kind == victory_shader::emit::USER_DISPATCH_THREADS_X {
            return 0;
        }
        if kind == USER_ROOT_ADDRESS || kind == USER_ROOT_ADDRESS + 1 {
            return match self.roots_ref(compute).get(usize::from(slot)) {
                Some(&Root::View(address)) if kind == USER_ROOT_ADDRESS => address as u32,
                Some(&Root::View(address)) => (address >> 32) as u32,
                _ => 0,
            };
        }
        if kind == USER_VIEW_BIAS {
            // The view begins on 16 bytes of the copy the address finds
            // (`root_uav`, `root_srv_table`); with a batch a root SRV's view
            // is the whole copy, so the bytes to add are all its offset in
            // it (`crate::launch::batch`).
            let whole = crate::launch::batch() && srv_bias;
            // shortcut: found again here, not taken from the list's slot.
            return match self.roots_ref(compute).get(usize::from(slot)) {
                Some(&Root::View(address)) => crate::shadow::find(address, 1).map_or(0, |s| {
                    // SAFETY: a live buffer.
                    let base = unsafe { s.buffer.GetGPUVirtualAddress() };
                    let offset = s.gpu(address) - base;
                    if whole { offset as u32 } else { (offset & 15) as u32 }
                }),
                _ => 0,
            };
        }
        if kind != USER_VIEW_ADDRESS && kind != USER_VIEW_ADDRESS + 1 {
            once!(kind, "a shader reads a host value this build does not know");
            return 0;
        }
        let address = self.view_address(compute, slot, dword);
        if address == 0 {
            // The first few say what lies there instead.
            static SAID: AtomicU64 = AtomicU64::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
                let view = match self.roots_ref(compute).get(usize::from(slot)) {
                    Some(&Root::Table(table)) => crate::descriptor::view(table + u64::from(dword) * 4),
                    _ => None,
                };
                tracing::warn!(slot, dword, ?view, "a shader takes the address of a buffer view that is not there: it reads 0");
            }
        }
        if kind == USER_VIEW_ADDRESS {
            address as u32
        } else {
            (address >> 32) as u32
        }
    }

    /// The title address the view at dword `dword` of the table in root
    /// slot `slot` starts at, 0 without one.
    fn view_address(&self, compute: bool, slot: u8, dword: u32) -> u64 {
        match self.roots_ref(compute).get(usize::from(slot)) {
            Some(&Root::Table(table)) => crate::descriptor::view(table + u64::from(dword) * 4)
                .and_then(|view| crate::descriptor::host::view_address(&view))
                .unwrap_or(0),
            _ => 0,
        }
    }

    /// For a shader that reads title memory by address
    /// ([`crate::memory`]): its directory, fault notes and view slots,
    /// with the pages made ready of the root views the list has set and of
    /// the views whose addresses it takes (`t`: the ray-tracing structures
    /// it walks).
    fn memory_ready(
        &self,
        list: &HostList,
        t: &crate::pipeline::Translated,
        compute: bool,
        use_: crate::memory::Use,
    ) -> Option<crate::memory::Ready> {
        let heap = match self.heaps[0] {
            0 => None,
            h => crate::descriptor::heap(h as This).host(),
        }?;
        let (mut addresses, mut constants) = (Vec::new(), Vec::new());
        // (What it may write: its root views of unordered access.)
        let written: Vec<u64> = t
            .used
            .iter()
            .filter(|u| u.kind == ResourceType::Uav && u.root == RootType::Descriptor)
            .filter_map(|u| match self.roots_ref(compute).get(usize::from(u.slot)) {
                Some(&Root::View(address)) => Some(address),
                _ => None,
            })
            .collect();
        for root in self.roots_ref(compute) {
            match root {
                // (Of a program that only walks structures, the structures'
                // views below: its root views are constants and tables.)
                Root::View(address) if use_ != crate::memory::Use::Reads => addresses.push(*address),
                Root::Constants(values) => constants.extend_from_slice(values),
                _ => {}
            }
        }
        for u in &t.host.user_data {
            if u.root == RootType::Other(victory_shader::emit::USER_VIEW_ADDRESS) {
                addresses.push(self.view_address(compute, u.slot, u.dword));
            }
        }
        crate::memory::ready(list, heap, &addresses, &written, &constants, use_, t.threads)
    }

    /// The bound heap holding `handle`.
    fn heap_of(&self, handle: u64) -> Option<&'static crate::descriptor::Heap> {
        self.heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| h.index(handle).is_some())
    }

    /// Brings the host list up to date for a draw; false if the draw cannot
    /// run on the host.
    fn prepare(&mut self, list: &HostList, indexed: bool) -> bool {
        self.prepare_for(list, indexed, false)
    }

    /// As [`State::prepare`], for draws (`mesh` false) or mesh dispatches.
    fn prepare_for(&mut self, list: &HostList, indexed: bool, mesh: bool) -> bool {
        // A program the title's own tests leave out (`VICTORY_SKIP_PIPELINES`):
        // a whole draw or dispatch of it, not a shader-level rewrite. The
        // check is a number compare per shader; with no list it costs a load.
        if crate::pipeline::is_skipped(self.pipeline as This) {
            return false;
        }
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        part_mark(PART_LOOKUP);
        if p.compute || p.mesh != mesh {
            once!(mesh, "a draw or mesh dispatch with another kind of pipeline");
            return false;
        }
        if p.rects && self.topology != RECTANGLES {
            // Its geometry stage would turn each triangle into a rectangle.
            once!("a rectangle pipeline drawn with another topology");
        }
        if !self.bind(list, p, false) {
            return false;
        }
        let l = list.list.state();
        // Vertex buffers the input layout reads.
        let mut views = [D3D12_VERTEX_BUFFER_VIEW::default(); 32];
        let mut count = 0;
        // Views this list found before stay right while the copy lives, the
        // registry the address was found in is unchanged, and no title
        // memory write moved the list's epoch on ([`vert_same`]).
        let same = vert_same();
        let epoch = if same { list.epoch() } else { 0 };
        if same {
            let generation = crate::shadow::registry_generation();
            if generation != self.vertices_generation {
                self.vertices.clear();
                self.vertices_generation = generation;
            }
        }
        for (slot, (view, &v)) in views.iter_mut().zip(&self.vertex).enumerate() {
            if p.slots & 1 << slot == 0 {
                continue;
            }
            count = slot + 1;
            if v.address == 0 || v.size == 0 {
                continue;
            }
            if same
                && let Some(entry) = self
                    .vertices
                    .iter_mut()
                    .find(|e| e.address == v.address && e.size == v.size && e.stride == v.stride)
            {
                if entry.refreshed == epoch {
                    VERT_REFRESH_SAME.fetch_add(1, Ordering::Relaxed);
                } else {
                    // A title write since the refresh queued last is in this
                    // range: asked for again (one hash lookup where the
                    // queue has the range's step already).
                    entry.shadow.refresh(list, v.address, u64::from(v.size));
                    entry.refreshed = epoch;
                }
                *view = D3D12_VERTEX_BUFFER_VIEW {
                    BufferLocation: entry.location,
                    SizeInBytes: entry.bytes,
                    StrideInBytes: v.stride,
                };
                VERT_FOUND.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            let Some(shadow) = crate::shadow::find_any(v.address, u64::from(v.size)) else {
                continue;
            };
            shadow.refresh(list, v.address, u64::from(v.size));
            let bytes = v.size.min(u32::try_from(shadow.left(v.address)).unwrap_or(u32::MAX));
            *view = D3D12_VERTEX_BUFFER_VIEW {
                BufferLocation: shadow.gpu(v.address),
                SizeInBytes: bytes,
                StrideInBytes: v.stride,
            };
            if same {
                if self.vertices.len() == VERT_ENTRIES {
                    self.vertices.remove(0);
                }
                // A copy in place of title memory (`crate::inplace`, not
                // made here by default) is not kept: its buffer goes with
                // the memory, which the title may give up under a list
                // (`in_place_let_go`), and only a fresh `find` tells.
                if !shadow.in_place() {
                    self.vertices.push(VertEntry {
                        address: v.address,
                        size: v.size,
                        stride: v.stride,
                        shadow: shadow.clone(),
                        location: shadow.gpu(v.address),
                        bytes,
                        refreshed: epoch,
                    });
                }
            }
        }
        // SAFETY: an open list; the views name live host buffers.
        unsafe {
            if count > 0 {
                let set = vert_set();
                // The same views on the host list already ([`vert_set`]):
                // setting them again records a command that changes nothing.
                let known = set
                    && self.set_vertices_count == count
                    && views[..count]
                        .iter()
                        .zip(&self.set_vertices[..count])
                        .all(|(view, &(location, bytes, stride))| {
                            view.BufferLocation == location
                                && view.SizeInBytes == bytes
                                && view.StrideInBytes == stride
                        });
                if known {
                    VERT_SET_SAME.fetch_add(1, Ordering::Relaxed);
                } else {
                    l.IASetVertexBuffers(0, Some(&views[..count]));
                    if set {
                        for (to, view) in self.set_vertices[..count].iter_mut().zip(&views[..count]) {
                            *to = (view.BufferLocation, view.SizeInBytes, view.StrideInBytes);
                        }
                        self.set_vertices_count = count;
                    }
                }
            }
        }
        if indexed {
            let v = self.index;
            let at = if same {
                self.indexes
                    .iter()
                    .position(|e| e.address == v.address && e.size == v.size && e.format == v.format)
            } else {
                None
            };
            let (location, bytes) = match at {
                Some(at) => {
                    let entry = &mut self.indexes[at];
                    if entry.refreshed == epoch {
                        VERT_INDEX_REFRESH_SAME.fetch_add(1, Ordering::Relaxed);
                    } else {
                        entry.shadow.refresh(list, v.address, u64::from(v.size));
                        entry.refreshed = epoch;
                    }
                    (entry.location, entry.bytes)
                }
                None => {
                    let Some(shadow) = crate::shadow::find_any(v.address, u64::from(v.size)) else {
                        return false;
                    };
                    shadow.refresh(list, v.address, u64::from(v.size));
                    let bytes = v.size.min(u32::try_from(shadow.left(v.address)).unwrap_or(u32::MAX));
                    let location = shadow.gpu(v.address);
                    if same {
                        if self.indexes.len() == VERT_ENTRIES {
                            self.indexes.remove(0);
                        }
                        // As the vertex views: not a copy in place.
                        if !shadow.in_place() {
                            self.indexes.push(IndexEntry {
                                address: v.address,
                                size: v.size,
                                format: v.format,
                                shadow: shadow.clone(),
                                location,
                                bytes,
                                refreshed: epoch,
                            });
                        }
                    }
                    (location, bytes)
                }
            };
            let view = D3D12_INDEX_BUFFER_VIEW {
                BufferLocation: location,
                SizeInBytes: bytes,
                Format: DXGI_FORMAT(v.format as i32),
            };
            let set = vert_set();
            if set && self.set_index == Some((location, bytes, v.format)) {
                VERT_INDEX_SET_SAME.fetch_add(1, Ordering::Relaxed);
            } else {
                // SAFETY: an open list; the view names a live host buffer.
                unsafe { l.IASetIndexBuffer(Some(&view)) };
                if set {
                    self.set_index = Some((location, bytes, v.format));
                }
            }
        }
        part_mark(PART_VERTICES);
        const RENDER_TARGET: u32 = 0x4;
        for &t in &self.targets {
            crate::list::ensure_state(list, t as This, RENDER_TARGET);
        }
        if self.depth != 0 {
            // A depth texture shaders also write: what they wrote, first.
            list.twin_use(self.depth as This, false, true);
            // A view that writes neither plane keeps the texture readable:
            // the depth read state, together with the shader read states
            // if this draw's shaders read the same texture (the write state
            // put it out of the state those views need, and a move to it
            // and back for every such draw).
            let state = if self.depth_state == DEPTH_READ {
                let (tested, read) = TESTED_DEPTH.get();
                if read && tested == self.depth {
                    DEPTH_READ | SHADER_RESOURCE
                } else {
                    DEPTH_READ
                }
            } else {
                DEPTH_WRITE
            };
            crate::list::ensure_state(list, self.depth as This, state);
        }
        part_mark(PART_STATES);
        true
    }

    /// A descriptor a shader reads through a table: its host slot made if
    /// it changed, constant data copied, textures made readable.
    /// What draws and dispatches share: heaps, our root signature, the
    /// pipeline, and per stage the user data, root views and the
    /// descriptors its tables hold.
    /// False if the draw or dispatch must not run: a root SRV it reads
    /// could not be given a view.
    pub(crate) fn bind(&mut self, list: &HostList, p: &HostPipeline, compute: bool) -> bool {
        let l = list.list.state();
        // Textures picked by index, before anything asks for them: its check
        // is `bagcheck` and its uploads are `bagwork` (`VICTORY_DRAW_PARTS`;
        // the mark between them is in `early_textures`).
        self.early_textures(list, p, compute);
        part_mark(PART_BAGWORK);
        if crate::host::walls_trace() {
            self.walls_census(p, compute);
            part_mark(PART_BAGCENSUS);
        }
        // A list without a view heap: one of the title's for the views the
        // host itself puts into heap slots.
        if self.heaps[0] == 0
            && p.stages.iter().any(|s| !s.root_uavs.is_empty() || !s.root_srvs.is_empty())
            && let Some(heap) = crate::descriptor::lent_heap()
        {
            once!("a dispatch without a view heap that needs one gets the title's");
            self.heaps[0] = heap;
        }
        // The depth target a draw only tests, for the views of it that the
        // draw's shaders read (`readable`). Set before the heaps so that the
        // bags a bind opens (`VICTORY_DRAW_PARTS`) end here: nothing below
        // changes what it holds, and the heaps block only resets the root
        // signature's cache.
        let tested = if !compute && self.depth_state == DEPTH_READ {
            self.depth
        } else {
            0
        };
        TESTED_DEPTH.set((tested, false));
        part_mark(PART_BAGWORK);
        // Heaps first: a root signature with directly indexed heaps must be
        // set after them, with both a view heap and a sampler heap bound.
        if !self.host_heaps_set || self.host_heaps != self.heaps {
            let mut view_heap: Option<ID3D12DescriptorHeap> = None;
            let mut sampler_heap: Option<ID3D12DescriptorHeap> = None;
            for &h in &self.heaps {
                if h == 0 {
                    continue;
                }
                let title_heap = crate::descriptor::heap(h as This);
                if let Some(host_heap) = title_heap.host() {
                    if title_heap.samplers() {
                        sampler_heap = Some(host_heap.heap.clone());
                    } else {
                        view_heap = Some(host_heap.heap.clone());
                    }
                }
            }
            if view_heap.is_none() {
                view_heap = crate::host::host().and_then(|h| h.fallback_view_heap().cloned());
            }
            if sampler_heap.is_none() {
                sampler_heap = crate::host::host().and_then(|h| h.fallback_sampler_heap().cloned());
            }
            let mut heaps: Vec<Option<ID3D12DescriptorHeap>> = Vec::with_capacity(2);
            if let Some(h) = view_heap {
                list.keep(&h);
                heaps.push(Some(h));
            }
            if let Some(h) = sampler_heap {
                list.keep(&h);
                heaps.push(Some(h));
            }
            if !heaps.is_empty() {
                // SAFETY: an open list and shader-visible heaps.
                unsafe { l.SetDescriptorHeaps(&heaps) };
            }
            self.host_heaps = self.heaps;
            self.host_heaps_set = true;
            self.host_roots = [0; 2];
        }
        part_mark(PART_HEAPS);
        let root = p.root.as_raw() as usize;
        if self.host_roots[usize::from(compute)] != root {
            // SAFETY: an open list and a live root signature.
            unsafe {
                if compute {
                    l.SetComputeRootSignature(&p.root);
                } else {
                    l.SetGraphicsRootSignature(&p.root);
                }
            }
            self.host_roots[usize::from(compute)] = root;
        }
        part_mark(PART_ROOTSIG);
        // By host object: a title pipeline released and another made at its
        // address is another host pipeline (the list keeps the old one).
        if self.host_pipeline != p.pso.as_raw() as usize {
            // SAFETY: an open list and a live pipeline.
            unsafe { l.SetPipelineState(&p.pso) };
            self.host_pipeline = p.pso.as_raw() as usize;
            // The title may release the pipeline before it submits the list.
            list.bind_pipeline(&p.name, &p.pso, &p.root);
        }
        part_mark(PART_PSO);
        // Stages reading different lengths of the same native table share
        // its largest snapshot. Resource readiness remains stage-specific.
        let extents = if p.stages.len() > 1 {
            self.table_extents(p.stages.iter().map(|stage| &stage.translated().tables), compute, &p.skip_constants)
        } else {
            Few::default()
        };
        part_mark(PART_EXTENTS);
        for (which, stage) in p.stages.iter().enumerate() {
            // Closes the root arguments of the stage before (or the extents
            // above, for the first).
            part_mark(PART_ROOTARGS);
            let t = stage.translated();
            STORES.set(t.stores);
            if t.stores && crate::picked::on() && crate::picked::picks(&stage.shader, &t.picks) {
                crate::picked::runs_in(list);
            }
            let made =
                self.tables_with_extents(list, &t.tables, compute, &extents, &p.skip_constants);
            // The table stages close themselves (`slotkey`..`slotread`), and
            // what the tables leave behind is the stage's root arguments.
            part_mark(PART_ROOTARGS);
            #[cfg(feature = "diagnostics")]
            self.trace_buffer_placement(&t.tables, compute, &stage.shader.hash);
            STORES.set(true);
            if made.iter().any(|m| m.1 == u32::MAX) {
                once!("a draw whose descriptor table found no free slots is dropped");
                return false;
            }
            if stage.shader.ambient.is_some() {
                self.ambient_tables.clear();
                self.ambient_tables.extend(made.iter().copied());
            }
            // What the shader stores through root views and raw addresses is
            // copied back into title memory afterwards.
            let writes = (t.stores || !write_skip())
                && !crate::pipeline::builder_quarantined(self.pipeline as This);
            // Title memory by address: what the shader finds it by.
            let memory = if t.host.root_srvs.contains(&victory_shader::emit::SLOT_MEMORY) {
                // Only through a store by address: what it stores through
                // views is declared with them.
                let use_ = if crate::pipeline::is_builder(self.pipeline as This) || writes && t.stores_by_address {
                    crate::memory::Use::Builds { back: writes }
                } else {
                    crate::memory::Use::Reads
                };
                let Some(ready) = self.memory_ready(list, t, compute, use_) else {
                    once!("a shader that reads title memory by address without a view heap to hold its views: the draw is dropped");
                    return false;
                };
                Some(ready)
            } else {
                None
            };
            if p.mesh && which == 0 && stage.user_data.is_none() {
                self.mesh_values.clear();
            }
            if let Some((param, dwords)) = stage.user_data {
                // (A root signature holds 64 dwords.)
                let mut room = [0u32; 64];
                let mut more = Vec::new();
                let values: &mut [u32] = match room.get_mut(..dwords as usize) {
                    Some(values) => values,
                    None => {
                        more.resize(dwords as usize, 0);
                        &mut more
                    }
                };
                let srv_of = |slot: u8| stage.root_srvs.iter().any(|&(s, _)| s == slot);
                for u in &t.host.user_data {
                    if let RootType::Other(kind) = u.root {
                        values[u.index as usize] = self.host_word(
                            compute,
                            kind,
                            u.slot,
                            u.dword,
                            memory.as_ref(),
                            srv_of(u.slot),
                        );
                        continue;
                    }
                    let fresh = made
                        .iter()
                        .find(|m| m.0 == u.slot && u.root == RootType::Table);
                    values[u.index as usize] = match fresh {
                        Some(&(_, offset)) => offset,
                        None => self.user_value(compute, u.slot, u.root, u.dword),
                    };
                }
                // The mesh stage's block of a run carries these dwords
                // instead of the root constants (`VICTORY_MESH_BATCH`).
                if p.mesh && which == 0 {
                    self.mesh_values.clear();
                    self.mesh_values.extend_from_slice(values);
                }

                #[cfg(feature = "diagnostics")]
                {
                    self.user.clear();
                    self.user.extend_from_slice(values);
                }
                // SAFETY: an open list; `values` covers the parameter.
                unsafe {
                    if compute {
                        l.SetComputeRoot32BitConstants(param, dwords, values.as_ptr().cast(), 0);
                    } else {
                        l.SetGraphicsRoot32BitConstants(param, dwords, values.as_ptr().cast(), 0);
                    }
                }
            }
            for (views, srv) in [(&stage.root_cbvs, false), (&stage.root_srvs, true)] {
                for &(slot, param) in views {
                    if srv && let Some(&(_, offset)) = stage.table_cbv_srvs.iter().find(|&&(s, _)| s == slot) {
                        // A table's constant buffer read as a root SRV
                        // (`VICTORY_TABLE_CBV_SRV=1`): no descriptor is
                        // made for it, and the table is not copied for it.
                        // (The offset's top bit only says the program reads
                        // the buffer as a descriptor as well.)
                        let offset = offset & !victory_shader::emit::TABLE_CBV_DESCRIPTOR;
                        let from_table = match self.roots_ref(compute).get(usize::from(slot)) {
                            Some(&Root::Table(handle)) => {
                                crate::descriptor::view(handle + u64::from(offset) * 4)
                            }
                            _ => None,
                        };
                        match from_table {
                            Some(View::Constant(address, size)) => {
                                match table_constant(list, address, size) {
                                    Some(gpu) => unsafe {
                                        if compute {
                                            l.SetComputeRootShaderResourceView(param, gpu);
                                        } else {
                                            l.SetGraphicsRootShaderResourceView(param, gpu);
                                        }
                                    },
                                    None => once!(slot, "a promoted constant buffer has no scratch to read"),
                                }
                            }
                            _ => once!(slot, "a promoted constant buffer is not in the table the shader reads"),
                        }
                        continue;
                    }
                    if srv && slot == victory_shader::emit::SLOT_CODE_TABLE {
                        // Ours: the program's constant table, made with the
                        // pipeline and kept for the process.
                        // SAFETY: an open list; the table is never freed.
                        unsafe {
                            if compute {
                                l.SetComputeRootShaderResourceView(param, stage.code_table);
                            } else {
                                l.SetGraphicsRootShaderResourceView(param, stage.code_table);
                            }
                        }
                        continue;
                    }
                    if srv && slot == victory_shader::emit::SLOT_MEMORY {
                        // Ours: the directory of title memory by address.
                        if let Some(m) = &memory {
                            // SAFETY: an open list; the directory lives as
                            // long as the process and the list holds it.
                            unsafe {
                                if compute {
                                    l.SetComputeRootShaderResourceView(param, m.directory);
                                } else {
                                    l.SetGraphicsRootShaderResourceView(param, m.directory);
                                }
                            }
                        }
                        continue;
                    }
                    if srv && slot == victory_shader::emit::SLOT_STRIDES {
                        // Ours, not the title's: the shader picks buffers
                        // from the view heap by an index it computes.
                        match self.heap_buffers(list) {
                            // SAFETY: an open list; the table lives as long
                            // as the heap the list holds.
                            Some(gpu) => unsafe {
                                if compute {
                                    l.SetComputeRootShaderResourceView(param, gpu);
                                } else {
                                    l.SetGraphicsRootShaderResourceView(param, gpu);
                                }
                            },
                            None => once!("a shader picks buffers from a view heap that is not set"),
                        }
                        continue;
                    }
                    if srv && slot == victory_shader::emit::SLOT_TABLE_STRIDES {
                        // Ours: the shader inspects typed view kinds for its
                        // descriptor tables only (already mirrored by `tables`),
                        // so bind the strides buffer without sweeping the heap.
                        match self.heap_strides(list) {
                            // SAFETY: an open list; the table lives as long
                            // as the heap the list holds.
                            Some(gpu) => unsafe {
                                if compute {
                                    l.SetComputeRootShaderResourceView(param, gpu);
                                } else {
                                    l.SetGraphicsRootShaderResourceView(param, gpu);
                                }
                            },
                            None => once!("a shader inspects table view kinds without a view heap set"),
                        }
                        continue;
                    }
                    if srv && slot == victory_shader::emit::SLOT_VIEW_ADDRESSES {
                        match self.heap_addresses(list) {
                            Some(gpu) => unsafe {
                                if compute {
                                    l.SetComputeRootShaderResourceView(param, gpu);
                                } else {
                                    l.SetGraphicsRootShaderResourceView(param, gpu);
                                }
                            },
                            None => {
                                once!("a shader reads dynamic view addresses without a view heap set")
                            }
                        }
                        continue;
                    }
                    let tabled = srv && crate::pipeline::host::bounded_root_srvs();
                    let Some(&Root::View(address)) = self.roots_ref(compute).get(usize::from(slot))
                    else {
                        once!(slot, "a shader reads a root view the title did not set");
                        // A table left unset is undefined: a null view.
                        if tabled && !self.root_srv_table(list, None, param, compute, false) {
                            return false;
                        }
                        continue;
                    };
                    // The shader adds the bytes a raw view begins early by.
                    let biased = srv
                        && t.host.user_data.iter().any(|u| {
                            u.slot == slot
                                && u.root == RootType::Other(victory_shader::emit::USER_VIEW_BIAS)
                        });
                    if tabled {
                        if !self.root_srv_table(list, Some(address), param, compute, biased) {
                            return false;
                        }
                        continue;
                    }
                    let Some(mut gpu) = root_view(list, address, srv) else {
                        continue;
                    };
                    if biased {
                        gpu -= u64::from(self.host_word(
                            compute,
                            victory_shader::emit::USER_VIEW_BIAS,
                            slot,
                            0,
                            None,
                            srv,
                        ));
                    }
                    // SAFETY: an open list; the address is in live memory.
                    unsafe {
                        match (compute, srv) {
                            (false, false) => l.SetGraphicsRootConstantBufferView(param, gpu),
                            (false, true) => l.SetGraphicsRootShaderResourceView(param, gpu),
                            (true, false) => l.SetComputeRootConstantBufferView(param, gpu),
                            (true, true) => l.SetComputeRootShaderResourceView(param, gpu),
                        }
                    }
                }
            }
            for &(slot, param) in &stage.root_uavs {
                if slot == victory_shader::emit::SLOT_LOOPS {
                    // Ours: the loop marker's counters, one buffer per marked
                    // program (`crate::loop_mark`), armed on this list.
                    if let Some(gpu) = crate::loop_mark::bind(&stage.shader) {
                        // SAFETY: an open list; the buffer lives as long as
                        // the process and the list holds it.
                        unsafe {
                            if compute {
                                l.SetComputeRootUnorderedAccessView(param, gpu);
                            } else {
                                l.SetGraphicsRootUnorderedAccessView(param, gpu);
                            }
                        }
                    }
                    continue;
                }
                if slot == victory_shader::emit::SLOT_MEET {
                    if let Some(gpu) = crate::host::bind_defrag_counter(&list.list) {
                        // SAFETY: an open list; the buffer lives for the process.
                        unsafe {
                            if compute {
                                l.SetComputeRootUnorderedAccessView(param, gpu);
                            }
                        }
                    }
                    continue;
                }
                if slot == victory_shader::emit::SLOT_FAULTS {
                    // Ours: where shaders note the pages they found empty.
                    if let Some(m) = &memory {
                        // SAFETY: an open list; the buffer lives as long as
                        // the process and the list holds it.
                        unsafe {
                            if compute {
                                l.SetComputeRootUnorderedAccessView(param, m.faults);
                            } else {
                                l.SetGraphicsRootUnorderedAccessView(param, m.faults);
                            }
                        }
                    }
                    continue;
                }
                let address = match self.roots_ref(compute).get(usize::from(slot)) {
                    Some(&Root::View(address)) => Some(address),
                    _ => {
                        once!(slot, "a shader writes through a root view the title did not set");
                        None
                    }
                };
                if !self.root_uav(list, address, param, compute, writes) {
                    return false;
                }
            }
        }
        part_mark(PART_ROOTARGS);
        // Depth textures it writes through unordered access: their colour
        // twins hold what they lack from here on.
        list.twins_written();
        true
    }

    /// Binds a root UAV: a raw unordered access view of the title buffer's
    /// host copy from `address` on, as a one-view table (a null view
    /// without an address, without a host copy shaders can write, or at an
    /// address not on 16 bytes), or as a root descriptor with
    /// `VICTORY_ROOT_SRV_DIRECT=1` (the dispatch is dropped then if there
    /// is nothing to bind). With `writes`, what the shader stored is copied
    /// back into title memory when the list has run. False if the draw
    /// must be dropped.
    /// shortcut: a root view has no size: the view, the refresh and the
    /// copy back cover all that is left of the title's buffer
    /// (`VICTORY_ROOT_UAV_MB` sets a limit for all three).
    fn root_uav(
        &mut self,
        list: &HostList,
        address: Option<u64>,
        param: u32,
        compute: bool,
        writes: bool,
    ) -> bool {
        const UNORDERED: i32 = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0;
        static LIMIT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        let limit = *LIMIT.get_or_init(|| {
            std::env::var("VICTORY_ROOT_UAV_MB")
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
                .map_or(u64::MAX, |mb| mb << 20)
        });
        let find = |a: u64| {
            let s = crate::shadow::find(a, 1)?;
            // SAFETY: a live buffer.
            let flags = unsafe { s.buffer.GetDesc() }.Flags;
            if flags.0 & UNORDERED == 0 {
                once!("a root UAV of a buffer whose host copy shaders cannot write");
                return None;
            }
            Some(s)
        };
        let ready = |a: u64, s: &std::sync::Arc<crate::shadow::Shadow>| {
            // What the GPU reads: to the end of the copy, as before (a
            // shader may read past the buffer it names).
            let len = s.left(a).min(limit);
            s.refresh(list, a, len);
            if writes {
                // What the shader may write: the title's own descriptor of
                // the buffer bounds it when the switch is on (a root view
                // has no size of its own). The GPU's view stays as wide as
                // the copy, so a store past the buffer is not made to fault
                // here; with `VICTORY_DECLARED_VERIFY=1` the whole range is
                // declared too, as before.
                let mut declared = len;
                let mut root = None;
                if crate::descriptor::host::declared_exact() {
                    match crate::descriptor::host::declared_length(a) {
                        Some(n) => {
                            declared = n.min(len);
                            root = Some(true);
                        }
                        None => root = Some(false),
                    }
                }
                #[cfg(feature = "diagnostics")]
                crate::host::wide_write(a, declared, self.pipeline);
                s.gpu_writes(list, a, declared);
                if crate::descriptor::host::declared_exact() {
                    crate::host::declared(s, a, declared as usize, len as usize, root);
                    if declared < len && crate::descriptor::host::declared_verify() {
                        crate::host::declared_added((len - declared) as usize);
                        #[cfg(feature = "diagnostics")]
                        crate::host::wide_write(a + declared, len - declared, self.pipeline);
                        s.gpu_writes(list, a + declared, len - declared);
                    }
                }
            }
        };
        if !crate::pipeline::host::bounded_root_srvs() {
            let Some((a, s)) = address.and_then(|a| Some((a, find(a)?))) else {
                once!("a root UAV with nothing to bind: the draw is dropped");
                return false;
            };
            ready(a, &s);
            // From the 16 bytes below: the shader adds the rest.
            // SAFETY: a live buffer.
            let base = unsafe { s.buffer.GetGPUVirtualAddress() };
            let gpu = base + ((s.gpu(a) - base) & !15);
            // SAFETY: an open list; the address is in a live buffer.
            unsafe {
                if compute {
                    list.list.SetComputeRootUnorderedAccessView(param, gpu);
                } else {
                    list.list.SetGraphicsRootUnorderedAccessView(param, gpu);
                }
            }
            return true;
        }
        let heap = match self.heaps[0] {
            0 => None,
            h => Some(crate::descriptor::heap(h as This)),
        };
        let Some((heap, host)) = heap.and_then(|h| Some((h, h.host()?))) else {
            once!("a root UAV without a bound view heap: the draw is dropped");
            return false;
        };
        let key = (std::ptr::from_ref(heap) as usize, address.unwrap_or(0));
        let (index, shadow) = match self.root_uav_slots.get(&key) {
            Some((index, shadow)) => (*index, address.zip(shadow.clone())),
            None => {
                let shadow = address.and_then(|a| find(a).map(|s| (a, s)));
                let Some(index) = host.dynamic(1).or_else(|| {
                    crate::host::settle_for_fence();
                    host.dynamic(1)
                }) else {
                    return false;
                };
                self.dynamic.push((key.0, index, 1));
                if let Some((a, s)) = &shadow {
                    // SAFETY: a live buffer.
                    let base = unsafe { s.buffer.GetGPUVirtualAddress() };
                    let offset = s.gpu(*a) - base;
                    // Raw views start on 16 bytes: from the 16 bytes
                    // below, and the shader adds the rest to its offsets
                    // (`victory_shader::emit::USER_VIEW_BIAS`). (An address
                    // not on 16 bytes got a null view at first: the
                    // builder's counters are at such addresses.)
                    let bias = offset & 15;
                    host.raw_uav_at(index, &s.buffer, offset - bias, s.left(*a).min(limit) + bias);
                }
                if shadow.is_none() {
                    host.null_raw_uav_at(index);
                }
                self.root_uav_slots
                    .insert(key, (index, shadow.as_ref().map(|(_, s)| s.clone())));
                (index, shadow)
            }
        };
        if let Some((a, s)) = &shadow {
            ready(*a, s);
        }
        let handle = host.gpu_handle(index);
        part_mark(PART_ROOTARGS);
        // SAFETY: an open list; the slot is in the bound view heap.
        unsafe {
            if compute {
                list.list.SetComputeRootDescriptorTable(param, handle);
            } else {
                list.list.SetGraphicsRootDescriptorTable(param, handle);
            }
        }
        part_mark(PART_TABLESET);
        true
    }

    /// Binds a root SRV as a one-view table
    /// ([`crate::pipeline::host::bounded_root_srvs`]): a raw view of the
    /// title buffer's host copy from `address` to the copy's end, or a null
    /// view (no address, no host copy, or an address not on 16 bytes). One
    /// dynamic slot per address per list, given back with the list's
    /// others. False if no slot could be had or no view heap is bound.
    fn root_srv_table(
        &mut self,
        list: &HostList,
        address: Option<u64>,
        param: u32,
        compute: bool,
        biased: bool,
    ) -> bool {
        let heap = match self.heaps[0] {
            0 => None,
            h => Some(crate::descriptor::heap(h as This)),
        };
        let Some((heap, host)) = heap.and_then(|h| Some((h, h.host()?))) else {
            once!("a root SRV without a bound view heap: the draw is dropped");
            return false;
        };
        // With a batch (`VICTORY_MESH_BATCH`) the view is the whole copy,
        // bound once for every draw whose address lies in it: the shader
        // adds the draw's byte offset itself (`USER_VIEW_BIAS`). Without it a
        // view that begins early is another view than one that does not
        // (title addresses stay below bit 63).
        let shared = crate::launch::batch();
        let key = if shared {
            let copy = address.and_then(|a| crate::shadow::find(a, 1)).map_or(0, |s| s.id());
            (std::ptr::from_ref(heap) as usize, copy | 1 << 63)
        } else {
            (
                std::ptr::from_ref(heap) as usize,
                address.unwrap_or(0) | u64::from(biased) << 63,
            )
        };
        let (index, shadow) = match self.root_srv_slots.get(&key) {
            Some((index, shadow)) => (*index, address.zip(shadow.clone())),
            None => {
                let shadow = address.and_then(|a| crate::shadow::find(a, 1).map(|s| (a, s)));
                let Some(index) = host.dynamic(1).or_else(|| {
                    crate::host::settle_for_fence();
                    host.dynamic(1)
                }) else {
                    return false;
                };
                self.dynamic.push((key.0, index, 1));
                self.root_srv_slots
                    .insert(key, (index, shadow.as_ref().map(|(_, s)| s.clone())));
                match &shadow {
                    Some((a, s)) => {
                        // SAFETY: a live buffer.
                        let base = unsafe { s.buffer.GetGPUVirtualAddress() };
                        let offset = s.gpu(*a) - base;
                        if shared {
                            // The whole copy: the shader's bias is its
                            // offset in it, and the view is the same for
                            // every address the copy holds.
                            let (_, len) = s.span();
                            host.raw_at(index, &s.buffer, 0, len);
                        } else if biased {
                            // From the 16 bytes below; the shader adds the
                            // rest (`victory_shader::emit::USER_VIEW_BIAS`).
                            let bias = offset & 15;
                            host.raw_at(index, &s.buffer, offset - bias, s.left(*a) + bias);
                        } else if offset.is_multiple_of(16) {
                            host.raw_at(index, &s.buffer, offset, s.left(*a));
                        } else {
                            // Raw views start on 16 bytes; one from the
                            // aligned start would shift every read.
                            once!(
                                address = format_args!("{a:#x}"),
                                "a root SRV not on 16 bytes reads zeros"
                            );
                            host.null_raw_at(index);
                        }
                    }
                    None => host.null_raw_at(index),
                }
                (index, shadow)
            }
        };
        // As for root descriptors (`root_view`): all that is left of the
        // buffer is brought up to date. The first 1 MiB only left what lay
        // past it stale (most mesh vertex streams reach further).
        if let Some((a, s)) = &shadow {
            s.refresh(list, *a, s.left(*a));
        }
        let handle = host.gpu_handle(index);
        part_mark(PART_ROOTARGS);
        // SAFETY: an open list; the slot is in the bound view heap.
        unsafe {
            if compute {
                list.list.SetComputeRootDescriptorTable(param, handle);
            } else {
                list.list.SetGraphicsRootDescriptorTable(param, handle);
            }
        }
        part_mark(PART_TABLESET);
        true
    }

    /// For a shader that picks buffers from the view heap by an index it
    /// computes (SM 6.6 dynamic resources): the GPU address of the heap's
    /// table of element strides, with every buffer view of the heap given
    /// its host slot and its memory brought up to date when `list` is
    /// submitted. Tables tell us which views a draw reads; nothing tells
    /// us which of the heap's a computed index names, so all of them are
    /// made ready, once per list.
    /// shortcut: the buffers are read, not written: what such a shader
    /// writes through a picked unordered access view stays in the host
    /// copy. A list refreshes them where it first runs such a shader;
    /// title writes recorded later in the same list are not seen.
    fn heap_buffers(&self, list: &HostList) -> Option<u64> {
        let heap = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())?;
        let host = heap.host()?;
        let gpu = host.strides_gpu()?;
        // Stride buffers have aligned GPU addresses. Tag the list key so it
        // is distinct from aligned guest resource pointers.
        if !list.first_use(gpu as usize | 1) {
            return Some(gpu);
        }
        // The list may outlive the title's heap object, which owns the table.
        if let Some(buffer) = host.strides_buffer() {
            list.keep(buffer);
        }
        // The pass itself once per frame: per list it ran up to 51 times a
        // frame over 81,000 views and 4,100 host copies, 18 s of every
        // frame (2026-11-24, run 11).
        // shortcut: what the title writes into such buffers between lists
        // of one frame is seen a frame late.
        let frame = crate::frame::current();
        if host.buffer_frame.swap(frame, Ordering::Relaxed) == frame {
            return Some(gpu);
        }
        let started = std::time::Instant::now();
        let mut stage = crate::timeline::span("the heap pass: begun, or done here");
        if crate::host::aside::on() {
            let at = std::ptr::from_ref(heap) as usize;
            list.refreshes_coming(move || {
                crate::descriptor::with_heap(at, |heap| {
                    // The list retains the original stride buffer. A newly
                    // allocated heap at the same CPU address has another one.
                    heap.host().filter(|h| h.strides_gpu() == Some(gpu)).map(|h| heap_buffer_pass(heap, h, frame))
                })
                    .flatten()
                    .unwrap_or_default()
            });
        } else {
            for (shadow, from, to) in heap_buffer_pass(heap, host, frame) {
                shadow.refresh(list, from, to - from);
            }
        }
        #[cfg(feature = "diagnostics")]
        let refreshed = std::time::Instant::now();
        stage.next("the heap pass: textures");
        let _ = Self::heap_textures(list, heap, host, None);
        stage.end();
        #[cfg(feature = "diagnostics")]
        HEAP_SPLIT[2].fetch_add(refreshed.elapsed().as_nanos() as u64, Ordering::Relaxed);
        HEAP_BUFFER_PASSES.fetch_add(1, Ordering::Relaxed);
        HEAP_BUFFER_MICROS.fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        Some(gpu)
    }

    /// The GPU address of the bound view heap's stride/kind table without
    /// running the bindless heap buffer/texture sweep (for shaders that only
    /// inspect descriptors already mirrored via their descriptor tables).
    fn heap_strides(&self, list: &HostList) -> Option<u64> {
        let heap = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())?;
        let host = heap.host()?;
        let gpu = host.strides_gpu()?;
        // Tag bit 1 (distinct from `heap_buffers`'s `| 1` and aligned guest pointers).
        if list.first_use(gpu as usize | 2)
            && let Some(buffer) = host.strides_buffer()
        {
            list.keep(buffer);
        }
        Some(gpu)
    }

    /// The GPU address of the bound view heap's title-view addresses.
    fn heap_addresses(&self, list: &HostList) -> Option<u64> {
        let heap = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())?;
        let host = heap.host()?;
        let gpu = host.addresses_gpu()?;
        if list.first_use(gpu as usize | 4)
            && let Some(buffer) = host.addresses_buffer()
        {
            list.keep(buffer);
        }
        Some(gpu)
    }

    /// Ensures textures claimed by background copy-queue uploads
    /// (`VICTORY_UPLOAD_AHEAD=1`) or deferred behind the `neutral()` gray
    /// stand-in (`VICTORY_SHOW_AFTER=1` / `shows_other`) have finished
    /// uploading and flipped to their real descriptors before a one-shot
    /// decoration bake draw samples them.
    fn flush_for_bake(
        &self,
        list: &HostList,
        host: &crate::descriptor::host::HostHeap,
        mut sync: Option<&mut BakeSync>,
    ) {
        static RESCUED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
        let drained = crate::texture::ahead::drain();
        let mut settled = false;
        let mut flipped = 0usize;
        for _ in 0..4 {
            let need_settle = host.needs_gpu_settle_for_bake();
            if need_settle {
                settled = true;
                crate::host::settle_for_fence();
            }
            flipped += host.texture_views_remade();
            flipped += host.texture_slots_flip();
            if !need_settle || !host.needs_gpu_settle_for_bake() {
                break;
            }
        }
        let pending = host.take_pending_list_flips();
        let mut promoted = 0usize;
        if !pending.is_empty() {
            let this_list = (std::ptr::from_ref(list) as usize, list.epoch());
            let sampled = UsedResource {
                kind: ResourceType::Srv,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 8,
                user_data: 0,
                slot: 0,
            };
            for item in pending {
                let (origin, index, handle, key) = (item.origin, item.index(), item.handle(), item.key());
                if !host.slot_still_at(handle, key) {
                    continue;
                }
                let Some(view) = crate::descriptor::view(handle) else {
                    continue;
                };
                if let View::Placed(_, resource, desc) = &view {
                    let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                    let len = crate::resource::placed_bytes(resource).unwrap_or(1);
                    if crate::texture::mapped_bytes(address as *const u8, len as usize) == 0 {
                        host.restore_pending_list_flip(item);
                        continue;
                    }
                }
                if sync.is_some() || origin != this_list {
                    let placed = crate::descriptor::host::placed_texture(&view);
                    if let Some(&View::Shader(resource, _)) = placed.as_ref().or(Some(&view)) {
                        let resource = resource as This;
                        let texture = crate::resource::host_resource(resource);
                        let title_fills = texture.is_some_and(crate::texture::title_written);
                        let first = match (&placed, &view) {
                            (Some(_), View::Placed(_, _, desc)) => crate::resource::first_mip(desc),
                            _ => 0,
                        };
                        if let (Some(sync), Some(copy)) = (sync.as_deref_mut(), crate::resource::host_copy(resource)) {
                            sync.keep.push(copy);
                        }
                        if title_fills
                            && !crate::texture::ahead::there(resource)
                            && (sync.is_some() || !crate::texture::unchanged(resource, first))
                        {
                            let was_staged = crate::texture::is_staged(resource);
                            let _ = crate::residency::take_staging_deferred();
                            readable(list, sampled.kind, &view);
                            let failed = crate::residency::take_staging_deferred() || crate::residency::upload_refused();
                            if !was_staged {
                                crate::texture::unstage(resource);
                            }
                            if failed {
                                host.restore_pending_list_flip(item);
                                continue;
                            }
                        }
                    }
                }
                if let Some(sync) = sync.as_deref_mut() {
                    sync.publish.push((index, handle, key));
                } else {
                    let _ = host.mirror(index, handle, true);
                }
                promoted += 1;
            }
        }
        if drained > 0 || settled || flipped > 0 || promoted > 0 {
            let n = RESCUED[0].fetch_add(1, Ordering::Relaxed) + 1;
            let all_drained = RESCUED[1].fetch_add(drained as u64, Ordering::Relaxed) + drained as u64;
            let all_flipped = RESCUED[2].fetch_add(flipped as u64, Ordering::Relaxed) + flipped as u64;
            let all_promoted = RESCUED[3].fetch_add(promoted as u64, Ordering::Relaxed) + promoted as u64;
            if n.is_power_of_two() {
                tracing::info!(
                    frame = crate::frame::current(),
                    flushes = n,
                    drained_ahead = all_drained,
                    flipped = all_flipped,
                    promoted_from_lists = all_promoted,
                    settled,
                    "flushed deferred texture stand-ins before decoration bake"
                );
            }
        }
    }

    /// Whether a graphics draw is a one-shot texture compositor / decoration
    /// bake whose bindless texture inputs must be flushed and up to date
    /// before recording the draw. Matches known bake pixel/geometry shaders
    /// and structurally detects depth-less 4+ MRT square atlas bakes
    /// (`>= 512x512`) so unseen NPC/head/clothing shader permutations never
    /// bake `neutral()` or `null` stand-ins into permanent ped textures.
    /// Both halves are kept now, where what they read changes, and not
    /// worked out again on every draw: the programs by the pipeline
    /// ([`HostPipeline::bake_shader`]), the structural test when the targets
    /// are set ([`State::set_targets`], which fills `bake_targets` with the
    /// very test this function made). So a draw of the frame, at 16,073 of
    /// them, reads a flag of two words instead of walking the stages, the
    /// two shader lists and the title's resource of its first target.
    fn is_bake_draw(&self, p: &HostPipeline) -> bool {
        p.bake_shader() || self.bake_targets
    }

    /// Runs the pass that uploads textures picked by index
    /// ([`State::heap_textures`]) where nothing has asked for it yet
    /// ([`early_budgets`]): once a frame for a few milliseconds, at the
    /// frame's first draw with a view heap set, and with a larger budget
    /// of its own before every draw whose pixel shader is one of the
    /// title's bake programs. For decoration bakes, uploads run synchronously
    /// on a dedicated internal command list and descriptors are published only
    /// after the GPU copy finishes so concurrent `VICTORY_THIN=1` lists can
    /// never submit a bake draw ahead of its texture uploads.
    fn early_textures(&self, list: &HostList, p: &HostPipeline, compute: bool) {
        let (early_ms, bake_ms) = early_budgets();
        if compute || (early_ms == 0 && bake_ms == 0) {
            return;
        }
        let is_bake = bake_ms > 0 && self.is_bake_draw(p);
        static FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
        // The milliseconds this frame's bake draws have taken so far: a
        // frame has several, and together they get `bake_ms`.
        static BAKED_MS: AtomicU64 = AtomicU64::new(0);
        let frame = crate::frame::current();
        // Looked at before it is swapped: every draw asks, on many threads,
        // and only the first of a frame needs to write the shared line.
        let first =
            FRAME.load(Ordering::Relaxed) != frame && FRAME.swap(frame, Ordering::Relaxed) != frame;
        if first {
            BAKED_MS.store(0, Ordering::Relaxed);
        }
        // The check ends here (`bagcheck`, `VICTORY_DRAW_PARTS`); what the
        // pass then uploads is `bagwork`.
        part_mark(PART_BAGCHECK);
        // Counted past the mark: the counting is the measurement's, not the
        // check's.
        if is_bake && draw_parts() {
            BAKE_COUNTS[BAKE_PREDICATE].fetch_add(1, Ordering::Relaxed);
            // Which bakes are the predicate's wide half's: the evidence for
            // narrowing it, for a run to read.
            if !p.bake_shader() {
                bake_note(p, &self.targets, self.depth);
            }
        }
        if !is_bake && !(first && early_ms > 0) {
            return;
        }
        let Some((handle, heap)) = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| (h, crate::descriptor::heap(h as This)))
            .find(|(_, h)| !h.samplers())
        else {
            return;
        };
        let Some(host) = heap.host() else {
            return;
        };
        if is_bake {
            let began = std::time::Instant::now();
            let mut bake_slot = BAKE_UPLOAD.lock().unwrap_or_else(|e| e.into_inner());
            let gpu = crate::host::host();
            if bake_slot.is_none()
                && let Some(gpu) = gpu
            {
                match gpu.new_list() {
                    Ok(upload_list) => *bake_slot = Some(BakeList(upload_list)),
                    Err(e) => tracing::warn!(error = %e, "no host list for synchronous bake uploads"),
                }
            }
            let exact = bake_exact();
            if let (Some(gpu), Some(BakeList(bake_list))) = (gpu, bake_slot.as_ref()) {
                let mut sync = BakeSync { publish: Vec::new(), keep: Vec::new() };
                crate::texture::BAKING.set(exact);
                self.flush_for_bake(bake_list, host, Some(&mut sync));
                let left = bake_ms.saturating_sub(BAKED_MS.load(Ordering::Relaxed));
                let run_pass = left > 0
                    && (first
                        || !exact
                        || {
                            let (writes, noted) = host.texture_news();
                            noted || BAKE_SERVED.load(Ordering::Relaxed) != writes + 1
                        });
                let mut served = false;
                if run_pass {
                    let n = EARLY_TEXTURE_PASSES[1].fetch_add(1, Ordering::Relaxed) + 1;
                    if draw_parts() {
                        BAKE_COUNTS[BAKE_PASSES].fetch_add(1, Ordering::Relaxed);
                    }
                    if n.is_power_of_two() {
                        let [slots, due, ..] = HEAP_TEXTURES_QUEUE.each_ref().map(|c| c.load(Ordering::Relaxed));
                        tracing::info!(
                            frame,
                            bakes = n,
                            queued_at_the_last_pass = slots,
                            due_at_the_last_pass = due,
                            uploaded_so_far = HEAP_TEXTURES.load(Ordering::Relaxed),
                            "a draw of the title's decoration bake: textures picked by index are uploaded synchronously first (VICTORY_BAKE_TEXTURES_MS=0: not)"
                        );
                    }
                    BAKE_SERVED.store(0, Ordering::Relaxed);
                    PASS_BUDGET.set(Some((left, 2 << 30, true)));
                    served = Self::heap_textures(bake_list, heap, host, Some(&mut sync));
                    PASS_BUDGET.set(None);
                }
                crate::texture::BAKING.set(false);
                if bake_list.has_recorded_work() {
                    bake_list.close();
                    gpu.execute_sync_internal(bake_list);
                    bake_list.reset();
                } else if !sync.publish.is_empty() {
                    crate::host::settle_for_fence();
                }
                for (index, handle, key) in sync.publish {
                    let _ = host.publish_uploaded_slot(index, handle, key);
                }
                host.texture_views_remade();
                host.texture_slots_flip();
                drop(sync.keep);
                if run_pass && served && exact {
                    BAKE_SERVED.store(host.texture_news().0 + 1, Ordering::Relaxed);
                }
                BAKED_MS.fetch_add(began.elapsed().as_millis() as u64, Ordering::Relaxed);
                return;
            }
            // Fallback when no host GPU list can be created (e.g. headless tests).
            crate::texture::BAKING.set(exact);
            self.flush_for_bake(list, host, None);
            crate::texture::BAKING.set(false);
            let left = bake_ms.saturating_sub(BAKED_MS.load(Ordering::Relaxed));
            if left == 0 {
                return;
            }
            if !first && exact {
                let (writes, noted) = host.texture_news();
                if !noted && BAKE_SERVED.load(Ordering::Relaxed) == writes + 1 {
                    return;
                }
            }
            EARLY_TEXTURE_PASSES[1].fetch_add(1, Ordering::Relaxed);
            if draw_parts() {
                BAKE_COUNTS[BAKE_PASSES].fetch_add(1, Ordering::Relaxed);
            }
            PASS_BUDGET.set(Some((left, 2 << 30, true)));
            crate::texture::BAKING.set(exact);
            let _ = Self::heap_textures(list, heap, host, None);
            crate::texture::BAKING.set(false);
            PASS_BUDGET.set(None);
            BAKED_MS.fetch_add(began.elapsed().as_millis() as u64, Ordering::Relaxed);
            return;
        }
        let budget = if first && early_ms > 0 {
            (early_ms, 64 << 20)
        } else {
            return;
        };
        // Under its flag the pass leaves the thread that records the frame
        // (`VICTORY_TEXBAG_OFF=1`; [`Self::run_pass`]): the job is the heap and
        // the budget, a thread of ours does the pass and publishes the slots
        // when their copy has run, and this draw goes on recording. If the
        // thread is gone — it failed, panicked, or was never there — the pass
        // runs here, as it did before the switch.
        if let Some(job) = texbag_job(handle, budget.0) {
            EARLY_TEXTURE_PASSES[0].fetch_add(1, Ordering::Relaxed);
            if draw_parts() {
                BAKE_COUNTS[BAKE_FIRST].fetch_add(1, Ordering::Relaxed);
            }
            tracing::trace!(
                frame,
                ms = job.ms,
                handle = format_args!("{:#x}", job.handle),
                "the pass over textures picked by index went to its own thread"
            );
            return;
        }
        EARLY_TEXTURE_PASSES[0].fetch_add(1, Ordering::Relaxed);
        if draw_parts() {
            BAKE_COUNTS[BAKE_FIRST].fetch_add(1, Ordering::Relaxed);
        }
        PASS_BUDGET.set(Some((budget.0, budget.1, false)));
        let _ = Self::heap_textures(list, heap, host, None);
        PASS_BUDGET.set(None);
    }

    /// The queue's side of the card accounting line
    /// (`crate::resource::card_accounting`, which says what the line
    /// holds): the slots that are due, by what their texture has on the
    /// card. Off unless `VICTORY_CARD_ACCOUNTING=1`; then at the first pass
    /// that finds the card without room, and every five seconds after it.
    /// Nothing is made, uploaded or counted as used here. For 18,000 due
    /// slots: 18,000 looks at a title slot and at the texture it views, a
    /// lock each, some milliseconds of the thread that records the frame.
    fn card_accounting(
        heap: &crate::descriptor::Heap,
        host: &crate::descriptor::host::HostHeap,
        frame: u64,
        room: bool,
    ) {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var_os("VICTORY_CARD_ACCOUNTING").is_some_and(|v| v == "1")) {
            return;
        }
        // When the next line is due (0: none yet, the card has had room).
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let now = crate::host::now_ms().max(1);
        let next = NEXT.load(Ordering::Relaxed);
        // (With levels on demand the card may never be without room: the
        // lines then start with the first texture made that way.)
        let by_level = crate::tiles::STATS[4].load(Ordering::Relaxed) > 0;
        let due_now = if next == 0 { !room || by_level } else { now >= next };
        if !due_now || NEXT.compare_exchange(next, now + 5000, Ordering::Relaxed, Ordering::Relaxed).is_err() {
            return;
        }
        // Due slots; of them uploaded before; of them viewing nothing the
        // title fills; and the textures (each once) whose host copy is
        // alive, with their bytes on the card.
        let mut due = [0u64; 5];
        // Textures (each once) that never had a host copy, and ones whose
        // host copy was let go: where their memory is, and its bytes.
        let (mut never, mut gone) = (Vec::new(), Vec::new());
        let mut seen = std::collections::BTreeSet::new();
        for (index, uploaded) in host.texture_slots_all_due(frame) {
            due[0] += 1;
            due[1] += u64::from(uploaded);
            let state = match heap.handle(index).and_then(crate::descriptor::view) {
                Some(View::Placed(false, resource, desc)) if resource[0] != 1 => {
                    let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                    match crate::resource::placed_known(address, &resource) {
                        Some(texture) => crate::resource::copy_state(texture),
                        // No title texture was made for it: the pass never
                        // got as far as making one.
                        None => Some((0, crate::resource::placed_bytes(&resource).unwrap_or(0), address)),
                    }
                }
                Some(View::Shader(object, _)) if crate::resource::title_fills(object as This) => {
                    crate::resource::copy_state(object as This)
                }
                _ => None,
            };
            let Some((state, bytes, memory)) = state else {
                due[2] += 1;
                continue;
            };
            if !seen.insert(memory) {
                continue;
            }
            match state {
                2 => {
                    due[3] += 1;
                    due[4] += bytes;
                }
                1 => gone.push((memory, bytes)),
                _ => never.push((memory, bytes)),
            }
        }
        crate::resource::card_accounting(room, due, never, gone);
    }

    /// The texture side of [`State::heap_buffers`]: textures the title fills
    /// itself (streamed pages, layout-library copies) whose views sit in the
    /// view heap are created (placed textures have no host texture until
    /// something reads them) and uploaded, as a table read would do, for
    /// shaders that pick them by a computed index. Within a budget of bytes
    /// per frame and in all, and within a count of the uploads a pass starts
    /// (`VICTORY_TEXTURE_STAGE_COUNT`, 0: no count); the rest waits for later
    /// lists and frames, the slots it leaves still due.
    /// The most recently written slots first (`TextureQueue::due`); slots
    /// draws read through tables are not in the queue.
    /// shortcut: uploaded once, and again only when the title rewrites the
    /// slot. A placed texture not all mapped yet is uploaded with what is
    /// there and looked at again (1, 2, 4, ... frames later, at most about
    /// a second): uploaded again when more of it is mapped. Pages mapped
    /// in place of others, and contents changed with no descriptor write,
    /// are missed (hook the page-mapping events for those).
    /// `VICTORY_HEAP_TEXTURES=0` turns it off.
    ///
    /// No `self`: the pass reads the heap and the host heap and nothing of the
    /// draw that asked for it, so it runs where the frame's list is or on a
    /// thread of its own (`VICTORY_TEXBAG_OFF=1`; [`Self::run_pass`]).
    fn heap_textures(
        list: &HostList,
        heap: &crate::descriptor::Heap,
        host: &crate::descriptor::host::HostHeap,
        mut sync: Option<&mut BakeSync>,
    ) -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var_os("VICTORY_HEAP_TEXTURES").is_none_or(|v| v != "0")) {
            return true;
        }
        let memory = crate::host::host().and_then(|h| h.video_memory());
        // `VICTORY_TEXTURE_STAGE_MB` sets it: a backlog of tens of thousands of
        // textures (a scene's first minutes) then drains in fewer frames.
        static PER_FRAME_MB: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
        let asked = *PER_FRAME_MB.get_or_init(|| {
            std::env::var("VICTORY_TEXTURE_STAGE_MB").ok().and_then(|v| v.trim().parse::<u64>().ok())
        });
        let per_frame = match asked {
            Some(mb) => mb << 20,
            None => {
                let base = staging_budget_per_frame(memory.map(|[budget, ..]| budget));
                if crate::residency::limited_host_ram() {
                    base.min(128 << 20)
                } else {
                    base
                }
            }
        };
        static FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
        static SPENT: AtomicU64 = AtomicU64::new(0);
        let frame = crate::frame::current();
        if FRAME.swap(frame, Ordering::Relaxed) != frame {
            SPENT.store(0, Ordering::Relaxed);
        }
        // No more of them are made while the card has no room
        // (`resource::room`): by what is alive now, not by what was ever
        // staged (4 GB in all, after which later textures stayed empty for
        // the run). The ones nothing names any more are let go, which
        // makes room again: so the slots are still looked at (the pass
        // returned here, and a slot whose texture had been streamed out
        // kept its host copy for as long as the card was full).
        let mut room = crate::resource::room(memory);
        // Past the line (`room` false), new textures may still take free
        // places of the pool's partly filled blocks, which costs the card
        // nothing (`VICTORY_POOL_REUSE`, `crate::pool::reuse_room`).
        let mut reuse_only = !room && crate::pool::reuse_room();
        // Bytes uploaded by this pass since the card was last asked
        // whether it has room: asked again every 32 MiB (a pass may upload
        // 192 MB and more, and one asking a pass let the queue run some
        // 400 MB past its line while the world loaded: run 193).
        let mut since_asked = 0u64;
        if !room {
            HEAP_TEXTURES_FULL.fetch_add(1, Ordering::Relaxed);
            once!("textures picked by index: the card has no room for more; they wait");
        }
        let mut refused = 0;
        // Room again: the slots held back while the card was full are due
        // now (`full_card_pass`).
        if room {
            host.texture_slots_room(frame);
        }
        // Slots whose texture's memory the runtime mapped, unmapped or
        // wrote since the last pass are due again.
        host.texture_slots_remapped(frame);
        let baking = crate::texture::BAKING.get();
        if baking {
            host.texture_slots_bake_written(frame);
        }
        host.texture_slots_short(frame);
        // The slots of textures whose first level with memory (levels on
        // demand), or whose host copy for one with more levels, changed since
        // the last pass are made again from it; those whose new view's upload
        // has run are made from that.
        host.texture_views_remade();
        host.texture_slots_flip();
        // And with room, the textures whose upload left a held level
        // without the card's memory are uploaded again.
        if room {
            host.texture_slots_waiting(frame);
        }
        let required = PASS_BUDGET.get().is_some_and(|(_, _, bake)| bake);
        let (mut due, census) = host.texture_slots_due(frame, if baking { 1 << 16 } else { 4096 });
        // (Those that are due later after all that are due.)
        let on_time = due.len();
        if baking {
            let known: std::collections::HashSet<u32> = due.iter().map(|&(index, _)| index).collect();
            static AHEAD: AtomicU64 = AtomicU64::new(u64::MAX);
            let again = AHEAD.swap(frame, Ordering::Relaxed) == frame;
            let (ahead, _) = host.texture_slots_due(frame + BAKE_AHEAD[usize::from(again)], 1 << 16);
            due.extend(ahead.into_iter().filter(|(index, _)| !known.contains(index)));
        }
        HEAP_TEXTURES_WAITING.store(census[0], Ordering::Relaxed);
        for (count, now) in HEAP_TEXTURES_QUEUE.iter().zip(census) {
            count.store(now, Ordering::Relaxed);
        }
        // Where the card's memory is, and what the due slots would need
        // (`VICTORY_CARD_ACCOUNTING=1`; a line when the card first has no
        // room, and every five seconds after it).
        Self::card_accounting(heap, host, frame, room);
        // The frames in about four seconds, between 16 and 256: how long a
        // slot with nothing to upload waits at most for its next look. In
        // frames alone it was 120: four minutes at the opening cutscene's
        // half a frame per second, while the title streams by the clock.
        // (About a second before the runtime told of the memory it maps:
        // the looks are now only for what that does not tell.)
        static PASSED: AtomicU64 = AtomicU64::new(0);
        let now = crate::host::now_ms();
        let took = now.saturating_sub(PASSED.swap(now, Ordering::Relaxed)).max(1);
        let most = (4000 / took).clamp(16, 256);
        // What a table entry of a texture a shader samples says.
        let sampled = UsedResource {
            kind: ResourceType::Srv,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 8,
            user_data: 0,
            slot: 0,
        };
        // Also within a time per pass: the pass runs on a thread that
        // records the frame, and making and staging 192 MB of textures took
        // 1.6-2.2 s of each of the world's first twenty frames (run 20).
        // The rest waits for the next frames, as it does past the bytes.
        static SPAN_MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        let span = std::time::Duration::from_millis(*SPAN_MS.get_or_init(|| {
            std::env::var("VICTORY_TEXTURE_STAGE_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(250)
        }));
        // A backlog (a scene's first minutes: 22,000 slots due, 2-3 minutes of black
        // surfaces at 192 MB a frame) gets three times the bytes and the time until it
        // drains; `VICTORY_TEXTURE_CATCHUP=0` keeps the plain budget.
        static CATCHUP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let catchup = *CATCHUP.get_or_init(|| std::env::var_os("VICTORY_TEXTURE_CATCHUP").is_none_or(|v| v != "0"));
        let (per_frame, span) = if catchup && on_time >= 1024 { (per_frame * 3, span * 3) } else { (per_frame, span) };
        // A run made early (`State::early_textures`) has a budget of its
        // own: its bytes on top of what the frame has spent so far.
        // (Not `most`: that is the longest wait between looks, used below.)
        let (span, bytes_at_most) = match PASS_BUDGET.get() {
            Some((ms, bytes, _)) => {
                (std::time::Duration::from_millis(ms), SPENT.load(Ordering::Relaxed).saturating_add(bytes))
            }
            None => (span, per_frame),
        };
        // Apply the shared frame ceiling after early-pass and catch-up budgets.
        // A bake samples its inputs immediately and cannot retry that draw.
        let bytes_at_most = if required || asked.is_some() {
            bytes_at_most
        } else {
            crate::residency::prefetch_limit(
                bytes_at_most,
                crate::residency::pressured(),
                crate::residency::critical_commit(),
                crate::residency::limited_host_ram(),
                crate::texture::live_staging_bytes(),
            )
        };
        // And by a count of the uploads a pass starts (`VICTORY_TEXTURE_STAGE_COUNT`):
        // the case no byte or time budget bounded, a backlog all of whose slots
        // take the same room at once when the card has some (a bake's pass keeps
        // none back: see [`stage_count_per_pass`]). 0, the default: none.
        let count_at_most = (!required).then(stage_count_per_pass).filter(|&n| n != 0);

        let began = std::time::Instant::now();
        if sync.is_none() {
            BAKE_SERVED.store(0, Ordering::Relaxed);
        }
        let mut served = true;
        // Uploads this pass started, and the due slots the count left for the
        // next one (`HEAP_TEXTURES_PASS`, `HEAP_TEXTURES_LIMITED`).
        let mut started = 0u64;
        let mut deferred = 0u64;
        let due_total = due.len() as u64;
        for (at, (index, write)) in due.into_iter().enumerate() {
            if SPENT.load(Ordering::Relaxed) >= bytes_at_most || began.elapsed() > span {
                served = false;
                break;
            }
            // A placed texture whose memory is not mapped (not streamed in
            // yet, or streamed out again: the heap keeps tens of thousands
            // of such views) gets no host texture; looked at again soon (a
            // title writes a texture's view before its pages are mapped,
            // and the pass runs early in a frame). One of which some is
            // mapped (a texture streaming in: its smaller mips lie at the
            // start of its memory and arrive first) is uploaded with what
            // is there, and again when more is. (It was uploaded again
            // every 120 frames, changed or not; and asked by its first
            // page alone, one whose first page is the one missing counted
            // as not there.)
            // A slot uploaded whole is looked at again a few times
            // (`RECHECK_FRAMES`): the title writes a texture's view, and
            // may fill the texture's memory itself only afterwards, with
            // no descriptor write and nothing from the runtime to tell of
            // it. The host copy then kept what the memory held at the
            // first look for the rest of the run. The look reads 48 KiB;
            // only a changed texture is uploaded again.
            // Once a texture has changed without a notice, keep checking
            // it at the longest interval after the initial checks end.
            // `VICTORY_HEAP_RECHECK=0`: uploaded once, as before.
            // One found changed by such a look is looked at in the next frame
            // again: the textures left that change unnoticed are ones the
            // title paints all the time through another view of their pages
            // (all their blocks are shown at other addresses too), and each
            // was shown four frames late, over and over.
            let mut again_in = RECHECK_FRAMES[0];
            let mut changed_in_place = false;
            if let Some(mut checked) = host.texture_slot_checked(index, write) {
                let TextureRecheck { address: at, bytes: len, fingerprint, unchanged_looks, uploaded, .. } =
                    checked;
                if crate::texture::fingerprint(at, len) == fingerprint {
                    HEAP_TEXTURES_RECHECKED[0].fetch_add(1, Ordering::Relaxed);
                    match next_texture_recheck(unchanged_looks, checked.changed_in_place) {
                        Some((looks, wait)) => {
                            checked.unchanged_looks = looks;
                            host.texture_slot_recheck(index, write, frame + wait, checked);
                        }
                        None => host.texture_slot_done(index, write, None),
                    }
                    continue;
                }
                changed_in_place = true;
                if recheck_soon() {
                    again_in = 1;
                }
                let n = HEAP_TEXTURES_RECHECKED[1].fetch_add(1, Ordering::Relaxed);
                if n < 200 || n.is_multiple_of(1000) {
                    // Whether its pages are the title's at other addresses
                    // too: what is written there is told of there alone.
                    let elsewhere = crate::inplace::shown_elsewhere(at as usize & !0xffff, (at + len) as usize);
                    let first = heap.handle(index).and_then(crate::descriptor::view).map_or(0, |view| match view {
                        View::Placed(false, _, desc) => crate::resource::first_mip(&desc),
                        _ => 0,
                    });
                    tracing::warn!(
                        first_level = first,
                        blocks_shown_elsewhere = elsewhere.len(),
                        slot = index,
                        address = format_args!("{at:#x}"),
                        bytes = len,
                        frames_after_upload = frame.saturating_sub(uploaded),
                        looks = unchanged_looks,
                        changed = n + 1,
                        "a texture picked by index changed after its upload with nothing to tell of it: uploaded again"
                    );
                }
            }
            let schedule_recheck = |address, bytes| {
                host.texture_slot_recheck(
                    index,
                    write,
                    frame + again_in,
                    TextureRecheck {
                        address,
                        bytes,
                        fingerprint: crate::texture::fingerprint(address, bytes),
                        unchanged_looks: 0,
                        uploaded: frame,
                        changed_in_place,
                    },
                );
            };
            let mut partly = None;
            let mut there = None;
            if let Some(View::Placed(false, resource, desc)) = heap.handle(index).and_then(crate::descriptor::view) {
                let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                let first = crate::resource::first_mip(&desc);
                let len = crate::resource::placed_bytes_from(&resource, first).unwrap_or(1);
                let mapped = crate::texture::mapped_bytes(address as *const u8, len as usize);
                if mapped == 0 {
                    HEAP_TEXTURES_AWAY.fetch_add(1, Ordering::Relaxed);
                    // Streamed out: what the slot showed is let go.
                    host.texture_slot_gone(index);
                    host.texture_slot_later(index, write, frame, most);
                    continue;
                }
                host.texture_slot_here(index);
                there = Some(mapped);
                if mapped < len {
                    if mapped <= host.texture_slot_mapped(index) {
                        HEAP_TEXTURES_PARTLY[0].fetch_add(1, Ordering::Relaxed);
                        host.texture_slot_later(index, write, frame, most);
                        continue;
                    }
                    if !crate::texture::committed(address as *const u8, 1) {
                        HEAP_TEXTURES_PARTLY[2].fetch_add(1, Ordering::Relaxed);
                    }
                    partly = Some(mapped);
                }
            }
            // A texture object the host renders to or writes holds the
            // host's own contents: nothing to bring up to date, and this
            // pass is no use of it (its host copy is made when something
            // uses it, and its slots then: `descriptor::make_waiting`).
            if let Some(View::Shader(object, _)) = heap.handle(index).and_then(crate::descriptor::view)
                && crate::resource::buffer_bytes(object as This).is_none()
                && !crate::resource::title_fills(object as This)
            {
                host.texture_slot_done(index, write, None);
                continue;
            }
            // From here on a host texture is made: not without room. The
            // slot stays due.
            // Not so a slot already made from this very view: its host
            // texture exists, and uploading it again takes none of the
            // card's memory. It was refused all the same, so a texture the
            // title filled after its first upload kept its empty host copy
            // from the moment the card reached the line, which is the first
            // world frame in eight launches of nine: the same slots were
            // found changed again at every pass and never uploaded (run
            // 179: 33,000 such findings), and the main character's face
            // had its colour only in the launches that entered the world
            // under the line. `VICTORY_REUPLOAD_WHEN_FULL=0`: refused, as
            // before. (With places free in the pool's blocks a new one is
            // tried there: `reuse_only`.)
            if !room && !reuse_only {
                let has_its_texture = reupload_when_full()
                    && heap.handle(index).is_some_and(|handle| host.texture_slot_made_from(index, handle));
                if !has_its_texture {
                    refused += 1;
                    if full_card_pass() {
                        // Held back for the frames of about four seconds
                        // (`most`), or until the card has room; the pass
                        // goes on, within a count that bounds one pass.
                        host.texture_slot_held(index, write, frame + most);
                        if refused > 1024 {
                            break;
                        }
                    } else if refused > 256 {
                        break;
                    }
                    continue;
                }
                let n = HEAP_TEXTURES_REUPLOADED_FULL.fetch_add(1, Ordering::Relaxed) + 1;
                if n == 1 || n.is_multiple_of(500) {
                    tracing::info!(
                        so_far = n,
                        slot = index,
                        "a texture already on the card is brought up to date although the card has no room for new ones"
                    );
                }
            }
            // Gate new host texture creation / staging on commit reserve after
            // `mapped == 0` reclamation (`texture_slot_gone`) has run, and
            // before mirroring a slot to an unuploaded texture.
            if !crate::residency::admit_texture_pass(required) {
                served = false;
                break;
            }
            // Past the line, what this slot makes is held to the pool's
            // partly filled blocks (no block is made, nothing outside the
            // pool); a texture that finds no free place there is held back as
            // one the card has no room for (`VICTORY_POOL_REUSE`). `true`:
            // the pass has held back as many as one may, as in the branch
            // above, and stops there.
            let _reuse = crate::pool::reuse_only_while(reuse_only);
            let _ = crate::pool::take_reuse_deferred();
            let held_back = |host: &crate::descriptor::host::HostHeap, refused: &mut u32| -> bool {
                *refused += 1;
                if full_card_pass() {
                    // Held back for the frames of about four seconds
                    // (`most`), or until the card has room.
                    host.texture_slot_held(index, write, frame + most);
                    crate::pool::reuse_held();
                    return *refused > 1024;
                }
                *refused > 256
            };
            // A slot that shows the texture by an earlier view of it (one
            // from another level) goes on doing so until the upload of what
            // the new one shows has run.
            let sync_bake = sync.is_some();
            let shows_other = !baking
                && !sync_bake
                && crate::resource::held_only()
                && heap.handle(index).is_some_and(|handle| host.texture_slot_shows_other(index, handle));
            // A slot that shows nothing of it yet, or something else, shows it
            // when the upload has run too.
            let late = !shows_other
                && !baking
                && !sync_bake
                && crate::descriptor::host::show_after()
                && heap.handle(index).is_some_and(|handle| !host.texture_slot_made_from(index, handle));
            let (view, bake_key) = if sync_bake {
                match heap.handle(index).and_then(|handle| host.prepare_bake_slot(index, handle)) {
                    Some((view, key)) => (Some(view), Some(key)),
                    None => (None, None),
                }
            } else {
                let view = heap.handle(index).and_then(|handle| {
                    if shows_other || late { crate::descriptor::view(handle) } else { host.mirror(index, handle, true) }
                });
                (view, None)
            };
            let at_once = || {
                if (late || bake_key.is_some()) && let Some(handle) = heap.handle(index) {
                    let _ = host.mirror(index, handle, true);
                }
            };
            let placed = view.as_ref().and_then(crate::descriptor::host::placed_texture);
            if crate::pool::take_reuse_deferred() {
                if held_back(host, &mut refused) {
                    break;
                }
                continue;
            }
            if crate::residency::upload_refused() {
                served = false;
                break;
            }
            let resource = match placed.as_ref().or(view.as_ref()) {
                Some(&View::Shader(resource, _)) => resource as This,
                _ => {
                    at_once();
                    // (Past the line: a view that found no free place in the
                    // pool's blocks is held back, not done without one.)
                    if crate::pool::take_reuse_deferred() {
                        if held_back(host, &mut refused) {
                            break;
                        }
                        continue;
                    }
                    host.texture_slot_done(index, write, None);
                    continue;
                }
            };
            let texture = crate::resource::host_resource(resource);
            if crate::pool::take_reuse_deferred() {
                if held_back(host, &mut refused) {
                    break;
                }
                continue;
            }
            if crate::residency::upload_refused() {
                served = false;
                break;
            }
            let title_fills = texture.is_some_and(crate::texture::title_written);
            if !title_fills {
                at_once();
                if crate::pool::take_reuse_deferred() {
                    if held_back(host, &mut refused) {
                        break;
                    }
                    continue;
                }
                // a render target, a depth or unordered access texture: the host's own
                host.texture_slot_done(index, write, None);
                continue;
            }
            // A texture that has a staging buffer now is one draws read
            // through a table: they upload it, and check it at every
            // submission that samples it.
            let tabled = crate::texture::is_staged(resource);
            // The host copy holds these very bytes: nothing to upload.
            let first = match (&placed, &view) {
                (Some(_), Some(View::Placed(_, _, desc))) => crate::resource::first_mip(desc),
                _ => 0,
            };
            let same = !tabled && crate::texture::unchanged(resource, first);
            if same {
                HEAP_TEXTURES_SAME.fetch_add(1, Ordering::Relaxed);
                if let (Some(sync), Some(key), Some(handle)) = (sync.as_deref_mut(), bake_key, heap.handle(index)) {
                    if let Some(copy) = crate::resource::host_copy(resource) {
                        sync.keep.push(copy);
                    }
                    sync.publish.push((index, handle, key));
                } else {
                    if shows_other && let Some(handle) = heap.handle(index) {
                        let _ = host.mirror(index, handle, true);
                    }
                    // Its bytes are in, or on the way there in a list before.
                    if late && texture.is_some_and(crate::pool::fresh) && !crate::texture::ahead::there(resource) {
                        if let Some(handle) = heap.handle(index) {
                            host.texture_slot_show_after(list, index, handle);
                        }
                    } else {
                        at_once();
                    }
                }
                // (Past the line: a slot whose view found no free place in
                // the pool's blocks is held back, not done without one.)
                if crate::pool::take_reuse_deferred() {
                    if held_back(host, &mut refused) {
                        break;
                    }
                    continue;
                }
                let again = partly.map(|mapped| (frame + 1, mapped));
                let memory = if again.is_none() && heap_recheck() { crate::texture::title_span(resource, first) } else { None };
                match memory {
                    Some((at, len)) => schedule_recheck(at, len),
                    None => host.texture_slot_done(index, write, again),
                }
                continue;
            }
            // From here on a texture is uploaded: this slot starts one. Past
            // the count of the pass (`VICTORY_TEXTURE_STAGE_COUNT`), no more
            // start: the slots behind stay due, in the queue's order, and the
            // pass that follows takes them first (nothing is marked as looked
            // at or passed over: they are never taken out of the queue). The
            // pass has not served a bake that asked.
            if let Some(limit) = count_at_most
                && started >= limit
            {
                deferred = due_total.saturating_sub(at as u64);
                served = false;
                break;
            }
            started += 1;
            // The first upload of a texture no list has used: on a queue of
            // its own, and the slot shows it as soon as that has run.
            let ahead = if late && !tabled && texture.is_some_and(crate::pool::fresh) {
                crate::texture::ahead::take(resource, first, there.filter(|_| partly.is_none()).unwrap_or(u64::MAX))
            } else {
                None
            };
            if let Some(ahead) = &ahead {
                use crate::texture::ahead::Taken;
                let (Taken::New(job) | Taken::Known(job)) = ahead;
                if let Some(handle) = heap.handle(index) {
                    host.texture_slot_show_ahead(job, index, handle);
                }
                if let Taken::New(job) = ahead {
                    crate::texture::ahead::send(job);
                }
            }
            if ahead.is_none() && crate::residency::upload_refused() {
                served = false;
                break;
            }
            let late = late && ahead.is_none();
            let _ = crate::residency::take_staging_deferred();
            if let Some(view) = &view
                && ahead.is_none()
            {
                // (What was found mapped of it a moment ago is not asked
                // again, unless the host copy may need more.)
                crate::texture::PICKING.set(Some(there.filter(|_| partly.is_none()).unwrap_or(u64::MAX)));
                readable(list, sampled.kind, view);
                crate::texture::PICKING.set(None);
            }
            // A failed or deferred staging allocation leaves this slot due.
            // Publishing it or marking it served would lose the only retry for
            // some materials.
            if ahead.is_none()
                && (crate::residency::take_staging_deferred() || crate::residency::upload_refused())
            {
                served = false;
                break;
            }
            if let (Some(sync), Some(key), Some(handle)) = (sync.as_deref_mut(), bake_key, heap.handle(index)) {
                if let Some(copy) = crate::resource::host_copy(resource) {
                    sync.keep.push(copy);
                }
                sync.publish.push((index, handle, key));
            }
            if shows_other && let Some(handle) = heap.handle(index) {
                host.texture_slot_flip(list, index, handle);
            }
            if late && let Some(handle) = heap.handle(index) {
                host.texture_slot_show_after(list, index, handle);
            }
            #[cfg(feature = "diagnostics")]
            if crate::book::on()
                && let Some(texture) = texture.filter(|t| crate::pool::fresh(t))
            {
                use windows::core::Interface;
                let raw = texture.as_raw() as usize;
                let asked = crate::host::submissions();
                list.defer_host(move || {
                    let (started, finished) = crate::host::submissions();
                    crate::book::note(raw, || {
                        format!(
                            "; upload for slot {index} recorded at submissions {asked:?}, sent as submission {started} (finished {finished}) at {:.3} s",
                            crate::host::now_ms() as f64 / 1e3
                        )
                    });
                });
            }
            // A texture view the host refuses removes the device: name it.
            static GONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !GONE.load(Ordering::Relaxed)
                && let Some(why) = crate::descriptor::host::device_removed()
            {
                GONE.store(true, Ordering::Relaxed);
                let text: String = format!("{view:?}").chars().take(300).collect();
                tracing::error!(why, slot = index, "the host device went while textures picked by index were made ready; last: {text}");
                crate::host::log_removal_context();
                return false;
            }
            let (bytes, whole) = crate::texture::staged(resource, there.is_none()).unwrap_or((0, true));
            // Not all of it there: looked at again next frame, and from
            // then on as a slot with nothing new (a placed texture: until
            // more of it is mapped; a texture object at an address the
            // title mapped: again in 120 frames, as before).
            let again = match partly {
                Some(mapped) => Some((frame + 1, mapped)),
                None => (!whole).then_some((frame + 120, 0)),
            };
            if again.is_some() {
                HEAP_TEXTURES_PARTLY[1].fetch_add(1, Ordering::Relaxed);
            }
            if tabled {
                // Nothing was staged here, so nothing is counted or spent,
                // and the staging buffer stays: taking it away made the
                // next draw that reads the texture through a table stage,
                // detile and upload all of it once more.
                HEAP_TEXTURES_TABLED.fetch_add(1, Ordering::Relaxed);
                host.texture_slot_done(index, write, again);
                continue;
            }
            // Uploaded: the list holds the staging buffer until it has run;
            // a table read, or the next look at a texture not all mapped
            // yet, makes it anew. (Kept for those until now: every partly
            // streamed texture of the heap held a staging buffer of its full
            // size for good.)
            let memory = if again.is_none() && heap_recheck() {
                crate::texture::staged_memory(resource)
            } else {
                None
            };
            crate::texture::unstage(resource);
            SPENT.fetch_add(bytes, Ordering::Relaxed);
            since_asked += bytes;
            if (room || reuse_only) && since_asked >= 32 << 20 {
                since_asked = 0;
                room = crate::resource::room(crate::host::host().and_then(|h| h.video_memory()));
                reuse_only = !room && crate::pool::reuse_room();
            }
            HEAP_TEXTURE_BYTES.fetch_add(bytes, Ordering::Relaxed);
            HEAP_TEXTURES.fetch_add(1, Ordering::Relaxed);
            match memory {
                // Whole and uploaded: looked at again (see above).
                Some((at, len)) => schedule_recheck(at, len),
                None => host.texture_slot_done(index, write, again),
            }
        }
        if sync.is_none() && baking && served {
            BAKE_SERVED.store(host.texture_news().0 + 1, Ordering::Relaxed);
        }
        // What the count of the pass did, beside the queue's line
        // (`textures picked by index, the queue: ...`): the uploads it
        // started, the due slots it left for the next pass, the queue as it
        // found it. Once every five seconds while it holds slots back.
        if let Some(limit) = count_at_most {
            HEAP_TEXTURES_PASS[0].store(started, Ordering::Relaxed);
            HEAP_TEXTURES_PASS[1].store(deferred, Ordering::Relaxed);
            if deferred != 0 {
                HEAP_TEXTURES_LIMITED[0].fetch_add(1, Ordering::Relaxed);
                HEAP_TEXTURES_LIMITED[1].fetch_add(deferred, Ordering::Relaxed);
            }
            static LOGGED: AtomicU64 = AtomicU64::new(0);
            let at_ms = crate::host::now_ms();
            let before = LOGGED.load(Ordering::Relaxed);
            if at_ms.saturating_sub(before) >= 5000
                && LOGGED
                    .compare_exchange(before, at_ms, Ordering::Relaxed, Ordering::Relaxed)
                    .is_ok()
            {
                let [queued, due, away, partly, oldest] = census;
                tracing::info!(
                    limit,
                    uploads_started = started,
                    deferred_by_the_count = deferred,
                    bytes = SPENT.load(Ordering::Relaxed) >> 20,
                    "textures picked by index, the pass under a count: {started} uploads started, {deferred} due slots left \
                     for the next pass ({queued} in the queue, {due} of them due, the oldest written {oldest} frames ago, \
                     {away} waiting for their memory, {partly} uploaded in part); since the start: {} passes held back, \
                     {} slots left by them (VICTORY_TEXTURE_STAGE_COUNT=0: no count)",
                    HEAP_TEXTURES_LIMITED[0].load(Ordering::Relaxed),
                    HEAP_TEXTURES_LIMITED[1].load(Ordering::Relaxed)
                );
            }
        }
        served
    }

    /// For the frame listing, after a dropped dispatch's line: its group
    /// counts and the compute root arguments it was recorded with (root
    /// constants as hex dwords, root views with the title buffer they
    /// point into). A program that does not translate has no bindings to
    /// list; these say which memory it would have read and written (the
    /// ray-tracing structure builder passes its buffers this way).
    #[cfg(feature = "diagnostics")]
    fn list_dropped_roots(&self, groups: [u32; 3]) {
        crate::capture::op(0, || {
            use std::fmt::Write;
            let [x, y, z] = groups;
            let mut text = format!("  its roots ({x}x{y}x{z}):");
            for (slot, root) in self.compute.iter().enumerate() {
                match root {
                    Root::None => {}
                    Root::Table(a) => {
                        let _ = write!(text, " {slot}=table {a:#x}");
                    }
                    Root::Constants(v) => {
                        let _ = write!(text, " {slot}=constants {:x?}", &v[..v.len().min(48)]);
                    }
                    Root::View(a) => {
                        let _ = write!(text, " {slot}=view {a:#x}");
                        match crate::shadow::extent(*a) {
                            Some((start, len)) => {
                                let _ = write!(text, " in buffer {start:#x}+{len:#x}");
                            }
                            None => text.push_str(" in no buffer"),
                        }
                    }
                }
            }
            text
        });
    }

    /// Diagnostics: what kind of dispatch `p` is, for the stamps around it.
    #[cfg(feature = "diagnostics")]
    fn stamp_kind(&self, p: &HostPipeline) -> crate::host::rtstamps::Kind {
        use crate::host::rtstamps::Kind;
        if crate::pipeline::is_builder(self.pipeline as This) {
            Kind::Builder
        } else if p.stages.iter().any(|s| s.translated().host.root_srvs.contains(&victory_shader::emit::SLOT_MEMORY)) {
            Kind::Walks
        } else {
            Kind::Other
        }
    }

    /// Runs a dispatch on the host.
    pub(crate) fn dispatch(&mut self, list: &HostList, x: u32, y: u32, z: u32, flags: u32) {
        // It may write the arguments a window holds clamped.
        self.window = None;
        #[cfg(feature = "diagnostics")]
        if crate::pipeline::is_skipped(self.pipeline as This) {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            crate::pipeline::note_drop(self.pipeline as This);
            return;
        }
        // The ray-tracing structure builder's stages run all or none.
        if crate::pipeline::is_builder(self.pipeline as This) && !crate::pipeline::builder_runs() {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            {
                crate::pipeline::note_why("a stage of the ray-tracing structure builder, which is off".to_owned());
                self.list_dropped_roots([x, y, z]);
            }
            return;
        }
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            once!(
                pipeline = format_args!("{:#x}", self.pipeline),
                "a dispatch without a host pipeline dropped"
            );
            DROPPED.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            {
                crate::pipeline::note_drop(self.pipeline as This);
                self.list_dropped_roots([x, y, z]);
            }
            return;
        };
        if !p.compute {
            once!("a dispatch with a graphics pipeline");
            return;
        }
        // A frame cache left out of this frame (`VICTORY_CACHE_EVERY`): the
        // command is not recorded at all, so the list pays no front for it
        // and what reads the cache's image reads the one the last frame that
        // ran it wrote. Nothing else of the pipeline is touched: the shader
        // and pipeline keys are the title's.
        if p.stages.first().is_some_and(|s| s.shader.cached) {
            let skipped = crate::throttle::skip_now();
            crate::throttle::note(skipped);
            if skipped {
                return;
            }
        }
        self.march(list, p);
        if !self.bind(list, p, true) {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            // A stage of the structure builder that cannot be bound is a
            // dropped stage: the others stop too.
            if crate::pipeline::is_builder(self.pipeline as This) {
                crate::pipeline::builder_rests("one of its dispatches could not be bound");
            }
            return;
        }
        // The loop marker's counters, read and said once a second from the
        // dispatches themselves (`VICTORY_LOOP_MARK`; nothing without it).
        crate::loop_mark::tick();
        #[cfg(feature = "diagnostics")]
        list.note_op(|| self.op_text(format!("dispatch {x}x{y}x{z}"), true));
        #[cfg(feature = "diagnostics")]
        if crate::pipeline::is_builder(self.pipeline as This) {
            crate::capture::op(list as *const _ as usize, || format!("builder {}", p.name));
            self.list_dropped_roots([x, y, z]);
        }
        // Counted in threads: whole groups of them, and the program is told
        // how many of the last one run, where it asks (its `bind` set that to
        // all of them).
        let size = (flags & THREAD_DIMENSIONS != 0 && thread_dimensions())
            .then(|| p.stages.first().and_then(|s| s.translated().threads))
            .flatten();
        let threads = [x, y, z];
        let [x, y, z] = size.map_or(threads, |size| dispatch_groups(threads, size));
        if size.is_some() {
            if !crate::pipeline::is_builder(self.pipeline as This) {
                once!(pipeline = p.name, "a dispatch counted in threads that is not the structure builder's");
            }
            if let Some((param, word)) = compute_word(p, victory_shader::emit::USER_DISPATCH_THREADS_X) {
                // SAFETY: an open list; the root signature has the word.
                unsafe { list.list.SetComputeRoot32BitConstant(param, threads[0], word) };
            }
        }
        note_defrag(p, Some(u64::from(x) * u64::from(y) * u64::from(z)));
        #[cfg(feature = "diagnostics")]
        let stamp = crate::host::rtstamps::before(&list.list);
        // SAFETY: an open list with everything set.
        unsafe { list.list.Dispatch(x, y, z) };
        #[cfg(feature = "diagnostics")]
        if stamp.is_some() {
            crate::host::rtstamps::after(&list.list, stamp, self.stamp_kind(p), p.pso.as_raw() as usize, &p.name);
        }
        self.buffers_written(list);
        DISPATCHED.fetch_add(1, Ordering::Relaxed);
        if let Some(role) = p.stages.first().and_then(|s| s.shader.ambient)
            && crate::ambient::on()
            && self.ambient(list, p, role)
        {
            self.host_pipeline = 0;
            self.host_roots[1] = 0;
        }
    }

    /// Before a dispatch of `p` that reads the in-scatter marched along rays
    /// (`crate::ambient::MARCH`), with `VICTORY_AMBIENT_MARCH` on: that image
    /// held to the light of the room. Every such dispatch, not once a frame:
    /// the clamp changes nothing the second time, and a frame may gather
    /// twice. The list then has our heap, root signature and pipeline, so
    /// `bind` sets the title's again.
    fn march(&mut self, list: &HostList, p: &HostPipeline) {
        use crate::ambient::{MARCH, Role};
        let Some(s) = p.stages.first().filter(|s| s.shader.ambient == Some(Role::March)) else {
            return;
        };
        if crate::ambient::march() == 0.0 || !crate::ambient::on() {
            return;
        }
        let mut any = false;
        for (slot, offset) in MARCH {
            let reads = s.translated().used.iter().any(|u| {
                u.kind == ResourceType::Srv && u.root == RootType::Table && (u.slot, u.table_offset_dwords) == (slot, offset)
            });
            let Some(Root::Table(table)) = self.roots_ref(true).get(usize::from(slot)) else {
                continue;
            };
            if reads
                && let Some(View::Shader(r, _)) = crate::descriptor::view(table + u64::from(offset) * 4)
                && r != 0
            {
                any |= crate::ambient::clear_march(list, r as This);
            }
        }
        if any {
            self.host_pipeline = 0;
            self.host_roots = [0; 2];
            self.host_heaps_set = false;
        }
    }

    /// The stand-in for the indirect light after a dispatch of `p`
    /// (`crate::ambient`). Whether it recorded anything.
    fn ambient(&self, list: &HostList, p: &HostPipeline, role: crate::ambient::Role) -> bool {
        use crate::ambient::{AIR, DEPTH, LIGHT, RADIANCE, Role, Views};
        let Some(t) = p.stages.first().map(|s| s.translated()) else {
            return false;
        };
        let Some(heap) = (self.heaps[0] != 0).then(|| crate::descriptor::heap(self.heaps[0] as This).host()).flatten()
        else {
            return false;
        };
        let entry = |kind: ResourceType, (slot, offset): (u8, u32)| {
            t.used.iter().find(|u| {
                u.kind == kind && u.root == RootType::Table && (u.slot, u.table_offset_dwords) == (slot, offset)
            })?;
            let Some(Root::Table(table)) = self.roots_ref(true).get(usize::from(slot)) else {
                return None;
            };
            let resource = match crate::descriptor::view(table + u64::from(offset) * 4)? {
                View::Shader(r, _) | View::Unordered(r, ..) => r,
                _ => return None,
            };
            let start = match self.ambient_tables.iter().find(|m| m.0 == slot) {
                Some(m) => m.1,
                None => self.user_value(true, slot, RootType::Table, 0),
            };
            let host = crate::resource::host_resource(resource as This)?;
            // SAFETY: a live resource.
            let desc = unsafe { host.GetDesc() };
            Some((desc, heap.gpu_handle((start + offset * 4) / 32)))
        };
        let at = match role {
            Role::Resolve => LIGHT,
            Role::Radiance => RADIANCE,
            Role::Air => AIR,
            // (Before its dispatch: `State::march`.)
            Role::March => return false,
        };
        let image = entry(ResourceType::Uav, at);
        let depth = match role {
            Role::Resolve => entry(ResourceType::Srv, DEPTH),
            Role::Radiance | Role::Air | Role::March => image,
        };
        let (Some((of, image)), Some((seen, depth))) = (image, depth) else {
            once!(?role, "no stand-in for the indirect light: other tables");
            return false;
        };
        // (R32_UINT holding R9G9B9E5; R11G11B10_FLOAT.)
        let format = if role == Role::Resolve { 42 } else { 26 };
        let volume = of.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
        if of.Format.0 != format || (seen.Width, seen.Height) != (of.Width, of.Height) || volume != (role == Role::Air) {
            once!(?role, format = of.Format.0, "no stand-in for the indirect light: another image");
            return false;
        }
        crate::ambient::after(list, role, &Views {
            image,
            depth,
            size: [of.Width as u32, of.Height],
            slices: u32::from(of.DepthOrArraySize),
        })
    }

    /// What a draw or dispatch runs, for the device-removed report
    /// (diagnostics): the pipeline, then per stage the user data it gets
    /// (with the view at that heap index, if one is), the host addresses
    /// of its root views and the views its tables name.
    #[cfg(feature = "diagnostics")]
    fn op_text(&self, kind: String, compute: bool) -> String {
        use std::fmt::Write;
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return kind;
        };
        let mut text = format!("{kind} {}", p.name);
        // What it draws into (a dispatch writes through its views below).
        if !compute {
            let described = |t: usize| {
                crate::resource::host_made(t as This).map(|r| {
                    // SAFETY: a live resource.
                    let d = unsafe { r.GetDesc() };
                    format!("{t:#x} {}x{} f{}", d.Width, d.Height, d.Format.0)
                })
            };
            let targets: Vec<String> = self.targets.iter().filter_map(|&t| described(t)).collect();
            let _ = write!(text, " targets {targets:?} depth {:?} state [{}]", described(self.depth), p.state);
            // The title's scissor and viewport at this draw (the first of
            // each): the title draws what it sees through a
            // portal (a window, from inside a room) under the portal's
            // rectangle, and the listing did not say which draws those are.
            if let Some(r) = self.scissors.first() {
                let _ = write!(text, " scissor [{} {} {} {}]", r.left, r.top, r.right, r.bottom);
            }
            if let Some(v) = self.viewports.first() {
                let _ = write!(
                    text,
                    " viewport [{} {} {} {} depth {}..{}]",
                    v.TopLeftX, v.TopLeftY, v.Width, v.Height, v.MinDepth, v.MaxDepth
                );
            }
        }
        let views = (self.heaps[0] != 0)
            .then(|| crate::descriptor::heap(self.heaps[0] as This).host())
            .flatten();
        for stage in &p.stages {
            let t = stage.translated();
            let _ = write!(text, " | {}:", stage.shader.hash);
            for u in &t.host.user_data {
                let v = match u.root {
                    RootType::Other(kind) => self.host_word(compute, kind, u.slot, u.dword, None, false),
                    _ => self.user_value(compute, u.slot, u.root, u.dword),
                };
                let _ = write!(text, " u{}={v:#x}", u.index);
                let index = if u.root == RootType::Table { v / 32 } else { v };
                if let Some(slot) = views.and_then(|h| h.describe_slot(index)) {
                    let _ = write!(text, " [heap {index}: {slot}]");
                }
            }
            for &(slot, _) in stage.root_cbvs.iter().chain(&stage.root_srvs).chain(&stage.root_uavs) {
                if let Some(Root::View(address)) = self.roots_ref(compute).get(usize::from(slot)) {
                    let host = crate::shadow::find(*address, 1)
                        .map(|s| (s.gpu(*address), s.left(*address)));
                    let _ = write!(text, " root{slot}={address:#x} host {host:#x?}");
                }
            }
        }
        let _ = write!(text, " tables {:?}", self.reads(compute));
        if !compute && !list_slots().is_empty() {
            text.push_str(&self.slots_text());
        }
        text
    }

    /// For the frame listing, after a draw whose shader `VICTORY_LIST_SLOTS`
    /// names: the heap slots it will pick textures from by index, and what
    /// the title and the host hold there (one `~slot` line each), with the
    /// words they were read from (`~raw` lines, to decode offline what is
    /// not decoded here).
    ///
    /// Where the slots are, for the title's character shaders
    /// (`PS_DeferredPedTexturedNC`, from their native code): in the small
    /// buffers and constants of the draw's own table (every word of those
    /// that names a texture view gets a line); in the material record, at
    /// the byte offset the draw's constants (table 1, dword 56) hold at
    /// 0x1c, of the buffer at table 0, dword 160; and in the record at the
    /// byte offset the second root constant holds of the buffer at table 0,
    /// dword 688. A word that is a small number by chance and names a
    /// texture gets a line too.
    #[cfg(feature = "diagnostics")]
    fn slots_text(&self) -> String {
        use std::fmt::Write;
        const MATERIALS: u32 = 160;
        const GLOBAL: u32 = 688;
        const DRAW_CONSTANTS: u32 = 56;
        let wanted = list_slots();
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return String::new();
        };
        let Some(stage) = p.stages.iter().find(|s| wanted.iter().any(|w| s.shader.hash.starts_with(w.as_str())))
        else {
            return String::new();
        };
        let Some(heap) = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())
        else {
            return String::new();
        };
        let t = stage.translated();
        let mut text = String::new();
        let entry = |slot: u8, dwords: u32| -> Option<View> {
            let Some(Root::Table(table)) = self.roots_ref(false).get(usize::from(slot)) else {
                return None;
            };
            crate::descriptor::view(table + u64::from(dwords) * 4)
        };
        let mut material = None;
        for u in t.used.iter().filter(|u| u.root == RootType::Table && u.kind != ResourceType::Sampler) {
            let label = format!("s{}+{}", u.slot, u.table_offset_dwords);
            let Some(view) = entry(u.slot, u.table_offset_dwords) else {
                let _ = write!(text, "\n    ~table {label} no view");
                continue;
            };
            let range = match &view {
                View::Constant(address, size) => Some((*address, u64::from(*size))),
                other => crate::descriptor::host::buffer_range(other),
            };
            match range {
                // A small buffer or constants: its words.
                Some((address, len)) if len <= 2048 => {
                    Self::slot_words(&mut text, heap, &label, address, len as usize);
                    if u.slot == 1 && u.table_offset_dwords == DRAW_CONSTANTS && len >= 0x20 {
                        let mut word = [0u8; 4];
                        if crate::host::read_into((address + 0x1c) as *const u8, &mut word) {
                            material = Some(u32::from_le_bytes(word));
                        }
                    }
                }
                Some(_) => {}
                // A texture read through the table: the title slot it sits in.
                None => {
                    let Some(Root::Table(table)) = self.roots_ref(false).get(usize::from(u.slot)) else {
                        continue;
                    };
                    match heap.index(table + u64::from(u.table_offset_dwords) * 4) {
                        Some(index) => text.push_str(&Self::slot_line(heap, &format!("table:{label}"), 0, index)),
                        None => {
                            let _ = write!(text, "\n    ~table {label} title=[{}]", view_state(Some(&view)));
                        }
                    }
                }
            }
        }
        let uses = |slot: u8, dwords: u32| {
            t.used.iter().any(|u| u.root == RootType::Table && u.slot == slot && u.table_offset_dwords == dwords)
        };
        if let Some(at) = material
            && uses(0, MATERIALS)
            && let Some((base, len)) = entry(0, MATERIALS).as_ref().and_then(crate::descriptor::host::buffer_range)
        {
            let at = u64::from(at);
            let _ = write!(text, "\n    ~material record at {at:#x} of the buffer at {base:#x} bytes {len}");
            if at + 64 <= len {
                Self::slot_words(&mut text, heap, "M", base + at, 64);
            }
            if at + 1936 + 512 <= len {
                Self::slot_words(&mut text, heap, "M+1936", base + at + 1936, 512);
            }
        }
        if uses(0, GLOBAL)
            && let Some(slot) = t.used.iter().find(|u| u.root == RootType::Constants).map(|u| u.slot)
            && let Some(Root::Constants(words)) = self.roots_ref(false).get(usize::from(slot))
            && let Some(&at) = words.get(1)
            && let Some((base, len)) = entry(0, GLOBAL).as_ref().and_then(crate::descriptor::host::buffer_range)
        {
            let at = u64::from(at);
            let _ = write!(text, "\n    ~root constants {words:08x?}: record at {at:#x} of the buffer at {base:#x} bytes {len}");
            if at + 64 <= len {
                Self::slot_words(&mut text, heap, "G", base + at, 64);
            }
        }
        text
    }

    /// Up to 512 bytes of title memory at `address` as hex words (a `~raw`
    /// line), and a `~slot` line for every word of them that names a
    /// texture view in `heap`.
    #[cfg(feature = "diagnostics")]
    fn slot_words(text: &mut String, heap: &crate::descriptor::Heap, label: &str, address: u64, len: usize) {
        use std::fmt::Write;
        let mut bytes = vec![0u8; len.min(512) & !3];
        if bytes.is_empty() || !crate::host::read_into(address as *const u8, &mut bytes) {
            let _ = write!(text, "\n    ~raw {label} at {address:#x} bytes {len}: unreadable");
            return;
        }
        let words: Vec<u32> =
            bytes.chunks_exact(4).map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]])).collect();
        let _ = write!(text, "\n    ~raw {label} at {address:#x} bytes {len}:");
        for w in &words {
            let _ = write!(text, " {w:08x}");
        }
        for (i, &index) in words.iter().enumerate() {
            let names = index != 0
                && heap
                    .handle(index)
                    .and_then(crate::descriptor::view)
                    .as_ref()
                    .is_some_and(crate::descriptor::host::is_texture_view);
            if names {
                text.push_str(&Self::slot_line(heap, label, i * 4, index));
            }
        }
    }

    /// One `~slot` line: where the slot number was read (`from`, byte
    /// `at`), what the title's heap holds in slot `index` with the state
    /// of that texture ([`view_state`]), what the host slot was made from,
    /// and what the queue of textures picked by index knows of it.
    #[cfg(feature = "diagnostics")]
    fn slot_line(heap: &crate::descriptor::Heap, from: &str, at: usize, index: u32) -> String {
        let title = heap.handle(index).and_then(crate::descriptor::view);
        let host: String = heap
            .host()
            .and_then(|h| h.describe_slot(index))
            .unwrap_or_else(|| "none".into())
            .chars()
            .take(90)
            .collect();
        let queue = match heap.host() {
            Some(h) => h.texture_slot_state(index, crate::frame::current()),
            None => "no host heap".into(),
        };
        format!(
            "\n    ~slot from={from}+{at:#x} slot={index} title=[{}] host=[{host}] queue=[{queue}]",
            view_state(title.as_ref())
        )
    }

    /// A mesh draw under `VICTORY_MESH_TEST=scissor` rasterises one pixel:
    /// the scissors before it (`on`), the title's after it.
    fn mesh_scissor(&self, list: &HostList, on: bool) {
        if mesh_test() != 2 {
            return;
        }
        if on {
            let one = RECT { left: 0, top: 0, right: 1, bottom: 1 };
            crate::draw::scissors(list, &vec![one; self.scissors.len().max(1)]);
        } else if !self.scissors.is_empty() {
            crate::draw::scissors(list, &self.scissors);
        }
    }

    /// Runs a mesh dispatch of `x` groups on the host (the title's mesh
    /// programs are one-dimensional).
    pub(crate) fn dispatch_mesh(&mut self, list: &HostList, x: u32) {
        self.window = None;
        #[cfg(feature = "diagnostics")]
        self.trace("mesh", x, 0);
        let launch = crate::pipeline::host_pipeline(self.pipeline as This).and_then(|p| p.launch.as_ref());
        let ran = mesh_test() != 1
            && mesh_kept(self.pipeline)
            && self.prepare_for(list, false, true)
            && match list.list.six() {
                Ok(l6) => {
                    #[cfg(feature = "diagnostics")]
                    list.note_op(|| self.op_text(format!("mesh {x}"), false));
                    self.mesh_scissor(list, true);
                    #[cfg(feature = "diagnostics")]
                    if let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) {
                        list.ran_indirect(p.pso.as_raw() as usize, &p.name, crate::host::indirects::DIRECT, x, &self.user);
                    }
                    // (The host takes 65,535 groups in a dimension: more is
                    // undefined there.)
                    if x > 65_535 {
                        once!(x, "a mesh dispatch of more groups than the host takes: cut");
                    }
                    // With the launch stage the count goes to it as a root
                    // constant (`crate::launch`).
                    match launch {
                        Some(launch) if crate::launch::now() => {
                            // (A direct dispatch is its own: the run of
                            // records is the indirect path's, and the list's
                            // is recorded before this call by `crate::list`.
                            // With a batch its block says how many groups it
                            // launches.)
                            let groups = x.min(65_535);
                            let budget = list.budget().unwrap_or(0);
                            if crate::launch::batch() {
                                // (Its block, one of its own for the
                                // recording: see `State::take_block`.)
                                let Some(slot) = self.take_block() else {
                                    crate::launch::why(crate::launch::WHY_NO_BLOCK);
                                    once!("a mesh dispatch without a block slot is dropped");
                                    return;
                                };
                                let Some((blocks, _)) = list.block_at(slot) else {
                                    crate::launch::why(crate::launch::WHY_NO_BLOCK);
                                    once!("a mesh dispatch of a batch without a blocks buffer is dropped");
                                    return;
                                };
                                if !self.write_block(list, slot, groups, 0) {
                                    crate::launch::why(crate::launch::WHY_NO_BLOCK);
                                    once!("a mesh dispatch of a batch without a blocks buffer is dropped");
                                    return;
                                }
                                crate::launch::direct(
                                    list,
                                    launch.roots,
                                    groups,
                                    blocks,
                                    budget,
                                    blocks,
                                    slot,
                                );
                            } else {
                                crate::launch::direct(list, launch.roots, groups, budget, budget, 0, 0);
                            }
                            // (The stage stores the group count into the
                            // list's budget.)
                            list.list.wrote();
                        }
                        // The phase without (`VICTORY_MESH_LAUNCH=alt`): the
                        // same pipeline without the stage.
                        Some(launch) => {
                            if let Some(plain) = launch.plain() {
                                // SAFETY: an open list and a live pipeline of
                                // the same root signature; everything set.
                                unsafe {
                                    // (`SetPipelineState` reaches the list
                                    // through `Rec`, and records what it holds
                                    // first; the dispatch below names the list
                                    // directly and asks for it itself.)
                                    list.list.SetPipelineState(plain);
                                    if !skip_draws() {
                                        list.list.flush_held();
                                        l6.DispatchMesh(x.min(65_535), 1, 1);
                                    }
                                }
                                self.host_pipeline = windows::core::Interface::as_raw(plain) as usize;
                                list.keep(plain);
                            }
                        }
                        // SAFETY: an open list with everything set.
                        None => unsafe {
                            if !skip_draws() {
                                list.list.flush_held();
                                l6.DispatchMesh(x.min(65_535), 1, 1);
                            }
                        },
                    }
                    self.drew(list, crate::pipeline::host_pipeline(self.pipeline as This));
                    self.mesh_scissor(list, false);
                    DRAWN.fetch_add(1, Ordering::Relaxed);
                    true
                }
                Err(_) => false,
            };
        if !ran {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }

    /// The walls trace (`crate::host::walls_trace`): one log line per
    /// frame with the draws of its main pass (four or more colour targets)
    /// by scissor rectangle, and how often each of the title's culling
    /// programs was dispatched. The title clips what it draws
    /// through a window or door to that opening's rectangle while it holds
    /// the camera to be in a room (run 182, frame 1529: 1,386 draws under
    /// `531 0 1789 1337`); in a launch without the room's walls the same
    /// shot has no such rectangle (run 187, frame 1414). The line shows
    /// the frame in which that changes.
    fn walls_census(&self, p: &HostPipeline, compute: bool) {
        const CULL: [(&str, &str); 9] = [
            ("55679a0547649d0b", "tree"),
            ("89d08e561897d4e5", "tree_imposter"),
            ("9209777e8face9dd", "grass"),
            ("17af15c4015cb4b6", "prop"),
            ("fdd56d97a806bcca", "prop_nocull"),
            ("42f717f1b4d18e94", "simple"),
            ("1c4b3c0547e3e6fa", "slod"),
            ("9146291b38ea9ce1", "meshlet_args"),
            ("42683eebec081520", "depth_pyramid_cpu_occlusion"),
        ];
        type Census = (u64, std::collections::BTreeMap<[i32; 4], u32>, [u32; 9]);
        static CENSUS: std::sync::Mutex<Census> =
            std::sync::Mutex::new((u64::MAX, std::collections::BTreeMap::new(), [0; 9]));
        let frame = crate::frame::current();
        let mut census = CENSUS.lock().unwrap_or_else(|e| e.into_inner());
        if census.0 != frame {
            let draws: u32 = census.1.values().sum();
            if draws > 0 {
                let mut rects: Vec<([i32; 4], u32)> = census.1.iter().map(|(r, n)| (*r, *n)).collect();
                rects.sort_unstable_by_key(|r| std::cmp::Reverse(r.1));
                let scissors: Vec<String> = rects
                    .iter()
                    .take(5)
                    .map(|(r, n)| format!("{} {} {} {} x{n}", r[0], r[1], r[2], r[3]))
                    .collect();
                let counts = census.2;
                let culling: Vec<String> = CULL
                    .iter()
                    .zip(counts)
                    .filter(|(_, n)| *n > 0)
                    .map(|(c, n)| format!("{}={n}", c.1))
                    .collect();
                tracing::info!(
                    frame = census.0,
                    main_pass_draws = draws,
                    rectangles = rects.len(),
                    scissors = ?scissors,
                    culling = ?culling,
                    "walls trace: the frame's main pass by scissor rectangle, and its culling dispatches"
                );
            }
            census.0 = frame;
            census.1.clear();
            census.2 = [0; 9];
        }
        if compute {
            for (i, c) in CULL.iter().enumerate() {
                if p.stages.iter().any(|s| s.shader.hash.as_str() == c.0) {
                    census.2[i] += 1;
                }
            }
        } else if self.targets.iter().filter(|&&t| t != 0).count() >= 4 {
            let r = self.scissors.first().map_or([0; 4], |r| [r.left, r.top, r.right, r.bottom]);
            *census.1.entry(r).or_insert(0) += 1;
        }
    }

    fn roots_ref(&self, compute: bool) -> &Vec<Root> {
        if compute {
            &self.compute
        } else {
            &self.graphics
        }
    }

    fn table_entry(&self, list: &HostList, u: &UsedResource, compute: bool) {
        let Some(Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
            return;
        };
        let handle = table + u64::from(u.table_offset_dwords) * 4;
        let Some(heap) = self.heap_of(handle) else {
            return;
        };
        let (Some(host), Some(index)) = (heap.host(), heap.index(handle)) else {
            return;
        };
        // The same entry brought up to date in this list for the same
        // reader ([`table_same`]), with nothing changed in the list since:
        // done already, and the copy and the read are not made again.
        let key: Option<SameEntry> = (table_same() && u.kind != ResourceType::Uav).then(|| {
            // SAFETY: a descriptor slot in title memory.
            let record = unsafe { (handle as *const [u64; 4]).read_unaligned() };
            (handle, std::ptr::from_ref(heap) as usize, u.kind, record, TESTED_DEPTH.get().0)
        });
        if let Some(key) = &key {
            let epoch = list.epoch();
            let known = SAME_ENTRIES.with_borrow_mut(|(at, seen)| {
                if *at != epoch {
                    *at = epoch;
                    seen.clear();
                }
                seen.iter().find(|(k, _)| k == key).map(|&(_, depth)| depth)
            });
            if let Some(depth) = known {
                if depth {
                    TESTED_DEPTH.set((key.4, true));
                }
                TABLES_SAME.fetch_add(1, Ordering::Relaxed);
                return;
            }
        }
        if key.is_some() {
            TABLE_ENTRIES.fetch_add(1, Ordering::Relaxed);
        }
        let depth_before = TESTED_DEPTH.get();
        if key.is_some() {
            TESTED_DEPTH.set((depth_before.0, false));
        }
        if let Some(view) = host.mirror(index, handle, true) {
            // The copy of the title's descriptor into the slot is
            // `slotcopy`, what its view needs of the host `slotread`
            // (`VICTORY_DRAW_PARTS`).
            part_mark(PART_SLOTCOPY);
            slot_count(Slots::InPlace, Some(u.kind), crate::descriptor::host::is_texture_view(&view));
            readable(list, u.kind, &view);
            // Up to date by this draw: not the texture pass's to make.
            if crate::descriptor::host::is_texture_view(&view) {
                host.texture_slot_tabled(index, true);
            } else {
                host.slot_tabled(index);
            }
            part_mark(PART_SLOTREAD);
            if let Some(key) = key {
                let depth = TESTED_DEPTH.get().1;
                TESTED_DEPTH.set((depth_before.0, depth_before.1 || depth));
                // (The epoch as it is now: what this entry changed itself it
                // need not do again.)
                let epoch = list.epoch();
                SAME_ENTRIES.with_borrow_mut(|(at, seen)| {
                    if *at != epoch {
                        *at = epoch;
                        seen.clear();
                    }
                    if seen.len() < SAME_ENTRIES_MAX {
                        seen.push((key, depth));
                    }
                });
            }
        } else if key.is_some() {
            TESTED_DEPTH.set(depth_before);
        }
    }

    /// The descriptors a shader reads through tables. Tables holding a
    /// constant buffer are made afresh for the draw in dynamic slots, with
    /// the constant data copied to upload memory when the list is
    /// submitted: the host wants constant buffers 256-byte aligned, the
    /// console only 16. Returns those tables' new byte offsets by root
    /// parameter; the other tables' slots are made from the title's.
    ///
    /// Within a list, the same table holding the same descriptors is made
    /// once: its constant data is copied at submission either way, and the
    /// big tables the world binds would otherwise take hundreds of slots per
    /// draw, wrapping the dynamic slots onto lists not yet submitted.
    /// Only valid fresh ranges participate: direct heap users keep their
    /// original binding, and an invalid stage cannot enlarge another stage.
    fn table_extents<'a>(
        &self,
        plans: impl IntoIterator<Item = &'a TablePlan>,
        compute: bool,
        skip_constants: &[(u8, u32)],
    ) -> Few<(u8, u32), 16> {
        let mut extents: Few<(u8, u32), 16> = Few::default();
        for group in plans.into_iter().flat_map(|plan| &plan.groups) {
            if !group.snapshot_required(self, compute, skip_constants) {
                continue;
            }
            let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(group.slot)) else { continue };
            let Some(heap) = self.heap_of(table) else { continue };
            if heap.samplers() || !(table - heap.start).is_multiple_of(32) || heap.host().is_none() {
                continue;
            }
            let n = group.snapshot_count(self, compute);
            if n > crate::descriptor::host::DYNAMIC
                || table.checked_add(u64::from(n - 1) * 32).and_then(|handle| heap.index(handle)).is_none()
            {
                continue;
            }
            if let Some((_, count)) = extents.iter_mut().find(|(slot, _)| *slot == group.slot) {
                *count = (*count).max(n);
            } else {
                extents.push((group.slot, n));
            }
        }
        extents
    }

    #[cfg(test)]
    fn tables(
        &mut self,
        list: &HostList,
        plan: &TablePlan,
        compute: bool,
    ) -> Few<(u8, u32), 16> {
        self.tables_with_extents(list, plan, compute, &[], &[])
    }

    fn tables_with_extents(
        &mut self,
        list: &HostList,
        plan: &TablePlan,
        compute: bool,
        extents: &[(u8, u32)],
        skip_constants: &[(u8, u32)],
    ) -> Few<(u8, u32), 16> {
        // The stage's user data and root views came first: `rootargs`. (The
        // three stages below start here; `VICTORY_DRAW_PARTS`.)
        part_mark(PART_ROOTARGS);
        // (The other side of the A/B: nothing skipped, every table copied as
        // it was; the root SRVs are bound all the same, the programs read
        // them.)
        let skip_constants: &[(u8, u32)] = if table_inplace() { skip_constants } else { &[] };
        let mut fresh = [0u64; 4];
        let mut constants_here = 0u64;
        let selected_slot = |mask: &[u64; 4], slot: u8| mask[usize::from(slot / 64)] & (1u64 << (slot % 64)) != 0;
        for group in &plan.groups {
            let slot = group.slot;
            // A constant buffer a stage picks by an index it computes is read
            // as a descriptor, whatever its other loads do: the slot is
            // copied as any constant buffer's. (Only with the promotion: else
            // the table is the title's, as it was.)
            let picked = victory_shader::emit::table_cbv_srv()
                && matches!(self.roots_ref(compute).get(usize::from(slot)), Some(&Root::Table(table))
                    if group.indexed.iter().any(|index| {
                        let k = group.indexed_descriptor(self, compute, index);
                        matches!(crate::descriptor::view(table + u64::from(k) * 32), Some(View::Constant(..)))
                    }));
            if picked || group.snapshot_required(self, compute, skip_constants) {
                fresh[usize::from(slot / 64)] |= 1u64 << (slot % 64);
            } else if group.has_cbv {
                // The title's table, where it is: its constant buffers are
                // the stage's root SRVs (`table_inplace`).
                TABLES_INPLACE_CBV.fetch_add(1, Ordering::Relaxed);
            }
        }
        for &(g, e) in &plan.direct {
            let group = &plan.groups[g];
            // A constant buffer read as a root SRV needs no slot made: its
            // bytes are bound from the title's descriptor
            // (`table_cbv_root_srv` of the bind).
            if !selected_slot(&fresh, group.slot) && !skipped_constant(group.slot, &group.entries[e], skip_constants) {
                // The title's own slot, brought up to date where it is:
                // `table_entry` marks the copy and the read itself.
                self.table_entry(list, &group.entries[e], compute);
            }
        }
        let mut made = Few::default();
        for group in &plan.groups {
            let slot = group.slot;
            if !selected_slot(&fresh, slot) {
                continue;
            }
            let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(slot)) else {
                continue;
            };
            let entries = &group.entries;
            let Some(heap) = self.heap_of(table) else {
                continue;
            };
            if heap.samplers() || (table - heap.start) % 32 != 0 {
                continue;
            }
            let Some(host) = heap.host() else {
                continue;
            };
            let mut selected: Vec<u32> = group
                .indexed
                .iter()
                .map(|index| group.indexed_descriptor(self, compute, index))
                .collect();
            selected.sort_unstable();
            selected.dedup();
            // The group's views and heap, and the slots it names: finding
            // the table and its slots (`slotfind`).
            part_mark(PART_SLOTFIND);
            let own_count = (group.max_dword / 8).max(selected.last().copied().unwrap_or(0)) + 1;
            let n = extents.iter().find(|(s, _)| *s == slot).map_or(own_count, |(_, n)| own_count.max(*n));
            let last = table.checked_add(u64::from(n - 1) * 32);
            if n > crate::descriptor::host::DYNAMIC
                || last.and_then(|handle| heap.index(handle)).is_none()
            {
                once!(slot, n, "fresh descriptor table exceeds the available span");
                continue;
            }
            // The table and what its entries hold (record words). Its key,
            // read slot by slot of title memory: `slotkey`.
            let key = {
                let mut h = RecordHash::default();
                for k in 0..n {
                    let at = table + u64::from(k) * 32;
                    // SAFETY: a descriptor slot in title memory.
                    h.add(unsafe { (at as *const [u32; 3]).read_unaligned() });
                }
                (table, n, h.0)
            };
            part_mark(PART_SLOTKEY);
            // Who reads of it, and as what, as far as [`readable`] goes by it.
            let reader = (std::ptr::from_ref(plan) as usize, plan.direct.len(), STORES.get(), TESTED_DEPTH.get().0);
            let heap_key = (std::ptr::from_ref(heap) as usize, key);
            if shared_tables() && !self.fresh_tables.contains_key(&key) {
                match SharedTables::find(heap_key, host.id()) {
                    Some(first) => {
                        // Another list made it this frame, with no constant
                        // views in it: its slots are used as they are,
                        // brought up to date for this list's draw below.
                        self.shared.push((heap_key.0, host.id(), first));
                        self.fresh_tables.insert(
                            key,
                            FreshTable { first, unwritten: 0, other: None, epoch: 0, ready: Vec::new() },
                        );
                        TABLES_SHARED.fetch_add(1, Ordering::Relaxed);
                        TABLES_SLOTS_SHARED.fetch_add(u64::from(n), Ordering::Relaxed);
                    }
                    None => {
                        TABLES_SHARE_MISSED.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            // What this pipeline reads of the table as descriptors: a copy
            // that left one of them null is not its.
            let needs = needs_mask(group, &selected, table, skip_constants);
            if let Some((variant, first)) = self.fresh_find(&key, needs) {
                // This reader had it brought up to date, and nothing in the
                // list changed since: nothing to do again.
                let once = ready_once() && selected.is_empty() && !group.has_uav;
                if once
                    && let Some(known) = self.fresh_at(&key, variant)
                    && known.epoch == list.epoch()
                    && let Some((_, depth)) = known.ready.iter().find(|(r, _)| *r == reader)
                {
                    if *depth {
                        TESTED_DEPTH.set((reader.3, true));
                    }
                    made.push((slot, first * 32));
                    continue;
                }
                let depth_before = TESTED_DEPTH.get();
                TESTED_DEPTH.set((depth_before.0, false));
                let title_first = heap.index(table).filter(|first| first + own_count <= host.count());
                if let Some(title) = title_first {
                    for k in (0..own_count).filter(|&k| own_count <= 64 || group.entry(k).is_some()) {
                        host.slot_tabled(title + k);
                    }
                }
                let read_view = |handle, kind, view: &View| {
                    slot_count(Slots::Known, Some(kind), crate::descriptor::host::is_texture_view(view));
                    readable(list, kind, view);
                    // Another stage may be the first reader of this texture
                    // in the shared snapshot. Mirror its title slot just as
                    // when this stage makes a snapshot of its own.
                    if let Some(title) = title_first
                        && crate::descriptor::host::is_texture_view(view)
                    {
                        let k = ((handle - table) / 32) as u32;
                        host.texture_slot_tabled(title + k, true);
                        host.mirror_after(list, title + k, handle);
                    }
                };
                for u in entries.iter().filter(|u| u.kind != ResourceType::Cbv) {
                    let handle = table + u64::from(u.table_offset_dwords) * 4;
                    if let Some(view) = crate::descriptor::view(handle) {
                        read_view(handle, u.kind, &view);
                    }
                }
                for k in selected {
                    if group.entry(k).is_some() {
                        continue;
                    }
                    let handle = table + u64::from(k) * 32;
                    if let Some(view) = crate::descriptor::view(handle)
                        && let Some(kind) = view_kind(&view)
                    {
                        read_view(handle, kind, &view);
                    }
                }
                let depth = TESTED_DEPTH.get().1;
                TESTED_DEPTH.set((depth_before.0, depth_before.1 || depth));
                if once && let Some(known) = self.fresh_at(&key, variant) {
                    // (The epoch as it is now: what this changed itself it
                    // need not do again.)
                    let epoch = list.epoch();
                    if known.epoch != epoch {
                        known.epoch = epoch;
                        known.ready.clear();
                    }
                    if known.ready.len() < 16 {
                        known.ready.push((reader, depth));
                    }
                }
                // The table was there: what its title slots hold of the host
                // (their states, the descriptors mirrored after them) is
                // `slotread`.
                part_mark(PART_SLOTREAD);
                made.push((slot, first * 32));
                continue;
            }
            // No table this list made of that key yet: free dynamic slots for
            // its copy (`slotfind`), then a copy of every slot (`slotcopy`)
            // and the states its view needs (`slotread`).
            part_mark(PART_SLOTFIND);
            let Some((first, from_slab)) = self.alloc_dynamic(heap_key.0, host, n) else {
                // No room: the draw must not run with the title's own
                // offsets (slots never made for it); `bind` drops it.
                TABLES_REFUSED.fetch_add(1, Ordering::Relaxed);
                made.push((slot, u32::MAX));
                continue;
            };
            // The slots are had (`slotfind`); from here the table is copied
            // slot by slot and what the copies view is brought up to date.
            part_mark(PART_SLOTFIND);
            // The title's own slots of this table: what the draw reads of
            // them it brings up to date here, in the dynamic slots.
            let title_first = heap.index(table).filter(|first| first + own_count <= host.count());
            // They are such a table's, whatever they hold. (Of a big one,
            // which may lie over slots shaders pick by index, only the ones
            // the shader names.)
            if let Some(title) = title_first {
                for k in (0..own_count).filter(|&k| own_count <= 64 || group.entry(k).is_some()) {
                    host.slot_tabled(title + k);
                }
            }
            let list_views = crate::descriptor::host::list_views();
            // A constant view's bytes are this list's (copied at its
            // submission), so a table holding one is not shared.
            let mut constants = false;
            // A constant buffer of it read as a root SRV, its slot left null:
            // not the frame's to share, as a table holding one is not, and a
            // pipeline reading that slot as a descriptor needs another copy.
            let mut unwritten = 0u64;
            if self.recording == 0 {
                static NEXT: AtomicU64 = AtomicU64::new(1);
                self.recording = NEXT.fetch_add(1, Ordering::Relaxed);
            }
            let recording = self.recording;
            // The title's slots it read and the recording kept: `slotread`.
            part_mark(PART_SLOTREAD);
            // The table's copies and the objects its slots stop showing, in
            // one batch (`VICTORY_TABLE_BATCH=1`): one `CopyDescriptors` for
            // its slots and one `RETIRED` take, not one of each a slot.
            let batched = table_batch_on();
            let mut batch = if batched {
                TABLE_BATCH.with(|b| std::mem::take(&mut *b.borrow_mut()))
            } else {
                crate::descriptor::host::TableBatch::default()
            };
            // The whole range: a shader may index past the entries its
            // used-resource list names (descriptor arrays).
            for k in 0..n {
                let index = first + k;
                // A view this list has made before: its descriptor copied,
                // and nothing more if nothing changed in the list since.
                if list_views
                    && let Some(words) = crate::descriptor::record_at(table + u64::from(k) * 32)
                    && let Some(mut listed) = (if batched {
                        host.make_listed_into(recording, words, index, &mut batch)
                    } else {
                        host.make_listed(recording, words, index)
                    })
                {
                    // The slot is made: a copy of the title's descriptor
                    // (`slotcopy`). What the copy's view needs of the host
                    // is `slotread`, below.
                    part_mark(PART_SLOTCOPY);
                    let kind = group
                        .entry(k)
                        .map(|u| u.kind)
                        .or_else(|| selected.binary_search(&k).ok().and(listed.kind));
                    slot_count(Slots::Fresh, kind, listed.texture);
                    let was = (listed.ready, listed.tabled);
                    if let Some(kind) = kind {
                        let tested = TESTED_DEPTH.get();
                        if kind == ResourceType::Srv && listed.ready.0 == list.epoch() && listed.ready.1 == tested.0 {
                            if listed.ready.2 {
                                TESTED_DEPTH.set((tested.0, true));
                            }
                        } else if let Some(view) = crate::descriptor::host::listed_view(recording, words) {
                            let _ = crate::residency::take_staging_deferred();
                            TESTED_DEPTH.set((tested.0, false));
                            readable(list, kind, &view);
                            let depth = TESTED_DEPTH.get().1;
                            TESTED_DEPTH.set((tested.0, tested.1 || depth));
                            if kind == ResourceType::Srv && !crate::residency::take_staging_deferred() {
                                listed.ready = (list.epoch(), tested.0, depth);
                            }
                        }
                    }
                    if let Some(title) = title_first
                        && k < own_count
                        && listed.texture
                        && listed.tabled != Some((title + k, kind.is_some()))
                    {
                        listed.tabled = Some((title + k, kind.is_some()));
                        host.texture_slot_tabled(title + k, kind.is_some());
                        if kind.is_some() {
                            host.mirror_after(list, title + k, table + u64::from(k) * 32);
                        }
                    }
                    if was != (listed.ready, listed.tabled) {
                        crate::descriptor::host::note_listed(recording, words, listed);
                    }
                    part_mark(PART_SLOTREAD);
                    continue;
                }
                let used = group.entry(k);
                match crate::descriptor::view(table + u64::from(k) * 32) {
                    Some(View::Constant(address, size)) => {
                        // No stage of this pipeline reads this constant
                        // buffer as a descriptor: it is read as a root SRV
                        // (`VICTORY_TABLE_CBV_SRV=1`). Its slot is neither
                        // copied nor refreshed, and the table is not kept out
                        // of the frame's shared pool for it.
                        // (Not one a stage picks by an index: read as a
                        // descriptor.)
                        if skip_constants
                            .iter()
                            .any(|&(s, off)| s == slot && (off as usize) == k as usize * 8)
                            && selected.binary_search(&k).is_err()
                        {
                            PROMOTED_SLOTS.fetch_add(1, Ordering::Relaxed);
                            // Nothing reads it: null, never a descriptor of
                            // the slots' last use.
                            if batched {
                                host.make_null_into(index, &mut batch);
                            } else {
                                host.make_null(index);
                            }
                            unwritten = if k < 64 { unwritten | 1 << k } else { u64::MAX };
                            slot_count(Slots::Fresh, Some(ResourceType::Cbv), false);
                            SLOTS_FRESH[SLOT_CONST_SKIPPED].fetch_add(1, Ordering::Relaxed);
                            part_mark(PART_SLOTCOPY);
                            continue;
                        }
                        constants = true;
                        constants_here += 1;
                        slot_count(Slots::Fresh, Some(ResourceType::Cbv), false);
                        // What the ABI step would take out of the tables: a
                        // root SRV starts on 4 bytes and needs no descriptor.
                        if crate::port_cbv::on() {
                            crate::port_cbv::root_candidate(size);
                        }
                        // Renderer port 5: title memory in place is the
                        // card's to read where it is; nothing is copied.
                        if crate::port_cbv::in_place_on() {
                            match crate::shadow::find(address, u64::from(size)).filter(|s| s.in_place()) {
                                Some(shadow) => match host.constant_raw_at(index, &shadow.buffer, shadow.gpu(address), size) {
                                    Ok(()) => {
                                        crate::port_cbv::in_place(size);
                                        part_mark(PART_SLOTCOPY);
                                        continue;
                                    }
                                    Err(why) => crate::port_cbv::copied(why),
                                },
                                None => crate::port_cbv::copied(crate::port_cbv::Why::NotInPlace),
                            }
                        }
                        // On the copy of the title memory, read when the
                        // draw runs, in the queue's order
                        // (`VICTORY_DIRECT_CONSTANTS=1`); else filled.
                        if let Some((shadow, gpu)) = direct_constant(list, address, size) {
                            if batched {
                                host.constant_at_into(index, &shadow.buffer, gpu, size, &mut batch);
                            } else {
                                host.constant_at(index, &shadow.buffer, gpu, size);
                            }
                            part_mark(PART_SLOTCOPY);
                            continue;
                        }
                        let Some((buffer, gpu, to)) = list.scratch_held(u64::from(size)) else {
                            if batched {
                                host.make_null_into(index, &mut batch);
                            } else {
                                host.make_null(index);
                            }
                            part_mark(PART_SLOTCOPY);
                            continue;
                        };
                        if direct_constants() {
                            CONSTANT_VIEWS[1].fetch_add(1, Ordering::Relaxed);
                        }
                        let slot = (std::ptr::from_ref(heap) as usize, index);
                        list.defer_constants(to, address as *const u8, size as usize, slot);
                        if batched {
                            host.constant_at_into(index, &buffer, gpu, size, &mut batch);
                        } else {
                            host.constant_at(index, &buffer, gpu, size);
                        }
                        part_mark(PART_SLOTCOPY);
                    }
                    Some(view) => {
                        if batched {
                            host.make_at_into(index, &view, &mut batch);
                        } else {
                            host.make_at(index, &view);
                        }
                        // The copy is made: the state its view needs follows.
                        part_mark(PART_SLOTCOPY);
                        let kind = used.map(|u| u.kind).or_else(|| {
                            selected.binary_search(&k).ok().and_then(|_| view_kind(&view))
                        });
                        slot_count(Slots::Fresh, kind, crate::descriptor::host::is_texture_view(&view));
                        if let Some(kind) = kind {
                            readable(list, kind, &view);
                        }
                        // The title's slot is a table's: out of the queue
                        // of textures picked by index if the draw read it
                        // (its texture is up to date now), and made in
                        // place as the texture pass would have made it,
                        // for a shader that picks it by index all the same.
                        if let Some(title) = title_first
                            && k < own_count
                            && crate::descriptor::host::is_texture_view(&view)
                        {
                            host.texture_slot_tabled(title + k, kind.is_some());
                            if kind.is_some() {
                                host.mirror_after(list, title + k, table + u64::from(k) * 32);
                            }
                        }
                        part_mark(PART_SLOTREAD);
                    }
                    None => {
                        if batched {
                            host.make_null_into(index, &mut batch);
                        } else {
                            host.make_null(index);
                        }
                        part_mark(PART_SLOTCOPY);
                        if used.is_some() {
                            once!(slot, "a table entry without a view");
                        }
                    }
                }
            }
            {
                let copy = FreshTable { first, unwritten, other: None, epoch: 0, ready: Vec::new() };
                match self.fresh_tables.entry(key) {
                    std::collections::hash_map::Entry::Occupied(mut at) => at.get_mut().other = Some(Box::new(copy)),
                    std::collections::hash_map::Entry::Vacant(at) => {
                        at.insert(copy);
                    }
                }
            }
            CONST_PER_STAGE_MOST.fetch_max(constants_here, std::sync::atomic::Ordering::Relaxed);
            CONST_PER_STAGE_ALL.fetch_add(constants_here, std::sync::atomic::Ordering::Relaxed);
            CONST_STAGES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if batched {
                host.flush_table_batch(&mut batch);
                TABLE_BATCH.with(|b| *b.borrow_mut() = batch);
            }
            if shared_tables() && constants {
                // Not put in the frame's pool: a constant view's bytes are
                // this list's, so another list could not read them as they
                // are (`VICTORY_TABLE_CBV_SRV=1` takes constants out of the
                // copy, and would open the pool to these tables).
                TABLES_CONST_BLOCKED.fetch_add(1, Ordering::Relaxed);
            }
            if table_why() {
                tables_why(table, n, own_count, title_first, constants, heap_key.0);
            }
            if unwritten != 0 {
                TABLES_FRESH_SKIPPED.fetch_add(1, Ordering::Relaxed);
            }
            if shared_tables() && !constants && unwritten == 0 {
                SharedTables::add(heap_key, host.id(), first, n);
                self.shared.push((heap_key.0, host.id(), first));
                if from_slab {
                    // The slab's run is the shared tables' now: this list
                    // does not give it back with its own slots.
                    self.slab_handed(heap_key.0, first, n);
                }
                TABLES_MADE.fetch_add(1, Ordering::Relaxed);
                TABLES_SLOTS_MADE.fetch_add(u64::from(n), Ordering::Relaxed);
            } else if !from_slab {
                // (A slab's run is given back with the slab, once.)
                self.dynamic.push((heap_key.0, first, n));
            }
            made.push((slot, first * 32));
        }
        made
    }

    /// Opt-in placement evidence for buffers a selected shader already bound.
    /// Reports each view once; does not change allocation or synchronization.
    #[cfg(feature = "diagnostics")]
    fn trace_buffer_placement(&self, plan: &TablePlan, compute: bool, shader: &str) {
        static PICKED: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
        let picked = PICKED.get_or_init(|| std::env::var("VICTORY_TRACE_BUFFER_PLACEMENT")
            .unwrap_or_default().split(',').map(|s| s.trim().to_ascii_lowercase()).collect());
        if !picked.iter().any(|s| s == shader) {
            return;
        }
        static SEEN: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<(String, u64, u64)>>> =
            std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashSet::new()));
        for group in &plan.groups {
            let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(group.slot)) else { continue };
            for used in &group.entries {
                let handle = table + u64::from(used.table_offset_dwords) * 4;
                let Some(view) = crate::descriptor::view(handle) else { continue };
                let Some((shadow, address, bytes)) = crate::descriptor::host::buffer_copy(&view) else { continue };
                if !SEEN.lock().unwrap_or_else(|e| e.into_inner()).insert((shader.to_owned(), address, bytes)) {
                    continue;
                }
                let mut heap = D3D12_HEAP_PROPERTIES::default();
                let mut flags = D3D12_HEAP_FLAGS::default();
                // SAFETY: a live resource whose placement is queried only.
                let queried = unsafe { shadow.buffer.GetHeapProperties(Some(&mut heap), Some(&mut flags)) }.is_ok();
                let (start, span) = shadow.span();
                tracing::info!(shader, kind = ?used.kind, slot = group.slot,
                    address = format_args!("{address:#x}"), bytes,
                    copy_start = format_args!("{start:#x}"), copy_bytes = span,
                    carded = shadow.carded(), in_place = shadow.in_place(), queried,
                    heap_type = heap.Type.0, cpu_page = heap.CPUPageProperty.0,
                    memory_pool = heap.MemoryPoolPreference.0,
                    "selected shader buffer placement");
            }
        }
    }

    /// The first draws, at debug level: what they bind and read
    /// (diagnostics builds).
    #[cfg(feature = "diagnostics")]
    fn trace(&self, kind: &str, count: u32, first: u32) {
        static TRACED: AtomicU64 = AtomicU64::new(0);
        if !tracing::enabled!(tracing::Level::DEBUG) {
            return;
        }
        let listed = crate::capture::listed(crate::queue::presented() + 1);
        let logged = listed || TRACED.fetch_add(1, Ordering::Relaxed) < 64;
        let targets: Vec<String> = self
            .targets
            .iter()
            .filter_map(|&t| crate::resource::host_made(t as This))
            .map(|t| {
                // SAFETY: a live resource.
                let d = unsafe { t.GetDesc() };
                format!("{}x{} f{}", d.Width, d.Height, d.Format.0)
            })
            .collect();
        let v = self.vertex[0];
        let line = format!(
            "{kind} {count} from {first} topology {} pipeline {:#x} targets {targets:?} vb {:#x}+{} stride {} reads {:?}",
            self.topology,
            self.pipeline,
            v.address,
            v.size,
            v.stride,
            self.reads(false)
        );
        if logged {
            tracing::debug!("draw {line}");
        }
        let mut frame = FRAME.lock().unwrap_or_else(|e| e.into_inner());
        if frame.len() < 256 {
            frame.push(line);
        }
    }

    /// What a draw's shaders read, one line per used resource (diagnostics
    /// builds).
    #[cfg(feature = "diagnostics")]
    fn reads(&self, compute: bool) -> Vec<String> {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return vec!["no host pipeline".into()];
        };
        let mut out = Vec::new();
        for stage in &p.stages {
            let t = stage.translated();
            for u in &t.used {
                let what = match (u.root, self.roots_ref(compute).get(usize::from(u.slot))) {
                    (RootType::Table, Some(Root::Table(table))) => {
                        let handle = table + u64::from(u.table_offset_dwords) * 4;
                        describe(crate::descriptor::view(handle).as_ref())
                    }
                    (root, _) => format!("{root:?}"),
                };
                out.push(format!(
                    "{} {:?} s{}+{}: {what}",
                    stage.shader.hash, u.kind, u.slot, u.table_offset_dwords
                ));
            }
        }
        out
    }

    pub(crate) fn draw(
        &mut self,
        list: &HostList,
        vertices: u32,
        instances: u32,
        first: u32,
        first_instance: u32,
    ) {
        part_begin();
        self.window = None;
        #[cfg(feature = "diagnostics")]
        self.trace("draw", vertices, first);
        let ready = self.prepare(list, false);
        // A pipeline with the rectangle geometry stage draws the title's
        // vertices as they are; any other gets its rectangles expanded.
        let rects = self.topology == RECTANGLES && !self.completes_rects();
        // The lookup `completes_rects` makes is part of `lookup` too.
        part_mark(PART_LOOKUP);
        let ran = ready && (!rects || self.rectangles(list, vertices, first));
        if ran {
            // Rectangles were expanded into their own vertex buffers.
            let (count, from) = if rects {
                (vertices / 3 * 6, 0)
            } else {
                (vertices, first)
            };
            #[cfg(feature = "diagnostics")]
            list.note_op(|| self.op_text(format!("draw {count}x{instances}"), false));
            // SAFETY: an open list with everything set.
            if !skip_draws() {
                // SAFETY: as above.
                unsafe {
                    list.list
                        .DrawInstanced(count, instances, from, first_instance)
                };
            }
            part_mark(PART_RECORD);
            note_merge(self.pipeline as u64);
            self.drew(list, crate::pipeline::host_pipeline(self.pipeline as This));
            part_mark(PART_DREW);
            DRAWN.fetch_add(1, Ordering::Relaxed);
        }
        if !ran {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
        part_end(ran);
    }

    /// Whether the bound pipeline completes rectangles itself, in the
    /// geometry stage rectangle pipelines get (`HostPipeline::rects`).
    fn completes_rects(&self) -> bool {
        crate::pipeline::host_pipeline(self.pipeline as This).is_some_and(|p| p.rects)
    }

    /// Binds vertex buffers holding the rectangles of vertices `first..first
    /// + count` as triangles, made when the list is submitted.
    fn rectangles(&mut self, list: &HostList, count: u32, first: u32) -> bool {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        let rects = u64::from(count / 3);
        for slot in 0..32 {
            let elements: Vec<(u32, u32)> = p
                .inputs
                .iter()
                .filter(|e| e.slot == slot && !e.per_instance)
                .map(|e| (e.offset, e.format))
                .collect();
            if elements.is_empty() {
                continue;
            }
            let v = self.vertex[slot as usize];
            let stride = u64::from(v.stride);
            let from = v.address + u64::from(first) * stride;
            if v.address == 0
                || stride == 0
                || u64::from(first + count) * stride > u64::from(v.size)
                || crate::shadow::find(from, rects * 3 * stride).is_none()
            {
                once!(slot, "rectangle vertices outside their buffer");
                return false;
            }
            let Some((gpu, to)) = list.scratch(rects * 6 * stride) else {
                return false;
            };
            let (from, to, stride) = (from as usize, to as usize, stride as usize);
            let n = rects as usize;
            list.defer_host_read(from, n * 3 * stride, move || {
                // The vertices are read through the kernel, at submission; in
                // place only if that fails, with no change of mapping under
                // the read (see `crate::watch::title_memory_reading`): while
                // the world streams a change is under way most of the time,
                // and this is the thread that submits.
                let mut read = vec![0u8; n * 3 * stride];
                let held = (!crate::host::read_into(from as *const u8, &mut read)).then(crate::watch::title_memory_reading);
                // SAFETY: the vertices lie in a title buffer (checked when
                // recorded) and the scratch memory is the list's.
                let (src, dst) = unsafe {
                    (
                        if held.is_some() { std::slice::from_raw_parts(from as *const u8, n * 3 * stride) } else { &read[..] },
                        std::slice::from_raw_parts_mut(to as *mut u8, n * 6 * stride),
                    )
                };
                crate::primitive::expand_rects(src, dst, stride, &elements);
            });
            let view = D3D12_VERTEX_BUFFER_VIEW {
                BufferLocation: gpu,
                SizeInBytes: (rects * 6 * stride as u64) as u32,
                StrideInBytes: v.stride,
            };
            // SAFETY: an open list; the view names live scratch memory.
            unsafe { list.list.IASetVertexBuffers(slot, Some(&[view])) };
            // The host list's slots are not the draw's any more: the next
            // draw sets its views again ([`State::set_vertices`]).
            self.set_vertices_count = 0;
        }
        true
    }

    pub(crate) fn draw_indexed(
        &mut self,
        list: &HostList,
        indices: u32,
        instances: u32,
        first: u32,
        base: i32,
        first_instance: u32,
    ) {
        part_begin();
        self.window = None;
        #[cfg(feature = "diagnostics")]
        self.trace("indexed", indices, first);
        // Indexed rectangles are drawn by the rectangle geometry stage
        // alone (nothing expands them on the CPU).
        let lost = self.topology == RECTANGLES && !self.completes_rects();
        if lost {
            once!("indexed rectangles not drawn");
        }
        let ran = !lost && self.prepare(list, true);
        if ran {
            #[cfg(feature = "diagnostics")]
            list.note_op(|| self.op_text(format!("indexed {indices}x{instances}"), false));
            // SAFETY: an open list with everything set.
            if !skip_draws() {
                // SAFETY: as above.
                unsafe {
                    list.list
                        .DrawIndexedInstanced(indices, instances, first, base, first_instance)
                };
            }
            part_mark(PART_RECORD);
            note_merge(self.pipeline as u64);
            self.drew(list, crate::pipeline::host_pipeline(self.pipeline as This));
            part_mark(PART_DREW);
            DRAWN.fetch_add(1, Ordering::Relaxed);
        }
        if !ran {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
        part_end(ran);
    }
}

/// What one stage of a pipeline binds at one root parameter of the title's
/// signature (`State::mesh_covers_root`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Reads {
    user: bool,
    srv: bool,
    uav: bool,
    cbv: bool,
    table: bool,
}

/// Whether a run of mesh draws survives a change of one root parameter that
/// stage `which` of the pipeline binds, and if not, what ended it: `None`
/// when it survives. Covered: the mesh stage's user data (its block in the
/// payload) and its root SRVs (one view of the whole copy, the draw's byte
/// offset the bias) and its title tables (the descriptor index the shader
/// finds a table by is itself a user-data dword, so the payload carries it).
/// Not covered: any binding of a later stage (set once for the run), a root
/// CBV's address and a root UAV's view. A parameter no stage binds asks for
/// nothing.
fn covers_root_argument(which: usize, reads: Reads) -> Option<usize> {
    use crate::launch::{END_CBV, END_STAGE, END_UAV};
    let Reads { user, srv, uav, cbv, table } = reads;
    if !(user || srv || uav || cbv || table) {
        return None;
    }
    if which == 0 && !cbv && !uav {
        return None;
    }
    Some(if which != 0 {
        END_STAGE
    } else if cbv {
        END_CBV
    } else {
        END_UAV
    })
}

/// What one stage of a mesh pipeline costs a run per draw
/// (`State::mesh_batchable`): a table the host copies afresh for each draw,
/// or title memory read by address (whose directory base is the draw's).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct StageNeed {
    table: bool,
    memory: bool,
}

/// Why a mesh pipeline's draws cannot share one dispatch (`None`: they can).
/// The mesh stage's own user data is the payload's, and its tables are
/// reached through those dwords, so only the stages after it decide: a table
/// they read that the host copies afresh changes the index they read inside
/// `bind`, out of sight of the title's root-argument calls.
fn batchable_by_stages(
    mesh_user_data: Option<u32>,
    later: impl Iterator<Item = StageNeed>,
) -> Option<usize> {
    if mesh_user_data.is_some_and(|dwords| dwords > victory_shader::emit::PAYLOAD_DWORDS) {
        return Some(crate::launch::WHY_PAYLOAD);
    }
    for need in later {
        if need.memory {
            return Some(crate::launch::WHY_MEMORY);
        }
        if need.table {
            return Some(crate::launch::WHY_TABLE);
        }
    }
    None
}

impl State {
    /// Shaders that can write buffers were recorded: arguments may be others
    /// from here on.
    fn buffers_written(&mut self, list: &HostList) {
        match &mut self.batch {
            Some(batch) if batches() == 2 => batch.wrote = true,
            batch => *batch = None,
        }
        // A dispatch can store through any view it names.
        list.list.wrote();
    }

    /// A draw with the pipeline `p` was recorded (as [`State::buffers_written`]
    /// if its shaders can store to buffers).
    fn drew(&mut self, list: &HostList, p: Option<&HostPipeline>) {
        if p.is_none_or(|p| p.stages.iter().any(|stage| stage.translated().stores)) {
            self.batch = None;
        }
        // Under `VICTORY_BARRIER_SKIP`, and for the full waits of
        // `VICTORY_UAV_FOLD` and `VICTORY_QUIET_WAITS`: what wrote has to be
        // ordered before the next reader waits for it. (A store to a buffer,
        // or any unordered access at all: a store to an image is a UAV write
        // the translation does not count as a buffer store.)
        if crate::host::rec::watches_writes() && p.is_none_or(|p| p.stages.iter().any(State::stores)) {
            list.list.wrote();
        }
    }

    /// Whether `stage`'s shaders can write memory a global UAV barrier orders:
    /// a store to a buffer (`Translated::stores`), or any unordered access at
    /// all. A shader whose code is not known counts as writing (its
    /// translation says so).
    fn stores(stage: &crate::pipeline::host::Stage) -> bool {
        let t = stage.translated();
        t.stores
            || !stage.root_uavs.is_empty()
            || !t.host.root_uavs.is_empty()
            || t.used.iter().any(|u| u.kind == ResourceType::Uav)
    }

    /// A buffer was copied to: what was clamped of it ahead is clamped anew.
    pub(crate) fn copied(&mut self) {
        self.window = None;
        self.batch = None;
    }

    /// The title waits for earlier work (a barrier or a pipeline sync).
    pub(crate) fn synced(&mut self) {
        if self.batch.as_ref().is_some_and(|b| b.wrote) {
            self.batch = None;
        }
    }

    /// Where the clamped record of `kind` at `arguments` of the copy `args`
    /// is, from the open batch or a new one ([`batches`]). `None` if it
    /// cannot be clamped in one.
    fn batched(
        &mut self,
        list: &HostList,
        args: &std::sync::Arc<crate::shadow::Shadow>,
        arguments: u64,
        kind: u32,
    ) -> Option<(ID3D12Resource, u64)> {
        const BATCH_USE: usize = usize::MAX - 0x78;
        const DISPATCH: u32 = 2;
        // Another host list, or this one after its reset ([`windows`]).
        if list.first_use(BATCH_USE) {
            self.batch = None;
        }
        // A draw after dispatches waits for them.
        if kind != DISPATCH {
            self.synced();
        }
        let (id, offset) = (args.id(), args.offset(arguments));
        if let Some(b) = &mut self.batch
            && let Some(at) = b.table.place(id, offset, kind)
        {
            return Some((b.scratch.clone(), at));
        }
        self.batch = None;
        // (QUIET_WAITS: nothing wrote since our last full wait, so the pass
        // has nothing to wait for.)
        let wait = !crate::host::rec::quiet_waits() || list.list.wait_needed();
        let (mut table, scratch) =
            crate::indirect::open_batch(list, (id, &args.buffer), &argument_copies(args), wait)?;
        self.host_pipeline = 0;
        self.host_roots[1] = 0;
        let at = table.place(id, offset, kind)?;
        self.batch = Some(Batch { table, scratch: scratch.clone(), wrote: false });
        Some((scratch, at))
    }

    /// The state a run of merged draws is recorded against, as [`Record`]
    /// compares it.
    fn stamp(&self) -> [usize; 3] {
        [self.pipeline, self.host_pipeline, self.topology as usize]
    }

    /// Whether a change of root parameter `slot` leaves a run of mesh draws
    /// as it is (`VICTORY_MESH_BATCH`), and if not, what ended it: every
    /// stage that reads it is the mesh stage, and what it reads there is the
    /// draw's user data (the payload carries it), a root view (the run binds
    /// one view of the whole copy and the record's byte offset is its bias)
    /// or a title table (the descriptor index the shader finds it by is one
    /// of those user-data dwords, so the payload carries it too). A later
    /// stage's binding, a root CBV's address or a root UAV's view is set once
    /// for the run and ends it.
    fn mesh_covers_root(&self, compute: bool, slot: u32) -> Option<usize> {
        use crate::launch::END_OTHER;
        if compute || !crate::launch::batch() {
            return Some(END_OTHER);
        }
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return Some(END_OTHER);
        };
        if !p.mesh || !crate::launch::now() {
            return Some(END_OTHER);
        }
        let slot = slot as u8;
        for (which, stage) in p.stages.iter().enumerate() {
            let t = stage.translated();
            // Any user-data entry counts, whatever it reads (a constant, a
            // table offset, a host word): under a batch all of a mesh stage's
            // are in the payload, and none of another stage's is.
            let reads = Reads {
                user: t.host.user_data.iter().any(|u| u.slot == slot),
                srv: stage.root_srvs.iter().any(|&(s, _)| s == slot),
                uav: stage.root_uavs.iter().any(|&(s, _)| s == slot),
                cbv: stage.root_cbvs.iter().any(|&(s, _)| s == slot),
                table: t.tables.groups.iter().any(|g| g.slot == slot),
            };
            if let Some(end) = covers_root_argument(which, reads) {
                return Some(end);
            }
        }
        None
    }

    /// [`State::set_constants`], after recording the run of mesh draws when
    /// the change is not covered by a batch ([`State::mesh_covers_root`]): a
    /// value unchanged asks for nothing.
    pub(crate) fn set_constants_if_changed(
        &mut self,
        list: &HostList,
        compute: bool,
        slot: u32,
        values: &[u32],
        offset: u32,
    ) {
        let same = match self.roots(compute).get(slot as usize) {
            Some(Root::Constants(c)) => values
                .iter()
                .enumerate()
                .all(|(k, v)| c.get(offset as usize + k) == Some(v)),
            _ => false,
        };
        if !same
            && let Some(end) = self.mesh_covers_root(compute, slot)
        {
            if self.mesh_batch.is_some() {
                crate::launch::ended(end);
            }
            self.flush_mesh(list);
        }
        self.set_constants(compute, slot, values, offset);
    }

    /// [`State::set_table`], after recording the run of mesh draws when the
    /// change is not covered by a batch.
    pub(crate) fn set_table_if_changed(&mut self, list: &HostList, compute: bool, slot: u32, handle: u64) {
        let same = matches!(self.roots(compute).get(slot as usize), Some(Root::Table(t)) if *t == handle);
        if !same
            && let Some(end) = self.mesh_covers_root(compute, slot)
        {
            if self.mesh_batch.is_some() {
                crate::launch::ended(end);
            }
            self.flush_mesh(list);
        }
        self.set_table(compute, slot, handle);
    }

    /// [`State::set_view`], after recording the run of mesh draws when the
    /// change is not covered by a batch. A root SRV whose address moves to
    /// another host copy ends the run even though its bias is the draw's: a
    /// batch binds one view, of one copy, for the whole of it.
    pub(crate) fn set_view_if_changed(&mut self, list: &HostList, compute: bool, slot: u32, address: u64) {
        let same = matches!(self.roots(compute).get(slot as usize), Some(Root::View(a)) if *a == address);
        if !same {
            let end = self.mesh_covers_root(compute, slot).or_else(|| {
                (!self.root_view_copy_same(compute, slot, address))
                    .then_some(crate::launch::END_COPY)
            });
            if let Some(end) = end {
                if self.mesh_batch.is_some() {
                    crate::launch::ended(end);
                }
                self.flush_mesh(list);
            }
        }
        self.set_view(compute, slot, address);
    }

    /// Whether root parameter `slot`'s view stays in the host copy it was in
    /// (both addresses in the same copy, or both outside every copy): a
    /// batch's one view of the whole copy carries every draw of the run.
    fn root_view_copy_same(&self, compute: bool, slot: u32, address: u64) -> bool {
        let old = match self.roots_ref(compute).get(slot as usize) {
            Some(&Root::View(a)) => a,
            _ => return false,
        };
        if old == address {
            return true;
        }
        let copy = |a: u64| crate::shadow::find(a, 1).map(|s| s.id()).unwrap_or(0);
        copy(old) == copy(address)
    }

    /// Writes draw `slot` of a run's blocks: the mesh stage's user data as
    /// `bind` computed it, and what launches the draw — `count` groups the
    /// CPU knows (`DIRECT_NONE`: the record at `record_at`). False without a
    /// blocks buffer.
    pub(crate) fn write_block(&self, list: &HostList, slot: u32, count: u32, record_at: u32) -> bool {
        let Some((_, data)) = list.block_at(slot) else {
            return false;
        };
        let at = crate::launch::chunk_slot(slot) as usize * crate::launch::BLOCK_BYTES as usize;
        let dwords = crate::launch::BLOCK_RECORD as usize;
        if self.mesh_values.len() > dwords {
            return false;
        }
        // SAFETY: the list's own block, written before it runs.
        unsafe {
            let words = data.add(at).cast::<u32>();
            let n = self.mesh_values.len().min(dwords);
            std::ptr::copy_nonoverlapping(self.mesh_values.as_ptr(), words, n);
            for k in n..dwords {
                words.add(k).write_volatile(0);
            }
            words.add(crate::launch::BLOCK_RECORD as usize).write_volatile(record_at);
            words.add(crate::launch::BLOCK_COUNT as usize).write_volatile(count);
        }
        true
    }

    /// Why the current pipeline's draws cannot share one dispatch
    /// (`VICTORY_MESH_BATCH`): `None` when they can. The mesh stage's own
    /// tables are reached through its user data, which the payload carries,
    /// so a mesh stage never refuses a run; a later stage does, when the host
    /// copies a table of it afresh for each draw (the index it reads changes
    /// inside `bind`, out of sight of the title's root-argument calls) or it
    /// reads title memory by address (whose directory base is the draw's).
    fn mesh_batchable(&self) -> Option<usize> {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return Some(crate::launch::WHY_TAKEN);
        };
        if !p.mesh || !crate::launch::now() {
            return Some(crate::launch::WHY_TAKEN);
        }
        let user_data = p.stages.first().and_then(|s| s.user_data).map(|(_, dwords)| dwords);
        let later = p.stages.iter().skip(1).map(|stage| {
            let t = stage.translated();
            StageNeed {
                table: t
                    .tables
                    .groups
                    .iter()
                    .any(|g| g.snapshot_required(self, false, &p.skip_constants)),
                memory: t.host.root_srvs.contains(&victory_shader::emit::SLOT_MEMORY)
                    || t.host
                        .user_data
                        .iter()
                        .any(|u| u.root == RootType::Other(victory_shader::emit::USER_MEMORY_BASE)),
            }
        });
        batchable_by_stages(user_data, later)
    }

    /// Whether draw `draw`, of the pipeline `pso` and in the record buffer
    /// `records`, is one more of the run the list holds (`VICTORY_MESH_BATCH`):
    /// the same pipeline, the same draw state (nothing uncovered changed
    /// since: [`State::mesh_covers_root`]), one argument buffer, and a free
    /// block.
    pub(crate) fn join_mesh(&mut self, pso: usize, records: u64, slot: u32) -> bool {
        // A run of one for the whole run (`VICTORY_MESH_BATCH_CHECK=1`): the
        // same stage and blocks, the batching alone left out.
        if crate::launch::check() {
            return false;
        }
        let Some(run) = self.mesh_batch.as_ref() else {
            return false;
        };
        if run.pso != pso {
            crate::launch::why(crate::launch::WHY_PIPELINE);
            return false;
        }
        if run.records != records {
            crate::launch::why(crate::launch::WHY_BUFFER);
            return false;
        }
        if !run.extends(pso, self.mesh_epoch, records, slot) {
            crate::launch::why(crate::launch::WHY_BLOCKS);
            return false;
        }
        true
    }

    /// The block slot the next mesh draw of the list takes, and the draw that
    /// took it: none past [`crate::launch::BLOCKS_MOST`], where the batch
    /// refuses the draw (and says so) rather than reuse a slot a recorded
    /// dispatch reads.
    pub(crate) fn take_block(&mut self) -> Option<u32> {
        if self.mesh_block_next >= crate::launch::BLOCKS_MOST {
            return None;
        }
        let slot = self.mesh_block_next;
        self.mesh_block_next += 1;
        Some(slot)
    }

    /// Records the mesh draws the list holds as one dispatch
    /// (`crate::launch::flush`, `VICTORY_MESH_BATCH`). Called before anything
    /// else is recorded on the list, and at the end of it (`crate::list`): the
    /// dispatch stands where the run's first draw stood.
    pub(crate) fn flush_mesh(&mut self, list: &HostList) {
        let Some(run) = self.mesh_batch.take() else { return };
        self.mesh_epoch = self.mesh_epoch.wrapping_add(1);
        #[cfg(feature = "diagnostics")]
        list.note_op(|| format!("mesh launch {} draw(s) at {:#x}", run.count, run.base));
        // The scissor of a mesh test (`VICTORY_MESH_TEST=scissor`) is put
        // back where it was, as the draw before the run's first left it.
        self.mesh_scissor(list, true);
        let launched = crate::launch::flush(list, &run);
        self.mesh_scissor(list, false);
        if !launched {
            // (No command list 6 or no budget: the draws are refused as the
            // one draw of a launch without the batch was.)
            return;
        }
        list.list.wrote();
    }

    /// Records the run of merged indirect draws, if there is one
    /// ([`multi`]), as one `ExecuteIndirect` of its records. Called before
    /// anything else is recorded on the list, and at the end of it
    /// (`crate::list`): a run stands where its first draw stood.
    pub(crate) fn flush_multi(&mut self, list: &HostList) {
        const DISPATCH: u32 = 2;
        let Some(run) = self.multi.take() else { return };
        let count = run.record.count;
        let kind = run.record.kind;
        #[cfg(feature = "diagnostics")]
        let at = run.record.at;
        #[cfg(feature = "diagnostics")]
        list.note_op(|| format!("indirect run kind {kind} {count} records at {at:#x}"));
        // SAFETY: an open list; the batch's pass clamped the records into
        // `scratch` and left it readable as arguments; the list is in the
        // state the run's first draw was recorded with, since nothing was
        // recorded between it and this.
        if !(skip_draws() && kind != DISPATCH) {
            // SAFETY: as above.
            unsafe {
                list.list.ExecuteIndirect(&run.signature, count, &run.scratch, run.record.at, None, 0)
            };
        }
        MULTI_STATS[MULTI_RUNS].fetch_add(1, Ordering::Relaxed);
        MULTI_STATS[MULTI_DRAWS].fetch_add(u64::from(count), Ordering::Relaxed);
        MULTI_STATS[MULTI_LONGEST].fetch_max(u64::from(count), Ordering::Relaxed);
        if count == 1 {
            MULTI_STATS[MULTI_ALONE].fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Whether the record of `kind` at `offset` of the host copy `id` can be
    /// one more draw of the run ([`multi`]), its place in the open batch
    /// being `at`: true with the record added to the batch's table and the
    /// run one longer, so nothing at all is recorded for this draw. `None` if
    /// it cannot, or if the batch's table has no place for it.
    fn joined(&mut self, id: u64, offset: u64, kind: u32, buffer: u64, stamp: [usize; 3]) -> Option<u64> {
        let run = self.multi.as_ref()?.record;
        // The place the record would get, before it is added: a run is only
        // one command if its records lie one stride apart.
        let at = self.batch.as_ref()?.table.peek(id, offset, kind)?;
        let next = Record { kind, stride: crate::indirect::batch::SLOT, buffer, at, count: 1, stamp };
        if !extends(run, next) || !self.batch.as_mut()?.table.place_at(id, offset, kind, at) {
            return None;
        }
        self.multi.as_mut()?.record.count += 1;
        Some(at)
    }

    /// Indirect execution of a one-argument signature of `kind` (PC
    /// numbering: 0 draw, 1 indexed draw, 2 dispatch, 10 mesh dispatch) with
    /// records `stride` bytes apart at title address `arguments`, and the
    /// record count at `count` if the title gives one: the GPU reads them
    /// from the buffer's host copy, where earlier dispatches may have
    /// written them. False if it cannot run on the host.
    pub(crate) fn execute_indirect(
        &mut self,
        list: &HostList,
        (kind, stride, max): (u32, u32, u32),
        arguments: u64,
        count: Option<u64>,
    ) -> bool {
        // Skip before the argument clamp can mutate the indirect buffer.
        #[cfg(feature = "diagnostics")]
        if crate::pipeline::is_skipped(self.pipeline as This) {
            crate::pipeline::note_drop(self.pipeline as This);
            return false;
        }
        if crate::pipeline::is_builder(self.pipeline as This) && !crate::pipeline::builder_runs() {
            return false;
        }
        const DRAW: u32 = 0;
        const INDEXED: u32 = 1;
        const DISPATCH: u32 = 2;
        const MESH: u32 = 10;
        #[cfg(feature = "diagnostics")]
        let why = |what: &str| crate::pipeline::note_why(format!("indirect kind {kind}: {what}"));
        #[cfg(not(feature = "diagnostics"))]
        let why = |_: &str| {};
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            #[cfg(feature = "diagnostics")]
            crate::pipeline::note_drop(self.pipeline as This);
            return false;
        };
        // Indirect rectangles (the title's tiled lighting, 256
        // indirect draws a frame, makes their corners from the vertex
        // number) are completed by the pipeline's geometry stage: the
        // arguments stay the title's, three vertices a rectangle. They
        // cannot be expanded on the CPU, which does not know their count.
        // shortcut: in a pipeline without that stage, a rectangle with no
        // per-vertex inputs is drawn as its first triangle (three vertices,
        // half of it), and one with vertex buffers is not drawn.
        let made_rects = !p.rects
            && kind == DRAW
            && self.topology == RECTANGLES
            && !p.inputs.iter().any(|e| !e.per_instance);
        if made_rects {
            once!("indirect rectangles without vertex inputs drawn as their first triangle");
        }
        let matches_kind = match kind {
            DRAW | INDEXED => {
                (self.topology != RECTANGLES || made_rects || p.rects) && !p.compute && !p.mesh
            }
            MESH => !p.compute && p.mesh,
            DISPATCH => p.compute,
            _ => false,
        };
        if !matches_kind {
            why(&format!(
                "pipeline mismatch (compute {}, mesh {}, topology {})",
                p.compute, p.mesh, self.topology
            ));
            return false;
        }
        let len = u64::from(stride) * u64::from(max.max(1));
        let Some(args) = crate::shadow::find_any(arguments, len) else {
            why("arguments outside title buffers");
            return false;
        };
        let counter = match count {
            Some(at) => match crate::shadow::find_any(at, 4) {
                Some(s) => Some((s, at)),
                None => {
                    why("count outside title buffers");
                    return false;
                }
            },
            None => None,
        };
        let Some(signature) = matches!(kind, DRAW | INDEXED | DISPATCH | MESH)
            .then(|| host_signature(kind, stride))
            .flatten()
        else {
            why("no host signature");
            return false;
        };
        if kind == MESH && (mesh_test() == 1 || !mesh_kept(self.pipeline)) {
            why("mesh draws are switched off (VICTORY_MESH_TEST=skip)");
            return false;
        }
        // One mesh record of a pipeline with the launch stage: the draw
        // reads it itself (`crate::launch`), no clamp of ours before it.
        if kind == MESH
            && max == 1
            && count.is_none()
            && let Some(launch) = &p.launch
            && crate::launch::now()
        {
            let offset = args.offset(arguments);
            if !offset.is_multiple_of(4) {
                why("a mesh record not 4-byte aligned");
                return false;
            }
            // The stage reads the record's three words at this offset of the
            // buffer it binds; one that reaches past it would read another
            // draw's bytes (or nothing) and launch what they say.
            if args.left(arguments) < 12 {
                crate::launch::why(crate::launch::WHY_NO_RECORD);
                why("a mesh record past the end of its buffer");
                return false;
            }
            // SAFETY: a live buffer.
            let records = unsafe { args.buffer.GetGPUVirtualAddress() };
            let record = records + offset;
            let pso = p.pso.as_raw() as usize;
            // The draw's block, one of its own for the recording: a dispatch
            // recorded earlier in this list reads its block when the list
            // runs, so a slot is never given twice.
            let slot = if crate::launch::batch() {
                let Some(slot) = self.take_block() else {
                    crate::launch::why(crate::launch::WHY_NO_BLOCK);
                    why("no block slot left for the draw");
                    return false;
                };
                slot
            } else {
                0
            };
            // One more draw of the run the list holds (`VICTORY_MESH_BATCH`)?
            // The run is still the state of its first draw, so this one's
            // bind would change nothing the run reads (its user data, its
            // root views and its tables come from its block).
            let batchable = if crate::launch::batch() {
                match self.mesh_batchable() {
                    None => true,
                    Some(why) => {
                        crate::launch::why(why);
                        false
                    }
                }
            } else {
                false
            };
            let join = batchable && self.join_mesh(pso, records, slot);
            // A run this draw is not one more of is recorded before its bind:
            // the run's dispatch stands where its first draw stood, with the
            // state as it is now.
            if !join {
                self.flush_mesh(list);
                self.flush_multi(list);
            }
            self.window = None;
            args.refresh(list, arguments, len);
            self.march(list, p);
            // The draw's bind runs either way: its user data is the draw's
            // own and a run's block carries it (`State::mesh_values`).
            if !self.prepare_for(list, false, true) {
                why("prepare failed");
                return false;
            }
            #[cfg(feature = "diagnostics")]
            list.note_op(|| {
                self.op_text(
                    format!(
                        "indirect kind {kind} max {max} at {arguments:#x}{}",
                        if join { " joins the launch batch" } else { " launched" }
                    ),
                    false,
                )
            });
            list.keep(&args.buffer);
            let Some(budget) = list.budget() else {
                why("no budget for the launch");
                return false;
            };
            if crate::launch::batch() {
                // (The stage reads the run's blocks and records when the
                // list's next command records the dispatch; a draw that
                // cannot join one is a run of its own, with its block alone.)
                let Some((blocks, _)) = list.block_at(slot) else {
                    crate::launch::why(crate::launch::WHY_NO_BLOCK);
                    why("no blocks buffer for the launch");
                    return false;
                };
                if !self.write_block(list, slot, crate::launch::DIRECT_NONE, offset as u32) {
                    crate::launch::why(crate::launch::WHY_NO_BLOCK);
                    why("no blocks buffer for the launch");
                    return false;
                }
                let run = crate::launch::Batch {
                    pso,
                    epoch: self.mesh_epoch,
                    records,
                    base: record,
                    step: 0,
                    count: 1,
                    roots: launch.roots,
                    budget,
                    blocks,
                    base_slot: slot,
                };
                if batchable {
                    match self.mesh_batch.as_mut().filter(|_| join) {
                        Some(current) => current.count += 1,
                        None => self.mesh_batch = Some(run),
                    }
                    list.list.wrote();
                } else {
                    self.mesh_scissor(list, true);
                    let launched = crate::launch::flush(list, &run);
                    self.mesh_scissor(list, false);
                    if !launched {
                        why("no budget for the launch");
                        return false;
                    }
                    list.list.wrote();
                }
            } else {
                // (Without the switch each record is its own dispatch, as it
                // was: the counts of the stage's constants are one and zero.)
                self.mesh_scissor(list, true);
                let launched = crate::launch::flush(
                    list,
                    &crate::launch::Batch {
                        pso,
                        epoch: self.mesh_epoch,
                        records,
                        base: record,
                        step: 0,
                        count: 1,
                        roots: launch.roots,
                        budget,
                        blocks: 0,
                        base_slot: 0,
                    },
                );
                self.mesh_scissor(list, false);
                if !launched {
                    why("no budget for the launch");
                    return false;
                }
                // (The stage stores the group count into the list's budget.)
                list.list.wrote();
            }
            self.drew(list, Some(p));
            DRAWN.fetch_add(1, Ordering::Relaxed);
            return true;
        }
        // Whatever the list holds for a mesh batch is recorded before this
        // execution's commands: those stood after it in the title's order
        // (`VICTORY_MESH_BATCH`).
        self.flush_mesh(list);
        // Renderer port 1: arguments (or their count) in the title's memory
        // read in place ([`in_place_order`]): clamped alone, right before
        // their execution, after a wait for every earlier shader write.
        let in_place = args.in_place() || counter.as_ref().is_some_and(|(s, _)| s.in_place());
        if in_place {
            in_place_indirect(arguments, kind);
        }
        let ordered = in_place && in_place_order();
        // Alone (`VICTORY_PORT_CONSTANTS_ORDER_ALONE=1`): no batch at all.
        // Else a batch that a shader writing buffers was recorded after is
        // not used: a new one is opened here, after it (what
        // `VICTORY_INDIRECT_BATCH=1` does for every batch).
        let alone = ordered && in_place_alone();
        if ordered {
            if alone || self.batch.as_ref().is_some_and(|b| b.wrote) {
                self.batch = None;
            }
            self.window = None;
        }
        // Under `VICTORY_INDIRECT_MULTI`: a draw whose record lands in the
        // slot right after the run's last is one more draw of the run, and
        // nothing of this execution is recorded (the run's command reads its
        // record where the batch's pass put it, as the first draw's).
        let mergeable = multi()
            && !alone
            && !in_place
            && batches() > 0
            && max == 1
            && count.is_none()
            && kind <= INDEXED;
        let joined = if mergeable {
            args.refresh(list, arguments, len);
            // SAFETY: a live buffer.
            let buffer = self.batch.as_ref().map(|b| unsafe { b.scratch.GetGPUVirtualAddress() });
            match buffer {
                Some(buffer) => {
                    let (id, offset) = (args.id(), args.offset(arguments));
                    let stamp = self.stamp();
                    self.joined(id, offset, kind, buffer, stamp)
                }
                None => None,
            }
        } else {
            None
        };
        if let Some(at) = joined {
            #[cfg(not(feature = "diagnostics"))]
            let _ = at;
            #[cfg(feature = "diagnostics")]
            list.note_op(|| format!("indirect kind {kind} at {arguments:#x} joins the run at {at:#x}"));
            self.window = None;
            self.drew(list, Some(p));
            DRAWN.fetch_add(1, Ordering::Relaxed);
            return true;
        }
        // Not one more draw of the run: the run is recorded before anything
        // of this execution (the clamp below may open a batch of its own, and
        // that would stand before the run's draws and not after them).
        self.flush_multi(list);
        // One record without a count: clamped in a batch (`batches`).
        let batch = if !alone && batches() > 0 && max == 1 && count.is_none() {
            args.refresh(list, arguments, len);
            self.batched(list, &args, arguments, kind)
        } else {
            None
        };
        if batch.is_some() {
            self.window = None;
        }
        // A window of records clamped in one pass (`windows`): for single
        // records without a count buffer, drawn by shaders that store to no
        // buffer. Anything else ends the window: it uses the scratch buffer
        // or may write the arguments.
        const WINDOW_USE: usize = usize::MAX - 0x77;
        let offset = args.offset(arguments);
        let windowed = windows()
            && !ordered
            && kind != DISPATCH
            && max == 1
            && count.is_none()
            && !p.stages.iter().any(|stage| stage.translated().stores);
        // Another host list (a new one after a cut, or this one after its
        // reset) has another scratch buffer, or this one's with old bytes.
        if !windowed || list.first_use(WINDOW_USE) {
            self.window = None;
        }
        let same = |w: &Window| w.copy == args.id() && w.kind == kind && w.stride == stride;
        let hit = self
            .window
            .as_ref()
            .filter(|w| same(w) && offset >= w.base)
            .filter(|w| (offset - w.base) % u64::from(w.step) == 0 && (offset - w.base) / u64::from(w.step) < u64::from(w.records))
            .map(|w| (w.scratch.clone(), offset - w.base));
        // The record is in the batch's place (`crate::indirect::batch`): one
        // of a run of merged draws, under `VICTORY_INDIRECT_MULTI`.
        let from_batch = batch.is_some();
        let (bounded, at) = match batch.or(hit) {
            Some(hit) => hit,
            None => {
                // A record a short step after the last window's last one
                // (the same step as that window's, if it had one): the
                // title walks the buffer, so the ones that step apart
                // after it are clamped with it.
                let (step, records) = match &self.window {
                    Some(w) if windowed && same(w) => {
                        let last = w.base + u64::from(w.records - 1) * u64::from(w.step);
                        let step = offset.saturating_sub(last);
                        let walks = step >= u64::from(stride)
                            && step <= 256
                            && step % 4 == 0
                            && (w.records == 1 || step == u64::from(w.step));
                        if walks {
                            let fit = (args.left(arguments) / step).min(WINDOW_MOST) as u32;
                            (step as u32, (if w.records == 1 { 16 } else { w.records * 2 }).min(fit).max(1))
                        } else {
                            (stride, max)
                        }
                    }
                    _ => (stride, max),
                };
                args.refresh(list, arguments, len.max(u64::from(step) * u64::from(records)));
                if let Some((s, at)) = &counter {
                    s.refresh(list, *at, 4);
                }
                // Bounded first: the clamp binds a compute pipeline of its
                // own and copies clamped active records into a scratch
                // buffer at offset 0.
                let count_arg = counter.as_ref().map(|(s, at)| (&s.buffer, s.offset(*at)));
                // More than the record asked for: a window clamped ahead,
                // whose unfilled slots must not spend the list's budget.
                // (QUIET_WAITS: nothing wrote since our last full wait, so
                // the clamp has nothing to wait for.)
                let wait = !crate::host::rec::quiet_waits() || list.list.wait_needed();
                let bounded = if windowed && records > 1 {
                    crate::indirect::bound_ahead(list, (&args.buffer, offset), (kind, step, records), wait)
                } else {
                    crate::indirect::bound(list, (&args.buffer, offset), count_arg, (kind, step, records), wait)
                };
                let Some(bounded) = bounded else {
                    self.window = None;
                    why("not bounded (no clamp, or arguments not 4-byte aligned)");
                    return false;
                };
                self.host_pipeline = 0;
                self.host_roots[1] = 0;
                self.window = windowed.then(|| Window {
                    copy: args.id(),
                    kind,
                    stride,
                    step,
                    base: offset,
                    records,
                    scratch: bounded.clone(),
                });
                (bounded, 0)
            }
        };
        // (After the clamp of the arguments, which has its own pipeline.)
        self.march(list, p);
        let ran = match kind {
            DRAW | INDEXED => self.prepare(list, kind == INDEXED),
            MESH => self.prepare_for(list, false, true),
            DISPATCH => {
                let bound = self.bind(list, p, true);
                if bound {
                    note_defrag(p, None);
                }
                bound
            }
            _ => false,
        };
        if !ran {
            why("prepare failed");
            return false;
        }
        // A mesh call the launch stage does not take (a count buffer, more
        // than one record): the same pipeline without the stage.
        if kind == MESH
            && let Some(launch) = &p.launch
        {
            if crate::launch::batch() {
                // (A batch's mesh shader reads its user data from the stage's
                // payload: without the stage it would read nothing.)
                why("a mesh call a batch does not launch");
                return false;
            }
            let Some(plain) = launch.plain() else {
                why("no host pipeline without the launch stage");
                return false;
            };
            // SAFETY: an open list and a live pipeline of the same root
            // signature.
            unsafe { list.list.SetPipelineState(plain) };
            self.host_pipeline = windows::core::Interface::as_raw(plain) as usize;
            list.keep(plain);
        }
        #[cfg(feature = "diagnostics")]
        list.note_op(|| {
            self.op_text(format!("indirect kind {kind} max {max} at {arguments:#x}"), kind == DISPATCH)
        });
        #[cfg(feature = "diagnostics")]
        list.ran_indirect(p.pso.as_raw() as usize, &p.name, kind, max, &self.user);
        if kind == MESH {
            self.mesh_scissor(list, true);
        }
        // SAFETY: an open list with everything set; the scratch buffer and
        // host copies are kept alive by the list, and the signature is cached.
        #[cfg(feature = "diagnostics")]
        let stamp = if kind == DISPATCH { crate::host::rtstamps::before(&list.list) } else { None };
        // Under `VICTORY_INDIRECT_MULTI` a draw clamped in a batch starts a
        // run: the command that records it is the one of the draws that follow
        // it in the batch ([`State::flush_multi`]).
        let mut started = false;
        if mergeable && from_batch {
            let slot = crate::indirect::batch::SLOT;
            if let Some(signature) = host_signature(kind, slot) {
                self.multi = Some(Run {
                    record: Record {
                        kind,
                        stride: slot,
                        // SAFETY: a live buffer.
                        buffer: unsafe { bounded.GetGPUVirtualAddress() },
                        at,
                        count: 1,
                        stamp: self.stamp(),
                    },
                    scratch: bounded.clone(),
                    signature,
                });
                started = true;
            }
        }
        if !started && !(skip_draws() && kind != DISPATCH) {
            // SAFETY: as above.
            unsafe {
                list.list.ExecuteIndirect(
                    &signature,
                    max,
                    &bounded,
                    at,
                    counter.as_ref().map(|(s, _)| &s.buffer),
                    counter.as_ref().map_or(0, |(s, at)| s.offset(*at)),
                )
            };
        }
        if kind == MESH {
            self.mesh_scissor(list, false);
        }
        #[cfg(feature = "diagnostics")]
        if stamp.is_some() {
            crate::host::rtstamps::after(&list.list, stamp, self.stamp_kind(p), p.pso.as_raw() as usize, &p.name);
        }
        if kind == DISPATCH {
            self.buffers_written(list);
        } else {
            self.drew(list, Some(p));
        }
        // The scratch buffer stays readable as arguments: the next draw of
        // the window reads it with no barrier, and the next clamp moves it
        // back (`crate::indirect`).
        if kind == DISPATCH {
            DISPATCHED.fetch_add(1, Ordering::Relaxed);
        } else {
            DRAWN.fetch_add(1, Ordering::Relaxed);
        }
        true
    }
}

/// `DispatchX`: the counts are threads (the console's dispatch initiator bit
/// "use thread dimensions"; DexNom/VIctory bc3cd4b0). Taken for groups, a
/// rehydration stage of the structure builder ran up to 64 times its threads
/// and stored over the structures after its own (runs light-1 to light-9).
const THREAD_DIMENSIONS: u32 = 0x20;

/// `VICTORY_THREAD_DIMENSIONS=0`: such counts are taken for groups, as before.
fn thread_dimensions() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_THREAD_DIMENSIONS").is_none_or(|v| v != "0"))
}

/// The groups of `size` threads that hold `threads`.
fn dispatch_groups(threads: [u32; 3], size: [u32; 3]) -> [u32; 3] {
    std::array::from_fn(|i| threads[i].div_ceil(size[i]))
}

/// Where a compute pipeline's user data has a word the host computes: the
/// root parameter and the dword in it.
fn compute_word(p: &HostPipeline, kind: u32) -> Option<(u32, u32)> {
    let stage = p.stages.first().filter(|_| p.compute)?;
    let (param, _) = stage.user_data?;
    let word = stage.translated().host.user_data.iter().find(|u| u.root == RootType::Other(kind))?;
    Some((param, word.index))
}

#[cfg(test)]
mod thread_tests {
    use super::*;

    #[test]
    fn threads_are_counted_in_the_programs_groups() {
        assert_eq!(dispatch_groups([8847, 1, 1], [64, 1, 1]), [139, 1, 1]);
        assert_eq!(dispatch_groups([74, 1, 1], [64, 1, 1]), [2, 1, 1]);
        assert_eq!(dispatch_groups([32, 1, 1], [32, 1, 1]), [1, 1, 1]);
        assert_eq!(dispatch_groups([0, 12, 9], [64, 4, 4]), [0, 3, 3]);
    }
}

/// The host command signature for one argument of `kind` with records
/// `stride` bytes apart (no root arguments, so no root signature), made
/// once.
fn host_signature(kind: u32, stride: u32) -> Option<ID3D12CommandSignature> {
    static MADE: std::sync::Mutex<Vec<((u32, u32), ID3D12CommandSignature)>> =
        std::sync::Mutex::new(Vec::new());
    let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, s)) = made.iter().find(|(k, _)| *k == (kind, stride)) {
        return Some(s.clone());
    }
    let argument = D3D12_INDIRECT_ARGUMENT_DESC {
        Type: D3D12_INDIRECT_ARGUMENT_TYPE(kind as i32),
        ..Default::default()
    };
    let desc = D3D12_COMMAND_SIGNATURE_DESC {
        ByteStride: stride,
        NumArgumentDescs: 1,
        pArgumentDescs: &argument,
        NodeMask: 0,
    };
    let mut signature: Option<ID3D12CommandSignature> = None;
    // SAFETY: a description of one argument; no root arguments.
    let result = unsafe {
        crate::host::host()?.device.CreateCommandSignature(
            &desc,
            None::<&ID3D12RootSignature>,
            &mut signature,
        )
    };
    if let Err(e) = result {
        once!(error = %e, kind, stride, "host command signature refused");
        return None;
    }
    let signature = signature?;
    made.push(((kind, stride), signature.clone()));
    Some(signature)
}

/// Gets what a shader reads or writes through a view ready: buffer data
/// copied, textures moved to the state they need.
pub(crate) fn view_kind(view: &View) -> Option<ResourceType> {
    match view {
        View::Shader(..) | View::Placed(false, ..) => Some(ResourceType::Srv),
        View::Unordered(..) | View::Placed(true, ..) => Some(ResourceType::Uav),
        _ => None,
    }
}

/// The host state a depth view needs of its texture: the read state if the
/// view writes no plane the format has (the title's read-only flags), else
/// the write state.
/// shortcut: whole textures have one state, so a view that writes one of
/// two planes counts as writing.
fn depth_state(texture: &ID3D12Resource, desc: Option<&D3D12_DEPTH_STENCIL_VIEW_DESC>) -> u32 {
    // D16_UNORM and D32_FLOAT: depth formats without a stencil plane.
    const ONE_PLANE: [i32; 2] = [55, 40];
    let Some(desc) = desc else {
        return DEPTH_WRITE;
    };
    let format = if desc.Format.0 == 0 {
        // SAFETY: a live texture; a view without a format has its own.
        unsafe { texture.GetDesc() }.Format.0
    } else {
        desc.Format.0
    };
    let mut needed = D3D12_DSV_FLAG_READ_ONLY_DEPTH.0;
    if !ONE_PLANE.contains(&format) {
        needed |= D3D12_DSV_FLAG_READ_ONLY_STENCIL.0;
    }
    if desc.Flags.0 & needed == needed {
        DEPTH_READ
    } else {
        DEPTH_WRITE
    }
}

/// A few things, up to `N` of them without memory of the heap: what a draw's
/// tables are gone through with, some six lists a stage.
pub(crate) struct Few<T, const N: usize> {
    few: [T; N],
    len: usize,
    /// All of them, if they are more.
    many: Vec<T>,
}

impl<T: Copy + Default, const N: usize> Default for Few<T, N> {
    fn default() -> Self {
        Few { few: [T::default(); N], len: 0, many: Vec::new() }
    }
}

impl<T: Copy, const N: usize> Few<T, N> {
    fn push(&mut self, what: T) {
        if self.many.is_empty() && self.len < N {
            self.few[self.len] = what;
            self.len += 1;
        } else {
            if self.many.is_empty() {
                self.many.extend_from_slice(&self.few);
            }
            self.many.push(what);
        }
    }
}

impl<T, const N: usize> std::ops::Deref for Few<T, N> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        if self.many.is_empty() { &self.few[..self.len] } else { &self.many }
    }
}

impl<T, const N: usize> std::ops::DerefMut for Few<T, N> {
    fn deref_mut(&mut self) -> &mut [T] {
        if self.many.is_empty() { &mut self.few[..self.len] } else { &mut self.many }
    }
}

/// A table made afresh in dynamic slots, in a list ([`State::tables`]).
struct FreshTable {
    first: u32,
    /// Descriptor slots of the copy left null: constant buffers the pipeline
    /// that made it reads as root SRVs (`VICTORY_TABLE_CBV_SRV=1`), a bit a
    /// descriptor; all of them (`u64::MAX`) if one lies past bit 63.
    unwritten: u64,
    /// The list's other copy of the table, for a pipeline that reads as a
    /// descriptor a slot this one left null (or one that skips a slot this
    /// one holds): at most one.
    other: Option<Box<FreshTable>>,
    /// The list's epoch ([`HostList::epoch`]) at which all its entries that
    /// these readers (a stage's list of what it reads, whether it stores, the
    /// tested depth target) read were brought up to date, and whether that read the
    /// tested depth target.
    epoch: u64,
    ready: Vec<((usize, usize, bool, usize), bool)>,
}

/// Whether a table a list reads again, with nothing changed in the list
/// since, is left as it is (`VICTORY_READY_ONCE=0`: every entry is gone
/// through again at every draw).
fn ready_once() -> bool {
    crate::toggled!("VICTORY_READY_ONCE")
}

/// Whether an entry of a table not made afresh, read again in a list for the
/// same reader with nothing changed in the list since, is left as it is
/// (`VICTORY_TABLE_SAME=1`; off by default: every entry is gone through
/// again at every draw). Not entries read as unordered access.
fn table_same() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_TABLE_SAME"))
}

/// Whether a table made afresh with no constant views in it is used as it
/// is by the frame's other lists that ask for the same one
/// (`VICTORY_SHARED_TABLES=1`; off, each list makes its own, as before).
fn shared_tables() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_SHARED_TABLES"))
}

/// Whether a shared table whose last list has run is kept for the frame's
/// later lists (parked) instead of going back at once
/// (`VICTORY_PARK_TABLES=1`, with [`shared_tables`]). In one run lists asked
/// again for 516 million slots' worth of tables another list had made that
/// frame with no constant views, of 656 million made, and found none of
/// them shared: the first list had run and given them back before the next
/// one asked.
fn park_tables() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_PARK_TABLES"))
}

/// Whether a table made afresh is copied and its slots' replaced objects
/// retired in one batch (`VICTORY_TABLE_BATCH=1`; off, one
/// `CopyDescriptorsSimple` a slot and one `RETIRED` take an object, as
/// before).
fn table_batch_on() -> bool {
    // A/B-able in one run (`VICTORY_AB=<s>,VICTORY_TABLE_BATCH`): the bit once, then a load.
    static BIT: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    if let Some(bit) = *BIT.get_or_init(|| crate::ab::bit("VICTORY_TABLE_BATCH")) {
        return crate::ab::on(bit);
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_TABLE_BATCH"))
}

/// Whether each recording thread reserves dynamic descriptor slots in a
/// local slab (`VICTORY_DYNAMIC_SLAB=1`; off, one locked call a table).
fn dynamic_slab_on() -> bool {
    // A/B-able in one run (`VICTORY_AB=<s>,VICTORY_DYNAMIC_SLAB`): the bit once, then a load.
    static BIT: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    if let Some(bit) = *BIT.get_or_init(|| crate::ab::bit("VICTORY_DYNAMIC_SLAB")) {
        return crate::ab::on(bit);
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_DYNAMIC_SLAB"))
}

/// The dynamic slots a recording thread takes at once with
/// [`dynamic_slab_on`]: 256 tables of the world's 3.3 slots.
const DYNAMIC_SLAB: u32 = 256;

/// The slabs taken since the frame line and the slots they took.
static TABLE_SLABS: AtomicU64 = AtomicU64::new(0);
static TABLE_SLAB_SLOTS: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// The batch a table's copies and retirements are collected in
    /// (`VICTORY_TABLE_BATCH=1`): one a recording thread, kept for its
    /// buffers.
    static TABLE_BATCH: std::cell::RefCell<crate::descriptor::host::TableBatch> = Default::default();
}

/// `true` once the tables parked in the title heap at `heap` went back, if
/// any were.
fn unpark_room(heap: usize, host: &crate::descriptor::host::HostHeap) -> bool {
    shared_tables() && park_tables() && SharedTables::unpark(heap, host)
}

/// `n` dynamic slots of `host` once the tables parked in the title heap at
/// `heap` went back, if any were.
fn unparked_room(heap: usize, host: &crate::descriptor::host::HostHeap, n: u32) -> Option<u32> {
    unpark_room(heap, host).then(|| host.dynamic(n)).flatten()
}

/// Title heap, then the table, its slot count and a hash of its records.
type FreshKey = (usize, (u64, u32, u64));

/// Tables made afresh this frame that other lists use as they are
/// ([`shared_tables`]). A run of dynamic slots is given back once the last
/// list using it has run, or with [`park_tables`] kept until the next frame
/// or until a table finds no room.
#[derive(Default)]
struct SharedTables {
    frame: u64,
    /// Key and host heap id: first dynamic slot, made this frame.
    made: std::collections::HashMap<(FreshKey, u64), u32>,
    /// (title heap, host heap id, first dynamic slot): slot count, lists
    /// using it (0: parked), key.
    held: std::collections::HashMap<(usize, u64, u32), (u32, u32, (u64, u32, u64))>,
    /// Runs parked.
    parked: u32,
    /// Parked runs of past frames, to go back once the lock is let go:
    /// (title heap, host heap id, first dynamic slot, slot count).
    gone: Vec<(usize, u64, u32, u32)>,
}

static SHARED_TABLES: std::sync::Mutex<Option<SharedTables>> = std::sync::Mutex::new(None);

impl SharedTables {
    fn this_frame(&mut self, frame: u64) {
        if self.frame != frame {
            self.frame = frame;
            self.made.clear();
            self.unparked(None);
        }
    }

    /// Moves the parked runs of one title heap and host heap (of all for
    /// `None`) to `gone`; whether there were any.
    fn unparked(&mut self, heap: Option<(usize, u64)>) -> bool {
        if self.parked == 0 {
            return false;
        }
        let before = self.gone.len();
        let (made, gone) = (&mut self.made, &mut self.gone);
        self.held.retain(|&(at, id, first), &mut (n, users, key)| {
            if users > 0 || heap.is_some_and(|h| h != (at, id)) {
                return true;
            }
            if made.get(&((at, key), id)) == Some(&first) {
                made.remove(&((at, key), id));
            }
            gone.push((at, id, first, n));
            false
        });
        let taken = self.gone.len() - before;
        self.parked = self.parked.saturating_sub(taken as u32);
        taken > 0
    }

    /// The first slot of the table made this frame for `key`, now used by
    /// one list more.
    fn found(&mut self, frame: u64, key: FreshKey, id: u64) -> Option<u32> {
        self.this_frame(frame);
        let first = *self.made.get(&(key, id))?;
        self.used(key.0, id, first)
    }

    fn used(&mut self, heap: usize, id: u64, first: u32) -> Option<u32> {
        let users = &mut self.held.get_mut(&(heap, id, first))?.1;
        if *users == 0 {
            // (A run found again is a parked one: some list let go of it
            // without the run going back.)
            self.parked = self.parked.saturating_sub(1);
        }
        *users += 1;
        Some(first)
    }

    fn added(&mut self, frame: u64, key: FreshKey, id: u64, first: u32, n: u32) {
        self.this_frame(frame);
        self.made.insert((key, id), first);
        self.held.insert((key.0, id, first), (n, 1, key.1));
    }

    /// One list less uses the run at `first`: its slot count once none does
    /// and it is not parked.
    fn dropped(&mut self, heap: usize, id: u64, first: u32, park: bool) -> Option<u32> {
        let held = self.held.get_mut(&(heap, id, first))?;
        held.1 = held.1.saturating_sub(1);
        if held.1 > 0 {
            return None;
        }
        // Still the run a list asking for this table would find.
        if park && self.made.get(&((heap, held.2), id)) == Some(&first) {
            self.parked += 1;
            return None;
        }
        let (n, _, key) = self.held.remove(&(heap, id, first))?;
        if self.made.get(&((heap, key), id)) == Some(&first) {
            self.made.remove(&((heap, key), id));
        }
        Some(n)
    }

    fn find(key: FreshKey, id: u64) -> Option<u32> {
        let mut guard = SHARED_TABLES.lock().unwrap_or_else(|e| e.into_inner());
        let shared = guard.get_or_insert_with(Default::default);
        let found = shared.found(crate::frame::current(), key, id);
        let gone = std::mem::take(&mut shared.gone);
        drop(guard);
        Self::give_back(gone);
        found
    }

    fn add(key: FreshKey, id: u64, first: u32, n: u32) {
        let mut guard = SHARED_TABLES.lock().unwrap_or_else(|e| e.into_inner());
        let shared = guard.get_or_insert_with(Default::default);
        shared.added(crate::frame::current(), key, id, first, n);
        let gone = std::mem::take(&mut shared.gone);
        drop(guard);
        Self::give_back(gone);
    }

    /// Runs parked in past frames go back.
    fn give_back(gone: Vec<(usize, u64, u32, u32)>) {
        for (heap, _, first, n) in gone {
            crate::descriptor::release_dynamic(heap, first, n);
            TABLES_UNPARKED.fetch_add(1, Ordering::Relaxed);
            TABLES_SLOTS_UNPARKED.fetch_add(u64::from(n), Ordering::Relaxed);
        }
    }

    /// The runs parked in the title heap at `heap` go back to `host`, its
    /// host heap; whether there were any.
    fn unpark(heap: usize, host: &crate::descriptor::host::HostHeap) -> bool {
        let mut guard = SHARED_TABLES.lock().unwrap_or_else(|e| e.into_inner());
        let Some(shared) = guard.as_mut() else {
            return false;
        };
        let before = shared.gone.len();
        if !shared.unparked(Some((heap, host.id()))) {
            return false;
        }
        let ours = shared.gone.split_off(before);
        drop(guard);
        for (_, _, first, n) in ours {
            host.release(first, n);
            TABLES_UNPARKED.fetch_add(1, Ordering::Relaxed);
            TABLES_SLOTS_UNPARKED.fetch_add(u64::from(n), Ordering::Relaxed);
        }
        true
    }

    fn let_go(heap: usize, id: u64, first: u32) {
        let n = SHARED_TABLES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
            .and_then(|shared| shared.dropped(heap, id, first, park_tables()));
        if let Some(n) = n {
            crate::descriptor::release_dynamic(heap, first, n);
        }
    }
}

/// A hash of records' words: 64 bits, two multiplications a record. (The
/// standard library's took 3 % of the recording threads' time.)
#[derive(Default)]
struct RecordHash(u64);

impl RecordHash {
    fn add(&mut self, [a, b, c]: [u32; 3]) {
        let fold = |x: u64, y: u64| {
            let p = u128::from(x) * u128::from(y);
            p as u64 ^ (p >> 64) as u64
        };
        let words = u64::from(a) << 32 | u64::from(b);
        let first = fold(self.0 ^ words ^ 0x2d35_8dcc_aa6c_78a5, 0x8bb8_4b93_962e_acc9 ^ u64::from(c));
        self.0 = fold(first ^ 0x4b33_a62e_d433_d4a3, 0x4d5a_2da5_1de1_aa47 ^ self.0.rotate_left(23)) ^ first;
    }
}

fn readable(list: &HostList, kind: ResourceType, view: &View) {
    const UNORDERED_ACCESS: u32 = 0x8;
    let placed = crate::descriptor::host::placed_texture(view);
    let view = placed.as_ref().unwrap_or(view);
    // Buffer views read title memory: their range is copied at submission;
    // what shaders write through unordered access goes back to it after.
    if let Some((shadow, address, len)) = crate::descriptor::host::buffer_copy(view) {
        shadow.refresh(list, address, len);
        if kind == ResourceType::Uav {
            // A shader that cannot store to buffers leaves the range as
            // the title has it: nothing to find afterwards.
            if STORES.get() || !write_skip() {
                // For root views at this buffer (`VICTORY_DECLARED_EXACT=1`):
                // the range the record gives, which this declaration is.
                crate::descriptor::host::note_view(view);
                crate::descriptor::host::note_range(address, len);
                if crate::descriptor::host::declared_exact() {
                    crate::host::declared(&shadow, address, len as usize, len as usize, None);
                }
                #[cfg(feature = "diagnostics")]
                crate::host::wide_write(address, len, 0);
                shadow.gpu_writes(list, address, len);
            } else {
                #[cfg(feature = "diagnostics")]
                {
                    crate::copystat::add(crate::copystat::C::GpuWritesLeftOut, 1);
                    crate::copystat::add(crate::copystat::C::GpuWritesLeftOutBytes, len);
                }
            }
        }
    }
    match (view, kind) {
        (View::Shader(resource, _), ResourceType::Srv) => {
            // A view the title placed, in another format, in the memory of
            // a texture the host writes: that texture's texels, copied on
            // the host (title memory does not have them).
            let aliased = crate::resource::alias_of(*resource as This)
                .is_some_and(|source| crate::texture::alias(list, *resource as This, source.get()));
            if !aliased
                && let Some(t) = crate::resource::host_copy(*resource as This)
                && t.flags() & 0x7 == 0
            {
                // (A texture the title writes: no target, depth or unordered
                // access, `crate::texture::title_written`.)
                // Of a texture the title placed, the levels the view shows.
                let first = match (&placed, view) {
                    (Some(_), View::Shader(_, Some(desc))) => crate::resource::first_mip(desc),
                    _ => 0,
                };
                crate::texture::upload_from(list, *resource as This, first);
            }
            // A depth texture shaders also write: what they wrote, first.
            list.twin_use(*resource as This, false, false);
            // The depth target the draw only tests is read in both ways at
            // once: both read states, which its preparation asks for too.
            let (tested, _) = TESTED_DEPTH.get();
            let state = if tested != 0 && tested == *resource {
                TESTED_DEPTH.set((tested, true));
                DEPTH_READ | SHADER_RESOURCE
            } else {
                SHADER_RESOURCE
            };
            crate::list::ensure_state(list, *resource as This, state);
            #[cfg(feature = "diagnostics")]
            if tracing::enabled!(tracing::Level::DEBUG)
                && let Some(t) = crate::resource::host_resource(*resource as This)
            {
                // SAFETY: a live resource.
                let d = unsafe { t.GetDesc() };
                if d.Flags.0 & 7 == 0 {
                    tracing::debug!(
                        resource = format_args!("{resource:#x}"),
                        ?d,
                        "a shader reads a texture the title fills"
                    );
                }
            }
        }
        (View::Unordered(resource, _, _), ResourceType::Uav) => {
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(*resource as This);
            // Some compute-written textures are also read by the title CPU.
            list.texture_written(*resource as This);
            // Unordered access to a depth texture is its colour twin's.
            if !list.twin_use(*resource as This, true, true) {
                crate::list::ensure_state(list, *resource as This, UNORDERED_ACCESS);
            }
        }
        _ => {}
    }
}

/// The pixel shaders whose draws get their slots listed
/// ([`State::slots_text`]): `VICTORY_LIST_SLOTS`, hash prefixes separated
/// by commas. None by default.
#[cfg(feature = "diagnostics")]
fn list_slots() -> &'static [String] {
    static LIST: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    LIST.get_or_init(|| {
        std::env::var("VICTORY_LIST_SLOTS")
            .unwrap_or_default()
            .split(',')
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect()
    })
}

/// A fingerprint of the 4 KiB of title memory at `at` (FNV-1a, 64 bits; of
/// 4 KiB of zeros it is always the same value, which `slots.py` knows), or
/// "unreadable".
#[cfg(feature = "diagnostics")]
fn print_4k(at: u64) -> String {
    let mut bytes = [0u8; 4096];
    if at == 0 || !crate::host::read_into(at as *const u8, &mut bytes) {
        return "unreadable".into();
    }
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for b in bytes {
        hash = (hash ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// The `bytes` of title memory at `at`: how many are mapped, and the
/// fingerprints of the first and the last 4 KiB (a texture's smallest
/// levels lie first, its largest last).
#[cfg(feature = "diagnostics")]
fn memory_state(at: u64, bytes: u64) -> String {
    let mapped = crate::texture::mapped_bytes(at as *const u8, bytes as usize);
    let last = at + bytes.saturating_sub(4096);
    format!("memory={at:#x} mapped={mapped}/{bytes} first4k={} last4k={}", print_4k(at), print_4k(last))
}

/// Title texture `this` for the frame listing: its size, whether it has a
/// host copy (not made here), its staging buffer's state, whether the host
/// copied into it, and its memory ([`memory_state`]).
#[cfg(feature = "diagnostics")]
fn texture_state(this: This) -> String {
    let Some((at, desc)) = crate::resource::texture_memory(this) else {
        return "not a texture".into();
    };
    // SAFETY: 56 bytes in the description's layout.
    let words = unsafe { std::ptr::from_ref(&desc).cast::<[u32; 14]>().read_unaligned() };
    let bytes = crate::resource::placed_bytes(&words).unwrap_or(0);
    let staged = match crate::texture::staged_state(this) {
        Some((uploaded, dirty)) => format!("staged=yes uploaded={uploaded} dirty={dirty}"),
        None => "staged=no".into(),
    };
    format!(
        "{}x{} f{} levels={} host_copy={} {staged} host_written={} title_fills={} {}",
        u64::from(words[4]) | u64::from(words[5]) << 32,
        words[6],
        words[8],
        words[7] >> 16,
        crate::resource::host_made(this).is_some(),
        crate::texture::host_wrote(this as usize),
        crate::resource::title_fills(this),
        memory_state(at as u64, bytes)
    )
}

/// A view of the title's heap for the frame listing: a texture with its
/// state ([`texture_state`]; a placed one that has no resource yet with
/// its memory alone), anything else in a few words.
#[cfg(feature = "diagnostics")]
fn view_state(view: Option<&View>) -> String {
    match view {
        None => "no view".into(),
        Some(View::Placed(false, r, d)) if r[0] != 1 => {
            let address = u64::from(d[10]) | u64::from(d[11]) << 32;
            let state = match crate::resource::texture_at_made(address, r) {
                Some(this) => texture_state(this),
                None => format!(
                    "{}x{} f{} levels={} resource=none {}",
                    u64::from(r[4]) | u64::from(r[5]) << 32,
                    r[6],
                    r[8],
                    r[7] >> 16,
                    memory_state(address, crate::resource::placed_bytes(r).unwrap_or(0))
                ),
            };
            // (Last, so that readers of the older lines still find
            // theirs: the level the view starts at, and how many it shows.)
            format!("placed texture view_format={} {state} view_levels={}+{}", d[0], d[4], d[5] as i32)
        }
        Some(View::Shader(r, d)) if crate::resource::texture_memory(*r as This).is_some() => {
            format!(
                "texture object {r:#x} view_format={} {} view_levels={}",
                d.as_ref().map_or(0, |d| d[0]),
                texture_state(*r as This),
                d.as_ref().map_or("all".to_owned(), |d| format!("{}+{}", d[4], d[5] as i32))
            )
        }
        Some(v) => format!("{v:?}").chars().take(80).collect(),
    }
}

/// A view in a few words (diagnostics builds).
#[cfg(feature = "diagnostics")]
fn describe(view: Option<&View>) -> String {
    let texture = |r: This| {
        crate::resource::host_made(r).map(|t| {
            // SAFETY: a live resource.
            let d = unsafe { t.GetDesc() };
            format!("{}x{} f{} flags {:#x} of {r:?}", d.Width, d.Height, d.Format.0, d.Flags.0)
        })
    };
    match view {
        None => "no view".into(),
        Some(v @ View::Shader(r, _)) => texture(*r as This)
            .unwrap_or_else(|| format!("buffer {:?}", crate::descriptor::host::buffer_range(v))),
        Some(v @ View::Unordered(r, ..)) => match texture(*r as This) {
            Some(t) => format!("uav texture {t}"),
            None => format!(
                "uav resource {r:#x} buffer {:?}",
                crate::descriptor::host::buffer_range(v)
            ),
        },
        Some(View::Placed(u, r, d)) => format!(
            "placed uav={u} dim {} {}x{} f{} layout {:#x} at {:#x}",
            r[0],
            u64::from(r[4]) | u64::from(r[5]) << 32,
            r[6],
            r[8],
            r[11],
            u64::from(d[10]) | u64::from(d[11]) << 32
        ),
        // The first four values, as a colour rectangle's constants are.
        Some(View::Constant(address, size))
            if *size >= 16 && crate::texture::committed(*address as *const u8, 16) =>
        {
            // SAFETY: 16 committed bytes of title memory.
            let v = unsafe { (*address as *const [f32; 4]).read_unaligned() };
            format!("Constant({address:#x}, {size}) {v:?}")
        }
        Some(v) => format!("{v:?}").chars().take(60).collect(),
    }
}

/// The console's own primitive topologies.
const TRIANGLE_FAN: u32 = 6;
const RECTANGLES: u32 = 17;
const LINE_LOOP: u32 = 18;
const QUADS: u32 = 19;
const QUAD_STRIP: u32 = 20;

/// Fixed-function state, straight onto the host list.
pub(crate) fn viewports(list: &HostList, viewports: &[D3D12_VIEWPORT]) {
    // SAFETY: an open list.
    unsafe { list.list.RSSetViewports(viewports) };
}

pub(crate) fn scissors(list: &HostList, rects: &[RECT]) {
    // SAFETY: an open list.
    unsafe { list.list.RSSetScissorRects(rects) };
}

pub(crate) fn blend_factor(list: &HostList, factor: Option<&[f32; 4]>) {
    // SAFETY: an open list.
    unsafe { list.list.OMSetBlendFactor(factor) };
}

pub(crate) fn stencil_ref(list: &HostList, reference: u32) {
    #[cfg(feature = "diagnostics")]
    crate::capture::op(std::ptr::from_ref(list) as usize, || format!("STENCIL REF {reference:#x}"));
    // SAFETY: an open list.
    unsafe { list.list.OMSetStencilRef(reference) };
}

pub(crate) fn depth_bounds(list: &HostList, min: f32, max: f32) {
    #[cfg(feature = "diagnostics")]
    crate::capture::op(std::ptr::from_ref(list) as usize, || {
        format!("DEPTH BOUNDS {min}..{max}")
    });
    if crate::host::host().is_some_and(|h| h.depth_bounds())
        && let Ok(l1) = list.list.cast::<ID3D12GraphicsCommandList1>()
    {
        // SAFETY: an open list on a device that supports depth bounds.
        unsafe { l1.OMSetDepthBounds(min, max) };
    }
}

/// Per-frame texture staging byte budget scaled from the adapter's local VRAM
/// budget (`None` keeps the 192 MiB 12 GiB baseline).
fn staging_budget_per_frame(vram_budget: Option<u64>) -> u64 {
    const GIB: u64 = 1 << 30;
    const MIB: u64 = 1 << 20;
    match vram_budget {
        Some(budget) if budget <= 6 * GIB => 96 * MIB,
        Some(budget) if budget >= 20 * GIB => 384 * MIB,
        Some(budget) if budget > 12 * GIB => 256 * MIB,
        _ => 192 * MIB,
    }
}

#[cfg(test)]
mod tests {
    use super::{next_texture_recheck, staging_budget_per_frame};

    #[test]
    fn a_record_joins_a_run_only_in_the_slot_after_it() {
        const SLOT: u32 = 32;
        let run = |count: u32| super::Record {
            kind: 1,
            stride: SLOT,
            buffer: 0x1000,
            at: 0x200,
            count,
            stamp: [7, 8, 4],
        };
        let next = |at: u64| super::Record { at, count: 1, ..run(1) };
        // One stride after the run's last, in the same buffer and state.
        assert!(super::extends(run(1), next(0x200 + 32)));
        assert!(super::extends(run(3), next(0x200 + 3 * 32)));
        // Anywhere else: a record of another slot, of another buffer, of
        // another signature or state.
        assert!(!super::extends(run(1), next(0x200)));
        assert!(!super::extends(run(1), next(0x200 + 64)));
        assert!(!super::extends(run(1), next(0x200 + 3 * 32)));
        assert!(!super::extends(run(1), super::Record { buffer: 0x2000, ..next(0x200 + 32) }));
        assert!(!super::extends(run(1), super::Record { kind: 0, ..next(0x200 + 32) }));
        assert!(!super::extends(run(1), super::Record { stride: 16, ..next(0x200 + 32) }));
        assert!(!super::extends(run(1), super::Record { stamp: [7, 8, 5], ..next(0x200 + 32) }));
        // A record that is not one command (a title's own count) never joins.
        assert!(!super::extends(run(1), super::Record { count: 2, ..next(0x200 + 32) }));
        // A batch has no more places, and one command is not made longer.
        let full = super::MULTI_MOST;
        assert!(!super::extends(run(full), next(0x200 + u64::from(full) * 32)));
    }

    #[test]
    fn only_previously_changed_textures_keep_the_final_recheck_interval() {
        for changed in [false, true] {
            assert_eq!(next_texture_recheck(0, changed), Some((1, 12)));
            assert_eq!(next_texture_recheck(1, changed), Some((2, 40)));
            assert_eq!(next_texture_recheck(2, changed), Some((3, 120)));
            assert_eq!(next_texture_recheck(3, changed), Some((4, 400)));
        }
        assert_eq!(next_texture_recheck(4, false), None);
        let (looks, wait) = next_texture_recheck(4, true).unwrap();
        assert_eq!((looks, wait), (4, 400));
        assert_eq!(next_texture_recheck(looks, true), Some((4, 400)));
    }

    #[test]
    fn staging_budget_scales_with_vram_budget() {
        const GIB: u64 = 1 << 30;
        const MIB: u64 = 1 << 20;
        assert_eq!(staging_budget_per_frame(None), 192 * MIB);
        assert_eq!(staging_budget_per_frame(Some(4 * GIB)), 96 * MIB);
        assert_eq!(staging_budget_per_frame(Some(6 * GIB)), 96 * MIB);
        assert_eq!(staging_budget_per_frame(Some(8 * GIB)), 192 * MIB);
        assert_eq!(staging_budget_per_frame(Some(12 * GIB)), 192 * MIB);
        assert_eq!(staging_budget_per_frame(Some(13 * GIB)), 256 * MIB);
        assert_eq!(staging_budget_per_frame(Some(14 * GIB)), 256 * MIB);
        assert_eq!(staging_budget_per_frame(Some(16 * GIB)), 256 * MIB);
        assert_eq!(staging_budget_per_frame(Some(20 * GIB)), 384 * MIB);
        assert_eq!(staging_budget_per_frame(Some(24 * GIB)), 384 * MIB);
        assert_eq!(staging_budget_per_frame(Some(32 * GIB)), 384 * MIB);
    }
}

/// The two decisions a run of mesh draws is made of, in the shape wave 448
/// showed: 2,422 records went as 2,422 dispatches (ratio 1.0), 1,982 of them
/// "a pipeline a batch cannot take", and the runs that were taken died at
/// the title's per-draw root arguments. Neither test builds a device: they
/// call the same decision the live path calls.
#[cfg(test)]
mod batch_run_tests {
    use super::{batchable_by_stages, covers_root_argument, Reads, StageNeed};
    use crate::launch::{END_CBV, END_STAGE, END_UAV, WHY_MEMORY, WHY_PAYLOAD, WHY_TABLE};

    fn nothing() -> Reads {
        Reads::default()
    }

    /// The title builds a table per draw and rebinds the mesh stage's root
    /// slot before each one; the index the mesh shader finds that table by
    /// is a user-data dword, which the batch's block carries. Before the fix
    /// the table alone ended the run, so no run ever grew past one draw.
    #[test]
    fn a_mesh_stage_table_rebind_does_not_end_the_run() {
        assert_eq!(covers_root_argument(0, Reads { table: true, ..nothing() }), None);
        // The same table read by the pixel stage is bound once for the run.
        assert_eq!(
            covers_root_argument(1, Reads { table: true, ..nothing() }),
            Some(END_STAGE)
        );
    }

    /// What the mesh stage does cover (its user data and its root views) and
    /// what it does not (a root CBV's address, a root UAV's view); a
    /// parameter no stage of the pipeline binds asks for nothing.
    #[test]
    fn the_mesh_stage_covers_its_user_data_and_root_views_only() {
        assert_eq!(covers_root_argument(0, Reads { user: true, ..nothing() }), None);
        assert_eq!(covers_root_argument(0, Reads { srv: true, ..nothing() }), None);
        assert_eq!(
            covers_root_argument(0, Reads { cbv: true, ..nothing() }),
            Some(END_CBV)
        );
        assert_eq!(
            covers_root_argument(0, Reads { uav: true, ..nothing() }),
            Some(END_UAV)
        );
        assert_eq!(
            covers_root_argument(1, Reads { user: true, ..nothing() }),
            Some(END_STAGE)
        );
        assert_eq!(
            covers_root_argument(1, Reads { srv: true, ..nothing() }),
            Some(END_STAGE)
        );
        assert_eq!(covers_root_argument(0, nothing()), None);
    }

    /// A mesh stage that reads no user data does not make a pipeline
    /// batchable by itself: the pixel stage's per-draw table changes the
    /// index it reads inside `bind`, out of sight of the title's calls. The
    /// early return that accepted such pipelines was why 1,982 draws a frame
    /// were taken for batchable while never sharing a dispatch.
    #[test]
    fn a_mesh_stage_without_user_data_still_looks_at_the_pixel_stage() {
        let clean = StageNeed::default();
        assert_eq!(batchable_by_stages(None, std::iter::empty()), None);
        assert_eq!(
            batchable_by_stages(None, std::iter::once(StageNeed { table: true, ..clean })),
            Some(WHY_TABLE)
        );
        assert_eq!(
            batchable_by_stages(None, std::iter::once(StageNeed { memory: true, ..clean })),
            Some(WHY_MEMORY)
        );
        // The payload holds 64 dwords; one more cannot be carried.
        assert_eq!(batchable_by_stages(Some(64), std::iter::empty()), None);
        assert_eq!(batchable_by_stages(Some(65), std::iter::empty()), Some(WHY_PAYLOAD));
        // A clean pixel stage is what a run of depth-only mesh draws has.
        assert_eq!(batchable_by_stages(Some(8), [clean, clean].into_iter()), None);
    }
}

#[cfg(test)]
mod record_hash_tests {
    use super::{Few, RecordHash};

    #[test]
    fn a_few_things_are_kept_in_order_however_many() {
        for n in 0..10u32 {
            let mut few: Few<u32, 4> = Few::default();
            (0..n).for_each(|i| few.push(n - i));
            assert_eq!(few.to_vec(), (0..n).map(|i| n - i).collect::<Vec<_>>());
            few.sort_unstable();
            assert_eq!(few.to_vec(), (1..=n).collect::<Vec<_>>());
        }
    }

    #[test]
    fn records_that_differ_hash_apart() {
        let of = |records: &[[u32; 3]]| {
            let mut h = RecordHash::default();
            records.iter().for_each(|r| h.add(*r));
            h.0
        };
        let mut seen = std::collections::HashSet::new();
        // One record, one word or two of it different; runs of zeros; order.
        for a in 0..64u32 {
            for b in 0..64u32 {
                for c in [0, 1, 0x8000_0000, u32::MAX] {
                    assert!(seen.insert(of(&[[a, b, c]])));
                    assert!(seen.insert(of(&[[1, 2, 3], [a, b, c]])));
                    assert!(seen.insert(of(&[[a, b, c], [1, 2, 3], [0, 0, 0]])));
                }
            }
        }
        assert!(seen.insert(of(&[])));
        // (One record of zeros is among the above.)
        let zeros: Vec<u64> = (2..100).map(|n| of(&vec![[0; 3]; n])).collect();
        assert!(zeros.iter().all(|h| seen.insert(*h)));
    }
}

#[cfg(test)]
mod shared_table_tests {
    use super::*;
    use windows::core::s;

    fn cbv(slot: u8, descriptor: u32) -> UsedResource {
        UsedResource {
            kind: ResourceType::Cbv, root: RootType::Table,
            table_offset_dwords: descriptor * 8, lower_bound: descriptor,
            stride: 8, dwords: 4, user_data: 0, slot,
        }
    }

    /// Different stage extents formerly exhausted a heap with 130 slots
    /// left (6 + 128). Both now read the original slots from one snapshot,
    /// including constants written between recording and submission.
    #[test]
    fn stages_share_a_snapshot_under_descriptor_pressure() {
        let host = crate::host::host().expect("D3D12 device required for this regression");
        let mut title: This = std::ptr::null_mut();
        let desc = [0u32, 128, 1, 0, 0, 0, 0, 0];
        let iid = crate::object::guid(0x8efb471d, 0x616c, 0x4f49, [0x90, 0xf7, 0x12, 0x7b, 0xb7, 0x63, 0xfa, 0x51]);
        assert_eq!(crate::descriptor::create_heap(std::ptr::null_mut(), desc.as_ptr().cast(), &iid, &mut title), 0);
        struct Title(This);
        impl Drop for Title { fn drop(&mut self) { crate::object::release(self.0); } }
        let _title = Title(title);
        let heap = crate::descriptor::heap(title);
        let h = heap.host().unwrap();
        let reserved = h.dynamic_capacity() - 130;
        let first = h.dynamic(reserved).unwrap();
        struct Reservation<'a>(&'a crate::descriptor::host::HostHeap, u32, u32);
        impl Drop for Reservation<'_> { fn drop(&mut self) { self.0.release(self.1, self.2); } }
        let _reservation = Reservation(h, first, reserved);
        #[repr(C, align(256))]
        struct Constants([u32; 64]);
        let mut a = Box::new(Constants([0; 64]));
        let mut b = Box::new(Constants([0; 64]));
        for (slot, data) in [(5, &a.0), (127, &b.0)] {
            let address = data.as_ptr() as u64;
            crate::descriptor::create_cbv(std::ptr::null_mut(), &[address as u32, (address >> 32) as u32, 256, 0], heap.start + slot * 32);
        }
        let vs = TablePlan::new(&[cbv(0, 5)], &[]);
        let ps = TablePlan::new(&[cbv(0, 127)], &[]);
        let mut state = State::default();
        state.heaps = [title as usize, 0];
        state.graphics = vec![Root::Table(heap.start)];
        // Establish the old separate-allocation failure without dispatching it.
        {
            let list = host.new_list().unwrap();
            let mut separate = State::default();
            separate.heaps = state.heaps;
            separate.graphics = state.graphics.clone();
            assert_ne!(separate.tables(&list, &vs, false)[0].1, u32::MAX);
            assert_eq!(separate.tables(&list, &ps, false)[0].1, u32::MAX);
        }
        let extents = state.table_extents([&vs, &ps], false, &[]);
        assert_eq!(&*extents, &[(0, 128)]);
        // A stage bound directly into title slots needs no snapshot and
        // must not enlarge another stage's allocation.
        let mut direct = cbv(0, 127);
        direct.kind = ResourceType::Srv;
        let direct = TablePlan::new(&[direct], &[]);
        assert_eq!(&*state.table_extents([&vs, &direct], false, &[]), &[(0, 6)]);
        let invalid = TablePlan::new(&[cbv(0, 128)], &[]);
        assert_eq!(&*state.table_extents([&vs, &invalid], false, &[]), &[(0, 6)]);
        // Dynamic descriptor offsets use the currently bound constants.
        state.graphics.push(Root::Constants(vec![127]));
        let indexed = TablePlan::new(&[cbv(0, 5)], &[RootIndexedView {
            table_slot: 0, constant_slot: 1, constant_dword: 0, byte_offset: 0, shift: 5,
        }]);
        assert_eq!(&*state.table_extents([&vs, &indexed], false, &[]), &[(0, 128)]);
        state.graphics[1] = Root::Constants(vec![128]);
        assert_eq!(&*state.table_extents([&vs, &indexed], false, &[]), &[(0, 6)]);
        let list = host.new_list().unwrap();
        let v = state.tables_with_extents(&list, &vs, false, &extents, &[]);
        let p = state.tables_with_extents(&list, &ps, false, &extents, &[]);
        assert_eq!(&*v, &*p);
        assert_ne!(v[0].1, u32::MAX);
        assert_eq!(state.dynamic.len(), 1);
        assert_eq!(state.dynamic[0].2, 128);

        const SOURCE: &str = r#"
#define RS "DescriptorTable(CBV(b0, numDescriptors=128)), UAV(u0)"
cbuffer A : register(b5) { uint a; };
cbuffer B : register(b127) { uint b; };
RWByteAddressBuffer output : register(u0);
[RootSignature(RS)] [numthreads(1,1,1)]
void main() { output.Store(0, a); output.Store(4, b); }
"#;
        let code = crate::host::compile(SOURCE, s!("main"), s!("cs_5_1")).unwrap();
        // SAFETY: compiled code and resources live until GPU completion.
        let (root, pso): (ID3D12RootSignature, ID3D12PipelineState) = unsafe {
            let root = host.device.CreateRootSignature(0, &code).unwrap();
            let pso = host.device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            }).unwrap();
            (root, pso)
        };
        let output = host.uav_buffer(256).unwrap();
        let readback = host.read_back_buffer(256).unwrap();
        // SAFETY: open list, valid root arguments and resources.
        unsafe {
            list.list.SetDescriptorHeaps(&[Some(h.heap.clone())]);
            list.list.SetComputeRootSignature(&root);
            list.list.SetPipelineState(&pso);
            list.list.SetComputeRootDescriptorTable(0, h.gpu_handle(v[0].1 / 32));
            list.list.SetComputeRootUnorderedAccessView(1, output.GetGPUVirtualAddress());
            list.list.ResourceBarrier(&[crate::host::transition(&output, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
            list.list.Dispatch(1, 1, 1);
            list.list.ResourceBarrier(&[crate::host::transition(&output, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            list.list.CopyBufferRegion(&readback, 0, &output, 0, 8);
            list.list.Close().unwrap();
        }
        a.0[0] = 0x12345678;
        b.0[0] = 0xabcdef01;
        host.execute_sync_internal(&list);
        let mut mapped = std::ptr::null_mut();
        // SAFETY: completed readback, reading its first two dwords.
        unsafe {
            readback.Map(0, Some(&D3D12_RANGE { Begin: 0, End: 8 }), Some(&mut mapped)).unwrap();
            assert_eq!(std::slice::from_raw_parts(mapped.cast::<u32>(), 2), &[a.0[0], b.0[0]]);
            readback.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
            assert!(host.device.GetDeviceRemovedReason().is_ok());
        }
        state.tables_done();
    }
}

#[cfg(test)]
mod parked_table_tests {
    use super::SharedTables;

    /// The frame's shared runs go back with the last list that used them,
    /// and a parked one only with the next frame or when its heap runs out
    /// of room: never while a list that used it has yet to run.
    #[test]
    fn shared_tables_go_back_with_the_last_list() {
        let mut shared = SharedTables::default();
        let (a, b) = ((1, (0x1000, 4, 9)), (1, (0x2000, 4, 9)));
        assert_eq!(shared.found(5, a, 7), None);
        shared.added(5, a, 7, 100, 4);
        // Same records at another table, another title heap or another host
        // heap: not the same table.
        assert_eq!(shared.found(5, b, 7), None);
        assert_eq!(shared.found(5, (2, a.1), 7), None);
        assert_eq!(shared.found(5, a, 8), None);
        assert_eq!(shared.found(5, a, 7), Some(100));
        assert_eq!(shared.found(5, a, 7), Some(100));
        assert_eq!(shared.dropped(1, 7, 100, false), None);
        assert_eq!(shared.dropped(1, 7, 100, false), None);
        // The next frame makes its own; the last list still using the old
        // run gives it back.
        assert_eq!(shared.found(6, a, 7), None);
        assert_eq!(shared.dropped(1, 7, 100, false), Some(4));
        assert_eq!(shared.dropped(1, 7, 100, false), None);
        // Two lists that made the same table at once: each run goes back
        // with its own list, and the one found later is the last made.
        shared.added(6, a, 7, 200, 4);
        shared.added(6, a, 7, 300, 4);
        assert_eq!(shared.found(6, a, 7), Some(300));
        assert_eq!(shared.dropped(1, 7, 200, false), Some(4));
        assert_eq!(shared.found(6, a, 7), Some(300));
        assert_eq!(shared.dropped(1, 7, 300, false), None);
        assert_eq!(shared.dropped(1, 7, 300, false), None);
        assert_eq!(shared.dropped(1, 7, 300, false), Some(4));
        assert_eq!(shared.found(6, a, 7), None);
        assert!(shared.gone.is_empty());
    }

    /// A parked run is not given back when its last list runs: the frame's
    /// later lists find it. The next frame's first table gives it back, and
    /// no list finds it after.
    #[test]
    fn a_parked_run_waits_for_the_frame_and_goes_with_the_next() {
        let mut shared = SharedTables::default();
        let a = (1, (0x1000, 4, 9));
        shared.added(5, a, 7, 100, 4);
        assert_eq!(shared.dropped(1, 7, 100, true), None);
        assert_eq!(shared.parked, 1);
        // A later list of the same frame uses it as it is.
        assert_eq!(shared.found(5, a, 7), Some(100));
        assert_eq!(shared.parked, 0);
        assert_eq!(shared.dropped(1, 7, 100, true), None);
        assert_eq!(shared.parked, 1);
        // The next frame's first table: the run goes back, for good.
        assert_eq!(shared.found(6, a, 7), None);
        assert_eq!(shared.parked, 0);
        assert_eq!(shared.gone, vec![(1, 7, 100, 4)]);
        shared.gone.clear();
        assert_eq!(shared.found(6, a, 7), None);
        assert!(shared.held.is_empty());
    }

    /// A heap that runs out of room takes its parked runs back, and only its
    /// own: another heap's stay, to be found by that heap's lists.
    #[test]
    fn unparking_frees_one_heap_and_keeps_another() {
        let mut shared = SharedTables::default();
        let (a, b) = ((1, (0x1000, 4, 9)), (2, (0x2000, 4, 9)));
        shared.added(5, a, 7, 100, 4);
        shared.added(5, b, 8, 200, 6);
        assert_eq!(shared.dropped(1, 7, 100, true), None);
        assert_eq!(shared.dropped(2, 8, 200, true), None);
        assert_eq!(shared.parked, 2);
        assert!(shared.unparked(Some((1, 7))));
        assert_eq!(shared.gone, vec![(1, 7, 100, 4)]);
        assert_eq!(shared.parked, 1);
        // (The run of the other heap is still the one its lists find.)
        assert_eq!(shared.found(5, b, 8), Some(200));
        assert_eq!(shared.found(5, a, 7), None);
    }
}
