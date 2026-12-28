//! Presenting the taskbar, its program-library popup, its hover window
//! picker, and its popovers through the window manager.
//!
//! The taskbar models the desktop's bar and produces a *rectangular* pixel
//! [`Surface`], and the window manager composites and
//! rounds windows; neither knows about the other. Joining
//! them is session glue, and [`TaskbarPresenter`] is that join: it paints the
//! bar (and, while open, the program-library popup and the hover window
//! picker) with the taskbar's own [`TaskbarRenderer`] and presents each as a
//! window in the [`Compositor`], placed at its computed screen origin. Each
//! surface rounds its own plate, so the compositor takes the shape as painted
//! ([`Corners::painted`]) — the silhouette its frost is weighted by and its
//! shadow is cut to — rather than cutting the corners a second time.
//!
//! The presenter owns only the compositor [`WindowId`]
//! tokens it minted; the taskbar model, the renderer (which holds the
//! across-frame glyph cache), and the compositor are the embedder's, passed in
//! on each [`present`](TaskbarPresenter::present) so the session crate composes
//! the GUI crates without owning the window-manager handle (composing `userland/gui/*` crates is the permitted edge).
//!
//! A surface already on screen keeps its pixels: the presenter paints what it
//! owes into the buffer the window holds ([`Compositor::repaint_window`]),
//! so the compositor marks the control that changed rather than the window's
//! whole bounds — the same treatment the desktop's menu plates get.
//!
//! It is **total and fails closed**: a paint whose pixels cannot be
//! allocated leaves whatever is already on screen untouched rather
//! than blanking the bar or panicking, and keeps what that surface owed so it
//! is drawn on a later present; the popup and picker windows are
//! removed from the compositor the moment each closes. If a presented window
//! has disappeared from the compositor (an embedder removed it), the next
//! present re-creates it rather than silently doing nothing.

use tairix_controls::damage::Repaint;
use tairix_icon::IconArtwork;
use tairix_taskbar::{Taskbar, TaskbarRenderer, TaskbarRepaint};
use tairix_wm::{Compositor, Corners, Point, PointerCatch, Rect, Scale, Surface, WindowId};

/// Presents a taskbar, its program-library popup, its hover window picker,
/// the notification popover, the Switchboard capsule's instrument readout,
/// the volume panel, the network readout and the Wi-Fi panel as
/// window-manager windows.
///
/// Build one with [`TaskbarPresenter::new`], then call
/// [`present`](Self::present) whenever the taskbar's model or the active theme
/// changes, naming the surfaces that changed; the presenter creates the bar,
/// popup, and picker windows on first sight and keeps their surface,
/// position, and corner radius in step thereafter.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TaskbarPresenter {
    bar: Option<WindowId>,
    popup: Rising,
    picker: Option<WindowId>,
    notifications: Rising,
    readout: Option<WindowId>,
    sound: Option<WindowId>,
    network: Option<WindowId>,
    wifi: Option<WindowId>,
    /// The density the surfaces on screen were laid out at, so a runtime
    /// DPI change is caught even though it never touches the taskbar
    /// model that drives the repaint latch.
    presented_scale: Option<Scale>,
    /// What each surface still owes the screen. A present the heap refuses
    /// puts back what it could not draw, so a refusal can never leave a
    /// surface stale with nothing left to say so.
    owed: TaskbarRepaint,
}

