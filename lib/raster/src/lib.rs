//! Shared software rasterisation primitives (`lib/raster`).
//!
//! This crate is the single home of the desktop's premultiplied-alpha
//! colour arithmetic ([`color`]), its CPU pixel buffer ([`surface`]), and
//! the separable box [`blur`] every frosted surface shares — reached as
//! [`Surface::frost_region`], which frosts one rectangle in place for a
//! control's selected tile, and [`Surface::frost_halved_from`] and
//! [`Surface::blur_halved_from`], which blur bands of a backdrop plane at half
//! resolution for the compositor's window backdrop; all run in a reusable
//! [`BlurScratch`].
//! Both the compositing window manager (`userland/gui/wm`) and the
//! taskbar (`userland/gui/taskbar`) draw pixels, but neither may depend
//! on the other; the shared rasteriser therefore
//! lives in `lib/*`, exactly as `lib/geometry` owns the shared
//! coordinate types and `lib/theme` owns the shared design tokens.
//!
//! Vector artwork fills through one scan converter ([`scan`]): any number of
//! closed contours resolved under a [`FillRule`] and painted with a flat
//! colour, a gradient, or a repeated tile ([`paint`]), reached as
//! [`Surface::fill_contours`].
//! [`Affine`] is the transform that places such artwork, and the one a
//! gradient carries. A whole drawing — a cursor, an icon glyph, a decoded
//! SVG document — is an [`artwork`] tree of such layers, with the [`Group`]s
//! that clipping, masking and group opacity all need, drawn through the one
//! walk of it ([`Surface::draw_artwork`]).
//!
//! There is exactly one definition of the colour algebra here, so it is
//! never duplicated into a sibling crate. Compositing over an 8-bit
//! destination holds fewer levels than the picture beneath it had, so every
//! operator rounds at a caller-chosen bias ([`div255_biased`]): the plain
//! form rounds to nearest, and a translucent field — a wash here, a
//! translucent window in the compositor — varies it per pixel from a
//! [`DitherRow`] and stays smooth instead of contouring. A colour value
//! ([`Rgba`], or an opaque [`Rgb`]) meets that algebra at a single edge —
//! [`From<Rgba>`](Color) — so the conversion is owned in one place rather
//! than re-implemented by each consumer.
//!
//! [`Rgba`]: tairix_colour::Rgba
//! [`Rgb`]: tairix_colour::Rgb

#![no_std]
#![deny(unsafe_code)]
#![forbid(unsafe_op_in_unsafe_fn)]
#![deny(missing_docs)]

extern crate alloc;

pub mod accel;
pub mod artwork;
pub mod blend;
pub mod blur;
pub mod body;
pub mod clip;
pub mod color;
pub mod depth;
pub mod dither;
pub mod drop_shadow;
mod lent;
pub mod mesh;
pub mod paint;
pub mod primitive;
pub mod pyramid;
pub mod reorient;
pub mod resample;
pub mod ring;
pub mod round;
pub mod scan;
pub mod shape;
pub mod sharp;
pub mod stencil;
pub mod surface;
mod transformed;
pub mod view;
pub mod wide;

#[cfg(test)]
mod tests;

pub use artwork::{
    for_each_fill, layer_count, Group, Image, Layer, Mask, MaskKind, Node, MAX_GROUP_DEPTH,
};
pub use blend::{Blend, BlendFactor, BlendInputs, BlendOp, BlendRange, LogicOp};
#[cfg(any(test, feature = "test-util"))]
pub use blur::halved_reference;
pub use blur::{
    box_blur, box_blur16, box_blur_coverage, cast_shadow, halved_reach, soften16, soften_coverage,
    BlurScratch, Blurring, ShadowCast, SOFTEN_PASSES,
};
pub use body::Body;
pub use color::{
    blend_solid_span, blend_span, cover_span, div255, div255_biased, leading_opaque,
    leading_opaque_quads, leading_translucent, leading_translucent_quads, mix_span,
    unpremultiply_span, Color, Pixel, Pixel16, LUMA_SHIFT, LUMA_WEIGHTS, ROUND_NEAREST,
};
pub use depth::{CompareOp, DepthBias, DepthFormat};
pub use dither::DitherRow;
pub use drop_shadow::{
    shadow_reach, shadow_row, Caster, DropShadow, Notch, ShadowRow, MAX_REACH, SHADOW_ONE,
    SHADOW_SHIFT,
};
pub use lent::PixelMemory;
pub use mesh::{
    lane_pixel, quad_corner, quads, Depth, DepthBand, DepthBuffer, DepthPlane, DepthTest, EdgeNear,
    EdgeRecord, Footprint, Fragment, Lattice, MeshVertex, Occlusion, Toward, Triangle, Weights,
    BLOCK, BLOCK_QUADS, MAX_SAMPLES, MESH_SUB_UNITS, WEIGHT_ONE,
};
pub use paint::{
    Gradient, GradientKind, GradientStop, Paint, Pattern, SpreadMethod, TileFold, MAX_TILE_EXTENT,
    MAX_TILE_FOLD,
};
pub use primitive::{Interpolation, Primitive};
pub use pyramid::Pyramid;
pub use reorient::Reorient;
pub use resample::{
    resample, resample_reach, resample_window, resample_window_in, AxisTaps, PixelRows, Region,
    ResampleError, ResamplePlan, ResampleScratch, Rgba8Image, RowOrder, RowReducer, RESAMPLE_SHIFT,
};
pub use ring::{Ring, RingInk};
pub use round::{
    round_rect_coverage, round_rect_radius, RoundRect, ROUND_RECT_SCALE, ROUND_RECT_SUBSAMPLES,
};
pub use scan::{
    Coverage, CoverageRows, FillRule, RowPiece, ScanScratch, MAX_DRAWING_EXTENT, SCAN_UNIT,
};
pub use shape::{Placed, Shape};
pub use sharp::{SharpError, SharpScaler};
pub use stencil::{Outcome, StencilFace, StencilOp};
pub use surface::{
    band_rows, pointwise, stroke_quads, BandScratch, Canvas, ColumnBand, ColumnBands, RowBand,
    RowBands, Surface, BAND_GRAIN, MAX_SURFACE_PIXELS, SUBPIXEL,
};
pub use tairix_bezier::Affine;
pub use transformed::{bilinear_weights, Mosaic, Picture, BILINEAR_ONE, BILINEAR_SHIFT};
pub use view::{Clipped, Perspective, Projected, MAX_CLIPPED};
