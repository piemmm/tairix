//! Every identity is a well-formed `compatible` a match key holds, and no two
//! parts share one.

extern crate std;

use std::collections::BTreeSet;

use tairix_abi::HwMatchKey;

use super::{bcm2711, pc};

fn every_identity() -> impl Iterator<Item = &'static [u8]> {
    [bcm2711::ALL, pc::ALL].into_iter().flatten().copied()
}

#[test]
fn every_identity_names_a_maker_and_a_model() {
    for identity in every_identity() {
        let text = core::str::from_utf8(identity).expect("an identity is text");
        let (maker, model) = text.split_once(',').expect("an identity names its maker");
        assert!(!maker.is_empty() && !model.is_empty(), "{text}");
        assert!(
            text.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b",-".contains(&b)),
            "{text} is spelled as device trees spell a compatible"
        );
    }
}

#[test]
fn every_identity_fits_a_match_key() {
    for identity in every_identity() {
        assert!(HwMatchKey::compatible(identity).is_ok(), "{identity:?}");
    }
}

#[test]
fn no_two_parts_share_an_identity() {
    let mut seen = BTreeSet::new();
    for identity in every_identity() {
        assert!(seen.insert(identity), "{identity:?} is named twice");
    }
}
