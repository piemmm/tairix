use alloc::vec;
use alloc::vec::Vec;

use tairix_fuzzseed::Prng;
use tairix_gpu::addressing::wrap;
use tairix_gpu::{
    AddressMode, Aspects, BorderColor, CompareOp, Extent3d, Filter, Format, ImageDesc,
    ImageDimension, ImageRange, ImageUsage, ImageViewDesc, SamplerDesc, ViewDimension,
};
use tairix_util::mathf;

use super::super::UNGIVEN;
use super::{issue, Coordinate, Issue, Lanes, Pending, Written, N};
use crate::admit::tests::{end, mov, program, rf, sig, test};
use crate::layout::{ImageLayout, Shape};
use crate::model::{run, Fault, Memory, Reach, Supply};
use crate::program::{RecordKind, Threads, Uniform};
use crate::qpu::{
    AddOp, Alu, Cond, CondField, Dest, Flags, Input, Instruction, Magic, MulOp, Mux, Pack, ReadB,
    Signals, Slot, SmallImm,
};
use crate::texture::{texel_bytes, SamplerState, TextureState, Uif};

/// Where a test's texture state, sampler state and image lie.
const STATE: u32 = 0x100;
const SAMPLER: u32 = 0x200;
const IMAGE: u32 = 0x1000;

const PER_PIXEL: u32 = 1 << 2;
const WORDS32: u32 = 1;
const UNNORMALIZED: u32 = 1 << 1;
const P1_SAMPLED: u32 = SAMPLER | PER_PIXEL | WORDS32;
const P1_FETCHED: u32 = PER_PIXEL | WORDS32;
/// A sample made for whole quads.
const P1_QUADS: u32 = SAMPLER | WORDS32;
const AUTOLOD_OFF: u32 = 1 << 1;
const GATHER: u32 = 1 << 7;
const QUERY: u32 = 1 << 24;

fn p0(returned: u32) -> u32 {
    STATE | returned
}

fn p2(bits: u32) -> u32 {
    15 << 20 | bits
}

fn gathering(component: u32) -> u32 {
    p2(GATHER | component << 5 | AUTOLOD_OFF)
}

fn offsetting([s, t, r]: [i32; 3]) -> u32 {
    p2(((s & 0xf) << 8 | (t & 0xf) << 12 | (r & 0xf) << 16).cast_unsigned())
}

fn f(x: f32) -> u32 {
    x.to_bits()
}

fn splat(word: u32) -> Lanes {
    [word; N]
}

fn lanes(word: impl FnMut(usize) -> u32) -> Lanes {
    core::array::from_fn(word)
}

/// A lane, count or index as a word.
fn index(n: usize) -> u32 {
    u32::try_from(n).expect("small")
}

/// A small whole number as a single, exactly.
fn float(n: u32) -> f32 {
    f32::from(u16::try_from(n).expect("small"))
}

/// A number below `n`.
fn below(rng: &mut Prng, n: u32) -> u32 {
    index(rng.below(n as usize))
}

fn every(values: Lanes) -> Written {
    Written {
        values,
        lanes: [true; N],
    }
}

fn desc(
    format: Format,
    dimension: ImageDimension,
    [width, height, depth]: [u32; 3],
    levels: u32,
    layers: u32,
) -> ImageDesc {
    ImageDesc {
        dimension,
        format,
        extent: Extent3d {
            width,
            height,
            depth,
        },
        mip_levels: levels,
        array_layers: layers,
        samples: 1,
        usage: ImageUsage::SAMPLED.with(ImageUsage::STORAGE),
    }
}

fn whole(desc: &ImageDesc) -> ImageRange {
    ImageRange {
        aspects: desc.format.aspects(),
        base_level: 0,
        levels: desc.mip_levels,
        base_layer: 0,
        layers: desc.array_layers,
    }
}

fn put_words(memory: &mut Memory, address: u32, words: &[u32]) {
    for (k, &word) in (0u32..).zip(words) {
        memory.store(address + 4 * k, word).expect("in memory");
    }
}

/// An image placed in memory, its texels where the driver lays them.
struct Placed {
    memory: Memory,
    desc: ImageDesc,
    layout: ImageLayout,
}

impl Placed {
    fn new(desc: ImageDesc) -> Self {
        let layout = ImageLayout::new(Shape {
            texel: texel_bytes(desc.format).expect("a texel"),
            dimension: desc.dimension,
            extent: desc.extent,
            levels: desc.mip_levels,
            layers: desc.array_layers,
            multisampled: desc.samples == 4,
        })
        .expect("laid out");
        let bytes = u64::from(IMAGE) + layout.size();
        let words = usize::try_from(bytes.div_ceil(4)).expect("small");
        Self {
            memory: Memory {
                words: vec![0; words],
            },
            desc,
            layout,
        }
    }

    fn texel_size(&self) -> u32 {
        texel_bytes(self.desc.format).expect("a texel").get()
    }

    /// The texel at `at` of `level` of `layer` set to `raw`'s low bytes.
    fn set(&mut self, level: u32, layer: u32, at: [u32; 3], raw: &[u32]) {
        let offset = self.layout.texel_offset(level, layer, at).expect("a texel");
        let address = IMAGE + u32::try_from(offset).expect("small");
        let size = self.texel_size();
        if size >= 4 {
            put_words(&mut self.memory, address, &raw[..(size / 4) as usize]);
            return;
        }
        let shift = (address & 3) * 8;
        let mask = ((1u32 << (size * 8)) - 1) << shift;
        let word = self.memory.load(address & !3).expect("in memory");
        let word = (word & !mask) | ((raw[0] << shift) & mask);
        self.memory.store(address & !3, word).expect("in memory");
    }

    /// Every texel of every level and layer set to what `value` gives it.
    fn fill(&mut self, mut value: impl FnMut(u32, u32, [u32; 3]) -> [u32; 4]) {
        for level in 0..self.desc.mip_levels {
            let laid = self.layout.levels()[level as usize];
            for layer in 0..self.desc.array_layers {
                for z in 0..laid.depth {
                    for y in 0..laid.height {
                        for x in 0..laid.width {
                            let raw = value(level, layer, [x, y, z]);
                            self.set(level, layer, [x, y, z], &raw);
                        }
                    }
                }
            }
        }
    }

    /// The view `range` of `dimension`, a texel access's where `texels`,
    /// stated at [`STATE`].
    fn view(
        &mut self,
        dimension: ViewDimension,
        range: ImageRange,
        kind: RecordKind,
    ) -> TextureState {
        let view = ImageViewDesc {
            format: self.desc.format,
            dimension,
            range,
        };
        let state =
            TextureState::of_view((&self.layout, IMAGE), &self.desc, &view, kind).expect("a state");
        self.state(&state);
        state
    }

    fn state(&mut self, state: &TextureState) {
        put_words(&mut self.memory, STATE, &state.pack().expect("packs"));
    }

    fn sampler(&mut self, desc: &SamplerDesc) {
        let words = SamplerState::of(desc).pack().expect("packs");
        put_words(&mut self.memory, SAMPLER, &words);
    }
}

/// A lookup's configuration words, coordinate registers and data.
#[derive(Clone, Default)]
struct Call {
    config: Vec<u32>,
    coordinates: Vec<(Coordinate, Lanes)>,
    data: Vec<Lanes>,
}

impl Call {
    fn new(config: &[u32]) -> Self {
        Self {
            config: config.to_vec(),
            ..Self::default()
        }
    }

    fn with(mut self, register: Coordinate, values: Lanes) -> Self {
        self.coordinates.push((register, values));
        self
    }

    fn datum(mut self, values: Lanes) -> Self {
        self.data.push(values);
        self
    }

    fn pending(&self) -> Pending {
        let mut pending = Pending::default();
        for &word in &self.config {
            pending.configure(word).expect("room");
        }
        for &(register, values) in &self.coordinates {
            pending.write(register, every(values)).expect("once");
        }
        for &values in &self.data {
            pending.datum(every(values)).expect("room");
        }
        pending
    }

    /// The lookup issued by `kind` of `s` on every lane: the words it
    /// returns.
    fn run(&self, memory: &mut Memory, kind: Issue, s: Lanes) -> Result<Vec<Lanes>, Fault> {
        issue(
            memory,
            &self.pending(),
            (kind, every(s)),
            (&[true; N], UNGIVEN),
            0,
        )
        .map(|w| w.to_vec())
    }
}

/// Lane `lane`'s four words of a lookup returning all four.
fn texel(words: &[Lanes], lane: usize) -> [u32; 4] {
    core::array::from_fn(|c| words[c][lane])
}

fn nearest(address: AddressMode) -> SamplerDesc {
    SamplerDesc {
        mag_filter: Filter::Nearest,
        min_filter: Filter::Nearest,
        mipmap_filter: Filter::Nearest,
        address: [address; 3],
        ..SamplerDesc::LINEAR
    }
}

/// A 2D image of `format` holding `texels` in raster order, viewed whole.
fn plane(format: Format, width: u32, height: u32, texels: &[u32]) -> Placed {
    let mut placed = Placed::new(desc(format, ImageDimension::D2, [width, height, 1], 1, 1));
    placed.fill(|_, _, [x, y, _]| [texels[(y * width + x) as usize], 0, 0, 0]);
    let range = whole(&placed.desc);
    placed.view(ViewDimension::D2, range, RecordKind::Sampled);
    placed
}

/// A fetch of the one texel of a 1×1 image.
fn first_texel(placed: &mut Placed) -> [u32; 4] {
    let words = Call::new(&[p0(0xf), P1_FETCHED])
        .with(Coordinate::T, splat(0))
        .run(&mut placed.memory, Issue::Fetch, splat(0))
        .expect("fetched");
    texel(&words, 0)
}

