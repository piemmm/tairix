//! The `elevate` builtin: run one program as another account
//! (`plans/CAPABILITY_USE.md` CU5).
//!
//! `elevate <user> <program> [argument ...]` prompts for `<user>`'s password
//! (terminal echo off), posts the request to this console's login supervisor
//! through the injected [`Elevator`](crate::host::Elevator) seam, and blocks
//! until the re-authenticated command has run to completion as that account;
//! its exit code becomes the builtin's status (`$?`). Arguments after the
//! program are handed to it verbatim, which is what lets an operator run the
//! tool that owns a store with one change — `elevate root
//! /System/Commands/configure.app/Run os.loginType text` — rather than only
//! being able to start it. The shell holds **no**
//! elevation authority of its own: the supervisor re-authenticates the
//! offered credentials and the kernel derives the elevated child's
//! capability set exactly as at login, so the builtin only asks — it can
//! never grant. A refusal is indistinguishable between a wrong password, an
//! unknown account, and a locked account (the supervisor audits the cause,
//! never discloses it).
//!
//! It is a builtin, not an external program, because the password prompt
//! must own the shell's controlling terminal (echo off on the shell's own
//! streams) and the result must land in `$?` without a job-table detour —
//! the same reason `ulimit` lives in-process.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::account::MAX_PASSWORD_LEN;
use tairix_util::secret::{wipe, SecretRefusal};

use crate::builtin::BuiltinContext;
use crate::host::Denied;
use tairix_util::quote::quote_if_needed;

/// Status returned when the builtin is used incorrectly or refused.
const USAGE_ERROR: i32 = 1;

/// The usage line a misuse is reported with.
const USAGE: &str = "usage: elevate <user> <program> [argument ...]\n";

