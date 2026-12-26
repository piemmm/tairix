//! Each scene's pictures held to what Vulkan defines for its steps, painted by
//! the rules alone, and each rule told by one of them where a device misreads
//! it.

use alloc::vec;
use alloc::vec::Vec;

use super::*;
use crate::render::rules::{
    blended, covered, found, hold, index, kept, masked, passes, read_as, swapped, texel, CENTRE,
};
use crate::tests::expected;

const PIXELS: usize = SIDE as usize * SIDE as usize;

/// What a scene's steps leave, pixel by pixel, and whether no two depths it
/// compares are near and not alike.
#[derive(Clone, Debug, PartialEq)]
struct Canvas {
    colour: Vec<[f32; 4]>,
    depth: Vec<f64>,
    stencil: Vec<u8>,
    apart: bool,
}

/// What `write` leaves of a stencil of `held`.
fn written(write: StencilOp, held: u8, reference: u8) -> u8 {
    match write {
        StencilOp::Keep => held,
        StencilOp::Zero => 0,
        StencilOp::Replace => reference,
        StencilOp::IncrementAndClamp => held.saturating_add(1),
        StencilOp::DecrementAndClamp => held.saturating_sub(1),
        StencilOp::Invert => !held,
        StencilOp::IncrementAndWrap => held.wrapping_add(1),
        StencilOp::DecrementAndWrap => held.wrapping_sub(1),
    }
}

impl Canvas {
    fn new(scene: &Scene) -> Self {
        let (format, ground) = scene.colour;
        let (depth, stencil) = match scene.deep {
            Some(Load::Clear(ClearValue::DepthStencil { depth, stencil })) => (depth, stencil),
            begins => {
                assert!(begins.is_none(), "{}: {begins:?}", scene.name);
                (1.0, 0)
            }
        };
        Self {
            colour: vec![kept(format, ground); PIXELS],
            depth: vec![depth.into(); PIXELS],
            stencil: vec![stencil; PIXELS],
            apart: true,
        }
    }

    /// Whether `step`'s tests pass a fragment of the front or not at `depth` in
    /// `pixel`, what they write of either written.
    fn tested(&mut self, step: &Step, pixel: usize, (depth, front): (f64, bool)) -> bool {
        let Some(tests) = &step.tests else {
            return true;
        };
        let held = self.depth[pixel];
        let alike = depth.to_bits() == held.to_bits();
        self.apart &= alike || (depth - held).abs() > 0.001;
        let nearer = depth.partial_cmp(&held).expect("depths");
        let deep = passes(tests.depth_compare, nearer);
        let mut passed = deep;
        if let Some(faces) = &tests.stencil {
            let face = &faces[usize::from(!front)];
            let (stencil, reference) = (self.stencil[pixel], step.through.reference);
            let read = |value: u8| value & face.compare_mask;
            let against = passes(face.compare, read(reference).cmp(&read(stencil)));
            let write = match (against, deep) {
                (false, _) => face.fail,
                (true, false) => face.depth_fail,
                (true, true) => face.pass,
            };
            let left = written(write, stencil, reference);
            self.stencil[pixel] = stencil & !face.write_mask | left & face.write_mask;
            passed &= against;
        }
        if passed && tests.depth_write {
            self.depth[pixel] = depth;
        }
        passed
    }
}

