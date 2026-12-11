//! The system tasks the desktop performs for its own components
//! ([`SystemTask`]): which component may ask for each, what each runs, how,
//! and what the system's authorisation prompt says about it.
//!
//! A component names a task and nothing else, so the program run and the
//! words the prompt states are both the desktop's. Every word a task carries
//! is checked against the form its program takes before the prompt comes up:
//! an account change names exactly one well-formed account, an eject one
//! well-formed volume, and that is what the prompt names.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use tairix_abi::driver::filesystem::VolumeTitle;
use tairix_abi::elevate::{ElevateWords, ELEVATE_MAX_OUTPUT};
use tairix_abi::volume::validate_volume_name;
use tairix_abi::window_ipc::{AuthorisedOutcome, SystemTask};
use tairix_abi::{Errno, DATETIME_RUN_PATH, FILES_RUN_PATH, SETTINGS_RUN_PATH};
use tairix_taskbar::system::SETTINGS_BUNDLE;
use tairix_visible::Shown;

use crate::config::{FILES_LABEL, SETTINGS_LABEL};
use crate::elevate::{Asker, Done, Elevation, Request};

/// The command that reads and changes the machine's configuration.
const CONFIGURE_RUN_PATH: &str = "/System/Commands/configure.app/Run";
/// The command that lists the accounts and groups.
const USERS_RUN_PATH: &str = "/System/Commands/users.app/Run";
/// The command that changes an account's fields.
const USERMOD_RUN_PATH: &str = "/System/Commands/usermod.app/Run";
/// The command that replaces an account's password.
const PASSWD_RUN_PATH: &str = "/System/Commands/passwd.app/Run";
/// The command that detaches a volume.
const UNMOUNT_RUN_PATH: &str = "/System/Commands/unmount.app/Run";
/// The command that sets a volume's title.
const LABEL_RUN_PATH: &str = "/System/Commands/label.app/Run";
/// The command that turns a service on or off for good.
const SERVICECTL_RUN_PATH: &str = "/System/Commands/servicectl.app/Run";

/// The file manager's signed identifier: the identity the desktop trusts it
/// by.
pub const FILES_BUNDLE: &str = "os.tairix.files";

/// The desktop component a task is performed for: the only one that may ask
/// for it, and the one the prompt names as asking.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Component {
    /// Settings: the machine's configuration, its accounts and its clock.
    Settings,
    /// The file manager: ejecting and retitling a volume.
    Files,
}

impl Component {
    /// The component `task` belongs to.
    #[must_use]
    pub const fn of(task: &SystemTask) -> Self {
        match task {
            SystemTask::Eject(_) | SystemTask::Retitle(_) => Self::Files,
            SystemTask::Configure(_)
            | SystemTask::ChangeAccount(_)
            | SystemTask::SetPassword(_)
            | SystemTask::ShowAddressing
            | SystemTask::ShowAccounts
            | SystemTask::SetClock
            | SystemTask::Service(_) => Self::Settings,
        }
    }

    /// The signed bundle identifier the component is known by.
    #[must_use]
    pub const fn bundle_id(self) -> &'static str {
        match self {
            Self::Settings => SETTINGS_BUNDLE,
            Self::Files => FILES_BUNDLE,
        }
    }

    /// The name the prompt gives the one asking.
    const fn label(self) -> &'static str {
        match self {
            Self::Settings => SETTINGS_LABEL,
            Self::Files => FILES_LABEL,
        }
    }

    /// The component's entry point, whose bundle's picture stands for it.
    const fn run_path(self) -> &'static str {
        match self {
            Self::Settings => SETTINGS_RUN_PATH,
            Self::Files => FILES_RUN_PATH,
        }
    }
}

/// What changing the date, time and time zone says, after the asker's name.
pub const SET_TIME_PURPOSE: &str = "wants to change the date, time and time zone of this computer.";

/// What a configuration change says.
const CONFIGURE_PURPOSE: &str = "wants to change the settings of this computer.";

/// What a configuration change touching only the network says.
const CONFIGURE_NETWORK_PURPOSE: &str = "wants to change the network settings of this computer.";

