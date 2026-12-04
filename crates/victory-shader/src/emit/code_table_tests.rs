//! The program's own constant table (the code from the first byte read
//! through `s_getpc_b64` on): read from the root SRV
//! [`super::shader::SLOT_CODE_TABLE`] with `VICTORY_CODE_TABLE_SRV=1`, or
//! from an internal constant array (the default; the bytes stay what they
//! were).

use super::lower;
use crate::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use crate::{io, ir, resource, structure};

const S_ENDPGM: u32 = 0xBF81_0000;
/// SOP1 `s_mov_b32 sdst, src0`.
const fn s_mov_b32(sdst: u8, src0: u8) -> u32 {
    0xBE80_0000 | (sdst as u32) << 16 | 0x03 << 8 | src0 as u32
}
/// SMEM `s_load_dwordx4 s[dst:dst+3], s[base:base+1], null`.
const fn s_load_dwordx4(dst: u8, base: u8) -> [u32; 2] {
    [
        0x3D << 26 | 0x02 << 18 | (dst as u32) << 6 | (base as u32 >> 1),
        125 << 25,
    ]
}
/// VOP1 `v_mov_b32 vdst, src0`.
const fn v_mov_b32(vdst: u8, src0: u16) -> u32 {
    0x7E00_0000 | (vdst as u32) << 17 | 0x001 << 9 | (src0 as u32 & 0x1FF)
}
/// MUBUF `buffer_store_dword vdata, off, s[srsrc:srsrc+3], 0 offset:byte_off`.
const fn buffer_store_dword(vdata: u8, srsrc: u8, byte_off: u16) -> [u32; 2] {
    [
        0x38 << 26 | 0x1C << 18 | (byte_off as u32 & 0xFFF),
        0x80 << 24 | ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8,
    ]
}

/// A 1-thread compute program that reads a dword of its own code table
/// (`s_getpc_b64`, then `s_load_dword` through the address) and stores it
/// to the raw UAV at heap index 0.
fn native() -> NativeProgram {
    let mut words = vec![
        s_mov_b32(5, 0x80), // s[4:5] = the descriptor table at heap index 0
    ];
    words.extend_from_slice(&s_load_dwordx4(8, 4));
    words.push(0xBE82_1F00); // s_getpc_b64 s[2:3]
    words.extend_from_slice(&[
        0xF400_0101,
        0xFA00_0000, // s_load_dword s4, s[2:3], null
    ]);
    words.push(v_mov_b32(0, 4)); // v_mov_b32 v0, s4
    words.extend_from_slice(&buffer_store_dword(0, 8, 0));
    words.push(S_ENDPGM);
    NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 8,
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
            rsrc2: 5 << 1, // 5 user SGPRs: s0..s4
            threads: [1, 1, 1],
        }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    }
}

/// Lowers [`native`] with the switch as the test thread sets it.
fn lowered(native: &NativeProgram, srv: bool) -> lower::Lowered {
    lower::CODE_TABLE_SRV_HERE.set(Some(srv));
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("track");
    let io = io::raise(&p, native).expect("io::raise");
    let l = lower::lower(&lower::Parts {
        native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: Vec::new(),
        outputs: Vec::new(),
        prims: Vec::new(),
        mesh_stride: 0,
    })
    .expect("lower");
    lower::CODE_TABLE_SRV_HERE.set(None);
    l
}

#[test]
fn a_code_table_is_read_from_the_root_srv_only_with_the_switch() {
    let native = native();
    let (kept, read) = (lowered(&native, false), lowered(&native, true));
    // The default: the table stays inside the shader, and no root SRV is
    // declared for it.
    assert!(kept.code_table.is_empty(), "the table stays a constant array");
    assert!(!kept.root_srvs.contains(&super::SLOT_CODE_TABLE));
    // With the switch the shader reads it from `t250` and hands the host
    // its dwords: the code from the first byte read on.
    assert!(
        read.root_srvs.contains(&super::SLOT_CODE_TABLE),
        "the table's root SRV is declared: {:?}",
        read.root_srvs
    );
    assert!(!read.code_table.is_empty(), "the host gets the table's dwords");
    // The table begins at the instruction after `s_getpc_b64` (word 3, so
    // byte 16: two instructions precede it).
    let later = &native.code[16..];
    assert_eq!(read.code_table.len(), later.len().div_ceil(4));
    let first = u32::from_le_bytes(later[..4].try_into().unwrap());
    assert_eq!(read.code_table[0], first);
    // The two forms are different translations.
    assert_ne!(kept.dxil, read.dxil, "the switch changes the translation");
}