/// What `scene` leaves, by the rules.
fn by_rules(scene: &Scene) -> Canvas {
    let (format, _) = scene.colour;
    let mut canvas = Canvas::new(scene);
    for step in &scene.steps {
        let how = &step.rasterization;
        let view = &step.through.viewport;
        let place = |at: f32, from: f32, extent: f32| from + at * extent / f32::from(VIEWED);
        for at in step.instances.clone() {
            let Instance {
                rect: [left, top, width, height],
                colour,
                depth,
            } = scene.instances[at as usize];
            let rect = [
                place(left, view.x, view.width),
                place(top, view.y, view.height),
                place(width, 0.0, view.width),
                place(height, 0.0, view.height),
            ];
            let clockwise = rect[2] * rect[3] > 0.0;
            let front = clockwise == (how.front_face == FrontFace::Clockwise);
            let dropped = match how.cull {
                CullMode::None => false,
                CullMode::Front => front,
                CullMode::Back => !front,
                CullMode::Both => true,
            };
            if dropped {
                continue;
            }
            let deeper = f64::from(if scene.sloped { colour[3] } else { 0.0 });
            let bias = how.depth_bias.map_or(0.0, |bias| {
                let by = bias.slope * (deeper / f64::from(rect[2])).abs();
                match bias.clamp {
                    most if most > 0.0 => by.min(most),
                    least if least < 0.0 => by.max(least),
                    _ => by,
                }
            });
            let [nearest, farthest] = [view.min_depth, view.max_depth].map(f64::from);
            for (x, y) in covered(SIDE, rect, CENTRE) {
                let [across, down] = [x, y].map(|at| f32::from(at) + 0.5);
                let within =
                    |at: f32, from: f32, extent: f32| (0.0..1.0).contains(&((at - from) / extent));
                let along = f64::from((across - rect[0]) / rect[2]);
                let deep = f64::from(depth) + deeper * along;
                if !within(across, view.x, view.width)
                    || !within(down, view.y, view.height)
                    || !(0.0..=1.0).contains(&deep)
                    || matches!(step.painted, Painted::Cut) && (x + y) % 2 != 0
                {
                    continue;
                }
                let deep = nearest + deep * (farthest - nearest) + bias;
                let pixel = index(SIDE, (x, y));
                if !canvas.tested(step, pixel, (deep.clamp(0.0, 1.0), front)) {
                    continue;
                }
                let Painted::Into(blend, mask) = step.painted else {
                    continue;
                };
                let held = canvas.colour[pixel];
                let left = match blend {
                    Some(blend) => {
                        let read = (colour, held, step.through.constant);
                        // A nought's sign is a device's own.
                        blended(format, blend, read, None).map(|channel| channel + 0.0)
                    }
                    None => kept(format, colour),
                };
                canvas.colour[pixel] = masked(mask, left, held);
            }
        }
    }
    canvas
}

/// `scene`, each of its steps as a device misreading it by `misread` runs it.
fn misreading(scene: &Scene, misread: impl Fn(&mut Step)) -> Canvas {
    let mut scene = scene.clone();
    scene.steps.iter_mut().for_each(misread);
    by_rules(&scene)
}

/// The scene whose picture is called `name`.
fn scene(name: &str) -> Scene {
    let mut scenes = scenes().into_iter();
    scenes.find(|scene| scene.name == name).expect("a scene")
}

#[test]
fn each_scene_leaves_what_vulkan_defines() {
    let pictures = expected().render.expect("drawn").pictures;
    let mut seen = Vec::new();
    for scene in scenes() {
        let canvas = by_rules(&scene);
        assert!(canvas.apart, "{}: depths too near to call", scene.name);
        let (format, _) = scene.colour;
        let colour = canvas.colour.iter().flat_map(|&value| texel(format, value));
        for (name, rules) in core::iter::once((scene.name, colour.collect()))
            .chain(scene.stencils.map(|name| (name, canvas.stencil.clone())))
        {
            hold(found(&pictures, Subject::Named(name)), rules);
            seen.push(name);
        }
    }
    assert_eq!(seen, PICTURES);
}

#[test]
fn a_comparison_misread_is_told() {
    let scene = scene("the picture of depth comparisons");
    let right = by_rules(&scene).colour;
    let tests = |step: &mut Step, misread: &dyn Fn(&mut DepthStencilState)| {
        misread(step.tests.as_mut().expect("tested"));
    };
    for swap in swapped(&COMPARES) {
        let wrong = misreading(&scene, |step| {
            tests(step, &|tests| read_as(&mut tests.depth_compare, swap));
        });
        assert_ne!(wrong.colour, right, "{swap:?}");
    }
    for records in [false, true] {
        let wrong = misreading(&scene, |step| {
            tests(step, &|tests| tests.depth_write = records);
        });
        assert_ne!(wrong.colour, right, "every depth recorded: {records}");
    }
}

/// A face's rules, one of them to misread.
type Rule = fn(&mut StencilFaceState) -> &mut StencilOp;

