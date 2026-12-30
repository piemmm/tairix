//! `gpucheck`: the same work run on a GPU and on the software device, and
//! where their answers differ in each part of it (`plans/GPU.md` GP11.2,
//! GP5.4, GP5.5, GP5.6), and a kernel a program supplies run the same way
//! (`shader`, GP8).
//!
//! The work is, first, the transfers every device runs: words updated into
//! host-visible memory, a fill beside them, both copied through memory the
//! device keeps for itself and back, and a command each device must refuse,
//! all run on every queue family stating transfers, a copy engine among them.
//! Then, on a device that computes, every pass of the pinned set run on its
//! sample; then, on a device stating the uses it makes of its formats, the
//! image work (`images`) and, on one that draws, the render work (`render`);
//! then, on one that computes, an indirect dispatch whose counts are past the
//! device's own, which must lose its context; and last the differential
//! corpus (`corpus`), every instruction the validator admits run and held to
//! the software device's answer. A device is held to no step it states it
//! cannot run, so one serving transfers alone is held to its transfers. Every
//! other step runs on the first queue family running each command it
//! records: one that draws for transfers reaching depth or stencil, one that
//! computes or draws for a colour clear. What each
//! device leaves in memory, and how it refused, is the answer: two devices
//! that agree leave the same bytes and words, refuse the same command for
//! the same reason, and lose the same context.
//!
//! A device that writes its clients' own memory where it lies is held besides,
//! before the work, to what this program then reads there (`in_place`): the
//! reference writes none so.
//!
//! How long a device takes over a few stated jobs is timed apart from all of that
//! (`timing`).

#![no_std]
#![deny(missing_docs)]

extern crate alloc;

#[cfg(test)]
extern crate std;

// The unit tests refuse the host's heap to see each refusal answered.
#[cfg(test)]
#[global_allocator]
static ALLOCATOR: tairix_fuzzseed::meter::Metered = tairix_fuzzseed::meter::Metered;

mod corpus;
mod images;
mod in_place;
pub mod record;
mod render;
mod scene;
mod shader;
mod timing;

pub use corpus::{Held, Output, Ran, SUBGROUPS};
pub use images::shapes::{place as shape_place, SHAPES};
pub use in_place::{in_place, InPlace};
pub use render::picture::{Differing, Picture, Subject};
pub use scene::{memory_for, rendered, Scene};
pub use shader::{
    compare_kernel, lost, marked_at, run_kernel, Answered, Kernel, KernelDifference, KernelError,
    Outcome, Source, DEFAULT_WORDS, MAX_FILE_BYTES, MAX_WORDS,
};
pub use timing::{time, Size, Task, Timed};

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt;

use tairix_abi::time::MonotonicClock;
use tairix_abi::Duration64;
use tairix_gpu::{
    Allocation, AllocationDesc, BindSetEntry, BindSetLayout, Buffer, BufferDesc, BufferUsage,
    CommandBuffer, ComputePipeline, ComputePipelineDesc, Context, ContextDesc, CopyRegion,
    DescriptorType, Device, DeviceInfo, Error, Fence, Format, FormatFeatures, LayoutBinding,
    Limits, Loss, MemoryProperties, NoThreads, PushConstants, QueueCapabilities, QueueFamily,
    Resource, SoftwareDesc, Submission, SubmitError, DEFAULT_SUBGROUP_SIZE,
};
use tairix_shaders::compose::fill;
use tairix_shaders::{Pinned, Refused, SET};
use tairix_spirv::enumerant::Capability;
use tairix_spirv::{Admitted, Module, Stage, Stages};
use tairix_util::getopt::{Arg, Opt, Order, Scan, Takes};
use tairix_util::quote::quote;

/// The usage line the short help shows.
pub const USAGE: &str =
    "usage: gpucheck [--present | --time | --shader FILE [--words N]] [-h | -?]";

/// What a `gpucheck` command line asks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Command<'a> {
    /// Check every served GPU against the software device.
    Check,
    /// Show the present scene full screen through a swapchain, and check
    /// every frame presented was shown.
    Present,
    /// Time every served GPU over stated work.
    Time,
    /// Run the kernel `file` holds over a buffer of `words` on every served
    /// GPU and on the software device.
    Shader {
        /// The file holding the kernel: WGSL source or a SPIR-V module.
        file: &'a str,
        /// The words of the buffer it runs over.
        words: u32,
    },
    /// Show the command's own short help.
    Help,
}

/// Why a `gpucheck` command line was refused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CommandError {
    /// An option the shared `getopt` refuses, worded as it words it.
    Option(tairix_util::getopt::Refusal),
    /// An operand; the command takes none.
    ExtraOperand(String),
    /// A word count that is not a whole number from one to [`MAX_WORDS`].
    Words(String),
    /// A word count without a kernel to run over them.
    WordsWithoutShader,
    /// Two options, each asking for something else instead of the check.
    Exclusive(&'static str, &'static str),
}

impl fmt::Display for CommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Option(refusal) => write!(f, "{refusal}"),
            Self::ExtraOperand(operand) => {
                write!(f, "extra operand {operand}", operand = quote(operand))
            }
            Self::Words(count) => write!(
                f,
                "invalid word count {count}: a whole number from 1 to {MAX_WORDS}",
                count = quote(count)
            ),
            Self::WordsWithoutShader => f.write_str("--words is given only with --shader"),
            Self::Exclusive(one, other) => write!(f, "{one} and {other} exclude each other"),
        }
    }
}

/// What an option of the command line asks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Asked {
    Help,
    Present,
    Time,
    Shader,
    Words,
}

/// The options `gpucheck` takes: what each asks.
const OPTIONS: &[Opt<Asked>] = &[
    Opt::flag('h', &["help"], Asked::Help),
    Opt::letter('?', Takes::Nothing, Asked::Help),
    Opt::long(&["present"], Takes::Nothing, Asked::Present),
    Opt::long(&["time"], Takes::Nothing, Asked::Time),
    Opt::long(&["shader"], Takes::Value, Asked::Shader),
    Opt::long(&["words"], Takes::Value, Asked::Words),
];

