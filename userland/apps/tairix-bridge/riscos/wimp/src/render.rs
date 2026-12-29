//! The Wimp's drawing of icons (`plans/RISCOS-EMULATOR.md` §9.4) into
//! whatever output is switched to — a window's surface while it is redrawn —
//! through the SWIs a task's own drawing goes through: an icon's background
//! filled, its sprite plotted from its window's sprite area or the Wimp's
//! pools, its border drawn as its flags and validation string ask, and its
//! text set in the desktop font, aligned in its box as its flags say, each as
//! genuine RISC OS 5.30 draws it for the icon's state.

use alloc::vec::Vec;
use core::ops::Range;

use tairix_riscos_kernel::desktop::{coord, held, COORD_MOST};
use tairix_riscos_kernel::memory::SPRITES as SYSTEM_SPRITES;
use tairix_riscos_kernel::os::{Fail, Os, Regs};
use tairix_riscos_kernel::swi::colour_trans::SET_FONT_COLOURS;
use tairix_riscos_kernel::swi::font::{
    FIND_FONT, LOSE_FONT, PAINT, READ_INFO as FONT_READ_INFO, SCAN_STRING,
};
use tairix_riscos_kernel::swi::os::{READ_DYNAMIC_AREA, READ_VAR_VAL, SPRITE_OP};
use tairix_riscos_kernel::swi::sprite_op::{
    BY_NAME, BY_PALETTE, BY_POINTER, COLOUR_MAPPING, PUT_SCALED, SELECT, THROUGH_MASK,
};
use tairix_riscos_kernel::swi::X;
use tairix_riscos_vdu::render::text_at_graphics;
use tairix_vdu::code::Control;

use crate::colour::{drawn, shaded as shade, FONT_OFFSET, WHITE};
use crate::highlight::Highlight;
use crate::icon::{flag, Icon};
use crate::mode::TEXT_AT_GRAPHICS;
use crate::rect::Rect;
use crate::validation::{Border, Validation};

/// The most of an icon's text the Wimp draws or edits: a bound on what one
/// icon may have it read and lay out, far past any field's text.
pub(crate) const TEXT_MOST: usize = 4096;
/// The most of a sprite's name.
pub(crate) const NAME_MOST: usize = 12;
/// The space before and after a line of text inside its icon's border, in
/// OS units, as genuine RISC OS 5.30 sets it: more beside an outline font.
const OUTLINE_MARGIN: i32 = 8;
const SYSTEM_MARGIN: i32 = 6;
/// The room formatted text gives up across its icon, in OS units, as
/// genuine RISC OS 5.30 breaks its lines in either face.
const FORMATTED_MARGINS: i32 = 16;
/// How far a selection's box reaches before its first character, and how
/// far in from the icon's top and bottom it stands, in OS units.
const SELECTION_LEAD: i32 = 2;
const SELECTION_INSET: i32 = 4;
/// The width of each of a shaped border's rings, in OS units.
const BAND: i32 = 4;
/// The Wimp colours shaped borders are drawn in, and the one an action
/// button is filled with while pressed where its `R` names none.
const LIGHT: u32 = 0;
const RING: u32 = 1;
const MID: u32 = 2;
const PRESSED: u32 = 3;
const DARK: u32 = 4;
const CREAM: u32 = 12;
/// The GCOL action that exclusive-ors what is plotted with what is there.
const EXCLUSIVE_OR: u32 = 3;
/// Millipoints in an OS unit.
const MILLIPOINTS: i32 = 400;
/// `Font_Paint`'s and `Font_ScanString`'s flag taking coordinates in OS
/// units, and the one taking a handle in R0.
const PAINT_OS_UNITS: u32 = 1 << 4;
const GIVEN_HANDLE: u32 = 1 << 8;
/// The font the Wimp sets text in where none is named.
const DESKTOP_FONT: &[u8] = b"Desktop.Medium";
/// The desktop font's size, in sixteenths of a point, where none is set.
const DESKTOP_SIZE: u32 = 12 * 16;
/// A system font character's size, in OS units.
const SYSTEM_WIDTH: i32 = 16;
const SYSTEM_HEIGHT: i32 = 32;
/// How far the caret in system font text reaches below it and above it, in
/// OS units, and the height's flag that makes it a VDU 5 caret, as genuine
/// RISC OS 5.30 gives it.
const SYSTEM_CARET_BELOW: i32 = 2;
const SYSTEM_CARET_ABOVE: i32 = 6;
const VDU5_CARET: i32 = 1 << 24;

/// The face the desktop's text is set in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Face {
    /// An outline font, by its handle.
    Outline(u32),
    System,
}

/// An icon's text, sprite name and validation, read from its data.
struct Content {
    text: Vec<u8>,
    sprite: Option<SpriteName>,
    validation: Validation,
}

/// Where an icon's sprite is found.
pub(crate) enum SpriteName {
    /// By name, in `area`, 1 for the Wimp's pools.
    Named { name: Vec<u8>, area: u32 },
    /// By its address, in `area`.
    At { sprite: u32, area: u32 },
}

/// The bytes at `at` up to the first control character, at most `most`.
fn control_terminated(os: &mut Os<'_>, at: u32, most: usize) -> Result<Vec<u8>, Fail> {
    Ok(os.read_until(at, most, |b| b < b' ')?.0)
}

/// The text of indirected icon `icon`, read from its task's memory up to a
/// control character, no more than its buffer holds nor [`TEXT_MOST`].
pub(crate) fn indirected_text(os: &mut Os<'_>, icon: &Icon) -> Result<Vec<u8>, Fail> {
    let [buffer, _, size] = icon.data;
    control_terminated(os, buffer, (size as usize).min(TEXT_MOST))
}

/// [`indirected_text`] where it is the whole of the buffer's text: none
/// where it runs on past [`TEXT_MOST`], which no edit may cut short.
pub(crate) fn whole_text(os: &mut Os<'_>, icon: &Icon) -> Result<Option<Vec<u8>>, Fail> {
    let [buffer, _, size] = icon.data;
    let (text, ended) = os.read_until(buffer, (size as usize).min(TEXT_MOST), |b| b < b' ')?;
    Ok((ended || size as usize <= TEXT_MOST).then_some(text))
}

/// The text `icon` shows, at most `most` bytes of it: none for an icon
/// that is not text.
pub(crate) fn icon_text(os: &mut Os<'_>, icon: &Icon, most: usize) -> Result<Vec<u8>, Fail> {
    if icon.flags & flag::TEXT == 0 {
        return Ok(Vec::new());
    }
    if icon.flags & flag::INDIRECTED == 0 {
        let mut text = inline_text(icon.data);
        text.truncate(most);
        return Ok(text);
    }
    let [buffer, _, size] = icon.data;
    control_terminated(os, buffer, (size as usize).min(most))
}

/// The text of `data`'s twelve bytes, up to a control character.
pub(crate) fn inline_text(data: [u32; 3]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for word in data {
        for b in word.to_le_bytes() {
            if b < b' ' {
                return bytes;
            }
            if !tairix_util::fallible::push(&mut bytes, b) {
                return bytes;
            }
        }
    }
    bytes
}

impl Content {
    /// The sprite it shows as `flags` leave it, its pressed one while it is
    /// selected, readied; none where it has none or it is not there.
    fn readied_sprite(&self, os: &mut Os<'_>, flags: u32) -> Result<Option<Readied>, Fail> {
        let Some(sprite) = &self.sprite else {
            return Ok(None);
        };
        let pressed = self
            .validation
            .sprites
            .as_ref()
            .and_then(|(_, pressed)| pressed.as_ref())
            .filter(|_| flags & flag::SELECTED != 0);
        let shown = match (pressed, sprite) {
            (Some(name), SpriteName::Named { area, .. })
            | (None, SpriteName::Named { name, area }) => SpriteName::Named {
                name: name.clone(),
                area: *area,
            },
            (_, SpriteName::At { sprite, area }) => SpriteName::At {
                sprite: *sprite,
                area: *area,
            },
        };
        ready(os, &shown, flags & flag::HALF_SIZE != 0)
    }

