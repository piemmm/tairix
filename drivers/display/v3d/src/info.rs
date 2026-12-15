//! What the V3D states of itself to `lib/gpu`: one memory, the machine's own,
//! and one family that transfers and computes. Images and drawing are stated
//! as the items that run them land.

use tairix_abi::{DriverError, Duration64};
use tairix_gpu::{
    shared_memory_heap_bytes, DeviceInfo, Features, FormatFeatures, FormatTable, Granularity,
    Limits, MemoryHeap, MemoryProperties, MemoryType, QueueCapabilities, QueueFamily,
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

/// The shader capabilities the compiler runs, by ascending value: `Shader`,
/// and the `Matrix` it implies.
const CAPABILITIES: [Capability; 2] = [Capability::MATRIX, Capability::SHADER];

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
        formats: FormatTable::from_fn(|_| FormatFeatures::NONE),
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
                capabilities: QueueCapabilities::TRANSFER.with(QueueCapabilities::COMPUTE),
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
/// asked: no image or render pipeline, as none is stated.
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
        max_image_dimension_1d: 0,
        max_image_dimension_2d: 0,
        max_image_dimension_3d: 0,
        max_image_array_layers: 0,
        max_sampler_anisotropy: 0,
        max_sampler_lod_bias: 0,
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
        max_storage_image_bytes: 0,
        max_texel_buffer_elements: 0,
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
                QueueCapabilities::TRANSFER.with(QueueCapabilities::COMPUTE)
            );
            let invocations = max_workgroup_invocations(qpus);
            assert_eq!(info.limits.max_workgroup_invocations, invocations);
            assert_eq!(info.limits.max_workgroup_size, [invocations; 3]);
            assert_eq!(info.limits.subgroup_size, LANES);
        }
    }
}
