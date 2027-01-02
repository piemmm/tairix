//! What a device keeps for as long as the scene is shown: the land's images, the grain of
//! everything, and the vertices of all that stands in it.

use alloc::vec::Vec;
use core::ops::Range;

use tairix_gpu::kit::{flat, level_copy, Held, Kit, Picture};
use tairix_gpu::{
    BufferUsage, CommandBuffer, CopyRegion, Error, Format, ImageDesc, ImageUsage, IndexFormat,
    Indices,
};

use crate::crag::{Rock, CUTS, SHAPES, WAYS};
use crate::grain::LAYERS;
use crate::mesh::{self, Rings};
use crate::scene::{Stock, CLOUDS};
use crate::solid::{Corner, Mesh};
use crate::turf;

/// A shape's vertices and the triangles between them.
#[derive(Debug)]
pub(super) struct Shape {
    pub(super) vertices: Held,
    corners: Held,
    format: IndexFormat,
    pub(super) count: u32,
}

impl Shape {
    /// Its triangles.
    pub(super) const fn order(&self) -> Indices<'_> {
        Indices {
            buffer: self.corners.buffer(),
            offset: 0,
            format: self.format,
        }
    }

    /// Those of them a rock seen from `way` is drawn by.
    pub(super) fn way(&self, way: u32) -> Range<u32> {
        let each = self.count / WAYS;
        let from = way * each;
        from..from + each
    }
}

/// What never changes.
#[derive(Debug)]
pub(super) struct Lasting {
    pub(super) heights: Picture,
    pub(super) ground: Picture,
    pub(super) cover: Picture,
    pub(super) lit: Picture,
    pub(super) grain: Picture,
    pub(super) clouds: Picture,
    pub(super) patch: Shape,
    pub(super) rings: Shape,
    pub(super) tower: Shape,
    pub(super) far: Shape,
    /// Each rock's cuts, and the blades of a square of turf.
    pub(super) rocks: [[Shape; CUTS]; SHAPES],
    pub(super) blades: [Shape; turf::COUNT],
    pub(super) stars: Held,
    pub(super) star_count: u32,
}

/// Bytes on their way to a device's own memory, and the commands that carry them there.
pub(super) struct Carried<'k> {
    kit: &'k Kit,
    near: Vec<Held>,
    commands: &'k mut CommandBuffer,
}

fn small(of: usize) -> Result<u32, Error> {
    u32::try_from(of).map_err(|_| Error::TooLarge)
}

/// `parts` one after another.
fn bytes<const N: usize>(parts: impl ExactSizeIterator<Item = [u8; N]>) -> Result<Vec<u8>, Error> {
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(parts.len() * N)
        .map_err(|_| Error::OutOfMemory)?;
    bytes.extend(parts.flatten());
    Ok(bytes)
}

impl<'k> Carried<'k> {
    pub(super) const fn new(kit: &'k Kit, commands: &'k mut CommandBuffer) -> Self {
        Self {
            kit,
            near: Vec::new(),
            commands,
        }
    }

    /// The bytes, which the commands read until the device is done with them.
    pub(super) fn held(self) -> Vec<Held> {
        self.near
    }

    /// `bytes` where the device reads them.
    fn staged(&mut self, bytes: &[u8]) -> Result<&Held, Error> {
        let size = bytes.len() as u64;
        let held = self.kit.near_buffer(size, BufferUsage::TRANSFER_SRC)?;
        held.put(0, bytes)?;
        self.near.try_reserve(1).map_err(|_| Error::OutOfMemory)?;
        self.near.push(held);
        self.near.last().ok_or(Error::Stale)
    }

    /// A buffer of `bytes` for `usage`.
    fn buffer(&mut self, bytes: &[u8], usage: BufferUsage) -> Result<Held, Error> {
        let size = bytes.len() as u64;
        let usage = usage.with(BufferUsage::TRANSFER_DST);
        let held = self.kit.buffer(size, usage)?;
        self.staged(bytes)?;
        let near = self.near.last().ok_or(Error::Stale)?;
        let copy = CopyRegion {
            src_offset: 0,
            dst_offset: 0,
            size,
        };
        self.commands
            .copy_buffer(near.buffer(), held.buffer(), &[copy])?;
        Ok(held)
    }

    /// An image of `format`, so many texels wide and tall, of `levels`: each its layers one
    /// after another.
    fn image<const BYTES: usize>(
        &mut self,
        (format, (wide, tall), layers): (Format, (usize, usize), usize),
        levels: &[Vec<[u8; BYTES]>],
    ) -> Result<Picture, Error> {
        let (size, layers) = ((small(wide)?, small(tall)?), small(layers)?);
        let desc = ImageDesc {
            mip_levels: small(levels.len())?,
            array_layers: layers,
            usage: ImageUsage::SAMPLED.with(ImageUsage::TRANSFER_DST),
            ..flat(size, format)
        };
        let picture = self.kit.picture(&desc)?;
        for (level, texels) in (0..).zip(levels) {
            let bytes = texels.as_flattened();
            self.staged(bytes)?;
            let near = self.near.last().ok_or(Error::Stale)?;
            let each = bytes.len() as u64 / u64::from(layers);
            for layer in 0..layers {
                let from = (each * u64::from(layer), small(BYTES)?);
                self.commands.copy_buffer_to_image(
                    near.buffer(),
                    picture.image(),
                    &[level_copy(&desc, (level, layer), from)],
                )?;
            }
        }
        Ok(picture)
    }

