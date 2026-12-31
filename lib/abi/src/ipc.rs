//! Wire-level header for an IPC message.
//!
//! Every message exchanged through a kernel IPC port begins with an
//! [`IpcMessageHeader`]. The struct is `#[repr(C)]` with explicitly sized
//! fields encoded little-endian on the wire; layout and field order are part
//! of the frozen `abi-v1` contract.

use crate::le::{read_u16, read_u32, read_u64};
use crate::Errno;

/// Magic number identifying an `abi-v1` IPC message (`"IPC1"` little-endian).
pub const IPC_MESSAGE_HEADER_MAGIC: u32 = u32::from_le_bytes(*b"IPC1");

/// Maximum payload length (bytes) advertised by an [`IpcMessageHeader`].
///
/// Bounded so that an attacker cannot trick a receiver into expecting a
/// payload it cannot represent or allocate; far larger than any sensible
/// IPC message.
pub const IPC_MESSAGE_MAX_PAYLOAD_LEN: u32 = 1 << 20;

/// The deepest per-sender bound a port or call endpoint may be created with:
/// the most messages one sender may have queued at a port, or calls one caller
/// may have waiting on the server — posted or in service — at a call endpoint.
/// It is also how many uncollected answers at one call endpoint refuse a
/// caller's posts there until it holds fewer: the calls it posted below that
/// may all be answered, taking it up to its depth past it.
///
/// Each sender pays for its own queued traffic and no sender's traffic counts
/// against another's, so this is a containment bound on one sender's lane —
/// a lane holds fewer than twice this many items, so searching one is
/// bounded however large the sender's budget — and fixed here rather than
/// taken on trust from the creating task.
pub const IPC_SENDER_DEPTH_MAX: usize = 256;

/// How long a sender holding a payload the kernel refused
/// [`OutOfMemory`](Errno::OutOfMemory) waits before offering it again.
///
/// No event marks kernel memory freeing, so such a sender retries on a
/// one-shot timer of this length rather than parking on a wake that never
/// comes or spinning on the refusal: a starved kernel is asked at most a
/// hundred times a second, and what the sender holds is late by less than a
/// frame.
pub const IPC_MEMORY_RETRY_NS: u64 = 10_000_000;

/// What a refused message send leaves a sender holding a payload its receiver
/// must not lose to do: the one reading of the kernel's refusals.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SendRefusal {
    /// The sender's lane at the destination is full: the destination's
    /// [`PortRoom`](crate::WaitSourceKind::PortRoom) member reports a receive
    /// freeing it.
    Full,
    /// The sender's own `ipc-queue-bytes` budget is spent: the destination's
    /// `PortRoom` member reports it freeing too.
    Budget,
    /// The kernel had no memory for it, and nothing reports memory freeing:
    /// the sender offers it again after [`IPC_MEMORY_RETRY_NS`].
    Memory,
    /// The destination is gone, and nothing is lost with it.
    Gone,
    /// A refusal no wait lifts: the payload is given up, and the loss stated.
    Final(Errno),
}

impl SendRefusal {
    /// What `errno`, a send's refusal, leaves the sender to do.
    #[must_use]
    pub const fn of(errno: Errno) -> Self {
        match errno {
            Errno::WouldBlock => Self::Full,
            Errno::LimitExceeded => Self::Budget,
            Errno::OutOfMemory => Self::Memory,
            Errno::NotFound => Self::Gone,
            errno => Self::Final(errno),
        }
    }

    /// What the refused payload waits for, or `None` when no wait lifts the
    /// refusal and the payload is answered for: its destination gone, or the
    /// refusal final.
    #[must_use]
    pub const fn wait(self) -> Option<SendWait> {
        match self {
            Self::Full | Self::Budget => Some(SendWait::Room),
            Self::Memory => Some(SendWait::Memory),
            Self::Gone | Self::Final(_) => None,
        }
    }
}

/// What a send of a payload its receiver must not lose came to.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Sent {
    /// The destination took it.
    Taken,
    /// Refused for what this waits on: the payload stays held.
    Waits(SendWait),
    /// The destination is gone, and nothing is lost with it.
    Gone,
    /// Refused for good: the payload is given up, and the loss stated.
    Refused(Errno),
}

impl Sent {
    /// What `sent`, a send's result, came to.
    #[must_use]
    pub const fn of(sent: Result<(), Errno>) -> Self {
        let Err(errno) = sent else {
            return Self::Taken;
        };
        let refusal = SendRefusal::of(errno);
        match refusal.wait() {
            Some(wait) => Self::Waits(wait),
            None if matches!(refusal, SendRefusal::Gone) => Self::Gone,
            None => Self::Refused(errno),
        }
    }
}

/// What a payload a send refused waits for before it is offered again.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SendWait {
    /// The destination's `PortRoom` member: a receive there, or the sender's
    /// own budget freeing.
    Room,
    /// Kernel memory, which nothing reports freeing: a pause of
    /// [`IPC_MEMORY_RETRY_NS`].
    Memory,
}

/// When a payload held for a refused send is offered again: on the
/// destination's room wake, or once a pause has run.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Reoffer {
    /// When the destination's `PortRoom` member reports room.
    OnRoom,
    /// Once the pause ending at this monotonic instant has run: one for
    /// kernel memory, or for room whose member could not be armed.
    After(u64),
}

impl Reoffer {
    /// When a payload that waits for `wait` from `now_ns` is offered again.
    #[must_use]
    pub const fn of(wait: SendWait, now_ns: u64) -> Self {
        match wait {
            SendWait::Room => Self::OnRoom,
            SendWait::Memory => Self::pause(now_ns),
        }
    }

    /// Once a pause of [`IPC_MEMORY_RETRY_NS`] from `now_ns` has run.
    #[must_use]
    pub const fn pause(now_ns: u64) -> Self {
        Self::After(now_ns.saturating_add(IPC_MEMORY_RETRY_NS))
    }

    /// When the pause runs out, if this waits on one.
    #[must_use]
    pub const fn deadline(self) -> Option<u64> {
        match self {
            Self::OnRoom => None,
            Self::After(at_ns) => Some(at_ns),
        }
    }
}

/// The one pause a loop runs for the payloads it holds that the kernel had no
/// memory for, which nothing reports freeing: they are offered again each time
/// a pause of [`IPC_MEMORY_RETRY_NS`] runs out, for as long as any is held.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct MemoryPause {
    ends_ns: Option<u64>,
}

impl MemoryPause {
    /// No pause running.
    #[must_use]
    pub const fn new() -> Self {
        Self { ends_ns: None }
    }

    /// Whether the pause running has run out by the instant `now_ns` reads,
    /// read only while one runs; one that has is over.
    pub fn ran_out(&mut self, now_ns: impl FnOnce() -> u64) -> bool {
        let out = self.ends_ns.is_some_and(|ends| now_ns() >= ends);
        if out {
            self.ends_ns = None;
        }
        out
    }

    /// Keep a pause running while `held` — one beginning at the instant
    /// `now_ns` reads where none runs — and none once nothing is.
    pub fn keep(&mut self, held: bool, now_ns: impl FnOnce() -> u64) {
        if !held {
            self.stop();
        } else if self.ends_ns.is_none() {
            self.ends_ns = Some(now_ns().saturating_add(IPC_MEMORY_RETRY_NS));
        }
    }

    /// End the pause: nothing it was run for is held.
    pub fn stop(&mut self) {
        self.ends_ns = None;
    }

    /// When the pause runs out, if one runs.
    #[must_use]
    pub const fn ends(&self) -> Option<u64> {
        self.ends_ns
    }

