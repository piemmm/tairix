use super::*;
use alloc::string::ToString;
use tairix_abi::CapabilityId;
use tairix_useradmin::listing::Listing;
use tairix_useradmin::Account;

use crate::accounts::OwnAccount;

const DOC: &str = "\
share.photos.name Family Photos
share.photos.path /Users/ada/Home/Pictures
share.photos.user.1001 ro
share.photos.group.1000 rw
share.photos.others none
share.music.name Music
share.music.path /Storage/backup/Music
";

fn doc() -> SharesDoc {
    SharesDoc {
        config: Some(SharesConfig::parse(DOC).expect("parses")),
        unreadable: false,
    }
}

fn person(name: &str, uid: u32, smb_sign_in: SmbSignInState) -> Account {
    Account {
        username: String::from(name),
        uid,
        primary_gid: 1000,
        supplementary_gids: Vec::new(),
        display_name: String::new(),
        home: alloc::format!("/Users/{name}"),
        shell: String::from("/System/Commands/elsh.app/Run"),
        grants: alloc::vec![CapabilityId::FS_ACCESS],
        state: AccountStateCode::Active,
        smb_sign_in,
    }
}

fn accounts(roster: Roster) -> AccountFacts {
    AccountFacts {
        own: OwnAccount::default(),
        users: Some(alloc::vec![
            (0, "system".to_string()),
            (1000, "ada".to_string()),
            (1001, "bob".to_string()),
            (1002, "cy".to_string()),
        ]),
        groups: Some(alloc::vec![
            (100, "storage".to_string()),
            (1000, "family".to_string()),
            (1001, "friends".to_string()),
        ]),
        roster,
    }
}

fn listed() -> Roster {
    let mut daemon = person("devmgr", 20, SmbSignInState::Unavailable);
    daemon.state = AccountStateCode::NoLogin;
    Roster::Listed(Listing {
        accounts: alloc::vec![
            person("ada", 1000, SmbSignInState::Ready),
            daemon,
            person("bob", 1001, SmbSignInState::Off),
            person("cy", 1002, SmbSignInState::Unavailable),
        ],
        groups: Vec::new(),
    })
}

fn view<'a>(held: Held<'a>, accounts: &'a AccountFacts) -> View<'a> {
    View { held, accounts }
}

fn held<'a>(doc: &'a SharesDoc, edits: &'a [ShareEdit]) -> Held<'a> {
    Held {
        doc,
        edits,
        sign_in: None,
        machine: Some("studio"),
    }
}

fn labels(group: &FieldGroup) -> Vec<&str> {
    group.rows().iter().map(FieldRow::label).collect()
}

fn edit(id: &str, key: ShareKey, value: &str) -> ShareEdit {
    ShareEdit {
        id: String::from(id),
        key,
        value: String::from(value),
    }
}

#[test]
fn staging_replaces_an_edit_to_the_same_key_and_drops_one_the_document_holds() {
    let config = SharesConfig::parse(DOC).expect("parses");
    let mut edits = Vec::new();
    stage(&mut edits, &config, "photos", ShareKey::Others, "ro");
    stage(&mut edits, &config, "photos", ShareKey::Others, "rw");
    assert_eq!(edits, alloc::vec![edit("photos", ShareKey::Others, "rw")]);
    stage(&mut edits, &config, "photos", ShareKey::Others, "none");
    assert!(edits.is_empty(), "the document already says it");
}