/// Read `args`, the command line after the program's name: a help switch
/// anywhere asks for help, and a repeated option's last value stands.
///
/// # Errors
///
/// [`CommandError::Option`] for an option `getopt` refuses,
/// [`CommandError::ExtraOperand`] for an operand, [`CommandError::Words`]
/// for a word count out of range, and [`CommandError::WordsWithoutShader`]
/// or [`CommandError::Exclusive`] for options that do not go together.
pub fn command<'a>(args: &'a [&'a str]) -> Result<Command<'a>, CommandError> {
    let (mut present, mut time) = (false, false);
    let (mut file, mut words, mut operand) = (None, None, None);
    for arg in Scan::new(OPTIONS, args, Order::Permute) {
        match arg.map_err(CommandError::Option)? {
            Arg::Opt(Asked::Help, _) => return Ok(Command::Help),
            Arg::Opt(Asked::Present, _) => present = true,
            Arg::Opt(Asked::Time, _) => time = true,
            Arg::Opt(Asked::Shader, value) => file = value,
            Arg::Opt(Asked::Words, value) => words = value,
            Arg::Operand(found) => {
                operand.get_or_insert(found);
            }
        }
    }
    if let Some(operand) = operand {
        return Err(CommandError::ExtraOperand(String::from(operand)));
    }
    let instead = [
        ("--present", present),
        ("--time", time),
        ("--shader", file.is_some()),
    ];
    let mut instead = instead.iter().filter(|(_, asked)| *asked);
    if let (Some(&(one, _)), Some(&(other, _))) = (instead.next(), instead.next()) {
        return Err(CommandError::Exclusive(one, other));
    }
    match (file, words) {
        (None, Some(_)) => Err(CommandError::WordsWithoutShader),
        (None, None) if present => Ok(Command::Present),
        (None, None) if time => Ok(Command::Time),
        (None, None) => Ok(Command::Check),
        (Some(file), words) => {
            let words = match words {
                None => DEFAULT_WORDS,
                Some(count) => count
                    .parse::<u32>()
                    .ok()
                    .filter(|&count| (1..=MAX_WORDS).contains(&count))
                    .ok_or_else(|| CommandError::Words(String::from(count)))?,
            };
            Ok(Command::Shader { file, words })
        }
    }
}

/// The bytes of each memory the transfers run through.
const BYTES: u64 = 64 << 10;

/// The longest the work takes on any device.
pub const DEADLINE: Duration64 = Duration64::from_secs(DEADLINE_SECS);

/// How long the CPU waits on the work: as long again past its deadline,
/// which runs only once the device starts the work, for it to start and for
/// its end to be told.
const WAIT: Duration64 = Duration64::from_secs(2 * DEADLINE_SECS);

const DEADLINE_SECS: i64 = 10;

/// The memory the reference is made for: the half its heap offers holds the
/// work's memory and its pipelines with room to spare.
const REFERENCE_MEMORY: u64 = 16 << 20;

/// What the transfers left on one queue family.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Transferred {
    /// The family they ran on.
    pub family: u32,
    /// Their host-visible memory, read back once they ran.
    pub bytes: Vec<u8>,
    /// The refusal of a fill past its buffer.
    pub refused: Option<SubmitError>,
}

/// What a device answered the work.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Answer {
    /// What the transfers left on each family stating them, in order.
    pub transfers: Vec<Transferred>,
    /// What each pass of the pinned set left in each of its bindings, in the
    /// set's order; `None` where no family computes.
    pub passes: Option<Vec<Vec<Vec<u32>>>>,
    /// What the image work left; `None` where the device states not every
    /// use it makes of its formats.
    pub images: Option<Images>,
    /// What the render work left; `None` where the device draws nothing or
    /// states not every use it makes of its formats.
    pub render: Option<Rendered>,
    /// How a dispatch past the device's counts was answered; `None` where no
    /// count is past them or no family computes.
    pub past_counts: Option<Result<(), Error>>,
    /// What each kernel of the differential corpus left, in its order.
    pub corpus: Vec<Ran>,
}

/// What the image work left.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Images {
    /// What its copies, clears and dispatch left, read back.
    pub bytes: Vec<u8>,
    /// Each of [`SHAPES`] read back once copied through: its levels in turn,
    /// each level's layers in turn, then parts of some.
    pub shapes: Vec<Vec<u8>>,
    /// Each format the device samples, with the texels a dispatch fetched of
    /// it: four words a texel, its channels' bits.
    pub fetched: Vec<(Format, Vec<u32>)>,
    /// Each depth the device samples, with its texels compared with a
    /// reference just below their reads and one just above: two words a
    /// texel, each answer's bits.
    pub compared: Vec<(Format, Vec<u32>)>,
    /// Each format the work filters that the device filters, with its
    /// filtered samples: four words a sample, its channels' bits.
    pub filtered: Vec<(Format, Vec<u32>)>,
    /// The bits of a texel and of a level the device states its filter's
    /// weights are taken to.
    pub precision: [u32; 2],
}

/// What the render work left.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Rendered {
    /// Its first three passes' colour target, tags, stencil and float
    /// target, in that order.
    pub passes: Vec<u8>,
    /// What its four-sample pass resolved to; `None` where the device
    /// states no four samples of the colour format.
    pub resolved: Option<Vec<u8>>,
    /// The pictures its wide passes left and those of each format's target:
    /// all whose formats' uses the device states.
    pub pictures: Vec<Picture>,
    /// Each part of them the device refused before it had drawn them all.
    pub refused: Vec<Refusal>,
    /// What a draw from a record naming its first instance left, or what
    /// its submission was answered with.
    pub first_instance: Result<Vec<u8>, Error>,
    /// Whether the device states first instances read from records: one
    /// that does not must lose that draw's context.
    pub states_first_instance: bool,
}

/// How a device stating no first instances read from records must answer a
/// draw from a record naming one.
const LOST: Result<Vec<u8>, Error> = Err(Error::Lost(Loss::Fault));

/// A step of the work a device refused, and why.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Refusal {
    /// The transfers, the pinned set or a pass of it by name, the image
    /// work, the render work or a part of its pictures, or the dispatch past
    /// the device's counts.
    pub step: &'static str,
    /// The queue family the step ran on, where it runs on each.
    pub family: Option<u32>,
    /// What the device answered.
    pub why: Error,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.step)?;
        if let Some(family) = self.family {
            write!(f, " on queue family {family}")?;
        }
        write!(f, ": {}", self.why)
    }
}

