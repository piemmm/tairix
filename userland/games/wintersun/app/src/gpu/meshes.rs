//! The ground's meshes in a device's memory: each carried there once, the first frame
//! it is drawn, and kept for as long as the frames after it draw it.
//!
//! A mesh's side is one of a few, so its vertices and its indices each take one of a
//! few sizes: they lie in slabs, a mesh to a slot, and the slabs of a side's meshes
//! are made as they are wanted. A mesh's indices name its vertices where its slab has
//! them and its vertices say where in the realm they lie, so nothing tells one mesh's
//! draw from another's but which indices it takes, and a slab's meshes are drawn by
//! one command.

use alloc::vec::Vec;

use tairix_collections::OrderedMap;
use tairix_gpu::kit::{self, Kit, Staged};
use tairix_gpu::{Buffer, BufferUsage, CommandBuffer, CopyRegion, Error, MAX_COPY_REGIONS};
use tairix_wintersun_art::material;
use tairix_wintersun_art::splat::{QuadPlan, CORNERS};
use tairix_wintersun_net::value::WorldPoint;
use tairix_wintersun_world::blend::{Kind as _, BLEND_SLOTS};
use tairix_wintersun_world::geom::{CHUNK_CELLS, CHUNK_CELLS_LOG2};

use super::shaders::ground::{
    Kind, COARSER_LOG2, COLUMN, DRAWN, PAST_COLUMN, PAST_ROW, ROW, STRIDE,
};
use crate::mesh::{MeshKey, TerrainMesh, Vertex};
use crate::raster::{GENTLE, HALVES, WALLS};

/// How many sides a mesh may have: one for each stride its chunk's cells divide by.
const SIDES: usize = CHUNK_CELLS_LOG2 as usize + 1;

/// The edges a skirt hangs from: north, south, west and east.
const EDGES: u32 = 4;

/// The bytes of a word, which an index is.
const WORD: u64 = 4;

/// The words of a vertex.
const VERTEX_WORDS: u32 = 12;

/// The bytes a vertex takes.
pub(super) const VERTEX_BYTES: u32 = 4 * VERTEX_WORDS;

/// About what a slab's vertices take: many meshes of the least side, a few of the
/// greatest.
const SLAB_BYTES: u64 = 1 << 20;

/// The indices of a quad.
const QUAD: u32 = 6;

/// The vertices along a side of a mesh of class `class`, the finest first.
const fn side(class: usize) -> u32 {
    (CHUNK_CELLS >> class) + 1
}

/// The vertices of a mesh `side` wide: its grid, then for each edge's skirt a vertex
/// at the edge and one hung below it for each along it.
const fn vertices(side: u32) -> u32 {
    side * side + 2 * EDGES * side
}

/// The indices of a mesh `side` wide: its quads', then each edge's skirt's.
const fn indices(side: u32) -> u32 {
    QUAD * (side - 1) * (side - 1) + EDGES * QUAD * (side - 1)
}

/// How many meshes `side` wide a slab holds.
fn slots(side: u32) -> u32 {
    let mesh = u64::from(vertices(side)) * u64::from(VERTEX_BYTES);
    u32::try_from(SLAB_BYTES / mesh).unwrap_or(1).max(1)
}

/// The bits of `value` in the field `(at, bits)` of a word.
const fn placed(value: u32, (at, bits): (u32, u32)) -> u32 {
    (value & ((1 << bits) - 1)) << at
}

/// A vertex to be drawn: what the mesh holds of it, where in the mesh it lies, the
/// quad it is the first corner of, and how it faces, finely and in the mesh alone.
struct Corner {
    vertex: Vertex,
    at: (u32, u32),
    quad: (u32, u32),
    normals: [[i8; 2]; 2],
    below: i32,
}

