//! What stands round the ground: the sky wherever no surface is, the figures and
//! the shadows they stand on, and a frame drawn smaller than its window stretched
//! over it.

use tairix_raster::view::Perspective;
use tairix_spirv::write::{Flat, Real, Shader, Slot};
use tairix_spirv::{block, Admitted, BuildError};
use tairix_util::mathf;

use super::channels;
use crate::light::{self, Look};

/// Where a figure's vertex is read: its pixel and depth, and its colour.
pub(crate) const PLACE: u32 = 0;
pub(crate) const COLOUR: u32 = 1;

/// Where the frame a window is given stretched is bound, with its sampler.
pub(crate) const FRAME: u32 = 0;

block! {
    /// What the sky's fragments are pushed.
    pub(crate) struct Sky, SkyView {
        /// How far up the middle of the screen looks, how much further each focal
        /// length down it, the middle row, and one over the focal length.
        look: [f32; 4],
        /// The sky's colour level.
        horizon: [f32; 3],
        /// And overhead.
        zenith: [f32; 3],
    }
}

impl Sky {
    /// What draws `sky` as `camera` looks up at it.
    pub(crate) fn of(camera: &Perspective, sky: &light::Sky) -> Self {
        let Look {
            level,
            steeper,
            middle,
            focal,
        } = Look::of(camera);
        Self {
            look: [level, steeper, middle, 1.0 / focal].map(mathf::single),
            horizon: channels(sky.horizon),
            zenith: channels(sky.zenith),
        }
    }
}

block! {
    /// What takes a pixel to where it lies on a target.
    pub(crate) struct Sides, SidesView {
        /// So much over the target's width, and over its height.
        over: [f32; 2],
    }
}

impl Sides {
    /// `over` over the sides of a target `width` by `height`.
    #[allow(
        clippy::cast_precision_loss,
        reason = "a target's sides, which a single counts exactly, as the device scales by them"
    )]
    pub(crate) fn of(over: f32, (width, height): (u32, u32)) -> Self {
        Self {
            over: [over / width as f32, over / height as f32],
        }
    }
}

/// The sky's fragment stage: its colour a row up the screen, as
/// `crate::light::Atmosphere` lays it.
pub(crate) fn sky() -> Result<Admitted, BuildError> {
    let mut stage = Shader::fragment().pushed::<Sky>();
    let at = stage.place();
    let colour: Slot<Real, 4> = stage.output(0);
    stage.main(|s| {
        let sky = s.pushed::<Sky>();
        let look = sky.look();
        let along = (s.read(at).y() - look.z()) * look.w();
        let rise = (look.y() * along + look.x()) * (along * along + 1.0).inverse_root();
        let up = rise.max(0.0).root();
        s.write(colour, sky.horizon().mix(sky.zenith(), up).with(1.0));
    })
}

/// The figures' vertex stage: a corner of a flat piece at its pixel and depth.
pub(crate) fn piece() -> Result<Admitted, BuildError> {
    let mut stage = Shader::vertex().pushed::<Sides>();
    let place: Slot<Real, 3> = stage.input(PLACE);
    let colour: Slot<Real, 4> = stage.input(COLOUR);
    let position = stage.position();
    let out = stage.output(0);
    stage.main(|s| {
        let place = s.read(place);
        let at = place.xy() * s.pushed::<Sides>().over() - 1.0;
        s.write(position, at.with(place.z()).with(1.0));
        s.write(out, s.read(colour));
    })
}

/// The figures' fragment stage: a piece's own colour.
pub(crate) fn painted() -> Result<Admitted, BuildError> {
    let mut stage = Shader::fragment();
    let given: Slot<Real, 4> = stage.flat(0);
    let colour = stage.output(0);
    stage.main(|s| s.write(colour, s.read(given)))
}

/// The stretching fragment stage: the frame bound at [`FRAME`] where a pixel of the
/// window falls in it.
pub(crate) fn stretched() -> Result<Admitted, BuildError> {
    let mut stage = Shader::fragment().pushed::<Sides>();
    let at = stage.place();
    let colour: Slot<Real, 4> = stage.output(0);
    let frame = stage.texture::<Flat>(FRAME).by_halves();
    stage.main(|s| {
        let place = s.read(at).xy() * s.pushed::<Sides>().over();
        s.write(colour, s.sample_level(frame, place, 0.0).xyz().with(1.0));
    })
}
