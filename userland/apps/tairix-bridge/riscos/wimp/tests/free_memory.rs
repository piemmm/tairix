//! `Wimp_ClaimFreeMemory` and `Wimp_SetWatchdogState`, held to what genuine
//! RISC OS 5.30 was probed doing: an area of the Wimp's own lent to one
//! claimant at a time, grown to a claim, never past 4 MB, left as large by
//! a release, and closed to User mode; the watchdog refused to every caller.

mod common;

use common::{initialise, swi, swi_number, wimp_session, NOT_HERE, TASK};
use tairix_riscos_filing::session::Session;
use tairix_riscos_kernel::swi::os::{CHANGE_DYNAMIC_AREA, DYNAMIC_AREA};
use tairix_riscos_kernel::swi::wimp;

const MOST: u32 = 4 << 20;
const PAGE: u32 = 4096;

/// A claim of `bytes`: R0, R1 and R2.
fn claim(s: &mut Session, bytes: u32) -> [u32; 3] {
    let regs = swi(s, wimp::CLAIM_FREE_MEMORY, &[1, bytes]).expect("answered");
    [regs.r[0], regs.r[1], regs.r[2]]
}

fn release(s: &mut Session) {
    swi(s, wimp::CLAIM_FREE_MEMORY, &[0]).expect("let go");
}

#[test]
fn a_claim_grows_the_area_lent_once_at_a_time_and_a_release_leaves_it_as_large() {
    let mut s = wimp_session();
    let [base, size, also] = claim(&mut s, 0);
    assert_ne!(base, 0);
    assert_eq!((size, also), (0, base), "a claim of nothing has nothing");
    release(&mut s);
    assert_eq!(claim(&mut s, 0x1_0000), [base, 0x1_0000, base]);
    assert_eq!(claim(&mut s, PAGE), [0, 0, 0], "held already");
    release(&mut s);
    release(&mut s);
    assert_eq!(
        claim(&mut s, 0),
        [base, 0x1_0000, base],
        "a release shrinks nothing"
    );
    release(&mut s);
    assert_eq!(claim(&mut s, MOST + 1), [0, MOST, 0], "past its most");
    assert_eq!(claim(&mut s, MOST)[1], MOST, "its most");
}

#[test]
fn the_area_is_privileged_code_s_alone_and_shrinks_only_while_no_one_holds_it() {
    let mut s = wimp_session();
    let [base, ..] = claim(&mut s, 0x2_0000);
    let located = swi(&mut s, DYNAMIC_AREA, &[20, base]).expect("found");
    let number = located.r[1];
    let info = swi(&mut s, DYNAMIC_AREA, &[2, number]).expect("its information");
    assert_eq!(info.r[4] & 0xF, 2, "User mode has no access to it");
    let (title, _) = s
        .kernel
        .os()
        .read_until(info.r[8], 64, |b| b == 0)
        .expect("its title");
    assert_eq!(title, b"Wimp_ClaimFreeMemory workspace");
    let shrink = 0u32.wrapping_sub(0x1_0000);
    assert!(
        swi(&mut s, CHANGE_DYNAMIC_AREA, &[number, shrink]).is_err(),
        "held: its handler refuses"
    );
    release(&mut s);
    swi(&mut s, CHANGE_DYNAMIC_AREA, &[number, shrink]).expect("shrunk once let go");
    assert_eq!(claim(&mut s, 0)[1], 0x1_0000);
}

#[test]
fn a_claimant_s_end_lets_its_claim_go() {
    let mut s = wimp_session();
    let first = s.kernel.os().context();
    s.kernel.os().launch_context().expect("a context");
    let [base, ..] = claim(&mut s, PAGE);
    assert_ne!(base, 0);
    s.kernel.os().end_context(first).expect("ended");
    assert_eq!(claim(&mut s, PAGE)[0], base, "let go with its claimant");
}

#[test]
fn the_watchdog_is_refused_to_a_task_and_to_a_program_that_is_none() {
    let mut s = wimp_session();
    for state in [0, 1, 2] {
        assert_eq!(
            swi_number(&mut s, wimp::SET_WATCHDOG_STATE, &[state, 0]).map(drop),
            Err(NOT_HERE)
        );
    }
    initialise(&mut s, "Task", Some(&[]));
    assert_eq!(
        swi_number(&mut s, wimp::SET_WATCHDOG_STATE, &[1, TASK]).map(drop),
        Err(NOT_HERE)
    );
}
