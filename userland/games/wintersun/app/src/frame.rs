//! One frame: described once, then drawn.
//!
//! A frame is described from the scene — the meshes it draws, the grounds
//! they are read from, the figures standing in it, the camera and the sun —
//! and the description is all an engine reads. The software engine's
//! ([`execute`]) runs the stages a GPU runs: the vertex stage and the scan
//! conversion into the geometry buffer, the light composite over it, then the
//! figures, each hidden wherever the ground stands nearer the eye. The GPU's
//! ([`crate::gpu`]) draws the same description in one pass.
//!
//! # Ask, then paint
//!
//! Everything a band needs is resolved before any band starts: the meshes
//! are built from ground already held, every figure is posed and placed, and
//! the material tiles are made resident by the one mutable pass over the
//! cache. The bands then only read, which is what lets them run on other
//! cores at all, and it is the same discipline that keeps a frame off the
//! filesystem: a paint reads nothing it has to wait for.
//!
//! # What a band is
//!
//! A full-width run of the target's rows. Every pass steps horizontally, so
//! a vertical cut would divide the row each is built around; the bands are
//! cut finer than the runner is wide so a core taken by another tenant holds
//! up one small piece rather than a whole share of the frame.

use alloc::vec::Vec;

use tairix_abi::time::MonotonicClock;
use tairix_inline::bitset::BitSet256;
use tairix_parallel::{for_each, JobRunner};
use tairix_raster::surface::{RowBand, Surface};
use tairix_raster::view::Perspective;
use tairix_util::mathf;
use tairix_wintersun_art::cache::{MaterialCache, TileKey};
use tairix_wintersun_art::decal::{Decal, Fray};
use tairix_wintersun_art::material::{self, Mip, MIP_LEVELS};
use tairix_wintersun_art::splat::{Materials, Warp};
use tairix_wintersun_figure::paint::Brush;
use tairix_wintersun_net::value::{ChunkCoord, WorldPoint};
use tairix_wintersun_world::blend::Kind;
use tairix_wintersun_world::ground::Ground;

use crate::budget::{FrameTimes, Pass};
use crate::camera::{focal, Camera};
use crate::error::ClientError;
use crate::figures::{Cast, Framing, Stage};
use crate::light::{Atmosphere, Sky, SkyRows, Sun};
use crate::mesh::{MeshCache, MeshKey, Source, Surfaces, TerrainMesh};
use crate::quality::Detail;
use crate::raster::{self, Carried, Drawing, GBuffer};
use crate::terrain::{chunk_box, distance_squared, stride_for, HeldGround, VIEW_RANGE};
use crate::view::Viewport;

/// A clock that never advances.
///
/// For a caller that wants a frame and not a measurement — the digest
/// vertical, most of all, whose answer must not depend on how long the
/// guest took to produce it.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Stopped;

impl MonotonicClock for Stopped {
    fn now_ns(&self) -> u64 {
        0
    }
}

/// Everything outside the renderer that one frame depends on.
#[derive(Copy, Clone)]
pub struct Scene<'a> {
    /// Where the player is looking from.
    pub camera: Camera,
    /// The ground the client holds.
    pub ground: &'a HeldGround,
    /// The roads stamped into the ground.
    pub decals: &'a [Decal<'a>],
    /// The realm's frayed decal edges.
    pub fray: &'a Fray,
    /// The realm's material warp.
    pub warp: &'a Warp,
    /// The light.
    pub sun: Sun,
    /// What the ground sits under.
    pub sky: Sky,
    /// The detail the frame is drawn at.
    pub detail: Detail,
    /// Everyone standing in it.
    pub cast: &'a Cast<'a>,
}

/// How many meshes one frame builds at most: a frame pays for the ground it
/// has just been handed over a few frames rather than all at once, drawing a
/// chunk at a stride it already holds until its own is built.
pub const MESH_BUILDS: usize = 8;

/// One frame, described: everything an engine draws, and nothing it reads
/// besides but its grounds' tiles.
pub struct Frame<'a> {
    pub(crate) camera: Perspective,
    pub(crate) size: (u32, u32),
    rows: u32,
    pub(crate) meshes: Vec<&'a TerrainMesh>,
    /// Which edges of each mesh hang a skirt.
    pub(crate) skirts: &'a [[bool; 4]],
    pub(crate) grounds: Grounds,
    pub(crate) atmosphere: &'a Atmosphere,
    pub(crate) stage: &'a Stage,
    times: FrameTimes,
}

