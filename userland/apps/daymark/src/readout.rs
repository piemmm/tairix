//! What the demo says of itself over its window: how fast it runs, and how much of its scene
//! is made while that is all there is to see.

use alloc::format;
use alloc::string::String;

use tairix_abi::time::NANOS_PER_SEC_U64;
use tairix_font::BitmapFont;
use tairix_geometry::Scale;
use tairix_gpu::timing::Millis;
use tairix_raster::{Color, Surface};

/// How long what is said stands before it is said anew.
pub const STANDS_NS: u64 = NANOS_PER_SEC_U64 / 2;

/// The plate, as much of what lies behind it showing as leaves words clear over sunlit sea;
/// its words, those beside them, and how much of a bar is behind.
const PLATE: Color = Color::rgba(6, 16, 30, 176);
const WORDS: Color = Color::rgb(240, 246, 252);
const BESIDE: Color = Color::rgb(160, 184, 208);
const TRACK: Color = Color::rgba(255, 255, 255, 46);
const BEHIND: Color = Color::rgb(255, 196, 92);

/// Its lengths, in logical pixels.
const PAD: u32 = 12;
const RADIUS: u32 = 10;
const BAR: u32 = 6;
const WIDE: u32 = 300;
/// How far from the window's corner it lies.
const INSET: u32 = 16;

/// How fast the demo runs, over as long as [`STANDS_NS`].
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Speed {
    /// Tenths of a frame a second.
    pub tenths: u64,
    /// The nanoseconds a frame takes the device, and the cores.
    pub device: u64,
    /// The same.
    pub cores: u64,
    /// The triangles of the last.
    pub triangles: u64,
}

/// The frames shown since what is said was last said anew.
#[derive(Copy, Clone, Debug, Default)]
pub struct Heard {
    since: Option<u64>,
    frames: u64,
    device: u64,
    cores: u64,
}

impl Heard {
    /// Hear of a frame that took the device `device` nanoseconds and the cores `cores`, at
    /// `now`: how fast they come, each time that has been so for as long as what is said of
    /// it stands. `triangles` were drawn in it.
    pub fn hear(&mut self, (device, cores): (u64, u64), triangles: u64, now: u64) -> Option<Speed> {
        let since = *self.since.get_or_insert(now);
        self.frames += 1;
        self.device += device;
        self.cores += cores;
        let gone = now.saturating_sub(since);
        if gone < STANDS_NS {
            return None;
        }
        let frames = self.frames;
        // The first of them began the count and took none of it.
        let counted = frames.saturating_sub(1);
        let speed = Speed {
            tenths: counted.saturating_mul(10 * NANOS_PER_SEC_U64) / gone,
            device: self.device / frames,
            cores: self.cores / frames,
            triangles,
        };
        *self = Self {
            since: Some(now),
            frames: 1,
            device,
            cores,
        };
        Some(speed)
    }

    /// Nothing heard: none were shown for a while.
    pub fn forget(&mut self) {
        *self = Self::default();
    }
}

