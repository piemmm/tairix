//! A part's surface: rings along a spine, skinned across two joints, and the
//! shaded bands it is drawn as.
//!
//! # Why a mesh and not a flat outline
//!
//! A limb drawn as a flat outline has to be *placed* — an origin, a screen
//! angle and a length — and none of the three survives the projection. The
//! angle is an approximation of a three-axis rotation onto the one axis a
//! billboard can turn about, and the length is the bone's own rather than
//! the shortened length the projection gives it. Measured against the
//! shipped walk, the drawn end of a thigh missed the knee it hangs from by
//! up to a third of the figure's height.
//!
//! A mesh has no placement to get wrong. Every vertex is carried by the
//! joints themselves and then projected, so a limb's far end *is* its child
//! joint, at whatever length and angle the heading leaves it — exactly, at
//! every heading, with no approximation anywhere.
//!
//! # Skinned, so a joint bends rather than creases
//!
//! A ring says how far it is carried by the part's *end* joint rather than
//! its own. A thigh's top rings ride the hip and its bottom rings ride the
//! knee, so the surface bends through the knee instead of two rigid tubes
//! meeting at an angle and opening a wedge.
//!
//! The *last* ring of a spanning part is carried wholly by the far joint,
//! which is what puts the surface's end exactly where that joint is however
//! the chain is posed; the rings before it take the blend, which is what
//! makes the bend smooth instead of a crease.
//!
//! # Drawn as bands, so a limb has a lit side
//!
//! The visible half of each ring is split into a fixed number of arcs, and
//! each arc becomes one closed strip down the part, filled at the tone its
//! own surface normal takes from the light. A cylinder then reads as a
//! cylinder. The tone is quantised to a fixed ladder, so the whole figure is
//! still drawn in a small, exactly-known set of colours — which is what lets
//! the art harness count separable regions and check the palette by equality
//! rather than by eye.

use tairix_inline::ArrayVec;
use tairix_util::mathf;

use crate::error::FigureError;
use crate::frame::{Basis, Body};

/// How many cross-sections one part's mesh holds.
///
/// A bound on authored content: a part is a run of rings along one spine,
/// and a shape needing more of them is two parts.
pub const MAX_RINGS: usize = 6;

/// How many shaded strips the visible side of a part is drawn in.
///
/// Four reads as a curved surface — a highlight, two mid tones and a
/// terminator — without paying a fill per facet.
pub const BANDS: usize = BANDS_REAL as usize;

/// The same count as a real, which is what the arc arithmetic divides by.
const BANDS_REAL: u32 = 4;

/// How many boundaries those strips have.
pub const EDGES: usize = BANDS + 1;

/// How many tones the diffuse term is rounded to.
///
/// The figure is drawn in a small, exactly-known set of colours rather than
/// a continuum: every pixel is then one of the rig's declared tones at one
/// of these levels, which is what makes the art harness's palette check an
/// equality and its region count a count of things a player can tell apart.
pub const LEVELS: u32 = 6;

/// How dark the shaded side of a surface goes, as a fraction of its tone.
///
/// Not to nothing: a limb turned away from the light is still lit by the
/// sky, and a figure whose far side went black would read as a hole.
const AMBIENT: f64 = 0.42;

/// One cross-section of a part.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Ring {
    /// Its centre, in the part's own frame.
    pub at: Body,
    /// Half-width across the part.
    pub wide: f64,
    /// Half-depth through it.
    pub deep: f64,
    /// How far it is carried by the part's end joint rather than its own,
    /// in `0..=1`.
    pub bind: f64,
}

impl Ring {
    /// A ring of `wide` by `deep` at `at`, carried wholly by the part's own
    /// joint.
    #[must_use]
    pub const fn new(at: Body, wide: f64, deep: f64) -> Self {
        Self {
            at,
            wide,
            deep,
            bind: 0.0,
        }
    }

    /// The same ring, carried `bind` of the way by the part's end joint.
    #[must_use]
    pub const fn bound(mut self, bind: f64) -> Self {
        self.bind = bind;
        self
    }

    /// Whether every dimension is a finite number and the bind is a real
    /// fraction.
    #[must_use]
    pub fn is_real(self) -> bool {
        self.at.is_real()
            && self.wide.is_finite()
            && self.deep.is_finite()
            && self.wide >= 0.0
            && self.deep >= 0.0
            && self.bind.is_finite()
            && (0.0..=1.0).contains(&self.bind)
    }
}

