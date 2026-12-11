//! The account a share command signs in with: the user and domain as a user
//! writes them, and the credentials file a command reads one from instead of a
//! prompt.
//!
//! A credentials file holds lines of `key=value` naming the `username`, its
//! `domain` and its `password`, as `mount.cifs` documents them: keys in any
//! case, spaces and tabs around a key or a name not part of it, blank lines
//! and lines beginning `#` skipped. A password is taken as written after the
//! space that follows `=`, and one ending in a space or tab is refused rather
//! than cut or kept on a guess. A key named twice, an unknown key, a username
//! holding a password or a line that is no `key=value` refuses the whole file,
//! naming the line and never its text. Only a regular file of the caller's
//! own whose mode lets no one else read or write it, and which no
//! access-control list opens, is read at all ([`admissible`]): a password
//! kept where others can reach it is refused rather than offered to a server.
//!
//! [`sign_in`] is the one sequence every share command settles its sign-in
//! by, over a [`SignInSeam`], and [`SignInError`] the one wording of why one
//! could not be.

use alloc::format;
use alloc::string::String;
use core::fmt;

use tairix_abi::account::MAX_PASSWORD_LEN;
use tairix_abi::fs::{FileKind, FileStat};
use tairix_abi::netshare_ipc::{is_account_name, Credentials};
use tairix_abi::secret::Secret;
use tairix_abi::Errno;
use tairix_util::getopt::Refusal;
use tairix_util::quote::quote_if_needed;
use tairix_util::secret::{SecretRefusal, WipedBuf};

/// The longest credentials file read, in bytes.
pub const CREDENTIALS_FILE_MAX: usize = 4096;

/// The permission bits of a credentials file that let anyone but its owner
/// read or write it.
const SHARED_BITS: u32 = 0o077;

/// Why a credentials file could not be had.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum CredentialsFileError {
    /// The kernel would not attest the caller, so whether the file is theirs
    /// could not be told.
    Unattested(Errno),
    /// The kernel refused to open or read it.
    Io(Errno),
    /// It is not one a password may be read from.
    Refused(CredentialsError),
}

impl fmt::Display for CredentialsFileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unattested(errno) => write!(f, "it could not be checked as yours: {errno}"),
            Self::Io(errno) => write!(f, "{errno}"),
            Self::Refused(why) => write!(f, "{why}"),
        }
    }
}

/// What a credentials file names; a field it does not name is `None`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct FileCredentials<'a> {
    /// The account, as [`split_account`] reads one.
    pub user: Option<&'a str>,
    /// Its domain.
    pub domain: Option<&'a str>,
    /// Its password.
    pub password: Option<Secret<'a>>,
}

/// Why a credentials file was refused.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum CredentialsError {
    /// It is no regular file.
    NotAFile,
    /// It is not the caller's own, or someone else may read or write it.
    Exposed,
    /// It is longer than [`CREDENTIALS_FILE_MAX`].
    TooLong,
    /// It is not UTF-8 text.
    NotText,
    /// This line, counted from one, is no `key=value`, names an unknown key,
    /// or names one a line before it named.
    Line(usize),
    /// This line's username holds a password, `user%password`.
    PasswordInName(usize),
    /// This line's password begins or ends in spaces or tabs, beyond the one
    /// that may follow `=`, which may or may not be part of it.
    PasswordSpaced(usize),
    /// This line's password is longer than
    /// [`MAX_PASSWORD_LEN`].
    PasswordTooLong(usize),
}

impl fmt::Display for CredentialsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAFile => f.write_str("it is not a regular file"),
            Self::Exposed => f.write_str(
                "it must be your own, and readable and writable by no one else (mode 0600)",
            ),
            Self::TooLong => write!(f, "it is longer than {CREDENTIALS_FILE_MAX} bytes"),
            Self::NotText => f.write_str("it is not UTF-8 text"),
            Self::Line(line) => write!(
                f,
                "line {line} is not one of username=, domain= or password=, or repeats one"
            ),
            Self::PasswordInName(line) => write!(
                f,
                "line {line}'s username holds a password; give it its own password= line"
            ),
            Self::PasswordSpaced(line) => write!(
                f,
                "line {line}'s password begins or ends in spaces or tabs; whether they are part of it cannot be told"
            ),
            Self::PasswordTooLong(line) => write!(
                f,
                "line {line}'s password is longer than {MAX_PASSWORD_LEN} bytes"
            ),
        }
    }
}

