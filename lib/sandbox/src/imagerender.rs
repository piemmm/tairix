//! The sandboxed image-rendering service: icon rasterisation, thumbnails,
//! desktop wallpaper placement, and document viewing.
//!
//! An application bundle's icon artwork (SVG or PNG bytes shipped inside
//! the bundle by whoever authored it, not by the system), a desktop
//! wallpaper (a photograph the user picked, or a shipped master), and a
//! document a user opened in the viewer are all untrusted input, so
//! decoding and drawing them must not run in the calling process. This
//! module is the parser-sandbox service for all three: the worker side
//! sniffs the format, decodes it, draws it, and replies with validated
//! straight-alpha RGBA8 pixels; the parent side ([`rasterise_icon`],
//! [`plan_wallpaper`], [`render_page`]) trusts nothing about a reply
//! beyond its length and echoed geometry before handing the bytes to the
//! compositor. A crashed or misbehaving worker is contained and replaced
//! by the [`crate::host::ParserSandbox`] seam, and either failure mode — a
//! typed refusal or a sandbox failure — simply means the caller falls back
//! to its own built-in glyph, the desktop backdrop colour, or a stated
//! reason drawn in the viewer's window.
//!
//! # Handing over an untrusted file
//!
//! A file arrives through one path, whatever it is for: its length is
//! declared, then it is carried in pieces no larger than
//! [`MAX_DOCUMENT_CHUNK`] — streamed from a reader by [`upload_document`], or
//! sent by [`send_document`] for a caller that already holds the whole of
//! it. There is deliberately no
//! second way — a request carrying a whole file inline is bounded by what
//! one protocol frame holds, and a source ceiling set anywhere else can
//! quietly exceed that and be refused by the transport rather than served.
//! Streaming also means a caller reading a file need never hold it whole.
//!
//! # Producing icon pixels
//!
//! An **SVG** icon decodes into the desktop's shared vector form
//! (`tairix_svg::decode` then `tairix_icon::VectorIcon::from_svg`) and
//! rasterises directly onto a `side`×`side` surface through the one artwork
//! path every vector asset shares (`VectorIcon::rasterise`);
//! the premultiplied surface is un-premultiplied back to straight alpha for
//! the wire.
//!
//! A **PNG** icon decodes through the complete, fail-closed
//! `tairix_image` decoder, bounded by its own decode limits — tighter than
//! and distinct from the requested output side, so a small `side` cannot
//! be used to smuggle a huge source image past a small reply — and is
//! then fitted inside the `side`×`side` square preserving its aspect
//! ratio and centred, with fully transparent padding on the shorter axis,
//! through the crate's one shared resampler (`tairix_raster::resample`) —
//! never a second, private scaling implementation.
//!
//! # Drawing a picture file as its own content
//!
//! A thumbnail is the document uploaded last, drawn fitted inside a square.
//! Its peak decode is forecast from the header and held to
//! [`MAX_THUMBNAIL_PEAK_BYTES`] before any pixel buffer exists, it decodes
//! straight to the size the square needs (`tairix_image::decode_fitted`), and
//! it is centred on transparent padding without being enlarged, so what it
//! shows of a small file is the file. The worker lets the document go once it
//! is drawn.
//!
//! # Producing wallpaper pixels
//!
//! A wallpaper render is told two extents: the **screen** it models and the
//! **destination** it actually writes — the same extent for the desktop's
//! own wallpaper, a smaller one for the chooser's true-scale preview.
//! `OP_WALLPAPER_PREPARE` sniffs and decodes the source image at the
//! smallest scale its format offers that still covers the *screen*
//! (`tairix_image::decode_fitted`, so an 8.3-megapixel master bound for a
//! 1080p screen never becomes 8.3 megapixels of held RGBA), then asks the
//! one shared scaling arithmetic (`tairix_wallpaper::nominal_source_size`)
//! what size that decoded image must be treated as having to draw a
//! screen-sized composition onto the destination instead. Exactly when the
//! destination is the screen (the desktop's own case) this nominal size is
//! the decoded size itself, so nothing more happens; otherwise the decoded
//! pixels are resampled once, through the crate's one shared resampler, down
//! to that nominal size before anything is placed — never upscaled, since a
//! destination larger than the screen it claims to model is refused. The
//! placement onto the destination is then computed from the nominal size
//! through the one shared placement geometry (`tairix_wallpaper::place`),
//! so the held pixels and the placement's source rectangle always share one
//! coordinate space, and both are held until `OP_WALLPAPER_RELEASE`.
//! `OP_WALLPAPER_BAND` then produces destination rows of that placement a
//! band at a time, each small enough that both sides go on using one buffer
//! for them all, either by repeating the (possibly resampled) source
//! at 1:1 ([`tairix_wallpaper::WallpaperFit::Tile`]) or by resampling its
//! placed source rectangle through the same shared resampler the icon path
//! uses. Wherever the destination is not fully covered by the placement (a
//! letterboxed fit, a source smaller than the screen), those pixels are
//! fully transparent, so the desktop's own backdrop colour shows through —
//! this service never draws a backdrop.
//!
//! # Viewing a document
//!
//! A viewer holds a file open and moves about inside it, so the view is a
//! *session* rather than a one-shot render. [`open_view`] validates the
//! uploaded document's structure and answers what it declares — its format,
//! how many entries it holds, whether they are frames to play or pages to
//! choose between, and the picture the container as a whole is.
//! [`select_page`] decodes one entry and the worker holds it;
//! [`render_page`] says what extent the whole picture is scaled to and
//! which *rectangle* of that scaling to draw, and collects it band by band;
//! [`close_view`] drops both.
//!
//! That render shape is a zoom's own shape, and three things follow from
//! it. A zoomed-in viewer sends the rectangle it is actually showing, so
//! the work and the reply are bounded by the window rather than by the
//! picture — a hundred-megapixel page costs the same to pan around as a
//! small one, and the scaled picture is never allocated at all. Panning is
//! exact, because the rectangle is addressed in the destination's own
//! pixels: moving by one screen pixel costs one, where naming an integer
//! rectangle of the *page* would quantise a pan to the zoom factor. And the
//! decoded page stays in the worker between requests, so panning and
//! zooming re-draw it rather than decoding it again; the walk owns the
//! document for the same reason, since an animation's frames composite onto
//! their predecessors and a walk rebuilt per request would re-composite
//! every frame before the one asked for.
//!
//! One shape, two backings ([`ViewFormat`]). A raster document is decoded
//! to pixels once per page and a render resamples the rectangle out of
//! them. A vector document has no pixels: the drawing is decoded once at
//! open, and each band rasterises its contours straight into the rectangle
//! it answers, so every zoom level is drawn at full precision rather than
//! resampled from one — and a magnification no buffer could hold costs the
//! window like any other.
//!
//! The viewer's own rotation and flip are deliberately *not* here. They are
//! a permutation of pixels the caller has already been handed and validated,
//! not a decode, so they belong to whatever holds the picture — turning what
//! is displayed costs a window, where turning what was decoded costs the
//! whole page (`tairix_raster::Surface::reoriented`). What this service
//! *does* apply is the orientation a file itself declares, because that is
//! part of reading the file: `tairix_image` rights a turned photograph as it
//! decodes it.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use tairix_geometry::{fit_within, Rect};
use tairix_icon::{VectorIcon, MAX_ARTWORK_BYTES, MAX_ARTWORK_SIDE};
use tairix_image::{
    DecodeError, DecodeLimits, FitBox, ImageFormat, RasterImage, Sequence, SequenceKind,
    SpriteName, PROGRESSIVE_420_BYTES_PER_PIXEL,
};
use tairix_raster::{
    resample, resample_window, Region, ResampleError, Rgba8Image, Surface, MAX_DRAWING_EXTENT,
};
use tairix_svg::{SvgError, SvgImage};

use tairix_svg::font::{FaceRequest, FontProvider};

use crate::svgfonts::{FaceWant, FontTable, FontWants, FontsFault, TableFonts};
use tairix_util::fallible;
use tairix_wallpaper::{Placement, WallpaperFit};

use crate::host::{Launcher, ParserSandbox, SandboxError, Unbelieved};
use crate::proto::MAX_FRAME;
use crate::wire::{Reader, Refusable, Writer, BYTES_PREFIX};
use crate::worker::Service;

#[cfg(test)]
#[path = "imagerender_tests.rs"]
mod tests;

// ---------------------------------------------------------------------
// Icon rasterisation
// ---------------------------------------------------------------------

/// Largest pixel side a caller may request for the rasterised output.
///
/// `512 * 512 * 4` bytes is a 1 MiB reply, comfortably under
/// [`crate::proto::MAX_FRAME`]; no desktop icon slot is ever asked to
/// render larger than this.
pub const MAX_ICON_SIDE: u32 = 512;

/// Largest total PNG source pixel count
/// ([`tairix_icon::MAX_ARTWORK_SIDE`] squared).
const PNG_DECODE_MAX_PIXELS: u64 = (MAX_ARTWORK_SIDE as u64) * (MAX_ARTWORK_SIDE as u64);

/// Icon-rasterisation request opcode.
const OP_RASTERISE: u8 = 1;

/// Glyph-geometry supply opcode: the host answering what a previous request
/// reported it wanted.
const OP_FONTS_SUPPLY: u8 = 12;

/// Thumbnail opcode: the uploaded document drawn as its own content.
const OP_THUMBNAIL: u8 = 19;

/// Application-sprite opcode: the sprite of the uploaded sprite area a RISC OS
/// application is shown by, drawn as its icon.
const OP_APPLICATION_SPRITE: u8 = 21;

/// Boot-scan opcode: the sprite files a RISC OS application's `!Boot` loads,
/// read as untrusted text.
const OP_BOOT_SPRITES: u8 = 22;

/// Boot-claims opcode: what a RISC OS application's `!Boot` claims — the
/// filetypes it runs and whether it is a resource — read as untrusted text.
const OP_BOOT_CLAIMS: u8 = 23;

/// Largest side, in pixels, of a sprite an application is shown by.
///
/// A fixed bound on untrusted input, not a capacity: an application's icon is
/// a few dozen pixels across, so a larger sprite of its name is no icon and is
/// refused before a pixel of it is decoded.
pub const MAX_APPLICATION_SPRITE_SIDE: u32 = 512;

/// Largest decode, in bytes, a thumbnail may cost at its peak.
///
/// A fixed containment bound, not a capacity: a thumbnail is decoration made
/// for every picture on screen, so its decode is held to what one tile is
/// worth rather than to what the viewer must open. The forecast is read from
/// the header before a pixel buffer exists, so a picture past it costs only
/// its header.
pub const MAX_THUMBNAIL_PEAK_BYTES: u64 = 32 << 20;

/// Reply tag shared by every refusal this service returns, whatever the
/// request opcode: an error code byte follows.
pub(crate) const REPLY_ERROR: u8 = 0;
/// Icon-rasterisation success reply tag.
const REPLY_PIXELS: u8 = 1;
/// Reply tag shared by every op that decodes a document which turned out to
/// need glyph geometry the worker has not been given: the encoded wants
/// follow, and the host supplies them and asks again.
const REPLY_FONTS_NEEDED: u8 = 2;
/// Acknowledgement of a supplied glyph table.
const REPLY_FONTS_STORED: u8 = 3;
/// Thumbnail success reply tag: the square's side, where the picture lies in
/// it (left, top, width, height), then the square's pixels.
const REPLY_FITTED: u8 = 19;

/// Reply tag of a successful `OP_BOOT_SPRITES`: a count of paths, each
/// length-prefixed.
const REPLY_SPRITE_FILES: u8 = 22;

/// Reply tag of a successful `OP_BOOT_CLAIMS`: the resource flag, then a count
/// of filetypes, each a `u16`.
const REPLY_BOOT_CLAIMS: u8 = 23;

/// Icon refusal wire codes.
const REFUSAL_MALFORMED_REQUEST: u8 = 1;
const REFUSAL_UNSUPPORTED_FORMAT: u8 = 2;
const REFUSAL_MALFORMED_IMAGE: u8 = 3;
const REFUSAL_UNRENDERABLE: u8 = 4;
const REFUSAL_TOO_LARGE: u8 = 5;

/// Why the service refused an icon-rasterisation request, carried typed
/// over the wire.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum IconRefusal {
    /// The request payload violated the request grammar (bad opcode, an
    /// out-of-range `side`, an oversize icon, or trailing bytes).
    MalformedRequest,
    /// The icon bytes are neither a recognised PNG signature nor a
    /// document that even looks like SVG (not UTF-8, or no `<svg>` root).
    UnsupportedFormat,
    /// The bytes are the recognised format but failed its decoder.
    MalformedImage,
    /// A buffer the decode or the rasterise needed could not be allocated,
    /// so the picture is sound but this machine cannot produce it right now.
    /// The caller falls back to its own built-in glyph either way.
    Unrenderable,
    /// A thumbnail's picture is past what a thumbnail may cost to decode.
    TooLarge,
}

impl IconRefusal {
    const fn to_wire(self) -> u8 {
        match self {
            Self::MalformedRequest => REFUSAL_MALFORMED_REQUEST,
            Self::UnsupportedFormat => REFUSAL_UNSUPPORTED_FORMAT,
            Self::MalformedImage => REFUSAL_MALFORMED_IMAGE,
            Self::Unrenderable => REFUSAL_UNRENDERABLE,
            Self::TooLarge => REFUSAL_TOO_LARGE,
        }
    }

    const fn from_wire(raw: u8) -> Option<Self> {
        match raw {
            REFUSAL_MALFORMED_REQUEST => Some(Self::MalformedRequest),
            REFUSAL_UNSUPPORTED_FORMAT => Some(Self::UnsupportedFormat),
            REFUSAL_MALFORMED_IMAGE => Some(Self::MalformedImage),
            REFUSAL_UNRENDERABLE => Some(Self::Unrenderable),
            REFUSAL_TOO_LARGE => Some(Self::TooLarge),
            _ => None,
        }
    }
}

impl core::fmt::Display for IconRefusal {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::MalformedRequest => f.write_str("malformed icon-rasterise request"),
            Self::UnsupportedFormat => f.write_str("icon bytes are neither PNG nor SVG"),
            Self::MalformedImage => f.write_str("icon image failed to decode"),
            Self::Unrenderable => {
                f.write_str("icon decoded but could not be rasterised at the requested size")
            }
            Self::TooLarge => f.write_str("picture too large to draw as a thumbnail"),
        }
    }
}

/// Typed failure [`rasterise_icon`] can report.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum IconRasterFailure {
    /// The sandbox itself failed (crash, launch failure, oversize).
    Sandbox(SandboxError),
    /// The worker refused the request with the carried typed reason.
    Refused(IconRefusal),
    /// The worker's reply violated the reply grammar or lied about its
    /// geometry: it cannot be believed, so the caller gets nothing
    /// (fail closed).
    ReplyMalformed,
    /// The drawing names lettering no installed font can furnish, so the
    /// caller's own font seam could not answer what the worker asked for.
    /// The picture would be wrong without it, so nothing is drawn.
    FontsUnavailable,
    /// There was no memory here for the request or its answer.
    NoMemory,
}

impl Unbelieved for IconRasterFailure {
    fn unbelieved(&self) -> bool {
        *self == Self::ReplyMalformed
    }
}

impl core::fmt::Display for IconRasterFailure {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Sandbox(inner) => write!(f, "parser sandbox failed: {inner}"),
            Self::Refused(refusal) => write!(f, "worker refused: {refusal}"),
            Self::ReplyMalformed => f.write_str("worker reply violated the reply grammar"),
            Self::FontsUnavailable => f.write_str("no installed font can draw this lettering"),
            Self::NoMemory => f.write_str("there is not enough memory for the picture"),
        }
    }
}

/// The service the sandboxed worker runs: icon rasterisation
/// (`OP_RASTERISE`), wallpaper placement (`OP_WALLPAPER_*`), and document
/// viewing (`OP_VIEW_*`) over a document uploaded with `OP_DOC_*`. Total by
/// construction — every failure is a typed error reply.
///
/// A wallpaper prepare holds one decoded source and its placement between
/// `OP_WALLPAPER_PREPARE` and `OP_WALLPAPER_RELEASE`, and a view holds one
/// open document and its decoded page between `OP_VIEW_OPEN` and
/// `OP_VIEW_RELEASE`; icon rasterisation carries no state and is unaffected
/// by whatever sequence is interleaved with it, since a worker is reused
/// across many requests. Uploading a fresh document drops both, because
/// neither describes the new one.
#[derive(Default)]
pub struct ImageRenderService {
    /// The untrusted file most recently uploaded, which a wallpaper
    /// prepare decodes and a view open takes ownership of.
    document: Option<Document>,
    wallpaper: Option<PreparedWallpaper>,
    view: Option<ViewSession>,
    /// A document opened for editing, and the entry of it decoded last.
    edit: Option<crate::imageedit::EditSession>,
    /// The glyph geometry the host last supplied, which a decode of a
    /// document carrying `<text>` is served from. Empty until the host
    /// sends one, which is what makes the first round report what it wants.
    fonts: FontTable,
}

impl Service for ImageRenderService {
    fn handle(&mut self, request: &[u8]) -> Vec<u8> {
        match request.first().copied() {
            Some(OP_RASTERISE) => match dispatch_icon(request, &self.fonts) {
                Ok(reply) => reply,
                Err(refusal) => encode_error(refusal.to_wire()),
            },
            Some(OP_FONTS_SUPPLY) => match self.handle_fonts_supply(request) {
                Ok(reply) => reply,
                Err(refusal) => encode_error(refusal.to_wire()),
            },
            Some(OP_THUMBNAIL) => match self.handle_thumbnail(request) {
                Ok(reply) => reply,
                Err(refusal) => encode_error(refusal.to_wire()),
            },
            Some(OP_APPLICATION_SPRITE) => match self.handle_application_sprite(request) {
                Ok(reply) => reply,
                Err(refusal) => encode_error(refusal.to_wire()),
            },
            Some(OP_BOOT_SPRITES) => match handle_boot_sprites(request) {
                Ok(reply) => reply,
                Err(refusal) => encode_error(refusal.to_wire()),
            },
            Some(OP_BOOT_CLAIMS) => match handle_boot_claims(request) {
                Ok(reply) => reply,
                Err(refusal) => encode_error(refusal.to_wire()),
            },
            Some(
                OP_WALLPAPER_PREPARE | OP_WALLPAPER_BAND | OP_WALLPAPER_RELEASE | OP_WALLPAPER_PLAN,
            ) => match self.dispatch_wallpaper(request) {
                Ok(reply) => reply,
                Err(refusal) => encode_error(refusal.to_wire()),
            },
            Some(OP_DOC_BEGIN | OP_DOC_PUSH) => match self.dispatch_document(request) {
                Ok(reply) => reply,
                Err(refusal) => encode_error(refusal.to_wire()),
            },
            Some(OP_VIEW_OPEN | OP_VIEW_PAGE | OP_VIEW_RENDER | OP_VIEW_BAND | OP_VIEW_RELEASE) => {
                match self.dispatch_view(request) {
                    Ok(reply) => reply,
                    Err(refusal) => encode_error(refusal.to_wire()),
                }
            }
            Some(op) if crate::imageedit::is_edit_op(op) => {
                crate::imageedit::dispatch(request, &mut self.document, &mut self.edit)
            }
            Some(op) if crate::imageinspect::is_inspect_op(op) => {
                crate::imageinspect::dispatch(request, &mut self.document)
            }
            _ => encode_error(REFUSAL_MALFORMED_REQUEST),
        }
    }
}

/// Encode a [`REPLY_ERROR`] reply carrying `code`, whichever refusal
/// enum's wire mapping produced it.
pub(crate) fn encode_error(code: u8) -> Vec<u8> {
    let mut w = Writer::new();
    w.u8(REPLY_ERROR);
    w.u8(code);
    w.finish()
}

/// Decode the icon-rasterisation request, rasterise, and encode the reply.
fn dispatch_icon(request: &[u8], fonts: &FontTable) -> Result<Vec<u8>, IconRefusal> {
    let mut r = Reader::new(request);
    let op = r.u8().map_err(|_| IconRefusal::MalformedRequest)?;
    if op != OP_RASTERISE {
        return Err(IconRefusal::MalformedRequest);
    }
    let side = r.u32().map_err(|_| IconRefusal::MalformedRequest)?;
    if side == 0 || side > MAX_ICON_SIDE {
        return Err(IconRefusal::MalformedRequest);
    }
    let icon = r
        .bytes(MAX_ARTWORK_BYTES)
        .map_err(|_| IconRefusal::MalformedRequest)?;
    if !r.is_exhausted() {
        return Err(IconRefusal::MalformedRequest);
    }
    match rasterise(side, icon, fonts)? {
        Rasterised::Pixels(rgba) => {
            let mut w = Writer::new();
            w.u8(REPLY_PIXELS);
            w.u32(side);
            w.bytes(&rgba);
            Ok(w.finish())
        }
        Rasterised::FontsNeeded(wants) => Ok(encode_fonts_needed(&wants)),
    }
}

impl ImageRenderService {
    /// `OP_THUMBNAIL`: draw the document uploaded last as its own content,
    /// fitted inside a `side` square, and let it go.
    ///
    /// The decode is forecast from the header and held to
    /// [`MAX_THUMBNAIL_PEAK_BYTES`] before a pixel buffer exists, and decodes
    /// straight to the size the square needs, so a large photograph costs what
    /// its tile does. The source is held to what the viewer opens, so a file the
    /// viewer reads has a thumbnail unless only its decode is too dear.
    fn handle_thumbnail(&mut self, request: &[u8]) -> Result<Vec<u8>, IconRefusal> {
        let mut r = Reader::new(request);
        let (Ok(OP_THUMBNAIL), Ok(side)) = (r.u8(), r.u32()) else {
            return Err(IconRefusal::MalformedRequest);
        };
        if side == 0 || side > MAX_ICON_SIDE || !r.is_exhausted() {
            return Err(IconRefusal::MalformedRequest);
        }
        // Taken, so the file does not outlive the one picture it was sent for.
        let bytes = self
            .document
            .take()
            .filter(Document::is_complete)
            .ok_or(IconRefusal::MalformedRequest)?
            .into_bytes();
        // A sprite area is recognised by no signature and holds many
        // pictures, so it is not the one picture a thumbnail shows.
        let format = tairix_image::sniff(&bytes)
            .filter(|format| *format != ImageFormat::Sprite)
            .ok_or(IconRefusal::UnsupportedFormat)?;
        let (limits, fit) = (view_limits(), FitBox::new(side, side));
        let refused = |err: DecodeError| icon_decode_refusal(&err);
        let peak =
            tairix_image::decode_peak_bytes_as(format, &bytes, &limits, fit).map_err(refused)?;
        if peak > MAX_THUMBNAIL_PEAK_BYTES {
            return Err(IconRefusal::TooLarge);
        }
        let image =
            tairix_image::decode_fitted_as(format, &bytes, &limits, fit).map_err(refused)?;
        drop(bytes);
        let (rgba, placed) = letterbox(image.width(), image.height(), image.pixels(), side)?;
        Ok(fitted_reply(side, &rgba, placed))
    }
}