    /// `timeout_ns`, a park's timeout, cut to what is left of the pause at the
    /// instant `now_ns` reads, read only while one runs.
    pub fn bound(&self, timeout_ns: u64, now_ns: impl FnOnce() -> u64) -> u64 {
        self.ends_ns.map_or(timeout_ns, |ends| {
            timeout_ns.min(ends.saturating_sub(now_ns()))
        })
    }
}

/// Who alone may bind a reserved rendezvous id: each a holder the kernel can
/// prove, never merely the system account, which every driver runs as.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum EndpointOwner {
    /// The service running as this account
    /// ([`crate::system_account`]).
    Account(u32),
    /// One of the kernel's own services
    /// ([`crate::process::is_kernel_identity`]).
    Kernel,
    /// Init ([`crate::process::INIT_PID`]).
    Init,
    /// A driver the kernel loaded from this service's class of the driver
    /// store.
    Driver(DriverService),
    /// The driver holding the node duty the id names — a link supplier's
    /// role or a device's channel — which the kernel proves for each id.
    NodeDuty,
    /// The holder of a live seat lease: the desktop session, serving the
    /// seat it owns.
    Seat,
}

/// What the kernel attests of a process binding a reserved id, resolved
/// from its own records and never from anything the process supplied.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Binder {
    /// Its process number.
    pub pid: u64,
    /// The account it runs as.
    pub uid: u32,
    /// Whether it holds a live seat lease.
    pub seat: bool,
    /// The service its class of the driver store serves, when it is a driver
    /// the kernel loaded from the store.
    pub driver: Option<DriverService>,
}

impl EndpointOwner {
    /// Whether `binder` may bind an id this owner holds.
    #[must_use]
    pub const fn admits(self, binder: Binder) -> bool {
        let system = binder.uid == crate::system_account::SYSTEM_UID;
        match self {
            Self::Account(owner) => binder.uid == owner,
            Self::Kernel => system && crate::process::is_kernel_identity(binder.pid),
            Self::Init => system && binder.pid == crate::process::INIT_PID,
            Self::Driver(service) => {
                system && matches!(binder.driver, Some(serves) if serves as u8 == service as u8)
            }
            Self::NodeDuty => system,
            Self::Seat => binder.seat,
        }
    }
}

/// A rendezvous one class of drivers serves, named by the class of the driver
/// store its drivers are installed in. The store is the read-only `/System`
/// volume's, so a driver's class is fixed by the image and proven by the path
/// the kernel loaded it from.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DriverService {
    /// The real-time clock ([`crate::rtc_ipc::RTC_ENDPOINT`]).
    Rtc = 1,
    /// The display engine ([`crate::display_ipc::DISPLAY_ENDPOINT`]); the
    /// encoders it drives are a class of their own.
    Display = 2,
    /// The firmware mailbox ([`crate::mailbox_ipc::MAILBOX_ENDPOINT`]).
    Mailbox = 3,
    /// The RAID composer ([`crate::raid_ipc::RAID_REGISTRY_ENDPOINT`],
    /// [`crate::raid_admin::RAID_CONTROL_ENDPOINT`]); its members are storage
    /// drivers like any other.
    Raid = 4,
}

impl DriverService {
    /// Every service.
    pub const ALL: [Self; 4] = [Self::Rtc, Self::Display, Self::Mailbox, Self::Raid];

    /// The class directory of the driver store
    /// ([`crate::driver_store::DRIVER_STORE_PATH`]) the service's drivers are
    /// installed in.
    #[must_use]
    pub const fn store_class(self) -> &'static str {
        match self {
            Self::Rtc => "rtc",
            Self::Display => "display",
            Self::Mailbox => "bus_mailbox",
            Self::Raid => "storage_raid",
        }
    }

    /// The service a driver installed at `path` in the driver store serves:
    /// `path` names it from the store's place in the namespace, or from a
    /// dedicated `/System` volume's root, as the scan that found it did.
    #[must_use]
    pub fn of_store_path(path: &[u8]) -> Option<Self> {
        use crate::driver_store::{DRIVER_STORE_PATH, SYSTEM_VOLUME_STORE_PATH};
        let installed = [DRIVER_STORE_PATH, SYSTEM_VOLUME_STORE_PATH]
            .into_iter()
            .find_map(|root| path.strip_prefix(root.as_bytes())?.strip_prefix(b"/"))?;
        let class = installed.split(|&byte| byte == b'/').next()?;
        Self::ALL
            .into_iter()
            .find(|service| service.store_class().as_bytes() == class)
    }
}

/// The owner of `id` if it is a **reserved well-known** call-endpoint id:
/// the fixed rendezvous each system service publishes, the per-console
/// elevation supervisors ([`crate::elevate::ELEVATE_ENDPOINT_BASE`] through
/// `ELEVATE_ENDPOINT_BASE + CONSOLE_INDEX_MAX`), and every per-node block
/// ([`crate::hwtree::NodeEndpointBlock::ALL`]: the link suppliers' roles and
/// the device channels). `None` for an id any process may bind.
///
/// The kernel binds a reserved id only for its owner, and — but for the
/// seat's own channels — only with
/// [`crate::CapabilityId::IPC_BIND_PRIVILEGED`] as well: a squatter that
/// claimed one first would receive traffic meant for the service, an offered
/// password or forged system state among it, and a service holding the
/// capability for its own rendezvous must not reach another's. This is the
/// single shared definition of the reserved set and its owners.
#[must_use]
pub const fn reserved_owner(id: u64) -> Option<EndpointOwner> {
    use crate::system_account as account;
    use EndpointOwner::{Account, Driver, Init, Kernel, Seat};
    let owner = match id {
        crate::appdata_ipc::APPDATA_ENDPOINT => Account(account::CONFD_UID),
        crate::audio::AUDIO_ENDPOINT => Account(account::AUDIOD_UID),
        crate::sysinfo::SYSINFO_ENDPOINT => Account(account::SYSINFOD_UID),
        crate::seat::SEATMGR_ENDPOINT => Account(account::SEATMGR_UID),
        crate::net_ipc::NETSTACK_ENDPOINT | crate::net::NETSTACK_SOCKET_ENDPOINT => {
            Account(account::NETSTACK_UID)
        }
        crate::discovery_ipc::DISCOVERY_ENDPOINT => Account(account::DISCOVERYD_UID),
        crate::netshare_ipc::NETSHARE_ENDPOINT => Account(account::SMBFS_UID),
        crate::font_ipc::FONT_ENDPOINT => Account(account::FONTD_UID),
        crate::session_ipc::SESSION_ENDPOINT => Account(account::LOGIN_UID),
        crate::settings_ipc::SETTINGS_ENDPOINT => Account(account::SETTINGSD_UID),
        crate::sound_cue::SOUND_CUE_ENDPOINT => Account(account::SOUNDD_UID),
        crate::thermal_ipc::THERMAL_ENDPOINT => Account(account::THERMALD_UID),
        crate::wlan::WLAN_ENDPOINT => Account(account::WLAND_UID),
        crate::window_ipc::WINDOW_ENDPOINT
        | crate::notify_ipc::NOTIFY_ENDPOINT
        | crate::switchboard_ipc::SWITCHBOARD_ENDPOINT
        | crate::pinboard_ipc::PINBOARD_ENDPOINT => Seat,
        crate::driver_store::DRIVER_STORE_ENDPOINT
        | crate::driver::firmware::DRIVER_FIRMWARE_ENDPOINT => Kernel,
        crate::service_control::SERVICE_CONTROL_ENDPOINT
        | crate::service_control::SERVICE_ENROL_ENDPOINT
        | crate::service_control::SERVICE_ACTIVATION_ENDPOINT
        | crate::service_control::SERVICE_NOTICE_ENDPOINT
        | crate::service_control::SERVICE_INTROSPECT_ENDPOINT => Init,
        crate::mailbox_ipc::MAILBOX_ENDPOINT => Driver(DriverService::Mailbox),
        crate::display_ipc::DISPLAY_ENDPOINT => Driver(DriverService::Display),
        crate::rtc_ipc::RTC_ENDPOINT => Driver(DriverService::Rtc),
        crate::raid_ipc::RAID_REGISTRY_ENDPOINT | crate::raid_admin::RAID_CONTROL_ENDPOINT => {
            Driver(DriverService::Raid)
        }
        crate::log_ingress::LOG_INGRESS_ENDPOINT => Account(account::JOURNALD_UID),
        _ => return owner_by_range(id),
    };
    Some(owner)
}

