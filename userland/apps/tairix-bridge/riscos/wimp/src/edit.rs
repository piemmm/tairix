//! A writable icon's editing (`plans/RISCOS-EMULATOR.md` §9.4), as genuine
//! RISC OS 5.30 was probed doing it: what each key does to the text, the
//! caret's place in it and the selection, and whether the task is given the
//! key too. The text is the icon's buffer, which only its task's poll may
//! change.
//!
//! A selection runs from its anchor to the edge the selection keys move.
//! While there is one, a character typed replaces it and Delete or Backspace
//! takes it away unannounced; a key that moves the caret leaves it, going on
//! from its edge. Copying, cutting and pasting are the clipboard's
//! (`plans/RISCOS-EMULATOR.md` §9.7).

use alloc::collections::TryReserveError;
use alloc::vec::Vec;
use core::ops::Range;

use crate::validation::{Allowed, Keys};

/// The keys the Wimp acts on in a writable icon.
pub(crate) mod key {
    pub(crate) const SELECT_ALL: u32 = 0x01;
    pub(crate) const COPY_OUT: u32 = 0x03;
    pub(crate) const BACKSPACE: u32 = 0x08;
    pub(crate) const RETURN: u32 = 0x0D;
    pub(crate) const CLEAR: u32 = 0x15;
    pub(crate) const PASTE: u32 = 0x16;
    pub(crate) const CUT: u32 = 0x18;
    pub(crate) const DESELECT: u32 = 0x1A;
    pub(crate) const HOME: u32 = 0x1E;
    pub(crate) const DELETE: u32 = 0x7F;
    pub(crate) const TAB: u32 = 0x18A;
    pub(crate) const COPY: u32 = 0x18B;
    pub(crate) const LEFT: u32 = 0x18C;
    pub(crate) const RIGHT: u32 = 0x18D;
    pub(crate) const DOWN: u32 = 0x18E;
    pub(crate) const UP: u32 = 0x18F;
    pub(crate) const SHIFT_TAB: u32 = 0x19A;
    pub(crate) const SHIFT_COPY: u32 = 0x19B;
    pub(crate) const SHIFT_LEFT: u32 = 0x19C;
    pub(crate) const SHIFT_RIGHT: u32 = 0x19D;
    pub(crate) const CTRL_COPY: u32 = 0x1AB;
    pub(crate) const CTRL_LEFT: u32 = 0x1AC;
    pub(crate) const CTRL_RIGHT: u32 = 0x1AD;
    pub(crate) const CTRL_SHIFT_LEFT: u32 = 0x1BC;
    pub(crate) const CTRL_SHIFT_RIGHT: u32 = 0x1BD;
    pub(crate) const INSERT: u32 = 0x1CD;
}

/// A selection in a writable icon's text, as character indices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Selection {
    pub(crate) anchor: usize,
    /// The edge the selection keys move.
    pub(crate) moving: usize,
}

impl Selection {
    pub(crate) fn range(self) -> Range<usize> {
        self.anchor.min(self.moving)..self.anchor.max(self.moving)
    }

    /// `range` selected, the edge nearer `index` the one that moves, as
    /// genuine RISC OS 5.30 was probed moving it after the caret was put
    /// elsewhere in the icon.
    pub(crate) const fn facing(range: Range<usize>, index: usize) -> Self {
        if index.abs_diff(range.start) <= index.abs_diff(range.end) {
            Self {
                anchor: range.end,
                moving: range.start,
            }
        } else {
            Self {
                anchor: range.start,
                moving: range.end,
            }
        }
    }
}

/// A writable icon's text as a key finds it: its characters, the caret's
/// place, and the selection.
pub(crate) struct Field<'a> {
    pub(crate) text: &'a mut Vec<u8>,
    pub(crate) index: usize,
    pub(crate) selection: Option<Selection>,
}

