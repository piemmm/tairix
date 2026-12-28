//! A picture a GPU writes straight into memory of this program's own, as a
//! swapchain's frames are written, and what the CPU then reads there. A stripe
//! of each is read just before the GPU writes it and first after, so a line the
//! caches kept from before shows.

use alloc::vec;
use alloc::vec::Vec;

use tairix_gpu::{
    Aspects, Attachable, BufferDesc, BufferImageCopy, BufferUsage, ContextDesc, Device, Error,
    Extent3d, Format, ImageDesc, ImageDimension, ImageSubresource, ImageUsage, Origin3d,
    QueueCapabilities,
};

use crate::images::placed;
use crate::{at, buffer, family, near, submit, Refusal};

/// The step, as a refusal or an agreement names it.
pub(crate) const STEP: &str = "the copies into this program's own memory";

/// The picture: no whole tiles, and no whole cache lines a row or a frame, so
/// one frame ends in the line the next begins in.
const WIDTH: u32 = 1001;
const HEIGHT: u32 = 500;
const STRIDE: usize = WIDTH as usize * 4;
const FRAME: usize = STRIDE * HEIGHT as usize;
/// The frames the memory holds, written in turn.
const FRAMES: usize = 2;
/// How many pictures are written, each over what the last left.
const ROUNDS: u8 = 4;
/// How much of each picture is read just before it is written and first after:
/// little enough that a small machine's caches still hold it then.
const STRIPE: usize = 64 << 10;

/// What a GPU's writes into this program's own memory were found to be.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum InPlace {
    /// It states it writes none, so is held to none.
    Unstated,
    /// It could not be given the memory this program was.
    Unmapped,
    /// Every byte as it was to be written, and no other changed.
    Right,
    /// A byte that is not.
    Wrong {
        /// Its place in the memory.
        at: usize,
        /// What it reads.
        reads: u8,
        /// What it was to hold.
        held: u8,
    },
}

/// The rows of the picture `round` copies, and the frame it copies them into:
/// all of it, then some from within a tile.
const fn part(round: u8) -> ((u32, u32), usize) {
    let rows = if round.is_multiple_of(2) {
        (0, HEIGHT)
    } else {
        (37, 411)
    };
    (rows, (round / 2) as usize % FRAMES)
}

/// The picture of `round`, a word a texel no other round's holds there.
fn picture(round: u8) -> Vec<u8> {
    let texels = 0..WIDTH * HEIGHT;
    let word = |at: u32| at.wrapping_mul(0x9e37_79b9) ^ (u32::from(round) << 29 | 0x0055_aa00);
    texels.flat_map(|at| word(at).to_le_bytes()).collect()
}

fn copied((top, bottom): (u32, u32), offset: usize) -> BufferImageCopy {
    BufferImageCopy {
        buffer_offset: offset as u64,
        bytes_per_row: WIDTH * 4,
        rows_per_image: bottom - top,
        image: ImageSubresource {
            aspect: Aspects::COLOR,
            level: 0,
            base_layer: 0,
            layers: 1,
        },
        origin: Origin3d { x: 0, y: top, z: 0 },
        extent: Extent3d {
            width: WIDTH,
            height: bottom - top,
            depth: 1,
        },
    }
}

/// Have `device` write pictures straight into memory `region` makes, of the
/// length it is asked for, and read what arrived.
///
/// # Errors
///
/// What the device refused, or [`Error::OutOfMemory`] where there is no such
/// memory to be had.
pub fn in_place<B: Attachable>(
    device: &Device,
    region: impl FnOnce(usize) -> Option<B>,
) -> Result<InPlace, Refusal> {
    if device.info().client_memory().is_none() {
        return Ok(InPlace::Unstated);
    }
    written(device, region).map_err(at(STEP))
}

/// The first byte of `reads`, the memory's from `from` on, that is not `held`'s.
fn wrong(reads: &[u8], held: &[u8], from: usize) -> Option<InPlace> {
    let mut bytes = reads.iter().zip(held).enumerate();
    let (at, (&reads, &held)) = bytes.find(|(_, (reads, held))| reads != held)?;
    let at = from + at;
    Some(InPlace::Wrong { at, reads, held })
}

fn written<B: Attachable>(
    device: &Device,
    region: impl FnOnce(usize) -> Option<B>,
) -> Result<InPlace, Error> {
    let context = device.create_context(&ContextDesc::default())?;
    let transfers = family(device, QueueCapabilities::TRANSFER)?;
    let region = region(FRAMES * FRAME).ok_or(Error::OutOfMemory)?;
    let mut memory = match context.map_client(region) {
        Ok(memory) => memory,
        Err((Error::Unsupported, _)) => return Ok(InPlace::Unmapped),
        Err((why, _)) => return Err(why),
    };
    let into = context.create_buffer(
        memory.allocation(),
        &BufferDesc {
            offset: 0,
            size: memory.allocation().size(),
            usage: BufferUsage::TRANSFER_DST,
        },
    )?;
    let desc = ImageDesc {
        dimension: ImageDimension::D2,
        format: Format::Bgra8Unorm,
        extent: Extent3d {
            width: WIDTH,
            height: HEIGHT,
            depth: 1,
        },
        mip_levels: 1,
        array_layers: 1,
        samples: 1,
        usage: ImageUsage::TRANSFER_SRC.with(ImageUsage::TRANSFER_DST),
    };
    let (_kept, image) = placed(&context, &desc)?;
    let copies = BufferUsage::TRANSFER_SRC;
    let (staging, from) = buffer(&context, (near(device)?, FRAME as u64), copies)?;

    let mut held = vec![0; FRAMES * FRAME];
    let mut reads = vec![0; FRAMES * FRAME];
    let mut stripe = vec![0; STRIPE];
    for round in 0..ROUNDS {
        let picture = picture(round);
        staging.write(0, &picture)?;
        let (rows, frame) = part(round);
        let start = frame * FRAME + rows.0 as usize * STRIDE;
        let mut commands = context.command_buffer();
        commands.copy_buffer_to_image(&from, &image, &[copied((0, HEIGHT), 0)])?;
        commands.copy_image_to_buffer(&image, &into, &[copied(rows, start)])?;
        // Nothing else that fills the caches comes between the two.
        memory.read(start, &mut stripe)?;
        submit(&context, transfers, &commands)?;
        memory.read(start, &mut stripe)?;

        let span = rows.0 as usize * STRIDE..rows.1 as usize * STRIDE;
        held[start..start + span.len()].copy_from_slice(&picture[span]);
        if let Some(wrong) = wrong(&stripe, &held[start..], start) {
            return Ok(wrong);
        }
        memory.read(0, &mut reads)?;
        if let Some(wrong) = wrong(&reads, &held, 0) {
            return Ok(wrong);
        }
    }
    Ok(InPlace::Right)
}

#[cfg(test)]
#[path = "in_place_tests.rs"]
mod tests;
