//! The sea: rings about the eye lifted by its waves, and what is seen on and through them.

use core::f32::consts::PI;

use tairix_spirv::write::{Code, Flat, Layers, Real, Slot, Switch, Texture, Var, F, V2, V3, V4};
use tairix_spirv::{Admitted, BuildError};

use super::switch::{NIGHT, SHORE};
use super::{
    air, bound, fragments, lamp_on, on_land, past_land, pixel_wide, seen_at, single, sky_on,
    sky_seen, through, unbanded, vertices, View, ViewIn, HIGHEST, LOWEST,
};
use crate::grain::{Of, TEXEL};
use crate::sea::{LENGTHS, MOST, SQUARES};

/// Where a vertex is read: which way from the eye it lies, how far, and the doublings of a
/// metre between it and the next.
pub(crate) const RING: u32 = 0;
/// How far the eye has come since the frame before, and the share of the slopes too short to
/// be seen where a pixel is a metre wide; and how much more each doubling of that hides.
pub(crate) const COME: u32 = 1;
pub(crate) const HIDES: u32 = 2;

/// How deep the water is before its waves stand as they do at sea.
const DEEP: f32 = 5.0;

/// The metres a square of foam covers, and those a texel of what covers the land does.
const LACE: f64 = 5.5;
#[allow(
    clippy::cast_precision_loss,
    reason = "an image's side, which a double counts exactly"
)]
const GROUND: f64 = crate::land::SIDE / crate::scene::Fineness::SHOWN.land as f64;

/// How deep the water is, at the most and under any wave, that a swell breaks in.
const THIN: f32 = 2.6;

/// How rough the sea is at the least.
const SMOOTHEST: f32 = 0.0025;

/// How high the ground is at `place`, on the land's square.
fn ground<'c>(s: Code<'c>, heights: Texture<Flat>, on: V2<'c>) -> F<'c> {
    s.sample_level(heights, on, 0.0).x() * single(HIGHEST - LOWEST) + single(LOWEST)
}

/// How far the wash has run up the shore.
fn washed<'c>(place: V2<'c>, seconds: F<'c>) -> F<'c> {
    // Whole numbers of times round in the time the sea comes round in.
    let turn = 2.0 * PI / single(crate::sea::PERIOD);
    let late = (place.x() * 0.045 + place.y() * 0.071).sin() * 1.7;
    let slow = (seconds * (17.0 * turn) + late).sin();
    let quick = (seconds * (23.0 * turn) + place.x() * 0.11 - late).sin();
    slow * 0.13 + quick * 0.07
}

/// The sea's vertices.
pub(super) fn vertex() -> Result<Admitted, BuildError> {
    let mut stage = vertices();
    let ring: Slot<Real, 4> = stage.input(RING);
    let come: Slot<Real, 4> = stage.input(COME);
    let hides: Slot<Real, 1> = stage.input(HIDES);
    let position = stage.position();
    let at: Slot<Real, 4> = stage.output(0);
    let hazed: Slot<Real, 4> = stage.output(1);
    let stirs: Slot<Real, 4> = stage.output(2);
    let body: Slot<Real, 3> = stage.output(3);
    let heights = stage.texture::<Flat>(bound::HEIGHTS);
    let grain = stage.texture::<Layers>(bound::GRAIN).by_halves();
    let dome = stage.texture::<Flat>(bound::DOME).by_halves();
    let lit = stage.texture::<Flat>(bound::LIT).by_halves();
    let lifts = bound::LIFTS.map(|binding| stage.texture::<Flat>(binding).by_halves());
    stage.main(|s| {
        let view = s.pushed::<View>();
        let ring = s.read(ring);
        let place = view.eye().xz() + ring.xy() * ring.z();
        let on = on_land(s, place);
        let bed = ground(s, heights, on);
        let free = (-bed).eased(0.2, DEEP);
        let mut moved = s.reals([0.0; 3]);
        for (&square, length) in lifts.iter().zip(LENGTHS) {
            // Waves shorter than the rings are apart are left to the surface's shading.
            let level = ring.w() + single(tairix_util::mathf::log2(FINEST / length));
            let on = place * single(1.0 / length);
            moved += s.sample_level(square, on, level.max(0.0)).xyz();
        }
        let moved = moved * free;
        let wash = washed(place, view.seconds()) * (1.0 - (-bed).eased(0.4, 7.0));
        let surface = s.vec3(
            place.x() + moved.x(),
            moved.y() + wash,
            place.y() + moved.z(),
        );
        s.write(position, seen_at(view, surface));

        let sight = surface - view.eye();
        let shone = past_land(view, s.sample_level(lit, on, 0.0));
        s.write(at, s.vec3(place.x(), surface.y(), place.y()).with(shone));
        s.write(hazed, air(s, dome, sight));
        // The breeze comes in gusts, so one stretch is rougher than the next.
        let gust = s.sample_level(
            grain,
            (place * s.reals([1.0 / 640.0, 1.0 / 1_730.0])).with(Of::Turf.layer()),
            4.5,
        );
        let gust = gust.z() * 2.6 - 0.35;
        // A pixel sees all the waves it covers and all that pass it by in a frame, and of
        // those too small to be told apart no more than how rough they leave the sea: one
        // that stood still in each frame and somewhere else in the next would only flicker.
        let covers = sight.dot(sight) * pixel_wide(view) / view.eye().y().max(1.0) + 0.01;
        let (come, hidden) = {
            let come = s.read(come);
            (come.xyz(), come.w())
        };
        let passes = come.xz() - sight.xz() * (come.y() / sight.y().min(-1.0));
        let wide = (covers * covers + passes.dot(passes)).log2() * 0.5;
        let rough = (hidden + s.read(hides) * wide) * gust;
        s.write(
            stirs,
            s.vec3(gust, rough.clamp(SMOOTHEST, 0.045), free)
                .with(wide - covers.log2()),
        );
        // What light the water itself throws back, clear of anything beneath.
        let sun = view.light() * (shone * view.toward().y().max(0.0));
        let above = sky_on(view, s.reals([0.0, 1.0, 0.0]));
        s.write(
            body,
            s.reals([0.006, 0.050, 0.110]) * (sun * 0.55 + above * 0.9),
        );
    })
}

