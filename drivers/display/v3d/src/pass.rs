//! A render pass as the steps it runs (`plans/GPU.md` GP9.8 decisions 1, 8, 9
//! and 12 to 16): what its area holds of an attachment cleared by the texel
//! moves where the tile buffer would clear past it, the frames of its draws,
//! and then each target's samples averaged by a frame of its own where the
//! tile buffer would average past the area.
//!
//! One frame is nearly always all its draws'. A Pi 4 starts a draw's first
//! quads before it has tested them while depths a program wrote are on their
//! way, and nothing says it waits for those of the tile before. So a draw whose
//! tests must come first shares no frame with one whose program writes its
//! depths.
//!
//! A frame is written into its part of the memory its context keeps for its
//! passes: each draw's state records, push constants, streams and shader
//! records; then its two lists. What the QPU fetches past a stream's end is the
//! lists'. An attribute past its buffer reads the zeros that memory starts with.

use core::iter;
use core::ops::Range;
use core::ptr;

use tairix_gpu::{
    Aspects, ClearValue, DrawCommand, DrawCount, DrawCounts, Draws, Format, IndexFormat,
    JobCommand, Load, Loss, PassDepthStencil, PassTarget, Rect, StencilFaceState, Targets,
    Topology, Viewport, DRAW_RECORD_BYTES, INDEXED_DRAW_RECORD_BYTES,
};
use tairix_inline::ArrayVec;
use tairix_util::mathf::{clamp, fabs, fmax, fmin, round_i32, single};

use crate::backend::{V3d, V3dMemory};
use crate::cl::shader::{
    unread_attribute, Asked, ShaderRecord, StageRecord, VertexRecord, ATTRIBUTE_RECORD_WORDS,
    SHADER_RECORD_WORDS,
};
use crate::cl::{
    Address, BlendConstant, Bpp, ClipWindow, ClipperXy, ClipperZ, Configuration, DepthDirection,
    DepthRange, DepthType, Faces, IndexBuffer, IndexedDraw, InstancedIndexedDraw,
    InstancedVertexDraw, ListWriter, ShaderState, Stages, StencilConfig, TargetFormat, TileBuffer,
    TileContents, Unencodable, VertexDraw, ViewportCentre, MAX_PACKET_BYTES, WRITER_BYTES,
};
use crate::frame::Tiling;
use crate::image::V3dView;
use crate::info::{MAX_ATTRIBUTES, MAX_DRAW_INDEX, MAX_DRAW_INDICES, MAX_VERTEX_BUFFERS};
use crate::kept::{IndexList, Needs};
use crate::lists::{Clear, FrameLists, Lists, BINNING_BYTES, FARTHEST, RENDERING_BYTES};
use crate::own::Resolved;
use crate::pipeline::{given, record_address, Bound, Descriptors};
use crate::platform::{Carve, Platform};
use crate::program::{Record, Uniform, ViewportTerm, RECORD_BYTES};
use crate::render::{DepthUse, DrawProgram, Drawing};
use crate::target::{ColourForm, DepthForm};
use crate::texels::Transfer;
use crate::texture::{texture_word, ACCESS_BLOCK_BYTES, STATE_WORDS};

/// What the list executor fetches past the end of a list, which must lie in
/// memory it reaches.
pub(crate) const LIST_PREFETCH_BYTES: usize = 256;

/// The boundary a shader record starts on, as a state record does.
const SHADER_RECORD_ALIGNMENT: u32 = 32;
const _: () = assert!(SHADER_RECORD_ALIGNMENT == RECORD_BYTES);
const _: () = assert!(
    RECORD_BYTES.is_multiple_of(ACCESS_BLOCK_BYTES),
    "the push constants' copy, past a draw's records, starts where a block does"
);

/// The packets a draw states beside its pipeline's own, at most: its
/// configuration, each face's stencil test, its blend's constant, its window
/// and its viewport's four.
const STATE_PACKETS: usize = 9;

/// The packets each record of a draw takes, at most: its programs, its index
/// buffer and its vertices.
const RECORD_PACKETS: usize = 3;

/// The least a depth range is told the clipper as: under it, the 4.2 does not
/// clip as it should.
const LEAST_DEPTH_SCALE: f64 = 0.0005;

/// The sub-units of a pixel the clipper and the coordinate stage count in.
const SUB_UNITS: f64 = 256.0;

/// What a pass is made of, as each of its steps is found.
pub(crate) struct Pass<'a, P: Platform> {
    targets: Targets<'a, V3d<P>>,
    depth_stencil: Option<PassDepthStencil<'a, V3d<P>>>,
    area: Rect,
    draws: Draws<'a, V3d<P>>,
    contents: TileContents,
    tiling: Tiling,
    /// Whether its area is every pixel of the supertiles it meets, so nothing
    /// outside it is in a tile it renders.
    whole: bool,
}

/// A step of a pass, each run to its end before the next.
pub(crate) enum Step<'a, P: Platform> {
    /// The texel moves clearing what the area holds of an attachment.
    Clear(Transfer<'a>),
    /// A frame.
    Frame(PassFrame<'a, P>),
}

/// A frame of a pass.
pub(crate) enum PassFrame<'a, P: Platform> {
    /// A part of its draws.
    Draw(Part),
    /// What averages a target's samples into its resolve's image.
    Resolve(PassTarget<'a, V3d<P>>),
}

/// The draws of a pass one of its frames draws, by their numbers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Part {
    pub(crate) draws: Range<usize>,
    /// Whether no part comes after it.
    pub(crate) last: bool,
}

impl Part {
    /// Whether no part comes before it.
    const fn first(&self) -> bool {
        self.draws.start == 0
    }
}

/// The bytes a frame's draws take of its memory: beside its lists, and in its
/// binning list.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct DrawBytes {
    data: u64,
    list: u64,
}

impl DrawBytes {
    /// These, and those of a draw of `drawing` over `records` records, whose
    /// pipeline's own packets go again where it is `fresh`.
    fn and(self, drawing: &Drawing, records: u32, fresh: bool) -> Self {
        // Each part starts on a word, and a record on its boundary.
        let slack = SHADER_RECORD_ALIGNMENT as usize - 4;
        let [coordinate, vertex, fragment] = drawing.programs();
        let states: usize = drawing.programs().iter().map(|p| p.records.len()).sum();
        let copy = if drawing.copies_push {
            drawing.push_bytes as usize
        } else {
            0
        };
        let once = slack + states * RECORD_BYTES as usize + copy + 4 * fragment.uniforms.len();
        let words = coordinate.uniforms.len()
            + vertex.uniforms.len()
            + SHADER_RECORD_WORDS
            + ATTRIBUTE_RECORD_WORDS;
        let packed = if fresh { drawing.state.packed.len() } else { 0 };
        let records = u64::from(records);
        Self {
            data: self.data + once as u64 + records * (slack + 4 * words) as u64,
            list: self.list
                + (packed + STATE_PACKETS * MAX_PACKET_BYTES) as u64
                + records * (RECORD_PACKETS * MAX_PACKET_BYTES) as u64,
        }
    }

