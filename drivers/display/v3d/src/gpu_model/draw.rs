//! A draw as the model runs it: the state its list stated for it, its
//! vertices run through each vertex stage on the QPU model, its primitives
//! clipped, covered and interpolated with `lib/raster`, and its fragments
//! shaded four quads at a time into the tile buffer.
//!
//! A corner the clip keeps lies where the vertex stage put it, as the
//! hardware draws one, and one it makes where the clip puts it, so a program
//! placing a vertex otherwise than its position and viewport is seen.

use alloc::vec;
use alloc::vec::Vec;
use core::ops::Range;

use tairix_gpu::{Blend, ColourMask, Topology};
use tairix_inline::ArrayVec;
use tairix_raster::clip::{Mapped, Viewport, MAX_CLIP_CORNERS};
use tairix_raster::{
    lane_pixel, quad_corner, quads, DepthBias, DepthFormat, Interpolation, Lattice, Primitive,
    StencilFace, BLOCK, MESH_SUB_UNITS,
};
use tairix_util::mathf::{clamp, single};

use super::bin::{assembled, Binned};
use super::tile::{DepthStencil, EarlyDepth, Tile, Writes};
use super::{Breach, Qpus, State, CORE_IDENT1};
use crate::cl::shader::{
    unread_attribute, Asked, ShaderRecord, VertexRecord, ATTRIBUTE_RECORD_WORDS,
    DEFAULT_ATTRIBUTE_BYTES, SHADER_RECORD_WORDS,
};
use crate::cl::{
    Address, BlendConfig, BlendConstant, BlendEnables, CentroidFlags, ClipWindow, ClipperXy,
    ClipperZ, ColourMasks, Configuration, DepthOffset, DepthRange, Faces, FlatFlags, LineWidth,
    NoPerspectiveFlags, Packet, PointSize, SampleMask, ShaderState, Stages, StencilConfig,
    VaryingFlags, VertexCache, ViewportCentre, FLAGGED_VARYINGS, MAX_TARGETS, VARYING_RUNS,
};
use crate::model::{
    run_fragment_job, run_vertex_job, FragmentBatch, StageJob, VertexBatch, N, UNGIVEN,
};
use crate::program::{
    VertexForm, MAX_VARYINGS, PLACE_ROWS, SECTOR_BYTES, SECTOR_ROWS, SHADED_ROWS,
};
use crate::regs;

/// The quads a thread's lanes make.
const QUADS: usize = N / 4;

/// A bit of each varying, run by run.
type Flags = [u32; VARYING_RUNS];

/// The sub-units the hardware rounds a vertex's place on screen to: a 64th of
/// a pixel.
const PLACE_STEP: i32 = MESH_SUB_UNITS / 64;

/// The least and most batches of shaded vertices the hardware is told to keep
/// (Broadcom's GFXH-1744 rules out fewer).
const CACHED_BATCHES: Range<u8> = 2..5;

/// How far a depth or a viewport's end may lie from what another packet or a
/// program makes it: the clipper is given a depth range no shorter than a
/// little under this, whatever the viewport's.
const DEPTH_SLACK: f64 = 1.0 / 1024.0;

/// What a list's packets have stated so far, each nothing until one states it.
#[derive(Clone, Default)]
pub(super) struct Stated {
    faces: [Option<StencilFace>; 2],
    blended: Option<u8>,
    blends: [Option<Blend>; MAX_TARGETS],
    constant: Option<[f32; 4]>,
    masks: Option<[ColourMask; MAX_TARGETS]>,
    centroid: Option<Flags>,
    flat: Option<Flags>,
    linear: Option<Flags>,
    samples: Option<u8>,
    configuration: Option<Configuration>,
    point_size: Option<f32>,
    line_width: Option<f32>,
    offset: Option<DepthOffset>,
    window: Option<ClipWindow>,
    centre: Option<ViewportCentre>,
    depths: Option<DepthRange>,
    half: Option<ClipperXy>,
    depth: Option<ClipperZ>,
    cache: Option<VertexCache>,
    shader: Option<Address>,
}

/// `flags` taken into `held`, the rest left as they were or cleared.
fn flagged(held: &mut Option<Flags>, flags: VaryingFlags) -> Result<(), Breach> {
    let mut all = if flags.alone {
        [0; VARYING_RUNS]
    } else {
        held.ok_or(Breach::Unstated)?
    };
    *all.get_mut(usize::from(flags.run)).ok_or(Breach::List)? = flags.flags;
    *held = Some(all);
    Ok(())
}