/// The owner of `id` within a per-node block or the elevation range.
const fn owner_by_range(id: u64) -> Option<EndpointOwner> {
    let blocks = crate::hwtree::NodeEndpointBlock::ALL;
    let mut i = 0;
    while i < blocks.len() {
        if blocks[i].contains(id) {
            return Some(EndpointOwner::NodeDuty);
        }
        i += 1;
    }
    let elevate_base = crate::elevate::ELEVATE_ENDPOINT_BASE;
    if id >= elevate_base && id <= elevate_base + crate::process::CONSOLE_INDEX_MAX as u64 {
        return Some(EndpointOwner::Account(crate::system_account::LOGIN_UID));
    }
    None
}

/// The protocols whose ports are named for the process that binds them, each by
/// the tag its ids carry.
///
/// Such an id is the tag, the 40 bits [`crate::PID_MAX`] spans and a slot in the
/// low byte, which tile the word, so a peer works it out from the binder's
/// kernel-attested pid. Binding one needs no privilege, and the kernel lets no
/// process bind another's ([`port_namesake`]).
#[repr(u16)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ProcessPorts {
    /// An audio client's, one for each stream.
    AudioStream = u16::from_be_bytes(*b"AU"),
    /// A mixer's, one for each device channel.
    AudioChannel = u16::from_be_bytes(*b"AA"),
    /// A GPU driver's, for its own threads.
    GpuDesk = u16::from_be_bytes(*b"GD"),
    /// A network stack's, one for each NIC's channel.
    NetChannel = u16::from_be_bytes(*b"NN"),
    /// A desktop session's, for the session authority.
    SessionWake = u16::from_be_bytes(*b"SE"),
    /// A Switchboard's, for the session's commands.
    SwitchboardCommand = u16::from_be_bytes(*b"WG"),
    /// A USB class driver's, one for each isochronous endpoint.
    UsbStream = u16::from_be_bytes(*b"US"),
    /// An application's, for its window events.
    WindowEvent = 0xE117,
    /// A wireless service's, one for each radio.
    WlanChannel = u16::from_be_bytes(*b"WN"),
}

impl ProcessPorts {
    /// Every protocol, which is what the kernel guards.
    pub const ALL: [Self; 9] = [
        Self::AudioStream,
        Self::AudioChannel,
        Self::GpuDesk,
        Self::NetChannel,
        Self::SessionWake,
        Self::SwitchboardCommand,
        Self::UsbStream,
        Self::WindowEvent,
        Self::WlanChannel,
    ];

    /// The ports of one protocol a process numbers.
    pub const SLOTS: u64 = 1 << 8;

    /// The port `slot` of the process `pid`, for a `slot` below
    /// [`Self::SLOTS`].
    #[must_use]
    pub const fn port(self, pid: u64, slot: u64) -> u64 {
        ((self as u64) << 48) | ((pid & crate::PID_MAX) << 8) | (slot & (Self::SLOTS - 1))
    }

    /// As [`Self::port`], and [`None`] for a `slot` that would alias a lower
    /// one's port.
    #[must_use]
    pub const fn checked_port(self, pid: u64, slot: u64) -> Option<u64> {
        if slot < Self::SLOTS {
            Some(self.port(pid, slot))
        } else {
            None
        }
    }

    /// Whether `id` is one of these ports, whichever process's.
    #[must_use]
    pub const fn contains(self, id: u64) -> bool {
        id >> 48 == self as u64
    }

    /// Whether `id` is one of these ports of the process `pid`, whatever its
    /// slot: a driver told to send to a port that is not its caller's own would
    /// carry wakes into another's mailbox.
    #[must_use]
    pub const fn is_port_of(self, pid: u64, id: u64) -> bool {
        id & !(Self::SLOTS - 1) == self.port(pid, 0)
    }
}

/// The process a port id is named for ([`ProcessPorts`]), the only one that may
/// bind it: another would take the wakes meant for its namesake, or keep it from
/// having any.
#[must_use]
pub const fn port_namesake(id: u64) -> Option<u64> {
    let mut i = 0;
    while i < ProcessPorts::ALL.len() {
        if ProcessPorts::ALL[i].contains(id) {
            return Some((id >> 8) & crate::PID_MAX);
        }
        i += 1;
    }
    None
}

/// Whether `id` is a reserved well-known call-endpoint id
/// ([`reserved_owner`]).
#[must_use]
pub const fn is_reserved_endpoint(id: u64) -> bool {
    reserved_owner(id).is_some()
}

/// Whether `id` is a **seat-scoped** reserved endpoint: one bound only under
/// the caller's kernel-attested live seat lease, the channels the desktop
/// session serves for the seat it owns — its windows
/// ([`crate::window_ipc::WINDOW_ENDPOINT`]), notifications
/// ([`crate::notify_ipc::NOTIFY_ENDPOINT`]), tray summary
/// ([`crate::switchboard_ipc::SWITCHBOARD_ENDPOINT`]) and pinboard
/// ([`crate::pinboard_ipc::PINBOARD_ENDPOINT`]). A session is an ordinary user
/// process whose account ceiling never carries the privileged-bind
/// capability, and losing the seat ends it, whose exit reclaims them.
#[must_use]
pub const fn is_seat_scoped_endpoint(id: u64) -> bool {
    matches!(reserved_owner(id), Some(EndpointOwner::Seat))
}

/// Flags accepted by the server-side `call_recv` syscall.
///
/// A `#[repr(transparent)]` newtype over the `u32` flags register so the
/// wire representation is exactly the integer the syscall trampoline
/// passes (the [`crate::RandomFlags`] pattern). Only the bits named here
/// are defined; every other bit is reserved and must be zero.
/// [`CallRecvFlags::from_bits`] rejects a value with any reserved bit set,
/// so a future flag cannot be silently ignored by an older kernel
/// (validate every input, fail closed).
#[repr(transparent)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Default)]
pub struct CallRecvFlags(u32);

impl CallRecvFlags {
    /// Do not block when no request is queued.
    ///
    /// When set and the endpoint's queue is empty, the receive returns
    /// [`Errno::WouldBlock`] immediately instead of parking. This is the
    /// mode a wait-set-driven event loop uses: its wait-set already told
    /// it the endpoint *was* ready, but the queued call may legitimately
    /// have vanished in between (the kernel cancels a caller's in-flight
    /// calls when that caller exits), and an event loop serving several
    /// sources must not park on one of them.
    pub const NON_BLOCKING: Self = Self(1 << 0);

    /// The set of all defined flag bits.
    ///
    /// Any bit outside this mask is reserved and rejected by
    /// [`CallRecvFlags::from_bits`].
    const DEFINED_BITS: u32 = Self::NON_BLOCKING.0;

