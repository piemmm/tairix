//! [`RtDriverHost`] — the rt-backed [`DriverHost`] a user-space driver links.

use alloc::sync::Arc;
use core::cell::Cell;
use core::ptr::NonNull;

use tairix_abi::driver::dma::{DmaHost, DmaReach, DmaSlab, PoolId, SlabCoherencyFn, SlabEnd};
use tairix_abi::driver::mailbox::{MailboxChannel, MAILBOX_PROPERTY_WORDS};
use tairix_abi::driver::net::{MacAddress, MAC_ADDRESS_LEN};
use tairix_abi::driver::virtio::VirtioHost;
use tairix_abi::driver::CompletionSignal;
use tairix_abi::driver::{named_register_window, MemoryMapper, MemoryWindow, RegionCaching};
use tairix_abi::hwtree::{dma_carve_window, HwProperty, HwResource, HwResourceKind};
use tairix_abi::mailbox_ipc;
use tairix_abi::{
    CapabilityId, DriverError, DriverHost, DriverKind, Errno, MmioMapError, MmioMapper,
    RegisterWindow,
};
use tairix_caps::CapabilitySet;

use crate::syscalls::{DmaRelease, GrantSyscalls};

/// A locally administered individual address drawn from the kernel's
/// randomness: the one a driver gives a device that names no address of its
/// own.
///
/// # Errors
///
/// The draw's refusal, [`Errno::EntropyNotReady`] while the kernel has no
/// randomness to give.
pub fn local_link_address() -> Result<MacAddress, Errno> {
    let mut octets = [0u8; MAC_ADDRESS_LEN];
    tairix_rt::random_fill(&mut octets)?;
    Ok(MacAddress::local_unicast(octets))
}

/// Maximum number of device-resource grants a driver process holds at start.
///
/// The kernel mints one grant per resource of the driver's matched node, so
/// the table holds exactly as many as a node can carry; a longer list is a
/// packaging defect and is refused fail-closed at construction.
pub const MAX_GRANTS: usize = tairix_abi::HW_NODE_MAX_RESOURCES;

/// One kernel-issued device-resource grant the host can map: the unforgeable
/// handle plus the [`HwResource`] it names.
///
/// A driver process receives these at spawn (the kernel mints one per
/// resource its matched node requested) and learns them
/// through the `resource_grants` syscall; [`RtDriverHost::from_grants_query`]
/// builds the host's grant table from that delivery. The single wire/owning
/// definition lives in `lib/abi` ([`tairix_abi::hwtree::GrantedResource`]) —
/// the kernel serialises it and this host decodes it, one type for both ends — and is re-exported here so a driver names it through
/// its host crate.
pub use tairix_abi::hwtree::GrantedResource;

/// The user-space driver host: maps kernel-issued device-resource grants over
/// the `mmio_map` / `dma_alloc` syscalls.
///
/// Implements [`DriverHost`] (the entry surface a driver's `register`
/// consumes), [`MmioMapper`] (register-window mapping), and [`VirtioHost`]
/// (the DMA-buffer carve a bus driver allocates its device-shared structures
/// from) over one small table of grants. See the crate-level docs for the
/// design and the "not a privileged path" contract.
pub struct RtDriverHost<S: GrantSyscalls> {
    caps: CapabilitySet,
    syscalls: S,
    grants: [Option<GrantedResource>; MAX_GRANTS],
    dma_pool: PoolId,
    next_slot: Cell<usize>,
    coherency: Option<SlabCoherencyFn>,
    /// The kernel-issued [`tairix_abi::IrqHandle`] for this driver's granted
    /// interrupt line, bound lazily on the first [`VirtioHost::notify_wait`]
    /// and cached so the line is bound at most once. `0`
    /// ([`tairix_abi::IrqHandle::INVALID`]) is the unbound sentinel — a real
    /// handle is always `≥ 1` (no repeated bind syscall).
    irq_handle: Cell<u64>,
    /// The grant slot of the `Dma` window every carve goes under, when the
    /// driver chose one; otherwise the node's first `Dma` grant.
    dma_window: Option<usize>,
    /// The shared buffer has been handed out ([`Self::shared_buffer`]).
    shared_taken: Cell<bool>,
    /// What the driver's device reaches, stated with every carve.
    dma_reach: Cell<DmaReach>,
    /// What every carve's free goes through, shared by each slab carved, so
    /// no slab reaches back into the host however it is moved or borrowed.
    dma_release: Cell<Option<Arc<CarveRelease<S::Release>>>>,
}

/// The grant a carve was made under and the seam its free goes through.
struct CarveRelease<R> {
    release: R,
    handle: u64,
}

impl<S: GrantSyscalls> RtDriverHost<S> {
    /// Build a host over the load-time capability set `caps`, the syscall seam
    /// `syscalls`, and the kernel-issued `grants`.
    ///
    /// `coherency` is the cache-maintenance shim for a **non-coherent** DMA
    /// interconnect (a PCIe master that does not snoop the
    /// CPU caches); pass `None` on a coherent interconnect (and for the QEMU
    /// `virt` stand-in), where the kernel's coherent carve needs no CPU-side
    /// maintenance. The shim is supplied by the (architecture-aware) driver
    /// process, never synthesised here, so this crate stays platform-neutral.
    ///
    /// # Errors
    ///
    /// [`DriverError::LengthOutOfRange`] if `grants` holds more than
    /// [`MAX_GRANTS`] entries (a packaging defect, refused fail-closed).
    pub fn new(
        caps: CapabilitySet,
        syscalls: S,
        grants: &[GrantedResource],
        coherency: Option<SlabCoherencyFn>,
    ) -> Result<Self, DriverError> {
        if grants.len() > MAX_GRANTS {
            return Err(DriverError::LengthOutOfRange);
        }
        let mut host = Self::empty(caps, syscalls, coherency);
        for (slot, granted) in host.grants.iter_mut().zip(grants) {
            *slot = Some(*granted);
        }
        Ok(host)
    }

