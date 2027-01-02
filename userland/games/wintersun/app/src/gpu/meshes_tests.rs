//! A mesh's place in the device's memory is another's only once nothing reads it there,
//! and what a frame draws of them is told in as few draws as the device takes it in.

extern crate std;

use alloc::sync::Arc;

use tairix_gpu::testing::software;
use tairix_gpu::ContextDesc;
use tairix_parallel::SERIAL;
use tairix_wintersun_art::material::TILE_SIDE;
use tairix_wintersun_net::value::ChunkCoord;
use tairix_wintersun_world::geom::CELL_SUB_UNITS;
use tairix_wintersun_world::ground::Ground;

use super::*;
use crate::testing::mesh;

/// Level ground over the chunk `x` along, one quad of it.
fn level(x: i32) -> TerrainMesh {
    let at = ChunkCoord { x, y: 0 };
    mesh(at, CHUNK_CELLS, Ground::ALL[0], |_, _| 0)
}

/// Meshes held in a context of their own, by frames as a test counts them.
struct Bench {
    kit: Kit,
    meshes: Meshes,
    staged: Staged,
}

impl Bench {
    fn new() -> Self {
        let device = software(1 << 28, Arc::new(SERIAL), None).expect("a device");
        let context = device.create_context(&ContextDesc::default());
        let context = Arc::new(context.expect("a context"));
        Self {
            kit: Kit::new(&device, &context).expect("a kit"),
            meshes: Meshes::default(),
            staged: Staged::default(),
        }
    }

    /// Frame `drawing` draws `meshes`, those through `done` drawn.
    fn draw(&mut self, drawing: u64, meshes: &[&TerrainMesh], done: u64) {
        self.staged.begin();
        self.meshes
            .hold(&self.kit, &mut self.staged, meshes, done)
            .expect("held");
        self.meshes.carried(drawing);
    }

    fn slot(&self, mesh: &TerrainMesh) -> (usize, u32) {
        let held = self.meshes.held.get(&mesh.key()).expect("held");
        (held.slab, held.slot)
    }

    fn slabs(&self) -> usize {
        self.meshes.slabs.iter().flatten().count()
    }
}

/// A slot let go is another mesh's from the frame after the last that reads it is drawn,
/// so what one frame carries never waits for one under way.
#[test]
fn a_slot_is_another_s_once_what_reads_it_is_drawn() {
    let mut bench = Bench::new();
    let [first, second, third] = [0, 1, 2].map(level);
    bench.draw(1, &[&first], 0);
    let was = bench.slot(&first);
    bench.draw(2, &[&second], 0);
    assert_eq!(bench.meshes.held(), 1);
    assert_ne!(bench.slot(&second), was, "frame 1 still reads it");
    bench.draw(3, &[&second, &third], 1);
    assert_eq!(bench.slot(&third), was, "frame 1 is drawn");
}

/// There is always room to note every mesh held as let go, so none is kept, drawn no more,
/// for want of it.
#[test]
fn a_mesh_let_go_is_never_kept_for_want_of_room() {
    let mut bench = Bench::new();
    let meshes: Vec<TerrainMesh> = (0..40).map(level).collect();
    for (drawing, count) in [(1, 3), (2, 40), (3, 7), (4, 21), (5, 0)] {
        let drawn: Vec<&TerrainMesh> = meshes[..count].iter().collect();
        // None of it drawn yet, so nothing let go has given its place back.
        bench.draw(drawing, &drawn, 0);
        assert_eq!(bench.meshes.held(), count);
        let Meshes { gone, held, .. } = &bench.meshes;
        let room = gone.capacity() - gone.len();
        assert!(room >= held.len(), "{room} for {}", held.len());
    }
}

/// A slab emptied is kept for meshes to come until its memory is asked for, and is given
/// back then where no frame under way reads it.
#[test]
fn an_empty_slab_is_kept_until_its_memory_is_asked_for() {
    let mut bench = Bench::new();
    let mesh = level(0);
    bench.draw(1, &[&mesh], 0);
    bench.draw(2, &[], 1);
    assert_eq!((bench.meshes.held(), bench.slabs()), (0, 1));
    bench.draw(3, &[&mesh], 2);
    bench.draw(4, &[], 2);
    bench.meshes.give_back(2);
    assert_eq!(bench.slabs(), 1, "frame 3 still reads it");
    bench.meshes.give_back(3);
    assert_eq!(bench.slabs(), 0);
    bench.draw(5, &[&mesh], 4);
    assert_eq!(bench.slabs(), 1, "and made again as it is wanted");
}

/// A slab's meshes of one kind are drawn at once, or in runs of as many records as the
/// device draws from at a time, each record staged where its draw reads it.
#[test]
fn a_slab_s_meshes_are_drawn_in_as_few_draws_as_the_device_takes() {
    let mut bench = Bench::new();
    let meshes = [0, 1, 2, 3, 4].map(level);
    let drawn: Vec<&TerrainMesh> = meshes.iter().collect();
    bench.draw(1, &drawn, 0);
    let skirts = [[false; EDGES as usize]; 5];
    for (most, counts) in [(8, &[5][..]), (2, &[2, 2, 1])] {
        let start = bench.staged.len();
        bench
            .meshes
            .draw(&mut bench.staged, (&drawn, &skirts), most)
            .expect("room");
        let batches = bench.meshes.batches();
        let held: Vec<u32> = batches.iter().map(|batch| batch.count).collect();
        assert_eq!(held, counts);
        let mut first = 0;
        for batch in batches {
            assert_eq!((batch.kind, batch.slab), (Kind::Plain, 0));
            assert_eq!(batch.first, first, "its records follow the last's");
            first += batch.count;
        }
        let record = u64::from(tairix_gpu::INDEXED_DRAW_RECORD_BYTES);
        assert_eq!(bench.staged.len() - start, 5 * record);
    }
}

/// A mesh's skirts are drawn with its upright quads, an edge beside another in one run.
#[test]
fn a_skirt_joins_the_run_its_indices_follow() {
    let mut bench = Bench::new();
    let mesh = level(0);
    bench.draw(1, &[&mesh], 0);
    for (hangs, runs) in [
        ([false; 4], 0),
        ([true; 4], 1),
        ([true, true, false, false], 1),
        ([true, false, true, false], 2),
        ([false, true, false, true], 2),
    ] {
        bench
            .meshes
            .draw(&mut bench.staged, (&[&mesh], &[hangs]), 8)
            .expect("room");
        let upright = bench
            .meshes
            .batches()
            .iter()
            .filter(|batch| batch.kind == Kind::Upright);
        assert_eq!(
            upright.map(|batch| batch.count).sum::<u32>(),
            runs,
            "{hangs:?}"
        );
    }
}

/// A mesh's vertices are read from its chunk's own corner, so every ground's tile starts
/// again at each.
#[test]
fn every_ground_s_tile_starts_again_at_a_chunk_s_corner() {
    let chunk = CHUNK_CELLS * CELL_SUB_UNITS.unsigned_abs();
    for ground in Ground::ALL {
        let tile = TILE_SIDE << material::params(*ground).grain_shift;
        assert_eq!(chunk % tile, 0, "{ground:?}");
    }
}
