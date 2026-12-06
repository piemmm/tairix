//! The Window Manager's recorded corpus: every scenario has its fixture and
//! every fixture its scenario, and every scenario replayed on a session with
//! the VDU drivers and the Window Manager leaves what genuine RISC OS 5 was
//! recorded leaving.

use std::path::Path;
use std::sync::LazyLock;

use tairix_riscos_filing::session::{modules_with, session, Setup, SLOT_BYTES};
use tairix_riscos_kernel::corpus::{check_group, differences, replay};
use tairix_riscos_kernel::module::Builtin;

/// FileSwitch's modules, the VDU drivers' and the Window Manager.
static MODULES: LazyLock<Vec<&'static Builtin>> =
    LazyLock::new(|| modules_with(&[&tairix_riscos_vdu::MODULES, &tairix_riscos_wimp::MODULES]));

fn read(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/corpus")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

#[test]
fn every_scenario_has_its_fixture_and_every_fixture_its_scenario() {
    check_group(&read("wimp.scenarios"), &read("wimp.fixtures"))
        .unwrap_or_else(|reason| panic!("{reason}"));
}

#[test]
fn every_scenario_replayed_with_the_window_manager_leaves_what_its_fixture_records() {
    let differ = differences(
        "wimp.scenarios",
        &read("wimp.scenarios"),
        &read("wimp.fixtures"),
        |scenario| {
            let mut s = session(&Setup {
                vdu: Some(tairix_riscos_vdu::DRIVERS),
                modules: &MODULES,
                bytes: SLOT_BYTES,
                keys: &[],
                disc: None,
            });
            replay(&mut s.kernel, scenario)
        },
    )
    .unwrap_or_else(|reason| panic!("{reason}"));
    assert!(
        differ.is_empty(),
        "{} lines differ from genuine RISC OS:\n{}",
        differ.len(),
        differ.join("\n")
    );
}
