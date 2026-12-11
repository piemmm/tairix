# Application bundles (`AppInfo`, `abi-v1`)

`lib/abi/src/appinfo.rs` (`tairix_abi::appinfo`) is the frozen `abi-v1`
surface for installed application bundles (`AGENTS.md` §16.4, §16.5). It
defines three things and carries the same freeze discipline as the syscall
table (§9): existing fields, offsets, and names never change; new behaviour
ships in `abi-v2`.

## Bundle layout

An application is a `<Name>.app/` directory in a program store whose top-level
entries are drawn from a **closed** set, modelled by `BundleEntry`:

| Entry             | Kind      | Required |
|-------------------|-----------|----------|
| `AppInfo`         | file      | yes      |
| `Run`             | file      | yes      |
| `Code`            | directory | no       |
| `Libraries`       | directory | no       |
| `Resources`       | directory | no       |
| `DefaultSettings` | directory | no       |
| `Help`            | directory | no       |

`validate_bundle_layout(present)` accepts a bundle only if every top-level
name is one of those, no name repeats, and both `AppInfo` and `Run` are
present. Any other entry is a packaging defect (`BundleLayoutError`).

`Help/` is the bundle's internationalised help tree (`plans/APPS.md`): one
structured-Markdown document per command/topic, under one directory per
BCP-47 locale with the mandatory canonical `en-US/` source. It is
the single source the `man` command, each command's short `-h`/`-?` help,
and any graphical help viewer read from; there is no separate long-form
documentation entry.

## `AppInfo` manifest

`AppInfoHeader` is the fixed-size (`WIRE_LEN` = 800), signed prefix of the
manifest. It is `#[repr(C)]`, allocation-free, little-endian, with
`to_le_bytes`/`from_bytes` and a fail-closed decoder. Its declaration order
**is** its wire order, so the in-memory image and the wire image are the same
bytes and the generated C mirror (`include/tairix/tairix_appinfo.h`) is an
honest view of the format rather than a second, differently-ordered spelling
of it; `appinfo_header_repr_c_layout_is_the_wire_layout` pins that field by
field. It carries:

- `magic` (`"RAI1"`), `abi_version`, `flags`. Eight flag bits are defined,
  and a manifest setting any bit outside `APPINFO_FLAG_MASK` is refused rather
  than read as if the bit were clear:
  - `APPINFO_FLAG_NO_ICON_BAR` (`1 << 0`, manifest key `icon-bar = false`) —
    this bundle presents no slot of its own on the desktop's icon bar, because
    the desktop already reaches it another way and a slot would be a duplicate
    route.
  - `APPINFO_FLAG_MULTI_INSTANCE` (`1 << 1`, manifest key
    `instances = "multiple"`) — a user may run more than one instance at once.
    Clear (the default, `instances = "single"`) means **one instance per
    user**: relaunching asks the running instance to open rather than starting
    a second process. Both claims are in the *signed* manifest, inside the
    signed prefix, precisely because a running process must not be able to
    change either — it can neither hide itself from the bar nor decide how
    many of itself may exist. `presents_icon_bar_slot()` and
    `runs_one_instance()` are the two readers.
  - `APPINFO_FLAG_DOCUMENT_WRITE` (`1 << 2`, manifest key
    `document-access = "read-write"`) — the application edits the documents
    it opens, so a launcher opens one read-write where the user may write it
    and hands the application a writable delegation; clear, every document is
    handed over read-only. Signed for the same reason: a process cannot
    promote itself to writing what the user only asked it to show.
    `writes_documents()` is the reader.
  - Five bits only a screensaver may set (`APPINFO_FLAGS_SAVER`): the
    privileged feeds `APPINFO_FLAG_FEED_MACHINE` (`1 << 3`),
    `APPINFO_FLAG_FEED_KEEP` (`1 << 4`) and `APPINFO_FLAG_FEED_SLIDES`
    (`1 << 5`), given only to a system-signed saver, and
    `APPINFO_FLAG_SAVER_PARALLEL` (`1 << 6`) and
    `APPINFO_FLAG_SAVER_LARGE_MEMORY` (`1 << 7`), its threads and memory,
    which are all a user's own saver may claim (`APPINFO_FLAGS_SAVER_OWN`).