    /// Whether, selected as `flags` say, it shows the pressed sprite its
    /// validation names, which stands for its selection: its colours are not
    /// exchanged and no sprite of it is highlighted.
    fn pressed(&self, flags: u32) -> bool {
        flags & flag::SELECTED != 0
            && self.sprite.is_some()
            && self
                .validation
                .sprites
                .as_ref()
                .is_some_and(|(_, pressed)| pressed.is_some())
    }

    fn of(os: &mut Os<'_>, icon: &Icon, window_area: u32) -> Result<Self, Fail> {
        let flags = icon.flags;
        let is_text = flags & flag::TEXT != 0;
        let is_sprite = flags & flag::SPRITE != 0;
        if flags & flag::INDIRECTED == 0 {
            let text = inline_text(icon.data);
            let sprite = is_sprite.then(|| SpriteName::Named {
                name: text.clone(),
                area: window_area,
            });
            return Ok(Self {
                text: if is_text { text } else { Vec::new() },
                sprite,
                validation: Validation::default(),
            });
        }
        let [first, second, length] = icon.data;
        if is_text {
            let text = indirected_text(os, icon)?;
            let validation = crate::validation::of_icon(os, icon)?;
            let sprite = if is_sprite {
                Some(match &validation.sprites {
                    Some((name, _)) => SpriteName::Named {
                        name: name.clone(),
                        area: window_area,
                    },
                    None => SpriteName::Named {
                        name: text.clone(),
                        area: window_area,
                    },
                })
            } else {
                None
            };
            return Ok(Self {
                text,
                sprite,
                validation,
            });
        }
        // An indirected sprite icon: its name or the sprite itself, and its
        // own area. The name ends where it ends, whatever length the icon
        // gives it: RISC OS 5.30 looks only at whether that is nought.
        let sprite = if length == 0 {
            SpriteName::At {
                sprite: first,
                area: second,
            }
        } else {
            SpriteName::Named {
                name: control_terminated(os, first, NAME_MOST)?,
                area: second,
            }
        };
        Ok(Self {
            text: Vec::new(),
            sprite: is_sprite.then_some(sprite),
            validation: Validation::default(),
        })
    }
}

/// What of an icon's text is selected, and the colour the selected
/// characters are drawn in, `&BBGGRR00`: the colour the icon stands on.
struct Selected {
    range: Range<usize>,
    ground: u32,
}

/// Window `handle`'s icons that `rect`, in screen units, meets, drawn, the
/// caret's selection with them.
pub(crate) fn icons(os: &mut Os<'_>, handle: u32, rect: Rect) -> Result<(), Fail> {
    let found = crate::window::with_window(os, handle, |window| {
        let offset = window.work_to_screen();
        let mut met = Vec::new();
        let live = (0..).zip(&window.icons).filter(|(_, icon)| !icon.deleted());
        for (n, icon) in live {
            let shown = icon.bbox.moved(offset.0, offset.1).intersection(rect);
            if shown.is_some() && !tairix_util::fallible::push(&mut met, (n, *icon)) {
                return None;
            }
        }
        Some((met, window.sprite_area, offset, window.work_area_colour()))
    })?;
    let (met, area, offset, colour) = found.ok_or_else(|| os.no_memory())?;
    let work_area = work_area_shown(os, colour)?;
    let selection = crate::with(os, |wimp| {
        let caret = wimp.caret.filter(|caret| caret.window == handle)?;
        Some((caret.icon as usize, caret.selection?.range()))
    })?;
    let place = Place {
        area,
        offset,
        work_area,
    };
    for (n, icon) in met {
        let selected = selection
            .as_ref()
            .filter(|(icon, _)| *icon == n)
            .map(|(_, range)| range.clone());
        plot(os, &icon, &place, selected, rect)?;
    }
    Ok(())
}

/// Where an icon is drawn: the sprite area its sprites are found in where
/// its data names none, the offset from its window's work area to the
/// screen, and the colour of the work area it stands on, `&BBGGRR00`, none
/// where that is left undrawn.
pub(crate) struct Place {
    pub(crate) area: u32,
    pub(crate) offset: (i32, i32),
    pub(crate) work_area: Option<u32>,
}

/// Work-area colour `colour` as the screen shows it.
fn work_area_shown(os: &mut Os<'_>, colour: Option<u8>) -> Result<Option<u32>, Fail> {
    colour
        .map(|colour| crate::colour::shown(os, u32::from(colour)))
        .transpose()
}

/// `Wimp_PlotIcon`: R1's icon block drawn in the window being redrawn, at
/// its work-area place.
pub(crate) fn plot_icon(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let icon = crate::icon::read(os, regs.r[1])?;
    os.write_text(TEXT_AT_GRAPHICS)?;
    let drawing = crate::with(os, |wimp| {
        wimp.redrawing
            .as_ref()
            .map(|running| (running.window(), running.given()))
    })?;
    let whole = crate::canvas::bounds(os);
    let Some((handle, given)) = drawing else {
        let place = Place {
            area: 1,
            offset: (0, 0),
            work_area: None,
        };
        return plot(os, &icon, &place, None, whole);
    };
    let (area, offset, colour) = crate::window::with_window(os, handle, |window| {
        (
            window.sprite_area,
            window.work_to_screen(),
            window.work_area_colour(),
        )
    })?;
    let work_area = work_area_shown(os, colour)?;
    let place = Place {
        area,
        offset,
        work_area,
    };
    plot(os, &icon, &place, None, given.unwrap_or(whole))
}

/// The size on the desktop, in OS units, of the sprite `icon` shows: none
/// where it is not there.
pub(crate) fn sprite_size(os: &mut Os<'_>, icon: &Icon) -> Result<Option<(i32, i32)>, Fail> {
    let content = Content::of(os, icon, 0)?;
    let sprite = content.readied_sprite(os, icon.flags)?;
    Ok(sprite.map(|sprite| (sprite.width, sprite.height)))
}

/// `icon` drawn at `place`, `selection` of its text shown selected, within
/// `clip`, the graphics window, its text within its border.
pub(crate) fn plot(
    os: &mut Os<'_>,
    icon: &Icon,
    place: &Place,
    selection: Option<Range<usize>>,
    clip: Rect,
) -> Result<(), Fail> {
    let bbox = icon.bbox.moved(place.offset.0, place.offset.1);
    let content = Content::of(os, icon, place.area)?;
    let flags = icon.flags;
    let pixel = 1 << os.desktop_screen().eig;
    let edge = Edge::of(flags, content.validation.border);
    let look = Look::of(os, flags, &content, edge, place.work_area)?;
    let inside = inset(bbox, edge.width(pixel));
    if let Some(mask) = look.inverted {
        fill_with(os, bbox, mask, EXCLUSIVE_OR)?;
    }
    if let Some(colour) = look.fill {
        fill(os, inside, colour)?;
    }
    let sprite = content.readied_sprite(os, flags)?;
    let layout = Layout::of(flags, bbox, inside, sprite.as_ref().map_or(0, |s| s.width));
    // The border is drawn over the sprite, which reaches the box's edges.
    if let Some(sprite) = &sprite {
        let (x, y) = layout.sprite_at(sprite.width, sprite.height);
        sprite.coloured(os, look.highlight)?.put(os, x, y)?;
    }
    edge.draw(os, bbox, pixel, &look)?;
    if content.text.is_empty() {
        return Ok(());
    }
    let shown: Vec<u8> = match content.validation.display {
        Some(shown) => content.text.iter().map(|_| shown).collect(),
        None => content.text,
    };
    if let Some(spacing) = content.validation.line_spacing.filter(|_| !icon.writable()) {
        // Lines past the icon are drawn there too, as genuine RISC OS 5.30
        // draws them.
        return formatted(os, &shown, &layout, &look, spacing);
    }
    let Some(shown_in) = inside.intersection(clip) else {
        return Ok(());
    };
    let shown_selected = selection.map(|range| Selected {
        range: range.start.min(shown.len())..range.end.min(shown.len()),
        ground: look.fill.or(place.work_area).unwrap_or(look.ground),
    });
    graphics_window(os, shown_in)?;
    let drawn = text(os, &shown, &layout, &look, shown_selected.as_ref());
    graphics_window(os, clip)?;
    drawn
}