/// The steps a refusal names, besides the pinned passes.
const TRANSFERS: &str = "the transfers";
const PINNED_SET: &str = "the pinned set";
const IMAGES: &str = "the image work";
const RENDER: &str = "the render work";
const PAST_COUNTS: &str = "a dispatch past the device's counts";

/// Where a device's answer differs from the reference's.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Difference {
    /// The device refused a step of the work, where the reference ran it.
    Refused(Refusal),
    /// The reference refused a step of the work, so the device was not held to
    /// all it left.
    Unheld(Refusal),
    /// A byte of the transfers' memory differs: the family they ran on, the
    /// byte's offset, the device's and the reference's.
    Byte {
        /// The family the transfers ran on.
        family: u32,
        /// Its offset into the host-visible memory.
        at: usize,
        /// What the device left there.
        device: u8,
        /// What the reference left there.
        reference: u8,
    },
    /// The command both must refuse was refused differently, or not at all.
    Refusal {
        /// The family it was submitted to.
        family: u32,
        /// The device's refusal.
        device: Option<SubmitError>,
        /// The reference's.
        reference: Option<SubmitError>,
    },
    /// A byte of this program's own memory the device was to write where it
    /// lies differs from what it was to hold.
    InPlace {
        /// Its place in the memory.
        at: usize,
        /// What it reads.
        reads: u8,
        /// What it was to hold.
        held: u8,
    },
    /// A word a pinned pass left differs.
    Pass {
        /// The pass.
        name: &'static str,
        /// The binding holding the word.
        binding: usize,
        /// Its place among the binding's words.
        at: usize,
        /// What the device left there.
        device: u32,
        /// What the reference left there.
        reference: u32,
    },
    /// A value the image work left differs.
    Image(ImageDifference),
    /// A byte the render work's first three passes left differs: its place
    /// among what they read back, the device's and the reference's.
    Render {
        /// Its place among the bytes the passes read back.
        at: usize,
        /// What the device left there.
        device: u8,
        /// What the reference left there.
        reference: u8,
    },
    /// A byte the render work's four-sample pass resolved to differs.
    Resolved {
        /// Its place among the bytes the pass resolved to.
        at: usize,
        /// What the device left there.
        device: u8,
        /// What the reference left there.
        reference: u8,
    },
    /// Texels of a picture the render work left differ.
    Picture {
        /// What it is of.
        of: Subject,
        /// Those that do.
        texels: Differing,
        /// The first's bytes as the device left them.
        device: Vec<u8>,
        /// As the reference left them.
        reference: Vec<u8>,
    },
    /// A byte a draw from a record naming its first instance left differs.
    FirstInstance {
        /// Its place among the bytes the draw left.
        at: usize,
        /// What the device left there.
        device: u8,
        /// What the reference left there.
        reference: u8,
    },
    /// A draw from a record naming its first instance was answered otherwise
    /// than the device's statement demands: drawn where it states first
    /// instances read from records, its context lost where it does not.
    FirstInstanceAnswer {
        /// How the device answered it.
        device: Result<(), Error>,
        /// How it must answer it.
        expected: Result<(), Error>,
    },
    /// A dispatch past the device's counts was answered otherwise.
    PastCounts {
        /// The device's answer.
        device: Option<Result<(), Error>>,
        /// The reference's.
        reference: Option<Result<(), Error>>,
    },
    /// Words a kernel of the corpus left are past what they are held to.
    Corpus {
        /// The kernel's family.
        family: &'static str,
        /// The instruction the first answers.
        case: &'static str,
        /// What the device left there.
        device: u32,
        /// What the reference left there.
        reference: u32,
        /// How many they are, and how many are held.
        words: [usize; 2],
        /// The other instructions any answers.
        others: Vec<&'static str>,
    },
}

/// A byte of what `of` names, at `at`, a device left otherwise than the
/// reference did.
fn write_byte(
    f: &mut fmt::Formatter<'_>,
    (at, of): (usize, &str),
    (device, reference): (u8, u8),
) -> fmt::Result {
    write!(
        f,
        "byte {at} of {of} reads {device:#04x} where the software device left {reference:#04x}"
    )
}

impl fmt::Display for Difference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(refusal) => write!(f, "refused {refusal}"),
            Self::Unheld(refusal) => write!(
                f,
                "could not be held to all of the work: the software device refused {refusal}"
            ),
            Self::Byte {
                family,
                at,
                device,
                reference,
            } => write!(
                f,
                "on queue family {family}, byte {at} reads {device:#04x} where the software device left {reference:#04x}"
            ),
            Self::Refusal {
                family,
                device,
                reference,
            } => {
                write!(f, "on queue family {family}, a fill past its buffer was ")?;
                write_answer(f, device.as_ref())?;
                f.write_str(" where the software device's was ")?;
                write_answer(f, reference.as_ref())
            }
            Self::InPlace { at, reads, held } => write!(
                f,
                "byte {at} of this program's own memory reads {reads:#04x} where the GPU was to leave {held:#04x}"
            ),
            Self::Pass {
                name,
                binding,
                at,
                device,
                reference,
            } => write!(
                f,
                "the {name} pass left {device:#010x} at word {at} of binding {binding} where the software device left {reference:#010x}"
            ),
            Self::Image(difference) => write!(f, "{difference}"),
            Self::Render {
                at,
                device,
                reference,
            } => write_byte(f, (*at, "the render work"), (*device, *reference)),
            Self::Resolved {
                at,
                device,
                reference,
            } => write_byte(f, (*at, "the resolved samples"), (*device, *reference)),
            Self::Picture {
                of,
                texels,
                device,
                reference,
            } => {
                write!(f, "{of} differs {texels}, reads ")?;
                write_bytes(f, device)?;
                f.write_str(" where the software device left ")?;
                write_bytes(f, reference)
            }
            Self::FirstInstance {
                at,
                device,
                reference,
            } => write!(
                f,
                "byte {at} of the draw naming its first instance reads {device:#04x} where the software device left {reference:#04x}"
            ),
            Self::FirstInstanceAnswer { device, expected } => {
                f.write_str("a draw naming its first instance was ")?;
                write_ran(f, device)?;
                f.write_str(" where it must be ")?;
                write_ran(f, expected)
            }
            Self::PastCounts { device, reference } => {
                f.write_str("a dispatch past the device's counts was ")?;
                write_outcome(f, device.as_ref())?;
                f.write_str(" where the software device's was ")?;
                write_outcome(f, reference.as_ref())
            }
            Self::Corpus {
                family,
                case,
                device,
                reference,
                words: [wrong, held],
                others,
            } => {
                write!(
                    f,
                    "{family}: {case} left {device:#010x} where the software device left \
                     {reference:#010x}; {wrong} of its {held} words differ"
                )?;
                write_others(f, others)
            }
        }
    }
}

