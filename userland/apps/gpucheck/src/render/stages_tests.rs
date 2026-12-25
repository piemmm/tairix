//! Each stage's picture held to what Vulkan defines for its draws, painted by
//! the rules alone, and each thing a stage does told by its picture.

use alloc::vec;
use alloc::vec::Vec;

use super::*;
use crate::render::rules::{covered, every_pixel, kept, positions, texel, word, CENTRE};
use crate::tests::expected;

const PIXELS: usize = SIDE as usize * SIDE as usize;

fn index((x, y): (u16, u16)) -> usize {
    usize::from(y) * usize::from(SIDE) + usize::from(x)
}

/// A target's samples, what each is added to beside, and their depths, as the
/// rules leave them.
struct Tested {
    samples: u32,
    colour: Vec<[f32; 4]>,
    beside: Vec<[f32; 4]>,
    depth: Vec<f32>,
}

impl Tested {
    fn new(samples: u32) -> Self {
        Self {
            samples,
            colour: vec![UNPAINTED; PIXELS * samples as usize],
            beside: vec![kept(BESIDE, UNPAINTED); PIXELS * samples as usize],
            depth: vec![1.0; PIXELS * samples as usize],
        }
    }

    /// Each sample a square's two triangles cover of the pixels, given what
    /// `gives` answers of it, its pixel and the samples its triangle covers of
    /// that: a depth where it is tested, and a colour where it is painted.
    fn cover(
        &mut self,
        rect: [f32; 4],
        gives: impl Fn((u16, u16), usize, u32) -> (Option<f32>, Option<[f32; 4]>),
    ) {
        let [left, top, width, height] = rect;
        let mut covers = vec![[0u32; 2]; PIXELS];
        for (sample, &into) in positions(self.samples).iter().enumerate() {
            for (x, y) in covered(SIDE, rect, into) {
                let along = (f32::from(x) + into.0 - left) / width;
                let down = (f32::from(y) + into.1 - top) / height;
                // A pixel of one sample may lie on the edge between the two,
                // which one or the other covers alike.
                assert!(self.samples == 1 || (along + down - 1.0).abs() > 0.01);
                covers[index((x, y))][usize::from(along + down > 1.0)] |= 1 << sample;
            }
        }
        for pixel in every_pixel(SIDE) {
            for covers in covers[index(pixel)] {
                for sample in (0..self.samples as usize).filter(|at| covers >> at & 1 != 0) {
                    let at = index(pixel) * self.samples as usize + sample;
                    let (depth, colour) = gives(pixel, sample, covers);
                    let Some(depth) = depth else { continue };
                    assert!((depth - self.depth[at]).abs() > 0.01, "too near to call");
                    if depth < self.depth[at] {
                        self.depth[at] = depth;
                        if let Some(colour) = colour {
                            self.colour[at] = kept(COLOUR, colour);
                            let below = self.beside[at];
                            let sum = core::array::from_fn(|at| below[at] + colour[at]);
                            self.beside[at] = kept(BESIDE, sum);
                        }
                    }
                }
            }
        }
    }

    fn plainly(&mut self, layer: core::ops::Range<u32>) {
        for at in layer {
            let Instance {
                rect,
                colour,
                depth,
            } = staged(at);
            self.cover(rect, |_, _, _| (Some(depth), Some(colour)));
        }
    }

    /// The bytes of `held`, one of its targets' samples of `format`.
    fn bytes_of(&self, held: &[[f32; 4]], format: Format) -> Vec<u8> {
        held.iter()
            .flat_map(|&value| {
                if self.samples == 1 {
                    texel(format, value)
                } else {
                    let words = value.map(|channel| word(Component::Float, channel));
                    words.iter().flat_map(|word| word.to_le_bytes()).collect()
                }
            })
            .collect()
    }

    fn bytes(&self) -> Vec<u8> {
        self.bytes_of(&self.colour, COLOUR)
    }
}

