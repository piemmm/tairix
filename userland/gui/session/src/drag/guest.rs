//! A guest application's drag as the desktop shows it
//! (`plans/RISCOS-EMULATOR.md` RO37.1): its box marked out as the desktop
//! marks out what the user drags over, or its picture, above every window and
//! under the pointer for as long as the press it began with is held.

use tairix_abi::window_ipc::{DragArea, DragSpot, HostedDrag, HostedDragLook};
use tairix_abi::Errno;
use tairix_browse::marquee;
use tairix_geometry::{Point, Rect};
use tairix_wm::{Compositor, PointerCatch, Surface, WindowId};

use crate::shell::DesktopShell;

/// A guest's drag carried from a press an application's window holds.
#[derive(Debug)]
pub(crate) struct GuestDrag {
    window: WindowId,
    /// Where that window's client stood as the drag was taken up, which every
    /// place of the drag is measured from.
    origin: Point,
    drag: HostedDrag,
    shown: Shown,
}

/// The windows showing it, none of which takes the pointer.
#[derive(Debug)]
enum Shown {
    Nothing,
    /// Its band's parts, as [`marquee::parts`] orders them, less those with
    /// nothing to show.
    Band([Option<WindowId>; marquee::PARTS]),
    Picture(WindowId),
}

impl GuestDrag {
    /// `drag` taken up from the press held in `window`, whose client stands at
    /// `origin`, its picture `picture`, with the pointer at `pointer`.
    fn new(
        (window, origin): (WindowId, Point),
        drag: HostedDrag,
        picture: Option<Surface>,
        pointer: Point,
        compositor: &mut Compositor,
    ) -> Self {
        let mut taken = Self {
            window,
            origin,
            drag,
            shown: Shown::Nothing,
        };
        taken.shown = match (drag.look, picture) {
            (HostedDragLook::Band { .. }, _) => Shown::Band([None; marquee::PARTS]),
            (HostedDragLook::Picture(_), Some(picture)) => {
                let at = taken.boxed(pointer).origin;
                Shown::Picture(overlaid(compositor.add_window(at, picture), compositor))
            }
            _ => Shown::Nothing,
        };
        taken.follow(pointer, compositor);
        taken
    }

    /// The pointer at `pointer`, by the drag's own places.
    const fn spot(&self, pointer: Point) -> DragSpot {
        DragSpot {
            x: pointer.x.saturating_sub(self.origin.x),
            y: pointer.y.saturating_sub(self.origin.y),
        }
    }

    /// Where on the screen its box lies with the pointer at `pointer`.
    fn boxed(&self, pointer: Point) -> Rect {
        let [a, b] = self.drag.corners_at(self.spot(pointer));
        self.on_screen(DragArea {
            left: a.x.min(b.x),
            top: a.y.min(b.y),
            right: a.x.max(b.x),
            bottom: a.y.max(b.y),
        })
    }

    /// The rectangle of the screen from `area`'s top left up to its bottom
    /// right.
    fn on_screen(&self, area: DragArea) -> Rect {
        let across =
            |from: i32, to: i32| u32::try_from(i64::from(to) - i64::from(from)).unwrap_or_default();
        Rect::new(
            self.origin.x.saturating_add(area.left),
            self.origin.y.saturating_add(area.top),
            across(area.left, area.right),
            across(area.top, area.bottom),
        )
    }

    /// Bring what is shown to where the pointer, at `pointer`, takes it.
    fn follow(&mut self, pointer: Point, compositor: &mut Compositor) {
        let lies = self.boxed(pointer);
        let within = match self.drag.look {
            HostedDragLook::Band {
                within: Some(within),
            } => Some(self.on_screen(DragArea {
                right: within.right.saturating_add(1),
                bottom: within.bottom.saturating_add(1),
                ..within
            })),
            _ => None,
        };
        match &mut self.shown {
            Shown::Nothing => {}
            Shown::Picture(window) => {
                compositor.move_window(*window, lies.origin);
            }
            Shown::Band(windows) => place_band(windows, (lies, within), compositor),
        }
    }

    /// Take down what shows it.
    fn close(&mut self, compositor: &mut Compositor) {
        match core::mem::replace(&mut self.shown, Shown::Nothing) {
            Shown::Nothing => {}
            Shown::Picture(window) => {
                compositor.remove(window);
            }
            Shown::Band(mut windows) => remove_band(&mut windows, compositor),
        }
    }
}

/// `window` as part of what shows a drag, taking no pointer.
fn overlaid(window: WindowId, compositor: &mut Compositor) -> WindowId {
    compositor.set_pointer_catch(window, PointerCatch::None);
    window
}

