//! The sea: waves of the sizes and ways a wind raises, every one of them moved on and all
//! of them summed for each frame, on every core.
//!
//! The waves are kept by wavenumber as Tessendorf has them ("Simulating Ocean Water", 2001),
//! in three squares each repeating over a length of its own, so no repeat shows, and each
//! holding the waves of its share of the lengths: only the wavenumbers that hold any are kept
//! or gone through. A square is summed by a Fourier transform of its columns and then of its
//! rows, eight at a time. How high the waves of each length stand and which way they run is
//! JONSWAP's spectrum (Hasselmann and others, 1973) spread about the wind as Mitsuyasu
//! measured (1975).
//!
//! Every wave comes round after [`PERIOD`] seconds, as whoever looks at the sea does.

use alloc::vec::Vec;
use core::f64::consts::{PI, TAU};

use tairix_fourier::{frequency, Complex, Fourier, Lanes};
use tairix_mix::{mix32, next_key, unit};
use tairix_parallel::{for_each_drawn, JobRunner};
use tairix_util::fallible;
use tairix_util::mathf::{
    self, fmax, fmin, from_half, half_within, hypot, power, real, signed_byte, single,
};

use crate::Refused;

/// The seconds after which the sea is as it was.
pub const PERIOD: f64 = 120.0;

/// How many squares of waves there are, and how many of them lift the water rather than
/// only tilting it.
pub const SQUARES: usize = 3;
/// Those that lift it.
pub const LIFTING: usize = 2;

/// The metres each square repeats over: none a whole part of another.
pub const LENGTHS: [f64; SQUARES] = [287.0, 47.0, 9.1];

/// How many waves of its own length a square leaves to the one before.
const SHARED: f64 = 3.0;

/// How far the crests are drawn together.
const CHOP: f32 = 1.15;

/// The columns, or rows, one core transforms at a time.
const LANES: usize = 8;

const GRAVITY: f64 = 9.81;

/// The shortest waves a breeze raises, in metres, and how much each doubling of the length
/// from there to the shortest worked out adds to the slopes' square.
const SHORTEST: f64 = 0.017;
const SHORTEST_SLOPES: f64 = 0.0032;

/// The wind the sea runs before: how fast, how far it has come over open water, and the
/// way it blows, in radians from `x` towards `z`.
#[derive(Copy, Clone, Debug)]
pub struct Wind {
    /// Metres a second.
    pub speed: f64,
    /// Metres.
    pub fetch: f64,
    /// Radians.
    pub heading: f64,
}

/// The texels a side each square is worked out at where the last is at `side`: the waves of
/// the others are seven or eight texels long at the least as it is.
pub(crate) const fn sides(side: usize) -> [usize; SQUARES] {
    [side / 2, side / 2, side]
}

/// Eight wavenumbers side by side: of each, the two parts of the wave running along it and
/// of the one running against, the turns they take by [`PERIOD`], and one over how far it
/// is from none.
type Waves = [Lanes<LANES>; 6];

/// One square of waves: for each wavenumber the two waves running each way along it, and
/// how fast they turn.
#[derive(Debug)]
struct Square {
    length: f64,
    side: usize,
    /// How many of its columns, and of its rows, hold any waves.
    kept: usize,
    /// Those of the kept rows of every eight kept columns, one row after another.
    waves: Vec<Waves>,
    transform: Fourier<Lanes<LANES>>,
}

/// What a place of a square is, as an image's texel holds it.
pub trait Texel: Copy + Send + Sync {
    /// One of nothing.
    const NOUGHT: Self;
    /// The bytes of one.
    const BYTES: u32;

    /// What holds `parts` nearest.
    fn of(parts: [f32; 4]) -> Self;
    /// What it holds.
    fn parts(self) -> [f32; 4];
    /// The bytes of `texels`.
    fn bytes(texels: &[Self]) -> &[u8];
}

/// How a place is moved, `x`, `y` and `z`, by half floats.
pub type Lift = [[u8; 2]; 4];

impl Texel for Lift {
    const NOUGHT: Self = [[0; 2]; 4];
    const BYTES: u32 = 8;

