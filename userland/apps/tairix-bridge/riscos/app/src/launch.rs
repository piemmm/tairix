//! What a launch runs in its session (`plans/RISCOS-EMULATOR.md` §14 RO32,
//! decision 16): each application handed over to be booted has its `!Boot`
//! run as it is handed to the session, the application launched has its own
//! run once per session before its `!Run`, and a document is run with what
//! its claimant's `!Boot` set. Each `!Boot` is waited for, so what it sets is
//! set before the next line reads it, and runs on what its programs declare;
//! what the launch runs, on the profile the user chose. A machine runs its
//! one program on its own profile and nothing else.

use alloc::vec::Vec;

use tairix_abi::fs::{RISCOS_BOOT_FILE, RISCOS_RUN_FILE};
use tairix_riscos_kernel::memory::Bits;

/// An application folder as its session holds it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Rooted {
    /// Its disc's name.
    pub disc: Vec<u8>,
    /// The session was handed it with this launch, not before.
    pub added: bool,
    /// It holds a `!Boot`.
    pub boots: bool,
}

/// What a launch runs last.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Runs<'a> {
    /// An application, by its `!Run`.
    Application(&'a Rooted),
    /// A file, by its whole name, as `*Run` runs it.
    File(&'a [u8]),
}

/// One line a launch runs.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Line {
    /// The command line.
    pub text: Vec<u8>,
    /// The lines after it wait for its task to end.
    pub waits: bool,
    /// The profile its programs run on whatever they declare, none for each
    /// its own.
    pub profile: Option<Bits>,
}

/// The lines a launch runs: `booted`'s `!Boot`s, then what `runs` on
/// `profile`, only that last line in a `machine`. `None` where there was no
/// memory for them.
#[must_use]
pub fn lines(
    booted: &[Rooted],
    runs: Runs<'_>,
    machine: bool,
    profile: Option<Bits>,
) -> Option<Vec<Line>> {
    let mut lines = Vec::new();
    if !tairix_util::fallible::reserve(&mut lines, booted.len() + 2) {
        return None;
    }
    let boot = |lines: &mut Vec<Line>, rooted: &Rooted| {
        if !machine && rooted.added && rooted.boots {
            lines.push(Line {
                text: run_in(&rooted.disc, RISCOS_BOOT_FILE)?,
                waits: true,
                profile: None,
            });
        }
        Some(())
    };
    for rooted in booted {
        boot(&mut lines, rooted)?;
    }
    let last = match runs {
        Runs::Application(rooted) => {
            boot(&mut lines, rooted)?;
            run_in(&rooted.disc, RISCOS_RUN_FILE)?
        }
        Runs::File(name) => tairix_util::fallible::joined(&[RUN, name])?,
    };
    lines.push(Line {
        text: last,
        waits: false,
        profile: profile.filter(|_| !machine),
    });
    Some(lines)
}

/// What a file is run with.
pub const RUN: &[u8] = b"Run ";

/// `Run HostFS::<disc>.$.<leaf>`.
fn run_in(disc: &[u8], leaf: &str) -> Option<Vec<u8>> {
    tairix_util::fallible::joined(&[
        RUN,
        tairix_riscos_filing::hostfs::NAME.as_bytes(),
        b"::",
        disc,
        b".$.",
        leaf.as_bytes(),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rooted(disc: &[u8], added: bool, boots: bool) -> Rooted {
        Rooted {
            disc: disc.to_vec(),
            added,
            boots,
        }
    }

    #[test]
    fn each_boot_is_waited_for_before_the_application_runs_on_its_chosen_profile() {
        let fonts = rooted(b"!Fonts", true, true);
        let edit = rooted(b"!Edit", true, true);
        let lines =
            lines(&[fonts], Runs::Application(&edit), false, Some(Bits::Bit32)).expect("room");
        let texts: Vec<&[u8]> = lines.iter().map(|line| line.text.as_slice()).collect();
        assert_eq!(
            texts,
            [
                &b"Run HostFS::!Fonts.$.!Boot"[..],
                b"Run HostFS::!Edit.$.!Boot",
                b"Run HostFS::!Edit.$.!Run",
            ]
        );
        assert_eq!(
            lines
                .iter()
                .map(|line| (line.waits, line.profile))
                .collect::<Vec<_>>(),
            [(true, None), (true, None), (false, Some(Bits::Bit32))],
            "a !Boot runs on what its programs declare"
        );
    }

    #[test]
    fn a_boot_runs_once_per_session_and_a_machine_runs_its_one_program() {
        let held = rooted(b"!Fonts", false, true);
        let silent = rooted(b"!Zarch", true, false);
        let texts = lines(&[held], Runs::Application(&silent), false, None)
            .expect("room")
            .into_iter()
            .map(|line| line.text)
            .collect::<Vec<_>>();
        assert_eq!(texts, [b"Run HostFS::!Zarch.$.!Run".to_vec()]);
        let fonts = rooted(b"!Fonts", true, true);
        let booted = lines(
            &[fonts],
            Runs::File(b"HostFS::Transfer.$.1.Letter"),
            true,
            Some(Bits::Bit32),
        )
        .expect("room");
        assert_eq!(
            booted,
            [Line {
                text: b"Run HostFS::Transfer.$.1.Letter".to_vec(),
                waits: false,
                profile: None,
            }],
            "a machine boots nothing, and runs on its own profile"
        );
    }
}
