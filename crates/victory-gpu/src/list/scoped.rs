//! Narrowing the waits the title asks for (`VICTORY_SCOPED_SYNC=1`,
//! `VICTORY_SCOPED_GROUPS=1`; both off by default, and both ignored unless
//! the driver supports Enhanced Barriers).
//!
//! Every pipeline sync and every enhanced barrier group the title records
//! used to become one global `UAV_BARRIER`: every shader write before it was
//! waited for by every later work, 742 to 981 times a frame. The arguments
//! say what they order, though:
//!
//! - A sync's `flags` name the stages that wrote before it (compute, all
//!   shading, the copy engine, indirect) and its `control` engine selection;
//!   they decode into the `D3D12_GLOBAL_BARRIER` of the same stages and
//!   accesses (`classify_pipeline_sync`), which the GPU can honour without
//!   stalling everything.
//! - A barrier group names its resources: a texture's UAV hazard becomes a
//!   UAV barrier on the host texture that stands for it, a buffer's on the
//!   host copy ([`crate::shadow`]) a draw would read, and a global barrier in
//!   a group that orders a write stays a global UAV barrier.
//!
//! What is not narrowed is kept whole: a shape of `flags`/`control` that does
//! not decode, a group of a kind not known, or a resource of a group with no
//! host copy to name, makes the *whole* call a global `UAV_BARRIER` as
//! before - never a part of it. The order of the title's barriers is kept:
//! all of them go through [`crate::host::rec::Rec`], which records what it
//! holds first.

use super::*;
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

/// `D3D12XBOX_SYNC_FLAGS` (`d3d12_xs.h:15402`).
const SYNC_ICACHE_MASK: u32 = 0x0000_0003; // ICACHE_INVALIDATE | RANGE | MARGIN
const SYNC_MCACHE_WB: u32 = 0x0000_0010;
const SYNC_MCACHE_INV: u32 = 0x0000_0020;
const SYNC_PFP_SYNC_ME: u32 = 0x0000_0040;
const SYNC_KCACHE_INV: u32 = 0x0000_0080;
const SYNC_GL0_INV: u32 = 0x0000_0100;
const SYNC_GL1_INV: u32 = 0x0000_020C; // GL1_INVALIDATE | RANGE | MARGIN
const SYNC_GL2_INV: u32 = 0x0000_4400; // GL2_INVALIDATE | GL2_INVALIDATE_UNSHARED
const SYNC_GL2_WB: u32 = 0x0000_8000;
const SYNC_CPDMA: u32 = 0x0002_0000;
const SYNC_CB_FLUSH: u32 = 0x4A04_0000; // CB_COHERENCY | CB_META_FLUSH | CB_INV | CB_DATA_FLUSH
const SYNC_DB_FLUSH: u32 = 0x3408_0000; // DB_COHERENCY | DB_META_FLUSH | DB_INV | DB_DATA_FLUSH
const SYNC_CS_PARTIAL: u32 = 0x0010_0000;
const SYNC_VS_PARTIAL: u32 = 0x0020_0000;
const SYNC_PS_PARTIAL: u32 = 0x0040_0000;
const SYNC_STREAMOUT: u32 = 0x0080_0000;
const SYNC_BASE_COHERENCY: u32 = 0x0100_0000;
const SYNC_IDLE: u32 = 0x8000_0000;

/// Every flag bit named above: a sync with a bit outside them is not
/// understood, and is recorded whole.
const SYNC_KNOWN: u32 = SYNC_ICACHE_MASK
    | SYNC_MCACHE_WB
    | SYNC_MCACHE_INV
    | SYNC_PFP_SYNC_ME
    | SYNC_KCACHE_INV
    | SYNC_GL0_INV
    | SYNC_GL1_INV
    | SYNC_GL2_INV
    | SYNC_GL2_WB
    | SYNC_CPDMA
    | SYNC_CB_FLUSH
    | SYNC_DB_FLUSH
    | SYNC_CS_PARTIAL
    | SYNC_VS_PARTIAL
    | SYNC_PS_PARTIAL
    | SYNC_STREAMOUT
    | SYNC_BASE_COHERENCY
    | SYNC_IDLE;