    /// What a frame of them tiled as `tiling` needs.
    pub(crate) fn needs(self, tiling: &Tiling) -> Needs {
        let beside = BINNING_BYTES + RENDERING_BYTES + LIST_PREFETCH_BYTES;
        Needs {
            read: beside as u64 + self.data + self.list,
            tile: u64::from(tiling.tile_alloc_bytes()) + u64::from(tiling.tile_state_bytes()),
        }
    }

    /// Where its data and then its lists lie in `part` of a frame's memory, or
    /// `None` where they do not fit.
    fn parts(self, part: Range<usize>) -> Option<[Range<usize>; 2]> {
        let data = part.start.checked_add(usize::try_from(self.data).ok()?)?;
        let end = part.end.checked_sub(LIST_PREFETCH_BYTES)?;
        (data <= end).then_some([part.start..data, data..end])
    }
}

/// How a pass's depth-stencil attachment comes to hold what it holds as the
/// pass begins.
#[derive(Copy, Clone)]
enum DepthStart {
    /// It is loaded as it stands.
    Loaded,
    /// The tile buffer is cleared to this depth and stencil in place of
    /// loading it.
    InTile(f32, u8),
    /// These of its aspects are cleared before the frame, which then loads it.
    Before(Aspects, ClearValue),
}

/// An attachment of a frame's colour: what is rendered to, what the tile
/// buffer is cleared to instead of loading it, what its samples are averaged into
/// as each tile is stored, and whether anything reads what it leaves itself.
struct Attached<'a> {
    view: &'a V3dView,
    format: Format,
    clear: Option<ClearValue>,
    averaged: Option<&'a V3dView>,
    read: bool,
}

/// Why a pass is not run, where its attachments are none the V3D states.
pub(crate) fn fault<E>(_: E) -> Loss {
    Loss::Fault
}

impl<'a, P: Platform> Pass<'a, P> {
    /// The pass `command` is; `None` for another command.
    ///
    /// # Errors
    ///
    /// [`Loss::Fault`] for attachments the V3D renders none of.
    pub(crate) fn of(command: &JobCommand<'a, V3d<P>>) -> Result<Option<Self>, Loss> {
        let JobCommand::Pass {
            targets,
            depth_stencil,
            area,
            draws,
        } = *command
        else {
            return Ok(None);
        };
        let first = targets.iter().map(|target| target.view).next();
        let view = first
            .or(depth_stencil.map(|target| target.view))
            .ok_or(Loss::Fault)?;
        let mut bpp = Bpp::Bits32;
        for target in targets.iter() {
            bpp = bpp.max(ColourForm::of(target.format).ok_or(Loss::Fault)?.target.bpp);
        }
        let contents = TileContents {
            targets: u8::try_from(targets.len().max(1)).map_err(fault)?,
            bpp,
            multisample: view.samples() > 1,
        };
        let (width, height) = view.extent();
        let tiling = Tiling::new(width, height, contents).ok_or(Loss::Fault)?;
        Ok(Some(Self {
            targets,
            depth_stencil,
            area,
            draws,
            contents,
            tiling,
            whole: tiling.holds_whole(area, (width, height)),
        }))
    }

