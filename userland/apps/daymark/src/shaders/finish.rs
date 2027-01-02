//! The finished picture: the scene's light as the hour's grade shows it.

use tairix_spirv::block;
use tairix_spirv::write::{Flat, Shader, Solid};
use tairix_spirv::{Admitted, BuildError};

use super::switch::STREAMED;
use super::{along, bound, grained, single};
use crate::grade::{DOUBLINGS, FAINTEST, SIDE};

block! {
    /// What the finishing program is told.
    pub(crate) struct Finish, FinishIn {
        /// One over the window's width and height.
        over: [f32; 2],
        /// How far to darken the corners.
        corners: f32,
        /// How much of the glow is laid over it.
        glow: f32,
    }
}

/// The finishing fragments, over a triangle that covers the window.
pub(super) fn fragment() -> Result<Admitted, BuildError> {
    // Where a table's places lie: half of one in from its side, one apart.
    let whole = tairix_util::mathf::real(SIDE);
    let mut stage = Shader::fragment().pushed::<Finish>();
    let streamed = stage.switch(STREAMED);
    let place = stage.place();
    let colour = stage.output(0);
    let scene = stage.texture::<Flat>(bound::SEEN).by_halves();
    let glow = stage.texture::<Flat>(bound::GLOW).by_halves();
    let streams = stage.texture::<Flat>(bound::STREAMS).by_halves();
    let grade = stage.texture::<Solid>(bound::GRADE).by_halves();
    stage.main(|s| {
        let told = s.pushed::<Finish>();
        let at = s.read(place);
        let on = at.xy() * told.over();
        let seen = s.sample_level(scene, on, 0.0).xyz();
        let seen = s.var(seen.mix(s.sample_level(glow, on, 0.0).xyz(), told.glow()));
        s.when(s.on(streamed), || {
            seen.set(seen.get() + s.sample_level(streams, on, 0.0).xyz());
        });
        let off = on - 0.5;
        let dimmed = 1.0 - off.dot(off) * told.corners();
        let doublings = (seen.get() * dimmed + single(FAINTEST)).log2();
        let lowest = tairix_util::mathf::log2(FAINTEST);
        let apart = (whole - 1.0) / whole / DOUBLINGS;
        let from = doublings * single(apart) + single(0.5 / whole - lowest * apart);
        let shown = s.sample_level(grade, from, 0.0).xyz();
        // The least of a screen's steps, spread so no two pixels round alike.
        let share = grained(along(at)) - 0.5;
        s.write(colour, (shown + share * (1.0 / 255.0)).with(1.0));
    })
}
