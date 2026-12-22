//! The system's own accounts: the system user, and the one account each
//! service runs as.
//!
//! Each is compiled into the kernel's identity table and attested on every
//! IPC origin, so a protocol names the account its server must be
//! ([`crate::net::from_network_stack`]), and the kernel binds each reserved
//! rendezvous only for the account that serves it
//! ([`crate::ipc::reserved_owner`]). The account set itself is `tairix_users`',
//! which names each of these.

/// The system user: init, the drivers, and the kernel's own threads.
pub const SYSTEM_UID: u32 = 0;
/// The device manager, the one principal that sees a device both arrive and
/// leave.
pub const DEVMGR_UID: u32 = 10;
/// The System Information broker.
pub const SYSINFOD_UID: u32 = 11;
/// The seat manager.
pub const SEATMGR_UID: u32 = 12;
/// The login service, which owns a session's start and end.
pub const LOGIN_UID: u32 = 13;
/// The network stack.
pub const NETSTACK_UID: u32 = 14;
/// The font service.
pub const FONTD_UID: u32 = 15;
/// The graphical login screen.
pub const GREETER_UID: u32 = 16;
/// The app-data service.
pub const CONFD_UID: u32 = 17;
/// The time service.
pub const TIMED_UID: u32 = 18;
/// The audio service.
pub const AUDIOD_UID: u32 = 19;
/// The link-local discovery service.
pub const DISCOVERYD_UID: u32 = 20;
/// The cue authority.
pub const SOUNDD_UID: u32 = 21;
/// The machine-settings service.
pub const SETTINGSD_UID: u32 = 22;
/// The cooling service.
pub const THERMALD_UID: u32 = 23;
/// The network-share service.
pub const SMBFS_UID: u32 = 24;
/// The journal service.
pub const JOURNALD_UID: u32 = 25;
/// The SMB file server.
pub const SMBD_UID: u32 = 26;
/// The wireless service.
pub const WLAND_UID: u32 = 27;
