//! The night's lights: the stars, turning about the pole, and the moon in its phase.

use tairix_spirv::write::{Real, Slot, V3};
use tairix_spirv::{Admitted, BuildError};

use super::sky::looked;
use super::{pixel_wide, single, vertices, View};

/// Where a star is read: the way to it and how bright it is, and its colour.
pub(crate) const WAY: u32 = 0;
pub(crate) const COLOUR: u32 = 1;

/// How far the sky turns about the pole each second.
const TURNING: f32 = 0.0085;

/// The corner of a square numbered `index`, each way from minus one to one.
fn corner<'c>(
    s: tairix_spirv::write::Code<'c>,
    index: tairix_spirv::write::I<'c>,
) -> tairix_spirv::write::V2<'c> {
    let x = (index & 1).to_real();
    let y = (index >> 1).to_real();
    s.vec2(x, y) * 2.0 - 1.0
}

/// The stars' squares.
pub(super) fn vertex() -> Result<Admitted, BuildError> {
    let mut stage = vertices();
    let index = stage.vertex_index();
    let way: Slot<Real, 4> = stage.input(WAY);
    let tint: Slot<Real, 4> = stage.input(COLOUR);
    let position = stage.position();
    let place: Slot<Real, 2> = stage.output(0);
    let light: Slot<Real, 3> = stage.output(1);
    stage.main(|s| {
        let view = s.pushed::<View>();
        let (index, way, tint) = (s.read(index), s.read(way), s.read(tint));
        let pole = s.reals(crate::stars::POLE.map(single));
        let angle = (view.seconds() - 80.0) * TURNING;
        let (sin, cos) = (angle.sin(), angle.cos());
        let dir = way.xyz();
        let dir = dir * cos + pole.cross(dir) * sin + pole * (pole.dot(dir) * (1.0 - cos));
        let [across, up, away, _] = view.clip();
        let at = across * dir.x() + up * dir.y() + away * dir.z();
        let corner = corner(s, index);
        let bright = way.w();
        let [_, wide, tall] = looked(s, view);
        let square = pixel_wide(view) * (bright.root() * 0.9 + 1.25);
        let off = s.vec2(
            corner.x() * square * wide.dot(wide).inverse_root(),
            corner.y() * square * tall.dot(tall).inverse_root(),
        );
        // At the farthest depth, which only what nothing covers holds.
        s.write(position, (at.xy() + off * at.w()).with(0.0).with(at.w()));
        s.write(place, corner);
        let low = dir.y().eased(0.0, 0.25);
        let winks = (view.seconds() * (tint.w() * 9.0 + 7.0) + tint.w() * 61.0).sin();
        let winks = winks * (1.0 - low * 0.7) * 0.35 + 0.9;
        let dark = view.beam().z();
        s.write(light, tint.xyz() * (bright * winks * low * dark * dark));
    })
}

/// One star: a bright middle fading away.
pub(super) fn fragment() -> Result<Admitted, BuildError> {
    let mut stage = tairix_spirv::write::Shader::fragment();
    let place: Slot<Real, 2> = stage.input(0);
    let light: Slot<Real, 3> = stage.flat(1);
    let colour = stage.output(0);
    stage.main(|s| {
        let at = s.read(place);
        let within = (1.0 - at.dot(at)).max(0.0);
        s.write(colour, (s.read(light) * (within * within)).with(0.0));
    })
}

/// The moon's square: the way to it and half how wide it is, then the way to the sun and how
/// bright it is, both read for each instance.
pub(super) fn moon_vertex() -> Result<Admitted, BuildError> {
    let mut stage = vertices();
    let index = stage.vertex_index();
    let way: Slot<Real, 4> = stage.input(WAY);
    let sun: Slot<Real, 4> = stage.input(COLOUR);
    let position = stage.position();
    let place: Slot<Real, 2> = stage.output(0);
    let from: Slot<Real, 4> = stage.output(1);
    stage.main(|s| {
        let view = s.pushed::<View>();
        let (index, way, sun) = (s.read(index), s.read(way), s.read(sun));
        let dir = way.xyz();
        let (across, up) = about(s, dir);
        let corner = corner(s, index);
        let at = dir + (across * corner.x() + up * corner.y()) * way.w();
        let [x, y, z, _] = view.clip();
        let at = x * at.x() + y * at.y() + z * at.z();
        s.write(position, at.xy().with(0.0).with(at.w()));
        s.write(place, corner);
        let sun_seen = s.vec3(
            sun.xyz().dot(across),
            sun.xyz().dot(up),
            -sun.xyz().dot(dir),
        );
        s.write(from, sun_seen.with(sun.w()));
    })
}

/// The ways level across and up from `dir`.
fn about<'c>(s: tairix_spirv::write::Code<'c>, dir: V3<'c>) -> (V3<'c>, V3<'c>) {
    let across = s.vec3(-dir.z(), 0.0, dir.x()).unit();
    (across, across.cross(dir))
}

/// The moon: a ball lit from where the sun is, its seas and craters on it.
pub(super) fn moon() -> Result<Admitted, BuildError> {
    let mut stage = tairix_spirv::write::Shader::fragment();
    let place: Slot<Real, 2> = stage.input(0);
    let from: Slot<Real, 4> = stage.flat(1);
    let colour = stage.output(0);
    stage.main(|s| {
        let (at, from) = (s.read(place), s.read(from));
        let square = at.dot(at);
        let within = 1.0 - square.eased(0.93, 1.0);
        let facing = at.with((1.0 - square).max(0.0).root());
        // The seas: a few great round hollows, run together.
        let sea = |x: f32, y: f32, wide: f32| {
            let off = at - s.reals([x, y]);
            1.0 - off.dot(off).eased(wide * 0.45, wide)
        };
        let seas = (sea(-0.35, 0.36, 0.13)
            + sea(0.22, 0.38, 0.08)
            + sea(0.44, 0.12, 0.09)
            + sea(-0.55, 0.0, 0.12)
            + sea(-0.18, -0.20, 0.10)
            + sea(0.60, 0.28, 0.02))
        .held();
        let made = s.reals([0.92, 0.90, 0.84]) * (1.0 - seas * 0.42);
        let lit = facing.dot(from.xyz()).max(0.0);
        // The dark of it is lit a little by the Earth.
        let seen = made * (lit.root() * 0.9 + 0.012) * from.w();
        s.write(colour, seen.with(within));
    })
}
