# `tairix-netchan`

`lib/netchan` is the **driver side of the `netchan-v1` NIC device-channel
contract** (`plans/NETWORK.md` §2.3, N4c/N4d/N14a): everything a link-layer
driver process must do around an opened device to serve the network stack,
written once so every NIC driver shares one control plane.

## Why it exists

The stack (`userland/net/netstack`) and a NIC driver run as separate
processes. The stack owns the shared frame-ring region and is the channel's
*client*; the driver owns the device (MMIO/DMA/IRQ) and is its *server*. The
wire codecs for that contract live in `lib/abi::driver::net_channel`, but the
*server behaviour* is not a wire type — it is attach state, geometry
validation, and a wait-set loop. That behaviour originally lived in
`lib/virtio_net`, which meant a second NIC driver would have had to link the
virtio-net device engine to reach it. It lives here instead, over the
`tairix_abi::driver::net::Net` trait, so a driver for any silicon composes it.

Today both `drivers/network/virtio_net_driver` and
`drivers/network/genet` are that composition, and each is reduced to
device bring-up plus one `serve` call.

## Two layers

`NetChannelServer<N: Net>` is the pure, host-testable per-request handler. It
performs no I/O: the caller receives the request, maps the granted region, and
sends the reply this server produces, so the whole control plane is exercised
on the host against a mock device.