/// The grounds a frame's meshes are read from, each from the finest level any
/// pixel of them reads on.
#[derive(Clone, Debug)]
pub struct Grounds {
    quality: material::Quality,
    drawn: BitSet256,
    finest: [u32; Ground::ALL.len()],
}

impl Grounds {
    /// Those `meshes` draw at `quality`, seen through `camera`.
    fn of(meshes: &[&TerrainMesh], camera: &Perspective, quality: material::Quality) -> Self {
        let mut drawn = BitSet256::EMPTY;
        let mut finest = [MIP_LEVELS; Ground::ALL.len()];
        let spans = Spans::of(camera);
        for mesh in meshes {
            let footprint = spans.least(mesh.reach());
            for ground in mesh.grounds() {
                drawn.insert(u16::from(ground.id()));
                let level = Mip::at(material::params(ground).grain_shift, footprint, 0).level();
                let slot = &mut finest[usize::from(ground.id())];
                *slot = (*slot).min(level);
            }
        }
        Self {
            quality,
            drawn,
            finest,
        }
    }

    /// The quality their tiles are made at.
    #[must_use]
    pub const fn quality(&self) -> material::Quality {
        self.quality
    }

    /// Each of them.
    pub fn drawn(&self) -> impl Iterator<Item = Ground> + '_ {
        self.drawn
            .iter()
            .filter_map(|id| Ground::ALL.get(usize::from(id)).copied())
    }

    /// The tiles `ground` is read from, the finest first.
    pub fn tiles(&self, ground: Ground) -> impl Iterator<Item = TileKey> {
        (self.finest[usize::from(ground.id())]..MIP_LEVELS)
            .filter_map(Mip::new)
            .map(move |mip| TileKey { ground, mip })
    }
}

impl Frame<'_> {
    /// The view it is drawn through.
    #[must_use]
    pub const fn camera(&self) -> &Perspective {
        &self.camera
    }

    /// How many meshes it draws.
    #[must_use]
    pub fn meshes(&self) -> usize {
        self.meshes.len()
    }

    /// What describing it cost.
    #[must_use]
    pub const fn times(&self) -> FrameTimes {
        self.times
    }
}

/// What a frame is drawn through: the geometry buffer, the sky's rows, each
/// mesh's carried vertices and each band's brush, held across frames so a frame
/// drawn at the size of the last makes none of them again.
#[derive(Debug, Default)]
pub struct Scratch {
    buffer: GBuffer,
    sky: SkyRows,
    carried: Vec<Carried>,
    brushes: Vec<Brush>,
    refused_tiles: usize,
}

impl Scratch {
    /// Nothing allocated.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The geometry buffer the last frame drew.
    #[must_use]
    pub const fn buffer(&self) -> &GBuffer {
        &self.buffer
    }

    /// How many materials the last frame drew in a coarser tile or their
    /// flat tone because the cache would not admit a tile.
    #[must_use]
    pub const fn refused_tiles(&self) -> usize {
        self.refused_tiles
    }
}

/// What describes a client's frames, and what it keeps between them.
#[derive(Debug, Default)]
pub struct Describer {
    meshes: MeshCache,
    wanted: Vec<(u64, MeshKey)>,
    /// The meshes drawn, in coordinate order, and the skirts each hangs.
    drawn_keys: Vec<MeshKey>,
    skirts: Vec<[bool; 4]>,
    stage: Stage,
    atmosphere: Atmosphere,
    drawn: usize,
    /// Meshes the last frame wanted and drew at another stride or not at
    /// all, waiting to be built.
    missing: usize,
}

/// The reusable state one client's frames are described and drawn in software
/// through.
#[derive(Debug, Default)]
pub struct Renderer {
    describer: Describer,
    scratch: Scratch,
}

impl Renderer {
    /// A renderer with nothing yet allocated.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// What describes its frames.
    #[must_use]
    pub const fn describer(&self) -> &Describer {
        &self.describer
    }

