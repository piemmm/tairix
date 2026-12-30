//! The TrueType parser, outline decoder, and coverage rasteriser.

use alloc::vec;
use alloc::vec::Vec;

use tairix_abi::font_ipc::FONT_MAX_OUTLINE_POINTS;

use crate::gridfit::{self, Axes, FitMetrics, Zone};
use crate::variations::{self, Axis, AxisSetting, Gvar, VarTables};
use crate::FontError;
use tairix_util::mathf;

/// Coverage sample rows per pixel row (vertical supersampling).
const SAMPLE_ROWS: u32 = 4;

/// Line segments each quadratic Bézier is flattened into on the way to a
/// coverage bitmap.
///
/// Eight chords keep the flattening error well under a tenth of a pixel at the
/// atlas's native size, invisible at 16 coverage levels. A fixed count suits
/// a bitmap and only a bitmap; [`Face::glyph_outline`] hands its curves on
/// unflattened so a caller drawing at another size chooses its own accuracy.
const QUAD_SEGMENTS: u32 = 8;

/// The most composite component records one glyph may decode, across every
/// nesting level. Real composites are a handful; an accented letter is two.
pub(crate) const MAX_COMPONENTS: u32 = 256;

/// The deepest a composite glyph may nest components, so a cyclic composite
/// fails closed instead of overflowing the stack.
const MAX_COMPOSITE_DEPTH: u32 = 4;

/// Widest glyph bitmap, in pixels, the engine will lay out.
///
/// Neither bitmap width is a constant the engine chooses: a tight
/// proportional bitmap is sized from a glyph's own ink, and a cell bitmap
/// from the cell a caller derived from the face's declared advance. A corrupt
/// outline with runaway coordinates, or a face declaring an advance of many
/// ems, could therefore demand an unbounded allocation from a service that
/// rasterises whatever it is handed. A width past this bound fails closed. A
/// validation bound, not a capacity — legitimate glyphs are a small multiple
/// of the em.
const MAX_GLYPH_WIDTH: u32 = 1 << 14;

pub(crate) const fn err(what: &'static str) -> FontError {
    FontError::new(what)
}

/// Big-endian field reads over the raw font bytes, each bounds-checked.
pub(crate) struct Reader<'a> {
    data: &'a [u8],
}

impl<'a> Reader<'a> {
    /// What lies from `at` on: nothing, where that is past the end.
    fn after(&self, at: usize) -> Reader<'a> {
        Reader {
            data: self.data.get(at..).unwrap_or_default(),
        }
    }

    /// Where the 32-bit offset stored at `at` leads, counted from `base`:
    /// never past the end, so what little is added to it cannot overflow on a
    /// machine whose addresses are no wider than the offset.
    pub(crate) fn led_from(&self, base: usize, at: usize) -> Result<usize, FontError> {
        usize::try_from(self.u32(at)?)
            .ok()
            .and_then(|offset| base.checked_add(offset))
            .filter(|&place| place <= self.data.len())
            .ok_or(err("an offset leads past the end"))
    }

    /// Where item `index` starts of those `stride` bytes long laid from `base`
    /// on: never past the end.
    pub(crate) fn item(
        &self,
        base: usize,
        stride: usize,
        index: usize,
    ) -> Result<usize, FontError> {
        stride
            .checked_mul(index)
            .and_then(|into| base.checked_add(into))
            .filter(|&at| at <= self.data.len())
            .ok_or(err("an item lies past the end"))
    }

    pub(crate) fn u8(&self, at: usize) -> Result<u8, FontError> {
        self.data.get(at).copied().ok_or(err("truncated u8"))
    }

    pub(crate) fn i8(&self, at: usize) -> Result<i8, FontError> {
        Ok(i8::from_be_bytes([self.u8(at)?]))
    }

    pub(crate) fn u16(&self, at: usize) -> Result<u16, FontError> {
        let b = self.data.get(at..at + 2).ok_or(err("truncated u16"))?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    pub(crate) fn i16(&self, at: usize) -> Result<i16, FontError> {
        let b = self.data.get(at..at + 2).ok_or(err("truncated i16"))?;
        Ok(i16::from_be_bytes([b[0], b[1]]))
    }

    pub(crate) fn u32(&self, at: usize) -> Result<u32, FontError> {
        let b = self.data.get(at..at + 4).ok_or(err("truncated u32"))?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub(crate) fn i32(&self, at: usize) -> Result<i32, FontError> {
        let b = self.data.get(at..at + 4).ok_or(err("truncated i32"))?;
        Ok(i32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }
}

/// How tall a face's line is: its em, how far the line reaches above and below
/// the baseline, and the gap it leaves before the next, in font units.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VerticalMetrics {
    units_per_em: i32,
    ascent: i32,
    descent: i32,
    line_gap: i32,
}

impl VerticalMetrics {
    /// The bytes of `head`, and of `hhea`, they are read from.
    const HEAD_LEN: usize = 20;
    const HHEA_LEN: usize = 10;

    /// The metrics `head` and `hhea` declare.
    fn of(head: &Reader<'_>, hhea: &Reader<'_>) -> Result<Self, FontError> {
        let units_per_em = i32::from(head.u16(18)?);
        if units_per_em == 0 {
            return Err(err("unitsPerEm is zero"));
        }
        let ascent = i32::from(hhea.i16(4)?);
        let descent = -i32::from(hhea.i16(6)?);
        if ascent <= 0 || descent < 0 {
            return Err(err("non-positive vertical metrics"));
        }
        Ok(Self {
            units_per_em,
            ascent,
            descent,
            line_gap: i32::from(hhea.i16(8)?),
        })
    }

    /// Font units per em, never zero.
    #[must_use]
    pub const fn units_per_em(self) -> i32 {
        self.units_per_em
    }

    /// Ascender in font units, never zero.
    #[must_use]
    pub const fn ascent(self) -> i32 {
        self.ascent
    }

    /// Descender magnitude in font units, zero or more.
    #[must_use]
    pub const fn descent(self) -> i32 {
        self.descent
    }

    /// The extra leading between lines on top of ascent plus descent, in font
    /// units.
    #[must_use]
    pub const fn line_gap(self) -> i32 {
        self.line_gap
    }
}

/// The bytes before a face's table directory records: the sfnt version, the
/// table count and the search fields.
const DIRECTORY_HEADER_LEN: usize = 12;

/// Bytes per table directory record.
const TABLE_RECORD_LEN: usize = 16;

/// One table directory record: a table's tag and where it lies in the face.
struct TableRecord {
    tag: [u8; 4],
    offset: usize,
    length: usize,
}

/// The `count` table directory records `r` reads, from where the directory's
/// header ends.
fn table_records<'r>(
    count: u16,
    r: &'r Reader<'_>,
) -> impl Iterator<Item = Result<TableRecord, FontError>> + 'r {
    (0..usize::from(count)).map(move |i| {
        let entry = TABLE_RECORD_LEN * i;
        Ok(TableRecord {
            tag: [
                r.u8(entry)?,
                r.u8(entry + 1)?,
                r.u8(entry + 2)?,
                r.u8(entry + 3)?,
            ],
            offset: r.u32(entry + 8)? as usize,
            length: r.u32(entry + 12)? as usize,
        })
    })
}

/// Offsets of the tables the engine needs, from the table directory. The
/// variation tables are optional: a static face declares none.
struct Tables {
    head: usize,
    maxp: usize,
    /// Where the `cmap` lies and how long it is: it is read as a table of its
    /// own, exactly as a [`Survey`] reads it.
    cmap: (usize, usize),
    hhea: usize,
    hmtx: usize,
    loca: usize,
    glyf: usize,
    fvar: Option<usize>,
    avar: Option<usize>,
    gvar: Option<usize>,
    hvar: Option<usize>,
}

impl Tables {
    /// The tables the `count` records `records` holds name, in a face
    /// `face_len` bytes long, which none may start past.
    fn of(count: u16, records: &Reader<'_>, face_len: u64) -> Result<Self, FontError> {
        let mut head = None;
        let mut maxp = None;
        let mut cmap = None;
        let mut hhea = None;
        let mut hmtx = None;
        let mut loca = None;
        let mut glyf = None;
        let mut fvar = None;
        let mut avar = None;
        let mut gvar = None;
        let mut hvar = None;
        let mut cmap_len = 0;
        for record in table_records(count, records) {
            let TableRecord {
                tag,
                offset,
                length,
            } = record?;
            let named = match &tag {
                b"head" => &mut head,
                b"maxp" => &mut maxp,
                b"cmap" => {
                    cmap_len = length;
                    &mut cmap
                }
                b"hhea" => &mut hhea,
                b"hmtx" => &mut hmtx,
                b"loca" => &mut loca,
                b"glyf" => &mut glyf,
                b"fvar" => &mut fvar,
                b"avar" => &mut avar,
                b"gvar" => &mut gvar,
                b"HVAR" => &mut hvar,
                _ => continue,
            };
            if u64::try_from(offset).is_ok_and(|offset| offset > face_len) {
                return Err(err("a table starts past the end of the face"));
            }
            *named = Some(offset);
        }
        Ok(Self {
            head: head.ok_or(err("missing head table"))?,
            maxp: maxp.ok_or(err("missing maxp table"))?,
            cmap: (cmap.ok_or(err("missing cmap table"))?, cmap_len),
            hhea: hhea.ok_or(err("missing hhea table"))?,
            hmtx: hmtx.ok_or(err("missing hmtx table"))?,
            loca: loca.ok_or(err("missing loca table"))?,
            glyf: glyf.ok_or(err("missing glyf table"))?,
            fvar,
            avar,
            gvar,
            hvar,
        })
    }
}