impl Stated {
    /// Take `packet`, which states something of the draws after it.
    pub(super) fn take(&mut self, packet: &Packet) -> Result<(), Breach> {
        match *packet {
            Packet::StencilConfig(StencilConfig {
                faces,
                face,
                reference,
            }) => {
                let face = face.against(reference);
                let [front, back] = &mut self.faces;
                if faces != Faces::Back {
                    *front = Some(face);
                }
                if faces != Faces::Front {
                    *back = Some(face);
                }
            }
            Packet::BlendEnables(BlendEnables(targets)) => self.blended = Some(targets),
            Packet::BlendConfig(BlendConfig { targets, blend }) => {
                for (at, held) in self.blends.iter_mut().enumerate() {
                    if targets >> at & 1 != 0 {
                        *held = Some(blend);
                    }
                }
            }
            Packet::BlendConstant(BlendConstant(constant)) => self.constant = Some(constant),
            Packet::ColourMasks(ColourMasks(masks)) => self.masks = Some(masks),
            Packet::NoCentroid => self.centroid = Some([0; VARYING_RUNS]),
            Packet::NoFlat => self.flat = Some([0; VARYING_RUNS]),
            Packet::EveryPerspective => self.linear = Some([0; VARYING_RUNS]),
            Packet::CentroidFlags(CentroidFlags(flags)) => flagged(&mut self.centroid, flags)?,
            Packet::FlatFlags(FlatFlags(flags)) => flagged(&mut self.flat, flags)?,
            Packet::NoPerspectiveFlags(NoPerspectiveFlags(flags)) => {
                flagged(&mut self.linear, flags)?;
            }
            Packet::SampleMask(SampleMask(samples)) => self.samples = Some(samples),
            Packet::Configuration(configuration) => self.configuration = Some(configuration),
            Packet::PointSize(PointSize { pixels }) => self.point_size = Some(pixels),
            Packet::LineWidth(LineWidth { pixels }) => self.line_width = Some(pixels),
            Packet::DepthOffset(offset) => self.offset = Some(offset),
            Packet::ClipWindow(window) => self.window = Some(window),
            Packet::ViewportCentre(centre) => self.centre = Some(centre),
            Packet::DepthRange(depths) => self.depths = Some(depths),
            Packet::ClipperXy(half) => self.half = Some(half),
            Packet::ClipperZ(depth) => self.depth = Some(depth),
            Packet::VertexCache(cache) => self.cache = Some(cache),
            Packet::ShaderState(ShaderState(record)) => self.shader = Some(record),
            _ => return Err(Breach::List),
        }
        Ok(())
    }

    /// What a draw of `topology` whose programs' record asks for `asked` goes
    /// through, everything it reads stated.
    fn fixed(&self, topology: Topology, asked: Asked) -> Result<Fixed, Breach> {
        let unstated = Breach::Unstated;
        let Configuration {
            stages,
            depth_compare,
        } = self.configuration.ok_or(unstated)?;
        let early = match (
            stages.contains(Stages::EARLY_DEPTH),
            stages.contains(Stages::EARLY_DEPTH_WRITE),
        ) {
            (false, false) => None,
            (true, write) if !write || stages.contains(Stages::DEPTH_WRITE) => {
                Some(EarlyDepth { write })
            }
            _ => return Err(Breach::EarlyDepth),
        };
        let faces = if stages.contains(Stages::STENCIL) {
            let [front, back] = self.faces;
            Some([front.ok_or(unstated)?, back.ok_or(unstated)?])
        } else {
            None
        };
        let blended = if stages.contains(Stages::BLEND) {
            self.blended.ok_or(unstated)?
        } else {
            0
        };
        let masks = self.masks.ok_or(unstated)?;
        let mut writes = masks.map(|mask| Writes { blend: None, mask });
        for (at, writes) in writes.iter_mut().enumerate() {
            if blended >> at & 1 != 0 {
                writes.blend = Some(self.blends[at].ok_or(unstated)?);
            }
        }
        let reads_constant = writes
            .iter()
            .filter_map(|writes| writes.blend)
            .any(|blend| blend.reads_constant());
        let sized = |size: Option<f32>, read: bool| match size {
            Some(size) => Ok(f64::from(size)),
            None if read => Err(unstated),
            None => Ok(f64::NAN),
        };
        let lines = matches!(topology, Topology::Lines | Topology::LineStrip);
        let points = topology == Topology::Points;
        let own_size = asked.contains(Asked::POINT_SIZE);
        let offset = if stages.contains(Stages::DEPTH_OFFSET) {
            let DepthOffset {
                factor,
                units,
                limit,
            } = self.offset.ok_or(unstated)?;
            Some(DepthBias {
                constant: units.into(),
                slope: factor.into(),
                clamp: limit.into(),
            })
        } else {
            None
        };
        let window = self.window.ok_or(unstated)?;
        let span = |from: u16, size: u16| {
            let from = u32::from(from);
            from..from + u32::from(size)
        };
        Ok(Fixed {
            topology,
            stages,
            tests: DepthStencil {
                compare: depth_compare,
                write: stages.contains(Stages::DEPTH_WRITE),
                faces,
                early,
            },
            view: self.view()?,
            columns: span(window.x, window.width),
            rows: span(window.y, window.height),
            samples: self.samples.ok_or(unstated)?,
            centroid: self.centroid.ok_or(unstated)?,
            flat: self.flat.ok_or(unstated)?,
            linear: self.linear.ok_or(unstated)?,
            writes,
            constant: match self.constant {
                None if reads_constant => return Err(unstated),
                constant => constant.unwrap_or([f32::NAN; 4]),
            },
            offset,
            line_width: sized(self.line_width, lines)?,
            point_size: sized(self.point_size, points && !own_size)?,
            cache: self.cache.ok_or(unstated)?,
        })
    }

