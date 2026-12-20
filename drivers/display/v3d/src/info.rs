//! What the V3D states of itself to `lib/gpu`: one memory, the machine's own;
//! one family that transfers, reaching depth and stencil planes through the
//! texel moves, and computes; and images, views, texel buffers and samplers
//! as the compiler and the TMU serve them (`plans/GPU.md` GP9.7). Drawing is
//! stated as GP9.8 lands.

use tairix_abi::{DriverError, Duration64};
use tairix_gpu::{
    shared_memory_heap_bytes, Aspects, DeviceInfo, Features, Format, FormatFeatures, FormatTable,
    Granularity, Limits, MemoryHeap, MemoryProperties, MemoryType, QueueCapabilities, QueueFamily,
    MAX_BINDING_NUMBER,
};
use tairix_inline::ArrayVec;
use tairix_spirv::enumerant::Capability;
use tairix_spirv::Version;

use crate::backend::{DEVICE_ADDRESSES, LARGEST_BLOCK_SLOTS};
use crate::csd::MAX_WORKGROUP_COUNT;
use crate::program::{
    Threads, LANES, MAX_INVOCATION_BYTES, MAX_WORKGROUP_BYTES, MAX_WORKGROUP_INVOCATIONS,
};
use crate::texture::{Texture, MAX_ROW_TEXELS};

/// The largest single allocation: the largest power of two whose
/// `LARGEST_BLOCK_SLOTS`, a context's reach, lie within the 4 GiB the GPU
/// addresses.
pub const MAX_ALLOCATION_BYTES: u64 = 1 << (DEVICE_ADDRESSES / LARGEST_BLOCK_SLOTS).ilog2();

const _: () = assert!(
    MAX_ALLOCATION_BYTES * LARGEST_BLOCK_SLOTS <= DEVICE_ADDRESSES
        && 2 * MAX_ALLOCATION_BYTES * LARGEST_BLOCK_SLOTS > DEVICE_ADDRESSES,
    "the largest power of two whose slots the GPU's addresses hold"
);

/// The bytes of a line of the GPU's caches, which write back whole lines.
pub const LINE_BYTES: u32 = 64;

/// What a buffer's offset into its memory is a multiple of: a line, so none
/// the GPU writes back holds another buffer's bytes.
pub const BUFFER_ALIGNMENT: u64 = LINE_BYTES as u64;

/// The longest a job runs before its context is lost.
pub const MAX_JOB_SECS: i64 = 10;

/// The most descriptors a bind set layout holds.
const MAX_BIND_SET_DESCRIPTORS: u32 = 1 << 16;

/// The most push-constant bytes a pipeline layout holds.
const MAX_PUSH_CONSTANT_BYTES: u32 = 256;

/// The shader capabilities the compiler runs, by ascending value: `Shader`
/// and the `Matrix` it implies, and the images it compiles: 1D images, cube
/// arrays and texel buffers, gathers at computed offsets, the extended
/// storage formats, queries, and storage reads naming no format.
const CAPABILITIES: [Capability; 12] = [
    Capability::MATRIX,
    Capability::SHADER,
    Capability::IMAGE_GATHER_EXTENDED,
    Capability::IMAGE_CUBE_ARRAY,
    Capability::SAMPLED1D,
    Capability::IMAGE1D,
    Capability::SAMPLED_CUBE_ARRAY,
    Capability::SAMPLED_BUFFER,
    Capability::IMAGE_BUFFER,
    Capability::STORAGE_IMAGE_EXTENDED_FORMATS,
    Capability::IMAGE_QUERY,
    Capability::STORAGE_IMAGE_READ_WITHOUT_FORMAT,
];

/// The most texels an image takes along any axis, as Mesa's `v3dv` states
/// the 4.2's.
const MAX_IMAGE_DIMENSION: u32 = 4096;

/// The most layers an image holds, as Mesa's `v3dv` states the 4.2's.
const MAX_IMAGE_LAYERS: u32 = 2048;

/// The furthest a sampler's bias moves the level sampled, as Mesa's `v3dv`
/// states the 4.2's.
const MAX_SAMPLER_LOD_BIAS: u32 = 14;

