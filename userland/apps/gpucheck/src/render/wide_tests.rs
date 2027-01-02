//! The wide pictures held to what Vulkan defines for their draws, painted a
//! cell at a time by the rules alone, and each told apart where it differs.

use alloc::vec;
use alloc::vec::Vec;

use super::*;
use crate::render::rules::{
    self, every_pixel, hold, index, inside, unsigned_float, CENTRE, STANDARD,
};
use crate::tests::expected;
use crate::{agreement, compare, unheld, Answer, Difference, InPlace};

const PIXELS: usize = SIDE as usize * SIDE as usize;

/// The pixels whose point `into` each lies in `rect`.
fn covered(rect: [f32; 4], into: (f32, f32)) -> Vec<(u16, u16)> {
    rules::covered(SIDE, rect, into)
}

fn place(pixel: (u16, u16)) -> usize {
    index(SIDE, pixel)
}

/// A channel of nought or one as an eight-bit one.
fn byte(channel: f32) -> u8 {
    assert!(channel.to_bits() == 0 || channel.to_bits() == 1.0f32.to_bits());
    if channel > 0.5 {
        255
    } else {
        0
    }
}

/// The first two passes' colour, tags and depths by the rules.
fn passes() -> [Vec<u8>; 3] {
    let mut colour = vec![GROUND; PIXELS];
    let mut tags = vec![UNTAGGED; PIXELS];
    let mut depths = vec![1.0f32; PIXELS];
    let across = u32::from(VIEWED);
    let tag = |at: u32, (x, y): (u16, u16)| (at * across + u32::from(y)) * across + u32::from(x);
    for at in (0..HALVED).chain([FARTHER]) {
        let Instance {
            rect,
            colour: shade,
            depth,
        } = instance(at);
        for pixel in covered(rect, CENTRE) {
            let held = &mut depths[place(pixel)];
            let shown = if at == FARTHER {
                depth > *held
            } else {
                let nearer = depth < *held;
                if nearer {
                    *held = depth;
                }
                nearer
            };
            if shown {
                colour[place(pixel)] = shade;
                tags[place(pixel)] = tag(at, pixel);
            }
        }
    }
    for at in [PAST_INDICES, PAST_CORNERS, LAST_INDICES] {
        let Instance {
            rect,
            colour: shade,
            ..
        } = instance(at);
        let [left, top, width, height] = rect;
        for (x, y) in covered(rect, CENTRE) {
            let along = (f32::from(x) + 0.5 - left) / width + (f32::from(y) + 0.5 - top) / height;
            assert!((along - 1.0).abs() > 1e-4, "a centre on the diagonal");
            if along < 1.0 {
                // The record draws its buffer's first instance.
                let number = if at == PAST_INDICES { 0 } else { at };
                colour[place((x, y))] = shade;
                tags[place((x, y))] = tag(number, (x, y));
            }
        }
    }
    for pixel in every_pixel(SIDE).filter(|&pixel| inside(PART, pixel)) {
        colour[place(pixel)] = PART_GROUND;
    }
    for at in 0..SECOND {
        let Instance {
            rect,
            colour: shade,
            depth,
        } = instance(at);
        let depth = depth * NEARER_DEPTH;
        for pixel in covered(rect, CENTRE) {
            let held = &mut depths[place(pixel)];
            if !inside(PART, pixel) || depth >= *held {
                continue;
            }
            *held = depth;
            tags[place(pixel)] = tag(at, pixel);
            for (channel, more) in colour[place(pixel)].iter_mut().zip(shade) {
                *channel = (*channel + more).min(1.0);
            }
        }
    }
    [
        colour
            .iter()
            .flatten()
            .map(|&channel| byte(channel))
            .collect(),
        tags.iter().flat_map(|tag| tag.to_le_bytes()).collect(),
        depths
            .iter()
            .flat_map(|depth| depth.to_le_bytes())
            .collect(),
    ]
}