    /// Where its viewport lies, its packets of one mind.
    fn view(&self) -> Result<View, Breach> {
        let unstated = Breach::Unstated;
        let centre = self.centre.ok_or(unstated)?;
        let half = self.half.ok_or(unstated)?;
        let ClipperZ { scale, offset } = self.depth.ok_or(unstated)?;
        let DepthRange { min, max } = self.depths.ok_or(unstated)?;
        let half = [half.half_width, half.half_height].map(f64::from);
        let ends = [f64::from(offset), f64::from(offset) + f64::from(scale)];
        let (min, max) = (f64::from(min), f64::from(max));
        let lies = |end: f64, at: f64| (end - at).abs() <= DEPTH_SLACK;
        if !(min <= max && lies(ends[0].min(ends[1]), min) && lies(ends[0].max(ends[1]), max)) {
            return Err(Breach::List);
        }
        let pixels = |sub: f64| sub / f64::from(MESH_SUB_UNITS);
        let [across, down] = half.map(pixels);
        let at = [centre.x, centre.y].map(|at| pixels(f64::from(at)));
        let [near, far] = ends.map(|end| clamp(end, min, max));
        let viewport = Viewport::new(
            (at[0] - across, at[1] - down),
            (2.0 * across, 2.0 * down),
            (near, far),
            false,
        )
        .ok_or(Breach::List)?;
        Ok(View {
            viewport,
            centre: [centre.x, centre.y],
            half,
            depth: ends,
        })
    }
}

/// Where a draw's viewport lies.
struct View {
    viewport: Viewport,
    /// Its centre, in sub-units, and what half its sides are.
    centre: [i32; 2],
    half: [f64; 2],
    /// The depths its near and far planes lie at.
    depth: [f64; 2],
}

/// What a draw's primitives and fragments go through.
struct Fixed {
    topology: Topology,
    stages: Stages,
    tests: DepthStencil,
    view: View,
    /// The pixels it may touch.
    columns: Range<u32>,
    rows: Range<u32>,
    /// The samples a fragment may cover.
    samples: u8,
    centroid: Flags,
    flat: Flags,
    linear: Flags,
    writes: [Writes; MAX_TARGETS],
    constant: [f32; 4],
    offset: Option<DepthBias>,
    line_width: f64,
    point_size: f64,
    cache: VertexCache,
}

/// A vertex where its draw's stages put it.
#[derive(Copy, Clone)]
struct Place {
    clip: [f64; 4],
    /// Across and down, in sub-units.
    at: [i32; 2],
    depth: f64,
    over_w: f64,
    /// Its point's side, in pixels.
    size: f64,
}

/// A primitive set up: the convex polygon its clip left, the vertices it was
/// of, whether it faces away, what its depth is offset by, the pixels it may
/// reach, and a point's square: its left and lower edges and its side.
struct Setup {
    polygon: ArrayVec<Mapped, MAX_CLIP_CORNERS>,
    corners: [usize; 3],
    back: bool,
    offset: f64,
    columns: Range<u32>,
    rows: Range<u32>,
    square: Option<(f64, f64, f64)>,
}

impl Setup {
    /// How many pieces the fan of its polygon holds.
    fn pieces(&self) -> usize {
        self.polygon.len().saturating_sub(2)
    }

    /// Piece `piece` of its fan, where it covers any area.
    fn piece(&self, piece: usize) -> Option<Primitive> {
        piece_of(&self.polygon, piece)
    }

    /// Its depth at `(x, y)`, which `piece` of it holds.
    fn depth(&self, piece: &Primitive, (x, y): (f64, f64)) -> f64 {
        piece.depth(x, y) + self.offset
    }
}

/// A draw as the binner leaves it to the renderer.
pub(super) struct Drawn {
    fixed: Fixed,
    record: ShaderRecord,
    /// Each vertex its primitives name, and each primitive's corners among
    /// them.
    numbers: Vec<u32>,
    primitives: Vec<[u32; 3]>,
    /// Where the coordinate stage put each, instance by instance.
    placed: Vec<Vec<Place>>,
}

/// The values both ranges hold.
fn shared(a: &Range<u32>, b: &Range<u32>) -> Range<u32> {
    a.start.max(b.start)..a.end.min(b.end)
}

impl State {
    /// A draw of `topology`, `instances` of the vertices `positions` name, its
    /// vertices placed by its coordinate stage under what is `stated`.
    pub(super) fn drawn(
        &mut self,
        stated: &Stated,
        topology: Topology,
        positions: &[Option<u32>],
        instances: u32,
    ) -> Result<Drawn, Breach> {
        let record = self.record(stated.shader.ok_or(Breach::Unstated)?)?;
        let fixed = stated.fixed(topology, record.asked)?;
        fixed.agrees(&record)?;
        let (numbers, primitives) = assembled(topology, positions);
        let own_size = record.asked.contains(Asked::POINT_SIZE);
        let rows = PLACE_ROWS as usize + usize::from(own_size);
        let form = VertexForm {
            instance: record.asked.contains(Asked::COORDINATE_INSTANCE),
            vertex: record.asked.contains(Asked::COORDINATE_VERTEX),
        };
        let mut placed = Vec::new();
        for instance in 0..instances {
            let given = self.vertices((&record.coordinate, form), (&numbers, instance), rows)?;
            let each: Result<Vec<Place>, Breach> =
                given.chunks(rows).map(|rows| fixed.placed(rows)).collect();
            placed.push(each?);
        }
        Ok(Drawn {
            fixed,
            record,
            numbers,
            primitives,
            placed,
        })
    }

