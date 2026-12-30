//! The display's own frames, lent to the one window that has the screen to itself
//! (`plans/GPU.md` GP9.18).
//!
//! A window promoted to the whole screen is offered frames the display's driver
//! allocated: its client's device draws in them and the display shows them where
//! they lie, so nothing moves a frame between the two. One window has them at a
//! time, on terms that let its client reach them with a device and nothing else. It
//! keeps them while others lie over it or a recording reads it: the desktop reads
//! them where they lie, as it would the client's own.
//!
//! They are taken back once the window is off the display, or the display is dark or
//! has gone: its client is told, the buffers are freed once the display is done with
//! them, and the window's newest picture is copied out of them, off the loop, so the
//! memory can be lent again.

use tairix_abi::display_ipc::LentFrames;
use tairix_abi::driver::display::{BufferId, LENT_FRAMES};
use tairix_abi::time::NANOS_PER_SEC_U64;
use tairix_abi::window_ipc::WindowEvent;
use tairix_abi::{DriverError, Errno, ProcId};
use tairix_display::{LayerPresenter, SharedFrame, ShmMapper};
use tairix_inline::ArrayVec;
use tairix_window::{EventSink, FramesAsked, WindowServer};
use tairix_wm::{Compositor, WindowId};

use crate::windows::SessionWindows;

/// The least time between two offers to one window, between two sets made for any, and
/// between two tries at one copy: what is short is asked for again no oftener, and no
/// client that gives sets back and asks for more has the display make, and the kernel
/// clear, more than one in it.
const AGAIN_NS: u64 = NANOS_PER_SEC_U64;

/// What a frame's copy came to: the frame, and it copied, or `None` where no memory
/// could be had.
pub type FrameCopy = (SharedFrame, Option<SharedFrame>);

/// What lending asks of the kernel and of the thread that copies a picture.
pub trait LendingHost {
    /// Grant region `region`, one of the display's, to process `to` for a device to
    /// reach and nothing else.
    ///
    /// # Errors
    ///
    /// The kernel's refusal.
    fn grant(&mut self, region: u64, to: ProcId) -> Result<(), Errno>;

    /// Answer the window call `ticket` with `reply`.
    fn reply(&mut self, ticket: u64, reply: &[u8]);

    /// Have `frame` copied.
    fn copy(&mut self, frame: SharedFrame);

    /// The copy last asked for, once it is made.
    fn copied(&mut self) -> Option<FrameCopy>;
}

/// The frames out to a window.
struct Loan {
    window_id: u64,
    wm: WindowId,
    set: u64,
    buffers: [BufferId; LENT_FRAMES],
}

/// The window last offered frames.
struct Offered {
    window_id: u64,
    at_ns: u64,
    /// Its client asked for them, so it is worth offering them again.
    taken_up: bool,
}

/// The window whose picture may lie in memory it is lent no more.
struct Stranded {
    wm: WindowId,
    /// Its copy was asked for and has yet to be made.
    copying: bool,
    /// When it may be asked for, where it is not.
    due_ns: u64,
}

/// Lends the display's frames, and has them back.
#[derive(Default)]
pub struct FrameLender {
    loan: Option<Loan>,
    /// Buffers of the set last taken back, for as long as the display reads them.
    returning: ArrayVec<BufferId, LENT_FRAMES>,
    offered: Option<Offered>,
    stranded: Option<Stranded>,
    /// How many sets were ever lent: each is numbered by its place.
    sets: u64,
    /// When the display last made one.
    made_ns: Option<u64>,
}

