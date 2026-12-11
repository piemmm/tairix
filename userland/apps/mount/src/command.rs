//! The parsed shape of a `mount` command line.

use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::fs::FS_PERMISSION_BITS;
use tairix_abi::imageattach::ImageAccess;
use tairix_abi::netshare_ipc::{
    DialectFloor, ShareHost, ShareSource, SHARE_SOURCE_PREFIX, SMB_PORT,
};
use tairix_abi::volume::{validate_volume_name, FormatName, ReplayAnswer, Spelling, VolumeFsTypes};
use tairix_abi::STORAGE_CATALOG;
use tairix_util::count::{parse_decimal, parse_port};
use tairix_util::getopt::{Arg, Opt, Order, Scan, Takes};
use tairix_util::mode::Mode;

use crate::error::MountError;
use tairix_netshare::credentials::{echoes_password, holds_password};

/// One thing the `mount` tool can do, read from arguments living for `'a`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Command<'a> {
    /// List the mount table (no operands), as [`Listing`] narrows it.
    List(Listing),
    /// Mount a disk image (one or two operands).
    Mount(MountRequest),
    /// Mount a network share (a `//HOST/SHARE` operand).
    Share(ShareRequest<'a>),
    /// Answer for the writes a volume holds awaiting one (`--replay-held`,
    /// `--discard-held`).
    Answer(HeldAnswer),
    /// Print the tool's own short help (`-h`, `-?`, `--help`).
    Help,
}

/// What a listing shows.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Listing {
    /// The types it shows, as `-t` names them.
    pub types: TypeFilter,
    /// Only the volumes holding writes awaiting an answer (`--list-held`).
    pub held: bool,
}

/// An answer for the writes the volume `name` names holds.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HeldAnswer {
    /// The volume, as given.
    pub name: String,
    /// What becomes of its writes.
    pub answer: ReplayAnswer,
    /// Whether to say what became of them (`-v`).
    pub verbose: bool,
}

/// A disk image to mount, and how.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MountRequest {
    /// The image file, as given.
    pub image: String,
    /// The name it is to take in `/Storage` (a `/Storage/NAME` target, or
    /// `-o name=NAME`), or `None` for the one its volume's label gives.
    pub name: Option<String>,
    /// The directory it is also to be shown at, as given.
    pub target: Option<String>,
    /// The filesystems the image must hold one of (`-t`), or `None` for
    /// whatever it is recognised as.
    pub expects: Option<VolumeFsTypes>,
    /// How writable it is to be: read-only (`-r`), read-write or not at all
    /// (`-w`), or read-write where it can be.
    pub access: ImageAccess,
    /// Whether to say where it was mounted (`-v`).
    pub verbose: bool,
}

/// A network share to mount, and how.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShareRequest<'a> {
    /// The share, as given.
    pub source: &'a str,
    /// The host serving it.
    pub host: ShareHost<'a>,
    /// The share's name on the host.
    pub share: &'a str,
    /// The port (`-o port=`), [`SMB_PORT`] unless asked.
    pub port: u16,
    /// The oldest dialect accepted (`-o vers=`).
    pub floor: DialectFloor,
    /// The account (`-o user=`), as given.
    pub user: Option<&'a str>,
    /// Its domain (`-o domain=`).
    pub domain: Option<&'a str>,
    /// The credentials file (`-o credentials=`), as given.
    pub credentials: Option<&'a str>,
    /// The name it is to take in `/Storage`, or `None` for the one the
    /// kernel gives it.
    pub name: Option<String>,
    /// The directory it is also to be shown at, as given.
    pub target: Option<String>,
    /// How writable it is asked to be: read-only (`-r`, `-o ro`), read-write
    /// or not at all (`-w`), or read-write where the server allows.
    pub access: ImageAccess,
    /// Who it is presented as owned by, and with what modes.
    pub presenting: Presenting,
    /// Whether to say where it was mounted (`-v`).
    pub verbose: bool,
}

/// Who a share is presented as owned by: its mounter alone unless the mount
/// authority asks otherwise.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum Presenting {
    /// The mounter's own, reachable by no one else.
    #[default]
    Private,
    /// The storage group's (`-o shared`).
    Shared,
    /// As asked (`-o uid=`, `gid=`, `file_mode=`, `dir_mode=`), each part not
    /// asked the mounter's own presentation's.
    Explicit {
        /// The owner.
        uid: Option<Owner>,
        /// The owning group.
        gid: Option<Owner>,
        /// A directory's mode bits.
        dir_mode: Option<u16>,
        /// A file's mode bits.
        file_mode: Option<u16>,
    },
}

/// An owner or group as a `uid=` or `gid=` names it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Owner {
    /// By number.
    Id(u32),
    /// By name, read against the account or group directory.
    Name(String),
}

/// The filesystem types a util-linux `-t` list names: comma-separated, a
/// type spelled `no<type>` left out, and a list beginning `no` naming every
/// type it does not. A listing's list is compared without regard to ASCII
/// case; a mount's only as spelled, as the type reaches the kernel.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TypeFilter {
    /// The list as given; empty names every type.
    list: String,
    exact: bool,
}

impl TypeFilter {
    /// The filter `list` spells, matching as spelled where `exact`.
    ///
    /// # Errors
    ///
    /// [`MountError::BadTypes`] for a list naming an empty type.
    fn parse(list: &str, exact: bool) -> Result<Self, MountError> {
        let named = list.strip_prefix("no").unwrap_or(list);
        if !list.is_empty() && named.split(',').any(str::is_empty) {
            return Err(MountError::BadTypes(String::from(list)));
        }
        Ok(Self {
            list: String::from(list),
            exact,
        })
    }

    /// Whether the list names `fstype`.
    #[must_use]
    pub fn shows(&self, fstype: &[u8]) -> bool {
        if self.list.is_empty() {
            return true;
        }
        let spelling = if self.exact {
            Spelling::Exact
        } else {
            Spelling::Caseless
        };
        let same = |name: &str| FormatName::names(name, fstype, spelling);
        let (negated, named) = match self.list.strip_prefix("no") {
            Some(rest) => (true, rest),
            None => (false, self.list.as_str()),
        };
        for element in named.split(',') {
            if element.strip_prefix("no").is_some_and(same) {
                return false;
            }
            if same(element) {
                return !negated;
            }
        }
        negated
    }
}

/// What each of `mount`'s options means.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Flag {
    ReadOnly,
    ReadWrite,
    Types,
    Options,
    Verbose,
    ShowLabels,
    ListHeld,
    ReplayHeld,
    DiscardHeld,
    Help,
}

