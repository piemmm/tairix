//! The processor's protocol above the bus: commands as BCDC control
//! messages, data behind a BDC header, and events as Broadcom link-control
//! frames.
//!
//! Reference: the ISC-licensed Linux brcmfmac `bcdc.c`, `fwil.c` and
//! `fweh.c`.

use tairix_abi::Errno;

/// A command's header.
pub const DCMD_HEADER_LEN: usize = 16;

/// The most one control frame carries, header and payload: a command's
/// input must fit it, while its response may be longer.
pub const CONTROL_FRAME_MAX: usize = 1518;

/// The largest response a command asks for.
pub const DCMD_MAXLEN: usize = 8192;

const FLAG_ERROR: u32 = 0x01;
const FLAG_SET: u32 = 0x02;
const ID_SHIFT: u32 = 16;

/// Get a variable: the name, a NUL, any parameters.
pub const GET_VAR: u32 = 262;
/// Set a variable: the name, a NUL, the value.
pub const SET_VAR: u32 = 263;

/// Commands by number.
pub mod cmd {
    /// The firmware's interface version; 1 for the 802.11n chanspec layout.
    pub const GET_VERSION: u32 = 1;
    /// Bring the interface up.
    pub const UP: u32 = 2;
    /// Take it down.
    pub const DOWN: u32 = 3;
    /// Infrastructure (station) mode.
    pub const SET_INFRA: u32 = 20;
    /// The radio's software switch.
    pub const SET_RADIO: u32 = 38;
    /// Leave the network.
    pub const DISASSOC: u32 = 52;
    /// Power-save mode, one of [`pm`](super::pm).
    pub const SET_PM: u32 = 86;
    /// Let the joined AP's data through, its handshake done.
    pub const SET_SCB_AUTHORIZE: u32 = 121;
    /// The joined link's signal.
    pub const GET_RSSI: u32 = 127;
    /// The noise floor.
    pub const GET_PHY_NOISE: u32 = 135;
    /// The dwell on each channel of an active scan.
    pub const SET_SCAN_CHANNEL_TIME: u32 = 185;
    /// The dwell while unassociated.
    pub const SET_SCAN_UNASSOC_TIME: u32 = 187;
    /// Frame bursting.
    pub const SET_FAKEFRAG: u32 = 219;
    /// The dwell on each channel of a passive scan.
    pub const SET_SCAN_PASSIVE_TIME: u32 = 258;
}

/// The power-save modes [`cmd::SET_PM`] sets.
pub mod pm {
    /// Always awake.
    pub const OFF: u32 = 0;
    /// Asleep between beacons, awake at once for traffic.
    pub const FAST: u32 = 2;
}

/// The firmware's refusals that a caller acts on.
pub mod bcme {
    /// The interface must be down for this.
    pub const NOT_DOWN: i32 = -5;
    /// Busy.
    pub const BUSY: i32 = -16;
    /// Not associated.
    pub const NOT_ASSOCIATED: i32 = -17;
    /// Not supported by this firmware.
    pub const UNSUPPORTED: i32 = -23;
    /// A length it refuses.
    pub const BAD_LEN: i32 = -24;
    /// Already associated.
    pub const ASSOCIATED: i32 = -28;
    /// Not found.
    pub const NOT_FOUND: i32 = -30;
}

/// The errno a firmware refusal `code` becomes.
#[must_use]
pub const fn firmware_errno(code: i32) -> Errno {
    match code {
        bcme::NOT_DOWN | bcme::BUSY => Errno::Busy,
        bcme::NOT_ASSOCIATED => Errno::NotConnected,
        bcme::UNSUPPORTED => Errno::NotSupported,
        bcme::BAD_LEN => Errno::LengthOutOfRange,
        bcme::ASSOCIATED => Errno::AlreadyExists,
        bcme::NOT_FOUND => Errno::NotFound,
        _ => Errno::DeviceFault,
    }
}

/// Write a command's header: `cmd`, its buffer of `len` bytes, set or get,
/// and the request id `id` its response is matched by.
pub fn encode_dcmd(out: &mut [u8; DCMD_HEADER_LEN], cmd: u32, len: u32, set: bool, id: u16) {
    let flags = u32::from(id) << ID_SHIFT | if set { FLAG_SET } else { 0 };
    out[..4].copy_from_slice(&cmd.to_le_bytes());
    out[4..8].copy_from_slice(&len.to_le_bytes());
    out[8..12].copy_from_slice(&flags.to_le_bytes());
    out[12..].fill(0);
}

/// A command's response.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Response<'a> {
    /// The request it answers.
    pub id: u16,
    /// The command.
    pub cmd: u32,
    /// The firmware's refusal, if it refused.
    pub refusal: Option<i32>,
    /// What it returned.
    pub payload: &'a [u8],
}

/// Decode a control frame's payload as a command's response, or [`None`]
/// for one too short to be one.
#[must_use]
pub fn decode_response(frame: &[u8]) -> Option<Response<'_>> {
    let (head, payload) = frame.split_first_chunk::<DCMD_HEADER_LEN>()?;
    let word = |at: usize| u32::from_le_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
    let flags = word(8);
    let [_, _, id_low, id_high] = flags.to_le_bytes();
    let status = i32::from_le_bytes(word(12).to_le_bytes());
    Some(Response {
        id: u16::from_le_bytes([id_low, id_high]),
        cmd: word(0),
        refusal: (flags & FLAG_ERROR != 0).then_some(status),
        payload,
    })
}

