//! Icons' validation strings (`plans/RISCOS-EMULATOR.md` §9.4): commands
//! parted by `;`, each a letter, in either case, and its arguments, `\`
//! taking the next character as it is. Drawing reads the sprites, the
//! border, the font colours, the display character and the line spacing;
//! editing reads the characters allowed and what the keys do; the pointer
//! reads the shape it takes over the icon.

use alloc::collections::TryReserveError;
use alloc::vec::Vec;

use tairix_riscos_kernel::os::{Fail, Os};

use crate::icon::{flag, Icon};

/// The most of a validation string read.
const MOST: usize = 256;
/// An `L` command's spacing where it gives none, as genuine RISC OS 5.30
/// takes it, and the most taken, so a hostile one keeps every line's place
/// within reach of a word.
const LINE_SPACING: u32 = 40;
const LINE_SPACING_MOST: u32 = 1 << 16;

/// What a validation string asks of an icon.
#[derive(Default, Debug, PartialEq, Eq)]
pub(crate) struct Validation {
    /// `S`: its sprite, and the one shown when it is selected.
    pub(crate) sprites: Option<(Vec<u8>, Option<Vec<u8>>)>,
    /// `R`: its border.
    pub(crate) border: Option<Border>,
    /// `F`: its text's background and foreground colours.
    pub(crate) font_colours: Option<(u32, u32)>,
    /// `D`: the character shown for each of its text's.
    pub(crate) display: Option<u8>,
    /// `A`: the characters that may be typed into it, where it limits them.
    pub(crate) allowed: Option<Allowed>,
    /// `K`: what its keys do.
    pub(crate) keys: Keys,
    /// `L`: its text broken into lines this far apart, in OS units.
    pub(crate) line_spacing: Option<u32>,
    /// `P`: the pointer's shape over it.
    pub(crate) pointer: Option<PointerShape>,
}

/// A `P` command: the sprite the pointer takes over an icon, and the
/// sprite's pixel its active point is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PointerShape {
    pub(crate) sprite: Vec<u8>,
    pub(crate) active: (u32, u32),
}

/// An `R` command: the border's kind, and the colour after a comma, which an
/// action button is filled with while pressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Border {
    pub(crate) kind: u32,
    pub(crate) pressed: Option<u32>,
}

/// The decimal number `digits` begins with, none for none or one too large.
fn decimal(digits: &[u8]) -> Option<u32> {
    let digits = &digits[..digits.iter().take_while(|b| b.is_ascii_digit()).count()];
    if digits.is_empty() {
        return None;
    }
    digits.iter().try_fold(0u32, |value, &digit| {
        value.checked_mul(10)?.checked_add(u32::from(digit - b'0'))
    })
}

/// What a `K` command's letters ask of a writable icon's keys.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct Keys(u8);

impl Keys {
    /// `R`: Return moves the caret to the next writable icon.
    pub(crate) const RETURN_MOVES: Self = Self(1);
    /// `A`: Down and Up move it to the next and the previous.
    pub(crate) const ARROWS_MOVE: Self = Self(2);
    /// `T`: Tab and Shift-Tab move it to the next and the previous.
    pub(crate) const TAB_MOVES: Self = Self(4);
    /// `N`: the task is given every key, those the Wimp acts on too.
    pub(crate) const NOTIFY: Self = Self(8);

    pub(crate) const fn has(self, keys: Self) -> bool {
        self.0 & keys.0 == keys.0
    }

    const fn with(self, keys: Self) -> Self {
        Self(self.0 | keys.0)
    }
}

/// The characters an `A` command allows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Allowed([u64; 4]);

impl Allowed {
    /// Whether character `code` may be typed.
    pub(crate) const fn permits(self, code: u8) -> bool {
        self.0[(code >> 6) as usize] & (1 << (code & 63)) != 0
    }

    /// `spec`, the command's text with its escapes: characters and ranges
    /// such as `a-z`, each `~` turning from allowing what follows to refusing
    /// it or back, as genuine RISC OS 5.30 was probed reading `A~0-9~5`; one
    /// at the start begins from every character allowed.
    fn parse(spec: &[u8]) -> Self {
        let mut set = Self([0; 4]);
        let mut allowing = true;
        if spec.first() == Some(&b'~') {
            set = Self([u64::MAX; 4]);
        }
        let mut at = 0;
        while let Some(&b) = spec.get(at) {
            if b == b'~' {
                allowing = !allowing;
                at += 1;
                continue;
            }
            let (first, after) = literal(spec, at);
            at = after;
            let last = match (spec.get(at), spec.get(at + 1)) {
                (Some(b'-'), Some(_)) => {
                    let (last, after) = literal(spec, at + 1);
                    at = after;
                    last
                }
                _ => first,
            };
            for code in first..=last {
                set.mark(code, allowing);
            }
        }
        set
    }

