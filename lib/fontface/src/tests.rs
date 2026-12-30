//! Unit tests over the committed faces.

use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use std::fs;
use std::path::PathBuf;

use crate::{
    AxisSetting, CellGeometry, Face, FontError, FontFamily, Survey, SurveyError, ATLAS_EM_PX,
};

/// The native cell height the atlas is authored at (ascent 13 + descent 3).
const NATIVE_HEIGHT: u32 = 16;

/// Read a committed face by its `<family>/<file>` path under
/// `lib/font/assets`.
pub(crate) fn asset(rel: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../font/assets")
        .join(rel);
    fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// The count of inked (non-zero coverage) bytes in a bitmap.
pub(crate) fn ink(bitmap: &[u8]) -> usize {
    bitmap.iter().filter(|&&c| c > 0).count()
}

fn primary_bytes() -> Vec<u8> {
    asset("mono/Inconsolata-EX.ttf")
}

fn family_bytes() -> [Vec<u8>; 4] {
    [
        asset("mono/Inconsolata-EX.ttf"),
        asset("mono/MPLUS1Code-Regular.ttf"),
        asset("mono/D2Coding-Regular.ttf"),
        asset("mono/NotoSansHebrew-ExtraCondensed.ttf"),
    ]
}

fn family_from(bytes: &[Vec<u8>; 4]) -> FontFamily<'_> {
    FontFamily::parse(&[
        bytes[0].as_slice(),
        bytes[1].as_slice(),
        bytes[2].as_slice(),
        bytes[3].as_slice(),
    ])
    .expect("family parses")
}

/// The pixels-per-em and cell geometry the runtime uses to render a glyph at
/// `height` physical pixels, scaled linearly from the native reference.
fn runtime_geometry(face: &Face<'_>, advance: u16, height: u32) -> (CellGeometry, f64) {
    let native = CellGeometry::derive(face, advance, ATLAS_EM_PX).expect("native geometry");
    let width = (native.width * height).div_ceil(NATIVE_HEIGHT).max(1);
    let baseline = native.baseline * height / NATIVE_HEIGHT;
    let px_per_em = f64::from(ATLAS_EM_PX) * f64::from(height) / f64::from(NATIVE_HEIGHT);
    (
        CellGeometry {
            width,
            height,
            baseline,
        },
        px_per_em,
    )
}

#[test]
fn native_geometry_matches_the_atlas_cell() {
    let bytes = primary_bytes();
    let face = Face::parse(&bytes).expect("primary parses");
    let advance = face.uniform_advance().expect("monospace");
    let geometry = CellGeometry::derive(&face, advance, ATLAS_EM_PX).expect("geometry");
    assert_eq!(geometry.width, 8);
    assert_eq!(geometry.height, NATIVE_HEIGHT);
    assert_eq!(geometry.baseline, 13);
}

#[test]
fn ascii_resolves_to_the_primary_face_and_rasterises_with_ink() {
    let bytes = family_bytes();
    let family = family_from(&bytes);
    let advance = family.primary().uniform_advance().expect("monospace");
    let (index, glyph) = family.resolve(u32::from('A')).expect("A is covered");
    assert_eq!(index, 0, "ASCII comes from the primary face");

    let (geometry, px_per_em) = runtime_geometry(family.primary(), advance, NATIVE_HEIGHT);
    let bitmap = family
        .rasterise(index, glyph, &geometry, px_per_em, geometry.width * 2)
        .expect("rasterises");
    assert_eq!(
        bitmap.len(),
        (geometry.width * 2 * geometry.height) as usize
    );
    assert!(ink(&bitmap) > 0, "the letter A drew no ink");
    assert!(bitmap.iter().all(|&c| c <= 15), "coverage exceeds 4 bits");
}

#[test]
fn a_space_glyph_is_blank() {
    let bytes = family_bytes();
    let family = family_from(&bytes);
    let advance = family.primary().uniform_advance().expect("monospace");
    let (index, glyph) = family.resolve(u32::from(' ')).expect("space is covered");
    let (geometry, px_per_em) = runtime_geometry(family.primary(), advance, NATIVE_HEIGHT);
    let bitmap = family
        .rasterise(index, glyph, &geometry, px_per_em, geometry.width * 2)
        .expect("rasterises");
    assert_eq!(ink(&bitmap), 0, "space is not blank");
}

