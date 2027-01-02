//! What `tairix_spirv::write` says a program does, run: each operation of the language held
//! to Rust's own over the same numbers, on the software device.

use tairix_gpu::testing::compute::SoftwareGpu;
use tairix_spirv::write::{Code, Real, Shader, Word, V4};
use tairix_spirv::{block, BuildError, SpecValue};

/// Pairs of vectors: signs, wholes, parts of one and what lies far from it.
const GIVEN: [[[f32; 4]; 2]; 4] = [
    [[1.5, -2.25, 0.0, 7.0], [0.5, 4.0, -3.0, 2.0]],
    [[-0.75, 100.5, 3.0, -8.0], [2.5, -1.0, 0.125, 5.0]],
    [[0.3, 0.6, 0.9, 1.2], [1.0, 2.0, 3.0, 4.0]],
    [[12.0, -0.001, 64.0, 0.25], [-7.0, 9.0, 16.0, 0.75]],
];

/// What `body` makes of each pair of [`GIVEN`], an invocation each.
fn made(body: impl for<'c> Fn(Code<'c>, V4<'c>, V4<'c>) -> V4<'c>) -> Vec<[f32; 4]> {
    let mut stage = Shader::compute([1; 3]);
    let invocation = stage.invocation();
    let out = stage.list::<Real, 4>(0, true);
    let given = stage.list::<Real, 4>(1, false);
    let module = stage.main(|s| {
        let at = s.read(invocation).x();
        let (one, other) = (s.get(given, at * 2), s.get(given, at * 2 + 1));
        s.set(out, at, body(s, one, other));
    });
    let words: Vec<u32> = GIVEN
        .as_flattened()
        .as_flattened()
        .iter()
        .map(|one| one.to_bits())
        .collect();
    let empty = [0; 4 * GIVEN.len()];
    let gpu = SoftwareGpu::new(16).expect("a software device");
    let count = u32::try_from(GIVEN.len()).expect("few");
    let ran = gpu.run(
        module.expect("written"),
        &[],
        &[&empty, &words],
        [count, 1, 1],
    );
    let ran = ran.expect("ran");
    let four = ran[0].as_chunks::<4>().0.iter();
    four.map(|four| four.map(f32::from_bits)).collect()
}

/// That `body` makes of each pair what `wanted` does, near enough for a function a device may
/// work out as it likes.
fn holds(
    name: &str,
    body: impl for<'c> Fn(Code<'c>, V4<'c>, V4<'c>) -> V4<'c>,
    wanted: impl Fn([f32; 4], [f32; 4]) -> [f32; 4],
) {
    for (made, [one, other]) in made(body).into_iter().zip(GIVEN) {
        for (made, wanted) in made.into_iter().zip(wanted(one, other)) {
            let apart = (made - wanted).abs();
            assert!(
                apart <= 2e-5 * wanted.abs().max(1.0),
                "{name} of {one:?} and {other:?}: {made} {wanted}"
            );
        }
    }
}

fn each(one: [f32; 4], other: [f32; 4], of: impl Fn(f32, f32) -> f32) -> [f32; 4] {
    core::array::from_fn(|at| of(one[at], other[at]))
}

