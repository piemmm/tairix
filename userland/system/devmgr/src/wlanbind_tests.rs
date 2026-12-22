//! Radios' control channels handed to the wireless service: under the
//! stack's name, again on a rename or a restart, let go when the device
//! leaves, retried when refused.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use tairix_abi::net_ipc::IF_NAME_LEN;
use tairix_abi::Errno;
use tairix_log::{Event, Sink};

use super::{bind_radios, WlanBindState, WlandBind};
use crate::netbind::{Channel, DeviceChannels};

struct NullSink;

impl Sink for NullSink {
    fn write_event(&self, _event: &Event<'_>) {}
}

#[derive(Default)]
struct Recorded {
    binds: Vec<(u64, [u8; IF_NAME_LEN], u32)>,
    unbinds: Vec<u32>,
    refuse: Option<Errno>,
}

impl WlandBind for Recorded {
    fn bind_device(
        &mut self,
        endpoint: u64,
        iface: &[u8; IF_NAME_LEN],
        channel: u32,
    ) -> Result<(), Errno> {
        self.binds.push((endpoint, *iface, channel));
        self.refuse.map_or(Ok(()), Err)
    }

    fn unbind_device(&mut self, channel: u32) -> Result<(), Errno> {
        self.unbinds.push(channel);
        self.refuse.map_or(Ok(()), Err)
    }
}

fn name(text: &str) -> [u8; IF_NAME_LEN] {
    let mut out = [0u8; IF_NAME_LEN];
    out[..text.len()].copy_from_slice(text.as_bytes());
    out
}

/// A radio device whose frames are the node `frames` and whose control is
/// the node `control`, served on `endpoint`.
fn radio(frames: u32, control: u32, endpoint: u64) -> DeviceChannels {
    DeviceChannels {
        frames: Some(Channel {
            node: frames,
            endpoint: endpoint - 1,
        }),
        control: Some(Channel {
            node: control,
            endpoint,
        }),
    }
}

fn pass(
    live: &BTreeMap<u32, DeviceChannels>,
    names: &BTreeMap<u32, [u8; IF_NAME_LEN]>,
    state: &mut WlanBindState,
    wland: &mut Recorded,
) {
    bind_radios(live, names, state, wland, &NullSink);
}

#[test]
fn a_radio_waits_for_the_stack_and_takes_its_name() {
    let live = BTreeMap::from([(20, radio(2, 3, 301))]);
    let mut state = WlanBindState::default();
    let mut wland = Recorded::default();
    pass(&live, &BTreeMap::new(), &mut state, &mut wland);
    assert!(wland.binds.is_empty(), "the stack holds no interface yet");
    let names = BTreeMap::from([(20, name("wlan0"))]);
    pass(&live, &names, &mut state, &mut wland);
    pass(&live, &names, &mut state, &mut wland);
    assert_eq!(wland.binds, [(301, name("wlan0"), 3)], "handed over once");
}

#[test]
fn a_wired_device_is_never_handed_to_the_wireless_service() {
    let live = BTreeMap::from([(
        20,
        DeviceChannels {
            frames: Some(Channel {
                node: 2,
                endpoint: 300,
            }),
            control: None,
        },
    )]);
    let mut state = WlanBindState::default();
    let mut wland = Recorded::default();
    pass(
        &live,
        &BTreeMap::from([(20, name("net0"))]),
        &mut state,
        &mut wland,
    );
    assert!(wland.binds.is_empty());
}

#[test]
fn a_rename_in_the_stack_is_handed_over_again() {
    let live = BTreeMap::from([(20, radio(2, 3, 301))]);
    let mut state = WlanBindState::default();
    let mut wland = Recorded::default();
    pass(
        &live,
        &BTreeMap::from([(20, name("wlan0"))]),
        &mut state,
        &mut wland,
    );
    pass(
        &live,
        &BTreeMap::from([(20, name("wifi"))]),
        &mut state,
        &mut wland,
    );
    assert_eq!(
        wland.binds,
        [(301, name("wlan0"), 3), (301, name("wifi"), 3)]
    );
    assert!(wland.unbinds.is_empty());
}

#[test]
fn a_restarted_drivers_channel_takes_the_radios_name_and_a_departure_lets_it_go() {
    let names = BTreeMap::from([(20, name("wlan0"))]);
    let mut state = WlanBindState::default();
    let mut wland = Recorded::default();
    pass(
        &BTreeMap::from([(20, radio(2, 3, 301))]),
        &names,
        &mut state,
        &mut wland,
    );
    pass(
        &BTreeMap::from([(20, radio(8, 9, 301))]),
        &names,
        &mut state,
        &mut wland,
    );
    assert_eq!(
        wland.binds,
        [(301, name("wlan0"), 3), (301, name("wlan0"), 9)]
    );
    assert!(wland.unbinds.is_empty(), "the device never left");
    pass(&BTreeMap::new(), &names, &mut state, &mut wland);
    assert_eq!(wland.unbinds, [9]);
    pass(&BTreeMap::new(), &names, &mut state, &mut wland);
    assert_eq!(wland.unbinds, [9], "let go once");
}

#[test]
fn a_refusal_is_retried_and_a_reoffer_hands_everything_over_again() {
    let live = BTreeMap::from([(20, radio(2, 3, 301))]);
    let names = BTreeMap::from([(20, name("wlan0"))]);
    let mut state = WlanBindState::default();
    let mut wland = Recorded {
        refuse: Some(Errno::NotFound),
        ..Recorded::default()
    };
    pass(&live, &names, &mut state, &mut wland);
    assert!(state.has_deferred_work());
    wland.refuse = None;
    pass(&live, &names, &mut state, &mut wland);
    assert!(!state.has_deferred_work());
    state.reoffer();
    assert!(state.has_deferred_work());
    pass(&live, &names, &mut state, &mut wland);
    assert_eq!(wland.binds.len(), 3);
}

#[test]
fn a_release_the_service_cannot_take_is_retried() {
    let names = BTreeMap::from([(20, name("wlan0"))]);
    let mut state = WlanBindState::default();
    let mut wland = Recorded::default();
    pass(
        &BTreeMap::from([(20, radio(2, 3, 301))]),
        &names,
        &mut state,
        &mut wland,
    );
    wland.refuse = Some(Errno::WouldBlock);
    pass(&BTreeMap::new(), &names, &mut state, &mut wland);
    assert!(state.has_deferred_work());
    wland.refuse = None;
    pass(&BTreeMap::new(), &names, &mut state, &mut wland);
    assert_eq!(wland.unbinds, [3, 3]);
    assert!(!state.has_deferred_work());
}
