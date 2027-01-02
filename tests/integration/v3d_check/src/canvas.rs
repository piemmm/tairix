//! A picture a program's own engine draws onto, and what was drawn read back.

use std::sync::Arc;

use tairix_gpu::kit::{flat, Kit, Picture};
use tairix_gpu::{Context, ContextDesc, Device, Format, ImageDesc, ImageUsage};
use tairix_parallel::Threaded;

/// A program's window: tiles of the tile buffer in part and whole.
pub(crate) const SIZE: (u32, u32) = (144, 88);

/// What a program's processor work is shared among.
pub(crate) const RUNNER: Threaded = Threaded::new(4);

/// How a canvas is encoded, and the bytes of a pixel.
pub(crate) const FORMAT: Format = Format::Rgba8Unorm;
pub(crate) const PIXEL: u32 = 4;

/// A canvas on a device.
pub(crate) struct Canvas {
    pub(crate) context: Arc<Context>,
    pub(crate) picture: Picture,
    desc: ImageDesc,
    kit: Kit,
}

impl Canvas {
    /// One `size` pixels across and down, in a context of its own.
    pub(crate) fn new(device: &Device, size: (u32, u32)) -> Self {
        let context = device.create_context(&ContextDesc::default());
        let context = Arc::new(context.expect("a context"));
        let kit = Kit::new(device, &context).expect("a kit");
        let desc = ImageDesc {
            usage: ImageUsage::COLOR_ATTACHMENT.with(ImageUsage::TRANSFER_SRC),
            ..flat(size, FORMAT)
        };
        Self {
            picture: kit.picture(&desc).expect("a canvas"),
            context,
            desc,
            kit,
        }
    }

    /// Every pixel's bytes, once all that was queued before is drawn.
    pub(crate) fn read(&self) -> Vec<u8> {
        let (image, desc) = (self.picture.image(), &self.desc);
        self.kit.read(image, desc, PIXEL).expect("read back")
    }
}

/// How many codes each pixel of two pictures differs by, at its channel farthest apart.
pub(crate) fn apart(one: &[u8], other: &[u8]) -> Vec<u8> {
    let pixels = one.chunks(PIXEL as usize).zip(other.chunks(PIXEL as usize));
    pixels
        .map(|(one, other)| {
            let channels = one.iter().zip(other);
            channels.map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0)
        })
        .collect()
}

/// How many colours a picture has.
pub(crate) fn colours(picture: &[u8]) -> usize {
    let mut colours: Vec<&[u8]> = picture.chunks(PIXEL as usize).collect();
    colours.sort_unstable();
    colours.dedup();
    colours.len()
}
