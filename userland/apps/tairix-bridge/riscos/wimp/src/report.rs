//! Error boxes (`plans/RISCOS-EMULATOR.md` §9.3): `Wimp_ReportError`'s box
//! shown by the desktop, its task held until the user answers it as the box
//! holds the RISC OS desktop, while TAIRiX itself stays live.

use alloc::collections::TryReserveError;
use alloc::vec::Vec;

use tairix_riscos_kernel::desktop::error_box::{self, Category, ErrorBox};
use tairix_riscos_kernel::desktop::TASK_NAME_MOST;
use tairix_riscos_kernel::os::{Fail, Os, Regs};

/// `Wimp_ReportError`'s flags.
mod flag {
    pub(super) const OK: u32 = 1 << 0;
    pub(super) const CANCEL: u32 = 1 << 1;
    pub(super) const HIGHLIGHT_CANCEL: u32 = 1 << 2;
    pub(super) const BARE_TITLE: u32 = 1 << 4;
    /// The category and the task's own buttons are given.
    pub(super) const NEW_STYLE: u32 = 1 << 8;
    pub(super) const CATEGORY_SHIFT: u32 = 9;
}
/// What R1 gives for OK and for Cancel; the task's own buttons count on
/// from three.
const OK: u32 = 1;
const CANCEL: u32 = 2;
const OWN_FIRST: u32 = 3;
/// The most bytes of an error block's text.
const TEXT_MOST: usize = error_box::MESSAGE_MOST;
/// The most bytes of the list of the task's own buttons.
const OWN_MOST: usize = 256;

/// `Wimp_ReportError`: R0's error shown, from the task R2 names, with the
/// buttons R1 asks for and, in its new style, R5's own: R1 the one chosen,
/// one for OK, two for Cancel, three on for its own. A box no one answers
/// is taken as cancelled, or as its default where it has no Cancel.
pub(crate) fn report_error(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let flags = regs.r[1];
    let (message, _) = os.read_until(regs.r[0].wrapping_add(4), TEXT_MOST, |b| b == 0)?;
    let task = if regs.r[2] == 0 {
        Vec::new()
    } else {
        os.read_until(regs.r[2], TASK_NAME_MOST, |b| b < b' ')?.0
    };
    let new_style = flags & flag::NEW_STYLE != 0;
    let category = match (new_style, (flags >> flag::CATEGORY_SHIFT) & 7) {
        (true, 1) => Category::Information,
        (true, 3) => Category::Program,
        (true, 4) => Category::Question,
        (true, 5 | 6) => Category::Own,
        _ => Category::Error,
    };
    let own = if new_style && regs.r[5] != 0 {
        os.read_until(regs.r[5], OWN_MOST, |b| b < b' ')?.0
    } else {
        Vec::new()
    };
    let Ok(Buttons {
        labels,
        answers,
        default,
        cancel,
    }) = buttons(flags, &own)
    else {
        return Err(os.no_memory());
    };
    let shown = ErrorBox {
        category,
        bare_title: flags & flag::BARE_TITLE != 0,
        task,
        message,
        buttons: labels,
        default,
        cancel,
    };
    let mut request = Vec::new();
    if !shown.encode(&mut request) {
        return Err(os.no_memory());
    }
    let mut reply = Vec::new();
    let answered = os.desktop_relay(&request, &mut reply)?;
    let chosen = reply
        .first()
        .copied()
        .filter(|&index| answered && usize::from(index) < answers.len());
    let index = chosen.or(shown.cancel).or(shown.default).unwrap_or(0);
    regs.r[1] = answers[usize::from(index)];
    Ok(())
}

/// The buttons a box is shown with: their labels, what R1 gives for each,
/// and which is the default and which the cancel.
#[derive(Debug, PartialEq, Eq)]
struct Buttons {
    labels: Vec<Vec<u8>>,
    answers: Vec<u32>,
    default: Option<u8>,
    cancel: Option<u8>,
}