/// A parsed TrueType face: the tables and metrics the rasteriser needs, plus
/// the sorted `(codepoint, glyph)` pairs from its `cmap`.
///
/// A variable face is parsed *instanced*: the requested axis settings are
/// resolved once into normalised `coords`, and every outline and advance is
/// varied against them on demand. A static face carries no axes and no
/// `coords`, so it behaves exactly as an unvaried TrueType face.
pub struct Face<'a> {
    r: Reader<'a>,
    tables: Tables,
    vertical: VerticalMetrics,
    glyph_count: u16,
    advance_count: u16,
    long_loca: bool,
    mapped: Vec<(u32, u16)>,
    axes: Vec<Axis>,
    coords: Vec<f32>,
    var: Option<VarTables>,
    /// The one advance every mapped spacing glyph shares, when the face is
    /// strictly monospace. Read once here because the cell grid asks for it
    /// per glyph.
    uniform: Option<u16>,
    /// What every glyph of the face is fitted against, read off its own
    /// outlines.
    fit: FitMetrics,
}

impl<'a> Face<'a> {
    /// Parse `data` (a TrueType `glyf`-outline face) at its default instance.
    ///
    /// Equivalent to [`parse_instance`](Self::parse_instance) with no settings,
    /// so a variable face renders at every axis's default and a static face is
    /// unchanged.
    ///
    /// # Errors
    ///
    /// Returns a [`FontError`] when a required table is missing, a field is
    /// truncated, the vertical metrics are non-positive, or the `cmap` runs
    /// past the end of the face or has no format-4 subtable.
    pub fn parse(data: &'a [u8]) -> Result<Self, FontError> {
        Self::parse_instance(data, &[])
    }

    /// Parse `data` and instance it at the given axis `settings`.
    ///
    /// Each setting is resolved against the face's `fvar` axes: its value is
    /// clamped into the axis range, normalised to `-1..0..+1`, and remapped
    /// through `avar` when present. Axes no setting names stay at their
    /// default, and a setting for an axis the face does not declare is ignored.
    /// A face without `fvar` accepts any settings and applies no variation, so
    /// its output is byte-identical to an unvaried parse.
    ///
    /// # Errors
    ///
    /// Returns a [`FontError`] when a required table is missing, a field is
    /// truncated, the vertical metrics are non-positive, the `cmap` runs past
    /// the end of the face or has no format-4 subtable, or a variation table
    /// (`fvar`/`avar`/`gvar`) is malformed.
    pub fn parse_instance(data: &'a [u8], settings: &[AxisSetting]) -> Result<Self, FontError> {
        let r = Reader { data };
        let face_len = u64::try_from(data.len()).unwrap_or(u64::MAX);
        let tables = Tables::of(r.u16(4)?, &r.after(DIRECTORY_HEADER_LEN), face_len)?;
        let vertical = VerticalMetrics::of(&r.after(tables.head), &r.after(tables.hhea))?;
        let long_loca = match r.i16(tables.head + 50)? {
            0 => false,
            1 => true,
            _ => return Err(err("unknown indexToLocFormat")),
        };
        let advance_count = r.u16(tables.hhea + 34)?;
        if advance_count == 0 {
            return Err(err("numberOfHMetrics is zero"));
        }
        let glyph_count = r.u16(tables.maxp + 4)?;
        let (cmap, cmap_len) = tables.cmap;
        let cmap = cmap
            .checked_add(cmap_len)
            .and_then(|end| data.get(cmap..end))
            .ok_or(err("cmap runs past the end of the face"))?;
        let mapped = parse_cmap_format4(&Reader { data: cmap })?;
        let axes = match tables.fvar {
            Some(fvar) => variations::parse_fvar(&r, fvar)?,
            None => Vec::new(),
        };
        let coords = resolve_coords(&r, &axes, tables.avar, settings)?;
        let var = match (tables.fvar, tables.gvar) {
            (Some(_), Some(gvar)) => Some(VarTables {
                gvar: Gvar::parse(&r, gvar, axes.len())?,
                hvar: tables.hvar,
            }),
            _ => None,
        };
        let mut face = Self {
            r,
            tables,
            vertical,
            glyph_count,
            advance_count,
            long_loca,
            mapped,
            axes,
            coords,
            var,
            uniform: None,
            fit: FitMetrics::default(),
        };
        face.uniform = face.read_uniform_advance();
        face.fit = face.read_fit_metrics();
        Ok(face)
    }

    /// How tall the face's line is.
    #[must_use]
    pub const fn vertical_metrics(&self) -> VerticalMetrics {
        self.vertical
    }

    /// Font units per em.
    #[must_use]
    pub fn units_per_em(&self) -> i32 {
        self.vertical.units_per_em
    }

    /// Ascender in font units.
    #[must_use]
    pub fn ascent(&self) -> i32 {
        self.vertical.ascent
    }

    /// Descender magnitude in font units (positive).
    #[must_use]
    pub fn descent(&self) -> i32 {
        self.vertical.descent
    }

    /// The sorted `(codepoint, glyph)` pairs the face's `cmap` maps.
    #[must_use]
    pub fn mapped(&self) -> &[(u32, u16)] {
        &self.mapped
    }

    /// The glyph the face maps `code` to, or `None` when it maps no such
    /// spacing glyph.
    #[must_use]
    pub fn glyph_for(&self, code: u32) -> Option<u16> {
        let index = self.mapped.binary_search_by(|&(c, _)| c.cmp(&code)).ok()?;
        Some(self.mapped[index].1)
    }

    /// The variation axes the face declares, empty for a static face.
    #[must_use]
    pub fn axes(&self) -> &[Axis] {
        &self.axes
    }

    /// Whether the face is variable — it declares both an `fvar` axis set and
    /// `gvar` outline deltas, so instancing it changes its glyphs.
    #[must_use]
    pub fn is_variable(&self) -> bool {
        self.var.is_some()
    }

    /// The `hhea` line gap in font units — the extra leading between lines on
    /// top of ascent plus descent.
    #[must_use]
    pub fn line_gap(&self) -> i32 {
        self.vertical.line_gap
    }

    /// The unvaried advance width of `glyph` in font units, straight from
    /// `hmtx`.
    fn base_advance(&self, glyph: u16) -> Result<u16, FontError> {
        let index = glyph.min(self.advance_count - 1);
        self.r.u16(self.tables.hmtx + 4 * usize::from(index))
    }

    /// The advance width of `drawing` in font units at the instanced
    /// coordinate.
    ///
    /// For a variable face the `hmtx` base is corrected by the `HVAR` advance
    /// delta when present, else derived from the glyph's varied phantom points;
    /// for a static face it is the `hmtx` value unchanged.
    ///
    /// # Errors
    ///
    /// Returns a [`FontError`] when `hmtx` is truncated, a variation store is
    /// malformed, or the face lacks a letter the drawing joins.
    pub fn advance(&self, drawing: impl Into<Drawing>) -> Result<i32, FontError> {
        match drawing.into() {
            Drawing::Glyph(glyph) => self.glyph_advance(glyph),
            Drawing::Letters(ligature) => {
                self.letter_glyphs(ligature).try_fold(0i32, |pen, glyph| {
                    Ok(pen.saturating_add(self.glyph_advance(glyph?)?))
                })
            }
        }
    }

