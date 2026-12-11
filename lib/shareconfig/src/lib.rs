//! The shares document engine (`plans/SHARING.md` §4).
//!
//! TAIRiX keeps the folders it shares over SMB in one text document,
//! `shares.conf`, in two layers ([`LAYERS`]): the image's own default,
//! read-only on the `/System` volume, and the administrator's at
//! [`CONFIG_PATH`], which replaces the default whole once it exists. This
//! crate is the **single definition** of that document: its grammar, each
//! key's value, the bounded fail-closed parser, the canonical render, and the
//! rule that decides how far an account reaches a share. The settings service
//! writes the administrator's layer through it, and `smbd` and Settings read
//! the document through it, so producer and consumers can never diverge.
//!
//! # Grammar
//!
//! A `#` begins a comment that runs to the end of the line; blank lines carry
//! nothing. Every other line is one setting, a key, whitespace and its value:
//!
//! ```text
//! share.<id>.name          Family Photos
//! share.<id>.path          /Users/alice/Pictures
//! share.<id>.user.<uid>    rw | ro | none
//! share.<id>.group.<gid>   rw | ro | none
//! share.<id>.others        rw | ro | none
//! ```
//!
//! A share is keyed by a short `<id>` ([`valid_share_id`]), so its name, which
//! may hold spaces, is a value. Each share declares a name and a path. Names
//! are unique ignoring case as an SMB server compares them
//! ([`valid_share_name`]); paths lie beneath `/Users` or `/Storage`
//! ([`valid_share_path`]). A name or path value holding `%` or `#`, or
//! beginning or ending in white space, writes those characters as `%XX`
//! escapes of their UTF-8, so every name and folder can be stored and the
//! document still reads back exactly.
//!
//! # Security
//!
//! The text is untrusted input to every consumer: the parser is bounded
//! ([`MAX_CONFIG_LEN`], [`MAX_SHARES`]) and fails closed ([`ConfigError`]) on
//! anything it does not fully understand. The engine performs no I/O and holds
//! no authority: who may change the document is the settings service's gate,
//! and every file operation `smbd` makes is still its account's, so the
//! document can narrow what an account reaches, never widen it.

#![no_std]
#![deny(missing_docs)]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

use tairix_abi::driver_store::SystemConfigFile;
use tairix_abi::FS_PATH_MAX;
use tairix_unicode::eq_ignoring_case_bmp;
use tairix_util::conf::{setting_line, Located, ValueShape};

/// The administrator's layer of the document.
pub const CONFIG_PATH: &str = SystemConfigFile::Sharing.path();

/// Where a reader takes the document from, first to last
/// ([`SystemConfigFile::layers`]).
pub const LAYERS: [&str; 2] = SystemConfigFile::Sharing.layers();

/// Maximum length, in bytes, of a store text [`SharesConfig::parse`] will
/// consider: the document's own bound. A larger input is refused outright.
pub const MAX_CONFIG_LEN: usize = SystemConfigFile::Sharing.max_len();

/// Most shares one document may declare. A validation bound, not a capacity:
/// a folder each account may reach is a group's entry on one share, not a
/// share of its own.
pub const MAX_SHARES: usize = 64;

/// Longest share id, in bytes.
pub const MAX_SHARE_ID_LEN: usize = 16;

/// Longest share name, in UTF-16 units: the bound an SMB client's share
/// enumeration holds a name to.
pub const MAX_SHARE_NAME_UNITS: usize = 80;

/// The key prefix every setting of this document starts with.
const PREFIX: &str = "share.";

/// The widest key after `share.<id>.`.
const FIELD_MAX: usize = "group.4294967295".len();

/// The longest setting name, `share.<id>.<key>`.
pub const MAX_KEY_LEN: usize = PREFIX.len() + MAX_SHARE_ID_LEN + 1 + FIELD_MAX;

/// The folders a share may lie beneath, each at least one level down.
const SHARED_ROOTS: [&str; 2] = ["/Users/", "/Storage/"];

/// Characters a share name may not hold: the ones an SMB path separates or
/// wildcards with, and the ones Windows refuses in a share name.
const FORBIDDEN_IN_NAME: [char; 9] = ['\\', '/', ':', '*', '?', '"', '<', '>', '|'];

// A settings change can name every key a share carries, and carry any
// document this engine accepts.
const _: () = {
    assert!(MAX_CONFIG_LEN <= tairix_abi::settings_ipc::DOCUMENT_MAX);
    assert!(MAX_KEY_LEN <= tairix_abi::settings_ipc::NAME_MAX);
};

