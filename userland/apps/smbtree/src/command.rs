//! The parsed shape of an `smbtree` command line.

use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::netshare_ipc::{ShareHost, SHARE_SOURCE_PREFIX, SMB_PORT};
use tairix_abi::time::NANOS_PER_SEC_U64;
use tairix_util::count::{parse_decimal, parse_port};
use tairix_util::getopt::{Arg, Opt, Order, Scan, Takes};

use crate::error::SmbtreeError;

/// How long a listing of hosts looks for them, unless `-t` says.
pub const DEFAULT_LOOK_SECS: u64 = 5;

/// The longest `-t` asks a listing of hosts to look, in seconds.
pub const LONGEST_LOOK_SECS: u64 = 60;

/// One thing the `smbtree` tool can do, read from arguments living for `'a`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Command<'a> {
    /// List the hosts the network offers shares from (no operands), looking
    /// for this many nanoseconds.
    Hosts {
        /// How long to look.
        look_ns: u64,
        /// Whether only the workgroups and domains the hosts belong to are
        /// listed (`-D`), rather than the hosts beneath them (`-S`).
        domains: bool,
    },
    /// List each named host's shares.
    Shares(ShareAsk<'a>),
    /// Print the tool's own short help (`-h`, `-?`, `--help`).
    Help,
}

/// The hosts whose shares to list, and how to sign in to them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShareAsk<'a> {
    /// The hosts, in the order given.
    pub hosts: Vec<ShareHost<'a>>,
    /// Whether to list the special shares too (`-a`).
    pub special: bool,
    /// The account (`-U`), as given.
    pub user: Option<&'a str>,
    /// Its domain (`-W`).
    pub domain: Option<&'a str>,
    /// The credentials file (`-A`), as given.
    pub credentials: Option<&'a str>,
    /// The port (`-p`), [`SMB_PORT`] unless asked.
    pub port: u16,
}

/// What each of `smbtree`'s options means.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Flag {
    All,
    Servers,
    Domains,
    Timeout,
    User,
    Workgroup,
    File,
    Port,
    Help,
}

/// `smbtree`'s options, those it shares with Samba's tools spelled as they
/// spell them, and the reserved help switches.
const OPTIONS: &[Opt<Flag>] = &[
    Opt::flag('a', &["all"], Flag::All),
    Opt::flag('S', &["servers"], Flag::Servers),
    Opt::flag('D', &["domains"], Flag::Domains),
    Opt::valued('t', &["timeout"], Flag::Timeout),
    Opt::valued('U', &["user"], Flag::User),
    Opt::valued('W', &["workgroup"], Flag::Workgroup),
    Opt::valued('A', &["authentication-file"], Flag::File),
    Opt::valued('p', &["port"], Flag::Port),
    Opt::flag('h', &["help"], Flag::Help),
    Opt::letter('?', Takes::Nothing, Flag::Help),
];

