//! The grade: how each hour's light is brought to the screen.
//!
//! A look is a whole rendering of light, from how it falls on the scene to what a screen is
//! sent, worked out once for every colour a table's places stand for; the finishing program
//! reads a pixel's from between them. The hours pass into one another by the height of the
//! sun, each table into the next.

use alloc::vec::Vec;

use tairix_colour::linear_to_srgb;
use tairix_noise::smoothstep;
use tairix_parallel::{for_each_band, JobRunner};
use tairix_util::fallible;
use tairix_util::mathf::{self, clamp, fmax, fmin, real};
use tairix_util::space::Vec3;

use crate::Refused;

/// The places a side of a table.
pub(crate) const SIDE: usize = 32;
const PLACES: usize = SIDE * SIDE * SIDE;

/// The doublings of light a table's sides span, and the least light it tells from none.
pub(crate) const DOUBLINGS: f64 = 14.0;
pub(crate) const FAINTEST: f64 = 1.0 / 1024.0;

/// A colour as it is worked on.
type Rgb = [f64; 3];

fn bright([red, green, blue]: Rgb) -> f64 {
    Vec3::new(red, green, blue).luminance()
}

/// The light of a grey card in the sun, about which contrast turns.
const GREY: f64 = 0.18;

/// One hour's rendering.
struct Look {
    /// What the light is taken for white by.
    white: Rgb,
    /// How far light is drawn apart from grey: one leaves it.
    contrast: f64,
    /// How far colours are drawn from grey, and how much more those neither dull nor full.
    colour: f64,
    vivid: f64,
    /// What is added of each part to a colour as it is the blue of sea and sky, and as it is
    /// the green of turf; and how far turf is drawn to grey.
    blues: Rgb,
    greens: Rgb,
    sere: f64,
    /// What is laid over the shades and over the lights.
    shades: Rgb,
    lights: Rgb,
}

/// Light as it is, by the film's curve alone.
const PLAIN: Look = Look {
    white: [1.0; 3],
    contrast: 1.0,
    colour: 1.0,
    vivid: 0.0,
    blues: [0.0; 3],
    greens: [0.0; 3],
    sere: 0.0,
    shades: [0.0; 3],
    lights: [0.0; 3],
};

/// The looks in the order the sun sinks through them: where it stands as each is whole, by
/// the sine of its height.
const HOURS: [(f64, Look); 4] = [
    // Clear day: azure over teal, and turf between olive and gold.
    (
        0.34,
        Look {
            white: [1.01, 1.0, 0.985],
            contrast: 1.03,
            colour: 1.02,
            vivid: 0.14,
            blues: [-0.24, -0.08, 0.28],
            greens: [-0.055, -0.050, 0.010],
            sere: 0.26,
            shades: [0.004, 0.010, 0.022],
            lights: [0.014, 0.006, -0.012],
        },
    ),
    // The golden hour: amber lights over blue shades.
    (
        0.07,
        Look {
            white: [1.00, 1.0, 1.04],
            contrast: 1.05,
            colour: 0.93,
            vivid: 0.10,
            blues: [-0.08, -0.02, 0.10],
            greens: [-0.012, -0.012, 0.0],
            sere: 0.20,
            shades: [0.000, 0.006, 0.034],
            lights: [0.024, 0.006, -0.014],
        },
    ),
    // Dusk: rose over violet.
    (
        -0.07,
        Look {
            white: [1.02, 0.985, 1.03],
            contrast: 1.04,
            colour: 1.00,
            vivid: 0.12,
            blues: [0.02, -0.06, 0.08],
            greens: [-0.012, -0.012, 0.0],
            sere: 0.20,
            shades: [0.010, 0.000, 0.034],
            lights: [0.026, -0.002, -0.004],
        },
    ),
    // Night: cool and drained, as an eye has it, its lamps warm.
    (
        -0.22,
        Look {
            white: [0.95, 0.99, 1.06],
            contrast: 1.04,
            colour: 0.80,
            vivid: 0.06,
            blues: [-0.10, 0.34, 0.30],
            greens: [-0.34, 0.00, 0.13],
            sere: 0.20,
            shades: [-0.004, 0.006, 0.026],
            lights: [0.040, 0.000, -0.140],
        },
    ),
];

/// Narkowicz's fit of the curve the ACES system shows light by.
fn film(light: f64) -> f64 {
    let light = light * 0.75;
    clamp(
        light * (light * 2.51 + 0.03) / (light * (light * 2.43 + 0.59) + 0.14),
        0.0,
        1.0,
    )
}

