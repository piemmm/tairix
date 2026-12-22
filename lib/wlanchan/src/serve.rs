//! A radio driver's serve loop (`plans/WIRELESS.md` §3): the device's frames
//! over `netchan-v1` and its control over `wlanchan-v1`, from one wait set.
//!
//! The frame channel holds the device; the control channel borrows it for
//! each of its calls and wakes. The device's wake runs the frame path and then
//! lets the radio report, and so does every frame call and every control call,
//! so an EAPOL frame the frame path diverted, or a frame or event a control
//! call met while it waited on the device, reaches its consumer without
//! waiting for another interrupt. Before each park the frame channel follows
//! the link, so the stack hears at once of a port the control path opened or
//! closed.
//! Both channels' nodes are published before the driver's node settles, so
//! the device manager never sees a radio with only its frames.
//!
//! Compiled only for the bare-metal targets a driver binary is built for.

use alloc::vec;
use alloc::vec::Vec;

use tairix_abi::driver::net::Net;
use tairix_abi::driver::wlan_channel::{
    WLANCHAN_NODE_COMPATIBLE, WLAN_CHANNEL_ENDPOINTS, WLAN_CHANNEL_MAX_REPLY,
    WLAN_CHANNEL_MAX_REQUEST,
};
use tairix_abi::driver::DeviceWake;
use tairix_abi::reply::encode_status_reply;
use tairix_abi::time::NO_TIMEOUT_NS;
use tairix_abi::waitset::{WaitSetOp, WaitSourceKind};
use tairix_abi::{CapabilityId, DriverError, Errno, HwDeviceClass, Origin, PROC_ID_HEX_LEN};
use tairix_drvrt::exit::{end, error, step, DriverExit};
use tairix_drvrt::serve::{
    instance_field, log_event, publish_channels, BoundChannel, ChannelNode, DeviceChannel,
};
use tairix_log::{EventId, Field, FieldValue, Level};
use tairix_netchan::NetChannel;
use tairix_rt::room::RoomMember;
use tairix_rt::ServedCall;
use tairix_util::secret::wipe;

use crate::{Answer, Radio, WlanChannelServer};

/// Diagnostic event id: the radio's channels are published and serve.
const WLANCHAN_READY: EventId = EventId(29_200);

/// Audit event id: a call from outside the attached wireless service refused.
const WLANCHAN_REFUSED: EventId = EventId(29_201);

/// Diagnostic event id: events the wireless service never got; carries the
/// running total, recorded each time it doubles.
const WLANCHAN_EVENTS_LOST: EventId = EventId(29_202);

// The loop's wait-set tokens.
const FRAMES_CALL: u64 = 1;
const FRAMES_ROOM: u64 = 2;
const CONTROL_CALL: u64 = 3;
const CONTROL_ROOM: u64 = 4;
const WAKE: u64 = 5;

/// Calls the wireless service may hold at the control endpoint at once. It
/// waits on each reply before its next call, so this is a fail-closed memory
/// bound, not a capacity.
const ENDPOINT_DEPTH: usize = 4;

/// The control channel, served restricted-sender to holders of
/// `CAP_NET_RAW`; the server admits the wireless service alone.
const CHANNEL: DeviceChannel = DeviceChannel {
    block: WLAN_CHANNEL_ENDPOINTS,
    gate: CapabilityId::NET_RAW,
    max_request: WLAN_CHANNEL_MAX_REQUEST,
    max_reply: WLAN_CHANNEL_MAX_REPLY,
    per_sender: ENDPOINT_DEPTH,
};

/// A radio's `wlanchan-v1` control channel as one member of its driver's
/// serve loop: the endpoint it claimed and the events owed the wireless
/// service. The radio is lent to it for each call and wake.
pub struct WlanChannel {
    server: WlanChannelServer,
    channel: BoundChannel,
    request: Vec<u8>,
    reply: Vec<u8>,
    room: RoomMember,
}

