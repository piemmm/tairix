//! The File Sharing pane: the folders this computer shares, each one's access
//! per account, per group and for everyone else, and each account's SMB
//! sign-in.
//!
//! Staged, and applied as one tool at a time: the shares as one `configure`
//! run expecting every value it changes, or one account's sign-in as one
//! `usermod` run. What the pane shows is the shares document with the staged
//! edits applied through the document's own engine, so a change it would
//! refuse is said before it is asked for.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use tairix_abi::users_admin::{AccountStateCode, SmbSignInState};
use tairix_abi::Errno;
use tairix_controls::{
    Button, ButtonContent, Checkbox, ComboBox, ControlRole, ControlState, FieldControl, FieldGroup,
    FieldRow, SecretField, SelectionState,
};
use tairix_shareconfig::{
    valid_share_id, valid_share_name, valid_share_path, Access, Share, ShareKey, SharesConfig,
    MAX_KEY_LEN, MAX_SHARE_ID_LEN,
};
use tairix_useradmin::sign_in_refusal;
use tairix_util::secret::WipedBuf;
use tairix_visible::Shown;

use crate::accounts::{AccountFacts, Roster};

const ADD_CAPTION: &str = "SHARE A FOLDER";
const SIGN_IN_CAPTION: &str = "SMB SIGN-IN";
const THIS_COMPUTER_CAPTION: &str = "THIS COMPUTER";
const FOLDER_LABEL: &str = "Folder";
const OTHERS_LABEL: &str = "Everyone else";
const ADD_ENTRY_LABEL: &str = "Add account or group";
const ADD_ENTRY_PROMPT: &str = "Choose…";
const REMOVE_LABEL: &str = "Remove share";
const KEEP_LABEL: &str = "Keep share";
const ADD_FOLDER_LABEL: &str = "Add folder…";
const SHOW_ACCOUNTS_LABEL: &str = "Show Accounts…";
const REACHED_LABEL: &str = "Reached at";
const PASSWORD_LABEL: &str = "Password";

/// How each access reads in a row's list, most first.
const ACCESS_CHOICES: [(Access, &str); 3] = [
    (Access::ReadWrite, "Read & Write"),
    (Access::ReadOnly, "Read Only"),
    (Access::None, "No Access"),
];

/// Every caption and label the pane draws, for the search index.
pub(crate) const FILE_SHARING_FACTS: &[&str] = &[
    ADD_CAPTION,
    SIGN_IN_CAPTION,
    THIS_COMPUTER_CAPTION,
    FOLDER_LABEL,
    OTHERS_LABEL,
    ADD_ENTRY_LABEL,
    REMOVE_LABEL,
    ADD_FOLDER_LABEL,
    REACHED_LABEL,
];

/// What the window knows of the shares document.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct SharesDoc {
    /// The document as last read, `None` while none has been.
    pub(crate) config: Option<SharesConfig>,
    /// Whether the last reading failed.
    pub(crate) unreadable: bool,
}

/// One staged change to the shares document: `value` for `key` of the share
/// `id`, the empty value clearing it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ShareEdit {
    /// The share's id.
    pub(crate) id: String,
    /// Which of its keys.
    pub(crate) key: ShareKey,
    /// What it is to hold.
    pub(crate) value: String,
}

/// One row of the pane, by what it changes.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum ShareRow {
    /// An access row of the share at this index of the shares shown.
    Access {
        /// The share.
        share: usize,
        /// `others`, `user.<uid>` or `group.<gid>`.
        key: ShareKey,
    },
    /// The list adding an account or a group to a share.
    AddEntry {
        /// The share.
        share: usize,
    },
    /// *Remove share*.
    Remove {
        /// The share.
        share: usize,
    },
    /// *Keep share*, for a share staged for removal: an index of the
    /// document's shares.
    Keep {
        /// The share.
        share: usize,
    },
    /// *Add folder…*.
    AddFolder,
    /// *Show Accounts…*, reading each account's sign-in.
    ShowAccounts,
    /// One account's *Allow SMB sign-in*: an index of the listing.
    SignIn {
        /// The account.
        account: usize,
    },
    /// The password that turns an account's sign-in on now.
    Password {
        /// The account.
        account: usize,
    },
    /// The folder row of the share at this index of the shares shown.
    Folder {
        /// The share.
        share: usize,
    },
    /// A row saying something, changing nothing.
    Statement,
}