    /// Build a host by querying the kernel for the grants it minted for this
    /// driver process — the production path a `devmgr`-autoloaded driver
    /// uses at start-up (`plans/PI.md` P10 chunk 5d-2).
    ///
    /// Issues the `resource_grants` syscall through `syscalls` into a
    /// fixed-capacity buffer (sized for [`MAX_GRANTS`], so the call is
    /// allocation-free and works before the userland heap, `plans/SPAWN.md`
    /// `SP5b`), decodes the delivered [`GrantedResource`] records, and builds
    /// the host's grant table from them. The kernel minted one grant per
    /// [`HwResource`] the driver's matched node requested,
    /// so the table is exactly the resources this driver may map — no more.
    ///
    /// `coherency` is the cache-maintenance shim for a non-coherent DMA
    /// interconnect, exactly as for [`Self::new`].
    ///
    /// # Errors
    ///
    /// Fails closed, answering no host:
    /// [`DriverError::LengthOutOfRange`] if the kernel minted more grants than
    /// [`MAX_GRANTS`] (a packaging defect — the delivery would not fit), and
    /// [`DriverError::Unsupported`] for any other kernel refusal or an
    /// impossible delivery (a byte count past the buffer, a partial record,
    /// or a record that fails to decode).
    pub fn from_grants_query(
        caps: CapabilitySet,
        syscalls: S,
        coherency: Option<SlabCoherencyFn>,
    ) -> Result<Self, DriverError> {
        // Read the kernel-minted grant set into a fixed buffer sized for the
        // host's `MAX_GRANTS` cap — allocation-free.
        let mut buf = [0u8; MAX_GRANTS * GrantedResource::WIRE_LEN];
        let mut host = Self::empty(caps, syscalls, coherency);
        let ret = host.syscalls.resource_grants(&mut buf);
        if ret < 0 {
            // -errno: a `BufferTooSmall` means the kernel minted more than
            // `MAX_GRANTS` grants (a packaging defect); any other code is a
            // kernel refusal. Both fail closed.
            return Err(grants_query_error(ret));
        }
        // `ret >= 0` (checked above); a byte count the kernel wrote into a
        // buffer it was handed, so it fits `usize` on every target — but
        // convert fail-closed rather than truncating.
        let Ok(written) = usize::try_from(ret) else {
            return Err(DriverError::Unsupported);
        };
        // The kernel writes whole records into the buffer it was handed; a
        // length past the buffer or not a whole number of records is an
        // impossible delivery — refuse it rather than decode garbage
        // (validate every input).
        if written > buf.len() || written % GrantedResource::WIRE_LEN != 0 {
            return Err(DriverError::Unsupported);
        }
        let (records, _) = buf[..written].as_chunks::<{ GrantedResource::WIRE_LEN }>();
        for (slot, record) in host.grants.iter_mut().zip(records) {
            *slot =
                Some(GrantedResource::from_bytes(record).map_err(|_| DriverError::Unsupported)?);
        }
        Ok(host)
    }

    /// The [`HwResource`]s the kernel granted this driver, in delivery order.
    ///
    /// A driver process derives its concrete bring-up inputs — the register
    /// BAR window and the DMA aperture bound — from the same grant set the
    /// host maps over, rather than re-querying the kernel: the host is built
    /// from the delivered grants once and this exposes them read-only so the
    /// driver's start-up reads them without a second `resource_grants`
    /// syscall. The grants are exactly the resources the
    /// matched node requested — no more.
    pub fn resources(&self) -> impl Iterator<Item = &HwResource> + Clone {
        self.grants.iter().flatten().map(|slot| &slot.resource)
    }

    /// A host holding no grants yet, which [`Self::new`] and
    /// [`Self::from_grants_query`] fill.
    fn empty(caps: CapabilitySet, syscalls: S, coherency: Option<SlabCoherencyFn>) -> Self {
        Self {
            caps,
            syscalls,
            grants: [None; MAX_GRANTS],
            dma_pool: PoolId::fresh(),
            next_slot: Cell::new(0),
            coherency,
            irq_handle: Cell::new(0),
            dma_window: None,
            shared_taken: Cell::new(false),
            dma_reach: Cell::new(DmaReach::FULL),
            dma_release: Cell::new(None),
        }
    }

    /// Carve every DMA buffer under `window` rather than the one
    /// [`dma_carve_window`] picks: a node reaching memory and peripherals
    /// through separate windows carries several, and only the device knows
    /// which one reaches memory.
    ///
    /// # Errors
    ///
    /// * [`DriverError::NotFound`] if no delivered `Dma` grant is `window`.
    /// * [`DriverError::Busy`] once a buffer has been carved, whose free must
    ///   go through the window it came from.
    pub fn select_dma_window(&mut self, window: &HwResource) -> Result<(), DriverError> {
        if self.next_slot.get() != 0 {
            return Err(DriverError::Busy);
        }
        let slot = self
            .grants
            .iter()
            .position(|slot| {
                slot.as_ref().is_some_and(|slot| {
                    slot.resource.kind() == Some(HwResourceKind::Dma) && slot.resource == *window
                })
            })
            .ok_or(DriverError::NotFound)?;
        self.dma_window = Some(slot);
        Ok(())
    }

    /// The kernel-issued handle of the delivered grant naming exactly
    /// `resource`, or [`None`] when none does — what a driver passes a
    /// syscall that takes a grant handle.
    #[must_use]
    pub fn grant_handle(&self, resource: &HwResource) -> Option<u64> {
        self.grants
            .iter()
            .flatten()
            .find(|slot| slot.resource == *resource)
            .map(|slot| slot.handle)
    }

