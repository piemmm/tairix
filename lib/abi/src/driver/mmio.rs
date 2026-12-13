//! Capability-checked memory-mapped register windows (`abi-v1`).
//!
//! A [`RegisterWindow`] is the host↔driver ABI seam through which a
//! bus driver (`lib/pci`, `drivers/bus/mmio`) reaches a
//! device's register block. It lives in `lib/abi` for the same
//! reason [`DmaSlab`](super::DmaSlab) does: the [`DriverHost`] trait
//! and the bus-class drivers all have to be able to name it without
//! pulling in `drivers/bus/*`, which would invert the dependency
//! direction and violate.
//!
//! # The minting rule (no ambient authority)
//!
//! The only way to obtain a [`RegisterWindow`] in safe code is to ask
//! a [`MmioMapper`] (the kernel-side MMIO-map facility) for one. The
//! sole constructor, [`RegisterWindow::from_mapping`], is `unsafe`:
//! the *kernel* calls it after it has (1) verified the caller holds
//! [`CapabilityId::MMIO_MAP`](crate::CapabilityId::MMIO_MAP),
//! (2) validated the requested physical region, and (3) installed a
//! caching-disabled mapping for it. A bus driver therefore cannot
//! synthesise a pointer to arbitrary physical memory — it can only
//! ever hold a window the kernel chose to hand it.
//!
//! # Bounds and alignment
//!
//! Every accessor validates its `offset` against the window length
//! and the natural alignment of the access width *before* it touches
//! memory, returning [`WindowError`] on a violation rather than
//! reading or writing out of bounds (validate
//! every input; no panics on the production path).
//!
//! [`DriverHost`]: super::DriverHost

use core::ptr::NonNull;

use super::DriverError;

/// Failure modes of a [`RegisterWindow`] accessor.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
#[non_exhaustive]
pub enum WindowError {
    /// The access (`offset .. offset + width`) would fall outside the
    /// window.
    OutOfBounds,
    /// The `offset` is not a multiple of the access width.
    Misaligned,
}

impl WindowError {
    /// Map to the closest [`DriverError`] for callers that surface
    /// register access failures across the driver ABI.
    ///
    /// Both variants name a malformed access at the call site, so
    /// both collapse to [`DriverError::OutOfRange`].
    #[must_use]
    pub const fn as_driver_error(self) -> DriverError {
        DriverError::OutOfRange
    }
}

/// A capability-checked, kernel-mapped memory-mapped register window.
///
/// # Invariants (established by [`RegisterWindow::from_mapping`])
///
/// * `base` is a non-null pointer to a mapping of exactly `len` bytes,
///   of the memory type the kernel gives what it maps — registers
///   caching-disabled, a scan-out surface as its backing says — that
///   remains valid for the lifetime of the window.
/// * `phys` is the device-visible physical base of `base[0]`, kept
///   so a driver can program the address back into a sibling
///   register (for example a virtio queue's descriptor-table
///   address) without a second round-trip to the mapper.
/// * The window has unique access to its byte range: every mapping is
///   made afresh, so nothing else reaches those bytes, though another
///   window may map the same device registers.
#[derive(Debug)]
pub struct RegisterWindow {
    base: NonNull<u8>,
    len: usize,
    phys: u64,
}

// SAFETY: a `RegisterWindow` is a tagged pointer to a device register
// block that the kernel mapped into the owning process's address
// space. `NonNull<u8>` is `!Send` by default because the compiler
// cannot know whether the pointee permits cross-thread access. We
// assert `Send` because the kernel maps the block into the process
// (not a single thread) and hands the window to the driver task that
// owns the device. We deliberately do *not* assert `Sync`: two
// threads issuing concurrent volatile writes to the same register
// would race, and the device-driver model gives each window a single
// owning task.
unsafe impl Send for RegisterWindow {}

impl RegisterWindow {
    /// Construct a window over a kernel-installed mapping.
    ///
    /// # Safety
    ///
    /// The caller (the kernel's MMIO-map facility, after a
    /// [`CapabilityId::MMIO_MAP`](crate::CapabilityId::MMIO_MAP)
    /// check) must guarantee:
    ///
    /// * `base` points at a readable + writable mapping of exactly
    ///   `len` bytes, of the memory type what it maps calls for, that
    ///   stays valid for the whole lifetime of the returned window;
    /// * no other live reference or window reaches that byte range;
    /// * `phys` is the device-visible physical base of `base[0]`.
    #[must_use]
    pub unsafe fn from_mapping(phys: u64, base: NonNull<u8>, len: usize) -> Self {
        Self { base, len, phys }
    }

