//! What a draw's threads are given beside their uniforms, and give: a batch
//! of vertices its rows of the VPM, and four quads of fragments their
//! varyings, payload and coverage, and their writes of the tile buffer
//! (`plans/GPU.md` GP9.8 decision 19). What each means is Mesa's reading of
//! the 4.2 (MIT); a row no one filled, a varying out of turn or a tile write
//! misconfigured is a [`Fault`], never a value.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::vec::Vec;

use super::{
    bits, f, half, Fault, Feed, Lanes, Machine, Memory, Reach, Supply, Thread, MAX_STEPS, N,
};
use crate::cl::MAX_TARGETS;
use crate::program::{
    Pixel, Program, ProgramWord, TileAccess, VertexForm, CENTRE_W, CENTROID_W, DEFAULT_TILE_CONFIG,
    RASTER_DEPTH,
};
use crate::qpu::{AddOp, Dest, Instruction, Magic};

/// What a lane is given where the hardware gives it nothing: a number no
/// program should make anything of.
pub(crate) const UNGIVEN: u32 = 0x7fba_dbad;

/// A stage of a draw as the hardware is handed it, its program and uniform
/// stream in memory.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct StageJob {
    /// The program, and how it runs.
    pub program: ProgramWord,
    /// The address of its uniform stream.
    pub uniforms: u32,
    /// The slot its threads run in, which no thread running beside them has.
    pub thread: u32,
}

/// A batch of vertices of one instance.
#[derive(Clone, Debug)]
pub struct VertexBatch {
    /// Each vertex's number, as the hardware counts or reads it: sixteen at
    /// most.
    pub vertices: Vec<u32>,
    /// The instance's number, counted from nought.
    pub instance: u32,
    /// The numbers the program is told.
    pub form: VertexForm,
    /// The rows of the VPM the batch is given room for.
    pub rows: u32,
}

/// Four quads of fragments, lane by lane: each lane of a quad the pixel right
/// of the one before or below the one two before.
#[derive(Clone, Debug)]
pub struct FragmentBatch {
    /// Each lane's pixel.
    pub pixels: [(u32, u32); N],
    /// The samples of it the primitive covers, none for a lane beside one.
    pub coverage: [u8; N],
    /// W at each pixel's centre, and at the centroid of what is covered of it.
    pub centre_w: [f32; N],
    /// The same at the centroid.
    pub centroid_w: [f32; N],
    /// The primitive's depth at each pixel.
    pub depth: [f32; N],
    /// Whether each lane's primitive faces away.
    pub back: [bool; N],
    /// Each component of a varying in the order the program loads them, a
    /// point's place first, across its square and then up it: its slope, over
    /// W where it varies with perspective, and its constant.
    pub varyings: Vec<([f32; N], Lanes)>,
}

/// What four quads of fragments wrote to the tile buffer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shaded {
    /// The samples each lane still covers.
    pub coverage: [u8; N],
    /// Their depth, where the program writes one: its own, or its
    /// primitive's.
    pub depth: Option<Option<Lanes>>,
    /// Each colour target's pixels, where the program writes them.
    pub colours: [Option<Written>; MAX_TARGETS],
}

/// A colour target's pixels as a fragment program wrote them.
#[derive(Clone, Debug, PartialEq)]
pub struct Written {
    /// Whether each word holds two half floats.
    pub halves: bool,
    /// Whether they are each sample's in turn, not one value for all of them.
    pub by_sample: bool,
    /// The words, in turn.
    pub words: Vec<Lanes>,
}

/// What a thread is given beside its uniforms and payload, and gives.
pub(super) enum Given {
    /// A dispatch's.
    Nothing,
    /// A batch of vertices'.
    Vertices(Vpm),
    /// Four quads'.
    Fragments(Box<Tile>),
}

/// The rows of the VPM a batch of vertices has: what the hardware filled, then
/// what the program writes over it.
pub(super) struct Vpm {
    rows: Vec<Option<Lanes>>,
    /// Whether the program has written any.
    gave: bool,
    /// Whether a write has yet to be waited for.
    unsettled: bool,
}

/// What the rasteriser gives fragments, and the tile buffer as they reach it.
pub(super) struct Tile {
    pixels: [(u32, u32); N],
    back: Lanes,
    varyings: VecDeque<([f32; N], Lanes)>,
    /// The configuration bytes of the accesses to come, each taken from the
    /// bottom as one opens and the default shifted in at the top.
    configs: u32,
    open: Option<Open>,
    /// Each colour target read, a bit apiece, and whether anything is written.
    read: u8,
    wrote: bool,
    shaded: Shaded,
}