    /// An empty flag set (blocking receive, no options).
    #[must_use]
    pub const fn empty() -> Self {
        Self(0)
    }

    /// Raw flag bits, as carried on the ABI.
    #[must_use]
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Build a flag set from raw bits, rejecting any reserved bit.
    ///
    /// # Errors
    ///
    /// Returns [`Errno::OutOfRange`] if `bits` sets any reserved
    /// (currently-undefined) bit.
    pub const fn from_bits(bits: u32) -> Result<Self, Errno> {
        if bits & !Self::DEFINED_BITS != 0 {
            return Err(Errno::OutOfRange);
        }
        Ok(Self(bits))
    }

    /// Whether the caller asked for non-blocking behaviour.
    #[must_use]
    pub const fn is_non_blocking(self) -> bool {
        self.0 & Self::NON_BLOCKING.0 != 0
    }
}

/// Header carried in front of every IPC message.
///
/// Total wire size is exactly [`IpcMessageHeader::WIRE_LEN`] bytes. The
/// header is encoded little-endian regardless of host architecture: all
/// Tier-1 targets are little-endian, and the explicit encoding lets a future
/// big-endian port participate without breaking the ABI.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct IpcMessageHeader {
    /// Must equal [`IPC_MESSAGE_HEADER_MAGIC`].
    pub magic: u32,
    /// ABI version of the message format.
    pub version: u16,
    /// Implementation-defined flag bits; reserved bits must be zero.
    pub flags: u16,
    /// Destination endpoint identifier in the receiver's address space.
    pub endpoint: u64,
    /// Sender task identifier; filled in by the kernel, ignored on send.
    pub sender: u64,
    /// Length of the payload that follows the header, in bytes.
    pub payload_len: u32,
    /// Reserved; must be zero in `abi-v1`.
    pub reserved: u32,
}

impl IpcMessageHeader {
    /// Encoded size of an [`IpcMessageHeader`] on the wire.
    pub const WIRE_LEN: usize = 32;

    /// Encode `self` into its little-endian wire representation.
    #[must_use]
    pub const fn to_le_bytes(&self) -> [u8; Self::WIRE_LEN] {
        let mut out = [0u8; Self::WIRE_LEN];
        let magic = self.magic.to_le_bytes();
        let version = self.version.to_le_bytes();
        let flags = self.flags.to_le_bytes();
        let endpoint = self.endpoint.to_le_bytes();
        let sender = self.sender.to_le_bytes();
        let payload_len = self.payload_len.to_le_bytes();
        let reserved = self.reserved.to_le_bytes();
        out[0] = magic[0];
        out[1] = magic[1];
        out[2] = magic[2];
        out[3] = magic[3];
        out[4] = version[0];
        out[5] = version[1];
        out[6] = flags[0];
        out[7] = flags[1];
        out[8] = endpoint[0];
        out[9] = endpoint[1];
        out[10] = endpoint[2];
        out[11] = endpoint[3];
        out[12] = endpoint[4];
        out[13] = endpoint[5];
        out[14] = endpoint[6];
        out[15] = endpoint[7];
        out[16] = sender[0];
        out[17] = sender[1];
        out[18] = sender[2];
        out[19] = sender[3];
        out[20] = sender[4];
        out[21] = sender[5];
        out[22] = sender[6];
        out[23] = sender[7];
        out[24] = payload_len[0];
        out[25] = payload_len[1];
        out[26] = payload_len[2];
        out[27] = payload_len[3];
        out[28] = reserved[0];
        out[29] = reserved[1];
        out[30] = reserved[2];
        out[31] = reserved[3];
        out
    }

    /// Decode `bytes` into an [`IpcMessageHeader`].
    ///
    /// Returns:
    /// * [`Errno::BufferTooSmall`] if `bytes.len() < WIRE_LEN`.
    /// * [`Errno::BadMagic`] if the magic word does not match.
    /// * [`Errno::AbiVersionUnsupported`] if `version` is not [`crate::ABI_VERSION_CURRENT`].
    /// * [`Errno::LengthOutOfRange`] if `payload_len` exceeds
    ///   [`IPC_MESSAGE_MAX_PAYLOAD_LEN`].
    /// * [`Errno::BadMagic`] if the reserved field is non-zero (a deliberate
    ///   choice: reserved-must-be-zero violations are wire corruption, not a
    ///   length error).
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Errno> {
        if bytes.len() < Self::WIRE_LEN {
            return Err(Errno::BufferTooSmall);
        }
        let magic = read_u32(bytes, 0);
        if magic != IPC_MESSAGE_HEADER_MAGIC {
            return Err(Errno::BadMagic);
        }
        let version = read_u16(bytes, 4);
        if u32::from(version) != crate::ABI_VERSION_CURRENT {
            return Err(Errno::AbiVersionUnsupported);
        }
        let flags = read_u16(bytes, 6);
        let endpoint = read_u64(bytes, 8);
        let sender = read_u64(bytes, 16);
        let payload_len = read_u32(bytes, 24);
        if payload_len > IPC_MESSAGE_MAX_PAYLOAD_LEN {
            return Err(Errno::LengthOutOfRange);
        }
        let reserved = read_u32(bytes, 28);
        if reserved != 0 {
            return Err(Errno::BadMagic);
        }
        Ok(Self {
            magic,
            version,
            flags,
            endpoint,
            sender,
            payload_len,
            reserved,
        })
    }
}

/// Maximum length, in bytes, of a [`PortName`].
///
/// Chosen so the encoded wire form ([`PortName::WIRE_LEN`]) is a tidy 32
/// bytes — one length byte followed by the name — matching the
/// [`IpcMessageHeader`] footprint.
pub const PORT_NAME_MAX_LEN: usize = 31;

/// A validated, well-known name that resolves a kernel IPC port without
/// hard-coding its numeric endpoint.
///
/// A numeric `endpoint` (see [`IpcMessageHeader::endpoint`]) is an opaque
/// handle a process must already hold; a `PortName` lets a process reach a
/// *well-known* endpoint — the desktop's pointer-input port, the keyboard
/// port, a long-running system service — by a stable name its publisher
/// chose, so a binder need not embed a kernel-assigned number. The kernel
/// port registry maps a `PortName` to the live port's endpoint; nothing
/// about the name grants authority, the per-send capability check is
/// unchanged.
///
/// A name is a non-empty, at most [`PORT_NAME_MAX_LEN`]-byte ASCII string
/// drawn from a deliberately small alphabet: it begins with a lowercase
/// letter and continues with lowercase letters, digits, `'.'`, or `'_'`,
/// with no trailing `'.'` and no `".."`. Constraining the alphabet keeps
/// names canonical (one spelling per endpoint), printable in a log line,
/// and free of separators a path or routing layer might re-interpret.
/// [`PortName::from_ascii`] is the only constructor and rejects anything
/// outside that grammar, so an ill-formed name is unrepresentable.
///
/// The internal buffer is NUL-padded beyond the name's length, so two
/// values are equal exactly when their names are, and the derived ordering
/// gives the registry a stable map key.
#[repr(C)]
#[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct PortName {
    bytes: [u8; PORT_NAME_MAX_LEN],
    len: u8,
}

impl PortName {
    /// Encoded size of a [`PortName`] on the wire: a length byte followed
    /// by [`PORT_NAME_MAX_LEN`] name bytes (NUL-padded past the length).
    pub const WIRE_LEN: usize = PORT_NAME_MAX_LEN + 1;

