//! Datagram-socket client wrappers over the `netsock-v1` contract
//! (`plans/NETWORK.md` N4, `tairix_abi::net`).
//!
//! These are the pure-Rust client half of the socket ABI: thin marshalling
//! over the kernel-brokered [`crate::ipc_call`] to the reserved
//! [`NETSTACK_SOCKET_ENDPOINT`] (control plane) and [`crate::ipc_recv`] on
//! the client's own delivery port (receive plane). They add **no**
//! authority — every capability and input check stays kernel- and
//! stack-side ([`CAP_NET`](tairix_abi::CapabilityId::NET) is enforced by
//! the `netstack` dispatcher). A non-Rust program reaches the same
//! contract through the generated C ABI; this is the first-party path.
//!
//! # Receive plane
//!
//! Inbound datagrams — and, for a socket holding group memberships, each
//! change in where they are live — are delivered by the stack as
//! [`SocketDelivery`] frames sent to the async **port** the client bound and
//! named in [`socket`]. The client parks on that port and drains it with
//! [`recv`].
//! A delivery port is an inbox any process may post to, so every receive
//! here authenticates the sender as the stack by its kernel-attested
//! service account ([`from_network_stack`]) and discards anything else
//! (fail closed): a caller is only ever handed the stack's own deliveries.

use core::num::NonZeroU8;

use tairix_abi::net::{
    decode_accept_reply, decode_bind_reply, decode_send_reply, decode_socket_reply,
    decode_watch_reply, from_network_stack, AcceptedConnection, ShutdownHow, SocketAddr,
    SocketDelivery, SocketEcho, SocketId, SocketRequest, SocketStreamEvent, SocketType,
    WatchedEndpoint, NETSTACK_SOCKET_ENDPOINT, SOCKET_MAX_REPLY,
};
use tairix_abi::net_ipc::{address_parts, NetAddrFamily, IF_NAME_LEN};
use tairix_abi::notice::NoticeTopic;
use tairix_abi::origin::{ProcId, PROC_ID_LEN};
use tairix_abi::reply::decode_status_reply;
use tairix_abi::waitset::WaitSourceKind;
use tairix_abi::{Errno, Origin};

use crate::{ipc_call, ipc_recv, PrivatePort, WaitSet};

/// Largest fixed control-plane request header (no payload): comfortably
/// covers every [`SocketRequest`] but `Send`, which sizes its own buffer.
const REQUEST_HEADER_MAX: usize = 64;

const _: () = assert!(SocketRequest::HEADER_LEN <= REQUEST_HEADER_MAX);

/// Open a datagram socket of `family`, delivering inbound datagrams to the
/// async port `deliver_port` (an endpoint the caller has already bound).
///
/// # Errors
///
/// The typed [`Errno`] the stack returned — [`Errno::PermissionDenied`]
/// without `CAP_NET`, [`Errno::LimitExceeded`] at the socket-memory budget, or a
/// transport error.
pub fn socket(family: NetAddrFamily, deliver_port: u64) -> Result<SocketId, Errno> {
    let request = SocketRequest::Socket {
        family,
        sock_type: SocketType::Datagram,
        deliver_port,
    };
    let mut buf = [0u8; REQUEST_HEADER_MAX];
    let mut reply = [0u8; SOCKET_MAX_REPLY];
    let len = call(&request, &mut buf, &mut reply)?;
    decode_socket_reply(&reply[..len])
}

/// Open a connection-oriented TCP stream socket of `family`, delivering
/// inbound stream events ([`SocketStreamEvent`]) to the async port
/// `deliver_port` (an endpoint the caller has already bound).
///
/// The socket is created unconnected; call [`connect`] to actively open a
/// connection to a peer. The stack then delivers exactly one
/// [`Connected`](SocketStreamEvent::Connected), zero or more
/// [`Data`](SocketStreamEvent::Data), and exactly one
/// [`Closed`](SocketStreamEvent::Closed) to `deliver_port` over the
/// connection's life, and a [`Room`](SocketStreamEvent::Room) after each
/// short [`stream_send`] (drain them with [`stream_recv`]). Received bytes the
/// port has no room for wait in the connection, whose window shuts on the
/// peer until the port drains.
///
/// # Errors
///
/// The typed [`Errno`] the stack returned — [`Errno::PermissionDenied`]
/// without `CAP_NET`, [`Errno::LimitExceeded`] at the socket-memory budget, or a
/// transport error.
pub fn stream_socket(family: NetAddrFamily, deliver_port: u64) -> Result<SocketId, Errno> {
    let request = SocketRequest::Socket {
        family,
        sock_type: SocketType::Stream,
        deliver_port,
    };
    let mut buf = [0u8; REQUEST_HEADER_MAX];
    let mut reply = [0u8; SOCKET_MAX_REPLY];
    let len = call(&request, &mut buf, &mut reply)?;
    decode_socket_reply(&reply[..len])
}