    /// The glyph of each letter `ligature` joins.
    fn letter_glyphs(
        &self,
        ligature: Ligature,
    ) -> impl Iterator<Item = Result<u16, FontError>> + '_ {
        ligature.letters().map(|letter| {
            self.glyph_for(letter)
                .ok_or(err("no glyph for a joined letter"))
        })
    }

    /// [`advance`](Self::advance) of one glyph.
    fn glyph_advance(&self, glyph: u16) -> Result<i32, FontError> {
        let base = i32::from(self.base_advance(glyph)?);
        let Some(var) = &self.var else {
            return Ok(base);
        };
        let delta = if let Some(hvar) = var.hvar {
            variations::hvar_advance_delta(&self.r, hvar, &self.coords, glyph)?
        } else {
            let n = self.point_count(glyph)?;
            let mut deltas = vec![(0.0, 0.0); n + 4];
            var.gvar
                .deltas(&self.r, &self.coords, glyph, n, None, &mut deltas)?;
            mathf::round_i32(deltas[n + 1].0 - deltas[n].0)
        };
        Ok(base + delta)
    }

    /// The rows glyphs of this face align to and the thickness its bars
    /// share, for the grid fitter.
    ///
    /// Read from the face's own reference glyphs: the flat-sided ones fix
    /// where a zone sits, the round ones how far past it they overshoot. A
    /// face that maps none of a zone's references simply has no such zone,
    /// and its glyphs are fitted on their strokes alone.
    fn read_fit_metrics(&self) -> FitMetrics {
        /// The reference glyphs each zone is read from: the flat-sided ones,
        /// the round ones that overshoot past them, and whether the zone is
        /// the top or the bottom of those glyphs. The baseline is not listed
        /// — it is zero by definition, and only its overshoot is read.
        const SOURCES: [(&[char], &[char], bool); 4] = [
            (&['x', 'z', 'v'], &['o', 'e', 'c'], true),
            (&['H', 'E', 'Z'], &['O', 'C', 'G'], true),
            (&['b', 'd', 'h', 'k', 'l'], &[], true),
            (&['p', 'q'], &['g', 'j', 'y'], false),
        ];

        let round_bottom = self.reference_extreme(&['o', 'e', 'c'], false);
        let mut zones = vec![Zone::new(0.0, round_bottom.unwrap_or(0.0))];
        for &(flat_from, round_from, top) in &SOURCES {
            let Some(flat) = self.reference_extreme(flat_from, top) else {
                continue;
            };
            let over = self.reference_extreme(round_from, top).unwrap_or(flat);
            zones.push(Zone::new(flat, over));
        }
        FitMetrics::new(zones, self.reference_bar())
    }

    /// How thick the face draws a horizontal stroke, in font units: the ink
    /// down the middle of `H`, where its crossbar is the only stroke. `None`
    /// when the face has no `H`, or one whose middle crosses anything but a
    /// single bar.
    fn reference_bar(&self) -> Option<f64> {
        let glyph = self.glyph_for(u32::from('H'))?;
        let mut sink = RasterSink::uniform(1.0, 0.0);
        Outliner::new(self, &mut sink)
            .glyph(glyph, Affine::IDENTITY, 0)
            .ok()?;
        single_bar(&sink.segments)
    }

    /// How far the first of `chars` the face draws reaches, in font units
    /// below the baseline (negative above): its top when `top`, else its
    /// bottom. `None` when the face draws none of them.
    fn reference_extreme(&self, chars: &[char], top: bool) -> Option<f64> {
        for &ch in chars {
            let Some(glyph) = self.glyph_for(u32::from(ch)) else {
                continue;
            };
            let mut sink = RasterSink::uniform(1.0, 0.0);
            let walked = Outliner::new(self, &mut sink).glyph(glyph, Affine::IDENTITY, 0);
            if walked.is_err() || sink.segments.is_empty() {
                continue;
            }
            let reach = sink.segments.iter().fold(None, |reach: Option<f64>, seg| {
                let end = if top {
                    mathf::fmin(seg.y0, seg.y1)
                } else {
                    mathf::fmax(seg.y0, seg.y1)
                };
                Some(match reach {
                    Some(seen) if top => mathf::fmin(seen, end),
                    Some(seen) => mathf::fmax(seen, end),
                    None => end,
                })
            });
            if reach.is_some() {
                return reach;
            }
        }
        None
    }

    /// The one advance width every mapped spacing glyph shares, in font units.
    ///
    /// The cell grid only works over a strictly monospace face: every mapped
    /// glyph must advance by this uniform width or by zero (a combining mark).
    /// A face mixing two spacing widths fails closed here. This is the
    /// unvaried `hmtx` width — the monospace faces the cell grid serves are
    /// static, so instancing does not enter into it.
    ///
    /// # Errors
    ///
    /// Returns a [`FontError`] when the face maps no spacing glyph or is not
    /// strictly monospace.
    pub fn uniform_advance(&self) -> Result<u16, FontError> {
        self.uniform.ok_or(err("face is not strictly monospace"))
    }

    /// The uniform advance, or `None` when the face mixes spacing widths or
    /// maps no spacing glyph at all.
    fn read_uniform_advance(&self) -> Option<u16> {
        let mut uniform = None;
        for &(_, glyph) in &self.mapped {
            let advance = self.base_advance(glyph).ok()?;
            if advance == 0 {
                continue;
            }
            match uniform {
                None => uniform = Some(advance),
                Some(seen) if seen == advance => {}
                Some(_) => return None,
            }
        }
        uniform
    }

    /// The number of outline points `glyph` contributes to a `gvar` tuple: the
    /// point count of a simple glyph, the component count of a composite, or
    /// zero for an empty glyph (which still carries four phantom points).
    fn point_count(&self, glyph: u16) -> Result<usize, FontError> {
        let Some((start, _)) = self.glyf_range(glyph)? else {
            return Ok(0);
        };
        let contour_count = self.r.i16(start)?;
        if contour_count < 0 {
            let mut budget = MAX_COMPONENTS;
            return Ok(decode_components(&self.r, start, &mut budget)?.len());
        }
        let contour_count = usize::from(contour_count.unsigned_abs());
        if contour_count == 0 {
            return Ok(0);
        }
        Ok(usize::from(self.r.u16(start + 10 + 2 * (contour_count - 1))?) + 1)
    }

    /// The `glyf` byte range of `glyph`, or `None` for an empty outline.
    fn glyf_range(&self, glyph: u16) -> Result<Option<(usize, usize)>, FontError> {
        if glyph >= self.glyph_count {
            return Err(err("glyph id out of range"));
        }
        let i = usize::from(glyph);
        let Tables { loca, glyf, .. } = self.tables;
        let (start, end) = if self.long_loca {
            (
                self.r.led_from(glyf, loca + 4 * i)?,
                self.r.led_from(glyf, loca + 4 * i + 4)?,
            )
        } else {
            (
                glyf + usize::from(self.r.u16(loca + 2 * i)?) * 2,
                glyf + usize::from(self.r.u16(loca + 2 * i + 2)?) * 2,
            )
        };
        if end < start {
            return Err(err("loca offsets not monotonic"));
        }
        Ok((start != end).then_some((start, end)))
    }

    /// The contours of `drawing`'s outline, in the face's own font units with
    /// y up, instanced exactly as the rasteriser sees it.
    ///
    /// Curves come through as quadratics rather than chords: a caller drawing
    /// at its own scale flattens once, to the accuracy that scale needs. Font
    /// units are the face's, so divide by
    /// [`units_per_em`](Self::units_per_em) for em fractions and flip y for a
    /// space that grows downward — the two consumers place a glyph
    /// differently, so neither conversion belongs here.
    ///
    /// A glyph with no outline (a space) yields no contours.
    ///
    /// # Errors
    ///
    /// Returns a [`FontError`] for a glyph id past the face's count, a
    /// malformed or unsupported outline, or one whose point or component
    /// count runs past the bounds a hostile face is held to.
    pub fn glyph_outline(&self, drawing: impl Into<Drawing>) -> Result<Vec<Contour>, FontError> {
        let mut sink = ContourSink::new();
        self.walk(drawing.into(), &mut sink)?;
        Ok(sink.finish())
    }

    /// Hand `drawing`'s outline to `sink`, each joined letter placed where the
    /// one before it leaves the pen. Their points are charged together, as one
    /// glyph's are.
    fn walk(&self, drawing: Drawing, sink: &mut impl OutlineSink) -> Result<(), FontError> {
        let mut outliner = Outliner::new(self, sink);
        let ligature = match drawing {
            Drawing::Glyph(glyph) => return outliner.glyph(glyph, Affine::IDENTITY, 0),
            Drawing::Letters(ligature) => ligature,
        };
        let mut placed = Affine::IDENTITY;
        for glyph in self.letter_glyphs(ligature) {
            let glyph = glyph?;
            outliner.glyph(glyph, placed, 0)?;
            placed.dx += f64::from(self.glyph_advance(glyph)?);
        }
        Ok(())
    }

    /// Rasterise `drawing` into `bitmap_width × geometry.height` bytes of 4-bit
    /// (`0..=15`) coverage, row-major, one value per byte.
    ///
    /// `px_per_em` is the pixels-per-em the outline is scaled by (font units
    /// scale by `px_per_em / units_per_em`); `geometry.baseline` positions the
    /// baseline within the cell. An empty outline yields all-transparent
    /// coverage.
    ///
    /// # Errors
    ///
    /// Returns a [`FontError`] on a malformed outline (bad indices, cyclic
    /// composite, unsupported composite flags), or on an implausibly wide
    /// `bitmap_width` — a cell derived from a face that declares a runaway
    /// advance is refused rather than allocated.
    pub fn rasterise_glyph(
        &self,
        drawing: impl Into<Drawing>,
        geometry: &CellGeometry,
        px_per_em: f64,
        bitmap_width: u32,
    ) -> Result<Vec<u8>, FontError> {
        if bitmap_width > MAX_GLYPH_WIDTH {
            return Err(err("glyph cell is implausibly wide"));
        }
        let scale = px_per_em / f64::from(self.vertical.units_per_em);
        let cell_scale = self.cell_scale(geometry.width, scale);
        let span = cell_scale
            .zip(self.uniform)
            .map(|(scale_x, advance)| f64::from(advance) * scale_x);
        let sink = RasterSink {
            scale_x: cell_scale.unwrap_or(scale),
            ..RasterSink::uniform(scale, f64::from(geometry.baseline))
        };
        let segments = self.fitted_outline(drawing.into(), sink, Axes::RowsAndColumns { span })?;
        Ok(rasterise(&segments, geometry, bitmap_width))
    }

    /// [`rasterise_glyph`](Self::rasterise_glyph) with the grid fitting left
    /// out, so a test can measure what the fitting did.
    #[cfg(test)]
    pub(crate) fn rasterise_unfitted(
        &self,
        glyph: u16,
        geometry: &CellGeometry,
        px_per_em: f64,
        bitmap_width: u32,
    ) -> Result<Vec<u8>, FontError> {
        let scale = px_per_em / f64::from(self.vertical.units_per_em);
        let mut sink = RasterSink {
            scale_x: self.cell_scale(geometry.width, scale).unwrap_or(scale),
            ..RasterSink::uniform(scale, f64::from(geometry.baseline))
        };
        Outliner::new(self, &mut sink).glyph(glyph, Affine::IDENTITY, 0)?;
        Ok(rasterise(&sink.segments, geometry, bitmap_width))
    }

    /// Walk `drawing` into `sink`, snap it to the pixel grid along `axes`, and
    /// hand back the segments that can fill.
    ///
    /// A segment with no height crosses no sample row and so contributes
    /// nothing to the winding fill; it is carried this far only because the
    /// fitter reads an outline's flat edges off exactly those segments.
    fn fitted_outline(
        &self,
        drawing: Drawing,
        mut sink: RasterSink,
        axes: Axes,
    ) -> Result<Vec<Segment>, FontError> {
        self.walk(drawing, &mut sink)?;
        gridfit::fit(
            &mut sink.segments,
            axes,
            &self.fit,
            sink.baseline_y,
            sink.scale_y,
        );
        sink.segments
            .retain(|segment| segment.y0.total_cmp(&segment.y1) != core::cmp::Ordering::Equal);
        Ok(sink.segments)
    }

    /// Pixels per font unit across that put this face's uniform advance
    /// exactly on a whole number of `width`-pixel cells, or `None` when the
    /// face has no one advance to place there.
    ///
    /// A cell grid's whole premise is that the advance *is* the cell, and a
    /// face's advance rounds to it rather than landing on it: the console
    /// face's 613/1024-em advance is 8.38 pixels in the 8-pixel cell it
    /// defines. Drawn at its own width a glyph overhangs its cell and sits a
    /// twentieth of a cell further right for each column across, which is
    /// ink in the neighbouring cell and stems that no longer line up. Fitting
    /// the advance to the cell costs a 5% narrowing no reader can see and
    /// buys a grid that holds.
    ///
    /// The cell count is how many cells the advance *naturally* covers at
    /// `scale`, so a full-width face — every glyph one em, two cells of the
    /// grid it is a fallback for — is placed across its two cells rather
    /// than squeezed into one.
    fn cell_scale(&self, width: u32, scale: f64) -> Option<f64> {
        let advance = self.uniform.filter(|&advance| advance > 0)?;
        if width == 0 {
            return None;
        }
        let natural = f64::from(advance) * scale;
        let cells = mathf::fmax(mathf::round(natural / f64::from(width)), 1.0);
        Some(cells * f64::from(width) / f64::from(advance))
    }

    /// Rasterise `drawing` proportionally: a bitmap tight to its own ink in x,
    /// positioned by its left bearing rather than inside a fixed cell.
    ///
    /// The outline is scaled by `px_per_em / units_per_em` and laid out with
    /// the baseline `baseline` pixel rows below the top of a `height`-row box.
    /// The returned [`GlyphRaster`] covers only the inked columns: `left` is
    /// the integer pixel column of the leftmost ink relative to the pen origin
    /// (it may be negative), `width` reaches the rightmost ink, and ink above
    /// or below the box is clipped to the `0..height` rows. A glyph with no
    /// ink (a space) yields `width == 0`, `left == 0`, and empty coverage.
    /// Coverage keeps the 4-bit (`0..=15`) row-major convention
    /// [`rasterise_glyph`](Self::rasterise_glyph) returns.
    ///
    /// # Errors
    ///
    /// Returns a [`FontError`] on a malformed outline, or when the glyph's ink
    /// is implausibly wide (a corrupt outline), which fails closed rather than
    /// demanding an unbounded bitmap.
    pub fn rasterise_proportional(
        &self,
        drawing: impl Into<Drawing>,
        px_per_em: f64,
        baseline: u32,
        height: u32,
    ) -> Result<GlyphRaster, FontError> {
        let scale = px_per_em / f64::from(self.vertical.units_per_em);
        let sink = RasterSink::uniform(scale, f64::from(baseline));
        let mut segments = self.fitted_outline(drawing.into(), sink, Axes::Rows)?;
        let Some(left_edge) = ink_left_edge(&segments) else {
            return Ok(GlyphRaster {
                width: 0,
                height,
                left: 0,
                coverage: Vec::new(),
            });
        };
        let (left, width) = ink_extent(&segments, left_edge)?;
        if width == 0 {
            return Ok(GlyphRaster {
                width: 0,
                height,
                left: 0,
                coverage: Vec::new(),
            });
        }
        for segment in &mut segments {
            segment.x0 -= left_edge;
            segment.x1 -= left_edge;
        }
        let geometry = CellGeometry {
            width,
            height,
            baseline,
        };
        let coverage = rasterise(&segments, &geometry, width);
        Ok(GlyphRaster {
            width,
            height,
            left,
            coverage,
        })
    }
}