/// An access of the tile buffer open, and the words it has moved.
#[derive(Copy, Clone)]
struct Open {
    access: TileAccess,
    moved: u8,
}

impl Given {
    pub(super) fn vertices(batch: &VertexBatch, leftover: u32) -> Self {
        let mut rows = alloc::vec![None; batch.rows as usize];
        let instance = batch.form.instance.then_some([batch.instance; N]);
        let mut numbers = [leftover; N];
        for (slot, &vertex) in numbers.iter_mut().zip(&batch.vertices) {
            *slot = vertex;
        }
        let given = [instance, batch.form.vertex.then_some(numbers)];
        for (row, values) in rows.iter_mut().zip(given.into_iter().flatten()) {
            *row = Some(values);
        }
        Self::Vertices(Vpm {
            rows,
            gave: false,
            unsettled: false,
        })
    }

    pub(super) fn fragments(batch: &FragmentBatch) -> Self {
        Self::Fragments(Box::new(Tile {
            pixels: batch.pixels,
            back: batch.back.map(u32::from),
            varyings: batch.varyings.iter().copied().collect(),
            configs: u32::MAX,
            open: None,
            read: 0,
            wrote: false,
            shaded: Shaded::default(),
        }))
    }
}

/// The middle of pixel `at` along an axis.
#[expect(
    clippy::cast_precision_loss,
    reason = "a pixel of a frame of at most 4096 is exact"
)]
fn centre(at: u32) -> f32 {
    at as f32 + 0.5
}

/// The lanes of a quad holding any lane `on` says is covered.
pub(super) fn quads(on: [bool; N]) -> [bool; N] {
    core::array::from_fn(|lane| on[lane & !3..(lane & !3) + 4].contains(&true))
}

impl Thread {
    /// Whether each lane is covered: a lane never started, as one beside a
    /// primitive, covers nothing.
    pub(super) fn covered(&self) -> [bool; N] {
        self.coverage.map(|samples| samples != 0)
    }

    /// What `op` answers of what the thread was given or gives, the lanes
    /// `enable` holds alone acting, `None` for an operation of neither.
    pub(super) fn stage_op(
        &mut self,
        op: AddOp,
        (a, b): (&Lanes, &Lanes),
        enable: [bool; N],
        ip: usize,
    ) -> Result<Option<Lanes>, Fault> {
        let quad = |lane: usize, bit: usize| {
            let (from, to) = (f(a[lane & !bit]), f(a[lane | bit]));
            bits(to - from)
        };
        let whole = enable == [true; N];
        let first = |set: bool| {
            let first = self.a.iter().position(|&flag| flag == set);
            // What the rest are answered no reference states.
            core::array::from_fn(|lane| if Some(lane) == first { 1 } else { UNGIVEN })
        };
        Ok(Some(match (op, &mut self.given) {
            (AddOp::FlaFirst | AddOp::FlnaFirst, _) if !self.flags_set => {
                return Err(Fault::Undefined(ip))
            }
            (AddOp::FlaFirst, _) => first(true),
            (AddOp::FlnaFirst, _) => first(false),
            (AddOp::VfPack, _) => core::array::from_fn(|lane| half(a[lane]) | half(b[lane]) << 16),
            (AddOp::FDx, Given::Fragments(_)) => core::array::from_fn(|lane| quad(lane, 1)),
            (AddOp::FDy, Given::Fragments(_)) => core::array::from_fn(|lane| quad(lane, 2)),
            (AddOp::FxCd, Given::Fragments(tile)) => tile.pixels.map(|(x, _)| bits(centre(x))),
            (AddOp::FyCd, Given::Fragments(tile)) => tile.pixels.map(|(_, y)| bits(centre(y))),
            (AddOp::XCd, Given::Fragments(tile)) => tile.pixels.map(|(x, _)| x),
            (AddOp::YCd, Given::Fragments(tile)) => tile.pixels.map(|(_, y)| y),
            (AddOp::Revf, Given::Fragments(tile)) => tile.back,
            (AddOp::Msf, Given::Fragments(_)) => self.coverage.map(u32::from),
            // Which flags a vertex or an invocation has, only that it has some.
            (AddOp::Msf, _) => self
                .coverage
                .map(|started| if started == 0 { 0 } else { UNGIVEN }),
            (AddOp::SetMsf, Given::Fragments(_)) => {
                for lane in (0..N).filter(|&lane| enable[lane]) {
                    // The hardware is only ever told to cover less.
                    let kept = self.coverage[lane] & u8::try_from(a[lane] & 0xf).unwrap_or(0);
                    if u32::from(kept) != a[lane] {
                        return Err(Fault::Coverage(ip));
                    }
                    self.coverage[lane] = kept;
                }
                [0; N]
            }
            (AddOp::LdVpmVIn, Given::Vertices(vpm)) => {
                let row = vpm.rows.get(a[0] as usize).copied().flatten();
                if vpm.gave || a.iter().any(|&at| at != a[0]) {
                    return Err(Fault::Vpm(ip));
                }
                row.ok_or(Fault::Vpm(ip))?
            }
            (AddOp::StVpmV, Given::Vertices(vpm)) => {
                if !core::mem::replace(&mut vpm.gave, true) {
                    // What it was given lies under what it gives.
                    vpm.rows.fill(None);
                }
                let row = vpm.rows.get_mut(a[0] as usize).ok_or(Fault::Vpm(ip))?;
                if !whole || a.iter().any(|&at| at != a[0]) {
                    return Err(Fault::Vpm(ip));
                }
                *row = Some(*b);
                vpm.unsettled = true;
                [0; N]
            }
            (AddOp::VpmWt, Given::Vertices(vpm)) => {
                vpm.unsettled = false;
                [0; N]
            }
            _ => return Ok(None),
        }))
    }

