//! The Wimp's icon-bar icons shown (`plans/RISCOS-EMULATOR.md` §9.8): each
//! told as it comes onto the bar or is drawn again, each told gone as it
//! goes, before its task's end is told, and their order along the bar told
//! whenever it changes.

use alloc::vec::Vec;

use tairix_collections::OrderedMap;
use tairix_riscos_kernel::context::ContextId;
use tairix_riscos_kernel::desktop::WimpDesktop;
use tairix_riscos_kernel::os::Os;
use tairix_sandbox::session::ShareWrite;
use tairix_sandbox::WorkerPort;

use super::Display;
use crate::protocol::{BarIconShown, BarOrder, Context, Event};

/// What the front end was told of an icon: its task's context, and the
/// version of its drawing.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct SeenBarIcon {
    context: Context,
    version: u64,
}

/// What the front end was told of the bar.
#[derive(Default)]
pub(super) struct SeenBar {
    icons: OrderedMap<u32, SeenBarIcon>,
    /// The icons told, left to right.
    order: Vec<u32>,
    /// A picture's bytes as they are sent.
    pixels: Vec<u8>,
}

impl<P: WorkerPort, S: ShareWrite> Display<P, S> {
    /// The bar's icons told where they changed, those gone told gone, and
    /// their order where it changed, the bar as `desktop` has it: whether
    /// all of it was, none going untold for want of memory.
    pub(super) fn tell_bar(
        &mut self,
        os: &mut Os<'_>,
        desktop: Option<WimpDesktop>,
        context_of: &dyn Fn(ContextId) -> Option<Context>,
    ) -> bool {
        let (seen, port) = (&mut self.bar, &self.port);
        let mut order: Vec<u32> = Vec::new();
        let mut whole = true;
        if let Some(desktop) = desktop {
            (desktop.bar)(os, &mut |view| {
                let Some(context) = context_of(view.task) else {
                    return;
                };
                let now = SeenBarIcon {
                    context,
                    version: view.version,
                };
                if order.try_reserve(1).is_err() {
                    whole = false;
                    return;
                }
                if seen.icons.get(&view.icon) != Some(&now) {
                    let pixels = &mut seen.pixels;
                    pixels.clear();
                    if pixels.try_reserve_exact(view.pixels.len() * 4).is_err()
                        || seen.icons.try_insert(view.icon, now).is_err()
                    {
                        whole = false;
                        return;
                    }
                    pixels.extend(view.pixels.iter().flat_map(|pixel| pixel.to_le_bytes()));
                    port.borrow_mut().send(&Event::BarIcon {
                        context,
                        icon: view.icon,
                        shown: BarIconShown {
                            label: view.label,
                            size: view.size,
                            pixels,
                        },
                    });
                }
                order.push(view.icon);
            });
        }
        let (mut present, mut gone): (Vec<u32>, Vec<u32>) = (Vec::new(), Vec::new());
        if present.try_reserve_exact(order.len()).is_err()
            || gone.try_reserve_exact(seen.icons.len()).is_err()
        {
            return false;
        }
        present.extend_from_slice(&order);
        present.sort_unstable();
        gone.extend(
            seen.icons
                .keys()
                .copied()
                .filter(|icon| present.binary_search(icon).is_err()),
        );
        for icon in gone {
            seen.icons.remove(&icon);
            port.borrow_mut().send(&Event::BarIconGone { icon });
        }
        if whole && order != seen.order {
            let Some(encoded) = BarOrder::encode(&order) else {
                return false;
            };
            port.borrow_mut()
                .send(&Event::BarOrder(BarOrder::encoded(&encoded)));
            seen.order = order;
        }
        whole
    }
}