/// What the icon allows: the characters its buffer holds, those its `A`
/// command lets in, and what its `K` command asks of the keys.
#[derive(Clone, Copy)]
pub(crate) struct Rules {
    pub(crate) room: usize,
    pub(crate) allowed: Option<Allowed>,
    pub(crate) keys: Keys,
}

/// Where the caret goes after a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Then {
    Stays,
    /// To the next writable icon, round to the first from the last where
    /// `wrap`; where there is none to go to, the task is given the key.
    Next {
        wrap: bool,
    },
    Previous,
}

/// What a key did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Keyed {
    /// The text changed.
    pub(crate) changed: bool,
    /// The task is given the key, with the caret as it stood before.
    pub(crate) told: bool,
    pub(crate) then: Then,
}

/// Whether `b` is part of a word to the word-moving keys: probed, letters,
/// digits and `_`; Latin-1's letters taken with them.
const fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || (b >= 0xC0 && b != 0xD7 && b != 0xF7)
}

/// Where Shift-Right goes from `from`: past the word it is in, then past
/// what parts it from the next.
fn word_right(text: &[u8], from: usize) -> usize {
    let mut at = from.min(text.len());
    while text.get(at).copied().is_some_and(is_word) {
        at += 1;
    }
    while text.get(at).is_some_and(|&b| !is_word(b)) {
        at += 1;
    }
    at
}

/// Where Shift-Left goes from `from`: back past what parts it from the word
/// before, then to that word's start.
fn word_left(text: &[u8], from: usize) -> usize {
    let mut at = from.min(text.len());
    while at > 0 && !is_word(text[at - 1]) {
        at -= 1;
    }
    while at > 0 && is_word(text[at - 1]) {
        at -= 1;
    }
    at
}

/// The word at `index`, or the run between words there: what a double
/// click selects.
pub(crate) fn word_at(text: &[u8], index: usize) -> Range<usize> {
    let Some(at) = index
        .min(text.len())
        .checked_sub(usize::from(index >= text.len()))
    else {
        return 0..0;
    };
    let kind = is_word(text[at]);
    let mut start = at;
    while start > 0 && is_word(text[start - 1]) == kind {
        start -= 1;
    }
    let mut end = at + 1;
    while text.get(end).is_some_and(|&b| is_word(b) == kind) {
        end += 1;
    }
    start..end
}

/// Whether the Wimp gives `code` as a character: what goes into the text.
const fn is_character(code: u32) -> bool {
    matches!(code, 0x20..=0x7E | 0x80..=0xFF)
}

/// `range` of the text taken away, the caret at its start.
fn take(field: &mut Field<'_>, range: Range<usize>) {
    field.index = range.start;
    field.text.drain(range);
    field.selection = None;
}

/// `character` typed over the selection `selected`, or at the caret where
/// the field has room: whether it went in, none where `rules` refuse it.
fn typed(
    field: &mut Field<'_>,
    character: u8,
    selected: Option<Range<usize>>,
    rules: Rules,
) -> Result<Option<bool>, TryReserveError> {
    if rules
        .allowed
        .is_some_and(|allowed| !allowed.permits(character))
    {
        return Ok(None);
    }
    if selected.is_none() && field.text.len() >= rules.room {
        return Ok(Some(false));
    }
    field.text.try_reserve(1)?;
    if let Some(range) = selected {
        take(field, range);
    }
    field.text.insert(field.index, character);
    field.index += 1;
    Ok(Some(true))
}

