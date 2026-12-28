//! What a front end shows of a machine's screen: the picture MEMC's video
//! DMA reads for the frame it latched, in VIDC1's colours at its four bits a
//! channel; the border in VIDC1's border colour; and the pointer in its
//! cursor colours, its image read from where Cinit points or the drivers'
//! own shape.

use alloc::vec::Vec;
use core::ops::Range;

use tairix_collections::BitVec;
use tairix_riscos_arm::mmu::{to_page_end, GRANULE_SIZE};
use tairix_riscos_kernel::memory::SCREEN;
use tairix_riscos_kernel::os::{len32, Fail, Os};
use tairix_riscos_vdu::display::{self, PointerView, View, POINTER_WIDTH_MOST};
use tairix_riscos_vdu::hardware;
use tairix_vdu::palette::vidc1_channel;

use crate::chips::Archimedes;
use crate::memc::{Video, REACH};

/// The most bytes read from memory at once.
const CHUNK: usize = 256;
/// The deepest pixel VIDC1 shows: its bits, as a power of two.
const DEPTH_MOST: u32 = 3;
/// The values such a pixel takes.
const VALUES_MOST: usize = 1 << (1 << DEPTH_MOST);
/// VIDC1's cursor: as many pixels across as a pointer may be, two bits each.
const CURSOR_WIDTH: u32 = POINTER_WIDTH_MOST;
/// The bytes of one of its lines.
const CURSOR_LINE: u32 = CURSOR_WIDTH / 4;

/// `colour`, `&RRGGBB`, as VIDC1 shows it: each channel's top four bits.
const fn vidc1(colour: u32) -> u32 {
    let [_, r, g, b] = colour.to_be_bytes();
    u32::from_be_bytes([0, vidc1_channel(r), vidc1_channel(g), vidc1_channel(b)])
}

/// The frame's video DMA as MEMC latched it.
fn latched(os: &mut Os<'_>) -> Option<Video> {
    os.chips::<Archimedes>()?.memc.shown()
}

/// Where physically mapped RAM begins.
fn physical(os: &Os<'_>) -> Option<u32> {
    os.layout().physical.as_ref().map(|range| range.start)
}

/// Fills `out` from physical address `address`, within one page: zeros
/// where no part of RISC OS holds the page, which has nothing written.
fn read_physical(os: &mut Os<'_>, base: u32, address: u32, out: &mut [u8]) {
    if os.read_bytes(base.wrapping_add(address), out).is_err() {
        out.fill(0);
    }
}

/// Whether a frame has been latched since last asked: the picture changes
/// only as one is, whatever the program stores meanwhile.
pub fn moved(os: &mut Os<'_>) -> bool {
    os.chips::<Archimedes>()
        .is_some_and(|chips| core::mem::take(&mut chips.latched))
}

/// The screen on display, its border as VIDC1 shows it.
pub fn view(os: &mut Os<'_>) -> Option<View> {
    display::view(os).map(|view| View {
        border: vidc1(view.border),
        ..view
    })
}

/// Line `row` of the frame MEMC latched, a colour as `&RRGGBB` for each of
/// its pixels as VIDC1 shows them.
///
/// # Errors
///
/// "Not enough memory" where `out` cannot hold the line.
pub fn line(os: &mut Os<'_>, row: u32, out: &mut Vec<u32>) -> Result<(), Fail> {
    out.clear();
    let (Some(geometry), Some(video), Some(base)) =
        (hardware::geometry(os), latched(os), physical(os))
    else {
        return Ok(());
    };
    if row >= geometry.height {
        return Ok(());
    }
    let pixels = geometry.width * geometry.doubling;
    if out.try_reserve_exact(pixels as usize).is_err() {
        return Err(os.no_memory());
    }
    let bits = 1u32 << geometry.log2_bpp.min(DEPTH_MOST);
    let mask = (1u32 << bits) - 1;
    let line = geometry.line_length;
    let buffer = video.buffer;
    let _ = hardware::with_colours(os, |colour, os| {
        let mut shown = [0; VALUES_MOST];
        for (value, slot) in (0..=mask).zip(&mut shown) {
            *slot = vidc1(colour(value));
        }
        let mut chunk = [0u8; CHUNK];
        let mut offset = row * line;
        let end = offset + line;
        while offset < end && out.len() < pixels as usize {
            let address = buffer.address(offset);
            let run = buffer
                .run_from(offset)
                .min(end - offset)
                .min(to_page_end(address))
                .min(len32(CHUNK));
            let bytes = &mut chunk[..run as usize];
            read_physical(os, base, address, bytes);
            let fit = pixels as usize - out.len();
            let values = bytes.iter().flat_map(|&byte| {
                (0..8 / bits).map(move |k| (u32::from(byte) >> (k * bits)) & mask)
            });
            out.extend(values.take(fit).map(|value| shown[value as usize]));
            offset += run;
        }
    });
    Ok(())
}