impl TaskbarPresenter {
    /// A presenter that has not yet placed any window.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            bar: None,
            popup: Rising::DOWN,
            picker: None,
            notifications: Rising::DOWN,
            readout: None,
            sound: None,
            network: None,
            wifi: None,
            presented_scale: None,
            owed: TaskbarRepaint::NONE,
        }
    }

    /// The compositor window currently showing the bar, or `None` before the
    /// first successful [`present`](Self::present).
    #[must_use]
    pub const fn bar_window(&self) -> Option<WindowId> {
        self.bar
    }

    /// The compositor window currently showing the open program-library
    /// popup, or `None` when it is closed (or before its first presentation).
    #[must_use]
    pub const fn popup_window(&self) -> Option<WindowId> {
        self.popup.window
    }

    /// The compositor window currently showing the open hover window
    /// picker, or `None` while it is closed (or before its first
    /// presentation).
    #[must_use]
    pub const fn picker_window(&self) -> Option<WindowId> {
        self.picker
    }

    /// The compositor window currently showing the notification popover, or
    /// `None` when no notification is raised (or before its first
    /// presentation).
    #[must_use]
    pub const fn notifications_window(&self) -> Option<WindowId> {
        self.notifications.window
    }

    /// The compositor window currently showing the Switchboard capsule's
    /// instrument readout, or `None` while it is collapsed (or before its
    /// first presentation).
    #[must_use]
    pub const fn readout_window(&self) -> Option<WindowId> {
        self.readout
    }

    /// The compositor window currently showing the network readout, or
    /// `None` while the pointer is not holding it open.
    #[must_use]
    pub const fn network_window(&self) -> Option<WindowId> {
        self.network
    }

    /// Whether `window` is one of the surfaces this presenter placed: the bar
    /// itself, or any of the popups and popovers it opens.
    ///
    /// Only the presenter knows which compositor window each taskbar surface
    /// *is* — the taskbar model knows their geometry and nothing more — so
    /// this is the one place that answer is given. The session's input router
    /// asks it of whatever the compositor finds on top at the pointer: `false`
    /// means something else is drawn over the bar there, and the press belongs
    /// to that instead ([`SessionInputRouter::handle`]).
    ///
    /// [`SessionInputRouter::handle`]: crate::SessionInputRouter::handle
    #[must_use]
    pub fn owns_window(&self, window: WindowId) -> bool {
        [
            self.bar,
            self.popup.window,
            self.picker,
            self.notifications.window,
            self.readout,
            self.sound,
            self.network,
            self.wifi,
        ]
        .into_iter()
        .flatten()
        .any(|placed| placed == window)
    }

    /// Bring the compositor up to date with the taskbar's current model and
    /// its owned theme, repainting only what `parts` says each surface owes.
    ///
    /// The bar is repainted and re-placed at [`BarLayout::bar`]'s origin,
    /// rounded with [`BarLayout::corner_radius`]. If the program-library
    /// popup is open it is painted and presented above the bar at
    /// [`LibraryLayout::panel`]'s origin, rounded with
    /// [`LibraryLayout::corner_radius`]; when the popup is closed any popup
    /// window is removed.
    ///
    /// Repainting only what is owed is what keeps a pointer crossing the bar
    /// cheap, and it is scoped twice over. Naming the *surface* means the
    /// others are not re-rendered or re-pushed at all: re-rendering every one
    /// costs milliseconds and damages a window rectangle each, where the
    /// popover alone costs a fraction of that and damages one. Naming the
    /// *rectangles* on it means a surface already on screen keeps its pixels
    /// and only those rectangles are painted into the buffer it holds, so the
    /// compositor marks the control that changed instead of the window's whole
    /// bounds — which for a slot taking the pointer's wash is its own 1600
    /// pixels rather than the bar's 40 560, over a frosted backdrop that would
    /// otherwise be re-blurred.
    ///
    /// A surface with no window yet is always presented, whatever it owes, so
    /// the first paint after startup (or after a [`teardown`](Self::teardown))
    /// puts everything on screen. A change of desktop density is the one input
    /// the taskbar's own account cannot see — the scale belongs to the output,
    /// not the model — and it invalidates every rectangle owed, since each was
    /// measured at the old density, so it repaints everything.
    ///
    /// `artwork` is the shipped raster-icon lookup the bar draws its
    /// launcher and application icons from; every slot falls back to its
    /// built-in glyph when the lookup has nothing, so a system with no
    /// installed graphics still presents a complete bar.
    ///
    /// Fails closed: a paint whose pixels cannot be allocated leaves the
    /// existing on-screen window untouched **and keeps what that surface
    /// owed**, so the next present draws it rather than reporting a stale
    /// surface as current.
    ///
    /// [`BarLayout::bar`]: tairix_taskbar::BarLayout::bar
    /// [`BarLayout::corner_radius`]: tairix_taskbar::BarLayout::corner_radius
    /// [`LibraryLayout::panel`]: tairix_taskbar::LibraryLayout::panel
    /// [`LibraryLayout::corner_radius`]: tairix_taskbar::LibraryLayout::corner_radius
    pub fn present(
        &mut self,
        compositor: &mut Compositor,
        renderer: &mut TaskbarRenderer,
        taskbar: &Taskbar,
        parts: TaskbarRepaint,
        artwork: &mut dyn IconArtwork,
    ) {
        // The desktop density belongs to the output the bar is on, so it is
        // read from the compositor here and laid out at present time — a
        // runtime DPI change re-presents the bar at the new scale with no
        // taskbar state to update.
        let scale = compositor.scale();
        self.owed |= parts;
        if self.presented_scale != Some(scale) {
            // Every rectangle owed was measured at the old density, so none of
            // them describes a pixel of the surfaces about to be laid out.
            self.owed |= TaskbarRepaint::ALL;
        }
        self.presented_scale = Some(scale);
        let owed = core::mem::take(&mut self.owed);
        if due(&owed.bar, self.bar)
            && !self.present_bar(compositor, renderer, taskbar, scale, artwork, &owed.bar)
        {
            self.owed.bar.merge(owed.bar);
        }
        if !self.present_popup(compositor, renderer, taskbar, scale, &owed.library) {
            self.owed.library.merge(owed.library);
        }
        if due(&owed.picker, self.picker)
            && !self.present_picker(compositor, renderer, taskbar, scale, &owed.picker)
        {
            self.owed.picker.merge(owed.picker);
        }
        if !self.present_notifications(compositor, renderer, taskbar, scale, &owed.notifications) {
            self.owed.notifications.merge(owed.notifications);
        }
        if due(&owed.readout, self.readout)
            && !self.present_readout(compositor, renderer, taskbar, scale, &owed.readout)
        {
            self.owed.readout.merge(owed.readout);
        }
        if due(&owed.sound, self.sound)
            && !self.present_sound(compositor, renderer, taskbar, scale, &owed.sound)
        {
            self.owed.sound.merge(owed.sound);
        }
        if due(&owed.network, self.network)
            && !self.present_network(compositor, renderer, taskbar, scale, &owed.network)
        {
            self.owed.network.merge(owed.network);
        }
        if due(&owed.wifi, self.wifi)
            && !self.present_wifi(compositor, renderer, taskbar, scale, artwork, &owed.wifi)
        {
            self.owed.wifi.merge(owed.wifi);
        }
    }

    /// Remove the bar, popup, picker, and popover windows from `compositor`
    /// and forget them, so a later [`present`](Self::present) starts fresh.
    /// Tearing the desktop session down leaves no orphaned windows behind.
    pub fn teardown(&mut self, compositor: &mut Compositor) {
        self.presented_scale = None;
        self.owed = TaskbarRepaint::NONE;
        if let Some(id) = self.wifi.take() {
            compositor.remove(id);
        }
        if let Some(id) = self.network.take() {
            compositor.remove(id);
        }
        if let Some(id) = self.sound.take() {
            compositor.remove(id);
        }
        if let Some(id) = self.readout.take() {
            compositor.remove(id);
        }
        self.notifications.take_down(compositor);
        if let Some(id) = self.picker.take() {
            compositor.remove(id);
        }
        self.popup.take_down(compositor);
        if let Some(id) = self.bar.take() {
            compositor.remove(id);
        }
    }

    /// Repaint what the bar owes and present it, leaving the existing window
    /// untouched if the pixels cannot be allocated. Reports whether it was
    /// drawn.
    fn present_bar(
        &mut self,
        compositor: &mut Compositor,
        renderer: &mut TaskbarRenderer,
        taskbar: &Taskbar,
        scale: Scale,
        artwork: &mut dyn IconArtwork,
        owed: &Repaint,
    ) -> bool {
        let layout = taskbar.layout(scale);
        let placed = place(
            compositor,
            self.bar,
            (layout.bar.origin, (layout.bar.width, layout.bar.height)),
            owed,
            Look::bar(layout.corner_radius, taskbar.theme().backdrop_blur()),
            |surface, rects| renderer.paint(taskbar, scale, artwork, surface, rects),
        );
        if let Some(id) = placed {
            self.bar = Some(id);
        }
        placed.is_some()
    }

    /// Present the program-library popup where its motion stands
    /// ([`Rising::present`]), taken down once it is closed and gone.
    fn present_popup(
        &mut self,
        compositor: &mut Compositor,
        renderer: &mut TaskbarRenderer,
        taskbar: &Taskbar,
        scale: Scale,
        owed: &Repaint,
    ) -> bool {
        let library = taskbar.library();
        let up = library.is_open() || library.is_departing();
        self.popup.present(
            (compositor, taskbar.theme().backdrop_blur()),
            up.then(|| (library.placement(), library.is_departing())),
            owed,
            || Some(taskbar.library_layout(scale)),
            |layout, rise| (layout.placed_at(rise), layout.panel, layout.corner_radius),
            |layout, surface, rects| renderer.paint_library(taskbar, layout, scale, surface, rects),
        )
    }

    /// Present the hover window picker while it is open, or remove it once
    /// closed.
    ///
    /// The picker opens outward from the hovered application's slot at
    /// [`PickerLayout::panel`]'s origin, rounded with
    /// [`PickerLayout::corner_radius`]. Fails closed like the others: a
    /// render whose surface cannot be allocated leaves the existing window
    /// untouched.
    ///
    /// [`PickerLayout::panel`]: tairix_taskbar::PickerLayout::panel
    /// [`PickerLayout::corner_radius`]: tairix_taskbar::PickerLayout::corner_radius
    fn present_picker(
        &mut self,
        compositor: &mut Compositor,
        renderer: &mut TaskbarRenderer,
        taskbar: &Taskbar,
        scale: Scale,
        owed: &Repaint,
    ) -> bool {
        present_popover(
            &mut self.picker,
            compositor,
            taskbar,
            taskbar.picker_layout(scale),
            |layout| (layout.panel, layout.corner_radius),
            owed,
            |layout, surface, rects| renderer.paint_picker(taskbar, layout, scale, surface, rects),
        )
    }

    /// Present the notification popover where its motion stands
    /// ([`Rising::present`]), taken down once no notification is left in it.
    fn present_notifications(
        &mut self,
        compositor: &mut Compositor,
        renderer: &mut TaskbarRenderer,
        taskbar: &Taskbar,
        scale: Scale,
        owed: &Repaint,
    ) -> bool {
        let notifications = taskbar.notifications();
        let up = notifications.has_notifications();
        self.notifications.present(
            (compositor, taskbar.theme().backdrop_blur()),
            up.then(|| (notifications.placement(), notifications.is_departing())),
            owed,
            || taskbar.notifications_layout(scale),
            |layout, rise| (layout.placed_at(rise), layout.panel, layout.corner_radius),
            |layout, surface, rects| {
                renderer.paint_notifications(taskbar, layout, scale, surface, rects);
            },
        )
    }

    /// Present the Switchboard capsule's instrument readout while it is
    /// expanded (hovered or keyboard-focused), or remove it once collapsed.
    ///
    /// The readout opens outward from the capsule's slot at
    /// [`ReadoutLayout::panel`]'s origin, rounded with
    /// [`ReadoutLayout::corner_radius`]. Fails closed like the others: a
    /// render whose surface cannot be allocated leaves the existing window
    /// untouched.
    ///
    /// [`ReadoutLayout::panel`]: tairix_taskbar::ReadoutLayout::panel
    /// [`ReadoutLayout::corner_radius`]: tairix_taskbar::ReadoutLayout::corner_radius
    fn present_readout(
        &mut self,
        compositor: &mut Compositor,
        renderer: &mut TaskbarRenderer,
        taskbar: &Taskbar,
        scale: Scale,
        owed: &Repaint,
    ) -> bool {
        present_popover(
            &mut self.readout,
            compositor,
            taskbar,
            taskbar.tray_readout_layout(scale),
            |layout| (layout.panel, layout.corner_radius),
            owed,
            |layout, surface, rects| {
                renderer.paint_tray_readout(taskbar, layout, scale, surface, rects);
            },
        )
    }

    /// Present the volume panel while it is open beside the volume signal, or
    /// remove it once closed. Fails closed like the others.
    fn present_sound(
        &mut self,
        compositor: &mut Compositor,
        renderer: &mut TaskbarRenderer,
        taskbar: &Taskbar,
        scale: Scale,
        owed: &Repaint,
    ) -> bool {
        present_popover(
            &mut self.sound,
            compositor,
            taskbar,
            taskbar.sound_layout(scale),
            |layout| (layout.panel, layout.corner_radius),
            owed,
            |layout, surface, rects| renderer.paint_sound(taskbar, layout, scale, surface, rects),
        )
    }

    /// Present the Wi-Fi panel while it is open beside the network signal, or
    /// remove it once closed. Fails closed like the others.
    fn present_wifi(
        &mut self,
        compositor: &mut Compositor,
        renderer: &mut TaskbarRenderer,
        taskbar: &Taskbar,
        scale: Scale,
        artwork: &mut dyn IconArtwork,
        owed: &Repaint,
    ) -> bool {
        present_popover(
            &mut self.wifi,
            compositor,
            taskbar,
            taskbar.wifi_layout(scale),
            |layout| (layout.panel, layout.corner_radius),
            owed,
            |layout, surface, rects| {
                renderer.paint_wifi(taskbar, layout, scale, artwork, surface, rects);
            },
        )
    }

    /// Present the network readout while the pointer holds it open, or remove
    /// it once it closes. Fails closed like the others.
    fn present_network(
        &mut self,
        compositor: &mut Compositor,
        renderer: &mut TaskbarRenderer,
        taskbar: &Taskbar,
        scale: Scale,
        owed: &Repaint,
    ) -> bool {
        present_popover(
            &mut self.network,
            compositor,
            taskbar,
            taskbar.network_readout_layout(scale),
            |layout| (layout.panel, layout.corner_radius),
            owed,
            |layout, surface, rects| {
                renderer.paint_network_readout(taskbar, layout, scale, surface, rects);
            },
        )
    }
}

