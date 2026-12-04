//! The folded Wave64 form (`VICTORY_WAVE_FOLDED=1`) without a device: a console
//! wave64 compute program folded into a wave32 one ([`crate::fold`]), built
//! into the IR, structured, and lowered for a host of 32-lane waves. Portable
//! (no host GPU is opened): `folded_tests` runs the folded code on a device.
//!
//! Each program here is made of raw GCN words, as the console's code is.

use super::lower;
use crate::fold::{Asm, int, sgpr, vgpr};
use crate::gfx10::{self, Encoding};
use crate::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use crate::{io, resource, structure};

const S_ENDPGM: u32 = 0xBF81_0000;
const VCC: u8 = 106;

fn op(e: Encoding, name: &str) -> u32 {
    u32::from(gfx10::opcode(e, name).unwrap_or_else(|| panic!("no opcode {name}")))
}

/// `buffer_store_dword v<data>, v<addr>, s[8:11], 0 offen offset:<offset>`
fn store(a: &mut Asm, data: u8, addr: u8, offset: u32) {
    a.words.push(0x38 << 26 | op(Encoding::Mubuf, "buffer_store_dword") << 18 | 1 << 12 | offset);
    a.words.push(0x80 << 24 | 2 << 16 | u32::from(data) << 8 | u32::from(addr));
}

/// A wave64 compute program of `threads` threads (thread index in v0) with 4 root
/// constants in s0..s3 and a raw UAV's descriptor in s[8:11], then `body`; `lds` bytes of
/// LDS. `vgprs`: the console's VGPR count.
fn native_with(body: &[u32], threads: [u32; 3], lds: u32, vgprs: u16) -> NativeProgram {
    let mut words = vec![
        0xBE85_0380, // s_mov_b32 s5, 0
        0x3D << 26 | 0x02 << 18 | 8 << 6 | 2,
        125 << 25, // s_load_dwordx4 s[8:11], s[4:5], 0
    ];
    words.extend_from_slice(body);
    words.push(S_ENDPGM);
    NativeProgram {
        stage: HwStage::Cs,
        wave64: true,
        vgprs,
        layout: vec![
            RootParam {
                root: RootType::Constants,
                table_offset_dwords: 0,
                sgprs: 4,
                base_register: 0,
                user_data: 0,
                slot: 0,
            },
            RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 4,
                slot: 1,
            },
        ],
        used: vec![UsedResource {
            kind: ResourceType::Uav,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 4,
            user_data: 4,
            slot: 1,
        }],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 5 << 1 | lds.div_ceil(512) << 15,
            threads,
        }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    }
}

fn native(body: &[u32], threads: u32, lds: u32) -> NativeProgram {
    native_with(body, [threads, 1, 1], lds, 16)
}

/// `native` folded, lowered for a host of 32-lane waves.
fn lower_folded(native: &NativeProgram) -> lower::Lowered {
    let (f, _) = crate::fold::fold(native).unwrap_or_else(|(at, why)| panic!("fold at {at:#x}: {why}"));
    let p = crate::spill::build(&f).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &f.layout, f.stage, Some(&st)).expect("resource::track");
    let io = io::raise(&p, &f).expect("io::raise");
    let was = lower::TEST_HOST_WAVE.replace(Some(32));
    let lowered = lower::with_folded(|| {
        lower::lower(&lower::Parts {
            native: &f,
            p: &p,
            st: &st,
            io: &io,
            res: &res,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh_stride: 0,
        })
    });
    lower::TEST_HOST_WAVE.set(was);
    lowered.expect("lower")
}

/// Ballots: a compare into VCC, its bit count and both dwords as data, per half.
fn ballot_body() -> Vec<u32> {
    let mut a = Asm::default();
    a.vop3("v_cmp_gt_u32", VCC, 0, &[sgpr(0), vgpr(0)]); // vcc = s0 > t
    a.sop1("s_bcnt1_i32_b64", 12, sgpr(VCC));
    a.sop1("s_mov_b64", 14, sgpr(VCC));
    a.vop1("v_mov_b32", 1, sgpr(12));
    a.vop1("v_mov_b32", 2, sgpr(14));
    a.vop1("v_mov_b32", 3, sgpr(15));
    a.vop2("v_lshlrev_b32", 5, int(3), 0); // 8 t
    store(&mut a, 1, 5, 0);
    store(&mut a, 2, 5, 8);
    store(&mut a, 3, 5, 16);
    a.words
}

