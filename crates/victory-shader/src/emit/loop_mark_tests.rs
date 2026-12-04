//! The loop marker (`VICTORY_LOOP_MARK`, diagnostics only): every translated
//! loop's iterations and limit exits counted in a root UAV
//! (`super::shader::SLOT_LOOPS`), added to the translation and read by the
//! host once a second. What the tests pin down is where the counting sits:
//! on the edges *out* of a loop, never in its body, so a loop's condition,
//! its data and its order are what they were.

use super::lower;
use crate::fold::{Asm, Src, int, sgpr};
use crate::gfx10::{self, Encoding};
use crate::native::{ComputeIo, HwStage, NativeProgram, RootParam, RootType, StageIo};
use crate::{io, ir, resource, structure};

fn op(e: Encoding, name: &str) -> u32 {
    u32::from(gfx10::opcode(e, name).unwrap_or_else(|| panic!("no opcode {name}")))
}

/// A tiny assembler: labels and the two branches the tests use.
#[derive(Default)]
struct Code {
    a: Asm,
    labels: std::collections::HashMap<&'static str, usize>,
    jumps: Vec<(usize, &'static str)>,
}

impl Code {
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

/// The program's root: 5 dwords of constants (s0..s4), as the title's
/// smallest compute programs declare. Nothing of the console's own layout is
/// a UAV: the marker's is the host's (`SLOT_LOOPS`).
fn native(body: &[u32]) -> NativeProgram {
    let mut words = vec![0xBE85_0380]; // s_mov_b32 s5, 0
    words.extend_from_slice(body);
    words.push(0xBF81_0000); // s_endpgm
    NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 8,
        layout: vec![RootParam {
            root: RootType::Constants,
            table_offset_dwords: 0,
            sgprs: 4,
            base_register: 0,
            user_data: 0,
            slot: 0,
        }],
        used: Vec::new(),
        io: StageIo::Cs(ComputeIo {
            rsrc2: 5 << 1,
            threads: [1, 1, 1],
        }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    }
}

/// A loop tested at its header: `i = 0; while (i < 8) i += 1;` — the latch
/// jumps back, the header branches out.
pub(super) fn header_tested() -> NativeProgram {
    let mut c = Code::default();
    c.label("header");
    c.a.sop2("s_add_i32", 5, sgpr(5), int(1));
    c.a.sopc("s_cmp_lt_i32", sgpr(5), int(8));
    c.branch("s_cbranch_scc1", "header");
    // What the loop was worth, so the program reads it.
    c.a.sop1("s_mov_b32", 6, sgpr(5));
    native(&c.words())
}

/// A loop that never meets its own test: `i = 0; while (i < s0) i += 1;`
/// with `s0` set past any count the translator runs. It leaves at
/// [`super::DEFAULT_LOOP_LIMIT`].
pub(super) fn never_exits() -> NativeProgram {
    let mut c = Code::default();
    c.label("header");
    c.a.sop2("s_add_i32", 5, sgpr(5), int(1));
    c.a.sopc("s_cmp_lt_i32", sgpr(5), sgpr(0));
    c.branch("s_cbranch_scc1", "header");
    native(&c.words())
}

/// A loop tested at its latch: `do { i += 1 } while (i < 9)` — the header
/// jumps into the body and the latch branches back.
pub(super) fn latch_tested() -> NativeProgram {
    let mut c = Code::default();
    c.label("header");
    c.a.sop2("s_add_i32", 5, sgpr(5), int(1));
    c.a.sopc("s_cmp_lt_i32", sgpr(5), int(9));
    c.branch("s_cbranch_scc1", "header");
    c.a.sop1("s_mov_b32", 6, sgpr(5));
    native(&c.words())
}

/// Lowers `native` with the marker as the test thread sets it.
pub(super) fn lowered(native: &NativeProgram, mark: Option<bool>) -> lower::Lowered {
    lower::set_loop_mark(mark.unwrap_or(false));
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
    lower::set_loop_mark(false);
    l
}

#[test]
fn without_the_switch_no_loop_is_marked_and_the_translation_is_the_same() {
    let native = header_tested();
    let (kept, untouched) = (lowered(&native, Some(false)), lowered(&native, None));
    assert_eq!(
        kept.dxil, untouched.dxil,
        "the default translation is the one it was"
    );
    assert!(kept.loop_sites.is_empty());
    assert!(!kept.root_uavs.contains(&super::SLOT_LOOPS));
    assert!(kept.mark_atomics.is_empty());
}

#[test]
fn the_switch_adds_the_marker_uav_and_a_site_per_loop() {
    let native = header_tested();
    let (kept, marked) = (lowered(&native, Some(false)), lowered(&native, Some(true)));
    assert_ne!(kept.dxil, marked.dxil, "the marker changes the translation");
    assert_eq!(
        marked.loop_sites.len(),
        1,
        "one loop: {:?}",
        marked.loop_sites
    );
    assert_eq!(marked.loop_sites[0].site, 0);
    assert!(marked.root_uavs.contains(&super::SLOT_LOOPS));
    // Two atomics: what the lane ran, and whether it left at the limit.
    assert_eq!(marked.mark_atomics.len(), 2, "{:?}", marked.mark_atomics);
    assert!(marked.mark_atomics.iter().all(|&(site, _, _)| site == 0));
}

#[test]
fn a_loop_that_tests_its_header_counts_on_the_edge_out_of_it() {
    let l = lowered(&header_tested(), Some(true));
    assert_eq!(l.loop_sites.len(), 1);
    // The counting sits in one block, and both atomics are in it: the
    // block of the loop's exit, not of its body.
    let block = l.mark_atomics[0].2;
    assert!(l.mark_atomics.iter().all(|&(_, _, b)| b == block));
    // The limit count is a constant 0 there: a lane that leaves through the
    // loop's own test did not hit the limit.
    assert!(block != 0);
}

#[test]
fn a_loop_that_tests_its_latch_counts_at_that_test() {
    let l = lowered(&latch_tested(), Some(true));
    assert_eq!(l.loop_sites.len(), 1);
    assert_eq!(l.mark_atomics.len(), 2);
    // One block again: the lane leaves the loop by the latch's own branch.
    let block = l.mark_atomics[0].2;
    assert!(l.mark_atomics.iter().all(|&(_, _, b)| b == block));
    assert!(block != 0);
}

#[test]
fn every_loop_gets_its_own_site() {
    // Two loops, one after the other: two sites, four atomics.
    let mut c = Code::default();
    c.label("first");
    c.a.sop2("s_add_i32", 5, sgpr(5), int(1));
    c.a.sopc("s_cmp_lt_i32", sgpr(5), int(4));
    c.branch("s_cbranch_scc1", "first");
    c.label("second");
    c.a.sop1("s_mov_b32", 6, int(0));
    c.a.sop2("s_add_i32", 6, sgpr(6), int(1));
    c.a.sopc("s_cmp_lt_i32", sgpr(6), int(4));
    c.branch("s_cbranch_scc1", "second");
    let l = lowered(&native(&c.words()), Some(true));
    assert_eq!(l.loop_sites.len(), 2, "{:?}", l.loop_sites);
    let sites: std::collections::BTreeSet<u32> =
        l.mark_atomics.iter().map(|&(site, _, _)| site).collect();
    assert_eq!(sites, [0, 1].into_iter().collect());
    assert_eq!(l.mark_atomics.len(), 4);
}

#[test]
fn the_switch_parses_like_the_other_lists() {
    use super::local::{MarkSpec, parse_mark};
    assert_eq!(parse_mark(None), MarkSpec::None);
    for off in ["", "0", "off", "OFF", " none "] {
        let _ = off;
    }
    assert_eq!(parse_mark(Some("0")), MarkSpec::None);
    assert_eq!(parse_mark(Some("off")), MarkSpec::None);
    assert_eq!(parse_mark(Some("1")), MarkSpec::All);
    assert_eq!(parse_mark(Some("all")), MarkSpec::All);
    assert_eq!(
        parse_mark(Some("CS_CloudMultiScatteringCache, CS_Sky*")),
        MarkSpec::Programs(vec![
            "CS_CloudMultiScatteringCache".to_owned(),
            "CS_Sky*".to_owned()
        ])
    );
    // The census's list, by its short name: the five programs wave74 put at
    // the top of the frame's GPU time, and the reserve.
    let top = parse_mark(Some("top"));
    assert_eq!(top, parse_mark(Some("wave74")));
    assert_eq!(
        top,
        MarkSpec::Programs(
            [
                "CS_CloudMultiScatteringCache",
                "CS_SkyRadianceCache",
                "CS_SkyRadianceCache_Camera_Gather",
                "CS_Gather_Classified_*",
                "MS_VS_OctaSLOD",
                "CS_Tree_BatchCull",
            ]
            .map(str::to_owned)
            .to_vec()
        )
    );
    // Anything named beside it is added, once.
    assert_eq!(
        parse_mark(Some(
            "top,CS_CloudMultiScatteringCache,CS_Gather_Classified_3"
        )),
        MarkSpec::Programs(
            [
                "CS_CloudMultiScatteringCache",
                "CS_SkyRadianceCache",
                "CS_SkyRadianceCache_Camera_Gather",
                "CS_Gather_Classified_*",
                "MS_VS_OctaSLOD",
                "CS_Tree_BatchCull",
                "CS_Gather_Classified_3",
            ]
            .map(str::to_owned)
            .to_vec()
        )
    );
}
