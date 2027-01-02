//! When a display is asked again.

use tairix_abi::DriverError;

use super::{Retry, RETRY_WITHIN_NS};

#[test]
fn a_late_device_is_asked_soon_and_then_less_and_less_often() {
    let mut retry = Retry::new();
    assert_eq!(retry.due_in(5), None);
    assert!(!retry.waits(5), "nothing is owed");
    let (mut now, mut wait) = (5, 300_000_000);
    for _ in 0..4 {
        retry.late(now, 300_000_000);
        assert_eq!(retry.due_in(now), Some(wait));
        assert!(retry.waits(now + wait - 1));
        assert!(!retry.waits(now + wait));
        assert_eq!(retry.due_in(now + wait + 7), Some(0), "past its time");
        now += wait;
        wait = (2 * wait).min(RETRY_WITHIN_NS);
    }
    assert_eq!(wait, RETRY_WITHIN_NS);
    retry.clear();
    assert_eq!(retry.due_in(now), None);
    retry.late(now, 16);
    assert_eq!(retry.due_in(now), Some(16), "as soon as the first time");
}

#[test]
fn only_a_device_that_may_yet_answer_is_late() {
    for late in [DriverError::DeviceOffline, DriverError::Busy] {
        assert!(Retry::is_late(late));
    }
    for other in [
        DriverError::DeviceFault,
        DriverError::Unsupported,
        DriverError::SeatRevoked,
        DriverError::Stale,
    ] {
        assert!(!Retry::is_late(other), "{other:?}");
    }
}
