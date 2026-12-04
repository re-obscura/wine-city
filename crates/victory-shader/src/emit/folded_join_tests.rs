//! A folded wave64 program ([`crate::fold`]) whose loop header joins EXEC from a join of
//! EXEC, and reads it as a number.

use super::lower;
use crate::fold::{Asm, Src, int, sgpr, vgpr};
use crate::gfx10::{self, Encoding};
use crate::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use crate::{io, resource, structure};

const VCC: u8 = 106;
const EXEC: u8 = 126;

fn op(e: Encoding, name: &str) -> u32 {
    u32::from(gfx10::opcode(e, name).unwrap_or_else(|| panic!("no opcode {name}")))
}

#[derive(Default)]
struct Code {
    a: Asm,
    labels: std::collections::HashMap<&'static str, usize>,
    jumps: Vec<(usize, &'static str)>,
}

impl Code {
    fn vop2(&mut self, name: &str, d: u8, s0: Src, s1: u8) {
        let (c, lit) = match s0 {
            Src::Code(c) => (u32::from(c), None),
            Src::Lit(l) => (255, Some(l)),
        };
        self.a.words.push(op(Encoding::Vop2, name) << 25 | u32::from(d) << 17 | u32::from(s1) << 9 | c);
        self.a.words.extend(lit);
    }

    fn vopc(&mut self, name: &str, s0: Src, s1: u8) {
        let Src::Code(c) = s0 else { panic!("literal") };
        self.a.words.push(0b011_1110 << 25 | op(Encoding::Vopc, name) << 17 | u32::from(s1) << 9 | u32::from(c));
    }

    /// `buffer_store_dword v<data>, v<addr>, s[8:11], 0 offen`
    fn store(&mut self, data: u8, addr: u8) {
        self.a.words.push(0x38 << 26 | op(Encoding::Mubuf, "buffer_store_dword") << 18 | 1 << 12);
        self.a.words.push(0x80 << 24 | 2 << 16 | u32::from(data) << 8 | u32::from(addr));
    }

    fn label(&mut self, name: &'static str) {
        self.labels.insert(name, self.a.words.len());
    }

    fn branch(&mut self, name: &str, to: &'static str) {
        self.jumps.push((self.a.words.len(), to));
        self.a.sopp(name, 0);
    }

