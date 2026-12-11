use alloc::vec::Vec;

use super::*;
use crate::c::testing::{Client, HEAP, STATICS};
use crate::kernel::statics::at as kernel_at;

/// A free block's size word.
const fn freed(size: u32) -> u32 {
    size | FREE
}

fn client() -> Client {
    Client::with_heap()
}

fn header(client: &mut Client, data: u32) -> [u32; 2] {
    [client.word(data - 8), client.word(data - 4)]
}

fn heap_word(client: &mut Client, at: u32) -> u32 {
    client.word(STATICS + at)
}

fn free_count(client: &mut Client) -> i32 {
    heap_word(client, at::HEAP_FREE).cast_signed()
}

/// The chain's first piece.
fn front(client: &mut Client) -> u32 {
    heap_word(client, at::HEAP_BINS)
}

fn bin(client: &mut Client, size: u32) -> u32 {
    heap_word(client, at::HEAP_BINS + size)
}

/// The block ending the heap's last region.
fn end(client: &mut Client) -> u32 {
    heap_word(client, at::HEAP_END)
}

fn kernel_top(client: &mut Client) -> u32 {
    client.word(STATICS + kernel_at::HEAP)
}

/// Each piece of the chain in turn: its header's address and size word.
fn chain(client: &mut Client) -> Vec<(u32, u32)> {
    let mut pieces = Vec::new();
    let mut piece = front(client);
    while piece != 0 && pieces.len() < 16 {
        pieces.push((piece, client.word(piece + 4)));
        piece = client.word(piece + 8);
    }
    pieces
}

/// A block of `size`, one in use after it so no merge reaches past it.
fn guarded(client: &mut Client, size: u32) -> u32 {
    let data = client.answer(malloc, &[size]);
    client.answer(malloc, &[4]);
    data
}

/// The chain's first piece filled by a block leaving `left` bytes of it,
/// its header counted.
fn fill_leaving(client: &mut Client, left: u32) -> u32 {
    let piece = front(client);
    let room = header(client, piece + HEADER)[1] & SIZE_BITS;
    client.answer(malloc, &[room - left])
}

/// The heap settled as `_main` settles it.
fn settle(client: &mut Client) {
    let mut os = client.session.kernel.os();
    settle_base(&mut os, Statics::of_base(STATICS)).expect("settled");
}

/// A settled heap whose chain is a large piece then one of 64 bytes at its
/// top, with a block of 8 in its bin, which lies before the heap's base:
/// the block, and the two pieces.
fn two_piece_chain(client: &mut Client) -> (u32, u32, u32) {
    let eight = client.answer(malloc, &[8]);
    settle(client);
    let large = client.answer(malloc, &[5100]);
    client.answer(malloc, &[600]);
    fill_leaving(client, 72);
    client.call(free, &[large]);
    assert_eq!(client.answer(malloc, &[1000]), large, "merged and carved");
    client.call(free, &[eight]);
    let pieces = chain(client);
    assert_eq!(
        pieces.iter().map(|&(_, word)| word).collect::<Vec<_>>(),
        [freed(4092), freed(64)]
    );
    (eight, pieces[0].0, pieces[1].0)
}

#[test]
fn sizes_are_words_four_bytes_at_least_and_blocks_follow_their_headers() {
    let mut client = client();
    let mut expected = HEAP + 8;
    for (n, size) in [
        (0, 4),
        (1, 4),
        (4, 4),
        (5, 8),
        (7, 8),
        (9, 12),
        (13, 16),
        (17, 20),
        (100, 100),
    ] {
        let data = client.answer(malloc, &[n]);
        assert_eq!(data, expected, "malloc({n})");
        assert_eq!(header(&mut client, data), [GUARD, size], "malloc({n})");
        expected = data + size + 8;
    }
}

