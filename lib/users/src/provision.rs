//! The compiled-in system identity: the OS-owned accounts and groups
//! (`plans/USERS.md`).
//!
//! The system/service accounts are **kernel policy, not volume data**:
//! their records are compiled into the kernel (via
//! `kernel/core::groups`), never written to or read from a disk, so they
//! are tamper-proof exactly as the kernel text is and are available from
//! the first instruction of boot on every architecture — before any
//! volume is mounted or unlocked. The on-disk databases under
//! `/System/Security` hold only *human* accounts and their groups; the
//! kernel merges the two halves into one identity table and refuses any
//! on-disk record that collides with the compiled identity (a system-band
//! id or a reserved name), fail closed.
//!
//! The set defined here:
//!
//! * `system` — the non-authenticating uid 0 identity. The kernel's
//!   compiled-in bootstrap credential is uid 0/gid 0 with **no**
//!   capabilities; this record is merely the *name* that identity
//!   resolves to, so `/System`'s owner reads as `system` in listings and
//!   audit output. Its ceiling is empty — powers come from capabilities,
//!   and the boot floor holds none.
//! * One account per system service (`devmgr`, `sysinfod`, `seatmgr`, `login`,
//!   `netstack`, `fontd`, `greeter`, `confd`, `timed`, `audiod`, `discoveryd`,
//!   `soundd`, `settingsd`, `thermald`, `smbfs`),
//!   each with its own uid in the
//!   system range and primary group [`SERVICES_GROUP`] — never a shared service
//!   user, so per-service log partitioning, IPC peer attestation, and
//!   blast-radius containment all key off a real per-service principal. Each
//!   carries exactly its own service's ceiling ([`crate::grants`]), so the
//!   ceiling∩manifest intersection does real work.
//! * The groups those records reference: `system` and `services`. The
//!   well-known removable-storage group ([`crate::STORAGE_GROUP`]) is
//!   **not** part of the compiled identity: storage membership is
//!   admin-managed data about human accounts, so that group lives in the
//!   on-disk registry beside them (`plans/DEVICES.md` D3d).
//!
//! Every service account is [`AccountState::NoLogin`]: no home, no shell,
//! and the typed never-authenticates password marker — structurally
//! incapable of a session. PID 1 resolves a startup-config account name
//! onto its uid through [`system_account_uid`] (pure, allocation-free)
//! and spawns each service with that concrete `target_uid`.

use alloc::vec::Vec;

use tairix_abi::system_account as account;
use tairix_abi::CapabilityId;

use crate::grants::{
    capability_set, AUDIOD_CEILING, CONFD_CEILING, DEVMGR_CEILING, DISCOVERYD_CEILING,
    FONTD_CEILING, GREETER_CEILING, JOURNALD_CEILING, LOGIN_CEILING, NETSTACK_CEILING,
    SEATMGR_CEILING, SETTINGSD_CEILING, SMBD_CEILING, SMBFS_CEILING, SOUNDD_CEILING,
    SYSINFOD_CEILING, THERMALD_CEILING, TIMED_CEILING, WLAND_CEILING,
};
use crate::groups::GroupRecord;
use crate::password::StoredPassword;
use crate::record::{AccountState, Gid, Identity, Uid, UserRecord};
use crate::ParseError;

/// Name of the system account every OS-owned file resolves to.
pub const SYSTEM_USERNAME: &str = "system";

/// The [`Uid`] the `system` record names: the kernel's bootstrap
/// identity, uid 0.
pub const SYSTEM_UID: Uid = Uid(account::SYSTEM_UID);

/// Name of the system account's primary group.
pub const SYSTEM_GROUP: &str = "system";

/// The [`Gid`] of [`SYSTEM_GROUP`]: the kernel's bootstrap gid, 0.
pub const SYSTEM_GID: Gid = Gid(0);

/// Name of the shared service group every service account's primary gid
/// references — common read access to service-facing paths only; each
/// service's authority stays its own account's ceiling.
pub const SERVICES_GROUP: &str = "services";

/// The [`Gid`] of [`SERVICES_GROUP`] (system range, following the
/// `storage:100` precedent).
pub const SERVICES_GID: Gid = Gid(101);

