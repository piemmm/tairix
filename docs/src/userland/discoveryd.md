# Link-local service discovery (`discoveryd`)

`discoveryd` is the link-local discovery service — multicast DNS / DNS-SD, and
the computers WS-Discovery names — installed at
`/System/Services/discoveryd.app/Run` and started by PID 1 at boot: a segment
takes time to answer, so the service should already be listening when a program
first asks. It requires `network-up`, so it starts once the network stack
answers, and since its sockets live in the stack, a stack relaunch stops it and
starts it again against the new one. The staged design is `plans/ZEROCONF.md`. Programs reach it through
[`lib/discovery`](../lib/discovery.md); the protocol engines are
`tairix_net::mdns` and `tairix_net::wsd` ([`lib/net`](../lib/net.md)); the
containment is the supervised session of [`lib/sandbox`](../security/sandbox.md).

It asks questions of the segment for its clients, and announces the services
its clients serve — and this computer, under its host label — on the networks
an administrator set to publish.

## The authority split

A multicast DNS or WS-Discovery datagram, and a computer's metadata, are
written by whoever shares the segment — a café's network, a compromised
printer. The process that parses them therefore holds nothing worth taking.

| | Front | Decoder |
|---|---|---|
| Is | the service as started | the same binary, respawned in the kernel's sandbox spawn mode |
| Holds | the multicast DNS and WS-Discovery sockets, the connections metadata is fetched over, the watches on each publication's socket, the discovery endpoint, `CAP_NET`, `CAP_SANDBOX_SPAWN`, `CAP_IPC_BIND_PRIVILEGED`, `CAP_FS_ACCESS` (the grant store, read once at start), `CAP_LOG_EMIT` | two pipe ends; an empty capability record and the sandbox syscall allow-list |
| Parses | nothing a peer sent; only fixed fields from its decoder, each bounds-checked | every datagram and metadata response, through one engine of each protocol per interface, which also holds what that interface announces |
| Has a clock | yes | no: each frame that moves time carries the instant |
| Has randomness | the kernel CSPRNG | none of its own: its cache key and CSPRNG key arrive in its first frame |

The network stack reserves the multicast DNS and WS-Discovery ports and groups
to the service's account (`DISCOVERYD_UID`), so no other process can hear the
segment's answers or send a query that draws unicast replies from every
responder on it.

## Clients

