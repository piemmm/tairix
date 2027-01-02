//! `cargo xtask surfaces` implementation.
//!
//! Daymark's rock, turf and clouds are read from pictures of one measure under
//! `userland/apps/daymark/surfaces/`, learnt from the wallpaper its scene is laid out after
//! (`surfaces/learn.rs`). The bare form learns each again and compares it byte for byte with
//! the committed file, so none drifts from what made it; `--write` writes them.

mod learn;

use std::ffi::OsString;
use std::path::Path;

use tairix_daymark::sky::ICE;
use tairix_daymark::{grain, scene, TALL};
use tairix_image::DecodeLimits;

use crate::Context;

use learn::{clouds, quilted, Grey, Overhead, Picture, Quilting};

/// Where they are committed, and the picture they are learnt from.
const SURFACES: &str = "userland/apps/daymark/surfaces";
const WALLPAPER: &str = "lib/wallpaper/assets/TAIRiX/tairix-daymark.jpg";

/// More than that picture is, across and down, in all and as it is decoded.
const LIMITS: DecodeLimits = DecodeLimits::new(8192, 8192, 1 << 26, 1 << 30);

/// How much of a pixel's red, green and blue its light is.
const LIGHT: [f32; 3] = [0.30, 0.55, 0.15];

/// A pixel across and down, and as many.
type Pixels = (usize, usize);

/// A surface as the wallpaper shows it.
struct Seen {
    file: &'static str,
    /// Where: the corner of each place and its size.
    places: &'static [(Pixels, Pixels)],
    /// How many pixels off its light and shade are evened out.
    evened: f64,
    quilting: Quilting,
}

const GROUND: [Seen; 2] = [
    Seen {
        file: "rock.grey",
        places: &[((3500, 1560), (340, 210)), ((1960, 1160), (460, 130))],
        evened: 26.0,
        quilting: Quilting {
            side: grain::SIDE,
            piece: 104,
            over: 40,
            seed: 5,
        },
    },
    Seen {
        file: "turf.grey",
        places: &[
            ((3650, 1360), (190, 150)),
            ((2840, 1122), (280, 92)),
            ((2480, 992), (150, 120)),
            ((3225, 1250), (195, 120)),
        ],
        evened: 30.0,
        quilting: Quilting {
            side: grain::SIDE,
            piece: 78,
            over: 32,
            seed: 4,
        },
    },
];

const CLOUD: &str = "cloud.grey";

/// The wallpaper's sky: its horizon and middle, and a pixel's width a metre off, are the
/// view's its scene was laid out from.
const SKY: Overhead = Overhead {
    horizon: 810.0,
    middle: 1920.0,
    pixel: 2.0 * TALL / 2160.0,
    rows: (170, 606),
    lies: ICE,
};

pub fn run(ctx: &Context, args: &[OsString]) -> Result<(), String> {
    let write = match args {
        [] => false,
        [flag] if flag == "--write" => true,
        _ => return Err("surfaces: usage: cargo xtask surfaces [--write]".to_string()),
    };
    let root = &ctx.workspace_root;
    let dir = root.join(SURFACES);
    let learnt = learnt(&root.join(WALLPAPER))?;
    if write {
        noteln!("xtask: [surfaces --write] {SURFACES}");
        return learnt.iter().try_for_each(|(file, bytes)| {
            let path = dir.join(file);
            std::fs::write(&path, bytes)
                .map_err(|e| format!("surfaces: cannot write {}: {e}", path.display()))
        });
    }
    noteln!("xtask: [surfaces] {SURFACES}");
    let drifted: Vec<&str> = learnt
        .iter()
        .filter(|(file, bytes)| std::fs::read(dir.join(file)).ok().as_ref() != Some(bytes))
        .map(|&(file, _)| file)
        .collect();
    if drifted.is_empty() {
        return Ok(());
    }
    Err(format!(
        "surfaces: under `{SURFACES}`, drifted from what the wallpaper teaches: [{}]; run \
         `cargo xtask surfaces --write` and commit the result.",
        drifted.join(", ")
    ))
}

/// Every surface the picture at `wallpaper` teaches, by its file's name.
fn learnt(wallpaper: &Path) -> Result<Vec<(&'static str, Vec<u8>)>, String> {
    let held = std::fs::read(wallpaper)
        .map_err(|e| format!("surfaces: cannot read {}: {e}", wallpaper.display()))?;
    let image = tairix_image::decode(&held, &LIMITS)
        .map_err(|e| format!("surfaces: cannot decode {}: {e:?}", wallpaper.display()))?;
    let picture = Picture {
        wide: usize::try_from(image.width()).map_err(|e| format!("surfaces: {e}"))?,
        pixels: image.pixels(),
    };
    let mut learnt: Vec<(&str, Vec<u8>)> = GROUND
        .iter()
        .map(|seen| {
            let places: Vec<Grey> = seen
                .places
                .iter()
                .map(|&(at, size)| picture.part(at, size, LIGHT).evened(seen.evened))
                .collect();
            (seen.file, quilted(&places, seen.quilting).bytes())
        })
        .collect();
    learnt.push((CLOUD, clouds(picture, &SKY, scene::CLOUDS).shares()));
    Ok(learnt)
}