/// `D3D12XBOX_SYNC_CONTROL_FLAGS` (`d3d12_xs.h:15535`): the PFP engine
/// selection, and the copy engine's.
const CONTROL_PFP_MASK: u32 = 0xA100_0000; // TOP_SELECT_PFP | IDLE_SELECT_PFP | CPDMA_SELECT_PFP
const CONTROL_CPDMA: u32 = 0x0002_0000;

/// `D3D12_BARRIER_SYNC_*` (`d3d12_xs.h:25702`).
const S_ALL: u32 = 0x1;
const S_INDEX: u32 = 0x4;
const S_DS: u32 = 0x20;
const S_RT: u32 = 0x40;
const S_CS: u32 = 0x80;
const S_COPY: u32 = 0x200;
const S_INDIRECT: u32 = 0x800;
const S_ALL_SHADING: u32 = 0x1000;

/// `D3D12_BARRIER_ACCESS_*` (`d3d12_xs.h:25731`).
const A_COMMON: u32 = 0x0;
const A_CBV: u32 = 0x2;
const A_INDEX: u32 = 0x4;
const A_RT: u32 = 0x8;
const A_UAV: u32 = 0x10;
const A_DS_WRITE: u32 = 0x20;
const A_DS_READ: u32 = 0x40;
const A_SRV: u32 = 0x80;
const A_SO: u32 = 0x100;
const A_INDIRECT: u32 = 0x200;
const A_COPY_DEST: u32 = 0x400;
const A_COPY_SRC: u32 = 0x800;

/// Whether the device supports Enhanced Barriers, read once
/// (`D3D12_FEATURE_D3D12_OPTIONS12`, as [`crate::host::place`] does for the
/// waits it records at submission). Without them a scoped flag is ignored
/// and every wait goes as it did.
pub(super) fn enhanced_barriers() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let Some(host) = crate::host::host() else {
            return false;
        };
        let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
        // SAFETY: a feature structure of its size.
        let known = unsafe {
            host.device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS12,
                (&raw mut o).cast(),
                size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS12>() as u32,
            )
        };
        known.is_ok() && o.EnhancedBarriersSupported.as_bool()
    })
}

fn asked(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| v == "1")
}

/// Whether pipeline syncs are recorded as the scoped global barrier their
/// `flags` name (`VICTORY_SCOPED_SYNC=1`, and Enhanced Barriers).
pub(super) fn scoped_sync() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| asked("VICTORY_SCOPED_SYNC") && enhanced_barriers())
}

/// Whether enhanced barrier groups are recorded as UAV barriers on the
/// resources they name (`VICTORY_SCOPED_GROUPS=1`, and Enhanced Barriers).
pub(super) fn scoped_groups() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| asked("VICTORY_SCOPED_GROUPS") && enhanced_barriers())
}

/// The global barrier a pipeline sync stands for.
pub(super) struct SyncPlan {
    sync_before: u32,
    sync_after: u32,
    access_before: u32,
    access_after: u32,
}

