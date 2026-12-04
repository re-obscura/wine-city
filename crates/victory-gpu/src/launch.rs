//! Mesh draws launched by the card: an amplification shader of ours
//! (`launch.hlsl`, embedded as `launch.dxil` in `launch_code.rs`) in front of
//! a translated mesh pipeline (`VICTORY_MESH_LAUNCH=1`; **off by default
//! here** — with it off nothing of this runs, no root parameter, no
//! subobject, no extra call: the translation is byte for byte the one
//! without the stage).
//!
//! The title draws its meshes one indirect record a call, each from the next
//! slot of an argument buffer its own compute passes wrote. Each was bounded
//! by a compute dispatch of ours between two waits for every earlier shader
//! write (`crate::indirect::bound`), so the card went from drawing to compute
//! and back, emptying itself twice, for every record.
//!
//! Here the record is read by the draw itself: the pipeline's amplification
//! stage loads its three words where the title's passes wrote them, bounds
//! them as the clamp does (65,535 groups, one-dimensional, and a slot over
//! that runs no groups at all, as `indirect.rs` leaves unfilled slots), charges
//! the list's budget as the clamp does (a record that does not fit runs
//! empty), and launches the mesh groups. The title's own barrier orders its
//! passes before the draw; nothing of ours runs between draws. A mesh
//! dispatch the CPU knows (`DispatchMesh`) gives its count as a root constant
//! and is launched the same way, unbounded by the budget as before.
//!
//! With `VICTORY_MESH_BATCH=1` (off by default) a run of draws of one
//! pipeline and one draw state is one `DispatchMesh(K, 1, 1)`
//! (`launch_batch.hlsl`, `launch_batch_code.rs`), a group for each draw. Each
//! draw's mesh-shader user data and its root views are then per draw:
//! group `g` copies the run's block `g` into the payload, which the
//! translated mesh shader reads instead of its root `b0`
//! (`victory_shader::emit::shader::PAYLOAD_DWORDS`), and the root views are
//! one view of the whole host copy with the record's byte offset added
//! (`USER_VIEW_BIAS`). The push of a draw whose state differs starts a run
//! of its own; [`Batch`] says what makes one.
//!
//! The draws' amplification groups may run in another order than the list's
//! (the card overlaps draws; nothing orders them now), so when the list's
//! budget runs out, which of its records run empty is the card's order and no
//! longer the list's: the bound on the list's total work, the guard against a
//! list that runs for seconds, is the same.
//!
//! An indirect call with a count buffer or more than one record keeps the
//! clamp and runs on the same pipeline made without the amplification stage
//! (`HostPipeline`'s `Launch::plain`, made the first time one needs it): the translated
//! mesh shader declares the payload either way
//! (`victory_shader::emit::shader::mesh_payload_bytes`), which the driver
//! takes with or without an amplification shader. (A batch's mesh shader
//! reads its user data from the payload, so a call that would need the
//! pipeline without the stage is refused with the flag on: the stage is the
//! only writer of that payload.)

use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::*;

use crate::host::HostList;

#[path = "launch_code.rs"]
mod launch_code;
#[path = "launch_batch_code.rs"]
mod launch_batch_code;

/// The amplification shader's code (see `launch.hlsl`).
const CODE: &[u8] = launch_code::CODE;
/// The batch's amplification shader (see `launch_batch.hlsl`).
const BATCH_CODE: &[u8] = launch_batch_code::CODE;

/// The root constant that has the card read the record.
pub(crate) const DIRECT_NONE: u32 = u32::MAX;

/// The most draws one `DispatchMesh` of a batch launches: one chunk's blocks
/// a run may span ([`BLOCKS_CHUNK`]), which is also a chunk's size.
pub(crate) const BATCH_MOST: u32 = BLOCKS_CHUNK;

/// Blocks a recording may take: the slots of the chunks its
/// [`crate::host::HostList`] makes, one chunk at a time. Past them the batch
/// refuses a draw (and says so) rather than reuse a slot a recorded dispatch
/// still reads.
pub(crate) const BLOCKS_MOST: u32 = 8192;

/// Blocks in one chunk.
pub(crate) const BLOCKS_CHUNK: u32 = 1024;

