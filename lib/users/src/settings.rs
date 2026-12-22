//! The directories under `/System/Settings` a service keeps its own state in.
//!
//! `/System/Settings` is the system user's, so a service writes only in a
//! directory laid out for it. The image builder and the test fixtures lay
//! them out through [`provision_settings_dirs`], so no two volumes can differ
//! in who owns which.

use tairix_abi::driver::filesystem::{NodeId, NodeKind, NodeSecurity};
use tairix_abi::driver_store::SystemConfigFile;
use tairix_abi::time::TIME_STATE_DIR;
use tairix_abi::wlan::WIRELESS_STATE_DIR;
use tairix_abi::SERVICE_OVERRIDES_DIR;

use crate::provision::{SERVICES_GID, SETTINGSD_UID, SYSTEM_GID, SYSTEM_UID, TIMED_UID, WLAND_UID};
use crate::record::{Gid, Uid};
use crate::shape::{claim_dir, ensure_dir, ShapeError, ShapeTree};

/// The record a directory the walks make on the way is born with: the system
/// user's, as the image's own skeleton is.
const SYSTEM_DIR: NodeSecurity =
    NodeSecurity::created(NodeKind::Directory, SYSTEM_UID.0, SYSTEM_GID.0);

/// The view path every [`SETTINGS_DIRS`] directory is directly beneath.
pub const SETTINGS_ROOT: &str = "/System/Settings";

/// One service's directory under [`SETTINGS_ROOT`], and whose it is.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SettingsDir {
    /// The directory's view path.
    pub path: &'static str,
    /// Its permission bits.
    pub mode: u32,
    /// Its owner.
    pub uid: Uid,
    /// Its group.
    pub gid: Gid,
}

impl SettingsDir {
    /// The directory's name within [`SETTINGS_ROOT`].
    #[must_use]
    pub fn name(&self) -> &'static str {
        self.path.rsplit('/').next().unwrap_or(self.path)
    }

    /// The record of a document in this directory: the directory's owner's,
    /// readable as far as the directory reaches. A service replaces its
    /// documents keeping their owner, and holds no authority to change one.
    #[must_use]
    pub const fn document_security(&self) -> NodeSecurity {
        NodeSecurity::new(self.mode & !0o111, self.uid.0, self.gid.0)
    }
}

/// Every service's directory under `/System/Settings`.
pub const SETTINGS_DIRS: [SettingsDir; 6] = [
    SettingsDir {
        path: SystemConfigFile::System.dir(),
        mode: 0o755,
        uid: SETTINGSD_UID,
        gid: SERVICES_GID,
    },
    // The network configuration names the machine's hardware and its
    // addresses, so only the services group may reach it.
    SettingsDir {
        path: SystemConfigFile::Network.dir(),
        mode: 0o750,
        uid: SETTINGSD_UID,
        gid: SERVICES_GID,
    },
    // Every principal reads which folders are shared and with whom, and only
    // the settings service writes it.
    SettingsDir {
        path: SystemConfigFile::Sharing.dir(),
        mode: 0o755,
        uid: SETTINGSD_UID,
        gid: SERVICES_GID,
    },
    SettingsDir {
        path: TIME_STATE_DIR,
        mode: 0o755,
        uid: TIMED_UID,
        gid: SERVICES_GID,
    },
    SettingsDir {
        path: SERVICE_OVERRIDES_DIR,
        mode: 0o755,
        uid: SYSTEM_UID,
        gid: SYSTEM_GID,
    },
    // The networks the machine joins and their passphrases: the wireless
    // service's alone.
    SettingsDir {
        path: WIRELESS_STATE_DIR,
        mode: 0o700,
        uid: WLAND_UID,
        gid: SERVICES_GID,
    },
];

/// The directory holding the administrator's layer of `which`.
#[must_use]
pub const fn document_dir(which: SystemConfigFile) -> SettingsDir {
    match which {
        SystemConfigFile::System => SETTINGS_DIRS[0],
        SystemConfigFile::Network => SETTINGS_DIRS[1],
        SystemConfigFile::Sharing => SETTINGS_DIRS[2],
    }
}

/// The record of the directory the image's default of `which` sits in, on
/// the read-only volume: the administrator's directory's reach, owned by the
/// system user whose image writes it.
#[must_use]
pub const fn default_dir_security(which: SystemConfigFile) -> NodeSecurity {
    let dir = document_dir(which);
    NodeSecurity::new(dir.mode, SYSTEM_UID.0, dir.gid.0)
}

/// Lay out the directory each settings document's image default is planted
/// in on the read-only `/System` volume whose root is `volume`, with
/// [`default_dir_security`]; a directory missing on the way is born the
/// system user's.
///
/// # Errors
///
/// [`ShapeError::Occupied`] when something other than a directory holds a
/// name on the way, and [`ShapeError::Driver`] for a refusal by the volume.
pub fn provision_default_dirs<T>(tree: &mut T, volume: NodeId) -> Result<(), ShapeError>
where
    T: ShapeTree + ?Sized,
{
    for which in SystemConfigFile::ALL {
        let path = which.volume_path();
        let dirs = path.rsplit_once('/').map_or("", |(dirs, _)| dirs);
        let (above, leaf) = dirs.rsplit_once('/').unwrap_or(("", dirs));
        let mut node = volume;
        for name in above.split('/').filter(|name| !name.is_empty()) {
            node = ensure_dir(tree, node, name, SYSTEM_DIR)?.ok_or(ShapeError::Occupied)?;
        }
        claim_dir(tree, node, leaf, default_dir_security(which))?;
    }
    Ok(())
}

/// Lay out every [`SETTINGS_DIRS`] directory in `settings`, a volume's
/// `/System/Settings`.
///
/// One already there is re-stamped rather than trusted: its record is the
/// OS's, and one left as another principal's would let that principal write a
/// service's state.
///
/// # Errors
///
/// [`ShapeError::Occupied`] when something other than a directory holds one
/// of the names, and [`ShapeError::Driver`] for a refusal by the volume.
pub fn provision_settings_dirs<T>(tree: &mut T, settings: NodeId) -> Result<(), ShapeError>
where
    T: ShapeTree + ?Sized,
{
    for dir in SETTINGS_DIRS {
        let security = NodeSecurity::new(dir.mode, dir.uid.0, dir.gid.0);
        claim_dir(tree, settings, dir.name(), security)?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "settings_tests.rs"]
mod tests;
