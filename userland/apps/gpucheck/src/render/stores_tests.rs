//! What fragments store held to when they are defined to run, worked out here by
//! itself, and each way a device might run them otherwise told by a picture.

use alloc::collections::{BTreeMap, BTreeSet};

use super::*;
use crate::render::rules::{covered, found, ground, hold, index, number, positions, CENTRE};
use crate::tests::expected;

const PIXELS: usize = WORDS as usize;

/// What the bands show and store, each storing as `does` says; and, where
/// `beside`, whatever lies beside a pixel of a band in its quad too.
fn bands(does: impl Fn(Stores) -> Stores, beside: bool) -> (Vec<[u32; 4]>, Vec<u32>) {
    let (mut shown, mut stored) = (ground(), vec![0u32; PIXELS]);
    let hiding = covered(SIDE, hidden().rect, CENTRE);
    for (at, asked) in (0..).zip(STORES) {
        let does = does(asked);
        let bits = 1 << at | QUADS;
        let mut store = |pixel: (u16, u16)| stored[index(SIDE, pixel)] |= bits;
        for (x, y) in covered(SIDE, band(at).rect, CENTRE) {
            let odd = (x + y) % 2 != 0;
            let hides = hiding.contains(&(x, y));
            if !(does == Stores::LeavingFirst && odd || does == Stores::Early && hides) {
                store((x, y));
            }
            if beside {
                store((x ^ 1, y));
            }
            let left_out = matches!(does, Stores::LeavingFirst | Stores::LeavingLast) && odd;
            if !left_out && !hides {
                shown[index(SIDE, (x, y))] = [bits, x.into(), y.into(), 1];
            }
        }
    }
    (shown, stored)
}

/// Quads of a draw, each by its instance, its column and its row.
type Quads = BTreeSet<(usize, u16, u16)>;

/// What a device might make of a stage asking for its tests before it runs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Runs {
    /// As it asks.
    Asked,
    /// So many of the first quads of a draw in each tile of this many pixels a
    /// side before they are tested, as a GPU drawing in tiles may.
    Started { quads: usize, tile: u16 },
    /// Every one it covers, whatever its tests say.
    Untested,
    /// Each pixel of a quad any of whose pass.
    WholeQuads,
    /// By a pixel's first sample alone.
    FirstSample,
}

/// The words `scene` leaves, its stage tested first run as `runs` says.
fn words(scene: &Scene, runs: Runs) -> Vec<u32> {
    let samples = positions(scene.samples);
    let mut depths = vec![1.0f32; PIXELS * samples.len()];
    let mut marked = vec![false; PIXELS * samples.len()];
    let mut stored = vec![0u32; PIXELS];
    for (by, places) in scene.steps() {
        let mut begun: BTreeMap<(u16, u16), Quads> = BTreeMap::new();
        for at in places.start as usize..places.end as usize {
            let Instance {
                rect,
                colour,
                depth,
            } = scene.instances[at];
            let bits = 1 << number(colour[0]) | QUADS;
            // The samples it covers of each pixel, and those that pass.
            let mut reached: BTreeMap<(u16, u16), (u8, u8)> = BTreeMap::new();
            for (sample, &into) in samples.iter().enumerate() {
                if matches!(by, By::Colour(mask) if mask >> sample & 1 == 0) {
                    continue;
                }
                for pixel in covered(SIDE, rect, into) {
                    let held = index(SIDE, pixel) * samples.len() + sample;
                    let passes = match by {
                        By::Marking => true,
                        By::First if scene.marks() => !marked[held],
                        _ => depth < depths[held],
                    };
                    let (covers, passing) = reached.entry(pixel).or_default();
                    *covers |= 1 << sample;
                    *passing |= u8::from(passes) << sample;
                    if *by == By::Marking {
                        marked[held] = true;
                    } else if passes && !scene.marks() {
                        depths[held] = depth;
                    }
                }
            }
            for (&(x, y), &(covers, passing)) in &reached {
                let quad = (x / 2, y / 2);
                let runs = match (by, runs) {
                    (By::Laid | By::Colour(_) | By::Marking, _) => false,
                    (By::Storing, _) | (By::First, Runs::Untested) => covers != 0,
                    (By::First, Runs::Asked) => passing != 0,
                    (By::First, Runs::Started { quads, tile }) => {
                        let first = begun.entry((x / tile, y / tile)).or_default();
                        let this = (at, quad.0, quad.1);
                        if first.len() < quads {
                            first.insert(this);
                        }
                        passing != 0 || first.contains(&this)
                    }
                    (By::First, Runs::WholeQuads) => reached
                        .iter()
                        .any(|(&(x, y), &(_, passing))| (x / 2, y / 2) == quad && passing != 0),
                    (By::First, Runs::FirstSample) => passing & 1 != 0,
                };
                if runs {
                    stored[index(SIDE, (x, y))] |= bits;
                }
            }
        }
    }
    stored
}

#[test]
fn each_store_lands_where_its_fragments_run() {
    let pictures = expected().render.expect("drawn").pictures;
    let (shown, stored) = bands(|stores| stores, false);
    hold(
        found(&pictures, Subject::Named(STORING)),
        bytes_of(shown.as_flattened()),
    );
    hold(found(&pictures, Subject::Named(STORED)), bytes_of(&stored));
    let mut named = vec![STORING, STORED];
    for scene in scenes() {
        let picture = found(&pictures, Subject::Named(scene.name));
        hold(picture, bytes_of(&words(&scene, Runs::Asked)));
        named.push(scene.name);
    }
    assert_eq!(named, PICTURES);
}

#[test]
fn a_store_misread_is_told() {
    let right = bands(|stores| stores, false);
    for asked in STORES {
        for does in STORES.into_iter().filter(|&does| does != asked) {
            let wrong = bands(|stores| if stores == asked { does } else { stores }, false);
            assert_ne!(wrong, right, "{asked:?} as {does:?}");
        }
    }
    let beside = bands(|stores| stores, true);
    assert_ne!(beside.1, right.1, "a quad's own beside what is drawn");
}

/// Every scene tells a stage started before its first quads are tested, in tiles
/// of any side it may be drawn in, or run whatever its tests say; one of parts
/// of quads, one run over whole ones; and one of some samples, one run by the
/// first alone.
#[test]
fn a_stage_run_before_its_tests_is_told() {
    // As many as such a GPU was seen to, over depths a program wrote.
    const STARTED: usize = 5;
    for scene in scenes() {
        let right = words(&scene, Runs::Asked);
        let told = |runs| words(&scene, runs) != right;
        assert!(told(Runs::Untested), "{}", scene.name);
        for tile in [16, 32, 64] {
            let started = Runs::Started {
                quads: STARTED,
                tile,
            };
            assert!(told(started), "{} in tiles of {tile}", scene.name);
        }
        assert_eq!(
            told(Runs::WholeQuads),
            scene.name == PARTED,
            "{}",
            scene.name
        );
        assert_eq!(
            told(Runs::FirstSample),
            scene.name == SAMPLED,
            "{}",
            scene.name
        );
    }
}