impl ShareRow {
    /// Whether the row holds a secret.
    pub(crate) const fn is_secret(self) -> bool {
        matches!(self, Self::Password { .. })
    }
}

/// What the pane is built from besides the account readings.
#[derive(Copy, Clone, Debug)]
pub(crate) struct Held<'a> {
    /// The shares document.
    pub(crate) doc: &'a SharesDoc,
    /// The staged changes to it.
    pub(crate) edits: &'a [ShareEdit],
    /// The staged sign-in change: the account, and whether it is to be on.
    pub(crate) sign_in: Option<(usize, bool)>,
    /// The machine's name, once read.
    pub(crate) machine: Option<&'a str>,
}

/// What the pane is built from.
#[derive(Copy, Clone, Debug)]
pub(crate) struct View<'a> {
    /// The shares document, its staged changes and the machine's name.
    pub(crate) held: Held<'a>,
    /// The account readings: names for the access rows, the listing for the
    /// sign-in rows.
    pub(crate) accounts: &'a AccountFacts,
}

/// The document with `edits` applied through its own engine, or why they do
/// not hold together.
///
/// # Errors
///
/// The engine's refusal, in its words.
pub(crate) fn effective(doc: &SharesConfig, edits: &[ShareEdit]) -> Result<SharesConfig, String> {
    let mut draft = doc.edit();
    for edit in edits {
        draft
            .apply(&edit.id, edit.key, &edit.value)
            .map_err(|err| err.to_string())?;
    }
    draft.commit().map_err(|err| err.to_string())
}

/// Stage `value` for `key` of the share `id`, dropping the edit instead where
/// it would leave the document as it is.
pub(crate) fn stage(
    edits: &mut Vec<ShareEdit>,
    doc: &SharesConfig,
    id: &str,
    key: ShareKey,
    value: &str,
) {
    edits.retain(|edit| edit.id != id || edit.key != key);
    if doc.value(id, key).unwrap_or_default() != value {
        edits.push(ShareEdit {
            id: String::from(id),
            key,
            value: String::from(value),
        });
    }
}

/// The shares the pane shows: the document's with the edits applied, or the
/// document's alone where the edits do not hold together.
fn shown(doc: &SharesConfig, edits: &[ShareEdit]) -> (SharesConfig, Option<String>) {
    match effective(doc, edits) {
        Ok(config) => (config, None),
        Err(refusal) => (doc.clone(), Some(refusal)),
    }
}