    /// What the last frame was drawn through.
    #[must_use]
    pub const fn scratch(&self) -> &Scratch {
        &self.scratch
    }

    /// Describe and draw one frame of `scene` into `target`.
    ///
    /// # Errors
    ///
    /// As [`Describer::describe`] and [`execute`].
    pub fn render(
        &mut self,
        target: &mut Surface,
        view: &Viewport,
        scene: &Scene<'_>,
        cache: &mut MaterialCache,
        runner: &dyn JobRunner,
        clock: &dyn MonotonicClock,
    ) -> Result<FrameTimes, ClientError> {
        let frame = self.describer.describe(view, scene, runner, clock)?;
        execute(&frame, (&mut self.scratch, cache), target, runner, clock)
    }

    /// Build every mesh the view of `scene` wants at its own stride, then
    /// describe and draw it once: a picture drawn once, rather than the first
    /// of a live view's frames, which builds its meshes over several.
    ///
    /// # Errors
    ///
    /// As [`Self::render`] and [`Describer::describe_whole`].
    pub fn render_whole(
        &mut self,
        target: &mut Surface,
        view: &Viewport,
        scene: &Scene<'_>,
        cache: &mut MaterialCache,
        runner: &dyn JobRunner,
        clock: &dyn MonotonicClock,
    ) -> Result<FrameTimes, ClientError> {
        let frame = self.describer.describe_whole(view, scene, runner, clock)?;
        execute(&frame, (&mut self.scratch, cache), target, runner, clock)
    }
}

impl Describer {
    /// Nothing built.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// How many figures the last frame draws.
    #[must_use]
    pub fn figures(&self) -> usize {
        self.stage.placed()
    }

    /// How many meshes it draws.
    #[must_use]
    pub const fn drawn(&self) -> usize {
        self.drawn
    }

    /// Whether it draws every mesh its view wanted, each at its own stride.
    #[must_use]
    pub const fn complete(&self) -> bool {
        self.missing == 0
    }

