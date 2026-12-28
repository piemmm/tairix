//! TAIRiX Bridge's Window Manager (`plans/RISCOS-EMULATOR.md` §9): the
//! `WindowManager` module, as RISC OS 5.30 answers it. Outside the desktop,
//! `Wimp_SlotSize` and `*WimpSlot` answer for the application's memory;
//! `*IconSprites`, `Wimp_SpriteOp` and `Wimp_BaseOfSprites` for the sprite
//! pools; and `*Pointer` turns the pointer on in the pools' arrow, or off.
//! The desktop's half has the session's tasks, each a context of its own
//! taking the processor in turn from the Wimp as RISC OS's do, polling and
//! sending one another messages, and their windows and icons, drawn into
//! surfaces the desktop shows. A call of the desktop's half not yet provided
//! is refused, naming itself. [`MODULES`] is all a session needs of it.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod bar;
mod canvas;
mod caret;
mod colour;
mod commands;
mod commandwindow;
mod configure;
mod desktop;
mod edit;
mod filer;
mod filter;
mod filtermanager;
mod freememory;
mod highlight;
mod icon;
mod input;
mod menu;
mod message;
mod messages;
mod mode;
mod nest;
mod outside;
mod pixtrans;
mod pointer;
mod poll;
mod pool;
mod queue;
mod quit;
mod rect;
mod redraw;
mod render;
mod report;
mod shown;
mod slot;
mod start;
mod surface;
mod task;
mod taskmanager;
mod template;
mod validation;
mod window;

use tairix_riscos_kernel::desktop::DesktopFont;
use tairix_riscos_kernel::module::inventory::WINDOW_MANAGER_ROM;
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

/// The version `Wimp_Initialise` and `Wimp_ReadSysInfo` 7 answer.
const VERSION: u32 = WINDOW_MANAGER_ROM.version as u32;