/// The document's shares the edits remove whole.
fn removed<'d>(
    doc: &'d SharesConfig,
    shown: &SharesConfig,
) -> impl Iterator<Item = (usize, &'d Share)> + 'd {
    let kept: Vec<String> = shown
        .shares()
        .iter()
        .map(|share| String::from(share.id()))
        .collect();
    doc.shares()
        .iter()
        .enumerate()
        .filter(move |(_, share)| !kept.iter().any(|id| id == share.id()))
}

/// The plates the pane draws, and each row's owner.
pub(crate) fn groups(view: View<'_>) -> (Vec<FieldGroup>, Vec<Vec<ShareRow>>) {
    let mut groups = Vec::new();
    let mut owners = Vec::new();
    if let Some(doc) = &view.held.doc.config {
        let (shown, refusal) = shown(doc, view.held.edits);
        for (index, share) in shown.shares().iter().enumerate() {
            let (group, rows) = share_group(index, share, view.accounts);
            groups.push(group);
            owners.push(rows);
        }
        for (index, share) in removed(doc, &shown) {
            groups.push(FieldGroup::new(
                Shown(share.name()).to_string(),
                alloc::vec![
                    FieldRow::new(
                        FOLDER_LABEL,
                        FieldControl::Reading(String::from(share.path()))
                    ),
                    button(KEEP_LABEL).with_description("Removed once the change is applied."),
                ],
            ));
            owners.push(alloc::vec![
                ShareRow::Statement,
                ShareRow::Keep { share: index }
            ]);
        }
        let mut add = FieldGroup::new(ADD_CAPTION, alloc::vec![button(ADD_FOLDER_LABEL)])
            .with_footnote(
                "A share is a folder inside /Users or /Storage. Each account reaches it no \
                     further than both its access here and the folder's own permissions allow.",
            );
        if let Some(refusal) = refusal {
            add.set_footnote(Some(format!("These changes cannot be applied: {refusal}.")));
        }
        groups.push(add);
        owners.push(alloc::vec![ShareRow::AddFolder]);
    } else {
        let statement = if view.held.doc.unreadable {
            "The shares document could not be read."
        } else {
            "The shares document has not been read yet."
        };
        groups.push(FieldGroup::new(
            ADD_CAPTION,
            alloc::vec![FieldRow::new(
                "",
                FieldControl::Reading(String::from(statement))
            )],
        ));
        owners.push(alloc::vec![ShareRow::Statement]);
    }
    let (sign_in, rows) = sign_in_group(view.accounts, view.held.sign_in);
    groups.push(sign_in);
    owners.push(rows);
    let reached = view.held.machine.map_or_else(
        || String::from("—"),
        |name| format!("smb://{}", Shown(name)),
    );
    groups.push(FieldGroup::new(
        THIS_COMPUTER_CAPTION,
        alloc::vec![FieldRow::new(REACHED_LABEL, FieldControl::Reading(reached))],
    ));
    owners.push(alloc::vec![ShareRow::Statement]);
    (groups, owners)
}

fn button(label: &str) -> FieldRow {
    FieldRow::new(
        "",
        FieldControl::Button(Button::new(
            ButtonContent::Label(String::from(label)),
            ControlRole::Neutral,
        )),
    )
}

fn access_row(label: String, access: Access) -> FieldRow {
    let choices = ACCESS_CHOICES
        .iter()
        .map(|(_, label)| String::from(*label))
        .collect();
    let mut combo = ComboBox::new(choices);
    combo.set_selected(
        ACCESS_CHOICES
            .iter()
            .position(|(held, _)| *held == access)
            .unwrap_or(ACCESS_CHOICES.len() - 1),
    );
    FieldRow::new(label, FieldControl::Combo(combo))
}

/// The access a row's list index names.
pub(crate) fn access_at(index: usize) -> Option<Access> {
    ACCESS_CHOICES.get(index).map(|(access, _)| *access)
}

fn account_name(accounts: &AccountFacts, uid: u32) -> String {
    accounts
        .users
        .as_deref()
        .and_then(|users| users.iter().find(|(id, _)| *id == uid))
        .map_or_else(
            || format!("Account {uid}"),
            |(_, name)| Shown(name).to_string(),
        )
}

fn group_name(accounts: &AccountFacts, gid: u32) -> String {
    accounts
        .groups
        .as_deref()
        .and_then(|groups| groups.iter().find(|(id, _)| *id == gid))
        .map_or_else(
            || format!("Group {gid}"),
            |(_, name)| format!("{} (group)", Shown(name)),
        )
}

/// The accounts and groups a share has no row for yet, each with its key.
pub(crate) fn candidates(share: &Share, accounts: &AccountFacts) -> Vec<(ShareKey, String)> {
    let users = accounts
        .users
        .as_deref()
        .unwrap_or_default()
        .iter()
        .filter(|(uid, _)| {
            *uid >= tairix_users::FIRST_USER_UID
                && !share.users().iter().any(|(held, _)| held == uid)
        });
    let groups = accounts
        .groups
        .as_deref()
        .unwrap_or_default()
        .iter()
        .filter(|(gid, _)| {
            *gid >= tairix_users::FIRST_USER_GID
                && !share.groups().iter().any(|(held, _)| held == gid)
        });
    users
        .map(|(uid, _)| (ShareKey::User(*uid), account_name(accounts, *uid)))
        .chain(groups.map(|(gid, _)| (ShareKey::Group(*gid), group_name(accounts, *gid))))
        .collect()
}

fn share_group(
    index: usize,
    share: &Share,
    accounts: &AccountFacts,
) -> (FieldGroup, Vec<ShareRow>) {
    let mut rows = alloc::vec![FieldRow::new(
        FOLDER_LABEL,
        FieldControl::Reading(String::from(share.path())),
    )];
    let mut owners = alloc::vec![ShareRow::Folder { share: index }];
    for (uid, access) in share.users() {
        rows.push(access_row(account_name(accounts, *uid), *access));
        owners.push(ShareRow::Access {
            share: index,
            key: ShareKey::User(*uid),
        });
    }
    for (gid, access) in share.groups() {
        rows.push(access_row(group_name(accounts, *gid), *access));
        owners.push(ShareRow::Access {
            share: index,
            key: ShareKey::Group(*gid),
        });
    }
    rows.push(access_row(
        String::from(OTHERS_LABEL),
        share.others().unwrap_or(Access::None),
    ));
    owners.push(ShareRow::Access {
        share: index,
        key: ShareKey::Others,
    });
    let offered = candidates(share, accounts);
    if !offered.is_empty() {
        let mut choices = alloc::vec![String::from(ADD_ENTRY_PROMPT)];
        choices.extend(offered.into_iter().map(|(_, label)| label));
        let mut combo = ComboBox::new(choices);
        combo.set_selected(0);
        rows.push(FieldRow::new(ADD_ENTRY_LABEL, FieldControl::Combo(combo)));
        owners.push(ShareRow::AddEntry { share: index });
    }
    rows.push(button(REMOVE_LABEL));
    owners.push(ShareRow::Remove { share: index });
    (
        FieldGroup::new(Shown(share.name()).to_string(), rows),
        owners,
    )
}

/// The accounts that can sign in at all: people, never services.
fn people(accounts: &AccountFacts) -> impl Iterator<Item = (usize, &tairix_useradmin::Account)> {
    let listed = match &accounts.roster {
        Roster::Listed(listing) => listing.accounts.as_slice(),
        _ => &[],
    };
    listed
        .iter()
        .enumerate()
        .filter(|(_, account)| account.state != AccountStateCode::NoLogin)
}

fn sign_in_group(
    accounts: &AccountFacts,
    staged: Option<(usize, bool)>,
) -> (FieldGroup, Vec<ShareRow>) {
    let mut rows = Vec::new();
    let mut owners = Vec::new();
    if !matches!(accounts.roster, Roster::Listed(_)) {
        rows.push(button(SHOW_ACCOUNTS_LABEL).with_description(
            "Each account's SMB sign-in is read with an administrator's password.",
        ));
        owners.push(ShareRow::ShowAccounts);
    }
    for (index, account) in people(accounts) {
        let on = match staged {
            Some((staged, on)) if staged == index => on,
            _ => !matches!(
                account.smb_sign_in,
                SmbSignInState::Off | SmbSignInState::Unavailable
            ),
        };
        let mut row = FieldRow::new(
            Shown(&account.username).to_string(),
            FieldControl::Checkbox(Checkbox::new("", SelectionState::of(on))),
        )
        .with_description(sign_in_state(account.smb_sign_in));
        if account.smb_sign_in == SmbSignInState::Unavailable {
            row = row.with_state(ControlState::idle().with_enabled(false));
        }
        rows.push(row);
        owners.push(ShareRow::SignIn { account: index });
        if staged == Some((index, true)) && account.smb_sign_in == SmbSignInState::Off {
            rows.push(
                FieldRow::new(
                    PASSWORD_LABEL,
                    FieldControl::Secret(SecretField::new(tairix_users::MAX_PASSWORD_LEN)),
                )
                .with_description(
                    "Typed, it turns sign-in on now; left empty, sign-in turns on at the \
                         account's next sign-in.",
                ),
            );
            owners.push(ShareRow::Password { account: index });
        }
    }
    let group = FieldGroup::new(SIGN_IN_CAPTION, rows).with_footnote(
        "An account signs in to this computer's shares with its own password, kept for it \
         only while sign-in is on, and only on an encrypted system disk.",
    );
    (group, owners)
}

fn sign_in_state(state: SmbSignInState) -> &'static str {
    match state {
        SmbSignInState::Off => "Off",
        SmbSignInState::Waiting => "On, waiting for the account's next sign-in",
        SmbSignInState::Ready => "On",
        SmbSignInState::Unavailable => sign_in_refusal(tairix_abi::Errno::NotSupported),
    }
}

