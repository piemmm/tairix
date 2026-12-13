//! What the V3D states of itself to `lib/gpu`: one memory, the machine's own,
//! and one family that transfers. Compute, images and drawing are stated as
//! the items that run them land.

use tairix_abi::{DriverError, Duration64};
use tairix_gpu::{
    shared_memory_heap_bytes, DeviceInfo, Features, FormatFeatures, FormatTable, Granularity,
    Limits, MemoryHeap, MemoryProperties, MemoryType, QueueCapabilities, QueueFamily,
};
use tairix_inline::ArrayVec;
use tairix_spirv::Version;

use crate::backend::{DEVICE_ADDRESSES, LARGEST_BLOCK_SLOTS};
use crate::program::LANES;

/// The largest single allocation: the largest power of two whose
/// `LARGEST_BLOCK_SLOTS`, a context's reach, lie within the 4 GiB the GPU
/// addresses.
pub const MAX_ALLOCATION_BYTES: u64 = 1 << (DEVICE_ADDRESSES / LARGEST_BLOCK_SLOTS).ilog2();

const _: () = assert!(
    MAX_ALLOCATION_BYTES * LARGEST_BLOCK_SLOTS <= DEVICE_ADDRESSES
        && 2 * MAX_ALLOCATION_BYTES * LARGEST_BLOCK_SLOTS > DEVICE_ADDRESSES,
    "the largest power of two whose slots the GPU's addresses hold"
);

/// What a buffer's offset into its memory is a multiple of.
pub const BUFFER_ALIGNMENT: u64 = 64;

/// The longest a job runs before its context is lost.
pub const MAX_JOB_SECS: i64 = 10;

/// The V3D's statement on a machine of `total_ram_bytes`.
///
/// # Errors
///
/// [`DriverError::Unsupported`] where the statement holds no room for its
/// parts.
pub fn info(total_ram_bytes: u64) -> Result<DeviceInfo, DriverError> {
    let heap = shared_memory_heap_bytes(total_ram_bytes);
    let mut info = DeviceInfo {
        heaps: ArrayVec::new(),
        memory_types: ArrayVec::new(),
        queue_families: ArrayVec::new(),
        limits: limits(heap),
        capabilities: ArrayVec::new(),
        spirv_version: Version::OLDEST,
        features: Features::NONE,
        formats: FormatTable::from_fn(|_| FormatFeatures::NONE),
    };
    let filed = info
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
                capabilities: QueueCapabilities::TRANSFER,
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

/// The bounds a transfer engine of a heap of `heap` bytes puts on what it is
/// asked: no image, binding or pipeline, as none is stated.
const fn limits(heap: u64) -> Limits {
    Limits {
        max_allocation_size: if heap < MAX_ALLOCATION_BYTES {
            heap
        } else {
            MAX_ALLOCATION_BYTES
        },
        buffer_alignment: BUFFER_ALIGNMENT,
        max_job_time: Duration64::from_secs(MAX_JOB_SECS),
        max_image_dimension_1d: 0,
        max_image_dimension_2d: 0,
        max_image_dimension_3d: 0,
        max_image_array_layers: 0,
        max_sampler_anisotropy: 0,
        max_sampler_lod_bias: 0,
        max_bind_sets: 1,
        max_binding_number: 0,
        max_bind_set_descriptors: 0,
        max_push_constant_bytes: 0,
        uniform_buffer_alignment: BUFFER_ALIGNMENT,
        storage_buffer_alignment: BUFFER_ALIGNMENT,
        uniform_buffer_size_alignment: 4,
        storage_buffer_size_alignment: 4,
        max_uniform_buffer_range: 0,
        max_storage_buffer_range: 0,
        max_storage_image_bytes: 0,
        max_texel_buffer_elements: 0,
        max_workgroup_size: [0; 3],
        max_workgroup_invocations: 0,
        max_workgroup_count: [0; 3],
        max_workgroup_memory: 0,
        max_invocation_memory: 0,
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