/// What a change to the shares document alone says.
const CONFIGURE_SHARING_PURPOSE: &str = "wants to change which folders this computer shares.";

/// What reading the configuration says: its network addressing names the
/// machine's hardware and its addresses, which is why it is not open.
const SHOW_ADDRESSING_PURPOSE: &str = "wants to read the network addressing of this computer.";

/// What reading the accounts says.
const SHOW_ACCOUNTS_PURPOSE: &str = "wants to read the accounts and groups on this computer.";

/// The request the prompt asks about for `task`, which its component asked
/// for through `asker`.
///
/// # Errors
///
/// [`Errno::OutOfRange`] for words not in the form the task's program
/// takes them.
pub fn request_for(task: &SystemTask, asker: Asker) -> Result<Request, Errno> {
    let (program, elevation, purpose) = match task {
        SystemTask::Configure(words) => {
            let words = owned(words);
            let purpose = configure_purpose(&configure_keys(&words)?);
            (
                CONFIGURE_RUN_PATH,
                Elevation::Run(words),
                String::from(purpose),
            )
        }
        SystemTask::ChangeAccount(words) => {
            let words = owned(words);
            let account = account_of(&words)?;
            let purpose = format!("wants to change the account \u{201c}{account}\u{201d}.");
            (USERMOD_RUN_PATH, Elevation::Run(words), purpose)
        }
        SystemTask::SetPassword(words) => {
            let words = owned(words);
            let [record, _, end, account] = words.as_slice() else {
                return Err(Errno::OutOfRange);
            };
            if record != "--record" || end != "--" || !tairix_users::valid_username(account) {
                return Err(Errno::OutOfRange);
            }
            let purpose =
                format!("wants to set a new password for the account \u{201c}{account}\u{201d}.");
            (PASSWD_RUN_PATH, Elevation::Run(words), purpose)
        }
        SystemTask::ShowAddressing => (
            CONFIGURE_RUN_PATH,
            Elevation::Capture(Vec::new()),
            String::from(SHOW_ADDRESSING_PURPOSE),
        ),
        // The listing, not the interactive session: a captured run's input is
        // closed.
        SystemTask::ShowAccounts => (
            USERS_RUN_PATH,
            Elevation::Capture(alloc::vec![String::from("-l")]),
            String::from(SHOW_ACCOUNTS_PURPOSE),
        ),
        SystemTask::SetClock => (
            DATETIME_RUN_PATH,
            Elevation::Launch,
            String::from(SET_TIME_PURPOSE),
        ),
        // `unmount` is handed the durable root alone, so a volume put under
        // the catalog name meanwhile is not the one ejected; the name only
        // tells the prompt's reader which volume it is.
        SystemTask::Eject(words) => {
            let words = owned(words);
            let [root, name] = words.as_slice() else {
                return Err(Errno::OutOfRange);
            };
            if !is_volume_root(root) || validate_volume_name(name.as_bytes()).is_err() {
                return Err(Errno::OutOfRange);
            }
            let purpose = format!("wants to eject \u{201c}{name}\u{201d}.");
            let run = alloc::vec![String::from("--"), root.clone()];
            (UNMOUNT_RUN_PATH, Elevation::Run(run), purpose)
        }
        // As an eject: `label` is handed the durable root, and the name only
        // tells the prompt's reader which volume it is. The title is a
        // stranger's text, so the prompt shows it as such.
        SystemTask::Retitle(words) => {
            let words = owned(words);
            let [root, title, name] = words.as_slice() else {
                return Err(Errno::OutOfRange);
            };
            if !is_volume_root(root)
                || VolumeTitle::new(title).is_err()
                || validate_volume_name(name.as_bytes()).is_err()
            {
                return Err(Errno::OutOfRange);
            }
            let purpose = if title.is_empty() {
                format!("wants to clear the title of \u{201c}{name}\u{201d}.")
            } else {
                let title = Shown(title);
                format!("wants to rename \u{201c}{name}\u{201d} to \u{201c}{title}\u{201d}.")
            };
            let run = alloc::vec![String::from("--"), root.clone(), title.clone()];
            (LABEL_RUN_PATH, Elevation::Run(run), purpose)
        }
        SystemTask::Service(words) => service_run(&owned(words))?,
    };
    let component = Component::of(task);
    Ok(Request {
        program: String::from(program),
        elevation,
        requester: String::from(component.label()),
        bundle: tairix_appstore::bundle_of_entry(component.run_path()).map(String::from),
        purpose,
        asker: Some(asker),
    })
}

