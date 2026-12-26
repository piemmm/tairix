//! A picture the render work left, what it is of, and where it differs from
//! another device's.

use alloc::vec::Vec;
use core::fmt;
use core::ops::RangeInclusive;

use tairix_gpu::Format;

/// What a picture is of.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Subject {
    /// One of one sample a pixel, by what it is called.
    Named(&'static str),
    /// A target of a format, holding so many samples a pixel, drawn into.
    Drawn(Format, u32),
    /// The same, blended into.
    Blended(Format, u32),
    /// A target of a format, averaged from one of four samples a pixel.
    Averaged(Format),
    /// A target holding so many samples a pixel, its draws tested by depths of
    /// a format.
    Tested(Format, u32),
    /// A target whose draws' depths, of a format, were offset.
    Offset(Format),
    /// What a stage does beside writing its colour, by what its picture is
    /// called, of so many samples a pixel.
    Stage(&'static str, u32),
    /// The target of a format such a stage blends its colour into, beside.
    Beside(Format, &'static str, u32),
    /// What vertices read of attributes of a format.
    Fed(Format),
    /// What 16-bit values leave in a target of a format.
    Narrow(Format),
    /// A layer's level of an image of a format, a target of its own.
    Level(Format, u32, u32),
}

impl fmt::Display for Subject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let samples = match self {
            Self::Named(name) => return f.write_str(name),
            Self::Averaged(format) => return write!(f, "the averaged {format:?} target"),
            Self::Offset(format) => return write!(f, "the target offset in {format:?}"),
            Self::Fed(format) => return write!(f, "the picture of vertices fed {format:?}"),
            Self::Narrow(format) => return write!(f, "the {format:?} target of 16-bit values"),
            Self::Level(format, layer, level) => {
                return write!(f, "level {level} of layer {layer} of the {format:?} target")
            }
            Self::Drawn(format, samples) => {
                write!(f, "the {format:?} target drawn into")?;
                samples
            }
            Self::Blended(format, samples) => {
                write!(f, "the {format:?} target blended into")?;
                samples
            }
            Self::Tested(format, samples) => {
                write!(f, "the target tested by {format:?}")?;
                samples
            }
            Self::Stage(name, samples) => {
                f.write_str(name)?;
                samples
            }
            Self::Beside(format, name, samples) => {
                write!(f, "the {format:?} target blended into beside {name}")?;
                samples
            }
        };
        if *samples > 1 {
            write!(f, ", of {samples} samples a pixel,")?;
        }
        Ok(())
    }
}

/// A square picture the render work left.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Picture {
    /// What it is of.
    pub of: Subject,
    /// The pixels along each side.
    pub side: u16,
    /// The samples it holds of a pixel.
    pub samples: u32,
    /// The bytes of a sample.
    pub sample_bytes: u32,
    /// Its samples, a pixel's together, row by row.
    pub bytes: Vec<u8>,
}

/// The pixels at which two pictures differ.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Differing {
    /// How many.
    pub count: usize,
    /// The column and row of the first, row by row.
    pub first: (usize, usize),
    /// Which of its samples is the first to, where it holds more than one.
    pub sample: Option<usize>,
    /// The columns they lie in.
    pub columns: RangeInclusive<usize>,
    /// The rows they lie in.
    pub rows: RangeInclusive<usize>,
}

impl fmt::Display for Differing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            count,
            first: (x, y),
            sample,
            columns,
            rows,
        } = self;
        write!(
            f,
            "at {count} of its texels, in columns {} to {} of rows {} to {}: ",
            columns.start(),
            columns.end(),
            rows.start(),
            rows.end()
        )?;
        if let Some(sample) = sample {
            write!(f, "sample {sample} of ")?;
        }
        write!(f, "the first, ({x}, {y})")
    }
}

impl Picture {
    /// Its pixels' bytes, row by row.
    fn pixels(&self) -> impl Iterator<Item = &[u8]> {
        self.bytes
            .chunks_exact(self.samples as usize * self.sample_bytes as usize)
    }

    /// Where it differs from `held`, a picture of the same samples, and what
    /// each holds of the first that does; `None` where none does.
    pub(crate) fn differing<'p>(
        &'p self,
        held: &'p Self,
    ) -> Option<(Differing, &'p [u8], &'p [u8])> {
        let side = usize::from(self.side);
        let mut apart = (0..)
            .zip(self.pixels().zip(held.pixels()))
            .filter(|(_, (left, held))| left != held)
            .map(|(at, pixels)| ((at % side, at / side), pixels));
        let (first, (left, held)) = apart.next()?;
        let samples = |pixel: &'p [u8]| pixel.chunks_exact(self.sample_bytes as usize);
        let (sample, (left, held)) = samples(left)
            .zip(samples(held))
            .enumerate()
            .find(|(_, (left, held))| left != held)?;
        let (x, y) = first;
        let mut pixels = Differing {
            count: 1,
            first,
            sample: (self.samples > 1).then_some(sample),
            columns: x..=x,
            rows: y..=y,
        };
        for ((x, y), _) in apart {
            pixels.count += 1;
            pixels.columns = *pixels.columns.start().min(&x)..=*pixels.columns.end().max(&x);
            pixels.rows = *pixels.rows.start()..=y;
        }
        Some((pixels, left, held))
    }
}
