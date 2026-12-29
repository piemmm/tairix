//! Each open window's work area held in a surface
//! (`plans/RISCOS-EMULATOR.md` §9.3): a sprite the size of its visible area
//! in the desktop's pixels, at 32 bits each, in a dynamic area of its own
//! that only privileged code reaches. A redraw switches the VDU drivers'
//! output to it, so what is drawn stays for the front end to show. As the
//! window scrolls or changes size, what was drawn is moved to where its
//! work area now shows, so only what is newly shown is drawn again, and what a
//! change of size adds shows the window's ground until it is; a closed window
//! gives its surface back.

use core::ops::Range;

use tairix_image::{sprite_area, IndexDepth, SpriteMode, SPRITE_HEADER_LEN as SPRITE_HEADER};
use tairix_riscos_kernel::desktop::{Depth, DesktopScreen};
use tairix_riscos_kernel::os::{Fail, Os, Regs};
use tairix_riscos_kernel::swi::os::DYNAMIC_AREA;
use tairix_riscos_kernel::swi::X;
use tairix_riscos_vdu::desktop::line_bytes;

/// Where in an area of one sprite the sprite lies, and its first pixel.
pub(crate) const SPRITE_AT: u32 = sprite_area::LEN;
pub(crate) const PIXELS_AT: u32 = SPRITE_AT + SPRITE_HEADER;
/// The bytes of a pixel.
pub(crate) const PIXEL: u32 = (1 << Depth::Bits32.log2_bpp()) / 8;
/// The area's access: none for User mode, as the screen's own is kept.
const PRIVILEGED_ONLY: u32 = 2;
/// The area flags: its access, and not to be dragged in the Task Manager.
const AREA_FLAGS: u32 = PRIVILEGED_ONLY | 1 << 7;
/// The area's title, as `OS_DynamicArea` 2 lists it.
const TITLE: &[u8] = b"Wimp window";

/// A surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Surface {
    /// Its dynamic area's number.
    pub(crate) area: u32,
    /// The area's base: the sprite area's header.
    pub(crate) base: u32,
    /// Its pixels across and down.
    pub(crate) width: u32,
    pub(crate) height: u32,
}

impl Surface {
    /// The address of its first pixel, its top row's leftmost.
    pub(crate) const fn pixels(&self) -> u32 {
        self.base + PIXELS_AT
    }

    /// The bytes between one row and the next.
    pub(crate) const fn stride(&self) -> u32 {
        self.width * PIXEL
    }

    /// The address of the pixel at `column` and `row`.
    pub(crate) const fn pixel(&self, column: u32, row: u32) -> u32 {
        self.pixels() + row * self.stride() + column * PIXEL
    }
}

/// A surface's `pixel`, `&00BBGGRR`, as the desktop takes one: `&00RRGGBB`.
pub(crate) const fn rgb(pixel: u32) -> u32 {
    let [red, green, blue, _] = pixel.to_le_bytes();
    u32::from_be_bytes([0, red, green, blue])
}

/// The pixels of a surface that what was shown before was kept in.
struct Kept {
    columns: Range<u32>,
    rows: Range<u32>,
}

impl Kept {
    const NOTHING: Self = Self {
        columns: 0..0,
        rows: 0..0,
    };
}

/// The bytes a surface of `width` by `height` pixels takes.
fn bytes_for(width: u32, height: u32) -> Option<u32> {
    width
        .checked_mul(height)?
        .checked_mul(PIXEL)?
        .checked_add(PIXELS_AT)
}