impl ImageRenderService {
    /// `OP_APPLICATION_SPRITE`: of the sprite area uploaded last, draw the
    /// sprite of the two names that suits a `side` square as a RISC OS
    /// application's icon ([`sprite_in_square`]), and let the area go.
    fn handle_application_sprite(&mut self, request: &[u8]) -> Result<Vec<u8>, IconRefusal> {
        let mut r = Reader::new(request);
        let (Ok(OP_APPLICATION_SPRITE), Ok(side)) = (r.u8(), r.u32()) else {
            return Err(IconRefusal::MalformedRequest);
        };
        let mut name = || {
            r.bytes(SpriteName::MAX_LEN)
                .ok()
                .and_then(SpriteName::from_bytes)
                .filter(|name| !name.as_bytes().is_empty())
                .ok_or(IconRefusal::MalformedRequest)
        };
        let (large, small) = (name()?, name()?);
        if side == 0 || side > MAX_ICON_SIDE || !r.is_exhausted() {
            return Err(IconRefusal::MalformedRequest);
        }
        // Taken, so the area does not outlive the one picture it was sent for.
        let bytes = self
            .document
            .take()
            .filter(Document::is_complete)
            .ok_or(IconRefusal::MalformedRequest)?
            .into_bytes();
        let found = |name: &SpriteName| {
            tairix_image::find_named(&bytes, name).map_err(|err| icon_decode_refusal(&err))
        };
        let (large, small) = (found(&large)?, found(&small)?);
        // Only a sprite within the bound is a candidate, so one past it gives
        // way to the other and no size is compared that could overflow.
        let fits = |sprite: &tairix_image::NamedSprite| {
            sprite.width() <= MAX_APPLICATION_SPRITE_SIDE
                && sprite.height() <= MAX_APPLICATION_SPRITE_SIDE
        };
        let chosen = match suited(side, large.filter(fits), small.filter(fits)) {
            Some(chosen) => chosen,
            None if large.is_some() || small.is_some() => return Err(IconRefusal::TooLarge),
            None => return Err(IconRefusal::UnsupportedFormat),
        };
        let image = tairix_image::decode_named(&bytes, &chosen, &application_sprite_limits())
            .map_err(|err| icon_decode_refusal(&err))?;
        drop(bytes);
        let (rgba, placed) = sprite_in_square(&image, chosen.pixel_aspect(), side)?;
        Ok(fitted_reply(side, &rgba, placed))
    }
}

/// The bounds an application's sprite is decoded within.
const fn application_sprite_limits() -> DecodeLimits {
    DecodeLimits::new(
        MAX_APPLICATION_SPRITE_SIDE,
        MAX_APPLICATION_SPRITE_SIDE,
        MAX_APPLICATION_SPRITE_SIDE as u64 * MAX_APPLICATION_SPRITE_SIDE as u64,
        0,
    )
}

/// Encode a fitted picture: `rgba`, a `side` square, with where in it the
/// picture was `placed`.
fn fitted_reply(side: u32, rgba: &[u8], placed: Placed) -> Vec<u8> {
    let mut w = Writer::with_capacity(1 + 4 * 5 + rgba.len());
    w.u8(REPLY_FITTED);
    w.u32(side);
    for at in [placed.left, placed.top, placed.width, placed.height] {
        w.u32(at);
    }
    w.bytes(rgba);
    w.finish()
}

/// `OP_BOOT_SPRITES`: the sprite files the `!Boot` the request carries loads
/// (`tairix_icon::riscos::boot_sprite_files`), each a path inside the
/// application.
fn handle_boot_sprites(request: &[u8]) -> Result<Vec<u8>, IconRefusal> {
    let mut r = Reader::new(request);
    let (Ok(OP_BOOT_SPRITES), Ok(boot)) = (r.u8(), r.bytes(tairix_icon::riscos::MAX_BOOT_BYTES))
    else {
        return Err(IconRefusal::MalformedRequest);
    };
    if !r.is_exhausted() {
        return Err(IconRefusal::MalformedRequest);
    }
    let files = tairix_icon::riscos::boot_sprite_files(boot);
    let mut w = Writer::new();
    w.u8(REPLY_SPRITE_FILES);
    w.u8(u8::try_from(files.len()).map_err(|_| IconRefusal::Unrenderable)?);
    for file in &files {
        w.bytes(file.as_bytes());
    }
    Ok(w.finish())
}

/// `OP_BOOT_CLAIMS`: what the `!Boot` the request carries claims
/// (`tairix_icon::riscos::boot_claims`).
fn handle_boot_claims(request: &[u8]) -> Result<Vec<u8>, IconRefusal> {
    let mut r = Reader::new(request);
    let (Ok(OP_BOOT_CLAIMS), Ok(boot)) = (r.u8(), r.bytes(tairix_icon::riscos::MAX_BOOT_BYTES))
    else {
        return Err(IconRefusal::MalformedRequest);
    };
    if !r.is_exhausted() {
        return Err(IconRefusal::MalformedRequest);
    }
    let claims = tairix_icon::riscos::boot_claims(boot).map_err(|_| IconRefusal::Unrenderable)?;
    let mut w = Writer::new();
    w.u8(REPLY_BOOT_CLAIMS);
    w.u8(u8::from(claims.resource));
    w.u8(u8::try_from(claims.filetypes.len()).map_err(|_| IconRefusal::Unrenderable)?);
    for &filetype in &claims.filetypes {
        w.u16(filetype.get());
    }
    Ok(w.finish())
}

/// Of a sprite found by its large name and one by its small, the one that
/// suits a `side` square: the small where it is the smaller and `side` is
/// nearer its size than the large's by ratio, else the large, else whichever
/// there is.
fn suited(
    side: u32,
    large: Option<tairix_image::NamedSprite>,
    small: Option<tairix_image::NamedSprite>,
) -> Option<tairix_image::NamedSprite> {
    match (large, small) {
        (Some(large), Some(small)) => {
            let (large_size, small_size) = (natural_size(&large), natural_size(&small));
            let nearer_small =
                u64::from(side) * u64::from(side) < large_size.saturating_mul(small_size);
            Some(if small_size < large_size && nearer_small {
                small
            } else {
                large
            })
        }
        (one, None) | (None, one) => one,
    }
}

/// How large `sprite` is drawn on a desktop, in its own finest pixels: its
/// longer side once each pixel is given its shape.
fn natural_size(sprite: &tairix_image::NamedSprite) -> u64 {
    let (across, down) = sprite.pixel_aspect();
    (u64::from(sprite.width()) * u64::from(across))
        .max(u64::from(sprite.height()) * u64::from(down))
}

/// Draw the RISC OS sprite `image`, whose pixels have the shape `aspect`,
/// inside a `side` square as an application's icon: the transparent margin
/// around the drawing trimmed, each pixel given its shape, the drawing grown
/// to the square by whole pixels before it is smoothed down to it, so its
/// pixels stay crisp, and centred on transparent padding. Refused where the
/// sprite draws nothing.
fn sprite_in_square(
    image: &RasterImage,
    (across, down): (u32, u32),
    side: u32,
) -> Result<(Vec<u8>, Placed), IconRefusal> {
    let drawn = drawn_bounds(image).ok_or(IconRefusal::MalformedImage)?;
    let fit = fit_within(
        drawn.width.saturating_mul(across),
        drawn.height.saturating_mul(down),
        side,
    )
    .ok_or(IconRefusal::MalformedImage)?;
    let (grow_x, grow_y) = (fit.0.div_ceil(drawn.width), fit.1.div_ceil(drawn.height));
    let (grown_w, grown_h) = (drawn.width * grow_x, drawn.height * grow_y);
    let row_bytes = pixel_buffer_len(grown_w, 1);
    let band_bytes = pixel_buffer_len(grown_w, grow_y);
    let mut grown = tairix_util::fallible::filled(pixel_buffer_len(grown_w, grown_h), 0u8)
        .ok_or(IconRefusal::Unrenderable)?;
    let first_byte = pixel_offset(drawn.left, 0, 1).ok_or(IconRefusal::Unrenderable)?;
    let columns = first_byte..first_byte.saturating_add(pixel_buffer_len(drawn.width, 1));
    let lines = image
        .pixels()
        .chunks_exact(pixel_buffer_len(image.width(), 1))
        .skip(usize::try_from(drawn.top).map_err(|_| IconRefusal::Unrenderable)?);
    for (band, line) in grown.chunks_exact_mut(band_bytes).zip(lines) {
        let line = line.get(columns.clone()).ok_or(IconRefusal::Unrenderable)?;
        let (first, rest) = band.split_at_mut(row_bytes);
        let repeated = line
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|pixel| core::iter::repeat_n(pixel, grow_x as usize));
        for (out, pixel) in first.as_chunks_mut::<4>().0.iter_mut().zip(repeated) {
            *out = *pixel;
        }
        for copy in rest.chunks_exact_mut(row_bytes) {
            copy.copy_from_slice(first);
        }
    }
    place_in_square(grown_w, grown_h, &grown, side, fit)
}

/// The rectangle of `image` holding every pixel with any coverage, or `None`
/// where none has any.
fn drawn_bounds(image: &RasterImage) -> Option<Placed> {
    let mut bounds: Option<(u32, u32, u32, u32)> = None;
    let rows = image
        .pixels()
        .chunks_exact(pixel_buffer_len(image.width(), 1).max(1));
    for (y, row) in (0u32..).zip(rows) {
        let mut covered = (0u32..)
            .zip(row.as_chunks::<4>().0)
            .filter(|(_, p)| p[3] != 0);
        let Some((first, _)) = covered.next() else {
            continue;
        };
        let last = covered.last().map_or(first, |(x, _)| x);
        let (left, top, right, _) = bounds.unwrap_or((first, y, last, y));
        bounds = Some((left.min(first), top, right.max(last), y));
    }
    bounds.map(|(left, top, right, bottom)| Placed {
        left,
        top,
        width: right - left + 1,
        height: bottom - top + 1,
    })
}

/// Encode a "this document needs glyphs I have not been given" reply.
fn encode_fonts_needed(wants: &FontWants) -> Vec<u8> {
    let mut w = Writer::new();
    w.u8(REPLY_FONTS_NEEDED);
    wants.encode(&mut w);
    w.finish()
}

/// What a decode that may have needed glyphs came to.
enum Rasterised {
    /// The finished pixels.
    Pixels(Vec<u8>),
    /// The glyph geometry the host must supply before this can be drawn.
    FontsNeeded(FontWants),
}

/// Sniff `icon`'s format and rasterise it to a `side`×`side` straight-alpha
/// RGBA8 buffer of exactly `side * side * 4` bytes.
fn rasterise(side: u32, icon: &[u8], fonts: &FontTable) -> Result<Rasterised, IconRefusal> {
    if tairix_image::sniff(icon) == Some(ImageFormat::Png) {
        return rasterise_png(side, icon).map(Rasterised::Pixels);
    }
    let mut provider = TableFonts::new(fonts);
    let decoded = tairix_svg::decode(icon, tairix_svg::Viewport::Square, &mut provider);
    let wants = provider.into_wants();
    // A decode that had to record anything drew placeholder geometry, so
    // its picture is discarded whole and asked for again once the host has
    // supplied what it wanted.
    if !wants.is_empty() {
        return Ok(Rasterised::FontsNeeded(wants));
    }
    match decoded {
        Ok(image) => rasterise_svg(side, &image).map(Rasterised::Pixels),
        Err(err) if unrecognised_svg(err) => Err(IconRefusal::UnsupportedFormat),
        Err(_) => Err(IconRefusal::MalformedImage),
    }
}

/// Whether `err` means the bytes are not an SVG document *at all*, rather
/// than an SVG document this decoder will not draw.
///
/// Not UTF-8, or no `<svg>` root, is the same "this is not a format we
/// recognise" verdict [`tairix_image::sniff`] gives a raster file, just
/// without a byte signature to check first. Every other [`SvgError`] means
/// the bytes *are* shaped like SVG but violate the supported subset, which
/// is a decode failure. Both callers that admit SVG take the verdict from
/// here, so neither can classify a file the other would not.
fn unrecognised_svg(err: SvgError) -> bool {
    matches!(err, SvgError::NotUtf8 | SvgError::MissingRoot)
}

/// Rasterise a decoded SVG icon directly onto a `side`×`side` surface and
/// un-premultiply it back to the straight-alpha wire form.
fn rasterise_svg(side: u32, image: &SvgImage) -> Result<Vec<u8>, IconRefusal> {
    let icon = VectorIcon::from_svg(image);
    let surface = icon.rasterise(side).ok_or(IconRefusal::Unrenderable)?;
    let mut out = fallible::zeroed(surface.pixels().len().saturating_mul(4))
        .ok_or(IconRefusal::Unrenderable)?;
    write_straight_alpha(&surface, &mut out)
        .then_some(out)
        .ok_or(IconRefusal::Unrenderable)
}

/// Un-premultiply every pixel of a rendered [`Surface`] into `out`, which
/// must hold exactly the surface's own pixels: the buffer it is sent in.
fn write_straight_alpha(surface: &Surface, out: &mut [u8]) -> bool {
    let (quads, tail) = out.as_chunks_mut::<4>();
    if !tail.is_empty() || quads.len() != surface.pixels().len() {
        return false;
    }
    tairix_raster::unpremultiply_span(surface.pixels(), quads);
    true
}

/// Decode a PNG icon (bounded by [`tairix_icon::MAX_ARTWORK_SIDE`] /
/// [`PNG_DECODE_MAX_PIXELS`], not by the requested `side`) and scale it to
/// `side`×`side`.
fn rasterise_png(side: u32, icon: &[u8]) -> Result<Vec<u8>, IconRefusal> {
    // Icon artwork is always PNG (`plans/ICONS.md`), never progressive
    // JPEG, so the progressive-coefficient-store bound is never consulted
    // here.
    let limits = DecodeLimits::new(MAX_ARTWORK_SIDE, MAX_ARTWORK_SIDE, PNG_DECODE_MAX_PIXELS, 0);
    let image = tairix_image::decode(icon, &limits).map_err(|err| match err {
        DecodeError::OutOfMemory => IconRefusal::Unrenderable,
        _ => IconRefusal::MalformedImage,
    })?;
    scale_to_square(image.width(), image.height(), image.pixels(), side)
}

/// Scale straight-alpha RGBA8 `src` (`src_w`×`src_h`) into a `side`×`side`
/// straight-alpha RGBA8 buffer of exactly `side * side * 4` bytes.
///
/// The source is fitted inside the square preserving its aspect ratio
/// ([`fit_within`]) and centred, leaving fully transparent padding on the
/// shorter axis; the fitted rectangle itself is produced by the crate's one
/// shared resampler ([`tairix_raster::resample()`]) rather than a private
/// scaling implementation, so a downscale blends (never nearest-neighbour)
/// exactly as the wallpaper path's resampling does.
fn scale_to_square(src_w: u32, src_h: u32, src: &[u8], side: u32) -> Result<Vec<u8>, IconRefusal> {
    let fit = fit_within(src_w, src_h, side).ok_or(IconRefusal::Unrenderable)?;
    place_in_square(src_w, src_h, src, side, fit).map(|(rgba, _)| rgba)
}

/// [`scale_to_square`], except that a picture smaller than the square is
/// drawn at its own size rather than blurred up to fill it: what a thumbnail
/// shows of a small file is the file.
fn letterbox(
    src_w: u32,
    src_h: u32,
    src: &[u8],
    side: u32,
) -> Result<(Vec<u8>, Placed), IconRefusal> {
    let (fit_w, fit_h) = fit_within(src_w, src_h, side).ok_or(IconRefusal::Unrenderable)?;
    let fit = if fit_w > src_w || fit_h > src_h {
        (src_w, src_h)
    } else {
        (fit_w, fit_h)
    };
    place_in_square(src_w, src_h, src, side, fit)
}

/// Where a picture was placed within its square.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct Placed {
    left: u32,
    top: u32,
    width: u32,
    height: u32,
}

/// Resample straight-alpha RGBA8 `src` (`src_w`×`src_h`) to `fit` and centre
/// it in a `side`×`side` buffer of transparent padding, answering where it
/// was placed.
fn place_in_square(
    src_w: u32,
    src_h: u32,
    src: &[u8],
    side: u32,
    (fit_w, fit_h): (u32, u32),
) -> Result<(Vec<u8>, Placed), IconRefusal> {
    let mut out = vec![0u8; pixel_buffer_len(side, side)];
    let x0 = (side - fit_w) / 2;
    let y0 = (side - fit_h) / 2;
    let image = Rgba8Image::new(src_w, src_h, src).map_err(|_| IconRefusal::Unrenderable)?;
    let fitted =
        resample(&image, image.whole(), fit_w, fit_h).map_err(|_| IconRefusal::Unrenderable)?;
    splice_rows(&fitted, fit_w, x0, side, y0, fit_h, &mut out);
    Ok((
        out,
        Placed {
            left: x0,
            top: y0,
            width: fit_w,
            height: fit_h,
        },
    ))
}

/// Byte offset of pixel `(x, y)` in a row-major RGBA8 buffer `width`
/// pixels wide, or `None` if the coordinate or the resulting offset would
/// not fit a `usize` — unreachable for any geometry this service bounds,
/// but checked rather than assumed. Shared by the icon and wallpaper paths.
fn pixel_offset(x: u32, y: u32, width: u32) -> Option<usize> {
    let row = u64::from(y).checked_mul(u64::from(width))?;
    let index = row.checked_add(u64::from(x))?;
    let byte_offset = index.checked_mul(4)?;
    usize::try_from(byte_offset).ok()
}

/// `width * height * 4`, saturating rather than overflowing. Shared by the
/// icon and wallpaper paths.
///
/// Every caller bounds `width`/`height` well below the point this could
/// matter (icon sides are capped at [`MAX_ICON_SIDE`], wallpaper
/// destinations at [`MAX_DESTINATION_WIDTH`]/[`MAX_DESTINATION_HEIGHT`]), so
/// saturation is unreachable in practice and only keeps the arithmetic
/// total.
fn pixel_buffer_len(width: u32, height: u32) -> usize {
    let count = u64::from(width).saturating_mul(u64::from(height));
    let bytes = count.saturating_mul(4);
    usize::try_from(bytes).unwrap_or(usize::MAX)
}

/// Copy `rows` rows of a `src_width`-wide straight-alpha RGBA8 buffer
/// `src` into `out` (a `dest_width`-wide RGBA8 buffer), placing row `r` of
/// `src` at output row `out_row_offset + r`, columns
/// `[x_offset, x_offset + src_width)`.
///
/// Every offset is bounds-checked before a slice is touched, so a
/// geometry this crate itself computed wrongly would silently skip the
/// out-of-range pixels rather than panic — the same fail-total posture
/// every pixel helper in this module keeps.
fn splice_rows(
    src: &[u8],
    src_width: u32,
    x_offset: u32,
    dest_width: u32,
    out_row_offset: u32,
    rows: u32,
    out: &mut [u8],
) {
    let row_bytes = pixel_buffer_len(src_width, 1);
    for row in 0..rows {
        let Some(src_start) = pixel_offset(0, row, src_width) else {
            continue;
        };
        let Some(src_row) = src.get(src_start..src_start + row_bytes) else {
            continue;
        };
        let Some(dst_start) = pixel_offset(x_offset, out_row_offset + row, dest_width) else {
            continue;
        };
        if let Some(slot) = out.get_mut(dst_start..dst_start + row_bytes) {
            slot.copy_from_slice(src_row);
        }
    }
}

/// Ask the sandboxed worker to decode `icon` (SVG or PNG bytes) and
/// rasterise it to a `side`×`side` straight-alpha RGBA8 image.
///
/// `side` and `icon.len()` are checked locally against
/// [`MAX_ICON_SIDE`]/[`tairix_icon::MAX_ARTWORK_BYTES`] before anything is
/// sent, so an out-of-bounds request never round-trips through the sandbox
/// just to be refused. The reply is never trusted as-is: the tag, the echoed
/// side, and the exact pixel length are all validated before the bytes are
/// returned, so a compromised worker can lie about its geometry, never
/// hand the caller a buffer of the wrong size.
///
/// # Errors
///
/// [`IconRasterFailure`]: the sandbox failed, the worker refused the
/// request (bad shape, an unrecognised format, a decode failure, or a
/// decode that could not be rasterised at `side`), or the reply could not
/// be believed.
pub fn rasterise_icon<L: Launcher, S: tairix_log::Sink>(
    sandbox: &mut ParserSandbox<L, S>,
    side: u32,
    icon: &[u8],
    fonts: &mut dyn FontProvider,
) -> Result<Vec<u8>, IconRasterFailure> {
    if side == 0 || side > MAX_ICON_SIDE || icon.len() > MAX_ARTWORK_BYTES {
        return Err(IconRasterFailure::Refused(IconRefusal::MalformedRequest));
    }
    let mut w = Writer::refusable();
    w.u8(OP_RASTERISE);
    w.u32(side);
    w.bytes(icon);
    let request = w.finish().ok_or(IconRasterFailure::NoMemory)?;
    sandbox.ask(|sandbox| {
        let reply =
            request_supplying_fonts(sandbox, &request, fonts).map_err(|failure| match failure {
                SuppliedFailure::Sandbox(inner) => IconRasterFailure::Sandbox(inner),
                SuppliedFailure::ReplyMalformed => IconRasterFailure::ReplyMalformed,
                SuppliedFailure::FontsUnavailable => IconRasterFailure::FontsUnavailable,
                SuppliedFailure::NoMemory => IconRasterFailure::NoMemory,
            })?;
        decode_icon_reply(reply, side)
    })
}