    /// The shader record at `address` and the attribute's after it, whatever
    /// they name reached.
    fn record(&mut self, address: Address) -> Result<ShaderRecord, Breach> {
        const WORDS: usize = SHADER_RECORD_WORDS + ATTRIBUTE_RECORD_WORDS;
        let bytes = self.bytes_at(address, WORDS as u64 * 4)?;
        let mut words = [0; WORDS];
        for (word, bytes) in words.iter_mut().zip(bytes.as_chunks::<4>().0) {
            *word = u32::from_le_bytes(*bytes);
        }
        let mut held = [0; SHADER_RECORD_WORDS];
        let mut attribute = [0; ATTRIBUTE_RECORD_WORDS];
        held.copy_from_slice(&words[..SHADER_RECORD_WORDS]);
        attribute.copy_from_slice(&words[SHADER_RECORD_WORDS..]);
        let record = ShaderRecord::unpack(held).ok_or(Breach::Record)?;
        if attribute != unread_attribute(attribute[0]) {
            return Err(Breach::Record);
        }
        for (at, len) in [
            (attribute[0], 4),
            (record.defaults, DEFAULT_ATTRIBUTE_BYTES),
        ] {
            self.bytes_at(at, len.into())?;
        }
        Ok(record)
    }

    /// The first `rows` rows `stage`, told the numbers `form` names, gives of
    /// each of `numbers` of instance `instance`, vertex by vertex.
    fn vertices(
        &mut self,
        (stage, form): (&VertexRecord, VertexForm),
        (numbers, instance): (&[u32], u32),
        rows: usize,
    ) -> Result<Vec<u32>, Breach> {
        let room = u32::from(stage.sectors) * SECTOR_ROWS;
        if rows > room as usize {
            return Err(Breach::Record);
        }
        let job = StageJob {
            program: stage.stage.program,
            uniforms: stage.stage.uniforms,
            thread: self.runs.thread(),
        };
        let mut given = Vec::with_capacity(numbers.len() * rows);
        for vertices in numbers.chunks(N) {
            let batch = VertexBatch {
                vertices: vertices.to_vec(),
                instance,
                form,
                rows: room,
            };
            let mut qpus = Qpus {
                state: self,
                tile: None,
            };
            let gave = run_vertex_job(&mut qpus, &job, &batch).map_err(Breach::Qpu)?;
            let gave = gave
                .get(..rows)
                .and_then(|gave| gave.iter().copied().collect::<Option<Vec<_>>>())
                .ok_or(Breach::Vertex)?;
            for lane in 0..vertices.len() {
                given.extend(gave.iter().map(|row| row[lane]));
            }
        }
        Ok(given)
    }

    /// Each of `binned`'s draws, its vertices shaded by its vertex stage and
    /// its primitives set up, one whose stage breaks a rule left out.
    pub(super) fn shaded<'b>(&mut self, binned: &'b Binned) -> Vec<Shaded<'b>> {
        let mut shaded = Vec::new();
        for drawn in &binned.draws {
            match self.shade_vertices(drawn) {
                Ok(draw) => shaded.push(draw),
                Err(breach) => self.breach(breach),
            }
        }
        shaded
    }

    fn shade_vertices<'b>(&mut self, drawn: &'b Drawn) -> Result<Shaded<'b>, Breach> {
        let Drawn {
            fixed,
            record,
            numbers,
            primitives,
            placed,
        } = drawn;
        let own_size = record.asked.contains(Asked::POINT_SIZE);
        let before = SHADED_ROWS as usize + usize::from(own_size);
        let rows = before + usize::from(record.varyings);
        let form = VertexForm {
            instance: record.asked.contains(Asked::VERTEX_INSTANCE),
            vertex: record.asked.contains(Asked::VERTEX_VERTEX),
        };
        let mut varyings = Vec::new();
        let mut setups = Vec::new();
        for (instance, placed) in (0..).zip(placed) {
            let given = self.vertices((&record.vertex, form), (numbers, instance), rows)?;
            let first = varyings.len() / usize::from(record.varyings).max(1);
            let mut places = Vec::with_capacity(numbers.len());
            for (given, place) in given.chunks(rows).zip(placed) {
                places.push(fixed.shaded(given, place)?);
                varyings.extend_from_slice(&given[before..]);
            }
            setups.extend(primitives.iter().filter_map(|corners| {
                let corners = corners.map(|corner| corner as usize);
                let setup = fixed.set_up(&places, corners)?;
                Some(Setup {
                    corners: corners.map(|corner| corner + first),
                    ..setup
                })
            }));
        }
        Ok(Shaded {
            drawn,
            varyings,
            setups,
            broken: false,
        })
    }
}

impl Drawn {
    /// Whether it uses the early depth buffer.
    pub(super) const fn uses_early_depth(&self) -> bool {
        self.fixed.tests.early.is_some()
    }

    /// Hand `visit` the columns and rows each of its primitives may reach.
    pub(super) fn reach(&self, mut visit: impl FnMut(Range<u32>, Range<u32>)) {
        for places in &self.placed {
            for corners in &self.primitives {
                let corners = corners.map(|corner| corner as usize);
                if let Some(setup) = self.fixed.set_up(places, corners) {
                    visit(setup.columns, setup.rows);
                }
            }
        }
    }
}