/// Why a document, a key or a value was refused.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ConfigError {
    /// The text exceeds [`MAX_CONFIG_LEN`].
    TooLong,
    /// A key outside the grammar.
    UnknownKey,
    /// A share id outside [`valid_share_id`].
    InvalidShareId,
    /// A value its key does not accept.
    InvalidValue,
    /// One share's key set twice.
    DuplicateKey,
    /// More than [`MAX_SHARES`] shares.
    TooManyShares,
    /// A share without both a name and a path.
    IncompleteShare,
    /// Two shares whose names differ only in case.
    DuplicateName,
}

impl ConfigError {
    /// Short, stable cause for an audit record or a refusal.
    #[must_use]
    pub const fn cause(self) -> &'static str {
        match self {
            Self::TooLong => "too_long",
            Self::UnknownKey => "unknown_key",
            Self::InvalidShareId => "invalid_share_id",
            Self::InvalidValue => "invalid_value",
            Self::DuplicateKey => "duplicate_key",
            Self::TooManyShares => "too_many_shares",
            Self::IncompleteShare => "incomplete_share",
            Self::DuplicateName => "duplicate_name",
        }
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TooLong => "the shares document exceeds the maximum length",
            Self::UnknownKey => "the shares document holds an unknown key",
            Self::InvalidShareId => "the shares document holds an invalid share id",
            Self::InvalidValue => "the shares document holds a value its key does not accept",
            Self::DuplicateKey => "the shares document sets one key twice",
            Self::TooManyShares => "the shares document declares too many shares",
            Self::IncompleteShare => "a share lacks a name or a folder",
            Self::DuplicateName => "two shares have one name",
        })
    }
}

/// A refused document, and the line that raised the refusal.
pub type ParseError = Located<ConfigError>;

/// How far an account reaches a share. Ordered from least to most, so the most
/// permissive of several is their maximum.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum Access {
    /// No access.
    None,
    /// Read only.
    ReadOnly,
    /// Read and write.
    ReadWrite,
}

impl Access {
    /// Every access, least first.
    pub const ALL: [Self; 3] = [Self::None, Self::ReadOnly, Self::ReadWrite];

    /// The document's spelling.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::ReadOnly => "ro",
            Self::ReadWrite => "rw",
        }
    }

    /// The access a spelling names, or `None` for any other.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|access| access.name() == name)
    }
}

/// The spellings an access key accepts.
const ACCESS_NAMES: [&str; 3] = [
    Access::None.name(),
    Access::ReadOnly.name(),
    Access::ReadWrite.name(),
];

/// One key of a share: what follows `share.<id>.`.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum ShareKey {
    /// `name`: the name clients reach the share by.
    Name,
    /// `path`: the folder shared.
    Path,
    /// `user.<uid>`: one account's access.
    User(u32),
    /// `group.<gid>`: one group's access.
    Group(u32),
    /// `others`: everyone else's access.
    Others,
}