    /// Its step `at`, a clear's texel staged at device address `staged`. The
    /// frames of its draws are one step, the one from draw `drawn` on given.
    pub(crate) fn step(&self, at: usize, drawn: usize, staged: Address) -> Option<Step<'a, P>> {
        let area = self.area;
        let clear = move |view: &'a V3dView, aspects, value| {
            Step::Clear(Transfer::ClearArea {
                image: view.image(),
                value,
                aspects,
                at: view.first(),
                area,
                staged,
            })
        };
        let whole = self.whole;
        let colours = self.targets.iter().filter_map(move |target| {
            let value = cleared(target.load).filter(|_| !clears_in_tile(whole, target.view))?;
            Some(clear(target.view, Aspects::COLOR, value))
        });
        let depth = self
            .depth_stencil
            .and_then(|target| match self.depth_start(&target) {
                DepthStart::Before(aspects, value) => Some(clear(target.view, aspects, value)),
                DepthStart::Loaded | DepthStart::InTile(..) => None,
            });
        let resolves = self
            .targets
            .iter()
            .filter(move |target| !whole && target.resolve.is_some())
            .map(|target| Step::Frame(PassFrame::Resolve(target)));
        // Its draws' frame is found only where it is the step asked for.
        let step = colours
            .chain(depth)
            .map(Some)
            .chain(self.renders().then_some(None))
            .chain(resolves.map(Some))
            .nth(at)?;
        Some(step.unwrap_or_else(|| Step::Frame(PassFrame::Draw(self.part(drawn)))))
    }

    /// The part of its draws from draw `from` on that one frame draws: as far as
    /// it holds none that must be tested before its program runs, or none whose
    /// program writes its depths.
    fn part(&self, from: usize) -> Part {
        let count = self.draws.len();
        let (mut first, mut written) = (false, false);
        let draws = self.draws.within(from..count);
        let end = draws.iter().position(|draw| {
            let drawing = draw.pipeline.drawing();
            if !drawing.state.nothing {
                first |= drawing.state.tested_first;
                written |= drawing.asked.contains(Asked::WRITES_DEPTH);
            }
            first && written
        });
        let end = end.map_or(count, |drawn| from + drawn);
        Part {
            draws: from..end,
            last: end == count,
        }
    }

    /// Every part of its draws, in order: one, of none, where it has none.
    pub(crate) fn parts(&self) -> impl Iterator<Item = Part> + '_ {
        iter::successors(Some(self.part(0)), |part| {
            (!part.last).then(|| self.part(part.draws.end))
        })
    }

    /// Whether a frame of its draws does anything: a pass whose clears are made
    /// before it and which draws nothing has none.
    fn renders(&self) -> bool {
        let tile_clears = self.targets.iter().any(|target| {
            clears_in_tile(self.whole, target.view)
                && (target.resolve.is_some() || cleared(target.load).is_some())
        });
        !self.draws.is_empty()
            || tile_clears
            || self
                .depth_stencil
                .is_some_and(|target| matches!(self.depth_start(&target), DepthStart::InTile(..)))
    }

    /// How `target` comes to hold what it holds as the pass begins: one aspect
    /// of a pair is never cleared in the tile alone (Broadcom's GFXH-1461).
    fn depth_start(&self, target: &PassDepthStencil<'a, V3d<P>>) -> DepthStart {
        let held = target.format.aspects();
        let (mut depth, mut stencil) = FARTHEST;
        let mut aspects = Aspects::NONE;
        for (aspect, load) in [
            (Aspects::DEPTH, target.depth),
            (Aspects::STENCIL, target.stencil),
        ] {
            if let Some(ClearValue::DepthStencil {
                depth: to_depth,
                stencil: to_stencil,
            }) = cleared(load).filter(|_| held.contains(aspect))
            {
                aspects = aspects.with(aspect);
                if aspect == Aspects::DEPTH {
                    depth = to_depth;
                } else {
                    stencil = to_stencil;
                }
            }
        }
        if aspects == Aspects::NONE {
            DepthStart::Loaded
        } else if clears_in_tile(self.whole, target.view) && aspects == held {
            DepthStart::InTile(depth, stencil)
        } else {
            DepthStart::Before(aspects, ClearValue::DepthStencil { depth, stencil })
        }
    }

    /// How its frames fall in tiles: that of a target's samples averaged, of
    /// one target and one sample, falls in none smaller.
    pub(crate) const fn tiling(&self) -> &Tiling {
        &self.tiling
    }

    /// What the draws of `part` take of their frame's memory.
    pub(crate) fn draw_bytes(&self, part: &Part) -> DrawBytes {
        let mut bytes = DrawBytes::default();
        let mut last = None::<&Drawing>;
        for draw in self.draws.within(part.draws.clone()).iter() {
            let drawing = draw.pipeline.drawing();
            if !drawing.state.nothing {
                let fresh = !last.is_some_and(|last| ptr::eq(last, drawing));
                bytes = bytes.and(drawing, records(&draw.count), fresh);
                last = Some(drawing);
            }
        }
        bytes
    }

    /// The most any of its frames needs of the memory its context keeps,
    /// `resolve` what averages its samples.
    pub(crate) fn needs(&self, resolve: &Drawing) -> Needs {
        let needs = self.parts().map(|part| self.draw_bytes(&part));
        let needs = needs.map(|bytes| bytes.needs(&self.tiling));
        let drawn = needs.fold(Needs::default(), Needs::most);
        let resolves = !self.whole && self.targets.iter().any(|target| target.resolve.is_some());
        if resolves {
            drawn.most(resolve_bytes(resolve).needs(&self.tiling))
        } else {
            drawn
        }
    }

    /// The lists of the frame of `part`, its early depth buffer's way and
    /// whether it draws anything still to be found. Only the first clears
    /// anything, those after it loading what the last left, and only the last
    /// averages.
    pub(crate) fn frame(&self, part: &Part) -> Result<FrameLists, Loss> {
        let averages = self.whole && part.last;
        let attached = self.targets.iter().map(|target| Attached {
            view: target.view,
            format: target.format,
            clear: cleared(target.load)
                .filter(|_| part.first() && clears_in_tile(self.whole, target.view)),
            averaged: target.resolve.filter(|_| averages),
            read: target.view.kept() || !part.last || (target.resolve.is_some() && !averages),
        });
        let mut lists = frame_lists(self.tiling, self.contents, self.area, attached)?;
        if let Some(target) = &self.depth_stencil {
            let form = DepthForm::of(target.format).ok_or(Loss::Fault)?;
            let both = target.format.aspects() == Aspects::DEPTH_STENCIL;
            let buffer = if both {
                TileBuffer::DepthStencil
            } else {
                TileBuffer::Depth
            };
            let moved = target
                .view
                .moved(buffer, (form.image, false), false)
                .ok_or(Loss::Fault)?;
            lists.depth = form.depth;
            let start = self.depth_start(target);
            if let (DepthStart::InTile(depth, stencil), true) = (start, part.first()) {
                lists.depth_clear = (depth, stencil);
                lists.cleared = true;
            } else {
                lists.loads.try_push(moved).map_err(fault)?;
            }
            if target.view.kept() || !part.last {
                lists.stores.try_push(moved).map_err(fault)?;
            }
        }
        Ok(lists)
    }

    /// The early depth buffer of the frame of `lists` before any draw: none for
    /// one of no depth, nor for one loading depths it would load wrong
    /// (Broadcom's GFXH-1918).
    fn early(&self, lists: &FrameLists) -> Early {
        let deep = |buffer| matches!(buffer, TileBuffer::Depth | TileBuffer::DepthStencil);
        let loads = lists.loads.iter().any(|load| deep(load.buffer));
        let odd = !self.tiling.width.is_multiple_of(2) || !self.tiling.height.is_multiple_of(2);
        let narrow = lists.depth == DepthType::D16 && self.contents.multisample;
        Early {
            allowed: self.depth_stencil.is_some() && !(loads && (odd || narrow)),
            ..Early::default()
        }
    }

    /// Write the frame of `part` into `room`: its lists, and whether binning it
    /// and rendering it leave the TMU's cache holding what it wrote.
    pub(crate) fn write(&self, part: &Part, room: Room<'_, P::Carve>) -> Result<Written, Loss> {
        let mut lists = self.frame(part)?;
        let early = self.early(&lists);
        let mut frame = Writer::open(room, &lists, early)?;
        let mut read = [0; RECORDS_BYTES];
        for draw in self.draws.within(part.draws.clone()).iter() {
            let (code, scratch) = draw.pipeline.placed()?;
            let drawing = draw.pipeline.drawing();
            let attributes = attributes(drawing, &draw, frame.zeros)?;
            let index = draw
                .index
                .map(|(range, format)| {
                    Ok(Indices {
                        buffer: IndexBuffer {
                            address: range.memory.address(range.offset)?,
                            size: u32::try_from(range.size).map_err(fault)?,
                        },
                        format,
                        held: u32::try_from(range.size / format.bytes()).map_err(fault)?,
                        memory: range.memory.carve().ok_or(Loss::Fault)?,
                        offset: range.offset,
                    })
                })
                .transpose()?;
            let call = Call {
                drawing,
                code,
                scratch: scratch.unwrap_or(frame.discard),
                push: draw.push,
                attributes: &attributes,
                viewport: draw.viewport,
                window: draw.viewport.pixels([0.5; 2]).within(draw.scissor),
                stencil_reference: draw.stencil_reference,
                blend_constant: draw.blend_constant,
            };
            let bound = |program: &'a DrawProgram| Bound {
                sets: draw.sets,
                slots: &program.slots,
            };
            let counts = Counting::of(draw.count, index.is_some(), &mut read);
            frame.draw(&call, bound, (index.as_ref(), counts))?;
        }
        frame.close(&mut lists)
    }

    /// Write the frame averaging `target`'s samples into its resolve's image
    /// within the area, by `resolve`, whose programs lie from `code` on, into
    /// `room`.
    pub(crate) fn write_resolve(
        &self,
        target: &PassTarget<'a, V3d<P>>,
        (resolve, code): (&Drawing, Address),
        room: Room<'_, P::Carve>,
    ) -> Result<Written, Loss> {
        let into = target.resolve.ok_or(Loss::Fault)?;
        let form = ColourForm::of(target.format).ok_or(Loss::Fault)?;
        let contents = TileContents {
            targets: 1,
            bpp: form.target.bpp,
            multisample: false,
        };
        let (width, height) = (self.tiling.width, self.tiling.height);
        let tiling = Tiling::new(width, height, contents).ok_or(Loss::Fault)?;
        let attached = Attached {
            view: into,
            format: target.format,
            clear: None,
            averaged: None,
            read: true,
        };
        let mut lists = frame_lists(tiling, contents, self.area, iter::once(attached))?;
        let early = Early::default();
        let mut frame = Writer::open(room, &lists, early)?;
        let side = |pixels: u32| single(f64::from(pixels));
        let call = Call {
            drawing: resolve,
            code,
            scratch: frame.discard,
            push: &[],
            attributes: &Attributes::none(),
            viewport: Viewport {
                x: 0.0,
                y: 0.0,
                width: side(width),
                height: side(height),
                min_depth: 0.0,
                max_depth: 1.0,
            },
            window: self.area,
            stencil_reference: 0,
            blend_constant: [0.0; 4],
        };
        let covering = DrawCounts {
            first: 0,
            positions: 3,
            base_vertex: 0,
            first_instance: 0,
            instances: 1,
        };
        frame.draw(
            &call,
            |_| Resolved(target.view),
            (None, iter::once(Ok(covering))),
        )?;
        frame.close(&mut lists)
    }
}

