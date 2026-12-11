//! PKZIP's imploding, zip's method 6, as PKWARE's APPNOTE.TXT 5.3
//! describes it: a sliding dictionary of 4 KiB or 8 KiB whose literals,
//! lengths and distances are coded under two or three Shannon-Fano trees
//! stored ahead of the stream. Decoded only; nothing has written it since
//! PKZIP 1.
//!
//! The trees are checked as they are built: every code is placed by
//! APPNOTE's construction, and a tree whose lengths would place a code
//! overlapping another, or past sixteen bits, is refused. A stream carries no
//! end; a member states its length, and the caller stops reading there.

use crate::bits::Bits;
use crate::Input;

/// The window an imploded member with a large dictionary needs: the most
/// workspace a [`Decoder`] takes.
pub const WINDOW: usize = 8192;
const SMALL_WINDOW: usize = 4096;
/// The longest code a tree may hold.
const LONGEST: usize = 16;
/// The length symbol that is followed by eight more bits of length.
const LONG_LENGTH: u32 = 63;

/// How a member was imploded: its general purpose flags' bits 1 and 2.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Flags {
    /// An 8 KiB dictionary rather than 4 KiB.
    pub large_window: bool,
    /// Three trees, literals coded under the first, rather than two.
    pub literal_tree: bool,
}

/// Why a stream was refused.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Error {
    /// A tree or a code out of shape.
    Corrupt,
    /// Workspace short of the dictionary.
    WorkspaceTooSmall,
}

/// A Shannon-Fano tree of up to `N` symbols, its codes as APPNOTE builds
/// them: the symbols by length, the stored order kept within one, and for
/// each length where its codes start, how many there are, and where its
/// symbols start among them.
struct Tree<const N: usize> {
    sorted: [u8; N],
    first: [u16; LONGEST + 1],
    count: [u16; LONGEST + 1],
    start: [u16; LONGEST + 1],
}

impl<const N: usize> Tree<N> {
    /// The tree stored next in `input`: a byte giving the bytes that follow,
    /// less one, each a run of symbols of one length — the high nibble the
    /// run less one, the low the length less one.
    fn read(input: &mut dyn Input) -> Result<Option<Self>, Error> {
        let Some(bytes) = input.byte() else {
            return Ok(None);
        };
        let mut lengths = [0u8; N];
        let mut symbols = 0;
        for _ in 0..=bytes {
            let Some(run) = input.byte() else {
                return Ok(None);
            };
            let (times, length) = (usize::from(run >> 4) + 1, (run & 0xF) + 1);
            let slots = lengths
                .get_mut(symbols..symbols + times)
                .ok_or(Error::Corrupt)?;
            slots.fill(length);
            symbols += times;
        }
        if symbols != N {
            return Err(Error::Corrupt);
        }
        Self::built(&lengths).map(Some)
    }

    /// The tree whose symbols have `lengths`, each one to sixteen bits.
    fn built(lengths: &[u8; N]) -> Result<Self, Error> {
        let mut count = [0u16; LONGEST + 1];
        for &length in lengths {
            count[usize::from(length)] += 1;
        }
        let mut start = [0u16; LONGEST + 1];
        let mut placed = 0u16;
        for (at, &here) in start.iter_mut().zip(&count).skip(1) {
            *at = placed;
            placed += here;
        }
        let mut sorted = [0u8; N];
        let mut next = start;
        for (symbol, &length) in (0..=u8::MAX).zip(lengths) {
            let at = &mut next[usize::from(length)];
            sorted[usize::from(*at)] = symbol;
            *at += 1;
        }
        // APPNOTE 5.3.8: from the longest code down, each code the last
        // plus the step of its length; the first placed of a length is its
        // highest-placed symbol's.
        let mut first = [0u16; LONGEST + 1];
        let (mut code, mut step, mut last) = (0u32, 0u32, 0usize);
        for &symbol in sorted.iter().rev() {
            code += step;
            let length = usize::from(lengths[usize::from(symbol)]);
            if length != last {
                last = length;
                step = 1 << (LONGEST - length);
                if code % step != 0 {
                    return Err(Error::Corrupt);
                }
                first[length] =
                    u16::try_from(code >> (LONGEST - length)).map_err(|_| Error::Corrupt)?;
            }
            if code + step > 1 << LONGEST {
                return Err(Error::Corrupt);
            }
        }
        Ok(Self {
            sorted,
            first,
            count,
            start,
        })
    }

    /// The next symbol coded in `input`; none where the input ends first.
    fn decode(&self, bits: &mut Bits, input: &mut dyn Input) -> Result<Option<u32>, Error> {
        let mut code = 0u32;
        for length in 1..=LONGEST {
            let Some(bit) = bits.take(input, 1) else {
                return Ok(None);
            };
            code = code << 1 | bit;
            let (first, count) = (u32::from(self.first[length]), u32::from(self.count[length]));
            if count != 0 && (first..first + count).contains(&code) {
                let last = u32::from(self.start[length]) + count - 1;
                let at = usize::try_from(last - (code - first)).map_err(|_| Error::Corrupt)?;
                return Ok(Some(u32::from(self.sorted[at])));
            }
        }
        Err(Error::Corrupt)
    }
}