impl ShareKey {
    /// What the key sets, without the share or the account it names.
    #[must_use]
    pub const fn kind(self) -> &'static str {
        match self {
            Self::Name => "name",
            Self::Path => "path",
            Self::User(_) => "user",
            Self::Group(_) => "group",
            Self::Others => "others",
        }
    }

    /// What the key accepts.
    #[must_use]
    pub const fn shape(self) -> ValueShape {
        match self {
            Self::Name => ValueShape::Free(
                "a short name holding none of \\ / : * ? \" < > | and not ending in $",
            ),
            Self::Path => ValueShape::Free("a folder beneath /Users or /Storage"),
            Self::User(_) | Self::Group(_) | Self::Others => ValueShape::Closed(&ACCESS_NAMES),
        }
    }

    /// The setting name `share.<id>.<key>` for the share `id`, written into
    /// `buf`.
    pub fn setting_name<'b>(self, id: &str, buf: &'b mut [u8; MAX_KEY_LEN]) -> &'b str {
        let mut field = [0u8; FIELD_MAX];
        let field = self.spell(&mut field);
        let parts = [PREFIX, id, ".", field];
        let mut len = 0;
        for part in parts {
            let Some(slot) = buf.get_mut(len..len + part.len()) else {
                return "";
            };
            slot.copy_from_slice(part.as_bytes());
            len += part.len();
        }
        core::str::from_utf8(&buf[..len]).unwrap_or_default()
    }

    /// The key's spelling after `share.<id>.`, written into `buf`.
    fn spell(self, buf: &mut [u8; FIELD_MAX]) -> &str {
        let (head, id) = match self {
            Self::Name => return "name",
            Self::Path => return "path",
            Self::Others => return "others",
            Self::User(uid) => ("user.", uid),
            Self::Group(gid) => ("group.", gid),
        };
        let digits = tairix_digits::decimal::significant(u64::from(id));
        let len = head.len() + digits;
        buf[..head.len()].copy_from_slice(head.as_bytes());
        tairix_digits::decimal::fill(&mut buf[head.len()..len], u64::from(id));
        core::str::from_utf8(&buf[..len]).unwrap_or_default()
    }

    /// The key `field` spells, or `None` for one outside the grammar.
    fn from_field(field: &str) -> Option<Self> {
        let id = |digits: &str| {
            tairix_digits::decimal::parse_canonical(digits.as_bytes())
                .and_then(|id| u32::try_from(id).ok())
        };
        match field {
            "name" => Some(Self::Name),
            "path" => Some(Self::Path),
            "others" => Some(Self::Others),
            _ => {
                if let Some(uid) = field.strip_prefix("user.") {
                    return id(uid).map(Self::User);
                }
                field.strip_prefix("group.").and_then(id).map(Self::Group)
            }
        }
    }
}

/// Whether `id` may key a share: 1 to [`MAX_SHARE_ID_LEN`] bytes of lowercase
/// ASCII letters, digits and `-`, starting with a letter or a digit.
#[must_use]
pub fn valid_share_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= MAX_SHARE_ID_LEN
        && bytes[0] != b'-'
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

/// Whether `name` may name a share: 1 to [`MAX_SHARE_NAME_UNITS`] UTF-16
/// units, no control character, none of `\ / : * ? " < > |`, and not ending
/// in `$`, which marks the server's own shares.
#[must_use]
pub fn valid_share_name(name: &str) -> bool {
    let units = name.encode_utf16().count();
    (1..=MAX_SHARE_NAME_UNITS).contains(&units)
        && !name.ends_with('$')
        && name
            .chars()
            .all(|c| !c.is_control() && !FORBIDDEN_IN_NAME.contains(&c))
}

/// Whether `path` may be shared: absolute, at most [`FS_PATH_MAX`] bytes, with
/// no empty, `.` or `..` component and no control character, and at least one
/// level beneath `/Users` or `/Storage` — never `/System`, and never the
/// catalog of volumes itself.
#[must_use]
pub fn valid_share_path(path: &str) -> bool {
    path.len() <= FS_PATH_MAX
        && !path.chars().any(char::is_control)
        && SHARED_ROOTS.iter().any(|root| {
            path.strip_prefix(root).is_some_and(|below| {
                below
                    .split('/')
                    .all(|component| !matches!(component, "" | "." | ".."))
            })
        })
}

/// Split a `share.<id>.<key>` setting name into its share id and its key.
///
/// # Errors
///
/// [`ConfigError::UnknownKey`] for a name outside the grammar and
/// [`ConfigError::InvalidShareId`] for an id outside [`valid_share_id`].
pub fn resolve_name(name: &str) -> Result<(&str, ShareKey), ConfigError> {
    let rest = name.strip_prefix(PREFIX).ok_or(ConfigError::UnknownKey)?;
    let (id, field) = rest.split_once('.').ok_or(ConfigError::UnknownKey)?;
    if !valid_share_id(id) {
        return Err(ConfigError::InvalidShareId);
    }
    let key = ShareKey::from_field(field).ok_or(ConfigError::UnknownKey)?;
    Ok((id, key))
}

/// One shared folder.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Share {
    id: String,
    name: Option<String>,
    path: Option<String>,
    /// Ordered by uid.
    users: Vec<(u32, Access)>,
    /// Ordered by gid.
    groups: Vec<(u32, Access)>,
    others: Option<Access>,
}

impl Share {
    /// The id the document keys it by.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The name clients reach it by.
    #[must_use]
    pub fn name(&self) -> &str {
        self.name.as_deref().unwrap_or_default()
    }

    /// The folder shared.
    #[must_use]
    pub fn path(&self) -> &str {
        self.path.as_deref().unwrap_or_default()
    }

