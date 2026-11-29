//! WIRING Stage W3-B QEMU integration test: the device-IRQ vertical
//! (`tests/integration/device_irq_vertical`) on the aarch64 `virt` board. The
//! PL031's SPI, routed through the GIC and the EL1 IRQ path into the table,
//! wakes the boot CPU's own masked check-then-wait with the line masked first
//! (`docs/src/security/irq.md`).

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_itest_port_kernel::{finish, Boot, Interrupts};
    use tairix_kernel_irq::WaitStep;
    use tairix_test_device_irq_vertical::{Rtc, Step, OWNER};

    include!(concat!(env!("OUT_DIR"), "/dtb_fixture.rs"));

    tairix_itest_port_kernel::heap!(tairix_itest_port_kernel::HEAP_BYTES);
    tairix_itest_port_kernel::serial_panic!();
    tairix_itest_port_kernel::entry!(main);

    fn main(_boot: Boot) -> ! {
        finish(
            "the RTC's SPI reached the table, which masked the line before the wake",
            wake(),
        )
    }

    fn wake() -> Result<(), Step> {
        let (fdt, _) = tairix_itest_gic::board(DTB_BLOB)?;
        let rtc = Rtc::bind(&fdt)?;
        // SAFETY: once, on the boot CPU, before any interrupt source is armed.
        unsafe { tairix_itest_gic::bring_up_boot_cpu(&fdt) }?;
        // SAFETY: the GIC is up and the dispatcher installed.
        unsafe { rtc.arm() }?;
        // SAFETY: the only handler the unmask can run is the dispatcher, which
        // only clears the RTC and fires the table.
        let step = unsafe {
            tairix_sync::irq::wait_until::<Interrupts, _>(|| {
                match rtc.table().try_wait_step(rtc.handle(), OWNER, 0, u64::MAX) {
                    WaitStep::Continue => None,
                    answer => Some(answer),
                }
            })
        };
        if step != WaitStep::Ready {
            Err(Step::Wait)
        } else if rtc.masked() {
            Ok(())
        } else {
            Err(Step::Unmasked)
        }
    }
}

#[cfg(not(itest_aarch64))]
fn main() {}