/// `corner` of `mesh` as the ground's vertex stage reads it.
fn words(mesh: &TerrainMesh, corner: &Corner) -> [u32; VERTEX_WORDS as usize] {
    let Corner {
        vertex,
        at,
        quad,
        normals: [fine, own],
        below,
    } = *corner;
    let WorldPoint { x, y } = mesh.place(at.0, at.1);
    let faces = [fine[0], fine[1], own[0], own[1]].map(i8::cast_unsigned);
    let [warp_x, warp_y] = vertex.warp.map(i16::to_le_bytes);
    // Doublings of a sample's unit, a power of two of a cell's own.
    let spacing = mesh.spacing().cast_unsigned().ilog2() - COARSER_LOG2;
    let mut place = placed(quad.0, COLUMN)
        | placed(quad.1, ROW)
        | placed(at.0 - quad.0, PAST_COLUMN)
        | placed(at.1 - quad.1, PAST_ROW)
        | placed(spacing, STRIDE);
    let (mut grounds, mut grains) = ([0; BLEND_SLOTS], [0; BLEND_SLOTS]);
    let mut weights = [0; BLEND_SLOTS];
    if let Some(plan) = mesh.plan(quad.0, quad.1) {
        place |= placed(u32::try_from(plan.len()).unwrap_or(0), DRAWN);
        let drawn = grounds.iter_mut().zip(&mut grains).zip(&mut weights);
        for ((ground, corners), ((id, grain), weight)) in plan.slots().zip(drawn) {
            *id = ground.id();
            *grain = u8::try_from(material::params(ground).grain_shift).unwrap_or(0);
            let corners: [u8; CORNERS] =
                corners.map(|weight| u8::try_from(weight).unwrap_or(u8::MAX));
            *weight = u32::from_le_bytes(corners);
        }
    }
    let [a, b, c, d] = weights;
    [
        x.cast_unsigned(),
        y.cast_unsigned(),
        vertex.height.saturating_sub(below).cast_unsigned(),
        u32::from_le_bytes(faces),
        u32::from_le_bytes([warp_x[0], warp_x[1], warp_y[0], warp_y[1]]),
        place,
        u32::from_le_bytes(grounds),
        u32::from_le_bytes(grains),
        a,
        b,
        c,
        d,
    ]
}

/// The runs of a mesh's indices its draws take: each kind of quad's, then each edge's
/// skirt's, which are drawn as upright ones are.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
struct Runs {
    plain: u32,
    blended: u32,
    upright: u32,
}

/// Which stages draw the quad of `mesh` whose first corner is `(i, j)`.
fn kind_of(mesh: &TerrainMesh, (i, j): (u32, u32)) -> Kind {
    let steep = [(0, 0), (1, 0), (0, 1), (1, 1)]
        .into_iter()
        .filter_map(|(di, dj)| mesh.vertex(i + di, j + dj))
        .any(|vertex| {
            let [east, south] = vertex.normal.map(i32::from);
            east * east + south * south >= GENTLE
        });
    let grounds = mesh.plan(i, j).map_or(1, QuadPlan::len);
    match (steep, grounds) {
        (true, _) => Kind::Upright,
        (false, 1) => Kind::Plain,
        (false, _) => Kind::Blended,
    }
}

/// Every vertex of `mesh` into `frame`: its grid's, row by row, then each edge's
/// skirt's, an edge's own and the one hung below it in turn.
fn write_vertices(mesh: &TerrainMesh, frame: &mut Staged) -> Result<(), Error> {
    let side = mesh.side();
    let last = side - 1;
    for j in 0..side {
        for i in 0..side {
            let vertex = mesh.vertex(i, j).unwrap_or_default();
            frame.words(words(
                mesh,
                &Corner {
                    vertex,
                    at: (i, j),
                    // The last column and row begin no quad.
                    quad: (i, j),
                    normals: [vertex.normal, mesh.own_normal(i, j)],
                    below: 0,
                },
            ))?;
        }
    }
    for (edge, wall) in WALLS.into_iter().enumerate() {
        for k in 0..side {
            // A skirt is drawn clockwise about the mesh, so its north and east edges'
            // quads begin at the vertex they are numbered by, and the others' past it.
            let (before, along) = (k.saturating_sub(1), k.min(last - 1));
            let (at, quad) = match edge {
                0 => ((k, 0), (along, 0)),
                1 => ((k, last), (before, last - 1)),
                2 => ((0, k), (0, before)),
                _ => ((last, k), (last - 1, along)),
            };
            let vertex = mesh.vertex(at.0, at.1).unwrap_or_default();
            for below in [0, mesh.skirt()] {
                frame.words(words(
                    mesh,
                    &Corner {
                        vertex,
                        at,
                        quad,
                        normals: [wall; 2],
                        below,
                    },
                ))?;
            }
        }
    }
    Ok(())
}