/// Send stream bytes on a connected stream `socket`, returning the number
/// of bytes the stack accepted into the connection's send buffer. A full
/// buffer takes fewer than offered, possibly none, and a
/// [`Room`](SocketStreamEvent::Room) follows on the delivery port once at
/// least half of it is free, so the caller resends the remainder on that
/// event rather than on a timer. A stream `send` never carries a
/// destination (the peer is fixed at [`connect`]).
///
/// # Errors
///
/// The typed [`Errno`] the stack returned — [`Errno::NotConnected`] if the
/// connection is not established (or has closed), or a transport error.
pub fn stream_send(socket: SocketId, payload: &[u8]) -> Result<u32, Errno> {
    let request = SocketRequest::Send {
        socket,
        dest: None,
        interface: None,
        payload,
    };
    let mut buf = payload_buffer(payload)?;
    let mut reply = [0u8; SOCKET_MAX_REPLY];
    let len = call(&request, &mut buf, &mut reply)?;
    decode_send_reply(&reply[..len])
}

/// Receive the next inbound stream event the stack delivered to
/// `deliver_port`, decoding it into `buf`. Anything another sender posted
/// there is discarded unread.
///
/// # Errors
///
/// * The raw negative kernel result (as an [`Errno`] via
///   [`Errno::from_syscall`]) if the receive fails — [`Errno::WouldBlock`]
///   once nothing the stack sent is waiting, or after a bounded run of posts
///   it did not send, which are discarded.
/// * A decode [`Errno`] if the stack's message is not a well-formed
///   [`SocketStreamEvent`].
pub fn stream_recv(deliver_port: u64, buf: &mut [u8]) -> Result<SocketStreamEvent<'_>, Errno> {
    let len = recv_from_stack(deliver_port, buf)?;
    SocketStreamEvent::parse(&buf[..len])
}

/// Make a bound stream `socket` passive (LISTEN): it accepts inbound
/// connections on its bound local port instead of originating one.
///
/// [`bind`] the socket to its local port first; binding a privileged
/// (well-known) port needs `CAP_NET_BIND_PRIVILEGED`. When a connection is
/// ready the stack delivers a [`SocketStreamEvent::Accepted`] readiness
/// event to the socket's delivery port; drain it with [`stream_recv`] and
/// claim the connection with [`accept`].
///
/// # Errors
///
/// The typed [`Errno`] the stack returned — [`Errno::OutOfRange`] if the
/// socket is not an unconnected stream socket, [`Errno::AddressUnavailable`]
/// if it is not bound, or a transport error.
pub fn listen(socket: SocketId) -> Result<(), Errno> {
    status_call(&SocketRequest::Listen { socket })
}

/// Claim the next established connection queued on a listening `socket`,
/// returning its new child stream [`SocketId`] and the peer it came from;
/// the connection's stream events
/// ([`Connected`](SocketStreamEvent::Connected)/`Data`/`Closed`) are
/// delivered to `deliver_port` (an endpoint the caller has already bound).
///
/// Call this after a [`SocketStreamEvent::Accepted`] readiness event on the
/// listener's port, and repeat until it returns [`Errno::WouldBlock`] (no
/// more connections are ready).
///
/// # Errors
///
/// The typed [`Errno`] the stack returned — [`Errno::WouldBlock`] when no
/// connection is ready, [`Errno::OutOfRange`] if `socket` is not a
/// listener, [`Errno::LimitExceeded`] at the socket-memory budget, or a transport
/// error.
pub fn accept(socket: SocketId, deliver_port: u64) -> Result<AcceptedConnection, Errno> {
    let request = SocketRequest::Accept {
        socket,
        deliver_port,
    };
    let mut buf = [0u8; REQUEST_HEADER_MAX];
    let mut reply = [0u8; SOCKET_MAX_REPLY];
    let len = call(&request, &mut buf, &mut reply)?;
    decode_accept_reply(&reply[..len])
}

