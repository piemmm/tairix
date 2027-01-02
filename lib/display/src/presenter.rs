//! What a compositor presents through: a whole frame and the damage it
//! carries, and where the device has them, its hardware layers and cursor
//! plane.
//!
//! The driver's own trait, [`Display`](tairix_abi::driver::display::Display),
//! shows buffers the driver allocated; a presenter is what fills them. A
//! compositor names only these traits, never a driver's.

use tairix_abi::display_ipc::LentFrames;
use tairix_abi::driver::display::{
    AccelCaps, AccelLayer, BufferId, CursorCaps, DamageRect, DisplayMode, DisplayPower,
};
use tairix_abi::DriverError;
use tairix_geometry::{Rect, Region};

/// What [`Presenter::present_drawn`] hands a frame to: its bytes, its stride,
/// and the region of it to bring up to date, answering whether it drew it.
pub type DrawInPlace<'a> = dyn FnMut(&mut [u8], u32, &Region) -> Result<(), DriverError> + 'a;

/// A display a compositor presents finished frames to.
pub trait Presenter {
    /// The mode the frames are laid out in.
    fn mode(&self) -> DisplayMode;

    /// Whether a present may go now: none waits for the display's next
    /// frame start. Until it may, the display still reads the buffers the
    /// last present named, so nothing is drawn into them.
    fn ready(&self) -> bool;

    /// Present `frame`, laid out as [`Self::mode`], of which only `damage`
    /// changed since the previous present.
    ///
    /// # Errors
    ///
    /// * [`DriverError::Busy`] while the previous frame waits for the
    ///   display's next frame start, or where its device answers but is
    ///   behind; the frame is owed again.
    /// * [`DriverError::DeviceOffline`] where the display's device did not
    ///   answer in time; the frame is owed again.
    /// * [`DriverError::Stale`] once the output moved off the mode.
    /// * [`DriverError::LengthOutOfRange`] for a malformed damage list.
    /// * [`DriverError::BufferTooSmall`] for a frame shorter than the mode.
    /// * [`DriverError::SeatRevoked`] or [`DriverError::PermissionDenied`]
    ///   once the seat is lost.
    fn present(&mut self, frame: &[u8], damage: &[DamageRect]) -> Result<(), DriverError>;

    /// Present a frame drawn straight into the display's own memory, of which
    /// only `damage` changed: `draw` is handed the frame the present shows,
    /// laid out as [`Self::mode`] but `stride` bytes a row, and the region of
    /// it to bring up to date — `damage` and whatever that frame missed since
    /// it was last shown — and the frame is shown once it returns `Ok`. A
    /// picture that covers the output so reaches it with no copy between.
    ///
    /// # Errors
    ///
    /// [`DriverError::Unsupported`] for a presenter holding no frame of its
    /// own to draw into; whatever `draw` refuses with, nothing then shown and
    /// that frame still owed the whole region; and
    /// [`present`](Self::present)'s others.
    fn present_drawn(
        &mut self,
        damage: &Region,
        draw: &mut DrawInPlace<'_>,
    ) -> Result<(), DriverError> {
        let _ = (damage, draw);
        Err(DriverError::Unsupported)
    }

    /// Switch the display on or off.
    ///
    /// # Errors
    ///
    /// [`DriverError::Unsupported`] where the display has no power control,
    /// or the display's refusal.
    fn set_power(&mut self, power: DisplayPower) -> Result<(), DriverError>;

    /// The display's hardware layers, if it has any.
    fn layers(&mut self) -> Option<&mut dyn LayerPresenter> {
        None
    }

    /// The display's cursor plane, if it has one.
    fn cursor(&mut self) -> Option<&mut dyn CursorPlane> {
        None
    }
}

/// The output frame beneath a layered present, laid out as
/// [`Presenter::mode`], and the opacity it is shown at over the engine's
/// black.
pub struct Base<'a, 'd> {
    /// How its pixels reach the display.
    pub frame: BaseFrame<'a, 'd>,
    /// `u8::MAX` opaque; anything else needs [`AccelCaps::per_layer_opacity`].
    pub opacity: u8,
}

/// How a layered present's base reaches the display.
pub enum BaseFrame<'a, 'd> {
    /// A frame encoded elsewhere, as [`Presenter::present`] takes one.
    Copied {
        /// The frame.
        frame: &'a [u8],
        /// What changed in it since the previous frame the display took.
        damage: &'a [DamageRect],
    },
    /// A frame drawn straight into the display's own memory, as
    /// [`Presenter::present_drawn`] draws one: `draw` is handed it and the
    /// region of it to bring up to date, `damage` and whatever that frame
    /// missed since it was last shown.
    Drawn {
        /// What changed since the previous frame the display took.
        damage: &'a Region,
        /// What draws it.
        draw: &'a mut DrawInPlace<'d>,
    },
}

/// A display's hardware layer compositor: buffers a compositor bakes layers
/// into, composited by the device.
pub trait LayerPresenter {
    /// What the compositor can do.
    fn caps(&self) -> AccelCaps;