/// How an icon is drawn for its state, as genuine RISC OS 5.30 draws it,
/// each colour `&BBGGRR00` as the screen shows it.
struct Look {
    /// Its background, where one is drawn.
    fill: Option<u32>,
    /// Its text's colour.
    text: u32,
    /// What its text is set against where no box stands behind it.
    ground: u32,
    /// A plain border's colour, and an `R7`'s line's.
    edge: u32,
    /// The box a selected icon's text stands on beside its sprite.
    text_box: Option<u32>,
    /// What its whole box is exclusive-ored with before anything of it is
    /// drawn.
    inverted: Option<u32>,
    /// An action button's border is drawn pressed.
    sunk: bool,
    /// Its shaped border's colours are shaded.
    shaded: bool,
    /// How its sprite is shown.
    highlight: Option<Highlight>,
}

impl Look {
    /// As genuine RISC OS 5.30 draws an icon of `flags` holding `content`,
    /// bordered by `edge`, on a work area of colour `work_area`. Text beside
    /// a sprite stands on a box of the background, or of the foreground once
    /// selected; selected text alone in an unfilled icon is drawn inverted,
    /// its box exclusive-ored with the inverse of its background and what is
    /// drawn in it given the colours that leaves. A shaded icon's colours are
    /// greyed, a plain one's never into its work area's colour, nor its fill
    /// out of it. A pressed sprite stands for the whole of its selection.
    fn of(
        os: &mut Os<'_>,
        flags: u32,
        content: &Content,
        edge: Edge,
        work_area: Option<u32>,
    ) -> Result<Self, Fail> {
        let (background, foreground) = content
            .validation
            .font_colours
            .filter(|_| flags & flag::FONT != 0)
            .unwrap_or((
                (flags >> flag::BACKGROUND_SHIFT) & 15,
                (flags >> flag::FOREGROUND_SHIFT) & 15,
            ));
        let bg = crate::colour::shown(os, background)?;
        let fg = crate::colour::shown(os, foreground)?;
        let selected = flags & flag::SELECTED != 0 && !content.pressed(flags);
        let shaded = flags & flag::SHADED != 0;
        let filled = flags & flag::FILLED != 0;
        let text = flags & flag::TEXT != 0;
        let sprite = content.sprite.is_some();
        let ringed = matches!(edge, Edge::Shaped { .. });
        let tint = |colour: u32| if shaded { shade(colour) } else { colour };
        let fill_tint = |colour: u32| {
            if ringed || Some(colour) != work_area {
                tint(colour)
            } else {
                colour
            }
        };
        let look = |fill: Option<u32>, ink: u32, ground: u32| Self {
            fill,
            text: ink,
            ground,
            edge: ink,
            text_box: None,
            inverted: None,
            sunk: selected,
            shaded: shaded && ringed,
            highlight: Highlight::of(selected, shaded),
        };
        let boxed = |look: Self, colour: u32| Self {
            text_box: (text && sprite).then_some(colour),
            ..look
        };
        Ok(match edge {
            Edge::Shaped {
                kind: 5 | 6,
                pressed,
            } if selected => {
                let pressed = tint(crate::colour::shown(os, pressed)?);
                boxed(look(Some(pressed), tint(fg), pressed), pressed)
            }
            _ if selected && (filled || text && sprite) => {
                let ground = fill_tint(fg);
                boxed(look(filled.then_some(ground), tint(bg), ground), ground)
            }
            _ if selected && text && shaded => {
                let fill = fill_tint(fg);
                look(Some(fill), tint(bg), fill)
            }
            _ if selected && text => {
                let inverse = bg ^ WHITE;
                Self {
                    inverted: Some(inverse),
                    ..look(None, fg ^ inverse, bg)
                }
            }
            _ if selected => look(None, tint(bg), fill_tint(bg)),
            _ => {
                let ink = if ringed || filled || !shaded || Some(shade(fg)) != work_area {
                    tint(fg)
                } else {
                    fg
                };
                let ground = fill_tint(bg);
                boxed(look(filled.then_some(ground), ink, ground), ground)
            }
        })
    }
}

/// Wimp colour `colour` as the screen shows it, shaded where `shaded` asks.
fn ink(os: &mut Os<'_>, colour: u32, shaded: bool) -> Result<u32, Fail> {
    let word = crate::colour::entry(os, colour)?;
    Ok(if shaded { shade(word) } else { drawn(word) })
}

/// An icon's border, as its flags and its validation's `R` give it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Edge {
    None,
    /// A pixel's line in the text's colour: the plain border, and an `R` of
    /// a kind RISC OS draws no shape for.
    Line,
    /// `R1` to `R7`; an action button, 5 or 6, filled with Wimp colour
    /// `pressed` while it is selected.
    Shaped {
        kind: u32,
        pressed: u32,
    },
}

impl Edge {
    fn of(flags: u32, border: Option<Border>) -> Self {
        if flags & flag::BORDER == 0 {
            return Self::None;
        }
        match border {
            Some(Border {
                kind: kind @ 1..=7,
                pressed,
            }) => Self::Shaped {
                kind,
                pressed: pressed.map_or(PRESSED, |colour| colour & 15),
            },
            _ => Self::Line,
        }
    }

    /// How far it reaches in from the icon's box, a pixel being `pixel` OS
    /// units.
    const fn width(self, pixel: i32) -> i32 {
        match self {
            Self::None => 0,
            Self::Line => pixel,
            Self::Shaped { kind, .. } => {
                let line = if kind == 7 { pixel } else { 0 };
                crate::len32(rings(kind, false).len()).cast_signed() * BAND + line
            }
        }
    }

    /// Drawn round the inside of `bbox` as `look` has it.
    fn draw(self, os: &mut Os<'_>, bbox: Rect, pixel: i32, look: &Look) -> Result<(), Fail> {
        match self {
            Self::None => {}
            Self::Line => frame(os, bbox, pixel, (look.edge, look.edge))?,
            Self::Shaped { kind, .. } => {
                let mut inside = bbox;
                for &(top_left, bottom_right) in rings(kind, look.sunk) {
                    let colours = (
                        ink(os, top_left, look.shaded)?,
                        ink(os, bottom_right, look.shaded)?,
                    );
                    for _ in 0..(BAND / pixel).max(1) {
                        frame(os, inside, pixel, colours)?;
                        inside = inset(inside, pixel);
                    }
                }
                if kind == 7 {
                    frame(os, inside, pixel, (look.edge, look.edge))?;
                }
            }
        }
        Ok(())
    }
}