/// Draw the document already uploaded to the worker as its own content, read
/// as the format its signature names, fitted inside a `side`-pixel square of
/// straight-alpha RGBA8 and centred on it.
///
/// The worker lets the document go once it is drawn, so each thumbnail
/// uploads its own.
///
/// # Errors
///
/// [`IconRasterFailure`]: the sandbox failed, the worker refused (no document,
/// an unrecognised or damaged picture, one too dear to decode), or the reply
/// could not be believed.
pub fn render_thumbnail<L: Launcher, S: tairix_log::Sink>(
    sandbox: &mut ParserSandbox<L, S>,
    side: u32,
) -> Result<tairix_icon::Fitted, IconRasterFailure> {
    if side == 0 || side > MAX_ICON_SIDE {
        return Err(IconRasterFailure::Refused(IconRefusal::MalformedRequest));
    }
    let mut w = Writer::refusable();
    w.u8(OP_THUMBNAIL);
    w.u32(side);
    let request = w.finish().ok_or(IconRasterFailure::NoMemory)?;
    sandbox.ask(|sandbox| {
        let reply = sandbox
            .request(&request)
            .map_err(IconRasterFailure::Sandbox)?;
        decode_fitted_reply(reply, side)
    })
}

/// Stream the sprite area `document` to the worker and draw the sprite of
/// `names` that suits a `side` square as a RISC OS application's icon: the
/// whole of what an application's picture costs a program, so every program
/// that draws one draws it the same way.
///
/// # Errors
///
/// [`ThumbnailFailure`]: the upload or the render failed, the area holding
/// neither name included.
pub fn application_sprite<L: Launcher, S: tairix_log::Sink>(
    sandbox: &mut ParserSandbox<L, S>,
    side: u32,
    names: &tairix_icon::SpriteNames,
    document: &mut dyn tairix_icon::ArtworkDocument,
) -> Result<tairix_icon::Fitted, ThumbnailFailure> {
    if side == 0 || side > MAX_ICON_SIDE {
        return Err(ThumbnailFailure::Render(IconRasterFailure::Refused(
            IconRefusal::MalformedRequest,
        )));
    }
    let length = usize::try_from(document.stamp().size).map_err(|_| {
        ThumbnailFailure::Upload(UploadFailure::Document(DocumentFailure::Refused(
            DocumentRefusal::TooLarge,
        )))
    })?;
    upload_document(sandbox, length, |offset, into| {
        document.read_at(offset, into).ok_or(())
    })
    .map_err(ThumbnailFailure::Upload)?;
    let mut w = Writer::refusable();
    w.u8(OP_APPLICATION_SPRITE);
    w.u32(side);
    w.bytes(names.large());
    w.bytes(names.small());
    let request = w
        .finish()
        .ok_or(ThumbnailFailure::Render(IconRasterFailure::NoMemory))?;
    sandbox
        .ask(|sandbox| {
            let reply = sandbox
                .request(&request)
                .map_err(IconRasterFailure::Sandbox)?;
            decode_fitted_reply(reply, side)
        })
        .map_err(ThumbnailFailure::Render)
}

/// The sprite files `boot`, a RISC OS application's `!Boot`, loads, read in
/// the worker: the file is untrusted text, so it is scanned nowhere else.
/// Each path answered is believed only as a path inside the application
/// (`tairix_icon::riscos::is_application_path`), no more of them than the
/// scan ever names.
///
/// # Errors
///
/// [`IconRasterFailure`]: a boot file past the scan's bound is refused before
/// anything is sent, and a reply naming a file outside the application, or
/// more than the scan names, is not believed.
pub fn boot_sprite_files<L: Launcher, S: tairix_log::Sink>(
    sandbox: &mut ParserSandbox<L, S>,
    boot: &[u8],
) -> Result<Vec<String>, IconRasterFailure> {
    if boot.len() > tairix_icon::riscos::MAX_BOOT_BYTES {
        return Err(IconRasterFailure::Refused(IconRefusal::MalformedRequest));
    }
    let mut w = Writer::refusable();
    w.u8(OP_BOOT_SPRITES);
    w.bytes(boot);
    let request = w.finish().ok_or(IconRasterFailure::NoMemory)?;
    sandbox.ask(|sandbox| {
        let reply = sandbox
            .request(&request)
            .map_err(IconRasterFailure::Sandbox)?;
        decode_sprite_files_reply(&reply)
    })
}

/// What `boot`, a RISC OS application's `!Boot`, claims, read in the worker:
/// the file is untrusted text, so it is scanned nowhere else. An answer is
/// believed only within what the scan ever answers: a filetype a RISC OS
/// filetype can be, each once, no more of them than [`MAX_CLAIMS`] holds.
///
/// [`MAX_CLAIMS`]: tairix_icon::riscos::MAX_CLAIMS
///
/// # Errors
///
/// [`IconRasterFailure`]: a boot file past the scan's bound is refused before
/// anything is sent, and a reply the scan could not have given is not
/// believed.
pub fn boot_claims<L: Launcher, S: tairix_log::Sink>(
    sandbox: &mut ParserSandbox<L, S>,
    boot: &[u8],
) -> Result<tairix_icon::riscos::BootClaims, IconRasterFailure> {
    if boot.len() > tairix_icon::riscos::MAX_BOOT_BYTES {
        return Err(IconRasterFailure::Refused(IconRefusal::MalformedRequest));
    }
    let mut w = Writer::refusable();
    w.u8(OP_BOOT_CLAIMS);
    w.bytes(boot);
    let request = w.finish().ok_or(IconRasterFailure::NoMemory)?;
    sandbox.ask(|sandbox| {
        let reply = sandbox
            .request(&request)
            .map_err(IconRasterFailure::Sandbox)?;
        decode_boot_claims_reply(&reply)
    })
}

/// What an `OP_BOOT_CLAIMS` reply says.
fn decode_boot_claims_reply(
    reply: &[u8],
) -> Result<tairix_icon::riscos::BootClaims, IconRasterFailure> {
    let malformed = |_| IconRasterFailure::ReplyMalformed;
    let mut r = Reader::new(reply);
    match r.u8().map_err(malformed)? {
        REPLY_BOOT_CLAIMS => {}
        REPLY_ERROR => return Err(refusal_in(&mut r)),
        _ => return Err(IconRasterFailure::ReplyMalformed),
    }
    let resource = match r.u8().map_err(malformed)? {
        0 => false,
        1 => true,
        _ => return Err(IconRasterFailure::ReplyMalformed),
    };
    let count = usize::from(r.u8().map_err(malformed)?);
    if count > tairix_icon::riscos::MAX_CLAIMS {
        return Err(IconRasterFailure::ReplyMalformed);
    }
    let mut filetypes = Vec::new();
    if !fallible::reserve(&mut filetypes, count) {
        return Err(IconRasterFailure::NoMemory);
    }
    for _ in 0..count {
        let filetype = tairix_abi::fs::Filetype::new(r.u16().map_err(malformed)?)
            .filter(|filetype| !filetypes.contains(filetype))
            .ok_or(IconRasterFailure::ReplyMalformed)?;
        filetypes.push(filetype);
    }
    if !r.is_exhausted() {
        return Err(IconRasterFailure::ReplyMalformed);
    }
    Ok(tairix_icon::riscos::BootClaims {
        filetypes,
        resource,
    })
}

/// The paths an `OP_BOOT_SPRITES` reply names, each inside an application.
fn decode_sprite_files_reply(reply: &[u8]) -> Result<Vec<String>, IconRasterFailure> {
    let malformed = |_| IconRasterFailure::ReplyMalformed;
    let mut r = Reader::new(reply);
    match r.u8().map_err(malformed)? {
        REPLY_SPRITE_FILES => {}
        REPLY_ERROR => return Err(refusal_in(&mut r)),
        _ => return Err(IconRasterFailure::ReplyMalformed),
    }
    let count = usize::from(r.u8().map_err(malformed)?);
    if count > tairix_icon::riscos::MAX_SPRITE_FILES {
        return Err(IconRasterFailure::ReplyMalformed);
    }
    let longest = tairix_icon::riscos::MAX_DEPTH * (tairix_abi::fs::FS_NAME_MAX + 1);
    let mut files = Vec::new();
    if !fallible::reserve(&mut files, count) {
        return Err(IconRasterFailure::NoMemory);
    }
    for _ in 0..count {
        let path = core::str::from_utf8(r.bytes(longest).map_err(malformed)?)
            .ok()
            .filter(|path| tairix_icon::riscos::is_application_path(path))
            .ok_or(IconRasterFailure::ReplyMalformed)?;
        files.push(fallible::concatenated(&[path]).ok_or(IconRasterFailure::NoMemory)?);
    }
    if !r.is_exhausted() {
        return Err(IconRasterFailure::ReplyMalformed);
    }
    Ok(files)
}

/// Why a picture file could not be drawn as its own content.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ThumbnailFailure {
    /// Streaming the file to the worker failed.
    Upload(UploadFailure<()>),
    /// The worker would not draw it.
    Render(IconRasterFailure),
}

/// The revision of the pixels [`thumbnail`] draws, raised whenever a decoder
/// or the fitting changes them, so a store keeping thumbnails across runs
/// forgets every picture an earlier revision drew.
pub const THUMBNAIL_REVISION: u32 = 1;

/// Stream `document` to the worker and draw it as its own content at `side`
/// pixels: the whole of what a thumbnail costs a program, so every program
/// that draws one draws it the same way.
///
/// # Errors
///
/// [`ThumbnailFailure`]: the upload or the render failed.
pub fn thumbnail<L: Launcher, S: tairix_log::Sink>(
    sandbox: &mut ParserSandbox<L, S>,
    side: u32,
    document: &mut dyn tairix_icon::ArtworkDocument,
) -> Result<tairix_icon::Fitted, ThumbnailFailure> {
    let length = usize::try_from(document.stamp().size).map_err(|_| {
        ThumbnailFailure::Upload(UploadFailure::Document(DocumentFailure::Refused(
            DocumentRefusal::TooLarge,
        )))
    })?;
    upload_document(sandbox, length, |offset, into| {
        document.read_at(offset, into).ok_or(())
    })
    .map_err(ThumbnailFailure::Upload)?;
    render_thumbnail(sandbox, side).map_err(ThumbnailFailure::Render)
}

/// Send `payload` to the worker, supplying glyph geometry once if the
/// worker answers that it needs some, and return the final reply.
///
/// **Exactly two rounds at most.** A worker that reports what it wants has
/// already walked the whole document against placeholder geometry, so the
/// report is complete: supplying it and asking again answers everything the
/// first round asked for. A second report therefore means the caller's own
/// font seam could not furnish a face, which is a refusal rather than a
/// reason to ask again.
fn request_supplying_fonts<L: Launcher, S: tairix_log::Sink>(
    sandbox: &mut ParserSandbox<L, S>,
    payload: &[u8],
    fonts: &mut dyn FontProvider,
) -> Result<Vec<u8>, SuppliedFailure> {
    let reply = sandbox.request(payload).map_err(SuppliedFailure::Sandbox)?;
    let Some(wants) = fonts_needed(&reply)? else {
        return Ok(reply);
    };
    let supply = {
        let table = gather_fonts(wants, fonts)?;
        let mut w = Writer::refusable();
        w.u8(OP_FONTS_SUPPLY);
        table.encode(&mut w);
        w.finish().ok_or(SuppliedFailure::NoMemory)?
    };
    let stored = sandbox.request(&supply).map_err(SuppliedFailure::Sandbox)?;
    if stored.first().copied() != Some(REPLY_FONTS_STORED) || stored.len() != 1 {
        return Err(SuppliedFailure::ReplyMalformed);
    }
    let second = sandbox.request(payload).map_err(SuppliedFailure::Sandbox)?;
    if fonts_needed(&second)?.is_some() {
        return Err(SuppliedFailure::FontsUnavailable);
    }
    Ok(second)
}

/// How a request that may have needed glyphs failed, before it is turned
/// into whichever typed failure the calling op reports.
#[derive(Copy, Clone)]
enum SuppliedFailure {
    Sandbox(SandboxError),
    ReplyMalformed,
    FontsUnavailable,
    NoMemory,
}

/// The wants a reply reports, or `None` when it is an ordinary reply.
fn fonts_needed(reply: &[u8]) -> Result<Option<FontWants>, SuppliedFailure> {
    let mut r = Reader::new(reply);
    if r.u8() != Ok(REPLY_FONTS_NEEDED) {
        return Ok(None);
    }
    let wants = FontWants::decode(&mut r).map_err(|fault| match fault {
        FontsFault::Malformed => SuppliedFailure::ReplyMalformed,
        FontsFault::NoMemory => SuppliedFailure::NoMemory,
    })?;
    if !r.is_exhausted() || wants.is_empty() {
        return Err(SuppliedFailure::ReplyMalformed);
    }
    Ok(Some(wants))
}

/// Resolve every face the worker asked for through the caller's own font
/// seam, building the table to send back.
///
/// A face or glyph that cannot be furnished refuses the whole table: one
/// missing part of what was asked for would only produce a second identical
/// report, so the refusal is taken here.
fn gather_fonts(
    wants: FontWants,
    fonts: &mut dyn FontProvider,
) -> Result<FontTable, SuppliedFailure> {
    let unavailable = SuppliedFailure::FontsUnavailable;
    let mut table = FontTable::new();
    for FaceWant { face, scalars } in wants.faces {
        let request = FaceRequest {
            family: &face.family,
            weight: face.weight,
            style: crate::svgfonts::style_of_wire(face.style).ok_or(unavailable)?,
            stretch: face.stretch,
        };
        let metrics = fonts.select(&request).map_err(|_| unavailable)?;
        let mut outlines = Vec::new();
        if !fallible::reserve(&mut outlines, scalars.len()) {
            return Err(SuppliedFailure::NoMemory);
        }
        fonts
            .outlines(metrics.id, &scalars, &mut outlines)
            .map_err(|_| unavailable)?;
        if outlines.len() != scalars.len() {
            return Err(unavailable);
        }
        table
            .push(face, metrics, scalars, outlines)
            .map_err(|fault| match fault {
                FontsFault::Malformed => unavailable,
                FontsFault::NoMemory => SuppliedFailure::NoMemory,
            })?;
    }
    Ok(table)
}

/// Decode and validate the worker's icon reply fail-closed.
fn decode_icon_reply(reply: Vec<u8>, side: u32) -> Result<Vec<u8>, IconRasterFailure> {
    let mut r = Reader::new(&reply);
    let tag = r.u8().map_err(|_| IconRasterFailure::ReplyMalformed)?;
    match tag {
        REPLY_PIXELS => {
            let echoed_side = r.u32().map_err(|_| IconRasterFailure::ReplyMalformed)?;
            if echoed_side != side {
                return Err(IconRasterFailure::ReplyMalformed);
            }
            let expected_len = pixel_buffer_len(side, side);
            let pixels = r
                .bytes(expected_len)
                .map_err(|_| IconRasterFailure::ReplyMalformed)?;
            if pixels.len() != expected_len || !r.is_exhausted() {
                return Err(IconRasterFailure::ReplyMalformed);
            }
            Ok(trailing(reply, expected_len))
        }
        REPLY_ERROR => Err(refusal_in(&mut r)),
        _ => Err(IconRasterFailure::ReplyMalformed),
    }
}

/// The last `len` bytes of `reply`, kept in its own buffer: a reply's pixels
/// close it, so moving them to its front costs no second picture's memory.
fn trailing(mut reply: Vec<u8>, len: usize) -> Vec<u8> {
    reply.drain(..reply.len() - len);
    reply
}

/// The refusal the rest of an error reply names, or a malformed reply.
fn refusal_in(r: &mut Reader<'_>) -> IconRasterFailure {
    match r.u8() {
        Ok(code) if r.is_exhausted() => IconRefusal::from_wire(code).map_or(
            IconRasterFailure::ReplyMalformed,
            IconRasterFailure::Refused,
        ),
        _ => IconRasterFailure::ReplyMalformed,
    }
}

/// Decode and validate the worker's thumbnail reply fail-closed: the square
/// asked for, and a placement that is non-empty and lies inside it.
fn decode_fitted_reply(
    reply: Vec<u8>,
    side: u32,
) -> Result<tairix_icon::Fitted, IconRasterFailure> {
    let malformed = |_| IconRasterFailure::ReplyMalformed;
    let mut r = Reader::new(&reply);
    match r.u8().map_err(malformed)? {
        REPLY_FITTED => {}
        REPLY_ERROR => return Err(refusal_in(&mut r)),
        _ => return Err(IconRasterFailure::ReplyMalformed),
    }
    if r.u32().map_err(malformed)? != side {
        return Err(IconRasterFailure::ReplyMalformed);
    }
    let (left, top, width, height) = (
        r.u32().map_err(malformed)?,
        r.u32().map_err(malformed)?,
        r.u32().map_err(malformed)?,
        r.u32().map_err(malformed)?,
    );
    let within =
        |at: u32, extent: u32| extent > 0 && at.checked_add(extent).is_some_and(|end| end <= side);
    if !within(left, width) || !within(top, height) {
        return Err(IconRasterFailure::ReplyMalformed);
    }
    let expected = pixel_buffer_len(side, side);
    let pixels = r.bytes(expected).map_err(malformed)?;
    if pixels.len() != expected || !r.is_exhausted() {
        return Err(IconRasterFailure::ReplyMalformed);
    }
    let (Ok(x), Ok(y)) = (i32::try_from(left), i32::try_from(top)) else {
        return Err(IconRasterFailure::ReplyMalformed);
    };
    Ok(tairix_icon::Fitted {
        pixels: trailing(reply, expected),
        bounds: tairix_geometry::Rect::new(x, y, width, height),
    })
}

// ---------------------------------------------------------------------
// Wallpaper placement
// ---------------------------------------------------------------------

/// Largest width, in pixels, any destination this service draws may have.
///
/// One bound for every consumer, because they all ask the same thing of it:
/// the largest surface the compositor can be handed. A wallpaper models a
/// screen and a viewer's picture area sits inside a window on one, so a
/// second copy of this figure under another name would be the duplication
/// the charter forbids.
///
/// A fixed security bound, not a growable capacity, paired with
/// [`MAX_DESTINATION_HEIGHT`]: 3840×2160 (4K) is comfortably above every
/// display TAIRiX's Tier-1 targets drive today, and the resulting 33 MiB
/// straight-alpha buffer is already a large reservation for the 1 GiB
/// machine the operating-conditions floor demands — a screen larger than
/// this is served letterboxed/cropped by the desktop rather than by
/// raising this bound.
pub const MAX_DESTINATION_WIDTH: u32 = 3840;

/// Largest height, in pixels, any destination this service draws may have.
/// See [`MAX_DESTINATION_WIDTH`].
pub const MAX_DESTINATION_HEIGHT: u32 = 2160;

/// Largest destination pixel count
/// (`MAX_DESTINATION_WIDTH * MAX_DESTINATION_HEIGHT`).
///
/// A fixed security bound, and the figure a decode budget is expressed
/// against: the two axes are what a request is checked against, because
/// bounding them individually is what keeps a single destination row from
/// exceeding [`crate::proto::MAX_FRAME`], which is what lets a band reply
/// carry whole rows at all.
pub const MAX_DESTINATION_PIXELS: u64 =
    (MAX_DESTINATION_WIDTH as u64) * (MAX_DESTINATION_HEIGHT as u64);

/// Largest total decoded source pixel count a wallpaper prepare may hold.
///
/// A fixed security bound, not a growable capacity: four times
/// [`MAX_DESTINATION_PIXELS`], because a reduced-scale decode offers only
/// halvings of the source. The scale a wallpaper prepare asks for is the
/// smallest whose output still covers the destination, so on each
/// axis it may overshoot by just under a factor of two — the next scale
/// down would have fallen short of the destination — and a decode that
/// genuinely covers the destination can therefore need close to four times
/// the destination's pixel count. Admitting that is the point of the
/// factor: a user-picked master just short of double the 4K destination on
/// each axis is covered only by its full scale, and a ceiling at
/// [`MAX_DESTINATION_PIXELS`] would serve it visibly soft.
///
/// A source whose covering scale exceeds this is served from the largest
/// scale that fits (`tairix_image::decode_fitted`), trading a little
/// sharpness for memory; one that exceeds it even at the smallest scale the
/// format offers is refused outright.
pub const MAX_WALLPAPER_DECODE_PIXELS: u64 = MAX_DESTINATION_PIXELS.saturating_mul(4);

/// Largest size, in bytes, a wallpaper decode's progressive JPEG
/// coefficient store may occupy.
///
/// A fixed security bound, not a growable capacity: a progressive scan
/// (ITU-T T.81 Annex G) must buffer every coefficient of every component of
/// the frame **at its natural size** before it can produce a single pixel,
/// and asking for a reduced scale shrinks the output without shrinking that
/// store at all. This admits the store of a 4:2:0 source as large as the
/// largest this service decodes.
pub const MAX_WALLPAPER_PROGRESSIVE_COEFFICIENT_BYTES: u64 =
    MAX_WALLPAPER_DECODE_PIXELS.saturating_mul(PROGRESSIVE_420_BYTES_PER_PIXEL);

/// Per-axis ceiling `DecodeLimits` is given alongside
/// [`MAX_WALLPAPER_DECODE_PIXELS`], which format decoders require because a
/// declared width or height is weighed before the pixel count is even
/// computed.
///
/// A fixed security bound, deliberately far above any real wallpaper: a
/// JPEG frame dimension cannot exceed `0xFFFF` at all (ITU-T T.81 §B.2.2),
/// and no image whose single axis runs to millions of pixels is a
/// wallpaper. The pixel-count bound is the one that binds in practice.
const MAX_WALLPAPER_DECODE_SIDE: u32 = MAX_DESTINATION_WIDTH.saturating_mul(MAX_DESTINATION_HEIGHT);