    #[inline]
    fn of(parts: [f32; 4]) -> Self {
        parts.map(|part| half_within(part).to_le_bytes())
    }

    fn parts(self) -> [f32; 4] {
        self.map(|part| from_half(u16::from_le_bytes(part)))
    }

    fn bytes(texels: &[Self]) -> &[u8] {
        texels.as_flattened().as_flattened()
    }
}

/// How it slopes along `x` and `z`, how far less than whole its surface has folded to, and
/// how it bends light together: each a byte's share, either way, of what its square's
/// [`MOST`] says.
pub type Tilt = [u8; 4];

impl Texel for Tilt {
    const NOUGHT: Self = [0; 4];
    const BYTES: u32 = 4;

    #[inline]
    fn of(parts: [f32; 4]) -> Self {
        parts.map(|part| {
            let [byte] = signed_byte(part).to_le_bytes();
            byte
        })
    }

    fn parts(self) -> [f32; 4] {
        self.map(|part| f32::from(i8::from_le_bytes([part])) * (1.0 / 127.0))
    }

    fn bytes(texels: &[Self]) -> &[u8] {
        texels.as_flattened()
    }
}

/// The most each square's tilts hold of each of their parts: past what its waves reach.
pub(crate) const MOST: [[f32; 4]; SQUARES] = [
    [0.20, 0.20, 1.0, 0.1],
    [0.34, 0.34, 1.0, 0.5],
    [0.60, 0.60, 1.0, 24.0],
];

/// The texels a side of a square's last halving, which holds none of its waves: where a pixel
/// covers a quarter of a square it covers each of them whole, and what little a mean leaves of
/// one would be another for every pixel and every frame.
const LAST: usize = 4;

/// The halvings a square of `side` texels is kept at, itself and the [`LAST`] among them.
pub(crate) const fn levels(side: u32) -> u32 {
    let last = LAST.ilog2();
    let whole = if side == 0 { 0 } else { side.ilog2() };
    (if whole < last { last } else { whole }) - last + 1
}

/// The texels of one square and of every halving of it.
#[derive(Debug)]
pub struct Halvings<T>(Vec<T>);

impl<T> Default for Halvings<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T: Texel> Halvings<T> {
    /// Its texels as a device reads them, the whole square's first, a row after another, then
    /// each halving's.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        T::bytes(&self.0)
    }
}

/// The sea at one moment.
#[derive(Debug, Default)]
pub struct Surface {
    /// How each of the squares that lift it moves it.
    pub lifts: [Halvings<Lift>; LIFTING],
    /// How each of them all tilts it.
    pub tilts: [Halvings<Tilt>; SQUARES],
    lifting: Sums<LIFTS>,
    tilting: Sums<TILTS>,
}

/// Two reals a transform carries as one number's parts.
type Pair = [f32; 2];

/// The transforms a square that lifts the sea takes: where it moves across and away, how
/// high it stands and how it bends, and how it slopes; and that one that only tilts it does,
/// the last of those.
const LIFTS: usize = 3;
const TILTS: usize = 1;

/// A square part summed: its kept columns, each as a row; and then its places, a row after
/// another.
#[derive(Debug)]
struct Sums<const N: usize> {
    columns: Vec<[Pair; N]>,
    places: Vec<[Pair; N]>,
}

impl<const N: usize> Default for Sums<N> {
    fn default() -> Self {
        Self {
            columns: Vec::new(),
            places: Vec::new(),
        }
    }
}

/// The sea's waves.
#[derive(Debug)]
pub struct Sea {
    squares: [Square; SQUARES],
}

/// JONSWAP's spectrum by how fast a wave turns, in square metres for each radian a second.
fn jonswap(omega: f64, wind: &Wind) -> f64 {
    let reach = GRAVITY * wind.fetch / (wind.speed * wind.speed);
    let scale = 0.076 * power(reach, -0.22);
    let peak = 22.0 * power(GRAVITY * GRAVITY / (wind.speed * wind.fetch), 1.0 / 3.0);
    let width = if omega <= peak { 0.07 } else { 0.09 };
    let off = (omega - peak) / (width * peak);
    let raised = power(3.3, mathf::exp(-0.5 * off * off));
    let by = peak / omega;
    scale * GRAVITY * GRAVITY / power(omega, 5.0) * mathf::exp(-1.25 * by * by * by * by) * raised
}

