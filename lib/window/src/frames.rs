//! The application's half of a window's pixels: the shared frame region it
//! presents from.
//!
//! Every windowed app needs the same three-step dance — create a region,
//! grant it to the reserved window endpoint, hand the grant to `Create` — and
//! the same `unsafe` slice over the mapping it got back. It lives here so
//! there is one of each rather than one per app, and so the *release* path
//! below exists once.
//!
//! # Releasing, and coming back
//!
//! The session keeps no pixels of a window but this region, which it reads
//! where it lies. When nobody can see the window and the machine is short of
//! memory the session unmaps it — but the pages only go when *both* sides let
//! go, so it tells the app
//! ([`tairix_abi::window_ipc::WindowEvent::ContentReleased`]) and the app
//! answers with [`WindowFrames::release`]. A hidden 4K window's hundred
//! megabytes of frames then go back to the machine.
//!
//! Coming back is the present that follows the session's next redraw request:
//! it finds the region released, makes a fresh one, and re-attaches it with
//! the ordinary resize request. The app's paint code does not change.

use tairix_abi::driver::display::DisplayMode;
use tairix_abi::window_ipc::{WindowView, WINDOW_ENDPOINT};
use tairix_abi::ShareTerms;
use tairix_rt::shm::SharedRegion;
#[cfg(any(test, freestanding))]
use {
    crate::client::{PresentState, WindowClient, WindowTransport},
    tairix_abi::driver::display::{DamageList, DamageRect, MAX_DAMAGE_RECTS},
    tairix_abi::Errno,
    tairix_display::winframe::{self, damage_in},
    tairix_display::{add_damage, stale_frames, SERIAL},
    tairix_geometry::{Rect, Region, StaleFrames},
    tairix_raster::Surface,
};

/// One live mapping of a window's frame region, with the grant the session
/// maps it through.
struct Mapped {
    region: SharedRegion,
    grant: u64,
}

/// A window's shared frame region, or nothing while released.
///
/// Dropping it unmaps, so a window's frames never outlive the value that owns
/// them.
pub struct WindowFrames {
    mapped: Option<Mapped>,
    len: usize,
}

impl WindowFrames {
    /// Create a `len`-byte region and grant it to the window endpoint.
    ///
    /// `None` on any refusal, unmapping a region that mapped but could not be
    /// granted, so a refused allocation never leaves pinned memory behind.
    #[must_use]
    pub fn create(len: usize) -> Option<Self> {
        Some(Self {
            mapped: Some(Self::map(len)?),
            len,
        })
    }

    /// The grant handle a `Create`, `CreatePopup`, or `Resize` request names,
    /// or `None` while released.
    #[must_use]
    pub const fn grant(&self) -> Option<u64> {
        match &self.mapped {
            Some(mapped) => Some(mapped.grant),
            None => None,
        }
    }

    /// Whether the region holds no mapping, because the app released it after
    /// the session did.
    #[must_use]
    pub const fn is_released(&self) -> bool {
        self.mapped.is_none()
    }

    /// The region's bytes, or `None` while released.
    pub fn pixels(&mut self) -> Option<&mut [u8]> {
        Some(self.mapped.as_mut()?.region.bytes_mut())
    }

    /// Give the region back, because the session has released its side.
    ///
    /// Both halves have to go for the pages to be freed at all, which is the
    /// whole point: a mapping either side keeps holds every page of it.
    pub fn release(&mut self) {
        self.mapped = None;
    }

    /// Re-create the region at the size it was and grant it again, reporting
    /// the fresh grant handle for the caller to re-attach with.
    ///
    /// `None` if the region could not be re-created, which leaves it released
    /// rather than half-attached: the caller draws nothing this frame and the
    /// window shows through, exactly as it did while released.
    pub fn reattach(&mut self) -> Option<u64> {
        self.release();
        let mapped = Self::map(self.len)?;
        let grant = mapped.grant;
        self.mapped = Some(mapped);
        Some(grant)
    }