/// Wallpaper request opcodes.
const OP_WALLPAPER_PREPARE: u8 = 2;
const OP_WALLPAPER_BAND: u8 = 3;
const OP_WALLPAPER_RELEASE: u8 = 4;
const OP_WALLPAPER_PLAN: u8 = 18;

/// Wallpaper success reply tags.
const REPLY_WALLPAPER_PREPARED: u8 = 2;
const REPLY_WALLPAPER_BAND: u8 = 3;
const REPLY_WALLPAPER_RELEASED: u8 = 4;
const REPLY_WALLPAPER_PLANNED: u8 = 18;

/// Wallpaper refusal wire codes.
const REFUSAL_WALLPAPER_MALFORMED_REQUEST: u8 = 1;
const REFUSAL_WALLPAPER_UNSUPPORTED_FORMAT: u8 = 2;
const REFUSAL_WALLPAPER_MALFORMED_IMAGE: u8 = 3;
const REFUSAL_WALLPAPER_NO_PREPARED_SOURCE: u8 = 4;
const REFUSAL_WALLPAPER_BAND_OUT_OF_RANGE: u8 = 5;
const REFUSAL_WALLPAPER_UNRENDERABLE: u8 = 6;
const REFUSAL_WALLPAPER_NO_SOURCE: u8 = 7;
const REFUSAL_WALLPAPER_OUT_OF_MEMORY: u8 = 8;

/// Why the service refused a wallpaper request, carried typed over the
/// wire — the wallpaper counterpart of [`IconRefusal`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum WallpaperRefusal {
    /// The request payload violated its grammar: an unknown opcode, a
    /// zero or over-[`MAX_DESTINATION_WIDTH`]/[`MAX_DESTINATION_HEIGHT`]
    /// destination, an unrecognised fit byte, an over-
    /// [`tairix_wallpaper::MAX_WALLPAPER_BYTES`] source, or trailing bytes.
    MalformedRequest,
    /// The image bytes are not a format this service's decoder recognises.
    UnsupportedFormat,
    /// The bytes are the recognised format but failed to decode, or could
    /// not be decoded within [`MAX_WALLPAPER_DECODE_PIXELS`] even at the
    /// smallest scale the format offers.
    MalformedImage,
    /// An `OP_WALLPAPER_BAND` request arrived with no source held: no
    /// `OP_WALLPAPER_PREPARE` has succeeded yet, or `OP_WALLPAPER_RELEASE`
    /// dropped the one that had.
    NoPreparedSource,
    /// An `OP_WALLPAPER_PREPARE` request arrived with no complete document
    /// uploaded to place.
    NoSource,
    /// An `OP_WALLPAPER_BAND` request named an empty range, or one
    /// reaching past the prepared destination's height.
    BandOutOfRange,
    /// The prepared source or placement could not be drawn into the
    /// requested band — unreachable in practice, since
    /// `OP_WALLPAPER_PREPARE` only ever holds geometry it has already
    /// validated, but the render path stays total rather than assuming so.
    Unrenderable,
    /// A buffer the decode or the render needed could not be allocated: not
    /// a fault in the picture, so the same request may succeed once memory
    /// is freed.
    OutOfMemory,
}

impl WallpaperRefusal {
    const fn to_wire(self) -> u8 {
        match self {
            Self::MalformedRequest => REFUSAL_WALLPAPER_MALFORMED_REQUEST,
            Self::UnsupportedFormat => REFUSAL_WALLPAPER_UNSUPPORTED_FORMAT,
            Self::MalformedImage => REFUSAL_WALLPAPER_MALFORMED_IMAGE,
            Self::NoPreparedSource => REFUSAL_WALLPAPER_NO_PREPARED_SOURCE,
            Self::BandOutOfRange => REFUSAL_WALLPAPER_BAND_OUT_OF_RANGE,
            Self::Unrenderable => REFUSAL_WALLPAPER_UNRENDERABLE,
            Self::NoSource => REFUSAL_WALLPAPER_NO_SOURCE,
            Self::OutOfMemory => REFUSAL_WALLPAPER_OUT_OF_MEMORY,
        }
    }

    const fn from_wire(raw: u8) -> Option<Self> {
        match raw {
            REFUSAL_WALLPAPER_MALFORMED_REQUEST => Some(Self::MalformedRequest),
            REFUSAL_WALLPAPER_UNSUPPORTED_FORMAT => Some(Self::UnsupportedFormat),
            REFUSAL_WALLPAPER_MALFORMED_IMAGE => Some(Self::MalformedImage),
            REFUSAL_WALLPAPER_NO_PREPARED_SOURCE => Some(Self::NoPreparedSource),
            REFUSAL_WALLPAPER_BAND_OUT_OF_RANGE => Some(Self::BandOutOfRange),
            REFUSAL_WALLPAPER_UNRENDERABLE => Some(Self::Unrenderable),
            REFUSAL_WALLPAPER_NO_SOURCE => Some(Self::NoSource),
            REFUSAL_WALLPAPER_OUT_OF_MEMORY => Some(Self::OutOfMemory),
            _ => None,
        }
    }
}

impl core::fmt::Display for WallpaperRefusal {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::MalformedRequest => f.write_str("malformed wallpaper request"),
            Self::UnsupportedFormat => f.write_str("wallpaper bytes are not a recognised format"),
            Self::MalformedImage => f.write_str("wallpaper image failed to decode"),
            Self::NoPreparedSource => f.write_str("no wallpaper source is prepared"),
            Self::BandOutOfRange => f.write_str("wallpaper band is out of range"),
            Self::Unrenderable => f.write_str("wallpaper could not be drawn into its band"),
            Self::NoSource => f.write_str("no wallpaper source has been uploaded"),
            Self::OutOfMemory => f.write_str("no memory to decode the wallpaper"),
        }
    }
}

/// Typed failure [`plan_wallpaper`] and its render can report.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum WallpaperRenderFailure {
    /// The sandbox itself failed (crash, launch failure, oversize).
    Sandbox(SandboxError),
    /// Uploading the source failed.
    Document(DocumentFailure),
    /// The worker refused the request with the carried typed reason.
    Refused(WallpaperRefusal),
    /// The worker's reply violated the reply grammar or lied about its
    /// geometry: it cannot be believed, so the caller gets nothing
    /// (fail closed).
    ReplyMalformed,
    /// There was no memory here for a request or its answer.
    NoMemory,
}

impl WallpaperRenderFailure {
    /// Whether the render failed for want of memory, on either side, and may
    /// succeed once memory is freed — as opposed to a picture or worker that
    /// is broken.
    #[must_use]
    pub const fn out_of_memory(&self) -> bool {
        match self {
            Self::Sandbox(failure) => failure.out_of_memory(),
            Self::Document(failure) => failure.out_of_memory(),
            Self::Refused(refusal) => matches!(refusal, WallpaperRefusal::OutOfMemory),
            Self::ReplyMalformed => false,
            Self::NoMemory => true,
        }
    }
}

impl Unbelieved for WallpaperRenderFailure {
    fn unbelieved(&self) -> bool {
        match self {
            Self::ReplyMalformed => true,
            Self::Document(upload) => upload.unbelieved(),
            Self::Sandbox(_) | Self::Refused(_) | Self::NoMemory => false,
        }
    }
}

impl core::fmt::Display for WallpaperRenderFailure {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Sandbox(inner) => write!(f, "parser sandbox failed: {inner}"),
            Self::Document(inner) => write!(f, "source upload failed: {inner}"),
            Self::Refused(refusal) => write!(f, "worker refused: {refusal}"),
            Self::ReplyMalformed => f.write_str("worker reply violated the reply grammar"),
            Self::NoMemory => f.write_str("there is not enough memory to draw the wallpaper"),
        }
    }
}

/// The one decoded wallpaper source, and the resolved geometry that draws
/// it, a worker holds between `OP_WALLPAPER_PREPARE` and
/// `OP_WALLPAPER_RELEASE`.
///
/// The pixels are held as a plain buffer rather than a [`RasterImage`]:
/// this crate cannot construct one (its constructor is private to
/// `tairix_image`), and a render never needs anything a `RasterImage`
/// offers beyond the width, height, and straight-alpha bytes already kept
/// here.
///
/// [`Self::source`] is already expressed in the held source's own
/// coordinates rather than in the nominal coordinates the placement was
/// computed in, so a band draws the file's own pixels onto the destination
/// through exactly one resample. Resampling twice — once to a nominal size
/// and again into the destination — costs a whole intermediate image and
/// softens the result for nothing, since the second resample can sample the
/// first's input directly.
#[derive(Debug)]
struct PreparedWallpaper {
    /// The full destination canvas width, as prepared.
    dest_w: u32,
    /// The full destination canvas height, as prepared.
    dest_h: u32,
    /// The held source's width.
    image_width: u32,
    /// The held source's height.
    image_height: u32,
    /// The held source's straight-alpha RGBA8 pixels, row-major.
    image_pixels: Vec<u8>,
    /// Where on the destination canvas the source is drawn.
    destination: Rect,
    /// The rectangle of the held source that is drawn there, in the held
    /// source's own coordinates.
    source: Region,
    /// Whether [`Self::source`] repeats at 1:1 across [`Self::destination`]
    /// rather than being scaled onto it once.
    tiled: bool,
}

impl ImageRenderService {
    /// `OP_FONTS_SUPPLY`: install the glyph geometry the host fetched for a
    /// document this worker reported it could not draw.
    ///
    /// Replaces whatever was held: a table describes one document's needs,
    /// and carrying an earlier one forward would let a document be drawn
    /// with glyphs fetched for another.
    fn handle_fonts_supply(&mut self, request: &[u8]) -> Result<Vec<u8>, IconRefusal> {
        let mut r = Reader::new(request);
        let op = r.u8().map_err(|_| IconRefusal::MalformedRequest)?;
        if op != OP_FONTS_SUPPLY {
            return Err(IconRefusal::MalformedRequest);
        }
        let table = FontTable::decode(&mut r).map_err(|_| IconRefusal::MalformedRequest)?;
        if !r.is_exhausted() {
            return Err(IconRefusal::MalformedRequest);
        }
        self.fonts = table;
        let mut w = Writer::new();
        w.u8(REPLY_FONTS_STORED);
        Ok(w.finish())
    }

    /// Route a wallpaper request to the op it names.
    fn dispatch_wallpaper(&mut self, request: &[u8]) -> Result<Vec<u8>, WallpaperRefusal> {
        let mut r = Reader::new(request);
        let op = r.u8().map_err(|_| WallpaperRefusal::MalformedRequest)?;
        match op {
            OP_WALLPAPER_PREPARE => self.handle_wallpaper_prepare(&mut r),
            OP_WALLPAPER_BAND => self.handle_wallpaper_band(&mut r),
            OP_WALLPAPER_RELEASE => self.handle_wallpaper_release(&mut r),
            OP_WALLPAPER_PLAN => self.handle_wallpaper_plan(&mut r),
            _ => Err(WallpaperRefusal::MalformedRequest),
        }
    }

    /// `OP_WALLPAPER_PREPARE`: read the uploaded source's header, decode it
    /// at the smallest scale the composition can actually show, resolve
    /// where it is drawn, hold both, and answer with the band size a reply
    /// can carry. Replaces any source (and placement) an earlier prepare
    /// left held.
    ///
    /// The source arrives through `OP_DOC_*` rather than inside this
    /// request: a request carrying a whole file is bounded by what one
    /// protocol frame holds, which a source bound set anywhere else can
    /// quietly exceed.
    fn handle_wallpaper_prepare(
        &mut self,
        r: &mut Reader<'_>,
    ) -> Result<Vec<u8>, WallpaperRefusal> {
        let geometry = WallpaperGeometry::read(r)?;
        // Taken, not borrowed: the decode below holds pixels, so the
        // file's own bytes are released rather than kept beside them.
        let document = self
            .document
            .take_if(|document| document.is_complete())
            .ok_or(WallpaperRefusal::NoSource)?;
        let image_bytes = wallpaper_bytes(&document)?;
        let plan = geometry.plan(image_bytes)?;
        let image = decode_wallpaper_source(image_bytes, plan.request.0, plan.request.1)?;
        let prepared = hold_wallpaper(
            image,
            plan.nominal,
            geometry.dest.0,
            geometry.dest.1,
            &plan.placement,
        )?;
        self.wallpaper = Some(prepared);
        let mut w = Writer::new();
        w.u8(REPLY_WALLPAPER_PREPARED);
        w.u32(wallpaper_rows_per_band(geometry.dest.0));
        Ok(w.finish())
    }

    /// `OP_WALLPAPER_PLAN`: read the uploaded source's header and answer the
    /// most bytes preparing and drawing it would hold at once, the source
    /// itself included, so the caller can account the render before any of
    /// it is decoded. Holds nothing new.
    fn handle_wallpaper_plan(&self, r: &mut Reader<'_>) -> Result<Vec<u8>, WallpaperRefusal> {
        let geometry = WallpaperGeometry::read(r)?;
        let document = self
            .document
            .as_ref()
            .filter(|document| document.is_complete())
            .ok_or(WallpaperRefusal::NoSource)?;
        let image_bytes = wallpaper_bytes(document)?;
        let plan = geometry.plan(image_bytes)?;
        let decode = tairix_image::decode_peak_bytes(
            image_bytes,
            &wallpaper_limits(),
            FitBox::new(plan.request.0, plan.request.1),
        )
        .map_err(|err| refusal_of_decode(&err))?;
        let (nominal_w, nominal_h) = plan.nominal;
        let tiled = if plan.placement.tiled() {
            (u64::from(nominal_w) * u64::from(nominal_h))
                .checked_mul(4)
                .ok_or(WallpaperRefusal::MalformedImage)?
        } else {
            0
        };
        let (dest_w, dest_h) = geometry.dest;
        // A band's reply, and as much again where it is drawn apart first.
        let band_rows = wallpaper_rows_per_band(dest_w).min(dest_h);
        let bands = u64::from(band_rows) * u64::from(dest_w) * 4 * 2;
        let peak = [decode, tiled, bands]
            .into_iter()
            .try_fold(image_bytes.len() as u64, u64::checked_add)
            .ok_or(WallpaperRefusal::MalformedRequest)?;
        let mut w = Writer::new();
        w.u8(REPLY_WALLPAPER_PLANNED);
        w.u64(peak);
        Ok(w.finish())
    }

    /// `OP_WALLPAPER_BAND`: draw and answer with exactly the requested
    /// destination rows of the held placement.
    fn handle_wallpaper_band(&self, r: &mut Reader<'_>) -> Result<Vec<u8>, WallpaperRefusal> {
        let first_row = r.u32().map_err(|_| WallpaperRefusal::MalformedRequest)?;
        let rows = r.u32().map_err(|_| WallpaperRefusal::MalformedRequest)?;
        if !r.is_exhausted() {
            return Err(WallpaperRefusal::MalformedRequest);
        }
        let prepared = self
            .wallpaper
            .as_ref()
            .ok_or(WallpaperRefusal::NoPreparedSource)?;
        // Bounded by what a run holds as well as by the destination: a wider band
        // would be drawn in full and only then found to be unsendable.
        let last = first_row.checked_add(rows);
        if rows == 0
            || last.is_none_or(|last| last > prepared.dest_h)
            || rows > wallpaper_rows_per_band(prepared.dest_w)
        {
            return Err(WallpaperRefusal::BandOutOfRange);
        }
        let len = pixel_buffer_len(prepared.dest_w, rows);
        let mut w = Writer::try_with_capacity(BAND_REPLY_HEADER + len)
            .ok_or(WallpaperRefusal::OutOfMemory)?;
        w.u8(REPLY_WALLPAPER_BAND);
        w.u32(first_row);
        w.u32(rows);
        w.bytes_with(len, |pixels| {
            render_wallpaper_band(prepared, first_row, rows, pixels)
        })?;
        Ok(w.finish())
    }

    /// `OP_WALLPAPER_RELEASE`: drop any held source. Always succeeds,
    /// whether or not anything was held.
    fn handle_wallpaper_release(
        &mut self,
        r: &mut Reader<'_>,
    ) -> Result<Vec<u8>, WallpaperRefusal> {
        if !r.is_exhausted() {
            return Err(WallpaperRefusal::MalformedRequest);
        }
        self.wallpaper = None;
        self.document = None;
        let mut w = Writer::new();
        w.u8(REPLY_WALLPAPER_RELEASED);
        Ok(w.finish())
    }
}

/// What a band reply holds besides its pixels: its tag, the echoed row range, and the
/// pixel field's own length.
const BAND_REPLY_HEADER: usize = 1 + 4 + 4 + BYTES_PREFIX;

/// The most rows of a `dest_w`-wide view one band reply carries: what a frame holds,
/// since a page is drawn afresh for every band of it.
///
/// `dest_w` is validated to at most [`MAX_DESTINATION_WIDTH`] before this
/// ever runs, so one row (`dest_w * 4` bytes) always fits comfortably
/// below [`MAX_FRAME`]; the floor of one row keeps this total even so.
fn rows_per_band(dest_w: u32) -> u32 {
    rows_fitting(MAX_FRAME, u64::from(dest_w) * 4, BAND_REPLY_HEADER)
}

/// The most rows of a `dest_w`-wide wallpaper one band reply carries: what a run holds,
/// since its rows are read from a picture already decoded.
fn wallpaper_rows_per_band(dest_w: u32) -> u32 {
    rows_fitting(TRANSFER_RUN, u64::from(dest_w) * 4, BAND_REPLY_HEADER)
}

/// How many rows of `row_bytes` each one reply of at most `reply` bytes, `header` of
/// them fixed, carries: at least one, and zero only for a zero-width row.
pub(crate) fn rows_fitting(reply: usize, row_bytes: u64, header: usize) -> u32 {
    if row_bytes == 0 {
        return 0;
    }
    let budget = reply.saturating_sub(header) as u64;
    u32::try_from((budget / row_bytes).max(1)).unwrap_or(u32::MAX)
}

/// Where a wallpaper request draws: the screen it models, the destination it
/// renders, and the fit, validated as one.
struct WallpaperGeometry {
    screen: (u32, u32),
    dest: (u32, u32),
    fit: WallpaperFit,
}

/// How an uploaded source is drawn onto a [`WallpaperGeometry`]: the scale it
/// is decoded at, the size the placement speaks in, and the placement.
struct WallpaperPlan {
    request: (u32, u32),
    nominal: (u32, u32),
    placement: Placement,
}

impl WallpaperGeometry {
    /// Read and validate the geometry fields a plan and a prepare both carry.
    fn read(r: &mut Reader<'_>) -> Result<Self, WallpaperRefusal> {
        let screen_w = r.u32().map_err(|_| WallpaperRefusal::MalformedRequest)?;
        let screen_h = r.u32().map_err(|_| WallpaperRefusal::MalformedRequest)?;
        let dest_w = r.u32().map_err(|_| WallpaperRefusal::MalformedRequest)?;
        let dest_h = r.u32().map_err(|_| WallpaperRefusal::MalformedRequest)?;
        let fit_byte = r.u8().map_err(|_| WallpaperRefusal::MalformedRequest)?;
        let fit = fit_from_wire(fit_byte).ok_or(WallpaperRefusal::MalformedRequest)?;
        if !r.is_exhausted() || !wallpaper_geometry_admitted((screen_w, screen_h), dest_w, dest_h) {
            return Err(WallpaperRefusal::MalformedRequest);
        }
        Ok(Self {
            screen: (screen_w, screen_h),
            dest: (dest_w, dest_h),
            fit,
        })
    }

    /// Plan drawing `image_bytes` here from its header alone.
    fn plan(&self, image_bytes: &[u8]) -> Result<WallpaperPlan, WallpaperRefusal> {
        let native = probe_wallpaper_source(image_bytes)?;
        // What the composition can show decides what is decoded: a
        // thumbnail of a 4K master is served from a one-eighth-scale decode
        // rather than from a screen-sized one it would only throw away.
        // `native` is never zero-sided (a probe refuses such a header) and
        // neither is the validated geometry, so none of these can fail.
        let request = tairix_wallpaper::decode_request(native, self.screen, self.dest, self.fit)
            .ok_or(WallpaperRefusal::Unrenderable)?;
        let nominal = tairix_wallpaper::nominal_source_size(native, self.screen, self.dest)
            .ok_or(WallpaperRefusal::Unrenderable)?;
        let placement = tairix_wallpaper::place(nominal, self.dest, self.fit)
            .ok_or(WallpaperRefusal::Unrenderable)?;
        Ok(WallpaperPlan {
            request,
            nominal,
            placement,
        })
    }
}

/// Whether a request may draw a `dest_w`×`dest_h` destination modelling
/// `screen`: both within the fixed destination bound, and the destination
/// never larger than the screen it models — a preview never magnifies past
/// the real display, which is what keeps the nominal scaling from ever
/// upscaling the decoded source.
const fn wallpaper_geometry_admitted(screen: (u32, u32), dest_w: u32, dest_h: u32) -> bool {
    let (screen_w, screen_h) = screen;
    dest_w != 0
        && dest_w <= MAX_DESTINATION_WIDTH
        && dest_h != 0
        && dest_h <= MAX_DESTINATION_HEIGHT
        && screen_w != 0
        && screen_w <= MAX_DESTINATION_WIDTH
        && screen_h != 0
        && screen_h <= MAX_DESTINATION_HEIGHT
        && dest_w <= screen_w
        && dest_h <= screen_h
}

/// A complete uploaded document's bytes, refused past a wallpaper's bound.
fn wallpaper_bytes(document: &Document) -> Result<&[u8], WallpaperRefusal> {
    let bytes = document.bytes.as_slice();
    if bytes.len() > tairix_wallpaper::MAX_WALLPAPER_BYTES {
        return Err(WallpaperRefusal::MalformedRequest);
    }
    Ok(bytes)
}