/// Bytes from one draw's block to the next: the mesh shader's user data (as
/// many dwords as a root signature holds), the record's offset, the group
/// count of a draw the CPU knows, and room.
pub(crate) const BLOCK_BYTES: u32 = 288;

/// Where a block keeps the record's byte offset in the record buffer, and the
/// group count of a draw the CPU knows (`launch_batch.hlsl`).
pub(crate) const BLOCK_RECORD: u32 = 64;
pub(crate) const BLOCK_COUNT: u32 = 65;

/// A slot's place in its chunk: the stage binds one chunk's blocks and
/// addresses them from its start, and the host writes them from the same
/// start ([`crate::host::HostList::block_at`]), so a slot of the recording is
/// not an offset in a buffer.
pub(crate) fn chunk_slot(slot: u32) -> u32 {
    slot % BLOCKS_CHUNK
}

/// Where the amplification shader binds: `b0`, `t0`, `u0` in this space
/// (`victory_shader::emit::shader::LAUNCH_SPACE`, 9; named here since that
/// module is private to `victory_shader`).
const SPACE: u32 = 9;

/// Whether mesh pipelines get the amplification stage and indirect mesh
/// records are launched by it (`VICTORY_MESH_LAUNCH=1`; off by default). The
/// translated mesh shaders declare the payload the stage needs under the same
/// switch (`victory_shader::emit::shader::mesh_payload_bytes`).
pub(crate) fn on() -> bool {
    mode() != 0
}

/// `VICTORY_MESH_LAUNCH`: unset or `0` off (the default here), `1` on, `alt`
/// in turn (`now`).
fn mode() -> u8 {
    static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        let (mode, said) = match std::env::var("VICTORY_MESH_LAUNCH").as_deref() {
            Ok("1") => (1, "1"),
            Ok("alt") => (2, "alt"),
            _ => (0, ""),
        };
        if mode != 0 {
            tracing::info!(
                "mesh draws launched by the amplification stage (VICTORY_MESH_LAUNCH={said}): the record is read \
                 and bounded by the draw itself, with no pass of ours and no wait between them; each record is \
                 clamped by a compute pass first without the switch"
            );
        }
        mode
    })
}

/// Whether a mesh draw is launched by the stage now: with `=1` always; with
/// `alt` twenty seconds with, twenty without, in turn, each change said in
/// the log, so that one run measures the card both ways at equal draws (in
/// the phases without, the same pipelines run without their stage
/// (`HostPipeline`'s `Launch::plain`) behind the clamp, as with the switch off; the
/// translated mesh shaders declare the payload in both).
pub(crate) fn now() -> bool {
    match mode() {
        0 => false,
        1 => true,
        _ => {
            static EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
            let on = (EPOCH.get_or_init(std::time::Instant::now).elapsed().as_secs() / 20) % 2 == 1;
            static LAST: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(2);
            if LAST.swap(u8::from(on), Ordering::Relaxed) != u8::from(on) {
                tracing::info!(
                    "mesh draws from now (VICTORY_MESH_LAUNCH=alt): {}",
                    if on { "ON, launched by the amplification stage" } else { "off, the clamp before each record" }
                );
            }
            on
        }
    }
}

/// Whether draws of one pipeline and one draw state are launched in batches
/// (`VICTORY_MESH_BATCH=1`; off by default). With it on, a run of them is one
/// `DispatchMesh(K, 1, 1)` ([`Batch`]) whose groups read their own blocks;
/// with it off, every draw is a dispatch of its own, as before.
pub(crate) fn batch() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = mode() == 1 && std::env::var_os("VICTORY_MESH_BATCH").is_some_and(|v| v == "1");
        if on {
            tracing::info!(
                "mesh draws of one pipeline and one draw state are launched in batches (VICTORY_MESH_BATCH=1): \
                 a run of them is one DispatchMesh, each group reading its draw's block (user data in the \
                 payload, root views as a bias); VICTORY_MESH_BATCH_CHECK=1 keeps every draw a launch of its own"
            );
        }
        on
    })
}

/// Whether a pipeline is made as a run of one while the batch's stage is on
/// (`VICTORY_MESH_BATCH_CHECK=1`): the same stage, the same blocks, one draw
/// a dispatch. For a run of the game that tells whether a difference from a
/// run without the flag is the batching itself or what the translation reads.
pub(crate) fn check() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_MESH_BATCH_CHECK").is_some_and(|v| v == "1"))
}

