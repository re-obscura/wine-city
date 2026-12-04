//! The loop marker on the host GPU: what a lane counted, read back from the
//! marker's root UAV (`super::shader::SLOT_LOOPS`). A loop that leaves
//! through its own test counts its iterations and no limit exit; a loop that
//! never meets its test counts the limit and one limit exit. Skipped without
//! a device, and on WARP as well as on the card.

use super::host::{Dispatch, Host, Root, View};
use super::loop_mark_tests::{header_tested, lowered, never_exits};
use super::{HostShader, HwStage};

/// The shader as the host binds it, with the marker's sites.
fn shader(native: &crate::native::NativeProgram) -> HostShader {
    let l = lowered(native, Some(true));
    assert!(!l.loop_sites.is_empty(), "the marker is on");
    HostShader {
        stage: HwStage::Cs,
        dxil: l.dxil,
        user_data: l.user_data,
        samplers: l.samplers,
        static_samplers: Vec::new(),
        root_cbvs: l.root_cbvs,
        root_srvs: l.root_srvs,
        table_cbv_srvs: l.table_cbv_srvs,
        batch_payload: false,
        root_uavs: l.root_uavs,
        loop_sites: l.loop_sites,
        root_indexed_views: Vec::new(),
        code_table: Vec::new(),
    }
}

/// Runs one thread of `shader` with `constants` in its user data and returns
/// the marker buffer's dwords (two per loop: iterations, limit exits), per
/// device that ran.
fn run(shader: &HostShader, constants: &[u32]) -> Vec<(&'static str, Vec<u32>)> {
    let mut out = Vec::new();
    let _one = super::valu_tests::ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for (label, warp) in [("hardware", false), ("warp", true)] {
        let host = match Host::new(warp) {
            Ok(host) => host,
            Err(e) => {
                eprintln!("no SM 6.6 {label} device ({e}); skipped");
                continue;
            }
        };
        let (root, pso) = match host.compute_pipeline(shader) {
            Ok(p) => p,
            Err(e) => panic!("{label}: compute_pipeline failed: {e}"),
        };
        // As many dwords as the root constants parameter declares (one at
        // least); the rest of `constants` is not there to be read.
        let mut user_data = vec![0u32; shader.user_data_dwords().max(1) as usize];
        for (n, slot) in user_data.iter_mut().enumerate() {
            *slot = constants.get(n).copied().unwrap_or(0);
        }
        // Root parameter 0 is the user data, parameter 1 the marker's UAV
        // (the only root view the shader declares).
        let words = host
            .dispatch(
                &root,
                &pso,
                &Dispatch {
                    roots: vec![(0, Root::Constants(user_data)), (1, Root::Uav(0))],
                    views: &[View::RawUav(8)],
                    samplers: &[],
                    groups: [1, 1, 1],
                },
            )
            .unwrap_or_else(|e| panic!("{label}: dispatch failed: {e}"));
        out.push((label, words[0].clone()));
    }
    out
}

#[test]
fn a_loop_that_leaves_through_its_own_test_counts_what_it_ran_and_no_limit() {
    let shader = shader(&header_tested());
    let ran = run(&shader, &[0, 0, 0, 0]);
    assert!(!ran.is_empty(), "no device ran the loop");
    for (label, words) in ran {
        assert_eq!(words[0], 8, "{label}: iterations");
        assert_eq!(
            words[1], 0,
            "{label}: a loop that exited early is not a limit exit"
        );
    }
}

#[test]
fn a_loop_that_never_meets_its_test_counts_the_limit() {
    let shader = shader(&never_exits());
    let ran = run(&shader, &[0x7fff_ffff, 0, 0, 0]);
    assert!(!ran.is_empty(), "no device ran the loop");
    // A compute loop's limit (`lower`'s `count_iteration`): the default one
    // unless the diagnostics switch names another.
    let limit = match super::loop_limit() {
        super::DEFAULT_LOOP_LIMIT => 1 << 12,
        named => named,
    };
    for (label, words) in ran {
        assert_eq!(words[0], limit, "{label}: iterations");
        assert_eq!(words[1], 1, "{label}: one lane left at the limit");
    }
}