/// The limits every wallpaper decode, and its plan, is held to.
fn wallpaper_limits() -> DecodeLimits {
    DecodeLimits::new(
        MAX_WALLPAPER_DECODE_SIDE,
        MAX_WALLPAPER_DECODE_SIDE,
        MAX_WALLPAPER_DECODE_PIXELS,
        MAX_WALLPAPER_PROGRESSIVE_COEFFICIENT_BYTES,
    )
}

/// The refusal a failed decode, or decode plan, of a wallpaper source is.
const fn refusal_of_decode(err: &DecodeError) -> WallpaperRefusal {
    match err {
        DecodeError::OutOfMemory => WallpaperRefusal::OutOfMemory,
        DecodeError::UnknownFormat => WallpaperRefusal::UnsupportedFormat,
        _ => WallpaperRefusal::MalformedImage,
    }
}

/// Read `bytes`' header and answer the natural size it declares.
///
/// The declared geometry is the file's own claim and nothing is sized from
/// it here; it is used only to work out what to *ask* a decode for, and the
/// decode then holds that answer to [`MAX_WALLPAPER_DECODE_PIXELS`] as
/// before. A header that is not a supported format, or is malformed, is
/// refused before a pixel buffer exists at all.
fn probe_wallpaper_source(bytes: &[u8]) -> Result<(u32, u32), WallpaperRefusal> {
    match tairix_image::probe(bytes) {
        Ok(info) => Ok((info.width(), info.height())),
        Err(DecodeError::UnknownFormat) => Err(WallpaperRefusal::UnsupportedFormat),
        Err(_) => Err(WallpaperRefusal::MalformedImage),
    }
}

/// Decode `bytes` as a wallpaper source no larger than `request_w`×
/// `request_h`, bounded by [`MAX_WALLPAPER_DECODE_PIXELS`].
///
/// The request is what the composition can actually show (see
/// [`tairix_wallpaper::decode_request`]), so a source with far more detail
/// than that is decoded at a reduced scale rather than in full — for a
/// 3840×2160 master onto a 1920×1080 screen that is a quarter of the
/// pixels, memory the 1 GiB operating-conditions floor keeps rather than
/// spends on detail no one can see, and for a gallery thumbnail it is a
/// sixty-fourth of them. Where even the covering scale exceeds the bounds,
/// the largest scale that fits is decoded instead of refusing the wallpaper.
fn decode_wallpaper_source(
    bytes: &[u8],
    request_w: u32,
    request_h: u32,
) -> Result<RasterImage, WallpaperRefusal> {
    tairix_image::decode_fitted(
        bytes,
        &wallpaper_limits(),
        FitBox::new(request_w, request_h),
    )
    .map_err(|err| refusal_of_decode(&err))
}

/// Turn a decoded image and the placement computed for its nominal size
/// into the source a band draws from.
///
/// A decode answers with the whole image at one of the scales its format
/// offers, which is rarely exactly the nominal size the placement speaks in.
/// For every fit but one, that is simply a change of coordinates: the
/// sampled rectangle is scaled into the decoded image's own space and drawn
/// from there, so the file's pixels reach the destination through a single
/// resample.
///
/// [`WallpaperFit::Tile`] is the exception, because it repeats the source at
/// 1:1 rather than scaling it onto the destination: the repeat is only the
/// right size at the nominal scale, so a decode that landed elsewhere is
/// resampled to it once, here, before any band is drawn.
fn hold_wallpaper(
    image: RasterImage,
    nominal: (u32, u32),
    dest_w: u32,
    dest_h: u32,
    placement: &Placement,
) -> Result<PreparedWallpaper, WallpaperRefusal> {
    let decoded = (image.width(), image.height());
    let (image_width, image_height, image_pixels) = if placement.tiled() && decoded != nominal {
        let source = Rgba8Image::new(decoded.0, decoded.1, image.pixels())
            .map_err(|_| WallpaperRefusal::Unrenderable)?;
        let scaled =
            resample(&source, source.whole(), nominal.0, nominal.1).map_err(refusal_of_resample)?;
        (nominal.0, nominal.1, scaled)
    } else {
        (decoded.0, decoded.1, image.into_pixels())
    };
    let source = map_source(placement.source(), nominal, (image_width, image_height));
    Ok(PreparedWallpaper {
        dest_w,
        dest_h,
        image_width,
        image_height,
        image_pixels,
        destination: placement.destination(),
        source,
        tiled: placement.tiled(),
    })
}

/// Express a source rectangle given in `nominal` coordinates in a
/// `held`-sized image's own coordinates.
///
/// The leading edge rounds down and the trailing edge rounds up, so the
/// mapped rectangle covers everything the nominal one did rather than
/// shaving a column off the crop; both are then held inside the image, and
/// the result is never empty. When the two sizes agree — the ordinary case,
/// since the decode was asked for the size the composition wanted — this is
/// the identity.
fn map_source(source: Rect, nominal: (u32, u32), held: (u32, u32)) -> Region {
    let left = u32::try_from(source.left().max(0)).unwrap_or(0);
    let top = u32::try_from(source.top().max(0)).unwrap_or(0);
    let (x, width) = map_span(left, source.width, nominal.0, held.0);
    let (y, height) = map_span(top, source.height, nominal.1, held.1);
    Region {
        x,
        y,
        width,
        height,
    }
}

/// Map one axis of a source span from a `from`-sized image onto a `to`-sized
/// one, as an origin and an extent that lie inside `0..to`.
fn map_span(origin: u32, extent: u32, from: u32, to: u32) -> (u32, u32) {
    let from = u64::from(from).max(1);
    let to64 = u64::from(to);
    let start = u64::from(origin).saturating_mul(to64) / from;
    let end = u64::from(origin)
        .saturating_add(u64::from(extent))
        .saturating_mul(to64)
        .div_ceil(from);
    let start = start.min(to64.saturating_sub(1));
    let end = end.clamp(start.saturating_add(1), to64.max(1));
    (
        u32::try_from(start).unwrap_or(0),
        u32::try_from(end.saturating_sub(start)).unwrap_or(1).max(1),
    )
}

/// The wire byte for `fit`, and its inverse.
const fn fit_to_wire(fit: WallpaperFit) -> u8 {
    match fit {
        WallpaperFit::Fill => 0,
        WallpaperFit::Fit => 1,
        WallpaperFit::Stretch => 2,
        WallpaperFit::Centre => 3,
        WallpaperFit::Tile => 4,
    }
}

/// Decode a wire fit byte; `None` for anything outside the closed set.
const fn fit_from_wire(raw: u8) -> Option<WallpaperFit> {
    match raw {
        0 => Some(WallpaperFit::Fill),
        1 => Some(WallpaperFit::Fit),
        2 => Some(WallpaperFit::Stretch),
        3 => Some(WallpaperFit::Centre),
        4 => Some(WallpaperFit::Tile),
        _ => None,
    }
}

/// Draw destination rows `[first_row, first_row + rows)` of `prepared`'s
/// placement into `out`, the zeroed straight-alpha RGBA8 bytes of exactly
/// those rows.
///
/// Every row outside the placement's destination rectangle is left fully
/// transparent, so a letterboxed or under-sized placement never draws
/// anything the desktop's own backdrop should show through instead.
fn render_wallpaper_band(
    prepared: &PreparedWallpaper,
    first_row: u32,
    rows: u32,
    out: &mut [u8],
) -> Result<(), WallpaperRefusal> {
    let dest_rect = prepared.destination;
    let dest_top = u32::try_from(dest_rect.top().max(0)).unwrap_or(0);
    let dest_bottom = dest_top.saturating_add(dest_rect.height);
    let band_start = first_row.max(dest_top);
    let band_end = first_row.saturating_add(rows).min(dest_bottom);
    if band_end <= band_start {
        // No row of this band lands inside the placement: the whole band
        // stays fully transparent.
        return Ok(());
    }

    if prepared.tiled {
        write_tiled_band(prepared, dest_rect, band_start, band_end, first_row, out);
        return Ok(());
    }
    write_resampled_band(prepared, dest_rect, band_start, band_end, first_row, out)
}

/// The source pixel `(sx, sy)` a canvas pixel `(x, y)` samples under 1:1
/// tiling of a `src_w`×`src_h` source whose tile origin is
/// `(dest_left, dest_top)`.
///
/// Carried in `i64` so a canvas coordinate before the tile origin (never
/// produced by [`tairix_wallpaper::place`]'s `Tile` arm today, but not
/// assumed) still wraps correctly via `rem_euclid` rather than through an
/// unsigned wraparound that would pick the wrong source pixel.
fn tiled_pixel(
    x: u32,
    y: u32,
    dest_left: i32,
    dest_top: i32,
    src_w: u32,
    src_h: u32,
) -> (u32, u32) {
    let dx = i64::from(x) - i64::from(dest_left);
    let dy = i64::from(y) - i64::from(dest_top);
    let sx = dx.rem_euclid(i64::from(src_w).max(1));
    let sy = dy.rem_euclid(i64::from(src_h).max(1));
    (
        u32::try_from(sx).unwrap_or(0),
        u32::try_from(sy).unwrap_or(0),
    )
}

/// Draw rows `[band_start, band_end)` of a tiled placement into `out` (a
/// band starting at canvas row `canvas_first_row`).
fn write_tiled_band(
    prepared: &PreparedWallpaper,
    dest_rect: Rect,
    band_start: u32,
    band_end: u32,
    canvas_first_row: u32,
    out: &mut [u8],
) {
    let src_w = prepared.image_width;
    let src_h = prepared.image_height;
    let pixels = prepared.image_pixels.as_slice();
    let x_start = u32::try_from(dest_rect.left().max(0)).unwrap_or(0);
    let x_end = u32::try_from(dest_rect.right().max(0))
        .unwrap_or(0)
        .min(prepared.dest_w);
    for y in band_start..band_end {
        let out_row = y - canvas_first_row;
        for x in x_start..x_end {
            let (sx, sy) = tiled_pixel(x, y, dest_rect.left(), dest_rect.top(), src_w, src_h);
            let Some(src_off) = pixel_offset(sx, sy, src_w) else {
                continue;
            };
            let Some(pixel) = pixels.get(src_off..src_off + 4) else {
                continue;
            };
            let Some(dst_off) = pixel_offset(x, out_row, prepared.dest_w) else {
                continue;
            };
            if let Some(slot) = out.get_mut(dst_off..dst_off + 4) {
                slot.copy_from_slice(pixel);
            }
        }
    }
}

/// The refusal a resample the worker could not do answers: for want of
/// memory, which may pass, or of geometry it had already validated.
const fn refusal_of_resample(err: ResampleError) -> WallpaperRefusal {
    match err {
        ResampleError::OutOfMemory => WallpaperRefusal::OutOfMemory,
        _ => WallpaperRefusal::Unrenderable,
    }
}

/// Draw rows `[band_start, band_end)` of a resampled (non-tiled) placement
/// into `out` (a band starting at canvas row `canvas_first_row`), through
/// the crate's one shared resampler.
fn write_resampled_band(
    prepared: &PreparedWallpaper,
    dest_rect: Rect,
    band_start: u32,
    band_end: u32,
    canvas_first_row: u32,
    out: &mut [u8],
) -> Result<(), WallpaperRefusal> {
    let image = Rgba8Image::new(
        prepared.image_width,
        prepared.image_height,
        prepared.image_pixels.as_slice(),
    )
    .map_err(|_| WallpaperRefusal::Unrenderable)?;
    let region = prepared.source;
    let dest_top = u32::try_from(dest_rect.top().max(0)).unwrap_or(0);
    let dest_left = u32::try_from(dest_rect.left().max(0)).unwrap_or(0);
    let local_first = band_start - dest_top;
    let local_rows = band_end - band_start;
    let resample_rows = |into: &mut [u8]| {
        resample_window(
            &image,
            region,
            dest_rect.width,
            dest_rect.height,
            Region {
                x: 0,
                y: local_first,
                width: dest_rect.width,
                height: local_rows,
            },
            into,
        )
        .map_err(refusal_of_resample)
    };

    let out_row_offset = band_start - canvas_first_row;
    let len = pixel_buffer_len(dest_rect.width, local_rows);
    if (dest_left, dest_rect.width) == (0, prepared.dest_w) {
        let start = pixel_buffer_len(prepared.dest_w, out_row_offset);
        let rows = out
            .get_mut(start..start.saturating_add(len))
            .ok_or(WallpaperRefusal::BandOutOfRange)?;
        return resample_rows(rows);
    }
    let mut band_buf = fallible::filled(len, 0u8).ok_or(WallpaperRefusal::OutOfMemory)?;
    resample_rows(&mut band_buf)?;
    splice_rows(
        &band_buf,
        dest_rect.width,
        dest_left,
        prepared.dest_w,
        out_row_offset,
        local_rows,
        out,
    );
    Ok(())
}

/// Ask the worker what drawing the source already uploaded to it
/// ([`upload_document`], [`send_document`]) onto a `width`×`height`
/// destination modelling `screen` under `fit` would hold at its peak, before
/// any of it is decoded.
///
/// The answer is a worker's own account of a decode it has not run, so a
/// caller budgeting by it should still expect a render to fail for want of
/// memory ([`WallpaperRenderFailure::out_of_memory`]). An inflated answer only
/// holds back the render that gave it. A refused plan lets the source go,
/// whether the geometry or the worker refused it, as a planned render does
/// once it is drawn or dropped.
///
/// # Errors
///
/// [`WallpaperRenderFailure`]: the geometry is refused locally, or the worker
/// refused the source, failed, or answered beyond belief.
pub fn plan_wallpaper<L: Launcher, S: tairix_log::Sink>(
    sandbox: &mut ParserSandbox<L, S>,
    screen: (u32, u32),
    width: u32,
    height: u32,
    fit: WallpaperFit,
) -> Result<PlannedWallpaper<'_, L, S>, WallpaperRenderFailure> {
    if !wallpaper_geometry_admitted(screen, width, height) {
        let_wallpaper_go(sandbox);
        return Err(WallpaperRenderFailure::Refused(
            WallpaperRefusal::MalformedRequest,
        ));
    }
    let planned = sandbox.ask(|sandbox| {
        let request = wallpaper_geometry_request(OP_WALLPAPER_PLAN, screen, width, height, fit)?;
        let reply = sandbox
            .request(&request)
            .map_err(WallpaperRenderFailure::Sandbox)?;
        let mut r = Reader::new(&reply);
        match r.u8().map_err(|_| WallpaperRenderFailure::ReplyMalformed)? {
            REPLY_WALLPAPER_PLANNED => {
                let peak = r
                    .u64()
                    .map_err(|_| WallpaperRenderFailure::ReplyMalformed)?;
                if !r.is_exhausted() {
                    return Err(WallpaperRenderFailure::ReplyMalformed);
                }
                peak.checked_add(client_render_bytes(width, height))
                    .ok_or(WallpaperRenderFailure::ReplyMalformed)
            }
            REPLY_ERROR => Err(decode_wallpaper_error(&mut r)),
            _ => Err(WallpaperRenderFailure::ReplyMalformed),
        }
    });
    let peak_bytes = planned.inspect_err(|_| let_wallpaper_go(sandbox))?;
    Ok(PlannedWallpaper {
        sandbox,
        screen,
        width,
        height,
        fit,
        peak_bytes,
    })
}

/// What one wallpaper render holds before its worker has planned it, in the
/// worker and here together: the largest source, and the run it is pushed in
/// on each side. What a caller accounting a render reserves until the plan
/// says what the rest costs.
pub const WALLPAPER_PREPARATION_BYTES: u64 =
    tairix_wallpaper::MAX_WALLPAPER_BYTES as u64 + 2 * (DOC_PUSH_OVERHEAD + TRANSFER_RUN) as u64;

/// What drawing a `width`×`height` destination holds on this side: the run a
/// source is pushed in and the band reply the pixels arrive in.
fn client_render_bytes(width: u32, height: u32) -> u64 {
    let band_rows = wallpaper_rows_per_band(width).min(height);
    TRANSFER_RUN as u64 + u64::from(band_rows) * u64::from(width) * 4 + BAND_REPLY_HEADER as u64
}

/// A source uploaded to a worker and costed ([`plan_wallpaper`]), which the
/// worker holds until it is rendered or this is dropped.
pub struct PlannedWallpaper<'s, L: Launcher, S: tairix_log::Sink> {
    sandbox: &'s mut ParserSandbox<L, S>,
    screen: (u32, u32),
    width: u32,
    height: u32,
    fit: WallpaperFit,
    peak_bytes: u64,
}

impl<L: Launcher, S: tairix_log::Sink> PlannedWallpaper<'_, L, S> {
    /// The most bytes the render will hold at once, in its worker and here.
    #[must_use]
    pub const fn peak_bytes(&self) -> u64 {
        self.peak_bytes
    }

    /// Decode, place and draw the planned wallpaper into `out`, which must be
    /// exactly the destination's straight-alpha RGBA8 bytes.
    ///
    /// # Errors
    ///
    /// [`WallpaperRenderFailure`]: `out` is the wrong size, or the worker
    /// refused, failed, or answered beyond belief.
    pub fn render_into(self, out: &mut [u8]) -> Result<(), WallpaperRenderFailure> {
        if out.len() != pixel_buffer_len(self.width, self.height) {
            return Err(WallpaperRenderFailure::Refused(
                WallpaperRefusal::MalformedRequest,
            ));
        }
        let width = self.width;
        self.render_rows(|first_row, rows| {
            let start = pixel_buffer_len(width, first_row);
            if let Some(into) = out.get_mut(start..start + rows.len()) {
                into.copy_from_slice(rows);
            }
        })
    }

    /// Decode, place and draw the planned wallpaper, handing `lay` its rows a run of
    /// whole ones at a time, from the top: the first one's place, and their
    /// straight-alpha RGBA8 bytes. Where it fails `lay` has had only the rows above.
    ///
    /// # Errors
    ///
    /// [`WallpaperRenderFailure`]: the worker refused, failed, or answered beyond
    /// belief.
    pub fn render_rows(
        self,
        mut lay: impl FnMut(u32, &[u8]),
    ) -> Result<(), WallpaperRenderFailure> {
        let (screen, width, height, fit) = (self.screen, self.width, self.height, self.fit);
        self.sandbox.ask(|sandbox| {
            let rows_per_band = prepare_wallpaper(sandbox, screen, width, height, fit)?;
            if rows_per_band == 0 {
                return Err(WallpaperRenderFailure::ReplyMalformed);
            }
            let mut first_row = 0u32;
            while first_row < height {
                let rows = rows_per_band.min(height - first_row);
                let len = pixel_buffer_len(width, rows);
                band_wallpaper(sandbox, (first_row, rows), len, |rows| lay(first_row, rows))?;
                first_row += rows;
            }
            Ok(())
        })
    }
}

impl<L: Launcher, S: tairix_log::Sink> Drop for PlannedWallpaper<'_, L, S> {
    fn drop(&mut self) {
        let_wallpaper_go(self.sandbox);
    }
}

/// Have the live worker let its wallpaper source and document go, so none
/// outlives the render it was uploaded for. A failed release changes nothing
/// a caller can act on, though a reply beyond belief still retires the
/// worker; a worker already gone took the source with it, so none is started
/// just to be told.
fn let_wallpaper_go<L: Launcher, S: tairix_log::Sink>(sandbox: &mut ParserSandbox<L, S>) {
    if sandbox.is_live() {
        let _ = sandbox.ask(release_wallpaper);
    }
}

/// A request carrying `op` and the geometry a plan and a prepare share.
fn wallpaper_geometry_request(
    op: u8,
    screen: (u32, u32),
    width: u32,
    height: u32,
    fit: WallpaperFit,
) -> Result<Vec<u8>, WallpaperRenderFailure> {
    let mut w = Writer::refusable();
    w.u8(op);
    w.u32(screen.0);
    w.u32(screen.1);
    w.u32(width);
    w.u32(height);
    w.u8(fit_to_wire(fit));
    w.finish().ok_or(WallpaperRenderFailure::NoMemory)
}

/// Send `OP_WALLPAPER_PREPARE` and return the worker's answered band size.
fn prepare_wallpaper<L: Launcher, S: tairix_log::Sink>(
    sandbox: &mut ParserSandbox<L, S>,
    screen: (u32, u32),
    width: u32,
    height: u32,
    fit: WallpaperFit,
) -> Result<u32, WallpaperRenderFailure> {
    let request = wallpaper_geometry_request(OP_WALLPAPER_PREPARE, screen, width, height, fit)?;
    let reply = sandbox
        .request(&request)
        .map_err(WallpaperRenderFailure::Sandbox)?;
    let mut r = Reader::new(&reply);
    let tag = r.u8().map_err(|_| WallpaperRenderFailure::ReplyMalformed)?;
    match tag {
        REPLY_WALLPAPER_PREPARED => {
            let rows = r
                .u32()
                .map_err(|_| WallpaperRenderFailure::ReplyMalformed)?;
            if !r.is_exhausted() {
                return Err(WallpaperRenderFailure::ReplyMalformed);
            }
            Ok(rows)
        }
        REPLY_ERROR => Err(decode_wallpaper_error(&mut r)),
        _ => Err(WallpaperRenderFailure::ReplyMalformed),
    }
}

/// Send one `OP_WALLPAPER_BAND` request for the rows named and hand `take` their
/// validated pixels, `len` bytes of them.
fn band_wallpaper<L: Launcher, S: tairix_log::Sink>(
    sandbox: &mut ParserSandbox<L, S>,
    (first_row, rows): (u32, u32),
    len: usize,
    take: impl FnOnce(&[u8]),
) -> Result<(), WallpaperRenderFailure> {
    let mut w = Writer::refusable();
    w.u8(OP_WALLPAPER_BAND);
    w.u32(first_row);
    w.u32(rows);
    let request = w.finish().ok_or(WallpaperRenderFailure::NoMemory)?;
    let reply = sandbox
        .request(&request)
        .map_err(WallpaperRenderFailure::Sandbox)?;
    let mut r = Reader::new(&reply);
    let tag = r.u8().map_err(|_| WallpaperRenderFailure::ReplyMalformed)?;
    match tag {
        REPLY_WALLPAPER_BAND => {
            let echoed_first = r
                .u32()
                .map_err(|_| WallpaperRenderFailure::ReplyMalformed)?;
            let echoed_rows = r
                .u32()
                .map_err(|_| WallpaperRenderFailure::ReplyMalformed)?;
            if echoed_first != first_row || echoed_rows != rows {
                return Err(WallpaperRenderFailure::ReplyMalformed);
            }
            let pixels = r
                .bytes(len)
                .map_err(|_| WallpaperRenderFailure::ReplyMalformed)?;
            if pixels.len() != len || !r.is_exhausted() {
                return Err(WallpaperRenderFailure::ReplyMalformed);
            }
            take(pixels);
            Ok(())
        }
        REPLY_ERROR => Err(decode_wallpaper_error(&mut r)),
        _ => Err(WallpaperRenderFailure::ReplyMalformed),
    }
}