/// Whether the file `stat` describes may be read for the caller `uid`: a
/// regular file of `uid`'s own whose mode lets no one else read or write it,
/// and which no access-control list opens beside its mode.
///
/// # Errors
///
/// [`CredentialsError::NotAFile`], [`CredentialsError::Exposed`].
pub const fn admissible(stat: &FileStat, uid: u32) -> Result<(), CredentialsError> {
    if !matches!(stat.kind, FileKind::Regular) {
        return Err(CredentialsError::NotAFile);
    }
    if stat.uid != uid || stat.mode & SHARED_BITS != 0 || stat.acl {
        return Err(CredentialsError::Exposed);
    }
    Ok(())
}

/// Read a credentials file's `bytes`.
///
/// # Errors
///
/// [`CredentialsError::NotText`] for bytes that are not UTF-8;
/// [`CredentialsError::Line`] for the first line out of shape.
pub(crate) fn parse(bytes: &[u8]) -> Result<FileCredentials<'_>, CredentialsError> {
    let text = core::str::from_utf8(bytes).map_err(|_| CredentialsError::NotText)?;
    let mut found = FileCredentials::default();
    for (index, line) in text.split('\n').enumerate() {
        // Only what leads a line is trimmed here: what ends a password is its own.
        let line = line
            .strip_suffix('\r')
            .unwrap_or(line)
            .trim_start_matches([' ', '\t']);
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let refused = CredentialsError::Line(index + 1);
        let (key, value) = line.split_once('=').ok_or(refused)?;
        let key = trimmed(key);
        // A password is taken as written: one space or tab after `=` is the
        // separator, and any more space around it is refused rather than
        // guessed at.
        let value = if key.eq_ignore_ascii_case("password") {
            let value = value.strip_prefix([' ', '\t']).unwrap_or(value);
            if value.starts_with([' ', '\t']) || value.ends_with([' ', '\t']) {
                return Err(CredentialsError::PasswordSpaced(index + 1));
            }
            if value.len() > MAX_PASSWORD_LEN {
                return Err(CredentialsError::PasswordTooLong(index + 1));
            }
            value
        } else {
            trimmed(value)
        };
        let named = if key.eq_ignore_ascii_case("username") {
            if holds_password(value) {
                return Err(CredentialsError::PasswordInName(index + 1));
            }
            found.user.replace(value).is_some()
        } else if key.eq_ignore_ascii_case("domain") {
            found.domain.replace(value).is_some()
        } else if key.eq_ignore_ascii_case("password") {
            found.password.replace(Secret::new(value)).is_some()
        } else {
            return Err(refused);
        };
        if named {
            return Err(refused);
        }
    }
    Ok(found)
}

/// Whether `account` as written holds a password, `user%password`: one that
/// would be offered from where others can read it, on a command line.
#[must_use]
pub fn holds_password(account: &str) -> bool {
    account.contains('%')
}

/// Whether `refusal` would echo an argument holding a password — an unknown
/// or ambiguous long option written `--key=user%password` — which a command
/// refuses as a password given instead, so the refusal never prints it.
#[must_use]
pub fn echoes_password(refusal: &Refusal) -> bool {
    match refusal {
        Refusal::UnknownLong(given) | Refusal::Ambiguous { given, .. } => holds_password(given),
        _ => false,
    }
}

/// `account` as Windows writes one, `DOMAIN\user` or `DOMAIN/user`: the
/// domain it names, if any, and the user.
#[must_use]
pub(crate) fn split_account(account: &str) -> (Option<&str>, &str) {
    match account.split_once(['\\', '/']) {
        Some((domain, user)) => (Some(domain), user),
        None => (None, account),
    }
}