/// The rings of a shaped border of `kind`, from the outside in, each its top
/// and left's and its bottom and right's Wimp colours, as genuine RISC OS
/// 5.30 draws them; an action button's as it is drawn `pressed`. `R7` has
/// its text's line inside them.
const fn rings(kind: u32, pressed: bool) -> &'static [(u32, u32)] {
    match (kind, pressed) {
        (1, _) | (5, false) => &[(LIGHT, DARK)],
        (2, _) | (5, true) => &[(DARK, LIGHT)],
        (3, _) => &[(LIGHT, MID), (MID, LIGHT)],
        (4, _) => &[(MID, LIGHT), (LIGHT, MID)],
        (6, false) => &[(DARK, LIGHT), (CREAM, CREAM), (LIGHT, DARK)],
        (6, true) => &[(DARK, LIGHT), (CREAM, CREAM), (DARK, LIGHT)],
        _ => &[(DARK, LIGHT), (RING, RING)],
    }
}

/// Where an icon's sprite and text go, as genuine RISC OS 5.30 places them:
/// its sprite against its box's edges, its text inside its border.
struct Layout {
    bbox: Rect,
    inside: Rect,
    across: Across,
    vcentre: bool,
    /// Text and sprite both: the text below the sprite or beside it.
    both: bool,
    /// The width of its sprite, which text beside it on its right follows.
    sprite_width: i32,
}

/// Where across its box an icon's content goes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Across {
    Left,
    Centre,
    Right,
}

impl Layout {
    const fn of(flags: u32, bbox: Rect, inside: Rect, sprite_width: i32) -> Self {
        let across = if flags & flag::HCENTRE != 0 {
            Across::Centre
        } else if flags & flag::RIGHT != 0 {
            Across::Right
        } else {
            Across::Left
        };
        Self {
            bbox,
            inside,
            across,
            vcentre: flags & flag::VCENTRE != 0,
            both: flags & flag::TEXT != 0 && flags & flag::SPRITE != 0,
            sprite_width,
        }
    }

    /// The bottom left of a sprite `width` by `height`: centred, or against
    /// the box's side; centred down, at its top beside text, else at its
    /// bottom.
    const fn sprite_at(&self, width: i32, height: i32) -> (i32, i32) {
        let bbox = self.bbox;
        let x = match self.across {
            Across::Centre => bbox.x0 + (bbox.width() - width) / 2,
            Across::Right => bbox.x1 - width,
            Across::Left => bbox.x0,
        };
        let y = if self.vcentre {
            bbox.y0 + (bbox.height() - height) / 2
        } else if self.both {
            bbox.y1 - height
        } else {
            bbox.y0
        };
        (x, y)
    }

    /// The left of text `width` across, `margin` from the side it goes to:
    /// beside a sprite on its left, after it, and on its right, from the
    /// left; centred text too wide for its room put at the right.
    const fn text_x(&self, width: i32, margin: i32) -> i32 {
        let inside = self.inside;
        match (self.across, self.both && self.vcentre) {
            (Across::Centre, _) if width <= inside.width() => {
                inside.x0 + (inside.width() - width) / 2
            }
            (Across::Left, true) => inside.x0 + self.sprite_width + margin,
            (Across::Left, false) | (Across::Right, true) => inside.x0 + margin,
            (Across::Centre | Across::Right, _) => inside.x1 - margin - width,
        }
    }
}

const fn inset(rect: Rect, by: i32) -> Rect {
    Rect::new(rect.x0 + by, rect.y0 + by, rect.x1 - by, rect.y1 - by)
}

/// A frame a pixel wide round the inside of `rect`, a pixel being `pixel` OS
/// units: its left and top in the first colour and its right and bottom in
/// the second, `&BBGGRR00`, the top-right corner the right's and the
/// bottom-left the left's, as RISC OS mitres them.
fn frame(
    os: &mut Os<'_>,
    rect: Rect,
    pixel: i32,
    (top_left, bottom_right): (u32, u32),
) -> Result<(), Fail> {
    if rect.is_empty() {
        return Ok(());
    }
    let (x0, y0, x1, y1) = (rect.x0, rect.y0, rect.x1 - 1, rect.y1 - 1);
    crate::colour::set_rgb(os, top_left)?;
    line(os, x0, y0, x0, y1)?;
    line(os, x0, y1, x1, y1)?;
    crate::colour::set_rgb(os, bottom_right)?;
    line(os, x1, y1, x1, y0)?;
    line(os, x1, y0, x0 + pixel, y0)
}

/// A line from `x0`, `y0` to `x1`, `y1`, in the graphics foreground.
fn line(os: &mut Os<'_>, x0: i32, y0: i32, x1: i32, y1: i32) -> Result<(), Fail> {
    plot_point(os, 4, x0, y0)?;
    plot_point(os, 5, x1, y1)
}

/// `rect` filled in `colour`, `&BBGGRR00`.
fn fill(os: &mut Os<'_>, rect: Rect, colour: u32) -> Result<(), Fail> {
    fill_with(os, rect, colour, 0)
}

/// `rect` filled in `colour`, `&BBGGRR00`, plotted with GCOL action
/// `action`.
fn fill_with(os: &mut Os<'_>, rect: Rect, colour: u32, action: u32) -> Result<(), Fail> {
    if rect.is_empty() {
        return Ok(());
    }
    crate::colour::set_rgb_with(os, colour, action)?;
    plot_point(os, 4, rect.x0, rect.y0)?;
    plot_point(os, 0x65, rect.x1 - 1, rect.y1 - 1)
}

/// The graphics window set to `rect`, in screen units.
pub(crate) fn graphics_window(os: &mut Os<'_>, rect: Rect) -> Result<(), Fail> {
    // VDU 24 takes the window's corners inclusive.
    let [[x0, x1], [y0, y1], [x2, x3], [y2, y3]] =
        [rect.x0, rect.y0, rect.x1 - 1, rect.y1 - 1].map(coordinate);
    os.write_text(&[24, x0, x1, y0, y1, x2, x3, y2, y3])
}

/// A coordinate as the VDU drivers take one: its low sixteen bits.
pub(crate) const fn coordinate(value: i32) -> [u8; 2] {
    let [low, high, ..] = value.to_le_bytes();
    [low, high]
}

/// `PLOT code, x, y`.
fn plot_point(os: &mut Os<'_>, code: u8, x: i32, y: i32) -> Result<(), Fail> {
    let ([x0, x1], [y0, y1]) = (coordinate(x), coordinate(y));
    os.write_text(&[25, code, x0, x1, y0, y1])
}

/// The sprite `sprite` names: its area and address, none where it is not
/// there. The Wimp's pools, area 1, hold it in the pool the sprite precedence
/// looks in first where that has one, else the other.
fn find_sprite(os: &mut Os<'_>, sprite: &SpriteName) -> Result<Option<(u32, u32)>, Fail> {
    match locate(os, sprite) {
        Ok(found) => Ok(Some(found)),
        Err(Fail::Error(_)) => Ok(None),
        Err(unwind) => Err(unwind),
    }
}

/// The sprite `sprite` names: its area and address, the system area for
/// area 0; or the refusal its finding meets.
pub(crate) fn locate(os: &mut Os<'_>, sprite: &SpriteName) -> Result<(u32, u32), Fail> {
    let (name, area) = match sprite {
        SpriteName::At { sprite, area } => return Ok((*area, *sprite)),
        SpriteName::Named { name, area } => (name, *area),
    };
    let held = staged(os, name)?;
    let area = match area {
        0 => {
            let mut system = Regs::default();
            system.r[0] = SYSTEM_SPRITES;
            os.perform(X | READ_DYNAMIC_AREA, &mut system)?;
            system.r[0]
        }
        1 => crate::pool::holding(os, held)?,
        area => area,
    };
    let mut regs = Regs::default();
    regs.r[..3].copy_from_slice(&[BY_NAME | SELECT, area, held]);
    os.perform(X | SPRITE_OP, &mut regs)?;
    Ok((area, regs.r[2]))
}