/// The instructions past the first a family's words differ in, where any do.
fn write_others(f: &mut fmt::Formatter<'_>, others: &[&str]) -> fmt::Result {
    for (at, other) in others.iter().enumerate() {
        f.write_str(if at == 0 { ", also from " } else { ", " })?;
        f.write_str(other)?;
    }
    Ok(())
}

/// Where the image work a device left differs from the reference's.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ImageDifference {
    /// A byte its copies, clears and dispatch left: its place among what
    /// they read back, the device's and the reference's.
    Byte {
        /// Its place among the bytes the image work read back.
        at: usize,
        /// What the device left there.
        device: u8,
        /// What the reference left there.
        reference: u8,
    },
    /// A byte of one of [`SHAPES`] read back differs.
    Shape {
        /// The shape's place in [`SHAPES`].
        shape: usize,
        /// The level the byte lies in.
        level: u32,
        /// The layer it lies in.
        layer: u32,
        /// Its place in that layer of that level, read back packed.
        at: u64,
        /// What the device left there.
        device: u8,
        /// What the reference left there.
        reference: u8,
    },
    /// A channel of a texel fetched of a format reads differently.
    Fetched {
        /// The format fetched.
        format: Format,
        /// The texel's place in its image's rows.
        texel: usize,
        /// Its channel.
        channel: usize,
        /// The channel's bits as the device fetched them.
        device: u32,
        /// As the reference fetched them.
        reference: u32,
    },
    /// A texel of a depth compared with a reference just past its reads
    /// answers differently.
    Compared {
        /// The depth's format.
        format: Format,
        /// The texel's place in its image's rows.
        texel: usize,
        /// Whether its reference lies just above its reads, not just below.
        above: bool,
        /// The device's answer, as a single's bits.
        device: u32,
        /// The reference's, likewise.
        reference: u32,
    },
    /// A channel of a filtered sample lies past what the device's stated
    /// precision allows of the reference's.
    Filtered {
        /// The format sampled.
        format: Format,
        /// The sample's place among the samples taken.
        sample: usize,
        /// Its channel.
        channel: usize,
        /// The device's sample, as a single's bits.
        device: u32,
        /// The reference's, likewise.
        reference: u32,
        /// How far apart they may lie, as a double's bits.
        allowed: u64,
    },
}

impl fmt::Display for ImageDifference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Byte {
                at,
                device,
                reference,
            } => write!(
                f,
                "byte {at} of the image work reads {device:#04x} where the software device left {reference:#04x}"
            ),
            Self::Shape {
                shape,
                level,
                layer,
                at,
                device,
                reference,
            } => {
                let desc = SHAPES.get(*shape);
                let (format, extent) = (desc.map(|d| d.format), desc.map(|d| d.extent));
                write!(f, "byte {at} of layer {layer} of level {level} of the ")?;
                if let (Some(format), Some(extent)) = (format, extent) {
                    write!(
                        f,
                        "{}x{}x{} {format:?} image",
                        extent.width, extent.height, extent.depth
                    )?;
                }
                write!(
                    f,
                    " reads {device:#04x} where the software device left {reference:#04x}"
                )
            }
            Self::Fetched {
                format,
                texel,
                channel,
                device,
                reference,
            } => write!(
                f,
                "channel {channel} of texel {texel} fetched from the {format:?} image reads {device:#010x} where the software device fetched {reference:#010x}"
            ),
            Self::Compared {
                format,
                texel,
                above,
                device,
                reference,
            } => write!(
                f,
                "texel {texel} of the {format:?} image compared with a reference just {} its depth answers {} where the software device answered {}",
                if *above { "above" } else { "below" },
                f32::from_bits(*device),
                f32::from_bits(*reference),
            ),
            Self::Filtered {
                format,
                sample,
                channel,
                device,
                reference,
                allowed,
            } => write!(
                f,
                "channel {channel} of filtered sample {sample} of the {format:?} image reads {} where the software device's {} allows {} either way",
                f32::from_bits(*device),
                f32::from_bits(*reference),
                f64::from_bits(*allowed),
            ),
        }
    }
}

/// `bytes` in the order memory holds them.
fn write_bytes(f: &mut fmt::Formatter<'_>, bytes: &[u8]) -> fmt::Result {
    for (at, byte) in bytes.iter().enumerate() {
        let gap = if at == 0 { "" } else { " " };
        write!(f, "{gap}{byte:02x}")?;
    }
    Ok(())
}

/// How a submission was answered: run, or refused and why.
fn write_answer(f: &mut fmt::Formatter<'_>, refused: Option<&SubmitError>) -> fmt::Result {
    match refused {
        None => f.write_str("run"),
        Some(refused) => write!(f, "refused ({refused})"),
    }
}

/// How a dispatch past the device's counts was answered.
fn write_outcome(f: &mut fmt::Formatter<'_>, outcome: Option<&Result<(), Error>>) -> fmt::Result {
    match outcome {
        None => f.write_str("not made, no count being past the device's"),
        Some(ran) => write_ran(f, ran),
    }
}

/// How a submitted piece of work was answered: run, or answered an error.
fn write_ran(f: &mut fmt::Formatter<'_>, ran: &Result<(), Error>) -> fmt::Result {
    match ran {
        Ok(()) => f.write_str("run"),
        Err(why) => write!(f, "answered ({why})"),
    }
}

/// How wide the subgroups are of the software device a device of `info` is
/// held to: as its own where it runs their operations, whose answers depend on
/// it.
#[must_use]
pub fn reference_width(info: &DeviceInfo) -> u32 {
    if info.runs(Capability::GROUP_NON_UNIFORM) {
        info.limits.subgroup_size
    } else {
        DEFAULT_SUBGROUP_SIZE
    }
}