    /// Find the grant covering the mappable window `[req_base, req_base + len)`
    /// and the request's offset into that grant's mapped window.
    ///
    /// Only [`HwResourceKind::Mmio`] (CPU/identity space),
    /// [`HwResourceKind::Framebuffer`] (a CPU-addressed scan-out window),
    /// and [`HwResourceKind::BusWindow`] (outbound PCIe-bus space) grants
    /// are mappable windows. A [`BusWindow`](HwResourceKind::BusWindow)
    /// is addressed in PCIe-bus space (its [`translated_base`]), so a BAR the
    /// driver names by its bus address resolves to the same offset into the
    /// CPU window the kernel mapped — the bridge's bus→CPU translation, performed once here rather than in the
    /// architecture-neutral PCI walk.
    ///
    /// Returns the matching slot and the in-window byte `offset`, or `None`
    /// if no grant covers the whole request (fail closed).
    ///
    /// [`translated_base`]: HwResource::translated_base
    fn resolve(&self, req_base: u64, len: usize) -> Option<(&GrantedResource, u64)> {
        let req_end = req_base.checked_add(len as u64)?;
        for slot in self.grants.iter().flatten() {
            // A DMA constraint, IRQ line, port range or memory region is no
            // register window (validate the kind).
            let Some(window_start) = slot.resource.register_window_base() else {
                continue;
            };
            let window_end = window_start.checked_add(slot.resource.length())?;
            if req_base >= window_start && req_end <= window_end {
                return Some((slot, req_base - window_start));
            }
        }
        None
    }

    /// The record a carve under grant `handle` is freed through, made once and
    /// shared by every carve under it.
    ///
    /// # Errors
    ///
    /// [`DriverError::OutOfMemory`] when the heap refuses the record.
    fn carve_release(&self, handle: u64) -> Result<Arc<CarveRelease<S::Release>>, DriverError> {
        let release = match self.dma_release.take() {
            Some(release) if release.handle == handle => release,
            _ => Arc::try_new(CarveRelease {
                release: self.syscalls.dma_release(),
                handle,
            })
            .map_err(|_| DriverError::OutOfMemory)?,
        };
        self.dma_release.set(Some(Arc::clone(&release)));
        Ok(release)
    }

    /// The DMA-constraint grant carves go under: the selected window, else
    /// [`dma_carve_window`]'s.
    fn dma_grant(&self) -> Option<&GrantedResource> {
        if let Some(index) = self.dma_window {
            return self.grants.get(index)?.as_ref();
        }
        let window = dma_carve_window(self.resources())?;
        self.grants
            .iter()
            .flatten()
            .find(|slot| slot.resource == *window)
    }

    /// The interrupt line of the driver's [`HwResourceKind::Irq`] grant, if it
    /// was granted one. [`HwResource::base`] holds the
    /// first line of an IRQ resource; an out-of-range line value is refused
    /// fail-closed (a `u32` line cannot exceed the kernel's bind ceiling once
    /// truncated — the kernel re-validates on the far side of the trap).
    pub fn irq_line(&self) -> Option<u32> {
        let slot = self
            .grants
            .iter()
            .flatten()
            .find(|slot| slot.resource.kind() == Some(HwResourceKind::Irq))?;
        u32::try_from(slot.resource.base()).ok()
    }

    /// The firmware-published link-layer address the driver's matched node
    /// carried, or [`None`] when it carried none.
    ///
    /// A NIC whose factory MAC is not readable from its own registers learns
    /// it here rather than inventing one; a node that published none yields
    /// [`None`] so the driver can refuse rather than come up on a made-up
    /// address (fail closed).
    #[must_use]
    pub fn link_address(&self) -> Option<[u8; MAC_ADDRESS_LEN]> {
        self.grants
            .iter()
            .flatten()
            .find_map(|slot| slot.resource.link_address_octets())
    }

    /// Bind the driver's granted device interrupt line, caching the
    /// kernel-minted handle so the bind syscall runs at most once.
    ///
    /// [`VirtioHost::notify_wait`] binds lazily through this same path, but
    /// a driver whose event loop *depends* on the interrupt park calls this
    /// explicitly at bring-up and fails loud on an error — silently
    /// degrading to a re-poll loop when the park cannot work is the
    /// busy-wait the charter forbids. Because `irq_bind` is an audited
    /// syscall a harness or supervisor treats as the driver's readiness
    /// witness, the call belongs *after* the device is live (e.g. as
    /// `VirtioInput::open_armed`'s arm step): binding before the device can
    /// accept an event advertises readiness inside the window where the
    /// event would be silently dropped.
    ///
    /// # Errors
    ///
    /// * [`DriverError::PermissionDenied`] — the host was built without
    ///   `CAP_IRQ_BIND`, so the bind trap would be refused.
    /// * [`DriverError::NotFound`] — the delivered grants carry no IRQ
    ///   line (an unbound or mis-provisioned node).
    /// * [`DriverError::DeviceFault`] — the kernel refused the bind.
    pub fn bind_irq(&self) -> Result<(), DriverError> {
        if self.irq_handle.get() != 0 {
            return Ok(());
        }
        // Capability before the trap; the kernel re-checks `CAP_IRQ_BIND`
        // regardless.
        if !self.caps.contains(CapabilityId::IRQ_BIND) {
            return Err(DriverError::PermissionDenied);
        }
        let Some(line) = self.irq_line() else {
            return Err(DriverError::NotFound);
        };
        let ret = self.syscalls.irq_bind(line);
        if ret <= 0 {
            return Err(DriverError::DeviceFault);
        }
        #[allow(clippy::cast_sign_loss)]
        // `ret > 0` checked above; it is a kernel-minted handle.
        self.irq_handle.set(ret as u64);
        Ok(())
    }