#[test]
fn a_stencil_rule_misread_is_told() {
    let scene = scene("the picture of stencil rules");
    let right = by_rules(&scene);
    let told = |what: &str, misread: &dyn Fn(&mut [StencilFaceState; 2])| {
        let wrong = misreading(&scene, |step| {
            let tests = step.tests.as_mut().expect("tested");
            misread(tests.stencil.as_mut().expect("stencilled"));
        });
        assert_ne!(wrong.stencil, right.stencil, "{what}");
    };
    let writes: [(&str, Rule); 3] = [
        ("fails", |face| &mut face.fail),
        ("fails its depth", |face| &mut face.depth_fail),
        ("passes", |face| &mut face.pass),
    ];
    for side in [0, 1] {
        for swap in swapped(&WRITES) {
            for (when, rule) in writes {
                told(&alloc::format!("face {side} {when}: {swap:?}"), &|faces| {
                    read_as(rule(&mut faces[side]), swap);
                });
            }
        }
        for swap in swapped(&COMPARES) {
            told(&alloc::format!("face {side}: {swap:?}"), &|faces| {
                read_as(&mut faces[side].compare, swap);
            });
        }
        told("a face compared whole", &|faces| {
            faces[side].compare_mask = u8::MAX;
        });
        told("a face written whole", &|faces| {
            faces[side].write_mask = u8::MAX;
        });
        told("a face taking the other's", &|faces| {
            faces[side] = faces[1 - side];
        });
    }
    told("each face the other", &|faces| faces.swap(0, 1));
    let still = misreading(&scene, |step| step.through.reference = STAMPS[1]);
    assert_ne!(still.stencil, right.stencil, "one reference for every step");
}

/// A blend's factors, one of them to misread.
type Term = fn(&mut Blend) -> &mut BlendFactor;

#[test]
fn a_blend_misread_is_told_in_either_format() {
    let terms: [(&str, Term); 4] = [
        ("source colour", |blend| &mut blend.source_color),
        ("destination colour", |blend| &mut blend.destination_color),
        ("source alpha", |blend| &mut blend.source_alpha),
        ("destination alpha", |blend| &mut blend.destination_alpha),
    ];
    let operations = [
        BlendOp::Add,
        BlendOp::Subtract,
        BlendOp::ReverseSubtract,
        BlendOp::Min,
        BlendOp::Max,
    ];
    let mut told = Vec::new();
    for name in [PICTURES[3], PICTURES[4]] {
        let scene = scene(name);
        let right = by_rules(&scene).colour;
        let tells = |misread: &dyn Fn(&mut Blend)| {
            let wrong = misreading(&scene, |step| {
                if let Painted::Into(Some(blend), _) = &mut step.painted {
                    misread(blend);
                }
            });
            wrong.colour != right
        };
        for (of, term) in terms {
            for swap in swapped(&FACTORS) {
                // An alpha's own colour is its alpha, and saturated it is one.
                told.push((
                    alloc::format!("{of}: {swap:?}"),
                    tells(&|blend| read_as(term(blend), swap)),
                    of.ends_with("alpha") && alike(swap),
                ));
            }
        }
        for swap in swapped(&operations) {
            let colour = tells(&|blend| read_as(&mut blend.color, swap));
            let alpha = tells(&|blend| read_as(&mut blend.alpha, swap));
            assert!(colour && alpha, "{name}: {swap:?}");
        }
        let still = misreading(&scene, |step| step.through.constant = [1.0; 4]);
        assert_ne!(still.colour, right, "{name}: one constant for every step");
    }
    let (unorm, halves) = told.split_at(told.len() / 2);
    for ((what, unorm, alike), (_, halves, _)) in unorm.iter().zip(halves) {
        assert_eq!(*unorm || *halves, !alike, "{what}");
    }
}

/// Whether an alpha's factor read so is no other.
fn alike((asked, read): (BlendFactor, BlendFactor)) -> bool {
    let of = |factor| match factor {
        BlendFactor::SourceColor => BlendFactor::SourceAlpha,
        BlendFactor::OneMinusSourceColor => BlendFactor::OneMinusSourceAlpha,
        BlendFactor::DestinationColor => BlendFactor::DestinationAlpha,
        BlendFactor::OneMinusDestinationColor => BlendFactor::OneMinusDestinationAlpha,
        BlendFactor::ConstantColor => BlendFactor::ConstantAlpha,
        BlendFactor::OneMinusConstantColor => BlendFactor::OneMinusConstantAlpha,
        BlendFactor::SourceAlphaSaturate => BlendFactor::One,
        own => own,
    };
    of(asked) == of(read)
}

