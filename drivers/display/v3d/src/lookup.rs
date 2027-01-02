//! What the TMU is asked of a texture: the registers a lookup's coordinates are
//! written to and the writes that issue it, what its configuration words ask
//! past the states they name, and which of all that can be asked Mesa's reading
//! of the 4.2 (MIT) has the TMU run.

use crate::qpu::Magic;
use crate::texture::{
    HALVES, LOOKUP_OP, P2_AUTOLOD_OFF, P2_COMPONENT, P2_GATHER, P2_LEVEL_QUERY, P2_OFFSETS, P2_OP,
};

/// A register a lookup's coordinates and parameters are written to before the
/// write that issues it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum Coordinate {
    /// `t`.
    T,
    /// `r`.
    R,
    /// The array index.
    I,
    /// The level a sample or fetch reads, or what moves the one a sample's
    /// quad gives it.
    B,
    /// The depth reference.
    Dref,
    /// Each lane's own offsets.
    Offsets,
}

impl Coordinate {
    /// The one `magic` is, if it is one.
    pub(crate) const fn of(magic: Magic) -> Option<Self> {
        Some(match magic {
            Magic::Tmut => Self::T,
            Magic::Tmur => Self::R,
            Magic::Tmui => Self::I,
            Magic::Tmub => Self::B,
            Magic::Tmudref => Self::Dref,
            Magic::Tmuoff => Self::Offsets,
            _ => return None,
        })
    }
}

/// The write that issues a lookup, its `s` coordinate.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum Issue {
    /// `tmus`: a sample at the level its quad's coordinates give, that
    /// level's query, or a gather.
    Regular,
    /// `tmuslod`: a sample at the level `tmub` holds.
    Level,
    /// `tmuscm`: a cube's sample, at either, its level's query or its gather.
    Cube,
    /// `tmusf`: a fetch, or a texel written.
    Fetch,
}

impl Issue {
    /// The one a write of `magic` is, if it is one.
    pub(crate) const fn of(magic: Magic) -> Option<Self> {
        Some(match magic {
            Magic::Tmus => Self::Regular,
            Magic::Tmuslod => Self::Level,
            Magic::Tmuscm => Self::Cube,
            Magic::Tmusf => Self::Fetch,
            _ => return None,
        })
    }
}

/// Those of its registers a lookup is given, a bit each.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Registers(u8);

impl Registers {
    /// Whether `register` is among them.
    pub(crate) const fn has(self, register: Coordinate) -> bool {
        self.0 >> register as u8 & 1 == 1
    }

    /// Those and `register`, none where it is among them already.
    pub(crate) fn with(self, register: Coordinate) -> Option<Self> {
        (!self.has(register)).then_some(Self(self.0 | 1 << register as u8))
    }

    /// How many they are.
    pub(crate) const fn count(self) -> u32 {
        self.0.count_ones()
    }
}

/// What a lookup's third configuration word asks: nothing, by default, as where
/// it has none.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Third {
    /// Whether the level its quad's coordinates give is turned off.
    pub(crate) level_off: bool,
    /// The channel it gathers of the four texels about its place.
    pub(crate) gathers: Option<u8>,
    /// Whether it answers the level a sample would read in place of a sample.
    pub(crate) query: bool,
    /// How far each axis is moved in every lane, as its field holds it.
    pub(crate) offsets: [u32; 3],
}

impl Third {
    /// What `word` asks; `None` for one holding a bit no lookup is known by.
    pub(crate) fn of(word: u32) -> Option<Self> {
        const KNOWN: u32 = P2_OP.mask()
            | P2_AUTOLOD_OFF.mask()
            | P2_LEVEL_QUERY.mask()
            | P2_COMPONENT.mask()
            | P2_GATHER.mask()
            | P2_OFFSETS[0].mask()
            | P2_OFFSETS[1].mask()
            | P2_OFFSETS[2].mask();
        let component = P2_COMPONENT.get(word);
        let gathers = P2_GATHER.get(word) != 0;
        if word & !KNOWN != 0 || P2_OP.get(word) != LOOKUP_OP || (component != 0 && !gathers) {
            return None;
        }
        let component = u8::try_from(component).ok()?;
        Some(Self {
            level_off: P2_AUTOLOD_OFF.get(word) != 0,
            gathers: gathers.then_some(component),
            query: P2_LEVEL_QUERY.get(word) != 0,
            offsets: P2_OFFSETS.map(|field| field.get(word)),
        })
    }
}

