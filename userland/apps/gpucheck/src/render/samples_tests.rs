//! Each sampling picture held to what Vulkan defines for its lookups, worked out
//! here by the rules alone, and each way a lookup might be misread told by one.

use super::*;
use crate::render::picture::Subject;
use crate::render::rules::{self, found, hold, index, number, passes, read_as, swapped};
use crate::render::small::UNMEASURED;
use crate::tests::expected;

const PIXELS: usize = SIDE as usize * SIDE as usize;

/// A whole number as a float, exactly.
fn real(number: i64) -> f32 {
    f32::from(i16::try_from(number).expect("small"))
}

/// The whole number below `value`.
fn floor(value: f32) -> i64 {
    let floor = rules::floor(value);
    (-4096..4096).find(|&at| real(at) >= floor).expect("small")
}

/// The texel `mode` reads at `at` of an axis of `texels`: none for a border.
fn wrap(mode: AddressMode, at: i64, texels: u32) -> Option<u32> {
    let size = i64::from(texels);
    let at = match mode {
        AddressMode::Repeat => at.rem_euclid(size),
        AddressMode::MirroredRepeat => {
            let twice = at.rem_euclid(2 * size);
            twice.min(2 * size - 1 - twice)
        }
        AddressMode::ClampToEdge => at.clamp(0, size - 1),
        AddressMode::MirrorClampToEdge => at.max(-1 - at).min(size - 1),
        AddressMode::ClampToBorder if !(0..size).contains(&at) => return None,
        AddressMode::ClampToBorder => at,
    };
    u32::try_from(at).ok()
}

/// The face a direction meets, and where on it, each axis from less one to one.
fn meets(direction: [f32; 3]) -> (u16, [f32; 2]) {
    let [across, up, near] = direction;
    let [wide, tall, deep] = direction.map(f32::abs);
    let (face, on, along) = if deep >= wide && deep >= tall {
        if near > 0.0 {
            (4, [across, -up], deep)
        } else {
            (5, [-across, -up], deep)
        }
    } else if tall >= wide {
        if up > 0.0 {
            (2, [across, near], tall)
        } else {
            (3, [across, -near], tall)
        }
    } else if across > 0.0 {
        (0, [-near, -up], wide)
    } else {
        (1, [near, -up], wide)
    };
    (face, on.map(|axis| axis / along))
}

/// The channels a texel reads as, or a border: those a format lacks nought, and
/// an alpha one.
fn channels(texture: &Texture, of: Option<(u32, u32, [u32; 3])>, border: BorderColor) -> [f32; 4] {
    let Some((level, layer, at)) = of else {
        let whole = match border {
            BorderColor::TransparentBlack => [0.0; 4],
            BorderColor::OpaqueBlack => [0.0, 0.0, 0.0, 1.0],
            BorderColor::OpaqueWhite => [1.0; 4],
        };
        return if texture.holds == Holds::Bits {
            whole
        } else {
            [whole[0], 0.0, 0.0, 1.0]
        };
    };
    let own = super::number(texture, (level, layer), at);
    let red = match texture.holds {
        Holds::Numbers => real(i64::from(own) + 1),
        Holds::Levels => real(i64::from(level) + 1),
        Holds::LevelCodes => real(i64::from(level) + 1) / 255.0,
        Holds::Bits => return bits(own),
        Holds::Depths => depth(at[0]),
    };
    [red, 0.0, 0.0, 1.0]
}

fn length(by: &[f32]) -> f32 {
    by.iter().map(|by| by * by).sum::<f32>().sqrt()
}

/// How deep `cell` of `part` samples: its level of detail.
fn detail(part: &Part, cell: &Cell) -> f32 {
    use ViewDimension as V;
    let texture = &part.texture;
    let spans = spanned(texture.dimension);
    let across = real(i64::from(texture.extent[0]));
    let cube = matches!(texture.dimension, V::Cube | V::CubeArray);
    let texels = if cube { across / 2.0 } else { 1.0 };
    let sampler = &cell.sampler;
    let lengths = [&cell.across, &cell.down].map(|by| length(&by[..spans]) * texels);
    let (most, least) = (lengths[0].max(lengths[1]), lengths[0].min(lengths[1]));
    let level = match part.lookup {
        Lookup::Level => cell.from[3],
        Lookup::Sloped => (cell.from[3] * if cube { texels } else { across }).log2(),
        _ if most == 0.0 => 0.0,
        _ if sampler.max_anisotropy > 1 => {
            let many = (most / least)
                .ceil()
                .min(real(sampler.max_anisotropy.into()));
            (most / many).log2()
        }
        _ => most.log2(),
    };
    let biased = match part.lookup {
        Lookup::Biased => level + cell.from[3],
        _ => level,
    };
    (biased + sampler.lod_bias)
        .max(sampler.lod_min)
        .min(sampler.lod_max)
}

