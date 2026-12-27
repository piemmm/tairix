//! The model's tile buffer: a tile's pixels as the frame's configuration
//! holds them, filled by a clear, a load or a draw, tested and blended into
//! with `lib/raster`, and moved to and from memory where [`Level`] places
//! each texel. What the format of a move makes of a texel is the software
//! device's codec, so a picture is that device's wherever both hold it
//! exactly.
//!
//! It is strict where the hardware is undefined: a buffer stored, tested or
//! blended with while it holds what a tile before left there is a breach, as
//! is a sample the early depth buffer hides that the tests would pass. Where
//! the hardware may run a program before its fragments are tested, it does.

use alloc::vec;
use alloc::vec::Vec;
use core::ops::Range;

use tairix_gpu::testing::texel::Texels;
use tairix_gpu::{Aspects, Blend, ColourMask, CompareOp, Format};
use tairix_raster::{BlendInputs, BlendRange, DepthFormat, Outcome, StencilFace};
use tairix_util::mathf::{clamp, from_half, single, with_one_nan};

use super::frame::Frame;
use super::{Breach, Reached, State};
use crate::cl::{
    Clamp, Decimate, DepthDirection, DepthType, ImageFormat, InternalType, MemoryFormat,
    TargetFormat, TileBuffer, Transfer,
};
use crate::layout::{Level, TexelBytes, UTILE_BYTES};
use crate::model::WrittenColour;
use crate::program::SAMPLES;
use crate::target::{ColourForm, DepthForm};
use crate::texture::{texel_bytes, DEPTH24_SHIFT};

/// What a buffer of the tile holds as a tile is rendered.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Filled {
    /// What a tile before it left there.
    Stale,
    /// What the frame clears it to, whole.
    Cleared,
    /// The tile's own.
    Own,
}

/// A buffer of the tile, a value for each sample.
struct Buffer<T> {
    held: Vec<T>,
    /// What a clear leaves in it, where its frame says.
    clear: Option<T>,
    filled: Filled,
}

impl<T: Copy + Default> Buffer<T> {
    fn new(samples: usize, clear: Option<T>) -> Self {
        Self {
            held: vec![T::default(); samples],
            clear,
            filled: Filled::Stale,
        }
    }

    fn clear(&mut self) {
        self.filled = match self.clear {
            Some(value) => {
                self.held.fill(value);
                Filled::Cleared
            }
            None => Filled::Stale,
        };
    }

    /// The next tile begins: what this one put there is no longer its own.
    fn next(&mut self) {
        if self.filled == Filled::Own {
            self.filled = Filled::Stale;
        }
    }

    fn set(&mut self, at: usize, value: T) {
        self.held[at] = value;
        if self.filled == Filled::Cleared {
            self.filled = Filled::Own;
        }
    }
}

/// A colour target: its pixels in the tile, each a texel of a format of its
/// own bits.
struct Target {
    form: TargetFormat,
    texel: Format,
    pixels: Buffer<[u32; 4]>,
}

/// The tile buffer.
pub(super) struct Tile {
    size: (u32, u32),
    frame: (u32, u32),
    /// How wide what the frame's supertiles span is.
    across: u32,
    /// The tile's first pixel.
    origin: (u32, u32),
    samples: u32,
    targets: Vec<Target>,
    depth_type: DepthType,
    depth: Buffer<u32>,
    stencil: Buffer<u8>,
    /// The way the frame's early depth goes, and the bound it holds of each
    /// sample: as tight as any the hardware keeps of a quad.
    early: Option<(DepthDirection, Vec<u32>)>,
    /// Whether a program drawn into it, or into a tile of the frame before it,
    /// wrote its depths itself, which may still be on their way.
    unsettled: bool,
    texels: Texels,
}

/// How a draw tests its fragments against the depth and stencil held.
#[derive(Copy, Clone, Debug)]
pub(super) struct DepthStencil {
    /// How a fragment's depth compares with the depth held.
    pub(super) compare: CompareOp,
    /// Whether one passing writes its depth.
    pub(super) write: bool,
    /// Its stencil test, front then back.
    pub(super) faces: Option<[StencilFace; 2]>,
    /// Whether the early depth buffer drops what it hides of it, and takes
    /// its depths.
    pub(super) early: Option<EarlyDepth>,
}

