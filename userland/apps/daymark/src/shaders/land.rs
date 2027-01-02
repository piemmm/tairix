//! The land: patches of a square grid laid over its height, finer the nearer they lie, and
//! what it is made of.

use tairix_spirv::write::{Code, Flat, Layers, Real, Slot, F, V3};
use tairix_spirv::{Admitted, BuildError};

use super::switch::{CLOSE, MIRRORED, NIGHT, SUNK, VARIED};
use super::{
    air, bound, fragments, from_light, grain_beside, lamp_on, level_at, on_land, past_land,
    pixel_wide, seen_or, single, sky_on, spared, through, vertices, View, HIGHEST, LOWEST,
};
use crate::grain::{Of, TEXEL};
use crate::mesh::{PATCH, REACH};
use crate::turf;

/// Where a vertex's place in its patch is read, and its patch: its corner, its side and
/// how many halvings coarser than the finest it is.
pub(crate) const PLACE: u32 = 0;
pub(crate) const LAID: u32 = 1;

/// One over the metres a square of turf or sand covers across and away, small and large:
/// what is seen from low down is drawn out away from the eye.
const LOOSE: [f32; 2] = [1.0 / 2.6, 1.0 / 3.6];
const TUSSOCKS: [f32; 2] = [1.0 / 21.0, 1.0 / 47.0];

/// The metres a square of rock covers, near and far.
const STONES: [f32; 2] = [4.3, 17.0];

/// How far under the land what hides the rest of the scene is drawn: clear of its depths at
/// any distance, and little of what stands on it is between.
const SINKS: f32 = 0.12;

/// The land's vertices.
pub(super) fn vertex() -> Result<Admitted, BuildError> {
    let mut stage = vertices();
    let mirrored = stage.switch(MIRRORED);
    let sunk = stage.switch(SUNK);
    let place: Slot<Real, 2> = stage.input(PLACE);
    let laid: Slot<Real, 4> = stage.input(LAID);
    let position = stage.position();
    let at: Slot<Real, 4> = stage.output(0);
    let hazed: Slot<Real, 4> = stage.output(1);
    let looked: Slot<Real, 2> = stage.output(2);
    let seen: Slot<Real, 3> = stage.output(3);
    let heights = stage.texture::<Flat>(bound::HEIGHTS);
    let dome = stage.texture::<Flat>(bound::DOME).by_halves();
    stage.main(|s| {
        let view = s.pushed::<View>();
        let (place, laid) = (s.read(place), s.read(laid));
        let (corner, side, coarser) = (laid.xy(), laid.z(), laid.w());
        let first = corner + place * side;
        let away = (first - view.eye().xz()).with(view.above());
        // It turns into the next coarser grid by the farthest it is drawn at.
        let turning = (away.length() / (side * REACH) * 4.0 - 2.8).held();
        let odd = (place * (0.5 * PATCH)).fract() * (2.0 / PATCH);
        let ground = first - odd * (side * turning);
        let height = s
            .sample_level(heights, on_land(s, ground), coarser + turning)
            .x();
        let lowest = s.on(sunk).either(single(LOWEST) - SINKS, single(LOWEST));
        let height = height * single(HIGHEST - LOWEST) + lowest;
        let world = s.vec3(ground.x(), height, ground.y());
        s.write(position, seen_or(s, view, s.on(mirrored), world));
        let sight = world - view.eye();
        let far = sight.length();
        // What lies among the blades that are drawn lies in their shade.
        let among = 1.0 - far.eased(9.0, turf::REACH);
        s.write(at, world.with(among));
        s.write(hazed, air(s, dome, sight));
        // Turf lets a low sun through its blades toward whoever looks into it.
        let against = (sight.dot(view.toward()) / far.max(0.1)).max(0.0);
        s.write(looked, s.vec2(against * against, far * pixel_wide(view)));
        s.write(seen, from_light(s, view, world));
    })
}