/// How much of the waves turning at `omega` runs at `angle` from the wind, for each radian.
fn spread(omega: f64, angle: f64, wind: &Wind) -> f64 {
    let peak = 22.0 * power(GRAVITY * GRAVITY / (wind.speed * wind.fetch), 1.0 / 3.0);
    let by = omega / peak;
    let narrow = 11.5 * power(GRAVITY / (peak * wind.speed), 2.5);
    let narrow = narrow
        * if by < 1.0 {
            power(by, 5.0)
        } else {
            power(by, -2.5)
        };
    let narrow = mathf::clamp(narrow, 0.6, 24.0);
    // The share is over the whole circle, which this fits to a hundredth.
    let share = if narrow < 5.0 {
        let n = narrow;
        ((-0.000_564 * n + 0.007_76) * n - 0.044) * n * n + 0.192 * n + 0.163
    } else {
        (-4.80e-8 * narrow + 1.07e-5) * narrow * narrow * narrow - 9.53e-4 * narrow * narrow
            + 5.90e-2 * narrow
            + 0.393
    };
    let facing = mathf::cos(0.5 * angle).abs();
    share * power(fmax(facing, 1e-6), 2.0 * narrow)
}

impl Square {
    fn new(
        (which, side): (usize, usize),
        wind: &Wind,
        runner: &dyn JobRunner,
    ) -> Result<Self, Refused> {
        let length = LENGTHS[which];
        let step = TAU / length;
        let from = if which == 0 { 0.0 } else { SHARED * step };
        let to = LENGTHS
            .get(which + 1)
            .map_or(PI * real(side) / length, |next| SHARED * TAU / next);
        // The wave of one wavenumber, a complex number whose size the spectrum gives.
        let wave = |column: usize, row: usize| {
            let (column, row) = (column % side, row % side);
            let (kx, kz) = (step * frequency(column, side), step * frequency(row, side));
            let k = hypot(kx, kz);
            if k < fmax(from, 1e-6) || k >= to {
                return Complex::ZERO;
            }
            let omega = mathf::sqrt(GRAVITY * k);
            let angle = mathf::atan2(kz, kx) - wind.heading;
            let angle = angle - TAU * mathf::round(angle / TAU);
            let held = jonswap(omega, wind) * spread(omega, angle, wind) * 0.5 * omega / (k * k);
            // Half of what the two waves of a wavenumber hold is each one's, and half of
            // that each of its parts'.
            let deviation = mathf::sqrt(0.25 * held) * step;
            // Numbered as at the finest, so the waves are the same however finely summed.
            let finest = |index| kept_at((MOST_SIDE, side), index);
            let place = u32::try_from(finest(row) * MOST_SIDE + finest(column)).unwrap_or(0);
            let key = mix32(place ^ u32::try_from(which).unwrap_or(0).wrapping_mul(0x9e37_79b9));
            let (one, other) = (unit(next_key(key)), unit(mix32(key ^ 0x5bd1)));
            // Box and Muller's pair of normal deviates.
            let far = deviation * mathf::sqrt(-2.0 * mathf::ln(fmax(one, 1e-12)));
            Complex::new(far * mathf::cos(TAU * other), far * mathf::sin(TAU * other))
        };
        let reach = (1..=side / 2).take_while(|&one| real(one) * step < to);
        let kept = (2 * reach.count() + 1).min(side);
        let nought = [Lanes([0.0; LANES]); 6];
        let mut waves =
            fallible::filled(kept.div_ceil(LANES) * kept, nought).ok_or(Refused::Memory)?;
        tairix_parallel::for_each_band(runner, &mut waves, (0, kept), &|band, waves| {
            for (row, waves) in waves.iter_mut().enumerate() {
                let row = kept_at((side, kept), row);
                for lane in (0..LANES).take(kept - band * LANES) {
                    let column = kept_at((side, kept), band * LANES + lane);
                    let along = wave(column, row);
                    let against = wave(side - column, side - row).conj();
                    let k = hypot(step * frequency(column, side), step * frequency(row, side));
                    // Turned a whole number of times by the time it all comes round.
                    let turns = mathf::round(mathf::sqrt(GRAVITY * k) * PERIOD / TAU);
                    let short = if k > 0.0 { 1.0 / k } else { 0.0 };
                    let parts = [along.re, along.im, against.re, against.im, turns, short];
                    for (held, part) in waves.iter_mut().zip(parts) {
                        held.0[lane] = single(part);
                    }
                }
            }
        });
        Ok(Self {
            length,
            side,
            kept,
            waves,
            transform: Fourier::new(side).ok_or(Refused::Memory)?,
        })
    }

