//! The messages `FilerSWIs` sends `Filer_Action` its work in, as RISC OS
//! 5.30's were seen to lay them out: the directory the selection is in, the
//! selection's leaves, space-separated, as many messages of them as they
//! fill, then the operation.

use tairix_riscos_kernel::desktop::message::{HEADER, MOST};

/// `Message_FilerSelectionDirectory`: the directory's name.
pub const SELECTION_DIRECTORY: u32 = 0x403;
/// `Message_FilerAddSelection`: leaves, space-separated.
pub const ADD_SELECTION: u32 = 0x404;
/// `Message_FilerAction`: the operation, its options, then what it is given.
pub const ACTION: u32 = 0x405;

/// Where `Message_FilerAction` holds its operation.
pub const OPERATION_AT: usize = HEADER;
/// Where it holds the operation's options.
pub const OPTIONS_AT: usize = HEADER + 4;
/// Where what the operation is given begins.
pub const INFO_AT: usize = HEADER + 8;

/// The most bytes of text a message carries, its terminator after them.
pub const TEXT_MOST: usize = MOST - HEADER - 1;
/// The most bytes of what an operation is given.
pub const INFO_MOST: usize = MOST - INFO_AT;