/// The trees a stream opens with.
struct Trees {
    literal: Option<Tree<256>>,
    length: Tree<64>,
    distance: Tree<64>,
}

/// A streaming decoder of one imploded member over the window workspace `W`
/// its flags need: [`WINDOW`] bytes for a large dictionary, half that for a
/// small one.
pub struct Decoder<W> {
    window: W,
    mask: usize,
    flags: Flags,
    trees: Option<Trees>,
    bits: Bits,
    /// The bytes decoded so far.
    at: usize,
    /// A copy under way: how far back it reads, and the bytes it has left.
    copying: Option<(usize, u32)>,
}

impl<W: AsMut<[u8]>> Decoder<W> {
    /// A decoder of a member imploded as `flags` says, its window cleared:
    /// what lies before a stream's start reads as zeros.
    ///
    /// # Errors
    ///
    /// [`Error::WorkspaceTooSmall`] for a window short of the dictionary.
    pub fn new(mut window: W, flags: Flags) -> Result<Self, Error> {
        let size = if flags.large_window {
            WINDOW
        } else {
            SMALL_WINDOW
        };
        let held = window.as_mut();
        if held.len() < size {
            return Err(Error::WorkspaceTooSmall);
        }
        held[..size].fill(0);
        Ok(Self {
            window,
            mask: size - 1,
            flags,
            trees: None,
            bits: Bits::default(),
            at: 0,
            copying: None,
        })
    }

    /// Decode into `out` from `input`, answering how many bytes it made:
    /// fewer only where the input ends.
    ///
    /// # Errors
    ///
    /// [`Error::Corrupt`] for a tree or code out of shape.
    pub fn read(&mut self, input: &mut dyn Input, out: &mut [u8]) -> Result<usize, Error> {
        if self.trees.is_none() {
            let Some(trees) = self.read_trees(input)? else {
                return Ok(0);
            };
            self.trees = Some(trees);
        }
        let mut made = 0;
        while made < out.len() {
            if let Some((back, left)) = self.copying {
                let byte = self.window.as_mut()[self.at.wrapping_sub(back) & self.mask];
                out[made] = self.put(byte);
                made += 1;
                self.copying = (left > 1).then_some((back, left - 1));
                continue;
            }
            match self.next(input)? {
                Some(Step::Literal(byte)) => {
                    out[made] = self.put(byte);
                    made += 1;
                }
                Some(Step::Copy { back, length }) => self.copying = Some((back, length)),
                None => break,
            }
        }
        Ok(made)
    }

    fn read_trees(&mut self, input: &mut dyn Input) -> Result<Option<Trees>, Error> {
        let literal = if self.flags.literal_tree {
            let Some(tree) = Tree::read(input)? else {
                return Ok(None);
            };
            Some(tree)
        } else {
            None
        };
        let (Some(length), Some(distance)) = (Tree::read(input)?, Tree::read(input)?) else {
            return Ok(None);
        };
        Ok(Some(Trees {
            literal,
            length,
            distance,
        }))
    }

    /// The next literal or copy the stream codes; none where it ends first.
    fn next(&mut self, input: &mut dyn Input) -> Result<Option<Step>, Error> {
        let Some(trees) = &self.trees else {
            return Err(Error::Corrupt);
        };
        let Some(literal) = self.bits.take(input, 1) else {
            return Ok(None);
        };
        if literal == 1 {
            let byte = match &trees.literal {
                Some(tree) => tree.decode(&mut self.bits, input)?,
                None => self.bits.take(input, 8),
            };
            return byte
                .map(|byte| {
                    u8::try_from(byte)
                        .map(Step::Literal)
                        .map_err(|_| Error::Corrupt)
                })
                .transpose();
        }
        let low_bits = if self.flags.large_window { 7 } else { 6 };
        let least = if self.flags.literal_tree { 3 } else { 2 };
        let Some(low) = self.bits.take(input, low_bits) else {
            return Ok(None);
        };
        let Some(high) = trees.distance.decode(&mut self.bits, input)? else {
            return Ok(None);
        };
        let Some(symbol) = trees.length.decode(&mut self.bits, input)? else {
            return Ok(None);
        };
        let extra = if symbol == LONG_LENGTH {
            let Some(extra) = self.bits.take(input, 8) else {
                return Ok(None);
            };
            extra
        } else {
            0
        };
        let distance = usize::try_from(high << low_bits | low).map_err(|_| Error::Corrupt)?;
        Ok(Some(Step::Copy {
            back: distance + 1,
            length: symbol + least + extra,
        }))
    }

    /// `byte` laid in the window as the next decoded.
    fn put(&mut self, byte: u8) -> u8 {
        self.window.as_mut()[self.at & self.mask] = byte;
        self.at = self.at.wrapping_add(1);
        byte
    }
}

/// What the stream codes next.
enum Step {
    Literal(u8),
    Copy { back: usize, length: u32 },
}

#[cfg(test)]
#[path = "implode_tests.rs"]
mod tests;
