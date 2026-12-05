//! The software device every conformance case runs a committed pass on, and
//! the pictures and words the cases are drawn from.

use tairix_fuzzseed::Prng;
use tairix_gpu::testing::compute::SoftwareGpu;
use tairix_gpu::DEFAULT_SUBGROUP_SIZE;
use tairix_raster::{Pixel, Surface};
use tairix_spirv::{Admitted, Module};

/// The software device every pass runs on.
pub(crate) type Gpu = SoftwareGpu;

pub(crate) fn gpu() -> Gpu {
    SoftwareGpu::new(DEFAULT_SUBGROUP_SIZE).expect("a software device")
}

/// Run the committed pass `spirv` over `buffers`, the one at each index bound
/// there, with `push` as its push constants and `dispatched` workgroups:
/// what each buffer holds afterwards.
pub(crate) fn run(
    gpu: &Gpu,
    spirv: &[u8],
    push: &[u32],
    buffers: &[&[u32]],
    dispatched: [u32; 3],
) -> Vec<Vec<u32>> {
    let admitted = Admitted::new(Module::decode(spirv).expect("decoded")).expect("admitted");
    gpu.run(admitted, push, buffers, dispatched).expect("ran")
}

pub(crate) fn word(pixel: Pixel) -> u32 {
    u32::from_le_bytes([pixel.r, pixel.g, pixel.b, pixel.a])
}

pub(crate) fn pixel(word: u32) -> Pixel {
    let [r, g, b, a] = word.to_le_bytes();
    Pixel { r, g, b, a }
}

/// A premultiplied pixel, its alpha at either extreme a third of the time.
pub(crate) fn premultiplied(rng: &mut Prng) -> Pixel {
    let a = rng.edge_biased_u8();
    let mut channel = || u8::try_from(rng.below(usize::from(a) + 1)).unwrap_or(a);
    Pixel {
        r: channel(),
        g: channel(),
        b: channel(),
        a,
    }
}

pub(crate) fn picture(rng: &mut Prng, width: u32, height: u32) -> Surface {
    let mut surface = Surface::new(width, height).expect("a surface");
    // A smooth field under noise, so the blur has gradients to keep.
    let (dx, dy) = (rng.next_u8(), rng.next_u8());
    for (at, slot) in surface.pixels_mut().iter_mut().enumerate() {
        let at = u32::try_from(at).expect("small");
        let (x, y) = (at % width, at / width);
        *slot = if rng.below(3) == 0 {
            premultiplied(rng)
        } else {
            let level = u8::try_from((x * u32::from(dx) + y * u32::from(dy)) % 256).unwrap_or(0);
            Pixel {
                r: level,
                g: level / 2,
                b: 255 - level,
                a: 255,
            }
        };
    }
    surface
}

pub(crate) fn words(surface: &Surface) -> Vec<u32> {
    surface.pixels().iter().copied().map(word).collect()
}

/// A seeded generator for the case `name`.
pub(crate) fn rng(name: &str) -> Prng {
    Prng::new(tairix_fuzzseed::start(name, tairix_fuzzseed::FUZZ_SEED_ENV))
}

/// A number in `low..=high`.
pub(crate) fn between(rng: &mut Prng, low: u32, high: u32) -> u32 {
    low + u32::try_from(rng.at_most(usize::try_from(high - low).expect("small"))).expect("small")
}

/// A pixel a client may present: premultiplied, or now and then one whose
/// colour passes its alpha, nought included.
pub(crate) fn presented(rng: &mut Prng) -> Pixel {
    if rng.below(6) == 0 {
        Pixel {
            r: rng.next_u8(),
            g: rng.next_u8(),
            b: rng.next_u8(),
            a: [0, 1, 7][rng.below(3)],
        }
    } else {
        premultiplied(rng)
    }
}