    /// Length of the window in bytes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.len
    }

    /// `true` iff the window is zero bytes long.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Device-visible physical base address of the window.
    #[must_use]
    pub fn phys_base(&self) -> u64 {
        self.phys
    }

    /// Where in the owning process the window is mapped, by which it is
    /// unmapped.
    #[must_use]
    pub fn mapped_at(&self) -> usize {
        self.base.as_ptr().addr()
    }

    /// Validate `offset` for an access of `width` bytes, returning the
    /// in-bounds byte pointer, aligned to `width` in memory. The base is
    /// wherever a device placed its registers, so the access's own alignment
    /// is checked rather than inferred from the offset's.
    fn checked_ptr(&self, offset: usize, width: usize) -> Result<*mut u8, WindowError> {
        if !offset.is_multiple_of(width) {
            return Err(WindowError::Misaligned);
        }
        let end = offset.checked_add(width).ok_or(WindowError::OutOfBounds)?;
        if end > self.len {
            return Err(WindowError::OutOfBounds);
        }
        // SAFETY: `offset < len` (since `end <= len` and `width >= 1`),
        // so the pointer stays within the single mapped allocation the
        // construction invariant guarantees.
        let ptr = unsafe { self.base.as_ptr().add(offset) };
        if !ptr.addr().is_multiple_of(width) {
            return Err(WindowError::Misaligned);
        }
        Ok(ptr)
    }

    /// Volatile-read a `u8` at `offset`.
    ///
    /// # Errors
    ///
    /// [`WindowError::OutOfBounds`] if `offset + 1 > len`.
    pub fn read_u8(&self, offset: usize) -> Result<u8, WindowError> {
        let ptr = self.checked_ptr(offset, 1)?;
        // SAFETY: `checked_ptr` proved `ptr` is in bounds and the
        // construction invariant guarantees the mapping is readable.
        Ok(unsafe { ptr.read_volatile() })
    }

    /// Volatile-read a little-endian `u16` at `offset`.
    ///
    /// # Errors
    ///
    /// [`WindowError::Misaligned`] unless the access is 2-byte aligned, at
    /// `offset` and in memory, or [`WindowError::OutOfBounds`] if it overruns
    /// the window.
    // `checked_ptr` proves the pointer aligned to the access's width.
    #[allow(clippy::cast_ptr_alignment)]
    pub fn read_u16(&self, offset: usize) -> Result<u16, WindowError> {
        let ptr = self.checked_ptr(offset, 2)?;
        // SAFETY: in-bounds and 2-byte aligned per `checked_ptr`.
        Ok(unsafe { ptr.cast::<u16>().read_volatile() })
    }

    /// Volatile-read a little-endian `u32` at `offset`.
    ///
    /// # Errors
    ///
    /// [`WindowError::Misaligned`] unless the access is 4-byte aligned, at
    /// `offset` and in memory, or [`WindowError::OutOfBounds`] if it overruns
    /// the window.
    // `checked_ptr` proves the pointer aligned to the access's width.
    #[allow(clippy::cast_ptr_alignment)]
    pub fn read_u32(&self, offset: usize) -> Result<u32, WindowError> {
        let ptr = self.checked_ptr(offset, 4)?;
        // SAFETY: in-bounds and 4-byte aligned per `checked_ptr`.
        Ok(unsafe { ptr.cast::<u32>().read_volatile() })
    }

    /// Volatile-read a little-endian `u64` at `offset` as one access.
    ///
    /// # Errors
    ///
    /// [`WindowError::Misaligned`] unless the access is 8-byte aligned in
    /// memory, or [`WindowError::OutOfBounds`] if it overruns the window.
    // `checked_ptr` proves the pointer aligned to the access's width.
    #[allow(clippy::cast_ptr_alignment)]
    pub fn read_u64(&self, offset: usize) -> Result<u64, WindowError> {
        let ptr = self.checked_ptr(offset, 8)?;
        // SAFETY: in-bounds and 8-byte aligned per `checked_ptr`.
        Ok(unsafe { ptr.cast::<u64>().read_volatile() })
    }

    /// Volatile-write a little-endian `u64` at `offset` as one access.
    ///
    /// # Errors
    ///
    /// As [`Self::read_u64`].
    // `checked_ptr` proves the pointer aligned to the access's width.
    #[allow(clippy::cast_ptr_alignment)]
    pub fn write_u64(&self, offset: usize, value: u64) -> Result<(), WindowError> {
        let ptr = self.checked_ptr(offset, 8)?;
        // SAFETY: in-bounds and 8-byte aligned per `checked_ptr`; the
        // construction invariant makes the mapping writable and this window
        // its unique owner.
        unsafe { ptr.cast::<u64>().write_volatile(value) };
        Ok(())
    }

    /// Volatile-write a `u8` at `offset`.
    ///
    /// # Errors
    ///
    /// [`WindowError::OutOfBounds`] if `offset + 1 > len`.
    pub fn write_u8(&self, offset: usize, value: u8) -> Result<(), WindowError> {
        let ptr = self.checked_ptr(offset, 1)?;
        // SAFETY: in-bounds per `checked_ptr`; the construction
        // invariant guarantees the mapping is writable and that this
        // window is the unique owner of the byte range.
        unsafe { ptr.write_volatile(value) };
        Ok(())
    }

    /// Volatile-write a little-endian `u16` at `offset`.
    ///
    /// # Errors
    ///
    /// [`WindowError::Misaligned`] unless the access is 2-byte aligned, at
    /// `offset` and in memory, or [`WindowError::OutOfBounds`] if it overruns
    /// the window.
    // `checked_ptr` proves the pointer aligned to the access's width.
    #[allow(clippy::cast_ptr_alignment)]
    pub fn write_u16(&self, offset: usize, value: u16) -> Result<(), WindowError> {
        let ptr = self.checked_ptr(offset, 2)?;
        // SAFETY: in-bounds and 2-byte aligned per `checked_ptr`.
        unsafe { ptr.cast::<u16>().write_volatile(value) };
        Ok(())
    }

    /// Volatile-write a little-endian `u32` at `offset`.
    ///
    /// # Errors
    ///
    /// [`WindowError::Misaligned`] unless the access is 4-byte aligned, at
    /// `offset` and in memory, or [`WindowError::OutOfBounds`] if it overruns
    /// the window.
    // `checked_ptr` proves the pointer aligned to the access's width.
    #[allow(clippy::cast_ptr_alignment)]
    pub fn write_u32(&self, offset: usize, value: u32) -> Result<(), WindowError> {
        let ptr = self.checked_ptr(offset, 4)?;
        // SAFETY: in-bounds and 4-byte aligned per `checked_ptr`.
        unsafe { ptr.cast::<u32>().write_volatile(value) };
        Ok(())
    }

    /// Bulk-copy `src` into the window starting at `offset` — the fast path
    /// for a **linear framebuffer scan-out**, where the whole surface is
    /// written at once.
    ///
    /// This is a single wide copy under **one** bounds check, not a volatile
    /// per-element write: a framebuffer is bulk pixel memory (the kernel maps
    /// it non-cacheable Normal, not Device registers with per-access side
    /// effects), so filling it a register at a time through [`Self::write_u32`]
    /// is pathologically slow — millions of separately-checked accesses per
    /// frame. A single copy is correct for such memory, and the display engine
    /// reads the whole frame back afterwards. Do **not** use it for a device
    /// register block, whose accesses must stay individually ordered.
    ///
    /// # Errors
    ///
    /// [`WindowError::OutOfBounds`] if `offset + src.len()` overruns the
    /// window (or the addition overflows).
    pub fn write_bytes(&self, offset: usize, src: &[u8]) -> Result<(), WindowError> {
        let end = offset
            .checked_add(src.len())
            .ok_or(WindowError::OutOfBounds)?;
        if end > self.len {
            return Err(WindowError::OutOfBounds);
        }
        if src.is_empty() {
            return Ok(());
        }
        // SAFETY: `end <= len` proves `[offset, offset + src.len())` lies
        // within the single mapped allocation the construction invariant
        // guarantees. `src` is a distinct caller-owned buffer and the window
        // has unique access to its byte range, so the copy cannot overlap or
        // alias.
        unsafe {
            let dst = self.base.as_ptr().add(offset);
            core::ptr::copy_nonoverlapping(src.as_ptr(), dst, src.len());
        }
        Ok(())
    }
}