/// A draw's use of the early depth buffer.
#[derive(Copy, Clone, Debug)]
pub(super) struct EarlyDepth {
    /// Whether the buffer takes its depths.
    pub(super) write: bool,
}

/// How a draw writes a colour target.
#[derive(Copy, Clone, Debug)]
pub(super) struct Writes {
    pub(super) blend: Option<Blend>,
    pub(super) mask: ColourMask,
}

/// The format `lib/raster` stores a depth of `depth` in.
const fn stored(depth: DepthType) -> DepthFormat {
    match depth {
        DepthType::F32 => DepthFormat::Float32,
        DepthType::D24 => DepthFormat::Unorm24,
        DepthType::D16 => DepthFormat::Unorm16,
    }
}

/// `pixel`'s bits, the lowest first, as four words.
fn words(pixel: u128) -> [u32; 4] {
    let bytes = pixel.to_le_bytes();
    let (words, _) = bytes.as_chunks::<4>();
    core::array::from_fn(|at| u32::from_le_bytes(words[at]))
}

/// The colour format a move states by `image`, its channels blue first where
/// `blue_first`.
fn colour_format(image: ImageFormat, blue_first: bool) -> Option<(Format, ColourForm)> {
    Format::ALL.into_iter().find_map(|format| {
        let form = ColourForm::of(format)?;
        (form.image == image && form.blue_first == blue_first).then_some((format, form))
    })
}

impl Tile {
    /// `frame`'s, holding what whatever ran before left in it.
    ///
    /// # Errors
    ///
    /// [`Breach::List`] for a target whose channels no pixel holds.
    pub(super) fn new(frame: &Frame) -> Result<Self, Breach> {
        let tiling = &frame.tiling;
        let samples = if frame.contents.multisample { 4 } else { 1 };
        let held = (tiling.tile_width * tiling.tile_height * samples) as usize;
        let mut targets = Vec::new();
        for (form, clear) in frame
            .targets
            .into_iter()
            .zip(frame.clears)
            .take(frame.contents.targets.into())
        {
            targets.push(Target {
                form,
                texel: form.texel().ok_or(Breach::List)?,
                pixels: Buffer::new(held, clear.map(words)),
            });
        }
        let (depth, stencil) = frame.depth_clear;
        Ok(Self {
            size: (tiling.tile_width, tiling.tile_height),
            frame: (tiling.width, tiling.height),
            across: frame.across(),
            origin: (0, 0),
            samples,
            targets,
            depth_type: frame.depth,
            depth: Buffer::new(held, Some(stored(frame.depth).store(f64::from(depth)))),
            stencil: Buffer::new(held, Some(stencil)),
            early: frame.early.map(|direction| (direction, vec![0; held])),
            unsettled: false,
            texels: Texels::new(),
        })
    }

    /// The columns and rows of the frame the tile holds.
    pub(super) fn pixels(&self) -> (Range<u32>, Range<u32>) {
        let span = |from: u32, size: u32, all: u32| from..(from + size).min(all);
        (
            span(self.origin.0, self.size.0, self.frame.0),
            span(self.origin.1, self.size.1, self.frame.1),
        )
    }

    /// The samples of each of its pixels.
    pub(super) const fn samples(&self) -> u32 {
        self.samples
    }

    /// Every buffer cleared to what its frame states.
    pub(super) fn clear(&mut self) {
        for target in &mut self.targets {
            target.pixels.clear();
        }
        self.depth.clear();
        self.stencil.clear();
    }

    /// The tile whose first pixel is `origin` begins.
    pub(super) fn begin(&mut self, origin: (u32, u32)) {
        self.origin = origin;
        for target in &mut self.targets {
            target.pixels.next();
        }
        self.depth.next();
        self.stencil.next();
    }

    /// A program drawn into it writes its depths itself.
    pub(super) const fn unsettle(&mut self) {
        self.unsettled = true;
    }