/// Send `OP_WALLPAPER_RELEASE` and validate its reply fail-closed.
fn release_wallpaper<L: Launcher, S: tairix_log::Sink>(
    sandbox: &mut ParserSandbox<L, S>,
) -> Result<(), WallpaperRenderFailure> {
    let mut w = Writer::refusable();
    w.u8(OP_WALLPAPER_RELEASE);
    let request = w.finish().ok_or(WallpaperRenderFailure::NoMemory)?;
    let reply = sandbox
        .request(&request)
        .map_err(WallpaperRenderFailure::Sandbox)?;
    let mut r = Reader::new(&reply);
    let tag = r.u8().map_err(|_| WallpaperRenderFailure::ReplyMalformed)?;
    match tag {
        REPLY_WALLPAPER_RELEASED if r.is_exhausted() => Ok(()),
        REPLY_ERROR => Err(decode_wallpaper_error(&mut r)),
        _ => Err(WallpaperRenderFailure::ReplyMalformed),
    }
}

/// Decode a `REPLY_ERROR` reply's refusal code fail-closed, `r` positioned
/// just after the shared tag byte.
fn decode_wallpaper_error(r: &mut Reader<'_>) -> WallpaperRenderFailure {
    match r.u8().ok().and_then(WallpaperRefusal::from_wire) {
        Some(refusal) if r.is_exhausted() => WallpaperRenderFailure::Refused(refusal),
        _ => WallpaperRenderFailure::ReplyMalformed,
    }
}

// ---------------------------------------------------------------------
// Document upload
// ---------------------------------------------------------------------

/// Fixed bytes an `OP_DOC_PUSH` request spends besides its chunk: the
/// opcode and the chunk field's own length prefix.
const DOC_PUSH_OVERHEAD: usize = 1 + crate::wire::BYTES_PREFIX;

/// Largest chunk one `OP_DOC_PUSH` may carry.
///
/// Derived from [`MAX_FRAME`] rather than chosen, because the whole point
/// of chunking is that a document need not fit one frame: a bound picked
/// independently could sit just above what a frame can actually carry, and
/// the request would then be refused by the framing rather than served.
pub const MAX_DOCUMENT_CHUNK: usize = MAX_FRAME - DOC_PUSH_OVERHEAD;

/// The run a document travels to a worker in, and a decoded picture's rows back.
///
/// A run rather than the whole, so neither side holds a second copy of either
/// while it travels: each buffer it passes through is one run long, and used
/// again for the next. A quarter of a mebibyte keeps an 8 MiB source to 32
/// round trips.
pub(crate) const TRANSFER_RUN: usize = 256 * 1024;

/// Document upload opcodes, shared by every consumer that hands this
/// service an untrusted file.
const OP_DOC_BEGIN: u8 = 5;
const OP_DOC_PUSH: u8 = 6;

/// Document upload success reply tags.
const REPLY_DOC_BEGUN: u8 = 5;
const REPLY_DOC_PUSHED: u8 = 6;

/// Document upload refusal wire codes.
const REFUSAL_DOC_MALFORMED_REQUEST: u8 = 1;
const REFUSAL_DOC_TOO_LARGE: u8 = 2;
const REFUSAL_DOC_NOT_BEGUN: u8 = 3;
const REFUSAL_DOC_OVERRUN: u8 = 4;
const REFUSAL_DOC_OUT_OF_MEMORY: u8 = 5;

/// Why the service refused a document-upload request, carried typed over
/// the wire.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DocumentRefusal {
    /// The request payload violated its grammar, or declared a zero length.
    MalformedRequest,
    /// The declared length is past what the worker may hold: its
    /// launcher's [`document_room`](crate::Launcher::document_room).
    TooLarge,
    /// A chunk arrived with no `OP_DOC_BEGIN` before it.
    NotBegun,
    /// A chunk would carry the document past the length it declared.
    Overrun,
    /// The declared length could not be reserved.
    OutOfMemory,
}

impl DocumentRefusal {
    pub(crate) const fn to_wire(self) -> u8 {
        match self {
            Self::MalformedRequest => REFUSAL_DOC_MALFORMED_REQUEST,
            Self::TooLarge => REFUSAL_DOC_TOO_LARGE,
            Self::NotBegun => REFUSAL_DOC_NOT_BEGUN,
            Self::Overrun => REFUSAL_DOC_OVERRUN,
            Self::OutOfMemory => REFUSAL_DOC_OUT_OF_MEMORY,
        }
    }

    const fn from_wire(raw: u8) -> Option<Self> {
        match raw {
            REFUSAL_DOC_MALFORMED_REQUEST => Some(Self::MalformedRequest),
            REFUSAL_DOC_TOO_LARGE => Some(Self::TooLarge),
            REFUSAL_DOC_NOT_BEGUN => Some(Self::NotBegun),
            REFUSAL_DOC_OVERRUN => Some(Self::Overrun),
            REFUSAL_DOC_OUT_OF_MEMORY => Some(Self::OutOfMemory),
            _ => None,
        }
    }
}

impl core::fmt::Display for DocumentRefusal {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::MalformedRequest => f.write_str("malformed document request"),
            Self::TooLarge => f.write_str("document is larger than the service will hold"),
            Self::NotBegun => f.write_str("no document upload has begun"),
            Self::Overrun => f.write_str("chunk runs past the declared document length"),
            Self::OutOfMemory => f.write_str("document could not be reserved"),
        }
    }
}

/// Typed failure a document upload can report.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DocumentFailure {
    /// The sandbox itself failed (crash, launch failure, oversize).
    Sandbox(SandboxError),
    /// The worker refused the request with the carried typed reason.
    Refused(DocumentRefusal),
    /// The worker's reply violated the reply grammar or disagreed about
    /// how much it had received: it cannot be believed, so the caller gets
    /// nothing (fail closed).
    ReplyMalformed,
    /// There was no memory for the request a chunk is sent in.
    NoMemory,
}

impl DocumentFailure {
    /// Whether the upload failed for want of memory, on either side.
    #[must_use]
    pub const fn out_of_memory(&self) -> bool {
        match self {
            Self::Sandbox(failure) => failure.out_of_memory(),
            Self::Refused(refusal) => matches!(refusal, DocumentRefusal::OutOfMemory),
            Self::NoMemory => true,
            Self::ReplyMalformed => false,
        }
    }
}

impl Unbelieved for DocumentFailure {
    fn unbelieved(&self) -> bool {
        *self == Self::ReplyMalformed
    }
}

impl core::fmt::Display for DocumentFailure {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Sandbox(inner) => write!(f, "parser sandbox failed: {inner}"),
            Self::Refused(refusal) => write!(f, "worker refused: {refusal}"),
            Self::ReplyMalformed => f.write_str("worker reply violated the reply grammar"),
            Self::NoMemory => f.write_str("there is not enough memory to send it"),
        }
    }
}

/// The untrusted file a worker holds, and how much of it has arrived.
#[derive(Debug)]
pub(crate) struct Document {
    /// The length `OP_DOC_BEGIN` declared, reserved in full up front so a
    /// large document is not repeatedly grown and copied.
    declared: usize,
    bytes: Vec<u8>,
}

impl Document {
    /// Whether every byte the upload declared has arrived.
    pub(crate) fn is_complete(&self) -> bool {
        self.bytes.len() == self.declared
    }

    /// The file's bytes, for a session that takes ownership of them.
    pub(crate) fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }
}

impl ImageRenderService {
    /// Route a document-upload request to the op it names.
    ///
    /// A new document invalidates every session over the old one, so the
    /// prepared wallpaper and the open view go with it rather than being
    /// left to answer about a file that is no longer here.
    fn dispatch_document(&mut self, request: &[u8]) -> Result<Vec<u8>, DocumentRefusal> {
        if request.first() == Some(&OP_DOC_BEGIN) {
            self.wallpaper = None;
            self.view = None;
            self.edit = None;
        }
        Document::serve(request, &mut self.document)
    }
}

/// Whether `op` hands a document over: a begin or a push.
pub(crate) const fn is_document_op(op: u8) -> bool {
    matches!(op, OP_DOC_BEGIN | OP_DOC_PUSH)
}

impl Document {
    /// Serve a document-upload request over the document `held`: a begin
    /// replaces it, a push extends it. Every service that takes a file in
    /// takes it through this.
    pub(crate) fn serve(
        request: &[u8],
        held: &mut Option<Self>,
    ) -> Result<Vec<u8>, DocumentRefusal> {
        let mut r = Reader::new(request);
        match r.u8().map_err(|_| DocumentRefusal::MalformedRequest)? {
            OP_DOC_BEGIN => Self::begin(&mut r, held),
            OP_DOC_PUSH => Self::push(&mut r, held),
            _ => Err(DocumentRefusal::MalformedRequest),
        }
    }

    /// `OP_DOC_BEGIN`: reserve a document of the declared length, dropping
    /// whatever was held before.
    fn begin(r: &mut Reader<'_>, held: &mut Option<Self>) -> Result<Vec<u8>, DocumentRefusal> {
        let declared = r.u64().map_err(|_| DocumentRefusal::MalformedRequest)?;
        if !r.is_exhausted() || declared == 0 {
            return Err(DocumentRefusal::MalformedRequest);
        }
        // What this worker may hold is its memory ceiling's to say: a
        // document past it is refused by the reservation, not by a figure.
        let declared = usize::try_from(declared).map_err(|_| DocumentRefusal::TooLarge)?;
        *held = None;
        let mut bytes = Vec::new();
        if !fallible::reserve(&mut bytes, declared) {
            return Err(DocumentRefusal::OutOfMemory);
        }
        *held = Some(Self { declared, bytes });
        let mut w = Writer::new();
        w.u8(REPLY_DOC_BEGUN);
        Ok(w.finish())
    }

    /// `OP_DOC_PUSH`: append one chunk, answering how much has arrived.
    fn push(r: &mut Reader<'_>, held: &mut Option<Self>) -> Result<Vec<u8>, DocumentRefusal> {
        let chunk = r
            .bytes(MAX_DOCUMENT_CHUNK)
            .map_err(|_| DocumentRefusal::MalformedRequest)?;
        if !r.is_exhausted() {
            return Err(DocumentRefusal::MalformedRequest);
        }
        let document = held.as_mut().ok_or(DocumentRefusal::NotBegun)?;
        let total = document
            .bytes
            .len()
            .checked_add(chunk.len())
            .ok_or(DocumentRefusal::Overrun)?;
        if total > document.declared {
            return Err(DocumentRefusal::Overrun);
        }
        // Reserved whole at `OP_DOC_BEGIN`, so this never reallocates; it
        // is spelled fallibly all the same rather than assuming so.
        if !fallible::reserve(&mut document.bytes, chunk.len()) {
            return Err(DocumentRefusal::OutOfMemory);
        }
        document.bytes.extend_from_slice(chunk);
        let mut w = Writer::new();
        w.u8(REPLY_DOC_PUSHED);
        w.u64(document.bytes.len() as u64);
        Ok(w.finish())
    }
}

/// Declare a document of `len` bytes to the worker, dropping whatever it
/// held before.
///
/// # Errors
///
/// [`DocumentFailure`]: a length past the worker's room is refused here as
/// too large; otherwise the sandbox failed, the worker refused the length,
/// or the reply could not be believed.
fn begin_document<L: Launcher, S: tairix_log::Sink>(
    sandbox: &mut ParserSandbox<L, S>,
    len: usize,
) -> Result<(), DocumentFailure> {
    if len == 0 {
        return Err(DocumentFailure::Refused(DocumentRefusal::MalformedRequest));
    }
    if len as u64 > sandbox.document_room() {
        return Err(DocumentFailure::Refused(DocumentRefusal::TooLarge));
    }
    let mut w = Writer::refusable();
    w.u8(OP_DOC_BEGIN);
    w.u64(len as u64);
    let request = w.finish().ok_or(DocumentFailure::NoMemory)?;
    sandbox.ask(|sandbox| {
        let reply = sandbox
            .request(&request)
            .map_err(DocumentFailure::Sandbox)?;
        let mut r = Reader::new(&reply);
        match r.u8() {
            Ok(REPLY_DOC_BEGUN) if r.is_exhausted() => Ok(()),
            Ok(REPLY_ERROR) => Err(DocumentFailure::refusal(&mut r)),
            _ => Err(DocumentFailure::ReplyMalformed),
        }
    })
}

/// The room a document is pushed through: [`DOC_PUSH_OVERHEAD`] bytes for
/// the opcode and the chunk's length, then the chunk its caller puts there.
/// A chunk is sent as it lies, so a document costs one allocation however
/// many pushes it takes, and a chunk read off a file is never copied.
struct PushFrame(Vec<u8>);

impl PushFrame {
    /// Room for chunks of up to `chunk` bytes, at most
    /// [`MAX_DOCUMENT_CHUNK`]; `None` where the memory is refused.
    fn new(chunk: usize) -> Option<Self> {
        let chunk = chunk.clamp(1, MAX_DOCUMENT_CHUNK);
        tairix_util::fallible::filled(DOC_PUSH_OVERHEAD + chunk, 0u8).map(Self)
    }

    /// Where the next chunk is put.
    fn chunk(&mut self) -> &mut [u8] {
        &mut self.0[DOC_PUSH_OVERHEAD..]
    }

    /// The request carrying the first `len` bytes put in
    /// [`chunk`](Self::chunk), its header laid over the front; `None` past
    /// the room.
    fn request(&mut self, len: usize) -> Option<&[u8]> {
        let request = self.0.get_mut(..DOC_PUSH_OVERHEAD.checked_add(len)?)?;
        request[0] = OP_DOC_PUSH;
        request[1..DOC_PUSH_OVERHEAD].copy_from_slice(&crate::wire::bytes_prefix(len));
        Some(request)
    }

    /// Push the first `len` bytes put in [`chunk`](Self::chunk), and check
    /// the worker now holds exactly `sent` plus them, advancing `sent`: a
    /// worker that drops or duplicates a chunk is caught here rather than by
    /// whatever decodes the document next.
    fn push<L: Launcher, S: tairix_log::Sink>(
        &mut self,
        sandbox: &mut ParserSandbox<L, S>,
        len: usize,
        sent: &mut u64,
    ) -> Result<(), DocumentFailure> {
        let request = self
            .request(len)
            .ok_or(DocumentFailure::Refused(DocumentRefusal::MalformedRequest))?;
        let held = sandbox.ask(|sandbox| {
            let reply = sandbox.request(request).map_err(DocumentFailure::Sandbox)?;
            let mut r = Reader::new(&reply);
            match r.u8() {
                Ok(REPLY_DOC_PUSHED) => {
                    let total = r.u64().map_err(|_| DocumentFailure::ReplyMalformed)?;
                    if !r.is_exhausted() {
                        return Err(DocumentFailure::ReplyMalformed);
                    }
                    Ok(total)
                }
                Ok(REPLY_ERROR) => Err(DocumentFailure::refusal(&mut r)),
                _ => Err(DocumentFailure::ReplyMalformed),
            }
        })?;
        *sent = sent.saturating_add(len as u64);
        if held != *sent {
            return Err(DocumentFailure::ReplyMalformed);
        }
        Ok(())
    }
}

/// Send a whole document a caller already holds, in as many chunks as the
/// protocol frame requires.
///
/// The worker is left holding exactly `bytes`, and the running total it
/// answers is checked against what was sent, so a worker that quietly drops
/// or duplicates a chunk is caught here rather than by whatever decodes the
/// document next.
///
/// # Errors
///
/// [`DocumentFailure`]: the sandbox failed, the worker refused the length,
/// a reply could not be believed, or the request a chunk is sent in could
/// not be had.
pub fn send_document<L: Launcher, S: tairix_log::Sink>(
    sandbox: &mut ParserSandbox<L, S>,
    bytes: &[u8],
) -> Result<(), DocumentFailure> {
    let mut frame =
        PushFrame::new(bytes.len().min(TRANSFER_RUN)).ok_or(DocumentFailure::NoMemory)?;
    sandbox.ask(|sandbox| {
        begin_document(sandbox, bytes.len())?;
        let mut sent = 0u64;
        for chunk in bytes.chunks(TRANSFER_RUN) {
            frame.chunk()[..chunk.len()].copy_from_slice(chunk);
            frame.push(sandbox, chunk.len(), &mut sent)?;
        }
        Ok(())
    })
}

/// Why streaming a file to the worker stopped.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum UploadFailure<E> {
    /// Reading the file failed with the reader's own error.
    Read(E),
    /// The file ended before the length it was declared at.
    Shrank,
    /// There was no memory for the run it is read through.
    NoMemory,
    /// The worker refused or failed the upload.
    Document(DocumentFailure),
}

impl<E> UploadFailure<E> {
    /// Whether the upload failed for want of memory, on either side.
    #[must_use]
    pub const fn out_of_memory(&self) -> bool {
        match self {
            Self::NoMemory => true,
            Self::Document(failure) => failure.out_of_memory(),
            Self::Read(_) | Self::Shrank => false,
        }
    }
}

impl<E> Unbelieved for UploadFailure<E> {
    fn unbelieved(&self) -> bool {
        matches!(self, Self::Document(failure) if failure.unbelieved())
    }
}

impl<E: core::fmt::Display> core::fmt::Display for UploadFailure<E> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Read(err) => write!(f, "it could not be read ({err})"),
            Self::Shrank => f.write_str("it grew shorter as it was read"),
            Self::NoMemory => f.write_str("there is not enough memory to hand it over"),
            Self::Document(failure) => write!(f, "it could not be handed over ({failure})"),
        }
    }
}

impl<E> From<DocumentFailure> for UploadFailure<E> {
    fn from(failure: DocumentFailure) -> Self {
        Self::Document(failure)
    }
}

/// Stream a file of `length` bytes to the worker without holding it whole:
/// `read_at(offset, into)` fills a run of at most a fixed upload run from the
/// file, and each run is pushed and counted as it arrives.
///
/// # Errors
///
/// [`UploadFailure`]: the reader failed, the file shrank beneath the
/// upload, the run could not be held, or the worker refused or failed it.
pub fn upload_document<L, S, E>(
    sandbox: &mut ParserSandbox<L, S>,
    length: usize,
    mut read_at: impl FnMut(u64, &mut [u8]) -> Result<usize, E>,
) -> Result<(), UploadFailure<E>>
where
    L: Launcher,
    S: tairix_log::Sink,
{
    let mut frame = PushFrame::new(length.min(TRANSFER_RUN)).ok_or(UploadFailure::NoMemory)?;
    sandbox.ask(|sandbox| {
        begin_document(sandbox, length)?;
        let mut sent = 0u64;
        while sent < length as u64 {
            let left = usize::try_from(length as u64 - sent).unwrap_or(usize::MAX);
            let run = frame.chunk();
            let want = left.min(run.len());
            let got = read_at(sent, &mut run[..want]).map_err(UploadFailure::Read)?;
            if got == 0 {
                return Err(UploadFailure::Shrank);
            }
            frame.push(sandbox, got.min(want), &mut sent)?;
        }
        Ok(())
    })
}

/// A client's failure to have a request of this worker answered: the
/// worker's own typed refusal, or a reply that cannot be believed. Each
/// protocol says which failure a refusal code is; reading a reply is written
/// once, here.
pub(crate) trait ReplyFailure: Sized {
    /// A reply that breaks its grammar.
    const MALFORMED: Self;

    /// The failure refusal `code` is, or `None` for a code the protocol has
    /// no refusal for.
    fn refused(code: u8) -> Option<Self>;

    /// The refusal an error reply carries, `r` just past its tag: one known
    /// code and nothing after it, or the reply cannot be believed.
    fn refusal(r: &mut Reader<'_>) -> Self {
        match r.u8().ok().and_then(Self::refused) {
            Some(failure) if r.is_exhausted() => failure,
            _ => Self::MALFORMED,
        }
    }

    /// Read the tag a reply opens with: `expected` continues, an error reply
    /// is its refusal, and anything else cannot be believed.
    fn expect_tag(r: &mut Reader<'_>, expected: u8) -> Result<(), Self> {
        match r.u8() {
            Ok(tag) if tag == expected => Ok(()),
            Ok(REPLY_ERROR) => Err(Self::refusal(r)),
            _ => Err(Self::MALFORMED),
        }
    }

    /// Read a reply's boolean field, refusing any byte that is not one.
    fn flag(r: &mut Reader<'_>) -> Result<bool, Self> {
        match r.u8() {
            Ok(0) => Ok(false),
            Ok(1) => Ok(true),
            _ => Err(Self::MALFORMED),
        }
    }
}

impl ReplyFailure for DocumentFailure {
    const MALFORMED: Self = Self::ReplyMalformed;

    fn refused(code: u8) -> Option<Self> {
        DocumentRefusal::from_wire(code).map(Self::Refused)
    }
}

impl ReplyFailure for ViewFailure {
    const MALFORMED: Self = Self::ReplyMalformed;

    fn refused(code: u8) -> Option<Self> {
        ViewRefusal::from_wire(code).map(Self::Refused)
    }
}

// ---------------------------------------------------------------------
// Document viewing
// ---------------------------------------------------------------------