/// Each provided SWI's place in the chunk.
const INITIALISE: u32 = wimp::INITIALISE - chunk::WIMP;
const CREATE_WINDOW: u32 = wimp::CREATE_WINDOW - chunk::WIMP;
const CREATE_ICON: u32 = wimp::CREATE_ICON - chunk::WIMP;
const DELETE_WINDOW: u32 = wimp::DELETE_WINDOW - chunk::WIMP;
const DELETE_ICON: u32 = wimp::DELETE_ICON - chunk::WIMP;
const OPEN_WINDOW: u32 = wimp::OPEN_WINDOW - chunk::WIMP;
const CLOSE_WINDOW: u32 = wimp::CLOSE_WINDOW - chunk::WIMP;
const POLL: u32 = wimp::POLL - chunk::WIMP;
const REDRAW_WINDOW: u32 = wimp::REDRAW_WINDOW - chunk::WIMP;
const UPDATE_WINDOW: u32 = wimp::UPDATE_WINDOW - chunk::WIMP;
const GET_RECTANGLE: u32 = wimp::GET_RECTANGLE - chunk::WIMP;
const FORCE_REDRAW: u32 = wimp::FORCE_REDRAW - chunk::WIMP;
const PLOT_ICON: u32 = wimp::PLOT_ICON - chunk::WIMP;
const SET_PALETTE: u32 = wimp::SET_PALETTE - chunk::WIMP;
const READ_PALETTE: u32 = wimp::READ_PALETTE - chunk::WIMP;
const SET_COLOUR: u32 = wimp::SET_COLOUR - chunk::WIMP;
const TEXT_COLOUR: u32 = wimp::TEXT_COLOUR - chunk::WIMP;
const GET_WINDOW_STATE: u32 = wimp::GET_WINDOW_STATE - chunk::WIMP;
const GET_WINDOW_INFO: u32 = wimp::GET_WINDOW_INFO - chunk::WIMP;
const SET_ICON_STATE: u32 = wimp::SET_ICON_STATE - chunk::WIMP;
const GET_ICON_STATE: u32 = wimp::GET_ICON_STATE - chunk::WIMP;
const WHICH_ICON: u32 = wimp::WHICH_ICON - chunk::WIMP;
const SET_EXTENT: u32 = wimp::SET_EXTENT - chunk::WIMP;
const DRAG_BOX: u32 = wimp::DRAG_BOX - chunk::WIMP;
const BLOCK_COPY: u32 = wimp::BLOCK_COPY - chunk::WIMP;
const READ_PIX_TRANS: u32 = wimp::READ_PIX_TRANS - chunk::WIMP;
const SET_MODE: u32 = wimp::SET_MODE - chunk::WIMP;
const SET_FONT_COLOURS: u32 = wimp::SET_FONT_COLOURS - chunk::WIMP;
const SET_COLOUR_MAPPING: u32 = wimp::SET_COLOUR_MAPPING - chunk::WIMP;
const TEXT_OP: u32 = wimp::TEXT_OP - chunk::WIMP;
const GET_POINTER_INFO: u32 = wimp::GET_POINTER_INFO - chunk::WIMP;
const SET_CARET_POSITION: u32 = wimp::SET_CARET_POSITION - chunk::WIMP;
const GET_CARET_POSITION: u32 = wimp::GET_CARET_POSITION - chunk::WIMP;
const PROCESS_KEY: u32 = wimp::PROCESS_KEY - chunk::WIMP;
const OPEN_TEMPLATE: u32 = wimp::OPEN_TEMPLATE - chunk::WIMP;
const CLOSE_TEMPLATE: u32 = wimp::CLOSE_TEMPLATE - chunk::WIMP;
const LOAD_TEMPLATE: u32 = wimp::LOAD_TEMPLATE - chunk::WIMP;
const GET_WINDOW_OUTLINE: u32 = wimp::GET_WINDOW_OUTLINE - chunk::WIMP;
const RESIZE_ICON: u32 = wimp::RESIZE_ICON - chunk::WIMP;
const CREATE_MENU: u32 = wimp::CREATE_MENU - chunk::WIMP;
const DECODE_MENU: u32 = wimp::DECODE_MENU - chunk::WIMP;
const CREATE_SUB_MENU: u32 = wimp::CREATE_SUB_MENU - chunk::WIMP;
const GET_MENU_STATE: u32 = wimp::GET_MENU_STATE - chunk::WIMP;
const CLOSE_DOWN: u32 = wimp::CLOSE_DOWN - chunk::WIMP;
const REPORT_ERROR: u32 = wimp::REPORT_ERROR - chunk::WIMP;
const POLL_IDLE: u32 = wimp::POLL_IDLE - chunk::WIMP;
const SEND_MESSAGE: u32 = wimp::SEND_MESSAGE - chunk::WIMP;
const SPRITE_OP: u32 = wimp::SPRITE_OP - chunk::WIMP;
const BASE_OF_SPRITES: u32 = wimp::BASE_OF_SPRITES - chunk::WIMP;
const SLOT_SIZE: u32 = wimp::SLOT_SIZE - chunk::WIMP;
const READ_SYS_INFO: u32 = wimp::READ_SYS_INFO - chunk::WIMP;
const REGISTER_FILTER: u32 = wimp::REGISTER_FILTER - chunk::WIMP;
const ADD_MESSAGES: u32 = wimp::ADD_MESSAGES - chunk::WIMP;
const REMOVE_MESSAGES: u32 = wimp::REMOVE_MESSAGES - chunk::WIMP;
const START_TASK: u32 = wimp::START_TASK - chunk::WIMP;
const COMMAND_WINDOW: u32 = wimp::COMMAND_WINDOW - chunk::WIMP;
const CLAIM_FREE_MEMORY: u32 = wimp::CLAIM_FREE_MEMORY - chunk::WIMP;
const EXTEND: u32 = wimp::EXTEND - chunk::WIMP;
const SET_WATCHDOG_STATE: u32 = wimp::SET_WATCHDOG_STATE - chunk::WIMP;

/// The bytes of the workspace's blocks: a redraw loop's, a sprite's scale
/// factors and translation table, the Wimp's colours a sprite of no palette
/// is shown in and the colour mapping a deep one is highlighted through,
/// and a name or text drawn with its terminator.
const SCRATCH_BYTES: u32 = 44;
const SCALE_BYTES: u32 = 16;
const TABLE_BYTES: u32 = 256;
const PALETTE_BYTES: u32 = 16 * 4;
const MAPPING_BYTES: u32 = 2 * 4;
const TEXT_BYTES: u32 = (len32(render::TEXT_MOST) + 1).next_multiple_of(4);
/// The Task Manager's task's name, as genuine RISC OS names it.
const TASK_MANAGER_NAME: &[u8] = b"Task Manager";