#[test]
fn a_freed_block_of_up_to_60_bytes_is_binned_last_in_first_out_a_larger_one_only_counted() {
    let mut client = client();
    let blocks: Vec<u32> = (0..5).map(|_| client.answer(malloc, &[16])).collect();
    let (b, d) = (blocks[1], blocks[3]);
    client.call(free, &[b]);
    client.call(free, &[d]);
    assert_eq!(header(&mut client, d), [GUARD, freed(16)]);
    assert_eq!(bin(&mut client, 16), d - 8, "the last freed heads its bin");
    assert_eq!(client.word(d), b - 8, "its first word the link");
    assert_eq!(client.answer(malloc, &[16]), d);
    assert_eq!(client.answer(malloc, &[16]), b);
    assert_eq!(
        client.answer(malloc, &[16]),
        blocks[4] + 24,
        "nothing binned: the chain"
    );
    let sixty = guarded(&mut client, 60);
    let sixty_four = guarded(&mut client, 64);
    let counted = free_count(&mut client);
    client.call(free, &[sixty]);
    client.call(free, &[sixty_four]);
    assert_eq!(free_count(&mut client), counted + 124, "both counted");
    assert_eq!(bin(&mut client, 60), sixty - 8);
    assert_eq!(header(&mut client, sixty_four), [GUARD, freed(64)]);
    let carved = front(&mut client) + 8;
    assert_eq!(
        client.answer(malloc, &[64]),
        carved,
        "a block over 60 bytes waits for a merge"
    );
    assert_eq!(client.answer(malloc, &[60]), sixty);
}

#[test]
fn a_small_request_takes_the_first_larger_bin_s_block_whole() {
    let mut client = client();
    let twelve = guarded(&mut client, 12);
    let sixty = guarded(&mut client, 60);
    client.call(free, &[twelve]);
    client.call(free, &[sixty]);
    let counted = free_count(&mut client);
    assert_eq!(client.answer(malloc, &[8]), twelve);
    assert_eq!(header(&mut client, twelve), [GUARD, 12]);
    assert_eq!(client.answer(malloc, &[8]), sixty);
    assert_eq!(header(&mut client, sixty), [GUARD, 60], "never split");
    assert_eq!(free_count(&mut client), counted - 72);
}

#[test]
fn a_block_carved_from_a_piece_takes_what_would_be_too_little_for_a_piece() {
    let mut client = client();
    let bytes = end(&mut client) - front(&mut client);
    let data = fill_leaving(&mut client, 68);
    assert_eq!(header(&mut client, data), [GUARD, bytes - HEADER]);
    assert!(chain(&mut client).is_empty(), "the chain emptied");
    assert_eq!(free_count(&mut client), 0);
    let mut client = self::client();
    let data = fill_leaving(&mut client, 72);
    assert_eq!(header(&mut client, data), [GUARD, bytes - 72 - HEADER]);
    assert_eq!(
        chain(&mut client),
        [(data + bytes - 72 - HEADER, freed(64))],
        "a piece of 72 bytes left"
    );
    assert_eq!(free_count(&mut client), 64);
}

#[test]
fn once_main_has_settled_the_heap_a_small_request_is_carved_from_the_top_of_the_last_piece() {
    let mut client = client();
    client.answer(malloc, &[16]);
    settle(&mut client);
    let piece = front(&mut client);
    let room = header(&mut client, piece + HEADER)[1] & SIZE_BITS;
    let top = end(&mut client);
    let small = client.answer(malloc, &[16]);
    assert_eq!(small, top - 16, "from the top");
    assert_eq!(header(&mut client, small), [GUARD, 16]);
    assert_eq!(
        chain(&mut client),
        [(piece, freed(room - 24))],
        "the piece kept its place"
    );
    assert_eq!(free_count(&mut client), (room - 24).cast_signed());
    let most = client.answer(malloc, &[512]);
    assert_eq!(most, small - HEADER - 512, "the largest from the top");
    assert_eq!(
        client.answer(malloc, &[513]),
        piece + HEADER,
        "a larger one from the start"
    );
    client.call(free, &[small]);
    assert_eq!(
        client.answer(malloc, &[12]),
        small,
        "the bins before the chain"
    );
}