/// Write the frame of `lists`, which draws nothing, into `room`.
pub(crate) fn write_undrawn<C: Carve>(
    mut lists: FrameLists,
    room: Room<'_, C>,
) -> Result<Written, Loss> {
    Writer::open(room, &lists, Early::default())?.close(&mut lists)
}

/// What the frame averaging a target's samples by `resolve` takes of its
/// memory.
pub(crate) fn resolve_bytes(resolve: &Drawing) -> DrawBytes {
    DrawBytes::default().and(resolve, 1, true)
}

/// What `load` clears an attachment to, where it does.
const fn cleared(load: Load) -> Option<ClearValue> {
    match load {
        Load::Clear(value) => Some(value),
        Load::Keep => None,
    }
}

/// Whether a pass clears `view` in its tiles, its area the whole of them or not:
/// what of a tile lies past its area is stored as it was loaded, but of an image
/// no pass keeps nothing there is ever read.
fn clears_in_tile(whole: bool, view: &V3dView) -> bool {
    whole || !view.kept()
}

/// The lists of a frame tiled as `tiling` holding `contents`, its supertiles
/// those `area` meets, whose colour targets are `attached` and which has no
/// depth: each loaded or cleared, and stored where it is read again, once its
/// samples are averaged where it says into what.
fn frame_lists<'a>(
    tiling: Tiling,
    contents: TileContents,
    area: Rect,
    attached: impl Iterator<Item = Attached<'a>>,
) -> Result<FrameLists, Loss> {
    let mut lists = FrameLists::new(tiling, contents, area);
    for (at, attached) in (0u8..).zip(attached) {
        let form = ColourForm::of(attached.format).ok_or(Loss::Fault)?;
        let moved = |view: &V3dView, averaged| {
            view.moved(
                TileBuffer::Colour(at),
                (form.image, form.blue_first),
                averaged,
            )
            .ok_or(Loss::Fault)
        };
        let own = moved(attached.view, false)?;
        let pixel = if let Some(value) = attached.clear {
            lists.cleared = true;
            tile_pixel(value, attached.format, form.target).ok_or(Loss::Fault)?
        } else {
            lists.loads.try_push(own).map_err(fault)?;
            0
        };
        let slot = usize::from(at);
        *lists.targets.get_mut(slot).ok_or(Loss::Fault)? = form.target;
        *lists.clears.get_mut(slot).ok_or(Loss::Fault)? = Some(Clear {
            pixel,
            padded_blocks: if attached.read {
                attached.view.stated_padding(tiling.height)
            } else {
                0
            },
        });
        if let Some(into) = attached.averaged {
            lists.stores.try_push(moved(into, true)?).map_err(fault)?;
        }
        if attached.read {
            lists.stores.try_push(own).map_err(fault)?;
        }
    }
    Ok(lists)
}

/// The pixel the tile buffer holds as `held` of a texel of `format` cleared to
/// `value`.
fn tile_pixel(value: ClearValue, format: Format, held: TargetFormat) -> Option<u128> {
    let words = value.held(format).texel(held.texel()?, Aspects::COLOR)?;
    let bits = words.iter().rev();
    Some(bits.fold(0, |pixel, &word| pixel << u32::BITS | u128::from(word)))
}

/// The records a draw's vertices are counted by.
const fn records<M>(count: &DrawCount<'_, M>) -> u32 {
    match count {
        DrawCount::Direct(_) => 1,
        DrawCount::Indirect { count, .. } => *count,
    }
}

/// The most bytes of a draw's records read in a turn: the CPU waits as long for a word of
/// the memory it shares with the GPU as for the many a wide load brings.
const RECORDS_BYTES: usize = 640;

/// What each of a draw's records makes of it, of indices where `indexed`, in order, each
/// read once.
struct Counting<'a, 'r, P: Platform> {
    count: DrawCount<'a, V3dMemory<P>>,
    indexed: bool,
    next: u32,
    read: &'r mut [u8; RECORDS_BYTES],
    /// Where the next lies in what is read, and how many are read from there on.
    at: usize,
    left: u32,
}

impl<'a, 'r, P: Platform> Counting<'a, 'r, P> {
    /// Those of `count`, read through `read`.
    fn of(
        count: DrawCount<'a, V3dMemory<P>>,
        indexed: bool,
        read: &'r mut [u8; RECORDS_BYTES],
    ) -> Self {
        Self {
            count,
            indexed,
            next: 0,
            read,
            at: 0,
            left: 0,
        }
    }

