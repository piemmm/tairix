//! Stage 4 QEMU integration test: once the production boot completes,
//! the production load gate drives a baked-in signed mock `.rxe` image through
//! load, reload and unload.

#![cfg_attr(itest_x86_64, no_std)]
#![cfg_attr(itest_x86_64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_x86_64)]
mod kernel {
    use core::sync::atomic::{AtomicBool, Ordering};

    use tairix_abi::{CapabilityId, DriverError, DriverHandle, DriverHost};
    use tairix_caps::CapabilitySet;
    use tairix_itest_boot_chassis::{Level, Stream, Verdict, Witness};
    use tairix_itest_driver_gate::{Checks, FixedSpawner, Gate, Loaded, SignedImage};
    use tairix_itest_port_kernel::SERIAL_SINK;
    use tairix_kernel_core::AuditEvent;
    use tairix_log::Event;

    use fixture::{MOCK_IMAGE, SYSCALL_TABLE_HASH, TRUSTED_SIGNER_PUBKEY};

    mod fixture {
        //! The build's signed mock driver image, its signer's key and its syscall-table hash.
        include!(concat!(env!("OUT_DIR"), "/mock_fixture.rs"));
    }

    tairix_itest_finisher::failure_table! {
        /// Where the driver-host exercise failed.
        pub enum Step {
            /// The trust anchor did not parse.
            TrustAnchor = 1 => "the signer's public key did not parse",
            /// The load was refused.
            Load = 2 => "the host refused to load the signed mock driver",
            /// The load left other than the one driver it loaded.
            Loaded = 3 => "the host did not hold exactly the driver it loaded",
            /// The reload was refused.
            Reload = 4 => "the host refused to reload the driver",
            /// The reload kept its handle or changed the count.
            Reloaded = 5 => "the reload kept the old handle or changed the driver count",
            /// The unload was refused or left a driver loaded.
            Unload = 6 => "the unload failed or left a driver loaded",
        }
    }

    /// What each lifecycle check reports as.
    const CHECKS: Checks<Step> = Checks {
        load: Step::Load,
        loaded: Step::Loaded,
        reload: Step::Reload,
        reloaded: Step::Reloaded,
        unload: Step::Unload,
    };

    /// Registration that succeeds: the host mints its own handle, so any non-zero one serves.
    fn mock_register(_host: &dyn DriverHost) -> Result<DriverHandle, DriverError> {
        DriverHandle::from_raw(0x00C0_FFEE)
    }

    /// Take the mock driver through load, reload and unload.
    fn drive_drvhost() -> Result<(), Step> {
        let gate = Gate::new(SignedImage {
            image: MOCK_IMAGE,
            signer: TRUSTED_SIGNER_PUBKEY,
            table_hash: SYSCALL_TABLE_HASH,
        })
        .ok_or(Step::TrustAnchor)?;
        let spawner = FixedSpawner::new(mock_register);
        let mut caller = CapabilitySet::empty();
        caller.insert(CapabilityId::DRV_LOAD);
        let mut driver = Loaded::load(&gate, &spawner, &SERIAL_SINK, &caller, CHECKS)?;
        driver.reload(&caller)?;
        driver.unload()
    }

    /// Runs the driver-host exercise once the boot completes.
    struct DrvhostRun {
        /// The exercise has run.
        ran: AtomicBool,
    }

    impl DrvhostRun {
        /// Not yet run.
        const fn new() -> Self {
            Self {
                ran: AtomicBool::new(false),
            }
        }
    }

    impl Witness for DrvhostRun {
        type Step = Step;

        fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<Step> {
            if stream != Stream::Audit
                || event.id != AuditEvent::BootCompleted.id()
                || self.ran.swap(true, Ordering::AcqRel)
            {
                return Verdict::Pending;
            }
            match drive_drvhost() {
                Ok(()) => Verdict::Pass("the mock driver loaded, reloaded and unloaded"),
                Err(step) => Verdict::Fail(step),
            }
        }
    }

    tairix_itest_boot_chassis::observed_kernel!(DrvhostRun, Level::Info);
}

#[cfg(not(itest_x86_64))]
fn main() {}