/// `mount`'s options, as util-linux spells them, TAIRiX's own for held
/// writes, and the reserved help switches. The held-write options are long
/// alone, so they take no letter util-linux means otherwise, and leave every
/// abbreviation an older option had as it was.
const OPTIONS: &[Opt<Flag>] = &[
    Opt::flag('r', &["read-only"], Flag::ReadOnly),
    Opt::flag('w', &["rw", "read-write"], Flag::ReadWrite),
    Opt::valued('t', &["types"], Flag::Types),
    Opt::valued('o', &["options"], Flag::Options),
    Opt::flag('v', &["verbose"], Flag::Verbose),
    Opt::flag('l', &["show-labels"], Flag::ShowLabels),
    Opt::long(&["list-held"], Takes::Nothing, Flag::ListHeld),
    Opt::long(&["replay-held"], Takes::Value, Flag::ReplayHeld),
    Opt::long(&["discard-held"], Takes::Value, Flag::DiscardHeld),
    Opt::flag('h', &["help"], Flag::Help),
    Opt::letter('?', Takes::Nothing, Flag::Help),
];

/// Parse `args` (the tool's arguments, excluding the program name) into a
/// [`Command`].
///
/// The grammar is `mount [-lrvw] [-t TYPE] [-o OPTIONS] [--] [IMAGE [TARGET]]`,
/// `mount [-rvw] [-t smb] [-o OPTIONS] [--] //HOST/SHARE [TARGET]`, or
/// `mount [-v] --list-held | --replay-held NAME | --discard-held NAME`,
/// read as GNU's `getopt_long` reads it ([`Scan`]): options anywhere among
/// the operands, clustered, a value attached or the next argument, a long
/// option by any unambiguous prefix, `--` ending them.
///
/// * no operands — list the mount table, only the types `-t` names; `-v`
///   and `-l` change nothing of it, the listing carrying no labels.
/// * `IMAGE` — mount the disk image `IMAGE`.
/// * `IMAGE /Storage/NAME` — mount it as `NAME`.
/// * `IMAGE DIRECTORY` — mount it, and show it at `DIRECTORY` too.
/// * `//HOST/SHARE`, or any operand with `-t smb` or `smb3` — mount the
///   network share, placed as an image is; `-o` then also takes `user=`,
///   `domain=`, `credentials=`, `port=`, `vers=`, `shared`, `uid=`, `gid=`,
///   `dir_mode=` and `file_mode=`, and never a password.
/// * `-r`/`-w` — read-only or read-write; the last of them, and of `-o ro`
///   and `-o rw`, wins. `-w` as util-linux's: read-write, or not mounted,
///   until a later `-r` takes it back.
/// * `-t LIST` — the filesystems `IMAGE` must hold one of, as util-linux
///   reads a list and the mount table names each, or `auto` for whatever it
///   holds; what it holds is recognised, so the order chooses nothing.
/// * `-o LIST` — a comma-separated subset of `ro`, `rw`, `noexec`, `loop`
///   and `name=NAME`.
/// * `-v` — say where it was mounted, or what became of held writes.
/// * `--list-held` — list only the volumes holding writes awaiting an answer.
/// * `--replay-held NAME`, `--discard-held NAME` — answer for the writes the
///   volume `NAME` names holds: written to its medium, or given up.
/// * `-h`, `-?`, `--help` — the short help (wins immediately).
///
/// # Errors
///
/// * [`MountError::Option`] — an option `getopt` refuses, in its words.
/// * [`MountError::Usage`] — more than two operands, `-r`, `-w` or `-o` with
///   nothing to mount, two different names asked for, an operand beside
///   `--list-held`, or an answer that is not one alone naming a volume.
/// * [`MountError::BadOption`] — an unknown, empty or out-of-place `-o`
///   element.
/// * [`MountError::BadTypes`] — a `-t` list naming an empty type.
/// * [`MountError::BadName`] — a name no volume may take.
/// * [`MountError::UnknownType`] — a `-t` list naming no filesystem a disk
///   image holds.
/// * [`MountError::BadShare`] — a share operand naming no share.
/// * [`MountError::PasswordGiven`] — `password=`, or a `user=` holding one.
pub fn parse<'a>(args: &'a [&'a str]) -> Result<Command<'a>, MountError> {
    let Some(asked) = Asked::scan(args)? else {
        return Ok(Command::Help);
    };
    if !asked.answers.is_empty() {
        return asked.answer();
    }
    let Asked {
        writability,
        verbose,
        types,
        name,
        operands,
        asks_a_mount,
        held,
        specific,
        ..
    } = asked;
    let (image, target) = match operands.as_slice() {
        [] if asks_a_mount || !specific.is_empty() => return Err(MountError::Usage),
        [] => {
            let types = TypeFilter::parse(types.unwrap_or_default(), false)?;
            return Ok(Command::List(Listing { types, held }));
        }
        _ if held => return Err(MountError::Usage),
        [image] => (*image, None),
        [image, target] => (*image, Some(*target)),
        _ => return Err(MountError::Usage),
    };
    let named_types = types.filter(|&list| list != "auto");
    let (admits_share, names_share) = share_types(named_types)?;
    if image.starts_with(SHARE_SOURCE_PREFIX) || names_share {
        if !admits_share {
            return Err(MountError::UnknownType {
                image: String::from(image),
                name: String::from(types.unwrap_or_default()),
            });
        }
        if specific.looped {
            return Err(MountError::BadOption(String::from("loop")));
        }
        let source =
            ShareSource::parse(image).ok_or_else(|| MountError::BadShare(String::from(image)))?;
        let (name, target) = placed(name, target)?;
        return share_request(
            image,
            source,
            Placement { name, target },
            writability.access(),
            verbose,
            specific.share,
        )
        .map(Command::Share);
    }
    if let Some((key, _)) = specific.share.first() {
        return Err(MountError::BadOption(String::from(*key)));
    }
    let (name, target) = placed(name, target)?;
    let expects = match types {
        None | Some("auto") => None,
        Some(asked) => Some(
            image_formats(asked)?.ok_or_else(|| MountError::UnknownType {
                image: String::from(image),
                name: String::from(asked),
            })?,
        ),
    };
    Ok(Command::Mount(MountRequest {
        image: String::from(image),
        name,
        target,
        expects,
        access: writability.access(),
        verbose,
    }))
}

/// The name `name` and the operand `target` place a volume under: a
/// `/Storage/NAME` target names it, any other directory shows it there too.
///
/// # Errors
///
/// [`MountError::Usage`] for two different names; [`MountError::BadName`] for
/// one no volume may take.
fn placed(
    mut name: Option<String>,
    target: Option<&str>,
) -> Result<(Option<String>, Option<String>), MountError> {
    let target = match target.map(storage_name) {
        Some(Some(named)) => {
            if name.as_deref().is_some_and(|asked| asked != named) {
                return Err(MountError::Usage);
            }
            name = Some(String::from(named));
            None
        }
        _ => target.map(String::from),
    };
    if let Some(name) = &name {
        validate_volume_name(name.as_bytes()).map_err(|_| MountError::BadName(name.clone()))?;
    }
    Ok((name, target))
}

/// Where a share is to be shown.
struct Placement {
    name: Option<String>,
    target: Option<String>,
}

/// The share `source`, as `written`, mounted as `options` ask.
///
/// # Errors
///
/// [`MountError::BadOption`] for `shared` beside an explicit owner or mode.
fn share_request<'a>(
    written: &'a str,
    source: ShareSource<'a>,
    placement: Placement,
    access: ImageAccess,
    verbose: bool,
    options: Vec<(&'a str, ShareOption<'a>)>,
) -> Result<ShareRequest<'a>, MountError> {
    let mut request = ShareRequest {
        source: written,
        host: source.host,
        share: source.share,
        port: SMB_PORT,
        floor: DialectFloor::default(),
        user: None,
        domain: None,
        credentials: None,
        name: placement.name,
        target: placement.target,
        access,
        presenting: Presenting::Private,
        verbose,
    };
    let mut shared = false;
    let (mut uid, mut gid, mut dir_mode, mut file_mode) = (None, None, None, None);
    for (_, option) in options {
        match option {
            ShareOption::User(user) => request.user = Some(user),
            ShareOption::Domain(domain) => request.domain = Some(domain),
            ShareOption::Credentials(file) => request.credentials = Some(file),
            ShareOption::Port(port) => request.port = port,
            ShareOption::Floor(floor) => request.floor = floor,
            ShareOption::Shared => shared = true,
            ShareOption::Uid(owner) => uid = Some(owner),
            ShareOption::Gid(owner) => gid = Some(owner),
            ShareOption::DirMode(mode) => dir_mode = Some(mode),
            ShareOption::FileMode(mode) => file_mode = Some(mode),
            ShareOption::Enforced => {}
        }
    }
    let explicit = uid.is_some() || gid.is_some() || dir_mode.is_some() || file_mode.is_some();
    request.presenting = match (shared, explicit) {
        (true, true) => return Err(MountError::BadOption(String::from("shared"))),
        (true, false) => Presenting::Shared,
        (false, true) => Presenting::Explicit {
            uid,
            gid,
            dir_mode,
            file_mode,
        },
        (false, false) => Presenting::Private,
    };
    Ok(request)
}

