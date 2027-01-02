//! The gulls: wheeling about the tower and the cliffs by day, gliding and now and then
//! beating their wings.

use core::f32::consts::TAU;

use tairix_spirv::write::{Flat, Real, Slot, F};
use tairix_spirv::{Admitted, BuildError};

use super::{air, bound, seen_at, single, sky_on, through, vertices, View};

/// How many there are, and the corners of each: a body, and two joints to either wing.
pub(super) const COUNT: u32 = 30;
pub(super) const CORNERS: u32 = 18;

/// A number from nought to one for bird `which`, another for each `salt`.
fn drawn(which: F<'_>, salt: f32) -> F<'_> {
    ((which + 1.0) * salt).fract()
}

/// A gull's corners.
pub(super) fn vertex() -> Result<Admitted, BuildError> {
    let mut stage = vertices();
    let index = stage.vertex_index();
    let which = stage.instance_index();
    let position = stage.position();
    let shown: Slot<Real, 3> = stage.output(0);
    let dome = stage.texture::<Flat>(bound::DOME).by_halves();
    stage.main(|s| {
        let view = s.pushed::<View>();
        let (index, which) = (s.read(index), s.read(which).to_real());
        // It wheels about a place of its own, a whole number of times by the time the sea
        // comes round.
        let far = drawn(which, 0.754_877_7) * 42.0 + 13.0;
        let turns = (190.0 / far).floor() + 1.0;
        let turns = turns * drawn(which, 0.317_23).below(0.5).either(1.0, -1.0);
        let along = view.seconds() * (1.0 / single(crate::sea::PERIOD));
        let round = (along * turns + drawn(which, 0.569_840_3)) * TAU;
        let (sin, cos) = (round.sin(), round.cos());
        let about_x = drawn(which, 0.438_579) * 190.0 - 96.0;
        let about_z = drawn(which, 0.618_034) * -70.0 - 392.0;
        let high = drawn(which, 0.287_9) * 34.0 + 30.0 + (round * 2.0).sin() * 2.5;
        let middle = s.vec3(about_x + cos * far, high, about_z + sin * far);
        let way = turns.above(0.0).either(1.0, -1.0);
        let ahead = s.vec3(sin * way * -1.0, 0.0, cos * way);
        let out = s.vec3(cos, 0.0, sin);
        // Leant into its turn.
        let side = (out + s.reals([0.0, 0.42, 0.0])).unit();
        let up = side.cross(ahead) * way;

        // Which corner: nought to five the body, then each wing's six.
        let beats = ((drawn(which, 0.71) + 2.2) * single(crate::sea::PERIOD)).floor();
        let beat = (along * beats * TAU + which).sin();
        let bout = (along * (12.0 * TAU) + which * 2.4).sin().eased(0.1, 0.6);
        let raised = beat * bout * 0.62 + 0.16;
        let body = index.below(s.whole(6));
        let left = index.below(s.whole(12));
        let of = body.either(
            index.to_real(),
            left.either((index - 6).to_real(), (index - 12).to_real()),
        );
        let is = |at: f32| (of - at).abs().below(0.5);
        // The body: beak, tail and either flank, two triangles.
        let along = is(0.0).either(0.62, is(2.0).or(is(4.0)).either(-0.50, 0.02));
        let flank = is(1.0).or(is(3.0)).either(0.10, is(5.0).either(-0.10, 0.0));
        // A wing: the root's two corners, the wrist's and the tip.
        let root = is(0.0).or(is(1.0));
        let tip = is(5.0);
        let span = root.either(0.05, tip.either(1.42, 0.74));
        let chord = is(0.0).either(
            0.20,
            is(1.0).either(
                -0.16,
                tip.either(-0.20, is(2.0).or(is(3.0)).either(0.23, -0.10)),
            ),
        );
        let risen = root.either(0.0, tip.either(raised * 1.15 - 0.10, raised * 0.72));
        let hand = left.either(1.0, -1.0);
        let across = body.either(flank, span * hand);
        let ahead_by = body.either(along, chord);
        let up_by = body.either(0.0, risen);
        // By night they are at roost.
        let about = 1.0 - view.beam().z().eased(0.0, 0.35);
        let at = middle + (side * across + ahead * ahead_by + up * up_by) * (about * 0.72);
        s.write(position, seen_at(view, at));
        // White, grey along the wing and black at its tip.
        let out = body.either(0.9, span * 0.7);
        let made = s.reals([0.80, 0.80, 0.79]) * (1.0 - out.eased(0.80, 0.95) * 0.92);
        // Feathers let as much through from above as they throw back.
        let facing = (up + side * (hand * raised * -0.5)).unit();
        let sun = facing.dot(view.toward());
        let sun = sun.max(0.0) + (sun * -0.45).max(0.0);
        let lit = view.light() * sun + sky_on(view, facing);
        s.write(shown, through(air(s, dome, at - view.eye()), made * lit));
    })
}