    /// Whether the thread has read or written the tile buffer.
    pub(super) fn reached_tile(&self) -> bool {
        matches!(&self.given, Given::Fragments(tile)
            if tile.wrote || tile.read != 0 || tile.open.is_some())
    }

    /// The next varying's slope, its constant to land in `r5` an instruction
    /// on.
    pub(super) fn load_varying(&mut self, ip: usize) -> Result<Lanes, Fault> {
        // A load lands no constant in the thread switched to.
        if self.switch.is_some() || self.closing {
            return Err(Fault::Varying(ip));
        }
        let Given::Fragments(tile) = &mut self.given else {
            return Err(Fault::Varying(ip));
        };
        let (slope, constant) = tile.varyings.pop_front().ok_or(Fault::Varying(ip))?;
        self.late.push(super::Late {
            due: self.steps + 2,
            dest: Dest::Magic(Magic::R5),
            values: constant,
        });
        Ok(slope.map(bits))
    }

    /// The tile buffer reached by an access, configured by the word `config`
    /// holds where it names one, a read where `reads`: the access, and the
    /// words it moved before this one. Only a last switch waits for the
    /// fragments before it to be done with its pixels.
    fn reach_tile(
        &mut self,
        config: Option<u32>,
        reads: bool,
        refused: Fault,
    ) -> Result<(&mut Tile, Open), Fault> {
        let settled = self.last_switch && self.switch.is_none();
        let Given::Fragments(tile) = &mut self.given else {
            return Err(refused);
        };
        if !settled {
            return Err(refused);
        }
        if let Some(config) = config {
            if tile.open.is_some() {
                return Err(refused);
            }
            tile.configs = config;
        }
        let open = match tile.open.take() {
            Some(open) => open,
            None => tile.opened(reads).ok_or(refused)?,
        };
        if matches!(open.access, TileAccess::Read { .. }) != reads {
            return Err(refused);
        }
        tile.open = (open.moved + 1 < open.access.parts()).then_some(Open {
            moved: open.moved + 1,
            ..open
        });
        Ok((tile, open))
    }