/// The averaged picture by the rules: half floats, each a mean of four of
/// nought and one. Where its samples are not `kept`, a nearer rectangle hides
/// what its cells would show.
fn averaged(kept: bool) -> Vec<u8> {
    let [first, _, part] = SAMPLED_GROUNDS;
    let mut samples = vec![[part; 4]; PIXELS];
    let mut depths = vec![[1.0f32; 4]; PIXELS];
    let nearer = (!kept).then_some(FARTHER);
    for at in nearer.into_iter().chain(HALVED..MIXED) {
        let Instance {
            rect,
            colour,
            depth,
        } = instance(at);
        for (sample, into) in STANDARD.into_iter().enumerate() {
            for pixel in covered(rect, into) {
                let held = &mut depths[place(pixel)][sample];
                if kept || depth < *held {
                    *held = depth;
                    samples[place(pixel)][sample] = colour;
                }
            }
        }
    }
    let half = |channel: f32| match channel.to_bits() {
        0 => 0u16,
        bits => u16::try_from((bits >> 13) - (112 << 10)).expect("a half"),
    };
    every_pixel(SIDE)
        .flat_map(|pixel| {
            let mean: [f32; 4] = if inside(AVERAGED_PART, pixel) {
                let held = samples[place(pixel)];
                core::array::from_fn(|channel| held.iter().map(|s| s[channel]).sum::<f32>() / 4.0)
            } else {
                first
            };
            mean.map(half)
        })
        .flat_map(u16::to_le_bytes)
        .collect()
}

/// The mixed targets by the rules: each write held to what its format holds
/// before the next adds to it.
fn mixed() -> [Vec<u8>; 3] {
    let side = usize::from(MIXED_SIDE);
    let mut held = MIXED_GROUNDS.map(|ground| vec![ground; side * side]);
    let mut write = |[left, top, width, height]: [f32; 4], colour: [f32; 4]| {
        let rect = [left + MIXED_FROM, top + MIXED_FROM, width, height];
        for (x, y) in rules::covered(MIXED_SIDE, rect, CENTRE) {
            let at = usize::from(y) * side + usize::from(x);
            let [ten, eleven, singles] = &mut held;
            for (channel, more) in ten[at].iter_mut().zip(colour) {
                *channel = (*channel + more.min(1.0)).min(1.0);
            }
            for (channel, more) in eleven[at].iter_mut().zip(colour) {
                *channel += more;
            }
            singles[at] = colour;
        }
    };
    for moved in [0.0, MIXED_SHIFT] {
        for at in MIXED..FARTHER {
            let Instance { rect, colour, .. } = instance(at);
            let [left, top, width, height] = rect;
            write([left + moved, top + moved, width, height], colour);
        }
    }
    // Points a pixel wide: the unit square's second corner, its third, and its
    // first for every index past those.
    let Instance { rect, colour, .. } = instance(POINTS);
    let [left, top, width, height] = rect;
    for at in 0..POINTS_DRAWN {
        let (x, y) = match at {
            0 => (left + width, top),
            1 => (left, top + height),
            _ => (left, top),
        };
        write([x - 0.5, y - 0.5, 1.0, 1.0], colour);
    }
    let [ten, eleven, singles] = &held;
    let ten = ten.iter().flat_map(|[r, g, b, a]| {
        let code = |channel: f32, most: u32| if byte(channel) == 0 { 0 } else { most };
        let word = code(*r, 1023) | code(*g, 1023) << 10 | code(*b, 1023) << 20 | code(*a, 3) << 30;
        word.to_le_bytes()
    });
    let eleven = eleven.iter().flat_map(|[r, g, b, _]| {
        let word =
            unsigned_float(*r, 6) | unsigned_float(*g, 6) << 11 | unsigned_float(*b, 5) << 22;
        word.to_le_bytes()
    });
    let singles = singles
        .iter()
        .flatten()
        .flat_map(|channel| channel.to_le_bytes());
    [ten.collect(), eleven.collect(), singles.collect()]
}

fn wide(answer: &mut Answer) -> &mut Vec<Picture> {
    &mut answer.render.as_mut().expect("drawn").pictures
}

/// Only the wide work's pictures.
fn alone(answer: &mut Answer) -> &mut Vec<Picture> {
    let pictures = wide(answer);
    pictures.retain(|picture| {
        PICTURES
            .iter()
            .any(|name| picture.of == Subject::Named(name))
    });
    pictures
}