#[test]
fn the_pane_shows_the_document_with_its_edits_applied_or_why_they_cannot_be() {
    let doc = doc();
    let facts = accounts(Roster::Unasked);
    let edits = [edit("photos", ShareKey::User(1002), "rw")];
    let (plates, owners) = groups(view(held(&doc, &edits), &facts));
    assert_eq!(plates[0].caption(), "Family Photos");
    assert_eq!(
        labels(&plates[0]),
        [
            "Folder",
            "bob",
            "cy",
            "family (group)",
            "Everyone else",
            "Add account or group",
            ""
        ],
        "every account, then every group, then everyone else"
    );
    assert_eq!(owners[0][0], ShareRow::Folder { share: 0 });
    assert_eq!(
        owners[0][2],
        ShareRow::Access {
            share: 0,
            key: ShareKey::User(1002)
        }
    );
    let FieldControl::Combo(added) = plates[0].rows()[2].control() else {
        panic!("an access row is a list");
    };
    assert_eq!(added.selected_text(), Some("Read & Write"));
    assert_eq!(plates[1].caption(), "Music");
    assert_eq!(plates[2].caption(), "SHARE A FOLDER");
    assert_eq!(
        plates[2].footnote().map(|note| note.starts_with("A share")),
        Some(true)
    );

    // A share left with a folder and no name does not hold together.
    let broken = [edit("music", ShareKey::Name, "")];
    let (plates, _) = groups(view(held(&doc, &broken), &facts));
    assert_eq!(plates[1].caption(), "Music", "the document as it stands");
    assert!(plates[2]
        .footnote()
        .is_some_and(|note| note.starts_with("These changes cannot be applied")));
}

#[test]
fn a_share_staged_for_removal_offers_to_keep_it() {
    let doc = doc();
    let facts = accounts(Roster::Unasked);
    let removed = [
        edit("music", ShareKey::Name, ""),
        edit("music", ShareKey::Path, ""),
    ];
    let (plates, owners) = groups(view(held(&doc, &removed), &facts));
    assert_eq!(plates[1].caption(), "Music");
    assert_eq!(
        owners[1],
        [ShareRow::Statement, ShareRow::Keep { share: 1 }]
    );
    assert_eq!(plates[2].caption(), "SHARE A FOLDER");
}

#[test]
fn an_unread_document_says_so_and_offers_nothing_to_change() {
    let facts = accounts(Roster::Unasked);
    for (doc, said) in [
        (
            SharesDoc::default(),
            "The shares document has not been read yet.",
        ),
        (
            SharesDoc {
                config: None,
                unreadable: true,
            },
            "The shares document could not be read.",
        ),
    ] {
        let (plates, owners) = groups(view(held(&doc, &[]), &facts));
        let FieldControl::Reading(text) = plates[0].rows()[0].control() else {
            panic!("a statement");
        };
        assert_eq!(text, said);
        assert_eq!(owners[0], [ShareRow::Statement]);
    }
}

#[test]
fn sign_in_lists_people_only_and_asks_for_the_listing_until_it_is_read() {
    let doc = doc();
    let unread = accounts(Roster::Unasked);
    let (plates, owners) = groups(view(held(&doc, &[]), &unread));
    let sign_in = plates
        .iter()
        .position(|group| group.caption() == "SMB SIGN-IN")
        .expect("plate");
    assert_eq!(owners[sign_in], [ShareRow::ShowAccounts]);

    let read = accounts(listed());
    let (plates, owners) = groups(view(held(&doc, &[]), &read));
    assert_eq!(
        labels(&plates[sign_in]),
        ["ada", "bob", "cy"],
        "no service account"
    );
    assert_eq!(
        owners[sign_in],
        [
            ShareRow::SignIn { account: 0 },
            ShareRow::SignIn { account: 2 },
            ShareRow::SignIn { account: 3 },
        ]
    );
    assert!(
        !plates[sign_in].rows()[2].state().enabled,
        "unavailable is not offered"
    );
    let reached = plates.last().expect("this computer");
    let FieldControl::Reading(text) = reached.rows()[0].control() else {
        panic!("a reading");
    };
    assert_eq!(text, "smb://studio");
}