    fn words(mut self) -> Vec<u32> {
        for (at, to) in self.jumps {
            let d = self.labels[to] as i64 - at as i64 - 1;
            self.a.words[at] |= u32::from(d as i16 as u16);
        }
        self.a.words
    }
}

/// A wave64 compute program of 64 threads (thread index in v0), 4 root constants in
/// s0..s3 and a raw UAV's descriptor in s[8:11], then `body`.
fn native(body: &[u32]) -> NativeProgram {
    let mut words = vec![
        0xBE85_0380, // s_mov_b32 s5, 0
        0x3D << 26 | 0x02 << 18 | 8 << 6 | 2,
        125 << 25, // s_load_dwordx4 s[8:11], s[4:5], 0
    ];
    words.extend_from_slice(body);
    words.push(0xBF81_0000); // s_endpgm
    let param = |root, sgprs, user_data, slot| RootParam {
        root,
        table_offset_dwords: 0,
        sgprs,
        base_register: 0,
        user_data,
        slot,
    };
    NativeProgram {
        stage: HwStage::Cs,
        wave64: true,
        vgprs: 16,
        layout: vec![param(RootType::Constants, 4, 0, 0), param(RootType::Table, 1, 4, 1)],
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
        io: StageIo::Cs(ComputeIo { rsrc2: 5 << 1, threads: [64, 1, 1] }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    }
}

/// A loop over the first active lane's counter (v1) of the lanes from s0 below s1: an
/// iteration whose count is odd narrows EXEC to those below s3, an even one keeps them all
/// (with s1 at most 32 the upper half never has a lane, as a wave of 32 sprites). The two ways
/// meet in a block of their own that only takes the back edge (SCC, live across it, keeps
/// the fold from settling EXEC there), so the loop header's EXEC join reads a join of EXEC
/// and nothing else reads that one. The first lane's count is s2 when the loop leaves; every
/// lane stores it.
pub(super) fn first_lane_loop() -> NativeProgram {
    let mut c = Code::default();
    c.a.vop1("v_mov_b32", 1, int(0));
    c.vop2("v_lshlrev_b32", 5, int(2), 0);
    c.vopc("v_cmp_le_u32", sgpr(0), 0); // s0 <= t
    c.a.sop1("s_mov_b64", EXEC, sgpr(VCC));
    c.vopc("v_cmp_gt_u32", sgpr(1), 0); // s1 > t
    c.a.sop2("s_and_b64", EXEC, sgpr(EXEC), sgpr(VCC));
    c.a.sop1("s_mov_b64", 12, sgpr(EXEC));
    c.label("header");
    c.a.vop1("v_readfirstlane_b32", 16, vgpr(1));
    c.vop2("v_add_nc_u32", 1, int(1), 1);
    c.a.sop2("s_and_b32", 17, sgpr(16), int(1));
    c.a.sopc("s_cmp_eq_u32", sgpr(17), int(0));
    c.branch("s_cbranch_scc1", "wide");
    c.vopc("v_cmp_gt_u32", sgpr(3), 0); // s3 > t
    c.a.sop2("s_and_b64", EXEC, sgpr(12), sgpr(VCC));
    c.a.sopc("s_cmp_lt_u32", sgpr(16), sgpr(2));
    c.branch("s_branch", "join");
    c.label("wide");
    c.a.sop1("s_mov_b64", EXEC, sgpr(12));
    c.a.sopc("s_cmp_lt_u32", sgpr(16), sgpr(2));
    c.label("join");
    c.branch("s_cbranch_scc1", "header");
    c.a.sop1("s_mov_b64", EXEC, int(-1));
    c.a.vop1("v_mov_b32", 3, sgpr(16));
    c.store(3, 5);
    native(&c.words())
}

/// `native` folded: its host code, the IR built from it, and the structure.
fn parts(native: &NativeProgram) -> (NativeProgram, crate::ir::Program, structure::Structured) {
    let (f, _) = crate::fold::fold(native).unwrap_or_else(|(at, why)| panic!("fold at {at:#x}: {why}"));
    let p = crate::spill::build(&f).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    (f, p, st)
}

/// `native` folded and lowered for a host of 32-lane waves, with the joins of lane masks
/// read (`on`) or not: [`super::shader::folded_mask_joins`] for this test's thread alone.
fn lower_with(native: &NativeProgram, on: bool) -> lower::Lowered {
    let (f, p, st) = parts(native);
    let res = resource::track(&p, &f.layout, f.stage, Some(&st)).expect("resource::track");
    let io = io::raise(&p, &f).expect("io::raise");
    let was = lower::TEST_HOST_WAVE.replace(Some(32));
    let was_flag = super::shader::FOLDED_MASK_JOINS_HERE.replace(Some(on));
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
    super::shader::FOLDED_MASK_JOINS_HERE.set(was_flag);
    lowered.expect("lower")
}

/// The 32-bit integer constants the lowered module's joins take over back edges.
fn back_edge_constants(lowered: &lower::Lowered) -> Vec<(u32, i64)> {
    super::bitcode::census::back_edge_constants(&lowered.dxil).expect("the module written")
}

/// The fold reads EXEC as a number at the first-lane read, so the header's EXEC join is
/// read; the join of EXEC it takes over the back edge must be read with it. Left unread,
/// that join came out as zero in DXIL ("no lane in the lower half" from the second
/// iteration on: the read took a lane that does not count, and the loop ran to its limit).
#[test]
fn a_folded_loop_header_reads_the_mask_join_on_its_back_edge() {
    let native = first_lane_loop();
    let (_, p, st) = parts(&native);

    let is_mask = |v: &crate::ir::Value| st.masks.contains_key(v) || st.highs.contains_key(v);
    let phi_of = |v: crate::ir::Value| {
        p.blocks
            .iter()
            .enumerate()
            .find_map(|(b, block)| block.phis.iter().any(|phi| phi.value == v).then_some(b))
    };
    let readers = |v: crate::ir::Value| {
        let by_phis = p.blocks.iter().flat_map(|b| &b.phis).filter(|phi| phi.args.contains(&v)).count();
        let by_insts =
            p.blocks.iter().flat_map(|b| &b.insts).filter(|i| i.reads.iter().any(|r| r.1 == v)).count();
        by_phis + by_insts
    };
    let chain = p.blocks.iter().enumerate().any(|(h, header)| {
        header.preds.iter().enumerate().any(|(n, &latch)| {
            latch >= h
                && header.phis.iter().any(|phi| {
                    let arg = phi.args[n];
                    is_mask(&phi.value) && is_mask(&arg) && phi_of(arg) == Some(latch) && readers(arg) == 1
                })
        })
    });
    assert!(chain, "a loop header's mask join whose back edge brings a mask join only it reads");

    let constants = back_edge_constants(&lower_with(&native, true));
    assert!(
        !constants.contains(&(32, 0)),
        "a 32-bit join takes zero over the back edge (the mask join left unread): {constants:?}"
    );
}

/// Without the switch (`VICTORY_FOLDED_MASK_JOINS` unset, which is what
/// [`super::shader::folded_mask_joins`] reports off) the same program is lowered as it was
/// before the fix: the header's join of a join of EXEC stays unread, so a 32-bit join takes
/// zero over the back edge, and the DXIL differs from the form with the switch.
#[test]
fn without_the_switch_the_mask_join_on_the_back_edge_is_left_unread() {
    let native = first_lane_loop();
    let off = lower_with(&native, false);
    let on = lower_with(&native, true);
    let constants = back_edge_constants(&off);
    assert!(
        constants.contains(&(32, 0)),
        "the mask join left unread: a 32-bit join takes zero over the back edge: {constants:?}"
    );
    assert_ne!(on.dxil, off.dxil, "the switch changes the form of the program");
}

/// The switch is for folded programs alone: the same program lowered as console wave64 code
/// (no [`lower::with_folded`]) comes out byte for byte as it does with the switch off.
#[test]
fn the_switch_changes_nothing_outside_a_folded_program() {
    let native = first_lane_loop();
    let p = crate::spill::build(&native).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
    let io = io::raise(&p, &native).expect("io::raise");
    let lower_one = |on: bool| {
        let was = lower::TEST_HOST_WAVE.replace(Some(64));
        let was_flag = super::shader::FOLDED_MASK_JOINS_HERE.replace(Some(on));
        let lowered = lower::lower(&lower::Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &io,
            res: &res,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh_stride: 0,
        });
        lower::TEST_HOST_WAVE.set(was);
        super::shader::FOLDED_MASK_JOINS_HERE.set(was_flag);
        lowered.expect("lower")
    };
    assert_eq!(lower_one(true).dxil, lower_one(false).dxil, "the switch leaves it alone");
}