/// Each format's texel read back as its channels decode and its swizzle
/// places them: unorm and snorm as quotients, snorm's least held to minus
/// one, integers sign-extended, sRGB colour made linear, a missing channel
/// zero and a missing alpha one, a depth-stencil texel's depth in its high 24
/// bits and its stencil in its low byte.
#[test]
#[expect(clippy::too_many_lines, reason = "one case a format")]
fn each_format_reads_as_its_texels_decode() {
    let one = f(1.0);
    let cases: &[(Format, Aspects, &[u32], [u32; 4])] = &[
        (
            Format::R8Unorm,
            Aspects::COLOR,
            &[0x80],
            [f(128.0 / 255.0), 0, 0, one],
        ),
        (
            Format::R8Snorm,
            Aspects::COLOR,
            &[0x81],
            [f(-1.0), 0, 0, one],
        ),
        (
            Format::R8Snorm,
            Aspects::COLOR,
            &[0x80],
            [f(-1.0), 0, 0, one],
        ),
        (
            Format::R8Snorm,
            Aspects::COLOR,
            &[0x40],
            [f(64.0 / 127.0), 0, 0, one],
        ),
        (Format::R8Uint, Aspects::COLOR, &[0xfe], [0xfe, 0, 0, 1]),
        (
            Format::R8Sint,
            Aspects::COLOR,
            &[0xfe],
            [(-2i32).cast_unsigned(), 0, 0, 1],
        ),
        (
            Format::R16Float,
            Aspects::COLOR,
            &[0xc000],
            [f(-2.0), 0, 0, one],
        ),
        (
            Format::R16Unorm,
            Aspects::COLOR,
            &[0xffff],
            [one, 0, 0, one],
        ),
        (
            Format::R16Snorm,
            Aspects::COLOR,
            &[0x8000],
            [f(-1.0), 0, 0, one],
        ),
        (
            Format::Rg8Unorm,
            Aspects::COLOR,
            &[0xff00],
            [0, one, 0, one],
        ),
        (
            Format::Rgba8Unorm,
            Aspects::COLOR,
            &[0x40ff_0080],
            [f(128.0 / 255.0), 0, one, f(64.0 / 255.0)],
        ),
        (
            Format::Bgra8Unorm,
            Aspects::COLOR,
            &[0x4030_2010],
            [
                f(48.0 / 255.0),
                f(32.0 / 255.0),
                f(16.0 / 255.0),
                f(64.0 / 255.0),
            ],
        ),
        (
            Format::Rgb10A2Unorm,
            Aspects::COLOR,
            &[1023 | 512 << 10 | 3 << 30],
            [one, f(512.0 / 1023.0), 0, one],
        ),
        (
            Format::Rgb10A2Uint,
            Aspects::COLOR,
            &[1023 | 512 << 10 | 7 << 20 | 2 << 30],
            [1023, 512, 7, 2],
        ),
        (
            Format::Rg11B10Float,
            Aspects::COLOR,
            &[0x3c0 | 0x380 << 11 | 0x200 << 22],
            [one, f(0.5), f(2.0), one],
        ),
        (
            Format::Rgb9E5Float,
            Aspects::COLOR,
            &[256 | 128 << 9 | 64 << 18 | 16 << 27],
            [one, f(0.5), f(0.25), one],
        ),
        (
            Format::R32Uint,
            Aspects::COLOR,
            &[0xdead_beef],
            [0xdead_beef, 0, 0, 1],
        ),
        (
            Format::Rg32Float,
            Aspects::COLOR,
            &[f(1.5), f(-2.0)],
            [f(1.5), f(-2.0), 0, one],
        ),
        (
            Format::Rgba16Sint,
            Aspects::COLOR,
            &[0x8000_7fff, 0x0001_ffff],
            [32767, (-32768i32).cast_unsigned(), u32::MAX, 1],
        ),
        (
            Format::Rgba32Float,
            Aspects::COLOR,
            &[f(1.0), f(2.0), f(3.0), f(4.0)],
            [one, f(2.0), f(3.0), f(4.0)],
        ),
        (
            Format::Depth16Unorm,
            Aspects::DEPTH,
            &[0x8000],
            [f(32768.0 / 65535.0), 0, 0, one],
        ),
        (
            Format::Depth32Float,
            Aspects::DEPTH,
            &[f(0.375)],
            [f(0.375), 0, 0, one],
        ),
        (
            Format::Depth24PlusStencil8,
            Aspects::DEPTH,
            &[0x0080_0000 << 8 | 0xab],
            [f(0.5), 0, 0, one],
        ),
        (
            Format::Depth24PlusStencil8,
            Aspects::STENCIL,
            &[0x0080_0000 << 8 | 0xab],
            [0xab, 0, 0, 1],
        ),
    ];
    for &(format, aspects, raw, want) in cases {
        let mut placed = Placed::new(desc(format, ImageDimension::D2, [1, 1, 1], 1, 1));
        placed.set(0, 0, [0, 0, 0], raw);
        let range = ImageRange {
            aspects,
            ..whole(&placed.desc)
        };
        placed.view(ViewDimension::D2, range, RecordKind::Texels);
        assert_eq!(first_texel(&mut placed), want, "{format:?} {aspects:?}");
    }
    // sRGB colour is made linear, its alpha left as stored.
    let image = desc(Format::Rgba8UnormSrgb, ImageDimension::D2, [1, 1, 1], 1, 1);
    let mut placed = Placed::new(image);
    placed.set(0, 0, [0, 0, 0], &[0x8080_8080]);
    let range = whole(&placed.desc);
    placed.view(ViewDimension::D2, range, RecordKind::Texels);
    let read = first_texel(&mut placed).map(f32::from_bits);
    assert!((read[0] - 0.215_860_5).abs() < 1e-6, "{read:?}");
    assert_eq!(read[0].to_bits(), read[2].to_bits());
    assert_eq!(read[3].to_bits(), f(128.0 / 255.0));
}

/// The views whose texels the seeded fetches read: each image's dimension,
/// extent, levels and layers, and the view's dimension, levels and layers.
#[expect(clippy::type_complexity, reason = "a table of shapes")]
const SHAPES: &[(
    ImageDimension,
    [u32; 3],
    u32,
    u32,
    ViewDimension,
    [u32; 2],
    [u32; 2],
)] = &[
    (
        ImageDimension::D1,
        [300, 1, 1],
        4,
        3,
        ViewDimension::D1Array,
        [1, 3],
        [1, 2],
    ),
    (
        ImageDimension::D2,
        [5, 3, 1],
        2,
        1,
        ViewDimension::D2,
        [0, 2],
        [0, 1],
    ),
    (
        ImageDimension::D2,
        [40, 9, 1],
        3,
        4,
        ViewDimension::D2Array,
        [1, 2],
        [1, 3],
    ),
    (
        ImageDimension::D2,
        [300, 200, 1],
        5,
        2,
        ViewDimension::D2Array,
        [0, 5],
        [0, 2],
    ),
    (
        ImageDimension::D2,
        [512, 512, 1],
        3,
        1,
        ViewDimension::D2,
        [0, 3],
        [0, 1],
    ),
    (
        ImageDimension::D2,
        [16, 16, 1],
        1,
        12,
        ViewDimension::D2Array,
        [0, 1],
        [6, 6],
    ),
    (
        ImageDimension::D3,
        [33, 17, 9],
        4,
        1,
        ViewDimension::D3,
        [1, 3],
        [0, 1],
    ),
];

/// A texel's word, unique to its place.
fn marked(level: u32, layer: u32, [x, y, z]: [u32; 3]) -> u32 {
    tairix_mix::mix32(level << 28 ^ layer << 20 ^ z << 14 ^ y << 7 ^ x ^ 0x5bd1_e995)
}

/// A fetch reads each texel of a view where the driver lays it out, at
/// every level, layer and slice, every lane its own place.
#[test]
fn a_fetch_reads_each_texel_where_the_layout_lays_it() {
    let mut rng = Prng::new(0x7e57_f37c);
    for &(dimension, extent, levels, layers, view, [base_level, seen], [base_layer, held]) in SHAPES
    {
        for format in [Format::R8Uint, Format::R32Uint, Format::Rgba32Uint] {
            let mut placed = Placed::new(desc(format, dimension, extent, levels, layers));
            placed.fill(|level, layer, at| {
                let word = marked(level, layer, at);
                [word, !word, word.rotate_left(7), word ^ 0xffff]
            });
            let range = ImageRange {
                aspects: Aspects::COLOR,
                base_level,
                levels: seen,
                base_layer,
                layers: held,
            };
            placed.view(view, range, RecordKind::Texels);
            for _ in 0..32 {
                let sites: [[u32; 5]; N] = core::array::from_fn(|_| {
                    let level = base_level + below(&mut rng, seen);
                    let laid = placed.layout.levels()[level as usize];
                    [
                        below(&mut rng, laid.width),
                        below(&mut rng, laid.height),
                        below(&mut rng, laid.depth),
                        below(&mut rng, held),
                        level,
                    ]
                });
                let take = |k: usize| lanes(|lane| sites[lane][k]);
                let past = lanes(|lane| sites[lane][4] - base_level);
                let call = Call::new(&[p0(0xf), P1_FETCHED]).with(Coordinate::B, past);
                let call = match view {
                    ViewDimension::D1Array => call.with(Coordinate::I, take(3)),
                    ViewDimension::D2 => call.with(Coordinate::T, take(1)),
                    ViewDimension::D2Array => call
                        .with(Coordinate::T, take(1))
                        .with(Coordinate::I, take(3)),
                    _ => call
                        .with(Coordinate::T, take(1))
                        .with(Coordinate::R, take(2)),
                };
                let words = call
                    .run(&mut placed.memory, Issue::Fetch, take(0))
                    .unwrap_or_else(|fault| panic!("{fault:?} for {format:?} {extent:?}"));
                for (lane, &[x, y, z, layer, level]) in sites.iter().enumerate() {
                    let word = marked(level, base_layer + layer, [x, y, z]);
                    let want = match format {
                        Format::R8Uint => [word & 0xff, 0, 0, 1],
                        Format::R32Uint => [word, 0, 0, 1],
                        _ => [word, !word, word.rotate_left(7), word ^ 0xffff],
                    };
                    assert_eq!(
                        texel(&words, lane),
                        want,
                        "{format:?} {extent:?} lane {lane}"
                    );
                }
            }
        }
    }
}

/// A four-sample image is fetched at twice its size, its first level UIF
/// however small.
#[test]
fn a_four_sample_image_is_fetched_at_its_doubled_size() {
    let mut image = desc(Format::R32Uint, ImageDimension::D2, [3, 2, 1], 1, 2);
    image.samples = 4;
    image.usage = ImageUsage::SAMPLED;
    let mut placed = Placed::new(image);
    placed.fill(|level, layer, at| [marked(level, layer, at), 0, 0, 0]);
    let range = whole(&placed.desc);
    let state = placed.view(ViewDimension::D2Array, range, RecordKind::Texels);
    assert_eq!((state.width, state.height), (6, 4));
    assert!(state.uif.is_some());
    let x = lanes(|lane| index(lane % 6));
    let y = lanes(|lane| index(lane / 6 % 4));
    let layer = lanes(|lane| index(lane % 2));
    let words = Call::new(&[p0(1), P1_FETCHED])
        .with(Coordinate::T, y)
        .with(Coordinate::I, layer)
        .run(&mut placed.memory, Issue::Fetch, x)
        .expect("fetched");
    for lane in 0..N {
        assert_eq!(
            words[0][lane],
            marked(0, layer[lane], [x[lane], y[lane], 0])
        );
    }
}

/// A lookup returns each channel as the half its single rounds to, two a word,
/// and only the words it is asked for: of an integer, whose channels are no
/// singles, none.
#[test]
fn a_lookup_returns_its_channels_as_halves_two_a_word() {
    let texels: Vec<u32> = (0..16u32).map(|k| k.wrapping_mul(0x9e37_79b9)).collect();
    let mut placed = plane(Format::Rgba8Unorm, 4, 4, &texels);
    let (s, t) = (lanes(|lane| index(lane % 4)), lanes(|lane| index(lane / 4)));
    let mut fetched = |returned, second| {
        Call::new(&[p0(returned), second])
            .with(Coordinate::T, t)
            .run(&mut placed.memory, Issue::Fetch, s)
    };
    let singles = fetched(0xf, P1_FETCHED).expect("fetched");
    let half = |channel: usize, lane: usize| {
        u32::from(mathf::to_half(f32::from_bits(singles[channel][lane])))
    };
    for (returned, pairs) in [(0b11, &[0, 1][..]), (0b01, &[0]), (0b10, &[1])] {
        let words = fetched(returned, PER_PIXEL).expect("fetched");
        assert_eq!(words.len(), pairs.len());
        for (word, &pair) in words.iter().zip(pairs) {
            for (lane, &held) in word.iter().enumerate() {
                let two = half(2 * pair, lane) | half(2 * pair + 1, lane) << 16;
                assert_eq!(held, two, "lane {lane} of {returned:b}");
            }
        }
    }
    let mut integer = plane(Format::R32Uint, 1, 1, &[7]);
    let call = Call::new(&[p0(1), PER_PIXEL]).with(Coordinate::T, splat(0));
    assert_eq!(
        call.run(&mut integer.memory, Issue::Fetch, splat(0)),
        Err(Fault::Texel(0))
    );
}