impl Fixed {
    /// Refuse a draw whose `record` asks for what its topology or the VPM does
    /// not give, or tests its fragments' samples neither before its program
    /// nor by the depth it writes.
    fn agrees(&self, record: &ShaderRecord) -> Result<(), Breach> {
        let asked = record.asked;
        let points = self.topology == Topology::Points;
        let half_vpm = regs::vpm_bytes(CORE_IDENT1) / SECTOR_BYTES / 2;
        let room = |sectors: u8, cached: u8| {
            CACHED_BATCHES.contains(&cached)
                && (u32::from(cached) + 1) * u32::from(sectors) <= half_vpm
        };
        let agrees = asked.contains(Asked::WRITES_DEPTH) == asked.contains(Asked::LATE_TESTS)
            && (points || asked.contains(Asked::NO_POINT_PLACE))
            && (points || !asked.contains(Asked::POINT_SIZE))
            && u32::from(record.varyings) <= MAX_VARYINGS
            && room(record.coordinate.sectors, self.cache.binning)
            && room(record.vertex.sectors, self.cache.rendering);
        agrees.then_some(()).ok_or(Breach::Record)
    }

    /// `at` past the viewport's centre along `axis`, as the hardware rounds it.
    fn snapped(&self, axis: usize, at: u32) -> i32 {
        self.view.centre[axis]
            .saturating_add(at.cast_signed())
            .saturating_add(PLACE_STEP / 2)
            .div_euclid(PLACE_STEP)
            .saturating_mul(PLACE_STEP)
    }

    /// The vertex the coordinate stage gave `rows` of.
    fn placed(&self, rows: &[u32]) -> Result<Place, Breach> {
        let clip: [f64; 4] = core::array::from_fn(|axis| f64::from(f32::from_bits(rows[axis])));
        let w = clip[3];
        for axis in 0..2 {
            let exact = clip[axis] / w * self.view.half[axis];
            let gave = f64::from(rows[4 + axis].cast_signed());
            // A float holds a place this far out only to more than the pixel
            // the stage rounds it by.
            let slack = 2.0 + exact.abs() / f64::from(1 << 21);
            let told = w > 0.0 && exact.abs() < f64::from(1 << 22);
            if told && (exact - gave).abs() > slack {
                return Err(Breach::Vertex);
            }
        }
        let [near, far] = self.view.depth;
        Ok(Place {
            clip,
            at: [self.snapped(0, rows[4]), self.snapped(1, rows[5])],
            depth: near + (far - near) * (clip[2] / w),
            over_w: 1.0 / w,
            size: rows
                .get(PLACE_ROWS as usize)
                .map_or(self.point_size, |&size| f64::from(f32::from_bits(size))),
        })
    }

    /// The vertex the vertex stage gave `rows` of, which the coordinate stage
    /// put at `placed`.
    fn shaded(&self, rows: &[u32], placed: &Place) -> Result<Place, Breach> {
        let [x, y, depth, over_w] = [0, 1, 2, 3].map(|row| rows[row]);
        let place = Place {
            at: [self.snapped(0, x), self.snapped(1, y)],
            depth: f64::from(f32::from_bits(depth)),
            over_w: f64::from(f32::from_bits(over_w)),
            ..*placed
        };
        let [.., z, w] = placed.clip;
        let within = w > 0.0 && (0.0..=w).contains(&z);
        let apart = place.at != placed.at
            || (within && (place.depth - placed.depth).abs() > DEPTH_SLACK)
            || (within && (place.over_w * w - 1.0).abs() > DEPTH_SLACK);
        if apart {
            return Err(Breach::Vertex);
        }
        Ok(place)
    }