#[test]
fn the_wide_work_leaves_what_vulkan_defines_for_its_draws() {
    let left = alone(&mut expected()).clone();
    let [colour, tags, depths] = passes();
    let [ten, eleven, singles] = mixed();
    let [kept, unkept] = [true, false].map(averaged);
    let rules = [colour, tags, depths, kept, unkept, ten, eleven, singles];
    let names: Vec<_> = left.iter().map(|picture| picture.of).collect();
    assert_eq!(names, PICTURES.map(Subject::Named), "every picture");
    for (left, rules) in left.iter().zip(&rules) {
        let len = usize::from(left.side).pow(2) * left.sample_bytes as usize;
        assert_eq!(left.bytes.len(), len, "{}", left.of);
        hold(left, rules.clone());
    }
}

/// Every rule the pictures rest on leaves its mark in them: cells hidden and
/// shown in both layers, the farther rectangle seen, the part's clear and its
/// cells, pixels averaged of unlike samples, and channels held at one.
#[test]
fn the_wide_pictures_show_every_rule_they_ask_of() {
    let [_, tags, _] = passes();
    let shown = |range: Range<u32>| {
        let (words, _) = tags.as_chunks::<4>();
        let each = u32::from(VIEWED).pow(2);
        words
            .iter()
            .filter(|word| range.contains(&(u32::from_le_bytes(**word) / each)))
            .count()
    };
    let layer = LAYER as usize * 16;
    for seen in [shown(0..SECOND), shown(SECOND..HALVED)] {
        assert!((layer / 8..layer).contains(&seen), "{seen} of {layer}");
    }
    for lone in [FARTHER, PAST_CORNERS, LAST_INDICES] {
        assert!(shown(lone..lone + 1) > 100, "{lone}");
    }
    let [averages, behind] = [true, false].map(averaged);
    let quarter = 0x3400u16.to_le_bytes();
    assert!(averages.chunks(2).filter(|half| **half == quarter).count() > 100);
    assert!(behind.chunks(2).filter(|half| **half == quarter).count() > 100);
    let hidden = averages.chunks(8).zip(behind.chunks(8));
    assert!(hidden.filter(|(shown, hidden)| shown != hidden).count() > 100);
    let added = (0..LAYER).map(|at| instance(MIXED + at).colour[1]);
    assert!(added.filter(|channel| *channel > 1.0).count() > 100);
}

/// Each picture that differs is told by how many of its texels do, where they
/// lie and what the first of them reads.
#[test]
fn a_wide_picture_differing_is_told_by_its_texels() {
    let expected = expected();
    let mut answered = expected.clone();
    let pictures = wide(&mut answered);
    let at = |x: usize, y: usize| y * usize::from(SIDE) + x;
    pictures[1].bytes[at(9, 200) * 4] ^= 1;
    for (x, y) in [(5, 7), (240, 11), (3, 11), (4, 90)] {
        pictures[3].bytes[at(x, y) * 8 + 3] ^= 1;
    }
    let found = compare(&answered, &expected);
    let [Difference::Picture {
        of: Subject::Named("the wide picture of tags"),
        texels: lone,
        ..
    }, averaged] = &found[..]
    else {
        panic!("both pictures: {found:?}");
    };
    assert_eq!((lone.count, lone.first), (1, (9, 200)));
    assert_eq!((&lone.columns, &lone.rows), (&(9..=9), &(200..=200)));
    assert_eq!(
        alloc::format!("{averaged}"),
        "the wide averaged picture differs at 4 of its texels, in columns 3 to 240 of rows 7 to \
         90: the first, (5, 7), reads 00 00 00 3d 00 00 00 3c where the software device left \
         00 00 00 3c 00 00 00 3c"
    );
}

/// A device not stating what a picture's formats are used for is held to the
/// rest, and said to be held to no more.
#[test]
fn a_device_is_held_to_the_wide_pictures_it_states() {
    let expected = expected();
    let mut fewer = expected.clone();
    wide(&mut fewer).retain(|picture| {
        let mut unmade = PICTURES[3..].iter();
        !unmade.any(|name| picture.of == Subject::Named(name))
    });
    assert_eq!(compare(&fewer, &expected), []);
    assert_eq!(unheld(&fewer), PICTURES[3..]);
    assert!(agreement(&fewer, InPlace::Right).contains("not held to the wide averaged picture"));
}