/// A texel buffer's row is fetched past the width field, its height field
/// holding the high bits; a sample, which reads the width field alone, finds
/// no row so wide.
#[test]
fn a_texel_buffer_is_fetched_past_its_width_field() {
    let elements = 20_000;
    let state = TextureState::of_texels(IMAGE, elements, (Format::R8Uint, Aspects::COLOR))
        .expect("a state");
    assert_ne!(state.height, 0);
    let bytes = (IMAGE + elements).next_multiple_of(64);
    let mut memory = Memory {
        words: vec![0; (bytes / 4) as usize],
    };
    put_words(&mut memory, STATE, &state.pack().expect("packs"));
    let last = elements - 1;
    let word = IMAGE + (last & !3);
    memory
        .store(word, 0x5a << ((last & 3) * 8))
        .expect("in memory");
    let words = Call::new(&[p0(1), P1_FETCHED])
        .run(&mut memory, Issue::Fetch, splat(last))
        .expect("fetched");
    assert_eq!(words[0][0], 0x5a);
    let past = Call::new(&[p0(1), P1_FETCHED]).run(&mut memory, Issue::Fetch, splat(elements));
    assert_eq!(past, Err(Fault::Texel(0)));
    put_words(
        &mut memory,
        SAMPLER,
        &SamplerState::of(&SamplerDesc::LINEAR)
            .pack()
            .expect("packs"),
    );
    let sampled = Call::new(&[p0(1), P1_SAMPLED])
        .with(Coordinate::B, splat(f(0.0)))
        .run(&mut memory, Issue::Level, splat(f(0.5)));
    assert_eq!(sampled, Err(Fault::Texel(0)));
}

/// A texel written takes its own bytes from the data words and leaves every
/// other byte as it was, however small the texel.
#[test]
fn a_texel_written_takes_its_bytes_and_no_others() {
    for format in [
        Format::R8Uint,
        Format::R16Uint,
        Format::R32Uint,
        Format::Rg32Uint,
        Format::Rgba32Uint,
    ] {
        for extent in [[8, 8, 1], [200, 70, 1]] {
            let image = desc(format, ImageDimension::D2, extent, 1, 1);
            let mut written = Placed::new(image);
            let mut expected = Placed::new(image);
            written.fill(|_, _, _| [0xa5a5_a5a5; 4]);
            expected.fill(|_, _, _| [0xa5a5_a5a5; 4]);
            let range = whole(&image);
            let state = written.view(ViewDimension::D2, range, RecordKind::Texels);
            expected.state(&state);
            let words = written.texel_size().div_ceil(4);
            let [width, height, _] = extent;
            let places: Vec<[u32; 2]> = (0..height)
                .flat_map(|y| (0..width).map(move |x| [x, y]))
                .step_by(7)
                .collect();
            for chunk in places.chunks(N) {
                let x = lanes(|l| chunk.get(l).map_or(0, |p| p[0]));
                let y = lanes(|l| chunk.get(l).map_or(0, |p| p[1]));
                let mut call = Call::new(&[p0(0)]).with(Coordinate::T, y);
                for word in 0..words {
                    call = call.datum(lanes(|l| marked(9, word, [x[l], y[l], 0])));
                }
                let s = Written {
                    values: x,
                    lanes: core::array::from_fn(|l| l < chunk.len()),
                };
                let pending = call.pending();
                let returned = issue(
                    &mut written.memory,
                    &pending,
                    (Issue::Fetch, s),
                    (&[true; N], UNGIVEN),
                    0,
                )
                .expect("written");
                assert!(returned.is_empty());
                for &[px, py] in chunk {
                    let raw: Vec<u32> = (0..words).map(|w| marked(9, w, [px, py, 0])).collect();
                    expected.set(0, 0, [px, py, 0], &raw);
                }
            }
            assert!(
                written.memory.words == expected.memory.words,
                "{format:?} {extent:?}"
            );
        }
    }
}

/// A lane the issuing write leaves out, or one covering nothing — nor any
/// lane of its quad, where the configuration asks for whole quads — neither
/// reads nor writes: what it returns is nothing a program could mean.
#[test]
fn only_the_lanes_issuing_a_lookup_run_it() {
    let texels: [u32; 16] = core::array::from_fn(|x| 100 + index(x));
    let mut placed = plane(Format::R32Uint, 16, 1, &texels);
    let x = lanes(index);
    let issued: [bool; N] = core::array::from_fn(|lane| lane % 2 == 0);
    // The last quad covers nothing.
    let msf: [bool; N] = core::array::from_fn(|lane| lane % 3 != 0 && lane < 12);
    let fetched = |placed: &mut Placed, p1: u32| {
        let pending = Call::new(&[p0(1), p1])
            .with(Coordinate::T, splat(0))
            .pending();
        let s = Written {
            values: x,
            lanes: issued,
        };
        issue(
            &mut placed.memory,
            &pending,
            (Issue::Fetch, s),
            (&msf, UNGIVEN),
            0,
        )
        .expect("fetched")[0]
    };
    let masked = fetched(&mut placed, P1_FETCHED);
    let unmasked = fetched(&mut placed, WORDS32);
    for lane in 0..N {
        let held = 100 + index(lane);
        let answered = |ran: bool| if ran { held } else { UNGIVEN };
        assert_eq!(
            masked[lane],
            answered(issued[lane] && msf[lane]),
            "lane {lane}"
        );
        assert_eq!(
            unmasked[lane],
            answered(issued[lane] && lane < 12),
            "lane {lane}"
        );
    }
    let pending = Call::new(&[p0(0), PER_PIXEL])
        .with(Coordinate::T, splat(0))
        .datum(splat(7))
        .pending();
    let s = Written {
        values: x,
        lanes: issued,
    };
    issue(
        &mut placed.memory,
        &pending,
        (Issue::Fetch, s),
        (&msf, UNGIVEN),
        0,
    )
    .expect("written");
    let read = fetched(&mut placed, WORDS32);
    for lane in (0..12).filter(|&lane| issued[lane]) {
        let kept = if msf[lane] { 7 } else { 100 + index(lane) };
        assert_eq!(read[lane], kept, "lane {lane}");
    }
}

/// A nearest sample reads the texel its coordinate falls in, wrapped as the
/// sampler's mode says, or the border painted in the channels the texel
/// holds and swizzled as a texel is.
#[test]
fn a_nearest_sample_reads_the_texel_its_coordinate_wraps_to() {
    let texels = [10.0f32, 20.0, 30.0, 40.0];
    let mut placed = Placed::new(desc(Format::R32Float, ImageDimension::D1, [4, 1, 1], 1, 1));
    placed.fill(|_, _, [x, ..]| [f(texels[x as usize]), 0, 0, 0]);
    let range = whole(&placed.desc);
    placed.view(ViewDimension::D1, range, RecordKind::Sampled);
    // Texels -6 to 9, each lane's coordinate at its centre.
    let s = lanes(|lane| f((float(index(lane)) - 6.0 + 0.5) / 4.0));
    let table: [(AddressMode, [Option<usize>; 16]); 5] = [
        (
            AddressMode::Repeat,
            [2, 3, 0, 1, 2, 3, 0, 1, 2, 3, 0, 1, 2, 3, 0, 1].map(Some),
        ),
        (
            AddressMode::MirroredRepeat,
            [2, 3, 3, 2, 1, 0, 0, 1, 2, 3, 3, 2, 1, 0, 0, 1].map(Some),
        ),
        (
            AddressMode::ClampToEdge,
            [0, 0, 0, 0, 0, 0, 0, 1, 2, 3, 3, 3, 3, 3, 3, 3].map(Some),
        ),
        (
            AddressMode::MirrorClampToEdge,
            [3, 3, 3, 2, 1, 0, 0, 1, 2, 3, 3, 3, 3, 3, 3, 3].map(Some),
        ),
        (
            AddressMode::ClampToBorder,
            core::array::from_fn(|lane| lane.checked_sub(6).filter(|&x| x < 4)),
        ),
    ];
    for (address, want) in table {
        for (border, painted) in [
            (BorderColor::TransparentBlack, 0.0),
            (BorderColor::OpaqueWhite, 1.0),
        ] {
            placed.sampler(&SamplerDesc {
                border,
                ..nearest(address)
            });
            let words = Call::new(&[p0(0xf), P1_SAMPLED])
                .with(Coordinate::B, splat(f(0.0)))
                .run(&mut placed.memory, Issue::Level, s)
                .expect("sampled");
            for (lane, want) in want.iter().enumerate() {
                let red = want.map_or(painted, |x| texels[x]);
                assert_eq!(
                    texel(&words, lane),
                    [f(red), 0, 0, f(1.0)],
                    "{address:?} {border:?} lane {lane}"
                );
            }
        }
    }
    let mut ints = Placed::new(desc(Format::R8Uint, ImageDimension::D1, [4, 1, 1], 1, 1));
    let range = whole(&ints.desc);
    ints.view(ViewDimension::D1, range, RecordKind::Sampled);
    ints.sampler(&SamplerDesc {
        border: BorderColor::OpaqueWhite,
        ..nearest(AddressMode::ClampToBorder)
    });
    let words = Call::new(&[p0(0xf), P1_SAMPLED])
        .with(Coordinate::B, splat(f(0.0)))
        .run(&mut ints.memory, Issue::Level, splat(f(-1.0)))
        .expect("sampled");
    assert_eq!(
        texel(&words, 0),
        [1, 0, 0, 1],
        "an integer border is integer one"
    );
    // A border is swizzled as a texel is: two channels' white is yellow.
    let mut pair = Placed::new(desc(Format::Rg8Unorm, ImageDimension::D1, [4, 1, 1], 1, 1));
    let range = whole(&pair.desc);
    pair.view(ViewDimension::D1, range, RecordKind::Sampled);
    pair.sampler(&SamplerDesc {
        border: BorderColor::OpaqueWhite,
        ..nearest(AddressMode::ClampToBorder)
    });
    let words = Call::new(&[p0(0xf), P1_SAMPLED])
        .with(Coordinate::B, splat(f(0.0)))
        .run(&mut pair.memory, Issue::Level, splat(f(-1.0)))
        .expect("sampled");
    assert_eq!(texel(&words, 0), [f(1.0), f(1.0), 0, f(1.0)]);
    let mut colour = Placed::new(desc(
        Format::Rgba8Unorm,
        ImageDimension::D1,
        [4, 1, 1],
        1,
        1,
    ));
    let range = whole(&colour.desc);
    colour.view(ViewDimension::D1, range, RecordKind::Sampled);
    colour.sampler(&SamplerDesc {
        border: BorderColor::OpaqueWhite,
        ..nearest(AddressMode::ClampToBorder)
    });
    let words = Call::new(&[p0(0xf), P1_SAMPLED])
        .with(Coordinate::B, splat(f(0.0)))
        .run(&mut colour.memory, Issue::Level, splat(f(-1.0)))
        .expect("sampled");
    assert_eq!(texel(&words, 0), [f(1.0); 4]);
}

