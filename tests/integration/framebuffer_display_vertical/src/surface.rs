//! The surface every port scans out, and what is shown on it.

use alloc::vec::Vec;

use tairix_abi::driver::display::DisplayFormat;
use tairix_abi::{CapabilityId, DriverError, DriverHandle, DriverHost};
use tairix_display::FramebufferConfig;
use tairix_drv_display_vesa::VBE_MODE_INFO_BLOCK_LEN;

/// Surface width in pixels.
pub const WIDTH: u32 = 64;
/// Surface height in pixels.
pub const HEIGHT: u32 = 64;
/// Bytes per pixel.
const BYTES_PER_PIXEL: u32 = 4;
/// Bytes from one scanline to the next: unpadded.
pub const STRIDE: u32 = WIDTH * BYTES_PER_PIXEL;
/// Bytes in the surface.
pub const FB_BYTES: usize = (STRIDE * HEIGHT) as usize;

/// The frame keyed by `salt`, differing in every byte from the frame of any
/// other salt, so a stale surface never passes for a fresh one.
#[must_use]
pub fn frame(salt: u8) -> Vec<u8> {
    (0..FB_BYTES)
        .map(|at| at.to_le_bytes()[0].wrapping_mul(7) ^ salt)
        .collect()
}

/// The handle the framebuffer driver's load-time gate reports: `"FBUF"`.
const FB_HANDLE_MARKER: u64 = 0x4642_5546_0000_0001;

/// The framebuffer driver's load-time gate, as its spawned process enforces
/// it: no `CAP_DRV_LOAD`, no load.
///
/// # Errors
///
/// [`DriverError::PermissionDenied`] for a host lacking `CAP_DRV_LOAD`.
pub fn register(host: &dyn DriverHost) -> Result<DriverHandle, DriverError> {
    if !host.has_capability(CapabilityId::DRV_LOAD) {
        return Err(DriverError::PermissionDenied);
    }
    DriverHandle::from_raw(FB_HANDLE_MARKER)
}

/// Byte offsets of the `ModeInfoBlock` fields a mode carries (VBE 3.0
/// §4.3.2).
mod field {
    /// `ModeAttributes`.
    pub(super) const MODE_ATTRIBUTES: usize = 0x00;
    /// `BytesPerScanLine`.
    pub(super) const BYTES_PER_SCAN_LINE: usize = 0x10;
    /// `XResolution`.
    pub(super) const X_RESOLUTION: usize = 0x12;
    /// `YResolution`.
    pub(super) const Y_RESOLUTION: usize = 0x14;
    /// `BitsPerPixel`.
    pub(super) const BITS_PER_PIXEL: usize = 0x19;
    /// `MemoryModel`.
    pub(super) const MEMORY_MODEL: usize = 0x1B;
    /// `RedMaskSize`, then `RedFieldPosition`.
    pub(super) const RED: usize = 0x1F;
    /// `GreenMaskSize`, then `GreenFieldPosition`.
    pub(super) const GREEN: usize = 0x21;
    /// `BlueMaskSize`, then `BlueFieldPosition`.
    pub(super) const BLUE: usize = 0x23;
    /// `PhysBasePtr`.
    pub(super) const PHYS_BASE_PTR: usize = 0x28;
}

/// `ModeAttributes`: supported (bit 0), with a linear framebuffer (bit 7).
const SUPPORTED_LINEAR: u16 = 0x0081;
/// `MemoryModel`: direct colour.
const DIRECT_COLOUR: u8 = 6;
/// `BitsPerPixel` of a 32-bit mode.
const BITS_PER_PIXEL: u8 = 32;
/// Bits in each colour channel's mask.
const CHANNEL_BITS: u8 = 8;

