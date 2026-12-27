//! The model's binner: a binning list's packets taken in turn, each draw's
//! vertices placed by its coordinate stage under the state stated by then,
//! and its primitives written into the lists of the tiles they may reach, out
//! of the memory the binner is given.

use alloc::vec;
use alloc::vec::Vec;

use tairix_gpu::{IndexFormat, Topology};

use super::draw::{Drawn, Stated};
use super::{Breach, State, TileMemory};
use crate::cl::{
    Address, Binning, IndexBuffer, IndexedDraw, InstancedIndexedDraw, InstancedVertexDraw, Packet,
    TileContents, VertexDraw,
};
use crate::frame::{Tiling, CHUNK_BYTES, INITIAL_BLOCK, LIST_BLOCK};
use crate::info::MAX_DRAW_INDEX;
use crate::regs;

/// The most vertices a draw's packet counts: the numbers of those an index
/// names are as many bits.
const MOST_VERTICES: u32 = MAX_DRAW_INDEX + 1;

/// About what a primitive takes of each tile's list it is written into, and
/// what a draw's state takes of one its first primitive reaches. What the
/// binner writes is not documented, so these only make a frame of many ask for
/// memory, as one does.
const PRIMITIVE_BYTES: u32 = 4;
const STATE_BYTES: u32 = 64;

/// What a binning wrote.
pub(super) struct Binned {
    pub(super) tile_alloc: Address,
    /// Every span of memory its lists and its tiles' state may lie in.
    pub(super) lists: Vec<(Address, u32)>,
    pub(super) tiling: Tiling,
    pub(super) contents: TileContents,
    pub(super) draws: Vec<Drawn>,
}

/// A binning waiting for memory.
pub(super) struct Waiting {
    binned: Binned,
    /// The times it has asked.
    asks: u8,
    /// The bytes its lists take, and those it has been given.
    takes: u64,
    given: u64,
}

/// Where a draw's vertices' numbers come from.
#[derive(Copy, Clone)]
enum Numbers {
    /// So many, from nought.
    Counted(u32),
    /// The index buffer.
    Indexed(IndexedDraw),
}

impl State {
    /// Bin the list between `start` and `end` into `tile`.
    pub(super) fn bin_list(&mut self, (start, end): (Address, Address), tile: TileMemory) {
        if tile.held_pool != 0 {
            self.breach(Breach::StalePool);
        }
        let binned = self
            .packets(start, end)
            .and_then(|packets| self.bin(&packets, tile));
        match binned {
            Ok((binned, takes)) => self.fill(Waiting {
                binned,
                asks: 0,
                takes: takes.max(self.knobs.lists_bytes.into()),
                given: tile.alloc_bytes.into(),
            }),
            Err(breach) => {
                self.breach(breach);
                self.raise(regs::INT_FLDONE);
            }
        }
    }

    /// The waiting binning resumes with `bytes` of overflow pool at `pool`.
    pub(super) fn overflow(&mut self, pool: Address, bytes: u32) {
        let Some(mut waiting) = self.waiting.take() else {
            return;
        };
        if bytes < CHUNK_BYTES || !self.holds_lists(pool, bytes) {
            self.breach(Breach::TileMemory);
        }
        waiting.binned.lists.push((pool, bytes));
        self.counts.overflows += 1;
        self.fill(Waiting {
            given: waiting.given + u64::from(bytes / CHUNK_BYTES * CHUNK_BYTES),
            ..waiting
        });
    }

    /// Whether the current domain holds the `bytes` at `at` that tiles' lists
    /// are written into, and what the list executor fetches past the last.
    fn holds_lists(&mut self, at: Address, bytes: u32) -> bool {
        self.bins_into(at, bytes.into())
            && at
                .checked_add(bytes)
                .is_some_and(|end| self.holds_prefetch(end))
    }