/// A linear sample blends the four texels about its coordinate by how near
/// it lies to each, shifted by its offsets, constant or each lane's own.
#[test]
fn a_linear_sample_blends_its_footprint_where_its_offsets_move_it() {
    let mut placed = plane(Format::R32Float, 2, 2, &[f(1.0), f(2.0), f(3.0), f(4.0)]);
    placed.sampler(&SamplerDesc::LINEAR);
    let sample = |placed: &mut Placed, call: Call, s: f32, t: f32| {
        call.with(Coordinate::T, splat(f(t)))
            .with(Coordinate::B, splat(f(0.0)))
            .run(&mut placed.memory, Issue::Level, splat(f(s)))
            .expect("sampled")[0][0]
    };
    let plain = || Call::new(&[p0(1), P1_SAMPLED]);
    assert_eq!(sample(&mut placed, plain(), 0.5, 0.5), f(2.5));
    assert_eq!(sample(&mut placed, plain(), 0.25, 0.25), f(1.0));
    assert_eq!(sample(&mut placed, plain(), 0.375, 0.25), f(1.25));
    let shifted = Call::new(&[p0(1), P1_SAMPLED, offsetting([1, 0, 0])]);
    assert_eq!(sample(&mut placed, shifted, 0.25, 0.25), f(2.0));
    let own = plain().with(Coordinate::Offsets, splat(0xf << 4 | 1));
    assert_eq!(
        sample(&mut placed, own, 0.25, 0.75),
        f(2.0),
        "one right, one up"
    );
}

/// A sample's level of detail is its level plus the sampler's bias, held to
/// the sampler's range; it reads the nearest level, a tie going finer, or
/// blends the two about it, from the view's first level.
#[test]
fn a_sample_reads_or_blends_the_levels_its_level_of_detail_names() {
    let mut placed = Placed::new(desc(Format::R32Float, ImageDimension::D2, [4, 4, 1], 3, 1));
    let level_value = [1.0f32, 2.0, 4.0];
    placed.fill(|level, _, _| [f(level_value[level as usize]), 0, 0, 0]);
    let full = whole(&placed.desc);
    placed.view(ViewDimension::D2, full, RecordKind::Sampled);
    let read = |placed: &mut Placed, sampler: &SamplerDesc, lod: f32| {
        placed.sampler(sampler);
        Call::new(&[p0(1), P1_SAMPLED])
            .with(Coordinate::T, splat(f(0.5)))
            .with(Coordinate::B, splat(f(lod)))
            .run(&mut placed.memory, Issue::Level, splat(f(0.5)))
            .expect("sampled")[0][0]
    };
    let linear = SamplerDesc::LINEAR;
    let mip_nearest = SamplerDesc {
        mipmap_filter: Filter::Nearest,
        ..linear
    };
    assert_eq!(read(&mut placed, &linear, 0.0), f(1.0));
    assert_eq!(read(&mut placed, &linear, 1.0), f(2.0));
    assert_eq!(read(&mut placed, &linear, 1.5), f(3.0));
    assert_eq!(
        read(&mut placed, &linear, 7.0),
        f(4.0),
        "past the last level"
    );
    assert_eq!(read(&mut placed, &linear, -3.0), f(1.0));
    assert_eq!(
        read(&mut placed, &mip_nearest, 1.5),
        f(2.0),
        "a tie goes finer"
    );
    assert_eq!(read(&mut placed, &mip_nearest, 1.53), f(4.0));
    let biased = SamplerDesc {
        lod_bias: 1.0,
        ..linear
    };
    assert_eq!(read(&mut placed, &biased, 0.5), f(3.0));
    let floor = SamplerDesc {
        lod_min: 1.0,
        ..linear
    };
    assert_eq!(read(&mut placed, &floor, 0.0), f(2.0));
    let ceiling = SamplerDesc {
        lod_max: 1.0,
        ..linear
    };
    assert_eq!(read(&mut placed, &ceiling, 2.0), f(2.0));
    placed.view(
        ViewDimension::D2,
        ImageRange {
            base_level: 1,
            levels: 2,
            ..full
        },
        RecordKind::Sampled,
    );
    assert_eq!(
        read(&mut placed, &linear, 0.0),
        f(2.0),
        "from the view's first level"
    );
    assert_eq!(read(&mut placed, &linear, 0.5), f(3.0));
    // Magnified at a level of detail of zero or less, minified above it.
    let mut ramp = plane(Format::R32Float, 2, 2, &[f(1.0), f(2.0), f(3.0), f(4.0)]);
    let sharp = SamplerDesc {
        mag_filter: Filter::Nearest,
        ..linear
    };
    assert_eq!(read(&mut ramp, &sharp, 0.0), f(4.0));
    assert_eq!(read(&mut ramp, &sharp, 0.5), f(2.5));
}

/// Each lane's coordinate in four quads, each quad stepping `steps` texels of
/// a side of `side` a pixel along a row and as many down a column from the
/// middle of its ninth texel, half as many again in the next quad.
fn stepping(side: f32, steps: [f32; 2]) -> [Lanes; 2] {
    let quad = |lane: usize| 1.0 + float(index(lane / 4)) / 2.0;
    let along = |lane: usize, bit: usize, step: f32| {
        let at = 8.5 + quad(lane) * step * float(index(lane / bit % 2));
        f(at / side)
    };
    [
        lanes(|lane| along(lane, 1, steps[0])),
        lanes(|lane| along(lane, 2, steps[1])),
    ]
}

/// Each lane of `words`, a single, within two steps of its lane of
/// `expected`.
fn near(words: &Lanes, expected: &Lanes) -> bool {
    words
        .iter()
        .zip(expected)
        .all(|(&word, &want)| word.abs_diff(want) <= 2)
}

/// A sample given no level takes its quad's: the logarithm of what a pixel
/// steps along the longer of its row and column, moved by the bias `tmub`
/// holds and the sampler's, held to the sampler's range; a query answers the
/// level read and the one it came from.
#[test]
fn a_sample_given_no_level_takes_its_quad_s() {
    let mut placed = Placed::new(desc(
        Format::R32Float,
        ImageDimension::D2,
        [64, 64, 1],
        5,
        1,
    ));
    // Each level holds its number.
    placed.fill(|level, _, _| [f(float(level)), 0, 0, 0]);
    let full = whole(&placed.desc);
    placed.view(ViewDimension::D2, full, RecordKind::Sampled);
    let [s, t] = stepping(64.0, [4.0, 1.0]);
    let expected = |bias: f64, most: f64| -> Lanes {
        lanes(|lane| {
            let step = 4.0 * (1.0 + f64::from(index(lane / 4)) / 2.0);
            f(mathf::single((step.log2() + bias).clamp(0.0, most)))
        })
    };
    let sampled = [p0(1), P1_QUADS];
    let biased = SamplerDesc {
        lod_bias: 0.5,
        ..SamplerDesc::LINEAR
    };
    for (desc, given, bias) in [
        (SamplerDesc::LINEAR, None, 0.0),
        (SamplerDesc::LINEAR, Some(-1.25), -1.25),
        (biased, None, 0.5),
        (biased, Some(0.75), 1.25),
        (biased, Some(9.0), 9.5),
    ] {
        placed.sampler(&desc);
        let mut call = Call::new(&sampled).with(Coordinate::T, t);
        if let Some(given) = given {
            call = call.with(Coordinate::B, splat(f(given)));
        }
        let read = call
            .run(&mut placed.memory, Issue::Regular, s)
            .expect("sampled");
        assert!(near(&read[0], &expected(bias, 4.0)), "{given:?}: {read:?}");
        if given.is_none() {
            let query = Call::new(&[p0(0b11), P1_QUADS, p2(QUERY)]).with(Coordinate::T, t);
            let answered = query
                .run(&mut placed.memory, Issue::Regular, s)
                .expect("queried");
            assert!(near(&answered[0], &expected(bias, 4.0)), "{answered:?}");
            assert!(near(&answered[1], &expected(bias, 1000.0)), "{answered:?}");
        }
    }
    // Swapped, the longer side is the column's, and from the view's second
    // level a pixel steps half as many texels.
    placed.sampler(&SamplerDesc::LINEAR);
    let later = ImageRange {
        base_level: 1,
        levels: 4,
        ..full
    };
    placed.view(ViewDimension::D2, later, RecordKind::Sampled);
    let [s, t] = stepping(64.0, [1.0, 4.0]);
    let read = Call::new(&sampled)
        .with(Coordinate::T, t)
        .run(&mut placed.memory, Issue::Regular, s)
        .expect("sampled");
    // Its levels are the image's from the second, one deeper each.
    let deeper = expected(-1.0, 3.0).map(|level| f(f32::from_bits(level) + 1.0));
    assert!(near(&read[0], &deeper), "{read:?}");
}

/// A sampler filtering anisotropically reads a longer side at the level of a
/// share of it, at as many places; and a cube's quad steps across the face
/// its directions meet.
#[test]
fn an_anisotropic_or_cube_sample_takes_its_quad_s_footprint() {
    let mut placed = Placed::new(desc(
        Format::R32Float,
        ImageDimension::D2,
        [64, 64, 1],
        1,
        1,
    ));
    // Alternate columns of nought and one.
    placed.fill(|_, _, [x, _, _]| [f(float(x % 2)), 0, 0, 0]);
    let full = whole(&placed.desc);
    placed.view(ViewDimension::D2, full, RecordKind::Sampled);
    let [s, t] = stepping(64.0, [8.0, 1.0]);
    let read = |placed: &mut Placed, max_anisotropy| {
        placed.sampler(&SamplerDesc {
            max_anisotropy,
            ..SamplerDesc::LINEAR
        });
        let read = Call::new(&[p0(1), P1_QUADS]).with(Coordinate::T, t).run(
            &mut placed.memory,
            Issue::Regular,
            s,
        );
        f32::from_bits(read.expect("sampled")[0][0])
    };
    // Eight places, eight ninths of a texel apart about a column of nought's
    // middle.
    assert!((read(&mut placed, 16) - 5.0 / 9.0).abs() < 1.0e-6);
    // The column alone.
    assert!(read(&mut placed, 1).abs() < 1.0e-6);

    let mut faces = Placed::new(desc(
        Format::R32Float,
        ImageDimension::D2,
        [64, 64, 1],
        7,
        6,
    ));
    faces.fill(|level, layer, _| [f(float(10 * layer + level)), 0, 0, 0]);
    let range = whole(&faces.desc);
    faces.view(ViewDimension::Cube, range, RecordKind::Sampled);
    faces.sampler(&SamplerDesc::LINEAR);
    // Each quad toward a face of its own, a quarter of the way across it a
    // pixel along a row: 16 of its 64 texels, whose level is the fourth.
    let axes: [[f32; 3]; 4] = [
        [1.0, 0.0, 0.0],
        [0.0, -1.0, 0.0],
        [0.0, 0.0, 1.0],
        [-1.0, 0.0, 0.0],
    ];
    let aside: [[f32; 3]; 4] = [
        [0.0, 0.0, -0.5],
        [0.5, 0.0, 0.0],
        [0.5, 0.0, 0.0],
        [0.0, 0.0, 0.5],
    ];
    let direction = |axis: usize| {
        lanes(|lane| f(axes[lane / 4][axis] + aside[lane / 4][axis] * float(index(lane % 2))))
    };
    let read = Call::new(&[p0(1), P1_QUADS])
        .with(Coordinate::T, direction(1))
        .with(Coordinate::R, direction(2))
        .run(&mut faces.memory, Issue::Cube, direction(0))
        .expect("sampled")[0];
    for (quad, face) in [0u32, 3, 4, 1].into_iter().enumerate() {
        let level = f(float(10 * face + 4));
        assert_eq!(read[4 * quad..4 * quad + 4], [level; 4], "quad {quad}");
    }
}

