//! Each format's pictures held to what Vulkan defines for their draws, painted
//! by the rules alone, and each way the rules might be misread told by one.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use tairix_gpu::ColourMask;

use super::*;
use crate::render::rules::{
    self, blended, covered, every_pixel, held, inside, kept, positions, texel, word, Misread,
};
use crate::render::small::{unsigned_noughts, COUNTED, DRAWN_INTO, SAMPLES};
use crate::tests::expected;

/// A picture as the rules paint it: each sample of each pixel.
struct Canvas {
    samples: u32,
    held: Vec<[f32; 4]>,
}

impl Canvas {
    fn new(samples: u32, value: [f32; 4]) -> Self {
        let pixels = usize::from(SIDE) * usize::from(SIDE);
        Self {
            samples,
            held: vec![value; pixels * samples as usize],
        }
    }

    fn at(&mut self, (x, y): (u16, u16), sample: usize) -> &mut [f32; 4] {
        let pixel = usize::from(y) * usize::from(SIDE) + usize::from(x);
        &mut self.held[pixel * self.samples as usize + sample]
    }

    /// Each sample of `mask` a square of `rect` covers, given what `paints`
    /// leaves of what it held.
    fn cover(
        &mut self,
        (rect, mask): ([f32; 4], u32),
        mut paints: impl FnMut((u16, u16), usize, [f32; 4]) -> [f32; 4],
    ) {
        for (sample, &into) in positions(self.samples).iter().enumerate() {
            if mask >> sample & 1 == 0 {
                continue;
            }
            for pixel in covered(SIDE, rect, into) {
                let held = self.at(pixel, sample);
                *held = paints(pixel, sample, *held);
            }
        }
    }

    /// Its bytes, a texel of `format` to each pixel, or of several samples the
    /// words each of a pixel's is read as.
    fn bytes(&self, format: Format) -> Vec<u8> {
        self.held
            .iter()
            .flat_map(|&value| {
                if self.samples == 1 {
                    return texel(format, value);
                }
                value
                    .iter()
                    .flat_map(|&channel| word(format.component(), channel).to_le_bytes())
                    .collect()
            })
            .collect()
    }
}

/// The values a clear leaves.
fn cleared(value: ClearValue) -> [f32; 4] {
    match value {
        ClearValue::Float(value) => value,
        ClearValue::Uint(value) => value.map(|word| f32::from(u16::try_from(word).expect("small"))),
        ClearValue::Sint(value) => value.map(|word| f32::from(i16::try_from(word).expect("small"))),
        ClearValue::DepthStencil { .. } => panic!("a depth"),
    }
}

/// `value`'s channels `mask` names, over the rest of `held`.
fn masked(mask: ColourMask, value: [f32; 4], held: [f32; 4]) -> [f32; 4] {
    core::array::from_fn(|channel| {
        if mask.bits() >> channel & 1 != 0 {
            value[channel]
        } else {
            held[channel]
        }
    })
}

/// The samples each of a picture's first layers is drawn into.
fn first(samples: u32) -> impl Iterator<Item = u32> {
    let several = (samples > 1).then_some(DRAWN_INTO);
    let one = (samples == 1).then_some(1);
    several.into_iter().flatten().chain(one)
}

/// A target of `format` drawn into, by the rules.
fn drawing(format: Format, samples: u32) -> Canvas {
    let kind = Kind::of(format);
    let [ground, over] = grounds(format.component()).map(|value| kept(format, cleared(value)));
    let mut canvas = Canvas::new(samples, ground);
    for pixel in every_pixel(SIDE).filter(|&pixel| inside(part(samples), pixel)) {
        for sample in 0..samples as usize {
            *canvas.at(pixel, sample) = over;
        }
    }
    for (mask, layer) in first(samples).zip(layers(MASKED, HALF)) {
        for at in layer {
            let Instance { rect, colour, .. } = drawn(kind, at);
            canvas.cover((rect, mask), |pixel, _, held| {
                if inside(part(samples), pixel) {
                    kept(format, colour)
                } else {
                    held
                }
            });
        }
    }
    let ends = ColourMask::RED.with(ColourMask::BLUE);
    let middles = ColourMask::GREEN.with(ColourMask::ALPHA);
    for at in MASKED..PILED {
        let Instance { rect, colour, .. } = drawn(kind, at);
        let mask = if at < MASKED + HALF { ends } else { middles };
        canvas.cover((rect, u32::MAX), |_, _, held| {
            kept(format, masked(mask, kept(format, colour), held))
        });
    }
    canvas
}