/// Largest page, in pixels, a view may hold decoded.
///
/// A fixed containment bound, not a growable capacity, and deliberately set
/// by what a viewer must be able to *open* rather than by what a particular
/// machine can afford: sixty-four megapixels sits above the top of the
/// current 35 mm camera range, so no photograph a user owns is refused for
/// being a photograph. What a small machine can actually hold is enforced
/// where it belongs — the decode allocates fallibly and answers
/// [`ViewRefusal::Unrenderable`] when the memory is not there — rather than
/// by a ceiling a larger machine would outgrow.
pub const MAX_VIEW_DECODE_PIXELS: u64 = 8192 * 8192;

/// Per-axis ceiling `DecodeLimits` is given alongside
/// [`MAX_VIEW_DECODE_PIXELS`], which format decoders require because a
/// declared width or height is weighed before the pixel count is computed.
///
/// Deliberately far above any single axis a picture has, because a
/// panorama is legitimately long and thin and the pixel-count bound is the
/// one that should decide: capping an axis at a plausible-looking figure
/// would refuse a 100000×600 stitch that costs a fraction of the budget.
const MAX_VIEW_DECODE_SIDE: u32 = 1 << 24;

/// Largest size, in bytes, a view decode's progressive JPEG coefficient
/// store may occupy.
///
/// The store of a 4:2:0 frame as large as the view's pixel bound, for the
/// reason [`MAX_WALLPAPER_PROGRESSIVE_COEFFICIENT_BYTES`] sets out.
pub(crate) const MAX_VIEW_PROGRESSIVE_COEFFICIENT_BYTES: u64 =
    MAX_VIEW_DECODE_PIXELS.saturating_mul(PROGRESSIVE_420_BYTES_PER_PIXEL);

/// View opcodes.
const OP_VIEW_OPEN: u8 = 7;
const OP_VIEW_PAGE: u8 = 8;
const OP_VIEW_RENDER: u8 = 9;
const OP_VIEW_BAND: u8 = 10;
const OP_VIEW_RELEASE: u8 = 11;

/// View success reply tags.
const REPLY_VIEW_OPENED: u8 = 7;
const REPLY_VIEW_PAGE: u8 = 8;
const REPLY_VIEW_RENDERED: u8 = 9;
const REPLY_VIEW_BAND: u8 = 10;
const REPLY_VIEW_RELEASED: u8 = 11;

/// View refusal wire codes.
const REFUSAL_VIEW_MALFORMED_REQUEST: u8 = 1;
const REFUSAL_VIEW_NO_DOCUMENT: u8 = 2;
const REFUSAL_VIEW_UNSUPPORTED_FORMAT: u8 = 3;
const REFUSAL_VIEW_MALFORMED_DOCUMENT: u8 = 4;
const REFUSAL_VIEW_NOT_OPEN: u8 = 5;
const REFUSAL_VIEW_NO_SUCH_PAGE: u8 = 6;
const REFUSAL_VIEW_NO_PAGE_DECODED: u8 = 7;
const REFUSAL_VIEW_NO_RENDER: u8 = 8;
const REFUSAL_VIEW_BAND_OUT_OF_RANGE: u8 = 9;
const REFUSAL_VIEW_UNRENDERABLE: u8 = 10;
const REFUSAL_VIEW_TOO_LARGE: u8 = 11;

/// Why the service refused a view request, carried typed over the wire.
///
/// A viewer draws the reason it was given, so these are the vocabulary a
/// user is shown: each says something different about what to do next.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ViewRefusal {
    /// The request payload violated its grammar, or named geometry outside
    /// the page or over [`MAX_DESTINATION_WIDTH`]/[`MAX_DESTINATION_HEIGHT`].
    MalformedRequest,
    /// `OP_VIEW_OPEN` arrived with no complete document uploaded.
    NoDocument,
    /// The document is not a format this service's decoders recognise, or
    /// the format named is not one it holds.
    UnsupportedFormat,
    /// The bytes are the recognised format but its structure will not read,
    /// or the page asked for will not decode.
    MalformedDocument,
    /// A request that needs an open document arrived before `OP_VIEW_OPEN`
    /// succeeded, or after `OP_VIEW_RELEASE` dropped the one that had.
    NotOpen,
    /// The page index named is past the last entry the container holds.
    NoSuchPage,
    /// A render arrived before any page had been decoded.
    NoPageDecoded,
    /// A band arrived with no render set up, or after a page change dropped
    /// the one that had.
    NoRender,
    /// A band named an empty range, or one reaching past the render's
    /// destination height.
    BandOutOfRange,
    /// A buffer the decode or the render needed could not be allocated, or
    /// the held page could not be drawn into the requested band.
    Unrenderable,
    /// The document, or the page asked for, declares more pixels than a
    /// view will decode.
    ///
    /// Told apart from [`MalformedDocument`](Self::MalformedDocument)
    /// because a user can act on it and it says nothing is wrong with
    /// their file: the picture is real and simply larger than this viewer
    /// opens.
    TooLarge,
}

impl ViewRefusal {
    const fn to_wire(self) -> u8 {
        match self {
            Self::MalformedRequest => REFUSAL_VIEW_MALFORMED_REQUEST,
            Self::NoDocument => REFUSAL_VIEW_NO_DOCUMENT,
            Self::UnsupportedFormat => REFUSAL_VIEW_UNSUPPORTED_FORMAT,
            Self::MalformedDocument => REFUSAL_VIEW_MALFORMED_DOCUMENT,
            Self::NotOpen => REFUSAL_VIEW_NOT_OPEN,
            Self::NoSuchPage => REFUSAL_VIEW_NO_SUCH_PAGE,
            Self::NoPageDecoded => REFUSAL_VIEW_NO_PAGE_DECODED,
            Self::NoRender => REFUSAL_VIEW_NO_RENDER,
            Self::BandOutOfRange => REFUSAL_VIEW_BAND_OUT_OF_RANGE,
            Self::Unrenderable => REFUSAL_VIEW_UNRENDERABLE,
            Self::TooLarge => REFUSAL_VIEW_TOO_LARGE,
        }
    }

    const fn from_wire(raw: u8) -> Option<Self> {
        match raw {
            REFUSAL_VIEW_MALFORMED_REQUEST => Some(Self::MalformedRequest),
            REFUSAL_VIEW_NO_DOCUMENT => Some(Self::NoDocument),
            REFUSAL_VIEW_UNSUPPORTED_FORMAT => Some(Self::UnsupportedFormat),
            REFUSAL_VIEW_MALFORMED_DOCUMENT => Some(Self::MalformedDocument),
            REFUSAL_VIEW_NOT_OPEN => Some(Self::NotOpen),
            REFUSAL_VIEW_NO_SUCH_PAGE => Some(Self::NoSuchPage),
            REFUSAL_VIEW_NO_PAGE_DECODED => Some(Self::NoPageDecoded),
            REFUSAL_VIEW_NO_RENDER => Some(Self::NoRender),
            REFUSAL_VIEW_BAND_OUT_OF_RANGE => Some(Self::BandOutOfRange),
            REFUSAL_VIEW_UNRENDERABLE => Some(Self::Unrenderable),
            REFUSAL_VIEW_TOO_LARGE => Some(Self::TooLarge),
            _ => None,
        }
    }
}

impl core::fmt::Display for ViewRefusal {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::MalformedRequest => f.write_str("malformed view request"),
            Self::NoDocument => f.write_str("no complete document has been uploaded"),
            Self::UnsupportedFormat => f.write_str("document is not a recognised format"),
            Self::MalformedDocument => f.write_str("document failed to decode"),
            Self::NotOpen => f.write_str("no document is open"),
            Self::NoSuchPage => f.write_str("the document holds no such page"),
            Self::NoPageDecoded => f.write_str("no page has been decoded"),
            Self::NoRender => f.write_str("no render is set up"),
            Self::BandOutOfRange => f.write_str("view band is out of range"),
            Self::Unrenderable => f.write_str("page could not be drawn into its band"),
            Self::TooLarge => f.write_str("picture is larger than this viewer opens"),
        }
    }
}

/// Typed failure a view request can report.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ViewFailure {
    /// The sandbox itself failed (crash, launch failure, oversize).
    Sandbox(SandboxError),
    /// Uploading the document failed.
    Document(DocumentFailure),
    /// The worker refused the request with the carried typed reason.
    Refused(ViewRefusal),
    /// The worker's reply violated the reply grammar or lied about its
    /// geometry: it cannot be believed, so the caller gets nothing
    /// (fail closed).
    ReplyMalformed,
    /// The document names lettering no installed font can furnish.
    FontsUnavailable,
    /// There was no memory here for the request or its answer.
    NoMemory,
}

impl Unbelieved for ViewFailure {
    fn unbelieved(&self) -> bool {
        match self {
            Self::ReplyMalformed => true,
            Self::Document(upload) => upload.unbelieved(),
            Self::Sandbox(_) | Self::Refused(_) | Self::FontsUnavailable | Self::NoMemory => false,
        }
    }
}

impl core::fmt::Display for ViewFailure {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Sandbox(inner) => write!(f, "parser sandbox failed: {inner}"),
            Self::Document(inner) => write!(f, "document upload failed: {inner}"),
            Self::Refused(refusal) => write!(f, "worker refused: {refusal}"),
            Self::ReplyMalformed => f.write_str("worker reply violated the reply grammar"),
            Self::FontsUnavailable => f.write_str("no installed font can draw this lettering"),
            Self::NoMemory => f.write_str("there is not enough memory to show it"),
        }
    }
}

/// What a container declares about its entries as a whole, as
/// [`open_view`] answers it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ViewDocument {
    /// The format the document's header identifies.
    pub format: ViewFormat,
    /// Whether the entries are frames to play or pages to choose between.
    pub animated: bool,
    /// How many times an animation asks to be played; `None` for ever, and
    /// always `None` for a page container, which is not played at all.
    pub loop_count: Option<u32>,
    /// How many entries the container holds; `1` for a still picture.
    pub count: u32,
    /// The width of the picture the container is: an animation's canvas, a
    /// still picture's own, or a page container's largest page.
    pub width: u32,
    /// The height of the picture the container is; see [`Self::width`].
    pub height: u32,
}

/// One decoded page of the open document, as [`select_page`] answers it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ViewPage {
    /// The entry's zero-based position in the container.
    pub index: u32,
    /// The decoded page's own width, which a page container's pages differ
    /// in and an animation's frames do not.
    pub width: u32,
    /// The decoded page's own height; see [`Self::width`].
    pub height: u32,
    /// How long the container asks for this frame to be shown, in
    /// nanoseconds; `0` where it declares nothing.
    pub delay_ns: u64,
}

/// What a document a view opens is.
///
/// The raster registry plus the vector format, because a viewer opens both
/// and [`tairix_image::ImageFormat`] is a registry of formats that decode
/// to a fixed grid of pixels — an entry it could not decode would be a name
/// with nothing behind it. This is that registry's superset, owned by the
/// protocol that needs it, and the wire byte is its own.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ViewFormat {
    /// Portable Network Graphics.
    Png,
    /// JPEG, baseline or progressive.
    Jpeg,
    /// Graphics Interchange Format, still or animated.
    Gif,
    /// Windows bitmap.
    Bmp,
    /// Windows icon or cursor: a directory of entries.
    Ico,
    /// RISC OS sprite area, which carries no signature: recognised by the
    /// length its header states, or named.
    Sprite,
    /// Tag Image File Format: a document of pages.
    Tiff,
    /// WEBP, still or animated.
    Webp,
    /// Scalable vector artwork, which has no pixels of its own: a render
    /// rasterises it afresh at whatever extent it asks for.
    Svg,
    /// OpenRaster: layers, shown composed and edited one by one.
    OpenRaster,
}

impl ViewFormat {
    /// The raster format this names, or `None` for the vector one.
    #[must_use]
    pub const fn raster(self) -> Option<ImageFormat> {
        match self {
            Self::Png => Some(ImageFormat::Png),
            Self::Jpeg => Some(ImageFormat::Jpeg),
            Self::Gif => Some(ImageFormat::Gif),
            Self::Bmp => Some(ImageFormat::Bmp),
            Self::Ico => Some(ImageFormat::Ico),
            Self::Sprite => Some(ImageFormat::Sprite),
            Self::Tiff => Some(ImageFormat::Tiff),
            Self::Webp => Some(ImageFormat::Webp),
            Self::OpenRaster => Some(ImageFormat::OpenRaster),
            Self::Svg => None,
        }
    }

    /// What `format` is called here, or `None` for a raster format the
    /// decoding crate has grown and this protocol has not.
    ///
    /// A document this service could decode but could not *name* to its
    /// caller is refused rather than labelled as some other format.
    #[must_use]
    pub const fn from_raster(format: ImageFormat) -> Option<Self> {
        match format {
            ImageFormat::Png => Some(Self::Png),
            ImageFormat::Jpeg => Some(Self::Jpeg),
            ImageFormat::Gif => Some(Self::Gif),
            ImageFormat::Bmp => Some(Self::Bmp),
            ImageFormat::Ico => Some(Self::Ico),
            ImageFormat::Sprite => Some(Self::Sprite),
            ImageFormat::Tiff => Some(Self::Tiff),
            ImageFormat::Webp => Some(Self::Webp),
            ImageFormat::OpenRaster => Some(Self::OpenRaster),
            _ => None,
        }
    }

    /// This format's wire byte, which is never zero — that byte is what
    /// asks the service to read the document's own signature instead.
    pub(crate) const fn to_wire(self) -> u8 {
        match self {
            Self::Png => 1,
            Self::Jpeg => 2,
            Self::Gif => 3,
            Self::Bmp => 4,
            Self::Ico => 5,
            Self::Sprite => 6,
            Self::Tiff => 7,
            Self::Webp => 8,
            Self::Svg => 9,
            Self::OpenRaster => 10,
        }
    }

    /// The format `raw` names, `None` for the zero byte and for any byte
    /// this protocol does not define.
    pub(crate) const fn from_wire(raw: u8) -> Option<Self> {
        match raw {
            1 => Some(Self::Png),
            2 => Some(Self::Jpeg),
            3 => Some(Self::Gif),
            4 => Some(Self::Bmp),
            5 => Some(Self::Ico),
            6 => Some(Self::Sprite),
            7 => Some(Self::Tiff),
            8 => Some(Self::Webp),
            9 => Some(Self::Svg),
            10 => Some(Self::OpenRaster),
            _ => None,
        }
    }
}

/// The open document a worker holds between `OP_VIEW_OPEN` and
/// `OP_VIEW_RELEASE`.
struct ViewSession {
    backing: ViewBacking,
    /// Which rectangle of the picture is drawn onto what, as the most
    /// recent `OP_VIEW_RENDER` set it up. Dropped when the page changes,
    /// because a rectangle of the old page describes nothing of the new one.
    render: Option<ViewRender>,
}

/// What the open document is made of, and therefore what a band draws from.
///
/// The wire is one shape over both — open, page, render, band — because a
/// viewer's own model is: the difference is only whether a page is decoded
/// once into pixels or rasterised afresh at each extent.
#[allow(
    clippy::large_enum_variant,
    reason = "one of these exists per worker and is moved once, at open; boxing the walk would buy nothing and would add an infallible allocation to a path that otherwise reserves fallibly"
)]
enum ViewBacking {
    /// A raster container, walked page by page.
    ///
    /// The walk owns the document rather than borrowing it, which is what
    /// lets a worker hold both across requests: an animation's frames
    /// composite onto a retained canvas, so a walk that had to be rebuilt
    /// per request would re-composite every frame before the one asked for.
    ///
    /// The decoded page is held inside the walk, not copied out beside it,
    /// so a band draws the page the walk already has rather than a second
    /// copy of it.
    Raster(Sequence<Vec<u8>>),
    /// A vector drawing, held decoded.
    ///
    /// One page, and no pixels: a band rasterises the contours straight
    /// into the rectangle it answers, so zooming costs the window rather
    /// than the magnification and every zoom level is drawn at full
    /// precision instead of resampled from one.
    Vector {
        drawing: SvgImage,
        /// The pixel extent the document's own coordinate box declares:
        /// what "actual size" means for a picture that has no pixels.
        extent: (u32, u32),
        /// Whether `OP_VIEW_PAGE` has selected the one page, so a render
        /// before it is refused exactly as it is for a raster container.
        selected: bool,
    },
}

/// Where a render reads and how large it draws.
///
/// One shape for both backings, and the shape a *zoom* actually has: the
/// picture scaled to `extent`, and the rectangle of that scaling the caller
/// is showing. Naming an integer rectangle of the page instead would
/// quantise panning to the zoom factor — at eight times, the picture would
/// jump eight screen pixels per step — and would have nothing to say at all
/// about a drawing that has no pixels to take a rectangle of.
#[derive(Copy, Clone, Debug)]
struct ViewRender {
    /// The extent the whole picture is scaled to. Never allocated.
    extent: (u32, u32),
    /// The rectangle of that scaling this render draws.
    window: Region,
}

impl ImageRenderService {
    /// Route a view request to the op it names.
    fn dispatch_view(&mut self, request: &[u8]) -> Result<Vec<u8>, ViewRefusal> {
        let mut r = Reader::new(request);
        let op = r.u8().map_err(|_| ViewRefusal::MalformedRequest)?;
        match op {
            OP_VIEW_OPEN => self.handle_view_open(&mut r),
            OP_VIEW_PAGE => self.handle_view_page(&mut r),
            OP_VIEW_RENDER => self.handle_view_render(&mut r),
            OP_VIEW_BAND => self.handle_view_band(&mut r),
            OP_VIEW_RELEASE => self.handle_view_release(&mut r),
            _ => Err(ViewRefusal::MalformedRequest),
        }
    }

    /// `OP_VIEW_OPEN`: validate the uploaded document's structure and
    /// answer what it declares, decoding no pixels.
    fn handle_view_open(&mut self, r: &mut Reader<'_>) -> Result<Vec<u8>, ViewRefusal> {
        let named = r.u8().map_err(|_| ViewRefusal::MalformedRequest)?;
        if !r.is_exhausted() {
            return Err(ViewRefusal::MalformedRequest);
        }
        let format = match named {
            0 => None,
            raw => Some(ViewFormat::from_wire(raw).ok_or(ViewRefusal::MalformedRequest)?),
        };
        let held = self
            .document
            .as_ref()
            .filter(|document| document.is_complete())
            .ok_or(ViewRefusal::NoDocument)?;
        self.view = None;
        // Nothing the raster sniff recognises opens with `<` or whitespace,
        // so a document it does not recognise is either the vector format or
        // nothing this service reads.
        let vector = match format {
            Some(format) => format.raster().is_none(),
            None => tairix_image::sniff(&held.bytes).is_none(),
        };
        let (opened, backing) = if vector {
            // Decoded from a *borrow*, so a document that turns out to need
            // glyphs is still held when the host supplies them and asks
            // again — an upload is never repeated for the second round.
            match open_vector(&held.bytes, &self.fonts)? {
                Opened::FontsNeeded(wants) => return Ok(encode_fonts_needed(&wants)),
                Opened::Document(document) => {
                    self.document = None;
                    *document
                }
            }
        } else {
            // Taken rather than borrowed: the backing owns the document
            // from here, so the bytes are never held twice.
            let document = self.document.take().ok_or(ViewRefusal::NoDocument)?;
            match open_raster(format, document.bytes)? {
                Opened::Document(opened) => *opened,
                // A raster document asks for no glyphs, so the branch the
                // vector path needs cannot arise here.
                Opened::FontsNeeded(_) => return Err(ViewRefusal::MalformedDocument),
            }
        };
        // Everything the reply needs is settled before the view is
        // installed, so a refusal here cannot leave a document open that
        // the caller has been told did not open.
        self.view = Some(ViewSession {
            backing,
            render: None,
        });
        let mut w = Writer::new();
        w.u8(REPLY_VIEW_OPENED);
        w.u8(opened.format.to_wire());
        w.u8(u8::from(opened.animated));
        w.u8(u8::from(opened.loop_count.is_some()));
        w.u32(opened.loop_count.unwrap_or(0));
        w.u32(opened.count);
        w.u32(opened.width);
        w.u32(opened.height);
        Ok(w.finish())
    }

    /// `OP_VIEW_PAGE`: decode the entry at the named index and hold it.
    fn handle_view_page(&mut self, r: &mut Reader<'_>) -> Result<Vec<u8>, ViewRefusal> {
        let index = r.u32().map_err(|_| ViewRefusal::MalformedRequest)?;
        if !r.is_exhausted() {
            return Err(ViewRefusal::MalformedRequest);
        }
        let view = self.view.as_mut().ok_or(ViewRefusal::NotOpen)?;
        // A rectangle of the page being replaced describes nothing of the
        // one replacing it, so the render goes before the decode rather
        // than being left to be validated against the wrong geometry.
        view.render = None;
        let page = match &mut view.backing {
            ViewBacking::Raster(sequence) => {
                let frame = sequence
                    .page(index)
                    .map_err(|err| view_decode_refusal(&err))?
                    .ok_or(ViewRefusal::NoSuchPage)?;
                ViewPage {
                    index: frame.index(),
                    width: frame.width(),
                    height: frame.height(),
                    delay_ns: frame.delay_ns(),
                }
            }
            ViewBacking::Vector {
                extent, selected, ..
            } => {
                if index != 0 {
                    return Err(ViewRefusal::NoSuchPage);
                }
                // A drawing is decoded once at open, so selecting its one
                // page decodes nothing; the flag is what keeps the state
                // machine the same shape a raster container's is.
                *selected = true;
                ViewPage {
                    index: 0,
                    width: extent.0,
                    height: extent.1,
                    delay_ns: 0,
                }
            }
        };
        let mut w = Writer::new();
        w.u8(REPLY_VIEW_PAGE);
        w.u32(page.index);
        w.u32(page.width);
        w.u32(page.height);
        w.u64(page.delay_ns);
        Ok(w.finish())
    }