A client opens a **session** on the reserved `DISCOVERY_ENDPOINT`, naming a
delivery port its own process owns, and starts typed requests in it
(`tairix_abi::discovery_ipc`): browse a service type, resolve an instance, look
up a host's addresses, name a link-local address, enumerate every type,
browse the computers WS-Discovery names, or publish a service it serves
([Publication](#publication)). The
kernel attests the port's owner
([`call_peer_port`](../architecture/syscalls.md)); any other port, bound or
not, is refused alike, so no caller can aim the service's doorbell at another
process's mailbox. Each request is answered continuously until it is stopped.
Answers queue in the session and are taken with a call that never waits; the
service rings the port once when answers are waiting and not again until the
client has collected them all, so a slow reader costs one doorbell however many
answers queue. A doorbell its port refuses for room or for the service's own
IPC budget is owed, not lost, and posted once the port has room; one the
kernel had no memory for is offered again after `IPC_MEMORY_RETRY_NS`, and one
refused for good is given up on and recorded (`25_006`), its answers left for a
collect. A client believes a doorbell only when its
kernel-attested sender is the service's account and it names one of the
client's own sessions.

The service derives every name it asks the segment from the request's fields,
so the type a browse is scoped to is a field it reads, never a name the caller
spelled. Every answer names the interface it was learned on, and nothing merges
two links.

### Admission

Decided from the caller's kernel-attested `Origin`, before any state is
touched:

| Request | Needs |
|---|---|
| any | `CAP_NET` |
| host, reverse | nothing more |
| browse, resolve | a grant for the type, or `CAP_NET_DISCOVER_ALL` |
| computers | a grant for `_smb._tcp`, or `CAP_NET_DISCOVER_ALL`: what a computer offers is learned from its file service |
| enumerate types | `CAP_NET_DISCOVER_ALL` |
| publish | an application the kernel attests, a `publish` grant for the type, and the caller serving the port it names |

Grants live in `/System/Security/Policy/Discovery`. The image builder writes
them from each signed manifest's `browses` and `publishes` lists, keyed on the
bundle id and publisher the load gate attests, so a grant is never more than a
verified manifest asked for. A type worth impersonating — the file server,
the login host, the printer, the web interface — is *reserved*
(`RESERVED_SERVICE_TYPES`), and the builder grants publishing one only where
its own administrator table names the bundle (`smbd`'s `_smb._tcp`). The service reads the store once at start and takes it
whole or not at all: a store that does not parse grants nothing, and says why.
A refusal names what the caller lacked and the type it asked for, never whether
another principal holds that type.

### Bounds

Fixed containment bounds, since each is state the service holds for a client,
sized so an inventory of a segment of hundreds of hosts fits one account
(`netmap` holds up to 577 requests in one session):

| Bound | Value |
|---|---|
| Sessions per account | 32 |
| Requests per account, across its sessions | 1024 |
| Queued answers per session | 256 KiB |
| Queued answers per account, across its sessions | 1 MiB |
| Queued answers in all | 16 MiB |
| Sessions in all | 4096 |
| Requests in one session asking one question | 2 |
| Fresh questions an account's requests raise | a burst of 64, then 16 a second |
| The same, every account together | a burst of 256, then 64 a second |
| Replays an account's joins cost the decoder | a burst of 32, then 8 a second |
| The same, every account together | a burst of 256, then 64 a second |
| Distinct questions, every client together | 4096 (`mdns::MAX_QUESTIONS`) |

Past any queue bound a request's updates are dropped and it is told `Lost`
once, after everything queued before. Requests are counted per account so
opening sessions cannot multiply them. An account's queues together hold a
sixteenth of the whole, so readers that never collect fill the service only
from sixteen accounts. An account is charged a question slot for each
subscription its requests hold and each question it left that the decoder has
not yet said it stopped, and is held to half the questions every client
shares. An account charged its floor of 256 raises a fresh question only while
more than 1024 slots remain free, so accounts asking all they may can together
fill no more than three quarters of the table, and four floors' worth is
always left for the rest. A request is admitted only after its authority is checked, so a caller
at its bound asking what it may not ask is refused and audited as
unauthorised. A drained queue gives back its storage. A session, a request,
an answer, a grant, and a request's place in a question it shares are each
found by key, an exited owner's sessions by the owner, and the doorbells owed
and the losses a session owes by their own lists, so no call or answer costs a
scan of the tables. Only a link edge and a replaced decoder, both rare, visit
every question.

A session ends when its owner exits: the service watches every principal it
holds a session for through the kernel's peer-exit watch
([`peer_watch`](../architecture/syscalls.md)), so a client that dies takes its
questions with it.

## Publication

A client publishes an instance of a service type, its label, its port and its
`TXT`, and is told where it stands on each interface as it moves: `Live` under
the label it holds there — the one asked for, or one a peer's conflicting
claim moved it to — and the host label peers reach it at there, `Lapsed`
when that interface stops carrying it, and
`Conflicted` when peers claimed every name it was moved to. Stopping the
request withdraws it; the socket serving its port closing ends it and is told
as `Released`, after which the request is gone. A client whose queue has no
room for that is told `Lost` instead, and the request stands for it to stop.

The three gates are checked before anything is held:

- **Attested.** The caller's `AppIdentity` comes from the kernel, never the
  wire; a caller with none may not publish.
- **Granted.** The grant store must hold a `publish` grant for that identity
  and type.
- **Owned.** The stack must find the caller's own socket on the port — a
  listener for a TCP type, an unconnected bound socket for a UDP one — and
  hands the service a *watch* on it, whose one release event ends the
  publication. A socket bound to one address is reached only from a link that
  holds it. Every publication its owner holds on one socket shares that
  socket's one watch, which ends with the last of them. The stack answers
  `NotFound` however the port is not served, and only that is the caller's
  refusal; any other answer — no room for a watch, say — is the stack's, and
  is the publication's error as it stands.

Bounds, fixed: sixteen publications in all, four an account, and a burst of
four then one a second for each account (sixteen, then four a second, for
every account together). Sixteen is what one interface's engine always has
room for beside the host record, every publication twice over while a
withdrawn generation's goodbyes are still going.

Ending a publication never fails: it is kept, answering nothing, until the
decoder has been told to withdraw it from every interface it stood on, so no
withdrawal is lost to a full pipe or a refused allocation.

What a publication is asked as on an interface is recorded before the decoder
is told, so the decoder's report always finds it and it is not asked there
again while that stands; one with no room to record it is asked at the next
sync, `IPC_MEMORY_RETRY_NS` later at the latest.

### What an interface announces

An interface announces anything only while its posture is `publish`, this
computer has a host label — the host name's first label — and the interface
holds an address an announcement may carry: an IPv4 address, or an RFC 8981
temporary IPv6 address, each usable now. A stable IPv6 address is never
announced. There it announces a unique host record (`A`/`AAAA`, with its
`NSEC`) and each publication reached from it, as a unique `SRV`/`TXT` naming
the host record's claimed name. A publication is reached from an interface
only where its owner serves the port in every family the host record there
carries: the stack keeps each family's ports apart, so a peer sent to a
family the owner does not serve could reach another process on the port.
A type's `PTR` to an instance is announced
only once the instance name is claimed, so peers are never pointed at a name
another responder owns, and each type is listed once under
`_services._dns-sd._udp.local` while any instance of it stands. A host record
renamed by a conflict retargets every `SRV`; an instance renamed moves its
`PTR`. Under `browse` or `off` this computer announces nothing.

A name given up to conflicting claims is an audit event and is claimed
afresh only under a new claim: the host name or the address set moving, or
the posture leaving `publish` and coming back. Withdrawing anything sends
RFC 6762 §10.1 goodbyes rather than letting records decay.

### Posture

Each interface's `discovery.mode` (`plans/ZEROCONF.md` §7) is `off`, `browse`
(the default) or `publish`, set in `network.conf` and applied by the stack:
`off` leaves the discovery groups on that interface and lets no discovery
datagram out of it, not even a goodbye. The front treats an interface set
`off`, or one whose posture it has not read, as down: no engine runs for it
and nothing heard on it is relayed. It reads every interface's posture and
addresses from the stack's interface state at start and again on each
`Network` notice, and the host name — the system identity's, which the
machine configuration's `os.hostname` names — on each `Configuration`
notice. A reading of the interfaces that fails announces nothing anywhere
until one succeeds, tried again after a second, then a wait doubling to 32
seconds.

### Stopping

The service manager stops the service with a signal. The front then ends
every publication and asks the decoder to retire: every record goes with its
goodbyes, and the decoder says so once the goodbyes are sent. The front exits
then, or after two seconds, whichever is sooner.

## Questions

Each distinct question — a form and a name — is asked once, however many
requests share it, on every interface whose link is up. A request that joins a
question already asked is brought up to date by a replay from the decoder's
cache rather than from a second copy in the front.

A question replays to one group of requests at a time: those joining while a
replay waits to be sent share it, and those joining while one is in flight
share the next. A replay walks everything the question holds, so a join that
needs a fresh one is charged to the account's replay budget and refused with
`Busy` once it is spent; a request starting and stopping in a loop costs no
more than that. A fresh question is queried on every link out of the group
budget every client shares, so it is charged to the account's fresh-question
budget the same way: one client churning names cannot starve another's first
query. A session may hold two requests asking one question — a
replacement started before the request it replaces stops — and no third, since
each copy costs every answer's fan-out and buys nothing.

A question keeps its requests in runs: those told every edge, those owed the
replay in flight, those owed the next, and those whose queue lost answers and
take nothing more. An edge is offered to the first run alone, a replayed answer
to the second, so a crowd of stalled or replaying requests costs an answer
nothing. An answer renewed again within a second of the last renewal told —
copies of one record, which an honest responder never sends faster — is not
told again.

A question's id is its slot in the front's table. The decoder acknowledges
every stop, and the id is given to another question only after that word:
frames cross the pipe in order, so no answer to the old question can follow
it, and ids are reused rather than run out.

The decoder owes an acknowledgement for every stop, link edge, and replay it
is sent, in the order they were sent. The front holds what it is owed in that
order with the instant each was sent: an acknowledgement out of order, of
something never sent, or withheld for 30 seconds condemns the decoder, so one
that stops answering cannot keep an id, a link's answers, or a late joiner's
replay from moving. A replaced decoder owes nothing, and every id it was
stopping is free at once.

The front keeps keyed fingerprints of what each question holds on each link,
which is all it needs to hold the decoder to its word: an answer is added once,
renewed or retired only while held, and never beyond the most records an honest
engine's cache holds on one link — counted across every question there, since
each cached record answers one question at most. An answer that crossed a stop,
a flush, a link edge, or a replaced decoder in flight is stale and dropped; one
no honest decoder sends — about an id that holds no question, or a stop it was
never told — condemns it.

## Computers

The computers question is asked of each link's WS-Discovery engine — the April
2005 draft Windows and Samba's `wsdd` speak — rather than of multicast DNS.
While it is asked the engine probes for `wsdp:Device` targets every minute, in
SOAP-over-UDP's four sendings, and names each target that says it is a
`pub:Computer` by fetching its metadata: a WS-Transfer `Get` at the address its
message came from, by the `XAddrs` URL naming that address or else one naming a
host, as a QNAP NAS's does. The name is never resolved, only written in the
request's `Host` field, so a peer can steer a fetch at nobody but itself. An
answer is the computer's name, its workgroup or domain, the address it answers
at, and a key — a keyed hash of its endpoint — that is its identity for as long
as the service runs. A rename, or a move to another address, crosses as the old
answer retired and the new one added; a computer heard on both families keeps
the address it was first heard at until that one falls silent, so it does not
flip between them every round. A computer that says goodbye, or answers no
round for two and a half minutes, is retired.

The engine believes a `ProbeMatches` or `ResolveMatches` only when it answers a
probe or resolve the engine sent in the last ten seconds, ignores a message it
has seen in the last 64 and an announcement older than the target's last in its
`AppSequence` — an answer is current however it is numbered, since a QNAP NAS
gives every answer a fresh instance — holds at most 128 targets per link and
four per sender, and has at most two fetches in flight per link, retrying a
failed one after 30 seconds, doubling to five minutes. A fetch whose target
moved or changed while it flew is made again rather than believed.

## The channel

Every frame is one fixed layout behind a one-byte tag, and both directions
refuse a frame whose tag, length, or any field is not exactly what an honest
peer sends. The encodings are canonical: a frame that decodes re-encodes to
exactly its bytes.

| Direction | Frame | Carries |
|---|---|---|
| front → decoder | `Configure` | the cache key and CSPRNG key; the first frame, sent once |
| front → decoder | `Datagram` | the instant, the arrival interface, the sender's address and port, whether it went to the group, the payload unread |
| front → decoder | `Tick` | the instant |
| front → decoder | `Link` | the instant, an interface, and whether its link came up — with its multicast DNS and WS-Discovery send budgets as the front holds them — or went down |
| front → decoder | `Ask` | the instant, a question id below `MAX_QUESTIONS`, its form, and the name |
| front → decoder | `Stop` | a question id, which the decoder acknowledges with `Stopped` |
| front → decoder | `Replay` | a question id and a token naming the requests owed it |
| front → decoder | `Wsd` `Datagram` | the instant, the arrival interface, the sender's address, the payload unread |
| front → decoder | `Wsd` `Fetched` / `FetchFailed` | the instant, the interface and the fetch id, and for a fetch that completed the whole response, at most 16 KiB, unread |
| front → decoder | `Host` | the instant, an interface, a claim, and the host label and addresses to announce there, or neither to announce nothing |
| front → decoder | `Publish` | the instant, an interface, a publication id, a claim, its port, type, instance label and `TXT` |
| front → decoder | `Withdraw` | the instant, an interface and a publication id |
| front → decoder | `Retire` | the instant: withdraw everything, which the decoder answers with `Retired` |
| decoder → front | `Deadline` | the earliest instant any engine next needs time, or none |
| decoder → front | `Answer` | one edge in one question's answers, already typed |
| decoder → front | `Held` / `Replayed` | a replay's answers, then its end |
| decoder → front | `Transmit` | a datagram an engine built, its interface, the instant it was charged at, and its destination |
| decoder → front | `Linked` | the acknowledgement of one link edge |
| decoder → front | `Stopped` | the acknowledgement of one stop, after which nothing about the question follows |
| decoder → front | `Wsd` `Transmit` | a WS-Discovery datagram for an interface's groups and the instant it was charged at |
| decoder → front | `Wsd` `Fetch` | a fetch id, the interface, the target's address and port, the path and endpoint its URL and message named, and the name its URL gives its host, if it gives one |
| decoder → front | `Publication` | an interface, a publication id, the claim of the `Publish` it reports on, and whether it is live there under a label or was given up |
| decoder → front | `HostConflicted` | an interface whose host record, and every publication there, was given up, and the claim of the `Host` that last claimed or moved it |
| decoder → front | `HostNamed` | an interface, the claim of the `Host` that last claimed or moved its record, and the label the record stands under; said after every `Host` that leaves a record, and on every rename |
| decoder → front | `Retired` | every goodbye a retirement asked for has been sent |

The decoder acknowledges every link edge. The front believes an answer about a
link, and sends a datagram built for it, only once every edge it told the
decoder has been acknowledged, so nothing learned before a link's last edge
reaches a client after it. A link that goes down tells each request that held
something there one `Flush`, however many of its questions held answers on
it, and finding those requests needs no memory, so a flush is never lost to
an allocation.

Every `Host` and `Publish` carries a claim the front never reuses, and the
decoder's reports name the claim they follow from, so a report that crossed a
later frame — a give-up sent before a withdrawal or a new address set was
read, a conflict on an instance since asked for again — is known for what it
is: a stale claim is no lie and changes nothing, while one later than any
the front made for that link, or never made, condemns the decoder. A host
record given up takes with it every publication asked for under it or an
earlier claim, each told `Conflicted` and asked again under the next claim;
the record itself is claimed again only under a new one. A `HostNamed`
label must be the one asked for or one the engine's renaming leads to, and
every publication live there is told the label peers reach it at.

A decoder that receives anything before its configuration, a second
configuration, or a frame it cannot decode ends its session: the front never
sends one, so guessing would only hide a bug. So does a host record for an
interface it was never told of or a label that is no host label, and a
publication announced twice, or with no host record to name that was never
given up — one asked for on a record the decoder gave up before the front
heard is made nowhere.

## The front's rules

- **Only on-link senders are relayed.** The stack stamps every delivery with
  whether its sender is on the arrival interface's link. The front drops
  anything else unread, because reflected mDNS is an amplifier.
- **Relay admission is budgeted per sender, then shared.** A sender gets a
  burst of 64 at 32 per second; all senders together get 2048 at 1024 per
  second, across 32 tracked senders.
- **What it sends is bounded too.** A datagram goes to the group, within the
  interface's budget of a burst of 32 at 8 per second, or straight back to a
  peer the front relayed from on that interface within the last second, once
  per datagram relayed from it and at most four owed at once. It names its
  egress interface, so a message built from one link's state never leaves by
  another.
- **The decoder spends the group budget the front charges.** Each link's
  engine holds the budget as the front does — handed over with the link-up
  edge, so a replacement decoder inherits what its predecessor spent — and
  each datagram for the group names the instant it was charged at, which the
  front charges it at too. A query the budget cannot pay for stays due until
  it can, rather than being counted sent and dropped, and the decoder's
  scheduled sends leave the last four datagrams of the budget to an answer
  that defends a name this host owns. Since an honest decoder spends exactly
  as the front charges, a datagram past the budget, or charged at an instant
  the front has not reached, condemns it.
- **WS-Discovery has budgets of its own.** Its relay admission is a burst of
  16 at 4 per second per sender, 256 at 128 per second in all, across 32
  tracked senders, so neither protocol can crowd out the other; its sends go
  only to `239.255.255.250` and `ff02::c` on the interface's families, within
  a budget of 8 at 2 per second the decoder spends as the front charges it.
- **A fetch goes only where a sender is.** The front makes a fetch only to an
  address it relayed a WS-Discovery datagram from on that interface in the
  last two and a half minutes, over a stream connection pinned to that
  interface, with the request it builds itself — the decoder names only where,
  to whom, and a host name for the `Host` field, held to the URL host grammar
  before it is written — and at most eight in flight in all. A fetch it will
  not make is told back as failed; one past the two an engine may have in
  flight on a link, or reusing an id it has in flight, condemns the decoder. A
  response is taken whole only when the target closes the connection in order
  after the whole request was sent, within 16 KiB and five seconds; anything
  else is a failure and the connection is closed. Each link holds its fetches'
  outcomes in fixed slots until the decoder's queue takes them, so an outcome
  never waits on memory, and a link that goes down closes its fetches and owes
  nothing of them.
- **Back-pressure costs nothing per datagram.** The decoder's queue holds
  64 KiB. A datagram it has no room for is held, and the front stops draining
  its delivery port until the queue drains.
- **Time is paced by the front.** It ticks the decoder when the reported
  instant comes, never before the decoder has reported since the last tick, and
  never closer together than 10 ms. After every wake, the next wake it asks for
  is later than the instant it just acted on, so its loop parks and never
  spins.
- **Containment is total.** A decoder is reaped and logged, and everything
  learned from it dropped — every client holding an answer is told the answers
  are void — if it crashes, breaks the framing, ends its stream, or sends a
  frame no decoder sends. A replacement starts after the supervisor's paced
  delay (100 ms, doubling to 30 s), is keyed afresh, and is told the links and
  asked the questions again.
- **Without entropy, no decoder.** If the random source refuses the keys a
  decoder needs, the service logs why and exits.
- **A publication's report is held to what was asked.** A report on a
  publication never made, on one already given up on that interface, or of a
  lapse — only the front decides one — condemns the decoder, as does a
  `Retired` no retirement asked for, or a second. A host record given up on an
  interface the decoder holds none on condemns it too.
- **A replacement announces everything again.** A replaced decoder's
  publications lapse, and the replacement is told each interface's host record
  and publications afresh.

## The reactor

One wait-set holds the delivery port (registered only while the front takes
datagrams, and drained at most one mailbox's worth per wake), the port the
fetch connections' and watches' events arrive on, the decoder's two pipe ends,
the discovery endpoint, the thread's peer-exit feed, the `Network` and
`Configuration` notices, the process's signal intake, and room on any client
port a doorbell is owed to, with a timeout for the one instant the front must
next act by, a doorbell's memory retry and a retirement's limit among them. A port is watched only
while a doorbell is owed there for room, and the watches change only for a port
whose count crossed zero since the last turn. The doorbells owed at a port whose
watch is refused wait on the memory retry instead, and the watch is tried again
once one is owed there for room. A dead wait-set ends the service rather than
degrading into a poll.

## Audit records

The service owns the stable `tairix_log::EventId` range **`25_000` …
`25_999`**. A decoder's crash is `lib/sandbox`'s own `6000`, and a refused
decoder launch is its `6001`.

| Id | Name | Level | Meaning |
|---|---|---|---|
| `25_001` | `SERVICE_STARTED` | Info | The front holds its sockets; carries each protocol and address family's outcome — joined, or the step the stack refused and why. Multicast DNS is required; WS-Discovery is not. |
| `25_002` | `DECODER_STARTED` | Info | A decoder started and was keyed; carries its generation. |
| `25_003` | `SERVICE_UNAVAILABLE` | Error | The service cannot serve and is exiting; carries the reason, and each family's outcome when no socket could be opened. |
| `25_004` | `REQUEST_DENIED` | Warn | A client request was refused for want of authority; carries what was lacking, the caller's uid, and the type asked for. |
| `25_005` | `GRANTS_REFUSED` | Warn | The grant store could not be opened or read, or was refused whole, so no application may browse; carries the reason. |
| `25_006` | `DOORBELLS_LOST` | Warn | Doorbells client ports refused for good were given up on, their answers left for a collect; carries the running total, recorded each time it doubles. |
| `25_007` | `PUBLISHED` | Info | A publication was admitted — attested, granted and owned; carries the uid, the type and the port. |
| `25_008` | `PUBLICATION_WITHDRAWN` | Info | A publication was withdrawn, its goodbyes sent; carries the uid, the type, the port, and why. |
| `25_009` | `PUBLICATION_CONFLICTED` | Warn | A publication was given up on one interface to conflicting claims; carries the interface and the type. |
| `25_010` | `HOST_CONFLICTED` | Warn | This computer's host record was given up on one interface, and every publication there with it; carries the interface. |

## Tests

The front, the decoder, the channel, the question table, the sessions, and the
query planner are host-tested, the front over in-process workers — a recording
one, a doomed one, one that lies, and the real decoder end to end. They cover
relay admission, the held datagram, the tick floor, crash replacement under
fresh keys, condemnation, admission and refusal, grants, replays to late
joiners, link flaps in flight, bounded queues and the `Lost` notice, peer exit,
every transmit rule, one session holding hundreds of requests through the real
decoder, ids freed only by the decoder's word and never run out, a withheld or
unprompted acknowledgement condemning the decoder, a doorbell port the caller
does not own refused, owed doorbells and the edge-driven watches on their
ports, doorbells refused for the budget, for memory or for good, a flush told once per request, replays shared and budgeted, a third
copy of a request refused, copies of a record renewing it once a second, a
request that lost answers offered nothing more, the runs kept in step through
random churn, a query the budget cannot pay for waiting due, scheduled sends
stopping at the reserve, overspending and a replacement inheriting what was
spent, a client churning fresh names leaving another's first query unharmed,
per-account request bounds, id wrap that never names a live session or
request, and WS-Discovery's relay and send budgets, fetch admission, the
request a fetch sends and the response it returns, short sends, a slow,
oversized or reset fetch, a fetch past the engine's bound or reusing an id, the
longest fetch a decoder may ask for, a link going down mid-fetch, an answer of
another kind than its question asks, a computer announced, fetched and answered
end to end, and a QNAP NAS's captured answer, from an ephemeral port and naming
its host, fetched at its address under that name and answered. Publication is
tested end to end through the real decoder — announced and told live only on a
publishing interface, the three gates each refusing with no watch left open, a
released socket withdrawn and its request gone, a release with no room told
lost and the request kept, a stop and an owner's exit ending the watch, posture
moving a publication between live and lapsed, a retirement ending once the
goodbyes are sent — and against lying decoders: a report on a publication
never made, a host record taken and the publication asked again only under a
new claim, an instance given up and asked again only under a new one, an
unasked `Retired`, a retirement's limit, a replacement announcing everything
again, and a churning publisher held to its rate; a report on a claim since
asked for again, and a host record given up as it was withdrawn or as its
addresses moved, each condemning no decoder and leaving the newer claim to the
front; a host record moved and every live publication told its name, and a
name beyond any rename condemned; a publication announced only where its owner
serves every family the host record carries; a failed interface reading
withdrawing everything until a retry succeeds; an interface set `off`, or never
read, running no engine; a given-up record claimed again when the posture
returns to `publish`; a watch the stack had no room for refusing the
publication with the stack's own error; and two publications sharing one
socket's watch. What one interface announces is tested against the real
engine: the `PTR` only after the claim, a type listed once, renames
retargeting `SRV` and moving `PTR`, conflicts giving up an instance or the host
record and everything with it, each report naming its claim, every `Host`
answered with the name its record stands under, a publication on a record
given up made nowhere, and every refusal.

`fuzz_discoveryd` is enrolled in `cargo xtask fuzz`: both codecs canonical under
random frames and single-bit mutations, the decoder total over hostile and
well-formed datagrams with time running backwards, and the front against a
decoder saying anything at all while it holds its no-spin bound, configures each
decoder first and once, spaces its ticks, contains the decoder, relays to its
replacement, sends only to its protocols' groups, and opens a fetch only to a
WS-Discovery sender heard on that link. It also drives random calls from
several accounts and processes against a real decoder — foreign doorbell
ports, doorbells refused for room, the budget, memory or good, or vanishing,
segment answers, computers announcing
themselves and their metadata fetched, link edges, and the decoder killed and
replaced mid-sweep, publications made, stopped and released, interfaces'
postures and addresses and the host name moving — checking the front's tables
after every step, that a computer is named and a service told live, that the
front asks a decoder to announce an instance only under a host record it
holds on that interface and to withdraw only what it asked it to announce
there, and that nothing any client asked for, and no watch, is left once every
client has gone, after which a retirement ends.

The live vertical `tairix-test-discovery-qemu-aarch64` boots the production
aarch64 image with a host-side multicast DNS responder on the wire and runs
`dns-sd` browse, resolve, and host lookups through the whole path; the peer
requires that the guest asked the wire for every record they need, and the
script that the guest printed each of the peer's answers.