/// Where a popover's motion stands: its rise and strength, and whether it is
/// departing.
type Standing = ((i32, u8), bool);

/// A popover that rises into place and sinks away: its window, and how its
/// motion stood when it was last placed.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct Rising {
    window: Option<WindowId>,
    placed: Option<Standing>,
}

impl Rising {
    /// No window yet.
    const DOWN: Self = Self {
        window: None,
        placed: None,
    };

    /// Present the popover while it is `up`, where its motion stands: placed
    /// and painted while open, moved and faded with the pixels it has while it
    /// is departing — catching no pointer, since nothing on it acts any more —
    /// and its window removed once it is neither.
    ///
    /// A frame of its motion changes where and how strongly it is composited
    /// and nothing it draws, so it costs a placement and no paint; one that
    /// owes nothing to a window already placed there lays nothing out.
    /// `frame` answers a layout's origin at a rise, its panel and its corner
    /// radius. A render whose surface cannot be allocated leaves the window
    /// untouched, and answers so.
    fn present<L>(
        &mut self,
        (compositor, blur_px): (&mut Compositor, u16),
        up: Option<Standing>,
        owed: &Repaint,
        layout: impl FnOnce() -> Option<L>,
        frame: impl FnOnce(&L, i32) -> (Point, Rect, u32),
        paint: impl FnOnce(&L, &mut Surface, &[Rect]),
    ) -> bool {
        let Some(((rise, opacity), departing)) = up else {
            self.take_down(compositor);
            return true;
        };
        let existing = self.window.filter(|&id| compositor.window(id).is_some());
        let paints = !departing && (!owed.is_clean() || existing.is_none());
        if !paints && (existing.is_none() || self.placed == up) {
            return true;
        }
        let Some(layout) = layout() else {
            self.take_down(compositor);
            return true;
        };
        let (origin, panel, radius) = frame(&layout, rise);
        let placed = if paints {
            place(
                compositor,
                existing,
                (origin, (panel.width, panel.height)),
                owed,
                Look::popover(radius, blur_px),
                |surface, rects| paint(&layout, surface, rects),
            )
        } else {
            existing.inspect(|&id| {
                compositor.move_window(id, origin);
            })
        };
        let Some(id) = placed else {
            return false;
        };
        compositor.set_opacity(id, opacity);
        let catch = if departing {
            PointerCatch::None
        } else {
            PointerCatch::Bounds
        };
        compositor.set_pointer_catch(id, catch);
        self.window = Some(id);
        self.placed = up;
        true
    }

