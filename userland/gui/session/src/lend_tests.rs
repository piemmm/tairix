//! The display's frames lent to the window that has the screen, and had back: over a
//! real window engine and compositor, on a display and a kernel standing in for
//! theirs.

use alloc::vec;
use alloc::vec::Vec;

use tairix_abi::display_ipc::{BufferGrant, LentFrame};
use tairix_abi::driver::display::{
    AccelCaps, AccelLayer, DamageRect, DisplayFormat, DisplayMode, DisplayPower,
};
use tairix_abi::reply::decode_status_reply;
use tairix_abi::window_ipc::{decode_lent_regions_reply, LentRegions, WindowRequest};
use tairix_display::{Base, BaseFrame, DrawInPlace, Presenter};
use tairix_fuzzseed::Prng;
use tairix_window::frames::FRAME_COUNT;
use tairix_wm::{CaptureTap, Color, Point, Presentation, Rect, Region, Surface, WindowSizeState};

use super::*;
use crate::tests::{whole, window_owner};
use crate::windows::tests::FateRig;

/// The desktop's output, which its one fullscreen window's frames are shaped as.
const OUTPUT: DisplayMode = DisplayMode {
    width_px: 640,
    height_px: 480,
    stride_bytes: 640 * 4,
    format: DisplayFormat::Rgba8888,
};
/// The process whose window it is.
const APP: u8 = 1;
/// Between two frames of the desktop.
const FRAME_NS: u64 = 16_000_000;

/// A display that shows one layer, over a frame composited for it or over nothing: so
/// a window over the fullscreen one has that composited.
struct Panel {
    next: u32,
    buffers: Vec<(BufferId, Vec<u8>)>,
    /// What the last present named, and the one before while the last has yet to
    /// reach the screen.
    shown: Vec<BufferId>,
    leaving: Vec<BufferId>,
    /// Every set lent, and why the next is not.
    lent: Vec<[BufferId; LENT_FRAMES]>,
    refuses: Option<DriverError>,
    lends: bool,
    /// Its own frame, drawn in place, where it takes no layers.
    drawn: Option<Vec<u8>>,
}

impl Panel {
    fn new() -> Self {
        Self {
            next: 1,
            buffers: Vec::new(),
            shown: Vec::new(),
            leaving: Vec::new(),
            lent: Vec::new(),
            refuses: None,
            lends: true,
            drawn: None,
        }
    }

    /// One that takes no layers, and is drawn in place.
    fn without_layers() -> Self {
        Self {
            drawn: Some(blank()),
            ..Self::new()
        }
    }

    fn buffer(&mut self) -> BufferId {
        let id = BufferId::new(self.next).expect("not zero");
        self.next += 1;
        self.buffers.push((id, blank()));
        id
    }

    fn show(&mut self, named: Vec<BufferId>) {
        self.leaving = core::mem::replace(&mut self.shown, named);
    }

    /// The last present reaches the screen.
    fn flip(&mut self) {
        self.leaving.clear();
    }

    /// How many of the buffers it ever lent it holds still.
    fn out(&self) -> usize {
        let lent = self.lent.iter().flatten();
        lent.filter(|id| self.holds(**id)).count()
    }
}

impl Presenter for Panel {
    fn mode(&self) -> DisplayMode {
        OUTPUT
    }

    fn ready(&self) -> bool {
        true
    }

    fn present(&mut self, _: &[u8], _: &[DamageRect]) -> Result<(), DriverError> {
        self.show(Vec::new());
        Ok(())
    }

    fn present_drawn(
        &mut self,
        damage: &Region,
        draw: &mut DrawInPlace<'_>,
    ) -> Result<(), DriverError> {
        let frame = self.drawn.as_mut().ok_or(DriverError::Unsupported)?;
        draw(frame, OUTPUT.stride_bytes, damage)?;
        self.show(Vec::new());
        Ok(())
    }

    fn set_power(&mut self, _: DisplayPower) -> Result<(), DriverError> {
        Ok(())
    }

    fn layers(&mut self) -> Option<&mut dyn LayerPresenter> {
        Some(self)
    }
}