/// What of a face draws one character.
#[derive(Copy, Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Drawing {
    /// A glyph of its own.
    Glyph(u16),
    /// The letters it joins, side by side.
    Letters(Ligature),
}

impl From<u16> for Drawing {
    fn from(glyph: u16) -> Self {
        Self::Glyph(glyph)
    }
}

/// A Latin ligature Unicode gives a character of its own, "ﬁ" among them, for
/// older character sets' sake. Many faces have no glyph for one, and draw it
/// by its letters.
#[derive(Copy, Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Ligature(u8);

impl Ligature {
    /// The code of the first, and the letters each from there joins.
    const FIRST: u32 = 0xFB00;
    const LETTERS: [&'static str; 7] = ["ff", "fi", "fl", "ffi", "ffl", "\u{17F}t", "st"];

    /// The ligature `code` is, if it is one.
    #[must_use]
    pub fn of(code: u32) -> Option<Self> {
        let index = u8::try_from(code.checked_sub(Self::FIRST)?).ok()?;
        (usize::from(index) < Self::LETTERS.len()).then_some(Self(index))
    }

    /// The codes of the letters it joins, in order.
    pub fn letters(self) -> impl Iterator<Item = u32> {
        Self::LETTERS[usize::from(self.0)].chars().map(u32::from)
    }
}

/// A glyph rasterised proportionally: a coverage bitmap tight to the ink in x,
/// plus where that ink sits relative to the pen origin.
///
/// `coverage` is `width × height` bytes of 4-bit (`0..=15`) coverage,
/// row-major. `left` is the pixel column of the leftmost inked pixel relative
/// to the pen origin and may be negative; a caller blits the bitmap at
/// `pen_x + left`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GlyphRaster {
    /// Bitmap width in pixels (the inked horizontal extent; `0` when blank).
    pub width: u32,
    /// Bitmap height in pixels (the requested box height).
    pub height: u32,
    /// The leftmost inked column relative to the pen origin, possibly negative.
    pub left: i32,
    /// `width × height` bytes of 4-bit coverage, row-major.
    pub coverage: Vec<u8>,
}

/// Resolve the requested axis `settings` into normalised coordinates, one per
/// declared axis, remapped through `avar` when the face carries it. A static
/// face (no axes) resolves to no coordinates.
fn resolve_coords(
    r: &Reader<'_>,
    axes: &[Axis],
    avar: Option<usize>,
    settings: &[AxisSetting],
) -> Result<Vec<f32>, FontError> {
    if axes.is_empty() {
        return Ok(Vec::new());
    }
    let mut coords: Vec<f32> = axes
        .iter()
        .map(|axis| variations::normalise_axis(axis, settings))
        .collect();
    if let Some(avar) = avar {
        variations::apply_avar(r, avar, &mut coords)?;
    }
    Ok(coords)
}