#[test]
fn a_viewport_misread_is_told() {
    let scene = scene("the picture of viewports");
    let right = by_rules(&scene).colour;
    let told = |what: &str, misread: &dyn Fn(&mut Step)| {
        assert_ne!(misreading(&scene, misread).colour, right, "{what}");
    };
    // Each viewport drawn through as another, or as the target's own; but none
    // as the small one, whose places are halves of pixels.
    let [others @ .., _] = &VIEWS;
    for (at, asked) in VIEWS.iter().enumerate() {
        for read in others.iter().chain([&VIEW]).filter(|read| *read != asked) {
            told(&alloc::format!("viewport {at} as {read:?}"), &|step| {
                if step.through.viewport == *asked {
                    step.through.viewport = *read;
                }
            });
        }
    }
    told("depths from nought to one", &|step| {
        let view = &mut step.through.viewport;
        (view.min_depth, view.max_depth) = (0.0, 1.0);
    });
    told("depths the other way", &|step| {
        let view = &mut step.through.viewport;
        (view.min_depth, view.max_depth) = (view.max_depth, view.min_depth);
    });
    told("faces told by the corners' order before a flip", &|step| {
        let how = &mut step.rasterization;
        if step.through.viewport.height < 0.0 {
            how.front_face = match how.front_face {
                FrontFace::Clockwise => FrontFace::CounterClockwise,
                FrontFace::CounterClockwise => FrontFace::Clockwise,
            };
        }
    });
    for swap in swapped(&[
        CullMode::None,
        CullMode::Front,
        CullMode::Back,
        CullMode::Both,
    ]) {
        told(&alloc::format!("{swap:?}"), &|step| {
            read_as(&mut step.rasterization.cull, swap);
        });
    }
}

/// Each scene whose depth or stencil begins as other than the farthest and
/// nought tells one beginning so.
#[test]
fn what_a_depth_and_a_stencil_begin_as_is_told() {
    let mut told = 0;
    for scene in scenes() {
        if scene.deep.is_some_and(|begins| begins != FARTHEST) {
            let mut wrong = scene.clone();
            wrong.deep = Some(FARTHEST);
            assert_ne!(by_rules(&wrong).colour, by_rules(&scene).colour);
            told += 1;
        }
    }
    assert_eq!(told, 3, "two depths and a stencil");
}

/// The scenes of the depth passes.
fn depth_passes() -> impl Iterator<Item = Scene> {
    let scenes = scenes().into_iter();
    scenes.filter(|scene| PICTURES[8..].contains(&scene.name))
}

#[test]
fn a_depth_pass_misread_is_told() {
    let lays = |step: &Step| matches!(step.painted, Painted::Nothing | Painted::Cut);
    let compare = |step: &Step| step.tests.as_ref().expect("tested").depth_compare;
    let mut seen = 0;
    for scene in depth_passes() {
        let what = scene.name;
        let right = by_rules(&scene).colour;
        let tells = |misread: &dyn Fn(&mut DepthStencilState, bool)| {
            let wrong = misreading(&scene, |step| {
                let lays = lays(step);
                misread(step.tests.as_mut().expect("tested"), lays);
            });
            wrong.colour != right
        };
        let unlaid = tells(&|tests, lays| tests.depth_write &= !lays);
        assert!(unlaid, "{what}: no depth laid");
        let untested = tells(&|tests, lays| {
            if lays {
                tests.depth_compare = CompareOp::Always;
            }
        });
        assert!(untested, "{what}: each laid whatever is held");
        // Nothing drawn again lies before the foremost laid, but where that was
        // cut out, so what is as deep is all of it that goes its way.
        let cut = |step: &Step| matches!(step.painted, Painted::Cut);
        let whole = !scene.steps.iter().any(cut);
        let alike = match compare(&scene.steps[0]) {
            CompareOp::Less => (CompareOp::Equal, CompareOp::LessOrEqual),
            _ => (CompareOp::Equal, CompareOp::GreaterOrEqual),
        };
        for swap in swapped(&COMPARES) {
            let mut colour = scene.steps.iter().filter(|step| !lays(step));
            if colour.any(|step| compare(step) == swap.0) {
                let told = tells(&|tests, lays| {
                    if !lays {
                        read_as(&mut tests.depth_compare, swap);
                    }
                });
                assert_eq!(told, !(whole && swap == alike), "{what}: {swap:?}");
            }
        }
        // A pixel masked whole landing all the same, in the channels it gives.
        let landing = misreading(&scene, |step| {
            if lays(step) {
                step.painted = Painted::Into(None, ColourMask::RED);
            }
        });
        assert_ne!(landing.colour, right, "{what}: masked");
        seen += 1;
    }
    assert_eq!(seen, 4);
}