#[test]
fn turning_an_account_on_offers_the_password_that_turns_it_on_now() {
    let doc = doc();
    let read = accounts(listed());
    let mut staged = held(&doc, &[]);
    staged.sign_in = Some((2, true));
    let (plates, owners) = groups(view(staged, &read));
    let sign_in = plates
        .iter()
        .position(|group| group.caption() == "SMB SIGN-IN")
        .expect("plate");
    assert_eq!(
        owners[sign_in],
        [
            ShareRow::SignIn { account: 0 },
            ShareRow::SignIn { account: 2 },
            ShareRow::Password { account: 2 },
            ShareRow::SignIn { account: 3 },
        ]
    );
    assert!(ShareRow::Password { account: 2 }.is_secret());
    let FieldControl::Checkbox(ticked) = plates[sign_in].rows()[1].control() else {
        panic!("a checkbox");
    };
    assert_eq!(
        ticked.selection(),
        SelectionState::Selected,
        "shown as staged"
    );

    // An account turned off asks for no password.
    staged.sign_in = Some((0, false));
    let (_, owners) = groups(view(staged, &read));
    assert!(!owners[sign_in].contains(&ShareRow::Password { account: 0 }));
}

#[test]
fn applying_runs_one_tool_expecting_every_value_it_changes() {
    let doc = doc();
    let read = accounts(listed());
    assert_eq!(applying(view(held(&doc, &[]), &read)), Ok(None));

    let edits = [
        edit("photos", ShareKey::Others, "ro"),
        edit("music", ShareKey::User(1001), "rw"),
    ];
    let words = alloc::vec![
        "--expect=share.photos.others=none",
        "--expect=share.music.user.1001=",
        "--",
        "share.photos.others",
        "ro",
        "share.music.user.1001",
        "rw",
    ];
    assert_eq!(
        applying(view(held(&doc, &edits), &read)),
        Ok(Some(Applying::Configure(
            words.into_iter().map(String::from).collect()
        )))
    );

    let mut sign_in = held(&doc, &[]);
    sign_in.sign_in = Some((2, true));
    assert_eq!(
        applying(view(sign_in, &read)),
        Ok(Some(Applying::SignIn(
            ["--smb-sign-in", "on", "--", "bob"]
                .map(String::from)
                .to_vec()
        )))
    );

    let mut both = held(&doc, &edits);
    both.sign_in = Some((2, false));
    assert!(applying(view(both, &read)).is_err(), "one tool per apply");
    let broken = [edit("music", ShareKey::Name, "")];
    assert!(applying(view(held(&doc, &broken), &read)).is_err());
    assert!(
        applying(view(sign_in, &accounts(Roster::Unasked))).is_err(),
        "a sign-in needs the listing it names an account from"
    );
}

#[test]
fn a_new_share_is_named_after_its_folder_and_never_after_another_share() {
    let shown = SharesConfig::parse(DOC).expect("parses");
    assert_eq!(
        new_share(&shown, "/Users/ada/Home/Work Files"),
        Ok((String::from("workfiles"), String::from("Work Files")))
    );
    let music = new_share(&shown, "/Users/ada/Music").expect("shareable");
    assert_eq!(music, (String::from("music-2"), String::from("Music 2")));
    assert!(new_share(&shown, "/System/Settings").is_err());
    assert!(
        new_share(&shown, "/Users").is_err(),
        "a folder inside, not the root"
    );
}

#[test]
fn candidates_are_people_and_groups_the_share_names_no_row_for() {
    let facts = accounts(Roster::Unasked);
    let shown = SharesConfig::parse(DOC).expect("parses");
    let photos = shown.share("photos").expect("declared");
    let offered: Vec<String> = candidates(photos, &facts)
        .into_iter()
        .map(|(_, label)| label)
        .collect();
    assert_eq!(offered, ["ada", "cy", "friends (group)"]);
}

#[test]
fn a_verify_job_holds_the_password_until_the_broker_has_answered() {
    let mut job = verify_job(2, "bob", "correct horse").expect("held");
    assert_eq!((job.username(), job.password()), ("bob", "correct horse"));
    let verified = job.answered(Verification::Verified);
    assert!(
        job.password().bytes().all(|byte| byte == 0),
        "erased once answered"
    );
    assert_eq!(
        verified,
        Verified {
            account: 2,
            verification: Verification::Verified,
        }
    );
    assert_eq!(verification_refusal(Verification::Verified), None);
    for refused in [
        Verification::Cooling,
        Verification::Refused(Errno::PermissionDenied),
        Verification::Refused(Errno::Busy),
    ] {
        assert!(verification_refusal(refused).is_some_and(|said| said.starts_with("Sign-in is on")));
    }
    assert_ne!(
        verification_refusal(Verification::Refused(Errno::PermissionDenied)),
        verification_refusal(Verification::Refused(Errno::Busy)),
        "a wrong password is told apart from a broker that could not check it"
    );
}