- A fresh server is **detached**: it answers `Facts` (so the stack can size
  the ring geometry from the device's MTU) and refuses `Service` with
  `NotConnected`.
- `Attach` validates the offered geometry against the device — both
  directions must carry at least one device frame, and a segmenting device's
  transmit ring must carry a super-frame — and moves to **attached** by the
  calling stack instance. An attach replaces any before it, whose region the
  driver has already given back, so a refused one leaves the server detached;
  it never half-binds.
- `Service` binds a `FrameRings` view over the caller-mapped region and
  drives exactly one `Net::service` doorbell.
- `Detach` returns to detached; the device stays live for a later re-attach.

`Drain` is its interrupt-path counterpart, and pure for the same reason: it
folds in one `ServiceReport` at a time and answers what the loop must do next
(service again, unmask and look once more, re-mask and resume, stop) plus,
at the end, what the stack must be told. Getting that wrong is not a subtle
bug — unmasking into a still-asserted level condition spins the driver, and
stopping while masked without saying so wedges the interface — so the whole
policy is decided where a host test can drive it, and the loop supplies only
the mask-register writes and the notify.

`Masked` is the one name for "the completion sources are still down": the
receive ring filled (`BackPressure`), the round budget ran out
(`BudgetSpent`), or a service faulted (`Fault`). All three mean the same
thing to the stack — only its next `Service` can release or diagnose them —
so all three set the notify's back-pressure flag (`needs_release`).

Whether they may be *re-armed* is a different question (`may_rearm`), and
only a fault forbids it. This matters because the two paths into a drain
have different channels back: the interrupt path leaves the sources down and
the notify asks the stack to release them, but a doorbell's reply asks for
nothing — a `ServiceReport`'s `rx_ring_full` is not a request — so a source
left masked *there* has nothing scheduled to lift it and the interface
silently stops being interrupt-driven. The doorbell path therefore always
re-arms unless the device faulted, which is self-healing: the stack has just
drained its ring, and a source still asserted merely re-interrupts, which is
the path that does carry a release. With a 16-slot shared ring against a
64-descriptor device ring, back-pressure is a routine outcome rather than an
emergency, so that release edge is load-bearing, not a corner case.

`serve(net, irq_handle)` is the freestanding process loop, compiled only for
the bare-metal targets a driver binary is built for. It:

1. binds the device-channel endpoint `NET_CHANNEL_ENDPOINTS` reserves for the
   node the driver was loaded for, which the kernel admits for that node's
   driver alone, **restricted-sender requiring `CAP_NET_RAW`**, on top of the
   `CAP_IPC_BIND_PRIVILEGED` gate the reserved-id bind already demands. The
   tools that open echo sockets (`ping`, `traceroute`, `netmap`) hold
   `CAP_NET_RAW` too, so the kernel's gate is only the first: the loop reads
   every call's attested origin and answers it only when
   `NetChannelServer::admit` does — the network stack's service account, and
   once a stack has attached only the instance that attached, save for
   `Facts` and the `Attach` a restarted stack makes in its predecessor's
   place — refusing any other caller `PermissionDenied` and logging it
   (event 29181);
2. publishes a hardware-tree node carrying that endpoint as a grant request
   (`NETCHAN_NODE_COMPATIBLE`), which the device manager observes and hands to
   the stack over its capability-gated admin surface. The kernel re-parents
   the node under the driver's *own* matched node, which is how `devmgr`
   recovers the NIC's stable bus location from the published channel. A
   radio's loop (`tairix_wlanchan::serve_radio`) serves the channel beside its
   control channel, which borrows the device the channel holds
   (`NetChannel::device_mut`), and publishes both nodes before the driver's
   node settles. A control call may meet frames while it waits on the
   device, so the loop runs the frame path after each one. A radio's port
   opens and closes under a control call, which
   no interrupt reports, so before each park the loop follows the link
   (`NetChannel::follow_link`): where the device's facts state a link other
   than the one the stack last heard (`NetChannelServer::link_moved`), it
   drains and rings the stack as an interrupt would;
3. parks on a wait set over `{call endpoint, device interrupt}` for the life
   of the driver — never busy-polls (`AGENTS.md` §2.23). A call wake serves
   one request. An interrupt wake **masks** the device's completion sources
   first (acknowledging alone would not stop a re-fire: the latch sits over a
   level condition that is still true while frames are undrained), then
   acknowledges, then harvests the rings into the shared region itself under
   `Drain`, and wakes the stack with a single notify. The notify carries what
   the driver already knows — whether the link or its attachment changed,
   whether a source is still masked, and the device's cumulative pre-filter
   count — so a pure receive costs the stack no `Service` call at all. The
   link itself travels only on a `Service` reply (`ServiceReport::link_report`):
   a notify saying it changed makes the stack doorbell for it, so a notify that
   waited in the port can never set an older link over the one a newer reply
   reported. A change is any pass reporting other than the drain began from, so
   a flap within one drain still reaches the stack; the driver begins from the
   link its facts stated at attach, which the stack reads after attaching. A
   drain after a `Service` reply, which the reply's link predates, notifies a
   change it sees the same way. The pre-filter count is not a convenience: a
   receive-only interface rings no doorbell, so without it the operator's
   `stats:net/<iface>/rx.filtered` would sit frozen at whatever the last
   transmit happened to observe. A notify the stack's port refuses is held
   rather than dropped (`Notifier`), since it is the only report of a
   receive and of a masked source. One refused for room or for the driver's
   own IPC budget is offered again on the port's room wake, a member armed
   only while one is owed; one the kernel had no memory for, after
   `IPC_MEMORY_RETRY_NS`; and one refused for good is counted and recorded
   (event 29182). A notify rung while one is owed folds into it, keeping any
   link-change or back-pressure claim, and a held notify goes out with the
   device's newest count; an attach or a detach forgets it. The stack keeps the
   largest count it has seen, so one read out of order cannot take it back.

## Fail closed

Every reply is a fully-encoded `netchan-v1` frame carrying a typed `Errno`: a
service call before attach, a region too small for the agreed geometry, or a
device fault is never a panic and never a partially-applied action. Every
set-up refusal in `serve` ends the driver through `tairix_drvrt::exit`, its
reason recorded with the step that failed, rather than degrading into a busy
re-poll.

## Test surface

`cargo test -p tairix-netchan` drives `NetChannelServer` against an
in-process loopback `Net`: the facts reply and its device-fault path, the
detached/attached transitions, a frame round-tripping through one service
doorbell, a geometry too small for the device, a wrong-length region,
detach, a refused re-attach leaving the channel detached, and who may call:
every request refused to a principal other than the network stack, and
once a stack has attached, every request but `Facts` and `Attach` refused to
another instance. `Drain` is driven directly over synthetic reports: the re-arm
look-once-more, a frame landing in that window, a full ring, a fault, a
link change with no frame moved, the pre-filter count reaching the notify,
and an exhausted round budget stopping masked *and* asking for release.
`Notifier` is driven directly too: a notify refused for room or budget posted
on the room wake, one refused for memory posted once its retry falls due with
no room member armed, one refused for good counted and never offered again,
one to a port that is gone dropped unrecorded, notifies folding into the one
owed, and a refused room watch falling back to the timed retry. The process loop is exercised live by the two-process QEMU verticals
(`netstack_autoload_qemu_*`, `netstack_dhcp_qemu_*`,
`netstack_dhcp6_qemu_*`), which drive the real stack against the real server
across a process boundary.