    /// `values` written to the tile buffer, configured by the word `config`
    /// holds where the write names one, made two halves of by the write itself
    /// where `halves`.
    pub(super) fn write_tile(
        &mut self,
        values: Lanes,
        enable: [bool; N],
        (config, halves): (Option<u32>, bool),
        ip: usize,
    ) -> Result<(), Fault> {
        let refused = Fault::Tile(ip);
        let coverage = self.coverage;
        if enable != [true; N] {
            return Err(refused);
        }
        let (tile, Open { access, .. }) = self.reach_tile(config, false, refused)?;
        tile.wrote = true;
        tile.shaded.coverage = coverage;
        if let TileAccess::Colour { target, .. } = access {
            let written = tile
                .shaded
                .colours
                .get_mut(usize::from(target))
                .and_then(Option::as_mut)
                .ok_or(refused)?;
            if halves && !written.halves {
                return Err(refused);
            }
            written.words.push(values);
        } else {
            if halves {
                return Err(refused);
            }
            if let Some(depth) = tile.shaded.depth.as_mut().and_then(Option::as_mut) {
                *depth = values;
            }
        }
        Ok(())
    }

    /// The next word of a pixel read back from the tile buffer `reach` holds,
    /// configured by the word `config` holds where the read names one: every
    /// read comes before any write.
    pub(super) fn read_tile<M: Reach>(
        &mut self,
        reach: &M,
        config: Option<u32>,
        ip: usize,
    ) -> Result<Lanes, Fault> {
        let refused = Fault::Tile(ip);
        let covered = self.covered();
        let (tile, Open { access, moved }) = self.reach_tile(config, true, refused)?;
        let TileAccess::Read { target, by_sample } = access else {
            return Err(refused);
        };
        if tile.wrote {
            return Err(refused);
        }
        let sample = by_sample.then_some(moved / 2);
        let first = usize::from(moved % 2) * 2;
        let mut word = [UNGIVEN; N];
        for (lane, slot) in word.iter_mut().enumerate() {
            match reach.tile(target, tile.pixels[lane], sample) {
                Some(channels) => {
                    *slot = half(channels[first]) | half(channels[first + 1]) << 16;
                }
                None if covered[lane] => return Err(refused),
                None => {}
            }
        }
        Ok(word)
    }

    /// The rows a batch of vertices gave, once its thread has ended.
    fn gave(self) -> Result<Vec<Option<Lanes>>, Fault> {
        match self.given {
            Given::Vertices(vpm) if vpm.unsettled => Err(Fault::Vpm(self.pc)),
            Given::Vertices(vpm) if vpm.gave => Ok(vpm.rows),
            Given::Vertices(vpm) => Ok(alloc::vec![None; vpm.rows.len()]),
            _ => Err(Fault::Vpm(self.pc)),
        }
    }

    /// What quads wrote, once their thread has ended: something, as the
    /// hardware is only ever given a fragment program that does.
    fn shaded(self) -> Result<Shaded, Fault> {
        let Given::Fragments(tile) = self.given else {
            return Err(Fault::Tile(self.pc));
        };
        if !tile.varyings.is_empty() {
            return Err(Fault::Varying(self.pc));
        }
        if tile.open.is_some() || !tile.wrote {
            return Err(Fault::Tile(self.pc));
        }
        Ok(tile.shaded)
    }
}

impl Tile {
    /// The next access, a read where `reads`, opened by the byte at the bottom
    /// of the configurations; `None` for a byte no program of the driver's
    /// opens one by, a target or depth already written, or one already read.
    fn opened(&mut self, reads: bool) -> Option<Open> {
        let config = self.configs.to_le_bytes()[0];
        self.configs = self.configs >> 8 | u32::from(DEFAULT_TILE_CONFIG) << 24;
        let access = TileAccess::of(config, reads)?;
        match access {
            TileAccess::Read { target, .. } => {
                let bit = 1 << target;
                if self.read & bit != 0 {
                    return None;
                }
                self.read |= bit;
            }
            // Opened as the colour it is.
            TileAccess::Masked { .. } => return None,
            TileAccess::Depth { own } => {
                if self.shaded.depth.is_some() {
                    return None;
                }
                self.shaded.depth = Some(own.then_some([0; N]));
            }
            TileAccess::Colour {
                target,
                pixel,
                by_sample,
            } => {
                let slot = self.shaded.colours.get_mut(usize::from(target))?;
                if slot.is_some() {
                    return None;
                }
                *slot = Some(Written {
                    halves: !matches!(pixel, Pixel::Words(_)),
                    by_sample,
                    words: Vec::new(),
                });
            }
        }
        Some(Open { access, moved: 0 })
    }
}