/// The same blended into after, by the rules or by one misread.
fn blending(format: Format, samples: u32, misread: Option<Misread>) -> Canvas {
    let kind = Kind::of(format);
    let mut canvas = drawing(format, samples);
    for at in PILED..AVERAGED {
        let Instance { rect, colour, .. } = drawn(kind, at);
        let (blend, mask) = if at < ADDED {
            BLENDS[((at - PILED) / PILE) as usize]
        } else {
            BLENDS[0]
        };
        canvas.cover((rect, u32::MAX), |_, _, held| {
            let left = blended(format, blend, (colour, held, kind.constant()), misread);
            masked(mask, left, held)
        });
    }
    for held in &mut canvas.held {
        *held = kept(format, *held);
    }
    canvas
}

/// A target of `format`'s samples averaged, by the rules: each pixel's alike.
fn averaging(format: Format) -> Canvas {
    let ground = grounds(format.component())[1];
    let mut canvas = Canvas::new(1, kept(format, cleared(ground)));
    for at in AVERAGED..DRAWN {
        let Instance { rect, colour, .. } = drawn(Kind::of(format), at);
        canvas.cover((rect, 1), |_, _, _| kept(format, colour));
    }
    canvas
}

/// A target whose draws a depth of `format` tests, by the rules.
fn testing(format: Format, samples: u32) -> Canvas {
    let mut canvas = Canvas::new(samples, kept(COLOUR, cleared(grounds(Component::Float)[0])));
    let mut depths = Canvas::new(samples, [1.0, 0.0, 0.0, 0.0]);
    let stencilled = format.aspects().contains(Aspects::STENCIL);
    let mut layer = |layer: core::ops::Range<u32>, mask: u32| {
        if layer.start == NEARER {
            for pixel in every_pixel(SIDE).filter(|&pixel| inside(part(samples), pixel)) {
                for sample in 0..samples as usize {
                    depths.at(pixel, sample)[0] = 0.5;
                }
            }
        }
        for at in layer {
            let Instance {
                rect,
                colour,
                depth,
            } = tested(at);
            canvas.cover((rect, mask), |pixel, sample, held| {
                let tests = depths.at(pixel, sample);
                assert!((depth - tests[0]).abs() > 0.01, "too near to call");
                let shown = match at {
                    NEARER..BEHIND if !inside(part(samples), pixel) => false,
                    BEHIND..TESTED => {
                        depth > tests[0]
                            && (!stencilled || tests[1].to_bits() == f32::from(COUNTED).to_bits())
                    }
                    _ => depth < tests[0],
                };
                if shown && at < BEHIND {
                    tests[0] = depth;
                    if at >= NEARER {
                        tests[1] += 1.0;
                    }
                }
                if shown {
                    kept(COLOUR, colour)
                } else {
                    held
                }
            });
        }
    };
    for (mask, each) in first(samples).zip(layers(NEARER, LAYER)) {
        layer(each, mask);
    }
    layer(NEARER..BEHIND, u32::MAX);
    layer(BEHIND..TESTED, u32::MAX);
    canvas
}

/// The pictures the software device left of targets and depths.
fn left() -> Vec<Picture> {
    let answer = expected();
    let pictures = answer.render.expect("drawn").pictures;
    pictures
        .into_iter()
        .filter(|picture| {
            matches!(
                picture.of,
                Subject::Drawn(..)
                    | Subject::Blended(..)
                    | Subject::Averaged(_)
                    | Subject::Tested(..)
            )
        })
        .collect()
}

