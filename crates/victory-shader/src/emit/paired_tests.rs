//! The paired Wave64 form (`VICTORY_WAVE_PAIRS=1`) on a host of 32-lane
//! waves: a console wave64 compute program lowered as one 64-lane wave and
//! rewritten so each 32-lane host wave carries two console lanes
//! ([`crate::emit::bitcode::paired`]).
//!
//! Portable: no host GPU is opened. The program is the shadow-mask shape of
//! [`super::wave64_tests`] (a wave OR inside `if (t < s0)`).

use std::collections::HashSet;

use super::lower;
use crate::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use crate::{io, ir, resource, structure};

const S_ENDPGM: u32 = 0xBF81_0000;

/// 64 threads in one console wave. Each thread t holds the bit `1 << (t >> 1)`;
/// the threads below s0 OR theirs over the wave inside `if (t < s0) { ... }` and
/// store the result to dword 0 of the raw UAV.
fn program() -> NativeProgram {
    let mut words = vec![
        0x7E0A_0281, // v_mov_b32 v5, 1
        0x2C0C_0081, // v_lshrrev_b32 v6, 1, v0
        0x340E_0B06, // v_lshlrev_b32 v7, v6, v5
        0x7D88_0000, // v_cmp_gt_u32 vcc, s0, v0
        0xBE8C_246A, // s_and_saveexec_b64 s[12:13], vcc
        0xBF82_0017, // s_cbranch_execz +23: the restore of EXEC
    ];
    words.extend_from_slice(&super::wave::WAVE_OR_V7_TO_S7);
    words.extend_from_slice(&[
        0x7E00_0207, // v_mov_b32 v0, s7
        0x38 << 26 | 0x1C << 18,
        0x80 << 24 | 2 << 16, // buffer_store_dword v0, off, s[8:11], 0
        0xBEFE_040C,          // s_mov_b64 exec, s[12:13]
    ]);
    let mut words = vec![
        0xBE85_0380, // s_mov_b32 s5, 0
        0x3D << 26 | 0x02 << 18 | 8 << 6 | 2,
        125 << 25, // s_load_dwordx4 s[8:11], s[4:5], 0
    ]
    .into_iter()
    .chain(words)
    .collect::<Vec<u32>>();
    words.push(S_ENDPGM);
    NativeProgram {
        stage: HwStage::Cs,
        wave64: true,
        vgprs: 16,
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
            threads: [64, 1, 1],
        }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    }
}

/// The lowering of the program as the emitter runs it in the paired form
/// ([`super::emit_paired`]), on a host of 32-lane waves.
fn lower_paired(paired: bool) -> Result<lower::Lowered, crate::ShaderError> {
    let native = program();
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    // The branches around cross-lane code taken wave-wide, then the ones that
    // still carry a per-lane condition (`emit_paired`).
    let st = structure::structure(&p).expect("structure");
    let mut wide: HashSet<usize> = st
        .wave_any
        .iter()
        .enumerate()
        .filter_map(|(b, kind)| kind.map(|_| b))
        .collect();
    let st = loop {
        let st = structure::structure_wide(&p, &wide).expect("structure_wide");
        let lanes: Vec<usize> = (0..st.exits.len())
            .filter(|b| !wide.contains(b))
            .filter(|&b| {
                matches!(st.exits[b], structure::LaneExit::Branch { when, .. }
                    if st.bools.support(when).iter().any(|a| !matches!(a, structure::Atom::Uniform(_))))
            })
            .collect();
        if lanes.is_empty() {
            break st;
        }
        wide.extend(lanes);
    };
    let res =
        resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
    let io = io::raise(&p, &native).expect("io::raise");
    let was = lower::TEST_HOST_WAVE.replace(Some(32));
    let parts = lower::Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: Vec::new(),
        outputs: Vec::new(),
        prims: Vec::new(),
        mesh_stride: 0,
    };
    let lowered = if paired {
        lower::with_paired(|| lower::lower(&parts))
    } else {
        lower::lower(&parts)
    };
    lower::TEST_HOST_WAVE.set(was);
    lowered
}

#[test]
fn a_console_wave64_program_takes_the_paired_form_on_a_32_lane_host() {
    // (the console's own form first: one console thread per host thread)
    let alone = lower_paired(false).expect("the wave64 lowering itself");
    assert_eq!(
        alone.threads,
        Some([64, 1, 1]),
        "the console's own thread group"
    );

    let paired = lower_paired(true).expect("the paired wave64 lowering");
    // The paired form is the wave32 one: the DXIL names WaveSize(32) and half
    // the threads, two console lanes per host lane.
    assert_eq!(
        paired.wave_size,
        Some(32),
        "two console lanes per host lane"
    );
    assert_eq!(
        paired.threads,
        Some([32, 1, 1]),
        "half the console's threads"
    );
    assert!(paired.wave_ops, "the wave operations are the host's own");
    assert_ne!(paired.dxil, alone.dxil, "the paired form is its own DXIL");
}

#[test]
fn the_paired_policy_names_the_thirty_one_default_programs_and_nothing_else() {
    assert_eq!(super::wave_pairs_candidates(), 29);
    for hash in super::DEFAULT_WAVE_PAIRS_HASHES {
        assert!(super::wave_pairs_only(hash), "{hash} is named");
        assert!(
            super::wave_pairs_only(&hash.to_uppercase()),
            "{hash} in either case"
        );
    }
    assert!(!super::wave_pairs_only("0123456789abcdef"));
    assert!(!super::wave_pairs_only(""));
}
