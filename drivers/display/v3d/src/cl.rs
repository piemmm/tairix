//! The control lists the V3D 4.2's control list executor runs: the packets a
//! binning or rendering job is made of, encoded as the executor reads them.
//!
//! A packet is an opcode byte, then a payload of fields packed from its first
//! bit, each placed as Mesa's `v3d_packet.xml` (MIT) places it for the 4.2.
//! [`Packet`] is every packet the driver writes, those of a frame and those of
//! its draws; [`shader`] is the records in memory a draw's packet names. One
//! placement serves both directions, so the encoder and the test model's
//! decoder cannot disagree. A field a packet here does not model is written
//! zero, and a decoded one holding anything else is refused.

use core::ops::Range;

use crate::info::LINE_BYTES;
use crate::platform::Carve;

mod draw;
mod frame;
pub mod shader;

pub use draw::BLEND_FACTORS;

pub use draw::{
    BlendConfig, BlendConstant, BlendEnables, CentroidFlags, ClipWindow, ClipperXy, ClipperZ,
    ColourMasks, Configuration, DepthOffset, DepthRange, Faces, FlatFlags, IndexBuffer,
    IndexedDraw, InstancedIndexedDraw, InstancedVertexDraw, LineWidth, NoPerspectiveFlags,
    PointSize, SampleMask, ShaderState, Stages, StencilConfig, VaryingFlags, VertexCache,
    VertexDraw, ViewportCentre, FLAGGED_VARYINGS, VARYING_RUNS,
};
pub use frame::{
    Binning, BlockSize, Bpp, Clamp, ClearPart, Decimate, DepthDirection, DepthType,
    GenericTileList, ImageFormat, InitialBlockSize, InternalType, Load, MemoryFormat, RenderConfig,
    Rendering, Store, SupertileCoordinates, Supertiles, TargetFormat, TileBuffer, TileContents,
    TileListBase, Transfer,
};
pub(crate) use frame::{MAX_PITCH, PADDING_STATED};

/// A device address: what the V3D's MMU translates.
pub type Address = u32;

/// The render targets a tile holds at most.
pub const MAX_TARGETS: usize = 4;

/// A field of a payload, whose bits are counted from its first byte's lowest.
type Field<const WIDTH: u32> = crate::field::Field<WIDTH, u128>;

/// What a packet carries after its opcode.
trait Payload: Sized {
    /// The bytes it takes.
    const BYTES: usize;

    /// Its fields in place.
    fn bits(&self) -> Result<u128, Unencodable>;

    /// The payload of `bits`, `None` where a field holds no value of its own.
    #[cfg(any(test, feature = "test-support"))]
    fn of(bits: u128) -> Option<Self>;
}