/// Parse `args` (the tool's arguments, excluding the program name) into a
/// [`Command`].
///
/// The grammar is `smbtree [-S | -D] [-t SECONDS]`, or `smbtree [-a]
/// [-U USER] [-W DOMAIN] [-A FILE] [-p PORT] [--] HOST...`, read as GNU's
/// `getopt_long` reads it ([`Scan`]).
///
/// * no operands — list the hosts the network offers shares from beneath
///   their workgroups and domains (`-S`, the default), or the workgroups and
///   domains alone (`-D`), the last of the two deciding, looking for `-t`
///   seconds, [`DEFAULT_LOOK_SECS`] unless asked.
/// * `HOST...` — list each host's shares; a host may be written `//HOST`.
/// * `-a` — the special shares (`C$`, `ADMIN$`) too.
/// * `-U [DOMAIN\]USER`, `-W DOMAIN`, `-A FILE`, `-p PORT` — the account to
///   sign in as, its domain, a credentials file to read them and the password
///   from, and the port.
/// * `-h`, `-?`, `--help` — the short help (wins immediately).
///
/// # Errors
///
/// * [`SmbtreeError::Option`] — an option `getopt` refuses, in its words.
/// * [`SmbtreeError::Usage`] — an option that lists hosts beside operands, or
///   one that lists shares with none, or an empty value.
/// * [`SmbtreeError::BadHost`] — an operand that names no host.
/// * [`SmbtreeError::BadValue`] — a timeout or port out of range.
/// * [`SmbtreeError::PasswordGiven`] — a user holding a password.
pub fn parse<'a>(args: &'a [&'a str]) -> Result<Command<'a>, SmbtreeError> {
    let mut special = false;
    let mut look = None;
    let mut domains = None;
    let mut ask = ShareAsk {
        hosts: Vec::new(),
        special: false,
        user: None,
        domain: None,
        credentials: None,
        port: SMB_PORT,
    };
    let mut signs_in = false;
    for arg in Scan::new(OPTIONS, args, Order::Permute) {
        let arg = arg.map_err(|refusal| {
            if tairix_netshare::credentials::echoes_password(&refusal) {
                SmbtreeError::PasswordGiven
            } else {
                SmbtreeError::Option(refusal)
            }
        })?;
        let value = |value: Option<&'a str>| match value {
            Some(value) if !value.is_empty() => Ok(value),
            _ => Err(SmbtreeError::Usage),
        };
        signs_in |= matches!(
            arg,
            Arg::Opt(Flag::User | Flag::Workgroup | Flag::File | Flag::Port, _)
        );
        match arg {
            Arg::Opt(Flag::Help, _) => return Ok(Command::Help),
            Arg::Opt(Flag::All, _) => special = true,
            Arg::Opt(Flag::Servers, _) => domains = Some(false),
            Arg::Opt(Flag::Domains, _) => domains = Some(true),
            Arg::Opt(Flag::Timeout, asked) => look = Some(seconds(value(asked)?)?),
            Arg::Opt(Flag::User, asked) => {
                let user = value(asked)?;
                if tairix_netshare::credentials::holds_password(user) {
                    return Err(SmbtreeError::PasswordGiven);
                }
                ask.user = Some(user);
            }
            Arg::Opt(Flag::Workgroup, asked) => ask.domain = Some(value(asked)?),
            Arg::Opt(Flag::File, asked) => ask.credentials = Some(value(asked)?),
            Arg::Opt(Flag::Port, asked) => {
                let asked = value(asked)?;
                ask.port = parse_port(asked).ok_or_else(|| SmbtreeError::BadValue {
                    option: "port",
                    value: String::from(asked),
                })?;
            }
            Arg::Operand(operand) => ask.hosts.push(target(operand)?),
        }
    }
    if ask.hosts.is_empty() {
        if special || signs_in {
            return Err(SmbtreeError::Usage);
        }
        let look_ns = look
            .unwrap_or(DEFAULT_LOOK_SECS)
            .saturating_mul(NANOS_PER_SEC_U64);
        return Ok(Command::Hosts {
            look_ns,
            domains: domains.unwrap_or(false),
        });
    }
    if look.is_some() || domains.is_some() {
        return Err(SmbtreeError::Usage);
    }
    ask.special = special;
    Ok(Command::Shares(ask))
}

/// The host `operand` names: `HOST` or `//HOST`, a trailing `/` allowed.
fn target(operand: &str) -> Result<ShareHost<'_>, SmbtreeError> {
    let bare = operand.strip_prefix(SHARE_SOURCE_PREFIX).unwrap_or(operand);
    let bare = bare.strip_suffix('/').unwrap_or(bare);
    ShareHost::parse(bare).ok_or_else(|| SmbtreeError::BadHost(String::from(operand)))
}

/// The seconds `value` names: one to [`LONGEST_LOOK_SECS`], in decimal.
fn seconds(value: &str) -> Result<u64, SmbtreeError> {
    parse_decimal(value)
        .filter(|seconds| (1..=LONGEST_LOOK_SECS).contains(seconds))
        .ok_or_else(|| SmbtreeError::BadValue {
            option: "timeout",
            value: String::from(value),
        })
}

#[cfg(test)]
mod tests {
    use alloc::string::String;
    use alloc::vec;
    use core::net::{IpAddr, Ipv4Addr};

    use tairix_abi::netshare_ipc::{ShareHost, SMB_PORT};
    use tairix_abi::time::NANOS_PER_SEC_U64;

    use super::{parse, Command, ShareAsk, DEFAULT_LOOK_SECS};
    use crate::error::SmbtreeError;