/// What a request's end tells the window that asked, and what it holds for
/// it to take: `None` is a prompt that ran nothing.
#[must_use]
pub fn outcome_of(done: Option<Done>) -> (AuthorisedOutcome, Vec<u8>) {
    match done {
        None => (AuthorisedOutcome::Declined, Vec::new()),
        Some(Done::Ran { exit_code }) => (AuthorisedOutcome::Ran { exit_code }, Vec::new()),
        Some(Done::Launched { .. } | Done::Wired(_)) => (AuthorisedOutcome::Launched, Vec::new()),
        Some(Done::Captured { exit_code, output }) => match u32::try_from(output.len()) {
            Ok(len) if output.len() <= ELEVATE_MAX_OUTPUT => {
                (AuthorisedOutcome::Captured { exit_code, len }, output)
            }
            _ => (AuthorisedOutcome::Overran { exit_code }, Vec::new()),
        },
        Some(Done::Overran { exit_code }) => (AuthorisedOutcome::Overran { exit_code }, Vec::new()),
    }
}

/// The words, owned, as the request hands them on.
fn owned(words: &ElevateWords) -> Vec<String> {
    words.argv().iter().map(String::from).collect()
}

/// `servicectl`'s run turning a service on or off for good, as `words` —
/// the verb, then the service — ask, with what the prompt says it is for.
/// Captured, so a refusal reaches the window in the tool's own words.
fn service_run(words: &[String]) -> Result<(&'static str, Elevation, String), Errno> {
    let [verb, service] = words else {
        return Err(Errno::OutOfRange);
    };
    let act = match verb.as_str() {
        "enable" => "turn on",
        "disable" => "turn off",
        _ => return Err(Errno::OutOfRange),
    };
    if tairix_enrolment::validate_service_name(service).is_err() {
        return Err(Errno::OutOfRange);
    }
    let purpose = format!("wants to {act} the service \u{201c}{service}\u{201d}.");
    let run = alloc::vec![String::from("--"), verb.clone(), service.clone()];
    Ok((SERVICECTL_RUN_PATH, Elevation::Capture(run), purpose))
}

/// The one account `usermod`'s words end with, after the `--` that ends its
/// options.
///
/// The tool takes exactly one operand, so a word before that `--` that is
/// not an option makes it refuse rather than act on another account.
fn account_of(words: &[String]) -> Result<&str, Errno> {
    match words {
        [.., end, account] if end == "--" && tairix_users::valid_username(account) => Ok(account),
        _ => Err(Errno::OutOfRange),
    }
}

/// Whether `spelled` is a volume's root, nothing below it, in the one
/// spelling that root renders as.
fn is_volume_root(spelled: &str) -> bool {
    tairix_path::parse(spelled).is_ok_and(|path| {
        path.volume_id()
            .is_some_and(|id| tairix_path::Path::of_volume(*id) == path)
            && path.to_string() == spelled
    })
}

/// The keys `configure`'s words set, in either form the desktop passes on:
/// bare key and value pairs, or the form Settings stages a change in — an
/// `--expect=<key>=<value>` for each key the pairs set, then `--`, then the
/// pairs. A bare word that `configure` would read as an option is refused.
fn configure_keys(words: &[String]) -> Result<Vec<&str>, Errno> {
    let (expected, pairs) = match words.iter().position(|word| word == "--") {
        Some(end) => (&words[..end], &words[end + 1..]),
        None if words.iter().any(|word| word.starts_with('-')) => return Err(Errno::OutOfRange),
        None => (&words[..0], words),
    };
    if pairs.is_empty() || !pairs.len().is_multiple_of(2) {
        return Err(Errno::OutOfRange);
    }
    let keys: Vec<&str> = pairs.iter().step_by(2).map(String::as_str).collect();
    let mut named: Vec<&str> = Vec::with_capacity(expected.len());
    for word in expected {
        let key = word
            .strip_prefix("--expect=")
            .and_then(|expectation| expectation.split_once('='))
            .map(|(key, _)| key)
            .ok_or(Errno::OutOfRange)?;
        if !keys.contains(&key) || named.contains(&key) {
            return Err(Errno::OutOfRange);
        }
        named.push(key);
    }
    Ok(keys)
}