/// The floored leftmost-ink x of a set of segments in pixel space, or `None`
/// when there are no segments (no ink).
fn ink_left_edge(segments: &[Segment]) -> Option<f64> {
    if segments.is_empty() {
        return None;
    }
    let mut min_x = f64::INFINITY;
    for segment in segments {
        min_x = mathf::fmin(min_x, mathf::fmin(segment.x0, segment.x1));
    }
    Some(mathf::floor(min_x))
}

/// The `(left, width)` of the tight ink box: `left` the floored leftmost ink
/// column, `width` the pixels out to the ceiled rightmost ink.
///
/// # Errors
///
/// A [`FontError`] when the width exceeds [`MAX_GLYPH_WIDTH`].
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the width is a non-negative integer-valued f64 (ceil minus \
              floor) already checked against MAX_GLYPH_WIDTH, so the \
              cast to u32 cannot truncate or lose a sign"
)]
fn ink_extent(segments: &[Segment], left_edge: f64) -> Result<(i32, u32), FontError> {
    let mut max_x = f64::NEG_INFINITY;
    for segment in segments {
        max_x = mathf::fmax(max_x, mathf::fmax(segment.x0, segment.x1));
    }
    let width = mathf::ceil(max_x) - left_edge;
    if width > f64::from(MAX_GLYPH_WIDTH) {
        return Err(err("proportional glyph ink is implausibly wide"));
    }
    Ok((mathf::round_i32(left_edge), width as u32))
}

/// Decode the first format-4 (BMP segment-mapped) subtable of the `cmap`
/// table `r` reads into a sorted `(codepoint, glyph)` list.
fn parse_cmap_format4(r: &Reader<'_>) -> Result<Vec<(u32, u16)>, FontError> {
    let subtables = r.u16(2)?;
    let mut format4 = None;
    for i in 0..usize::from(subtables) {
        let offset = r.led_from(0, 8 + 8 * i)?;
        if r.u16(offset)? == 4 {
            format4 = Some(offset);
            break;
        }
    }
    let sub = format4.ok_or(err("no format-4 cmap subtable"))?;
    let seg_count = usize::from(r.u16(sub + 6)?) / 2;
    if seg_count == 0 {
        return Err(err("empty cmap"));
    }
    let ends = sub + 14;
    let starts = ends + 2 * seg_count + 2;
    let deltas = starts + 2 * seg_count;
    let range_offsets = deltas + 2 * seg_count;
    let mut mapped = Vec::new();
    let mut reached: Option<u32> = None;
    for s in 0..seg_count {
        let end = u32::from(r.u16(ends + 2 * s)?);
        let start = u32::from(r.u16(starts + 2 * s)?);
        let delta = r.u16(deltas + 2 * s)?;
        let range_offset = r.u16(range_offsets + 2 * s)?;
        if start > end {
            return Err(err("cmap segment start exceeds end"));
        }
        // A code is looked up in the first segment ending at or after it, so
        // the ends ascend and a code an earlier segment reaches is not this
        // one's: each code is decoded once, at most 65 536 in all.
        let first = match reached {
            Some(last) if end <= last => return Err(err("cmap segments out of order")),
            Some(last) => start.max(last + 1),
            None => start,
        };
        reached = Some(end);
        for code in first..=end {
            if code == 0xFFFF {
                continue;
            }
            let glyph = if range_offset == 0 {
                let code = u16::try_from(code).map_err(|_| err("cmap code beyond BMP"))?;
                code.wrapping_add(delta)
            } else {
                let at =
                    range_offsets + 2 * s + usize::from(range_offset) + 2 * (code - start) as usize;
                let indirect = r.u16(at)?;
                if indirect == 0 {
                    continue;
                }
                indirect.wrapping_add(delta)
            };
            if glyph != 0 {
                mapped.push((code, glyph));
            }
        }
    }
    Ok(mapped)
}

/// What a face says of itself before its outlines are read: the characters it
/// maps and how tall its line is.
///
/// Decoded exactly as [`Face::parse`] decodes the same tables, so a face
/// covers a code precisely when the parsed face maps it, and a face that
/// parses can be surveyed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Survey {
    /// The mapped codes, as ascending, disjoint, inclusive ranges.
    ranges: Vec<(u32, u32)>,
    vertical: VerticalMetrics,
}

/// Why a face could not be surveyed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SurveyError<E> {
    /// The face could not be read; asking again may succeed.
    Read(E),
    /// No buffer could be had for a table the face holds; asking again may
    /// succeed.
    OutOfMemory,
    /// The face is not one this engine reads, and never will be.
    Malformed(FontError),
}

impl Survey {
    /// Survey a face `face_len` bytes long through `read`, which fills its
    /// buffer from an offset into the face and answers how many bytes it
    /// filled: fewer only where the face ends.
    ///
    /// Reads the table directory, the `cmap`, and the few bytes of `head` and
    /// `hhea` that say how tall the line is, and nothing else.
    ///
    /// # Errors
    ///
    /// [`SurveyError::Read`] with whatever `read` raised;
    /// [`SurveyError::OutOfMemory`] when a table's buffer cannot be had;
    /// [`SurveyError::Malformed`] when the directory names no table the parser
    /// needs, or one it reads is truncated, lies past `face_len`, or says what
    /// the parser refuses.
    pub fn read<E>(
        face_len: u64,
        mut read: impl FnMut(u64, &mut [u8]) -> Result<usize, E>,
    ) -> Result<Self, SurveyError<E>> {
        let mut header = [0u8; DIRECTORY_HEADER_LEN];
        fill(&mut read, 0, &mut header)?;
        let count = Reader { data: &header }
            .u16(4)
            .map_err(SurveyError::Malformed)?;
        let records = read_table(
            &mut read,
            face_len,
            DIRECTORY_HEADER_LEN,
            TABLE_RECORD_LEN * usize::from(count),
        )?;
        let tables = Tables::of(count, &Reader { data: &records }, face_len)
            .map_err(SurveyError::Malformed)?;
        let mut head = [0u8; VerticalMetrics::HEAD_LEN];
        fill(&mut read, tables.head, &mut head)?;
        let mut hhea = [0u8; VerticalMetrics::HHEA_LEN];
        fill(&mut read, tables.hhea, &mut hhea)?;
        let vertical = VerticalMetrics::of(&Reader { data: &head }, &Reader { data: &hhea })
            .map_err(SurveyError::Malformed)?;
        let (cmap, cmap_len) = tables.cmap;
        let table = read_table(&mut read, face_len, cmap, cmap_len)?;
        let mapped =
            parse_cmap_format4(&Reader { data: &table }).map_err(SurveyError::Malformed)?;
        Ok(Self {
            ranges: ranges_of(&mapped),
            vertical,
        })
    }

    /// How tall the face's line is.
    #[must_use]
    pub const fn vertical_metrics(&self) -> VerticalMetrics {
        self.vertical
    }

    /// Whether the face maps `code` to a glyph.
    #[must_use]
    pub fn covers(&self, code: u32) -> bool {
        self.ranges
            .binary_search_by(|&(start, end)| {
                if end < code {
                    core::cmp::Ordering::Less
                } else if start > code {
                    core::cmp::Ordering::Greater
                } else {
                    core::cmp::Ordering::Equal
                }
            })
            .is_ok()
    }

    /// How many codes the face maps.
    #[must_use]
    pub fn count(&self) -> u64 {
        self.ranges
            .iter()
            .map(|&(start, end)| u64::from(end - start) + 1)
            .sum()
    }
}

/// The ranges the sorted `(codepoint, glyph)` pairs `mapped` cover, ascending,
/// disjoint and inclusive.
fn ranges_of(mapped: &[(u32, u16)]) -> Vec<(u32, u32)> {
    let mut ranges: Vec<(u32, u32)> = Vec::new();
    for &(code, _) in mapped {
        match ranges.last_mut() {
            Some((_, end)) if code <= end.saturating_add(1) => *end = (*end).max(code),
            _ => ranges.push((code, code)),
        }
    }
    ranges.shrink_to_fit();
    ranges
}

/// Fill `buf` from `offset` through `read`, refusing a face that ends first.
fn fill<E>(
    read: &mut impl FnMut(u64, &mut [u8]) -> Result<usize, E>,
    offset: usize,
    buf: &mut [u8],
) -> Result<(), SurveyError<E>> {
    let at = u64::try_from(offset).map_err(|_| SurveyError::Malformed(err("table offset")))?;
    let filled = read(at, buf).map_err(SurveyError::Read)?;
    if filled == buf.len() {
        Ok(())
    } else {
        Err(SurveyError::Malformed(err("the face ends inside a table")))
    }
}

