//! The Wimp's menu told (`plans/RISCOS-EMULATOR.md` §9.5): the tree open
//! told as it opens and whenever it changes, after the windows it shows as
//! dialogue boxes, and told gone as it closes, before its task's end.

use alloc::vec::Vec;

use tairix_riscos_kernel::context::ContextId;
use tairix_riscos_kernel::desktop::menu::{MenuPlateView, MenuTree};
use tairix_riscos_kernel::desktop::WimpDesktop;
use tairix_riscos_kernel::os::Os;
use tairix_sandbox::session::ShareWrite;
use tairix_sandbox::WorkerPort;

use super::Display;
use crate::protocol::{Context, Event, MenuShown};

/// What the front end was told of the menu.
#[derive(Default)]
pub(super) struct SeenMenu {
    /// The Wimp's count of its menu's changes as it stood when told.
    generation: Option<u64>,
    /// The tree told, encoded, and its task's context: empty for none.
    told: Vec<u8>,
    context: Context,
    /// What the tree as it now stands is encoded in.
    scratch: Vec<u8>,
}

/// The tree as it now stands.
enum Now {
    /// None is open, or none the protocol carries.
    None,
    /// One of `context`'s task, encoded in the scratch.
    Tree(Context),
    /// One showing a dialogue box the front end may yet be told of.
    Untold,
}

impl<P: WorkerPort, S: ShareWrite> Display<P, S> {
    /// The menu told where it changed since it was last told. A dialogue box
    /// the front end has not been told of is waited for while the windows as
    /// they stand are not yet told (`windows_told`), and left off the tree
    /// once they are, since the protocol carries no such window.
    pub(super) fn tell_menu(
        &mut self,
        os: &mut Os<'_>,
        desktop: Option<WimpDesktop>,
        windows_told: bool,
        context_of: &dyn Fn(ContextId) -> Option<Context>,
    ) {
        let generation = desktop.map(|desktop| (desktop.menu_generation)(os));
        if generation == self.menu.generation {
            return;
        }
        let (seen, windows) = (&mut self.menu, &self.windows);
        let mut now = Now::None;
        if let Some(desktop) = desktop {
            (desktop.menu)(os, &mut |view| {
                let plates = match view.tree.plates.split_last() {
                    Some((MenuPlateView::Window(window), before))
                        if !windows.contains_key(window) =>
                    {
                        if !windows_told {
                            now = Now::Untold;
                            return;
                        }
                        before
                    }
                    _ => view.tree.plates,
                };
                let tree = MenuTree {
                    plates,
                    ..view.tree
                };
                now = match context_of(view.task) {
                    Some(context)
                        if !plates.is_empty()
                            && MenuShown::encode(&tree, &mut seen.scratch).is_some() =>
                    {
                        Now::Tree(context)
                    }
                    _ => Now::None,
                };
            });
        }
        let event = match now {
            Now::Untold => return,
            Now::Tree(context) if (context, &seen.scratch) == (seen.context, &seen.told) => None,
            Now::Tree(context) => {
                core::mem::swap(&mut seen.told, &mut seen.scratch);
                seen.context = context;
                Some(Event::Menu {
                    context,
                    shown: MenuShown::encoded(&seen.told),
                })
            }
            Now::None if seen.told.is_empty() => None,
            Now::None => {
                seen.told.clear();
                Some(Event::MenuGone)
            }
        };
        seen.generation = generation;
        if let Some(event) = event {
            self.port.borrow_mut().send(&event);
        }
    }
}