/// How many of a coordinate's axes lie in a level: the rest name a layer.
const fn spanned(dimension: ViewDimension) -> usize {
    match dimension {
        ViewDimension::D1 | ViewDimension::D1Array => 1,
        ViewDimension::D2 | ViewDimension::D2Array => 2,
        _ => 3,
    }
}

/// The layer nearest `at` of `layers`.
fn layer(at: f32, layers: u16) -> u32 {
    let at = floor(at + 0.5).clamp(0, i64::from(layers) - 1);
    u32::try_from(at).expect("a layer")
}

/// How many texels along a face of `side` lies `at`, from less one to one.
fn faced(at: f32, side: u32) -> f32 {
    f32::midpoint(at, 1.0) * real(side.into())
}

/// Whether the last of `four` passes against the depth its first reads.
fn compared(sampler: &SamplerDesc, four: [f32; 4]) -> bool {
    let held = depth(u32::try_from(floor(four[0])).expect("a column"));
    let than = four[3].partial_cmp(&held).expect("depths");
    passes(sampler.compare.expect("a comparison"), than)
}

/// What a cube of bits filters to at `direction`, on one of its edges: halfway
/// between the texels either side, those a direction a little to either reads.
fn across_an_edge(texture: &Texture, direction: [f32; 3]) -> [f32; 4] {
    let mut read = [0.0; 4];
    for axis in (0..3).filter(|&axis| direction[axis].abs() >= 1.0) {
        let mut nearer = direction;
        nearer[axis] *= 1.1;
        let (face, on) = meets(nearer);
        let side = texture.extent[0].into();
        let [x, y] = on.map(|at| u32::try_from(floor(faced(at, side))).expect("on it"));
        let texel = Some((0, face.into(), [x, y, 0]));
        let either = channels(texture, texel, BorderColor::TransparentBlack);
        read = core::array::from_fn(|channel| read[channel] + either[channel] / 2.0);
    }
    read
}

/// Where the four a lookup is given lie in level `level`: its texel along each
/// axis, and its layer.
fn lies(texture: &Texture, level: u32, four: [f32; 4]) -> ([f32; 3], u32) {
    use ViewDimension as V;
    let sizes = texels(texture, level);
    let dimension = texture.dimension;
    if matches!(dimension, V::Cube | V::CubeArray) {
        let (face, on) = meets([four[0], four[1], four[2]]);
        let cube = if dimension == V::CubeArray {
            layer(four[3], texture.layers / 6)
        } else {
            0
        };
        let [x, y] = on.map(|at| faced(at, sizes[0]));
        return ([x, y, 0.5], 6 * cube + u32::from(face));
    }
    // As far into a smaller level as into the first.
    let mut at = [0.5; 3];
    for axis in 0..spanned(dimension) {
        let of = real(sizes[axis].into()) / f32::from(texture.extent[axis]);
        at[axis] = four[axis] * of;
    }
    let in_layer = match dimension {
        V::D1Array => layer(four[1], texture.layers),
        V::D2Array => layer(four[2], texture.layers),
        _ => 0,
    };
    (at, in_layer)
}