- The bundle identity: inline `id` / `name` / `version` (length byte plus a
  fixed buffer, validated as non-empty UTF-8 on decode), plus the optional
  inline `title`.
  - `name` is the program's **command word**: the stem of the `<Name>.app`
    directory and what the shell resolves, so it is held to a plain-word
    grammar and is a functional name, never prose.
  - `title` is the **human-readable name** every surface that names the
    application to a user draws — the icon-bar slot label, the application
    menu's plate title, the information panel, the program-library row, the
    "Open With…" candidate list. A bundle that declares none is titled by its
    program name (`bundle_title()` answers `bundle_name()`), so an absent
    title means "the command word reads well enough" and never a blank label.
    Without it the desktop drew the command word wherever it needed a name,
    which is how the icon bar came to be titled `sapper`.
  - `id` is additionally held to `validate_bundle_id`: dot-separated segments
    of ASCII lowercase letters, digits, `-` and `_`, each non-empty. The
    grammar is narrow because the identifier names a directory in every user's
    per-app store (`plans/APPDATA.md`), so nothing that could be a path
    traversal (`.`, `..`, `/`), a hidden entry, a case-folding collision, or a
    control character can be spelled at all — an app cannot reach outside its
    own scope by construction rather than by a check a caller might forget.
    `BundleId` is the validated inline form the kernel attests on an
    `Origin`.
- `documents_folder` (manifest key `documents-folder`), the optional inline
  name of the application's own documents folder: one visible folder name of
  at most `DOCUMENTS_FOLDER_MAX` bytes beneath the user's `Home/Documents/`,
  which the desktop session grants the application writable without a picker
  (`docs/src/desktop/session.md`). The decoder bounds it and requires UTF-8;
  the build refuses, and the session will not open, a name that is not a
  visible leaf name (`tairix_path::validate_visible_name`). Three zero
  `padding` bytes after the length bytes keep the in-memory and wire images
  one length.
- `capability_count`, `mime_count`, `browse_count` and `publish_count`
  describing the body.
- `kind` — the program's `ProgramKind` byte (`command` 1, `application` 2,
  `service` 3, `component` 4, `screensaver` 5; `TAIRIX_PROGRAM_KIND_*` in C),
  signed with the rest, then `option_count`: how many option entries a
  screensaver's body carries after its service types, at most
  `SAVER_MAX_OPTIONS`, and zero for any other kind. Each entry is a fixed
  `SAVER_OPTION_ENTRY_LEN` bytes — a key, a label and a note, and a switch, a
  choice of two to `SAVER_MAX_CHOICES` labelled words, or a range of at most
  `SAVER_RANGE_VALUES_MAX` values with its unit, each with its default
  (`tairix_abi::saver`); no two share a key. A kind byte naming no kind is
  refused. The load gate refuses a bundle launched from a store its kind
  does not run from (`ProgramKind::launchable_from`): each system store holds
  only its own kind, and a service or component runs only from its own
  store, so a system-signed service copied into a user's store is not a
  command.
- `syscall_table_hash` — the syscall interface the bundle was linked against
  (§9 / §19.2).
- `content_hash` — the digest binding the signature to the bundle's contents
  (§16.5).
- `signer_pubkey` and `signature` (Ed25519). The signature covers the whole
  manifest except the `signature` field itself: the `signed_range()` header
  prefix concatenated with the body, so a tampered
  capability request breaks the signature rather than hiding behind a
  header-only signature.
- `publisher_pubkey` and `publisher_cert` — the developer identity, described
  below.

Decoding judges **no** authenticity: neither signature is verified and the
publisher binding is not classified, so a surface that only wants to draw a
bundle's name and icon need not hold a trust anchor to read its manifest.
Authenticity is the [load gate](../lib/appload.md)'s job.

## Publisher identity

The `signer_pubkey` is the key a *build* was signed with, and a release is
free to rotate it. That makes it the wrong thing to own per-app state by: a
re-signed update would orphan the user's settings, secrets, and blobs. So the
manifest also names a **publisher** — the developer's stable identity — and
proves the two belong together:

- `PublisherBinding::SelfPublished` — `publisher_pubkey == signer_pubkey` and
  `publisher_cert` is all zero. Nothing further is checked: the trust root
  that admitted the signer admitted the publisher, because they are one key.
- `PublisherBinding::Delegated` — `publisher_cert` must verify, against
  `publisher_pubkey`, as the publisher's Ed25519 signature over
  `publisher_cert_message()`.

Those two forms are exhaustive; `publisher_binding()` refuses every other
combination (a claim with no certificate to justify it, a certificate with
nothing to delegate). Both fields sit inside the region the manifest
signature covers, so neither can be swapped behind a valid signature.

`publisher_cert_message()` is the fixed-size, domain-labelled message a
delegation signs: the `PUBLISHER_CERT_CONTEXT` label, the bundle identifier at
full inline width with its length byte, and the signing key. Naming the
identifier as well as the key is what stops a certificate issued for one of a
publisher's bundles being lifted into another; the label stops a signature the
publisher key made for anything else being replayed as a delegation.