/// The smoothstep of `t`, held to one.
fn eased(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[test]
fn arithmetic_is_rust_s() {
    holds("sum", |_, a, b| a + b, |a, b| each(a, b, |a, b| a + b));
    holds(
        "difference",
        |_, a, b| a - b,
        |a, b| each(a, b, |a, b| a - b),
    );
    holds("product", |_, a, b| a * b, |a, b| each(a, b, |a, b| a * b));
    holds("quotient", |_, a, b| a / b, |a, b| each(a, b, |a, b| a / b));
    holds("negation", |_, a, _| -a, |a, _| a.map(|a| -a));
    // One number stands for each of them, on either side.
    holds(
        "by one",
        |_, a, _| (a * 3.0 + 1.0) - 0.5,
        |a, _| a.map(|a| a * 3.0 + 0.5),
    );
    holds(
        "of one",
        |_, _, b| 2.0 - 6.0 / b,
        |_, b| b.map(|b| 2.0 - 6.0 / b),
    );
    holds(
        "by another",
        |_, a, b| a * b.x(),
        |a, b| a.map(|a| a * b[0]),
    );
    holds(
        "what is added to",
        |_, mut a, b| {
            a += b;
            a *= b;
            a -= b;
            a
        },
        |a, b| each(a, b, |a, b| (a + b) * b - b),
    );
}

#[test]
fn functions_are_rust_s() {
    holds("floor", |_, a, _| a.floor(), |a, _| a.map(f32::floor));
    holds(
        "fraction",
        |_, a, _| a.fract(),
        |a, _| a.map(|a| a - a.floor()),
    );
    holds("size", |_, a, _| a.abs(), |a, _| a.map(f32::abs));
    holds(
        "root",
        |_, a, _| a.abs().root(),
        |a, _| a.map(|a| a.abs().sqrt()),
    );
    holds(
        "one over a root",
        |_, _, b| b.abs().inverse_root(),
        |_, b| b.map(|b| 1.0 / b.abs().sqrt()),
    );
    holds(
        "sine",
        |_, a, _| (a * 0.1).sin(),
        |a, _| a.map(|a| (a * 0.1).sin()),
    );
    holds(
        "cosine",
        |_, a, _| (a * 0.1).cos(),
        |a, _| a.map(|a| (a * 0.1).cos()),
    );
    holds("two to it", |_, _, b| b.exp2(), |_, b| b.map(f32::exp2));
    holds(
        "e to it",
        |_, _, b| (b * 0.2).exp(),
        |_, b| b.map(|b| (b * 0.2).exp()),
    );
    holds(
        "doublings",
        |_, _, b| b.abs().log2(),
        |_, b| b.map(|b| b.abs().log2()),
    );
    holds("least", |_, a, b| a.min(b), |a, b| each(a, b, f32::min));
    holds(
        "most",
        |_, a, b| a.max(0.5).max(b),
        |a, b| each(a, b, |a, b| a.max(0.5).max(b)),
    );
    holds(
        "power",
        |_, a, b| a.abs().max(0.1).power(b * 0.25),
        |a, b| each(a, b, |a, b| a.abs().max(0.1).powf(b * 0.25)),
    );
    holds(
        "clamped",
        |_, a, _| a.clamp(-1.0, 2.0),
        |a, _| a.map(|a| a.clamp(-1.0, 2.0)),
    );
    holds(
        "held",
        |_, a, _| a.held(),
        |a, _| a.map(|a| a.clamp(0.0, 1.0)),
    );
    holds(
        "mixed",
        |_, a, b| a.mix(b, 0.25),
        |a, b| each(a, b, |a, b| a + (b - a) * 0.25),
    );
    holds(
        "eased",
        |_, a, _| a.eased(-1.0, 3.0),
        |a, _| a.map(|a| eased((a + 1.0) / 4.0)),
    );
}

#[test]
fn vectors_measure_as_they_should() {
    let dot = |a: [f32; 4], b: [f32; 4]| a.iter().zip(b).map(|(a, b)| a * b).sum::<f32>();
    holds(
        "dot",
        |s, a, b| s.reals([1.0; 4]) * a.dot(b),
        move |a, b| [dot(a, b); 4],
    );
    holds(
        "length",
        |s, a, _| s.reals([1.0; 4]) * a.length(),
        move |a, _| [dot(a, a).sqrt(); 4],
    );
    holds(
        "unit",
        |_, a, _| a.xyz().unit().with(0.0),
        |[x, y, z, _], _| {
            let long = (x * x + y * y + z * z).sqrt();
            [x / long, y / long, z / long, 0.0]
        },
    );
    holds(
        "cross",
        |_, a, b| a.xyz().cross(b.xyz()).with(1.0),
        |a, b| {
            [
                a[1] * b[2] - a[2] * b[1],
                a[2] * b[0] - a[0] * b[2],
                a[0] * b[1] - a[1] * b[0],
                1.0,
            ]
        },
    );
    holds(
        "thrown back",
        |_, a, b| a.xyz().reflected(b.xyz().unit()).with(0.0),
        |a, b| {
            let long = (b[0] * b[0] + b[1] * b[1] + b[2] * b[2]).sqrt();
            let b = [b[0] / long, b[1] / long, b[2] / long];
            let along = 2.0 * (a[0] * b[0] + a[1] * b[1] + a[2] * b[2]);
            [
                a[0] - along * b[0],
                a[1] - along * b[1],
                a[2] - along * b[2],
                0.0,
            ]
        },
    );
}

#[test]
fn parts_are_picked_and_put_together() {
    holds(
        "turned about",
        |_, a, _| a.zw().with_pair(a.xy()),
        |[x, y, z, w], _| [z, w, x, y],
    );
    holds(
        "one at a time",
        |s, a, b| s.vec3(a.w(), b.x(), 9.0).with(a.y()),
        |a, b| [a[3], b[0], 9.0, a[1]],
    );
    holds(
        "three",
        |s, a, _| {
            let three = a.xyz();
            s.vec2(three.xz().y(), three.xy().y()).with_pair(three.xz())
        },
        |[x, y, z, _], _| [z, y, x, z],
    );
}

#[test]
fn a_choice_takes_its_side() {
    holds(
        "either",
        |s, a, b| {
            let more = a.x().above(b.x());
            let both = more.and(a.y().below(0.0));
            let any = more.or(!a.y().below(0.0));
            s.vec2(more.either(1.0, 2.0), both.either(a.z(), b.z()))
                .with_pair(any.pick(a.xy(), b.xy()))
        },
        |a, b| {
            let (more, low) = (a[0] > b[0], a[1] < 0.0);
            let side = if more || !low { a } else { b };
            [
                if more { 1.0 } else { 2.0 },
                if more && low { a[2] } else { b[2] },
                side[0],
                side[1],
            ]
        },
    );
    holds(
        "what is left where it does not hold",
        |_, a, b| a.or_where_not(a.x().above(0.0), b),
        |a, b| if a[0] > 0.0 { a } else { b },
    );
    holds(
        "when",
        |s, a, b| {
            let held = s.var(a);
            s.when(b.x().above(0.0), || {
                held.set(held.get() * 2.0);
                s.when(b.y().above(0.0), || held.set(held.get() + 1.0));
            });
            held.get()
        },
        |a, b| {
            a.map(|a| match (b[0] > 0.0, b[1] > 0.0) {
                (false, _) => a,
                (true, false) => a * 2.0,
                (true, true) => a * 2.0 + 1.0,
            })
        },
    );
}

#[test]
fn a_loop_runs_once_for_each_number() {
    holds(
        "each",
        |s, a, b| {
            let sum = s.var(s.reals([0.0; 4]));
            s.each(s.word(5), |at| {
                sum.set(sum.get() + a * at.to_real());
                s.when(at.is(3), || sum.set(sum.get() + b));
            });
            s.each(s.word(0), |_| sum.set(s.reals([99.0; 4])));
            sum.get()
        },
        |a, b| each(a, b, |a, b| 10.0 * a + b),
    );
}

/// How many words each of those given is turned into.
const MADE: u32 = 13;

/// Whole numbers and words are told apart by their signs, and turned from one to another and
/// into singles and back.
#[test]
fn words_keep_their_bits_and_wholes_their_signs() {
    let mut stage = Shader::compute([1; 3]);
    let invocation = stage.invocation();
    let out = stage.list::<Word, 1>(0, true);
    let given = stage.list::<Word, 1>(1, false);
    let module = stage.main(|s| {
        let at = s.read(invocation).x();
        let word = s.get(given, at);
        let whole = word.as_whole();
        let real = whole.to_real() * 0.5;
        let made = [
            word + 3,
            word * word,
            word >> 4 ^ word << 3,
            (word & 0xff00) | 7,
            (whole >> 2).as_word(),
            (whole - 9).as_word(),
            whole.below(s.whole(0)).either(1.0, 0.0).to_word(),
            word.below(s.word(100)).either(1.0, 0.0).to_word(),
            word.field((8, 12)),
            word.signed_field((4, 9)).as_word(),
            real.to_whole().as_word(),
            s.vec2(0.5, real.clamp(-100.0, 100.0)).as_halves(),
            s.vec2(2.0, -0.25).as_halves().halves().y().abs().to_word()
                + word.as_real().above(1.0).either(1.0, 0.0).to_word(),
        ];
        for (place, made) in (0..MADE).zip(made) {
            s.set(out, at * MADE + place, made);
        }
    });
    let words = [0u32, 7, 0x1234_5678, 0xffff_fff0, 0x3fc0_0000];
    let empty = vec![0; words.len() * MADE as usize];
    let gpu = SoftwareGpu::new(16).expect("a software device");
    let count = u32::try_from(words.len()).expect("few");
    let ran = gpu.run(
        module.expect("written"),
        &[],
        &[&empty, &words],
        [count, 1, 1],
    );
    let ran = ran.expect("ran");
    for (made, word) in ran[0].chunks(MADE as usize).zip(words) {
        let whole = word.cast_signed();
        #[expect(
            clippy::cast_precision_loss,
            reason = "rounded as the device rounds it"
        )]
        let real = whole as f32 * 0.5;
        #[expect(clippy::cast_possible_truncation, reason = "within a whole's range")]
        let back = real as i32;
        let half = |x: f32| u32::from(tairix_util::mathf::to_half(x));
        let field = (word << 19).cast_signed() >> 23;
        let wanted = [
            word.wrapping_add(3),
            word.wrapping_mul(word),
            (word >> 4) ^ (word << 3),
            (word & 0xff00) | 7,
            (whole >> 2).cast_unsigned(),
            whole.wrapping_sub(9).cast_unsigned(),
            u32::from(whole < 0),
            u32::from(word < 100),
            (word >> 8) & 0xfff,
            field.cast_unsigned(),
            back.cast_unsigned(),
            half(0.5) | half(real.clamp(-100.0, 100.0)) << 16,
            u32::from(f32::from_bits(word) > 1.0),
        ];
        assert_eq!(made, wanted, "{word:#x}");
    }
}

