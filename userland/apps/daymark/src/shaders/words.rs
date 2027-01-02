//! A plate of words laid over the window.

use tairix_spirv::block;
use tairix_spirv::write::{Flat, Shader};
use tairix_spirv::{Admitted, BuildError};

use super::bound;

block! {
    /// Where the plate lies.
    pub(crate) struct Lies, LiesIn {
        /// Its corner, in pixels.
        corner: [f32; 2],
        /// One over its width and height.
        over: [f32; 2],
    }
}

/// The plate's pixels, over a triangle that covers the window.
pub(super) fn fragment() -> Result<Admitted, BuildError> {
    let mut stage = Shader::fragment().pushed::<Lies>();
    let pixel = stage.place();
    let colour = stage.output(0);
    let plate = stage.texture::<Flat>(bound::SEEN).by_halves();
    stage.main(|s| {
        let lies = s.pushed::<Lies>();
        let on = (s.read(pixel).xy() - lies.corner()) * lies.over();
        s.write(colour, s.sample_level(plate, on, 0.0));
    })
}