/// `text`, as much of it as the workspace's block holds, written there with
/// a zero after it: the block's address.
fn staged(os: &mut Os<'_>, text: &[u8]) -> Result<u32, Fail> {
    let block = crate::with(os, |wimp| wimp.text)?;
    let length = text.len().min(TEXT_MOST);
    os.write_terminated(block, &text[..length], 0, length + 1)?;
    Ok(block)
}

/// A sprite found and measured: where it is, how the Wimp plots it, the
/// scale factors it is put with, and its size on the desktop in OS units.
struct Readied {
    area: u32,
    plotted: crate::pixtrans::Plotted,
    scale: [u32; 4],
    width: i32,
    height: i32,
}

/// A readied sprite with its scale and colours written where `OS_SpriteOp`
/// reads them: the flags it is put with, and the blocks of its scale and of
/// its colours, a table or a colour mapping.
struct Coloured<'a> {
    readied: &'a Readied,
    flags: u32,
    scale: u32,
    colours: u32,
}

/// `sprite` readied, halved where `half` asks; none where it is not there.
fn ready(os: &mut Os<'_>, sprite: &SpriteName, half: bool) -> Result<Option<Readied>, Fail> {
    let Some((area, at)) = find_sprite(os, sprite)? else {
        return Ok(None);
    };
    let plotted = crate::pixtrans::plotted(os, area, at)?;
    let halving = u32::from(half);
    let [x_mul, y_mul, x_div, y_div] = plotted.scale;
    let scale = [x_mul, y_mul, x_div << halving, y_div << halving];
    let unit = 1u64 << os.desktop_screen().eig;
    let os_units = |pixels: u32, mul: u32, div: u32| {
        let units = u64::from(pixels) * u64::from(mul) * unit / u64::from(div.max(1));
        i32::try_from(units).map_or(COORD_MOST, held)
    };
    let (width, height) = plotted.size;
    let (width, height) = (
        os_units(width, scale[0], scale[2]),
        os_units(height, scale[1], scale[3]),
    );
    Ok(Some(Readied {
        area,
        plotted,
        scale,
        width,
        height,
    }))
}

impl Readied {
    /// Its scale and colours, highlighted as `highlight` asks, written into
    /// the Wimp's workspace: a deep sprite highlighted through a colour
    /// mapping, any other through a table.
    fn coloured(
        &self,
        os: &mut Os<'_>,
        highlight: Option<Highlight>,
    ) -> Result<Coloured<'_>, Fail> {
        let (colours, [scale, table, palette, mapping]) = crate::with(os, |wimp| {
            (
                wimp.colours,
                [wimp.scale, wimp.table, wimp.palette, wimp.mapping],
            )
        })?;
        os.write_words(scale, &self.scale)?;
        let routine = os.routine_of(&crate::WINDOW_MANAGER, crate::routine::HIGHLIGHT);
        let paletted = crate::pixtrans::paletted(os);
        let (flags, given) = match highlight.zip(routine) {
            Some((highlight, routine)) if self.plotted.deep() => {
                os.write_words(mapping, &[highlight.word(true), routine])?;
                (THROUGH_MASK | COLOUR_MAPPING, mapping)
            }
            None if self.plotted.deep() && !paletted => (THROUGH_MASK, 0),
            None if !paletted => {
                if let Some(plain) = self.plotted.plain(os, &colours)? {
                    os.write_bytes(table, plain.bytes())?;
                }
                (THROUGH_MASK | BY_PALETTE, table)
            }
            highlighting => {
                self.plotted
                    .matched(os, &colours, highlighting, [table, palette])?;
                (THROUGH_MASK, table)
            }
        };
        Ok(Coloured {
            readied: self,
            flags,
            scale,
            colours: given,
        })
    }
}

impl Coloured<'_> {
    /// Put with its bottom left at `x`, `y`, through its mask.
    fn put(&self, os: &mut Os<'_>, x: i32, y: i32) -> Result<(), Fail> {
        let mut put = Regs::default();
        put.r[..8].copy_from_slice(&[
            BY_POINTER | PUT_SCALED,
            self.readied.area,
            self.readied.plotted.at,
            x.cast_unsigned(),
            y.cast_unsigned(),
            self.flags,
            self.scale,
            self.colours,
        ]);
        os.perform(X | SPRITE_OP, &mut put)
    }
}

/// The sprite the Wimp tiles a work area of colour 1 with.
const TILE: &[u8] = b"tile_1";

/// `rect`, in screen units, tiled from `origin`, the work area's top left on
/// the screen, with the `tile_1` of the Wimp's pools, as genuine RISC OS
/// 5.30 tiles a work area of colour 1: whether the pools hold one.
pub(crate) fn tile(os: &mut Os<'_>, rect: Rect, (left, top): (i32, i32)) -> Result<bool, Fail> {
    let name = SpriteName::Named {
        name: TILE.to_vec(),
        area: 1,
    };
    let Some(tile) = ready(os, &name, false)? else {
        return Ok(false);
    };
    let (width, height) = (tile.width, tile.height);
    if width <= 0 || height <= 0 {
        return Ok(false);
    }
    let tile = tile.coloured(os, None)?;
    let first_x = left + (rect.x0 - left).div_euclid(width) * width;
    let mut row_top = top - (top - rect.y1).div_euclid(height) * height;
    while row_top > rect.y0 {
        let mut x = first_x;
        while x < rect.x1 {
            tile.put(os, x, row_top - height)?;
            x += width;
        }
        row_top -= height;
    }
    Ok(true)
}

/// The desktop's face, looked for once and kept: the outline font
/// `Wimp$Font` names, or the system font where there is no Font Manager to
/// find it or it is not there.
fn desktop_font(os: &mut Os<'_>) -> Result<Face, Fail> {
    if let Some(face) = crate::with(os, |wimp| wimp.font)? {
        return Ok(face);
    }
    let name = variable(os, b"Wimp$Font\0")?.unwrap_or_else(|| DESKTOP_FONT.to_vec());
    let size = variable(os, b"Wimp$FontSize\0")?
        .and_then(|value| core::str::from_utf8(&value).ok()?.trim().parse().ok())
        .unwrap_or(DESKTOP_SIZE);
    let held = os.rma_claim(crate::len32(name.len()) + 1)?;
    let found = os
        .write_terminated(held, &name, 0, name.len() + 1)
        .and_then(|()| {
            let mut regs = Regs::default();
            regs.r[..6].copy_from_slice(&[0, held, size, size, 0, 0]);
            os.perform(X | FIND_FONT, &mut regs)?;
            Ok(regs.r[0])
        });
    os.free_rma_quietly(held);
    let face = match found {
        Ok(handle) => Face::Outline(handle),
        Err(Fail::Error(_)) => Face::System,
        Err(unwind) => return Err(unwind),
    };
    crate::with(os, |wimp| wimp.font = Some(face))?;
    Ok(face)
}

/// The desktop's face looked for afresh where the desktop's text has changed
/// since it was last followed, and every task told of the font it is now,
/// as RISC OS 5.30 tells them, every window drawn again.
pub(crate) fn follow_desktop_font(os: &mut Os<'_>) -> Result<(), Fail> {
    let now = os.desktop_font();
    if crate::with(os, |wimp| core::mem::replace(&mut wimp.desktop_seen, now))? == now {
        return Ok(());
    }
    let mut fonts = Regs::default();
    fonts.r[1] = tairix_riscos_kernel::service::FONTS_CHANGED;
    os.service(&mut fonts)?;
    lose_desktop_font(os)?;
    let handle = desktop_font_handle(os)?.to_le_bytes();
    let told = crate::with_tasks(os, |tasks| {
        tasks.notify(&[(crate::message::FONT_CHANGED, &handle[..])], 0)
    })?;
    if !told {
        return Err(os.no_memory());
    }
    crate::redraw::all(os)
}