/// Bind `socket` to a local address and port; a `port` of `0` requests a
/// CSPRNG-drawn ephemeral port. Returns the bound port.
///
/// # Errors
///
/// The typed [`Errno`] the stack returned — [`Errno::AddressInUse`],
/// [`Errno::AddressUnavailable`], [`Errno::NotFound`] (unowned handle), or
/// a transport error.
pub fn bind(socket: SocketId, local: SocketAddr) -> Result<u16, Errno> {
    let request = SocketRequest::Bind { socket, local };
    let mut buf = [0u8; REQUEST_HEADER_MAX];
    let mut reply = [0u8; SOCKET_MAX_REPLY];
    let len = call(&request, &mut buf, &mut reply)?;
    decode_bind_reply(&reply[..len])
}

/// Set `socket`'s default peer: later [`send`]s may omit a destination and
/// inbound datagrams are filtered to this peer. A stream socket opens a
/// connection to it, over `interface` when one is named.
///
/// # Errors
///
/// The typed [`Errno`] the stack returned — [`Errno::NetworkUnreachable`]
/// when no interface (or not the named one) reaches a stream or datagram
/// socket's peer, and [`Errno::OutOfRange`] for a datagram or echo socket
/// naming an interface, or a stream's link-local peer named without one where
/// several links could reach it.
pub fn connect(
    socket: SocketId,
    peer: SocketAddr,
    interface: Option<[u8; IF_NAME_LEN]>,
) -> Result<(), Errno> {
    status_call(&SocketRequest::Connect {
        socket,
        peer,
        interface,
    })
}

/// Send one datagram from `socket`. `dest` is [`None`] to use the
/// connected peer (see [`connect`]); `interface` pins the one logical
/// interface it leaves by, or is [`None`] for the stack's own choice.
///
/// # Errors
///
/// The typed [`Errno`] the stack returned — [`Errno::NotConnected`] with
/// no `dest` and no connected peer, [`Errno::NetworkUnreachable`] (on a
/// named interface: that one cannot carry it), [`Errno::OutOfRange`] for a
/// link-local destination named without an interface where several links
/// could carry it, [`Errno::MessageTooLarge`], [`Errno::OutOfMemory`] when
/// the request cannot be built, or a transport error.
pub fn send(
    socket: SocketId,
    dest: Option<SocketAddr>,
    interface: Option<[u8; IF_NAME_LEN]>,
    payload: &[u8],
) -> Result<(), Errno> {
    let request = SocketRequest::Send {
        socket,
        dest,
        interface,
        payload,
    };
    let mut buf = payload_buffer(payload)?;
    let mut reply = [0u8; SOCKET_MAX_REPLY];
    let len = call(&request, &mut buf, &mut reply)?;
    decode_status_reply(&reply[..len])
}

/// Close `socket`, releasing its handle and leaving any joined groups.
///
/// # Errors
///
/// The typed [`Errno`] the stack returned.
pub fn close(socket: SocketId) -> Result<(), Errno> {
    status_call(&SocketRequest::Close { socket })
}

/// Watch the socket `owner` serves `endpoint`'s port from — the discovery
/// service's alone — its end delivered to `deliver_port` as a
/// [`SocketStreamEvent::Released`]. The watch is closed with [`close`].
///
/// # Errors
///
/// The typed [`Errno`] the stack returned — [`Errno::NotFound`] when `owner`
/// serves no such socket, [`Errno::PermissionDenied`] for any caller but the
/// discovery service, or a transport error.
pub fn watch(
    owner: ProcId,
    endpoint: SocketAddr,
    sock_type: SocketType,
    deliver_port: u64,
) -> Result<WatchedEndpoint, Errno> {
    let request = SocketRequest::Watch {
        owner,
        endpoint,
        sock_type,
        deliver_port,
    };
    let mut buf = [0u8; SocketRequest::HEADER_LEN + PROC_ID_LEN];
    let mut reply = [0u8; SOCKET_MAX_REPLY];
    let len = call(&request, &mut buf, &mut reply)?;
    decode_watch_reply(&reply[..len])
}

/// Half-close one or both directions of a connected stream socket, keeping
/// the handle open (POSIX `shutdown`).
///
/// [`ShutdownHow::Write`] sends a FIN after the buffered data and leaves the
/// socket readable, so a client signals end-of-request and still reads the
/// response; [`close`] is what releases the handle. Repeating a direction
/// already shut down succeeds.
///
/// # Errors
///
/// The typed [`Errno`] the stack returned — [`Errno::NotConnected`] for an
/// unconnected or listening socket, [`Errno::OutOfRange`] for a datagram or
/// echo socket (only TCP has a FIN).
pub fn shutdown(socket: SocketId, how: ShutdownHow) -> Result<(), Errno> {
    status_call(&SocketRequest::Shutdown { socket, how })
}

