//! The Window Manager's messages: its file in ResourceFS, which its errors
//! are looked up in, and the errors, numbered as RISC OS 5.30's where it was
//! recorded giving them.

use tairix_riscos_kernel::error::Error;
use tairix_riscos_kernel::filing::filetype;
use tairix_riscos_kernel::module::Resource;
use tairix_riscos_kernel::msgtrans::OwnFile;

/// The file.
pub(crate) const FILE: OwnFile = OwnFile::named(b"Resources:$.Resources.Wimp.Messages\0");

/// The file as the module lends it to ResourceFS.
pub(crate) const RESOURCE: Resource = Resource {
    name: "Resources.Wimp.Messages",
    file_type: filetype::TEXT,
    data: include_bytes!("../resources/Messages"),
};

/// `*WimpSlot -min` past the application's memory, `%0` the kibibytes asked
/// for.
pub(crate) const NO_ROOM: Error = Error {
    number: 0x1C1,
    token: "NoRoomToStart",
};
/// `*Pointer` given neither 0 nor 1 first.
pub(crate) const BAD_POINTER: Error = Error {
    number: 0x28B,
    token: "BadPointer",
};
/// A `Wimp_SpriteOp` reason it does not pass on.
pub(crate) const BAD_REASON: Error = Error {
    number: 0x29E,
    token: "BadSpriteReason",
};
/// A call of the desktop's half the session does not give the caller, `%0`
/// its name. RISC OS gives no such refusal, so it takes the first number of
/// the Window Manager's range.
pub(crate) const DESKTOP_CALL: Error = Error {
    number: 0x280,
    token: "DesktopCall",
};
/// A message whose size is not a whole number of words from 20 to 256.
pub(crate) const BAD_MESSAGE: Error = Error {
    number: 0x296,
    token: "BadMessageSize",
};
/// A destination that is no task.
pub(crate) const BAD_HANDLE: Error = Error {
    number: 0x298,
    token: "BadHandle",
};
/// A reason `Wimp_SendMessage` sends nothing of.
pub(crate) const BAD_SEND_REASON: Error = Error {
    number: 0x29E,
    token: "BadSendReason",
};
/// A `Wimp_ReadSysInfo` reason it does not answer.
pub(crate) const BAD_SYS_INFO: Error = Error {
    number: 0x29E,
    token: "BadSysInfoReason",
};
/// A poll word in the caller's application space, which is set aside with
/// it.
pub(crate) const POLL_WORD_PLACE: Error = Error {
    number: 0x2A2,
    token: "PollWordPlace",
};
/// A handle that names no window.
pub(crate) const BAD_WINDOW: Error = Error {
    number: 0x288,
    token: "BadWindow",
};
/// An icon put beside an icon-bar icon that is none.
pub(crate) const BAD_ICON: Error = Error {
    number: 0x2A1,
    token: "BadIcon",
};
/// An icon made in the icon bar named by its handle rather than by a place
/// on it.
pub(crate) const WINDOW_DENIED: Error = Error {
    number: 0x29B,
    token: "WindowDenied",
};
/// A filter kind `Wimp_RegisterFilter` does not take.
pub(crate) const BAD_FILTER_REASON: Error = Error {
    number: 0x29E,
    token: "BadFilterReason",
};
/// A window's indirected data more than the workspace given for it holds.
pub(crate) const NO_TEMPLATE_ROOM: Error = Error {
    number: 0x284,
    token: "NoTemplateRoom",
};
/// A window opened past the most the desktop shows at once.
pub(crate) const NO_WINDOW_ROOM: Error = Error {
    number: 0x284,
    token: "NoWindowRoom",
};
/// A window naming a font, loaded with no array to count it in or from a
/// file with no font table.
pub(crate) const UNBOUND_FONT: Error = Error {
    number: 0x28E,
    token: "UnboundFont",
};
/// A template file ending part way through an entry.
pub(crate) const TEMPLATE_END: Error = Error {
    number: 0x2A4,
    token: "TemplateEnd",
};
/// A call the Wimp cannot make where it was made: by a program that is no
/// task, or in a SWI that cannot wait.
pub(crate) const NOT_HERE: Error = Error {
    number: 0x281,
    token: "NotHere",
};
/// `Wimp_TextOp` given a reason past 4.
pub(crate) const BAD_TEXT_OP: Error = Error {
    number: 0x297,
    token: "BadTextOp",
};
/// A palette file of a size `*WimpPalette` does not read.
pub(crate) const BAD_PALETTE_TYPE: Error = Error {
    number: 0x2A8,
    token: "BadPaletteType",
};
/// A palette file's entry that sets no colour of its place.
pub(crate) const BAD_PALETTE_FILE: Error = Error {
    number: 0x294,
    token: "BadPaletteFile",
};
/// `Wimp_SetMode` asked for a mode other than the desktop's.
pub(crate) const UNSUITABLE_MODE: Error = Error {
    number: 0x29C,
    token: "UnsuitableMode",
};
/// `Wimp_OpenWindow` asked to nest windows more deeply than the Wimp keeps
/// them.
pub(crate) const NESTED_TOO_DEEP: Error = Error {
    number: 0x284,
    token: "NestedTooDeep",
};
/// `Wimp_OpenWindow` asked to nest a window in itself or in a window nested
/// in it.
pub(crate) const NESTED_IN_ITSELF: Error = Error {
    number: 0x2AA,
    token: "NestedInItself",
};
/// A Filter Manager deregistration naming no filter it holds.
pub(crate) const UNKNOWN_FILTER: Error = Error {
    number: 0x605,
    token: "UnknownFilter",
};
/// A Task Manager call given a handle that names no task.
pub(crate) const TASK_NOT_KNOWN: Error = Error {
    number: 0x81_F402,
    token: "TaskNotKnown",
};