    /// Each account's own entry, by uid.
    #[must_use]
    pub fn users(&self) -> &[(u32, Access)] {
        &self.users
    }

    /// Each group's entry, by gid.
    #[must_use]
    pub fn groups(&self) -> &[(u32, Access)] {
        &self.groups
    }

    /// Everyone else's access, where the document states it.
    #[must_use]
    pub const fn others(&self) -> Option<Access> {
        self.others
    }

    /// How far the account `uid`, a member of `gids`, reaches this share: its
    /// own entry, else the most permissive entry among its groups, else
    /// everyone else's, else none.
    #[must_use]
    pub fn access(&self, uid: u32, gids: impl IntoIterator<Item = u32>) -> Access {
        if let Some(access) = entry(&self.users, uid) {
            return access;
        }
        gids.into_iter()
            .filter_map(|gid| entry(&self.groups, gid))
            .max()
            .or(self.others)
            .unwrap_or(Access::None)
    }

    /// Every setting the share holds, in the order the document writes them,
    /// each value unescaped.
    pub fn settings(&self) -> impl Iterator<Item = (ShareKey, String)> + '_ {
        self.keys()
            .filter_map(|key| self.value(key).map(|value| (key, value)))
    }

    /// The value the document holds for `key`, as it spells it unescaped.
    #[must_use]
    pub fn value(&self, key: ShareKey) -> Option<String> {
        let access = |access: Option<Access>| access.map(|access| String::from(access.name()));
        match key {
            ShareKey::Name => self.name.clone(),
            ShareKey::Path => self.path.clone(),
            ShareKey::User(uid) => access(entry(&self.users, uid)),
            ShareKey::Group(gid) => access(entry(&self.groups, gid)),
            ShareKey::Others => access(self.others),
        }
    }

    fn set(&mut self, key: ShareKey, value: &str) -> Result<(), ConfigError> {
        let access = || Access::from_name(value).ok_or(ConfigError::InvalidValue);
        match key {
            ShareKey::Name if valid_share_name(value) => self.name = Some(String::from(value)),
            ShareKey::Path if valid_share_path(value) => self.path = Some(String::from(value)),
            ShareKey::Name | ShareKey::Path => return Err(ConfigError::InvalidValue),
            ShareKey::User(uid) => put(&mut self.users, uid, access()?),
            ShareKey::Group(gid) => put(&mut self.groups, gid, access()?),
            ShareKey::Others => self.others = Some(access()?),
        }
        Ok(())
    }

    fn clear(&mut self, key: ShareKey) {
        match key {
            ShareKey::Name => self.name = None,
            ShareKey::Path => self.path = None,
            ShareKey::User(uid) => self.users.retain(|&(held, _)| held != uid),
            ShareKey::Group(gid) => self.groups.retain(|&(held, _)| held != gid),
            ShareKey::Others => self.others = None,
        }
    }

    fn holds(&self, key: ShareKey) -> bool {
        match key {
            ShareKey::Name => self.name.is_some(),
            ShareKey::Path => self.path.is_some(),
            ShareKey::User(uid) => entry(&self.users, uid).is_some(),
            ShareKey::Group(gid) => entry(&self.groups, gid).is_some(),
            ShareKey::Others => self.others.is_some(),
        }
    }

    fn declares_nothing(&self) -> bool {
        self.name.is_none()
            && self.path.is_none()
            && self.users.is_empty()
            && self.groups.is_empty()
            && self.others.is_none()
    }

    /// Every key the share sets, in render order.
    fn keys(&self) -> impl Iterator<Item = ShareKey> + '_ {
        let name = self.name.as_ref().map(|_| ShareKey::Name);
        let path = self.path.as_ref().map(|_| ShareKey::Path);
        let others = self.others.map(|_| ShareKey::Others);
        name.into_iter()
            .chain(path)
            .chain(self.users.iter().map(|&(uid, _)| ShareKey::User(uid)))
            .chain(self.groups.iter().map(|&(gid, _)| ShareKey::Group(gid)))
            .chain(others)
    }
}

/// The access `entries` holds for `id`.
fn entry(entries: &[(u32, Access)], id: u32) -> Option<Access> {
    entries
        .binary_search_by_key(&id, |&(held, _)| held)
        .ok()
        .map(|at| entries[at].1)
}

/// Set `id`'s access in `entries`, kept ordered.
fn put(entries: &mut Vec<(u32, Access)>, id: u32, access: Access) {
    match entries.binary_search_by_key(&id, |&(held, _)| held) {
        Ok(at) => entries[at].1 = access,
        Err(at) => entries.insert(at, (id, access)),
    }
}

