//! The lamp seen from afar: its two beams in the haze, and the light about the lantern.

use tairix_spirv::write::{Real, Shader, Slot};
use tairix_spirv::{Admitted, BuildError};

use super::sky::looked;
use super::{seen_at, spread, vertices, View, BURNING, WARM};

/// The steps along a beam, each a pair of corners.
pub(crate) const STEPS: u8 = 44;

/// How far a beam is seen, and how wide it is at the lens and what it spreads.
const FAR: f32 = 2_600.0;
const WIDE: f32 = 0.75;
const SPREADS: f32 = 0.021;

/// A beam's strip, turned to face the eye.
pub(super) fn vertex() -> Result<Admitted, BuildError> {
    let mut stage = vertices();
    let index = stage.vertex_index();
    let which = stage.instance_index();
    let position = stage.position();
    let place: Slot<Real, 4> = stage.output(0);
    stage.main(|s| {
        let view = s.pushed::<View>();
        let (index, which) = (s.read(index), s.read(which));
        let side = (index & 1).to_real() * 2.0 - 1.0;
        let step = (index >> 1).to_real() * (1.0 / f32::from(STEPS - 1));
        // Closer together near the lamp, where all of it changes most.
        let along = step * step * step * FAR + 0.9;
        let way = which.to_real() * -2.0 + 1.0;
        let dir = s.vec3(view.beam().x() * way, -0.004, view.beam().y() * way);
        let middle = s.reals(BURNING) + dir * along;
        let sight = middle - view.eye();
        let aside = dir.cross(sight);
        let aside = aside * (aside.dot(aside) + 1e-3).inverse_root();
        let wide = along * SPREADS + WIDE;
        s.write(
            position,
            seen_at(view, middle + aside * (side * wide * 2.0)),
        );
        // Haze throws most of a beam on, a little of it aside and least of it back.
        let far = sight.length();
        let on = sight.dot(dir) / far * -1.0;
        let thrown = (1.62 - on * 1.25).max(0.02);
        let thrown = thrown.inverse_root() * thrown.inverse_root() * thrown.inverse_root();
        // More of the haze lies along a line of sight nearly down the beam.
        let through = (1.0 - on * on).max(0.004).inverse_root();
        let strength = thrown * through.min(7.0) * (along * -0.0011).exp2();
        s.write(place, s.vec3(side, wide, strength).with(along));
    })
}

/// The haze a beam lights.
pub(super) fn fragment() -> Result<Admitted, BuildError> {
    let mut stage = Shader::fragment().pushed::<View>();
    let pixel = stage.place();
    let place: Slot<Real, 4> = stage.input(0);
    let colour = stage.output(0);
    stage.main(|s| {
        let view = s.pushed::<View>();
        let at = s.read(place);
        let aside = at.x() * 2.0;
        let core = (aside * aside * -1.9).exp2();
        let edge = (1.0 - at.x() * at.x()).max(0.0);
        let light = core * edge * at.z() / at.y() * 0.30;
        // Too faint to move what it is added to a whole step, it moves some of it one.
        let light = light * (spread(s.read(pixel), view) * 0.6 + 0.7);
        let seen = s.reals(WARM) * (light * view.beam().z());
        s.write(colour, seen.with(0.0));
    })
}

/// The square of light about the lamp.
pub(super) fn flare_vertex() -> Result<Admitted, BuildError> {
    let mut stage = vertices();
    let index = stage.vertex_index();
    let position = stage.position();
    let place: Slot<Real, 3> = stage.output(0);
    stage.main(|s| {
        let view = s.pushed::<View>();
        let index = s.read(index);
        let x = (index & 1).to_real() * 2.0 - 1.0;
        let y = (index >> 1).to_real() * 2.0 - 1.0;
        let sight = s.reals(BURNING) - view.eye();
        let far = sight.length();
        let [_, across, down] = looked(s, view);
        let across = across * across.dot(across).inverse_root();
        let down = down * down.dot(down).inverse_root();
        // A beam that comes by the eye dazzles it.
        let [bx, bz] = [view.beam().x(), view.beam().y()];
        let toward = (sight.x() * bx + sight.z() * bz) / far;
        let square = toward * toward;
        let dazzle = square * square;
        let dazzle = dazzle * dazzle * dazzle * dazzle;
        let dazzle = dazzle * dazzle * dazzle * dazzle * dazzle * dazzle;
        let wide = (dazzle * 0.11 + 0.035) * far + 1.4;
        // A little nearer than the lantern, whose own bars would cut it.
        let middle = s.reals(BURNING) - sight * (3.0 / far);
        s.write(
            position,
            seen_at(view, middle + (across * x + down * y) * wide),
        );
        s.write(place, s.vec3(x, y, (dazzle * 9.0 + 0.55) * view.beam().z()));
    })
}

/// That light.
pub(super) fn flare() -> Result<Admitted, BuildError> {
    let mut stage = Shader::fragment();
    let place: Slot<Real, 3> = stage.input(0);
    let colour = stage.output(0);
    stage.main(|s| {
        let at = s.read(place);
        let off = at.xy();
        let square = off.dot(off);
        let edge = (1.0 - square).max(0.0);
        let halo = edge * edge * edge * 0.10 + edge * 0.05 / (square * 90.0 + 0.6);
        // A lens's own streak, level across.
        let streak = (off.y() * off.y() * -900.0).exp2() * edge * edge * edge * 0.13;
        let seen = s.reals(WARM) * (halo * at.z()) + s.reals([0.9, 0.8, 0.7]) * (streak * at.z());
        s.write(colour, seen.with(0.0));
    })
}
