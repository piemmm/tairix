//! The rocks: flat faces of broken stone, each with its own piece of the grain, turf creeping
//! over the tops of those that stand among it.

use tairix_spirv::write::{Flat, Layers, Real, Slot};
use tairix_spirv::{Admitted, BuildError};

use super::land::{grass_colour, rock_colour};
use super::solid::turned;
use super::switch::{BESIDE, CLOSE, MIRRORED, NIGHT};
use super::{
    air, bound, fragments, from_light, in_shadow, lamp_on, on_land, past_land, past_others,
    seen_or, single, sky_on, through, vertices, View,
};
use crate::crag::LEAST;
use crate::grain::Of;

/// Where a corner is read — its place and how open it lies, the way its face looks and how
/// far along the grain it is, and how far across — and where the rock lies and how it is
/// turned.
pub(crate) const AT: u32 = 0;
pub(crate) const LOOKS: u32 = 1;
pub(crate) const ACROSS: u32 = 2;
pub(crate) const LIES: u32 = 3;
pub(crate) const TURNED: u32 = 4;

/// A rock's corners.
pub(super) fn vertex() -> Result<Admitted, BuildError> {
    let mut stage = vertices();
    let mirrored = stage.switch(MIRRORED);
    let close = stage.switch(CLOSE);
    let at: Slot<Real, 4> = stage.input(AT);
    let looks: Slot<Real, 4> = stage.input(LOOKS);
    let across: Slot<Real, 1> = stage.input(ACROSS);
    let lies: Slot<Real, 4> = stage.input(LIES);
    let by: Slot<Real, 4> = stage.input(TURNED);
    let position = stage.position();
    let place: Slot<Real, 4> = stage.output(0);
    let faces: Slot<Real, 4> = stage.output(1);
    let on: Slot<Real, 4> = stage.output(2);
    let ways: [Slot<Real, 3>; 2] = [stage.output(3), stage.output(4)];
    let hazed: Slot<Real, 4> = stage.output(5);
    let seen: Slot<Real, 3> = stage.output(6);
    let lit = stage.texture::<Flat>(bound::LIT).by_halves();
    let dome = stage.texture::<Flat>(bound::DOME).by_halves();
    let cast = stage.depths(bound::CAST);
    stage.main(|s| {
        let view = s.pushed::<View>();
        let (at, looks, lies, by) = (s.read(at), s.read(looks), s.read(lies), s.read(by));
        let world = turned(at.xyz() * lies.w(), by) + lies.xyz();
        s.write(position, seen_or(s, view, s.on(mirrored), world));
        let facing = turned(looks.xyz(), by);
        // A step out from its own face, clear of the shadow it casts itself.
        let out = world.xz() + facing.xz() * 1.6;
        let when = s.sample_level(lit, on_land(s, out), 0.0);
        let from = from_light(s, view, world);
        let shone = s.var(past_land(view, when));
        // One too small to show where a shadow falls across it is in it by its corners.
        s.when(!s.on(close).or(s.on(mirrored)), || {
            shone.set(shone.get() * in_shadow(s, (view, cast), from));
        });
        s.write(place, world.with(shone.get()));
        s.write(faces, facing.with(at.w()));
        // The grain's own ways across the face.
        let along = s.vec3(0.55, 0.78, -0.30);
        let along = (along - facing * facing.dot(along)).unit();
        s.write(ways[0], along);
        s.write(ways[1], facing.cross(along));
        // Where it lies draws its hue and its own piece of the grain.
        let own = (lies.x() * 0.3713 + lies.z() * 0.6177).fract();
        let grain = s.vec2(looks.w(), s.read(across)) * lies.w() + s.vec2(own * 71.0, own * 37.0);
        // From nought where it is first drawn so fine, so nothing of it starts at once.
        let sight = world - view.eye();
        let large = lies.w() * sight.dot(sight).max(1e-4).inverse_root();
        let beside = ((large - single(LEAST[0])) * 6.0).held();
        s.write(on, grain.with(own).with(beside));
        s.write(hazed, air(s, dome, world - view.eye()));
        s.write(seen, from);
    })
}