/// The software device the work is held to, its subgroups `width` invocations
/// wide, reading its deadlines from `clock`.
///
/// # Errors
///
/// What the software device refused.
pub fn reference(
    width: u32,
    clock: Arc<dyn MonotonicClock + Send + Sync>,
) -> Result<Device, Error> {
    grouping((REFERENCE_MEMORY, width), clock)
}

/// A software device of a machine of `memory_bytes`, reading its deadlines
/// from `clock` and running its work on the thread that readies it.
///
/// # Errors
///
/// What the software device refused.
pub fn software(
    memory_bytes: u64,
    clock: Arc<dyn MonotonicClock + Send + Sync>,
) -> Result<Device, Error> {
    grouping((memory_bytes, DEFAULT_SUBGROUP_SIZE), clock)
}

/// The same, its subgroups `width` invocations wide.
fn grouping(
    (memory_bytes, width): (u64, u32),
    clock: Arc<dyn MonotonicClock + Send + Sync>,
) -> Result<Device, Error> {
    Device::software(&SoftwareDesc {
        memory_bytes,
        clock,
        runner: Arc::new(tairix_parallel::Serial),
        threads: &NoThreads,
        subgroup_size: width,
    })
}

/// The first host-visible, coherent memory type of `device`: what all the
/// memory the CPU reads and writes is made of.
///
/// # Errors
///
/// [`Error::NoSuchMemoryType`] where the device has none.
fn near(device: &Device) -> Result<u32, Error> {
    let memory = device.info().host_memory();
    memory.ok_or(Error::NoSuchMemoryType)
}

/// The first memory type `device` keeps to itself, where it has any.
fn own_memory(device: &Device) -> Option<u32> {
    let shared = MemoryProperties::HOST_VISIBLE.with(MemoryProperties::CLIENT);
    device.info().memory_where(|kind| !kind.intersects(shared))
}

/// Whether `device` states each use `uses` names of its format.
fn states_uses(device: &Device, uses: &[(Format, FormatFeatures)]) -> bool {
    let formats = &device.info().formats;
    uses.iter()
        .all(|&(format, wanted)| formats.get(format).contains(wanted))
}

/// Each of `resources` bound in turn, from binding 0.
fn in_binding_order<'a, const N: usize>(resources: &'a [Resource<'a>; N]) -> [BindSetEntry<'a>; N] {
    let mut next = 0;
    resources.each_ref().map(|resource| {
        let binding = next;
        next += 1;
        BindSetEntry {
            binding,
            resources: core::slice::from_ref(resource),
        }
    })
}

/// A buffer for `usage` over memory of its own: `size` bytes of type
/// `memory_type`.
fn buffer(
    context: &Context,
    (memory_type, size): (u32, u64),
    usage: BufferUsage,
) -> Result<(Allocation, Buffer), Error> {
    let memory = context.allocate(&AllocationDesc { size, memory_type })?;
    let buffer = context.create_buffer(
        &memory,
        &BufferDesc {
            offset: 0,
            size,
            usage,
        },
    )?;
    Ok((memory, buffer))
}

/// The words the work updates into memory: a pattern no two runs of zeros
/// or ones could pass for.
fn pattern(len: usize) -> Vec<u8> {
    (0..len)
        .map(|at| u8::try_from((at * 151 + 7) % 251).unwrap_or(0))
        .collect()
}

fn bytes_of(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|word| word.to_le_bytes()).collect()
}

/// The first queue family of `device` stating `work`.
///
/// # Errors
///
/// [`Error::Unsupported`] where none states it.
pub fn family(device: &Device, work: QueueCapabilities) -> Result<u32, Error> {
    family_where(device, |family| family.capabilities.contains(work))
}

/// The first queue family of `device` that clears colour: one that computes
/// or draws.
///
/// # Errors
///
/// [`Error::Unsupported`] where none does.
pub fn clearing(device: &Device) -> Result<u32, Error> {
    family_where(device, QueueFamily::clears_colour)
}

fn family_where(device: &Device, runs: impl Fn(&QueueFamily) -> bool) -> Result<u32, Error> {
    device
        .info()
        .queue_families
        .iter()
        .position(runs)
        .and_then(|index| u32::try_from(index).ok())
        .ok_or(Error::Unsupported)
}

/// Submit `commands` to `context`'s first queue of family `family`: refused,
/// or answered.
fn submit(context: &Context, family: u32, commands: &CommandBuffer) -> Result<(), Error> {
    queued(context, family, commands)?.wait(WAIT)
}

/// The same, not waited for: what it signals as it ends.
fn queued(context: &Context, family: u32, commands: &CommandBuffer) -> Result<Fence, Error> {
    let queue = context.queue(family, 0)?;
    let fence = queue.submit(&Submission {
        command_buffers: &[commands],
        waits: &[],
        signals: &[],
        deadline: DEADLINE,
    });
    fence.map_err(|refused| refused.error)
}

/// A refusal, named for the work's step `step`.
fn at(step: &'static str) -> impl Fn(Error) -> Refusal {
    move |why| Refusal {
        step,
        family: None,
        why,
    }
}

/// Run the work on `device`.
///
/// # Errors
///
/// The step the device refused that every device must run, and why.
pub fn work(device: &Device) -> Result<Answer, Refusal> {
    let near = near(device).map_err(at(TRANSFERS))?;
    let mut transferred = Vec::new();
    for (family, stated) in (0u32..).zip(&device.info().queue_families) {
        if stated.capabilities.contains(QueueCapabilities::TRANSFER) {
            let refused = |why| Refusal {
                step: TRANSFERS,
                family: Some(family),
                why,
            };
            transferred.push(transfers(device, (near, family)).map_err(refused)?);
        }
    }
    if transferred.is_empty() {
        return Err(at(TRANSFERS)(Error::Unsupported));
    }
    let passes = match family(device, QueueCapabilities::COMPUTE) {
        Ok(compute) => Some(passes(device, (near, compute))?),
        Err(_) => None,
    };
    let images = images::work(device, near).map_err(at(IMAGES))?;
    let render = render::work(device, near).map_err(at(RENDER))?;
    let past_counts = past_counts(device, near).map_err(at(PAST_COUNTS))?;
    let corpus = corpus::run(device)?;
    Ok(Answer {
        transfers: transferred,
        passes,
        images,
        render,
        past_counts,
        corpus,
    })
}