/// Name of the device-manager service account.
pub const DEVMGR_USERNAME: &str = "devmgr";

/// The [`Uid`] of [`DEVMGR_USERNAME`].
pub const DEVMGR_UID: Uid = Uid(account::DEVMGR_UID);

/// Name of the System Information broker service account.
pub const SYSINFOD_USERNAME: &str = "sysinfod";

/// The [`Uid`] of [`SYSINFOD_USERNAME`].
pub const SYSINFOD_UID: Uid = Uid(account::SYSINFOD_UID);

/// Name of the seat-manager service account.
pub const SEATMGR_USERNAME: &str = "seatmgr";

/// The [`Uid`] of [`SEATMGR_USERNAME`].
pub const SEATMGR_UID: Uid = Uid(account::SEATMGR_UID);

/// Name of the login service account.
pub const LOGIN_USERNAME: &str = "login";

/// The [`Uid`] of [`LOGIN_USERNAME`].
pub const LOGIN_UID: Uid = Uid(account::LOGIN_UID);

/// Name of the network-stack service account.
pub const NETSTACK_USERNAME: &str = "netstack";

/// The [`Uid`] of [`NETSTACK_USERNAME`].
pub const NETSTACK_UID: Uid = Uid(account::NETSTACK_UID);

/// Name of the sandboxed font-service account.
pub const FONTD_USERNAME: &str = "fontd";

/// The [`Uid`] of [`FONTD_USERNAME`].
pub const FONTD_UID: Uid = Uid(account::FONTD_UID);

/// Name of the graphical login-screen service account.
pub const GREETER_USERNAME: &str = "greeter";

/// The [`Uid`] of [`GREETER_USERNAME`].
pub const GREETER_UID: Uid = Uid(account::GREETER_UID);

/// Name of the app-data service account — the only holder of
/// `CAP_APPDATA_ADMIN`, and the owner of every user's gated per-app store.
pub const CONFD_USERNAME: &str = "confd";

/// The [`Uid`] of [`CONFD_USERNAME`].
pub const CONFD_UID: Uid = Uid(account::CONFD_UID);

/// Name of the time-synchronisation service account — the only holder of
/// `CAP_TIME_SET`.
pub const TIMED_USERNAME: &str = "timed";

/// The [`Uid`] of [`TIMED_USERNAME`].
pub const TIMED_UID: Uid = Uid(account::TIMED_UID);

/// Name of the audio service account — the only holder of
/// `CAP_AUDIO_DEVICE`, and the one process that speaks `audiochan-v1`.
pub const AUDIOD_USERNAME: &str = "audiod";

/// The [`Uid`] of [`AUDIOD_USERNAME`].
pub const AUDIOD_UID: Uid = Uid(account::AUDIOD_UID);

/// Name of the link-local discovery service account — the one principal the
/// network stack lets speak multicast DNS.
pub const DISCOVERYD_USERNAME: &str = "discoveryd";

/// The [`Uid`] of [`DISCOVERYD_USERNAME`].
pub const DISCOVERYD_UID: Uid = Uid(account::DISCOVERYD_UID);

/// Name of the cue authority's service account — the one principal the audio
/// service plays a notification for the machine or another session for.
pub const SOUNDD_USERNAME: &str = "soundd";

/// The [`Uid`] of [`SOUNDD_USERNAME`], which the audio service admits those
/// tenancies by.
pub const SOUNDD_UID: Uid = Uid(account::SOUNDD_UID);

/// Name of the machine-settings service account — the one writer of the
/// administrator's machine and network configuration.
pub const SETTINGSD_USERNAME: &str = "settingsd";

/// The [`Uid`] of [`SETTINGSD_USERNAME`].
pub const SETTINGSD_UID: Uid = Uid(account::SETTINGSD_UID);

/// Name of the cooling service account — the only holder of `CAP_GPIO`.
pub const THERMALD_USERNAME: &str = "thermald";

/// The [`Uid`] of [`THERMALD_USERNAME`].
pub const THERMALD_UID: Uid = Uid(account::THERMALD_UID);

/// Name of the network-share service account.
pub const SMBFS_USERNAME: &str = "smbfs";

/// The [`Uid`] of [`SMBFS_USERNAME`].
pub const SMBFS_UID: Uid = Uid(account::SMBFS_UID);

