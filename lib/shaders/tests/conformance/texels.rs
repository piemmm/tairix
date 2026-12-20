//! Every texel move run on the software device: each program moving a region
//! drawn from the run's seed between the sides it names — rows of texel
//! buffers, the layers of a 2D image's level, the slices of a 3D image's —
//! bit for bit, keeping the bits a 32-bit move keeps, and touching nothing
//! past its region.

use tairix_fuzzseed::Prng;
use tairix_gpu::testing::compute::{image_bytes, texel_byte, Given, GivenImage, Held};
use tairix_gpu::{
    Aspects, Extent3d, Format, ImageDesc, ImageDimension, ImageRange, ImageUsage, ImageViewDesc,
    SampleType, ViewDimension,
};
use tairix_shaders::texels::{Move, Push, Side, Texel, SET};
use tairix_spirv::{Admitted, Module};

use super::device::{between, gpu, rng};

const fn format(texel: Texel) -> Format {
    match texel {
        Texel::R8 => Format::R8Uint,
        Texel::R16 => Format::R16Uint,
        Texel::R32 => Format::R32Uint,
        Texel::Rg32 => Format::Rg32Uint,
        Texel::Rgba32 => Format::Rgba32Uint,
    }
}

const fn bytes(texel: Texel) -> usize {
    match texel {
        Texel::R8 => 1,
        Texel::R16 => 2,
        Texel::R32 => 4,
        Texel::Rg32 => 8,
        Texel::Rgba32 => 16,
    }
}

/// One side of a move as a run is given it.
enum Placed {
    /// A texel buffer's words and the move's words for it.
    Row { words: Vec<u32>, push: [u32; 4] },
    /// An image, the view the move sees, its texels, and the level its view
    /// begins at, the first layer seen and where the region starts in both.
    Image {
        image: GivenImage,
        level: u32,
        layer: u32,
        origin: [u32; 3],
    },
}

impl Placed {
    /// A side of `side` of random texels holding a region of `extent` of
    /// `texel`s somewhere within it.
    fn new(rng: &mut Prng, side: Side, texel: Texel, extent: [u32; 3]) -> Self {
        let [width, height, depth] = extent;
        if side == Side::Row {
            let step = 1;
            let row = width + between(rng, 0, 3);
            let image = row * height + between(rng, 0, 5);
            let base = between(rng, 0, 3);
            let elements = base + (depth - 1) * image + (height - 1) * row + width + 2;
            let mut words = vec![0; (elements as usize * bytes(texel)).div_ceil(4)];
            for word in &mut words {
                *word = rng.next_u32();
            }
            return Self::Row {
                words,
                push: [base, step, row, image],
            };
        }
        let level = between(rng, 0, 1);
        let origin = [between(rng, 0, 2), between(rng, 0, 2), between(rng, 0, 1)];
        let slack = [between(rng, 0, 2), between(rng, 0, 2), between(rng, 0, 2)];
        let fit = |axis: usize, length: u32| (length + origin[axis] + slack[axis]) << level;
        let (dimension, view, layers, slices, layer) = if side == Side::Layers {
            let layer = between(rng, 0, 1);
            (
                ImageDimension::D2,
                ViewDimension::D2Array,
                origin[2] + depth,
                1,
                layer,
            )
        } else {
            (ImageDimension::D3, ViewDimension::D3, 1, fit(2, depth), 0)
        };
        let desc = ImageDesc {
            dimension,
            format: format(texel),
            extent: Extent3d {
                width: fit(0, width),
                height: fit(1, height),
                depth: slices,
            },
            mip_levels: level + 1,
            array_layers: layer + layers,
            samples: 1,
            usage: ImageUsage::SAMPLED
                .with(ImageUsage::STORAGE)
                .with(ImageUsage::TRANSFER_SRC)
                .with(ImageUsage::TRANSFER_DST),
        };
        let mut texels = vec![0; image_bytes(&desc).expect("sized")];
        rng.fill(&mut texels);
        let view = ImageViewDesc {
            format: desc.format,
            dimension: view,
            range: ImageRange {
                aspects: Aspects::COLOR,
                base_level: level,
                levels: 1,
                base_layer: layer,
                layers,
            },
        };
        Self::Image {
            image: GivenImage {
                desc,
                view,
                texels,
                sample: SampleType::Uint,
                sampler: None,
            },
            level,
            layer,
            origin,
        }
    }

