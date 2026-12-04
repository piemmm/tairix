//! Parallel moves: the assignment an edge makes to its block's parameters,
//! or a call to its argument registers, every source read before any
//! destination is written, made a sequence of single moves.
//!
//! A move carries a run of words, and its source may lie inside another
//! move's destination — a part of a value read where it lies — so every back
//! end sequences through this one, those holding values several words wide
//! among them: this crate's, the software GPU device's and the V3D's.

use alloc::vec::Vec;

/// Where a move's words start: a class of places — a register file, a
/// frame's slots — and a word within it. Places of two classes never meet.
pub trait Place: Copy + Eq {
    /// The class it is in.
    fn class(self) -> u32;
    /// Its word within its class.
    fn word(self) -> u32;
}

/// One move of `words` words from `from` to `to`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Move<P> {
    /// Where the words are.
    pub from: P,
    /// Where they go.
    pub to: P,
    /// How many there are.
    pub words: u32,
}

/// Why a parallel move was not sequenced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Two destinations meet, a source crosses a destination's edge or meets
    /// its own destination, or the temporary meets a move's words.
    Overlap,
    /// The memory sequencing takes could not be had.
    OutOfMemory,
}

/// `moves` as a sequence of single moves that leaves each destination
/// holding what its source held before any was made, and no other place
/// changed but `temp`.
///
/// Destinations are disjoint, and each source lies wholly inside one
/// destination or meets none; a move of no words, or of a place onto itself,
/// is dropped. A cycle is broken through `temp` once nothing else can go, at
/// most one save a cycle, so `temp` meets no move's words for as many as the
/// longest move holds. Time is O(n log n) and memory O(n) in the moves.
///
/// # Errors
///
/// [`Refusal::Overlap`] for moves breaking those rules, and
/// [`Refusal::OutOfMemory`] where the memory it takes could not be had.
pub fn sequence<P: Place>(moves: &[Move<P>], temp: P) -> Result<Vec<Move<P>>, Refusal> {
    let mut kept = moves
        .iter()
        .filter(|m| m.words > 0 && m.from != m.to)
        .copied();
    let mut out = Vec::new();
    let (first, second) = (kept.next(), kept.next());
    let (Some(first), Some(second)) = (first, second) else {
        if let Some(m) = first {
            // A lone move can overwrite only its own source.
            if meets(m.from, m.words, m.to, m.words) || meets_temp(temp, m.words, &m) {
                return Err(Refusal::Overlap);
            }
            reserve(&mut out, 1)?;
            out.push(m);
        }
        return Ok(out);
    };
    let mut nodes = Vec::new();
    reserve(&mut nodes, moves.len())?;
    nodes.extend([first, second].into_iter().chain(kept).map(|m| Node {
        m,
        class: m.to.class(),
        word: m.to.word(),
        end: end(m.to, m.words),
        writer: None,
        readers: 0,
        made: false,
        next: None,
    }));
    let longest = nodes.iter().map(|node| node.m.words).max().unwrap_or(0);
    if nodes.iter().any(|node| meets_temp(temp, longest, &node.m)) {
        return Err(Refusal::Overlap);
    }
    // In destination order, so the destination a source lies in is found by
    // halves.
    nodes.sort_unstable_by_key(|node| (node.class, node.word));
    let meet = |pair: &[Node<P>]| matches!(pair, [a, b] if a.class == b.class && a.end > u64::from(b.word));
    if nodes.windows(2).any(meet) {
        return Err(Refusal::Overlap);
    }
    let mut ready = None;
    for index in 0..nodes.len() {
        let m = nodes.get(index).ok_or(Refusal::Overlap)?.m;
        let writer = holding(&nodes, m.from, m.words)?;
        if writer == Some(index) {
            return Err(Refusal::Overlap);
        }
        if let Some(node) = writer.and_then(|w| nodes.get_mut(w)) {
            node.readers += 1;
        }
        if let Some(node) = nodes.get_mut(index) {
            node.writer = writer;
        }
    }
    for index in (0..nodes.len()).rev() {
        if nodes.get(index).is_some_and(|node| node.readers == 0) {
            push(&mut nodes, &mut ready, index);
        }
    }
    // Room for every move and a save for each cycle, so no push grows it.
    reserve(&mut out, nodes.len() + nodes.len() / 2)?;
    let mut left = nodes.len();
    let mut first_left = 0;
    while left > 0 {
        let freed = if let Some(index) = pop(&nodes, &mut ready) {
            let node = nodes.get_mut(index).ok_or(Refusal::Overlap)?;
            out.push(node.m);
            node.made = true;
            left -= 1;
            node.writer
        } else {
            // Every move left still has a reader left, and each reads at most
            // one destination, so what is left is cycles: one move's source
            // saved and read from the temporary frees the move it read from.
            while nodes.get(first_left).is_some_and(|node| node.made) {
                first_left += 1;
            }
            let node = nodes.get_mut(first_left).ok_or(Refusal::Overlap)?;
            out.push(Move {
                from: node.m.from,
                to: temp,
                words: node.m.words,
            });
            node.m.from = temp;
            Some(node.writer.take().ok_or(Refusal::Overlap)?)
        };
        if let Some(writer) = freed {
            let node = nodes.get_mut(writer).ok_or(Refusal::Overlap)?;
            node.readers = node.readers.checked_sub(1).ok_or(Refusal::Overlap)?;
            if node.readers == 0 {
                push(&mut nodes, &mut ready, writer);
            }
        }
    }
    Ok(out)
}