    /// Allocate a zeroed layer buffer of `width_px` × `height_px`.
    ///
    /// # Errors
    ///
    /// [`DriverError::NoSpace`] past what the display lets one presenter
    /// hold, or the display's refusal.
    fn alloc(&mut self, width_px: u32, height_px: u32) -> Result<BufferId, DriverError>;

    /// Free layer buffer `id`.
    ///
    /// # Errors
    ///
    /// [`DriverError::NotFound`] for a buffer this presenter does not hold.
    fn free(&mut self, id: BufferId) -> Result<(), DriverError>;

    /// Whether `id` is a layer buffer this presenter allocated, or a frame it was
    /// lent: a compositor still holding one from a display since replaced finds it
    /// is not.
    fn holds(&self, id: BufferId) -> bool;

    /// Whether the display may read buffer `id` still: the newest present named
    /// it, or the one before did and the newest has yet to reach the screen.
    fn reads(&self, id: BufferId) -> bool;

    /// Whether [`Self::lend`] may lend any. The default says not.
    fn lends(&self) -> bool {
        false
    }

    /// Take the frames the display lends for one window's client to draw in, the
    /// output's size each: buffers of this presenter's, shown by naming one in a
    /// layer, and [freed](Self::free) one by one once the window has them no more.
    /// The default lends none.
    ///
    /// # Errors
    ///
    /// [`DriverError::Unsupported`] where the display lends none,
    /// [`DriverError::Busy`] while the last it lent are out, and the display's
    /// other refusals.
    fn lend(&mut self) -> Result<LentFrames, DriverError> {
        Err(DriverError::Unsupported)
    }

    /// The pixels of buffer `id` and the bytes from one of its rows to the
    /// next, to bake a layer into: premultiplied, in the mode's format. What is
    /// drawn there is shown once it is [settled](Self::settle).
    fn pixels(&mut self, id: BufferId) -> Option<(&mut [u8], u32)>;

    /// Have the display read what was drawn in `drawn` of buffer `id`: before the
    /// present that names it, since the CPUs may cache what they drew and the
    /// device go past them to memory.
    ///
    /// # Errors
    ///
    /// [`DriverError::NotFound`] for a buffer this presenter does not hold, and the
    /// kernel's refusal: what was drawn may not be shown.
    fn settle(&mut self, id: BufferId, drawn: &[Rect]) -> Result<(), DriverError>;

    /// Show `layers`, bottom-most first, over `base` where there is one: the
    /// output frame [`Presenter::present`] would have shown — or, drawn in
    /// place, the one [`Presenter::present_drawn`] would — of which only its
    /// damage changed, laid beneath them as the whole output at the base's
    /// opacity. A base with nothing new names the frame on screen again, so
    /// a change of its opacity alone moves no pixel. Neither base nor layer
    /// shows the engine's opaque black alone.
    ///
    /// Each layer's buffer is read until the next present is
    /// [`ready`](Presenter::ready), so a compositor bakes a changed layer
    /// into the other of two.
    ///
    /// # Errors
    ///
    /// As [`Presenter::present`]; [`DriverError::NotFound`] for a layer
    /// naming a buffer this presenter does not hold;
    /// [`DriverError::LengthOutOfRange`] or [`DriverError::Unsupported`] for a
    /// stack the compositor refuses; [`DriverError::OutOfRange`] for one it
    /// cannot composite at once; [`DriverError::Unsupported`] for a drawn
    /// base where it holds no frame of its own to draw into; or whatever a
    /// drawn base's `draw` refuses with. A refused stack changes nothing on
    /// screen.
    fn present_layers(
        &mut self,
        base: Option<Base<'_, '_>>,
        layers: &[AccelLayer],
    ) -> Result<(), DriverError>;
}

/// A display's cursor plane: the pointer drawn by the device, so moving it
/// presents no frame.
pub trait CursorPlane {
    /// The pointer image size the plane shows.
    fn caps(&self) -> CursorCaps;

    /// Show `image` — `width_px` × `height_px` premultiplied pixels in the
    /// mode's format, `stride_bytes` per row — as the pointer, its hot spot
    /// `(hot_x, hot_y)` pixels in from its top-left. The image is the
    /// device's once this returns.
    ///
    /// # Errors
    ///
    /// [`DriverError::LengthOutOfRange`] for an image larger than
    /// [`Self::caps`], a short image, or a hot spot outside it; or the
    /// display's refusal.
    fn show(
        &mut self,
        image: &[u8],
        width_px: u32,
        height_px: u32,
        stride_bytes: u32,
        hot_x: u32,
        hot_y: u32,
    ) -> Result<(), DriverError>;

    /// Put the pointer's hot spot at `(x, y)` on the output.
    ///
    /// # Errors
    ///
    /// The display's refusal.
    fn move_to(&mut self, x: i32, y: i32) -> Result<(), DriverError>;

    /// Take the pointer off the screen.
    ///
    /// # Errors
    ///
    /// The display's refusal.
    fn hide(&mut self) -> Result<(), DriverError>;

    /// Whether the plane shows an image this presenter gave it.
    fn showing(&self) -> bool;
}