impl FrameLender {
    /// Nothing lent.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            loan: None,
            returning: ArrayVec::new(),
            offered: None,
            stranded: None,
            sets: 0,
            made_ns: None,
        }
    }

    /// Bring the loan to what the desktop shows now, at `now_ns`, on `engine`, the
    /// layers of the display it is shown on: once every turn of the session's loop,
    /// after its frame went. Answers whether a present was dropped unseen, whose
    /// fate its window is owed.
    ///
    /// `lit` says whether a frame may reach the display. In the dark none does, so
    /// the display lets go of nothing it reads, and a client drawing in its frames
    /// would wait on it until the screen is lit: it draws in its own meanwhile.
    pub fn turn<M: ShmMapper>(
        &mut self,
        (server, sink): (&mut WindowServer<M>, &mut dyn EventSink),
        (compositor, windows): (&mut Compositor, &mut SessionWindows),
        mut engine: Option<&mut (dyn LayerPresenter + '_)>,
        host: &mut dyn LendingHost,
        (now_ns, lit): (u64, bool),
    ) -> bool {
        let shown_on = engine.as_deref().filter(|_| lit);
        let dropped = self.keep((server, sink), (compositor, windows), shown_on);
        self.vacate(compositor, host, now_ns);
        while let Some(asked) = server.take_frames_asked() {
            self.answer(
                asked,
                server,
                (compositor, windows),
                engine.as_deref_mut().filter(|_| lit),
                host,
                now_ns,
            );
        }
        self.give_back(engine.as_deref_mut());
        if let Some(engine) = engine {
            server.lent_frames_read(|buffer| engine.reads(buffer));
            if lit {
                self.offer((server, sink), (compositor, windows), engine, now_ns);
            }
        }
        dropped
    }

    /// End the loan unless the window it is out to still has it and is on the display,
    /// and `engine` holds its frames: whether a present went with it, unseen.
    fn keep<M: ShmMapper>(
        &mut self,
        (server, sink): (&mut WindowServer<M>, &mut dyn EventSink),
        (compositor, windows): (&mut Compositor, &mut SessionWindows),
        engine: Option<&dyn LayerPresenter>,
    ) -> bool {
        if let (Some(declined), Some(offered)) = (server.take_frames_declined(), &mut self.offered)
        {
            offered.taken_up &= offered.window_id != declined;
        }
        let Some(loan) = &self.loan else {
            return false;
        };
        let out = server.frames_lent() == Some((loan.window_id, loan.set));
        let held = engine.is_some_and(|engine| loan.buffers.iter().all(|id| engine.holds(*id)));
        if out && held && compositor.on_display(loan.wm) {
            return false;
        }
        let (wm, buffers) = (loan.wm, loan.buffers);
        self.loan = None;
        let dropped = if out {
            server.take_frames_back(sink)
        } else {
            None
        };
        if let Some((window_id, serial)) = dropped {
            windows.frames_unseen(window_id, serial);
        }
        compositor.take_lent_back(wm);
        self.expect_back(buffers);
        self.stranded = Some(Stranded {
            wm,
            copying: false,
            due_ns: 0,
        });
        dropped.is_some()
    }

    /// Free `buffers` once the display reads them no more.
    fn expect_back(&mut self, buffers: [BufferId; LENT_FRAMES]) {
        self.returning.clear();
        for buffer in buffers {
            // Room for a set, and none was on its way.
            let _ = self.returning.try_push(buffer);
        }
    }

    /// Have the picture a window was left showing out of the display's memory, unless
    /// it presents another first: copied into the session's own, and shown from there
    /// once it is. One no memory was had for is tried again.
    fn vacate(&mut self, compositor: &mut Compositor, host: &mut dyn LendingHost, now_ns: u64) {
        let Some(stranded) = &mut self.stranded else {
            // Late for a window that has gone or drawn since.
            let _ = host.copied();
            return;
        };
        let Some(frame) = compositor.lent_frame(stranded.wm) else {
            self.stranded = None;
            return;
        };
        if !stranded.copying && now_ns >= stranded.due_ns {
            stranded.copying = true;
            host.copy(frame.clone());
        }
        match host.copied().filter(|(of, _)| of.is_same(&frame)) {
            Some((_, Some(copy))) => {
                compositor.replace_lent(stranded.wm, &frame, copy);
                self.stranded = None;
            }
            Some((_, None)) => {
                stranded.copying = false;
                stranded.due_ns = now_ns.saturating_add(AGAIN_NS);
            }
            None => {}
        }
    }

    /// Answer `asked` at `now_ns`: with a set, where its window has the screen and
    /// one may be made.
    fn answer<M: ShmMapper>(
        &mut self,
        asked: FramesAsked,
        server: &mut WindowServer<M>,
        (compositor, windows): (&Compositor, &SessionWindows),
        engine: Option<&mut (dyn LayerPresenter + '_)>,
        host: &mut dyn LendingHost,
        now_ns: u64,
    ) {
        let taken_up = self.offered.as_mut();
        if let Some(offered) = taken_up.filter(|offered| offered.window_id == asked.window_id) {
            offered.taken_up = true;
        }
        let window_id = asked.window_id;
        let wm = windows
            .wm_id(window_id)
            .filter(|&wm| compositor.alone_on_layer() == Some(wm));
        let lent = wm.ok_or(Errno::Stale).and_then(|wm| {
            let lent = self.lend(asked.owner, engine, host, now_ns)?;
            Ok((wm, lent))
        });
        let (wm, lent) = match lent {
            Ok(lent) => lent,
            Err(refused) => {
                asked.refuse(refused, |ticket, reply| host.reply(ticket, reply));
                return;
            }
        };
        self.sets += 1;
        let set = self.sets;
        let mode = compositor.mode();
        let buffers = lent.frames.map(|frame| frame.grant.buffer);
        let out = server.lend_frames(asked, (set, &lent), &mode, |ticket, reply| {
            host.reply(ticket, reply);
        });
        if out.is_ok() {
            self.loan = Some(Loan {
                window_id,
                wm,
                set,
                buffers,
            });
        } else {
            self.expect_back(buffers);
        }
    }

    /// A set from `engine`, granted to `owner`: all of it, or what was had of it on
    /// its way back.
    fn lend(
        &mut self,
        owner: ProcId,
        engine: Option<&mut (dyn LayerPresenter + '_)>,
        host: &mut dyn LendingHost,
        now_ns: u64,
    ) -> Result<LentFrames, Errno> {
        if !self.may_make(now_ns) {
            return Err(Errno::Busy);
        }
        let engine = engine.ok_or(Errno::NotSupported)?;
        let lent = engine.lend().map_err(DriverError::as_errno)?;
        self.made_ns = Some(now_ns);
        let granted = lent
            .frames
            .iter()
            .try_for_each(|frame| host.grant(frame.region, owner));
        if let Err(refused) = granted {
            self.expect_back(lent.frames.map(|frame| frame.grant.buffer));
            return Err(refused);
        }
        Ok(lent)
    }

    /// Whether another set may be made: none is out nor anything of the last still to
    /// come back here, and that was not made just now.
    fn may_make(&self, now_ns: u64) -> bool {
        let out = self.loan.is_some() || self.stranded.is_some() || !self.returning.is_empty();
        let lately = |at: u64| now_ns.saturating_sub(at) < AGAIN_NS;
        !out && !self.made_ns.is_some_and(lately)
    }

    /// Free each buffer taken back that the display reads no more; one of a display
    /// since replaced went with it.
    fn give_back(&mut self, engine: Option<&mut (dyn LayerPresenter + '_)>) {
        let Some(engine) = engine else {
            self.returning.clear();
            return;
        };
        self.returning.retain(|&buffer| {
            if engine.holds(buffer) && !engine.reads(buffer) {
                // Held, so freed.
                let _ = engine.free(buffer);
            }
            engine.holds(buffer)
        });
    }

    /// Offer the window that has the screen the display's frames, where it lends any
    /// and they fit it: again only to a client that asked for them the last time.
    fn offer<M: ShmMapper>(
        &mut self,
        (server, sink): (&mut WindowServer<M>, &mut dyn EventSink),
        (compositor, windows): (&Compositor, &SessionWindows),
        engine: &dyn LayerPresenter,
        now_ns: u64,
    ) {
        let alone = compositor.alone_on_layer();
        let window = alone.and_then(|wm| windows.ipc_id(wm));
        let Some(window_id) = window.filter(|_| self.may_make(now_ns) && engine.lends()) else {
            return;
        };
        let due = self
            .offered
            .as_ref()
            .filter(|offered| offered.window_id == window_id)
            .is_none_or(|offered| {
                offered.taken_up && now_ns.saturating_sub(offered.at_ns) >= AGAIN_NS
            });
        if !due || !server.shaped_as(window_id, &compositor.mode()) {
            return;
        }
        // One its client is too far behind to hear is offered it again.
        let told = server.deliver_event(sink, &WindowEvent::FramesOffered { window_id });
        self.offered = told.ok().map(|()| Offered {
            window_id,
            at_ns: now_ns,
            taken_up: false,
        });
    }
}

#[cfg(test)]
#[path = "lend_tests.rs"]
mod tests;