    /// The wavenumber along one way of its `at`th kept column or row.
    fn wavenumber(&self, at: usize) -> f64 {
        TAU / self.length * frequency(kept_at((self.side, self.kept), at), self.side)
    }

    /// Move every wave on to `when` and sum the kept columns of what `parts` makes of them,
    /// each left in `out` as a row.
    fn columns<const N: usize>(
        &self,
        when: f32,
        out: &mut [[Pair; N]],
        runner: &dyn JobRunner,
        parts: &(impl Fn(&Moved) -> [Complex<Lanes<LANES>>; N] + Sync),
    ) {
        let (side, kept) = (self.side, self.kept);
        let bands = out.chunks_mut(LANES * side).zip(self.waves.chunks(kept));
        for_each_drawn(runner, bands.enumerate(), &|(band, (out, waves))| {
            let mut sums = [[Complex::NOUGHT; MOST_SIDE]; N];
            let across = Lanes(core::array::from_fn(|lane| {
                let at = band * LANES + lane;
                if at < kept {
                    single(self.wavenumber(at))
                } else {
                    0.0
                }
            }));
            for (at, wave) in waves.iter().enumerate() {
                let away = single(self.wavenumber(at));
                let made = parts(&Moved::new(wave, when, (across, away)));
                let row = kept_at((side, kept), at);
                for (sums, made) in sums.iter_mut().zip(made) {
                    sums[row] = made;
                }
            }
            for sums in &mut sums {
                // The length is the one the transform was made for.
                let _ = self.transform.backward(&mut sums[..side]);
            }
            for (lane, out) in out.chunks_mut(side).enumerate() {
                laid(&sums, lane, out);
            }
        });
    }

    /// Sum the rows of what `columns` left into `places`, a row after another.
    fn rows<const N: usize>(
        &self,
        columns: &[[Pair; N]],
        places: &mut [[Pair; N]],
        runner: &dyn JobRunner,
    ) {
        let (side, kept) = (self.side, self.kept);
        tairix_parallel::for_each_band(runner, places, (0, LANES * side), &|band, places| {
            let mut sums = [[Complex::NOUGHT; MOST_SIDE]; N];
            for (at, column) in columns.chunks(side).take(kept).enumerate() {
                let at = kept_at((side, kept), at);
                for (lane, pairs) in column[band * LANES..][..LANES].iter().enumerate() {
                    for (sums, &[re, im]) in sums.iter_mut().zip(pairs) {
                        sums[at].re.0[lane] = re;
                        sums[at].im.0[lane] = im;
                    }
                }
            }
            for sums in &mut sums {
                let _ = self.transform.backward(&mut sums[..side]);
            }
            for (lane, places) in places.chunks_mut(side).enumerate() {
                laid(&sums, lane, places);
            }
        });
    }

    /// Both, `sums` given the room they take.
    fn summed<const N: usize>(
        &self,
        when: f32,
        sums: &mut Sums<N>,
        runner: &dyn JobRunner,
        parts: &(impl Fn(&Moved) -> [Complex<Lanes<LANES>>; N] + Sync),
    ) -> Result<(), Refused> {
        let nought = [[0.0; 2]; N];
        fill(
            &mut sums.columns,
            self.kept.next_multiple_of(LANES) * self.side,
            nought,
        )?;
        fill(&mut sums.places, self.side * self.side, nought)?;
        self.columns(when, &mut sums.columns, runner, parts);
        self.rows(&sums.columns, &mut sums.places, runner);
        Ok(())
    }

