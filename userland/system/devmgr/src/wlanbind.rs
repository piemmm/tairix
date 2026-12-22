//! Handing a radio's control channel to the wireless service.
//!
//! A radio serves its frames to the network stack and its control —
//! scanning, joining, the handshakes — to the wireless service over a
//! `wlanchan` channel it publishes beside its `netchan`. Once the stack holds
//! the radio's interface, the control channel is handed to the service under
//! the name that interface has there, and handed over again when the name
//! changes, so the service and the stack always speak of a radio by one
//! name. A driver that restarts publishes a newer channel under the same
//! device, which is handed over under the same name; a device that leaves
//! has its channel let go. A hand-off that fails (the service is not up yet,
//! or refuses) is retried at the next reaction, never fatal.

use alloc::collections::BTreeMap;

use tairix_abi::net_ipc::IF_NAME_LEN;
use tairix_abi::Errno;
use tairix_log::{EventId, Field, FieldValue, Level, Sink};

use crate::events;
use crate::handoff::{self, Ledger};
use crate::netbind::DeviceChannels;

/// The device manager's calls into the wireless service, behind a seam so
/// the policy is host-testable. The production implementation calls the
/// service's endpoint with
/// [`WlanDeviceRequest`](tairix_abi::wlan::WlanDeviceRequest) frames, which
/// the service admits under the device manager's `CAP_NET_ADMIN`.
pub trait WlandBind {
    /// Hand the radio whose control channel is `endpoint`, published as the
    /// node `channel`, to the wireless service under `iface`.
    ///
    /// # Errors
    ///
    /// The service's refusal, or a transport failure.
    fn bind_device(
        &mut self,
        endpoint: u64,
        iface: &[u8; IF_NAME_LEN],
        channel: u32,
    ) -> Result<(), Errno>;

    /// Tell the wireless service the radio whose control channel is the node
    /// `channel` left the tree.
    ///
    /// # Errors
    ///
    /// The service's refusal — [`Errno::NotFound`] for a channel it does not
    /// hold — or a transport failure.
    fn unbind_device(&mut self, channel: u32) -> Result<(), Errno>;
}

/// A radio's control channel handed to the wireless service.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct BoundRadio {
    /// The device node the channel was published under.
    pub device: u32,
    /// The name it was handed over under.
    pub iface: [u8; IF_NAME_LEN],
}

/// The device manager's memory of which control channels it has handed to
/// the wireless service, by the node each was published as.
pub type WlanBindState = Ledger<u32, BoundRadio>;

/// Bring the wireless service's radios in step with `live` through `wland`:
/// let go each radio whose device left, and hand each live control channel
/// over under `names`, the name the network stack has for each device's
/// interface — a radio the stack does not hold yet waits for it.
pub fn bind_radios(
    live: &BTreeMap<u32, DeviceChannels>,
    names: &BTreeMap<u32, [u8; IF_NAME_LEN]>,
    state: &mut WlanBindState,
    wland: &mut dyn WlandBind,
    sink: &dyn Sink,
) {
    state.begin();
    let control_of = |device: u32| live.get(&device).and_then(|channels| channels.control);
    state.release(
        |node, radio| control_of(radio.device).map(|channel| channel.node) != Some(node),
        |node, radio| match control_of(radio.device) {
            // A newer channel of the same device, handed over below under the
            // same name: the service moves the radio onto it.
            Some(_) => Ok(()),
            None => wland.unbind_device(node),
        },
        |_, radio| {
            if control_of(radio.device).is_none() {
                audit(
                    sink,
                    events::WLAND_UNBOUND,
                    Level::Info,
                    "radio left the tree; its control channel let go",
                    &radio.iface,
                    None,
                );
            }
        },
        |_, radio, err| {
            audit(
                sink,
                events::WLAND_BIND_FAILED,
                Level::Warn,
                "radio control-channel release failed; will retry",
                &radio.iface,
                Some(err),
            );
        },
    );
    for (&device, channels) in live {
        let (Some(channel), Some(&iface)) = (channels.control, names.get(&device)) else {
            continue;
        };
        if state
            .get(channel.node)
            .is_some_and(|radio| radio.iface == iface)
        {
            continue;
        }
        let handed = state.hand_over(channel.node, || {
            wland
                .bind_device(channel.endpoint, &iface, channel.node)
                .map(|()| BoundRadio { device, iface })
        });
        match handed {
            Ok(_) => audit(
                sink,
                events::WLAND_BOUND,
                Level::Info,
                "radio control channel handed to the wireless service",
                &iface,
                None,
            ),
            Err(err) => audit(
                sink,
                events::WLAND_BIND_FAILED,
                Level::Warn,
                "radio control-channel hand-off failed; will retry",
                &iface,
                Some(err),
            ),
        }
    }
}

fn audit(
    sink: &dyn Sink,
    id: EventId,
    level: Level,
    message: &'static str,
    iface: &[u8; IF_NAME_LEN],
    error: Option<Errno>,
) {
    let named = Field {
        key: "iface",
        value: FieldValue::Str(tairix_abi::net_ipc::if_name_str(iface)),
    };
    handoff::audit(sink, id, level, message, named, None, error);
}

#[cfg(test)]
#[path = "wlanbind_tests.rs"]
mod tests;
