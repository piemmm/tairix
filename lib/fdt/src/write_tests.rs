//! The writer's blobs read back through the crate's own reader, and every way
//! a tree can be refused.

use alloc::vec::Vec;

use super::{FdtWriteError, FdtWriter};
use crate::Fdt;

fn be(blob: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(blob[at..at + 4].try_into().expect("a word"))
}

/// A root holding a fragment and a second node, sharing property names.
fn overlay_like() -> FdtWriter {
    let mut tree = FdtWriter::new();
    tree.begin_node("");
    tree.prop_strs("compatible", &["vendor,board", "vendor,soc"]);
    tree.begin_node("fragment@0");
    tree.prop_u32("target", 0xFFFF_FFFF);
    tree.begin_node("__overlay__");
    tree.prop_strs("compatible", &["vendor,part"]);
    tree.prop_cells("dmas", &[0xFFFF_FFFF, 1]);
    tree.prop_str("status", "okay");
    tree.end_node();
    tree.end_node();
    tree.end_node();
    tree
}

#[test]
fn a_written_tree_reads_back_as_it_was_written() {
    let blob = overlay_like().finish().expect("well formed");
    let fdt = Fdt::new(&blob).expect("a valid blob");
    let fragment = fdt
        .nodes()
        .filter_map(Result::ok)
        .find(|node| node.name() == b"fragment@0")
        .expect("the fragment");
    assert_eq!(
        fragment.property("target").map(|p| p.value().to_vec()),
        Some(0xFFFF_FFFFu32.to_be_bytes().to_vec())
    );
    let overlay = fdt
        .nodes()
        .filter_map(Result::ok)
        .find(|node| node.name() == b"__overlay__")
        .expect("the overlay");
    assert!(overlay.is_compatible(b"vendor,part"));
    let dmas: Vec<u8> = [0xFFFF_FFFFu32, 1]
        .iter()
        .flat_map(|c| c.to_be_bytes())
        .collect();
    assert_eq!(
        overlay.property("dmas").map(|p| p.value().to_vec()),
        Some(dmas)
    );
    assert_eq!(
        overlay.property("status").map(|p| p.value().to_vec()),
        Some(b"okay\0".to_vec())
    );
}

#[test]
fn the_header_points_at_an_empty_reservation_map_and_names_are_stored_once() {
    let blob = overlay_like().finish().expect("well formed");
    assert_eq!(be(&blob, 0), 0xd00d_feed);
    assert_eq!(be(&blob, 4) as usize, blob.len(), "the total size");
    let reservations = be(&blob, 16) as usize;
    assert_eq!(reservations % 8, 0, "eight-aligned");
    assert!(blob[reservations..reservations + 16]
        .iter()
        .all(|&b| b == 0));
    assert_eq!(be(&blob, 20), 17, "the version");
    assert_eq!(be(&blob, 24), 16, "readable as 16");
    let strings_at = be(&blob, 12) as usize;
    let strings = &blob[strings_at..strings_at + be(&blob, 32) as usize];
    let compatible = strings
        .split(|&b| b == 0)
        .filter(|name| *name == b"compatible")
        .count();
    assert_eq!(compatible, 1, "two compatibles, one name");
    assert_eq!(be(&blob, 8) as usize % 4, 0, "the structure four-aligned");
}

#[test]
fn a_tree_that_does_not_nest_into_one_root_is_refused() {
    let mut open = FdtWriter::new();
    open.begin_node("");
    assert_eq!(open.finish(), Err(FdtWriteError::Unbalanced));

    let mut extra_close = FdtWriter::new();
    extra_close.begin_node("");
    extra_close.end_node();
    extra_close.end_node();
    assert_eq!(extra_close.finish(), Err(FdtWriteError::Unbalanced));

    let mut two_roots = FdtWriter::new();
    for _ in 0..2 {
        two_roots.begin_node("");
        two_roots.end_node();
    }
    assert_eq!(two_roots.finish(), Err(FdtWriteError::Unbalanced));

    let mut loose = FdtWriter::new();
    loose.prop_u32("orphan", 1);
    loose.begin_node("");
    loose.end_node();
    assert_eq!(loose.finish(), Err(FdtWriteError::Unbalanced));

    assert_eq!(
        FdtWriter::new().finish(),
        Err(FdtWriteError::Unbalanced),
        "no root"
    );
}

