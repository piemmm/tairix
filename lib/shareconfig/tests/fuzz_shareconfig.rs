//! Deterministic fuzz harness for the shares document parser.
//!
//! `smbd` reads `shares.conf` to decide what a remote client reaches, so its
//! bytes are untrusted input there. Three invariants are driven:
//!
//! * [`tairix_shareconfig::SharesConfig::parse`] never panics, whatever text
//!   it is fed;
//! * a document that parses renders to text that parses back to an equal
//!   document, and renders again to the same text;
//! * a [`tairix_shareconfig::SharesDraft`] either refuses, or commits a
//!   document within the bound that parses back as itself, so no sequence of
//!   writer edits stores a document the next reader would refuse.
//!
//! A plain `cargo test` runs the fixed [`SMOKE_ITERATIONS`] sweep;
//! `cargo xtask fuzz` exports `TAIRIX_FUZZ_BUDGET_SECS` to extend it.

use tairix_fuzzseed::Prng;
use tairix_shareconfig::{ShareKey, SharesConfig, SharesDraft, MAX_CONFIG_LEN};

/// Fixed-iteration sweep run once by a plain `cargo test` (no budget set).
const SMOKE_ITERATIONS: u64 = 20_000;

/// Largest noise fed straight to the parser.
const MAX_NOISE: usize = 2048;

/// The format's own alphabet, so mutations reach past the first checks.
const ALPHABET: &[u8] = b"share.nmepathusrgoupthrs0123456789 /UersStoag-%#23AF\n rwonee\xc3\xa9";

/// Share ids an edit draws from: a few, so edits collide on one share.
const IDS: &[&str] = &["photos", "code", "a", "x-1", "Bad", ""];

/// Values an edit draws from: valid and invalid names, paths and accesses,
/// escapes, edge white space and the empty value that clears.
const VALUES: &[&str] = &[
    "Family Photos",
    "family photos",
    " C# 100% ",
    "IPC$",
    "a/b",
    "/Users/alice/Pictures",
    "/Storage/Backup/C# notes ",
    "/System/Kernel",
    "/Users",
    "/Users/../x",
    "rw",
    "ro",
    "none",
    "RW",
    "",
];

/// Real documents built through the public draft, so the harness holds no
/// second copy of the format.
fn templates() -> Vec<String> {
    let mut draft = SharesConfig::default().edit();
    let settings = [
        ("photos", ShareKey::Name, "Family Photos"),
        ("photos", ShareKey::Path, "/Users/alice/Pictures"),
        ("photos", ShareKey::User(1001), "ro"),
        ("photos", ShareKey::Group(100), "rw"),
        ("photos", ShareKey::Others, "none"),
        ("code", ShareKey::Name, " C# 100% "),
        ("code", ShareKey::Path, "/Storage/Backup/C# notes "),
    ];
    for (id, key, value) in settings {
        draft.set(id, key, value).expect("fixture values are valid");
    }
    let full = draft.commit().expect("fixture document holds together");
    vec![full.render(), SharesConfig::default().render()]
}

/// Parse `text`; a document that parses must render and read back as itself.
fn exercise(text: &str) {
    let Ok(config) = SharesConfig::parse(text) else {
        return;
    };
    let rendered = config.render();
    let reparsed = SharesConfig::parse(&rendered).expect("a render parses back");
    assert_eq!(reparsed, config, "the render reads back as the document");
    assert_eq!(reparsed.render(), rendered, "the render is canonical");
}

/// Apply one random edit to `draft`. A refusal is an expected outcome; what
/// matters is that it leaves the draft committable.
fn edit_draft(rng: &mut Prng, draft: &mut SharesDraft) {
    let id = *rng.pick(IDS);
    let account = u32::try_from(rng.below(4)).expect("a small id fits");
    let key = *rng.pick(&[
        ShareKey::Name,
        ShareKey::Path,
        ShareKey::User(1000 + account),
        ShareKey::Group(100 + account),
        ShareKey::Others,
    ]);
    if rng.below(4) == 0 {
        draft.unset(id, key);
        return;
    }
    let _ = draft.apply(id, key, rng.pick(VALUES));
}

#[test]
fn drafted_documents_commit_whole_or_refuse() {
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    let corpus = templates();
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "drafted_documents_commit_whole_or_refuse",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let mut iteration: u64 = 0;
    loop {
        let base = SharesConfig::parse(rng.pick(&corpus)).expect("a template parses");
        let mut draft = base.edit();
        for _ in 0..rng.at_most(12) {
            edit_draft(&mut rng, &mut draft);
        }
        if let Ok(config) = draft.commit() {
            let rendered = config.render();
            assert!(
                rendered.len() <= MAX_CONFIG_LEN,
                "a committed document exceeds the bound"
            );
            assert_eq!(
                SharesConfig::parse(&rendered).expect("a committed document parses back"),
                config,
                "a committed document reads back as itself"
            );
        }
        iteration += 1;
        if !tairix_fuzzseed::within_budget(deadline) && iteration >= SMOKE_ITERATIONS {
            break;
        }
    }
}

#[test]
fn parsing_any_shares_document_never_panics_and_round_trips() {
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    let corpus = templates();
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "parsing_any_shares_document_never_panics_and_round_trips",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let mut iteration: u64 = 0;
    loop {
        let template = rng.pick(&corpus);
        let mut mutated = template.clone().into_bytes();
        for _ in 0..rng.at_most(8) {
            if mutated.is_empty() {
                break;
            }
            let at = rng.below(mutated.len());
            mutated[at] = *rng.pick(ALPHABET);
        }
        if let Ok(text) = core::str::from_utf8(&mutated) {
            exercise(text);
        }
        if let Some(prefix) = template.get(..rng.at_most(template.len())) {
            exercise(prefix);
        }
        let noise: Vec<u8> = (0..rng.at_most(MAX_NOISE))
            .map(|_| *rng.pick(ALPHABET))
            .collect();
        if let Ok(text) = core::str::from_utf8(&noise) {
            exercise(text);
        }
        iteration += 1;
        if !tairix_fuzzseed::within_budget(deadline) && iteration >= SMOKE_ITERATIONS {
            break;
        }
    }
}