/// The buttons `flags` and the task's comma-separated `own` ask for: OK
/// where none is asked for, the task's own past what a box holds left off.
fn buttons(flags: u32, own: &[u8]) -> Result<Buttons, TryReserveError> {
    let mut labels = Vec::new();
    let mut answers = Vec::new();
    // A button's index, none where the box holds no more.
    let mut add = |label: &[u8], answer: u32| -> Result<Option<u8>, TryReserveError> {
        if labels.len() == error_box::BUTTONS_MOST {
            return Ok(None);
        }
        let label = &label[..label.len().min(error_box::LABEL_MOST)];
        let mut copy = Vec::new();
        copy.try_reserve_exact(label.len())?;
        copy.extend_from_slice(label);
        answers.try_reserve(1)?;
        tairix_util::fallible::try_push(&mut labels, copy)?;
        answers.push(answer);
        Ok(u8::try_from(labels.len() - 1).ok())
    };
    let wants_ok =
        flags & flag::OK != 0 || (flags & flag::CANCEL == 0 && own.iter().all(|&b| b == b','));
    let ok = if wants_ok { add(b"OK", OK)? } else { None };
    let cancel = if flags & flag::CANCEL != 0 {
        add(b"Cancel", CANCEL)?
    } else {
        None
    };
    let mut first_own = None;
    for (n, label) in (0u32..).zip(own.split(|&b| b == b',')) {
        if !label.is_empty() {
            first_own = first_own.or(add(label, OWN_FIRST + n)?);
        }
    }
    let default = if flags & flag::HIGHLIGHT_CANCEL != 0 && cancel.is_some() {
        cancel
    } else {
        ok.or(first_own)
    };
    Ok(Buttons {
        labels,
        answers,
        default: default.filter(|&default| Some(default) != cancel),
        cancel,
    })
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use tairix_fuzzseed::meter::{refused_at_each_or_whole, Metered};

    use super::*;

    #[global_allocator]
    static ALLOC: Metered = Metered;

    #[test]
    fn a_box_asking_for_no_button_has_ok() {
        assert_eq!(
            buttons(0, b""),
            Ok(Buttons {
                labels: vec![b"OK".to_vec()],
                answers: vec![OK],
                default: Some(0),
                cancel: None,
            })
        );
    }

    #[test]
    fn a_task_s_own_buttons_count_on_from_three_past_any_left_empty() {
        let shown = buttons(flag::CANCEL | flag::HIGHLIGHT_CANCEL, b"Save,,Discard").expect("made");
        assert_eq!(
            shown.labels,
            [b"Cancel".to_vec(), b"Save".to_vec(), b"Discard".to_vec()]
        );
        assert_eq!(shown.answers, [CANCEL, OWN_FIRST, OWN_FIRST + 2]);
        assert_eq!(
            (shown.default, shown.cancel),
            (None, Some(0)),
            "Cancel highlighted, never both"
        );
        let shown = buttons(flag::CANCEL, b"Save").expect("made");
        assert_eq!(
            shown.default,
            Some(1),
            "the task's first where there is no OK"
        );
    }

    #[test]
    fn a_box_holds_eight_buttons_and_labels_of_thirty_two_bytes() {
        let own: Vec<u8> = (0..12).flat_map(|n| [b'a' + n, b',']).collect();
        let shown = buttons(flag::OK | flag::CANCEL, &own).expect("made");
        assert_eq!(shown.labels.len(), error_box::BUTTONS_MOST);
        assert_eq!(shown.answers.last(), Some(&(OWN_FIRST + 5)));
        let shown = buttons(0, &[b'x'; 40]).expect("made");
        assert_eq!(shown.labels[0].len(), error_box::LABEL_MOST);
    }

    #[test]
    fn a_box_without_the_memory_for_its_buttons_is_refused_never_shown_short_of_one() {
        refused_at_each_or_whole(
            || buttons(flag::OK | flag::CANCEL, b"Save,Discard"),
            |_| true,
        );
    }
}