impl LayerPresenter for Panel {
    fn caps(&self) -> AccelCaps {
        AccelCaps {
            max_layers: 2,
            max_width_px: 1024,
            max_height_px: 1024,
            per_layer_opacity: false,
            hw_scaling: false,
            band_free_blend: false,
        }
    }

    fn alloc(&mut self, _: u32, _: u32) -> Result<BufferId, DriverError> {
        Ok(self.buffer())
    }

    fn free(&mut self, id: BufferId) -> Result<(), DriverError> {
        let at = self.buffers.iter().position(|(held, _)| *held == id);
        let lent = self.lent.iter().flatten().any(|lent| *lent == id);
        assert!(!(lent && self.reads(id)), "freed as the display reads it");
        self.buffers.remove(at.ok_or(DriverError::NotFound)?);
        Ok(())
    }

    fn holds(&self, id: BufferId) -> bool {
        self.buffers.iter().any(|(held, _)| *held == id)
    }

    fn reads(&self, id: BufferId) -> bool {
        self.shown.contains(&id) || self.leaving.contains(&id)
    }

    fn lends(&self) -> bool {
        self.lends
    }

    fn lend(&mut self) -> Result<LentFrames, DriverError> {
        assert_eq!(self.out(), 0, "one set at a time");
        if let Some(refused) = self.refuses {
            return Err(refused);
        }
        let buffers = core::array::from_fn(|_| self.buffer());
        self.lent.push(buffers);
        Ok(LentFrames {
            stride_bytes: OUTPUT.stride_bytes,
            grantor: window_owner(0xD1),
            frames: buffers.map(|buffer| LentFrame {
                grant: BufferGrant {
                    buffer,
                    grant: u64::from(buffer.get()),
                },
                region: region(buffer),
            }),
        })
    }

    fn pixels(&mut self, id: BufferId) -> Option<(&mut [u8], u32)> {
        let held = self.buffers.iter_mut().find(|(held, _)| *held == id)?;
        Some((held.1.as_mut_slice(), OUTPUT.stride_bytes))
    }

    fn settle(&mut self, id: BufferId, _: &[Rect]) -> Result<(), DriverError> {
        assert!(self.holds(id));
        Ok(())
    }

    fn present_layers(
        &mut self,
        base: Option<Base<'_, '_>>,
        layers: &[AccelLayer],
    ) -> Result<(), DriverError> {
        let drawn = matches!(
            base,
            Some(Base {
                frame: BaseFrame::Drawn { .. },
                ..
            })
        );
        if drawn || self.drawn.is_some() {
            return Err(DriverError::Unsupported);
        }
        assert!(layers.len() <= 1, "no more than it says it shows");
        let named: Vec<BufferId> = layers.iter().map(|layer| layer.buffer).collect();
        assert!(named.iter().all(|id| self.holds(*id)), "one it freed");
        self.show(named);
        Ok(())
    }
}

/// A frame's bytes, all nought.
fn blank() -> Vec<u8> {
    let len = usize::try_from(OUTPUT.stride_bytes * OUTPUT.height_px).expect("small");
    vec![0; len]
}

/// The region lent buffer `buffer` lies in.
fn region(buffer: BufferId) -> u64 {
    0x7000 + u64::from(buffer.get())
}

/// The kernel and the copying thread, each copy landing as the test has it.
#[derive(Default)]
struct Machine {
    granted: Vec<(u64, ProcId)>,
    refuses: Option<Errno>,
    answers: Vec<Result<LentRegions, Errno>>,
    copying: Option<SharedFrame>,
    landed: Option<FrameCopy>,
    /// Memory for no copy.
    full: bool,
}

impl Machine {
    /// The copy asked for is made, answering whether one was.
    fn land(&mut self) -> bool {
        let Some(frame) = self.copying.take() else {
            return false;
        };
        let copy = frame.copied().ok().filter(|_| !self.full);
        self.landed = Some((frame, copy));
        true
    }
}

impl LendingHost for Machine {
    fn grant(&mut self, region: u64, to: ProcId) -> Result<(), Errno> {
        if let Some(refused) = self.refuses {
            return Err(refused);
        }
        self.granted.push((region, to));
        Ok(())
    }