/// What the `-t` list `list` says of a share: whether it admits one, and
/// whether it asks for one by naming its type. The type's two names are one
/// type, so naming either names it and excluding either excludes it; a list
/// excluding types names none, and an empty one admits none, as it admits no
/// image.
///
/// # Errors
///
/// [`MountError::BadTypes`] for a list naming an empty type.
fn share_types(list: Option<&str>) -> Result<(bool, bool), MountError> {
    let Some(list) = list else {
        return Ok((true, false));
    };
    let filter = TypeFilter::parse(list, true)?;
    let excluding = list.starts_with("no");
    let share = FormatName::Smb3.as_str();
    let mut shown = core::iter::once(share)
        .chain(FormatName::Smb3.aliases().iter().copied())
        .map(|name| filter.shows(name.as_bytes()));
    let admits = !list.is_empty()
        && if excluding {
            shown.all(|shown| shown)
        } else {
            shown.any(|shown| shown)
        };
    Ok((admits, admits && !excluding))
}

/// How writable `-r`, `-w` and `-o` have asked a mount to be: the last of
/// `-r` and `-o ro` against `-w` and `-o rw` decides read-only, and `-w`'s
/// read-write-or-nothing stands until a later `-r` takes it back.
#[derive(Clone, Copy, Default)]
struct Writability {
    read_only: bool,
    forced: bool,
}

impl Writability {
    /// What the attach is asked for.
    const fn access(self) -> ImageAccess {
        if self.read_only {
            ImageAccess::ReadOnly
        } else if self.forced {
            ImageAccess::Writable
        } else {
            ImageAccess::WritableWherePossible
        }
    }
}

/// What a command line asked, as the scan read it.
#[derive(Default)]
struct Asked<'a> {
    writability: Writability,
    verbose: bool,
    types: Option<&'a str>,
    name: Option<String>,
    operands: Vec<&'a str>,
    /// `-r`, `-w` or `-o`, which only a mount takes.
    asks_a_mount: bool,
    held: bool,
    /// Each `--replay-held` and `--discard-held`, with the volume it names.
    answers: Vec<(ReplayAnswer, &'a str)>,
    specific: SourceOptions<'a>,
}

/// The `-o` elements only one kind of source takes.
#[derive(Default)]
struct SourceOptions<'a> {
    /// `loop`, which an image takes.
    looped: bool,
    /// The elements a share takes, in order, each with its key as written.
    share: Vec<(&'a str, ShareOption<'a>)>,
}

impl SourceOptions<'_> {
    /// Whether none was given.
    fn is_empty(&self) -> bool {
        !self.looped && self.share.is_empty()
    }
}

