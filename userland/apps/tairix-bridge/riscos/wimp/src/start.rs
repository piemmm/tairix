//! Starting tasks (`plans/RISCOS-EMULATOR.md` §9.1), as genuine RISC OS
//! 5.30 was probed starting them: `Wimp_StartTask` lends the processor to a
//! context of its own made for the command, which has it until its task
//! first polls or closes down or its program ends. The caller waits
//! meanwhile, then is given the new task's handle, or 0 for a program that
//! is no task or a task already gone. A command that fails has its error
//! shown in a box titled "Error" with a Cancel button, and the caller is
//! still given 0.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::any::Any;

use tairix_riscos_kernel::context::ContextId;
use tairix_riscos_kernel::desktop::error_box::{Category, ErrorBox};
use tairix_riscos_kernel::os::{Fail, Os, Regs};
use tairix_riscos_kernel::start::{StartId, Started};

use crate::task::{Admitted, Holder, Tasks};

/// The most bytes of a command started.
pub(crate) const COMMAND_MOST: usize = tairix_obey::command::MOST_LINE;

/// A program waiting in `Wimp_StartTask` for what it started.
#[derive(Debug)]
pub(crate) struct Lending {
    by: ContextId,
    start: StartId,
    /// What held the processor as it was lent — the lender's own task, or
    /// the loan a program that is no task runs under — given it back.
    held: Option<Holder>,
    /// The task the start became, once it initialised.
    child: Option<u32>,
    /// Handed back: the child polled or closed down.
    back: bool,
}

/// What a lender's context holds, whose end lets go of what it lent.
struct Lender;

impl Tasks {
    fn lending(&mut self, by: ContextId) -> Option<&mut Lending> {
        self.lendings.iter_mut().find(|lending| lending.by == by)
    }

    /// Task `child` initialised in the context the program in `by` started.
    pub(crate) fn became(&mut self, by: ContextId, child: u32) {
        if let Some(lending) = self.lending(by).filter(|lending| lending.child.is_none()) {
            lending.child = Some(child);
        }
    }

    /// The program the program in `by` started is replacing its task `old`:
    /// the loan waits on the task that replaces it, not on `old`'s going.
    pub(crate) fn replacing(&mut self, by: ContextId, old: u32) {
        if let Some(lending) = self
            .lending(by)
            .filter(|lending| lending.child == Some(old) && !lending.back)
        {
            lending.child = None;
        }
    }

    /// The processor given back to what held it as it was lent, where that
    /// may still hold it: a task that lives, or a loan its lender still
    /// waits on.
    fn give_back(&mut self, held: Option<Holder>) {
        self.holder = held.filter(|&held| match held {
            Holder::Task(task) => self.is_task(task),
            Holder::Lent(by) => self.lendings.iter().any(|lending| lending.by == by),
            Holder::Starting(_) => true,
        });
    }

    /// The processor handed back by task `child`, which polled or closed
    /// down, to the program that started it where it waits for it: that
    /// program's context, to be woken.
    pub(crate) fn hand_back(&mut self, child: u32) -> Option<ContextId> {
        let lending = self
            .lendings
            .iter_mut()
            .find(|lending| lending.child == Some(child) && !lending.back)?;
        lending.back = true;
        let (by, held) = (lending.by, lending.held);
        self.give_back(held);
        Some(by)
    }

    /// What the program in `by` lent let go: it is gone, or it was given
    /// back what it started.
    fn lent_no_more(&mut self, by: ContextId) {
        self.lendings.retain(|lending| lending.by != by);
        if self.holder == Some(Holder::Lent(by)) {
            self.holder = None;
        }
    }
}

