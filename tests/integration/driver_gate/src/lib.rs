//! A signed driver image through the production load gate
//! (`tairix_drvhost::Host`), for a vertical whose kernel drives the driver it
//! loads: the gate over the image, and the load, reload and unload with the
//! check each owes.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![no_std]
#![deny(missing_docs)]

extern crate alloc;

use alloc::vec::Vec;

use tairix_abi::{DriverHandle, Errno};
use tairix_caps::CapabilitySet;
use tairix_crypto::Ed25519PublicKey;
use tairix_drvhost::{
    DriverEntry, DriverSpawner, Host, HostConfig, ImageSource, SpawnContext, SpawnRegisterError,
};
use tairix_log::Sink;

/// Where the gate reads its image: the gate answers any path with it.
const PATH: &str = "/System/Drivers/driver.rxe";

/// A signed driver image, as a vertical's build script emits it.
#[derive(Clone, Copy, Debug)]
pub struct SignedImage {
    /// The image.
    pub image: &'static [u8],
    /// The key it was signed with: the gate's trust anchor.
    pub signer: [u8; 32],
    /// The syscall-table hash the gate is configured with.
    pub table_hash: [u8; 32],
}

/// What each check of a driver's lifecycle reports as, in its vertical's
/// own failure table.
#[derive(Clone, Copy, Debug)]
pub struct Checks<S> {
    /// The gate refused the image.
    pub load: S,
    /// The host did not hold exactly the driver it loaded.
    pub loaded: S,
    /// The gate refused the reload.
    pub reload: S,
    /// The reload answered the handle it replaced, or left other than one
    /// driver held.
    pub reloaded: S,
    /// The host refused the unload, or still held a driver after it.
    pub unload: S,
}

/// The spawner registering every verified image through one driver entry.
pub struct FixedSpawner {
    entry: DriverEntry,
}

impl FixedSpawner {
    /// Register every verified image through `entry`.
    #[must_use]
    pub const fn new(entry: DriverEntry) -> Self {
        Self { entry }
    }
}

impl DriverSpawner for FixedSpawner {
    fn spawn_and_register(
        &self,
        ctx: &SpawnContext<'_>,
    ) -> Result<DriverHandle, SpawnRegisterError> {
        (self.entry)(ctx.host).map_err(SpawnRegisterError::Register)
    }
}

/// The load gate's inputs: one signed image, and the key it trusts.
pub struct Gate {
    trusted: [Ed25519PublicKey; 1],
    image: SignedImage,
}

impl Gate {
    /// The gate over `image`, or `None` when its signer is not a key.
    #[must_use]
    pub fn new(image: SignedImage) -> Option<Self> {
        let anchor = Ed25519PublicKey::from_bytes(&image.signer).ok()?;
        Some(Self {
            trusted: [anchor],
            image,
        })
    }
}

impl ImageSource for Gate {
    fn read(&self, _path: &str, buf: &mut Vec<u8>) -> Result<(), Errno> {
        buf.extend_from_slice(self.image.image);
        Ok(())
    }
}

/// A driver the gate admitted, and the host holding it.
pub struct Loaded<'g, S> {
    host: Host<'g>,
    handle: DriverHandle,
    checks: Checks<S>,
}

impl<'g, S: Copy> Loaded<'g, S> {
    /// Load `gate`'s image as `caps` through `spawner`, the host's records on
    /// `sink`: then the only driver the host holds, and the one its snapshot
    /// names.
    pub fn load(
        gate: &'g Gate,
        spawner: &'g dyn DriverSpawner,
        sink: &'g dyn Sink,
        caps: &CapabilitySet,
        checks: Checks<S>,
    ) -> Result<Self, S> {
        let mut host = Host::new(HostConfig {
            trusted_signers: &gate.trusted,
            syscall_table_hash: gate.image.table_hash,
            accepted_abi_version: tairix_abi::ABI_VERSION_CURRENT,
            source: gate,
            spawner,
            sink,
        });
        let handle = host.load(PATH, caps).map_err(|_| checks.load)?;
        if host.loaded_count() != 1
            || host.snapshot().first().map(|loaded| loaded.handle) != Some(handle)
        {
            return Err(checks.loaded);
        }
        Ok(Self {
            host,
            handle,
            checks,
        })
    }