/// A volume's linear sample blends eight texels; an array's layer is its
/// coordinate rounded to even and held to the layers.
#[test]
fn a_volume_blends_its_slices_and_an_array_rounds_its_layer() {
    let mut volume = Placed::new(desc(Format::R32Float, ImageDimension::D3, [2, 2, 2], 1, 1));
    volume.fill(|_, _, [x, y, z]| [f(float(x + 2 * y + 4 * z)), 0, 0, 0]);
    let range = whole(&volume.desc);
    volume.view(ViewDimension::D3, range, RecordKind::Sampled);
    volume.sampler(&SamplerDesc::LINEAR);
    let words = Call::new(&[p0(1), P1_SAMPLED])
        .with(Coordinate::T, splat(f(0.5)))
        .with(Coordinate::R, splat(f(0.5)))
        .with(Coordinate::B, splat(f(0.0)))
        .run(&mut volume.memory, Issue::Level, splat(f(0.5)))
        .expect("sampled");
    assert_eq!(words[0][0], f(3.5));
    let mut array = Placed::new(desc(Format::R32Float, ImageDimension::D2, [1, 1, 1], 1, 4));
    array.fill(|_, layer, _| [f(float(layer)), 0, 0, 0]);
    let range = whole(&array.desc);
    array.view(ViewDimension::D2Array, range, RecordKind::Sampled);
    array.sampler(&nearest(AddressMode::Repeat));
    let layers = [0.5f32, 1.5, 2.5, 7.0, -2.0, 0.49, 2.51];
    let words = Call::new(&[p0(1), P1_SAMPLED])
        .with(Coordinate::T, splat(f(0.5)))
        .with(Coordinate::I, lanes(|lane| f(layers[lane % layers.len()])))
        .with(Coordinate::B, splat(f(0.0)))
        .run(&mut array.memory, Issue::Level, splat(f(0.5)))
        .expect("sampled");
    let want = [0.0f32, 2.0, 2.0, 3.0, 0.0, 0.0, 3.0];
    for lane in 0..N {
        assert_eq!(words[0][lane], f(want[lane % want.len()]), "lane {lane}");
    }
}

/// A cube array of `cubes` cubes of `side`-texel faces, each face's texels
/// holding its layer.
fn cube(cubes: u32, side: u32) -> Placed {
    let image = desc(
        Format::R32Float,
        ImageDimension::D2,
        [side, side, 1],
        1,
        6 * cubes,
    );
    let mut placed = Placed::new(image);
    placed.fill(|_, layer, _| [f(float(layer)), 0, 0, 0]);
    let dimension = if cubes == 1 {
        ViewDimension::Cube
    } else {
        ViewDimension::CubeArray
    };
    let range = whole(&placed.desc);
    placed.view(dimension, range, RecordKind::Sampled);
    placed
}

/// A cube's sample at a level reads the face its direction's major axis
/// meets; a nearest one is held to the face, a linear one at an edge blends
/// in the face beside it; a cube array's cube rounds and is held as a layer.
#[test]
fn a_cube_sample_reads_the_face_its_direction_meets() {
    let mut placed = cube(1, 2);
    placed.sampler(&nearest(AddressMode::ClampToEdge));
    let axes = [
        [1.0f32, 0.0, 0.0],
        [-1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, -1.0, 0.0],
        [0.0, 0.0, 1.0],
        [0.0, 0.0, -1.0],
    ];
    let along = |axis: usize| lanes(|lane| f(axes[lane % 6][axis]));
    let config = [p0(1), P1_SAMPLED, p2(AUTOLOD_OFF)];
    let words = Call::new(&config)
        .with(Coordinate::T, along(1))
        .with(Coordinate::R, along(2))
        .with(Coordinate::B, splat(f(0.0)))
        .run(&mut placed.memory, Issue::Cube, along(0))
        .expect("sampled");
    for (lane, &word) in words[0].iter().enumerate() {
        assert_eq!(word, f(float(index(lane % 6))), "lane {lane}");
    }
    // Just inside +X's top edge, toward +Y.
    let y = 0.999f32;
    let edge = |placed: &mut Placed| {
        Call::new(&config)
            .with(Coordinate::T, splat(f(y)))
            .with(Coordinate::R, splat(f(0.0)))
            .with(Coordinate::B, splat(f(0.0)))
            .run(&mut placed.memory, Issue::Cube, splat(f(1.0)))
            .expect("sampled")[0][0]
    };
    assert_eq!(
        edge(&mut placed),
        f(0.0),
        "a nearest texel keeps to its face"
    );
    placed.sampler(&SamplerDesc::LINEAR);
    // Two texels a side: the row above the face is +Y's, weighted by how far
    // the place lies above the first row's centre.
    let down = f64::midpoint(-f64::from(y), 1.0) * 2.0 - 0.5;
    let below = down - mathf::floor(down);
    assert_eq!(
        edge(&mut placed),
        f(mathf::single(2.0 * (1.0 - below))),
        "the edge blends in +Y"
    );
    let mut array = cube(2, 2);
    array.sampler(&nearest(AddressMode::ClampToEdge));
    let cubes = [0.0f32, 1.0, 1.5, -1.0, 0.5];
    let words = Call::new(&config)
        .with(Coordinate::T, splat(f(0.0)))
        .with(Coordinate::R, splat(f(-1.0)))
        .with(Coordinate::I, lanes(|lane| f(cubes[lane % cubes.len()])))
        .with(Coordinate::B, splat(f(0.0)))
        .run(&mut array.memory, Issue::Cube, splat(f(0.0)))
        .expect("sampled");
    let want = [5.0f32, 11.0, 11.0, 5.0, 5.0];
    for lane in 0..N {
        assert_eq!(words[0][lane], f(want[lane % want.len()]), "lane {lane}");
    }
}

/// A comparison compares each texel's depth, as its depth type reads it,
/// with the reference, and filters the results.
#[test]
fn a_comparison_filters_what_each_texel_s_depth_passes() {
    let compared = |placed: &mut Placed, sampler: &SamplerDesc, s: f32, reference: f32| {
        let range = whole(&placed.desc);
        placed.view(ViewDimension::D2, range, RecordKind::Compared);
        placed.sampler(sampler);
        let words = Call::new(&[p0(0xf), P1_SAMPLED])
            .with(Coordinate::T, splat(f(s)))
            .with(Coordinate::B, splat(f(0.0)))
            .with(Coordinate::Dref, splat(f(reference)))
            .run(&mut placed.memory, Issue::Level, splat(f(s)))
            .expect("compared");
        texel(&words, 0)
    };
    let blended = SamplerDesc {
        compare: Some(CompareOp::LessOrEqual),
        ..SamplerDesc::LINEAR
    };
    let point = SamplerDesc {
        compare: Some(CompareOp::LessOrEqual),
        ..nearest(AddressMode::ClampToEdge)
    };
    let depths = [f(0.1), f(0.2), f(0.3), f(0.4)];
    let mut floats = plane(Format::Depth32Float, 2, 2, &depths);
    assert_eq!(
        compared(&mut floats, &blended, 0.5, 0.25),
        [f(0.5), 0, 0, f(1.0)]
    );
    assert_eq!(compared(&mut floats, &point, 0.25, 0.25)[0], f(0.0));
    let mut far = plane(Format::Depth32Float, 1, 1, &[f(1.0)]);
    assert_eq!(
        compared(&mut far, &point, 0.5, 1.5)[0],
        f(0.0),
        "a float depth holds no range"
    );
    // What a fixed-point depth's comparison does with a reference past its
    // range is unmeasured: a program holds the reference there itself.
    let mut short = plane(Format::Depth16Unorm, 1, 1, &[0]);
    let range = whole(&short.desc);
    short.view(ViewDimension::D2, range, RecordKind::Compared);
    short.sampler(&point);
    for outside in [-0.5, 1.5] {
        let answered = Call::new(&[p0(0xf), P1_SAMPLED])
            .with(Coordinate::T, splat(f(0.5)))
            .with(Coordinate::B, splat(f(0.0)))
            .with(Coordinate::Dref, splat(f(outside)))
            .run(&mut short.memory, Issue::Level, splat(f(0.5)));
        assert_eq!(answered, Err(Fault::Texel(0)), "{outside}");
    }
    // A 4.2 compares a 16-bit 59102 as 59102 / 65536, so a reference just
    // under the half code below its own depth fails, as the Pi's answered.
    let mut measured = plane(Format::Depth16Unorm, 1, 1, &[59_102]);
    let read = f32::from_bits(0x3f66_de00);
    assert_eq!(compared(&mut measured, &point, 0.5, read)[0], f(1.0));
    assert_eq!(
        compared(&mut measured, &point, 0.5, read.next_up())[0],
        f(0.0)
    );
    assert_eq!(
        compared(&mut measured, &point, 0.5, f32::from_bits(0x3f66_de66))[0],
        f(0.0)
    );
    let mut deep = plane(
        Format::Depth24PlusStencil8,
        1,
        1,
        &[0x00ff_ffff << 8 | 0xab],
    );
    assert_eq!(
        compared(&mut deep, &point, 0.5, 1.0)[0],
        f(0.0),
        "all ones reads short of one"
    );
    assert_eq!(
        compared(&mut deep, &point, 0.5, 16_777_215.0 / 16_777_216.0)[0],
        f(1.0)
    );
}

/// The depth types read a depth as its bits at the top of 24, over 2^24: a
/// V3D 4.2 reads a 16-bit 59102 as 59102 / 65536, nearer 59101 / 65535 than
/// its own code, so a view reads a depth through the colour type of its bits
/// where one holds them.
#[test]
fn the_depth_types_read_a_depth_as_24_bits_over_two_to_the_24() {
    let read = |format: Format, raw: u32, kind: RecordKind| {
        let mut placed = Placed::new(desc(format, ImageDimension::D2, [1, 1, 1], 1, 1));
        placed.set(0, 0, [0, 0, 0], &[raw]);
        let range = whole(&placed.desc);
        placed.view(ViewDimension::D2, range, kind);
        first_texel(&mut placed)[0]
    };
    let depth16 = Format::Depth16Unorm;
    assert_eq!(read(depth16, 59_102, RecordKind::Compared), 0x3f66_de00);
    assert_eq!(read(depth16, 59_102, RecordKind::Texels), 0x3f66_dee7);
    let depth24 = Format::Depth24PlusStencil8;
    assert_eq!(
        read(depth24, 0x00ff_ffff << 8, RecordKind::Texels),
        f(16_777_215.0 / 16_777_216.0)
    );
}

/// A gather returns one channel of each texel of its footprint in raster
/// order, the channel its swizzle names; a comparison gathers each texel's
/// result; a cube's gather takes texels past an edge from the face beside.
#[test]
fn a_gather_returns_its_footprint_in_raster_order() {
    let texels = [0x0403_0201, 0x0807_0605, 0x0c0b_0a09, 0x100f_0e0d];
    let gathered = |placed: &mut Placed, component: u32, s: f32, t: f32| {
        let words = Call::new(&[p0(0xf), P1_SAMPLED, gathering(component)])
            .with(Coordinate::T, splat(f(t)))
            .run(&mut placed.memory, Issue::Regular, splat(f(s)))
            .expect("gathered");
        texel(&words, 0)
    };
    let mut ints = plane(Format::Rgba8Uint, 2, 2, &texels);
    ints.sampler(&nearest(AddressMode::ClampToEdge));
    assert_eq!(gathered(&mut ints, 1, 0.5, 0.5), [0x02, 0x06, 0x0a, 0x0e]);
    // Half a texel left of the first column's centre, clamped at the edge.
    assert_eq!(gathered(&mut ints, 3, 0.0, 0.5), [0x04, 0x04, 0x0c, 0x0c]);
    let mut swapped = plane(Format::Bgra8Unorm, 2, 2, &texels);
    swapped.sampler(&SamplerDesc::LINEAR);
    let reds = [0x03, 0x07, 0x0b, 0x0f].map(|byte| f(float(byte) / 255.0));
    assert_eq!(
        gathered(&mut swapped, 0, 0.5, 0.5),
        reds,
        "red is the third byte"
    );
    let mut depths = plane(
        Format::Depth32Float,
        2,
        2,
        &[f(0.1), f(0.2), f(0.3), f(0.4)],
    );
    let range = whole(&depths.desc);
    depths.view(ViewDimension::D2, range, RecordKind::Compared);
    depths.sampler(&SamplerDesc {
        compare: Some(CompareOp::Greater),
        ..SamplerDesc::LINEAR
    });
    let words = Call::new(&[p0(0xf), P1_SAMPLED, gathering(0)])
        .with(Coordinate::T, splat(f(0.5)))
        .with(Coordinate::Dref, splat(f(0.25)))
        .run(&mut depths.memory, Issue::Regular, splat(f(0.5)))
        .expect("gathered");
    assert_eq!(texel(&words, 0), [f(1.0), f(1.0), 0, 0]);
    let mut faces = cube(1, 2);
    faces.sampler(&SamplerDesc::LINEAR);
    // The middle of +X's top edge: the row above comes from +Y.
    let words = Call::new(&[p0(0xf), P1_SAMPLED, gathering(0)])
        .with(Coordinate::T, splat(f(1.0)))
        .with(Coordinate::R, splat(f(0.0)))
        .run(&mut faces.memory, Issue::Cube, splat(f(1.0)))
        .expect("gathered");
    assert_eq!(texel(&words, 0), [f(2.0), f(2.0), f(0.0), f(0.0)]);
}