/// A block of 32-bit device registers: the seam a driver's register sequence
/// is written over, so one sequence drives a [`RegisterWindow`] on metal and a
/// register-level model in a host test.
///
/// The accessors take `&self` because an access changes the device, not the
/// caller; a model keeps its state behind interior mutability.
pub trait RegisterBlock {
    /// Read the 32-bit register at byte `offset`.
    ///
    /// # Errors
    ///
    /// An access outside the block or off its alignment, or a fault the
    /// backing reports.
    fn read32(&self, offset: usize) -> Result<u32, DriverError>;

    /// Write `value` to the 32-bit register at byte `offset`.
    ///
    /// # Errors
    ///
    /// As [`read32`](Self::read32).
    fn write32(&self, offset: usize, value: u32) -> Result<(), DriverError>;

    /// Bytes of register block reachable through this seam.
    fn block_len(&self) -> usize;
}

impl RegisterBlock for RegisterWindow {
    fn read32(&self, offset: usize) -> Result<u32, DriverError> {
        self.read_u32(offset).map_err(WindowError::as_driver_error)
    }

    fn write32(&self, offset: usize, value: u32) -> Result<(), DriverError> {
        self.write_u32(offset, value)
            .map_err(WindowError::as_driver_error)
    }

    fn block_len(&self) -> usize {
        self.len()
    }
}

