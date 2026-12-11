# SHARING.md — Sharing this computer: the services list, the SMB server, and who reaches what

Binding under `AGENTS.md`. This plan owns what the machine offers *to* other
computers: the Settings **Sharing** services list, the SMB 3 file server
`smbd`, the NT hashes SMB sign-in needs, and the shares document saying which
folder whom. It consumes, and never contradicts:

- `plans/SMB.md` — the client, `smbfs`, and the `lib/smb` engine both roles
  share;
- `plans/SSH.md` §1.1 — the privilege-separation shape: a front that parses
  nothing, a capability-empty protocol worker, work done as the account;
- `plans/USERS.md`, `plans/CAPABILITY_USE.md` — accounts, grants, ceilings;
- `plans/NEW-SERVICEMANAGER.md` — enrolment, the one record of whether a
  service runs;
- `plans/NEW-DESKTOP-SETTINGS.md` — the panes and their authority map;
- `plans/ZEROCONF.md` — Z5 publication, which advertising needs;
- `plans/NETWORK.md` — listeners and the socket-memory share;
- `plans/FILELOCK.md`, `plans/OPENFILE.md` — the locks and open files SMB
  maps onto.

## Ledger

| id | What it is | Status |
|---|---|---|
| SH1 | The defects found scoping this: secret wipes the optimiser may drop (`lib/useradmin`, kernel `users`, `useradd`); `expect` in `lib/crypto`'s `ntlm` and `mac`; `login` verifying against one database copy for a whole round; `Users` laid out world-readable; Settings deriving a password record on its window's thread; `plans/SSH.md` giving `sshd` uid 19, which is `audiod`'s | done |
| SH2 | Services that ship off: `default=off` on an `enrolled` line, and an administrator's enable registering and starting a service the boot skipped | done |
| SH3 | A service's state for anyone to read: `SysinfoQueryId::SERVICE_STATE`, ungated, answering for one named service whether it is enabled and how it runs, and a counted `Services` notice when either moves | done |
| SH4 | The NT-hash store: `/System/Security/Ntlm`, kernel-held, written before `Users` and `Groups` in every commit that narrows it; SMB sign-in turned on and off per account through `users_admin`, refused unless the account is active and the root volume encrypted; a password set, a lock and a deletion returning an account to *waiting* or out | done |
| SH5 | Capture: `login` offers every verified password's NT hash to the kernel (`ntlm_capture`), which keeps it only for a waiting account and the password record it holds now; *Turn on now* through the elevation broker's `VerifyAccount` | done |
| SH6 | Verification: `ntlm_verify`, gated on the new `CAP_SMB_SERVE`, answering the account's identity, the session key and the target the client named; metered on each account with `login`'s cooldown | done |
| SH7 | The shares document: `SystemConfigFile::Sharing` and `lib/shareconfig` — each share's name, folder, and per-account, per-group and everyone-else access — written by settingsd through `configure`, read by everyone through `system_config_read` | done |
| SH8 | `lib/smb`'s server side: the role-neutral transport, the negotiate policy, the SPNEGO/NTLM acceptor, sessions and trees, the file operations, `LOCK`, directory queries with patterns, the information classes, the FSCTLs, compounding, credits, async and cancel, the `srvsvc` pipe; fuzzed | done |
| SH9 | `smbd`: the front (a thread per connection), a capability-empty protocol worker per connection, a file worker per session running as its account with no capability, an opener per tree connect delegating the share's folder to it; share modes and byte-range locks kept by the front; IPv4 and IPv6 on port 445 | done |
| SH10 | Settings: the Sharing category's **Sharing** (the services, a checkbox each), **File Sharing** (the shares, their access, SMB sign-in per account) and **Network Shares** (DS35's client content) panes, the service system task, and the folder chooser | done |
| SH11 | Advertising `_smb._tcp` on the local network: `smbd`'s announcer under the host label, on networks set to publish | done |
| SH12 | The verticals: the `lib/smb` client against `smbd` on the host, and `smbfs` mounting a share `smbd` serves, end to end on QEMU | done |
| SH13 | Leases and their breaks over the kernel lease facility; `CHANGE_NOTIFY` over `fs_watch` (`plans/LEASES.md`) | done |
| SH14 | The computer's name: `os.hostname` in the machine configuration, `tairix` by default, reported by the system identity; `smbd` and `discoveryd` follow it | done |
| SH15 | A *Computer name* row at the top of Settings' **Sharing** pane, writing `os.hostname` through `configure` | planned |