/// `Wimp_StartTask`: R0's command run in a context of its own, the caller
/// waiting; R0 then the new task's handle, or 0.
///
/// # Errors
///
/// No memory where the session could not make a context for the command.
pub(crate) fn start_task(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let by = os.context();
    let lent = crate::with_tasks(os, |tasks| {
        tasks
            .lending(by)
            .map(|lending| (lending.start, lending.child, lending.back))
    })?;
    let Some((start, child, back)) = lent else {
        return lend(os, regs);
    };
    let made = match os.started(start) {
        None | Some(Started::Refused(_)) => false,
        Some(Started::Ended(_)) => {
            let failed = os
                .start_error(start)
                .map(|(_, text)| tairix_util::fallible::copied(text));
            match failed {
                Some(Some(message)) => report(os, message)?,
                Some(None) => return Err(os.no_memory()),
                None => {}
            }
            true
        }
        Some(Started::Asked | Started::Running(_)) if !back => {
            return Err(crate::task::wait(os, None))
        }
        Some(Started::Asked | Started::Running(_)) => true,
    };
    let given = crate::with_tasks(os, |tasks| {
        let held = tasks.lending(by).and_then(|lending| lending.held);
        let lent = tasks.holder == Some(Holder::Lent(by));
        tasks.lent_no_more(by);
        if lent {
            tasks.give_back(held);
        }
        child.filter(|&child| tasks.is_task(child))
    })?;
    os.let_start_go(start);
    crate::poll::reschedule(os);
    if !made {
        return Err(os.no_memory());
    }
    regs.r[0] = given.unwrap_or(0);
    Ok(())
}

/// The processor lent to a context asked for R0's command, the caller
/// waiting until what it started gives it back.
fn lend(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let line = os.read_text(regs.r[0], COMMAND_MOST)?;
    if !os.can_wait_for_wake() {
        return Err(crate::not_here(os));
    }
    let by = os.context();
    let lent_to = os.start_of(by).map(|(_, lender)| lender);
    os.hold_context_extension(Lender, lender_ended)?;
    match crate::with_tasks(os, |tasks| tasks.admit(by, lent_to))? {
        Admitted::Yes => {}
        Admitted::Waits => return Err(crate::task::wait(os, None)),
        Admitted::NoRoom => return Err(os.no_memory()),
    }
    let slot = crate::with(os, |wimp| wimp.next)?;
    let room = crate::with_tasks(os, |tasks| tasks.lendings.try_reserve(1).is_ok())?;
    let asked = if room {
        os.ask_start(&line, slot, true)
    } else {
        Err(os.no_memory())
    };
    let start = match asked {
        Ok(start) => start,
        Err(fail) => {
            crate::with_tasks(os, |tasks| tasks.forget_start(by))?;
            return Err(fail);
        }
    };
    crate::with_tasks(os, |tasks| {
        let held = tasks.holder.replace(Holder::Lent(by));
        tasks.lendings.push(Lending {
            by,
            start,
            held,
            child: None,
            back: false,
        });
    })?;
    Err(crate::task::wait(os, None))
}

/// A started command's error, `message`, shown as the Wimp shows one, from
/// the caller, which waits for the box to be answered.
fn report(os: &mut Os<'_>, message: Vec<u8>) -> Result<(), Fail> {
    let cancel = tairix_util::fallible::copied(CANCEL).ok_or_else(|| os.no_memory())?;
    let mut buttons = Vec::new();
    if !tairix_util::fallible::push(&mut buttons, cancel) {
        return Err(os.no_memory());
    }
    let shown = ErrorBox {
        category: Category::Error,
        bare_title: false,
        task: Vec::new(),
        message,
        buttons,
        default: None,
        cancel: Some(0),
    };
    let mut request = Vec::new();
    if !shown.encode(&mut request) {
        return Err(os.no_memory());
    }
    let mut reply = Vec::new();
    os.desktop_relay(&request, &mut reply)?;
    Ok(())
}

/// The one button a started command's error box has.
const CANCEL: &[u8] = b"Cancel";

/// A lender's context ended: what it lent let go, the processor given to
/// the task due it.
fn lender_ended(os: &mut Os<'_>, value: Box<dyn Any>) {
    if value.downcast::<Lender>().is_err() {
        return;
    }
    let context = os.context();
    if crate::with_tasks(os, |tasks| {
        tasks.lent_no_more(context);
        tasks.forget_start(context);
    })
    .is_ok()
    {
        crate::poll::reschedule(os);
    }
}