/// What a configuration change setting `keys` says.
fn configure_purpose(keys: &[&str]) -> &'static str {
    if keys
        .iter()
        .all(|key| tairix_shareconfig::resolve_name(key).is_ok())
    {
        CONFIGURE_SHARING_PURPOSE
    } else if keys.iter().all(|key| is_network_key(key)) {
        CONFIGURE_NETWORK_PURPOSE
    } else {
        CONFIGURE_PURPOSE
    }
}

/// Whether `key` is one of the network's: a machine key of the stack-wide
/// family, or one neither the machine registry nor the shares document
/// holds, which `configure` reads as an interface's.
fn is_network_key(key: &str) -> bool {
    match tairix_sysconfig::Key::from_name(key) {
        Some(key) => key.is_network(),
        None => tairix_shareconfig::resolve_name(key).is_err(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tairix_window::AuthoriseFor;

    fn words(args: &[&str]) -> ElevateWords {
        ElevateWords::new(args).expect("within bounds")
    }

    const ASKER: Asker = Asker::App(AuthoriseFor::Window(9));

    /// A volume's durable root, spelled canonically.
    const ROOT: &str = "id::07070707-0707-0707-0707-070707070707/";

    #[test]
    fn every_task_runs_the_program_that_owns_it_as_its_component() {
        let cases = [
            (
                SystemTask::Configure(words(&["os.loginType", "text"])),
                CONFIGURE_RUN_PATH,
            ),
            (
                SystemTask::ChangeAccount(words(&["--lock", "--", "ada"])),
                USERMOD_RUN_PATH,
            ),
            (
                SystemTask::SetPassword(words(&["--record", "r", "--", "ada"])),
                PASSWD_RUN_PATH,
            ),
            (SystemTask::ShowAddressing, CONFIGURE_RUN_PATH),
            (SystemTask::ShowAccounts, USERS_RUN_PATH),
            (SystemTask::SetClock, DATETIME_RUN_PATH),
            (SystemTask::Eject(words(&[ROOT, "usb1"])), UNMOUNT_RUN_PATH),
            (
                SystemTask::Retitle(words(&[ROOT, "Photos", "usb1"])),
                LABEL_RUN_PATH,
            ),
            (
                SystemTask::Service(words(&["enable", "smbd"])),
                SERVICECTL_RUN_PATH,
            ),
        ];
        for (task, program) in cases {
            let request = request_for(&task, ASKER).expect("a well-formed task");
            let (label, entry) = match Component::of(&task) {
                Component::Settings => (SETTINGS_LABEL, SETTINGS_RUN_PATH),
                Component::Files => (FILES_LABEL, FILES_RUN_PATH),
            };
            assert_eq!(request.program, program);
            assert_eq!(request.requester, label);
            assert_eq!(request.asker, Some(ASKER));
            assert_eq!(
                request.bundle.as_deref(),
                tairix_appstore::bundle_of_entry(entry)
            );
        }
    }

    /// Only the file manager may ask to eject, and an eject from its icon-bar
    /// slot is answered there.
    #[test]
    fn an_eject_is_the_file_managers_and_names_its_volume() {
        let eject = SystemTask::Eject(words(&[ROOT, "usb1"]));
        assert_eq!(Component::of(&eject), Component::Files);
        assert_eq!(Component::Files.bundle_id(), FILES_BUNDLE);
        assert_eq!(
            Component::of(&SystemTask::SetClock).bundle_id(),
            SETTINGS_BUNDLE
        );
        let slot = AuthoriseFor::Slot(tairix_abi::ProcId::from_raw([3; 16]));
        let request = request_for(&eject, Asker::App(slot)).expect("well formed");
        assert_eq!(request.asker, Some(Asker::App(slot)));
        assert_eq!(request.purpose, "wants to eject \u{201c}usb1\u{201d}.");
        assert_eq!(
            request.elevation,
            Elevation::Run(alloc::vec![String::from("--"), String::from(ROOT)])
        );
    }

    /// A retitle is the file manager's, hands `label` the durable root and the
    /// title, and names the volume and the title in the prompt, the title shown
    /// as a stranger's text; an empty title clears it.
    #[test]
    fn a_retitle_is_the_file_managers_and_names_its_volume_and_title() {
        let retitle = SystemTask::Retitle(words(&[ROOT, "Holiday", "usb1"]));
        assert_eq!(Component::of(&retitle), Component::Files);
        let request = request_for(&retitle, ASKER).expect("well formed");
        assert_eq!(
            request.purpose,
            "wants to rename \u{201c}usb1\u{201d} to \u{201c}Holiday\u{201d}."
        );
        let run = |title: &str| {
            Elevation::Run(alloc::vec![
                String::from("--"),
                String::from(ROOT),
                String::from(title)
            ])
        };
        assert_eq!(request.elevation, run("Holiday"));
        let cleared = SystemTask::Retitle(words(&[ROOT, "", "usb1"]));
        let request = request_for(&cleared, ASKER).expect("well formed");
        assert_eq!(
            request.purpose,
            "wants to clear the title of \u{201c}usb1\u{201d}."
        );
        assert_eq!(request.elevation, run(""));
        let disguised = SystemTask::Retitle(words(&[ROOT, "a\u{202e}gpj.exe", "usb1"]));
        let request = request_for(&disguised, ASKER).expect("well formed");
        assert!(
            !request.purpose.contains('\u{202e}'),
            "a title's hidden characters are never shown as themselves"
        );
    }

    /// A retitle naming anything but one volume root, a title no volume could
    /// keep, or a malformed catalog name is refused before any prompt.
    #[test]
    fn a_malformed_retitle_is_refused() {
        let long = "t".repeat(tairix_abi::driver::filesystem::VOLUME_TITLE_MAX + 1);
        for args in [
            &[ROOT, "Title"][..],
            &[ROOT, "Title", "usb1", "extra"],
            &["/Storage/usb1", "Title", "usb1"],
            &[ROOT, "line\nbreak", "usb1"],
            &[ROOT, &long, "usb1"],
            &[ROOT, "Title", "not a name"],
        ] {
            let task = SystemTask::Retitle(words(args));
            assert_eq!(
                request_for(&task, ASKER).err(),
                Some(Errno::OutOfRange),
                "{args:?}"
            );
        }
    }

    /// The root the file manager names a volume by is one an eject takes.
    ///
    /// Regression: the file manager asked by durable root while an eject took
    /// only a catalog name, so every administrator's eject was refused before
    /// the prompt came up.
    #[test]
    fn the_file_managers_root_for_a_volume_is_an_ejects() {
        let root = tairix_browse::mount::volume_root([7; 16]);
        assert_eq!(root, ROOT);
        let eject = SystemTask::Eject(words(&[&root, "usb1"]));
        assert!(request_for(&eject, ASKER).is_ok());
    }

    #[test]
    fn a_task_runs_as_its_program_takes_it() {
        let run = |task| {
            request_for(&task, ASKER)
                .expect("a well-formed task")
                .elevation
        };
        assert_eq!(
            run(SystemTask::Configure(words(&["cache.all", "off"]))),
            Elevation::Run(alloc::vec![String::from("cache.all"), String::from("off")])
        );
        assert_eq!(
            run(SystemTask::ShowAddressing),
            Elevation::Capture(Vec::new())
        );
        assert_eq!(
            run(SystemTask::ShowAccounts),
            Elevation::Capture(alloc::vec![String::from("-l")])
        );
        assert_eq!(run(SystemTask::SetClock), Elevation::Launch);
    }

    #[test]
    fn the_prompt_names_the_account_a_change_acts_on() {
        let change = request_for(
            &SystemTask::ChangeAccount(words(&["--comment", "Ada L", "--", "ada"])),
            ASKER,
        )
        .expect("well formed");
        assert_eq!(
            change.purpose,
            "wants to change the account \u{201c}ada\u{201d}."
        );
        let password = request_for(
            &SystemTask::SetPassword(words(&["--record", "r", "--", "grace"])),
            ASKER,
        )
        .expect("well formed");
        assert_eq!(
            password.purpose,
            "wants to set a new password for the account \u{201c}grace\u{201d}."
        );
    }

    #[test]
    fn a_task_not_in_its_programs_form_is_refused() {
        type Task = fn(ElevateWords) -> SystemTask;
        let (change, password, configure, eject): (Task, Task, Task, Task) = (
            SystemTask::ChangeAccount,
            SystemTask::SetPassword,
            SystemTask::Configure,
            SystemTask::Eject,
        );
        let refused: [(Task, &[&str]); 22] = [
            (change, &["--lock", "ada"]),
            (change, &["--lock", "--", "Ada"]),
            (change, &["--lock", "--", "ad\u{202e}a"]),
            (password, &["--record", "r", "ada"]),
            (password, &["--record", "r", "--", "ada", "grace"]),
            (password, &["--lock", "r", "--", "ada"]),
            (configure, &["cache.all"]),
            (eject, &["--", "usb1"]),
            (eject, &[ROOT]),
            (eject, &["usb1", ROOT]),
            (eject, &[ROOT, "Usb1"]),
            (eject, &[ROOT, "-f"]),
            (eject, &[ROOT, "usb1", "usb2"]),
            (eject, &["-f", ROOT, "usb1"]),
            (eject, &["id::07070707-0707-0707-0707-070707070707", "usb1"]),
            (
                eject,
                &["id::07070707-0707-0707-0707-070707070707/x", "usb1"],
            ),
            (
                eject,
                &["id::0707070A-0707-0707-0707-070707070707/", "usb1"],
            ),
            (eject, &["id::07070707070707070707070707070707/", "usb1"]),
            (eject, &["id::/", "usb1"]),
            (eject, &["id::", "usb1"]),
            (eject, &["/Storage/usb1", "usb1"]),
            (eject, &["usb1:/", "usb1"]),
        ];
        for (task, args) in refused {
            let task = task(words(args));
            assert_eq!(
                request_for(&task, ASKER).map(|_| ()),
                Err(Errno::OutOfRange),
                "{task:?}"
            );
        }
    }

    #[test]
    fn a_change_touching_only_the_network_says_so() {
        let purpose = |pairs: &[&str]| {
            request_for(&SystemTask::Configure(words(pairs)), ASKER)
                .expect("well formed")
                .purpose
        };
        assert_eq!(
            purpose(&["wan.ipv4.method", "dhcp", "net.tcp.ecn", "true"]),
            CONFIGURE_NETWORK_PURPOSE
        );
        assert_eq!(
            purpose(&["wan.ipv4.method", "dhcp", "os.loginType", "text"]),
            CONFIGURE_PURPOSE
        );
        assert_eq!(purpose(&["time.servers", "none"]), CONFIGURE_PURPOSE);
    }

    /// Settings stages each change under the value it last read, so a run
    /// carrying two changes is three words each and the `--` between: the
    /// shape every multi-change Apply takes.
    #[test]
    fn staged_changes_with_their_expectations_are_one_configure_run() {
        let staged = [
            "--expect=wan.ipv4.method=static",
            "--expect=net.tcp.ecn=false",
            "--",
            "wan.ipv4.method",
            "dhcp",
            "net.tcp.ecn",
            "true",
        ];
        let request =
            request_for(&SystemTask::Configure(words(&staged)), ASKER).expect("well formed");
        assert_eq!(request.purpose, CONFIGURE_NETWORK_PURPOSE);
        assert_eq!(
            request.elevation,
            Elevation::Run(staged.iter().map(|word| String::from(*word)).collect())
        );
    }

    #[test]
    fn a_change_to_the_shares_alone_says_so() {
        let purpose = |words_: &[&str]| {
            request_for(&SystemTask::Configure(words(words_)), ASKER)
                .expect("well formed")
                .purpose
        };
        assert_eq!(
            purpose(&[
                "--expect=share.photos.others=",
                "--",
                "share.photos.others",
                "ro"
            ]),
            CONFIGURE_SHARING_PURPOSE
        );
        assert_eq!(
            purpose(&["share.photos.others", "ro", "wan.ipv4.method", "dhcp"]),
            CONFIGURE_PURPOSE
        );
    }

    #[test]
    fn an_expectation_names_a_key_the_change_sets_once() {
        for staged in [
            &["--expect=a.b=1", "--", "a.c", "2"][..],
            &["--expect=a.b=1", "--expect=a.b=1", "--", "a.b", "2"],
            &["--expect=a.b", "--", "a.b", "2"],
            &["--expected=a.b=1", "--", "a.b", "2"],
            &["--expect=a.b=1", "--", "a.b"],
            &["--expect=a.b=1", "--"],
            &["a.b", "-2"],
            &["-a", "b"],
        ] {
            assert_eq!(
                request_for(&SystemTask::Configure(words(staged)), ASKER).map(|_| ()),
                Err(Errno::OutOfRange),
                "{staged:?}"
            );
        }
    }

    #[test]
    fn a_service_is_turned_on_and_off_through_servicectl_with_its_words_captured() {
        let on = request_for(&SystemTask::Service(words(&["enable", "smbd"])), ASKER)
            .expect("well formed");
        assert_eq!(
            on.purpose,
            "wants to turn on the service \u{201c}smbd\u{201d}."
        );
        assert_eq!(
            on.elevation,
            Elevation::Capture(alloc::vec![
                String::from("--"),
                String::from("enable"),
                String::from("smbd")
            ])
        );
        let off = request_for(&SystemTask::Service(words(&["disable", "smbd"])), ASKER)
            .expect("well formed");
        assert_eq!(
            off.purpose,
            "wants to turn off the service \u{201c}smbd\u{201d}."
        );
        for refused in [
            &["start", "smbd"][..],
            &["enable", "Smbd"],
            &["enable", "../smbd"],
            &["enable"],
            &["enable", "smbd", "timed"],
        ] {
            assert_eq!(
                request_for(&SystemTask::Service(words(refused)), ASKER).map(|_| ()),
                Err(Errno::OutOfRange),
                "{refused:?}"
            );
        }
    }

    #[test]
    fn what_was_done_is_told_to_the_window_with_only_a_capture_held() {
        assert_eq!(outcome_of(None), (AuthorisedOutcome::Declined, Vec::new()));
        assert_eq!(
            outcome_of(Some(Done::Ran { exit_code: 2 })),
            (AuthorisedOutcome::Ran { exit_code: 2 }, Vec::new())
        );
        assert_eq!(
            outcome_of(Some(Done::Launched { pid: 40 })),
            (AuthorisedOutcome::Launched, Vec::new())
        );
        let wired = tairix_abi::elevate::WiredLaunch {
            instance: tairix_abi::ProcId::from_raw([7; 16]),
            input: core::num::NonZeroU64::MIN,
            output: core::num::NonZeroU64::MAX,
        };
        assert_eq!(
            outcome_of(Some(Done::Wired(wired))),
            (AuthorisedOutcome::Launched, Vec::new())
        );
        assert_eq!(
            outcome_of(Some(Done::Captured {
                exit_code: 0,
                output: b"ada 1000".to_vec()
            })),
            (
                AuthorisedOutcome::Captured {
                    exit_code: 0,
                    len: 8
                },
                b"ada 1000".to_vec()
            )
        );
        assert_eq!(
            outcome_of(Some(Done::Captured {
                exit_code: 0,
                output: alloc::vec![b'x'; ELEVATE_MAX_OUTPUT + 1]
            })),
            (AuthorisedOutcome::Overran { exit_code: 0 }, Vec::new()),
            "an answer is never longer than the window could be handed"
        );
        assert_eq!(
            outcome_of(Some(Done::Overran { exit_code: 1 })),
            (AuthorisedOutcome::Overran { exit_code: 1 }, Vec::new())
        );
    }
}