/// Name of the journal service account, which alone serves the log ingress.
pub const JOURNALD_USERNAME: &str = "journald";

/// The [`Uid`] of [`JOURNALD_USERNAME`].
pub const JOURNALD_UID: Uid = Uid(account::JOURNALD_UID);

/// Name of the SMB file server's account.
pub const SMBD_USERNAME: &str = "smbd";

/// The [`Uid`] of [`SMBD_USERNAME`].
pub const SMBD_UID: Uid = Uid(account::SMBD_UID);

/// Name of the wireless service account — the one process that drives the
/// radios' control channels.
pub const WLAND_USERNAME: &str = "wland";

/// The [`Uid`] of [`WLAND_USERNAME`].
pub const WLAND_UID: Uid = Uid(account::WLAND_UID);

/// One compiled-in account's specification: the single row both
/// [`system_accounts`] and [`system_account_uid`] read, so the record
/// set and the name→uid lookup can never diverge.
struct SystemAccountSpec {
    username: &'static str,
    uid: Uid,
    primary_gid: Gid,
    display_name: &'static str,
    ceiling: &'static [CapabilityId],
}

/// The compiled-in account table, in stable order: `system`, then one
/// row per service.
const SYSTEM_ACCOUNTS: &[SystemAccountSpec] = &[
    SystemAccountSpec {
        username: SYSTEM_USERNAME,
        uid: SYSTEM_UID,
        primary_gid: SYSTEM_GID,
        display_name: "System",
        ceiling: &[],
    },
    SystemAccountSpec {
        username: DEVMGR_USERNAME,
        uid: DEVMGR_UID,
        primary_gid: SERVICES_GID,
        display_name: "Device Manager",
        ceiling: DEVMGR_CEILING,
    },
    SystemAccountSpec {
        username: SYSINFOD_USERNAME,
        uid: SYSINFOD_UID,
        primary_gid: SERVICES_GID,
        display_name: "System Information Service",
        ceiling: SYSINFOD_CEILING,
    },
    SystemAccountSpec {
        username: SEATMGR_USERNAME,
        uid: SEATMGR_UID,
        primary_gid: SERVICES_GID,
        display_name: "Seat Manager",
        ceiling: SEATMGR_CEILING,
    },
    SystemAccountSpec {
        username: LOGIN_USERNAME,
        uid: LOGIN_UID,
        primary_gid: SERVICES_GID,
        display_name: "Login Service",
        ceiling: LOGIN_CEILING,
    },
    SystemAccountSpec {
        username: NETSTACK_USERNAME,
        uid: NETSTACK_UID,
        primary_gid: SERVICES_GID,
        display_name: "Network Stack",
        ceiling: NETSTACK_CEILING,
    },
    SystemAccountSpec {
        username: FONTD_USERNAME,
        uid: FONTD_UID,
        primary_gid: SERVICES_GID,
        display_name: "Font Service",
        ceiling: FONTD_CEILING,
    },
    SystemAccountSpec {
        username: GREETER_USERNAME,
        uid: GREETER_UID,
        primary_gid: SERVICES_GID,
        display_name: "Login Screen",
        ceiling: GREETER_CEILING,
    },
    SystemAccountSpec {
        username: CONFD_USERNAME,
        uid: CONFD_UID,
        primary_gid: SERVICES_GID,
        display_name: "App Data Service",
        ceiling: CONFD_CEILING,
    },
    SystemAccountSpec {
        username: TIMED_USERNAME,
        uid: TIMED_UID,
        primary_gid: SERVICES_GID,
        display_name: "Time Service",
        ceiling: TIMED_CEILING,
    },
    SystemAccountSpec {
        username: AUDIOD_USERNAME,
        uid: AUDIOD_UID,
        primary_gid: SERVICES_GID,
        display_name: "Audio Service",
        ceiling: AUDIOD_CEILING,
    },
    SystemAccountSpec {
        username: DISCOVERYD_USERNAME,
        uid: DISCOVERYD_UID,
        primary_gid: SERVICES_GID,
        display_name: "Discovery Service",
        ceiling: DISCOVERYD_CEILING,
    },
    SystemAccountSpec {
        username: SOUNDD_USERNAME,
        uid: SOUNDD_UID,
        primary_gid: SERVICES_GID,
        display_name: "Sound Service",
        ceiling: SOUNDD_CEILING,
    },
    SystemAccountSpec {
        username: SETTINGSD_USERNAME,
        uid: SETTINGSD_UID,
        primary_gid: SERVICES_GID,
        display_name: "Settings Service",
        ceiling: SETTINGSD_CEILING,
    },
    SystemAccountSpec {
        username: THERMALD_USERNAME,
        uid: THERMALD_UID,
        primary_gid: SERVICES_GID,
        display_name: "Cooling Service",
        ceiling: THERMALD_CEILING,
    },
    SystemAccountSpec {
        username: SMBFS_USERNAME,
        uid: SMBFS_UID,
        primary_gid: SERVICES_GID,
        display_name: "Network Share Service",
        ceiling: SMBFS_CEILING,
    },
    SystemAccountSpec {
        username: JOURNALD_USERNAME,
        uid: JOURNALD_UID,
        primary_gid: SERVICES_GID,
        display_name: "Journal Service",
        ceiling: JOURNALD_CEILING,
    },
    SystemAccountSpec {
        username: SMBD_USERNAME,
        uid: SMBD_UID,
        primary_gid: SERVICES_GID,
        display_name: "File Sharing Service",
        ceiling: SMBD_CEILING,
    },
    SystemAccountSpec {
        username: WLAND_USERNAME,
        uid: WLAND_UID,
        primary_gid: SERVICES_GID,
        display_name: "Wireless Service",
        ceiling: WLAND_CEILING,
    },
];