/// The rocks as the light sees them: depths alone.
pub(super) fn cast() -> Result<Admitted, BuildError> {
    let mut stage = vertices();
    let at: Slot<Real, 4> = stage.input(AT);
    let lies: Slot<Real, 4> = stage.input(LIES);
    let by: Slot<Real, 4> = stage.input(TURNED);
    let position = stage.position();
    stage.main(|s| {
        let view = s.pushed::<View>();
        let (at, lies) = (s.read(at), s.read(lies));
        let world = turned(at.xyz() * lies.w(), s.read(by)) + lies.xyz();
        let seen = from_light(s, view, world);
        let near = (seen.z() * 0.5 + 0.5).min(1.0);
        s.write(position, seen.xy().with(near).with(1.0));
    })
}

/// A rock's faces.
pub(super) fn fragment() -> Result<Admitted, BuildError> {
    let mut stage = fragments();
    let close = stage.switch(CLOSE);
    let night = stage.switch(NIGHT);
    let beside = stage.switch(BESIDE);
    let place: Slot<Real, 4> = stage.input(0);
    let faces: Slot<Real, 4> = stage.input(1);
    let on: Slot<Real, 4> = stage.input(2);
    let ways: [Slot<Real, 3>; 2] = [stage.input(3), stage.input(4)];
    let hazed: Slot<Real, 4> = stage.input(5);
    let seen: Slot<Real, 3> = stage.input(6);
    let colour = stage.output(0);
    let grain = stage.texture::<Layers>(bound::GRAIN).by_halves();
    let cast = stage.depths(bound::CAST);
    stage.main(|s| {
        let view = s.pushed::<View>();
        let (place, faces, on) = (s.read(place), s.read(faces), s.read(on));
        let (at, open) = (place.xyz(), faces.w());

        // Large and small, so neither is seen to come round again.
        let (rock, stone) = (Of::Rock.layer(), Of::Stone.layer());
        let large = s.var(s.sample(grain, (on.xy() * (1.0 / 7.0)).with(rock)));
        // Beside the eye what looks like ledges from afar would be ledges a hand wide.
        s.when(s.on(beside), || {
            let face = s.sample(grain, (on.xy() * (1.0 / 5.1)).with(stone));
            large.set(large.get().mix(face, on.w()));
        });
        let large = large.get();
        let small = s.sample(grain, (on.xy() * (1.0 / 1.7)).with(stone));
        let tone = large.z() * 0.62 + small.z() * 0.38;

        let [along, over] = ways.map(|way| s.read(way));
        // A texel's lie from a half either way: of the large by .62, of the small by .42.
        let (first, second) = (
            large.x() * 1.24 + small.x() * 0.84 - 1.04,
            large.y() * 1.24 + small.y() * 0.84 - 1.04,
        );
        let facing = (faces.xyz() + along * first + over * second).unit();

        let stone = rock_colour(s, at.y(), tone * 1.12, on.z());
        // Turf creeps over the tops of those that stand among it.
        let lain = (facing.y() + tone * 0.35 - 0.98) * 3.2 * (at.y() * 0.12 - 0.75).held();
        let turf = grass_colour(s, on.z() * 0.6 + 0.3, tone);
        let made = stone.mix(turf, lain.held());

        let sun = facing.dot(view.toward()).max(0.0) * place.w();
        let sun = past_others(s, (view, cast, close), (sun, s.read(seen)));
        let light = view.light() * sun
            + sky_on(view, facing) * (open * (tone * 0.7 + 0.5))
            + lamp_on(s, (view, night), (at, facing), 0.03);
        let seen = through(s.read(hazed), made * light);
        s.write(colour, seen.with(1.0));
    })
}