/// The desktop's face given back, to be looked for again.
pub(crate) fn lose_desktop_font(os: &mut Os<'_>) -> Result<(), Fail> {
    if let Some(Face::Outline(font)) = crate::with(os, |wimp| wimp.font.take())? {
        let mut lose = Regs::default();
        lose.r[0] = font;
        // A font the Font Manager lost already is given back.
        os.perform_quietly(X | LOSE_FONT, &mut lose)?;
    }
    Ok(())
}

/// The desktop font's handle, 0 for the system font.
pub(crate) fn desktop_font_handle(os: &mut Os<'_>) -> Result<u32, Fail> {
    Ok(match desktop_font(os)? {
        Face::Outline(handle) => handle,
        Face::System => 0,
    })
}

/// System variable `name`'s value, none where it is unset.
fn variable(os: &mut Os<'_>, name: &[u8]) -> Result<Option<Vec<u8>>, Fail> {
    let block = os.rma_claim(crate::len32(name.len()) + 64)?;
    let read = os.write_bytes(block, name).and_then(|()| {
        let value = block + crate::len32(name.len());
        let mut regs = Regs::default();
        regs.r[..5].copy_from_slice(&[block, value, 63, 0, 3]);
        if os.perform(X | READ_VAR_VAL, &mut regs).is_err() {
            return Ok(None);
        }
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(regs.r[2] as usize)
            .map_err(|_| os.no_memory())?;
        bytes.resize(regs.r[2] as usize, 0);
        os.read_bytes(value, &mut bytes)?;
        Ok(Some(bytes))
    });
    os.free_rma_quietly(block);
    read
}

/// `text` set in the desktop's face in `layout`, `foreground` on
/// `background`, each `&BBGGRR00`.
fn text(
    os: &mut Os<'_>,
    text: &[u8],
    layout: &Layout,
    look: &Look,
    selected: Option<&Selected>,
) -> Result<(), Fail> {
    let face = desktop_font(os)?;
    let set = set_in(os, face, text, layout)?;
    let foreground = look.text;
    set_line(os, face, text, set, look)?;
    let Some(selected) = selected.filter(|selected| !selected.range.is_empty()) else {
        return Ok(());
    };
    // As genuine RISC OS 5.30 was seen showing one: a box of the text's
    // colour, the characters on it in the colour the icon stands on.
    let range = selected.range.clone();
    let x0 = set.x + measure(os, face, &text[..range.start])?;
    let x1 = set.x + measure(os, face, &text[..range.end])?;
    let inside = layout.inside;
    let shown = Rect::new(
        x0 - SELECTION_LEAD,
        inside.y0 + SELECTION_INSET,
        x1,
        inside.y1 - SELECTION_INSET,
    );
    fill(os, shown, foreground)?;
    draw_text(
        os,
        face,
        &text[range],
        Set { x: x0, ..set },
        (foreground, selected.ground),
    )
}

/// A line of `text` in `face` set as `set` has it, in `look`'s colours, on
/// the box behind it that its look gives.
fn set_line(os: &mut Os<'_>, face: Face, text: &[u8], set: Set, look: &Look) -> Result<(), Fail> {
    let background = match look.text_box {
        Some(colour) => {
            // An outline font's box reaches back as a selection's does.
            let lead = match face {
                Face::Outline(_) => SELECTION_LEAD,
                Face::System => 0,
            };
            let reach = Rect::new(
                set.x - lead,
                set.baseline + set.below,
                set.x + set.width,
                set.baseline + set.above,
            );
            fill(os, reach, colour)?;
            colour
        }
        None => look.ground,
    };
    draw_text(os, face, text, set, (background, look.text))
}

/// `text` broken into lines as an `L` command asks, each `spacing` OS units
/// below the last, each centred across the icon and the lines together
/// centred down it, whatever its flags, as genuine RISC OS 5.30 sets them.
fn formatted(
    os: &mut Os<'_>,
    text: &[u8],
    layout: &Layout,
    look: &Look,
    spacing: u32,
) -> Result<(), Fail> {
    let face = desktop_font(os)?;
    let limit = layout
        .bbox
        .width()
        .saturating_sub(FORMATTED_MARGINS)
        .saturating_mul(MILLIPOINTS);
    let mut lines = Vec::new();
    lines
        .try_reserve_exact(text.len())
        .map_err(|_| os.no_memory())?;
    broken(text, limit, &mut lines, |part| advance(os, face, part))?;
    let centred = Layout {
        across: Across::Centre,
        vcentre: true,
        both: false,
        ..*layout
    };
    let reach = reach(os, face)?;
    let pixel = 1 << os.desktop_screen().eig;
    let spacing = i32::try_from(spacing).unwrap_or(i32::MAX);
    let last = i32::try_from(lines.len().saturating_sub(1)).unwrap_or(i32::MAX);
    for (n, line) in (0i32..).zip(lines) {
        let line = &text[line];
        let set = set_at(face, measure(os, face, line)?, reach, &centred, pixel);
        let lift = spacing.saturating_mul(last.saturating_sub(2 * n)) / 2;
        let baseline = set.baseline.saturating_add(lift);
        set_line(os, face, line, Set { baseline, ..set }, look)?;
    }
    Ok(())
}

/// The lines `text` breaks into to fit `limit` across as `width` measures
/// it, added to `lines`, which has room for one a character: as genuine
/// RISC OS 5.30 breaks formatted text, whole words while each, with the
/// space after it, still fits, and a word too wide alone broken where its
/// characters stop fitting. No line starts or ends with a space.
fn broken(
    text: &[u8],
    limit: i32,
    lines: &mut Vec<Range<usize>>,
    mut width: impl FnMut(&[u8]) -> Result<i32, Fail>,
) -> Result<(), Fail> {
    // Every line holds a character, so none outgrows the room given.
    let add = |lines: &mut Vec<Range<usize>>, line| {
        if lines.len() < lines.capacity() {
            lines.push(line);
        }
    };
    let (mut start, mut end, mut used, mut at) = (0, 0, 0i32, 0);
    while at < text.len() {
        if used == 0 {
            at += text[at..].iter().take_while(|&&b| b == b' ').count();
            if at == text.len() {
                break;
            }
            (start, end) = (at, at);
        }
        let word = text[at..]
            .iter()
            .position(|&b| b == b' ')
            .map_or(text.len(), |n| at + n);
        let next = (word + 1).min(text.len());
        let wide = width(&text[at..next])?;
        if used.saturating_add(wide) <= limit {
            if word > at {
                end = word;
            }
            (used, at) = (used.saturating_add(wide), next);
            continue;
        }
        if used > 0 {
            add(lines, start..end);
            used = 0;
            continue;
        }
        let fits = fitting(&text[at..word], limit, &mut width)?.max(1);
        add(lines, at..at + fits);
        at += fits;
    }
    if used > 0 {
        add(lines, start..end);
    }
    Ok(())
}

/// `text` in `face`, set as `set` has it, in colours `&BBGGRR00`, its
/// background's and foreground's.
fn draw_text(
    os: &mut Os<'_>,
    face: Face,
    text: &[u8],
    set: Set,
    (background, foreground): (u32, u32),
) -> Result<(), Fail> {
    match face {
        Face::Outline(font) => outline_text(os, font, text, set, background, foreground),
        Face::System => system_text(os, text, set, foreground),
    }
}

/// How a line of text is set: its left and its baseline, and how far its
/// face reaches below and above that.
#[derive(Clone, Copy)]
struct Set {
    x: i32,
    width: i32,
    baseline: i32,
    below: i32,
    above: i32,
}

/// The width of `text` in `face`, in OS units.
fn measure(os: &mut Os<'_>, face: Face, text: &[u8]) -> Result<i32, Fail> {
    Ok(advance(os, face, text)? / MILLIPOINTS)
}