    /// Describe one frame of `scene` as `view` sees it.
    ///
    /// # Errors
    ///
    /// [`ClientError::Viewport`] for a view no camera projects onto,
    /// [`ClientError::OutOfMemory`] when a mesh or a list the frame needs does
    /// not fit, and [`ClientError::Figure`] for a sun no figure can be lit
    /// by.
    pub fn describe<'r>(
        &'r mut self,
        view: &Viewport,
        scene: &Scene<'r>,
        runner: &dyn JobRunner,
        clock: &dyn MonotonicClock,
    ) -> Result<Frame<'r>, ClientError> {
        self.described(view, scene, runner, clock, MESH_BUILDS)
    }

    /// The same, once every mesh its view wants is built at its own stride.
    ///
    /// # Errors
    ///
    /// As [`Self::describe`], and [`ClientError::OutOfMemory`] where the
    /// meshes do not all fit.
    pub fn describe_whole<'r>(
        &'r mut self,
        view: &Viewport,
        scene: &Scene<'r>,
        runner: &dyn JobRunner,
        clock: &dyn MonotonicClock,
    ) -> Result<Frame<'r>, ClientError> {
        self.described(view, scene, runner, clock, usize::MAX)
    }

    /// Describe one frame of `scene` as `view` sees it, building up to
    /// `builds` of the meshes it wants that are not built.
    fn described<'r>(
        &'r mut self,
        view: &Viewport,
        scene: &Scene<'r>,
        runner: &dyn JobRunner,
        clock: &dyn MonotonicClock,
        builds: usize,
    ) -> Result<Frame<'r>, ClientError> {
        let mut times = FrameTimes::new();
        let started = clock.now_ns();
        let ground = scene.ground;
        let floor = ground.height_at(scene.camera.focus()).unwrap_or(0);
        let camera = scene
            .camera
            .perspective(view, floor, |at| ground.height_at(at))?;
        let focal = focal(view);

        self.want(&camera, ground, focal, floor)?;
        let (drawing, building) = self.gather(scene, runner, clock, builds)?;
        let meshes = drawn(
            &self.meshes,
            &drawing,
            &mut self.drawn_keys,
            &mut self.skirts,
        )?;
        self.drawn = meshes.len();
        let grounds = Grounds::of(&meshes, &camera, scene.detail.ground);
        times.record_warm(building);
        times.record(
            Pass::Terrain,
            clock
                .now_ns()
                .saturating_sub(started)
                .saturating_sub(building),
        );

        let lighting = clock.now_ns();
        self.atmosphere
            .fold(&scene.sun, scene.sky, &camera, scene.detail.shadows.lit())?;
        let atmosphere = &self.atmosphere;
        times.record(Pass::Light, clock.now_ns().saturating_sub(lighting));

        let placing = clock.now_ns();
        let surfaces = Surfaces::new(&meshes)?;
        let framing = Framing {
            camera: &camera,
            light: scene.sun.light()?,
            shade: scene.detail.shadows.shade(),
        };
        self.stage
            .place(scene.cast, &framing, &surfaces, atmosphere, runner)?;
        times.record(Pass::Scenery, clock.now_ns().saturating_sub(placing));

        Ok(Frame {
            camera,
            size: view.render(),
            rows: view.band_rows(runner),
            meshes,
            skirts: &self.skirts,
            grounds,
            atmosphere,
            stage: &self.stage,
            times,
        })
    }

    /// Gather the meshes `camera`, `focal` render pixels a unit from the
    /// eye, wants of `ground`, nearest first: every held chunk and far patch
    /// it can see, at the stride its distance asks for, a far patch only where
    /// no solved chunk covers its ground. The ground is taken to stand at
    /// `floor`, the focus's height, for how far the eye stands above it.
    fn want(
        &mut self,
        camera: &Perspective,
        ground: &HeldGround,
        focal: u32,
        floor: i32,
    ) -> Result<(), ClientError> {
        self.wanted.clear();
        let wanted = ground.solved().len() + ground.far().len();
        self.wanted
            .try_reserve(wanted)
            .map_err(|_| ClientError::OutOfMemory)?;
        let eye = camera.eye();
        let above = (i64::from(mathf::round_i32(eye[2])) - i64::from(floor)).unsigned_abs();
        let solved = ground
            .solved()
            .iter()
            .map(|chunk| (chunk.coord(), Source::Solved, 1));
        let far = ground
            .far()
            .iter()
            .filter(|patch| !ground.holds(patch.coord()))
            .map(|patch| (patch.coord(), Source::Far, patch.step()));
        for (coord, source, finest) in solved.chain(far) {
            let (low, high) = chunk_box(coord);
            if !camera.sees(low, high, f64::from(VIEW_RANGE)) {
                continue;
            }
            let distance = box_squared(coord, eye)
                .saturating_add(above.saturating_mul(above))
                .isqrt();
            let stride = stride_for(i64::try_from(distance).unwrap_or(i64::MAX), focal).max(finest);
            self.wanted.push((
                distance,
                MeshKey {
                    coord,
                    source,
                    stride,
                },
            ));
        }
        self.wanted.sort_unstable();
        Ok(())
    }
}

impl Describer {
    /// Take every mesh the view wants that is built, build up to `builds` of
    /// those that are not, one to a core, and stand a built stride in for the
    /// rest: the keys drawn, nearest first, and the nanoseconds the builds took.
    fn gather(
        &mut self,
        scene: &Scene<'_>,
        runner: &dyn JobRunner,
        clock: &dyn MonotonicClock,
        builds: usize,
    ) -> Result<(Vec<MeshKey>, u64), ClientError> {
        let started = clock.now_ns();
        let mut building = Vec::new();
        for &(_, key) in &self.wanted {
            if building.len() == builds {
                break;
            }
            if self.meshes.get(key).is_none() {
                building
                    .try_reserve(1)
                    .map_err(|_| ClientError::OutOfMemory)?;
                building.push((key, Ok(None)));
            }
        }
        for_each(runner, &mut building, &|(key, built)| {
            *built = build(scene.ground, *key, scene);
        });
        let spent = clock.now_ns().saturating_sub(started);

        self.meshes.begin();
        for (_, built) in building {
            if let Some(mesh) = built? {
                self.meshes.adopt(mesh)?;
            }
        }
        let mut drawing = Vec::new();
        drawing
            .try_reserve(self.wanted.len())
            .map_err(|_| ClientError::OutOfMemory)?;
        self.missing = 0;
        for &(_, key) in &self.wanted {
            if self.meshes.take(key) {
                drawing.push(key);
                continue;
            }
            self.missing += 1;
            if let Some(stand_in) = self.meshes.stand_in(key) {
                drawing.push(stand_in);
            }
        }
        self.meshes.end();
        Ok((drawing, spent))
    }
}