    /// Reload the driver as `caps`: a fresh handle, still the only driver the
    /// host holds.
    pub fn reload(&mut self, caps: &CapabilitySet) -> Result<(), S> {
        let handle = self
            .host
            .reload(self.handle, caps)
            .map_err(|_| self.checks.reload)?;
        if handle == self.handle || self.host.loaded_count() != 1 {
            return Err(self.checks.reloaded);
        }
        self.handle = handle;
        Ok(())
    }

    /// Unload the driver, leaving the host holding none.
    pub fn unload(mut self) -> Result<(), S> {
        if self.host.unload(self.handle).is_err() || self.host.loaded_count() != 0 {
            return Err(self.checks.unload);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{Checks, FixedSpawner, Gate, Loaded, SignedImage};
    use tairix_abi::{CapabilityId, DriverError, DriverHandle, DriverHost};
    use tairix_caps::CapabilitySet;
    use tairix_log::{Event, Sink};

    include!(concat!(env!("OUT_DIR"), "/gate_fixture.rs"));

    /// The test image as the build signed it.
    const IMAGE: SignedImage = SignedImage {
        image: GATE_IMAGE,
        signer: TRUSTED_SIGNER_PUBKEY,
        table_hash: SYSCALL_TABLE_HASH,
    };

    /// Each check its own answer.
    const CHECKS: Checks<u8> = Checks {
        load: 1,
        loaded: 2,
        reload: 3,
        reloaded: 4,
        unload: 5,
    };

    /// A driver entry admitting a host that granted the load.
    fn admit(host: &dyn DriverHost) -> Result<DriverHandle, DriverError> {
        if host.has_capability(CapabilityId::DRV_LOAD) {
            DriverHandle::from_raw(0x4741_5445_0000_0001)
        } else {
            Err(DriverError::PermissionDenied)
        }
    }

    /// A driver entry refusing every host.
    fn refuse(_host: &dyn DriverHost) -> Result<DriverHandle, DriverError> {
        Err(DriverError::PermissionDenied)
    }

    /// A sink keeping nothing.
    struct Quiet;

    impl Sink for Quiet {
        fn write_event(&self, _event: &Event<'_>) {}
    }

    fn load_caps() -> CapabilitySet {
        let mut caps = CapabilitySet::empty();
        caps.insert(CapabilityId::DRV_LOAD);
        caps
    }

    #[test]
    fn the_image_loads_reloads_and_unloads() {
        let gate = Gate::new(IMAGE).expect("the signer is a key");
        let spawner = FixedSpawner::new(admit);
        let caps = load_caps();
        let mut driver = Loaded::load(&gate, &spawner, &Quiet, &caps, CHECKS).expect("loads");
        assert_eq!(driver.reload(&caps), Ok(()));
        assert_eq!(driver.unload(), Ok(()));
    }

    #[test]
    fn a_refused_registration_fails_the_load() {
        let gate = Gate::new(IMAGE).expect("the signer is a key");
        let spawner = FixedSpawner::new(refuse);
        let loaded = Loaded::load(&gate, &spawner, &Quiet, &load_caps(), CHECKS);
        assert_eq!(loaded.err(), Some(CHECKS.load));
    }

    #[test]
    fn an_image_signed_for_another_syscall_table_is_refused() {
        let gate = Gate::new(SignedImage {
            table_hash: [0xA5; 32],
            ..IMAGE
        })
        .expect("the signer is a key");
        let spawner = FixedSpawner::new(admit);
        let loaded = Loaded::load(&gate, &spawner, &Quiet, &load_caps(), CHECKS);
        assert_eq!(loaded.err(), Some(CHECKS.load));
    }
}