    fn reply(&mut self, _: u64, reply: &[u8]) {
        self.answers.push(decode_lent_regions_reply(reply));
    }

    fn copy(&mut self, frame: SharedFrame) {
        self.copying = Some(frame);
    }

    fn copied(&mut self) -> Option<FrameCopy> {
        self.landed.take()
    }
}

/// What the client's mailbox was sent.
#[derive(Default)]
struct Mailbox {
    events: Vec<WindowEvent>,
    full: bool,
}

impl EventSink for Mailbox {
    fn deliver(&mut self, _: u64, event: &WindowEvent) -> Result<(), Errno> {
        if self.full {
            return Err(Errno::WouldBlock);
        }
        self.events.push(*event);
        Ok(())
    }
}

/// A desktop whose one window on screen covers it.
struct Stage {
    rig: FateRig,
    window: u64,
    other: u64,
    wm: WindowId,
    panel: Panel,
    machine: Machine,
    mail: Mailbox,
    lender: FrameLender,
    now: u64,
    serial: u64,
    /// The window over it, while there is one.
    above: Option<WindowId>,
    /// A frame may reach the display.
    lit: bool,
}

impl Stage {
    fn new() -> Self {
        let stage = Self::on(Panel::new());
        assert_eq!(stage.rig.compositor.alone_on_layer(), Some(stage.wm));
        stage
    }

    fn on(panel: Panel) -> Self {
        Self::shaped(panel, OUTPUT)
    }

    /// Its windows' frames shaped as `mode`.
    fn shaped(panel: Panel, mode: DisplayMode) -> Self {
        let (rig, window, other) = FateRig::shaped(mode, u8::MAX);
        let wm = rig.windows.wm_id(window).expect("open");
        let mut stage = Self {
            rig,
            window,
            other,
            wm,
            panel,
            machine: Machine::default(),
            mail: Mailbox::default(),
            lender: FrameLender::new(),
            now: 1,
            serial: 0,
            above: None,
            lit: true,
        };
        stage.present_own();
        stage.fill(wm);
        stage.frame();
        stage
    }

    /// Window `wm` takes the whole screen.
    fn fill(&mut self, wm: WindowId) {
        let screen = self.rig.compositor.screen_rect();
        self.rig
            .compositor
            .set_window_size_state(wm, WindowSizeState::Fullscreen, screen)
            .expect("fullscreen");
    }

    /// The desktop's next frame, shown at once.
    fn frame(&mut self) {
        self.rig
            .compositor
            .present(&mut self.panel)
            .expect("presented");
        self.panel.flip();
    }

    /// The lender's turn, [`FRAME_NS`] after the last: whether a present was dropped.
    fn lend(&mut self) -> bool {
        self.now += FRAME_NS;
        self.lender.turn(
            (&mut self.rig.server, &mut self.mail),
            (&mut self.rig.compositor, &mut self.rig.windows),
            self.panel.layers(),
            &mut self.machine,
            (self.now, self.lit),
        )
    }

    /// A turn of the session's loop.
    fn turn(&mut self) -> bool {
        if self.lit {
            self.frame();
        }
        self.lend()
    }

    /// What the client was told since last asked.
    fn told(&mut self) -> Vec<WindowEvent> {
        core::mem::take(&mut self.mail.events)
    }

    /// The window's client calls for the frames it was offered.
    fn ask(&mut self) {
        let take = WindowRequest::TakeFrames {
            window_id: self.window,
        };
        assert_eq!(self.rig.ask(&take), None, "the session's to answer");
    }

    /// The answer it had.
    fn answer(&mut self) -> Result<LentRegions, Errno> {
        self.machine.answers.pop().expect("answered")
    }

    /// Its client is offered the display's frames, and lent them.
    fn borrow(&mut self) -> LentRegions {
        self.turn();
        let window_id = self.window;
        assert_eq!(self.told(), [WindowEvent::FramesOffered { window_id }]);
        self.ask();
        self.turn();
        self.answer().expect("lent")
    }