impl WlanChannel {
    /// Claim the node's control endpoint and join the wait set `set`: calls
    /// under `call`, room for events owed under `room`. The driver publishes
    /// [`Self::node`] once all its channels are open.
    ///
    /// # Errors
    ///
    /// The driver's exit status, its reason already recorded.
    pub fn open(set: u64, call: u64, room: u64) -> Result<Self, i32> {
        let channel = CHANNEL.bind().map_err(|errno| {
            end(
                DriverExit::NoService,
                &[
                    step("wlanchan: the node's control endpoint could not be bound"),
                    error(DriverError::from_errno(errno)),
                ],
            )
        })?;
        let endpoint = channel.endpoint();
        if tairix_rt::waitset_ctl(
            set,
            WaitSetOp::Add,
            WaitSourceKind::Endpoint,
            endpoint,
            call,
        ) != 0
        {
            return Err(end(
                DriverExit::NoService,
                &[step(
                    "wlanchan: the control endpoint could not join the wait set",
                )],
            ));
        }
        Ok(Self {
            server: WlanChannelServer::default(),
            channel,
            request: vec![0; WLAN_CHANNEL_MAX_REQUEST],
            reply: vec![0; WLAN_CHANNEL_MAX_REPLY],
            room: RoomMember::new(set, room),
        })
    }

    /// The node the driver publishes for this channel.
    #[must_use]
    pub fn node(&self) -> ChannelNode<'static> {
        ChannelNode {
            class: HwDeviceClass::Network,
            compatible: WLANCHAN_NODE_COMPATIBLE,
            endpoint: self.channel.endpoint(),
            facts: &[],
        }
    }

    /// How long the loop may park for this channel, the room member armed
    /// while events wait on room and the losses recorded. Unbounded but for
    /// events waiting on kernel memory, whose retry falls due.
    pub fn timeout<R: Radio>(&mut self, radio: &mut R) -> u64 {
        loop {
            // The clock is read only while events wait on kernel memory.
            let timeout = if self.server.starved() {
                self.server
                    .retry_starved(radio, tairix_rt::clock_get(), post)
                    .unwrap_or(NO_TIMEOUT_NS)
            } else {
                NO_TIMEOUT_NS
            };
            if self.room.keep_on(self.server.room()) {
                report_lost(&mut self.server);
                return timeout;
            }
            // They wait on the timed retry instead.
            self.server.watch_refused();
        }
    }

    /// Room at the wireless service's port: post what waited for it.
    pub fn on_room<R: Radio>(&mut self, radio: &mut R) {
        self.server.retry_room(radio, post);
    }

    /// The device signalled, or its frame path ran: post what `radio` raised.
    pub fn on_device<R: Radio>(&mut self, radio: &mut R) {
        self.server.collect(radio, tairix_rt::clock_get());
        self.server.flush(radio, post);
    }

    /// Serve one call to `radio`: answer it for its caller's attested origin,
    /// erase what it carried — a key, a password, a handshake frame — and post
    /// what it raised.
    pub fn on_call<R: Radio>(&mut self, radio: &mut R) {
        let endpoint = self.channel.endpoint();
        let Ok(Some(ServedCall { ticket, len })) =
            tairix_rt::call_recv_ready(endpoint, &mut self.request)
        else {
            return;
        };
        let reply_len = self.answer(radio, ticket, len);
        wipe(&mut self.request[..len]);
        let _ = tairix_rt::call_reply(endpoint, ticket, &self.reply[..reply_len]);
        self.server.flush(radio, post);
    }

    /// Answer the call `ticket`, its first `len` request bytes, into the
    /// reply buffer, answering the reply's length.
    fn answer<R: Radio>(&mut self, radio: &mut R, ticket: u64, len: usize) -> usize {
        let caller = match tairix_rt::peer_origin(self.channel.endpoint(), ticket) {
            Ok(caller) => caller,
            Err(errno) => {
                let frame = encode_status_reply(Err(errno));
                self.reply[..frame.len()].copy_from_slice(&frame);
                return frame.len();
            }
        };
        let answer = self.server.handle(
            radio,
            &caller,
            &self.request[..len],
            tairix_rt::clock_get(),
            &mut self.reply,
        );
        if let Answer::Refused(_) = answer {
            audit_refusal(&caller);
        }
        answer.reply_len()
    }
}