/// What `part` reads of level `level` through `sampler`, given `four`.
fn read(part: &Part, sampler: &SamplerDesc, level: u32, four: [f32; 4]) -> [f32; 4] {
    let texture = &part.texture;
    // Every texel of the level holds the same.
    if matches!(texture.holds, Holds::Levels | Holds::LevelCodes) {
        return channels(texture, Some((level, 0, [0; 3])), sampler.border);
    }
    let sizes = texels(texture, level);
    let (mut at, in_layer) = lies(texture, level, four);
    // A face runs on into the next, but none here is read there.
    let cube = matches!(
        texture.dimension,
        ViewDimension::Cube | ViewDimension::CubeArray
    );
    let taken = |at: [i64; 3]| {
        let mut wrapped = [0; 3];
        for axis in 0..3 {
            let mode = if cube {
                AddressMode::ClampToEdge
            } else {
                sampler.address[axis]
            };
            let Some(texel) = wrap(mode, at[axis], sizes[axis]) else {
                return channels(texture, None, sampler.border);
            };
            wrapped[axis] = texel;
        }
        channels(texture, Some((level, in_layer, wrapped)), sampler.border)
    };
    // The texel each of a filter's four begins at, further by what each says.
    let gathered = |by: [[i32; 2]; 4], corners: [[i64; 2]; 4]| {
        let [x, y] = [floor(at[0] - 0.5), floor(at[1] - 0.5)];
        core::array::from_fn(|of| {
            let [right, below] = [0, 1].map(|axis| i64::from(by[of][axis]) + corners[of][axis]);
            taken([x + right, y + below, 0])[0]
        })
    };
    let round = [[0, 1], [1, 1], [1, 0], [0, 0]];
    match part.lookup {
        Lookup::Gathered => return gathered([[0; 2]; 4], round),
        Lookup::GatheredOffset(by) => return gathered([by; 4], round),
        Lookup::GatheredComputed => {
            let along = i32::try_from(floor(four[3] + 0.5)).expect("small");
            return gathered([[along, -along]; 4], round);
        }
        // Each given its own is the first of the four that begins at.
        Lookup::GatheredEach(each) => return gathered(each, [[0; 2]; 4]),
        Lookup::Offset(by) => {
            for (axis, by) in at.iter_mut().zip(by) {
                *axis += real(by.into());
            }
        }
        _ => {}
    }
    if sampler.mag_filter == tairix_gpu::Filter::Linear {
        // On an edge between two texels along one axis, in the middle of the
        // rest.
        let whole = |axis: &usize| at[*axis].fract().abs() < 0.01;
        let axis = (0..spanned(texture.dimension)).find(whole);
        let axis = axis.expect("on an edge");
        let either = [-0.5, 0.5].map(|by| {
            let mut to = at;
            to[axis] += by;
            taken(to.map(floor))
        });
        return core::array::from_fn(|channel| {
            f32::midpoint(either[0][channel], either[1][channel])
        });
    }
    taken(at.map(floor))
}

/// What `cell` of `part` reads at the pixel so far along and down it.
fn reads(part: &Part, cell: &Cell, [along, down]: [f32; 2]) -> [u32; 4] {
    let texture = &part.texture;
    let sampler = &cell.sampler;
    let four: [f32; 4] = core::array::from_fn(|axis| {
        cell.from[axis] + cell.across[axis] * along + cell.down[axis] * down
    });
    let linear = sampler.mag_filter == tairix_gpu::Filter::Linear;
    let last = real(i64::from(texture.levels) - 1);
    let level = detail(part, cell);
    let value = if part.lookup == Lookup::Compared {
        [f32::from(compared(sampler, four)), 0.0, 0.0, 1.0]
    } else if linear && texture.dimension == ViewDimension::Cube {
        across_an_edge(texture, [four[0], four[1], four[2]])
    } else if linear && texture.levels > 1 {
        // The two levels it lies between.
        let level = level.clamp(0.0, last);
        let low = level.floor();
        let [nearer, farther] = [low, (low + 1.0).min(last)].map(|at| {
            let level = u32::try_from(floor(at + 0.5)).expect("a level");
            read(part, sampler, level, four)
        });
        core::array::from_fn(|channel| {
            nearer[channel] + (farther[channel] - nearer[channel]) * (level - low)
        })
    } else {
        let nearest = floor(level.clamp(0.0, last) + 0.5).min(i64::from(texture.levels) - 1);
        read(
            part,
            sampler,
            u32::try_from(nearest).expect("a level"),
            four,
        )
    };
    let scale = texture.holds.scale();
    value.map(|channel| {
        if scale > 0.0 {
            number((channel * scale + 0.5).floor())
        } else {
            number(channel)
        }
    })
}

/// What `sampled` leaves, by the rules.
fn by_rules(sampled: &Sampled) -> Vec<[u32; 4]> {
    let mut left = vec![UNMEASURED; PIXELS];
    for part in &sampled.parts {
        for cell in &part.cells {
            let [x, y, width, height] = cell.rect;
            for (down, along) in (0..height).flat_map(|down| (0..width).map(move |x| (down, x))) {
                let at = index(SIDE, (x + along, y + down));
                assert_eq!(left[at], UNMEASURED, "{}: read twice", sampled.name);
                let place = [f32::from(along) + 0.5, f32::from(down) + 0.5];
                left[at] = reads(part, cell, place);
            }
        }
    }
    left
}

#[test]
fn each_lookup_reads_what_vulkan_defines() {
    let pictures = expected().render.expect("drawn").pictures;
    let mut seen = Vec::new();
    for sampled in sampled() {
        let rules = bytes_of(by_rules(&sampled).as_flattened());
        hold(found(&pictures, Subject::Named(sampled.name)), rules);
        seen.push(sampled.name);
    }
    assert_eq!(seen, PICTURES);
}

