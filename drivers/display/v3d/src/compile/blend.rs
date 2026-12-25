//! A blend a fragment stage makes itself (`plans/GPU.md` GP9.8 decision 11):
//! its equations over what the tile holds of the pixel, whose results the tile
//! holds to its target's texels as they are written. Threads whose fragments
//! share a pixel wait for one another from the first read on, so what needs no
//! colour held is computed before it.

use tairix_gpu::{BlendFactor, BlendOp};
use tairix_inline::ArrayVec;

use super::mach::{Loc, MInst, Sig, Src};
use super::select::Sel;
use super::{imm, Refusal};
use crate::program::{tile_opening, OwnBlend, TileAccess, Uniform, DEFAULT_TILE_CONFIG, SAMPLES};
use crate::qpu::AddOp;

/// Alpha's channel.
pub(super) const ALPHA: usize = 3;

/// The words the halves of a pixel's samples make, at most.
pub(super) const MAX_BLENDED: usize = 2 * SAMPLES as usize;

/// What a term of a blend is scaled by.
#[derive(Copy, Clone)]
enum Scale {
    Nought,
    One,
    /// A value no colour held changes.
    Known(Src),
    /// What this factor reads of the colour held.
    Held(BlendFactor),
}

/// A channel of a blend, as far as no colour held changes it.
#[derive(Copy, Clone)]
struct Channel {
    op: BlendOp,
    /// The fragment's value, and what is left to scale it by.
    source: (Src, Scale),
    /// What the value held is scaled by.
    held: Scale,
}

/// A blend ready for what the tile holds.
pub(super) struct Blending {
    channels: ArrayVec<Channel, 4>,
    /// The fragment's alpha.
    alpha: Src,
}

/// The factors reading an alpha alone, each every channel's alike, as they are
/// made.
type Alphas = ArrayVec<(BlendFactor, Src), 4>;

/// The uniform opening `access`, where the tile's default does not.
pub(super) fn opening(access: TileAccess) -> Option<Uniform> {
    let config = access.config();
    (config != DEFAULT_TILE_CONFIG).then(|| Uniform::Constant(tile_opening(config)))
}