    /// The texels of it and of every halving of it.
    fn texels(&self) -> usize {
        let count = u32::try_from(self.side).map_or(0, levels);
        let sides = (0..count).map(|level| self.side >> level);
        sides.map(|side| side * side).sum()
    }
}

/// The column, or row, of a square `side` across that is the `at`th of the `kept` that hold
/// waves: those of no wavenumber and above it, and then those below.
const fn kept_at((side, kept): (usize, usize), at: usize) -> usize {
    if 2 * at < kept {
        at
    } else {
        side - kept + at
    }
}

/// Write what lane `lane` of each of `sums` holds into `out`.
#[inline]
fn laid<const N: usize>(
    sums: &[[Complex<Lanes<LANES>>; MOST_SIDE]; N],
    lane: usize,
    out: &mut [[Pair; N]],
) {
    for (at, out) in out.iter_mut().enumerate() {
        for (pair, sums) in out.iter_mut().zip(sums) {
            *pair = [sums[at].re.0[lane], sums[at].im.0[lane]];
        }
    }
}

/// `x` squared's polynomial of `parts`, the last of the highest power.
#[inline]
fn powers<const N: usize>(square: f32, parts: [f32; N]) -> f32 {
    parts
        .into_iter()
        .rev()
        .fold(0.0, |sum, part| sum * square + part)
}

/// The sines and cosines of so many turns.
#[inline]
fn turned(turns: Lanes<LANES>) -> (Lanes<LANES>, Lanes<LANES>) {
    // Abramowitz and Stegun's 4.3.97 and 4.3.99, for a quarter turn either way.
    const SINE: [f32; 6] = [
        1.0,
        -0.166_666_67,
        0.008_333_332,
        -0.000_198_409,
        0.000_002_752_6,
        -0.000_000_023_9,
    ];
    const COSINE: [f32; 6] = [
        1.0,
        -0.5,
        0.041_666_64,
        -0.001_388_839_7,
        0.000_024_760_9,
        -0.000_000_260_5,
    ];
    let (mut sines, mut cosines) = ([0.0; LANES], [0.0; LANES]);
    for ((sine, cosine), turns) in sines.iter_mut().zip(&mut cosines).zip(turns.0) {
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_precision_loss,
            reason = "a few thousand turns at most, rounded to the nearest whole"
        )]
        let whole = (turns + if turns < 0.0 { -0.5 } else { 0.5 }) as i32 as f32;
        // Half the angle, which is within a quarter turn; then doubled.
        let half = (turns - whole) * core::f32::consts::PI;
        let square = half * half;
        let (s, c) = (half * powers(square, SINE), powers(square, COSINE));
        *sine = 2.0 * s * c;
        *cosine = 1.0 - 2.0 * s * s;
    }
    (Lanes(sines), Lanes(cosines))
}

impl Sea {
    /// The sea before `wind`, its shortest waves summed at `side` texels a side: a power of
    /// two from [`LEAST_SIDE`] to [`MOST_SIDE`].
    ///
    /// # Errors
    ///
    /// [`Refused::Shape`] for another side, and [`Refused::Memory`] where there is no room
    /// for it.
    pub fn new(side: usize, wind: &Wind, runner: &dyn JobRunner) -> Result<Self, Refused> {
        if !side.is_power_of_two() || !(LEAST_SIDE..=MOST_SIDE).contains(&side) {
            return Err(Refused::Shape);
        }
        let sides = sides(side);
        let square = |which: usize| Square::new((which, sides[which]), wind, runner);
        Ok(Self {
            squares: [square(0)?, square(1)?, square(2)?],
        })
    }