    const fn mark(&mut self, code: u8, allowed: bool) {
        let bit = 1 << (code & 63);
        let word = &mut self.0[(code >> 6) as usize];
        if allowed {
            *word |= bit;
        } else {
            *word &= !bit;
        }
    }
}

/// The character at `at` in `spec`, the one after it for `\`, and where the
/// next begins.
fn literal(spec: &[u8], at: usize) -> (u8, usize) {
    match spec.get(at) {
        Some(b'\\') => spec.get(at + 1).map_or((b'\\', at + 1), |&b| (b, at + 2)),
        Some(&b) => (b, at + 1),
        None => (0, at),
    }
}

impl Validation {
    /// The validation string `text` read; none where the memory for its
    /// sprites' names cannot be had.
    pub(crate) fn parse(text: &[u8]) -> Result<Self, TryReserveError> {
        let mut out = Self::default();
        for command in parts(text, b';') {
            let Some((&letter, rest)) = command.split_first() else {
                continue;
            };
            match letter.to_ascii_uppercase() {
                b'S' => {
                    let mut names = parts(rest, b',');
                    let first = unescaped(names.next().unwrap_or_default())?;
                    let second = names.next().map(unescaped).transpose()?;
                    out.sprites = Some((first, second));
                }
                b'R' => {
                    let mut numbers = parts(rest, b',');
                    out.border = decimal(numbers.next().unwrap_or_default()).map(|kind| Border {
                        kind,
                        pressed: numbers.next().and_then(decimal),
                    });
                }
                b'F' => {
                    let hex = |b: u8| char::from(b).to_digit(16);
                    if let [bg, fg, ..] = rest {
                        if let (Some(bg), Some(fg)) = (hex(*bg), hex(*fg)) {
                            out.font_colours = Some((bg, fg));
                        }
                    }
                }
                b'D' => out.display = rest.first().map(|_| literal(rest, 0).0),
                b'A' => out.allowed = Some(Allowed::parse(rest)),
                b'L' => {
                    let given = rest.first().is_some_and(u8::is_ascii_digit);
                    let spacing = match decimal(rest) {
                        Some(spacing) => spacing,
                        None if given => LINE_SPACING_MOST,
                        None => LINE_SPACING,
                    };
                    out.line_spacing = Some(spacing.min(LINE_SPACING_MOST));
                }
                b'P' => {
                    let mut fields = parts(rest, b',');
                    let sprite = unescaped(fields.next().unwrap_or_default())?;
                    let mut at = || fields.next().and_then(decimal).unwrap_or(0);
                    let active = (at(), at());
                    out.pointer = Some(PointerShape { sprite, active });
                }
                b'K' => {
                    for letter in rest {
                        let named = match letter.to_ascii_uppercase() {
                            b'R' => Keys::RETURN_MOVES,
                            b'A' => Keys::ARROWS_MOVE,
                            b'T' => Keys::TAB_MOVES,
                            b'N' => Keys::NOTIFY,
                            _ => Keys::default(),
                        };
                        out.keys = out.keys.with(named);
                    }
                }
                _ => {}
            }
        }
        Ok(out)
    }
}

/// Icon `icon`'s validation string, read from its task's memory and parsed:
/// none for an icon that has none.
pub(crate) fn of_icon(os: &mut Os<'_>, icon: &Icon) -> Result<Validation, Fail> {
    let pointer = icon.data[1];
    let has_one = icon.flags & flag::TEXT != 0 && icon.flags & flag::INDIRECTED != 0;
    if !has_one || pointer == 0 || pointer == u32::MAX {
        return Ok(Validation::default());
    }
    let (text, _) = os.read_until(pointer, MOST, |b| b < b' ')?;
    Validation::parse(&text).map_err(|_| os.no_memory())
}

/// `text`'s parts at each `separator` that no `\` escapes, their escapes
/// kept.
fn parts(text: &[u8], separator: u8) -> impl Iterator<Item = &[u8]> {
    let mut rest = Some(text);
    core::iter::from_fn(move || {
        let text = rest?;
        let mut at = 0;
        while let Some(&b) = text.get(at) {
            if b == b'\\' {
                at += 2;
            } else if b == separator {
                rest = text.get(at + 1..);
                return Some(&text[..at]);
            } else {
                at += 1;
            }
        }
        rest = None;
        Some(text)
    })
}

