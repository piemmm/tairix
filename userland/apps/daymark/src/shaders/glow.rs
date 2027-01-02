//! What light does in an eye and in the air: the glow about what is bright, gathered smaller
//! and smaller and spread back, and the shafts a low sun throws past what hides it.

use tairix_spirv::block;
use tairix_spirv::write::{Code, Flat, Shader, Texture, V2, V3};
use tairix_spirv::{Admitted, BuildError};

use super::bound;

block! {
    /// What a program that makes an image of another is told.
    pub(crate) struct Made, MadeIn {
        /// One over the width and height of what it makes.
        over: [f32; 2],
        /// One over those of what it reads.
        of: [f32; 2],
        /// Where on it the sun is seen, and how strong the shafts are.
        sun: [f32; 3],
        /// How bright a thing is before it glows.
        from: f32,
    }
}

/// The mean of the sixteen texels about `on`, by four looks between them.
fn gathered<'c>(s: Code<'c>, seen: Texture<Flat>, on: V2<'c>, of: V2<'c>) -> V3<'c> {
    let look = |x: f32, y: f32| s.sample_level(seen, on + of * s.reals([x, y]), 0.0).xyz();
    (look(-1.0, -1.0) + look(1.0, -1.0) + look(-1.0, 1.0) + look(1.0, 1.0)) * 0.25
}

fn making(
    body: impl for<'c> FnOnce(Code<'c>, MadeIn<'c>, Texture<Flat>, V2<'c>) -> V3<'c>,
) -> Result<Admitted, BuildError> {
    let mut stage = Shader::fragment().pushed::<Made>();
    let place = stage.place();
    let colour = stage.output(0);
    let seen = stage.texture::<Flat>(bound::SEEN).by_halves();
    stage.main(|s| {
        let told = s.pushed::<Made>();
        let on = s.read(place).xy() * told.over();
        s.write(colour, body(s, told, seen, on).with(1.0));
    })
}

/// What of the scene is bright enough to glow, at a quarter of its size: its four looks
/// take in every one of the sixteen pixels each of these is.
pub(super) fn brightest() -> Result<Admitted, BuildError> {
    making(|s, told, seen, on| {
        let light = gathered(s, seen, on, told.of());
        let most = light.x().max(light.y()).max(light.z());
        let past = (most - told.from()).max(0.0);
        light * (past / (most + 0.5)).min(1.0)
    })
}

/// An image at half its size and as solid as it is, each pixel the mean of four.
pub(super) fn halved() -> Result<Admitted, BuildError> {
    let mut stage = Shader::fragment().pushed::<Made>();
    let place = stage.place();
    let colour = stage.output(0);
    let seen = stage.texture::<Flat>(bound::SEEN).by_halves();
    stage.main(|s| {
        let on = s.read(place).xy() * s.pushed::<Made>().over();
        s.write(colour, s.sample_level(seen, on, 0.0));
    })
}

/// An image at half its size.
pub(super) fn gather() -> Result<Admitted, BuildError> {
    making(|s, told, seen, on| gathered(s, seen, on, told.of()))
}

/// An image over one twice its size.
pub(super) fn spread() -> Result<Admitted, BuildError> {
    making(|s, told, seen, on| gathered(s, seen, on, told.of() * 0.75) * 0.62)
}

/// The light streaming from the sun: how much of what is bright close about it is seen past
/// whatever stands between, carried outward.
pub(super) fn shafts() -> Result<Admitted, BuildError> {
    const LOOKS: u8 = 18;
    making(|s, told, seen, on| {
        let toward = (told.sun().xy() - on) * (1.0 / f32::from(LOOKS));
        let mut light = s.reals([0.0; 3]);
        let mut total = 0.0f32;
        for look in 1..=LOOKS {
            // The nearer the sun, the more of it is the sun's own.
            let look = f32::from(look);
            let share = look / f32::from(LOOKS);
            let share = share * share * share * share;
            let seen = s.sample_level(seen, on + toward * look, 0.0).xyz();
            // Only the sun itself and what burns round it, not all of a bright sky.
            let most = seen.x().max(seen.y());
            light += seen * (((most - 2.2) * 0.3).held() * share);
            total += share;
        }
        light.min(4.0) * (told.sun().z() * (1.0 / total))
    })
}