    /// How far the slopes of all the waves shorter than `length` metres stand from level,
    /// squared and taken together, those too short to be worked out among them.
    #[must_use]
    pub fn rough(&self, length: f64) -> f64 {
        let from = TAU / length;
        let mut sum = 0.0;
        for square in &self.squares {
            for (at, waves) in square.waves.iter().enumerate() {
                let (band, row) = (at / square.kept, at % square.kept);
                for lane in (0..LANES).take(square.kept - band * LANES) {
                    let across = square.wavenumber(band * LANES + lane);
                    let k = hypot(across, square.wavenumber(row));
                    if k >= from {
                        let held = waves[..2].iter().map(|part| f64::from(part.0[lane]));
                        sum += 2.0 * k * k * held.map(|part| part * part).sum::<f64>();
                    }
                }
            }
        }
        // The spectrum's tail holds as much of every doubling, down to a hand's breadth.
        let last = LENGTHS[SQUARES - 1] * 2.0 / real(self.side());
        sum + SHORTEST_SLOPES * fmax(mathf::log2(fmin(length, last) / SHORTEST), 0.0)
    }

    /// How many texels a side its shortest waves are summed at.
    #[must_use]
    pub const fn side(&self) -> usize {
        self.squares[SQUARES - 1].side
    }

    /// Work the sea out as it is at `seconds` into `surface`.
    ///
    /// # Errors
    ///
    /// [`Refused::Memory`] where there is no room for it.
    pub fn at(
        &self,
        seconds: f64,
        surface: &mut Surface,
        runner: &dyn JobRunner,
    ) -> Result<(), Refused> {
        let when = seconds / PERIOD;
        let when = single(when - mathf::floor(when));
        for (which, square) in self.squares.iter().enumerate() {
            let most = &MOST[which];
            let tilts = &mut surface.tilts[which].0;
            fill(tilts, square.texels(), Tilt::NOUGHT)?;
            if let Some(lifts) = surface.lifts.get_mut(which) {
                fill(&mut lifts.0, square.texels(), Lift::NOUGHT)?;
                let sums = &mut surface.lifting;
                square.summed(when, sums, runner, &Moved::lifts)?;
                square.lifted(&sums.places, most, (tilts, &mut lifts.0), runner);
            } else {
                let sums = &mut surface.tilting;
                square.summed(when, sums, runner, &Moved::tilts)?;
                square.tilted(&sums.places, most, tilts, runner);
            }
        }
        Ok(())
    }
}

/// A row of a square's places and the two beside it, the first and the last beside each
/// other.
struct Rows<'a, const N: usize>([&'a [[Pair; N]]; 3]);

impl<'a, const N: usize> Rows<'a, N> {
    fn about(places: &'a [[Pair; N]], side: usize, row: usize) -> Self {
        let of = |row: usize| &places[row % side * side..][..side];
        Self([of(row + side - 1), of(row), of(row + 1)])
    }

    /// The place at `column`, and the four beside it: across to the left and the right, and
    /// before and after.
    #[inline]
    fn at(&self, column: usize) -> (&'a [Pair; N], [&'a [Pair; N]; 4]) {
        let [before, here, after] = self.0;
        let side = here.len();
        let (left, right) = ((column + side - 1) % side, (column + 1) % side);
        (
            &here[column],
            [&here[left], &here[right], &before[column], &after[column]],
        )
    }
}

impl Square {
    /// Write how the surface tilts and is moved at each of `places`, the tilts as shares of
    /// the `most` they are, and every halving of both.
    fn lifted(
        &self,
        places: &[[Pair; LIFTS]],
        most: &[f32; 4],
        (tilts, lifts): (&mut [Tilt], &mut [Lift]),
        runner: &dyn JobRunner,
    ) {
        let side = self.side;
        let closing = CHOP * 0.5 * single(real(side) / self.length);
        let over = most.map(|most| 1.0 / most);
        halved(tilts, (side, runner), &|row, out| {
            let rows = Rows::about(places, side, row);
            for (column, out) in out.iter_mut().enumerate() {
                let ([_, [_, bend], slope], beside) = rows.at(column);
                let [left, right, before, after] = beside.map(|place| place[0]);
                // How far the surface has folded together: one where it is as it was.
                let across = 1.0 + closing * (right[0] - left[0]);
                let away = 1.0 + closing * (after[1] - before[1]);
                let turned = closing * (after[0] - before[0]);
                let folded = across * away - turned * turned;
                *out = [
                    slope[0] * over[0],
                    slope[1] * over[1],
                    (folded - 1.0) * over[2],
                    bend * over[3],
                ];
            }
        });
        halved(lifts, (side, runner), &|row, out| {
            for (out, place) in out.iter_mut().zip(&places[row * side..][..side]) {
                let [[x, z], [y, _], _] = *place;
                *out = [CHOP * x, y, CHOP * z, 0.0];
            }
        });
    }