`PublisherId` is the opaque 32-byte identity per-app state is owned by:
`SHA-256(publisher_id_preimage())`, the `PUBLISHER_ID_CONTEXT` label followed
by the publisher key. It is an *identity*, deliberately not a key — one fixed
width whatever the publisher key's algorithm, and nothing a consumer could
mistake for something it may verify a signature with. `lib/abi` carries no
hash implementation, so it defines the preimage and the load gate completes
the derivation; `PublisherId::NONE` (all zero) is the sentinel for a principal
with no attested publisher. `plans/APPDATA.md` describes the per-app store
that pins it.

The variable body that follows the header is the requested capability-id
list (`capability_count` little-endian `u16`s, decoded by the shared
`decode_capability_ids`), the MIME-type table (`mime_count` fixed-stride
entries, read by `mime_type_at`), the browse table (`browse_count` entries,
at most `APPINFO_MAX_BROWSE`, read by `browse_type_at`) and the publish table
(`publish_count` entries, at most `APPINFO_MAX_PUBLISH`, read by
`publish_type_at`). Each service-type entry is a transport byte, a length
byte, and a service name padded with zeros to `SERVICE_NAME_MAX`; both readers
take the header and refuse an index past their table's count. They are the
link-local service types the bundle asks to browse and to publish, from which
the image builder writes its grants (`docs/src/userland/discoveryd.md`) — a
reserved type to publish only where the builder's administrator table names
the bundle. The manifest keys are `browses = ["_ipp._tcp", …]` and
`publishes = ["_smb._tcp", …]`, each type in its lowercase canonical spelling
and none twice, so the signed table is the one form a grant can match. A
screensaver may declare neither. `body_len` gives the exact body size for
given counts.

## Bundle content digest

`digest_bundle_contents(files, update)` is the **one** definition of what
`content_hash` is computed over, shared by the build-time bundle composer
and every `BundleStore::content_hash` implementation so the two can never
drift. The digest covers every file in the bundle except `AppInfo` itself
(the manifest cannot cover its own bytes). The framing is injective — the
`BUNDLE_CONTENT_DIGEST_MAGIC` domain prefix, a little-endian `u32` file
count, then per file its length-framed path and length-framed bytes — and
deterministic: callers pass `BundleFileDigest` rows sorted by path in
strictly ascending byte order. A path that is empty, names `AppInfo`,
escapes the bundle (absolute, `.`/`..`/empty component), carries a NUL, or
arrives unsorted/duplicated fails closed. The caller supplies the hash
primitive (SHA-256 from `lib/crypto` in production) through the `update`
closure, so `lib/abi` carries no cryptographic dependency.

## Dynamic-loader policy

`resolve_library(reference, bundle_libraries_dir)` is the §16.4 policy: a
shared-library reference resolves only against the requesting bundle's own
`Libraries/` directory or `SYSTEM_LIBRARIES_DIR` (`/System/Libraries`). A
reference with a `..` component, an empty reference, or one that points
anywhere else is refused (`LibraryError`). The bundle directory is tried
first, so a bundle's private copy shadows the system one.

## The system command, application, and service stores

`SYSTEM_COMMAND_STORE` (`/System/Commands`), `SYSTEM_APPLICATION_STORE`
(`/System/Applications`), `SYSTEM_SERVICE_STORE` (`/System/Services`),
`SYSTEM_COMPONENT_STORE` (`/System/Components`), and `BUNDLE_SUFFIX` (`.app`)
are the one definition of where the OS-provided programs live and how a
bundle directory is named (`AGENTS.md` §16.2, `plans/APPS.md` §8); each
component's entry point (`DESKTOP_RUN_PATH`, `FILES_RUN_PATH`,
`SETTINGS_RUN_PATH`, `DATETIME_RUN_PATH`) is defined beside them. Which store
a bundle lands in is decided solely by its `AppInfo.toml` `kind` declaration
(`ProgramKind::Command`, `Application`, `Service`, or `Component`) — there is
no separate list anywhere of which programs are which. A service is an app:
it ships as the same self-contained `<name>.app` bundle as a command app,
just in the service store; a component — a part of the desktop the OS starts
by its path — likewise, in the component store, and no typed word runs it. The kernel's embedded-program registry
registers every command app as a command-named store bundle
(`/System/Commands/<command>.app/Run`) and every service as
`/System/Services/<name>.app/Run` (the paths PID 1 `init`'s startup config
names), and the shell's command resolution builds the same spelling from
these constants — `/System/Commands` is an always-first, non-overridable
prefix, followed by `/System/Applications`, then the user's own
`Commands`/`Applications` stores, then the user's `PATH`, so `PATH` can
never shadow a system command.

The kernel's `spawn` applies all of this to a real bundle through the shared
load gate, [`lib/appload`](../lib/appload.md).