/// `part` with each `\` taken away and the character after it kept.
fn unescaped(part: &[u8]) -> Result<Vec<u8>, TryReserveError> {
    let mut out = Vec::new();
    out.try_reserve_exact(part.len())?;
    let mut at = 0;
    while at < part.len() {
        let (b, after) = literal(part, at);
        out.push(b);
        at = after;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(text: &[u8]) -> Validation {
        Validation::parse(text).expect("parsed")
    }

    #[test]
    fn a_validation_string_gives_its_sprites_border_colours_and_display_character() {
        let parsed = parsed(b"Sopt,popt;R5;F27;D*");
        assert_eq!(
            parsed.sprites,
            Some((b"opt".to_vec(), Some(b"popt".to_vec())))
        );
        assert_eq!(
            parsed.border,
            Some(Border {
                kind: 5,
                pressed: None
            })
        );
        assert_eq!(parsed.font_colours, Some((2, 7)));
        assert_eq!(parsed.display, Some(b'*'));
    }

    #[test]
    fn an_l_command_gives_its_spacing_and_a_p_command_its_sprite_and_active_point() {
        assert_eq!(parsed(b"L60").line_spacing, Some(60));
        assert_eq!(parsed(b"L").line_spacing, Some(40), "the default");
        assert_eq!(parsed(b"l99999999").line_spacing, Some(1 << 16));
        assert_eq!(
            parsed(b"L99999999999").line_spacing,
            Some(1 << 16),
            "past a word too"
        );
        assert_eq!(parsed(b"R2").line_spacing, None);
        let shape = |sprite: &[u8], active| PointerShape {
            sprite: sprite.to_vec(),
            active,
        };
        assert_eq!(
            parsed(b"Pptr_write,4,3;R2").pointer,
            Some(shape(b"ptr_write", (4, 3)))
        );
        assert_eq!(
            parsed(b"pptr_menu").pointer,
            Some(shape(b"ptr_menu", (0, 0))),
            "the active point its top left"
        );
        assert_eq!(parsed(b"L40").pointer, None);
    }

    #[test]
    fn an_r_command_gives_its_kind_and_the_colour_it_is_pressed_in() {
        let border = |text: &[u8]| parsed(text).border;
        assert_eq!(
            border(b"R5,11"),
            Some(Border {
                kind: 5,
                pressed: Some(11)
            })
        );
        assert_eq!(
            border(b"R6,255;Sx"),
            Some(Border {
                kind: 6,
                pressed: Some(255)
            })
        );
        assert_eq!(
            border(b"R2,"),
            Some(Border {
                kind: 2,
                pressed: None
            })
        );
        assert_eq!(border(b"R"), None, "no kind");
    }

    #[test]
    fn a_backslash_takes_the_next_character_as_it_is() {
        let parsed = parsed(b"Sa\\;b\\,c;r2;D\\;");
        assert_eq!(parsed.sprites, Some((b"a;b,c".to_vec(), None)));
        assert_eq!(
            parsed.border.map(|border| border.kind),
            Some(2),
            "commands are taken whatever their case"
        );
        assert_eq!(parsed.display, Some(b';'));
    }

    fn allowing(spec: &[u8]) -> Vec<u8> {
        let allowed = parsed(spec).allowed.expect("an A command");
        (0..=255).filter(|&code| allowed.permits(code)).collect()
    }

    #[test]
    fn allowed_characters_are_read_as_genuine_risc_os_5_reads_them() {
        assert_eq!(allowing(b"A0-9"), b"0123456789");
        assert_eq!(allowing(b"A0-9a"), b"0123456789a");
        assert_eq!(
            allowing(b"A\\-0-9"),
            b"-0123456789",
            "an escaped dash is a character"
        );
        let all_but_lower: Vec<u8> = (0..=255u8).filter(|c| !c.is_ascii_lowercase()).collect();
        assert_eq!(
            allowing(b"A~a-z"),
            all_but_lower,
            "a first ~ begins from every character"
        );
        let digits_but_five: Vec<u8> = (0..=255u8)
            .filter(|&c| !c.is_ascii_digit() || c == b'5')
            .collect();
        assert_eq!(allowing(b"A~0-9~5"), digits_but_five, "each ~ turns back");
        assert_eq!(allowing(b"Aa-;Kr"), b"-a", "a dash at the end is itself");
        assert_eq!(allowing(b"Az-a"), b"", "a range backwards holds nothing");
        assert_eq!(allowing(b"A\\~\\\\"), b"\\~");
    }

    #[test]
    fn a_k_command_s_letters_name_the_keys_that_move_and_those_given_on() {
        assert_eq!(parsed(b"Kr").keys, Keys::RETURN_MOVES);
        assert_eq!(
            parsed(b"kATnd;A0-9").keys,
            Keys::ARROWS_MOVE.with(Keys::TAB_MOVES).with(Keys::NOTIFY)
        );
        assert!(parsed(b"A0-9;Kn").allowed.is_some());
        assert_eq!(parsed(b"").keys, Keys::default());
    }
}