/// The amplification stage's code.
pub(crate) fn code() -> D3D12_SHADER_BYTECODE {
    let code = bytes();
    D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() }
}

/// The bytes of [`code`], for the pipeline library's names.
pub(crate) fn bytes() -> &'static [u8] {
    if batch() { BATCH_CODE } else { CODE }
}

/// The root parameters the stage reads: the constants (the direct group
/// count, the records and the step; with a batch the draws and the block
/// bytes), the record (a root SRV), the list's budget (a root UAV), and with
/// a batch the blocks (a second root SRV).
pub(crate) fn params() -> Vec<D3D12_ROOT_PARAMETER1> {
    let descriptor = |register: u32, kind| D3D12_ROOT_PARAMETER1 {
        ParameterType: kind,
        Anonymous: D3D12_ROOT_PARAMETER1_0 {
            Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                ShaderRegister: register,
                RegisterSpace: SPACE,
                Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_AMPLIFICATION,
    };
    let mut params = vec![
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: SPACE, Num32BitValues: 3 },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_AMPLIFICATION,
        },
        descriptor(0, D3D12_ROOT_PARAMETER_TYPE_SRV),
    ];
    if batch() {
        params.push(descriptor(1, D3D12_ROOT_PARAMETER_TYPE_SRV));
    }
    params.push(descriptor(0, D3D12_ROOT_PARAMETER_TYPE_UAV));
    params
}

/// A run of draws of one pipeline and one draw state, launched by one
/// `DispatchMesh` when the list is given its next command ([`flush`]).
///
/// The run's blocks lie in the list's block buffer ([`HostList::blocks`]),
/// draw `i` at `i * BLOCK_BYTES`; each has the mesh shader's user data and
/// what launches the draw. `epoch` is the list's ([`crate::draw::State::mesh_epoch`]):
/// a change of the draw state flushes the run and moves the epoch on.
pub(crate) struct Batch {
    /// The host pipeline the run is drawn with.
    pub(crate) pso: usize,
    /// The draw state the run was bound with.
    pub(crate) epoch: u64,
    /// The record buffer the run's draws read (a batch's first root SRV).
    pub(crate) records: u64,
    /// The address of the first draw's record, and the bytes to the next (the
    /// unpacked stage's own record for one draw; a batch keeps each in its
    /// block).
    pub(crate) base: u64,
    pub(crate) step: u32,
    /// Draws in the run.
    pub(crate) count: u32,
    /// The stage's root parameters: the constants, the record, the blocks
    /// (with a batch), the budget.
    pub(crate) roots: [u32; 4],
    /// The list's budget and blocks on the card.
    pub(crate) budget: u64,
    pub(crate) blocks: u64,
    /// The run's first block slot: draw `i` of it is block
    /// `base_slot + i` ([`BLOCKS_CHUNK`]).
    pub(crate) base_slot: u32,
}

impl Batch {
    /// Whether draw `draw`, of the pipeline `pso` and the list's `epoch`, is
    /// one more of this run: its block slot is the one right after the run's,
    /// in the same chunk, its records are in the run's buffer, and nothing of
    /// the draw state moved on.
    pub(crate) fn extends(&self, pso: usize, epoch: u64, records: u64, slot: u32) -> bool {
        self.pso == pso
            && self.epoch == epoch
            && self.records == records
            && self.count < BATCH_MOST
            && slot == self.base_slot + self.count
            && slot / BLOCKS_CHUNK == self.base_slot / BLOCKS_CHUNK
    }

    /// Whether this run is one draw (the dispatch of every launch without
    /// `VICTORY_MESH_BATCH`, and of one whose state changed).
    pub(crate) fn alone(&self) -> bool {
        self.count <= 1
    }
}

/// Why a draw of a batch was not one more of the run the list held
/// (`VICTORY_MESH_BATCH`): another pipeline, another argument buffer, no
/// block slot right after the run's, a pipeline a batch cannot take, a
/// later stage whose state changes with the draw (a table copied afresh, a
/// shader reading title memory by address), user data past the payload, a
/// draw refused for want of a block or a record outside its buffer. One line
/// a second says them, so a run that does not merge says why.
static BATCH_WHY: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
pub(crate) const WHY_PIPELINE: usize = 0;
pub(crate) const WHY_BUFFER: usize = 1;
pub(crate) const WHY_BLOCKS: usize = 2;
pub(crate) const WHY_TAKEN: usize = 3;
pub(crate) const WHY_NO_BLOCK: usize = 4;
pub(crate) const WHY_NO_RECORD: usize = 5;
pub(crate) const WHY_PAYLOAD: usize = 6;
pub(crate) const WHY_TABLE: usize = 7;
pub(crate) const WHY_MEMORY: usize = 8;