/// The land's surface.
pub(super) fn fragment() -> Result<Admitted, BuildError> {
    let mut stage = fragments();
    let mirrored = stage.switch(MIRRORED);
    let varied = stage.switch(VARIED);
    let close = stage.switch(CLOSE);
    let night = stage.switch(NIGHT);
    let at: Slot<Real, 4> = stage.input(0);
    let hazed: Slot<Real, 4> = stage.input(1);
    let looked: Slot<Real, 2> = stage.input(2);
    let seen: Slot<Real, 3> = stage.input(3);
    let colour = stage.output(0);
    let ground = stage.texture::<Flat>(bound::GROUND).by_halves();
    let cover = stage.texture::<Flat>(bound::COVER).by_halves();
    let grain = stage.texture::<Layers>(bound::GRAIN).by_halves();
    let lit = stage.texture::<Flat>(bound::LIT).by_halves();
    let cast = stage.depths(bound::CAST);
    stage.main(|s| {
        let view = s.pushed::<View>();
        let (at, among) = {
            let at = s.read(at);
            (at.xyz(), at.w())
        };
        let (against, wide) = {
            let looked = s.read(looked);
            (looked.x(), looked.y())
        };
        let on = on_land(s, at.xz());
        let ground = s.sample(ground, on);
        let level = ground.xyz() * 2.0 - 1.0;
        let open = ground.w();
        let cover = s.sample(cover, on);
        let hue = cover.w();

        // The grain from above, large and small, the wind having laid it along the slope.
        let loose = s.var(s.reals([0.5; 4]));
        let lain = s.vec2(at.x() + at.z() * 0.22, at.z() - at.x() * 0.22);
        s.when(!s.on(mirrored), || {
            let kind = s.on(varied).either(
                cover
                    .y()
                    .above(0.5)
                    .either(Of::Sand.layer(), Of::Turf.layer()),
                Of::Turf.layer(),
            );
            let small = s.sample(grain, (lain * s.reals(LOOSE)).with(kind));
            let large = s.sample(grain, (lain * s.reals(TUSSOCKS)).with(Of::Turf.layer()));
            // The large of it is turf's alone, its light more than its lie.
            let turf = s.on(varied).either(1.0 - cover.y(), 1.0);
            let more = (large - 0.5) * s.reals([0.14, 0.14, 0.85, 0.5]);
            loose.set((small + more * turf).held());
        });
        let loose = loose.get();
        let lie = s.on(varied).either(0.72 - cover.y() * 0.36, 0.72);
        let tilt = loose.xy() * (2.0 * lie) - lie;
        let facing = s.var(level + s.vec3(tilt.x(), 0.0, tilt.y()));
        let hollow = s.var(loose.w());
        let made = s.var(grass_colour(s, hue, loose.z()) * (1.0 - among * 0.45));
        // How much of it is turf.
        let green = s.var(s.real(1.0));

        s.when(s.on(varied), || {
            let (rock, sand, path) = (cover.x(), cover.y(), cover.z());
            // Wet where the waves have been.
            let damp = 1.0 - at.y().eased(0.25, 1.1);
            let shore =
                s.reals([0.79, 0.62, 0.43]) * ((loose.z() * 0.34 + 0.80) * (1.0 - damp * 0.40));
            let worn = s.reals([0.52, 0.42, 0.28]) * (loose.z() * 0.8 + 0.55);
            made.set(made.get().mix(shore, sand).mix(worn, path * 0.85));
            green.set(1.0 - sand);
            // Rock is seen from beside it, by two grains neither of which is seen to come
            // round again.
            s.when(rock.above(0.14), || {
                let (stone, lean) = (s.var(s.reals([0.5; 4])), s.var(s.reals([0.0; 3])));
                s.when(!s.on(mirrored), || {
                    let [near, far] = STONES.map(|each| {
                        let texel = each * TEXEL;
                        let of = (Of::Rock.layer(), 1.0 / each);
                        grain_beside(s, grain, (at, level), of, Some(level_at(wide, texel)))
                    });
                    stone.set(near.0 * 0.42 + far.0 * 0.58);
                    lean.set(near.1 * 0.56 + far.1 * 0.94);
                });
                let (stone, lean) = (stone.get(), lean.get());
                let noise = (loose.w() - 0.5) * -0.8 - 0.34 + (stone.w() - 0.5) * 0.7;
                let bare = (rock * 1.7 + noise).held();
                facing.set(level.mix(facing.get(), 1.0 - bare) + lean * bare);
                hollow.set(hollow.get().mix(stone.w(), bare));
                let stone = rock_colour(s, at.y(), stone.z(), hue) * 0.72;
                made.set(made.get().mix(stone, bare));
                green.set(green.get() * (1.0 - bare));
            });
        });

        let facing = facing.get().unit();
        let sun = facing.dot(view.toward()).max(0.0);
        let let_by = against * green.get() * loose.z() * 0.55;
        let sun = (sun + let_by) * past_land(view, s.sample_level(lit, on, 0.0));
        let light = view.light() * (sun * spared(s, (view, cast, close), s.read(seen)))
            + sky_on(view, facing) * (open * (hollow.get() * 0.6 + 0.55))
            + lamp_on(s, (view, night), (at, facing), 0.15);
        let seen = through(s.read(hazed), made.get() * light);
        s.write(colour, seen.with(1.0));
    })
}

/// Turf's colour: dark between the blades and gold at their tips, the drier the more so.
pub(super) fn grass_colour<'c>(s: Code<'c>, hue: F<'c>, light: F<'c>) -> V3<'c> {
    let deep = s.reals([0.020, 0.036, 0.008]);
    let lush = s.reals([0.118, 0.182, 0.030]);
    let dry = s.reals([0.285, 0.262, 0.068]);
    let tips = lush.mix(dry, (hue * 1.25 - 0.18).held());
    deep.mix(tips, (light * 1.35 - 0.12).held())
}

/// The rock's: black in its cracks and pale on its slabs, a dark band where the tide
/// reaches and ochre weed over it.
pub(super) fn rock_colour<'c>(s: Code<'c>, height: F<'c>, light: F<'c>, hue: F<'c>) -> V3<'c> {
    let crack = s.reals([0.018, 0.018, 0.021]);
    let slab = s
        .reals([0.375, 0.362, 0.350])
        .mix(s.reals([0.405, 0.345, 0.275]), hue);
    let dry = crack.mix(slab, (light * light * 0.75 + light * 0.72 - 0.05).held());
    let weedy = (1.0 - (height - 0.95).abs() * 1.05).held() * (light * 1.6).held();
    let dry = dry.mix(s.reals([0.255, 0.128, 0.028]), weedy * 0.8);
    let reached = 1.0 - (height + hue * 0.4).eased(0.25, 0.75);
    dry * (1.0 - reached * 0.78)
}
