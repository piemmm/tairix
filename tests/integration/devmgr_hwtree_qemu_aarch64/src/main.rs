//! Design D P-3 QEMU integration test (`plans/PI.md`): PID 1 launches the
//! device manager, which reads the discovered hardware tree, parks in
//! `hw_tree_wait`, and on a real generation bump wakes, re-reads and parks
//! again — the reactive observe loop end to end, with no busy poll and no
//! starvation of a single CPU.
//!
//! The run is driven by the device manager's own syscalls, never by incidental
//! records: the source the boot serves the tree through forwards to the
//! production store, and `hw_tree_wait` asks it the generation after
//! registering its caller on `HW_TREE_WAITQ` and before parking. The device
//! manager is its one caller, so a non-empty queue there is it about to park.
//! The first such call publishes a node into the store, a simulated hotplug
//! that bumps the generation and wakes it; the next is its park after it woke
//! and re-read, which passes the run. Publishing from there is safe: no
//! run-queue lock is held before the park commits, and an unpark while the
//! caller still runs only leaves the wake-pending token its park consumes.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
extern crate alloc;

#[cfg(itest_aarch64)]
mod kernel {
    use core::sync::atomic::{AtomicBool, Ordering};

    use alloc::vec::Vec;

    use tairix_abi::blkio::{BlkStatus, FaultDomainState};
    use tairix_abi::hwtree::{HwDeviceClass, HwNode, HW_NODE_ROOT, HW_NODE_ROOT_ID};
    use tairix_abi::Errno;
    use tairix_itest_boot_chassis::{Level, Unjudged};
    use tairix_itest_port_kernel::{fail, pass};
    use tairix_kernel::hwtree_store::{HW_TREE, HW_TREE_SOURCE};
    use tairix_kernel_core::waitq::HW_TREE_WAITQ;
    use tairix_kernel_core::{HwNodeLiveness, HwTreeSource, NodeEndpoints};

    tairix_itest_finisher::failure_table! {
        /// Where the device-manager vertical failed.
        enum Step {
            /// The store refused the hotplug.
            Publish = 1 => "the hardware-tree store refused the simulated hotplug",
        }
    }

    /// The tree source the boot serves: the production store's, driving the
    /// run off the device manager's own generation reads.
    struct Hotplug {
        /// The hotplug is published; the next park passes the run.
        published: AtomicBool,
    }

    impl Hotplug {
        /// Nothing published yet.
        const fn new() -> Self {
            Self {
                published: AtomicBool::new(false),
            }
        }

        /// The device manager is about to park: publish the hotplug the first
        /// time, and pass the run the next.
        fn parking(&self) {
            if self.published.load(Ordering::Acquire) {
                pass("the device manager woke on the hotplug, re-read the tree and parked again");
            }
            // Any node bumps the generation; the store assigns its identity.
            let node = HwNode::new(0, HW_NODE_ROOT, HwDeviceClass::Other);
            if HW_TREE.publish_child(HW_NODE_ROOT_ID, node).is_err() {
                fail(Step::Publish);
            }
            self.published.store(true, Ordering::Release);
        }
    }

    impl HwNodeLiveness for Hotplug {
        fn is_live(&self, node_id: u32) -> bool {
            HW_TREE_SOURCE.is_live(node_id)
        }
    }

    impl HwTreeSource for Hotplug {
        fn generation(&self) -> Result<u64, Errno> {
            // The fast path's check before the caller registers sees an empty
            // queue.
            if !HW_TREE_WAITQ.is_empty() {
                self.parking();
            }
            HW_TREE_SOURCE.generation()
        }

        fn snapshot(&self) -> Result<Vec<u8>, Errno> {
            HW_TREE_SOURCE.snapshot()
        }

        fn node(&self, node_id: u32) -> Result<Option<HwNode>, Errno> {
            HW_TREE_SOURCE.node(node_id)
        }

        fn ancestor_status(&self, node_id: u32) -> Result<BlkStatus, Errno> {
            HW_TREE_SOURCE.ancestor_status(node_id)
        }

        fn for_each_node(&self, visit: &mut dyn FnMut(&HwNode)) -> Result<(), Errno> {
            HW_TREE_SOURCE.for_each_node(visit)
        }

        fn publish(&self, parent_id: u32, node: HwNode) -> Result<u32, Errno> {
            HW_TREE_SOURCE.publish(parent_id, node)
        }

        fn node_endpoints(&self, parent_id: u32, node_id: u32) -> Result<NodeEndpoints, Errno> {
            HW_TREE_SOURCE.node_endpoints(parent_id, node_id)
        }

        fn remove(&self, parent_id: u32, node_id: u32) -> Result<Vec<u32>, Errno> {
            HW_TREE_SOURCE.remove(parent_id, node_id)
        }

        fn set_health(&self, node_id: u32, health: FaultDomainState) -> Result<(), Errno> {
            HW_TREE_SOURCE.set_health(node_id, health)
        }

        fn settle(&self, node_id: u32) -> Result<(), Errno> {
            HW_TREE_SOURCE.settle(node_id)
        }

        fn mark_key_source(&self, node_id: u32) -> Result<(), Errno> {
            HW_TREE_SOURCE.mark_key_source(node_id)
        }
    }

    /// The source the boot serves the tree through.
    static SOURCE: Hotplug = Hotplug::new();

    tairix_itest_boot_chassis::observed_kernel! {
        witness: Unjudged = Unjudged::new(),
        level: Level::Info,
        hw_tree: &SOURCE,
    }
}

#[cfg(not(itest_aarch64))]
fn main() {}