    /// End `waiting`'s binning where it lacks no memory, or ask for more.
    fn fill(&mut self, waiting: Waiting) {
        if self.knobs.hang {
            return;
        }
        let left = waiting.given.checked_sub(waiting.takes);
        let left = left.filter(|_| waiting.asks >= self.knobs.out_of_memory);
        let Some(left) = left else {
            self.waiting = Some(Waiting {
                asks: waiting.asks.saturating_add(1),
                ..waiting
            });
            self.raise(regs::INT_OUTOMEM);
            return;
        };
        let left = u32::try_from(left).unwrap_or(u32::MAX);
        self.core.insert(regs::PTB_BPCS.offset, left);
        let lists = waiting.binned.tile_alloc;
        self.binned.insert(lists, waiting.binned);
        self.raise(regs::INT_FLDONE);
    }

    /// What binning the list of `packets` into `tile` writes, and the bytes its
    /// tiles' lists take.
    fn bin(&mut self, packets: &[Packet], tile: TileMemory) -> Result<(Binned, u64), Breach> {
        let [Packet::OneLayer, Packet::Binning(binning), Packet::FlushVcdCache, Packet::StartTileBinning, list @ .., Packet::Flush] =
            packets
        else {
            return Err(Breach::List);
        };
        let Binning {
            width,
            height,
            contents,
            initial_block: INITIAL_BLOCK,
            block: LIST_BLOCK,
        } = *binning
        else {
            return Err(Breach::List);
        };
        let tiling = Tiling::new(width, height, contents).ok_or(Breach::List)?;
        let given = tile.alloc_bytes >= tiling.tile_alloc_bytes()
            && self.holds_lists(tile.alloc, tile.alloc_bytes)
            && tile.state & regs::QTS_ENABLE != 0
            && self.bins_into(
                tile.state & !regs::QTS_ENABLE,
                u64::from(tiling.tile_state_bytes()),
            );
        if !given {
            self.breach(Breach::TileMemory);
        }
        let mut stated = Stated::default();
        let mut indices = None;
        let mut draws = Vec::new();
        for packet in list {
            let (topology, numbers, instances) = match *packet {
                Packet::VertexDraw(VertexDraw { topology, count }) => {
                    (topology, Numbers::Counted(count), 1)
                }
                Packet::InstancedVertexDraw(InstancedVertexDraw {
                    draw: VertexDraw { topology, count },
                    instances,
                }) => (topology, Numbers::Counted(count), instances),
                Packet::IndexedDraw(draw) => (draw.topology, Numbers::Indexed(draw), 1),
                Packet::InstancedIndexedDraw(InstancedIndexedDraw { draw, instances }) => {
                    (draw.topology, Numbers::Indexed(draw), instances)
                }
                Packet::IndexBuffer(buffer) => {
                    indices = Some(buffer);
                    continue;
                }
                ref state => {
                    stated.take(state)?;
                    continue;
                }
            };
            let made = self
                .numbered(numbers, indices)
                .and_then(|positions| self.drawn(&stated, topology, &positions, instances));
            match made {
                Ok(draw) => draws.push(draw),
                Err(breach) => self.breach(breach),
            }
        }
        let takes = takes(&draws, &tiling);
        self.counts.draws += u32::try_from(draws.len()).unwrap_or(u32::MAX);
        let early = draws.iter().filter(|draw| draw.uses_early_depth());
        self.counts.early_draws += u32::try_from(early.count()).unwrap_or(u32::MAX);
        Ok((
            Binned {
                tile_alloc: tile.alloc,
                lists: vec![
                    (tile.alloc, tile.alloc_bytes),
                    (tile.state & !regs::QTS_ENABLE, tiling.tile_state_bytes()),
                ],
                tiling,
                contents,
                draws,
            },
            takes,
        ))
    }