#[test]
fn a_larger_cell_rasterises_a_taller_glyph_directly_from_the_outline() {
    // The whole point of the engine: a bigger request rasterises a bigger
    // glyph from the outline, not an upscaled bitmap. Ink scales up with the
    // cell, and the bitmap is exactly the requested dimensions.
    let bytes = family_bytes();
    let family = family_from(&bytes);
    let advance = family.primary().uniform_advance().expect("monospace");
    let (index, glyph) = family.resolve(u32::from('B')).expect("B is covered");

    let render = |height: u32| {
        let (geometry, px_per_em) = runtime_geometry(family.primary(), advance, height);
        let bitmap = family
            .rasterise(index, glyph, &geometry, px_per_em, geometry.width * 2)
            .expect("rasterises");
        assert_eq!(bitmap.len(), (geometry.width * 2 * height) as usize);
        ink(&bitmap)
    };

    let small = render(14);
    let native = render(NATIVE_HEIGHT);
    let large = render(200);
    assert!(small > 0 && native > 0 && large > 0);
    assert!(
        native > small,
        "native glyph should have more ink than 14px"
    );
    assert!(
        large > native,
        "200px glyph should have more ink than native"
    );
}

#[test]
fn an_implausibly_wide_cell_is_refused_rather_than_allocated() {
    // A cell's width is not the engine's to choose: the service derives it
    // from the face's declared advance, so a face claiming an advance of a
    // hundred ems would otherwise have the sandboxed service allocate
    // hundreds of megabytes for one glyph. The tight proportional path
    // already refuses a runaway ink box; the cell path is held to the same
    // bound, and fails closed rather than trying.
    const IMPLAUSIBLE: u32 = 1 << 20;
    let bytes = primary_bytes();
    let face = Face::parse(&bytes).expect("primary parses");
    let advance = face.uniform_advance().expect("monospace");
    let geometry = CellGeometry::derive(&face, advance, ATLAS_EM_PX).expect("geometry");
    let glyph = face.glyph_for(u32::from('M')).expect("M is covered");
    assert!(
        face.rasterise_glyph(glyph, &geometry, f64::from(ATLAS_EM_PX), IMPLAUSIBLE)
            .is_err(),
        "a million-pixel cell was accepted"
    );
    assert!(
        face.rasterise_glyph(glyph, &geometry, f64::from(ATLAS_EM_PX), geometry.width)
            .is_ok(),
        "the face's own cell must still rasterise"
    );
}

#[test]
fn a_face_wider_than_the_cell_is_drawn_across_the_cells_it_covers() {
    // A monospace face is fitted so its advance lands on the cell, which is
    // right where the cell *is* its advance. A fallback face on someone
    // else's grid need not be: a full-width face on a half-width grid covers
    // two cells, and squeezing it into one would halve every glyph it lends.
    // The primary face at half its own cell stands in for that: 8.4 pixels of
    // advance over a 4-pixel cell is two cells, and the letter must be drawn
    // across both.
    let bytes = primary_bytes();
    let face = Face::parse(&bytes).expect("primary parses");
    let advance = face.uniform_advance().expect("monospace");
    let native = CellGeometry::derive(&face, advance, ATLAS_EM_PX).expect("geometry");
    let halved = CellGeometry {
        width: native.width / 2,
        ..native
    };
    let glyph = face.glyph_for(u32::from('M')).expect("M is covered");
    let bitmap = face
        .rasterise_glyph(glyph, &halved, f64::from(ATLAS_EM_PX), native.width)
        .expect("rasterises");
    let inked = |column: u32| {
        bitmap
            .chunks(native.width as usize)
            .any(|row| row[column as usize] > 0)
    };
    let rightmost = (0..native.width).rfind(|&column| inked(column));
    assert!(
        rightmost.is_some_and(|column| column > halved.width),
        "M was squeezed into one {}-pixel cell instead of the two it covers",
        halved.width
    );
}