    /// Its window removed.
    fn take_down(&mut self, compositor: &mut Compositor) {
        if let Some(id) = self.window.take() {
            compositor.remove(id);
        }
        self.placed = None;
    }
}

/// Present a popover laid out as `layout` — its panel and corner radius as
/// `frame` reads them — in the window `slot` holds, painted by `paint` from
/// that one layout, or remove that window once there is no layout. Fails
/// closed like the others: a render whose surface cannot be allocated leaves
/// the existing window untouched.
fn present_popover<L>(
    slot: &mut Option<WindowId>,
    compositor: &mut Compositor,
    taskbar: &Taskbar,
    layout: Option<L>,
    frame: impl FnOnce(&L) -> (Rect, u32),
    owed: &Repaint,
    paint: impl FnOnce(&L, &mut Surface, &[Rect]),
) -> bool {
    let Some(layout) = layout else {
        if let Some(id) = slot.take() {
            compositor.remove(id);
        }
        return true;
    };
    let (panel, radius) = frame(&layout);
    let placed = place(
        compositor,
        *slot,
        (panel.origin, (panel.width, panel.height)),
        owed,
        Look::popover(radius, taskbar.theme().backdrop_blur()),
        |surface, rects| paint(&layout, surface, rects),
    );
    if let Some(id) = placed {
        *slot = Some(id);
    }
    placed.is_some()
}