/// Failure modes of [`MmioMapper::map_window`].
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
#[non_exhaustive]
pub enum MmioMapError {
    /// The calling task does not hold
    /// [`CapabilityId::MMIO_MAP`](crate::CapabilityId::MMIO_MAP).
    CapabilityMissing,
    /// The requested region is malformed (zero length, a length or
    /// base that cannot be mapped, or a base that is not page
    /// aligned).
    InvalidRegion,
    /// The platform cannot map the requested region (no free virtual
    /// window, or the underlying mapper reported an unrecoverable
    /// fault).
    Unsupported,
    /// The kernel had no memory to record the window; nothing is mapped.
    OutOfMemory,
}

impl MmioMapError {
    /// Map to the closest [`DriverError`] for callers that surface
    /// mapping failures across the driver ABI.
    ///
    /// * [`Self::CapabilityMissing`] → [`DriverError::PermissionDenied`].
    /// * [`Self::InvalidRegion`] → [`DriverError::LengthOutOfRange`].
    /// * [`Self::Unsupported`] → [`DriverError::Unsupported`].
    /// * [`Self::OutOfMemory`] → [`DriverError::OutOfMemory`].
    #[must_use]
    pub const fn as_driver_error(self) -> DriverError {
        match self {
            Self::CapabilityMissing => DriverError::PermissionDenied,
            Self::InvalidRegion => DriverError::LengthOutOfRange,
            Self::Unsupported => DriverError::Unsupported,
            Self::OutOfMemory => DriverError::OutOfMemory,
        }
    }
}

/// Kernel-side MMIO-map facility seam.
///
/// A bus driver that has discovered a device's register block (a PCI
/// memory BAR, a virtio-MMIO transport slot) asks the host for a
/// [`MmioMapper`] and calls [`map_window`](MmioMapper::map_window) to
/// obtain a [`RegisterWindow`]. The capability check
/// ([`CapabilityId::MMIO_MAP`](crate::CapabilityId::MMIO_MAP)) and the
/// actual page-table mapping live inside the concrete implementation
/// (the kernel binary's mapper), keeping the bus drivers free of any
/// `kernel/*` dependency and ensuring the driver never synthesises a
/// pointer itself.
pub trait MmioMapper {
    /// Map `len` bytes of device physical memory beginning at
    /// `phys_base` and return a [`RegisterWindow`] over the mapping.
    ///
    /// # Errors
    ///
    /// * [`MmioMapError::CapabilityMissing`] — the caller does not
    ///   hold [`CapabilityId::MMIO_MAP`](crate::CapabilityId::MMIO_MAP).
    /// * [`MmioMapError::InvalidRegion`] — `len` is zero or the
    ///   region is otherwise unmappable.
    /// * [`MmioMapError::Unsupported`] — the platform cannot satisfy
    ///   the request.
    ///
    /// # Capabilities
    ///
    /// Requires [`CapabilityId::MMIO_MAP`](crate::CapabilityId::MMIO_MAP);
    /// the implementation enforces it.
    fn map_window(&self, phys_base: u64, len: usize) -> Result<RegisterWindow, MmioMapError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 8-byte-aligned byte buffer so the window's base satisfies
    /// `from_mapping`'s ≥ 4-byte alignment contract (a bare `[u8; N]`
    /// on the stack is only 1-byte aligned).
    #[repr(align(8))]
    struct Aligned<const N: usize>([u8; N]);