/// The bits of a texel the TMU's filter weights within a level are taken to,
/// and of a level between two, as Mesa's `v3dv` states the 4.2's.
const FILTER_PRECISION_BITS: u32 = 8;

/// What the V3D states `format` can be used for: sampled where the TMU reads
/// it, filtered where it filters it — a depth both read and compared — read
/// and written by texel and through
/// storage texel buffers where the compiler writes its storage format, read
/// through uniform texel buffers where Mesa's `v3dv` reads a buffer of it —
/// a colour neither sRGB nor of a shared exponent — and nothing it draws.
fn features(format: Format) -> FormatFeatures {
    let Some(texture) = Texture::of(format, format.aspects()) else {
        return FormatFeatures::NONE;
    };
    let mut features = FormatFeatures::SAMPLED;
    let compared = Texture::compared(format, format.aspects());
    if texture.ty.filters() && compared.is_none_or(|depth| depth.ty.filters()) {
        features = features.with(FormatFeatures::FILTERED);
    }
    if format.aspects() != Aspects::COLOR {
        return features;
    }
    if format.storage_format().is_some_and(crate::compile::writes) {
        features = features
            .with(FormatFeatures::STORAGE)
            .with(FormatFeatures::STORAGE_READ_WITHOUT_FORMAT)
            .with(FormatFeatures::STORAGE_TEXEL_BUFFER)
            .with(FormatFeatures::TEXEL_BUFFER_READ_WITHOUT_FORMAT);
    }
    if !format.is_srgb() && format != Format::Rgb9E5Float {
        features = features.with(FormatFeatures::UNIFORM_TEXEL_BUFFER);
    }
    features
}

/// The most invocations a workgroup of a GPU of `qpus` holds: as many as its
/// QPUs run at once at the fewest threads, so a barrier never waits on one
/// that cannot start.
#[must_use]
pub const fn max_workgroup_invocations(qpus: u32) -> u32 {
    let resident = qpus.saturating_mul(Threads::Two.count() * LANES);
    if resident < MAX_WORKGROUP_INVOCATIONS {
        resident
    } else {
        MAX_WORKGROUP_INVOCATIONS
    }
}

/// The V3D's statement on a machine of `total_ram_bytes`, its core holding
/// `qpus`.
///
/// # Errors
///
/// [`DriverError::Unsupported`] where the statement holds no room for its
/// parts.
pub fn info(total_ram_bytes: u64, qpus: u32) -> Result<DeviceInfo, DriverError> {
    let heap = shared_memory_heap_bytes(total_ram_bytes);
    let mut info = DeviceInfo {
        heaps: ArrayVec::new(),
        memory_types: ArrayVec::new(),
        queue_families: ArrayVec::new(),
        limits: limits(heap, qpus),
        capabilities: ArrayVec::new(),
        spirv_version: Version::NEWEST,
        features: Features::BINDING_ARRAYS,
        formats: FormatTable::from_fn(features),
    };
    let filed = CAPABILITIES
        .iter()
        .all(|&capability| info.capabilities.try_push(capability).is_ok())
        && info
            .heaps
            .try_push(MemoryHeap {
                size: heap,
                device_local: true,
            })
            .is_ok()
        && info
            .memory_types
            .try_push(MemoryType {
                heap: 0,
                // The CPU maps the GPU's memory uncached, so nothing is owed
                // to either's caches.
                properties: MemoryProperties::DEVICE_LOCAL
                    .with(MemoryProperties::HOST_VISIBLE)
                    .with(MemoryProperties::HOST_COHERENT),
            })
            .is_ok()
        && info
            .queue_families
            .try_push(QueueFamily {
                capabilities: QueueCapabilities::TRANSFER
                    .with(QueueCapabilities::COMPUTE)
                    .with(QueueCapabilities::DEPTH_STENCIL),
                queues: 1,
                granularity: Granularity::TEXEL,
            })
            .is_ok();
    if filed {
        Ok(info)
    } else {
        Err(DriverError::Unsupported)
    }
}