/// The stages and accesses a console pipeline sync orders, or `None` for a
/// shape that is not understood: the caller then records the wait whole.
///
/// The five shapes the title makes, and what they mean here:
///
/// | `flags` / `control` | before -> after |
/// |---|---|
/// | `0x700000` | all shading -> all shading, UAV -> UAV\|SRV |
/// | `0x100000` | compute -> compute, UAV -> UAV\|SRV |
/// | `0xc280`, `0xc380` / `0x20000` | all shading + copy -> all shading, UAV\|copy dest -> UAV\|SRV\|CBV |
/// | `0xc3c0` / `0x80020000` | the same + indirect and index after |
/// | `SYNC_IDLE` | everything -> everything (whole) |
pub(super) fn classify_pipeline_sync(flags: u32, control: u32) -> Option<SyncPlan> {
    // An empty sync, or one that only invalidates the instruction cache:
    // nothing to order on PC D3D12. Kept whole (it is a call the host already
    // makes), not decoded.
    if flags == 0 || (flags & !SYNC_ICACHE_MASK) == 0 || (flags & !SYNC_KNOWN) != 0 {
        return None;
    }
    // The title waits for everything: the one call that asks for it whole.
    if (flags & SYNC_IDLE) != 0 {
        return Some(SyncPlan {
            sync_before: S_ALL,
            sync_after: S_ALL,
            access_before: A_COMMON,
            access_after: A_COMMON,
        });
    }

    let has_cs = (flags & SYNC_CS_PARTIAL) != 0;
    let has_vs = (flags & SYNC_VS_PARTIAL) != 0;
    let has_ps = (flags & SYNC_PS_PARTIAL) != 0;
    let has_cb = (flags & SYNC_CB_FLUSH) != 0;
    let has_db = (flags & SYNC_DB_FLUSH) != 0;
    let has_so = (flags & SYNC_STREAMOUT) != 0;
    // The copy engine wrote before (`control` selects it, or its flags say
    // so); what it wrote is a copy destination.
    let copy_wrote = (flags & SYNC_CPDMA) != 0 || (control & CONTROL_CPDMA) != 0;
    // The copy engine reads after only when the copy itself is asked to go
    // after (its own flags bit), not when it is only what wrote before.
    let copy_reads = (flags & SYNC_CPDMA) != 0;
    let has_pfp = (flags & SYNC_PFP_SYNC_ME) != 0 || (control & CONTROL_PFP_MASK) != 0;
    let has_gl2_wb = (flags & SYNC_GL2_WB) != 0;
    let has_shader_cache = (flags
        & (SYNC_GL0_INV
            | SYNC_GL1_INV
            | SYNC_GL2_INV
            | SYNC_GL2_WB
            | SYNC_MCACHE_INV
            | SYNC_MCACHE_WB
            | SYNC_KCACHE_INV
            | SYNC_BASE_COHERENCY))
        != 0;

    // A compute partial flush alone: compute reads what compute wrote.
    if has_cs
        && !has_vs
        && !has_ps
        && !has_cb
        && !has_db
        && !has_so
        && !copy_wrote
        && !has_pfp
        && !has_shader_cache
    {
        return Some(SyncPlan {
            sync_before: S_CS,
            sync_after: S_CS,
            access_before: A_UAV,
            access_after: A_UAV | A_SRV,
        });
    }
    // Shader partial flushes alone (compute, vertex, pixel).
    if (has_cs || has_vs || has_ps)
        && !has_cb
        && !has_db
        && !has_so
        && !copy_wrote
        && !has_pfp
        && !has_shader_cache
    {
        return Some(SyncPlan {
            sync_before: S_ALL_SHADING,
            sync_after: S_ALL_SHADING,
            access_before: A_UAV,
            access_after: A_UAV | A_SRV,
        });
    }

    let (mut sb, mut sa, mut ab, mut aa) = (0u32, 0u32, 0u32, 0u32);
    if has_shader_cache || has_cs || has_vs || has_ps {
        sb |= S_ALL_SHADING;
        sa |= S_ALL_SHADING;
        ab |= A_UAV;
        aa |= A_UAV | A_SRV;
        // An invalidated or written-back cache holds constants too.
        if (flags & (SYNC_KCACHE_INV | SYNC_GL2_INV)) != 0 {
            aa |= A_CBV;
        }
    }
    if has_cb {
        sb |= S_RT;
        sa |= S_RT | S_ALL_SHADING;
        ab |= A_RT;
        aa |= A_RT | A_SRV;
    }
    if has_db {
        sb |= S_DS;
        sa |= S_DS | S_ALL_SHADING;
        ab |= A_DS_WRITE;
        aa |= A_DS_READ | A_DS_WRITE | A_SRV;
    }
    if has_so {
        sb |= S_ALL_SHADING;
        ab |= A_SO;
    }
    if copy_wrote || has_gl2_wb {
        sb |= S_COPY;
        ab |= A_COPY_DEST;
    }
    if copy_reads {
        sa |= S_COPY;
        aa |= A_COPY_SRC;
    }
    if has_pfp {
        sa |= S_INDIRECT | S_INDEX;
        aa |= A_INDIRECT | A_INDEX;
    }
    // Nothing said what waits, or nothing said what goes after: the wait is
    // not understood as a whole.
    if sb == 0 || sa == 0 {
        return None;
    }
    Some(SyncPlan {
        sync_before: sb,
        sync_after: sa,
        access_before: ab,
        access_after: aa,
    })
}

