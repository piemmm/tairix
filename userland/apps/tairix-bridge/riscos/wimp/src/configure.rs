//! The Window Manager's configuration keywords (`plans/RISCOS-EMULATOR.md`
//! §9.1), kept in CMOS as RISC OS 5.30 keeps them, each field exclusive-ored
//! with its default so a cleared CMOS gives it, and a value past what a
//! field holds made the nearest it does rather than refused. The Wimp reads
//! them as it needs them: which edges of the screen a window may cross, a
//! drag's and a double click's measures, the auto-scroll delay, and the
//! sprite pools' precedence. The rest are the TAIRiX desktop's own to
//! decide — its font, its icon bar, its furniture — and are kept for the
//! session's programs to read.

use tairix_riscos_kernel::cmos::WIMP_FLAGS;
use tairix_riscos_kernel::module::{Asked, Command, Refused};
use tairix_riscos_kernel::os::{Fail, Os, Regs};
use tairix_riscos_kernel::swi::os::read_unsigned::DECIMAL;
use tairix_riscos_kernel::swi::os::READ_UNSIGNED;
use tairix_riscos_kernel::swi::X;

use crate::window::Edges;

/// How a keyword's value is kept.
#[derive(Clone, Copy)]
enum Kept {
    /// A field of bits: its location, its lowest bit and its width.
    Field { at: u8, shift: u32, bits: u32 },
    /// Deciseconds: a nibble exclusive-ored with its default, a value past
    /// fifteen kept in tens with a flag, at most 150.
    Delay {
        at: u8,
        high: bool,
        default: u32,
        tens: (u8, u32),
    },
    /// OS units, in fours exclusive-ored with eight, at most 124.
    Distance { at: u8 },
    /// OS units a second, or a second squared, one of [`RATES`]: its place
    /// exclusive-ored with its default's.
    Rate { at: u8, default: u32, squared: bool },
    /// One of two words, by a bit.
    Choice {
        at: u8,
        bit: u32,
        words: [&'static [u8]; 2],
    },
}

/// The icon bar's speeds and accelerations, which a value is rounded down to.
const RATES: [u32; 8] = [0, 20, 50, 100, 200, 500, 1000, 2000];

const FLAGS: Kept = Kept::Field {
    at: WIMP_FLAGS,
    shift: 0,
    bits: 8,
};
const FONT: Kept = Kept::Field {
    at: 0x8C,
    shift: 1,
    bits: 4,
};
const DRAG_DELAY: Kept = Kept::Delay {
    at: 0xDD,
    high: false,
    default: 5,
    tens: (0xDE, 0),
};
const DRAG_MOVE: Kept = Kept::Distance { at: 0xDE };
const DOUBLE_DELAY: Kept = Kept::Delay {
    at: 0xDF,
    high: false,
    default: 10,
    tens: (0x16, 0),
};
const DOUBLE_MOVE: Kept = Kept::Distance { at: 0x16 };
const AUTO_MENU_DELAY: Kept = Kept::Delay {
    at: 0x17,
    high: false,
    default: 10,
    tens: (0x17, 4),
};
const MENU_DRAG_DELAY: Kept = Kept::Delay {
    at: 0x1B,
    high: false,
    default: 10,
    tens: (0x1B, 4),
};
const ICON_BAR_SPEED: Kept = Kept::Rate {
    at: 0x17,
    default: 4,
    squared: false,
};
const ICON_BAR_ACCELERATION: Kept = Kept::Rate {
    at: 0x1B,
    default: 3,
    squared: true,
};
const SPRITE_PRECEDENCE: Kept = Kept::Choice {
    at: 0x8C,
    bit: 5,
    words: [b"RAM", b"ROM"],
};
const BUTTON_TYPE: Kept = Kept::Choice {
    at: 0x8C,
    bit: 6,
    words: [b"Click", b"Release"],
};
const ICONISE_BUTTON: Kept = Kept::Choice {
    at: 0xDE,
    bit: 7,
    words: [b"Off", b"On"],
};
const AUTO_FRONT_ICON_BAR: Kept = Kept::Choice {
    at: 0x16,
    bit: 7,
    words: [b"On", b"Off"],
};
const AUTO_FRONT_DELAY: Kept = Kept::Delay {
    at: 0xDF,
    high: true,
    default: 5,
    tens: (0x16, 1),
};
const AUTO_SCROLL_DELAY: Kept = Kept::Delay {
    at: 0xDD,
    high: true,
    default: 5,
    tens: (0xDE, 1),
};
const CLICK_SUBMENU: Kept = Kept::Choice {
    at: 0xBC,
    bit: 0,
    words: [b"Off", b"On"],
};

/// The keywords, as RISC OS 5.30's Window Manager lists them.
pub(crate) const COMMANDS: [Command; 17] = [
    Command::configure(
        "WimpFlags",
        "*Configure WimpFlags sets the Window Manager's behaviour flags, a number from 0 to 255.",
        |os, regs| keyword(os, "WimpFlags", FLAGS, regs),
    ),
    Command::configure(
        "WimpFont",
        "*Configure WimpFont sets which font the desktop's text is set in; the TAIRiX desktop's face is kept.",
        |os, regs| keyword(os, "WimpFont", FONT, regs),
    ),
    Command::configure(
        "WimpDragDelay",
        "*Configure WimpDragDelay sets how long a button is held before a press becomes a drag, in tenths of a second.",
        |os, regs| keyword(os, "WimpDragDelay", DRAG_DELAY, regs),
    ),
    Command::configure(
        "WimpDragMove",
        "*Configure WimpDragMove sets how far the pointer moves before a press becomes a drag, in OS units.",
        |os, regs| keyword(os, "WimpDragMove", DRAG_MOVE, regs),
    ),
    Command::configure(
        "WimpDoubleClickDelay",
        "*Configure WimpDoubleClickDelay sets how soon a second click makes a double click, in tenths of a second.",
        |os, regs| keyword(os, "WimpDoubleClickDelay", DOUBLE_DELAY, regs),
    ),
    Command::configure(
        "WimpDoubleClickMove",
        "*Configure WimpDoubleClickMove sets how far apart a double click's clicks may be, in OS units.",
        |os, regs| keyword(os, "WimpDoubleClickMove", DOUBLE_MOVE, regs),
    ),
    Command::configure(
        "WimpAutoMenuDelay",
        "*Configure WimpAutoMenuDelay sets how long the pointer rests on a menu entry before its submenu opens, in tenths of a second.",
        |os, regs| keyword(os, "WimpAutoMenuDelay", AUTO_MENU_DELAY, regs),
    ),
    Command::configure(
        "WimpMenuDragDelay",
        "*Configure WimpMenuDragDelay sets how long a submenu waits for the pointer to reach it, in tenths of a second.",
        |os, regs| keyword(os, "WimpMenuDragDelay", MENU_DRAG_DELAY, regs),
    ),
    Command::configure(
        "WimpIconBarSpeed",
        "*Configure WimpIconBarSpeed sets how fast the icon bar scrolls, in OS units a second.",
        |os, regs| keyword(os, "WimpIconBarSpeed", ICON_BAR_SPEED, regs),
    ),
    Command::configure(
        "WimpIconBarAcceleration",
        "*Configure WimpIconBarAcceleration sets how fast the icon bar's scrolling gathers speed, in OS units a second squared.",
        |os, regs| keyword(os, "WimpIconBarAcceleration", ICON_BAR_ACCELERATION, regs),
    ),
    Command::configure(
        "WimpSpritePrecedence",
        "*Configure WimpSpritePrecedence sets which sprite pool is looked in first: RAM or ROM.",
        |os, regs| keyword(os, "WimpSpritePrecedence", SPRITE_PRECEDENCE, regs),
    ),
    Command::configure(
        "WimpButtonType",
        "*Configure WimpButtonType sets whether a menu's choice is made on a click or a release.",
        |os, regs| keyword(os, "WimpButtonType", BUTTON_TYPE, regs),
    ),
    Command::configure(
        "WimpIconiseButton",
        "*Configure WimpIconiseButton sets whether windows have an iconise button.",
        |os, regs| keyword(os, "WimpIconiseButton", ICONISE_BUTTON, regs),
    ),
    Command::configure(
        "WimpAutoFrontIconBar",
        "*Configure WimpAutoFrontIconBar sets whether the icon bar comes to the front at the pointer.",
        |os, regs| keyword(os, "WimpAutoFrontIconBar", AUTO_FRONT_ICON_BAR, regs),
    ),
    Command::configure(
        "WimpAutoFrontDelay",
        "*Configure WimpAutoFrontDelay sets how long the pointer waits before the icon bar comes to the front, in tenths of a second.",
        |os, regs| keyword(os, "WimpAutoFrontDelay", AUTO_FRONT_DELAY, regs),
    ),
    Command::configure(
        "WimpAutoScrollDelay",
        "*Configure WimpAutoScrollDelay sets how long a window waits before it scrolls itself, in tenths of a second.",
        |os, regs| keyword(os, "WimpAutoScrollDelay", AUTO_SCROLL_DELAY, regs),
    ),
    Command::configure(
        "WimpClickSubmenu",
        "*Configure WimpClickSubmenu sets whether a click on a menu entry opens its submenu.",
        |os, regs| keyword(os, "WimpClickSubmenu", CLICK_SUBMENU, regs),
    ),
];

/// Keyword `name`, kept as `kept`, asked what R0 asks.
fn keyword(os: &mut Os<'_>, name: &str, kept: Kept, regs: &mut Regs) -> Result<(), Fail> {
    match Asked::of(regs.r[0]) {
        Asked::Syntax => match kept {
            Kept::Choice { words, .. } => line(os, name, &[words[0], b"|", words[1]]),
            _ => line(os, name, &[b"<D>"]),
        },
        Asked::Status => {
            let value = read(os, kept)?;
            let digits = tairix_riscos_kernel::Decimal::of(value.cast_signed());
            match kept {
                Kept::Choice { words, .. } => line(os, name, &[words[usize::from(value != 0)]]),
                Kept::Field { .. } => line(os, name, &[digits.as_bytes()]),
                Kept::Delay { .. } => line(os, name, &[digits.as_bytes(), b" * 1/10 second"]),
                Kept::Distance { .. } => line(os, name, &[digits.as_bytes(), b" OS Units"]),
                Kept::Rate { squared: false, .. } => {
                    line(os, name, &[digits.as_bytes(), b" OS Units / second"])
                }
                Kept::Rate { squared: true, .. } => {
                    line(os, name, &[digits.as_bytes(), b" OS Units / second\xB2"])
                }
            }
        }
        Asked::Set(text) => write(os, kept, text),
    }
}

/// A listing's line: the keyword, then what follows it, aligned as RISC OS
/// 5.30's Window Manager aligns its own.
fn line(os: &mut Os<'_>, name: &str, parts: &[&[u8]]) -> Result<(), Fail> {
    const COLUMN: usize = 11;
    os.write_text(name.as_bytes())?;
    let gap = COLUMN
        .checked_sub(name.len())
        .filter(|&gap| gap > 1)
        .unwrap_or(2);
    os.write_text(&b"           "[..gap])?;
    for part in parts {
        os.write_text(part)?;
    }
    os.write_text(b"\n\r")
}

fn cmos(os: &mut Os<'_>, at: u8) -> Result<u32, Fail> {
    os.read_cmos(at).map(u32::from)
}

/// The value `kept` holds.
fn read(os: &mut Os<'_>, kept: Kept) -> Result<u32, Fail> {
    Ok(match kept {
        Kept::Field { at, shift, bits } => (cmos(os, at)? >> shift) & ((1 << bits) - 1),
        Kept::Delay {
            at,
            high,
            default,
            tens,
        } => {
            let byte = cmos(os, at)?;
            let nibble = (if high { byte >> 4 } else { byte }) & 0xF;
            let scale = if cmos(os, tens.0)? >> tens.1 & 1 == 0 {
                1
            } else {
                10
            };
            (nibble ^ default) * scale
        }
        Kept::Distance { at } => (((cmos(os, at)? >> 2) & 0x1F) ^ 8) * 4,
        Kept::Rate { at, default, .. } => RATES[(((cmos(os, at)? >> 5) & 7) ^ default) as usize],
        Kept::Choice { at, bit, .. } => (cmos(os, at)? >> bit) & 1,
    })
}

/// `kept` set from the text at `text`: a number, or one of a choice's words.
fn write(os: &mut Os<'_>, kept: Kept, text: u32) -> Result<(), Fail> {
    if let Kept::Choice { at, bit, words } = kept {
        let (typed, _) = os.read_until(text, 16, |b| b <= b' ')?;
        let Some(chosen) = words
            .iter()
            .position(|word| word.eq_ignore_ascii_case(&typed))
        else {
            return Err(Refused::BadOption.fail());
        };
        return set_bits(os, at, bit, 1, u32::from(chosen == 1));
    }
    let mut regs = Regs::default();
    regs.r[..2].copy_from_slice(&[DECIMAL, text]);
    if os.perform(X | READ_UNSIGNED, &mut regs).is_err() {
        return Err(Refused::NumberNeeded.fail());
    }
    let value = regs.r[2];
    match kept {
        Kept::Field { at, shift, bits } => {
            set_bits(os, at, shift, bits, value.min((1 << bits) - 1))
        }
        Kept::Delay {
            at,
            high,
            default,
            tens,
        } => {
            let (nibble, scaled) = match value {
                0..=15 => (value, false),
                16..=19 => (15, false),
                _ => (value.min(150) / 10, true),
            };
            set_bits(os, at, if high { 4 } else { 0 }, 4, nibble ^ default)?;
            set_bits(os, tens.0, tens.1, 1, u32::from(scaled))
        }
        Kept::Distance { at } => set_bits(os, at, 2, 5, (value.min(124) / 4) ^ 8),
        Kept::Rate { at, default, .. } => {
            let place = RATES.iter().rposition(|&rate| rate <= value).unwrap_or(0);
            set_bits(os, at, 5, 3, crate::len32(place) ^ default)
        }
        Kept::Choice { .. } => Ok(()),
    }
}

/// `bits` bits of CMOS byte `at` from bit `shift` made `value`.
fn set_bits(os: &mut Os<'_>, at: u8, shift: u32, bits: u32, value: u32) -> Result<(), Fail> {
    let mask = ((1 << bits) - 1) << shift;
    let byte = (cmos(os, at)? & !mask) | ((value << shift) & mask);
    os.write_cmos(at, byte.to_le_bytes()[0])
}

/// The edges of the screen an open window is kept within, as configured.
pub(crate) fn screen_edges(os: &mut Os<'_>) -> Result<Edges, Fail> {
    const OFF_RIGHT_AND_BOTTOM: u32 = 1 << 5;
    const OFF_LEFT_AND_TOP: u32 = 1 << 6;
    let flags = read(os, FLAGS)?;
    Ok(Edges {
        left_and_top: flags & OFF_LEFT_AND_TOP == 0,
        right_and_bottom: flags & OFF_RIGHT_AND_BOTTOM == 0,
    })
}

/// The measures of a drag and a double click as configured, in
/// centiseconds and OS units.
pub(crate) struct Measures {
    pub(crate) drag_delay: u32,
    pub(crate) drag_move: u32,
    pub(crate) double_delay: u32,
    pub(crate) double_move: u32,
}

pub(crate) fn measures(os: &mut Os<'_>) -> Result<Measures, Fail> {
    Ok(Measures {
        drag_delay: read(os, DRAG_DELAY)? * 10,
        drag_move: read(os, DRAG_MOVE)?,
        double_delay: read(os, DOUBLE_DELAY)? * 10,
        double_move: read(os, DOUBLE_MOVE)?,
    })
}

/// The auto-scroll delay, in centiseconds.
pub(crate) fn auto_scroll_delay(os: &mut Os<'_>) -> Result<u32, Fail> {
    Ok(read(os, AUTO_SCROLL_DELAY)? * 10)
}

/// Whether the ROM pool is looked in before the RAM pool.
pub(crate) fn rom_first(os: &mut Os<'_>) -> Result<bool, Fail> {
    Ok(read(os, SPRITE_PRECEDENCE)? != 0)
}

/// Whether windows with a close icon have an iconise button.
pub(crate) fn iconise_button(os: &mut Os<'_>) -> Result<bool, Fail> {
    Ok(read(os, ICONISE_BUTTON)? != 0)
}
