//! The `smbtree` engine: the hosts the catalogue of storage lists, or each
//! named host's shares, as a tree.
//!
//! Hosts are listed under the workgroup or domain each said it belongs to,
//! one tab in, a host that said none first; a host's shares one tab further in
//! than the host. Every name and remark a peer wrote is shown through the
//! display-safety policy, and what a listing leaves out is an `omission`
//! record on fd 3, never a silent gap.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt::Write as _;

use tairix_abi::netshare_ipc::{Connect, DialectFloor, Shares, SMB_PORT};
use tairix_abi::stdinfo::{Human, JsonStr, Severity, StdInfoKind, StdInfoRecord, Suggestion};
use tairix_abi::Errno;
use tairix_discovery::catalogue::{Catalogue, Endpoint, Listing, PACE_NS};
use tairix_discovery::DiscoveryError;
use tairix_help::{own_short_help, HelpSource};
use tairix_netshare::credentials::{sign_in, Asked, SignInSeam};
use tairix_procinfo::Output as _;
use tairix_util::output::report_failure;
use tairix_util::quote::quote_if_needed;
use tairix_util::utf8::shown;
use tairix_visible::MIXED_SCRIPTS;

use crate::command::{Command, ShareAsk};
use crate::error::SmbtreeError;
use crate::io::{Browser, Lister, Output};

/// The usage lines, the short help's fallback when the bundled help document
/// is unavailable.
pub const USAGE: &str = "usage: smbtree [-S | -D] [-t SECONDS]
       smbtree [-a] [-U USER] [-W DOMAIN] [-A FILE] [-p PORT] [--] HOST...";

/// The command word this bundle is named by.
const OWN_WORD: &str = "smbtree";

/// Run one [`Command`], answering the exit status.
///
/// A host whose shares could not be listed is reported on `err` and the rest
/// listed, and makes the status `1`.
///
/// # Errors
///
/// [`SmbtreeError`]: the network could not be browsed, the sign-in could not
/// be settled, or `out` refused the listing.
#[allow(clippy::too_many_arguments)] // The command, its locale, and each seam it runs against.
pub fn run(
    command: Command<'_>,
    locale: Option<&str>,
    browser: &mut dyn Browser,
    lister: &mut dyn Lister,
    sign_in_seam: &dyn SignInSeam,
    help: &dyn HelpSource,
    out: &dyn Output,
    err: &dyn Output,
) -> Result<i32, SmbtreeError> {
    match command {
        Command::Help => {
            let bytes = own_short_help(help, locale, OWN_WORD)
                .unwrap_or_else(|| format!("{USAGE}\n").into_bytes());
            out.write_all(&bytes).map_err(SmbtreeError::Output)?;
            Ok(0)
        }
        Command::Hosts { look_ns, domains } => match browse(browser, look_ns) {
            Ok(listing) => {
                write_hosts(&listing, domains, out)?;
                Ok(0)
            }
            // With no discovery the listing's purpose cannot be met: the
            // reason is stated, and naming a host suggested.
            Err(DiscoveryError::Unavailable) => {
                no_discovery(out);
                Err(SmbtreeError::Discovery(DiscoveryError::Unavailable))
            }
            Err(why) => Err(SmbtreeError::Discovery(why)),
        },
        Command::Shares(ask) => list_shares(&ask, lister, sign_in_seam, out, err),
    }
}

/// What the catalogue of storage lists once it has looked for `look_ns`,
/// parked on the session between answers.
///
/// # Errors
///
/// [`DiscoveryError::Unavailable`] at once when no discovery runs; the
/// service's refusal; a wait that failed, or a request still failing when
/// the look ends.
fn browse(browser: &mut dyn Browser, look_ns: u64) -> Result<Listing, DiscoveryError> {
    let mut catalogue = Catalogue::new(PACE_NS);
    let until = browser.now().saturating_add(look_ns);
    loop {
        let now = browser.now();
        catalogue.reconcile(browser, now);
        let walk = catalogue.walk();
        if let Some(refused) = walk.refused() {
            return Err(*refused);
        }
        let stalled = walk.stalled().copied();
        if matches!(stalled, Some(DiscoveryError::Unavailable)) {
            // No discovery runs, so nothing is on its way.
            return Err(DiscoveryError::Unavailable);
        }
        if now >= until {
            let mut listing = catalogue.listing();
            match stalled {
                None => {}
                // The service at its bounds left asks unmade: the listing is
                // short of what they would have found.
                Some(DiscoveryError::Refused(Errno::LimitExceeded)) => listing.truncated = true,
                Some(failed) => return Err(failed),
            }
            return Ok(listing);
        }
        // A pass that stalled, or a replacement waiting out its backoff, is
        // asked again once the pace allows, within the look.
        let wake = if stalled.is_some() || walk.deferred() {
            until.min(now.saturating_add(PACE_NS))
        } else {
            until
        };
        browser.wait(wake, &mut |entry| catalogue.apply(entry))?;
    }
}

