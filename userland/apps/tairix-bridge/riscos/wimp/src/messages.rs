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
/// A call only the desktop's half answers, `%0` its name. RISC OS gives no
/// such refusal, so it takes the first number of the Window Manager's range.
pub(crate) const DESKTOP_CALL: Error = Error {
    number: 0x280,
    token: "DesktopCall",
};