/// What applying the staged changes runs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Applying {
    /// `configure` with these words.
    Configure(Vec<String>),
    /// `usermod` with these words, turning one account's sign-in on or off.
    SignIn(Vec<String>),
}

/// What applying the staged changes runs, `None` for nothing staged.
///
/// # Errors
///
/// Why the staged changes cannot be applied as they stand.
pub(crate) fn applying(view: View<'_>) -> Result<Option<Applying>, &'static str> {
    let Held {
        doc,
        edits,
        sign_in,
        ..
    } = view.held;
    match (edits.is_empty(), sign_in) {
        (true, None) => Ok(None),
        (false, Some(_)) => Err("Apply the shares and an account's sign-in separately."),
        (false, None) => {
            let doc = doc
                .config
                .as_ref()
                .ok_or("The shares document has not been read.")?;
            effective(doc, edits).map_err(|_| "These changes cannot be applied as they stand.")?;
            let mut buf = [0u8; MAX_KEY_LEN];
            let expected = edits.iter().map(|edit| {
                let held = doc.value(&edit.id, edit.key).unwrap_or_default();
                format!(
                    "--expect={}={held}",
                    edit.key.setting_name(&edit.id, &mut buf)
                )
            });
            let mut words: Vec<String> = expected.collect();
            words.push(String::from("--"));
            for edit in edits {
                words.push(String::from(edit.key.setting_name(&edit.id, &mut buf)));
                words.push(edit.value.clone());
            }
            Ok(Some(Applying::Configure(words)))
        }
        (true, Some((account, on))) => {
            let Roster::Listed(listing) = &view.accounts.roster else {
                return Err("The accounts have not been read.");
            };
            let account = listing
                .accounts
                .get(account)
                .ok_or("The account is no longer listed.")?;
            Ok(Some(Applying::SignIn(alloc::vec![
                String::from("--smb-sign-in"),
                String::from(if on { "on" } else { "off" }),
                String::from("--"),
                account.username.clone(),
            ])))
        }
    }
}

/// The password typed to turn an account's sign-in on now, read once out of
/// its masked entry: offered to the elevation broker off the window's thread,
/// once `usermod` has turned the account's sign-in on.
pub struct VerifyJob {
    account: usize,
    username: String,
    secret: WipedBuf,
}

impl VerifyJob {
    /// The account's name.
    #[must_use]
    pub fn username(&self) -> &str {
        &self.username
    }

    /// The password, borrowed from the buffer that erases it.
    #[must_use]
    pub fn password(&self) -> &str {
        core::str::from_utf8(&self.secret).unwrap_or_default()
    }

    /// What the broker answered, the password erased first.
    pub fn answered(&mut self, verification: Verification) -> Verified {
        self.secret.wipe();
        Verified {
            account: self.account,
            verification,
        }
    }
}

/// What the broker answered a password offered for an account's sign-in.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Verification {
    /// The password is the account's, so its hash is kept.
    Verified,
    /// The account is cooling down after refused attempts; nothing was
    /// checked.
    Cooling,
    /// Refused: a wrong password is [`Errno::PermissionDenied`].
    Refused(Errno),
}