    fn map(len: usize) -> Option<Mapped> {
        let (region, grant) = granted_region(len)?;
        Some(Mapped { region, grant })
    }
}

/// A fresh `len`-byte region granted to the session's window endpoint, and
/// the grant's handle; `None` when the kernel refused either.
pub(crate) fn granted_region(len: usize) -> Option<(SharedRegion, u64)> {
    let region = SharedRegion::create(len)?;
    let grant = tairix_rt::shm_grant(region.id(), WINDOW_ENDPOINT, ShareTerms::Open);
    if grant < 1 {
        // Dropping the region unmaps it, so a grant refusal never leaves
        // pinned memory behind.
        return None;
    }
    #[allow(clippy::cast_sign_loss)] // `grant >= 1` checked above; it is a kernel handle.
    Some((region, grant as u64))
}

/// Total bytes a `frame_count`-frame region shaped as `mode` needs, or `None`
/// when that product does not fit an address.
///
/// Checked rather than saturating, because either failure mode is fatal to the
/// caller: a wrapped length asks for a region too small for the window it
/// describes, and a saturated one for a region no machine can map. On a 32-bit
/// target the product of two `u32` dimensions genuinely does not fit.
#[must_use]
pub fn region_bytes(mode: &DisplayMode, frame_count: u32) -> Option<usize> {
    usize::try_from(mode.stride_bytes)
        .ok()?
        .checked_mul(usize::try_from(mode.height_px).ok()?)?
        .checked_mul(usize::try_from(frame_count).ok()?)
}

/// Frames in a window's shared region: the one the session shows, the newest
/// presented until it shows that, and one to draw meanwhile, so a second paint
/// of a desktop frame waits for nothing.
pub const FRAME_COUNT: u32 = 3;

/// The shape of the frames of a window shaped as `mode` carrying `view`'s
/// rows after its own: both sets of rows, at a stride holding a row of
/// either. `None` when that does not fit the mode's fields.
#[must_use]
pub fn frame_shape(mode: &DisplayMode, view: Option<&WindowView>) -> Option<DisplayMode> {
    let Some(view) = view else {
        return Some(*mode);
    };
    let row = view.width_px.checked_mul(mode.format.bytes_per_pixel())?;
    Some(DisplayMode {
        width_px: mode.width_px,
        height_px: mode.height_px.checked_add(view.height_px)?,
        stride_bytes: mode.stride_bytes.max(row),
        format: mode.format,
    })
}

/// What an application keeps of its window's frames between presents: the
/// frame the next present is drawn into, and what each lacks of the picture.
#[cfg(any(test, freestanding))]
pub(crate) struct FrameRing {
    /// Whether they are frames the window was lent rather than its own.
    lent: bool,
    stale: StaleFrames,
    /// What each frame lacks of the view's picture, in the view's pixels.
    view_stale: StaleFrames,
    back: usize,
    /// The change a present carries, held so a present allocates none.
    changed: Region,
}

/// What a frame being brought up to date is owed: the window's picture's
/// record, the view's, and the scratch a present's change is held in.
#[cfg(any(test, freestanding))]
pub(crate) type Owed<'a> = (&'a mut StaleFrames, &'a mut StaleFrames, &'a mut Region);

#[cfg(any(test, freestanding))]
impl FrameRing {
    /// The ring of a fresh region shaped as `mode`, carrying `view`.
    pub(crate) fn new(mode: &DisplayMode, view: Option<&WindowView>) -> Self {
        Self {
            lent: false,
            stale: stale_frames(FRAME_COUNT as usize, mode),
            view_stale: StaleFrames::new(
                FRAME_COUNT as usize,
                view_bounds(view),
                FRAME_COUNT as usize * MAX_DAMAGE_RECTS,
            ),
            back: 0,
            changed: Region::new(),
        }
    }