#[test]
fn merged_repertoire_is_sorted_and_deduplicated() {
    let bytes = family_bytes();
    let family = family_from(&bytes);
    let merged = family.merged();
    assert!(!merged.is_empty());
    // Strictly ascending codepoints: earliest-face-wins leaves exactly one
    // entry per codepoint.
    assert!(
        merged.windows(2).all(|w| w[0].0 < w[1].0),
        "merged repertoire is not strictly ascending / deduplicated"
    );
    // ASCII 'A' comes from the primary face; its merged entry agrees with
    // resolution (earliest face wins) for every codepoint.
    let a = merged.iter().find(|&&(code, ..)| code == u32::from('A'));
    assert_eq!(a.map(|&(_, face, _)| face), Some(0));
    for &(code, face, glyph) in merged.iter().step_by(97) {
        assert_eq!(
            family.resolve(code),
            Some((face, glyph)),
            "merged entry disagrees with resolve at U+{code:04X}"
        );
    }
}

#[test]
fn garbage_fails_closed_rather_than_panicking() {
    assert!(Face::parse(&[]).is_err());
    assert!(Face::parse(&[0u8; 32]).is_err());
    assert!(FontFamily::parse(&[]).is_err());
}

/// Every committed face, by its path under `lib/font/assets`.
fn committed_faces() -> Vec<(String, Vec<u8>)> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../font/assets");
    let mut faces = Vec::new();
    let mut dirs = vec![root];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir).expect("assets list") {
            let path = entry.expect("asset entry").path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|ext| ext == "ttf") {
                let bytes = fs::read(&path).expect("asset reads");
                faces.push((path.display().to_string(), bytes));
            }
        }
    }
    assert!(faces.len() >= 4, "the committed faces are found");
    faces
}

/// A positioned read over `face` that records every span it was asked for.
fn recording_read<'f>(
    face: &'f [u8],
    spans: &'f core::cell::RefCell<Vec<(u64, usize)>>,
) -> impl FnMut(u64, &mut [u8]) -> Result<usize, ()> + 'f {
    move |offset, buf| {
        spans.borrow_mut().push((offset, buf.len()));
        let start = usize::try_from(offset).map_err(|_| ())?.min(face.len());
        let filled = buf.len().min(face.len() - start);
        buf[..filled].copy_from_slice(&face[start..start + filled]);
        Ok(filled)
    }
}

/// Where the directory of `face` records its table `tag`.
fn record_of(face: &[u8], tag: [u8; 4]) -> usize {
    let count = usize::from(u16::from_be_bytes([face[4], face[5]]));
    (0..count)
        .map(|i| 12 + 16 * i)
        .find(|&at| face[at..at + 4] == tag)
        .expect("a record of the table")
}

/// The big-endian `u32` at `at`.
fn word_at(face: &[u8], at: usize) -> usize {
    let word = u32::from_be_bytes(face[at..at + 4].try_into().expect("four bytes"));
    usize::try_from(word).expect("an offset or a length")
}

/// Survey `face`, keeping what it was read for.
fn survey_of(face: &[u8]) -> Result<Survey, SurveyError<()>> {
    let spans = core::cell::RefCell::new(Vec::new());
    let len = u64::try_from(face.len()).expect("len");
    Survey::read(len, recording_read(face, &spans))
}

/// A survey says what the parsed face does, from its directory, its `cmap` and
/// thirty bytes more: a scalar it says no face covers must never be one a face
/// would have drawn.
#[test]
fn a_survey_says_what_the_parsed_face_does_and_reads_little_of_it() {
    for (name, bytes) in committed_faces() {
        let spans = core::cell::RefCell::new(Vec::new());
        let face_len = u64::try_from(bytes.len()).expect("small face");
        let survey = Survey::read(face_len, recording_read(&bytes, &spans))
            .unwrap_or_else(|e| panic!("{name}: {e:?}"));
        let face = Face::parse(&bytes).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(survey.vertical_metrics(), face.vertical_metrics(), "{name}");
        assert_eq!(
            survey.count(),
            u64::try_from(face.mapped().len()).expect("count"),
            "{name}"
        );
        for &(code, _) in face.mapped() {
            assert!(survey.covers(code), "{name}: U+{code:04X}");
        }
        assert!(!survey.covers(0x10_FFFF), "{name}");

        let count = usize::from(u16::from_be_bytes([bytes[4], bytes[5]]));
        let cmap_len = word_at(&bytes, record_of(&bytes, *b"cmap") + 12);
        let read: usize = spans.borrow().iter().map(|&(_, len)| len).sum();
        assert_eq!(read, 12 + 16 * count + cmap_len + 20 + 10, "{name}");
    }
}