    /// Whether what is drawn into it now may be tested only once its program
    /// has run: a Pi 4 leaves a draw's first quads so while depths a program
    /// before it wrote are on their way, for all that is known those of an
    /// earlier tile among them.
    pub(super) const fn defers_tests(&self) -> bool {
        self.unsettled
    }

    /// Its loads are done: the early depth buffer takes the depths it starts
    /// at.
    pub(super) fn loaded(&mut self) {
        if let Some((_, early)) = &mut self.early {
            early.copy_from_slice(&self.depth.held);
        }
    }

    /// The place of sample `sample` of pixel `(x, y)`, one the tile holds.
    fn at(&self, (x, y): (u32, u32), sample: u32) -> usize {
        let row = (y - self.origin.1) * self.size.0;
        ((row + x - self.origin.0) * self.samples + sample) as usize
    }

    /// Fill a buffer from memory as `load` says.
    pub(super) fn load(&mut self, state: &mut State, load: &Transfer) {
        let every = matches!(
            (self.samples, load.decimate),
            (1, Decimate::SampleZero) | (4, Decimate::All)
        );
        let Some(moved) = self.moved(load).filter(|_| every) else {
            state.breach(Breach::Tile);
            return;
        };
        let Some(placed) = self.placed(state, (load, false), moved.texel) else {
            return;
        };
        let bytes = placed.reached.bytes.lock();
        let len = moved.texel.get() as usize;
        let raw = |offset: usize| {
            let mut texel = [0; 16];
            texel[..len].copy_from_slice(&bytes[offset..offset + len]);
            words(u128::from_le_bytes(texel))
        };
        match moved.what {
            What::Colour { target, format } => {
                let held = &mut self.targets[target];
                let missing = format.channels() as usize;
                for &(at, offset) in &placed.texels {
                    held.pixels.held[at] = if held.texel == format {
                        raw(offset)
                    } else {
                        let mut value = self.texels.read(format, raw(offset));
                        // What the tile holds of a channel its texels lack is
                        // not said: nothing may lean on its reading as one.
                        value[missing..].fill(0);
                        self.texels.write(held.texel, value)
                    };
                }
                held.pixels.filled = Filled::Own;
            }
            What::Depth => {
                for &(at, offset) in &placed.texels {
                    self.depth.held[at] = raw(offset)[0];
                }
                self.depth.filled = Filled::Own;
            }
            What::DepthStencil => {
                for &(at, offset) in &placed.texels {
                    let [word, ..] = raw(offset);
                    self.depth.held[at] = word >> DEPTH24_SHIFT;
                    self.stencil.held[at] = word.to_le_bytes()[0];
                }
                self.depth.filled = Filled::Own;
                self.stencil.filled = Filled::Own;
            }
        }
    }

    /// Store a buffer into memory as `store` says.
    pub(super) fn store(&self, state: &mut State, store: &Transfer) {
        let averaged = match (self.samples, store.decimate) {
            (1, Decimate::SampleZero) | (4, Decimate::All) => Some(false),
            (4, Decimate::Four) => Some(true),
            _ => None,
        };
        let moved = self.moved(store).filter(|moved| {
            let whole = match moved.what {
                What::Colour { target, format } => {
                    self.targets[target].pixels.filled != Filled::Stale
                        && (averaged == Some(false)
                            || ColourForm::of(format).is_some_and(|form| form.blends()))
                }
                What::Depth => self.depth.filled != Filled::Stale,
                What::DepthStencil => {
                    self.depth.filled != Filled::Stale && self.stencil.filled != Filled::Stale
                }
            };
            whole && (averaged != Some(true) || matches!(moved.what, What::Colour { .. }))
        });
        let (Some(moved), Some(averaged)) = (moved, averaged) else {
            state.breach(Breach::Tile);
            return;
        };
        let Some(placed) = self.placed(state, (store, true), moved.texel) else {
            return;
        };
        if placed.reached.read_only() {
            state.breach(Breach::ReadOnly);
            return;
        }
        let mut bytes = placed.reached.bytes.lock();
        for &(at, offset) in &placed.texels {
            let raw = match moved.what {
                What::Colour { target, format } => {
                    let held = &self.targets[target];
                    if averaged {
                        self.texels.write(format, self.average(held, at))
                    } else if held.texel == format {
                        held.pixels.held[at]
                    } else {
                        let value = self.texels.read(held.texel, held.pixels.held[at]);
                        self.texels.write(format, value)
                    }
                }
                What::Depth => [self.depth.held[at], 0, 0, 0],
                What::DepthStencil => {
                    let depth = self.depth.held[at] << DEPTH24_SHIFT;
                    [depth | u32::from(self.stencil.held[at]), 0, 0, 0]
                }
            };
            for (byte, value) in bytes[offset..]
                .iter_mut()
                .zip(raw.iter().flat_map(|word| word.to_le_bytes()))
                .take(moved.texel.get() as usize)
            {
                *byte = value;
            }
        }
    }