#[test]
fn a_carve_from_the_top_takes_the_last_piece_it_fits_binning_what_it_leaves() {
    let mut client = client();
    let (eight, large, tail) = two_piece_chain(&mut client);
    let counted = free_count(&mut client);
    let data = client.answer(malloc, &[48]);
    assert_eq!(data, tail + 24, "past the larger piece, from the top");
    assert_eq!(header(&mut client, data), [GUARD, 48]);
    assert_eq!(header(&mut client, tail + HEADER), [GUARD, freed(8)]);
    assert_eq!(bin(&mut client, 8), tail, "the rest heads its bin");
    assert_eq!(client.word(tail + HEADER), eight - HEADER);
    assert_eq!(chain(&mut client), [(large, freed(4092))]);
    assert_eq!(heap_word(&mut client, at::HEAP_LAST), large);
    assert_eq!(free_count(&mut client), counted - 56);
    assert_eq!(
        client.answer(malloc, &[100]),
        large + HEADER + 4092 - 100,
        "the large piece's top once the last is gone"
    );
    assert_eq!(chain(&mut client), [(large, freed(3984))]);
}

#[test]
fn a_carve_from_the_top_that_would_leave_too_little_takes_the_whole_piece() {
    for ask in [52, 64] {
        let mut client = client();
        let (_, large, tail) = two_piece_chain(&mut client);
        let counted = free_count(&mut client);
        assert_eq!(client.answer(malloc, &[ask]), tail + HEADER, "{ask}");
        assert_eq!(header(&mut client, tail + HEADER), [GUARD, 64], "{ask}");
        assert_eq!(chain(&mut client), [(large, freed(4092))], "{ask}");
        assert_eq!(heap_word(&mut client, at::HEAP_LAST), large, "{ask}");
        assert_eq!(free_count(&mut client), counted - 64, "{ask}");
    }
}

#[test]
fn once_main_has_settled_the_heap_the_library_s_own_blocks_are_left_out_of_merges() {
    let mut client = client();
    let own = client.answer(malloc, &[100]);
    settle(&mut client);
    assert_eq!(heap_word(&mut client, at::HEAP_OWN), HEAP);
    assert_eq!(heap_word(&mut client, at::HEAP_BASE), own + 100);
    let large = guarded(&mut client, 5100);
    assert_eq!(large, own + 108, "the two neighbours");
    fill_leaving(&mut client, 80);
    client.call(free, &[own]);
    client.call(free, &[large]);
    assert_eq!(
        client.answer(malloc, &[1000]),
        large,
        "merged from the base, not joined to the block before it"
    );
    assert_eq!(header(&mut client, own), [GUARD, freed(100)]);
    assert_eq!(
        free_count(&mut client),
        5100 + 72 - 1008,
        "the library's block no longer counted"
    );
}

#[test]
fn a_merge_waits_for_the_count_to_reach_a_sixth_of_the_heap() {
    for (grown_first, merged) in [(false, true), (true, false)] {
        let mut client = client();
        if grown_first {
            client.answer(malloc, &[60_000]);
        }
        let large = guarded(&mut client, 5100);
        fill_leaving(&mut client, 80);
        client.call(free, &[large]);
        let top = kernel_top(&mut client);
        let data = client.answer(malloc, &[1000]);
        assert_eq!(data == large, merged, "grown first: {grown_first}");
        assert_eq!(
            kernel_top(&mut client) == top,
            merged,
            "grown first: {grown_first}"
        );
    }
}

#[test]
fn no_merge_is_tried_while_the_chain_holds_all_that_is_counted_free() {
    let mut client = client();
    let pieces: Vec<u32> = (0..6).map(|_| guarded(&mut client, 900)).collect();
    fill_leaving(&mut client, 72);
    for piece in pieces {
        client.call(free, &[piece]);
    }
    client.answer(malloc, &[1000]);
    let rooms: u32 = chain(&mut client)
        .iter()
        .map(|&(_, word)| word & SIZE_BITS)
        .sum();
    let counted = free_count(&mut client);
    assert_eq!(
        counted,
        (rooms - 8).cast_signed(),
        "merged, then grown leaving the end block's bytes uncounted"
    );
    let top = kernel_top(&mut client);
    client.answer(malloc, &[7500]);
    let grown = (kernel_top(&mut client) - top).cast_signed();
    assert_eq!(
        free_count(&mut client),
        counted + grown - 8 - 7508,
        "grown without a merge making the count exact"
    );
}