/// What `effect` gives of a sample, by the rules.
fn given(
    effect: Effect,
    ([red, green, blue, alpha], depth): ([f32; 4], f32),
    ((x, y), sample, covers): ((u16, u16), usize, u32),
) -> (Option<f32>, Option<[f32; 4]>) {
    let shade = [red, green, blue, 1.0];
    let bit = |bits: u32| bits >> sample & 1 != 0;
    let named = (0u8..16).find(|&bits| f32::from(bits).to_bits() == alpha.to_bits());
    match effect {
        Effect::Leaves if (x + y) % 2 != 0 => (None, None),
        Effect::LeavesLate if (x + y) % 2 != 0 => (Some(depth), None),
        Effect::Omits if (x + y) % 2 != 0 => (Some(depth), Some([0.0; 4])),
        Effect::Leaves | Effect::LeavesLate | Effect::Omits => (Some(depth), Some(shade)),
        Effect::Deepens => (Some(alpha), Some(shade)),
        Effect::Covers => {
            let covers = bit(u32::from(named.expect("a mask")));
            (covers.then_some(depth), Some(shade))
        }
        Effect::Fades => (
            (alpha > 0.5).then_some(depth),
            Some([red, green, blue, alpha]),
        ),
        Effect::Shows => {
            let shown = core::array::from_fn(|at| f32::from(covers >> at & 1 != 0));
            (Some(depth), Some(shown))
        }
    }
}

/// The picture of the effect numbered `at`, by the rules, its stage doing what
/// `does` says to its instances.
fn affected(at: usize, does: Effect, samples: u32) -> Tested {
    let mut tested = Tested::new(samples);
    tested.plainly(0..AFTER);
    let first = AFFECTED + LAYER * u32::try_from(at).expect("small");
    for instance in first..first + LAYER {
        let Instance {
            rect,
            colour,
            depth,
        } = staged(instance);
        tested.cover(rect, |pixel, sample, covers| {
            given(does, (colour, depth), (pixel, sample, covers))
        });
    }
    tested.plainly(AFTER..AFFECTED);
    tested
}

/// The picture of an offset, by the rules, each layer offset by as much as
/// `scale` times what it is asked.
fn offset(scale: f32) -> Tested {
    let mut tested = Tested::new(1);
    tested.plainly(BETWEEN..OFFSET);
    for at in OFFSET..RECTANGLES {
        let Instance {
            rect,
            colour,
            depth,
        } = staged(at);
        let by = if at < OFFSET + LAYER / 2 {
            -OFFSET_BY
        } else {
            OFFSET_BY
        };
        tested.cover(rect, |_, _, _| (Some(depth + by * scale), Some(colour)));
    }
    tested
}

/// `value`, from nought, as a whole number: none is near one.
fn whole_number(value: f32) -> f32 {
    let whole = value.floor();
    assert!((0.05..0.95).contains(&(value - whole)), "{value}");
    whole
}

/// The pictures of what is measured, by the rules.
fn points() -> Vec<[f32; 4]> {
    let mut held =
        vec![UNMEASURED.map(|word| f32::from(u8::try_from(word).expect("small"))); PIXELS];
    for at in DOTTED..BETWEEN {
        let Instance { rect, colour, .. } = staged(at);
        let [side, tag, ..] = colour;
        let corner = [rect[0] - side / 2.0, rect[1] - side / 2.0];
        for (x, y) in covered(SIDE, [corner[0], corner[1], side, side], CENTRE) {
            let along = |at: u16, corner: f32| whole_number(f32::from(at) + 0.5 - corner);
            held[index((x, y))] = [along(x, corner[0]), along(y, corner[1]), 1.0, tag];
        }
    }
    held
}