/// What `Wimp_TextOp` paints with before it is told: black on white.
const TEXT_BACKGROUND: u32 = colour::WHITE;
const TEXT_FOREGROUND: u32 = 0;

/// `*Pointer`'s syntax.
const POINTER_SYNTAX: &str = "Syntax: *Pointer [0|1]";
/// `*IconSprites`'s syntax.
const ICON_SPRITES_SYNTAX: &str = "Syntax: *IconSprites <filename>";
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
    commands: &COMMANDS,
    init: Some(init),
    finalise: Some(finalise),
    start: None,
    routines: &[freememory::area_handler, highlight::transfer],
    leaves_frames: false,
    vectors: &[],
    resources: &[messages::RESOURCE],
    code: None,
};

/// The Window Manager's commands, in RISC OS 5.30's order, then its
/// configuration keywords.
static COMMANDS: [Command; 3 + commands::COMMANDS.len() + configure::COMMANDS.len()] = {
    let general = [
        Command::new(
            "IconSprites",
            (1, 1),
            "*IconSprites merges a sprite file into the Window Manager's sprites, trying the name with 22 after it first.",
            Some(ICON_SPRITES_SYNTAX),
            pool::icon_sprites,
        ),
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
    ];
    let [icon_sprites, pointer, wimp_slot] = general;
    let [tool_sprites, wimp_mode, wimp_palette, wimp_task, wimp_write_dir, wimp_kill_sprite, wimp_visual_flags] =
        commands::COMMANDS;
    let ordered = [
        icon_sprites,
        pointer,
        tool_sprites,
        wimp_mode,
        wimp_palette,
        wimp_slot,
        wimp_task,
        wimp_write_dir,
        wimp_kill_sprite,
        wimp_visual_flags,
    ];
    let mut all = [icon_sprites; 3 + commands::COMMANDS.len() + configure::COMMANDS.len()];
    let mut n = 0;
    while n < all.len() {
        all[n] = if n < ordered.len() {
            ordered[n]
        } else {
            configure::COMMANDS[n - ordered.len()]
        };
        n += 1;
    }
    all
};

/// The Window Manager's routines' places among its routines.
mod routine {
    /// `Wimp_ClaimFreeMemory`'s area's handler.
    pub(crate) const FREE_MEMORY_AREA: usize = 0;
    /// The transfer function a selected or shaded sprite's colours pass
    /// through.
    pub(crate) const HIGHLIGHT: usize = 1;
}

/// The Window Manager, the Task Manager, the Filter Manager and the Desktop,
/// for a session to provide.
pub static MODULES: [&Builtin; 4] = [
    &WINDOW_MANAGER,
    &taskmanager::TASK_MANAGER_MODULE,
    &filtermanager::FILTER_MANAGER,
    &desktop::DESKTOP,
];