/// Records `plan` on `list` as a global enhanced barrier; `false` if the
/// list cannot be recorded as a `7`, and nothing was recorded (the caller
/// then records the global `UAV_BARRIER` it made before).
pub(super) fn global_barrier(list: &crate::host::HostList, plan: &SyncPlan) -> bool {
    let one = [D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC(plan.sync_before as i32),
        SyncAfter: D3D12_BARRIER_SYNC(plan.sync_after as i32),
        AccessBefore: D3D12_BARRIER_ACCESS(plan.access_before as i32),
        AccessAfter: D3D12_BARRIER_ACCESS(plan.access_after as i32),
    }];
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_GLOBAL,
        NumBarriers: 1,
        Anonymous: D3D12_BARRIER_GROUP_0 {
            pGlobalBarriers: one.as_ptr(),
        },
    };
    // SAFETY: an open list (the caller's), with nothing of ours held behind
    // it that `barrier_group` does not record first.
    unsafe { list.list.barrier_group(&group) }
}

/// What a call of `Barrier` with groups came to.
pub(super) enum Groups {
    /// Recorded as UAV barriers on the resources named.
    Narrow,
    /// Nothing to order (no transition of a write, no layout change of a
    /// texture the host owns): nothing recorded.
    Nothing,
    /// Not narrowable as a whole: the caller records the global `UAV_BARRIER`
    /// it made before.
    Global,
}

/// `D3D12_BARRIER_ACCESS_COMMON`: an access not stated, taken as one that
/// may write (a UAV hazard).
const BARRIER_ACCESS_COMMON: u32 = 0x0;
const BARRIER_ACCESS_NO_ACCESS: u32 = 0x8000_0000;
const BARRIER_SYNC_NONE: u32 = 0x0;
const BARRIER_SYNC_SPLIT: u32 = 0x8000_0000;

/// `D3D12_BARRIER_ACCESS` bits that write (`d3d12_xs.h:25729-25757`).
const ACCESS_WRITE_MASK: u32 =
    0x8 | 0x10 | 0x20 | 0x100 | 0x400 | 0x1000 | 0x8000 | 0x4_0000 | 0x10_0000 | 0x40_0000;
/// The same for a buffer: unordered access, stream output, copy destination.
/// (Acceleration-structure writes, textures' render target and depth writes
/// are not buffer writes.)
const ACCESS_BUFFER_WRITE_MASK: u32 = 0x10 | 0x100 | 0x400;

#[inline]
fn may_write(access: u32, mask: u32) -> bool {
    access == BARRIER_ACCESS_COMMON || (access != BARRIER_ACCESS_NO_ACCESS && (access & mask) != 0)
}

/// Whether a barrier with these states and accesses orders anything: a
/// transition between accesses neither of which writes orders nothing, and
/// neither does a barrier of no sync or of no access.
#[inline]
fn needs_order(
    sync_before: u32,
    sync_after: u32,
    access_before: u32,
    access_after: u32,
    mask: u32,
) -> bool {
    if sync_before == BARRIER_SYNC_NONE
        || sync_after == BARRIER_SYNC_NONE
        || sync_after == BARRIER_SYNC_SPLIT
        || access_before == BARRIER_ACCESS_NO_ACCESS
        || access_after == BARRIER_ACCESS_NO_ACCESS
    {
        return false;
    }
    may_write(access_before, mask) || may_write(access_after, mask)
}

/// The most resources one call's groups may narrow to (a UAV barrier each).
const MOST: usize = 16;

/// What a call's groups name, before anything is recorded.
struct Planned {
    textures: [This; MOST],
    textures_len: usize,
    buffers: [This; MOST],
    buffers_len: usize,
}

