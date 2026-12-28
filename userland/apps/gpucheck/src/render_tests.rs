//! Each part of the pictures drawn apart from the others.

use alloc::vec;

use tairix_gpu::Loss;

use super::picture::Subject;
use super::*;
use crate::tests::software;

/// A picture of nothing, called `name`.
fn blank(name: &'static str) -> Picture {
    Picture {
        of: Subject::Named(name),
        side: 1,
        samples: 1,
        sample_bytes: 1,
        bytes: vec![0],
    }
}

/// A part a device refuses leaves the pictures it had drawn, and every part
/// after it a context it has not lost.
#[test]
fn a_part_refused_leaves_every_other_drawn() {
    let device = software();
    let near = device.info().host_memory().expect("host-visible memory");
    let lost = Error::Lost(Loss::Overran);
    let parts: [Part; 3] = [
        ("the first", |_, left| {
            left.push(blank("one"));
            Ok(())
        }),
        ("the second", |_, left| {
            left.push(blank("two"));
            Err(Error::Lost(Loss::Overran))
        }),
        ("the third", |work, left| {
            work.target(small::MEASURED, 1)?;
            left.push(blank("three"));
            Ok(())
        }),
    ];
    let (left, refused) = drawn_apart(&device, (near, 0, 0), &parts);
    assert_eq!(left, ["one", "two", "three"].map(blank));
    let second = Refusal {
        step: "the second",
        family: None,
        why: lost,
    };
    assert_eq!(refused, [second]);
}