/// Hands `each` the first and last lines of the frame stored into since
/// last asked, a run at a time, from the top: every line where MEMC latched
/// a buffer anew, and each line showing memory past screen memory, whose
/// stores the display is not told of.
pub fn damage(os: &mut Os<'_>, each: &mut dyn FnMut(u32, u32)) {
    let (Some(geometry), Some(placed)) = (hardware::geometry(os), hardware::placed(os)) else {
        return;
    };
    let Some(chips) = os.chips::<Archimedes>() else {
        return;
    };
    let Some(video) = chips.memc.shown() else {
        return;
    };
    let buffer = video.buffer;
    let fresh = chips.reported != Some(buffer);
    chips.reported = Some(buffer);
    let (height, line) = (geometry.height, geometry.line_length);
    let mut lines = core::mem::take(&mut chips.lines);
    if fresh || height == 0 || line == 0 || lines.try_resize(height as usize, false).is_err() {
        os.take_display_damage(SCREEN, |_| {});
        if height > 0 {
            each(0, height - 1);
        }
        put_back(os, lines);
        return;
    }
    lines.fill(false);
    let total = height.saturating_mul(line);
    let mut mark = |run: Range<u32>| {
        let last = ((run.end - 1) / line).min(height - 1);
        lines.set_range((run.start / line) as usize..last as usize + 1, true);
    };
    buffer.readings(&(placed.size.min(REACH)..REACH), total, line, &mut mark);
    os.take_display_damage(SCREEN, |granule| {
        let stored = granule..granule.saturating_add(GRANULE_SIZE);
        buffer.readings(&stored, total, line, &mut mark);
    });
    let mut from = 0;
    while let Some(first) = lines.next_one(from) {
        let end = lines.next_zero(first).unwrap_or(lines.len());
        each(len32(first), len32(end - 1));
        from = end;
    }
    put_back(os, lines);
}

/// `lines` kept with the chips for the next asking.
fn put_back(os: &mut Os<'_>, lines: BitVec) {
    if let Some(chips) = os.chips::<Archimedes>() {
        chips.lines = lines;
    }
}

/// The pointer, in VIDC1's cursor colours: its image the 32 pixels across
/// a line Cinit's data gives where a program pointed Cinit there since the
/// drivers last chose a shape, the drivers' own shape otherwise. While the
/// hourglass shows it is the hourglass, which takes the cursor until a
/// program points Cinit again.
///
/// # Errors
///
/// "Not enough memory" where `pixels` cannot hold the shape.
pub fn pointer(os: &mut Os<'_>, pixels: &mut Vec<u8>) -> Result<Option<PointerView>, Fail> {
    let Some(view) = display::pointer(os, pixels)? else {
        return Ok(None);
    };
    let view = PointerView {
        colours: view.colours.map(vidc1),
        ..view
    };
    let hourglass = display::hourglass(os);
    let Some(chips) = os.chips::<Archimedes>() else {
        return Ok(Some(view));
    };
    let written = chips.memc.cursor_writes();
    if hourglass {
        chips.hourglass_took = Some(written);
    }
    let cursor = chips
        .memc
        .shown()
        .and_then(|video| video.cursor)
        .filter(|_| chips.hourglass_took != Some(written));
    let (Some(address), Some(base)) = (cursor, physical(os)) else {
        return Ok(Some(view));
    };
    pixels.clear();
    if pixels
        .try_reserve_exact((CURSOR_WIDTH * view.height) as usize)
        .is_err()
    {
        return Err(os.no_memory());
    }
    let mut row = [0u8; CURSOR_LINE as usize];
    for line in 0..view.height {
        let at = (address + line * CURSOR_LINE) % REACH;
        read_physical(os, base, at, &mut row);
        pixels.extend(
            row.iter()
                .flat_map(|&byte| (0..4).map(move |p| (byte >> (2 * p)) & 3)),
        );
    }
    Ok(Some(PointerView {
        width: CURSOR_WIDTH,
        ..view
    }))
}
