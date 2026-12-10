# `tairix-mount` — list filesystems, and mount disk images and network shares

Stability tier: **experimental**.

The `mount` command app. With no operands it lists the mount table through
the System Information API's ungated `MOUNT_LIST` and `VIEW_LIST` queries,
one `source on target type fstype (options)` line per view binding. With an
`IMAGE` operand it mounts the volume that disk-image file holds, privately,
for the user who runs it (`plans/DISK-IMAGES.md` DI6). With a `//HOST/SHARE`
operand it asks the network-share service for the share — signing in with
`-o user=` or a credentials file's account, the password from the file or a
prompt on the terminal with echo off — and attaches the offer the service
makes this process, private unless an administrator asks it `shared` or
presented explicitly (`plans/SMB.md` SMB10); asked by anyone else, those are
refused before any password is asked, and the kernel still decides. The kernel recognises the image
or admits the offer, decides whether it may be mounted, and audits the
decision. The tool asks for `CAP_FS_MOUNT` for the answers for held writes
and a share's `shared`/explicit presentation, which the kernel grants to the
mount authority alone, and for `CAP_NET` to reach the service; the kernel
binds a target under its owner's rules — an empty directory of their own,
never the catalog — whoever runs it. A device or volume source is not
mounted (`plans/OPEN-DEFECTS.md` D1014). `--list-held` lists the volumes holding
writes a re-insert could not prove belong on their medium, and
`--replay-held NAME` or `--discard-held NAME` answers for one: the kernel
takes the answer from the mount authority for any volume, and from the seat
for a removable one (`docs/src/filesystem/drives.md` §8).

## Usage

```
mount [-lrvw] [-t LIST] [-o OPTIONS] [--] [IMAGE [TARGET]]
mount [-rvw] [-t smb|smb3|cifs] [-o OPTIONS] [--] //HOST/SHARE [TARGET]
mount [-v] --list-held | --replay-held NAME | --discard-held NAME

  (no operands)            list the mounted filesystems, of the types -t names
  IMAGE                    mount the disk image IMAGE, at /Storage/NAME
  IMAGE /Storage/NAME      mount it as NAME
  IMAGE DIRECTORY          mount it, and show it at DIRECTORY too
  //HOST/SHARE [TARGET]    mount the share, placed as an image is
  -r, --read-only          mount read-only (as -o ro)
  -w, --rw, --read-write   mount read-write, or not at all
  -t, --types LIST         the filesystems IMAGE must hold one of, or auto
  -o, --options LIST       comma-separated: ro,rw,noexec,loop,name=NAME; for a share
                           also user=,domain=,credentials=,port=,vers=, and with
                           the mount authority shared,uid=,gid=,file_mode=,dir_mode=
  -v, --verbose            say where it was mounted
  -l, --show-labels        accepted for the listing, which carries no labels
  --list-held              list only the volumes holding writes awaiting an answer
  --replay-held NAME       write the held writes of the volume NAME to its medium
  --discard-held NAME      give up the held writes of the volume NAME
  -h, -?, --help           show the short help
```

The options follow util-linux: the last of `-r`, `-w`, `-o ro` and `-o rw`
wins, `-w` never falls back to read-only unless a later `-r` takes it back,
and `-t` is a util-linux type list — the filesystems an image must hold one
of, each as the mount table names it, or `auto`; with no operands, the types
the listing is filtered by. Every target is resolved and refused as itself,
named as resolved, never as the image. An empty, unknown or out-of-place `-o`
element is refused by its key, never its value, as are `nosuid`, `nodev` and
`exec`, which have nothing to restrict or are never granted, and a password on
the command line is refused. The exit status is util-linux's: `1` for a
command line not understood, a mount or an answer the caller may not give, or
a share's sign-in that cannot be settled, `2` for a listing, the caller's own
account or a terminal that failed, `32` for a mount or an answer that failed —
an unknown filesystem type among them — each failure a sentence ending in a
full stop.

## Structure

The crate is the pure `no_std` engine library — parser, listing, mount,
errors — over injected seams (`lib/procinfo`'s `Transport`, the `Mounter`,
`lib/netshare`'s `SignInSeam` and share client, `lib/help`'s `HelpSource`),
host-tested against in-memory fixtures, and the freestanding `Run` program,
which wires `tairix_procinfo::IpcTransport`, `tairix_rt::image_attach_path`,
`tairix_rt::fsserve_attach`, `tairix_rt::volume_replay` and
`tairix_rt::realpath`, `tairix_netshare`'s runtime client and sign-in, and
`tairix_help::BundleHelp` over the inherited standard streams. No `unsafe`,
and no `unwrap`/`expect`/`panic!` in production paths.

`cargo test -p tairix-mount` drives the grammar, the listing and the held
listing, the answers and each of their refusals, the attach and every field
it carries, targets, the verbose line and the read-only warning,
every refusal and its exit status, and the thirteen-locale `OPTIONS` pinning
of the bundled `Help/` documents.

See [`docs/src/userland/utilities.md`](../../../docs/src/userland/utilities.md).