mod shell {
    //! The File Sharing pane as the window drives it: its readings, the one
    //! tool an Apply runs, the folder the picker names and the password the
    //! broker verifies.

    use super::*;
    use crate::shell::{Authorised, Shell, ShellOutcome};
    use crate::test_support::{
        asked_task, band_line, captions, press_band, row_at, showing, task_words, theme, value_of,
        WIDE,
    };
    use tairix_abi::window_ipc::SystemTask;
    use tairix_controls::FieldAction;
    use tairix_geometry::Scale;

    fn file_sharing() -> Shell {
        let mut shell = showing("file-sharing");
        assert!(shell.shares_doc_wanted(), "read as the pane comes on show");
        assert!(shell.facts_wanted(), "and the name it states");
        shell.adopt_shares_doc(Some(SharesConfig::parse(DOC).expect("parses")));
        assert!(!shell.shares_doc_wanted());
        shell.lay_out(WIDE, Scale::ONE, &theme());
        shell
    }

    fn listing() -> Vec<u8> {
        let Roster::Listed(listing) = listed() else {
            unreachable!("a listing");
        };
        tairix_useradmin::listing::render(&listing.accounts, &listing.groups).into_bytes()
    }

    #[test]
    fn the_pane_stages_against_the_document_once_it_is_read() {
        let shell = file_sharing();
        assert_eq!(
            captions(&shell),
            [
                "Family Photos",
                "Music",
                "SHARE A FOLDER",
                "SMB SIGN-IN",
                "THIS COMPUTER"
            ]
        );
        assert!(
            band_line(&shell).contains("No changes"),
            "{}",
            band_line(&shell)
        );
    }

    #[test]
    fn an_access_change_is_one_configure_run_and_an_edit_made_meanwhile_is_kept() {
        let mut shell = file_sharing();
        let (group, row) = row_at(&shell, "Family Photos", "Everyone else");
        assert!(shell.choose_for_test(group, row, 1), "Read Only staged");
        let task = asked_task(&mut shell, 1);
        assert!(matches!(task, SystemTask::Configure(_)));
        assert_eq!(
            task_words(&task),
            [
                "--expect=share.photos.others=none",
                "--",
                "share.photos.others",
                "ro"
            ]
        );
        // Staged after the run was asked for, and not part of it.
        let (group, row) = row_at(&shell, "Music", "Everyone else");
        assert!(shell.choose_for_test(group, row, 0));
        shell.adopt_authorisation(Authorised::Ran(0));
        assert!(shell.shares_doc_wanted(), "read again as it stands now");
        let (group, row) = row_at(&shell, "Family Photos", "Everyone else");
        let photos = &shell.form_for_test().expect("a form").groups()[group].rows()[row];
        assert_eq!(value_of(photos), "Read Only", "the change went in");
        assert_eq!(
            shell.form_for_test().expect("a form").staged_shares(),
            [edit("music", ShareKey::Others, "rw")],
            "the edit made meanwhile is still the reader's"
        );
    }

    #[test]
    fn a_refused_run_keeps_the_change_and_reads_the_document_again() {
        let mut shell = file_sharing();
        let (group, row) = row_at(&shell, "Family Photos", "Everyone else");
        assert!(shell.choose_for_test(group, row, 1));
        let _ = asked_task(&mut shell, 1);
        shell.adopt_authorisation(Authorised::Ran(1));
        assert!(shell.shares_doc_wanted());
        assert_eq!(
            shell.form_for_test().expect("a form").staged_shares().len(),
            1
        );
        assert!(band_line(&shell).contains("did not accept"));
    }