/// The width of `text` in the desktop's face, in OS units.
pub(crate) fn desktop_text_width(os: &mut Os<'_>, text: &[u8]) -> Result<u32, Fail> {
    let face = desktop_font(os)?;
    Ok(measure(os, face, text)?.max(0).cast_unsigned())
}

/// How far `text` in `face` takes the pen, in millipoints: exact, so the
/// advances of a line's parts add up to the line's.
fn advance(os: &mut Os<'_>, face: Face, text: &[u8]) -> Result<i32, Fail> {
    match face {
        Face::System => {
            let shown = text.iter().filter(|&&c| printable(c)).count();
            let unit = SYSTEM_WIDTH * MILLIPOINTS;
            Ok(unit.saturating_mul(i32::try_from(shown).unwrap_or(i32::MAX)))
        }
        Face::Outline(font) => {
            let held = staged(os, text)?;
            let mut scan = Regs::default();
            scan.r[..5].copy_from_slice(&[font, held, GIVEN_HANDLE, 0x7FFF_FFFF, 0x7FFF_FFFF]);
            os.perform(X | SCAN_STRING, &mut scan)?;
            Ok(scan.r[3].cast_signed())
        }
    }
}

/// `text` set in `layout` in `face`: beside a sprite on its right where
/// both are centred down, below it where they are not, else as the icon's
/// flags place it.
fn set_in(os: &mut Os<'_>, face: Face, text: &[u8], layout: &Layout) -> Result<Set, Fail> {
    let width = measure(os, face, text)?;
    let reach = reach(os, face)?;
    Ok(set_at(
        face,
        width,
        reach,
        layout,
        1 << os.desktop_screen().eig,
    ))
}

/// A line `width` across set in `layout` in `face`, which reaches `below`
/// and `above` its baseline, on a desktop of `pixel` OS units a pixel.
const fn set_at(
    face: Face,
    width: i32,
    (below, above): (i32, i32),
    layout: &Layout,
    pixel: i32,
) -> Set {
    let margin = match face {
        Face::Outline(_) => OUTLINE_MARGIN,
        Face::System => SYSTEM_MARGIN,
    };
    let x = layout.text_x(width, margin);
    // Text alone is centred down its icon whatever its flags, as genuine
    // RISC OS 5.30 draws it, the half rounded down to a whole pixel.
    let inside = layout.inside;
    let baseline = if layout.both && !layout.vcentre {
        inside.y0 - below
    } else {
        let room = inside.height() - (above - below);
        inside.y0 + room.div_euclid(2 * pixel) * pixel - below
    };
    Set {
        x,
        width,
        baseline,
        below,
        above,
    }
}

/// How far `face` reaches below and above its baseline, in OS units.
fn reach(os: &mut Os<'_>, face: Face) -> Result<(i32, i32), Fail> {
    Ok(match face {
        Face::System => (0, SYSTEM_HEIGHT),
        Face::Outline(font) => {
            let mut info = Regs::default();
            info.r[0] = font;
            os.perform(X | FONT_READ_INFO, &mut info)?;
            (info.r[2].cast_signed(), info.r[4].cast_signed())
        }
    })
}

/// An icon's text as it shows, its face, how it is set, and the box inside
/// its border.
struct SetText {
    shown: Vec<u8>,
    face: Face,
    set: Set,
    inside: Rect,
}

/// Icon `icon`'s text as it is set: none for an icon with no text. Its
/// task's memory must be there.
fn text_set(os: &mut Os<'_>, icon: &Icon, area: u32) -> Result<Option<SetText>, Fail> {
    let content = Content::of(os, icon, area)?;
    if icon.flags & flag::TEXT == 0 {
        return Ok(None);
    }
    let pixel = 1 << os.desktop_screen().eig;
    let edge = Edge::of(icon.flags, content.validation.border);
    let sprite_width = content
        .readied_sprite(os, icon.flags)?
        .map_or(0, |sprite| sprite.width);
    let inside = inset(icon.bbox, edge.width(pixel));
    let layout = Layout::of(icon.flags, icon.bbox, inside, sprite_width);
    let shown: Vec<u8> = match content.validation.display {
        Some(shown) => content.text.iter().map(|_| shown).collect(),
        None => content.text,
    };
    let face = desktop_font(os)?;
    let set = set_in(os, face, &shown, &layout)?;
    Ok(Some(SetText {
        shown,
        face,
        set,
        inside,
    }))
}

/// Where the caret stands at `index` in icon `icon`'s text, in its window's
/// work-area units: its x, its bottom and its height; none for an icon with
/// no text. Its task's memory must be there.
pub(crate) fn caret_in(
    os: &mut Os<'_>,
    icon: &Icon,
    area: u32,
    index: usize,
) -> Result<Option<[i32; 3]>, Fail> {
    let Some(SetText {
        shown,
        face,
        set,
        inside,
    }) = text_set(os, icon, area)?
    else {
        return Ok(None);
    };
    let before = measure(os, face, &shown[..index.min(shown.len())])?;
    let (bottom, top) = match face {
        Face::System => (
            set.baseline - SYSTEM_CARET_BELOW,
            set.baseline + SYSTEM_HEIGHT + SYSTEM_CARET_ABOVE,
        ),
        Face::Outline(_) => (set.baseline + set.below, set.baseline + set.above),
    };
    // Genuine RISC OS 5.30 keeps the caret within the icon's border.
    let (bottom, top) = (bottom.max(inside.y0), top.min(inside.y1));
    let height = (top - bottom).max(0);
    let height = match face {
        Face::System => height | VDU5_CARET,
        Face::Outline(_) => height,
    };
    Ok(Some([set.x + before, bottom, height]))
}