impl<'a> Asked<'a> {
    /// Read `args` as `getopt_long` does, or `None` for the short help, which
    /// wins immediately.
    fn scan(args: &'a [&'a str]) -> Result<Option<Self>, MountError> {
        let mut asked = Self::default();
        for arg in Scan::new(OPTIONS, args, Order::Permute) {
            let arg = arg.map_err(|refusal| {
                if echoes_password(&refusal) {
                    MountError::PasswordGiven
                } else {
                    MountError::Option(refusal)
                }
            })?;
            asked.asks_a_mount |= matches!(
                arg,
                Arg::Opt(Flag::ReadOnly | Flag::ReadWrite | Flag::Options, _)
            );
            match arg {
                Arg::Operand(operand) => asked.operands.push(operand),
                Arg::Opt(Flag::Help, _) => return Ok(None),
                Arg::Opt(Flag::ReadOnly, _) => {
                    asked.writability = Writability {
                        read_only: true,
                        forced: false,
                    };
                }
                Arg::Opt(Flag::ReadWrite, _) => {
                    asked.writability = Writability {
                        read_only: false,
                        forced: true,
                    };
                }
                Arg::Opt(Flag::Verbose, _) => asked.verbose = true,
                Arg::Opt(Flag::ShowLabels, _) => {}
                Arg::Opt(Flag::Types, value) => asked.types = Some(value.unwrap_or_default()),
                Arg::Opt(Flag::Options, value) => asked.options(value.unwrap_or_default())?,
                Arg::Opt(Flag::ListHeld, _) => asked.held = true,
                Arg::Opt(Flag::ReplayHeld, value) => {
                    asked
                        .answers
                        .push((ReplayAnswer::Write, value.unwrap_or_default()));
                }
                Arg::Opt(Flag::DiscardHeld, value) => {
                    asked
                        .answers
                        .push((ReplayAnswer::Discard, value.unwrap_or_default()));
                }
            }
        }
        Ok(Some(asked))
    }

    /// Take the `-o` list `list`.
    fn options(&mut self, list: &'a str) -> Result<(), MountError> {
        for element in list.split(',') {
            match MountOption::parse(element)? {
                MountOption::ReadOnly(asked) => self.writability.read_only = asked,
                MountOption::Name(asked) => self.name = Some(String::from(asked)),
                MountOption::NoExec => {}
                MountOption::Loop => self.specific.looped = true,
                MountOption::Share(option) => self.specific.share.push((key(element), option)),
            }
        }
        Ok(())
    }

    /// The one answer asked for, naming one volume, with nothing to mount or
    /// list beside it.
    fn answer(&self) -> Result<Command<'a>, MountError> {
        let [(answer, name)] = self.answers.as_slice() else {
            return Err(MountError::Usage);
        };
        if name.is_empty()
            || self.held
            || self.asks_a_mount
            || self.types.is_some()
            || !self.operands.is_empty()
            || !self.specific.is_empty()
        {
            return Err(MountError::Usage);
        }
        Ok(Command::Answer(HeldAnswer {
            name: String::from(*name),
            answer: *answer,
            verbose: self.verbose,
        }))
    }
}