    /// The four samples of the pixel whose first is at `at` averaged, as a
    /// shader reads them.
    fn average(&self, held: &Target, at: usize) -> [u32; 4] {
        let mut sum = [0.0f64; 4];
        for &sample in &held.pixels.held[at..at + 4] {
            let value = self.texels.read(held.texel, sample);
            for (total, bits) in sum.iter_mut().zip(value) {
                *total += f64::from(f32::from_bits(bits));
            }
        }
        sum.map(|total| with_one_nan(single(total / 4.0)).to_bits())
    }

    /// What `transfer` moves, where the frame holds the buffer it names as its
    /// format's texels are held.
    fn moved(&self, transfer: &Transfer) -> Option<Moved> {
        match transfer.buffer {
            TileBuffer::Colour(target) => {
                let target = usize::from(target);
                let (format, form) = colour_format(transfer.format, transfer.blue_first)?;
                let held = self.targets.get(target)?.form;
                ((held.kind, held.bpp) == (form.target.kind, form.target.bpp)).then_some(Moved {
                    texel: texel_bytes(format)?,
                    what: What::Colour { target, format },
                })
            }
            TileBuffer::Depth | TileBuffer::DepthStencil => {
                let format = Format::ALL.into_iter().find(|&format| {
                    DepthForm::of(format).is_some_and(|form| {
                        form.image == transfer.format && form.depth == self.depth_type
                    })
                })?;
                let both = format.aspects() == Aspects::DEPTH.with(Aspects::STENCIL);
                (both == (transfer.buffer == TileBuffer::DepthStencil)).then_some(Moved {
                    texel: texel_bytes(format)?,
                    what: if both {
                        What::DepthStencil
                    } else {
                        What::Depth
                    },
                })
            }
            // Broadcom's GFXH-1461: one aspect of a pair is never moved alone.
            TileBuffer::Stencil => None,
        }
    }

    /// Where each texel `transfer` moves lies, by its place in the tile, to be
    /// `written` or read: all in one carve, or recorded.
    fn placed(
        &self,
        state: &mut State,
        (transfer, written): (&Transfer, bool),
        texel: TexelBytes,
    ) -> Option<Placed> {
        let sided = transfer.decimate == Decimate::All;
        let Some(level) = level(transfer, texel, (self.frame, self.across), sided) else {
            state.breach(Breach::List);
            return None;
        };
        let (columns, rows) = self.pixels();
        let each = if sided { self.samples } else { 1 };
        let mut texels = Vec::with_capacity(columns.len() * rows.len() * each as usize);
        let (mut first, mut end) = (u64::MAX, 0);
        for y in rows {
            for x in columns.clone() {
                for sample in 0..each {
                    let place = if sided {
                        [2 * x + (sample & 1), 2 * y + (sample >> 1), 0]
                    } else {
                        [x, y, 0]
                    };
                    let offset = level.texel_offset(texel, place)?;
                    first = first.min(offset);
                    end = end.max(offset + u64::from(texel.get()));
                    texels.push((self.at((x, y), sample), offset));
                }
            }
        }
        let address = u32::try_from(first)
            .ok()
            .and_then(|offset| transfer.address.checked_add(offset));
        let Some(reached) =
            address.and_then(|address| state.reach(address, end.saturating_sub(first)))
        else {
            state.breach(Breach::Unreached);
            return None;
        };
        let placed: Vec<(usize, usize)> = texels
            .into_iter()
            .map(|(at, offset)| {
                let within = usize::try_from(offset - first).unwrap_or(usize::MAX);
                (at, reached.at + within)
            })
            .collect();
        let len = texel.get() as usize;
        if placed
            .iter()
            .any(|&(_, offset)| state.dirtied(&reached, offset, len))
        {
            state.breach(Breach::Uncleaned);
        }
        for &(_, offset) in &placed {
            state.note(&reached, (offset, len), written);
        }
        Some(Placed {
            reached,
            texels: placed,
        })
    }

