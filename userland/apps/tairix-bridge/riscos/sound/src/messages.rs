//! The sound modules' messages: one file in ResourceFS each module reads its
//! errors and texts from, and the errors numbered as RISC OS 5.30's.

use tairix_riscos_kernel::error::Error;
use tairix_riscos_kernel::filing::filetype;
use tairix_riscos_kernel::module::Resource;
use tairix_riscos_kernel::msgtrans::OwnFile;

/// The file.
pub(crate) const FILE: OwnFile = OwnFile::named(b"Resources:$.Resources.Sound.Messages\0");

/// The file as `SoundDMA` lends it to `ResourceFS`.
pub(crate) const RESOURCE: Resource = Resource {
    name: "Resources.Sound.Messages",
    file_type: filetype::TEXT,
    data: include_bytes!("../resources/Messages"),
};

const fn error(number: u32, token: &'static str) -> Error {
    Error { number, token }
}

/// A command's parameters not understood.
pub(crate) const BAD_PARAMETERS: Error = error(0x2_0000, "BadSoundParameters");
/// A channel outside 1 to 8.
pub(crate) const BAD_CHANNEL: Error = error(0x2_0001, "BadChannel");
/// A stereo position outside −127 to 127.
pub(crate) const BAD_STEREO: Error = error(0x2_0002, "BadStereo");
/// A voice outside 0 to 32, or no voice of that name.
pub(crate) const BAD_VOICE: Error = error(0x2_0005, "BadVoice");
/// A voice slot outside 1 to 32.
pub(crate) const BAD_VOICE_INDEX: Error = error(0x2_0008, "BadVoiceIndex");
/// A gain outside 0 to 7.
pub(crate) const BAD_GAIN: Error = error(0x2_0009, "BadGain");
/// A `SharedSound` handler number outside its table.
pub(crate) const BAD_HANDLER: Error = error(0x81_7243, "BadHandler");
/// A `SharedSound` handler number no handler has.
pub(crate) const HANDLER_NOT_INSTALLED: Error = error(0x81_7244, "HandlerNotInstalled");
/// A `SharedSound` driver that is not installed.
pub(crate) const BAD_DRIVER: Error = error(0x81_7245, "BadDriver");
/// `SharedSound`'s active driver, which cannot be removed.
pub(crate) const DRIVER_IN_USE: Error = error(0x81_7247, "DriverInUse");
/// A `SharedSound` SWI past its last.
pub(crate) const UNKNOWN_SWI: Error = error(0x110, "BadSWI");