    /// Record a present of frame `index` of the window's, never shown yet.
    fn record(&mut self, index: u32) {
        self.serial += 1;
        let present = WindowRequest::Present {
            window_id: self.window,
            frame_index: index,
            serial: self.serial,
            damage: whole(&OUTPUT),
        };
        let reply = self.rig.serve(&present);
        decode_status_reply(&reply).expect("recorded");
    }

    /// Show the window's client's frame of its own.
    fn present_own(&mut self) {
        self.serial += 1;
        self.rig.present(self.window, self.serial);
    }

    /// Show the `at`th frame it was lent.
    fn present_lent(&mut self, at: u32) {
        self.record(FRAME_COUNT + at);
        self.rig.latch();
    }

    /// The window leaves the display, or is shown there again.
    fn hide(&mut self, hidden: bool) {
        self.rig.compositor.set_visible(self.wm, !hidden);
    }

    /// A window comes up over it, or goes.
    fn cover(&mut self, over: bool) {
        if let Some(above) = self.above.take() {
            assert!(self.rig.compositor.remove(above));
        }
        if over {
            let tile = Surface::filled(32, 32, Color::rgb(9, 9, 9).premultiply());
            let tile = tile.expect("a surface");
            self.above = Some(self.rig.compositor.add_window(Point::new(40, 40), tile));
        }
    }

    /// Whether the window's picture is one in the display's memory.
    fn in_lent_memory(&self) -> bool {
        self.rig.compositor.lent_frame(self.wm).is_some()
    }
}

/// The window that has the screen is offered the display's frames, once, and as its
/// client asks is lent them: each region granted to it, and each buffer shown where
/// it lies.
#[test]
fn the_window_that_has_the_screen_is_lent_the_displays_frames() {
    let mut stage = Stage::new();
    let lent = stage.borrow();
    assert_eq!(lent.set, 1);
    assert_eq!(lent.stride_bytes, OUTPUT.stride_bytes);
    let [buffers] = stage.panel.lent[..] else {
        panic!("one set");
    };
    assert_eq!(lent.regions, buffers.map(region));
    let granted = lent.regions.map(|region| (region, window_owner(APP)));
    assert_eq!(stage.machine.granted, granted);
    for (at, buffer) in (0..).zip(buffers) {
        stage.present_lent(at);
        assert!(!stage.turn());
        assert_eq!(stage.panel.shown, [buffer]);
    }
    stage.now += 3 * AGAIN_NS;
    stage.turn();
    assert!(stage.told().is_empty(), "and it keeps them");
    assert!(stage.machine.copying.is_none());
}

/// A window that comes up over it takes nothing from it: what is under that is composed
/// from the frames where they lie, its client goes on drawing in them, and uncovered it
/// is shown them as they lie again.
#[test]
fn a_window_covered_keeps_the_frames() {
    let mut stage = Stage::new();
    stage.borrow();
    stage.present_lent(0);
    stage.turn();
    let [buffers] = stage.panel.lent[..] else {
        panic!("one set");
    };
    stage.cover(true);
    for at in [1, 2, 0] {
        stage.present_lent(at);
        assert!(!stage.turn());
        let shown = &stage.panel.shown;
        assert!(!buffers.iter().any(|lent| shown.contains(lent)), "composed");
        assert!(stage.in_lent_memory());
    }
    stage.cover(false);
    stage.turn();
    assert_eq!(stage.panel.shown, [buffers[0]]);
    assert!(stage.told().is_empty() && stage.machine.copying.is_none());
    assert_eq!(stage.rig.server.frames_lent(), Some((stage.window, 1)));
}

