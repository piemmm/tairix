//! A drag told (`plans/RISCOS-EMULATOR.md` §9.6): for the desktop to show as
//! it begins, once the window its press is held in is told, and told gone as
//! it ends or before that window goes.

use tairix_riscos_kernel::desktop::WimpDesktop;
use tairix_riscos_kernel::os::Os;
use tairix_sandbox::session::ShareWrite;
use tairix_sandbox::WorkerPort;

use super::Display;
use crate::protocol::Event;

/// What the front end was told of the drag.
#[derive(Default)]
pub(super) struct SeenDrag {
    /// The Wimp's count of its drags' changes as it stood when told.
    generation: Option<u64>,
    /// The window of the drag told.
    told: Option<u32>,
}

impl<P: WorkerPort, S: ShareWrite> Display<P, S> {
    /// The drag told where it began or ended since it was last told, one from
    /// a window the front end was not told of never.
    pub(super) fn tell_drag(&mut self, os: &mut Os<'_>, desktop: Option<WimpDesktop>) {
        let generation = desktop.map(|desktop| (desktop.drag_generation)(os));
        if generation == self.drag.generation {
            return;
        }
        let (windows, port) = (&self.windows, &self.port);
        let mut told = None;
        if let Some(desktop) = desktop {
            (desktop.drag)(os, &mut |view| {
                if windows.contains_key(&view.window) {
                    port.borrow_mut().send(&Event::Drag(*view));
                    told = Some(view.window);
                }
            });
        }
        if told.is_none() && self.drag.told.is_some() {
            port.borrow_mut().send(&Event::DragGone);
        }
        self.drag = SeenDrag { generation, told };
    }

    /// Window `window` about to be told gone: a drag told from it is told
    /// gone first.
    pub(super) fn drag_window_going(&mut self, window: u32) {
        if self.drag.told.take_if(|told| *told == window).is_some() {
            self.port.borrow_mut().send(&Event::DragGone);
        }
    }
}