#[test]
fn a_merge_waits_for_the_count_to_pass_a_request_by_4092_bytes() {
    for (bytes, merged) in [(5024, false), (5028, true)] {
        let mut client = client();
        let freed_block = guarded(&mut client, bytes);
        fill_leaving(&mut client, 80);
        client.call(free, &[freed_block]);
        let top = kernel_top(&mut client);
        let data = client.answer(malloc, &[1000]);
        assert_eq!(data == freed_block, merged, "{bytes} freed");
        assert_eq!(kernel_top(&mut client) == top, merged, "{bytes} freed");
    }
}

#[test]
fn a_merge_joins_free_neighbours_and_lays_the_bins_and_chain_in_address_order() {
    let mut client = client();
    let first = guarded(&mut client, 16);
    let second = guarded(&mut client, 16);
    let smaller = guarded(&mut client, 200);
    let large = guarded(&mut client, 5000);
    let neighbours = [client.answer(malloc, &[16]), client.answer(malloc, &[16])];
    client.answer(malloc, &[4]);
    fill_leaving(&mut client, 80);
    let tail = front(&mut client);
    for block in [first, second, smaller, large, neighbours[0], neighbours[1]] {
        client.call(free, &[block]);
    }
    assert_eq!(bin(&mut client, 16), neighbours[1] - 8, "last in first out");
    assert_eq!(
        client.answer(malloc, &[1000]),
        large,
        "first fit, past a piece too small"
    );
    assert_eq!(bin(&mut client, 16), first - 8, "the lower first");
    assert_eq!(client.word(first), second - 8);
    assert_eq!(client.word(second), 0);
    assert_eq!(bin(&mut client, 40), neighbours[0] - 8, "the pair made one");
    assert_eq!(header(&mut client, neighbours[0]), [GUARD, freed(40)]);
    assert_eq!(
        chain(&mut client),
        [
            (smaller - 8, freed(200)),
            (large + 1000, freed(3992)),
            (tail, freed(72)),
        ]
    );
    assert_eq!(free_count(&mut client), 16 + 16 + 40 + 200 + 3992 + 72);
    assert_eq!(client.answer(malloc, &[150]), smaller);
    assert_eq!(
        header(&mut client, smaller),
        [GUARD, 200],
        "the 48 left given with it"
    );
}

#[test]
fn the_heap_grows_by_the_request_and_what_keeps_a_sixth_of_it_free() {
    let mut client = client();
    for _ in 0..8 {
        client.answer(malloc, &[1000]);
    }
    assert_eq!(free_count(&mut client), 112);
    assert_eq!(
        client.answer(malloc, &[1000]),
        HEAP + 8072,
        "carved over the old end block"
    );
    assert_eq!(
        kernel_top(&mut client),
        HEAP + 16_384,
        "2048 words, the least"
    );
    assert_eq!(end(&mut client), HEAP + 16_376);
    assert_eq!(
        free_count(&mut client),
        7288,
        "eight bytes short of what is left, as RISC OS 5.30 counts it"
    );
    client.answer(malloc, &[60_000]);
    assert_eq!(
        kernel_top(&mut client),
        HEAP + 76_400,
        "the request, its header and an end block"
    );
    assert_eq!(free_count(&mut client), 7288);
    client.answer(malloc, &[8000]);
    assert_eq!(
        kernel_top(&mut client),
        HEAP + 76_400 + 13_460,
        "and what the count falls short of a sixth by"
    );
    assert_eq!(free_count(&mut client), 12_732, "a sixth, to the word");
}

#[test]
fn memory_apart_from_the_heap_makes_its_end_block_a_gap_to_a_region_of_its_own() {
    let mut client = client();
    client.answer(malloc, &[1000]);
    client.answer(malloc, &[1000]);
    let piece = front(&mut client);
    let old_end = end(&mut client);
    let statics = Statics::of_base(STATICS);
    let (taken, _) = heap::take(&mut client.session.kernel.os(), statics, 2048).expect("taken");
    let region = taken + 8192;
    let bytes = old_end - piece;
    assert_eq!(client.answer(malloc, &[bytes]), region + 8);
    assert_eq!(
        header(&mut client, old_end + 8),
        [GUARD, (region - old_end - 8) | GAP]
    );
    assert_eq!(
        chain(&mut client),
        [
            (piece, freed(bytes - 8)),
            (region + bytes + 8, freed(8192 - 16 - bytes - 8)),
        ],
        "the new region's rest after the old piece"
    );
    assert_eq!(end(&mut client), region + 8192 - 8);
    assert_eq!(free_count(&mut client), 8160);
    assert_eq!(client.answer(malloc, &[16]), piece + 8, "first fit");
    for block in [HEAP + 8, HEAP + 1016, piece + 8] {
        client.call(free, &[block]);
    }
    let top = kernel_top(&mut client);
    statics
        .write(&mut client.session.kernel.os(), kernel_at::HEAP_LIMIT, top)
        .expect("limit");
    assert_eq!(
        client.answer(malloc, &[8000]),
        HEAP + 8,
        "the first region merged whole"
    );
    assert_eq!(
        chain(&mut client),
        [
            (HEAP + 8008, freed(168)),
            (region + bytes + 8, freed(8192 - 16 - bytes - 8)),
        ],
        "nothing merged over the gap"
    );
    assert_eq!(
        header(&mut client, old_end + 8),
        [GUARD, (region - old_end - 8) | GAP]
    );
}