/// Resolve a compiled-in system account's name onto its [`Uid`].
///
/// Pure and allocation-free: PID 1's startup-config parser validates and
/// resolves each `service`/`session` directive's account name through
/// this lookup at parse time, so a config naming an unknown account is
/// rejected before anything is spawned (fail closed). Returns `None` for
/// any name outside the compiled table — human accounts are not
/// resolvable here; they live in the on-disk database.
#[must_use]
pub fn system_account_uid(name: &str) -> Option<Uid> {
    SYSTEM_ACCOUNTS
        .iter()
        .find(|spec| spec.username == name)
        .map(|spec| spec.uid)
}

/// The compiled-in accounts as the public user directory lists them — uid,
/// login group and username, in stable table order — the rows the kernel's
/// user-directory introspection serves ahead of the on-disk human records,
/// so `ls -l`, `ps`, and `top` render a system uid's name, and `chown
/// OWNER:` its login group, without any volume being mounted. Carries no
/// credential material.
pub fn system_account_directory() -> impl Iterator<Item = (Uid, Gid, &'static str)> {
    SYSTEM_ACCOUNTS
        .iter()
        .map(|spec| (spec.uid, spec.primary_gid, spec.username))
}

/// The compiled-in account `uid` names, as its record holds it, built with
/// nothing from the heap; [`None`] for a uid no system account has.
#[must_use]
pub fn system_account_identity(uid: Uid) -> Option<Identity<'static>> {
    SYSTEM_ACCOUNTS
        .iter()
        .find(|spec| spec.uid == uid)
        .map(no_login_identity)
}

/// The compiled-in groups as the public group directory lists them — gid
/// and name, in the order [`system_groups`] holds them — built with nothing
/// from the heap.
pub fn system_group_directory() -> impl Iterator<Item = (Gid, &'static str)> {
    SYSTEM_GROUPS.into_iter()
}

/// The compiled-in groups: `system` and `services`, exactly the groups the
/// [`system_accounts`] reference.
const SYSTEM_GROUPS: [(Gid, &str); 2] =
    [(SYSTEM_GID, SYSTEM_GROUP), (SERVICES_GID, SERVICES_GROUP)];

/// Whether `name` is a compiled-in system account's username.
///
/// The kernel's identity merge refuses an on-disk account carrying a
/// reserved name, so a tampered or misprovisioned volume can never
/// shadow a system identity.
#[must_use]
pub fn is_system_account_name(name: &str) -> bool {
    system_account_uid(name).is_some()
}