    /// Build a window over a fixed-size, aligned stack buffer. The
    /// buffer is borrowed mutably for the duration of the test so the
    /// window's invariants (unique access, valid for the window's
    /// lifetime) hold without any allocation — `lib/abi` is no-alloc.
    fn window_over(buf: &mut [u8], phys: u64) -> RegisterWindow {
        let len = buf.len();
        let base = NonNull::new(buf.as_mut_ptr()).expect("stack buffer is non-null");
        // SAFETY: `base` covers exactly `len` bytes of the borrowed
        // buffer, which outlives the window inside each test, and the
        // mutable borrow guarantees no other live reference aliases
        // it. `phys` is a synthetic device address for the test.
        unsafe { RegisterWindow::from_mapping(phys, base, len) }
    }

    #[test]
    fn metadata_round_trips() {
        let mut buf = Aligned([0u8; 16]);
        let w = window_over(&mut buf.0, 0xFEE0_0000);
        assert_eq!(w.len(), 16);
        assert!(!w.is_empty());
        assert_eq!(w.phys_base(), 0xFEE0_0000);
    }

    #[test]
    fn u32_write_then_read_round_trips() {
        let mut buf = Aligned([0u8; 16]);
        let w = window_over(&mut buf.0, 0);
        w.write_u32(4, 0xDEAD_BEEF).expect("in bounds");
        assert_eq!(w.read_u32(4).expect("in bounds"), 0xDEAD_BEEF);
        // Little-endian byte order is observable through the u8 view.
        assert_eq!(w.read_u8(4).expect("in bounds"), 0xEF);
        assert_eq!(w.read_u8(7).expect("in bounds"), 0xDE);
    }

    #[test]
    fn u64_is_one_access_and_refuses_a_misaligned_address() {
        let mut buf = Aligned([0u8; 24]);
        let w = window_over(&mut buf.0, 0);
        w.write_u64(8, 0x0123_4567_89AB_CDEF).expect("in bounds");
        assert_eq!(w.read_u64(8).expect("in bounds"), 0x0123_4567_89AB_CDEF);
        assert_eq!(w.read_u32(8).expect("in bounds"), 0x89AB_CDEF);
        assert_eq!(w.read_u32(12).expect("in bounds"), 0x0123_4567);
        assert_eq!(w.read_u64(4), Err(WindowError::Misaligned));
        assert_eq!(w.read_u64(24), Err(WindowError::OutOfBounds));
        assert_eq!(w.write_u64(20, 1), Err(WindowError::Misaligned));

        // A base 4 bytes off 8 can make no 64-bit access: an 8-multiple
        // offset is misaligned in memory, and an 8-aligned address is not an
        // 8-multiple offset.
        let base = NonNull::new(buf.0[4..].as_mut_ptr()).expect("non-null");
        // SAFETY: the slice covers 20 bytes of the borrowed buffer, which
        // outlives the window, and nothing else aliases it meanwhile.
        let shifted = unsafe { RegisterWindow::from_mapping(0, base, 20) };
        assert_eq!(shifted.read_u64(0), Err(WindowError::Misaligned));
        assert_eq!(shifted.read_u64(4), Err(WindowError::Misaligned));
        assert_eq!(shifted.read_u32(4).expect("4-aligned"), 0x89AB_CDEF);
    }

    /// A window's base is wherever a device placed its registers, so an
    /// odd one is not trusted: every wider access through it is refused,
    /// never made misaligned.
    #[test]
    fn a_base_off_the_access_width_refuses_the_access() {
        let mut buf = Aligned([0u8; 16]);
        let base = NonNull::new(buf.0[2..].as_mut_ptr()).expect("non-null");
        // SAFETY: the slice covers 14 bytes of the borrowed buffer, which
        // outlives the window, and nothing else aliases it meanwhile.
        let w = unsafe { RegisterWindow::from_mapping(0, base, 14) };
        assert_eq!(w.read_u32(0), Err(WindowError::Misaligned));
        assert_eq!(w.write_u32(4, 1), Err(WindowError::Misaligned));
        assert_eq!(w.read_u16(0).expect("2-aligned"), 0);
        w.write_u16(2, 0xBEEF).expect("2-aligned");
        assert_eq!(buf.0[4..6], [0xEF, 0xBE]);

        let base = NonNull::new(buf.0[1..].as_mut_ptr()).expect("non-null");
        // SAFETY: as above, over 15 bytes.
        let odd = unsafe { RegisterWindow::from_mapping(0, base, 15) };
        assert_eq!(odd.read_u16(0), Err(WindowError::Misaligned));
        assert_eq!(odd.write_u16(2, 1), Err(WindowError::Misaligned));
        assert_eq!(odd.read_u8(0).expect("bytes are never misaligned"), 0);
    }