/// The same of the rectangles', their varyings with perspective only where
/// `deep`.
fn varyings(deep: bool) -> Vec<[f32; 4]> {
    let mut held =
        vec![UNMEASURED.map(|word| f32::from(u8::try_from(word).expect("small"))); PIXELS];
    for at in RECTANGLES..INSTANCES {
        let Instance { rect, colour, .. } = staged(at);
        for (x, y) in covered(SIDE, rect, CENTRE) {
            let along = (f32::from(x) + 0.5 - rect[0]) / rect[2];
            // Each end's share of a value given over its distance.
            let (near, far) = (1.0 - along, along / FARTHER);
            let seen = if deep { far / (near + far) } else { along };
            let seen = whole_number(ACROSS * seen);
            held[index((x, y))] = [
                seen,
                whole_number(ACROSS * along),
                whole_number(f32::from(y) + 0.5),
                seen * f32::from(CENTROIDS) + colour[1] + f32::from(rect[2] > 0.0),
            ];
        }
    }
    held
}

fn measured_bytes(held: &[[f32; 4]]) -> Vec<u8> {
    held.iter()
        .flat_map(|&value| texel(MEASURED, value))
        .collect()
}

/// Every stage's picture, and each offset depth's, is as the rules leave it.
#[test]
fn each_stage_leaves_what_vulkan_defines() {
    let pictures = expected().render.expect("drawn").pictures;
    let mut seen = 0;
    for picture in &pictures {
        let rules = match picture.of {
            Subject::Stage(POINTS, _) => measured_bytes(&points()),
            Subject::Stage(VARYINGS, _) => measured_bytes(&varyings(true)),
            Subject::Stage(name, samples) | Subject::Beside(_, name, samples) => {
                let at = EFFECTS.iter().position(|(_, called, _)| *called == name);
                let at = at.expect("an effect's");
                let left = affected(at, EFFECTS[at].0, samples);
                match picture.of {
                    Subject::Beside(format, ..) => left.bytes_of(&left.beside, format),
                    _ => left.bytes(),
                }
            }
            Subject::Offset(_) => offset(1.0).bytes(),
            _ => continue,
        };
        let rules = Picture {
            bytes: rules,
            ..picture.clone()
        };
        assert_eq!(rules.bytes.len(), picture.bytes.len(), "{}", picture.of);
        assert_eq!(picture.differing(&rules), None, "{}", picture.of);
        seen += 1;
    }
    // Five of one sample and all seven of four, each with what it is added to
    // beside, two measured, and four depths.
    assert_eq!(seen, 2 * (5 + 7) + 2 + 4);
}

/// A stage doing what another does, or no more than write its colour, leaves
/// another picture, on every count of samples it is asked of.
#[test]
fn what_a_stage_does_is_told_by_its_picture() {
    for (at, &(effect, name, several)) in EFFECTS.iter().enumerate() {
        for samples in [1, SAMPLES] {
            if several && samples == 1 {
                continue;
            }
            let right = affected(at, effect, samples);
            for (other, _, _) in EFFECTS.into_iter().filter(|(other, ..)| *other != effect) {
                // Its alpha is no mask but where it is given as one.
                if other == Effect::Covers {
                    continue;
                }
                let wrong = affected(at, other, samples);
                assert_ne!(wrong.colour, right.colour, "{name}, {samples}: {other:?}");
                // Adding nought is as adding nothing.
                let nothing = [Effect::LeavesLate, Effect::Omits];
                if !(nothing.contains(&other) && nothing.contains(&effect)) {
                    assert_ne!(wrong.beside, right.beside, "{name}, {samples}: {other:?}");
                }
            }
        }
    }
    assert_ne!(varyings(false), varyings(true), "perspective");
}

/// An offset whose steps are as great as a device may make them leaves the same
/// picture; one of far less than was asked, or far more, another.
#[test]
fn an_offset_is_told_by_how_far_it_is() {
    let right = offset(1.0).colour;
    for close in [0.9, 2.0, 2.2] {
        assert_eq!(offset(close).colour, right, "{close} times");
    }
    for apart in [0.0, 1.0 / 256.0, 0.25, 4.4, 256.0] {
        assert_ne!(offset(apart).colour, right, "{apart} times");
    }
}