/// Whether `name` is a compiled-in system group's name.
///
/// The kernel's identity merge refuses an on-disk group carrying a
/// reserved name, exactly as [`is_system_account_name`] does for users.
#[must_use]
pub fn is_system_group_name(name: &str) -> bool {
    name == SYSTEM_GROUP || name == SERVICES_GROUP
}

/// The identity of the no-login account `spec` compiles in: no home, no
/// shell, and exactly its ceiling as its grants.
fn no_login_identity(spec: &SystemAccountSpec) -> Identity<'static> {
    Identity {
        username: spec.username,
        uid: spec.uid,
        primary_gid: spec.primary_gid,
        supplementary_gids: &[],
        display_name: spec.display_name,
        home: None,
        shell: None,
        capabilities: capability_set(spec.ceiling),
        state: AccountState::NoLogin,
    }
}

/// The compiled-in system accounts, in stable order: `system`, then one
/// record per service.
///
/// Consumed by the kernel's identity-table build (`kernel/core`), never
/// authored to disk: the on-disk `/System/Security/Users` database holds
/// only human accounts.
///
/// # Errors
///
/// [`ParseError::OutOfMemory`] when the heap cannot hold them. A compiled
/// record violating the format invariants is unreachable by construction
/// (pinned by the tests below), but the consumer fails closed rather than
/// panicking.
pub fn system_accounts() -> Result<Vec<UserRecord>, ParseError> {
    let mut records = Vec::new();
    records
        .try_reserve_exact(SYSTEM_ACCOUNTS.len())
        .map_err(|_| ParseError::OutOfMemory)?;
    for spec in SYSTEM_ACCOUNTS {
        records.push(UserRecord::new(
            no_login_identity(spec),
            StoredPassword::NeverAuthenticates,
        )?);
    }
    Ok(records)
}

