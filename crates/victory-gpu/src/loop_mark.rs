//! The loop marker (`VICTORY_LOOP_MARK`, diagnostics): what each translated
//! loop of each program counted — the iterations its lanes ran and how many of
//! them left it at the iteration limit — read from the root UAV the
//! translation adds (`victory_shader::emit::SLOT_LOOPS`, bound by
//! `draw.rs` at `u<SLOT_LOOPS>`).
//!
//! Every marked program gets a buffer of its own, two dwords per loop of its
//! translation (`HostShader::loop_sites`, in the order the translator numbered
//! them, each with the console bytecode offset of the loop's header). The
//! shader's loops therefore never share a counter with another program's, and
//! the site id the log prints is exact: the buffer belongs to this shader and
//! this site index belongs to this loop. A lane adds what it ran on the edges
//! *out* of a loop (and what it ran when it hits the limit), so the loop's
//! condition, its data and its order are untouched.
//!
//! Once a second the host copies every buffer into a readback, waits for it
//! (as `log_defrag_counters` does), and prints the top ten loops by
//! iterations and by limit exits; `log_loop_marker` prints the summary at the
//! end of a run. Nothing here exists without the switch, and the switch is a
//! diagnostics build's (a release translation does not even carry the UAV).
//!
//! shortcut: a recorded frame's replayer (`crate::replay`) writes its commands
//! itself, so a root view bound by this layer is recorded as an address in no
//! buffer the recorder knows and replayed as null: the marker counts in the
//! live game, not in a replay of it (the same as the defrag counters).

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use victory_shader::emit::LoopSite;
use windows::Win32::Graphics::Direct3D12::*;

use crate::pipeline::Shader;

/// One marked program's counters.
pub(crate) struct Marker {
    /// The program's name in its container, as the log lines print it.
    pub(crate) name: String,
    /// The shader's hash (`Shader::hash`): what the log calls the program.
    pub(crate) hash: String,
    /// The loops of its translation, in the order of the dword pairs.
    pub(crate) sites: Vec<LoopSite>,
    /// Two dwords per site: iterations, then limit exits.
    pub(crate) gpu: ID3D12Resource,
    /// Where the counters are copied to be read.
    pub(crate) readback: ID3D12Resource,
    /// The zeros the buffer is armed with before its first dispatch.
    pub(crate) upload: ID3D12Resource,
    pub(crate) va: u64,
    pub(crate) dwords: u32,
    /// The counts of the last read, per site.
    pub(crate) counts: Vec<[u32; 2]>,
}

/// Every marked program of the run.
#[derive(Default)]
pub(crate) struct Registry {
    pub(crate) markers: Vec<Marker>,
    pub(crate) by_hash: HashMap<String, usize>,
}

static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();

pub(crate) fn registry() -> &'static Mutex<Registry> {
    REGISTRY.get_or_init(|| Mutex::new(Registry::default()))
}

/// Whether the marker is on at all (`VICTORY_LOOP_MARK`, a diagnostics
/// build's).
pub(crate) fn on() -> bool {
    victory_shader::emit::loop_mark()
}

/// A buffer of `dwords`, in `heap` and `state`, as a UAV when the heap is the
/// card's.
fn buffer(
    device: &ID3D12Device,
    dwords: u32,
    heap: D3D12_HEAP_TYPE,
    flags: D3D12_RESOURCE_FLAGS,
    state: D3D12_RESOURCE_STATES,
) -> Option<ID3D12Resource> {
    let bytes = u64::from(dwords) * 4;
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: a buffer of `bytes`, kept by the caller.
    unsafe {
        device
            .CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES {
                    Type: heap,
                    ..Default::default()
                },
                D3D12_HEAP_FLAG_NONE,
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: bytes,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    Flags: flags,
                    ..Default::default()
                },
                state,
                None,
                &mut made,
            )
            .ok()?;
    }
    made
}

/// A marked program's buffer: zeroed, read back, and two dwords per loop.
/// The zeros are copied and the buffer made a UAV on a list of its own, at
/// once, so no title list arms it and a read a second later never meets it in
/// the state it was made in.
fn make(host: &crate::host::Host, hash: &str, name: &str, sites: &[LoopSite]) -> Option<Marker> {
    let device = &host.device;
    // Two dwords a site, and never zero: a site's dword pair is what the
    // shader adds to, and a buffer of no bytes cannot be a UAV.
    let dwords = (2 * sites.len() as u32).max(8);
    let gpu = buffer(
        device,
        dwords,
        D3D12_HEAP_TYPE_DEFAULT,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_COPY_DEST,
    )?;
    let upload = buffer(
        device,
        dwords,
        D3D12_HEAP_TYPE_UPLOAD,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_GENERIC_READ,
    )?;
    let readback = buffer(
        device,
        dwords,
        D3D12_HEAP_TYPE_READBACK,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    )?;
    // SAFETY: the mapping covers the bytes just made.
    unsafe {
        let mut data = std::ptr::null_mut();
        upload.Map(0, None, Some(&mut data)).ok()?;
        std::ptr::write_bytes(data, 0, dwords as usize * 4);
        upload.Unmap(0, None);
    }
    host.run_now(|list| {
        // SAFETY: the buffers live in the marker, which outlives the list's
        // execution (they are kept in the registry below).
        unsafe {
            list.CopyBufferRegion(&gpu, 0, &upload, 0, u64::from(dwords) * 4);
            list.ResourceBarrier(&[crate::host::transition(
                &gpu,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )]);
        }
    })
    .ok()?;
    let va = unsafe { gpu.GetGPUVirtualAddress() };
    Some(Marker {
        name: name.to_owned(),
        hash: hash.to_owned(),
        sites: sites.to_vec(),
        gpu,
        readback,
        upload,
        va,
        dwords,
        counts: vec![[0, 0]; sites.len()],
    })
}

