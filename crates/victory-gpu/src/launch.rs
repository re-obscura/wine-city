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
//! takes with or without an amplification shader.

use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::*;

use crate::host::HostList;

#[path = "launch_code.rs"]
mod launch_code;

/// The amplification shader's code (see `launch.hlsl`).
const CODE: &[u8] = launch_code::CODE;

/// The root constant that has the card read the record.
pub(crate) const DIRECT_NONE: u32 = u32::MAX;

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

/// The amplification stage's code.
pub(crate) fn code() -> D3D12_SHADER_BYTECODE {
    D3D12_SHADER_BYTECODE { pShaderBytecode: CODE.as_ptr().cast(), BytecodeLength: CODE.len() }
}

/// The bytes of [`code`], for the pipeline library's names.
pub(crate) fn bytes() -> &'static [u8] {
    CODE
}

/// The three root parameters the stage reads, in order: the direct group
/// count (one constant), the record (a root SRV), the list's budget (a root
/// UAV). Five root words.
pub(crate) fn params() -> [D3D12_ROOT_PARAMETER1; 3] {
    let descriptor = |kind| D3D12_ROOT_PARAMETER1 {
        ParameterType: kind,
        Anonymous: D3D12_ROOT_PARAMETER1_0 {
            Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                ShaderRegister: 0,
                RegisterSpace: SPACE,
                Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_AMPLIFICATION,
    };
    [
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: SPACE, Num32BitValues: 1 },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_AMPLIFICATION,
        },
        descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV),
        descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV),
    ]
}

/// Mesh draws launched since the last line: records read by the card,
/// dispatches whose count the CPU gave, and launches refused (no list 6, or a
/// record with no budget).
static LAUNCHED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Records the launch of one mesh draw, the mesh pipeline with its stage
/// bound and the stage's parameters at `roots`: `record` the record's
/// address on the card (the card reads it), or the group count the CPU
/// knows. False if the list has no budget for a record.
pub(crate) fn record(list: &HostList, roots: [u32; 3], what: Launch) -> bool {
    let failed = || {
        LAUNCHED[2].fetch_add(1, Ordering::Relaxed);
        each_second();
        false
    };
    let l6 = match windows::core::Interface::cast::<ID3D12GraphicsCommandList6>(&*list.list) {
        Ok(l6) => l6,
        Err(_) => return failed(),
    };
    let budget = list.budget();
    let (direct, record, budget) = match what {
        Launch::Record(address) => {
            let Some(budget) = budget else {
                return failed();
            };
            (DIRECT_NONE, address, budget)
        }
        // The stage reads neither the record nor the budget; live
        // addresses all the same where the list has them.
        Launch::Direct(x) => (x, budget.unwrap_or(0), budget.unwrap_or(0)),
    };
    // SAFETY: an open list with the mesh pipeline and its root signature
    // set; the record and the budget are live buffers the list keeps.
    unsafe {
        list.list.SetGraphicsRoot32BitConstant(roots[0], direct, 0);
        list.list.SetGraphicsRootShaderResourceView(roots[1], record);
        list.list.SetGraphicsRootUnorderedAccessView(roots[2], budget);
        // `VICTORY_SKIP_DRAWS=1`: nothing is launched (measuring the CPU's
        // side); the counters and the call's answer stay as they were.
        if !crate::draw::skip_draws() {
            l6.DispatchMesh(1, 1, 1);
        }
    }
    LAUNCHED[usize::from(matches!(what, Launch::Direct(_)))].fetch_add(1, Ordering::Relaxed);
    each_second();
    true
}

/// What one launch reads.
#[derive(Clone, Copy)]
pub(crate) enum Launch {
    /// The record at this address on the card.
    Record(u64),
    /// A group count known on the CPU.
    Direct(u32),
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
    let [records, direct, refused] = [0, 1, 2].map(|i| LAUNCHED[i].swap(0, Ordering::Relaxed));
    if records + direct + refused > 0 {
        tracing::info!(
            "mesh draws launched by the card per frame: {:.0} records read where the title wrote them, {:.0} \
             counts known on the CPU, {:.0} refused (no command list 6, or no budget for a record) (no pass of \
             ours between them; without VICTORY_MESH_LAUNCH=1 each record is clamped by one)",
            records as f64 / frames,
            direct as f64 / frames,
            refused as f64 / frames
        );
    }
}