/// Notes the reason above for a draw a batch did not take.
pub(crate) fn why(what: usize) {
    BATCH_WHY[what].fetch_add(1, Ordering::Relaxed);
}

/// Why a run of mesh draws was recorded before the next draw (a run of one
/// when it never grew): a binding a later stage reads (its table, constants
/// or view), the mesh stage's own root CBV or root UAV, a root view moving
/// to another host copy, or another cause (no pipeline, the stage off).
/// Counted only while a run was pending, so the line says how the runs that
/// did form ended.
static ENDED: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
pub(crate) const END_STAGE: usize = 0;
pub(crate) const END_CBV: usize = 1;
pub(crate) const END_UAV: usize = 2;
pub(crate) const END_COPY: usize = 3;
pub(crate) const END_OTHER: usize = 4;

/// Notes that a pending run ended for `what`.
pub(crate) fn ended(what: usize) {
    ENDED[what].fetch_add(1, Ordering::Relaxed);
}

/// Mesh draws launched since the last line: records read by the card,
/// counts the CPU gave, launches refused (no list 6, or no budget), and the
/// dispatches that launched them.
static LAUNCHED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
const RECORDS: usize = 0;
const DIRECT: usize = 1;
const REFUSED: usize = 2;
const DISPATCHES: usize = 3;

/// Records the launch of `run` on `list`: the run's root arguments and one
/// `DispatchMesh` of its draws (one group each; a draw's groups are its own).
/// With the batch off the plain stage's one record goes as it did before the
/// batch existed ([`flush_plain`]).
pub(crate) fn flush(list: &HostList, run: &Batch) -> bool {
    if batch() {
        flush_batch(list, run)
    } else {
        flush_plain(list, run)
    }
}

/// The launch of one record, the way it was before a batch existed: the count
/// the CPU knows left out, one record at `run.base`, one group. Copied from
/// the path `d2d1461` ran and kept apart from the batch's so that no change
/// of the batch's can reach it.
fn flush_plain(list: &HostList, run: &Batch) -> bool {
    let failed = || {
        LAUNCHED[REFUSED].fetch_add(1, Ordering::Relaxed);
        each_second();
        false
    };
    let l6 = match windows::core::Interface::cast::<ID3D12GraphicsCommandList6>(&*list.list) {
        Ok(l6) => l6,
        Err(_) => return failed(),
    };
    // SAFETY: an open list with the mesh pipeline and its root signature
    // set; the record and the budget are live buffers the list keeps.
    unsafe {
        let words = [DIRECT_NONE, 1, 0];
        list.list.SetGraphicsRoot32BitConstants(run.roots[0], 3, words.as_ptr().cast(), 0);
        list.list.SetGraphicsRootShaderResourceView(run.roots[1], run.base);
        list.list.SetGraphicsRootUnorderedAccessView(run.roots[2], run.budget);
        if !crate::draw::skip_draws() {
            list.list.flush_held();
            l6.DispatchMesh(1, 1, 1);
        }
    }
    LAUNCHED[RECORDS].fetch_add(u64::from(run.count), Ordering::Relaxed);
    LAUNCHED[DISPATCHES].fetch_add(1, Ordering::Relaxed);
    each_second();
    true
}