/// A window off the display gives the frames back: its client is told it has them no
/// more, they are freed as the display is done with them, and its picture is had out of
/// their memory, for another window that has the screen to be lent it.
#[test]
fn a_window_off_the_display_gives_the_frames_back() {
    let mut stage = Stage::new();
    stage.borrow();
    stage.present_lent(0);
    stage.turn();
    let window_id = stage.window;
    let other = stage.other;
    let wm = stage.rig.windows.wm_id(other).expect("open");
    stage.rig.present(other, 1);
    stage.fill(wm);
    assert!(!stage.turn(), "nothing it presented was dropped");
    let taken = WindowEvent::FramesTaken { window_id, set: 1 };
    assert_eq!(stage.told(), [taken]);
    assert_eq!(stage.rig.server.frames_lent(), None);
    assert_eq!(stage.panel.out(), 0);
    stage.now += AGAIN_NS;
    stage.turn();
    assert!(stage.told().is_empty(), "its memory is held still");

    assert!(stage.in_lent_memory() && stage.machine.land());
    stage.turn();
    assert!(!stage.in_lent_memory());
    let offered = WindowEvent::FramesOffered { window_id: other };
    assert_eq!(stage.told(), [offered]);
}

/// A window hidden is as far off the display, the frame it showed freed once that has
/// moved on from it, and is offered frames again once it is back: no oftener than once a
/// second.
#[test]
fn a_window_hidden_gives_the_frames_back_and_is_offered_them_again() {
    let mut stage = Stage::new();
    stage.borrow();
    stage.present_lent(0);
    stage.turn();
    stage.hide(true);
    let presented = stage.rig.compositor.present(&mut stage.panel);
    presented.expect("presented");
    stage.lend();
    let window_id = stage.window;
    let taken = WindowEvent::FramesTaken { window_id, set: 1 };
    assert_eq!(stage.told(), [taken]);
    assert_eq!(stage.panel.out(), 1, "but the one it reads");
    stage.panel.flip();
    stage.lend();
    assert_eq!(stage.panel.out(), 0);
    assert!(stage.machine.land());
    stage.hide(false);
    stage.turn();
    assert_eq!(stage.rig.compositor.alone_on_layer(), Some(stage.wm));
    assert!(stage.told().is_empty());
    stage.now += AGAIN_NS;
    stage.turn();
    assert_eq!(stage.told(), [WindowEvent::FramesOffered { window_id }]);
}

/// With no memory for a copy the picture stays where it lies, and another is asked for a
/// second later: nothing is lent meanwhile, since the display's memory is held.
#[test]
fn a_copy_no_memory_was_had_for_is_tried_again() {
    let mut stage = Stage::new();
    stage.borrow();
    stage.present_lent(0);
    stage.turn();
    stage.machine.full = true;
    stage.hide(true);
    stage.turn();
    assert!(stage.machine.land());
    stage.turn();
    let failed = stage.now;
    stage.hide(false);
    while stage.now + FRAME_NS < failed + AGAIN_NS {
        stage.turn();
        assert!(stage.in_lent_memory() && stage.machine.copying.is_none());
    }
    assert_eq!(stage.panel.out(), 0);
    stage.told();
    stage.machine.full = false;
    stage.turn();
    assert!(stage.machine.land(), "asked for again");
    stage.turn();
    assert!(!stage.in_lent_memory());
    let window_id = stage.window;
    assert_eq!(stage.told(), [WindowEvent::FramesOffered { window_id }]);
}

/// A client that presents a frame of its own before the copy of its last lands is
/// shown that, and the copy goes to nobody.
#[test]
fn a_window_that_draws_again_needs_no_copy() {
    let mut stage = Stage::new();
    stage.borrow();
    stage.present_lent(0);
    stage.turn();
    stage.hide(true);
    stage.turn();
    stage.present_own();
    stage.turn();
    let before = stage.rig.compositor.frame_stats();
    assert!(stage.machine.land());
    stage.turn();
    assert!(!stage.in_lent_memory() && stage.machine.landed.is_none());
    assert_eq!(
        stage.rig.compositor.frame_stats(),
        before,
        "nothing is drawn"
    );
}