/// Every picture, each with what it leaves.
fn rights() -> Vec<(Sampled, Vec<[u32; 4]>)> {
    let every = sampled().into_iter();
    every
        .map(|sampled| {
            let left = by_rules(&sampled);
            (sampled, left)
        })
        .collect()
}

/// Whether some picture of `rights` differs where `misread` changes a cell or a
/// lookup.
fn told(rights: &[(Sampled, Vec<[u32; 4]>)], misread: impl Fn(&mut Part)) -> bool {
    rights.iter().any(|(right, left)| {
        let mut wrong = right.clone();
        wrong.parts.iter_mut().for_each(&misread);
        wrong.parts != right.parts && by_rules(&wrong) != *left
    })
}

#[test]
fn a_sampler_misread_is_told() {
    let rights = rights();
    let modes = [
        AddressMode::Repeat,
        AddressMode::MirroredRepeat,
        AddressMode::ClampToEdge,
        AddressMode::MirrorClampToEdge,
        AddressMode::ClampToBorder,
    ];
    for axis in 0..3 {
        for swap in swapped(&modes) {
            // Only a box has a third axis, and none is mirrored once along it.
            if axis == 2 && swap.0 == AddressMode::MirrorClampToEdge {
                continue;
            }
            assert!(
                told(&rights, |part| {
                    let deep = part.texture.dimension == ViewDimension::D3;
                    for cell in part.cells.iter_mut().filter(|_| axis < 2 || deep) {
                        read_as(&mut cell.sampler.address[axis], swap);
                    }
                }),
                "axis {axis}: {swap:?}"
            );
        }
    }
    let borders = [
        BorderColor::TransparentBlack,
        BorderColor::OpaqueBlack,
        BorderColor::OpaqueWhite,
    ];
    for swap in swapped(&borders) {
        let misread = |part: &mut Part| {
            for cell in &mut part.cells {
                read_as(&mut cell.sampler.border, swap);
            }
        };
        assert!(told(&rights, misread), "{swap:?}");
    }
    for swap in swapped(&COMPARES.map(Some)) {
        let misread = |part: &mut Part| {
            for cell in &mut part.cells {
                read_as(&mut cell.sampler.compare, swap);
            }
        };
        assert!(told(&rights, misread), "{swap:?}");
    }
    let every = |change: fn(&mut SamplerDesc)| {
        told(&rights, |part| {
            for cell in &mut part.cells {
                change(&mut cell.sampler);
            }
        })
    };
    assert!(every(|sampler| sampler.lod_bias = 0.0), "no bias");
    let finer: fn(&mut SamplerDesc) = |sampler| sampler.lod_bias = sampler.lod_bias.max(0.0);
    assert!(every(finer), "no bias below nought");
    assert!(
        every(|sampler| sampler.lod_bias = sampler.lod_bias.abs()),
        "a bias of no sign"
    );
    assert!(every(|sampler| sampler.lod_min = 0.0), "no least level");
    assert!(
        every(|sampler| sampler.lod_max = 1000.0),
        "no greatest level"
    );
    for most in [1, 2, 4] {
        let misread = |part: &mut Part| {
            for cell in &mut part.cells {
                if cell.sampler.mag_filter == tairix_gpu::Filter::Linear {
                    cell.sampler.max_anisotropy = most;
                }
            }
        };
        assert!(told(&rights, misread), "every footprint of {most}");
    }
}

#[test]
fn a_lookup_misread_is_told() {
    let rights = rights();
    let as_plain = |of: fn(&Lookup) -> bool| {
        told(&rights, |part| {
            if of(&part.lookup) {
                part.lookup = Lookup::Plain;
            }
        })
    };
    assert!(as_plain(|of| *of == Lookup::Biased), "a bias");
    assert!(as_plain(|of| matches!(of, Lookup::Offset(_))), "an offset");
    assert!(as_plain(|of| *of == Lookup::Level), "a level");
    assert!(as_plain(|of| *of == Lookup::Sloped), "slopes");
    let as_gathered = |of: fn(&Lookup) -> bool| {
        told(&rights, |part| {
            if of(&part.lookup) {
                part.lookup = Lookup::Gathered;
            }
        })
    };
    assert!(as_gathered(|of| matches!(of, Lookup::GatheredOffset(_))));
    assert!(as_gathered(|of| *of == Lookup::GatheredComputed));
    assert!(as_gathered(|of| matches!(of, Lookup::GatheredEach(_))));
    let turned = told(&rights, |part| {
        if let Lookup::GatheredEach(each) = &mut part.lookup {
            each.rotate_left(1);
        }
    });
    assert!(turned, "each texel's offset the next's");
}