/// One element of an `-o` list.
enum MountOption<'a> {
    /// `ro`, or `rw`.
    ReadOnly(bool),
    /// `name=NAME`.
    Name(&'a str),
    /// `noexec`, what every volume `mount` mounts is.
    NoExec,
    /// `loop`, what a disk image is mounted as anyway.
    Loop,
    /// One only a share takes.
    Share(ShareOption<'a>),
}

/// An `-o` element only a share takes.
#[derive(Clone, Debug, Eq, PartialEq)]
enum ShareOption<'a> {
    User(&'a str),
    Domain(&'a str),
    Credentials(&'a str),
    Port(u16),
    Floor(DialectFloor),
    Shared,
    Uid(Owner),
    Gid(Owner),
    DirMode(u16),
    FileMode(u16),
    /// What every share mount does anyway: encrypted (`seal`), at the
    /// machine's floor (`vers=default`).
    Enforced,
}

impl<'a> MountOption<'a> {
    /// The option `element` names.
    ///
    /// There are no setuid programs or device files to restrict, so `nosuid`
    /// and `nodev` are refused rather than taken as no-ops, and nothing
    /// mounted is executable from, so `exec` is refused. A password is never
    /// taken from the command line, where others can read it.
    fn parse(element: &'a str) -> Result<Self, MountError> {
        // A refusal names the key, so one holding an account's password is
        // refused as one before it could be echoed.
        if holds_password(key(element)) {
            return Err(MountError::PasswordGiven);
        }
        let share = |option| Ok(Self::Share(option));
        let bad = || MountError::BadOption(String::from(key(element)));
        match element {
            "ro" => return Ok(Self::ReadOnly(true)),
            "rw" => return Ok(Self::ReadOnly(false)),
            "noexec" => return Ok(Self::NoExec),
            "loop" => return Ok(Self::Loop),
            "shared" => return share(ShareOption::Shared),
            "seal" | "vers=default" => return share(ShareOption::Enforced),
            _ => {}
        }
        let (key, value) = element.split_once('=').ok_or_else(bad)?;
        match key {
            "name" => Ok(Self::Name(value)),
            "password" | "pass" => Err(MountError::PasswordGiven),
            // `mount.cifs`'s spellings name the same.
            "user" | "username" if holds_password(value) => Err(MountError::PasswordGiven),
            "user" | "username" if !value.is_empty() => share(ShareOption::User(value)),
            "domain" | "dom" | "workgroup" => share(ShareOption::Domain(value)),
            "credentials" | "cred" if !value.is_empty() => share(ShareOption::Credentials(value)),
            "port" => share(ShareOption::Port(parse_port(value).ok_or_else(bad)?)),
            "vers" => share(ShareOption::Floor(floor(value).ok_or_else(bad)?)),
            "uid" => share(ShareOption::Uid(owner(value).ok_or_else(bad)?)),
            "gid" => share(ShareOption::Gid(owner(value).ok_or_else(bad)?)),
            "dir_mode" => share(ShareOption::DirMode(mode(value).ok_or_else(bad)?)),
            "file_mode" => share(ShareOption::FileMode(mode(value).ok_or_else(bad)?)),
            _ => Err(bad()),
        }
    }
}

/// The key of the `-o` element `element`, its whole text where it has no
/// value: what a refusal names, as a value may be anything.
fn key(element: &str) -> &str {
    element.split_once('=').map_or(element, |(key, _)| key)
}

/// The dialect floor `value` names, as `mount.cifs` spells a version: the
/// one spelling, its `3.02` and `3.11`, or `3`, any SMB 3 dialect.
fn floor(value: &str) -> Option<DialectFloor> {
    match value {
        "3" => Some(DialectFloor::Smb300),
        "3.02" => Some(DialectFloor::Smb302),
        "3.11" => Some(DialectFloor::Smb311),
        _ => DialectFloor::from_name(value),
    }
}

/// The owner or group `value` names: a number, else a name.
fn owner(value: &str) -> Option<Owner> {
    if value.is_empty() {
        return None;
    }
    let id = parse_decimal(value).and_then(|id| u32::try_from(id).ok());
    Some(id.map_or_else(|| Owner::Name(String::from(value)), Owner::Id))
}

/// The permission bits `value` names, in octal.
fn mode(value: &str) -> Option<u16> {
    match Mode::parse(value) {
        Some(Mode::Octal { bits, .. }) if bits & !FS_PERMISSION_BITS == 0 => {
            u16::try_from(bits).ok()
        }
        _ => None,
    }
}

/// The filesystems a disk image may hold that the `-t` list `list` names,
/// each as the mount table spells it, or `None` for none: a network protocol
/// is no image's filesystem, and an element naming none is passed over, as
/// util-linux tries the next type.
///
/// # Errors
///
/// [`MountError::BadTypes`] for a list naming an empty type.
fn image_formats(list: &str) -> Result<Option<VolumeFsTypes>, MountError> {
    if list.is_empty() {
        return Ok(None);
    }
    let filter = TypeFilter::parse(list, true)?;
    Ok(VolumeFsTypes::of(
        FormatName::ALL
            .into_iter()
            .filter(|format| filter.shows(format.as_str().as_bytes()))
            .filter_map(FormatName::family),
    ))
}

/// The name a `/Storage/NAME` target asks for, or `None` for any other
/// directory.
fn storage_name(target: &str) -> Option<&str> {
    let mut components = target.split('/').filter(|part| !part.is_empty());
    let named = match (
        target.starts_with('/'),
        components.next(),
        components.next(),
    ) {
        (true, Some(catalog), Some(name)) if catalog == STORAGE_CATALOG => name,
        _ => return None,
    };
    components.next().is_none().then_some(named)
}

#[cfg(test)]
mod tests {
    use super::{
        parse, Command, HeldAnswer, Listing, MountRequest, Owner, Presenting, ShareRequest,
        TypeFilter,
    };
    use crate::error::MountError;
    use alloc::string::{String, ToString};
    use tairix_abi::imageattach::ImageAccess;
    use tairix_abi::netshare_ipc::{DialectFloor, ShareHost, SMB_PORT};
    use tairix_abi::volume::ReplayAnswer;
    use tairix_abi::volume::VolumeFsType;
    use tairix_abi::volume::VolumeFsTypes;

    fn image(image: &str) -> MountRequest {
        MountRequest {
            image: String::from(image),
            name: None,
            target: None,
            expects: None,
            access: ImageAccess::WritableWherePossible,
            verbose: false,
        }
    }

    fn mounted(request: MountRequest) -> Command<'static> {
        Command::Mount(request)
    }

    #[test]
    fn no_arguments_lists_the_mount_table() {
        let every = Ok(Command::List(Listing::default()));
        assert_eq!(parse(&[]), every);
        assert_eq!(parse(&["--"]), every);
        assert_eq!(parse(&["-v"]), every, "verbose is no mount option");
        assert_eq!(parse(&["-l"]), every, "the listing carries no labels");
        assert_eq!(parse(&["--show-labels", "-v"]), every);
    }

    /// util-linux's `-t` list: `mount -t affs,iso9660` lists those types,
    /// `-t noaffs,iso9660` every other, and `-t iso9660,noaffs` only
    /// `iso9660`, matched without regard to case.
    #[test]
    fn a_listing_shows_the_types_its_list_names() {
        let listed = |args: &[&str]| match parse(args) {
            Ok(Command::List(Listing { types, held: false })) => {
                ["affs", "ISO9660", "fat32", "none", "smb3"]
                    .into_iter()
                    .filter(|fstype| types.shows(fstype.as_bytes()))
                    .collect::<alloc::vec::Vec<_>>()
            }
            other => panic!("{args:?} is no listing: {other:?}"),
        };
        assert_eq!(listed(&["-t", "affs,iso9660"]), ["affs", "ISO9660"]);
        for share in ["smb", "SMB", "cifs", "smb3"] {
            assert_eq!(
                listed(&["-t", share]),
                ["smb3"],
                "a share's {share} is its type"
            );
        }
        assert!(!listed(&["-t", "nosmb"]).contains(&"smb3"));
        assert_eq!(listed(&["-t", "noaffs,iso9660"]), ["fat32", "none", "smb3"]);
        assert_eq!(listed(&["-tiso9660,noaffs"]), ["ISO9660"]);
        assert_eq!(listed(&["--types=FAT32"]), ["fat32"]);
        assert_eq!(
            listed(&["-t", ""]),
            ["affs", "ISO9660", "fat32", "none", "smb3"]
        );
        for empty in ["affs,", "no", ",affs"] {
            assert_eq!(
                parse(&["-t", empty]),
                Err(MountError::BadTypes(String::from(empty))),
                "{empty}"
            );
        }
    }

    #[test]
    fn one_operand_mounts_an_image_under_its_own_name() {
        assert_eq!(parse(&["wb.adf"]), Ok(mounted(image("wb.adf"))));
    }

    #[test]
    fn a_storage_target_names_the_volume_and_any_other_shows_it_there() {
        let named = |name: &str| MountRequest {
            name: Some(String::from(name)),
            ..image("wb.adf")
        };
        assert_eq!(
            parse(&["wb.adf", "/Storage/workbench"]),
            Ok(mounted(named("workbench")))
        );
        assert_eq!(
            parse(&["wb.adf", "/Storage/workbench/"]),
            Ok(mounted(named("workbench")))
        );
        for elsewhere in [
            "/Users/ada/Home/wb",
            "/Storage",
            "/Storage/a/b",
            "wb",
            "Storage/wb",
        ] {
            assert_eq!(
                parse(&["wb.adf", elsewhere]),
                Ok(mounted(MountRequest {
                    target: Some(String::from(elsewhere)),
                    ..image("wb.adf")
                })),
                "{elsewhere}"
            );
        }
    }

    #[test]
    fn every_option_parses() {
        assert_eq!(
            parse(&[
                "-rv",
                "-t",
                "affs",
                "-o",
                "loop,noexec,name=workbench",
                "wb.adf",
            ]),
            Ok(mounted(MountRequest {
                name: Some(String::from("workbench")),
                expects: only(VolumeFsType::Affs),
                access: ImageAccess::ReadOnly,
                verbose: true,
                ..image("wb.adf")
            }))
        );
        assert_eq!(
            parse(&["--types=iso9660", "--verbose", "--read-only", "disc.iso"]),
            Ok(mounted(MountRequest {
                expects: only(VolumeFsType::Iso9660),
                access: ImageAccess::ReadOnly,
                verbose: true,
                ..image("disc.iso")
            }))
        );
    }

    #[test]
    fn the_last_of_read_only_and_read_write_wins_and_w_never_falls_back() {
        let access = |args: &[&str]| match parse(args) {
            Ok(Command::Mount(request)) => request.access,
            other => panic!("{other:?}"),
        };
        assert_eq!(access(&["i"]), ImageAccess::WritableWherePossible);
        assert_eq!(
            access(&["-o", "rw", "i"]),
            ImageAccess::WritableWherePossible
        );
        assert_eq!(access(&["-r", "i"]), ImageAccess::ReadOnly);
        assert_eq!(access(&["-r", "-w", "i"]), ImageAccess::Writable);
        assert_eq!(access(&["-r", "--rw", "i"]), ImageAccess::Writable);
        assert_eq!(access(&["-w", "-o", "rw,ro", "i"]), ImageAccess::ReadOnly);
        assert_eq!(
            access(&["-o", "ro", "--read-write", "i"]),
            ImageAccess::Writable
        );
        assert_eq!(
            access(&["-w", "-o", "ro", "-o", "rw", "i"]),
            ImageAccess::Writable,
            "-w stays what it says once read-write wins again"
        );
        for taken_back in [
            &["-w", "-r", "-o", "rw", "i"][..],
            &["--rw", "--read-only", "-o", "rw", "i"],
        ] {
            assert_eq!(
                access(taken_back),
                ImageAccess::WritableWherePossible,
                "{taken_back:?}: a later -r takes -w back"
            );
        }
    }

    /// The set holding only `fstype`.
    fn only(fstype: VolumeFsType) -> Option<VolumeFsTypes> {
        VolumeFsTypes::of([fstype])
    }

    fn expects(list: &str) -> Option<VolumeFsTypes> {
        match parse(&["-t", list, "i"]) {
            Ok(Command::Mount(request)) => request.expects,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn every_generation_of_a_format_asks_for_its_family() {
        assert_eq!(expects("ext2"), only(VolumeFsType::Ext4));
        assert_eq!(expects("adfs"), only(VolumeFsType::Adfs));
        assert_eq!(expects("fat32"), only(VolumeFsType::Fat32));
        assert_eq!(expects("auto"), None, "whatever it holds");
    }

    /// util-linux's `mount -t udf,iso9660` mounts what the image holds of
    /// those, and `-t noudf` anything else; a type no image holds is passed
    /// over, and a list naming none is an unknown type.
    #[test]
    fn a_mount_takes_a_util_linux_type_list() {
        use VolumeFsType::{
            Adfs, Affs, ArcFs, Bzip2, Dfs, Ext4, Fat32, Gzip, Iso9660, Rar, Spark, Squash, Tar,
            Udf, Zip, ARXFS,
        };
        assert_eq!(expects("udf,iso9660"), VolumeFsTypes::of([Udf, Iso9660]));
        // Every type a disk image or an archive holds but UDF.
        assert_eq!(
            expects("noudf"),
            VolumeFsTypes::of([
                ARXFS, Ext4, Fat32, Iso9660, Adfs, Affs, Zip, Tar, Gzip, Bzip2, Spark, ArcFs, Rar,
                Dfs, Squash,
            ])
        );
        assert_eq!(expects("dfs"), only(Dfs));
        assert_eq!(expects("squash"), only(Squash));
        assert_eq!(
            expects("tar.gz,gzip"),
            only(Gzip),
            "a compressed tar is its stream's family"
        );
        assert_eq!(expects("rar"), only(Rar));
        assert_eq!(expects("udf,noiso9660"), only(Udf));
        assert_eq!(expects("vfat,iso9660"), only(Iso9660));
        for none in ["vfat,nosmb3", "ISO9660", "Udf,AFFS"] {
            assert_eq!(
                parse(&["-t", none, "i"]),
                Err(MountError::UnknownType {
                    image: String::from("i"),
                    name: String::from(none),
                }),
                "{none}: as spelled, as the kernel names a type"
            );
        }
        assert_eq!(
            parse(&["-t", "udf,,iso9660", "i"]),
            Err(MountError::BadTypes(String::from("udf,,iso9660")))
        );
    }

    #[test]
    fn help_wins_immediately() {
        for help in [
            &["-h"][..],
            &["-?"],
            &["--help"],
            &["-r", "--help", "a", "b", "c"],
        ] {
            assert_eq!(parse(help), Ok(Command::Help), "{help:?}");
        }
    }

    #[test]
    fn options_with_nothing_to_mount_and_too_many_operands_are_usage() {
        assert_eq!(parse(&["-r"]), Err(MountError::Usage));
        assert_eq!(parse(&["-w", "-t", "affs"]), Err(MountError::Usage));
        assert_eq!(parse(&["-o", "ro"]), Err(MountError::Usage));
        assert_eq!(parse(&["a", "b", "c"]), Err(MountError::Usage));
    }

    #[test]
    fn two_different_names_are_usage_and_the_same_one_twice_is_not() {
        assert_eq!(
            parse(&["-o", "name=one", "i", "/Storage/two"]),
            Err(MountError::Usage)
        );
        assert_eq!(
            parse(&["-o", "name=one", "i", "/Storage/one"]),
            Ok(mounted(MountRequest {
                name: Some(String::from("one")),
                ..image("i")
            }))
        );
    }

    #[test]
    fn a_name_no_volume_may_take_is_refused() {
        for bad in ["Workbench", "-wb", "a/b", ""] {
            let asked = alloc::format!("name={bad}");
            assert_eq!(
                parse(&["-o", &asked, "i"]),
                Err(MountError::BadName(String::from(bad))),
                "{bad:?}"
            );
        }
        assert_eq!(
            parse(&["i", "/Storage/Work.bench"]),
            Err(MountError::BadName(String::from("Work.bench")))
        );
    }

    #[test]
    fn a_bad_option_value_is_bad_option_naming_its_key() {
        for (bad, key) in [
            ("", ""),
            ("weird", "weird"),
            ("ro,,noexec", ""),
            ("exec", "exec"),
            ("nosuid", "nosuid"),
            ("nodev", "nodev"),
            ("name", "name"),
        ] {
            assert_eq!(
                parse(&["-o", bad, "i"]),
                Err(MountError::BadOption(String::from(key))),
                "{bad:?}"
            );
        }
        let refused = parse(&["-o", "ro,uid=unheard-of-value,weird=hunter2", "//h/s"]);
        assert_eq!(refused, Err(MountError::BadOption(String::from("weird"))));
        let said = refused.err().map(|refused| refused.to_string());
        assert_eq!(said.as_deref(), Some("invalid mount option 'weird'"));
        for typed in ["ada%hunter2", "ada%hunter2=x"] {
            assert_eq!(
                parse(&["-o", typed, "//h/s"]),
                Err(MountError::PasswordGiven),
                "an account's password is never echoed back: {typed}"
            );
        }
    }

    #[test]
    fn a_type_no_disk_image_holds_is_an_unknown_filesystem_type() {
        for bad in ["", "nfs", "vfat", "ISO9660"] {
            let unknown = Err(MountError::UnknownType {
                image: String::from("i"),
                name: String::from(bad),
            });
            assert_eq!(parse(&["-t", bad, "i"]), unknown, "{bad:?}");
            let long = alloc::format!("--types={bad}");
            assert_eq!(parse(&[&long, "i"]), unknown, "{bad:?}");
        }
        let unknown = parse(&["-t", "vfat", "stick.img"]).expect_err("refused");
        assert_eq!(
            unknown.to_string(),
            "stick.img: unknown filesystem type 'vfat'."
        );
        assert_eq!(unknown.status(), 32, "a mount that failed, as util-linux's");
        assert!(
            !unknown.misused(),
            "a sentence alone, with no hint to --help"
        );
        assert!(parse(&["-o", "weird", "i"]).expect_err("refused").misused());
    }

    /// GNU 9.4's words for each refusal.
    fn refused(args: &[&str]) -> String {
        parse(args).expect_err("refused").to_string()
    }

    #[test]
    fn a_refused_option_is_worded_as_getopt_words_it() {
        assert_eq!(refused(&["-x", "a"]), "invalid option -- 'x'");
        assert_eq!(refused(&["--frob", "a"]), "unrecognized option '--frob'");
        assert_eq!(refused(&["-t"]), "option requires an argument -- 't'");
        assert_eq!(refused(&["a", "-o"]), "option requires an argument -- 'o'");
        assert_eq!(
            refused(&["--types"]),
            "option '--types' requires an argument"
        );
        assert_eq!(
            refused(&["--read-only=1", "a"]),
            "option '--read-only' doesn't allow an argument"
        );
        // An option it does not know, or cannot tell, whose argument holds a
        // password is refused as the password, never echoed.
        for args in [&["--opitons=user=ada%pw", "a"][..], &["--re=ada%pw", "a"]] {
            assert_eq!(parse(args), Err(MountError::PasswordGiven), "{args:?}");
        }
    }

    /// `getopt_long` reads `mount --read-o --ty=affs` as
    /// `mount --read-only --types=affs`, and `--r` as ambiguous.
    #[test]
    fn a_long_option_may_be_abbreviated() {
        assert_eq!(
            parse(&["--read-o", "--ty=affs", "i"]),
            Ok(mounted(MountRequest {
                expects: only(VolumeFsType::Affs),
                access: ImageAccess::ReadOnly,
                ..image("i")
            }))
        );
        assert_eq!(parse(&["--he"]), Ok(Command::Help));
        assert!(refused(&["--r", "i"]).contains("ambiguous"));
    }

    /// `--list-held` lists only the volumes holding writes, by any
    /// unambiguous prefix, and takes no operand or mount option beside it.
    #[test]
    fn list_held_lists_only_the_volumes_holding_writes() {
        let held = Ok(Command::List(Listing {
            types: TypeFilter::default(),
            held: true,
        }));
        assert_eq!(parse(&["--list-held"]), held);
        assert_eq!(parse(&["--list", "-v"]), held, "by any unambiguous prefix");
        for usage in [
            &["--list-held", "i"][..],
            &["--list-held", "-r"],
            &["--list-held", "--replay-held", "usb1"],
        ] {
            assert_eq!(parse(usage), Err(MountError::Usage), "{usage:?}");
        }
    }

    /// `--replay-held` and `--discard-held` answer for one named volume, by
    /// any unambiguous prefix, and are refused beside a second answer, an
    /// operand, a mount option, a type list, or with an empty name.
    #[test]
    fn a_held_answer_names_one_volume_and_nothing_else() {
        let answered = |name: &str,
                        answer: ReplayAnswer,
                        verbose: bool|
         -> Result<Command<'static>, MountError> {
            Ok(Command::Answer(HeldAnswer {
                name: String::from(name),
                answer,
                verbose,
            }))
        };
        assert_eq!(
            parse(&["--replay-held", "usb1"]),
            answered("usb1", ReplayAnswer::Write, false)
        );
        assert_eq!(
            parse(&["--discard-held=/Storage/usb1", "-v"]),
            answered("/Storage/usb1", ReplayAnswer::Discard, true)
        );
        assert_eq!(
            parse(&["--rep", "usb1"]),
            answered("usb1", ReplayAnswer::Write, false)
        );
        assert_eq!(
            parse(&["--d", "usb1"]),
            answered("usb1", ReplayAnswer::Discard, false)
        );
        for usage in [
            &["--replay-held", "usb1", "--discard-held", "usb1"][..],
            &["--replay-held", "a", "--replay-held", "b"],
            &["--replay-held", "usb1", "image.adf"],
            &["--replay-held", "usb1", "-r"],
            &["--discard-held", "usb1", "-t", "fat32"],
            &["--discard-held", ""],
        ] {
            assert_eq!(parse(usage), Err(MountError::Usage), "{usage:?}");
        }
        assert_eq!(
            refused(&["--replay-held"]),
            "option '--replay-held' requires an argument"
        );
        assert!(refused(&["--re", "usb1"]).contains("ambiguous"));
    }

    #[test]
    fn double_dash_protects_a_dash_named_operand() {
        assert_eq!(
            parse(&["--", "-weird.adf"]),
            Ok(mounted(image("-weird.adf")))
        );
    }

    fn share<'a>(source: &'a str, host: &'a str, share: &'a str) -> ShareRequest<'a> {
        ShareRequest {
            source,
            host: ShareHost::parse(host).expect("a host"),
            share,
            port: SMB_PORT,
            floor: DialectFloor::default(),
            user: None,
            domain: None,
            credentials: None,
            name: None,
            target: None,
            access: ImageAccess::WritableWherePossible,
            presenting: Presenting::Private,
            verbose: false,
        }
    }

    fn shared<'a>(args: &'a [&'a str]) -> ShareRequest<'a> {
        match parse(args) {
            Ok(Command::Share(request)) => request,
            other => panic!("{args:?} is no share mount: {other:?}"),
        }
    }

    #[test]
    fn a_share_operand_mounts_the_share() {
        let photos = share("//office/photos", "office", "photos");
        assert_eq!(
            parse(&["//office/photos"]),
            Ok(Command::Share(photos.clone()))
        );
        assert_eq!(shared(&["-t", "smb", "//office/photos"]), photos);
        assert_eq!(shared(&["-t", "smb3", "//office/photos"]), photos);
        assert_eq!(shared(&["-t", "auto", "//office/photos"]), photos);
        assert_eq!(
            shared(&["-t", "smb", "--", "//office/photos/"]).share,
            "photos",
            "one trailing slash allowed"
        );
        let linked = shared(&["//[fe80::1%eth0]/photos"]);
        assert_eq!(linked.host.name, "fe80::1");
        assert!(linked.host.address.is_some() && linked.host.interface.is_some());
        assert_eq!(
            shared(&["-rv", "//office/photos"]),
            ShareRequest {
                access: ImageAccess::ReadOnly,
                verbose: true,
                ..photos.clone()
            }
        );
    }

    #[test]
    fn a_share_is_placed_as_an_image_is() {
        let photos = share("//office/photos", "office", "photos");
        assert_eq!(
            shared(&["//office/photos", "/Storage/work"]),
            ShareRequest {
                name: Some(String::from("work")),
                ..photos.clone()
            }
        );
        assert_eq!(
            shared(&["-o", "name=work", "//office/photos"])
                .name
                .as_deref(),
            Some("work")
        );
        assert_eq!(
            shared(&["//office/photos", "/Users/ada/mnt"])
                .target
                .as_deref(),
            Some("/Users/ada/mnt")
        );
        assert_eq!(
            parse(&["-o", "name=one", "//office/photos", "/Storage/two"]),
            Err(MountError::Usage)
        );
        assert_eq!(
            parse(&["-o", "name=Not A Name", "//office/photos"]),
            Err(MountError::BadName(String::from("Not A Name")))
        );
    }

    #[test]
    fn a_shares_options_name_its_account_endpoint_and_presentation() {
        let asked = shared(&[
            "-o",
            "user=OFFICE\\ada,domain=OFFICE,credentials=/Users/ada/.smb,port=4450,vers=3.1.1",
            "//office/photos",
        ]);
        assert_eq!(asked.user, Some("OFFICE\\ada"));
        assert_eq!(asked.domain, Some("OFFICE"));
        assert_eq!(asked.credentials, Some("/Users/ada/.smb"));
        assert_eq!(asked.port, 4450);
        assert_eq!(asked.floor, DialectFloor::Smb311);
        // `mount.cifs`'s spellings name the same, and its statements of what
        // every share mount does are taken as said.
        let cifs = shared(&[
            "-t",
            "cifs",
            "-o",
            "username=ada,workgroup=OFFICE,cred=/Users/ada/.smb,seal,vers=default",
            "//office/photos",
        ]);
        assert_eq!(cifs.user, Some("ada"));
        assert_eq!(cifs.domain, Some("OFFICE"));
        assert_eq!(cifs.credentials, Some("/Users/ada/.smb"));
        assert_eq!(cifs.floor, shared(&["//office/photos"]).floor);
        assert_eq!(
            shared(&["-o", "dom=OFFICE", "//o/p"]).domain,
            Some("OFFICE")
        );
        for (written, floor) in [
            ("3", DialectFloor::Smb300),
            ("3.0", DialectFloor::Smb300),
            ("3.0.2", DialectFloor::Smb302),
            ("3.02", DialectFloor::Smb302),
            ("3.11", DialectFloor::Smb311),
        ] {
            let option = alloc::format!("vers={written}");
            assert_eq!(shared(&["-o", &option, "//o/p"]).floor, floor, "{written}");
        }
        assert_eq!(
            shared(&["-o", "shared", "//o/p"]).presenting,
            Presenting::Shared
        );
        assert_eq!(
            shared(&["-o", "uid=ada,gid=100,dir_mode=0750,file_mode=640", "//o/p"]).presenting,
            Presenting::Explicit {
                uid: Some(Owner::Name(String::from("ada"))),
                gid: Some(Owner::Id(100)),
                dir_mode: Some(0o750),
                file_mode: Some(0o640),
            }
        );
        assert_eq!(
            shared(&["-o", "file_mode=600", "//o/p"]).presenting,
            Presenting::Explicit {
                uid: None,
                gid: None,
                dir_mode: None,
                file_mode: Some(0o600),
            },
            "each part not asked is the private presentation's"
        );
        assert_eq!(shared(&["-o", "domain=", "//o/p"]).domain, Some(""));
    }

    #[test]
    fn a_password_is_never_taken_from_the_command_line() {
        for options in [
            "password=hunter2",
            "pass=hunter2",
            "user=ada%hunter2",
            "username=ada%hunter2",
        ] {
            assert_eq!(
                parse(&["-o", options, "//office/photos"]),
                Err(MountError::PasswordGiven),
                "{options}"
            );
        }
    }

    #[test]
    fn a_share_option_out_of_shape_is_refused() {
        for (options, key) in [
            ("port=0", "port"),
            ("port=65536", "port"),
            ("port=x", "port"),
            ("vers=2.1", "vers"),
            ("vers=3.1", "vers"),
            ("vers=4", "vers"),
            ("user=", "user"),
            ("username=", "username"),
            ("credentials=", "credentials"),
            ("uid=", "uid"),
            ("dir_mode=8", "dir_mode"),
            ("file_mode=1777", "file_mode"),
            ("file_mode=", "file_mode"),
            ("shared,uid=1000", "shared"),
            ("loop", "loop"),
        ] {
            assert_eq!(
                parse(&["-o", options, "//office/photos"]),
                Err(MountError::BadOption(String::from(key))),
                "{options}"
            );
        }
        assert_eq!(
            parse(&["-o", "ro,dom=OFFICE,user=ada", "disk.adf"]),
            Err(MountError::BadOption(String::from("dom"))),
            "a share's option beside an image, named as written"
        );
        for (options, key) in [("seal", "seal"), ("ro,vers=default", "vers")] {
            assert_eq!(
                parse(&["-o", options, "disk.adf"]),
                Err(MountError::BadOption(String::from(key))),
                "what only a share does is no option for an image: {options}"
            );
        }
        assert_eq!(parse(&["-o", "user=ada"]), Err(MountError::Usage));
    }

    #[test]
    fn a_share_operand_naming_no_share_is_refused() {
        for source in ["//office", "//office/", "//office/a/b", "//[fe80::1]/s"] {
            assert_eq!(
                parse(&[source]),
                Err(MountError::BadShare(String::from(source))),
                "{source}"
            );
        }
        assert_eq!(
            parse(&["-t", "smb", "disk.adf"]),
            Err(MountError::BadShare(String::from("disk.adf"))),
            "a share's type names a share"
        );
        for list in ["affs", "", "nosmb", "nosmb3", "nosmb,nosmb3", "udf,nosmb"] {
            assert_eq!(
                parse(&["-t", list, "//office/photos"]),
                Err(MountError::UnknownType {
                    image: String::from("//office/photos"),
                    name: String::from(list),
                }),
                "{list:?} admits no share"
            );
        }
        assert_eq!(
            parse(&["-t", "vfat,smb3", "i"]),
            Err(MountError::BadShare(String::from("i"))),
            "a list naming a share's type asks for a share"
        );
    }

    #[test]
    fn a_list_excluding_types_names_no_share() {
        assert_eq!(
            shared(&["-t", "noudf", "//office/photos"]).share,
            "photos",
            "it admits one a // operand names"
        );
        assert!(
            matches!(parse(&["-t", "noudf", "i"]), Ok(Command::Mount(_))),
            "and asks for none"
        );
    }
}