/// Unnormalised coordinates count texels, at the first level seen.
#[test]
fn unnormalised_coordinates_count_texels() {
    let mut placed = plane(Format::R32Float, 4, 1, &[f(1.0), f(2.0), f(3.0), f(4.0)]);
    let read_at = |placed: &mut Placed, sampler: &SamplerDesc, s: f32, level: f32| {
        placed.sampler(sampler);
        Call::new(&[p0(1), P1_SAMPLED | UNNORMALIZED])
            .with(Coordinate::T, splat(f(0.5)))
            .with(Coordinate::B, splat(f(level)))
            .run(&mut placed.memory, Issue::Level, splat(f(s)))
            .map(|words| words[0][0])
    };
    let read = |placed: &mut Placed, sampler: &SamplerDesc, s: f32| {
        read_at(placed, sampler, s, 0.0).expect("sampled")
    };
    let point = SamplerDesc {
        unnormalized: true,
        lod_max: 0.0,
        ..nearest(AddressMode::ClampToEdge)
    };
    assert_eq!(read(&mut placed, &point, 2.5), f(3.0));
    assert_eq!(read(&mut placed, &point, 9.0), f(4.0));
    assert_eq!(
        read_at(&mut placed, &point, 2.5, 3.0),
        Ok(f(3.0)),
        "one level, whatever its level of detail"
    );
    let mut levels = Placed::new(desc(Format::R32Float, ImageDimension::D2, [4, 1, 1], 2, 1));
    levels.fill(|_, _, _| [f(1.0), 0, 0, 0]);
    let range = whole(&levels.desc);
    levels.view(ViewDimension::D2, range, RecordKind::Sampled);
    assert!(
        read_at(&mut levels, &point, 2.5, 0.0).is_err(),
        "more levels than one"
    );
    let blended = SamplerDesc {
        mag_filter: Filter::Linear,
        min_filter: Filter::Linear,
        ..point
    };
    assert_eq!(read(&mut placed, &blended, 2.0), f(2.5));
}

/// Each lookup Mesa's reading of the 4.2 does not describe is a fault, never
/// a value, each case otherwise one the model runs.
#[test]
#[expect(clippy::too_many_lines, reason = "one case a line")]
fn a_lookup_mesa_does_not_describe_is_a_fault() {
    let mut placed = plane(Format::R32Float, 4, 4, &[f(0.5); 16]);
    placed.sampler(&SamplerDesc::LINEAR);
    let fetch = |config: &[u32]| Call::new(config).with(Coordinate::T, splat(0));
    let sample = |config: &[u32]| {
        Call::new(config)
            .with(Coordinate::T, splat(f(0.5)))
            .with(Coordinate::B, splat(f(0.0)))
    };
    let write = |config: &[u32]| {
        Call::new(config)
            .with(Coordinate::T, splat(0))
            .datum(splat(0))
    };
    let cube = |config: &[u32]| {
        Call::new(config)
            .with(Coordinate::T, splat(0))
            .with(Coordinate::R, splat(0))
            .with(Coordinate::B, splat(0))
    };
    let fetched = [p0(1), P1_FETCHED];
    let sampled = [p0(1), P1_SAMPLED];
    assert!(fetch(&fetched)
        .run(&mut placed.memory, Issue::Fetch, splat(0))
        .is_ok());
    assert!(sample(&sampled)
        .run(&mut placed.memory, Issue::Level, splat(f(0.5)))
        .is_ok());
    assert!(write(&[p0(0)])
        .run(&mut placed.memory, Issue::Fetch, splat(0))
        .is_ok());
    let undefined: Vec<(&str, Call, Issue, u32)> = vec![
        ("no configuration", fetch(&[]), Issue::Fetch, 0),
        (
            "halves past two words",
            fetch(&[p0(0b100), PER_PIXEL]),
            Issue::Fetch,
            0,
        ),
        (
            "no words returned",
            fetch(&[p0(0), P1_FETCHED]),
            Issue::Fetch,
            0,
        ),
        (
            "8-bit offsets",
            fetch(&[p0(1), P1_FETCHED, p2(1)]),
            Issue::Fetch,
            0,
        ),
        (
            "a sample's number",
            fetch(&[p0(1), P1_FETCHED, p2(1 << 2)]),
            Issue::Fetch,
            0,
        ),
        (
            "derivatives",
            sample(&[p0(1), P1_SAMPLED, p2(1 << 4)]),
            Issue::Level,
            f(0.5),
        ),
        (
            "a level query",
            sample(&[p0(1), P1_SAMPLED, p2(1 << 24)]),
            Issue::Level,
            f(0.5),
        ),
        (
            "the pad",
            fetch(&[p0(1), P1_FETCHED, p2(1 << 25)]),
            Issue::Fetch,
            0,
        ),
        ("an atomic", fetch(&[p0(1), P1_FETCHED, 0]), Issue::Fetch, 0),
        (
            "a component without a gather",
            fetch(&[p0(1), P1_FETCHED, p2(1 << 5)]),
            Issue::Fetch,
            0,
        ),
        (
            "a quad's level for covered lanes alone",
            Call::new(&sampled).with(Coordinate::T, splat(f(0.5))),
            Issue::Regular,
            f(0.5),
        ),
        (
            "a level queried for covered lanes alone",
            Call::new(&[p0(1), P1_SAMPLED, p2(QUERY)]).with(Coordinate::T, splat(f(0.5))),
            Issue::Regular,
            f(0.5),
        ),
        (
            "a level queried and off",
            Call::new(&[p0(1), P1_QUADS, p2(QUERY | AUTOLOD_OFF)])
                .with(Coordinate::T, splat(f(0.5))),
            Issue::Regular,
            f(0.5),
        ),
        (
            "a level queried and moved",
            Call::new(&[p0(1), P1_QUADS, p2(QUERY)])
                .with(Coordinate::T, splat(f(0.5)))
                .with(Coordinate::B, splat(f(1.0))),
            Issue::Regular,
            f(0.5),
        ),
        (
            "a query of three words",
            Call::new(&[p0(0b111), P1_QUADS, p2(QUERY)]).with(Coordinate::T, splat(f(0.5))),
            Issue::Regular,
            f(0.5),
        ),
        (
            "a fetch querying its level",
            fetch(&[p0(1), P1_FETCHED, p2(QUERY)]),
            Issue::Fetch,
            0,
        ),
        (
            "a gather at an implicit level",
            Call::new(&[p0(0xf), P1_QUADS, p2(GATHER)]).with(Coordinate::T, splat(f(0.5))),
            Issue::Regular,
            f(0.5),
        ),
        (
            "a gather given a level",
            sample(&[p0(0xf), P1_SAMPLED, gathering(0)]),
            Issue::Regular,
            f(0.5),
        ),
        (
            "a sample of no level",
            Call::new(&sampled).with(Coordinate::T, splat(f(0.5))),
            Issue::Level,
            f(0.5),
        ),
        (
            "a fetch through a sampler",
            fetch(&sampled),
            Issue::Fetch,
            0,
        ),
        (
            "a fetch's comparison",
            fetch(&fetched).with(Coordinate::Dref, splat(0)),
            Issue::Fetch,
            0,
        ),
        (
            "a fetch with its level off",
            fetch(&[p0(1), P1_FETCHED, p2(AUTOLOD_OFF)]),
            Issue::Fetch,
            0,
        ),
        (
            "a fetch gathering",
            fetch(&[p0(1), P1_FETCHED, p2(GATHER)]),
            Issue::Fetch,
            0,
        ),
        ("a fetch past the width", fetch(&fetched), Issue::Fetch, 4),
        (
            "a fetch before the first texel",
            fetch(&fetched),
            Issue::Fetch,
            u32::MAX,
        ),
        (
            "a fetch past the height",
            Call::new(&fetched).with(Coordinate::T, splat(4)),
            Issue::Fetch,
            0,
        ),
        (
            "a fetch past the levels",
            fetch(&fetched).with(Coordinate::B, splat(1)),
            Issue::Fetch,
            0,
        ),
        (
            "a fetch past the layers",
            fetch(&fetched).with(Coordinate::I, splat(1)),
            Issue::Fetch,
            0,
        ),
        (
            "r without t",
            Call::new(&fetched).with(Coordinate::R, splat(0)),
            Issue::Fetch,
            0,
        ),
        (
            "an array of volumes",
            fetch(&fetched)
                .with(Coordinate::R, splat(0))
                .with(Coordinate::I, splat(0)),
            Issue::Fetch,
            0,
        ),
        (
            "a reference to no depth",
            sample(&sampled).with(Coordinate::Dref, splat(f(0.5))),
            Issue::Level,
            f(0.5),
        ),
        (
            "an offset past the axes",
            fetch(&[p0(1), P1_FETCHED, offsetting([0, 0, 1])]),
            Issue::Fetch,
            0,
        ),
        (
            "an offset word's high bits",
            fetch(&fetched).with(Coordinate::Offsets, splat(1 << 12)),
            Issue::Fetch,
            0,
        ),
        (
            "offsets twice over",
            fetch(&[p0(1), P1_FETCHED, offsetting([1, 0, 0])]).with(Coordinate::Offsets, splat(1)),
            Issue::Fetch,
            0,
        ),
        (
            "a cube's quad's level for covered lanes alone",
            cube(&sampled),
            Issue::Cube,
            0,
        ),
        (
            "a cube's offsets",
            cube(&[p0(1), P1_SAMPLED, offsetting([1, 0, 0]) | AUTOLOD_OFF]),
            Issue::Cube,
            0,
        ),
        ("a write returning words", write(&[p0(1)]), Issue::Fetch, 0),
        (
            "a write of too many words",
            write(&[p0(0)]).datum(splat(0)),
            Issue::Fetch,
            0,
        ),
        (
            "a write at a level",
            write(&[p0(0)]).with(Coordinate::B, splat(0)),
            Issue::Fetch,
            0,
        ),
        (
            "a write's offsets",
            write(&[p0(0)]).with(Coordinate::Offsets, splat(1)),
            Issue::Fetch,
            0,
        ),
        ("a write past the texture", write(&[p0(0)]), Issue::Fetch, 4),
        (
            "a write through a sampler",
            write(&[p0(0), P1_SAMPLED]),
            Issue::Fetch,
            0,
        ),
        (
            "unnormalised layers",
            sample(&[p0(1), P1_SAMPLED | UNNORMALIZED]).with(Coordinate::I, splat(0)),
            Issue::Level,
            f(0.5),
        ),
        (
            "unnormalised offsets",
            sample(&[p0(1), P1_SAMPLED | UNNORMALIZED, offsetting([1, 0, 0])]),
            Issue::Level,
            f(0.5),
        ),
        (
            "an unnormalised fetch",
            fetch(&[p0(1), P1_FETCHED | UNNORMALIZED]),
            Issue::Fetch,
            0,
        ),
    ];
    // Each a lookup the TMU runs, of what this texture does not hold.
    let past = [
        "a fetch past the width",
        "a fetch before the first texel",
        "a fetch past the height",
        "a fetch past the levels",
        "a fetch past the layers",
        "a reference to no depth",
        "an offset word's high bits",
        "a write of too many words",
        "a write past the texture",
    ];
    for (why, call, kind, s) in undefined {
        let fault = if past.contains(&why) {
            Fault::Texel(0)
        } else {
            Fault::Lookup(0)
        };
        let ran = call.run(&mut placed.memory, kind, splat(s));
        assert_eq!(ran, Err(fault), "{why}");
    }
    let set = |sampler: &SamplerDesc| {
        let mut memory = placed.memory.clone();
        put_words(
            &mut memory,
            SAMPLER,
            &SamplerState::of(sampler).pack().expect("packs"),
        );
        memory
    };
    let mut repeat = set(&nearest(AddressMode::Repeat));
    let unnormalised = sample(&[p0(1), P1_SAMPLED | UNNORMALIZED]);
    assert_eq!(
        unnormalised.run(&mut repeat, Issue::Level, splat(f(0.5))),
        Err(Fault::Texel(0)),
        "unnormalised coordinates repeating"
    );
    let mut comparing = set(&SamplerDesc {
        compare: Some(CompareOp::Less),
        ..SamplerDesc::LINEAR
    });
    assert_eq!(
        sample(&sampled).run(&mut comparing, Issue::Level, splat(f(0.5))),
        Err(Fault::Texel(0)),
        "a comparison without a reference"
    );
    // A lane beside a covered one that did not write a coordinate.
    let mut alone = Pending::default();
    alone.configure(p0(1)).expect("room");
    alone.configure(P1_QUADS).expect("room");
    let first = Written {
        values: splat(f(0.5)),
        lanes: core::array::from_fn(|lane| lane == 0),
    };
    alone.write(Coordinate::T, first).expect("once");
    let ran = issue(
        &mut placed.memory,
        &alone,
        (Issue::Regular, first),
        (&[true; N], UNGIVEN),
        0,
    );
    assert_eq!(
        ran.map(|words| words.len()),
        Err(Fault::Lookup(0)),
        "a quad's other lanes' coordinates unwritten"
    );
    // A lane of the issuing write that did not write a coordinate.
    let mut half = Pending::default();
    half.configure(p0(1)).expect("room");
    half.configure(P1_FETCHED).expect("room");
    let written = Written {
        values: splat(0),
        lanes: core::array::from_fn(|lane| lane > 0),
    };
    half.write(Coordinate::T, written).expect("once");
    let ran = issue(
        &mut placed.memory,
        &half,
        (Issue::Fetch, every(splat(0))),
        (&[true; N], UNGIVEN),
        0,
    );
    assert_eq!(
        ran.map(|words| words.len()),
        Err(Fault::Lookup(0)),
        "a lane's coordinate unwritten"
    );
}