/// A move not yet made, and its place in the order the moves are made in.
struct Node<P> {
    m: Move<P>,
    /// Its destination's class, first word and end.
    class: u32,
    word: u32,
    end: u64,
    /// The move it must precede, which writes where it reads.
    writer: Option<usize>,
    /// How many moves not yet made read its destination: no more than there
    /// are moves, so the count cannot overflow.
    readers: usize,
    made: bool,
    /// The move ready after it, where it is ready.
    next: Option<usize>,
}

/// `index` made ready: on top of the moves `ready` heads.
fn push<P>(nodes: &mut [Node<P>], ready: &mut Option<usize>, index: usize) {
    if let Some(node) = nodes.get_mut(index) {
        node.next = *ready;
        *ready = Some(index);
    }
}

/// The ready move on top, taken off.
fn pop<P>(nodes: &[Node<P>], ready: &mut Option<usize>) -> Option<usize> {
    let index = (*ready)?;
    *ready = nodes.get(index).and_then(|node| node.next);
    Some(index)
}

/// The move whose destination holds the `words` words from `place` among
/// `nodes`, in destination order, or `None` where no destination meets them.
fn holding<P: Place>(nodes: &[Node<P>], place: P, words: u32) -> Result<Option<usize>, Refusal> {
    let (class, word, last) = (place.class(), place.word(), end(place, words));
    let after = nodes.partition_point(|node| (node.class, node.word) <= (class, word));
    if let Some(index) = after.checked_sub(1) {
        let node = nodes.get(index).ok_or(Refusal::Overlap)?;
        if node.class == class && u64::from(word) < node.end {
            return if last <= node.end {
                Ok(Some(index))
            } else {
                Err(Refusal::Overlap)
            };
        }
    }
    match nodes.get(after) {
        Some(node) if node.class == class && u64::from(node.word) < last => Err(Refusal::Overlap),
        _ => Ok(None),
    }
}

/// The word past the `words` words from `place`.
fn end<P: Place>(place: P, words: u32) -> u64 {
    u64::from(place.word()) + u64::from(words)
}

/// Whether the temporary, `words` long, meets `m`'s source or destination.
fn meets_temp<P: Place>(temp: P, words: u32, m: &Move<P>) -> bool {
    meets(temp, words, m.from, m.words) || meets(temp, words, m.to, m.words)
}

/// Whether the `a_words` words from `a` and the `b_words` from `b` meet.
fn meets<P: Place>(a: P, a_words: u32, b: P, b_words: u32) -> bool {
    a.class() == b.class()
        && u64::from(a.word()) < end(b, b_words)
        && u64::from(b.word()) < end(a, a_words)
}

fn reserve<T>(list: &mut Vec<T>, count: usize) -> Result<(), Refusal> {
    list.try_reserve_exact(count)
        .map_err(|_| Refusal::OutOfMemory)
}

#[cfg(test)]
#[path = "moves_tests.rs"]
mod tests;
