//! The reset the kernel holds for a device whose translation unit its reset
//! turns off, as the Arch HAL [`DeviceReset`] slice: the binary's one way to
//! it, so the binary never names the part behind it.

use tairix_arch_api::DeviceReset;

use crate::fdt::Fdt;

/// Configure the reset `fdt` describes and hand it over, or [`None`] for a
/// board without one. Once, on the boot CPU, with the MMU on.
#[must_use]
pub fn configure_from_fdt(fdt: &Fdt<'_>) -> Option<&'static dyn DeviceReset> {
    crate::bcm2711_pm::configure_from_fdt(fdt)
}

/// The reset [`configure_from_fdt`] configured, if any.
#[must_use]
pub fn configured() -> Option<&'static dyn DeviceReset> {
    crate::bcm2711_pm::configured()
}