    /// The next record's words.
    fn words(&mut self) -> Result<DrawCounts, Loss> {
        let (memory, offset, stride) = match self.count {
            DrawCount::Direct(counts) => return Ok(counts),
            DrawCount::Indirect {
                memory,
                offset,
                stride,
                ..
            } => (memory, offset, stride),
        };
        let len = if self.indexed {
            INDEXED_DRAW_RECORD_BYTES
        } else {
            DRAW_RECORD_BYTES
        } as usize;
        let apart = usize::try_from(stride).map_err(fault)?;
        if self.left == 0 {
            let fit = (RECORDS_BYTES - len).checked_div(apart).unwrap_or(0);
            let rest = records(&self.count) - self.next;
            self.left = u32::try_from(fit).map_or(rest, |fit| rest.min(fit + 1));
            self.at = 0;
            let span = (self.left as usize - 1) * apart + len;
            let from = u64::from(self.next)
                .checked_mul(stride.into())
                .and_then(|past| past.checked_add(offset))
                .and_then(|from| usize::try_from(from).ok())
                .ok_or(Loss::Fault)?;
            memory
                .carve()
                .ok_or(Loss::Fault)?
                .read(from, self.read.get_mut(..span).ok_or(Loss::Fault)?)
                .map_err(fault)?;
        }
        let record = self.read.get(self.at..self.at + len).ok_or(Loss::Fault)?;
        let mut words = [0; 5];
        for (word, bytes) in words.iter_mut().zip(record.as_chunks::<4>().0) {
            *word = u32::from_le_bytes(*bytes);
        }
        self.at += apart;
        self.left -= 1;
        Ok(DrawCounts::of_record(words, self.indexed))
    }
}

impl<P: Platform> Iterator for Counting<'_, '_, P> {
    /// [`Loss::Fault`] for a record out of reach, or of more than the V3D draws at once.
    type Item = Result<DrawCounts, Loss>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.next == records(&self.count) {
            return None;
        }
        let counts = self.words();
        self.next += 1;
        let most = if self.indexed {
            MAX_DRAW_INDICES
        } else {
            MAX_DRAW_INDEX + 1
        };
        Some(counts.and_then(|counts| {
            if counts.positions <= most {
                Ok(counts)
            } else {
                Err(Loss::Fault)
            }
        }))
    }
}

/// Where a draw's attributes are read from.
struct Attributes {
    /// Each one's first element's address and the number of the last its buffer
    /// holds whole.
    elements: ArrayVec<(Address, u32), MAX_ATTRIBUTES>,
    /// Whether every element lies in its block as it would were its buffer bound at
    /// a block's start.
    on_blocks: bool,
}

impl Attributes {
    /// None.
    const fn none() -> Self {
        Self {
            elements: ArrayVec::new(),
            on_blocks: true,
        }
    }
}

/// Where each of `drawing`'s attributes is read from as `draw` binds its
/// buffers: at `zeros` for one its buffer holds no element of.
fn attributes<P: Platform>(
    drawing: &Drawing,
    draw: &DrawCommand<'_, V3d<P>>,
    zeros: Address,
) -> Result<Attributes, Loss> {
    let mut buffers = ArrayVec::<_, MAX_VERTEX_BUFFERS>::new();
    for buffer in draw.vertex_buffers.iter() {
        buffers.try_push(buffer).map_err(fault)?;
    }
    let mut attributes = Attributes::none();
    for fed in &drawing.attributes {
        let buffer = buffers.get(fed.buffer).ok_or(Loss::Fault)?;
        let offset = u64::from(fed.offset);
        let held = buffer.size.checked_sub(offset);
        let last = held.and_then(|bytes| fed.attribute.last(bytes));
        let read = match last {
            Some(last) => {
                let first = buffer.memory.address(buffer.offset + offset)?;
                attributes.on_blocks &= fed.attribute.on_blocks_at(first);
                (first, last)
            }
            None => (zeros, 0),
        };
        attributes.elements.try_push(read).map_err(fault)?;
    }
    Ok(attributes)
}

/// The frame's use of its early depth buffer as its draws pass (`plans/GPU.md`
/// GP9.8 decision 9): each quad's farthest depth of a frame going nearer, or
/// its nearest of one going farther, which hides what lies past it. A draw
/// changing depths without the buffer taking them leaves it wrong for the
/// frames going the other way.
#[derive(Copy, Clone, Debug, Default)]
struct Early {
    allowed: bool,
    /// The way the frame goes, once a draw goes one.
    way: Option<DepthDirection>,
    /// Whether depths may have moved nearer, and farther, since the tile
    /// began.
    moved: [bool; 2],
    used: bool,
}

impl Early {
    /// Whether the buffer still bounds what a frame going `way` holds.
    const fn holds(self, way: DepthDirection) -> bool {
        match way {
            DepthDirection::Less => !self.moved[1],
            DepthDirection::Greater => !self.moved[0],
        }
    }

    /// Whether a draw of `depth` uses the buffer, which it is then counted to.
    fn takes(&mut self, depth: DepthUse) -> bool {
        let goes = match (depth.way, self.way) {
            (Some(way), Some(frame)) => way == frame && self.holds(way),
            (Some(way), None) | (None, Some(way)) => self.holds(way),
            (None, None) => self.holds(DepthDirection::Less) && self.holds(DepthDirection::Greater),
        };
        let used = self.allowed && depth.culls && goes;
        if used {
            self.way = self.way.or(depth.way);
            self.used = true;
        }
        for (moved, moves) in self.moved.iter_mut().zip(depth.moves) {
            *moved |= moves;
        }
        used
    }

    /// The way the frame's buffer is told to go, where any draw uses it.
    fn told(self) -> Option<DepthDirection> {
        self.used.then(|| self.way.unwrap_or(DepthDirection::Less))
    }
}

/// Memory a frame is written into, and what it is written with: what the GPU
/// only reads of it, what its draws take of that, where its tiles' lists are
/// binned into, its context's discard line, a buffer each for its data and its
/// lists, what makes it an index list, answering where that lies, and what is
/// attended to meanwhile, whose refusal ends the writing.
pub(crate) struct Room<'m, C> {
    pub(crate) read: &'m C,
    pub(crate) part: Range<usize>,
    pub(crate) bytes: DrawBytes,
    pub(crate) tile_lists: Address,
    pub(crate) discard: Address,
    pub(crate) buffers: &'m mut [[u8; WRITER_BYTES]; 2],
    pub(crate) make_list: &'m mut MakeList<'m, C>,
    pub(crate) attend: &'m mut Attend<'m>,
}

