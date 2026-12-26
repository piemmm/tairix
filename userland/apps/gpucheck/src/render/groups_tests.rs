//! What a draw's stages show and make together held to the rules alone: every
//! thing asked is so, and each draw's fragments make what all it covers do.

use super::*;
use crate::render::rules::{covered, found, ground, hold, index, CENTRE};
use crate::render::small::UNMEASURED;
use crate::tests::expected;

/// The things a stage is asked of any subgroup, a bit of its word each, and
/// those one reading its quads is asked beside them.
const ASKED: u32 = 19;
const ASKED_OF_QUADS: u32 = 3;

/// Every one of `asked` things so.
const fn so(asked: u32) -> u32 {
    (1 << asked) - 1
}

/// What each point shows, in its draw's row.
fn pointed() -> Vec<[u32; 4]> {
    let mut shown = ground();
    for draw in 0..u32::try_from(SHADED.len()).expect("few") {
        for (column, vertex) in (0u16..).zip(shaded(draw)) {
            let row = u16::try_from(2 * draw).expect("a row");
            shown[index(SIDE, (2 * column, row))] = [so(ASKED), vertex, draw, 1];
        }
    }
    shown
}

/// What each fragment shows, and what each draw's make together.
fn totalled() -> (Vec<[u32; 4]>, Vec<[u32; 4]>) {
    let (mut shown, mut made) = (ground(), alloc::vec![[0; 4]; usize::from(TOTALLED).pow(2)]);
    for (draw, (quads, instances)) in (0u32..).zip(drawn()) {
        let asked = ASKED + if quads { ASKED_OF_QUADS } else { 0 };
        for pixel in instances
            .iter()
            .flat_map(|instance| covered(SIDE, instance.rect, CENTRE))
        {
            let at = index(SIDE, pixel);
            assert_eq!(shown[at], UNMEASURED, "drawn into once");
            let own = u32::try_from(at + 1).expect("a pixel");
            shown[at] = [so(asked), own, draw, 1];
            let [count, sum, odd, most] = &mut made[draw as usize];
            (*count, *sum) = (*count + 1, *sum + own);
            (*odd, *most) = (*odd ^ own, own.max(*most));
        }
    }
    (shown, made)
}

#[test]
fn what_a_draw_s_stages_compute_together_is_so_of_all_they_shade() {
    let pictures = expected().render.expect("drawn").pictures;
    let (shown, made) = totalled();
    for (name, texels) in [(VERTICES, pointed()), (FRAGMENTS, shown), (TOTALS, made)] {
        hold(
            found(&pictures, Subject::Named(name)),
            bytes_of(texels.as_flattened()),
        );
    }
}

/// The draws leave quads whole and in part, and batches of every device's width
/// too, so each lane beside what is shaded lies in some of them.
#[test]
fn the_draws_leave_lanes_beside_what_they_shade() {
    let mut parts = [0u32; 5];
    for (_, instances) in drawn() {
        for instance in instances {
            let pixels = covered(SIDE, instance.rect, CENTRE);
            let mut quads: Vec<(u16, u16)> = pixels.iter().map(|&(x, y)| (x / 2, y / 2)).collect();
            quads.sort_unstable();
            for quad in quads.chunk_by(|a, b| a == b) {
                parts[quad.len()] += 1;
            }
        }
    }
    // A rectangle covers one of a quad's pixels, two or all.
    assert!([1, 2, 4].iter().all(|&held| parts[held] > 0), "{parts:?}");
    for width in [4, 8, 16, 32, 64] {
        assert!(SHADED.iter().any(|count| count % width != 0), "{width}");
    }
    assert!(SHADED.contains(&16) && SHADED.iter().any(|&count| count > 16));
}