/// The marker buffer of `shader`, made and zeroed on its first dispatch;
/// `None` when the program has no marked loop or the marker is off.
pub(crate) fn bind(shader: &Shader) -> Option<u64> {
    if !on() {
        return None;
    }
    let host = crate::host::host()?;
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    let index = match reg.by_hash.get(&shader.hash) {
        Some(&i) => i,
        None => {
            let sites = shader.loop_sites()?;
            if sites.is_empty() {
                return None;
            }
            let name = shader
                .names()
                .first()
                .cloned()
                .unwrap_or_else(|| shader.hash.clone());
            let marker = make(host, &shader.hash, &name, &sites)?;
            reg.markers.push(marker);
            let i = reg.markers.len() - 1;
            reg.by_hash.insert(shader.hash.clone(), i);
            i
        }
    };
    Some(reg.markers[index].va)
}

/// Says the marker's line once a second, from the dispatches themselves.
pub(crate) fn tick() {
    if !on() {
        return;
    }
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    static SECOND: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let now = START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_secs();
    let last = SECOND.load(std::sync::atomic::Ordering::Relaxed);
    if now > last
        && SECOND
            .compare_exchange(
                last,
                now,
                std::sync::atomic::Ordering::Relaxed,
                std::sync::atomic::Ordering::Relaxed,
            )
            .is_ok()
    {
        read_and_say();
    }
}

/// Reads every marker's counters and prints the tops of the run so far.
fn read_and_say() {
    let Some(host) = crate::host::host() else {
        return;
    };
    if registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .markers
        .is_empty()
    {
        return;
    }
    if let Err(e) = host.read_loop_markers() {
        tracing::warn!(error = %e, "loop marker: the counters did not read");
        return;
    }
    say("loop marker");
}

/// A site of one program with its counts, for the report.
struct Row {
    name: String,
    hash: String,
    site: u32,
    offset: u32,
    iterations: u32,
    limited: u32,
}

fn rows(reg: &Registry) -> Vec<Row> {
    let mut rows = Vec::new();
    for m in &reg.markers {
        for (n, s) in m.sites.iter().enumerate() {
            let counts = m.counts.get(n).copied().unwrap_or([0, 0]);
            rows.push(Row {
                name: m.name.clone(),
                hash: m.hash.clone(),
                site: s.site,
                offset: s.offset,
                iterations: counts[0],
                limited: counts[1],
            });
        }
    }
    rows
}

/// One line of the top ten, by every count.
fn line(what: &str, rows: &[Row]) -> Option<String> {
    if rows.iter().all(|r| r.iterations == 0) {
        return None;
    }
    let mut parts = Vec::new();
    for r in rows.iter().take(10) {
        parts.push(format!(
            "{} loop {} (header 0x{:x}): {} iterations, {} at the limit",
            r.name, r.site, r.offset, r.iterations, r.limited
        ));
    }
    Some(format!("{what}: {}", parts.join("; ")))
}

/// Prints the top ten loops by iterations and by limit exits, from the last
/// read.
fn say(what: &str) {
    let reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    let rows = rows(&reg);
    if rows.is_empty() {
        return;
    }
    let mut by_iterations = rows;
    by_iterations.sort_by(|a, b| b.iterations.cmp(&a.iterations));
    let mut by_limit: Vec<Row> = by_iterations
        .iter()
        .filter(|r| r.limited > 0)
        .map(|r| Row {
            name: r.name.clone(),
            hash: r.hash.clone(),
            site: r.site,
            offset: r.offset,
            iterations: r.iterations,
            limited: r.limited,
        })
        .collect();
    by_limit.sort_by(|a, b| b.limited.cmp(&a.limited));
    let loops = by_iterations.len();
    let limited = by_limit.iter().map(|r| u64::from(r.limited)).sum::<u64>();
    let iterations = by_iterations
        .iter()
        .map(|r| u64::from(r.iterations))
        .sum::<u64>();
    tracing::info!(
        loops,
        iterations,
        limit_exits = limited,
        "loop marker: {what}"
    );
    if let Some(text) = line("top by iterations", &by_iterations) {
        tracing::info!("{text}");
    }
    if let Some(text) = line("top by limit exits", &by_limit) {
        tracing::info!("{text}");
    }
}

/// The run's summary (`victory-gpu`'s `log_loop_marker`, at the end of a
/// run): the top ten loops by iterations and by limit exits, over every
/// program the run marked.
pub fn log_loop_marker() {
    if !on() {
        return;
    }
    let Some(host) = crate::host::host() else {
        return;
    };
    if registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .markers
        .is_empty()
    {
        tracing::info!("loop marker: no marked program ran");
        return;
    }
    if host.read_loop_markers().is_ok() {
        say("the run");
    }
}

/// The programs whose loops were marked, and how many loops each: what the
/// summary names even when nothing ran.
pub fn marked_programs() -> Vec<(String, String, usize)> {
    registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .markers
        .iter()
        .map(|m| (m.name.clone(), m.hash.clone(), m.sites.len()))
        .collect()
}