    /// The kernel-minted handle for the driver's bound interrupt line, or
    /// [`None`] while nothing has bound it yet.
    ///
    /// A driver whose event loop parks on a *wait set* over several sources
    /// (a device-channel serve loop waiting on {call endpoint, device IRQ})
    /// needs the handle itself rather than [`Self::notify_wait`]. Reading it
    /// from the host is what keeps the bind single: a driver that instead
    /// called the bind trap itself would bind the same line twice — once
    /// directly and once through this host's lazy path — and the kernel
    /// refuses a second binding of a line.
    #[must_use]
    pub fn irq_handle(&self) -> Option<u64> {
        match self.irq_handle.get() {
            0 => None,
            handle => Some(handle),
        }
    }

    /// Park on the driver's granted device interrupt line until it fires or
    /// `timeout_ns` elapses, binding the line lazily through
    /// [`bind_irq`](Self::bind_irq).
    ///
    /// Returns `true` only on a genuine fire. A timeout and a refusal (no
    /// granted line, no `CAP_IRQ_BIND`, a revoked handle) are
    /// indistinguishable in effect — the caller's recourse either way is its
    /// own deadline check — so both report `false`, and neither ever spins.
    /// A driver whose event loop *depends* on the park preflights
    /// [`bind_irq`](Self::bind_irq) and fails loud rather than relying on
    /// this.
    pub fn wait_irq(&self, timeout_ns: u64) -> bool {
        if self.bind_irq().is_err() {
            return false;
        }
        self.syscalls.irq_wait(self.irq_handle.get(), timeout_ns) == 0
    }

    /// The value the driver's matched node states for `key`, or [`None`] when
    /// it states none.
    #[must_use]
    pub fn property(&self, key: HwProperty) -> Option<u64> {
        self.grants
            .iter()
            .flatten()
            .filter_map(|slot| slot.resource.property_value().ok())
            .find_map(|(held, value)| (held == key).then_some(value))
    }

    /// The call-endpoint id of the single [`HwResourceKind::Endpoint`]
    /// grant the driver's matched node carried, or `None` if it holds no
    /// such grant.
    ///
    /// [`HwResource::base`] holds the endpoint id of an endpoint grant. The
    /// driver names this id in `ipc_call` to reach the transport its node
    /// forwarded — a class driver's URB endpoint, a volume manager's blkio
    /// endpoint — and the kernel admits the call only because the driver
    /// inherited this per-endpoint grant (no ambient authority — it cannot
    /// reach another node's endpoint).
    #[must_use]
    pub fn endpoint_grant(&self) -> Option<u64> {
        self.grants
            .iter()
            .flatten()
            .find(|slot| slot.resource.kind() == Some(HwResourceKind::Endpoint))
            .map(|slot| slot.resource.base())
    }

    /// The kernel-issued grant handle naming the driver's single
    /// [`HwResourceKind::Port`] range, or `None` if it holds no port grant.
    ///
    /// A port-addressed legacy device has nothing to map: the driver names
    /// this handle in `port_read` / `port_write`, and the kernel resolves it
    /// owner-checked and re-bounds `port .. port + width` inside the grant's
    /// own range on every trap. The handle therefore carries no authority of
    /// its own — it can only reach the ports the matched node requested. The
    /// range itself comes from
    /// [`sole_port_range`](tairix_abi::driver::sole_port_range) over
    /// [`resources`](Self::resources), which is what a driver bounds its own
    /// register offsets against before the first transfer.
    #[must_use]
    pub fn port_grant(&self) -> Option<u64> {
        self.grants
            .iter()
            .flatten()
            .find(|slot| slot.resource.kind() == Some(HwResourceKind::Port))
            .map(|slot| slot.handle)
    }

    /// Map the cross-process shared data buffer the driver was granted,
    /// returning its base and the region's byte length — the kernel's own
    /// record, so the driver sizes its view of the shared bytes from the
    /// kernel's answer, never the granting task's claim.
    ///
    /// Resolves the single [`HwResourceKind::Shared`] grant its matched
    /// node carried and maps it through `shm_map`; the granting driver
    /// created the region and forwarded the grant, so this driver maps
    /// the *same* frames without holding any DMA authority. Fails closed
    /// if no shared grant was delivered or the map is refused.
    ///
    /// # Errors
    ///
    /// * [`DriverError::NotFound`] if the driver holds no shared-region grant
    ///   (an unbound or mis-provisioned interface node).
    /// * [`DriverError::PermissionDenied`] if the kernel refuses the map (the
    ///   driver lacks `CAP_SHM`), else [`DriverError::Unsupported`] for any
    ///   other kernel refusal.
    pub(crate) fn map_shared(&self) -> Result<(NonNull<u8>, usize), DriverError> {
        let slot = self
            .grants
            .iter()
            .flatten()
            .find(|slot| slot.resource.kind() == Some(HwResourceKind::Shared))
            .ok_or(DriverError::NotFound)?;
        let mut len: u64 = 0;
        let base = self
            .syscalls
            .shm_map(slot.handle, &mut len)
            .map_err(|ret| match Errno::try_from_syscall(ret) {
                Some(Errno::PermissionDenied) => DriverError::PermissionDenied,
                _ => DriverError::Unsupported,
            })?;
        // A length the host's address width cannot hold is a kernel-side
        // inconsistency; refuse it rather than truncate.
        let len = usize::try_from(len).map_err(|_| DriverError::Unsupported)?;
        Ok((base, len))
    }
}