block! {
    /// What a stage is told.
    struct Told, ToldView {
        /// Two words, either side of nought.
        wholes: [i32; 2],
        /// One.
        one: f32,
        /// Three together.
        three: [f32; 3],
        /// Two pairs.
        pairs: [[f32; 2]; 2],
        /// A word of bits.
        bits: u32,
    }
}

/// A block's fields are read by name as Rust laid them.
#[test]
fn a_block_s_fields_are_read_as_they_were_laid() {
    let told = Told {
        wholes: [-7, 1 << 24 | 1],
        one: 1.25,
        three: [2.0, 3.0, 4.0],
        pairs: [[5.0, 6.0], [7.0, 8.0]],
        bits: 0x89ab_cdef,
    };
    let bytes = told.bytes();
    assert_eq!((bytes.len(), Told::BYTES), (44, 44));
    let words: Vec<u32> = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&four| u32::from_le_bytes(four))
        .collect();
    let mut stage = Shader::compute([1; 3]).pushed::<Told>();
    let out = stage.list::<Real, 4>(0, true);
    let more = stage.list::<Word, 1>(1, true);
    let module = stage.main(|s| {
        let told = s.pushed::<Told>();
        let [near, far] = told.pairs();
        s.set(out, s.word(0), told.three().with(told.one()));
        s.set(out, s.word(1), near.with_pair(far));
        // A signed word's sign is carried down with it, and an unsigned one's top bit is not.
        s.set(more, s.word(0), (told.wholes().x() >> 1).as_word());
        s.set(more, s.word(1), told.wholes().y().as_word());
        s.set(more, s.word(2), told.bits() >> 4);
    });
    let gpu = SoftwareGpu::new(16).expect("a software device");
    let empty: [&[u32]; 2] = [&[0; 8], &[0; 3]];
    let ran = gpu
        .run(module.expect("written"), &words, &empty, [1; 3])
        .expect("ran");
    let held: Vec<f32> = ran[0].iter().map(|&word| f32::from_bits(word)).collect();
    assert_eq!(held, [2.0, 3.0, 4.0, 1.25, 5.0, 6.0, 7.0, 8.0]);
    assert_eq!(ran[1], [(-4i32).cast_unsigned(), 1 << 24 | 1, 0x089a_bcde]);
}