/// Refuse a run of rings no part could be drawn from.
///
/// # Errors
///
/// [`FigureError::GeometryUnreal`] for no rings or a ring that is not real,
/// and [`FigureError::TooManyParts`] for more than a part holds.
pub fn check(rings: &[Ring]) -> Result<(), FigureError> {
    if rings.is_empty() || rings.iter().any(|ring| !ring.is_real()) {
        return Err(FigureError::GeometryUnreal);
    }
    if rings.len() > MAX_RINGS {
        return Err(FigureError::TooManyParts);
    }
    Ok(())
}

/// How a figure's build scales a part's authored rings.
///
/// Five factors rather than one, because a build does not grow a figure
/// evenly: a longer limb stretches along its spine and not through it, and a
/// heavier one the other way round. The rings stay first-party templates; a
/// figure's parameters reach them only through this.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Stretch {
    /// The factor on a ring centre's `forward`, in the part's own frame.
    pub forward: f64,
    /// The factor on its `side`.
    pub side: f64,
    /// The factor on its `up`.
    pub up: f64,
    /// The factor on a ring's half-width.
    pub wide: f64,
    /// The factor on its half-depth.
    pub deep: f64,
}

impl Stretch {
    /// The rings as authored.
    pub const NONE: Self = Self::uniform(1.0);

    /// Every length scaled by `factor`.
    #[must_use]
    pub const fn uniform(factor: f64) -> Self {
        Self {
            forward: factor,
            side: factor,
            up: factor,
            wide: factor,
            deep: factor,
        }
    }

    /// The same stretch with every factor multiplied by `factor`.
    #[must_use]
    pub fn scaled(self, factor: f64) -> Self {
        Self {
            forward: self.forward * factor,
            side: self.side * factor,
            up: self.up * factor,
            wide: self.wide * factor,
            deep: self.deep * factor,
        }
    }

    /// Whether every factor is finite and positive.
    ///
    /// A zero would collapse a part to a sheet and a negative one would turn
    /// it inside out, so neither is a build.
    #[must_use]
    pub fn is_real(self) -> bool {
        [self.forward, self.side, self.up, self.wide, self.deep]
            .into_iter()
            .all(|factor| factor.is_finite() && factor > 0.0)
    }

    /// `ring` as this stretch leaves it.
    #[must_use]
    pub fn apply(self, ring: Ring) -> Ring {
        Ring {
            at: self.point(ring.at),
            wide: ring.wide * self.wide,
            deep: ring.deep * self.deep,
            bind: ring.bind,
        }
    }

    /// A point stated where a ring centre is, as this stretch leaves it.
    #[must_use]
    pub fn point(self, at: Body) -> Body {
        Body::new(
            at.forward * self.forward,
            at.side * self.side,
            at.up * self.up,
        )
    }
}

/// One ring after the joints have carried it: where it sits, the two
/// half-axes its cross-section spans, and how the surface runs through it.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Hoop {
    /// Its centre, in the figure's frame.
    pub at: Body,
    /// Its half-axis across the part.
    pub wide: Body,
    /// Its half-axis through the part.
    pub deep: Body,
    /// The way the surface runs, a unit long and to the same side of the ring as
    /// `wide` cross `deep`: square to both, but where a mitre cuts it aslant.
    pub along: Body,
}

impl Hoop {
    /// The surface point at `angle` round it, and the outward normal there.
    ///
    /// The normal is the surface's own: square to the way it runs and to the
    /// ring there, so a flattened cross-section shades as the flattened surface
    /// it is, and one cut aslant as the limb it is cut from.
    #[must_use]
    pub fn surface(self, angle: f64) -> (Body, Body) {
        let (sin, cos) = (mathf::sin(angle), mathf::cos(angle));
        let at = self
            .at
            .plus(self.wide.scaled(cos))
            .plus(self.deep.scaled(sin));
        let round = self.wide.scaled(-sin).plus(self.deep.scaled(cos));
        (at, unit(round.cross(self.along)))
    }
}

/// The joint a part's far end is carried by.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Far {
    /// The frame it is in.
    pub frame: (Body, Basis),
    /// Where it sits in the part's own frame at rest, which is what expresses a
    /// ring's position in the joint's frame without a second authored set of
    /// numbers.
    pub rest: (Body, Basis),
}

/// The last ring of a part, where another begins.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Above {
    /// The frame that part hangs in.
    pub basis: Basis,
    /// Its half-width and half-depth.
    pub girth: (f64, f64),
}

/// What a part's two ends meet.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct Ends {
    /// The ring another part ends by where its first is, whose size it takes: a
    /// build that widens the two apart would leave a step there.
    pub above: Option<Above>,
    /// Whether another part begins where its last ring is.
    pub below: bool,
    /// The joint its later rings are carried by.
    pub far: Option<Far>,
}