    fn given(&self, texel: Texel) -> Given {
        match self {
            Self::Row { words, .. } => Given::TexelBuffer(format(texel), words.clone()),
            Self::Image { image, .. } => Given::Image(image.clone()),
        }
    }

    /// Its words for the move.
    const fn push(&self) -> [u32; 4] {
        match self {
            Self::Row { push, .. } => *push,
            Self::Image { origin, .. } => [origin[0], origin[1], origin[2], 0],
        }
    }

    /// Its bytes before the move.
    fn bytes(&self) -> Vec<u8> {
        match self {
            Self::Row { words, .. } => words.iter().flat_map(|w| w.to_le_bytes()).collect(),
            Self::Image { image, .. } => image.texels.clone(),
        }
    }

    /// The byte texel `place` of the region lies at among its bytes.
    fn at(&self, texel: Texel, [x, y, z]: [u32; 3]) -> usize {
        match self {
            Self::Row {
                push: [base, step, row, image],
                ..
            } => (base + x * step + y * row + z * image) as usize * bytes(texel),
            Self::Image {
                image,
                level,
                layer,
                origin,
            } => {
                let place = [origin[0] + x, origin[1] + y, origin[2] + z];
                if image.desc.dimension == ImageDimension::D3 {
                    texel_byte(&image.desc, *level, 0, place).expect("within")
                } else {
                    let within = [place[0], place[1], 0];
                    texel_byte(&image.desc, *level, layer + place[2], within).expect("within")
                }
            }
        }
    }
}

/// `moves` run once over a region drawn from `rng`, held to the bytes it
/// should leave.
fn holds(rng: &mut Prng, moves: Move, spirv: &[u8]) {
    let extent = [between(rng, 1, 13), between(rng, 1, 11), between(rng, 1, 3)];
    let extent = if moves.from == Side::Row && moves.to == Side::Row {
        [between(rng, 1, 150), 1, extent[2]]
    } else {
        extent
    };
    let (from, to) = (
        Placed::new(rng, moves.from, moves.texel, extent),
        Placed::new(rng, moves.to, moves.texel, extent),
    );
    let keep = match (moves.texel, rng.below(3)) {
        (Texel::R32, 0) => 0xffff_ff00,
        (Texel::R32, 1) => rng.next_u32(),
        _ => 0,
    };
    let push = Push {
        from: from.push(),
        to: to.push(),
        extent: [extent[0], extent[1]],
        keep,
    };
    let workgroup = moves.workgroup();
    let groups = [
        extent[0].div_ceil(workgroup[0]),
        extent[1].div_ceil(workgroup[1]),
        extent[2],
    ];
    let admitted = Admitted::new(Module::decode(spirv).expect("decoded")).expect("admitted");
    let held = gpu()
        .run_given(
            admitted,
            &push.words(),
            &[vec![from.given(moves.texel)], vec![to.given(moves.texel)]],
            groups,
        )
        .expect("ran");
    let (source, mut expected) = (from.bytes(), to.bytes());
    let n = bytes(moves.texel);
    for z in 0..extent[2] {
        for y in 0..extent[1] {
            for x in 0..extent[0] {
                let (read, written) = (
                    from.at(moves.texel, [x, y, z]),
                    to.at(moves.texel, [x, y, z]),
                );
                let mut carried = source[read..read + n].to_vec();
                if keep != 0 {
                    let old = u32::from_le_bytes(
                        expected[written..written + 4].try_into().expect("word"),
                    );
                    let new = u32::from_le_bytes(carried[..].try_into().expect("word"));
                    carried = ((old & keep) | (new & !keep)).to_le_bytes().to_vec();
                }
                expected[written..written + n].copy_from_slice(&carried);
            }
        }
    }
    let left = match &held[1][..] {
        [Held::Words(words)] => words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        [Held::Texels(texels)] => texels.clone(),
        other => panic!("{moves:?} left {other:?}"),
    };
    assert_eq!(
        left, expected,
        "{moves:?} over {extent:?}, keeping {keep:#x}"
    );
}

#[test]
fn every_move_carries_its_region_bit_for_bit_and_nothing_else() {
    let mut rng = rng("texels");
    for texels in SET {
        for _ in 0..3 {
            holds(&mut rng, texels.moves, texels.spirv);
        }
    }
}
