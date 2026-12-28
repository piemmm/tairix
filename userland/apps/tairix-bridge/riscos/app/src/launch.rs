//! What a launch runs in its session (`plans/RISCOS-EMULATOR.md` §14 RO32,
//! decision 16): the `!Boot` of each application it boots, then what it
//! runs — an application after its own `!Boot`, by its `!Run`, or a document
//! after its claimant's `!Boot`, by what that set. Each `!Boot` is waited
//! for, so what it sets is set before the next line reads it, runs once per
//! session ([`crate::launches`]), and runs as its programs have it; what the
//! launch runs, as the user chose. A machine boots nothing: it runs its one
//! program as the machine does, a document by its claimant's `!Run`. An
//! isolated session is handed the documents folder's
//! boot resources besides, in the order HostFS lists them.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::fs::{RISCOS_BOOT_FILE, RISCOS_RUN_FILE};
use tairix_abi::window_ipc::{RiscOsChoices, RiscOsColours, RiscOsProfile};
use tairix_fsmeta::preset::acorn;
use tairix_riscos_filing::boot::RUN;
use tairix_riscos_kernel::desktop::Depth;
use tairix_riscos_kernel::machine::Machine;
use tairix_riscos_kernel::memory::Bits;
use tairix_riscos_kernel::Choices;
use tairix_riscos_session::protocol::Platform;

/// An application folder as its session holds it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Rooted {
    /// Its disc's name.
    pub disc: Vec<u8>,
    /// Its leaf in the disc's root.
    pub leaf: Vec<u8>,
    /// It holds a `!Boot`.
    pub boots: bool,
}

/// What a launch runs last.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Runs<'a> {
    /// An application, by its `!Run`.
    Application(&'a Rooted),
    /// A file, by its whole name, as `*Run` runs it.
    File {
        /// Its whole name.
        name: &'a [u8],
        /// The application claiming it, where one does.
        claimant: Option<&'a Rooted>,
    },
}

/// One line a launch runs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Line {
    /// The command line.
    pub text: Vec<u8>,
    /// The disc whose `!Boot` it runs, which the lines after it wait for;
    /// none for what the launch runs.
    pub boots: Option<Vec<u8>>,
    /// What the user chose for its programs.
    pub chosen: Choices,
}