/// How far under still water the sea never lies, whatever its waves, and how far about the eye
/// anything is under it.
const UNDER: f32 = 1.5;
const ABOUT: f32 = 3_000.0;

/// A level floor the sea always covers: what the water hides is under it.
pub(super) fn floor() -> Result<Admitted, BuildError> {
    let mut stage = vertices();
    let index = stage.vertex_index();
    let position = stage.position();
    stage.main(|s| {
        let view = s.pushed::<View>();
        let index = s.read(index);
        let eye = view.eye();
        let x = index.is(1).either(3.0 * ABOUT, -ABOUT);
        let z = index.is(2).either(3.0 * ABOUT, -ABOUT);
        let place = s.vec3(eye.x() + x, s.real(-UNDER), eye.z() + z);
        s.write(position, seen_at(view, place));
    })
}

/// The texels a side the images that lift the sea are read as having: a level is where one of
/// its texels is as wide as the rings are apart.
const FINEST: f64 = 128.0;

/// The sea's surface.
pub(super) fn fragment() -> Result<Admitted, BuildError> {
    let mut stage = fragments();
    let shore = stage.switch(SHORE);
    let night = stage.switch(NIGHT);
    let pixel = stage.place();
    let at: Slot<Real, 4> = stage.input(0);
    let hazed: Slot<Real, 4> = stage.input(1);
    let stirs: Slot<Real, 4> = stage.input(2);
    let body: Slot<Real, 3> = stage.input(3);
    let colour = stage.output(0);
    let heights = stage.texture::<Flat>(bound::HEIGHTS);
    let cover = stage.texture::<Flat>(bound::COVER).by_halves();
    let grain = stage.texture::<Layers>(bound::GRAIN).by_halves();
    let dome = stage.texture::<Flat>(bound::DOME).by_halves();
    let mirror = stage.texture::<Flat>(bound::MIRROR).by_halves();
    let tilts: [Texture<Flat>; SQUARES] =
        bound::TILTS.map(|binding| stage.texture::<Flat>(binding).by_halves());
    stage.main(|s| {
        let view = s.pushed::<View>();
        let (at, sunlit) = {
            let at = s.read(at);
            (at.xyz(), at.w())
        };
        let stirs = s.read(stirs);
        // A pixel whose middle lies off its triangle is told what would be there.
        let (gust, rough) = (stirs.x(), stirs.y().max(SMOOTHEST));
        let from = at.xz();
        let sight = at - view.eye();
        let nearness = sight.dot(sight).inverse_root();
        let sight = sight * nearness;

        let [one, two, three] = [0, 1, 2].map(|which| {
            let on = from * single(1.0 / LENGTHS[which]);
            s.sample_biased(tilts[which], on, stirs.w())
        });
        // Each square's slopes reach as far one way as the other.
        let [first, second, third] = MOST.map(|most| most[0]);
        let large = one.xy() * first + two.xy() * (gust * second);
        let small = three.xy() * (gust * third);
        let free = stirs.z();
        let slope = s.on(shore).pick(
            large * (free * 0.85 + 0.15) + small * (free * 0.6 + 0.4),
            large + small,
        );
        let facing = s.vec3(-slope.x(), 1.0, -slope.y()).unit();

        let toward_eye = (-sight.dot(facing)).max(0.03);
        let bare = 1.0 - toward_eye;
        let square = bare * bare;
        let mirrored = square * square * bare * (1.0 - rough * 6.0) + 0.02;

        let back = sight + facing * (2.0 * toward_eye);
        let back = s.vec3(back.x(), back.y().abs() + 0.02, back.z());
        // What stands on the land, thrown back from about where it would be on still water.
        let still = s.read(pixel).xy() * view.over();
        // Aside, a mirror tipped by a wave throws the less the lower it is looked along.
        let aside = slope.x() * -sight.z() + slope.y() * sight.x();
        let along = slope.dot(sight.xz());
        let shaken = still + s.vec2(aside * toward_eye * 0.9, along * 0.22);
        let stands = s.sample(mirror, shaken);
        let sky = sky_seen(s, dome, back) * (1.0 - stands.w()) + stands.xyz();

        let glint = glint(view, (sight, toward_eye), (slope, rough));
        let glitter = view.light() * (sunlit * glint);

        // Lit through as a wave thins toward its crest.
        let crest = (at.y() * 0.7 + 0.15).held() * (one.z() * -1.0 + 0.25).held();
        let water = s.read(body) * (s.reals([0.40, 1.20, 0.46]) * crest + 1.0);
        let seen = s.var(water * (1.0 - mirrored) + sky * mirrored + glitter);
        let caught = s.var(mirrored * 0.30 + 0.02);

        let water = Water {
            at,
            sunlit,
            sight,
            nearness,
            slope,
            squares: [one, two, three],
            toward_eye,
            mirrored,
            colour: water,
        };
        let images = Beneath {
            heights,
            cover,
            grain,
        };
        s.when(s.on(shore), || {
            shoal(s, (view, night), &images, &water, (seen, caught));
        });
        let level = s.reals([0.0, 1.0, 0.0]);
        let lamp = lamp_on(s, (view, night), (at, level), 0.15);
        let seen = seen.get() + lamp * caught.get();
        let seen = through(s.read(hazed), seen);
        s.write(colour, unbanded(view, seen, s.read(pixel)).with(1.0));
    })
}

