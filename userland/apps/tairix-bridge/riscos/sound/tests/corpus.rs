//! The sound crate's recorded corpus: every scenario has its fixture and every
//! fixture its scenario, and every scenario replayed on a session holding the
//! sound modules leaves what genuine RISC OS 5 was recorded leaving.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use tairix_riscos_kernel::corpus::{check_group, differences, replay, StillHost};
use tairix_riscos_kernel::memory::layout::RISC_OS_5;
use tairix_riscos_kernel::memory::policy::Ceiling;
use tairix_riscos_kernel::module::Builtin;
use tairix_riscos_kernel::os::{Config, Kernel, Model};

/// FileSwitch's modules and the sound system's.
static MODULES: LazyLock<Vec<&'static Builtin>> =
    LazyLock::new(|| tairix_riscos_filing::session::modules_with(&[&tairix_riscos_sound::MODULES]));

/// A session booted afresh with the sound modules.
fn kernel() -> Kernel {
    let config = Config {
        model: Model::RiscOs5 {
            layout: &RISC_OS_5,
            ceiling: Ceiling::derive(256 * 1024 * 1024),
        },
        memo_pages: 16,
        host: Box::new(StillHost),
        vdu: None,
        modules: &MODULES,
        zone: tairix_tz::Zone::UTC,
        desktop_font: tairix_riscos_kernel::desktop::DesktopFont::SHIPPED,
        desktop_screen: tairix_riscos_kernel::desktop::DesktopScreen::REFERENCE,
        pressure: &tairix_reclaim::pressure::Unpressured,
        log: &tairix_log::DiscardSink,
        cache_key: tairix_hash::HashSeed::UNKEYED,
        show: None,
        chips: None,
    };
    Kernel::new(config).expect("a kernel")
}

/// The corpus's groups: each scenarios file and its fixtures.
fn groups() -> Vec<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/corpus");
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
        .expect("the corpus")
        .map(|entry| entry.expect("an entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "scenarios"))
        .collect();
    paths.sort();
    paths
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

#[test]
fn every_scenario_has_its_fixture_and_every_fixture_its_scenario() {
    let paths = groups();
    assert!(!paths.is_empty(), "a corpus");
    for path in paths {
        check_group(&read(&path), &read(&path.with_extension("fixtures")))
            .unwrap_or_else(|reason| panic!("{}: {reason}", path.display()));
    }
}

#[test]
fn every_scenario_replayed_with_the_sound_modules_leaves_what_its_fixture_records() {
    let mut differ = Vec::new();
    for path in groups() {
        let group = path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let found = differences(
            &group,
            &read(&path),
            &read(&path.with_extension("fixtures")),
            |scenario| replay(&mut kernel(), scenario),
        )
        .unwrap_or_else(|reason| panic!("{reason}"));
        differ.extend(found);
    }
    assert!(
        differ.is_empty(),
        "{} lines differ from genuine RISC OS:\n{}",
        differ.len(),
        differ.join("\n")
    );
}