/// The copy of a picture its window drew over since lands as another's is asked for,
/// and is taken for none of it: that one's lands after it.
#[test]
fn a_copy_that_lands_late_is_not_taken_for_the_next() {
    let mut stage = Stage::new();
    stage.borrow();
    stage.present_lent(0);
    stage.turn();
    stage.hide(true);
    stage.turn();
    let late = stage.machine.copying.take().expect("asked for");
    stage.present_own();
    stage.hide(false);
    stage.turn();
    stage.turn();
    stage.now += AGAIN_NS;
    stage.turn();
    stage.told();
    stage.ask();
    stage.turn();
    stage.answer().expect("another set");
    stage.present_lent(0);
    stage.turn();
    stage.hide(true);
    let copy = late.copied().ok();
    stage.machine.landed = Some((late, copy));
    stage.turn();
    assert!(stage.in_lent_memory(), "that was of another");
    assert!(stage.machine.land(), "its own is asked for");
    stage.turn();
    assert!(!stage.in_lent_memory());
    assert!(stage.machine.copying.is_none(), "once");
    assert_eq!(stage.panel.out(), 0);
}

/// What was presented of the frames and never shown is owed its fate as they are
/// taken: unseen.
#[test]
fn a_present_the_frames_end_dropped_is_told_it_was_never_seen() {
    let mut stage = Stage::new();
    stage.borrow();
    stage.present_lent(0);
    stage.turn();
    stage.record(FRAME_COUNT + 1);
    stage.hide(true);
    assert!(stage.turn(), "one was dropped");
    stage.rig.windows.time_unseen(77);
    let unseen = WindowEvent::FramePresented {
        window_id: stage.window,
        serial: stage.serial,
        at_ns: 77,
        shown: false,
    };
    assert_eq!(stage.rig.windows.take_owed_events(), [unseen]);
}

/// A client whose device cannot draw in them gives them back, and is offered no more;
/// another that takes the screen is.
#[test]
fn a_client_that_gives_the_frames_back_is_not_offered_them_again() {
    let mut stage = Stage::new();
    let set = stage.borrow().set;
    let give = WindowRequest::ReturnFrames {
        window_id: stage.window,
        set,
    };
    let reply = stage.rig.serve(&give);
    assert_eq!(decode_status_reply(&reply), Ok(()));
    stage.turn();
    assert_eq!(stage.panel.out(), 0);
    assert!(stage.machine.copying.is_none(), "it showed none");
    stage.now += 5 * AGAIN_NS;
    stage.turn();
    assert!(stage.told().is_empty());

    let other = stage.other;
    let wm = stage.rig.windows.wm_id(other).expect("open");
    stage.rig.present(other, 1);
    stage.fill(wm);
    stage.turn();
    assert_eq!(
        stage.told(),
        [WindowEvent::FramesOffered { window_id: other }]
    );
}

/// A client that gives each set back and asks for another has the display make no more
/// than one a second.
#[test]
fn no_more_than_a_set_is_made_in_a_second() {
    let mut stage = Stage::new();
    let made = stage.now;
    let set = stage.borrow().set;
    let give = WindowRequest::ReturnFrames {
        window_id: stage.window,
        set,
    };
    decode_status_reply(&stage.rig.serve(&give)).expect("given back");
    while stage.now + 2 * FRAME_NS < made + AGAIN_NS {
        stage.ask();
        stage.turn();
        assert_eq!(stage.answer(), Err(Errno::Busy));
    }
    assert_eq!((stage.panel.lent.len(), stage.panel.out()), (1, 0));
    assert!(stage.told().is_empty(), "nor is it offered another");
    stage.now += AGAIN_NS;
    stage.ask();
    stage.turn();
    assert_eq!(stage.answer().map(|lent| lent.set), Ok(2));
}

/// An offer nobody takes up is not made again, and one the client was too far behind
/// to be sent is.
#[test]
fn an_offer_is_made_until_it_is_heard_and_then_once() {
    let mut stage = Stage::new();
    let offered = [WindowEvent::FramesOffered {
        window_id: stage.window,
    }];
    stage.mail.full = true;
    stage.turn();
    stage.mail.full = false;
    stage.turn();
    assert_eq!(stage.told(), offered);
    for _ in 0..3 {
        stage.now += AGAIN_NS;
        stage.turn();
    }
    assert!(stage.told().is_empty());
}