#[test]
fn a_survey_refuses_a_malformed_face_and_passes_a_read_failure_on() {
    let spans = core::cell::RefCell::new(Vec::new());
    for garbage in [&[][..], &[0u8; 32][..]] {
        assert!(matches!(survey_of(garbage), Err(SurveyError::Malformed(_))));
    }

    // A directory naming a `cmap` far larger than the face: refused before
    // anything is allocated or read for it.
    let mut face = primary_bytes();
    let cmap = record_of(&face, *b"cmap");
    face[cmap + 12..cmap + 16].copy_from_slice(&u32::MAX.to_be_bytes());
    let len = u64::try_from(face.len()).expect("len");
    assert!(matches!(
        Survey::read(len, recording_read(&face, &spans)),
        Err(SurveyError::Malformed(_))
    ));
    let lens: Vec<usize> = spans.borrow().iter().map(|&(_, len)| len).collect();
    assert_eq!(lens[2..], [20, 10], "nothing is read for it");

    let failing = |_: u64, _: &mut [u8]| Err::<usize, &str>("disk gone");
    assert_eq!(
        Survey::read(len, failing),
        Err(SurveyError::Read("disk gone"))
    );
}

/// A face without a table the parser needs, or whose line has no height, is
/// told from its first few bytes, never offered and then found undrawable.
#[test]
fn a_survey_refuses_the_faces_the_parser_would_for_what_it_reads() {
    let whole = face_of(&plain_tables());
    survey_of(&whole).expect("a plain face");
    Face::parse(&whole).expect("a plain face");

    for tag in [
        b"head", b"maxp", b"cmap", b"hhea", b"hmtx", b"loca", b"glyf",
    ] {
        let mut face = whole.clone();
        let record = record_of(&face, *tag);
        face[record..record + 4].copy_from_slice(b"none");
        let refused = Face::parse(&face).err().expect("the parser refuses it");
        assert_eq!(survey_of(&face), Err(SurveyError::Malformed(refused)));
    }
    for (tag, at) in [(b"head", 18), (b"hhea", 4)] {
        let mut face = whole.clone();
        let field = word_at(&face, record_of(&face, *tag) + 8) + at;
        face[field..field + 2].copy_from_slice(&[0, 0]);
        let refused = Face::parse(&face).err().expect("the parser refuses it");
        assert_eq!(survey_of(&face), Err(SurveyError::Malformed(refused)));
    }
}

#[test]
fn each_measure_of_a_line_is_read_from_its_own_field() {
    let mut bytes = face_of(&plain_tables());
    for (tag, at, value) in [
        (b"head", 18, 1000_i16),
        (b"hhea", 4, 900),
        (b"hhea", 6, -250),
        (b"hhea", 8, 30),
    ] {
        let field = word_at(&bytes, record_of(&bytes, *tag) + 8) + at;
        bytes[field..field + 2].copy_from_slice(&value.to_be_bytes());
    }
    let line = survey_of(&bytes).expect("a plain face").vertical_metrics();
    assert_eq!(
        (
            line.units_per_em(),
            line.ascent(),
            line.descent(),
            line.line_gap()
        ),
        (1000, 900, 250, 30)
    );
    let face = Face::parse(&bytes).expect("a plain face");
    assert_eq!(
        (
            face.units_per_em(),
            face.ascent(),
            face.descent(),
            face.line_gap()
        ),
        (1000, 900, 250, 30)
    );
}

/// `words`, big-endian.
fn be16(words: &[u16]) -> Vec<u8> {
    words.iter().flat_map(|word| word.to_be_bytes()).collect()
}

/// `words`, big-endian.
fn be32(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|word| word.to_be_bytes()).collect()
}

/// `len` zero bytes but for each `(at, word)` of `fields`.
fn record(len: usize, fields: &[(usize, u16)]) -> Vec<u8> {
    let mut bytes = vec![0; len];
    for &(at, word) in fields {
        bytes[at..at + 2].copy_from_slice(&word.to_be_bytes());
    }
    bytes
}

/// A face of `tables`, one after another behind their directory.
fn face_of(tables: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
    let count = u16::try_from(tables.len()).expect("few tables");
    let mut face = be32(&[0x0001_0000]);
    face.extend(be16(&[count, 0, 0, 0]));
    let mut at = 12 + 16 * tables.len();
    for (tag, bytes) in tables {
        face.extend_from_slice(*tag);
        let word = |value: usize| u32::try_from(value).expect("a small face");
        face.extend(be32(&[0, word(at), word(bytes.len())]));
        at += bytes.len();
    }
    for (_, bytes) in tables {
        face.extend_from_slice(bytes);
    }
    face
}

