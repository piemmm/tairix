//! TAIRiX Bridge's Window Manager (`plans/RISCOS-EMULATOR.md` §9.1): the
//! `WindowManager` module's half a program uses outside the desktop, as
//! RISC OS 5.30 answers it. `Wimp_SlotSize` and `*WimpSlot` answer for the
//! application's memory, and `*Pointer` turns the pointer on in the Window
//! Manager's own arrow, or off. Every other call needs the desktop's half
//! and is refused, naming itself. [`MODULES`] is all a session needs of it.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod messages;
mod pointer;
mod slot;

use tairix_riscos_kernel::module::{Builtin, Command, Swis, SWI_OUT_OF_RANGE};
use tairix_riscos_kernel::msgtrans::Own;
use tairix_riscos_kernel::os::{len32, Fail, Os, Regs, World};
use tairix_riscos_kernel::swi::{chunk, wimp};

/// Its SWIs, in their chunk's order.
const NAMES: &[&str] = &[
    "Initialise",
    "CreateWindow",
    "CreateIcon",
    "DeleteWindow",
    "DeleteIcon",
    "OpenWindow",
    "CloseWindow",
    "Poll",
    "RedrawWindow",
    "UpdateWindow",
    "GetRectangle",
    "GetWindowState",
    "GetWindowInfo",
    "SetIconState",
    "GetIconState",
    "GetPointerInfo",
    "DragBox",
    "ForceRedraw",
    "SetCaretPosition",
    "GetCaretPosition",
    "CreateMenu",
    "DecodeMenu",
    "WhichIcon",
    "SetExtent",
    "SetPointerShape",
    "OpenTemplate",
    "CloseTemplate",
    "LoadTemplate",
    "ProcessKey",
    "CloseDown",
    "StartTask",
    "ReportError",
    "GetWindowOutline",
    "PollIdle",
    "PlotIcon",
    "SetMode",
    "SetPalette",
    "ReadPalette",
    "SetColour",
    "SendMessage",
    "CreateSubMenu",
    "SpriteOp",
    "BaseOfSprites",
    "BlockCopy",
    "SlotSize",
    "ReadPixTrans",
    "ClaimFreeMemory",
    "CommandWindow",
    "TextColour",
    "TransferBlock",
    "ReadSysInfo",
    "SetFontColours",
    "GetMenuState",
    "RegisterFilter",
    "AddMessages",
    "RemoveMessages",
    "SetColourMapping",
    "TextOp",
    "SetWatchdogState",
    "Extend",
    "ResizeIcon",
    "AutoScroll",
];

/// `Wimp_SlotSize`'s place in the chunk.
const SLOT_SIZE: u32 = wimp::SLOT_SIZE - chunk::WIMP;

/// `*Pointer`'s syntax.
const POINTER_SYNTAX: &str = "Syntax: *Pointer [0|1]";
/// `*WimpSlot`'s syntax.
const WIMP_SLOT_SYNTAX: &str =
    "Syntax: *WimpSlot [[-min] <n>[K|M|G]] [[-max] <n>[K|M|G]] [[-next] <n>[K|M|G]]";

/// The Window Manager.
static WINDOW_MANAGER: Builtin = Builtin {
    title: "WindowManager",
    help_name: Some("Window Manager"),
    help_suffix: None,
    bridge: false,
    swis: Some(Swis {
        chunk: chunk::WIMP,
        prefix: "Wimp",
        names: NAMES,
        handler: perform,
    }),
    services: None,
    commands: &[
        Command::new(
            "Pointer",
            (0, 1),
            "*Pointer turns the mouse pointer on in the Window Manager's arrow and colours, or off with 0.",
            Some(POINTER_SYNTAX),
            pointer::pointer,
        ),
        Command::new(
            "WimpSlot",
            (1, 6),
            "*WimpSlot checks the application has its -min memory to start in, and sets the -next memory the next application is given, each size in bytes or in kilobytes, megabytes or gigabytes with K, M or G after the number.",
            Some(WIMP_SLOT_SYNTAX),
            slot::wimp_slot,
        ),
    ],
    init: Some(init),
    finalise: Some(finalise),
    start: None,
    routines: &[],
    vectors: &[],
    resources: &[messages::RESOURCE],
    code: None,
};

/// The Window Manager, for a session to provide.
pub static MODULES: [&Builtin; 1] = [&WINDOW_MANAGER];

/// What the module keeps while it is live.
struct WindowManager {
    /// The slot the next application is given.
    next: u32,
    /// The sprite area holding the arrow `*Pointer` sets, in the module's
    /// workspace.
    arrow: u32,
    own: Own,
}

/// `work` done with the module's state, which is there while it is live.
fn with<T>(os: &mut Os<'_>, work: impl FnOnce(&mut WindowManager) -> T) -> Result<T, Fail> {
    match os.extension::<WindowManager>() {
        Some(state) => Ok(work(state)),
        None => Err(os.no_memory()),
    }
}

fn own(world: &mut World) -> Option<&mut Own> {
    world
        .extension::<WindowManager>()
        .map(|state| &mut state.own)
}

/// Its workspace: its messages file, then the arrow's sprite area.
fn init(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let Some(sprites) = pointer::arrow_area() else {
        return Err(os.no_memory());
    };
    let arrow_at = messages::FILE.room().next_multiple_of(4);
    let workspace = os.rma_claim(arrow_at + len32(sprites.len()))?;
    os.write_word(regs.r[12], workspace)?;
    let own = messages::FILE.place(os, workspace)?;
    os.write_bytes(workspace + arrow_at, &sprites)?;
    os.hold_extension(WindowManager {
        next: slot::FIRST_NEXT,
        arrow: workspace + arrow_at,
        own,
    })
}

fn finalise(os: &mut Os<'_>, _regs: &mut Regs) -> Result<(), Fail> {
    os.close_own(own)?;
    os.release_extension::<WindowManager>();
    Ok(())
}

fn perform(os: &mut Os<'_>, offset: u32, regs: &mut Regs) -> Result<(), Fail> {
    if offset == SLOT_SIZE {
        return slot::slot_size(os, regs);
    }
    match NAMES.get(offset as usize) {
        Some(name) => Err(os.own_error(own, messages::DESKTOP_CALL, &[name.as_bytes()])),
        None => Err(os.error_with(SWI_OUT_OF_RANGE, &[WINDOW_MANAGER.title.as_bytes()])),
    }
}