    /// The samples of `cover` of pixel `pixel`, on a face turned away where
    /// `back`, that pass `tests` at the depth `depth` gives each, what each
    /// leaves written.
    pub(super) fn test(
        &mut self,
        state: &mut State,
        tests: &DepthStencil,
        (pixel, cover, back): ((u32, u32), u8, bool),
        depth: impl Fn(usize) -> f64,
    ) -> u8 {
        let depths = tests.write || tests.compare != CompareOp::Always;
        if (depths && self.depth.filled == Filled::Stale)
            || (tests.faces.is_some() && self.stencil.filled == Filled::Stale)
        {
            state.breach(Breach::Tile);
        }
        let face = tests.faces.map(|faces| faces[usize::from(back)]);
        let mut kept = 0;
        for sample in (0..self.samples).filter(|sample| cover >> sample & 1 != 0) {
            let at = self.at(pixel, sample);
            let mine = stored(self.depth_type).store(depth(sample as usize));
            let hidden = tests
                .early
                .is_some_and(|early| self.hides(at, mine, (tests.compare, early)));
            let stencil = self.stencil.held[at];
            let stencil_passes = face.is_none_or(|face| face.passes(stencil));
            let passes = stencil_passes && tests.compare.passes(mine, self.depth.held[at]);
            let next = face.map_or(stencil, |face| {
                let outcome = match (stencil_passes, passes) {
                    (false, _) => Outcome::StencilFailed,
                    (true, false) => Outcome::DepthFailed,
                    (true, true) => Outcome::Passed,
                };
                face.write(outcome, stencil)
            });
            if hidden && (passes || next != stencil) {
                state.breach(Breach::EarlyDepth);
            }
            if next != stencil {
                self.stencil.set(at, next);
            }
            if passes {
                kept |= 1 << sample;
                if tests.write {
                    self.depth.set(at, mine);
                }
            }
        }
        kept
    }

    /// Whether the early depth buffer hides a sample at `at` of depth `mine`
    /// from a draw comparing by `compare`, which it takes the depth of where
    /// the draw writes it and is not hidden.
    fn hides(&mut self, at: usize, mine: u32, (compare, draw): (CompareOp, EarlyDepth)) -> bool {
        let Some((direction, early)) = &mut self.early else {
            return false;
        };
        let bound = &mut early[at];
        let (past, strict) = match direction {
            DepthDirection::Less => (mine > *bound, CompareOp::Less),
            DepthDirection::Greater => (mine < *bound, CompareOp::Greater),
        };
        let hidden = past || (mine == *bound && compare == strict);
        if draw.write && !hidden {
            *bound = mine;
        }
        hidden
    }

    /// The four channels a program reads of pixel `pixel` of target `target`:
    /// of its sample `sample`, named exactly where the tile holds four. `None`
    /// for a pixel past the frame or the tile, a target not held as floats, and
    /// one holding what a tile before left there.
    pub(super) fn read(
        &self,
        target: usize,
        pixel: (u32, u32),
        sample: Option<u8>,
    ) -> Option<[u32; 4]> {
        let held = self.targets.get(target)?;
        let (columns, rows) = self.pixels();
        let reads = held.form.floats()
            && held.pixels.filled != Filled::Stale
            && sample.is_some() == (self.samples == u32::from(SAMPLES))
            && columns.contains(&pixel.0)
            && rows.contains(&pixel.1);
        if !reads {
            return None;
        }
        let at = self.at(pixel, sample.unwrap_or(0).into());
        Some(self.texels.read(held.texel, held.pixels.held[at]))
    }