/// What the module keeps while it is live.
struct WindowManager {
    /// The slot the next application is given.
    next: u32,
    /// The ROM pool: the sprite area of the module's own sprites, the arrow
    /// `*Pointer` sets among them, in its workspace.
    rom: u32,
    /// The RAM pool.
    ram: pool::Ram,
    /// The icon sprites' suffix as `Wimp_ReadSysInfo` 2 gives it, in the
    /// workspace.
    suffix: u32,
    /// Blocks in the workspace for a redraw loop the Wimp runs itself, the
    /// scale factors and translation table a sprite is plotted with, the
    /// palette and colour mapping a highlighted one is shown through, and a
    /// name or text it draws.
    scratch: u32,
    scale: u32,
    table: u32,
    palette: u32,
    mapping: u32,
    text: u32,
    /// The Task Manager's name, ended by a nought, in the workspace.
    task_manager_name: u32,
    /// The Wimp's colours, and the background and foreground `Wimp_TextOp`
    /// paints with, each `&BBGGRR00`.
    colours: colour::Colours,
    text_ink: (u32, u32),
    /// The redraw or update loop in progress.
    redrawing: Option<redraw::Loop>,
    /// The screen as a task draws on it between its loops.
    outside: Option<alloc::boxed::Box<canvas::Exchanged>>,
    /// The desktop's face, once looked for.
    font: Option<render::Face>,
    tasks: task::Tasks,
    filters: filter::Filters,
    windows: window::Windows,
    icon_bar: bar::IconBar,
    menus: menu::Menus,
    /// The template file open, by its handle.
    template: Option<u32>,
    /// The pointer, the caret, and a key offered to the windows that take
    /// hot keys with the window last offered it.
    input: input::Pointer,
    caret: Option<caret::Caret>,
    offering: Option<(u32, u32)>,
    /// The number the last command window's title took.
    command_titles: u32,
    /// `Wimp_ClaimFreeMemory`'s area.
    lent: freememory::Lent,
    /// Writable icons written the territory's opposite way, as
    /// `*WimpWriteDir 1` asks.
    reversed: bool,
    /// The desktop's text as the face was last looked for in.
    desktop_seen: DesktopFont,
    /// The desktop's screen the windows were last kept to.
    screen_seen: tairix_riscos_kernel::desktop::DesktopScreen,
    own: Own,
}

/// `work` done with the module's state, which is there while it is live.
fn with<T>(os: &mut Os<'_>, work: impl FnOnce(&mut WindowManager) -> T) -> Result<T, Fail> {
    match os.extension::<WindowManager>() {
        Some(state) => Ok(work(state)),
        None => Err(os.no_memory()),
    }
}

/// `work` done with the session's tasks.
fn with_tasks<T>(os: &mut Os<'_>, work: impl FnOnce(&mut task::Tasks) -> T) -> Result<T, Fail> {
    with(os, |wimp| work(&mut wimp.tasks))
}

/// The refusal of SWI `swi`, a call of the desktop's half the session does
/// not give the caller.
fn desktop_call(os: &mut Os<'_>, swi: u32) -> Fail {
    let name = NAMES
        .get((swi - chunk::WIMP) as usize)
        .copied()
        .unwrap_or_default();
    os.own_error(own, messages::DESKTOP_CALL, &[name.as_bytes()])
}

/// `Wimp_DragBox`: R1 nought or less cancels the drag in progress, and the
/// session has none to cancel until it starts drags.
fn drag_box(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    if regs.r[1].cast_signed() <= 0 {
        return Ok(());
    }
    Err(desktop_call(os, wimp::DRAG_BOX))
}

/// The refusal of a call the Wimp cannot make where it was made: by a
/// program that is no task, or in a SWI that cannot wait.
fn not_here(os: &mut Os<'_>) -> Fail {
    os.own_error(own, messages::NOT_HERE, &[])
}

/// The task the caller's context runs, if it runs one.
fn caller_task(os: &mut Os<'_>) -> Result<Option<u32>, Fail> {
    let context = os.context();
    with_tasks(os, |tasks| tasks.handle_of(context))
}

fn own(world: &mut World) -> Option<&mut Own> {
    world
        .extension::<WindowManager>()
        .map(|state| &mut state.own)
}