    /// The shape of `vertices`, its triangles between the ones `order` names.
    fn shape(
        &mut self,
        vertices: &[u8],
        (order, format): (&[u8], IndexFormat),
    ) -> Result<Shape, Error> {
        let each = match format {
            IndexFormat::U16 => 2,
            IndexFormat::U32 => 4,
        };
        Ok(Shape {
            vertices: self.buffer(vertices, BufferUsage::VERTEX)?,
            corners: self.buffer(order, BufferUsage::INDEX)?,
            format,
            count: small(order.len() / each)?,
        })
    }

    fn mesh(&mut self, mesh: &Mesh) -> Result<Shape, Error> {
        let vertices = bytes(mesh.corners.iter().map(Corner::bytes))?;
        let order = bytes(mesh.order.iter().map(|at| at.to_le_bytes()))?;
        self.shape(&vertices, (&order, IndexFormat::U32))
    }

    fn rock(&mut self, rock: &Rock) -> Result<Shape, Error> {
        let vertices = rock.corners.as_flattened();
        let vertices = bytes(vertices.iter().map(|part| part.to_le_bytes()))?;
        let order = bytes(rock.order.iter().map(|at| at.to_le_bytes()))?;
        self.shape(&vertices, (&order, IndexFormat::U16))
    }
}

/// What `make` makes of each of `items`.
fn each<T, U, const N: usize>(
    items: &[T; N],
    mut make: impl FnMut(&T) -> Result<U, Error>,
) -> Result<[U; N], Error> {
    let mut all = Vec::new();
    all.try_reserve_exact(N).map_err(|_| Error::OutOfMemory)?;
    for item in items {
        all.push(make(item)?);
    }
    all.try_into().map_err(|_| Error::Stale)
}

impl Lasting {
    /// `stock`, on its way by `carried`.
    pub(super) fn new(carried: &mut Carried<'_>, stock: &Stock) -> Result<Self, Error> {
        let side = (stock.side, stock.side);
        let (places, corners) = mesh::patch().map_err(|_| Error::OutOfMemory)?;
        let places = bytes(places.iter().map(|&[x, z]| {
            let ([a, b], [c, d]) = (x.to_le_bytes(), z.to_le_bytes());
            [a, b, c, d]
        }))?;
        let corners = bytes(corners.iter().map(|at| at.to_le_bytes()))?;
        let rings = Rings::new().map_err(|_| Error::OutOfMemory)?;
        let ring_places = rings.vertices.as_flattened();
        let ring_places = bytes(ring_places.iter().map(|part| part.to_le_bytes()))?;
        let ring_corners = bytes(rings.corners.iter().map(|at| at.to_le_bytes()))?;
        let stars = bytes(
            stock
                .stars
                .as_flattened()
                .iter()
                .map(|part| part.to_le_bytes()),
        )?;
        let rocks = each(&stock.rocks, |cuts| each(cuts, |cut| carried.rock(cut)))?;
        let blades = each(&stock.blades, |cut| {
            let order = bytes(cut.order.iter().map(|at| at.to_le_bytes()))?;
            carried.shape(cut.corners.as_flattened(), (&order, IndexFormat::U16))
        })?;
        Ok(Self {
            heights: carried.image((Format::R16Unorm, side, 1), &stock.heights)?,
            ground: carried.image((Format::Rgba8Unorm, side, 1), &stock.ground)?,
            cover: carried.image((Format::Rgba8Unorm, side, 1), &stock.cover)?,
            lit: carried.image(
                (Format::Rgba8Unorm, (stock.lit.side, stock.lit.side), 1),
                core::slice::from_ref(&stock.lit.texels),
            )?,
            grain: carried.image(
                (
                    Format::Rgba8Unorm,
                    (stock.grain.side(), stock.grain.side()),
                    LAYERS.len(),
                ),
                stock.grain.levels(),
            )?,
            clouds: carried.image((Format::R8Unorm, CLOUDS, 1), &stock.clouds)?,
            patch: carried.shape(&places, (&corners, IndexFormat::U16))?,
            rings: carried.shape(&ring_places, (&ring_corners, IndexFormat::U32))?,
            tower: carried.mesh(&stock.tower)?,
            far: carried.mesh(&stock.far)?,
            rocks,
            blades,
            stars: carried.buffer(&stars, BufferUsage::VERTEX)?,
            star_count: small(stock.stars.len())?,
        })
    }
}