/// Every index of `mesh` into `frame`, its first vertex the `base`th of its slab's:
/// each kind of quad's, then each edge's skirt's. Which kind each is is told in `kinds`.
fn write_indices(
    mesh: &TerrainMesh,
    base: u32,
    (frame, kinds): (&mut Staged, &mut Vec<Kind>),
) -> Result<Runs, Error> {
    let side = mesh.side();
    let last = side - 1;
    kinds.clear();
    kinds
        .try_reserve((last * last) as usize)
        .map_err(|_| Error::OutOfMemory)?;
    kinds.extend((0..last).flat_map(|j| (0..last).map(move |i| kind_of(mesh, (i, j)))));
    let mut counts = [0; 3];
    for (kind, count) in [Kind::Plain, Kind::Blended, Kind::Upright]
        .into_iter()
        .zip(&mut counts)
    {
        for (j, row) in (0..).zip(kinds.chunks(last as usize)) {
            for (i, _) in (0..).zip(row).filter(|&(_, &of)| of == kind) {
                let [first, second] = HALVES;
                let half = |corners: [(u32, u32); 3]| {
                    corners.map(|(di, dj)| base + (j + dj) * side + i + di)
                };
                frame.words(half(first))?;
                frame.words(half(second))?;
                *count += QUAD;
            }
        }
    }
    for edge in 0..EDGES {
        let first = base + side * side + edge * 2 * side;
        // An edge's vertex, and the one hung below it.
        let pair = |k: u32| [first + 2 * k, first + 2 * k + 1];
        for k in 0..last {
            let (from, to) = match edge {
                0 | 3 => (pair(k), pair(k + 1)),
                _ => (pair(k + 1), pair(k)),
            };
            frame.words([from[0], to[0], to[1], from[0], to[1], from[1]])?;
        }
    }
    let [plain, blended, upright] = counts;
    Ok(Runs {
        plain,
        blended,
        upright,
    })
}

/// A slab: memory holding the vertices, then the indices, of so many meshes of one side.
#[derive(Debug)]
pub(super) struct Slab {
    class: usize,
    held: kit::Held,
    /// The slots nothing holds.
    free: Vec<u32>,
    slots: u32,
}

impl Slab {
    fn new(kit: &Kit, class: usize) -> Result<Self, Error> {
        let side = side(class);
        let slots = slots(side);
        let held = kit.buffer(
            u64::from(slots) * mesh_bytes(side),
            BufferUsage::VERTEX
                .with(BufferUsage::INDEX)
                .with(BufferUsage::TRANSFER_DST),
        )?;
        let mut free = Vec::new();
        free.try_reserve_exact(slots as usize)
            .map_err(|_| Error::OutOfMemory)?;
        free.extend((0..slots).rev());
        Ok(Self {
            class,
            held,
            free,
            slots,
        })
    }

    /// The buffer over all of it.
    pub(super) const fn buffer(&self) -> &Buffer {
        self.held.buffer()
    }

    /// Where its indices start, past every slot's vertices.
    pub(super) fn indices_at(&self) -> u64 {
        let side = side(self.class);
        u64::from(self.slots) * u64::from(vertices(side)) * u64::from(VERTEX_BYTES)
    }
}

/// The bytes a mesh `side` wide takes of its slab.
fn mesh_bytes(side: u32) -> u64 {
    u64::from(vertices(side)) * u64::from(VERTEX_BYTES) + u64::from(indices(side)) * WORD
}

/// A mesh held: where, and what its draws take.
#[derive(Copy, Clone, Debug)]
struct Held {
    slab: usize,
    slot: u32,
    runs: Runs,
    /// Whether the frame being recorded draws it, and is to carry it here.
    wanted: bool,
    staged: bool,
    /// The last frame queued that reads it.
    drawn: u64,
}

/// A slot let go, and the last frame queued that reads it.
#[derive(Copy, Clone, Debug)]
struct Gone {
    slab: usize,
    slot: u32,
    drawn: u64,
}

/// A draw of a slab's meshes by one pair of stages: `count` records from the `first`
/// of its frame's on.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(super) struct Batch {
    pub(super) kind: Kind,
    pub(super) slab: usize,
    pub(super) first: u32,
    pub(super) count: u32,
}