/// A run of draws of one pipeline and one draw state: the stage reads draw
/// `g`'s block, its record where the block says, and charges the budget.
fn flush_batch(list: &HostList, run: &Batch) -> bool {
    let failed = || {
        LAUNCHED[REFUSED].fetch_add(1, Ordering::Relaxed);
        each_second();
        false
    };
    let l6 = match windows::core::Interface::cast::<ID3D12GraphicsCommandList6>(&*list.list) {
        Ok(l6) => l6,
        Err(_) => return failed(),
    };
    // SAFETY: an open list with the mesh pipeline and its root signature
    // set; the records, the blocks and the budget are live buffers the list
    // keeps.
    unsafe {
        let words = [run.count, BLOCK_BYTES, chunk_slot(run.base_slot)];
        list.list.SetGraphicsRoot32BitConstants(run.roots[0], 3, words.as_ptr().cast(), 0);
        list.list.SetGraphicsRootShaderResourceView(run.roots[1], run.records);
        list.list.SetGraphicsRootShaderResourceView(run.roots[2], run.blocks);
        list.list.SetGraphicsRootUnorderedAccessView(run.roots[3], run.budget);
        if !crate::draw::skip_draws() {
            list.list.flush_held();
            l6.DispatchMesh(run.count, 1, 1);
        }
    }
    LAUNCHED[RECORDS].fetch_add(u64::from(run.count), Ordering::Relaxed);
    LAUNCHED[DISPATCHES].fetch_add(1, Ordering::Relaxed);
    each_second();
    true
}

/// Records the launch of a mesh dispatch whose group count the CPU knows
/// (`x` groups, the title's own DispatchMesh): the stage ignores the record
/// and the batch words, launches the count, and charges no budget. With the
/// batch off the plain stage's one count goes as it did before the batch
/// existed ([`direct_plain`]).
pub(crate) fn direct(
    list: &HostList,
    roots: [u32; 4],
    x: u32,
    base: u64,
    budget: u64,
    blocks: u64,
    slot: u32,
) -> bool {
    if batch() {
        direct_batch(list, roots, base, budget, blocks, slot)
    } else {
        direct_plain(list, roots, x, base, budget)
    }
}

/// A direct count, the way it was before a batch existed: the count in the
/// stage's constants, one group. Copied from the path `d2d1461` ran.
fn direct_plain(list: &HostList, roots: [u32; 4], x: u32, base: u64, budget: u64) -> bool {
    let failed = || {
        LAUNCHED[REFUSED].fetch_add(1, Ordering::Relaxed);
        each_second();
        false
    };
    let l6 = match windows::core::Interface::cast::<ID3D12GraphicsCommandList6>(&*list.list) {
        Ok(l6) => l6,
        Err(_) => return failed(),
    };
    // SAFETY: an open list with the mesh pipeline and its root signature
    // set; the budget (where the list has one) is a live buffer it keeps.
    unsafe {
        let words = [x, 1, 0];
        list.list.SetGraphicsRoot32BitConstants(roots[0], 3, words.as_ptr().cast(), 0);
        list.list.SetGraphicsRootShaderResourceView(roots[1], base);
        list.list.SetGraphicsRootUnorderedAccessView(roots[2], budget);
        if !crate::draw::skip_draws() {
            l6.DispatchMesh(1, 1, 1);
        }
    }
    LAUNCHED[DIRECT].fetch_add(1, Ordering::Relaxed);
    LAUNCHED[DISPATCHES].fetch_add(1, Ordering::Relaxed);
    each_second();
    true
}

/// A direct count under the batch: one group, whose block says how many
/// groups it launches.
fn direct_batch(
    list: &HostList,
    roots: [u32; 4],
    base: u64,
    budget: u64,
    blocks: u64,
    slot: u32,
) -> bool {
    let failed = || {
        LAUNCHED[REFUSED].fetch_add(1, Ordering::Relaxed);
        each_second();
        false
    };
    let l6 = match windows::core::Interface::cast::<ID3D12GraphicsCommandList6>(&*list.list) {
        Ok(l6) => l6,
        Err(_) => return failed(),
    };
    // SAFETY: an open list with the mesh pipeline and its root signature
    // set; the blocks are a live buffer the list keeps.
    unsafe {
        let words = [1, BLOCK_BYTES, chunk_slot(slot)];
        list.list.SetGraphicsRoot32BitConstants(roots[0], 3, words.as_ptr().cast(), 0);
        list.list.SetGraphicsRootShaderResourceView(roots[1], base);
        list.list.SetGraphicsRootShaderResourceView(roots[2], blocks);
        list.list.SetGraphicsRootUnorderedAccessView(roots[3], budget);
        if !crate::draw::skip_draws() {
            l6.DispatchMesh(1, 1, 1);
        }
    }
    LAUNCHED[DIRECT].fetch_add(1, Ordering::Relaxed);
    LAUNCHED[DISPATCHES].fetch_add(1, Ordering::Relaxed);
    each_second();
    true
}