    #[test]
    fn a_folder_named_by_the_picker_is_staged_as_a_share_of_its_own() {
        let mut shell = file_sharing();
        let (group, row) = row_at(&shell, "SHARE A FOLDER", "");
        let seat = (WIDE, Scale::ONE, &theme());
        let asked = shell.act_and_conclude_for_test((group, row), FieldAction::Activated, seat);
        assert_eq!(asked, ShellOutcome::PickFolder);
        shell.adopt_picked_folder(Ok(String::from("/Users/ada/Home/Work")));
        assert!(captions(&shell).iter().any(|caption| caption == "Work"));
        shell.adopt_picked_folder(Ok(String::from("/System/Settings")));
        assert!(
            band_line(&shell).contains("inside /Users or /Storage"),
            "{}",
            band_line(&shell)
        );
        shell.adopt_picked_folder(Err(Errno::NotFound));
        assert!(band_line(&shell).contains("could not be read back"));
    }

    #[test]
    fn a_password_typed_with_sign_in_is_verified_once_usermod_turned_it_on() {
        let mut shell = file_sharing();
        let seat = (WIDE, Scale::ONE, &theme());
        let (group, row) = row_at(&shell, "SMB SIGN-IN", "");
        let asked = shell.act_and_conclude_for_test((group, row), FieldAction::Activated, seat);
        let ShellOutcome::Authorise(task) = asked else {
            panic!("the listing is asked for, not {asked:?}");
        };
        assert_eq!(*task, SystemTask::ShowAccounts);
        shell.adopt_authorisation(Authorised::Printed(0, listing()));
        let (group, row) = row_at(&shell, "SMB SIGN-IN", "bob");
        let _ = shell.act_and_conclude_for_test((group, row), FieldAction::Set { on: true }, seat);
        let (group, row) = row_at(&shell, "SMB SIGN-IN", "Password");
        assert!(shell.type_for_test(group, row, "correct horse"));
        let task = asked_task(&mut shell, 1);
        assert!(matches!(task, SystemTask::ChangeAccount(_)));
        assert_eq!(task_words(&task), ["--smb-sign-in", "on", "--", "bob"]);
        assert!(
            shell.take_verify_job().is_none(),
            "not before the run went in"
        );

        shell.adopt_authorisation(Authorised::Ran(0));
        let mut job = shell
            .take_verify_job()
            .expect("the password is due to the broker");
        assert_eq!((job.username(), job.password()), ("bob", "correct horse"));
        let (group, row) = row_at(&shell, "SMB SIGN-IN", "bob");
        assert_eq!(
            shell_row(&shell, group, row).description(),
            Some("On, waiting for the account's next sign-in")
        );
        shell.adopt_verified(job.answered(Verification::Verified));
        assert_eq!(shell_row(&shell, group, row).description(), Some("On"));
    }

    #[test]
    fn a_declined_sign_in_run_erases_the_password_held_for_it() {
        let mut shell = file_sharing();
        let seat = (WIDE, Scale::ONE, &theme());
        let (group, row) = row_at(&shell, "SMB SIGN-IN", "");
        let _ = shell.act_and_conclude_for_test((group, row), FieldAction::Activated, seat);
        shell.adopt_authorisation(Authorised::Printed(0, listing()));
        let (group, row) = row_at(&shell, "SMB SIGN-IN", "bob");
        let _ = shell.act_and_conclude_for_test((group, row), FieldAction::Set { on: true }, seat);
        let (group, row) = row_at(&shell, "SMB SIGN-IN", "Password");
        assert!(shell.type_for_test(group, row, "correct horse"));
        let _ = press_band(&mut shell, 1);
        shell.adopt_authorisation(Authorised::Declined);
        assert!(
            shell.take_verify_job().is_none(),
            "nothing went in, nothing to verify"
        );
    }

    fn shell_row(shell: &Shell, group: usize, row: usize) -> FieldRow {
        shell.form_for_test().expect("a form").groups()[group].rows()[row].clone()
    }
}