/// Write the hosts `listing` holds, a host that said no workgroup or domain
/// first, then each workgroup's or domain's under its name; or, for
/// `domains`, each workgroup and domain they said alone.
fn write_hosts(listing: &Listing, domains: bool, out: &dyn Output) -> Result<(), SmbtreeError> {
    let mut groups: BTreeMap<String, Vec<&Endpoint>> = BTreeMap::new();
    for endpoint in &listing.endpoints {
        groups
            .entry(endpoint.shown_membership())
            .or_default()
            .push(endpoint);
    }
    for (membership, endpoints) in &groups {
        if !membership.is_empty() {
            line(out, membership)?;
        }
        if domains {
            continue;
        }
        for endpoint in endpoints {
            let name = endpoint.shown_name();
            let mut row = format!("\t\\\\{}\t{}", name.text, endpoint.reached_at());
            if name.mixes_scripts {
                let _ = write!(row, "\t[{MIXED_SCRIPTS}]");
            }
            line(out, &row)?;
        }
    }
    for (interface, source, count) in &listing.omitted {
        let source = source.shown(*interface);
        let message = format!("{count} more from {source} not shown.");
        let ai = format!(
            "{{\"subject\":\"share_hosts\",\"omission\":{{\"reason\":\"per_source_quota\",\
             \"source\":{},\"omitted_count\":{count},\"stdout_is_exhaustive\":false}}}}",
            JsonStr(&source)
        );
        advise(
            out,
            StdInfoKind::Omission,
            "net.smb.hosts_omitted",
            &message,
            None,
            &ai,
        );
    }
    if listing.truncated {
        advise(
            out,
            StdInfoKind::Omission,
            "net.smb.hosts_truncated",
            "More hosts are offered than can be listed.",
            None,
            "{\"subject\":\"share_hosts\",\"omission\":{\"reason\":\"catalogue_bound\",\
             \"stdout_is_exhaustive\":false}}",
        );
    }
    Ok(())
}

/// Say on fd 3 that no discovery runs, so the empty listing is explained.
fn no_discovery(out: &dyn Output) {
    advise(
        out,
        StdInfoKind::Context,
        "net.discovery_unavailable",
        "Link-local discovery is not running, so no host can be found.",
        Some("Name a host to list its shares."),
        "{\"subject\":\"share_hosts\",\"context\":{\"discovery\":\"unavailable\"}}",
    );
}

/// List each host `ask` names, answering the exit status: `1` when any
/// host's shares could not be listed, each said why on `err`. A password is
/// asked for each host in turn, at a prompt naming it.
///
/// # Errors
///
/// [`SmbtreeError`]: the sign-in could not be settled, or `out` refused the
/// listing.
fn list_shares(
    ask: &ShareAsk<'_>,
    lister: &mut dyn Lister,
    sign_in_seam: &dyn SignInSeam,
    out: &dyn Output,
    err: &dyn Output,
) -> Result<i32, SmbtreeError> {
    let asked = Asked {
        user: ask.user,
        domain: ask.domain,
        file: ask.credentials,
    };
    sign_in(sign_in_seam, &asked, |signer| {
        let mut status = 0;
        for host in &ask.hosts {
            // As a share on it is written back: a link-local address with its
            // link.
            let shown = host.to_string();
            let connect = Connect {
                endpoint: host.endpoint(ask.port),
                pin: None,
                floor: DialectFloor::default(),
                credentials: signer.credentials(&shown)?,
            };
            match lister.shares(connect, ask.special) {
                Ok(shares) => write_shares(&shown, &shares, ask, out)?,
                // True of every host, so no other is asked a password for.
                Err(
                    why @ (tairix_netshare::Error::Unavailable
                    | tairix_netshare::Error::NotPermitted),
                ) => {
                    report_failure(err, OWN_WORD, format_args!("{why}."))
                        .map_err(SmbtreeError::Output)?;
                    return Ok(1);
                }
                Err(why) => {
                    status = 1;
                    report_failure(err, OWN_WORD, format_args!("{shown}: {why}."))
                        .map_err(SmbtreeError::Output)?;
                }
            }
        }
        Ok(status)
    })
}

