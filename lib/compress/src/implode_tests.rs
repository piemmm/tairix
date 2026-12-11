extern crate std;

use std::vec;
use std::vec::Vec;

use super::*;

/// Bytes handed out one at a time.
struct Bytes<'a>(&'a [u8]);

impl Input for Bytes<'_> {
    fn byte(&mut self) -> Option<u8> {
        let (&first, rest) = self.0.split_first()?;
        self.0 = rest;
        Some(first)
    }
}

/// Bits packed least significant first, as an imploded stream holds them.
#[derive(Default)]
struct Packer {
    bytes: Vec<u8>,
    held: u32,
    count: u32,
}

impl Packer {
    fn put(&mut self, value: u32, bits: u32) {
        for bit in 0..bits {
            self.held |= (value >> bit & 1) << self.count;
            self.count += 1;
            if self.count == 8 {
                self.bytes.push(u8::try_from(self.held).expect("a byte"));
                (self.held, self.count) = (0, 0);
            }
        }
    }

    /// `code`, `length` bits of a constructed code, top bit first, as a
    /// stream stores a Shannon-Fano code.
    fn code(&mut self, code: u32, length: u32) {
        for bit in (0..length).rev() {
            self.put(code >> bit & 1, 1);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.count != 0 {
            self.bytes.push(u8::try_from(self.held).expect("a byte"));
        }
        self.bytes
    }
}

/// A tree of `symbols` symbols each of `length` bits, as stored: runs of
/// sixteen, their count less one first. Its codes are the symbols' places
/// counted down from the last.
fn even_tree(symbols: usize, length: u8) -> Vec<u8> {
    let runs = symbols / 16;
    let mut bytes = vec![u8::try_from(runs - 1).unwrap()];
    bytes.extend(core::iter::repeat_n(0xF0 | (length - 1), runs));
    bytes
}

/// What an [`even_tree`] codes `symbol` as.
fn even_code(symbols: usize, symbol: u32) -> u32 {
    u32::try_from(symbols).unwrap() - 1 - symbol
}

/// What an imploded stream asks of the decoder.
enum Coded<'a> {
    Literals(&'a [u8]),
    /// A copy `distance + 1` back of `length` bytes, the length past the
    /// least match.
    Copy {
        distance: u32,
        length: u32,
    },
}

/// A stream of `coded` under even trees — six-bit lengths and distances,
/// eight-bit literals where there is a literal tree — as `flags` says.
fn imploded(flags: Flags, coded: &[Coded<'_>]) -> Vec<u8> {
    let mut trees = Vec::new();
    if flags.literal_tree {
        trees.extend(even_tree(256, 8));
    }
    trees.extend(even_tree(64, 6));
    trees.extend(even_tree(64, 6));
    let low_bits = if flags.large_window { 7 } else { 6 };
    let mut packer = Packer::default();
    for step in coded {
        match *step {
            Coded::Literals(bytes) => {
                for &byte in bytes {
                    packer.put(1, 1);
                    if flags.literal_tree {
                        packer.code(even_code(256, u32::from(byte)), 8);
                    } else {
                        packer.put(u32::from(byte), 8);
                    }
                }
            }
            Coded::Copy { distance, length } => {
                packer.put(0, 1);
                packer.put(distance & ((1 << low_bits) - 1), low_bits);
                packer.code(even_code(64, distance >> low_bits), 6);
                packer.code(even_code(64, length.min(63)), 6);
                if length >= 63 {
                    packer.put(length - 63, 8);
                }
            }
        }
    }
    trees.extend(packer.finish());
    trees
}

fn decoded(flags: Flags, stream: &[u8], len: usize) -> Result<Vec<u8>, Error> {
    let mut decoder = Decoder::new(vec![0xAA; WINDOW], flags)?;
    let mut out = vec![0; len];
    let made = decoder.read(&mut Bytes(stream), &mut out)?;
    out.truncate(made);
    Ok(out)
}

const EVERY: [Flags; 4] = [
    Flags {
        large_window: false,
        literal_tree: false,
    },
    Flags {
        large_window: true,
        literal_tree: false,
    },
    Flags {
        large_window: false,
        literal_tree: true,
    },
    Flags {
        large_window: true,
        literal_tree: true,
    },
];

/// APPNOTE.TXT 5.3.8's own example: the tree `0x02, 0x42, 0x01, 0x13`,
/// lengths 3, 3, 3, 3, 3, 2, 4, 4, whose codes as stored are 101, 001, 110,
/// 010, 100, 11, 1000 and 0000, read from the stream's lowest bit.
#[test]
fn appnote_s_example_tree_decodes_its_table() {
    let mut stored = Bytes(&[0x02, 0x42, 0x01, 0x13]);
    let tree = Tree::<8>::read(&mut stored)
        .expect("in shape")
        .expect("whole");
    let table: [&[u8]; 8] = [
        b"101", b"001", b"110", b"010", b"100", b"11", b"1000", b"0000",
    ];
    for (symbol, stored_bits) in (0..).zip(table) {
        let mut packer = Packer::default();
        for &bit in stored_bits.iter().rev() {
            packer.put(u32::from(bit - b'0'), 1);
        }
        let bytes = packer.finish();
        let mut bits = Bits::default();
        assert_eq!(
            tree.decode(&mut bits, &mut Bytes(&bytes)),
            Ok(Some(symbol)),
            "{symbol}"
        );
    }
}

#[test]
fn a_tree_whose_lengths_cannot_be_placed_is_refused() {
    let oversubscribed = [1u8; 8];
    assert!(
        Tree::<8>::built(&oversubscribed).is_err(),
        "eight codes of one bit"
    );
    let misplaced = [3u8, 4, 4, 4, 4, 4, 4, 4];
    assert!(
        Tree::<8>::built(&misplaced).is_err(),
        "a short code after an odd run of long ones"
    );
    let short = Bytes(&[0x00, 0x62]);
    assert!(
        Tree::<8>::read(&mut { short }).is_err(),
        "seven symbols of eight"
    );
    let long = Bytes(&[0x00, 0x82]);
    assert!(
        Tree::<8>::read(&mut { long }).is_err(),
        "nine symbols of eight"
    );
}

#[test]
fn literals_and_copies_decode_under_every_flag() {
    let text = b"Imploded, Imploded, Imploded!";
    for flags in EVERY {
        let least = if flags.literal_tree { 3 } else { 2 };
        let stream = imploded(
            flags,
            &[
                Coded::Literals(b"Imploded, "),
                Coded::Copy {
                    distance: 9,
                    length: 18 - least,
                },
                Coded::Literals(b"!"),
            ],
        );
        assert_eq!(
            decoded(flags, &stream, text.len()),
            Ok(text.to_vec()),
            "{flags:?}"
        );
    }
}

#[test]
fn a_copy_reaches_back_past_the_start_to_zeros_and_overlaps_itself() {
    let flags = Flags {
        large_window: true,
        literal_tree: false,
    };
    let stream = imploded(
        flags,
        &[
            Coded::Copy {
                distance: 4000,
                length: 1,
            },
            Coded::Literals(b"ab"),
            Coded::Copy {
                distance: 1,
                length: 4,
            },
        ],
    );
    assert_eq!(decoded(flags, &stream, 11), Ok(b"\0\0\0abababab".to_vec()));
}

#[test]
fn a_length_of_63_takes_eight_bits_more() {
    let flags = Flags {
        large_window: false,
        literal_tree: true,
    };
    let stream = imploded(
        flags,
        &[
            Coded::Literals(b"x"),
            Coded::Copy {
                distance: 0,
                length: 63 + 200,
            },
        ],
    );
    let expected = vec![b'x'; 1 + 3 + 263];
    assert_eq!(decoded(flags, &stream, expected.len()), Ok(expected));
}

#[test]
fn a_member_read_a_byte_at_a_time_decodes_as_one_read_whole() {
    let flags = Flags {
        large_window: true,
        literal_tree: true,
    };
    let stream = imploded(
        flags,
        &[
            Coded::Literals(b"resume "),
            Coded::Copy {
                distance: 6,
                length: 30,
            },
        ],
    );
    let whole = decoded(flags, &stream, 40).expect("decoded");
    let mut decoder = Decoder::new(vec![0; WINDOW], flags).expect("a decoder");
    let mut input = Bytes(&stream);
    let mut pieces = Vec::new();
    let mut byte = [0];
    while decoder.read(&mut input, &mut byte).expect("decoded") == 1 {
        pieces.push(byte[0]);
    }
    assert_eq!(pieces, whole);
}

#[test]
fn a_window_short_of_the_dictionary_is_refused() {
    let flags = Flags {
        large_window: true,
        literal_tree: false,
    };
    assert!(matches!(
        Decoder::new(vec![0; WINDOW - 1], flags),
        Err(Error::WorkspaceTooSmall)
    ));
    let small = Flags {
        large_window: false,
        ..flags
    };
    assert!(Decoder::new(vec![0; WINDOW / 2], small).is_ok());
}