/// What verifying an account's password came to.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Verified {
    pub(crate) account: usize,
    pub(crate) verification: Verification,
}

/// The job verifying `secret` as account `account`'s password, named
/// `username`.
///
/// # Errors
///
/// Why the password cannot be held.
pub(crate) fn verify_job(
    account: usize,
    username: &str,
    secret: &str,
) -> Result<VerifyJob, &'static str> {
    const UNHELD: &str = "The password could not be held.";
    let mut held = WipedBuf::with_capacity(secret.len()).map_err(|_| UNHELD)?;
    held.extend_zeroed(secret.len())
        .ok_or(UNHELD)?
        .copy_from_slice(secret.as_bytes());
    Ok(VerifyJob {
        account,
        username: String::from(username),
        secret: held,
    })
}

/// Where an account's sign-in stands once a run turning it `on` or off went
/// in.
pub(crate) const fn sign_in_applied(on: bool) -> SmbSignInState {
    if on {
        SmbSignInState::Waiting
    } else {
        SmbSignInState::Off
    }
}

/// What the File Sharing pane says of a password the broker did not verify.
pub(crate) const fn verification_refusal(verification: Verification) -> Option<&'static str> {
    match verification {
        Verification::Verified => None,
        Verification::Cooling => Some(
            "Sign-in is on, waiting for the account's next sign-in: the account is cooling \
             down after refused attempts, so the password was not checked.",
        ),
        Verification::Refused(Errno::PermissionDenied) => Some(
            "Sign-in is on, waiting for the account's next sign-in: the password typed is \
             not the account's.",
        ),
        Verification::Refused(_) => Some(
            "Sign-in is on, waiting for the account's next sign-in: the password could not \
             be checked.",
        ),
    }
}