/// Whether a chrome surface is due a present: it owes pixels, or it has no
/// window yet.
///
/// A surface with nothing on screen is presented whatever its account says, so
/// the first paint after startup (or after a [`teardown`]) puts everything up.
///
/// [`teardown`]: TaskbarPresenter::teardown
fn due(owed: &Repaint, window: Option<WindowId>) -> bool {
    !owed.is_clean() || window.is_none()
}

/// How a chrome surface is put on screen: the corners its plate rounds itself
/// by, the blur behind it in logical pixels (`0` for a surface that covers
/// what is behind it), and whether it floats over what lies beneath.
#[derive(Copy, Clone)]
struct Look {
    corners: Corners,
    blur_px: u16,
    casts_shadow: bool,
}

impl Look {
    /// The bar: part of the desktop's edge rather than a surface raised over
    /// anything, so it casts no shadow.
    const fn bar(radius: u32, blur_px: u16) -> Self {
        Self {
            corners: Corners::painted(radius),
            blur_px,
            casts_shadow: false,
        }
    }

    /// A popover the bar opens: floating over the desktop and whatever windows
    /// lie beneath it, so it casts one.
    const fn popover(radius: u32, blur_px: u16) -> Self {
        Self {
            corners: Corners::painted(radius),
            blur_px,
            casts_shadow: true,
        }
    }
}