impl<S: GrantSyscalls> RtDriverHost<S> {
    /// The driver's granted shared buffer, mapped whole: the kernel's own
    /// length for it, at least `least` bytes. A second call is refused, so
    /// the buffer is one exclusive slice for the life of the process.
    ///
    /// # Errors
    ///
    /// * [`DriverError::Busy`] once handed out.
    /// * [`DriverError::NotFound`] without a shared-region grant.
    /// * [`DriverError::PermissionDenied`] when the kernel refuses the map,
    ///   [`DriverError::Unsupported`] for any other refusal.
    /// * [`DriverError::LengthOutOfRange`] for a region shorter than `least`
    ///   or at an address no slice may be built over.
    pub fn shared_buffer(&self, least: usize) -> Result<&'static mut [u8], DriverError> {
        if self.shared_taken.replace(true) {
            return Err(DriverError::Busy);
        }
        let (base, len) = self.map_shared()?;
        let sliceable =
            isize::try_from(len).is_ok() && base.addr().get().checked_add(len).is_some();
        if !sliceable || len < least {
            return Err(DriverError::LengthOutOfRange);
        }
        // SAFETY: `map_shared` had the kernel map `len` bytes read-write at
        // `base` into this process, its own record of the region's size, for
        // the rest of the process's life: a driver's node grant is not
        // unmapped while it runs. `shared_taken` makes this the only slice
        // ever built over the region in this process, so the `&mut` is
        // exclusive on this side; the serving driver writes the region only
        // while it answers this driver's own blocking calls.
        Ok(unsafe { core::slice::from_raw_parts_mut(base.as_ptr(), len) })
    }

    /// The firmware file `pin` names, read whole from the bundle this driver
    /// was loaded from and held to the pin: its exact size and SHA-256. The
    /// store vouches for nothing it serves; the pin is the check.
    ///
    /// # Errors
    ///
    /// * [`DriverError::PermissionDenied`] for a driver the store did not
    ///   load from a bundle carrying firmware.
    /// * [`DriverError::NotFound`] for a file its bundle lacks.
    /// * [`DriverError::SignatureInvalid`] for a file that is not the pinned
    ///   one, [`DriverError::BadMagic`] for a malformed answer.
    /// * [`DriverError::LengthOutOfRange`] for a pin of no bytes or past
    ///   [`FIRMWARE_FILE_MAX`](tairix_abi::driver::firmware::FIRMWARE_FILE_MAX).
    /// * [`DriverError::OutOfMemory`] when the file cannot be held, and
    ///   [`DriverError::DeviceFault`] for any other refusal.
    pub fn read_firmware(
        &self,
        pin: &tairix_abi::driver::firmware::FirmwarePin,
    ) -> Result<alloc::vec::Vec<u8>, DriverError> {
        crate::firmware::read(&self.syscalls, pin)
    }
}

/// A register window grant a driver maps and gives back: a device whose
/// reset the kernel holds is reset only with every window of it given back,
/// and mapped again after. It holds nothing of the host's, so the thread
/// driving the device owns it.
pub struct WindowGrant<S: GrantSyscalls> {
    syscalls: S,
    handle: u64,
    phys: u64,
    len: u64,
}

impl<S: GrantSyscalls> RtDriverHost<S> {
    /// The register window grant named `name`, mapped through `syscalls`, or
    /// `None` for none, or without [`CapabilityId::MMIO_MAP`] to map it.
    pub fn window_grant<T: GrantSyscalls>(
        &self,
        name: &[u8],
        syscalls: T,
    ) -> Option<WindowGrant<T>> {
        if !self.caps.contains(CapabilityId::MMIO_MAP) {
            return None;
        }
        let (phys, len) = named_register_window(self.resources(), name).ok()?;
        let (slot, 0) = self.resolve(phys, len)? else {
            return None;
        };
        Some(WindowGrant {
            syscalls,
            handle: slot.handle,
            phys,
            len: len as u64,
        })
    }
}

impl<S: GrantSyscalls> WindowGrant<S> {
    /// Map `len` bytes at `offset` into the window.
    ///
    /// # Errors
    ///
    /// [`DriverError::OutOfRange`] past the window or for no bytes, and the
    /// kernel's refusal: [`DriverError::DeviceOffline`] while the kernel
    /// holds the device, [`DriverError::Busy`] while it resets it.
    pub fn map(&self, offset: u64, len: usize) -> Result<RegisterWindow, DriverError> {
        let within = offset
            .checked_add(len as u64)
            .is_some_and(|end| len > 0 && end <= self.len);
        let phys = self.phys.checked_add(offset).filter(|_| within);
        let Some(phys) = phys else {
            return Err(DriverError::OutOfRange);
        };
        let base = self
            .syscalls
            .mmio_map(self.handle, offset, len, None)
            .map_err(memory_error)?;
        // SAFETY: `mmio_map` mapped exactly `[offset, offset + len)` of the
        // granted window, caching-disabled and never executable, into this
        // process alone, and it stays mapped until `unmap` hands this window
        // back (`GrantSyscalls`' contract); the window is moved into `unmap`,
        // so nothing reaches the mapping after.
        Ok(unsafe { RegisterWindow::from_mapping(phys, base, len) })
    }

    /// Give `window`, which [`Self::map`] mapped, back.
    ///
    /// # Errors
    ///
    /// The kernel's refusal, the window kept.
    pub fn unmap(&self, window: RegisterWindow) -> Result<(), (RegisterWindow, DriverError)> {
        match self.syscalls.mmio_unmap(window.mapped_at() as u64) {
            0 => Ok(()),
            ret => Err((window, memory_error(ret))),
        }
    }
}