/// What every pass of the pinned set leaves, each run on a queue of family
/// `compute` through host-visible memory of type `near`.
fn passes(device: &Device, (near, compute): (u32, u32)) -> Result<Vec<Vec<Vec<u32>>>, Refusal> {
    let context = device
        .create_context(&ContextDesc::default())
        .map_err(at(PINNED_SET))?;
    let limits = &device.info().limits;
    SET.iter()
        .map(|pinned| pass(&context, (near, compute, limits), pinned).map_err(at(pinned.name)))
        .collect()
}

/// The transfers on a queue of `family`, through host-visible memory of type
/// `near`: the bytes they leave, and how the fill past its buffer was
/// refused.
fn transfers(device: &Device, (near, family): (u32, u32)) -> Result<Transferred, Error> {
    let far = own_memory(device).unwrap_or(near);
    let context = device.create_context(&ContextDesc::default())?;
    let copies = BufferUsage::TRANSFER_SRC.with(BufferUsage::TRANSFER_DST);
    let (memory, staging) = buffer(&context, (near, BYTES), copies)?;
    let (_kept, deep) = buffer(&context, (far, BYTES), copies)?;
    let mut commands = context.command_buffer();
    commands.update_buffer(&staging, 0, &pattern(4096))?;
    commands.fill_buffer(&staging, 4096, 4096, 0x5a5a_a5a5)?;
    commands.copy_buffer(
        &staging,
        &deep,
        &[CopyRegion {
            src_offset: 0,
            dst_offset: 400,
            size: 8192,
        }],
    )?;
    commands.copy_buffer(
        &deep,
        &staging,
        &[CopyRegion {
            src_offset: 0,
            dst_offset: 16 << 10,
            size: 16 << 10,
        }],
    )?;
    submit(&context, family, &commands)?;
    let mut past = context.command_buffer();
    past.fill_buffer(&staging, 0, BYTES + 4, 0)?;
    let refused = context
        .queue(family, 0)?
        .submit(&Submission {
            command_buffers: &[&past],
            waits: &[],
            signals: &[],
            deadline: DEADLINE,
        })
        .err();
    let mut bytes = vec![0; usize::try_from(BYTES).map_err(|_| Error::TooLarge)?];
    memory.read(0, &mut bytes)?;
    Ok(Transferred {
        family,
        bytes,
        refused,
    })
}

/// The compute pipeline of `spirv`'s entry point `entry`, laid out as the
/// module states with `push` bytes of push constants, its set's layout, and
/// that set's bindings.
fn pipeline(
    context: &Context,
    (spirv, entry_point): (&[u8], &str),
    push: u32,
) -> Result<(ComputePipeline, BindSetLayout, Vec<LayoutBinding>), Error> {
    let module = Module::decode(spirv).map_err(|_| Error::Malformed)?;
    let admitted = Admitted::new(module).map_err(|_| Error::Malformed)?;
    let entry = admitted
        .entry_point(entry_point, Stage::Compute)
        .ok_or(Error::EntryPoint)?;
    let bindings = entry
        .bindings()
        .iter()
        .map(|binding| LayoutBinding::unsampled(binding, Stages::COMPUTE))
        .collect::<Option<Vec<LayoutBinding>>>()
        .ok_or(Error::Unsupported)?;
    let (pipeline, layout) = compute_pipeline(context, (admitted, entry_point), (&bindings, push))?;
    Ok((pipeline, layout, bindings))
}

/// The compute pipeline of `module`'s entry point `entry_point` in
/// `context`, its one set laid out as `bindings`, with `push` bytes of push
/// constants; and that set's layout.
fn compute_pipeline(
    context: &Context,
    (module, entry_point): (Admitted, &str),
    (bindings, push): (&[LayoutBinding], u32),
) -> Result<(ComputePipeline, BindSetLayout), Error> {
    let layout = context.create_bind_set_layout(bindings)?;
    let stages = if push == 0 {
        Stages::NONE
    } else {
        Stages::COMPUTE
    };
    let laid_out = context.create_pipeline_layout(
        &[&layout],
        PushConstants {
            bytes: push,
            stages,
        },
    )?;
    let shader = context.create_shader_module(module)?;
    let pipeline = context.create_compute_pipeline(&ComputePipelineDesc {
        module: &shader,
        entry_point,
        layout: &laid_out,
        specialization: &[],
    })?;
    Ok((pipeline, layout))
}

/// What the pinned pass `pinned` leaves of its sample in each binding, run
/// in `context` on a queue of family `compute` through host-visible memory of
/// type `near`; a binding's range is whole granules of the robust accesses
/// `limits` state for its kind, the words past the sample's left unread.
fn pass(
    context: &Context,
    (near, compute, limits): (u32, u32, &Limits),
    pinned: &Pinned,
) -> Result<Vec<Vec<u32>>, Error> {
    let sample = (pinned.sample)().map_err(|refused| match refused {
        Refused::OutOfMemory => Error::OutOfMemory,
        _ => Error::Malformed,
    })?;
    let push = u32::try_from(sample.push.len() * 4).map_err(|_| Error::TooLarge)?;
    let (pipeline, layout, bindings) = pipeline(context, (pinned.spirv, "main"), push)?;
    let mut held = Vec::new();
    for binding in &bindings {
        let words = sample
            .buffers
            .get(binding.binding as usize)
            .ok_or(Error::Bindings)?;
        let (usage, granule) = match binding.kind {
            DescriptorType::UniformBuffer => {
                (BufferUsage::UNIFORM, limits.uniform_buffer_size_alignment)
            }
            DescriptorType::StorageBuffer => {
                (BufferUsage::STORAGE, limits.storage_buffer_size_alignment)
            }
            _ => return Err(Error::Unsupported),
        };
        let size = u64::try_from(words.len().max(1) * 4)
            .map_err(|_| Error::TooLarge)?
            .next_multiple_of(granule.max(4));
        let (memory, buffer) = buffer(context, (near, size), usage)?;
        memory.write(0, &bytes_of(words))?;
        held.push((memory, buffer, size, words.len()));
    }
    let resources: Vec<Resource<'_>> = held
        .iter()
        .map(|(_, buffer, size, _)| Resource::Buffer {
            buffer,
            offset: 0,
            size: *size,
        })
        .collect();
    let entries: Vec<BindSetEntry<'_>> = bindings
        .iter()
        .zip(&resources)
        .map(|(binding, resource)| BindSetEntry {
            binding: binding.binding,
            resources: core::slice::from_ref(resource),
        })
        .collect();
    let set = context.create_bind_set(&layout, &entries)?;
    let mut commands = context.command_buffer();
    commands.dispatch(&pipeline, &[&set], &bytes_of(&sample.push), sample.groups)?;
    submit(context, compute, &commands)?;
    let mut left = Vec::new();
    for (memory, _, _, len) in &held {
        let mut bytes = vec![0; len * 4];
        memory.read(0, &mut bytes)?;
        let (words, _) = bytes.as_chunks::<4>();
        left.push(words.iter().map(|word| u32::from_le_bytes(*word)).collect());
    }
    Ok(left)
}