/// The meshes `drawing` names, as `meshes` holds them, each with the skirts
/// it hangs among them, `keys` and `skirts` refilled as the scratch that
/// takes.
fn drawn<'m>(
    meshes: &'m MeshCache,
    drawing: &[MeshKey],
    keys: &mut Vec<MeshKey>,
    skirts: &mut Vec<[bool; 4]>,
) -> Result<Vec<&'m TerrainMesh>, ClientError> {
    keys.clear();
    keys.try_reserve(drawing.len())
        .map_err(|_| ClientError::OutOfMemory)?;
    keys.extend_from_slice(drawing);
    keys.sort_unstable_by_key(|key| key.coord);
    skirts.clear();
    skirts
        .try_reserve(drawing.len())
        .map_err(|_| ClientError::OutOfMemory)?;
    let mut held = Vec::new();
    held.try_reserve(drawing.len())
        .map_err(|_| ClientError::OutOfMemory)?;
    for key in drawing {
        if let Some(mesh) = meshes.get(*key) {
            held.push(mesh);
            skirts.push(self::skirts(*key, keys));
        }
    }
    Ok(held)
}

/// Make resident in `cache` every tile `grounds` are read from: the materials a
/// frame of them reads, and how many grounds the cache would not hold whole.
fn resident<'c>(grounds: &Grounds, cache: &'c mut MaterialCache) -> (Materials<'c>, usize) {
    let quality = grounds.quality();
    for ground in grounds.drawn() {
        for tile in grounds.tiles(ground) {
            cache.ensure(quality, tile);
        }
    }
    // Asked for, then counted: a tile the cache admitted can still have
    // given way to one asked for after it.
    let cache: &'c MaterialCache = cache;
    let refused = grounds
        .drawn()
        .filter(|&ground| {
            grounds
                .tiles(ground)
                .any(|tile| cache.peek(quality, &tile).is_none())
        })
        .count();
    (Materials::resolve(cache, quality, grounds.drawn()), refused)
}

/// Build the mesh `key` names from `ground`, or `None` where the ground it
/// names is not held.
fn build(
    ground: &HeldGround,
    key: MeshKey,
    scene: &Scene<'_>,
) -> Result<Option<TerrainMesh>, ClientError> {
    match key.source {
        Source::Solved => {
            let Some(chunk) = ground.chunk(key.coord) else {
                return Ok(None);
            };
            TerrainMesh::solved(chunk, key.stride, scene.decals, scene.fray, scene.warp).map(Some)
        }
        Source::Far => {
            let Some(patch) = ground.patch(key.coord) else {
                return Ok(None);
            };
            TerrainMesh::far(patch, key.stride, scene.decals, scene.fray, scene.warp).map(Some)
        }
    }
}

/// Which edges of the mesh `key` names — north, south, west and east — hang a
/// skirt among the meshes `drawn`, in coordinate order: every edge but one a
/// neighbour drawn from the same source at the same stride meets, whose edge
/// vertices are its own, so no crack can open there.
fn skirts(key: MeshKey, drawn: &[MeshKey]) -> [bool; 4] {
    let ChunkCoord { x, y } = key.coord;
    [
        y.checked_sub(1).map(|north| ChunkCoord { x, y: north }),
        y.checked_add(1).map(|south| ChunkCoord { x, y: south }),
        x.checked_sub(1).map(|west| ChunkCoord { x: west, y }),
        x.checked_add(1).map(|east| ChunkCoord { x: east, y }),
    ]
    .map(|across| {
        across
            .and_then(|coord| drawn.binary_search_by_key(&coord, |other| other.coord).ok())
            .is_none_or(|at| drawn[at].source != key.source || drawn[at].stride != key.stride)
    })
}