    /// Build a [`PortName`] from raw ASCII bytes, validating the grammar.
    ///
    /// # Errors
    ///
    /// * [`Errno::LengthOutOfRange`] if `name` is empty or longer than
    ///   [`PORT_NAME_MAX_LEN`].
    /// * [`Errno::OutOfRange`] if any byte falls outside the allowed
    ///   alphabet, the first byte is not a lowercase letter, the name ends
    ///   with `'.'`, or it contains `".."`.
    pub const fn from_ascii(name: &[u8]) -> Result<Self, Errno> {
        if name.is_empty() || name.len() > PORT_NAME_MAX_LEN {
            return Err(Errno::LengthOutOfRange);
        }
        if !name[0].is_ascii_lowercase() {
            return Err(Errno::OutOfRange);
        }
        let mut i = 0;
        while i < name.len() {
            let b = name[i];
            let ok = b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'_';
            if !ok {
                return Err(Errno::OutOfRange);
            }
            if b == b'.' && (i + 1 == name.len() || name[i + 1] == b'.') {
                return Err(Errno::OutOfRange);
            }
            i += 1;
        }

        let mut bytes = [0u8; PORT_NAME_MAX_LEN];
        let mut j = 0;
        while j < name.len() {
            bytes[j] = name[j];
            j += 1;
        }
        Ok(Self {
            bytes,
            // The length was checked against `PORT_NAME_MAX_LEN` (31) above,
            // so it fits a byte.
            #[allow(clippy::cast_possible_truncation)]
            len: name.len() as u8,
        })
    }

    /// The name's length in bytes (always `1..=PORT_NAME_MAX_LEN`).
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len as usize
    }

    /// Always `false`: a [`PortName`] is never empty by construction.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        false
    }

    /// The name's bytes, without the NUL padding.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len()]
    }

    /// The name as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        // The constructor admits only ASCII bytes, which are valid UTF-8;
        // the empty fallback is unreachable.
        core::str::from_utf8(self.as_bytes()).unwrap_or_default()
    }

    /// Encode `self` into its little-endian wire representation: a length
    /// byte followed by the name, NUL-padded to [`PORT_NAME_MAX_LEN`].
    #[must_use]
    pub fn to_le_bytes(&self) -> [u8; Self::WIRE_LEN] {
        let mut out = [0u8; Self::WIRE_LEN];
        out[0] = self.len;
        out[1..].copy_from_slice(&self.bytes);
        out
    }

    /// Decode `bytes` into a [`PortName`].
    ///
    /// # Errors
    ///
    /// * [`Errno::BufferTooSmall`] if `bytes.len() < WIRE_LEN`.
    /// * [`Errno::LengthOutOfRange`] if the length byte is zero or exceeds
    ///   [`PORT_NAME_MAX_LEN`].
    /// * [`Errno::OutOfRange`] if the name violates the grammar (see
    ///   [`PortName::from_ascii`]).
    /// * [`Errno::BadMagic`] if any padding byte past the length is
    ///   non-zero (wire corruption, mirroring the reserved-field check on
    ///   [`IpcMessageHeader`]).
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Errno> {
        if bytes.len() < Self::WIRE_LEN {
            return Err(Errno::BufferTooSmall);
        }
        let len = bytes[0] as usize;
        if len == 0 || len > PORT_NAME_MAX_LEN {
            return Err(Errno::LengthOutOfRange);
        }
        let name = &bytes[1..=len];
        let parsed = Self::from_ascii(name)?;
        for &pad in &bytes[1 + len..Self::WIRE_LEN] {
            if pad != 0 {
                return Err(Errno::BadMagic);
            }
        }
        Ok(parsed)
    }
}

