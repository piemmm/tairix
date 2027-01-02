//! The passes the GPU engine draws with, each a module written in Rust and committed
//! under `spv/` as the SPIR-V it builds: `cargo xtask shaders` builds them all and
//! fails closed where one has drifted, so the game carries no compiler.

pub(crate) mod ground;
pub(crate) mod view;

use tairix_raster::Color;
use tairix_shaders::draws::Drawn;
use tairix_shaders::Committed;

use self::ground::Kind;

/// The ground's vertex and fragment stages, by the kind of quad they draw.
pub(crate) const GROUND: [(Kind, [Drawn; 2]); 3] = [
    (
        Kind::Plain,
        [
            Drawn {
                name: "plain_vertex",
                build: || ground::vertex(Kind::Plain),
                spirv: include_bytes!("../../spv/plain_vertex.spv"),
            },
            Drawn {
                name: "plain_fragment",
                build: || ground::fragment(Kind::Plain),
                spirv: include_bytes!("../../spv/plain_fragment.spv"),
            },
        ],
    ),
    (
        Kind::Blended,
        [
            Drawn {
                name: "blended_vertex",
                build: || ground::vertex(Kind::Blended),
                spirv: include_bytes!("../../spv/blended_vertex.spv"),
            },
            Drawn {
                name: "blended_fragment",
                build: || ground::fragment(Kind::Blended),
                spirv: include_bytes!("../../spv/blended_fragment.spv"),
            },
        ],
    ),
    (
        Kind::Upright,
        [
            Drawn {
                name: "upright_vertex",
                build: || ground::vertex(Kind::Upright),
                spirv: include_bytes!("../../spv/upright_vertex.spv"),
            },
            Drawn {
                name: "upright_fragment",
                build: || ground::fragment(Kind::Upright),
                spirv: include_bytes!("../../spv/upright_fragment.spv"),
            },
        ],
    ),
];

/// The sky's fragment stage, over [`tairix_shaders::draws::COVERING`].
pub(crate) const SKY: Drawn = Drawn {
    name: "sky",
    build: view::sky,
    spirv: include_bytes!("../../spv/sky.spv"),
};

/// The figures' vertex stage.
pub(crate) const PIECE: Drawn = Drawn {
    name: "piece_vertex",
    build: view::piece,
    spirv: include_bytes!("../../spv/piece_vertex.spv"),
};

/// The figures' fragment stage.
pub(crate) const PAINTED: Drawn = Drawn {
    name: "piece_fragment",
    build: view::painted,
    spirv: include_bytes!("../../spv/piece_fragment.spv"),
};

/// The fragment stage stretching a frame over its window, over
/// [`tairix_shaders::draws::COVERING`].
pub(crate) const STRETCHED: Drawn = Drawn {
    name: "stretched",
    build: view::stretched,
    spirv: include_bytes!("../../spv/stretched.spv"),
};

/// `color`'s channels as the device's targets hold them.
fn channels(color: Color) -> [f32; 3] {
    [color.r, color.g, color.b].map(|channel| f32::from(channel) / 255.0)
}

/// Every module committed under `spv/`.
pub fn committed() -> impl Iterator<Item = Committed> {
    GROUND
        .into_iter()
        .flat_map(|(_, stages)| stages)
        .chain([SKY, PIECE, PAINTED, STRETCHED])
        .map(|drawn| (drawn.name, drawn.spirv, (drawn.build)()))
}