#[test]
fn an_emptied_chain_grows_a_piece_from_the_end_block_its_count_kept() {
    let mut client = client();
    let kept = guarded(&mut client, 1000);
    client.call(free, &[kept]);
    fill_leaving(&mut client, 40);
    assert!(chain(&mut client).is_empty());
    assert_eq!(
        free_count(&mut client),
        1000,
        "the freed block still counted"
    );
    let old_end = end(&mut client);
    assert_eq!(client.answer(malloc, &[100]), old_end + 8);
    assert_eq!(free_count(&mut client), 1000 + 8192 - 8 - 108);
    assert_eq!(header(&mut client, kept)[1], freed(1000), "not chained");
}

#[test]
fn a_count_below_nought_is_taken_as_none_as_the_heap_grows() {
    let mut client = client();
    for _ in 0..8 {
        client.answer(malloc, &[1000]);
    }
    client.answer(malloc, &[60_000]);
    fill_leaving(&mut client, 40);
    assert_eq!(free_count(&mut client), -8);
    let top = kernel_top(&mut client);
    client.answer(malloc, &[100]);
    assert_eq!(kernel_top(&mut client), top + 11_692);
    assert_eq!(free_count(&mut client), 11_576);
}

#[test]
fn a_heap_that_cannot_grow_is_merged_after_all() {
    let mut client = client();
    let kept = guarded(&mut client, 2000);
    fill_leaving(&mut client, 80);
    client.call(free, &[kept]);
    let top = kernel_top(&mut client);
    let statics = Statics::of_base(STATICS);
    statics
        .write(&mut client.session.kernel.os(), kernel_at::HEAP_LIMIT, top)
        .expect("limit");
    assert_eq!(client.answer(malloc, &[1500]), kept);
    assert_eq!(client.answer(malloc, &[1500]), 0, "nothing left");
}

#[test]
fn realloc_keeps_a_shrinking_block_in_place_a_word_over_and_frees_what_it_can() {
    let mut client = client();
    for (n, size) in [
        (50, 56),
        (100, 104),
        (196, 200),
        (190, 200),
        (20, 24),
        (8, 12),
        (1, 8),
    ] {
        let data = guarded(&mut client, 200);
        assert_eq!(client.answer(realloc, &[data, n]), data, "200 to {n}");
        assert_eq!(header(&mut client, data), [GUARD, size], "200 to {n}");
        if size < 200 {
            assert_eq!(
                header(&mut client, data + size + 8),
                [GUARD, freed(200 - size - 8)]
            );
        }
    }
    let data = guarded(&mut client, 100);
    let counted = free_count(&mut client);
    assert_eq!(client.answer(realloc, &[data, 60]), data);
    assert_eq!(header(&mut client, data), [GUARD, 64]);
    assert_eq!(bin(&mut client, 28), data + 64, "the rest binned");
    assert_eq!(free_count(&mut client), counted + 28);
}

#[test]
fn realloc_to_a_size_the_block_holds_leaves_it_as_it_is() {
    let mut client = client();
    let data = guarded(&mut client, 100);
    for n in [100, 96] {
        assert_eq!(client.answer(realloc, &[data, n]), data);
        assert_eq!(header(&mut client, data), [GUARD, 100], "realloc {n}");
    }
}