impl Planned {
    fn new() -> Planned {
        Planned {
            textures: [std::ptr::null(); MOST],
            textures_len: 0,
            buffers: [std::ptr::null(); MOST],
            buffers_len: 0,
        }
    }
}

/// Records the groups of a `Barrier` call as UAV barriers on the host
/// resources their UAV hazards name; or says it cannot be narrowed whole.
pub(super) fn perform_groups(
    list: &crate::host::HostList,
    count: u32,
    groups: *const u8,
) -> Groups {
    if count == 0 {
        return Groups::Nothing;
    }
    if groups.is_null() {
        // A call nothing names: waited for whole, as before.
        return Groups::Global;
    }
    // SAFETY: the title passes `count` valid `D3D12_BARRIER_GROUP` records.
    let records =
        unsafe { std::slice::from_raw_parts(groups.cast::<D3D12_BARRIER_GROUP>(), count as usize) };
    let mut plan = Planned::new();
    for g in records {
        if g.NumBarriers == 0 {
            continue;
        }
        let kind = g.Type.0;
        // SAFETY: the union member `Type` names; all three are one pointer.
        let items = unsafe {
            match kind {
                0 => g.Anonymous.pGlobalBarriers.cast::<u8>(),
                1 => g.Anonymous.pTextureBarriers.cast::<u8>(),
                2 => g.Anonymous.pBufferBarriers.cast::<u8>(),
                _ => std::ptr::null(),
            }
        };
        if items.is_null() {
            return Groups::Global;
        }
        if kind == D3D12_BARRIER_TYPE_GLOBAL.0 {
            // SAFETY: `NumBarriers` global barriers.
            let items = unsafe {
                std::slice::from_raw_parts(
                    items.cast::<D3D12_GLOBAL_BARRIER>(),
                    g.NumBarriers as usize,
                )
            };
            if items.iter().any(|b| {
                needs_order(
                    b.SyncBefore.0 as u32,
                    b.SyncAfter.0 as u32,
                    b.AccessBefore.0 as u32,
                    b.AccessAfter.0 as u32,
                    ACCESS_WRITE_MASK,
                )
            }) {
                // A global barrier of a group orders writes nothing of ours
                // can be named for: the whole call stays a global wait.
                return Groups::Global;
            }
        } else if kind == D3D12_BARRIER_TYPE_TEXTURE.0 {
            // SAFETY: `NumBarriers` texture barriers.
            let items = unsafe {
                std::slice::from_raw_parts(
                    items.cast::<D3D12_TEXTURE_BARRIER>(),
                    g.NumBarriers as usize,
                )
            };
            for b in items {
                let (before, after) = (b.AccessBefore.0 as u32, b.AccessAfter.0 as u32);
                if !needs_order(
                    b.SyncBefore.0 as u32,
                    b.SyncAfter.0 as u32,
                    before,
                    after,
                    ACCESS_WRITE_MASK,
                ) {
                    continue;
                }
                // Render target, depth and copy transitions between states
                // are the host's own to make, at the place of the use it
                // makes them for; only unordered access hazards need a
                // UAV barrier, and only on the texture itself.
                let uav = before == BARRIER_ACCESS_COMMON
                    || after == BARRIER_ACCESS_COMMON
                    || (before & A_UAV) != 0
                    || (after & A_UAV) != 0;
                if !uav {
                    continue;
                }
                // SAFETY: a borrowed interface pointer of a live resource.
                let resource = b.pResource.as_ref();
                let Some(resource) = resource else {
                    return Groups::Global;
                };
                let guest: This = resource.as_raw().cast_const().cast();
                if !plan.textures[..plan.textures_len].contains(&guest) {
                    if plan.textures_len == MOST {
                        return Groups::Global;
                    }
                    plan.textures[plan.textures_len] = guest;
                    plan.textures_len += 1;
                }
            }
        } else if kind == D3D12_BARRIER_TYPE_BUFFER.0 {
            // SAFETY: `NumBarriers` buffer barriers.
            let items = unsafe {
                std::slice::from_raw_parts(
                    items.cast::<D3D12_BUFFER_BARRIER>(),
                    g.NumBarriers as usize,
                )
            };
            for b in items {
                if !needs_order(
                    b.SyncBefore.0 as u32,
                    b.SyncAfter.0 as u32,
                    b.AccessBefore.0 as u32,
                    b.AccessAfter.0 as u32,
                    ACCESS_BUFFER_WRITE_MASK,
                ) {
                    continue;
                }
                // SAFETY: a borrowed interface pointer of a live resource.
                let resource = b.pResource.as_ref();
                let Some(resource) = resource else {
                    return Groups::Global;
                };
                let guest: This = resource.as_raw().cast_const().cast();
                if !plan.buffers[..plan.buffers_len].contains(&guest) {
                    if plan.buffers_len == MOST {
                        return Groups::Global;
                    }
                    plan.buffers[plan.buffers_len] = guest;
                    plan.buffers_len += 1;
                }
            }
        } else {
            return Groups::Global;
        }
    }
    record(list, &plan)
}