/// Open an ICMP/`ICMPv6` echo socket of `family` (the `ping` path),
/// delivering inbound echo replies ([`SocketEcho`]) to the async port
/// `deliver_port` (an endpoint the caller has already bound).
///
/// Opening one requires [`CAP_NET_RAW`](tairix_abi::CapabilityId::NET_RAW),
/// enforced by the stack; the stack owns the ICMP identifier, so a socket
/// only ever receives replies to its own requests.
///
/// # Errors
///
/// The typed [`Errno`] the stack returned — [`Errno::PermissionDenied`]
/// without `CAP_NET`/`CAP_NET_RAW`, [`Errno::LimitExceeded`] at the socket
/// quota, or a transport error.
pub fn icmp_echo_socket(family: NetAddrFamily, deliver_port: u64) -> Result<SocketId, Errno> {
    let request = SocketRequest::Socket {
        family,
        sock_type: SocketType::IcmpEcho,
        deliver_port,
    };
    let mut buf = [0u8; REQUEST_HEADER_MAX];
    let mut reply = [0u8; SOCKET_MAX_REPLY];
    let len = call(&request, &mut buf, &mut reply)?;
    decode_socket_reply(&reply[..len])
}

/// Send one ICMP/`ICMPv6` echo request from an echo `socket`. `dest` is
/// [`None`] to use the connected peer (see [`connect`]); its port field is
/// unused (ICMP has none) and must be zero. `interface` names the link that
/// carries it, which a link-local destination needs where more than one could.
/// The caller chooses the `sequence`, and the `hop_limit` ([`None`] for the
/// interface default); the stack owns the identifier.
///
/// # Errors
///
/// The typed [`Errno`] the stack returned — [`Errno::NotConnected`] with
/// no `dest` and no connected peer, [`Errno::NotFound`] for an `interface`
/// that is not there, [`Errno::NetworkUnreachable`],
/// [`Errno::MessageTooLarge`], or a transport error.
pub fn send_echo(
    socket: SocketId,
    dest: Option<SocketAddr>,
    interface: Option<[u8; IF_NAME_LEN]>,
    sequence: u16,
    hop_limit: Option<NonZeroU8>,
    payload: &[u8],
) -> Result<(), Errno> {
    let request = SocketRequest::SendEcho {
        socket,
        dest,
        interface,
        sequence,
        hop_limit,
        payload,
    };
    let mut buf = payload_buffer(payload)?;
    let mut reply = [0u8; SOCKET_MAX_REPLY];
    let len = call(&request, &mut buf, &mut reply)?;
    decode_status_reply(&reply[..len])
}

/// Join multicast `group` on `socket`, so it receives the group's traffic.
///
/// # Errors
///
/// The typed [`Errno`] the stack returned — [`Errno::OutOfRange`] for a
/// non-multicast group, [`Errno::LimitExceeded`] at the group quota.
pub fn join_multicast(socket: SocketId, group: SocketAddr) -> Result<(), Errno> {
    status_call(&SocketRequest::JoinMulticast { socket, group })
}

/// Leave multicast `group` previously joined on `socket`.
///
/// # Errors
///
/// The typed [`Errno`] the stack returned.
pub fn leave_multicast(socket: SocketId, group: SocketAddr) -> Result<(), Errno> {
    status_call(&SocketRequest::LeaveMulticast { socket, group })
}

/// Receive the next delivery the stack made to `deliver_port` — a datagram,
/// or a change in where the socket's memberships are live — decoding it into
/// `buf`. Anything another sender posted there is discarded unread.
///
/// # Errors
///
/// * The raw negative kernel result (as an [`Errno`] via
///   [`Errno::from_syscall`]) if the receive fails — [`Errno::WouldBlock`]
///   once nothing the stack sent is waiting, or after a bounded run of posts
///   it did not send, which are discarded.
/// * [`Errno::BadMagic`] / [`Errno::LengthOutOfRange`] / … if the stack's
///   message is not a well-formed [`SocketDelivery`].
pub fn recv(deliver_port: u64, buf: &mut [u8]) -> Result<SocketDelivery<'_>, Errno> {
    let len = recv_from_stack(deliver_port, buf)?;
    SocketDelivery::parse(&buf[..len])
}