/// The compiled-in system groups, as records.
///
/// Consumed by the kernel's identity-table build beside
/// [`system_accounts`]; the removable-storage group stays in the on-disk
/// registry (`plans/DEVICES.md` D3d).
///
/// # Errors
///
/// As [`system_accounts`].
pub fn system_groups() -> Result<Vec<GroupRecord>, ParseError> {
    let mut groups = Vec::new();
    groups
        .try_reserve_exact(SYSTEM_GROUPS.len())
        .map_err(|_| ParseError::OutOfMemory)?;
    for (gid, name) in SYSTEM_GROUPS {
        groups.push(GroupRecord::new(name, gid)?);
    }
    Ok(groups)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::UsersDb;
    use crate::groups::GroupsDb;
    use crate::policy::IdRange;
    use crate::AuthError;
    use tairix_caps::CapabilitySet;

    #[test]
    fn the_system_account_set_is_pinned() {
        let records = system_accounts().expect("valid compiled identity");
        let summary: Vec<(&str, u32, u32)> = records
            .iter()
            .map(|r| (r.username(), r.uid().0, r.primary_gid().0))
            .collect();
        assert_eq!(
            summary,
            [
                ("system", 0, 0),
                ("devmgr", 10, 101),
                ("sysinfod", 11, 101),
                ("seatmgr", 12, 101),
                ("login", 13, 101),
                ("netstack", 14, 101),
                ("fontd", 15, 101),
                ("greeter", 16, 101),
                ("confd", 17, 101),
                ("timed", 18, 101),
                ("audiod", 19, 101),
                ("discoveryd", 20, 101),
                ("soundd", 21, 101),
                ("settingsd", 22, 101),
                ("thermald", 23, 101),
                ("smbfs", 24, 101),
                ("journald", 25, 101),
                ("smbd", 26, 101),
                ("wland", 27, 101),
            ]
        );
        for record in &records {
            assert_eq!(record.state(), AccountState::NoLogin);
            assert_eq!(record.home(), None);
            assert_eq!(record.shell(), None);
            assert_eq!(*record.password(), StoredPassword::NeverAuthenticates);
            assert!(IdRange::System.contains(record.uid().0));
            assert!(IdRange::System.contains(record.primary_gid().0));
        }
    }

    #[test]
    fn each_service_account_carries_exactly_its_own_ceiling() {
        let records = system_accounts().expect("valid compiled identity");
        let by_name = |name: &str| {
            records
                .iter()
                .find(|r| r.username() == name)
                .expect("account present")
        };
        assert_eq!(by_name("system").capabilities(), CapabilitySet::empty());
        assert_eq!(
            by_name("devmgr").capabilities(),
            capability_set(DEVMGR_CEILING)
        );
        assert_eq!(
            by_name("sysinfod").capabilities(),
            capability_set(SYSINFOD_CEILING)
        );
        assert_eq!(
            by_name("seatmgr").capabilities(),
            capability_set(SEATMGR_CEILING)
        );
        assert_eq!(
            by_name("login").capabilities(),
            capability_set(LOGIN_CEILING)
        );
        assert_eq!(
            by_name("fontd").capabilities(),
            capability_set(FONTD_CEILING)
        );
        assert_eq!(
            by_name("greeter").capabilities(),
            capability_set(GREETER_CEILING)
        );
        assert_eq!(
            by_name("confd").capabilities(),
            capability_set(CONFD_CEILING)
        );
        assert_eq!(
            by_name("timed").capabilities(),
            capability_set(TIMED_CEILING)
        );
        assert_eq!(
            by_name("audiod").capabilities(),
            capability_set(AUDIOD_CEILING)
        );
        assert_eq!(
            by_name("discoveryd").capabilities(),
            capability_set(DISCOVERYD_CEILING)
        );
        assert_eq!(
            by_name("soundd").capabilities(),
            capability_set(SOUNDD_CEILING)
        );
        assert_eq!(
            by_name("settingsd").capabilities(),
            capability_set(SETTINGSD_CEILING)
        );
        assert_eq!(
            by_name("thermald").capabilities(),
            capability_set(THERMALD_CEILING)
        );
        assert_eq!(
            by_name("smbfs").capabilities(),
            capability_set(SMBFS_CEILING)
        );
        assert_eq!(
            by_name("journald").capabilities(),
            capability_set(JOURNALD_CEILING)
        );
        assert_eq!(by_name("smbd").capabilities(), capability_set(SMBD_CEILING));
        assert_eq!(
            by_name("wland").capabilities(),
            capability_set(WLAND_CEILING)
        );
    }

    #[test]
    fn the_name_lookup_matches_the_record_set_exactly() {
        // Both read the same table, so this pins the lookup honest.
        for record in system_accounts().expect("valid compiled identity") {
            assert_eq!(
                system_account_uid(record.username()),
                Some(record.uid()),
                "{} resolves to its own uid",
                record.username()
            );
            assert!(is_system_account_name(record.username()));
        }
        assert_eq!(system_account_uid("root"), None);
        assert_eq!(system_account_uid(""), None);
        assert!(!is_system_account_name("root"));
    }

    #[test]
    fn the_group_name_guard_covers_exactly_the_compiled_groups() {
        let groups = system_groups().expect("valid compiled identity");
        for group in &groups {
            assert!(is_system_group_name(group.name()));
        }
        assert!(!is_system_group_name("storage"));
        assert!(!is_system_group_name("wheel"));
        assert!(!is_system_group_name(""));
    }

    #[test]
    fn the_system_groups_cover_every_compiled_reference() {
        let groups = GroupsDb::new(system_groups().expect("valid compiled identity"))
            .expect("valid registry");
        let summary: Vec<(&str, u32)> = groups
            .records()
            .iter()
            .map(|g| (g.name(), g.gid().0))
            .collect();
        assert_eq!(summary, [("system", 0), ("services", 101)]);
        for record in system_accounts().expect("valid compiled identity") {
            assert!(groups.lookup_gid(record.primary_gid()).is_some());
        }
    }

    #[test]
    fn the_system_accounts_form_a_valid_database_no_one_can_log_into() {
        let db = UsersDb::new(system_accounts().expect("valid compiled identity"))
            .expect("valid database");
        let text = db.serialise().expect("serialises");
        assert_eq!(UsersDb::parse(&text), Ok(db.clone()));
        for record in db.records() {
            assert_eq!(
                db.authenticate(record.username(), b""),
                Err(AuthError::InvalidCredentials)
            );
            assert_eq!(
                db.authenticate(record.username(), b"*"),
                Err(AuthError::InvalidCredentials)
            );
        }
    }
}