/// A `cmap` whose format-4 segments are `segments`, each mapping a code to the
/// glyph `delta` past it.
fn cmap_of(segments: &[(u16, u16)], delta: u16) -> Vec<u8> {
    let count = u16::try_from(segments.len()).expect("few segments");
    let mut subtable = be16(&[4, 0, 0, count * 2, 0, 0, 0]);
    let column = |subtable: &mut Vec<u8>, word: &dyn Fn(u16, u16) -> u16| {
        for &(start, end) in segments {
            subtable.extend_from_slice(&word(start, end).to_be_bytes());
        }
    };
    column(&mut subtable, &|_, end| end);
    subtable.extend_from_slice(&[0, 0]);
    column(&mut subtable, &|start, _| start);
    column(&mut subtable, &|_, _| delta);
    column(&mut subtable, &|_, _| 0);
    let length = u16::try_from(subtable.len()).expect("a short subtable");
    subtable[2..4].copy_from_slice(&length.to_be_bytes());

    let mut cmap = be16(&[0, 1, 3, 1]);
    cmap.extend(be32(&[12]));
    cmap.extend_from_slice(&subtable);
    cmap
}

/// The tables of a face that draws 'A', a box 300 by 700 in an em of 1000, on
/// an advance of 500, as glyph 1.
fn plain_tables() -> Vec<(&'static [u8; 4], Vec<u8>)> {
    let mut boxed = be16(&[1, 0, 0, 0, 0, 3, 0]);
    boxed.extend_from_slice(&[1; 4]);
    boxed.extend(be16(&[100, 300, 0, 300u16.wrapping_neg()]));
    boxed.extend(be16(&[0, 0, 700, 0]));
    let len = u32::try_from(boxed.len()).expect("a small glyph");
    vec![
        (b"head", record(54, &[(18, 1000), (50, 1)])),
        (
            b"hhea",
            record(
                36,
                &[(4, 800), (6, 200u16.wrapping_neg()), (8, 90), (34, 1)],
            ),
        ),
        (b"maxp", record(6, &[(4, 2)])),
        (
            b"cmap",
            cmap_of(&[(0x41, 0x41), (0xFFFF, 0xFFFF)], 1u16.wrapping_sub(0x41)),
        ),
        (b"hmtx", be16(&[500, 0, 0])),
        (b"loca", be32(&[0, 0, len])),
        (b"glyf", boxed),
    ]
}

/// [`plain_tables`] varied along `wght`, whose heaviest adds 100 to the
/// advance and moves no point.
fn varied_tables() -> Vec<(&'static [u8; 4], Vec<u8>)> {
    let fixed = |value: u32| value << 16;
    let mut fvar = be32(&[0x0001_0000]);
    fvar.extend(be16(&[16, 2, 1, 20, 0, 0]));
    fvar.extend_from_slice(b"wght");
    fvar.extend(be32(&[fixed(100), fixed(400), fixed(900), 0]));

    let tuple = [be16(&[1, 10, 3, 0xA000, 0x4000]), vec![0, 0x87, 0x87]].concat();
    let mut gvar = be32(&[0x0001_0000]);
    gvar.extend(be16(&[1, 0]));
    gvar.extend(be32(&[32]));
    gvar.extend(be16(&[2, 1]));
    let len = u32::try_from(tuple.len()).expect("a small tuple");
    gvar.extend(be32(&[32, 0, 0, len]));
    gvar.extend_from_slice(&tuple);

    let mut hvar = be32(&[0x0001_0000, 20, 54, 0, 0]);
    hvar.extend(be16(&[1]));
    hvar.extend(be32(&[12]));
    hvar.extend(be16(&[1]));
    hvar.extend(be32(&[22]));
    hvar.extend(be16(&[1, 1, 0, 0x4000, 0x4000]));
    hvar.extend(be16(&[2, 1, 1, 0, 0, 100]));
    hvar.extend_from_slice(&[1, 0]);
    hvar.extend(be32(&[2]));
    hvar.extend_from_slice(&[0, 1]);

    let mut tables = plain_tables();
    tables.extend([(b"fvar", fvar), (b"gvar", gvar), (b"HVAR", hvar)]);
    tables
}