/// A pixel of the open sea, as what shows through it takes it.
struct Water<'c> {
    /// Where it lies, how much of the sun the land lets by to it, which way it is from the
    /// eye and one over how far.
    at: V3<'c>,
    sunlit: F<'c>,
    sight: V3<'c>,
    nearness: F<'c>,
    /// How it tilts, and what each square of waves holds there.
    slope: V2<'c>,
    squares: [V4<'c>; SQUARES],
    /// How square on to the eye it is, how much of the sky it throws back, and its colour
    /// where nothing lies beneath.
    toward_eye: F<'c>,
    mirrored: F<'c>,
    colour: V3<'c>,
}

/// What lies beneath the sea, and its foam.
struct Beneath {
    heights: Texture<Flat>,
    cover: Texture<Flat>,
    grain: Texture<Layers>,
}

/// What shows through `water` where it is shallow and the foam on it, added to what is `seen`
/// of it and how much of the lamp's light is `caught`.
fn shoal<'c>(
    s: Code<'c>,
    (view, night): (ViewIn<'c>, Switch),
    images: &Beneath,
    water: &Water<'c>,
    (seen, caught): (Var<'c, Real, 3>, Var<'c, Real, 1>),
) {
    let Water {
        at,
        sunlit,
        sight,
        nearness,
        slope,
        squares: [one, two, three],
        toward_eye,
        mirrored,
        colour: water,
    } = *water;
    let from = at.xz();
    let on = on_land(s, from);
    let bed = ground(s, images.heights, on);
    let deep = (at.y() - bed).max(0.0);
    // What lies deeper is left to the open sea's own colour.
    let near = (3.0 - deep * 0.2).held();
    s.when(near.above(0.0), || {
        // The doublings of a metre a pixel is wide where it lies on the water, a mean
        // of how wide it is across and how long away.
        let wide = pixel_wide(view) * (-sight.y()).max(0.01).inverse_root();
        let wide = (wide / nearness).log2();
        let level = |each: f64| (wide - single(tairix_util::mathf::log2(each))).max(0.0);
        let sun = view.light() * (sunlit * view.toward().y().max(0.0));
        let above = sky_on(view, s.reals([0.0, 1.0, 0.0]));
        // Through the water to what lies beneath.
        let by = deep.min(4.0) * single(-0.35 / crate::land::SIDE);
        let beneath = s.sample_level(images.cover, on + slope * by, level(GROUND));
        let sand = s.reals([0.80, 0.68, 0.48]);
        let weed = s.reals([0.055, 0.075, 0.035]);
        let bottom = weed.mix(sand, beneath.y());
        let focus = two.w() * MOST[1][3] + three.w() * (0.06 * MOST[2][3]);
        let caustic = 1.0 / (1.0 + (focus * deep.min(5.0) * 0.16).clamp(-0.62, 3.0));
        let bottom = bottom * (sun * (caustic * 0.8) + above);
        let long = deep * (1.0 / (toward_eye * 0.6 + 0.62) + 1.0);
        let kept = (s.reals([-0.42, -0.070, -0.050]) * long).exp2();
        let more = (bottom - water) * kept * ((1.0 - mirrored) * near);

        seen.set(seen.get() + more);

        // Foam where the crests fold, and where the water thins over the shore.
        let folded = (-0.40 - one.z().min(two.z())) * (near * 1.9);
        s.when(folded.max(THIN - deep).above(0.0), || {
            let lace = (from * single(1.0 / LACE)).with(Of::Foam.layer());
            let lace = s.sample_level(images.grain, lace, level(LACE * f64::from(TEXEL)));
            let edge = (1.0 - deep * 7.0).held() + (1.0 - deep * 1.6).held() * 0.36;
            let swell = shoaling(from, bed, view.seconds());
            let foam = folded.max(edge.max(swell));
            let foam = (foam * 1.5 + lace.z() * 1.1 - 1.12).held();
            let white = (sun * 0.75 + above) * (lace.w() * 0.2 + 0.72);
            seen.set(seen.get().mix(white, foam * 0.93));
            caught.set(caught.get() + foam * 0.5);
            // Broken water shines of itself in the dark, as it does where the sea is
            // alive.
            s.when(s.on(night), || {
                let stirred =
                    foam * foam * (lace.z() * 1.5 + 0.12) * near_shore(bed) + folded.held() * 0.2;
                let glow = s.reals([0.008, 0.22, 0.42]) * (stirred * view.beam().z() * 0.62);
                seen.set(seen.get() + glow);
            });
        });
    });
}