/// What a lookup's types, levels or memory leave it no answer for is a
/// fault: a write of too few words for its texel or to sRGB, a blend of
/// integers, a stray bit in a state, and a state, sampler or texel past
/// memory.
#[test]
fn a_lookup_past_its_texels_or_memory_is_a_fault() {
    let mut wide = plane(Format::Rgba32Uint, 1, 1, &[0]);
    let short = Call::new(&[p0(0)])
        .with(Coordinate::T, splat(0))
        .datum(splat(0));
    assert_eq!(
        short.run(&mut wide.memory, Issue::Fetch, splat(0)),
        Err(Fault::Texel(0))
    );
    let image = desc(Format::Rgba8UnormSrgb, ImageDimension::D2, [1, 1, 1], 1, 1);
    let mut srgb = Placed::new(image);
    let range = whole(&image);
    srgb.view(ViewDimension::D2, range, RecordKind::Texels);
    let write = Call::new(&[p0(0)])
        .with(Coordinate::T, splat(0))
        .datum(splat(0));
    assert_eq!(
        write.run(&mut srgb.memory, Issue::Fetch, splat(0)),
        Err(Fault::Texel(0))
    );
    let mut ints = Placed::new(desc(Format::R32Uint, ImageDimension::D2, [2, 2, 1], 2, 1));
    let range = whole(&ints.desc);
    ints.view(ViewDimension::D2, range, RecordKind::Sampled);
    let sample = |lod: f32| {
        Call::new(&[p0(1), P1_SAMPLED])
            .with(Coordinate::T, splat(f(0.5)))
            .with(Coordinate::B, splat(f(lod)))
    };
    ints.sampler(&nearest(AddressMode::ClampToEdge));
    assert!(sample(0.0)
        .run(&mut ints.memory, Issue::Level, splat(f(0.5)))
        .is_ok());
    ints.sampler(&SamplerDesc {
        mipmap_filter: Filter::Linear,
        ..nearest(AddressMode::ClampToEdge)
    });
    assert_eq!(
        sample(0.5).run(&mut ints.memory, Issue::Level, splat(f(0.5))),
        Err(Fault::Texel(0)),
        "integer levels blended"
    );
    ints.sampler(&SamplerDesc::LINEAR);
    assert_eq!(
        sample(0.0).run(&mut ints.memory, Issue::Level, splat(f(0.5))),
        Err(Fault::Texel(0)),
        "integer texels blended"
    );
    let mut placed = plane(Format::R32Float, 2, 2, &[0; 4]);
    placed.sampler(&SamplerDesc::LINEAR);
    let fetch = Call::new(&[p0(1), P1_FETCHED]).with(Coordinate::T, splat(0));
    let mut stray = placed.memory.clone();
    stray.words[(STATE / 4) as usize + 5] |= 1 << 31;
    assert_eq!(
        fetch.run(&mut stray, Issue::Fetch, splat(0)),
        Err(Fault::Texel(0)),
        "a stray bit"
    );
    let mut short_memory = placed.memory.clone();
    short_memory.words.truncate((IMAGE / 4) as usize);
    assert_eq!(
        fetch.run(&mut short_memory, Issue::Fetch, splat(0)),
        Err(Fault::Memory(0))
    );
    let far = Call::new(&[0xffff_fff1, P1_FETCHED]).with(Coordinate::T, splat(0));
    assert_eq!(
        far.run(&mut placed.memory, Issue::Fetch, splat(0)),
        Err(Fault::Memory(0))
    );
    let nowhere = Call::new(&[p0(1), 0xffff_ff05])
        .with(Coordinate::T, splat(f(0.5)))
        .with(Coordinate::B, splat(f(0.0)));
    assert_eq!(
        nowhere.run(&mut placed.memory, Issue::Level, splat(f(0.5))),
        Err(Fault::Memory(0))
    );
}

/// A state whose levels lie other than where the driver lays them is a
/// fault: a UIF level the state calls raster, a pad or swizzle it misstates,
/// a volume's slices it steps between wrongly.
#[test]
fn a_state_misplacing_its_levels_is_a_fault() {
    let mut placed = Placed::new(desc(
        Format::R32Uint,
        ImageDimension::D2,
        [300, 200, 1],
        1,
        1,
    ));
    let range = whole(&placed.desc);
    let state = placed.view(ViewDimension::D2, range, RecordKind::Texels);
    let uif = state.uif.expect("UIF");
    let fetch = Call::new(&[p0(1), P1_FETCHED]).with(Coordinate::T, splat(0));
    assert!(fetch
        .run(&mut placed.memory, Issue::Fetch, splat(0))
        .is_ok());
    let misstated = [
        TextureState { uif: None, ..state },
        TextureState {
            uif: Some(Uif {
                xor: !uif.xor,
                ..uif
            }),
            ..state
        },
        TextureState {
            uif: Some(Uif {
                pad: uif.pad + 1,
                ..uif
            }),
            ..state
        },
    ];
    for wrong in misstated {
        placed.state(&wrong);
        assert_eq!(
            fetch.run(&mut placed.memory, Issue::Fetch, splat(0)),
            Err(Fault::Texel(0)),
            "{wrong:?}"
        );
    }
    let mut volume = Placed::new(desc(Format::R32Uint, ImageDimension::D3, [8, 8, 4], 1, 1));
    let range = whole(&volume.desc);
    let state = volume.view(ViewDimension::D3, range, RecordKind::Texels);
    let slice = Call::new(&[p0(1), P1_FETCHED])
        .with(Coordinate::T, splat(0))
        .with(Coordinate::R, splat(3));
    assert!(slice
        .run(&mut volume.memory, Issue::Fetch, splat(0))
        .is_ok());
    volume.state(&TextureState {
        array_stride: state.array_stride + 64,
        ..state
    });
    assert_eq!(
        slice.run(&mut volume.memory, Issue::Fetch, splat(0)),
        Err(Fault::Texel(0))
    );
}

/// A random finite texel of a float `format`, or random bits.
fn random_texel(rng: &mut Prng, format: Format) -> [u32; 4] {
    let mut value = || float(rng.next_u32() % 2001) / 1000.0 - 1.0;
    match format {
        Format::Rgba16Float => core::array::from_fn(|_| {
            u32::from(mathf::to_half(value())) | u32::from(mathf::to_half(value())) << 16
        }),
        Format::Rg11B10Float => {
            let small = |x: f32, bits| mathf::to_small_float(x + 1.0, bits);
            [
                small(value(), 6) | small(value(), 6) << 11 | small(value(), 5) << 22,
                0,
                0,
                0,
            ]
        }
        Format::R32Float | Format::Rgba32Float => core::array::from_fn(|_| f(value())),
        _ => core::array::from_fn(|_| rng.next_u32()),
    }
}