/// Run `elevate <user> <program>`.
///
/// The password buffer is stack-held and zeroed on **every** path out — it
/// carries a credential, and secret hygiene is the holder's job.
pub(crate) fn elevate(ctx: &mut BuiltinContext<'_>, args: &[String]) -> i32 {
    let [username, program, rest @ ..] = args else {
        ctx.console.write_stderr(USAGE);
        return USAGE_ERROR;
    };
    if username.is_empty() || program.is_empty() {
        ctx.console.write_stderr(USAGE);
        return USAGE_ERROR;
    }
    let operands: Vec<&str> = rest.iter().map(String::as_str).collect();

    let prompt = format!(
        "Password for {username}: ",
        username = quote_if_needed(username)
    );
    let mut secret = [0u8; MAX_PASSWORD_LEN];
    // An empty password is offered as-is: whether it verifies is the
    // supervisor's decision, not a spelling the shell pre-judges.
    let result = ctx
        .elevator
        .read_secret(&prompt, &mut secret)
        .and_then(|len| core::str::from_utf8(&secret[..len]).map_err(|_| SecretRefusal::NotText))
        .map(|password| ctx.elevator.elevate(username, password, program, &operands));
    wipe(&mut secret);

    match result {
        Err(why) => {
            ctx.console
                .write_stderr(&format!("elevate: no password was read: {why}\n"));
            USAGE_ERROR
        }
        Ok(Ok(exit_code)) => exit_code,
        Ok(Err(Denied::Cooling(retry_after))) => {
            ctx.console.write_stderr(&format!(
                "elevate: too many attempts for {username}; try again in {} s\n",
                retry_after.secs_rounded_up(),
                username = quote_if_needed(username)
            ));
            USAGE_ERROR
        }
        Ok(Err(Denied::Refused(err))) => {
            ctx.console.write_stderr(&format!("elevate: {err}\n"));
            USAGE_ERROR
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::host::{Denied, Elevator};
    use crate::test_support::Fixture;
    use alloc::string::{String, ToString};
    use alloc::vec::Vec;
    use core::cell::RefCell;
    use tairix_abi::Errno;
    use tairix_util::secret::SecretRefusal;

    /// One posted request: the account, the offered secret, the program,
    /// and the arguments it was to be handed.
    type Posted = (String, String, String, Vec<String>);

    /// An in-memory [`Elevator`]: scripted secret input, recorded calls,
    /// scripted outcome.
    struct ScriptedElevator {
        secret: &'static str,
        secret_result: Result<(), SecretRefusal>,
        outcome: Result<i32, Denied>,
        prompts: RefCell<Vec<String>>,
        calls: RefCell<Vec<Posted>>,
    }

    impl ScriptedElevator {
        fn new(secret: &'static str, outcome: Result<i32, Denied>) -> Self {
            Self {
                secret,
                secret_result: Ok(()),
                outcome,
                prompts: RefCell::new(Vec::new()),
                calls: RefCell::new(Vec::new()),
            }
        }

        fn failing_read(err: SecretRefusal) -> Self {
            Self {
                secret: "",
                secret_result: Err(err),
                outcome: Ok(0),
                prompts: RefCell::new(Vec::new()),
                calls: RefCell::new(Vec::new()),
            }
        }
    }

    impl Elevator for ScriptedElevator {
        fn read_secret(&self, prompt: &str, buf: &mut [u8]) -> Result<usize, SecretRefusal> {
            self.prompts.borrow_mut().push(prompt.to_string());
            self.secret_result?;
            let bytes = self.secret.as_bytes();
            buf[..bytes.len()].copy_from_slice(bytes);
            Ok(bytes.len())
        }

        fn elevate(
            &self,
            username: &str,
            password: &str,
            program: &str,
            args: &[&str],
        ) -> Result<i32, Denied> {
            self.calls.borrow_mut().push((
                username.to_string(),
                password.to_string(),
                program.to_string(),
                args.iter().map(ToString::to_string).collect(),
            ));
            self.outcome
        }
    }

    #[test]
    fn elevate_prompts_posts_and_returns_the_exit_code() {
        let elevator = ScriptedElevator::new("hunter2", Ok(42));
        let mut fixture = Fixture::with_elevator(&elevator);
        let status = fixture.run(&["elevate", "root", "/System/Applications/Tool.app/Run"]);
        assert_eq!(status, Some(42));
        assert_eq!(
            elevator.prompts.borrow().as_slice(),
            ["Password for root: "]
        );
        assert_eq!(
            elevator.calls.borrow().as_slice(),
            &[(
                "root".to_string(),
                "hunter2".to_string(),
                "/System/Applications/Tool.app/Run".to_string(),
                Vec::new(),
            )]
        );
    }

    #[test]
    fn operands_after_the_program_are_posted_as_its_arguments() {
        // What makes the shell and the desktop the same writer: an operator
        // can run the tool that owns a store with the one change they want.
        let elevator = ScriptedElevator::new("hunter2", Ok(0));
        let mut fixture = Fixture::with_elevator(&elevator);
        let status = fixture.run(&[
            "elevate",
            "root",
            "/System/Commands/configure.app/Run",
            "os.loginType",
            "text",
        ]);
        assert_eq!(status, Some(0));
        assert_eq!(
            elevator.calls.borrow().as_slice(),
            &[(
                "root".to_string(),
                "hunter2".to_string(),
                "/System/Commands/configure.app/Run".to_string(),
                alloc::vec!["os.loginType".to_string(), "text".to_string()],
            )]
        );
    }

    #[test]
    fn a_vector_past_the_protocols_bounds_is_reported_not_truncated() {
        // The seam refuses it; the builtin states the refusal and changes
        // nothing, rather than posting a shortened command.
        let elevator =
            ScriptedElevator::new("hunter2", Err(Denied::Refused(Errno::LengthOutOfRange)));
        let mut fixture = Fixture::with_elevator(&elevator);
        assert_eq!(fixture.run(&["elevate", "root", "/p", "a", "b"]), Some(1));
        assert!(fixture.console.stderr().contains("elevate:"));
    }

    #[test]
    fn a_refusal_is_reported_and_fails_the_builtin() {
        let elevator =
            ScriptedElevator::new("wrong", Err(Denied::Refused(Errno::PermissionDenied)));
        let mut fixture = Fixture::with_elevator(&elevator);
        let status = fixture.run(&["elevate", "root", "/System/Applications/Tool.app/Run"]);
        assert_eq!(status, Some(1));
        assert!(fixture.console.stderr().contains("elevate:"));
    }

    #[test]
    fn a_cooling_account_is_told_how_long_to_wait() {
        let elevator = ScriptedElevator::new(
            "hunter2",
            Err(Denied::Cooling(tairix_abi::time::Duration64::from_nanos(
                11_000_000_001,
            ))),
        );
        let mut fixture = Fixture::with_elevator(&elevator);
        let status = fixture.run(&["elevate", "root", "/System/Applications/Tool.app/Run"]);
        assert_eq!(status, Some(1));
        assert!(
            fixture
                .console
                .stderr()
                .contains("elevate: too many attempts for root; try again in 12 s"),
            "{}",
            fixture.console.stderr()
        );
    }

    #[test]
    fn a_failed_secret_read_never_posts() {
        let elevator =
            ScriptedElevator::failing_read(SecretRefusal::NoTerminal(Errno::PermissionDenied));
        let mut fixture = Fixture::with_elevator(&elevator);
        let status = fixture.run(&["elevate", "root", "/System/Applications/Tool.app/Run"]);
        assert_eq!(status, Some(1));
        assert!(elevator.calls.borrow().is_empty());
    }

    #[test]
    fn usage_errors_fail_closed_without_prompting() {
        let elevator = ScriptedElevator::new("unused", Ok(0));
        let mut fixture = Fixture::with_elevator(&elevator);
        assert_eq!(fixture.run(&["elevate"]), Some(1));
        assert_eq!(fixture.run(&["elevate", "root"]), Some(1));
        assert_eq!(fixture.run(&["elevate", "", "/p"]), Some(1));
        assert_eq!(fixture.run(&["elevate", "root", ""]), Some(1));
        assert!(elevator.calls.borrow().is_empty());
    }

    #[test]
    fn the_default_seam_fails_closed() {
        let mut fixture = Fixture::new();
        let status = fixture.run(&["elevate", "root", "/p"]);
        assert_eq!(status, Some(1));
        assert!(fixture.console.stderr().contains("elevate:"));
    }

    #[test]
    fn the_prompt_and_a_cooling_refusal_quote_the_account_name() {
        let elevator = ScriptedElevator::new(
            "hunter2",
            Err(Denied::Cooling(tairix_abi::time::Duration64::from_nanos(1))),
        );
        let mut fixture = Fixture::with_elevator(&elevator);
        assert_eq!(fixture.run(&["elevate", "ro ot", "/p"]), Some(1));
        assert_eq!(
            fixture.console.stdout(),
            "",
            "nothing of it on standard output"
        );
        assert_eq!(
            elevator.prompts.borrow().as_slice(),
            ["Password for 'ro ot': "]
        );
        assert_eq!(
            fixture.console.stderr(),
            "elevate: too many attempts for 'ro ot'; try again in 1 s\n"
        );
    }
}