    /// Write how the surface tilts at each of `places`, as shares of the `most` it does, and
    /// every halving of it: what folds together is the longer waves'.
    fn tilted(
        &self,
        places: &[[Pair; TILTS]],
        most: &[f32; 4],
        tilts: &mut [Tilt],
        runner: &dyn JobRunner,
    ) {
        let side = self.side;
        let over = most.map(|most| 1.0 / most);
        let bending = 0.5 * single(real(side) / self.length) * over[3];
        halved(tilts, (side, runner), &|row, out| {
            let rows = Rows::about(places, side, row);
            for (column, out) in out.iter_mut().enumerate() {
                let ([slope], beside) = rows.at(column);
                let [left, right, before, after] = beside.map(|place| place[0]);
                let bend = right[0] - left[0] + after[1] - before[1];
                *out = [slope[0] * over[0], slope[1] * over[1], 0.0, bend * bending];
            }
        });
    }
}

/// Fill `out`, a square `side` texels across, with what `row` makes of each row, and then
/// with each halving of the last, the [`LAST`] of them level.
fn halved<T: Texel>(
    out: &mut [T],
    (side, runner): (usize, &dyn JobRunner),
    row: &(dyn Fn(usize, &mut [[f32; 4]]) + Sync),
) {
    let area = side * side;
    let (whole, rest) = out.split_at_mut(area.min(out.len()));
    let (half, rest) = rest.split_at_mut((area / 4).min(rest.len()));
    let (quarter, rest) = rest.split_at_mut((area / 16).min(rest.len()));
    let (eighth, mut rest) = rest.split_at_mut((area / 64).min(rest.len()));
    // Eight rows make four, two and one of the first three halvings, so a core goes through
    // its rows once.
    let pieces = whole
        .chunks_mut(8 * side)
        .zip(half.chunks_mut(2 * side))
        .zip(quarter.chunks_mut(side / 2))
        .zip(eighth.chunks_mut(side / 8))
        .enumerate();
    for_each_drawn(runner, pieces, &|(
        band,
        (((whole, half), quarter), eighth),
    )| {
        let mut fine = [[0.0; 4]; MOST_SIDE];
        let mut halves = [[[0.0f32; 4]; MOST_SIDE / 2]; 4];
        let mut quarters = [[[0.0f32; 4]; MOST_SIDE / 4]; 2];
        let mut eighths = [[0.0f32; 4]; MOST_SIDE / 8];
        for (at, out) in whole.chunks_mut(side).enumerate() {
            let fine = &mut fine[..side];
            row(band * 8 + at, fine);
            written(fine, out);
            gathered(fine, &mut halves[at / 2]);
        }
        for (at, out) in half.chunks_mut(side / 2).enumerate() {
            let half = &halves[at][..side / 2];
            written(half, out);
            gathered(half, &mut quarters[at / 2]);
        }
        for (at, out) in quarter.chunks_mut(side / 4).enumerate() {
            let quarter = &quarters[at][..side / 4];
            written(quarter, out);
            gathered(quarter, &mut eighths);
        }
        written(&eighths[..side / 8], eighth);
    });
    let (mut from, mut side): (&[T], usize) = (eighth, side / 8);
    while !rest.is_empty() {
        let half = side / 2;
        let (to, more) = rest.split_at_mut((half * half).min(rest.len()));
        for (at, to) in to.iter_mut().enumerate() {
            let (row, column) = (2 * (at / half), 2 * (at % half));
            let four = [(0, 0), (0, 1), (1, 0), (1, 1)]
                .map(|(down, across)| from[(row + down) * side + column + across].parts());
            *to = T::of(core::array::from_fn(|part| {
                0.25 * four.iter().map(|parts| parts[part]).sum::<f32>()
            }));
        }
        (from, rest, side) = (to, more, half);
    }
    let last = out.len().saturating_sub(LAST * LAST);
    out[last..].fill(T::NOUGHT);
}