impl Ends {
    /// Those of a part that meets nothing, carried by its own joint alone.
    pub const FREE: Self = Self {
        above: None,
        below: false,
        far: None,
    };
}

/// The most a cross-section widens where a mitre cuts it aslant: past it a joint
/// bent double would end in a spike.
const MOST_MITRE: f64 = 1.2;

/// Carry `rings`, scaled by `stretch` and stated in the frame `own` offset by
/// `at`, through to the figure's frame, skinning each across `own` and the joint
/// its far end reaches.
///
/// A ring two parts meet at is cut along the mitre between them, half-way from
/// the frame above to the frame below, and is as large as the one above has it: so
/// the one's last is the other's first however far the joint is bent and whatever
/// each is scaled by.
///
/// # Errors
///
/// [`FigureError::TooManyParts`] for more rings than a part holds.
pub fn carry(
    rings: &[Ring],
    stretch: Stretch,
    at: Body,
    own: (Body, Basis),
    ends: Ends,
) -> Result<ArrayVec<Hoop, MAX_RINGS>, FigureError> {
    let mut hoops: ArrayVec<Hoop, MAX_RINGS> = ArrayVec::new();
    let mut centres: ArrayVec<Body, MAX_RINGS> = ArrayVec::new();
    let mut frames: ArrayVec<Basis, MAX_RINGS> = ArrayVec::new();
    let mut scaled: ArrayVec<Ring, MAX_RINGS> = ArrayVec::new();
    for ring in rings {
        scaled
            .try_push(stretch.apply(*ring))
            .map_err(|_| FigureError::TooManyParts)?;
    }
    if let (Some(first), Some(above)) = (scaled.first_mut(), ends.above) {
        (first.wide, first.deep) = above.girth;
    }

    for ring in &scaled {
        let local = at.plus(ring.at);
        let here = own.0.plus(own.1.apply(local));
        // A part with no end joint is carried wholly by its own, whatever its
        // rings claim.
        let (centre, basis) = match ends.far {
            Some(Far {
                frame: (end_at, end_basis),
                rest: (rest_at, rest_basis),
            }) if ring.bind > 0.0 => {
                let in_end = rest_basis.unapply(local.plus(rest_at.scaled(-1.0)));
                let there = end_at.plus(end_basis.apply(in_end));
                (
                    here.scaled(1.0 - ring.bind).plus(there.scaled(ring.bind)),
                    blend(own.1, end_basis, ring.bind),
                )
            }
            _ => (here, own.1),
        };
        centres
            .try_push(centre)
            .map_err(|_| FigureError::TooManyParts)?;
        frames
            .try_push(basis)
            .map_err(|_| FigureError::TooManyParts)?;
    }

    for (index, ring) in scaled.iter().enumerate() {
        let spine = spine(&centres, index, frames[index]);
        let last = index + 1 == scaled.len();
        let met = match ends.above.filter(|_| index == 0) {
            Some(above) => Some((above.basis, own.1)),
            None if last && ends.below => Some((own.1, ends.far.map_or(own.1, |far| far.frame.1))),
            None => None,
        };
        let (wide, deep) = match met {
            Some((above, below)) => mitred(above, below, spine),
            None => square(frames[index].side, spine),
        };
        hoops
            .try_push(Hoop {
                at: centres[index],
                wide: wide.scaled(ring.wide),
                deep: deep.scaled(ring.deep),
                along: spine,
            })
            .map_err(|_| FigureError::TooManyParts)?;
    }
    Ok(hoops)
}

/// The two half-axes of a cross-section a unit round and square to `spine`: the wide one the
/// body's own side direction taken square to it, so a limb's flattening keeps its anatomical
/// sense however the joint above it is turned.
fn square(side: Body, spine: Body) -> (Body, Body) {
    let wide = unit(side.plus(spine.scaled(-spine.dot(side))));
    (wide, unit(spine.cross(wide)))
}

/// The two half-axes, of a cross-section a unit round, of the mitre between a part hanging
/// in `above` and one in `below`, whose surfaces run along `spine`: the same from either,
/// each as much longer than the unit as the cut crosses the parts aslant along it.
fn mitred(above: Basis, below: Basis, spine: Body) -> (Body, Body) {
    let half = blend(above, below, 0.5);
    let across = if half.up.dot(spine) < 0.0 {
        half.up.scaled(-1.0)
    } else {
        half.up
    };
    let aslant = |axis: Body| {
        let along = above.up.dot(axis);
        let square = mathf::sqrt(mathf::fmax(0.0, 1.0 - along * along));
        axis.scaled(1.0 / mathf::fmax(square, 1.0 / MOST_MITRE))
    };
    (aslant(half.side), aslant(across.cross(half.side)))
}