/// A depth pass cut out in part tells what became of a draw's first quads where
/// a device puts off their tests, as one may over depths a program wrote: each
/// place of a draw is a quad.
#[test]
fn depths_put_off_and_never_laid_are_told() {
    // As many as such a GPU was seen to put off.
    const PUT_OFF: u32 = 5;
    let scene = scene(PICTURES[11]);
    let right = by_rules(&scene).colour;
    let put_off = |tests: Option<DepthStencilState>| {
        let mut wrong = scene.clone();
        wrong.steps = scene
            .steps
            .iter()
            .flat_map(|step| {
                let Range { start, end } = step.instances;
                let first = if matches!(step.painted, Painted::Nothing) {
                    start + PUT_OFF
                } else {
                    start
                };
                [(start..first, tests), (first..end, step.tests)].map(|(instances, tests)| Step {
                    tests,
                    instances,
                    ..step.clone()
                })
            })
            .collect();
        by_rules(&wrong).colour
    };
    let how = |depth_write| Some(compared(CompareOp::Always, depth_write));
    assert_eq!(put_off(Some(compared(CompareOp::Less, true))), right);
    assert_ne!(put_off(how(false)), right, "their depths dropped");
    assert_ne!(put_off(how(true)), right, "their depths laid untested");
}

#[test]
fn a_depth_no_fragment_draws_misread_is_told() {
    let scene = scene("the picture of depths drawn alone");
    let right = by_rules(&scene).colour;
    for skipped in [0, 1] {
        let mut wrong = scene.clone();
        wrong.steps[skipped].instances = 0..0;
        assert_ne!(by_rules(&wrong).colour, right, "step {skipped} not drawn");
        let mut wrong = scene.clone();
        let tests = wrong.steps[skipped].tests.as_mut().expect("tested");
        tests.depth_write = false;
        assert_ne!(by_rules(&wrong).colour, right, "depth {skipped} not kept");
        let mut wrong = scene.clone();
        let tests = wrong.steps[skipped].tests.as_mut().expect("tested");
        tests.stencil = None;
        assert_ne!(by_rules(&wrong).colour, right, "stencil {skipped} not kept");
    }
}

#[test]
fn an_offset_by_how_steep_a_depth_is_misread_is_told() {
    let scene = scene("the picture of sloped offsets");
    let right = by_rules(&scene).colour;
    let offset = |by: &dyn Fn(f64) -> f64| {
        misreading(&scene, |step| {
            if let Some(bias) = &mut step.rasterization.depth_bias {
                bias.slope = by(bias.slope);
            }
        })
        .colour
    };
    for times in [0.0, 0.5, 2.0, -1.0] {
        assert_ne!(offset(&|slope| slope * times), right, "{times} times");
    }
    assert_ne!(offset(&f64::abs), right, "none nearer");
    let bounded = |by: &dyn Fn(f64) -> f64| {
        misreading(&scene, |step| {
            if let Some(bias) = &mut step.rasterization.depth_bias {
                bias.clamp = by(bias.clamp);
            }
        })
        .colour
    };
    for times in [0.0, 0.5, 2.0, -1.0] {
        assert_ne!(bounded(&|most| most * times), right, "bound {times} times");
    }
    assert_ne!(bounded(&f64::abs), right, "every bound the most");
    // Within half of the least step it shows.
    for times in [0.97, 1.03] {
        assert_eq!(offset(&|slope| slope * times), right, "{times} times");
    }
}