/// Show `band` in `windows`, no more of it than lies in `within`: each part a
/// window of one colour, so a band of any size holds no pixels.
fn place_band(
    windows: &mut [Option<WindowId>; marquee::PARTS],
    (band, within): (Rect, Option<Rect>),
    compositor: &mut Compositor,
) {
    let parts =
        marquee::parts(band, compositor.scale(), compositor.theme()).map(|(part, colour)| {
            (
                within.map_or(part, |within| part.intersection(&within)),
                colour,
            )
        });
    let same = windows
        .iter()
        .zip(&parts)
        .all(|(window, (part, _))| window.is_none() == part.is_empty());
    if same {
        for (window, (part, _)) in windows.iter().zip(parts) {
            if let Some(window) = *window {
                compositor.resize_window(window, part);
            }
        }
        return;
    }
    // A part with something to show again belongs over those before it.
    remove_band(windows, compositor);
    for (window, (part, colour)) in windows.iter_mut().zip(parts) {
        if !part.is_empty() {
            let size = (part.width, part.height);
            let solid = compositor.add_solid_window(part.origin, size, colour);
            *window = Some(overlaid(solid, compositor));
        }
    }
}

fn remove_band(windows: &mut [Option<WindowId>; marquee::PARTS], compositor: &mut Compositor) {
    for window in windows.iter_mut().filter_map(Option::take) {
        compositor.remove(window);
    }
}

impl DesktopShell {
    /// Carry the guest's drag `drag` from the press held in compositor window
    /// `window`, its picture `picture` where its look is one, in place of any
    /// carried before.
    ///
    /// # Errors
    ///
    /// [`Errno::PermissionDenied`] — no press is held in `window`: a drag is a
    /// press carried on, so one cannot begin anywhere else.
    pub fn carry_guest_drag(
        &mut self,
        compositor: &mut Compositor,
        window: WindowId,
        drag: HostedDrag,
        picture: Option<Surface>,
    ) -> Result<(), Errno> {
        let client = compositor
            .window_client_rect(window)
            .filter(|_| self.router().pressed_in() == Some(window))
            .ok_or(Errno::PermissionDenied)?;
        self.drop_guest_drag(compositor);
        let pointer = self.router().pointer();
        let at = (window, client.origin);
        self.drag.guest = Some(GuestDrag::new(at, drag, picture, pointer, compositor));
        Ok(())
    }

    /// Carry the guest's drag begun in window-channel window `window_id` no
    /// longer: whether one was.
    pub fn drop_guest_drag_from(&mut self, compositor: &mut Compositor, window_id: u64) -> bool {
        let carried = self
            .drag
            .guest
            .as_ref()
            .is_some_and(|carried| carried.drag.window_id == window_id);
        if carried {
            self.drop_guest_drag(compositor);
        }
        carried
    }

    /// Carry no guest's drag.
    pub(crate) fn drop_guest_drag(&mut self, compositor: &mut Compositor) {
        if let Some(mut carried) = self.drag.guest.take() {
            carried.close(compositor);
        }
    }

    /// Where the pointer is by the places of the guest's drag carried from
    /// compositor window `window`: none where none is, and for that press
    /// alone.
    #[must_use]
    pub fn guest_drag_spot(&self, window: WindowId) -> Option<DragSpot> {
        let carried = self.drag.guest.as_ref()?;
        (carried.window == window).then(|| carried.spot(self.router().pointer()))
    }

    /// `window`'s owner has been told of its pointer: the guest's drag carried
    /// from it is over once its press is.
    pub fn guest_drag_told(&mut self, compositor: &mut Compositor, window: WindowId) {
        let over = self.router().pressed_in() != Some(window);
        if over && self.guest_drag_spot(window).is_some() {
            self.drop_guest_drag(compositor);
        }
    }

    /// Bring what shows the guest's drag to the pointer once a batch of input
    /// has been taken, and take it down once the press is over: what the press
    /// ended with is still to be told by the drag's places.
    pub(crate) fn settle_guest_drag(&mut self, compositor: &mut Compositor) {
        let pointer = self.router().pointer();
        let pressed = self.router().pressed_in();
        if let Some(carried) = &mut self.drag.guest {
            if pressed == Some(carried.window) {
                carried.follow(pointer, compositor);
            } else {
                carried.close(compositor);
            }
        }
    }

    /// Show the guest's drag as the theme and the scale now have it.
    pub(crate) fn relay_guest_drag(&mut self, compositor: &mut Compositor) {
        let pointer = self.router().pointer();
        if let Some(carried) = &mut self.drag.guest {
            if let Shown::Band(windows) = &mut carried.shown {
                remove_band(windows, compositor);
            }
            carried.follow(pointer, compositor);
        }
    }
}

#[cfg(test)]
#[path = "guest_tests.rs"]
mod tests;