/// A parsed shares document: its shares in the order it declares them.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SharesConfig {
    shares: Vec<Share>,
}

impl SharesConfig {
    /// Parse and validate a whole store text.
    ///
    /// # Errors
    ///
    /// The first defect, at the 1-based line that raised it; a refusal of the
    /// whole document (an over-long text, two shares with one name, a share
    /// lacking a name or folder) carries no line.
    pub fn parse(text: &str) -> Result<Self, ParseError> {
        if text.len() > MAX_CONFIG_LEN {
            return Err(Located::whole(ConfigError::TooLong));
        }
        let mut config = Self::default();
        for (index, line) in text.lines().enumerate() {
            let Some(setting) = setting_line(line) else {
                continue;
            };
            let refused = |kind| Located::at(index + 1, kind);
            let (id, key) = resolve_name(setting.key).map_err(refused)?;
            let value = setting.value.ok_or(refused(ConfigError::InvalidValue))?;
            let at = config.index_or_declare(id).map_err(refused)?;
            let share = &mut config.shares[at];
            if share.holds(key) {
                return Err(refused(ConfigError::DuplicateKey));
            }
            let value = unescape(key, value).ok_or(refused(ConfigError::InvalidValue))?;
            share.set(key, &value).map_err(refused)?;
        }
        config.validate().map_err(Located::whole)?;
        Ok(config)
    }

    /// The shares, in declaration order.
    #[must_use]
    pub fn shares(&self) -> &[Share] {
        &self.shares
    }

    /// The share keyed `id`.
    #[must_use]
    pub fn share(&self, id: &str) -> Option<&Share> {
        self.shares.iter().find(|share| share.id == id)
    }

    /// The share clients name `name`, matched ignoring case as an SMB server
    /// matches it.
    #[must_use]
    pub fn share_named(&self, name: &str) -> Option<&Share> {
        self.shares
            .iter()
            .find(|share| eq_ignoring_case_bmp(share.name(), name))
    }

    /// The value the document holds for `id`'s `key`, unescaped.
    #[must_use]
    pub fn value(&self, id: &str, key: ShareKey) -> Option<String> {
        self.share(id).and_then(|share| share.value(key))
    }

    /// Begin a change to this document. Edits accumulate on the returned
    /// draft and take effect only when it commits, so a refused change leaves
    /// this document as it was.
    #[must_use]
    pub fn edit(&self) -> SharesDraft {
        SharesDraft {
            config: self.clone(),
        }
    }

    /// The canonical store text: a header comment, then each share's keys in
    /// declaration order, so a render/parse round trip is exact.
    #[must_use]
    pub fn render(&self) -> String {
        let mut out = String::from(
            "# TAIRiX shares: the folders this computer shares over SMB.\n\
             # Written by the settings service. One `share.<id>.<key> value`\n\
             # setting per line.\n",
        );
        for share in &self.shares {
            for key in share.keys() {
                let mut name = [0u8; MAX_KEY_LEN];
                out.push_str(key.setting_name(&share.id, &mut name));
                out.push(' ');
                match key {
                    ShareKey::Name => escape_into(&mut out, share.name()),
                    ShareKey::Path => escape_into(&mut out, share.path()),
                    _ => out.push_str(&share.value(key).unwrap_or_default()),
                }
                out.push('\n');
            }
        }
        out
    }

    fn index_or_declare(&mut self, id: &str) -> Result<usize, ConfigError> {
        if let Some(at) = self.shares.iter().position(|share| share.id == id) {
            return Ok(at);
        }
        if !valid_share_id(id) {
            return Err(ConfigError::InvalidShareId);
        }
        if self.shares.len() >= MAX_SHARES {
            return Err(ConfigError::TooManyShares);
        }
        self.shares.push(Share {
            id: String::from(id),
            ..Share::default()
        });
        Ok(self.shares.len() - 1)
    }

    fn validate(&self) -> Result<(), ConfigError> {
        if self
            .shares
            .iter()
            .any(|share| share.name.is_none() || share.path.is_none())
        {
            return Err(ConfigError::IncompleteShare);
        }
        for (at, share) in self.shares.iter().enumerate() {
            if self.shares[at + 1..]
                .iter()
                .any(|other| eq_ignoring_case_bmp(other.name(), share.name()))
            {
                return Err(ConfigError::DuplicateName);
            }
        }
        Ok(())
    }
}