/// A data frame's header.
pub const BDC_HEADER_LEN: usize = 4;

const BDC_VERSION: u8 = 2;

/// Write a data frame's header for 802.1D priority `priority`.
pub fn encode_bdc(out: &mut [u8; BDC_HEADER_LEN], priority: u8) {
    *out = [BDC_VERSION << 4, priority & 0x7, 0, 0];
}

/// The Ethernet frame behind a received data or event frame's header, or
/// [`None`] for one of another version, another interface, or no frame.
#[must_use]
pub fn decode_bdc(frame: &[u8]) -> Option<&[u8]> {
    let (head, rest) = frame.split_first_chunk::<BDC_HEADER_LEN>()?;
    if head[0] >> 4 != BDC_VERSION || head[2] & 0x0F != 0 {
        return None;
    }
    let ethernet = rest.get(usize::from(head[3]) * 4..)?;
    (!ethernet.is_empty()).then_some(ethernet)
}

/// Write `name`, its NUL and `value` into `out`, answering the length.
///
/// # Errors
///
/// [`Errno::BufferTooSmall`] if `out` cannot hold them.
pub fn encode_iovar(out: &mut [u8], name: &str, value: &[u8]) -> Result<usize, Errno> {
    let len = name.len() + 1 + value.len();
    let frame = out.get_mut(..len).ok_or(Errno::BufferTooSmall)?;
    frame[..name.len()].copy_from_slice(name.as_bytes());
    frame[name.len()] = 0;
    frame[name.len() + 1..].copy_from_slice(value);
    Ok(len)
}

/// The ethertype events arrive under.
const ETHERTYPE_LINK_CTL: u16 = 0x886C;
const BROADCOM_OUI: [u8; 3] = [0x00, 0x10, 0x18];
const SUBTYPE_EVENT: u16 = 1;

/// Where an event's data starts in its frame.
pub const EVENT_HEADER_LEN: usize = 72;

/// Event codes.
pub mod event {
    /// A join finished.
    pub const SET_SSID: u32 = 0;
    /// An authentication finished.
    pub const AUTH: u32 = 3;
    /// The station deauthenticated.
    pub const DEAUTH: u32 = 5;
    /// The AP deauthenticated the station.
    pub const DEAUTH_IND: u32 = 6;
    /// An association finished.
    pub const ASSOC: u32 = 7;
    /// A reassociation finished.
    pub const REASSOC: u32 = 9;
    /// The AP disassociated the station.
    pub const DISASSOC_IND: u32 = 12;
    /// The link came up or went down.
    pub const LINK: u32 = 16;
    /// The signal crossed a threshold.
    pub const RSSI: u32 = 56;
    /// A scan result, or a scan's end.
    pub const ESCAN_RESULT: u32 = 69;
    /// The firmware asks the host to authenticate with SAE.
    pub const EXT_AUTH_REQ: u32 = 187;
    /// An authentication frame for the host.
    pub const EXT_AUTH_FRAME_RX: u32 = 188;
    /// One past the highest code.
    pub const COUNT: u32 = 197;
}

/// Event statuses.
pub mod status {
    /// Success.
    pub const SUCCESS: u32 = 0;
    /// Timed out.
    pub const TIMEOUT: u32 = 2;
    /// No network answered.
    pub const NO_NETWORKS: u32 = 3;
    /// More of a scan's results follow.
    pub const PARTIAL: u32 = 8;
}

/// The event flag marking a link up.
pub const FLAG_LINK: u16 = 0x01;

/// A firmware event.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Event<'a> {
    /// Its code.
    pub code: u32,
    /// Its flags.
    pub flags: u16,
    /// Its status.
    pub status: u32,
    /// Its reason.
    pub reason: u32,
    /// The address it concerns.
    pub addr: [u8; 6],
    /// Its data.
    pub data: &'a [u8],
}

/// Decode an event frame — the Ethernet frame behind its BDC header — or
/// [`None`] for one that is not a well-formed event.
#[must_use]
pub fn decode_event(frame: &[u8]) -> Option<Event<'_>> {
    let head = frame.get(..EVENT_HEADER_LEN)?;
    let be16 = |at: usize| u16::from_be_bytes([head[at], head[at + 1]]);
    let be32 = |at: usize| u32::from_be_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
    if be16(12) != ETHERTYPE_LINK_CTL || head[19..22] != BROADCOM_OUI || be16(22) != SUBTYPE_EVENT {
        return None;
    }
    let datalen = usize::try_from(be32(44)).ok()?;
    let data = frame.get(EVENT_HEADER_LEN..EVENT_HEADER_LEN.checked_add(datalen)?)?;
    let mut addr = [0u8; 6];
    addr.copy_from_slice(&head[48..54]);
    Some(Event {
        code: be32(28),
        flags: be16(26),
        status: be32(32),
        reason: be32(36),
        addr,
        data,
    })
}

/// The event mask bytes for codes below [`event::COUNT`].
pub const EVENT_MASK_LEN: usize = (event::COUNT as usize).div_ceil(8);

/// The mask enabling `codes`.
#[must_use]
pub fn event_mask(codes: &[u32]) -> [u8; EVENT_MASK_LEN] {
    let mut mask = [0u8; EVENT_MASK_LEN];
    for &code in codes {
        if let Some(byte) = usize::try_from(code / 8)
            .ok()
            .and_then(|at| mask.get_mut(at))
        {
            *byte |= 1 << (code % 8);
        }
    }
    mask
}

#[cfg(test)]
#[path = "proto_tests.rs"]
mod tests;