/// How far across the ground, squared, the eye at `eye` stands from chunk
/// `coord`'s square.
fn box_squared(coord: ChunkCoord, eye: [f64; 3]) -> u64 {
    let at = WorldPoint {
        x: mathf::round_i32(eye[0]),
        y: mathf::round_i32(eye[1]),
    };
    u64::try_from(distance_squared(coord, at)).unwrap_or(u64::MAX)
}

/// How little of the ground a pixel of a view spans.
///
/// One spans `z√z ∕ (focal·√h)` of a plane `h` from the eye, `z` into the view, so
/// never less than `z√c ∕ focal`: the plane is no farther than the pixel's point on it,
/// which lies no farther than `z ∕ c`, `c` the cosine of the view's widest angle.
struct Spans {
    eye: [f64; 3],
    forward: [f64; 3],
    widest: f64,
    /// What a depth into the view is scaled by.
    scale: f64,
}

/// The least of its span an engine may take a pixel's for: carrying its logarithm
/// between a triangle's corners finds a quarter of an octave less than there is where one
/// lies two and a half times as deep as another, and the eye stands clear of more.
const READ_LESS: f64 = 0.84;

#[allow(
    clippy::float_arithmetic,
    reason = "how much of the ground a pixel spans is a real, taken once a mesh"
)]
impl Spans {
    fn of(camera: &Perspective) -> Self {
        let (focal, (across, down)) = (camera.focal(), camera.centre());
        let widest = focal / mathf::hypot(focal, mathf::hypot(across, down));
        Self {
            eye: camera.eye(),
            forward: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]
                .map(|axis| camera.direction(axis)[2]),
            widest,
            scale: READ_LESS * mathf::sqrt(widest) / focal,
        }
    }

    /// The least a pixel spans of anything in the box from `low` to `high`, in whole
    /// sub-units.
    fn least(&self, (low, high): ([i32; 3], [i32; 3])) -> u32 {
        let (mut depth, mut apart) = (0.0, 0.0);
        for axis in 0..3 {
            let (low, high) = (f64::from(low[axis]), f64::from(high[axis]));
            let (eye, forward) = (self.eye[axis], self.forward[axis]);
            let nearest = if forward > 0.0 { low } else { high };
            depth += (nearest - eye) * forward;
            let gap = mathf::fmax(0.0, mathf::fmax(low - eye, eye - high));
            apart += gap * gap;
        }
        let depth = mathf::fmax(depth, self.widest * mathf::sqrt(apart));
        mathf::round_i32(mathf::floor(depth * self.scale))
            .max(0)
            .unsigned_abs()
    }
}