/// Write the shares of the host shown as `host` under it, and on fd 3 what
/// the listing `ask` made left out.
fn write_shares(
    host: &str,
    listed: &Shares<'_>,
    ask: &ShareAsk<'_>,
    out: &dyn Output,
) -> Result<(), SmbtreeError> {
    line(out, &format!("\\\\{host}"))?;
    for share in listed.shares.iter() {
        let mut row = format!("\t\\\\{host}\\{}", shown(share.name));
        if !share.remark.is_empty() {
            row.push('\t');
            row.push_str(&shown(share.remark));
        }
        line(out, &row)?;
    }
    if listed.hidden > 0 && !ask.special {
        let count = listed.hidden;
        let noun = if count == 1 { "share" } else { "shares" };
        let message = format!("{count} special {noun} of {host} not shown.");
        let port = ask.port.to_string();
        let argv = listing_all(ask, host, &port);
        let mut typed = String::new();
        for (at, word) in argv.iter().enumerate() {
            let space = if at == 0 { "" } else { " " };
            let _ = write!(typed, "{space}{}", quote_if_needed(word));
        }
        let suggestion = format!("Use `{typed}` to show them.");
        let ai = format!(
            "{{\"subject\":\"share_listing\",\"omission\":{{\"reason\":\"special_by_default\",\
             \"host\":{},\"omitted_count\":{count},\"stdout_is_exhaustive\":false}},\
             \"suggestion\":{}}}",
            JsonStr(host),
            Suggestion::new(&argv)
        );
        advise(
            out,
            StdInfoKind::Omission,
            "net.smb.special_shares_omitted",
            &message,
            Some(&suggestion),
            &ai,
        );
    }
    if listed.unnamed > 0 {
        let message = if listed.unnamed == 1 {
            format!("1 share of {host} has a name no mount can take.")
        } else {
            format!(
                "{} shares of {host} have names no mount can take.",
                listed.unnamed
            )
        };
        omitted(
            out,
            host,
            listed.unnamed,
            "net.smb.unnamed_shares_omitted",
            "unmountable_name",
            &message,
        );
    }
    if listed.unlisted > 0 {
        let noun = if listed.unlisted == 1 {
            "share"
        } else {
            "shares"
        };
        let message = format!(
            "{} more {noun} of {host} than one listing carries.",
            listed.unlisted
        );
        omitted(
            out,
            host,
            listed.unlisted,
            "net.smb.shares_unlisted",
            "listing_bound",
            &message,
        );
    }
    Ok(())
}

/// The command line that lists `host`'s shares, the special ones too, as
/// `ask` signed in to it: its options as given, the port as a number, and
/// `--` before a host the parser would take for an option.
fn listing_all<'a>(ask: &ShareAsk<'a>, host: &'a str, port: &'a str) -> Vec<&'a str> {
    let mut argv = Vec::from([OWN_WORD, "-a"]);
    if ask.port != SMB_PORT {
        argv.extend(["-p", port]);
    }
    for (option, value) in [
        ("-U", ask.user),
        ("-W", ask.domain),
        ("-A", ask.credentials),
    ] {
        if let Some(value) = value {
            argv.extend([option, value]);
        }
    }
    if host.starts_with('-') {
        argv.push("--");
    }
    argv.push(host);
    argv
}

/// Say on fd 3 that `count` shares of `host` were left out for `reason`.
fn omitted(out: &dyn Output, host: &str, count: u32, code: &str, reason: &str, message: &str) {
    let ai = format!(
        "{{\"subject\":\"share_listing\",\"omission\":{{\"reason\":\"{reason}\",\
         \"host\":{},\"omitted_count\":{count},\"stdout_is_exhaustive\":false}}}}",
        JsonStr(host)
    );
    advise(out, StdInfoKind::Omission, code, message, None, &ai);
}

/// Write `text` and a line ending to `out`.
fn line(out: &dyn Output, text: &str) -> Result<(), SmbtreeError> {
    out.write_line(text).map_err(SmbtreeError::Output)
}

/// Emit one advisory record on fd 3, best-effort.
fn advise(
    out: &dyn Output,
    kind: StdInfoKind,
    code: &str,
    message: &str,
    suggestion: Option<&str>,
    ai: &str,
) {
    let human = match suggestion {
        Some(suggestion) => Human::with_suggestion(message, suggestion),
        None => Human::message(message),
    };
    let record = StdInfoRecord::new(OWN_WORD, kind, code, Severity::Info, human).with_ai(ai);
    let framed = tairix_util::output::framed(&record);
    if !framed.is_empty() {
        out.info(&framed);
    }
}

#[cfg(test)]
#[path = "client_tests.rs"]
mod tests;
