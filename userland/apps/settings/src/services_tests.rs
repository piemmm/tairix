//! The Sharing pane's services plate, and the task a checkbox asks for.

use super::*;
use crate::shell::{Authorised, ShellOutcome};
use crate::test_support::{labels, rows, showing, task_words, theme, WIDE};
use tairix_abi::window_ipc::SystemTask;
use tairix_controls::FieldAction;
use tairix_geometry::Scale;

fn standing(enrolment: ServiceEnrolment, state: Option<ServiceState>) -> ServiceStanding {
    ServiceStanding {
        enrolment,
        state,
        incarnation: u32::from(state.is_some()),
    }
}

fn class(members: &[(&str, ServiceStanding)]) -> ServiceClass {
    ServiceClass::of(members.iter().map(|(name, standing)| (*name, *standing))).expect("named")
}

fn known(members: &[(&str, ServiceStanding)]) -> ServicesKnown {
    let mut known = ServicesKnown::default();
    known.adopt(Some(&class(members)));
    known
}

fn ticked(row: &FieldRow) -> Option<bool> {
    match row.control() {
        FieldControl::Checkbox(checkbox) => Some(checkbox.selection() == SelectionState::of(true)),
        _ => None,
    }
}

#[test]
fn a_service_with_a_pane_is_named_by_it_and_offers_its_options() {
    let (group, owners) = group(&known(&[
        (
            "smbd",
            standing(ServiceEnrolment::Enabled, Some(ServiceState::Running)),
        ),
        ("sshd", standing(ServiceEnrolment::Disabled, None)),
    ]));
    let rows = group.rows();
    assert_eq!(rows[0].label(), "File Sharing");
    assert_eq!(ticked(&rows[0]), Some(true));
    assert_eq!(rows[0].description(), Some("On"));
    assert!(matches!(rows[1].control(), FieldControl::Button(_)));
    assert_eq!(
        rows[2].label(),
        "sshd",
        "one it has no pane for, by its name"
    );
    assert_eq!(ticked(&rows[2]), Some(false));
    assert_eq!(rows[2].description(), Some("Off"));
    assert_eq!(
        owners,
        [
            ServiceRow::Toggle(0),
            ServiceRow::Options(0),
            ServiceRow::Toggle(1)
        ]
    );
}

#[test]
fn each_standing_is_said_in_words() {
    let said = |standing| {
        let (group, _) = group(&known(&[("smbd", standing)]));
        String::from(group.rows()[0].description().unwrap_or_default())
    };
    assert_eq!(
        said(standing(
            ServiceEnrolment::Enabled,
            Some(ServiceState::Starting)
        )),
        "Starting"
    );
    assert_eq!(
        said(standing(
            ServiceEnrolment::Enabled,
            Some(ServiceState::Failed)
        )),
        "Stopped by an error"
    );
    assert_eq!(
        said(standing(
            ServiceEnrolment::Enabled,
            Some(ServiceState::Inactive)
        )),
        "On, waiting for what it needs"
    );
}

#[test]
fn a_plate_with_nothing_to_list_says_why() {
    let statement = |known: &ServicesKnown| {
        let (group, owners) = group(known);
        assert_eq!(owners, [ServiceRow::Statement]);
        match group.rows()[0].control() {
            FieldControl::Reading(text) => text.clone(),
            other => panic!("a reading, not {other:?}"),
        }
    };
    assert_eq!(statement(&ServicesKnown::default()), UNREAD);
    assert_eq!(statement(&known(&[])), NONE);
    let mut failed = ServicesKnown::default();
    failed.adopt(None);
    assert_eq!(statement(&failed), UNREADABLE);
}

#[test]
fn a_refusal_is_stated_where_the_footnote_was() {
    let mut refused = known(&[("smbd", standing(ServiceEnrolment::Disabled, None))]);
    assert_eq!(group(&refused).0.footnote(), Some(FOOTNOTE));
    refused.refusal = Some(String::from("servicectl: smbd: refused (PermissionDenied)"));
    assert_eq!(
        group(&refused).0.footnote(),
        Some("servicectl: smbd: refused (PermissionDenied)")
    );
}

#[test]
fn a_checkbox_asks_for_the_service_task_and_a_refusal_puts_it_back() {
    let mut shell = showing("sharing");
    assert!(shell.services_wanted(), "read as the pane comes on show");
    let off = standing(ServiceEnrolment::Disabled, None);
    shell.adopt_services(Some(&class(&[("smbd", off)])));
    assert!(!shell.services_wanted());
    assert_eq!(labels(&shell)[0], "File Sharing");
    let seat = (WIDE, Scale::ONE, &theme());
    let asked = shell.act_and_conclude_for_test((0, 0), FieldAction::Set { on: true }, seat);
    let ShellOutcome::Authorise(task) = asked else {
        panic!("the service task is asked for, not {asked:?}");
    };
    assert!(matches!(*task, SystemTask::Service(_)));
    assert_eq!(task_words(&task), ["enable", "smbd"]);
    // A second click while the first is asked asks nothing.
    let again = shell.act_and_conclude_for_test((0, 0), FieldAction::Set { on: false }, seat);
    assert_eq!(again, ShellOutcome::Changed);

    shell.adopt_authorisation(Authorised::Printed(1, b"servicectl: refused\n".to_vec()));
    assert!(shell.services_wanted(), "read again after the task");
    assert_eq!(
        ticked(&rows(&shell)[0]),
        Some(false),
        "the box shows the standing"
    );
    let footnote = shell
        .form_for_test()
        .and_then(|form| form.groups().first())
        .and_then(|group| group.footnote().map(String::from));
    assert_eq!(footnote.as_deref(), Some("servicectl: refused"));
}

#[test]
fn options_open_the_services_own_pane() {
    let mut shell = showing("sharing");
    let on = standing(ServiceEnrolment::Enabled, Some(ServiceState::Running));
    shell.adopt_services(Some(&class(&[("smbd", on)])));
    let seat = (WIDE, Scale::ONE, &theme());
    let opened = shell.act_and_conclude_for_test((0, 1), FieldAction::Activated, seat);
    assert_eq!(opened, ShellOutcome::Changed);
    assert_eq!(shell.location().pane, crate::registry::Pane::FileSharing);
}
