//! The records in memory a draw's packet names: its stages' programs and what
//! they ask of the hardware, and the one attribute the hardware loads.
//!
//! Each field is placed as Mesa's `v3d_packet.xml` (MIT) places it for the
//! 4.2, every one within one of its record's 32-bit words.

use super::{Address, Unencodable};
use crate::program::ProgramWord;

/// The words of a [`ShaderRecord`].
pub const SHADER_RECORD_WORDS: usize = 9;

/// The words of an attribute's record.
pub const ATTRIBUTE_RECORD_WORDS: usize = 4;

/// The bytes of the values an attribute's missing channels take, four words
/// for each of the sixteen attributes the hardware loads at most.
pub const DEFAULT_ATTRIBUTE_BYTES: u32 = 16 * 16;

/// A field of one of a record's words.
type Field<const WIDTH: u32> = crate::field::Field<WIDTH, u32>;

tairix_util::flags! {
    /// What a draw's programs ask of the hardware, each flag the record's own
    /// bit.
    pub struct Asked(u32) {
        /// A shaded vertex carries its point's size.
        const POINT_SIZE = 1;
        /// The coordinate program reads the number of its vertex.
        const COORDINATE_VERTEX = 1 << 2;
        /// It reads the number of its instance.
        const COORDINATE_INSTANCE = 1 << 3;
        /// The vertex program reads the number of its vertex.
        const VERTEX_VERTEX = 1 << 5;
        /// It reads the number of its instance.
        const VERTEX_INSTANCE = 1 << 6;
        /// The fragment program writes its fragments' depths, which then
        /// tests them against the depth and stencil held.
        const WRITES_DEPTH = 1 << 8;
        /// Neither test is made before the fragment program runs.
        const LATE_TESTS = 1 << 9;
        /// The fragment program reads W at its pixel's centre.
        const CENTRE_W = 1 << 12;
        /// No place on a point precedes the fragment program's varyings.
        const NO_POINT_PLACE = 1 << 18;
        /// The fragments a batch of the fragment program runs are one
        /// primitive's alone, so no two of them are of one pixel.
        const ONE_PRIMITIVE = 1 << 19;
    }
}

impl Asked {
    /// Every one.
    const ALL: Self = Self::POINT_SIZE
        .with(Self::COORDINATE_VERTEX)
        .with(Self::COORDINATE_INSTANCE)
        .with(Self::VERTEX_VERTEX)
        .with(Self::VERTEX_INSTANCE)
        .with(Self::WRITES_DEPTH)
        .with(Self::LATE_TESTS)
        .with(Self::CENTRE_W)
        .with(Self::NO_POINT_PLACE)
        .with(Self::ONE_PRIMITIVE);
}

/// A stage of a draw.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct StageRecord {
    /// Its program.
    pub program: ProgramWord,
    /// Where its uniform stream lies.
    pub uniforms: Address,
}

/// A stage run for a draw's vertices.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct VertexRecord {
    /// The stage.
    pub stage: StageRecord,
    /// The sectors of the VPM a batch of its vertices takes, what it reads and
    /// then what it writes sharing them: below sixteen.
    pub sectors: u8,
}

/// The programs a draw runs.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ShaderRecord {
    /// What they ask of the hardware.
    pub asked: Asked,
    /// The components of varyings the fragment program loads, a point's place
    /// apart.
    pub varyings: u8,
    /// Where [`DEFAULT_ATTRIBUTE_BYTES`] of what an attribute's missing
    /// channels take lie.
    pub defaults: Address,
    /// The coordinate stage, which places vertices for the binner.
    pub coordinate: VertexRecord,
    /// The vertex stage, which places them for the renderer.
    pub vertex: VertexRecord,
    /// The fragment stage.
    pub fragment: StageRecord,
}

/// The first word's flags no draw goes without: its primitives are clipped.
const CLIPPED: u32 = 1 << 1;
const VARYINGS: Field<8> = Field::new(24);

