use alloc::vec;
use alloc::vec::Vec;

use tairix_mix::mix64;

use super::{Dominators, Fault, Graph, NONE};

/// The tree of `n` nodes `edges` lead between, from `root`.
fn tree(n: usize, edges: &[(u32, u32)], root: u32) -> Dominators {
    let graph = Graph::of(n, edges.iter().copied()).expect("a graph");
    let back = graph.reversed().expect("reversed");
    Dominators::of(&graph, &back, root).expect("a tree")
}

/// Which of `n` nodes `root` reaches by `edges` past no `without`.
fn reached(n: usize, edges: &[(u32, u32)], root: u32, without: u32) -> Vec<bool> {
    let mut reached = vec![false; n];
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        if node == without || core::mem::replace(&mut reached[node as usize], true) {
            continue;
        }
        pending.extend(
            edges
                .iter()
                .filter(|edge| edge.0 == node)
                .map(|edge| edge.1),
        );
    }
    reached
}

/// One node dominates another exactly where no way from the root reaches that without it, on
/// every sort of graph: forward, with loops, with nodes nothing reaches and edges twice over.
#[test]
fn one_dominates_another_where_no_way_goes_round_it() {
    let mut key = 0u64;
    let mut draw = |below: u32| {
        key += 1;
        u32::try_from(mix64(key) % u64::from(below)).expect("small")
    };
    let mut apart = 0;
    for _ in 0..2_000 {
        let n = 1 + draw(11);
        let edges: Vec<(u32, u32)> = (0..draw(3 * n)).map(|_| (draw(n), draw(n))).collect();
        let (nodes, root) = (n as usize, draw(n));
        let tree = tree(nodes, &edges, root);
        let all = reached(nodes, &edges, root, NONE);
        for a in 0..n {
            assert_eq!(tree.reaches(a), all[a as usize], "{a} of {edges:?}");
            let rest = reached(nodes, &edges, root, a);
            for b in 0..n {
                let both = all[a as usize] && all[b as usize];
                let dominated = both && !rest[b as usize];
                assert_eq!(
                    tree.dominates(a, b),
                    dominated,
                    "{a} over {b} from {root} of {edges:?}"
                );
                assert_eq!(tree.strictly_dominates(a, b), dominated && a != b);
                apart += u32::from(both && !dominated);
            }
        }
        // The nearest of those that do is the last of them on any way.
        for b in (0..n).filter(|&b| all[b as usize]) {
            let nearest = (0..n).filter(|&a| tree.strictly_dominates(a, b));
            let nearest =
                nearest.max_by_key(|&a| (0..n).filter(|&over| tree.dominates(over, a)).count());
            assert_eq!(tree.idom(b), nearest, "{b} from {root} of {edges:?}");
        }
        let order = tree.preorder();
        assert_eq!(order.len(), all.iter().filter(|&&reached| reached).count());
        for (at, &node) in order.iter().enumerate() {
            let over = tree.idom(node);
            assert!(over.is_none_or(|over| order[..at].contains(&over)));
        }
    }
    assert!(apart > 10_000, "{apart}");
}

/// A graph as long as a program may be costs no stack, and one of a loop many blocks leave,
/// which an iterative method walks over and over, no more than its length.
#[test]
fn a_long_graph_and_a_loop_left_from_everywhere_are_walked_once() {
    const LONG: u32 = if cfg!(miri) { 400 } else { 200_000 };
    let chain: Vec<(u32, u32)> = (1..LONG).map(|node| (node - 1, node)).collect();
    let tree = tree(LONG as usize, &chain, 0);
    assert!(tree.dominates(1, LONG - 1) && !tree.dominates(LONG - 1, 1));
    assert_eq!(tree.idom(LONG - 1), Some(LONG - 2));
    // Each block goes on to the next or leaves for the last, which the first goes before.
    let mut left = chain;
    left.extend((1..LONG - 2).map(|node| (node, LONG - 1)));
    left.push((LONG - 2, 1));
    let tree = self::tree(LONG as usize, &left, 0);
    assert_eq!(tree.idom(LONG - 1), Some(1));
    assert_eq!(tree.idom(LONG - 2), Some(LONG - 3));
}

/// A tree is made of a graph and its own predecessors: those of one of more nodes, or of
/// fewer, name what it has not.
#[test]
fn another_graph_s_predecessors_are_refused() {
    let ring = |n: u32| Graph::of(n as usize, (0..n).map(|k| (k, (k + 1) % n))).expect("a graph");
    let graph = ring(4);
    for n in [3, 4, 5] {
        let predecessors = ring(n).reversed().expect("reversed");
        let tree = Dominators::of(&graph, &predecessors, 0).map(drop);
        let expected = if n == 4 { Ok(()) } else { Err(Fault::Stray) };
        assert_eq!(tree, expected, "{n}");
    }
}

/// An edge naming no node is refused, and a graph of no nodes has a tree of none.
#[test]
fn a_stray_edge_is_refused() {
    for stray in [(0, 3), (3, 0), (NONE, 0)] {
        let refused = Graph::of(3, [(0, 1), stray].into_iter());
        assert_eq!(refused.map(|graph| graph.len()), Err(Fault::Stray));
    }
    let none = tree(0, &[], 0);
    assert!(!none.reaches(0) && none.preorder().is_empty() && none.idom(0).is_none());
    assert!(Graph::default().is_empty());
}

/// A graph's lists hold each node's successors in the order they were given, and a graph
/// reversed each one's predecessors once, ascending.
#[test]
fn a_graph_s_lists_are_what_it_was_given() {
    let edges = [(2, 0), (0, 2), (0, 1), (2, 0), (1, 0), (0, 2)];
    let graph = Graph::of(3, edges.into_iter()).expect("a graph");
    assert_eq!(graph.len(), 3);
    assert_eq!(graph.successors(0), [2, 1, 2]);
    assert_eq!(graph.successors(2), [0, 0]);
    assert!(graph.successors(3).is_empty() && graph.successors(NONE).is_empty());
    let back = graph.reversed().expect("reversed");
    assert_eq!(back.successors(0), [1, 2]);
    assert_eq!(back.successors(2), [0]);
}