/// How a fill dispatched indirectly with counts one past `device`'s along
/// its narrowest axis is answered, in a context of its own since it must be
/// lost; `None` where every axis takes any count or no family computes.
fn past_counts(device: &Device, near: u32) -> Result<Option<Result<(), Error>>, Error> {
    let Ok(compute) = family(device, QueueCapabilities::COMPUTE) else {
        return Ok(None);
    };
    let most = device.info().limits.max_workgroup_count;
    let Some((axis, &narrowest)) = most.iter().enumerate().min_by_key(|&(_, count)| *count) else {
        return Ok(None);
    };
    let Some(past) = narrowest.checked_add(1) else {
        return Ok(None);
    };
    let mut counts = [1; 3];
    counts[axis] = past;
    let context = device.create_context(&ContextDesc::default())?;
    let push = u32::try_from(fill::WORDS * 4).map_err(|_| Error::TooLarge)?;
    let (pipeline, layout, _) = pipeline(&context, (fill::SPIRV, "main"), push)?;
    let surface_bytes = 64 * 4;
    let (_memory, surface) = buffer(&context, (near, surface_bytes), BufferUsage::STORAGE)?;
    let (arguments, read) = buffer(&context, (near, 16), BufferUsage::INDIRECT)?;
    arguments.write(0, &bytes_of(&counts))?;
    let set = context.create_bind_set(
        &layout,
        &[BindSetEntry {
            binding: fill::TARGET,
            resources: &[Resource::Buffer {
                buffer: &surface,
                offset: 0,
                size: surface_bytes,
            }],
        }],
    )?;
    let words = fill::Push {
        stride: 8,
        left: 0,
        top: 0,
        width: 8,
        height: 8,
        pixel: 1,
    }
    .words();
    let mut commands = context.command_buffer();
    commands.dispatch_indirect(&pipeline, &[&set], &bytes_of(&words), (&read, 0))?;
    Ok(Some(submit(&context, compute, &commands)))
}

/// Where the transfers on each of a device's families, `answered`, differ
/// from the reference's on its one family, the first of `expected`: `found`
/// takes each family's first byte that does, and its refusal.
fn compare_transfers(
    answered: &[Transferred],
    expected: &[Transferred],
    found: &mut Vec<Difference>,
) {
    let Some(held) = expected.first() else {
        return;
    };
    for left in answered {
        if let Some((at, device, reference)) = first_difference(&left.bytes, &held.bytes) {
            found.push(Difference::Byte {
                family: left.family,
                at,
                device,
                reference,
            });
        }
        if left.refused != held.refused {
            found.push(Difference::Refusal {
                family: left.family,
                device: left.refused,
                reference: held.refused,
            });
        }
    }
}

/// Where the pinned passes' words a device left, `answered`, differ from the
/// reference's, `expected`: `found` takes the first of each pass, in the set's
/// order.
fn compare_passes(
    answered: &[Vec<Vec<u32>>],
    expected: &[Vec<Vec<u32>>],
    found: &mut Vec<Difference>,
) {
    for ((pinned, left), held) in SET.iter().zip(answered).zip(expected) {
        let mut words = left
            .iter()
            .zip(held)
            .enumerate()
            .flat_map(|(binding, (left, held))| {
                left.iter()
                    .zip(held)
                    .enumerate()
                    .map(move |(at, (&device, &reference))| (binding, at, device, reference))
            });
        if let Some((binding, at, device, reference)) =
            words.find(|&(_, _, device, reference)| device != reference)
        {
            found.push(Difference::Pass {
                name: pinned.name,
                binding,
                at,
                device,
                reference,
            });
        }
    }
}

/// The steps of the work and the corpus's families `answer`'s device was not
/// held to, in the order the work runs them: those it states it cannot run.
#[must_use]
pub fn unheld(answer: &Answer) -> Vec<&'static str> {
    let steps = [
        (answer.passes.is_none(), PINNED_SET),
        (answer.images.is_none(), IMAGES),
        (answer.render.is_none(), RENDER),
        (answer.past_counts.is_none(), PAST_COUNTS),
    ];
    let pictures = answer.render.iter().flat_map(|render| {
        let left = |name| {
            let named = Subject::Named(name);
            render.pictures.iter().any(|picture| picture.of == named)
        };
        render::named().filter(move |name| !left(*name))
    });
    steps
        .into_iter()
        .filter_map(|(unheld, step)| unheld.then_some(step))
        .chain(pictures)
        .chain(
            answer
                .corpus
                .iter()
                .filter(|ran| ran.left.is_none())
                .map(|ran| ran.family),
        )
        .collect()
}

/// How a device that answered `answer`, agreeing with the reference, and wrote
/// this program's own memory as `in_place` found is said to agree: naming what
/// it was not held to, so a run shows what it checked.
#[must_use]
pub fn agreement(answer: &Answer, in_place: InPlace) -> String {
    let mut said = String::from("agrees with the software device");
    let mut unheld = unheld(answer);
    if matches!(in_place, InPlace::Unstated | InPlace::Unmapped) {
        unheld.push(in_place::STEP);
    }
    if !unheld.is_empty() {
        said.push_str("; not held to ");
        said.push_str(&unheld.join(", "));
    }
    said
}