/// The second word: the VPM each vertex stage's batches take. What a batch
/// reads and what it writes share one segment, and the hardware is asked to
/// keep room for no more than one, no stage coming between a draw's vertices
/// and its fragments.
const COORDINATE_SECTORS: Field<4> = Field::new(0);
const COORDINATE_INPUT: Field<4> = Field::new(8);
const VERTEX_SECTORS: Field<4> = Field::new(16);
const VERTEX_INPUT: Field<4> = Field::new(24);

/// The input a stage sharing one segment states.
const SHARED_INPUT: u32 = 1;

impl ShaderRecord {
    /// Its words, as memory holds them.
    ///
    /// # Errors
    ///
    /// [`Unencodable::Range`] for a flag no record holds or a segment past
    /// its field, and [`Unencodable::Misaligned`] for a program off its
    /// alignment.
    pub fn pack(&self) -> Result<[u32; SHADER_RECORD_WORDS], Unencodable> {
        let sectors = |field: Field<4>, of: &VertexRecord| {
            let sectors = u32::from(of.sectors);
            if sectors == 0 || !Field::<4>::holds(sectors) {
                return Err(Unencodable::Range);
            }
            Ok(field.put(sectors))
        };
        let program = |stage: &StageRecord| stage.program.bits().ok_or(Unencodable::Misaligned);
        if !Asked::ALL.contains(self.asked) {
            return Err(Unencodable::Range);
        }
        Ok([
            self.asked.bits() | CLIPPED | VARYINGS.put(self.varyings.into()),
            sectors(COORDINATE_SECTORS, &self.coordinate)?
                | COORDINATE_INPUT.put(SHARED_INPUT)
                | sectors(VERTEX_SECTORS, &self.vertex)?
                | VERTEX_INPUT.put(SHARED_INPUT),
            self.defaults,
            program(&self.fragment)?,
            self.fragment.uniforms,
            program(&self.vertex.stage)?,
            self.vertex.stage.uniforms,
            program(&self.coordinate.stage)?,
            self.coordinate.stage.uniforms,
        ])
    }

    /// The record `words` hold; `None` for one no draw of the driver's has.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn unpack(words: [u32; SHADER_RECORD_WORDS]) -> Option<Self> {
        let stage = |program: u32, uniforms: u32| {
            Some(StageRecord {
                program: ProgramWord::of(program)?,
                uniforms,
            })
        };
        let [first, segments, defaults, fragment, fragment_stream, vertex, vertex_stream, coordinate, coordinate_stream] =
            words;
        let record = Self {
            asked: Asked::from_bits(first & Asked::ALL.bits()),
            varyings: VARYINGS.byte(first),
            defaults,
            coordinate: VertexRecord {
                stage: stage(coordinate, coordinate_stream)?,
                sectors: COORDINATE_SECTORS.byte(segments),
            },
            vertex: VertexRecord {
                stage: stage(vertex, vertex_stream)?,
                sectors: VERTEX_SECTORS.byte(segments),
            },
            fragment: stage(fragment, fragment_stream)?,
        };
        (record.pack() == Ok(words)).then_some(record)
    }
}

const ATTRIBUTE_SIZE: Field<2> = Field::new(0);
const ATTRIBUTE_TYPE: Field<3> = Field::new(2);
const ATTRIBUTE_READ_BY_COORDINATE: Field<4> = Field::new(8);
const ATTRIBUTE_READ_BY_VERTEX: Field<4> = Field::new(12);

/// The type of a float.
const ATTRIBUTE_FLOAT: u32 = 2;

/// The record of the attribute a draw gives the hardware, which must load one
/// for either vertex stage (Broadcom's GFXH-930) though no program reads it:
/// the float at `address`, for every vertex.
#[must_use]
pub const fn unread_attribute(address: Address) -> [u32; ATTRIBUTE_RECORD_WORDS] {
    let form = ATTRIBUTE_SIZE.put(1)
        | ATTRIBUTE_TYPE.put(ATTRIBUTE_FLOAT)
        | ATTRIBUTE_READ_BY_COORDINATE.put(1)
        | ATTRIBUTE_READ_BY_VERTEX.put(1);
    [address, form, 0, 0]
}

#[cfg(test)]
#[path = "../cl_shader_tests.rs"]
mod tests;