/// What is attended to while a frame is written, before each piece of it that
/// takes as long as this many of its records.
pub(crate) type Attend<'m> = dyn FnMut(u32) -> Result<(), Loss> + 'm;

/// What makes a frame an index list, attending meanwhile to what it does.
pub(crate) type MakeList<'m, C> =
    dyn FnMut(IndexList<'_, C>, &mut Attend<'_>) -> Result<Address, Loss> + 'm;

/// A frame written.
#[derive(Copy, Clone, Debug)]
pub(crate) struct Written {
    pub(crate) lists: Lists,
    /// Whether binning it leaves the TMU's cache holding what it wrote, and
    /// whether rendering it does.
    pub(crate) dirties: [bool; 2],
}

/// A draw as a frame writes it.
struct Call<'d, 'c> {
    drawing: &'d Drawing,
    /// Where its programs lie from, and its scratch.
    code: Address,
    scratch: Address,
    push: &'c [u32],
    attributes: &'c Attributes,
    viewport: Viewport,
    window: Rect,
    stencil_reference: u8,
    blend_constant: [f32; 4],
}

/// The indices a draw's records name: where the GPU reads them, how wide each
/// is, how many are held whole, and where the CPU reads them.
struct Indices<'c, C> {
    buffer: IndexBuffer,
    format: IndexFormat,
    held: u32,
    memory: &'c C,
    offset: u64,
}

impl<C> Indices<'_, C> {
    /// Of the indices `counts` names, how many are held and how many noughts a
    /// draw of `topology` reads after them. Any primitive but a point has two
    /// corners alike once it reads two past the end, and covers nothing: the
    /// first alone matters.
    fn reach(&self, counts: &DrawCounts, topology: Topology) -> (u32, u32) {
        let held = self.held.saturating_sub(counts.first).min(counts.positions);
        let past = counts.positions - held;
        let noughts = if topology == Topology::Points {
            past
        } else {
            past.min(1)
        };
        (held, noughts)
    }

    /// The bytes `count` of them take.
    fn bytes(&self, count: u32) -> u64 {
        u64::from(count) * self.format.bytes()
    }
}

/// What the list last stated of what a draw may change, a pipeline's packets
/// by whose they are.
#[derive(Default)]
struct Stated<'d> {
    drawing: Option<&'d Drawing>,
    configuration: Option<Configuration>,
    stencil: Option<([StencilFaceState; 2], u8)>,
    constant: Option<[f32; 4]>,
    window: Option<Rect>,
    viewport: Option<Viewport>,
    index: Option<IndexBuffer>,
}

/// Whether `value` is not what `held` says was stated last, which it then is.
fn changes<T: Copy + PartialEq>(held: &mut Option<T>, value: T) -> bool {
    held.replace(value) != Some(value)
}

/// What a draw wrote once for every record of it: where its push constants'
/// copy, each program's state records, as [`Drawing::programs`] orders them,
/// and its fragment stage's stream lie.
struct Once {
    copy: Address,
    records: [Address; 3],
    fragment: Address,
}

/// A frame being written.
struct Writer<'m, 'd, C: Carve> {
    data: ListWriter<'m, C>,
    list: ListWriter<'m, C>,
    zeros: Address,
    discard: Address,
    tile_lists: Address,
    /// Where its binning list starts.
    start: Address,
    early: Early,
    stated: Stated<'d>,
    draws: bool,
    dirties: [bool; 2],
    make_list: &'m mut MakeList<'m, C>,
    attend: &'m mut Attend<'m>,
}

impl<'m, 'd, C: Carve> Writer<'m, 'd, C> {
    /// A frame of `lists` begun in `room`.
    fn open(
        Room {
            read,
            part,
            bytes,
            tile_lists,
            discard,
            buffers: [data_buffer, list_buffer],
            make_list,
            attend,
        }: Room<'m, C>,
        lists: &FrameLists,
        early: Early,
    ) -> Result<Self, Loss> {
        let [data, list] = bytes.parts(part).ok_or(Loss::Fault)?;
        let mut list = ListWriter::new(read, list, list_buffer);
        let start = lists.open_binning(&mut list).map_err(fault)?;
        Ok(Self {
            data: ListWriter::new(read, data, data_buffer),
            list,
            zeros: read.address(),
            discard,
            tile_lists,
            start,
            early,
            stated: Stated::default(),
            draws: false,
            dirties: [false; 2],
            make_list,
            attend,
        })
    }

    /// End its binning list and write its rendering list, `lists`' early depth
    /// and drawing found.
    fn close(mut self, lists: &mut FrameLists) -> Result<Written, Loss> {
        lists.early = self.early.told();
        lists.draws = self.draws;
        let end = FrameLists::close_binning(&mut self.list).map_err(fault)?;
        let render = lists
            .write_rendering(self.tile_lists, &mut self.list)
            .map_err(fault)?;
        self.data.finish().map_err(fault)?;
        self.list.finish().map_err(fault)?;
        Ok(Written {
            lists: Lists {
                bin: (self.start, end),
                render,
            },
            dirties: self.dirties,
        })
    }