/// Why no account could be settled on.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum AccountError {
    /// A domain was asked for that the user's `DOMAIN\` names another of.
    Domains,
    /// No user was named, and none is known for the caller.
    NoUser,
    /// The user or domain is empty where one is needed, too long, or holds a
    /// control character.
    Unusable,
}

/// The account a share is signed in to, and its domain: the user `user`
/// names, else the file's, else `own`, the caller's own; the domain `domain`
/// names, else the one a `DOMAIN\user` names, else the file's, else none.
///
/// # Errors
///
/// [`AccountError::Domains`] for two different domains asked for;
/// [`AccountError::NoUser`] for no user at all; [`AccountError::Unusable`]
/// for one the protocol would refuse.
pub(crate) fn account<'a>(
    user: Option<&'a str>,
    domain: Option<&'a str>,
    filed: &FileCredentials<'a>,
    own: Option<&'a str>,
) -> Result<(&'a str, &'a str), AccountError> {
    let named = user.or(filed.user).or(own).ok_or(AccountError::NoUser)?;
    let (prefix, user) = split_account(named);
    let domain = match (domain, prefix) {
        (Some(asked), Some(prefix)) if !asked.eq_ignore_ascii_case(prefix) => {
            return Err(AccountError::Domains);
        }
        (Some(domain), _) | (None, Some(domain)) => domain,
        (None, None) => filed.domain.unwrap_or_default(),
    };
    if user.is_empty() || !is_account_name(user) || !is_account_name(domain) {
        return Err(AccountError::Unusable);
    }
    Ok((user, domain))
}

/// The password `filed` offers the account `(user, domain)` a sign-in settled
/// on: the file's, unless the file names another account — another user, or
/// a domain other than the one the sign-in states.
#[must_use]
pub(crate) fn filed_password<'a>(
    filed: &FileCredentials<'a>,
    (user, domain): (&str, &str),
) -> Option<Secret<'a>> {
    let (named, stated) = filed.user.map_or((None, filed.domain), |account| {
        let (prefix, name) = split_account(account);
        (Some(name), prefix.or(filed.domain))
    });
    let same_user = named.is_none_or(|name| name.eq_ignore_ascii_case(user));
    let same_domain =
        domain.is_empty() || stated.is_none_or(|stated| stated.eq_ignore_ascii_case(domain));
    filed.password.filter(|_| same_user && same_domain)
}

/// What a sign-in asks of the program making it.
pub trait SignInSeam {
    /// The credentials file `path`, read only where [`admissible`] admits it
    /// for the caller the kernel attests.
    ///
    /// # Errors
    ///
    /// Why it could not be read, or may not be.
    fn credentials_file(&self, path: &str) -> Result<WipedBuf, CredentialsFileError>;

    /// The caller's own account name, or `None` when the account directory
    /// lists none.
    ///
    /// # Errors
    ///
    /// The directory could not be read.
    fn own_name(&self) -> Result<Option<String>, Errno>;

    /// Print `prompt` and read a password with echo off.
    ///
    /// # Errors
    ///
    /// Why no password was read.
    fn password(&self, prompt: &str) -> Result<WipedBuf, SecretRefusal>;
}

/// The sign-in a command line asks for.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Asked<'a> {
    /// The user named, `DOMAIN\user` too.
    pub user: Option<&'a str>,
    /// The domain named.
    pub domain: Option<&'a str>,
    /// The credentials file named.
    pub file: Option<&'a str>,
}

/// Why a sign-in could not be settled.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SignInError {
    /// The credentials file could not be read, or was refused.
    File {
        /// The file, as named.
        file: String,
        /// Why.
        why: CredentialsFileError,
    },
    /// No user was named, and none is known for the caller.
    NoUser,
    /// The account names one domain and the domain asked for another.
    Domains,
    /// The account directory could not be read.
    Directory(Errno),
    /// No password was read.
    NoPassword(SecretRefusal),
    /// The account is one the protocol refuses, found before any password
    /// was asked for.
    Unusable,
}

