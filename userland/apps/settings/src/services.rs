//! The Sharing pane: every service of the `sharing` class the service manager
//! answers for, each with a checkbox that turns it on or off for good, and
//! *Options…* for one this application has a pane for.
//!
//! The list is the manager's, never this application's: a service it does not
//! know a pane for is still listed, by its own name, and can still be turned
//! on and off.

use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use tairix_abi::{ServiceClass, ServiceEnrolment, ServiceStanding, ServiceState};
use tairix_controls::{
    Button, ButtonContent, Checkbox, ControlRole, FieldControl, FieldGroup, FieldRow,
    SelectionState,
};
use tairix_visible::Shown;

/// The class the pane lists.
pub const CLASS: &str = "sharing";

const CAPTION: &str = "SERVICES";
const OPTIONS: &str = "Options…";
const UNREAD: &str = "The services this computer offers have not been read yet.";
const UNREADABLE: &str = "The services this computer offers could not be read.";
const NONE: &str = "This computer offers no services to other computers.";
const FOOTNOTE: &str = "A service turned on starts at once and at every startup after; one \
                        turned off stops at once and stays off.";

/// Every caption and label the pane draws, for the search index.
pub(crate) const SERVICES_FACTS: &[&str] = &[CAPTION, OPTIONS, KNOWN[0].label];

/// A service this application has a pane for: how it is named, and the pane
/// its options are on.
struct Known {
    service: &'static str,
    label: &'static str,
    pane: &'static str,
}

const KNOWN: [Known; 1] = [Known {
    service: "smbd",
    label: "File Sharing",
    pane: "file-sharing",
}];

fn known(service: &str) -> Option<&'static Known> {
    KNOWN.iter().find(|known| known.service == service)
}

/// What the window knows of the sharing services.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ServicesKnown {
    /// The services as last read, or `None` while none has been.
    pub(crate) members: Option<Rc<[SharingService]>>,
    /// Whether the last reading failed.
    pub(crate) unreadable: bool,
    /// Why the last change asked for was refused, in the refusing tool's own
    /// words, until the next change is asked for.
    pub(crate) refusal: Option<String>,
}

impl ServicesKnown {
    /// Adopt a reading of the class.
    pub(crate) fn adopt(&mut self, class: Option<&ServiceClass>) {
        match class {
            Some(class) => {
                self.members = Some(
                    class
                        .members()
                        .map(|member| SharingService {
                            name: String::from(member.name()),
                            standing: member.standing,
                        })
                        .collect(),
                );
                self.unreadable = false;
            }
            None => self.unreadable = true,
        }
    }

    /// The service a row names, if the reading still holds it.
    pub(crate) fn service(&self, index: usize) -> Option<&SharingService> {
        self.members
            .as_deref()
            .and_then(|members| members.get(index))
    }
}

/// One sharing service and its standing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SharingService {
    /// The service's name.
    pub(crate) name: String,
    /// Whether it is enabled, and how it runs.
    pub(crate) standing: ServiceStanding,
}

impl SharingService {
    /// Whether the service is enabled.
    pub(crate) fn enabled(&self) -> bool {
        self.standing.enrolment == ServiceEnrolment::Enabled
    }

    /// The pane its options are on, if this application has one.
    pub(crate) fn pane(&self) -> Option<&'static str> {
        known(&self.name).map(|known| known.pane)
    }

    fn row(&self) -> FieldRow {
        let label = match known(&self.name) {
            Some(known) => String::from(known.label),
            None => Shown(&self.name).to_string(),
        };
        let ticked = SelectionState::of(self.enabled());
        FieldRow::new(label, FieldControl::Checkbox(Checkbox::new("", ticked)))
            .with_description(self.state())
    }

    /// What the service is doing, as the row says it.
    fn state(&self) -> &'static str {
        match (self.standing.enrolment, self.standing.state) {
            (_, Some(ServiceState::Failed)) => "Stopped by an error",
            (_, Some(ServiceState::Starting | ServiceState::Ready)) => "Starting",
            (_, Some(ServiceState::Running)) => "On",
            (_, Some(ServiceState::Stopping)) => "Stopping",
            (ServiceEnrolment::Enabled, _) => "On, waiting for what it needs",
            (ServiceEnrolment::Disabled, _) => "Off",
        }
    }
}

/// One row of the services plate.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum ServiceRow {
    /// The checkbox of the service at this index of the reading.
    Toggle(usize),
    /// *Options…* for the service at this index of the reading.
    Options(usize),
    /// What the plate says in place of services it cannot list.
    Statement,
}

/// The services plate, and each of its rows' owners.
pub(crate) fn group(known: &ServicesKnown) -> (FieldGroup, Vec<ServiceRow>) {
    let mut rows = Vec::new();
    let mut owners = Vec::new();
    for (index, service) in known
        .members
        .iter()
        .flat_map(|members| members.iter())
        .enumerate()
    {
        rows.push(service.row());
        owners.push(ServiceRow::Toggle(index));
        if service.pane().is_some() {
            rows.push(FieldRow::new(
                "",
                FieldControl::Button(Button::new(
                    ButtonContent::Label(String::from(OPTIONS)),
                    ControlRole::Neutral,
                )),
            ));
            owners.push(ServiceRow::Options(index));
        }
    }
    let statement = match (&known.members, known.unreadable) {
        (_, true) => Some(UNREADABLE),
        (None, false) => Some(UNREAD),
        (Some(members), false) if members.is_empty() => Some(NONE),
        (Some(_), false) => None,
    };
    if let Some(statement) = statement {
        rows.push(FieldRow::new(
            "",
            FieldControl::Reading(String::from(statement)),
        ));
        owners.push(ServiceRow::Statement);
    }
    let footnote = match &known.refusal {
        Some(refusal) => Shown(refusal).to_string(),
        None => String::from(FOOTNOTE),
    };
    (
        FieldGroup::new(CAPTION, rows).with_footnote(footnote),
        owners,
    )
}

#[cfg(test)]
#[path = "services_tests.rs"]
mod tests;