    /// The primitive of `places` whose corners are `corners`, set up: `None`
    /// where nothing of it is left, or it faces a way its draw drops.
    fn set_up(&self, places: &[Place], corners: [usize; 3]) -> Option<Setup> {
        let of = corners.map(|corner| &places[corner]);
        let viewport = &self.view.viewport;
        let mut polygon = ArrayVec::new();
        let mut square = None;
        let triangles = match self.topology {
            Topology::Points => {
                let [centre, _] = viewport.clip_line(of[0].clip, of[0].clip)?;
                let corners = own(centre, of).square(of[0].size);
                let edge = |sub: i32| f64::from(sub) / f64::from(MESH_SUB_UNITS);
                square = Some((edge(corners[0].x), edge(corners[2].y), of[0].size));
                polygon = ArrayVec::try_from(&corners[..]).ok()?;
                false
            }
            Topology::Lines | Topology::LineStrip => {
                let ends = viewport.clip_line(of[0].clip, of[1].clip)?;
                let [from, to] = ends.map(|end| own(end, of));
                let corners = from.rectangle(&to, self.line_width)?;
                polygon = ArrayVec::try_from(&corners[..]).ok()?;
                false
            }
            Topology::Triangles | Topology::TriangleStrip | Topology::TriangleFan => {
                viewport.clip(of.map(|place| place.clip), &mut polygon);
                for corner in polygon.as_mut_slice() {
                    *corner = own(*corner, of);
                }
                true
            }
        };
        let (mut back, mut offset) = (false, 0.0);
        if triangles {
            // Its facing and slope are one plane's, read of its first piece
            // with area.
            let pieces = polygon.len().saturating_sub(2);
            let first = (0..pieces).find_map(|piece| piece_of(&polygon, piece))?;
            let counter = self.stages.contains(Stages::COUNTER_CLOCKWISE_FRONT);
            back = first.footprint().clockwise() == counter;
            // A unit is a step of a 24-bit depth, whatever the buffer holds.
            offset = self.offset.map_or(0.0, |bias| {
                bias.offset(DepthFormat::Unorm24, first.slope(), 0.0)
            });
        }
        let drawn = if back {
            Stages::BACK_FACES
        } else {
            Stages::FRONT_FACES
        };
        if !self.stages.contains(drawn) {
            return None;
        }
        let span = |pick: fn(&Mapped) -> i32, within: &Range<u32>| {
            let pixel = |sub: i32| i64::from(sub.div_euclid(MESH_SUB_UNITS));
            let low = pixel(polygon.iter().map(pick).min()?);
            let high = pixel(polygon.iter().map(pick).max()?) + 1;
            let low = u32::try_from(low.max(0)).ok()?.max(within.start);
            let high = u32::try_from(high.max(0)).ok()?.min(within.end);
            (low < high).then_some(low..high)
        };
        let columns = span(|corner| corner.x, &self.columns)?;
        let rows = span(|corner| corner.y, &self.rows)?;
        Some(Setup {
            polygon,
            corners,
            back,
            offset,
            columns,
            rows,
            square,
        })
    }

    /// The samples a pixel of so many as `samples` covers of those a primitive
    /// does, `cover`: every one of the tile's four where it holds one.
    fn covered(&self, samples: u32, cover: u8) -> u8 {
        if samples == 4 {
            cover & self.samples
        } else if cover & 1 != 0 {
            self.samples
        } else {
            0
        }
    }

    /// How varying `at` is interpolated, and whether at the centroid.
    fn how(&self, at: usize) -> (Interpolation, bool) {
        let flagged = |flags: &Flags| {
            let run = FLAGGED_VARYINGS as usize;
            flags[at / run] >> (at % run) & 1 != 0
        };
        let how = if flagged(&self.flat) {
            Interpolation::Flat
        } else if flagged(&self.linear) {
            Interpolation::Linear
        } else {
            Interpolation::Perspective
        };
        (how, flagged(&self.centroid))
    }
}

/// `corner` as the vertex it is whole put it, where it is one of `of`: the
/// clip's own where it was cut.
fn own(corner: Mapped, of: [&Place; 3]) -> Mapped {
    let whole = |weight: &f64| weight.to_bits() == 1.0f64.to_bits();
    let Some(place) = corner.weights.iter().position(whole).map(|at| of[at]) else {
        return corner;
    };
    Mapped {
        x: place.at[0],
        y: place.at[1],
        depth: place.depth,
        inverse_w: place.over_w,
        ..corner
    }
}

/// Piece `piece` of the fan `polygon` is, where it covers any area.
fn piece_of(polygon: &[Mapped], piece: usize) -> Option<Primitive> {
    Primitive::new([polygon[0], polygon[piece + 1], polygon[piece + 2]])
}

/// A draw being rendered: each vertex's varyings one after another, its
/// primitives set up, and whether its fragment stage broke a rule, which ends
/// it.
pub(super) struct Shaded<'b> {
    drawn: &'b Drawn,
    varyings: Vec<u32>,
    setups: Vec<Setup>,
    broken: bool,
}

/// The lanes of a quad.
const QUAD_LANES: [u32; 4] = [0, 1, 2, 3];

/// When a draw's quads in a tile are tested.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Tested {
    /// Before its program runs over them.
    First,
    /// Once its program has run, though its record asks for them first.
    Deferred,
    /// By the depth its program writes.
    ByProgram,
}

/// Where the tile buffer samples a pixel of `samples`.
const fn lattice(samples: u32) -> Lattice {
    if samples == 4 {
        Lattice::Four
    } else {
        Lattice::Centre
    }
}

/// A quad waiting to be shaded: the primitive it is of and the piece of it,
/// its first pixel, and the samples of each pixel the piece covers and those
/// left to its program.
struct Quad {
    setup: usize,
    piece: Primitive,
    corner: (u32, u32),
    raster: [u8; 4],
    cover: [u8; 4],
}

impl Quad {
    /// The place of sample `sample` of the `samples` of lane `lane`'s pixel:
    /// the pixel's middle for one it has none of.
    fn at(&self, lane: u32, samples: u32, sample: usize) -> (f64, f64) {
        let (x, y) = lane_pixel(self.corner, lane);
        let half = MESH_SUB_UNITS / 2;
        let &(dx, dy) = lattice(samples)
            .samples()
            .get(sample)
            .unwrap_or(&(half, half));
        let place =
            |pixel: u32, sub: i32| f64::from(pixel) + f64::from(sub) / f64::from(MESH_SUB_UNITS);
        (place(x, dx), place(y, dy))
    }