/// The thread running `given`, its lanes covering `coverage` and its payload
/// `payload`, run on `machine` to its end.
fn run_one<M: Reach>(
    machine: &mut Machine<'_, M>,
    coverage: [u8; N],
    payload: &[(u8, Lanes)],
    given: Given,
) -> Result<Thread, Fault> {
    let mut thread = machine.thread(coverage, machine.slot, payload);
    thread.given = given;
    while !thread.done {
        super::run_to_switch(machine, &mut thread)?;
        if core::mem::take(&mut thread.waiting) {
            return Err(Fault::Unmodelled(thread.pc));
        }
    }
    Ok(thread)
}

/// `batch`'s vertices run on `machine`: each row of the VPM they gave.
fn vertices<M: Reach>(
    machine: &mut Machine<'_, M>,
    batch: &VertexBatch,
) -> Result<Vec<Option<Lanes>>, Fault> {
    let coverage = core::array::from_fn(|lane| u8::from(lane < batch.vertices.len()));
    let given = Given::vertices(batch, machine.leftover);
    run_one(machine, coverage, &[], given)?.gave()
}

/// `batch`'s quads run on `machine`: what they wrote.
fn fragments<M: Reach>(
    machine: &mut Machine<'_, M>,
    batch: &FragmentBatch,
) -> Result<Shaded, Fault> {
    let payload = [
        (CENTRE_W, batch.centre_w.map(bits)),
        (CENTROID_W, batch.centroid_w.map(bits)),
        (RASTER_DEPTH, batch.depth.map(bits)),
    ];
    run_one(machine, batch.coverage, &payload, Given::fragments(batch))?.shaded()
}

/// A draw's program run over what `supply` supplies it.
fn with_program<M: Reach, T>(
    program: &Program,
    memory: &mut M,
    supply: &Supply,
    run: impl FnOnce(&mut Machine<'_, M>) -> Result<T, Fault>,
) -> Result<T, Fault> {
    let mut code = Vec::with_capacity(program.code.len());
    for (ip, &word) in program.code.iter().enumerate() {
        code.push(Instruction::decode(word).map_err(|_| Fault::Decode(ip))?);
    }
    run(&mut Machine {
        feed: Feed::Program {
            program,
            code: &code,
            supply,
            bases: [0; 3],
        },
        memory,
        threads: program.threads,
        single_segment: program.single_segment,
        slot: 0,
        steps: match supply.steps {
            0 => MAX_STEPS,
            steps => steps,
        },
        sfu_skew: supply.sfu_skew,
        leftover: supply.leftover(),
    })
}

/// `program`, a vertex stage's, run over `batch`: the rows of the VPM it gave,
/// each a word of every lane, `None` for one it wrote none of.
///
/// # Errors
///
/// A [`Fault`] where the program does what the model holds undefined.
pub fn run_vertices(
    program: &Program,
    memory: &mut Memory,
    supply: &Supply,
    batch: &VertexBatch,
) -> Result<Vec<Option<Lanes>>, Fault> {
    with_program(program, memory, supply, |machine| vertices(machine, batch))
}

/// [`run_vertices`], its program and stream in memory.
///
/// # Errors
///
/// A [`Fault`] where the program does what the model holds undefined.
pub fn run_vertex_job<M: Reach>(
    memory: &mut M,
    job: &StageJob,
    batch: &VertexBatch,
) -> Result<Vec<Option<Lanes>>, Fault> {
    let mut machine = Machine::from_memory(memory, job.program, job.uniforms)?;
    machine.slot = job.thread;
    vertices(&mut machine, batch)
}

/// `program`, a fragment stage's, run over `batch`: what it wrote to the tile
/// buffer.
///
/// # Errors
///
/// A [`Fault`] where the program does what the model holds undefined.
pub fn run_fragments<M: Reach>(
    program: &Program,
    memory: &mut M,
    supply: &Supply,
    batch: &FragmentBatch,
) -> Result<Shaded, Fault> {
    with_program(program, memory, supply, |machine| fragments(machine, batch))
}

/// [`run_fragments`], its program and stream in memory.
///
/// # Errors
///
/// A [`Fault`] where the program does what the model holds undefined.
pub fn run_fragment_job<M: Reach>(
    memory: &mut M,
    job: &StageJob,
    batch: &FragmentBatch,
) -> Result<Shaded, Fault> {
    let mut machine = Machine::from_memory(memory, job.program, job.uniforms)?;
    machine.slot = job.thread;
    fragments(&mut machine, batch)
}

#[cfg(test)]
#[path = "draw_tests.rs"]
mod tests;