impl Sel<'_> {
    /// The lesser of `x` and `bound`, or the greater, as `op` takes it.
    fn held_to(&mut self, op: AddOp, x: Src, bound: f32) -> Result<Src, Refusal> {
        if let Src::Imm(value) = x {
            let value = f32::from_bits(value.value());
            return self.f(if op == AddOp::FMin {
                value.min(bound)
            } else {
                value.max(bound)
            });
        }
        let bound = self.f(bound)?;
        self.add(op, x, bound)
    }

    /// One less `x`.
    fn left_of_one(&mut self, x: Src) -> Result<Src, Refusal> {
        let one = self.f(1.0)?;
        self.add(AddOp::FSub, one, x)
    }

    /// What `factor`, one reading an alpha alone, scales by, made as `make` does
    /// only where `alphas` holds it not yet.
    fn once(
        &mut self,
        alphas: &mut Alphas,
        factor: BlendFactor,
        make: impl FnOnce(&mut Self) -> Result<Src, Refusal>,
    ) -> Result<Src, Refusal> {
        if let Some((_, by)) = alphas.iter().find(|(made, _)| *made == factor) {
            return Ok(*by);
        }
        let by = make(self)?;
        alphas
            .try_push((factor, by))
            .map_err(|_| Refusal::Malformed)?;
        Ok(by)
    }

    /// Channel `channel` of the draw's constant, as a target, `normalised` or
    /// not, reads it.
    fn blend_constant(&mut self, channel: usize, normalised: bool) -> Result<Src, Refusal> {
        self.uniform(Uniform::BlendConstant {
            channel: u8::try_from(channel).map_err(|_| Refusal::Malformed)?,
            normalised,
        })
    }

    /// What `factor` scales channel `channel` by in a target, `normalised` or
    /// not, as far as `colour`, the fragment's, and the draw's constant say.
    fn factor(
        &mut self,
        factor: BlendFactor,
        channel: usize,
        (colour, normalised): (&[Src; 4], bool),
        alphas: &mut Alphas,
    ) -> Result<Scale, Refusal> {
        let known = match factor {
            BlendFactor::Zero => return Ok(Scale::Nought),
            BlendFactor::One => return Ok(Scale::One),
            BlendFactor::SourceAlphaSaturate if channel == ALPHA => return Ok(Scale::One),
            BlendFactor::DestinationColor
            | BlendFactor::OneMinusDestinationColor
            | BlendFactor::DestinationAlpha
            | BlendFactor::OneMinusDestinationAlpha
            | BlendFactor::SourceAlphaSaturate => return Ok(Scale::Held(factor)),
            BlendFactor::SourceColor => colour[channel],
            BlendFactor::SourceAlpha => colour[ALPHA],
            BlendFactor::ConstantColor => self.blend_constant(channel, normalised)?,
            BlendFactor::ConstantAlpha => {
                self.once(alphas, factor, |sel| sel.blend_constant(ALPHA, normalised))?
            }
            BlendFactor::OneMinusSourceColor => self.left_of_one(colour[channel])?,
            BlendFactor::OneMinusSourceAlpha => {
                self.once(alphas, factor, |sel| sel.left_of_one(colour[ALPHA]))?
            }
            BlendFactor::OneMinusConstantColor => {
                let constant = self.blend_constant(channel, normalised)?;
                self.left_of_one(constant)?
            }
            BlendFactor::OneMinusConstantAlpha => self.once(alphas, factor, |sel| {
                let constant = sel.blend_constant(ALPHA, normalised)?;
                sel.left_of_one(constant)
            })?,
            // Only a stage writing a second colour has one, which the V3D
            // states it draws none of.
            BlendFactor::Source1Color
            | BlendFactor::OneMinusSource1Color
            | BlendFactor::Source1Alpha
            | BlendFactor::OneMinusSource1Alpha => return Err(Refusal::Malformed),
        };
        Ok(Scale::Known(known))
    }

    /// `own` made ready over `colour`, the fragment's four channels.
    pub(super) fn blending(&mut self, own: OwnBlend, colour: &[Src]) -> Result<Blending, Refusal> {
        let mut colour: [Src; 4] = colour.try_into().map_err(|_| Refusal::Malformed)?;
        if own.normalised {
            for value in &mut colour {
                let above = self.held_to(AddOp::FMax, *value, 0.0)?;
                *value = self.held_to(AddOp::FMin, above, 1.0)?;
            }
        }
        let blend = &own.blend;
        let mut alphas = Alphas::new();
        let mut channels = ArrayVec::new();
        for channel in 0..usize::from(own.channels) {
            let value = *colour.get(channel).ok_or(Refusal::Malformed)?;
            let (op, source, held) = if channel == ALPHA {
                (blend.alpha, blend.source_alpha, blend.destination_alpha)
            } else {
                (blend.color, blend.source_color, blend.destination_color)
            };
            let made = if matches!(op, BlendOp::Min | BlendOp::Max) {
                Channel {
                    op,
                    source: (value, Scale::One),
                    held: Scale::One,
                }
            } else {
                let source =
                    match self.factor(source, channel, (&colour, own.normalised), &mut alphas)? {
                        Scale::Known(by) => (self.fmul(value, by)?, Scale::One),
                        left => (value, left),
                    };
                Channel {
                    op,
                    source,
                    held: self.factor(held, channel, (&colour, own.normalised), &mut alphas)?,
                }
            };
            channels.try_push(made).map_err(|_| Refusal::Malformed)?;
        }
        Ok(Blending {
            channels,
            alpha: colour[ALPHA],
        })
    }

    /// `value` of channel `channel` scaled by `scale`, `held` the colour held;
    /// `None` for nought.
    fn scaled(
        &mut self,
        (value, scale): (Src, Scale),
        channel: usize,
        (alpha, held): (Src, &[Src; 4]),
        alphas: &mut Alphas,
    ) -> Result<Option<Src>, Refusal> {
        let by = match scale {
            Scale::Nought => return Ok(None),
            Scale::One => return Ok(Some(value)),
            Scale::Known(by) => by,
            Scale::Held(BlendFactor::DestinationColor) => held[channel],
            Scale::Held(BlendFactor::DestinationAlpha) => held[ALPHA],
            Scale::Held(BlendFactor::OneMinusDestinationColor) => {
                self.left_of_one(held[channel])?
            }
            Scale::Held(factor @ BlendFactor::OneMinusDestinationAlpha) => {
                self.once(alphas, factor, |sel| sel.left_of_one(held[ALPHA]))?
            }
            Scale::Held(factor @ BlendFactor::SourceAlphaSaturate) => {
                self.once(alphas, factor, |sel| {
                    let left = sel.left_of_one(held[ALPHA])?;
                    sel.add(AddOp::FMin, left, alpha)
                })?
            }
            Scale::Held(_) => return Err(Refusal::Malformed),
        };
        self.fmul(value, by).map(Some)
    }

    /// What `blending` leaves over `held`, one sample's four channels.
    fn left_of(&mut self, blending: &Blending, held: &[Src; 4]) -> Result<[Src; 4], Refusal> {
        let zero = Src::Imm(imm(0)?);
        let mut left = [zero; 4];
        let read = (blending.alpha, held);
        let mut alphas = Alphas::new();
        for (channel, (slot, made)) in left.iter_mut().zip(&blending.channels).enumerate() {
            let source = self.scaled(made.source, channel, read, &mut alphas)?;
            let under = self.scaled((held[channel], made.held), channel, read, &mut alphas)?;
            let (op, first, second) = match made.op {
                BlendOp::Add => (AddOp::FAdd, source, under),
                BlendOp::Subtract => (AddOp::FSub, source, under),
                BlendOp::ReverseSubtract => (AddOp::FSub, under, source),
                BlendOp::Min => (AddOp::FMin, source, under),
                BlendOp::Max => (AddOp::FMax, source, under),
            };
            *slot = match (first, second) {
                (Some(first), Some(second)) => self.add(op, first, second)?,
                (None, Some(second)) if op == AddOp::FSub => self.add(op, zero, second)?,
                (first, second) => first.or(second).unwrap_or(zero),
            };
        }
        Ok(left)
    }

    /// `blending` made over each sample `read` reads of the pixel: the words
    /// the halves of what it leaves make.
    pub(super) fn blended(
        &mut self,
        blending: &Blending,
        read: TileAccess,
    ) -> Result<ArrayVec<Src, MAX_BLENDED>, Refusal> {
        let mut opening = opening(read);
        let mut words = ArrayVec::new();
        for _ in 0..read.parts() / 2 {
            let mut held = [Src::Imm(imm(0)?); 4];
            for pair in held.chunks_mut(2) {
                let t = self.temp()?;
                let tile = Sig::LdTile(opening.take());
                self.emit(MInst::signal(tile, Some(Loc::Temp(t))))?;
                for (half, high) in pair.iter_mut().zip([false, true]) {
                    *half = self.unpack_half(Src::Loc(Loc::Temp(t)), high)?;
                }
            }
            if blending.channels.len() <= ALPHA {
                held[ALPHA] = self.f(1.0)?;
            }
            let left = self.left_of(blending, &held)?;
            for pair in left.chunks(2) {
                let &[low, high] = pair else {
                    return Err(Refusal::Malformed);
                };
                let word = self.add(AddOp::VfPack, low, high)?;
                words.try_push(word).map_err(|_| Refusal::Malformed)?;
            }
        }
        Ok(words)
    }
}

#[cfg(test)]
#[path = "blend_tests.rs"]
mod tests;
