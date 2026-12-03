//! A session's debugger window on the desktop (`plans/RISCOS-EMULATOR.md`
//! §15.4), hosted by the machine library and joined to the session's host:
//! what the window asks goes through the host's model of the probe, which
//! sends nothing the probe would refuse, and what the worker reports is
//! shown.

use alloc::string::String;

use tairix_abi::window_ipc::WindowEvent;
use tairix_geometry::Scale;
use tairix_machines::debugger::{self, Ask};
use tairix_machines::window::{DebugEvent, DebugWindow as Hosted};
use tairix_riscos_app::debugger::{Riscos, LOWER, SHAPE};
use tairix_riscos_kernel::probe::session::{Go, Request};
use tairix_riscos_session::front::Asked;
use tairix_riscos_session::protocol::Said;
use tairix_theme::Theme;
use tairix_window::Desktop;

use crate::front::Client;
use crate::session::SessionHost;

/// The window's first size and the least it may be made, in logical
/// pixels.
const SIZES: ((u32, u32), (u32, u32)) = ((1000, 720), (640, 440));

/// A session's debugger window.
pub type DebugWindow = Hosted<Riscos, LOWER>;

/// The debugger window of the session named `name`, its probe put on
/// through `host`.
///
/// # Errors
///
/// Why it could not be opened, as the user is told.
pub fn open(
    (client, endpoint, desktop, looks): (&mut Client, u64, &Desktop, (Scale, &Theme)),
    name: &str,
    host: &mut SessionHost,
) -> Result<DebugWindow, String> {
    let win = DebugWindow::open(
        client,
        (endpoint, desktop, looks),
        name,
        SIZES,
        (Riscos::default(), SHAPE),
    )?;
    if host.debug(Request::Attach) != Asked::Sent {
        win.close(client);
        return Err(String::from("its debugger could not be attached"));
    }
    Ok(win)
}

/// A report the worker made, noted to be shown: what the window asks next.
pub fn heard(win: &mut DebugWindow, said: &Said<'_>) -> Option<Ask<Riscos>> {
    match *said {
        Said::Stopped { reason, registers } => win.stopped(reason, registers),
        Said::Seen(ref answer) => win.seen(answer),
        Said::Detached | Said::Taken(_) => None,
    }
}

/// `ask` handed to `host`, or, where it refuses it or the session no longer
/// runs, undone in the window and why said; one already in hand is neither.
pub fn relay(win: &mut DebugWindow, ask: Ask<Riscos>, host: Option<&mut SessionHost>) {
    let request = match ask {
        Ask::Break => Request::Break,
        Ask::Go(go) => Request::Go(match go {
            debugger::Go::Continue => Go::Continue,
            debugger::Go::Step => Go::Step,
            debugger::Go::StepOver => Go::Over,
            debugger::Go::StepOut => Go::Out,
        }),
        Ask::Add(set) => Request::Add(set),
        Ask::Remove(set) => Request::Remove(set),
        Ask::Look(look) => Request::Look(look),
    };
    if host.is_none_or(|host| host.debug(request) == Asked::Refused) {
        win.refused(ask);
    }
}

/// One event of its windows, `host` the session's while it runs: whether
/// the window is to close.
pub fn event(
    win: &mut DebugWindow,
    client: &mut Client,
    event: &WindowEvent,
    looks: (Scale, &Theme),
    host: Option<&mut SessionHost>,
) -> bool {
    match win.event(client, event, looks) {
        DebugEvent::Nothing => false,
        DebugEvent::Closed => true,
        DebugEvent::Ask(ask) => {
            relay(win, ask, host);
            false
        }
    }
}

/// The windows closed, the probe taken off through `host` where the session
/// still runs: a detach is never refused while the probe is on.
pub fn close(win: DebugWindow, client: &mut Client, host: Option<&mut SessionHost>) {
    win.close(client);
    if let Some(host) = host {
        host.debug(Request::Detach);
    }
}