/// A surface of `width` by `height` pixels, a pixel `1 << eig` OS units:
/// a new area, or `now`'s grown or shrunk, what it shows moved by `shift`
/// pixels and kept where it overlaps. Of another size, the rest of it shows
/// `ground`, a pixel, where one is given. The second value says whether what
/// it held was kept: where there was no room to move it, it holds nothing.
///
/// Where it fails, the area it leaves holding nothing — `now`'s, or one made
/// for it — is given back, so a window that could not be shown loses no
/// memory.
pub(crate) fn fit(
    os: &mut Os<'_>,
    now: Option<Surface>,
    size: (u32, u32),
    shift: (i32, i32),
    eig: u32,
    ground: Option<u32>,
) -> Result<(Surface, bool), Fail> {
    let mut made = now;
    let fitted = refit(os, &mut made, size, shift, eig, ground);
    if fitted.is_err() {
        if let Some(surface) = made {
            // Its failure is the one reported; this is only tidying up.
            let _ = release(os, surface);
        }
    }
    fitted
}

/// [`fit`], `held` left naming the area that exists however it ends.
fn refit(
    os: &mut Os<'_>,
    held: &mut Option<Surface>,
    (width, height): (u32, u32),
    shift: (i32, i32),
    eig: u32,
    ground: Option<u32>,
) -> Result<(Surface, bool), Fail> {
    let bytes = bytes_for(width, height).ok_or_else(|| os.no_memory())?;
    let was = *held;
    if let Some(now) = was.filter(|now| (now.width, now.height) == (width, height)) {
        if shift == (0, 0) {
            return Ok((now, true));
        }
        let kept = carry(os, now, now, shift)?;
        return Ok((now, !kept.rows.is_empty()));
    }
    // An area reserves no more than it holds, so one of another size is made
    // again at it, what it kept carried across.
    let made = create(os, bytes, width, height)?;
    let carried = write_headers(os, made, eig).and_then(|()| match was {
        Some(was) => carry(os, was, made, shift),
        None => Ok(Kept::NOTHING),
    });
    let released = was.map_or(Ok(()), |was| release(os, was));
    *held = Some(made);
    let kept = carried?;
    released?;
    if let Some(ground) = ground {
        lay_ground(os, made, &kept, ground)?;
    }
    Ok((made, !kept.rows.is_empty()))
}

/// `ground` over all of `surface` but what was `kept` in it.
fn lay_ground(os: &mut Os<'_>, surface: Surface, kept: &Kept, ground: u32) -> Result<(), Fail> {
    let row = |y: u32| surface.pixels() + y * surface.stride();
    let Kept { columns, rows } = kept;
    lay(os, row(0), rows.start * surface.width, ground)?;
    for y in rows.clone() {
        lay(os, row(y), columns.start, ground)?;
        let after = row(y) + columns.end * PIXEL;
        lay(os, after, surface.width - columns.end, ground)?;
    }
    let below = (surface.height - rows.end) * surface.width;
    lay(os, row(rows.end), below, ground)
}

/// `count` words of `ground` from `at` on, each a pixel of a surface.
pub(crate) fn lay(os: &mut Os<'_>, mut at: u32, mut count: u32, ground: u32) -> Result<(), Fail> {
    while count > 0 {
        let words = os.page_words_mut(at, count as usize)?;
        words.fill(ground);
        let laid = crate::len32(words.len());
        at += laid * PIXEL;
        count -= laid;
        os.yield_point()?;
    }
    Ok(())
}

/// What of `from` a surface `to` shows, moved by `shift`, copied into it,
/// in place where the two are one: where in `to` it is. A pixel (x, y) of
/// `to` shows `from`'s at (x + dx, y + dy).
fn carry(os: &mut Os<'_>, from: Surface, to: Surface, (dx, dy): (i32, i32)) -> Result<Kept, Fail> {
    let span = |old: u32, new: u32, shift: i32| {
        let first_new = (-shift).max(0).cast_unsigned();
        let first_old = shift.max(0).cast_unsigned();
        let length = old
            .saturating_sub(first_old)
            .min(new.saturating_sub(first_new));
        (first_new, first_old, length)
    };
    let (new_x, old_x, across) = span(from.width, to.width, dx);
    let (new_y, old_y, down) = span(from.height, to.height, dy);
    if across == 0 || down == 0 {
        return Ok(Kept::NOTHING);
    }
    let source = |row: u32| from.pixels() + (old_y + row) * from.stride() + old_x * PIXEL;
    let target = |row: u32| to.pixels() + (new_y + row) * to.stride() + new_x * PIXEL;
    // In place every row moves the same way, so rows moving on through the
    // area go last first and none is written over before it has moved.
    let backward = target(0) > source(0);
    for step in 0..down {
        let row = if backward { down - 1 - step } else { step };
        os.copy_bytes(source(row), target(row), across * PIXEL)?;
    }
    Ok(Kept {
        columns: new_x..new_x + across,
        rows: new_y..new_y + down,
    })
}

