//! The sky wherever nothing stands before it: its light, the sun and moon, and ice clouds
//! adrift.

use tairix_spirv::write::{Code, Flat, Real, Slot, Texture, F, V3};
use tairix_spirv::{Admitted, BuildError};

use super::{bound, fragments, pixel_wide, single, sky_seen, unbanded, vertices, View, ViewIn};
use crate::scene::CLOUDS;
use crate::sky::ICE;

/// One over the metres the ice clouds' picture covers across and away, and the texels of it
/// to a metre across.
const ACROSS: [f32; 2] = [single(1.0 / ICE.covers.0), single(1.0 / ICE.covers.1)];
#[allow(
    clippy::cast_precision_loss,
    reason = "a picture's side, which a double counts exactly"
)]
const TEXELS: f32 = single(CLOUDS.0 as f64 / ICE.covers.0);

/// The covering triangle's vertices.
pub(super) fn vertex() -> Result<Admitted, BuildError> {
    let mut stage = vertices();
    let index = stage.vertex_index();
    let position = stage.position();
    let looks: Slot<Real, 3> = stage.output(0);
    stage.main(|s| {
        let index = s.read(index);
        // Each side of the triangle is twice the view's, from one corner.
        let x = index.is(1).either(3.0, -1.0);
        let y = index.is(2).either(3.0, -1.0);
        s.write(position, s.vec2(x, y).with(0.0).with(1.0));
        let [ahead, across, down] = looked(s, s.pushed::<View>());
        s.write(looks, ahead + across * x + down * y);
    })
}

/// The way the middle of the view looks, and how much farther its right edge and its bottom
/// do, as the columns that take a place to where it is seen have them.
pub(super) fn looked<'c>(s: Code<'c>, view: ViewIn<'c>) -> [V3<'c>; 3] {
    let [x, y, z, _] = view.clip();
    let across = s.vec3(x.x(), y.x(), z.x());
    let down = s.vec3(x.y(), y.y(), z.y());
    [
        s.vec3(x.w(), y.w(), z.w()),
        across / across.dot(across),
        down / down.dot(down),
    ]
}

/// Its fragments.
pub(super) fn fragment() -> Result<Admitted, BuildError> {
    let mut stage = fragments();
    let place = stage.place();
    let looks: Slot<Real, 3> = stage.input(0);
    let colour = stage.output(0);
    let dome = stage.texture::<Flat>(bound::DOME).by_halves();
    let clouds = stage.texture::<Flat>(bound::CLOUDS).by_halves();
    stage.main(|s| {
        let view = s.pushed::<View>();
        let dir = s.read(looks).unit();
        let up = dir.y();
        // The sun's disc, and the light about it no table is fine enough to hold: the moon
        // has a picture of its own.
        let near = dir.dot(view.toward()).max(0.0);
        let day = 1.0 - view.beam().z();
        let disc = near.eased(0.999_93, 0.999_965) * day;
        let about = near.power(900.0) * 0.35 + near.power(60.0) * 0.05;
        let risen = up.eased(-0.002, 0.002);
        let sky = sky_seen(s, dome, dir) + view.light() * ((disc * 60.0 + about) * risen);

        let ice = ice(s, (view, clouds), dir) * up.eased(0.012, 0.06);
        let forward = near.power(6.0) * 0.9 + 0.62;
        let [even, _, above, _] = view.around();
        let lit = view.high() * forward + (even + above) * 0.35;
        let sky = sky.mix(lit, ice * 0.86);

        s.write(colour, unbanded(view, sky, s.read(place)).with(1.0));
    })
}

/// How much ice cloud there is the way `dir`: the wallpaper's own where it had them, and them
/// again to either side and behind, each time turned about.
fn ice<'c>(s: Code<'c>, (view, clouds): (ViewIn<'c>, Texture<Flat>), dir: V3<'c>) -> F<'c> {
    let far = single(ICE.high) / (dir.y().max(0.0) + single(ICE.round));
    let over = view.eye().xz() + dir.xz() * far;
    let (x, z) = (over.x(), over.y());
    let ahead = z.abs().above(x.abs());
    let off = ahead.either(z.abs(), x.abs() * 0.88);
    let (turned_x, turned_z) = (
        x * z.below(0.0).either(1.0, -0.8),
        z * x.below(0.0).either(1.15, -0.9),
    );
    let across = ahead.either(turned_x, turned_z);
    let on = s.vec2(across, off - single(ICE.from)) + view.drift();
    let on = on * s.reals(ACROSS) + s.reals([0.5, 0.0]);
    // Where one gives way to the next they jump, so how wide a pixel is there is told.
    let wide = far * pixel_wide(view) * 1.4;
    let level = (wide * TEXELS).log2().max(0.0);
    let ice = s.sample_level(clouds, on, level).x();
    // Each way's picture ends short of the next's.
    let least = x.abs().min(z.abs());
    let within = 1.0 - (least / x.abs().max(z.abs())).eased(0.66, 0.95);
    (ice * 1.25).min(1.0) * within
}