/// The bounds a GPU of a heap of `heap` bytes and `qpus` puts on what it is
/// asked: no render pipeline, as none is stated, and samplers isotropic.
const fn limits(heap: u64, qpus: u32) -> Limits {
    let max_allocation_size = if heap < MAX_ALLOCATION_BYTES {
        heap
    } else {
        MAX_ALLOCATION_BYTES
    };
    let invocations = max_workgroup_invocations(qpus);
    Limits {
        max_allocation_size,
        buffer_alignment: BUFFER_ALIGNMENT,
        max_job_time: Duration64::from_secs(MAX_JOB_SECS),
        max_image_dimension_1d: MAX_IMAGE_DIMENSION,
        max_image_dimension_2d: MAX_IMAGE_DIMENSION,
        max_image_dimension_3d: MAX_IMAGE_DIMENSION,
        max_image_array_layers: MAX_IMAGE_LAYERS,
        max_sampler_anisotropy: 1,
        max_sampler_lod_bias: MAX_SAMPLER_LOD_BIAS,
        sub_texel_precision_bits: FILTER_PRECISION_BITS,
        mipmap_precision_bits: FILTER_PRECISION_BITS,
        max_bind_sets: 4,
        max_binding_number: MAX_BINDING_NUMBER,
        max_bind_set_descriptors: MAX_BIND_SET_DESCRIPTORS,
        max_push_constant_bytes: MAX_PUSH_CONSTANT_BYTES,
        uniform_buffer_alignment: BUFFER_ALIGNMENT,
        storage_buffer_alignment: BUFFER_ALIGNMENT,
        // A program bounds each access by the word: one past a binding's
        // range reads zero and writes nothing.
        uniform_buffer_size_alignment: 4,
        storage_buffer_size_alignment: 4,
        max_uniform_buffer_range: max_allocation_size,
        max_storage_buffer_range: max_allocation_size,
        // A storage image lies in one allocation, and a texel pointer's
        // address is computed in a word.
        max_storage_image_bytes: max_allocation_size,
        max_texel_buffer_elements: MAX_ROW_TEXELS as u64,
        max_workgroup_size: [invocations; 3],
        max_workgroup_invocations: invocations,
        max_workgroup_count: [MAX_WORKGROUP_COUNT; 3],
        max_workgroup_memory: MAX_WORKGROUP_BYTES,
        max_invocation_memory: MAX_INVOCATION_BYTES,
        subgroup_size: LANES,
        max_vertex_input_attributes: 0,
        max_vertex_input_bindings: 0,
        max_vertex_input_attribute_offset: 0,
        max_vertex_input_binding_stride: 0,
        max_vertex_output_components: 0,
        max_fragment_input_components: 0,
        max_color_attachments: 0,
        max_viewport_dimensions: [0; 2],
        viewport_bounds_range: [0; 2],
        max_point_size: 0,
        max_line_width: 0,
        max_draw_indirect_count: 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A workgroup holds as many invocations as the QPUs run at once at the
    /// fewest threads, and never more than any workgroup holds.
    #[test]
    fn a_workgroup_holds_what_the_qpus_run_at_once() {
        assert_eq!(max_workgroup_invocations(4), 128);
        assert_eq!(max_workgroup_invocations(8), MAX_WORKGROUP_INVOCATIONS);
        assert_eq!(
            max_workgroup_invocations(u32::MAX),
            MAX_WORKGROUP_INVOCATIONS
        );
    }

    /// Each format is stated as the compiler and the TMU serve it: sampled
    /// where the TMU reads it and filtered where it filters, by texel and
    /// through texel buffers where the compiler writes it, read through a
    /// uniform texel buffer but for sRGB and a shared exponent, and nothing
    /// drawn — each within what any device states of the format.
    #[test]
    fn each_format_is_stated_as_the_compiler_and_the_tmu_serve_it() {
        use FormatFeatures as F;
        let info = info(1 << 30, 4).expect("stated");
        let stored = F::STORAGE
            .with(F::STORAGE_READ_WITHOUT_FORMAT)
            .with(F::STORAGE_TEXEL_BUFFER)
            .with(F::TEXEL_BUFFER_READ_WITHOUT_FORMAT);
        let read = F::SAMPLED.with(F::UNIFORM_TEXEL_BUFFER);
        let filtered = F::SAMPLED.with(F::FILTERED);
        for (format, stated) in [
            (Format::R32Uint, read.with(stored)),
            (Format::R32Float, read.with(stored)),
            (Format::Rgba8Unorm, read.with(stored).with(F::FILTERED)),
            (Format::Rgb10A2Unorm, read.with(stored).with(F::FILTERED)),
            (Format::Rg11B10Float, read.with(stored).with(F::FILTERED)),
            (Format::Bgra8Unorm, read.with(F::FILTERED)),
            (Format::Rgba8UnormSrgb, filtered),
            (Format::Rgb9E5Float, filtered),
            (Format::Depth16Unorm, F::SAMPLED),
            (Format::Depth32Float, F::SAMPLED),
            (Format::Depth24PlusStencil8, F::SAMPLED),
            (Format::Stencil8, F::NONE),
            (Format::Depth32FloatStencil8, F::NONE),
        ] {
            assert_eq!(info.formats.get(format), stated, "{format:?}");
        }
        let drawn = F::COLOR_ATTACHMENT
            .with(F::DEPTH_STENCIL)
            .with(F::MULTISAMPLED)
            .with(F::BLENDED)
            .with(F::RESOLVED)
            .with(F::VERTEX_INPUT)
            .with(F::STORAGE_WRITE_WITHOUT_FORMAT)
            .with(F::TEXEL_BUFFER_WRITE_WITHOUT_FORMAT);
        for format in Format::ALL {
            let stated = info.formats.get(format);
            assert!(format.features().contains(stated), "{format:?}");
            assert!(!stated.intersects(drawn), "{format:?}");
        }
    }

    /// The capabilities are stated in ascending order, each one the
    /// validator admits, and the images' limits and the filter's precision as
    /// Mesa's `v3dv` states the 4.2's, its samplers isotropic.
    #[test]
    fn the_capabilities_and_image_limits_are_the_4_2_s() {
        let info = info(1 << 30, 4).expect("stated");
        assert!(info
            .capabilities
            .is_sorted_by_key(|capability| capability.0));
        for capability in &info.capabilities {
            assert!(
                tairix_spirv::CAPABILITIES.contains(capability),
                "{capability:?}"
            );
        }
        let limits = info.limits;
        assert_eq!(
            [
                limits.max_image_dimension_1d,
                limits.max_image_dimension_2d,
                limits.max_image_dimension_3d,
                limits.max_image_array_layers,
            ],
            [4096, 4096, 4096, 2048]
        );
        assert_eq!(limits.max_sampler_anisotropy, 1);
        assert!(!info.features.contains(Features::SAMPLER_ANISOTROPY));
        assert_eq!(limits.max_sampler_lod_bias, 14);
        assert!(limits.max_sampler_lod_bias <= tairix_gpu::MAX_LOD_BIAS);
        assert_eq!(
            [
                limits.sub_texel_precision_bits,
                limits.mipmap_precision_bits
            ],
            [8, 8]
        );
        assert_eq!(limits.max_texel_buffer_elements, u64::from(MAX_ROW_TEXELS));
        assert_eq!(limits.max_storage_image_bytes, limits.max_allocation_size);
    }

    /// The one family transfers and computes, its workgroups as large as the
    /// core's QPUs hold.
    #[test]
    fn the_one_family_transfers_and_computes_within_what_the_qpus_hold() {
        for qpus in [4, 8] {
            let info = info(1 << 30, qpus).expect("stated");
            let [family] = info.queue_families.as_slice() else {
                panic!("one family");
            };
            assert_eq!(
                family.capabilities,
                QueueCapabilities::TRANSFER
                    .with(QueueCapabilities::COMPUTE)
                    .with(QueueCapabilities::DEPTH_STENCIL)
            );
            let invocations = max_workgroup_invocations(qpus);
            assert_eq!(info.limits.max_workgroup_invocations, invocations);
            assert_eq!(info.limits.max_workgroup_size, [invocations; 3]);
            assert_eq!(info.limits.subgroup_size, LANES);
        }
    }
}