impl Look {
    /// What a screen is sent of `light`.
    fn shows(&self, light: Rgb) -> Rgb {
        let drawn = core::array::from_fn(|part| {
            let light = light[part] * self.white[part];
            GREY * mathf::power(light / GREY, self.contrast)
        });
        // The film's curve drains what it holds back of a bright colour and turns its hue;
        // some of it is held back whole.
        let whole = bright(drawn);
        let held = film(whole) / fmax(whole, 1e-9);
        let shown = drawn.map(|part: f64| {
            let kept = fmin(part * held, 1.0);
            film(part) * 0.72 + kept * 0.28
        });
        let grey = bright(shown);
        let most = shown.iter().copied().fold(0.0, fmax);
        let least = shown.iter().copied().fold(1.0, fmin);
        let full = most - least;
        let colour = self.colour + self.vivid * full * (1.0 - full) * 4.0;
        // How much of sea and sky there is in it, and of turf.
        let [red, green, blue] = shown.map(|part| part / fmax(most, 1e-9));
        let blues = fmax(fmin(green, blue) - red, 0.0);
        let greens = clamp((green - fmax(red * 0.72, blue)) * 2.2, 0.0, 1.0);
        // As bright as it is seen, so the dark is turned as far as the light.
        let seen = linear_to_srgb(clamp(grey, 0.0, 1.0));
        let colour = colour * (1.0 - greens * self.sere);
        // A tint lies over the shades but not over black, and over the lights to white itself,
        // which a lamp in the night is as warm as.
        let shade = grey * (1.0 - grey) * (1.0 - grey) * 6.75;
        let light = grey * grey;
        core::array::from_fn(|part| {
            let drawn = grey + (shown[part] - grey) * colour;
            let encoded = linear_to_srgb(clamp(drawn, 0.0, 1.0));
            let tint = self.shades[part] * shade
                + self.lights[part] * light
                + (self.blues[part] * blues + self.greens[part] * greens) * seen;
            clamp(encoded + tint, 0.0, 1.0)
        })
    }
}

/// The light `place` along a side of a table stands for.
fn stands_for(place: usize) -> f64 {
    let share = real(place) / real(SIDE - 1);
    (mathf::exp2(share * DOUBLINGS) - 1.0) * FAINTEST
}

/// A table: what each place shows, to sixteen bits.
type Table = Vec<[u16; 3]>;

/// The grade's tables: [`PLAIN`]'s, then each hour's.
#[derive(Debug)]
pub(crate) struct Grades {
    tables: Vec<Table>,
}

/// What is shown by: so much of the way, of [`STEPS`], from one table to another.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Mixed {
    from: usize,
    to: usize,
    share: u32,
}

/// The steps one table passes into the next by.
const STEPS: u32 = 256;

impl Mixed {
    /// What shows light ungraded.
    pub(crate) const PLAIN: Self = Self {
        from: 0,
        to: 0,
        share: 0,
    };

    /// What shows the scene with the sun as high as the sine `height`.
    pub(crate) fn at(height: f64) -> Self {
        let past = HOURS.iter().take_while(|hour| hour.0 > height).count();
        let Some(from) = past.checked_sub(1).filter(|_| past < HOURS.len()) else {
            let whole = 1 + past.min(HOURS.len() - 1);
            return Self {
                from: whole,
                to: whole,
                share: 0,
            };
        };
        let share = smoothstep(HOURS[from].0, HOURS[past].0, height);
        Self {
            from: 1 + from,
            to: 1 + past,
            share: mathf::round_i32(share * f64::from(STEPS)).unsigned_abs(),
        }
    }
}

impl Grades {
    /// Every table, worked out on the cores of `runner`.
    ///
    /// # Errors
    ///
    /// [`Refused::Memory`] where there is no room for them.
    pub(crate) fn new(runner: &dyn JobRunner) -> Result<Self, Refused> {
        let mut tables = Vec::new();
        let looks = core::iter::once(&PLAIN).chain(HOURS.iter().map(|hour| &hour.1));
        for look in looks {
            let mut table = fallible::filled(PLACES, [0; 3]).ok_or(Refused::Memory)?;
            for_each_band(runner, &mut table, (0, SIDE), &|row, places| {
                let (blue, green) = (row / SIDE, row % SIDE);
                for (red, place) in places.iter_mut().enumerate() {
                    let light = [red, green, blue].map(stands_for);
                    *place = look.shows(light).map(|part| {
                        let whole = mathf::round_i32(part * f64::from(u16::MAX));
                        u16::try_from(whole).unwrap_or(u16::MAX)
                    });
                }
            });
            fallible::try_push(&mut tables, table)?;
        }
        Ok(Self { tables })
    }

    /// `mixed`'s table into `out`, each place's three parts of ten bits in a word.
    ///
    /// # Errors
    ///
    /// [`Refused::Memory`] where there is no room for it.
    pub(crate) fn lay(&self, mixed: Mixed, out: &mut Vec<[u8; 4]>) -> Result<(), Refused> {
        out.clear();
        out.try_reserve_exact(PLACES)?;
        let (from, to) = (&self.tables[mixed.from], &self.tables[mixed.to]);
        out.extend(from.iter().zip(to).map(|(from, to)| {
            let part = |at: usize| {
                let (from, to) = (u32::from(from[at]), u32::from(to[at]));
                // Of sixteen bits, and the eight of the share, ten are kept.
                let held = from * (STEPS - mixed.share) + to * mixed.share;
                ((held >> 8) * 1023 + 32_767) / 65_535
            };
            (part(0) | part(1) << 10 | part(2) << 20 | 3 << 30).to_le_bytes()
        }));
        Ok(())
    }
}

#[cfg(test)]
#[path = "grade_tests.rs"]
mod tests;