/// A run of indices a frame draws: where its slab's nearest comes among the frame's, by
/// which stages, where it comes itself, and which they are.
#[derive(Copy, Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct Run {
    /// What a slab holds stands about as far off, so the nearest slab's drawn first
    /// hides the most of what is behind it before that is shaded.
    nearest: u32,
    kind: Kind,
    order: u32,
    slab: usize,
    first: u32,
    count: u32,
}

/// Every mesh held, and what the frame being drawn takes of them.
#[derive(Debug, Default)]
pub(super) struct Meshes {
    slabs: Vec<Option<Slab>>,
    held: OrderedMap<MeshKey, Held>,
    /// With room for every mesh held, made as each is: letting one go is never refused.
    gone: Vec<Gone>,
    /// Which stages draw each quad of the mesh being staged.
    kinds: Vec<Kind>,
    copies: Vec<(usize, CopyRegion)>,
    /// Where each slab's nearest run comes among the frame's.
    nearest: Vec<Option<u32>>,
    runs: Vec<Run>,
    batches: Vec<Batch>,
}

impl Meshes {
    /// Hold every one of `meshes` and no other in `kit`'s memory, those not held yet staged
    /// in `frame`: a slot let go is another's once the frames that read it are drawn, as
    /// those through `done` are.
    ///
    /// What the view no longer draws is let go first, so it makes room for what it does,
    /// in this frame or the next.
    ///
    /// # Errors
    ///
    /// The device's refusal of memory, and the host's.
    pub(super) fn hold(
        &mut self,
        kit: &Kit,
        frame: &mut Staged,
        meshes: &[&TerrainMesh],
        done: u64,
    ) -> Result<(), Error> {
        for held in self.held.values_mut() {
            held.wanted = false;
        }
        for mesh in meshes {
            if let Some(held) = self.held.get_mut(&mesh.key()) {
                held.wanted = true;
            }
        }
        self.let_go(|held| held.wanted);
        self.settle(done);
        self.copies.clear();
        for mesh in meshes {
            if self.held.contains_key(&mesh.key()) {
                continue;
            }
            self.held.try_reserve(1).map_err(|_| Error::OutOfMemory)?;
            self.gone
                .try_reserve(self.held.len() + 1)
                .map_err(|_| Error::OutOfMemory)?;
            let (slab, slot) = self.slot(kit, mesh.side())?;
            match self.stage(frame, mesh, (slab, slot)) {
                Ok(runs) => {
                    let held = Held {
                        slab,
                        slot,
                        runs,
                        wanted: true,
                        staged: true,
                        drawn: 0,
                    };
                    // There is room: it was made above.
                    let _ = self.held.try_insert(mesh.key(), held);
                }
                Err(refused) => {
                    self.free(slab, slot);
                    return Err(refused);
                }
            }
        }
        Ok(())
    }

    /// Frame `drawing`, which draws every mesh held and carries here what it is the first
    /// to, is queued.
    pub(super) fn carried(&mut self, drawing: u64) {
        for held in self.held.values_mut() {
            held.staged = false;
            held.drawn = drawing;
        }
    }

    /// Forget what a frame that was never queued was to carry here.
    pub(super) fn forget(&mut self) {
        self.let_go(|held| !held.staged);
    }

    /// Let go every mesh held but those `kept`.
    fn let_go(&mut self, kept: impl Fn(&Held) -> bool) {
        let gone = &mut self.gone;
        self.held.retain(|_, held| {
            let kept = kept(held);
            if !kept {
                gone.push(Gone {
                    slab: held.slab,
                    slot: held.slot,
                    drawn: held.drawn,
                });
            }
            kept
        });
    }

    /// Give back every slot no frame past `done` reads.
    fn settle(&mut self, done: u64) {
        let mut at = 0;
        while let Some(&Gone { slab, slot, drawn }) = self.gone.get(at) {
            if drawn <= done {
                self.gone.swap_remove(at);
                self.free(slab, slot);
            } else {
                at += 1;
            }
        }
    }