/// Every packet, once: its opcode, and what follows it. A packet always
/// written alike is its name and its payload's bytes; every other is named by
/// what it carries.
macro_rules! packets {
    (
        fixed { $( $(#[$fixed_doc:meta])* $fixed_code:literal => $fixed:ident $bytes:expr, )+ }
        carrying { $( $(#[$doc:meta])* $code:literal => $name:ident, )+ }
    ) => {
        /// One packet of a control list.
        #[derive(Copy, Clone, Debug, PartialEq)]
        pub enum Packet {
            $( $(#[$fixed_doc])* $fixed, )+
            $( $(#[$doc])* $name($name), )+
        }

        $(
            impl From<$name> for Packet {
                fn from(payload: $name) -> Self {
                    Self::$name(payload)
                }
            }
        )+

        /// The bytes of the longest packet.
        pub const MAX_PACKET_BYTES: usize =
            1 + longest(&[$( $bytes.len(), )+ $( <$name as Payload>::BYTES, )+]);

        impl Packet {
            /// Its opcode, and its payload's bytes and bits.
            fn parts(&self) -> Result<(u8, usize, u128), Unencodable> {
                Ok(match self {
                    $( Self::$fixed => ($fixed_code, $bytes.len(), little_endian(&$bytes)), )+
                    $( Self::$name(payload) => (
                        $code,
                        <$name as Payload>::BYTES,
                        payload.bits()?,
                    ), )+
                })
            }
        }

        /// The packet at the start of `bytes`, and its length.
        ///
        /// # Errors
        ///
        /// Why the bytes are no packet this driver writes.
        #[cfg(any(test, feature = "test-support"))]
        pub fn decode(bytes: &[u8]) -> Result<(Packet, usize), Undefined> {
            let (&opcode, rest) = bytes.split_first().ok_or(Undefined::Truncated)?;
            let (packet, payload) = match opcode {
                $( $fixed_code => {
                    let held = rest.get(..$bytes.len()).ok_or(Undefined::Truncated)?;
                    if *held != $bytes {
                        return Err(Undefined::Field(opcode));
                    }
                    (Packet::$fixed, held.len())
                } )+
                $( $code => {
                    (Packet::$name(carried(opcode, rest)?), <$name as Payload>::BYTES)
                } )+
                _ => return Err(Undefined::Opcode(opcode)),
            };
            Ok((packet, 1 + payload))
        }
    };
}

packets! {
    fixed {
        /// Ends a binning list, once every tile's list is written.
        4 => Flush [0u8; 0],
        /// Begins a binning list proper, after how its frame is binned.
        6 => StartTileBinning [0u8; 0],
        /// Ends a rendering list.
        13 => EndOfRendering [0u8; 0],
        /// Returns from a sub-list to the list that branched to it.
        18 => Return [0u8; 0],
        /// Discards what the vertex cache holds.
        19 => FlushVcdCache [0u8; 0],
        /// Runs the current tile's binned list, of the frame's one set.
        21 => BranchToImplicitTileList [0u8],
        /// Clears the tile's every buffer: each of its render targets, and its
        /// depth and stencil.
        25 => ClearTileBuffers [0b11u8],
        /// Ends a tile's loads.
        26 => EndOfLoads [0u8; 0],
        /// Ends a tile.
        27 => EndOfTile [0u8; 0],
        /// The tile's binned list starts at its first instance, as the binner
        /// assumes.
        54 => FirstInstance [0u8; 4],
        /// Its primitives are triangles until it says otherwise, as the binner
        /// assumes.
        56 => TriangleList [2u8],
        /// No varying is interpolated by its centroid.
        88 => NoCentroid [0u8; 0],
        /// No varying is flat.
        97 => NoFlat [0u8; 0],
        /// Every varying is interpolated in perspective.
        99 => EveryPerspective [0u8; 0],
        /// The frame bins one layer.
        119 => OneLayer [0u8],
        /// The frame's first tile begins.
        124 => FirstTile [0u8; 3],
        /// The tile the executor is at begins.
        125 => ImplicitTile [0u8; 0],
    }
    carrying {
        /// The list every tile of a frame runs.
        20 => GenericTileList,
        /// Renders a supertile.
        23 => SupertileCoordinates,
        /// Stores one of the tile's buffers into memory, or nothing.
        29 => Store,
        /// Loads one of the tile's buffers from memory.
        30 => Load,
        /// Draws indices once.
        32 => IndexedDraw,
        /// Draws indices once for each instance.
        34 => InstancedIndexedDraw,
        /// Draws vertices once.
        36 => VertexDraw,
        /// Draws vertices once for each instance.
        38 => InstancedVertexDraw,
        /// The buffer an indexed draw's indices lie in.
        44 => IndexBuffer,
        /// The programs a draw runs.
        64 => ShaderState,
        /// How many batches of shaded vertices are kept to be used again.
        71 => VertexCache,
        /// A face's stencil test.
        80 => StencilConfig,
        /// The render targets blended into.
        83 => BlendEnables,
        /// How render targets are blended into.
        84 => BlendConfig,
        /// The colour a blend's constant factors read.
        86 => BlendConstant,
        /// The channels of each render target written.
        87 => ColourMasks,
        /// The varyings interpolated by their centroid.
        89 => CentroidFlags,
        /// The samples a fragment may cover.
        91 => SampleMask,
        /// How primitives are rasterised and their fragments tested.
        96 => Configuration,
        /// The flat varyings.
        98 => FlatFlags,
        /// The varyings interpolated without perspective.
        100 => NoPerspectiveFlags,
        /// How large a point is.
        104 => PointSize,
        /// How wide a line is.
        105 => LineWidth,
        /// What a triangle's depth is offset by.
        106 => DepthOffset,
        /// The pixels drawn into.
        107 => ClipWindow,
        /// Where the viewport's centre lies.
        108 => ViewportCentre,
        /// The depths the viewport's two ends lie at.
        109 => DepthRange,
        /// How far the viewport reaches from its centre.
        110 => ClipperXy,
        /// How a clipped depth becomes the viewport's.
        111 => ClipperZ,
        /// How a frame is binned.
        120 => Binning,
        /// A part of how a frame is rendered.
        121 => RenderConfig,
        /// How a frame's tiles group into supertiles.
        122 => Supertiles,
        /// Where the binner wrote a frame's tile lists.
        123 => TileListBase,
        /// How large each tile list's first block is.
        126 => InitialBlockSize,
    }
}

/// The bytes of a packet moving a buffer of the tile, of one stating a part of
/// how a frame is rendered, and of one naming a supertile.
pub(crate) const MOVE_PACKET_BYTES: usize = 1 + <Store as Payload>::BYTES;
pub(crate) const RENDER_CONFIG_PACKET_BYTES: usize = 1 + <RenderConfig as Payload>::BYTES;
pub(crate) const SUPERTILE_PACKET_BYTES: usize = 1 + <SupertileCoordinates as Payload>::BYTES;

/// Why a packet has no encoding.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Unencodable {
    /// A value past its field's width or range.
    Range,
    /// An address off the alignment its field holds.
    Misaligned,
    /// No room left in the list.
    Full,
}

impl Packet {
    /// Write the packet at the start of `out`, answering its bytes.
    ///
    /// # Errors
    ///
    /// Why it has no encoding, or [`Unencodable::Full`] where `out` is
    /// shorter than it.
    pub fn encode(&self, out: &mut [u8]) -> Result<usize, Unencodable> {
        let (code, payload, bits) = self.parts()?;
        let (opcode, rest) = out.split_first_mut().ok_or(Unencodable::Full)?;
        let rest = rest.get_mut(..payload).ok_or(Unencodable::Full)?;
        *opcode = code;
        rest.copy_from_slice(&bits.to_le_bytes()[..payload]);
        Ok(1 + payload)
    }
}

/// The most of `lengths`.
const fn longest(lengths: &[usize]) -> usize {
    let mut most = 0;
    let mut at = 0;
    while at < lengths.len() {
        if lengths[at] > most {
            most = lengths[at];
        }
        at += 1;
    }
    most
}

/// `bytes`, the lowest first, as the bits they hold.
const fn little_endian(bytes: &[u8]) -> u128 {
    let mut bits = 0;
    let mut at = 0;
    while at < bytes.len() {
        bits |= (bytes[at] as u128) << (8 * at);
        at += 1;
    }
    bits
}

/// `value`, from one to `most`, as its field holds it: one less.
fn minus_one(value: u32, most: u32) -> Result<u32, Unencodable> {
    if (1..=most).contains(&value) {
        Ok(value - 1)
    } else {
        Err(Unencodable::Range)
    }
}

/// `value` in `field`, refused past its width.
fn fit<const WIDTH: u32>(field: Field<WIDTH>, value: u32) -> Result<u128, Unencodable> {
    if Field::<WIDTH>::holds(value) {
        Ok(field.put(value))
    } else {
        Err(Unencodable::Range)
    }
}

/// `address` in `field`, which holds it less the low bits its alignment keeps
/// clear, refused off that alignment.
fn aligned<const WIDTH: u32>(field: Field<WIDTH>, address: Address) -> Result<u128, Unencodable> {
    let low = Address::BITS - WIDTH;
    if address.trailing_zeros() < low {
        return Err(Unencodable::Misaligned);
    }
    Ok(field.put(address >> low))
}

/// The address `field` of `bits` holds, less its alignment's low bits.
#[cfg(any(test, feature = "test-support"))]
fn address_of<const WIDTH: u32>(field: Field<WIDTH>, bits: u128) -> Address {
    field.get(bits) << (Address::BITS - WIDTH)
}

/// Whether `field` of `bits` is set.
#[cfg(any(test, feature = "test-support"))]
fn flag(field: Field<1>, bits: u128) -> bool {
    field.get(bits) != 0
}

/// What the CPU writes into the GPU's memory at a time: past the longest
/// packet, and as much as a copy into that memory gains by.
pub const WRITER_BYTES: usize = 1024;

const _: () = assert!(WRITER_BYTES >= MAX_PACKET_BYTES);

/// A control list, or the records and streams its packets name, being
/// written into a part of memory the device reads, a buffer of the writer's
/// at a time. What is written lands whole once [`Self::finish`] answers.
pub struct ListWriter<'a, C> {
    carve: &'a C,
    buffer: &'a mut [u8; WRITER_BYTES],
    /// How much of the buffer is filled, and where in the memory it goes.
    held: usize,
    at: usize,
    /// Where in the memory the part ends.
    end: usize,
}

impl<'a, C: Carve> ListWriter<'a, C> {
    /// Nothing yet, in the bytes `part` of `carve`.
    pub fn new(carve: &'a C, part: Range<usize>, buffer: &'a mut [u8; WRITER_BYTES]) -> Self {
        Self {
            carve,
            buffer,
            held: 0,
            at: part.start,
            end: part.end,
        }
    }

    /// Append `packet`.
    ///
    /// # Errors
    ///
    /// Why it has no encoding, or [`Unencodable::Full`] where the part has no
    /// room for it.
    pub fn push(&mut self, packet: impl Into<Packet>) -> Result<(), Unencodable> {
        if WRITER_BYTES - self.held < MAX_PACKET_BYTES {
            self.flush()?;
        }
        let len = packet.into().encode(&mut self.buffer[self.held..])?;
        self.take(len)
    }

    /// Append `bytes`, packets already encoded.
    ///
    /// # Errors
    ///
    /// [`Unencodable::Full`] where the part has no room for them.
    pub fn bytes(&mut self, bytes: &[u8]) -> Result<(), Unencodable> {
        for bytes in bytes.chunks(WRITER_BYTES) {
            if WRITER_BYTES - self.held < bytes.len() {
                self.flush()?;
            }
            self.buffer[self.held..self.held + bytes.len()].copy_from_slice(bytes);
            self.take(bytes.len())?;
        }
        Ok(())
    }

    /// Append each of `words`, little-endian.
    ///
    /// # Errors
    ///
    /// [`Unencodable::Full`] where the part has no room for one.
    pub fn words(&mut self, words: impl IntoIterator<Item = u32>) -> Result<(), Unencodable> {
        words
            .into_iter()
            .try_for_each(|word| self.bytes(&word.to_le_bytes()))
    }

    /// Pad with zeros, which nothing runs, to an address of a multiple of
    /// `align`, a power of two no greater than a line.
    ///
    /// # Errors
    ///
    /// [`Unencodable::Full`] where the part has no room for the padding, and
    /// [`Unencodable::Range`] for more than a line's.
    pub fn align(&mut self, align: u32) -> Result<(), Unencodable> {
        const PADDING: [u8; LINE_BYTES as usize] = [0; LINE_BYTES as usize];
        let short = self.address()?.wrapping_neg() & (align - 1);
        let padding = PADDING.get(..short as usize).ok_or(Unencodable::Range)?;
        self.bytes(padding)
    }

    /// The device address of the next byte written.
    ///
    /// # Errors
    ///
    /// [`Unencodable::Range`] where it lies past the device's addresses.
    pub fn address(&self) -> Result<Address, Unencodable> {
        u32::try_from(self.at + self.held)
            .ok()
            .and_then(|at| self.carve.address().checked_add(at))
            .ok_or(Unencodable::Range)
    }

    /// Write what is still held into the memory, answering where the part's
    /// next byte would go.
    ///
    /// # Errors
    ///
    /// [`Unencodable::Full`] where the memory does not take it.
    pub fn finish(mut self) -> Result<usize, Unencodable> {
        self.flush()?;
        Ok(self.at)
    }

    /// Count `len` more bytes of the buffer as filled.
    fn take(&mut self, len: usize) -> Result<(), Unencodable> {
        self.held += len;
        if self.at + self.held > self.end {
            return Err(Unencodable::Full);
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), Unencodable> {
        self.carve
            .write(self.at, &self.buffer[..self.held])
            .map_err(|_| Unencodable::Full)?;
        self.at += self.held;
        self.held = 0;
        Ok(())
    }
}

/// Why bytes are no packet this driver writes.
#[cfg(any(test, feature = "test-support"))]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Undefined {
    /// An opcode no packet here has.
    Opcode(u8),
    /// The list ends inside the packet.
    Truncated,
    /// A field holding what no packet here does: its packet's opcode.
    Field(u8),
}

/// Every packet of `bytes`, a whole list, in turn.
///
/// # Errors
///
/// Why the bytes at some packet's place are none this driver writes.
#[cfg(any(test, feature = "test-support"))]
pub fn decode_list(bytes: &[u8]) -> Result<alloc::vec::Vec<Packet>, Undefined> {
    let mut packets = alloc::vec::Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let (packet, len) = decode(&bytes[at..])?;
        packets.push(packet);
        at += len;
    }
    Ok(packets)
}

/// The payload at the start of `rest`, after `opcode`. A field this driver
/// leaves zero must be: the payload read encodes back to its every bit.
#[cfg(any(test, feature = "test-support"))]
fn carried<P: Payload>(opcode: u8, rest: &[u8]) -> Result<P, Undefined> {
    let bits = little_endian(rest.get(..P::BYTES).ok_or(Undefined::Truncated)?);
    P::of(bits)
        .filter(|payload| payload.bits() == Ok(bits))
        .ok_or(Undefined::Field(opcode))
}

#[cfg(test)]
#[path = "cl_tests.rs"]
pub(crate) mod tests;
