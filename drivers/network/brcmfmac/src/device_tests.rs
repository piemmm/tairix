use alloc::vec::Vec;

use super::*;
use crate::mock::{data, event, CountingDelay, Dongle, CORES};
use crate::proto::bcme;

#[derive(Default)]
struct Collect {
    events: Vec<(u32, u32)>,
    data: Vec<Vec<u8>>,
}

impl Sink for Collect {
    fn event(&mut self, event: &Event<'_>) {
        self.events.push((event.code, event.status));
    }

    fn data(&mut self, frame: &[u8]) {
        self.data.push(frame.to_vec());
    }
}

fn device() -> Device<Dongle, CountingDelay> {
    Device::new(
        Backplane::new(Dongle::new(6)),
        Sdpcm::new(CORES[3].base),
        CountingDelay::default(),
    )
}

fn dongle(device: &mut Device<Dongle, CountingDelay>) -> &mut Dongle {
    device.backplane().card()
}

#[test]
fn a_variable_is_asked_for_and_its_value_answered() {
    let mut device = device();
    dongle(&mut device)
        .firmware
        .vars
        .insert("ver".into(), b"wl0: Aug 29 2023 version 7.45.265".to_vec());
    let mut sink = Collect::default();
    let value = device.get_var(&mut sink, "ver", &[], 256).unwrap();
    assert_eq!(value, b"wl0: Aug 29 2023 version 7.45.265");
    let sent = &dongle(&mut device).firmware.commands[0];
    assert_eq!(
        (sent.cmd, sent.set, sent.name.as_deref()),
        (GET_VAR, false, Some("ver"))
    );
}

#[test]
fn a_refusal_carries_the_firmwares_code() {
    let mut device = device();
    dongle(&mut device)
        .firmware
        .refuse_vars
        .insert("sup_wpa".into(), bcme::UNSUPPORTED);
    let refused = device.set_int(&mut Collect::default(), "sup_wpa", 0);
    assert_eq!(refused, Err(DeviceError::Firmware(bcme::UNSUPPORTED)));
    assert_eq!(refused.unwrap_err().errno(), Errno::NotSupported);
}

#[test]
fn a_setting_the_firmware_lacks_is_optional_and_nothing_else_is() {
    assert_eq!(
        optional(Err(DeviceError::Firmware(bcme::UNSUPPORTED))),
        Ok(())
    );
    for failure in [
        DeviceError::Firmware(bcme::BAD_LEN),
        DeviceError::TimedOut,
        DeviceError::Malformed,
    ] {
        assert_eq!(optional(Err(failure)), Err(failure));
    }
}

#[test]
fn a_command_nobody_answers_times_out() {
    let mut device = device();
    dongle(&mut device).firmware.silent = true;
    assert_eq!(
        device.set_int(&mut Collect::default(), "mpc", 1),
        Err(DeviceError::TimedOut)
    );
}

#[test]
fn what_arrives_while_a_command_waits_reaches_the_sink() {
    let mut device = device();
    let card = dongle(&mut device);
    card.queue(1, &event(16, 0, 0, 1, [2, 0, 0, 0, 0, 7], &[]));
    card.queue(2, &data(b"an ethernet frame"));
    let mut sink = Collect::default();
    device.set_int(&mut sink, "mpc", 1).unwrap();
    assert_eq!(sink.events, [(16, 0)]);
    assert_eq!(sink.data, [b"an ethernet frame".to_vec()]);
}

/// Regression: the firmware's answer to a set echoes what it carried, and
/// part of the key it echoed stayed in the region.
#[test]
fn a_command_carrying_a_secret_leaves_nothing_in_the_region() {
    let mut device = device();
    let key = [0x5Au8; 32];
    device
        .set_var(&mut Collect::default(), "wsec_key", &key, true)
        .unwrap();
    let region = dongle(&mut device).region();
    assert!(!region.contains(&0x5A), "no byte of the key is left");
    assert_eq!(
        dongle(&mut device).firmware.last_set("wsec_key"),
        Some(key.to_vec()),
        "and it reached the firmware"
    );
}

#[test]
fn a_secret_command_nobody_answers_still_leaves_nothing() {
    let mut device = device();
    dongle(&mut device).firmware.silent = true;
    assert_eq!(
        device.set_var(&mut Collect::default(), "wsec_key", &[0x5A; 32], true),
        Err(DeviceError::TimedOut)
    );
    assert!(!dongle(&mut device).region().contains(&0x5A));
}

#[test]
fn a_data_frame_waits_for_credit_within_the_bound() {
    let mut device = device();
    let mut sink = Collect::default();
    assert_eq!(
        device.send_data_waiting(&mut sink, 7, b"eapol"),
        Err(DeviceError::TimedOut),
        "no credit is granted before the firmware speaks"
    );
    dongle(&mut device).queue(1, &event(16, 0, 0, 0, [0; 6], &[]));
    device.send_data_waiting(&mut sink, 7, b"eapol").unwrap();
    assert_eq!(dongle(&mut device).firmware.data, [b"eapol".to_vec()]);
    let sent = dongle(&mut device).from_host.pop().unwrap();
    assert_eq!(
        &sent[12..16],
        &[0x20, 7, 0, 0],
        "the priority in its header"
    );
}

#[test]
fn taking_the_interrupt_acknowledges_it_and_draining_reads_what_waits() {
    let mut device = device();
    dongle(&mut device).armed = true;
    dongle(&mut device).queue(1, &event(69, 0, 0, 0, [0; 6], &[]));
    let mut sink = Collect::default();
    device.drain(&mut sink).unwrap();
    assert!(sink.events.is_empty(), "nothing is read before it is noted");
    device.take_interrupt().unwrap();
    assert_eq!(
        dongle(&mut device).word(CORES[3].base + 0x20),
        0,
        "acknowledged"
    );
    assert!(dongle(&mut device).armed, "armed again");
    assert!(sink.events.is_empty(), "taking it reads nothing");
    device.drain(&mut sink).unwrap();
    assert_eq!(sink.events, [(69, 0)]);
}

#[test]
fn every_command_returns_with_the_interrupt_armed() {
    let mut device = device();
    device.set_int(&mut Collect::default(), "mpc", 1).unwrap();
    assert!(
        dongle(&mut device).armed,
        "the serve loop wakes on nothing else"
    );
    dongle(&mut device).firmware.silent = true;
    let _ = device.set_int(&mut Collect::default(), "mpc", 1);
    assert!(dongle(&mut device).armed, "nor after a timeout");
}

/// A clock a millisecond on at every reading, as time passes while a card
/// is read.
#[derive(Default)]
struct TickingDelay {
    now: core::cell::Cell<u64>,
}

impl Delay for TickingDelay {
    fn delay_us(&self, us: u32) {
        self.now.set(self.now.get() + u64::from(us));
    }

    fn now_us(&self) -> u64 {
        self.now.set(self.now.get() + 1_000);
        self.now.get()
    }
}

#[test]
fn a_command_amid_endless_frames_still_times_out() {
    const RUNTS: usize = 1_000_000;
    let mut device = Device::new(
        Backplane::new(Dongle::new(6)),
        Sdpcm::new(CORES[3].base),
        TickingDelay::default(),
    );
    let card = device.backplane().card();
    card.firmware.silent = true;
    card.runts = RUNTS;
    card.queue(1, &event(69, 0, 0, 0, [0; 6], &[]));
    assert_eq!(
        device.set_int(&mut Collect::default(), "mpc", 1),
        Err(DeviceError::TimedOut)
    );
    assert!(
        device.backplane().card().runts > 0,
        "the deadline ended the wait, not the card falling quiet"
    );
}