    #[test]
    fn u16_and_u8_round_trip() {
        let mut buf = Aligned([0u8; 8]);
        let w = window_over(&mut buf.0, 0);
        w.write_u16(2, 0xBEEF).expect("in bounds");
        assert_eq!(w.read_u16(2).expect("in bounds"), 0xBEEF);
        w.write_u8(0, 0x5A).expect("in bounds");
        assert_eq!(w.read_u8(0).expect("in bounds"), 0x5A);
    }

    #[test]
    fn write_bytes_copies_a_span_at_offset() {
        let mut buf = Aligned([0u8; 16]);
        let w = window_over(&mut buf.0, 0);
        w.write_bytes(4, &[1, 2, 3, 4, 5, 6]).expect("in bounds");
        // The span landed at the offset; bytes outside it are untouched.
        assert_eq!(w.read_u8(3).expect("in bounds"), 0);
        for (i, want) in [1u8, 2, 3, 4, 5, 6].into_iter().enumerate() {
            assert_eq!(w.read_u8(4 + i).expect("in bounds"), want);
        }
        assert_eq!(w.read_u8(10).expect("in bounds"), 0);
    }

    #[test]
    fn write_bytes_fails_closed_out_of_bounds() {
        let mut buf = Aligned([0u8; 8]);
        let w = window_over(&mut buf.0, 0);
        // A span that runs past the window is refused as a whole (no partial
        // write): offset 4 + 5 bytes = 9 > 8.
        assert_eq!(w.write_bytes(4, &[0; 5]), Err(WindowError::OutOfBounds));
        // Exactly filling the window is fine.
        assert!(w.write_bytes(0, &[0xAB; 8]).is_ok());
        assert_eq!(w.read_u8(7).expect("in bounds"), 0xAB);
        // An empty span is a no-op success even at the very end.
        assert!(w.write_bytes(8, &[]).is_ok());
    }

    #[test]
    fn read_rejects_out_of_bounds() {
        let mut buf = Aligned([0u8; 8]);
        let w = window_over(&mut buf.0, 0);
        assert_eq!(w.read_u32(8), Err(WindowError::OutOfBounds));
        assert_eq!(w.read_u32(5), Err(WindowError::Misaligned));
        // The last valid u32 access starts at offset 4.
        assert!(w.read_u32(4).is_ok());
    }

    #[test]
    fn write_rejects_out_of_bounds() {
        let mut buf = Aligned([0u8; 8]);
        let w = window_over(&mut buf.0, 0);
        assert_eq!(w.write_u32(8, 0), Err(WindowError::OutOfBounds));
        assert_eq!(w.write_u16(8, 0), Err(WindowError::OutOfBounds));
        assert_eq!(w.write_u16(1, 0), Err(WindowError::Misaligned));
    }

    #[test]
    fn offset_addition_overflow_is_out_of_bounds() {
        let mut buf = Aligned([0u8; 8]);
        let w = window_over(&mut buf.0, 0);
        // `usize::MAX` is a multiple of 1, so it passes the alignment
        // gate and must be caught by the checked addition.
        assert_eq!(w.read_u8(usize::MAX), Err(WindowError::OutOfBounds));
    }

    #[test]
    fn window_error_maps_to_driver_error() {
        assert_eq!(
            WindowError::OutOfBounds.as_driver_error(),
            DriverError::OutOfRange
        );
        assert_eq!(
            WindowError::Misaligned.as_driver_error(),
            DriverError::OutOfRange
        );
    }

    #[test]
    fn mmio_map_error_maps_to_driver_error() {
        assert_eq!(
            MmioMapError::CapabilityMissing.as_driver_error(),
            DriverError::PermissionDenied
        );
        assert_eq!(
            MmioMapError::InvalidRegion.as_driver_error(),
            DriverError::LengthOutOfRange
        );
        assert_eq!(
            MmioMapError::Unsupported.as_driver_error(),
            DriverError::Unsupported
        );
    }
}