/// Every format the software device states as a target, and every depth, with
/// one sample a pixel and with four, is as the rules leave it.
#[test]
fn each_format_is_left_as_vulkan_defines() {
    let left = left();
    let mut seen = Vec::new();
    for picture in &left {
        let (canvas, format) = match picture.of {
            Subject::Drawn(format, samples) => (drawing(format, samples), format),
            Subject::Blended(format, samples) => (blending(format, samples, None), format),
            Subject::Averaged(format) => (averaging(format), format),
            Subject::Tested(format, samples) => (testing(format, samples), COLOUR),
            _ => panic!("{}", picture.of),
        };
        let rules = Picture {
            bytes: canvas.bytes(format),
            ..picture.clone()
        };
        assert_eq!(rules.bytes.len(), picture.bytes.len(), "{}", picture.of);
        assert_eq!(picture.differing(&rules), None, "{}", picture.of);
        assert!(!seen.contains(&picture.of), "{} twice", picture.of);
        seen.push(picture.of);
    }
    let count = |of: fn(&Subject) -> bool| seen.iter().filter(|subject| of(subject)).count();
    assert_eq!(count(|of| matches!(of, Subject::Drawn(..))), 2 * 36);
    assert_eq!(count(|of| matches!(of, Subject::Blended(..))), 2 * 17);
    assert_eq!(count(|of| matches!(of, Subject::Averaged(_))), 17);
    assert_eq!(count(|of| matches!(of, Subject::Tested(..))), 2 * 4);
}

/// Which of `formats`' targets tell `misread` from the rules, by name.
fn telling(formats: &[Format], misread: Misread) -> Vec<String> {
    formats
        .iter()
        .filter(|&&format| {
            let right = blending(format, 1, None);
            blending(format, 1, Some(misread)).held != right.held
        })
        .map(|format| alloc::format!("{format:?}"))
        .collect()
}

/// A device misreading a blend is told by every format the misreading touches:
/// a normalised one's colour and constant, an alpha a format lacks, and what is
/// left past a normalised or unsigned one's range.
#[test]
fn a_blend_misread_is_told_by_every_format_it_touches() {
    let formats: Vec<Format> = left()
        .iter()
        .filter_map(|picture| match picture.of {
            Subject::Blended(format, 1) => Some(format),
            _ => None,
        })
        .collect();
    let told = |misread| telling(&formats, misread);
    let normalised = [
        "R8Unorm",
        "R16Unorm",
        "Rg8Unorm",
        "Rg16Unorm",
        "Rgba8Unorm",
        "Rgba8UnormSrgb",
        "Bgra8Unorm",
        "Bgra8UnormSrgb",
        "Rgb10A2Unorm",
        "Rgba16Unorm",
    ];
    assert_eq!(told(Misread::Unheld), normalised);
    assert_eq!(told(Misread::Constant), normalised);
    assert_eq!(
        told(Misread::Lacking),
        [
            "R8Unorm",
            "R16Unorm",
            "R16Float",
            "Rg8Unorm",
            "R32Float",
            "Rg16Unorm",
            "Rg16Float",
            "Rg32Float",
            "Rg11B10Float",
        ]
    );
    let late = told(Misread::Late);
    assert!(normalised
        .iter()
        .all(|name| late.iter().any(|other| other == name)));
    assert!(late.iter().any(|name| name == "Rg11B10Float"));
    assert_eq!(late.len(), normalised.len() + 1, "{late:?}");
}