    /// What lane `lane` of `written`, a fragment's of target `target`, holds
    /// written into the samples of `cover` of pixel `pixel` as `writes` says,
    /// `constant` what its blend's factors read.
    pub(super) fn write(
        &mut self,
        state: &mut State,
        (target, writes): (usize, &Writes),
        (pixel, cover): ((u32, u32), u8),
        (written, lane, constant): (&WrittenColour, usize, [f32; 4]),
    ) {
        let places: Vec<(usize, usize)> = (0..self.samples)
            .filter(|sample| cover >> sample & 1 != 0)
            .map(|sample| (sample as usize, self.at(pixel, sample)))
            .collect();
        let samples = self.samples;
        let Some(held) = self.targets.get_mut(target) else {
            state.breach(Breach::Tile);
            return;
        };
        let form = held.form;
        let floats = form.floats();
        let blend = writes.blend;
        // One masked whole leaves a pixel as it was, whoever's it is.
        let kept = writes.mask == ColourMask::NONE;
        let reads_held = !kept && (blend.is_some() || writes.mask != ColourMask::ALL);
        if floats != written.halves
            || (blend.is_some() && !floats)
            || (written.by_sample && samples != u32::from(SAMPLES))
            || (reads_held && held.pixels.filled == Filled::Stale)
        {
            state.breach(Breach::Tile);
            return;
        }
        if kept {
            return;
        }
        let bits = channel_bits(form.kind, writes.mask);
        let normalised = form.kind == InternalType::Unorm8 || form.clamp == Clamp::Norm;
        let past_one = constant.iter().any(|value| !(0.0..=1.0).contains(value));
        if normalised && past_one && blend.is_some_and(|blend| blend.reads_constant()) {
            state.breach(Breach::Tile);
            return;
        }
        for (sample, at) in places {
            // A target's clamp holds what a fragment writes, before any blend.
            let source = clamped(form, channels(written, lane, sample));
            let before = held.pixels.held[at];
            let after = match blend {
                Some(blend) => {
                    let singles = |value: [u32; 4]| value.map(f32::from_bits);
                    let range = if form.kind == InternalType::Unorm8 {
                        BlendRange::Unsigned
                    } else {
                        BlendRange::Unbounded
                    };
                    let inputs = BlendInputs {
                        source: singles(source),
                        source1: [0.0; 4],
                        destination: singles(self.texels.read(held.texel, before)),
                        constant,
                    };
                    let blended = blend.apply(range, inputs).map(f32::to_bits);
                    let after = self.texels.write(held.texel, blended);
                    // What it holds of a blend that leaves the clamp's range
                    // is not known.
                    let left = self.texels.read(held.texel, after);
                    if clamped(form, left) != left {
                        state.breach(Breach::Tile);
                        return;
                    }
                    after
                }
                None => self.texels.write(held.texel, source),
            };
            let mut pixel = before;
            for ((word, after), bits) in pixel.iter_mut().zip(after).zip(bits) {
                *word = *word & !bits | after & bits;
            }
            held.pixels.set(at, pixel);
        }
    }
}

/// The channels lane `lane` of `written` gives sample `sample` of its pixel,
/// each half's value as a single's, nought for one it gives none.
fn channels(written: &WrittenColour, lane: usize, sample: usize) -> [u32; 4] {
    let (sample, samples) = if written.by_sample {
        (sample, SAMPLES.into())
    } else {
        (0, 1)
    };
    let each = written.words.len() / samples;
    let words = written.words.iter().skip(sample * each).take(each);
    let words = words.map(|word| word[lane]);
    let mut channels = [0; 4];
    if written.halves {
        for (pair, word) in channels.as_chunks_mut::<2>().0.iter_mut().zip(words) {
            let [a, b, c, d] = word.to_le_bytes();
            *pair = [[a, b], [c, d]].map(|half| from_half(u16::from_le_bytes(half)).to_bits());
        }
    } else {
        for (channel, word) in channels.iter_mut().zip(words) {
            *channel = word;
        }
    }
    channels
}

/// What a move moves, and the bytes each of its texels takes.
#[derive(Copy, Clone)]
struct Moved {
    texel: TexelBytes,
    what: What,
}