impl core::fmt::Debug for PortName {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("PortName").field(&self.as_str()).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        is_reserved_endpoint, is_seat_scoped_endpoint, IpcMessageHeader, MemoryPause, PortName,
        Reoffer, SendRefusal, SendWait, Sent, IPC_MEMORY_RETRY_NS, IPC_MESSAGE_HEADER_MAGIC,
        IPC_MESSAGE_MAX_PAYLOAD_LEN, PORT_NAME_MAX_LEN,
    };
    use crate::{Errno, ABI_VERSION_CURRENT_U16};

    /// The fields tile the word, so no two processes, slots or protocols share a
    /// port, and none is a well-known rendezvous.
    #[test]
    fn a_process_s_ports_are_its_own_and_their_protocol_s() {
        extern crate alloc;
        use super::ProcessPorts;
        let mut seen = alloc::collections::BTreeSet::new();
        for family in ProcessPorts::ALL {
            for pid in [0, 1, 77, 0x12_3456_789A, crate::PID_MAX] {
                for slot in [0, 1, ProcessPorts::SLOTS - 1] {
                    let port = family.port(pid, slot);
                    assert!(seen.insert(port), "{family:?} {pid} {slot}");
                    assert_eq!(family.checked_port(pid, slot), Some(port));
                    assert_eq!(super::port_namesake(port), Some(pid));
                    assert!(family.is_port_of(pid, port));
                    assert!(!family.is_port_of(pid ^ 1, port));
                    assert!(!super::is_reserved_endpoint(port));
                    let holders = ProcessPorts::ALL.iter().filter(|f| f.contains(port));
                    assert_eq!(holders.count(), 1);
                }
            }
            assert_eq!(family.checked_port(1, ProcessPorts::SLOTS), None);
            assert_eq!(
                family.port(2, ProcessPorts::SLOTS + 2),
                family.port(2, 2),
                "a slot past the byte reaches no pid bit"
            );
            assert_eq!(family.port(crate::PID_MAX + 1, 0), family.port(0, 0));
        }
    }

    /// Each protocol names its ports through the one definition the kernel guards.
    #[test]
    fn every_protocol_s_ports_are_named_for_the_process_that_binds_them() {
        use crate::driver::{audio_channel, net_channel, wlan_channel};
        const PID: u64 = 0x65_4321_0FED;
        for port in [
            Some(crate::audio::notify_endpoint_for(PID, 3)),
            audio_channel::notify_endpoint_for(PID, 3),
            Some(crate::gpu::desk_endpoint_for(PID)),
            net_channel::notify_endpoint_for(PID, 3),
            Some(crate::session_ipc::session_wake_endpoint(PID)),
            Some(crate::switchboard_ipc::command_endpoint_for(PID)),
            Some(crate::usb_urb::iso_notify_endpoint_for(PID, 0x81)),
            Some(crate::window_ipc::event_endpoint_for(PID)),
            wlan_channel::wlan_notify_endpoint_for(PID, 3),
        ] {
            assert_eq!(port.and_then(super::port_namesake), Some(PID));
        }
    }

    #[test]
    fn a_rendezvous_is_named_for_no_process() {
        for id in [
            0,
            1,
            crate::audio::AUDIO_ENDPOINT,
            crate::window_ipc::WINDOW_ENDPOINT,
            crate::session_ipc::SESSION_ENDPOINT,
        ] {
            assert_eq!(super::port_namesake(id), None);
        }
        for block in crate::hwtree::NodeEndpointBlock::ALL {
            assert_eq!(super::port_namesake(block.endpoint(0)), None);
        }
    }

    /// Back-pressure and the sender's own budget wait on the destination's
    /// room, kernel memory on a timer, a gone destination loses nothing, and
    /// every other refusal is final.
    #[test]
    fn a_refused_send_is_read_once_for_what_it_waits_on() {
        assert_eq!(SendRefusal::of(Errno::WouldBlock), SendRefusal::Full);
        assert_eq!(SendRefusal::of(Errno::LimitExceeded), SendRefusal::Budget);
        assert_eq!(SendRefusal::of(Errno::OutOfMemory), SendRefusal::Memory);
        assert_eq!(SendRefusal::of(Errno::NotFound), SendRefusal::Gone);
        for errno in [
            Errno::MessageTooLarge,
            Errno::PermissionDenied,
            Errno::BadAddress,
        ] {
            assert_eq!(SendRefusal::of(errno), SendRefusal::Final(errno));
            assert_eq!(SendRefusal::of(errno).wait(), None);
        }
        assert_eq!(SendRefusal::Full.wait(), Some(SendWait::Room));
        assert_eq!(SendRefusal::Budget.wait(), Some(SendWait::Room));
        assert_eq!(SendRefusal::Memory.wait(), Some(SendWait::Memory));
        assert_eq!(SendRefusal::Gone.wait(), None);
    }

    /// A send's whole outcome: taken, held for what refused it, its
    /// destination gone, or refused for good.
    #[test]
    fn a_sends_outcome_is_read_once_whole() {
        assert_eq!(Sent::of(Ok(())), Sent::Taken);
        assert_eq!(
            Sent::of(Err(Errno::WouldBlock)),
            Sent::Waits(SendWait::Room)
        );
        assert_eq!(
            Sent::of(Err(Errno::LimitExceeded)),
            Sent::Waits(SendWait::Room)
        );
        assert_eq!(
            Sent::of(Err(Errno::OutOfMemory)),
            Sent::Waits(SendWait::Memory)
        );
        assert_eq!(Sent::of(Err(Errno::NotFound)), Sent::Gone);
        assert_eq!(
            Sent::of(Err(Errno::PermissionDenied)),
            Sent::Refused(Errno::PermissionDenied)
        );
    }

    /// Room is offered on its wake and memory after a pause from when the
    /// refusal was met, which saturates rather than wraps.
    #[test]
    fn a_held_payload_is_offered_on_room_or_once_its_pause_has_run() {
        assert_eq!(Reoffer::of(SendWait::Room, 5), Reoffer::OnRoom);
        assert_eq!(Reoffer::OnRoom.deadline(), None);
        let pause = Reoffer::of(SendWait::Memory, 5);
        assert_eq!(pause, Reoffer::pause(5));
        assert_eq!(pause.deadline(), Some(5 + IPC_MEMORY_RETRY_NS));
        assert_eq!(Reoffer::pause(u64::MAX).deadline(), Some(u64::MAX));
    }

    /// A pause begins when something is first held, keeps its end while it
    /// stays held, runs out once, bounds a park by what is left of it, and
    /// reads the clock only while one runs.
    #[test]
    fn a_memory_pause_runs_while_something_is_held_and_runs_out_once() {
        let mut pause = MemoryPause::new();
        assert!(!pause.ran_out(|| panic!("no pause, no clock read")));
        assert_eq!(pause.bound(7, || panic!("no pause, no clock read")), 7);
        pause.keep(true, || 100);
        pause.keep(true, || panic!("a running pause keeps its end"));
        let ends = 100 + IPC_MEMORY_RETRY_NS;
        assert_eq!(pause.ends(), Some(ends));
        assert_eq!(pause.bound(u64::MAX, || ends - 3), 3);
        assert_eq!(pause.bound(1, || ends - 3), 1, "a sooner timeout stands");
        assert!(!pause.ran_out(|| ends - 1));
        assert!(pause.ran_out(|| ends));
        assert!(!pause.ran_out(|| panic!("over")), "it runs out once");
        pause.keep(true, || 200);
        pause.keep(false, || panic!("ending reads no clock"));
        assert_eq!(pause.ends(), None);
        pause.keep(true, || 300);
        pause.stop();
        assert_eq!(pause.ends(), None);
    }

    #[test]
    fn reserved_endpoints_cover_every_well_known_id() {
        assert!(is_reserved_endpoint(crate::appdata_ipc::APPDATA_ENDPOINT));
        assert!(is_reserved_endpoint(
            crate::driver_store::DRIVER_STORE_ENDPOINT
        ));
        assert!(is_reserved_endpoint(
            crate::log_ingress::LOG_INGRESS_ENDPOINT
        ));
        assert!(is_reserved_endpoint(crate::mailbox_ipc::MAILBOX_ENDPOINT));
        assert!(is_reserved_endpoint(crate::sysinfo::SYSINFO_ENDPOINT));
        assert!(is_reserved_endpoint(crate::seat::SEATMGR_ENDPOINT));
        assert!(is_reserved_endpoint(crate::display_ipc::DISPLAY_ENDPOINT));
        assert!(is_reserved_endpoint(crate::window_ipc::WINDOW_ENDPOINT));
        assert!(is_reserved_endpoint(crate::notify_ipc::NOTIFY_ENDPOINT));
        assert!(is_reserved_endpoint(
            crate::switchboard_ipc::SWITCHBOARD_ENDPOINT
        ));
        assert!(is_reserved_endpoint(crate::pinboard_ipc::PINBOARD_ENDPOINT));
        assert!(is_reserved_endpoint(crate::net_ipc::NETSTACK_ENDPOINT));
        assert!(is_reserved_endpoint(crate::net::NETSTACK_SOCKET_ENDPOINT));
        assert!(is_reserved_endpoint(crate::font_ipc::FONT_ENDPOINT));
        assert!(is_reserved_endpoint(crate::session_ipc::SESSION_ENDPOINT));
        assert!(is_reserved_endpoint(crate::settings_ipc::SETTINGS_ENDPOINT));
        assert!(is_reserved_endpoint(crate::audio::AUDIO_ENDPOINT));
        assert!(is_reserved_endpoint(
            crate::discovery_ipc::DISCOVERY_ENDPOINT
        ));
        assert!(is_reserved_endpoint(crate::netshare_ipc::NETSHARE_ENDPOINT));
        assert!(is_reserved_endpoint(crate::sound_cue::SOUND_CUE_ENDPOINT));
        assert!(is_reserved_endpoint(crate::thermal_ipc::THERMAL_ENDPOINT));
        assert!(is_reserved_endpoint(crate::wlan::WLAN_ENDPOINT));
        assert!(is_reserved_endpoint(
            crate::raid_ipc::RAID_REGISTRY_ENDPOINT
        ));
        assert!(is_reserved_endpoint(
            crate::raid_admin::RAID_CONTROL_ENDPOINT
        ));
        for endpoint in [
            crate::service_control::SERVICE_CONTROL_ENDPOINT,
            crate::service_control::SERVICE_ENROL_ENDPOINT,
            crate::service_control::SERVICE_ACTIVATION_ENDPOINT,
            crate::service_control::SERVICE_NOTICE_ENDPOINT,
        ] {
            assert!(is_reserved_endpoint(endpoint), "{endpoint:#x}");
        }
        for block in crate::hwtree::NodeEndpointBlock::ALL {
            assert!(is_reserved_endpoint(block.endpoint(0)), "{block:?}");
        }
        let base = crate::elevate::ELEVATE_ENDPOINT_BASE;
        let max = u64::from(crate::process::CONSOLE_INDEX_MAX);
        assert!(is_reserved_endpoint(base));
        assert!(is_reserved_endpoint(base + max));
        assert!(!is_reserved_endpoint(base - 1));
        assert!(!is_reserved_endpoint(base + max + 1));
    }

    #[test]
    fn ordinary_endpoint_ids_are_not_reserved() {
        assert!(!is_reserved_endpoint(0));
        assert!(!is_reserved_endpoint(1));
        assert!(!is_reserved_endpoint(u64::MAX));
    }

    #[test]
    fn seat_scoped_endpoints_are_the_desktop_quartet_and_all_reserved() {
        // Exactly the window, notification, Switchboard tray-summary, and
        // pinboard-apply rendezvous are seat-scoped, and all four are
        // reserved (the lease substitutes only for the reserved-id half of
        // the bind gate).
        for id in [
            crate::window_ipc::WINDOW_ENDPOINT,
            crate::notify_ipc::NOTIFY_ENDPOINT,
            crate::switchboard_ipc::SWITCHBOARD_ENDPOINT,
            crate::pinboard_ipc::PINBOARD_ENDPOINT,
        ] {
            assert!(is_seat_scoped_endpoint(id));
            assert!(is_reserved_endpoint(id));
        }
        // The lease never opens a reserved id that is not the seat's.
        assert!(is_reserved_endpoint(crate::sysinfo::SYSINFO_ENDPOINT));
        assert!(!is_seat_scoped_endpoint(crate::sysinfo::SYSINFO_ENDPOINT));
        // Ordinary ids are neither.
        assert!(!is_seat_scoped_endpoint(0));
        assert!(!is_seat_scoped_endpoint(u64::MAX));
    }

    /// Each service's rendezvous is its own account's, each driver-served
    /// one its class's, init's init's, and the driver store the kernel's.
    #[test]
    fn each_reserved_rendezvous_names_the_one_owner_that_binds_it() {
        use super::{reserved_owner, DriverService, EndpointOwner};
        use crate::system_account as account;
        for (id, owner) in [
            (
                crate::sysinfo::SYSINFO_ENDPOINT,
                EndpointOwner::Account(account::SYSINFOD_UID),
            ),
            (
                crate::settings_ipc::SETTINGS_ENDPOINT,
                EndpointOwner::Account(account::SETTINGSD_UID),
            ),
            (
                crate::netshare_ipc::NETSHARE_ENDPOINT,
                EndpointOwner::Account(account::SMBFS_UID),
            ),
            (
                crate::wlan::WLAN_ENDPOINT,
                EndpointOwner::Account(account::WLAND_UID),
            ),
            (
                crate::elevate::ELEVATE_ENDPOINT_BASE,
                EndpointOwner::Account(account::LOGIN_UID),
            ),
            (
                crate::rtc_ipc::RTC_ENDPOINT,
                EndpointOwner::Driver(DriverService::Rtc),
            ),
            (
                crate::display_ipc::DISPLAY_ENDPOINT,
                EndpointOwner::Driver(DriverService::Display),
            ),
            (
                crate::mailbox_ipc::MAILBOX_ENDPOINT,
                EndpointOwner::Driver(DriverService::Mailbox),
            ),
            (
                crate::raid_ipc::RAID_REGISTRY_ENDPOINT,
                EndpointOwner::Driver(DriverService::Raid),
            ),
            (
                crate::raid_admin::RAID_CONTROL_ENDPOINT,
                EndpointOwner::Driver(DriverService::Raid),
            ),
            (
                crate::service_control::SERVICE_CONTROL_ENDPOINT,
                EndpointOwner::Init,
            ),
            (
                crate::service_control::SERVICE_INTROSPECT_ENDPOINT,
                EndpointOwner::Init,
            ),
            (
                crate::driver_store::DRIVER_STORE_ENDPOINT,
                EndpointOwner::Kernel,
            ),
            (
                crate::hwtree::NodeEndpointBlock::ALL[0].endpoint(0),
                EndpointOwner::NodeDuty,
            ),
            (crate::window_ipc::WINDOW_ENDPOINT, EndpointOwner::Seat),
            (
                crate::log_ingress::LOG_INGRESS_ENDPOINT,
                EndpointOwner::Account(account::JOURNALD_UID),
            ),
        ] {
            assert_eq!(reserved_owner(id), Some(owner), "{id:#x}");
        }
        assert_eq!(reserved_owner(0), None);
    }

    fn binder(pid: u64, uid: u32) -> super::Binder {
        super::Binder {
            pid,
            uid,
            seat: false,
            driver: None,
        }
    }

    /// The system account alone proves nothing: every driver runs as it.
    #[test]
    fn an_owner_admits_only_the_holder_the_kernel_proves() {
        use super::{Binder, DriverService, EndpointOwner};
        use crate::process::{FIRST_DRAWN_PID, INIT_PID};
        use crate::system_account::{SETTINGSD_UID, SYSTEM_UID, THERMALD_UID};
        let drawn = FIRST_DRAWN_PID + 7;
        let settings = EndpointOwner::Account(SETTINGSD_UID);
        assert!(settings.admits(binder(drawn, SETTINGSD_UID)));
        assert!(!settings.admits(binder(drawn, SYSTEM_UID)));

        let kernel_service = FIRST_DRAWN_PID - 1;
        assert!(EndpointOwner::Kernel.admits(binder(kernel_service, SYSTEM_UID)));
        for refused in [binder(drawn, SYSTEM_UID), binder(INIT_PID, SYSTEM_UID)] {
            assert!(!EndpointOwner::Kernel.admits(refused), "{refused:?}");
        }

        assert!(EndpointOwner::Init.admits(binder(INIT_PID, SYSTEM_UID)));
        for refused in [binder(drawn, SYSTEM_UID), binder(INIT_PID, THERMALD_UID)] {
            assert!(!EndpointOwner::Init.admits(refused), "{refused:?}");
        }

        let rtc = EndpointOwner::Driver(DriverService::Rtc);
        let driver = |service| Binder {
            driver: Some(service),
            ..binder(drawn, SYSTEM_UID)
        };
        assert!(rtc.admits(driver(DriverService::Rtc)));
        assert!(
            !rtc.admits(driver(DriverService::Display)),
            "another class's"
        );
        assert!(!rtc.admits(binder(drawn, SYSTEM_UID)), "no loaded driver");
        assert!(!rtc.admits(Binder {
            uid: THERMALD_UID,
            ..driver(DriverService::Rtc)
        }));

        assert!(EndpointOwner::NodeDuty.admits(binder(drawn, SYSTEM_UID)));
        assert!(!EndpointOwner::NodeDuty.admits(binder(drawn, THERMALD_UID)));
        let leased = Binder {
            seat: true,
            ..binder(drawn, 1000)
        };
        assert!(EndpointOwner::Seat.admits(leased));
        assert!(!EndpointOwner::Seat.admits(binder(drawn, SYSTEM_UID)));
    }

    #[test]
    fn a_driver_serves_what_its_class_of_the_store_serves() {
        use super::DriverService;
        for (path, service) in [
            (
                &b"/System/Drivers/rtc/pl031/Run"[..],
                Some(DriverService::Rtc),
            ),
            (b"/System/Drivers/rtc/ds3231", Some(DriverService::Rtc)),
            (b"/Drivers/rtc/pl031/Run", Some(DriverService::Rtc)),
            (
                b"/Drivers/display/framebuffer/Run",
                Some(DriverService::Display),
            ),
            (b"/Driversx/rtc/pl031/Run", None),
            (b"/Drivers", None),
            (
                b"/System/Drivers/display/virtio_gpu/Run",
                Some(DriverService::Display),
            ),
            (b"/System/Drivers/display_encoder/hdmi/Run", None),
            (
                b"/System/Drivers/bus_mailbox/vcmailbox/Run",
                Some(DriverService::Mailbox),
            ),
            (
                b"/System/Drivers/storage_raid/raid/Run",
                Some(DriverService::Raid),
            ),
            (b"/System/Drivers/storage/usb_msd/Run", None),
            (b"/System/Drivers/rtcx/pl031/Run", None),
            (b"/System/Driversx/rtc/pl031/Run", None),
            (b"/Users/me/Drivers/rtc/pl031/Run", None),
            (b"/System/Drivers", None),
            (b"", None),
        ] {
            assert_eq!(DriverService::of_store_path(path), service, "{path:?}");
        }
        for service in DriverService::ALL {
            let mut path = [0u8; 64];
            let mut len = 0;
            for part in [
                crate::driver_store::DRIVER_STORE_PATH,
                "/",
                service.store_class(),
                "/x/Run",
            ] {
                path[len..len + part.len()].copy_from_slice(part.as_bytes());
                len += part.len();
            }
            assert_eq!(DriverService::of_store_path(&path[..len]), Some(service));
        }
    }

    fn sample() -> IpcMessageHeader {
        IpcMessageHeader {
            magic: IPC_MESSAGE_HEADER_MAGIC,
            version: ABI_VERSION_CURRENT_U16,
            flags: 0,
            endpoint: 0x0123_4567_89AB_CDEF,
            sender: 0,
            payload_len: 16,
            reserved: 0,
        }
    }

    #[test]
    fn wire_size_is_thirty_two() {
        assert_eq!(IpcMessageHeader::WIRE_LEN, 32);
        assert_eq!(core::mem::size_of::<IpcMessageHeader>(), 32);
    }

    #[test]
    fn round_trip_encodes_and_decodes() {
        let h = sample();
        let bytes = h.to_le_bytes();
        let decoded = IpcMessageHeader::from_bytes(&bytes).expect("valid header");
        assert_eq!(decoded, h);
    }

    #[test]
    fn rejects_short_buffer() {
        assert_eq!(
            IpcMessageHeader::from_bytes(&[0u8; 8]),
            Err(Errno::BufferTooSmall)
        );
    }

    #[test]
    fn rejects_bad_magic() {
        let mut bytes = sample().to_le_bytes();
        bytes[0] ^= 0xFF;
        assert_eq!(IpcMessageHeader::from_bytes(&bytes), Err(Errno::BadMagic));
    }

    #[test]
    fn rejects_bad_version() {
        let mut header = sample();
        header.version = 99;
        let bytes = header.to_le_bytes();
        assert_eq!(
            IpcMessageHeader::from_bytes(&bytes),
            Err(Errno::AbiVersionUnsupported)
        );
    }

    #[test]
    fn rejects_oversize_payload() {
        let mut header = sample();
        header.payload_len = IPC_MESSAGE_MAX_PAYLOAD_LEN + 1;
        let bytes = header.to_le_bytes();
        assert_eq!(
            IpcMessageHeader::from_bytes(&bytes),
            Err(Errno::LengthOutOfRange)
        );
    }

    #[test]
    fn rejects_nonzero_reserved() {
        let mut header = sample();
        header.reserved = 1;
        let bytes = header.to_le_bytes();
        assert_eq!(IpcMessageHeader::from_bytes(&bytes), Err(Errno::BadMagic));
    }

    #[test]
    fn port_name_wire_size_is_thirty_two() {
        assert_eq!(PortName::WIRE_LEN, 32);
    }

    #[test]
    fn port_name_accepts_a_dotted_name() {
        let name = PortName::from_ascii(b"input.pointer").expect("valid name");
        assert_eq!(name.as_str(), "input.pointer");
        assert_eq!(name.as_bytes(), b"input.pointer");
        assert_eq!(name.len(), 13);
        assert!(!name.is_empty());
    }

    #[test]
    fn port_name_accepts_underscores_and_digits() {
        let name = PortName::from_ascii(b"svc_2.endpoint_0").expect("valid name");
        assert_eq!(name.as_str(), "svc_2.endpoint_0");
    }

    #[test]
    fn port_name_round_trips_through_the_wire() {
        let name = PortName::from_ascii(b"input.keyboard").expect("valid name");
        let decoded = PortName::from_bytes(&name.to_le_bytes()).expect("round-trip");
        assert_eq!(decoded, name);
        assert_eq!(decoded.as_str(), "input.keyboard");
    }

    #[test]
    fn port_name_rejects_empty() {
        assert_eq!(PortName::from_ascii(b""), Err(Errno::LengthOutOfRange));
    }

    #[test]
    fn port_name_rejects_overlong() {
        let too_long = [b'a'; PORT_NAME_MAX_LEN + 1];
        assert_eq!(
            PortName::from_ascii(&too_long),
            Err(Errno::LengthOutOfRange)
        );
    }

    #[test]
    fn port_name_accepts_the_maximum_length() {
        let max = [b'a'; PORT_NAME_MAX_LEN];
        let name = PortName::from_ascii(&max).expect("max length is valid");
        assert_eq!(name.len(), PORT_NAME_MAX_LEN);
        assert_eq!(PortName::from_bytes(&name.to_le_bytes()), Ok(name));
    }

    #[test]
    fn port_name_rejects_a_non_letter_first_byte() {
        assert_eq!(PortName::from_ascii(b"1abc"), Err(Errno::OutOfRange));
        assert_eq!(PortName::from_ascii(b".abc"), Err(Errno::OutOfRange));
        assert_eq!(PortName::from_ascii(b"_abc"), Err(Errno::OutOfRange));
    }

    #[test]
    fn port_name_rejects_disallowed_bytes() {
        assert_eq!(PortName::from_ascii(b"Input"), Err(Errno::OutOfRange));
        assert_eq!(PortName::from_ascii(b"a/b"), Err(Errno::OutOfRange));
        assert_eq!(PortName::from_ascii(b"a b"), Err(Errno::OutOfRange));
    }

    #[test]
    fn port_name_rejects_trailing_and_double_dots() {
        assert_eq!(PortName::from_ascii(b"a."), Err(Errno::OutOfRange));
        assert_eq!(PortName::from_ascii(b"a..b"), Err(Errno::OutOfRange));
    }

    #[test]
    fn port_name_from_bytes_rejects_short_buffer() {
        assert_eq!(
            PortName::from_bytes(&[0u8; PortName::WIRE_LEN - 1]),
            Err(Errno::BufferTooSmall)
        );
    }

    #[test]
    fn port_name_from_bytes_rejects_bad_length_byte() {
        let mut wire = [0u8; PortName::WIRE_LEN];
        assert_eq!(PortName::from_bytes(&wire), Err(Errno::LengthOutOfRange));
        wire[0] = u8::try_from(PORT_NAME_MAX_LEN + 1).expect("fits in a byte");
        assert_eq!(PortName::from_bytes(&wire), Err(Errno::LengthOutOfRange));
    }

    #[test]
    fn port_name_from_bytes_rejects_nonzero_padding() {
        let name = PortName::from_ascii(b"abc").expect("valid name");
        let mut wire = name.to_le_bytes();
        wire[PortName::WIRE_LEN - 1] = 1;
        assert_eq!(PortName::from_bytes(&wire), Err(Errno::BadMagic));
    }

    #[test]
    fn port_name_from_bytes_rejects_bad_grammar_in_payload() {
        let mut wire = [0u8; PortName::WIRE_LEN];
        wire[0] = 3;
        wire[1] = b'a';
        wire[2] = b'/';
        wire[3] = b'b';
        assert_eq!(PortName::from_bytes(&wire), Err(Errno::OutOfRange));
    }

    #[test]
    fn port_name_equality_ignores_padding() {
        let a = PortName::from_ascii(b"a").expect("valid");
        let b = PortName::from_ascii(b"a").expect("valid");
        assert_eq!(a, b);
        let c = PortName::from_ascii(b"ab").expect("valid");
        assert_ne!(a, c);
    }

    #[test]
    fn port_name_debug_shows_the_name() {
        extern crate alloc;
        let name = PortName::from_ascii(b"input.pointer").expect("valid");
        assert_eq!(alloc::format!("{name:?}"), "PortName(\"input.pointer\")");
    }
}