#[test]
fn a_name_or_string_holding_a_nul_or_an_empty_property_name_is_refused() {
    for build in [
        |tree: &mut FdtWriter| tree.begin_node("a\0b"),
        |tree: &mut FdtWriter| tree.prop_u32("", 1),
        |tree: &mut FdtWriter| tree.prop_u32("a\0b", 1),
        |tree: &mut FdtWriter| tree.prop_strs("list", &["fine", "not\0fine"]),
    ] {
        let mut tree = FdtWriter::new();
        tree.begin_node("");
        build(&mut tree);
        if tree.depth == 2 {
            tree.end_node();
        }
        tree.end_node();
        assert_eq!(tree.finish(), Err(FdtWriteError::BadName));
    }
}

/// Each node's name and depth with its properties, in document order.
type Contents = Vec<(Vec<u8>, u32, Vec<(Vec<u8>, Vec<u8>)>)>;

fn contents(blob: &[u8]) -> Contents {
    let tree = Fdt::new(blob).expect("a valid blob");
    tree.nodes()
        .map(|node| {
            let node = node.expect("a node");
            let properties = node.properties().map(|property| {
                let property = property.expect("a property");
                (property.name().to_vec(), property.value().to_vec())
            });
            (node.name().to_vec(), node.depth(), properties.collect())
        })
        .collect()
}

/// What firmware adds to a node is the first of its properties, and nothing
/// else of the tree changes: not its other nodes, the memory it reserves or
/// the CPU it names as booted.
#[test]
fn a_property_added_to_a_node_leaves_the_rest_of_the_tree_as_it_was() {
    const RESERVED: [u64; 4] = [0, 0x1000, 0, 0];
    let reservations: Vec<u8> = RESERVED.iter().flat_map(|w| w.to_be_bytes()).collect();
    let mut tree = overlay_like();
    tree.token(super::FDT_END);
    let blob = tree.assemble(&reservations, 3);
    let before = contents(&blob);

    let fdt = Fdt::new(&blob).expect("a valid blob");
    let at = before
        .iter()
        .position(|(name, ..)| name == b"fragment@0")
        .expect("the fragment");
    let node = fdt.nodes().nth(at).expect("it").expect("a node");
    for (name, value) in [("rng-seed", &[7u8; 5][..]), ("compatible", b"known\0")] {
        let added = fdt
            .with_property(&node, name, value)
            .expect("room for one more");
        let mut expected = before.clone();
        expected[at]
            .2
            .insert(0, (name.as_bytes().to_vec(), value.to_vec()));
        assert_eq!(contents(&added), expected);
        assert_eq!(super::reservations(&added), Ok(&reservations[..]));
        assert_eq!(be(&added, 28), 3, "the booted CPU");
        assert_eq!(be(&added, 4) as usize, added.len(), "the total size");
        let new_name = if name == "compatible" {
            0
        } else {
            name.len() + 1
        };
        assert_eq!(be(&added, 32) as usize, be(&blob, 32) as usize + new_name);
    }
}

#[test]
fn a_property_no_tree_can_hold_and_a_tree_or_node_it_cannot_go_on_are_refused() {
    let blob = overlay_like().finish().expect("well formed");
    let root = |blob: &[u8], name: &str| {
        let tree = Fdt::new(blob).expect("a valid blob");
        let root = tree.nodes().next().expect("a root").expect("a node");
        tree.with_property(&root, name, b"").map(|_| ())
    };
    assert_eq!(root(&blob, "fine"), Ok(()));
    for name in ["", "a\0b"] {
        assert_eq!(root(&blob, name), Err(FdtWriteError::BadName));
    }
    let cut_short = u32::try_from(blob.len() - 8).expect("a small tree");
    for at in [cut_short, u32::MAX] {
        let mut endless = blob.clone();
        endless[16..20].copy_from_slice(&at.to_be_bytes());
        assert_eq!(root(&endless, "fine"), Err(FdtWriteError::Malformed));
    }
    let twin = blob.clone();
    let [tree, other] = [&blob, &twin].map(|blob| Fdt::new(blob).expect("a valid blob"));
    let elsewhere = other.nodes().next().expect("a root").expect("a node");
    assert_eq!(
        tree.with_property(&elsewhere, "fine", b""),
        Err(FdtWriteError::Malformed)
    );
}