    /// Where lane `lane`'s centroid is taken, of a pixel of `samples`: its
    /// middle where the piece covers that or every sample, else the first it
    /// covers.
    fn centroid(&self, lane: u32, samples: u32) -> (f64, f64) {
        let cover = self.raster[lane as usize];
        let (x, y) = lane_pixel(self.corner, lane);
        let middle = |pixel: u32| {
            let sub = pixel.cast_signed().saturating_mul(MESH_SUB_UNITS);
            sub.saturating_add(MESH_SUB_UNITS / 2)
        };
        let whole =
            cover == SampleMask::EVERY || self.piece.footprint().covers(middle(x), middle(y));
        let sample = if whole {
            usize::MAX
        } else {
            cover.trailing_zeros() as usize
        };
        self.at(lane, samples, sample)
    }
}

impl Shaded<'_> {
    /// Whether it uses the early depth buffer.
    pub(super) const fn uses_early_depth(&self) -> bool {
        self.drawn.uses_early_depth()
    }

    /// Whether its fragments' samples are tested before its program runs.
    const fn tests_first(&self) -> bool {
        !self.drawn.record.asked.contains(Asked::LATE_TESTS)
    }

    /// Draw into `tile` every primitive reaching it, in order.
    pub(super) fn paint(&mut self, state: &mut State, tile: &mut Tile) {
        let samples = tile.samples();
        let fixed = &self.drawn.fixed;
        if samples == 1 && !self.broken && !matches!(fixed.samples, 0 | SampleMask::EVERY) {
            // The hardware takes no other mask of a pixel of one sample.
            state.breach(Breach::List);
            self.broken = true;
        }
        if self.broken {
            return;
        }
        if let Err(breach) = self.painted(state, tile) {
            state.breach(breach);
            self.broken = true;
        }
    }

    /// Every primitive reaching `tile` drawn into it, in order, four quads to a
    /// batch: of one primitive alone where its record asks for that.
    fn painted(&self, state: &mut State, tile: &mut Tile) -> Result<(), Breach> {
        let samples = tile.samples();
        let fixed = &self.drawn.fixed;
        let when = self.tests(tile);
        let (tile_columns, tile_rows) = tile.pixels();
        let blocks =
            |span: &Range<u32>| (span.start / BLOCK..span.end.div_ceil(BLOCK)).map(|at| at * BLOCK);
        let alone = self.drawn.record.asked.contains(Asked::ONE_PRIMITIVE);
        let mut waiting: Vec<Quad> = Vec::with_capacity(QUADS);
        for (at, setup) in self.setups.iter().enumerate() {
            let columns = shared(&setup.columns, &tile_columns);
            let rows = shared(&setup.rows, &tile_rows);
            if columns.is_empty() || rows.is_empty() {
                continue;
            }
            for piece in (0..setup.pieces()).filter_map(|piece| setup.piece(piece)) {
                for (top, left) in
                    blocks(&rows).flat_map(|top| blocks(&columns).map(move |left| (top, left)))
                {
                    let block = (left, top);
                    let masks = piece.footprint().block(block, lattice(samples));
                    for (quad, cover) in (0u32..).zip(quads(&masks)) {
                        let corner = quad_corner(block, quad);
                        let raster = QUAD_LANES.map(|lane| {
                            let (x, y) = lane_pixel(corner, lane);
                            let inside = columns.contains(&x) && rows.contains(&y);
                            fixed.covered(samples, if inside { cover[lane as usize] } else { 0 })
                        });
                        let quad = Quad {
                            setup: at,
                            piece: piece.clone(),
                            corner,
                            raster,
                            cover: raster,
                        };
                        waiting.extend(self.tested(state, tile, (quad, when)));
                        if waiting.len() == QUADS {
                            self.shade(state, tile, (&waiting, when))?;
                            waiting.clear();
                        }
                    }
                }
            }
            if alone {
                self.shade(state, tile, (&waiting, when))?;
                waiting.clear();
            }
        }
        self.shade(state, tile, (&waiting, when))
    }

    /// When its quads in `tile` are tested.
    const fn tests(&self, tile: &Tile) -> Tested {
        if !self.tests_first() {
            Tested::ByProgram
        } else if tile.defers_tests() {
            Tested::Deferred
        } else {
            Tested::First
        }
    }

    /// `quad` left what of it passes where it is tested before its program
    /// runs; `None` where that is nothing.
    fn tested(
        &self,
        state: &mut State,
        tile: &mut Tile,
        (mut quad, when): (Quad, Tested),
    ) -> Option<Quad> {
        if quad.cover == [0; 4] {
            return None;
        }
        if when != Tested::First {
            return Some(quad);
        }
        let samples = tile.samples();
        let fixed = &self.drawn.fixed;
        let setup = &self.setups[quad.setup];
        for lane in QUAD_LANES {
            let cover = quad.cover[lane as usize];
            let pixel = (lane_pixel(quad.corner, lane), cover, setup.back);
            let passed = tile.test(state, &fixed.tests, pixel, |sample| {
                setup.depth(&quad.piece, quad.at(lane, samples, sample))
            });
            quad.cover[lane as usize] = fixed.covered(samples, passed);
        }
        if quad.cover == [0; 4] {
            state.counts.spared += 1;
            return None;
        }
        Some(quad)
    }

    /// Run the fragment stage over `quads`, then test what of them nothing
    /// has, and write what each leaves covered.
    fn shade(
        &self,
        state: &mut State,
        tile: &mut Tile,
        (quads, when): (&[Quad], Tested),
    ) -> Result<(), Breach> {
        if quads.is_empty() {
            return Ok(());
        }
        let samples = tile.samples();
        let Drawn { fixed, record, .. } = self.drawn;
        let job = StageJob {
            program: record.fragment.program,
            uniforms: record.fragment.uniforms,
            thread: state.runs.thread(),
        };
        let mut qpus = Qpus {
            state,
            tile: Some(tile),
        };
        let shaded =
            run_fragment_job(&mut qpus, &job, &self.batch(samples, quads)).map_err(Breach::Qpu)?;
        let parted = |&cover: &u8| samples == 1 && !matches!(cover, 0 | SampleMask::EVERY);
        // What a program writes of its depth tests what nothing has.
        if shaded.depth.is_some() == self.tests_first() || shaded.coverage.iter().any(parted) {
            return Err(Breach::Fragment);
        }
        if when == Tested::Deferred {
            state.counts.untested += 1;
        }
        let tests = if when == Tested::ByProgram {
            tile.unsettle();
            // The record turns the early depth buffer off for a late test.
            DepthStencil {
                early: None,
                ..fixed.tests
            }
        } else {
            fixed.tests
        };
        for (slot, quad) in quads.iter().enumerate() {
            let setup = &self.setups[quad.setup];
            for lane in QUAD_LANES {
                let at = 4 * slot + lane as usize;
                let mut cover = shaded.coverage[at];
                let pixel = lane_pixel(quad.corner, lane);
                if when != Tested::First {
                    let own = shaded.depth.flatten();
                    let own = own.map(|depths| f64::from(f32::from_bits(depths[at])));
                    cover = tile.test(state, &tests, (pixel, cover, setup.back), |sample| {
                        own.unwrap_or_else(|| {
                            setup.depth(&quad.piece, quad.at(lane, samples, sample))
                        })
                    });
                }
                if cover == 0 {
                    continue;
                }
                for (target, written) in shaded.colours.iter().enumerate() {
                    if let Some(written) = written {
                        tile.write(
                            state,
                            (target, &fixed.writes[target]),
                            (pixel, cover),
                            (written, at, fixed.constant),
                        );
                    }
                }
            }
        }
        Ok(())
    }

    /// What the rasteriser gives the program of `quads`, whose pixels hold
    /// `samples`: a lane of no quad is given nothing.
    fn batch(&self, samples: u32, quads: &[Quad]) -> FragmentBatch {
        let Drawn { fixed, record, .. } = self.drawn;
        let on_point =
            fixed.topology == Topology::Points && !record.asked.contains(Asked::NO_POINT_PLACE);
        let count = usize::from(record.varyings);
        let loads = count + if on_point { 2 } else { 0 };
        let mut batch = FragmentBatch {
            pixels: [(0, 0); N],
            coverage: [0; N],
            centre_w: [f32::NAN; N],
            centroid_w: [f32::NAN; N],
            depth: [f32::NAN; N],
            back: [false; N],
            varyings: vec![([f32::NAN; N], [UNGIVEN; N]); loads],
        };
        for (slot, quad) in quads.iter().enumerate() {
            let setup = &self.setups[quad.setup];
            for lane in QUAD_LANES {
                let at = 4 * slot + lane as usize;
                let middle = quad.at(lane, samples, usize::MAX);
                let places = [middle, quad.centroid(lane, samples)];
                let over_w = places.map(|(x, y)| quad.piece.inverse_w(x, y));
                batch.pixels[at] = lane_pixel(quad.corner, lane);
                batch.coverage[at] = quad.cover[lane as usize];
                batch.centre_w[at] = single(1.0 / over_w[0]);
                batch.centroid_w[at] = single(1.0 / over_w[1]);
                batch.depth[at] = single(setup.depth(&quad.piece, middle));
                batch.back[at] = setup.back;
                let mut loaded = batch.varyings.iter_mut();
                if let Some((left, lower, side)) = setup.square.filter(|_| on_point) {
                    for along in [(middle.0 - left) / side, (lower - middle.1) / side] {
                        if let Some((slopes, constants)) = loaded.next() {
                            slopes[at] = single(along * over_w[0]);
                            constants[at] = 0;
                        }
                    }
                }
                for (varying, (slopes, constants)) in loaded.enumerate() {
                    let corners = setup
                        .corners
                        .map(|corner| self.varyings[corner * count + varying]);
                    let (how, centroid) = fixed.how(varying);
                    let taken = usize::from(centroid);
                    let (x, y) = places[taken];
                    let values = corners.map(|bits| f64::from(f32::from_bits(bits)));
                    // What is interpolated is its distance from the first
                    // corner's, which every pixel is then given whole.
                    let past = quad
                        .piece
                        .weights(how, x, y)
                        .iter()
                        .zip(values)
                        .fold(0.0, |past, (weight, value)| past + weight * value)
                        - values[0];
                    slopes[at] = match how {
                        Interpolation::Flat => f32::NAN,
                        Interpolation::Linear => single(past),
                        Interpolation::Perspective => single(past * over_w[taken]),
                    };
                    constants[at] = corners[0];
                }
            }
        }
        batch
    }
}
