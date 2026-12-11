//! What the shares document gives an account: the shares it may see listed,
//! a tree connect's answer, and which of its trees a changed document
//! withdraws (`plans/SHARING.md` §4).

use alloc::string::String;
use alloc::vec::Vec;

use tairix_shareconfig::{Access, Share, SharesConfig};
use tairix_smb::server::{ShareListing, TreeAccess};
use tairix_smb::status::NtStatus;

/// The account a session signed in as: what the kernel's verification
/// answered.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Account {
    /// Its uid.
    pub uid: u32,
    /// Its primary group.
    pub gid: u32,
    /// Its supplementary groups.
    pub groups: Vec<u32>,
}

impl Account {
    /// How far the account reaches `share`.
    #[must_use]
    pub fn reach(&self, share: &Share) -> Access {
        share.access(
            self.uid,
            core::iter::once(self.gid).chain(self.groups.iter().copied()),
        )
    }
}

/// A tree connect's answer: the share's folder and how far the account
/// reaches it, or the status refusing it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Grant {
    /// The share's id in the document.
    pub id: String,
    /// The folder shared.
    pub path: String,
    /// How far the account reaches it.
    pub access: TreeAccess,
}

/// The shares `account` may see listed: those it reaches at all, as the
/// document names them.
#[must_use]
pub fn visible(config: &SharesConfig, account: &Account) -> Vec<ShareListing> {
    config
        .shares()
        .iter()
        .filter(|share| account.reach(share) != Access::None)
        .map(|share| ShareListing {
            name: String::from(share.name()),
            remark: String::new(),
        })
        .collect()
}

/// The answer to `account`'s tree connect to the share it named `name`.
///
/// # Errors
///
/// `STATUS_BAD_NETWORK_NAME` for no share of that name, and
/// `STATUS_ACCESS_DENIED` for one the account does not reach.
pub fn grant(config: &SharesConfig, account: &Account, name: &str) -> Result<Grant, NtStatus> {
    let share = config.share_named(name).ok_or(NtStatus::BAD_NETWORK_NAME)?;
    let access = match account.reach(share) {
        Access::None => return Err(NtStatus::ACCESS_DENIED),
        Access::ReadOnly => TreeAccess::ReadOnly,
        Access::ReadWrite => TreeAccess::ReadWrite,
    };
    Ok(Grant {
        id: String::from(share.id()),
        path: String::from(share.path()),
        access,
    })
}

/// Whether a tree granted as `held` must be withdrawn under the document
/// `config`: its share is gone, has moved to another folder, or reaches the
/// account less far than it did. A share reaching further keeps its tree as
/// granted; the wider access is the next connect's.
#[must_use]
pub fn withdrawn(config: &SharesConfig, account: &Account, held: &Grant) -> bool {
    let Some(share) = config.share(&held.id) else {
        return true;
    };
    let narrower = match (held.access, account.reach(share)) {
        (_, Access::None) | (TreeAccess::ReadWrite, Access::ReadOnly) => true,
        (TreeAccess::ReadWrite | TreeAccess::ReadOnly, _) => false,
    };
    narrower || share.path() != held.path
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::{grant, visible, withdrawn, Account, Grant};
    use tairix_shareconfig::SharesConfig;
    use tairix_smb::server::TreeAccess;
    use tairix_smb::status::NtStatus;

    const DOCUMENT: &str = "share.photos.name Family Photos\n\
        share.photos.path /Users/alice/Pictures\n\
        share.photos.user.1001 rw\n\
        share.photos.group.100 ro\n\
        share.docs.name Documents\n\
        share.docs.path /Users/alice/Documents\n\
        share.docs.others none\n\
        share.docs.group.200 rw\n";

    fn config(text: &str) -> SharesConfig {
        SharesConfig::parse(text).expect("parses")
    }

    fn account(uid: u32, gid: u32, groups: &[u32]) -> Account {
        Account {
            uid,
            gid,
            groups: groups.to_vec(),
        }
    }

    #[test]
    fn an_account_sees_the_shares_it_reaches_and_no_others() {
        let shares = config(DOCUMENT);
        let names = |account: &Account| -> vec::Vec<_> {
            visible(&shares, account)
                .into_iter()
                .map(|listing| listing.name)
                .collect()
        };
        assert_eq!(names(&account(1001, 1001, &[])), ["Family Photos"]);
        assert_eq!(
            names(&account(1002, 100, &[200])),
            ["Family Photos", "Documents"]
        );
        assert!(names(&account(1003, 1003, &[])).is_empty());
    }

    #[test]
    fn a_tree_connect_is_granted_as_far_as_the_account_reaches() {
        let shares = config(DOCUMENT);
        assert_eq!(
            grant(&shares, &account(1001, 1001, &[]), "family photos"),
            Ok(Grant {
                id: "photos".into(),
                path: "/Users/alice/Pictures".into(),
                access: TreeAccess::ReadWrite,
            })
        );
        assert_eq!(
            grant(&shares, &account(1002, 100, &[]), "Family Photos").map(|g| g.access),
            Ok(TreeAccess::ReadOnly)
        );
        assert_eq!(
            grant(&shares, &account(1003, 1003, &[]), "Documents"),
            Err(NtStatus::ACCESS_DENIED)
        );
        assert_eq!(
            grant(&shares, &account(1001, 1001, &[]), "Missing"),
            Err(NtStatus::BAD_NETWORK_NAME)
        );
    }

    #[test]
    fn a_changed_document_withdraws_only_the_trees_it_narrows_or_moves() {
        let before = config(DOCUMENT);
        let alice = account(1001, 1001, &[]);
        let held = grant(&before, &alice, "Family Photos").expect("granted");
        assert!(!withdrawn(&before, &alice, &held));
        let narrowed =
            config(&DOCUMENT.replace("share.photos.user.1001 rw", "share.photos.user.1001 ro"));
        assert!(
            withdrawn(&narrowed, &alice, &held),
            "read-write to read-only"
        );
        let moved = config(&DOCUMENT.replace("/Users/alice/Pictures", "/Users/alice/Public"));
        assert!(withdrawn(&moved, &alice, &held), "another folder");
        let removed = config(&DOCUMENT.replace("share.photos.user.1001 rw\n", ""));
        assert!(
            withdrawn(&removed, &alice, &held),
            "no entry left reaches it"
        );
        let renamed = config(&DOCUMENT.replace("Family Photos", "Holiday Photos"));
        assert!(
            !withdrawn(&renamed, &alice, &held),
            "the name is not the tree"
        );
        let reader = account(1002, 100, &[]);
        let read_only = grant(&before, &reader, "Family Photos").expect("granted");
        let widened =
            config(&DOCUMENT.replace("share.photos.group.100 ro", "share.photos.group.100 rw"));
        assert!(
            !withdrawn(&widened, &reader, &read_only),
            "a wider reach waits for the next connect"
        );
        assert!(
            withdrawn(&config(""), &reader, &read_only),
            "the share is gone"
        );
    }
}