impl<S: GrantSyscalls> MmioMapper for RtDriverHost<S> {
    fn map_window(&self, phys_base: u64, len: usize) -> Result<RegisterWindow, MmioMapError> {
        // Capability before state; the kernel re-checks.
        if !self.caps.contains(CapabilityId::MMIO_MAP) {
            return Err(MmioMapError::CapabilityMissing);
        }
        if len == 0 {
            return Err(MmioMapError::InvalidRegion);
        }
        let (grant, offset) = self
            .resolve(phys_base, len)
            .ok_or(MmioMapError::InvalidRegion)?;
        // Just the sub-region: a BAR inside a large outbound aperture costs its
        // own length of the process's device window, not the aperture's.
        let base = self
            .syscalls
            .mmio_map(grant.handle, offset, len, None)
            .map_err(mmio_error)?;
        // SAFETY: `mmio_map` mapped exactly `[offset, offset + len)` of
        // `grant`'s window (never executable) afresh, into this process alone,
        // and it stays mapped until this window is handed back
        // (`GrantSyscalls`' contract), so no other window reaches those `len`
        // bytes. `resolve` placed `[phys_base, phys_base + len)` at `offset`
        // in that window, so `phys_base` is the device address of `base[0]`.
        Ok(unsafe { RegisterWindow::from_mapping(phys_base, base, len) })
    }
}

impl<S: GrantSyscalls> MemoryMapper for RtDriverHost<S> {
    fn map_memory(
        &self,
        region: &HwResource,
        offset: u64,
        len: usize,
        caching: RegionCaching,
    ) -> Result<MemoryWindow, DriverError> {
        // Capability before state; the kernel re-checks.
        if !self.caps.contains(CapabilityId::MMIO_MAP) {
            return Err(DriverError::PermissionDenied);
        }
        let slot = self
            .grants
            .iter()
            .flatten()
            .find(|slot| {
                slot.resource == *region
                    && slot.resource.kind() == Some(HwResourceKind::MemoryRegion)
            })
            .ok_or(DriverError::NotFound)?;
        let base = self
            .syscalls
            .mmio_map(slot.handle, offset, len, Some(caching))
            .map_err(memory_error)?;
        // SAFETY: `mmio_map` mapped exactly `[offset, offset + len)` of the
        // granted region, readable and writable, into this process alone, and
        // it stays mapped until `unmap_memory` hands this window back
        // (`GrantSyscalls`' contract).
        Ok(unsafe { MemoryWindow::from_mapping(offset, base, len) })
    }

    fn unmap_memory(&self, window: MemoryWindow) -> Result<(), (MemoryWindow, DriverError)> {
        match self.syscalls.mmio_unmap(window.mapped_at() as u64) {
            0 => Ok(()),
            ret => Err((window, memory_error(ret))),
        }
    }
}

impl<S: GrantSyscalls> DmaHost for RtDriverHost<S> {
    fn alloc_dma_zeroed(&self, size: usize) -> Result<DmaSlab, DriverError> {
        // Capability before state; the kernel re-checks.
        if !self.caps.contains(CapabilityId::MEM_DMA) {
            return Err(DriverError::PermissionDenied);
        }
        if size == 0 {
            return Err(DriverError::BufferTooSmall);
        }
        let grant = self.dma_grant().ok_or(DriverError::Unsupported)?;
        // Had before the carve, so memory the heap refuses carves nothing.
        let release = self.carve_release(grant.handle)?;
        let mut device: u64 = 0;
        let ptr = self
            .syscalls
            .dma_alloc(grant.handle, size, self.dma_reach.get(), &mut device)
            .map_err(dma_error)?;
        let slot = self.next_slot.get();
        self.next_slot.set(slot.wrapping_add(1));
        // SAFETY: `dma_alloc` carved exactly `size` bytes of zeroed,
        // coherent, `RW` (non-executable), guard-bracketed memory mapped
        // contiguously into this process's own address space, until its
        // release frees it (`GrantSyscalls`' contract). `ptr` is its
        // non-null, page-aligned CPU base and `device` its device-visible
        // base; the region is exclusively this slab's (a fresh carve per
        // call). `pool` is a strong reference to the release record the
        // slab's free takes back, so it stays valid however long the slab
        // lives, and it is `Send + Sync` for a slab dropped on another
        // thread.
        let slab = unsafe {
            DmaSlab::from_pool(
                device,
                ptr,
                size,
                self.dma_pool,
                slot,
                Arc::into_raw(release).cast::<()>(),
                release_carve::<S::Release>,
            )
        };
        Ok(match self.coherency {
            Some(coherency) => slab.with_coherency(coherency),
            None => slab,
        })
    }

    fn device_quiesced(&self) {
        // A driver without `CAP_MEM_DMA` never carved, and nor did an earlier
        // instance of it; skip the call rather than have the kernel refuse it.
        if self.caps.contains(CapabilityId::MEM_DMA) {
            let _ = self.syscalls.dma_quiesced();
        }
    }

    fn narrow_dma_reach(&self, reach: DmaReach) -> Result<(), DriverError> {
        self.dma_reach.set(self.dma_reach.get().min(reach));
        Ok(())
    }
}

/// Drop-path shim invoked by [`DmaSlab::drop`] for a slab minted by
/// [`RtDriverHost::alloc_dma_zeroed`]: releases the carve based at `cpu`
/// through the `dma_free` syscall, under the grant it was carved under.
///
/// A kernel refusal is dropped — `Drop` cannot propagate an error, and a carve
/// still live when the process exits passes to its node's DMA quarantine, so a
/// missed free costs memory until the node's next driver quiesces the device,
/// never soundness.
///
/// # Safety
///
/// Mirrors the [`SlabFreeFn`](tairix_abi::driver::dma::SlabFreeFn) contract:
/// `pool` is the strong reference to a [`CarveRelease<R>`] the carve leaked
/// into its slab, taken back exactly once, here.
unsafe fn release_carve<R: DmaRelease>(
    pool: *const (),
    cpu: NonNull<u8>,
    _slot: usize,
    _len: usize,
    end: SlabEnd,
) {
    // SAFETY: per the function contract; this ends the slab's reference.
    let release = unsafe { Arc::from_raw(pool.cast::<CarveRelease<R>>()) };
    if end == SlabEnd::Withheld {
        return;
    }
    let _ = release
        .release
        .dma_free(release.handle, cpu.as_ptr().addr() as u64);
}