    /// Give back `slot` of `slab`, and the slab's memory where nothing else is in it
    /// and another of its side has room: a mesh coming as another goes then finds a
    /// slot, and makes no slab for it.
    fn free(&mut self, slab: usize, slot: u32) {
        let Some(held) = self.slabs.get_mut(slab).and_then(Option::as_mut) else {
            return;
        };
        // Its list has room for its every slot.
        held.free.push(slot);
        let (class, empty) = (held.class, held.free.len() == held.slots as usize);
        let roomy = |(at, other): (usize, &Option<Slab>)| {
            at != slab
                && other
                    .as_ref()
                    .is_some_and(|other| other.class == class && !other.free.is_empty())
        };
        if empty && self.slabs.iter().enumerate().any(roomy) {
            self.slabs[slab] = None;
        }
    }

    /// Give back the memory of every slab in which nothing is held or read by a frame past
    /// `done`: one is kept empty for meshes to come, which can wait for those there are.
    pub(super) fn give_back(&mut self, done: u64) {
        self.settle(done);
        for slab in &mut self.slabs {
            slab.take_if(|slab| slab.free.len() == slab.slots as usize);
        }
    }

    /// A free slot for a mesh `side` wide, in a slab made where none has one.
    fn slot(&mut self, kit: &Kit, side: u32) -> Result<(usize, u32), Error> {
        let class = (0..SIDES)
            .find(|&class| self::side(class) == side)
            .ok_or(Error::Shape)?;
        for (at, slab) in self.slabs.iter_mut().enumerate() {
            if let Some(slab) = slab.as_mut().filter(|slab| slab.class == class) {
                if let Some(slot) = slab.free.pop() {
                    return Ok((at, slot));
                }
            }
        }
        let mut made = Slab::new(kit, class)?;
        let slot = made.free.pop().ok_or(Error::OutOfMemory)?;
        let vacant = self.slabs.iter().position(Option::is_none);
        let at = vacant.unwrap_or(self.slabs.len());
        if vacant.is_none() {
            self.slabs.try_reserve(1).map_err(|_| Error::OutOfMemory)?;
            self.slabs.push(None);
        }
        self.slabs[at] = Some(made);
        Ok((at, slot))
    }

    /// Stage `mesh` for `slot` of `slab`: what its draws take.
    fn stage(
        &mut self,
        frame: &mut Staged,
        mesh: &TerrainMesh,
        (slab, slot): (usize, u32),
    ) -> Result<Runs, Error> {
        let side = mesh.side();
        let indices_at = self.slab(slab).map(Slab::indices_at).ok_or(Error::Stale)?;
        self.copies.try_reserve(2).map_err(|_| Error::OutOfMemory)?;
        let start = frame.len();
        let base = slot * vertices(side);
        write_vertices(mesh, frame)?;
        let middle = frame.len();
        let runs = write_indices(mesh, base, (&mut *frame, &mut self.kinds))?;
        let end = frame.len();
        self.copies.extend([
            (
                slab,
                CopyRegion {
                    src_offset: start,
                    dst_offset: u64::from(base) * u64::from(VERTEX_BYTES),
                    size: middle - start,
                },
            ),
            (
                slab,
                CopyRegion {
                    src_offset: middle,
                    dst_offset: indices_at + u64::from(slot) * u64::from(indices(side)) * WORD,
                    size: end - middle,
                },
            ),
        ]);
        Ok(runs)
    }

    /// Record in `commands` what [`Self::hold`] staged in `staged` carried to its slabs.
    ///
    /// # Errors
    ///
    /// The refusal of a copy recorded.
    pub(super) fn carry(
        &mut self,
        commands: &mut CommandBuffer,
        staged: &Buffer,
    ) -> Result<(), Error> {
        self.copies.sort_unstable_by_key(|&(slab, _)| slab);
        let mut regions = Vec::new();
        regions
            .try_reserve_exact(self.copies.len().min(MAX_COPY_REGIONS))
            .map_err(|_| Error::OutOfMemory)?;
        for copies in self.copies.chunk_by(|a, b| a.0 == b.0) {
            let Some(slab) = copies.first().and_then(|&(slab, _)| self.slab(slab)) else {
                continue;
            };
            for copies in copies.chunks(MAX_COPY_REGIONS) {
                regions.clear();
                regions.extend(copies.iter().map(|&(_, region)| region));
                commands.copy_buffer(staged, slab.buffer(), &regions)?;
            }
        }
        Ok(())
    }