## 0. Decisions (binding)

**What is shared.** A *sharing service* answers other computers. The Sharing
pane lists every one the machine ships, each with a checkbox that enables or
disables it through the service manager; the enrolment record stays the one
on/off source. The list is built from the services, not hard-coded to SMB.

**Protocol.** Dialects 3.0, 3.0.2 and 3.1.1, never lower, and never below the
machine's `smb.dialect.floor`, which binds both roles. Every session is
**encrypted**: the server sets `SESSION_FLAG_ENCRYPT_DATA` and
`SHARE_FLAG_ENCRYPT_DATA`, and refuses any request after session setup that
does not arrive sealed. 3.1.1 binds negotiation with SHA-512 pre-auth
integrity; 3.0 and 3.0.2 answer `FSCTL_VALIDATE_NEGOTIATE_INFO`. SMB1 is
refused, the multi-protocol negotiate included.

**Sign-in.** NTLMv2 inside SPNEGO, nothing else. Guest, anonymous, NTLMv1, LM
and NTLM key exchange are refused. Kerberos is not offered: a standalone
machine holds no service key, and realm membership is not in this plan.

**Who may sign in** (the user's rulings).

- SMB sign-in is **opt-in per account**. An administrator turns it on, and
  only from then is the account's password kept, as its NT hash; turned off,
  the hash is erased in the same commit.
- It may be turned on **only where the root volume is encrypted**. An NT hash
  is unsalted MD4 and password-equivalent, far weaker at rest than a PBKDF2
  record, so an unencrypted disk never holds one. The refusal is stated.
- No administrator writes a hash. It is captured when the account's own
  password next reaches `login` — a sign-in, an unlock, an elevation — or at
  once when someone who knows it types it as the account is turned on, as
  macOS asks.
- The NT hash never leaves the kernel. `smbd` asks the kernel to verify a
  sign-in and is handed only that session's key, as Windows' LSA keeps NT
  hashes from its file server.

**What each account reaches.** An administrator adds folders, each with
*read & write*, *read only* or *no access* per account, per group, and for
everyone else (*no access* unless said). Every file operation is made *as the
signed-in account*, so each file's own permissions still apply: a share can
narrow what an account may do, never widen it.

**Where it listens.** All networks, IPv4 and IPv6, port 445.

**Not in this plan.** Multichannel, RDMA, QUIC and compression (stated
absences); durable handles (a reconnect reopens); serving DFS; printing; AFP
and NFS; Kerberos and realm membership.

## 1. Architecture

```text
 client ─TCP 445─▶ smbd front ◀── pipe pair ──▶ protocol worker (sandbox, per connection)
                     │  │
                     │  │ ntlm_verify
                     │  ▼
                     │ kernel ── NT-hash store
                     │
                     ├─ pipe pair, spawn as account ─▶ file worker (per session, no capability)
                     └─ pipe pair, spawn as account ─▶ opener (per tree connect) ─fd_grant─▶ file worker
```

- **The front** is `smbd`, under its own account. It owns the listeners and
  every socket, relays each connection's bytes to and from its protocol
  worker, answers the worker's typed requests, routes its typed file requests
  to the right session's file worker, chooses every challenge, salt and nonce
  seed, and spawns every other process. It parses nothing but its own typed
  frames. Each connection runs on a thread of its own, parked on a wait-set
  over its socket, its workers' pipes and exits and its inbox, so one greedy
  client cannot starve another and nothing polls. What connections share —
  every open's sharing and byte-range locks, the locks waiting, which sessions
  are signed in where, each source's failed sign-ins — is behind one lock never
  held across a call. It starts only its own program: `CAP_SPAWN_AS_USER`
  without `CAP_PROC_SPAWN` admits a spawn of the caller's own attested program
  and nothing else.
- **The protocol worker** runs the `lib/smb` server engine in a
  `SPAWN_FLAG_SANDBOX` process: framing, negotiate, the SPNEGO and NTLM
  messages, sealing and opening, request decoding, response encoding. Its
  world is the pipe pair to the front. It has no RNG: the front keys its
  generator and rekeys it when it asks, issues every sign-in's challenge, and
  tells it the time.
- **The file worker** is spawned by the front at a session's first tree
  connect *as the authenticated account*, so its resources are that account's
  and count against its limits. Before it reads a request it narrows its own
  capability set to nothing: every file operation it makes goes through a share
  folder delegated to it, authorised as the account by the kernel. It serves
  its session's operations in order and parses only the front's typed frames.
- **Share modes and byte-range locks** are Windows' (MS-FSA) and the front's:
  each open is admitted to its file's sharing before it changes anything, and a
  read or write a lock covers is refused before it reaches the file worker.
  They bind SMB clients; local programs' advisory locks stay their own
  (`plans/FILELOCK.md`: a granted descriptor is not a lock subject).
- **The opener** is spawned as the account at each tree connect, holding
  `CAP_FS_ACCESS` alone. It decides what to open from the shares document
  itself, by its own kernel-attested account and groups, opens the share's
  folder as the account — the folder's ancestors and its own permissions
  checked as for any open — and delegates it to the session's file worker with
  `fd_grant(…, GRANT_SUBTREE)`, a zero ceiling for a read-only share. A
  delegation dies with its grantor, so it waits until the front says the file
  worker holds the folder. A front asking for a share the document does not
  grant that account is refused. So no process that handles a client's
  request holds any filesystem authority but the share folders that client's
  account may reach.
- **File data passes through the front**, forwarded a frame at a time in
  64 KiB fragments, so each channel between two processes commits only a few
  fragments however large an operation. A shared region is committed whole when
  made, so a window per connection would hold memory every idle client never
  uses, against the small-machine floor.
- **A crashed worker** costs its connection or session, never the service; the
  front logs it and closes the connection.

## 2. Credentials (SH4–SH6)

### 2.1 The store

`/System/Security/Ntlm` lies beside `Users` and `Groups` on the root volume,
owner-only and owned by the system user, whose ceiling is empty; SH1 gives
`Users` the same record. The kernel's account engine reads it at root unlock
and holds it in a wipe-on-drop store of its own, never inside a database text
it hands to a reader.

The format is `tairix-ntlm-v1` (`lib/users`' `NtlmStore`): the header line,
then one line per account in ascending uid order, `uid:waiting` (on, no
password seen yet) or `uid:ready:<hex>` with the 16-byte NT hash. An account
with no line has SMB sign-in off. Only the kernel writes it, so the parser
admits exactly the spelling the serialiser writes. The kernel reads it at
unlock without ever failing the unlock: a store that cannot be read or parsed,
or one holding any account on a root that is not encrypted, is refused,
audited, and rewritten empty before account administration is published. Each
of the three files is written under the record `lib/users`' `SecurityFile`
defines for it, and a missing one is created with that record.

**Write order.** A commit that changes the store alone — turning sign-in on,
a capture — is one file. A commit that also changes the account database only
ever *narrows* the store (a password set, a lock, a deletion, sign-in off), so
the engine writes `Ntlm` first: every crash prefix leaves sign-in at most as
open as the account database it lies beside, never an old password's hash
beside a new password.

### 2.2 Turning it on and off

`users_admin` gains `SmbSignIn { username, on }` under `CAP_USER_ADMIN`,
audited with its caller. *On* writes `waiting`; it is refused
(`NotSupported`, worded as SMB sign-in needing an active account on an
encrypted system disk) unless the account is `active` and the root volume was
unlocked through the encryption layer. *Off* erases the line. `SetPassword`
and a lock return a `ready` line to `waiting`, and `DeleteUser` erases it, in
their own commits. The account listing reports each account's sign-in as
*off*, *waiting*, *ready* or *unavailable* (off, and refused if turned on),
never a hash. `usermod --smb-sign-in on|off` is its command, applied after
any lock change on the same line.

What `ntlm_verify` reads is the verifier: the store's accounts joined to
their identities and metered one by one, behind a lock no disk write is made
under, built before a commit and swapped in once it is durable, so a sign-in
never waits on a commit and a narrowed store binds at once.

### 2.3 Capture

`login` is the one process every password reaches. In the success branch of
its authenticator it derives the NT hash — `lib/crypto`'s wipe-on-drop
`NtHash`, encoding the password to UTF-16LE as it hashes, so no copy is made —
and calls `ntlm_capture(uid, record_digest, hash)`, gated on `CAP_USERS_READ`,
which only `login`'s ceiling carries. The kernel answers an account that is
not waiting from its verifier without taking the account lock, and keeps the
hash only while the line is `waiting`, the account `active`, and
`record_digest` the digest of the password record it holds *now*, so a
database copy read before a reset can never capture the old password. The
capture is audited by uid; a refused offer is logged by `login`.

*Turn on now*: the password of the account being turned on is sent in the
elevation broker's `VerifyAccount` request, which re-authenticates the named
account under the same per-account budget as a sign-in, runs nothing, and so
captures. No operation writes a hash an administrator chose, so no one signs
in over SMB as an account whose password was never typed.

### 2.4 Verification

`ntlm_verify` takes the account name and domain the client sent, the server
challenge, the client's `NTProofStr` and its NTLMv2 response blob. The kernel
lowercases the name (account names are lowercase), computes `NTOWFv2` from the
kept hash and the names as sent, checks the proof, and answers the account's
identity (uid, gid, supplementary groups), the session base key, and the
target name the blob's `MsvAvTargetName` carries, if any. Every failure —
unknown account, sign-in off or waiting, malformed blob, wrong proof — is one
refusal costing the same work.

- **Gate.** `CAP_SMB_SERVE`, held only by `smbd`'s account: it guards the
  whole class of NT-hash verification, has its holder and its enforcement
  point in the change that adds it, and no existing capability expresses it.
- **The challenge is the front's.** The front passes the challenge it issued
  on that connection, never one a worker supplies, so a captured exchange
  cannot be replayed through a compromised worker.
- **Relay.** The front refuses a sign-in whose target names a host other than
  this one: its names, and the address the connection reached. The target lies inside the proof's HMAC, so a victim coaxed into
  signing in to an attacker cannot be relayed here even through a compromised
  protocol worker; a client that names no target is accepted, its session
  still sealed under a key the relay never learns.
- **Metering.** The verification is an oracle over a password-equivalent, so
  the kernel meters failures on each account's entry with the cooldown
  `login`'s attempt budget applies — the one cooldown function moves to
  `lib/users` for both. While an account cools down the kernel answers *retry
  later* without verifying, and the front answers the client's sign-in as
  failed. The front also meters each source address, as `sshd`'s per-source
  penalties do, so one remote guesser is held back before it spends an
  account's budget.

## 3. Enablement (SH2–SH3)

- An `enrolled` line in init's configuration takes `default=off`: the service
  is known and enrollable but not in the image's enabled layer. `smbd` ships
  so.
- An administrator's enable of a service the boot skipped registers it through
  the ordinary admission path and starts it, whether it arrives as an
  enrolment request or in the administrator's layer read at unlock. The test
  pinning today's opposite behaviour is replaced.
- `SysinfoQueryId::SERVICE_STATE` answers, for one named service, whether it
  is enabled and how it runs. It is ungated: a service's state is not a
  secret — the port it opens says as much to the network — and it names no
  process and no principal, which is what keeps the full `SERVICE_STATUS` rows
  gated (`plans/NEW-SERVICEMANAGER.md` §3.8). PID 1 serves it to `sysinfod` on
  the introspection endpoint that plan fixes, and publishes a counted
  `Services` notice when a service's enablement or state moves, so the pane
  follows a change made with `servicectl`.
- Settings changes it through `SystemTask::Service`, which the desktop maps to
  an elevated `servicectl enable|disable -- <service>`, captured so a refusal
  is stated.

## 4. The shares document (SH7)

`SystemConfigFile::Sharing`: the administrator's document at
`/System/Settings/Sharing/shares.conf` over the image's default at
`/System/Defaults/Sharing/shares.conf`, which a shipped image does not author.
Its engine is `lib/shareconfig` (`docs/src/lib/shareconfig.md`), shaped as
`lib/netconfig` is:

```text
share.<id>.name           Family Photos
share.<id>.path           /Users/alice/Public
share.<id>.user.<uid>     rw | ro | none
share.<id>.group.<gid>    rw | ro | none
share.<id>.others         rw | ro | none
```

- A share is keyed by a short id, so its name, which may hold spaces, is a
  value. A name is 1–80 UTF-16 units, none a control character or one of
  `\ / : * ? " < > |`, never ending in `$`, which is the server's own
  (`IPC$`), and unique ignoring case under Unicode's simple uppercase mapping
  over UTF-16 units (`lib/unicode`), the comparison the server matches a tree
  connect's name by.
- A folder is absolute, beneath `/Users` or `/Storage`, never `/System`.
  Whether it exists is the tree connect's question, not the document's.
- A name or folder holding `%` or `#`, or beginning or ending in white space,
  is written with `%XX` escapes, each value having exactly one spelling.
- Access is by uid and gid, never by name, so a reused name inherits nothing.
  An account's access is its own entry if it has one; else the most
  permissive entry among its groups; else `others`; else *no access*.
- The document is bounded (16 KiB, `MAX_SHARES` 64) and refused whole on
  anything the engine does not understand.
- settingsd is its one writer, routing the `share.` namespace to it, through
  `configure` run elevated with the same `--expect` staging every machine
  document uses. Everyone reads it through `system_config_read`, whose first
  argument selects the document and which refuses `Network`.
- A share removed or narrowed takes effect at the next tree connect; an
  account whose access is withdrawn has its trees on that share disconnected,
  the front ending the session's file worker if it does not let them go.

## 5. The server (SH8–SH9)

### 5.1 The engine (`lib/smb`, SH8)

Reused as they stand: the field codec, the header and status codes, the
framing's prefix and message split, all of `crypt` (key derivation and
sealing take a `Role`), the negotiate, session, tree, ioctl and simple codecs,
the file codecs, the RPC PDUs, the AV-pair and MIC helpers.

Generalised: the client connection's transport becomes role-neutral —
framing, sealing, opening in place, session keys, and a compound builder that
composes responses too. The framer takes the caller's frame limit, small until
a session is authenticated. The NTLM CHALLENGE encoder, the NEGOTIATE and
AUTHENTICATE decoders, the SPNEGO negTokenInit decoder and the negTokenResp
encoder move from the test peer into production, bounded and allocating
fallibly. Decoders shaped around the client's own traffic accept any
conformant request and answer a typed *unsupported*.

New: the server state machine — negotiate policy, session table and per-session
pre-auth hash, tree table, sequence window and credit grants, async ids and
cancel, compounded chains — the `LOCK` codec, directory queries with search
patterns and every class a client asks, the information classes, the FSCTLs,
and the `srvsvc` pipe answering `NetrShareEnum` and `NetrShareGetInfo` with
the shares the session's account may reach. The engine asks its driver for
what only the system can do — a sign-in verified, a tree granted, a file
operation performed (`server::op`, SMB's own terms with paths beneath the
tree's folder) — and is answered without blocking anything else; on a
read-only tree it never asks for a change at all.

The acceptor's pieces — the challenge, the `AUTHENTICATE_MESSAGE` reader,
SPNEGO's acceptor tokens and hints — are production code the client's
scripted peer builds its messages through too, so the protocol is written
once. The peer stays the client's double for what this server deliberately
does not do (durable handles) and for scripted faults; the engine's own tests
run the client against it with a test system answering from memory. The
Windows captures in `vectors.rs` stay the independent oracle for both roles.

### 5.2 `smbd` (SH9)

`userland/net/smbd`, a service bundle under its own account (uid 26, group
`services`) that ships off. Its manifest requests `CAP_NET`,
`CAP_NET_BIND_PRIVILEGED`, `CAP_SANDBOX_SPAWN`, `CAP_SPAWN_AS_USER`,
`CAP_SMB_SERVE`, `CAP_LOG_EMIT` and, for the opener, `CAP_FS_ACCESS`; its
account's ceiling omits `CAP_FS_ACCESS`, so the front never holds it. One
`Run` serves every role, re-entered through `SPAWN_SELF`.

It reads the shares document and follows the `Configuration` notice. It binds
445 twice, IPv4 and IPv6. Its connections share its process's socket-memory
allowance (`plans/NETWORK.md`); a connection refused for want of it is told
why, and `net.sockets.mem` raises it. It names itself by the host name's
first label — the system identity's host name, the machine configuration's
`os.hostname` (SH14) — its NetBIOS name (hyphens kept, fifteen characters at
most), the label under `local`, and a fully qualified name as a target too;
and, under `local`, each label its announcement stands under where a conflict
moved this computer's name, as discovery reports it. The names follow the
host name and the announcement; each connection takes them as accepted.

**Advertising (SH11).** Once both listeners are up — discovery admits a
publication only for a port its publisher already serves — a thread of the
front publishes `_smb._tcp` on 445 under the host label through
`discoveryd` (`plans/ZEROCONF.md` Z5), which announces it only on networks
set to `publish`. The image grants `smbd` the reserved type. The announcer
(`announce.rs`, host-tested over a fake service) publishes again when a
`Services` notice finds its session gone, when the session's news was lost,
or when the host name moves; retries a publication refused for the rate after
the rate's period and one that failed for want of something after a wait
doubling from a second to 64; gives up only on an outright refusal; and stops
once its listener closes. Each interface it goes live or is given up on is an
audit event.

**The computer's name (SH14, SH15).** `os.hostname` is one more machine
setting (`lib/sysconfig`), a host name per RFC 1123, `tairix` by default; the
kernel's system identity reports it, read from the machine configuration as it
stands, beside the machine id minted at `/System/Security/MachineId`. The
installer, when it is built, sets it from the name it asks for. SH15 adds a
free-text *Computer name* row to the **Sharing** pane; the pane's machine rows
are choice rows today, so it needs the shell to stage a typed value through
`configure` as it stages a choice.

### 5.3 Confinement

Every path a client names is resolved by the file worker beneath the tree's
delegated folder. The kernel refuses an absolute path, a `..` at the folder
and an absolute link, authorises each operation as the account, and refuses
every change beneath a zero-ceiling folder; a relative link leading out of the
share is refused at its floor. The file worker holds no other authority, so
neither a crafted name nor a fault in its own request handling reaches
anything outside the account's shares or anything the account may not reach.

## 6. Settings (SH10)

The Sharing category discloses three panes:

| Pane | Posture | Holds |
|---|---|---|
| **Sharing** | immediate | SERVICES: one row per sharing service — a checkbox, its state (*On*, *Off*, *Starting*, *Stopped by an error*) — and *Options…* opening its own pane |
| **File Sharing** | staged | One plate per share — its folder; a *Read & Write* / *Read Only* / *No Access* row per account and group; *Everyone else*; *Add account or group…*; *Remove share* — then *Add folder…*. A SIGN-IN plate: per account, *Allow SMB sign-in* and its state (*off*, *waiting for the account's next sign-in*, *ready*), with the password field that turns it on now; refused on an unencrypted disk, with the reason. *Reach this computer at* `smb://<name>` |
| **Network Shares** | staged | DS35's client content: the shares the reader is connected to and the machine's SMB floor |

- **The services are PID 1's.** The list is every service whose `enrolled`
  line says `class=sharing`, answered with each one's standing by the
  ungated `SERVICE_CLASS` query (names and standing only, as
  `SERVICE_STATE`) and read again on the `Services` notice. A service
  Settings has a pane for is shown by that pane's name and offers
  *Options…*; any other is listed by its service name with its checkbox
  alone.
- **A checkbox is the decision.** Clicking it runs the service task at once,
  behind the authorisation prompt: `servicectl enable|disable -- <service>`,
  captured. A refusal is stated in the tool's own words and the box returns
  to what the service's standing says; a declined prompt changes nothing.
- **One tool per Apply on File Sharing:** the shares (`configure`, an
  `--expect` per key, so a document another writer moved is refused rather
  than overwritten) or one account's sign-in (`usermod --smb-sign-in`), never
  both, as the Users pane applies one account at a time; a mix is refused
  with the reason. A password typed for an account being turned on is offered
  to the broker's `VerifyAccount` once `usermod` has landed — no second
  prompt, since the broker only verifies the account's own password — and a
  refusal of it is stated.
- **Elevated captures take the tool's standard error with its output**, so
  a refusal reaches the pane in the tool's own words.
- *Add folder…* opens the trusted picker in its folder-path purpose
  (`PickPurpose::FolderPath`), which answers the chosen folder's path and
  nothing else — no descriptor, no authority (`PathPicked`, then a one-shot
  `TakePickedPath`); the share is then whatever the shares document's own
  rules admit.
- A run is adopted exactly as it was asked: the shell keeps what the run in
  flight carries, so an edit staged meanwhile stays staged, and a typed
  password is held in a buffer that erases itself until the broker answers or
  the run does not go in.
- A reader whose own account may not make a change still stages it: the
  system's authorisation sheet offers the accounts that may, and says so when
  none may, so no pane second-guesses it.

## 7. Scale and fairness

The floor is many clients on a small machine, not one laptop.

- **Bounded before incurred.** Unauthenticated connections are bounded with
  random early drop; a connection must finish session setup within a grace
  time; sessions per connection, trees per session, opens per tree, pending
  async requests and the credits granted are each a fixed, fail-closed bound.
- **Aggregate cost scales with the machine** through the socket-memory share
  and the limits `smbd` inherits; a file worker's and an opener's resources
  are their account's, under its own limits.
- **A channel's queues** hold a few 64 KiB fragments each way, committed when
  the channel is made, so an idle connection costs little.
- Nothing polls. Each connection's thread parks on its wait-set, a worker
  blocks on its pipe, a file worker on its control pipe.

## 8. Tests (SH12)

The server is tested against the `lib/smb` client on the host — every
command, every refusal, the sealing rule, the metering, the relay check — and
fuzzed with hostile client bytes. The kernel's verification and capture are
tested against the NTLMv2 vectors the client already proves. A QEMU vertical
enables `smbd` on an encrypted root, shares a folder, turns sign-in on for a
test account and captures its password at its next login, and mounts two
shares with `smbfs` over the loopback interface: a write and a read through
the share, a read-only share refusing a write, and a file the account may not
read refused though the share allows it (`tests/integration/smbd_qemu_aarch64`).
An account with *no access* and a password change ending SMB sign-in until the
next capture are the host tests' (`smbd`'s opener, the kernel's account
engine).