impl<S: GrantSyscalls> VirtioHost for RtDriverHost<S> {
    /// Parks on the driver's granted device interrupt line until the device
    /// signals queue activity, `timeout_ns` elapses, or the wait is
    /// otherwise refused (an interrupt-driven driver parks, never
    /// busy-spins). A virtio device raises one MSI/MMIO line (not
    /// per-queue), so `queue_index` is not part of the wait key: the driver
    /// re-scans every used ring on wake.
    ///
    /// The line is bound lazily on the first call through [`Self::bind_irq`]
    /// and cached, so the bind syscall runs at most once. The kernel
    /// re-arms the line across each park on the driver's behalf — the
    /// driver holds no controller access — so this just `irq_wait`s the
    /// bound handle with the caller's own budget. A driver granted no IRQ
    /// line (or lacking `CAP_IRQ_BIND`) cannot park at all, and the kernel's
    /// `-errno` refusal is indistinguishable in effect from a silent
    /// device, so both report [`CompletionSignal::TimedOut`] — fail closed
    /// rather than letting a driver mistake "the wait could not even start"
    /// for a completion it never saw. A driver whose event loop *depends* on
    /// the park preflights `bind_irq` and fails loud instead of relying on
    /// this silent fallback.
    fn notify_wait(&self, _queue_index: u16, timeout_ns: u64) -> CompletionSignal {
        // One park definition ([`Self::wait_irq`]): a genuine fire is a
        // completion, and a timeout or a refusal both collapse to
        // `TimedOut`, because the caller's only recourse either way is to
        // fail the outstanding transfer closed rather than park again.
        if self.wait_irq(timeout_ns) {
            CompletionSignal::Fired
        } else {
            CompletionSignal::TimedOut
        }
    }

    fn now_ns(&self) -> u64 {
        self.syscalls.clock_get()
    }
}

impl<S: GrantSyscalls> MailboxChannel for RtDriverHost<S> {
    /// Marshal one [`MAILBOX_PROPERTY_WORDS`]-word property exchange over the
    /// kernel's synchronous call surface to the user-space mailbox service
    /// ([`mailbox_ipc::MAILBOX_ENDPOINT`]): encode the request, `ipc_call`,
    /// and decode the firmware's response back into `message` in place.
    ///
    /// The host owns no doorbell registers and no DMA buffer here — the
    /// `vcmailbox` service does — so this is purely the client side of the
    /// IPC. The kernel gates the call by the
    /// endpoint's required send capability (`CAP_MAILBOX`) and copies both
    /// buffers through the validated boundary; this host adds no authority. Every failure path fails closed to a
    /// [`DriverError`], never a panic.
    fn exchange(&self, message: &mut [u32; MAILBOX_PROPERTY_WORDS]) -> Result<(), DriverError> {
        let mut request = [0u8; mailbox_ipc::REQUEST_LEN];
        mailbox_ipc::encode_request(&mut request, message)
            .map_err(|_| DriverError::BufferTooSmall)?;
        let mut reply = [0u8; mailbox_ipc::REPLY_LEN];
        let ret = self
            .syscalls
            .ipc_call(mailbox_ipc::MAILBOX_ENDPOINT, &request, &mut reply);
        if ret < 0 {
            return Err(
                Errno::try_from_syscall(ret).map_or(DriverError::DeviceFault, service_refusal)
            );
        }
        // `ret >= 0` checked above; the result is then clamped to `reply.len()`,
        // so any truncation on a 32-bit target cannot drive an out-of-bounds
        // slice (defence in depth).
        #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
        let n = (ret as usize).min(reply.len());
        mailbox_ipc::decode_reply(&reply[..n], message).map_err(service_refusal)
    }
}

impl<S: GrantSyscalls> DriverHost for RtDriverHost<S> {
    fn has_capability(&self, cap: CapabilityId) -> bool {
        self.caps.contains(cap)
    }

    fn kind(&self) -> DriverKind {
        DriverKind::UserSpace
    }

    fn machine(&self) -> Option<tairix_abi::BootFacts> {
        self.syscalls.boot_facts()
    }

    fn mmio_mapper(&self) -> Option<&dyn MmioMapper> {
        Some(self)
    }

    fn dma_host(&self) -> Option<&dyn DmaHost> {
        Some(self)
    }

    fn mailbox(&self) -> Option<&dyn MailboxChannel> {
        // Every rt-backed host can reach the firmware-mailbox service through
        // the kernel's call surface; whether a given driver *may* is enforced
        // kernel-side by the endpoint's `CAP_MAILBOX` send gate, not here. A driver without the capability simply has its
        // `exchange` fail closed.
        Some(self)
    }

    fn emit_node(&self, node: tairix_abi::HwNode) -> Result<(), DriverError> {
        // Publish the enumerated child through the `hw_emit_node` syscall so
        // the device manager autoloads its driver in turn. The host adds no authority: the kernel gates the call by
        // `CAP_HW_EMIT` and admits the node only when every resource it
        // requests is covered by one of this driver's own grants (no ambient authority). A refusal fails closed.
        let ret = self.syscalls.hw_emit_node(&node);
        if ret < 0 {
            return Err(
                Errno::try_from_syscall(ret).map_or(DriverError::DeviceFault, emit_node_error)
            );
        }
        Ok(())
    }