/// Worded once for every share command, and without the full stop a
/// command's own sentence ends it with.
impl fmt::Display for SignInError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::File { file, why } => {
                write!(f, "credentials file {}: {why}", quote_if_needed(file))
            }
            Self::NoUser => f.write_str(
                "name the account to sign in as: the account directory names none for you",
            ),
            Self::Domains => f.write_str("the account names one domain and another was asked for"),
            Self::Directory(errno) => {
                write!(f, "the account directory could not be read: {errno}")
            }
            Self::NoPassword(why) => write!(f, "no password was read: {why}"),
            Self::Unusable => f.write_str(
                "the account named cannot be used: it is empty, too long, or holds a control \
                 character",
            ),
        }
    }
}

/// The account a sign-in settled on, and the credentials it signs in to each
/// place with.
pub struct Signer<'a> {
    seam: &'a dyn SignInSeam,
    user: &'a str,
    domain: &'a str,
    filed: Option<Secret<'a>>,
    typed: Option<WipedBuf>,
}

impl Signer<'_> {
    /// The account's credentials for `place`: the credentials file's
    /// password, else one asked for at a prompt naming the account and
    /// `place`, so no place is sent a response to a password the reader did
    /// not type for it.
    ///
    /// # Errors
    ///
    /// [`SignInError::NoPassword`].
    pub fn credentials(&mut self, place: &str) -> Result<Credentials<'_>, SignInError> {
        let password = if let Some(filed) = self.filed {
            filed
        } else {
            // The last place's password is erased before the next is read.
            self.typed = None;
            let prompt = format!("Password for {} on {place}: ", self.user);
            let typed = self.typed.insert(
                self.seam
                    .password(&prompt)
                    .map_err(SignInError::NoPassword)?,
            );
            Secret::new(
                core::str::from_utf8(typed)
                    .map_err(|_| SignInError::NoPassword(SecretRefusal::NotText))?,
            )
        };
        Ok(Credentials {
            user: self.user,
            domain: self.domain,
            password,
        })
    }
}

/// Settle the account `asked` names — the credentials file read where one is
/// named, and the account checked, before any password is asked for — and
/// hand its [`Signer`] to `signed`. Everything read is erased once `signed`
/// returns.
///
/// # Errors
///
/// [`SignInError`] for an account that could not be settled, before `signed`
/// is called; whatever `signed` fails with.
pub fn sign_in<T, E: From<SignInError>>(
    seam: &dyn SignInSeam,
    asked: &Asked<'_>,
    signed: impl FnOnce(&mut Signer<'_>) -> Result<T, E>,
) -> Result<T, E> {
    let refused = |why| SignInError::File {
        file: String::from(asked.file.unwrap_or_default()),
        why,
    };
    let file = asked
        .file
        .map(|path| seam.credentials_file(path))
        .transpose()
        .map_err(refused)?;
    let filed = match &file {
        Some(text) => parse(text).map_err(|why| refused(CredentialsFileError::Refused(why)))?,
        None => FileCredentials::default(),
    };
    let own = match (asked.user, filed.user) {
        (None, None) => seam.own_name().map_err(SignInError::Directory)?,
        _ => None,
    };
    let (user, domain) =
        account(asked.user, asked.domain, &filed, own.as_deref()).map_err(|why| match why {
            AccountError::Domains => SignInError::Domains,
            AccountError::NoUser => SignInError::NoUser,
            AccountError::Unusable => SignInError::Unusable,
        })?;
    signed(&mut Signer {
        seam,
        user,
        domain,
        filed: filed_password(&filed, (user, domain)),
        typed: None,
    })
}

/// `text` without the spaces and tabs around it.
fn trimmed(text: &str) -> &str {
    text.trim_matches([' ', '\t'])
}

#[cfg(test)]
#[path = "credentials_tests.rs"]
mod tests;