/// How much of the light the sea throws back along `sight`, `toward_eye` of it square on to
/// its surface: as many of its facets, `slope` steep and `rough` about that, as face half
/// way to it.
fn glint<'c>(
    view: ViewIn<'c>,
    (sight, toward_eye): (V3<'c>, F<'c>),
    (slope, rough): (V2<'c>, F<'c>),
) -> F<'c> {
    let half = (view.toward() - sight).unit();
    let steep = half.xz() * (-1.0 / half.y().max(0.05)) - slope;
    let tight = 1.0 / rough;
    let facets = (steep.dot(steep) * tight * -core::f32::consts::LOG2_E).exp2() * tight;
    let turned = 1.0 - half.dot(view.toward()).max(0.0);
    let twice = turned * turned;
    let thrown = (twice * twice * turned * 0.98 + 0.02) * facets * 0.25 / toward_eye.max(0.08);
    (thrown * (view.toward().y() * 25.0 + 0.25).held()).min(60.0)
}

/// How near the shore a place over ground `bed` high is.
fn near_shore(bed: F<'_>) -> F<'_> {
    (bed * 0.22 + 1.2).held()
}

/// How much of a place is the broken water of a wave coming in over ground `bed` high.
fn shoaling<'c>(place: V2<'c>, bed: F<'c>, seconds: F<'c>) -> F<'c> {
    let turn = 1.0 / single(crate::sea::PERIOD);
    let wander = (place.x() * 0.06).sin() * 0.35 + (place.y() * 0.083 + 1.3).sin() * 0.3;
    // Waves come in over the bed as it rises, one behind another.
    let phase = -bed * 0.62 + seconds * (14.0 * turn) + wander;
    let behind = phase.fract();
    let broken = (1.0 - behind * 2.4).held();
    let near = (1.0 - (-bed - 0.15) * 0.62).held();
    broken * broken * near * 0.95
}
