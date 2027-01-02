//! Blades of grass near the eye, bending in the wind, and the flowers among them. Each is so
//! small that its corners are lit and not its face.

use tairix_spirv::write::{Code, Flat, Real, Slot, F, V2, V3};
use tairix_spirv::{Admitted, BuildError};

use super::land::grass_colour;
use super::switch::{CLOSE, NIGHT};
use super::{
    air, bound, from_light, lamp_on, on_land, past_land, pixel_wide, seen_at, single, sky_on,
    spared, through, vertices, View, HIGHEST, LOWEST,
};
use crate::turf::{REACH, TALLEST};

/// Where a blade's corner is read — where the blade stands in its square; its lean, its
/// height and how far off it is seen; the corner's own place on it, its hue and flower —
/// and where the square is laid, and which ways.
pub(crate) const STANDS: u32 = 0;
pub(crate) const GROWS: u32 = 1;
pub(crate) const LOOKS: u32 = 2;
pub(crate) const LAID: u32 = 3;
pub(crate) const WAYS: u32 = 4;

/// The metres across a blade is at its foot.
const WIDE: f32 = 0.0135;

/// The blades' corners.
pub(super) fn vertex() -> Result<Admitted, BuildError> {
    let mut stage = vertices();
    let close = stage.switch(CLOSE);
    let night = stage.switch(NIGHT);
    let stands: Slot<Real, 2> = stage.input(STANDS);
    let grows: Slot<Real, 4> = stage.input(GROWS);
    let looks: Slot<Real, 4> = stage.input(LOOKS);
    let laid: Slot<Real, 4> = stage.input(LAID);
    let ways: Slot<Real, 4> = stage.input(WAYS);
    let position = stage.position();
    let shown: Slot<Real, 3> = stage.output(0);
    let lit = stage.texture::<Flat>(bound::LIT).by_halves();
    let heights = stage.texture::<Flat>(bound::HEIGHTS);
    let cover = stage.texture::<Flat>(bound::COVER).by_halves();
    let dome = stage.texture::<Flat>(bound::DOME).by_halves();
    let cast = stage.depths(bound::CAST);
    stage.main(|s| {
        let view = s.pushed::<View>();
        let (stands, grows, looks) = (s.read(stands), s.read(grows), s.read(looks));
        let (laid, ways) = (s.read(laid), s.read(ways));
        let off = stands - 0.5;
        let root = laid.xy() + ways.xy() * off.x() + ways.zw() * off.y();
        let on = on_land(s, root);
        let ground =
            s.sample_level(heights, on, 0.0).x() * single(HIGHEST - LOWEST) + single(LOWEST);
        let covered = s.sample_level(cover, on, 0.0);
        let bald = covered.x() * 1.5 + covered.y() + covered.z() * 1.4;

        // It is gone where the ground is bare, and by the farthest it is drawn at.
        let foot = s.vec3(root.x(), ground, root.y());
        let depth = seen_at(view, foot).w();
        let kept = ((grows.w() * REACH - depth) * 0.45).held() * (1.72 - bald * 2.9).held();
        let tall = grows.z() * kept * single(TALLEST);
        let (up, side) = (looks.x(), looks.y() * 2.0 - 1.0);

        let gust = wind(root, view.seconds());
        let lean = (grows.xy() * 2.0 - 1.0) * 0.34 + s.reals([0.86, 0.5]) * gust;
        let bent = lean * (tall * up * up * 0.85);
        // Never thinner than a pixel, or it would come and go between them.
        let wide = (laid.w() * WIDE).max(depth * pixel_wide(view) * 0.55);
        let out = bent + view.side() * (side * wide);
        let high = ground + tall * up - 0.015;
        let world = s.vec3(root.x() + out.x(), high, root.y() + out.y());
        s.write(position, seen_at(view, world));

        let hue = covered.w() + (looks.z() - 0.5) * 0.45 + laid.z();
        let blade = grass_colour(s, hue, up * 0.62 + 0.30);
        let petalled = (looks.w() * 40.0).held() * (up * 4.0 - 2.4).held();
        let made = blade.mix(petal_colour(s, looks.w()), petalled);

        let sight = world - view.eye();
        // A blade is lit from either side, and glows with the sun behind it.
        let high = view.toward().y().max(0.0);
        let against = (sight.dot(view.toward()) * sight.dot(sight).inverse_root()).max(0.0);
        let shone = past_land(view, s.sample_level(lit, on, 0.0));
        let shone = shone * spared(s, (view, cast, close), from_light(s, view, world));
        let sun = (high * 0.70 + 0.34 + against * against * 0.95) * shone * (up * 0.75 + 0.25);
        let deep = up * 0.72 + 0.20;
        let facing = s.reals([0.0, 1.0, 0.0]);
        let light = view.light() * sun
            + (sky_on(view, facing) + lamp_on(s, (view, night), (world, facing), 0.3)) * deep;
        s.write(shown, through(air(s, dome, sight), made * light));
    })
}

/// How far the wind bends what stands at `place`: waves of it running over the ground.
fn wind<'c>(place: V2<'c>, seconds: F<'c>) -> F<'c> {
    // Whole turns by the time the sea comes round.
    let turn = core::f32::consts::TAU / single(crate::sea::PERIOD);
    let along = place.x() * 0.86 + place.y() * 0.5;
    let long = (along * -0.31 + seconds * (31.0 * turn) + place.y() * 0.07).sin();
    let short = (along * -1.45 + seconds * (74.0 * turn) + place.x() * 0.7).sin();
    long * 0.30 + short * 0.11 + 0.42
}

/// A flower's petals: thrift, daisies and trefoil.
fn petal_colour<'c>(s: Code<'c>, which: F<'c>) -> V3<'c> {
    let thrift = s.reals([0.62, 0.20, 0.36]);
    let daisy = s.reals([0.86, 0.84, 0.78]);
    let trefoil = s.reals([0.80, 0.52, 0.03]);
    let light = which.below(0.55).pick(thrift, daisy);
    which.below(0.82).pick(light, trefoil)
}