/// A colour target's texels, of `format`, or the depth's, alone or with the
/// stencil's beside them.
#[derive(Copy, Clone)]
enum What {
    Colour { target: usize, format: Format },
    Depth,
    DepthStencil,
}

/// Where a move's texels lie: the carve holding them, and each one's place in
/// the tile and byte in the carve.
struct Placed {
    reached: Reached,
    texels: Vec<(usize, usize)>,
}

/// The rows of a UIF block of the colour texels `store` stores.
pub(super) fn block_height(store: &Transfer) -> Option<u32> {
    let (format, _) = colour_format(store.format, store.blue_first)?;
    Some(texel_bytes(format)?.block().1)
}

/// The level `transfer` states its image to be laid out as, of texels of
/// `texel` over a frame of `width` by `height` pixels, each four texels where
/// `sided`; `None` for a stride or height the texels of the `across` it moves of
/// each row would overlap in, or an address off its utiles.
fn level(
    transfer: &Transfer,
    texel: TexelBytes,
    ((width, height), across): ((u32, u32), u32),
    sided: bool,
) -> Option<Level> {
    let side = 1 + u32::from(sided);
    let across = across * side;
    let (width, height) = (width * side, height * side);
    let (_, block_height) = texel.block();
    let (stride, padded_height) = match transfer.memory {
        MemoryFormat::Raster => (transfer.pitch, height),
        MemoryFormat::Uif | MemoryFormat::UifXor => (0, transfer.pitch.checked_mul(block_height)?),
        MemoryFormat::LinearTile | MemoryFormat::UbLinearOne | MemoryFormat::UbLinearTwo => {
            (transfer.pitch == 0).then_some((0, height))?
        }
    };
    let apart = match transfer.memory {
        MemoryFormat::Raster => {
            u64::from(stride) >= u64::from(across) * u64::from(texel.get())
                && transfer.address.is_multiple_of(texel.get())
        }
        _ => padded_height >= height && transfer.address.is_multiple_of(UTILE_BYTES),
    };
    apart.then_some(Level {
        tiling: transfer.memory,
        offset: 0,
        width,
        height,
        depth: 1,
        stride: u64::from(stride),
        padded_height,
        column_pad: 0,
        slice_bytes: 0,
    })
}

/// The bits of a pixel of channels of `kind` that the channels `mask` names
/// take.
fn channel_bits(kind: InternalType, mask: ColourMask) -> [u32; 4] {
    let width = match kind {
        InternalType::I8 | InternalType::U8 | InternalType::Unorm8 => 8,
        InternalType::I16 | InternalType::U16 | InternalType::F16 => 16,
        InternalType::I32 | InternalType::U32 | InternalType::F32 => 32,
    };
    let channel = u128::MAX >> (u128::BITS - width);
    words((0..4).fold(0, |bits, at| {
        let named = u32::from(mask.bits()) >> at & 1 != 0;
        bits | if named { channel << (at * width) } else { 0 }
    }))
}

/// `value`, what a target of `form` is written, held to the range its clamp
/// names.
fn clamped(form: TargetFormat, value: [u32; 4]) -> [u32; 4] {
    let signed = |bits: u32, range: Range<i32>| {
        bits.cast_signed()
            .clamp(range.start, range.end)
            .cast_unsigned()
    };
    value.map(|bits| match (form.clamp, form.kind) {
        (Clamp::Norm | Clamp::Positive, _) => {
            let most = if form.clamp == Clamp::Norm {
                1.0
            } else {
                f64::INFINITY
            };
            single(clamp(f64::from(f32::from_bits(bits)), 0.0, most)).to_bits()
        }
        (Clamp::Int, InternalType::U8) => bits.min(u8::MAX.into()),
        (Clamp::Int, InternalType::U16) => bits.min(u16::MAX.into()),
        (Clamp::Int, InternalType::I8) => signed(bits, i8::MIN.into()..i8::MAX.into()),
        (Clamp::Int, InternalType::I16) => signed(bits, i16::MIN.into()..i16::MAX.into()),
        _ => bits,
    })
}