#[test]
fn realloc_moves_a_block_it_grows_even_one_at_the_chain_s_front() {
    let mut client = client();
    let last = client.answer(malloc, &[16]);
    client.put(last, b"0123456789ABCDEF");
    let carved = front(&mut client) + 8;
    let moved = client.answer(realloc, &[last, 40]);
    assert_eq!(moved, carved);
    assert_eq!(
        header(&mut client, moved),
        [GUARD, 40],
        "sized as malloc sizes"
    );
    assert_eq!(client.bytes(moved, 16), b"0123456789ABCDEF");
    assert_eq!(header(&mut client, last), [GUARD, freed(16)]);
    assert_eq!(bin(&mut client, 16), last - 8, "the old block binned");
    assert_eq!(
        client.answer(realloc, &[0, 10]),
        last,
        "realloc(NULL) is malloc: the binned 16"
    );
    assert_eq!(client.answer(realloc, &[moved, 0]), 0);
    assert_eq!(header(&mut client, moved)[1], freed(40));
}

#[test]
fn calloc_zeroes_and_impossible_sizes_get_nothing() {
    let mut client = client();
    let data = client.answer(malloc, &[16]);
    client.put(data, &[0xAA; 16]);
    client.call(free, &[data]);
    assert_eq!(client.answer(calloc, &[5, 3]), data);
    assert_eq!(client.bytes(data, 15), [0; 15]);
    assert_eq!(
        client.answer(calloc, &[0x1_0000, 0x1_0000]),
        0,
        "the product overflows"
    );
    assert_eq!(client.answer(malloc, &[0x7FFF_FFF0]), 0);
    assert_eq!(client.answer(malloc, &[u32::MAX]), 0);
    client.call(free, &[0]);
}

/// The return code a misuse left, the program ended.
fn ended(client: &mut Client, entry: tairix_riscos_kernel::module::Code, arguments: &[u32]) -> u32 {
    let _ = client.outcome(entry, arguments);
    client.word(STATICS + kernel_at::RETURN_CODE)
}

#[test]
fn freeing_twice_or_a_foreign_block_ends_the_program() {
    let mut client = client();
    let data = client.answer(malloc, &[24]);
    client.call(free, &[data]);
    assert_eq!(ended(&mut client, free, &[data]), 1, "twice");
    let mut client = self::client();
    assert_eq!(
        ended(&mut client, free, &[HEAP - 0x100]),
        1,
        "outside the heap"
    );
    let mut client = self::client();
    let data = client.answer(malloc, &[24]);
    client.put(data - 8, &0x1234_5678_u32.to_le_bytes());
    assert_eq!(ended(&mut client, free, &[data]), 1, "a header overwritten");
}

#[test]
fn a_poisoned_bin_ends_the_program_rather_than_handing_out_its_link() {
    let mut client = client();
    let a = client.answer(malloc, &[16]);
    client.answer(malloc, &[16]);
    client.call(free, &[a]);
    client.put(a, &(STATICS + 0x10).to_le_bytes());
    let b = client.answer(malloc, &[16]);
    assert_eq!(b, a, "the head itself is sound");
    client.call(free, &[b]);
    client.put(b - 4, &0x0BAD_0000_u32.to_le_bytes());
    assert_eq!(
        ended(&mut client, malloc, &[16]),
        1,
        "a binned block no longer free"
    );
}

#[test]
fn a_poisoned_chain_ends_the_program() {
    for (link, why) in [
        (None, "a chain that comes round"),
        (Some(STATICS), "a link out of the heap"),
    ] {
        let mut client = client();
        fill_leaving(&mut client, 80);
        let piece = front(&mut client);
        client.put(piece + 8, &link.unwrap_or(piece).to_le_bytes());
        assert_eq!(ended(&mut client, malloc, &[1000]), 1, "{why}");
    }
}

#[test]
fn a_size_word_no_block_could_have_ends_the_program_freed_or_resized() {
    for size in [0u32, 0x7FFF_FFF0, 0xFFFF_FFF8] {
        let mut client = client();
        let data = client.answer(malloc, &[16]);
        client.put(data - 4, &size.to_le_bytes());
        assert_eq!(ended(&mut client, free, &[data]), 1, "freed: {size:#x}");
        let mut client = self::client();
        let data = client.answer(malloc, &[16]);
        client.put(data - 4, &size.to_le_bytes());
        assert_eq!(
            ended(&mut client, realloc, &[data, 32]),
            1,
            "resized: {size:#x}"
        );
    }
}