/// The `length` bytes at `offset` of a face `face_len` bytes long, read
/// through `read`.
///
/// The span is checked against the face before anything is allocated, so a
/// directory naming a table larger than the face costs nothing.
fn read_table<E>(
    read: &mut impl FnMut(u64, &mut [u8]) -> Result<usize, E>,
    face_len: u64,
    offset: usize,
    length: usize,
) -> Result<Vec<u8>, SurveyError<E>> {
    let end = offset
        .checked_add(length)
        .and_then(|end| u64::try_from(end).ok());
    if end.is_none_or(|end| end > face_len) {
        return Err(SurveyError::Malformed(err(
            "a table runs past the end of the face",
        )));
    }
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(length)
        .map_err(|_| SurveyError::OutOfMemory)?;
    bytes.resize(length, 0);
    fill(read, offset, &mut bytes)?;
    Ok(bytes)
}

/// One straight outline segment in pixel space (y grows downward).
#[derive(Copy, Clone, Debug)]
pub(crate) struct Segment {
    pub(crate) x0: f64,
    pub(crate) y0: f64,
    pub(crate) x1: f64,
    pub(crate) y1: f64,
}

/// How thick the one bar crossing the middle column of an outline of
/// `segments` is, in its own units: `None` where the middle crosses no ink, or
/// more than one bar.
pub(crate) fn single_bar(segments: &[Segment]) -> Option<f64> {
    let (left, right) =
        segments
            .iter()
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), seg| {
                (
                    mathf::fmin(lo, mathf::fmin(seg.x0, seg.x1)),
                    mathf::fmax(hi, mathf::fmax(seg.x0, seg.x1)),
                )
            });
    let middle = f64::midpoint(left, right);
    let mut crossings: Vec<(f64, i32)> = segments
        .iter()
        .filter_map(|seg| {
            let down = Segment {
                x0: seg.y0,
                y0: seg.x0,
                x1: seg.y1,
                y1: seg.x1,
            };
            crossing(&down, middle)
        })
        .collect();
    crossings.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut winding = 0;
    let mut entered = 0.0;
    let mut inked = Vec::new();
    for (at, direction) in crossings {
        let was = winding;
        winding += direction;
        if was == 0 && winding != 0 {
            entered = at;
        } else if was != 0 && winding == 0 {
            inked.push(at - entered);
        }
    }
    match inked[..] {
        [bar] if bar > 0.0 => Some(bar),
        _ => None,
    }
}

/// Where `segment` crosses the horizontal line `row`, and which way it runs
/// (`+1` downward, `-1` upward), or `None` when it does not reach it.
///
/// The span is half-open in the row, so a vertex two segments share is
/// counted once. This is the whole of the fill rule: the rasteriser sums
/// these crossings into spans, and the grid fitter sums them to the left of a
/// point to ask whether that point is inside the outline — one definition, so
/// the fitter can never disagree with the fill about where the ink is.
pub(crate) fn crossing(segment: &Segment, row: f64) -> Option<(f64, i32)> {
    let (top, bottom, at_top, at_bottom, direction) = if segment.y0 < segment.y1 {
        (segment.y0, segment.y1, segment.x0, segment.x1, 1)
    } else {
        (segment.y1, segment.y0, segment.x1, segment.x0, -1)
    };
    if row < top || row >= bottom {
        return None;
    }
    let t = (row - top) / (bottom - top);
    Some((at_top + t * (at_bottom - at_top), direction))
}

/// A font-unit affine transform: maps `(x, y)` to
/// `(a·x + c·y + dx, b·x + d·y + dy)` — the composite-component transform
/// shape the `glyf` spec defines.
#[derive(Copy, Clone)]
struct Affine {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    dx: f64,
    dy: f64,
}

impl Affine {
    const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        dx: 0.0,
        dy: 0.0,
    };

    fn apply(&self, x: f64, y: f64) -> (f64, f64) {
        (
            self.a * x + self.c * y + self.dx,
            self.b * x + self.d * y + self.dy,
        )
    }

    /// The transform applying `inner` first, then `self`.
    fn then(&self, inner: &Self) -> Self {
        Self {
            a: self.a * inner.a + self.c * inner.b,
            b: self.b * inner.a + self.d * inner.b,
            c: self.a * inner.c + self.c * inner.d,
            d: self.b * inner.c + self.d * inner.d,
            dx: self.a * inner.dx + self.c * inner.dy + self.dx,
            dy: self.b * inner.dx + self.d * inner.dy + self.dy,
        }
    }
}

/// One segment of a glyph contour, continuing from the previous point.
///
/// Quadratics come through whole. How finely a curve must be flattened
/// depends on the size it is finally drawn at, which only the caller knows,
/// so choosing a chord count here would fix it in the wrong place.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum OutlineSegment {
    /// A straight line.
    Line {
        /// Where the segment ends.
        to: (f64, f64),
    },
    /// A quadratic Bézier.
    Quadratic {
        /// The off-curve control point.
        control: (f64, f64),
        /// Where the segment ends.
        to: (f64, f64),
    },
}

/// One closed contour of a glyph outline, in the face's font units with y up.
///
/// The segments run in order from `start`, and the last returns to it, so the
/// contour is closed by construction. Contours fill by **non-zero winding**,
/// the TrueType rule: a counter is a contour wound against the one enclosing
/// it rather than a shape in its own right, which is what cuts the holes in
/// `o`, `B` and `8`.
#[derive(Clone, Debug, PartialEq)]
pub struct Contour {
    /// Where the contour begins and ends.
    pub start: (f64, f64),
    /// The segments, in order.
    pub segments: Vec<OutlineSegment>,
}

/// Where a decoded glyph outline is delivered: the face's own font units,
/// y up, with the composite-component transform already applied.
///
/// One walk feeds both consumers, so an outline cannot be decoded two
/// different ways. [`RasterSink`] flattens and maps into pixel space as the
/// segments arrive; [`ContourSink`] keeps the quadratics whole for
/// [`Face::glyph_outline`].
trait OutlineSink {
    /// Begin a closed contour at `start`.
    fn begin(&mut self, start: (f64, f64));

    /// A straight segment.
    fn line(&mut self, from: (f64, f64), to: (f64, f64));

    /// A quadratic Bézier segment.
    fn quad(&mut self, from: (f64, f64), control: (f64, f64), to: (f64, f64));
}

/// Flattens an outline into the pixel-space segments the scanline fill reads.
struct RasterSink {
    segments: Vec<Segment>,
    /// Pixels per font unit across. A cell grid narrows this so the face's
    /// advance lands exactly on the cell; everything else matches `scale_y`.
    scale_x: f64,
    /// Pixels per font unit down.
    scale_y: f64,
    baseline_y: f64,
}

impl RasterSink {
    /// A sink scaling both axes alike, for an outline drawn at its own
    /// proportions.
    fn uniform(scale: f64, baseline_y: f64) -> Self {
        Self {
            segments: Vec::new(),
            scale_x: scale,
            scale_y: scale,
            baseline_y,
        }
    }

    fn to_px(&self, (x, y): (f64, f64)) -> (f64, f64) {
        (x * self.scale_x, self.baseline_y - y * self.scale_y)
    }
}

impl OutlineSink for RasterSink {
    /// A winding fill reads its contours off the crossings, so it needs no
    /// contour identity.
    fn begin(&mut self, _start: (f64, f64)) {}

    fn line(&mut self, from: (f64, f64), to: (f64, f64)) {
        let (x0, y0) = self.to_px(from);
        let (x1, y1) = self.to_px(to);
        self.segments.push(Segment { x0, y0, x1, y1 });
    }

    /// Flatten the quadratic Bézier into [`QUAD_SEGMENTS`] chords.
    fn quad(&mut self, from: (f64, f64), control: (f64, f64), to: (f64, f64)) {
        let mut previous = from;
        for i in 1..=QUAD_SEGMENTS {
            let t = f64::from(i) / f64::from(QUAD_SEGMENTS);
            let u = 1.0 - t;
            let next = (
                u * u * from.0 + 2.0 * u * t * control.0 + t * t * to.0,
                u * u * from.1 + 2.0 * u * t * control.1 + t * t * to.1,
            );
            self.line(previous, next);
            previous = next;
        }
    }
}

/// Collects an outline as closed contours with their curves intact.
struct ContourSink {
    done: Vec<Contour>,
    open: Contour,
}

impl ContourSink {
    fn new() -> Self {
        Self {
            done: Vec::new(),
            open: Contour {
                start: (0.0, 0.0),
                segments: Vec::new(),
            },
        }
    }

    /// The contours, in outline order.
    fn finish(mut self) -> Vec<Contour> {
        if !self.open.segments.is_empty() {
            self.done.push(self.open);
        }
        self.done
    }
}

impl OutlineSink for ContourSink {
    fn begin(&mut self, start: (f64, f64)) {
        let finished = core::mem::replace(
            &mut self.open,
            Contour {
                start,
                segments: Vec::new(),
            },
        );
        if !finished.segments.is_empty() {
            self.done.push(finished);
        }
    }

