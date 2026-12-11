# `tairix-shareconfig` — the shares document engine

`lib/shareconfig` is the single definition of `shares.conf`, the document
naming the folders this computer shares over SMB and how far each account
reaches each: its grammar, each key's value, the bounded fail-closed parser,
the canonical render, and the access rule. The settings service writes the
document through it, `configure` checks an edit through it before asking the
service, and `smbd` and Settings read it through it, so producer and
consumers can never diverge. The design is `plans/SHARING.md` §4.

## Two layers

The document has two layers (`tairix_shareconfig::LAYERS`,
`SystemConfigFile::Sharing`): the image's own default, read-only at
`/System/Defaults/Sharing/shares.conf`, and the administrator's at
`/System/Settings/Sharing/shares.conf` (`CONFIG_PATH`), which only the
settings service writes and which replaces the default whole once it exists.
A shipped image authors no default, and no document means no shares. Both are world-readable — the network sees each share's name
anyway — and every program reads the document as it stands through the
kernel's `system_config_read`, which needs no filesystem access.

## The grammar

```text
share.<id>.name          Family Photos
share.<id>.path          /Users/alice/Pictures
share.<id>.user.<uid>    rw | ro | none
share.<id>.group.<gid>   rw | ro | none
share.<id>.others        rw | ro | none
```

`#` begins a comment and blank lines carry nothing (`tairix_util::conf`).

- **A share is keyed by a short id**, 1–16 bytes of lowercase ASCII letters,
  digits and `-` (`valid_share_id`), so its name, which may hold spaces, is a
  value, and renaming a share touches one line.
- **Every share declares a name and a path** (`IncompleteShare` otherwise).
- **A name** is 1–80 UTF-16 units, no control character, none of
  `\ / : * ? " < > |`, and never ending in `$`, which marks the server's own
  shares (`valid_share_name`). Names are unique ignoring case, compared as an
  SMB server compares them: Unicode simple uppercase over UTF-16 units
  (`tairix_unicode::eq_ignoring_case_bmp`), so `share_named` finds a share by
  any spelling a client sends.
- **A path** is absolute, at most `FS_PATH_MAX` bytes, with no empty, `.` or
  `..` component, at least one level beneath `/Users` or `/Storage`, and never
  `/System` (`valid_share_path`). Whether it exists is the tree connect's
  question, not the document's.
- **Escapes.** A name or path holding `%` or `#`, or beginning or ending in
  white space, writes those characters as `%XX` escapes of their UTF-8 with
  uppercase hex. Each value has exactly one spelling: the parser refuses any
  other, so a render→parse round trip is exact.
- **Access is by uid and gid**, never by name, so a reused name inherits
  nothing.

The text is untrusted input to every consumer: the parse is bounded
(`MAX_CONFIG_LEN`, 16 KiB; `MAX_SHARES`, 64) and refuses — never guesses at —
anything it does not fully understand, with a `ParseError` carrying the
offending line where one is meaningful.

## The access rule

`Share::access(uid, gids)` answers how far an account reaches a share: its
own `user.<uid>` entry; else the most permissive `group.<gid>` entry among the
groups it belongs to; else `others`; else *no access*. The document only ever
narrows: every file operation `smbd` makes is still the account's own, so an
`rw` share leaves a file the account may not write unwritable.

## Changing the document

A writer begins with `SharesConfig::edit()` and applies its edits to the
returned `SharesDraft` — `set`, `unset`, or `apply`, where the empty value
clears a key, which no key accepts as a value. `commit` drops a share left
declaring nothing, checks the document whole (every share complete, no two
names equal ignoring case), and refuses a document whose render would exceed
`MAX_CONFIG_LEN`, so adding a share's name and path together is never refused
for a half, and a committed document is always one the parser reads back.

## API shape

- `SharesConfig::{parse, render, shares, share, share_named, value, edit}`.
- `SharesDraft::{set, apply, unset, commit}`.
- `Share::{id, name, path, users, groups, others, access, settings, value}`.
- `ShareKey::{kind, shape, setting_name}` and `resolve_name`, which splits a
  `share.<id>.<key>` setting name by the rule the parser reads a line with;
  `Access::{ALL, name, from_name}`.

The crate is `no_std` + `alloc`, performs no I/O, holds no authority, is
host-unit-tested in `src/lib_tests.rs`, and is fuzzed by
`tests/fuzz_shareconfig.rs` (registered with `cargo xtask fuzz`), which also
holds the writer to the rule that no sequence of draft edits commits a
document the next parse would refuse. Stability tier: experimental
(`lib/shareconfig/README.md`).