    fn named(name: &str) -> ShareHost<'_> {
        ShareHost::parse(name).expect("a host")
    }

    fn ask<'a>(hosts: &[&'a str]) -> ShareAsk<'a> {
        ShareAsk {
            hosts: hosts.iter().map(|host| named(host)).collect(),
            special: false,
            user: None,
            domain: None,
            credentials: None,
            port: SMB_PORT,
        }
    }

    #[test]
    fn no_operands_look_for_hosts_for_as_long_as_asked() {
        let looking = |secs: u64| {
            Ok(Command::Hosts {
                look_ns: secs * NANOS_PER_SEC_U64,
                domains: false,
            })
        };
        assert_eq!(parse(&[]), looking(DEFAULT_LOOK_SECS));
        assert_eq!(parse(&["-t", "1"]), looking(1));
        assert_eq!(parse(&["--timeout=60"]), looking(60));
        assert_eq!(parse(&["-S"]), looking(DEFAULT_LOOK_SECS));
        assert_eq!(parse(&["--servers", "-t", "1"]), looking(1));
        let domains = Ok(Command::Hosts {
            look_ns: DEFAULT_LOOK_SECS * NANOS_PER_SEC_U64,
            domains: true,
        });
        assert_eq!(parse(&["-D"]), domains);
        assert_eq!(parse(&["-S", "--domains"]), domains, "the last decides");
        assert_eq!(parse(&["-D", "-S"]), looking(DEFAULT_LOOK_SECS));
        for refused in ["0", "61", "x", "-1"] {
            assert_eq!(
                parse(&["-t", refused]),
                Err(SmbtreeError::BadValue {
                    option: "timeout",
                    value: String::from(refused),
                }),
                "{refused}"
            );
        }
    }

    #[test]
    fn operands_list_each_hosts_shares() {
        assert_eq!(parse(&["office"]), Ok(Command::Shares(ask(&["office"]))));
        assert_eq!(
            parse(&["--", "-dash"]),
            Ok(Command::Shares(ask(&["-dash"]))),
            "`--` ends the options"
        );
        assert_eq!(
            parse(&["//office/", "192.0.2.7"]),
            Ok(Command::Shares(ShareAsk {
                hosts: vec![
                    named("office"),
                    ShareHost {
                        name: "192.0.2.7",
                        address: Some(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 7))),
                        interface: None,
                    },
                ],
                ..ask(&[])
            }))
        );
        let Ok(Command::Shares(linked)) = parse(&["[fe80::1%eth0]"]) else {
            panic!("a bracketed host");
        };
        assert!(linked.hosts[0].interface.is_some());
        for refused in ["//office/photos", "off ice", "fe80::1", "office:445"] {
            assert_eq!(
                parse(&[refused]),
                Err(SmbtreeError::BadHost(String::from(refused))),
                "{refused}"
            );
        }
    }

    #[test]
    fn the_sign_in_options_name_the_account_and_the_port() {
        assert_eq!(
            parse(&[
                "-a",
                "-U",
                "OFFICE\\ada",
                "-W",
                "OFFICE",
                "-A",
                "/Users/ada/.smb",
                "-p",
                "4450",
                "office",
            ]),
            Ok(Command::Shares(ShareAsk {
                special: true,
                user: Some("OFFICE\\ada"),
                domain: Some("OFFICE"),
                credentials: Some("/Users/ada/.smb"),
                port: 4450,
                ..ask(&["office"])
            }))
        );
        assert_eq!(
            parse(&["-U", "ada%hunter2", "office"]),
            Err(SmbtreeError::PasswordGiven)
        );
        assert_eq!(
            parse(&["-p", "0", "office"]),
            Err(SmbtreeError::BadValue {
                option: "port",
                value: String::from("0"),
            })
        );
    }

    #[test]
    fn an_option_beside_what_it_does_not_apply_to_is_misuse() {
        for usage in [
            &["-a"][..],
            &["-U", "ada"],
            &["-p", "445"],
            &["-t", "5", "office"],
            &["-S", "office"],
            &["-D", "office"],
            &["-U", "", "office"],
        ] {
            assert_eq!(parse(usage), Err(SmbtreeError::Usage), "{usage:?}");
        }
        assert_eq!(parse(&["-h", "office"]), Ok(Command::Help));
        assert_eq!(parse(&["-?"]), Ok(Command::Help));
        assert!(matches!(parse(&["-x"]), Err(SmbtreeError::Option(_))));
        // One it does not know whose argument holds a password is refused as
        // the password, never echoed.
        assert_eq!(
            parse(&["--usr=ada%pw", "office"]),
            Err(SmbtreeError::PasswordGiven)
        );
    }
}