    /// The ring of the frames a window shaped as `mode` was lent, which a present
    /// names after its own.
    #[cfg(feature = "gpu")]
    pub(crate) fn of_lent(mode: &DisplayMode) -> Self {
        Self {
            lent: true,
            ..Self::new(mode, None)
        }
    }

    /// Every frame lacks all of a fresh region shaped as `mode` carrying
    /// `view`, and the first is drawn next.
    pub(crate) fn reset(&mut self, mode: &DisplayMode, view: Option<&WindowView>) {
        self.invalidate(mode, view);
        self.back = 0;
    }

    /// Every frame of the region, shaped as `mode` carrying `view`, lacks all
    /// of it, and the one drawn next stays: the session may still hold the
    /// others.
    pub(crate) fn invalidate(&mut self, mode: &DisplayMode, view: Option<&WindowView>) {
        self.stale
            .reset(Rect::new(0, 0, mode.width_px, mode.height_px));
        self.view_stale.reset(view_bounds(view));
    }

    /// Present `damage` as window `window`'s next frame, which `draw` brings
    /// up to date given its index in the region and the ring's record,
    /// answering the present's serial, or `None` where nothing was drawn.
    ///
    /// A present's answer hands back the frame after the one it named, so while
    /// the window's last present is unanswered the frame drawn next may still
    /// be on show: nothing is drawn, and the window is owed an
    /// [`Answer::FrameReturned`](crate::client::Answer::FrameReturned) once
    /// that one is answered. A present still waiting for room names a frame
    /// the session has not been sent, which is drawn again and sent with it.
    ///
    /// # Errors
    ///
    /// `draw`'s refusal, and a transport failure.
    pub(crate) fn present<T: WindowTransport>(
        &mut self,
        client: &mut WindowClient<T>,
        window: u64,
        damage: DamageList,
        draw: impl FnOnce(usize, Owed<'_>) -> Result<(), Errno>,
    ) -> Result<Option<u64>, Errno> {
        let Some(index) = Self::reserve(client, window, self.back)? else {
            return Ok(None);
        };
        draw(
            index,
            (&mut self.stale, &mut self.view_stale, &mut self.changed),
        )?;
        self.commit(client, window, index, damage).map(Some)
    }

    /// The frame window `window`'s next present is drawn into, the ring's
    /// `back` while nothing waits: `None` while its last is unanswered, the
    /// window then owed an
    /// [`Answer::FrameReturned`](crate::client::Answer::FrameReturned).
    fn reserve<T: WindowTransport>(
        client: &mut WindowClient<T>,
        window: u64,
        back: usize,
    ) -> Result<Option<usize>, Errno> {
        match client.present_state(window) {
            PresentState::InFlight => {
                client.owe_frame(window);
                Ok(None)
            }
            PresentState::Waiting(frame) => usize::try_from(frame)
                .map(Some)
                .map_err(|_| Errno::OutOfRange),
            PresentState::Idle => Ok(Some(back)),
        }
    }

    /// The frame a present is drawn into while nothing waits, `drawn` before it
    /// still to be presented.
    #[cfg(feature = "gpu")]
    pub(crate) const fn after(&self, drawn: usize) -> usize {
        (self.back + drawn) % FRAME_COUNT as usize
    }

    /// Bring frame `index`, of a window `bounds` across, up to date for a
    /// present of `damage`: `update` is handed everything it lacks, `damage`
    /// among it, and a refusal leaves all of that owed to it.
    #[cfg(feature = "gpu")]
    pub(crate) fn bring_up_to_date(
        &mut self,
        index: usize,
        (damage, bounds): (&[DamageRect], Rect),
        update: impl FnOnce(&Region) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        self.changed.clear();
        add_damage(&mut self.changed, damage, bounds);
        self.stale
            .bring_up_to_date(index, &self.changed, Errno::OutOfRange, update)
    }

    /// Present `damage` as window `window`'s frame `index`, brought up to
    /// date, answering the present's serial.
    pub(crate) fn commit<T: WindowTransport>(
        &mut self,
        client: &mut WindowClient<T>,
        window: u64,
        index: usize,
        damage: DamageList,
    ) -> Result<u64, Errno> {
        let frame = u32::try_from(index).map_err(|_| Errno::OutOfRange)?;
        let serial = if self.lent {
            client.present_lent(window, FRAME_COUNT + frame, damage)?
        } else {
            client.present(window, frame, damage)?
        };
        if index == self.back {
            self.back = (index + 1) % FRAME_COUNT as usize;
        }
        Ok(serial)
    }
}

/// Bring frame `index` of `pixels`, a region of frames shaped as `mode`, up to
/// date from `surface` for a present of `damage`: everything the frame lacks,
/// as `stale` records it, and `damage`, encoded from `surface`. `changed` is
/// scratch the caller keeps, so a present allocates nothing.
///
/// # Errors
///
/// [`Errno::OutOfRange`] for a frame the region does not hold, and whatever
/// the frame codec refuses — the frame then still lacks all of it.
#[cfg(any(test, freestanding))]
pub(crate) fn draw_frame(
    pixels: &mut [u8],
    (index, frame_len): (usize, usize),
    (stale, changed): (&mut StaleFrames, &mut Region),
    surface: &Surface,
    mode: &DisplayMode,
    damage: &[DamageRect],
) -> Result<(), Errno> {
    let frame = frame_mut(pixels, index, frame_len)?;
    changed.clear();
    add_damage(
        changed,
        damage,
        Rect::new(0, 0, mode.width_px, mode.height_px),
    );
    stale.bring_up_to_date(index, changed, Errno::OutOfRange, |refresh| {
        for rect in refresh.rects() {
            if let Some(rect) = damage_in(mode, *rect) {
                winframe::encode(surface, frame, mode, rect, &SERIAL)?;
            }
        }
        Ok(())
    })
}

/// Bring the view's rows of frame `index` of `pixels`, frames `frame_len`
/// long, up to date from `picture` for a present of `damage` of it: as
/// [`draw_frame`] does the window's, the rows beginning `window_len` into the
/// frame and shaped as `surface`.
///
/// # Errors
///
/// [`draw_frame`]'s.
#[cfg(any(test, freestanding))]
pub(crate) fn draw_view(
    pixels: &mut [u8],
    (index, frame_len, window_len): (usize, usize, usize),
    (stale, changed): (&mut StaleFrames, &mut Region),
    picture: &Surface,
    surface: &DisplayMode,
    damage: &[DamageRect],
) -> Result<(), Errno> {
    let frame = frame_mut(pixels, index, frame_len)?;
    let rows = frame.get_mut(window_len..).ok_or(Errno::OutOfRange)?;
    changed.clear();
    add_damage(
        changed,
        damage,
        Rect::new(0, 0, surface.width_px, surface.height_px),
    );
    stale.bring_up_to_date(index, changed, Errno::OutOfRange, |refresh| {
        for rect in refresh.rects() {
            if let Some(rect) = damage_in(surface, *rect) {
                winframe::encode(picture, rows, surface, rect, &SERIAL)?;
            }
        }
        Ok(())
    })
}

/// Frame `index` of `pixels`, frames `frame_len` long.
#[cfg(any(test, freestanding))]
fn frame_mut(pixels: &mut [u8], index: usize, frame_len: usize) -> Result<&mut [u8], Errno> {
    let start = index.checked_mul(frame_len).ok_or(Errno::OutOfRange)?;
    pixels
        .get_mut(start..start.saturating_add(frame_len))
        .ok_or(Errno::OutOfRange)
}

/// The rectangle `view`'s picture covers, empty for none.
#[cfg(any(test, freestanding))]
fn view_bounds(view: Option<&WindowView>) -> Rect {
    view.map_or(Rect::new(0, 0, 0, 0), |view| {
        Rect::new(0, 0, view.width_px, view.height_px)
    })
}

#[cfg(test)]
#[path = "frames_tests.rs"]
mod tests;