/// The share a new folder at `path` is shared as: an id and a name no share
/// in `shown` holds, both drawn from the folder's own name.
///
/// # Errors
///
/// Why the folder cannot be shared.
pub(crate) fn new_share(
    shown: &SharesConfig,
    path: &str,
) -> Result<(String, String), &'static str> {
    if !valid_share_path(path) {
        return Err("A shared folder must be inside /Users or /Storage.");
    }
    let leaf = path.rsplit('/').next().unwrap_or_default();
    let stem: String = leaf
        .chars()
        .filter_map(|c| {
            let c = c.to_ascii_lowercase();
            (c.is_ascii_lowercase() || c.is_ascii_digit()).then_some(c)
        })
        .take(MAX_SHARE_ID_LEN - 3)
        .collect();
    let stem = if stem.is_empty() {
        String::from("share")
    } else {
        stem
    };
    let id = (1..100)
        .map(|n| {
            if n == 1 {
                stem.clone()
            } else {
                format!("{stem}-{n}")
            }
        })
        .find(|id| valid_share_id(id) && shown.share(id).is_none())
        .ok_or("Too many shares are named alike.")?;
    let base: String = leaf.chars().filter(|c| !c.is_control()).collect();
    let base = if valid_share_name(&base) {
        base
    } else {
        String::from("Share")
    };
    let name = (1..100)
        .map(|n| {
            if n == 1 {
                base.clone()
            } else {
                format!("{base} {n}")
            }
        })
        .find(|name| valid_share_name(name) && shown.share_named(name).is_none())
        .ok_or("Too many shares are named alike.")?;
    Ok((id, name))
}

/// The shares shown, for a staging operation that must name what the reader
/// sees.
pub(crate) fn shown_config(doc: &SharesConfig, edits: &[ShareEdit]) -> SharesConfig {
    shown(doc, edits).0
}

#[cfg(test)]
#[path = "fileshare_tests.rs"]
mod tests;