/// The VBE `ModeInfoBlock` a PC bootloader's mode query (`0x4F01`) reports for
/// the 32-bit direct-colour linear framebuffer `config` describes, or `None`
/// where a value does not fit the block's field for it.
#[must_use]
pub fn mode_info_block(config: FramebufferConfig) -> Option<[u8; VBE_MODE_INFO_BLOCK_LEN]> {
    let (red, green, blue) = match config.format {
        DisplayFormat::Bgra8888 => (16, 8, 0),
        DisplayFormat::Rgba8888 => (0, 8, 16),
        _ => return None,
    };
    let mut block = [0; VBE_MODE_INFO_BLOCK_LEN];
    put(
        &mut block,
        field::MODE_ATTRIBUTES,
        &SUPPORTED_LINEAR.to_le_bytes(),
    )?;
    put(
        &mut block,
        field::BYTES_PER_SCAN_LINE,
        &u16::try_from(config.stride_bytes).ok()?.to_le_bytes(),
    )?;
    put(
        &mut block,
        field::X_RESOLUTION,
        &u16::try_from(config.width_px).ok()?.to_le_bytes(),
    )?;
    put(
        &mut block,
        field::Y_RESOLUTION,
        &u16::try_from(config.height_px).ok()?.to_le_bytes(),
    )?;
    put(&mut block, field::BITS_PER_PIXEL, &[BITS_PER_PIXEL])?;
    put(&mut block, field::MEMORY_MODEL, &[DIRECT_COLOUR])?;
    put(&mut block, field::RED, &[CHANNEL_BITS, red])?;
    put(&mut block, field::GREEN, &[CHANNEL_BITS, green])?;
    put(&mut block, field::BLUE, &[CHANNEL_BITS, blue])?;
    put(
        &mut block,
        field::PHYS_BASE_PTR,
        &u32::try_from(config.phys_base).ok()?.to_le_bytes(),
    )?;
    Some(block)
}

/// Write `bytes` into `block` at `at`; `None` past its end.
fn put(block: &mut [u8], at: usize, bytes: &[u8]) -> Option<()> {
    block
        .get_mut(at..)?
        .get_mut(..bytes.len())?
        .copy_from_slice(bytes);
    Some(())
}

#[cfg(test)]
mod tests {
    use super::{frame, mode_info_block, register, FB_BYTES, HEIGHT, STRIDE, WIDTH};
    use tairix_abi::driver::display::DisplayFormat;
    use tairix_abi::{CapabilityId, DriverError, DriverHost, DriverKind};
    use tairix_display::FramebufferConfig;

    /// A load host granting `CAP_DRV_LOAD` where `granted`.
    struct LoadHost {
        granted: bool,
    }

    impl DriverHost for LoadHost {
        fn has_capability(&self, cap: CapabilityId) -> bool {
            self.granted && cap == CapabilityId::DRV_LOAD
        }

        fn kind(&self) -> DriverKind {
            DriverKind::UserSpace
        }
    }

    #[test]
    fn the_driver_registers_only_for_a_host_granting_the_load() {
        assert!(register(&LoadHost { granted: true }).is_ok());
        assert_eq!(
            register(&LoadHost { granted: false }),
            Err(DriverError::PermissionDenied)
        );
    }

    fn surface(phys_base: u64, format: DisplayFormat) -> FramebufferConfig {
        FramebufferConfig {
            phys_base,
            width_px: WIDTH,
            height_px: HEIGHT,
            stride_bytes: STRIDE,
            format,
        }
    }

    #[test]
    fn frames_of_different_salts_differ_in_every_byte() {
        let (first, second) = (frame(0x00), frame(0xA5));
        assert_eq!(first.len(), FB_BYTES);
        assert_eq!(second.len(), FB_BYTES);
        assert!(first.iter().zip(&second).all(|(a, b)| a != b));
    }

    #[test]
    fn the_mode_block_decodes_back_to_the_surface_it_describes() {
        for format in [DisplayFormat::Bgra8888, DisplayFormat::Rgba8888] {
            let config = surface(0x0010_0000, format);
            let block = mode_info_block(config).expect("the surface fits a VBE mode");
            assert_eq!(tairix_drv_display_vesa::parse_mode_info(&block), Ok(config));
        }
    }

    #[test]
    fn a_surface_above_four_gibibytes_has_no_mode_block() {
        assert_eq!(
            mode_info_block(surface(1 << 32, DisplayFormat::Bgra8888)),
            None
        );
    }
}