/// Says [`line`] once a second, from the launches themselves (no other
/// line of the log is touched), per frame begun meanwhile.
fn each_second() {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    static SECOND: AtomicU64 = AtomicU64::new(0);
    static FRAME: AtomicU64 = AtomicU64::new(0);
    let now = START.get_or_init(std::time::Instant::now).elapsed().as_secs();
    let last = SECOND.load(Ordering::Relaxed);
    if now > last && SECOND.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
        let frame = crate::frame::current();
        let frames = frame.saturating_sub(FRAME.swap(frame, Ordering::Relaxed)).max(1);
        line(frames as f64);
    }
}

/// The counts since the last line, per frame.
fn line(frames: f64) {
    let [records, direct, refused, dispatches] =
        [RECORDS, DIRECT, REFUSED, DISPATCHES].map(|i| LAUNCHED[i].swap(0, Ordering::Relaxed));
    let why: [u64; 9] = std::array::from_fn(|i| BATCH_WHY[i].swap(0, Ordering::Relaxed));
    if why.iter().any(|&n| n > 0) {
        tracing::info!(
            "mesh draws a batch did not take per frame (VICTORY_MESH_BATCH=1): {:.0} another pipeline, {:.0} \
             another argument buffer, {:.0} no block right after the run's, {:.0} a pipeline a batch cannot \
             take, {:.0} refused for want of a block, {:.0} for a record outside its buffer, {:.0} mesh \
             user data past the payload, {:.0} a later stage's table copied afresh for each draw, {:.0} a \
             later stage reading title memory by address",
            why[WHY_PIPELINE] as f64 / frames,
            why[WHY_BUFFER] as f64 / frames,
            why[WHY_BLOCKS] as f64 / frames,
            why[WHY_TAKEN] as f64 / frames,
            why[WHY_NO_BLOCK] as f64 / frames,
            why[WHY_NO_RECORD] as f64 / frames,
            why[WHY_PAYLOAD] as f64 / frames,
            why[WHY_TABLE] as f64 / frames,
            why[WHY_MEMORY] as f64 / frames
        );
    }
    if records + direct + refused > 0 {
        tracing::info!(
            "mesh draws launched by the card per frame: {:.0} dispatches for {:.0} records read where the title \
             wrote them and {:.0} counts known on the CPU ({:.1} a dispatch with VICTORY_MESH_BATCH=1), {:.0} \
             refused (no command list 6, or no budget for a record) (no pass of ours between them; without \
             VICTORY_MESH_LAUNCH=1 each record is clamped by one)",
            dispatches as f64 / frames,
            records as f64 / frames,
            direct as f64 / frames,
            if dispatches == 0 { 0.0 } else { (records + direct) as f64 / dispatches as f64 },
            refused as f64 / frames
        );
    }
    let ended: [u64; 5] = std::array::from_fn(|i| ENDED[i].swap(0, Ordering::Relaxed));
    if ended.iter().any(|&n| n > 0) {
        tracing::info!(
            "runs of mesh draws recorded per frame (VICTORY_MESH_BATCH=1): {:.0} a binding a later stage reads, \
             {:.0} the mesh stage's root CBV, {:.0} its root UAV, {:.0} a root view in another copy, {:.0} another \
             cause",
            ended[END_STAGE] as f64 / frames,
            ended[END_CBV] as f64 / frames,
            ended[END_UAV] as f64 / frames,
            ended[END_COPY] as f64 / frames,
            ended[END_OTHER] as f64 / frames
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{Batch, BATCH_MOST, BLOCKS_CHUNK};
    use windows::Win32::Graphics::Direct3D12::D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS;

    fn run() -> Batch {
        Batch {
            pso: 7,
            epoch: 3,
            records: 0x1000,
            base: 0x1000,
            step: 0,
            count: 1,
            roots: [10, 11, 12, 13],
            budget: 0x2000,
            blocks: 0x3000,
            base_slot: 0,
        }
    }

    /// Without the batch the stage is the one the merge's baseline ran: the
    /// three parameters (the count, the record, the budget), the bytes of
    /// `launch.hlsl`, and no blocks. The batch's layout must never reach it.
    #[test]
    fn without_the_batch_the_stage_is_the_one_before_it() {
        if super::batch() {
            eprintln!("VICTORY_MESH_BATCH=1: the batch's stage; skipped");
            return;
        }
        assert_eq!(super::params().len(), 3, "the count, the record, the budget");
        assert_eq!(super::bytes(), super::launch_code::CODE, "the stage's own bytes");
    }

    /// One draw is one dispatch (every launch without `VICTORY_MESH_BATCH`,
    /// and one whose draw state moved on).
    #[test]
    fn one_draw_is_one_dispatch() {
        let b = run();
        assert!(b.alone());
        assert!(b.extends(7, 3, 0x1000, 1), "a second draw of the same state and buffer joins");
    }

    /// A change of pipeline, of draw state or of record buffer ends the run.
    #[test]
    fn a_change_of_pipeline_state_or_buffer_ends_a_run() {
        let b = run();
        assert!(!b.extends(8, 3, 0x1000, 1), "another pipeline");
        assert!(!b.extends(7, 4, 0x1000, 1), "the draw state moved on");
        assert!(!b.extends(7, 3, 0x1100, 1), "another argument buffer");
    }

    /// The block slot of a run's next draw is the one right after its last:
    /// a slot a recorded dispatch of the same list reads is never written
    /// again before that list runs (the hang of the first batch: every run
    /// took slot 0, so every dispatch read the last draw's block).
    #[test]
    fn a_run_takes_the_slot_right_after_its_last() {
        let mut b = run();
        assert!(!b.extends(7, 3, 0x1000, 2), "a slot past the next one");
        assert!(b.extends(7, 3, 0x1000, 1));
        b.count = 5;
        assert!(!b.extends(7, 3, 0x1000, 4), "a slot the run holds already");
        assert!(b.extends(7, 3, 0x1000, 5));
    }

    /// A run is as long as its chunk: a dispatch reads one chunk's blocks, so
    /// the draw that would cross into the next one starts a run of its own.
    #[test]
    fn a_run_stops_at_its_chunk() {
        let mut b = run();
        b.base_slot = BLOCKS_CHUNK - 1;
        b.count = 1;
        assert!(!b.extends(7, 3, 0x1000, BLOCKS_CHUNK), "a block of the next chunk");
        b.base_slot = 0;
        b.count = BATCH_MOST;
        assert!(!b.extends(7, 3, 0x1000, BATCH_MOST), "a run longer than a chunk");
    }

    /// A dispatch binds one chunk's blocks: the draw's offset in that buffer
    /// is its place in the chunk, not its slot in the recording. (With the
    /// slot itself, the second chunk's first draw wrote and read past the
    /// buffer: a slot of 1024 is 288 bytes beyond it.)
    #[test]
    fn a_block_offset_is_the_slot_s_in_its_chunk() {
        assert_eq!(super::chunk_slot(0), 0);
        assert_eq!(super::chunk_slot(BLOCKS_CHUNK - 1), BLOCKS_CHUNK - 1);
        assert_eq!(super::chunk_slot(BLOCKS_CHUNK), 0);
        assert_eq!(super::chunk_slot(BLOCKS_CHUNK + 3), 3);
        let last = super::BLOCKS_MOST - 1;
        assert_eq!(super::chunk_slot(last), last % BLOCKS_CHUNK);
    }

    /// The translation reserves what the stage's parameters take
    /// (`victory_shader::emit::LAUNCH_STAGE_DWORDS`): a mesh pipeline that
    /// fits the root signature without the stage keeps it, instead of losing
    /// it (single path) or every draw of it (a batch).
    #[test]
    fn the_stage_takes_the_dwords_the_translation_reserves() {
        use victory_shader::emit::{LAUNCH_STAGE_BATCH_DWORDS, LAUNCH_STAGE_DWORDS};
        let dwords: u32 = super::params()
            .iter()
            .map(|p| {
                if p.ParameterType == D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS {
                    // SAFETY: the union is read through the member its tag names.
                    unsafe { p.Anonymous.Constants.Num32BitValues }
                } else {
                    2
                }
            })
            .sum();
        let reserved = if super::batch() { LAUNCH_STAGE_BATCH_DWORDS } else { LAUNCH_STAGE_DWORDS };
        assert_eq!(dwords, reserved);
    }
}