/// The lines a launch runs: the `!Boot` of each of `booted`, then what
/// `runs` as was `chosen` for it, after its own `!Boot` or its claimant's. A
/// `machine` runs only that last line, a document by its claimant's `!Run`.
/// `None` where there was no memory for them.
#[must_use]
pub fn lines(
    booted: &[Rooted],
    runs: Runs<'_>,
    machine: bool,
    chosen: Choices,
) -> Option<Vec<Line>> {
    let mut lines = Vec::new();
    if !tairix_util::fallible::reserve(&mut lines, booted.len() + 2) {
        return None;
    }
    let boot = |lines: &mut Vec<Line>, rooted: &Rooted| {
        if !machine && rooted.boots {
            lines.push(Line {
                text: run_in(rooted, RISCOS_BOOT_FILE, b"")?,
                boots: Some(tairix_util::fallible::copied(&rooted.disc)?),
                chosen: Choices::NONE,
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
            run_in(rooted, RISCOS_RUN_FILE, b"")?
        }
        Runs::File {
            name,
            claimant: Some(claimant),
        } if machine => run_in(claimant, RISCOS_RUN_FILE, name)?,
        Runs::File { name, claimant } => {
            if let Some(claimant) = claimant {
                boot(&mut lines, claimant)?;
            }
            tairix_util::fallible::joined(&[RUN, name])?
        }
    };
    lines.push(Line {
        text: last,
        boots: None,
        chosen: if machine { Choices::NONE } else { chosen },
    });
    Some(lines)
}

/// `Run HostFS::<disc>.$.<folder>.<file>`, then `parameters` where there
/// are any.
fn run_in(rooted: &Rooted, file: &str, parameters: &[u8]) -> Option<Vec<u8>> {
    let gap: &[u8] = if parameters.is_empty() { b"" } else { b" " };
    tairix_util::fallible::joined(&[
        RUN,
        tairix_riscos_filing::hostfs::NAME.as_bytes(),
        b"::",
        &rooted.disc,
        b".$.",
        &rooted.leaf,
        b".",
        file.as_bytes(),
        gap,
        parameters,
    ])
}

/// What the user's `choices` come to for the programs of a session outside
/// machine mode: none of what each has of its own.
#[must_use]
pub const fn chosen(choices: RiscOsChoices) -> Choices {
    Choices {
        profile: match choices.profile {
            RiscOsProfile::Declared => None,
            RiscOsProfile::Bits26 => Some(Bits::Bit26),
            RiscOsProfile::Bits32 => Some(Bits::Bit32),
        },
        depth: match choices.colours {
            RiscOsColours::Automatic => None,
            RiscOsColours::Sixteen => Some(Depth::Bits4),
            RiscOsColours::TwoHundredAndFiftySix => Some(Depth::Bits8),
            RiscOsColours::Millions => Some(Depth::Bits32),
        },
    }
}

/// What a session is made as for its first launch, whose programs run on
/// `profile`: machine mode's `machine`; RISC OS 5's own layout for an
/// `isolated` session whose launch was chosen 32-bit, its layout fixed
/// before any of its programs has declared anything; else the layout 26-bit
/// code shares.
#[must_use]
pub const fn platform(machine: Option<Machine>, isolated: bool, profile: Option<Bits>) -> Platform {
    match (machine, profile) {
        (Some(machine), _) => Platform::Machine(machine),
        (None, Some(Bits::Bit32)) if isolated => Platform::Bits32,
        (None, _) => Platform::Shared,
    }
}

/// The applications among `folders`, the directories of a `!Boot.Resources`
/// by their TAIRiX names, in the order HostFS lists them, which is
/// `FileCore`'s: the first `most`, and how many more were left out. A name
/// RISC OS could not hold is none of them. Each name is crossed to its RISC
/// OS leaf once. `None` where there was no memory to order them.
#[must_use]
pub fn boot_resources<T>(
    folders: Vec<T>,
    name: impl Fn(&T) -> &str,
    most: usize,
) -> Option<(Vec<T>, usize)> {
    let mut listed = Vec::new();
    if !tairix_util::fallible::reserve(&mut listed, folders.len()) {
        return None;
    }
    for folder in folders {
        let Some(leaf) = acorn::listed_as(name(&folder)) else {
            continue;
        };
        if leaf.as_bytes().first() == Some(&b'!') {
            listed.push((leaf, folder));
        }
    }
    listed.sort_unstable_by(|(left, a), (right, b)| {
        acorn::name_order(left.as_bytes(), right.as_bytes()).then_with(|| name(a).cmp(name(b)))
    });
    let left_out = listed.len().saturating_sub(most);
    listed.truncate(most);
    let mut chosen = Vec::new();
    if !tairix_util::fallible::reserve(&mut chosen, listed.len()) {
        return None;
    }
    chosen.extend(listed.into_iter().map(|(_, folder)| folder));
    Some((chosen, left_out))
}

/// What a session is told of the boot resources it was not handed: `count`
/// left out, and the first that could not be handed, its name and why,
/// where one could not; none where none was.
#[must_use]
pub fn left_out(count: usize, failed: Option<(&str, &str)>) -> Option<String> {
    Some(match (count, failed) {
        (0, _) => return None,
        (1, Some((name, why))) => format!("{name} was left out: {why}"),
        (count, Some((name, why))) => format!("{count} were left out, among them {name}: {why}"),
        (1, None) => String::from("1 was left out"),
        (count, None) => format!("{count} were left out"),
    })
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::*;

    fn rooted(name: &[u8], boots: bool) -> Rooted {
        Rooted {
            disc: name.to_vec(),
            leaf: name.to_vec(),
            boots,
        }
    }

    fn texts(lines: &[Line]) -> Vec<&[u8]> {
        lines.iter().map(|line| line.text.as_slice()).collect()
    }

    const CHOSEN: Choices = Choices {
        profile: Some(Bits::Bit32),
        depth: Some(Depth::Bits8),
    };

    #[test]
    fn each_boot_is_waited_for_before_the_application_runs_as_was_chosen() {
        let fonts = rooted(b"!Fonts", true);
        let edit = rooted(b"!Edit", true);
        let lines = lines(&[fonts], Runs::Application(&edit), false, CHOSEN).expect("room");
        assert_eq!(
            texts(&lines),
            [
                &b"Run HostFS::!Fonts.$.!Fonts.!Boot"[..],
                b"Run HostFS::!Edit.$.!Edit.!Boot",
                b"Run HostFS::!Edit.$.!Edit.!Run",
            ]
        );
        assert_eq!(
            lines
                .iter()
                .map(|line| (line.boots.as_deref(), line.chosen))
                .collect::<Vec<_>>(),
            [
                (Some(&b"!Fonts"[..]), Choices::NONE),
                (Some(&b"!Edit"[..]), Choices::NONE),
                (None, CHOSEN)
            ],
            "each !Boot names its disc, and runs as its programs have it"
        );
    }

    #[test]
    fn a_folder_with_no_boot_runs_its_run_alone() {
        let silent = rooted(b"!Zarch", false);
        let silent = Runs::Application(&silent);
        let lines = lines(&[], silent, false, Choices::NONE).expect("room");
        assert_eq!(texts(&lines), [&b"Run HostFS::!Zarch.$.!Zarch.!Run"[..]]);
    }

    /// A document runs after its claimant's `!Boot`, by what that set; in a
    /// machine, which boots nothing, by its claimant's `!Run`, so a document
    /// run again there runs the program that stopped.
    #[test]
    fn a_document_runs_by_its_claimant_s_boot_and_in_a_machine_by_its_run() {
        let fonts = rooted(b"!Fonts", true);
        let edit = rooted(b"!Edit", true);
        let letter = &b"HostFS::Transfer.$.1.Letter"[..];
        let claimed = Runs::File {
            name: letter,
            claimant: Some(&edit),
        };
        let booted = lines(core::slice::from_ref(&fonts), claimed, false, CHOSEN).expect("room");
        assert_eq!(
            texts(&booted),
            [
                &b"Run HostFS::!Fonts.$.!Fonts.!Boot"[..],
                b"Run HostFS::!Edit.$.!Edit.!Boot",
                b"Run HostFS::Transfer.$.1.Letter",
            ]
        );
        assert_eq!(booted[2].chosen, CHOSEN, "for its claimant");
        assert_eq!(
            lines(&[fonts], claimed, true, CHOSEN).expect("room"),
            [Line {
                text: b"Run HostFS::!Edit.$.!Edit.!Run HostFS::Transfer.$.1.Letter".to_vec(),
                boots: None,
                chosen: Choices::NONE,
            }],
            "a machine boots nothing, and runs its program as it does any"
        );
        let unclaimed = Runs::File {
            name: letter,
            claimant: None,
        };
        assert_eq!(
            texts(&lines(&[], unclaimed, true, Choices::NONE).expect("room")),
            [&b"Run HostFS::Transfer.$.1.Letter"[..]]
        );
    }

    #[test]
    fn only_an_isolated_launch_chosen_32_bit_is_made_in_risc_os_5_s_layout() {
        assert_eq!(
            platform(Some(Machine::Archimedes), true, Some(Bits::Bit32)),
            Platform::Machine(Machine::Archimedes)
        );
        assert_eq!(platform(None, true, Some(Bits::Bit32)), Platform::Bits32);
        for (isolated, profile) in [
            (false, Some(Bits::Bit32)),
            (true, Some(Bits::Bit26)),
            (true, None),
        ] {
            assert_eq!(
                platform(None, isolated, profile),
                Platform::Shared,
                "{isolated} {profile:?}"
            );
        }
    }

    #[test]
    fn what_the_user_chose_is_what_the_programs_are_told() {
        assert_eq!(chosen(RiscOsChoices::default()), Choices::NONE);
        for (profile, bits) in [
            (RiscOsProfile::Bits26, Bits::Bit26),
            (RiscOsProfile::Bits32, Bits::Bit32),
        ] {
            for (colours, depth) in [
                (RiscOsColours::Sixteen, Depth::Bits4),
                (RiscOsColours::TwoHundredAndFiftySix, Depth::Bits8),
                (RiscOsColours::Millions, Depth::Bits32),
            ] {
                let choices = RiscOsChoices {
                    profile,
                    colours,
                    ..RiscOsChoices::default()
                };
                let told = Choices {
                    profile: Some(bits),
                    depth: Some(depth),
                };
                assert_eq!(chosen(choices), told);
            }
        }
    }

    /// `_` falls after the letters through `FileCore`'s upper case, where a
    /// lower case fold would put it before them.
    #[test]
    fn boot_resources_are_the_applications_in_filecore_s_order_the_rest_counted() {
        let folders = vec!["!_Tools", "Loose", "!apps", "!Fonts", "!Cr\u{7}sh", "!Zap"];
        let (chosen, left_out) = boot_resources(folders.clone(), |name| *name, 3).expect("room");
        assert_eq!(chosen, ["!apps", "!Fonts", "!Zap"]);
        assert_eq!(left_out, 1, "past the most");
        let (all, none) = boot_resources(folders, |name| *name, 8).expect("room");
        assert_eq!(all, ["!apps", "!Fonts", "!Zap", "!_Tools"]);
        assert_eq!(none, 0);
    }

    /// Each folder's name is crossed to its RISC OS leaf once, however often
    /// the sort compares it.
    #[test]
    fn each_boot_resource_s_name_is_crossed_once_for_its_order() {
        let names: Vec<String> = (0..64).rev().map(|n| format!("!App{n:02}")).collect();
        let folders: Vec<&str> = names.iter().map(String::as_str).collect();
        let crossed = core::cell::Cell::new(0_usize);
        let (chosen, left_out) = boot_resources(
            folders,
            |folder| {
                crossed.set(crossed.get() + 1);
                *folder
            },
            4,
        )
        .expect("room");
        assert_eq!(crossed.get(), names.len());
        assert_eq!(chosen, ["!App00", "!App01", "!App02", "!App03"]);
        assert_eq!(left_out, 60);
    }

    #[test]
    fn the_boot_resources_left_out_are_counted_beside_the_first_that_failed() {
        assert_eq!(left_out(0, None), None);
        assert_eq!(left_out(1, None).as_deref(), Some("1 was left out"));
        assert_eq!(left_out(3, None).as_deref(), Some("3 were left out"));
        let failed = Some(("!Fonts", "it could not be taken"));
        assert_eq!(
            left_out(1, failed).as_deref(),
            Some("!Fonts was left out: it could not be taken")
        );
        assert_eq!(
            left_out(4, failed).as_deref(),
            Some("4 were left out, among them !Fonts: it could not be taken")
        );
    }
}