fn ballot_program() -> NativeProgram {
    native(&ballot_body(), 64, 0)
}

#[test]
fn a_console_wave64_program_folds_into_a_wave32_one_with_half_the_threads() {
    let lowered = lower_folded(&ballot_program());
    assert_eq!(lowered.wave_size, Some(32), "a host of 32-lane waves runs it");
    assert_eq!(lowered.threads, Some([32, 1, 1]), "one host wave per console wave");
    assert!(!lowered.dxil.is_empty(), "a program came out");
}

#[test]
fn the_translators_own_folding_takes_the_program_too() {
    let c = crate::dxbc::Container { digest: [0; 16], version: (0, 0), parts: Vec::new() };
    let was = lower::TEST_HOST_WAVE.replace(Some(32));
    let shader = super::folded(&c, &ballot_program(), false);
    lower::TEST_HOST_WAVE.set(was);
    let shader = shader.unwrap_or_else(|e| panic!("folded translation: {e}"));
    assert_eq!(shader.stage, HwStage::Cs);
    assert!(!shader.dxil.is_empty());
}

#[test]
fn a_program_the_rewrite_does_not_cover_is_refused() {
    // ds_permute crosses the wave's 64 lanes; the rewrite leaves it alone.
    let mut a = Asm::default();
    a.words.push(0b11_0110 << 26 | op(Encoding::Ds, "ds_permute_b32") << 18);
    a.words.push(0); // addr v0, data v0, no offset
    let e = crate::fold::fold(&native(&a.words, 64, 0));
    assert!(e.is_err(), "an LDS permute is not folded");

    // A group whose sides are not powers of two has no bit-field id split.
    let e = crate::fold::fold(&native_with(&ballot_body(), [3, 5, 1], 0, 16));
    assert!(e.is_err(), "a 3 x 5 group is not folded");
}

#[test]
fn a_folded_program_names_vgprs_past_the_machines_through_bases() {
    // Two hundred console VGPRs: the twins are past 255, where machine words
    // cannot name a VGPR (the rewrite's bases carry them).
    let mut a = Asm::default();
    a.vop1("v_mov_b32", 199, vgpr(0));
    a.vop2("v_lshlrev_b32", 5, int(4), 0);
    store(&mut a, 199, 5, 0);
    let n = native_with(&a.words, [64, 1, 1], 0, 200);
    let (f, info) = crate::fold::fold(&n).expect("fold");
    assert_eq!((info.console_vgprs, info.host_threads), (200, 32));
    let p = crate::spill::build(&f).expect("ir::build");
    assert_eq!(p.vgprs, 2 * 200 + 2);
    assert!(
        p.blocks
            .iter()
            .flat_map(|b| b.insts.iter())
            .flat_map(|i| i.reads.iter().chain(&i.writes))
            .any(|r| matches!(r.0, crate::ir::Reg::V(v) if v >= 200)),
        "the upper half's copy names its twin"
    );
    let lowered = lower_folded(&n);
    assert_ne!(lowered.wave_size, Some(64), "a folded program needs no 64-lane waves");
}

#[test]
fn the_folded_policy_is_a_switch_of_its_own() {
    // Off unless `VICTORY_WAVE_FOLDED=1`; the form is part of the cache key
    // (`victory-gpu`'s `shader_cache`), so a run without it keeps its
    // translations.
    if std::env::var_os("VICTORY_WAVE_FOLDED").is_none() {
        assert!(!crate::fold::enabled(), "off unless asked for");
    }
    assert!(
        matches!(std::env::var("VICTORY_WAVE_FOLDED").ok().as_deref(), None | Some("0" | "1" | "true" | "false")),
        "a plain switch"
    );
}