/// Its workspace, its messages file then the ROM pool, and the RAM pool;
/// both given back where it cannot start.
fn init(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let Some(sprites) = pointer::arrow_area() else {
        return Err(os.no_memory());
    };
    let rom_at = messages::FILE.room().next_multiple_of(4);
    let suffix_at = rom_at + len32(sprites.len());
    let scratch_at = (suffix_at + len32(pool::SUFFIX.len()) + 1).next_multiple_of(4);
    let scale_at = scratch_at + SCRATCH_BYTES;
    let table_at = scale_at + SCALE_BYTES;
    let palette_at = table_at + TABLE_BYTES;
    let mapping_at = palette_at + PALETTE_BYTES;
    let text_at = mapping_at + MAPPING_BYTES;
    let task_manager_at = text_at + TEXT_BYTES;
    let workspace = os.rma_claim(task_manager_at + len32(TASK_MANAGER_NAME.len()) + 1)?;
    let ram = match pool::Ram::new(os) {
        Ok(ram) => ram,
        Err(fail) => {
            os.rma_free(workspace)?;
            return Err(fail);
        }
    };
    let ram_area = ram.area;
    let started = os.write_word(regs.r[12], workspace).and_then(|()| {
        let own = messages::FILE.place(os, workspace)?;
        os.write_bytes(workspace + rom_at, &sprites)?;
        os.write_terminated(
            workspace + suffix_at,
            pool::SUFFIX,
            0,
            pool::SUFFIX.len() + 1,
        )?;
        os.write_terminated(
            workspace + task_manager_at,
            TASK_MANAGER_NAME,
            0,
            TASK_MANAGER_NAME.len() + 1,
        )?;
        os.hold_extension(WindowManager {
            next: slot::FIRST_NEXT,
            rom: workspace + rom_at,
            ram,
            suffix: workspace + suffix_at,
            scratch: workspace + scratch_at,
            scale: workspace + scale_at,
            table: workspace + table_at,
            palette: workspace + palette_at,
            mapping: workspace + mapping_at,
            text: workspace + text_at,
            task_manager_name: workspace + task_manager_at,
            colours: colour::Colours::new(),
            text_ink: (TEXT_BACKGROUND, TEXT_FOREGROUND),
            redrawing: None,
            outside: None,
            font: None,
            tasks: task::Tasks::new(),
            filters: filter::Filters::new(),
            windows: window::Windows::new(),
            icon_bar: bar::IconBar::new(&os.desktop_screen()),
            menus: menu::Menus::new(),
            template: None,
            input: input::Pointer::default(),
            caret: None,
            offering: None,
            command_titles: 0,
            lent: freememory::Lent::default(),
            reversed: false,
            desktop_seen: os.desktop_font(),
            screen_seen: os.desktop_screen(),
            own,
        })
    });
    if let Err(fail) = started {
        let freed = os.rma_free(ram_area);
        os.rma_free(workspace)?;
        freed?;
        return Err(fail);
    }
    os.set_wake_check(Some(poll::check_wakes));
    os.set_wimp_desktop(Some(shown::DESKTOP));
    colour::publish(os)
}

/// Its state given up only once the RAM pool is freed, and the hooks it
/// lent the kernel only after that, so a refusal leaves the module whole.
fn finalise(os: &mut Os<'_>, _regs: &mut Regs) -> Result<(), Fail> {
    template::close_open(os)?;
    task::close_all(os)?;
    freememory::remove(os)?;
    os.close_own(own)?;
    render::lose_desktop_font(os)?;
    let ram = with(os, |wimp| wimp.ram.area)?;
    os.rma_free(ram)?;
    os.set_wake_check(None);
    os.set_wimp_desktop(None);
    os.set_desktop_colours(None);
    os.release_extension::<WindowManager>();
    Ok(())
}

/// Whether SWI `offset` leaves the caller's windows and what the screen shows
/// of them as they are, or draws on the screen as the caller itself does.
const fn leaves_windows(offset: u32) -> bool {
    matches!(
        offset,
        GET_WINDOW_STATE
            | GET_WINDOW_INFO
            | GET_WINDOW_OUTLINE
            | GET_ICON_STATE
            | WHICH_ICON
            | GET_POINTER_INFO
            | GET_CARET_POSITION
            | DECODE_MENU
            | GET_MENU_STATE
            | READ_PALETTE
            | SET_COLOUR
            | TEXT_COLOUR
            | SET_FONT_COLOURS
            | SET_COLOUR_MAPPING
            | READ_PIX_TRANS
            | PLOT_ICON
            | TEXT_OP
            | SPRITE_OP
            | BASE_OF_SPRITES
            | READ_SYS_INFO
    )
}

/// SWI `offset` performed, what the caller drew on the screen since its last
/// taken into its windows first, and the screen held back from it after.
fn perform(os: &mut Os<'_>, offset: u32, regs: &mut Regs) -> Result<(), Fail> {
    if leaves_windows(offset) {
        return answer(os, offset, regs);
    }
    outside::settle(os);
    let answered = answer(os, offset, regs);
    if !matches!(answered, Err(Fail::Unwind(_))) {
        outside::hold_back(os);
    }
    answered
}

