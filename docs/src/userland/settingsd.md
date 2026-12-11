# Machine-settings service (`settingsd`)

`settingsd` is the one writer of the machine's settings documents: the
machine configuration, `system.conf` (`lib/sysconfig`), the per-interface
network configuration, `network.conf` (`lib/netconfig`), and the folders this
computer shares over SMB, `shares.conf` (`lib/shareconfig`). Its crate is
`userland/system/settingsd`; the installed binary is
`/System/Services/settingsd.app/Run`, started by PID 1 on the boot floor and
restarted on failure.

## Two layers per document

| Layer | Machine configuration | Network configuration | Shares | Who writes it |
|---|---|---|---|---|
| The image's default | `/System/Defaults/Configuration/system.conf` | `/System/Defaults/Network/network.conf` | `/System/Defaults/Sharing/shares.conf` | the image builder, read-only |
| The administrator's | `/System/Settings/Configuration/system.conf` | `/System/Settings/Network/network.conf` | `/System/Settings/Sharing/shares.conf` | `settingsd` alone |

A reader takes a document from the first layer that exists
(`SystemConfigFile::read_effective`): the administrator's replaces the
image's whole. A layer that exists but cannot be read is the answer, never a
reason to read the next, so no reader acts on the image's settings while the
administrator's stand. Before the root is mounted only the image's layer can
be reached, which the device manager reads over the pre-unlock store
endpoint.

`settingsd`'s account owns the directories of the administrator's layer:
`Configuration` and `Sharing` are `0755`, so every account reads the machine
configuration and which folders are shared with whom, and `Network` is
`0750` for the services group alone, because the network configuration names
the machine's hardware and its addresses. The image's `Defaults` directories
have the same reach. Those directories are the whole of the service's
authority over the filesystem. Each document's size is bounded by
`SystemConfigFile::max_len`, which its engine's parser takes as its own.

## The protocol (`settings-v1`)

`lib/abi/src/settings_ipc.rs`, on the reserved rendezvous
`SETTINGS_ENDPOINT`. Two requests:

- **Read** a document: answered with the document as it stands. This is how
  an administrator reads the network configuration.
- **Set** settings in a document, by the names its registry spells: answered
  with the document as the change left it, so a caller adopts what was
  written rather than what it asked for. The empty value clears a network or
  share setting, which has no default to return to. A setting may carry the
  value the document must hold for it first (`Setting::expected`, an unset
  network setting expected as the empty value): a change made against a
  reading is refused whole, `Errno::Stale`, once another has moved one of
  its settings, rather than overwriting what it did not see.

A change is made to the document as it stands and checked whole by its
engine before anything is written; a name the registry does not hold, a
value it refuses, a name given twice, a resulting network configuration or
shares document that does not hold together (a share without a name or a
folder, two shares with one name), or a stored document the engine cannot read writes
nothing at all, and so does a change that renders the document as it
already stands. The administrator's layer is then replaced whole and at once
(`tairix_rt::replace_file`), so a crash leaves the old document or the new.
A refusal of the replace's final sync comes after the new document has taken
the layer's name: the caller is told of the refusal and the followers are
told the document moved, since it did. Requests are served one at a time, so
two programs changing one document at once lose neither change.

Every decode fails closed: a foreign magic or version, an unknown operation
or document, a dirty reserved byte or flag, a change of no settings or more
than `MAX_SETTINGS`, a name past `NAME_MAX`, values or expected values past
`DOCUMENT_MAX`, text that is not UTF-8 or carries a control character, or
trailing bytes.

## Telling the followers

The service publishes the `Configuration` system notice whenever what any
document holds moves, so a service acting on the store reads it again —
from the kernel (`system_config_read`), holding no filesystem access for it —
rather than watching a directory. It compares what each document reads
as — its text, or that it cannot be read — against its last reading at
start, after calls that tried to write one, and on every `Mounts` edge for
as long as it runs (`SettingsService::woken`), so the volume holding the
administrator's layer arriving or leaving is announced as the move it is.
Its count resumes one past the board's (`ChangeNotice`), so a restart always
wakes the followers, and the kernel refuses the topic to any process but the
one bound to `SETTINGS_ENDPOINT`, which only the settings service's account may
bind.

A wake of the rendezvous answers at most `CALLS_PER_WAKE` waiting calls
(`SettingsService::answer_calls`, over the `Rendezvous` the program wires to
the kernel) before what they moved is announced, so a busy rendezvous cannot
hold the followers' news back; the rest keep it ready for the next wake. A
call whose caller the kernel will not attest is refused and recorded, and the
next taken.

## Who may ask

The kernel decides: the rendezvous is bound requiring `CAP_SETTINGS_WRITE` of
every caller, which only the administrator ceiling carries, so only a program
an administrator runs elevated — `configure`, Settings' system tasks, the
Date & Time dialog — holds it. The service checks the capability again from
the caller's attested origin, so a rendezvous bound without the gate fails
closed. It never tells the running network stack about a change: the tool
that asked holds `CAP_NET_ADMIN` and does that itself.

## What it holds

`CAP_IPC_BIND_PRIVILEGED`, `CAP_FS_ACCESS` and `CAP_LOG_EMIT`, the
`SETTINGSD_CEILING`; no `CAP_SETTINGS_WRITE` (it enforces it), no
`CAP_FS_CHOWN`, no `CAP_NET_ADMIN`, no spawn authority. Compromising it yields
the machine's settings files and nothing they do not say.

## Audit events

`34_000`–`34_999` (`lib/log::registry::SETTINGSD`): readiness, a refusal to
serve, every change applied or refused and every read answered or refused —
each with the caller's attested uid, the document and the errno — a request
refused before it named anything, a caller the kernel would not attest, and a
move the kernel would not announce.
