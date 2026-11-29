//! The root-unlock vertical: the production interactive unlock policy over a
//! scripted console, against the planted whole-disk encrypted root.

use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use tairix_abi::Errno;
use tairix_drv_storage_virtio_blk::{register as block_register, VirtioBlk, VIRTIO_BLK_DEVICE_ID};
use tairix_itest_port_kernel::{note, SERIAL_SINK};
use tairix_kernel::root_mount::{
    unlock_root_disk_interactively, NoWritableRootSink, UnlockInstall, UnlockOutcome,
};
use tairix_kernel::volume_policy::LateStorageGid;
use tairix_kernel_core::{
    ConsoleRead, LateGroupsDb, LateIdentity, LateUsersDb, NullConsole, UsersDbSource,
};
use tairix_test_encrypted_root_image as disk_image;
use tairix_users::UsersDb;
use tairix_virtio::{Transport, VirtioHost};

use crate::port::PortTransport;
use crate::scenario::Vertical;

/// The planted encrypted root, unlocked through the production interactive
/// policy with the fixture passphrase typed at its prompt, its installed
/// database authenticating the planted account.
pub const ROOT_UNLOCK: Vertical = Vertical {
    device: VIRTIO_BLK_DEVICE_ID,
    register: block_register,
    tail: root_unlock::<PortTransport>,
    start: "root-unlock: scenario start",
};

/// The console an operator types the fixture passphrase and its line end at,
/// then nothing more.
struct ScriptedPassphrase {
    cursor: AtomicUsize,
}

impl ScriptedPassphrase {
    /// Nothing typed yet.
    const fn new() -> Self {
        Self {
            cursor: AtomicUsize::new(0),
        }
    }
}

impl ConsoleRead for ScriptedPassphrase {
    fn read(&self, buf: &mut [u8]) -> Result<usize, Errno> {
        let Some(slot) = buf.first_mut() else {
            return Ok(0);
        };
        let at = self.cursor.load(Ordering::Relaxed);
        let byte = match disk_image::PASSPHRASE.get(at) {
            Some(&byte) => byte,
            None if at == disk_image::PASSPHRASE.len() => b'\n',
            // The line is spent: end of input, so a refused unlock ends.
            None => return Ok(0),
        };
        *slot = byte;
        self.cursor.store(at.saturating_add(1), Ordering::Relaxed);
        Ok(1)
    }

    fn input_ready(&self) -> bool {
        self.cursor.load(Ordering::Relaxed) <= disk_image::PASSPHRASE.len()
    }
}

/// Open the encrypted root, unlock it through the production policy, and
/// require the unlock to install a database, hand console 0 back, and serve a
/// database that authenticates the planted account.
fn root_unlock<Tr: Transport>(transport: Tr, host: &dyn VirtioHost) -> Result<(), &'static str> {
    let blk = VirtioBlk::open(transport, host).map_err(|_| "virtio-blk open")?;
    note("root-unlock: virtio-blk root device open");
    // Fresh cells stand where the boot-wired ones would: the policy is the
    // same, and the run holds no global state.
    let users = LateUsersDb::new();
    let identity = LateIdentity::new();
    identity
        .install(
            tairix_kernel_core::system_identity_table(&SERIAL_SINK)
                .map_err(|_| "compiled identity build")?,
        )
        .map_err(|_| "compiled identity install")?;
    let released = AtomicBool::new(false);
    let outcome = unlock_root_disk_interactively(
        blk,
        &NullConsole,
        &ScriptedPassphrase::new(),
        &UnlockInstall {
            users: &users,
            identity: &identity,
            groups: &LateGroupsDb::new(),
            writable: &NoWritableRootSink,
            admin: None,
            storage_gid: &LateStorageGid::new(),
        },
        &SERIAL_SINK,
        // The passphrase is right first time, so no wrong-passphrase pause.
        &|| true,
        &|| released.store(true, Ordering::Release),
        None,
    );
    if outcome != UnlockOutcome::Installed {
        return Err("interactive unlock did not install a database");
    }
    if !released.load(Ordering::Acquire) {
        return Err("successful unlock did not release console 0 to login");
    }
    note("root-unlock: passphrase accepted, users database installed");
    authenticates(&users)?;
    note("root-unlock: planted account authenticates");
    Ok(())
}

/// Whether the database `users` serves authenticates the planted account and
/// refuses a wrong password.
fn authenticates(users: &LateUsersDb) -> Result<(), &'static str> {
    let text = users
        .text()
        .map_err(|_| "late cell empty after a reported install")?;
    let db = UsersDb::parse(core::str::from_utf8(&text).map_err(|_| "served db is not utf-8")?)
        .map_err(|_| "served users database does not parse")?;
    let record = db
        .authenticate(disk_image::USERNAME, disk_image::PASSWORD.as_bytes())
        .map_err(|_| "planted account refused through the installed cell")?;
    if record.username() != disk_image::USERNAME {
        return Err("authenticated record names the wrong account");
    }
    if db
        .authenticate(disk_image::USERNAME, b"wrong password")
        .is_ok()
    {
        return Err("a wrong password must be refused");
    }
    Ok(())
}