/// Receive the next thing the stack delivered to `deliver_port` about one of
/// the socket's echo requests — a reply, or an ICMP error a router or the
/// destination sent about it (see [`SocketEcho::outcome`]) — decoding it into
/// `buf`. Anything another sender posted there is discarded unread.
///
/// # Errors
///
/// * The raw negative kernel result (as an [`Errno`] via
///   [`Errno::from_syscall`]) if the receive fails — [`Errno::WouldBlock`]
///   once nothing the stack sent is waiting, or after a bounded run of posts
///   it did not send, which are discarded.
/// * [`Errno::BadMagic`] / [`Errno::LengthOutOfRange`] / … if the stack's
///   message is not a well-formed [`SocketEcho`].
pub fn recv_echo(deliver_port: u64, buf: &mut [u8]) -> Result<SocketEcho<'_>, Errno> {
    let len = recv_from_stack(deliver_port, buf)?;
    SocketEcho::parse(&buf[..len])
}

/// Wait-set token of an [`EchoSocket`]'s delivery port.
const ECHO_DELIVER_TOKEN: u64 = 1;
/// Wait-set token of the network-interfaces notice.
const ECHO_NETWORK_TOKEN: u64 = 2;
/// An [`EchoSocket`]'s mailbox depth: answers to a full burst of outstanding
/// probes queue rather than back-pressure the stack.
const ECHO_DELIVER_CAPACITY: usize = 64;

/// An ICMP/`ICMPv6` echo socket connected to one peer, with its own delivery
/// port — what `ping`, `traceroute` and the network map probe through.
///
/// Answers and network changes are waited on through separate wait-sets: the
/// delivery port stays ready while an answer is undrained, so a wait for the
/// network that also watched it would return at once, over and over. Every
/// wait parks until its own deadline or the event it waits for. Dropping the
/// socket closes it and releases its port and wait-sets.
pub struct EchoSocket {
    socket: SocketId,
    answers: WaitSet,
    network: WaitSet,
    deliver: PrivatePort,
    buf: alloc::vec::Vec<u8>,
}

impl EchoSocket {
    /// Open an echo socket connected to `peer`, so only answers about the
    /// requests it sends reach it.
    ///
    /// # Errors
    ///
    /// The refusal of the port, the wait-sets, the socket, or the connect —
    /// [`Errno::PermissionDenied`] without `CAP_NET`/`CAP_NET_RAW`.
    pub fn connect(peer: core::net::IpAddr) -> Result<Self, Errno> {
        let buf = tairix_util::fallible::filled(SocketEcho::MAX_WIRE_LEN, 0u8)
            .ok_or(Errno::OutOfMemory)?;
        let deliver = PrivatePort::bind(SocketEcho::MAX_WIRE_LEN, ECHO_DELIVER_CAPACITY)?;
        let answers = WaitSet::create()?;
        answers.add(WaitSourceKind::Port, deliver.id(), ECHO_DELIVER_TOKEN)?;
        let network = WaitSet::create()?;
        network.add(
            WaitSourceKind::SystemNotice,
            u64::from(NoticeTopic::Network.as_u32()),
            ECHO_NETWORK_TOKEN,
        )?;
        let (family, addr) = address_parts(peer);
        let socket = icmp_echo_socket(family, deliver.id())?;
        // An echo peer carries no port. Connecting records it, so the stack
        // filters answers to it, and assigns the socket's identifier.
        if let Err(errno) = connect(
            socket,
            SocketAddr {
                family,
                addr,
                port: 0,
            },
            None,
        ) {
            let _ = close(socket);
            return Err(errno);
        }
        Ok(Self {
            socket,
            answers,
            network,
            deliver,
            buf,
        })
    }

    /// Send echo request `sequence` with `payload`, carrying `hop_limit`, or
    /// the interface default for [`None`].
    ///
    /// # Errors
    ///
    /// The stack's refusal — [`Errno::NetworkUnreachable`] while no interface
    /// can carry it yet.
    pub fn send(
        &self,
        sequence: u16,
        hop_limit: Option<NonZeroU8>,
        payload: &[u8],
    ) -> Result<(), Errno> {
        send_echo(self.socket, None, None, sequence, hop_limit, payload)
    }