/// Nothing is offered of a display that lends nothing, nor to a window whose frames
/// it could not show as they lie.
#[test]
fn frames_are_offered_only_where_they_could_be_shown() {
    let mut stage = Stage::new();
    stage.panel.lends = false;
    stage.turn();
    stage.panel.lends = true;
    stage.cover(true);
    stage.turn();
    assert!(stage.told().is_empty());
    stage.cover(false);
    stage.turn();
    assert_eq!(stage.told().len(), 1);

    let swapped = DisplayMode {
        format: DisplayFormat::Bgra8888,
        ..OUTPUT
    };
    let mut stage = Stage::shaped(Panel::new(), swapped);
    assert_eq!(stage.rig.compositor.alone_on_layer(), Some(stage.wm));
    stage.turn();
    assert!(stage.told().is_empty(), "in another encoding");
}

/// A window a CPU lays has the screen and is offered nothing: that CPU reads its
/// client's own as well.
#[test]
fn a_window_the_display_takes_no_layer_of_is_offered_nothing() {
    let mut stage = Stage::on(Panel::without_layers());
    let shown = stage.rig.compositor.presentation();
    assert_eq!(shown, Some(Presentation::Promoted(stage.wm)));
    stage.turn();
    assert!(stage.told().is_empty());
}

/// A recording reads the frames where they lie, so a recorded window is lent them, and
/// keeps those it has as one begins.
#[test]
fn a_recorded_window_has_the_frames_too() {
    let mut stage = Stage::new();
    let area = stage.rig.compositor.screen_rect();
    let tap = || CaptureTap {
        area,
        ..CaptureTap::default()
    };
    stage.rig.compositor.arm_capture(tap()).expect("armed");
    stage.borrow();
    assert!(stage.rig.compositor.disarm_capture());
    stage.rig.compositor.arm_capture(tap()).expect("armed");
    stage.present_lent(1);
    stage.turn();
    assert_eq!(stage.panel.shown, [stage.panel.lent[0][1]]);
    assert!(stage.told().is_empty());
}

/// What a client asks for is judged as it asks: with another window over it by then
/// it is lent nothing, and the display is not asked.
#[test]
fn a_window_that_lost_the_screen_as_it_asked_is_lent_nothing() {
    let mut stage = Stage::new();
    stage.turn();
    stage.ask();
    stage.cover(true);
    stage.turn();
    assert_eq!(stage.answer(), Err(Errno::Stale));
    assert!(stage.panel.lent.is_empty());
}

/// A set some client still holds, or a refusal of the kernel's, leaves the window
/// presented as it was: its client is told why, and offered again later as it did
/// ask.
#[test]
fn a_set_that_cannot_be_had_is_asked_for_again_later() {
    let mut stage = Stage::new();
    stage.panel.refuses = Some(DriverError::Busy);
    stage.turn();
    stage.told();
    stage.ask();
    stage.turn();
    assert_eq!(stage.answer(), Err(Errno::WouldBlock));
    stage.turn();
    assert!(stage.told().is_empty());

    stage.panel.refuses = None;
    stage.machine.refuses = Some(Errno::LimitExceeded);
    stage.now += AGAIN_NS;
    stage.turn();
    assert_eq!(stage.told().len(), 1);
    stage.ask();
    stage.turn();
    assert_eq!(stage.answer(), Err(Errno::LimitExceeded));
    assert_eq!(stage.panel.out(), 0, "none of it is kept");
    assert_eq!(stage.rig.server.frames_lent(), None);
}

/// A session that loses its display has nothing to free there, and its window's
/// picture is had out of memory that goes with it.
#[test]
fn a_lost_display_ends_the_loan() {
    let mut stage = Stage::new();
    stage.borrow();
    stage.present_lent(0);
    stage.turn();
    let dropped = stage.lender.turn(
        (&mut stage.rig.server, &mut stage.mail),
        (&mut stage.rig.compositor, &mut stage.rig.windows),
        None,
        &mut stage.machine,
        (stage.now, true),
    );
    assert!(!dropped);
    let window_id = stage.window;
    assert_eq!(
        stage.told(),
        [WindowEvent::FramesTaken { window_id, set: 1 }]
    );
    assert!(stage.machine.land());
    // A new display took its place.
    stage.panel = Panel::new();
    stage.turn();
    assert!(!stage.in_lent_memory());
}