/// The shape of what a lookup reads or writes, by the coordinates it is given.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum Shape {
    /// A row.
    Row,
    /// A plane.
    Plane,
    /// A volume.
    Volume,
    /// A cube's faces.
    Cube,
}

impl Shape {
    /// The axes it has within a layer.
    pub(crate) const fn axes(self) -> usize {
        match self {
            Self::Row => 1,
            Self::Plane | Self::Cube => 2,
            Self::Volume => 3,
        }
    }
}

/// A lookup as it is issued, past the states it names.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is a bit the TMU reads apart"
)]
pub(crate) struct Lookup {
    /// The write issuing it.
    pub(crate) issue: Issue,
    /// The registers written for it.
    pub(crate) given: Registers,
    /// Whether it is given a texel to write.
    pub(crate) writes: bool,
    /// The words it returns, a bit each, and whether each holds two halves.
    pub(crate) returned: u8,
    pub(crate) halves: bool,
    /// Whether it is made for whole quads, not the covered lanes alone.
    pub(crate) quads: bool,
    /// Whether it names a sampler's state.
    pub(crate) sampler: bool,
    /// What its third word asks.
    pub(crate) third: Third,
}

impl Lookup {
    /// The shape of what it reads or writes, where the TMU is known to run such
    /// a lookup; `None` for any other, what it answers a lane being unknown.
    pub(crate) fn shape(&self) -> Option<Shape> {
        let has = |register| self.given.has(register);
        let shape = match (self.issue, has(Coordinate::T), has(Coordinate::R)) {
            (Issue::Cube, true, true) => Shape::Cube,
            (Issue::Cube, ..) | (_, false, true) => return None,
            (_, false, false) => Shape::Row,
            (_, true, false) => Shape::Plane,
            (_, true, true) => Shape::Volume,
        };
        let (layer, level) = (has(Coordinate::I), has(Coordinate::B));
        let (reference, apart) = (has(Coordinate::Dref), has(Coordinate::Offsets));
        let Third {
            level_off,
            gathers,
            query,
            offsets,
        } = self.third;
        let (gathers, together) = (gathers.is_some(), offsets != [0; 3]);
        let reads = !self.writes;
        let asked = match self.issue {
            Issue::Fetch => {
                let texel = !(gathers || reference || level_off || query);
                texel && (reads || !(level || apart))
            }
            Issue::Level => reads && !gathers && !query && level,
            Issue::Regular | Issue::Cube if query => {
                let alone = !(gathers || level_off || layer || level || reference);
                let two = self.returned & !HALVES == 0 && !self.halves;
                reads && self.quads && alone && !apart && !together && two
            }
            Issue::Regular | Issue::Cube if !level_off => {
                reads && self.quads && !gathers && !(shape == Shape::Cube && apart)
            }
            Issue::Regular => reads && gathers && !level && shape == Shape::Plane,
            Issue::Cube => reads && gathers != level && !apart,
        };
        let returns = if reads {
            self.returned != 0 && (!self.halves || self.returned & !HALVES == 0)
        } else {
            self.returned == 0
        };
        let moved = if shape == Shape::Cube {
            !together
        } else {
            !(apart && together) && offsets.iter().skip(shape.axes()).all(|&by| by == 0)
        };
        let layered = !(shape == Shape::Volume && layer);
        let sampled = self.sampler == (self.issue != Issue::Fetch);
        (asked && returns && moved && layered && sampled).then_some(shape)
    }
}

#[cfg(test)]
#[path = "lookup_tests.rs"]
mod tests;