    /// Hand `read` the next thing the stack delivered about one of this
    /// socket's requests, parking until one arrives or `deadline_ns` passes;
    /// [`None`] once it has.
    ///
    /// # Errors
    ///
    /// A failed receive or wait, or a malformed delivery.
    pub fn recv_until<R>(
        &mut self,
        deadline_ns: u64,
        read: impl FnOnce(&SocketEcho<'_>) -> R,
    ) -> Result<Option<R>, Errno> {
        loop {
            match recv_echo(self.deliver.id(), &mut self.buf) {
                Ok(echo) => return Ok(Some(read(&echo))),
                Err(Errno::WouldBlock) => {
                    if self.answers.wait_until(deadline_ns)?.is_none() {
                        return Ok(None);
                    }
                }
                Err(other) => return Err(other),
            }
        }
    }

    /// Park until the machine's network interfaces next change or
    /// `deadline_ns` passes, answering whether they changed.
    #[must_use]
    pub fn await_network(&self, deadline_ns: u64) -> bool {
        matches!(self.network.wait_until(deadline_ns), Ok(Some(_)))
    }
}

impl Drop for EchoSocket {
    fn drop(&mut self) {
        let _ = close(self.socket);
    }
}

/// A zeroed request buffer for a header and `payload`, refused as
/// [`Errno::OutOfMemory`] rather than aborting when the heap cannot supply it.
fn payload_buffer(payload: &[u8]) -> Result<alloc::vec::Vec<u8>, Errno> {
    tairix_util::fallible::filled(REQUEST_HEADER_MAX + payload.len(), 0u8).ok_or(Errno::OutOfMemory)
}

/// How many posts the network stack did not send one receive discards before
/// answering [`Errno::WouldBlock`], so a sender refilling the mailbox as fast
/// as it drains costs a receive a bounded number of passes.
const FORGED_PER_RECEIVE: usize = 64;

/// Dequeue messages from `port` into `buf` until one the network stack
/// sent, returning its length: [`Errno::WouldBlock`] at an empty mailbox, or
/// after [`FORGED_PER_RECEIVE`] forged posts.
fn recv_from_stack(port: u64, buf: &mut [u8]) -> Result<usize, Errno> {
    for _ in 0..FORGED_PER_RECEIVE {
        let mut sender = [0u8; tairix_abi::ORIGIN_WIRE_LEN];
        let len = ipc_recv(port, buf, &mut sender).map_err(Errno::from_syscall)?;
        if from_network_stack(&Origin::from_bytes(&sender)?) {
            return Ok(len);
        }
    }
    Err(Errno::WouldBlock)
}

/// Encode `request` into `buf`, call the socket endpoint, and return the
/// reply length written into `reply`.
fn call(request: &SocketRequest<'_>, buf: &mut [u8], reply: &mut [u8]) -> Result<usize, Errno> {
    let len = request.encode(buf)?;
    ipc_call(NETSTACK_SOCKET_ENDPOINT, &buf[..len], reply).map_err(Errno::from_syscall)
}

/// A control call whose success reply is the bare status frame.
fn status_call(request: &SocketRequest<'_>) -> Result<(), Errno> {
    let mut buf = [0u8; REQUEST_HEADER_MAX];
    let mut reply = [0u8; SOCKET_MAX_REPLY];
    let len = call(request, &mut buf, &mut reply)?;
    decode_status_reply(&reply[..len])
}

#[cfg(test)]
mod tests {
    use super::*;
    use tairix_abi_trap::seam::capture;

    fn socket() -> EchoSocket {
        EchoSocket {
            socket: 1,
            answers: WaitSet(2),
            network: WaitSet(3),
            deliver: PrivatePort(4),
            buf: alloc::vec::Vec::new(),
        }
    }

    /// Posts the network stack did not send, arriving as fast as they are
    /// taken, end a receive after a bounded number of passes rather than
    /// holding its caller's loop for as long as the flood lasts.
    #[test]
    fn a_flood_of_forged_posts_ends_a_receive() {
        let mut buf = [0u8; 8];
        let mut answered = Ok(0);
        let _ = capture(0, || answered = recv_from_stack(4, &mut buf));
        assert_eq!(answered, Err(Errno::WouldBlock));
    }

    #[test]
    fn waiting_for_the_network_never_watches_the_answers() {
        // An undrained answer keeps the delivery port ready, so a wait for the
        // network that watched it would return at once, over and over.
        let socket = socket();
        let (number, args) = capture(0, || {
            let _ = socket.await_network(u64::MAX);
        });
        assert_eq!(number, crate::NUM_WAITSET_WAIT);
        assert_eq!(args[0], 3, "the network's own set");
    }
}