/// With the screen dark the display lets go of nothing it reads, so the window has none
/// of its frames until it is lit, and its client never waits on one.
#[test]
fn a_dark_screen_ends_the_loan_and_a_lit_one_offers_again() {
    let mut stage = Stage::new();
    stage.lit = false;
    stage.turn();
    assert!(stage.told().is_empty(), "none are offered in it");
    stage.lit = true;
    stage.turn();
    assert_eq!(stage.told().len(), 1);
    stage.ask();
    stage.lit = false;
    stage.turn();
    assert_eq!(stage.answer(), Err(Errno::NotSupported), "nor lent");
    stage.lit = true;
    stage.now += AGAIN_NS;
    stage.borrow();
    stage.present_lent(0);
    stage.turn();
    stage.lit = false;
    stage.turn();
    let window_id = stage.window;
    assert_eq!(
        stage.told(),
        [WindowEvent::FramesTaken { window_id, set: 1 }]
    );
    stage.now += 2 * AGAIN_NS;
    assert!(stage.machine.land());
    stage.turn();
    assert!(!stage.in_lent_memory());
    assert_eq!(stage.panel.out(), 1, "the one on the dark screen");

    stage.lit = true;
    stage.turn();
    assert_eq!(stage.panel.out(), 0);
    stage.turn();
    assert_eq!(stage.told(), [WindowEvent::FramesOffered { window_id }]);
}

/// Whatever becomes of the window, its client and the display, in any order, no
/// buffer is freed as the display reads it and none is kept once it is done, one set
/// is out at a time, and a picture left in the display's memory is copied out of it.
#[test]
fn the_frames_come_back_whatever_happens() {
    for seed in 0..60 {
        let mut rng = Prng::new(seed);
        let mut stage = Stage::new();
        let mut lent = None;
        for _ in 0..120 {
            match rng.below(18) {
                0 => stage.cover(true),
                1 => stage.cover(false),
                2 | 3 => {
                    let take = WindowRequest::TakeFrames {
                        window_id: stage.window,
                    };
                    let _ = stage.rig.ask(&take);
                }
                4 if lent.is_some() => {
                    let give = WindowRequest::ReturnFrames {
                        window_id: stage.window,
                        set: lent.take().unwrap_or(1),
                    };
                    let _ = stage.rig.serve(&give);
                }
                5..=7 if stage.rig.server.frames_lent().is_some() => {
                    let at = u32::try_from(rng.below(LENT_FRAMES)).expect("small");
                    stage.serial += 1;
                    let present = WindowRequest::Present {
                        window_id: stage.window,
                        frame_index: FRAME_COUNT + at,
                        serial: stage.serial,
                        damage: whole(&OUTPUT),
                    };
                    let _ = stage.rig.ask(&present);
                    if rng.below(4) != 0 {
                        stage.rig.latch();
                    }
                }
                5..=7 => {
                    stage.rig.latch();
                    stage.rig.server.send_answers(|_, _| {});
                    stage.present_own();
                }
                8 | 9 => {
                    stage.machine.land();
                }
                10 => stage.now += AGAIN_NS,
                11 => {
                    let refuses = rng.below(3) == 0;
                    stage.panel.refuses = refuses.then_some(DriverError::Busy);
                }
                12 => stage.machine.full = rng.below(3) == 0,
                13 => stage.lit = !stage.lit,
                14 => stage.hide(true),
                15 => stage.hide(false),
                _ => {
                    stage.turn();
                }
            }
            for answer in stage.machine.answers.drain(..) {
                lent = answer.ok().map(|lent| lent.set).or(lent);
            }
            stage.rig.server.send_answers(|_, _| {});
        }
        stage.lit = true;
        stage.machine.full = false;
        stage.hide(true);
        for _ in 0..4 {
            stage.turn();
            stage.machine.land();
            stage.now += AGAIN_NS;
        }
        stage.turn();
        assert!(!stage.in_lent_memory(), "seed {seed}");
        assert_eq!(stage.panel.out(), 0, "seed {seed}");
        assert_eq!(stage.rig.server.frames_lent(), None, "seed {seed}");
    }
}