/// Key `code` typed into `field`, as `rules` allow: what it did.
///
/// # Errors
///
/// Where the text cannot grow by the character typed.
pub(crate) fn key(
    field: &mut Field<'_>,
    code: u32,
    rules: Rules,
) -> Result<Keyed, TryReserveError> {
    let len = field.text.len();
    field.index = field.index.min(len);
    let selected = field
        .selection
        .map(Selection::range)
        .filter(|range| !range.is_empty() && range.end <= len);
    let mut keyed = Keyed {
        changed: false,
        told: rules.keys.has(Keys::NOTIFY),
        then: Then::Stays,
    };
    let from =
        |edge: fn(&Range<usize>) -> usize, index: usize| selected.as_ref().map_or(index, edge);
    let moved_to = |field: &mut Field<'_>, index: usize| {
        field.index = index;
        field.selection = None;
    };
    match code {
        key::SELECT_ALL => {
            field.selection = (len > 0).then(|| Selection::facing(0..len, field.index));
        }
        key::DESELECT => field.selection = None,
        key::CTRL_SHIFT_LEFT | key::CTRL_SHIFT_RIGHT => {
            let mut grown = field.selection.unwrap_or(Selection {
                anchor: field.index,
                moving: field.index,
            });
            grown.moving = if code == key::CTRL_SHIFT_RIGHT {
                (grown.moving + 1).min(len)
            } else {
                grown.moving.saturating_sub(1)
            };
            field.selection = (grown.anchor != grown.moving).then_some(grown);
        }
        // The clipboard's, and nothing to the editing.
        key::COPY_OUT | key::CUT | key::PASTE | key::INSERT => {}
        code if is_character(code) => {
            match typed(field, u8::try_from(code).unwrap_or(b'?'), selected, rules)? {
                Some(changed) => keyed.changed = changed,
                None => keyed.told = true,
            }
        }
        key::DELETE | key::SHIFT_COPY | key::BACKSPACE | key::CTRL_COPY => {
            let index = field.index;
            // What goes, and whether the task is told: a selection goes
            // unannounced.
            let gone = match (selected, code) {
                (Some(range), _) => Some((range, false)),
                (None, key::BACKSPACE) => (index > 0).then(|| (index - 1..index, true)),
                (None, key::CTRL_COPY) => (index < len).then_some((index..len, true)),
                (None, _) => (index < len).then(|| (index..index + 1, true)),
            };
            if let Some((range, told)) = gone {
                take(field, range);
                keyed.changed = true;
                keyed.told |= told;
            }
        }
        key::CLEAR => {
            take(field, 0..len);
            keyed.changed = len > 0;
            keyed.told = true;
        }
        key::LEFT => moved_to(
            field,
            from(|range| range.start, field.index).saturating_sub(1),
        ),
        key::RIGHT => {
            let index = (from(|range| range.end, field.index) + 1).min(len);
            moved_to(field, index);
        }
        key::SHIFT_LEFT => {
            let index = word_left(field.text, from(|range| range.start, field.index));
            moved_to(field, index);
        }
        key::SHIFT_RIGHT => {
            let index = word_right(field.text, from(|range| range.end, field.index));
            moved_to(field, index);
        }
        key::CTRL_LEFT | key::HOME => moved_to(field, 0),
        key::CTRL_RIGHT | key::COPY => moved_to(field, len),
        key::RETURN if rules.keys.has(Keys::RETURN_MOVES) => {
            keyed.then = Then::Next { wrap: false }
        }
        key::DOWN if rules.keys.has(Keys::ARROWS_MOVE) => keyed.then = Then::Next { wrap: true },
        key::TAB if rules.keys.has(Keys::TAB_MOVES) => keyed.then = Then::Next { wrap: true },
        key::UP if rules.keys.has(Keys::ARROWS_MOVE) => keyed.then = Then::Previous,
        key::SHIFT_TAB if rules.keys.has(Keys::TAB_MOVES) => keyed.then = Then::Previous,
        _ => keyed.told = true,
    }
    Ok(keyed)
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::*;
    use crate::validation::Validation;

    /// `codes` typed into `text` from caret `index`, under validation
    /// `validation`: the text, the caret, the selection, and each key's
    /// outcome.
    fn typed(
        text: &[u8],
        index: usize,
        validation: &[u8],
        codes: &[u32],
    ) -> (Vec<u8>, usize, Option<Range<usize>>, Vec<Keyed>) {
        let validation = Validation::parse(validation).expect("parsed");
        let rules = Rules {
            room: 19,
            allowed: validation.allowed,
            keys: validation.keys,
        };
        let mut text = text.to_vec();
        let mut field = Field {
            text: &mut text,
            index,
            selection: None,
        };
        let outcomes = codes
            .iter()
            .map(|&code| key(&mut field, code, rules).expect("room"))
            .collect();
        let (index, selection) = (field.index, field.selection.map(Selection::range));
        (text, index, selection, outcomes)
    }

    fn told(outcomes: &[Keyed]) -> Vec<bool> {
        outcomes.iter().map(|keyed| keyed.told).collect()
    }

    #[test]
    fn characters_go_in_at_the_caret_up_to_the_buffer_s_room() {
        let (text, index, _, outcomes) = typed(
            b"abc",
            3,
            b"",
            &[u32::from(b'X'), key::LEFT, u32::from(b'Y')],
        );
        assert_eq!((text.as_slice(), index), (&b"abcYX"[..], 4));
        assert_eq!(told(&outcomes), [false; 3]);
        let (text, ..) = typed(&[b'a'; 19], 19, b"", &[u32::from(b'b')]);
        assert_eq!(text, [b'a'; 19], "a full buffer takes no more");
        let (text, ..) = typed(b"", 0, b"", &[0xE9, 0x80]);
        assert_eq!(text, [0xE9, 0x80], "every character of the top half");
    }

    #[test]
    fn deleting_takes_the_right_and_backspace_the_left_each_told_with_nothing_to_take_not() {
        let (text, index, _, outcomes) = typed(
            b"abcd",
            2,
            b"",
            &[key::DELETE, key::BACKSPACE, key::SHIFT_COPY],
        );
        assert_eq!((text.as_slice(), index), (&b"a"[..], 1));
        assert_eq!(told(&outcomes), [true; 3]);
        let (_, _, _, outcomes) = typed(
            b"ab",
            2,
            b"",
            &[key::DELETE, key::SHIFT_COPY, key::CTRL_COPY],
        );
        assert_eq!(told(&outcomes), [false; 3], "at the end");
        let (_, _, _, outcomes) = typed(b"ab", 0, b"", &[key::BACKSPACE]);
        assert_eq!(told(&outcomes), [false], "at the start");
        let (text, index, _, outcomes) = typed(b"delete keys", 6, b"", &[key::CTRL_COPY]);
        assert_eq!(
            (text.as_slice(), index, told(&outcomes)),
            (&b"delete"[..], 6, vec![true])
        );
        let (text, index, _, outcomes) = typed(b"abc", 1, b"", &[key::CLEAR]);
        assert_eq!(
            (text.as_slice(), index, told(&outcomes)),
            (&b""[..], 0, vec![true])
        );
    }

    #[test]
    fn the_caret_keys_move_it_as_genuine_risc_os_5_moves_it_and_are_not_told() {
        let text = b"one  two.three four";
        let stops = |from: usize, code: u32, times: usize| {
            let codes = vec![code; times];
            (0..=times)
                .map(|n| typed(text, from, b"", &codes[..n]).1)
                .collect::<Vec<_>>()
        };
        assert_eq!(stops(0, key::SHIFT_RIGHT, 5), [0, 5, 9, 15, 19, 19]);
        assert_eq!(stops(19, key::SHIFT_LEFT, 5), [19, 15, 9, 5, 0, 0]);
        assert_eq!(
            typed(b"a_b c1d", 0, b"", &[key::SHIFT_RIGHT, key::SHIFT_RIGHT]).1,
            7
        );
        assert_eq!(typed(b"eleven", 3, b"", &[key::SHIFT_RIGHT]).1, 6);
        for (code, index) in [
            (key::CTRL_LEFT, 0),
            (key::HOME, 0),
            (key::CTRL_RIGHT, 19),
            (key::COPY, 19),
            (key::LEFT, 4),
            (key::RIGHT, 6),
        ] {
            let (moved, index_after, _, outcomes) = typed(text, 5, b"", &[code]);
            assert_eq!(
                (moved.as_slice(), index_after),
                (&text[..], index),
                "{code:#X}"
            );
            assert_eq!(told(&outcomes), [false]);
        }
        assert_eq!(typed(b"ab", 0, b"", &[key::LEFT]).1, 0);
        assert_eq!(typed(b"ab", 2, b"", &[key::RIGHT]).1, 2);
    }

    #[test]
    fn keys_the_icon_does_not_act_on_are_told_and_insert_and_the_clipboard_s_are_not() {
        let codes = [
            0x09,
            0x1B,
            0x1F,
            key::RETURN,
            key::DOWN,
            key::UP,
            key::TAB,
            0x181,
            0x1C0,
            0x19E,
        ];
        let (text, index, _, outcomes) = typed(b"abc", 1, b"", &codes);
        assert_eq!((text.as_slice(), index), (&b"abc"[..], 1));
        assert_eq!(told(&outcomes), [true; 10]);
        let quiet = [
            key::INSERT,
            key::COPY_OUT,
            key::CUT,
            key::PASTE,
            key::SELECT_ALL,
            key::DESELECT,
        ];
        let (text, _, _, outcomes) = typed(b"abc", 1, b"", &quiet);
        assert_eq!(
            (text.as_slice(), told(&outcomes)),
            (&b"abc"[..], vec![false; 6])
        );
    }

    #[test]
    fn a_k_command_moves_between_icons_and_tells_every_key_with_n() {
        let then = |validation: &[u8], code: u32| typed(b"ab", 1, validation, &[code]).3[0].then;
        assert_eq!(then(b"Kr", key::RETURN), Then::Next { wrap: false });
        assert_eq!(then(b"Ka", key::DOWN), Then::Next { wrap: true });
        assert_eq!(then(b"Ka", key::UP), Then::Previous);
        assert_eq!(then(b"Kt", key::TAB), Then::Next { wrap: true });
        assert_eq!(then(b"Kt", key::SHIFT_TAB), Then::Previous);
        assert_eq!(then(b"Kr", key::DOWN), Then::Stays);
        let (text, index, _, outcomes) = typed(
            b"N6",
            0,
            b"Kn",
            &[u32::from(b'x'), key::LEFT, key::SELECT_ALL],
        );
        assert_eq!((text.as_slice(), index), (&b"xN6"[..], 0));
        assert_eq!(told(&outcomes), [true; 3]);
    }

    #[test]
    fn a_refused_character_is_told_and_goes_nowhere() {
        let (text, _, _, outcomes) = typed(b"7", 0, b"A0-9", &[u32::from(b'5'), u32::from(b'q')]);
        assert_eq!(
            (text.as_slice(), told(&outcomes)),
            (&b"57"[..], vec![false, true])
        );
    }

    #[test]
    fn a_selection_grows_from_the_caret_and_is_replaced_or_taken_unannounced() {
        let three = [key::CTRL_SHIFT_RIGHT; 3];
        let (text, index, selection, _) = typed(b"oneQ select", 3, b"", &three);
        assert_eq!(
            (index, selection),
            (3, Some(3..6)),
            "the caret's index stays"
        );
        assert_eq!(text, b"oneQ select");
        let replaced = [&three[..], &[u32::from(b'R')]].concat();
        let (text, index, selection, _) = typed(b"oneQ select", 3, b"", &replaced);
        assert_eq!(
            (text.as_slice(), index, selection),
            (&b"oneRelect"[..], 4, None)
        );
        let shrunk = [
            key::CTRL_SHIFT_RIGHT,
            key::CTRL_SHIFT_RIGHT,
            key::CTRL_SHIFT_LEFT,
            u32::from(b'S'),
        ];
        assert_eq!(typed(b"oneRelect", 2, b"", &shrunk).0, b"onSRelect");
        assert_eq!(
            typed(
                b"word sel",
                8,
                b"",
                &[key::CTRL_SHIFT_LEFT, u32::from(b'W')]
            )
            .0,
            b"word seW"
        );
        let (text, _, _, outcomes) =
            typed(b"six select", 2, b"", &[key::CTRL_SHIFT_RIGHT, key::DELETE]);
        assert_eq!(
            (text.as_slice(), told(&outcomes)),
            (&b"si select"[..], vec![false, false])
        );
        let (_, _, _, outcomes) = typed(
            b"six select",
            2,
            b"Kn",
            &[key::CTRL_SHIFT_RIGHT, key::DELETE],
        );
        assert_eq!(
            told(&outcomes),
            [true, true],
            "unless the icon asks for every key"
        );
        assert_eq!(
            typed(b"thirteen", 8, b"", &[key::CTRL_SHIFT_RIGHT]).2,
            None,
            "nothing at the end"
        );
    }

    #[test]
    fn select_all_and_deselect_and_what_leaves_a_selection_where() {
        assert_eq!(
            typed(b"select all", 3, b"", &[key::SELECT_ALL, u32::from(b'X')]).0,
            b"X"
        );
        let (text, index, ..) = typed(
            b"oneQ",
            3,
            b"",
            &[key::SELECT_ALL, key::DESELECT, u32::from(b'Q')],
        );
        assert_eq!((text.as_slice(), index), (&b"oneQQ"[..], 4));
        assert_eq!(
            typed(
                b"seven select",
                3,
                b"",
                &[key::SELECT_ALL, key::CTRL_SHIFT_LEFT, u32::from(b'Z')]
            )
            .0,
            b"Z",
            "select-all's moving edge is the start, nearer the caret"
        );
        let pair = [key::CTRL_SHIFT_RIGHT, key::CTRL_SHIFT_RIGHT];
        for (code, index) in [
            (key::LEFT, 4),
            (key::RIGHT, 8),
            (key::SHIFT_LEFT, 0),
            (key::SHIFT_RIGHT, 17),
            (key::CTRL_LEFT, 0),
            (key::HOME, 0),
            (key::COPY, 17),
        ] {
            let codes = [&pair[..], &[code]].concat();
            let (_, after, selection, outcomes) = typed(b"VfourT seUlecting", 5, b"", &codes);
            assert_eq!((after, selection), (index, None), "{code:#X}");
            assert!(!outcomes[2].told);
        }
        let codes = [&pair[..], &[0x181, u32::from(b'Y')]].concat();
        let (text, _, _, outcomes) = typed(b"XVfourT", 5, b"", &codes);
        assert_eq!(
            (text.as_slice(), outcomes[2].told),
            (&b"XVfouY"[..], true),
            "a key told keeps it"
        );
        let codes = [key::CTRL_SHIFT_RIGHT, u32::from(b'q'), u32::from(b'3')];
        let (text, _, _, outcomes) = typed(b"12345", 1, b"A0-9", &codes);
        assert_eq!(
            (text.as_slice(), outcomes[1].told),
            (&b"13345"[..], true),
            "so does a refused one"
        );
    }

    #[test]
    fn a_selection_moved_from_by_the_caret_moves_the_edge_nearer_it() {
        assert_eq!(
            Selection::facing(3..6, 1),
            Selection {
                anchor: 6,
                moving: 3
            }
        );
        assert_eq!(
            Selection::facing(3..6, 8),
            Selection {
                anchor: 3,
                moving: 6
            }
        );
        assert_eq!(Selection::facing(0..12, 3).range(), 0..12);
    }

    #[test]
    fn a_double_click_takes_the_word_or_the_gap_it_falls_in() {
        assert_eq!(word_at(b"two select", 8), 4..10);
        assert_eq!(word_at(b"two select", 10), 4..10, "past the end, the last");
        assert_eq!(word_at(b"two  select", 4), 3..5);
        assert_eq!(word_at(b"", 0), 0..0);
    }
}
