//! The frames a session's screen counts, carried on across a mode at another
//! rate, so its vertical syncs neither stall nor come in a burst.

mod common;

use common::{call, command, drivers, vdu, wait};
use tairix_riscos_kernel::clock::Moment;
use tairix_riscos_kernel::swi::os::BYTE;

#[test]
fn a_mode_at_another_rate_counts_its_frames_on_from_where_the_count_stood() {
    let mut session = drivers(b"");
    command(&mut session, "Configure MonitorType 3").expect("a VGA monitor's");
    vdu(&mut session, &[22, 28]).expect("mode 28, at 60 Hz");
    wait(&mut session, 60_000);
    command(&mut session, "Configure MonitorType 0").expect("a TV's");
    vdu(&mut session, &[22, 12]).expect("mode 12, at 50 Hz");
    call(&mut session, BYTE, &[14, 4]).expect("the vertical sync event enabled");
    let mut os = session.kernel.os();
    let now = os.now();
    assert_eq!(
        os.deadlines().own,
        Some(Moment::of_tick(now + 2)),
        "a fiftieth on, not the two minutes a count kept at 60 Hz holds it back"
    );
}