#[test]
fn a_merge_meeting_a_free_block_of_no_size_ends_the_program() {
    let mut client = client();
    let small = guarded(&mut client, 16);
    let large = guarded(&mut client, 5020);
    fill_leaving(&mut client, 80);
    client.call(free, &[small]);
    client.call(free, &[large]);
    // The small block made of no size, a sound block in use where its data
    // was.
    client.put(small - 4, &freed(0).to_le_bytes());
    client.put(small, &[GUARD.to_le_bytes(), 8u32.to_le_bytes()].concat());
    assert_eq!(ended(&mut client, malloc, &[1000]), 1);
}

#[test]
fn an_aligned_block_of_no_size_is_one_free_takes_back() {
    let mut client = client();
    let aligned = client.answer(aligned_alloc, &[16, 0]);
    assert_eq!(
        aligned,
        HEAP + 32,
        "a free block's room past the first data"
    );
    assert_eq!(header(&mut client, aligned), [GUARD, LEAST]);
    assert_eq!(bin(&mut client, 16), HEAP, "the part before freed");
    client.call(free, &[aligned]);
    assert_eq!(header(&mut client, aligned)[1], freed(LEAST));
}

#[test]
fn a_heap_never_begun_answers_null() {
    let mut client = Client::new();
    assert_eq!(client.answer(malloc, &[16]), 0);
    assert_eq!(client.answer(calloc, &[4, 4]), 0);
}

#[test]
fn a_first_region_too_small_for_its_end_block_leaves_the_heap_unbegun() {
    let mut client = Client::new();
    let statics = Statics::of_base(STATICS);
    {
        let mut os = client.session.kernel.os();
        statics.write(&mut os, kernel_at::HEAP, HEAP).expect("heap");
        statics
            .write(&mut os, kernel_at::HEAP_LIMIT, HEAP + 16)
            .expect("limit");
        assert!(!begin(&mut os, statics).expect("answered"));
    }
    assert_eq!(client.answer(malloc, &[4]), 0);
    assert_eq!(client.answer(malloc, &[4]), 0, "never past the limit");
}

#[test]
fn a_heap_whose_regions_go_round_is_found_overwritten_at_once() {
    let mut client = Client::new();
    let statics = Statics::of_base(STATICS);
    {
        let mut os = client.session.kernel.os();
        assert!(start(&mut os, statics, HEAP, 16).expect("laid"));
        Block(HEAP)
            .mark(&mut os, 0u32.wrapping_sub(HEADER) | GAP)
            .expect("a gap back to itself");
        for (field, value) in [(at::HEAP_LOW, 0), (at::HEAP_HIGH, u32::MAX)] {
            statics
                .write(&mut os, field, value)
                .expect("steps for the whole address space");
        }
    }
    // Stopped at its first slice of work: the walk must see it go round
    // before that.
    client.session.allow_words(Some(0));
    let mut os = client.session.kernel.os();
    let merged = Heap(statics).merge(&mut os);
    assert!(matches!(merged, Err(Stop::Misuse(Misuse::Overwritten))));
}

/// Below the heap, between the test's scratch memory and its stack.
const LOW: u32 = crate::c::testing::FREE + 0x4000;

/// The kernel heap made to give from `top` to `limit` next.
fn kernel_gives(client: &mut Client, top: u32, limit: u32) {
    client.put(STATICS + kernel_at::HEAP, &top.to_le_bytes());
    client.put(STATICS + kernel_at::HEAP_LIMIT, &limit.to_le_bytes());
}

