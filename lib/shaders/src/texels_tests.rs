//! Every move lies at its index under its name, and its committed module is
//! admitted needing exactly the bindings, push words and workgroup it states.

use alloc::format;
use alloc::vec::Vec;

use tairix_spirv::enumerant::{Dim, ImageFormat};
use tairix_spirv::{Access, BindingKind, Component, ImageShape, Module, Stage, WorkgroupSize};

use super::{Move, Push, Side, Texel, SET, SOURCE, TARGET, WORDS};

const fn side_name(side: Side) -> &'static str {
    match side {
        Side::Row => "row",
        Side::Layers => "layers",
        Side::Volume => "volume",
    }
}

const fn texel_name(texel: Texel) -> &'static str {
    match texel {
        Texel::R8 => "r8",
        Texel::R16 => "r16",
        Texel::R32 => "r32",
        Texel::Rg32 => "rg32",
        Texel::Rgba32 => "rgba32",
    }
}

#[test]
fn every_move_lies_at_its_index_under_its_name() {
    let mut seen = Vec::new();
    for (at, texels) in SET.iter().enumerate() {
        let Move { from, to, texel } = texels.moves;
        assert_eq!(texels.moves.index(), at, "{}", texels.name);
        assert_eq!(
            texels.name,
            format!(
                "texels_{}_{}_{}",
                side_name(from),
                side_name(to),
                texel_name(texel)
            )
        );
        assert!(!seen.contains(&texels.moves), "{} twice", texels.name);
        seen.push(texels.moves);
    }
    for from in Side::ALL {
        for to in Side::ALL {
            for texel in Texel::ALL {
                assert!(seen.contains(&Move { from, to, texel }));
            }
        }
    }
}

#[test]
fn a_texel_is_had_of_each_size_alone() {
    for texel in Texel::ALL {
        let bytes = match texel {
            Texel::R8 => 1,
            Texel::R16 => 2,
            Texel::R32 => 4,
            Texel::Rg32 => 8,
            Texel::Rgba32 => 16,
        };
        assert_eq!(Texel::of_bytes(bytes), Some(texel));
    }
    for bytes in [0, 3, 5, 12, 32] {
        assert_eq!(Texel::of_bytes(bytes), None);
    }
}

/// The binding a side's image is bound through: read with no format named,
/// or written as `texel`.
fn bound(side: Side, written: Option<Texel>) -> BindingKind {
    let (dim, arrayed) = side.dim();
    let shape = ImageShape {
        dim,
        arrayed,
        multisampled: false,
        component: Component::Uint,
        format: written.map_or(ImageFormat::UNKNOWN, Texel::format),
    };
    match (side, written) {
        (Side::Row, None) => BindingKind::UniformTexelBuffer(shape),
        (Side::Row, Some(_)) => BindingKind::StorageTexelBuffer(shape),
        (_, None) => BindingKind::SampledImage(shape),
        (_, Some(_)) => BindingKind::StorageImage(shape),
    }
}

#[test]
fn every_committed_move_needs_what_it_states() {
    for texels in SET {
        let moves = texels.moves;
        let admitted = tairix_spirv::Admitted::new(Module::decode(texels.spirv).expect("decoded"))
            .expect("admitted");
        let entry = admitted
            .entry_point("main", Stage::Compute)
            .unwrap_or_else(|| panic!("{} has no compute main", texels.name));
        assert_eq!(
            entry.workgroup(),
            Some(WorkgroupSize::Fixed(moves.workgroup())),
            "{}",
            texels.name
        );
        assert_eq!(
            entry.push_constants(),
            Some(u32::try_from(WORDS * 4).expect("small")),
            "{}",
            texels.name
        );
        let mut found: Vec<(u32, BindingKind, Access)> = entry
            .bindings()
            .iter()
            .map(|binding| {
                assert_eq!((binding.set, binding.count), (0, 1), "{}", texels.name);
                (binding.binding, binding.kind, binding.access)
            })
            .collect();
        found.sort_by_key(|(binding, _, _)| *binding);
        // A 32-bit move reads the texel it keeps bits of.
        let written = if moves.texel == Texel::R32 {
            Access::READ.with(Access::WRITE)
        } else {
            Access::WRITE
        };
        assert_eq!(
            found,
            [
                (SOURCE, bound(moves.from, None), Access::READ),
                (TARGET, bound(moves.to, Some(moves.texel)), written),
            ],
            "{}",
            texels.name
        );
    }
}

#[test]
fn a_move_s_words_lie_where_its_module_reads_them() {
    let push = Push {
        from: [1, 2, 3, 4],
        to: [5, 6, 7, 8],
        extent: [9, 10],
        keep: 11,
    };
    assert_eq!(push.words(), [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]);
    assert_eq!(Side::Row.dim(), (Dim::BUFFER, false));
}