/// The UAV barriers of `plan`, on the host resources that stand for its
/// textures and buffers; [`Groups::Global`] if any of them cannot be named
/// (nothing is recorded then: never a part of a call).
fn record(list: &crate::host::HostList, plan: &Planned) -> Groups {
    /// `D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS`: a resource may be named
    /// by a UAV barrier.
    const ALLOW_UAV: u32 = 0x4;
    let mut host: Vec<Barrier> = Vec::with_capacity(plan.textures_len + plan.buffers_len);
    for &guest in &plan.textures[..plan.textures_len] {
        // A host copy if one is made (it is, for everything the title draws
        // with); nothing is made here for a barrier's sake.
        let copy = crate::resource::made_copy(guest).or_else(|| {
            crate::resource::alias_of(guest).and_then(|held| crate::resource::made_copy(held.get()))
        });
        let Some(copy) = copy else {
            return Groups::Global;
        };
        // A depth texture's unordered access is its colour twin's (the host
        // gives the depth texture none), as at the title's own barriers:
        // the UAV barrier is on the texture shaders write.
        let texture = match crate::resource::twin_resource(guest) {
            Some(twin) => twin.clone(),
            None => copy.texture.clone(),
        };
        // SAFETY: a live resource; a plain descriptor read.
        if unsafe { texture.GetDesc() }.Flags.0 & ALLOW_UAV as i32 == 0 {
            return Groups::Global;
        }
        let tex: This = texture.as_raw().cast_const().cast();
        if host.iter().any(|b| b.first == tex) {
            continue;
        }
        list.keep(&texture);
        host.push(Barrier {
            kind: 2,
            flags: 0,
            first: tex,
            second: 0,
            last: 0,
        });
    }
    for &guest in &plan.buffers[..plan.buffers_len] {
        // A buffer has no host resource of its own: the copy a draw reads
        // stands for it.
        let found = crate::resource::buffer_bytes(guest)
            .and_then(|(address, len)| crate::shadow::find_any(address as u64, len.max(1)));
        let Some(shadow) = found else {
            return Groups::Global;
        };
        // SAFETY: a live resource; a plain descriptor read.
        if unsafe { shadow.buffer.GetDesc() }.Flags.0 & ALLOW_UAV as i32 == 0 {
            return Groups::Global;
        }
        let buf: This = shadow.buffer.as_raw().cast_const().cast();
        if host.iter().any(|b| b.first == buf) {
            continue;
        }
        list.keep(&shadow.buffer);
        host.push(Barrier {
            kind: 2,
            flags: 0,
            first: buf,
            second: 0,
            last: 0,
        });
    }
    if host.is_empty() {
        return Groups::Nothing;
    }
    // SAFETY: the same layout; borrowed resource pointers, which the list
    // holds until it is reset (`keep`), never released through this slice.
    let slice = unsafe {
        std::slice::from_raw_parts(
            host.as_ptr()
                .cast::<windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_BARRIER>(),
            host.len(),
        )
    };
    // SAFETY: an open list (the caller's) and live host resources.
    unsafe { list.list.barriers(slice) };
    Groups::Narrow
}
