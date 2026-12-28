//! The command window (`plans/RISCOS-EMULATOR.md` §9.1), as RISC OS 5.30 was
//! probed keeping one: a program the desktop starts is in the desktop's
//! mode from its first instruction and writes into a text window over the
//! desktop's screen, out of sight until its first output, ending holding
//! it, where it was used, with a prompt any key or click answers.
//! `Wimp_CommandWindow` opens one with a title, marks one used, or closes
//! one, with the prompt or without; `Wimp_Initialise` closes it unseen, its
//! windows made the whole screen again where it was written to, and
//! `Wimp_CloseDown` gives the program one again, untitled.

use alloc::vec::Vec;

use tairix_riscos_kernel::desktop::COMMAND_TITLE_MOST;
use tairix_riscos_kernel::os::{Fail, Os, Regs};
use tairix_riscos_kernel::output::CommandColours;
use tairix_riscos_kernel::swi::{wimp, X};
use tairix_riscos_kernel::Epilogue;

use crate::mode::{TEXT_AT_GRAPHICS, WHOLE_SCREEN};

/// `Wimp_CommandWindow`'s R0: a close without the prompt, a close, a mark,
/// and past those a title's address.
const QUIETLY: u32 = u32::MAX;
const CLOSE: u32 = 0;
const MARK: u32 = 1;
/// The prompt's token in the Window Manager's messages.
const PROMPT: &str = "CommandPrompt";
/// `OS_NewLine`'s characters, which the prompt starts with.
const NEW_LINE: &[u8] = b"\n\r";
/// The Wimp colours a command window's text is written in, on a background
/// of the second: black on white.
const COLOURS: [u32; 2] = [7, 0];
/// A context's command window, held for the context once it first has one.
struct CommandWindow {
    open: bool,
    /// Its own title, empty where its program's line titles it, and the
    /// number the title took, which no other title of the session takes.
    title: Vec<u8>,
    generation: u32,
    /// `Wimp_CommandWindow` 1 marked it used.
    marked: bool,
    /// Its prompt is printed and waits.
    prompted: bool,
}

/// The current context's command window, while it is open.
fn open_window<'a>(os: &'a mut Os<'_>) -> Option<&'a mut CommandWindow> {
    os.extension::<CommandWindow>().filter(|window| window.open)
}

/// `Wimp_CommandWindow`.
pub(crate) fn command_window(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    match regs.r[0] {
        QUIETLY => close(os),
        CLOSE => close_prompting(os),
        MARK => {
            if let Some(window) = open_window(os) {
                window.marked = true;
            }
            Ok(())
        }
        at => {
            let (title, _) = os.read_until(at, COMMAND_TITLE_MOST, |b| b < b' ')?;
            open(os, title)
        }
    }
}

/// The current context, which the desktop starts, given its command window,
/// as `Wimp_StartTask` starts one: held with the prompt at its program's end
/// where `held`.
pub(crate) fn started(os: &mut Os<'_>, held: bool) -> Result<(), Fail> {
    open(os, Vec::new())?;
    if held {
        os.set_epilogue(Some(Epilogue {
            swi: X | wimp::COMMAND_WINDOW,
            r0: CLOSE,
            wanted: used,
        }));
    }
    Ok(())
}

/// Whether the current context's command window is open and used: a close
/// would prompt.
fn used(os: &mut Os<'_>) -> bool {
    match open_window(os).map(|window| window.marked) {
        Some(marked) => marked || os.screen_shown(),
        None => false,
    }
}

/// The current context's command window let go unseen, as its program
/// becomes a task: where it was written to, its windows the whole screen
/// again, as the Wimp leaves a task's to its first poll otherwise.
pub(crate) fn forget(os: &mut Os<'_>) -> Result<(), Fail> {
    let written = open_window(os).is_some() && os.screen_shown();
    if !shut(os)? {
        return Ok(());
    }
    os.give_command_window(None)?;
    if written {
        os.write_text(WHOLE_SCREEN)?;
    }
    Ok(())
}

/// The current context's windows the whole screen and its text at the
/// graphics cursor, as a task's first poll leaves them.
pub(crate) fn whole_screen(os: &mut Os<'_>) -> Result<(), Fail> {
    os.write_text(WHOLE_SCREEN)
}

/// A command window, out of sight until written to, for the program a task
/// closing down leaves running.
pub(crate) fn left(os: &mut Os<'_>) -> Result<(), Fail> {
    open(os, Vec::new())
}

/// The current context's command window's own title and the number it
/// took, handed to `each`: none for a context that never had one.
pub(crate) fn title(os: &mut Os<'_>, each: &mut dyn FnMut(u32, &[u8])) {
    if let Some(window) = os.extension::<CommandWindow>() {
        each(window.generation, &window.title);
    }
}

/// The number the next title takes.
fn next_title(os: &mut Os<'_>) -> Result<u32, Fail> {
    crate::with(os, |wimp| {
        wimp.command_titles = wimp.command_titles.wrapping_add(1);
        wimp.command_titles
    })
}

fn open(os: &mut Os<'_>, title: Vec<u8>) -> Result<(), Fail> {
    let generation = next_title(os)?;
    let window = CommandWindow {
        open: true,
        title,
        generation,
        marked: false,
        prompted: false,
    };
    os.hold_context_extension(window, |_, _| {})?;
    let [text, background] = COLOURS;
    let colours = CommandColours {
        text: crate::colour::shown(os, text)?,
        background: crate::colour::shown(os, background)?,
    };
    os.give_command_window(Some(colours))
}

/// The current context's command window closed, its own title given up:
/// whether one was open.
fn shut(os: &mut Os<'_>) -> Result<bool, Fail> {
    let Some(titled) = open_window(os).map(|window| !window.title.is_empty()) else {
        return Ok(false);
    };
    let generation = if titled { Some(next_title(os)?) } else { None };
    if let Some(window) = open_window(os) {
        window.open = false;
        if let Some(generation) = generation {
            window.title.clear();
            window.generation = generation;
        }
    }
    Ok(true)
}

fn close(os: &mut Os<'_>) -> Result<(), Fail> {
    if !shut(os)? {
        return Ok(());
    }
    os.give_command_window(None)?;
    os.write_text(TEXT_AT_GRAPHICS)
}

/// A used window's prompt printed once, then any key or click waited for,
/// the SWI performed again as input comes; an unused one closed at once.
fn close_prompting(os: &mut Os<'_>) -> Result<(), Fail> {
    let Some(prompted) = open_window(os).map(|window| window.prompted) else {
        return Ok(());
    };
    if !prompted {
        if !used(os) {
            return close(os);
        }
        let prompt = os.own_text(crate::own, PROMPT, &[])?;
        os.write_text(NEW_LINE)?;
        os.write_text(&prompt)?;
        if let Some(window) = open_window(os) {
            window.prompted = true;
        }
    }
    loop {
        if os.take_key_or_click()? {
            return close(os);
        }
        os.wait_for_more_input()?;
    }
}