block! {
    /// What begins as another is, and holds its `three` elsewhere.
    struct Other, OtherView {
        /// Three together, where the other's wholes and one are.
        three: [f32; 3],
        /// One.
        one: f32,
    }
}

/// What a body does that its stage never declared is refused, whatever it goes on to do: a
/// block read where none is pushed, or another is.
#[test]
fn what_was_never_declared_is_refused() {
    for stage in [
        Shader::compute([1; 3]),
        Shader::compute([1; 3]).pushed::<Other>(),
    ] {
        let mut stage = stage;
        let out = stage.list::<Real, 4>(0, true);
        let refused = stage.main(|s| {
            let told = s.pushed::<Told>();
            s.set(out, s.word(0), told.three().with(told.one()));
        });
        assert_eq!(refused.err(), Some(BuildError::Unpushed));
    }
    let mut stage = Shader::compute([1; 3]).pushed::<Other>();
    let out = stage.list::<Real, 4>(0, true);
    let taken = stage.main(|s| {
        let told = s.pushed::<Other>();
        s.set(out, s.word(0), told.three().with(told.one()));
    });
    assert!(taken.is_ok(), "{:?}", taken.err());
}

/// A switch is off until a pipeline is made with it on.
#[test]
fn a_switch_is_off_until_it_is_turned_on() {
    let mut stage = Shader::compute([1; 3]);
    let on = stage.switch(3);
    let out = stage.list::<Word, 1>(0, true);
    let module = stage.main(|s| {
        let value = s.var(s.word(5));
        s.when(s.on(on), || value.set(s.word(9)));
        s.set(out, s.word(0), value.get());
    });
    let module = module.expect("written");
    let given = |id, bits| module.specialize(&[SpecValue { id, bits }]).is_ok();
    assert!(
        given(3, 1) && !given(4, 1),
        "it is numbered as it was asked"
    );
    let gpu = SoftwareGpu::new(16).expect("a software device");
    let ran = gpu.run(module, &[], &[&[0]], [1; 3]).expect("ran");
    assert_eq!(ran[0], [5]);
}