/// Serve the radio `device` for the life of its driver: its frames over
/// `netchan-v1` and its control over `wlanchan-v1`, woken by `wake`, the
/// device's own wake source. A port wake is the device's to drain in
/// [`Net::ack_interrupt`].
///
/// A radio holds back data, never its own events, while its completion
/// sources are masked: the frame channel masks them whenever no stack is
/// attached or the stack's ring is full, and the wireless service must still
/// hear the radio then. Never returns on the success path; every set-up
/// refusal ends the driver with its reason recorded.
pub fn serve_radio<D: Net + Radio>(device: D, wake: DeviceWake) -> i32 {
    let set = tairix_rt::waitset_create();
    let Ok(set) = u64::try_from(set) else {
        return end(
            DriverExit::NoService,
            &[step("wlanchan: the serve wait set could not be created")],
        );
    };
    let mut frames = match NetChannel::open(device, set, FRAMES_CALL, FRAMES_ROOM) {
        Ok(frames) => frames,
        Err(status) => return status,
    };
    let mut control = match WlanChannel::open(set, CONTROL_CALL, CONTROL_ROOM) {
        Ok(control) => control,
        Err(status) => return status,
    };
    let (kind, id) = wake.member();
    if tairix_rt::waitset_ctl(set, WaitSetOp::Add, kind, id, WAKE) != 0 {
        return end(
            DriverExit::NoService,
            &[step(
                "wlanchan: the device's wake could not join the wait set",
            )],
        );
    }
    if let Err(errno) = publish_channels(&[frames.node(), control.node()]) {
        return end(
            DriverExit::NoService,
            &[
                step("wlanchan: the radio's channel nodes could not be published"),
                error(DriverError::from_errno(errno)),
            ],
        );
    }
    log_event(
        Level::Info,
        WLANCHAN_READY,
        "wlanchan: the radio's channels serve",
        &[],
    );
    loop {
        // Every control path may move the port — a call, the radio's own
        // events, letting the radio go — and no interrupt says so.
        let control_timeout = control.timeout(frames.device_mut());
        frames.follow_link();
        let busy = frames.device_mut().busy();
        let timeout = if busy {
            0
        } else {
            frames.timeout().min(control_timeout)
        };
        let token = match tairix_rt::waitset_wait(set, timeout) {
            Ok(Some(token)) => token,
            // Nothing else is ready: the device's unfinished work is next.
            Ok(None) if busy => WAKE,
            // A memory retry fell due, offered on the next turn.
            Ok(None) => continue,
            Err(_) => {
                return end(
                    DriverExit::ServeFailed,
                    &[step("wlanchan: the serve wait set faulted")],
                );
            }
        };
        match token {
            WAKE => {
                frames.on_device();
                control.on_device(frames.device_mut());
            }
            FRAMES_CALL => {
                frames.on_call();
                control.on_device(frames.device_mut());
            }
            FRAMES_ROOM => frames.on_room(),
            CONTROL_CALL => {
                control.on_call(frames.device_mut());
                frames.on_device();
                control.on_device(frames.device_mut());
            }
            CONTROL_ROOM => control.on_room(frames.device_mut()),
            _ => {}
        }
        if frames.device_mut().failed() {
            return end(
                DriverExit::DeviceFault,
                &[step(
                    "wlanchan: the radio failed; its driver ends to be loaded again",
                )],
            );
        }
    }
}

/// Post the event `frame` to the wireless service's `port`.
fn post(port: u64, frame: &[u8]) -> Result<(), Errno> {
    tairix_rt::ipc_send(port, frame)
}

fn audit_refusal(caller: &Origin) {
    let mut hex = [0u8; PROC_ID_HEX_LEN];
    log_event(
        Level::Warn,
        WLANCHAN_REFUSED,
        "wlanchan: a call from outside the attached wireless service refused",
        &[
            instance_field("caller", caller.proc_id(), &mut hex),
            Field {
                key: "uid",
                value: FieldValue::UnsignedInt(u64::from(caller.uid())),
            },
        ],
    );
}

/// Record how many events the wireless service never got, once the count has
/// doubled since it was last recorded.
fn report_lost(server: &mut WlanChannelServer) {
    let Some(total) = server.lost_to_report() else {
        return;
    };
    log_event(
        Level::Warn,
        WLANCHAN_EVENTS_LOST,
        "wlanchan: events the wireless service never got were given up",
        &[Field {
            key: "total",
            value: FieldValue::UnsignedInt(total),
        }],
    );
}