/// Where `answered`, a device's answer to the work, differs from
/// `expected`, the reference's: the first difference of each part of the
/// work, in the order it ran. None where they agree.
#[must_use]
pub fn compare(answered: &Answer, expected: &Answer) -> Vec<Difference> {
    let mut found = Vec::new();
    compare_transfers(&answered.transfers, &expected.transfers, &mut found);
    // A device stating less than a step uses is not held to it.
    if let (Some(left), Some(held)) = (&answered.passes, &expected.passes) {
        compare_passes(left, held, &mut found);
    }
    if let (Some(left), Some(held)) = (&answered.images, &expected.images) {
        let mut images = Vec::new();
        compare_images(left, held, &mut images);
        found.extend(images.into_iter().map(Difference::Image));
    }
    if let (Some(left), Some(held)) = (&answered.render, &expected.render) {
        compare_render(left, held, &mut found);
    }
    // A device whose counts no count is past cannot be held to this.
    if answered.past_counts.is_some() && answered.past_counts != expected.past_counts {
        found.push(Difference::PastCounts {
            device: answered.past_counts,
            reference: expected.past_counts,
        });
    }
    corpus::compare(&answered.corpus, &expected.corpus, &mut found);
    found
}

/// Where the render work a device left, `answered`, differs from the
/// reference's, `expected`: `found` takes the first of its passes, of its
/// resolved samples, of each picture both left and of the draw naming its
/// first instance, and each part of its pictures either refused.
fn compare_render(answered: &Rendered, expected: &Rendered, found: &mut Vec<Difference>) {
    if let Some((at, device, reference)) = first_difference(&answered.passes, &expected.passes) {
        found.push(Difference::Render {
            at,
            device,
            reference,
        });
    }
    if let (Some(left), Some(held)) = (&answered.resolved, &expected.resolved) {
        if let Some((at, device, reference)) = first_difference(left, held) {
            found.push(Difference::Resolved {
                at,
                device,
                reference,
            });
        }
    }
    found.extend(answered.pictures.iter().filter_map(|left| {
        let held = expected.pictures.iter().find(|held| held.of == left.of)?;
        let (texels, device, reference) = left.differing(held)?;
        Some(Difference::Picture {
            of: left.of,
            texels,
            device: device.to_vec(),
            reference: reference.to_vec(),
        })
    }));
    found.extend(answered.refused.iter().cloned().map(Difference::Refused));
    found.extend(expected.refused.iter().cloned().map(Difference::Unheld));
    let wanted = if answered.states_first_instance {
        &expected.first_instance
    } else {
        &LOST
    };
    match (&answered.first_instance, wanted) {
        (Ok(drew), Ok(held)) => {
            if let Some((at, device, reference)) = first_difference(drew, held) {
                found.push(Difference::FirstInstance {
                    at,
                    device,
                    reference,
                });
            }
        }
        (answered, wanted) => {
            let ran =
                |outcome: &Result<Vec<u8>, Error>| outcome.as_ref().map(|_| ()).map_err(|why| *why);
            if ran(answered) != ran(wanted) {
                found.push(Difference::FirstInstanceAnswer {
                    device: ran(answered),
                    expected: ran(wanted),
                });
            }
        }
    }
}

/// Where the image work a device left, `answered`, differs from the
/// reference's, `expected`: `found` takes the first of its bytes, of each
/// shape, and of each format fetched, compared and filtered. A format is held
/// where both sampled or filtered it, a filtered sample within what the device
/// states of its precision.
fn compare_images(answered: &Images, expected: &Images, found: &mut Vec<ImageDifference>) {
    if let Some((at, device, reference)) = first_difference(&answered.bytes, &expected.bytes) {
        found.push(ImageDifference::Byte {
            at,
            device,
            reference,
        });
    }
    for (shape, (left, held)) in answered.shapes.iter().zip(&expected.shapes).enumerate() {
        if let Some((at, device, reference)) = first_difference(left, held) {
            let (level, layer, at) = images::shapes::place(shape, at as u64).unwrap_or_default();
            found.push(ImageDifference::Shape {
                shape,
                level,
                layer,
                at,
                device,
                reference,
            });
        }
    }
    let channels = images::CHANNELS as usize;
    for (format, left) in &answered.fetched {
        let Some((_, held)) = expected.fetched.iter().find(|(each, _)| each == format) else {
            continue;
        };
        let held_channels = if images::depth_alone(*format) {
            1
        } else {
            channels
        };
        let words = left.iter().zip(held).enumerate();
        if let Some((at, (&device, &reference))) = words
            .filter(|(at, _)| at % channels < held_channels)
            .find(|&(at, (&device, &reference))| {
                !images::read_alike(*format, at % channels, (device, reference))
            })
        {
            found.push(ImageDifference::Fetched {
                format: *format,
                texel: at / channels,
                channel: at % channels,
                device,
                reference,
            });
        }
    }
    let comparisons = images::COMPARISONS as usize;
    for (format, left) in &answered.compared {
        let Some((_, held)) = expected.compared.iter().find(|(each, _)| each == format) else {
            continue;
        };
        if let Some((at, (&device, &reference))) = left
            .iter()
            .zip(held)
            .enumerate()
            .find(|&(_, (device, reference))| device != reference)
        {
            found.push(ImageDifference::Compared {
                format: *format,
                texel: at / comparisons,
                above: at % comparisons == 1,
                device,
                reference,
            });
        }
    }
    for (format, left) in &answered.filtered {
        let (Some(held), Some(filtered)) = (
            expected
                .filtered
                .iter()
                .find(|(each, _)| each == format)
                .map(|(_, held)| held),
            images::filtered(*format),
        ) else {
            continue;
        };
        let allowances: [f64; images::CHANNELS as usize] = core::array::from_fn(|channel| {
            filtered.allowed(u32::try_from(channel).unwrap_or(0), answered.precision)
        });
        for (at, (&device, &reference)) in left.iter().zip(held).enumerate() {
            let allowed = allowances[at % channels];
            let apart =
                (f64::from(f32::from_bits(device)) - f64::from(f32::from_bits(reference))).abs();
            if apart.is_nan() || apart > allowed {
                found.push(ImageDifference::Filtered {
                    format: *format,
                    sample: at / channels,
                    channel: at % channels,
                    device,
                    reference,
                    allowed: allowed.to_bits(),
                });
                break;
            }
        }
    }
}

/// The first place `left` and `held` differ, and what each holds there.
fn first_difference(left: &[u8], held: &[u8]) -> Option<(usize, u8, u8)> {
    left.iter()
        .zip(held)
        .enumerate()
        .find(|(_, (device, reference))| device != reference)
        .map(|(at, (&device, &reference))| (at, device, reference))
}

#[cfg(test)]
#[path = "lib_tests.rs"]
mod tests;
