//! The outcomes of running an `smbtree` command.

use alloc::string::String;
use core::fmt;

use tairix_abi::Errno;
use tairix_discovery::DiscoveryError;
use tairix_help::MISUSE;
use tairix_netshare::credentials::SignInError;
use tairix_util::getopt::Refusal;
use tairix_util::quote::quote;

/// Why an `smbtree` invocation did not complete.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SmbtreeError {
    /// An option `getopt` refuses, worded as it words it.
    Option(Refusal),
    /// An option beside operands it does not apply to, or an empty value.
    Usage,
    /// An operand that names no host.
    BadHost(String),
    /// A `-t` or `-p` value out of range.
    BadValue {
        /// The option, as its long form spells it.
        option: &'static str,
        /// The value, as given.
        value: String,
    },
    /// A password asked for on the command line, where others could read it.
    PasswordGiven,
    /// The network could not be browsed.
    Discovery(DiscoveryError),
    /// The sign-in could not be settled.
    SignIn(SignInError),
    /// Writing to the terminal failed.
    Output(Errno),
}

impl SmbtreeError {
    /// The exit status the failure gives: `2` for a terminal that failed,
    /// `1` for anything else.
    #[must_use]
    pub const fn status(&self) -> i32 {
        match self {
            Self::Output(_) => 2,
            _ => MISUSE,
        }
    }

    /// Whether it is a command line not understood, which the hint to
    /// `--help` follows.
    #[must_use]
    pub const fn misused(&self) -> bool {
        matches!(
            self,
            Self::Option(_)
                | Self::Usage
                | Self::BadHost(_)
                | Self::BadValue { .. }
                | Self::PasswordGiven
                | Self::SignIn(SignInError::Domains)
        )
    }
}

impl From<SignInError> for SmbtreeError {
    fn from(why: SignInError) -> Self {
        Self::SignIn(why)
    }
}

impl fmt::Display for SmbtreeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Option(refusal) => write!(f, "{refusal}"),
            Self::Usage => f.write_str("invalid usage"),
            Self::BadHost(host) => write!(f, "{} names no host", quote(host)),
            Self::BadValue { option, value } => {
                write!(f, "invalid --{option} value {}", quote(value))
            }
            Self::PasswordGiven => f.write_str(
                "a password is never given on the command line: smbtree asks for it, or reads \
                 it from -A FILE",
            ),
            Self::Discovery(why) => write!(f, "{why}"),
            Self::SignIn(why) => write!(f, "{why}."),
            Self::Output(errno) => write!(f, "terminal write failed: {errno}"),
        }
    }
}