    fn line(&mut self, _from: (f64, f64), to: (f64, f64)) {
        self.open.segments.push(OutlineSegment::Line { to });
    }

    fn quad(&mut self, _from: (f64, f64), control: (f64, f64), to: (f64, f64)) {
        self.open
            .segments
            .push(OutlineSegment::Quadratic { control, to });
    }
}

/// One decoded point of a simple glyph outline.
#[derive(Copy, Clone)]
struct Point {
    x: f64,
    y: f64,
    on_curve: bool,
}

/// Walks a glyph's `glyf` outline into a sink, instancing it against the
/// face's variation coordinates on the way.
///
/// Both budgets are charged across the *whole* walk rather than per nesting
/// level. A per-level cap still multiplies with depth — 65535 components each
/// naming another such composite is an expansion no depth bound alone makes
/// finite — so the count a malformed face can demand is held by one running
/// total instead.
struct Outliner<'a, 'f, S: OutlineSink> {
    face: &'a Face<'f>,
    sink: &'a mut S,
    points_left: u32,
    components_left: u32,
}

impl<'a, 'f, S: OutlineSink> Outliner<'a, 'f, S> {
    fn new(face: &'a Face<'f>, sink: &'a mut S) -> Self {
        Self {
            face,
            sink,
            points_left: FONT_MAX_OUTLINE_POINTS,
            components_left: MAX_COMPONENTS,
        }
    }

    /// Decode `glyph` under `transform`, recursing through composite glyphs.
    fn glyph(&mut self, glyph: u16, transform: Affine, depth: u32) -> Result<(), FontError> {
        if depth > MAX_COMPOSITE_DEPTH {
            return Err(err("composite glyph nesting too deep"));
        }
        let Some((start, end)) = self.face.glyf_range(glyph)? else {
            return Ok(());
        };
        let contour_count = self.face.r.i16(start)?;
        if contour_count >= 0 {
            let contour_count = usize::from(contour_count.unsigned_abs());
            self.simple(glyph, start, end, contour_count, transform)
        } else {
            self.composite(glyph, start, transform, depth)
        }
    }

    /// Decode a simple glyph's contours, applying its `gvar` deltas (with IUP
    /// for untouched points) when the face is instanced.
    fn simple(
        &mut self,
        glyph: u16,
        start: usize,
        end: usize,
        contour_count: usize,
        transform: Affine,
    ) -> Result<(), FontError> {
        let face = self.face;
        let r = &face.r;
        let mut at = start + 10;
        let mut contour_ends = Vec::with_capacity(contour_count);
        for _ in 0..contour_count {
            contour_ends.push(r.u16(at)?);
            at += 2;
        }
        let point_count = match contour_ends.last() {
            Some(&last) => usize::from(last) + 1,
            None => return Ok(()),
        };
        self.charge_points(point_count)?;
        let SimplePoints { flags, mut coords } = decode_points(r, at, end, point_count)?;
        if let Some(var) = &face.var {
            let base = coords.clone();
            let mut deltas = vec![(0.0, 0.0); point_count + 4];
            let applied = var.gvar.deltas(
                r,
                &face.coords,
                glyph,
                point_count,
                Some((&contour_ends, &base)),
                &mut deltas,
            )?;
            if applied {
                for (point, delta) in coords.iter_mut().zip(&deltas) {
                    point.0 += delta.0;
                    point.1 += delta.1;
                }
            }
        }

        let mut first = 0usize;
        for &contour_end in &contour_ends {
            let last = usize::from(contour_end);
            if last < first || last >= point_count {
                return Err(err("contour end indices not monotonic"));
            }
            let points: Vec<Point> = (first..=last)
                .map(|i| {
                    let (x, y) = transform.apply(coords[i].0, coords[i].1);
                    Point {
                        x,
                        y,
                        on_curve: flags[i] & 0x01 != 0,
                    }
                })
                .collect();
            self.contour(&points);
            first = last + 1;
        }
        Ok(())
    }

    /// Decode a composite glyph: recurse into each component with its affine
    /// transform composed onto the one placing this glyph. When the face is
    /// instanced, the composite's `gvar` deltas shift each component's
    /// placement offset before it recurses (and the component itself is
    /// varied by its own `gvar` data).
    fn composite(
        &mut self,
        glyph: u16,
        start: usize,
        transform: Affine,
        depth: u32,
    ) -> Result<(), FontError> {
        let face = self.face;
        let components = decode_components(&face.r, start, &mut self.components_left)?;
        let mut offsets: Vec<(f64, f64)> = components.iter().map(|c| (c.dx, c.dy)).collect();
        if let Some(var) = &face.var {
            let n = components.len();
            let mut deltas = vec![(0.0, 0.0); n + 4];
            if var
                .gvar
                .deltas(&face.r, &face.coords, glyph, n, None, &mut deltas)?
            {
                for (offset, delta) in offsets.iter_mut().zip(&deltas) {
                    offset.0 += delta.0;
                    offset.1 += delta.1;
                }
            }
        }
        for (component, &(dx, dy)) in components.iter().zip(&offsets) {
            let placed = transform.then(&Affine {
                a: component.a,
                b: component.b,
                c: component.c,
                d: component.d,
                dx,
                dy,
            });
            self.glyph(component.glyph, placed, depth + 1)?;
        }
        Ok(())
    }

    /// Emit one closed contour of on/off-curve points as lines and
    /// quadratics, synthesising the implied on-curve midpoints between
    /// consecutive off-curve points per the TrueType outline rules.
    fn contour(&mut self, points: &[Point]) {
        if points.is_empty() {
            return;
        }
        // Establish the starting on-curve point per the TrueType rules: the
        // first on-curve point, or — when every point is off-curve — the
        // implied midpoint between the last and first points.
        let (start, offset) = if let Some(i) = points.iter().position(|p| p.on_curve) {
            (points[i], i)
        } else {
            let a = points[points.len() - 1];
            let b = points[0];
            let mid = Point {
                x: f64::midpoint(a.x, b.x),
                y: f64::midpoint(a.y, b.y),
                on_curve: true,
            };
            (mid, points.len() - 1)
        };
        self.sink.begin((start.x, start.y));
        let mut current = start;
        let mut pending_control: Option<Point> = None;
        for k in 1..=points.len() {
            let p = points[(offset + k) % points.len()];
            match (p.on_curve, pending_control) {
                (true, None) => {
                    self.sink.line((current.x, current.y), (p.x, p.y));
                    current = p;
                }
                (true, Some(c)) => {
                    self.sink
                        .quad((current.x, current.y), (c.x, c.y), (p.x, p.y));
                    current = p;
                    pending_control = None;
                }
                (false, None) => pending_control = Some(p),
                (false, Some(c)) => {
                    let mid = Point {
                        x: f64::midpoint(c.x, p.x),
                        y: f64::midpoint(c.y, p.y),
                        on_curve: true,
                    };
                    self.sink
                        .quad((current.x, current.y), (c.x, c.y), (mid.x, mid.y));
                    current = mid;
                    pending_control = Some(p);
                }
            }
        }
        // Close the contour, through a trailing control point if one is
        // pending.
        if let Some(c) = pending_control {
            self.sink
                .quad((current.x, current.y), (c.x, c.y), (start.x, start.y));
        } else {
            let closed = current.x.total_cmp(&start.x) == core::cmp::Ordering::Equal
                && current.y.total_cmp(&start.y) == core::cmp::Ordering::Equal;
            if !closed {
                self.sink.line((current.x, current.y), (start.x, start.y));
            }
        }
    }

    /// Charge `count` outline points against the glyph's budget.
    fn charge_points(&mut self, count: usize) -> Result<(), FontError> {
        let count = u32::try_from(count).unwrap_or(u32::MAX);
        self.points_left = self
            .points_left
            .checked_sub(count)
            .ok_or(err("glyph outline exceeds the point bound"))?;
        Ok(())
    }
}

/// A simple glyph's decoded points: one flag byte and one coordinate pair per
/// point, in outline order.
struct SimplePoints {
    flags: Vec<u8>,
    coords: Vec<(f64, f64)>,
}