/// Each blend leaves its mark where another in its place would not, and a
/// place's second primitive one the first alone would not.
#[test]
fn each_blend_and_each_primitive_of_a_place_leaves_its_mark() {
    let rows = |at: usize| {
        let row = usize::from(SIDE) * usize::from(crate::render::small::PLACE);
        2 * at * row..2 * (at + 1) * row
    };
    let format = Format::Rgba16Float;
    let constant = Kind::Float.constant();
    let right = blending(format, 1, None).held;
    for at in 0..BLENDS.len() {
        for other in (0..BLENDS.len()).filter(|&other| other != at) {
            let mut canvas = drawing(format, 1);
            for instance in PILED + PILE * u32::try_from(at).expect("small")..AVERAGED {
                let blend = match (instance - PILED) / PILE {
                    pile if pile as usize == at => BLENDS[other],
                    _ if instance >= ADDED => BLENDS[0],
                    _ => continue,
                };
                let Instance { rect, colour, .. } = drawn(Kind::Float, instance);
                canvas.cover((rect, 1), |_, _, held| {
                    let given = (colour, held, constant);
                    masked(blend.1, blended(format, blend.0, given, None), held)
                });
            }
            assert_ne!(canvas.held[rows(at)], right[rows(at)], "{at} as {other}");
        }
        let mut canvas = drawing(format, 1);
        for instance in PILED..AVERAGED {
            if instance < ADDED && instance % 2 == 0 {
                continue;
            }
            let (blend, mask) = BLENDS
                .get(((instance - PILED) / PILE) as usize)
                .copied()
                .filter(|_| instance < ADDED)
                .unwrap_or(BLENDS[0]);
            let Instance { rect, colour, .. } = drawn(Kind::Float, instance);
            canvas.cover((rect, 1), |_, _, held| {
                masked(
                    mask,
                    blended(format, blend, (colour, held, constant), None),
                    held,
                )
            });
        }
        assert_ne!(canvas.held[rows(at)], right[rows(at)], "{at}'s first alone");
    }
}

/// What is blended into a target of unsigned floats is as the rules leave it
/// whether what is below nought is held there before a blend or only after, as
/// devices differ in; and one below nought is drawn into it unblended.
#[test]
fn a_blend_of_unsigned_floats_gives_nothing_below_nought() {
    let least = |blended: bool| {
        (0..DRAWN)
            .filter(|at| (PILED..AVERAGED).contains(at) == blended)
            .flat_map(|at| drawn(Kind::UnsignedFloat, at).colour)
            .fold(f32::INFINITY, f32::min)
    };
    assert!(least(true) >= 0.0 && least(false) < 0.0);
    assert!(Kind::UnsignedFloat
        .constant()
        .iter()
        .all(|&channel| channel >= 0.0));
    let coloured = |format: &Format| format.features().contains(FormatFeatures::COLOR_ATTACHMENT);
    for format in Format::ALL.into_iter().filter(coloured) {
        let unsigned = held(format).0 == rules::Kind::Unsigned;
        assert_eq!(
            Kind::of(format) == Kind::UnsignedFloat,
            unsigned,
            "{format:?}"
        );
    }
}

/// A nought is the same of either sign, and nothing else is changed: neither a
/// float beside it, nor what is no float.
#[test]
fn a_nought_s_sign_is_not_told() {
    let halves = [0x8000u16, 0, 0xbc00, 0x8001, 0x0080];
    let left = [0u16, 0, 0xbc00, 0x8001, 0x0080];
    let bytes = |halves: [u16; 5]| halves.map(u16::to_le_bytes).concat();
    assert_eq!(unsigned_noughts(bytes(halves), Some(2)), bytes(left));
    assert_eq!(unsigned_noughts(bytes(halves), None), bytes(halves));
    let singles = |singles: [f32; 4]| singles.map(f32::to_le_bytes).concat();
    let least = -f32::from_bits(1);
    assert_eq!(
        unsigned_noughts(singles([-0.0, -1.0, 0.0, least]), Some(4)),
        singles([0.0, -1.0, 0.0, least])
    );
}

/// The samples of a pixel of four are left unlike one another, and unlike in
/// each order they might be read or written in.
#[test]
fn the_samples_of_a_pixel_are_told_apart() {
    for format in [
        Format::Rgba8Unorm,
        Format::Rgb10A2Unorm,
        Format::Rg11B10Float,
    ] {
        for canvas in [drawing(format, SAMPLES), blending(format, SAMPLES, None)] {
            let pixels: Vec<&[[f32; 4]]> = canvas.held.chunks(SAMPLES as usize).collect();
            for one in 0..SAMPLES as usize {
                for other in 0..one {
                    let unlike = pixels
                        .iter()
                        .filter(|pixel| {
                            pixel[one].map(f32::to_bits) != pixel[other].map(f32::to_bits)
                        })
                        .count();
                    assert!(
                        unlike > 50,
                        "{format:?}: samples {one} and {other}: {unlike}"
                    );
                }
            }
        }
    }
}
