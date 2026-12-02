//! A session's debugger window on the desktop (`plans/RISCOS-EMULATOR.md`
//! §15.4), hosted by the machine library and joined to the session's host:
//! what the window asks goes through the host's model of the probe, which
//! sends nothing the probe would refuse, and what the worker reports is
//! shown.

use alloc::format;
use alloc::string::String;

use tairix_abi::window_ipc::WindowEvent;
use tairix_geometry::Scale;
use tairix_machines::window::{DebugEvent, DebugWindow as Hosted};
use tairix_riscos_app::debugger::{self, Ask, Debugger};
use tairix_riscos_kernel::probe::session::Request;
use tairix_riscos_session::protocol::Said;
use tairix_theme::Theme;
use tairix_window::{app, Desktop};

use crate::front::{Client, APP_NAME};
use crate::session::SessionHost;

/// The window's first size and the least it may be made, in logical
/// pixels.
const SIZES: ((u32, u32), (u32, u32)) = ((1000, 720), (640, 440));
/// The most characters a dialog field holds.
const MOST_TYPED: usize = 16;

/// A session's debugger window.
pub type DebugWindow = Hosted<Debugger>;

/// The debugger window of the session titled `title`, its probe put on
/// through `host`.
///
/// # Errors
///
/// Why it could not be opened, as the user is told.
pub fn open(
    (client, endpoint, desktop): (&mut Client, u64, &Desktop),
    title: &str,
    host: &mut SessionHost,
) -> Result<DebugWindow, String> {
    let title = format!("{title} \u{2014} {}", debugger::TITLE);
    let win = DebugWindow::open(client, (endpoint, desktop), &title, SIZES, Debugger::new)?;
    if !host.debug(Request::Attach) {
        win.close(client);
        return Err(String::from("its debugger could not be attached"));
    }
    Ok(win)
}

/// A report the worker made, noted to be shown: what the window asks next.
pub fn heard(win: &mut DebugWindow, said: &Said<'_>, looks: (Scale, &Theme)) -> Option<Ask> {
    let (debugger, damage) = win.view_mut();
    match *said {
        Said::Stopped { reason, registers } => debugger.stopped(reason, registers, looks, damage),
        Said::Seen(ref answer) => debugger.seen(answer, looks, damage),
        Said::Detached | Said::Taken(_) => None,
    }
}

/// `ask` handed to `host`, or the dialog opened where it asks for it.
pub fn relay(
    win: &mut DebugWindow,
    ask: Ask,
    host: &mut SessionHost,
    client: &mut Client,
    looks: (Scale, &Theme),
) {
    match ask {
        Ask::Request(request) => {
            if !host.debug(request) {
                let (debugger, damage) = win.view_mut();
                debugger.refused(request, looks, damage);
            }
        }
        Ask::AddBreakpoint => {
            if let Err(why) = win.open_adding(client, looks, MOST_TYPED) {
                app::report(
                    APP_NAME,
                    format_args!("the breakpoint dialog could not open ({why})"),
                );
            }
        }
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
    let ask = match win.event(client, event, looks) {
        DebugEvent::Nothing => return false,
        DebugEvent::Closed => return true,
        DebugEvent::Ask(ask) => Some(ask),
        DebugEvent::Adding(kind, at, detail) => {
            let registers = win.view().registers();
            match debugger::breakpoint(kind, &at, &detail, registers.as_ref()) {
                Ok(set) => {
                    win.close_adding(client);
                    let (debugger, damage) = win.view_mut();
                    debugger.add(set, looks, damage)
                }
                Err(why) => {
                    win.refuse_adding(client, looks, why);
                    None
                }
            }
        }
    };
    if let (Some(ask), Some(host)) = (ask, host) {
        relay(win, ask, host, client, looks);
    }
    false
}

/// The windows closed, the probe taken off through `host` where the session
/// still runs.
pub fn close(win: DebugWindow, client: &mut Client, host: Option<&mut SessionHost>) {
    win.close(client);
    if let Some(host) = host {
        host.debug(Request::Detach);
    }
}