/// Draw `frame` into `target` in software, through the scratch and the tiles of
/// `held`.
///
/// Reads nothing but the frame and the tiles its grounds are made of: drawing
/// one description twice gives the same picture.
///
/// # Errors
///
/// [`ClientError::Viewport`] when `target` is not the frame's render extent
/// or a clip window cuts it, and [`ClientError::OutOfMemory`] when a buffer
/// the frame needs does not fit.
pub fn execute(
    frame: &Frame<'_>,
    (scratch, cache): (&mut Scratch, &mut MaterialCache),
    target: &mut Surface,
    runner: &dyn JobRunner,
    clock: &dyn MonotonicClock,
) -> Result<FrameTimes, ClientError> {
    let (width, height) = frame.size;
    if !whole(target, width, height) {
        return Err(ClientError::Viewport);
    }
    let mut times = frame.times;

    let warming = clock.now_ns();
    let (materials, refused) = resident(&frame.grounds, cache);
    scratch.refused_tiles = refused;
    let started = clock.now_ns();
    times.record_warm(started.saturating_sub(warming));
    scratch.buffer.reset(width, height)?;
    let count = frame.meshes.len();
    if scratch.carried.len() < count {
        scratch
            .carried
            .try_reserve(count - scratch.carried.len())
            .map_err(|_| ClientError::OutOfMemory)?;
        scratch.carried.resize_with(count, Carried::default);
    }
    let mut carrying: Vec<(&TerrainMesh, &mut Carried, [bool; 4], bool)> = Vec::new();
    carrying
        .try_reserve(count)
        .map_err(|_| ClientError::OutOfMemory)?;
    for ((mesh, carried), &skirts) in frame
        .meshes
        .iter()
        .zip(scratch.carried.iter_mut())
        .zip(frame.skirts)
    {
        carrying.push((mesh, carried, skirts, true));
    }
    let camera = &frame.camera;
    for_each(runner, &mut carrying, &|(mesh, carried, skirts, fits)| {
        *fits = carried.carry(mesh, *skirts, camera).is_ok();
    });
    if carrying.iter().any(|(_, _, _, fits)| !fits) {
        return Err(ClientError::OutOfMemory);
    }
    drop(carrying);
    let mut drawings = Vec::new();
    drawings
        .try_reserve(count)
        .map_err(|_| ClientError::OutOfMemory)?;
    for ((mesh, carried), skirts) in frame
        .meshes
        .iter()
        .zip(scratch.carried.iter())
        .zip(frame.skirts)
    {
        drawings.push(Drawing {
            mesh,
            carried,
            skirts: *skirts,
        });
    }
    let pass = raster::Pass {
        camera,
        materials: &materials,
    };
    raster::draw(&mut scratch.buffer, &drawings, &pass, frame.rows, runner)?;
    times.record(Pass::Terrain, clock.now_ns().saturating_sub(started));

    let lit = clock.now_ns();
    ensure_brushes(&mut scratch.brushes, height.div_ceil(frame.rows.max(1)))?;
    let atmosphere = frame.atmosphere;
    scratch.sky.fold(atmosphere.sky(), camera, height)?;
    let (buffer, sky, brushes) = (&scratch.buffer, &scratch.sky, &mut scratch.brushes);
    dispatch(target, brushes, frame.rows, runner, &|band, _| {
        atmosphere.composite(buffer, sky, band);
    })?;
    times.record(Pass::Light, clock.now_ns().saturating_sub(lit));

    let painting = clock.now_ns();
    if frame.stage.placed() > 0 {
        let stage = frame.stage;
        let depth = buffer.depth();
        dispatch(target, brushes, frame.rows, runner, &|band, brush| {
            stage.paint(band, depth, brush);
        })?;
    }
    times.record(Pass::Scenery, clock.now_ns().saturating_sub(painting));
    Ok(times)
}

/// Whether `target` admits every pixel of a `width` × `height` frame: it is
/// that size, and no clip window or origin cuts any of it.
///
/// Every pass paints whole rows from the target's left edge, so a target it
/// could reach only part of is refused rather than drawn wrongly.
fn whole(target: &mut Surface, width: u32, height: u32) -> bool {
    if target.width() != width || target.height() != height {
        return false;
    }
    let Some(mut band) = target.row_bands_mut(0..height, height).next() else {
        return false;
    };
    band.rows() == (0..height)
        && band
            .row_span_mut(0, 0, width)
            .is_some_and(|(first, span)| first == 0 && span.len() == width as usize)
}

/// Make sure there is a brush for each of `bands` bands.
fn ensure_brushes(brushes: &mut Vec<Brush>, bands: u32) -> Result<(), ClientError> {
    let bands = usize::try_from(bands).map_err(|_| ClientError::OutOfMemory)?;
    if brushes.len() < bands {
        brushes
            .try_reserve(bands - brushes.len())
            .map_err(|_| ClientError::OutOfMemory)?;
        brushes.resize_with(bands, Brush::default);
    }
    Ok(())
}

/// Cut `target` into bands of `rows` rows and run `visit` over them, each
/// with its own brush.
fn dispatch(
    target: &mut Surface,
    brushes: &mut [Brush],
    rows: u32,
    runner: &dyn JobRunner,
    visit: &(dyn Fn(&mut RowBand<'_>, &mut Brush) + Sync),
) -> Result<(), ClientError> {
    let bands = target.row_bands_mut(0..target.height(), rows);
    let mut work: Vec<(RowBand<'_>, &mut Brush)> = Vec::new();
    work.try_reserve(bands.len())
        .map_err(|_| ClientError::OutOfMemory)?;
    for (band, brush) in bands.zip(brushes.iter_mut()) {
        work.push((band, brush));
    }
    for_each(runner, &mut work, &|(band, brush)| visit(band, brush));
    Ok(())
}

#[cfg(test)]
#[path = "frame_tests.rs"]
mod tests;