/// Repaint what a chrome surface owes into the compositor window it already
/// has, or add a new one painted whole, and give it the [`Look`] it is placed
/// with. Returns the window's id, or `None` when the pixels could not be
/// allocated.
///
/// **A surface already on screen keeps its pixels and is repainted only where
/// it owes them.** That is the whole of this change's cost model: handing the
/// compositor a freshly rendered surface instead would allocate one, paint all
/// of it, and mark the window's entire bounds for recomposition — 1014 × 40
/// screen pixels for a 40 × 40 slot taking the pointer's wash, over a frosted
/// backdrop. `paint` receives the rectangles already clipped to the surface
/// and disjoint, in its own local pixels, and writes inside them and nowhere
/// else.
///
/// An `existing` id that the compositor no longer knows (the embedder removed
/// the window) is treated as absent, so the window is re-created rather than
/// the update being silently dropped. A window whose extent no longer matches
/// the layout is repainted whole into a buffer of the new size, however little
/// was owed — a buffer of the wrong size has nothing for a partial paint to
/// keep.
///
/// A caller states the look here rather than after placing, so a surface can
/// never be shown for a frame wearing the frosting or the shadow of whatever
/// was last placed.
fn place(
    compositor: &mut Compositor,
    existing: Option<WindowId>,
    placement: (Point, (u32, u32)),
    owed: &Repaint,
    look: Look,
    paint: impl FnOnce(&mut Surface, &[Rect]),
) -> Option<WindowId> {
    let (origin, (width, height)) = placement;
    let id = if let Some(id) = existing.filter(|id| compositor.window(*id).is_some()) {
        // Moved before it is painted, so the rectangles the repaint marks are
        // the ones the surface now occupies.
        compositor.move_window(id, origin);
        if !compositor.repaint_window(id, (width, height), &owed.area(width, height), paint) {
            return None;
        }
        id
    } else {
        let mut pixels = Surface::new(width, height)?;
        paint(&mut pixels, &[Rect::new(0, 0, width, height)]);
        compositor.add_window(origin, pixels)
    };
    compositor.set_corners(id, look.corners);
    compositor.set_backdrop_blur(id, look.blur_px);
    compositor.set_casts_shadow(id, look.casts_shadow);
    Some(id)
}