/// A pending change to a [`SharesConfig`], applied as one document: renaming
/// a share and moving its folder, or adding a share's name and path, are
/// checked together at [`commit`](Self::commit).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SharesDraft {
    config: SharesConfig,
}

impl SharesDraft {
    /// Set `id`'s `key` to `value`, declaring the share when this is its
    /// first key.
    ///
    /// # Errors
    ///
    /// [`ConfigError::InvalidShareId`], [`ConfigError::TooManyShares`], or
    /// [`ConfigError::InvalidValue`] for a value the key refuses. The draft is
    /// unchanged on error.
    pub fn set(&mut self, id: &str, key: ShareKey, value: &str) -> Result<(), ConfigError> {
        let declared = self.config.shares.len();
        let at = self.config.index_or_declare(id)?;
        let set = self.config.shares[at].set(key, value);
        if set.is_err() && self.config.shares.len() > declared {
            self.config.shares.pop();
        }
        set
    }

    /// Apply one edit as a command line or a settings change spells it: the
    /// empty value clears the key, which no key accepts as a value.
    ///
    /// # Errors
    ///
    /// As [`set`](Self::set); clearing cannot fail.
    pub fn apply(&mut self, id: &str, key: ShareKey, value: &str) -> Result<(), ConfigError> {
        if value.is_empty() {
            self.unset(id, key);
            return Ok(());
        }
        self.set(id, key, value)
    }

    /// Clear `id`'s `key`. A share left declaring nothing is dropped at
    /// [`commit`](Self::commit).
    pub fn unset(&mut self, id: &str, key: ShareKey) {
        if let Some(share) = self.config.shares.iter_mut().find(|share| share.id == id) {
            share.clear(key);
        }
    }

    /// Check the edited document whole and yield it.
    ///
    /// # Errors
    ///
    /// [`ConfigError::IncompleteShare`] or [`ConfigError::DuplicateName`] for a
    /// document that does not hold together, and [`ConfigError::TooLong`] when
    /// its text would exceed [`MAX_CONFIG_LEN`].
    pub fn commit(mut self) -> Result<SharesConfig, ConfigError> {
        self.config.shares.retain(|share| !share.declares_nothing());
        self.config.validate()?;
        if self.config.render().len() > MAX_CONFIG_LEN {
            return Err(ConfigError::TooLong);
        }
        Ok(self.config)
    }
}

/// Whether `c`, at the start or end of a value, is written as an escape.
fn escaped(c: char, edge: bool) -> bool {
    matches!(c, '%' | '#') || (edge && c.is_whitespace())
}

/// Append `value` to `out`, escaping what the line grammar would otherwise
/// cut or trim.
fn escape_into(out: &mut String, value: &str) {
    let last = value.chars().count().saturating_sub(1);
    for (at, c) in value.chars().enumerate() {
        if escaped(c, at == 0 || at == last) {
            let mut utf8 = [0u8; 4];
            for byte in c.encode_utf8(&mut utf8).bytes() {
                out.push('%');
                for digit in tairix_digits::hex::upper_digits(byte) {
                    out.push(char::from(digit));
                }
            }
        } else {
            out.push(c);
        }
    }
}

/// The value `raw` spells for `key`, or `None` for an escape that does not
/// decode, or that is not the one spelling [`escape_into`] writes.
fn unescape(key: ShareKey, raw: &str) -> Option<String> {
    if !matches!(key, ShareKey::Name | ShareKey::Path) {
        return Some(String::from(raw));
    }
    let mut bytes = Vec::with_capacity(raw.len());
    let mut rest = raw.as_bytes();
    while let Some((&byte, after)) = rest.split_first() {
        if byte == b'%' {
            let (hex, after) = (after.get(..2)?, after.get(2..)?);
            let hi = char::from(hex[0]).to_digit(16)?;
            let lo = char::from(hex[1]).to_digit(16)?;
            bytes.push(u8::try_from(hi * 16 + lo).ok()?);
            rest = after;
        } else {
            bytes.push(byte);
            rest = after;
        }
    }
    let value = String::from_utf8(bytes).ok()?;
    let mut canonical = String::new();
    escape_into(&mut canonical, &value);
    (canonical == raw).then_some(value)
}

#[cfg(test)]
#[path = "lib_tests.rs"]
mod tests;