fn answer(os: &mut Os<'_>, offset: u32, regs: &mut Regs) -> Result<(), Fail> {
    match offset {
        INITIALISE => task::initialise(os, regs),
        CREATE_WINDOW => window::create(os, regs),
        CREATE_ICON => icon::create(os, regs),
        DELETE_WINDOW => window::delete(os, regs),
        DELETE_ICON => icon::delete(os, regs),
        OPEN_WINDOW => window::open(os, regs),
        CLOSE_WINDOW => window::close(os, regs),
        POLL => poll::poll(os, regs),
        REDRAW_WINDOW => redraw::redraw_window(os, regs),
        UPDATE_WINDOW => redraw::update_window(os, regs),
        GET_RECTANGLE => redraw::get_rectangle(os, regs),
        FORCE_REDRAW => redraw::force_redraw(os, regs),
        PLOT_ICON => render::plot_icon(os, regs),
        SET_PALETTE => colour::set_palette(os, regs),
        READ_PALETTE => colour::read_palette(os, regs),
        SET_COLOUR => colour::set_colour(os, regs),
        TEXT_COLOUR => colour::text_colour(os, regs),
        GET_WINDOW_STATE => window::get_state(os, regs),
        GET_WINDOW_INFO => window::get_info(os, regs),
        SET_ICON_STATE => icon::set_state(os, regs),
        GET_ICON_STATE => icon::get_state(os, regs),
        WHICH_ICON => icon::which(os, regs),
        SET_EXTENT => window::set_extent(os, regs),
        DRAG_BOX => drag_box(os, regs),
        BLOCK_COPY => redraw::block_copy(os, regs),
        READ_PIX_TRANS => pixtrans::read_pix_trans(os, regs),
        SET_MODE => mode::set_mode(os, regs),
        SET_FONT_COLOURS => colour::set_font_colours(os, regs),
        SET_COLOUR_MAPPING => colour::set_colour_mapping(os, regs),
        TEXT_OP => render::text_op(os, regs),
        GET_POINTER_INFO => input::get_pointer_info(os, regs),
        SET_CARET_POSITION => caret::set_position(os, regs),
        GET_CARET_POSITION => caret::get_position(os, regs),
        PROCESS_KEY => caret::process_key(os, regs),
        OPEN_TEMPLATE => template::open(os, regs),
        CLOSE_TEMPLATE => template::close(os, regs),
        LOAD_TEMPLATE => template::load(os, regs),
        GET_WINDOW_OUTLINE => window::get_outline(os, regs),
        RESIZE_ICON => icon::resize(os, regs),
        CREATE_MENU => menu::create(os, regs),
        DECODE_MENU => menu::decode(os, regs),
        CREATE_SUB_MENU => menu::create_sub_menu(os, regs),
        GET_MENU_STATE => menu::get_state(os, regs),
        CLOSE_DOWN => task::close_down(os, regs),
        REPORT_ERROR => report::report_error(os, regs),
        POLL_IDLE => poll::poll_idle(os, regs),
        SEND_MESSAGE => message::send(os, regs),
        SPRITE_OP => pool::sprite_op(os, regs),
        BASE_OF_SPRITES => pool::base_of_sprites(os, regs),
        SLOT_SIZE => slot::slot_size(os, regs),
        READ_SYS_INFO => task::read_sys_info(os, regs),
        REGISTER_FILTER => filter::register(os, regs),
        ADD_MESSAGES => task::add_messages(os, regs),
        REMOVE_MESSAGES => task::remove_messages(os, regs),
        START_TASK => start::start_task(os, regs),
        COMMAND_WINDOW => commandwindow::command_window(os, regs),
        CLAIM_FREE_MEMORY => freememory::claim_free_memory(os, regs),
        EXTEND => nest::extend(os, regs),
        // Refused as RISC OS 5.30 refuses every program it was seen called by.
        SET_WATCHDOG_STATE => Err(not_here(os)),
        _ if (offset as usize) < NAMES.len() => Err(desktop_call(os, chunk::WIMP + offset)),
        _ => Err(os.error_with(SWI_OUT_OF_RANGE, &[WINDOW_MANAGER.title.as_bytes()])),
    }
}