/// Seeded images and samplers, each lookup held to the fetches it agrees
/// with by construction: a nearest or a linear sample at a texel's centre
/// reads that texel, and a gather at a corner the four texels about it,
/// wrapped as the sampler wraps them.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "each round holds its samples, then its gathers"
)]
fn a_sample_at_a_texel_reads_it_and_a_gather_its_neighbours() {
    let mut rng = Prng::new(0x5a3e_9c11);
    let formats = [
        Format::R32Float,
        Format::Rgba16Float,
        Format::Rgba8Unorm,
        Format::Rg11B10Float,
        Format::Rgba32Float,
    ];
    let modes = [
        AddressMode::Repeat,
        AddressMode::MirroredRepeat,
        AddressMode::ClampToEdge,
        AddressMode::MirrorClampToEdge,
    ];
    for round in 0..24 {
        let format = formats[round % formats.len()];
        // Sizes of powers of two, so a texel's centre scales back exactly.
        let width: u32 = 1 << rng.below(6);
        let height: u32 = 1 << rng.below(6);
        let levels = 1 + below(&mut rng, width.max(height).ilog2() + 1);
        let layers = 1 + below(&mut rng, 3);
        let image = desc(
            format,
            ImageDimension::D2,
            [width, height, 1],
            levels,
            layers,
        );
        let mut placed = Placed::new(image);
        placed.fill(|_, _, _| random_texel(&mut rng, format));
        let base_level = below(&mut rng, levels);
        let seen = levels - base_level;
        let range = ImageRange {
            aspects: Aspects::COLOR,
            base_level,
            levels: seen,
            base_layer: 0,
            layers,
        };
        placed.view(ViewDimension::D2Array, range, RecordKind::Sampled);
        let address = [
            modes[rng.below(4)],
            modes[rng.below(4)],
            AddressMode::ClampToEdge,
        ];
        let filter = [Filter::Nearest, Filter::Linear][rng.below(2)];
        placed.sampler(&SamplerDesc {
            mag_filter: filter,
            min_filter: filter,
            mipmap_filter: Filter::Nearest,
            address,
            ..SamplerDesc::LINEAR
        });
        let level = lanes(|_| below(&mut rng, seen));
        let layer = lanes(|_| below(&mut rng, layers));
        let size = |lane: usize| placed.layout.levels()[(base_level + level[lane]) as usize];
        let x = lanes(|lane| below(&mut rng, size(lane).width));
        let y = lanes(|lane| below(&mut rng, size(lane).height));
        let fetched = Call::new(&[p0(0xf), P1_FETCHED])
            .with(Coordinate::T, y)
            .with(Coordinate::I, layer)
            .with(Coordinate::B, level)
            .run(&mut placed.memory, Issue::Fetch, x)
            .expect("fetched");
        let centre = |at: u32, side: u32| f((float(at) + 0.5) / float(side));
        let i = lanes(|lane| f(float(layer[lane])));
        let sampled = Call::new(&[p0(0xf), P1_SAMPLED])
            .with(
                Coordinate::T,
                lanes(|lane| centre(y[lane], size(lane).height)),
            )
            .with(Coordinate::I, i)
            .with(Coordinate::B, lanes(|lane| f(float(level[lane]))))
            .run(
                &mut placed.memory,
                Issue::Level,
                lanes(|lane| centre(x[lane], size(lane).width)),
            )
            .expect("sampled");
        for lane in 0..N {
            assert_eq!(
                texel(&sampled, lane),
                texel(&fetched, lane),
                "round {round} lane {lane}"
            );
        }
        // A gather reads the first level seen, here at a corner between
        // texels.
        let first = placed.layout.levels()[base_level as usize];
        let corner = |at: u32, side: u32| f(float(at) / float(side));
        let component = below(&mut rng, 4);
        let gathered = Call::new(&[p0(0xf), P1_SAMPLED, gathering(component)])
            .with(Coordinate::T, lanes(|lane| corner(y[lane], first.height)))
            .with(Coordinate::I, i)
            .run(
                &mut placed.memory,
                Issue::Regular,
                lanes(|lane| corner(x[lane], first.width)),
            )
            .expect("gathered");
        for lane in 0..N {
            for (k, (dx, dy)) in [(0, 0), (1, 0), (0, 1), (1, 1)].into_iter().enumerate() {
                let fx =
                    wrap(i64::from(x[lane]) - 1 + dx, first.width, address[0]).expect("a texel");
                let fy =
                    wrap(i64::from(y[lane]) - 1 + dy, first.height, address[1]).expect("a texel");
                let one = Call::new(&[p0(0xf), P1_FETCHED])
                    .with(Coordinate::T, splat(fy))
                    .with(Coordinate::I, splat(layer[lane]))
                    .run(&mut placed.memory, Issue::Fetch, splat(fx))
                    .expect("fetched");
                assert_eq!(
                    gathered[k][lane],
                    texel(&one, 0)[component as usize],
                    "round {round} lane {lane} texel {k}"
                );
            }
        }
    }
}

/// `mov dest, value` of a small immediate, on the multiply ALU.
fn mov_imm(dest: Dest, value: u32) -> Instruction {
    Instruction::Alu(Alu {
        add: Slot::<AddOp>::NOP,
        mul: Slot {
            op: MulOp::Mov,
            dest: Some(dest),
            pack: Pack::None,
            a: Some(Input::from(Mux::B)),
            b: None,
        },
        raddr_a: rf(0),
        raddr_b: ReadB::Imm(SmallImm::of_value(value).expect("a small immediate")),
        signals: Signals::NONE,
        cond: CondField::Flags(Flags::NONE),
    })
}

/// `eidx dest`: each lane's index.
fn eidx(dest: Dest) -> Instruction {
    Instruction::Alu(Alu {
        add: Slot {
            op: AddOp::Eidx,
            dest: Some(dest),
            pack: Pack::None,
            a: None,
            b: None,
        },
        mul: Slot::<MulOp>::NOP,
        raddr_a: rf(0),
        raddr_b: ReadB::Reg(rf(0)),
        signals: Signals::NONE,
        cond: CondField::Flags(Flags::NONE),
    })
}

fn magic(register: Magic) -> Dest {
    Dest::Magic(register)
}

fn wrtmuc() -> Instruction {
    sig(Signals::WRTMUC, None)
}

/// A one-workgroup run of `code` over `memory`, its configuration words
/// `uniforms`.
fn ran(
    code: &[Instruction],
    uniforms: &[u32],
    threads: Threads,
    memory: &mut Memory,
) -> Result<(), Fault> {
    let mut program = program(
        code,
        uniforms.iter().map(|&u| Uniform::Constant(u)).collect(),
    );
    program.threads = threads;
    run(
        &program,
        memory,
        &Supply {
            workgroups: [1, 1, 1],
            ..Supply::default()
        },
    )
}

/// A program fetching each lane's texel of a layer and writing it to the
/// next, through `wrtmuc` and the TMU's registers, as the model runs it.
#[test]
fn a_program_fetches_and_writes_texels_through_the_tmu() {
    let image = desc(Format::R32Uint, ImageDimension::D2, [16, 1, 1], 1, 2);
    let mut placed = Placed::new(image);
    placed.fill(|_, layer, [x, ..]| [if layer == 0 { 0x100 + x * 3 } else { 0 }, 0, 0, 0]);
    let range = whole(&image);
    placed.view(ViewDimension::D2Array, range, RecordKind::Texels);
    let mut code = vec![
        eidx(Dest::Reg(rf(1))),
        mov_imm(magic(Magic::Tmut), 0),
        mov_imm(magic(Magic::Tmui), 0),
        wrtmuc(),
        wrtmuc(),
        mov(magic(Magic::Tmusf), 1, Cond::Always),
        sig(Signals::LDTMU, Some(Dest::Reg(rf(2)))),
        mov(magic(Magic::Tmud), 2, Cond::Always),
        mov_imm(magic(Magic::Tmut), 0),
        mov_imm(magic(Magic::Tmui), 1),
        wrtmuc(),
        mov(magic(Magic::Tmusf), 1, Cond::Always),
    ];
    code.extend(end());
    ran(
        &code,
        &[p0(1), P1_FETCHED, p0(0)],
        Threads::Four,
        &mut placed.memory,
    )
    .expect("ran");
    let copied = Call::new(&[p0(1), P1_FETCHED])
        .with(Coordinate::T, splat(0))
        .with(Coordinate::I, splat(1))
        .run(&mut placed.memory, Issue::Fetch, lanes(index))
        .expect("fetched");
    for (lane, &word) in copied[0].iter().enumerate() {
        assert_eq!(word, 0x100 + 3 * index(lane), "lane {lane}");
    }
}

/// The TMU's queues bound what a thread may write toward one access and
/// what its lookups return before it collects them; a lookup's writes are
/// issued before a thread switch, and one instruction reads one uniform.
#[test]
fn the_tmu_s_queues_and_sequence_bound_a_program() {
    let image = desc(Format::R32Uint, ImageDimension::D3, [16, 1, 1], 1, 1);
    let mut placed = Placed::new(image);
    let range = whole(&image);
    placed.view(ViewDimension::D3, range, RecordKind::Texels);
    // Five writes toward one fetch: more than four threads' share of the
    // input queue, within two's.
    let mut five = vec![
        mov_imm(magic(Magic::Tmut), 0),
        mov_imm(magic(Magic::Tmur), 0),
        mov_imm(magic(Magic::Tmub), 0),
        mov_imm(magic(Magic::Tmuoff), 0),
        wrtmuc(),
        wrtmuc(),
        mov_imm(magic(Magic::Tmusf), 0),
        sig(Signals::LDTMU, Some(Dest::Reg(rf(2)))),
    ];
    five.extend(end());
    let config = [p0(1), P1_FETCHED];
    assert_eq!(
        ran(&five, &config, Threads::Four, &mut placed.memory),
        Err(Fault::Queue(6))
    );
    assert_eq!(
        ran(&five, &config, Threads::Two, &mut placed.memory),
        Ok(())
    );
    // Two lookups of four words each, uncollected: past four threads' share
    // of the output queue.
    let fetch = [
        mov_imm(magic(Magic::Tmut), 0),
        mov_imm(magic(Magic::Tmur), 0),
        wrtmuc(),
        wrtmuc(),
        mov_imm(magic(Magic::Tmusf), 0),
    ];
    let mut twice: Vec<Instruction> = fetch.iter().chain(&fetch).copied().collect();
    twice.extend(end());
    let config = [p0(0xf), P1_FETCHED, p0(0xf), P1_FETCHED];
    assert_eq!(
        ran(&twice, &config, Threads::Four, &mut placed.memory),
        Err(Fault::Queue(9))
    );
    // A coordinate left unissued as the thread ends.
    let mut left = vec![mov_imm(magic(Magic::Tmut), 0)];
    left.extend(end());
    assert!(matches!(
        ran(&left, &[], Threads::Four, &mut placed.memory),
        Err(Fault::Lookup(_))
    ));
    // A coordinate written twice, a fourth configuration word, and a
    // general access beside a lookup's writes.
    let mut again = vec![
        mov_imm(magic(Magic::Tmut), 0),
        mov_imm(magic(Magic::Tmut), 0),
    ];
    again.extend(end());
    assert_eq!(
        ran(&again, &[], Threads::Four, &mut placed.memory),
        Err(Fault::Lookup(1))
    );
    let mut fourth = vec![wrtmuc(), wrtmuc(), wrtmuc(), wrtmuc()];
    fourth.extend(end());
    assert_eq!(
        ran(&fourth, &[0; 4], Threads::Four, &mut placed.memory),
        Err(Fault::Lookup(3))
    );
    let mut mixed = vec![wrtmuc(), mov_imm(magic(Magic::Tmua), 0)];
    mixed.extend(end());
    assert_eq!(
        ran(&mixed, &[0], Threads::Four, &mut placed.memory),
        Err(Fault::Lookup(1))
    );
    // A general store's data written by fewer lanes than issue it.
    let mut partly = vec![
        eidx(Dest::Reg(rf(1))),
        test(1),
        mov(magic(Magic::Tmud), 1, Cond::IfA),
        mov(magic(Magic::Tmua), 0, Cond::Always),
    ];
    partly.extend(end());
    assert_eq!(
        ran(&partly, &[], Threads::Four, &mut placed.memory),
        Err(Fault::Undefined(3))
    );
    // A configuration word beside `tmuau`'s, after its load of word zero.
    let Instruction::Alu(mut both) = mov(magic(Magic::Tmuau), 0, Cond::Always) else {
        panic!("an ALU instruction");
    };
    both.signals = Signals::WRTMUC;
    let mut doubled = vec![Instruction::Alu(both)];
    doubled.extend(end());
    let load = 0xffff_ff00 | 15 << 3 | 1 << 7 | 7;
    assert_eq!(
        ran(&doubled, &[load, p0(1)], Threads::Four, &mut placed.memory),
        Err(Fault::Unmodelled(0))
    );
}