/// The place in icon `icon`'s text nearest `x`, in work-area units. Its
/// task's memory must be there.
pub(crate) fn index_at(os: &mut Os<'_>, icon: &Icon, area: u32, x: i32) -> Result<usize, Fail> {
    let Some(SetText {
        shown, face, set, ..
    }) = text_set(os, icon, area)?
    else {
        return Ok(0);
    };
    // Widths only grow along the text, so the nearest place is found by
    // halving.
    let (mut low, mut high) = (0, shown.len());
    while low < high {
        let middle = (low + high).div_ceil(2);
        if set.x + measure(os, face, &shown[..middle])? <= x {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    if low < shown.len() {
        let here = set.x + measure(os, face, &shown[..low])?;
        let next = set.x + measure(os, face, &shown[..=low])?;
        if next - x < x - here {
            return Ok(low + 1);
        }
    }
    Ok(low)
}

/// `text` in the system font, each character [`SYSTEM_WIDTH`] by
/// [`SYSTEM_HEIGHT`] OS units as RISC OS's Wimp sizes it in every mode.
fn system_text(os: &mut Os<'_>, text: &[u8], set: Set, foreground: u32) -> Result<(), Fail> {
    let (x, bottom) = (set.x, set.baseline);
    let eig = os.desktop_screen().eig;
    let size = [(SYSTEM_WIDTH >> eig).max(1), (SYSTEM_HEIGHT >> eig).max(1)]
        .map(|pixels| u16::try_from(pixels).unwrap_or(u16::MAX).to_le_bytes());
    os.write_text(&[
        23, 17, 7, 6, size[0][0], size[0][1], size[1][0], size[1][1], 0, 0,
    ])?;
    crate::colour::set_rgb(os, foreground)?;
    let at_graphics = text_at_graphics(os);
    os.write_text(TEXT_AT_GRAPHICS)?;
    let top = bottom + SYSTEM_HEIGHT - 1;
    // Each character placed for itself, as VDU 5 would take one leaving the
    // graphics window, which clips the text, to its next line.
    for (n, &c) in (0..).zip(text.iter().filter(|&&c| printable(c))) {
        plot_point(os, 4, x.saturating_add(n * SYSTEM_WIDTH), top)?;
        os.write_text(&[c])?;
    }
    if !at_graphics {
        os.write_text(&[Control::TextAtText as u8])?;
    }
    Ok(())
}

/// Whether the system font shows `c`, which takes a character's room.
const fn printable(c: u8) -> bool {
    c >= b' ' && c != 0x7F
}

/// `text` in outline font `font` as `set`, `foreground` on `background`.
fn outline_text(
    os: &mut Os<'_>,
    font: u32,
    text: &[u8],
    set: Set,
    background: u32,
    foreground: u32,
) -> Result<(), Fail> {
    let held = staged(os, text)?;
    {
        let (x, baseline) = (set.x, set.baseline);
        let mut colours = Regs::default();
        colours.r[..4].copy_from_slice(&[font, background, foreground, FONT_OFFSET]);
        os.perform(X | SET_FONT_COLOURS, &mut colours)?;
        let mut paint = Regs::default();
        paint.r[..5].copy_from_slice(&[
            font,
            held,
            PAINT_OS_UNITS | GIVEN_HANDLE,
            x.cast_unsigned(),
            baseline.cast_unsigned(),
        ]);
        os.perform(X | PAINT, &mut paint)
    }
}

/// The ellipsis of RISC OS's Latin-1, which `Wimp_TextOp` 4 ends text cut
/// short with.
const ELLIPSIS: u8 = 0x8C;
/// `Wimp_TextOp` 2's flag for text set to end at R4.
const RIGHT_JUSTIFY: u32 = 1 << 31;

/// `Wimp_TextOp`: the desktop font's text measured, painted, split and cut
/// short, by R0's low byte, as genuine RISC OS 5.30 was probed doing it.
pub(crate) fn text_op(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let reason = regs.r[0] & 0xFF;
    if reason == 0 {
        // Foreground and background, as R1 and R2 give them.
        return crate::with(os, |wimp| {
            wimp.text_ink = (regs.r[2] & !0xFF, regs.r[1] & !0xFF);
        });
    }
    if reason > 4 {
        return Err(os.own_error(crate::own, crate::messages::BAD_TEXT_OP, &[]));
    }
    let text = control_terminated(os, regs.r[1], TEXT_MOST)?;
    let face = desktop_font(os)?;
    match reason {
        1 => {
            let count = match regs.r[2] {
                0 | u32::MAX => text.len(),
                count => (count as usize).min(text.len()),
            };
            regs.r[0] = measure(os, face, &text[..count])?.cast_unsigned();
        }
        2 => {
            let (below, above) = reach(os, face)?;
            let width = measure(os, face, &text)?;
            let x = coord(regs.r[4])
                - if regs.r[0] & RIGHT_JUSTIFY != 0 {
                    width
                } else {
                    0
                };
            let set = Set {
                x,
                width,
                baseline: coord(regs.r[5]),
                below,
                above,
            };
            let ink = crate::with(os, |wimp| wimp.text_ink)?;
            draw_text(os, face, &text, set, ink)?;
        }
        3 => {
            let fits = fitting(&text, coord(regs.r[2]), &mut |part| measure(os, face, part))?;
            let split = match regs.r[3] {
                _ if fits == text.len() => fits,
                u32::MAX => fits,
                split => text[..=fits.min(text.len() - 1)]
                    .iter()
                    .rposition(|&b| u32::from(b) == split & 0xFF)
                    .unwrap_or(0),
            };
            regs.r[0] = regs.r[1].wrapping_add(crate::len32(split));
        }
        _ => regs.r[0] = cut_short(os, face, &text, regs)?,
    }
    Ok(())
}

/// How many of `text`'s first characters fit `limit` across as `width`
/// measures them.
fn fitting(
    text: &[u8],
    limit: i32,
    width: &mut impl FnMut(&[u8]) -> Result<i32, Fail>,
) -> Result<usize, Fail> {
    let (mut low, mut high) = (0, text.len());
    while low < high {
        let middle = (low + high).div_ceil(2);
        if width(&text[..middle])? <= limit {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    Ok(low)
}

/// `Wimp_TextOp` 4: `text` cut to fit R4's width with an ellipsis, written to
/// R2's buffer of R3 bytes with its terminator: the bytes written, or for a
/// buffer of none, the most it could need.
fn cut_short(os: &mut Os<'_>, face: Face, text: &[u8], regs: &Regs) -> Result<u32, Fail> {
    let (buffer, room, width) = (regs.r[2], regs.r[3] as usize, coord(regs.r[4]));
    if room == 0 {
        return Ok(crate::len32(text.len() + 2));
    }
    let mut shown = alloc::vec::Vec::new();
    shown
        .try_reserve_exact(text.len() + 2)
        .map_err(|_| os.no_memory())?;
    if measure(os, face, text)? <= width {
        shown.extend_from_slice(text);
    } else {
        let ellipsis = measure(os, face, &[ELLIPSIS])?;
        let limit = width.saturating_sub(ellipsis);
        let kept = fitting(text, limit, &mut |part| measure(os, face, part))?;
        shown.extend_from_slice(&text[..kept]);
        shown.push(ELLIPSIS);
    }
    shown.truncate(room - 1);
    shown.push(0);
    os.write_bytes(buffer, &shown)?;
    Ok(crate::len32(shown.len()))
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use super::{broken, SYSTEM_WIDTH};

    /// `text` broken to fit `limit` in the system font's widths.
    fn lines(text: &str, limit: i32) -> Vec<&str> {
        let mut ranges = Vec::with_capacity(text.len());
        broken(text.as_bytes(), limit, &mut ranges, |part| {
            Ok(SYSTEM_WIDTH * i32::try_from(part.len()).unwrap_or(i32::MAX))
        })
        .expect("broken");
        ranges.into_iter().map(|range| &text[range]).collect()
    }

    #[test]
    fn formatted_text_breaks_where_genuine_risc_os_broke_it() {
        // Probes 155 and 156: icons 240, 200, 254 and 256 OS units across.
        assert_eq!(
            lines("one two three four five six seven eight", 240 - 16),
            ["one two three", "four five six", "seven eight"]
        );
        assert_eq!(
            lines("one two three four five six seven eight nine ten", 200 - 16),
            [
                "one two",
                "three four",
                "five six",
                "seven",
                "eight nine",
                "ten"
            ],
            "each word measured with the space after it"
        );
        assert_eq!(
            lines("abcdefghijklmnopqrstuvwxyz end", 240 - 16),
            ["abcdefghijklmn", "opqrstuvwxyz", "end"],
            "a word too wide alone broken where it stops fitting"
        );
        let xs = "xxxxxxxxxxxxxxxxxxxx";
        assert_eq!(lines(xs, 254 - 16), [&xs[..14], &xs[14..]]);
        assert_eq!(lines(xs, 256 - 16), [&xs[..15], &xs[15..]]);
    }

    #[test]
    fn formatted_text_too_narrow_for_a_character_still_takes_one_a_line() {
        assert_eq!(lines("abc", 8), ["a", "b", "c"]);
        assert_eq!(lines("", 100), Vec::<&str>::new());
        assert_eq!(
            lines("ab cd", 2 * 16),
            ["ab", "cd"],
            "a word filling its line"
        );
    }

    #[test]
    fn no_formatted_line_starts_or_ends_with_a_space() {
        assert_eq!(lines("ab   cdefghijk", 4 * 16), ["ab", "cdef", "ghij", "k"]);
        assert_eq!(lines(" xxxxxxxxx", 3 * 16 + 2), ["xxx", "xxx", "xxx"]);
        assert_eq!(lines("a  b", 4 * 16), ["a  b"], "the spaces between kept");
        assert_eq!(lines("   ", 100), Vec::<&str>::new());
    }
}
