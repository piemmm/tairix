# `tairix-smb` — the SMB 3 protocol engine

`lib/smb` speaks SMB 3 (MS-SMB2) in both roles: for the `smbfs` service as a
client, and for `smbd` as a server. It holds the message codec, negotiation,
key derivation, signing, the encryption transform, the connection core,
SPNEGO and NTLMv2 authentication, the client that holds one principal's
session and trees, what is done with files on a tree, the listing of a
server's shares over DCE/RPC, and the server engine that answers a client. It
is pure — no socket, clock or random source — so the code the tests and the
fuzzer drive is the code the capability-empty sandbox workers run: a worker
hands it the bytes the front read and the random bytes a session needs, and
writes back what it returns. `plans/KERBEROS.md` K4 adds the Kerberos
mechanism beside NTLM.

## The protocol floor

Only dialects 3.0, 3.0.2 and 3.1.1 are offered, and a response choosing
anything else is refused with `Refusal::Dialect`. Every session is encrypted:
a 3.1.1 server must choose a cipher from AES-256-GCM, AES-128-GCM,
AES-256-CCM and AES-128-CCM and SHA-512 pre-auth integrity, and a 3.0 or 3.0.2
server must advertise the encryption capability; either failing is a
`Refusal` naming what fell short. 3.1.1 binds the keys to every byte of the
negotiation and authentication through the pre-auth integrity hash; 3.0 and
3.0.2 send `FSCTL_VALIDATE_NEGOTIATE_INFO`, and an answer disagreeing with the
negotiation is `Refusal::Downgrade`.

## Keys, nonces and the transform