/// `texels` as they are written.
#[inline]
fn written<T: Texel>(texels: &[[f32; 4]], out: &mut [T]) {
    for (out, &texel) in out.iter_mut().zip(texels) {
        *out = T::of(texel);
    }
}

/// Add a quarter of each pair of a row's `texels` to the one they halve to.
#[inline]
fn gathered(texels: &[[f32; 4]], out: &mut [[f32; 4]]) {
    for (out, pair) in out.iter_mut().zip(texels.as_chunks::<2>().0) {
        for (part, out) in out.iter_mut().enumerate() {
            *out += 0.25 * (pair[0][part] + pair[1][part]);
        }
    }
}

/// Have `list` hold `count` of `value`, keeping the room it has.
fn fill<T: Copy>(list: &mut Vec<T>, count: usize, value: T) -> Result<(), Refused> {
    if list.len() != count {
        list.clear();
        if !fallible::reserve(list, count) {
            return Err(Refused::Memory);
        }
        list.resize(count, value);
    }
    Ok(())
}

/// The fewest texels a side the sea is worked out at: every square then has the halvings a
/// core makes of its rows as it goes through them.
pub const LEAST_SIDE: usize = 64;

/// The most a square is worked out at: what a core holds of one at a time.
pub const MOST_SIDE: usize = 256;

/// Eight wavenumbers' waves moved on to a moment, each pair of them one complex number.
struct Moved {
    re: Lanes<LANES>,
    im: Lanes<LANES>,
    across: Lanes<LANES>,
    away: f32,
    short: Lanes<LANES>,
}

impl Moved {
    /// `wave` at `when`, of wavenumbers `across` and `away`.
    #[inline]
    fn new(wave: &Waves, when: f32, (across, away): (Lanes<LANES>, f32)) -> Self {
        let [along_re, along_im, against_re, against_im, turns, short] = wave;
        let (sin, cos) = turned(*turns * when);
        let (mut re, mut im) = (Lanes([0.0; LANES]), Lanes([0.0; LANES]));
        for lane in 0..LANES {
            let (s, c) = (sin.0[lane], cos.0[lane]);
            // The wave running along, and the one running against it.
            re.0[lane] = (along_re.0[lane] + against_re.0[lane]) * c
                + (along_im.0[lane] - against_im.0[lane]) * s;
            im.0[lane] = (along_im.0[lane] + against_im.0[lane]) * c
                + (against_re.0[lane] - along_re.0[lane]) * s;
        }
        Self {
            re,
            im,
            across,
            away,
            short: *short,
        }
    }

    /// `i k` of them across and, as the imaginary part, away: how they slope.
    #[inline]
    fn tilts(&self) -> [Complex<Lanes<LANES>>; TILTS] {
        let mut slopes = Complex::NOUGHT;
        for lane in 0..LANES {
            let (re, im) = (self.re.0[lane], self.im.0[lane]);
            let (kx, kz) = (self.across.0[lane], self.away);
            slopes.re.0[lane] = -kz * re - kx * im;
            slopes.im.0[lane] = kx * re - kz * im;
        }
        [slopes]
    }

    /// As [`LIFTS`] has them: where they move the water, how high they stand and bend it,
    /// and how they slope it.
    #[inline]
    fn lifts(&self) -> [Complex<Lanes<LANES>>; LIFTS] {
        let (mut moves, mut stands) = (Complex::NOUGHT, Complex::NOUGHT);
        for lane in 0..LANES {
            let (re, im) = (self.re.0[lane], self.im.0[lane]);
            let (kx, kz) = (self.across.0[lane], self.away);
            let (ux, uz) = (kx * self.short.0[lane], kz * self.short.0[lane]);
            // `i k/|k|` of them: crests draw together.
            moves.re.0[lane] = -uz * re - ux * im;
            moves.im.0[lane] = ux * re - uz * im;
            // Them, and `-k²` of them.
            let square = kx * kx + kz * kz;
            stands.re.0[lane] = re + square * im;
            stands.im.0[lane] = im - square * re;
        }
        let [slopes] = self.tilts();
        [moves, stands, slopes]
    }
}

#[cfg(test)]
#[path = "sea_tests.rs"]
mod tests;
