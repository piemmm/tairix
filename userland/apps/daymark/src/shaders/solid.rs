//! What is built and strewn: the tower in its paint, the boulders, and the shadow the tower
//! casts.

use tairix_spirv::write::{Flat, Layers, Real, Slot, V3, V4};
use tairix_spirv::{Admitted, BuildError};

use super::switch::{CLOSE, MIRRORED, NIGHT};
use super::{
    air, bound, fragments, from_light, grain_beside, lamp_on, past_others, seen_at, seen_or,
    sky_on, sky_seen, through, unbanded, vertices, View, WARM,
};
use crate::grain::Of;

/// Where a corner is read — its place and its own light, the way it faces and how rough it
/// is, and its colour — and where the shape stands and how it is turned.
pub(crate) const AT: u32 = 0;
pub(crate) const FACING: u32 = 1;
pub(crate) const COLOUR: u32 = 2;
pub(crate) const STANDS: u32 = 3;
pub(crate) const TURNED: u32 = 4;

/// `of` turned by the rotation `by`.
pub(super) fn turned<'c>(of: V3<'c>, by: V4<'c>) -> V3<'c> {
    let twice = by.xyz().cross(of) * 2.0;
    of + twice * by.w() + by.xyz().cross(twice)
}

/// A shape's corners.
pub(super) fn vertex() -> Result<Admitted, BuildError> {
    let mut stage = vertices();
    let mirrored = stage.switch(MIRRORED);
    let at: Slot<Real, 4> = stage.input(AT);
    let facing: Slot<Real, 4> = stage.input(FACING);
    let colour: Slot<Real, 4> = stage.input(COLOUR);
    let stands: Slot<Real, 4> = stage.input(STANDS);
    let by: Slot<Real, 4> = stage.input(TURNED);
    let position = stage.position();
    let place: Slot<Real, 4> = stage.output(0);
    let faces: Slot<Real, 4> = stage.output(1);
    let painted: Slot<Real, 4> = stage.output(2);
    let hazed: Slot<Real, 4> = stage.output(3);
    let seen: Slot<Real, 3> = stage.output(4);
    let dome = stage.texture::<Flat>(bound::DOME).by_halves();
    stage.main(|s| {
        let view = s.pushed::<View>();
        let (at, facing) = (s.read(at), s.read(facing));
        let (stands, by) = (s.read(stands), s.read(by));
        let world = turned(at.xyz() * stands.w(), by) + stands.xyz();
        s.write(position, seen_or(s, view, s.on(mirrored), world));
        s.write(place, world.with(at.w()));
        s.write(faces, turned(facing.xyz(), by).with(facing.w()));
        s.write(painted, s.read(colour));
        s.write(hazed, air(s, dome, world - view.eye()));
        s.write(seen, from_light(s, view, world));
    })
}

/// The tower as the light sees it: depths alone.
pub(super) fn cast() -> Result<Admitted, BuildError> {
    let mut stage = vertices();
    let at: Slot<Real, 4> = stage.input(AT);
    let stands: Slot<Real, 4> = stage.input(STANDS);
    let position = stage.position();
    stage.main(|s| {
        let view = s.pushed::<View>();
        let world = s.read(at).xyz() + s.read(stands).xyz();
        let seen = from_light(s, view, world);
        let near = (seen.z() * 0.5 + 0.5).min(1.0);
        s.write(position, seen.xy().with(near).with(1.0));
    })
}

/// The tower's paint, its panes, and what shines behind them.
pub(super) fn painted() -> Result<Admitted, BuildError> {
    let mut stage = fragments();
    let close = stage.switch(CLOSE);
    let night = stage.switch(NIGHT);
    let pixel = stage.place();
    let place: Slot<Real, 4> = stage.input(0);
    let faces: Slot<Real, 4> = stage.input(1);
    let painted: Slot<Real, 4> = stage.input(2);
    let hazed: Slot<Real, 4> = stage.input(3);
    let seen: Slot<Real, 3> = stage.input(4);
    let colour = stage.output(0);
    let grain = stage.texture::<Layers>(bound::GRAIN).by_halves();
    let dome = stage.texture::<Flat>(bound::DOME).by_halves();
    let cast = stage.depths(bound::CAST);
    stage.main(|s| {
        let view = s.pushed::<View>();
        let (place, faces, painted) = (s.read(place), s.read(faces), s.read(painted));
        let at = place.xyz();
        let rough = faces.w();
        let facing = faces.xyz().unit();
        let of = (Of::Limewash.layer(), 0.30);
        let (wash, tilt) = grain_beside(s, grain, (at, facing), of, None);
        let facing = (facing + tilt * (rough * 0.8)).unit();
        let sight = (at - view.eye()).unit();
        let made = painted.xyz() * ((wash.z() - 0.5) * rough * 0.75 + 1.0);
        // Rust and rain have run down from the gallery.
        let stain = (wash.w() * 1.4 - 0.35).held() * (at.y() * 0.06 - 2.55).held() * rough;
        let made = made * (1.0 - stain * s.reals([0.10, 0.22, 0.34]));

        // It stands over all the land about it, so nothing there shades it.
        let sun = facing.dot(view.toward()).max(0.0);
        let sun = past_others(s, (view, cast, close), (sun, s.read(seen)));
        let shade = facing.y() * 0.12 + 0.86;
        let lit = view.light() * sun
            + sky_on(view, facing) * shade
            + lamp_on(s, (view, night), (at, facing), 0.0);
        // Glass and gloss throw back the sky.
        let toward_eye = (-sight.dot(facing)).held();
        let bare = 1.0 - toward_eye;
        let glossy = (bare * bare * bare * 0.7 + 0.05) * (1.0 - rough);
        let back = sky_seen(s, dome, sight.reflected(facing));
        let seen = s.var(made * lit * (1.0 - glossy) + back * glossy);
        s.when(s.on(night), || {
            let shines = place.w() * place.w() * view.beam().z();
            seen.set(seen.get() + s.reals(WARM) * (shines * 46.0));
        });
        let seen = through(s.read(hazed), seen.get());
        s.write(colour, unbanded(view, seen, s.read(pixel)).with(1.0));
    })
}

/// The far coast's corners, each as it is seen: its own colours, blue with the air between.
pub(super) fn far_vertex() -> Result<Admitted, BuildError> {
    let mut stage = vertices();
    let at: Slot<Real, 4> = stage.input(AT);
    let facing: Slot<Real, 4> = stage.input(FACING);
    let painted: Slot<Real, 4> = stage.input(COLOUR);
    let position = stage.position();
    let shown: Slot<Real, 3> = stage.output(0);
    let dome = stage.texture::<Flat>(bound::DOME).by_halves();
    stage.main(|s| {
        let view = s.pushed::<View>();
        let (at, facing) = (s.read(at).xyz(), s.read(facing).xyz());
        s.write(position, seen_at(view, at));
        let sun = facing.dot(view.toward()).max(0.0);
        let lit = view.light() * sun + sky_on(view, facing);
        let hazed = air(s, dome, at - view.eye());
        s.write(shown, through(hazed, s.read(painted).xyz() * lit));
    })
}