    /// `OP_VIEW_RENDER`: fix which rectangle of which scaling of the held
    /// page is drawn, and answer the band size a reply can carry. Nothing
    /// is drawn yet.
    fn handle_view_render(&mut self, r: &mut Reader<'_>) -> Result<Vec<u8>, ViewRefusal> {
        let extent = (
            r.u32().map_err(|_| ViewRefusal::MalformedRequest)?,
            r.u32().map_err(|_| ViewRefusal::MalformedRequest)?,
        );
        let window = Region {
            x: r.u32().map_err(|_| ViewRefusal::MalformedRequest)?,
            y: r.u32().map_err(|_| ViewRefusal::MalformedRequest)?,
            width: r.u32().map_err(|_| ViewRefusal::MalformedRequest)?,
            height: r.u32().map_err(|_| ViewRefusal::MalformedRequest)?,
        };
        if !r.is_exhausted() || !renderable(extent, window) {
            return Err(ViewRefusal::MalformedRequest);
        }
        let view = self.view.as_mut().ok_or(ViewRefusal::NotOpen)?;
        if !view.backing.has_page() {
            return Err(ViewRefusal::NoPageDecoded);
        }
        view.render = Some(ViewRender { extent, window });
        let mut w = Writer::new();
        w.u8(REPLY_VIEW_RENDERED);
        w.u32(rows_per_band(window.width));
        Ok(w.finish())
    }

    /// `OP_VIEW_BAND`: draw and answer exactly the requested rows of the
    /// window the render most recently set up.
    fn handle_view_band(&self, r: &mut Reader<'_>) -> Result<Vec<u8>, ViewRefusal> {
        let first_row = r.u32().map_err(|_| ViewRefusal::MalformedRequest)?;
        let rows = r.u32().map_err(|_| ViewRefusal::MalformedRequest)?;
        if !r.is_exhausted() {
            return Err(ViewRefusal::MalformedRequest);
        }
        let view = self.view.as_ref().ok_or(ViewRefusal::NotOpen)?;
        let render = view.render.ok_or(ViewRefusal::NoRender)?;
        let last = first_row
            .checked_add(rows)
            .ok_or(ViewRefusal::BandOutOfRange)?;
        // Bounded by what a reply frame carries as well as by the window:
        // a taller band would be drawn in full and only then found to be
        // unsendable.
        if rows == 0 || last > render.window.height || rows > rows_per_band(render.window.width) {
            return Err(ViewRefusal::BandOutOfRange);
        }
        let band = Region {
            x: render.window.x,
            y: render.window.y.saturating_add(first_row),
            width: render.window.width,
            height: rows,
        };
        let mut pixels = vec![0u8; pixel_buffer_len(render.window.width, rows)];
        view.backing.draw(render.extent, band, &mut pixels)?;
        let mut w = Writer::new();
        w.u8(REPLY_VIEW_BAND);
        w.u32(first_row);
        w.u32(rows);
        w.bytes(&pixels);
        Ok(w.finish())
    }

    /// `OP_VIEW_RELEASE`: drop the open document and everything decoded
    /// from it. Always succeeds, whether or not anything was held.
    fn handle_view_release(&mut self, r: &mut Reader<'_>) -> Result<Vec<u8>, ViewRefusal> {
        if !r.is_exhausted() {
            return Err(ViewRefusal::MalformedRequest);
        }
        self.view = None;
        self.document = None;
        let mut w = Writer::new();
        w.u8(REPLY_VIEW_RELEASED);
        Ok(w.finish())
    }
}

/// Whether `window` lies wholly inside a `width`×`height` rectangle and is
/// not empty.
fn covers(window: Region, width: u32, height: u32) -> bool {
    window.width != 0
        && window.height != 0
        && window
            .x
            .checked_add(window.width)
            .is_some_and(|right| right <= width)
        && window
            .y
            .checked_add(window.height)
            .is_some_and(|bottom| bottom <= height)
}

/// Whether a render may draw `window` of a picture scaled to `extent`.
///
/// The window is what is actually allocated and sent, so it is held to the
/// destination bounds. The extent is never allocated — it is only a ratio
/// the drawing is read through — so what bounds it is the largest drawing
/// the shared rasteriser places exactly: past that a vector's contours
/// would be clamped and the picture silently distorted, and one shape of
/// request takes one bound whichever backing answers it.
fn renderable(extent: (u32, u32), window: Region) -> bool {
    extent.0 <= MAX_DRAWING_EXTENT
        && extent.1 <= MAX_DRAWING_EXTENT
        && window.width <= MAX_DESTINATION_WIDTH
        && window.height <= MAX_DESTINATION_HEIGHT
        && covers(window, extent.0, extent.1)
}

impl ViewBacking {
    /// Whether a page has been selected, so a render has something to
    /// describe a rectangle of.
    fn has_page(&self) -> bool {
        match self {
            Self::Raster(sequence) => sequence.current().is_some(),
            Self::Vector { selected, .. } => *selected,
        }
    }

    /// Draw `band` of the held page scaled to `extent` into `out`, which
    /// holds exactly the band's straight-alpha RGBA8 pixels.
    fn draw(&self, extent: (u32, u32), band: Region, out: &mut [u8]) -> Result<(), ViewRefusal> {
        match self {
            Self::Raster(sequence) => {
                let page = sequence.current().ok_or(ViewRefusal::NoPageDecoded)?;
                let source = Rgba8Image::new(page.width(), page.height(), page.pixels())
                    .map_err(|_| ViewRefusal::Unrenderable)?;
                resample_window(&source, source.whole(), extent.0, extent.1, band, out)
                    .map_err(|_| ViewRefusal::Unrenderable)
            }
            Self::Vector { drawing, .. } => {
                let mut drawn = false;
                let surface = Surface::layered_window(
                    extent,
                    band,
                    tairix_raster::layer_count(drawing.nodes()),
                    |surface, over| {
                        drawn = surface.draw_artwork_over(over, drawing.nodes(), drawing.design());
                    },
                )
                .filter(|_| drawn)
                .ok_or(ViewRefusal::Unrenderable)?;
                write_straight_alpha(&surface, out)
                    .then_some(())
                    .ok_or(ViewRefusal::Unrenderable)
            }
        }
    }
}

/// Open `bytes` as a raster container, answering what it declares and the
/// walk that reads it.
fn open_raster(format: Option<ViewFormat>, bytes: Vec<u8>) -> Result<Opened, ViewRefusal> {
    let limits = view_limits();
    let sequence = match format.and_then(ViewFormat::raster) {
        Some(format) => Sequence::open_as(format, bytes, &limits),
        None => Sequence::open(bytes, &limits),
    }
    .map_err(|err| view_decode_refusal(&err))?;
    let info = sequence.info();
    let (animated, loop_count) = match info.kind() {
        SequenceKind::Animation { loop_count } => (true, loop_count),
        SequenceKind::Pages => (false, None),
        // A container shape this protocol cannot describe is refused
        // rather than reported as one of the two it can.
        _ => return Err(ViewRefusal::UnsupportedFormat),
    };
    let opened = ViewDocument {
        format: ViewFormat::from_raster(info.format()).ok_or(ViewRefusal::UnsupportedFormat)?,
        animated,
        loop_count,
        count: info.count(),
        width: info.width(),
        height: info.height(),
    };
    Ok(Opened::Document(Box::new((
        opened,
        ViewBacking::Raster(sequence),
    ))))
}

/// Open `bytes` as a vector drawing, answering what it declares and the
/// drawing a render rasterises.
///
/// Decoded to its own proportions rather than letter-boxed into a square,
/// so a render fills whatever rectangle it is given at the design grid's
/// full precision on both axes.
fn open_vector(bytes: &[u8], fonts: &FontTable) -> Result<Opened, ViewRefusal> {
    let mut provider = TableFonts::new(fonts);
    let decoded = tairix_svg::decode(bytes, tairix_svg::Viewport::Natural, &mut provider);
    let wants = provider.into_wants();
    if !wants.is_empty() {
        return Ok(Opened::FontsNeeded(wants));
    }
    let drawing = decoded.map_err(|err| {
        if unrecognised_svg(err) {
            ViewRefusal::UnsupportedFormat
        } else {
            ViewRefusal::MalformedDocument
        }
    })?;
    let extent = vector_extent(&drawing).ok_or(ViewRefusal::TooLarge)?;
    let opened = ViewDocument {
        format: ViewFormat::Svg,
        animated: false,
        loop_count: None,
        count: 1,
        width: extent.0,
        height: extent.1,
    };
    Ok(Opened::Document(Box::new((
        opened,
        ViewBacking::Vector {
            drawing,
            extent,
            selected: false,
        },
    ))))
}

/// What opening a document came to: the document, or the glyph geometry the
/// host must supply before it can be read.
enum Opened {
    /// The opened document and the backing a render draws from. Boxed
    /// because a decoded raster sequence dwarfs the other variant, and an
    /// open is not on any path where one pointer hop matters.
    Document(Box<(ViewDocument, ViewBacking)>),
    /// The glyph geometry the host must supply.
    FontsNeeded(FontWants),
}

/// The pixel extent a drawing's own coordinate box declares: what "actual
/// size" means for a picture that has no pixels.
///
/// One user unit is one pixel, which is what the format's own `width` and
/// `height` mean when a document states them and the reading every renderer
/// takes of a bare `viewBox`. `None` for a box no render could ever be
/// asked for, which is the honest answer: an extent past what the
/// rasteriser places exactly is not a size, and reporting a clamped one
/// would tell a viewer the drawing is a shape it is not.
fn vector_extent(drawing: &SvgImage) -> Option<(u32, u32)> {
    let (width, height) = drawing.source_extent();
    Some((round_extent(width)?, round_extent(height)?))
}

/// A positive, finite user-unit length as a pixel count of at least one,
/// or `None` past what a render may be asked for.
fn round_extent(value: f64) -> Option<u32> {
    if !value.is_finite() || value <= 0.0 || value > f64::from(MAX_DRAWING_EXTENT) {
        return None;
    }
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "held above zero and to `MAX_DRAWING_EXTENT` on the line above, so the rounded value is one a render may name"
    )]
    let pixels = (value + 0.5) as u32;
    Some(pixels.max(1))
}

/// The limits a viewed document's pages are decoded under.
fn view_limits() -> DecodeLimits {
    DecodeLimits::new(
        MAX_VIEW_DECODE_SIDE,
        MAX_VIEW_DECODE_SIDE,
        MAX_VIEW_DECODE_PIXELS,
        MAX_VIEW_PROGRESSIVE_COEFFICIENT_BYTES,
    )
}

/// What a decoder's error amounts to for whoever asked, told apart so each
/// states the reason the user is actually looking at.
///
/// These are genuinely different answers: a file of no format here, an
/// unreadable one, a real picture too big for the bound, and a machine that
/// could not hold one it would otherwise have decoded. Folding a picture that
/// is too large into "damaged" would tell a user their photograph is broken
/// when it is only large.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum DecodeVerdict {
    Unsupported,
    Damaged,
    TooLarge,
    OutOfMemory,
}

impl DecodeVerdict {
    pub(crate) const fn of(err: &DecodeError) -> Self {
        match err {
            DecodeError::UnknownFormat => Self::Unsupported,
            DecodeError::OutOfMemory => Self::OutOfMemory,
            DecodeError::WidthExceedsLimit
            | DecodeError::HeightExceedsLimit
            | DecodeError::PixelCountExceedsLimit
            | DecodeError::DimensionsOverflow
            | DecodeError::JpegProgressiveCoefficientStoreExceedsLimit => Self::TooLarge,
            _ => Self::Damaged,
        }
    }
}

/// The icon refusal a decoder's error is.
const fn icon_decode_refusal(err: &DecodeError) -> IconRefusal {
    match DecodeVerdict::of(err) {
        DecodeVerdict::Unsupported => IconRefusal::UnsupportedFormat,
        DecodeVerdict::Damaged => IconRefusal::MalformedImage,
        DecodeVerdict::TooLarge => IconRefusal::TooLarge,
        DecodeVerdict::OutOfMemory => IconRefusal::Unrenderable,
    }
}

/// The view refusal a decoder's error is.
const fn view_decode_refusal(err: &DecodeError) -> ViewRefusal {
    match DecodeVerdict::of(err) {
        DecodeVerdict::Unsupported => ViewRefusal::UnsupportedFormat,
        DecodeVerdict::Damaged => ViewRefusal::MalformedDocument,
        DecodeVerdict::TooLarge => ViewRefusal::TooLarge,
        DecodeVerdict::OutOfMemory => ViewRefusal::Unrenderable,
    }
}

/// Open the document already uploaded to the worker, answering what it
/// declares about its entries.
///
/// `format` names the format to read the document as, in place of
/// recognising it from its content. That is how a caller reaches a typed
/// document [`tairix_image::sniff`] does not recognise — a RISC OS sprite area
/// whose header does not state the file's length — and the named format's
/// own parser still validates the bytes, so naming the wrong one is refused
/// rather than misread.
///
/// The document is sent first with [`send_document`], or streamed with
/// [`upload_document`] by a caller that does not hold it whole. Opening takes the bytes from the worker's upload
/// slot, so a further document must be uploaded before another open.
///
/// # Errors
///
/// [`ViewFailure`]: the sandbox failed, the worker refused (no document, an
/// unrecognised format, a structure that will not read), or the reply could
/// not be believed.
pub fn open_view<L: Launcher, S: tairix_log::Sink>(
    sandbox: &mut ParserSandbox<L, S>,
    format: Option<ViewFormat>,
    fonts: &mut dyn FontProvider,
) -> Result<ViewDocument, ViewFailure> {
    let mut w = Writer::refusable();
    w.u8(OP_VIEW_OPEN);
    w.u8(format.map_or(0, ViewFormat::to_wire));
    let request = w.finish().ok_or(ViewFailure::NoMemory)?;
    sandbox.ask(|sandbox| {
        // The only op that decodes a whole document, so the only one whose
        // reply can be a request for the glyphs that document draws with.
        let reply =
            request_supplying_fonts(sandbox, &request, fonts).map_err(|failure| match failure {
                SuppliedFailure::Sandbox(inner) => ViewFailure::Sandbox(inner),
                SuppliedFailure::ReplyMalformed => ViewFailure::ReplyMalformed,
                SuppliedFailure::FontsUnavailable => ViewFailure::FontsUnavailable,
                SuppliedFailure::NoMemory => ViewFailure::NoMemory,
            })?;
        let reply = view_refusal(reply)?;
        let mut r = Reader::new(&reply);
        ViewFailure::expect_tag(&mut r, REPLY_VIEW_OPENED)?;
        let named = r.u8().map_err(|_| ViewFailure::ReplyMalformed)?;
        let format = ViewFormat::from_wire(named).ok_or(ViewFailure::ReplyMalformed)?;
        let animated = ViewFailure::flag(&mut r)?;
        let counted = ViewFailure::flag(&mut r)?;
        let declared = r.u32().map_err(|_| ViewFailure::ReplyMalformed)?;
        let count = r.u32().map_err(|_| ViewFailure::ReplyMalformed)?;
        let width = r.u32().map_err(|_| ViewFailure::ReplyMalformed)?;
        let height = r.u32().map_err(|_| ViewFailure::ReplyMalformed)?;
        if !r.is_exhausted() {
            return Err(ViewFailure::ReplyMalformed);
        }
        // A page container is not played, so a loop count beside one is a
        // reply that does not describe any document this service can open.
        if count == 0 || width == 0 || height == 0 || (counted && !animated) {
            return Err(ViewFailure::ReplyMalformed);
        }
        Ok(ViewDocument {
            format,
            animated,
            loop_count: counted.then_some(declared),
            count,
            width,
            height,
        })
    })
}

/// Decode the entry at `index` of the open document and hold it, answering
/// its own geometry and the delay it declares.
///
/// A page container's entries are independent pictures and cost one decode
/// each. An animation's frames composite onto their predecessors, so a
/// later frame costs only the frames between it and the one already held —
/// which is what makes playing one through by index cost each frame once.
///
/// # Errors
///
/// [`ViewFailure`]: the sandbox failed, the worker refused (nothing open,
/// no such page, a page that will not decode), or the reply could not be
/// believed.
pub fn select_page<L: Launcher, S: tairix_log::Sink>(
    sandbox: &mut ParserSandbox<L, S>,
    index: u32,
) -> Result<ViewPage, ViewFailure> {
    let mut w = Writer::refusable();
    w.u8(OP_VIEW_PAGE);
    w.u32(index);
    sandbox.ask(|sandbox| {
        let reply = view_reply(sandbox, w)?;
        let mut r = Reader::new(&reply);
        ViewFailure::expect_tag(&mut r, REPLY_VIEW_PAGE)?;
        let echoed = r.u32().map_err(|_| ViewFailure::ReplyMalformed)?;
        let width = r.u32().map_err(|_| ViewFailure::ReplyMalformed)?;
        let height = r.u32().map_err(|_| ViewFailure::ReplyMalformed)?;
        let delay_ns = r.u64().map_err(|_| ViewFailure::ReplyMalformed)?;
        if !r.is_exhausted() || echoed != index || width == 0 || height == 0 {
            return Err(ViewFailure::ReplyMalformed);
        }
        Ok(ViewPage {
            index,
            width,
            height,
            delay_ns,
        })
    })
}

/// Draw `source` of the held page onto a `dest_width`×`dest_height`
/// destination, writing the straight-alpha RGBA8 pixels into `out`.
///
/// `out` must be exactly `dest_width * dest_height * 4` bytes: the caller
/// supplies the buffer so a viewer panning or zooming re-renders into the
/// picture it already holds rather than allocating a destination per frame.
///
/// `source` is a rectangle of the page most recently selected, so a viewer
/// zoomed in sends the crop it is showing rather than the whole page scaled
/// down — the destination bounds the work, never the page.
///
/// Every band is validated fail-closed exactly as the wallpaper path's is:
/// a compromised worker can lie about a band's geometry, never hand the
/// caller mismatched or wrongly-sized bytes.
///
/// # Errors
///
/// [`ViewFailure`]: the sandbox failed, the worker refused (nothing open,
/// no page decoded, geometry outside the page or over the destination
/// bounds), or a reply could not be believed.
pub fn render_page<L: Launcher, S: tairix_log::Sink>(
    sandbox: &mut ParserSandbox<L, S>,
    extent: (u32, u32),
    window: Region,
    out: &mut [u8],
) -> Result<(), ViewFailure> {
    if !renderable(extent, window) || out.len() != pixel_buffer_len(window.width, window.height) {
        return Err(ViewFailure::Refused(ViewRefusal::MalformedRequest));
    }
    let mut w = Writer::refusable();
    w.u8(OP_VIEW_RENDER);
    w.u32(extent.0);
    w.u32(extent.1);
    w.u32(window.x);
    w.u32(window.y);
    w.u32(window.width);
    w.u32(window.height);
    sandbox.ask(|sandbox| {
        let reply = view_reply(sandbox, w)?;
        let mut r = Reader::new(&reply);
        ViewFailure::expect_tag(&mut r, REPLY_VIEW_RENDERED)?;
        let rows_per_band = r.u32().map_err(|_| ViewFailure::ReplyMalformed)?;
        if !r.is_exhausted() || rows_per_band == 0 {
            return Err(ViewFailure::ReplyMalformed);
        }
        let mut first_row = 0u32;
        while first_row < window.height {
            let rows = rows_per_band.min(window.height - first_row);
            let offset = pixel_buffer_len(window.width, first_row);
            let band = out
                .get_mut(offset..offset + pixel_buffer_len(window.width, rows))
                .ok_or(ViewFailure::ReplyMalformed)?;
            view_band(sandbox, first_row, rows, band)?;
            first_row += rows;
        }
        Ok(())
    })
}

/// Drop the open document and everything decoded from it.
///
/// # Errors
///
/// [`ViewFailure`]: the sandbox failed or the reply could not be believed.
pub fn close_view<L: Launcher, S: tairix_log::Sink>(
    sandbox: &mut ParserSandbox<L, S>,
) -> Result<(), ViewFailure> {
    let mut w = Writer::refusable();
    w.u8(OP_VIEW_RELEASE);
    sandbox.ask(|sandbox| {
        let reply = view_reply(sandbox, w)?;
        let mut r = Reader::new(&reply);
        ViewFailure::expect_tag(&mut r, REPLY_VIEW_RELEASED)?;
        if !r.is_exhausted() {
            return Err(ViewFailure::ReplyMalformed);
        }
        Ok(())
    })
}

/// Send one `OP_VIEW_BAND` request and write its validated pixels into
/// `band`, which is exactly the band's rows of the destination.
fn view_band<L: Launcher, S: tairix_log::Sink>(
    sandbox: &mut ParserSandbox<L, S>,
    first_row: u32,
    rows: u32,
    band: &mut [u8],
) -> Result<(), ViewFailure> {
    let mut w = Writer::refusable();
    w.u8(OP_VIEW_BAND);
    w.u32(first_row);
    w.u32(rows);
    let reply = view_reply(sandbox, w)?;
    let mut r = Reader::new(&reply);
    ViewFailure::expect_tag(&mut r, REPLY_VIEW_BAND)?;
    let echoed_first = r.u32().map_err(|_| ViewFailure::ReplyMalformed)?;
    let echoed_rows = r.u32().map_err(|_| ViewFailure::ReplyMalformed)?;
    if echoed_first != first_row || echoed_rows != rows {
        return Err(ViewFailure::ReplyMalformed);
    }
    let pixels = r
        .bytes(band.len())
        .map_err(|_| ViewFailure::ReplyMalformed)?;
    if pixels.len() != band.len() || !r.is_exhausted() {
        return Err(ViewFailure::ReplyMalformed);
    }
    band.copy_from_slice(pixels);
    Ok(())
}

/// Send `request` and hand back the reply bytes, having turned a
/// `REPLY_ERROR` into its typed refusal so no caller has to.
fn view_reply<L: Launcher, S: tairix_log::Sink>(
    sandbox: &mut ParserSandbox<L, S>,
    request: Writer<Refusable>,
) -> Result<Vec<u8>, ViewFailure> {
    let request = request.finish().ok_or(ViewFailure::NoMemory)?;
    let reply = sandbox.request(&request).map_err(ViewFailure::Sandbox)?;
    view_refusal(reply)
}

/// Turn a worker's error frame into the typed refusal it carries, leaving
/// every other reply alone.
fn view_refusal(reply: Vec<u8>) -> Result<Vec<u8>, ViewFailure> {
    let mut probe = Reader::new(&reply);
    if probe.u8() == Ok(REPLY_ERROR) {
        return Err(ViewFailure::refusal(&mut probe));
    }
    Ok(reply)
}