/// 'A' of `face` at its heaviest, measured and outlined: its advance and how
/// many contours it has.
fn drawn(face: &[u8]) -> Result<(i32, usize), FontError> {
    let heaviest = [AxisSetting {
        tag: *b"wght",
        value: 900.0,
    }];
    let face = Face::parse_instance(face, &heaviest)?;
    let glyph = face.glyph_for(0x41).expect("it maps 'A'");
    Ok((face.advance(glyph)?, face.glyph_outline(glyph)?.len()))
}

/// An offset that leads past the end of the face is refused as what it is,
/// before anything is added to it: on a machine whose addresses are 32 bits
/// wide that sum would overflow.
#[test]
fn an_offset_leading_past_the_end_is_refused_wherever_it_is_read() {
    let whole = face_of(&varied_tables());
    assert_eq!(drawn(&whole).expect("a varied face"), (600, 1));

    let table = |tag: &[u8; 4]| word_at(&whole, record_of(&whole, *tag) + 8);
    let recorded = [
        b"head", b"maxp", b"cmap", b"hhea", b"hmtx", b"loca", b"glyf", b"fvar", b"gvar", b"HVAR",
    ]
    .map(|tag| record_of(&whole, *tag) + 8);
    let within = [
        (b"cmap", 8),
        (b"loca", 4),
        (b"loca", 8),
        (b"gvar", 8),
        (b"gvar", 16),
        (b"gvar", 24),
        (b"gvar", 28),
        (b"HVAR", 4),
        (b"HVAR", 8),
        (b"HVAR", 22),
        (b"HVAR", 28),
    ]
    .map(|(tag, at)| table(tag) + at);
    for at in recorded.into_iter().chain(within) {
        for past in [0x7FFF_FFF0, u32::MAX - 1, u32::MAX] {
            let mut face = whole.clone();
            face[at..at + 4].copy_from_slice(&past.to_be_bytes());
            assert!(drawn(&face).is_err(), "{past:#x} at {at}");
        }
    }
}

/// So is an item of a table placed past it by how wide and how many the items
/// say they are.
#[test]
fn a_delta_row_placed_past_the_end_is_refused() {
    let mut face = face_of(&varied_tables());
    let hvar = word_at(&face, record_of(&face, *b"HVAR") + 8);
    let mut put = |at: usize, bytes: &[u8]| {
        face[hvar + at..hvar + at + bytes.len()].copy_from_slice(bytes);
    };
    put(42, &be16(&[0xFFFF, 0xFFFF, 0xFFFF]));
    put(55, &[0x1F]);
    put(56, &be32(&[1]));
    put(60, &be16(&[0xFFFE]));
    assert!(drawn(&face).is_err());
}

/// [`plain_tables`] with a `cmap` of `segments`.
fn face_with_segments(segments: &[(u16, u16)]) -> Vec<u8> {
    let mut tables = plain_tables();
    for (tag, bytes) in &mut tables {
        if *tag == b"cmap" {
            *bytes = cmap_of(segments, 1);
        }
    }
    face_of(&tables)
}

/// The lookup takes the first segment ending at or after a code, so a code
/// an earlier segment reaches is never a later one's.
#[test]
fn overlapping_cmap_segments_decode_as_the_lookup_reads_them() {
    let survey =
        survey_of(&face_with_segments(&[(10, 20), (15, 30), (0xFFFF, 0xFFFF)])).expect("read");
    assert!((10..=30).all(|code| survey.covers(code)));
    assert!(!survey.covers(9) && !survey.covers(31));
    assert_eq!(survey.count(), 21);

    let survey =
        survey_of(&face_with_segments(&[(10, 20), (5, 30), (0xFFFF, 0xFFFF)])).expect("read");
    assert!(
        !survey.covers(7),
        "the first segment ending past it starts after it"
    );
    assert!((10..=30).all(|code| survey.covers(code)));
}

/// Segments that do not ascend would each be decoded whole: twenty spanning
/// the plane are over a million entries from a table of a few hundred bytes.
#[test]
fn a_cmap_whose_segments_do_not_ascend_is_refused_without_decoding_them() {
    let segments = [(0, 0xFFFE); 20];
    assert!(matches!(
        survey_of(&face_with_segments(&segments)),
        Err(SurveyError::Malformed(_))
    ));
}