/// Which way the surface runs at ring `index`.
///
/// The difference to the neighbouring ring, so the cross-section stays
/// square to the surface where it bends; a lone ring falls back on the
/// frame's own down axis, which is the direction a part hangs in.
fn spine(centres: &[Body], index: usize, basis: Basis) -> Body {
    let before = index.checked_sub(1).and_then(|i| centres.get(i));
    let after = centres.get(index + 1);
    let here = centres[index];
    let along = match (before, after) {
        (Some(previous), Some(next)) => next.plus(previous.scaled(-1.0)),
        (None, Some(next)) => next.plus(here.scaled(-1.0)),
        (Some(previous), None) => here.plus(previous.scaled(-1.0)),
        (None, None) => Body::ORIGIN,
    };
    if along.length() > 0.0 {
        unit(along)
    } else {
        // A part with one ring, or two rings at one point, hangs down its
        // own joint like every other part does.
        basis.up.scaled(-1.0)
    }
}

/// `a` turned `t` of the way toward `b`, re-squared.
///
/// A straight interpolation of two orthonormal frames is neither
/// orthogonal nor unit, so the result is Gram-Schmidt'd back into a frame; a
/// blend of two frames a joint's own limit separates never approaches the
/// degenerate half-turn where that would fail.
fn blend(a: Basis, b: Basis, t: f64) -> Basis {
    let lerp = |x: Body, y: Body| x.scaled(1.0 - t).plus(y.scaled(t));
    let forward = unit(lerp(a.forward, b.forward));
    let side = unit(lerp(a.up, b.up).cross(forward));
    Basis {
        forward,
        side,
        up: unit(forward.cross(side)),
    }
}

/// `direction` as a unit vector, or the up axis where it has no length.
fn unit(direction: Body) -> Body {
    let length = direction.length();
    if length > 0.0 {
        direction.scaled(1.0 / length)
    } else {
        Body::UP
    }
}

/// Where the near side of `hoop` begins, for a camera `view` leads to.
///
/// The visible half runs a half turn from there. It ends where the surface
/// turns away, which is where the ring is widest across the way the surface runs
/// as it is seen: of an ellipse a closed-form arctangent rather than a search, and
/// of one cut aslant the limb's own edges still, whichever way the cut itself
/// faces.
#[must_use]
pub fn near(hoop: Hoop, view: Body) -> f64 {
    let across = hoop.along.cross(view);
    // The normal leans most toward the camera a quarter turn on.
    mathf::atan2(-hoop.wide.dot(across), hoop.deep.dot(across)) - core::f64::consts::FRAC_PI_2
}

/// How far round a ring one shaded strip spans.
pub const STRIP: f64 = core::f64::consts::PI / BANDS_REAL as f64;

/// How lit a surface facing `normal` is, rounded to the tone ladder.
///
/// Rounded rather than continuous because the whole figure has to stay
/// drawable in a small, exactly-known set of colours: a continuum would make
/// every pixel its own tone and there would be nothing for the art harness
/// to count.
#[must_use]
pub fn level(normal: Body, light: Body) -> u32 {
    let facing = mathf::fmax(0.0, -normal.dot(light));
    let lit = AMBIENT + (1.0 - AMBIENT) * facing;
    // Bracketed into the ladder above, so the rounding cannot leave it.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "`lit` is inside 0..=1 and the product is rounded below the \
                  ladder's own length"
    )]
    let step = (mathf::clamp(lit, 0.0, 1.0) * f64::from(LEVELS - 1) + 0.5) as u32;
    step.min(LEVELS - 1)
}

/// `tone` at ladder step `level`.
///
/// One definition, because the art harness derives the set of colours the
/// figure may paint in from exactly this and a rig's declared tones.
#[must_use]
pub fn shaded(tone: tairix_raster::Color, level: u32) -> tairix_raster::Color {
    let step = level.min(LEVELS - 1);
    let numerator = u32::from(u8::try_from(step).unwrap_or(0)) + LADDER_FLOOR;
    let denominator = LEVELS - 1 + LADDER_FLOOR;
    let scale =
        |channel: u8| u8::try_from(u32::from(channel) * numerator / denominator).unwrap_or(channel);
    tairix_raster::Color::rgba(scale(tone.r), scale(tone.g), scale(tone.b), tone.a)
}

/// How far up the ladder the darkest step sits.
///
/// The shaded side keeps most of its own colour: a figure whose far side
/// went to a fraction of its tone reads as two objects rather than one lit
/// from the side.
const LADDER_FLOOR: u32 = 7;

#[cfg(test)]
#[path = "mesh/tests.rs"]
mod tests;