    /// Stage in `frame` a record of each run of indices `meshes`, held, draw with their
    /// `skirts`, nearest first: [`Self::batches`] is then the draws that takes, no more
    /// than `most` records to one.
    ///
    /// # Errors
    ///
    /// [`Error::OutOfMemory`] where they do not fit.
    pub(super) fn draw(
        &mut self,
        frame: &mut Staged,
        (meshes, skirts): (&[&TerrainMesh], &[[bool; EDGES as usize]]),
        most: u32,
    ) -> Result<(), Error> {
        self.batches.clear();
        self.runs.clear();
        self.nearest.clear();
        self.nearest
            .try_reserve(self.slabs.len())
            .map_err(|_| Error::OutOfMemory)?;
        self.nearest.resize(self.slabs.len(), None);
        for (mesh, skirts) in meshes.iter().zip(skirts) {
            if let Some(&held) = self.held.get(&mesh.key()) {
                self.run(mesh.side(), &held, *skirts)?;
            }
        }
        self.runs.sort_unstable();
        let most = usize::try_from(most).unwrap_or(usize::MAX).max(1);
        let mut first = 0;
        for runs in self
            .runs
            .chunk_by(|a, b| (a.slab, a.kind) == (b.slab, b.kind))
            .flat_map(|runs| runs.chunks(most))
        {
            let count = u32::try_from(runs.len()).map_err(|_| Error::TooMany)?;
            self.batches
                .try_reserve(1)
                .map_err(|_| Error::OutOfMemory)?;
            self.batches.push(Batch {
                kind: runs[0].kind,
                slab: runs[0].slab,
                first,
                count,
            });
            first += count;
            for run in runs {
                // One instance of them, no vertex or instance past the first.
                frame.words([run.count, 1, run.first, 0, 0])?;
            }
        }
        Ok(())
    }

    /// The runs of indices `held`'s mesh, `side` wide, draws with `skirts`.
    fn run(&mut self, side: u32, held: &Held, skirts: [bool; EDGES as usize]) -> Result<(), Error> {
        self.runs
            .try_reserve(MOST_RUNS)
            .map_err(|_| Error::OutOfMemory)?;
        let Self { runs, nearest, .. } = self;
        let mut push = |kind, first, count| {
            if count == 0 {
                return;
            }
            let order = u32::try_from(runs.len()).unwrap_or(u32::MAX);
            let nearest = nearest
                .get_mut(held.slab)
                .map_or(order, |nearest| *nearest.get_or_insert(order));
            runs.push(Run {
                nearest,
                kind,
                order,
                slab: held.slab,
                first,
                count,
            });
        };
        let Runs {
            plain,
            blended,
            upright,
        } = held.runs;
        let first = held.slot * indices(side);
        push(Kind::Plain, first, plain);
        push(Kind::Blended, first + plain, blended);
        // Its skirts' indices follow its upright quads', an edge's after another's.
        let edge = QUAD * (side - 1);
        let mut run = (first + plain + blended, upright);
        let mut next = run.0 + run.1;
        for hangs in skirts {
            if hangs {
                if run.0 + run.1 != next {
                    push(Kind::Upright, run.0, run.1);
                    run = (next, 0);
                }
                run.1 += edge;
            }
            next += edge;
        }
        push(Kind::Upright, run.0, run.1);
        Ok(())
    }

    /// How many meshes are held.
    #[cfg(test)]
    pub(super) fn held(&self) -> usize {
        self.held.len()
    }

    /// The draws the frame last staged takes, in order.
    pub(super) fn batches(&self) -> &[Batch] {
        &self.batches
    }

    /// Slab `slab`, while it holds a mesh.
    pub(super) fn slab(&self, slab: usize) -> Option<&Slab> {
        self.slabs.get(slab).and_then(Option::as_ref)
    }
}

/// The most runs a mesh is drawn in: a plain one, a blended one, an upright one, and one
/// for every other edge's skirt, each edge's indices lying beside the next's.
const MOST_RUNS: usize = 3 + EDGES as usize / 2;

#[cfg(test)]
#[path = "meshes_tests.rs"]
mod tests;