/// `count`, a comma at each thousand.
fn grouped(count: u64) -> String {
    let digits = format!("{count}");
    let mut out = String::new();
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// The size frames are drawn at, and their window's.
pub type Sizes = ((u32, u32), (u32, u32));

/// What is said of a picture of `triangles`: its size, and how many they are.
fn pictured((extent, size): Sizes, triangles: u64) -> [String; 2] {
    let mut drawn = format!("{} \u{d7} {}", size.0, size.1);
    if extent != size {
        drawn = format!("{drawn}, from {} \u{d7} {}", extent.0, extent.1);
    }
    [drawn, format!("{} triangles", grouped(triangles))]
}

/// What is said of `speed`, `cores` processor cores working each frame out.
fn told(speed: &Speed, sizes: Sizes, cores: usize) -> [String; 4] {
    let [drawn, triangles] = pictured(sizes, speed.triangles);
    let each = if cores == 1 { "core" } else { "cores" };
    [
        format!("{} frames a second", speed.tenths.saturating_add(5) / 10),
        format!(
            "GPU {} ms   CPU {} ms on {cores} {each}",
            Millis(speed.device),
            Millis(speed.cores)
        ),
        drawn,
        triangles,
    ]
}

/// How plates are drawn: in which face, at which scale.
#[derive(Copy, Clone, Debug)]
pub struct Hand {
    /// The face of its title, where it has one, and of its words.
    pub title: BitmapFont,
    /// The same.
    pub font: BitmapFont,
    /// How many pixels a logical one is.
    pub scale: Scale,
}

impl Hand {
    /// Where a plate's corner lies in a window.
    #[must_use]
    pub fn corner(&self) -> (u32, u32) {
        let inset = self.scale.scale_length(INSET);
        (inset, inset)
    }

    /// An empty plate for what is `deep` pixels deep.
    fn plate(&self, deep: u32) -> Option<Surface> {
        let length = |logical| self.scale.scale_length(logical);
        let (wide, tall) = (length(WIDE), deep + 2 * length(PAD));
        let mut plate = Surface::new(wide, tall)?;
        plate.set_round_rect(0, 0, wide, tall, length(RADIUS), PLATE);
        Some(plate)
    }

    /// Write `words` in `font`, `down` pixels below the top of what is on `plate`.
    fn line(&self, plate: &mut Surface, down: u32, (font, words): (BitmapFont, &str), ink: Color) {
        let pad = self.scale.scale_length(PAD);
        let room = plate.width().saturating_sub(2 * pad);
        let words = font.truncate_to_width(words, room);
        let (x, y) = (pad.cast_signed(), (pad + down).cast_signed());
        font.draw_text(plate, x, y, words, ink);
    }

    /// A plate saying how fast the demo runs, or none where there is no memory for it.
    #[must_use]
    pub fn speed(&self, speed: &Speed, sizes: Sizes, cores: usize) -> Option<Surface> {
        self.lines(&told(speed, sizes, cores))
    }

    /// A plate saying that the journey is held at a picture of `triangles`, or none where
    /// there is no memory for it.
    #[must_use]
    pub fn held(&self, sizes: Sizes, triangles: u64) -> Option<Surface> {
        let [drawn, triangles] = pictured(sizes, triangles);
        self.lines(&["Paused".into(), drawn, triangles])
    }

    /// A plate of `lines`, the first of them standing out.
    fn lines(&self, lines: &[String]) -> Option<Surface> {
        let each = self.font.line_height();
        let mut plate = self.plate(each * u32::try_from(lines.len()).ok()?)?;
        for (line, words) in (0..).zip(lines) {
            let ink = if line == 0 { WORDS } else { BESIDE };
            self.line(&mut plate, line * each, (self.font, words), ink);
        }
        Some(plate)
    }

    /// A plate saying that the scene is being made, `share` of it behind, or none where
    /// there is no memory for it.
    #[must_use]
    pub fn making(&self, share: f32) -> Option<Surface> {
        let length = |logical| self.scale.scale_length(logical);
        let (pad, bar) = (length(PAD), length(BAR));
        let titled = self.title.line_height();
        let mut plate = self.plate(titled + self.font.line_height() + pad + bar)?;
        self.line(&mut plate, 0, (self.title, "Daymark"), WORDS);
        let words = (self.font, "Raising the headland\u{2026}");
        self.line(&mut plate, titled, words, BESIDE);
        let (wide, top) = (plate.width() - 2 * pad, plate.height() - pad - bar);
        plate.fill_round_rect(pad, top, wide, bar, bar / 2, TRACK);
        let share = f64::from(share.clamp(0.0, 1.0)) * f64::from(wide);
        let behind = tairix_util::mathf::round_i32(share).unsigned_abs();
        if behind > 0 {
            plate.fill_round_rect(pad, top, behind.max(bar), bar, bar / 2, BEHIND);
        }
        Some(plate)
    }
}

#[cfg(test)]
#[path = "readout_tests.rs"]
mod tests;