    /// The vertex each position of a draw names, `None` where an index starts
    /// its strip or fan afresh: one past what the hardware counts names what its
    /// low bits do.
    fn numbered(
        &mut self,
        numbers: Numbers,
        buffer: Option<IndexBuffer>,
    ) -> Result<Vec<Option<u32>>, Breach> {
        let draw = match numbers {
            Numbers::Counted(count) if count <= MOST_VERTICES => {
                return Ok((0..count).map(Some).collect());
            }
            Numbers::Counted(_) => return Err(Breach::List),
            Numbers::Indexed(draw) => draw,
        };
        let IndexBuffer { address, size } = buffer.ok_or(Breach::Unstated)?;
        let held = match size {
            0 => Vec::new(),
            _ => self.bytes_at(address, u64::from(size))?,
        };
        let (bytes, all) = match draw.format {
            IndexFormat::U16 => (2, u32::from(u16::MAX)),
            IndexFormat::U32 => (4, u32::MAX),
        };
        let first = draw.offset as usize;
        (0..draw.count as usize)
            .map(|at| {
                let from = first + at * bytes;
                let index = held.get(from..from + bytes).ok_or(Breach::PastIndices)?;
                let index = index
                    .iter()
                    .rev()
                    .fold(0, |word, &byte| word << 8 | u32::from(byte));
                Ok((!draw.restart || index != all).then_some(index & (MOST_VERTICES - 1)))
            })
            .collect()
    }
}

/// The bytes `draws`' lists take: every tile's first block, whatever is drawn,
/// and then blocks a chunk of them at a time.
fn takes(draws: &[Drawn], tiling: &Tiling) -> u64 {
    let mut lists = vec![0u32; tiling.tiles() as usize];
    for draw in draws {
        let mut reached = vec![false; lists.len()];
        draw.reach(|columns, rows| {
            let across = columns.start / tiling.tile_width..columns.end.div_ceil(tiling.tile_width);
            for row in rows.start / tiling.tile_height..rows.end.div_ceil(tiling.tile_height) {
                for column in across.clone() {
                    let at = (row * tiling.tiles_x + column) as usize;
                    let state = if core::mem::replace(&mut reached[at], true) {
                        0
                    } else {
                        STATE_BYTES
                    };
                    lists[at] = lists[at].saturating_add(PRIMITIVE_BYTES + state);
                }
            }
        });
    }
    let blocks = lists.iter().fold(0u64, |blocks, &bytes| {
        let past = bytes.saturating_sub(INITIAL_BLOCK.bytes());
        blocks + u64::from(past.div_ceil(LIST_BLOCK.bytes()))
    });
    let chunk = u64::from(CHUNK_BYTES);
    let first = u64::from(tiling.tiles() * INITIAL_BLOCK.bytes());
    first.next_multiple_of(chunk) + (blocks * u64::from(LIST_BLOCK.bytes())).next_multiple_of(chunk)
}

/// The vertices `positions` name, each once in the order first named, and the
/// primitives of `topology` each run of them makes, by its corners' places
/// among those vertices: a line's second corner twice, a point's one thrice.
pub(super) fn assembled(
    topology: Topology,
    positions: &[Option<u32>],
) -> (Vec<u32>, Vec<[u32; 3]>) {
    let mut places = alloc::collections::BTreeMap::new();
    let mut numbers = Vec::new();
    let mut primitives = Vec::new();
    for run in positions.split(Option::is_none) {
        let slots: Vec<u32> = run
            .iter()
            .flatten()
            .map(|&number| {
                *places.entry(number).or_insert_with(|| {
                    numbers.push(number);
                    u32::try_from(numbers.len() - 1).unwrap_or(u32::MAX)
                })
            })
            .collect();
        let length = u32::try_from(slots.len()).unwrap_or(u32::MAX);
        for primitive in 0..topology.primitives(length) {
            let (corners, used) = topology.corners(primitive);
            primitives.push(core::array::from_fn(|corner| {
                slots[corners[corner.min(used - 1)] as usize]
            }));
        }
    }
    (numbers, primitives)
}
