use super::{cube_face, cube_texel, layer, levels, texel_index, wrap, Levels};
use crate::sampler::AddressMode;

#[test]
fn each_address_mode_wraps_as_its_table_says() {
    // Indices -6 to 9 over four texels.
    let table: [(AddressMode, [Option<u32>; 16]); 5] = [
        (
            AddressMode::Repeat,
            [2, 3, 0, 1, 2, 3, 0, 1, 2, 3, 0, 1, 2, 3, 0, 1].map(Some),
        ),
        (
            AddressMode::MirroredRepeat,
            [2, 3, 3, 2, 1, 0, 0, 1, 2, 3, 3, 2, 1, 0, 0, 1].map(Some),
        ),
        (
            AddressMode::ClampToEdge,
            [0, 0, 0, 0, 0, 0, 0, 1, 2, 3, 3, 3, 3, 3, 3, 3].map(Some),
        ),
        (
            AddressMode::MirrorClampToEdge,
            [3, 3, 3, 2, 1, 0, 0, 1, 2, 3, 3, 3, 3, 3, 3, 3].map(Some),
        ),
        (
            AddressMode::ClampToBorder,
            [
                None,
                None,
                None,
                None,
                None,
                None,
                Some(0),
                Some(1),
                Some(2),
                Some(3),
                None,
                None,
                None,
                None,
                None,
                None,
            ],
        ),
    ];
    for (mode, expected) in table {
        for (i, want) in (-6..).zip(expected) {
            assert_eq!(wrap(i, 4, mode), want, "{mode:?} at {i}");
        }
    }
}

#[test]
fn a_coordinate_falls_in_the_texel_below_it_and_a_wild_one_is_held() {
    assert_eq!(texel_index(2.999), 2);
    assert_eq!(texel_index(-0.25), -1);
    assert_eq!(texel_index(1.0e30), i64::MAX / 4);
    assert_eq!(texel_index(-1.0e30), i64::MIN / 4);
    assert_eq!(texel_index(f64::NAN), 0);
}

#[test]
fn a_layer_rounds_to_even_and_is_held_to_the_layers() {
    assert_eq!(layer(0.5, 4), 0);
    assert_eq!(layer(1.5, 4), 2);
    assert_eq!(layer(2.5, 4), 2);
    assert_eq!(layer(9.0, 4), 3);
    assert_eq!(layer(-3.0, 4), 0);
    assert_eq!(layer(f64::NAN, 4), 0);
    assert_eq!(layer(5.0, 0), 0, "no layers reads the first");
}

#[test]
fn a_level_of_detail_reads_the_nearest_level_or_blends_two() {
    assert_eq!(levels(-2.0, 4, false), Levels::One(0));
    assert_eq!(levels(0.5, 4, false), Levels::One(0), "a tie goes finer");
    assert_eq!(levels(0.501, 4, false), Levels::One(1));
    assert_eq!(levels(9.0, 4, false), Levels::One(3));
    assert_eq!(
        levels(1.25, 4, true),
        Levels::Two {
            low: 1,
            high: 2,
            toward: 0.25
        }
    );
    assert_eq!(
        levels(3.7, 4, true),
        Levels::Two {
            low: 3,
            high: 3,
            toward: 0.0
        },
        "the last level blends with itself"
    );
    assert_eq!(
        levels(0.75, 1, true),
        Levels::One(0),
        "one level blends none"
    );
}

#[test]
fn each_axis_meets_its_face_at_the_centre_and_a_face_runs_as_its_table_says() {
    let axes = [
        [1.0, 0.0, 0.0],
        [-1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, -1.0, 0.0],
        [0.0, 0.0, 1.0],
        [0.0, 0.0, -1.0],
    ];
    for (face, [x, y, z]) in (0..).zip(axes) {
        assert_eq!(cube_face(x, y, z), (face, 0.5, 0.5), "face {face}");
    }
    // +X: s runs toward -z and t toward -y.
    assert_eq!(cube_face(2.0, 1.0, 1.0), (0, 0.25, 0.25));
    // -Y: s runs toward +x and t toward -z.
    assert_eq!(cube_face(0.5, -1.0, 0.5), (3, 0.75, 0.25));
    // A tie goes to the earlier axis.
    assert_eq!(cube_face(1.0, 1.0, 1.0).0, 0);
    assert_eq!(cube_face(0.0, -1.0, 1.0).0, 3);
}

#[test]
fn a_texel_past_an_edge_lies_on_the_face_beside_at_its_edge() {
    let side = 4;
    // One past +X's right edge, toward -z, is -Z's first column.
    assert_eq!(cube_texel(0, 4, 1, side), (5, 0, 1));
    // One above +Y's top edge, toward -z, is -Z's top row, mirrored.
    assert_eq!(cube_texel(2, 1, -1, side), (5, 2, 0));
    // Within the face, a texel is itself.
    assert_eq!(cube_texel(3, 2, 3, side), (3, 2, 3));
    for face in 0..6 {
        for along in 0..i64::from(side) {
            for (i, j) in [(-1, along), (4, along), (along, -1), (along, 4)] {
                let (beside, x, y) = cube_texel(face, i, j, side);
                assert_ne!(beside, face, "face {face} at ({i}, {j})");
                assert!(
                    x == 0 || y == 0 || x == side - 1 || y == side - 1,
                    "face {face} at ({i}, {j}) lands inside face {beside}: ({x}, {y})"
                );
            }
        }
    }
}