`SessionKeys::derive` takes the authentication's session key, the negotiated
dialect, cipher and signing algorithm, the pre-auth hash, the role, and
twelve bytes of fresh randomness. It derives the four keys (signing, each
direction's cipher key, the application key) with the SP 800-108 counter KDF
under the dialect's labels — 3.1.1 over the pre-auth hash, AES-256 keyed from
the whole session key — and wipes them on drop.

Each direction seals under its own nonce sequence. The transform header's
nonce field holds a 64-bit counter, starting at a random value, then four
random bytes (three under CCM's eleven-byte nonce), then zeros. The counter
never repeats within the sequence, the random bytes keep two sequences apart
should one key ever be derived twice, and a sequence that would come back to
its start refuses to seal again rather than reuse a nonce. A connection
installs a session's keys once, so no sequence restarts under the same key.

`seal` encrypts the message or compound in place behind the 52-byte transform
header it writes, binding the header from the nonce on as associated data;
`open` checks the tag and decrypts in place. Signing — AES-CMAC for 3.0 and
3.0.2 and for 3.1.1 by default, AES-GMAC where 3.1.1 negotiated it — is what
the final `SESSION_SETUP` response is checked with: under NTLM, the only proof
that the server knew the password.

## The connection

`Connection` frames requests on Direct TCP (a zero byte and a 24-bit length),
spends and accounts credits, assigns message ids, and matches every response
to its request:

- Once a session holds keys, everything sent on it is sealed, and a response
  to a sealed request is accepted only sealed under that session's keys and
  naming that session in its header.
- An interim `STATUS_PENDING` response, at most one per request, moves the
  request to the async id it names; the final response must carry the same
  id, and `cancel` addresses it.
- An unsolicited oplock or lease break — message id `u64::MAX` — is delivered
  even unsealed: honouring a forged break costs a client its cache, while
  ignoring a genuine one would serve stale data.
- Credits are capped at `MAX_CREDITS` (8192) whatever a server grants.

Anything malformed, unmatched, or failing its integrity check ends the
connection, and every later call answers that first failure. So does a
response that leaves the client no credit with nothing outstanding: no later
response could grant one, so the connection could never send again.

## Authentication

A session authenticates inside SPNEGO (RFC 4178), which the client uses to
offer exactly one mechanism, so there is no choice for an attacker to steer:
a mechanism that fails is never traded for another. The server's `NEGOTIATE`
hints are read first, and a client holding only NTLM refuses a server that
does not offer it (`Refusal::Mechanism`) before sending anything; empty hints
leave the choice to the client.

NTLMv2 (`ntlm`) is spoken with extended session security and without key
exchange — with NTLMv2 an exchanged key adds RC4 and no security, since it is
recoverable from the same NT hash. A challenge that withholds extended
session security, target information, signing or 128-bit keys is
`Refusal::Ntlm`. The response echoes the server's target information,
announces the MIC, binds no channel, and names the service the client means
to reach, `cifs/<host>`, so it cannot be relayed to another; the MIC covers
all three messages. The user name is upper-cased as Windows and Samba do it,
one UTF-16 unit for one under Unicode's simple mapping. An empty user is an
anonymous logon and refused. The password-derived key is wiped the moment the
response is made.

## The client

`Client` is one principal's connection to one server — connections are shared
per principal and endpoint, so no worker holds two principals' keys. It
queues the `NEGOTIATE` on creation; then bytes the socket read go in, bytes to
write come out, and what happened arrives as `Event`s.

- **Negotiation.** The accepted negotiation is `Client::negotiated`. On 3.1.1
  the pre-auth integrity hash covers the request and response.
- **Session setup.** `authenticate` sends the first leg; the server's answer
  is chained into the session's pre-auth hash, the mechanism's answer and its
  mechListMIC go back, and the final response is checked: a guest or
  anonymous session is `Refusal::Guest`, and the keys are derived — on 3.1.1
  from the hash over every message but the last — and installed only once the
  final response's signature verifies under them. Under NTLM that signature
  is the only proof the server knew the password. The server's mechListMIC is
  verified whenever it sends one. After a dropped connection the new session
  names the old one on every leg (`PreviousSessionId`), so the server lets it
  go and keeps its durable opens for this one.
- **Refusals and failures.** A server status refusing the authentication —
  a wrong password, a disabled account — is `Event::Rejected`, and another
  attempt may follow on the same connection. Everything else wrong ends it.
- **Validation.** On 3.0 and 3.0.2 the first tree to connect carries
  `FSCTL_VALIDATE_NEGOTIATE_INFO`, sealed, and every tree is held until it
  passes. An answer disagreeing with the negotiation is
  `Refusal::Downgrade`; an error answer is `Refusal::Validation` — a server
  that cannot confirm the negotiation is not trusted to have received it
  untampered. A validation owed when no credit is free goes once one frees.
- **Trees.** `connect_tree` builds `\\<server>\<share>` from the name dialled,
  taking a share name only as `netshare-v1` does
  (`tairix_abi::netshare_ipc::is_share_name`) — one to 80 characters, none a
  separator or a control character — and a refused share is
  `Event::TreeRefused`. A session holds at most 64 trees, past the 32 mounts
  a principal may hold.
- **Requests.** `send` puts requests on a handed-out tree, sealed and
  compounded, filling in the session and tree; each answer is an
  `Event::Response`. The client's own commands — negotiate, session setup,
  tree connect and disconnect, logoff, cancel — are refused there.
- **Expiry and renewal.** A response saying the session expired is reported
  once as `Event::Expired`; `reauthenticate` runs a fresh exchange under the
  session's existing keys, which are never derived again, so no nonce
  sequence restarts.
- **Logoff** waits for nothing to be outstanding, and drops the session's
  keys with its answer. A failure drops them at once.

The data path copies as little as it can. A request is encoded once, its
body written by a callback straight into the frame it is sent in, and sealed
there. A received frame that ends the bytes buffered is handed over in the
buffer it arrived in — the framer reserves a frame's full length once its
prefix arrives, so a large read is never regrown — opened in place, and
delivered as a `Message` over that same buffer. Only a compound's messages,
or a frame followed by more bytes, cost a copy, and then of the shorter part.

## Files

`file` builds the requests a client makes on a tree and reads their answers,
each decoder total and bounded.

- **Names and paths** cross only when TAIRiX and SMB can both carry them: a
  name is a TAIRiX path component — at most 255 bytes, no `/` or NUL, never
  `.` or `..` — holding none of the characters an SMB filename may not
  (`" \ / : | < > * ?` and the controls), and a path is such names a single
  `\` apart, at most 32,760 UTF-16 units. So a stranger's listing cannot
  smuggle a separator, a stream name or a wildcard into a path, and no name
  opens a different object than the one it spells. Names that do not
  round-trip through UTF-16 are refused, never replaced.
- **Times** are `Time64` both ways, exactly: a FILETIME is always one
  `Time64`, and a `Time64` is written only when it sits on FILETIME's 100
  nanoseconds after 1601 — rounding would make a copied time disagree with
  its source. FILETIME zero means "leave it unchanged" in a set, so the epoch
  itself cannot be set.
- **Create** asks with a version 2 lease, a version 2 durable handle or its
  reconnection, the maximal access and the on-disk id. A context list is read
  whole: at most 16 contexts, each inside the list, eight-byte aligned and
  named once; one never asked for is passed over. A granted lease and the
  lease oplock come together or not at all.
- **Read and write** move at most 1 MiB, charged one credit per 64 KiB. A
  read's data is borrowed from the response it arrived in and must lie past
  the response's fixed part; a write's is written straight into its frame.
- **Listings** read `FileIdBothDirectoryInformation` in place, at most
  256 KiB a response. Each entry is checked as it is reached; its name is
  decoded only when asked for, so a name neither side carries costs that
  entry, never the listing. The dot entries are recognised and never named.
- **Information** classes — basic, standard, internal, network-open,
  end-of-file, disposition, rename, and the volume's size, attributes and
  label — are read at exactly their length where it is fixed, and a rename's
  path, a filesystem's name and a volume's label within their bounds.
- **Change notification** waits under an interim response; its records walk
  in place, a path neither side carries costing its record. A response
  carrying no records with `STATUS_NOTIFY_ENUM_DIR` means more changed than
  the server could say, and `STATUS_NOTIFY_CLEANUP` that the watched open
  was closed.
- **Leases.** A break arrives unsolicited and may arrive unsigned (MS-SMB2
  §5.1): it can only take caching away, so it is acted on without being
  trusted for more. Its acknowledgment goes out through `send` like any
  request.
- **Durable handles.** An open made durable outlives its connection for the
  timeout the server granted. A new connection negotiating with the same
  client GUID, its session naming the old one, reclaims it with a create
  carrying the reconnect context and the same lease key. The id it answers
  with — the persistent half unchanged, the volatile half the server may
  renew — is what the open is known by from then on.

## Share enumeration

`rpc` speaks connection-oriented DCE/RPC (C706) over a named pipe, and the
one call this client makes: `srvsvc`'s `NetrShareEnum` at level 1 (MS-SRVS),
for every share's name, type and remark, of which it keeps the disk shares.
`ShareListing` is the whole
exchange as a sequence of requests on the `IPC$` tree — open `srvsvc`, write
the bind and read its acknowledgment, send the call with
`FSCTL_PIPE_TRANSCEIVE`, read whatever fragments follow, close — and checks
each answer before naming the next request:

- The bind offers one context, `srvsvc` 3.0 under NDR 2.0, with 4280-byte
  fragments both ways; its acknowledgment must accept exactly that, for this
  call, with room for the request. A refusal is `SmbError::Rpc` with its
  reason.
- Every PDU must be version 5.0 in little-endian NDR, carry no
  authentication — the SMB session already seals every byte — and be no
  larger than the fragments this client said it receives. A pipe read that
  ends short of a PDU (`STATUS_BUFFER_OVERFLOW`) is read on.
- The answer must come under the call's id and context, opened by one first
  fragment and closed by a last; a fault is `SmbError::Rpc` with its status,
  and so is a call that failed. The answer is at most 256 KiB in all, and
  each share's fixed part is read in place beside the strings it points to,
  so a count the answer cannot hold is refused before anything is reserved
  for it.
- Only disk shares are kept, the special ones (`C$`, `ADMIN$`) only when
  asked for, and of those the first 256 — what a `netshare-v1` listing
  carries. A special share not asked for, a share whose name no tree connect
  could take, and a share past the first 256 are each left out and counted,
  so a surface can say some were not shown. A remark is display text: a unit
  that does not decode is U+FFFD and costs it nothing, and a remark past
  1024 bytes is cut at its last character within them.
- A listing that fails after opening the pipe still closes it.

Both names and remarks are a stranger's text, for `lib/visible`'s policy to
show.

## The server

`server::Server` is one client connection, server side (`plans/SHARING.md`
§5.1). It asks for what only the system can do as a `server::Request` and is
answered with a `server::Answer`; nothing waits — a request suspends only the
compound that made it.

- **Negotiation.** The highest of 3.0, 3.0.2 and 3.1.1 that the client offers
  at or above the configured floor; on 3.1.1 one SHA-512 pre-auth context is
  required, a cipher is chosen in GCM-then-CCM, 256-then-128 order and AES-GMAC
  is preferred for signing; on 3.0 and 3.0.2 the client must announce
  encryption. A client that cannot seal is refused, and an SMB1 frame — the
  multi-protocol negotiate included — ends the connection.
- **Sign-in.** NTLMv2 inside SPNEGO, or raw NTLMSSP. The acceptor
  (`ntlm::acceptor`) reads the `NEGOTIATE_MESSAGE` (`Negotiate::read`), asks
  the driver for the challenge (`Request::Challenge`) — the program verifying
  sign-ins chooses it, so a sign-in is only ever verified against a challenge
  it issued — answers with a standalone server's challenge, and reads the
  `AUTHENTICATE_MESSAGE` into a `server::SignIn`, which the driver has the
  kernel verify (`Request::Verify`, naming the session; `ntlm_verify`);
  the engine then checks the MIC, the mechListMIC, and that a named service
  (`MsvAvTargetName`) is `cifs/` one of this server's names — a response bound
  to another server is a relayed one. Key exchange, LM and NTLMv1 responses,
  guest and anonymous sign-ins, and a response with no MIC are refused. A
  client listing NTLMSSP after another mechanism is told NTLMSSP and its first
  token awaited. A second leg arriving while one is answered is refused
  (`STATUS_REQUEST_NOT_ACCEPTED`) rather than restarting the sign-in. Failed
  sign-ins end the connection past the configured count, and a client that has
  not signed in within the grace time is dropped. `server::binds_this_server`
  is the one check of a bound service against a server's names.
- **Sessions.** The session key derives the SMB keys over the session's own
  pre-auth hash; the final response is signed, and every message after it must
  arrive sealed under the session's keys — one that does not ends the
  connection. A renewal must prove the same account and keeps the keys. A
  session naming one it replaces is reported (`Request::Replaces`) for the
  front to end wherever it is, which `Server::expire` does on the connection
  holding it.
- **Credits.** Message ids are used once each within the window the server
  grants (`server::MAX_CREDITS`), which also refuses a replayed frame; a
  multi-credit request is charged by its payload, and an asynchronous request's
  credits are granted with its interim response.
- **Compounds.** A related request inherits its predecessor's session, tree
  and open — a create's open by its all-ones `FileId` — and fails with its
  predecessor's status; responses are compounded in turn, each eight-byte
  aligned from the compound's start.
- **Trees.** `IPC$` is the engine's own; a disk share is the front's to grant
  (`Request::Connect`), read-only or read-write, and the administrative `$`
  shares never exist. On a read-only tree no right to change anything is ever
  granted or asked of the file program — an open-or-create is asked as an open,
  and its missing object refused as the creation it would have been. A tree the
  front withdraws (`Server::revoke`) answers as deleted from then on.
- **Files.** Each command is decoded, checked against its open's granted
  rights and the tree, and asked of the session's file program as a
  `server::op::FileOp` in SMB's own terms, with paths always `SharePath`s
  beneath the tree's folder; the program's `FileAnswer` is encoded as the
  response. Generic rights are mapped and the rights no client is given
  (`WRITE_DAC`, `WRITE_OWNER`, `ACCESS_SYSTEM_SECURITY`) refused. Listings are
  sized to the client's buffer with `ListClass::entry_len` in six classes and
  matched by `file::pattern` (`*`, `?` and the DOS wildcards, ignoring case);
  the information classes and a security descriptor (owner and group as Unix
  SIDs, a DACL from the permission bits) are made from the object's metadata;
  a byte range reaching past any file's end, or an end-of-file or allocation
  set past it, is refused. A lone lock that may wait is answered pending and
  completes, or is cancelled, later; so is any request the file program
  reports will be a while (`Server::going_async`), where nothing after it in
  its frame waits on it. At most `Limits::async_requests` (512) wait so at
  once; past it a request waits unannounced.
- **Leases and change notification.** `LEASING` is offered, never directory
  leasing. A create naming a lease (v1 or v2, only with a lease oplock level)
  asks it of the file program as a `LeaseAsk` and answers whatever the program
  granted, in the version it was asked in; `Server::lease_break` tells a
  session's client of a break, unsolicited, under no session or message and
  sealed under that session's keys, and drops one for a session already gone.
  An acknowledgement is asked as `FileOp::LeaseAck`; an oplock's is refused,
  as no oplock is granted. `CHANGE_NOTIFY` on a folder open with list access
  goes pending at once and is answered with the program's changes, or
  `STATUS_NOTIFY_ENUM_DIR` when they do not fit the client's buffer.
  `server::leases::Leases` is the protocol's lease bookkeeping a program
  keeps: each key's file, state, epoch and break, acknowledgements held to
  what was told, and a break unacknowledged by its deadline dropping the lease
  to nothing.
- **FSCTLs.** Validate-negotiate, which ends the connection on any
  disagreement; `IPC$`'s transceive; sparse files, zeroing and allocated
  ranges; and server-side copy by resume key, within 256 chunks of 1 MiB and
  16 MiB in all. DFS referrals answer that no DFS is served, a reparse query
  that there is no reparse point, and any other control that it is no request
  the device takes.
- **Sharing and locks.** `server::streams::StreamTable` is what every open of
  one file shares across every session that holds one, with Windows' semantics
  as MS-FSA states them: the sharing check an open is admitted under, the
  byte-range locks (an exclusive lock overlaps nothing, even its owner's; a
  shared one holds back exclusive intent, its owner's too; a zero-length range
  overlaps only strictly inside), the I/O conflict checks, exact-match unlock
  preferring the exclusive lock, waiting requests granted in the order they
  queued, and a file's pending deletion. Files are keyed by the holder's
  identity under a keyed hash; locks per open are bounded. `smbd`'s front and
  the engine's test system both keep it.
- **The driver wire.** `server::wire` encodes every request, answer, file
  operation and configuration for a driver that runs the engine in one process
  and answers it from others; each decoder takes hostile bytes, re-parses every
  path, and refuses a value whole; the encoding is canonical.
- **`srvsvc`.** `NetrShareEnum` lists the disk shares the session's account
  may reach, as the front stated them, and `IPC$`; `NetrShareGetInfo` answers
  levels 0, 1, 501 and 1005, refuses the administrator's levels, and names
  `ERROR_INVALID_LEVEL` for any other.

## Bounds

A frame is at most 8 MiB and a compound 32 messages; negotiate contexts and
their ids, tree paths, IOCTL outputs and error data carry their own caps, as
do NTLM's target information (4 KiB) and names (512 bytes of UTF-16) and the
mechanisms a server's hints may list (16). On a tree, a read or write moves
at most 1 MiB, a listing response 256 KiB, an information class 4 KiB, a
change response 64 KiB, a create 16 contexts; a name is at most 255 bytes and
a path 32,760 units. A share listing reads fragments of at most 4280 bytes
and an answer of at most 256 KiB, and keeps 256 shares. These are security
bounds on a
stranger's bytes, not capacities. Nothing a server sends is allocated for
infallibly: exhaustion is `SmbError::OutOfMemory`.

A server takes frames of at most 16 KiB before sign-in and of the largest
read or write negotiated and 64 KiB more after it; it grants at most 512
credits, and by default holds 16 sessions a connection, 64 trees and 4096
opens a session, three failed sign-ins and 30 seconds to sign in
(`server::Limits`). A `LOCK` carries at most 64 ranges, a pipe holds 256
messages unread, and a query is answered in at most 64 KiB.

## Tests

The unit tests are held to Microsoft's published traffic between Windows
clients and servers — an SMB 3.0 AES-128-CCM session and SMB 3.1.1 sessions
under AES-128-GCM and AES-128-CCM: the four keys of each, the 3.1.1 pre-auth
hash after every negotiation and authentication message, every sealed request
and response opened in both directions, the signed final `SESSION_SETUP`
responses verified, and Windows' negotiation and authentication messages
decoded and re-encoded byte for byte. The connection accepts a Windows
server's sealed answer end to end. NTLMv2 is held to MS-NLMP §4.2.4's worked
example and to the MIC Windows computed over its own exchange; SPNEGO to the
tokens Windows framed; and both, through the client, to a QNAP NAS's Samba
captured on a LAN. The `WRITE` and `READ` each Windows session sealed decode
and re-encode byte for byte, and the `srvsvc` bind is the one every Windows
and Samba client sends.

The client runs against a scripted server (the `test-support` feature's
`peer`) that checks what a real one would — the NTLMv2 proof, the MIC, the
service name, the mechListMIC, and through the keys it derives the pre-auth
hash — under every dialect and cipher, and with each misbehaviour it can be
asked for: a guest session, an unsigned or forged final response, a forged
mechListMIC, another mechanism, a weakened challenge, a downgraded or refused
validation, an expiring session, starved credits. Its disk share is held in
memory and outlives a connection, so file traffic runs end to end: every
create disposition, data at the 1 MiB bound, a listing a page at a time,
information set and read back exactly, deletion with the last open, a watch
reporting a rename and ending cancelled or with its open, a conflicting open
held until the lease it breaks is acknowledged, a related compound, and a
durable open reclaimed over a new connection. Its `IPC$` serves `srvsvc`,
answering a listing in as many fragments as it takes, or refusing the bind,
denying the call, or naming a share no tree connect could take.

The server runs against the client itself (`server_tests.rs`), answered by a
test system that verifies as the kernel does, decides shares as the front
does, and serves files from memory as a session's file program does: sign-in
and sealing on 3.1.1, a wrong password refused until the connection ends, a
response bound to another server refused as relayed, files written and read
back, a read-only share refusing every change, the share listing, listings by
pattern, a related compound inheriting its create's open, a waiting lock
granted and cancelled, a tree withdrawn, logoff, a security descriptor too
large for its buffer, sizes past any file's end refused and a file past the
test system's room answered as a full disk, the sign-in grace, an SMB1 frame,
a replayed message, and an unsealed request after sign-in.

`tests/fuzz_server.rs` feeds the server noise before and after sign-in, sends
drawn requests on a signed-in session — the test system panicking if one ever
asks a read-only tree for a change — and requires that a sealed frame with
any byte changed is refused with nothing answered or asked.

`tests/fuzz_smb.rs` feeds noise, mutated messages and splices to every
decoder — session, tree, file, listing, information-class, change, lease and
DCE/RPC — holds every accepted message to re-encode stably, walks every
listing and change response to its end, splits frame streams at random, and
requires that a sealed frame with any byte changed is never accepted. A
share listing given a server's answers with one changed always ends, and
closes the pipe it opened. Against the scripted server with one of its frames changed,
the client never establishes a session whose final response was changed, nor
on 3.1.1 one whose negotiation or setup was, and on 3.0 and 3.0.2 never hands
out a tree after a changed dialect, capability, GUID or security mode.
