//! A tree connect's opener: spawned as the signed-in account holding only
//! filesystem access, it opens a share's folder and delegates it to the
//! session's file worker (`plans/SHARING.md` §1).
//!
//! It decides what to open from the shares document itself, by its own
//! kernel-attested account, so a front that asked for more than the document
//! grants that account is refused: the opener delegates no folder the account
//! could not have reached by signing in.

use alloc::string::String;

use tairix_abi::{Errno, ProcId, GRANT_EXTENT_INHERIT};
use tairix_shareconfig::{Access, SharesConfig};
use tairix_smb::server::TreeAccess;
use tairix_smb::status::NtStatus;

use crate::shares::Account;

/// The role token an opener is re-entered with.
pub const ROLE: &[u8] = b"--smbd-opener";

/// The folder the share `id` names and how far `account` reaches it, as the
/// shares document says now.
///
/// # Errors
///
/// `STATUS_BAD_NETWORK_NAME` for no such share, `STATUS_ACCESS_DENIED` for
/// one the account does not reach.
pub fn decide(
    config: &SharesConfig,
    id: &str,
    account: &Account,
) -> Result<(String, TreeAccess), NtStatus> {
    let share = config.share(id).ok_or(NtStatus::BAD_NETWORK_NAME)?;
    let access = match account.reach(share) {
        Access::None => return Err(NtStatus::ACCESS_DENIED),
        Access::ReadOnly => TreeAccess::ReadOnly,
        Access::ReadWrite => TreeAccess::ReadWrite,
    };
    Ok((String::from(share.path()), access))
}

/// The write ceiling a folder is delegated with: nothing beneath a read-only
/// share may change.
#[must_use]
pub const fn ceiling(access: TreeAccess) -> u64 {
    match access {
        TreeAccess::ReadOnly => 0,
        TreeAccess::ReadWrite => GRANT_EXTENT_INHERIT,
    }
}

/// The status a refusal to open or delegate a share's folder comes to.
#[must_use]
pub const fn refusal(err: Errno) -> NtStatus {
    match err {
        Errno::PermissionDenied => NtStatus::ACCESS_DENIED,
        _ => NtStatus::BAD_NETWORK_NAME,
    }
}

/// The narrower of the access the front granted and the opener delegated.
#[must_use]
pub const fn narrower(front: TreeAccess, opener: TreeAccess) -> TreeAccess {
    match (front, opener) {
        (TreeAccess::ReadWrite, TreeAccess::ReadWrite) => TreeAccess::ReadWrite,
        _ => TreeAccess::ReadOnly,
    }
}

/// An opener's arguments after its role: the share's id and the file worker
/// the folder is for.
///
/// # Errors
///
/// `STATUS_INVALID_PARAMETER` for arguments no front writes.
pub fn arguments(id: &[u8], recipient: &[u8]) -> Result<(String, ProcId), NtStatus> {
    let id = core::str::from_utf8(id).map_err(|_| NtStatus::INVALID_PARAMETER)?;
    if !tairix_shareconfig::valid_share_id(id) {
        return Err(NtStatus::INVALID_PARAMETER);
    }
    let recipient = ProcId::from_hex(recipient).ok_or(NtStatus::INVALID_PARAMETER)?;
    Ok((String::from(id), recipient))
}

#[cfg(test)]
mod tests {
    use alloc::string::String;
    use alloc::vec;

    use super::{arguments, ceiling, decide, narrower, refusal};
    use crate::shares::Account;
    use tairix_abi::{Errno, ProcId, GRANT_EXTENT_INHERIT};
    use tairix_shareconfig::SharesConfig;
    use tairix_smb::server::TreeAccess;
    use tairix_smb::status::NtStatus;

    const DOCUMENT: &str = "share.photos.name Family Photos\n\
        share.photos.path /Users/alice/Pictures\n\
        share.photos.user.1001 rw\n\
        share.photos.group.100 ro\n";

    fn account(uid: u32, gid: u32) -> Account {
        Account {
            uid,
            gid,
            groups: vec![],
        }
    }

    #[test]
    fn the_opener_decides_by_its_own_account_and_the_document() {
        let config = SharesConfig::parse(DOCUMENT).expect("parses");
        assert_eq!(
            decide(&config, "photos", &account(1001, 1001)),
            Ok((String::from("/Users/alice/Pictures"), TreeAccess::ReadWrite))
        );
        assert_eq!(
            decide(&config, "photos", &account(1002, 100)).map(|(_, access)| access),
            Ok(TreeAccess::ReadOnly)
        );
        assert_eq!(
            decide(&config, "photos", &account(1003, 1003)),
            Err(NtStatus::ACCESS_DENIED),
            "a front asking for an account the share does not reach"
        );
        assert_eq!(
            decide(&config, "docs", &account(1001, 1001)),
            Err(NtStatus::BAD_NETWORK_NAME)
        );
    }

    #[test]
    fn a_read_only_folder_is_delegated_with_no_room_to_change() {
        assert_eq!(ceiling(TreeAccess::ReadOnly), 0);
        assert_eq!(ceiling(TreeAccess::ReadWrite), GRANT_EXTENT_INHERIT);
        assert_eq!(
            narrower(TreeAccess::ReadWrite, TreeAccess::ReadOnly),
            TreeAccess::ReadOnly
        );
        assert_eq!(
            narrower(TreeAccess::ReadOnly, TreeAccess::ReadWrite),
            TreeAccess::ReadOnly
        );
        assert_eq!(refusal(Errno::PermissionDenied), NtStatus::ACCESS_DENIED);
        assert_eq!(refusal(Errno::NotFound), NtStatus::BAD_NETWORK_NAME);
    }

    #[test]
    fn an_openers_arguments_are_read_strictly() {
        let recipient = ProcId::from_raw([0xab; 16]);
        let mut hex = [0u8; 32];
        let hex = recipient.write_hex(&mut hex).as_bytes().to_vec();
        assert_eq!(
            arguments(b"photos", &hex),
            Ok((String::from("photos"), recipient))
        );
        assert_eq!(
            arguments(b"bad id!", &hex),
            Err(NtStatus::INVALID_PARAMETER)
        );
        assert_eq!(
            arguments(b"photos", b"zz"),
            Err(NtStatus::INVALID_PARAMETER)
        );
    }
}