    /// Draw `call` once for each of `counts`, of the vertices `index` names
    /// where it is given, its programs' descriptors what `bound` finds of each.
    fn draw<D: Descriptors>(
        &mut self,
        call: &Call<'d, '_>,
        bound: impl Fn(&'d DrawProgram) -> D,
        (index, counts): (
            Option<&Indices<'_, C>>,
            impl Iterator<Item = Result<DrawCounts, Loss>>,
        ),
    ) -> Result<(), Loss> {
        let drawing = call.drawing;
        let state = &drawing.state;
        if state.nothing || call.window.width == 0 || call.window.height == 0 {
            // A pass may have any number of these alone.
            return (self.attend)(1);
        }
        let mut written = None;
        // What the shader record named last numbers vertices and instances from: every
        // primitive after it is drawn by it until another is named.
        let mut numbered = None;
        for counts in counts {
            (self.attend)(1)?;
            let counts = counts?;
            let (held, noughts) = index.map_or((counts.positions, 0), |index| {
                index.reach(&counts, state.topology)
            });
            let counts = DrawCounts {
                positions: held + noughts,
                ..counts
            };
            if state.topology.primitives(counts.positions) == 0 || counts.instances == 0 {
                continue;
            }
            let once = if let Some(once) = &written {
                once
            } else {
                self.state(call).map_err(fault)?;
                self.draws = true;
                self.dirties[0] |= drawing.bins_dirty;
                self.dirties[1] |= drawing.draws_dirty;
                written.insert(self.once(call, &bound)?)
            };
            let vertex_base = if index.is_some() {
                counts.base_vertex.cast_unsigned()
            } else {
                counts.first
            };
            let bases = [vertex_base, counts.first_instance];
            if changes(&mut numbered, bases) {
                self.record(call, (once, &bound), bases)?;
            }
            self.vertices(call, (index, held), &counts)?;
        }
        Ok(())
    }

    /// Write what `call` writes once for every record.
    fn once<D: Descriptors>(
        &mut self,
        call: &Call<'d, '_>,
        bound: &impl Fn(&'d DrawProgram) -> D,
    ) -> Result<Once, Loss> {
        let drawing = call.drawing;
        self.data.align(RECORD_BYTES).map_err(fault)?;
        let mut records = [0; 3];
        for (at, program) in records.iter_mut().zip(drawing.programs()) {
            *at = self.data.address().map_err(fault)?;
            let descriptors = bound(program);
            for record in &program.records {
                let state = descriptors
                    .state(record.kind, record.binding, record.element)
                    .ok_or(Loss::Fault)?;
                let padding = [0; RECORD_BYTES as usize / 4 - STATE_WORDS];
                self.data
                    .words(state.into_iter().chain(padding))
                    .map_err(fault)?;
            }
        }
        let copy = self.data.address().map_err(fault)?;
        if drawing.copies_push {
            self.data.words(call.push.iter().copied()).map_err(fault)?;
        }
        let [_, _, states] = records;
        // Its fragments are numbered by nothing.
        let fragment = self.stream(call, (&drawing.fragment, states, copy), bound, [0; 2])?;
        Ok(Once {
            copy,
            records,
            fragment,
        })
    }

    /// Write the programs `call`'s vertices and instances numbered from `bases` are
    /// drawn by: its vertex stages' streams, its shader record, and the packet
    /// naming it.
    fn record<D: Descriptors>(
        &mut self,
        call: &Call<'d, '_>,
        (once, bound): (&Once, &impl Fn(&'d DrawProgram) -> D),
        bases: [u32; 2],
    ) -> Result<(), Loss> {
        let drawing = call.drawing;
        let [coordinate_states, vertex_states, _] = once.records;
        let coordinate = (&drawing.coordinate, coordinate_states, once.copy);
        let coordinate_uniforms = self.stream(call, coordinate, bound, bases)?;
        let vertex = (&drawing.vertex, vertex_states, once.copy);
        let vertex_uniforms = self.stream(call, vertex, bound, bases)?;
        let stage = |program: &DrawProgram, uniforms| {
            Ok(StageRecord {
                program: program.word(call.code)?,
                uniforms,
            })
        };
        let [coordinate_sectors, vertex_sectors] = drawing.sectors;
        let record = ShaderRecord {
            asked: drawing.asked,
            varyings: drawing.varyings,
            defaults: self.zeros,
            coordinate: VertexRecord {
                stage: stage(&drawing.coordinate, coordinate_uniforms)?,
                sectors: coordinate_sectors,
            },
            vertex: VertexRecord {
                stage: stage(&drawing.vertex, vertex_uniforms)?,
                sectors: vertex_sectors,
            },
            fragment: stage(&drawing.fragment, once.fragment)?,
        };
        self.data.align(SHADER_RECORD_ALIGNMENT).map_err(fault)?;
        let at = self.data.address().map_err(fault)?;
        let words = record.pack().map_err(fault)?;
        self.data
            .words(words.into_iter().chain(unread_attribute(self.zeros)))
            .map_err(fault)?;
        self.list.push(ShaderState(at)).map_err(fault)
    }

    /// The packets drawing `counts` of `call`, the first `held` of its indices
    /// those of `index` where it is given.
    fn vertices(
        &mut self,
        call: &Call<'d, '_>,
        (index, held): (Option<&Indices<'_, C>>, u32),
        counts: &DrawCounts,
    ) -> Result<(), Loss> {
        let topology = call.drawing.state.topology;
        let DrawCounts {
            first,
            positions,
            instances,
            ..
        } = *counts;
        let Some(index) = index else {
            let draw = VertexDraw {
                topology,
                count: positions,
            };
            return if instances == 1 {
                self.list.push(draw)
            } else {
                self.list.push(InstancedVertexDraw { draw, instances })
            }
            .map_err(fault);
        };
        let (buffer, first) = if held == positions {
            (index.buffer, first)
        } else {
            (self.past_end(index, held, counts)?, 0)
        };
        if changes(&mut self.stated.index, buffer) {
            self.list.push(buffer).map_err(fault)?;
        }
        let draw = IndexedDraw {
            topology,
            count: positions,
            format: index.format,
            restart: call.drawing.state.restart,
            offset: u32::try_from(index.bytes(first)).map_err(fault)?,
        };
        if instances == 1 {
            self.list.push(draw)
        } else {
            self.list.push(InstancedIndexedDraw { draw, instances })
        }
        .map_err(fault)
    }

    /// A list of its own for `counts`, which runs past `index`: the `held` of
    /// its indices `index` holds, then noughts.
    fn past_end(
        &mut self,
        index: &Indices<'_, C>,
        held: u32,
        counts: &DrawCounts,
    ) -> Result<IndexBuffer, Loss> {
        let size = u32::try_from(index.bytes(counts.positions)).map_err(|_| Loss::OutOfMemory)?;
        let start = index.offset + index.bytes(counts.first.min(index.held));
        let list = IndexList {
            memory: index.memory,
            held: start..start + index.bytes(held),
            size,
        };
        let address = (self.make_list)(list, self.attend)?;
        Ok(IndexBuffer { address, size })
    }

    /// Write the stream of `program`, one of `call`'s, its state records at
    /// `states` and its push constants' copy at `copy`, its vertices and
    /// instances numbered from `bases`: where it lies.
    fn stream<D: Descriptors>(
        &mut self,
        call: &Call<'d, '_>,
        (program, states, copy): (&'d DrawProgram, Address, Address),
        bound: &impl Fn(&'d DrawProgram) -> D,
        bases: [u32; 2],
    ) -> Result<Address, Loss> {
        let values = Values {
            call,
            descriptors: bound(program),
            records: (&program.records, states),
            copy,
            zeros: self.zeros,
            discard: self.discard,
            bases,
        };
        let at = self.data.address().map_err(fault)?;
        let mut lacks = false;
        let words = program.uniforms.iter().map(|&uniform| {
            let word = values.word(uniform);
            lacks |= word.is_none();
            word.unwrap_or(0)
        });
        self.data.words(words).map_err(fault)?;
        if lacks {
            Err(Loss::Fault)
        } else {
            Ok(at)
        }
    }

    /// State what `call` goes through where it is not what was stated last.
    fn state(&mut self, call: &Call<'d, '_>) -> Result<(), Unencodable> {
        let state = &call.drawing.state;
        let (list, stated) = (&mut self.list, &mut self.stated);
        if !stated
            .drawing
            .is_some_and(|last| ptr::eq(last, call.drawing))
        {
            list.bytes(&state.packed)?;
            stated.drawing = Some(call.drawing);
        }
        let mut stages = state.stages;
        if self.early.takes(state.depth) {
            stages = stages.with(Stages::EARLY_DEPTH);
            if state.depth.taken {
                stages = stages.with(Stages::EARLY_DEPTH_WRITE);
            }
        }
        let configuration = Configuration {
            stages,
            depth_compare: state.compare,
        };
        if changes(&mut stated.configuration, configuration) {
            list.push(configuration)?;
        }
        let reference = call.stencil_reference;
        if let Some(faces) = state.stencil {
            if changes(&mut stated.stencil, (faces, reference)) {
                let [front, back] = faces;
                let config = |faces, face| StencilConfig {
                    faces,
                    face,
                    reference,
                };
                if front == back {
                    list.push(config(Faces::Both, front))?;
                } else {
                    list.push(config(Faces::Front, front))?;
                    list.push(config(Faces::Back, back))?;
                }
            }
        }
        if let Some(normalised) = state.constant {
            let constant = call
                .blend_constant
                .map(|value| blend_constant(value, normalised));
            if changes(&mut stated.constant, constant) {
                list.push(BlendConstant(constant))?;
            }
        }
        if changes(&mut stated.window, call.window) {
            let side = |pixels: u32| u16::try_from(pixels).map_err(|_| Unencodable::Range);
            list.push(ClipWindow {
                x: side(call.window.x)?,
                y: side(call.window.y)?,
                width: side(call.window.width)?,
                height: side(call.window.height)?,
            })?;
        }
        if changes(&mut stated.viewport, call.viewport) {
            let view = View::of(&call.viewport);
            list.push(view.centre)?;
            list.push(view.depths)?;
            list.push(view.half)?;
            list.push(view.clip_depth)?;
        }
        Ok(())
    }
}

/// A viewport as its packets state it.
struct View {
    centre: ViewportCentre,
    depths: DepthRange,
    half: ClipperXy,
    clip_depth: ClipperZ,
}

impl View {
    fn of(viewport: &Viewport) -> Self {
        let centre = |start: f32, length: f32| {
            round_i32((f64::from(start) + f64::from(length) / 2.0) * SUB_UNITS)
        };
        let (near, far) = (f64::from(viewport.min_depth), f64::from(viewport.max_depth));
        let range = far - near;
        let scale = if fabs(range) >= LEAST_DEPTH_SCALE {
            range
        } else if range < 0.0 {
            -LEAST_DEPTH_SCALE
        } else {
            LEAST_DEPTH_SCALE
        };
        Self {
            centre: ViewportCentre {
                x: centre(viewport.x, viewport.width),
                y: centre(viewport.y, viewport.height),
            },
            depths: DepthRange {
                min: single(fmin(near, near + scale)),
                max: single(fmax(near, near + scale)),
            },
            half: ClipperXy {
                half_width: half(viewport.width),
                half_height: half(viewport.height),
            },
            clip_depth: ClipperZ {
                scale: single(scale),
                offset: viewport.min_depth,
            },
        }
    }
}

/// A channel of a blend constant holding `value`, from nought to one where
/// `normalised`.
fn blend_constant(value: f32, normalised: bool) -> f32 {
    if normalised {
        single(clamp(value.into(), 0.0, 1.0))
    } else {
        value
    }
}

/// Half of `length` pixels, in sub-units.
fn half(length: f32) -> f32 {
    single(f64::from(length) / 2.0 * SUB_UNITS)
}

/// What a stage's stream is written of: its draw, its descriptors, its state
/// records and where they lie, and what its vertices and instances are
/// numbered from.
struct Values<'v, D> {
    call: &'v Call<'v, 'v>,
    descriptors: D,
    records: (&'v [Record], Address),
    copy: Address,
    zeros: Address,
    discard: Address,
    bases: [u32; 2],
}

impl<D: Descriptors> Values<'_, D> {
    /// The word of `uniform`; `None` for one the draw does not supply.
    fn word(&self, uniform: Uniform) -> Option<u32> {
        let call = self.call;
        let viewport = &call.viewport;
        let attribute = |at: u32| call.attributes.elements.get(at as usize);
        Some(match uniform {
            Uniform::Constant(word) => word,
            Uniform::PushAddress => self.copy,
            Uniform::PushRange => call.drawing.push_bytes,
            Uniform::Scratch => call.scratch,
            Uniform::ScratchStride => call.drawing.scratch_bytes,
            Uniform::Discard => self.discard,
            Uniform::Texture { record, words } => {
                texture_word(record_address(self.records.1, record)?, words)
            }
            Uniform::VertexBase => self.bases[0],
            Uniform::InstanceBase => self.bases[1],
            Uniform::Attribute(at) => attribute(at)?.0,
            Uniform::AttributeLast(at) => attribute(at)?.1,
            Uniform::Zeros => self.zeros,
            Uniform::BoundOnBlocks => call.attributes.on_blocks.into(),
            Uniform::Viewport(term) => match term {
                ViewportTerm::XScale => half(viewport.width),
                ViewportTerm::YScale => half(viewport.height),
                ViewportTerm::ZScale => viewport.max_depth - viewport.min_depth,
                ViewportTerm::ZOffset => viewport.min_depth,
            }
            .to_bits(),
            Uniform::BlendConstant {
                channel,
                normalised,
            } => {
                let value = *call.blend_constant.get(usize::from(channel))?;
                blend_constant(value, normalised).to_bits()
            }
            Uniform::Push(_)
            | Uniform::Address { .. }
            | Uniform::Range { .. }
            | Uniform::Within { .. }
            | Uniform::Sampler { .. }
            | Uniform::View { .. } => {
                let beside = (self.records, self.zeros);
                given(uniform, &self.descriptors, call.push, beside)?
            }
            Uniform::Workgroups(_) | Uniform::WorkgroupBase(_) | Uniform::WorkgroupMemory => {
                return None;
            }
        })
    }
}

#[cfg(test)]
#[path = "pass_tests.rs"]
mod tests;