    fn alloc_msi(&self) -> Result<tairix_abi::MsiAllocation, DriverError> {
        self.syscalls.msi_alloc().map_err(|ret| {
            Errno::try_from_syscall(ret).map_or(DriverError::DeviceFault, msi_alloc_error)
        })
    }
}

/// Map a refused `mmio_map` result to a [`MmioMapError`].
///
/// `ret` is `-errno`, or a base no pointer can be formed at, which the kernel
/// never answers for a real mapping (treated as a platform failure). The
/// capability was already checked locally, so a kernel
/// `PermissionDenied` here still maps to [`MmioMapError::CapabilityMissing`]
/// (the authoritative kernel verdict); a bad/forged grant or out-of-range
/// window maps to [`MmioMapError::InvalidRegion`]; anything else is an
/// [`MmioMapError::Unsupported`] platform refusal.
fn mmio_error(ret: i64) -> MmioMapError {
    match Errno::try_from_syscall(ret) {
        Some(Errno::PermissionDenied) => MmioMapError::CapabilityMissing,
        Some(Errno::OutOfRange | Errno::LengthOutOfRange | Errno::NotFound | Errno::BadAddress) => {
            MmioMapError::InvalidRegion
        }
        _ => MmioMapError::Unsupported,
    }
}

/// Map a refused `mmio_map` or `mmio_unmap` result on a memory part to a
/// [`DriverError`]: a grant the kernel no longer holds for the driver
/// stays [`DriverError::NotFound`], whatever revoked it, and one whose device
/// the kernel is resetting is [`DriverError::Busy`] until the reset is done.
fn memory_error(ret: i64) -> DriverError {
    match Errno::try_from_syscall(ret) {
        Some(Errno::NotFound) => DriverError::NotFound,
        Some(Errno::Busy) => DriverError::Busy,
        Some(errno) => DriverError::from_errno(errno),
        None => DriverError::Unsupported,
    }
}

/// Map a refused `dma_alloc` result to a [`DriverError`].
///
/// A kernel `PermissionDenied` maps to [`DriverError::PermissionDenied`];
/// exhausted memory or DMA budget to [`DriverError::OutOfMemory`]; a carve
/// larger than the kernel can make to [`DriverError::LengthOutOfRange`];
/// anything else (an inert facility, an unknown code, a base no pointer can be
/// formed at) is [`DriverError::Unsupported`].
fn dma_error(ret: i64) -> DriverError {
    match Errno::try_from_syscall(ret) {
        Some(Errno::PermissionDenied) => DriverError::PermissionDenied,
        Some(Errno::OutOfMemory) => DriverError::OutOfMemory,
        Some(Errno::LengthOutOfRange | Errno::OutOfRange) => DriverError::LengthOutOfRange,
        _ => DriverError::Unsupported,
    }
}

/// Map a negative `resource_grants` result to a [`DriverError`].
///
/// `ret` is `< 0` (`-errno`). A `BufferTooSmall` means the kernel minted more
/// grants than the host's [`MAX_GRANTS`] cap can hold — a packaging defect
/// surfaced as [`DriverError::LengthOutOfRange`]; anything else is a kernel
/// refusal surfaced as [`DriverError::Unsupported`].
fn grants_query_error(ret: i64) -> DriverError {
    match Errno::try_from_syscall(ret) {
        Some(Errno::BufferTooSmall) => DriverError::LengthOutOfRange,
        _ => DriverError::Unsupported,
    }
}

/// Map an [`Errno`] a service call surfaced — the transport's `-errno` or
/// the service's status-framed refusal — to the [`DriverError`] a driver
/// reports.
///
/// A refusal a driver can act on keeps its identity: authority
/// (`PermissionDenied`), absence (`NotFound`), memory (`OutOfMemory`).
/// Everything else, a service's own image of a device fault among it, folds
/// to [`DriverError::DeviceFault`] so the call fails closed.
pub(crate) fn service_refusal(errno: Errno) -> DriverError {
    match errno {
        Errno::PermissionDenied => DriverError::PermissionDenied,
        Errno::NotFound => DriverError::NotFound,
        Errno::OutOfMemory => DriverError::OutOfMemory,
        _ => DriverError::DeviceFault,
    }
}

/// Map an [`Errno`] surfaced by a refused `hw_emit_node` to a [`DriverError`].
///
/// `PermissionDenied` (the driver lacks `CAP_HW_EMIT`, or the node requests a
/// resource outside its grants) keeps its identity so the bus driver sees the
/// authority refusal; everything else — a malformed node, an unknown parent, a
/// build with no store wired — folds to [`DriverError::DeviceFault`] so the
/// publish fails closed.
fn emit_node_error(errno: Errno) -> DriverError {
    match errno {
        Errno::PermissionDenied => DriverError::PermissionDenied,
        _ => DriverError::DeviceFault,
    }
}

/// Map an [`Errno`] surfaced by a refused `msi_alloc` to a [`DriverError`].
///
/// `PermissionDenied` (the driver lacks `CAP_IRQ_BIND`) keeps its identity;
/// `NotImplemented` (no MSI controller on this platform) and `OutOfRange`
/// (the vector space is exhausted) are preserved so the bus driver can tell a
/// missing controller from genuine exhaustion; everything else folds to
/// [`DriverError::DeviceFault`] so the allocation fails closed.
fn msi_alloc_error(errno: Errno) -> DriverError {
    match errno {
        Errno::PermissionDenied => DriverError::PermissionDenied,
        Errno::NotImplemented => DriverError::NotImplemented,
        Errno::OutOfRange => DriverError::OutOfRange,
        _ => DriverError::DeviceFault,
    }
}