/// A new area of `bytes` for a surface of `width` by `height`.
fn create(os: &mut Os<'_>, bytes: u32, width: u32, height: u32) -> Result<Surface, Fail> {
    let (area, base) = claim(os, bytes)?;
    Ok(Surface {
        area,
        base,
        width,
        height,
    })
}

/// A dynamic area of `bytes` only privileged code reaches: its number and
/// base.
pub(crate) fn claim(os: &mut Os<'_>, bytes: u32) -> Result<(u32, u32), Fail> {
    os.claim_own_area(TITLE, bytes, AREA_FLAGS)
}

/// `surface`'s headers written, a pixel `1 << eig` OS units.
fn write_headers(os: &mut Os<'_>, surface: Surface, eig: u32) -> Result<(), Fail> {
    let size = [surface.width, surface.height];
    write_sprite(os, surface.base, size, Depth::Bits32, eig)
}

/// The headers of a sprite area at `base` holding one sprite of `width` by
/// `height` pixels written, each pixel of `depth` and `1 << eig` OS units.
pub(crate) fn write_sprite(
    os: &mut Os<'_>,
    base: u32,
    [width, height]: [u32; 2],
    depth: Depth,
    eig: u32,
) -> Result<(), Fail> {
    let sprite_bytes = SPRITE_HEADER + height * line_bytes(width, depth);
    let eig = eig.min(DesktopScreen::EIG_MOST).to_le_bytes()[0];
    let mode = match depth {
        Depth::Bits4 => SpriteMode::indexed(IndexDepth::Four, (eig, eig), false),
        Depth::Bits8 => SpriteMode::indexed(IndexDepth::Eight, (eig, eig), false),
        Depth::Bits32 => SpriteMode::truecolour((eig, eig), false),
    };
    let last_word = line_bytes(width, depth) / 4;
    let last_bit = (width << depth.log2_bpp()).wrapping_sub(1) % 32;
    let mut name_bytes = [0; 12];
    name_bytes[..7].copy_from_slice(b"surface");
    let name = |n: usize| {
        u32::from_le_bytes([
            name_bytes[4 * n],
            name_bytes[4 * n + 1],
            name_bytes[4 * n + 2],
            name_bytes[4 * n + 3],
        ])
    };
    os.write_words(
        base,
        &[
            SPRITE_AT + sprite_bytes,
            1,
            SPRITE_AT,
            SPRITE_AT + sprite_bytes,
        ],
    )?;
    os.write_words(
        base + SPRITE_AT,
        &[
            sprite_bytes,
            name(0),
            name(1),
            name(2),
            last_word.saturating_sub(1),
            height.saturating_sub(1),
            0,
            last_bit,
            SPRITE_HEADER,
            SPRITE_HEADER,
            mode.value(),
        ],
    )
}

/// `surface`'s area given back.
pub(crate) fn release(os: &mut Os<'_>, surface: Surface) -> Result<(), Fail> {
    give_back(os, surface.area)
}

/// The area numbered `area` given back.
pub(crate) fn give_back(os: &mut Os<'_>, area: u32) -> Result<(), Fail> {
    let mut regs = Regs::default();
    regs.r[..2].copy_from_slice(&[1, area]);
    os.perform(X | DYNAMIC_AREA, &mut regs)
}