/// Recorded on RISC OS 5.30: a region `_kernel_alloc` gives below the heap
/// becomes its base, the block ending its last region its end still, its
/// piece last in the chain and counted; and the next growth keeps a sixth of
/// the whole span free. RISC OS leaves the region unlinked and then hands
/// one block out twice; here a gap links it, and a merge walks it whole.
#[test]
fn a_region_given_below_the_heap_becomes_its_base() {
    let mut client = client();
    client.answer(malloc, &[1000]);
    client.answer(malloc, &[1000]);
    let (top, old_end) = (kernel_top(&mut client), end(&mut client));
    let counted = free_count(&mut client);
    kernel_gives(&mut client, LOW, LOW + 0x4000);
    assert_eq!(client.answer(malloc, &[7000]), LOW + HEADER);
    assert_eq!(heap_word(&mut client, at::HEAP_BASE), LOW);
    assert_eq!(end(&mut client), old_end);
    assert_eq!(kernel_top(&mut client), LOW + 0x2000, "2048 words");
    let room = 0x2000 - HEADER - END_BLOCK;
    assert_eq!(free_count(&mut client), counted + room.cast_signed() - 7008);
    assert_eq!(
        header(&mut client, LOW + 0x2000),
        [GUARD, (HEAP - (LOW + 0x2000)) | GAP]
    );
    kernel_gives(&mut client, top, crate::c::testing::SLOT_END);
    let counted = free_count(&mut client).cast_unsigned();
    let wanted = reserve(old_end - LOW).saturating_sub(counted) + 12000 + HEADER + END_BLOCK;
    assert_ne!(client.answer(malloc, &[12000]), 0);
    assert_eq!(kernel_top(&mut client) - top, wanted.next_multiple_of(4));
    let statics = Statics::of_base(STATICS);
    let mut os = client.session.kernel.os();
    assert!(Heap(statics).merge(&mut os).is_ok(), "walked whole");
}

/// `length` bytes at `start` handed to the heap as a region apart from its
/// own: whether it took them.
fn given_apart(client: &mut Client, start: u32, length: u32) -> bool {
    let statics = Statics::of_base(STATICS);
    let (end, counted) = (end(client), free_count(client).cast_unsigned());
    let mut os = client.session.kernel.os();
    matches!(
        Heap(statics).apart(&mut os, end, start, length, counted),
        Ok(true)
    )
}

fn merges_whole(client: &mut Client) -> bool {
    let statics = Statics::of_base(STATICS);
    let mut os = client.session.kernel.os();
    Heap(statics).merge(&mut os).is_ok()
}

#[test]
fn a_region_given_within_a_gap_splits_it_and_memory_the_heap_holds_is_refused() {
    let mut client = client();
    let first_end = end(&mut client);
    assert!(given_apart(&mut client, HEAP + 0x1_0000, 0x2000));
    let last_end = end(&mut client);
    let counted = free_count(&mut client);
    assert!(given_apart(&mut client, HEAP + 0x4000, 0x2000));
    assert_eq!(
        header(&mut client, first_end + HEADER),
        [GUARD, (HEAP + 0x4000 - (first_end + HEADER)) | GAP]
    );
    assert_eq!(
        header(&mut client, HEAP + 0x6000),
        [GUARD, 0xA000 | GAP],
        "reaching the region past it"
    );
    assert_eq!(
        (end(&mut client), heap_word(&mut client, at::HEAP_BASE)),
        (last_end, HEAP)
    );
    assert_eq!(heap_word(&mut client, at::HEAP_LAST), HEAP + 0x4000);
    let room = 0x2000 - HEADER - END_BLOCK;
    assert_eq!(free_count(&mut client), counted + room.cast_signed());
    assert!(merges_whole(&mut client));
    let counted = free_count(&mut client);
    for (start, held) in [
        (HEAP + 0x5000, "a region it holds"),
        (HEAP + 0x100, "its first region"),
    ] {
        assert!(!given_apart(&mut client, start, 0x2000), "{held}");
    }
    assert_eq!(free_count(&mut client), counted, "nothing changed");
    assert!(merges_whole(&mut client));
}

#[test]
fn a_region_given_below_a_settled_heap_reaches_its_first_region_s_start() {
    let mut client = client();
    client.answer(malloc, &[100]);
    settle(&mut client);
    assert_ne!(
        heap_word(&mut client, at::HEAP_BASE),
        HEAP,
        "the base past the library's blocks"
    );
    assert!(given_apart(&mut client, LOW, 0x2000));
    assert_eq!(
        header(&mut client, LOW + 0x2000),
        [GUARD, (HEAP - (LOW + 0x2000)) | GAP]
    );
    assert_eq!(heap_word(&mut client, at::HEAP_BASE), LOW);
    assert!(merges_whole(&mut client));
}