/// Decode a simple glyph's flags and coordinate arrays, which follow its
/// contour ends and its hinting bytecode.
fn decode_points(
    r: &Reader<'_>,
    mut at: usize,
    end: usize,
    point_count: usize,
) -> Result<SimplePoints, FontError> {
    let instruction_len = usize::from(r.u16(at)?);
    at += 2 + instruction_len;

    // Flags, with the repeat shorthand expanded.
    let mut flags = Vec::with_capacity(point_count);
    while flags.len() < point_count {
        let flag = r.u8(at)?;
        at += 1;
        flags.push(flag);
        if flag & 0x08 != 0 {
            let repeats = r.u8(at)?;
            at += 1;
            for _ in 0..repeats {
                if flags.len() == point_count {
                    return Err(err("flag repeat overruns point count"));
                }
                flags.push(flag);
            }
        }
    }

    // X deltas, then Y deltas, each cumulative.
    let mut xs = Vec::with_capacity(point_count);
    let mut x = 0i32;
    for &flag in &flags {
        if flag & 0x02 != 0 {
            let d = i32::from(r.u8(at)?);
            at += 1;
            x += if flag & 0x10 != 0 { d } else { -d };
        } else if flag & 0x10 == 0 {
            x += i32::from(r.i16(at)?);
            at += 2;
        }
        xs.push(x);
    }
    let mut ys = Vec::with_capacity(point_count);
    let mut y = 0i32;
    for &flag in &flags {
        if flag & 0x04 != 0 {
            let d = i32::from(r.u8(at)?);
            at += 1;
            y += if flag & 0x20 != 0 { d } else { -d };
        } else if flag & 0x20 == 0 {
            y += i32::from(r.i16(at)?);
            at += 2;
        }
        ys.push(y);
    }
    if at > end {
        return Err(err("simple glyph overruns its loca range"));
    }

    let coords = (0..point_count)
        .map(|i| (f64::from(xs[i]), f64::from(ys[i])))
        .collect();
    Ok(SimplePoints { flags, coords })
}

/// One decoded component of a composite glyph: which glyph it places, its
/// placement offset in font units, and its 2×2 affine scale terms.
#[derive(Copy, Clone)]
struct Component {
    glyph: u16,
    dx: f64,
    dy: f64,
    a: f64,
    b: f64,
    c: f64,
    d: f64,
}

/// Decode a composite glyph's component records, charging each against
/// `budget`.
///
/// Only plain xy offsets are supported; point-matching args and Apple's
/// scaled-component-offset interpretation fail closed.
fn decode_components(
    r: &Reader<'_>,
    start: usize,
    budget: &mut u32,
) -> Result<Vec<Component>, FontError> {
    let mut at = start + 10;
    let mut components = Vec::new();
    loop {
        *budget = budget
            .checked_sub(1)
            .ok_or(err("composite expands past the component bound"))?;
        let flags = r.u16(at)?;
        let glyph = r.u16(at + 2)?;
        at += 4;
        if flags & 0x0002 == 0 {
            return Err(err("composite point-matching args unsupported"));
        }
        // SCALED_COMPONENT_OFFSET (the Apple interpretation) would rescale the
        // offset by the component transform; the accepted faces use plain
        // font-unit offsets, so anything else is a wrong glyph waiting to
        // happen.
        if flags & 0x0800 != 0 {
            return Err(err("composite scaled component offset unsupported"));
        }
        let (dx, dy) = if flags & 0x0001 != 0 {
            let v = (f64::from(r.i16(at)?), f64::from(r.i16(at + 2)?));
            at += 4;
            v
        } else {
            let v = (f64::from(r.i8(at)?), f64::from(r.i8(at + 1)?));
            at += 2;
            v
        };
        // The component's scale terms are F2Dot14 fixed-point values.
        let f2dot14 = |at_ref: &mut usize| -> Result<f64, FontError> {
            let v = f64::from(r.i16(*at_ref)?) / 16384.0;
            *at_ref += 2;
            Ok(v)
        };
        let (x_scale, scale01, scale10, y_scale) = if flags & 0x0008 != 0 {
            let scale = f2dot14(&mut at)?;
            (scale, 0.0, 0.0, scale)
        } else if flags & 0x0040 != 0 {
            let x_scale = f2dot14(&mut at)?;
            let y_scale = f2dot14(&mut at)?;
            (x_scale, 0.0, 0.0, y_scale)
        } else if flags & 0x0080 != 0 {
            let x_scale = f2dot14(&mut at)?;
            let scale01 = f2dot14(&mut at)?;
            let scale10 = f2dot14(&mut at)?;
            let y_scale = f2dot14(&mut at)?;
            (x_scale, scale01, scale10, y_scale)
        } else {
            (1.0, 0.0, 0.0, 1.0)
        };
        components.push(Component {
            glyph,
            dx,
            dy,
            a: x_scale,
            b: scale01,
            c: scale10,
            d: y_scale,
        });
        if flags & 0x0020 == 0 {
            break;
        }
    }
    Ok(components)
}

/// The pixel geometry a glyph is rasterised into: the cell width in pixels, the
/// cell height in pixels, and the baseline row (pixel rows above the baseline).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct CellGeometry {
    /// Cell width in pixels.
    pub width: u32,
    /// Cell height in pixels.
    pub height: u32,
    /// Baseline row: pixel rows above the baseline.
    pub baseline: u32,
}

impl CellGeometry {
    /// Derive the cell geometry a face rasterises at, given its uniform
    /// `advance` (font units) and an integral `em_px` pixels-per-em.
    ///
    /// The width is the advance rounded half-up to a whole pixel; the baseline
    /// and descent are exact integer ceilings, so the metrics are reproducible
    /// bit-for-bit — this is what the generated atlas is built from.
    ///
    /// # Errors
    ///
    /// Returns a [`FontError`] when a metric overflows a `u32` or the derived
    /// cell is implausibly large.
    pub fn derive(face: &Face<'_>, advance: u16, em_px: u32) -> Result<Self, FontError> {
        let units = i64::from(face.vertical.units_per_em);
        let width_px = (i64::from(advance) * i64::from(em_px) + units / 2).div_euclid(units);
        let width = u32::try_from(width_px).map_err(|_| err("advance overflows the cell width"))?;
        let ceil_px = |value: i32| -> Result<u32, FontError> {
            let px = (i64::from(value) * i64::from(em_px) + units - 1).div_euclid(units);
            u32::try_from(px).map_err(|_| err("negative vertical metric"))
        };
        let baseline = ceil_px(face.vertical.ascent)?;
        let descent_rows = ceil_px(face.vertical.descent)?;
        let height = baseline + descent_rows;
        if width == 0 || height == 0 || height > 64 {
            return Err(err("implausible cell geometry"));
        }
        Ok(Self {
            width,
            height,
            baseline,
        })
    }
}

/// Rasterise `segments` into `width × geometry.height` bytes of 4-bit coverage
/// (`0..=15`), row-major, one value per byte.
///
/// Non-zero winding fill: each of the [`SAMPLE_ROWS`] sample rows per pixel row
/// contributes `1 / SAMPLE_ROWS` of a pixel's coverage, distributed over the
/// pixels its filled spans cross with exact fractional x extents.
fn rasterise(segments: &[Segment], geometry: &CellGeometry, width: u32) -> Vec<u8> {
    let width = width as usize;
    let mut coverage = vec![0f64; width * geometry.height as usize];
    let row_weight = 1.0 / f64::from(SAMPLE_ROWS);
    let mut crossings: Vec<(f64, i32)> = Vec::new();
    for row in 0..geometry.height {
        for sub in 0..SAMPLE_ROWS {
            let y = f64::from(row) + (f64::from(sub) + 0.5) / f64::from(SAMPLE_ROWS);
            crossings.clear();
            crossings.extend(segments.iter().filter_map(|seg| crossing(seg, y)));
            crossings.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut winding = 0;
            let mut span_start = 0.0;
            for &(x, w) in &crossings {
                if winding == 0 && w != 0 {
                    span_start = x;
                }
                let was = winding;
                winding += w;
                if was != 0 && winding == 0 {
                    let start = row as usize * width;
                    add_span(
                        &mut coverage[start..start + width],
                        span_start,
                        x,
                        row_weight,
                    );
                }
            }
        }
    }
    coverage.iter().map(|&c| quantise(c)).collect()
}

/// Quantise an accumulated coverage fraction to a 4-bit level (`0..=15`).
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the clamp bounds the value to 0..=15 before the cast, so the \
              truncation and sign loss the lints warn about cannot occur"
)]
fn quantise(coverage: f64) -> u8 {
    mathf::clamp(mathf::floor(coverage * 15.0 + 0.5), 0.0, 15.0) as u8
}

/// Add `weight × horizontal-overlap` coverage for the span `[x0, x1)` to one
/// pixel row, clipping to the cell.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "the span is clamped to [0, row.len()] (≤ 64 pixels) before the \
              float↔index conversions, so none of them can truncate, go \
              negative, or lose precision"
)]
fn add_span(row: &mut [f64], x0: f64, x1: f64, weight: f64) {
    let width = row.len() as f64;
    let x0 = mathf::fmax(x0, 0.0);
    let x1 = mathf::fmin(x1, width);
    if x0 >= x1 {
        return;
    }
    let first = mathf::floor(x0) as usize;
    let last = (mathf::ceil(x1) as usize).min(row.len());
    for (i, cell) in row.iter_mut().enumerate().take(last).skip(first) {
        let left = mathf::fmax(i as f64, x0);
        let right = mathf::fmin((i + 1) as f64, x1);
        if right > left {
            *cell += weight * (right - left);
        }
    }
}
