//! The window-channel IPC protocol (`plans/APPWIN.md` AW2): the reserved
//! rendezvous the desktop session binds and the fixed-width, fail-closed
//! requests an application presents its windows through.
//!
//! The transport reuses the display-service zero-copy shape: an app
//! `shm_create`s a region holding its window frames, hands the session the
//! endpoint-directed `shm_grant` handle once (`Create`), and thereafter
//! presents by **frame index** plus a damage rectangle (`Present`) — no
//! pixel bytes ever cross the IPC. A frame holds premultiplied pixels in the
//! channel order its mode names, and the session clamps each colour channel to
//! its pixel's alpha on the way in rather than trusting the app to have kept
//! that invariant. The session keys every window to the
//! kernel-attested identity of the task that created it (`call_peer_origin`),
//! never to anything claimed on the wire, so one app can never present or
//! close another's window.
//!
//! Input travels the other way: the session encodes each routed event as a
//! fixed-width [`WindowEvent`] and sends it to the owning app's own event
//! endpoint (named in `Create`), where the app parks until one arrives.
//! Events are advisory data about the app's own windows; they carry no
//! ambient authority and no secret. The one authority-adjacent field — the
//! [`WindowEvent::FilePicked`] delegation handle — is owner-bound
//! kernel-side (it redeems only when presented by the task it was minted
//! to, `fd_redeem`), so the number is useless to any observer or forger;
//! an app still accepts events only from the session identity its connect
//! named.
//!
//! Requests are the fixed-width [`WindowRequest`]. `Connect` answers the
//! desktop, the session's identity and the caller's [`ObjectIds`]
//! ([`encode_connect_reply`] / [`decode_connect_reply`]); everything the
//! caller creates is named from that range, so a create or an open answers
//! with the shared status frame ([`crate::reply::encode_status_reply`] /
//! [`crate::reply::decode_status_reply`]), as `Present` and `Close` do.
//! Every decode fails closed: an
//! unknown magic, version, operation, format, an out-of-bounds frame
//! count, an empty damage rectangle, a malformed title, a minimum client
//! size declared by a window that cannot be resized, a request frame that
//! is not exactly as long as its operation, or a dirty reserved field
//! refuses rather than guessing.

use core::cmp::Ordering;

use crate::bounded_text::{BoundedText, WideText};
use crate::desktop::DesktopInfo;
use crate::driver::display::{DamageList, DamageRect, DisplayFormat, MAX_DAMAGE_RECTS, NO_RECT};
use crate::fs::{DocumentStamp, Filetype};
use crate::input::KeyInput;
use crate::input::Modifiers;
use crate::input::PointerButtonCode;
use crate::le::{put_i32, put_u16, put_u32, put_u64, read_i32, read_u16, read_u32, read_u64};
use crate::touch::PinchPhase;
use crate::{Errno, ProcId};

mod alert;
mod chain;
mod guestdrag;
mod hosted;
mod lent;
mod symbol;
mod task;

pub use chain::{MenuAnchor, MenuChild, MenuOwner};

pub use guestdrag::{
    DragArea, DragFollow, DragSpot, HostedDrag, HostedDragLook, HostedDragOver,
    HOSTED_DRAG_PICTURE_MAX_SIDE,
};
pub use hosted::{
    HostedPicture, HostedSlot, SlotPress, HOSTED_SLOTS_MAX, HOSTED_SLOT_PICTURE_MAX_SIDE,
};
pub use lent::{
    decode_lent_regions_reply, encode_lent_regions_reply, LentRegions, WINDOW_LENT_REPLY_LEN,
    WINDOW_LENT_REQUEST_MAX,
};
pub use symbol::AppMenuSymbol;

pub use alert::{
    AlertButton, AlertButtonRole, AlertDetail, AlertHeadline, AlertLabel, AlertOutcome,
    AlertSeverity, AlertSpec, ALERT_DETAIL_MAX, ALERT_HEADLINE_MAX, ALERT_LABEL_MAX,
    ALERT_MAX_BUTTONS, ALERT_MAX_OPEN,
};
pub use task::{
    decode_authorised_output_reply, encode_authorised_output_reply, AuthorisedOutcome, SystemTask,
    WINDOW_AUTHORISED_OUTPUT_REPLY_MAX,
};

/// Reserved well-known call-endpoint id of the desktop session's window
/// service (`"WI"` ASCII hex-spelled prefix, mirroring
/// [`crate::seat::SEATMGR_ENDPOINT`]'s convention). Like the
/// notification and Switchboard tray-summary rendezvous it is
/// **seat-scoped** ([`crate::ipc::is_reserved_endpoint`],
/// [`crate::ipc::is_seat_scoped_endpoint`]): the kernel binds it only
/// under the caller's kernel-attested **live seat lease** — the desktop
/// session that owns the seat serves the windows shown on it, and
/// nothing else may. A squatter claiming the rendezvous first would
/// receive every app's shared-surface grants and could feed apps
/// fabricated input events, so an unentitled bind fails closed.
pub const WINDOW_ENDPOINT: u64 = 0x5749_1001;

/// High tag of an application's event-mailbox endpoint id
/// ([`event_endpoint_for`]).
const EVENT_ENDPOINT_TAG: u64 = 0xE117_0000_0000_0000;

/// The event-mailbox endpoint id an application binds for its window
/// events: its kernel task id under a fixed high tag, so every instance
/// binds a distinct, collision-free, non-reserved id and no two can disagree
/// about the id space. A pid is bounded to [`crate::PID_MAX`] precisely so it
/// fits beneath the tag. The mailbox is owner-only to receive and every
/// message carries its sender's kernel-attested origin, so the id needs no
/// secrecy.
#[must_use]
pub const fn event_endpoint_for(pid: u64) -> u64 {
    EVENT_ENDPOINT_TAG | (pid & crate::PID_MAX)
}

/// Whether `endpoint` is an id [`event_endpoint_for`] derives.
#[must_use]
pub const fn is_event_endpoint(endpoint: u64) -> bool {
    endpoint & !crate::PID_MAX == EVENT_ENDPOINT_TAG
}

/// Magic number identifying a window-channel request (`"WIN1"`
/// little-endian).
pub const WINDOW_REQUEST_MAGIC: u32 = u32::from_le_bytes(*b"WIN1");

/// Magic number identifying a window-channel event (`"WEV1"`
/// little-endian).
pub const WINDOW_EVENT_MAGIC: u32 = u32::from_le_bytes(*b"WEV1");

/// The `window-v1` protocol version.
pub const WINDOW_VERSION_V1: u16 = 1;

/// Most frames one `Create` may lay out in its shared region. A validation
/// bound, not a capacity: three frames keep a client drawing while one is on
/// show and one waits to be, and anything beyond four buys no latency while
/// letting a hostile app reserve unbounded pinned memory. Deliberately its own
/// constant — the display protocol's bound merely coincides today and the two
/// may diverge.
pub const WINDOW_MAX_FRAMES: u32 = 4;

/// Maximum request, in bytes, the [`WINDOW_ENDPOINT`] accepts: the longest
/// [`WindowRequest`] any operation encodes to.
///
/// A ceiling for the receive buffer, not the shape of a request — each
/// operation sends only its own [`WindowRequest::wire_len`] bytes.
pub const WINDOW_MAX_REQUEST: usize = WindowRequest::MAX_WIRE_LEN;

/// Maximum encoded length, in bytes, of a window title.
pub const WINDOW_TITLE_MAX: usize = 64;

/// Maximum encoded length, in bytes, of a tooltip's text
/// ([`WindowRequest::SetTooltip`]).
///
/// A tooltip is one short line explaining the affordance under the pointer,
/// so this is a validation bound on untrusted display text rather than a
/// capacity: an application with more to say has a window to say it in, and
/// a plate the width of the screen is not a tooltip.
pub const TOOLTIP_TEXT_MAX: usize = 96;

/// Most picks one application may have open at once
/// ([`WindowRequest::PickFile`]), one of them at most a folder's.
///
/// A containment bound, as [`ALERT_MAX_OPEN`] is: no application may stack
/// pickers on the user faster than they can be answered, and everything its
/// picks may hand it can be pending to it at once.
pub const PICK_MAX_OPEN: usize = 4;

/// Most documents-folder requests one application may have unanswered at
/// once ([`WindowRequest::RequestDocumentsFolder`]): each is answered with one
/// delegation.
pub const DOCUMENTS_FOLDER_MAX_OPEN: usize = 1;

/// Most files one folder pick delegates ([`PickPurpose::Folder`]).
///
/// Every file is delegated before the pick concludes, and each of the
/// application's other picks and its documents folder may be handing it one
/// more, so the bound is what one grantor may hold pending to one recipient
/// less those: a folder is what a listener or a viewer opens at once — an
/// album, a set of pictures — and the files past it are left out with their
/// number stated.
pub const WINDOW_FOLDER_PICK_MAX: usize =
    crate::FD_GRANT_PENDING_MAX - PICK_MAX_OPEN - DOCUMENTS_FOLDER_MAX_OPEN;

// A folder pick, every other pick its application may have open and its
// documents folder fit what the desktop may hold pending to it, so no
// delegation a conclusion states is refused.
const _: () = assert!(
    WINDOW_FOLDER_PICK_MAX + PICK_MAX_OPEN + DOCUMENTS_FOLDER_MAX_OPEN
        <= crate::FD_GRANT_PENDING_MAX
);

/// Most open targets one application may have queued for it at once
/// ([`WindowRequest::TakeOpenTarget`]).
///
/// A containment bound, not a capacity: it caps what a burst of relaunches
/// can make the session hold on one application's behalf while that
/// application is not draining. Reaching it refuses the newest target with
/// the refusal stated, rather than dropping one silently or growing without
/// bound.
pub const WINDOW_MAX_OPEN_TARGETS: usize = 8;

/// The document a [`WindowRequest::HandOverLaunch`] hands to a live
/// instance: what to call it, and a one-shot delegation of the caller's own
/// read access to it.
///
/// The name is carried because the authority does not identify the file: a
/// delegation is byte access to a path the recipient never learns, so
/// without it a viewer could not title its window with what the user just
/// opened. It is display text, never a path to open.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct HandOverDocument {
    /// The document's own file name, for a title. Empty when unknown.
    pub name: DocumentName,
    /// The `fd_grant` handle the caller minted **to the session**, from a
    /// descriptor it opened itself; zero is no handle, and on the wire means
    /// no document.
    pub grant: core::num::NonZeroU64,
    /// Whether that descriptor is open read-write, so the session relays it
    /// with the grantor's own reach rather than read-only. The kernel refuses
    /// a relay whose claim is false, so a wrong claim fails the hand-over
    /// rather than widening anything.
    pub writable: bool,
}

/// A place inside an application, as a [`WindowRequest::HandOverLaunch`]
/// hands one to its live instance and an [`OpenTarget::Pane`] delivers it.
pub type PaneName = BoundedText<1, WINDOW_PANE_NAME_MAX>;

/// What a [`WindowRequest::HandOverLaunch`] hands a bundle's live instance.
// A document carries its name inline, so boxing it would force an allocation
// into an ABI decode type; a target lives only as long as its request.
#[allow(clippy::large_enum_variant)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum HandOverTarget {
    /// Nothing: the instance is asked for its icon-bar default.
    Bare,
    /// A document the caller opened.
    Document(HandOverDocument),
    /// A place inside the application, which a fresh instance takes as its
    /// one operand instead.
    Pane(PaneName),
    /// A RISC OS application folder the caller opened, to be run by the
    /// bundle claiming RISC OS applications.
    Application(HandOverApplication),
    /// A document the caller opened, to be opened with the RISC OS
    /// application the session's registry keeps under `application`, which
    /// the session answered the caller ([`WindowRequest::QueryRiscOsApplications`]).
    RegisteredDocument {
        /// The document.
        document: HandOverDocument,
        /// The registry's key for the application.
        application: core::num::NonZeroU32,
    },
}

/// What became of a [`WindowRequest::HandOverLaunch`].
///
/// "Not running" is an answer, not a refusal: it is the honest report that
/// there was no live instance to reach, and it is what tells a launcher to
/// start the bundle itself.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum HandOverOutcome {
    /// A live instance took the hand-over.
    Reached,
    /// The bundle has no live instance; the caller launches it itself.
    NotRunning,
    /// The bundle had no live instance, so the session started one holding
    /// the target for it: a target only the session can give a fresh
    /// instance, a folder or what its registry adds, is never left to the
    /// caller.
    Started,
}

/// Longest bundle entry-point path a [`WindowRequest::HandOverLaunch`] may
/// name, in bytes.
///
/// A fixed validation bound on untrusted input, and **derived** rather than
/// picked: whatever is left of the widest frame the channel already carries
/// once the hand-over's own fields and the widest document name are taken
/// out. A request is a fixed-width `Copy` frame whose size is its widest
/// variant's, and a `Present` is built in one on every composited frame, so
/// an operation that widened that bound would inflate the hot path with it —
/// while a bundle's `Run` path needs nothing like the filesystem's whole
/// [`crate::FS_PATH_MAX`]: it is a program-store prefix, the directories the
/// bundle is filed under, and `<Name>.app/Run`. A longer path is refused
/// with its reason stated and the caller launches the bundle itself, so an
/// absurdly-deep bundle loses the single-instance funnel and nothing else.
pub const HAND_OVER_RUN_PATH_MAX: usize =
    OPEN_MENU_MAX_WIRE_LEN - HAND_OVER_PATH_OFFSET - crate::FS_NAME_MAX;

/// A bundle entry-point path a [`WindowRequest::HandOverLaunch`] names, at
/// most [`HAND_OVER_RUN_PATH_MAX`] bytes of well-formed UTF-8 with no
/// control characters.
///
/// Validated like a window title because it crosses into the session's own
/// diagnostics and log, where an embedded control character would corrupt a
/// line a reader has to trust.
pub type BundleRunPath = WideText<1, HAND_OVER_RUN_PATH_MAX, false>;

/// A document's own file name, at most [`crate::FS_NAME_MAX`] bytes.
///
/// A leaf name rather than a path — what a window is titled with — so it
/// carries the filesystem's component bound. Empty is legitimate: a
/// hand-over may know the authority without knowing the name.
pub type DocumentName = BoundedText<0, { crate::FS_NAME_MAX }>;

/// A RISC OS application folder's own name, at most [`crate::FS_NAME_MAX`]
/// bytes and never empty: what RISC OS runs it as.
pub type ApplicationName = BoundedText<1, { crate::FS_NAME_MAX }>;

/// The RISC OS application folder a [`WindowRequest::HandOverLaunch`] hands
/// over: its name, and a one-shot delegation of the caller's access confined
/// beneath it (`GRANT_SUBTREE`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct HandOverApplication {
    /// The folder's own name.
    pub name: ApplicationName,
    /// The `fd_grant` handle the caller minted **to the session**, as a
    /// [`HandOverDocument`]'s is.
    pub grant: core::num::NonZeroU64,
    /// Whether the folder may be written beneath, as a
    /// [`HandOverDocument`]'s `writable` says of a document.
    pub writable: bool,
}

/// Why an application's documents folder was not granted
/// ([`WindowEvent::DocumentsFolderRefused`]).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DocumentsRefusal {
    /// A folder of that name is there that the desktop did not make for this
    /// application: the user's own, or another application's.
    NotTheirs,
    /// Something other than a folder is at that name, a link among them.
    NotAFolder,
    /// The user's documents could not be reached or the folder made there.
    Unavailable,
}

impl DocumentsRefusal {
    const fn to_wire(self) -> u8 {
        match self {
            Self::NotTheirs => 1,
            Self::NotAFolder => 2,
            Self::Unavailable => 3,
        }
    }

    const fn from_wire(byte: u8) -> Result<Self, Errno> {
        match byte {
            1 => Ok(Self::NotTheirs),
            2 => Ok(Self::NotAFolder),
            3 => Ok(Self::Unavailable),
            _ => Err(Errno::OutOfRange),
        }
    }
}

/// What a [`WindowRequest::PickFile`] asks the user to choose.
// Boxing the suggested name would force an allocation into an ABI decode type
// and drop `Copy`; a purpose lives only as long as the request carrying it.
#[allow(clippy::large_enum_variant)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PickPurpose {
    /// An existing file to open: delegated read-write to an application whose
    /// signed manifest declares it edits documents, where the user may write
    /// the file, and read-only otherwise.
    Open,
    /// An existing file to read into a document — a picture placed in a
    /// drawing: delegated read-only whatever the requester's manifest says,
    /// since what it reads in is the document's to keep, never the file's to
    /// change.
    Import,
    /// A folder whose files to open: each regular file directly in it whose
    /// content type the requester's signed manifest associates, delegated
    /// read-only in name order, at most [`WINDOW_FOLDER_PICK_MAX`] of them.
    /// The application never holds the folder itself.
    Folder,
    /// A folder handed over whole: delegated as a directory capability
    /// confined beneath itself, every call made through it acting as the
    /// user. It may change what the folder holds where the requester's
    /// signed manifest declares it edits documents and the user may write the
    /// folder, and only read it otherwise.
    Subtree,
    /// A folder named, nothing handed over: the session answers the chosen
    /// folder's absolute path ([`WindowEvent::PathPicked`], then
    /// [`WindowRequest::TakePickedPath`]). For a requester that writes the
    /// path into a document another program acts on under its own authority.
    FolderPath,
    /// Where to save a document, delegated write-only: an existing file the
    /// user agrees to replace, or a new one the session creates. Nothing is
    /// truncated on the way: the requester writes from the start and cuts the
    /// file to what it wrote, so a save abandoned first loses nothing.
    Save {
        /// The name the picker offers, which the user may keep or change.
        /// Empty offers none.
        suggested: DocumentName,
        /// The formats the document can be saved in and the one it is in now,
        /// which the picker opens on; the chosen name is held to the chosen
        /// one before any file is made.
        formats: SaveFormats,
    },
}

impl PickPurpose {
    /// The suggested name's length on the wire: none for an open.
    const fn suggested_len_byte(&self) -> u8 {
        match self {
            Self::Open | Self::Import | Self::Folder | Self::Subtree | Self::FolderPath => 0,
            Self::Save { suggested, .. } => suggested.len_byte(),
        }
    }

    /// The formats it saves in: none for an open.
    const fn formats(&self) -> &SaveFormats {
        match self {
            Self::Open | Self::Import | Self::Folder | Self::Subtree | Self::FolderPath => {
                &SaveFormats::ANY
            }
            Self::Save { formats, .. } => formats,
        }
    }
}

/// Most formats a [`SaveFormats`] offers.
pub const SAVE_FORMATS_MAX: usize = 8;

/// Most name extensions one [`SaveFormat`] names.
pub const SAVE_EXTENSIONS_MAX: usize = 4;

/// Longest extension a [`SaveFormat`] names, its dot included: room for
/// `.markdown`, the longest the type registry knows, which it checks.
pub const SAVE_EXTENSION_MAX: usize = 9;

/// One format a document can be saved in: the RISC OS file type that types it
/// on a volume recording one, and the extensions that type it in a name,
/// matched without regard to ASCII case — the first the one a name with no
/// ending of the format is given. A format naming no extension is typed by
/// its file type alone: in the volume's record of it, or in the name's own
/// `,xxx` where the volume keeps none.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SaveFormat {
    filetype: Option<Filetype>,
    count: u8,
    lens: [u8; SAVE_EXTENSIONS_MAX],
    bytes: [[u8; SAVE_EXTENSION_MAX]; SAVE_EXTENSIONS_MAX],
}

impl SaveFormat {
    /// Bytes a format takes on the wire at most: a typed flag, the file type,
    /// a count, then each extension length-prefixed.
    const MAX_WIRE_LEN: usize = 4 + SAVE_EXTENSIONS_MAX * (1 + SAVE_EXTENSION_MAX);

    /// A format of RISC OS `filetype`, or of none, naming no extension yet.
    #[must_use]
    pub const fn new(filetype: Option<Filetype>) -> Self {
        Self {
            filetype,
            count: 0,
            lens: [0; SAVE_EXTENSIONS_MAX],
            bytes: [[0; SAVE_EXTENSION_MAX]; SAVE_EXTENSIONS_MAX],
        }
    }

    /// Name `extension` — `.png` — too.
    ///
    /// # Errors
    ///
    /// [`Errno::LengthOutOfRange`] past [`SAVE_EXTENSIONS_MAX`] extensions or
    /// one past [`SAVE_EXTENSION_MAX`] bytes; [`Errno::OutOfRange`] for one
    /// that is not a `.` and then ASCII letters or digits, or one it names
    /// already.
    pub fn push_extension(&mut self, extension: &str) -> Result<(), Errno> {
        let slot = usize::from(self.count);
        if slot == SAVE_EXTENSIONS_MAX || extension.len() > SAVE_EXTENSION_MAX {
            return Err(Errno::LengthOutOfRange);
        }
        let shaped = match extension.as_bytes() {
            [b'.', code @ ..] => !code.is_empty() && code.iter().all(u8::is_ascii_alphanumeric),
            _ => false,
        };
        if !shaped
            || self
                .extensions()
                .any(|named| named.eq_ignore_ascii_case(extension))
        {
            return Err(Errno::OutOfRange);
        }
        let len = u8::try_from(extension.len()).map_err(|_| Errno::LengthOutOfRange)?;
        self.bytes[slot][..extension.len()].copy_from_slice(extension.as_bytes());
        self.lens[slot] = len;
        self.count += 1;
        Ok(())
    }

    /// The RISC OS file type it is, if it has one.
    #[must_use]
    pub const fn filetype(&self) -> Option<Filetype> {
        self.filetype
    }

    /// The extensions it names, first the one a name with none is given.
    pub fn extensions(&self) -> impl Iterator<Item = &str> {
        self.lens[..usize::from(self.count)]
            .iter()
            .zip(&self.bytes)
            // Every extension was checked to be ASCII on the way in.
            .map(|(&len, bytes)| core::str::from_utf8(&bytes[..usize::from(len)]).unwrap_or(""))
    }

    /// Whether `name` ends in one of its extensions, or in its own file type
    /// as a `,xxx` suffix, with a stem before it.
    #[must_use]
    pub fn types(&self, name: &str) -> bool {
        self.extensions().any(|ending| ends_in(name, ending))
            || self.filetype.is_some_and(|own| {
                Filetype::split_suffix(name).is_some_and(|(_, carried)| carried == own)
            })
    }

    /// Bytes it takes on the wire.
    const fn wire_len(&self) -> usize {
        let mut len = 4;
        let mut slot = 0;
        while slot < self.count as usize {
            len += 1 + self.lens[slot] as usize;
            slot += 1;
        }
        len
    }

    /// Write it at the head of `out`, which [`wire_len`](Self::wire_len)
    /// bytes fit.
    fn write(&self, out: &mut [u8]) {
        out[0] = u8::from(self.filetype.is_some());
        put_u16(out, 1, self.filetype.map_or(0, Filetype::get));
        out[3] = self.count;
        let mut at = 4;
        for (&len, bytes) in self.lens[..usize::from(self.count)].iter().zip(&self.bytes) {
            let end = at + 1 + usize::from(len);
            out[at] = len;
            out[at + 1..end].copy_from_slice(&bytes[..usize::from(len)]);
            at = end;
        }
    }

    /// The format at the head of `bytes` and the bytes after it.
    fn read(bytes: &[u8]) -> Result<(Self, &[u8]), Errno> {
        let head = bytes.get(..4).ok_or(Errno::BufferTooSmall)?;
        let raw = read_u16(head, 1);
        let filetype = match head[0] {
            0 if raw == 0 => None,
            1 => Some(Filetype::new(raw).ok_or(Errno::OutOfRange)?),
            _ => return Err(Errno::OutOfRange),
        };
        let count = head[3];
        if usize::from(count) > SAVE_EXTENSIONS_MAX {
            return Err(Errno::LengthOutOfRange);
        }
        let mut format = Self::new(filetype);
        let mut rest = &bytes[4..];
        for _ in 0..count {
            let (&len, tail) = rest.split_first().ok_or(Errno::BufferTooSmall)?;
            let extension = tail.get(..usize::from(len)).ok_or(Errno::BufferTooSmall)?;
            let extension = core::str::from_utf8(extension).map_err(|_| Errno::OutOfRange)?;
            format.push_extension(extension)?;
            rest = &tail[usize::from(len)..];
        }
        Ok((format, rest))
    }
}

/// Whether `name` ends in `ending`, ignoring ASCII case, with a stem before
/// it.
fn ends_in(name: &str, ending: &str) -> bool {
    name.len() > ending.len()
        && name.as_bytes()[name.len() - ending.len()..].eq_ignore_ascii_case(ending.as_bytes())
}

/// The formats a [`PickPurpose::Save`] may be made in, and the one the
/// document is in now. None holds the name to nothing: the requester writes
/// whatever the document is called.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SaveFormats {
    count: u8,
    current: u8,
    formats: [SaveFormat; SAVE_FORMATS_MAX],
}

impl SaveFormats {
    /// Any name, in no format.
    pub const ANY: Self = Self {
        count: 0,
        current: 0,
        formats: [SaveFormat {
            filetype: None,
            count: 0,
            lens: [0; SAVE_EXTENSIONS_MAX],
            bytes: [[0; SAVE_EXTENSION_MAX]; SAVE_EXTENSIONS_MAX],
        }; SAVE_FORMATS_MAX],
    };

    /// Bytes the formats take on the wire at most: a count, the current one,
    /// then each format.
    const MAX_WIRE_LEN: usize = 2 + SAVE_FORMATS_MAX * SaveFormat::MAX_WIRE_LEN;

    /// Offer `format` too, as the one the document is in now where `current`.
    ///
    /// # Errors
    ///
    /// [`Errno::LengthOutOfRange`] past [`SAVE_FORMATS_MAX`] formats;
    /// [`Errno::OutOfRange`] for a format typed by neither file type nor
    /// extension, or one sharing a file type or an extension with one offered.
    pub fn push(&mut self, format: SaveFormat, current: bool) -> Result<(), Errno> {
        let slot = usize::from(self.count);
        if slot == SAVE_FORMATS_MAX {
            return Err(Errno::LengthOutOfRange);
        }
        if format.filetype.is_none() && format.count == 0 {
            return Err(Errno::OutOfRange);
        }
        let shares = self.iter().any(|offered| {
            (format.filetype.is_some() && offered.filetype == format.filetype)
                || offered.extensions().any(|extension| {
                    format
                        .extensions()
                        .any(|other| other.eq_ignore_ascii_case(extension))
                })
        });
        if shares {
            return Err(Errno::OutOfRange);
        }
        self.formats[slot] = format;
        if current {
            self.current = self.count;
        }
        self.count += 1;
        Ok(())
    }

    /// Whether it offers no format, holding a name to nothing.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// How many formats it offers.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.count as usize
    }

    /// The formats, in the order offered.
    pub fn iter(&self) -> impl Iterator<Item = &SaveFormat> {
        self.formats[..usize::from(self.count)].iter()
    }

    /// The format at `index`, if it offers one there.
    #[must_use]
    pub fn get(&self, index: usize) -> Option<&SaveFormat> {
        self.formats[..usize::from(self.count)].get(index)
    }

    /// The format the document is in now, or `None` for none offered.
    #[must_use]
    pub const fn current(&self) -> Option<usize> {
        if self.count == 0 {
            None
        } else {
            Some(self.current as usize)
        }
    }

    /// The format `name`'s ending types it as, if it offers one that does.
    #[must_use]
    pub fn of(&self, name: &str) -> Option<usize> {
        self.iter().position(|format| format.types(name))
    }

    /// Bytes it takes on the wire.
    const fn wire_len(&self) -> usize {
        let mut len = 2;
        let mut slot = 0;
        while slot < self.count as usize {
            len += self.formats[slot].wire_len();
            slot += 1;
        }
        len
    }

    /// Write it at the head of `out`, which [`wire_len`](Self::wire_len)
    /// bytes fit.
    fn write(&self, out: &mut [u8]) {
        out[0] = self.count;
        out[1] = self.current;
        let mut at = 2;
        for format in self.iter() {
            format.write(&mut out[at..]);
            at += format.wire_len();
        }
    }

    /// The formats at the head of `bytes`; the frame's own length check
    /// refuses anything past them.
    fn read(bytes: &[u8]) -> Result<Self, Errno> {
        let head = bytes.get(..2).ok_or(Errno::BufferTooSmall)?;
        let (count, current) = (head[0], head[1]);
        if usize::from(count) > SAVE_FORMATS_MAX {
            return Err(Errno::LengthOutOfRange);
        }
        if current >= count.max(1) {
            return Err(Errno::OutOfRange);
        }
        let mut formats = Self::ANY;
        let mut rest = &bytes[2..];
        for slot in 0..count {
            let (format, tail) = SaveFormat::read(rest)?;
            formats.push(format, slot == current)?;
            rest = tail;
        }
        Ok(formats)
    }
}

/// Widest backdrop-blur radius a window may request, in **logical** pixels
/// ([`WindowRequest::SetBackdropBlur`]).
///
/// This is a validation bound on the compositor's per-frame work, not a
/// growable capacity: the blur cost of a window is already proportional to
/// its own area regardless of radius (a separable box blur with a running
/// sum), but a larger radius still widens the initial window-sum build at
/// each backdrop's edges and the physical radius after the desktop's UI
/// scale is applied, so a client cannot ask for an unbounded one.
pub const WINDOW_BACKDROP_BLUR_MAX_PX: u16 = 64;

/// Widest and tallest a **desktop layer surface** may be, in *logical*
/// pixels ([`WindowRequest::OpenLayer`]).
///
/// A validation bound, and the load-bearing one: it is what keeps a layer
/// surface a small resident presence rather than a screen-sized overlay
/// that could cover the desktop, trap every click, or reproduce a surface
/// the user is meant to trust. It is chosen **below the narrowest surface
/// the session draws for a trusted decision** — the elevation and
/// confirmation prompts, both 460 logical pixels wide — so a holder cannot
/// render such a prompt at its own size however hostile it is. The session
/// statically asserts that relationship against each of its trusted
/// surfaces, so shrinking one below this bound fails the build rather than
/// silently opening the hole.
///
/// Widening it is a security regression, not a tuning change: it is a bound
/// in the fail-closed sense, never a capacity that scales with the machine.
pub const DESKTOP_LAYER_MAX_SIDE_LOGICAL: u32 = 256;

/// The widest or tallest a layer surface may be on the wire, in physical
/// pixels: [`DESKTOP_LAYER_MAX_SIDE_LOGICAL`] at the largest UI scale, so a
/// size the session could admit at the live scale is never refused before it
/// judges it.
pub const DESKTOP_LAYER_MAX_SIDE_PHYSICAL: u32 =
    DESKTOP_LAYER_MAX_SIDE_LOGICAL * crate::desktop::UI_SCALE_MAX_PERCENT / 100;

/// How many live layer surfaces one client may hold ([`WindowRequest::OpenLayer`]).
///
/// A companion is a single presence on the desktop, so one is what the
/// authority is for; a second would be a way to multiply the screen area a
/// holder occupies past [`DESKTOP_LAYER_MAX_SIDE_LOGICAL`].
pub const DESKTOP_LAYER_MAX_PER_CLIENT: usize = 1;

/// How many live layer surfaces one seat may hold across every client.
///
/// Bounds the total desktop area all holders together can occupy, so the
/// per-client bound cannot be multiplied by launching more holders.
pub const DESKTOP_LAYER_MAX_PER_SEAT: usize = 4;

/// The farthest an attached window's client may stand from what it is
/// attached to on either axis, in physical pixels
/// ([`WindowRequest::CreateAttached`], [`WindowRequest::PlaceAttached`]):
/// beyond any screen, and near enough that an origin the compositor derives
/// along a chain of attached windows never overflows.
pub const ATTACHED_OFFSET_MOST: i32 = 1 << 16;

/// What an attached window is kept at its offset from
/// ([`WindowRequest::CreateAttached`]).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum AttachedOn {
    /// The client of the caller's own top-level or attached window of this
    /// id: never zero, a popup, a tool window, a dialog, a layer surface or a
    /// window attached to the desktop.
    Window(u64),
    /// The desktop, its offset taken from the work area's top left corner:
    /// what a foreign desktop's programs draw on the desktop itself. It
    /// stands behind every window and never comes in front of one, takes the
    /// pointer only where its content is opaque, and never takes the
    /// keyboard.
    Desktop,
}

/// Wire form of [`AttachedOn::Desktop`], where another names a window: no
/// window is named zero.
const ATTACHED_ON_DESKTOP: u64 = 0;

impl AttachedOn {
    const fn wire(self) -> u64 {
        match self {
            Self::Window(window_id) => window_id,
            Self::Desktop => ATTACHED_ON_DESKTOP,
        }
    }

    const fn from_wire(word: u64) -> Self {
        match word {
            ATTACHED_ON_DESKTOP => Self::Desktop,
            window_id => Self::Window(window_id),
        }
    }

    /// Whether an attached window hung so may be `framed`: the desktop's own
    /// is not, and a window is named.
    const fn admits(self, framed: bool) -> bool {
        match self {
            Self::Window(window_id) => window_id != ATTACHED_ON_DESKTOP,
            Self::Desktop => !framed,
        }
    }
}

/// Most terrain plates one [`WindowRequest::TakeTerrain`] answer carries.
///
/// A validation bound on the reply frame. Terrain is what a layer surface
/// needs to walk over, under, or around the windows on screen, and the
/// desktop's *visible* windows are few; a deeper stack is reported
/// truncated to the frontmost plates rather than growing the frame.
pub const DESKTOP_LAYER_MAX_PLATES: u16 = 32;

/// Where in the desktop's stacking layers a surface sits
/// ([`WindowRequest::OpenLayer`], [`WindowRequest::PlaceLayer`]).
///
/// A closed two-value set: there is no "topmost" and no numeric layer
/// index, because both would be ways to climb above surfaces the session
/// owns. Neither value reaches the icon bar, the menus, the tooltips, or
/// any trusted surface — those stay above a layer surface always.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum LayerDepth {
    /// Above the wallpaper and below every application window: burrowing.
    Below,
    /// Above application windows and below the session's own chrome:
    /// perched.
    Above,
}

/// Wire discriminant of [`LayerDepth::Below`].
const LAYER_DEPTH_BELOW: u8 = 0;
/// Wire discriminant of [`LayerDepth::Above`].
const LAYER_DEPTH_ABOVE: u8 = 1;

impl LayerDepth {
    /// The wire byte for this depth.
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        match self {
            Self::Below => LAYER_DEPTH_BELOW,
            Self::Above => LAYER_DEPTH_ABOVE,
        }
    }

    /// The depth `byte` denotes.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for any byte outside the closed set.
    pub const fn from_u8(byte: u8) -> Result<Self, Errno> {
        match byte {
            LAYER_DEPTH_BELOW => Ok(Self::Below),
            LAYER_DEPTH_ABOVE => Ok(Self::Above),
            _ => Err(Errno::OutOfRange),
        }
    }
}

/// One visible window's screen rectangle, as a layer surface sees the
/// desktop ([`WindowRequest::TakeTerrain`]).
///
/// Rectangles and stacking order only: no title, no window id, no owner,
/// no pixels. Everything a plate says is already drawn on the screen the
/// holder can see, so the feed tells it nothing the desktop does not
/// already show — which is what keeps a terrain reader from becoming a
/// window-activity monitor.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct TerrainPlate {
    /// Left edge in physical screen pixels.
    pub x: i32,
    /// Top edge in physical screen pixels.
    pub y: i32,
    /// Width in physical pixels; never zero.
    pub width_px: u32,
    /// Height in physical pixels; never zero.
    pub height_px: u32,
}

impl TerrainPlate {
    /// Encoded size on the wire: two signed edges and two extents.
    pub const WIRE_LEN: usize = 16;

    /// Encode `self` little-endian.
    #[must_use]
    pub fn to_le_bytes(&self) -> [u8; Self::WIRE_LEN] {
        let mut out = [0u8; Self::WIRE_LEN];
        put_i32(&mut out, 0, self.x);
        put_i32(&mut out, 4, self.y);
        put_u32(&mut out, 8, self.width_px);
        put_u32(&mut out, 12, self.height_px);
        out
    }

    /// Decode from `bytes`, failing closed on an empty extent.
    ///
    /// # Errors
    ///
    /// * [`Errno::BufferTooSmall`] — `bytes` is shorter than a plate.
    /// * [`Errno::LengthOutOfRange`] — a zero width or height, which names
    ///   no area and so can only be a corrupt or hostile frame.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Errno> {
        if bytes.len() < Self::WIRE_LEN {
            return Err(Errno::BufferTooSmall);
        }
        let width_px = read_u32(bytes, 8);
        let height_px = read_u32(bytes, 12);
        if width_px == 0 || height_px == 0 {
            return Err(Errno::LengthOutOfRange);
        }
        Ok(Self {
            x: read_i32(bytes, 0),
            y: read_i32(bytes, 4),
            width_px,
            height_px,
        })
    }
}

/// Most rows one **plate** of a menu may hold ([`AppMenu`]).
///
/// A **format** bound, not a capacity: a plate is one column the desktop
/// draws in full, and the longest column a real menu offers runs to around
/// twenty rows, so thirty-two is generous for what a plate *is* while staying
/// a bound a hostile client cannot widen. The whole menu has its own bound
/// ([`APP_MENU_MAX_TOTAL_ROWS`]).
pub const APP_MENU_MAX_ROWS: usize = 32;

/// Most rows one whole menu may hold, across every plate of its chain
/// ([`AppMenu`]).
///
/// A **format** bound. It is its own bound rather than the product of
/// [`APP_MENU_MAX_ROWS`] and [`APP_MENU_MAX_DEPTH`], which is not a bound at
/// all: it is what holds the one frame a whole menu crosses in, and so the
/// receive ceiling every window client's buffer is sized to
/// ([`WINDOW_MAX_REQUEST`]). Four times the per-plate bound, because a
/// window with no menu bar carries all of its menus in the one a secondary
/// press opens — a plate naming them and a plate of commands under each,
/// which for an editor of ten such menus runs past a hundred rows — while
/// the per-plate bound still bites.
pub const APP_MENU_MAX_TOTAL_ROWS: usize = 128;

/// The revision of the rows a menu opened with, which its answers carry
/// until a [`WindowRequest::RestateMenu`] names another.
///
/// A menu each of whose row ids means one thing in every statement of it is
/// restated under this one too: any answer then reads alike, whichever rows
/// it was chosen from.
pub const MENU_OPEN_REVISION: u32 = 0;

/// Deepest chain of plates a menu may describe: the root plate is depth 1,
/// so four permits a root and three levels of submenu beneath it.
///
/// A **format** bound on the shape the parent index already expresses, so
/// nesting costs no encoding. A submenu on the deepest plate is refused
/// rather than drawn opening nothing.
pub const APP_MENU_MAX_DEPTH: usize = 4;

/// Bytes of row text one whole menu may carry, across every row and every
/// text field ([`AppMenu`]).
///
/// A **format** bound on the total size of the model, which is what keeps a
/// menu's frame — and the model held in memory — bounded without paying the
/// widest label, shortcut and reason for every row a menu does not have.
/// Enough for every row of a full menu to carry a twelve-byte label and
/// caption, or for fewer rows to carry the widest of all three fields; held
/// there so a decoded request stays within a page.
pub const APP_MENU_TEXT_BYTES: usize = 1536;

/// Maximum encoded length, in bytes, of one menu row's label.
pub const APP_MENU_LABEL_MAX: usize = 36;

/// Maximum encoded length, in bytes, of one menu row's accelerator caption
/// (`"Ctrl Shift K"`).
///
/// A caption naming a key combination, not a sentence: the longest the
/// desktop states runs to a dozen bytes.
pub const APP_MENU_SHORTCUT_MAX: usize = 24;

/// Maximum encoded length, in bytes, of the reason a disabled menu row
/// states.
///
/// Shown in place of the row's accelerator while it is disabled and current,
/// so the bound is a clause rather than a sentence.
pub const APP_MENU_REASON_MAX: usize = 64;

/// Maximum encoded length, in bytes, of the text a menu row's quick-entry
/// field starts out holding, and so of the text a commit answers with
/// ([`AppMenuEntry`]).
///
/// The field's purpose is a filesystem name — the one thing a menu row asks
/// the user to type — so it carries the filesystem's own component bound
/// rather than a second figure beside it.
pub const APP_MENU_ENTRY_MAX: usize = crate::FS_NAME_MAX;

/// Maximum encoded length, in bytes, of the path a surface draws an item's own
/// icon from: a menu row's bundle ([`AppMenuItem::with_icon_bundle`]) and a
/// dragged item's own picture ([`DragOwnIcon`]).
///
/// A **format** bound on untrusted input, and the widest a one-byte length can
/// state. A path longer than this keeps its row or its drag and loses only its
/// own picture, which degrades to the class picture or the built-in glyph. A
/// menu still has to fit [`APP_MENU_TEXT_BYTES`], so one asking for many
/// pictures is bounded by that rather than by this.
pub const ICON_PATH_MAX: usize = 255;

/// A validated menu row label: bounded UTF-8 with no control characters,
/// over the shared [`BoundedText`] validator.
///
/// A label crosses a trust boundary into session-drawn chrome and carries
/// no authority — it is a name, not a credential. An empty label is
/// admissible in the type and refused per row kind: only a row that draws
/// text requires one ([`AppMenuRow`]). A menu's own title
/// ([`AppMenu::titled`]) is bounded and validated identically, for the same
/// reason.
pub type AppMenuLabel = BoundedText<0, APP_MENU_LABEL_MAX>;

/// A validated menu row accelerator caption, over the shared validator.
///
/// Display text like a label: the desktop draws it and never acts on it, so a
/// caption naming a key the application does not handle is that application's
/// own cosmetic defect, never an input path.
pub type AppMenuShortcut = BoundedText<0, APP_MENU_SHORTCUT_MAX>;

/// A validated reason a row cannot be chosen, over the shared validator.
///
/// Display text like a label, shown as the seat's tooltip on dwell rather
/// than drawn on the row.
pub type AppMenuReason = BoundedText<0, APP_MENU_REASON_MAX>;

/// The text a quick-entry field starts out holding, over the shared
/// validator.
///
/// Display text the desktop puts in a field for the user to edit, never a
/// credential: it is refused rather than sanitised if it is not admissible.
pub type AppMenuEntryText = BoundedText<0, APP_MENU_ENTRY_MAX>;

/// The path a surface draws an item's own icon from, over the shared
/// validator.
///
/// A path the **desktop** resolves an icon from under its own identity, never
/// one it opens for the caller: the artwork tier reads a bundle's own signed
/// manifest and draws only the icon that manifest declares, or a RISC OS
/// application's own sprite, so a path naming neither resolves to nothing and
/// the class picture or the built-in glyph is drawn.
pub type IconPath = BoundedText<0, ICON_PATH_MAX>;

/// Maximum encoded length, in bytes, of the asset id an application names a
/// class picture by — a menu row's ([`AppMenuItem::with_icon_asset`]), a
/// dragged item's ([`DragPicture`]): the public name an icon master is shipped
/// under (`folder`, `disk-usb`).
pub const ICON_ASSET_MAX: usize = 32;

/// A validated class-picture asset id, over the shared validator.
///
/// A name the desktop looks up in its own icon vocabulary, never a path: an
/// application names a picture and can never name a file. An id the desktop
/// does not know draws its generic glyph.
pub type IconAsset = BoundedText<1, ICON_ASSET_MAX>;

/// Where a chooseable row's picture comes from.
// A path dwarfs an asset id. The trade `AppMenuRow` makes: a `Copy`,
// allocation-free builder value, interned into the menu's text block and
// dropped on push, so the size is paid on the stack for one call.
#[allow(clippy::large_enum_variant)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum AppMenuIcon {
    /// None: the row draws its label alone.
    None,
    /// The icon of the application bundle at this path.
    Bundle(IconPath),
    /// A class picture the desktop ships.
    Asset(IconAsset),
    /// The sprite of the RISC OS application folder at this path.
    RiscOsApplication(IconPath),
}

impl AppMenuIcon {
    /// Its text on the wire, and the row flag that says what the text names.
    fn wire(&self) -> (&[u8], u8) {
        match self {
            Self::None => (&[], 0),
            Self::Bundle(path) => (&path.raw_bytes()[..usize::from(path.len_byte())], 0),
            Self::Asset(asset) => (
                &asset.raw_bytes()[..usize::from(asset.len_byte())],
                APP_MENU_ROW_FLAG_ASSET,
            ),
            Self::RiscOsApplication(path) => (
                &path.raw_bytes()[..usize::from(path.len_byte())],
                APP_MENU_ROW_FLAG_RISCOS,
            ),
        }
    }
}

/// A menu row's quick-entry field: one line of text the desktop puts in a
/// child surface of the row, pre-filled and ready to edit.
///
/// The child is the desktop's own surface, exactly as the information panel
/// is: the application declares that the field exists and what it starts out
/// holding, and the desktop draws it, owns the keyboard while it is up, and
/// answers a commit with [`MenuOutcome::Entered`] naming this `id`.
///
/// **The id is the entry's own, not the row's.** A row may be chooseable
/// *and* carry an entry — the file manager's Rename row is: clicking it opens
/// an in-place editor, and typing in its child commits a name — so the two
/// answers have to be told apart by the id alone rather than by what the
/// application guesses the user did.
///
/// There is deliberately **no masked or secret field**: a menu row cannot be
/// a password prompt, because the model has no way to say so.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct AppMenuEntry {
    /// The id a commit answers with; never the row's own.
    pub id: AppMenuItemId,
    /// What the field starts out holding. Empty is legitimate.
    pub initial: AppMenuEntryText,
    /// What of `initial` the field opens with selected. A selection that does
    /// not lie on `initial`'s character boundaries refuses the row.
    pub selected: AppMenuEntrySelection,
    /// Whether choosing the row opens the field rather than answering the
    /// row's own id.
    pub opens_on_choose: bool,
}

impl AppMenuEntry {
    /// A field answering with `id`, holding `initial` with the caret at its
    /// end and nothing selected.
    #[must_use]
    pub fn new(id: AppMenuItemId, initial: AppMenuEntryText) -> Self {
        Self {
            id,
            initial,
            selected: AppMenuEntrySelection::end_of(&initial),
            opens_on_choose: false,
        }
    }

    /// This entry opened by choosing its row, which then answers only through
    /// the field: for a row whose whole purpose is the field, such as a title
    /// to edit.
    #[must_use]
    pub const fn opened_by_choosing(mut self) -> Self {
        self.opens_on_choose = true;
        self
    }

    /// This entry opening with `range` of its text selected — a rename's
    /// stem, so typing replaces the name and keeps its ending.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for a range that is reversed, runs past the text,
    /// or splits a character.
    pub fn with_selection(self, range: core::ops::Range<usize>) -> Result<Self, Errno> {
        Ok(Self {
            selected: AppMenuEntrySelection::of(&self.initial, range)?,
            ..self
        })
    }
}

/// The bytes of a quick-entry field's initial text it opens with selected,
/// the caret standing at the selection's end; equal ends select nothing.
///
/// Byte offsets fit a byte each because the text they index is bounded by
/// [`APP_MENU_ENTRY_MAX`].
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct AppMenuEntrySelection {
    start: u8,
    end: u8,
}

impl AppMenuEntrySelection {
    /// `range` of `initial`.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for a range that is reversed, runs past the text,
    /// or splits a character.
    pub fn of(initial: &AppMenuEntryText, range: core::ops::Range<usize>) -> Result<Self, Errno> {
        let text = initial.as_str();
        if range.start > range.end
            || !text.is_char_boundary(range.start)
            || !text.is_char_boundary(range.end)
        {
            return Err(Errno::OutOfRange);
        }
        Ok(Self {
            start: u8::try_from(range.start).map_err(|_| Errno::OutOfRange)?,
            end: u8::try_from(range.end).map_err(|_| Errno::OutOfRange)?,
        })
    }

    /// The caret at the end of `initial`, nothing selected.
    #[must_use]
    pub fn end_of(initial: &AppMenuEntryText) -> Self {
        Self {
            start: initial.len_byte(),
            end: initial.len_byte(),
        }
    }

    /// The selected bytes.
    #[must_use]
    pub const fn range(self) -> core::ops::Range<usize> {
        self.start as usize..self.end as usize
    }

    /// Whether this selection lies on `initial`'s character boundaries.
    fn fits(self, initial: &str) -> bool {
        self.start <= self.end
            && initial.is_char_boundary(usize::from(self.start))
            && initial.is_char_boundary(usize::from(self.end))
    }
}

/// The mark an [`AppMenuItem`] draws beside its label.
///
/// Closed, and an unknown discriminant on decode fails closed rather than
/// being guessed at.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum AppMenuMark {
    /// No mark.
    #[default]
    None = 0,
    /// A tick: an independent setting this row turns on.
    Check = 1,
    /// A filled bullet: the chosen member of a group of alternatives.
    Radio = 2,
}

impl AppMenuMark {
    /// Recover a mark from its wire discriminant.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for an unknown value (fail closed — never
    /// guess an unrecognised mark).
    const fn from_u8(raw: u8) -> Result<Self, Errno> {
        match raw {
            0 => Ok(Self::None),
            1 => Ok(Self::Check),
            2 => Ok(Self::Radio),
            _ => Err(Errno::OutOfRange),
        }
    }
}

/// How prominently an [`AppMenuItem`] draws: the emphasis the desktop gives
/// the row, not an authority it grants.
///
/// A destructive row wears a danger rail so an action that is hard to undo
/// reads as one before it is chosen. The emphasis is cosmetic — marking a
/// row destructive neither adds nor withholds any authority — and the set is
/// deliberately the two a menu row actually distinguishes.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum AppMenuRole {
    /// An ordinary action with no special emphasis.
    #[default]
    Neutral,
    /// An action that destroys data or is otherwise hard to undo.
    Destructive,
}

/// An [`AppMenuItem`]'s application-chosen id: any non-zero `u16`.
///
/// Zero is reserved so a decoded outcome can never be confused with an
/// absent id.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct AppMenuItemId(u16);

impl AppMenuItemId {
    /// Build an item id.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] if `raw` is zero, which names no row.
    pub const fn new(raw: u16) -> Result<Self, Errno> {
        if raw == 0 {
            return Err(Errno::OutOfRange);
        }
        Ok(Self(raw))
    }

    /// The raw id.
    #[must_use]
    pub const fn get(self) -> u16 {
        self.0
    }

    /// The id numbering position `index` of a menu builder's own command
    /// list, or `None` for an index no id can number.
    ///
    /// One-based, because an id is never zero. Every menu whose rows come
    /// from an ordered command list numbers them this way — the file
    /// manager's context menu, the desktop backdrop's, the icon bar's — so
    /// the numbering and its inverse ([`index`](Self::index)) are one rule
    /// rather than a copy per builder. Numbering the *command's* position
    /// rather than the row's on the plate is what lets a menu leave a row out
    /// without shifting any other row's meaning.
    #[must_use]
    pub fn for_index(index: usize) -> Option<Self> {
        Some(Self(u16::try_from(index).ok()?.checked_add(1)?))
    }

    /// The command-list position this id numbers.
    #[must_use]
    pub fn index(self) -> usize {
        // The id is one-based and never zero, so the subtraction is total.
        usize::from(self.0) - 1
    }
}

/// A chooseable menu row, as an application builds it.
///
/// Built rather than spelled field by field, because a row states the
/// mandatory things — the id an outcome names, the label the user reads and
/// the function its picture shows — and everything else is emphasis the
/// desktop draws. Read a built row back
/// through [`AppMenuItemView`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct AppMenuItem {
    id: AppMenuItemId,
    label: AppMenuLabel,
    symbol: Option<AppMenuSymbol>,
    enabled: bool,
    mark: AppMenuMark,
    shortcut: AppMenuShortcut,
    reason: AppMenuReason,
    role: AppMenuRole,
    entry: Option<AppMenuEntry>,
    icon: AppMenuIcon,
    repeatable: bool,
    gives_child: bool,
}

impl AppMenuItem {
    /// An enabled, unmarked, neutral row doing `symbol`'s function, with no
    /// accelerator.
    #[must_use]
    pub const fn new(id: AppMenuItemId, label: AppMenuLabel, symbol: AppMenuSymbol) -> Self {
        Self::stating(id, label, Some(symbol))
    }

    /// A row whose function its declarer cannot know — a row a hosted
    /// environment's own program declared — which the desktop draws with no
    /// picture. Only an application whose signed manifest declares it hosts a
    /// foreign desktop may declare one; every other row states its function.
    #[must_use]
    pub const fn unstated(id: AppMenuItemId, label: AppMenuLabel) -> Self {
        Self::stating(id, label, None)
    }

    const fn stating(
        id: AppMenuItemId,
        label: AppMenuLabel,
        symbol: Option<AppMenuSymbol>,
    ) -> Self {
        Self {
            id,
            label,
            symbol,
            enabled: true,
            mark: AppMenuMark::None,
            shortcut: AppMenuShortcut::EMPTY,
            reason: AppMenuReason::EMPTY,
            role: AppMenuRole::Neutral,
            entry: None,
            icon: AppMenuIcon::None,
            repeatable: false,
            gives_child: false,
        }
    }

    /// This row opening a child its owner gives as the row is reached
    /// ([`WindowEvent::MenuChildWanted`], [`WindowRequest::GiveMenuChild`]),
    /// rather than one declared beneath it: rows, or one of the owner's own
    /// windows. A row that gives its child holds neither a quick-entry field
    /// nor rows filed under it.
    #[must_use]
    pub const fn giving_its_child(mut self) -> Self {
        self.gives_child = true;
        self
    }

    /// This row chosen again and again with its menu up: a secondary click
    /// chooses it and leaves the chain open — answered with
    /// [`WindowEvent::MenuChosen`] in a window's menu, or with
    /// [`WindowEvent::AppBarMenu`] in the icon-bar menu, whose next
    /// declaration restates the chain. For a row that sets something in place
    /// — a switch, an alternative, a command that opens nothing — never one
    /// that opens a window, a picker or an alert, which the chain still
    /// holding the seat would stand over.
    ///
    /// A row whose choosing opens its quick-entry field cannot be one: its
    /// choice is the field.
    #[must_use]
    pub const fn repeatable(mut self) -> Self {
        self.repeatable = true;
        self
    }

    /// This row greyed and unchooseable. A disabled row never acts.
    #[must_use]
    pub const fn disabled(mut self) -> Self {
        self.enabled = false;
        self
    }

    /// This row drawing `mark` beside its label.
    #[must_use]
    pub const fn with_mark(mut self, mark: AppMenuMark) -> Self {
        self.mark = mark;
        self
    }

    /// This row stating `shortcut` as its accelerator caption.
    #[must_use]
    pub const fn with_shortcut(mut self, shortcut: AppMenuShortcut) -> Self {
        self.shortcut = shortcut;
        self
    }

    /// This row stating why it cannot be chosen, which the desktop shows as
    /// the seat's tooltip when the pointer rests on the row.
    ///
    /// Never drawn beside the label: a caption there sized every plate to its
    /// longest excuse. An application declares the text rather than a tooltip
    /// region, because the plate is the desktop's own surface.
    #[must_use]
    pub const fn with_reason(mut self, reason: AppMenuReason) -> Self {
        self.reason = reason;
        self
    }

    /// This row drawn with `role`'s emphasis.
    #[must_use]
    pub const fn with_role(mut self, role: AppMenuRole) -> Self {
        self.role = role;
        self
    }

    /// This row opening a desktop-drawn quick-entry field as its child.
    ///
    /// The row stays chooseable: choosing it answers its own id, and
    /// committing the field answers `entry`'s. A row may carry an entry or
    /// declare children, never both — the entry *is* its child — and pushing
    /// a row under one is refused.
    #[must_use]
    pub const fn with_entry(mut self, entry: AppMenuEntry) -> Self {
        self.entry = Some(entry);
        self
    }

    /// This row drawing the icon of the application bundle at `bundle`.
    ///
    /// The desktop resolves the picture from that bundle's own signed
    /// manifest through the artwork cache every other slot draws through, so
    /// an unresolvable path costs the row that picture and it draws its
    /// symbol instead.
    #[must_use]
    pub const fn with_icon_bundle(mut self, bundle: IconPath) -> Self {
        self.icon = AppMenuIcon::Bundle(bundle);
        self
    }

    /// This row drawing the class picture the desktop ships under `asset` —
    /// a folder, a kind of drive — through the same artwork cache every
    /// other surface draws that class through.
    #[must_use]
    pub const fn with_icon_asset(mut self, asset: IconAsset) -> Self {
        self.icon = AppMenuIcon::Asset(asset);
        self
    }

    /// This row drawing the sprite of the RISC OS application folder at
    /// `folder`, as the file manager draws that folder, falling back to its
    /// symbol where the folder has none that will serve: drawn under the
    /// desktop's own identity with nothing read returned, as a
    /// [`DragOwnIcon`] is.
    #[must_use]
    pub const fn with_icon_riscos_application(mut self, folder: IconPath) -> Self {
        self.icon = AppMenuIcon::RiscOsApplication(folder);
        self
    }
}

/// One row of a menu, as an application builds it.
///
/// The row kinds are exactly what a menu is made of, so a row that cannot
/// mean anything is unrepresentable: only an [`Item`](Self::Item) carries an
/// id, and only the session-rendered [`Info`](Self::Info) row has content
/// the application does not describe.
// An `Item` carries its own validated text inline — a name to pre-fill a
// quick-entry field with, and a bundle path to draw an icon from — so it
// dwarfs the kinds that carry a label or nothing. The same trade `WindowRequest`
// makes: this is a `Copy`, allocation-free builder in a crate that must work
// before there is a heap, so boxing to equalise the variants would force an
// allocation into it and drop `Copy`. A row is transient — pushing it interns
// its text into the menu's one shared block and drops the row — so the size is
// paid on the stack for the length of one call, never held per row.
#[allow(clippy::large_enum_variant)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum AppMenuRow {
    /// A chooseable row. Choosing it delivers
    /// [`WindowEvent::AppBarMenu`] carrying its id to the declaring
    /// application, which decides what it means — the session never
    /// interprets an id.
    Item(AppMenuItem),
    /// A horizontal rule grouping the rows around it. Never chooseable.
    Separator,
    /// A row that opens a plate holding the rows that name it as their
    /// parent. Never chooseable itself.
    Submenu {
        /// The row's label, which is also the plate's title.
        label: AppMenuLabel,
        /// Whether the submenu opens. A disabled submenu draws greyed and
        /// never opens.
        enabled: bool,
        /// What the rows it opens are for.
        symbol: AppMenuSymbol,
        /// Why it cannot be opened, shown as the seat's tooltip like a
        /// chooseable row's ([`AppMenuItem::with_reason`]); empty when it
        /// states none.
        reason: AppMenuReason,
    },
    /// The application-information row, whose child is the session's own
    /// info panel, drawn from the **signed manifest** of the bundle the
    /// kernel attested owns the declaring process.
    ///
    /// The application declares only that the row exists; it supplies none
    /// of the panel's text, so it cannot state an identity that is not its
    /// own. At most one such row per menu, always at the top level.
    Info,
}

/// A chooseable row as a built menu reports it: the row's own text borrowed
/// from the menu that holds it, so reading a menu copies nothing.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct AppMenuItemView<'a> {
    /// The application's own id for this row.
    pub id: AppMenuItemId,
    /// The row's label.
    pub label: &'a str,
    /// The function the row's picture shows; none for a row whose function
    /// its declarer cannot know ([`AppMenuItem::unstated`]).
    pub symbol: Option<AppMenuSymbol>,
    /// Whether the row may be chosen.
    pub enabled: bool,
    /// The mark drawn beside the label.
    pub mark: AppMenuMark,
    /// The accelerator caption, empty when the row states none.
    pub shortcut: &'a str,
    /// Why the row cannot be chosen, empty when it states no reason.
    pub reason: &'a str,
    /// The emphasis the row draws with.
    pub role: AppMenuRole,
    /// The quick-entry field this row opens as its child, if it declares
    /// one.
    pub entry: Option<AppMenuEntryView<'a>>,
    /// Where the row's picture comes from.
    pub icon: AppMenuIconView<'a>,
    /// Whether a secondary click chooses it and keeps the menu up
    /// ([`AppMenuItem::repeatable`]).
    pub repeatable: bool,
    /// Whether its owner gives its child as it is reached
    /// ([`AppMenuItem::giving_its_child`]).
    pub gives_child: bool,
}

/// Where a row's picture comes from, as a built menu reports it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum AppMenuIconView<'a> {
    /// None: the row draws its label alone.
    None,
    /// The icon of the application bundle at this path.
    Bundle(&'a str),
    /// The class picture shipped under this asset id.
    Asset(&'a str),
    /// The sprite of the RISC OS application folder at this path.
    RiscOsApplication(&'a str),
}

/// A declared quick-entry field as a built menu reports it: the id a commit
/// answers with, and the initial text borrowed from the menu that holds it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct AppMenuEntryView<'a> {
    /// The id a commit answers with.
    pub id: AppMenuItemId,
    /// What the field starts out holding.
    pub initial: &'a str,
    /// What of `initial` the field opens with selected.
    pub selected: AppMenuEntrySelection,
    /// Whether choosing the row opens the field rather than answering the
    /// row's own id.
    pub opens_on_choose: bool,
}

/// One row of a built menu, with its text borrowed from the menu
/// ([`AppMenu::rows`]).
///
/// The reading half of [`AppMenuRow`]: the same four kinds, holding `&str`
/// where the built row holds a validated bounded field, because a menu keeps
/// every row's text in one block rather than a widest-case buffer per row.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum AppMenuRowView<'a> {
    /// A chooseable row.
    Item(AppMenuItemView<'a>),
    /// A horizontal rule grouping the rows around it.
    Separator,
    /// A row that opens the plate holding its children.
    Submenu {
        /// The row's label, which is also the plate's title.
        label: &'a str,
        /// Whether the submenu opens.
        enabled: bool,
        /// What the rows it opens are for.
        symbol: AppMenuSymbol,
        /// Why it cannot be opened, empty when it states no reason.
        reason: &'a str,
    },
    /// The application-information row.
    Info,
}

/// Which of the four kinds a stored row is, carrying the id and the function
/// the kinds that have them state.
///
/// Held as this closed kind rather than the wire bytes, so reporting a stored
/// row back is total: there is no kind whose id or function has to be
/// reconstructed, and no impossible discriminant to guess at.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum RowKind {
    Item(AppMenuItemId, Option<AppMenuSymbol>),
    Separator,
    Submenu(AppMenuSymbol),
    Info,
}

impl RowKind {
    /// The wire discriminant of this kind.
    const fn wire(self) -> u8 {
        match self {
            Self::Item(..) => APP_MENU_KIND_ITEM,
            Self::Separator => APP_MENU_KIND_SEPARATOR,
            Self::Submenu(_) => APP_MENU_KIND_SUBMENU,
            Self::Info => APP_MENU_KIND_INFO,
        }
    }

    /// The id this kind states, zero for the kinds that state none.
    const fn wire_id(self) -> u16 {
        match self {
            Self::Item(id, _) => id.get(),
            Self::Separator | Self::Submenu(_) | Self::Info => 0,
        }
    }

    /// The function this kind states, zero for a row that states none.
    const fn wire_symbol(self) -> u16 {
        match self {
            Self::Item(_, Some(symbol)) | Self::Submenu(symbol) => symbol.wire(),
            Self::Item(_, None) | Self::Separator | Self::Info => 0,
        }
    }
}

/// One row as a menu stores it: everything about the row but its text,
/// which lies in the menu's own text block.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct RowRecord {
    kind: RowKind,
    /// The row's flag byte exactly as the wire carries it: enabled, its mark,
    /// a destructive role, an asset-named icon. One byte rather than four
    /// keeps the record, and so every decoded request, as small as it is.
    flags: u8,
    /// The row's second flag byte, as the wire carries it: whether its owner
    /// gives its child as it is reached.
    more: u8,
    parent: u8,
    /// Where this row's label, shortcut, reason, entry text and icon source
    /// lie, in that order, within the menu's text block. Follows from the rows
    /// before it, so it is stored but never encoded.
    text_at: u16,
    label_len: u8,
    shortcut_len: u8,
    reason_len: u8,
    entry_len: u8,
    icon_len: u8,
    /// The id a commit of this row's quick-entry field answers with; zero
    /// when the row declares no field, which is what makes the field
    /// optional with no second flag to fall out of step with it.
    entry_id: u16,
    /// What of the field's initial text it opens with selected; zero with
    /// no field.
    entry_selected: AppMenuEntrySelection,
}

impl RowRecord {
    const fn enabled(&self) -> bool {
        self.flags & APP_MENU_ROW_FLAG_ENABLED != 0
    }

    const fn mark(&self) -> AppMenuMark {
        match (self.flags & APP_MENU_ROW_MARK_MASK) >> APP_MENU_ROW_MARK_SHIFT {
            1 => AppMenuMark::Check,
            2 => AppMenuMark::Radio,
            _ => AppMenuMark::None,
        }
    }

    const fn role(&self) -> AppMenuRole {
        if self.flags & APP_MENU_ROW_FLAG_DESTRUCTIVE == 0 {
            AppMenuRole::Neutral
        } else {
            AppMenuRole::Destructive
        }
    }

    /// What the icon source names: a bundle, a class asset or a RISC OS
    /// application, by its flag bit.
    const fn icon_source(&self) -> u8 {
        self.flags & (APP_MENU_ROW_FLAG_ASSET | APP_MENU_ROW_FLAG_RISCOS)
    }

    /// Whether choosing the row opens its field.
    const fn opens_entry(&self) -> bool {
        self.flags & APP_MENU_ROW_FLAG_OPENS_ENTRY != 0
    }

    /// Whether a secondary click chooses the row and keeps the menu up.
    const fn repeatable(&self) -> bool {
        self.flags & APP_MENU_ROW_FLAG_REPEATABLE != 0
    }

    /// Whether its owner gives the row's child as the row is reached.
    const fn gives_child(&self) -> bool {
        self.more & APP_MENU_ROW_MORE_GIVES_CHILD != 0
    }

    /// The flag byte of a row stating these things.
    const fn flags_of(
        enabled: bool,
        mark: AppMenuMark,
        role: AppMenuRole,
        (icon, opens_entry, repeatable): (u8, bool, bool),
    ) -> u8 {
        let mut flags = (mark as u8) << APP_MENU_ROW_MARK_SHIFT;
        if enabled {
            flags |= APP_MENU_ROW_FLAG_ENABLED;
        }
        if matches!(role, AppMenuRole::Destructive) {
            flags |= APP_MENU_ROW_FLAG_DESTRUCTIVE;
        }
        flags |= icon;
        if opens_entry {
            flags |= APP_MENU_ROW_FLAG_OPENS_ENTRY;
        }
        if repeatable {
            flags |= APP_MENU_ROW_FLAG_REPEATABLE;
        }
        flags
    }

    /// Whether a row may name this one as its parent.
    ///
    /// A submenu row is one by definition; a chooseable row becomes one by
    /// having children, which is what lets a row act *and* open a plate. A
    /// row whose child is its own quick-entry field already has one, so it
    /// cannot hold a plate too, and nor can one whose owner gives its child.
    const fn opens_a_plate(&self) -> bool {
        match self.kind {
            RowKind::Submenu(_) => true,
            RowKind::Item(..) => self.entry_id == 0 && !self.gives_child(),
            RowKind::Separator | RowKind::Info => false,
        }
    }

    /// The record an unfilled slot holds.
    const VACANT: Self = Self {
        kind: RowKind::Separator,
        flags: 0,
        more: 0,
        parent: PARENT_NONE,
        text_at: 0,
        label_len: 0,
        shortcut_len: 0,
        reason_len: 0,
        entry_len: 0,
        icon_len: 0,
        entry_id: 0,
        entry_selected: AppMenuEntrySelection { start: 0, end: 0 },
    };
}

/// An application's menu: an ordered, bounded list of rows, each either on
/// the root plate or inside the plate an earlier [`AppMenuRow::Submenu`]
/// opens.
///
/// Every row's text — label, accelerator caption and refusal reason —
/// lives in one bounded text block rather than a widest-case buffer per row,
/// so the model's size is what its rows actually say
/// ([`APP_MENU_TEXT_BYTES`]) and not the product of its bounds. Build with
/// [`push`](Self::push) / [`push_under`](Self::push_under) and read back
/// with [`rows`](Self::rows).
///
/// A menu's shape is checked as it is built, so building one cannot produce
/// a shape the session would have to re-reject: a row's parent names an
/// earlier submenu row, a plate holds at most [`APP_MENU_MAX_ROWS`] rows, a
/// chain runs at most [`APP_MENU_MAX_DEPTH`] levels deep, and no two rows
/// state the same id.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct AppMenu {
    rows: [RowRecord; APP_MENU_MAX_TOTAL_ROWS],
    text: [u8; APP_MENU_TEXT_BYTES],
    title: AppMenuLabel,
    text_len: u16,
    len: u8,
}

impl AppMenu {
    /// The empty, untitled menu: an application that offers no menu at all,
    /// which is a legitimate declaration (a secondary press on its icon-bar
    /// slot then opens nothing).
    pub const EMPTY: Self = Self {
        rows: [RowRecord::VACANT; APP_MENU_MAX_TOTAL_ROWS],
        text: [0; APP_MENU_TEXT_BYTES],
        title: AppMenuLabel::EMPTY,
        text_len: 0,
        len: 0,
    };

    /// The empty menu with `title` on its root plate's band.
    ///
    /// A title is the application's own name for *this* menu, bounded and
    /// validated exactly as a row label is. It is not how the icon-bar menu
    /// is titled: that one is titled from the bundle's signed manifest, so a
    /// menu can never be titled as an application it is not, and a titled
    /// menu is refused where a declaration carries it
    /// ([`WindowRequest::SetAppBar`]). A plate opened by a submenu row takes
    /// its title from that row's label and states none of its own.
    #[must_use]
    pub const fn titled(title: AppMenuLabel) -> Self {
        Self {
            rows: [RowRecord::VACANT; APP_MENU_MAX_TOTAL_ROWS],
            text: [0; APP_MENU_TEXT_BYTES],
            title,
            text_len: 0,
            len: 0,
        }
    }

    /// The menu's own title, empty when the surface that draws it supplies
    /// one.
    #[must_use]
    pub fn title(&self) -> &str {
        self.title.as_str()
    }

    /// Append `row` to the root plate.
    ///
    /// # Errors
    ///
    /// * [`Errno::NoSpace`] — the menu already holds
    ///   [`APP_MENU_MAX_TOTAL_ROWS`] rows, the root plate already holds
    ///   [`APP_MENU_MAX_ROWS`], or the row's text does not fit
    ///   [`APP_MENU_TEXT_BYTES`].
    /// * [`Errno::OutOfRange`] — the row cannot stand at the top level, or
    ///   duplicates something the menu already holds (a second
    ///   [`AppMenuRow::Info`], an id an earlier row already states, a
    ///   labelled row with no label).
    pub fn push(&mut self, row: AppMenuRow) -> Result<(), Errno> {
        self.push_row(&row, None)
    }

    /// Append `row` inside the plate opened by the row at `parent` (0-based,
    /// as [`Self::rows`] reports it).
    ///
    /// `parent` may be an [`AppMenuRow::Submenu`] — a row that only opens a
    /// plate — or an [`AppMenuRow::Item`], which then both acts when chosen
    /// and opens a plate on arrival. A submenu is therefore a *relationship*
    /// between rows rather than a row kind, and the kind is what a parent with
    /// no command of its own is for.
    ///
    /// # Errors
    ///
    /// As [`Self::push`], plus [`Errno::OutOfRange`] when `parent` does not
    /// name an earlier row that may hold a plate (a later row, a separator,
    /// an information row, or an item whose child is its own quick-entry
    /// field), when `row` is an [`AppMenuRow::Info`] row (which is always
    /// top-level), or when `row` would sit past [`APP_MENU_MAX_DEPTH`].
    pub fn push_under(&mut self, row: AppMenuRow, parent: usize) -> Result<(), Errno> {
        let parent = u8::try_from(parent).map_err(|_| Errno::OutOfRange)?;
        if parent == PARENT_NONE {
            return Err(Errno::OutOfRange);
        }
        self.push_row(&row, Some(parent))
    }

    /// The rows in declaration order, each with the 0-based index of the
    /// submenu row whose plate it is on, or `None` on the root plate.
    pub fn rows(&self) -> impl Iterator<Item = (AppMenuRowView<'_>, Option<usize>)> + '_ {
        self.rows[..usize::from(self.len)].iter().map(|record| {
            (
                self.view(record),
                (record.parent != PARENT_NONE).then_some(usize::from(record.parent)),
            )
        })
    }

    /// The number of declared rows, across every plate.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len as usize
    }

    /// Whether the menu declares no rows at all.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Whether every chooseable row states its function: false where one is
    /// [`AppMenuItem::unstated`], which only a host may declare.
    #[must_use]
    pub fn states_every_function(&self) -> bool {
        self.rows[..self.len()]
            .iter()
            .all(|record| !matches!(record.kind, RowKind::Item(_, None)))
    }

    /// Whether a row has its child given as it is reached
    /// ([`AppMenuItem::giving_its_child`]), which only a host may declare.
    #[must_use]
    pub fn gives_children(&self) -> bool {
        self.rows[..self.len()].iter().any(RowRecord::gives_child)
    }

    /// The stored row at `record` as a borrowed view.
    fn view(&self, record: &RowRecord) -> AppMenuRowView<'_> {
        let at = usize::from(record.text_at);
        let label = self.text_field(at, record.label_len);
        let shortcut_at = at.saturating_add(usize::from(record.label_len));
        let shortcut = self.text_field(shortcut_at, record.shortcut_len);
        let reason_at = shortcut_at.saturating_add(usize::from(record.shortcut_len));
        let entry_at = reason_at.saturating_add(usize::from(record.reason_len));
        let icon_at = entry_at.saturating_add(usize::from(record.entry_len));
        let icon_text = self.text_field(icon_at, record.icon_len);
        let icon = match (record.icon_len, record.icon_source()) {
            (0, _) => AppMenuIconView::None,
            (_, APP_MENU_ROW_FLAG_ASSET) => AppMenuIconView::Asset(icon_text),
            (_, APP_MENU_ROW_FLAG_RISCOS) => AppMenuIconView::RiscOsApplication(icon_text),
            (_, _) => AppMenuIconView::Bundle(icon_text),
        };
        match record.kind {
            RowKind::Item(id, symbol) => AppMenuRowView::Item(AppMenuItemView {
                id,
                label,
                symbol,
                enabled: record.enabled(),
                mark: record.mark(),
                shortcut,
                reason: self.text_field(reason_at, record.reason_len),
                role: record.role(),
                entry: AppMenuItemId::new(record.entry_id)
                    .ok()
                    .map(|id| AppMenuEntryView {
                        id,
                        initial: self.text_field(entry_at, record.entry_len),
                        selected: record.entry_selected,
                        opens_on_choose: record.opens_entry(),
                    }),
                icon,
                repeatable: record.repeatable(),
                gives_child: record.gives_child(),
            }),
            RowKind::Separator => AppMenuRowView::Separator,
            RowKind::Submenu(symbol) => AppMenuRowView::Submenu {
                label,
                enabled: record.enabled(),
                symbol,
                reason: self.text_field(reason_at, record.reason_len),
            },
            RowKind::Info => AppMenuRowView::Info,
        }
    }

    /// `len` bytes of the text block from `at`.
    fn text_field(&self, at: usize, len: u8) -> &str {
        let end = at.saturating_add(usize::from(len));
        // The block holds only text a validated field wrote, sliced back at
        // the length that field reported; an impossible failure yields the
        // empty string, never a panic.
        self.text
            .get(at..end)
            .and_then(|bytes| core::str::from_utf8(bytes).ok())
            .unwrap_or("")
    }

    /// The shared append: validate `row` against the rows already held,
    /// intern its text, and record it with its parent.
    fn push_row(&mut self, row: &AppMenuRow, parent: Option<u8>) -> Result<(), Errno> {
        let at = usize::from(self.len);
        if at == APP_MENU_MAX_TOTAL_ROWS {
            return Err(Errno::NoSpace);
        }
        self.check_shape(row, parent, at)?;
        let mut record = RowRecord {
            parent: parent.unwrap_or(PARENT_NONE),
            ..RowRecord::VACANT
        };
        let mut entry_text = AppMenuEntryText::EMPTY;
        let (mut opens_entry, mut repeatable) = (false, false);
        let mut icon = AppMenuIcon::None;
        let (mut enabled, mut mark, mut role) = (false, AppMenuMark::None, AppMenuRole::Neutral);
        let (label, shortcut, reason) = match *row {
            AppMenuRow::Item(item) => {
                (enabled, mark, role) = (item.enabled, item.mark, item.role);
                record.kind = RowKind::Item(item.id, item.symbol);
                if let Some(entry) = item.entry {
                    if !entry.selected.fits(entry.initial.as_str()) {
                        return Err(Errno::OutOfRange);
                    }
                    record.entry_id = entry.id.get();
                    record.entry_selected = entry.selected;
                    entry_text = entry.initial;
                    opens_entry = entry.opens_on_choose;
                }
                (repeatable, icon) = (item.repeatable, item.icon);
                if item.gives_child {
                    record.more = APP_MENU_ROW_MORE_GIVES_CHILD;
                }
                (item.label, item.shortcut, item.reason)
            }
            AppMenuRow::Separator => (
                AppMenuLabel::EMPTY,
                AppMenuShortcut::EMPTY,
                AppMenuReason::EMPTY,
            ),
            AppMenuRow::Submenu {
                label,
                enabled: opens,
                symbol,
                reason,
            } => {
                record.kind = RowKind::Submenu(symbol);
                enabled = opens;
                (label, AppMenuShortcut::EMPTY, reason)
            }
            AppMenuRow::Info => {
                record.kind = RowKind::Info;
                (
                    AppMenuLabel::EMPTY,
                    AppMenuShortcut::EMPTY,
                    AppMenuReason::EMPTY,
                )
            }
        };
        let (icon_text, icon_flag) = icon.wire();
        // The whole row's text is admitted or none of it is, so a refusal
        // leaves the text block exactly as it was.
        let text_at = usize::from(self.text_len);
        let needed = usize::from(label.len_byte())
            + usize::from(shortcut.len_byte())
            + usize::from(reason.len_byte())
            + usize::from(entry_text.len_byte())
            + icon_text.len();
        let end = text_at.saturating_add(needed);
        if end > APP_MENU_TEXT_BYTES {
            return Err(Errno::NoSpace);
        }
        let mut cursor = text_at;
        for field in [
            &label.raw_bytes()[..usize::from(label.len_byte())],
            &shortcut.raw_bytes()[..usize::from(shortcut.len_byte())],
            &reason.raw_bytes()[..usize::from(reason.len_byte())],
            &entry_text.raw_bytes()[..usize::from(entry_text.len_byte())],
            icon_text,
        ] {
            self.text[cursor..cursor + field.len()].copy_from_slice(field);
            cursor += field.len();
        }
        record.text_at = u16::try_from(text_at).map_err(|_| Errno::NoSpace)?;
        record.label_len = label.len_byte();
        record.shortcut_len = shortcut.len_byte();
        record.reason_len = reason.len_byte();
        record.entry_len = entry_text.len_byte();
        record.icon_len = u8::try_from(icon_text.len()).map_err(|_| Errno::NoSpace)?;
        record.flags = RowRecord::flags_of(
            enabled,
            mark,
            role,
            (
                if icon_text.is_empty() { 0 } else { icon_flag },
                opens_entry,
                repeatable,
            ),
        );
        self.rows[at] = record;
        self.text_len = u16::try_from(end).map_err(|_| Errno::NoSpace)?;
        self.len = self.len.saturating_add(1);
        Ok(())
    }

    /// Whether `row` may be appended at index `at` under `parent`: the one
    /// rule the builder and the wire decoder both apply, so a menu that
    /// crossed the wire is exactly a menu that could have been built.
    fn check_shape(&self, row: &AppMenuRow, parent: Option<u8>, at: usize) -> Result<(), Errno> {
        let depth = match parent {
            None => 1,
            Some(parent) => {
                let parent = usize::from(parent);
                if parent >= at || !self.rows[parent].opens_a_plate() {
                    return Err(Errno::OutOfRange);
                }
                self.depth_of(parent).saturating_add(1)
            }
        };
        // A row deeper than the bound would sit on a plate no chain opens.
        // A parent that is itself an item is checked here rather than at its
        // own push, because whether it has children is not known until they
        // arrive.
        if depth > APP_MENU_MAX_DEPTH {
            return Err(Errno::OutOfRange);
        }
        let plate = parent.unwrap_or(PARENT_NONE);
        if self.rows[..at]
            .iter()
            .filter(|held| held.parent == plate)
            .count()
            >= APP_MENU_MAX_ROWS
        {
            return Err(Errno::NoSpace);
        }
        self.check_ids(row, at)?;
        match row {
            AppMenuRow::Item(item) => {
                let choice_is_field = item.entry.is_some_and(|entry| entry.opens_on_choose);
                if item.label.is_empty()
                    || (item.repeatable && choice_is_field)
                    || (item.gives_child && item.entry.is_some())
                {
                    return Err(Errno::OutOfRange);
                }
            }
            AppMenuRow::Separator => {}
            // A submenu row on the deepest plate would open its plate past
            // the bound and so draw a chevron that opens nothing.
            AppMenuRow::Submenu { label, .. } => {
                if label.is_empty() || depth >= APP_MENU_MAX_DEPTH {
                    return Err(Errno::OutOfRange);
                }
            }
            AppMenuRow::Info => {
                if parent.is_some()
                    || self.rows[..at]
                        .iter()
                        .any(|held| held.kind == RowKind::Info)
                {
                    return Err(Errno::OutOfRange);
                }
            }
        }
        Ok(())
    }

    /// Whether every id `row` states is free: an outcome names a row by id,
    /// so a menu in which two answers spell the same thing is refused.
    ///
    /// A chooseable row may state two — its own and its quick-entry field's —
    /// which is what lets "the user clicked Rename" and "the user typed a
    /// name" be told apart, so both are checked against each other and
    /// against every id already held.
    fn check_ids(&self, row: &AppMenuRow, at: usize) -> Result<(), Errno> {
        let states = match row {
            AppMenuRow::Item(item) => [item.id.get(), item.entry.map_or(0, |e| e.id.get())],
            AppMenuRow::Separator | AppMenuRow::Submenu { .. } | AppMenuRow::Info => [0, 0],
        };
        if states[0] != 0 && states[0] == states[1] {
            return Err(Errno::OutOfRange);
        }
        for id in states.into_iter().filter(|&id| id != 0) {
            if self.rows[..at]
                .iter()
                .any(|held| held.kind.wire_id() == id || held.entry_id == id)
            {
                return Err(Errno::OutOfRange);
            }
        }
        Ok(())
    }

    /// How many bytes of the menu's shared text block are still free.
    ///
    /// What a builder whose rows come from the machine — the installed
    /// applications a submenu offers — reads to decide whether the next row
    /// fits, rather than pushing it and swallowing the refusal.
    #[must_use]
    pub const fn text_remaining(&self) -> usize {
        APP_MENU_TEXT_BYTES - self.text_len as usize
    }

    /// How many plates deep the already-validated row at `index` sits.
    ///
    /// The walk terminates because a parent always names an earlier row.
    fn depth_of(&self, index: usize) -> usize {
        let mut depth = 1;
        let mut at = index;
        while self.rows[at].parent != PARENT_NONE {
            at = usize::from(self.rows[at].parent);
            depth += 1;
        }
        depth
    }
}

/// What a primary click on an application's icon-bar slot does.
///
/// The closed set of answers, declared by the application because only it
/// knows whether a second window means anything to it. Raising is the
/// session's to do — an application cannot restack its own window — so the
/// two mixed answers differ in *when* the click is handed over, not in who
/// raises.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum AppBarClick {
    /// The session raises the application's most recently used window. With
    /// no window there is nothing to raise, and the click does nothing.
    Raise,
    /// The session raises the most recently used window; with none it
    /// delivers [`WindowEvent::AppBarDefault`], so the slot of an
    /// application still resident with its last window closed is the way
    /// back to one.
    RaiseOrOpen,
    /// Every primary click is delivered to the application, window or not —
    /// what an application whose slot means "another one of these" wants.
    Open,
}

impl AppBarClick {
    /// Decode the wire byte, or `None` for a value no declaration could
    /// have carried (fail closed).
    #[must_use]
    pub const fn from_wire(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Raise),
            1 => Some(Self::RaiseOrOpen),
            2 => Some(Self::Open),
            _ => None,
        }
    }

    /// The wire byte for this behaviour.
    #[must_use]
    pub const fn to_wire(self) -> u8 {
        match self {
            Self::Raise => 0,
            Self::RaiseOrOpen => 1,
            Self::Open => 2,
        }
    }

    /// Whether a click reaches the application when it owns **no** window.
    #[must_use]
    pub const fn opens_when_windowless(self) -> bool {
        matches!(self, Self::RaiseOrOpen | Self::Open)
    }
}

/// An application's whole icon-bar declaration: where the bar's events
/// reach it, what its slot's primary click does, and its menu.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct AppBar {
    /// The declaring application's own endpoint the session delivers
    /// [`WindowEvent::AppBarDefault`] and [`WindowEvent::AppBarMenu`] to.
    /// Never a reserved endpoint.
    pub event_endpoint: u64,
    /// What a primary click on the application's slot does.
    pub click: AppBarClick,
    /// The menu a secondary press on the slot opens. Empty means the
    /// application offers no menu, which the session honours by opening
    /// nothing.
    pub menu: AppMenu,
    /// The declaring application's own number for this declaration. The
    /// session never interprets it: it hands it back with every answer this
    /// declaration's menu gives, so an answer chosen before a re-declaration
    /// is resolved against the declaration it was chosen from.
    pub revision: u32,
}

/// The `parent` byte value meaning "this row is at the top level".
///
/// `u8::MAX` rather than zero, so a parent index needs no bias: row 0 is a
/// legitimate submenu parent and spells itself.
const PARENT_NONE: u8 = u8::MAX;

/// The parent index is one byte, and [`PARENT_NONE`] is spent on "no parent",
/// so the row bound has to leave it a value of its own.
const _: () = assert!(APP_MENU_MAX_TOTAL_ROWS < PARENT_NONE as usize);

/// A rectangle of a window's own client pixels, as the window's application
/// states it.
///
/// One type for every window-local region an application names: where a
/// per-gesture menu chain's root plate hangs ([`WindowRequest::OpenMenu`]),
/// and what a tooltip explains ([`WindowRequest::SetTooltip`]). The two ask
/// the same question of the session — *this part of my window* — so a second
/// type would be the same 16 bytes under another name.
///
/// **Window-local, never seat-global.** An application is never told where
/// its window sits on screen, and never learns a pointer position inside a
/// menu, so window-local is the only region it can state truthfully — and it
/// is exactly the coordinate space [`WindowEvent::Pointer`] already hands it,
/// so an application naming the control it just received a press on passes
/// back the very numbers it was given. The session resolves the region
/// against the window's live position itself.
///
/// It is a **region**, not a point, because that is what both readers need: a
/// plate hangs clear of the control that opened it and flips to the region's
/// other side when the screen edge leaves no room, and a tooltip's dwell is
/// armed while the pointer is *inside* the thing being explained. A
/// zero-extent region is the point case — one pixel position — so a context
/// gesture and a menu-bar button share one placement rule rather than
/// needing two.
///
/// The origin is deliberately unconstrained: any signed offset is a
/// legitimate ask about a control that is partly scrolled out of view, and
/// the session clamps what it places onto the screen. Only the far edge is
/// checked, so the arithmetic downstream has no unrepresentable input.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct WindowRegion {
    x: i32,
    y: i32,
    width_px: u32,
    height_px: u32,
}

impl WindowRegion {
    /// An anchor region whose top-left is `x`/`y` client pixels from the
    /// window's own origin. A zero extent anchors at that single point.
    ///
    /// # Errors
    ///
    /// [`Errno::LengthOutOfRange`] if either far edge is not a representable
    /// window-local coordinate.
    pub const fn new(x: i32, y: i32, width_px: u32, height_px: u32) -> Result<Self, Errno> {
        if x.checked_add_unsigned(width_px).is_none() || y.checked_add_unsigned(height_px).is_none()
        {
            return Err(Errno::LengthOutOfRange);
        }
        Ok(Self {
            x,
            y,
            width_px,
            height_px,
        })
    }

    /// Client pixels from the window's left edge.
    #[must_use]
    pub const fn x(self) -> i32 {
        self.x
    }

    /// Client pixels from the window's top edge.
    #[must_use]
    pub const fn y(self) -> i32 {
        self.y
    }

    /// Width of the anchored region; `0` anchors at a point.
    #[must_use]
    pub const fn width_px(self) -> u32 {
        self.width_px
    }

    /// Height of the anchored region; `0` anchors at a point.
    #[must_use]
    pub const fn height_px(self) -> u32 {
        self.height_px
    }

    /// Write the anchor at `at`, in the offsets [`Self::read_at`] reads it
    /// from, so the two cannot disagree about where it sits.
    fn write_to(self, out: &mut [u8], at: usize) {
        put_i32(out, at, self.x);
        put_i32(out, at + 4, self.y);
        put_u32(out, at + 8, self.width_px);
        put_u32(out, at + 12, self.height_px);
    }

    /// Decode and validate the anchor at `at`, refusing an unrepresentable
    /// far edge through the very constructor a builder goes through.
    fn read_at(bytes: &[u8], at: usize) -> Result<Self, Errno> {
        Self::new(
            read_i32(bytes, at),
            read_i32(bytes, at + 4),
            read_u32(bytes, at + 8),
            read_u32(bytes, at + 12),
        )
    }
}

/// Why an accepted menu open never brought a chain up
/// ([`MenuOutcome::Refused`]).
///
/// Closed, and an unknown discriminant on decode fails closed rather than
/// being guessed at. Every reason is a fact about the **seat**, not about the
/// request — a malformed or unauthorised request is refused by the open
/// call itself and mints no open at all — so each one tells the application
/// whether asking again could ever help.
#[repr(u16)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum MenuRefusal {
    /// The desktop has no seat output to place a chain on, or is tearing its
    /// session down. Asking again will not help.
    NoDisplay = 1,
    /// A surface a menu may not displace holds the seat's input — a lock
    /// screen, a system-modal prompt. The application may ask again later;
    /// it must never be able to draw over one itself.
    SeatBusy = 2,
    /// The desktop could not compose the chain's own surfaces. Transient
    /// under memory pressure, so the application may ask again.
    NoResources = 3,
}

impl MenuRefusal {
    /// Recover a refusal reason from its wire discriminant.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for an unknown value (fail closed — never
    /// guess why the desktop refused).
    const fn from_u16(raw: u16) -> Result<Self, Errno> {
        match raw {
            1 => Ok(Self::NoDisplay),
            2 => Ok(Self::SeatBusy),
            3 => Ok(Self::NoResources),
            _ => Err(Errno::OutOfRange),
        }
    }

    /// The wire discriminant of this reason.
    const fn as_u16(self) -> u16 {
        self as u16
    }

    /// This reason in a few words, for the application to state.
    #[must_use]
    pub const fn describe(self) -> &'static str {
        match self {
            Self::NoDisplay => "the desktop has no display to show it on",
            Self::SeatBusy => "a lock screen or system prompt holds the display",
            Self::NoResources => "the desktop is short of memory",
        }
    }
}

/// What became of one accepted menu open: the whole answer, delivered
/// exactly once ([`WindowEvent::MenuClosed`]).
///
/// One type rather than three events, so an application's handling is a
/// total `match` the compiler checks and the engine's "this event answers an
/// open" rule is one variant that cannot drift as the cases grow.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum MenuOutcome {
    /// The user chose the row carrying this id. The session never
    /// interprets an id, and never sends one the opened menu did not carry.
    Chosen(AppMenuItemId),
    /// The user committed the quick-entry field carrying this id
    /// ([`AppMenuEntry`]). The text itself is pulled with
    /// [`WindowRequest::TakeMenuText`], because it is wider than the fixed
    /// event frame.
    ///
    /// Its own answer rather than a [`Chosen`](Self::Chosen) of the row's id,
    /// so an application whose row is chooseable *and* carries a field knows
    /// which of the two the user did without inferring it.
    Entered(AppMenuItemId),
    /// The chain closed without a choice: pressed outside, dismissed with
    /// Escape, displaced by another open, or ended with the seat or the
    /// owning window.
    Dismissed,
    /// The chain never came up, for the stated reason.
    Refused(MenuRefusal),
}

/// Wire discriminant of [`MenuOutcome::Chosen`].
const MENU_OUTCOME_CHOSEN: u16 = 1;
/// Wire discriminant of [`MenuOutcome::Dismissed`].
const MENU_OUTCOME_DISMISSED: u16 = 2;
/// Wire discriminant of [`MenuOutcome::Refused`].
const MENU_OUTCOME_REFUSED: u16 = 3;
/// Wire discriminant of [`MenuOutcome::Entered`].
const MENU_OUTCOME_ENTERED: u16 = 4;

/// A validated window title: bounded UTF-8 with no control characters.
///
/// The title crosses a trust boundary into the session's taskbar and
/// window chrome, so it is validated at construction and again at decode:
/// at most [`WINDOW_TITLE_MAX`] bytes, well-formed UTF-8, and no control
/// characters (no escape sequences, no line breaks) — a malformed title
/// is refused, never sanitised.
#[derive(Copy, Clone, Eq, PartialEq)]
pub struct WindowTitle {
    bytes: [u8; WINDOW_TITLE_MAX],
    len: u8,
}

impl WindowTitle {
    /// Build a title from `text`, validating length and content.
    ///
    /// # Errors
    ///
    /// * [`Errno::LengthOutOfRange`] — longer than [`WINDOW_TITLE_MAX`]
    ///   bytes when UTF-8 encoded.
    /// * [`Errno::OutOfRange`] — contains a control character.
    pub fn new(text: &str) -> Result<Self, Errno> {
        let len = u8::try_from(text.len()).map_err(|_| Errno::LengthOutOfRange)?;
        if text.len() > WINDOW_TITLE_MAX {
            return Err(Errno::LengthOutOfRange);
        }
        if text.chars().any(char::is_control) {
            return Err(Errno::OutOfRange);
        }
        let mut bytes = [0u8; WINDOW_TITLE_MAX];
        bytes[..text.len()].copy_from_slice(text.as_bytes());
        Ok(Self { bytes, len })
    }

    /// The title text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        // The buffer was validated as UTF-8 at construction/decode; an
        // impossible failure yields the empty title, never a panic.
        core::str::from_utf8(&self.bytes[..usize::from(self.len)]).unwrap_or("")
    }

    /// Decode a title from its fixed-width wire image: one length byte's
    /// worth of validated text, with the tail required zero.
    fn from_wire(len: u8, bytes: &[u8; WINDOW_TITLE_MAX]) -> Result<Self, Errno> {
        let len_usize = usize::from(len);
        if len_usize > WINDOW_TITLE_MAX {
            return Err(Errno::LengthOutOfRange);
        }
        if bytes[len_usize..].iter().any(|&b| b != 0) {
            return Err(Errno::BadMagic);
        }
        let text = core::str::from_utf8(&bytes[..len_usize]).map_err(|_| Errno::OutOfRange)?;
        if text.chars().any(char::is_control) {
            return Err(Errno::OutOfRange);
        }
        Ok(Self { bytes: *bytes, len })
    }
}

/// A tooltip's text: at most [`TOOLTIP_TEXT_MAX`] bytes of well-formed UTF-8
/// with no control characters, bounded and validated exactly as a
/// [`WindowTitle`] is.
///
/// **Empty withdraws the tip.** The minimum is zero so one operation both
/// declares and retracts a tooltip: an application that no longer has
/// anything to explain sets empty text rather than reaching for a second
/// "hide" operation there would be no way to keep in step with the first.
pub type TooltipText = BoundedText<0, TOOLTIP_TEXT_MAX>;

impl core::fmt::Debug for WindowTitle {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("WindowTitle").field(&self.as_str()).finish()
    }
}

/// Whether a window is restored, maximized, or fullscreen.
///
/// The three are mutually exclusive, so they travel as one value rather
/// than as a flag beside a state that could contradict it — the same
/// reason [`WindowSizing`] carries its range inside the variant it belongs
/// to. It is the counterpart of that type: the app declares what sizing it
/// supports, and this is the state the window manager put it in.
///
/// The size-toggle control never *reaches* [`Fullscreen`](Self::Fullscreen):
/// it stays the two-way Maximize/Restore toggle, and only the owning
/// application asks for fullscreen, with [`WindowRequest::SetSizeState`]. A
/// fullscreen window withdraws its decoration entirely, so there is no
/// control on screen to show an action for.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum WindowSizeState {
    /// The window occupies its saved logical rectangle.
    #[default]
    Restored,
    /// The window fills the session work area (not the physical display).
    Maximized,
    /// The window covers the whole display, decoration withdrawn.
    Fullscreen,
}

impl WindowSizeState {
    /// Whether the window covers the whole display with its decoration
    /// withdrawn.
    #[must_use]
    pub const fn is_fullscreen(self) -> bool {
        matches!(self, Self::Fullscreen)
    }

    /// The wire discriminant.
    const fn wire(self) -> u8 {
        match self {
            Self::Restored => SIZE_STATE_RESTORED,
            Self::Maximized => SIZE_STATE_MAXIMIZED,
            Self::Fullscreen => SIZE_STATE_FULLSCREEN,
        }
    }

    /// Decode a wire discriminant, refusing any value outside the closed
    /// set rather than defaulting to one.
    const fn from_wire(byte: u8) -> Result<Self, Errno> {
        match byte {
            SIZE_STATE_RESTORED => Ok(Self::Restored),
            SIZE_STATE_MAXIMIZED => Ok(Self::Maximized),
            SIZE_STATE_FULLSCREEN => Ok(Self::Fullscreen),
            _ => Err(Errno::OutOfRange),
        }
    }
}

/// Where [`WindowRequest::RestackWindow`] puts a window against another of
/// its owner's.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum StackPlace {
    /// Directly behind it.
    Behind,
    /// Directly in front of it.
    InFront,
}

impl StackPlace {
    const fn wire(self) -> u8 {
        match self {
            Self::Behind => 0,
            Self::InFront => 1,
        }
    }

    const fn from_wire(byte: u8) -> Result<Self, Errno> {
        match byte {
            0 => Ok(Self::Behind),
            1 => Ok(Self::InFront),
            _ => Err(Errno::OutOfRange),
        }
    }
}

/// Where a window's root-viewport scroll bars stand
/// ([`WindowRequest::SetScrollBars`]).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum ScrollBarPlace {
    /// Beside the client area, the frame grown to hold them, so they cover
    /// none of its pixels.
    Beside,
    /// Over the client area's trailing and bottom edges.
    Over,
}

impl ScrollBarPlace {
    const fn wire(self) -> u8 {
        match self {
            Self::Beside => 0,
            Self::Over => 1,
        }
    }

    const fn from_wire(byte: u8) -> Result<Self, Errno> {
        match byte {
            0 => Ok(Self::Beside),
            1 => Ok(Self::Over),
            _ => Err(Errno::OutOfRange),
        }
    }
}

/// One axis a window's root viewport scrolls along, in its client's physical
/// pixels.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct ScrollSpan {
    /// The content's whole extent along it.
    pub content: u64,
    /// How far into the content the client area shows from, at most
    /// `content`.
    pub offset: u64,
    /// How far one line step scrolls, never nothing.
    pub line: u32,
}

impl ScrollSpan {
    /// Whether the wire carries it: a line step of something, and an offset
    /// within the content.
    #[must_use]
    pub const fn is_well_formed(&self) -> bool {
        self.line != 0 && self.offset <= self.content
    }
}

/// The scroll bars a top-level window declares over its root viewport
/// ([`WindowRequest::SetScrollBars`]): neither axis for none.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct ScrollBars {
    /// Where they stand.
    pub place: ScrollBarPlace,
    /// Up and down.
    pub vertical: Option<ScrollSpan>,
    /// Across.
    pub horizontal: Option<ScrollSpan>,
    /// A step held down repeats; without, each press steps once.
    pub repeats: bool,
}

/// What of its frame a top-level window's application supports
/// ([`WindowRequest::SetFurniture`]): a command it does not support is not in
/// its title band.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct WindowFurniture {
    /// Closing it from its Close control.
    pub closes: bool,
    /// Minimising it.
    pub minimizes: bool,
    /// A title band: a window with none is moved by nothing of its own.
    pub titled: bool,
}

impl WindowFurniture {
    /// What a window's frame offers until its application says otherwise.
    pub const ALL: Self = Self {
        closes: true,
        minimizes: true,
        titled: true,
    };

    const fn wire(self) -> u8 {
        (self.closes as u8) | (self.minimizes as u8) << 1 | (self.titled as u8) << 2
    }

    const fn from_wire(byte: u8) -> Result<Self, Errno> {
        if byte & !0b111 != 0 {
            return Err(Errno::OutOfRange);
        }
        Ok(Self {
            closes: byte & 1 != 0,
            minimizes: byte & 2 != 0,
            titled: byte & 4 != 0,
        })
    }
}

/// Which way a root viewport scrolls.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum ScrollAxis {
    /// Up and down.
    Vertical,
    /// Across.
    Horizontal,
}

impl ScrollAxis {
    const fn wire(self) -> u8 {
        match self {
            Self::Vertical => 0,
            Self::Horizontal => 1,
        }
    }

    const fn from_wire(byte: u8) -> Result<Self, Errno> {
        match byte {
            0 => Ok(Self::Vertical),
            1 => Ok(Self::Horizontal),
            _ => Err(Errno::BadMagic),
        }
    }
}

/// What the user asked of a root viewport's scroll bar
/// ([`WindowEvent::ScrollRequested`]).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum ScrollRequest {
    /// One line towards the content's start, or towards its end.
    Line {
        /// Towards the end.
        forward: bool,
    },
    /// One page either way.
    Page {
        /// Towards the end.
        forward: bool,
    },
    /// To show the content from this offset.
    To(u64),
}

impl ScrollRequest {
    /// The request's kind byte, and the offset it carries: none for a step.
    const fn wire(self) -> (u8, u64) {
        match self {
            Self::Line { forward } => (forward as u8, 0),
            Self::Page { forward } => (2 + forward as u8, 0),
            Self::To(offset) => (4, offset),
        }
    }

    /// The request kind byte `kind` names with `offset`, refusing an unknown
    /// kind and a step that carries an offset.
    const fn from_wire(kind: u8, offset: u64) -> Result<Self, Errno> {
        match (kind, offset) {
            (0, 0) => Ok(Self::Line { forward: false }),
            (1, 0) => Ok(Self::Line { forward: true }),
            (2, 0) => Ok(Self::Page { forward: false }),
            (3, 0) => Ok(Self::Page { forward: true }),
            (4, offset) => Ok(Self::To(offset)),
            _ => Err(Errno::BadMagic),
        }
    }
}

/// Whether a dialog window holds its owner until it closes
/// ([`WindowRequest::CreateDialog`]).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum DialogModality {
    /// It holds nothing: its owner goes on being used while it is up, as a
    /// copy's progress window lets the folder go on being browsed.
    #[default]
    Modeless,
    /// It holds its owner as an alert does: only a release reaches the
    /// owner, a press there raises the dialog, and the owner takes no drop.
    /// For an answer the owner cannot go on without.
    OwnerModal,
}

impl DialogModality {
    const fn wire(self) -> u8 {
        match self {
            Self::Modeless => 0,
            Self::OwnerModal => 1,
        }
    }

    const fn from_wire(byte: u8) -> Result<Self, Errno> {
        match byte {
            0 => Ok(Self::Modeless),
            1 => Ok(Self::OwnerModal),
            _ => Err(Errno::OutOfRange),
        }
    }
}

const SIZE_STATE_RESTORED: u8 = 0;
const SIZE_STATE_MAXIMIZED: u8 = 1;
const SIZE_STATE_FULLSCREEN: u8 = 2;

/// What a clipboard payload is.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum ClipboardKind {
    /// UTF-8 text; the session refuses a payload that is not.
    Text,
    /// Bytes of no stated kind.
    Octets,
    /// A PNG picture; the session refuses a payload that does not begin as
    /// one.
    Png,
}

impl ClipboardKind {
    const fn wire(self) -> u8 {
        match self {
            Self::Text => CLIPBOARD_TEXT,
            Self::Octets => CLIPBOARD_OCTETS,
            Self::Png => CLIPBOARD_PNG,
        }
    }

    const fn from_wire(byte: u8) -> Result<Self, Errno> {
        match byte {
            CLIPBOARD_TEXT => Ok(Self::Text),
            CLIPBOARD_OCTETS => Ok(Self::Octets),
            CLIPBOARD_PNG => Ok(Self::Png),
            _ => Err(Errno::OutOfRange),
        }
    }
}

const CLIPBOARD_EMPTY: u8 = 0;
const CLIPBOARD_TEXT: u8 = 1;
const CLIPBOARD_OCTETS: u8 = 2;
const CLIPBOARD_PNG: u8 = 3;

/// Most bytes the clipboard holds.
///
/// A containment bound on what one application can make the session hold,
/// not a capacity: a larger transfer is a file, which the user moves with the
/// file manager.
pub const CLIPBOARD_MAX_BYTES: usize = 16 * 1024 * 1024;

/// The region a client first offers for a paste: most payloads fit it, and a
/// longer one is offered again at the length the session states. The session
/// maps no paste region longer than this or the payload, whichever is longer.
pub const CLIPBOARD_FIRST_OFFER: usize = 64 * 1024;

/// What the clipboard holds, as [`WindowRequest::GetClipboard`] answers it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ClipboardHeld {
    /// The payload's kind, or `None` when the clipboard is empty.
    pub kind: Option<ClipboardKind>,
    /// The payload's length. When the region offered was shorter, nothing
    /// was copied and this is the length to offer again.
    pub len: u64,
    /// Whether the payload was copied into the region offered.
    pub copied: bool,
}

/// What the pointer shows over a window's client area
/// ([`WindowRequest::SetCursor`]).
///
/// Closed to the shapes content can mean: the frame's resize and move shapes
/// are the window manager's, so an application cannot put them over its
/// content and pass itself off as furniture.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum CursorShape {
    /// The ordinary arrow.
    #[default]
    Arrow,
    /// The text I-beam, over text that takes a caret.
    Text,
    /// The pointing hand, over something that acts when clicked.
    Pointer,
    /// The busy shape, while the content cannot answer.
    Busy,
    /// The open cross, over content where the pointer picks out one pixel.
    Crosshair,
    /// No pointer at all, over content that draws its own or wants none: a
    /// guest machine's screen, or a game's view.
    None,
}

impl CursorShape {
    /// The wire discriminant.
    const fn wire(self) -> u8 {
        match self {
            Self::Arrow => 0,
            Self::Text => 1,
            Self::Pointer => 2,
            Self::Busy => 3,
            Self::Crosshair => 4,
            Self::None => 5,
        }
    }

    /// Decode a wire discriminant, refusing any value outside the closed
    /// set rather than defaulting to one.
    const fn from_wire(byte: u8) -> Result<Self, Errno> {
        match byte {
            0 => Ok(Self::Arrow),
            1 => Ok(Self::Text),
            2 => Ok(Self::Pointer),
            3 => Ok(Self::Busy),
            4 => Ok(Self::Crosshair),
            5 => Ok(Self::None),
            _ => Err(Errno::OutOfRange),
        }
    }
}

/// How a window reads the keyboard while it holds it
/// ([`WindowRequest::SetKeyboardMode`]).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum KeyboardMode {
    /// The keys that type, each repeated while held under the user's own
    /// policy, beside the desktop's shortcuts.
    #[default]
    Text,
    /// As [`Self::Text`], and each key that types nothing — Shift, Ctrl and
    /// Alt among them — as it goes down and comes up: for an application that
    /// reads which keys are held beside what they type.
    TextAndHeld,
    /// Every key going down and coming up — a modifier, a lock and a key that
    /// types nothing among them — and no repeat: a guest machine or a game
    /// repeats what it holds itself. The secure attention key, the capture
    /// chords and a lone tap of Meta stay the desktop's.
    Raw,
}

impl KeyboardMode {
    /// The wire discriminant.
    const fn wire(self) -> u8 {
        match self {
            Self::Text => 0,
            Self::Raw => 1,
            Self::TextAndHeld => 2,
        }
    }

    /// Decode a wire discriminant, refusing any value outside the closed set.
    const fn from_wire(byte: u8) -> Result<Self, Errno> {
        match byte {
            0 => Ok(Self::Text),
            1 => Ok(Self::Raw),
            2 => Ok(Self::TextAndHeld),
            _ => Err(Errno::OutOfRange),
        }
    }
}

/// How the window manager may size one window: fixed at its create
/// geometry, or resizable within the range of clients the app can lay out.
///
/// The facts travel as one value rather than as a flag beside numbers that
/// could contradict it: a window that is never resized has no range to be
/// measured against, so "fixed, minimum 640×480" is a statement that cannot
/// be built, encoded, or decoded, and neither is a maximum below its own
/// minimum.
///
/// One definition serves every half — the app fills it in for
/// [`WindowRequest::Create`] and [`WindowRequest::CreateTool`], and the
/// session's window engine hands its host the same value — so they cannot
/// drift. A tool window is offered its resize edges alone, never the size
/// toggle.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum WindowSizing {
    /// Neither a resize grabber nor a live maximize/restore size toggle is
    /// offered, and the window never receives a [`WindowEvent::Resized`]:
    /// its create geometry is its only size.
    #[default]
    Fixed,
    /// A resize grabber and a live maximize/restore size toggle are offered,
    /// and each new client extent arrives as [`WindowEvent::Resized`]; the
    /// app re-lays-out and re-maps its frame region with
    /// [`WindowRequest::Resize`].
    Resizable {
        /// Smallest client width, in physical pixels, an interactive resize
        /// may reach; `0` declares no minimum of the app's own, leaving the
        /// frame furniture's floor to stand alone.
        ///
        /// The window manager is the enforcer, never the app: a drag stops
        /// at the larger of this and the furniture floor, so the app lays
        /// out at exactly the size it is told. An app that resized itself
        /// back up instead would fight the drag, frame by frame.
        min_width_px: u32,
        /// Smallest client height, in physical pixels, on the same terms as
        /// [`min_width_px`](Self::Resizable::min_width_px).
        min_height_px: u32,
        /// Largest client width, in physical pixels, an interactive resize
        /// may reach; `0` declares no maximum of the app's own, so the drag
        /// and the size toggle are bounded only by the desktop.
        ///
        /// An app whose content stops growing — a board of square cells, a
        /// fixed-column instrument panel — gains nothing but dead margin
        /// past a certain size, and a maximize that filled the screen with
        /// margin is a worse answer than one that grows the window as far as
        /// it is useful. The window manager is again the enforcer, so the
        /// app never shrinks itself back and fights the drag.
        max_width_px: u32,
        /// Largest client height, in physical pixels, on the same terms as
        /// [`max_width_px`](Self::Resizable::max_width_px).
        max_height_px: u32,
    },
}

impl WindowSizing {
    /// Whether the window manager presents this window as resizable.
    #[must_use]
    pub const fn resizable(self) -> bool {
        matches!(self, Self::Resizable { .. })
    }

    /// The smallest client width an interactive resize may reach, or `0`
    /// where none is declared — including a fixed window, which is never
    /// resized at all.
    #[must_use]
    pub const fn min_width_px(self) -> u32 {
        match self {
            Self::Fixed => 0,
            Self::Resizable { min_width_px, .. } => min_width_px,
        }
    }

    /// The smallest client height an interactive resize may reach, on the
    /// same terms as [`min_width_px`](Self::min_width_px).
    #[must_use]
    pub const fn min_height_px(self) -> u32 {
        match self {
            Self::Fixed => 0,
            Self::Resizable { min_height_px, .. } => min_height_px,
        }
    }

    /// The largest client width an interactive resize may reach, or `0`
    /// where none is declared — including a fixed window, which is never
    /// resized at all.
    #[must_use]
    pub const fn max_width_px(self) -> u32 {
        match self {
            Self::Fixed => 0,
            Self::Resizable { max_width_px, .. } => max_width_px,
        }
    }

    /// The largest client height an interactive resize may reach, on the
    /// same terms as [`max_width_px`](Self::max_width_px).
    #[must_use]
    pub const fn max_height_px(self) -> u32 {
        match self {
            Self::Fixed => 0,
            Self::Resizable { max_height_px, .. } => max_height_px,
        }
    }
}

/// One window-channel operation (`plans/APPWIN.md` AW2).
///
/// Every request acts on the caller's **own** windows: the session derives
/// ownership from the kernel-attested identity of the in-flight caller,
/// never from a claimed id, so the window id here is a name, not a
/// credential.
// `SetAppBar` carries its whole bounded menu inline: a fixed-frame wire
// request is `Copy` and allocation-free, so the enum's size is its largest
// variant's by design. Boxing to equalise the variants would force an
// allocation into an ABI decode type and drop `Copy` — the wrong trade for a
// transient per-call request that is encoded and dropped, never stored in
// bulk — so the size difference is deliberate.
#[allow(clippy::large_enum_variant)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum WindowRequest {
    /// Open a window over the caller's granted frame region: map the
    /// region once, validate the frame layout, and list the window under
    /// `title`, named `window_id`. The reply is the status alone, so the
    /// caller may go on to title and present the window before it lands.
    Create {
        /// The id the caller names the window by ([`ObjectIds`]).
        window_id: u64,
        /// The `shm_grant` handle minted to the session's serving task,
        /// naming the region that holds the window's frames back-to-back.
        shm_handle: u64,
        /// The caller's own endpoint the session delivers this window's
        /// [`WindowEvent`]s to. Never a reserved endpoint.
        event_endpoint: u64,
        /// Frames laid out back-to-back in the region
        /// (`1..=WINDOW_MAX_FRAMES`).
        frame_count: u32,
        /// Window width in pixels; never zero.
        width_px: u32,
        /// Window height in pixels; never zero.
        height_px: u32,
        /// Bytes between consecutive scanlines; at least one scanline.
        stride_bytes: u32,
        /// Pixel encoding of the frames.
        format: DisplayFormat,
        /// The window's title, listed on the taskbar.
        title: WindowTitle,
        /// Whether the window manager may resize this window, and the
        /// smallest client it may be resized to.
        sizing: WindowSizing,
    },
    /// Open an **undecorated, app-positioned popup surface** stacked
    /// directly above the caller's own window `parent_window_id`: a
    /// context menu or a settings sheet that must not be clipped by the
    /// bounds of the window that owns it (`plans/APPWIN.md`).
    ///
    /// A popup differs from a top-level [`Self::Create`] in kind, not
    /// degree, so it is its own operation rather than extra `Create`
    /// fields: it carries no title (a popup is never a taskbar entry) and
    /// no resizability (a popup is a fixed-size transient), and it is
    /// positioned by an offset **relative to the parent window's client
    /// origin** — an app is never told its own window's screen position,
    /// so the session resolves the absolute point and clamps the whole
    /// popup onto the screen. The popup is undecorated: the window manager
    /// draws it no frame furniture, exactly like the session's own trusted
    /// modal surfaces.
    ///
    /// It counts against the same per-client window budget as
    /// [`Self::Create`], so "popup" cannot be used to exceed the cap, and is
    /// named and answered as `Create` is; [`Self::Present`] and
    /// [`Self::Close`] act on its id unchanged. Closing the parent window
    /// closes its popups with it.
    CreatePopup {
        /// The id the caller names the popup by ([`ObjectIds`]).
        window_id: u64,
        /// The caller's own window the popup is anchored above and owned
        /// by; never zero.
        parent_window_id: u64,
        /// The `shm_grant` handle minted to the session's serving task,
        /// naming the region that holds the popup's frames back-to-back.
        shm_handle: u64,
        /// The caller's own endpoint the session delivers this popup's
        /// [`WindowEvent`]s to. Never a reserved endpoint.
        event_endpoint: u64,
        /// Frames laid out back-to-back in the region
        /// (`1..=WINDOW_MAX_FRAMES`).
        frame_count: u32,
        /// Popup width in pixels; never zero.
        width_px: u32,
        /// Popup height in pixels; never zero.
        height_px: u32,
        /// Bytes between consecutive scanlines; at least one scanline.
        stride_bytes: u32,
        /// Pixel encoding of the frames.
        format: DisplayFormat,
        /// Horizontal offset of the popup's top-left from the parent
        /// window's client origin, in physical pixels; may be negative.
        offset_x: i32,
        /// Vertical offset of the popup's top-left from the parent
        /// window's client origin, in physical pixels; may be negative.
        offset_y: i32,
    },
    /// Open a **tool window**: a floating palette hung above the caller's
    /// own top-level window `parent_window_id`, which the window manager
    /// frames with a mini title bar the user moves it by
    /// (`plans/APPWIN.md` AW7).
    ///
    /// A popup's sibling rather than a kind of one: like a popup it is a
    /// transient — above its parent, off the taskbar and the window picker,
    /// placed relative to the parent's client origin, closed with it and
    /// hidden while it is minimised — and unlike one it is titled, framed,
    /// moved by the user, and takes the keyboard only when pressed. While
    /// the user moves it, its moves are reported to its owner relative to
    /// the parent ([`WindowEvent::ToolMoved`]). The geometry is the client
    /// area's: the band and rim are the window manager's. One whose `sizing`
    /// is resizable is given resize edges — never a maximize — and told each
    /// size the user gives it as [`WindowEvent::Resized`], as a window is. It
    /// counts against the same budget and is named and answered as
    /// [`Self::Create`] is.
    CreateTool {
        /// The id the caller names the tool window by ([`ObjectIds`]).
        window_id: u64,
        /// The caller's own top-level window the tool window belongs to;
        /// never zero, and never a transient itself.
        parent_window_id: u64,
        /// The `shm_grant` handle minted to the session's serving task,
        /// naming the region that holds the tool window's frames.
        shm_handle: u64,
        /// The caller's own endpoint the session delivers this tool
        /// window's [`WindowEvent`]s to. Never a reserved endpoint.
        event_endpoint: u64,
        /// Frames laid out back-to-back in the region
        /// (`1..=WINDOW_MAX_FRAMES`).
        frame_count: u32,
        /// Client width in pixels; never zero.
        width_px: u32,
        /// Client height in pixels; never zero.
        height_px: u32,
        /// Bytes between consecutive scanlines; at least one scanline.
        stride_bytes: u32,
        /// Pixel encoding of the frames.
        format: DisplayFormat,
        /// Horizontal offset of the client's top-left from the parent's
        /// client origin, in physical pixels; may be negative.
        offset_x: i32,
        /// Vertical offset of the client's top-left from the parent's client
        /// origin, in physical pixels; may be negative.
        offset_y: i32,
        /// Where along the mini title band, in pixels from the client's left
        /// edge, the pointer holds the tool window when the parent still
        /// holds the primary press that asked for it: the session hands that
        /// press over to a move of the new window, so a palette torn out of a
        /// window goes on following it. `None`, or a press already let go,
        /// opens it at the offset. Less than `width_px`.
        carry: Option<u32>,
        /// What its mini title bar reads.
        title: WindowTitle,
        /// Whether the user may resize it, and within what range of clients;
        /// restatable with [`Self::SetSizing`] as a window's is.
        sizing: WindowSizing,
    },
    /// Open a dialog window: a form, a question or the progress of an
    /// operation, drawn by the caller and owned by one of its top-level
    /// windows (`plans/APPWIN.md`).
    ///
    /// A transient as a tool window is — above its owner, off the taskbar and
    /// the window picker, closed and hidden with it — but placed by the
    /// session, centred over its owner and held on screen, and framed as a
    /// dialog: a title band reading `title` beside the application's
    /// attested name, and no resize edge. The geometry is the client area's,
    /// sized by the caller to its content. It counts against the same budget
    /// and is named and answered as [`Self::Create`] is.
    CreateDialog {
        /// The id the caller names the dialog by ([`ObjectIds`]).
        window_id: u64,
        /// The caller's own top-level window the dialog belongs to; never
        /// zero, and never a transient itself.
        owner_window_id: u64,
        /// The `shm_grant` handle minted to the session's serving task,
        /// naming the region that holds the dialog's frames.
        shm_handle: u64,
        /// The caller's own endpoint the session delivers this dialog's
        /// [`WindowEvent`]s to. Never a reserved endpoint.
        event_endpoint: u64,
        /// Frames laid out back-to-back in the region
        /// (`1..=WINDOW_MAX_FRAMES`).
        frame_count: u32,
        /// Client width in pixels; never zero.
        width_px: u32,
        /// Client height in pixels; never zero.
        height_px: u32,
        /// Bytes between consecutive scanlines; at least one scanline.
        stride_bytes: u32,
        /// Pixel encoding of the frames.
        format: DisplayFormat,
        /// Whether it holds its owner until it closes.
        modality: DialogModality,
        /// What its title band reads beside the application's name.
        title: WindowTitle,
    },
    /// Open a window attached to `on`, a window of the caller's own or the
    /// desktop: a pane of a hosted desktop, kept at its offset from there
    /// wherever a parent goes and however its frame changes.
    ///
    /// On a window it stands in front of that parent within its family,
    /// after any window attached there before it, and is hidden, shown and
    /// closed with the parent, a window attached to it with it. It takes the
    /// keyboard only when pressed, and its parent's frame shows as active
    /// while it does. On the desktop it is as [`AttachedOn::Desktop`] says.
    /// Neither the user nor the window manager moves or resizes it, and it is
    /// not on the taskbar or the window picker. Borderless, or `framed` with
    /// the window manager's rim and no title band, around which it may
    /// declare scroll bars ([`Self::SetScrollBars`]).
    ///
    /// Admitted only to an application whose signed manifest declares it
    /// hosts a foreign desktop ([`crate::APPINFO_FLAG_HOSTS_DESKTOP`]); any
    /// other is refused [`Errno::PermissionDenied`]. Counted against the
    /// budget [`Self::Create`] is, and named and answered as it is.
    CreateAttached {
        /// The id the caller names the window by ([`ObjectIds`]).
        window_id: u64,
        /// What it is attached to.
        on: AttachedOn,
        /// The `shm_grant` handle minted to the session's serving task,
        /// naming the region that holds its frames back-to-back.
        shm_handle: u64,
        /// The caller's own endpoint the session delivers its
        /// [`WindowEvent`]s to. Never a reserved endpoint.
        event_endpoint: u64,
        /// Frames laid out back-to-back in the region
        /// (`1..=WINDOW_MAX_FRAMES`).
        frame_count: u32,
        /// Client width in pixels; never zero.
        width_px: u32,
        /// Client height in pixels; never zero.
        height_px: u32,
        /// Bytes between consecutive scanlines; at least one scanline.
        stride_bytes: u32,
        /// Pixel encoding of the frames.
        format: DisplayFormat,
        /// Its client's left from what it is attached to, in physical
        /// pixels, within [`ATTACHED_OFFSET_MOST`] either side.
        offset_x: i32,
        /// Its client's top from there, in physical pixels, within
        /// [`ATTACHED_OFFSET_MOST`] either side.
        offset_y: i32,
        /// Whether the window manager frames it with its rim: never one on
        /// the desktop.
        framed: bool,
    },
    /// Show frame `frame_index` of window `window_id`, of which only
    /// `damage` changed since the previously presented frame.
    ///
    /// The session reads the frame where it lies for as long as it shows it.
    /// The answer hands the client the frame after it, the first after the
    /// last: frames are drawn in turn, each once the present before it is
    /// answered.
    ///
    /// The session finishes the present with a [`WindowEvent::FramePresented`]
    /// naming `serial` or a later serial of the window, unless the window
    /// closes first.
    Present {
        /// The window being presented (from the `Create` reply).
        window_id: u64,
        /// Index of the frame inside the window's region, or past its last, that
        /// of one it was lent ([`Self::TakeFrames`]).
        frame_index: u32,
        /// The client's number for this present: nonzero and above every
        /// serial the window presented before, or the present is refused.
        serial: u64,
        /// The changed rectangles, each non-empty: the edits themselves, so
        /// the session recomposes what moved rather than the box spanning it.
        damage: DamageList,
    },
    /// Take the frames the desktop offered window `window_id`
    /// ([`WindowEvent::FramesOffered`]), for the caller's device to draw in: the
    /// display shows them where they lie, every pixel opaque.
    ///
    /// Presents may name them from the answer on, as the frames after the window's
    /// own: the first lent is the one past its region's last. Each present's answer
    /// hands over the next of whichever of the two its frame is one of. They are the
    /// window's until it is told [`WindowEvent::FramesTaken`], gives them back or is
    /// [resized](Self::Resize), and a present naming one after that is refused as one
    /// naming no frame of the window's is.
    TakeFrames {
        /// The window (from the `Create` reply).
        window_id: u64,
    },
    /// Give back the frames of set `set`, which window `window_id` was lent: its
    /// presents name its own from now on.
    ReturnFrames {
        /// The window (from the `Create` reply).
        window_id: u64,
        /// The set given back.
        set: u64,
    },
    /// Close window `window_id`, tearing down its region mapping and its
    /// taskbar entry.
    Close {
        /// The window being closed.
        window_id: u64,
    },
    /// Re-map window `window_id`'s frame region at a new geometry, keeping
    /// the same window id, owner, event endpoint, and taskbar entry.
    ///
    /// A resizable app issues this after the window manager tells it a new
    /// client size (`WindowEvent::Resized`): it allocates a fresh frame
    /// region of the new geometry, grants it to the session, and re-maps
    /// the *existing* window onto it, so a resize/maximize keeps the window
    /// identity rather than opening a new window. The session drops the old
    /// mapping and adopts the new one; the frame layout is validated
    /// exactly as [`Self::Create`].
    Resize {
        /// The window being resized (from the `Create` reply).
        window_id: u64,
        /// The `shm_grant` handle for the new frame region.
        shm_handle: u64,
        /// Frames laid out back-to-back in the new region
        /// (`1..=WINDOW_MAX_FRAMES`).
        frame_count: u32,
        /// New window width in pixels; never zero.
        width_px: u32,
        /// New window height in pixels; never zero.
        height_px: u32,
        /// Bytes between consecutive scanlines; at least one scanline, of
        /// the window or of its view.
        stride_bytes: u32,
        /// Pixel encoding of the new frames.
        format: DisplayFormat,
        /// The picture each frame carries after the window's own rows, if
        /// it carries one.
        view: Option<WindowView>,
        /// Whether the frames are of a size the window has since been told to
        /// leave: they are shown in it until those of its own come, and its size
        /// stays what it is.
        interim: bool,
    },
    /// Retitle window `window_id`, replacing the title given at
    /// [`Self::Create`] with `title`.
    ///
    /// A window's title is not fixed at birth: an app whose window shows a
    /// changing subject — the folder a file manager is browsing, the
    /// document an editor holds — names that subject in its title bar. The
    /// session applies the new title to the window's chrome and to its
    /// taskbar entry together, so the two can never disagree.
    ///
    /// The title is the same bounded, control-character-refusing
    /// [`WindowTitle`] a `Create` carries, and the request acts only on a
    /// window the caller owns.
    SetTitle {
        /// The caller's own window being retitled (from the `Create`
        /// reply).
        window_id: u64,
        /// The window's new title.
        title: WindowTitle,
    },
    /// Restate window `window_id`'s sizing contract, replacing the range
    /// given at [`Self::Create`], or at [`Self::CreateTool`] for a tool
    /// window.
    ///
    /// A window's resize range is no more fixed at birth than its title is:
    /// an app whose content constraints change — a board of square cells
    /// switching to a larger board, a terminal remeasuring its floor after
    /// a font change, any layout whose smallest and largest useful client
    /// move with the desktop's density — restates them here. Left unstated,
    /// the window manager would go on enforcing the range of content the app
    /// is no longer showing, and a drag would hold the window at a floor or
    /// a ceiling that means nothing.
    ///
    /// What may change is the *range*, not whether the window is resizable
    /// at all: that decides the frame furniture it was decorated with, so a
    /// sizing whose kind differs from the window's is refused rather than
    /// half-applied. The request acts only on a window the caller owns.
    ///
    /// The range binds the window as it stands, too: one the new range no
    /// longer holds — content that shrank beneath a ceiling — is brought
    /// inside it and answered with a [`WindowEvent::Resized`], so an app
    /// states what its content needs and never resizes itself to match. A
    /// drag in progress is held to the new range at once, from where the
    /// pointer rests, and answered the same way, so content that grew as the
    /// window narrowed can be dragged taller in the same gesture; a fullscreen
    /// window is not bound. An app that wants one size
    /// within the new range asks for it *before* restating, so it is already
    /// inside when the range arrives.
    SetSizing {
        /// The caller's own window whose range is restated (from the
        /// `Create` reply).
        window_id: u64,
        /// The range the window manager is to hold the window to from here
        /// on.
        sizing: WindowSizing,
    },
    /// Open top-level window `window_id`, the caller's own and not yet shown,
    /// with its client's top left corner `x` across and `y` down the work
    /// area, in physical pixels: how a foreign desktop's windows stand where
    /// its programs put them, its screen being the work area. Kept as
    /// reachable as a window the user drags; how far from there that puts it
    /// is told with [`WindowEvent::Moved`].
    ///
    /// Admitted to a bundle whose signed manifest declares that it hosts a
    /// foreign desktop alone, since a window so placed knows its place on
    /// the work area for good: [`Errno::PermissionDenied`] otherwise.
    /// Refused with [`Errno::Busy`] once the window has been shown.
    PlaceWindow {
        /// The caller's own top-level window.
        window_id: u64,
        /// Its client's left, from the work area's.
        x: i32,
        /// Its client's top, from the work area's.
        y: i32,
    },
    /// Move window `window_id`, one the caller placed with
    /// [`Self::PlaceWindow`], `dx` across and `dy` down in physical pixels,
    /// kept as reachable as a window the user drags. What of that distance it
    /// did not go is told with [`WindowEvent::Moved`]. Distances add, so the
    /// owner and the user may move it at once and both still know where it
    /// stands. Refused with [`Errno::SeatBusy`] while the user is moving or
    /// resizing the window, which [`WindowEvent::Moved`] says the end of,
    /// carrying a drag, or a modal surface holds it, and [`Errno::Busy`]
    /// while it fills the screen.
    MoveWindow {
        /// The caller's own placed window.
        window_id: u64,
        /// The distance across, rightwards.
        dx: i32,
        /// The distance down.
        dy: i32,
    },
    /// Put window `window_id` directly behind or in front of `anchor`, both
    /// the caller's own top-level windows. It is never lifted over another
    /// application's window: a restack that would is refused. Where the
    /// caller's windows then stand is told with [`WindowEvent::Restacked`].
    RestackWindow {
        /// The caller's own top-level window moved.
        window_id: u64,
        /// The caller's own top-level window it goes against.
        anchor: u64,
        /// Which side of `anchor`.
        place: StackPlace,
    },
    /// Say what of its frame the caller's own top-level window `window_id`
    /// supports; until it does, everything. Restatable.
    SetFurniture {
        /// The caller's own top-level window.
        window_id: u64,
        /// What it supports.
        furniture: WindowFurniture,
    },
    /// Give the caller's own top-level window, or framed attached window,
    /// `window_id` the scroll bars `bars` declares, drawn and worked by the
    /// window manager, or none where it declares neither axis. Nothing
    /// scrolls by itself: each scroll the user asks for is told with
    /// [`WindowEvent::ScrollRequested`], and the window restates its bars
    /// where it scrolled.
    SetScrollBars {
        /// The caller's own top-level or framed attached window.
        window_id: u64,
        /// The bars.
        bars: ScrollBars,
    },
    /// Put the caller's own attached window `window_id`
    /// ([`Self::CreateAttached`]) `offset_x` across and `offset_y` down from
    /// what it is attached to, in physical pixels. Exactly there: an attached
    /// window is kept on screen by nothing but its parent. One on the desktop
    /// goes there with the next frame it presents, so that what it shows and
    /// where never disagree.
    PlaceAttached {
        /// The caller's own attached window.
        window_id: u64,
        /// Its client's left from what it is attached to, within
        /// [`ATTACHED_OFFSET_MOST`] either side.
        offset_x: i32,
        /// Its client's top from there, within [`ATTACHED_OFFSET_MOST`]
        /// either side.
        offset_y: i32,
    },
    /// Ask for window `window_id` to be put into `state` — the app's half
    /// of exclusive fullscreen, and the only way a window reaches
    /// [`WindowSizeState::Fullscreen`].
    ///
    /// The window manager decides, and answers with the state it actually
    /// applied as a [`WindowEvent::Resized`]. It is a request rather than a
    /// command because the state is the session's to grant: a window that
    /// cannot be sized at all, or one asking while it does not hold the
    /// seat, is refused and stays where it is. Asking for the state already
    /// in force changes nothing.
    ///
    /// Fullscreen is not a second display path. The window manager sizes
    /// the surface to the scan-out, withdraws its decoration, and raises it
    /// — the present still goes through the one display path every other
    /// window uses. An app never reaches the framebuffer itself.
    ///
    /// Leaving fullscreen means asking for the state to return to, and
    /// the window manager applies exactly that. The pre-maximize geometry
    /// survives the round trip, so a window that maximized, went
    /// fullscreen, and came back maximized still restores to where it
    /// began. The request acts only on a window the caller owns.
    SetSizeState {
        /// The caller's own window whose state is asked to change (from the
        /// `Create` reply).
        window_id: u64,
        /// The state asked for.
        state: WindowSizeState,
    },
    /// Set what the pointer shows over the client area of the caller's own
    /// window `window_id` until the next such request.
    ///
    /// One shape per window: an application whose content has regions of
    /// different kinds restates it as the pointer crosses them. The frame
    /// keeps its own shapes whatever this says.
    SetCursor {
        /// The caller's own window (from the `Create` reply).
        window_id: u64,
        /// The shape.
        shape: CursorShape,
    },
    /// Set how the caller's own window `window_id` reads the keyboard while it
    /// holds it, until the next such request.
    SetKeyboardMode {
        /// The caller's own window (from the `Create` reply).
        window_id: u64,
        /// How it reads the keyboard.
        mode: KeyboardMode,
    },
    /// Lock the pointer to the caller's own window `window_id`, or let it go.
    ///
    /// A lock is granted only while the window holds the keyboard and the
    /// pointer is over its client area, and is otherwise `PermissionDenied`.
    /// While it holds, the pointer stays where it was and is drawn nowhere,
    /// its motion reaches the window as [`WindowEvent::PointerMotion`] in the
    /// device's own counts, and its buttons and wheel reach the window at that
    /// place wherever the device moves. The desktop ends a lock whenever the
    /// window loses the keyboard, a surface of the desktop's own takes the
    /// seat, or the user taps Meta alone, and every start and end is told with
    /// [`WindowEvent::PointerLock`]; a lock the desktop ended is asked for
    /// again, never resumed.
    LockPointer {
        /// The caller's own window (from the `Create` reply).
        window_id: u64,
        /// Whether the pointer is to be locked to it.
        locked: bool,
    },
    /// Raise the caller's own window `window_id` and give it the keyboard.
    ///
    /// Restacking is the session's: it is honoured only while the caller holds
    /// an **activation** — one of its windows already has the keyboard (the
    /// user is working in it), or the session handed it a one-shot activation
    /// with a user-driven [`WindowEvent::AppBarDefault`],
    /// [`WindowEvent::AppBarMenu`] or [`WindowEvent::OpenRequested`] — and is
    /// otherwise `PermissionDenied`. An activation is spent by its first use.
    /// So an application asked to show a folder it already shows brings that
    /// window forward instead of opening a second, and nothing can raise
    /// itself over the user's work unbidden.
    ActivateWindow {
        /// The caller's own window (from the `Create` reply).
        window_id: u64,
    },
    /// Put the first `len` bytes of the shared-memory region `shm_handle`,
    /// which the caller granted the session, on the clipboard as `kind`.
    ///
    /// Honoured only from the window holding keyboard focus, so a program
    /// the user is not working in cannot put words in the user's mouth. The
    /// session copies the payload out and then checks it, so the region
    /// changing under it cannot pass anything unchecked; the payload it
    /// replaces is wiped.
    SetClipboard {
        /// The caller's own window, which must hold keyboard focus.
        window_id: u64,
        /// The region holding the payload, granted to the session.
        shm_handle: u64,
        /// The payload's length, at most [`CLIPBOARD_MAX_BYTES`].
        len: u64,
        /// What the payload is.
        kind: ClipboardKind,
    },
    /// Copy what the clipboard holds into the shared-memory region
    /// `shm_handle`, which the caller granted the session, and answer what
    /// it holds ([`ClipboardHeld`]).
    ///
    /// Honoured only from the window holding keyboard focus, so a program
    /// running behind the user's back cannot read what they copied. A region
    /// too short for the payload is left untouched and the answer says how
    /// long to offer.
    GetClipboard {
        /// The caller's own window, which must hold keyboard focus.
        window_id: u64,
        /// The region to copy into, granted to the session.
        shm_handle: u64,
    },
    /// Ask the session to run its **trusted file picker** for window
    /// `window_id` (`plans/CAPABILITY_USE.md` CU6). The reply is only the
    /// acceptance: the pick is asynchronous — the user browses in the
    /// session's own UI under the session's own authority — and concludes
    /// with a [`WindowEvent::FilePicked`] (carrying a one-shot `fd_redeem`
    /// handle for the chosen file, write-only to save, and to open read-only
    /// or — for an application whose signed manifest edits documents, where
    /// the user may write it — read-write), a [`WindowEvent::FolderPicked`]
    /// for a folder's files, a [`WindowEvent::SubtreePicked`] for a folder
    /// handed over, a [`WindowEvent::PathPicked`] for a folder named, or a
    /// [`WindowEvent::PickCancelled`] delivered to the
    /// window's event endpoint. One pick may be pending per window and
    /// [`PICK_MAX_OPEN`] per application, one of them a folder's: past the
    /// window's it is refused `AlreadyExists`, past the application's
    /// `LimitExceeded`. Picks of different applications run at once; the
    /// desktop refuses one past what it shows together (`Busy`), or while a
    /// lock or a system prompt holds the seat (`SeatBusy`).
    PickFile {
        /// The requesting app's own window the pick concludes to.
        window_id: u64,
        /// What the user is asked to choose.
        purpose: PickPurpose,
    },
    /// Take the name of the file or folder window `window_id`'s last pick
    /// chose, once its [`WindowEvent::FilePicked`] or
    /// [`WindowEvent::SubtreePicked`] has arrived: a title for what the
    /// application could not otherwise name, since the delegation it holds
    /// carries no path. One-shot; the reply is a [`decode_picked_name_reply`]
    /// frame, and `NotFound` once taken or before any pick concluded with a
    /// file or a folder.
    TakePickedName {
        /// The window whose pick concluded.
        window_id: u64,
    },
    /// Take the next file window `window_id`'s last folder pick delegated,
    /// once its [`WindowEvent::FolderPicked`] has arrived: the `fd_redeem`
    /// handle and the file's name, together. The reply is a
    /// [`decode_picked_file_reply`] frame, and `NotFound` once every file
    /// is taken.
    TakePickedFile {
        /// The window whose folder pick concluded.
        window_id: u64,
    },
    /// Take the path window `window_id`'s last folder-path pick chose, once
    /// its [`WindowEvent::PathPicked`] has arrived. One-shot; the reply is a
    /// [`decode_path_reply`] frame, and `NotFound` once taken.
    TakePickedPath {
        /// The window whose pick concluded.
        window_id: u64,
    },
    /// Hand the session the drag the user began on `items` in window
    /// `window_id`, while the press that began it is still held there.
    ///
    /// Only a name, the filetype its volume records, a count and how each item
    /// shown is pictured cross: what the plate says, what an application
    /// slot's declared types are matched against, and what the cards are drawn
    /// from. The dragging application keeps the items and performs every drop
    /// itself ([`WindowEvent::DragEnded`]), so no authority reaches the
    /// session: the only paths of its own that cross are those a bundle's or a
    /// RISC OS application's own picture is read from ([`DragOwnIcon`]), which
    /// the session reads under its own identity and answers nothing of. While
    /// the pointer is over one of the application's own windows or the desktop
    /// the session reports where ([`WindowEvent::DragOver`]) and shows the
    /// verdict the application answers ([`WindowRequest::DragVerdict`]).
    BeginDrag {
        /// The window the drag began in.
        window_id: u64,
        /// What is dragged.
        items: DragItems,
    },
    /// Take the application window `window_id`'s drag was dropped on, once its
    /// [`WindowEvent::DragEnded`] said it was. One-shot; the reply is a
    /// [`decode_drop_target_reply`] frame, and `NotFound` otherwise.
    TakeDropTarget {
        /// The window the drag began in.
        window_id: u64,
    },
    /// Answer the [`WindowEvent::DragOver`] numbered `serial` for the drag
    /// window `window_id` began: what dropping there would do, or `None` to
    /// refuse. The session shows the answer on the pointer and drops with the
    /// last one shown; an answer for a superseded report is not shown.
    DragVerdict {
        /// The window the drag began in.
        window_id: u64,
        /// The report being answered.
        serial: u32,
        /// What a drop there would do, or `None` to refuse it.
        verdict: Option<DropOperation>,
    },
    /// Read the desktop folder the [`WindowEvent::DragOver`] or
    /// [`WindowEvent::DragEnded`] numbered `serial` named, for the drag window
    /// `window_id` began. The folder is held for every report made while the
    /// pointer stays on it, so a report superseded there still reads it. The
    /// reply is a [`decode_path_reply`] frame, and `NotFound` once the
    /// pointer has gone elsewhere.
    QueryDragSpot {
        /// The window the drag began in.
        window_id: u64,
        /// The report that named the folder.
        serial: u32,
    },
    /// Answer the [`WindowEvent::SaveOffered`] numbered `serial` over window
    /// `window_id`: whether a drop there saves the document into a folder the
    /// caller names. Shown on the pointer while the offer still describes
    /// where it is.
    SaveOfferAnswer {
        /// The window the offer is over.
        window_id: u64,
        /// The offer being answered.
        serial: u32,
        /// Whether a drop there saves the document.
        accepts: bool,
    },
    /// Answer the drop [`WindowEvent::SaveOfferEnded`] numbered `serial`
    /// reported on window `window_id`, once: `location` is a
    /// `fd_grant_location` handle the caller minted to the session from a
    /// folder it opened itself, naming where the document is saved; zero
    /// declines.
    ///
    /// The session creates the file under its own authority, so the folder
    /// must be one the caller reaches: one minted by any other process is
    /// refused. The session consumes the location whatever it answers.
    SaveInto {
        /// The window the document was dropped on.
        window_id: u64,
        /// The drop being answered.
        serial: u32,
        /// The folder, or zero to decline.
        location: u64,
    },
    /// Answer the [`WindowEvent::ItemsOffered`] numbered `serial` over window
    /// `window_id` with what a drop there would do, or `None` to refuse it.
    ItemsOfferAnswer {
        /// The window the items are held over.
        window_id: u64,
        /// The offer being answered.
        serial: u32,
        /// What a drop there would do.
        verdict: Option<DropOperation>,
    },
    /// Read the items the desktop's drag numbered `drag` carries over or onto
    /// window `window_id`, item `from` first. The reply is a
    /// [`decode_offered_items_reply`] page holding as many as fit and how many
    /// the drag carries, and `NotFound` once that drag has neither an offer
    /// standing over the window nor a drop on it.
    OfferedItems {
        /// The window the items are offered to.
        window_id: u64,
        /// The desktop's drag.
        drag: u32,
        /// The first item the page holds, from zero.
        from: u32,
    },
    /// Answer the [`WindowEvent::FileOffered`] numbered `serial` over window
    /// `window_id` with whether a drop there places the file in the window's
    /// document. A file not placed is left to the application's slot, which
    /// opens it or refuses it, or for one carried off the desktop to the
    /// answer the same offer of it as an item had.
    FileOfferAnswer {
        /// The window the file is held over.
        window_id: u64,
        /// The offer being answered.
        serial: u32,
        /// Whether a drop there places it.
        places: bool,
    },
    /// Read the media type of the one file the [`WindowEvent::FileOffered`]
    /// numbered `serial` holds over window `window_id`: never its name, which
    /// is the dragging application's to disclose. The reply is a
    /// [`decode_offered_file_reply`] frame, and `NotFound` once that offer no
    /// longer stands.
    OfferedFile {
        /// The window the file is offered to.
        window_id: u64,
        /// The offer.
        serial: u32,
    },
    /// Hand the file window `window_id`'s drag was placed with
    /// ([`DropSite::Placed`]) to the window it was dropped on: `grant`, a
    /// one-shot delegation minted to the session from a descriptor the caller
    /// opened read-only, and `name`, its own file name for display. One-shot:
    /// `NotFound` once the drop has been handed over or for a drag that placed
    /// nothing. The session relays only a regular file, read-only, so a
    /// writable descriptor, a pipe end or anything else but a file is
    /// refused.
    PlaceDropped {
        /// The window the drag began in.
        window_id: u64,
        /// The file's own name, for display. Empty when unknown.
        name: DocumentName,
        /// The `fd_grant` handle minted to the session.
        grant: core::num::NonZeroU64,
    },
    /// Step the drop onto the desktop that window `window_id`'s drag ended in
    /// at the report numbered `serial` ([`DropSite::Desktop`]), as the caller
    /// carries it out: each item announced before its first write, then what
    /// became of it, and the drop's end, sent on every way it ends. The
    /// desktop stands each name where it was let go, and reads a folder no
    /// watch follows once the drop ends.
    ///
    /// Only the attested owner of the drag's window steps it, items in drag
    /// order below the count the drag began with and each `Made` naming the
    /// last `Making`: a step out of turn or a name that is no file name is
    /// refused (`OutOfRange`), and a step for a drop that ended, or never
    /// landed on the desktop, is `NotFound`. A window lands at most
    /// [`DROP_LANDINGS_MAX`] drops at once.
    DropLanding {
        /// The window the drag began in.
        window_id: u64,
        /// The report the drop was concluded at.
        serial: u32,
        /// What happened.
        step: LandingStep,
    },
    /// Set window `window_id`'s backdrop-blur radius, in **logical** pixels
    /// (at most [`WINDOW_BACKDROP_BLUR_MAX_PX`]): the compositor blurs
    /// whatever is already composited behind the window's rectangle before
    /// blending the window's own (typically translucent) pixels over it, so
    /// a frosted-glass panel reads correctly instead of compositing flatly
    /// over sharp content. A radius of `0` disables the effect — the
    /// window's own opacity still applies, but nothing behind it is
    /// blurred first.
    ///
    /// The radius is a request the compositor honours as its own retention
    /// budget allows: retaining one window's frosted backdrop costs that
    /// window's pixels, and windows stacked on the same pixels each want
    /// their own, so a window buried under a pile of frosted ones may be
    /// composited with its opacity alone and no blur behind it. Nothing is
    /// drawn wrong by that, and no error is reported for it — the effect is
    /// the frosted *look*, never correctness.
    SetBackdropBlur {
        /// The window whose backdrop blur is being set.
        window_id: u64,
        /// The blur radius in logical pixels; `0` disables the effect.
        radius_px: u16,
    },
    /// Connect: the call every windowed application makes once, before it
    /// opens anything. The reply ([`encode_connect_reply`] /
    /// [`decode_connect_reply`]) describes the desktop the caller's windows
    /// are displayed on — the screen extent, the UI scale and the active
    /// appearance ([`DesktopInfo`]) — so its first frame is already the right
    /// size, at the right density, in the right colours; it converges on the
    /// [`NoticeTopic::Desktop`](crate::notice::NoticeTopic::Desktop) system
    /// notice thereafter.
    ///
    /// It also answers the serving session's own [`ProcId`], which the
    /// caller requires of every event's kernel-attested sender, and a fresh
    /// [`ObjectIds`] range the connecting client names everything it creates
    /// by, so no create or open ever waits on the session for a name. Each
    /// connect is given a range of its own, so two clients in one process
    /// never name the same object; a process holds at most
    /// [`OBJECT_RANGES_MAX`] and is refused [`Errno::LimitExceeded`] past it.
    ///
    /// It carries no capability: the reply describes the seat's own screen
    /// and theme and grants no authority to act, and the id range is the
    /// caller's own.
    Connect,
    /// Ask the session for a page of the shipped wallpaper catalog, from
    /// entry `from` onward.
    ///
    /// The same posture as [`Self::Connect`]: it describes the seat's
    /// own read-only shipped store, carries no capability, and grants
    /// nothing. The session lists that store once — `/System` is read-only,
    /// so its catalog is fixed for the life of the boot — and answers from
    /// what it holds, so the reply costs no I/O.
    ///
    /// The reply is a page rather than the whole catalog because the
    /// channel's reply frame is bounded: it carries the catalog's total
    /// length and as many entries from `from` as fit
    /// ([`decode_wallpapers_reply`]), so a caller asks again from where the
    /// page ended until it has them all.
    QueryWallpapers {
        /// The first catalog entry the page answers, counted from zero.
        from: u16,
    },
    /// Ask the session which cursor sets this desktop offers.
    ///
    /// The same posture as [`Self::Connect`]: it describes the seat's
    /// own read-only shipped store, carries no capability, and grants
    /// nothing. The session lists that store once, at bring-up, and
    /// answers from what it holds, so the reply costs no I/O.
    ///
    /// Unlike [`Self::QueryWallpapers`] the answer is not paged and this
    /// carries no operand: the whole choice space is at most
    /// [`CURSOR_SETS_MAX`] short names, which one reply frame holds
    /// outright, so there is no paging to get wrong.
    ///
    /// [`CURSOR_SETS_MAX`]: crate::desktop::CURSOR_SETS_MAX
    QueryCursorSets,
    /// Ask which programs have posted a notification since the desktop
    /// started, so a policy can be set for each.
    ///
    /// Answered only to the desktop's own Settings application: which
    /// programs a user runs is theirs to see, not any application's to learn.
    /// The reply is a name list of at most
    /// [`NOTIFY_SOURCES_MAX`](crate::notify_ipc::NOTIFY_SOURCES_MAX) bundle
    /// identities ([`decode_notify_sources_reply`]).
    QueryNotifySources,
    /// Ask the session for entry `index` of its screensaver catalogue: the
    /// desktop's own Blank and Dim first, then every saver bundle it found,
    /// each with what it declares (`plans/SCREENSAVERS.md`).
    ///
    /// Answered only to the desktop's own Settings application, whose
    /// Screensaver pane it fills: which savers a user installed is theirs.
    /// The reply ([`decode_screensaver_reply`]) carries the catalogue's total,
    /// so a caller asks for each index below it.
    QueryScreensaver {
        /// The entry, counted from zero.
        index: u16,
    },
    /// Ask the session to lock the screen now.
    ///
    /// Answered only for the desktop's own Settings application, whose *Lock
    /// Now* row it is: a lock any program could raise at will would be a way
    /// to keep the user out of their own desktop. The reply is the shared
    /// status frame.
    LockScreen,
    /// Take a read-only delegation of the shipped civil-time store, which the
    /// caller reads with no filesystem capability of its own.
    ///
    /// Answered for any application the kernel attests: the store is public
    /// and read-only, and an application reads local time in the zone the
    /// desktop's clocks read ([`DesktopInfo::zone`]) from it. The reply is a
    /// handle frame ([`decode_handle_reply`]) carrying the `fd_grant` handle
    /// the session minted to the caller from the descriptor it opened at
    /// bring-up, so answering costs no filesystem operation; `NotFound` when
    /// this desktop holds no store.
    TakeZoneStore,
    /// Ask for the application's own documents folder, the one its signed
    /// manifest names (`documents_folder`): `Home/Documents/<name>/`, made if
    /// missing, delegated writable and confined beneath itself, without a
    /// picker. Refused at once with `PermissionDenied` when the manifest names
    /// none, `LimitExceeded` past [`DOCUMENTS_FOLDER_MAX_OPEN`] and `NotFound`
    /// for an application no answer could reach, with neither an icon-bar
    /// slot nor a window; otherwise answered later, to the application, with
    /// [`WindowEvent::DocumentsFolder`] or
    /// [`WindowEvent::DocumentsFolderRefused`].
    RequestDocumentsFolder,
    /// Ask for the RISC OS applications the desktop's registry knows to claim
    /// `filetype`, most recently seen first: at most
    /// [`RISCOS_APPLICATIONS_MAX`], each with its registry key, its folder's
    /// name and the path its sprite is drawn from
    /// ([`decode_riscos_applications_reply`]).
    ///
    /// Answered only for the desktop's file manager, whose *Open With* it
    /// fills and whose documents it runs: which applications a user keeps is
    /// theirs. [`Errno::Busy`] until the desktop knows its installed
    /// programs, as every RISC OS registry request is: asked again, it is
    /// answered.
    QueryRiscOsApplications {
        /// The RISC OS filetype.
        filetype: Filetype,
    },
    /// Tell the desktop a file surface shows the RISC OS application folder
    /// `location` names — an `fd_grant_location` handle minted to the session
    /// from a folder the caller opened — as RISC OS's Filer sees one.
    ///
    /// The registry keeps one on the user's own storage, reading its `!Boot`
    /// as data; one anywhere else only once it is launched. Answered only for
    /// the desktop's file manager, with the entry's key and choices where the
    /// registry keeps it ([`decode_riscos_seen_reply`]); the location is
    /// consumed whatever the answer.
    RiscOsApplicationSeen {
        /// The folder's location.
        location: u64,
    },
    /// Make `change` to what the user chose for the RISC OS application the
    /// registry keeps under `application`. Answered for the desktop's file
    /// manager and the bundle claiming RISC OS applications, with the entry's
    /// key and the choices it now holds, as a sighting is
    /// ([`decode_riscos_seen_reply`]).
    RememberRiscOsChoices {
        /// The registry's key.
        application: core::num::NonZeroU32,
        /// The change.
        change: RiscOsChoicesChange,
    },
    /// Ask the session to show the screensaver `document` describes, now, as
    /// a preview.
    ///
    /// `document` is a rendered desktop settings document of the screensaver
    /// keys alone, read strictly over what the desktop holds, so the preview
    /// is the screensaver a pane shows whether or not its last change has
    /// been written yet; nothing it names is kept. Answered only for the
    /// desktop's own Settings application, whose *Test* row it is: a
    /// screensaver any program could raise at will would be a way to hide
    /// the desktop from the person using it. The reply is the shared status
    /// frame.
    PreviewScreensaver {
        /// The screensaver keys to show, as the desktop's own document
        /// grammar spells them.
        document: crate::pinboard_ipc::PinboardDocument,
    },
    /// Ask the session to render `subject` as a `width`×`height`
    /// straight-alpha RGBA8 picture in the region granted as `shm_handle`.
    ///
    /// The picture is named by a closed [`PreviewSubject`] — a place in one
    /// of the session's catalogues — never by a path: the session
    /// resolves it against the store it knows itself, so this can never make
    /// the session read a file the caller chose.
    ///
    /// The reply is only the acceptance. The render is asynchronous — the
    /// session decodes untrusted picture bytes in its own parser sandbox,
    /// off its compositing loop — and concludes with a
    /// [`WindowEvent::PreviewRendered`] delivered to `window_id`'s event
    /// endpoint. A window may have as many renders pending as the desktop
    /// runs at once — which it discovers from the machine — each into its own
    /// region: a request beyond that is refused with [`Errno::LimitExceeded`],
    /// and one for a picture already pending at that size with
    /// [`Errno::AlreadyExists`]; either is asked again once a render
    /// concludes.
    RenderPreview {
        /// The requesting app's own window the conclusion is delivered to.
        window_id: u64,
        /// The granted region the picture is written into, which must hold
        /// at least `width * height * 4` bytes.
        shm_handle: u64,
        /// What to render.
        subject: PreviewSubject,
        /// The width, in physical pixels, to render at. Within
        /// `1..=`[`WINDOW_PREVIEW_MAX_SIDE`].
        width: u16,
        /// The height, in physical pixels, to render at. Within
        /// `1..=`[`WINDOW_PREVIEW_MAX_SIDE`].
        height: u16,
    },
    /// Declare (or re-declare) the calling **application's** presence on
    /// the desktop's icon bar: where its bar events reach it, whether it
    /// handles the primary click itself, and the menu a secondary press
    /// opens.
    ///
    /// Scoped to the caller, not to a window — it is the *application*
    /// that occupies a slot, so the slot outlives any one window and an
    /// application with no window open at all still has somewhere to be
    /// clicked. The session keeps the declaration until the calling
    /// process exits; re-issuing it replaces the previous one whole, which
    /// is how an application changes a row's enablement or its mark. A menu
    /// opened before a re-issue still answers with the [`AppBar::revision`]
    /// it was opened from.
    ///
    /// It carries no capability: an application asks only to be listed
    /// under its own attested identity, and the session draws the slot
    /// from the bundle the kernel attested owns the caller — never from
    /// anything the caller claims. Its rows state their functions and give
    /// no child: the bar's menu has no owner to ask for one, so either is
    /// refused [`Errno::OutOfRange`].
    SetAppBar(AppBar),
    /// Present (or present again) a guest application's slot on the
    /// desktop's icon bar, beside the caller's own, for an application that
    /// hosts a foreign desktop: its label, its picture and its place among
    /// the caller's hosted slots. Presented again, the declaration is
    /// replaced whole.
    ///
    /// Admitted only to an application whose signed manifest declares it
    /// hosts a foreign desktop ([`crate::APPINFO_FLAG_HOSTS_DESKTOP`]); any
    /// other is refused [`Errno::PermissionDenied`]. The slot is attested to
    /// its host: its information panel is drawn from the host's signed
    /// manifest and names the guest as hosted, so it cannot pass for an
    /// application of its own. Its picture is copied from the region once,
    /// as it is declared, and validated then. At most [`HOSTED_SLOTS_MAX`]
    /// are presented at once; another is refused [`Errno::NoSpace`].
    SetHostedSlot(HostedSlot),
    /// Withdraw the caller's hosted slot `slot_id`: the windows it showed
    /// are shown under the caller's own slot again. A slot the caller does
    /// not present is refused [`Errno::NotFound`].
    RemoveHostedSlot {
        /// The slot.
        slot_id: u64,
    },
    /// Show the caller's own window `window_id` under its hosted slot
    /// `slot_id`, rather than its own slot: in that slot's window picker,
    /// raised by it, and gone from the caller's own. Zero names the caller's
    /// own slot. A window the caller does not own, or a slot it does not
    /// present, is refused [`Errno::NotFound`].
    SetWindowSlot {
        /// The caller's own window.
        window_id: u64,
        /// The caller's hosted slot, zero for its own.
        slot_id: u64,
    },
    /// Carry a drag a guest of the caller's began, from the press still held
    /// in the caller's own window it names: what it shows follows the pointer
    /// above every window, and the window's pointer events come as
    /// [`WindowEvent::HostedDrag`] until that press is let go, which ends it.
    /// Asked again, it replaces the one carried. The picture's region is
    /// read as it is taken up, and may go once this is answered.
    ///
    /// Admitted only to an application whose signed manifest declares it
    /// hosts a foreign desktop, as [`Self::SetHostedSlot`] is. Refused
    /// [`Errno::PermissionDenied`] where no press is held in that window, and
    /// [`Errno::NotFound`] for a window the caller does not own.
    CarryHostedDrag(HostedDrag),
    /// Show the drag carried from the caller's own window `window_id` no
    /// longer; the press it began with goes on as any other. Refused
    /// [`Errno::NotFound`] where none is carried from it.
    DropHostedDrag {
        /// The window the drag began in.
        window_id: u64,
    },
    /// Open a menu chain hanging from `anchor`: a region of the caller's
    /// own window, in its client pixels, or one of the hosted slots the
    /// caller presents, which the desktop places as it places an icon-bar
    /// menu and gives the slot's attested information row.
    ///
    /// **Per gesture, not a standing declaration.** Unlike
    /// [`Self::SetAppBar`] — which the caller re-issues to replace an
    /// application's whole icon-bar presence — this one asks for a chain to
    /// come up *now*, once, for a window the caller owns. The caller names
    /// the open with an id from its own range ([`ObjectIds`]), the reply is
    /// only the acceptance, and the chain's whole answer arrives later as
    /// exactly one [`WindowEvent::MenuClosed`] naming that id.
    ///
    /// The application describes and the desktop decides: it sends the row
    /// model, the plate's title (carried by the menu itself,
    /// [`AppMenu::titled`]) and the anchor, and the session titles, places,
    /// draws, grabs, routes, dismisses, and answers. Nothing here can pin a
    /// chain open, and an empty menu is refused — there would be nothing to
    /// open.
    ///
    /// It carries no capability: asking is scoped by the window or slot the
    /// caller already owns, and ownership is the kernel-attested identity of
    /// the in-flight caller, never the named id. One open may be accepted per
    /// owner; while one is unanswered a second is refused (`AlreadyExists`),
    /// which an application cannot legitimately reach — while its chain is up
    /// the seat's grab consumes the press that would have opened another. A
    /// menu with a row that states no function ([`AppMenuItem::unstated`]) is
    /// refused `PermissionDenied` unless the caller's signed manifest declares
    /// it hosts a foreign desktop.
    OpenMenu {
        /// Where the root plate hangs, and so what the chain belongs to and
        /// its answers go to.
        anchor: MenuAnchor,
        /// The id the caller names this open by ([`ObjectIds`]), which its
        /// one [`WindowEvent::MenuClosed`] names.
        open_id: u64,
        /// The rows to open, and the title of the root plate's band.
        menu: AppMenu,
    },
    /// Restate the rows of the chain opened as `open_id` for `owner`, which
    /// is still up: what the rows say once a
    /// [`WindowEvent::MenuChosen`] has changed it — a switch turned, an
    /// alternative chosen — or once anything else has.
    ///
    /// The chain keeps its place, the plates the user opened and dragged, and
    /// its highlight wherever the new rows still have the rows they stood on;
    /// a plate whose opener the new rows no longer have closes. The rows are
    /// bounded and shape-checked exactly as an open's, and an empty menu is
    /// refused.
    ///
    /// It carries no capability, exactly as [`Self::OpenMenu`]: the caller's
    /// own window or slot is the scope. A restate that crossed its chain's
    /// answer — naming the open its owner was answered for last — restates
    /// nothing and succeeds; any other open, or another owner's, is refused.
    /// The children the owner gave stay as they are, under their rows where
    /// the new rows still have them.
    RestateMenu {
        /// The caller's own window or slot the chain belongs to.
        owner: MenuOwner,
        /// The open whose chain is restated, from that open's reply.
        open_id: u64,
        /// The caller's own number for these rows, which the session never
        /// interprets: it hands it back with every answer chosen from them,
        /// so a row chosen before the restate landed is resolved against the
        /// rows it was chosen from. The open's own rows answer with
        /// [`MENU_OPEN_REVISION`].
        revision: u32,
        /// The rows the chain shows from now on, and its root plate's title.
        menu: AppMenu,
    },
    /// Take the text the user committed into the quick-entry field of the
    /// chain opened as `open_id` for `owner`.
    ///
    /// The answer to a [`MenuOutcome::Entered`], for the same reason
    /// [`Self::TakeOpenTarget`] answers a wake: an event is one fixed
    /// 40-byte frame and a filesystem name is wider than that, so widening
    /// the frame to carry text would tax every event on the channel. The
    /// narrow answer says *which field was committed* and the text is pulled.
    ///
    /// **One text, taken once.** The session holds exactly one committed text
    /// per owner, and the next open for that owner clears it, so a commit
    /// left unpulled can never answer a later gesture. A pull naming another
    /// owner's open, or one that has already been taken, answers empty.
    ///
    /// It carries no capability: the window or slot the caller already owns
    /// is the scope, and ownership is the kernel-attested identity of the
    /// in-flight caller — exactly as [`Self::OpenMenu`].
    TakeMenuText {
        /// The caller's own window or slot the chain belonged to.
        owner: MenuOwner,
        /// The open whose commit is being pulled, from that open's reply.
        open_id: u64,
    },
    /// Give row `item` of the chain opened as `open_id` for `owner` the child
    /// a [`WindowEvent::MenuChildWanted`] asked for: a plate of rows, or one
    /// of the caller's own top-level windows, hung where a plate hangs.
    ///
    /// Taken only while the row still wants its child — the pointer is on it
    /// and the chain is up — and answered `NotFound` otherwise, so a gift
    /// that arrives late is let go rather than shown under a row the user has
    /// left. A child given again to a row whose child is shown replaces it in
    /// place. Rows are bounded and shape-checked exactly as an open's, and the
    /// chain grows no deeper than its bound however many children are given.
    /// A window is refused `NotFound` unless it is the caller's own, open,
    /// top-level and not the window the chain hangs from; while it is the
    /// child the chain lends it its pointer and keyboard.
    ///
    /// It carries no capability: the caller's own window or slot is the
    /// scope, exactly as [`Self::OpenMenu`].
    GiveMenuChild {
        /// The caller's own window or slot the chain belongs to.
        owner: MenuOwner,
        /// The open the row is in, from that open's reply.
        open_id: u64,
        /// The row whose child it is.
        item: AppMenuItemId,
        /// The child.
        child: MenuChild,
    },
    /// End the chain opened as `open_id` for `owner`, which is still up: its
    /// one [`WindowEvent::MenuClosed`] follows as `Dismissed`. For a hosted
    /// environment whose own program closed its menu. An open already
    /// answered ends nothing and succeeds; any other is refused `NotFound`.
    EndMenu {
        /// The caller's own window or slot the chain belongs to.
        owner: MenuOwner,
        /// The open to end, from that open's reply.
        open_id: u64,
    },
    /// Take the text the user committed into the quick-entry field of the
    /// caller's own icon-bar menu row `item`: the answer to a
    /// [`WindowEvent::AppBarEntered`], pulled for the reason
    /// [`Self::TakeMenuText`] is.
    ///
    /// Held per row with the revision it was committed under, so two rows
    /// committed in quick succession never answer for each other, taken
    /// once, and replaced by the next commit on the same row. A row with
    /// nothing held under `revision` answers empty, so an answer from an
    /// earlier declaration's menu never collects a later commit's text.
    ///
    /// It carries no capability: the caller's own icon-bar presence is the
    /// scope, and ownership is the kernel-attested identity of the caller.
    TakeAppBarText {
        /// The row whose commit is being pulled.
        item: AppMenuItemId,
        /// The revision the [`WindowEvent::AppBarEntered`] being answered
        /// carried.
        revision: u32,
    },
    /// Take the next target queued for this **application** to open, if any.
    ///
    /// The answer to a [`WindowEvent::OpenRequested`] wake: that event says
    /// only *you have at least one target waiting*, and the application pulls
    /// them one at a time until the queue answers empty. The target is not in
    /// the event because every event pays the widest event's width, and a
    /// path is far wider than one.
    ///
    /// Popping is what makes a target one-shot, so no id is minted or
    /// validated and the ordering is the protocol: the reply is the oldest
    /// queued target ([`OpenTarget`]), or the empty answer once the queue is
    /// drained.
    ///
    /// Application-scoped rather than window-scoped, because an application
    /// that owns no window is exactly the one a hand-over most needs to
    /// reach: a single-instance viewer sitting on the icon bar with nothing
    /// open has no window to address the queue to, and scoping the queue to
    /// one would leave it unreachable. The kernel-attested identity of the
    /// caller is the scope, so an application can pull only its own targets.
    ///
    /// It carries no capability. A [`OpenTarget::Path`] confers no access —
    /// the application opens it under its own authority, like any other path
    /// it is given — and a [`OpenTarget::Document`] carries a one-shot
    /// delegation the kernel minted *to this application*, so the number is
    /// useless to anyone else.
    TakeOpenTarget,
    /// Say that every grant of every target this application has pulled is
    /// redeemed or let go, so the session may hand over the next group.
    ///
    /// The kernel hands back the handle still pending when the same authority
    /// is granted to the same process again, so a group sharing a folder with
    /// one pulled but not yet redeemed would carry that handle, and one of the
    /// two could not be taken. A group therefore goes only to an application
    /// that has said this since the last, and only while nothing is queued
    /// for it: said while a target is still queued, it holds the next group
    /// back until said again once that one is pulled and taken.
    ///
    /// It names nothing: the caller's own pulls are the scope, and its
    /// identity is kernel-attested.
    OpenTargetsTaken,
    /// Ask the session to reach the live instance of the bundle whose entry
    /// binary is `run_path`, handing it `document` if the request names one.
    ///
    /// The single-instance funnel, reachable by a launcher that is not the
    /// desktop: without it a file manager that spawns a viewer per document
    /// bypasses the funnel entirely and a bundle declaring one instance gets
    /// several. The session resolves it exactly as it resolves its own
    /// launches — the live instance is handed the target, else asked for its
    /// icon-bar default, else has its most recent window raised — and answers
    /// [`HandOverOutcome`]: `Reached` when something took it, `NotRunning`
    /// when there was no instance to reach, so the caller launches the bundle
    /// itself rather than the request silently doing nothing, and `Started`
    /// when the session started one holding a RISC OS launch; a RISC OS
    /// launch answers [`Errno::Busy`] until the desktop knows its installed
    /// programs and has read what the user chose for RISC OS applications.
    ///
    /// **No authority crosses that the caller did not already hold.** The
    /// session opens nothing for the caller: `document`'s grant is minted by
    /// the *caller*, from a descriptor the caller opened under its own
    /// `CAP_FS_ACCESS`, to the session, which redeems it and hands it on
    /// with the first grantor's captured authority intact. There is
    /// deliberately no way to ask the session to open a path on an
    /// application's behalf — that would be the session lending its own,
    /// larger reach. A RISC OS launch's resources and claimant are the
    /// registry's, opened by the session for the system bundle running RISC
    /// OS applications alone, and a claimant is named only by the file
    /// manager.
    ///
    /// It carries no capability of its own: what it can do to the named
    /// bundle's instance is what the desktop does for the user when they
    /// click it — deliver an open target, ask for a new window, raise one —
    /// and none of those conveys authority or reads any of the instance's
    /// state back to the caller.
    HandOverLaunch {
        /// The bundle entry-point path whose live instance is wanted.
        run_path: BundleRunPath,
        /// What to hand that instance.
        target: HandOverTarget,
    },
    /// Show the user, in the file manager, the document behind the caller's
    /// window `window_id`: the folder holding it, raised where a window
    /// already shows it, with the document selected.
    ///
    /// The caller need hold no filesystem capability and never learns where
    /// the document is. `location` is a `fd_grant_location` handle the caller
    /// minted to the session from the document's own descriptor, which tells
    /// the session the path and nothing else; the file manager then lists the
    /// folder under its own authority, so no access crosses and nothing comes
    /// back. Honoured only while the user is working in `window_id`, since it
    /// brings another window forward; the session consumes the location
    /// whatever it answers.
    RevealDocument {
        /// The caller's own window, which the user must be working in.
        window_id: u64,
        /// The `fd_grant_location` handle minted to the session. Never zero.
        location: u64,
    },
    /// Declare — or withdraw — the tooltip for a region of this window.
    ///
    /// The application says only *what* is being explained and *where*: the
    /// region in its own client pixels, and one short line. Everything else
    /// is the desktop's, because everything else is the seat's: the dwell
    /// before the tip appears, where the plate is placed so it stays on
    /// screen, what it is drawn with, and every reason it goes away again.
    /// An application is never told where its window sits, so it could not
    /// place a plate truthfully even if it owned one.
    ///
    /// **Idempotent replace, and empty withdraws.** A window has at most one
    /// declared tooltip, so a second declaration replaces the first rather
    /// than joining it, and [`TooltipText`] empty retracts it — one
    /// operation, with no second "hide" to fall out of step with. A
    /// tooltip on screen when its declaration is withdrawn comes down.
    ///
    /// It carries no capability: the window the caller already owns is the
    /// scope, exactly as [`OpenMenu`](Self::OpenMenu). The text is untrusted
    /// display text, bounded and control-character-refusing like a
    /// [`WindowTitle`], and never a credential.
    SetTooltip {
        /// The caller's own window (from the `Create` reply).
        window_id: u64,
        /// What the tip explains, in that window's client pixels.
        region: WindowRegion,
        /// The one line to show. Empty withdraws the declaration.
        text: TooltipText,
    },
    /// Open a **desktop layer surface**: an undecorated surface placed in
    /// screen coordinates, in the desktop's own stacking layers rather than
    /// in the caller's window (`plans/CINDER.md`).
    ///
    /// This is the one operation on the channel that requires
    /// [`CapabilityId::DESKTOP_LAYER`](crate::CapabilityId::DESKTOP_LAYER),
    /// and the capability is the whole difference between it and
    /// [`Self::CreatePopup`]. A popup is also undecorated, but it is
    /// anchored to a window the caller already owns and offset from that
    /// window's client origin, so a popup tells its caller nothing about
    /// the screen and can reach nowhere its owner is not. A layer surface
    /// names an absolute screen point and a stacking position relative to
    /// *other principals'* windows, which is presence on the desktop
    /// outside any window of one's own.
    ///
    /// Because it is a spoofing primitive, the session bounds it
    /// structurally: it is never in the focus rotation and is never routed
    /// a key, it catches the pointer only where its own content is opaque,
    /// each side is at most
    /// [`DESKTOP_LAYER_MAX_SIDE_LOGICAL`] logical pixels, and it is hidden
    /// with its feeds stopped whenever a trusted surface is up.
    ///
    /// It is named and answered as `Create` is, and [`Self::Present`] and
    /// [`Self::Close`] act on its id unchanged — a layer surface is a window
    /// in the one registry, so its ownership, budget, and teardown are the
    /// same code every other window's are.
    OpenLayer {
        /// The id the caller names the surface by ([`ObjectIds`]).
        window_id: u64,
        /// The `shm_grant` handle minted to the session's serving task,
        /// naming the region that holds the surface's frames back-to-back.
        shm_handle: u64,
        /// The caller's own endpoint the session delivers this surface's
        /// [`WindowEvent`]s to. Never a reserved endpoint.
        event_endpoint: u64,
        /// Frames laid out back-to-back in the region
        /// (`1..=WINDOW_MAX_FRAMES`).
        frame_count: u32,
        /// Surface width in physical pixels; never zero, and at most
        /// [`DESKTOP_LAYER_MAX_SIDE_LOGICAL`] once the desktop's UI scale
        /// is applied.
        width_px: u32,
        /// Surface height in physical pixels, bounded as the width is.
        height_px: u32,
        /// Bytes between consecutive scanlines; at least one scanline.
        stride_bytes: u32,
        /// Pixel encoding of the frames.
        format: DisplayFormat,
        /// Left edge in physical screen pixels; the session clamps the
        /// surface onto the work area, so any value is a legitimate ask.
        x: i32,
        /// Top edge in physical screen pixels, clamped as `x` is.
        y: i32,
        /// Which stacking layer the surface opens in.
        depth: LayerDepth,
    },
    /// Move live layer surface `window_id` to a new screen point and
    /// stacking layer.
    ///
    /// Placement and depth travel together because a layer surface changes
    /// both at once — it crosses a window edge and passes over or under it
    /// in the same step — and splitting them would let a frame land at the
    /// old depth.
    PlaceLayer {
        /// The layer surface being moved.
        window_id: u64,
        /// New left edge in physical screen pixels.
        x: i32,
        /// New top edge in physical screen pixels.
        y: i32,
        /// The stacking layer to sit in from now on.
        depth: LayerDepth,
    },
    /// Pull the current desktop terrain for layer surface `window_id`: the
    /// visible windows' screen rectangles, back-to-front.
    ///
    /// Pulled rather than pushed, so a holder that does not ask is told
    /// nothing and the session never spends a frame's work on an answer
    /// nobody reads. [`WindowEvent::TerrainChanged`] says an answer would
    /// differ from the last one.
    TakeTerrain {
        /// The layer surface asking.
        window_id: u64,
    },
    /// Put an alert to the user: a refusal, warning, notice or question the
    /// desktop draws in a window of its own and answers exactly once with
    /// [`WindowEvent::AlertClosed`] naming `alert_id`.
    ///
    /// Application-scoped, so an application with no window open may still
    /// say why it refused what it was given. `owner_window_id`, when not
    /// zero, must be one of the caller's own top-level windows or dialogs:
    /// the alert then holds that window until it is answered and goes down
    /// with it.
    /// The window's title is the desktop's, from the caller's attested
    /// identity, so the request carries none.
    ///
    /// It carries no capability: the caller's kernel-attested identity is
    /// the scope, and at most [`ALERT_MAX_OPEN`] of its alerts are up at
    /// once.
    OpenAlert {
        /// The id the caller names the alert by ([`ObjectIds`]).
        alert_id: u64,
        /// The caller's own endpoint the answer is delivered to. Never a
        /// reserved endpoint.
        event_endpoint: u64,
        /// The caller's own top-level window or dialog the alert holds, or
        /// zero for none.
        owner_window_id: u64,
        /// What the alert says and the answers it offers.
        alert: AlertSpec,
    },
    /// Withdraw the caller's own alert `alert_id`, which is answered
    /// [`AlertOutcome::Dismissed`] as it comes down.
    CloseAlert {
        /// The alert, as its open named it.
        alert_id: u64,
    },
    /// Ask the desktop to authorise and perform `task` for the caller's own
    /// window `window_id`, or for its icon-bar slot when `None`.
    ///
    /// Answered only for the desktop component the task belongs to — Settings
    /// for the machine's configuration and accounts, the file manager for
    /// ejecting a volume: the desktop puts its authorisation prompt up, naming
    /// that component as the one asking, and performs the task as the account
    /// the prompt allows it as. No application collects a password; this one
    /// never sees one. The reply is only the acceptance, and the task
    /// concludes exactly once with a [`WindowEvent::Authorised`] delivered to
    /// the window's event endpoint, or to the slot's for a task asked from the
    /// icon bar by an application with no window to hold it. One authorisation
    /// may be pending per window, and one per slot; a second is refused
    /// (`AlreadyExists`), one from a slot the caller never declared is refused
    /// (`NotFound`), and one asked while anything else holds the seat is
    /// refused (`SeatBusy`).
    Authorise {
        /// The caller's own window the outcome is delivered to, or `None` for
        /// its icon-bar slot, which the wire spells as window zero.
        window_id: Option<core::num::NonZeroU64>,
        /// What to perform.
        task: SystemTask,
    },
    /// Take what the last task asked for window `window_id` — or for the
    /// caller's icon-bar slot, when `None` — printed, once its
    /// [`WindowEvent::Authorised`] said it was captured. One-shot; the reply
    /// is a [`decode_authorised_output_reply`] frame, and `NotFound` once
    /// taken or before any capture concluded.
    TakeAuthorisedOutput {
        /// The window whose task concluded, or `None` for the slot's.
        window_id: Option<core::num::NonZeroU64>,
    },
}

/// Wire operation discriminant of [`WindowRequest::Create`].
const OP_CREATE: u16 = 1;
/// Wire operation discriminant of [`WindowRequest::Present`].
const OP_PRESENT: u16 = 2;
/// Wire operation discriminant of [`WindowRequest::Close`].
const OP_CLOSE: u16 = 3;
/// Wire operation discriminant of [`WindowRequest::PickFile`].
const OP_PICK_FILE: u16 = 4;
/// Wire operation discriminant of [`WindowRequest::Resize`].
const OP_RESIZE: u16 = 5;
/// Wire operation discriminant of [`WindowRequest::TakePickedName`].
const OP_TAKE_PICKED_NAME: u16 = 6;
/// Wire operation discriminant of [`WindowRequest::TakePickedFile`].
const OP_TAKE_PICKED_FILE: u16 = 37;
/// Wire operation discriminant of [`WindowRequest::BeginDrag`].
const OP_BEGIN_DRAG: u16 = 7;
/// Wire operation discriminant of [`WindowRequest::TakeDropTarget`].
const OP_TAKE_DROP_TARGET: u16 = 8;
/// Wire operation discriminant of [`WindowRequest::Connect`].
const OP_CONNECT: u16 = 9;
/// Wire operation discriminant of [`WindowRequest::SetBackdropBlur`].
const OP_SET_BACKDROP_BLUR: u16 = 10;
/// Wire operation discriminant of [`WindowRequest::CreatePopup`].
const OP_CREATE_POPUP: u16 = 11;
/// Wire operation discriminant of [`WindowRequest::SetTitle`].
const OP_SET_TITLE: u16 = 12;
/// Wire operation discriminant of [`WindowRequest::SetAppBar`].
const OP_SET_APP_BAR: u16 = 13;
/// Wire operation discriminant of [`WindowRequest::OpenMenu`].
const OP_OPEN_MENU: u16 = 14;
/// Wire operation discriminant of [`WindowRequest::RestateMenu`].
const OP_RESTATE_MENU: u16 = 57;
/// Wire operation discriminant of [`WindowRequest::TakeOpenTarget`].
const OP_TAKE_OPEN_TARGET: u16 = 15;
/// Wire operation discriminant of [`WindowRequest::OpenTargetsTaken`].
const OP_OPEN_TARGETS_TAKEN: u16 = 62;
/// Wire operation discriminant of [`WindowRequest::SetTooltip`].
const OP_SET_TOOLTIP: u16 = 16;
/// Wire operation discriminant of [`WindowRequest::HandOverLaunch`].
const OP_HAND_OVER_LAUNCH: u16 = 17;
/// Wire operation discriminant of [`WindowRequest::TakeMenuText`].
const OP_TAKE_MENU_TEXT: u16 = 18;
/// Wire operation discriminant of [`WindowRequest::OpenLayer`].
const OP_OPEN_LAYER: u16 = 19;
/// Wire operation discriminant of [`WindowRequest::PlaceLayer`].
const OP_PLACE_LAYER: u16 = 20;
/// Wire operation discriminant of [`WindowRequest::TakeTerrain`].
const OP_TAKE_TERRAIN: u16 = 21;
/// Wire operation of [`WindowRequest::SetSizing`].
const OP_SET_SIZING: u16 = 22;
/// Wire operation of [`WindowRequest::MoveWindow`].
const OP_MOVE_WINDOW: u16 = 63;
/// Wire operation of [`WindowRequest::RestackWindow`].
const OP_RESTACK_WINDOW: u16 = 64;
/// Wire operation of [`WindowRequest::SetScrollBars`].
const OP_SET_SCROLL_BARS: u16 = 65;
/// Wire operation of [`WindowRequest::SetFurniture`].
const OP_SET_FURNITURE: u16 = 66;
/// Wire operation discriminant of [`WindowRequest::CreateAttached`].
const OP_CREATE_ATTACHED: u16 = 67;
/// Wire operation of [`WindowRequest::PlaceAttached`].
const OP_PLACE_ATTACHED: u16 = 68;
/// Wire operation of [`WindowRequest::TakePickedPath`].
const OP_TAKE_PICKED_PATH: u16 = 79;
/// Wire operation of [`WindowRequest::PlaceWindow`].
const OP_PLACE_WINDOW: u16 = 80;
/// Wire operation discriminant of [`WindowRequest::QueryWallpapers`].
const OP_QUERY_WALLPAPERS: u16 = 23;
/// Wire operation discriminant of [`WindowRequest::RenderPreview`].
const OP_RENDER_PREVIEW: u16 = 24;
/// Wire operation discriminant of [`WindowRequest::QueryCursorSets`].
const OP_QUERY_CURSOR_SETS: u16 = 25;
/// Ask for a window's size state (`WindowRequest::SetSizeState`).
const OP_SET_SIZE_STATE: u16 = 26;
/// Wire operation discriminant of [`WindowRequest::QueryNotifySources`].
const OP_QUERY_NOTIFY_SOURCES: u16 = 27;
/// Wire operation discriminant of [`WindowRequest::LockScreen`].
const OP_LOCK_SCREEN: u16 = 28;
/// Wire operation discriminant of [`WindowRequest::PreviewScreensaver`].
const OP_PREVIEW_SCREENSAVER: u16 = 29;
/// Wire operation discriminant of [`WindowRequest::SetCursor`].
const OP_SET_CURSOR: u16 = 30;
/// Wire operation discriminant of [`WindowRequest::SetClipboard`].
const OP_SET_CLIPBOARD: u16 = 31;
/// Wire operation discriminant of [`WindowRequest::GetClipboard`].
const OP_GET_CLIPBOARD: u16 = 32;
/// Wire operation discriminant of [`WindowRequest::ActivateWindow`].
const OP_ACTIVATE_WINDOW: u16 = 33;
/// Wire operation discriminant of [`WindowRequest::DragVerdict`].
const OP_DRAG_VERDICT: u16 = 34;
/// Wire operation discriminant of [`WindowRequest::QueryDragSpot`].
const OP_QUERY_DRAG_SPOT: u16 = 35;
/// Wire operation discriminant of [`WindowRequest::CreateTool`].
const OP_CREATE_TOOL: u16 = 36;
/// Wire operation discriminant of [`WindowRequest::OpenAlert`].
const OP_OPEN_ALERT: u16 = 38;
/// Wire operation discriminant of [`WindowRequest::CloseAlert`].
const OP_CLOSE_ALERT: u16 = 39;
/// Wire operation discriminant of [`WindowRequest::CreateDialog`].
const OP_CREATE_DIALOG: u16 = 40;
/// Wire operation discriminant of [`WindowRequest::TakeZoneStore`].
const OP_TAKE_ZONE_STORE: u16 = 41;
/// Wire operation discriminant of [`WindowRequest::Authorise`].
const OP_AUTHORISE: u16 = 42;
/// Wire operation discriminant of [`WindowRequest::RevealDocument`].
const OP_REVEAL_DOCUMENT: u16 = 44;
/// Wire operation discriminant of [`WindowRequest::QueryScreensaver`].
const OP_QUERY_SCREENSAVER: u16 = 45;
/// Wire operation discriminant of [`WindowRequest::TakeAuthorisedOutput`].
const OP_TAKE_AUTHORISED_OUTPUT: u16 = 43;
/// Wire operation discriminant of [`WindowRequest::SaveOfferAnswer`].
const OP_SAVE_OFFER_ANSWER: u16 = 46;
/// Wire operation discriminant of [`WindowRequest::SaveInto`].
const OP_SAVE_INTO: u16 = 47;
/// Wire operation discriminant of [`WindowRequest::ItemsOfferAnswer`].
const OP_ITEMS_OFFER_ANSWER: u16 = 50;
/// Wire operation discriminant of [`WindowRequest::OfferedItems`].
const OP_OFFERED_ITEMS: u16 = 51;
/// Wire operation discriminant of [`WindowRequest::OfferedFile`].
const OP_OFFERED_FILE: u16 = 52;
/// Wire operation discriminant of [`WindowRequest::PlaceDropped`].
const OP_PLACE_DROPPED: u16 = 53;
/// Wire operation discriminant of [`WindowRequest::FileOfferAnswer`].
const OP_FILE_OFFER_ANSWER: u16 = 54;
/// Wire operation discriminant of [`WindowRequest::SetKeyboardMode`].
const OP_SET_KEYBOARD_MODE: u16 = 55;
/// Wire operation discriminant of [`WindowRequest::LockPointer`].
const OP_LOCK_POINTER: u16 = 56;
/// Wire operation discriminant of [`WindowRequest::RequestDocumentsFolder`].
const OP_REQUEST_DOCUMENTS_FOLDER: u16 = 58;
/// Wire operation discriminant of [`WindowRequest::QueryRiscOsApplications`].
const OP_QUERY_RISCOS_APPLICATIONS: u16 = 59;
/// Wire operation discriminant of [`WindowRequest::RiscOsApplicationSeen`].
const OP_RISCOS_APPLICATION_SEEN: u16 = 60;
/// Wire operation discriminant of [`WindowRequest::RememberRiscOsChoices`].
const OP_REMEMBER_RISCOS_CHOICES: u16 = 61;
/// Encoded length of a [`WindowRequest::QueryRiscOsApplications`]: the
/// filetype.
const QUERY_RISCOS_APPLICATIONS_WIRE_LEN: usize = REQUEST_HEADER_LEN + 2;
/// Encoded length of a [`WindowRequest::RememberRiscOsChoices`]: the key,
/// then the change.
const REMEMBER_RISCOS_CHOICES_WIRE_LEN: usize =
    REQUEST_HEADER_LEN + 4 + RiscOsChoicesChange::WIRE_LEN;
/// Wire operation discriminant of [`WindowRequest::TakeAppBarText`].
const OP_TAKE_APP_BAR_TEXT: u16 = 48;
/// Wire operation discriminant of [`WindowRequest::DropLanding`].
const OP_DROP_LANDING: u16 = 49;

/// Encoded size of every request's header: magic (4), version (2), op (2).
///
/// The operand block follows it, and each operation's block has its own
/// length — the frame is as long as the operation needs and no longer.
const REQUEST_HEADER_LEN: usize = 8;

/// Encoded size of a [`WindowRequest::Present`] naming no rectangle: the
/// header, the window id, the frame index, the rectangle count and the
/// serial. Each rectangle adds [`PRESENT_RECT_LEN`].
///
/// This is the hottest operation on the channel — one per composited frame
/// per window — so the frame is as long as the rectangles it names.
const PRESENT_WIRE_LEN: usize = 32;
/// Encoded size of one damage rectangle a present names: four words.
const PRESENT_RECT_LEN: usize = 16;
/// Encoded size of a request whose whole operand block is one window id
/// ([`WindowRequest::Close`], [`WindowRequest::TakePickedName`]).
const WINDOW_ID_WIRE_LEN: usize = REQUEST_HEADER_LEN + 8;
/// Byte offset of a [`WindowRequest::PickFile`]'s purpose.
const PICK_PURPOSE_OFFSET: usize = WINDOW_ID_WIRE_LEN;
/// Byte offset of its suggested name's length.
const PICK_NAME_LEN_OFFSET: usize = PICK_PURPOSE_OFFSET + 1;
/// Byte offset of its suggested name.
const PICK_NAME_OFFSET: usize = PICK_NAME_LEN_OFFSET + 1;
/// Wire value of [`PickPurpose::Open`].
const PICK_PURPOSE_OPEN: u8 = 0;
/// Wire value of [`PickPurpose::Save`].
const PICK_PURPOSE_SAVE: u8 = 1;
/// Wire value of [`PickPurpose::Folder`].
const PICK_PURPOSE_FOLDER: u8 = 2;
/// Wire value of [`PickPurpose::Import`].
const PICK_PURPOSE_IMPORT: u8 = 3;
/// Wire value of [`PickPurpose::Subtree`].
const PICK_PURPOSE_SUBTREE: u8 = 4;
/// Wire value of [`PickPurpose::FolderPath`].
const PICK_PURPOSE_FOLDER_PATH: u8 = 5;

/// Encoded size of a [`WindowRequest::PickFile`] suggesting a `name`-byte
/// name.
const fn pick_file_wire_len(name: usize, endings: usize) -> usize {
    PICK_NAME_OFFSET + name + endings
}
const _: () = assert!(
    pick_file_wire_len(crate::FS_NAME_MAX, SaveFormats::MAX_WIRE_LEN)
        <= WindowRequest::MAX_WIRE_LEN
);
/// Byte offset of a [`WindowRequest::BeginDrag`]'s item count.
const DRAG_COUNT_OFFSET: usize = WINDOW_ID_WIRE_LEN;
/// Byte offset of its flags.
const DRAG_FLAGS_OFFSET: usize = DRAG_COUNT_OFFSET + 4;
/// Byte offset of its first item's filetype, zero where it records none.
const DRAG_FILETYPE_OFFSET: usize = DRAG_FLAGS_OFFSET + 1;
/// Byte offset of its first item's name length.
const DRAG_NAME_LEN_OFFSET: usize = DRAG_FILETYPE_OFFSET + 2;
/// Byte offset of that name.
const DRAG_NAME_OFFSET: usize = DRAG_NAME_LEN_OFFSET + 1;
/// Flag: the drag is one file an application may open.
const DRAG_OPENABLE: u8 = 1;
/// Flag: the first item's volume records a filetype for it.
const DRAG_TYPED: u8 = 2;
/// A drag picture's flag: it says where its picture stood.
const DRAG_PICTURE_PLACED: u8 = 1;
/// A drag picture's flag: its item's own picture follows its class picture's
/// id.
const DRAG_PICTURE_OWN: u8 = 2;
/// A drag picture's flag: that own picture names the version its listing saw.
const DRAG_PICTURE_STAMPED: u8 = 4;
/// Bytes a drag picture takes ahead of its asset id: its flags, where it
/// stood, and the id's length.
const DRAG_PICTURE_HEAD: usize = 1 + 4 + 4 + 1;
/// Bytes an own picture takes ahead of its path: its source and the path's
/// length.
const DRAG_OWN_HEAD: usize = 1 + 1;
/// Most bytes one drag picture takes: the longest class picture id, then the
/// longest own picture, stamped.
const DRAG_PICTURE_MAX_LEN: usize =
    DRAG_PICTURE_HEAD + ICON_ASSET_MAX + DRAG_OWN_HEAD + ICON_PATH_MAX + DocumentStamp::WIRE_LEN;

/// Encoded size of a [`WindowRequest::BeginDrag`] carrying `items`: the
/// operands ahead of the first item's name, the name, how much of it is
/// hidden, then each picture shown, with its own where it carries one.
const fn begin_drag_wire_len(items: &DragItems) -> usize {
    let mut len = DRAG_NAME_OFFSET + items.first.len_byte() as usize + 1;
    let mut slot = 0;
    while slot < DRAG_SHOWN_MAX {
        if let Some(picture) = &items.pictures[slot] {
            len += DRAG_PICTURE_HEAD + picture.icon.len_byte() as usize;
            if let Some(own) = &picture.own {
                len += DRAG_OWN_HEAD + own.path.len_byte() as usize;
                if own.stamp.is_some() {
                    len += DocumentStamp::WIRE_LEN;
                }
            }
        }
        slot += 1;
    }
    len
}
const _: () = assert!(
    DRAG_NAME_OFFSET + crate::FS_NAME_MAX + 1 + DRAG_SHOWN_MAX * DRAG_PICTURE_MAX_LEN
        <= WindowRequest::MAX_WIRE_LEN
);

/// Encoded size of a [`WindowRequest::DragVerdict`]: the header, the window,
/// the serial, and the verdict.
const DRAG_VERDICT_WIRE_LEN: usize = WINDOW_ID_WIRE_LEN + 5;
/// Encoded size of a [`WindowRequest::QueryDragSpot`]: the header, the window,
/// and the serial.
const QUERY_DRAG_SPOT_WIRE_LEN: usize = WINDOW_ID_WIRE_LEN + 4;
/// Encoded size of a [`WindowRequest::SaveOfferAnswer`] or a
/// [`WindowRequest::FileOfferAnswer`]: the header, the window, the serial, and
/// the one-flag answer.
const SAVE_OFFER_ANSWER_WIRE_LEN: usize = WINDOW_ID_WIRE_LEN + 5;
/// Encoded size of a [`WindowRequest::ItemsOfferAnswer`]: the header, the
/// window, the serial, and the verdict.
const ITEMS_OFFER_ANSWER_WIRE_LEN: usize = WINDOW_ID_WIRE_LEN + 5;
/// Encoded size of a [`WindowRequest::OfferedItems`]: the header, the window,
/// the drag, and the index.
const OFFERED_ITEMS_WIRE_LEN: usize = WINDOW_ID_WIRE_LEN + 8;
/// Encoded size of a [`WindowRequest::OfferedFile`]: the header, the window,
/// and the serial.
const OFFERED_FILE_WIRE_LEN: usize = WINDOW_ID_WIRE_LEN + 4;
/// Byte offset of a [`WindowRequest::PlaceDropped`]'s grant; the name's length
/// follows, then the name.
const PLACE_DROPPED_GRANT_OFFSET: usize = WINDOW_ID_WIRE_LEN;
/// Byte offset of its name's length.
const PLACE_DROPPED_NAME_LEN_OFFSET: usize = PLACE_DROPPED_GRANT_OFFSET + 8;
/// Byte offset of its name.
const PLACE_DROPPED_NAME_OFFSET: usize = PLACE_DROPPED_NAME_LEN_OFFSET + 1;
/// Byte offset of a [`WindowRequest::SaveInto`]'s location; its serial follows.
const SAVE_INTO_LOCATION_OFFSET: usize = WINDOW_ID_WIRE_LEN;
/// Encoded size of a [`WindowRequest::SaveInto`]: the header, the window, the
/// location, and the serial.
const SAVE_INTO_WIRE_LEN: usize = SAVE_INTO_LOCATION_OFFSET + 12;
/// Byte offset of a [`WindowRequest::DropLanding`]'s step; its serial
/// precedes it.
const DROP_LANDING_STEP_OFFSET: usize = WINDOW_ID_WIRE_LEN + 4;
/// Byte offset of a step's item.
const DROP_LANDING_ITEM_OFFSET: usize = DROP_LANDING_STEP_OFFSET + 1;
/// Byte offset of a `Made` step's outcome, and of a `Making` step's name
/// length.
const DROP_LANDING_DETAIL_OFFSET: usize = DROP_LANDING_ITEM_OFFSET + 4;
/// Byte offset of a `Making` step's name.
const DROP_LANDING_NAME_OFFSET: usize = DROP_LANDING_DETAIL_OFFSET + 1;
/// Wire value of [`LandingStep::Making`].
const LANDING_MAKING: u8 = 0;
/// Wire value of [`LandingStep::Made`].
const LANDING_MADE: u8 = 1;
/// Wire value of [`LandingStep::Ended`].
const LANDING_ENDED: u8 = 2;

/// Encoded size of a [`WindowRequest::DropLanding`] stepping `step`: an end
/// is its tag alone, an item done its item and outcome, an item begun its
/// item and name.
const fn drop_landing_wire_len(step: &LandingStep) -> usize {
    match step {
        LandingStep::Making { name, .. } => DROP_LANDING_NAME_OFFSET + name.len_byte() as usize,
        LandingStep::Made { .. } => DROP_LANDING_NAME_OFFSET,
        LandingStep::Ended => DROP_LANDING_ITEM_OFFSET,
    }
}

/// Encoded size of the widest [`WindowRequest::DropLanding`]: an item begun
/// under the longest name.
pub const DROP_LANDING_MAX_WIRE_LEN: usize = DROP_LANDING_NAME_OFFSET + crate::FS_NAME_MAX;
const _: () = assert!(DROP_LANDING_MAX_WIRE_LEN <= WindowRequest::MAX_WIRE_LEN);
/// Byte offset of the frame-layout block [`WindowRequest::Create`],
/// [`WindowRequest::CreatePopup`] and [`WindowRequest::Resize`] share
/// verbatim ([`FrameLayout::write_to`] / [`read_frame_layout`]).
const FRAME_LAYOUT_AT: usize = 24;
/// One past the shared frame-layout block's last byte: four `u32` fields
/// then the one-byte pixel format.
///
/// Named once, because every operation that carries the block puts its own
/// operands after it — a literal per operation would be three spellings of
/// one fact, and moving a field in the block would silently desynchronise
/// two of them.
const FRAME_LAYOUT_END: usize = FRAME_LAYOUT_AT + 17;
/// Byte offset of the id a surface-opening request names its surface by,
/// just past the frame layout; the request's own operands follow it.
const SURFACE_ID_OFFSET: usize = FRAME_LAYOUT_END;
/// One past the surface prologue every surface-opening request carries.
const SURFACE_PROLOGUE_END: usize = SURFACE_ID_OFFSET + 8;

/// Byte offset of the view a [`WindowRequest::Resize`] carries after the
/// frame layout: whether there is one, its width and height, its
/// placement's four fields, then its filter.
const RESIZE_VIEW_AT: usize = FRAME_LAYOUT_END;
/// Byte offset of whether a [`WindowRequest::Resize`]'s frames are interim.
const RESIZE_INTERIM_AT: usize = RESIZE_VIEW_AT + 26;
/// Encoded size of a [`WindowRequest::Resize`]: the header, the window id,
/// the shared-memory handle, the shared frame-layout block, the view and
/// whether it is interim.
const RESIZE_WIRE_LEN: usize = RESIZE_INTERIM_AT + 1;
/// Encoded size of a [`WindowRequest::SetBackdropBlur`]: the header, the
/// window id, and the radius.
const SET_BACKDROP_BLUR_WIRE_LEN: usize = 18;
/// Encoded size of a [`WindowRequest::Connect`]: the header alone.
const CONNECT_WIRE_LEN: usize = REQUEST_HEADER_LEN;

/// Encoded size of a [`WindowRequest::TakeMenuText`] and a
/// [`WindowRequest::EndMenu`]: the header, what the chain belongs to, and the
/// open.
const MENU_OWNER_OPEN_WIRE_LEN: usize = REQUEST_HEADER_LEN + 16;

/// Encoded size of a [`WindowRequest::TakeAppBarText`]: the header, the row's
/// id and the revision it answers, padded to the request's eight-byte rhythm.
const TAKE_APP_BAR_TEXT_WIRE_LEN: usize = REQUEST_HEADER_LEN + 8;

/// Encoded size of a [`WindowRequest::RevealDocument`]: the header, the
/// window, and the location handle.
const REVEAL_DOCUMENT_WIRE_LEN: usize = REQUEST_HEADER_LEN + 16;

/// Encoded size of a [`WindowRequest::QueryWallpapers`]: the header and the
/// page's first entry. It names no window — the catalog is the seat's, not
/// any one window's.
const QUERY_WALLPAPERS_WIRE_LEN: usize = REQUEST_HEADER_LEN + 2;

/// Encoded size of a [`WindowRequest::QueryScreensaver`]: the header and the
/// entry's index.
const QUERY_SCREENSAVER_WIRE_LEN: usize = REQUEST_HEADER_LEN + 2;

/// Encoded size of a [`WindowRequest::QueryCursorSets`]: the header alone.
/// It names no window and no page — the whole choice space fits one reply.
const QUERY_CURSOR_SETS_WIRE_LEN: usize = REQUEST_HEADER_LEN;

/// Encoded size of a [`WindowRequest::QueryNotifySources`]: the header alone.
const QUERY_NOTIFY_SOURCES_WIRE_LEN: usize = REQUEST_HEADER_LEN;

/// Encoded size of a [`WindowRequest::LockScreen`]: the header alone.
const LOCK_SCREEN_WIRE_LEN: usize = REQUEST_HEADER_LEN;

/// Encoded size of a [`WindowRequest::TakeZoneStore`]: the header alone.
const TAKE_ZONE_STORE_WIRE_LEN: usize = REQUEST_HEADER_LEN;
/// Encoded size of a [`WindowRequest::RequestDocumentsFolder`]: the header
/// alone.
const REQUEST_DOCUMENTS_FOLDER_WIRE_LEN: usize = REQUEST_HEADER_LEN;

/// Byte offset of a [`WindowRequest::RenderPreview`]'s granted region.
const RENDER_PREVIEW_SHM_OFFSET: usize = REQUEST_HEADER_LEN + 8;
/// Byte offset of the subject being rendered: its kind byte, a reserved zero
/// byte, then its `u16` operand.
const RENDER_PREVIEW_SUBJECT_OFFSET: usize = RENDER_PREVIEW_SHM_OFFSET + 8;
/// Byte offset of the destination width, then its height.
const RENDER_PREVIEW_SIZE_OFFSET: usize = RENDER_PREVIEW_SUBJECT_OFFSET + PREVIEW_SUBJECT_WIRE_LEN;
/// Encoded size of a [`WindowRequest::RenderPreview`].
const RENDER_PREVIEW_WIRE_LEN: usize = RENDER_PREVIEW_SIZE_OFFSET + 4;

/// Largest side, in physical pixels, a [`WindowRequest::RenderPreview`] may
/// name for either dimension.
///
/// A fixed validation bound on what one request may make the session
/// rasterise and map, not a capacity: a chooser's picture at the widest UI
/// scale is inside it, and a caller wanting a bigger picture wants the
/// wallpaper itself, which is the session's own business.
pub const WINDOW_PREVIEW_MAX_SIDE: u16 = 1280;

/// Byte offset of a [`WindowRequest::PreviewScreensaver`]'s document length.
const PREVIEW_SCREENSAVER_LEN_OFFSET: usize = REQUEST_HEADER_LEN;
/// Byte offset of a [`WindowRequest::PreviewScreensaver`]'s document bytes.
const PREVIEW_SCREENSAVER_TEXT_OFFSET: usize = PREVIEW_SCREENSAVER_LEN_OFFSET + 2;

/// Encoded size of a [`WindowRequest::PreviewScreensaver`] carrying a
/// `document`-byte document: the frame is exactly as long as its text.
const fn preview_screensaver_wire_len(document: usize) -> usize {
    PREVIEW_SCREENSAVER_TEXT_OFFSET + document
}

/// Encoded size of the longest [`WindowRequest::PreviewScreensaver`].
const PREVIEW_SCREENSAVER_MAX_WIRE_LEN: usize =
    preview_screensaver_wire_len(crate::pinboard_ipc::PINBOARD_DOCUMENT_MAX);

/// Encoded size of a [`WindowRequest::TakeOpenTarget`]: the header alone.
/// The queue it pulls from is the calling application's, whose identity the
/// kernel attests, so the frame names nothing.
const TAKE_OPEN_TARGET_WIRE_LEN: usize = REQUEST_HEADER_LEN;

/// Encoded size of a [`WindowRequest::OpenTargetsTaken`]: the header alone,
/// for the reason a pull's is.
const OPEN_TARGETS_TAKEN_WIRE_LEN: usize = REQUEST_HEADER_LEN;

/// Byte offset of a [`WindowRequest::HandOverLaunch`]'s grant handle: zero
/// when the hand-over names no document, which is what makes the document
/// optional on the wire without a second flag to fall out of step with it.
const HAND_OVER_GRANT_OFFSET: usize = REQUEST_HEADER_LEN;
/// Byte offset of the registry key of the application a document is to be
/// opened with: zero for none.
const HAND_OVER_KEY_OFFSET: usize = HAND_OVER_GRANT_OFFSET + 8;
/// Byte offset of the run path's length.
const HAND_OVER_PATH_LEN_OFFSET: usize = HAND_OVER_KEY_OFFSET + 4;
/// Byte offset of the document name's length.
const HAND_OVER_NAME_LEN_OFFSET: usize = HAND_OVER_PATH_LEN_OFFSET + 2;
/// Byte offset of the hand-over's flags: bit 0 says the document is open
/// read-write, bit 1 that the name is a pane rather than a document's, bit 2
/// that the grant is a RISC OS application folder, and every other bit is
/// zero.
const HAND_OVER_FLAGS_OFFSET: usize = HAND_OVER_NAME_LEN_OFFSET + 2;
/// Byte offset of the run path's bytes.
const HAND_OVER_PATH_OFFSET: usize = HAND_OVER_FLAGS_OFFSET + 1;
/// [`HAND_OVER_FLAGS_OFFSET`] bit: the document is open read-write.
const HAND_OVER_WRITABLE: u8 = 1;
/// [`HAND_OVER_FLAGS_OFFSET`] bit: the name is a pane of the application.
const HAND_OVER_PANE: u8 = 2;
/// [`HAND_OVER_FLAGS_OFFSET`] bit: the grant is a RISC OS application folder.
const HAND_OVER_APPLICATION: u8 = 4;

impl HandOverTarget {
    /// The length byte of the name it carries, none for a bare launch.
    const fn name_len(&self) -> usize {
        match self {
            Self::Bare => 0,
            Self::Document(doc) | Self::RegisteredDocument { document: doc, .. } => {
                doc.name.len_byte() as usize
            }
            Self::Application(folder) => folder.name.len_byte() as usize,
            Self::Pane(pane) => pane.len_byte() as usize,
        }
    }
}

/// Encoded size of a [`WindowRequest::HandOverLaunch`] naming a `path`-byte
/// run path and a `name`-byte document name.
///
/// Both are length-prefixed and packed, so a hand-over costs what it says
/// rather than the widest path the filesystem admits — the same shape a
/// menu's row text has.
const fn hand_over_wire_len(path: usize, name: usize) -> usize {
    HAND_OVER_PATH_OFFSET + path + name
}

/// Encoded size of the longest possible [`WindowRequest::HandOverLaunch`]:
/// the widest path under the widest document name.
const HAND_OVER_MAX_WIRE_LEN: usize =
    hand_over_wire_len(HAND_OVER_RUN_PATH_MAX, crate::FS_NAME_MAX);

/// Byte offset of the tail every placed transient — a popup, a tool window
/// or an attached window — carries after the surface prologue: the parent window id (8), then the
/// two signed placement offsets (4 each).
const TRANSIENT_PARENT_OFFSET: usize = SURFACE_PROLOGUE_END;
/// Byte offset of a transient's horizontal placement offset.
const TRANSIENT_OFFSET_X: usize = TRANSIENT_PARENT_OFFSET + 8;
/// Byte offset of a transient's vertical placement offset.
const TRANSIENT_OFFSET_Y: usize = TRANSIENT_OFFSET_X + 4;
/// One past the transient tail.
const TRANSIENT_END: usize = TRANSIENT_OFFSET_Y + 4;
/// Encoded size of a [`WindowRequest::CreatePopup`]: a popup carries the
/// transient tail and nothing more.
const CREATE_POPUP_WIRE_LEN: usize = TRANSIENT_END;
/// Byte offset of a [`WindowRequest::CreateTool`]'s carry flag: `1` when it
/// asks to be carried, `0` when it opens at its offset.
const TOOL_CARRY_FLAG_OFFSET: usize = TRANSIENT_END;
/// Byte offset of the carry's place along the band, zero when it carries
/// none.
const TOOL_CARRY_OFFSET: usize = TOOL_CARRY_FLAG_OFFSET + 1;
/// Byte offset of a [`WindowRequest::CreateTool`]'s title length.
const TOOL_TITLE_LEN_OFFSET: usize = TOOL_CARRY_OFFSET + 4;
/// Byte offset of the [`WindowSizing`] block a [`WindowRequest::CreateTool`]
/// carries, just past the title.
const TOOL_SIZING_OFFSET: usize = TOOL_TITLE_LEN_OFFSET + 1 + WINDOW_TITLE_MAX;
/// Encoded size of a [`WindowRequest::CreateTool`].
const CREATE_TOOL_WIRE_LEN: usize = TOOL_SIZING_OFFSET + SIZING_WIRE_LEN;
/// Byte offset of a [`WindowRequest::CreateAttached`]'s framed flag, after
/// the transient tail, and its encoded size.
const ATTACHED_FRAMED_OFFSET: usize = TRANSIENT_END;
const CREATE_ATTACHED_WIRE_LEN: usize = ATTACHED_FRAMED_OFFSET + 1;

/// Byte offset of a [`WindowRequest::CreateDialog`]'s owner window id, after
/// the surface prologue.
const DIALOG_OWNER_OFFSET: usize = SURFACE_PROLOGUE_END;
/// Byte offset of its modality.
const DIALOG_MODALITY_OFFSET: usize = DIALOG_OWNER_OFFSET + 8;
/// Byte offset of its title length.
const DIALOG_TITLE_LEN_OFFSET: usize = DIALOG_MODALITY_OFFSET + 1;
/// Encoded size of a [`WindowRequest::CreateDialog`].
const CREATE_DIALOG_WIRE_LEN: usize = DIALOG_TITLE_LEN_OFFSET + 1 + WINDOW_TITLE_MAX;

/// Byte offset of [`WindowRequest::OpenLayer::x`], the first operand after
/// the surface prologue.
const LAYER_OPEN_X: usize = SURFACE_PROLOGUE_END;
/// Byte offset of [`WindowRequest::OpenLayer::y`].
const LAYER_OPEN_Y: usize = LAYER_OPEN_X + 4;
/// Byte offset of [`WindowRequest::OpenLayer::depth`].
const LAYER_OPEN_DEPTH: usize = LAYER_OPEN_Y + 4;
/// Encoded size of a [`WindowRequest::OpenLayer`].
const OPEN_LAYER_WIRE_LEN: usize = LAYER_OPEN_DEPTH + 1;

/// Byte offset of [`WindowRequest::PlaceLayer::x`], after the window id.
const LAYER_PLACE_X: usize = REQUEST_HEADER_LEN + 8;
/// Byte offset of [`WindowRequest::PlaceLayer::y`].
const LAYER_PLACE_Y: usize = LAYER_PLACE_X + 4;
/// Byte offset of [`WindowRequest::PlaceLayer::depth`].
const LAYER_PLACE_DEPTH: usize = LAYER_PLACE_Y + 4;
/// Encoded size of a [`WindowRequest::PlaceLayer`].
const PLACE_LAYER_WIRE_LEN: usize = LAYER_PLACE_DEPTH + 1;

/// Byte offset of a [`WindowRequest::Create`] title length, immediately
/// after the surface prologue. The create tail runs on from here: the title
/// text, the resizable flag, and the declared client-size range.
const CREATE_TITLE_LEN_OFFSET: usize = SURFACE_PROLOGUE_END;
/// Byte offset of a [`WindowRequest::Create`] title's text.
const CREATE_TITLE_TEXT_OFFSET: usize = CREATE_TITLE_LEN_OFFSET + 1;
/// Byte offset of the [`WindowSizing`] block a [`WindowRequest::Create`]
/// carries, just past the title.
const CREATE_SIZING_OFFSET: usize = CREATE_TITLE_TEXT_OFFSET + WINDOW_TITLE_MAX;
/// Encoded size of a [`WindowRequest::Create`].
const CREATE_WIRE_LEN: usize = CREATE_SIZING_OFFSET + SIZING_WIRE_LEN;

/// Encoded size of a [`WindowSizing`]: the resizable flag, then the floor
/// and the ceiling, each a width before its height.
///
/// One layout for every operation that carries a sizing contract, so a
/// window's range cannot be written one way at create and read another way
/// when it is restated ([`WindowRequest::SetSizing`]).
const SIZING_WIRE_LEN: usize = 1 + 4 * 4;
/// Offset of [`WindowSizing::Resizable::min_width_px`] within a sizing block.
const SIZING_MIN_WIDTH: usize = 1;
/// Offset of [`WindowSizing::Resizable::min_height_px`] within the block.
const SIZING_MIN_HEIGHT: usize = SIZING_MIN_WIDTH + 4;
/// Offset of [`WindowSizing::Resizable::max_width_px`] within the block.
const SIZING_MAX_WIDTH: usize = SIZING_MIN_HEIGHT + 4;
/// Offset of [`WindowSizing::Resizable::max_height_px`] within the block.
const SIZING_MAX_HEIGHT: usize = SIZING_MAX_WIDTH + 4;

/// Byte offset of a [`WindowRequest::SetSizing`]'s sizing block, immediately
/// after the window id it restates the range of.
const SET_SIZING_OFFSET: usize = 16;
/// Encoded size of a [`WindowRequest::SetSizing`].
const SET_SIZING_WIRE_LEN: usize = SET_SIZING_OFFSET + SIZING_WIRE_LEN;

/// Byte offsets of the two signed values after the window id of a
/// [`WindowRequest::PlaceWindow`] (its place), a [`WindowRequest::MoveWindow`]
/// (its distances) or a [`WindowRequest::PlaceAttached`] (its offset), and the
/// encoded size they share.
const WINDOW_PAIR_X: usize = 16;
const WINDOW_PAIR_Y: usize = WINDOW_PAIR_X + 4;
const WINDOW_PAIR_WIRE_LEN: usize = WINDOW_PAIR_Y + 4;

/// Byte offsets of a [`WindowRequest::RestackWindow`]'s anchor and place,
/// after the window id, and its encoded size.
const RESTACK_ANCHOR: usize = 16;
const RESTACK_PLACE: usize = RESTACK_ANCHOR + 8;
const RESTACK_WIRE_LEN: usize = RESTACK_PLACE + 1;

/// Byte offset of a [`WindowRequest::SetFurniture`]'s furniture, and its
/// encoded size.
const FURNITURE_AT: usize = 16;
const FURNITURE_WIRE_LEN: usize = FURNITURE_AT + 1;

/// Byte offsets of a [`WindowRequest::SetScrollBars`]'s place, the axes it
/// declares, each axis's span (its content, offset and line), and its
/// encoded size.
const SCROLL_BARS_PLACE: usize = 16;
const SCROLL_BARS_AXES: usize = SCROLL_BARS_PLACE + 1;
const SCROLL_BARS_VERTICAL: usize = 24;
const SCROLL_BARS_HORIZONTAL: usize = SCROLL_BARS_VERTICAL + SCROLL_SPAN_LEN;
const SCROLL_SPAN_LEN: usize = 20;
const SCROLL_BARS_WIRE_LEN: usize = SCROLL_BARS_HORIZONTAL + SCROLL_SPAN_LEN;
/// The axes bits of a [`WindowRequest::SetScrollBars`], and the bit saying a
/// held step repeats.
const SCROLL_BARS_HAS_VERTICAL: u8 = 1;
const SCROLL_BARS_HAS_HORIZONTAL: u8 = 2;
const SCROLL_BARS_REPEATS: u8 = 4;

/// Byte offset of a [`WindowRequest::SetSizeState`]'s state, immediately
/// after the window id it addresses.
const SET_SIZE_STATE_OFFSET: usize = 16;
/// Encoded size of a [`WindowRequest::SetSizeState`].
const SET_SIZE_STATE_WIRE_LEN: usize = SET_SIZE_STATE_OFFSET + 1;

/// Byte offset of a [`WindowRequest::SetCursor`]'s shape, immediately after
/// the window id it addresses.
const SET_CURSOR_OFFSET: usize = 16;
/// Encoded size of a [`WindowRequest::SetCursor`].
const SET_CURSOR_WIRE_LEN: usize = SET_CURSOR_OFFSET + 1;

/// Byte offset of a [`WindowRequest::SetKeyboardMode`]'s mode or a
/// [`WindowRequest::LockPointer`]'s flag, immediately after the window id.
const SEAT_SETTING_OFFSET: usize = 16;
/// Encoded size of a [`WindowRequest::SetKeyboardMode`] or a
/// [`WindowRequest::LockPointer`].
const SEAT_SETTING_WIRE_LEN: usize = SEAT_SETTING_OFFSET + 1;

/// Byte offset of a clipboard request's region handle, after its window id.
const CLIPBOARD_HANDLE_OFFSET: usize = 16;
/// Byte offset of a [`WindowRequest::SetClipboard`]'s payload length.
const SET_CLIPBOARD_LEN_OFFSET: usize = CLIPBOARD_HANDLE_OFFSET + 8;
/// Byte offset of a [`WindowRequest::SetClipboard`]'s kind.
const SET_CLIPBOARD_KIND_OFFSET: usize = SET_CLIPBOARD_LEN_OFFSET + 8;
/// Encoded size of a [`WindowRequest::SetClipboard`].
const SET_CLIPBOARD_WIRE_LEN: usize = SET_CLIPBOARD_KIND_OFFSET + 1;
/// Encoded size of a [`WindowRequest::GetClipboard`].
const GET_CLIPBOARD_WIRE_LEN: usize = CLIPBOARD_HANDLE_OFFSET + 8;

/// Byte offset of a [`WindowRequest::SetTitle`] title length, immediately
/// after the window id it retitles.
const SET_TITLE_LEN_OFFSET: usize = 16;
/// Byte offset of a [`WindowRequest::SetTitle`] title's text.
const SET_TITLE_TEXT_OFFSET: usize = SET_TITLE_LEN_OFFSET + 1;
/// Encoded size of a [`WindowRequest::SetTitle`].
const SET_TITLE_WIRE_LEN: usize = SET_TITLE_TEXT_OFFSET + WINDOW_TITLE_MAX;

/// Byte offset of a [`WindowRequest::SetTooltip`]'s region, immediately
/// after the window it belongs to.
const SET_TOOLTIP_REGION_OFFSET: usize = 16;
/// Byte offset of the length of a [`WindowRequest::SetTooltip`]'s text.
const SET_TOOLTIP_LEN_OFFSET: usize = SET_TOOLTIP_REGION_OFFSET + WINDOW_REGION_WIRE_LEN;
/// Byte offset of a [`WindowRequest::SetTooltip`]'s text bytes.
const SET_TOOLTIP_TEXT_OFFSET: usize = SET_TOOLTIP_LEN_OFFSET + 1;
/// Encoded size of a [`WindowRequest::SetTooltip`].
const SET_TOOLTIP_WIRE_LEN: usize = SET_TOOLTIP_TEXT_OFFSET + TOOLTIP_TEXT_MAX;

/// Byte offset of a [`WindowRequest::SetAppBar`]'s [`AppBarClick`] byte,
/// immediately after the event endpoint it routes to.
const APP_BAR_CLICK_OFFSET: usize = 16;
/// Byte offset of a [`WindowRequest::SetAppBar`]'s declared row count.
const APP_BAR_ROW_COUNT_OFFSET: usize = APP_BAR_CLICK_OFFSET + 1;
/// Byte offset of the length of a declaration's trailing text block.
const APP_BAR_TEXT_LEN_OFFSET: usize = APP_BAR_ROW_COUNT_OFFSET + 1;
/// Byte offset of a [`WindowRequest::SetAppBar`]'s [`AppBar::revision`].
const APP_BAR_REVISION_OFFSET: usize = APP_BAR_TEXT_LEN_OFFSET + 2;
/// Byte offset of the first of a [`WindowRequest::SetAppBar`]'s fixed-width
/// row records. The text block follows the last of them.
const APP_BAR_ROWS_OFFSET: usize = APP_BAR_REVISION_OFFSET + 4;

/// Encoded size, in bytes, of one menu row record: its kind, flag byte,
/// parent, the lengths of its text fields, its item id, its quick-entry
/// field's id, its function, and the selection its field opens with.
///
/// The text itself is not here — it lies in the declaration's one trailing
/// text block, in row order — so a row costs what it says rather than the
/// widest label, caption and reason it could have said.
const APP_MENU_ROW_WIRE_LEN: usize = APP_MENU_ROW_MORE_OFFSET + 1;
/// Byte offset, within one row record, of its flag byte.
const APP_MENU_ROW_FLAGS_OFFSET: usize = 1;
/// Byte offset, within one row record, of the 0-based index of the row whose
/// plate it is on ([`PARENT_NONE`] on the root plate).
const APP_MENU_ROW_PARENT_OFFSET: usize = 2;
/// Byte offset, within one row record, of its label's length.
const APP_MENU_ROW_LABEL_LEN_OFFSET: usize = 3;
/// Byte offset, within one row record, of its accelerator caption's length.
const APP_MENU_ROW_SHORTCUT_LEN_OFFSET: usize = 4;
/// Byte offset, within one row record, of its refusal reason's length.
const APP_MENU_ROW_REASON_LEN_OFFSET: usize = 5;
/// Byte offset, within one row record, of its quick-entry field's initial
/// text length.
const APP_MENU_ROW_ENTRY_LEN_OFFSET: usize = 6;
/// Byte offset, within one row record, of its icon bundle path's length.
const APP_MENU_ROW_ICON_LEN_OFFSET: usize = 7;
/// Byte offset, within one row record, of its item id.
const APP_MENU_ROW_ID_OFFSET: usize = 8;
/// Byte offset, within one row record, of the id a commit of its quick-entry
/// field answers with (zero when it declares no field).
const APP_MENU_ROW_ENTRY_ID_OFFSET: usize = APP_MENU_ROW_ID_OFFSET + 2;
/// Byte offset, within one row record, of its [`AppMenuSymbol`] (zero for a
/// separator or the information row, which state no function).
const APP_MENU_ROW_SYMBOL_OFFSET: usize = APP_MENU_ROW_ENTRY_ID_OFFSET + 2;
/// Byte offset, within one row record, of the first and last-plus-one bytes of
/// its quick-entry field's opening selection ([`AppMenuEntrySelection`]); both
/// zero when it declares no field.
const APP_MENU_ROW_ENTRY_SELECTED_OFFSET: usize = APP_MENU_ROW_SYMBOL_OFFSET + 2;
/// Byte offset, within one row record, of its second flag byte.
const APP_MENU_ROW_MORE_OFFSET: usize = APP_MENU_ROW_ENTRY_SELECTED_OFFSET + 2;

/// Encoded size of the menu block a request carries: one fixed-width record
/// per declared row, then those rows' text in row order.
///
/// The one operand block whose length depends on the value it carries, and
/// the reason two operations are variable-length: a menu costs exactly the
/// rows it declares and exactly the text they say, so a frame never pays for
/// what a menu does not have and the counts and the frame length cannot
/// disagree.
const fn menu_block_len(rows: usize, text: usize) -> usize {
    rows * APP_MENU_ROW_WIRE_LEN + text
}

/// Encoded size of a [`WindowRequest::SetAppBar`] declaring `rows` rows
/// whose text runs to `text` bytes.
const fn app_bar_wire_len(rows: usize, text: usize) -> usize {
    APP_BAR_ROWS_OFFSET + menu_block_len(rows, text)
}

/// Encoded size of the longest possible [`WindowRequest::SetAppBar`]: a
/// declaration holding [`APP_MENU_MAX_TOTAL_ROWS`] rows and the whole of
/// [`APP_MENU_TEXT_BYTES`].
const APP_BAR_MAX_WIRE_LEN: usize = app_bar_wire_len(APP_MENU_MAX_TOTAL_ROWS, APP_MENU_TEXT_BYTES);

/// Encoded size of a [`WindowRegion`]: the signed origin then the extent, as
/// [`WindowRegion::write_to`] lays them out.
const WINDOW_REGION_WIRE_LEN: usize = 16;

/// Byte offsets, within the titled menu block an open and a restate carry,
/// of the root plate's title length, the row count, the length of the rows'
/// text, and the first fixed-width row record. The rows' text follows the
/// last record, and the title's text follows that.
const TITLED_MENU_TITLE_LEN: usize = 0;
const TITLED_MENU_ROW_COUNT: usize = TITLED_MENU_TITLE_LEN + 1;
const TITLED_MENU_TEXT_LEN: usize = TITLED_MENU_ROW_COUNT + 1;
const TITLED_MENU_ROWS: usize = TITLED_MENU_TEXT_LEN + 2;

/// Encoded size of a titled menu block of `rows` rows whose text runs to
/// `text` bytes, under a `title` of that many bytes.
///
/// The title is length-prefixed and trails the rows' text rather than
/// occupying a widest-case field, for the same reason a row's own text does:
/// a menu costs what it says.
const fn titled_menu_len(rows: usize, text: usize, title: usize) -> usize {
    TITLED_MENU_ROWS + menu_block_len(rows, text) + title
}

/// Byte offset of a [`WindowRequest::OpenMenu`]'s open id, after the window
/// the chain belongs to.
const OPEN_MENU_ID_OFFSET: usize = 16;
/// Byte offset of an open's anchor.
const OPEN_MENU_ANCHOR_OFFSET: usize = OPEN_MENU_ID_OFFSET + 8;
/// Byte offset of an open's titled menu block.
const OPEN_MENU_MENU_OFFSET: usize = OPEN_MENU_ANCHOR_OFFSET + WINDOW_REGION_WIRE_LEN;

/// Encoded size of a [`WindowRequest::OpenMenu`] carrying `rows` rows whose
/// text runs to `text` bytes, under a `title` of that many bytes.
const fn open_menu_wire_len(rows: usize, text: usize, title: usize) -> usize {
    OPEN_MENU_MENU_OFFSET + titled_menu_len(rows, text, title)
}

/// Byte offset of a [`WindowRequest::RestateMenu`]'s open id, after the
/// window the chain belongs to.
const RESTATE_MENU_ID_OFFSET: usize = 16;
/// Byte offset of a restate's revision.
const RESTATE_MENU_REVISION_OFFSET: usize = RESTATE_MENU_ID_OFFSET + 8;
/// Byte offset of a restate's titled menu block.
const RESTATE_MENU_MENU_OFFSET: usize = RESTATE_MENU_REVISION_OFFSET + 4;

/// Encoded size of a [`WindowRequest::RestateMenu`] carrying `rows` rows
/// whose text runs to `text` bytes, under a `title` of that many bytes.
const fn restate_menu_wire_len(rows: usize, text: usize, title: usize) -> usize {
    RESTATE_MENU_MENU_OFFSET + titled_menu_len(rows, text, title)
}

/// Encoded size of the longest possible [`WindowRequest::RestateMenu`].
const RESTATE_MENU_MAX_WIRE_LEN: usize = restate_menu_wire_len(
    APP_MENU_MAX_TOTAL_ROWS,
    APP_MENU_TEXT_BYTES,
    APP_MENU_LABEL_MAX,
);

/// Encoded size of the longest possible [`WindowRequest::OpenMenu`]: the
/// widest menu under the widest title.
const OPEN_MENU_MAX_WIRE_LEN: usize = open_menu_wire_len(
    APP_MENU_MAX_TOTAL_ROWS,
    APP_MENU_TEXT_BYTES,
    APP_MENU_LABEL_MAX,
);

/// Byte offset of a [`WindowRequest::OpenAlert`]'s owner window, after its
/// event endpoint.
const OPEN_ALERT_OWNER_OFFSET: usize = 16;
/// Byte offset of the id the alert is named by.
const OPEN_ALERT_ID_OFFSET: usize = OPEN_ALERT_OWNER_OFFSET + 8;
/// Byte offset of an alert's own operand block.
const OPEN_ALERT_SPEC_OFFSET: usize = OPEN_ALERT_ID_OFFSET + 8;
/// Encoded size of the longest possible [`WindowRequest::OpenAlert`].
const OPEN_ALERT_MAX_WIRE_LEN: usize = OPEN_ALERT_SPEC_OFFSET + alert::MAX_WIRE_LEN;

/// Byte offset of a [`WindowRequest::Authorise`]'s task, after its window.
const AUTHORISE_TASK_OFFSET: usize = WINDOW_ID_WIRE_LEN;
/// Encoded size of the longest possible [`WindowRequest::Authorise`].
const AUTHORISE_MAX_WIRE_LEN: usize = AUTHORISE_TASK_OFFSET + task::MAX_WIRE_LEN;

/// The larger of two encoded lengths.
const fn longer(a: usize, b: usize) -> usize {
    if a > b {
        a
    } else {
        b
    }
}

/// Bit of a menu row's flag byte meaning "this row is enabled".
const APP_MENU_ROW_FLAG_ENABLED: u8 = 1 << 0;
/// Bits of a menu row's flag byte holding its [`AppMenuMark`].
const APP_MENU_ROW_MARK_MASK: u8 = 0b110;
/// Bit position of [`APP_MENU_ROW_MARK_MASK`] within the flag byte.
const APP_MENU_ROW_MARK_SHIFT: u32 = 1;
/// Bit of a menu row's flag byte meaning [`AppMenuRole::Destructive`].
const APP_MENU_ROW_FLAG_DESTRUCTIVE: u8 = 1 << 3;
/// Bit of a menu row's flag byte meaning its icon source names a class asset
/// rather than a bundle.
const APP_MENU_ROW_FLAG_ASSET: u8 = 1 << 4;
/// Bit of a menu row's flag byte meaning choosing the row opens its field.
const APP_MENU_ROW_FLAG_OPENS_ENTRY: u8 = 1 << 5;
/// Bit of a menu row's flag byte meaning a secondary click chooses it and
/// keeps the menu up.
const APP_MENU_ROW_FLAG_REPEATABLE: u8 = 1 << 6;
/// Bit of a menu row's flag byte meaning its icon source names a RISC OS
/// application folder rather than a bundle.
const APP_MENU_ROW_FLAG_RISCOS: u8 = 1 << 7;
/// Second-flag-byte bit: the row's owner gives its child as it is reached.
const APP_MENU_ROW_MORE_GIVES_CHILD: u8 = 1 << 0;
// Every bit of a row's flag byte means something, so a decoder has no
// reserved bit to refuse; a flag taken away must bring that refusal back.
const _: () = {
    let flags = [
        APP_MENU_ROW_FLAG_ENABLED,
        APP_MENU_ROW_MARK_MASK,
        APP_MENU_ROW_FLAG_DESTRUCTIVE,
        APP_MENU_ROW_FLAG_ASSET,
        APP_MENU_ROW_FLAG_OPENS_ENTRY,
        APP_MENU_ROW_FLAG_REPEATABLE,
        APP_MENU_ROW_FLAG_RISCOS,
    ];
    let (mut all, mut bits, mut at) = (0_u8, 0, 0);
    while at < flags.len() {
        all |= flags[at];
        bits += flags[at].count_ones();
        at += 1;
    }
    assert!(all == u8::MAX && bits == u8::BITS);
};

/// Wire kind of [`AppMenuRow::Item`].
const APP_MENU_KIND_ITEM: u8 = 1;
/// Wire kind of [`AppMenuRow::Separator`].
const APP_MENU_KIND_SEPARATOR: u8 = 2;
/// Wire kind of [`AppMenuRow::Submenu`].
const APP_MENU_KIND_SUBMENU: u8 = 3;
/// Wire kind of [`AppMenuRow::Info`].
const APP_MENU_KIND_INFO: u8 = 4;

impl WindowRequest {
    /// Encoded size of the longest request any operation can produce, and so
    /// the receive bound the window endpoint is bound with
    /// ([`WINDOW_MAX_REQUEST`]).
    ///
    /// It is a *ceiling*, not the frame shape: each operation encodes to its
    /// own [`wire_len`](Self::wire_len), so a short operation sends a short
    /// frame rather than padding out to this.
    pub const MAX_WIRE_LEN: usize = longer(
        longer(
            longer(
                longer(
                    longer(CREATE_WIRE_LEN, CREATE_TOOL_WIRE_LEN),
                    CREATE_DIALOG_WIRE_LEN,
                ),
                HAND_OVER_MAX_WIRE_LEN,
            ),
            longer(
                APP_BAR_MAX_WIRE_LEN,
                longer(OPEN_MENU_MAX_WIRE_LEN, RESTATE_MENU_MAX_WIRE_LEN),
            ),
        ),
        longer(
            longer(PREVIEW_SCREENSAVER_MAX_WIRE_LEN, OPEN_ALERT_MAX_WIRE_LEN),
            AUTHORISE_MAX_WIRE_LEN,
        ),
    );

    /// Encoded size of `self`: the header plus this operation's own operand
    /// block.
    ///
    /// One length per operation, read by both the encoder and the decoder's
    /// exact-length check, so the two cannot disagree about where a frame
    /// ends.
    #[must_use]
    pub const fn wire_len(&self) -> usize {
        match *self {
            Self::Create { .. } => CREATE_WIRE_LEN,
            Self::CreatePopup { .. } => CREATE_POPUP_WIRE_LEN,
            Self::CreateTool { .. } => CREATE_TOOL_WIRE_LEN,
            Self::CreateAttached { .. } => CREATE_ATTACHED_WIRE_LEN,
            Self::CreateDialog { .. } => CREATE_DIALOG_WIRE_LEN,
            Self::Present { ref damage, .. } => PRESENT_WIRE_LEN + damage.len() * PRESENT_RECT_LEN,
            Self::Close { .. }
            | Self::TakePickedName { .. }
            | Self::TakePickedFile { .. }
            | Self::TakePickedPath { .. }
            | Self::TakeDropTarget { .. }
            | Self::TakeTerrain { .. }
            | Self::ActivateWindow { .. }
            | Self::CloseAlert { .. }
            | Self::RiscOsApplicationSeen { .. }
            | Self::TakeAuthorisedOutput { .. } => WINDOW_ID_WIRE_LEN,
            Self::QueryRiscOsApplications { .. } => QUERY_RISCOS_APPLICATIONS_WIRE_LEN,
            Self::RememberRiscOsChoices { .. } => REMEMBER_RISCOS_CHOICES_WIRE_LEN,
            Self::OpenAlert { ref alert, .. } => OPEN_ALERT_SPEC_OFFSET + alert::wire_len(alert),
            Self::Authorise { ref task, .. } => AUTHORISE_TASK_OFFSET + task::wire_len(task),
            Self::BeginDrag { ref items, .. } => begin_drag_wire_len(items),
            Self::DragVerdict { .. } => DRAG_VERDICT_WIRE_LEN,
            Self::QueryDragSpot { .. } => QUERY_DRAG_SPOT_WIRE_LEN,
            Self::SaveOfferAnswer { .. } | Self::FileOfferAnswer { .. } => {
                SAVE_OFFER_ANSWER_WIRE_LEN
            }
            Self::SaveInto { .. } => SAVE_INTO_WIRE_LEN,
            Self::ItemsOfferAnswer { .. } => ITEMS_OFFER_ANSWER_WIRE_LEN,
            Self::OfferedItems { .. } => OFFERED_ITEMS_WIRE_LEN,
            Self::OfferedFile { .. } => OFFERED_FILE_WIRE_LEN,
            Self::PlaceDropped { ref name, .. } => {
                PLACE_DROPPED_NAME_OFFSET + name.len_byte() as usize
            }
            Self::DropLanding { ref step, .. } => drop_landing_wire_len(step),
            Self::PickFile { purpose, .. } => pick_file_wire_len(
                purpose.suggested_len_byte() as usize,
                purpose.formats().wire_len(),
            ),
            Self::OpenLayer { .. } => OPEN_LAYER_WIRE_LEN,
            Self::PlaceLayer { .. } => PLACE_LAYER_WIRE_LEN,
            Self::TakeOpenTarget => TAKE_OPEN_TARGET_WIRE_LEN,
            Self::OpenTargetsTaken => OPEN_TARGETS_TAKEN_WIRE_LEN,
            Self::TakeMenuText { .. } | Self::EndMenu { .. } => MENU_OWNER_OPEN_WIRE_LEN,
            Self::GiveMenuChild { ref child, .. } => chain::give_wire_len(child),
            Self::TakeAppBarText { .. } => TAKE_APP_BAR_TEXT_WIRE_LEN,
            Self::SetHostedSlot(_) | Self::RemoveHostedSlot { .. } | Self::SetWindowSlot { .. } => {
                hosted::wire_len(self)
            }
            Self::CarryHostedDrag(_) | Self::DropHostedDrag { .. } => guestdrag::wire_len(self),
            Self::TakeFrames { .. } | Self::ReturnFrames { .. } => lent::wire_len(self),
            Self::RevealDocument { .. } => REVEAL_DOCUMENT_WIRE_LEN,
            Self::HandOverLaunch {
                ref run_path,
                ref target,
            } => hand_over_wire_len(run_path.len_u16() as usize, target.name_len()),
            Self::Resize { .. } => RESIZE_WIRE_LEN,
            Self::SetTitle { .. } => SET_TITLE_WIRE_LEN,
            Self::SetSizing { .. } => SET_SIZING_WIRE_LEN,
            Self::PlaceWindow { .. } | Self::MoveWindow { .. } | Self::PlaceAttached { .. } => {
                WINDOW_PAIR_WIRE_LEN
            }
            Self::RestackWindow { .. } => RESTACK_WIRE_LEN,
            Self::SetScrollBars { .. } => SCROLL_BARS_WIRE_LEN,
            Self::SetFurniture { .. } => FURNITURE_WIRE_LEN,
            Self::SetSizeState { .. } => SET_SIZE_STATE_WIRE_LEN,
            Self::SetCursor { .. } => SET_CURSOR_WIRE_LEN,
            Self::SetKeyboardMode { .. } | Self::LockPointer { .. } => SEAT_SETTING_WIRE_LEN,
            Self::SetClipboard { .. } => SET_CLIPBOARD_WIRE_LEN,
            Self::GetClipboard { .. } => GET_CLIPBOARD_WIRE_LEN,
            Self::SetBackdropBlur { .. } => SET_BACKDROP_BLUR_WIRE_LEN,
            Self::Connect => CONNECT_WIRE_LEN,
            Self::QueryWallpapers { .. } => QUERY_WALLPAPERS_WIRE_LEN,
            Self::QueryCursorSets => QUERY_CURSOR_SETS_WIRE_LEN,
            Self::QueryNotifySources => QUERY_NOTIFY_SOURCES_WIRE_LEN,
            Self::QueryScreensaver { .. } => QUERY_SCREENSAVER_WIRE_LEN,
            Self::LockScreen => LOCK_SCREEN_WIRE_LEN,
            Self::TakeZoneStore => TAKE_ZONE_STORE_WIRE_LEN,
            Self::RequestDocumentsFolder => REQUEST_DOCUMENTS_FOLDER_WIRE_LEN,
            Self::PreviewScreensaver { ref document } => {
                preview_screensaver_wire_len(document.len_u16() as usize)
            }
            Self::RenderPreview { .. } => RENDER_PREVIEW_WIRE_LEN,
            Self::SetAppBar(ref bar) => {
                app_bar_wire_len(bar.menu.len(), bar.menu.text_len as usize)
            }
            Self::OpenMenu {
                anchor, ref menu, ..
            } => chain::open_wire_len(anchor, menu),
            Self::RestateMenu { ref menu, .. } => restate_menu_wire_len(
                menu.len(),
                menu.text_len as usize,
                menu.title.len_byte() as usize,
            ),
            Self::SetTooltip { .. } => SET_TOOLTIP_WIRE_LEN,
        }
    }

    /// Encode `self` little-endian into the front of `out`, returning the
    /// number of bytes written ([`wire_len`](Self::wire_len)).
    ///
    /// The written frame is zeroed first, so the fixed-width fields a
    /// bounded label or title does not fill are zero however dirty the
    /// caller's buffer was, and one value has exactly one encoding.
    ///
    /// # Errors
    ///
    /// * [`Errno::BufferTooSmall`] — `out` cannot hold the whole frame.
    /// * [`Errno::OutOfRange`] — a [`SetAppBar`](Self::SetAppBar) whose menu
    ///   states a title of its own, which an icon-bar menu never does
    ///   ([`AppMenu::titled`]); an [`OpenMenu`](Self::OpenMenu) or
    ///   [`RestateMenu`](Self::RestateMenu) carrying no rows, which would show
    ///   nothing; an [`Authorise`](Self::Authorise) handing its program no
    ///   words; or a [`Create`](Self::Create), [`CreateTool`](Self::CreateTool)
    ///   or [`SetSizing`](Self::SetSizing) whose declared resize maximum is
    ///   below its own minimum.
    pub fn encode(&self, out: &mut [u8]) -> Result<usize, Errno> {
        self.encodable()?;
        let len = self.wire_len();
        let Some(frame) = out.get_mut(..len) else {
            return Err(Errno::BufferTooSmall);
        };
        frame.fill(0);
        put_u32(frame, 0, WINDOW_REQUEST_MAGIC);
        put_u16(frame, 4, WINDOW_VERSION_V1);
        put_u16(frame, 6, self.op());
        self.write_operands(frame);
        Ok(len)
    }

    /// Whether `self` holds a value the wire carries at all, checked before
    /// a byte is written so a refusal leaves `out` untouched.
    ///
    /// Both cases are shapes the decoder refuses too, so a client cannot
    /// send a frame the session would only reject.
    fn encodable(&self) -> Result<(), Errno> {
        match *self {
            // An icon-bar menu is titled from the bundle's signed manifest,
            // so the declaration has no title field to carry one and a menu
            // that states its own is refused rather than silently retitled.
            Self::SetAppBar(ref bar) if !bar.menu.title.is_empty() => Err(Errno::OutOfRange),
            Self::OpenMenu { ref menu, .. }
            | Self::RestateMenu { ref menu, .. }
            | Self::GiveMenuChild {
                child: MenuChild::Rows(ref menu),
                ..
            } if menu.is_empty() => Err(Errno::OutOfRange),
            Self::Authorise { ref task, .. } if !task.encodable() => Err(Errno::OutOfRange),
            // A ceiling under its own floor names no size the window could
            // be dragged to. `0` is how "no ceiling" is spelled, so such a
            // pair is a mistake on the app's side, refused here rather than
            // sent for the session to reject.
            Self::Create { sizing, .. }
            | Self::CreateTool { sizing, .. }
            | Self::SetSizing { sizing, .. }
                if crossed_sizing(sizing) =>
            {
                Err(Errno::OutOfRange)
            }
            Self::Resize {
                width_px,
                height_px,
                stride_bytes,
                format,
                view: Some(view),
                ..
            } => view.check_in(width_px, height_px, stride_bytes, format),
            Self::CreateAttached {
                offset_x, offset_y, ..
            }
            | Self::PlaceAttached {
                offset_x, offset_y, ..
            } if !attached_offset_in_range(offset_x, offset_y) => Err(Errno::OutOfRange),
            Self::CreateAttached { on, framed, .. } if !on.admits(framed) => Err(Errno::OutOfRange),
            Self::SetScrollBars { bars, .. }
                if !bars
                    .vertical
                    .iter()
                    .chain(bars.horizontal.iter())
                    .all(ScrollSpan::is_well_formed) =>
            {
                Err(Errno::OutOfRange)
            }
            Self::RestackWindow {
                window_id, anchor, ..
            } if window_id == anchor => Err(Errno::OutOfRange),
            _ => Ok(()),
        }
    }

    /// The wire operation discriminant of `self`, which
    /// [`from_bytes`](Self::from_bytes) dispatches on.
    const fn op(&self) -> u16 {
        match *self {
            Self::Create { .. } => OP_CREATE,
            Self::CreatePopup { .. } => OP_CREATE_POPUP,
            Self::CreateTool { .. } => OP_CREATE_TOOL,
            Self::CreateAttached { .. } => OP_CREATE_ATTACHED,
            Self::CreateDialog { .. } => OP_CREATE_DIALOG,
            Self::Present { .. } => OP_PRESENT,
            Self::Close { .. } => OP_CLOSE,
            Self::PickFile { .. } => OP_PICK_FILE,
            Self::TakePickedName { .. } => OP_TAKE_PICKED_NAME,
            Self::TakePickedFile { .. } => OP_TAKE_PICKED_FILE,
            Self::TakePickedPath { .. } => OP_TAKE_PICKED_PATH,
            Self::BeginDrag { .. } => OP_BEGIN_DRAG,
            Self::TakeDropTarget { .. } => OP_TAKE_DROP_TARGET,
            Self::DragVerdict { .. } => OP_DRAG_VERDICT,
            Self::QueryDragSpot { .. } => OP_QUERY_DRAG_SPOT,
            Self::SaveOfferAnswer { .. } => OP_SAVE_OFFER_ANSWER,
            Self::SaveInto { .. } => OP_SAVE_INTO,
            Self::ItemsOfferAnswer { .. } => OP_ITEMS_OFFER_ANSWER,
            Self::OfferedItems { .. } => OP_OFFERED_ITEMS,
            Self::OfferedFile { .. } => OP_OFFERED_FILE,
            Self::FileOfferAnswer { .. } => OP_FILE_OFFER_ANSWER,
            Self::PlaceDropped { .. } => OP_PLACE_DROPPED,
            Self::DropLanding { .. } => OP_DROP_LANDING,
            Self::Resize { .. } => OP_RESIZE,
            Self::SetTitle { .. } => OP_SET_TITLE,
            Self::SetSizing { .. } => OP_SET_SIZING,
            Self::PlaceWindow { .. } => OP_PLACE_WINDOW,
            Self::MoveWindow { .. } => OP_MOVE_WINDOW,
            Self::RestackWindow { .. } => OP_RESTACK_WINDOW,
            Self::SetScrollBars { .. } => OP_SET_SCROLL_BARS,
            Self::SetFurniture { .. } => OP_SET_FURNITURE,
            Self::PlaceAttached { .. } => OP_PLACE_ATTACHED,
            Self::SetSizeState { .. } => OP_SET_SIZE_STATE,
            Self::SetCursor { .. } => OP_SET_CURSOR,
            Self::SetKeyboardMode { .. } => OP_SET_KEYBOARD_MODE,
            Self::LockPointer { .. } => OP_LOCK_POINTER,
            Self::SetClipboard { .. } => OP_SET_CLIPBOARD,
            Self::GetClipboard { .. } => OP_GET_CLIPBOARD,
            Self::ActivateWindow { .. } => OP_ACTIVATE_WINDOW,
            Self::SetBackdropBlur { .. } => OP_SET_BACKDROP_BLUR,
            Self::Connect => OP_CONNECT,
            Self::QueryWallpapers { .. } => OP_QUERY_WALLPAPERS,
            Self::QueryCursorSets => OP_QUERY_CURSOR_SETS,
            Self::QueryNotifySources => OP_QUERY_NOTIFY_SOURCES,
            Self::QueryScreensaver { .. } => OP_QUERY_SCREENSAVER,
            Self::LockScreen => OP_LOCK_SCREEN,
            Self::TakeZoneStore => OP_TAKE_ZONE_STORE,
            Self::RequestDocumentsFolder => OP_REQUEST_DOCUMENTS_FOLDER,
            Self::QueryRiscOsApplications { .. } => OP_QUERY_RISCOS_APPLICATIONS,
            Self::RiscOsApplicationSeen { .. } => OP_RISCOS_APPLICATION_SEEN,
            Self::RememberRiscOsChoices { .. } => OP_REMEMBER_RISCOS_CHOICES,
            Self::PreviewScreensaver { .. } => OP_PREVIEW_SCREENSAVER,
            Self::RenderPreview { .. } => OP_RENDER_PREVIEW,
            Self::SetAppBar(_) => OP_SET_APP_BAR,
            Self::SetHostedSlot(_) => hosted::OP_SET_HOSTED_SLOT,
            Self::RemoveHostedSlot { .. } => hosted::OP_REMOVE_HOSTED_SLOT,
            Self::SetWindowSlot { .. } => hosted::OP_SET_WINDOW_SLOT,
            Self::CarryHostedDrag(_) => guestdrag::OP_CARRY_HOSTED_DRAG,
            Self::DropHostedDrag { .. } => guestdrag::OP_DROP_HOSTED_DRAG,
            Self::TakeFrames { .. } => lent::OP_TAKE_FRAMES,
            Self::ReturnFrames { .. } => lent::OP_RETURN_FRAMES,
            Self::OpenMenu { anchor, .. } => {
                chain::sent_as(anchor.owner(), OP_OPEN_MENU, chain::OP_OPEN_SLOT_MENU)
            }
            Self::RestateMenu { owner, .. } => {
                chain::sent_as(owner, OP_RESTATE_MENU, chain::OP_RESTATE_SLOT_MENU)
            }
            Self::TakeMenuText { owner, .. } => {
                chain::sent_as(owner, OP_TAKE_MENU_TEXT, chain::OP_TAKE_SLOT_MENU_TEXT)
            }
            Self::GiveMenuChild { owner, .. } => chain::sent_as(
                owner,
                chain::OP_GIVE_MENU_CHILD,
                chain::OP_GIVE_SLOT_MENU_CHILD,
            ),
            Self::EndMenu { owner, .. } => {
                chain::sent_as(owner, chain::OP_END_MENU, chain::OP_END_SLOT_MENU)
            }
            Self::TakeOpenTarget => OP_TAKE_OPEN_TARGET,
            Self::OpenTargetsTaken => OP_OPEN_TARGETS_TAKEN,
            Self::TakeAppBarText { .. } => OP_TAKE_APP_BAR_TEXT,
            Self::HandOverLaunch { .. } => OP_HAND_OVER_LAUNCH,
            Self::RevealDocument { .. } => OP_REVEAL_DOCUMENT,
            Self::SetTooltip { .. } => OP_SET_TOOLTIP,
            Self::OpenLayer { .. } => OP_OPEN_LAYER,
            Self::PlaceLayer { .. } => OP_PLACE_LAYER,
            Self::TakeTerrain { .. } => OP_TAKE_TERRAIN,
            Self::OpenAlert { .. } => OP_OPEN_ALERT,
            Self::CloseAlert { .. } => OP_CLOSE_ALERT,
            Self::Authorise { .. } => OP_AUTHORISE,
            Self::TakeAuthorisedOutput { .. } => OP_TAKE_AUTHORISED_OUTPUT,
        }
    }

    /// Write the operands of a [`WindowRequest::CreateDialog`].
    fn write_dialog_operands(&self, out: &mut [u8]) {
        if let Self::CreateDialog {
            window_id,
            owner_window_id,
            shm_handle,
            event_endpoint,
            frame_count,
            width_px,
            height_px,
            stride_bytes,
            format,
            modality,
            title,
        } = *self
        {
            SurfaceOperands {
                window_id,
                shm_handle,
                event_endpoint,
                layout: FrameLayout {
                    frame_count,
                    width_px,
                    height_px,
                    stride_bytes,
                    format,
                },
            }
            .write_to(out);
            put_u64(out, DIALOG_OWNER_OFFSET, owner_window_id);
            out[DIALOG_MODALITY_OFFSET] = modality.wire();
            encode_title(out, DIALOG_TITLE_LEN_OFFSET, &title);
        }
    }

    /// Write the operands of a request about a window's pointer or the
    /// clipboard.
    fn write_input_operands(&self, out: &mut [u8]) {
        match *self {
            Self::SetCursor { window_id, shape } => {
                put_u64(out, 8, window_id);
                out[SET_CURSOR_OFFSET] = shape.wire();
            }
            Self::SetKeyboardMode { window_id, mode } => {
                put_u64(out, 8, window_id);
                out[SEAT_SETTING_OFFSET] = mode.wire();
            }
            Self::LockPointer { window_id, locked } => {
                put_u64(out, 8, window_id);
                out[SEAT_SETTING_OFFSET] = u8::from(locked);
            }
            Self::SetClipboard {
                window_id,
                shm_handle,
                len,
                kind,
            } => {
                put_u64(out, 8, window_id);
                put_u64(out, CLIPBOARD_HANDLE_OFFSET, shm_handle);
                put_u64(out, SET_CLIPBOARD_LEN_OFFSET, len);
                out[SET_CLIPBOARD_KIND_OFFSET] = kind.wire();
            }
            Self::GetClipboard {
                window_id,
                shm_handle,
            } => {
                put_u64(out, 8, window_id);
                put_u64(out, CLIPBOARD_HANDLE_OFFSET, shm_handle);
            }
            _ => {}
        }
    }

    /// Write the operands of a request setting one of a window's own
    /// properties.
    fn write_setting_operands(&self, out: &mut [u8]) {
        match *self {
            Self::SetSizing { window_id, sizing } => {
                put_u64(out, 8, window_id);
                write_sizing(out, SET_SIZING_OFFSET, sizing);
            }
            Self::SetSizeState { window_id, state } => {
                put_u64(out, 8, window_id);
                out[SET_SIZE_STATE_OFFSET] = state.wire();
            }
            Self::SetTitle { window_id, title } => encode_set_title(out, window_id, &title),
            Self::SetTooltip {
                window_id,
                region,
                text,
            } => {
                put_u64(out, 8, window_id);
                region.write_to(out, SET_TOOLTIP_REGION_OFFSET);
                out[SET_TOOLTIP_LEN_OFFSET] = text.len_byte();
                out[SET_TOOLTIP_TEXT_OFFSET..SET_TOOLTIP_WIRE_LEN]
                    .copy_from_slice(text.raw_bytes());
            }
            Self::SetBackdropBlur {
                window_id,
                radius_px,
            } => {
                put_u64(out, 8, window_id);
                put_u16(out, 16, radius_px);
            }
            _ => {}
        }
    }

    /// Write a move's, a restack's, a scroll bars' or a furniture's operand
    /// block. A no-op for any other request.
    fn write_placement_operands(&self, out: &mut [u8]) {
        match *self {
            Self::SetFurniture {
                window_id,
                furniture,
            } => {
                put_u64(out, 8, window_id);
                out[FURNITURE_AT] = furniture.wire();
            }
            Self::SetScrollBars { window_id, bars } => {
                put_u64(out, 8, window_id);
                out[SCROLL_BARS_PLACE] = bars.place.wire();
                let mut axes = 0;
                for (span, at, bit) in [
                    (
                        bars.vertical,
                        SCROLL_BARS_VERTICAL,
                        SCROLL_BARS_HAS_VERTICAL,
                    ),
                    (
                        bars.horizontal,
                        SCROLL_BARS_HORIZONTAL,
                        SCROLL_BARS_HAS_HORIZONTAL,
                    ),
                ] {
                    if let Some(span) = span {
                        axes |= bit;
                        put_u64(out, at, span.content);
                        put_u64(out, at + 8, span.offset);
                        put_u32(out, at + 16, span.line);
                    }
                }
                out[SCROLL_BARS_AXES] = axes | if bars.repeats { SCROLL_BARS_REPEATS } else { 0 };
            }
            Self::PlaceWindow { window_id, x, y }
            | Self::MoveWindow {
                window_id,
                dx: x,
                dy: y,
            }
            | Self::PlaceAttached {
                window_id,
                offset_x: x,
                offset_y: y,
            } => {
                put_u64(out, 8, window_id);
                put_i32(out, WINDOW_PAIR_X, x);
                put_i32(out, WINDOW_PAIR_Y, y);
            }
            Self::RestackWindow {
                window_id,
                anchor,
                place,
            } => {
                put_u64(out, 8, window_id);
                put_u64(out, RESTACK_ANCHOR, anchor);
                out[RESTACK_PLACE] = place.wire();
            }
            _ => {}
        }
    }

    /// Write an [`Self::OpenAlert`]'s operands. A no-op for any other request.
    fn write_open_alert_operands(&self, out: &mut [u8]) {
        let Self::OpenAlert {
            alert_id,
            event_endpoint,
            owner_window_id,
            ref alert,
        } = *self
        else {
            return;
        };
        put_u64(out, 8, event_endpoint);
        put_u64(out, OPEN_ALERT_OWNER_OFFSET, owner_window_id);
        put_u64(out, OPEN_ALERT_ID_OFFSET, alert_id);
        alert::write(&mut out[OPEN_ALERT_SPEC_OFFSET..], alert);
    }

    /// Write `self`'s operand block into the already-headed frame `out`,
    /// which is exactly [`wire_len`](Self::wire_len) bytes long.
    fn write_operands(&self, out: &mut [u8]) {
        match *self {
            Self::Create { .. } => self.write_create_operands(out),
            Self::CreatePopup { .. } | Self::CreateTool { .. } | Self::CreateAttached { .. } => {
                self.write_transient_operands(out);
            }
            Self::CreateDialog { .. } => self.write_dialog_operands(out),
            Self::Resize { .. } => self.write_resize_operands(out),
            Self::Present { .. } => self.write_present_operands(out),
            Self::Close { window_id }
            | Self::TakePickedName { window_id }
            | Self::TakePickedFile { window_id }
            | Self::TakePickedPath { window_id }
            | Self::TakeDropTarget { window_id }
            | Self::TakeTerrain { window_id }
            | Self::ActivateWindow { window_id }
            | Self::CloseAlert {
                alert_id: window_id,
            } => {
                put_u64(out, 8, window_id);
            }
            Self::QueryRiscOsApplications { .. }
            | Self::RiscOsApplicationSeen { .. }
            | Self::RememberRiscOsChoices { .. } => self.write_riscos_operands(out),
            Self::Authorise { .. } | Self::TakeAuthorisedOutput { .. } => {
                self.write_authorise_operands(out);
            }
            Self::OpenAlert { .. } => self.write_open_alert_operands(out),
            Self::PickFile { .. }
            | Self::BeginDrag { .. }
            | Self::DragVerdict { .. }
            | Self::QueryDragSpot { .. }
            | Self::SaveOfferAnswer { .. }
            | Self::SaveInto { .. }
            | Self::ItemsOfferAnswer { .. }
            | Self::OfferedItems { .. }
            | Self::OfferedFile { .. }
            | Self::FileOfferAnswer { .. }
            | Self::PlaceDropped { .. }
            | Self::DropLanding { .. } => write_transfer_operands(self, out),
            Self::OpenLayer { .. } | Self::PlaceLayer { .. } => self.write_layer_operands(out),
            Self::TakeAppBarText { .. } | Self::RevealDocument { .. } => {
                self.write_take_operands(out);
            }
            Self::SetHostedSlot(_) | Self::RemoveHostedSlot { .. } | Self::SetWindowSlot { .. } => {
                hosted::write_operands(self, out);
            }
            Self::CarryHostedDrag(_) | Self::DropHostedDrag { .. } => {
                guestdrag::write_operands(self, out);
            }
            Self::TakeFrames { .. } | Self::ReturnFrames { .. } => {
                lent::write_operands(self, out);
            }
            Self::PlaceWindow { .. }
            | Self::MoveWindow { .. }
            | Self::RestackWindow { .. }
            | Self::SetScrollBars { .. }
            | Self::SetFurniture { .. }
            | Self::PlaceAttached { .. } => {
                self.write_placement_operands(out);
            }
            Self::SetSizing { .. }
            | Self::SetSizeState { .. }
            | Self::SetTitle { .. }
            | Self::SetTooltip { .. }
            | Self::SetBackdropBlur { .. } => self.write_setting_operands(out),
            Self::SetCursor { .. }
            | Self::SetKeyboardMode { .. }
            | Self::LockPointer { .. }
            | Self::SetClipboard { .. }
            | Self::GetClipboard { .. } => self.write_input_operands(out),
            Self::HandOverLaunch {
                ref run_path,
                ref target,
            } => write_hand_over_operands(out, run_path, target),
            // The header-only operations: each names the caller, whose
            // identity the kernel attests, or the seat's own read-only
            // store, so none carries an operand.
            Self::TakeOpenTarget
            | Self::OpenTargetsTaken
            | Self::Connect
            | Self::QueryCursorSets
            | Self::QueryNotifySources
            | Self::LockScreen
            | Self::TakeZoneStore
            | Self::RequestDocumentsFolder => {}
            Self::QueryWallpapers { .. }
            | Self::QueryScreensaver { .. }
            | Self::RenderPreview { .. }
            | Self::PreviewScreensaver { .. } => self.write_preview_operands(out),
            Self::SetAppBar(ref bar) => write_app_bar(out, bar),
            Self::OpenMenu { .. }
            | Self::RestateMenu { .. }
            | Self::TakeMenuText { .. }
            | Self::GiveMenuChild { .. }
            | Self::EndMenu { .. } => chain::write_operands(self, out),
        }
    }

    /// Write the operand block of a request that takes or reveals what the
    /// session holds for the caller: an icon-bar row's committed text, or a
    /// document. A no-op for any other request.
    fn write_take_operands(&self, out: &mut [u8]) {
        match *self {
            Self::TakeAppBarText { item, revision } => {
                put_u16(out, 8, item.get());
                put_u32(out, 10, revision);
            }
            Self::RevealDocument {
                window_id,
                location,
            } => {
                put_u64(out, 8, window_id);
                put_u64(out, 16, location);
            }
            _ => {}
        }
    }

    /// Write a RISC OS registry request's operand block: the filetype asked
    /// about, the location seen, or the key and the change remembered. A
    /// no-op for any other request.
    fn write_riscos_operands(&self, out: &mut [u8]) {
        match *self {
            Self::QueryRiscOsApplications { filetype } => {
                put_u16(out, REQUEST_HEADER_LEN, filetype.get());
            }
            Self::RiscOsApplicationSeen { location } => put_u64(out, 8, location),
            Self::RememberRiscOsChoices {
                application,
                change,
            } => {
                put_u32(out, REQUEST_HEADER_LEN, application.get());
                out[REQUEST_HEADER_LEN + 4..].copy_from_slice(&change.to_wire());
            }
            _ => {}
        }
    }

    /// Write an authorisation's operand block, or its output take's: the
    /// window, then any task. A no-op for any other request.
    fn write_authorise_operands(&self, out: &mut [u8]) {
        match *self {
            Self::Authorise {
                window_id,
                ref task,
            } => {
                put_u64(out, 8, window_id.map_or(0, core::num::NonZeroU64::get));
                task::write(&mut out[AUTHORISE_TASK_OFFSET..], task);
            }
            Self::TakeAuthorisedOutput { window_id } => {
                put_u64(out, 8, window_id.map_or(0, core::num::NonZeroU64::get));
            }
            _ => {}
        }
    }

    /// Write a present's operand block: the window, the frame index, the
    /// serial and the damage rectangles. A no-op for any other request.
    fn write_present_operands(&self, out: &mut [u8]) {
        if let Self::Present {
            window_id,
            frame_index,
            serial,
            damage,
        } = *self
        {
            put_u64(out, 8, window_id);
            put_u32(out, 16, frame_index);
            put_u32(out, 20, u32::try_from(damage.len()).unwrap_or(0));
            put_u64(out, 24, serial);
            for (index, rect) in damage.rects().iter().enumerate() {
                let at = PRESENT_WIRE_LEN + index * PRESENT_RECT_LEN;
                put_u32(out, at, rect.x);
                put_u32(out, at + 4, rect.y);
                put_u32(out, at + 8, rect.width_px);
                put_u32(out, at + 12, rect.height_px);
            }
        }
    }

    /// Write a chooser's operand block: a catalog page's first entry, a
    /// preview's window, region, subject and size, or the screensaver document
    /// to show. A no-op for any other request.
    fn write_preview_operands(&self, out: &mut [u8]) {
        match *self {
            Self::QueryWallpapers { from } => put_u16(out, REQUEST_HEADER_LEN, from),
            Self::QueryScreensaver { index } => put_u16(out, REQUEST_HEADER_LEN, index),
            Self::PreviewScreensaver { ref document } => {
                let text = document.as_str().as_bytes();
                put_u16(out, PREVIEW_SCREENSAVER_LEN_OFFSET, document.len_u16());
                out[PREVIEW_SCREENSAVER_TEXT_OFFSET..PREVIEW_SCREENSAVER_TEXT_OFFSET + text.len()]
                    .copy_from_slice(text);
            }
            Self::RenderPreview {
                window_id,
                shm_handle,
                subject,
                width,
                height,
            } => {
                put_u64(out, 8, window_id);
                put_u64(out, RENDER_PREVIEW_SHM_OFFSET, shm_handle);
                subject.write_to(out, RENDER_PREVIEW_SUBJECT_OFFSET);
                put_u16(out, RENDER_PREVIEW_SIZE_OFFSET, width);
                put_u16(out, RENDER_PREVIEW_SIZE_OFFSET + 2, height);
            }
            _ => {}
        }
    }

    /// Write a [`Resize`](Self::Resize)'s operand block: the window, the
    /// region it moves onto, and the shared frame layout. A no-op for any
    /// other request.
    fn write_resize_operands(&self, out: &mut [u8]) {
        let Self::Resize {
            window_id,
            shm_handle,
            frame_count,
            width_px,
            height_px,
            stride_bytes,
            format,
            view,
            interim,
        } = *self
        else {
            return;
        };
        put_u64(out, 8, window_id);
        put_u64(out, 16, shm_handle);
        out[RESIZE_INTERIM_AT] = u8::from(interim);
        FrameLayout {
            frame_count,
            width_px,
            height_px,
            stride_bytes,
            format,
        }
        .write_to(out);
        if let Some(view) = view {
            let at = RESIZE_VIEW_AT;
            out[at] = 1;
            put_u32(out, at + 1, view.width_px);
            put_u32(out, at + 5, view.height_px);
            put_u32(out, at + 9, view.placement.x);
            put_u32(out, at + 13, view.placement.y);
            put_u32(out, at + 17, view.placement.width_px);
            put_u32(out, at + 21, view.placement.height_px);
            out[at + 25] = view.filter.as_u8();
        }
    }

    /// The surface, parent and placement a popup, a tool window or an
    /// attached window opens with, or `None` for any other request.
    const fn transient(&self) -> Option<Transient> {
        let hangs_from = match *self {
            Self::CreatePopup {
                parent_window_id, ..
            }
            | Self::CreateTool {
                parent_window_id, ..
            } => parent_window_id,
            Self::CreateAttached { on, .. } => on.wire(),
            _ => return None,
        };
        match *self {
            Self::CreatePopup {
                window_id,
                shm_handle,
                event_endpoint,
                frame_count,
                width_px,
                height_px,
                stride_bytes,
                format,
                offset_x,
                offset_y,
                ..
            }
            | Self::CreateTool {
                window_id,
                shm_handle,
                event_endpoint,
                frame_count,
                width_px,
                height_px,
                stride_bytes,
                format,
                offset_x,
                offset_y,
                ..
            }
            | Self::CreateAttached {
                window_id,
                shm_handle,
                event_endpoint,
                frame_count,
                width_px,
                height_px,
                stride_bytes,
                format,
                offset_x,
                offset_y,
                ..
            } => Some(Transient {
                hangs_from,
                surface: SurfaceOperands {
                    window_id,
                    shm_handle,
                    event_endpoint,
                    layout: FrameLayout {
                        frame_count,
                        width_px,
                        height_px,
                        stride_bytes,
                        format,
                    },
                },
                offset: (offset_x, offset_y),
            }),
            _ => None,
        }
    }

    /// Write a transient's operand block: what every transient opens with,
    /// then a tool window's carry and title or an attached window's framing.
    /// A no-op for any other request.
    fn write_transient_operands(&self, out: &mut [u8]) {
        let Some(transient) = self.transient() else {
            return;
        };
        transient.write_to(out);
        match *self {
            Self::CreateTool {
                carry,
                title,
                sizing,
                ..
            } => {
                out[TOOL_CARRY_FLAG_OFFSET] = u8::from(carry.is_some());
                put_u32(out, TOOL_CARRY_OFFSET, carry.unwrap_or(0));
                encode_title(out, TOOL_TITLE_LEN_OFFSET, &title);
                write_sizing(out, TOOL_SIZING_OFFSET, sizing);
            }
            Self::CreateAttached { framed, .. } => out[ATTACHED_FRAMED_OFFSET] = u8::from(framed),
            _ => {}
        }
    }

    /// Write an [`OpenLayer`](Self::OpenLayer)'s operand block — the shared
    /// surface prologue, then the screen point and stacking layer that are
    /// the operation's own — or a [`PlaceLayer`](Self::PlaceLayer)'s: the
    /// surface, its new point and layer. A no-op for any other request.
    fn write_layer_operands(&self, out: &mut [u8]) {
        if let Self::PlaceLayer {
            window_id,
            x,
            y,
            depth,
        } = *self
        {
            put_u64(out, 8, window_id);
            put_i32(out, LAYER_PLACE_X, x);
            put_i32(out, LAYER_PLACE_Y, y);
            out[LAYER_PLACE_DEPTH] = depth.as_u8();
            return;
        }
        let Self::OpenLayer {
            window_id,
            shm_handle,
            event_endpoint,
            frame_count,
            width_px,
            height_px,
            stride_bytes,
            format,
            x,
            y,
            depth,
        } = *self
        else {
            return;
        };
        SurfaceOperands {
            window_id,
            shm_handle,
            event_endpoint,
            layout: FrameLayout {
                frame_count,
                width_px,
                height_px,
                stride_bytes,
                format,
            },
        }
        .write_to(out);
        put_i32(out, LAYER_OPEN_X, x);
        put_i32(out, LAYER_OPEN_Y, y);
        out[LAYER_OPEN_DEPTH] = depth.as_u8();
    }

    /// Write a [`Create`](Self::Create)'s operand block: the shared frame
    /// layout, then the title and the sizing contract that follow it.
    /// A no-op for any other request.
    fn write_create_operands(&self, out: &mut [u8]) {
        let Self::Create {
            window_id,
            shm_handle,
            event_endpoint,
            frame_count,
            width_px,
            height_px,
            stride_bytes,
            format,
            title,
            sizing,
        } = *self
        else {
            return;
        };
        SurfaceOperands {
            window_id,
            shm_handle,
            event_endpoint,
            layout: FrameLayout {
                frame_count,
                width_px,
                height_px,
                stride_bytes,
                format,
            },
        }
        .write_to(out);
        encode_title(out, CREATE_TITLE_LEN_OFFSET, &title);
        write_sizing(out, CREATE_SIZING_OFFSET, sizing);
    }

    /// Decode from `bytes`, failing closed on any malformed input.
    ///
    /// Semantic bounds a decoder can already see are enforced here — the
    /// frame count within `1..=WINDOW_MAX_FRAMES`, a plausible geometry
    /// (no zero extent, a stride that holds one scanline), a valid title,
    /// a non-reserved event endpoint, a non-zero window id, a non-empty
    /// damage rectangle — so no accepted request ever carries a value the
    /// session would have to re-reject structurally. Bounds only the
    /// session knows (which windows exist, who owns them, the configured
    /// frame count) stay server-side.
    ///
    /// The frame must be **exactly** as long as its operation
    /// ([`wire_len`](Self::wire_len)): a shorter frame is truncation and a
    /// longer one is a smuggled field, and neither is tolerated.
    ///
    /// # Errors
    ///
    /// * [`Errno::BufferTooSmall`] — `bytes` is shorter than the operation
    ///   it names needs.
    /// * [`Errno::BadMagic`] — wrong magic, a frame longer than the
    ///   operation needs, or a dirty title tail.
    /// * [`Errno::AbiVersionUnsupported`] — not `window-v1`.
    /// * [`Errno::OutOfRange`] — an operation or pixel format outside the
    ///   closed set, a malformed title, a zero window id, open id or menu
    ///   row, a reserved event endpoint, or a menu open carrying no rows.
    /// * [`Errno::LengthOutOfRange`] — a frame count outside
    ///   `1..=WINDOW_MAX_FRAMES`, a zero-extent geometry, a stride too
    ///   small for one scanline, an over-long title length, a minimum
    ///   client size declared by a window that is not resizable, an empty
    ///   damage rectangle, a backdrop-blur radius above
    ///   [`WINDOW_BACKDROP_BLUR_MAX_PX`], or a menu anchor whose far edge is
    ///   not a representable window-local coordinate.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Errno> {
        if bytes.len() < REQUEST_HEADER_LEN {
            return Err(Errno::BufferTooSmall);
        }
        if read_u32(bytes, 0) != WINDOW_REQUEST_MAGIC {
            return Err(Errno::BadMagic);
        }
        if read_u16(bytes, 4) != WINDOW_VERSION_V1 {
            return Err(Errno::AbiVersionUnsupported);
        }
        let op = read_u16(bytes, 6);
        match op {
            OP_CREATE => read_create(bytes),
            OP_CREATE_POPUP | OP_CREATE_TOOL | OP_CREATE_DIALOG | OP_CREATE_ATTACHED => {
                read_create_transient(op, bytes)
            }
            OP_PRESENT => read_present(bytes),
            OP_CLOSE => {
                exact_len(bytes, WINDOW_ID_WIRE_LEN)?;
                let window_id = nonzero_id(read_u64(bytes, 8))?;
                Ok(Self::Close { window_id })
            }
            OP_PICK_FILE
            | OP_TAKE_PICKED_NAME
            | OP_TAKE_PICKED_FILE
            | OP_TAKE_PICKED_PATH
            | OP_BEGIN_DRAG
            | OP_TAKE_DROP_TARGET
            | OP_DRAG_VERDICT
            | OP_QUERY_DRAG_SPOT
            | OP_SAVE_OFFER_ANSWER
            | OP_SAVE_INTO
            | OP_ITEMS_OFFER_ANSWER
            | OP_OFFERED_ITEMS
            | OP_OFFERED_FILE
            | OP_FILE_OFFER_ANSWER
            | OP_PLACE_DROPPED
            | OP_DROP_LANDING => read_transfer_request(op, bytes),
            OP_TAKE_TERRAIN => {
                exact_len(bytes, WINDOW_ID_WIRE_LEN)?;
                let window_id = nonzero_id(read_u64(bytes, 8))?;
                Ok(Self::TakeTerrain { window_id })
            }
            OP_OPEN_LAYER => read_open_layer(bytes),
            OP_PLACE_LAYER => read_place_layer(bytes),
            OP_RESIZE => read_resize(bytes),
            OP_SET_TITLE => read_set_title(bytes),
            OP_SET_SIZING => read_set_sizing(bytes),
            op if is_placement_op(op) => read_placement(op, bytes),
            OP_SET_SIZE_STATE => read_set_size_state(bytes),
            OP_SET_CURSOR | OP_SET_KEYBOARD_MODE | OP_LOCK_POINTER | OP_SET_CLIPBOARD
            | OP_GET_CLIPBOARD | OP_ACTIVATE_WINDOW => read_input_request(op, bytes),
            OP_TAKE_OPEN_TARGET => {
                exact_len(bytes, TAKE_OPEN_TARGET_WIRE_LEN).map(|()| Self::TakeOpenTarget)
            }
            OP_OPEN_TARGETS_TAKEN => {
                exact_len(bytes, OPEN_TARGETS_TAKEN_WIRE_LEN).map(|()| Self::OpenTargetsTaken)
            }
            OP_TAKE_APP_BAR_TEXT => read_take_app_bar_text(bytes),
            OP_REVEAL_DOCUMENT => read_reveal_document(bytes),
            OP_HAND_OVER_LAUNCH => read_hand_over(bytes),
            OP_SET_TOOLTIP => read_set_tooltip(bytes),
            OP_SET_APP_BAR => read_app_bar(bytes),
            op if hosted::is_op(op) => hosted::read(op, bytes),
            op if guestdrag::is_op(op) => guestdrag::read(op, bytes),
            op if lent::is_op(op) => lent::read(op, bytes),
            op if chain::is_op(op) => chain::read(op, bytes),
            OP_SET_BACKDROP_BLUR => read_set_backdrop_blur(bytes),
            OP_CONNECT => exact_len(bytes, CONNECT_WIRE_LEN).map(|()| Self::Connect),
            OP_QUERY_WALLPAPERS => read_query_wallpapers(bytes),
            OP_RENDER_PREVIEW => read_render_preview(bytes),
            OP_PREVIEW_SCREENSAVER => read_preview_screensaver(bytes),
            OP_QUERY_CURSOR_SETS => {
                exact_len(bytes, QUERY_CURSOR_SETS_WIRE_LEN).map(|()| Self::QueryCursorSets)
            }
            OP_QUERY_NOTIFY_SOURCES => {
                exact_len(bytes, QUERY_NOTIFY_SOURCES_WIRE_LEN).map(|()| Self::QueryNotifySources)
            }
            OP_QUERY_SCREENSAVER => read_query_screensaver(bytes),
            OP_LOCK_SCREEN => exact_len(bytes, LOCK_SCREEN_WIRE_LEN).map(|()| Self::LockScreen),
            OP_TAKE_ZONE_STORE => {
                exact_len(bytes, TAKE_ZONE_STORE_WIRE_LEN).map(|()| Self::TakeZoneStore)
            }
            OP_REQUEST_DOCUMENTS_FOLDER => exact_len(bytes, REQUEST_DOCUMENTS_FOLDER_WIRE_LEN)
                .map(|()| Self::RequestDocumentsFolder),
            OP_QUERY_RISCOS_APPLICATIONS
            | OP_RISCOS_APPLICATION_SEEN
            | OP_REMEMBER_RISCOS_CHOICES => read_riscos_request(op, bytes),
            OP_OPEN_ALERT => read_open_alert(bytes),
            OP_CLOSE_ALERT => {
                exact_len(bytes, WINDOW_ID_WIRE_LEN)?;
                let alert_id = nonzero_id(read_u64(bytes, 8))?;
                Ok(Self::CloseAlert { alert_id })
            }
            OP_AUTHORISE | OP_TAKE_AUTHORISED_OUTPUT => read_authorise_request(op, bytes),
            _ => Err(Errno::OutOfRange),
        }
    }
}

/// Decode a [`WindowRequest::PlaceLayer`].
fn read_place_layer(bytes: &[u8]) -> Result<WindowRequest, Errno> {
    exact_len(bytes, PLACE_LAYER_WIRE_LEN)?;
    let window_id = nonzero_id(read_u64(bytes, 8))?;
    Ok(WindowRequest::PlaceLayer {
        window_id,
        x: read_i32(bytes, LAYER_PLACE_X),
        y: read_i32(bytes, LAYER_PLACE_Y),
        depth: LayerDepth::from_u8(bytes[LAYER_PLACE_DEPTH])?,
    })
}

/// Decode a [`WindowRequest::SetBackdropBlur`], refusing a radius past
/// [`WINDOW_BACKDROP_BLUR_MAX_PX`].
fn read_set_backdrop_blur(bytes: &[u8]) -> Result<WindowRequest, Errno> {
    exact_len(bytes, SET_BACKDROP_BLUR_WIRE_LEN)?;
    let window_id = nonzero_id(read_u64(bytes, 8))?;
    let radius_px = read_u16(bytes, 16);
    if radius_px > WINDOW_BACKDROP_BLUR_MAX_PX {
        return Err(Errno::LengthOutOfRange);
    }
    Ok(WindowRequest::SetBackdropBlur {
        window_id,
        radius_px,
    })
}

/// Decode a RISC OS registry request of operation `op`: a filetype RISC OS
/// can name, a location handle, or a key with choices in the set.
fn read_riscos_request(op: u16, bytes: &[u8]) -> Result<WindowRequest, Errno> {
    match op {
        OP_QUERY_RISCOS_APPLICATIONS => {
            exact_len(bytes, QUERY_RISCOS_APPLICATIONS_WIRE_LEN)?;
            let filetype =
                Filetype::new(read_u16(bytes, REQUEST_HEADER_LEN)).ok_or(Errno::OutOfRange)?;
            Ok(WindowRequest::QueryRiscOsApplications { filetype })
        }
        OP_RISCOS_APPLICATION_SEEN => {
            exact_len(bytes, WINDOW_ID_WIRE_LEN)?;
            Ok(WindowRequest::RiscOsApplicationSeen {
                location: nonzero_id(read_u64(bytes, 8))?,
            })
        }
        OP_REMEMBER_RISCOS_CHOICES => {
            exact_len(bytes, REMEMBER_RISCOS_CHOICES_WIRE_LEN)?;
            let mut change = [0; RiscOsChoicesChange::WIRE_LEN];
            change.copy_from_slice(&bytes[REQUEST_HEADER_LEN + 4..]);
            Ok(WindowRequest::RememberRiscOsChoices {
                application: core::num::NonZeroU32::new(read_u32(bytes, REQUEST_HEADER_LEN))
                    .ok_or(Errno::OutOfRange)?,
                change: RiscOsChoicesChange::from_wire(change)?,
            })
        }
        _ => Err(Errno::OutOfRange),
    }
}

/// Decode a [`WindowRequest::Authorise`], whose task must fill the rest of
/// the frame exactly, or a [`WindowRequest::TakeAuthorisedOutput`]: either
/// names its window, zero for the caller's icon-bar slot.
fn read_authorise_request(op: u16, bytes: &[u8]) -> Result<WindowRequest, Errno> {
    let window = bytes
        .get(..WINDOW_ID_WIRE_LEN)
        .ok_or(Errno::BufferTooSmall)?;
    let window_id = core::num::NonZeroU64::new(read_u64(window, 8));
    if op == OP_TAKE_AUTHORISED_OUTPUT {
        exact_len(bytes, WINDOW_ID_WIRE_LEN)?;
        return Ok(WindowRequest::TakeAuthorisedOutput { window_id });
    }
    let task = bytes
        .get(AUTHORISE_TASK_OFFSET..)
        .ok_or(Errno::BufferTooSmall)?;
    Ok(WindowRequest::Authorise {
        window_id,
        task: task::read(task)?,
    })
}

/// Decode a [`WindowRequest::OpenAlert`]: the endpoint, refused when
/// reserved; the owner, zero for none; and the spec, which must fill the
/// rest of the frame exactly.
fn read_open_alert(bytes: &[u8]) -> Result<WindowRequest, Errno> {
    if bytes.len() < OPEN_ALERT_SPEC_OFFSET {
        return Err(Errno::BufferTooSmall);
    }
    let event_endpoint = read_u64(bytes, 8);
    if crate::ipc::is_reserved_endpoint(event_endpoint) {
        return Err(Errno::OutOfRange);
    }
    Ok(WindowRequest::OpenAlert {
        alert_id: nonzero_id(read_u64(bytes, OPEN_ALERT_ID_OFFSET))?,
        event_endpoint,
        owner_window_id: read_u64(bytes, OPEN_ALERT_OWNER_OFFSET),
        alert: alert::read(&bytes[OPEN_ALERT_SPEC_OFFSET..])?,
    })
}

/// Decode a [`WindowRequest::Resize`] frame.
fn read_resize(bytes: &[u8]) -> Result<WindowRequest, Errno> {
    exact_len(bytes, RESIZE_WIRE_LEN)?;
    let window_id = nonzero_id(read_u64(bytes, 8))?;
    let shm_handle = read_u64(bytes, 16);
    let layout = read_frame_layout(bytes)?;
    let view = read_view(bytes)?;
    if let Some(view) = view {
        view.check_in(
            layout.width_px,
            layout.height_px,
            layout.stride_bytes,
            layout.format,
        )?;
    }
    Ok(WindowRequest::Resize {
        window_id,
        shm_handle,
        frame_count: layout.frame_count,
        width_px: layout.width_px,
        height_px: layout.height_px,
        stride_bytes: layout.stride_bytes,
        format: layout.format,
        view,
        interim: flag_at(bytes, RESIZE_INTERIM_AT)?,
    })
}

/// Decode the view a [`WindowRequest::Resize`] carries, if it carries one;
/// an absent view's bytes are required zero.
fn read_view(bytes: &[u8]) -> Result<Option<WindowView>, Errno> {
    let at = RESIZE_VIEW_AT;
    match bytes[at] {
        0 if bytes[at + 1..RESIZE_INTERIM_AT].iter().all(|&b| b == 0) => Ok(None),
        0 => Err(Errno::BadMagic),
        1 => Ok(Some(WindowView {
            width_px: read_u32(bytes, at + 1),
            height_px: read_u32(bytes, at + 5),
            placement: DamageRect {
                x: read_u32(bytes, at + 9),
                y: read_u32(bytes, at + 13),
                width_px: read_u32(bytes, at + 17),
                height_px: read_u32(bytes, at + 21),
            },
            filter: ViewFilter::from_u8(bytes[at + 25])?,
        })),
        _ => Err(Errno::OutOfRange),
    }
}

/// Decode a [`WindowRequest::QueryScreensaver`] frame.
fn read_query_screensaver(bytes: &[u8]) -> Result<WindowRequest, Errno> {
    exact_len(bytes, QUERY_SCREENSAVER_WIRE_LEN)?;
    Ok(WindowRequest::QueryScreensaver {
        index: read_u16(bytes, REQUEST_HEADER_LEN),
    })
}

/// Decode a [`WindowRequest::QueryWallpapers`] frame.
fn read_query_wallpapers(bytes: &[u8]) -> Result<WindowRequest, Errno> {
    exact_len(bytes, QUERY_WALLPAPERS_WIRE_LEN)?;
    Ok(WindowRequest::QueryWallpapers {
        from: read_u16(bytes, REQUEST_HEADER_LEN),
    })
}

/// Decode a [`WindowRequest::RenderPreview`] frame.
fn read_render_preview(bytes: &[u8]) -> Result<WindowRequest, Errno> {
    exact_len(bytes, RENDER_PREVIEW_WIRE_LEN)?;
    let window_id = nonzero_id(read_u64(bytes, 8))?;
    Ok(WindowRequest::RenderPreview {
        window_id,
        shm_handle: read_u64(bytes, RENDER_PREVIEW_SHM_OFFSET),
        subject: PreviewSubject::read_from(bytes, RENDER_PREVIEW_SUBJECT_OFFSET)?,
        width: preview_side(read_u16(bytes, RENDER_PREVIEW_SIZE_OFFSET))?,
        height: preview_side(read_u16(bytes, RENDER_PREVIEW_SIZE_OFFSET + 2))?,
    })
}

/// Decode a [`WindowRequest::PreviewScreensaver`] frame, which is exactly as
/// long as the document its length names.
fn read_preview_screensaver(bytes: &[u8]) -> Result<WindowRequest, Errno> {
    if bytes.len() < PREVIEW_SCREENSAVER_TEXT_OFFSET {
        return Err(Errno::BufferTooSmall);
    }
    let len = read_u16(bytes, PREVIEW_SCREENSAVER_LEN_OFFSET);
    let text_len = usize::from(len);
    if text_len > crate::pinboard_ipc::PINBOARD_DOCUMENT_MAX {
        return Err(Errno::LengthOutOfRange);
    }
    exact_len(bytes, preview_screensaver_wire_len(text_len))?;
    let mut text = [0u8; crate::pinboard_ipc::PINBOARD_DOCUMENT_MAX];
    text[..text_len].copy_from_slice(&bytes[PREVIEW_SCREENSAVER_TEXT_OFFSET..][..text_len]);
    Ok(WindowRequest::PreviewScreensaver {
        document: crate::pinboard_ipc::PinboardDocument::from_wire(len, &text)?,
    })
}

/// Write a [`WindowRequest::HandOverLaunch`]'s operands into the already-
/// headed frame `out`.
///
/// A hand-over with no document writes a zero grant handle, so a document is
/// present exactly when the handle is non-zero and a zero-length name never
/// has to mean "absent"; a pane is named in the name's place, its own flag
/// saying so.
fn write_hand_over_operands(out: &mut [u8], run_path: &BundleRunPath, target: &HandOverTarget) {
    fn granted<const MIN: usize>(
        name: &BoundedText<MIN, { crate::FS_NAME_MAX }>,
        grant: core::num::NonZeroU64,
        writable: bool,
        kind: u8,
    ) -> (u64, (&[u8], u8), u8) {
        (
            grant.get(),
            (name.as_str().as_bytes(), name.len_byte()),
            kind | if writable { HAND_OVER_WRITABLE } else { 0 },
        )
    }
    let path = run_path.as_str().as_bytes();
    let (grant, (name, name_len), flags) = match target {
        HandOverTarget::Bare => (0, (&[][..], 0), 0),
        HandOverTarget::Document(doc) => granted(&doc.name, doc.grant, doc.writable, 0),
        HandOverTarget::Pane(pane) => (
            0,
            (pane.as_str().as_bytes(), pane.len_byte()),
            HAND_OVER_PANE,
        ),
        HandOverTarget::Application(folder) => granted(
            &folder.name,
            folder.grant,
            folder.writable,
            HAND_OVER_APPLICATION,
        ),
        HandOverTarget::RegisteredDocument { document, .. } => {
            granted(&document.name, document.grant, document.writable, 0)
        }
    };
    let key = match target {
        HandOverTarget::RegisteredDocument { application, .. } => application.get(),
        _ => 0,
    };
    put_u64(out, HAND_OVER_GRANT_OFFSET, grant);
    put_u32(out, HAND_OVER_KEY_OFFSET, key);
    put_u16(out, HAND_OVER_PATH_LEN_OFFSET, run_path.len_u16());
    put_u16(out, HAND_OVER_NAME_LEN_OFFSET, u16::from(name_len));
    out[HAND_OVER_FLAGS_OFFSET] = flags;
    out[HAND_OVER_PATH_OFFSET..HAND_OVER_PATH_OFFSET + path.len()].copy_from_slice(path);
    let name_at = HAND_OVER_PATH_OFFSET + path.len();
    out[name_at..name_at + name.len()].copy_from_slice(name);
}

/// Write the operands of a request that moves a file between an
/// application and the user and names one: a pick, or a drag.
fn write_transfer_operands(request: &WindowRequest, out: &mut [u8]) {
    match *request {
        WindowRequest::PickFile {
            window_id,
            ref purpose,
        } => {
            put_u64(out, 8, window_id);
            let (wire, name) = match purpose {
                PickPurpose::Open => (PICK_PURPOSE_OPEN, ""),
                PickPurpose::Import => (PICK_PURPOSE_IMPORT, ""),
                PickPurpose::Folder => (PICK_PURPOSE_FOLDER, ""),
                PickPurpose::Subtree => (PICK_PURPOSE_SUBTREE, ""),
                PickPurpose::FolderPath => (PICK_PURPOSE_FOLDER_PATH, ""),
                PickPurpose::Save { suggested, .. } => (PICK_PURPOSE_SAVE, suggested.as_str()),
            };
            out[PICK_PURPOSE_OFFSET] = wire;
            out[PICK_NAME_LEN_OFFSET] = purpose.suggested_len_byte();
            let formats_at = PICK_NAME_OFFSET + name.len();
            out[PICK_NAME_OFFSET..formats_at].copy_from_slice(name.as_bytes());
            purpose.formats().write(&mut out[formats_at..]);
        }
        WindowRequest::BeginDrag {
            window_id,
            ref items,
        } => write_begin_drag(out, window_id, items),
        WindowRequest::DragVerdict {
            window_id,
            serial,
            verdict,
        }
        | WindowRequest::ItemsOfferAnswer {
            window_id,
            serial,
            verdict,
        } => {
            put_u64(out, 8, window_id);
            put_u32(out, WINDOW_ID_WIRE_LEN, serial);
            out[WINDOW_ID_WIRE_LEN + 4] = verdict.map_or(0, DropOperation::to_wire);
        }
        WindowRequest::QueryDragSpot { window_id, serial }
        | WindowRequest::OfferedFile { window_id, serial } => {
            put_u64(out, 8, window_id);
            put_u32(out, WINDOW_ID_WIRE_LEN, serial);
        }
        WindowRequest::PlaceDropped {
            window_id,
            ref name,
            grant,
        } => write_place_dropped(out, window_id, name, grant),
        WindowRequest::SaveOfferAnswer {
            window_id,
            serial,
            accepts: answer,
        }
        | WindowRequest::FileOfferAnswer {
            window_id,
            serial,
            places: answer,
        } => {
            put_u64(out, 8, window_id);
            put_u32(out, WINDOW_ID_WIRE_LEN, serial);
            out[WINDOW_ID_WIRE_LEN + 4] = u8::from(answer);
        }
        WindowRequest::SaveInto {
            window_id,
            serial,
            location,
        } => {
            put_u64(out, 8, window_id);
            put_u64(out, SAVE_INTO_LOCATION_OFFSET, location);
            put_u32(out, SAVE_INTO_LOCATION_OFFSET + 8, serial);
        }
        WindowRequest::OfferedItems {
            window_id,
            drag,
            from,
        } => {
            put_u64(out, 8, window_id);
            put_u32(out, WINDOW_ID_WIRE_LEN, drag);
            put_u32(out, WINDOW_ID_WIRE_LEN + 4, from);
        }
        WindowRequest::DropLanding {
            window_id,
            serial,
            ref step,
        } => write_drop_landing(out, window_id, serial, step),
        _ => {}
    }
}

/// Write the operands of a [`WindowRequest::BeginDrag`]: the window, the
/// count, the flags and filetype, the first name and its hidden ending, then
/// each picture shown.
fn write_begin_drag(out: &mut [u8], window_id: u64, items: &DragItems) {
    put_u64(out, 8, window_id);
    put_u32(out, DRAG_COUNT_OFFSET, items.count());
    let openable = if items.openable() { DRAG_OPENABLE } else { 0 };
    let typed = if items.filetype().is_some() {
        DRAG_TYPED
    } else {
        0
    };
    out[DRAG_FLAGS_OFFSET] = openable | typed;
    put_u16(
        out,
        DRAG_FILETYPE_OFFSET,
        items.filetype().map_or(0, Filetype::get),
    );
    let text = items.first().as_str().as_bytes();
    out[DRAG_NAME_LEN_OFFSET] = items.first().len_byte();
    let mut at = DRAG_NAME_OFFSET + text.len();
    out[DRAG_NAME_OFFSET..at].copy_from_slice(text);
    out[at] = items.hidden;
    at += 1;
    for picture in items.pictures() {
        at = write_drag_picture(out, at, picture);
    }
}

/// Write the operands of a [`WindowRequest::DropLanding`]: the window, the
/// report, and the one step.
fn write_drop_landing(out: &mut [u8], window_id: u64, serial: u32, step: &LandingStep) {
    put_u64(out, 8, window_id);
    put_u32(out, WINDOW_ID_WIRE_LEN, serial);
    match *step {
        LandingStep::Making { item, ref name } => {
            out[DROP_LANDING_STEP_OFFSET] = LANDING_MAKING;
            put_u32(out, DROP_LANDING_ITEM_OFFSET, item);
            out[DROP_LANDING_DETAIL_OFFSET] = name.len_byte();
            let text = name.as_str().as_bytes();
            out[DROP_LANDING_NAME_OFFSET..DROP_LANDING_NAME_OFFSET + text.len()]
                .copy_from_slice(text);
        }
        LandingStep::Made { item, outcome } => {
            out[DROP_LANDING_STEP_OFFSET] = LANDING_MADE;
            put_u32(out, DROP_LANDING_ITEM_OFFSET, item);
            out[DROP_LANDING_DETAIL_OFFSET] = outcome.to_wire();
        }
        LandingStep::Ended => out[DROP_LANDING_STEP_OFFSET] = LANDING_ENDED,
    }
}

/// Write `picture` at `at` in `out`, answering where the next begins: its
/// flags, where it stood and its class picture's id, then its own picture's
/// source and path and the version its listing saw, where it carries them.
fn write_drag_picture(out: &mut [u8], mut at: usize, picture: &DragPicture) -> usize {
    let (mut flags, (dx, dy)) = picture
        .from
        .map_or((0, (0, 0)), |from| (DRAG_PICTURE_PLACED, from));
    if let Some(own) = &picture.own {
        flags |= DRAG_PICTURE_OWN;
        if own.stamp.is_some() {
            flags |= DRAG_PICTURE_STAMPED;
        }
    }
    out[at] = flags;
    put_i32(out, at + 1, dx);
    put_i32(out, at + 5, dy);
    out[at + 9] = picture.icon.len_byte();
    at += DRAG_PICTURE_HEAD;
    let asset = picture.icon.as_str().as_bytes();
    out[at..at + asset.len()].copy_from_slice(asset);
    at += asset.len();
    let Some(own) = &picture.own else {
        return at;
    };
    out[at] = own.source.to_wire();
    out[at + 1] = own.path.len_byte();
    at += DRAG_OWN_HEAD;
    let path = own.path.as_str().as_bytes();
    out[at..at + path.len()].copy_from_slice(path);
    at += path.len();
    if let Some(stamp) = &own.stamp {
        out[at..at + DocumentStamp::WIRE_LEN].copy_from_slice(&stamp.to_le_bytes());
        at += DocumentStamp::WIRE_LEN;
    }
    at
}

/// Decode a request that moves a file between an application and the user: a
/// pick, a drag, and the pulls that conclude them.
fn read_transfer_request(op: u16, bytes: &[u8]) -> Result<WindowRequest, Errno> {
    match op {
        OP_PICK_FILE => read_pick_file(bytes),
        OP_BEGIN_DRAG => read_begin_drag(bytes),
        OP_DRAG_VERDICT => {
            exact_len(bytes, DRAG_VERDICT_WIRE_LEN)?;
            Ok(WindowRequest::DragVerdict {
                window_id: nonzero_id(read_u64(bytes, 8))?,
                serial: read_u32(bytes, WINDOW_ID_WIRE_LEN),
                verdict: DropOperation::verdict_from_wire(bytes[WINDOW_ID_WIRE_LEN + 4])?,
            })
        }
        OP_QUERY_DRAG_SPOT => {
            exact_len(bytes, QUERY_DRAG_SPOT_WIRE_LEN)?;
            Ok(WindowRequest::QueryDragSpot {
                window_id: nonzero_id(read_u64(bytes, 8))?,
                serial: read_u32(bytes, WINDOW_ID_WIRE_LEN),
            })
        }
        OP_SAVE_OFFER_ANSWER | OP_FILE_OFFER_ANSWER => {
            exact_len(bytes, SAVE_OFFER_ANSWER_WIRE_LEN)?;
            let window_id = nonzero_id(read_u64(bytes, 8))?;
            let serial = read_u32(bytes, WINDOW_ID_WIRE_LEN);
            let answer = flag_at(bytes, WINDOW_ID_WIRE_LEN + 4)?;
            Ok(if op == OP_SAVE_OFFER_ANSWER {
                WindowRequest::SaveOfferAnswer {
                    window_id,
                    serial,
                    accepts: answer,
                }
            } else {
                WindowRequest::FileOfferAnswer {
                    window_id,
                    serial,
                    places: answer,
                }
            })
        }
        OP_DROP_LANDING => read_drop_landing(bytes),
        OP_ITEMS_OFFER_ANSWER => {
            exact_len(bytes, ITEMS_OFFER_ANSWER_WIRE_LEN)?;
            Ok(WindowRequest::ItemsOfferAnswer {
                window_id: nonzero_id(read_u64(bytes, 8))?,
                serial: read_u32(bytes, WINDOW_ID_WIRE_LEN),
                verdict: DropOperation::verdict_from_wire(bytes[WINDOW_ID_WIRE_LEN + 4])?,
            })
        }
        OP_OFFERED_ITEMS => {
            exact_len(bytes, OFFERED_ITEMS_WIRE_LEN)?;
            Ok(WindowRequest::OfferedItems {
                window_id: nonzero_id(read_u64(bytes, 8))?,
                drag: read_u32(bytes, WINDOW_ID_WIRE_LEN),
                from: read_u32(bytes, WINDOW_ID_WIRE_LEN + 4),
            })
        }
        OP_OFFERED_FILE => {
            exact_len(bytes, OFFERED_FILE_WIRE_LEN)?;
            Ok(WindowRequest::OfferedFile {
                window_id: nonzero_id(read_u64(bytes, 8))?,
                serial: read_u32(bytes, WINDOW_ID_WIRE_LEN),
            })
        }
        OP_PLACE_DROPPED => read_place_dropped(bytes),
        // A zero location is the decline, so only the window must name one.
        OP_SAVE_INTO => {
            exact_len(bytes, SAVE_INTO_WIRE_LEN)?;
            Ok(WindowRequest::SaveInto {
                window_id: nonzero_id(read_u64(bytes, 8))?,
                serial: read_u32(bytes, SAVE_INTO_LOCATION_OFFSET + 8),
                location: read_u64(bytes, SAVE_INTO_LOCATION_OFFSET),
            })
        }
        _ => {
            exact_len(bytes, WINDOW_ID_WIRE_LEN)?;
            let window_id = nonzero_id(read_u64(bytes, 8))?;
            Ok(match op {
                OP_TAKE_PICKED_NAME => WindowRequest::TakePickedName { window_id },
                OP_TAKE_PICKED_FILE => WindowRequest::TakePickedFile { window_id },
                OP_TAKE_PICKED_PATH => WindowRequest::TakePickedPath { window_id },
                _ => WindowRequest::TakeDropTarget { window_id },
            })
        }
    }
}

/// Write a [`WindowRequest::PlaceDropped`]'s window, grant and name.
fn write_place_dropped(
    out: &mut [u8],
    window_id: u64,
    name: &DocumentName,
    grant: core::num::NonZeroU64,
) {
    put_u64(out, 8, window_id);
    put_u64(out, PLACE_DROPPED_GRANT_OFFSET, grant.get());
    out[PLACE_DROPPED_NAME_LEN_OFFSET] = name.len_byte();
    let name = name.as_str().as_bytes();
    out[PLACE_DROPPED_NAME_OFFSET..PLACE_DROPPED_NAME_OFFSET + name.len()].copy_from_slice(name);
}

/// Decode a [`WindowRequest::PlaceDropped`]: the window, a grant naming a
/// delegation, and the name, the frame exactly as long as the name.
fn read_place_dropped(bytes: &[u8]) -> Result<WindowRequest, Errno> {
    let name_len = *bytes
        .get(PLACE_DROPPED_NAME_LEN_OFFSET)
        .ok_or(Errno::BufferTooSmall)?;
    if usize::from(name_len) > crate::FS_NAME_MAX {
        return Err(Errno::LengthOutOfRange);
    }
    exact_len(bytes, PLACE_DROPPED_NAME_OFFSET + usize::from(name_len))?;
    let grant = core::num::NonZeroU64::new(read_u64(bytes, PLACE_DROPPED_GRANT_OFFSET))
        .ok_or(Errno::OutOfRange)?;
    let mut name = [0u8; crate::FS_NAME_MAX];
    name[..usize::from(name_len)].copy_from_slice(&bytes[PLACE_DROPPED_NAME_OFFSET..]);
    Ok(WindowRequest::PlaceDropped {
        window_id: nonzero_id(read_u64(bytes, 8))?,
        name: DocumentName::from_wire(name_len, &name)?,
        grant,
    })
}

/// Decode a [`WindowRequest::DropLanding`]: the window, the serial, and one
/// known step, the frame ending with what that step carries.
fn read_drop_landing(bytes: &[u8]) -> Result<WindowRequest, Errno> {
    let tag = *bytes
        .get(DROP_LANDING_STEP_OFFSET)
        .ok_or(Errno::BufferTooSmall)?;
    let window_id = nonzero_id(read_u64(bytes, 8))?;
    let serial = read_u32(bytes, WINDOW_ID_WIRE_LEN);
    let step = match tag {
        LANDING_ENDED => LandingStep::Ended,
        LANDING_MADE => {
            exact_len(bytes, DROP_LANDING_NAME_OFFSET)?;
            LandingStep::Made {
                item: read_u32(bytes, DROP_LANDING_ITEM_OFFSET),
                outcome: LandingOutcome::from_wire(bytes[DROP_LANDING_DETAIL_OFFSET])?,
            }
        }
        LANDING_MAKING => {
            let len = *bytes
                .get(DROP_LANDING_DETAIL_OFFSET)
                .ok_or(Errno::BufferTooSmall)?;
            let text = bytes
                .get(DROP_LANDING_NAME_OFFSET..DROP_LANDING_NAME_OFFSET + usize::from(len))
                .ok_or(Errno::BufferTooSmall)?;
            let mut name = [0u8; crate::FS_NAME_MAX];
            name.get_mut(..text.len())
                .ok_or(Errno::LengthOutOfRange)?
                .copy_from_slice(text);
            LandingStep::Making {
                item: read_u32(bytes, DROP_LANDING_ITEM_OFFSET),
                name: LandingName::from_wire(len, &name)?,
            }
        }
        _ => return Err(Errno::OutOfRange),
    };
    let request = WindowRequest::DropLanding {
        window_id,
        serial,
        step,
    };
    exact_len(bytes, request.wire_len())?;
    Ok(request)
}

/// Decode the operands of a [`WindowRequest::BeginDrag`]: the count, the
/// flags, the filetype exactly when they say there is one, a name exactly as
/// long as its length byte says, how much of it is hidden, and a picture for
/// each item shown, the frame ending with the last.
fn read_begin_drag(bytes: &[u8]) -> Result<WindowRequest, Errno> {
    if bytes.len() < DRAG_NAME_OFFSET {
        return Err(Errno::BufferTooSmall);
    }
    let window_id = nonzero_id(read_u64(bytes, 8))?;
    let flags = bytes[DRAG_FLAGS_OFFSET];
    if flags & !(DRAG_OPENABLE | DRAG_TYPED) != 0 {
        return Err(Errno::OutOfRange);
    }
    let raw = read_u16(bytes, DRAG_FILETYPE_OFFSET);
    let filetype = match (flags & DRAG_TYPED != 0, raw) {
        (true, raw) => Some(Filetype::new(raw).ok_or(Errno::OutOfRange)?),
        (false, 0) => None,
        (false, _) => return Err(Errno::OutOfRange),
    };
    let len = bytes[DRAG_NAME_LEN_OFFSET];
    let end = DRAG_NAME_OFFSET + usize::from(len);
    let mut name = [0u8; crate::FS_NAME_MAX];
    let text = bytes
        .get(DRAG_NAME_OFFSET..end)
        .ok_or(Errno::BufferTooSmall)?;
    name.get_mut(..text.len())
        .ok_or(Errno::LengthOutOfRange)?
        .copy_from_slice(text);
    let (&hidden, mut rest) = bytes
        .get(end..)
        .and_then(<[u8]>::split_first)
        .ok_or(Errno::BufferTooSmall)?;
    let count = read_u32(bytes, DRAG_COUNT_OFFSET);
    let shown = usize::try_from(count).map_or(DRAG_SHOWN_MAX, |count| count.min(DRAG_SHOWN_MAX));
    let mut pictures = [None; DRAG_SHOWN_MAX];
    for slot in pictures.iter_mut().take(shown) {
        let (picture, tail) = read_drag_picture(rest)?;
        *slot = Some(picture);
        rest = tail;
    }
    let items = DragItems::new(
        DocumentName::from_wire(len, &name)?,
        count,
        flags & DRAG_OPENABLE != 0,
        pictures.into_iter().flatten(),
    )?
    .with_filetype(filetype)
    .with_hidden_ending(usize::from(hidden))?;
    exact_len(bytes, begin_drag_wire_len(&items))?;
    Ok(WindowRequest::BeginDrag { window_id, items })
}

/// The drag picture at the head of `bytes`, and the bytes after it: one that
/// says where it stood, or one that says nothing of it and carries no place,
/// with its item's own picture exactly where its flags say it carries one.
fn read_drag_picture(bytes: &[u8]) -> Result<(DragPicture, &[u8]), Errno> {
    let head = bytes
        .get(..DRAG_PICTURE_HEAD)
        .ok_or(Errno::BufferTooSmall)?;
    let flags = head[0];
    let owned = flags & DRAG_PICTURE_OWN != 0;
    let stamped = flags & DRAG_PICTURE_STAMPED != 0;
    if flags & !(DRAG_PICTURE_PLACED | DRAG_PICTURE_OWN | DRAG_PICTURE_STAMPED) != 0
        || (stamped && !owned)
    {
        return Err(Errno::OutOfRange);
    }
    let place = (read_i32(head, 1), read_i32(head, 5));
    let from = match (flags & DRAG_PICTURE_PLACED != 0, place) {
        (true, place) => Some(place),
        (false, (0, 0)) => None,
        (false, _) => return Err(Errno::OutOfRange),
    };
    let end = DRAG_PICTURE_HEAD + usize::from(head[9]);
    let asset = bytes
        .get(DRAG_PICTURE_HEAD..end)
        .ok_or(Errno::BufferTooSmall)?;
    let asset = core::str::from_utf8(asset).map_err(|_| Errno::OutOfRange)?;
    let icon = IconAsset::new(asset)?;
    let rest = &bytes[end..];
    let (own, rest) = if owned {
        let (own, rest) = read_drag_own_icon(rest, stamped)?;
        (Some(own), rest)
    } else {
        (None, rest)
    };
    let picture = DragPicture { icon, from, own };
    Ok((picture, rest))
}

/// The own picture at the head of `bytes`, naming the version its listing saw
/// where `stamped` says it does, and the bytes after it: refused unless its
/// path is one [`DragOwnIcon::new`] admits.
fn read_drag_own_icon(bytes: &[u8], stamped: bool) -> Result<(DragOwnIcon, &[u8]), Errno> {
    let head = bytes.get(..DRAG_OWN_HEAD).ok_or(Errno::BufferTooSmall)?;
    let source = DragOwnSource::from_wire(head[0])?;
    let end = DRAG_OWN_HEAD + usize::from(head[1]);
    let path = bytes.get(DRAG_OWN_HEAD..end).ok_or(Errno::BufferTooSmall)?;
    let path = core::str::from_utf8(path).map_err(|_| Errno::OutOfRange)?;
    let mut rest = &bytes[end..];
    let stamp = if stamped {
        let stamp = DocumentStamp::from_bytes(rest)?;
        rest = &rest[DocumentStamp::WIRE_LEN..];
        Some(stamp)
    } else {
        None
    };
    Ok((DragOwnIcon::new(source, path, stamp)?, rest))
}

/// Decode the operands of a [`WindowRequest::PickFile`]: an open names no
/// suggestion, and a save's is exactly as long as its length byte says.
fn read_pick_file(bytes: &[u8]) -> Result<WindowRequest, Errno> {
    if bytes.len() < PICK_NAME_OFFSET {
        return Err(Errno::BufferTooSmall);
    }
    let window_id = nonzero_id(read_u64(bytes, 8))?;
    let name_len = bytes[PICK_NAME_LEN_OFFSET];
    let len = usize::from(name_len);
    let text = bytes
        .get(PICK_NAME_OFFSET..PICK_NAME_OFFSET + len)
        .ok_or(Errno::BufferTooSmall)?;
    let formats = SaveFormats::read(&bytes[PICK_NAME_OFFSET + len..])?;
    exact_len(bytes, pick_file_wire_len(len, formats.wire_len()))?;
    let purpose = match bytes[PICK_PURPOSE_OFFSET] {
        PICK_PURPOSE_OPEN if name_len == 0 && formats.is_empty() => PickPurpose::Open,
        PICK_PURPOSE_IMPORT if name_len == 0 && formats.is_empty() => PickPurpose::Import,
        PICK_PURPOSE_FOLDER if name_len == 0 && formats.is_empty() => PickPurpose::Folder,
        PICK_PURPOSE_SUBTREE if name_len == 0 && formats.is_empty() => PickPurpose::Subtree,
        PICK_PURPOSE_FOLDER_PATH if name_len == 0 && formats.is_empty() => PickPurpose::FolderPath,
        PICK_PURPOSE_SAVE => {
            let mut name = [0u8; crate::FS_NAME_MAX];
            name.get_mut(..len)
                .ok_or(Errno::LengthOutOfRange)?
                .copy_from_slice(text);
            PickPurpose::Save {
                suggested: DocumentName::from_wire(name_len, &name)?,
                formats,
            }
        }
        _ => return Err(Errno::OutOfRange),
    };
    Ok(WindowRequest::PickFile { window_id, purpose })
}

/// Decode the operands of a [`WindowRequest::RevealDocument`]: neither id may
/// be zero, since one names no window and the other no location.
fn read_reveal_document(bytes: &[u8]) -> Result<WindowRequest, Errno> {
    exact_len(bytes, REVEAL_DOCUMENT_WIRE_LEN)?;
    Ok(WindowRequest::RevealDocument {
        window_id: nonzero_id(read_u64(bytes, 8))?,
        location: nonzero_id(read_u64(bytes, 16))?,
    })
}

/// Decode the operands of a [`WindowRequest::HandOverLaunch`].
///
/// The two length-prefixed fields are packed, so the frame must be exactly
/// as long as the two lengths say — a shorter one is truncation and a longer
/// one is a smuggled field.
fn read_hand_over(bytes: &[u8]) -> Result<WindowRequest, Errno> {
    if bytes.len() < HAND_OVER_PATH_OFFSET {
        return Err(Errno::BufferTooSmall);
    }
    let grant = read_u64(bytes, HAND_OVER_GRANT_OFFSET);
    let path_len = usize::from(read_u16(bytes, HAND_OVER_PATH_LEN_OFFSET));
    let name_len = usize::from(read_u16(bytes, HAND_OVER_NAME_LEN_OFFSET));
    if path_len > HAND_OVER_RUN_PATH_MAX || name_len > crate::FS_NAME_MAX {
        return Err(Errno::LengthOutOfRange);
    }
    exact_len(bytes, hand_over_wire_len(path_len, name_len))?;
    // A document is present exactly when a handle names one, and a pane
    // exactly when its flag does, so a name, a writable claim or a pane
    // beside a grant is a frame that does not mean what it says. A folder
    // and a registry key each need a grant, and never come together.
    let flags = bytes[HAND_OVER_FLAGS_OFFSET];
    let key = read_u32(bytes, HAND_OVER_KEY_OFFSET);
    let pane = flags == HAND_OVER_PANE;
    let application = flags & HAND_OVER_APPLICATION != 0;
    let malformed = flags & !(HAND_OVER_WRITABLE | HAND_OVER_PANE | HAND_OVER_APPLICATION) != 0
        || (pane && (grant != 0 || name_len == 0 || name_len > WINDOW_PANE_NAME_MAX))
        || (!pane && grant == 0 && (name_len != 0 || flags != 0))
        || (grant != 0 && flags & HAND_OVER_PANE != 0)
        || (key != 0 && (grant == 0 || application))
        || (application && name_len == 0);
    if malformed {
        return Err(Errno::OutOfRange);
    }
    let mut path_bytes = [0u8; HAND_OVER_RUN_PATH_MAX];
    path_bytes[..path_len].copy_from_slice(&bytes[HAND_OVER_PATH_OFFSET..][..path_len]);
    let run_path = BundleRunPath::from_wire(
        u16::try_from(path_len).map_err(|_| Errno::LengthOutOfRange)?,
        &path_bytes,
    )?;
    let name = &bytes[HAND_OVER_PATH_OFFSET + path_len..][..name_len];
    let name_len = u8::try_from(name_len).map_err(|_| Errno::LengthOutOfRange)?;
    let target = if pane {
        let mut name_bytes = [0u8; WINDOW_PANE_NAME_MAX];
        name_bytes[..name.len()].copy_from_slice(name);
        HandOverTarget::Pane(PaneName::from_wire(name_len, &name_bytes)?)
    } else if let Some(grant) = core::num::NonZeroU64::new(grant) {
        let mut name_bytes = [0u8; crate::FS_NAME_MAX];
        name_bytes[..name.len()].copy_from_slice(name);
        let writable = flags & HAND_OVER_WRITABLE != 0;
        if application {
            HandOverTarget::Application(HandOverApplication {
                name: ApplicationName::from_wire(name_len, &name_bytes)?,
                grant,
                writable,
            })
        } else {
            let granted = HandOverDocument {
                name: DocumentName::from_wire(name_len, &name_bytes)?,
                grant,
                writable,
            };
            match core::num::NonZeroU32::new(key) {
                Some(application) => HandOverTarget::RegisteredDocument {
                    document: granted,
                    application,
                },
                None => HandOverTarget::Document(granted),
            }
        }
    } else {
        HandOverTarget::Bare
    };
    Ok(WindowRequest::HandOverLaunch { run_path, target })
}

/// Decode the operands of a [`WindowRequest::Present`]: the window, the
/// frame index, a nonzero serial, and one to [`MAX_DAMAGE_RECTS`] damage
/// rectangles, none of them empty, the frame exactly as long as the count
/// says.
fn read_present(bytes: &[u8]) -> Result<WindowRequest, Errno> {
    if bytes.len() < PRESENT_WIRE_LEN {
        return Err(Errno::LengthOutOfRange);
    }
    let count = usize::try_from(read_u32(bytes, 20))
        .ok()
        .filter(|count| (1..=MAX_DAMAGE_RECTS).contains(count))
        .ok_or(Errno::LengthOutOfRange)?;
    exact_len(bytes, PRESENT_WIRE_LEN + count * PRESENT_RECT_LEN)?;
    let window_id = nonzero_id(read_u64(bytes, 8))?;
    let frame_index = read_u32(bytes, 16);
    let serial = nonzero_id(read_u64(bytes, 24))?;
    let mut rects = [NO_RECT; MAX_DAMAGE_RECTS];
    for (index, rect) in rects.iter_mut().take(count).enumerate() {
        let at = PRESENT_WIRE_LEN + index * PRESENT_RECT_LEN;
        *rect = DamageRect {
            x: read_u32(bytes, at),
            y: read_u32(bytes, at + 4),
            width_px: read_u32(bytes, at + 8),
            height_px: read_u32(bytes, at + 12),
        };
    }
    Ok(WindowRequest::Present {
        window_id,
        frame_index,
        serial,
        damage: DamageList::new(&rects[..count])?,
    })
}

/// Decode the operands of a [`WindowRequest::SetTitle`]: the window being
/// retitled and its new title, validated by the same [`WindowTitle`] wire
/// decode a `Create` title goes through, with the reserved tail required
/// zero.
/// Decode a [`WindowRequest::SetTooltip`] from its exact-length frame.
fn read_set_tooltip(bytes: &[u8]) -> Result<WindowRequest, Errno> {
    exact_len(bytes, SET_TOOLTIP_WIRE_LEN)?;
    let window_id = nonzero_id(read_u64(bytes, 8))?;
    let region = WindowRegion::read_at(bytes, SET_TOOLTIP_REGION_OFFSET)?;
    let mut text_bytes = [0u8; TOOLTIP_TEXT_MAX];
    text_bytes.copy_from_slice(&bytes[SET_TOOLTIP_TEXT_OFFSET..SET_TOOLTIP_WIRE_LEN]);
    let text = TooltipText::from_wire(bytes[SET_TOOLTIP_LEN_OFFSET], &text_bytes)?;
    Ok(WindowRequest::SetTooltip {
        window_id,
        region,
        text,
    })
}

/// Decode a [`WindowRequest::PlaceWindow`].
fn read_place_window(bytes: &[u8]) -> Result<WindowRequest, Errno> {
    exact_len(bytes, WINDOW_PAIR_WIRE_LEN)?;
    Ok(WindowRequest::PlaceWindow {
        window_id: nonzero_id(read_u64(bytes, 8))?,
        x: read_i32(bytes, WINDOW_PAIR_X),
        y: read_i32(bytes, WINDOW_PAIR_Y),
    })
}

/// Decode a [`WindowRequest::MoveWindow`].
fn read_move_window(bytes: &[u8]) -> Result<WindowRequest, Errno> {
    exact_len(bytes, WINDOW_PAIR_WIRE_LEN)?;
    Ok(WindowRequest::MoveWindow {
        window_id: nonzero_id(read_u64(bytes, 8))?,
        dx: read_i32(bytes, WINDOW_PAIR_X),
        dy: read_i32(bytes, WINDOW_PAIR_Y),
    })
}

/// Decode a [`WindowRequest::PlaceAttached`]: any offset is a place.
fn read_place_attached(bytes: &[u8]) -> Result<WindowRequest, Errno> {
    exact_len(bytes, WINDOW_PAIR_WIRE_LEN)?;
    let window_id = nonzero_id(read_u64(bytes, 8))?;
    let (offset_x, offset_y) = (
        read_i32(bytes, WINDOW_PAIR_X),
        read_i32(bytes, WINDOW_PAIR_Y),
    );
    if !attached_offset_in_range(offset_x, offset_y) {
        return Err(Errno::OutOfRange);
    }
    Ok(WindowRequest::PlaceAttached {
        window_id,
        offset_x,
        offset_y,
    })
}

/// Whether an attached window's offset lies within [`ATTACHED_OFFSET_MOST`]
/// on both axes.
const fn attached_offset_in_range(offset_x: i32, offset_y: i32) -> bool {
    offset_x.unsigned_abs() <= ATTACHED_OFFSET_MOST.unsigned_abs()
        && offset_y.unsigned_abs() <= ATTACHED_OFFSET_MOST.unsigned_abs()
}

/// Decode a [`WindowRequest::RestackWindow`]: a window put against itself is
/// refused.
fn read_restack_window(bytes: &[u8]) -> Result<WindowRequest, Errno> {
    exact_len(bytes, RESTACK_WIRE_LEN)?;
    let window_id = nonzero_id(read_u64(bytes, 8))?;
    let anchor = nonzero_id(read_u64(bytes, RESTACK_ANCHOR))?;
    if anchor == window_id {
        return Err(Errno::OutOfRange);
    }
    Ok(WindowRequest::RestackWindow {
        window_id,
        anchor,
        place: StackPlace::from_wire(bytes[RESTACK_PLACE])?,
    })
}

/// Whether wire operation `op` places or furnishes a window.
const fn is_placement_op(op: u16) -> bool {
    matches!(
        op,
        OP_PLACE_WINDOW
            | OP_MOVE_WINDOW
            | OP_RESTACK_WINDOW
            | OP_SET_SCROLL_BARS
            | OP_SET_FURNITURE
            | OP_PLACE_ATTACHED
    )
}

/// Decode a request that places or furnishes a window, `op` its operation.
fn read_placement(op: u16, bytes: &[u8]) -> Result<WindowRequest, Errno> {
    match op {
        OP_PLACE_WINDOW => read_place_window(bytes),
        OP_MOVE_WINDOW => read_move_window(bytes),
        OP_RESTACK_WINDOW => read_restack_window(bytes),
        OP_SET_SCROLL_BARS => read_set_scroll_bars(bytes),
        OP_PLACE_ATTACHED => read_place_attached(bytes),
        _ => read_set_furniture(bytes),
    }
}

/// Decode a [`WindowRequest::SetFurniture`].
fn read_set_furniture(bytes: &[u8]) -> Result<WindowRequest, Errno> {
    exact_len(bytes, FURNITURE_WIRE_LEN)?;
    Ok(WindowRequest::SetFurniture {
        window_id: nonzero_id(read_u64(bytes, 8))?,
        furniture: WindowFurniture::from_wire(bytes[FURNITURE_AT])?,
    })
}

/// Decode a [`WindowRequest::SetScrollBars`]: an axis it does not declare
/// carries nothing, and one it does scrolls a line of something and shows
/// from within its content.
fn read_set_scroll_bars(bytes: &[u8]) -> Result<WindowRequest, Errno> {
    exact_len(bytes, SCROLL_BARS_WIRE_LEN)?;
    let window_id = nonzero_id(read_u64(bytes, 8))?;
    let place = ScrollBarPlace::from_wire(bytes[SCROLL_BARS_PLACE])?;
    let axes = bytes[SCROLL_BARS_AXES];
    if axes & !(SCROLL_BARS_HAS_VERTICAL | SCROLL_BARS_HAS_HORIZONTAL | SCROLL_BARS_REPEATS) != 0
        || bytes[SCROLL_BARS_AXES + 1..SCROLL_BARS_VERTICAL]
            .iter()
            .any(|&byte| byte != 0)
    {
        return Err(Errno::OutOfRange);
    }
    let span = |at: usize, bit: u8| -> Result<Option<ScrollSpan>, Errno> {
        let field = &bytes[at..at + SCROLL_SPAN_LEN];
        if axes & bit == 0 {
            return if field.iter().all(|&byte| byte == 0) {
                Ok(None)
            } else {
                Err(Errno::OutOfRange)
            };
        }
        let span = ScrollSpan {
            content: read_u64(bytes, at),
            offset: read_u64(bytes, at + 8),
            line: read_u32(bytes, at + 16),
        };
        if !span.is_well_formed() {
            return Err(Errno::OutOfRange);
        }
        Ok(Some(span))
    };
    Ok(WindowRequest::SetScrollBars {
        window_id,
        bars: ScrollBars {
            place,
            vertical: span(SCROLL_BARS_VERTICAL, SCROLL_BARS_HAS_VERTICAL)?,
            horizontal: span(SCROLL_BARS_HORIZONTAL, SCROLL_BARS_HAS_HORIZONTAL)?,
            repeats: axes & SCROLL_BARS_REPEATS != 0,
        },
    })
}

/// Decode a [`WindowRequest::SetSizing`]: the window whose range is
/// restated and the range itself, refused on the same terms a `Create`'s is.
fn read_set_sizing(bytes: &[u8]) -> Result<WindowRequest, Errno> {
    exact_len(bytes, SET_SIZING_WIRE_LEN)?;
    let window_id = nonzero_id(read_u64(bytes, 8))?;
    let sizing = read_sizing(bytes, SET_SIZING_OFFSET)?;
    Ok(WindowRequest::SetSizing { window_id, sizing })
}

/// Decode a [`WindowRequest::SetSizeState`]: the window addressed and the
/// state asked for, refusing any discriminant outside the closed set.
fn read_set_size_state(bytes: &[u8]) -> Result<WindowRequest, Errno> {
    exact_len(bytes, SET_SIZE_STATE_WIRE_LEN)?;
    let window_id = nonzero_id(read_u64(bytes, 8))?;
    let state = WindowSizeState::from_wire(bytes[SET_SIZE_STATE_OFFSET])?;
    Ok(WindowRequest::SetSizeState { window_id, state })
}

/// Decode a request a window makes of the seat — its pointer, the keyboard,
/// the clipboard: a shape or a kind outside its closed set is refused, and so
/// is a clipboard payload past [`CLIPBOARD_MAX_BYTES`], before anything is
/// mapped for it.
fn read_input_request(op: u16, bytes: &[u8]) -> Result<WindowRequest, Errno> {
    let window_id = |bytes: &[u8]| nonzero_id(read_u64(bytes, 8));
    let handle = |bytes: &[u8]| nonzero_id(read_u64(bytes, CLIPBOARD_HANDLE_OFFSET));
    match op {
        OP_ACTIVATE_WINDOW => {
            exact_len(bytes, WINDOW_ID_WIRE_LEN)?;
            Ok(WindowRequest::ActivateWindow {
                window_id: window_id(bytes)?,
            })
        }
        OP_SET_CURSOR => {
            exact_len(bytes, SET_CURSOR_WIRE_LEN)?;
            Ok(WindowRequest::SetCursor {
                window_id: window_id(bytes)?,
                shape: CursorShape::from_wire(bytes[SET_CURSOR_OFFSET])?,
            })
        }
        OP_SET_KEYBOARD_MODE => {
            exact_len(bytes, SEAT_SETTING_WIRE_LEN)?;
            Ok(WindowRequest::SetKeyboardMode {
                window_id: window_id(bytes)?,
                mode: KeyboardMode::from_wire(bytes[SEAT_SETTING_OFFSET])?,
            })
        }
        OP_LOCK_POINTER => {
            exact_len(bytes, SEAT_SETTING_WIRE_LEN)?;
            Ok(WindowRequest::LockPointer {
                window_id: window_id(bytes)?,
                locked: flag_at(bytes, SEAT_SETTING_OFFSET)?,
            })
        }
        OP_SET_CLIPBOARD => {
            exact_len(bytes, SET_CLIPBOARD_WIRE_LEN)?;
            let len = read_u64(bytes, SET_CLIPBOARD_LEN_OFFSET);
            if usize::try_from(len).map_or(true, |len| len > CLIPBOARD_MAX_BYTES) {
                return Err(Errno::LengthOutOfRange);
            }
            Ok(WindowRequest::SetClipboard {
                window_id: window_id(bytes)?,
                shm_handle: handle(bytes)?,
                len,
                kind: ClipboardKind::from_wire(bytes[SET_CLIPBOARD_KIND_OFFSET])?,
            })
        }
        _ => {
            exact_len(bytes, GET_CLIPBOARD_WIRE_LEN)?;
            Ok(WindowRequest::GetClipboard {
                window_id: window_id(bytes)?,
                shm_handle: handle(bytes)?,
            })
        }
    }
}

fn read_set_title(bytes: &[u8]) -> Result<WindowRequest, Errno> {
    exact_len(bytes, SET_TITLE_WIRE_LEN)?;
    let window_id = nonzero_id(read_u64(bytes, 8))?;
    let title = decode_title(bytes, SET_TITLE_LEN_OFFSET)?;
    Ok(WindowRequest::SetTitle { window_id, title })
}

/// Write `menu`'s rows into `out` at `at`: one fixed-width record per
/// declared row, then those rows' text in row order. Returns the offset just
/// past the block.
///
/// The one definition both variable-length operations share
/// ([`WindowRequest::SetAppBar`], [`WindowRequest::OpenMenu`]), so a row
/// record cannot be laid out one way by a declaration and another by an
/// open (mirrors [`read_menu_block`]).
fn write_menu_block(out: &mut [u8], at: usize, menu: &AppMenu) -> usize {
    let text = at + menu.len() * APP_MENU_ROW_WIRE_LEN;
    for (index, record) in menu.rows[..menu.len()].iter().enumerate() {
        let record_at = at + index * APP_MENU_ROW_WIRE_LEN;
        out[record_at] = record.kind.wire();
        out[record_at + APP_MENU_ROW_FLAGS_OFFSET] = record.flags;
        out[record_at + APP_MENU_ROW_PARENT_OFFSET] = record.parent;
        out[record_at + APP_MENU_ROW_LABEL_LEN_OFFSET] = record.label_len;
        out[record_at + APP_MENU_ROW_SHORTCUT_LEN_OFFSET] = record.shortcut_len;
        out[record_at + APP_MENU_ROW_REASON_LEN_OFFSET] = record.reason_len;
        out[record_at + APP_MENU_ROW_ENTRY_LEN_OFFSET] = record.entry_len;
        out[record_at + APP_MENU_ROW_ICON_LEN_OFFSET] = record.icon_len;
        put_u16(
            out,
            record_at + APP_MENU_ROW_ID_OFFSET,
            record.kind.wire_id(),
        );
        put_u16(
            out,
            record_at + APP_MENU_ROW_ENTRY_ID_OFFSET,
            record.entry_id,
        );
        put_u16(
            out,
            record_at + APP_MENU_ROW_SYMBOL_OFFSET,
            record.kind.wire_symbol(),
        );
        out[record_at + APP_MENU_ROW_ENTRY_SELECTED_OFFSET] = record.entry_selected.start;
        out[record_at + APP_MENU_ROW_ENTRY_SELECTED_OFFSET + 1] = record.entry_selected.end;
        out[record_at + APP_MENU_ROW_MORE_OFFSET] = record.more;
    }
    let len = usize::from(menu.text_len);
    out[text..text + len].copy_from_slice(&menu.text[..len]);
    text + len
}

/// Decode `count` row records at `at` in `bytes`, and the `text_len` bytes of
/// row text that follow them, into `menu` — refusing anything a builder could
/// not have produced (mirrors [`write_menu_block`], offset for offset).
///
/// Every row goes through the same [`AppMenu::push_row`] shape rule the
/// builder applies, so a menu that crossed the wire is exactly a menu an
/// application could have constructed — there is no second, weaker set of
/// rules on the receiving side. Each row's text is taken strictly in row
/// order and the text block must be consumed exactly, so there is no offset
/// to point anywhere, no two rows can share bytes, and no text can ride along
/// unread.
///
/// The caller has already fixed the frame's length against these very counts
/// ([`exact_len`]), which is what makes every read here in bounds.
fn read_menu_block(
    menu: &mut AppMenu,
    bytes: &[u8],
    at: usize,
    count: usize,
    text_len: usize,
) -> Result<(), Errno> {
    let text_at = at + count * APP_MENU_ROW_WIRE_LEN;
    let text = &bytes[text_at..text_at + text_len];
    let mut cursor = 0usize;
    for index in 0..count {
        let record_at = at + index * APP_MENU_ROW_WIRE_LEN;
        let record = &bytes[record_at..record_at + APP_MENU_ROW_WIRE_LEN];
        let (row, parent) = read_app_menu_row(record, text, &mut cursor)?;
        menu.push_row(&row, parent)?;
    }
    if cursor != text_len {
        return Err(Errno::LengthOutOfRange);
    }
    Ok(())
}

/// Write an icon-bar declaration's operand block: the event route, the
/// click behaviour, the declared row count and text length, the revision,
/// then the shared menu block (mirrors [`read_app_bar`]).
///
/// The block ends with the last text byte, so the counts and the frame
/// length state the same thing and one menu has exactly one encoding.
fn write_app_bar(out: &mut [u8], bar: &AppBar) {
    put_u64(out, 8, bar.event_endpoint);
    out[APP_BAR_CLICK_OFFSET] = bar.click.to_wire();
    out[APP_BAR_ROW_COUNT_OFFSET] = bar.menu.len;
    put_u16(out, APP_BAR_TEXT_LEN_OFFSET, bar.menu.text_len);
    put_u32(out, APP_BAR_REVISION_OFFSET, bar.revision);
    write_menu_block(out, APP_BAR_ROWS_OFFSET, &bar.menu);
}

/// Decode an icon-bar declaration (mirrors [`write_app_bar`]).
fn read_app_bar(bytes: &[u8]) -> Result<WindowRequest, Errno> {
    if bytes.len() < APP_BAR_ROWS_OFFSET {
        return Err(Errno::BufferTooSmall);
    }
    let count = usize::from(bytes[APP_BAR_ROW_COUNT_OFFSET]);
    let text_len = usize::from(read_u16(bytes, APP_BAR_TEXT_LEN_OFFSET));
    if count > APP_MENU_MAX_TOTAL_ROWS || text_len > APP_MENU_TEXT_BYTES {
        return Err(Errno::LengthOutOfRange);
    }
    // The counts are read before the length is fixed, so a declaration whose
    // frame does not hold exactly the rows and text it claims is refused
    // rather than read short or read into a neighbouring field.
    exact_len(bytes, app_bar_wire_len(count, text_len))?;
    let event_endpoint = read_u64(bytes, 8);
    if crate::ipc::is_reserved_endpoint(event_endpoint) {
        return Err(Errno::OutOfRange);
    }
    let click = AppBarClick::from_wire(bytes[APP_BAR_CLICK_OFFSET]).ok_or(Errno::OutOfRange)?;
    let mut menu = AppMenu::EMPTY;
    read_menu_block(&mut menu, bytes, APP_BAR_ROWS_OFFSET, count, text_len)?;
    Ok(WindowRequest::SetAppBar(AppBar {
        event_endpoint,
        click,
        menu,
        revision: read_u32(bytes, APP_BAR_REVISION_OFFSET),
    }))
}

/// Write `menu` as the titled menu block at `at`: the prologue, the rows and
/// their text, then the title.
fn write_titled_menu(out: &mut [u8], at: usize, menu: &AppMenu) {
    out[at + TITLED_MENU_TITLE_LEN] = menu.title.len_byte();
    out[at + TITLED_MENU_ROW_COUNT] = menu.len;
    put_u16(out, at + TITLED_MENU_TEXT_LEN, menu.text_len);
    let title_at = write_menu_block(out, at + TITLED_MENU_ROWS, menu);
    let title = &menu.title.raw_bytes()[..usize::from(menu.title.len_byte())];
    out[title_at..title_at + title.len()].copy_from_slice(title);
}

/// Decode the titled menu block at `at`, which must end the request exactly
/// (mirrors [`write_titled_menu`]).
///
/// The title is bounded and content-checked by the very validator a row
/// label goes through, because that is exactly what it is: a name the
/// desktop draws in its own chrome, never a credential. A menu with no rows
/// is refused — there would be nothing to show.
fn read_titled_menu(bytes: &[u8], at: usize) -> Result<AppMenu, Errno> {
    let rows_at = at + TITLED_MENU_ROWS;
    if bytes.len() < rows_at {
        return Err(Errno::BufferTooSmall);
    }
    let title_len = usize::from(bytes[at + TITLED_MENU_TITLE_LEN]);
    let count = usize::from(bytes[at + TITLED_MENU_ROW_COUNT]);
    let text_len = usize::from(read_u16(bytes, at + TITLED_MENU_TEXT_LEN));
    if count > APP_MENU_MAX_TOTAL_ROWS
        || text_len > APP_MENU_TEXT_BYTES
        || title_len > APP_MENU_LABEL_MAX
    {
        return Err(Errno::LengthOutOfRange);
    }
    if count == 0 {
        return Err(Errno::OutOfRange);
    }
    exact_len(bytes, at + titled_menu_len(count, text_len, title_len))?;
    // The title trails the whole menu block, whose length the counts above
    // already state, so it is read before the rows the menu is then filled
    // with rather than needing a second pass to find.
    let title_at = rows_at + menu_block_len(count, text_len);
    let mut cursor = 0usize;
    let title = read_app_menu_text::<0, APP_MENU_LABEL_MAX>(
        &bytes[title_at..],
        &mut cursor,
        bytes[at + TITLED_MENU_TITLE_LEN],
    )?;
    let mut menu = AppMenu::titled(title);
    read_menu_block(&mut menu, bytes, rows_at, count, text_len)?;
    Ok(menu)
}

/// Decode one fixed-width menu row record, taking its text from `text` at
/// `cursor` and advancing it past what the row claimed.
///
/// The icon a row's `flags` say its `icon_len` bytes of `text` at `cursor`
/// name: a bundle, a class asset or a RISC OS application folder, never two,
/// and never an empty asset or folder.
fn read_app_menu_icon(
    flags: u8,
    text: &[u8],
    cursor: &mut usize,
    icon_len: u8,
) -> Result<AppMenuIcon, Errno> {
    Ok(
        match flags & (APP_MENU_ROW_FLAG_ASSET | APP_MENU_ROW_FLAG_RISCOS) {
            APP_MENU_ROW_FLAG_ASSET => AppMenuIcon::Asset(read_app_menu_text::<1, ICON_ASSET_MAX>(
                text, cursor, icon_len,
            )?),
            APP_MENU_ROW_FLAG_RISCOS => {
                match read_app_menu_text::<0, ICON_PATH_MAX>(text, cursor, icon_len)? {
                    folder if folder.is_empty() => return Err(Errno::OutOfRange),
                    folder => AppMenuIcon::RiscOsApplication(folder),
                }
            }
            0 => match read_app_menu_text::<0, ICON_PATH_MAX>(text, cursor, icon_len)? {
                bundle if bundle.is_empty() => AppMenuIcon::None,
                bundle => AppMenuIcon::Bundle(bundle),
            },
            _ => return Err(Errno::OutOfRange),
        },
    )
}

/// A field a row's kind does not use must be zero, so a row has exactly one
/// encoding and a client cannot smuggle bytes through an ignored field.
fn read_app_menu_row(
    record: &[u8],
    text: &[u8],
    cursor: &mut usize,
) -> Result<(AppMenuRow, Option<u8>), Errno> {
    let flags = record[APP_MENU_ROW_FLAGS_OFFSET];
    let more = record[APP_MENU_ROW_MORE_OFFSET];
    if more & !APP_MENU_ROW_MORE_GIVES_CHILD != 0 {
        return Err(Errno::OutOfRange);
    }
    let gives_child = more & APP_MENU_ROW_MORE_GIVES_CHILD != 0;
    let enabled = flags & APP_MENU_ROW_FLAG_ENABLED != 0;
    let opens_entry = flags & APP_MENU_ROW_FLAG_OPENS_ENTRY != 0;
    let repeatable = flags & APP_MENU_ROW_FLAG_REPEATABLE != 0;
    let mark = AppMenuMark::from_u8((flags & APP_MENU_ROW_MARK_MASK) >> APP_MENU_ROW_MARK_SHIFT)?;
    let role = if flags & APP_MENU_ROW_FLAG_DESTRUCTIVE == 0 {
        AppMenuRole::Neutral
    } else {
        AppMenuRole::Destructive
    };
    let parent = match record[APP_MENU_ROW_PARENT_OFFSET] {
        PARENT_NONE => None,
        parent => Some(parent),
    };
    let id = read_u16(record, APP_MENU_ROW_ID_OFFSET);
    let entry_id = read_u16(record, APP_MENU_ROW_ENTRY_ID_OFFSET);
    let symbol = read_u16(record, APP_MENU_ROW_SYMBOL_OFFSET);
    let selected = usize::from(record[APP_MENU_ROW_ENTRY_SELECTED_OFFSET])
        ..usize::from(record[APP_MENU_ROW_ENTRY_SELECTED_OFFSET + 1]);
    let label = read_app_menu_text::<0, APP_MENU_LABEL_MAX>(
        text,
        cursor,
        record[APP_MENU_ROW_LABEL_LEN_OFFSET],
    )?;
    let shortcut = read_app_menu_text::<0, APP_MENU_SHORTCUT_MAX>(
        text,
        cursor,
        record[APP_MENU_ROW_SHORTCUT_LEN_OFFSET],
    )?;
    let reason = read_app_menu_text::<0, APP_MENU_REASON_MAX>(
        text,
        cursor,
        record[APP_MENU_ROW_REASON_LEN_OFFSET],
    )?;
    let initial = read_app_menu_text::<0, APP_MENU_ENTRY_MAX>(
        text,
        cursor,
        record[APP_MENU_ROW_ENTRY_LEN_OFFSET],
    )?;
    let icon = read_app_menu_icon(flags, text, cursor, record[APP_MENU_ROW_ICON_LEN_OFFSET])?;
    // Only a chooseable row states any of this, so a row of another kind
    // carrying it is refused rather than read with the extra silently
    // dropped. A submenu may state why it cannot open, as an item may.
    let item_only = shortcut.is_empty()
        && initial.is_empty()
        && icon == AppMenuIcon::None
        && !opens_entry
        && !repeatable
        && !gives_child
        && entry_id == 0
        && selected == (0..0)
        && mark == AppMenuMark::None
        && role == AppMenuRole::Neutral;
    let bare =
        item_only && reason.is_empty() && label.is_empty() && !enabled && id == 0 && symbol == 0;
    let row = match record[0] {
        APP_MENU_KIND_ITEM => {
            let symbol = match symbol {
                0 => None,
                stated => Some(AppMenuSymbol::from_wire(stated)?),
            };
            let mut item = AppMenuItem::stating(AppMenuItemId::new(id)?, label, symbol)
                .with_mark(mark)
                .with_shortcut(shortcut)
                .with_reason(reason)
                .with_role(role);
            item.icon = icon;
            item.repeatable = repeatable;
            item.gives_child = gives_child;
            if entry_id != 0 {
                let entry = AppMenuEntry::new(AppMenuItemId::new(entry_id)?, initial)
                    .with_selection(selected)?;
                item = item.with_entry(if opens_entry {
                    entry.opened_by_choosing()
                } else {
                    entry
                });
            } else if !initial.is_empty() || selected != (0..0) || opens_entry {
                // Initial text, a selection, or opening on a choice with no
                // id to answer with names a field nothing could commit.
                return Err(Errno::OutOfRange);
            }
            AppMenuRow::Item(if enabled { item } else { item.disabled() })
        }
        // A submenu draws a chevron where an item draws its caption, and
        // opens rather than acting, so it states neither and has no id.
        APP_MENU_KIND_SUBMENU if item_only && id == 0 => AppMenuRow::Submenu {
            label,
            enabled,
            symbol: AppMenuSymbol::from_wire(symbol)?,
            reason,
        },
        APP_MENU_KIND_SEPARATOR if bare => AppMenuRow::Separator,
        APP_MENU_KIND_INFO if bare => AppMenuRow::Info,
        // A known kind whose guard failed and an unknown one are the same
        // refusal: the row states something its kind cannot.
        _ => return Err(Errno::OutOfRange),
    };
    Ok((row, parent))
}

/// Take `len` bytes of validated text from `text` at `cursor`, advancing it.
///
/// One reader for all three of a row's fields, so each is bounded and
/// content-checked by its own type's validator rather than by a per-field
/// copy of the same rule.
fn read_app_menu_text<const MIN: usize, const MAX: usize>(
    text: &[u8],
    cursor: &mut usize,
    len: u8,
) -> Result<BoundedText<MIN, MAX>, Errno> {
    let end = usize::from(len)
        .checked_add(*cursor)
        .ok_or(Errno::LengthOutOfRange)?;
    let bytes = text.get(*cursor..end).ok_or(Errno::LengthOutOfRange)?;
    let field = BoundedText::new(core::str::from_utf8(bytes).map_err(|_| Errno::OutOfRange)?)?;
    *cursor = end;
    Ok(field)
}

/// Write `title` into the fixed-width title field whose length byte sits at
/// `len_at` and whose text follows it.
///
/// The one title encoding the create and retitle frames share, so the two
/// cannot lay the same field out differently.
fn encode_title(out: &mut [u8], len_at: usize, title: &WindowTitle) {
    out[len_at] = title.len;
    let text = len_at.saturating_add(1);
    out[text..text.saturating_add(WINDOW_TITLE_MAX)].copy_from_slice(&title.bytes);
}

/// Read the fixed-width title field whose length byte sits at `len_at`, as
/// [`encode_title`] wrote it.
fn decode_title(bytes: &[u8], len_at: usize) -> Result<WindowTitle, Errno> {
    let text = len_at + 1;
    let mut title = [0u8; WINDOW_TITLE_MAX];
    title.copy_from_slice(&bytes[text..text + WINDOW_TITLE_MAX]);
    WindowTitle::from_wire(bytes[len_at], &title)
}

/// Encode the window id + title payload of [`WindowRequest::SetTitle`]
/// (mirrors [`read_set_title`]).
fn encode_set_title(out: &mut [u8], window_id: u64, title: &WindowTitle) {
    put_u64(out, 8, window_id);
    encode_title(out, SET_TITLE_LEN_OFFSET, title);
}

/// Decode the operands of a [`WindowRequest::Create`]: the granted region
/// and event route, the frame layout, the title, and the resizability and
/// minimum client size the app asks the window manager for.
///
/// The widest operand block the protocol carries, so it reads as its own
/// step rather than crowding out every other operation in the decoder.
///
/// The minimum is untrusted, so it is taken only where it can mean
/// something: any size is a legitimate floor for a resizable window (the
/// window manager enforces it against its own furniture floor and the
/// screen), while a fixed-size window that declares one is contradicting
/// itself and is refused.
fn read_create(bytes: &[u8]) -> Result<WindowRequest, Errno> {
    exact_len(bytes, CREATE_WIRE_LEN)?;
    let SurfaceOperands {
        window_id,
        shm_handle,
        event_endpoint,
        layout,
    } = read_surface_operands(bytes)?;
    let title = decode_title(bytes, CREATE_TITLE_LEN_OFFSET)?;
    Ok(WindowRequest::Create {
        window_id,
        shm_handle,
        event_endpoint,
        frame_count: layout.frame_count,
        width_px: layout.width_px,
        height_px: layout.height_px,
        stride_bytes: layout.stride_bytes,
        format: layout.format,
        title,
        sizing: read_sizing(bytes, CREATE_SIZING_OFFSET)?,
    })
}

/// Decode the sizing contract in the block at `at`: the resizable flag and
/// the four range fields that follow it.
///
/// A range stated by a window that is never resized is a contradiction
/// [`WindowSizing`] cannot hold, so a frame carrying one is refused rather
/// than silently stripped of the half that does not fit. So is a maximum
/// below its own minimum, which names no size at all: an unset maximum is
/// spelled `0`, never a value the floor already excludes.
fn read_sizing(bytes: &[u8], at: usize) -> Result<WindowSizing, Errno> {
    let range = WindowSizing::Resizable {
        min_width_px: read_u32(bytes, at + SIZING_MIN_WIDTH),
        min_height_px: read_u32(bytes, at + SIZING_MIN_HEIGHT),
        max_width_px: read_u32(bytes, at + SIZING_MAX_WIDTH),
        max_height_px: read_u32(bytes, at + SIZING_MAX_HEIGHT),
    };
    let silent = range.min_width_px() == 0
        && range.min_height_px() == 0
        && range.max_width_px() == 0
        && range.max_height_px() == 0;
    match bytes[at] {
        0 if silent => Ok(WindowSizing::Fixed),
        0 => Err(Errno::LengthOutOfRange),
        1 if crossed_sizing(range) => Err(Errno::OutOfRange),
        1 => Ok(range),
        _ => Err(Errno::OutOfRange),
    }
}

/// Write `sizing` into `out` at `at`, in the one layout
/// [`read_sizing`] reads (mirrors it).
fn write_sizing(out: &mut [u8], at: usize, sizing: WindowSizing) {
    out[at] = u8::from(sizing.resizable());
    put_u32(out, at + SIZING_MIN_WIDTH, sizing.min_width_px());
    put_u32(out, at + SIZING_MIN_HEIGHT, sizing.min_height_px());
    put_u32(out, at + SIZING_MAX_WIDTH, sizing.max_width_px());
    put_u32(out, at + SIZING_MAX_HEIGHT, sizing.max_height_px());
}

/// Whether `sizing` declares a resize maximum below its own minimum on
/// either axis — a range naming no reachable size.
///
/// An absent maximum is spelled `0`, so it never reads as crossed. The one
/// definition both the encoder's pre-check and the decoder consult, so a
/// client can never send a range the session would only reject.
const fn crossed_sizing(sizing: WindowSizing) -> bool {
    const fn crossed(min: u32, max: u32) -> bool {
        max != 0 && max < min
    }
    crossed(sizing.min_width_px(), sizing.max_width_px())
        || crossed(sizing.min_height_px(), sizing.max_height_px())
}

/// What a [`WindowRequest::CreatePopup`], a [`WindowRequest::CreateTool`] and
/// a [`WindowRequest::CreateAttached`] all open with: the surface prologue and
/// frame layout every surface-opening request carries, the word naming what
/// it hangs from, and its offset from there.
struct Transient {
    hangs_from: u64,
    surface: SurfaceOperands,
    offset: (i32, i32),
}

impl Transient {
    /// Write the block at the offsets [`read_transient`] reads it from.
    fn write_to(&self, out: &mut [u8]) {
        self.surface.write_to(out);
        put_u64(out, TRANSIENT_PARENT_OFFSET, self.hangs_from);
        put_i32(out, TRANSIENT_OFFSET_X, self.offset.0);
        put_i32(out, TRANSIENT_OFFSET_Y, self.offset.1);
    }
}

/// Decode what every transient opens with, failing closed exactly as
/// `Create` does: on a reserved endpoint or a bad geometry. What it hangs
/// from and the offsets are not bounded here: each decoder says which parents
/// it takes, the session clamps a popup or tool window onto the screen, and
/// an attached window's decoder bounds its own.
fn read_transient(bytes: &[u8]) -> Result<Transient, Errno> {
    let surface = read_surface_operands(bytes)?;
    Ok(Transient {
        hangs_from: read_u64(bytes, TRANSIENT_PARENT_OFFSET),
        surface,
        offset: (
            read_i32(bytes, TRANSIENT_OFFSET_X),
            read_i32(bytes, TRANSIENT_OFFSET_Y),
        ),
    })
}

/// Decode a [`WindowRequest::TakeAppBarText`]: a row and the revision it
/// answers, and nothing past them.
fn read_take_app_bar_text(bytes: &[u8]) -> Result<WindowRequest, Errno> {
    exact_len(bytes, TAKE_APP_BAR_TEXT_WIRE_LEN)?;
    if bytes[14..TAKE_APP_BAR_TEXT_WIRE_LEN]
        .iter()
        .any(|&b| b != 0)
    {
        return Err(Errno::OutOfRange);
    }
    let item = AppMenuItemId::new(read_u16(bytes, 8))?;
    Ok(WindowRequest::TakeAppBarText {
        item,
        revision: read_u32(bytes, 10),
    })
}

/// Decode a request that opens a transient of a window, `op` its operation.
fn read_create_transient(op: u16, bytes: &[u8]) -> Result<WindowRequest, Errno> {
    match op {
        OP_CREATE_POPUP => read_create_popup(bytes),
        OP_CREATE_TOOL => read_create_tool(bytes),
        OP_CREATE_DIALOG => read_create_dialog(bytes),
        _ => read_create_attached(bytes),
    }
}

/// Decode the operands of a [`WindowRequest::CreatePopup`]: what every
/// transient opens with, and nothing more.
fn read_create_popup(bytes: &[u8]) -> Result<WindowRequest, Errno> {
    exact_len(bytes, CREATE_POPUP_WIRE_LEN)?;
    let Transient {
        hangs_from,
        surface:
            SurfaceOperands {
                window_id,
                shm_handle,
                event_endpoint,
                layout,
            },
        offset: (offset_x, offset_y),
    } = read_transient(bytes)?;
    Ok(WindowRequest::CreatePopup {
        window_id,
        parent_window_id: nonzero_id(hangs_from)?,
        shm_handle,
        event_endpoint,
        frame_count: layout.frame_count,
        width_px: layout.width_px,
        height_px: layout.height_px,
        stride_bytes: layout.stride_bytes,
        format: layout.format,
        offset_x,
        offset_y,
    })
}

/// Decode the operands of a [`WindowRequest::CreateTool`]: what every
/// transient opens with, then the carry, the title and the sizing, which is
/// refused on the terms a `Create`'s is.
///
/// A carry has one encoding: a flag of `0` with a zero place, or `1` with a
/// place along the band — inside the client's width, since the band is as
/// wide as the client. A dirty carry field is refused as a dirty tail is.
fn read_create_tool(bytes: &[u8]) -> Result<WindowRequest, Errno> {
    exact_len(bytes, CREATE_TOOL_WIRE_LEN)?;
    let Transient {
        hangs_from,
        surface:
            SurfaceOperands {
                window_id,
                shm_handle,
                event_endpoint,
                layout,
            },
        offset: (offset_x, offset_y),
    } = read_transient(bytes)?;
    let place = read_u32(bytes, TOOL_CARRY_OFFSET);
    let carry = match bytes[TOOL_CARRY_FLAG_OFFSET] {
        0 if place == 0 => None,
        0 => return Err(Errno::BadMagic),
        1 if place < layout.width_px => Some(place),
        _ => return Err(Errno::OutOfRange),
    };
    Ok(WindowRequest::CreateTool {
        window_id,
        parent_window_id: nonzero_id(hangs_from)?,
        shm_handle,
        event_endpoint,
        frame_count: layout.frame_count,
        width_px: layout.width_px,
        height_px: layout.height_px,
        stride_bytes: layout.stride_bytes,
        format: layout.format,
        offset_x,
        offset_y,
        carry,
        title: decode_title(bytes, TOOL_TITLE_LEN_OFFSET)?,
        sizing: read_sizing(bytes, TOOL_SIZING_OFFSET)?,
    })
}

/// Decode the operands of a [`WindowRequest::CreateAttached`]: what every
/// transient opens with, then its framing.
fn read_create_attached(bytes: &[u8]) -> Result<WindowRequest, Errno> {
    exact_len(bytes, CREATE_ATTACHED_WIRE_LEN)?;
    let Transient {
        hangs_from,
        surface:
            SurfaceOperands {
                window_id,
                shm_handle,
                event_endpoint,
                layout,
            },
        offset: (offset_x, offset_y),
    } = read_transient(bytes)?;
    let (on, framed) = (
        AttachedOn::from_wire(hangs_from),
        flag_at(bytes, ATTACHED_FRAMED_OFFSET)?,
    );
    if !attached_offset_in_range(offset_x, offset_y) || !on.admits(framed) {
        return Err(Errno::OutOfRange);
    }
    Ok(WindowRequest::CreateAttached {
        window_id,
        on,
        shm_handle,
        event_endpoint,
        frame_count: layout.frame_count,
        width_px: layout.width_px,
        height_px: layout.height_px,
        stride_bytes: layout.stride_bytes,
        format: layout.format,
        offset_x,
        offset_y,
        framed,
    })
}

/// Decode the operands of a [`WindowRequest::CreateDialog`]: the shared
/// surface prologue and frame layout, failing closed as `Create` does, then a
/// non-zero owner, a modality in the closed set, and the title.
fn read_create_dialog(bytes: &[u8]) -> Result<WindowRequest, Errno> {
    exact_len(bytes, CREATE_DIALOG_WIRE_LEN)?;
    let SurfaceOperands {
        window_id,
        shm_handle,
        event_endpoint,
        layout,
    } = read_surface_operands(bytes)?;
    Ok(WindowRequest::CreateDialog {
        window_id,
        owner_window_id: nonzero_id(read_u64(bytes, DIALOG_OWNER_OFFSET))?,
        shm_handle,
        event_endpoint,
        frame_count: layout.frame_count,
        width_px: layout.width_px,
        height_px: layout.height_px,
        stride_bytes: layout.stride_bytes,
        format: layout.format,
        modality: DialogModality::from_wire(bytes[DIALOG_MODALITY_OFFSET])?,
        title: decode_title(bytes, DIALOG_TITLE_LEN_OFFSET)?,
    })
}

/// Decode a [`WindowRequest::OpenLayer`]: the shared surface prologue and
/// frame layout every surface-opening request carries, then the screen point
/// and stacking layer that are this operation's own.
///
/// Fails closed exactly as `CreatePopup`: a reserved event endpoint, a bad
/// geometry, or a depth outside the closed set is refused. The screen point
/// is an unconstrained signed pair — the session clamps the surface onto the
/// work area, so any point is a legitimate ask — but the *extent* is bounded
/// here by [`DESKTOP_LAYER_MAX_SIDE_PHYSICAL`]: the wire carries physical
/// pixels and the decoder knows no scale, so it refuses only what no scale
/// could admit, and the session holds the size to the logical bound at the
/// live one.
fn read_open_layer(bytes: &[u8]) -> Result<WindowRequest, Errno> {
    exact_len(bytes, OPEN_LAYER_WIRE_LEN)?;
    let SurfaceOperands {
        window_id,
        shm_handle,
        event_endpoint,
        layout,
    } = read_surface_operands(bytes)?;
    if layout.width_px > DESKTOP_LAYER_MAX_SIDE_PHYSICAL
        || layout.height_px > DESKTOP_LAYER_MAX_SIDE_PHYSICAL
    {
        return Err(Errno::LengthOutOfRange);
    }
    Ok(WindowRequest::OpenLayer {
        window_id,
        shm_handle,
        event_endpoint,
        frame_count: layout.frame_count,
        width_px: layout.width_px,
        height_px: layout.height_px,
        stride_bytes: layout.stride_bytes,
        format: layout.format,
        x: read_i32(bytes, LAYER_OPEN_X),
        y: read_i32(bytes, LAYER_OPEN_Y),
        depth: LayerDepth::from_u8(bytes[LAYER_OPEN_DEPTH])?,
    })
}

/// The frame-layout fields `Create`, `CreatePopup` and `Resize` share
/// verbatim at the same wire offsets: the frame count, geometry, stride, and
/// pixel format.
struct FrameLayout {
    frame_count: u32,
    width_px: u32,
    height_px: u32,
    stride_bytes: u32,
    format: DisplayFormat,
}

impl FrameLayout {
    /// Write the block at the offsets [`read_frame_layout`] reads it from, so
    /// encoding and decoding can never disagree about where it sits.
    fn write_to(&self, out: &mut [u8]) {
        put_u32(out, FRAME_LAYOUT_AT, self.frame_count);
        put_u32(out, FRAME_LAYOUT_AT + 4, self.width_px);
        put_u32(out, FRAME_LAYOUT_AT + 8, self.height_px);
        put_u32(out, FRAME_LAYOUT_AT + 12, self.stride_bytes);
        out[FRAME_LAYOUT_AT + 16] = self.format.as_u8();
    }
}

/// How the compositor resamples a view where it scales one in software; a
/// display engine scales a view through its own filter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum ViewFilter {
    /// Each source pixel a block of whole pixels, blended only where blocks
    /// meet.
    #[default]
    Sharp = 0,
    /// Bilinear throughout.
    Smooth = 1,
}

impl ViewFilter {
    /// Its wire byte.
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// The filter `value` names.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for a byte naming none.
    pub const fn from_u8(value: u8) -> Result<Self, Errno> {
        match value {
            0 => Ok(Self::Sharp),
            1 => Ok(Self::Smooth),
            _ => Err(Errno::OutOfRange),
        }
    }
}

/// A picture a window's frames carry after the window's own rows, at a size
/// of its own and at the frames' stride, shown scaled into `placement`: the
/// way a client hands the compositor a picture to enlarge rather than
/// enlarging it itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowView {
    /// The picture's width in pixels; never zero.
    pub width_px: u32,
    /// Its height in pixels; never zero.
    pub height_px: u32,
    /// Where the window shows it, in the window's pixels: never empty and
    /// never past the window.
    pub placement: DamageRect,
    /// How it is resampled in software.
    pub filter: ViewFilter,
}

impl WindowView {
    /// Whether it can be carried by frames of a `width_px` × `height_px`
    /// window at `stride_bytes` in `format`: a picture, a placement within
    /// the window, a stride holding its rows, and rows counted in a `u32`.
    ///
    /// # Errors
    ///
    /// [`Errno::LengthOutOfRange`] for any of those it is not.
    pub fn check_in(
        &self,
        width_px: u32,
        height_px: u32,
        stride_bytes: u32,
        format: DisplayFormat,
    ) -> Result<(), Errno> {
        let within = |at: u32, len: u32, extent: u32| {
            len != 0 && u64::from(at) + u64::from(len) <= u64::from(extent)
        };
        let row = u64::from(self.width_px) * u64::from(format.bytes_per_pixel());
        let fits = self.width_px != 0
            && self.height_px != 0
            && within(self.placement.x, self.placement.width_px, width_px)
            && within(self.placement.y, self.placement.height_px, height_px)
            && row <= u64::from(stride_bytes)
            && height_px.checked_add(self.height_px).is_some();
        if fits {
            Ok(())
        } else {
            Err(Errno::LengthOutOfRange)
        }
    }
}

/// The prologue every surface-opening request begins with: the granted
/// region, the event route, the shared frame layout and the id the surface
/// is named by.
struct SurfaceOperands {
    window_id: u64,
    shm_handle: u64,
    event_endpoint: u64,
    layout: FrameLayout,
}

impl SurfaceOperands {
    /// Write the prologue at the offsets [`read_surface_operands`] reads it
    /// from.
    fn write_to(&self, out: &mut [u8]) {
        put_u64(out, 8, self.shm_handle);
        put_u64(out, 16, self.event_endpoint);
        self.layout.write_to(out);
        put_u64(out, SURFACE_ID_OFFSET, self.window_id);
    }
}

/// Decode the surface prologue, failing closed on a reserved event route, a
/// bad frame layout or the zero id: the one reading every surface-opening
/// request shares.
fn read_surface_operands(bytes: &[u8]) -> Result<SurfaceOperands, Errno> {
    let event_endpoint = read_u64(bytes, 16);
    if crate::ipc::is_reserved_endpoint(event_endpoint) {
        return Err(Errno::OutOfRange);
    }
    Ok(SurfaceOperands {
        window_id: nonzero_id(read_u64(bytes, SURFACE_ID_OFFSET))?,
        shm_handle: read_u64(bytes, 8),
        event_endpoint,
        layout: read_frame_layout(bytes)?,
    })
}

/// Decode and validate the frame layout those requests carry at
/// [`FRAME_LAYOUT_AT`] — the frame count within `1..=WINDOW_MAX_FRAMES`, a
/// non-zero geometry, a known pixel format, and a stride that holds at least
/// one scanline. The one definition every such arm shares, so the geometry
/// bounds can never diverge between opening, popping up, and resizing a
/// window.
fn read_frame_layout(bytes: &[u8]) -> Result<FrameLayout, Errno> {
    let frame_count = read_u32(bytes, FRAME_LAYOUT_AT);
    if frame_count == 0 || frame_count > WINDOW_MAX_FRAMES {
        return Err(Errno::LengthOutOfRange);
    }
    let width_px = read_u32(bytes, FRAME_LAYOUT_AT + 4);
    let height_px = read_u32(bytes, FRAME_LAYOUT_AT + 8);
    let stride_bytes = read_u32(bytes, FRAME_LAYOUT_AT + 12);
    let format = DisplayFormat::from_u8(bytes[FRAME_LAYOUT_AT + 16])?;
    if width_px == 0 || height_px == 0 {
        return Err(Errno::LengthOutOfRange);
    }
    let min_stride = u64::from(width_px) * u64::from(format.bytes_per_pixel());
    if u64::from(stride_bytes) < min_stride {
        return Err(Errno::LengthOutOfRange);
    }
    Ok(FrameLayout {
        frame_count,
        width_px,
        height_px,
        stride_bytes,
        format,
    })
}

/// Refuse a request frame that is not exactly `len` bytes long.
///
/// Short is truncation and long is a field smuggled past the operation's
/// own end; both fail closed. Checking the length is what makes every
/// operand read below it in-bounds by construction.
fn exact_len(bytes: &[u8], len: usize) -> Result<(), Errno> {
    match bytes.len().cmp(&len) {
        Ordering::Less => Err(Errno::BufferTooSmall),
        Ordering::Greater => Err(Errno::BadMagic),
        Ordering::Equal => Ok(()),
    }
}

/// An object id is never zero: zero names nothing and is refused rather
/// than looked up.
fn nonzero_id(id: u64) -> Result<u64, Errno> {
    if id == 0 {
        return Err(Errno::OutOfRange);
    }
    Ok(id)
}

/// The ids a connected client names what it creates by — windows of every
/// kind, layer surfaces, menu opens and alerts — each `prefix << 32 | n` with
/// `n` counting up from `next` ([`WindowRequest::Connect`]).
///
/// The session keeps one per connect and admits an id only from the process
/// holding its prefix and at or past its `next`, so no two clients' ids meet
/// and none is named twice; the client keeps the same range and mints from
/// it, so it never waits on the session for a name. Prefix 0 is the
/// session's own.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ObjectIds {
    prefix: core::num::NonZeroU32,
    /// The next serial; zero once the range is spent, since serial zero
    /// names nothing.
    next: u32,
}

impl ObjectIds {
    /// The range under `prefix` whose next serial is `next`, or `None` for
    /// serial zero, which names nothing.
    #[must_use]
    pub const fn new(prefix: core::num::NonZeroU32, next: u32) -> Option<Self> {
        if next == 0 {
            return None;
        }
        Some(Self { prefix, next })
    }

    /// The process's prefix.
    #[must_use]
    pub const fn prefix(self) -> core::num::NonZeroU32 {
        self.prefix
    }

    /// The next serial, or `None` once the range is spent.
    #[must_use]
    pub const fn next(self) -> Option<u32> {
        if self.next == 0 {
            return None;
        }
        Some(self.next)
    }

    /// The next id, the range moved past it: `None` once the range is spent.
    pub fn mint(&mut self) -> Option<u64> {
        let serial = self.next()?;
        self.next = serial.checked_add(1).unwrap_or(0);
        Some(object_id(self.prefix.get(), serial))
    }

    /// Admit `id` as named by this range's process: under its prefix and at
    /// or past its next serial, which moves past it.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for an id under another prefix, below the next
    /// serial — one named before, or skipped — serial zero, or any id once
    /// the range is spent.
    pub fn admit(&mut self, id: u64) -> Result<(), Errno> {
        let [p0, p1, p2, p3, s0, s1, s2, s3] = id.to_be_bytes();
        let prefix = u32::from_be_bytes([p0, p1, p2, p3]);
        let serial = u32::from_be_bytes([s0, s1, s2, s3]);
        if prefix != self.prefix.get() || self.next == 0 || serial < self.next {
            return Err(Errno::OutOfRange);
        }
        self.next = serial.checked_add(1).unwrap_or(0);
        Ok(())
    }
}

/// The id serial `serial` names under `prefix`.
#[must_use]
pub const fn object_id(prefix: u32, serial: u32) -> u64 {
    ((prefix as u64) << 32) | serial as u64
}

/// The most id ranges one process holds at once ([`WindowRequest::Connect`]):
/// a containment bound on what a process that connects in a loop can make the
/// session keep, far above the one client an application connects.
pub const OBJECT_RANGES_MAX: usize = 8;

/// Reply length, in bytes, of a request answered with a handle: the shared
/// status word then, on success, the non-zero handle
/// ([`WindowRequest::TakeZoneStore`]'s delegation).
pub const WINDOW_HANDLE_REPLY_LEN: usize = 12;

/// Encode a handle outcome: on success the non-zero handle after a zero
/// status word; on refusal the shared status frame (a negative [`Errno`]
/// discriminant) zero-padded to the same length, so a client always issues
/// one fixed-size receive.
#[must_use]
pub fn encode_handle_reply(result: Result<u64, Errno>) -> [u8; WINDOW_HANDLE_REPLY_LEN] {
    let mut out = [0u8; WINDOW_HANDLE_REPLY_LEN];
    match result {
        Ok(handle) => put_u64(&mut out, 4, handle),
        Err(err) => out[..4].copy_from_slice(&crate::reply::encode_status_reply(Err(err))),
    }
    out
}

/// Decode a handle reply frame.
///
/// # Errors
///
/// * [`Errno::BufferTooSmall`] — `bytes` cannot hold a whole reply.
/// * [`Errno::OutOfRange`] — a corrupt status word, or a successful reply
///   carrying the zero handle.
/// * The decoded [`Errno`] itself, when the session refused the request.
pub fn decode_handle_reply(bytes: &[u8]) -> Result<u64, Errno> {
    crate::reply::decode_status_reply(bytes)?;
    let frame = bytes
        .get(..WINDOW_HANDLE_REPLY_LEN)
        .ok_or(Errno::BufferTooSmall)?;
    nonzero_id(read_u64(frame, 4))
}

/// Reply length, in bytes, of a [`WindowRequest::GetClipboard`]: the status
/// word, the kind, three reserved bytes, the length.
pub const WINDOW_CLIPBOARD_REPLY_LEN: usize = 16;

/// Encode a [`WindowRequest::GetClipboard`] outcome.
#[must_use]
pub fn encode_clipboard_reply(
    result: Result<ClipboardHeld, Errno>,
) -> [u8; WINDOW_CLIPBOARD_REPLY_LEN] {
    let mut out = [0u8; WINDOW_CLIPBOARD_REPLY_LEN];
    match result {
        Ok(held) => {
            out[4] = held.kind.map_or(CLIPBOARD_EMPTY, ClipboardKind::wire);
            out[5] = u8::from(held.copied);
            put_u64(&mut out, 8, held.len);
        }
        Err(err) => out[..4].copy_from_slice(&crate::reply::encode_status_reply(Err(err))),
    }
    out
}

/// Decode a [`WindowRequest::GetClipboard`] reply.
///
/// # Errors
///
/// [`Errno::BufferTooSmall`] for a short frame; [`Errno::OutOfRange`] for an
/// unknown kind, a non-zero reserved byte, an empty clipboard claiming a
/// length or a copy, or a length past [`CLIPBOARD_MAX_BYTES`]; otherwise the
/// session's refusal.
pub fn decode_clipboard_reply(bytes: &[u8]) -> Result<ClipboardHeld, Errno> {
    crate::reply::decode_status_reply(bytes)?;
    let frame = bytes
        .get(..WINDOW_CLIPBOARD_REPLY_LEN)
        .ok_or(Errno::BufferTooSmall)?;
    if frame[6] != 0 || frame[7] != 0 {
        return Err(Errno::OutOfRange);
    }
    let len = read_u64(frame, 8);
    let copied = flag_at(frame, 5)?;
    let kind = match frame[4] {
        CLIPBOARD_EMPTY if len == 0 && !copied => None,
        CLIPBOARD_EMPTY => return Err(Errno::OutOfRange),
        kind => Some(ClipboardKind::from_wire(kind)?),
    };
    if usize::try_from(len).map_or(true, |len| len > CLIPBOARD_MAX_BYTES) {
        return Err(Errno::OutOfRange);
    }
    Ok(ClipboardHeld { kind, len, copied })
}

/// Reply length, in bytes, of a [`WindowRequest::Connect`]: the shared
/// status word, the [`DesktopInfo`] record, the serving session's
/// [`ProcId`], and the caller's [`ObjectIds`] — its prefix and next serial.
pub const WINDOW_CONNECT_REPLY_LEN: usize = 4 + DesktopInfo::WIRE_LEN + crate::PROC_ID_LEN + 8;

/// Reply length, in bytes, of a [`WindowRequest::TakeTerrain`] carrying a
/// full page: the shared paged-reply header and
/// [`DESKTOP_LAYER_MAX_PLATES`] plates.
///
/// The frame is *variable* length on the wire
/// ([`crate::reply::encode_page_reply`] writes only the plates the answer
/// holds), so a desktop with two windows costs two plates, not thirty-two.
pub const WINDOW_TERRAIN_REPLY_MAX: usize = crate::reply::STATUS_REPLY_LEN
    + crate::reply::PAGE_HEADER_LEN
    + DESKTOP_LAYER_MAX_PLATES as usize * TerrainPlate::WIRE_LEN;

/// Encode a [`WindowRequest::TakeTerrain`] answer: `plates` back-to-front,
/// nearest the wallpaper first.
///
/// # Errors
///
/// * [`Errno::LengthOutOfRange`] — more than [`DESKTOP_LAYER_MAX_PLATES`]
///   plates; the session truncates to the frontmost rather than calling
///   this with an over-long list.
/// * [`Errno::BufferTooSmall`] — `out` is shorter than the answer needs.
pub fn encode_terrain_reply(plates: &[TerrainPlate], out: &mut [u8]) -> Result<usize, Errno> {
    if plates.len() > DESKTOP_LAYER_MAX_PLATES as usize {
        return Err(Errno::LengthOutOfRange);
    }
    let mut records = [[0u8; TerrainPlate::WIRE_LEN]; DESKTOP_LAYER_MAX_PLATES as usize];
    for (slot, plate) in records.iter_mut().zip(plates) {
        *slot = plate.to_le_bytes();
    }
    crate::reply::encode_page_reply(&records[..plates.len()], DESKTOP_LAYER_MAX_PLATES, out)
}

/// Decode a [`WindowRequest::TakeTerrain`] answer into `out`, returning the
/// plates that were carried.
///
/// Every plate is re-validated on arrival, so a caller only ever sees
/// well-formed rectangles: a zero-extent plate refuses the whole frame
/// rather than being skipped.
///
/// # Errors
///
/// * The [`Errno`] the session refused the request with.
/// * [`Errno::BufferTooSmall`] — a truncated frame, or an `out` shorter
///   than the declared count.
/// * [`Errno::BadMagic`] — a dirty reserved pair.
/// * [`Errno::LengthOutOfRange`] — a count above
///   [`DESKTOP_LAYER_MAX_PLATES`], or a plate naming no area.
pub fn decode_terrain_reply<'a>(
    bytes: &[u8],
    out: &'a mut [TerrainPlate],
) -> Result<&'a [TerrainPlate], Errno> {
    let (count, body) =
        crate::reply::decode_page_reply(bytes, TerrainPlate::WIRE_LEN, DESKTOP_LAYER_MAX_PLATES)?;
    let count = count as usize;
    if out.len() < count {
        return Err(Errno::BufferTooSmall);
    }
    for (index, slot) in out.iter_mut().take(count).enumerate() {
        let at = index * TerrainPlate::WIRE_LEN;
        *slot = TerrainPlate::from_bytes(&body[at..at + TerrainPlate::WIRE_LEN])?;
    }
    Ok(&out[..count])
}

/// What the desktop has queued for an application to open.
///
/// A **path** names a file or folder and confers nothing: the application
/// opens it under its own authority, exactly as it would an argument. An
/// **image** is a path too, naming a disk image or archive the user opened,
/// whose volume the file manager attaches and shows. A **document** is a file
/// that has *already* been opened by whoever handed it over, reachable through
/// a one-shot delegation — which is the only form an application holding no
/// filesystem capability at all can act on; a **placed** file is one dropped
/// at a point, and an **application** a RISC OS application's folder. A
/// **pane** names a place *inside* the application: it is neither authority
/// nor a file, just a name the application resolves against its own closed
/// set of places, and one it does not recognise leaves it showing whatever it
/// already showed.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum OpenTarget<'a> {
    /// A path the user named. Bounded by [`crate::FS_PATH_MAX`].
    Path(&'a [u8]),
    /// A disk image or archive the user opened, to be attached and shown.
    /// Bounded by [`crate::FS_PATH_MAX`], and confers nothing.
    Image(&'a [u8]),
    /// A document already opened for this application.
    Document {
        /// Its own file name, for a title. Empty when the hand-over did not
        /// carry one.
        name: &'a [u8],
        /// The `fd_redeem` handle, minted to this application. Never zero.
        grant: u64,
        /// Whether the descriptor it redeems is open read-write.
        writable: bool,
    },
    /// A place inside the application. Bounded by
    /// [`WINDOW_PANE_NAME_MAX`].
    Pane(&'a [u8]),
    /// A file dropped on the application's window `window_id` at a
    /// window-local point, to be placed there: open read-only, through a
    /// one-shot delegation, after the window answered that a drop there
    /// places it.
    Placed {
        /// The window it was dropped on.
        window_id: u64,
        /// Window-local x.
        x: u32,
        /// Window-local y.
        y: u32,
        /// Its own file name, for display. Empty when unknown.
        name: &'a [u8],
        /// The `fd_redeem` handle, minted to this application. Never zero.
        grant: u64,
    },
    /// A RISC OS application folder, delegated confined beneath itself
    /// (`GRANT_SUBTREE`), for the bundle claiming RISC OS applications to boot
    /// and, as its `role` says, run. One booted only is queued just before
    /// the target it serves, with the rest of that launch.
    Application {
        /// The folder's own name. Never empty.
        name: &'a [u8],
        /// The `fd_redeem` handle, minted to this application. Never zero.
        grant: u64,
        /// Whether the folder may be written beneath.
        writable: bool,
        /// What it is to its launch.
        role: RiscOsRole,
        /// The desktop's registry key for it, if the registry keeps it.
        key: Option<core::num::NonZeroU32>,
        /// What the user chose for it.
        choices: RiscOsChoices,
    },
}

/// What a RISC OS application folder handed over is to its launch.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum RiscOsRole {
    /// Booted only: a resource the launch's programs may use.
    Resource,
    /// Booted only, and the claimant of the document the launch runs, which
    /// runs on what the user chose for it.
    Claimant,
    /// The launch's own application, run.
    Run,
}

/// The processor profile a RISC OS application runs on, as the user chose
/// it ([`RiscOsChoices`]).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum RiscOsProfile {
    /// The one each of its programs declares: 26-bit where one declares none.
    #[default]
    Declared,
    /// The 26-bit profile, whatever its programs declare.
    Bits26,
    /// The 32-bit profile, whatever its programs declare.
    Bits32,
}

/// A machine RISC OS's machine mode models.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum RiscOsMachine {
    /// An Archimedes running RISC OS 3.1.
    Archimedes,
}

/// Whether a RISC OS application runs in machine mode, as the user chose it
/// ([`RiscOsChoices`]).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum RiscOsMachineMode {
    /// As it is found to need: on the machine it was found to need, and
    /// outside machine mode while it is found to need none.
    Automatic(Option<RiscOsMachine>),
    /// Outside machine mode, and moved there only where the user says so.
    Off,
    /// In machine mode, on this machine.
    On(RiscOsMachine),
}

impl Default for RiscOsMachineMode {
    fn default() -> Self {
        Self::Automatic(None)
    }
}

/// How many colours a RISC OS application sees the desktop in, as the user
/// chose it ([`RiscOsChoices`]).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum RiscOsColours {
    /// As its age suggests: the sixteen of most desktops before RISC OS 3.5
    /// for software from before it, all of them for any other.
    #[default]
    Automatic,
    /// The desktop's sixteen.
    Sixteen,
    /// 256.
    TwoHundredAndFiftySix,
    /// Every colour there is.
    Millions,
}

/// What the user chose for a RISC OS application: kept with it in the
/// desktop's registry and carried to the bundle that runs it.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct RiscOsChoices {
    /// The processor profile, which machine mode overrides with its
    /// machine's.
    pub profile: RiscOsProfile,
    /// Whether it runs in machine mode.
    pub machine_mode: RiscOsMachineMode,
    /// The colours it sees the desktop in, where it is not in machine mode.
    pub colours: RiscOsColours,
}

impl RiscOsProfile {
    /// Its wire byte.
    const fn wire(self) -> u8 {
        match self {
            Self::Declared => 0,
            Self::Bits26 => 1,
            Self::Bits32 => 2,
        }
    }

    /// The profile `byte` encodes.
    const fn of_wire(byte: u8) -> Result<Self, Errno> {
        match byte {
            0 => Ok(Self::Declared),
            1 => Ok(Self::Bits26),
            2 => Ok(Self::Bits32),
            _ => Err(Errno::OutOfRange),
        }
    }
}

impl RiscOsMachineMode {
    /// The machine it runs on in machine mode, none outside it.
    #[must_use]
    pub const fn machine(self) -> Option<RiscOsMachine> {
        match self {
            Self::On(machine) => Some(machine),
            Self::Automatic(found) => found,
            Self::Off => None,
        }
    }

    /// Its wire byte.
    const fn wire(self) -> u8 {
        match self {
            Self::Automatic(None) => 0,
            Self::On(RiscOsMachine::Archimedes) => 1,
            Self::Off => 2,
            Self::Automatic(Some(RiscOsMachine::Archimedes)) => 3,
        }
    }

    /// The choice `byte` encodes.
    const fn of_wire(byte: u8) -> Result<Self, Errno> {
        match byte {
            0 => Ok(Self::Automatic(None)),
            1 => Ok(Self::On(RiscOsMachine::Archimedes)),
            2 => Ok(Self::Off),
            3 => Ok(Self::Automatic(Some(RiscOsMachine::Archimedes))),
            _ => Err(Errno::OutOfRange),
        }
    }
}

impl RiscOsColours {
    /// Its wire byte.
    const fn wire(self) -> u8 {
        match self {
            Self::Automatic => 0,
            Self::Sixteen => 1,
            Self::TwoHundredAndFiftySix => 2,
            Self::Millions => 3,
        }
    }

    /// The choice `byte` encodes.
    const fn of_wire(byte: u8) -> Result<Self, Errno> {
        match byte {
            0 => Ok(Self::Automatic),
            1 => Ok(Self::Sixteen),
            2 => Ok(Self::TwoHundredAndFiftySix),
            3 => Ok(Self::Millions),
            _ => Err(Errno::OutOfRange),
        }
    }
}

impl RiscOsChoices {
    /// Encoded length.
    pub const WIRE_LEN: usize = 3;

    /// Whether the user made any of them: what an application was found to
    /// need is found again, so it is none.
    #[must_use]
    pub const fn made(self) -> bool {
        !matches!(
            self,
            Self {
                profile: RiscOsProfile::Declared,
                machine_mode: RiscOsMachineMode::Automatic(_),
                colours: RiscOsColours::Automatic,
            }
        )
    }

    /// Its wire form: the profile, machine mode, then the colours.
    #[must_use]
    pub const fn to_wire(self) -> [u8; Self::WIRE_LEN] {
        [
            self.profile.wire(),
            self.machine_mode.wire(),
            self.colours.wire(),
        ]
    }

    /// The choices `wire` encodes.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for a byte outside its closed set.
    pub const fn from_wire(wire: [u8; Self::WIRE_LEN]) -> Result<Self, Errno> {
        match (
            RiscOsProfile::of_wire(wire[0]),
            RiscOsMachineMode::of_wire(wire[1]),
            RiscOsColours::of_wire(wire[2]),
        ) {
            (Ok(profile), Ok(machine_mode), Ok(colours)) => Ok(Self {
                profile,
                machine_mode,
                colours,
            }),
            _ => Err(Errno::OutOfRange),
        }
    }
}

/// A change to what the user chose for a RISC OS application: the choices it
/// makes, each one it leaves alone kept as the registry holds it, so a change
/// made in one place never undoes one made since in another.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct RiscOsChoicesChange {
    /// The processor profile chosen, none to keep the one held.
    pub profile: Option<RiscOsProfile>,
    /// Machine mode as chosen, none to keep what is held.
    pub machine_mode: Option<RiscOsMachineMode>,
    /// The colours chosen, none to keep those held.
    pub colours: Option<RiscOsColours>,
}

impl RiscOsChoicesChange {
    /// Encoded length.
    pub const WIRE_LEN: usize = RiscOsChoices::WIRE_LEN;

    /// The wire byte of a choice the change keeps: outside every closed set.
    const KEEP: u8 = 0xFF;

    /// `held` with the change made to it.
    #[must_use]
    pub fn applied_to(self, held: RiscOsChoices) -> RiscOsChoices {
        RiscOsChoices {
            profile: self.profile.unwrap_or(held.profile),
            machine_mode: self.machine_mode.unwrap_or(held.machine_mode),
            colours: self.colours.unwrap_or(held.colours),
        }
    }

    /// This change, then `later`: each choice `later` makes, and each other
    /// one this does.
    #[must_use]
    pub fn then(self, later: Self) -> Self {
        Self {
            profile: later.profile.or(self.profile),
            machine_mode: later.machine_mode.or(self.machine_mode),
            colours: later.colours.or(self.colours),
        }
    }

    /// Its wire form: [`RiscOsChoices::to_wire`]'s, each choice kept `0xFF`.
    #[must_use]
    pub const fn to_wire(self) -> [u8; Self::WIRE_LEN] {
        let profile = match self.profile {
            Some(profile) => profile.wire(),
            None => Self::KEEP,
        };
        let machine_mode = match self.machine_mode {
            Some(machine_mode) => machine_mode.wire(),
            None => Self::KEEP,
        };
        let colours = match self.colours {
            Some(colours) => colours.wire(),
            None => Self::KEEP,
        };
        [profile, machine_mode, colours]
    }

    /// The change `wire` encodes.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for a byte neither `0xFF` nor in its closed set.
    pub const fn from_wire(wire: [u8; Self::WIRE_LEN]) -> Result<Self, Errno> {
        let profile = match wire[0] {
            Self::KEEP => None,
            byte => match RiscOsProfile::of_wire(byte) {
                Ok(profile) => Some(profile),
                Err(err) => return Err(err),
            },
        };
        let machine_mode = match wire[1] {
            Self::KEEP => None,
            byte => match RiscOsMachineMode::of_wire(byte) {
                Ok(machine_mode) => Some(machine_mode),
                Err(err) => return Err(err),
            },
        };
        let colours = match wire[2] {
            Self::KEEP => None,
            byte => match RiscOsColours::of_wire(byte) {
                Ok(colours) => Some(colours),
                Err(err) => return Err(err),
            },
        };
        Ok(Self {
            profile,
            machine_mode,
            colours,
        })
    }
}

/// Longest pane name an [`OpenTarget::Pane`] may carry, in bytes.
///
/// A fixed validation bound, not a capacity: a pane name is resolved
/// against an application's own closed set of places, so it is a short
/// identifier and never user text. Thirty-two bytes is more than any such
/// identifier needs and keeps the queued entry small.
pub const WINDOW_PANE_NAME_MAX: usize = 32;

/// Encoded length of a [`WindowRequest::TakeOpenTarget`] reply: a status
/// word, the entry's kind, the text length, a grant handle, where a placed
/// file was dropped, then room for the widest path the filesystem admits.
///
/// The path is at [`crate::FS_PATH_MAX`] because that is what a path is; the
/// frame is *variable* length on the wire ([`encode_open_target_reply`]
/// writes only what the answer holds), so the empty answer costs thirty-two
/// bytes rather than four kibibytes. Both sides hold their buffer once for
/// the life of the connection rather than taking one per call.
pub const WINDOW_OPEN_TARGET_REPLY_MAX: usize = OPEN_TARGET_REPLY_TEXT_OFFSET + crate::FS_PATH_MAX;

/// Most items a carried drag shows: the one pressed in front, and the next of
/// what is carried behind it.
pub const DRAG_SHOWN_MAX: usize = 4;

/// One item a drag shows: the class picture its source shows it with, its own
/// picture where a path names one, and where that picture's centre stood in
/// the source window, from the press, in pixels — `None` where the source
/// showed none of it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct DragPicture {
    /// The class picture its source shows it with, which its own falls back
    /// to.
    pub icon: IconAsset,
    /// Where its picture's centre stood, from the press.
    pub from: Option<(i32, i32)>,
    /// Its own picture, where it is a bundle or a RISC OS application.
    pub own: Option<DragOwnIcon>,
}

/// What a dragged item's own picture is read from.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum DragOwnSource {
    /// An application bundle, drawn by the icon its signed manifest declares.
    Bundle,
    /// A RISC OS application directory, drawn by the sprite RISC OS's Filer
    /// shows it by.
    RiscOsApplication,
}

impl DragOwnSource {
    /// The source's wire value.
    const fn to_wire(self) -> u8 {
        match self {
            Self::Bundle => 1,
            Self::RiscOsApplication => 2,
        }
    }

    /// The source a wire value names.
    fn from_wire(value: u8) -> Result<Self, Errno> {
        match value {
            1 => Ok(Self::Bundle),
            2 => Ok(Self::RiscOsApplication),
            _ => Err(Errno::OutOfRange),
        }
    }

    /// Whether `leaf`, a path's last component, names one of these.
    fn names(self, leaf: &str) -> bool {
        match self {
            Self::Bundle => crate::appinfo::is_bundle_name(leaf),
            Self::RiscOsApplication => crate::fs::is_riscos_application_name(leaf),
        }
    }
}

/// A dragged item's own picture: the bundle or RISC OS application at an
/// absolute path, at the version its listing named where it named one.
///
/// A path the desktop draws from under its own identity, never one it opens
/// for the dragging application: only the icon a bundle's signed manifest
/// declares, or an application's own sprite, is drawn, and nothing read
/// returns to the application, as for a menu row's bundle
/// ([`AppMenuItem::with_icon_bundle`]).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct DragOwnIcon {
    source: DragOwnSource,
    path: IconPath,
    stamp: Option<DocumentStamp>,
}

impl DragOwnIcon {
    /// The `source` at the absolute `path`, listed at `stamp` where its listing
    /// named a version: the one check a drag's builder and its decoder make.
    ///
    /// # Errors
    ///
    /// [`Errno::LengthOutOfRange`] for a path longer than [`ICON_PATH_MAX`],
    /// which a drag carries as its class picture alone, and
    /// [`Errno::OutOfRange`] for one holding a control character, not
    /// absolute, or whose last component does not name a `source`.
    pub fn new(
        source: DragOwnSource,
        path: &str,
        stamp: Option<DocumentStamp>,
    ) -> Result<Self, Errno> {
        let path = IconPath::new(path)?;
        let named = path
            .as_str()
            .strip_prefix('/')
            .and_then(|tail| tail.rsplit('/').next())
            .is_some_and(|leaf| source.names(leaf));
        if !named {
            return Err(Errno::OutOfRange);
        }
        Ok(Self {
            source,
            path,
            stamp,
        })
    }

    /// What its picture is read from.
    #[must_use]
    pub const fn source(&self) -> DragOwnSource {
        self.source
    }

    /// Its absolute path.
    #[must_use]
    pub fn path(&self) -> &str {
        self.path.as_str()
    }

    /// The version its listing named, where it named one.
    #[must_use]
    pub const fn stamp(&self) -> Option<DocumentStamp> {
        self.stamp
    }
}

/// What a drag carries, as the session sees it: the item pressed — its name,
/// how much of the name's ending its source hides, and the filetype its volume
/// records — how many items there are, whether the drag is one file an
/// application may open, and how the first [`DRAG_SHOWN_MAX`] are shown.
///
/// The name, less its hidden ending, is the label the drag shows; the whole
/// name, and the filetype where the name says nothing, are what an application
/// slot's declared types are matched against. Only an openable drag is offered
/// to a slot.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct DragItems {
    first: DocumentName,
    hidden: u8,
    filetype: Option<Filetype>,
    count: u32,
    openable: bool,
    pictures: [Option<DragPicture>; DRAG_SHOWN_MAX],
}

impl DragItems {
    /// `count` items led by `first`, `openable` when the drag is exactly one
    /// file an application may open, shown as `pictures`: the lead's first,
    /// then the next items' — one for each item, up to [`DRAG_SHOWN_MAX`].
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for an unnamed first item, no items, an openable
    /// drag of more than one, or other than a picture for each item shown.
    pub fn new(
        first: DocumentName,
        count: u32,
        openable: bool,
        pictures: impl IntoIterator<Item = DragPicture>,
    ) -> Result<Self, Errno> {
        let shown =
            usize::try_from(count).map_or(DRAG_SHOWN_MAX, |count| count.min(DRAG_SHOWN_MAX));
        let mut held = [None; DRAG_SHOWN_MAX];
        let mut given = 0;
        for picture in pictures {
            *held.get_mut(given).ok_or(Errno::OutOfRange)? = Some(picture);
            given += 1;
        }
        if first.as_str().is_empty() || count == 0 || (openable && count != 1) || given != shown {
            return Err(Errno::OutOfRange);
        }
        Ok(Self {
            first,
            hidden: 0,
            filetype: None,
            count,
            openable,
            pictures: held,
        })
    }

    /// These items, the first recorded by its volume as of `filetype`.
    #[must_use]
    pub const fn with_filetype(self, filetype: Option<Filetype>) -> Self {
        Self { filetype, ..self }
    }

    /// These items, the first shown less the last `hidden` bytes of its name,
    /// as its source shows it.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for an ending that is not one: all of the name,
    /// or one splitting a character.
    pub fn with_hidden_ending(self, hidden: usize) -> Result<Self, Errno> {
        let name = self.first.as_str();
        let kept = name.len().checked_sub(hidden).ok_or(Errno::OutOfRange)?;
        if kept == 0 || !name.is_char_boundary(kept) {
            return Err(Errno::OutOfRange);
        }
        let hidden = u8::try_from(hidden).map_err(|_| Errno::OutOfRange)?;
        Ok(Self { hidden, ..self })
    }

    /// The first item's name.
    #[must_use]
    pub const fn first(&self) -> &DocumentName {
        &self.first
    }

    /// The first item's name as its source shows it: less the ending it
    /// hides.
    #[must_use]
    pub fn shown_name(&self) -> &str {
        let name = self.first.as_str();
        name.get(..name.len() - usize::from(self.hidden))
            .unwrap_or(name)
    }

    /// How many bytes of the first item's name its source hides.
    #[must_use]
    pub const fn hidden_ending(&self) -> usize {
        self.hidden as usize
    }

    /// How each item shown is shown, the lead's first.
    pub fn pictures(&self) -> impl Iterator<Item = &DragPicture> {
        self.pictures.iter().flatten()
    }

    /// The filetype the first item's volume records for it.
    #[must_use]
    pub const fn filetype(&self) -> Option<Filetype> {
        self.filetype
    }

    /// How many items are dragged.
    #[must_use]
    pub const fn count(&self) -> u32 {
        self.count
    }

    /// Whether the drag is one file an application may open.
    #[must_use]
    pub const fn openable(&self) -> bool {
        self.openable
    }
}

/// What dropping a drag's items does.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum DropOperation {
    /// Copy them, leaving the originals.
    Copy,
    /// Move them.
    Move,
    /// Make a shortcut to each where it lands: what a volume dragged from the
    /// storage catalog makes, since a volume is never copied or moved.
    Link,
}

impl DropOperation {
    /// The operation's wire value; `0` is a refusal.
    const fn to_wire(self) -> u8 {
        match self {
            Self::Copy => 1,
            Self::Move => 2,
            Self::Link => 3,
        }
    }

    /// The operation a wire value names.
    fn from_wire(value: u8) -> Result<Self, Errno> {
        match value {
            1 => Ok(Self::Copy),
            2 => Ok(Self::Move),
            3 => Ok(Self::Link),
            _ => Err(Errno::OutOfRange),
        }
    }

    /// A verdict's wire value: a refusal, or an operation.
    fn verdict_from_wire(value: u8) -> Result<Option<Self>, Errno> {
        match value {
            0 => Ok(None),
            other => Self::from_wire(other).map(Some),
        }
    }
}

/// Where icons carried off the desktop were dropped on a window, and what the
/// pointer showed the drop doing there, as the window's application answered
/// ([`WindowEvent::ItemsOfferEnded`]).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct OfferDrop {
    /// Window-local x.
    pub x: u32,
    /// Window-local y.
    pub y: u32,
    /// What the drop does.
    pub operation: DropOperation,
}

/// Where a carried drag is, as [`WindowEvent::DragOver`] reports it to the
/// application that began it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DragAt {
    /// Over the event's window, one of the application's own, at this
    /// window-local point.
    Window {
        /// Window-local x.
        x: u32,
        /// Window-local y.
        y: u32,
    },
    /// Over the desktop, whose folder there [`WindowRequest::QueryDragSpot`]
    /// yields.
    Desktop,
    /// Over nothing the application can drop on.
    Nowhere,
}

/// Where the pointer is while the user moves a tool window, as
/// [`WindowEvent::ToolMoved`] tells its owner: over the client area of the
/// window the tool window belongs to, or not. Nothing about the screen.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ToolOver {
    /// Over the parent window's client area, with nothing else drawn above it
    /// there, at this client-local point.
    Parent {
        /// Client-local x.
        x: u32,
        /// Client-local y.
        y: u32,
    },
    /// Anywhere else.
    Elsewhere,
}

/// Where a carried drag was dropped, as [`WindowEvent::DragEnded`] reports
/// it to the application that began it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DropSite {
    /// On nothing that takes it.
    Nothing,
    /// On an application, which [`WindowRequest::TakeDropTarget`] names.
    Application,
    /// On a window of another application that answered it places the one
    /// file there: the dragging application hands the file over read-only
    /// with [`WindowRequest::PlaceDropped`].
    Placed,
    /// On one of the application's own windows, at a window-local point,
    /// with the operation the pointer showed.
    Window {
        /// The window dropped on.
        window_id: u64,
        /// Window-local x.
        x: u32,
        /// Window-local y.
        y: u32,
        /// What the drop does.
        operation: DropOperation,
    },
    /// On the desktop folder [`WindowRequest::QueryDragSpot`] yields for
    /// `serial`, with the operation the pointer showed. The application
    /// steps the drop as it carries it out ([`WindowRequest::DropLanding`]).
    Desktop {
        /// The report that named the folder.
        serial: u32,
        /// What the drop does.
        operation: DropOperation,
    },
}

/// The most drops onto the desktop one window's drags may be landing at once
/// ([`WindowRequest::DropLanding`]).
///
/// A containment bound, not a capacity: each is a drop its source is still
/// writing, and a fifth ends the oldest, whose later items then take free
/// cells as any other arrival does.
pub const DROP_LANDINGS_MAX: usize = 4;

/// The name a drop's item lands under: one file name, never empty and at
/// most [`crate::FS_NAME_MAX`] bytes.
pub type LandingName = BoundedText<1, { crate::FS_NAME_MAX }>;

/// One step of a drop onto the desktop, as its source carries it out
/// ([`WindowRequest::DropLanding`]).
// A transient request, encoded and dropped, never stored in bulk: boxing the
// name would put an allocation into an ABI decode type and drop `Copy`.
#[allow(clippy::large_enum_variant)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum LandingStep {
    /// Item `item`, numbered in drag order from the lead's 0, is about to be
    /// written under `name` in the folder it was dropped on: sent before its
    /// first write.
    Making {
        /// The item, below the count the drag began with.
        item: u32,
        /// The name it lands under.
        name: LandingName,
    },
    /// The item the last `Making` named is done with, as `outcome` says.
    Made {
        /// The item, the last `Making`'s.
        item: u32,
        /// What became of it.
        outcome: LandingOutcome,
    },
    /// The drop is over: nothing more of it lands.
    Ended,
}

/// What became of one item of a drop onto the desktop.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum LandingOutcome {
    /// It was made under the name its `Making` gave.
    Created,
    /// It replaced what had that name.
    Replaced,
    /// It was a folder, merged into the folder of that name.
    Merged,
    /// What had that name was kept, and the item was not written.
    Skipped,
    /// It could not be written.
    Failed,
}

impl LandingOutcome {
    const fn to_wire(self) -> u8 {
        match self {
            Self::Created => 0,
            Self::Replaced => 1,
            Self::Merged => 2,
            Self::Skipped => 3,
            Self::Failed => 4,
        }
    }

    const fn from_wire(raw: u8) -> Result<Self, Errno> {
        Ok(match raw {
            0 => Self::Created,
            1 => Self::Replaced,
            2 => Self::Merged,
            3 => Self::Skipped,
            4 => Self::Failed,
            _ => return Err(Errno::OutOfRange),
        })
    }
}

/// Longest reply answering a path — [`WindowRequest::QueryDragSpot`]'s and
/// [`WindowRequest::TakePickedPath`]'s: the status word, the path's length,
/// and the widest path.
pub const WINDOW_PATH_REPLY_MAX: usize = PATH_REPLY_TEXT_OFFSET + crate::FS_PATH_MAX;
/// Byte offset of a path reply's path length.
const PATH_REPLY_LEN_OFFSET: usize = 4;
/// Byte offset of its path.
const PATH_REPLY_TEXT_OFFSET: usize = PATH_REPLY_LEN_OFFSET + 2;

/// Encode a path reply into `out`, answering the number of bytes written. A
/// path past [`crate::FS_PATH_MAX`] is refused as
/// [`Errno::LengthOutOfRange`] rather than cut.
#[must_use]
pub fn encode_path_reply(
    out: &mut [u8; WINDOW_PATH_REPLY_MAX],
    result: Result<&str, Errno>,
) -> usize {
    *out = [0u8; WINDOW_PATH_REPLY_MAX];
    match result.and_then(|path| put_reply_path(out, PATH_REPLY_LEN_OFFSET, path)) {
        Ok(len) => len,
        Err(err) => refused_reply(out, err),
    }
}

/// Decode a path reply.
///
/// # Errors
///
/// * The refusal the session stated, for a status-frame reply.
/// * [`Errno::BufferTooSmall`] for a frame shorter than its own header.
/// * [`Errno::LengthOutOfRange`] for a frame whose length is not the one it
///   states, or a path past the bound.
/// * [`Errno::OutOfRange`] for a path that is empty or not text.
pub fn decode_path_reply(bytes: &[u8]) -> Result<&str, Errno> {
    read_reply_path(bytes, PATH_REPLY_LEN_OFFSET)
}

/// Longest reply to a [`WindowRequest::OfferedFile`]: the status word, the
/// media type's length, and the longest media type,
/// [`MIME_TYPE_MAX`](crate::MIME_TYPE_MAX).
pub const WINDOW_OFFERED_FILE_REPLY_MAX: usize =
    OFFERED_FILE_REPLY_TEXT_OFFSET + crate::MIME_TYPE_MAX;
/// Byte offset of an offered file reply's length.
const OFFERED_FILE_REPLY_LEN_OFFSET: usize = 4;
/// Byte offset of its media type.
const OFFERED_FILE_REPLY_TEXT_OFFSET: usize = OFFERED_FILE_REPLY_LEN_OFFSET + 1;

/// Whether `text` is a media type a reply may carry: printable ASCII with no
/// space, within the bound, never empty.
fn media_type_text(text: &[u8]) -> bool {
    !text.is_empty() && text.len() <= crate::MIME_TYPE_MAX && text.iter().all(u8::is_ascii_graphic)
}

/// Encode a [`WindowRequest::OfferedFile`] outcome into `out`, answering the
/// number of bytes written; a media type out of form is refused as
/// [`Errno::OutOfRange`] rather than sent.
#[must_use]
pub fn encode_offered_file_reply(
    out: &mut [u8; WINDOW_OFFERED_FILE_REPLY_MAX],
    result: Result<&str, Errno>,
) -> usize {
    *out = [0u8; WINDOW_OFFERED_FILE_REPLY_MAX];
    let media = match result {
        Ok(media) if media_type_text(media.as_bytes()) => media.as_bytes(),
        Ok(_) => return refused_reply(out, Errno::OutOfRange),
        Err(err) => return refused_reply(out, err),
    };
    // Bounded by the check above.
    #[allow(clippy::cast_possible_truncation)]
    let len = media.len() as u8;
    out[OFFERED_FILE_REPLY_LEN_OFFSET] = len;
    out[OFFERED_FILE_REPLY_TEXT_OFFSET..][..media.len()].copy_from_slice(media);
    OFFERED_FILE_REPLY_TEXT_OFFSET + media.len()
}

/// Decode a [`WindowRequest::OfferedFile`] reply: the offered file's media
/// type.
///
/// # Errors
///
/// * The refusal the session stated, for a status-frame reply.
/// * [`Errno::BufferTooSmall`] for a frame shorter than its own header.
/// * [`Errno::LengthOutOfRange`] for a frame whose length is not the one it
///   states.
/// * [`Errno::OutOfRange`] for a media type out of form.
pub fn decode_offered_file_reply(bytes: &[u8]) -> Result<&str, Errno> {
    if bytes.len() >= 4 {
        crate::reply::decode_status_reply(&bytes[..4])?;
    }
    if bytes.len() < OFFERED_FILE_REPLY_TEXT_OFFSET {
        return Err(Errno::BufferTooSmall);
    }
    let text = &bytes[OFFERED_FILE_REPLY_TEXT_OFFSET..];
    if text.len() != usize::from(bytes[OFFERED_FILE_REPLY_LEN_OFFSET]) {
        return Err(Errno::LengthOutOfRange);
    }
    if !media_type_text(text) {
        return Err(Errno::OutOfRange);
    }
    core::str::from_utf8(text).map_err(|_| Errno::OutOfRange)
}

/// One item of a drag of icons off the desktop, as the window it was offered
/// to reads it ([`WindowRequest::OfferedItems`]).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct OfferedItem<'a> {
    /// Its absolute path.
    pub path: &'a str,
    /// The node the desktop's listing showed there, or
    /// [`FileId::NONE`](crate::fs::FileId::NONE): a drop finding another
    /// there acts on nothing.
    pub id: crate::fs::FileId,
}

/// Longest reply to a [`WindowRequest::OfferedItems`]: the status word, how
/// many items the drag carries, how many the page holds, and room for at
/// least the widest item.
pub const WINDOW_OFFERED_ITEMS_REPLY_MAX: usize =
    OFFERED_ITEMS_RECORDS_OFFSET + OFFERED_ITEM_HEAD_LEN + crate::FS_PATH_MAX;
/// Byte offset of an offered items page's count of what the drag carries.
const OFFERED_ITEMS_TOTAL_OFFSET: usize = 4;
/// Byte offset of its count of what the page holds.
const OFFERED_ITEMS_COUNT_OFFSET: usize = 8;
/// Byte offset of its first item.
const OFFERED_ITEMS_RECORDS_OFFSET: usize = 10;
/// Encoded size of an item ahead of its path: its node and the path's length.
const OFFERED_ITEM_HEAD_LEN: usize = crate::fs::FileId::WIRE_LEN + 2;

/// Encode a [`WindowRequest::OfferedItems`] outcome into `out`: how many
/// items the drag carries, then as many of `items` as fit, answering the
/// number of bytes written. An item with an empty path or one past
/// [`crate::FS_PATH_MAX`] refuses the page as [`Errno::LengthOutOfRange`]
/// rather than cutting it.
#[must_use]
pub fn encode_offered_items_reply<'i>(
    out: &mut [u8; WINDOW_OFFERED_ITEMS_REPLY_MAX],
    result: Result<(u32, impl IntoIterator<Item = OfferedItem<'i>>), Errno>,
) -> usize {
    *out = [0u8; WINDOW_OFFERED_ITEMS_REPLY_MAX];
    let written = result.and_then(|(total, items)| {
        let mut at = OFFERED_ITEMS_RECORDS_OFFSET;
        let mut count: u16 = 0;
        for item in items {
            if item.path.is_empty() {
                return Err(Errno::LengthOutOfRange);
            }
            let end = at + OFFERED_ITEM_HEAD_LEN + item.path.len();
            if end > WINDOW_OFFERED_ITEMS_REPLY_MAX && count > 0 {
                break;
            }
            out[at..at + crate::fs::FileId::WIRE_LEN].copy_from_slice(&item.id.to_le_bytes());
            at = put_reply_path(out, at + crate::fs::FileId::WIRE_LEN, item.path)?;
            count = count.checked_add(1).ok_or(Errno::LengthOutOfRange)?;
        }
        put_u32(out, OFFERED_ITEMS_TOTAL_OFFSET, total);
        put_u16(out, OFFERED_ITEMS_COUNT_OFFSET, count);
        Ok(at)
    });
    match written {
        Ok(len) => len,
        Err(err) => refused_reply(out, err),
    }
}

/// A page of a [`WindowRequest::OfferedItems`] reply, every item in it
/// checked.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct OfferedItems<'a> {
    total: u32,
    count: u16,
    records: &'a [u8],
}

impl<'a> OfferedItems<'a> {
    /// How many items the drag carries.
    #[must_use]
    pub const fn total(&self) -> u32 {
        self.total
    }

    /// How many items the page holds.
    #[must_use]
    pub const fn len(&self) -> u16 {
        self.count
    }

    /// Whether the page holds none.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// The items the page holds, in order.
    pub fn iter(&self) -> impl Iterator<Item = OfferedItem<'a>> {
        let mut rest = self.records;
        (0..self.count).map_while(move |_| {
            let (item, next) = read_offered_item(rest).ok()?;
            rest = next;
            Some(item)
        })
    }
}

/// Decode a [`WindowRequest::OfferedItems`] reply.
///
/// # Errors
///
/// * The refusal the session stated, for a status-frame reply.
/// * [`Errno::BufferTooSmall`] for a frame shorter than its own header, or
///   than the items it says it holds.
/// * [`Errno::LengthOutOfRange`] for a frame longer than the items it holds
///   or than a page may be, or an item's path past the bound.
/// * [`Errno::OutOfRange`] for a page holding more items than the drag
///   carries, or a path that is empty or not text.
pub fn decode_offered_items_reply(bytes: &[u8]) -> Result<OfferedItems<'_>, Errno> {
    if bytes.len() >= 4 {
        crate::reply::decode_status_reply(&bytes[..4])?;
    }
    if bytes.len() < OFFERED_ITEMS_RECORDS_OFFSET {
        return Err(Errno::BufferTooSmall);
    }
    if bytes.len() > WINDOW_OFFERED_ITEMS_REPLY_MAX {
        return Err(Errno::LengthOutOfRange);
    }
    let total = read_u32(bytes, OFFERED_ITEMS_TOTAL_OFFSET);
    let count = read_u16(bytes, OFFERED_ITEMS_COUNT_OFFSET);
    if u32::from(count) > total {
        return Err(Errno::OutOfRange);
    }
    let records = &bytes[OFFERED_ITEMS_RECORDS_OFFSET..];
    let mut rest = records;
    for _ in 0..count {
        rest = read_offered_item(rest)?.1;
    }
    if !rest.is_empty() {
        return Err(Errno::LengthOutOfRange);
    }
    Ok(OfferedItems {
        total,
        count,
        records,
    })
}

/// The item `bytes` begins with, and the bytes after it.
fn read_offered_item(bytes: &[u8]) -> Result<(OfferedItem<'_>, &[u8]), Errno> {
    if bytes.len() < OFFERED_ITEM_HEAD_LEN {
        return Err(Errno::BufferTooSmall);
    }
    let id = crate::fs::FileId::from_bytes(bytes)?;
    let len = usize::from(read_u16(bytes, crate::fs::FileId::WIRE_LEN));
    if len > crate::FS_PATH_MAX {
        return Err(Errno::LengthOutOfRange);
    }
    let (text, rest) = bytes[OFFERED_ITEM_HEAD_LEN..]
        .split_at_checked(len)
        .ok_or(Errno::BufferTooSmall)?;
    let path = core::str::from_utf8(text).map_err(|_| Errno::OutOfRange)?;
    if path.is_empty() {
        return Err(Errno::OutOfRange);
    }
    Ok((OfferedItem { path, id }, rest))
}

/// Write the status frame stating `err` into `out`, answering its length.
fn refused_reply(out: &mut [u8], err: Errno) -> usize {
    out[..4].copy_from_slice(&crate::reply::encode_status_reply(Err(err)));
    4
}

/// Write `path` into the reply `out` — its length at `len_offset`, then its
/// bytes — answering the reply's length.
///
/// # Errors
///
/// [`Errno::LengthOutOfRange`] for a path past [`crate::FS_PATH_MAX`] or
/// `out`.
fn put_reply_path(out: &mut [u8], len_offset: usize, path: &str) -> Result<usize, Errno> {
    let bytes = path.as_bytes();
    let len = u16::try_from(bytes.len())
        .ok()
        .filter(|_| bytes.len() <= crate::FS_PATH_MAX)
        .ok_or(Errno::LengthOutOfRange)?;
    let start = len_offset + 2;
    out.get_mut(start..start + bytes.len())
        .ok_or(Errno::LengthOutOfRange)?
        .copy_from_slice(bytes);
    put_u16(out, len_offset, len);
    Ok(start + bytes.len())
}

/// The path the reply `bytes` holds, its length at `len_offset`.
///
/// # Errors
///
/// As [`decode_path_reply`].
fn read_reply_path(bytes: &[u8], len_offset: usize) -> Result<&str, Errno> {
    if bytes.len() >= 4 {
        crate::reply::decode_status_reply(&bytes[..4])?;
    }
    let start = len_offset + 2;
    if bytes.len() < start {
        return Err(Errno::BufferTooSmall);
    }
    let len = usize::from(read_u16(bytes, len_offset));
    let text = &bytes[start..];
    if text.len() != len || len > crate::FS_PATH_MAX {
        return Err(Errno::LengthOutOfRange);
    }
    let path = core::str::from_utf8(text).map_err(|_| Errno::OutOfRange)?;
    if path.is_empty() {
        return Err(Errno::OutOfRange);
    }
    Ok(path)
}

/// The application a drag was dropped on: what the dragging application
/// launches, or hands the file to, to open it there.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct DropTarget {
    /// The target bundle's entry binary.
    pub run_path: BundleRunPath,
    /// Whether its signed manifest claims to edit the documents it opens.
    pub writes_documents: bool,
}

/// Longest reply to a [`WindowRequest::TakeDropTarget`]: the status word, the
/// flags, the path's length, and the widest path.
pub const WINDOW_DROP_TARGET_REPLY_MAX: usize =
    DROP_TARGET_REPLY_PATH_OFFSET + HAND_OVER_RUN_PATH_MAX;
/// Byte offset of a drop target reply's flags.
const DROP_TARGET_REPLY_FLAGS_OFFSET: usize = 4;
/// Byte offset of its path's length.
const DROP_TARGET_REPLY_LEN_OFFSET: usize = DROP_TARGET_REPLY_FLAGS_OFFSET + 1;
/// Byte offset of its path.
const DROP_TARGET_REPLY_PATH_OFFSET: usize = DROP_TARGET_REPLY_LEN_OFFSET + 2;
/// Flag: the target edits the documents it opens.
const DROP_TARGET_WRITES: u8 = 1;

/// Encode a [`WindowRequest::TakeDropTarget`] outcome into `out`, answering
/// the number of bytes written.
#[must_use]
pub fn encode_drop_target_reply(
    out: &mut [u8; WINDOW_DROP_TARGET_REPLY_MAX],
    result: Result<&DropTarget, Errno>,
) -> usize {
    *out = [0u8; WINDOW_DROP_TARGET_REPLY_MAX];
    let target = match result {
        Ok(target) => target,
        Err(err) => {
            out[..4].copy_from_slice(&crate::reply::encode_status_reply(Err(err)));
            return 4;
        }
    };
    let path = target.run_path.as_str().as_bytes();
    out[DROP_TARGET_REPLY_FLAGS_OFFSET] = if target.writes_documents {
        DROP_TARGET_WRITES
    } else {
        0
    };
    put_u16(out, DROP_TARGET_REPLY_LEN_OFFSET, target.run_path.len_u16());
    out[DROP_TARGET_REPLY_PATH_OFFSET..DROP_TARGET_REPLY_PATH_OFFSET + path.len()]
        .copy_from_slice(path);
    DROP_TARGET_REPLY_PATH_OFFSET + path.len()
}

/// Decode a [`WindowRequest::TakeDropTarget`] reply.
///
/// # Errors
///
/// * The refusal the session stated, for a status-frame reply.
/// * [`Errno::BufferTooSmall`] for a frame shorter than its own header.
/// * [`Errno::LengthOutOfRange`] for a frame whose length is not the one it
///   states, or a path past the bound.
/// * [`Errno::OutOfRange`] for an unknown flag or a path that is not
///   well-formed text.
pub fn decode_drop_target_reply(bytes: &[u8]) -> Result<DropTarget, Errno> {
    if bytes.len() >= 4 {
        crate::reply::decode_status_reply(&bytes[..4])?;
    }
    if bytes.len() < DROP_TARGET_REPLY_PATH_OFFSET {
        return Err(Errno::BufferTooSmall);
    }
    let flags = bytes[DROP_TARGET_REPLY_FLAGS_OFFSET];
    if flags & !DROP_TARGET_WRITES != 0 {
        return Err(Errno::OutOfRange);
    }
    let len = read_u16(bytes, DROP_TARGET_REPLY_LEN_OFFSET);
    let text = &bytes[DROP_TARGET_REPLY_PATH_OFFSET..];
    if text.len() != usize::from(len) || text.len() > HAND_OVER_RUN_PATH_MAX {
        return Err(Errno::LengthOutOfRange);
    }
    let mut path = [0u8; HAND_OVER_RUN_PATH_MAX];
    path[..text.len()].copy_from_slice(text);
    Ok(DropTarget {
        run_path: BundleRunPath::from_wire(len, &path)?,
        writes_documents: flags & DROP_TARGET_WRITES != 0,
    })
}

/// Longest reply to a [`WindowRequest::TakePickedName`]: the status word, the
/// name's length byte, and the widest name.
pub const WINDOW_PICKED_NAME_REPLY_MAX: usize = PICKED_NAME_REPLY_TEXT_OFFSET + crate::FS_NAME_MAX;
/// Byte offset of the name's length in a [`WindowRequest::TakePickedName`]
/// reply.
const PICKED_NAME_REPLY_LEN_OFFSET: usize = 4;
/// Byte offset of the name.
const PICKED_NAME_REPLY_TEXT_OFFSET: usize = PICKED_NAME_REPLY_LEN_OFFSET + 1;

/// Encode a [`WindowRequest::TakePickedName`] outcome into `out`, answering
/// the number of bytes written: only as long as the name, and a refusal is the
/// shared status frame.
#[must_use]
pub fn encode_picked_name_reply(
    out: &mut [u8; WINDOW_PICKED_NAME_REPLY_MAX],
    result: Result<&DocumentName, Errno>,
) -> usize {
    *out = [0u8; WINDOW_PICKED_NAME_REPLY_MAX];
    let name = match result {
        Ok(name) => name,
        Err(err) => {
            out[..4].copy_from_slice(&crate::reply::encode_status_reply(Err(err)));
            return 4;
        }
    };
    let text = name.as_str().as_bytes();
    out[PICKED_NAME_REPLY_LEN_OFFSET] = name.len_byte();
    out[PICKED_NAME_REPLY_TEXT_OFFSET..PICKED_NAME_REPLY_TEXT_OFFSET + text.len()]
        .copy_from_slice(text);
    PICKED_NAME_REPLY_TEXT_OFFSET + text.len()
}

/// Decode a [`WindowRequest::TakePickedName`] reply.
///
/// # Errors
///
/// * The refusal the session stated, for a status-frame reply.
/// * [`Errno::BufferTooSmall`] for a frame shorter than its own header.
/// * [`Errno::LengthOutOfRange`] for a frame whose length is not the one its
///   length byte states.
/// * [`Errno::OutOfRange`] for a name that is not well-formed text.
pub fn decode_picked_name_reply(bytes: &[u8]) -> Result<DocumentName, Errno> {
    if bytes.len() >= 4 {
        crate::reply::decode_status_reply(&bytes[..4])?;
    }
    if bytes.len() < PICKED_NAME_REPLY_TEXT_OFFSET {
        return Err(Errno::BufferTooSmall);
    }
    let len = bytes[PICKED_NAME_REPLY_LEN_OFFSET];
    let text = &bytes[PICKED_NAME_REPLY_TEXT_OFFSET..];
    if text.len() != usize::from(len) {
        return Err(Errno::LengthOutOfRange);
    }
    let mut name = [0u8; crate::FS_NAME_MAX];
    name.get_mut(..text.len())
        .ok_or(Errno::LengthOutOfRange)?
        .copy_from_slice(text);
    DocumentName::from_wire(len, &name)
}

/// One file a folder pick delegated: what [`WindowRequest::TakePickedFile`]
/// answers.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PickedFile {
    /// The `fd_redeem` handle minted to the requester; never zero.
    pub handle: u64,
    /// The file's own name, for the application to show it by.
    pub name: DocumentName,
}

/// Longest reply to a [`WindowRequest::TakePickedFile`]: the status word, the
/// handle, the name's length byte, and the widest name.
pub const WINDOW_PICKED_FILE_REPLY_MAX: usize = PICKED_FILE_REPLY_TEXT_OFFSET + crate::FS_NAME_MAX;
/// Byte offset of the handle in a [`WindowRequest::TakePickedFile`] reply.
const PICKED_FILE_REPLY_HANDLE_OFFSET: usize = 4;
/// Byte offset of the name's length.
const PICKED_FILE_REPLY_LEN_OFFSET: usize = PICKED_FILE_REPLY_HANDLE_OFFSET + 8;
/// Byte offset of the name.
const PICKED_FILE_REPLY_TEXT_OFFSET: usize = PICKED_FILE_REPLY_LEN_OFFSET + 1;

/// Encode a [`WindowRequest::TakePickedFile`] outcome into `out`, answering
/// the number of bytes written: only as long as the name, and a refusal is
/// the shared status frame.
#[must_use]
pub fn encode_picked_file_reply(
    out: &mut [u8; WINDOW_PICKED_FILE_REPLY_MAX],
    result: Result<&PickedFile, Errno>,
) -> usize {
    *out = [0u8; WINDOW_PICKED_FILE_REPLY_MAX];
    let file = match result {
        Ok(file) => file,
        Err(err) => {
            out[..4].copy_from_slice(&crate::reply::encode_status_reply(Err(err)));
            return 4;
        }
    };
    let text = file.name.as_str().as_bytes();
    put_u64(out, PICKED_FILE_REPLY_HANDLE_OFFSET, file.handle);
    out[PICKED_FILE_REPLY_LEN_OFFSET] = file.name.len_byte();
    out[PICKED_FILE_REPLY_TEXT_OFFSET..PICKED_FILE_REPLY_TEXT_OFFSET + text.len()]
        .copy_from_slice(text);
    PICKED_FILE_REPLY_TEXT_OFFSET + text.len()
}

/// Decode a [`WindowRequest::TakePickedFile`] reply.
///
/// # Errors
///
/// * The refusal the session stated, for a status-frame reply.
/// * [`Errno::BufferTooSmall`] for a frame shorter than its own header.
/// * [`Errno::OutOfRange`] for the reserved handle zero, or a name that is
///   not well-formed text.
/// * [`Errno::LengthOutOfRange`] for a frame whose length is not the one its
///   length byte states.
pub fn decode_picked_file_reply(bytes: &[u8]) -> Result<PickedFile, Errno> {
    if bytes.len() >= 4 {
        crate::reply::decode_status_reply(&bytes[..4])?;
    }
    if bytes.len() < PICKED_FILE_REPLY_TEXT_OFFSET {
        return Err(Errno::BufferTooSmall);
    }
    let handle = read_u64(bytes, PICKED_FILE_REPLY_HANDLE_OFFSET);
    if handle == 0 {
        return Err(Errno::OutOfRange);
    }
    let len = bytes[PICKED_FILE_REPLY_LEN_OFFSET];
    let text = &bytes[PICKED_FILE_REPLY_TEXT_OFFSET..];
    if text.len() != usize::from(len) {
        return Err(Errno::LengthOutOfRange);
    }
    let mut name = [0u8; crate::FS_NAME_MAX];
    name.get_mut(..text.len())
        .ok_or(Errno::LengthOutOfRange)?
        .copy_from_slice(text);
    Ok(PickedFile {
        handle,
        name: DocumentName::from_wire(len, &name)?,
    })
}

/// Byte offset of the entry kind in a [`WindowRequest::TakeOpenTarget`]
/// reply.
const OPEN_TARGET_REPLY_KIND_OFFSET: usize = 4;
/// Byte offset of the text length.
const OPEN_TARGET_REPLY_LEN_OFFSET: usize = OPEN_TARGET_REPLY_KIND_OFFSET + 2;
/// Byte offset of the grant handle.
const OPEN_TARGET_REPLY_GRANT_OFFSET: usize = OPEN_TARGET_REPLY_LEN_OFFSET + 2;
/// Byte offset of a placed file's window.
const OPEN_TARGET_REPLY_WINDOW_OFFSET: usize = OPEN_TARGET_REPLY_GRANT_OFFSET + 8;
/// Byte offset of its window-local x, then y.
const OPEN_TARGET_REPLY_X_OFFSET: usize = OPEN_TARGET_REPLY_WINDOW_OFFSET + 8;
/// Byte offset of the path or name bytes.
const OPEN_TARGET_REPLY_TEXT_OFFSET: usize = OPEN_TARGET_REPLY_X_OFFSET + 8;
/// An application's fields share the placed file's bytes, which no other
/// kind uses: its registry key, its flags, then its choices.
const OPEN_TARGET_REPLY_KEY_OFFSET: usize = OPEN_TARGET_REPLY_WINDOW_OFFSET;
const OPEN_TARGET_REPLY_FLAGS_OFFSET: usize = OPEN_TARGET_REPLY_KEY_OFFSET + 4;
const OPEN_TARGET_REPLY_CHOICES_OFFSET: usize = OPEN_TARGET_REPLY_FLAGS_OFFSET + 1;
const OPEN_TARGET_REPLY_CHOICES_END: usize =
    OPEN_TARGET_REPLY_CHOICES_OFFSET + RiscOsChoices::WIRE_LEN;
/// [`OPEN_TARGET_REPLY_FLAGS_OFFSET`] bit: the folder may be written beneath.
const OPEN_TARGET_WRITABLE: u8 = 1;
/// [`OPEN_TARGET_REPLY_FLAGS_OFFSET`] bit: the application is to be run.
const OPEN_TARGET_RUN: u8 = 2;
/// [`OPEN_TARGET_REPLY_FLAGS_OFFSET`] bit: the application claims the
/// launch's document. Never beside [`OPEN_TARGET_RUN`].
const OPEN_TARGET_CLAIMANT: u8 = 4;

/// Wire kind of a drained queue.
const OPEN_TARGET_KIND_EMPTY: u16 = 0;
/// Wire kind of an [`OpenTarget::Path`].
const OPEN_TARGET_KIND_PATH: u16 = 1;
/// Wire kind of an [`OpenTarget::Document`].
const OPEN_TARGET_KIND_DOCUMENT: u16 = 2;
/// Wire kind of an [`OpenTarget::Pane`].
const OPEN_TARGET_KIND_PANE: u16 = 3;
/// Wire kind of an [`OpenTarget::Document`] open read-write.
const OPEN_TARGET_KIND_WRITABLE_DOCUMENT: u16 = 4;
/// Wire kind of an [`OpenTarget::Image`].
const OPEN_TARGET_KIND_IMAGE: u16 = 5;
/// Wire kind of an [`OpenTarget::Placed`].
const OPEN_TARGET_KIND_PLACED: u16 = 6;
/// Wire kind of an [`OpenTarget::Application`].
const OPEN_TARGET_KIND_APPLICATION: u16 = 7;

/// Encode a [`WindowRequest::TakeOpenTarget`] outcome into `out`, answering
/// the number of bytes written.
///
/// `Ok(None)` is the drained queue: the empty kind and no text, which is the
/// honest "nothing waiting" rather than an error. A refusal is the shared
/// status frame, so a client issues one receive whatever the answer.
#[must_use]
pub fn encode_open_target_reply(
    out: &mut [u8; WINDOW_OPEN_TARGET_REPLY_MAX],
    result: Result<Option<OpenTarget<'_>>, Errno>,
) -> usize {
    *out = [0u8; WINDOW_OPEN_TARGET_REPLY_MAX];
    let refuse = |out: &mut [u8; WINDOW_OPEN_TARGET_REPLY_MAX], err: Errno| {
        out[..4].copy_from_slice(&crate::reply::encode_status_reply(Err(err)));
        4
    };
    let mut placed = None;
    let mut application = None;
    let (kind, text, grant) = match result {
        Err(err) => return refuse(out, err),
        Ok(None) => (OPEN_TARGET_KIND_EMPTY, &[][..], 0),
        Ok(Some(OpenTarget::Application {
            name,
            grant,
            writable,
            role,
            key,
            choices,
        })) => {
            if name.is_empty() {
                return refuse(out, Errno::OutOfRange);
            }
            let role = match role {
                RiscOsRole::Resource => 0,
                RiscOsRole::Claimant => OPEN_TARGET_CLAIMANT,
                RiscOsRole::Run => OPEN_TARGET_RUN,
            };
            let flags = if writable { OPEN_TARGET_WRITABLE } else { 0 } | role;
            application = Some((key.map_or(0, core::num::NonZeroU32::get), flags, choices));
            (OPEN_TARGET_KIND_APPLICATION, name, grant)
        }
        Ok(Some(OpenTarget::Path(path))) => (OPEN_TARGET_KIND_PATH, path, 0),
        Ok(Some(OpenTarget::Image(path))) => (OPEN_TARGET_KIND_IMAGE, path, 0),
        Ok(Some(OpenTarget::Document {
            name,
            grant,
            writable,
        })) => {
            let kind = if writable {
                OPEN_TARGET_KIND_WRITABLE_DOCUMENT
            } else {
                OPEN_TARGET_KIND_DOCUMENT
            };
            (kind, name, grant)
        }
        Ok(Some(OpenTarget::Pane(pane))) => (OPEN_TARGET_KIND_PANE, pane, 0),
        Ok(Some(OpenTarget::Placed {
            window_id,
            x,
            y,
            name,
            grant,
        })) => {
            if window_id == 0 {
                return refuse(out, Errno::OutOfRange);
            }
            placed = Some((window_id, x, y));
            (OPEN_TARGET_KIND_PLACED, name, grant)
        }
    };
    let document = matches!(
        kind,
        OPEN_TARGET_KIND_DOCUMENT
            | OPEN_TARGET_KIND_WRITABLE_DOCUMENT
            | OPEN_TARGET_KIND_PLACED
            | OPEN_TARGET_KIND_APPLICATION
    );
    let bound = match kind {
        _ if document => crate::FS_NAME_MAX,
        OPEN_TARGET_KIND_PANE => WINDOW_PANE_NAME_MAX,
        _ => crate::FS_PATH_MAX,
    };
    if text.len() > bound || u16::try_from(text.len()).is_err() {
        return refuse(out, Errno::LengthOutOfRange);
    }
    // An empty path or pane name is not a target and a zero handle names no
    // delegation; any of them would be an answer the puller could not act on.
    if (!document && kind != OPEN_TARGET_KIND_EMPTY && text.is_empty()) || (document && grant == 0)
    {
        return refuse(out, Errno::OutOfRange);
    }
    put_u16(out, OPEN_TARGET_REPLY_KIND_OFFSET, kind);
    #[allow(clippy::cast_possible_truncation)] // Bounded above by FS_PATH_MAX.
    put_u16(out, OPEN_TARGET_REPLY_LEN_OFFSET, text.len() as u16);
    put_u64(out, OPEN_TARGET_REPLY_GRANT_OFFSET, grant);
    if let Some((window_id, x, y)) = placed {
        put_u64(out, OPEN_TARGET_REPLY_WINDOW_OFFSET, window_id);
        put_u32(out, OPEN_TARGET_REPLY_X_OFFSET, x);
        put_u32(out, OPEN_TARGET_REPLY_X_OFFSET + 4, y);
    }
    if let Some((key, flags, choices)) = application {
        put_u32(out, OPEN_TARGET_REPLY_KEY_OFFSET, key);
        out[OPEN_TARGET_REPLY_FLAGS_OFFSET] = flags;
        out[OPEN_TARGET_REPLY_CHOICES_OFFSET..OPEN_TARGET_REPLY_CHOICES_END]
            .copy_from_slice(&choices.to_wire());
    }
    out[OPEN_TARGET_REPLY_TEXT_OFFSET..OPEN_TARGET_REPLY_TEXT_OFFSET + text.len()]
        .copy_from_slice(text);
    OPEN_TARGET_REPLY_TEXT_OFFSET + text.len()
}

/// Decode a [`WindowRequest::TakeOpenTarget`] reply.
///
/// `Ok(None)` is the drained queue. The length is checked against the frame
/// it arrived in, so a reply claiming more text than it carries is refused
/// rather than read past.
///
/// # Errors
///
/// * The refusal the session stated, for a status-frame reply.
/// * [`Errno::BufferTooSmall`] for a frame too short to hold its own header.
/// * [`Errno::OutOfRange`] for an unknown kind, an empty path, or a document
///   naming no delegation.
/// * [`Errno::LengthOutOfRange`] for a length past the frame or past the
///   bound its kind carries.
pub fn decode_open_target_reply(bytes: &[u8]) -> Result<Option<OpenTarget<'_>>, Errno> {
    if bytes.len() >= 4 {
        crate::reply::decode_status_reply(&bytes[..4])?;
    }
    if bytes.len() < OPEN_TARGET_REPLY_TEXT_OFFSET {
        return Err(Errno::BufferTooSmall);
    }
    let kind = read_u16(bytes, OPEN_TARGET_REPLY_KIND_OFFSET);
    let len = usize::from(read_u16(bytes, OPEN_TARGET_REPLY_LEN_OFFSET));
    let grant = read_u64(bytes, OPEN_TARGET_REPLY_GRANT_OFFSET);
    let bound = match kind {
        OPEN_TARGET_KIND_EMPTY => 0,
        OPEN_TARGET_KIND_PATH | OPEN_TARGET_KIND_IMAGE => crate::FS_PATH_MAX,
        OPEN_TARGET_KIND_DOCUMENT
        | OPEN_TARGET_KIND_WRITABLE_DOCUMENT
        | OPEN_TARGET_KIND_PLACED
        | OPEN_TARGET_KIND_APPLICATION => crate::FS_NAME_MAX,
        OPEN_TARGET_KIND_PANE => WINDOW_PANE_NAME_MAX,
        _ => return Err(Errno::OutOfRange),
    };
    if len > bound || OPEN_TARGET_REPLY_TEXT_OFFSET + len > bytes.len() {
        return Err(Errno::LengthOutOfRange);
    }
    let text = &bytes[OPEN_TARGET_REPLY_TEXT_OFFSET..OPEN_TARGET_REPLY_TEXT_OFFSET + len];
    if kind == OPEN_TARGET_KIND_APPLICATION {
        return decode_open_application(bytes, text, grant).map(Some);
    }
    let window_id = read_u64(bytes, OPEN_TARGET_REPLY_WINDOW_OFFSET);
    let (x, y) = (
        read_u32(bytes, OPEN_TARGET_REPLY_X_OFFSET),
        read_u32(bytes, OPEN_TARGET_REPLY_X_OFFSET + 4),
    );
    if kind == OPEN_TARGET_KIND_PLACED {
        return if grant != 0 && window_id != 0 {
            Ok(Some(OpenTarget::Placed {
                window_id,
                x,
                y,
                name: text,
                grant,
            }))
        } else {
            Err(Errno::OutOfRange)
        };
    }
    // Only a placed file says where it was dropped.
    if window_id != 0 || x != 0 || y != 0 {
        return Err(Errno::OutOfRange);
    }
    match kind {
        OPEN_TARGET_KIND_EMPTY if grant == 0 => Ok(None),
        OPEN_TARGET_KIND_PATH if grant == 0 && len != 0 => Ok(Some(OpenTarget::Path(text))),
        OPEN_TARGET_KIND_IMAGE if grant == 0 && len != 0 => Ok(Some(OpenTarget::Image(text))),
        OPEN_TARGET_KIND_DOCUMENT | OPEN_TARGET_KIND_WRITABLE_DOCUMENT if grant != 0 => {
            Ok(Some(OpenTarget::Document {
                name: text,
                grant,
                writable: kind == OPEN_TARGET_KIND_WRITABLE_DOCUMENT,
            }))
        }
        OPEN_TARGET_KIND_PANE if grant == 0 && len != 0 => Ok(Some(OpenTarget::Pane(text))),
        _ => Err(Errno::OutOfRange),
    }
}

/// An [`OpenTarget::Application`] named `name` and delegated as `grant`,
/// its own fields read from `bytes`, the rest of the kind's bytes zero.
fn decode_open_application<'a>(
    bytes: &[u8],
    name: &'a [u8],
    grant: u64,
) -> Result<OpenTarget<'a>, Errno> {
    let flags = bytes[OPEN_TARGET_REPLY_FLAGS_OFFSET];
    let unused = &bytes[OPEN_TARGET_REPLY_CHOICES_END..OPEN_TARGET_REPLY_TEXT_OFFSET];
    let role = match flags & (OPEN_TARGET_RUN | OPEN_TARGET_CLAIMANT) {
        0 => RiscOsRole::Resource,
        OPEN_TARGET_CLAIMANT => RiscOsRole::Claimant,
        OPEN_TARGET_RUN => RiscOsRole::Run,
        _ => return Err(Errno::OutOfRange),
    };
    if grant == 0
        || name.is_empty()
        || flags & !(OPEN_TARGET_WRITABLE | OPEN_TARGET_RUN | OPEN_TARGET_CLAIMANT) != 0
        || unused.iter().any(|&byte| byte != 0)
    {
        return Err(Errno::OutOfRange);
    }
    let mut choices = [0; RiscOsChoices::WIRE_LEN];
    choices
        .copy_from_slice(&bytes[OPEN_TARGET_REPLY_CHOICES_OFFSET..OPEN_TARGET_REPLY_CHOICES_END]);
    Ok(OpenTarget::Application {
        name,
        grant,
        writable: flags & OPEN_TARGET_WRITABLE != 0,
        role,
        key: core::num::NonZeroU32::new(read_u32(bytes, OPEN_TARGET_REPLY_KEY_OFFSET)),
        choices: RiscOsChoices::from_wire(choices)?,
    })
}

/// What a [`WindowRequest::RenderPreview`] asks the session to render: a
/// picture the session already holds a catalogue of, named by its place there
/// rather than by a path.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, PartialOrd, Ord)]
pub enum PreviewSubject {
    /// A shipped wallpaper, by its position in the catalog the session answers
    /// [`WindowRequest::QueryWallpapers`] with.
    Wallpaper(u16),
    /// A screensaver's preview picture, by its position in the catalogue the
    /// session answers [`WindowRequest::QueryScreensaver`] with.
    Screensaver(u16),
}

/// Wire kind of [`PreviewSubject::Wallpaper`]. Zero names no subject, so an
/// all-zero block is refused.
const SUBJECT_WALLPAPER: u8 = 1;
/// Wire kind of [`PreviewSubject::Screensaver`].
const SUBJECT_SCREENSAVER: u8 = 2;

/// Encoded size of a [`PreviewSubject`]: its kind byte, a reserved zero byte,
/// and its `u16` operand.
const PREVIEW_SUBJECT_WIRE_LEN: usize = 4;

impl PreviewSubject {
    /// Write this subject's block at `at` in `out`.
    fn write_to(self, out: &mut [u8], at: usize) {
        let (kind, operand) = match self {
            Self::Wallpaper(index) => (SUBJECT_WALLPAPER, index),
            Self::Screensaver(index) => (SUBJECT_SCREENSAVER, index),
        };
        out[at] = kind;
        out[at + 1] = 0;
        put_u16(out, at + 2, operand);
    }

    /// Decode the subject block at `at` in `bytes`.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for an unknown kind, and [`Errno::BadMagic`] for
    /// a dirty reserved byte.
    fn read_from(bytes: &[u8], at: usize) -> Result<Self, Errno> {
        if bytes[at + 1] != 0 {
            return Err(Errno::BadMagic);
        }
        let operand = read_u16(bytes, at + 2);
        match bytes[at] {
            SUBJECT_WALLPAPER => Ok(Self::Wallpaper(operand)),
            SUBJECT_SCREENSAVER => Ok(Self::Screensaver(operand)),
            _ => Err(Errno::OutOfRange),
        }
    }
}

/// Refuse a preview dimension no accepted request could name.
fn preview_side(side: u16) -> Result<u16, Errno> {
    if side == 0 || side > WINDOW_PREVIEW_MAX_SIDE {
        return Err(Errno::LengthOutOfRange);
    }
    Ok(side)
}

/// One entry of the shipped wallpaper catalog as the session answers it:
/// the store category directory it is filed under, and its own file name.
///
/// Two names rather than a path, because a path is what the *caller* then
/// builds from them through the one shared spelling
/// (`tairix_wallpaper::wallpaper_path`) — so the catalog and the settings
/// document a chosen wallpaper produces can never disagree about where it
/// lives.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct WallpaperEntry<'a> {
    /// The category directory, which is also the label the store files it
    /// under. Never empty.
    pub category: &'a [u8],
    /// The wallpaper's own file name inside that category. Never empty.
    pub file: &'a [u8],
}

/// Bytes of catalog text one [`WindowRequest::QueryWallpapers`] reply
/// carries.
///
/// A page bound, not a capacity: it holds every entry of any store a
/// desktop ships in one reply while keeping the channel's shared reply
/// buffer the size the widest existing reply already made it. A caller
/// with more entries than one page holds asks again from where the page
/// ended.
pub const WINDOW_WALLPAPERS_PAGE_BYTES: usize = 2048;

/// Byte offset of the catalog's total entry count in a
/// [`WindowRequest::QueryWallpapers`] reply.
const WALLPAPERS_REPLY_TOTAL_OFFSET: usize = 4;
/// Byte offset of this page's entry count.
const WALLPAPERS_REPLY_COUNT_OFFSET: usize = WALLPAPERS_REPLY_TOTAL_OFFSET + 2;
/// Byte offset of the first packed entry.
const WALLPAPERS_REPLY_ENTRIES_OFFSET: usize = WALLPAPERS_REPLY_COUNT_OFFSET + 2;

/// Encoded length of the longest [`WindowRequest::QueryWallpapers`] reply:
/// a status word, the catalog total, this page's count, then one page of
/// packed entries.
///
/// The frame is *variable* length on the wire ([`encode_wallpapers_reply`]
/// writes only what the page holds), so an empty catalog costs eight bytes.
pub const WINDOW_WALLPAPERS_REPLY_MAX: usize =
    WALLPAPERS_REPLY_ENTRIES_OFFSET + WINDOW_WALLPAPERS_PAGE_BYTES;

/// Encoded length of one packed catalog entry: a length byte per name,
/// then the two names.
const fn wallpaper_entry_wire_len(category: usize, file: usize) -> usize {
    2 + category + file
}

/// Encode a [`WindowRequest::QueryWallpapers`] outcome into `out`,
/// answering the number of bytes written.
///
/// `total` is the whole catalog's length and `entries` the page starting at
/// the request's `from`; only as many of them as the page holds are
/// written, and the count says how many that was, so a caller knows to ask
/// again. An entry either name of which is empty or over-long is the
/// session contradicting its own catalog model, so the whole reply is
/// refused rather than a partial catalog offered.
///
/// A refusal is the shared status frame, so a client issues one receive
/// whatever the answer.
#[must_use]
pub fn encode_wallpapers_reply<'a, I>(
    out: &mut [u8; WINDOW_WALLPAPERS_REPLY_MAX],
    result: Result<(u16, I), Errno>,
) -> usize
where
    I: IntoIterator<Item = WallpaperEntry<'a>>,
{
    *out = [0u8; WINDOW_WALLPAPERS_REPLY_MAX];
    let refuse = |out: &mut [u8; WINDOW_WALLPAPERS_REPLY_MAX], err: Errno| {
        out[..4].copy_from_slice(&crate::reply::encode_status_reply(Err(err)));
        4
    };
    let (total, entries) = match result {
        Ok(page) => page,
        Err(err) => return refuse(out, err),
    };
    let mut at = WALLPAPERS_REPLY_ENTRIES_OFFSET;
    let mut written: u16 = 0;
    for entry in entries {
        if entry.category.is_empty()
            || entry.file.is_empty()
            || entry.category.len() > crate::FS_NAME_MAX
            || entry.file.len() > crate::FS_NAME_MAX
        {
            return refuse(out, Errno::LengthOutOfRange);
        }
        let len = wallpaper_entry_wire_len(entry.category.len(), entry.file.len());
        if at + len > WINDOW_WALLPAPERS_REPLY_MAX {
            break;
        }
        // Both lengths are `1..=FS_NAME_MAX`, checked above, so each fits a
        // byte.
        #[allow(clippy::cast_possible_truncation)]
        {
            out[at] = entry.category.len() as u8;
            out[at + 1] = entry.file.len() as u8;
        }
        out[at + 2..at + 2 + entry.category.len()].copy_from_slice(entry.category);
        out[at + 2 + entry.category.len()..at + len].copy_from_slice(entry.file);
        at += len;
        written = written.saturating_add(1);
    }
    put_u16(out, WALLPAPERS_REPLY_TOTAL_OFFSET, total);
    put_u16(out, WALLPAPERS_REPLY_COUNT_OFFSET, written);
    at
}

/// One page of a decoded [`WindowRequest::QueryWallpapers`] reply: the
/// catalog's total length, and the entries this page carried.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct WallpaperPage<'a> {
    /// How many entries the whole catalog holds, so a caller knows whether
    /// to ask again.
    pub total: u16,
    /// The packed entries this page carried, still in their frame.
    body: &'a [u8],
    /// How many entries `body` holds.
    count: u16,
}

impl<'a> WallpaperPage<'a> {
    /// How many entries this page carried.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.count as usize
    }

    /// Whether this page carried no entries.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// The entries this page carried, in catalog order.
    pub fn entries(&self) -> impl Iterator<Item = WallpaperEntry<'a>> + '_ {
        let mut at = 0usize;
        (0..self.count).filter_map(move |_| {
            let category_len = usize::from(*self.body.get(at)?);
            let file_len = usize::from(*self.body.get(at + 1)?);
            let names = self
                .body
                .get(at + 2..at + wallpaper_entry_wire_len(category_len, file_len))?;
            at += wallpaper_entry_wire_len(category_len, file_len);
            Some(WallpaperEntry {
                category: names.get(..category_len)?,
                file: names.get(category_len..)?,
            })
        })
    }
}

/// Decode a [`WindowRequest::QueryWallpapers`] reply.
///
/// Every declared length is checked against the frame it arrived in before
/// any of it is read, so a reply claiming more entries or longer names than
/// it carries is refused rather than read past.
///
/// # Errors
///
/// * The refusal the session stated, for a status-frame reply.
/// * [`Errno::BufferTooSmall`] for a frame too short to hold its own header.
/// * [`Errno::LengthOutOfRange`] for a page whose entries do not fit the
///   frame, a count the body cannot hold, or a page longer than the catalog
///   it claims to be part of.
/// * [`Errno::OutOfRange`] for an entry naming an empty category or file.
pub fn decode_wallpapers_reply(bytes: &[u8]) -> Result<WallpaperPage<'_>, Errno> {
    if bytes.len() >= 4 {
        crate::reply::decode_status_reply(&bytes[..4])?;
    }
    if bytes.len() < WALLPAPERS_REPLY_ENTRIES_OFFSET {
        return Err(Errno::BufferTooSmall);
    }
    let total = read_u16(bytes, WALLPAPERS_REPLY_TOTAL_OFFSET);
    let count = read_u16(bytes, WALLPAPERS_REPLY_COUNT_OFFSET);
    if count > total {
        return Err(Errno::LengthOutOfRange);
    }
    let body = &bytes[WALLPAPERS_REPLY_ENTRIES_OFFSET..];
    // Walk the declared entries once, here, so `entries()` can never read
    // past the frame and needs no error path of its own.
    let mut at = 0usize;
    for _ in 0..count {
        let (Some(&category_len), Some(&file_len)) = (body.get(at), body.get(at + 1)) else {
            return Err(Errno::LengthOutOfRange);
        };
        if category_len == 0 || file_len == 0 {
            return Err(Errno::OutOfRange);
        }
        let len = wallpaper_entry_wire_len(usize::from(category_len), usize::from(file_len));
        if at + len > body.len() {
            return Err(Errno::LengthOutOfRange);
        }
        at += len;
    }
    Ok(WallpaperPage { total, body, count })
}

/// Byte offset of the name count in a name-list reply.
const NAME_LIST_COUNT_OFFSET: usize = 4;
/// Byte offset of a name-list reply's first packed name.
const NAME_LIST_NAMES_OFFSET: usize = NAME_LIST_COUNT_OFFSET + 2;

/// Encoded length of a name-list reply of at most `names` names, each at most
/// `name_max` bytes: a status word, the count, then a length byte and the
/// bytes of each name.
const fn name_list_reply_max(names: usize, name_max: usize) -> usize {
    NAME_LIST_NAMES_OFFSET + names * (1 + name_max)
}

/// Encoded length of a [`WindowRequest::QueryCursorSets`] reply.
///
/// Not a page bound like the wallpaper catalog's: a store offers at most
/// [`CURSOR_SETS_MAX`](crate::desktop::CURSOR_SETS_MAX) sets of at most
/// [`CURSOR_SET_NAME_MAX`](crate::desktop::CURSOR_SET_NAME_MAX) bytes, so a
/// chooser learns every set it may offer in one call.
pub const WINDOW_CURSOR_SETS_REPLY_MAX: usize = name_list_reply_max(
    crate::desktop::CURSOR_SETS_MAX,
    crate::desktop::CURSOR_SET_NAME_MAX,
);

/// Encoded length of a [`WindowRequest::QueryNotifySources`] reply: every
/// source the session remembers, in one call.
pub const WINDOW_NOTIFY_SOURCES_REPLY_MAX: usize = name_list_reply_max(
    crate::notify_ipc::NOTIFY_SOURCES_MAX,
    crate::appinfo::BUNDLE_ID_MAX,
);

/// Write `result` into `out` as a name-list reply, answering the bytes written.
///
/// A name that is empty or longer than `name_max`, or more names than `out`
/// holds, is the session contradicting its own model, so the whole reply is
/// refused rather than a partial list offered: a chooser silently missing one
/// of its answers is worse than an error. A refusal is the shared status
/// frame, so a client issues one receive whatever the answer.
fn encode_name_list<'a, I>(out: &mut [u8], name_max: usize, result: Result<I, Errno>) -> usize
where
    I: IntoIterator<Item = &'a [u8]>,
{
    out.fill(0);
    let refuse = |out: &mut [u8], err: Errno| {
        out[..4].copy_from_slice(&crate::reply::encode_status_reply(Err(err)));
        4
    };
    let names = match result {
        Ok(names) => names,
        Err(err) => return refuse(out, err),
    };
    let mut at = NAME_LIST_NAMES_OFFSET;
    let mut written: u16 = 0;
    for name in names {
        let Ok(len) = u8::try_from(name.len()) else {
            return refuse(out, Errno::LengthOutOfRange);
        };
        if name.is_empty() || name.len() > name_max || at + 1 + name.len() > out.len() {
            return refuse(out, Errno::LengthOutOfRange);
        }
        out[at] = len;
        out[at + 1..at + 1 + name.len()].copy_from_slice(name);
        at += 1 + name.len();
        written = written.saturating_add(1);
    }
    put_u16(out, NAME_LIST_COUNT_OFFSET, written);
    at
}

/// Decode a name-list reply of at most `count_max` names of at most
/// `len_max` bytes each.
///
/// Every declared length is checked against the frame before any of it is
/// read, so a reply claiming more names or longer ones than it carries is
/// refused rather than read past.
fn decode_name_list(bytes: &[u8], count_max: usize, len_max: usize) -> Result<NameList<'_>, Errno> {
    if bytes.len() >= 4 {
        crate::reply::decode_status_reply(&bytes[..4])?;
    }
    if bytes.len() < NAME_LIST_NAMES_OFFSET {
        return Err(Errno::BufferTooSmall);
    }
    let count = read_u16(bytes, NAME_LIST_COUNT_OFFSET);
    if usize::from(count) > count_max {
        return Err(Errno::LengthOutOfRange);
    }
    let body = &bytes[NAME_LIST_NAMES_OFFSET..];
    // Walk the declared names once, here, so `names()` can never read past
    // the frame and needs no error path of its own.
    let mut at = 0usize;
    for _ in 0..count {
        let Some(&len) = body.get(at) else {
            return Err(Errno::LengthOutOfRange);
        };
        if len == 0 {
            return Err(Errno::OutOfRange);
        }
        if usize::from(len) > len_max || at + 1 + usize::from(len) > body.len() {
            return Err(Errno::LengthOutOfRange);
        }
        at += 1 + usize::from(len);
    }
    Ok(NameList { body, count })
}

/// A decoded name-list reply: the cursor sets a desktop offers, or the
/// sources that have notified it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct NameList<'a> {
    /// The packed names, still in their frame.
    body: &'a [u8],
    /// How many names `body` holds.
    count: u16,
}

impl<'a> NameList<'a> {
    /// How many names the reply carries.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.count as usize
    }

    /// Whether the reply carries no name at all.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// The names, in the order the session listed them.
    pub fn names(&self) -> impl Iterator<Item = &'a [u8]> + '_ {
        let mut at = 0usize;
        (0..self.count).filter_map(move |_| {
            let len = usize::from(*self.body.get(at)?);
            let name = self.body.get(at + 1..at + 1 + len)?;
            at += 1 + len;
            Some(name)
        })
    }
}

/// Encode a [`WindowRequest::QueryCursorSets`] outcome: every set the desktop
/// offers, in the order a chooser lists them, or the refusal.
#[must_use]
pub fn encode_cursor_sets_reply<'a, I>(
    out: &mut [u8; WINDOW_CURSOR_SETS_REPLY_MAX],
    result: Result<I, Errno>,
) -> usize
where
    I: IntoIterator<Item = &'a [u8]>,
{
    encode_name_list(out, crate::desktop::CURSOR_SET_NAME_MAX, result)
}

/// Decode a [`WindowRequest::QueryCursorSets`] reply.
///
/// # Errors
///
/// * The refusal the session stated, for a status-frame reply.
/// * [`Errno::BufferTooSmall`] for a frame too short to hold its own header.
/// * [`Errno::LengthOutOfRange`] for a count or a name length the wire does
///   not admit, or one the body cannot hold.
/// * [`Errno::OutOfRange`] for an empty name.
pub fn decode_cursor_sets_reply(bytes: &[u8]) -> Result<NameList<'_>, Errno> {
    decode_name_list(
        bytes,
        crate::desktop::CURSOR_SETS_MAX,
        crate::desktop::CURSOR_SET_NAME_MAX,
    )
}

/// Encode a [`WindowRequest::QueryNotifySources`] outcome: the bundle
/// identities of every source the session remembers, or the refusal.
#[must_use]
pub fn encode_notify_sources_reply<'a, I>(
    out: &mut [u8; WINDOW_NOTIFY_SOURCES_REPLY_MAX],
    result: Result<I, Errno>,
) -> usize
where
    I: IntoIterator<Item = &'a [u8]>,
{
    encode_name_list(out, crate::appinfo::BUNDLE_ID_MAX, result)
}

/// Decode a [`WindowRequest::QueryNotifySources`] reply.
///
/// The names are only bounded here; a reader validates each as a bundle
/// identity before it trusts one.
///
/// # Errors
///
/// As [`decode_cursor_sets_reply`].
pub fn decode_notify_sources_reply(bytes: &[u8]) -> Result<NameList<'_>, Errno> {
    decode_name_list(
        bytes,
        crate::notify_ipc::NOTIFY_SOURCES_MAX,
        crate::appinfo::BUNDLE_ID_MAX,
    )
}

/// Where a catalogued screensaver comes from.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SaverOrigin {
    /// One of the desktop's own display states, Blank or Dim.
    Desktop,
    /// A bundle of the system screensaver store.
    System,
    /// A bundle of the user's own screensaver store.
    User,
}

/// Whether a catalogued screensaver can be chosen, and why not.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SaverStanding {
    /// It can be chosen.
    Offered,
    /// Its manifest cannot be read, or declares what no saver may.
    Damaged,
    /// A saver of the user's own declares a feed only a system saver is
    /// given.
    AsksForAFeed,
    /// Another saver already claims its identifier.
    Duplicate,
    /// Its identifier is too long or too deep for its settings to be kept.
    Unkeyable,
}

impl SaverOrigin {
    const fn code(self) -> u8 {
        match self {
            Self::Desktop => 1,
            Self::System => 2,
            Self::User => 3,
        }
    }

    const fn from_code(code: u8) -> Result<Self, Errno> {
        match code {
            1 => Ok(Self::Desktop),
            2 => Ok(Self::System),
            3 => Ok(Self::User),
            _ => Err(Errno::OutOfRange),
        }
    }
}

impl SaverStanding {
    const fn code(self) -> u8 {
        match self {
            Self::Offered => 1,
            Self::Damaged => 2,
            Self::AsksForAFeed => 3,
            Self::Duplicate => 4,
            Self::Unkeyable => 5,
        }
    }

    const fn from_code(code: u8) -> Result<Self, Errno> {
        match code {
            1 => Ok(Self::Offered),
            2 => Ok(Self::Damaged),
            3 => Ok(Self::AsksForAFeed),
            4 => Ok(Self::Duplicate),
            5 => Ok(Self::Unkeyable),
            _ => Err(Errno::OutOfRange),
        }
    }
}

/// One entry of the screensaver catalogue, as the session answers a
/// [`WindowRequest::QueryScreensaver`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ScreensaverEntry<'a> {
    /// How a settings document names it: `blank`, `dim`, or the bundle's
    /// identifier.
    pub choice: &'a str,
    /// What a chooser shows.
    pub title: &'a str,
    /// Its one-line purpose; empty when it states none.
    pub purpose: &'a str,
    /// Where it comes from.
    pub origin: SaverOrigin,
    /// Whether it can be chosen.
    pub standing: SaverStanding,
    /// The privileged feeds it declares.
    pub feeds: crate::saver::SaverFeeds,
    /// The options it declares, each one manifest entry.
    options: &'a [u8],
}

impl<'a> ScreensaverEntry<'a> {
    /// An entry declaring no option.
    #[must_use]
    pub const fn new(
        (choice, title, purpose): (&'a str, &'a str, &'a str),
        origin: SaverOrigin,
        standing: SaverStanding,
        feeds: crate::saver::SaverFeeds,
    ) -> Self {
        Self {
            choice,
            title,
            purpose,
            origin,
            standing,
            feeds,
            options: &[],
        }
    }

    /// The options it declares, in the order its manifest does.
    pub fn options(&self) -> impl Iterator<Item = crate::saver::SaverOption> + 'a {
        self.options
            .as_chunks::<{ crate::saver::SAVER_OPTION_ENTRY_LEN }>()
            .0
            .iter()
            .filter_map(|entry| crate::saver::SaverOption::from_entry(entry).ok())
    }
}

const SAVER_REPLY_TOTAL: usize = 4;
const SAVER_REPLY_ORIGIN: usize = 6;
const SAVER_REPLY_STANDING: usize = 7;
const SAVER_REPLY_CHOICE_LEN: usize = 8;
const SAVER_REPLY_TITLE_LEN: usize = 9;
const SAVER_REPLY_PURPOSE_LEN: usize = 10;
const SAVER_REPLY_OPTION_COUNT: usize = 11;
const SAVER_REPLY_FEEDS: usize = 12;
const SAVER_REPLY_CHOICE: usize = 16;
const SAVER_REPLY_TITLE: usize = SAVER_REPLY_CHOICE + crate::appinfo::BUNDLE_ID_MAX;
const SAVER_REPLY_PURPOSE: usize = SAVER_REPLY_TITLE + crate::appinfo::BUNDLE_TITLE_MAX;
const SAVER_REPLY_OPTIONS: usize = SAVER_REPLY_PURPOSE + crate::appinfo::BUNDLE_PURPOSE_MAX;

/// Encoded length of the longest [`WindowRequest::QueryScreensaver`] reply:
/// a status word, the catalogue total, the entry's fixed fields, then every
/// option a saver may declare.
pub const WINDOW_SCREENSAVER_REPLY_MAX: usize = SAVER_REPLY_OPTIONS
    + crate::saver::SAVER_MAX_OPTIONS as usize * crate::saver::SAVER_OPTION_ENTRY_LEN;

/// Encode a [`WindowRequest::QueryScreensaver`] outcome into `out`: the
/// catalogue's `total` and one `entry` with its `options`, or the refusal.
/// Answers the bytes written; only the options the entry declares are.
///
/// An entry whose text or options do not fit their fields is the session
/// contradicting its own catalogue, so the whole reply is refused.
#[must_use]
pub fn encode_screensaver_reply(
    out: &mut [u8; WINDOW_SCREENSAVER_REPLY_MAX],
    result: Result<(u16, &ScreensaverEntry<'_>, &[crate::saver::SaverOption]), Errno>,
) -> usize {
    *out = [0u8; WINDOW_SCREENSAVER_REPLY_MAX];
    let refuse = |out: &mut [u8; WINDOW_SCREENSAVER_REPLY_MAX], errno: Errno| {
        out[..4].copy_from_slice(&crate::reply::encode_status_reply(Err(errno)));
        4
    };
    let (total, entry, options) = match result {
        Ok(found) => found,
        Err(errno) => return refuse(out, errno),
    };
    let fields = [
        (
            entry.choice,
            SAVER_REPLY_CHOICE,
            crate::appinfo::BUNDLE_ID_MAX,
        ),
        (
            entry.title,
            SAVER_REPLY_TITLE,
            crate::appinfo::BUNDLE_TITLE_MAX,
        ),
        (
            entry.purpose,
            SAVER_REPLY_PURPOSE,
            crate::appinfo::BUNDLE_PURPOSE_MAX,
        ),
    ];
    let lens = [
        SAVER_REPLY_CHOICE_LEN,
        SAVER_REPLY_TITLE_LEN,
        SAVER_REPLY_PURPOSE_LEN,
    ];
    let count = u8::try_from(options.len())
        .ok()
        .filter(|&count| count <= crate::saver::SAVER_MAX_OPTIONS);
    let widths =
        fields.map(|(text, _, max)| u8::try_from(text.len()).ok().filter(|_| text.len() <= max));
    let (Some(count), [Some(_), Some(_), Some(_)]) = (count, widths) else {
        return refuse(out, Errno::LengthOutOfRange);
    };
    if entry.choice.is_empty() || entry.title.is_empty() {
        return refuse(out, Errno::LengthOutOfRange);
    }
    put_u16(out, SAVER_REPLY_TOTAL, total);
    out[SAVER_REPLY_ORIGIN] = entry.origin.code();
    out[SAVER_REPLY_STANDING] = entry.standing.code();
    for (((text, at, _), len_at), width) in fields.iter().zip(lens).zip(widths) {
        out[len_at] = width.unwrap_or(0);
        out[*at..*at + text.len()].copy_from_slice(text.as_bytes());
    }
    out[SAVER_REPLY_OPTION_COUNT] = count;
    out[SAVER_REPLY_FEEDS..SAVER_REPLY_FEEDS + 4]
        .copy_from_slice(&entry.feeds.bits().to_le_bytes());
    let mut at = SAVER_REPLY_OPTIONS;
    for option in options {
        let end = at + crate::saver::SAVER_OPTION_ENTRY_LEN;
        out[at..end].copy_from_slice(&option.to_entry());
        at = end;
    }
    at
}

/// Decode a [`WindowRequest::QueryScreensaver`] reply into the catalogue's
/// total and the entry, every option of which has been read.
///
/// # Errors
///
/// The refusal the status carries, [`Errno::LengthOutOfRange`] for a frame
/// of the wrong length or a field past its bound, [`Errno::OutOfRange`] for
/// an unknown origin or standing, text that is not UTF-8, or options that do
/// not decode or repeat a key, and [`Errno::BadMagic`] for a stray byte.
pub fn decode_screensaver_reply(bytes: &[u8]) -> Result<(u16, ScreensaverEntry<'_>), Errno> {
    crate::reply::decode_status_reply(bytes.get(..4).ok_or(Errno::BufferTooSmall)?)?;
    if bytes.len() < SAVER_REPLY_OPTIONS {
        return Err(Errno::BufferTooSmall);
    }
    let count = usize::from(bytes[SAVER_REPLY_OPTION_COUNT]);
    if count > usize::from(crate::saver::SAVER_MAX_OPTIONS)
        || bytes.len() != SAVER_REPLY_OPTIONS + count * crate::saver::SAVER_OPTION_ENTRY_LEN
    {
        return Err(Errno::LengthOutOfRange);
    }
    let text = |len_at: usize, at: usize, max: usize| -> Result<&str, Errno> {
        let len = usize::from(bytes[len_at]);
        if len > max {
            return Err(Errno::LengthOutOfRange);
        }
        if bytes[at + len..at + max].iter().any(|&b| b != 0) {
            return Err(Errno::BadMagic);
        }
        core::str::from_utf8(&bytes[at..at + len]).map_err(|_| Errno::OutOfRange)
    };
    let choice = text(
        SAVER_REPLY_CHOICE_LEN,
        SAVER_REPLY_CHOICE,
        crate::appinfo::BUNDLE_ID_MAX,
    )?;
    let title = text(
        SAVER_REPLY_TITLE_LEN,
        SAVER_REPLY_TITLE,
        crate::appinfo::BUNDLE_TITLE_MAX,
    )?;
    let purpose = text(
        SAVER_REPLY_PURPOSE_LEN,
        SAVER_REPLY_PURPOSE,
        crate::appinfo::BUNDLE_PURPOSE_MAX,
    )?;
    if choice.is_empty() || title.is_empty() {
        return Err(Errno::LengthOutOfRange);
    }
    let options = &bytes[SAVER_REPLY_OPTIONS..];
    let mut keys = [crate::saver::OptionKey::BLANK; crate::saver::SAVER_MAX_OPTIONS as usize];
    for (slot, entry) in options
        .as_chunks::<{ crate::saver::SAVER_OPTION_ENTRY_LEN }>()
        .0
        .iter()
        .enumerate()
    {
        let key = *crate::saver::SaverOption::from_entry(entry)?.key();
        if keys[..slot].contains(&key) {
            return Err(Errno::OutOfRange);
        }
        keys[slot] = key;
    }
    let entry = ScreensaverEntry {
        choice,
        title,
        purpose,
        origin: SaverOrigin::from_code(bytes[SAVER_REPLY_ORIGIN])?,
        standing: SaverStanding::from_code(bytes[SAVER_REPLY_STANDING])?,
        feeds: crate::saver::SaverFeeds::from_bits(read_u32(bytes, SAVER_REPLY_FEEDS))?,
        options,
    };
    Ok((read_u16(bytes, SAVER_REPLY_TOTAL), entry))
}

/// Encoded length of the longest [`WindowRequest::TakeMenuText`] reply: a
/// status word, the "is there a text at all" kind, its length, then the
/// widest text a quick-entry field admits.
///
/// The frame is *variable* length on the wire
/// ([`encode_menu_text_reply`] writes only what the answer holds), so the
/// empty answer costs eight bytes rather than the widest name. Both sides
/// hold their buffer once for the life of the connection.
pub const WINDOW_MENU_TEXT_REPLY_MAX: usize = MENU_TEXT_REPLY_TEXT_OFFSET + APP_MENU_ENTRY_MAX;

/// Byte offset of the kind word in a [`WindowRequest::TakeMenuText`] reply.
const MENU_TEXT_REPLY_KIND_OFFSET: usize = 4;
/// Byte offset of the text's length.
const MENU_TEXT_REPLY_LEN_OFFSET: usize = MENU_TEXT_REPLY_KIND_OFFSET + 2;
/// Byte offset of the text's bytes.
const MENU_TEXT_REPLY_TEXT_OFFSET: usize = MENU_TEXT_REPLY_LEN_OFFSET + 2;

/// Wire kind of "no text is held for that open".
const MENU_TEXT_KIND_EMPTY: u16 = 0;
/// Wire kind of "this is the committed text".
const MENU_TEXT_KIND_TEXT: u16 = 1;

/// Encode a [`WindowRequest::TakeMenuText`] outcome into `out`, answering the
/// number of bytes written.
///
/// `Ok(None)` is "nothing held for that open", which is the honest answer
/// rather than an error: a stale pull, a pull for another window's open, or a
/// second pull of a text already taken. It is a *distinct* answer from an
/// empty committed text, so a puller can never read "there is nothing" as
/// "the user typed nothing".
///
/// A refusal is the shared status frame, so a client issues one receive
/// whatever the answer.
#[must_use]
pub fn encode_menu_text_reply(
    out: &mut [u8; WINDOW_MENU_TEXT_REPLY_MAX],
    result: Result<Option<&str>, Errno>,
) -> usize {
    *out = [0u8; WINDOW_MENU_TEXT_REPLY_MAX];
    let refuse = |out: &mut [u8; WINDOW_MENU_TEXT_REPLY_MAX], err: Errno| {
        out[..4].copy_from_slice(&crate::reply::encode_status_reply(Err(err)));
        4
    };
    let text = match result {
        Err(err) => return refuse(out, err),
        Ok(None) => {
            put_u16(out, MENU_TEXT_REPLY_KIND_OFFSET, MENU_TEXT_KIND_EMPTY);
            return MENU_TEXT_REPLY_TEXT_OFFSET;
        }
        Ok(Some(text)) => text,
    };
    if text.len() > APP_MENU_ENTRY_MAX {
        return refuse(out, Errno::LengthOutOfRange);
    }
    put_u16(out, MENU_TEXT_REPLY_KIND_OFFSET, MENU_TEXT_KIND_TEXT);
    #[allow(clippy::cast_possible_truncation)] // Bounded above by APP_MENU_ENTRY_MAX.
    put_u16(out, MENU_TEXT_REPLY_LEN_OFFSET, text.len() as u16);
    out[MENU_TEXT_REPLY_TEXT_OFFSET..MENU_TEXT_REPLY_TEXT_OFFSET + text.len()]
        .copy_from_slice(text.as_bytes());
    MENU_TEXT_REPLY_TEXT_OFFSET + text.len()
}

/// Decode a [`WindowRequest::TakeMenuText`] reply.
///
/// `Ok(None)` is "nothing held for that open". The text is validated exactly
/// as the field that produced it was — bounded, well-formed UTF-8, no control
/// characters — so a session that answered something a field could not have
/// held is refused rather than read.
///
/// # Errors
///
/// * The refusal the session stated, for a status-frame reply.
/// * [`Errno::BufferTooSmall`] for a frame too short to hold its own header.
/// * [`Errno::OutOfRange`] for an unknown kind, a length stated by the empty
///   answer, or text that is not admissible.
/// * [`Errno::LengthOutOfRange`] for a length past the frame or past
///   [`APP_MENU_ENTRY_MAX`].
pub fn decode_menu_text_reply(bytes: &[u8]) -> Result<Option<&str>, Errno> {
    if bytes.len() >= 4 {
        crate::reply::decode_status_reply(&bytes[..4])?;
    }
    if bytes.len() < MENU_TEXT_REPLY_TEXT_OFFSET {
        return Err(Errno::BufferTooSmall);
    }
    let kind = read_u16(bytes, MENU_TEXT_REPLY_KIND_OFFSET);
    let len = usize::from(read_u16(bytes, MENU_TEXT_REPLY_LEN_OFFSET));
    if len > APP_MENU_ENTRY_MAX || MENU_TEXT_REPLY_TEXT_OFFSET + len > bytes.len() {
        return Err(Errno::LengthOutOfRange);
    }
    match kind {
        MENU_TEXT_KIND_EMPTY if len == 0 => Ok(None),
        MENU_TEXT_KIND_TEXT => {
            let text = core::str::from_utf8(&bytes[MENU_TEXT_REPLY_TEXT_OFFSET..][..len])
                .map_err(|_| Errno::OutOfRange)?;
            if text.chars().any(char::is_control) {
                return Err(Errno::OutOfRange);
            }
            Ok(Some(text))
        }
        _ => Err(Errno::OutOfRange),
    }
}

/// Reply length, in bytes, of a [`WindowRequest::HandOverLaunch`]: the
/// shared status word then the outcome.
pub const WINDOW_HAND_OVER_REPLY_LEN: usize = 5;

/// Wire value of [`HandOverOutcome::Reached`].
const HAND_OVER_REACHED: u8 = 1;
/// Wire value of [`HandOverOutcome::NotRunning`].
const HAND_OVER_NOT_RUNNING: u8 = 2;
/// Wire value of [`HandOverOutcome::Started`].
const HAND_OVER_STARTED: u8 = 3;

/// Encode a [`WindowRequest::HandOverLaunch`] outcome: a zero status word
/// then the outcome, or the shared status frame zero-padded to the same
/// length on a refusal, so a client always issues one fixed-size receive.
#[must_use]
pub fn encode_hand_over_reply(
    result: Result<HandOverOutcome, Errno>,
) -> [u8; WINDOW_HAND_OVER_REPLY_LEN] {
    let mut out = [0u8; WINDOW_HAND_OVER_REPLY_LEN];
    match result {
        Ok(outcome) => {
            out[4] = match outcome {
                HandOverOutcome::Reached => HAND_OVER_REACHED,
                HandOverOutcome::NotRunning => HAND_OVER_NOT_RUNNING,
                HandOverOutcome::Started => HAND_OVER_STARTED,
            };
        }
        Err(err) => out[..4].copy_from_slice(&crate::reply::encode_status_reply(Err(err))),
    }
    out
}

/// Decode a [`WindowRequest::HandOverLaunch`] reply.
///
/// # Errors
///
/// * The refusal the session stated.
/// * [`Errno::BufferTooSmall`] for a short frame.
/// * [`Errno::OutOfRange`] for an outcome outside the closed set.
pub fn decode_hand_over_reply(bytes: &[u8]) -> Result<HandOverOutcome, Errno> {
    crate::reply::decode_status_reply(bytes)?;
    if bytes.len() < WINDOW_HAND_OVER_REPLY_LEN {
        return Err(Errno::BufferTooSmall);
    }
    match bytes[4] {
        HAND_OVER_REACHED => Ok(HandOverOutcome::Reached),
        HAND_OVER_NOT_RUNNING => Ok(HandOverOutcome::NotRunning),
        HAND_OVER_STARTED => Ok(HandOverOutcome::Started),
        _ => Err(Errno::OutOfRange),
    }
}

/// Most applications a [`WindowRequest::QueryRiscOsApplications`] answers.
///
/// A format bound on one reply frame, not on the registry: an *Open With*
/// plate shows fewer, and few applications claim one filetype.
pub const RISCOS_APPLICATIONS_MAX: usize = 8;

/// One RISC OS application a [`WindowRequest::QueryRiscOsApplications`]
/// answers.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct RegisteredApplication {
    /// The registry's key, which a [`HandOverTarget::RegisteredDocument`]
    /// names it by.
    pub key: core::num::NonZeroU32,
    /// Its folder's name.
    pub name: ApplicationName,
    /// The folder its sprite is drawn from
    /// ([`AppMenuItem::with_icon_riscos_application`]); empty where its path
    /// is longer than an icon path may be.
    pub icon: IconPath,
}

impl RegisteredApplication {
    /// What a decode's slots hold before it fills them.
    pub const BLANK: Self = Self {
        key: core::num::NonZeroU32::MIN,
        name: ApplicationName::SLOT,
        icon: IconPath::EMPTY,
    };
}

/// Byte offset of the count in a [`WindowRequest::QueryRiscOsApplications`]
/// reply; each application follows as its key, its name's and icon's
/// lengths, then the two.
const RISCOS_APPLICATIONS_COUNT_OFFSET: usize = 4;
const RISCOS_APPLICATION_HEAD: usize = 4 + 2;

/// Encoded length of the longest [`WindowRequest::QueryRiscOsApplications`]
/// reply. Variable on the wire: the frame ends with its last application.
pub const WINDOW_RISCOS_APPLICATIONS_REPLY_MAX: usize = RISCOS_APPLICATIONS_COUNT_OFFSET
    + 1
    + RISCOS_APPLICATIONS_MAX * (RISCOS_APPLICATION_HEAD + crate::FS_NAME_MAX + ICON_PATH_MAX);

/// Encode a [`WindowRequest::QueryRiscOsApplications`] answer into `out`,
/// answering the number of bytes written: the first
/// [`RISCOS_APPLICATIONS_MAX`] of `result`'s applications, or the refusal as
/// the shared status frame.
#[must_use]
pub fn encode_riscos_applications_reply(
    out: &mut [u8; WINDOW_RISCOS_APPLICATIONS_REPLY_MAX],
    result: Result<&[RegisteredApplication], Errno>,
) -> usize {
    *out = [0; WINDOW_RISCOS_APPLICATIONS_REPLY_MAX];
    let applications = match result {
        Ok(applications) => applications,
        Err(err) => {
            out[..4].copy_from_slice(&crate::reply::encode_status_reply(Err(err)));
            return 4;
        }
    };
    let shown = &applications[..applications.len().min(RISCOS_APPLICATIONS_MAX)];
    #[allow(clippy::cast_possible_truncation)] // At most RISCOS_APPLICATIONS_MAX.
    {
        out[RISCOS_APPLICATIONS_COUNT_OFFSET] = shown.len() as u8;
    }
    let mut at = RISCOS_APPLICATIONS_COUNT_OFFSET + 1;
    for application in shown {
        let name = &application.name.raw_bytes()[..usize::from(application.name.len_byte())];
        let icon = &application.icon.raw_bytes()[..usize::from(application.icon.len_byte())];
        put_u32(out, at, application.key.get());
        out[at + 4] = application.name.len_byte();
        out[at + 5] = application.icon.len_byte();
        at += RISCOS_APPLICATION_HEAD;
        for field in [name, icon] {
            out[at..at + field.len()].copy_from_slice(field);
            at += field.len();
        }
    }
    at
}

/// Decode a [`WindowRequest::QueryRiscOsApplications`] reply into `out`,
/// answering the applications it holds.
///
/// # Errors
///
/// * The refusal the session stated.
/// * [`Errno::BufferTooSmall`] for a frame shorter than what it states.
/// * [`Errno::OutOfRange`] for more applications than a reply holds, or a
///   zero key.
/// * [`Errno::LengthOutOfRange`] for bytes past the last application, an
///   unnamed application, or a name or path its validator refuses.
pub fn decode_riscos_applications_reply<'o>(
    bytes: &[u8],
    out: &'o mut [RegisteredApplication; RISCOS_APPLICATIONS_MAX],
) -> Result<&'o [RegisteredApplication], Errno> {
    if bytes.len() >= 4 {
        crate::reply::decode_status_reply(&bytes[..4])?;
    }
    let count = usize::from(
        *bytes
            .get(RISCOS_APPLICATIONS_COUNT_OFFSET)
            .ok_or(Errno::BufferTooSmall)?,
    );
    if count > RISCOS_APPLICATIONS_MAX {
        return Err(Errno::OutOfRange);
    }
    let mut at = RISCOS_APPLICATIONS_COUNT_OFFSET + 1;
    for slot in out.iter_mut().take(count) {
        let head = bytes
            .get(at..at + RISCOS_APPLICATION_HEAD)
            .ok_or(Errno::BufferTooSmall)?;
        let key = core::num::NonZeroU32::new(read_u32(head, 0)).ok_or(Errno::OutOfRange)?;
        let (name_len, icon_len) = (head[4], head[5]);
        at += RISCOS_APPLICATION_HEAD;
        let name = read_riscos_field::<1, { crate::FS_NAME_MAX }>(bytes, &mut at, name_len)?;
        let icon = read_riscos_field::<0, ICON_PATH_MAX>(bytes, &mut at, icon_len)?;
        *slot = RegisteredApplication { key, name, icon };
    }
    if at != bytes.len() {
        return Err(Errno::LengthOutOfRange);
    }
    Ok(&out[..count])
}

/// The `len` bytes of text at `*at` in `bytes`, validated, `*at` moved past
/// them.
fn read_riscos_field<const MIN: usize, const MAX: usize>(
    bytes: &[u8],
    at: &mut usize,
    len: u8,
) -> Result<BoundedText<MIN, MAX>, Errno> {
    let end = *at + usize::from(len);
    let text = bytes.get(*at..end).ok_or(Errno::BufferTooSmall)?;
    let mut wire = [0; MAX];
    wire.get_mut(..text.len())
        .ok_or(Errno::LengthOutOfRange)?
        .copy_from_slice(text);
    *at = end;
    BoundedText::from_wire(len, &wire)
}

/// Encoded length of a [`WindowRequest::RiscOsApplicationSeen`] reply: the
/// status word, the registry's key, then the choices.
pub const WINDOW_RISCOS_SEEN_REPLY_LEN: usize = 4 + 4 + RiscOsChoices::WIRE_LEN;

/// Encode a [`WindowRequest::RiscOsApplicationSeen`] answer: the entry's key
/// and choices, or the refusal as the shared status frame at the same width.
#[must_use]
pub fn encode_riscos_seen_reply(
    result: Result<(core::num::NonZeroU32, RiscOsChoices), Errno>,
) -> [u8; WINDOW_RISCOS_SEEN_REPLY_LEN] {
    let mut out = [0; WINDOW_RISCOS_SEEN_REPLY_LEN];
    match result {
        Ok((key, choices)) => {
            put_u32(&mut out, 4, key.get());
            out[8..].copy_from_slice(&choices.to_wire());
        }
        Err(err) => out[..4].copy_from_slice(&crate::reply::encode_status_reply(Err(err))),
    }
    out
}

/// Decode a [`WindowRequest::RiscOsApplicationSeen`] reply.
///
/// # Errors
///
/// * The refusal the session stated.
/// * [`Errno::BufferTooSmall`] for a short frame.
/// * [`Errno::LengthOutOfRange`] for bytes past the choices.
/// * [`Errno::OutOfRange`] for a zero key or choices outside their sets.
pub fn decode_riscos_seen_reply(
    bytes: &[u8],
) -> Result<(core::num::NonZeroU32, RiscOsChoices), Errno> {
    crate::reply::decode_status_reply(bytes.get(..4).ok_or(Errno::BufferTooSmall)?)?;
    if bytes.len() < WINDOW_RISCOS_SEEN_REPLY_LEN {
        return Err(Errno::BufferTooSmall);
    }
    if bytes.len() > WINDOW_RISCOS_SEEN_REPLY_LEN {
        return Err(Errno::LengthOutOfRange);
    }
    let key = core::num::NonZeroU32::new(read_u32(bytes, 4)).ok_or(Errno::OutOfRange)?;
    let choices = bytes.last_chunk().ok_or(Errno::BufferTooSmall)?;
    Ok((key, RiscOsChoices::from_wire(*choices)?))
}

/// Byte offset of the serving session's [`ProcId`] in a connect reply.
const CONNECT_REPLY_SERVER_OFFSET: usize = 4 + DesktopInfo::WIRE_LEN;
/// Byte offset of the caller's id prefix in a connect reply.
const CONNECT_REPLY_PREFIX_OFFSET: usize = CONNECT_REPLY_SERVER_OFFSET + crate::PROC_ID_LEN;
/// Byte offset of the caller's next serial in a connect reply.
const CONNECT_REPLY_NEXT_OFFSET: usize = CONNECT_REPLY_PREFIX_OFFSET + 4;

/// What a [`WindowRequest::Connect`] answers.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Connected {
    /// The desktop the caller's windows are displayed on.
    pub desktop: DesktopInfo,
    /// The serving session's identity, which the caller requires of every
    /// event's kernel-attested sender, closing its event channel against
    /// forged input (the reply itself is trustworthy because the window
    /// rendezvous is squat-protected).
    pub server: ProcId,
    /// The ids the caller names what it creates by.
    pub ids: ObjectIds,
}

/// Encode a [`WindowRequest::Connect`] outcome: on success the desktop
/// record, the serving session's identity and the caller's id range after a
/// zero status word; on refusal the shared status frame (a negative
/// [`Errno`] discriminant) zero-padded to the same length, so a client
/// always issues one fixed-size receive. A spent range is refused
/// [`Errno::NoSpace`].
#[must_use]
pub fn encode_connect_reply(
    result: Result<(DesktopInfo, ObjectIds), Errno>,
    server: ProcId,
) -> [u8; WINDOW_CONNECT_REPLY_LEN] {
    let mut out = [0u8; WINDOW_CONNECT_REPLY_LEN];
    let answered =
        result.and_then(|(desktop, ids)| Ok((desktop, ids, ids.next().ok_or(Errno::NoSpace)?)));
    match answered {
        Ok((desktop, ids, next)) => {
            desktop.write_to_at(&mut out, 4);
            out[CONNECT_REPLY_SERVER_OFFSET..CONNECT_REPLY_PREFIX_OFFSET]
                .copy_from_slice(server.as_bytes());
            put_u32(&mut out, CONNECT_REPLY_PREFIX_OFFSET, ids.prefix().get());
            put_u32(&mut out, CONNECT_REPLY_NEXT_OFFSET, next);
        }
        Err(err) => out[..4].copy_from_slice(&crate::reply::encode_status_reply(Err(err))),
    }
    out
}

/// Decode a [`WindowRequest::Connect`] reply frame.
///
/// # Errors
///
/// * [`Errno::BufferTooSmall`] — `bytes` cannot hold a whole reply.
/// * [`Errno::OutOfRange`] — a corrupt status word, a desktop no screen or
///   scale could describe, the kernel-reserved all-zero server identity
///   (fail closed: an app must never accept an event stream it cannot
///   authenticate), the session's own prefix 0, or serial zero.
/// * [`Errno::BadMagic`] — a dirty reserved byte in the record.
/// * The decoded [`Errno`] itself, when the session refused the connect.
pub fn decode_connect_reply(bytes: &[u8]) -> Result<Connected, Errno> {
    crate::reply::decode_status_reply(bytes)?;
    if bytes.len() < WINDOW_CONNECT_REPLY_LEN {
        return Err(Errno::BufferTooSmall);
    }
    let desktop = DesktopInfo::from_bytes_at(bytes, 4)?;
    let server =
        ProcId::from_bytes(&bytes[CONNECT_REPLY_SERVER_OFFSET..CONNECT_REPLY_PREFIX_OFFSET])?;
    if server.is_kernel() {
        return Err(Errno::OutOfRange);
    }
    let prefix = core::num::NonZeroU32::new(read_u32(bytes, CONNECT_REPLY_PREFIX_OFFSET))
        .ok_or(Errno::OutOfRange)?;
    let ids = ObjectIds::new(prefix, read_u32(bytes, CONNECT_REPLY_NEXT_OFFSET))
        .ok_or(Errno::OutOfRange)?;
    Ok(Connected {
        desktop,
        server,
        ids,
    })
}

/// Wire event discriminant of [`WindowEvent::Focus`].
const EV_FOCUS: u16 = 1;
/// Wire event discriminant of [`WindowEvent::Key`].
const EV_KEY: u16 = 2;
/// Wire event discriminant of [`WindowEvent::Pointer`].
const EV_POINTER: u16 = 3;
/// Wire event discriminant of [`WindowEvent::CloseRequested`].
const EV_CLOSE_REQUESTED: u16 = 4;
/// Wire event discriminant of [`WindowEvent::FilePicked`].
const EV_FILE_PICKED: u16 = 5;
/// Wire event discriminant of [`WindowEvent::PickCancelled`].
const EV_PICK_CANCELLED: u16 = 6;
/// Wire event discriminant of [`WindowEvent::FolderPicked`].
const EV_FOLDER_PICKED: u16 = 24;
/// Wire event discriminant of [`WindowEvent::Scrolled`].
const EV_SCROLLED: u16 = 7;
/// Wire event discriminant of [`WindowEvent::Minimized`].
const EV_MINIMIZED: u16 = 8;
/// Wire event discriminant of [`WindowEvent::Resized`].
const EV_RESIZED: u16 = 9;
/// Wire event discriminant of [`WindowEvent::RedrawRequested`].
const EV_REDRAW_REQUESTED: u16 = 10;
/// Wire kind of [`WindowEvent::DragEnded`].
const EV_DRAG_ENDED: u16 = 11;
/// Wire kind of [`WindowEvent::DragOver`].
const EV_DRAG_OVER: u16 = 22;
/// Wire event discriminant of [`WindowEvent::AlternateCloseRequested`].
const EV_ALTERNATE_CLOSE_REQUESTED: u16 = 12;
/// Wire kind of [`WindowEvent::AppBarDefault`].
const EV_APP_BAR_DEFAULT: u16 = 13;
/// Wire kind of [`WindowEvent::AppBarMenu`].
const EV_APP_BAR_MENU: u16 = 14;
/// Wire kind of [`WindowEvent::AppBarEntered`].
const EV_APP_BAR_ENTERED: u16 = 29;

/// Wire event discriminant of [`WindowEvent::ContentReleased`].
const EV_CONTENT_RELEASED: u16 = 15;
/// Wire event discriminant of [`WindowEvent::MenuClosed`].
const EV_MENU_CLOSED: u16 = 16;
/// Wire event discriminant of [`WindowEvent::MenuChosen`].
const EV_MENU_CHOSEN: u16 = 36;
/// Wire kind discriminant of [`WindowEvent::OpenRequested`].
const EV_OPEN_REQUESTED: u16 = 17;
/// Wire kind discriminant of [`WindowEvent::TerrainChanged`].
const EV_TERRAIN_CHANGED: u16 = 18;
/// Wire kind discriminant of [`WindowEvent::LayerPointer`].
const EV_LAYER_POINTER: u16 = 19;
/// Wire kind of [`WindowEvent::PreviewRendered`].
const EV_PREVIEW_RENDERED: u16 = 20;
/// Wire kind of [`WindowEvent::Pinch`].
const EV_PINCH: u16 = 21;
/// Wire kind of [`WindowEvent::ToolMoved`].
const EV_TOOL_MOVED: u16 = 23;
/// Wire event discriminant of [`WindowEvent::AlertClosed`].
const EV_ALERT_CLOSED: u16 = 25;
/// Wire event discriminant of [`WindowEvent::Authorised`].
const EV_AUTHORISED: u16 = 26;
/// Wire event discriminant of [`WindowEvent::SaveOffered`].
const EV_SAVE_OFFERED: u16 = 27;
/// Wire event discriminant of [`WindowEvent::SaveOfferEnded`].
const EV_SAVE_OFFER_ENDED: u16 = 28;
/// Wire event discriminant of [`WindowEvent::ItemsOffered`].
const EV_ITEMS_OFFERED: u16 = 30;
/// Wire event discriminant of [`WindowEvent::ItemsOfferEnded`].
const EV_ITEMS_OFFER_ENDED: u16 = 31;
/// Wire event discriminant of [`WindowEvent::FileOffered`].
const EV_FILE_OFFERED: u16 = 32;
/// Wire event discriminant of [`WindowEvent::PointerMotion`].
const EV_POINTER_MOTION: u16 = 33;
/// Wire event discriminant of [`WindowEvent::PointerLock`].
const EV_POINTER_LOCK: u16 = 34;
/// Wire event discriminant of [`WindowEvent::SubtreePicked`].
const EV_SUBTREE_PICKED: u16 = 35;
/// Wire event discriminant of [`WindowEvent::Shown`].
const EV_SHOWN: u16 = 37;
/// Wire event discriminant of [`WindowEvent::DocumentsFolder`].
const EV_DOCUMENTS_FOLDER: u16 = 38;
/// Wire event discriminant of [`WindowEvent::DocumentsFolderRefused`].
const EV_DOCUMENTS_FOLDER_REFUSED: u16 = 39;
/// Wire event discriminant of [`WindowEvent::FramePresented`].
const EV_FRAME_PRESENTED: u16 = 40;
/// Wire event discriminant of [`WindowEvent::Moved`].
const EV_MOVED: u16 = 41;
/// Wire event discriminant of [`WindowEvent::Restacked`].
const EV_RESTACKED: u16 = 42;
/// Wire event discriminant of [`WindowEvent::ScrollRequested`].
const EV_SCROLL_REQUESTED: u16 = 43;
/// Wire event discriminant of [`WindowEvent::PathPicked`].
const EV_PATH_PICKED: u16 = 51;

/// Wire pointer-action discriminant of [`PointerAction::Moved`].
const PTR_MOVED: u16 = 0;
/// Wire pointer-action discriminant of [`PointerAction::Pressed`].
const PTR_PRESSED: u16 = 1;
/// Wire pointer-action discriminant of [`PointerAction::Released`].
const PTR_RELEASED: u16 = 2;
/// Wire pointer-action discriminant of [`PointerAction::Cancelled`].
const PTR_CANCELLED: u16 = 3;

/// What a routed pointer event did at its window-local position.
///
/// The type makes illegal states unrepresentable: a move and a cancel carry
/// no button, a press/release exactly one resolved button.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PointerAction {
    /// The pointer moved to the carried position.
    Moved,
    /// A button went down at the carried position.
    Pressed(PointerButtonCode),
    /// A button came up at the carried position.
    Released(PointerButtonCode),
    /// The pointer is no longer this window's: it left the window's content
    /// for another window, the window's own frame or the desktop, or the
    /// desktop took it for a surface of its own — the lock, a prompt, a menu, a
    /// drag it carries — while a press here was held. Nothing in the window is
    /// under the pointer, and whatever a press began completes nothing. The
    /// carried position is where the window last saw the pointer.
    Cancelled,
}

/// One window event the session delivers to a window's owning app.
///
/// Events are routed by the session's focus policy: only the app owning
/// the addressed window receives them, and only for windows it created.
/// Pointer positions are **window-local** pixels (origin the window's
/// top-left), already inside the window's extent when the session encodes
/// them; keyboard events reuse the one desktop [`KeyInput`] codec so the
/// key vocabulary has a single definition.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum WindowEvent {
    /// The window gained (`true`) or lost (`false`) keyboard focus.
    Focus {
        /// The window whose focus changed.
        window_id: u64,
        /// Whether the window now holds focus.
        focused: bool,
    },
    /// A key event routed to the focused window.
    Key {
        /// The focused window.
        window_id: u64,
        /// The key event, exactly as the desktop vocabulary defines it.
        key: KeyInput,
    },
    /// A pointer event at a window-local position.
    Pointer {
        /// The window under the pointer.
        window_id: u64,
        /// Window-local x, in pixels from the window's left edge.
        x: u32,
        /// Window-local y, in pixels from the window's top edge.
        y: u32,
        /// What happened at that position.
        action: PointerAction,
        /// The keyboard modifiers held when it happened, so a gesture can be
        /// qualified by one (a shift-click) without the app having to shadow
        /// the seat's modifier state from key events it may never see.
        modifiers: Modifiers,
        /// When it happened, on the monotonic clock — when the device
        /// reported it, not when the session or the app got round to it — so
        /// a stroke laid over time is laid where the pointer was.
        at_ns: u64,
    },
    /// The user asked the session to close the window (title-bar close).
    /// The app owns the decision: it saves, then issues
    /// [`WindowRequest::Close`] — the session never destroys an app's
    /// window behind its back while the app lives.
    CloseRequested {
        /// The window the user asked to close.
        window_id: u64,
    },
    /// The user made a **secondary** press on the window's title-bar close
    /// control — a distinct request the owning app interprets for itself,
    /// never a close.
    ///
    /// A primary press on the same control still means close
    /// ([`Self::CloseRequested`]); this is the alternate gesture beside
    /// it, for an app whose window has somewhere to *step back* to (a file
    /// manager going up a folder, closing only at the top). An app with no
    /// such notion ignores it, and the window stays exactly as it was: the
    /// session neither closes nor changes the window on this event, and the
    /// control's own drawn state is untouched by a secondary press.
    ///
    /// It reaches only the owning app. A window the session itself owns
    /// (the trusted picker, the greeter) has no app to tell, so a secondary
    /// press on its close control does nothing at all.
    AlternateCloseRequested {
        /// The window whose close control took the secondary press.
        window_id: u64,
    },
    /// The user chose a file in the session's trusted picker
    /// ([`WindowRequest::PickFile`]'s conclusion). `handle` is the
    /// kernel-minted one-shot delegation the app redeems with `fd_redeem`
    /// into a descriptor operated under the *session's* captured authority —
    /// the CU6 user-mediated file capability. The handle is owner-bound
    /// kernel-side, so the value is useless to any other process.
    FilePicked {
        /// The window whose pick concluded.
        window_id: u64,
        /// The `fd_redeem` handle minted to the app's task; never zero
        /// (the reserved invalid handle).
        handle: u64,
        /// Whether the descriptor it redeems may be written.
        writable: bool,
    },
    /// The user chose the folder a [`PickPurpose::Subtree`] pick hands over.
    /// `handle` is the one-shot `fd_redeem` delegation of a directory
    /// capability, owner-bound kernel-side as a file's is.
    SubtreePicked {
        /// The window whose pick concluded.
        window_id: u64,
        /// The `fd_redeem` handle minted to the app's task; never zero.
        handle: u64,
        /// Whether what lies beneath it may be changed.
        writable: bool,
    },
    /// The application's documents folder
    /// ([`WindowRequest::RequestDocumentsFolder`]): `handle` is the one-shot
    /// `fd_redeem` delegation of the directory, writable and confined beneath
    /// itself, minted to the application. Addressed to the application, as
    /// the folder is its own and no window's.
    DocumentsFolder {
        /// The `fd_redeem` handle; never zero.
        handle: u64,
    },
    /// The application's documents folder could not be granted, and why.
    DocumentsFolderRefused {
        /// Why.
        refusal: DocumentsRefusal,
    },
    /// The user dismissed the session's trusted picker without choosing
    /// ([`WindowRequest::PickFile`]'s other conclusion). No authority was
    /// delegated; the app may ask again.
    PickCancelled {
        /// The window whose pick was dismissed.
        window_id: u64,
    },
    /// The user chose a folder in the session's trusted picker (a
    /// [`PickPurpose::Folder`] pick's conclusion). `files` of its files are
    /// delegated and waiting to be taken with
    /// [`WindowRequest::TakePickedFile`]; `left_out` more were not, the
    /// pick's bound being reached. Zero files is an answer: the folder holds
    /// nothing the application opens.
    FolderPicked {
        /// The window whose pick concluded.
        window_id: u64,
        /// Files delegated, at most [`WINDOW_FOLDER_PICK_MAX`].
        files: u32,
        /// Files the application opens that were not delegated.
        left_out: u32,
    },
    /// The user chose the folder a [`PickPurpose::FolderPath`] pick names: its
    /// path waits for [`WindowRequest::TakePickedPath`].
    PathPicked {
        /// The window whose pick concluded.
        window_id: u64,
    },
    /// Where the drag a [`WindowRequest::BeginDrag`] began now is, for its
    /// application to answer with a [`WindowRequest::DragVerdict`].
    ///
    /// Addressed to the window the pointer is over when that is one of the
    /// application's own, and otherwise to the window the drag began in.
    /// Reports are numbered in the order they are made, so an answer names the
    /// one it decided.
    DragOver {
        /// The window addressed.
        window_id: u64,
        /// The report's number.
        serial: u32,
        /// Where the drag is.
        at: DragAt,
        /// Whether `Shift` is held, which asks for a move.
        shift: bool,
    },
    /// A [`WindowRequest::BeginDrag`] ended, where `site` says. The
    /// application performs the drop itself.
    DragEnded {
        /// The window the drag began in.
        window_id: u64,
        /// Where it was dropped.
        site: DropSite,
    },
    /// A document being saved through the trusted picker is held over the
    /// window at a window-local point, for its application to answer with a
    /// [`WindowRequest::SaveOfferAnswer`] whether a drop there saves it into a
    /// folder the application names. Numbered in the order the session makes
    /// them, so an answer names the one it decided.
    SaveOffered {
        /// The window the document is held over.
        window_id: u64,
        /// The offer's number.
        serial: u32,
        /// Window-local x.
        x: u32,
        /// Window-local y.
        y: u32,
    },
    /// The save offer numbered `serial` left the window, or was dropped on it
    /// at a window-local point, which the application answers once with a
    /// [`WindowRequest::SaveInto`] naming the folder there: the point is
    /// carried, so the answer depends on no offer the application missed.
    SaveOfferEnded {
        /// The window the offer was over.
        window_id: u64,
        /// The last offer made over it.
        serial: u32,
        /// Where it was dropped, `(x, y)`, or `None` when it left.
        dropped: Option<(u32, u32)>,
    },
    /// Items carried off the desktop are held over the window at a
    /// window-local point, for its application to answer with a
    /// [`WindowRequest::ItemsOfferAnswer`] what a drop there would do. They
    /// are the desktop's drag numbered `drag`, whose items
    /// [`WindowRequest::OfferedItems`] reads; `shift` asks for a move.
    ItemsOffered {
        /// The window the items are held over.
        window_id: u64,
        /// The desktop's drag.
        drag: u32,
        /// The offer's number.
        serial: u32,
        /// Window-local x.
        x: u32,
        /// Window-local y.
        y: u32,
        /// Whether `Shift` is held.
        shift: bool,
    },
    /// The items or file offer numbered `serial` left the window, or what it
    /// offered was dropped on it: items, where the application performs the
    /// drop it answered with; a file it answered it places, which arrives as
    /// an [`OpenTarget::Placed`] once the dragging application hands it over.
    ItemsOfferEnded {
        /// The window the offer was over.
        window_id: u64,
        /// The last offer made over it.
        serial: u32,
        /// Where they were dropped and what the drop does, or `None` when
        /// they left.
        dropped: Option<OfferDrop>,
    },
    /// One file another application is dragging, or one carried off the
    /// desktop, is held over the window at a window-local point, for its
    /// application to answer with a [`WindowRequest::FileOfferAnswer`] whether
    /// a drop there places it; [`WindowRequest::OfferedFile`] reads its media
    /// type, the same for every offer the drag numbered `drag` makes. Offers
    /// are numbered in the order the session makes them, so an answer names
    /// the one it decided, and ended with an [`WindowEvent::ItemsOfferEnded`];
    /// a file off the desktop is offered as an item too, under the same
    /// number, ended once for both.
    FileOffered {
        /// The window the file is held over.
        window_id: u64,
        /// The drag's number.
        drag: u32,
        /// The offer's number.
        serial: u32,
        /// Window-local x.
        x: u32,
        /// Window-local y.
        y: u32,
    },
    /// A [`WindowRequest::RenderPreview`] concluded.
    ///
    /// `outcome` says whether the granted region now holds the picture, and
    /// when it does not, whether asking again could help: so the picture
    /// shows its placeholder instead of waiting for pixels that are never
    /// coming, and is asked for again once memory allows when it was only
    /// memory that was short. The region is the caller's throughout — the
    /// session maps it for the render and lets go of it before this is
    /// delivered.
    PreviewRendered {
        /// The window that asked.
        window_id: u64,
        /// What was asked for, echoed so an answer cannot be adopted for the
        /// wrong picture.
        subject: PreviewSubject,
        /// The width the picture was rendered at, echoed for the same reason.
        width: u16,
        /// The height the picture was rendered at, echoed for the same reason.
        height: u16,
        /// Whether the region holds the picture, and if not, why not.
        outcome: PreviewOutcome,
    },
    /// The window manager minimized the window (the user pressed the
    /// title-bar minimize control, or clicked the taskbar entry): it is
    /// hidden from the workspace but still alive and still listed on the
    /// taskbar. The app may pause non-essential rendering until it is
    /// restored (a later focus/resize event); it need not, and the window
    /// manager destroys nothing behind its back.
    Minimized {
        /// The window that was minimized.
        window_id: u64,
    },
    /// The desktop stopped showing the window (`false`) without minimising
    /// it or giving its pixels back — a screensaver or the lock screen stands
    /// over the whole desktop, its display is off or gone, or another
    /// account's session has the screen — or showed it again (`true`).
    ///
    /// The window keeps its place and its pixels. Until it is shown again
    /// nobody can see a frame it presents, so it may stop drawing; what it
    /// would have drawn meanwhile it presents once shown.
    Shown {
        /// The window.
        window_id: u64,
        /// Whether it is on show.
        shown: bool,
    },
    /// The session has finished the window's presents up to `serial`
    /// ([`WindowRequest::Present`]): the desktop frame carrying it reached the
    /// screen, or the session set it aside unseen. A window's fates come in
    /// serial order, and a later serial answers for every one before it, so a
    /// run folds to the newest.
    FramePresented {
        /// The window.
        window_id: u64,
        /// The newest present finished.
        serial: u64,
        /// When, on the monotonic clock: the flip that showed the frame, or
        /// the moment it was set aside.
        at_ns: u64,
        /// Whether the window's pixels are in the frame on screen: the session
        /// then reads no frame presented before it.
        shown: bool,
    },
    /// The display has frames of its own to lend the window while it has the
    /// screen to itself, for its client's device to draw in and the display to show
    /// where they lie: they are asked for with [`WindowRequest::TakeFrames`]. A
    /// client may leave the offer be, and one it takes up may be refused.
    FramesOffered {
        /// The window.
        window_id: u64,
    },
    /// The desktop took back the frames the window was lent, those of set `set`: a
    /// present may name them no more, and the window's own lack all of the picture.
    /// What it shows stays as it was until it presents again.
    FramesTaken {
        /// The window.
        window_id: u64,
        /// The set taken back.
        set: u64,
    },
    /// The window manager changed the window's client content size — one
    /// sample of a live resize-grab, or a maximize/restore size toggle. The
    /// app re-lays-out to the new size: it allocates a fresh frame region
    /// of `width_px` × `height_px`, re-maps the window onto it
    /// ([`WindowRequest::Resize`]), and presents. The size is the client
    /// content area in pixels (the window-manager furniture is not the
    /// app's to size); it is never zero.
    ///
    /// A drag reports every sample, so content is resized with the frame
    /// rather than stretched until the button comes up. The extent is a
    /// value the window converges on, not an occurrence it must witness, so
    /// an unbroken run of them folds to the newest — in the session's
    /// hold-back when the app is behind, and in the client's own reader
    /// otherwise — and the window manager owns the geometry until the drag
    /// ends: the app lays out at the size it is told and never asks for one
    /// of its own mid-drag.
    Resized {
        /// The window whose client size changed.
        window_id: u64,
        /// New client width in pixels; never zero.
        width_px: u32,
        /// New client height in pixels; never zero.
        height_px: u32,
        /// The size state the window is now in.
        ///
        /// It rides with the extent rather than arriving as its own event
        /// because the two are one fact about the window's geometry, and
        /// two events could disagree — an app that learnt it was fullscreen
        /// before it learnt its new extent would lay out edge-to-edge at
        /// the old size. It is a value to converge on exactly as the extent
        /// is, so a run of samples still folds to the newest.
        state: WindowSizeState,
    },
    /// The session released this window's retained content pixels to
    /// reclaim memory, and needs the window presented again.
    ///
    /// The app has lost nothing: its size, title, furniture, focus and place
    /// in the stack are all untouched — only the session's mapping of its
    /// frames went away. Presenting any frame with full-window damage, its
    /// region attached again first where the session let that go, restores
    /// the window exactly as it was.
    ///
    /// A client that ignores the event is not broken: its window simply
    /// shows through to the desktop until it next presents for a reason
    /// of its own. The `tairix-window` client library answers the event
    /// on the app's behalf, so an app only handles it when it wants to
    /// genuinely re-render rather than re-send its last frame.
    RedrawRequested {
        /// The window whose content must be presented again.
        window_id: u64,
    },
    /// The session released this window's pixels *and* unmapped the frame
    /// region they were presented from, because nobody can currently see the
    /// window and the machine is short of memory.
    ///
    /// Unlike [`RedrawRequested`](Self::RedrawRequested) this is not a request
    /// to draw — the window is not visible, and drawing it now would spend the
    /// very memory the release recovered. It is permission to let go: the app
    /// may release its own frame region and whatever it renders from, and will
    /// be sent a `RedrawRequested` before the window is seen again. That is
    /// what makes a hidden window cost nothing rather than its frames — on a
    /// 4K display, a hundred megabytes.
    ///
    /// A client that ignores it keeps its own region and its window keeps
    /// working: the next present re-attaches a region as any resize does. What
    /// it must not do is assume the region it holds is still mapped by the
    /// session — a present against a released window is refused, typed, and the
    /// `tairix-window` client library re-attaches on the next paint.
    ContentReleased {
        /// The window whose frame region the session let go.
        window_id: u64,
    },
    /// The wheel turned over the window's client area while the window owns
    /// its own content scrolling (it exposes no window-manager root
    /// viewport). Both deltas are in scroll units,
    /// [`SCROLL_UNITS_PER_DETENT`](crate::driver::input::SCROLL_UNITS_PER_DETENT)
    /// to a detent, already accelerated by the seat: positive `dx` toward the
    /// logical end, positive `dy` downward (the `evdev` orientation).
    Scrolled {
        /// The window the pointer was over when the wheel turned.
        window_id: u64,
        /// Window-local x of the pointer, in pixels from the left edge.
        x: u32,
        /// Window-local y of the pointer, in pixels from the top edge.
        y: u32,
        /// Signed horizontal scroll, in scroll units.
        dx: i32,
        /// Signed vertical scroll, in scroll units.
        dy: i32,
        /// The keyboard modifiers held, so a wheel can be qualified by one
        /// (Ctrl to zoom) without the app shadowing the seat's modifier state.
        modifiers: Modifiers,
    },
    /// The user or the window manager moved top-level window `window_id`
    /// `dx` across and `dy` down in physical pixels: of its owner's own
    /// [`WindowRequest::PlaceWindow`] or [`WindowRequest::MoveWindow`], only
    /// how far from where it asked the window went.
    Moved {
        /// The window moved.
        window_id: u64,
        /// The distance across, rightwards.
        dx: i32,
        /// The distance down.
        dy: i32,
        /// The user has hold of it still, moving or resizing it, so a move
        /// of its owner's own is refused. It is told once more when they let
        /// go, however far that moved it.
        held: bool,
    },
    /// Where top-level window `window_id` stands among its owner's own
    /// top-level windows changed. Every change is told, so the latest report
    /// of each window says where it stands; another application's windows
    /// are never counted.
    Restacked {
        /// The window.
        window_id: u64,
        /// How many of its owner's top-level windows stand in front of it.
        depth: u32,
        /// It was itself put somewhere — by the user, the window manager or
        /// its owner — rather than its owner's other windows moving around
        /// it.
        moved: bool,
    },
    /// The user asked window `window_id`'s scroll bar along `axis` for
    /// `request`. The window scrolls by restating its bars
    /// ([`WindowRequest::SetScrollBars`]), or stays where it is.
    ScrollRequested {
        /// The window.
        window_id: u64,
        /// Which bar.
        axis: ScrollAxis,
        /// What was asked.
        request: ScrollRequest,
    },
    /// The pointer locked to the window ([`WindowRequest::LockPointer`])
    /// moved: its displacement in the device's own counts, unscaled and
    /// unbounded by the screen, and no place, since the pointer stays put.
    PointerMotion {
        /// The window the pointer is locked to.
        window_id: u64,
        /// Rightward displacement.
        dx: i32,
        /// Downward displacement.
        dy: i32,
        /// The keyboard modifiers held.
        modifiers: Modifiers,
        /// When the device reported it, on the monotonic clock.
        at_ns: u64,
    },
    /// The pointer was locked to the window (`true`) or let go (`false`): the
    /// answer to a granted [`WindowRequest::LockPointer`], and word of a lock
    /// the desktop ended itself.
    PointerLock {
        /// The window the lock was of.
        window_id: u64,
        /// Whether the pointer is now locked to it.
        locked: bool,
    },
    /// Fingers on a touch surface pinched over the window's client area: a
    /// zoom about `(x, y)`. Every step of one pinch goes to the window it
    /// began over, its place clamped into the client.
    Pinch {
        /// The window the pinch began over.
        window_id: u64,
        /// Window-local x of the pinch, in pixels from the left edge.
        x: u32,
        /// Window-local y of the pinch, in pixels from the top edge.
        y: u32,
        /// Where the pinch is in its life.
        phase: PinchPhase,
        /// The fingers' spread relative to when the pinch began, in 16.16
        /// fixed point ([`PINCH_SCALE_ONE`](crate::touch::PINCH_SCALE_ONE)
        /// unchanged); never zero. A zoom is the zoom it began at times the
        /// scale.
        scale: u32,
        /// The keyboard modifiers held.
        modifiers: Modifiers,
    },
    /// A primary click landed on the application's icon-bar slot and the
    /// click was the application's to handle ([`AppBar::click`]).
    ///
    /// Addressed to the **application**, not to a window: an application
    /// that declared [`AppBarClick::RaiseOrOpen`] is told only when it has
    /// no window, and one that declared [`AppBarClick::Open`] may have
    /// none, so there is no window to address it to. The application
    /// decides what the click means.
    AppBarDefault,
    /// The user chose a row of the application's own icon-bar menu.
    ///
    /// Addressed to the application for the same reason as
    /// [`Self::AppBarDefault`]. The id is the one the application gave the
    /// row; the session never interprets it, and never sends an id the
    /// declaration did not carry.
    AppBarMenu {
        /// The chosen row's application-chosen id.
        item: AppMenuItemId,
        /// The [`AppBar::revision`] of the declaration the row was chosen
        /// from — the one the menu opened from, or the one that last restated
        /// it — which `item` is resolved against.
        revision: u32,
    },
    /// The user committed the quick-entry field of the application's own
    /// icon-bar menu row `item`. The text is pulled with
    /// [`WindowRequest::TakeAppBarText`] naming the same row and revision, as
    /// [`MenuOutcome::Entered`]'s is with [`WindowRequest::TakeMenuText`].
    AppBarEntered {
        /// The committed row's application-chosen id.
        item: AppMenuItemId,
        /// The [`AppBar::revision`] of the declaration the row was committed
        /// from.
        revision: u32,
    },
    /// The user pressed the application's own hosted slot `slot_id`
    /// ([`WindowRequest::SetHostedSlot`]): what the guest makes of it is the
    /// host's to say.
    HostedSlotPressed {
        /// The slot.
        slot_id: u64,
        /// The button.
        press: SlotPress,
        /// The [`HostedSlot::revision`] of the declaration it was pressed
        /// under.
        revision: u32,
    },
    /// What a [`Self::Pointer`] is, for the press a guest's drag is carried
    /// from ([`WindowRequest::CarryHostedDrag`]): where the pointer is though
    /// it is past the window's edges, and what of the application's own is
    /// under it there. The press let go ends the drag; one the desktop takes
    /// the pointer from is told as any press is, a [`Self::Pointer`]
    /// cancelled.
    HostedDrag {
        /// The window the drag began in.
        window_id: u64,
        /// Where the pointer is.
        at: DragSpot,
        /// What it is over.
        over: HostedDragOver,
        /// What it did.
        action: PointerAction,
        /// The keyboard modifiers held when it did.
        modifiers: Modifiers,
    },
    /// The whole answer to one accepted [`WindowRequest::OpenMenu`],
    /// delivered **exactly once**.
    ///
    /// `open_id` is the id that open's reply carried. It is what makes an
    /// answer unmistakable: ids are minted per open and never reused, so an
    /// application that asked again while a previous answer was still in its
    /// mailbox can tell the two apart instead of reading one gesture's
    /// dismissal as the next one's.
    ///
    /// A `Refused` outcome is not a failure to handle — it says the desktop
    /// could not bring a chain up, and the application reports it and
    /// carries on. It never draws a menu of its own instead.
    MenuClosed {
        /// What the chain belonged to: one of the application's windows, or
        /// one of its hosted slots.
        owner: MenuOwner,
        /// The open this answers, from its reply; never zero.
        open_id: u64,
        /// The [`WindowRequest::RestateMenu::revision`] of the rows the chain
        /// showed as it closed — [`MENU_OPEN_REVISION`] for the open's own —
        /// which a chosen or committed row is resolved against.
        revision: u32,
        /// What became of the chain.
        outcome: MenuOutcome,
    },
    /// A repeatable row of the chain opened as `open_id` was chosen with a
    /// secondary click ([`AppMenuItem::repeatable`]), and the chain is still
    /// up.
    ///
    /// Not an answer: the open's one [`Self::MenuClosed`] is still owed, and
    /// any number of these may come before it. The application does what the
    /// row says, as it would for [`MenuOutcome::Chosen`], and restates the
    /// rows it changed with [`WindowRequest::RestateMenu`].
    MenuChosen {
        /// What the chain belongs to.
        owner: MenuOwner,
        /// The open whose row was chosen, from its reply; never zero.
        open_id: u64,
        /// The [`WindowRequest::RestateMenu::revision`] of the rows `item`
        /// was chosen from, [`MENU_OPEN_REVISION`] for the open's own.
        revision: u32,
        /// The chosen row's application-chosen id.
        item: AppMenuItemId,
    },
    /// The pointer reached row `item` of the chain opened as `open_id`, whose
    /// child its owner gives ([`AppMenuItem::giving_its_child`]): the owner
    /// answers with [`WindowRequest::GiveMenuChild`] while the row still
    /// wants it. Not an answer — the open's one [`Self::MenuClosed`] is still
    /// owed — and an owner that gives nothing leaves the row childless.
    MenuChildWanted {
        /// What the chain belongs to.
        owner: MenuOwner,
        /// The open the row is in, from its reply; never zero.
        open_id: u64,
        /// The revision of the rows `item` is on, [`MENU_OPEN_REVISION`] for
        /// the open's own.
        revision: u32,
        /// The row.
        item: AppMenuItemId,
    },
    /// The child given to row `item` of the chain opened as `open_id` is
    /// shown no longer — the user went to another row — so a window given as
    /// it is the owner's own again, out of sight.
    MenuChildLeft {
        /// What the chain belongs to.
        owner: MenuOwner,
        /// The open the row is in, from its reply; never zero.
        open_id: u64,
        /// The revision of the rows `item` is on.
        revision: u32,
        /// The row.
        item: AppMenuItemId,
    },
    /// The whole answer to one accepted [`WindowRequest::OpenAlert`],
    /// delivered **exactly once** to the endpoint the open named.
    ///
    /// Application-scoped: an alert belongs to the application that raised
    /// it, whether or not it held one of its windows.
    AlertClosed {
        /// The alert this answers, from its open's reply; never zero.
        alert_id: u64,
        /// How it ended.
        outcome: AlertOutcome,
    },
    /// The whole answer to one accepted [`WindowRequest::Authorise`],
    /// delivered **exactly once** to the window that asked, or to the
    /// application's icon-bar route for a task its slot asked for.
    Authorised {
        /// The window the task was asked for, or `None` for the slot's.
        window_id: Option<u64>,
        /// What became of it.
        outcome: AuthorisedOutcome,
    },
    /// At least one target is queued for this **application** to open.
    ///
    /// A **wake**, not the target: the application answers by pulling with
    /// [`WindowRequest::TakeOpenTarget`] until the queue is empty. Every
    /// event pays the widest event's width, and a path is far wider than one
    /// — so the wake is what crosses in the event and the target is pulled.
    ///
    /// Application-scoped, like the icon-bar events, because the instance a
    /// hand-over most needs to reach is the one with no window open: a
    /// single-instance viewer resident on the icon bar has no window to
    /// address, and a window-scoped wake would leave it unreachable. The
    /// desktop delivers this when a user (or a launcher) opens something a
    /// live instance of the bundle should take, rather than a second process
    /// starting.
    ///
    /// More than one target may be queued and this event may arrive once for
    /// several, or again while the application is still draining, so an
    /// application drains in a loop rather than assuming one event is one
    /// target.
    OpenRequested,
    /// The desktop terrain a layer surface sees has changed: a window
    /// moved, resized, opened, closed, or changed stacking or visibility.
    ///
    /// The event carries a `generation` rather than the terrain itself, so
    /// a burst of window movement costs one small event and the holder
    /// pulls the answer once with [`WindowRequest::TakeTerrain`] when it
    /// is ready to use it. A holder that never pulls is told nothing and
    /// costs the session nothing.
    TerrainChanged {
        /// The layer surface this addresses.
        window_id: u64,
        /// Monotonic counter of terrain changes; a pull answers the state
        /// at or after the generation that prompted it.
        generation: u64,
    },
    /// Where the pointer is on screen, for a layer surface that is placed
    /// in screen coordinates and so cannot read a window-local position.
    ///
    /// Position only: no buttons, no modifiers, no timestamp, and nothing
    /// about the window under it. A press *on* the surface arrives as an
    /// ordinary [`Self::Pointer`] event with a surface-local position like
    /// any window's, so this feed never needs to carry a click.
    ///
    /// Coalesced to at most one per composited frame and sent only when the
    /// pointer actually moved, so a fast drag costs one event per frame
    /// rather than one per input sample. It stops entirely while the
    /// session shows a trusted surface, so a holder cannot watch the
    /// pointer over a credential prompt.
    LayerPointer {
        /// The layer surface this addresses.
        window_id: u64,
        /// Pointer position in physical screen pixels.
        x: i32,
        /// Pointer position in physical screen pixels.
        y: i32,
    },
    /// The user is moving a tool window ([`WindowRequest::CreateTool`]) by
    /// its band, and the pointer is `over` its parent or elsewhere: one per
    /// move sample, the last with `ended` once the button comes up.
    ///
    /// Relative to the parent and nothing else, so an application can dock
    /// a palette dragged back over its window without being told where
    /// anything is on screen. A run of samples folds to the newest; the end
    /// of a move is never dropped.
    ToolMoved {
        /// The tool window being moved.
        window_id: u64,
        /// Where the pointer is.
        over: ToolOver,
        /// The move is over: this is where it was let go.
        ended: bool,
    },
}

impl WindowEvent {
    /// Encoded size on the wire: magic (4), version (2), kind (2), window
    /// id (8), and a 24-byte event block whose unused tail must be zero
    /// (the embedded [`KeyInput`] record is the widest).
    pub const WIRE_LEN: usize = 40;

    /// Write a [`Self::FramePresented`]'s block into the already-headed frame
    /// `out`: the serial, the moment and whether it is shown. A no-op for any
    /// other event.
    fn write_frame_presented(&self, out: &mut [u8; Self::WIRE_LEN]) {
        let Self::FramePresented {
            serial,
            at_ns,
            shown,
            ..
        } = *self
        else {
            return;
        };
        put_u16(out, 6, EV_FRAME_PRESENTED);
        put_u64(out, 16, serial);
        put_u64(out, 24, at_ns);
        out[32] = u8::from(shown);
    }

    /// Write a [`Self::Resized`]'s block into the already-headed frame
    /// `out`. A no-op for any other event.
    fn write_resized(&self, out: &mut [u8; Self::WIRE_LEN]) {
        let Self::Resized {
            width_px,
            height_px,
            state,
            ..
        } = *self
        else {
            return;
        };
        put_u16(out, 6, EV_RESIZED);
        put_u32(out, 16, width_px);
        put_u32(out, 20, height_px);
        out[24] = state.wire();
    }

    /// Write a [`Self::Pointer`]'s block into the already-headed frame `out`:
    /// the place, the action and its button, the modifiers, and when the
    /// device reported it. A no-op for any other event.
    fn write_pointer(&self, out: &mut [u8; Self::WIRE_LEN]) {
        let Self::Pointer {
            x,
            y,
            action,
            modifiers,
            at_ns,
            ..
        } = *self
        else {
            return;
        };
        put_u16(out, 6, EV_POINTER);
        put_u32(out, 16, x);
        put_u32(out, 20, y);
        write_pointer_action(out, 24, action);
        put_u16(out, 28, modifiers.to_bits());
        put_u64(out, 32, at_ns);
    }

    /// Write a [`Self::PointerMotion`]'s, a [`Self::PointerLock`]'s or a
    /// [`Self::Shown`]'s block into the already-headed frame `out`. A no-op
    /// for any other event.
    fn write_locked(&self, out: &mut [u8; Self::WIRE_LEN]) {
        match *self {
            Self::PointerMotion {
                dx,
                dy,
                modifiers,
                at_ns,
                ..
            } => {
                put_u16(out, 6, EV_POINTER_MOTION);
                put_i32(out, 16, dx);
                put_i32(out, 20, dy);
                put_u16(out, POINTER_MOTION_MODIFIERS_OFFSET, modifiers.to_bits());
                put_u64(out, POINTER_MOTION_TIME_OFFSET, at_ns);
            }
            Self::PointerLock { locked, .. } => {
                put_u16(out, 6, EV_POINTER_LOCK);
                out[16] = u8::from(locked);
            }
            Self::Shown { shown, .. } => {
                put_u16(out, 6, EV_SHOWN);
                out[16] = u8::from(shown);
            }
            _ => {}
        }
    }

    /// Write a [`Self::Scrolled`]'s block into the already-headed frame `out`:
    /// the place, the two deltas, and the modifiers. A no-op for any other
    /// event.
    fn write_scrolled(&self, out: &mut [u8; Self::WIRE_LEN]) {
        let Self::Scrolled {
            x,
            y,
            dx,
            dy,
            modifiers,
            ..
        } = *self
        else {
            return;
        };
        put_u16(out, 6, EV_SCROLLED);
        put_u32(out, 16, x);
        put_u32(out, 20, y);
        put_i32(out, 24, dx);
        put_i32(out, 28, dy);
        put_u16(out, SCROLLED_MODIFIERS_OFFSET, modifiers.to_bits());
    }

    /// Write a [`Self::Pinch`]'s block into the already-headed frame `out`:
    /// the place, the scale, the phase and the modifiers. A no-op for any
    /// other event.
    fn write_pinch(&self, out: &mut [u8; Self::WIRE_LEN]) {
        let Self::Pinch {
            x,
            y,
            phase,
            scale,
            modifiers,
            ..
        } = *self
        else {
            return;
        };
        put_u16(out, 6, EV_PINCH);
        put_u32(out, 16, x);
        put_u32(out, 20, y);
        put_u32(out, 24, scale);
        out[PINCH_PHASE_OFFSET] = phase.code();
        put_u16(out, PINCH_MODIFIERS_OFFSET, modifiers.to_bits());
    }

    /// Write a [`Self::PreviewRendered`]'s block into the already-headed
    /// frame `out`: the subject, the size, and whether it rendered. A no-op
    /// for any other event.
    fn write_preview_render(&self, out: &mut [u8; Self::WIRE_LEN]) {
        let Self::PreviewRendered {
            subject,
            width,
            height,
            outcome,
            ..
        } = *self
        else {
            return;
        };
        put_u16(out, 6, EV_PREVIEW_RENDERED);
        subject.write_to(out, PREVIEW_EVENT_SUBJECT_OFFSET);
        put_u16(out, PREVIEW_EVENT_SIZE_OFFSET, width);
        put_u16(out, PREVIEW_EVENT_SIZE_OFFSET + 2, height);
        out[PREVIEW_EVENT_OUTCOME_OFFSET] = outcome.to_wire();
    }

    /// What this event says of whether its window is on show: `Some(false)`
    /// once it is minimised, its content released or the desktop covered,
    /// `Some(true)` once the desktop shows it again — focus gained, a new
    /// size, its pixels asked for, or the desktop uncovered — and `None` for
    /// an event that says neither. Motion only an onlooker would see waits on
    /// it.
    #[must_use]
    pub const fn on_show(&self) -> Option<bool> {
        match self {
            Self::Minimized { .. } | Self::ContentReleased { .. } => Some(false),
            Self::Focus { focused: true, .. }
            | Self::Resized { .. }
            | Self::RedrawRequested { .. } => Some(true),
            Self::Shown { shown, .. } => Some(*shown),
            _ => None,
        }
    }

    /// What the pointer did in the window addressed: a [`Self::Pointer`]'s, or
    /// a [`Self::HostedDrag`]'s, which is the same press past its edges.
    #[must_use]
    pub const fn pointer_action(&self) -> Option<PointerAction> {
        match *self {
            Self::Pointer { action, .. } | Self::HostedDrag { action, .. } => Some(action),
            _ => None,
        }
    }

    /// The window this event addresses, or `None` for an event addressed
    /// to the whole application rather than to one of its windows, which an
    /// application with no window open still receives.
    #[must_use]
    pub const fn window_id(&self) -> Option<u64> {
        match *self {
            Self::Focus { window_id, .. }
            | Self::Key { window_id, .. }
            | Self::Pointer { window_id, .. }
            | Self::HostedDrag { window_id, .. }
            | Self::CloseRequested { window_id }
            | Self::AlternateCloseRequested { window_id }
            | Self::FilePicked { window_id, .. }
            | Self::SubtreePicked { window_id, .. }
            | Self::PickCancelled { window_id }
            | Self::FolderPicked { window_id, .. }
            | Self::PathPicked { window_id }
            | Self::DragOver { window_id, .. }
            | Self::DragEnded { window_id, .. }
            | Self::SaveOffered { window_id, .. }
            | Self::SaveOfferEnded { window_id, .. }
            | Self::ItemsOffered { window_id, .. }
            | Self::ItemsOfferEnded { window_id, .. }
            | Self::FileOffered { window_id, .. }
            | Self::PreviewRendered { window_id, .. }
            | Self::Minimized { window_id }
            | Self::Resized { window_id, .. }
            | Self::RedrawRequested { window_id }
            | Self::ContentReleased { window_id }
            | Self::Scrolled { window_id, .. }
            | Self::Pinch { window_id, .. }
            | Self::PointerMotion { window_id, .. }
            | Self::Moved { window_id, .. }
            | Self::Restacked { window_id, .. }
            | Self::ScrollRequested { window_id, .. }
            | Self::PointerLock { window_id, .. }
            | Self::Shown { window_id, .. }
            | Self::FramePresented { window_id, .. }
            | Self::FramesOffered { window_id }
            | Self::FramesTaken { window_id, .. }
            | Self::TerrainChanged { window_id, .. }
            | Self::LayerPointer { window_id, .. }
            | Self::ToolMoved { window_id, .. } => Some(window_id),
            Self::MenuClosed { owner, .. }
            | Self::MenuChosen { owner, .. }
            | Self::MenuChildWanted { owner, .. }
            | Self::MenuChildLeft { owner, .. } => owner.window(),
            Self::Authorised { window_id, .. } => window_id,
            Self::AppBarDefault
            | Self::AppBarMenu { .. }
            | Self::AppBarEntered { .. }
            | Self::HostedSlotPressed { .. }
            | Self::OpenRequested
            | Self::DocumentsFolder { .. }
            | Self::DocumentsFolderRefused { .. }
            | Self::AlertClosed { .. } => None,
        }
    }

    /// Write an icon-bar event into the already-headed frame `out`.
    fn write_app_bar(&self, out: &mut [u8; Self::WIRE_LEN]) {
        let (kind, answer) = match *self {
            Self::AppBarMenu { item, revision } => (EV_APP_BAR_MENU, Some((item, revision))),
            Self::AppBarEntered { item, revision } => (EV_APP_BAR_ENTERED, Some((item, revision))),
            _ => (EV_APP_BAR_DEFAULT, None),
        };
        put_u16(out, 6, kind);
        if let Some((item, revision)) = answer {
            put_u16(out, 16, item.get());
            put_u32(out, 18, revision);
        }
    }

    /// Write a pick's conclusion into the already-headed frame `out`.
    fn write_pick(&self, out: &mut [u8; Self::WIRE_LEN]) {
        match *self {
            Self::FilePicked {
                handle, writable, ..
            } => {
                put_u16(out, 6, EV_FILE_PICKED);
                put_u64(out, 16, handle);
                out[24] = u8::from(writable);
            }
            Self::SubtreePicked {
                handle, writable, ..
            } => {
                put_u16(out, 6, EV_SUBTREE_PICKED);
                put_u64(out, 16, handle);
                out[24] = u8::from(writable);
            }
            Self::FolderPicked {
                files, left_out, ..
            } => {
                put_u16(out, 6, EV_FOLDER_PICKED);
                put_u32(out, 16, files);
                put_u32(out, 20, left_out);
            }
            _ => {}
        }
    }

    /// Encode `self` little-endian.
    #[must_use]
    pub fn to_le_bytes(&self) -> [u8; Self::WIRE_LEN] {
        let mut out = [0u8; Self::WIRE_LEN];
        put_u32(&mut out, 0, WINDOW_EVENT_MAGIC);
        put_u16(&mut out, 4, WINDOW_VERSION_V1);
        put_u64(&mut out, 8, self.window_id().unwrap_or(0));
        match *self {
            Self::Focus { focused, .. } => {
                put_u16(&mut out, 6, EV_FOCUS);
                out[16] = u8::from(focused);
            }
            Self::DragOver {
                serial, at, shift, ..
            } => write_drag_over(&mut out, serial, at, shift),
            Self::DragEnded { site, .. } => write_drop_site(&mut out, site),
            Self::SaveOffered { serial, x, y, .. } => {
                write_point_offer(&mut out, EV_SAVE_OFFERED, serial, (x, y));
            }
            Self::FileOffered {
                drag, serial, x, y, ..
            } => {
                write_point_offer(&mut out, EV_FILE_OFFERED, serial, (x, y));
                put_u32(&mut out, ITEMS_EVENT_DRAG_OFFSET, drag);
            }
            Self::SaveOfferEnded {
                serial, dropped, ..
            } => write_offer_end(&mut out, EV_SAVE_OFFER_ENDED, serial, dropped),
            Self::ItemsOffered { .. } => self.write_items_offered(&mut out),
            Self::ItemsOfferEnded {
                serial, dropped, ..
            } => {
                let at = dropped.map(|drop| (drop.x, drop.y));
                write_offer_end(&mut out, EV_ITEMS_OFFER_ENDED, serial, at);
                if let Some(drop) = dropped {
                    out[OFFER_END_OPERATION_OFFSET] = drop.operation.to_wire();
                }
            }
            Self::ToolMoved { over, ended, .. } => write_tool_moved(&mut out, over, ended),
            Self::Key { key, .. } => {
                put_u16(&mut out, 6, EV_KEY);
                out[16..16 + KeyInput::WIRE_LEN].copy_from_slice(&key.to_le_bytes());
            }
            Self::Pointer { .. } => self.write_pointer(&mut out),
            Self::PointerMotion { .. } | Self::PointerLock { .. } | Self::Shown { .. } => {
                self.write_locked(&mut out);
            }
            Self::Moved { .. } | Self::Restacked { .. } | Self::ScrollRequested { .. } => {
                self.write_placement(&mut out);
            }
            Self::CloseRequested { .. }
            | Self::AlternateCloseRequested { .. }
            | Self::PickCancelled { .. }
            | Self::PathPicked { .. }
            | Self::Minimized { .. }
            | Self::RedrawRequested { .. }
            | Self::ContentReleased { .. } => self.write_id_only(&mut out),
            Self::FilePicked { .. } | Self::SubtreePicked { .. } | Self::FolderPicked { .. } => {
                self.write_pick(&mut out);
            }
            Self::DocumentsFolder { handle } => {
                put_u16(&mut out, 6, EV_DOCUMENTS_FOLDER);
                put_u64(&mut out, 16, handle);
            }
            Self::DocumentsFolderRefused { refusal } => {
                put_u16(&mut out, 6, EV_DOCUMENTS_FOLDER_REFUSED);
                out[16] = refusal.to_wire();
            }
            Self::PreviewRendered { .. } => self.write_preview_render(&mut out),
            Self::Scrolled { .. } => self.write_scrolled(&mut out),
            Self::Pinch { .. } => self.write_pinch(&mut out),
            Self::TerrainChanged { .. } | Self::LayerPointer { .. } => {
                self.write_layer_feed(&mut out);
            }
            Self::Resized { .. } => self.write_resized(&mut out),
            Self::FramePresented { .. } => self.write_frame_presented(&mut out),
            Self::OpenRequested { .. } => {
                put_u16(&mut out, 6, EV_OPEN_REQUESTED);
            }
            Self::AppBarDefault | Self::AppBarMenu { .. } | Self::AppBarEntered { .. } => {
                self.write_app_bar(&mut out);
            }
            Self::HostedSlotPressed { .. } => hosted::write_pressed(self, &mut out),
            Self::HostedDrag { .. } => guestdrag::write_event(self, &mut out),
            Self::FramesOffered { .. } | Self::FramesTaken { .. } => {
                lent::write_event(self, &mut out);
            }
            Self::MenuClosed { .. }
            | Self::MenuChosen { .. }
            | Self::MenuChildWanted { .. }
            | Self::MenuChildLeft { .. } => chain::write_event(self, &mut out),
            Self::AlertClosed { alert_id, outcome } => {
                put_u16(&mut out, 6, EV_ALERT_CLOSED);
                put_u64(&mut out, 16, alert_id);
                alert::write_outcome(&mut out, outcome);
            }
            Self::Authorised { outcome, .. } => {
                put_u16(&mut out, 6, EV_AUTHORISED);
                task::write_outcome(&mut out, outcome);
            }
        }
        out
    }

    /// Write an event whose whole payload is its window id — the encoding
    /// half of [`read_id_only_event`] — into the already-headed frame `out`.
    /// A no-op for any other event.
    fn write_id_only(&self, out: &mut [u8; Self::WIRE_LEN]) {
        let kind = match self {
            Self::CloseRequested { .. } => EV_CLOSE_REQUESTED,
            Self::AlternateCloseRequested { .. } => EV_ALTERNATE_CLOSE_REQUESTED,
            Self::PickCancelled { .. } => EV_PICK_CANCELLED,
            Self::PathPicked { .. } => EV_PATH_PICKED,
            Self::Minimized { .. } => EV_MINIMIZED,
            Self::RedrawRequested { .. } => EV_REDRAW_REQUESTED,
            Self::ContentReleased { .. } => EV_CONTENT_RELEASED,
            _ => return,
        };
        put_u16(out, 6, kind);
    }

    /// Write a move's or a restack's own operand block into the
    /// already-headed frame `out`. A no-op for any other event.
    fn write_placement(&self, out: &mut [u8; Self::WIRE_LEN]) {
        match *self {
            Self::Moved { dx, dy, held, .. } => {
                put_u16(out, 6, EV_MOVED);
                put_i32(out, 16, dx);
                put_i32(out, 20, dy);
                out[24] = u8::from(held);
            }
            Self::Restacked { depth, moved, .. } => {
                put_u16(out, 6, EV_RESTACKED);
                put_u32(out, 16, depth);
                out[20] = u8::from(moved);
            }
            Self::ScrollRequested { axis, request, .. } => {
                put_u16(out, 6, EV_SCROLL_REQUESTED);
                out[16] = axis.wire();
                let (kind, offset) = request.wire();
                out[17] = kind;
                put_u64(out, 24, offset);
            }
            _ => {}
        }
    }

    /// Write a layer-feed event's own operand block into the already-headed
    /// frame `out`. A no-op for any other event.
    fn write_layer_feed(&self, out: &mut [u8; Self::WIRE_LEN]) {
        match *self {
            Self::TerrainChanged { generation, .. } => {
                put_u16(out, 6, EV_TERRAIN_CHANGED);
                put_u64(out, 16, generation);
            }
            Self::LayerPointer { x, y, .. } => {
                put_u16(out, 6, EV_LAYER_POINTER);
                put_i32(out, 16, x);
                put_i32(out, 20, y);
            }
            _ => {}
        }
    }

    /// Decode from `bytes`, failing closed on any malformed input.
    ///
    /// # Errors
    ///
    /// * [`Errno::BufferTooSmall`] — `bytes` cannot hold a whole event.
    /// * [`Errno::BadMagic`] — wrong magic, a dirty reserved tail, a
    ///   malformed embedded key record, or a save offer's end stating a drop
    ///   point while saying nothing was dropped.
    /// * [`Errno::AbiVersionUnsupported`] — not `window-v1`.
    /// * [`Errno::OutOfRange`] — an event kind, focus flag, pointer
    ///   action, button, menu outcome, refusal reason, or a save offer's end's
    ///   dropped flag outside the closed set, a zero window id on a
    ///   window-scoped event, a non-zero one on an application-scoped event,
    ///   a zero menu row or open id, or a menu outcome stating a field its own
    ///   case does not carry.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Errno> {
        if bytes.len() < Self::WIRE_LEN {
            return Err(Errno::BufferTooSmall);
        }
        if read_u32(bytes, 0) != WINDOW_EVENT_MAGIC {
            return Err(Errno::BadMagic);
        }
        if read_u16(bytes, 4) != WINDOW_VERSION_V1 {
            return Err(Errno::AbiVersionUnsupported);
        }
        let kind = read_u16(bytes, 6);
        if let Some(event) = chain::read_event(kind, bytes) {
            return event;
        }
        if let Some(event) = read_app_scoped_event(kind, bytes) {
            return event;
        }
        // Addressed to a window, or to the application where its icon-bar
        // slot asked.
        if kind == EV_AUTHORISED {
            event_reserved_zero(bytes, task::AUTHORISED_WIRE_END)?;
            let window_id = read_u64(bytes, 8);
            return Ok(Self::Authorised {
                window_id: (window_id != 0).then_some(window_id),
                outcome: task::read_outcome(bytes)?,
            });
        }
        let window_id = nonzero_id(read_u64(bytes, 8))?;
        if let Some(event) = read_id_only_event(kind, window_id, bytes) {
            return event;
        }
        match kind {
            EV_FOCUS => {
                event_reserved_zero(bytes, 17)?;
                Ok(Self::Focus {
                    window_id,
                    focused: flag_at(bytes, 16)?,
                })
            }
            EV_DRAG_OVER => read_drag_over(window_id, bytes),
            EV_TOOL_MOVED => read_tool_moved(window_id, bytes),
            EV_DRAG_ENDED => Ok(Self::DragEnded {
                window_id,
                site: read_drop_site(bytes)?,
            }),
            EV_SAVE_OFFERED | EV_SAVE_OFFER_ENDED => read_save_offer_event(kind, window_id, bytes),
            EV_ITEMS_OFFERED => read_items_offered(window_id, bytes),
            EV_ITEMS_OFFER_ENDED => read_items_offer_end(window_id, bytes),
            EV_FILE_OFFERED => read_file_offered(window_id, bytes),
            EV_KEY => {
                event_reserved_zero(bytes, 16 + KeyInput::WIRE_LEN)?;
                let key = KeyInput::from_bytes(&bytes[16..16 + KeyInput::WIRE_LEN])?;
                Ok(Self::Key { window_id, key })
            }
            EV_POINTER => read_pointer_event(window_id, bytes),
            guestdrag::EV_HOSTED_DRAG => guestdrag::read_event(window_id, bytes),
            lent::EV_FRAMES_OFFERED | lent::EV_FRAMES_TAKEN => {
                lent::read_event(kind, window_id, bytes)
            }
            EV_POINTER_MOTION => read_pointer_motion(window_id, bytes),
            EV_MOVED => read_moved(window_id, bytes),
            EV_RESTACKED => read_restacked(window_id, bytes),
            EV_SCROLL_REQUESTED => read_scroll_requested(window_id, bytes),
            EV_POINTER_LOCK | EV_SHOWN => read_flag_event(kind, window_id, bytes),
            EV_FRAME_PRESENTED => read_frame_presented(window_id, bytes),
            EV_FILE_PICKED | EV_SUBTREE_PICKED | EV_FOLDER_PICKED => {
                read_pick_event(kind, window_id, bytes)
            }
            EV_PREVIEW_RENDERED => read_preview_render_event(window_id, bytes),
            EV_SCROLLED => read_scrolled_event(window_id, bytes),
            EV_PINCH => read_pinch_event(window_id, bytes),
            EV_TERRAIN_CHANGED => {
                event_reserved_zero(bytes, 24)?;
                Ok(Self::TerrainChanged {
                    window_id,
                    generation: read_u64(bytes, 16),
                })
            }
            EV_LAYER_POINTER => {
                event_reserved_zero(bytes, 24)?;
                Ok(Self::LayerPointer {
                    window_id,
                    x: read_i32(bytes, 16),
                    y: read_i32(bytes, 20),
                })
            }
            EV_RESIZED => read_resized(window_id, bytes),
            _ => Err(Errno::OutOfRange),
        }
    }
}

/// Write how a menu ended, `outcome`, into the frame `out` its close is
/// written in.
fn write_menu_outcome(out: &mut [u8; WindowEvent::WIRE_LEN], outcome: MenuOutcome) {
    let (kind, item, refusal) = match outcome {
        MenuOutcome::Chosen(item) => (MENU_OUTCOME_CHOSEN, item.get(), 0),
        MenuOutcome::Entered(entry) => (MENU_OUTCOME_ENTERED, entry.get(), 0),
        MenuOutcome::Dismissed => (MENU_OUTCOME_DISMISSED, 0, 0),
        MenuOutcome::Refused(refusal) => (MENU_OUTCOME_REFUSED, 0, refusal.as_u16()),
    };
    put_u16(out, MENU_CLOSED_OUTCOME_OFFSET, kind);
    put_u16(out, MENU_CLOSED_ITEM_OFFSET, item);
    put_u16(out, MENU_CLOSED_REFUSAL_OFFSET, refusal);
}

/// Decode a resize of window `window_id`: a size of no width or height is
/// none.
fn read_resized(window_id: u64, bytes: &[u8]) -> Result<WindowEvent, Errno> {
    event_reserved_zero(bytes, 25)?;
    let width_px = read_u32(bytes, 16);
    let height_px = read_u32(bytes, 20);
    if width_px == 0 || height_px == 0 {
        return Err(Errno::LengthOutOfRange);
    }
    Ok(WindowEvent::Resized {
        window_id,
        width_px,
        height_px,
        state: WindowSizeState::from_wire(bytes[24])?,
    })
}

/// Decode a documents-folder answer: the folder's delegation, never handle
/// zero, or why it was refused.
fn read_documents_event(kind: u16, bytes: &[u8]) -> Result<WindowEvent, Errno> {
    if kind == EV_DOCUMENTS_FOLDER_REFUSED {
        event_reserved_zero(bytes, 17)?;
        return Ok(WindowEvent::DocumentsFolderRefused {
            refusal: DocumentsRefusal::from_wire(bytes[16])?,
        });
    }
    event_reserved_zero(bytes, 24)?;
    let handle = read_u64(bytes, 16);
    if handle == 0 {
        return Err(Errno::OutOfRange);
    }
    Ok(WindowEvent::DocumentsFolder { handle })
}

/// Decode a pick's conclusion carrying what was chosen: a file's or a
/// folder's delegation, or how many of a folder's files were delegated.
fn read_pick_event(kind: u16, window_id: u64, bytes: &[u8]) -> Result<WindowEvent, Errno> {
    if kind == EV_FOLDER_PICKED {
        event_reserved_zero(bytes, 24)?;
        let files = read_u32(bytes, 16);
        if usize::try_from(files).map_or(true, |files| files > WINDOW_FOLDER_PICK_MAX) {
            return Err(Errno::OutOfRange);
        }
        return Ok(WindowEvent::FolderPicked {
            window_id,
            files,
            left_out: read_u32(bytes, 20),
        });
    }
    event_reserved_zero(bytes, 25)?;
    let handle = read_u64(bytes, 16);
    // Handle 0 is the reserved invalid value the kernel never mints; a
    // "picked" event without a redeemable delegation is refused rather than
    // guessed at.
    if handle == 0 {
        return Err(Errno::OutOfRange);
    }
    let writable = flag_at(bytes, 24)?;
    Ok(if kind == EV_SUBTREE_PICKED {
        WindowEvent::SubtreePicked {
            window_id,
            handle,
            writable,
        }
    } else {
        WindowEvent::FilePicked {
            window_id,
            handle,
            writable,
        }
    })
}

/// Byte offset of a drag event's serial.
const DRAG_EVENT_SERIAL_OFFSET: usize = 16;
/// Byte offset of a drag event's kind: where it is, or where it was dropped.
const DRAG_EVENT_KIND_OFFSET: usize = 20;
/// Byte offset of a [`WindowEvent::DragOver`]'s shift flag, or a
/// [`WindowEvent::DragEnded`]'s operation.
const DRAG_EVENT_SHIFT_OFFSET: usize = 21;
/// Byte offset of a drag event's window-local x.
const DRAG_EVENT_X_OFFSET: usize = 24;
/// Byte offset of its window-local y.
const DRAG_EVENT_Y_OFFSET: usize = 28;
/// Byte offset of a [`DropSite::Window`]'s window.
const DRAG_EVENT_WINDOW_OFFSET: usize = 32;
/// [`DragAt::Nowhere`] and [`DropSite::Nothing`].
const DRAG_AT_NOWHERE: u8 = 0;
/// [`DragAt::Window`] and [`DropSite::Window`].
const DRAG_AT_WINDOW: u8 = 1;
/// [`DragAt::Desktop`] and [`DropSite::Desktop`].
const DRAG_AT_DESKTOP: u8 = 2;
/// [`DropSite::Application`].
const DROP_AT_APPLICATION: u8 = 3;
/// [`DropSite::Placed`].
const DROP_AT_PLACED: u8 = 4;

/// Byte offset of a save offer event's serial.
const SAVE_EVENT_SERIAL_OFFSET: usize = 16;
/// Byte offset of a [`WindowEvent::SaveOffered`]'s window-local x, then y.
const SAVE_EVENT_X_OFFSET: usize = 20;
/// Byte offset of its window-local y.
const SAVE_EVENT_Y_OFFSET: usize = 24;
/// Byte offset of a [`WindowEvent::SaveOfferEnded`]'s dropped flag.
const SAVE_EVENT_DROPPED_OFFSET: usize = 20;
/// Byte offset of the point it was dropped at, x then y.
const SAVE_EVENT_DROP_X_OFFSET: usize = 24;
/// Byte offset of an [`WindowEvent::ItemsOfferEnded`]'s drop operation.
const OFFER_END_OPERATION_OFFSET: usize = SAVE_EVENT_DROPPED_OFFSET + 1;
/// Byte offset of a [`WindowEvent::ItemsOffered`]'s shift flag.
const ITEMS_EVENT_SHIFT_OFFSET: usize = 28;
/// Byte offset of its drag's number.
const ITEMS_EVENT_DRAG_OFFSET: usize = 32;

/// Write an offer of `kind` numbered `serial` at the window-local point `at`.
fn write_point_offer(
    out: &mut [u8; WindowEvent::WIRE_LEN],
    kind: u16,
    serial: u32,
    (x, y): (u32, u32),
) {
    put_u16(out, 6, kind);
    put_u32(out, SAVE_EVENT_SERIAL_OFFSET, serial);
    put_u32(out, SAVE_EVENT_X_OFFSET, x);
    put_u32(out, SAVE_EVENT_Y_OFFSET, y);
}

/// Write the end of an offer of `kind`: its serial, and where it was dropped.
fn write_offer_end(
    out: &mut [u8; WindowEvent::WIRE_LEN],
    kind: u16,
    serial: u32,
    dropped: Option<(u32, u32)>,
) {
    put_u16(out, 6, kind);
    put_u32(out, SAVE_EVENT_SERIAL_OFFSET, serial);
    if let Some((x, y)) = dropped {
        out[SAVE_EVENT_DROPPED_OFFSET] = 1;
        put_u32(out, SAVE_EVENT_DROP_X_OFFSET, x);
        put_u32(out, SAVE_EVENT_DROP_X_OFFSET + 4, y);
    }
}

impl WindowEvent {
    /// Write a [`WindowEvent::ItemsOffered`]'s kind and operands.
    fn write_items_offered(&self, out: &mut [u8; Self::WIRE_LEN]) {
        if let Self::ItemsOffered {
            drag,
            serial,
            x,
            y,
            shift,
            ..
        } = *self
        {
            put_u16(out, 6, EV_ITEMS_OFFERED);
            put_u32(out, SAVE_EVENT_SERIAL_OFFSET, serial);
            put_u32(out, SAVE_EVENT_X_OFFSET, x);
            put_u32(out, SAVE_EVENT_Y_OFFSET, y);
            out[ITEMS_EVENT_SHIFT_OFFSET] = u8::from(shift);
            put_u32(out, ITEMS_EVENT_DRAG_OFFSET, drag);
        }
    }
}

/// Decode an items offer: every byte it does not carry is zero.
fn read_items_offered(window_id: u64, bytes: &[u8]) -> Result<WindowEvent, Errno> {
    event_reserved_zero(bytes, ITEMS_EVENT_DRAG_OFFSET + 4)?;
    if bytes[ITEMS_EVENT_SHIFT_OFFSET + 1..ITEMS_EVENT_DRAG_OFFSET]
        .iter()
        .any(|&b| b != 0)
    {
        return Err(Errno::BadMagic);
    }
    Ok(WindowEvent::ItemsOffered {
        window_id,
        drag: read_u32(bytes, ITEMS_EVENT_DRAG_OFFSET),
        serial: read_u32(bytes, SAVE_EVENT_SERIAL_OFFSET),
        x: read_u32(bytes, SAVE_EVENT_X_OFFSET),
        y: read_u32(bytes, SAVE_EVENT_Y_OFFSET),
        shift: match bytes[ITEMS_EVENT_SHIFT_OFFSET] {
            0 => false,
            1 => true,
            _ => return Err(Errno::OutOfRange),
        },
    })
}

/// Decode a file offer: an items offer's layout carrying no `Shift`, every
/// byte it does not carry zero.
fn read_file_offered(window_id: u64, bytes: &[u8]) -> Result<WindowEvent, Errno> {
    event_reserved_zero(bytes, ITEMS_EVENT_DRAG_OFFSET + 4)?;
    if bytes[ITEMS_EVENT_SHIFT_OFFSET..ITEMS_EVENT_DRAG_OFFSET]
        .iter()
        .any(|&b| b != 0)
    {
        return Err(Errno::BadMagic);
    }
    Ok(WindowEvent::FileOffered {
        window_id,
        drag: read_u32(bytes, ITEMS_EVENT_DRAG_OFFSET),
        serial: read_u32(bytes, SAVE_EVENT_SERIAL_OFFSET),
        x: read_u32(bytes, SAVE_EVENT_X_OFFSET),
        y: read_u32(bytes, SAVE_EVENT_Y_OFFSET),
    })
}

/// Decode a save offer, or its end: every byte its case does not carry is
/// zero.
fn read_save_offer_event(kind: u16, window_id: u64, bytes: &[u8]) -> Result<WindowEvent, Errno> {
    let serial = read_u32(bytes, SAVE_EVENT_SERIAL_OFFSET);
    if kind == EV_SAVE_OFFERED {
        event_reserved_zero(bytes, SAVE_EVENT_Y_OFFSET + 4)?;
        return Ok(WindowEvent::SaveOffered {
            window_id,
            serial,
            x: read_u32(bytes, SAVE_EVENT_X_OFFSET),
            y: read_u32(bytes, SAVE_EVENT_Y_OFFSET),
        });
    }
    let end = read_offer_end(bytes)?;
    if end.operation != 0 {
        return Err(Errno::BadMagic);
    }
    Ok(WindowEvent::SaveOfferEnded {
        window_id,
        serial: end.serial,
        dropped: end.dropped,
    })
}

/// Decode a [`WindowEvent::ItemsOfferEnded`] for `window_id`: a drop carries
/// what it does, and an offer that left carries nothing.
fn read_items_offer_end(window_id: u64, bytes: &[u8]) -> Result<WindowEvent, Errno> {
    let end = read_offer_end(bytes)?;
    let dropped = match end.dropped {
        Some((x, y)) => Some(OfferDrop {
            x,
            y,
            operation: DropOperation::from_wire(end.operation)?,
        }),
        None if end.operation == 0 => None,
        None => return Err(Errno::BadMagic),
    };
    Ok(WindowEvent::ItemsOfferEnded {
        window_id,
        serial: end.serial,
        dropped,
    })
}

/// An offer's end as the wire carries it.
struct OfferEndWire {
    serial: u32,
    dropped: Option<(u32, u32)>,
    /// What an items offer's drop does; a save's, and one that left, zero.
    operation: u8,
}

/// Decode the end of an offer, every byte it does not carry zero.
fn read_offer_end(bytes: &[u8]) -> Result<OfferEndWire, Errno> {
    let serial = read_u32(bytes, SAVE_EVENT_SERIAL_OFFSET);
    event_reserved_zero(bytes, SAVE_EVENT_DROP_X_OFFSET + 8)?;
    if bytes[OFFER_END_OPERATION_OFFSET + 1..SAVE_EVENT_DROP_X_OFFSET]
        .iter()
        .any(|&b| b != 0)
    {
        return Err(Errno::BadMagic);
    }
    let point = (
        read_u32(bytes, SAVE_EVENT_DROP_X_OFFSET),
        read_u32(bytes, SAVE_EVENT_DROP_X_OFFSET + 4),
    );
    let dropped = match bytes[SAVE_EVENT_DROPPED_OFFSET] {
        1 => Some(point),
        0 if point == (0, 0) => None,
        0 => return Err(Errno::BadMagic),
        _ => return Err(Errno::OutOfRange),
    };
    Ok(OfferEndWire {
        serial,
        dropped,
        operation: bytes[OFFER_END_OPERATION_OFFSET],
    })
}

/// Refuse a drag event whose padding between its flags and its point is not
/// zero.
fn drag_padding_zero(bytes: &[u8]) -> Result<(), Errno> {
    if bytes[DRAG_EVENT_SHIFT_OFFSET + 1..DRAG_EVENT_X_OFFSET]
        .iter()
        .any(|&b| b != 0)
    {
        return Err(Errno::BadMagic);
    }
    Ok(())
}

/// Decode where a carried drag is: the point is carried only over a window,
/// and every byte a case does not carry is zero.
fn read_drag_over(window_id: u64, bytes: &[u8]) -> Result<WindowEvent, Errno> {
    event_reserved_zero(bytes, DRAG_EVENT_Y_OFFSET + 4)?;
    drag_padding_zero(bytes)?;
    let (x, y) = (
        read_u32(bytes, DRAG_EVENT_X_OFFSET),
        read_u32(bytes, DRAG_EVENT_Y_OFFSET),
    );
    let unplaced = x == 0 && y == 0;
    let at = match bytes[DRAG_EVENT_KIND_OFFSET] {
        DRAG_AT_WINDOW => DragAt::Window { x, y },
        DRAG_AT_NOWHERE if unplaced => DragAt::Nowhere,
        DRAG_AT_DESKTOP if unplaced => DragAt::Desktop,
        DRAG_AT_NOWHERE | DRAG_AT_DESKTOP => return Err(Errno::BadMagic),
        _ => return Err(Errno::OutOfRange),
    };
    Ok(WindowEvent::DragOver {
        window_id,
        serial: read_u32(bytes, DRAG_EVENT_SERIAL_OFFSET),
        at,
        shift: flag_at(bytes, DRAG_EVENT_SHIFT_OFFSET)?,
    })
}

/// Write where a drag is into a [`WindowEvent::DragOver`] frame.
fn write_drag_over(out: &mut [u8; WindowEvent::WIRE_LEN], serial: u32, at: DragAt, shift: bool) {
    put_u16(out, 6, EV_DRAG_OVER);
    put_u32(out, DRAG_EVENT_SERIAL_OFFSET, serial);
    out[DRAG_EVENT_KIND_OFFSET] = match at {
        DragAt::Nowhere => DRAG_AT_NOWHERE,
        DragAt::Window { x, y } => {
            put_u32(out, DRAG_EVENT_X_OFFSET, x);
            put_u32(out, DRAG_EVENT_Y_OFFSET, y);
            DRAG_AT_WINDOW
        }
        DragAt::Desktop => DRAG_AT_DESKTOP,
    };
    out[DRAG_EVENT_SHIFT_OFFSET] = u8::from(shift);
}

/// Byte offset of a [`WindowEvent::ToolMoved`]'s kind: over the parent, or
/// elsewhere.
const TOOL_EVENT_KIND_OFFSET: usize = 16;
/// Byte offset of its ended flag.
const TOOL_EVENT_ENDED_OFFSET: usize = 17;
/// Byte offset of its client-local x, then y.
const TOOL_EVENT_POINT_OFFSET: usize = 20;
/// [`ToolOver::Elsewhere`].
const TOOL_OVER_ELSEWHERE: u8 = 0;
/// [`ToolOver::Parent`].
const TOOL_OVER_PARENT: u8 = 1;

/// Decode where a moved tool window's pointer is: the point is carried only
/// over the parent, and every byte a case does not carry is zero.
fn read_tool_moved(window_id: u64, bytes: &[u8]) -> Result<WindowEvent, Errno> {
    event_reserved_zero(bytes, TOOL_EVENT_POINT_OFFSET + 8)?;
    if bytes[TOOL_EVENT_ENDED_OFFSET + 1..TOOL_EVENT_POINT_OFFSET]
        .iter()
        .any(|&b| b != 0)
    {
        return Err(Errno::BadMagic);
    }
    let (x, y) = (
        read_u32(bytes, TOOL_EVENT_POINT_OFFSET),
        read_u32(bytes, TOOL_EVENT_POINT_OFFSET + 4),
    );
    let over = match bytes[TOOL_EVENT_KIND_OFFSET] {
        TOOL_OVER_PARENT => ToolOver::Parent { x, y },
        TOOL_OVER_ELSEWHERE if x == 0 && y == 0 => ToolOver::Elsewhere,
        TOOL_OVER_ELSEWHERE => return Err(Errno::BadMagic),
        _ => return Err(Errno::OutOfRange),
    };
    Ok(WindowEvent::ToolMoved {
        window_id,
        over,
        ended: flag_at(bytes, TOOL_EVENT_ENDED_OFFSET)?,
    })
}

/// Write where a moved tool window's pointer is into a
/// [`WindowEvent::ToolMoved`] frame.
fn write_tool_moved(out: &mut [u8; WindowEvent::WIRE_LEN], over: ToolOver, ended: bool) {
    put_u16(out, 6, EV_TOOL_MOVED);
    out[TOOL_EVENT_KIND_OFFSET] = match over {
        ToolOver::Parent { x, y } => {
            put_u32(out, TOOL_EVENT_POINT_OFFSET, x);
            put_u32(out, TOOL_EVENT_POINT_OFFSET + 4, y);
            TOOL_OVER_PARENT
        }
        ToolOver::Elsewhere => TOOL_OVER_ELSEWHERE,
    };
    out[TOOL_EVENT_ENDED_OFFSET] = u8::from(ended);
}

/// Write where a drag was dropped into a [`WindowEvent::DragEnded`] frame.
fn write_drop_site(out: &mut [u8; WindowEvent::WIRE_LEN], site: DropSite) {
    put_u16(out, 6, EV_DRAG_ENDED);
    let (kind, operation) = match site {
        DropSite::Nothing => (DRAG_AT_NOWHERE, None),
        DropSite::Application => (DROP_AT_APPLICATION, None),
        DropSite::Placed => (DROP_AT_PLACED, None),
        DropSite::Window {
            window_id,
            x,
            y,
            operation,
        } => {
            put_u32(out, DRAG_EVENT_X_OFFSET, x);
            put_u32(out, DRAG_EVENT_Y_OFFSET, y);
            put_u64(out, DRAG_EVENT_WINDOW_OFFSET, window_id);
            (DRAG_AT_WINDOW, Some(operation))
        }
        DropSite::Desktop { serial, operation } => {
            put_u32(out, DRAG_EVENT_SERIAL_OFFSET, serial);
            (DRAG_AT_DESKTOP, Some(operation))
        }
    };
    out[DRAG_EVENT_KIND_OFFSET] = kind;
    out[DRAG_EVENT_SHIFT_OFFSET] = operation.map_or(0, DropOperation::to_wire);
}

/// Decode where a drag was dropped: each site carries exactly its own fields
/// and every other byte is zero.
fn read_drop_site(bytes: &[u8]) -> Result<DropSite, Errno> {
    drag_padding_zero(bytes)?;
    let serial = read_u32(bytes, DRAG_EVENT_SERIAL_OFFSET);
    let (x, y) = (
        read_u32(bytes, DRAG_EVENT_X_OFFSET),
        read_u32(bytes, DRAG_EVENT_Y_OFFSET),
    );
    let window = read_u64(bytes, DRAG_EVENT_WINDOW_OFFSET);
    let operation = bytes[DRAG_EVENT_SHIFT_OFFSET];
    match bytes[DRAG_EVENT_KIND_OFFSET] {
        kind @ (DRAG_AT_NOWHERE | DROP_AT_APPLICATION | DROP_AT_PLACED) => {
            if serial != 0 || x != 0 || y != 0 || window != 0 || operation != 0 {
                return Err(Errno::BadMagic);
            }
            Ok(match kind {
                DRAG_AT_NOWHERE => DropSite::Nothing,
                DROP_AT_APPLICATION => DropSite::Application,
                _ => DropSite::Placed,
            })
        }
        DRAG_AT_WINDOW => {
            if serial != 0 {
                return Err(Errno::BadMagic);
            }
            Ok(DropSite::Window {
                window_id: nonzero_id(window)?,
                x,
                y,
                operation: DropOperation::from_wire(operation)?,
            })
        }
        DRAG_AT_DESKTOP => {
            if x != 0 || y != 0 || window != 0 {
                return Err(Errno::BadMagic);
            }
            Ok(DropSite::Desktop {
                serial,
                operation: DropOperation::from_wire(operation)?,
            })
        }
        _ => Err(Errno::OutOfRange),
    }
}

/// Byte offset of a [`WindowEvent::Scrolled`]'s modifier bits, after its
/// position and its two deltas.
const SCROLLED_MODIFIERS_OFFSET: usize = 32;

/// Decode a wheel turn over a window: where it landed, its two deltas, and
/// the modifiers held.
fn read_scrolled_event(window_id: u64, bytes: &[u8]) -> Result<WindowEvent, Errno> {
    event_reserved_zero(bytes, SCROLLED_MODIFIERS_OFFSET + 2)?;
    Ok(WindowEvent::Scrolled {
        window_id,
        x: read_u32(bytes, 16),
        y: read_u32(bytes, 20),
        dx: read_i32(bytes, 24),
        dy: read_i32(bytes, 28),
        modifiers: Modifiers::from_bits(read_u16(bytes, SCROLLED_MODIFIERS_OFFSET))?,
    })
}

/// Byte offset of a [`WindowEvent::Pinch`]'s phase, after its place and its
/// scale; a zero byte follows it.
const PINCH_PHASE_OFFSET: usize = 28;

/// Byte offset of a [`WindowEvent::Pinch`]'s modifier bits.
const PINCH_MODIFIERS_OFFSET: usize = 30;

/// Decode a step of a pinch over a window: its place, scale, phase and the
/// modifiers held. A zero scale is no spread at all and is refused.
fn read_pinch_event(window_id: u64, bytes: &[u8]) -> Result<WindowEvent, Errno> {
    event_reserved_zero(bytes, PINCH_MODIFIERS_OFFSET + 2)?;
    if bytes[PINCH_PHASE_OFFSET + 1] != 0 {
        return Err(Errno::BadMagic);
    }
    let scale = read_u32(bytes, 24);
    if scale == 0 {
        return Err(Errno::OutOfRange);
    }
    Ok(WindowEvent::Pinch {
        window_id,
        x: read_u32(bytes, 16),
        y: read_u32(bytes, 20),
        phase: PinchPhase::from_code(bytes[PINCH_PHASE_OFFSET])?,
        scale,
        modifiers: Modifiers::from_bits(read_u16(bytes, PINCH_MODIFIERS_OFFSET))?,
    })
}

/// Write what a pointer did at `at`: its kind, then its button.
fn write_pointer_action(out: &mut [u8], at: usize, action: PointerAction) {
    let (kind, button) = match action {
        PointerAction::Moved => (PTR_MOVED, crate::input::BUTTON_NONE),
        PointerAction::Pressed(button) => (PTR_PRESSED, button.code()),
        PointerAction::Released(button) => (PTR_RELEASED, button.code()),
        PointerAction::Cancelled => (PTR_CANCELLED, crate::input::BUTTON_NONE),
    };
    put_u16(out, at, kind);
    put_u16(out, at + 2, button);
}

/// What a pointer did, as [`write_pointer_action`] wrote it at `at`.
///
/// A button code on a move, or one outside the closed set, is refused rather
/// than dropped, so an action has exactly one encoding.
fn read_pointer_action(bytes: &[u8], at: usize) -> Result<PointerAction, Errno> {
    let button = read_u16(bytes, at + 2);
    let buttonless = |action| {
        if button == crate::input::BUTTON_NONE {
            Ok(action)
        } else {
            Err(Errno::OutOfRange)
        }
    };
    match read_u16(bytes, at) {
        PTR_MOVED => buttonless(PointerAction::Moved),
        PTR_PRESSED => PointerButtonCode::from_code(button).map(PointerAction::Pressed),
        PTR_RELEASED => PointerButtonCode::from_code(button).map(PointerAction::Released),
        PTR_CANCELLED => buttonless(PointerAction::Cancelled),
        _ => Err(Errno::OutOfRange),
    }
}

/// Decode a window-local pointer event: the position, the action, and the
/// modifiers held when it happened.
fn read_pointer_event(window_id: u64, bytes: &[u8]) -> Result<WindowEvent, Errno> {
    if bytes[30..32] != [0, 0] {
        return Err(Errno::BadMagic);
    }
    let x = read_u32(bytes, 16);
    let y = read_u32(bytes, 20);
    let modifiers = Modifiers::from_bits(read_u16(bytes, 28))?;
    let action = read_pointer_action(bytes, 24)?;
    Ok(WindowEvent::Pointer {
        window_id,
        x,
        y,
        action,
        modifiers,
        at_ns: read_u64(bytes, 32),
    })
}

/// Decode window `window_id`'s [`WindowEvent::ScrollRequested`]: only a
/// scroll to an offset carries one.
fn read_scroll_requested(window_id: u64, bytes: &[u8]) -> Result<WindowEvent, Errno> {
    event_reserved_zero(bytes, 32)?;
    if bytes[18..24].iter().any(|&byte| byte != 0) {
        return Err(Errno::BadMagic);
    }
    let axis = ScrollAxis::from_wire(bytes[16])?;
    let request = ScrollRequest::from_wire(bytes[17], read_u64(bytes, 24))?;
    Ok(WindowEvent::ScrollRequested {
        window_id,
        axis,
        request,
    })
}

/// Decode window `window_id`'s [`WindowEvent::Restacked`].
fn read_restacked(window_id: u64, bytes: &[u8]) -> Result<WindowEvent, Errno> {
    event_reserved_zero(bytes, 21)?;
    Ok(WindowEvent::Restacked {
        window_id,
        depth: read_u32(bytes, 16),
        moved: flag_at(bytes, 20)?,
    })
}

/// Decode window `window_id`'s [`WindowEvent::Moved`].
fn read_moved(window_id: u64, bytes: &[u8]) -> Result<WindowEvent, Errno> {
    event_reserved_zero(bytes, 25)?;
    Ok(WindowEvent::Moved {
        window_id,
        dx: read_i32(bytes, 16),
        dy: read_i32(bytes, 20),
        held: flag_at(bytes, 24)?,
    })
}

/// Byte offset of a [`WindowEvent::PointerMotion`]'s modifier bits, after its
/// two displacements; zero bytes follow them up to its time.
const POINTER_MOTION_MODIFIERS_OFFSET: usize = 24;
/// Byte offset of a [`WindowEvent::PointerMotion`]'s time.
const POINTER_MOTION_TIME_OFFSET: usize = 32;

/// Decode the locked pointer's motion: its displacement, the modifiers held,
/// and when the device reported it.
fn read_pointer_motion(window_id: u64, bytes: &[u8]) -> Result<WindowEvent, Errno> {
    if bytes[POINTER_MOTION_MODIFIERS_OFFSET + 2..POINTER_MOTION_TIME_OFFSET]
        .iter()
        .any(|&byte| byte != 0)
    {
        return Err(Errno::BadMagic);
    }
    Ok(WindowEvent::PointerMotion {
        window_id,
        dx: read_i32(bytes, 16),
        dy: read_i32(bytes, 20),
        modifiers: Modifiers::from_bits(read_u16(bytes, POINTER_MOTION_MODIFIERS_OFFSET))?,
        at_ns: read_u64(bytes, POINTER_MOTION_TIME_OFFSET),
    })
}

/// Decode an event addressed to the whole application rather than to one
/// of its windows, or `None` when `kind` names a window-scoped event.
///
/// The window-id field must be zero: such an event names no window, and a
/// non-zero field would be a second, contradictory addressing of it.
fn read_app_scoped_event(kind: u16, bytes: &[u8]) -> Option<Result<WindowEvent, Errno>> {
    let event = match kind {
        EV_APP_BAR_DEFAULT => {
            if let Err(err) = event_reserved_zero(bytes, 16) {
                return Some(Err(err));
            }
            WindowEvent::AppBarDefault
        }
        EV_OPEN_REQUESTED => {
            if let Err(err) = event_reserved_zero(bytes, 16) {
                return Some(Err(err));
            }
            WindowEvent::OpenRequested
        }
        EV_APP_BAR_MENU | EV_APP_BAR_ENTERED => {
            if let Err(err) = event_reserved_zero(bytes, 22) {
                return Some(Err(err));
            }
            let revision = read_u32(bytes, 18);
            match AppMenuItemId::new(read_u16(bytes, 16)) {
                Ok(item) if kind == EV_APP_BAR_MENU => WindowEvent::AppBarMenu { item, revision },
                Ok(item) => WindowEvent::AppBarEntered { item, revision },
                Err(err) => return Some(Err(err)),
            }
        }
        hosted::EV_HOSTED_SLOT_PRESSED => match hosted::read_pressed(bytes) {
            Ok(event) => event,
            Err(err) => return Some(Err(err)),
        },
        EV_DOCUMENTS_FOLDER | EV_DOCUMENTS_FOLDER_REFUSED => {
            match read_documents_event(kind, bytes) {
                Ok(event) => event,
                Err(err) => return Some(Err(err)),
            }
        }
        EV_ALERT_CLOSED => {
            if let Err(err) = event_reserved_zero(bytes, alert::ALERT_CLOSED_WIRE_END) {
                return Some(Err(err));
            }
            let answer = nonzero_id(read_u64(bytes, 16)).and_then(|alert_id| {
                alert::read_outcome(bytes)
                    .map(|outcome| WindowEvent::AlertClosed { alert_id, outcome })
            });
            match answer {
                Ok(event) => event,
                Err(err) => return Some(Err(err)),
            }
        }
        _ => return None,
    };
    if read_u64(bytes, 8) != 0 {
        return Some(Err(Errno::OutOfRange));
    }
    Some(Ok(event))
}

/// Decode an event whose whole payload is its window id and one flag, a
/// [`WindowEvent::PointerLock`] or a [`WindowEvent::Shown`] (mirrors
/// `WindowEvent::write_locked`).
fn read_flag_event(kind: u16, window_id: u64, bytes: &[u8]) -> Result<WindowEvent, Errno> {
    event_reserved_zero(bytes, 17)?;
    let flag = flag_at(bytes, 16)?;
    match kind {
        EV_POINTER_LOCK => Ok(WindowEvent::PointerLock {
            window_id,
            locked: flag,
        }),
        EV_SHOWN => Ok(WindowEvent::Shown {
            window_id,
            shown: flag,
        }),
        _ => Err(Errno::OutOfRange),
    }
}

/// Decode an event whose whole payload is its window id, or `None` when
/// `kind` names an event that carries more than that.
///
/// These share one frame shape byte for byte — the id, then a tail required
/// zero — so they share one decoder and cannot drift apart in what they
/// accept.
fn read_id_only_event(
    kind: u16,
    window_id: u64,
    bytes: &[u8],
) -> Option<Result<WindowEvent, Errno>> {
    let event = match kind {
        EV_CLOSE_REQUESTED => WindowEvent::CloseRequested { window_id },
        EV_ALTERNATE_CLOSE_REQUESTED => WindowEvent::AlternateCloseRequested { window_id },
        EV_PICK_CANCELLED => WindowEvent::PickCancelled { window_id },
        EV_PATH_PICKED => WindowEvent::PathPicked { window_id },
        EV_MINIMIZED => WindowEvent::Minimized { window_id },
        EV_REDRAW_REQUESTED => WindowEvent::RedrawRequested { window_id },
        EV_CONTENT_RELEASED => WindowEvent::ContentReleased { window_id },
        _ => return None,
    };
    Some(event_reserved_zero(bytes, 16).map(|()| event))
}

/// Byte offset, within a [`WindowEvent::MenuClosed`] or
/// [`WindowEvent::MenuChosen`] frame, of the revision of the rows it answers
/// from, after the open id.
const MENU_ANSWER_REVISION_OFFSET: usize = 24;
/// Byte offset of a close's outcome discriminant.
const MENU_CLOSED_OUTCOME_OFFSET: usize = MENU_ANSWER_REVISION_OFFSET + 4;
/// Byte offset of the chosen row's id, zero unless the outcome is
/// [`MenuOutcome::Chosen`].
const MENU_CLOSED_ITEM_OFFSET: usize = MENU_CLOSED_OUTCOME_OFFSET + 2;
/// Byte offset of the refusal reason, zero unless the outcome is
/// [`MenuOutcome::Refused`].
const MENU_CLOSED_REFUSAL_OFFSET: usize = MENU_CLOSED_ITEM_OFFSET + 2;
/// End of a [`WindowEvent::MenuClosed`]'s own block; the rest of the fixed
/// event frame is reserved and required zero.
const MENU_CLOSED_WIRE_END: usize = MENU_CLOSED_REFUSAL_OFFSET + 2;
/// Byte offset, within a [`WindowEvent::MenuChosen`] frame, of the chosen
/// row's id.
const MENU_CHOSEN_ITEM_OFFSET: usize = MENU_ANSWER_REVISION_OFFSET + 4;
/// End of a [`WindowEvent::MenuChosen`]'s own block.
const MENU_CHOSEN_WIRE_END: usize = MENU_CHOSEN_ITEM_OFFSET + 2;

/// The three-way outcome a [`WindowEvent::MenuClosed`] frame carries.
///
/// Each case reads exactly one of the two payload fields, and the other must
/// be zero, so an outcome has one encoding and a session cannot state a
/// chosen row *and* a refusal in the same answer.
fn read_menu_outcome(bytes: &[u8]) -> Result<MenuOutcome, Errno> {
    let item = read_u16(bytes, MENU_CLOSED_ITEM_OFFSET);
    let refusal = read_u16(bytes, MENU_CLOSED_REFUSAL_OFFSET);
    match read_u16(bytes, MENU_CLOSED_OUTCOME_OFFSET) {
        MENU_OUTCOME_CHOSEN if refusal == 0 => Ok(MenuOutcome::Chosen(AppMenuItemId::new(item)?)),
        MENU_OUTCOME_ENTERED if refusal == 0 => Ok(MenuOutcome::Entered(AppMenuItemId::new(item)?)),
        MENU_OUTCOME_DISMISSED if item == 0 && refusal == 0 => Ok(MenuOutcome::Dismissed),
        MENU_OUTCOME_REFUSED if item == 0 => {
            Ok(MenuOutcome::Refused(MenuRefusal::from_u16(refusal)?))
        }
        _ => Err(Errno::OutOfRange),
    }
}

/// Byte offset of a [`WindowEvent::PreviewRendered`]'s subject block.
const PREVIEW_EVENT_SUBJECT_OFFSET: usize = 16;
/// Byte offset of its echoed width, then height.
const PREVIEW_EVENT_SIZE_OFFSET: usize = PREVIEW_EVENT_SUBJECT_OFFSET + PREVIEW_SUBJECT_WIRE_LEN;
/// Byte offset of how it concluded.
const PREVIEW_EVENT_OUTCOME_OFFSET: usize = PREVIEW_EVENT_SIZE_OFFSET + 4;

/// How a [`WindowRequest::RenderPreview`] concluded.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum PreviewOutcome {
    /// The granted region holds the picture.
    Rendered,
    /// The picture cannot be drawn: the session cannot read it, or its
    /// parser sandbox will not decode it. Asking again draws nothing more.
    Refused,
    /// There was no memory to draw it now; the same request may succeed
    /// once memory is freed.
    Unavailable,
}

impl PreviewOutcome {
    /// The byte this outcome is carried as. Zero is never one, so a zeroed
    /// frame decodes as nothing at all.
    const fn to_wire(self) -> u8 {
        match self {
            Self::Rendered => 1,
            Self::Refused => 2,
            Self::Unavailable => 3,
        }
    }

    const fn from_wire(raw: u8) -> Result<Self, Errno> {
        match raw {
            1 => Ok(Self::Rendered),
            2 => Ok(Self::Refused),
            3 => Ok(Self::Unavailable),
            _ => Err(Errno::OutOfRange),
        }
    }
}

/// Decode a [`WindowEvent::PreviewRendered`] frame for `window_id`.
///
/// The echoed subject and size are the ones the request named, so an unknown
/// subject or a zero or over-bound side is a frame no accepted request could
/// have produced.
fn read_preview_render_event(window_id: u64, bytes: &[u8]) -> Result<WindowEvent, Errno> {
    event_reserved_zero(bytes, PREVIEW_EVENT_OUTCOME_OFFSET + 1)?;
    let outcome = PreviewOutcome::from_wire(bytes[PREVIEW_EVENT_OUTCOME_OFFSET])?;
    Ok(WindowEvent::PreviewRendered {
        window_id,
        subject: PreviewSubject::read_from(bytes, PREVIEW_EVENT_SUBJECT_OFFSET)?,
        width: preview_side(read_u16(bytes, PREVIEW_EVENT_SIZE_OFFSET))?,
        height: preview_side(read_u16(bytes, PREVIEW_EVENT_SIZE_OFFSET + 2))?,
        outcome,
    })
}

/// Refuse an event whose reserved tail (from `from` to the end of the
/// fixed frame) carries any non-zero byte.
/// Decode a [`WindowEvent::FramePresented`]'s block: a nonzero serial, the
/// moment, a flag, and a zero tail.
fn read_frame_presented(window_id: u64, bytes: &[u8]) -> Result<WindowEvent, Errno> {
    event_reserved_zero(bytes, 33)?;
    Ok(WindowEvent::FramePresented {
        window_id,
        serial: nonzero_id(read_u64(bytes, 16))?,
        at_ns: read_u64(bytes, 24),
        shown: flag_at(bytes, 32)?,
    })
}

fn event_reserved_zero(bytes: &[u8], from: usize) -> Result<(), Errno> {
    if bytes[from..WindowEvent::WIRE_LEN].iter().any(|&b| b != 0) {
        return Err(Errno::BadMagic);
    }
    Ok(())
}

/// The flag byte at `at`: exactly `0` or `1`, so a flag has one encoding.
fn flag_at(bytes: &[u8], at: usize) -> Result<bool, Errno> {
    match bytes[at] {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(Errno::OutOfRange),
    }
}

#[cfg(test)]
mod tests {
    extern crate alloc;

    use super::{
        app_bar_wire_len, decode_clipboard_reply, decode_connect_reply, decode_cursor_sets_reply,
        decode_drop_target_reply, decode_hand_over_reply, decode_handle_reply,
        decode_menu_text_reply, decode_notify_sources_reply, decode_offered_items_reply,
        decode_open_target_reply, decode_path_reply, decode_picked_name_reply,
        decode_terrain_reply, decode_wallpapers_reply, encode_clipboard_reply,
        encode_connect_reply, encode_cursor_sets_reply, encode_drop_target_reply,
        encode_hand_over_reply, encode_handle_reply, encode_menu_text_reply,
        encode_notify_sources_reply, encode_offered_items_reply, encode_open_target_reply,
        encode_path_reply, encode_picked_name_reply, encode_terrain_reply, encode_wallpapers_reply,
        hand_over_wire_len, open_menu_wire_len, put_i32, put_u16, put_u32, put_u64, read_i32,
        read_u16, read_u32, AppBar, AppBarClick, AppMenu, AppMenuEntry, AppMenuEntryText,
        AppMenuIconView, AppMenuItem, AppMenuItemId, AppMenuLabel, AppMenuMark, AppMenuReason,
        AppMenuRole, AppMenuRow, AppMenuRowView, AppMenuShortcut, AppMenuSymbol, BundleRunPath,
        ClipboardHeld, ClipboardKind, CursorShape, DocumentName, DragAt, DragItems, DropOperation,
        DropSite, DropTarget, HandOverDocument, HandOverOutcome, HandOverTarget, IconAsset,
        KeyboardMode, LayerDepth, MenuAnchor, MenuOutcome, MenuOwner, MenuRefusal, OfferDrop,
        OfferedItem, OpenTarget, PaneName, PickPurpose, PinchPhase, PointerAction, SaveFormat,
        SaveFormats, TerrainPlate, TooltipText, WallpaperEntry, WindowEvent, WindowRegion,
        WindowRequest, WindowSizeState, WindowSizing, WindowTitle, APP_BAR_CLICK_OFFSET,
        APP_BAR_MAX_WIRE_LEN, APP_BAR_ROWS_OFFSET, APP_BAR_ROW_COUNT_OFFSET,
        APP_BAR_TEXT_LEN_OFFSET, APP_MENU_ENTRY_MAX, APP_MENU_KIND_SEPARATOR,
        APP_MENU_KIND_SUBMENU, APP_MENU_LABEL_MAX, APP_MENU_MAX_DEPTH, APP_MENU_MAX_ROWS,
        APP_MENU_MAX_TOTAL_ROWS, APP_MENU_REASON_MAX, APP_MENU_ROW_ENTRY_LEN_OFFSET,
        APP_MENU_ROW_ENTRY_SELECTED_OFFSET, APP_MENU_ROW_FLAGS_OFFSET, APP_MENU_ROW_FLAG_ASSET,
        APP_MENU_ROW_FLAG_ENABLED, APP_MENU_ROW_FLAG_OPENS_ENTRY, APP_MENU_ROW_FLAG_REPEATABLE,
        APP_MENU_ROW_ID_OFFSET, APP_MENU_ROW_LABEL_LEN_OFFSET, APP_MENU_ROW_MARK_MASK,
        APP_MENU_ROW_PARENT_OFFSET, APP_MENU_ROW_SHORTCUT_LEN_OFFSET, APP_MENU_ROW_SYMBOL_OFFSET,
        APP_MENU_ROW_WIRE_LEN, APP_MENU_SHORTCUT_MAX, APP_MENU_TEXT_BYTES, CLIPBOARD_HANDLE_OFFSET,
        CLIPBOARD_MAX_BYTES, CREATE_POPUP_WIRE_LEN, CREATE_SIZING_OFFSET, CREATE_TITLE_LEN_OFFSET,
        CREATE_TITLE_TEXT_OFFSET, CREATE_WIRE_LEN, DESKTOP_LAYER_MAX_PLATES,
        DESKTOP_LAYER_MAX_SIDE_LOGICAL, DESKTOP_LAYER_MAX_SIDE_PHYSICAL, DRAG_EVENT_KIND_OFFSET,
        DRAG_EVENT_SERIAL_OFFSET, DRAG_EVENT_SHIFT_OFFSET, DRAG_EVENT_WINDOW_OFFSET,
        DRAG_EVENT_X_OFFSET, DRAG_FILETYPE_OFFSET, DRAG_FLAGS_OFFSET, DRAG_NAME_OFFSET, DRAG_TYPED,
        DROP_TARGET_REPLY_FLAGS_OFFSET, HAND_OVER_APPLICATION, HAND_OVER_FLAGS_OFFSET,
        HAND_OVER_GRANT_OFFSET, HAND_OVER_KEY_OFFSET, HAND_OVER_MAX_WIRE_LEN,
        HAND_OVER_NAME_LEN_OFFSET, HAND_OVER_PANE, HAND_OVER_PATH_LEN_OFFSET,
        HAND_OVER_RUN_PATH_MAX, HAND_OVER_WRITABLE, ICON_ASSET_MAX, ITEMS_EVENT_DRAG_OFFSET,
        ITEMS_EVENT_SHIFT_OFFSET, LAYER_OPEN_DEPTH, LAYER_PLACE_DEPTH, MENU_ANSWER_REVISION_OFFSET,
        MENU_CHOSEN_ITEM_OFFSET, MENU_CHOSEN_WIRE_END, MENU_CLOSED_ITEM_OFFSET,
        MENU_CLOSED_OUTCOME_OFFSET, MENU_CLOSED_REFUSAL_OFFSET, MENU_CLOSED_WIRE_END,
        MENU_OWNER_OPEN_WIRE_LEN, MENU_TEXT_KIND_EMPTY, MENU_TEXT_REPLY_KIND_OFFSET,
        MENU_TEXT_REPLY_LEN_OFFSET, MENU_TEXT_REPLY_TEXT_OFFSET, NAME_LIST_COUNT_OFFSET,
        NAME_LIST_NAMES_OFFSET, OFFER_END_OPERATION_OFFSET, OPEN_LAYER_WIRE_LEN,
        OPEN_MENU_ANCHOR_OFFSET, OPEN_MENU_MAX_WIRE_LEN, OPEN_MENU_MENU_OFFSET,
        PICKED_NAME_REPLY_TEXT_OFFSET, PICK_NAME_LEN_OFFSET, PICK_NAME_OFFSET, PICK_PURPOSE_OFFSET,
        PICK_PURPOSE_OPEN, PINCH_MODIFIERS_OFFSET, PINCH_PHASE_OFFSET, PLACE_LAYER_WIRE_LEN,
        POINTER_MOTION_MODIFIERS_OFFSET, POINTER_MOTION_TIME_OFFSET, PRESENT_RECT_LEN,
        PRESENT_WIRE_LEN, PREVIEW_EVENT_OUTCOME_OFFSET, PREVIEW_EVENT_SIZE_OFFSET,
        PREVIEW_EVENT_SUBJECT_OFFSET, PREVIEW_SCREENSAVER_LEN_OFFSET, QUERY_CURSOR_SETS_WIRE_LEN,
        QUERY_WALLPAPERS_WIRE_LEN, RENDER_PREVIEW_SIZE_OFFSET, RENDER_PREVIEW_SUBJECT_OFFSET,
        RENDER_PREVIEW_WIRE_LEN, REQUEST_HEADER_LEN, RESTATE_MENU_ID_OFFSET,
        RESTATE_MENU_MENU_OFFSET, RESTATE_MENU_REVISION_OFFSET, REVEAL_DOCUMENT_WIRE_LEN,
        SAVE_EVENT_DROPPED_OFFSET, SAVE_EVENT_DROP_X_OFFSET, SAVE_EVENT_Y_OFFSET,
        SAVE_EXTENSIONS_MAX, SAVE_EXTENSION_MAX, SAVE_FORMATS_MAX, SCROLLED_MODIFIERS_OFFSET,
        SEAT_SETTING_OFFSET, SET_CLIPBOARD_KIND_OFFSET, SET_CLIPBOARD_LEN_OFFSET,
        SET_CURSOR_OFFSET, SET_SIZE_STATE_OFFSET, SET_SIZING_OFFSET, SET_SIZING_WIRE_LEN,
        SET_TITLE_LEN_OFFSET, SET_TITLE_TEXT_OFFSET, SET_TITLE_WIRE_LEN, SET_TOOLTIP_LEN_OFFSET,
        SET_TOOLTIP_REGION_OFFSET, SET_TOOLTIP_TEXT_OFFSET, SET_TOOLTIP_WIRE_LEN,
        SIZING_MAX_HEIGHT, SIZING_MAX_WIDTH, SIZING_MIN_HEIGHT, SIZING_MIN_WIDTH,
        TAKE_APP_BAR_TEXT_WIRE_LEN, TAKE_OPEN_TARGET_WIRE_LEN, TITLED_MENU_ROWS,
        TITLED_MENU_ROW_COUNT, TITLED_MENU_TEXT_LEN, TITLED_MENU_TITLE_LEN, TOOLTIP_TEXT_MAX,
        WALLPAPERS_REPLY_COUNT_OFFSET, WINDOW_BACKDROP_BLUR_MAX_PX, WINDOW_CONNECT_REPLY_LEN,
        WINDOW_CURSOR_SETS_REPLY_MAX, WINDOW_DROP_TARGET_REPLY_MAX, WINDOW_ENDPOINT,
        WINDOW_EVENT_MAGIC, WINDOW_HANDLE_REPLY_LEN, WINDOW_HAND_OVER_REPLY_LEN,
        WINDOW_ID_WIRE_LEN, WINDOW_MAX_FRAMES, WINDOW_MENU_TEXT_REPLY_MAX,
        WINDOW_NOTIFY_SOURCES_REPLY_MAX, WINDOW_OFFERED_ITEMS_REPLY_MAX,
        WINDOW_OPEN_TARGET_REPLY_MAX, WINDOW_PANE_NAME_MAX, WINDOW_PATH_REPLY_MAX,
        WINDOW_PICKED_NAME_REPLY_MAX, WINDOW_PREVIEW_MAX_SIDE, WINDOW_REQUEST_MAGIC,
        WINDOW_TERRAIN_REPLY_MAX, WINDOW_TITLE_MAX, WINDOW_WALLPAPERS_REPLY_MAX,
    };
    use super::{
        AttachedOn, DocumentsRefusal, ScrollAxis, ScrollBarPlace, ScrollBars, ScrollRequest,
        ScrollSpan, StackPlace, WindowFurniture,
    };

    /// Where an open's titled menu block lays its fields out.
    const OPEN_MENU_TITLE_LEN_OFFSET: usize = OPEN_MENU_MENU_OFFSET + TITLED_MENU_TITLE_LEN;
    const OPEN_MENU_ROW_COUNT_OFFSET: usize = OPEN_MENU_MENU_OFFSET + TITLED_MENU_ROW_COUNT;
    const OPEN_MENU_TEXT_LEN_OFFSET: usize = OPEN_MENU_MENU_OFFSET + TITLED_MENU_TEXT_LEN;
    const OPEN_MENU_ROWS_OFFSET: usize = OPEN_MENU_MENU_OFFSET + TITLED_MENU_ROWS;

    use super::{
        decode_offered_file_reply, encode_offered_file_reply, RiscOsChoices, RiscOsChoicesChange,
        RiscOsColours, RiscOsMachine, RiscOsMachineMode, RiscOsProfile, RiscOsRole,
        OFFERED_FILE_REPLY_TEXT_OFFSET, OPEN_TARGET_CLAIMANT, OPEN_TARGET_KIND_DOCUMENT,
        OPEN_TARGET_REPLY_CHOICES_END, OPEN_TARGET_REPLY_CHOICES_OFFSET,
        OPEN_TARGET_REPLY_FLAGS_OFFSET, OPEN_TARGET_REPLY_GRANT_OFFSET,
        OPEN_TARGET_REPLY_KIND_OFFSET, OPEN_TARGET_RUN, PLACE_DROPPED_GRANT_OFFSET,
        PLACE_DROPPED_NAME_LEN_OFFSET, WINDOW_OFFERED_FILE_REPLY_MAX,
    };
    use super::{
        decode_picked_file_reply, encode_picked_file_reply, PickedFile,
        PICKED_FILE_REPLY_HANDLE_OFFSET, PICK_PURPOSE_FOLDER, PICK_PURPOSE_FOLDER_PATH,
        PICK_PURPOSE_IMPORT, PICK_PURPOSE_SUBTREE, WINDOW_FOLDER_PICK_MAX,
        WINDOW_PICKED_FILE_REPLY_MAX,
    };
    use super::{
        decode_screensaver_reply, encode_screensaver_reply, SaverOrigin, SaverStanding,
        ScreensaverEntry, QUERY_SCREENSAVER_WIRE_LEN, SAVER_REPLY_CHOICE_LEN, SAVER_REPLY_FEEDS,
        SAVER_REPLY_OPTIONS, SAVER_REPLY_OPTION_COUNT, SAVER_REPLY_ORIGIN, SAVER_REPLY_PURPOSE,
        SAVER_REPLY_STANDING, SAVER_REPLY_TITLE_LEN, WINDOW_SCREENSAVER_REPLY_MAX,
    };
    use super::{
        DragOwnIcon, DragOwnSource, DragPicture, IconPath, DRAG_OWN_HEAD, DRAG_PICTURE_HEAD,
        DRAG_PICTURE_OWN, DRAG_PICTURE_PLACED, DRAG_PICTURE_STAMPED, DRAG_SHOWN_MAX, ICON_PATH_MAX,
    };
    use super::{
        LandingName, LandingOutcome, LandingStep, DROP_LANDING_DETAIL_OFFSET,
        DROP_LANDING_NAME_OFFSET, DROP_LANDING_STEP_OFFSET, LANDING_MAKING,
    };
    use super::{PreviewOutcome, PreviewSubject, SystemTask};
    use super::{ViewFilter, WindowView, RESIZE_INTERIM_AT, RESIZE_VIEW_AT};
    use crate::desktop::{Appearance, DesktopInfo};
    use crate::driver::display::{DamageList, DamageRect, DisplayFormat, MAX_DAMAGE_RECTS};
    use crate::elevate::{ElevateWords, ELEVATE_MAX_ARGS, ELEVATE_MAX_ARGV_BYTES};
    use crate::fs::DocumentStamp;
    use crate::input::{KeyInput, KeyValue, Modifiers, PhysicalKey, PointerButtonCode};
    use crate::pinboard_ipc::PinboardDocument;
    use crate::seat::SEATMGR_ENDPOINT;
    use crate::Errno;
    use crate::ProcId;

    /// One encoded request exactly as a caller sends it, so a test mutates
    /// and decodes the bytes that actually went out rather than a padded
    /// frame the protocol no longer has.
    ///
    /// It derefs to its own `len` bytes, and holds room for one more so
    /// [`over_long`](Frame::over_long) can append the byte an exact-length
    /// decode must refuse.
    #[derive(Copy, Clone)]
    struct Frame {
        bytes: [u8; WindowRequest::MAX_WIRE_LEN + 1],
        len: usize,
    }

    impl Frame {
        fn new(request: &WindowRequest) -> Self {
            let mut bytes = [0u8; WindowRequest::MAX_WIRE_LEN + 1];
            let len = request.encode(&mut bytes).expect("the max frame fits");
            assert_eq!(len, request.wire_len());
            Self { bytes, len }
        }

        /// The frame with `filler` appended: a byte past the operation's own
        /// end, which is a smuggled field however innocuous its value.
        fn over_long(mut self, filler: u8) -> Self {
            self.bytes[self.len] = filler;
            self.len += 1;
            self
        }

        /// The frame one byte short: truncation.
        fn truncated(mut self) -> Self {
            self.len -= 1;
            self
        }
    }

    impl core::ops::Deref for Frame {
        type Target = [u8];

        fn deref(&self) -> &[u8] {
            &self.bytes[..self.len]
        }
    }

    impl core::ops::DerefMut for Frame {
        fn deref_mut(&mut self) -> &mut [u8] {
            &mut self.bytes[..self.len]
        }
    }

    impl WindowRequest {
        /// This request encoded exactly as a caller sends it.
        fn frame(&self) -> Frame {
            Frame::new(self)
        }
    }

    fn sample_create() -> WindowRequest {
        sample_create_sized(WindowSizing::Fixed)
    }

    /// The same window, opened with `sizing`.
    fn sample_create_sized(sizing: WindowSizing) -> WindowRequest {
        WindowRequest::Create {
            window_id: super::object_id(4, 1),
            shm_handle: 7,
            event_endpoint: 0x900d,
            frame_count: 2,
            width_px: 320,
            height_px: 200,
            stride_bytes: 1280,
            format: DisplayFormat::Bgra8888,
            title: WindowTitle::new("Files").expect("a valid title"),
            sizing,
        }
    }

    /// Where one field of a `Create`'s sizing block lands in the frame.
    const fn create_sizing_at(within: usize) -> usize {
        CREATE_SIZING_OFFSET + within
    }

    /// The same window opened **resizable**, declaring the smallest client
    /// size the window manager may resize it to and no ceiling of its own.
    fn sample_create_min(min_width_px: u32, min_height_px: u32) -> WindowRequest {
        sample_create_sized(WindowSizing::Resizable {
            min_width_px,
            min_height_px,
            max_width_px: 0,
            max_height_px: 0,
        })
    }

    /// The same window opened **resizable** within a declared range.
    fn sample_create_ranged(
        min_width_px: u32,
        min_height_px: u32,
        max_width_px: u32,
        max_height_px: u32,
    ) -> WindowRequest {
        sample_create_sized(WindowSizing::Resizable {
            min_width_px,
            min_height_px,
            max_width_px,
            max_height_px,
        })
    }

    fn sample_present() -> WindowRequest {
        WindowRequest::Present {
            window_id: 3,
            frame_index: 1,
            serial: 9,
            damage: DamageList::new(&[DamageRect {
                x: 10,
                y: 20,
                width_px: 30,
                height_px: 40,
            }])
            .expect("one rectangle"),
        }
    }

    /// A present naming as many rectangles as one may.
    fn widest_present() -> WindowRequest {
        let rects: [DamageRect; MAX_DAMAGE_RECTS] = core::array::from_fn(|index| DamageRect {
            x: u32::try_from(index).expect("small") * 10,
            y: 4,
            width_px: 8,
            height_px: 2,
        });
        WindowRequest::Present {
            window_id: 3,
            frame_index: 0,
            serial: u64::MAX,
            damage: DamageList::new(&rects).expect("as many as one may"),
        }
    }

    fn sample_create_popup() -> WindowRequest {
        WindowRequest::CreatePopup {
            window_id: super::object_id(4, 2),
            parent_window_id: 3,
            shm_handle: 7,
            event_endpoint: 0x900d,
            frame_count: 2,
            width_px: 160,
            height_px: 96,
            stride_bytes: 640,
            format: DisplayFormat::Bgra8888,
            offset_x: -12,
            offset_y: 24,
        }
    }

    /// A tool window carried at `carry`, sized as `sizing` says.
    fn sample_create_tool(carry: Option<u32>, sizing: WindowSizing) -> WindowRequest {
        WindowRequest::CreateTool {
            window_id: super::object_id(4, 3),
            parent_window_id: 3,
            shm_handle: 7,
            event_endpoint: 0x900d,
            frame_count: 2,
            width_px: 180,
            height_px: 240,
            stride_bytes: 720,
            format: DisplayFormat::Bgra8888,
            offset_x: -40,
            offset_y: 32,
            carry,
            title: WindowTitle::new("Colour").expect("a title"),
            sizing,
        }
    }

    /// A window attached to window 3, `framed` or borderless.
    fn sample_create_attached(framed: bool) -> WindowRequest {
        attached_on(AttachedOn::Window(3), framed)
    }

    /// A window attached to `on`, `framed` or borderless.
    fn attached_on(on: AttachedOn, framed: bool) -> WindowRequest {
        WindowRequest::CreateAttached {
            window_id: super::object_id(4, 5),
            on,
            shm_handle: 7,
            event_endpoint: 0x900d,
            frame_count: 2,
            width_px: 300,
            height_px: 40,
            stride_bytes: 1200,
            format: DisplayFormat::Bgra8888,
            offset_x: -8,
            offset_y: -super::ATTACHED_OFFSET_MOST,
            framed,
        }
    }

    /// A range a tool window may be resized within.
    const TOOL_RANGE: WindowSizing = WindowSizing::Resizable {
        min_width_px: 60,
        min_height_px: 80,
        max_width_px: 400,
        max_height_px: 600,
    };

    /// Distinct tasks get distinct mailbox ids that embed the pid recoverably
    /// and never land on a reserved rendezvous, right up to the widest pid
    /// the kernel draws; only a derived id reads as one.
    #[test]
    fn event_endpoint_ids_are_distinct_per_task_and_never_reserved() {
        use super::{event_endpoint_for, is_event_endpoint};

        assert_ne!(event_endpoint_for(1), event_endpoint_for(2));
        for pid in [0u64, 1, 7, 0x0000_FFFF_FFFF, crate::PID_MAX] {
            let endpoint = event_endpoint_for(pid);
            assert!(!crate::ipc::is_reserved_endpoint(endpoint));
            assert_eq!(endpoint & crate::PID_MAX, pid);
            assert!(is_event_endpoint(endpoint));
        }
        assert!(!is_event_endpoint(WINDOW_ENDPOINT));
        assert!(
            !is_event_endpoint(event_endpoint_for(7) | (1 << 40)),
            "a bit between the pid and the tag"
        );
        assert!(!is_event_endpoint(
            crate::switchboard_ipc::command_endpoint_for(7)
        ));
    }

    #[test]
    fn magic_and_endpoint_are_frozen() {
        assert_eq!(WINDOW_REQUEST_MAGIC, u32::from_le_bytes(*b"WIN1"));
        assert_eq!(WINDOW_EVENT_MAGIC, u32::from_le_bytes(*b"WEV1"));
        // "WI" ASCII hex-spelled, the reserved-endpoint convention.
        assert_eq!(WINDOW_ENDPOINT, 0x5749_1001);
        assert!(crate::ipc::is_reserved_endpoint(WINDOW_ENDPOINT));
    }

    #[test]
    fn titles_validate_length_and_content() {
        assert_eq!(WindowTitle::new("").expect("empty is fine").as_str(), "");
        let widest = "w".repeat(WINDOW_TITLE_MAX);
        assert_eq!(
            WindowTitle::new(&widest).expect("max length fits").as_str(),
            widest
        );
        let over = "w".repeat(WINDOW_TITLE_MAX + 1);
        assert_eq!(
            WindowTitle::new(&over).unwrap_err(),
            Errno::LengthOutOfRange
        );
        assert_eq!(
            WindowTitle::new("bad\x1bescape").unwrap_err(),
            Errno::OutOfRange
        );
        assert_eq!(
            WindowTitle::new("two\nlines").unwrap_err(),
            Errno::OutOfRange
        );
    }

    /// A bounded label, for the rows under test.
    fn label(text: &str) -> AppMenuLabel {
        AppMenuLabel::new(text).expect("a valid label")
    }

    /// An enabled, unmarked, neutral row.
    fn item(id: u16, text: &str) -> AppMenuRow {
        AppMenuRow::Item(AppMenuItem::new(
            AppMenuItemId::new(id).expect("a valid id"),
            label(text),
            AppMenuSymbol::Open,
        ))
    }

    /// A menu with one row of every kind, a chain of submenus at the depth
    /// bound, and every marking — the shape the wire tests exercise.
    fn sample_menu() -> AppMenu {
        sample_menu_into(AppMenu::EMPTY)
    }

    /// Those same rows appended to `menu`, so one builder serves the untitled
    /// menu a declaration carries and the titled one an open does.
    fn sample_menu_into(mut menu: AppMenu) -> AppMenu {
        menu.push(AppMenuRow::Item(
            AppMenuItem::new(
                AppMenuItemId::new(1).expect("a valid id"),
                label("New window"),
                AppMenuSymbol::Open,
            )
            .with_shortcut(AppMenuShortcut::new("Ctrl Shift N").expect("a valid caption")),
        ))
        .expect("room for the first row");
        menu.push(AppMenuRow::Submenu {
            label: label("Display"),
            enabled: true,
            symbol: AppMenuSymbol::Open,
            reason: AppMenuReason::EMPTY,
        })
        .expect("room for a submenu");
        menu.push_under(
            AppMenuRow::Item(
                AppMenuItem::new(
                    AppMenuItemId::new(2).expect("a valid id"),
                    label("Full screen"),
                    AppMenuSymbol::Open,
                )
                .with_mark(AppMenuMark::Check),
            ),
            1,
        )
        .expect("room inside the submenu");
        // A submenu inside a submenu, to the depth bound: the whole point of
        // a chain, and what the one-level model could not express.
        menu.push_under(
            AppMenuRow::Submenu {
                label: label("Colour"),
                enabled: true,
                symbol: AppMenuSymbol::Open,
                reason: AppMenuReason::EMPTY,
            },
            1,
        )
        .expect("a nested submenu");
        menu.push_under(
            AppMenuRow::Item(
                AppMenuItem::new(
                    AppMenuItemId::new(3).expect("a valid id"),
                    label("Green"),
                    AppMenuSymbol::Open,
                )
                .with_mark(AppMenuMark::Radio)
                .disabled()
                .with_reason(AppMenuReason::new("No colour profile").expect("a valid reason")),
            ),
            3,
        )
        .expect("room inside the nested submenu");
        menu.push(AppMenuRow::Separator).expect("a separator");
        menu.push(AppMenuRow::Info).expect("an Info row");
        menu.push(AppMenuRow::Item(
            AppMenuItem::new(
                AppMenuItemId::new(4).expect("a valid id"),
                label("Quit"),
                AppMenuSymbol::Open,
            )
            .with_role(AppMenuRole::Destructive),
        ))
        .expect("room for Quit");
        menu
    }

    /// The sample declaration: the sample menu, delivered to a plain
    /// (non-reserved) endpoint, with every click the application's.
    fn sample_app_bar() -> AppBar {
        AppBar {
            event_endpoint: 0xE117_0000_0000_0009,
            click: AppBarClick::Open,
            menu: sample_menu(),
            revision: 0x5EED_0001,
        }
    }

    /// The declaration around `menu`, to the same plain endpoint.
    fn declaring(menu: &AppMenu) -> WindowRequest {
        WindowRequest::SetAppBar(AppBar {
            menu: *menu,
            ..sample_app_bar()
        })
    }

    /// A menu filled to the frame's own upper bound: every row the model
    /// holds, and the text block full to the byte.
    ///
    /// The rows fill as few plates as hold them, because a plate holds fewer
    /// rows than the menu does, and each row takes as much text as it can
    /// while leaving every later row a label, so the widest declaration is
    /// genuinely the widest.
    fn widest_menu() -> AppMenu {
        widest_menu_into(AppMenu::EMPTY)
    }

    /// Those same rows appended to `menu`, on the same terms as
    /// [`sample_menu_into`].
    fn widest_menu_into(mut menu: AppMenu) -> AppMenu {
        let wide = "l".repeat(APP_MENU_LABEL_MAX);
        // The root is one plate; each further one hangs off a row on it.
        let plates = APP_MENU_MAX_TOTAL_ROWS.div_ceil(APP_MENU_MAX_ROWS);
        for plate in 1..plates {
            menu.push(AppMenuRow::Submenu {
                label: label(&wide),
                enabled: true,
                symbol: AppMenuSymbol::Open,
                reason: AppMenuReason::EMPTY,
            })
            .unwrap_or_else(|error| panic!("room for plate {plate}: {error:?}"));
        }
        let mut used = APP_MENU_LABEL_MAX * (plates - 1);
        let (mut plate, mut on_plate) = (0, plates - 1);
        let mut id = 1u16;
        while menu.len() < APP_MENU_MAX_TOTAL_ROWS {
            let left = APP_MENU_MAX_TOTAL_ROWS - menu.len();
            let text = APP_MENU_TEXT_BYTES
                .saturating_sub(used)
                .saturating_sub(left - 1)
                .clamp(1, APP_MENU_LABEL_MAX);
            if on_plate == APP_MENU_MAX_ROWS {
                (plate, on_plate) = (plate + 1, 0);
            }
            let row = item(id, &wide[..text]);
            match plate {
                0 => menu.push(row),
                under => menu.push_under(row, under - 1),
            }
            .unwrap_or_else(|error| panic!("room on plate {plate}: {error:?}"));
            used += text;
            on_plate += 1;
            id += 1;
        }
        assert_eq!(menu.len(), APP_MENU_MAX_TOTAL_ROWS);
        assert_eq!(used, APP_MENU_TEXT_BYTES, "the text block fills exactly");
        menu
    }

    /// The sample menu under a title of its own — the shape only an open
    /// carries, since a declaration is titled from the signed manifest.
    fn sample_titled_menu() -> AppMenu {
        sample_menu_into(AppMenu::titled(label("Edit")))
    }

    /// The widest open: the widest menu the model holds, under the widest
    /// title a plate band can state.
    fn widest_open_menu() -> AppMenu {
        widest_menu_into(AppMenu::titled(label(&"t".repeat(APP_MENU_LABEL_MAX))))
    }

    /// The anchor the open tests use: a region, so the placement rule has an
    /// extent to hang a plate clear of.
    fn sample_anchor() -> WindowRegion {
        WindowRegion::new(-8, 24, 96, 20).expect("a representable anchor")
    }

    /// An open of `menu` for a window the caller owns, at [`sample_anchor`].
    fn opening(menu: &AppMenu) -> WindowRequest {
        WindowRequest::OpenMenu {
            anchor: MenuAnchor::Window {
                window_id: 3,
                region: sample_anchor(),
            },
            open_id: super::object_id(4, 5),
            menu: *menu,
        }
    }

    /// A bundle entry-point path in the system application store.
    fn sample_run_path() -> BundleRunPath {
        BundleRunPath::new("/System/Applications/view.app/Run").expect("a valid bundle path")
    }

    /// `raw` as a RISC OS file type.
    fn ft(raw: u16) -> crate::fs::Filetype {
        crate::fs::Filetype::new(raw).expect("twelve bits")
    }

    /// A picture of the class `asset`, standing `from` the press.
    fn picture(asset: &str, from: Option<(i32, i32)>) -> DragPicture {
        DragPicture {
            icon: IconAsset::new(asset).expect("a valid asset id"),
            from,
            own: None,
        }
    }

    /// A version of a file a listing may name, every field set.
    fn listed_stamp() -> DocumentStamp {
        DocumentStamp {
            size: u64::MAX,
            modified: crate::time::Time64::new(-1, 999_999_999).expect("canonical"),
            id: crate::fs::FileId {
                volume: [0xA5; 16],
                node: u64::MAX - 1,
            },
            content_gen: 7,
        }
    }

    /// The `source` at a path exactly as long as one may be, ending `leaf`.
    fn widest_own(source: DragOwnSource, leaf: &str, stamp: Option<DocumentStamp>) -> DragOwnIcon {
        let folder = "d".repeat(ICON_PATH_MAX - leaf.len() - 2);
        DragOwnIcon::new(source, &alloc::format!("/{folder}/{leaf}"), stamp)
            .expect("the widest own picture")
    }

    /// As many pictures as a drag shows, each named as long as an asset id
    /// may be, standing as far off as a place may or nowhere, and carrying the
    /// widest own picture, stamped and not, or none.
    fn widest_pictures() -> [DragPicture; DRAG_SHOWN_MAX] {
        let long = "a".repeat(ICON_ASSET_MAX);
        let stamp = Some(listed_stamp());
        [
            DragPicture {
                own: Some(widest_own(DragOwnSource::Bundle, "x.app", stamp)),
                ..picture(&long, Some((i32::MIN, i32::MAX)))
            },
            picture(&long, None),
            DragPicture {
                own: Some(widest_own(DragOwnSource::RiscOsApplication, "!x", None)),
                ..picture(&long, Some((i32::MAX, i32::MIN)))
            },
            DragPicture {
                own: Some(widest_own(DragOwnSource::Bundle, "x.app", stamp)),
                ..picture(&long, Some((0, 0)))
            },
        ]
    }

    /// As many formats as a save pick holds, each typed and naming as many
    /// extensions as one may, each as long as one may be.
    fn widest_formats() -> SaveFormats {
        let mut formats = SaveFormats::ANY;
        for slot in 0..SAVE_FORMATS_MAX {
            let filetype = u16::try_from(slot).expect("a file type");
            let mut format = SaveFormat::new(Some(ft(filetype)));
            for extension in 0..SAVE_EXTENSIONS_MAX {
                let mut code = [b'a'; SAVE_EXTENSION_MAX];
                code[0] = b'.';
                code[1] = b'0' + u8::try_from(slot).expect("a digit");
                code[2] = b'0' + u8::try_from(extension).expect("a digit");
                format
                    .push_extension(core::str::from_utf8(&code).expect("ASCII"))
                    .expect("an extension");
            }
            formats.push(format, slot == 3).expect("a format");
        }
        formats
    }

    /// The pick and drag requests [`each_request`] visits: each purpose, with
    /// the narrowest and widest name.
    fn each_pick_request(visit: &mut impl FnMut(WindowRequest)) {
        for purpose in [
            PickPurpose::Open,
            PickPurpose::Import,
            PickPurpose::Subtree,
            PickPurpose::FolderPath,
        ] {
            visit(WindowRequest::PickFile {
                window_id: 9,
                purpose,
            });
        }
        for (len, formats) in [
            (0, SaveFormats::ANY),
            (crate::FS_NAME_MAX, widest_formats()),
        ] {
            let name = DocumentName::new(&"n".repeat(len)).expect("a valid name");
            visit(WindowRequest::PickFile {
                window_id: 9,
                purpose: PickPurpose::Save {
                    suggested: name,
                    formats,
                },
            });
            let first = DocumentName::new(&"n".repeat(len.max(1))).expect("a valid name");
            visit(WindowRequest::BeginDrag {
                window_id: 9,
                items: DragItems::new(first, 1, true, [picture("file", None)])
                    .expect("one openable file"),
            });
            visit(WindowRequest::BeginDrag {
                window_id: 9,
                items: DragItems::new(first, u32::MAX, false, widest_pictures())
                    .and_then(|items| items.with_hidden_ending(len.max(1) - 1))
                    .expect("many items"),
            });
            for raw in [0, 0xFFB, 0xFFF] {
                let filetype = crate::fs::Filetype::new(raw).expect("twelve bits");
                visit(WindowRequest::BeginDrag {
                    window_id: 9,
                    items: DragItems::new(first, 1, true, [picture("file", Some((-3, 4)))])
                        .expect("one openable file")
                        .with_filetype(Some(filetype)),
                });
            }
        }
        visit(WindowRequest::TakePickedName { window_id: 9 });
        visit(WindowRequest::TakePickedFile { window_id: 9 });
        visit(WindowRequest::TakePickedPath { window_id: 9 });
        visit(WindowRequest::PickFile {
            window_id: 9,
            purpose: PickPurpose::Folder,
        });
        visit(WindowRequest::TakeDropTarget { window_id: 9 });
        for verdict in [
            None,
            Some(DropOperation::Copy),
            Some(DropOperation::Move),
            Some(DropOperation::Link),
        ] {
            visit(WindowRequest::DragVerdict {
                window_id: 9,
                serial: 3,
                verdict,
            });
        }
        visit(WindowRequest::QueryDragSpot {
            window_id: 9,
            serial: u32::MAX,
        });
        for accepts in [false, true] {
            visit(WindowRequest::SaveOfferAnswer {
                window_id: 9,
                serial: 4,
                accepts,
            });
        }
        for location in [0, u64::MAX] {
            visit(WindowRequest::SaveInto {
                window_id: 9,
                serial: u32::MAX,
                location,
            });
        }
    }

    /// The steps of a drop [`each_request`] visits: an item begun under the
    /// narrowest and widest name, each outcome, and the end.
    fn each_landing_request(visit: &mut impl FnMut(WindowRequest)) {
        for (item, len) in [(0, 1), (u32::MAX, crate::FS_NAME_MAX)] {
            let name = LandingName::new(&"n".repeat(len)).expect("a valid name");
            visit(WindowRequest::DropLanding {
                window_id: 9,
                serial: u32::MAX,
                step: LandingStep::Making { item, name },
            });
        }
        for outcome in [
            LandingOutcome::Created,
            LandingOutcome::Replaced,
            LandingOutcome::Merged,
            LandingOutcome::Skipped,
            LandingOutcome::Failed,
        ] {
            visit(WindowRequest::DropLanding {
                window_id: 9,
                serial: 4,
                step: LandingStep::Made { item: 2, outcome },
            });
        }
        visit(WindowRequest::DropLanding {
            window_id: 9,
            serial: 4,
            step: LandingStep::Ended,
        });
    }

    fn sample_create_dialog(modality: super::DialogModality) -> WindowRequest {
        WindowRequest::CreateDialog {
            window_id: super::object_id(4, 4),
            owner_window_id: 3,
            shm_handle: 7,
            event_endpoint: 0x900d,
            frame_count: 2,
            width_px: 420,
            height_px: 180,
            stride_bytes: 1680,
            format: DisplayFormat::Bgra8888,
            modality,
            title: WindowTitle::new("Go to Line").expect("a title"),
        }
    }

    /// Visit one of every operation that opens a window or a transient.
    fn each_opening_request(visit: &mut impl FnMut(WindowRequest)) {
        visit(sample_create());
        visit(sample_create_popup());
        visit(sample_create_tool(None, WindowSizing::Fixed));
        visit(sample_create_tool(Some(179), TOOL_RANGE));
        visit(sample_create_dialog(super::DialogModality::Modeless));
        visit(sample_create_dialog(super::DialogModality::OwnerModal));
        visit(sample_create_attached(false));
        visit(sample_create_attached(true));
        visit(attached_on(AttachedOn::Desktop, false));
    }

    /// Visit one of every operation the request codec encodes, including the
    /// narrowest and widest form of each variable-width one.
    ///
    /// Both the round-trip and the framing tests walk this one list, so an
    /// operation added without a framing test cannot slip through. Visited
    /// one at a time rather than collected: a request carries a whole menu
    /// inline, so a list of them is more than belongs on a stack frame.
    /// The requests that reach another application's instance: a bare
    /// hand-over, the narrowest and widest with a document, and a reveal.
    fn each_reach_request(visit: &mut impl FnMut(WindowRequest)) {
        visit(WindowRequest::HandOverLaunch {
            run_path: sample_run_path(),
            target: HandOverTarget::Bare,
        });
        visit(WindowRequest::HandOverLaunch {
            run_path: sample_run_path(),
            target: HandOverTarget::Document(HandOverDocument {
                name: DocumentName::new("holiday.png").expect("a valid name"),
                grant: core::num::NonZeroU64::new(7).expect("a handle"),
                writable: false,
            }),
        });
        visit(WindowRequest::HandOverLaunch {
            run_path: BundleRunPath::new(&"p".repeat(HAND_OVER_RUN_PATH_MAX))
                .expect("the widest path"),
            target: HandOverTarget::Document(HandOverDocument {
                name: DocumentName::new(&"n".repeat(crate::FS_NAME_MAX)).expect("the widest name"),
                grant: core::num::NonZeroU64::new(u64::MAX).expect("a handle"),
                writable: true,
            }),
        });
        visit(WindowRequest::HandOverLaunch {
            run_path: sample_run_path(),
            target: HandOverTarget::Document(HandOverDocument {
                name: DocumentName::new("").expect("an unnamed document"),
                grant: core::num::NonZeroU64::new(1).expect("a handle"),
                writable: false,
            }),
        });
        visit(WindowRequest::HandOverLaunch {
            run_path: sample_run_path(),
            target: HandOverTarget::Pane(
                PaneName::new(&"p".repeat(WINDOW_PANE_NAME_MAX)).expect("the widest pane"),
            ),
        });
        visit(WindowRequest::RevealDocument {
            window_id: 3,
            location: 12,
        });
    }

    /// Every request that places a window or declares its scroll bars.
    fn each_placement_request(visit: &mut impl FnMut(WindowRequest)) {
        visit(WindowRequest::PlaceWindow {
            window_id: 3,
            x: i32::MIN,
            y: 40,
        });
        visit(WindowRequest::MoveWindow {
            window_id: 3,
            dx: -40,
            dy: i32::MAX,
        });
        visit(WindowRequest::RestackWindow {
            window_id: 3,
            anchor: 4,
            place: StackPlace::InFront,
        });
        visit(WindowRequest::RestackWindow {
            window_id: 4,
            anchor: 3,
            place: StackPlace::Behind,
        });
        for bars in sample_scroll_bars() {
            visit(WindowRequest::SetScrollBars { window_id: 3, bars });
        }
        for furniture in [
            WindowFurniture::ALL,
            WindowFurniture {
                closes: false,
                minimizes: true,
                titled: false,
            },
        ] {
            visit(WindowRequest::SetFurniture {
                window_id: 3,
                furniture,
            });
        }
        visit(WindowRequest::PlaceAttached {
            window_id: 5,
            offset_x: -super::ATTACHED_OFFSET_MOST,
            offset_y: 7,
        });
    }

    fn each_request(mut visit: impl FnMut(WindowRequest)) {
        each_opening_request(&mut visit);
        visit(sample_present());
        visit(widest_present());
        visit(WindowRequest::Close { window_id: 9 });
        visit(WindowRequest::RemoveHostedSlot { slot_id: 5 });
        visit(WindowRequest::DropHostedDrag { window_id: 5 });
        visit(WindowRequest::SetWindowSlot {
            window_id: 9,
            slot_id: 5,
        });
        each_pick_request(&mut visit);
        each_landing_request(&mut visit);
        visit(WindowRequest::Resize {
            window_id: 3,
            shm_handle: 11,
            frame_count: 2,
            width_px: 640,
            height_px: 480,
            stride_bytes: 2560,
            format: DisplayFormat::Bgra8888,
            view: None,
            interim: false,
        });
        visit(WindowRequest::Resize {
            window_id: 3,
            shm_handle: 11,
            frame_count: 2,
            width_px: 640,
            height_px: 480,
            stride_bytes: 3584,
            format: DisplayFormat::Rgba8888,
            view: Some(sample_view()),
            interim: true,
        });
        visit(WindowRequest::SetSizing {
            window_id: 3,
            sizing: WindowSizing::Fixed,
        });
        each_placement_request(&mut visit);
        visit(WindowRequest::SetSizing {
            window_id: 3,
            sizing: WindowSizing::Resizable {
                min_width_px: 240,
                min_height_px: 160,
                max_width_px: 900,
                max_height_px: 700,
            },
        });
        visit(WindowRequest::SetTitle {
            window_id: 3,
            title: WindowTitle::new("").expect("an empty title"),
        });
        visit(WindowRequest::SetTitle {
            window_id: 3,
            title: WindowTitle::new(&"t".repeat(WINDOW_TITLE_MAX)).expect("the widest title"),
        });
        visit(WindowRequest::SetBackdropBlur {
            window_id: 5,
            radius_px: 0,
        });
        visit(WindowRequest::SetBackdropBlur {
            window_id: 5,
            radius_px: WINDOW_BACKDROP_BLUR_MAX_PX,
        });
        visit(declaring(&AppMenu::EMPTY));
        visit(WindowRequest::SetAppBar(sample_app_bar()));
        visit(declaring(&one_of_each_bare_row()));
        visit(declaring(&widest_menu()));
        visit(opening(&sample_titled_menu()));
        visit(opening(&one_of_each_bare_row()));
        visit(opening(&widest_open_menu()));
        visit(WindowRequest::TakeOpenTarget);
        visit(WindowRequest::OpenTargetsTaken);
        each_reach_request(&mut visit);
        visit(WindowRequest::SetTooltip {
            window_id: 3,
            region: sample_anchor(),
            text: TooltipText::new("Copy").expect("a valid tip"),
        });
        visit(WindowRequest::SetTooltip {
            window_id: 3,
            region: WindowRegion::new(0, 0, 0, 0).expect("the point case"),
            text: TooltipText::new("").expect("empty withdraws the tip"),
        });
        visit(WindowRequest::SetTooltip {
            window_id: 3,
            region: sample_anchor(),
            text: TooltipText::new(&"t".repeat(TOOLTIP_TEXT_MAX)).expect("the widest tip"),
        });
        visit(WindowRequest::Connect);
        each_seat_request(&mut visit);
        each_settings_request(&mut visit);
    }

    /// The requests reserved for the desktop's Settings, for [`each_request`]:
    /// the bare ones, an authorisation of every task with the widest words
    /// among them, and the take of what one printed.
    fn each_settings_request(visit: &mut impl FnMut(WindowRequest)) {
        visit(WindowRequest::QueryNotifySources);
        visit(WindowRequest::QueryScreensaver { index: u16::MAX });
        visit(WindowRequest::LockScreen);
        visit(WindowRequest::TakeZoneStore);
        visit(WindowRequest::RequestDocumentsFolder);
        visit(WindowRequest::QueryRiscOsApplications {
            filetype: crate::fs::Filetype::from_low_bits(0xFFF),
        });
        visit(WindowRequest::RiscOsApplicationSeen { location: u64::MAX });
        visit(WindowRequest::RememberRiscOsChoices {
            application: core::num::NonZeroU32::MAX,
            change: super::RiscOsChoicesChange {
                profile: Some(super::RiscOsProfile::Bits32),
                machine_mode: Some(super::RiscOsMachineMode::On(
                    super::RiscOsMachine::Archimedes,
                )),
                colours: None,
            },
        });
        let words = |args: &[&str]| ElevateWords::new(args).expect("within bounds");
        let wide = [b'w'; ELEVATE_MAX_ARGV_BYTES / ELEVATE_MAX_ARGS];
        let wide = core::str::from_utf8(&wide).expect("ascii");
        for task in [
            SystemTask::Configure(words(&["os.loginType", "text"])),
            SystemTask::Configure(words(&[wide; ELEVATE_MAX_ARGS])),
            SystemTask::ChangeAccount(words(&["--comment", "Ada L", "--", "ada"])),
            SystemTask::SetPassword(words(&["--record", "pbkdf2$1$AA$BB", "--", "ada"])),
            SystemTask::ShowAddressing,
            SystemTask::ShowAccounts,
            SystemTask::SetClock,
            SystemTask::Eject(words(&[
                "id::07070707-0707-0707-0707-070707070707/",
                "usb1",
            ])),
            SystemTask::Retitle(words(&[
                "id::07070707-0707-0707-0707-070707070707/",
                "HOLIDAY",
                "usb1",
            ])),
        ] {
            visit(WindowRequest::Authorise {
                window_id: core::num::NonZeroU64::new(9),
                task,
            });
            visit(WindowRequest::Authorise {
                window_id: None,
                task,
            });
        }
        visit(WindowRequest::TakeAuthorisedOutput {
            window_id: core::num::NonZeroU64::new(9),
        });
        visit(WindowRequest::TakeAuthorisedOutput { window_id: None });
    }

    /// The pointer-shape, activation and clipboard requests [`each_request`]
    /// visits.
    fn each_seat_request(visit: &mut impl FnMut(WindowRequest)) {
        visit(WindowRequest::SetCursor {
            window_id: 9,
            shape: CursorShape::Text,
        });
        for mode in [
            KeyboardMode::Text,
            KeyboardMode::TextAndHeld,
            KeyboardMode::Raw,
        ] {
            visit(WindowRequest::SetKeyboardMode { window_id: 9, mode });
        }
        for locked in [true, false] {
            visit(WindowRequest::LockPointer {
                window_id: 9,
                locked,
            });
        }
        visit(WindowRequest::ActivateWindow { window_id: 9 });
        visit(WindowRequest::TakeFrames { window_id: 9 });
        visit(WindowRequest::ReturnFrames {
            window_id: 9,
            set: 3,
        });
        for kind in [
            ClipboardKind::Text,
            ClipboardKind::Octets,
            ClipboardKind::Png,
        ] {
            visit(WindowRequest::SetClipboard {
                window_id: 9,
                shm_handle: 4,
                len: CLIPBOARD_MAX_BYTES as u64,
                kind,
            });
        }
        visit(WindowRequest::GetClipboard {
            window_id: 9,
            shm_handle: 4,
        });
    }

    /// A menu whose rows carry no text at all: the narrowest each kind gets,
    /// so the framing tests see a declaration with an empty text block.
    fn one_of_each_bare_row() -> AppMenu {
        let mut menu = AppMenu::EMPTY;
        menu.push(AppMenuRow::Separator).expect("a separator");
        menu.push(AppMenuRow::Info).expect("an Info row");
        menu
    }

    #[test]
    fn requests_round_trip() {
        each_request(|request| {
            let bytes = request.frame();
            assert_eq!(WindowRequest::from_bytes(&bytes), Ok(request));
        });
    }

    /// A drop's step is a known step for a named window, with a known outcome
    /// or a name; anything else is refused rather than read as one.
    #[test]
    fn a_drop_landing_refuses_what_no_step_is() {
        let name = LandingName::new("notes.txt").expect("a valid name");
        let making = WindowRequest::DropLanding {
            window_id: 9,
            serial: 4,
            step: LandingStep::Making { item: 1, name },
        };
        let made = WindowRequest::DropLanding {
            window_id: 9,
            serial: 4,
            step: LandingStep::Made {
                item: 1,
                outcome: LandingOutcome::Failed,
            },
        };
        let mut frame = making.frame();
        frame[DROP_LANDING_STEP_OFFSET] = 3;
        assert_eq!(
            WindowRequest::from_bytes(&frame),
            Err(Errno::OutOfRange),
            "no such step"
        );
        let mut frame = made.frame();
        frame[DROP_LANDING_DETAIL_OFFSET] = 5;
        assert_eq!(
            WindowRequest::from_bytes(&frame),
            Err(Errno::OutOfRange),
            "no such outcome"
        );
        let mut frame = made.frame();
        frame[DROP_LANDING_STEP_OFFSET] = LANDING_MAKING;
        frame[DROP_LANDING_DETAIL_OFFSET] = 0;
        assert_eq!(
            WindowRequest::from_bytes(&frame),
            Err(Errno::LengthOutOfRange),
            "an item lands under a name"
        );
        let mut frame = making.frame();
        frame[DROP_LANDING_NAME_OFFSET] = 0x07;
        assert_eq!(
            WindowRequest::from_bytes(&frame),
            Err(Errno::OutOfRange),
            "a name holds no control character"
        );
        let mut frame = making.frame();
        frame[8..16].fill(0);
        assert_eq!(
            WindowRequest::from_bytes(&frame),
            Err(Errno::OutOfRange),
            "a window is named"
        );
        assert_eq!(
            LandingName::new(""),
            Err(Errno::LengthOutOfRange),
            "no empty name is built"
        );
    }

    /// Every operation encodes to exactly its own declared length, and a
    /// frame that is not that length is refused either way: short is
    /// truncation, long is a field smuggled past the operation's end.
    ///
    /// The over-long case is checked with a zero filler as well as a set
    /// one, because it is the *length* that refuses — a decoder that
    /// tolerated trailing padding so long as it was zero is what this
    /// replaces.
    #[test]
    fn requests_are_framed_to_their_own_length() {
        each_request(|request| {
            let frame = request.frame();
            assert_eq!(frame.len(), request.wire_len());
            assert!(frame.len() <= WindowRequest::MAX_WIRE_LEN);
            for filler in [0, 1] {
                assert_eq!(
                    WindowRequest::from_bytes(&frame.over_long(filler)),
                    Err(Errno::BadMagic),
                    "an over-long frame must be refused: {request:?}"
                );
            }
            assert_eq!(
                WindowRequest::from_bytes(&frame.truncated()),
                Err(Errno::BufferTooSmall),
                "a truncated frame must be refused: {request:?}"
            );

            // No operation declares a byte it does not read: flipping the
            // final byte must change what decodes. Were a length larger
            // than its operand block, the tail would be unread padding —
            // which an exact-length decode would accept and no round-trip
            // would notice.
            let mut last = frame;
            let at = last.len() - 1;
            last[at] ^= 0xFF;
            assert_ne!(
                WindowRequest::from_bytes(&last),
                Ok(request),
                "the last byte of a frame must be read: {request:?}"
            );
        });
    }

    /// The hot path pays for what it carries and nothing more: a present is
    /// one short frame, not the widest operation's.
    ///
    /// Pinned because the cost is invisible at the call site — an operation
    /// added with a wider block would silently re-inflate every present if
    /// the frame were shared again.
    #[test]
    fn present_frames_are_short() {
        assert_eq!(sample_present().wire_len(), 48, "one rectangle");
        assert_eq!(widest_present().wire_len(), 160, "the most a present names");
        assert!(widest_present().wire_len() * 4 < WindowRequest::MAX_WIRE_LEN);
    }

    /// A menu holds its rows' text in one block, so neither the model nor
    /// the frame pays the widest label, caption and reason for every row a
    /// menu does not have.
    ///
    /// Pinned in bytes because the cost is invisible at the call site: the
    /// model rides inside every decoded `WindowRequest`, so a row that grew
    /// a fixed-width text field would multiply itself by the row bound and
    /// inflate the hot path's frame with it.
    #[test]
    fn a_menus_size_is_what_its_rows_say() {
        const ROWS: usize = APP_MENU_MAX_TOTAL_ROWS;
        const WIDEST_ROW_TEXT: usize =
            APP_MENU_LABEL_MAX + APP_MENU_SHORTCUT_MAX + APP_MENU_REASON_MAX;
        // Fixed-width row text would cost this much more than the shared
        // block does, and `WindowRequest` carries a menu inline.
        const { assert!(core::mem::size_of::<AppMenu>() < ROWS * WIDEST_ROW_TEXT / 2) };
        const { assert!(core::mem::size_of::<WindowRequest>() < 4096) };
        // The widest variant carries a menu plus a handful of words — the
        // window it belongs to and its anchor — so the enum's size is one
        // menu's. Fixed-width row text would have dwarfed the lot.
        assert!(
            core::mem::size_of::<WindowRequest>() < core::mem::size_of::<AppMenu>() + 64,
            "a request is one inline menu wide, not the product of the row bounds"
        );

        // A row's text costs its bytes, not its bounds.
        let mut menu = AppMenu::EMPTY;
        menu.push(item(1, "Cut")).expect("room");
        let one = declaring(&menu).wire_len();
        assert_eq!(one, app_bar_wire_len(1, "Cut".len()));
        menu.push(item(2, "Copy")).expect("room");
        assert_eq!(
            declaring(&menu).wire_len(),
            one + APP_MENU_ROW_WIRE_LEN + "Copy".len()
        );
    }

    /// An anchor is window-local geometry the session clamps, so any origin
    /// is legitimate — but its far edge must be a coordinate that exists, so
    /// the placement arithmetic has no unrepresentable input.
    #[test]
    fn menu_anchors_admit_any_origin_and_refuse_an_unrepresentable_edge() {
        let point = WindowRegion::new(-4096, -1, 0, 0).expect("a point off the client origin");
        assert_eq!((point.x(), point.y()), (-4096, -1));
        assert_eq!((point.width_px(), point.height_px()), (0, 0));
        let region = WindowRegion::new(i32::MIN, 0, u32::MAX, 0).expect("a region that fits");
        assert_eq!(region.width_px(), u32::MAX);

        for (x, y, width_px, height_px) in [
            (i32::MAX, 0, 1, 0),
            (0, i32::MAX, 0, 1),
            (1, 1, u32::MAX, 0),
            (1, 1, 0, u32::MAX),
        ] {
            assert_eq!(
                WindowRegion::new(x, y, width_px, height_px).unwrap_err(),
                Errno::LengthOutOfRange,
                "an unrepresentable far edge must be refused: {x},{y} {width_px}x{height_px}"
            );
        }
    }

    /// A menu's own title crosses the wire on an **open** and cannot cross on
    /// a declaration: the icon-bar menu is titled from the bundle's signed
    /// manifest, so an application titling one is refused rather than encoded
    /// and quietly retitled.
    #[test]
    fn a_menu_title_crosses_the_wire_only_on_an_open() {
        let titled = sample_titled_menu();
        assert_eq!(titled.title(), "Edit");
        let request = opening(&titled);
        let Ok(WindowRequest::OpenMenu {
            menu,
            anchor: MenuAnchor::Window { region: anchor, .. },
            ..
        }) = WindowRequest::from_bytes(&request.frame())
        else {
            panic!("an open round-trips");
        };
        assert_eq!(menu.title(), "Edit");
        assert_eq!(anchor, sample_anchor());

        // Untitled is admissible: the plate's band then states nothing.
        let plain = opening(&sample_menu());
        let Ok(WindowRequest::OpenMenu { menu, .. }) = WindowRequest::from_bytes(&plain.frame())
        else {
            panic!("an untitled open round-trips");
        };
        assert_eq!(menu.title(), "");

        // The same titled menu has no field to travel in on a declaration.
        let mut out = [0u8; WindowRequest::MAX_WIRE_LEN];
        assert_eq!(
            declaring(&titled).encode(&mut out),
            Err(Errno::OutOfRange),
            "a declaration cannot carry a title"
        );
    }

    /// An open with no rows would open nothing, so it is refused at both
    /// ends: a client cannot send one and a session cannot be made to
    /// receive one.
    #[test]
    fn an_open_with_no_rows_is_refused_at_both_ends() {
        let mut out = [0u8; WindowRequest::MAX_WIRE_LEN];
        assert_eq!(
            opening(&AppMenu::EMPTY).encode(&mut out),
            Err(Errno::OutOfRange)
        );
        // A declaration, by contrast, legitimately offers no menu at all.
        assert!(declaring(&AppMenu::EMPTY).encode(&mut out).is_ok());

        let mut rowless = opening(&sample_menu()).frame();
        rowless[OPEN_MENU_ROW_COUNT_OFFSET] = 0;
        assert_eq!(
            WindowRequest::from_bytes(&rowless),
            Err(Errno::OutOfRange),
            "and the decoder refuses one however it was framed"
        );
    }

    /// An open's length follows its rows, their text, and its title, and the
    /// widest of them is what the endpoint's receive bound is sized to.
    #[test]
    fn open_menu_frames_grow_with_their_menu_and_title() {
        let one_row = {
            let mut menu = AppMenu::EMPTY;
            menu.push(item(1, "Cut")).expect("room");
            opening(&menu).wire_len()
        };
        assert_eq!(one_row, open_menu_wire_len(1, "Cut".len(), 0));

        let titled = {
            let mut menu = AppMenu::titled(label("Edit"));
            menu.push(item(1, "Cut")).expect("room");
            opening(&menu).wire_len()
        };
        assert_eq!(titled, one_row + "Edit".len(), "a title costs its bytes");

        let widest = opening(&widest_open_menu());
        assert_eq!(widest.wire_len(), OPEN_MENU_MAX_WIRE_LEN);
        assert_eq!(
            OPEN_MENU_MAX_WIRE_LEN,
            WindowRequest::MAX_WIRE_LEN,
            "the widest open defines the endpoint's receive bound"
        );
        // And the hot path is untouched by carrying it.
        assert_eq!(
            sample_present().wire_len(),
            PRESENT_WIRE_LEN + PRESENT_RECT_LEN
        );
    }

    /// Every field an open states is bounded and checked, and a frame whose
    /// counts do not match its length is refused rather than read short.
    #[test]
    fn open_menu_refuses_every_malformed_frame() {
        let base = opening(&sample_titled_menu()).frame();
        assert!(WindowRequest::from_bytes(&base).is_ok());

        // Zero names no window.
        let mut nameless = base;
        put_u64(&mut nameless, 8, 0);
        assert_eq!(WindowRequest::from_bytes(&nameless), Err(Errno::OutOfRange));

        // An anchor whose far edge does not exist.
        let mut unplaceable = base;
        put_i32(&mut unplaceable, OPEN_MENU_ANCHOR_OFFSET, i32::MAX);
        assert_eq!(
            WindowRequest::from_bytes(&unplaceable),
            Err(Errno::LengthOutOfRange)
        );

        // Each of the three lengths is bounded before the frame's own length
        // is fixed against them, so an over-long count cannot be read into a
        // neighbouring field.
        for (at, over) in [
            (OPEN_MENU_TITLE_LEN_OFFSET, APP_MENU_LABEL_MAX + 1),
            (OPEN_MENU_ROW_COUNT_OFFSET, APP_MENU_MAX_TOTAL_ROWS + 1),
        ] {
            let mut greedy = base;
            greedy[at] = u8::try_from(over).expect("the bound fits a byte");
            assert_eq!(
                WindowRequest::from_bytes(&greedy),
                Err(Errno::LengthOutOfRange)
            );
        }
        let mut greedy = base;
        put_u16(
            &mut greedy,
            OPEN_MENU_TEXT_LEN_OFFSET,
            u16::try_from(APP_MENU_TEXT_BYTES + 1).expect("the bound fits"),
        );
        assert_eq!(
            WindowRequest::from_bytes(&greedy),
            Err(Errno::LengthOutOfRange)
        );

        // A count the frame's length contradicts.
        let mut miscounted = base;
        let text_len = read_u16(&miscounted, OPEN_MENU_TEXT_LEN_OFFSET);
        put_u16(&mut miscounted, OPEN_MENU_TEXT_LEN_OFFSET, text_len - 1);
        assert_eq!(WindowRequest::from_bytes(&miscounted), Err(Errno::BadMagic));

        // The title is held to the very validator a row label is: it lands in
        // session-drawn chrome, so an escape sequence in it is refused, never
        // sanitised.
        let mut escaped = base;
        let last = escaped.len() - 1;
        escaped[last] = 0x1b;
        assert_eq!(WindowRequest::from_bytes(&escaped), Err(Errno::OutOfRange));
    }

    #[test]
    fn every_menu_refusal_states_its_own_reason() {
        let reasons = [
            MenuRefusal::NoDisplay,
            MenuRefusal::SeatBusy,
            MenuRefusal::NoResources,
        ]
        .map(MenuRefusal::describe);
        assert!(reasons.iter().all(|reason| !reason.is_empty()));
        for (index, reason) in reasons.iter().enumerate() {
            assert!(!reasons[index + 1..].contains(reason), "{reason}");
        }
    }

    /// A chosen-and-kept row is not an answer: it names its open, the rows it
    /// was chosen from and its row, and nothing else, in the one fixed event
    /// frame.
    #[test]
    fn a_kept_choice_names_its_open_rows_and_row_and_fails_closed() {
        let event = WindowEvent::MenuChosen {
            owner: MenuOwner::Window(4),
            open_id: 11,
            revision: u32::MAX,
            item: AppMenuItemId::new(7).expect("a valid id"),
        };
        let bytes = event.to_le_bytes();
        assert_eq!(WindowEvent::from_bytes(&bytes), Ok(event));
        assert_eq!(read_u32(&bytes, MENU_ANSWER_REVISION_OFFSET), u32::MAX);
        assert_eq!(event.window_id(), Some(4));
        assert_eq!(bytes.len(), WindowEvent::WIRE_LEN);
        let mut nameless = bytes;
        put_u64(&mut nameless, 16, 0);
        assert_eq!(WindowEvent::from_bytes(&nameless), Err(Errno::OutOfRange));
        let mut idless = bytes;
        put_u16(&mut idless, MENU_CHOSEN_ITEM_OFFSET, 0);
        assert!(WindowEvent::from_bytes(&idless).is_err());
        let mut trailing = bytes;
        trailing[MENU_CHOSEN_WIRE_END] = 1;
        assert_eq!(WindowEvent::from_bytes(&trailing), Err(Errno::BadMagic));
    }

    /// A repeatable row; another row that cannot be one.
    fn kept_menu() -> AppMenu {
        let mut menu = AppMenu::titled(label("Machine"));
        let id = |id: u16| AppMenuItemId::new(id).expect("a valid id");
        let pause = AppMenuItem::new(id(1), label("Pause"), AppMenuSymbol::Pause)
            .with_mark(AppMenuMark::Check)
            .repeatable();
        menu.push(AppMenuRow::Item(pause))
            .expect("a repeatable row");
        menu.push(AppMenuRow::Item(AppMenuItem::new(
            id(2),
            label("Shut Down"),
            AppMenuSymbol::ShutDown,
        )))
        .expect("a plain row");
        menu
    }

    #[test]
    fn a_restate_carries_the_block_an_open_does_and_round_trips() {
        let menu = kept_menu();
        let restate = WindowRequest::RestateMenu {
            owner: MenuOwner::Window(4),
            open_id: 11,
            revision: 0x0102_0304,
            menu,
        };
        let frame = restate.frame();
        assert_eq!(WindowRequest::from_bytes(&frame), Ok(restate));
        assert_eq!(frame.len(), restate.wire_len());
        assert_eq!(read_u32(&frame, RESTATE_MENU_REVISION_OFFSET), 0x0102_0304);
        let open = WindowRequest::OpenMenu {
            anchor: MenuAnchor::Window {
                window_id: 4,
                region: WindowRegion::new(0, 0, 1, 1).expect("a region"),
            },
            open_id: 11,
            menu,
        }
        .frame();
        assert_eq!(
            &frame[RESTATE_MENU_MENU_OFFSET..],
            &open[OPEN_MENU_MENU_OFFSET..],
            "one menu block, laid out once"
        );
        let mut views = menu.rows().map(|(view, _)| view);
        assert!(matches!(views.next(), Some(AppMenuRowView::Item(item)) if item.repeatable));
        assert!(matches!(views.next(), Some(AppMenuRowView::Item(item)) if !item.repeatable));
        let mut long = [0u8; WindowRequest::MAX_WIRE_LEN];
        long[..frame.len()].copy_from_slice(&frame);
        assert!(
            WindowRequest::from_bytes(&long[..=frame.len()]).is_err(),
            "exact length"
        );
        let mut nameless = frame;
        put_u64(&mut nameless, RESTATE_MENU_ID_OFFSET, 0);
        assert_eq!(WindowRequest::from_bytes(&nameless), Err(Errno::OutOfRange));
        let empty = WindowRequest::RestateMenu {
            owner: MenuOwner::Window(4),
            open_id: 11,
            revision: 1,
            menu: AppMenu::EMPTY,
        };
        assert_eq!(
            empty.encode(&mut [0; WindowRequest::MAX_WIRE_LEN]),
            Err(Errno::OutOfRange)
        );
    }

    #[test]
    fn only_a_chooseable_row_whose_choice_is_not_its_field_is_repeatable() {
        let entry = AppMenuEntry::new(
            AppMenuItemId::new(9).expect("a valid id"),
            AppMenuEntryText::new("notes").expect("a name"),
        );
        let row = |entry: AppMenuEntry| {
            AppMenuRow::Item(
                AppMenuItem::new(
                    AppMenuItemId::new(3).expect("a valid id"),
                    label("Rename"),
                    AppMenuSymbol::Rename,
                )
                .with_entry(entry)
                .repeatable(),
            )
        };
        let mut menu = AppMenu::EMPTY;
        assert!(menu.push(row(entry)).is_ok(), "a field it opens on arrival");
        let mut choosing = AppMenu::EMPTY;
        assert_eq!(
            choosing.push(row(entry.opened_by_choosing())),
            Err(Errno::OutOfRange),
            "its choice is the field"
        );
        let open = WindowRequest::OpenMenu {
            anchor: MenuAnchor::Window {
                window_id: 4,
                region: WindowRegion::new(0, 0, 1, 1).expect("a region"),
            },
            open_id: 11,
            menu: kept_menu(),
        }
        .frame();
        let flags_at = OPEN_MENU_ROWS_OFFSET + APP_MENU_ROW_FLAGS_OFFSET;
        let mut submenu = open;
        submenu[OPEN_MENU_ROWS_OFFSET] = APP_MENU_KIND_SUBMENU;
        put_u16(
            &mut submenu,
            OPEN_MENU_ROWS_OFFSET + APP_MENU_ROW_ID_OFFSET,
            0,
        );
        submenu[flags_at] &= !(APP_MENU_ROW_MARK_MASK);
        assert!(
            WindowRequest::from_bytes(&submenu).is_err(),
            "a submenu row carrying the flag is refused"
        );
        submenu[flags_at] &= !APP_MENU_ROW_FLAG_REPEATABLE;
        assert!(
            WindowRequest::from_bytes(&submenu).is_ok(),
            "the same row without it is a submenu"
        );
    }

    /// An outcome is one of exactly three answers, each stating only the
    /// field its own case carries, so a session cannot name a chosen row and
    /// a refusal in the same breath.
    #[test]
    fn menu_outcomes_round_trip_and_fail_closed() {
        let outcomes = [
            MenuOutcome::Chosen(AppMenuItemId::new(7).expect("a valid id")),
            MenuOutcome::Entered(AppMenuItemId::new(9).expect("a valid id")),
            MenuOutcome::Dismissed,
            MenuOutcome::Refused(MenuRefusal::NoDisplay),
            MenuOutcome::Refused(MenuRefusal::SeatBusy),
            MenuOutcome::Refused(MenuRefusal::NoResources),
        ];
        for (outcome, revision) in outcomes.into_iter().zip([0, 1, 2, 3, 4, u32::MAX]) {
            let event = WindowEvent::MenuClosed {
                owner: MenuOwner::Window(4),
                open_id: 11,
                revision,
                outcome,
            };
            let bytes = event.to_le_bytes();
            assert_eq!(WindowEvent::from_bytes(&bytes), Ok(event));
            assert_eq!(event.window_id(), Some(4));
            // The one fixed event frame still holds it: an outcome costs no
            // other event a byte.
            assert_eq!(bytes.len(), WindowEvent::WIRE_LEN);
        }

        let base = WindowEvent::MenuClosed {
            owner: MenuOwner::Window(4),
            open_id: 11,
            revision: 0,
            outcome: MenuOutcome::Chosen(AppMenuItemId::new(7).expect("a valid id")),
        }
        .to_le_bytes();

        // An open id of zero answers no open.
        let mut nameless = base;
        put_u64(&mut nameless, 16, 0);
        assert_eq!(WindowEvent::from_bytes(&nameless), Err(Errno::OutOfRange));

        // An outcome discriminant outside the closed set, and a refusal
        // reason outside its own, are refused rather than guessed at.
        for kind in [0, 5, u16::MAX] {
            let mut unknown = base;
            put_u16(&mut unknown, MENU_CLOSED_OUTCOME_OFFSET, kind);
            assert_eq!(WindowEvent::from_bytes(&unknown), Err(Errno::OutOfRange));
        }
        for reason in [0, 4, u16::MAX] {
            let mut refused = base;
            put_u16(&mut refused, MENU_CLOSED_OUTCOME_OFFSET, 3);
            put_u16(&mut refused, MENU_CLOSED_ITEM_OFFSET, 0);
            put_u16(&mut refused, MENU_CLOSED_REFUSAL_OFFSET, reason);
            assert_eq!(WindowEvent::from_bytes(&refused), Err(Errno::OutOfRange));
        }

        // A chosen row with no id, and a case stating a field it does not
        // carry, are each refused.
        let mut idless = base;
        put_u16(&mut idless, MENU_CLOSED_ITEM_OFFSET, 0);
        assert_eq!(WindowEvent::from_bytes(&idless), Err(Errno::OutOfRange));
        for (kind, item, refusal) in [
            (1, 7, 1),
            (2, 7, 0),
            (2, 0, 1),
            (3, 7, 1),
            (4, 7, 1),
            (4, 0, 0),
        ] {
            let mut crossed = base;
            put_u16(&mut crossed, MENU_CLOSED_OUTCOME_OFFSET, kind);
            put_u16(&mut crossed, MENU_CLOSED_ITEM_OFFSET, item);
            put_u16(&mut crossed, MENU_CLOSED_REFUSAL_OFFSET, refusal);
            assert_eq!(
                WindowEvent::from_bytes(&crossed),
                Err(Errno::OutOfRange),
                "kind {kind} may not state item {item} and refusal {refusal}"
            );
        }

        // The reserved tail past the outcome's own block stays zero.
        let mut dirty = base;
        dirty[MENU_CLOSED_WIRE_END] = 1;
        assert_eq!(WindowEvent::from_bytes(&dirty), Err(Errno::BadMagic));
    }

    /// A handle reply refuses a corrupt frame and the zero handle.
    #[test]
    fn a_handle_reply_round_trips_and_fails_closed() {
        assert_eq!(decode_handle_reply(&encode_handle_reply(Ok(9))), Ok(9));
        assert_eq!(
            decode_handle_reply(&encode_handle_reply(Ok(0))),
            Err(Errno::OutOfRange),
            "zero names no handle"
        );
        assert_eq!(
            decode_handle_reply(&encode_handle_reply(Err(Errno::NotFound))),
            Err(Errno::NotFound)
        );
        assert_eq!(
            decode_handle_reply(&[0u8; WINDOW_HANDLE_REPLY_LEN - 1]),
            Err(Errno::BufferTooSmall)
        );
    }

    /// A declaration's length follows its rows and their text, so the rows a
    /// menu does not have and the text they do not say cost nothing.
    #[test]
    fn app_bar_frames_grow_with_their_rows() {
        let empty = declaring(&AppMenu::EMPTY);
        let widest = declaring(&widest_menu());
        assert_eq!(empty.wire_len(), app_bar_wire_len(0, 0));
        assert_eq!(
            widest.wire_len(),
            app_bar_wire_len(APP_MENU_MAX_TOTAL_ROWS, APP_MENU_TEXT_BYTES),
            "the widest menu fills both bounds"
        );
        assert!(empty.wire_len() < widest.wire_len());
        assert!(widest.wire_len() <= WindowRequest::MAX_WIRE_LEN);
    }

    /// Encoding into a buffer that cannot hold the frame fails closed
    /// rather than writing a partial request.
    #[test]
    fn encode_refuses_a_short_buffer() {
        let request = sample_present();
        let mut out = [0u8; PRESENT_WIRE_LEN - 1];
        assert_eq!(request.encode(&mut out), Err(Errno::BufferTooSmall));
        assert!(out.iter().all(|&b| b == 0));
    }

    /// A menu's own title is the application's name for that menu, and a
    /// submenu's plate takes its parent row's label instead of stating one.
    ///
    /// The icon-bar declaration cannot carry a title at all: that menu is
    /// titled from the bundle's signed manifest, so a titled menu handed to
    /// it is refused rather than encoded and quietly retitled — an
    /// application must not be able to title system chrome as something it
    /// is not.
    #[test]
    fn a_menus_title_is_its_own_and_never_the_bars() {
        assert!(AppMenu::EMPTY.title().is_empty());
        let mut titled = AppMenu::titled(label("Edit"));
        assert_eq!(titled.title(), "Edit");
        titled.push(item(1, "Cut")).expect("room");
        assert_eq!(titled.title(), "Edit", "rows do not disturb the title");

        let mut out = [0u8; WindowRequest::MAX_WIRE_LEN];
        assert_eq!(
            declaring(&titled).encode(&mut out),
            Err(Errno::OutOfRange),
            "a declaration may not carry a title"
        );
        assert!(out.iter().all(|&b| b == 0), "and writes nothing");

        // The submenu row's label is the plate's title, so no decoded menu
        // has a title of its own.
        let decoded = WindowRequest::from_bytes(&declaring(&sample_menu()).frame());
        let Ok(WindowRequest::SetAppBar(bar)) = decoded else {
            panic!("the sample declaration decodes");
        };
        assert!(bar.menu.title().is_empty());
    }

    /// The rows a menu reports back are exactly the rows it was given, text
    /// and marking and depth included.
    #[test]
    fn a_menu_reports_the_rows_it_was_given() {
        let menu = sample_menu();
        assert_eq!(menu.rows().count(), menu.len());
        let row = |at: usize| menu.rows().nth(at).expect("a declared row");
        let AppMenuRowView::Item(first) = row(0).0 else {
            panic!("the first row is an item");
        };
        assert_eq!(first.label, "New window");
        assert_eq!(first.shortcut, "Ctrl Shift N");
        assert_eq!(first.reason, "");
        assert!(first.enabled);
        assert_eq!(first.role, AppMenuRole::Neutral);
        assert_eq!(row(0).1, None);

        let AppMenuRowView::Item(deep) = row(4).0 else {
            panic!("the nested row is an item");
        };
        assert_eq!(deep.label, "Green");
        assert_eq!(deep.reason, "No colour profile");
        assert_eq!(deep.mark, AppMenuMark::Radio);
        assert!(!deep.enabled);
        // The chain the parents spell: row 4 is on row 3's plate, row 3 on
        // row 1's, and row 1 on the root — three plates deep.
        assert_eq!(row(4).1, Some(3));
        assert_eq!(row(3).1, Some(1));
        assert_eq!(row(1).1, None);

        let AppMenuRowView::Item(last) = row(menu.len() - 1).0 else {
            panic!("the last row is an item");
        };
        assert_eq!(last.role, AppMenuRole::Destructive);
        assert!(matches!(row(5).0, AppMenuRowView::Separator));
        assert!(matches!(row(6).0, AppMenuRowView::Info));

        // Every field a menu reports is still a value its own validator
        // would accept, because the block holds only what one wrote.
        for (row, _) in menu.rows() {
            if let AppMenuRowView::Item(item) = row {
                assert!(AppMenuLabel::new(item.label).is_ok());
                assert!(AppMenuShortcut::new(item.shortcut).is_ok());
                assert!(AppMenuReason::new(item.reason).is_ok());
            }
        }
    }

    /// A row names a class picture by its asset id, which crosses the wire
    /// as what it is — never as a bundle path a desktop might read.
    #[test]
    fn a_row_names_a_class_picture_by_its_asset_id() {
        let mut menu = AppMenu::titled(label("Files"));
        menu.push(AppMenuRow::Item(
            AppMenuItem::new(
                AppMenuItemId::new(1).expect("a valid id"),
                label("Home"),
                AppMenuSymbol::Open,
            )
            .with_icon_asset(IconAsset::new("folder").expect("a valid id")),
        ))
        .expect("room for the row");
        menu.push(AppMenuRow::Item(AppMenuItem::new(
            AppMenuItemId::new(2).expect("a valid id"),
            label("Plain"),
            AppMenuSymbol::Open,
        )))
        .expect("room for the row");
        let Ok(WindowRequest::OpenMenu { menu: back, .. }) =
            WindowRequest::from_bytes(&opening(&menu).frame())
        else {
            panic!("the open decodes");
        };
        let icon = |at: usize| match back.rows().nth(at).expect("a declared row").0 {
            AppMenuRowView::Item(item) => item.icon,
            other => panic!("an item, not {other:?}"),
        };
        assert_eq!(icon(0), AppMenuIconView::Asset("folder"));
        assert_eq!(icon(1), AppMenuIconView::None);
        assert!(IconAsset::new("").is_err(), "an asset is named");
        assert!(IconAsset::new(&"a".repeat(ICON_ASSET_MAX + 1)).is_err());
    }

    /// A row draws a RISC OS application's sprite by naming its folder, which
    /// is never read as a bundle; a row claiming both sources is refused.
    #[test]
    fn a_row_names_a_risc_os_application_by_its_folder() {
        let mut menu = AppMenu::titled(label("Open With"));
        let folder = "/Users/ada/Home/Apps/!Edit";
        menu.push(AppMenuRow::Item(
            AppMenuItem::new(
                AppMenuItemId::new(1).expect("a valid id"),
                label("Edit"),
                AppMenuSymbol::Open,
            )
            .with_icon_riscos_application(IconPath::new(folder).expect("a valid path")),
        ))
        .expect("room for the row");
        let frame = opening(&menu).frame();
        let Ok(WindowRequest::OpenMenu { menu: back, .. }) = WindowRequest::from_bytes(&frame)
        else {
            panic!("the open decodes");
        };
        let AppMenuRowView::Item(item) = back.rows().next().expect("the row").0 else {
            panic!("an item");
        };
        assert_eq!(item.icon, AppMenuIconView::RiscOsApplication(folder));
        let mut both = frame;
        both[OPEN_MENU_ROWS_OFFSET + APP_MENU_ROW_FLAGS_OFFSET] |= APP_MENU_ROW_FLAG_ASSET;
        assert!(WindowRequest::from_bytes(&both).is_err(), "two sources");
    }

    /// The asset flag is a property of a chooseable row's picture: on a row
    /// with no picture, or a row of another kind, it is refused.
    #[test]
    fn an_asset_flag_with_nothing_to_name_is_refused() {
        let mut menu = AppMenu::titled(label("Files"));
        menu.push(AppMenuRow::Item(AppMenuItem::new(
            AppMenuItemId::new(1).expect("a valid id"),
            label("Plain"),
            AppMenuSymbol::Open,
        )))
        .expect("room for the row");
        menu.push(AppMenuRow::Separator).expect("room for the rule");
        let frame = opening(&menu).frame();
        for record in 0..2 {
            let mut flagged = frame;
            flagged[OPEN_MENU_ROWS_OFFSET
                + record * APP_MENU_ROW_WIRE_LEN
                + APP_MENU_ROW_FLAGS_OFFSET] |= APP_MENU_ROW_FLAG_ASSET;
            assert!(
                WindowRequest::from_bytes(&flagged).is_err(),
                "row {record} flagged with no asset id"
            );
        }
    }

    /// An item's and a submenu's function crosses the wire as itself.
    #[test]
    fn a_rows_function_survives_the_wire() {
        let mut menu = AppMenu::titled(label("Files"));
        menu.push(AppMenuRow::Submenu {
            label: label("Display"),
            enabled: true,
            symbol: AppMenuSymbol::Display,
            reason: AppMenuReason::EMPTY,
        })
        .expect("room for the submenu");
        menu.push_under(
            AppMenuRow::Item(AppMenuItem::new(
                AppMenuItemId::new(1).expect("a valid id"),
                label("List"),
                AppMenuSymbol::List,
            )),
            0,
        )
        .expect("room for the row");
        let Ok(WindowRequest::OpenMenu { menu: back, .. }) =
            WindowRequest::from_bytes(&opening(&menu).frame())
        else {
            panic!("the open decodes");
        };
        let mut symbols = back.rows().map(|(row, _)| match row {
            AppMenuRowView::Submenu { symbol, .. } => Some(symbol),
            AppMenuRowView::Item(item) => item.symbol,
            AppMenuRowView::Separator | AppMenuRowView::Info => None,
        });
        assert_eq!(symbols.next(), Some(Some(AppMenuSymbol::Display)));
        assert_eq!(symbols.next(), Some(Some(AppMenuSymbol::List)));
        assert_eq!(symbols.next(), None);
    }

    /// A row that states a function must name one the vocabulary holds, and a
    /// row that states none must carry zero, so a row has one encoding. A
    /// chooseable row stating zero states no function: the engine admits it
    /// only from a host.
    #[test]
    fn a_function_out_of_place_or_past_the_vocabulary_is_refused() {
        let mut menu = AppMenu::titled(label("Files"));
        menu.push(AppMenuRow::Submenu {
            label: label("New"),
            enabled: true,
            symbol: AppMenuSymbol::NewDocument,
            reason: AppMenuReason::EMPTY,
        })
        .expect("room for the submenu");
        menu.push(AppMenuRow::Item(AppMenuItem::new(
            AppMenuItemId::new(1).expect("a valid id"),
            label("Plain"),
            AppMenuSymbol::Open,
        )))
        .expect("room for the row");
        menu.push(AppMenuRow::Separator).expect("room for the rule");
        menu.push(AppMenuRow::Info).expect("room for the info row");
        let frame = opening(&menu).frame();
        let past = u16::try_from(AppMenuSymbol::ALL.len() + 1).expect("fits");
        let symbol_at = |record: usize| {
            OPEN_MENU_ROWS_OFFSET + record * APP_MENU_ROW_WIRE_LEN + APP_MENU_ROW_SYMBOL_OFFSET
        };
        for (record, refused) in [(0, 0), (0, past), (1, past), (2, 1), (3, 1)] {
            let mut altered = frame;
            put_u16(&mut altered, symbol_at(record), refused);
            assert_eq!(
                WindowRequest::from_bytes(&altered),
                Err(Errno::OutOfRange),
                "row {record} stating function {refused}"
            );
        }
        assert!(
            WindowRequest::from_bytes(&frame).is_ok(),
            "the frame itself decodes"
        );
        let mut unstated = frame;
        put_u16(&mut unstated, symbol_at(1), 0);
        let Ok(WindowRequest::OpenMenu { menu, .. }) = WindowRequest::from_bytes(&unstated) else {
            panic!("a row stating no function decodes");
        };
        assert!(!menu.states_every_function());
        assert!(matches!(
            menu.rows().nth(1),
            Some((AppMenuRowView::Item(item), None)) if item.symbol.is_none()
        ));
    }

    /// A quick-entry field's opening selection lies on its text's character
    /// boundaries, in order, inside the text, and a row with no field states
    /// none — whether built or decoded, so a selection has one encoding.
    #[test]
    fn an_entry_selection_off_its_text_is_refused() {
        let initial = AppMenuEntryText::new("na\u{ef}ve.txt").expect("a valid name");
        let entry = AppMenuEntry::new(AppMenuItemId::new(9).expect("a valid id"), initial);
        let reversed = core::ops::Range { start: 5, end: 2 };
        for refused in [3..3, 0..12, reversed] {
            assert_eq!(
                entry.with_selection(refused.clone()),
                Err(Errno::OutOfRange),
                "building with {refused:?}"
            );
        }
        let mut menu = AppMenu::titled(label("Files"));
        menu.push(AppMenuRow::Item(
            AppMenuItem::new(
                AppMenuItemId::new(1).expect("a valid id"),
                label("Rename"),
                AppMenuSymbol::Rename,
            )
            .with_entry(entry.with_selection(0..6).expect("the stem")),
        ))
        .expect("room for the rename row");
        menu.push(AppMenuRow::Item(AppMenuItem::new(
            AppMenuItemId::new(2).expect("a valid id"),
            label("Plain"),
            AppMenuSymbol::Open,
        )))
        .expect("room for the row");
        let frame = opening(&menu).frame();
        assert!(
            WindowRequest::from_bytes(&frame).is_ok(),
            "the frame itself decodes"
        );
        let selected_at = |record: usize| {
            OPEN_MENU_ROWS_OFFSET
                + record * APP_MENU_ROW_WIRE_LEN
                + APP_MENU_ROW_ENTRY_SELECTED_OFFSET
        };
        for (record, start, end) in [(0, 3, 3), (0, 0, 12), (0, 5, 2), (1, 0, 1), (1, 1, 1)] {
            let mut altered = frame;
            altered[selected_at(record)] = start;
            altered[selected_at(record) + 1] = end;
            assert_eq!(
                WindowRequest::from_bytes(&altered),
                Err(Errno::OutOfRange),
                "row {record} selecting {start}..{end}"
            );
        }
    }

    /// A row may be chooseable *and* open a plate, and a chooseable row may
    /// carry a quick-entry field and name the bundle its icon comes from —
    /// all of it surviving the wire unchanged.
    ///
    /// The ids are what make the two answers a dual row can give
    /// distinguishable, so the entry's id is checked to be its own rather
    /// than the row's.
    #[test]
    fn a_row_carries_an_entry_a_bundle_and_children_of_its_own() {
        let mut menu = AppMenu::titled(label("Files"));
        menu.push(AppMenuRow::Item(
            AppMenuItem::new(
                AppMenuItemId::new(1).expect("a valid id"),
                label("Rename"),
                AppMenuSymbol::Open,
            )
            .with_shortcut(AppMenuShortcut::new("F2").expect("a valid caption"))
            .with_entry(
                AppMenuEntry::new(
                    AppMenuItemId::new(90).expect("a valid id"),
                    AppMenuEntryText::new("report.txt").expect("a valid name"),
                )
                .with_selection(0..6)
                .expect("the stem lies on the name's boundaries"),
            ),
        ))
        .expect("room for the rename row");
        menu.push(AppMenuRow::Item(AppMenuItem::new(
            AppMenuItemId::new(2).expect("a valid id"),
            label("Open With\u{2026}"),
            AppMenuSymbol::Open,
        )))
        .expect("room for the chooser row");
        menu.push_under(
            AppMenuRow::Item(
                AppMenuItem::new(
                    AppMenuItemId::new(50).expect("a valid id"),
                    label("View"),
                    AppMenuSymbol::Open,
                )
                .with_icon_bundle(
                    IconPath::new("/System/Applications/view.app").expect("a valid path"),
                ),
            ),
            1,
        )
        .expect("a candidate under the chooser row");

        let Ok(WindowRequest::OpenMenu { menu: back, .. }) =
            WindowRequest::from_bytes(&opening(&menu).frame())
        else {
            panic!("the open decodes");
        };
        let row = |at: usize| back.rows().nth(at).expect("a declared row").0;
        let AppMenuRowView::Item(rename) = row(0) else {
            panic!("the first row is an item");
        };
        let entry = rename.entry.expect("the rename row carries a field");
        assert_eq!(rename.id.get(), 1, "the row keeps its own id");
        assert_eq!(entry.id.get(), 90, "and the field carries its own");
        assert_eq!(entry.initial, "report.txt");
        assert_eq!(
            entry.selected.range(),
            0..6,
            "opening with its stem selected"
        );
        assert_eq!(rename.shortcut, "F2", "beside the caption it already had");
        assert_eq!(rename.icon, AppMenuIconView::None);

        let AppMenuRowView::Item(candidate) = row(2) else {
            panic!("the candidate is an item");
        };
        assert_eq!(
            candidate.icon,
            AppMenuIconView::Bundle("/System/Applications/view.app")
        );
        assert!(candidate.entry.is_none());
        assert_eq!(
            back.rows().nth(2).expect("a declared row").1,
            Some(1),
            "filed under the chooser row, which is an item"
        );
    }

    /// A row whose choosing opens its field says so across the wire, and the
    /// saying is refused on a row with no field for it to open.
    #[test]
    fn a_row_opened_for_its_field_survives_the_wire_and_needs_a_field() {
        let mut menu = AppMenu::titled(label("Files"));
        menu.push(AppMenuRow::Item(
            AppMenuItem::new(
                AppMenuItemId::new(1).expect("a valid id"),
                label("Title"),
                AppMenuSymbol::Rename,
            )
            .with_entry(
                AppMenuEntry::new(
                    AppMenuItemId::new(2).expect("a valid id"),
                    AppMenuEntryText::new("Workbench").expect("a valid title"),
                )
                .opened_by_choosing(),
            ),
        ))
        .expect("room for the title row");
        menu.push(AppMenuRow::Item(AppMenuItem::new(
            AppMenuItemId::new(3).expect("a valid id"),
            label("Plain"),
            AppMenuSymbol::Open,
        )))
        .expect("room for the row");
        let frame = opening(&menu).frame();
        let Ok(WindowRequest::OpenMenu { menu: back, .. }) = WindowRequest::from_bytes(&frame)
        else {
            panic!("the open decodes");
        };
        let entries = back
            .rows()
            .map(|(row, _)| match row {
                AppMenuRowView::Item(item) => item.entry.map(|entry| entry.opens_on_choose),
                _ => None,
            })
            .collect::<alloc::vec::Vec<_>>();
        assert_eq!(entries, [Some(true), None]);

        let flags_at = OPEN_MENU_ROWS_OFFSET + APP_MENU_ROW_WIRE_LEN + APP_MENU_ROW_FLAGS_OFFSET;
        let mut fieldless = frame;
        fieldless[flags_at] |= APP_MENU_ROW_FLAG_OPENS_ENTRY;
        assert_eq!(
            WindowRequest::from_bytes(&fieldless),
            Err(Errno::OutOfRange),
            "a row with no field has nothing to open"
        );
    }

    /// The shapes a dual row must not have: two answers spelling the same
    /// id, a second child beside a quick-entry field, and a field with no id
    /// to answer with.
    #[test]
    fn a_dual_row_refuses_an_ambiguous_shape() {
        let entry = |id: u16, initial: &str| {
            AppMenuEntry::new(
                AppMenuItemId::new(id).expect("a valid id"),
                AppMenuEntryText::new(initial).expect("a valid name"),
            )
        };
        let renaming = |row: u16, field: u16| {
            AppMenuRow::Item(
                AppMenuItem::new(
                    AppMenuItemId::new(row).expect("a valid id"),
                    label("Rename"),
                    AppMenuSymbol::Open,
                )
                .with_entry(entry(field, "x")),
            )
        };

        // A row's own id and its field's must differ, or one outcome could
        // mean either.
        let mut menu = AppMenu::EMPTY;
        assert_eq!(menu.push(renaming(7, 7)), Err(Errno::OutOfRange));

        // And neither may repeat an id already held, whichever slot holds
        // it.
        menu.push(renaming(1, 90)).expect("the rename row");
        assert_eq!(menu.push(item(90, "Clash")), Err(Errno::OutOfRange));
        assert_eq!(menu.push(renaming(2, 1)), Err(Errno::OutOfRange));

        // A field *is* the row's child, so the row cannot hold a plate too.
        assert_eq!(menu.push_under(item(3, "Row"), 0), Err(Errno::OutOfRange));

        // Initial text with no id names a field nothing could commit, so a
        // frame carrying it is refused even though a builder cannot make
        // one.
        let mut plain = AppMenu::titled(label("Files"));
        plain.push(item(1, "Rename")).expect("the row");
        let mut frame = opening(&plain).frame();
        let record = OPEN_MENU_ROWS_OFFSET;
        frame[record + APP_MENU_ROW_ENTRY_LEN_OFFSET] = 1;
        assert_eq!(
            WindowRequest::from_bytes(&frame),
            Err(Errno::LengthOutOfRange),
            "the claimed byte is past the text block the frame states"
        );
    }

    /// Committed text is pulled rather than delivered, so the pull names the
    /// open it answers and the reply carries the text.
    #[test]
    fn taking_menu_text_names_its_open_and_answers_once() {
        let request = WindowRequest::TakeMenuText {
            owner: MenuOwner::Window(3),
            open_id: 11,
        };
        assert_eq!(request.wire_len(), MENU_OWNER_OPEN_WIRE_LEN);
        let frame = request.frame();
        assert_eq!(WindowRequest::from_bytes(&frame), Ok(request));

        // Neither id may be zero: one names no window and the other no open.
        for at in [8, 16] {
            let mut nameless = frame;
            put_u64(&mut nameless, at, 0);
            assert_eq!(WindowRequest::from_bytes(&nameless), Err(Errno::OutOfRange));
        }
        // A frame one byte either side of the operation's own length is
        // truncation and a smuggled field.
        assert_eq!(
            WindowRequest::from_bytes(&frame[..MENU_OWNER_OPEN_WIRE_LEN - 1]),
            Err(Errno::BufferTooSmall)
        );
        let mut smuggled = [0u8; MENU_OWNER_OPEN_WIRE_LEN + 1];
        smuggled[..MENU_OWNER_OPEN_WIRE_LEN].copy_from_slice(&frame);
        assert_eq!(WindowRequest::from_bytes(&smuggled), Err(Errno::BadMagic));
    }

    /// An icon-bar row's committed text is pulled by the row and revision it
    /// answers, and a frame naming no row, or smuggling bytes past the
    /// revision, is refused.
    #[test]
    fn taking_app_bar_text_names_its_row_and_revision() {
        let request = WindowRequest::TakeAppBarText {
            item: AppMenuItemId::new(5).expect("a valid id"),
            revision: u32::MAX,
        };
        assert_eq!(request.wire_len(), TAKE_APP_BAR_TEXT_WIRE_LEN);
        let frame = request.frame();
        assert_eq!(WindowRequest::from_bytes(&frame), Ok(request));
        assert_eq!(read_u32(&frame, 10), u32::MAX, "after the row");
        let mut rowless = frame;
        put_u16(&mut rowless, 8, 0);
        assert!(WindowRequest::from_bytes(&rowless).is_err(), "no row");
        let mut padded = frame;
        padded[TAKE_APP_BAR_TEXT_WIRE_LEN - 1] = 1;
        assert_eq!(WindowRequest::from_bytes(&padded), Err(Errno::OutOfRange));
        assert_eq!(
            WindowRequest::from_bytes(&frame[..TAKE_APP_BAR_TEXT_WIRE_LEN - 1]),
            Err(Errno::BufferTooSmall)
        );
        let mut smuggled = [0u8; TAKE_APP_BAR_TEXT_WIRE_LEN + 1];
        smuggled[..TAKE_APP_BAR_TEXT_WIRE_LEN].copy_from_slice(&frame);
        assert_eq!(WindowRequest::from_bytes(&smuggled), Err(Errno::BadMagic));
    }

    /// A reveal names both the window the user is working in and the location
    /// handle, and a frame naming neither is no reveal.
    #[test]
    fn a_reveal_names_its_window_and_its_location() {
        let request = WindowRequest::RevealDocument {
            window_id: 3,
            location: 12,
        };
        assert_eq!(request.wire_len(), REVEAL_DOCUMENT_WIRE_LEN);
        let frame = request.frame();
        assert_eq!(WindowRequest::from_bytes(&frame), Ok(request));
        for at in [8, 16] {
            let mut nameless = frame;
            put_u64(&mut nameless, at, 0);
            assert_eq!(WindowRequest::from_bytes(&nameless), Err(Errno::OutOfRange));
        }
    }

    /// The pulled-text reply: the text, the honest "nothing held", and a
    /// refusal — each told apart from the others.
    #[test]
    fn the_menu_text_reply_round_trips_and_fails_closed() {
        let mut out = [0u8; WINDOW_MENU_TEXT_REPLY_MAX];
        let len = encode_menu_text_reply(&mut out, Ok(Some("report.txt")));
        assert_eq!(decode_menu_text_reply(&out[..len]), Ok(Some("report.txt")));
        assert!(
            len < WINDOW_MENU_TEXT_REPLY_MAX,
            "a short answer costs its own bytes, not the widest name's"
        );

        // "Nothing held" and "the user typed nothing" are different answers.
        let len = encode_menu_text_reply(&mut out, Ok(None));
        assert_eq!(decode_menu_text_reply(&out[..len]), Ok(None));
        let len = encode_menu_text_reply(&mut out, Ok(Some("")));
        assert_eq!(decode_menu_text_reply(&out[..len]), Ok(Some("")));

        let len = encode_menu_text_reply(&mut out, Err(Errno::PermissionDenied));
        assert_eq!(
            decode_menu_text_reply(&out[..len]),
            Err(Errno::PermissionDenied)
        );

        // The widest field a commit can hold still fits, and one byte more
        // is refused rather than truncated.
        let widest = "n".repeat(APP_MENU_ENTRY_MAX);
        let len = encode_menu_text_reply(&mut out, Ok(Some(&widest)));
        assert_eq!(len, WINDOW_MENU_TEXT_REPLY_MAX);
        assert_eq!(
            decode_menu_text_reply(&out[..len]),
            Ok(Some(widest.as_str()))
        );
        let over = "n".repeat(APP_MENU_ENTRY_MAX + 1);
        let len = encode_menu_text_reply(&mut out, Ok(Some(&over)));
        assert_eq!(
            decode_menu_text_reply(&out[..len]),
            Err(Errno::LengthOutOfRange)
        );

        // A reply whose length runs past its own frame, an unknown kind, an
        // empty answer claiming a length, and text no field could have held
        // are each refused.
        let len = encode_menu_text_reply(&mut out, Ok(Some("ab")));
        let mut lying = out;
        put_u16(&mut lying, MENU_TEXT_REPLY_LEN_OFFSET, 200);
        assert_eq!(
            decode_menu_text_reply(&lying[..len]),
            Err(Errno::LengthOutOfRange)
        );
        let mut unknown = out;
        put_u16(&mut unknown, MENU_TEXT_REPLY_KIND_OFFSET, 9);
        assert_eq!(
            decode_menu_text_reply(&unknown[..len]),
            Err(Errno::OutOfRange)
        );
        let mut counted = out;
        put_u16(
            &mut counted,
            MENU_TEXT_REPLY_KIND_OFFSET,
            MENU_TEXT_KIND_EMPTY,
        );
        assert_eq!(
            decode_menu_text_reply(&counted[..len]),
            Err(Errno::OutOfRange)
        );
        let mut control = out;
        control[MENU_TEXT_REPLY_TEXT_OFFSET] = b'\n';
        assert_eq!(
            decode_menu_text_reply(&control[..len]),
            Err(Errno::OutOfRange)
        );
    }

    /// A builder whose rows come from the machine asks how much text is left
    /// rather than pushing and swallowing the refusal.
    #[test]
    fn a_menu_states_the_text_it_has_left() {
        let mut menu = AppMenu::EMPTY;
        assert_eq!(menu.text_remaining(), APP_MENU_TEXT_BYTES);
        menu.push(item(1, "Rename")).expect("the row");
        assert_eq!(menu.text_remaining(), APP_MENU_TEXT_BYTES - "Rename".len());
        // What is left is exactly what a further row may say: a row one byte
        // wider than the remainder is refused, and one exactly that wide
        // fits.
        let mut filled = AppMenu::EMPTY;
        let wide = |id: u16| {
            AppMenuRow::Item(
                AppMenuItem::new(
                    AppMenuItemId::new(id).expect("a valid id"),
                    label(&"n".repeat(APP_MENU_LABEL_MAX)),
                    AppMenuSymbol::Open,
                )
                .with_reason(
                    AppMenuReason::new(&"r".repeat(APP_MENU_REASON_MAX)).expect("a valid reason"),
                ),
            )
        };
        let mut id = 1u16;
        while filled.text_remaining() >= APP_MENU_LABEL_MAX + APP_MENU_REASON_MAX {
            filled.push(wide(id)).expect("room while the block has it");
            id += 1;
        }
        let left = filled.text_remaining();
        assert!(left > 0, "the block does not divide evenly by a wide row");
        let saying = |bytes: usize| {
            AppMenuRow::Item(
                AppMenuItem::new(
                    AppMenuItemId::new(id).expect("a valid id"),
                    label("n"),
                    AppMenuSymbol::Open,
                )
                .with_reason(AppMenuReason::new(&"r".repeat(bytes)).expect("a valid reason")),
            )
        };
        assert_eq!(filled.push(saying(left)), Err(Errno::NoSpace));
        filled
            .push(saying(left - 1))
            .expect("exactly what is left fits");
        assert_eq!(filled.text_remaining(), 0);
    }

    /// A submenu may hold a submenu, down to the depth bound and no further.
    ///
    /// The one-level model refused a nested submenu outright, so a chain
    /// could not be expressed at all — the bound was load-bearing in the
    /// builder rather than only in what the desktop chose to draw.
    #[test]
    fn submenus_nest_to_the_depth_bound() {
        let mut menu = AppMenu::EMPTY;
        menu.push(AppMenuRow::Submenu {
            label: label("Root"),
            enabled: true,
            symbol: AppMenuSymbol::Open,
            reason: AppMenuReason::EMPTY,
        })
        .expect("the root plate's submenu");
        let mut parent = 0;
        // A submenu opens the plate one deeper, so the deepest plate a
        // submenu may open is the last one within the bound.
        for depth in 2..APP_MENU_MAX_DEPTH {
            menu.push_under(
                AppMenuRow::Submenu {
                    label: label("Deeper"),
                    enabled: true,
                    symbol: AppMenuSymbol::Open,
                    reason: AppMenuReason::EMPTY,
                },
                parent,
            )
            .unwrap_or_else(|error| panic!("a submenu at depth {depth}: {error:?}"));
            parent = menu.len() - 1;
        }
        // One more plate would run past the bound, so the row that would
        // open it is refused rather than drawn opening nothing.
        assert_eq!(
            menu.push_under(
                AppMenuRow::Submenu {
                    label: label("Too deep"),
                    enabled: true,
                    symbol: AppMenuSymbol::Open,
                    reason: AppMenuReason::EMPTY,
                },
                parent
            ),
            Err(Errno::OutOfRange)
        );
        // Ordinary rows still fill the deepest plate, and the chain of
        // parents above the row runs the full depth.
        menu.push_under(item(1, "Deepest"), parent)
            .expect("a row on the deepest plate");
        let mut plates = 1;
        let mut at = menu.len() - 1;
        while let Some(above) = menu.rows().nth(at).and_then(|(_, parent)| parent) {
            at = above;
            plates += 1;
        }
        assert_eq!(plates, APP_MENU_MAX_DEPTH, "the chain runs the full depth");
    }

    #[test]
    fn app_menus_refuse_a_shape_no_menu_can_have() {
        // A zero item id names no row.
        assert_eq!(AppMenuItemId::new(0), Err(Errno::OutOfRange));

        // A labelled row must carry a label; a separator and an Info row
        // must not (their text is not the application's to write).
        let mut menu = AppMenu::EMPTY;
        assert_eq!(menu.push(item(1, "")), Err(Errno::OutOfRange));
        assert_eq!(
            menu.push(AppMenuRow::Submenu {
                label: label(""),
                enabled: true,
                symbol: AppMenuSymbol::Open,
                reason: AppMenuReason::EMPTY,
            }),
            Err(Errno::OutOfRange)
        );

        // A duplicate item id would make an outcome ambiguous.
        menu.push(item(1, "Row")).expect("the first row");
        assert_eq!(menu.push(item(1, "Again")), Err(Errno::OutOfRange));

        // At most one Info row: two info panels mean nothing.
        menu.push(AppMenuRow::Info).expect("the Info row");
        assert_eq!(menu.push(AppMenuRow::Info), Err(Errno::OutOfRange));

        // A parent must name an *earlier* row that can hold a plate. The
        // Info row cannot, nor can a separator, and the Info row is always
        // top-level whoever names it.
        let info_row = menu.len() - 1;
        assert_eq!(
            menu.push_under(item(2, "Row"), info_row),
            Err(Errno::OutOfRange)
        );
        assert_eq!(menu.push_under(item(2, "Row"), 9), Err(Errno::OutOfRange));
        menu.push(AppMenuRow::Submenu {
            label: label("Plate"),
            enabled: true,
            symbol: AppMenuSymbol::Open,
            reason: AppMenuReason::EMPTY,
        })
        .expect("a submenu");
        let submenu = menu.len() - 1;
        assert_eq!(
            menu.push_under(AppMenuRow::Info, submenu),
            Err(Errno::OutOfRange)
        );
        menu.push_under(item(2, "Row"), submenu)
            .expect("a row inside it");

        // A plate fills and refuses independently of the menu's own total:
        // the root plate cannot outgrow one column even though the menu
        // holds more rows than a plate does.
        const { assert!(APP_MENU_MAX_ROWS < APP_MENU_MAX_TOTAL_ROWS) };
        let mut plates = AppMenu::EMPTY;
        plates
            .push(AppMenuRow::Submenu {
                label: label("Plate"),
                enabled: true,
                symbol: AppMenuSymbol::Open,
                reason: AppMenuReason::EMPTY,
            })
            .expect("a submenu to spill into");
        let mut id = 1u16;
        while plates.len() < APP_MENU_MAX_ROWS {
            plates
                .push(item(id, "Row"))
                .expect("room on the root plate");
            id += 1;
        }
        assert_eq!(plates.push(item(id, "Row")), Err(Errno::NoSpace));
        // The refused row fits the *other* plate, so it was the plate that
        // filled and not the menu.
        plates
            .push_under(item(id, "Row"), 0)
            .expect("room on the second plate");

        // The menu's own total is its own bound: spread over one plate more
        // than it fills, none of them full, the only thing left to refuse is
        // the menu.
        let submenus = APP_MENU_MAX_TOTAL_ROWS / APP_MENU_MAX_ROWS;
        let mut full = AppMenu::EMPTY;
        for plate in 0..submenus {
            full.push(AppMenuRow::Submenu {
                label: label("Plate"),
                enabled: true,
                symbol: AppMenuSymbol::Open,
                reason: AppMenuReason::EMPTY,
            })
            .unwrap_or_else(|error| panic!("plate {plate}: {error:?}"));
        }
        let mut id = 1u16;
        while full.len() < APP_MENU_MAX_TOTAL_ROWS {
            let row = item(id, "Row");
            match usize::from(id) % (submenus + 1) {
                0 => full.push(row),
                under => full.push_under(row, under - 1),
            }
            .unwrap_or_else(|error| panic!("room for row {id}: {error:?}"));
            id += 1;
        }
        assert_eq!(full.len(), APP_MENU_MAX_TOTAL_ROWS);
        for plate in core::iter::once(None).chain((0..submenus).map(Some)) {
            let row = item(u16::MAX, "Row");
            let refused = match plate {
                None => full.push(row),
                Some(parent) => full.push_under(row, parent),
            };
            assert_eq!(
                refused,
                Err(Errno::NoSpace),
                "the menu is full whichever plate the row would join"
            );
        }
    }

    /// A menu's text is bounded in total, so a hostile client cannot make a
    /// declaration arbitrarily wide by loading every row's fields.
    ///
    /// The refusal leaves the menu exactly as it was: a row is admitted with
    /// all of its text or none of it.
    #[test]
    fn a_menus_text_is_bounded_in_total() {
        let mut menu = AppMenu::EMPTY;
        let wide = label(&"l".repeat(APP_MENU_LABEL_MAX));
        let reason = AppMenuReason::new(&"r".repeat(APP_MENU_REASON_MAX)).expect("a wide reason");
        let mut id = 1u16;
        let mut refused = false;
        while menu.len() < APP_MENU_MAX_ROWS {
            let row = AppMenuRow::Item(
                AppMenuItem::new(
                    AppMenuItemId::new(id).expect("a valid id"),
                    wide,
                    AppMenuSymbol::Open,
                )
                .disabled()
                .with_reason(reason),
            );
            if menu.push(row) == Err(Errno::NoSpace) {
                refused = true;
                break;
            }
            id += 1;
        }
        assert!(refused, "the text block fills before the row bound");
        let held = menu.rows().count();
        // The refused row left nothing behind: a shorter one still fits the
        // bytes the wide one could not.
        let before = declaring(&menu).wire_len();
        menu.push(item(id, "x")).expect("a row that fits");
        assert_eq!(
            declaring(&menu).wire_len(),
            before + APP_MENU_ROW_WIRE_LEN + 1
        );
        assert_eq!(menu.rows().count(), held + 1);
    }

    #[test]
    fn set_app_bar_refuses_every_malformed_frame() {
        let base = WindowRequest::SetAppBar(sample_app_bar()).frame();

        // The event route may not be a reserved (system-served) endpoint:
        // an application cannot ask for its bar events to be delivered to
        // one of the desktop's own rendezvous.
        let mut reserved = base;
        reserved[8..16].copy_from_slice(&WINDOW_ENDPOINT.to_le_bytes());
        assert_eq!(WindowRequest::from_bytes(&reserved), Err(Errno::OutOfRange));

        // A click behaviour outside the closed set is refused rather than
        // read as one of them.
        let mut click = base;
        click[APP_BAR_CLICK_OFFSET] = 3;
        assert_eq!(WindowRequest::from_bytes(&click), Err(Errno::OutOfRange));

        // A row count or a text length past its bound is refused.
        let mut over = base;
        over[APP_BAR_ROW_COUNT_OFFSET] =
            u8::try_from(APP_MENU_MAX_TOTAL_ROWS + 1).expect("fits a byte");
        assert_eq!(
            WindowRequest::from_bytes(&over),
            Err(Errno::LengthOutOfRange)
        );
        let mut wide = base;
        put_u16(
            &mut wide,
            APP_BAR_TEXT_LEN_OFFSET,
            u16::try_from(APP_MENU_TEXT_BYTES + 1).expect("fits"),
        );
        assert_eq!(
            WindowRequest::from_bytes(&wide),
            Err(Errno::LengthOutOfRange)
        );

        // The frame ends with the last text byte, so a byte past it is a
        // smuggled field however innocuous — and the length alone refuses,
        // which is why a zero filler is refused too.
        let declared = usize::from(base[APP_BAR_ROW_COUNT_OFFSET]);
        let text = usize::from(read_u16(&base, APP_BAR_TEXT_LEN_OFFSET));
        assert_eq!(base.len(), app_bar_wire_len(declared, text));
        for filler in [0, 1] {
            assert_eq!(
                WindowRequest::from_bytes(&base.over_long(filler)),
                Err(Errno::BadMagic)
            );
        }

        // A count that does not match the frame's own length is refused
        // rather than read short: dropping the count with the frame intact
        // leaves rows the declaration no longer claims.
        let mut miscounted = base;
        miscounted[APP_BAR_ROW_COUNT_OFFSET] = u8::try_from(declared - 1).expect("fits");
        assert_eq!(WindowRequest::from_bytes(&miscounted), Err(Errno::BadMagic));

        // Text the rows do not claim cannot ride along: the block must be
        // consumed exactly, so shortening one row's label leaves a byte
        // over and is refused rather than ignored.
        let mut slack = base;
        slack[APP_BAR_ROWS_OFFSET + APP_MENU_ROW_LABEL_LEN_OFFSET] -= 1;
        assert_eq!(
            WindowRequest::from_bytes(&slack),
            Err(Errno::LengthOutOfRange)
        );

        // A row claiming more text than the block holds is refused rather
        // than read into the next row's.
        let mut greedy = base;
        greedy[APP_BAR_ROWS_OFFSET + APP_MENU_ROW_LABEL_LEN_OFFSET] = u8::MAX;
        assert_eq!(
            WindowRequest::from_bytes(&greedy),
            Err(Errno::LengthOutOfRange)
        );

        // The widest declaration is not quite the endpoint's receive bound:
        // a menu open carries the same menu under a title.
        const { assert!(APP_BAR_MAX_WIRE_LEN < WindowRequest::MAX_WIRE_LEN) };
    }

    #[test]
    fn every_app_bar_click_round_trips_and_names_who_takes_a_windowless_click() {
        for (click, opens) in [
            (AppBarClick::Raise, false),
            (AppBarClick::RaiseOrOpen, true),
            (AppBarClick::Open, true),
        ] {
            assert_eq!(AppBarClick::from_wire(click.to_wire()), Some(click));
            assert_eq!(click.opens_when_windowless(), opens);
            let declared = WindowRequest::SetAppBar(AppBar {
                click,
                ..sample_app_bar()
            });
            assert_eq!(
                WindowRequest::from_bytes(&declared.frame()),
                Ok(declared),
                "the declared behaviour survives the wire"
            );
        }
        assert_eq!(AppBarClick::from_wire(3), None, "the set is closed");
    }

    /// A declaration's revision crosses the wire whole, whatever its value,
    /// and is part of the fixed head: a frame that ends inside it is refused.
    #[test]
    fn a_declarations_revision_round_trips_and_a_frame_ending_inside_it_is_refused() {
        for revision in [0, 1, u32::MAX] {
            let declared = WindowRequest::SetAppBar(AppBar {
                revision,
                ..sample_app_bar()
            });
            assert_eq!(WindowRequest::from_bytes(&declared.frame()), Ok(declared));
        }
        let bare = declaring(&AppMenu::EMPTY).frame();
        assert_eq!(bare.len(), APP_BAR_ROWS_OFFSET, "the head alone");
        assert_eq!(
            WindowRequest::from_bytes(&bare.truncated()),
            Err(Errno::BufferTooSmall)
        );
    }

    /// A decoded row is exactly a row the builder could have made: an
    /// unknown kind, an undefined flag bit, a field the row's kind does not
    /// use, and a shape the builder refuses are each refused here too.
    #[test]
    fn set_app_bar_refuses_a_row_no_builder_could_have_made() {
        let base = WindowRequest::SetAppBar(sample_app_bar()).frame();
        let record_at = |kind: u8| {
            (0..usize::from(base[APP_BAR_ROW_COUNT_OFFSET]))
                .map(|row| APP_BAR_ROWS_OFFSET + row * APP_MENU_ROW_WIRE_LEN)
                .find(|&at| base[at] == kind)
                .expect("the sample menu holds a row of this kind")
        };
        let separator = record_at(APP_MENU_KIND_SEPARATOR);
        let submenu = record_at(APP_MENU_KIND_SUBMENU);

        // An unknown row kind, an undefined row flag bit, and the unused
        // mark encoding are each refused.
        let mut kind = base;
        kind[APP_BAR_ROWS_OFFSET] = 0;
        assert_eq!(WindowRequest::from_bytes(&kind), Err(Errno::OutOfRange));
        let mut row_flags = base;
        row_flags[APP_BAR_ROWS_OFFSET + APP_MENU_ROW_FLAGS_OFFSET] |= 0b10_0000;
        assert_eq!(
            WindowRequest::from_bytes(&row_flags),
            Err(Errno::OutOfRange)
        );
        let mut mark = base;
        mark[APP_BAR_ROWS_OFFSET + APP_MENU_ROW_FLAGS_OFFSET] |= 0b110;
        assert_eq!(WindowRequest::from_bytes(&mark), Err(Errno::OutOfRange));

        // A field the row's kind does not use must be zero: the separator of
        // the sample menu carries no id, mark, role, or text of any kind.
        let mut marked_separator = base;
        marked_separator[separator + APP_MENU_ROW_FLAGS_OFFSET] |= APP_MENU_ROW_FLAG_ENABLED;
        assert_eq!(
            WindowRequest::from_bytes(&marked_separator),
            Err(Errno::OutOfRange)
        );
        let mut identified_separator = base;
        put_u16(
            &mut identified_separator,
            separator + APP_MENU_ROW_ID_OFFSET,
            7,
        );
        assert_eq!(
            WindowRequest::from_bytes(&identified_separator),
            Err(Errno::OutOfRange)
        );

        // A submenu row states no accelerator: the trailing column is its
        // chevron, so a caption there could only be a field smuggled past a
        // kind that does not use it.
        let mut captioned_submenu = base;
        captioned_submenu[submenu + APP_MENU_ROW_LABEL_LEN_OFFSET] -= 1;
        captioned_submenu[submenu + APP_MENU_ROW_SHORTCUT_LEN_OFFSET] = 1;
        assert_eq!(
            WindowRequest::from_bytes(&captioned_submenu),
            Err(Errno::OutOfRange)
        );

        // And a decoded menu obeys exactly the builder's shape rule: a row
        // claiming a parent that is not an earlier submenu is refused, and
        // so is a submenu past the depth bound.
        let mut bad_parent = base;
        bad_parent[APP_BAR_ROWS_OFFSET + APP_MENU_ROW_PARENT_OFFSET] = 0;
        assert_eq!(
            WindowRequest::from_bytes(&bad_parent),
            Err(Errno::OutOfRange)
        );
        let mut too_deep = base;
        too_deep[submenu + APP_MENU_ROW_WIRE_LEN * 2 + APP_MENU_ROW_PARENT_OFFSET] =
            u8::try_from(3).expect("fits");
        assert_ne!(
            WindowRequest::from_bytes(&too_deep),
            Ok(WindowRequest::SetAppBar(sample_app_bar())),
            "a re-parented submenu is not the sample declaration"
        );
    }

    /// Each of a row's three text fields is bounded by its own type on the
    /// way in, not merely by the block holding enough bytes.
    ///
    /// Checked with the block's total left intact — the length moved from one
    /// field to another — so it is the field's own bound that refuses and not
    /// the block running short.
    #[test]
    fn a_rows_text_field_is_bounded_by_its_own_type() {
        let mut menu = AppMenu::EMPTY;
        menu.push(AppMenuRow::Item(
            AppMenuItem::new(
                AppMenuItemId::new(1).expect("a valid id"),
                label(&"l".repeat(APP_MENU_LABEL_MAX)),
                AppMenuSymbol::Open,
            )
            .with_shortcut(
                AppMenuShortcut::new(&"s".repeat(APP_MENU_SHORTCUT_MAX)).expect("the widest"),
            ),
        ))
        .expect("room");
        let base = declaring(&menu).frame();
        let row = APP_BAR_ROWS_OFFSET;

        // One byte of the caption re-labelled as label text: the block still
        // holds exactly what the rows claim, and the label is one past its
        // own bound.
        let mut over_label = base;
        over_label[row + APP_MENU_ROW_LABEL_LEN_OFFSET] += 1;
        over_label[row + APP_MENU_ROW_SHORTCUT_LEN_OFFSET] -= 1;
        assert_eq!(
            WindowRequest::from_bytes(&over_label),
            Err(Errno::LengthOutOfRange)
        );

        // And the other way about, so the caption's own bound refuses too.
        let mut over_shortcut = base;
        over_shortcut[row + APP_MENU_ROW_LABEL_LEN_OFFSET] -= 1;
        over_shortcut[row + APP_MENU_ROW_SHORTCUT_LEN_OFFSET] += 1;
        assert_eq!(
            WindowRequest::from_bytes(&over_shortcut),
            Err(Errno::LengthOutOfRange)
        );
    }

    #[test]
    fn resize_request_enforces_bounds_and_a_clean_tail() {
        let base = WindowRequest::Resize {
            window_id: 3,
            shm_handle: 11,
            frame_count: 2,
            width_px: 640,
            height_px: 480,
            stride_bytes: 2560,
            format: DisplayFormat::Bgra8888,
            view: None,
            interim: false,
        };
        // A zero window id is refused.
        let mut zero_id = base.frame();
        zero_id[8..16].copy_from_slice(&0u64.to_le_bytes());
        assert_eq!(WindowRequest::from_bytes(&zero_id), Err(Errno::OutOfRange));
        // A zero / over-large frame count.
        let mut zero_frames = base.frame();
        zero_frames[24..28].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(
            WindowRequest::from_bytes(&zero_frames),
            Err(Errno::LengthOutOfRange)
        );
        // A zero extent, and a stride too small for one scanline.
        let mut zero_w = base.frame();
        zero_w[28..32].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(
            WindowRequest::from_bytes(&zero_w),
            Err(Errno::LengthOutOfRange)
        );
        let mut short_stride = base.frame();
        short_stride[36..40].copy_from_slice(&2559u32.to_le_bytes());
        assert_eq!(
            WindowRequest::from_bytes(&short_stride),
            Err(Errno::LengthOutOfRange)
        );
        let mut unknown_interim = base.frame();
        unknown_interim[RESIZE_INTERIM_AT] = 2;
        assert_eq!(
            WindowRequest::from_bytes(&unknown_interim),
            Err(Errno::OutOfRange)
        );
        // A byte past the last field is past the operation's own end, so the
        // frame is over-long and refused.
        assert_eq!(
            WindowRequest::from_bytes(&base.frame().over_long(1)),
            Err(Errno::BadMagic)
        );
        // An absent view's bytes are clean.
        let mut dirty_view = base.frame();
        dirty_view[RESIZE_VIEW_AT + 3] = 1;
        assert_eq!(WindowRequest::from_bytes(&dirty_view), Err(Errno::BadMagic));
        let mut unknown_presence = base.frame();
        unknown_presence[RESIZE_VIEW_AT] = 2;
        assert_eq!(
            WindowRequest::from_bytes(&unknown_presence),
            Err(Errno::OutOfRange)
        );
    }

    /// Scroll bars of each shape: both axes, one, and none.
    fn sample_scroll_bars() -> [ScrollBars; 3] {
        let span = |content, offset, line| ScrollSpan {
            content,
            offset,
            line,
        };
        [
            ScrollBars {
                place: ScrollBarPlace::Beside,
                vertical: Some(span(4000, 120, 16)),
                horizontal: Some(span(u64::MAX, u64::MAX, u32::MAX)),
                repeats: true,
            },
            ScrollBars {
                place: ScrollBarPlace::Over,
                vertical: None,
                horizontal: Some(span(0, 0, 1)),
                repeats: true,
            },
            ScrollBars {
                place: ScrollBarPlace::Beside,
                vertical: None,
                horizontal: None,
                repeats: true,
            },
        ]
    }

    /// A 896 × 600 picture shown in the top 640 × 428 of a 640 × 480 window.
    fn sample_view() -> WindowView {
        WindowView {
            width_px: 896,
            height_px: 600,
            placement: DamageRect {
                x: 0,
                y: 0,
                width_px: 640,
                height_px: 428,
            },
            filter: ViewFilter::Smooth,
        }
    }

    #[test]
    fn a_resize_carries_its_view_and_refuses_one_the_frames_cannot() {
        let resize = |view: WindowView, stride_bytes: u32| WindowRequest::Resize {
            window_id: 3,
            shm_handle: 11,
            frame_count: 2,
            width_px: 640,
            height_px: 480,
            stride_bytes,
            format: DisplayFormat::Rgba8888,
            view: Some(view),
            interim: false,
        };
        let sent = resize(sample_view(), 3584);
        assert_eq!(WindowRequest::from_bytes(&sent.frame()), Ok(sent));
        let refused = |view: WindowView, stride_bytes: u32| {
            let request = resize(view, stride_bytes);
            let mut out = [0u8; WindowRequest::MAX_WIRE_LEN];
            assert_eq!(
                request.encode(&mut out),
                Err(Errno::LengthOutOfRange),
                "{view:?}"
            );
            // The same frame, forced onto the wire, is refused as well.
            let mut forced = resize(sample_view(), 3584).frame();
            let at = RESIZE_VIEW_AT;
            forced[at + 1..at + 5].copy_from_slice(&view.width_px.to_le_bytes());
            forced[at + 5..at + 9].copy_from_slice(&view.height_px.to_le_bytes());
            forced[at + 9..at + 13].copy_from_slice(&view.placement.x.to_le_bytes());
            forced[at + 13..at + 17].copy_from_slice(&view.placement.y.to_le_bytes());
            forced[at + 17..at + 21].copy_from_slice(&view.placement.width_px.to_le_bytes());
            forced[at + 21..at + 25].copy_from_slice(&view.placement.height_px.to_le_bytes());
            forced[36..40].copy_from_slice(&stride_bytes.to_le_bytes());
            assert_eq!(
                WindowRequest::from_bytes(&forced),
                Err(Errno::LengthOutOfRange),
                "{view:?}"
            );
        };
        let with = |change: fn(&mut WindowView)| {
            let mut view = sample_view();
            change(&mut view);
            view
        };
        refused(with(|v| v.width_px = 0), 3584);
        refused(with(|v| v.height_px = 0), 3584);
        refused(with(|v| v.placement.width_px = 0), 3584);
        refused(with(|v| v.placement.x = 1), 3584);
        refused(with(|v| v.placement.y = 53), 3584);
        refused(with(|v| v.height_px = u32::MAX), 3584);
        refused(sample_view(), 3583);
        let mut unknown_filter = sent.frame();
        unknown_filter[RESIZE_VIEW_AT + 25] = 2;
        assert_eq!(
            WindowRequest::from_bytes(&unknown_filter),
            Err(Errno::OutOfRange)
        );
    }

    #[test]
    fn resized_event_refuses_a_zero_extent_and_a_dirty_tail() {
        let base = WindowEvent::Resized {
            window_id: 4,
            width_px: 800,
            height_px: 600,
            state: WindowSizeState::Restored,
        };
        let mut zero_w = base.to_le_bytes();
        zero_w[16..20].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(
            WindowEvent::from_bytes(&zero_w),
            Err(Errno::LengthOutOfRange)
        );
        let mut zero_h = base.to_le_bytes();
        zero_h[20..24].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(
            WindowEvent::from_bytes(&zero_h),
            Err(Errno::LengthOutOfRange)
        );
        let mut dirty = base.to_le_bytes();
        dirty[25] = 1;
        assert_eq!(WindowEvent::from_bytes(&dirty), Err(Errno::BadMagic));
        // The state is a closed set: a discriminant outside it is refused
        // rather than read as the default.
        let mut unknown_state = base.to_le_bytes();
        unknown_state[24] = 3;
        assert_eq!(
            WindowEvent::from_bytes(&unknown_state),
            Err(Errno::OutOfRange)
        );
        // Minimized carries no payload past the window id; its tail is dirty-checked.
        let mut minimized = WindowEvent::Minimized { window_id: 4 }.to_le_bytes();
        minimized[16] = 1;
        assert_eq!(WindowEvent::from_bytes(&minimized), Err(Errno::BadMagic));
    }

    #[test]
    fn resized_carries_every_size_state_through_the_wire() {
        for state in [
            WindowSizeState::Restored,
            WindowSizeState::Maximized,
            WindowSizeState::Fullscreen,
        ] {
            let event = WindowEvent::Resized {
                window_id: 4,
                width_px: 1280,
                height_px: 720,
                state,
            };
            assert_eq!(WindowEvent::from_bytes(&event.to_le_bytes()), Ok(event));
        }
    }

    #[test]
    fn set_size_state_round_trips_and_refuses_a_zero_id_or_unknown_state() {
        for state in [
            WindowSizeState::Restored,
            WindowSizeState::Maximized,
            WindowSizeState::Fullscreen,
        ] {
            let request = WindowRequest::SetSizeState {
                window_id: 9,
                state,
            };
            assert_eq!(WindowRequest::from_bytes(&request.frame()), Ok(request));
        }
        let base = WindowRequest::SetSizeState {
            window_id: 9,
            state: WindowSizeState::Fullscreen,
        };
        let mut zero_id = base.frame();
        zero_id[8..16].copy_from_slice(&0u64.to_le_bytes());
        assert_eq!(WindowRequest::from_bytes(&zero_id), Err(Errno::OutOfRange));
        let mut unknown = base.frame();
        unknown[SET_SIZE_STATE_OFFSET] = 4;
        assert_eq!(WindowRequest::from_bytes(&unknown), Err(Errno::OutOfRange));
        assert_eq!(
            WindowRequest::from_bytes(&base.frame().over_long(1)),
            Err(Errno::BadMagic)
        );
    }

    #[test]
    fn set_cursor_round_trips_and_refuses_a_zero_id_or_unknown_shape() {
        for shape in [
            CursorShape::Arrow,
            CursorShape::Text,
            CursorShape::Pointer,
            CursorShape::Busy,
            CursorShape::Crosshair,
            CursorShape::None,
        ] {
            let request = WindowRequest::SetCursor {
                window_id: 9,
                shape,
            };
            assert_eq!(WindowRequest::from_bytes(&request.frame()), Ok(request));
        }
        let base = WindowRequest::SetCursor {
            window_id: 9,
            shape: CursorShape::Text,
        };
        let mut zero_id = base.frame();
        zero_id[8..16].copy_from_slice(&0u64.to_le_bytes());
        assert_eq!(WindowRequest::from_bytes(&zero_id), Err(Errno::OutOfRange));
        let mut unknown = base.frame();
        unknown[SET_CURSOR_OFFSET] = 6;
        assert_eq!(WindowRequest::from_bytes(&unknown), Err(Errno::OutOfRange));
        assert_eq!(
            WindowRequest::from_bytes(&base.frame().over_long(1)),
            Err(Errno::BadMagic)
        );
    }

    #[test]
    fn the_keyboard_mode_and_pointer_lock_round_trip_and_refuse_what_they_must() {
        let mode = |mode| WindowRequest::SetKeyboardMode { window_id: 9, mode };
        let lock = WindowRequest::LockPointer {
            window_id: 9,
            locked: true,
        };
        for (request, first_unknown) in [
            (mode(KeyboardMode::Raw), 3),
            (mode(KeyboardMode::TextAndHeld), 3),
            (lock, 2),
        ] {
            assert_eq!(WindowRequest::from_bytes(&request.frame()), Ok(request));
            let mut zero_id = request.frame();
            zero_id[8..16].copy_from_slice(&0u64.to_le_bytes());
            assert_eq!(WindowRequest::from_bytes(&zero_id), Err(Errno::OutOfRange));
            let mut unknown = request.frame();
            unknown[SEAT_SETTING_OFFSET] = first_unknown;
            assert_eq!(WindowRequest::from_bytes(&unknown), Err(Errno::OutOfRange));
            assert_eq!(
                WindowRequest::from_bytes(&request.frame().over_long(1)),
                Err(Errno::BadMagic)
            );
        }
    }

    #[test]
    fn the_locked_pointers_motion_and_lock_events_round_trip_and_fail_closed() {
        let motion = WindowEvent::PointerMotion {
            window_id: 9,
            dx: -70_000,
            dy: i32::MAX,
            modifiers: Modifiers {
                shift: true,
                ..Modifiers::default()
            },
            at_ns: 0x0102_0304_0506_0708,
        };
        let bytes = motion.to_le_bytes();
        assert_eq!(WindowEvent::from_bytes(&bytes), Ok(motion));
        for at in POINTER_MOTION_MODIFIERS_OFFSET + 2..POINTER_MOTION_TIME_OFFSET {
            let mut dirty = bytes;
            dirty[at] = 1;
            assert_eq!(
                WindowEvent::from_bytes(&dirty),
                Err(Errno::BadMagic),
                "byte {at}"
            );
        }
        let mut unknown = bytes;
        unknown[POINTER_MOTION_MODIFIERS_OFFSET + 1] = 0x80;
        assert_eq!(WindowEvent::from_bytes(&unknown), Err(Errno::OutOfRange));

        for flag in [true, false] {
            for event in [
                WindowEvent::PointerLock {
                    window_id: 9,
                    locked: flag,
                },
                WindowEvent::Shown {
                    window_id: 9,
                    shown: flag,
                },
            ] {
                let bytes = event.to_le_bytes();
                assert_eq!(WindowEvent::from_bytes(&bytes), Ok(event));
                let mut odd = bytes;
                odd[16] = 2;
                assert_eq!(WindowEvent::from_bytes(&odd), Err(Errno::OutOfRange));
                let mut dirty = bytes;
                dirty[17] = 1;
                assert_eq!(WindowEvent::from_bytes(&dirty), Err(Errno::BadMagic));
                assert_eq!(event.window_id(), Some(9));
            }
        }
        let mut no_window = motion.to_le_bytes();
        no_window[8..16].copy_from_slice(&0u64.to_le_bytes());
        assert_eq!(WindowEvent::from_bytes(&no_window), Err(Errno::OutOfRange));
    }

    #[test]
    fn clipboard_requests_round_trip_and_refuse_what_they_must() {
        let set = WindowRequest::SetClipboard {
            window_id: 9,
            shm_handle: 4,
            len: 12,
            kind: ClipboardKind::Text,
        };
        let get = WindowRequest::GetClipboard {
            window_id: 9,
            shm_handle: 4,
        };
        for request in [set, get] {
            assert_eq!(WindowRequest::from_bytes(&request.frame()), Ok(request));
            assert_eq!(
                WindowRequest::from_bytes(&request.frame().over_long(1)),
                Err(Errno::BadMagic)
            );
        }
        let mut too_long = set.frame();
        too_long[SET_CLIPBOARD_LEN_OFFSET..SET_CLIPBOARD_LEN_OFFSET + 8]
            .copy_from_slice(&(CLIPBOARD_MAX_BYTES as u64 + 1).to_le_bytes());
        assert_eq!(
            WindowRequest::from_bytes(&too_long),
            Err(Errno::LengthOutOfRange)
        );
        let mut unknown = set.frame();
        unknown[SET_CLIPBOARD_KIND_OFFSET] = 9;
        assert_eq!(WindowRequest::from_bytes(&unknown), Err(Errno::OutOfRange));
        let mut no_region = get.frame();
        no_region[CLIPBOARD_HANDLE_OFFSET..CLIPBOARD_HANDLE_OFFSET + 8]
            .copy_from_slice(&0u64.to_le_bytes());
        assert_eq!(
            WindowRequest::from_bytes(&no_region),
            Err(Errno::OutOfRange)
        );
    }

    #[test]
    fn a_clipboard_reply_round_trips_and_refuses_what_it_cannot_mean() {
        for held in [
            ClipboardHeld {
                kind: None,
                len: 0,
                copied: false,
            },
            ClipboardHeld {
                kind: Some(ClipboardKind::Text),
                len: 5,
                copied: true,
            },
            ClipboardHeld {
                kind: Some(ClipboardKind::Octets),
                len: 900,
                copied: false,
            },
        ] {
            assert_eq!(
                decode_clipboard_reply(&encode_clipboard_reply(Ok(held))),
                Ok(held)
            );
        }
        assert_eq!(
            decode_clipboard_reply(&encode_clipboard_reply(Err(Errno::PermissionDenied))),
            Err(Errno::PermissionDenied)
        );
        let mut claims = encode_clipboard_reply(Ok(ClipboardHeld {
            kind: None,
            len: 0,
            copied: false,
        }));
        claims[8] = 3;
        assert_eq!(
            decode_clipboard_reply(&claims),
            Err(Errno::OutOfRange),
            "an empty clipboard has no length"
        );
        assert_eq!(
            decode_clipboard_reply(&claims[..8]),
            Err(Errno::BufferTooSmall)
        );
    }

    #[test]
    fn pick_file_refuses_a_zero_id_and_an_over_long_frame() {
        let open = WindowRequest::PickFile {
            window_id: 9,
            purpose: PickPurpose::Open,
        };
        let mut zero_id = open.frame();
        zero_id[8..16].copy_from_slice(&0u64.to_le_bytes());
        assert_eq!(WindowRequest::from_bytes(&zero_id), Err(Errno::OutOfRange));
        assert_eq!(
            WindowRequest::from_bytes(&open.frame().over_long(1)),
            Err(Errno::BadMagic)
        );
    }

    #[test]
    fn a_folder_pick_suggests_no_name_and_its_files_are_taken_with_their_names() {
        let folder = WindowRequest::PickFile {
            window_id: 9,
            purpose: PickPurpose::Folder,
        };
        let frame = folder.frame();
        let len = folder.wire_len();
        assert_eq!(WindowRequest::from_bytes(&frame[..len]), Ok(folder));
        let named = WindowRequest::PickFile {
            window_id: 9,
            purpose: PickPurpose::Save {
                suggested: DocumentName::new("album").expect("a valid name"),
                formats: SaveFormats::ANY,
            },
        };
        for purpose in [
            PICK_PURPOSE_FOLDER,
            PICK_PURPOSE_SUBTREE,
            PICK_PURPOSE_IMPORT,
            PICK_PURPOSE_FOLDER_PATH,
        ] {
            let mut lying = named.frame();
            lying[PICK_PURPOSE_OFFSET] = purpose;
            assert_eq!(
                WindowRequest::from_bytes(&lying[..named.wire_len()]),
                Err(Errno::OutOfRange),
                "purpose {purpose} suggests no name"
            );
        }

        let file = PickedFile {
            handle: 7,
            name: DocumentName::new("01 Overture.flac").expect("a valid name"),
        };
        let mut out = [0u8; WINDOW_PICKED_FILE_REPLY_MAX];
        let written = encode_picked_file_reply(&mut out, Ok(&file));
        assert_eq!(decode_picked_file_reply(&out[..written]), Ok(file));
        assert_eq!(
            decode_picked_file_reply(&out[..written - 1]),
            Err(Errno::LengthOutOfRange)
        );
        let mut extra = out;
        assert_eq!(
            decode_picked_file_reply(&extra[..=written]),
            Err(Errno::LengthOutOfRange)
        );
        extra[PICKED_FILE_REPLY_HANDLE_OFFSET..PICKED_FILE_REPLY_HANDLE_OFFSET + 8].fill(0);
        assert_eq!(
            decode_picked_file_reply(&extra[..written]),
            Err(Errno::OutOfRange),
            "the reserved handle delegates nothing"
        );
        let refused = encode_picked_file_reply(&mut out, Err(Errno::NotFound));
        assert_eq!(
            decode_picked_file_reply(&out[..refused]),
            Err(Errno::NotFound)
        );
        assert_eq!(
            decode_picked_file_reply(&out[..3]),
            Err(Errno::BufferTooSmall)
        );

        let mut over = WindowEvent::FolderPicked {
            window_id: 4,
            files: 1,
            left_out: 0,
        }
        .to_le_bytes();
        let bound = u32::try_from(WINDOW_FOLDER_PICK_MAX).expect("a small bound");
        over[16..20].copy_from_slice(&(bound + 1).to_le_bytes());
        assert_eq!(WindowEvent::from_bytes(&over), Err(Errno::OutOfRange));
        for event in [
            WindowEvent::FolderPicked {
                window_id: 4,
                files: 0,
                left_out: 0,
            },
            WindowEvent::FolderPicked {
                window_id: 4,
                files: bound,
                left_out: u32::MAX,
            },
        ] {
            assert_eq!(WindowEvent::from_bytes(&event.to_le_bytes()), Ok(event));
        }
    }

    #[test]
    fn pick_file_refuses_a_purpose_it_does_not_know_or_that_does_not_mean_what_it_says() {
        let save = WindowRequest::PickFile {
            window_id: 9,
            purpose: PickPurpose::Save {
                suggested: DocumentName::new("notes.txt").expect("a valid name"),
                formats: SaveFormats::ANY,
            },
        };
        let frame = save.frame();
        let len = save.wire_len();
        assert_eq!(WindowRequest::from_bytes(&frame[..len]), Ok(save));

        let mut unknown = frame;
        unknown[PICK_PURPOSE_OFFSET] = PICK_PURPOSE_FOLDER_PATH + 1;
        assert_eq!(
            WindowRequest::from_bytes(&unknown[..len]),
            Err(Errno::OutOfRange)
        );
        let mut named_open = frame;
        named_open[PICK_PURPOSE_OFFSET] = PICK_PURPOSE_OPEN;
        assert_eq!(
            WindowRequest::from_bytes(&named_open[..len]),
            Err(Errno::OutOfRange),
            "an open suggests no name"
        );
        let mut garbled = frame;
        garbled[PICK_NAME_OFFSET] = 0xFF;
        assert_eq!(
            WindowRequest::from_bytes(&garbled[..len]),
            Err(Errno::OutOfRange)
        );
        assert_eq!(
            WindowRequest::from_bytes(&frame[..len - 1]),
            Err(Errno::BufferTooSmall),
            "a frame that stops before its endings is truncation"
        );
    }

    #[test]
    fn a_save_format_names_only_dotted_codes_and_types_names_by_them() {
        let mut png = SaveFormat::new(Some(ft(0xB60)));
        assert_eq!(png.push_extension("png"), Err(Errno::OutOfRange));
        assert_eq!(png.push_extension(".p/g"), Err(Errno::OutOfRange));
        assert_eq!(png.push_extension(","), Err(Errno::OutOfRange));
        let long = [b'm'; SAVE_EXTENSION_MAX + 1];
        let long = core::str::from_utf8(&long).expect("ASCII");
        assert_eq!(png.push_extension(long), Err(Errno::LengthOutOfRange));
        png.push_extension(".png").expect("an extension");
        assert_eq!(
            png.push_extension(".PNG"),
            Err(Errno::OutOfRange),
            "named once"
        );
        assert_eq!(png.extensions().collect::<alloc::vec::Vec<_>>(), [".png"]);
        assert!(png.types("Picture.PNG"), "matched without regard to case");
        assert!(png.types("picture,B60"), "its own file type types it too");
        assert!(!png.types(".png"), "an ending is not a name");
        assert!(!png.types("picture.jpg"));
        assert!(!png.types("picture"));
        let sprite = SaveFormat::new(Some(ft(0xFF9)));
        assert!(sprite.types("Sprites,ff9"));
        assert!(
            !sprite.types("Sprites"),
            "a bare name is typed by the volume"
        );
    }

    #[test]
    fn save_formats_refuse_a_format_that_cannot_be_told_apart() {
        let mut formats = SaveFormats::ANY;
        assert_eq!(formats.current(), None);
        assert_eq!(
            formats.push(SaveFormat::new(None), false),
            Err(Errno::OutOfRange),
            "a format must be typed by something"
        );
        let mut png = SaveFormat::new(Some(ft(0xB60)));
        png.push_extension(".png").expect("an extension");
        formats.push(png, false).expect("a format");
        let sprite = SaveFormat::new(Some(ft(0xFF9)));
        formats.push(sprite, true).expect("a format");
        assert_eq!(formats.current(), Some(1));
        assert_eq!(formats.push(sprite, false), Err(Errno::OutOfRange));
        let mut shares = SaveFormat::new(None);
        shares.push_extension(".Png").expect("an extension");
        assert_eq!(formats.push(shares, false), Err(Errno::OutOfRange));
        assert_eq!(formats.of("a,ff9"), Some(1));
        assert_eq!(formats.of("a.png"), Some(0));
        assert_eq!(formats.of("a.txt"), None);
        let mut full = widest_formats();
        let spare = SaveFormat::new(Some(ft(0x100)));
        assert_eq!(full.push(spare, false), Err(Errno::LengthOutOfRange));
    }

    #[test]
    fn a_save_pick_carries_its_formats_and_refuses_ones_misstated() {
        let mut formats = SaveFormats::ANY;
        let mut png = SaveFormat::new(Some(ft(0xB60)));
        png.push_extension(".png").expect("an extension");
        formats.push(png, false).expect("a format");
        formats
            .push(SaveFormat::new(Some(ft(0xFF9))), true)
            .expect("a format");
        let save = WindowRequest::PickFile {
            window_id: 9,
            purpose: PickPurpose::Save {
                suggested: DocumentName::new("Sprites").expect("a valid name"),
                formats,
            },
        };
        let frame = save.frame();
        let len = save.wire_len();
        assert_eq!(WindowRequest::from_bytes(&frame[..len]), Ok(save));
        let at = PICK_NAME_OFFSET + "Sprites".len();
        let first = at + 2;

        let mut too_many = frame;
        too_many[at] = u8::try_from(SAVE_FORMATS_MAX + 1).expect("a count byte");
        assert_eq!(
            WindowRequest::from_bytes(&too_many[..len]),
            Err(Errno::LengthOutOfRange)
        );
        let mut no_current = frame;
        no_current[at + 1] = 2;
        assert_eq!(
            WindowRequest::from_bytes(&no_current[..len]),
            Err(Errno::OutOfRange),
            "the format the document is in is one offered"
        );
        let mut flag = frame;
        flag[first] = 2;
        assert_eq!(
            WindowRequest::from_bytes(&flag[..len]),
            Err(Errno::OutOfRange),
            "a typed flag has one encoding"
        );
        let mut untyped_code = frame;
        untyped_code[first] = 0;
        assert_eq!(
            WindowRequest::from_bytes(&untyped_code[..len]),
            Err(Errno::OutOfRange),
            "an untyped format carries no file type"
        );
        let mut wide = frame;
        wide[first + 1..first + 3].copy_from_slice(&0x1000u16.to_le_bytes());
        assert_eq!(
            WindowRequest::from_bytes(&wide[..len]),
            Err(Errno::OutOfRange),
            "a file type is twelve bits"
        );
        let mut path = frame;
        path[first + 5] = b'/';
        assert_eq!(
            WindowRequest::from_bytes(&path[..len]),
            Err(Errno::OutOfRange),
            "an extension names a format, never a path"
        );
        let mut one_type = frame;
        one_type[first + 1..first + 3].copy_from_slice(&0xFF9u16.to_le_bytes());
        assert_eq!(
            WindowRequest::from_bytes(&one_type[..len]),
            Err(Errno::OutOfRange),
            "two formats of one type cannot be told apart"
        );
        let mut fewer = frame;
        fewer[at] = 1;
        fewer[at + 1] = 0;
        assert_eq!(
            WindowRequest::from_bytes(&fewer[..len]),
            Err(Errno::BadMagic),
            "bytes past the formats it states are smuggled"
        );
        let mut held_open = frame;
        held_open[PICK_PURPOSE_OFFSET] = PICK_PURPOSE_OPEN;
        held_open[PICK_NAME_LEN_OFFSET] = 0;
        held_open.copy_within(at..len, PICK_NAME_OFFSET);
        assert_eq!(
            WindowRequest::from_bytes(&held_open[..len - "Sprites".len()]),
            Err(Errno::OutOfRange),
            "an open holds a name to nothing"
        );
    }

    #[test]
    fn a_drop_target_reply_round_trips_and_refuses_a_frame_that_misstates_it() {
        let mut out = [0u8; WINDOW_DROP_TARGET_REPLY_MAX];
        for (path, writes) in [
            ("/System/Applications/textedit.app/Run", true),
            ("/System/Applications/view.app/Run", false),
        ] {
            let target = DropTarget {
                run_path: BundleRunPath::new(path).expect("a valid path"),
                writes_documents: writes,
            };
            let len = encode_drop_target_reply(&mut out, Ok(&target));
            assert_eq!(decode_drop_target_reply(&out[..len]), Ok(target));
        }
        let len = encode_drop_target_reply(&mut out, Err(Errno::NotFound));
        assert_eq!(decode_drop_target_reply(&out[..len]), Err(Errno::NotFound));

        let target = DropTarget {
            run_path: BundleRunPath::new("/System/Applications/view.app/Run")
                .expect("a valid path"),
            writes_documents: false,
        };
        let len = encode_drop_target_reply(&mut out, Ok(&target));
        assert_eq!(
            decode_drop_target_reply(&out[..len - 1]),
            Err(Errno::LengthOutOfRange)
        );
        let mut flagged = out;
        flagged[DROP_TARGET_REPLY_FLAGS_OFFSET] = 0x80;
        assert_eq!(
            decode_drop_target_reply(&flagged[..len]),
            Err(Errno::OutOfRange)
        );
        assert_eq!(
            decode_drop_target_reply(&out[..6]),
            Err(Errno::BufferTooSmall)
        );
    }

    #[test]
    fn begin_drag_refuses_a_zero_id_and_a_name_it_does_not_carry_whole() {
        let drag = WindowRequest::BeginDrag {
            window_id: 9,
            items: DragItems::new(
                DocumentName::new("notes.txt").expect("a valid name"),
                1,
                true,
                [picture("text", None)],
            )
            .expect("one openable file"),
        };
        let frame = drag.frame();
        let len = drag.wire_len();
        assert_eq!(WindowRequest::from_bytes(&frame[..len]), Ok(drag));
        let mut zero_id = frame;
        zero_id[8..16].copy_from_slice(&0u64.to_le_bytes());
        assert_eq!(
            WindowRequest::from_bytes(&zero_id[..len]),
            Err(Errno::OutOfRange)
        );
        assert_eq!(
            WindowRequest::from_bytes(&frame[..len - 1]),
            Err(Errno::BufferTooSmall)
        );
        assert_eq!(
            WindowRequest::from_bytes(&frame.over_long(0)),
            Err(Errno::BadMagic)
        );
        let mut garbled = frame;
        garbled[DRAG_NAME_OFFSET] = 0xFF;
        assert_eq!(
            WindowRequest::from_bytes(&garbled[..len]),
            Err(Errno::OutOfRange)
        );
    }

    #[test]
    fn a_drag_names_at_least_one_item_and_only_one_openable_file() {
        let name = DocumentName::new("notes.txt").expect("a valid name");
        let unnamed = DocumentName::new("").expect("a valid name");
        let one = [picture("text", None)];
        let two = [picture("text", None), picture("file", None)];
        assert_eq!(DragItems::new(name, 0, false, []), Err(Errno::OutOfRange));
        assert_eq!(DragItems::new(name, 2, true, two), Err(Errno::OutOfRange));
        assert_eq!(
            DragItems::new(unnamed, 1, false, one),
            Err(Errno::OutOfRange)
        );
        let three = [picture("text", None); 3];
        let items = DragItems::new(name, 3, false, three).expect("three items");
        assert_eq!((items.count(), items.openable()), (3, false));

        let frame = WindowRequest::BeginDrag {
            window_id: 9,
            items: DragItems::new(name, 1, true, one).expect("one openable file"),
        };
        let len = frame.wire_len();
        let bytes = frame.frame();
        let mut flagged = bytes;
        flagged[DRAG_FLAGS_OFFSET] = 0x80;
        assert_eq!(
            WindowRequest::from_bytes(&flagged[..len]),
            Err(Errno::OutOfRange)
        );
        let pair = WindowRequest::BeginDrag {
            window_id: 9,
            items: DragItems::new(name, 2, false, two).expect("two items"),
        };
        let mut opened = pair.frame();
        opened[DRAG_FLAGS_OFFSET] |= super::DRAG_OPENABLE;
        assert_eq!(
            WindowRequest::from_bytes(&opened[..pair.wire_len()]),
            Err(Errno::OutOfRange),
            "two items are never one file to open"
        );
    }

    /// A drag shows a picture for each item up to the most it shows, the
    /// pressed one first, each placed where it stood or nowhere: no more and
    /// no fewer are taken, and each comes back exactly as it went.
    #[test]
    fn a_drag_carries_a_picture_for_each_item_it_shows() {
        let name = DocumentName::new("Report.txt").expect("a valid name");
        let pictures = widest_pictures();
        for (count, shown) in [(1, 1), (3, 3), (4, 4), (9, 4), (u32::MAX, 4)] {
            let items = DragItems::new(name, count, false, pictures[..shown].iter().copied())
                .expect("a drag");
            assert!(items
                .pictures()
                .copied()
                .eq(pictures[..shown].iter().copied()));
            let drag = WindowRequest::BeginDrag {
                window_id: 9,
                items,
            };
            assert_eq!(
                WindowRequest::from_bytes(&drag.frame()[..drag.wire_len()]),
                Ok(drag),
                "{count} items"
            );
            for wrong in [shown - 1, shown + 1] {
                let given = pictures.iter().copied().cycle().take(wrong);
                assert_eq!(
                    DragItems::new(name, count, false, given),
                    Err(Errno::OutOfRange),
                    "{wrong} pictures for {count} items"
                );
            }
        }
    }

    /// A picture's place is read only where its flag says it has one, its
    /// class only as an asset id: an unknown flag, a place stated for a
    /// picture placed nowhere, an empty or unprintable id, and a frame running
    /// past its last picture are refused.
    #[test]
    fn a_drag_picture_is_read_only_as_it_was_written() {
        let name = DocumentName::new("a.txt").expect("a valid name");
        let drag = WindowRequest::BeginDrag {
            window_id: 9,
            items: DragItems::new(name, 1, true, [picture("text", None)]).expect("one file"),
        };
        let len = drag.wire_len();
        let bytes = drag.frame();
        let at = DRAG_NAME_OFFSET + "a.txt".len() + 1;
        assert_eq!(bytes[at], 0, "placed nowhere");
        let mut unknown = bytes;
        unknown[at] = 0x80;
        let mut stated = bytes;
        put_i32(&mut stated, at + 1, 7);
        let mut unprintable = bytes;
        unprintable[at + DRAG_PICTURE_HEAD] = 0x07;
        for (bad, why) in [
            (unknown, "an unknown flag"),
            (stated, "a place for a picture placed nowhere"),
            (unprintable, "an unprintable asset id"),
        ] {
            assert_eq!(
                WindowRequest::from_bytes(&bad[..len]),
                Err(Errno::OutOfRange),
                "{why}"
            );
        }
        let mut empty = bytes;
        empty[at + DRAG_PICTURE_HEAD - 1] = 0;
        assert_eq!(
            WindowRequest::from_bytes(&empty[..len - "text".len()]),
            Err(Errno::LengthOutOfRange),
            "an empty asset id"
        );
        assert_eq!(
            WindowRequest::from_bytes(&bytes[..len - 1]),
            Err(Errno::BufferTooSmall)
        );
        assert_eq!(
            WindowRequest::from_bytes(&bytes.over_long(0)),
            Err(Errno::BadMagic)
        );
        let mut placed = bytes;
        placed[at] = DRAG_PICTURE_PLACED;
        put_i32(&mut placed, at + 1, -12);
        put_i32(&mut placed, at + 5, 30);
        let Ok(WindowRequest::BeginDrag { items, .. }) = WindowRequest::from_bytes(&placed[..len])
        else {
            panic!("a placed picture is read");
        };
        assert_eq!(
            items.pictures().next().and_then(|shown| shown.from),
            Some((-12, 30))
        );
    }

    /// A dragged application, command and RISC OS application each carry
    /// their own picture by its path, at the version listed or at none, and
    /// come back exactly as they went; a path a drag cannot carry is refused
    /// at once — too long for the bound, not absolute, or with a last
    /// component that does not name what its source says.
    #[test]
    fn a_drag_carries_an_items_own_picture_by_its_path() {
        let (bundle, riscos) = (DragOwnSource::Bundle, DragOwnSource::RiscOsApplication);
        let stamp = Some(listed_stamp());
        let listed = [
            (bundle, "/Users/ann/Applications/Edit.app", stamp),
            (bundle, "/System/Commands/ls.app", None),
            (riscos, "/Storage/disc/!Edit", stamp),
        ];
        let pictures = listed.map(|(source, path, stamp)| {
            let own = DragOwnIcon::new(source, path, stamp).expect("an own picture");
            assert_eq!(
                (own.source(), own.path(), own.stamp()),
                (source, path, stamp)
            );
            DragPicture {
                own: Some(own),
                ..picture("app-bundle", Some((4, -2)))
            }
        });
        let name = DocumentName::new("Edit.app").expect("a valid name");
        let drag = WindowRequest::BeginDrag {
            window_id: 9,
            items: DragItems::new(name, 3, false, pictures).expect("three items"),
        };
        assert_eq!(WindowRequest::from_bytes(&drag.frame()), Ok(drag));

        for (source, path, why) in [
            (bundle, "Applications/Edit.app", "relative"),
            (bundle, "", "no path"),
            (bundle, "/Users/ann/Edit.app/", "no last component"),
            (bundle, "/Users/ann/Edit", "no bundle's name"),
            (bundle, "/Storage/disc/!Edit", "a RISC OS name"),
            (riscos, "/Storage/disc/Edit", "no application name"),
            (riscos, "/Storage/disc/!", "a bare bang"),
            (bundle, "/Users/ann/\u{7}.app", "a control character"),
        ] {
            assert_eq!(
                DragOwnIcon::new(source, path, None),
                Err(Errno::OutOfRange),
                "{why}"
            );
        }
        let over = alloc::format!("/{}/x.app", "d".repeat(ICON_PATH_MAX));
        assert_eq!(
            DragOwnIcon::new(bundle, &over, None),
            Err(Errno::LengthOutOfRange),
            "a path past the bound"
        );
    }

    /// An own picture is read only as it was written: a path that is not
    /// absolute, a bundle tagged as a RISC OS application, an unknown source,
    /// a stamp flagged with no own picture, a path running past the frame and
    /// a time that is not canonical are refused.
    #[test]
    fn a_drag_own_picture_is_read_only_as_it_was_written() {
        let name = DocumentName::new("Edit.app").expect("a valid name");
        let path = "/Users/ann/Edit.app";
        let own =
            DragOwnIcon::new(DragOwnSource::Bundle, path, Some(listed_stamp())).expect("a bundle");
        let carried = DragPicture {
            own: Some(own),
            ..picture("app-bundle", None)
        };
        let drag = WindowRequest::BeginDrag {
            window_id: 9,
            items: DragItems::new(name, 1, false, [carried]).expect("one bundle"),
        };
        let bytes = drag.frame();
        assert_eq!(WindowRequest::from_bytes(&bytes), Ok(drag));
        let at = DRAG_NAME_OFFSET + "Edit.app".len() + 1;
        assert_eq!(bytes[at], DRAG_PICTURE_OWN | DRAG_PICTURE_STAMPED);
        let own_at = at + DRAG_PICTURE_HEAD + "app-bundle".len();
        let path_at = own_at + DRAG_OWN_HEAD;
        let nanos_at = path_at + path.len() + 16;
        let mut relative = bytes;
        relative[path_at] = b'U';
        let mut retagged = bytes;
        retagged[own_at] = DragOwnSource::RiscOsApplication.to_wire();
        let mut unknown = bytes;
        unknown[own_at] = 0;
        let mut overrun = bytes;
        overrun[own_at + 1] = u8::MAX;
        let mut late = bytes;
        late[nanos_at..nanos_at + 4].copy_from_slice(&1_000_000_000u32.to_le_bytes());
        let plain = WindowRequest::BeginDrag {
            window_id: 9,
            items: DragItems::new(name, 1, false, [picture("app-bundle", None)])
                .expect("one bundle"),
        };
        let mut unowned = plain.frame();
        unowned[at] = DRAG_PICTURE_STAMPED;
        for (bad, refusal, why) in [
            (&relative, Errno::OutOfRange, "not absolute"),
            (&retagged, Errno::OutOfRange, "a bundle tagged RISC OS"),
            (&unknown, Errno::OutOfRange, "an unknown source"),
            (&unowned, Errno::OutOfRange, "a stamp with no own picture"),
            (&overrun, Errno::BufferTooSmall, "a path past the frame"),
            (&late, Errno::TimestampOutOfRange, "a time not canonical"),
        ] {
            assert_eq!(WindowRequest::from_bytes(bad), Err(refusal), "{why}");
        }
    }

    /// The ending a source hides is a whole tail of the name, never all of it
    /// nor half a character, and the name it leaves is the one shown.
    #[test]
    fn a_drag_hides_only_a_whole_ending_of_its_name() {
        let name = DocumentName::new("Sprites,ff9").expect("a valid name");
        let items =
            DragItems::new(name, 1, true, [picture("image-sprite", None)]).expect("one file");
        let hidden = items.with_hidden_ending(4).expect("a whole ending");
        assert_eq!(
            (hidden.shown_name(), hidden.hidden_ending()),
            ("Sprites", 4)
        );
        assert_eq!(items.shown_name(), "Sprites,ff9");
        for refused in [11, 12, 300] {
            assert_eq!(
                items.with_hidden_ending(refused),
                Err(Errno::OutOfRange),
                "{refused}"
            );
        }
        let accented = DocumentName::new("caf\u{e9}").expect("a valid name");
        let accented = DragItems::new(accented, 1, true, [picture("file", None)]).expect("a file");
        assert_eq!(
            accented.with_hidden_ending(1),
            Err(Errno::OutOfRange),
            "half a character"
        );
        let drag = WindowRequest::BeginDrag {
            window_id: 9,
            items: hidden,
        };
        let len = drag.wire_len();
        assert_eq!(WindowRequest::from_bytes(&drag.frame()[..len]), Ok(drag));
        let mut whole = drag.frame();
        whole[DRAG_NAME_OFFSET + "Sprites,ff9".len()] = 11;
        assert_eq!(
            WindowRequest::from_bytes(&whole[..len]),
            Err(Errno::OutOfRange),
            "all of the name"
        );
    }

    /// A drag carries the filetype its first item's volume records exactly
    /// when its flag says so: a filetype past twelve bits, and one sent
    /// without the flag, are refused rather than read either way.
    #[test]
    fn a_drag_carries_its_first_items_filetype_only_when_flagged() {
        let name = DocumentName::new("Prog").expect("a valid name");
        let basic = crate::fs::Filetype::new(0xFFB).expect("twelve bits");
        let typed = WindowRequest::BeginDrag {
            window_id: 9,
            items: DragItems::new(name, 1, true, [picture("file", None)])
                .expect("one openable file")
                .with_filetype(Some(basic)),
        };
        let len = typed.wire_len();
        let bytes = typed.frame();
        assert_eq!(WindowRequest::from_bytes(&bytes[..len]), Ok(typed));
        let WindowRequest::BeginDrag { items, .. } = typed else {
            unreachable!("built as a drag")
        };
        assert_eq!(items.filetype(), Some(basic));

        let mut wide = bytes;
        put_u16(&mut wide, DRAG_FILETYPE_OFFSET, 0x1000);
        assert_eq!(
            WindowRequest::from_bytes(&wide[..len]),
            Err(Errno::OutOfRange)
        );
        let mut unflagged = bytes;
        unflagged[DRAG_FLAGS_OFFSET] &= !DRAG_TYPED;
        assert_eq!(
            WindowRequest::from_bytes(&unflagged[..len]),
            Err(Errno::OutOfRange)
        );
        let plain = WindowRequest::BeginDrag {
            window_id: 9,
            items: DragItems::new(name, 1, true, [picture("file", None)])
                .expect("one openable file"),
        };
        let plain_bytes = plain.frame();
        assert_eq!(read_u16(&plain_bytes, DRAG_FILETYPE_OFFSET), 0);
        let mut flagged = plain_bytes;
        flagged[DRAG_FLAGS_OFFSET] |= DRAG_TYPED;
        let WindowRequest::BeginDrag { items, .. } =
            WindowRequest::from_bytes(&flagged[..plain.wire_len()]).expect("a typed drag")
        else {
            unreachable!("decoded as a drag")
        };
        assert_eq!(items.filetype().map(crate::fs::Filetype::get), Some(0));
    }

    #[test]
    fn a_verdict_outside_refuse_copy_move_and_link_is_refused() {
        let frame = WindowRequest::DragVerdict {
            window_id: 9,
            serial: 1,
            verdict: Some(DropOperation::Link),
        };
        let len = frame.wire_len();
        let mut bytes = frame.frame();
        assert_eq!(
            WindowRequest::from_bytes(&bytes[..len]),
            Ok(frame),
            "a link verdict crosses"
        );
        bytes[WINDOW_ID_WIRE_LEN + 4] = 4;
        assert_eq!(
            WindowRequest::from_bytes(&bytes[..len]),
            Err(Errno::OutOfRange)
        );
    }

    #[test]
    fn every_drag_report_and_drop_site_round_trips() {
        let events = [
            WindowEvent::DragOver {
                window_id: 4,
                serial: 0,
                at: DragAt::Nowhere,
                shift: false,
            },
            WindowEvent::DragOver {
                window_id: 4,
                serial: u32::MAX,
                at: DragAt::Window { x: 0, y: u32::MAX },
                shift: true,
            },
            WindowEvent::DragOver {
                window_id: 4,
                serial: 7,
                at: DragAt::Desktop,
                shift: true,
            },
            WindowEvent::DragEnded {
                window_id: 4,
                site: DropSite::Nothing,
            },
            WindowEvent::DragEnded {
                window_id: 4,
                site: DropSite::Application,
            },
            WindowEvent::DragEnded {
                window_id: 4,
                site: DropSite::Placed,
            },
            WindowEvent::DragEnded {
                window_id: 4,
                site: DropSite::Window {
                    window_id: u64::MAX,
                    x: 12,
                    y: 0,
                    operation: DropOperation::Copy,
                },
            },
            WindowEvent::DragEnded {
                window_id: 4,
                site: DropSite::Desktop {
                    serial: 9,
                    operation: DropOperation::Move,
                },
            },
            WindowEvent::DragEnded {
                window_id: 4,
                site: DropSite::Desktop {
                    serial: 10,
                    operation: DropOperation::Link,
                },
            },
        ];
        for event in events {
            assert_eq!(WindowEvent::from_bytes(&event.to_le_bytes()), Ok(event));
        }
    }

    #[test]
    fn a_drag_event_carrying_what_its_case_does_not_is_refused() {
        let over = |at| {
            WindowEvent::DragOver {
                window_id: 4,
                serial: 1,
                at,
                shift: false,
            }
            .to_le_bytes()
        };
        let mut placed_desktop = over(DragAt::Desktop);
        placed_desktop[DRAG_EVENT_X_OFFSET] = 1;
        assert_eq!(
            WindowEvent::from_bytes(&placed_desktop),
            Err(Errno::BadMagic)
        );
        let mut unknown = over(DragAt::Nowhere);
        unknown[DRAG_EVENT_KIND_OFFSET] = 9;
        assert_eq!(WindowEvent::from_bytes(&unknown), Err(Errno::OutOfRange));
        let mut shift = over(DragAt::Nowhere);
        shift[DRAG_EVENT_SHIFT_OFFSET] = 2;
        assert_eq!(WindowEvent::from_bytes(&shift), Err(Errno::OutOfRange));

        let ended = |site| WindowEvent::DragEnded { window_id: 4, site }.to_le_bytes();
        let window = DropSite::Window {
            window_id: 5,
            x: 1,
            y: 1,
            operation: DropOperation::Copy,
        };
        let mut unaddressed = ended(window);
        unaddressed[DRAG_EVENT_WINDOW_OFFSET..].copy_from_slice(&0u64.to_le_bytes());
        assert_eq!(
            WindowEvent::from_bytes(&unaddressed),
            Err(Errno::OutOfRange)
        );
        let mut numbered = ended(window);
        numbered[DRAG_EVENT_SERIAL_OFFSET] = 1;
        assert_eq!(WindowEvent::from_bytes(&numbered), Err(Errno::BadMagic));
        let mut unoperated = ended(window);
        unoperated[DRAG_EVENT_SHIFT_OFFSET] = 0;
        assert_eq!(WindowEvent::from_bytes(&unoperated), Err(Errno::OutOfRange));
        let mut nothing_moved = ended(DropSite::Nothing);
        nothing_moved[DRAG_EVENT_SHIFT_OFFSET] = 1;
        assert_eq!(
            WindowEvent::from_bytes(&nothing_moved),
            Err(Errno::BadMagic)
        );
    }

    #[test]
    fn every_save_offer_event_round_trips() {
        let events = [
            WindowEvent::SaveOffered {
                window_id: 4,
                serial: 0,
                x: 0,
                y: 0,
            },
            WindowEvent::SaveOffered {
                window_id: u64::MAX,
                serial: u32::MAX,
                x: u32::MAX,
                y: 1,
            },
            WindowEvent::SaveOfferEnded {
                window_id: 4,
                serial: 3,
                dropped: None,
            },
            WindowEvent::SaveOfferEnded {
                window_id: 4,
                serial: u32::MAX,
                dropped: Some((u32::MAX, 0)),
            },
        ];
        for event in events {
            assert_eq!(WindowEvent::from_bytes(&event.to_le_bytes()), Ok(event));
        }
    }

    #[test]
    fn a_save_offer_event_carrying_what_its_case_does_not_is_refused() {
        let ended = WindowEvent::SaveOfferEnded {
            window_id: 4,
            serial: 1,
            dropped: Some((2, 3)),
        }
        .to_le_bytes();
        let mut flag = ended;
        flag[SAVE_EVENT_DROPPED_OFFSET] = 2;
        assert_eq!(WindowEvent::from_bytes(&flag), Err(Errno::OutOfRange));
        let mut padded = ended;
        padded[SAVE_EVENT_DROPPED_OFFSET + 1] = 1;
        assert_eq!(WindowEvent::from_bytes(&padded), Err(Errno::BadMagic));
        let mut past = ended;
        past[SAVE_EVENT_DROP_X_OFFSET + 8] = 1;
        assert_eq!(WindowEvent::from_bytes(&past), Err(Errno::BadMagic));
        let mut left_placed = WindowEvent::SaveOfferEnded {
            window_id: 4,
            serial: 1,
            dropped: None,
        }
        .to_le_bytes();
        left_placed[SAVE_EVENT_DROP_X_OFFSET] = 1;
        assert_eq!(
            WindowEvent::from_bytes(&left_placed),
            Err(Errno::BadMagic),
            "a point beside an offer that left is refused"
        );
        let mut offered = WindowEvent::SaveOffered {
            window_id: 4,
            serial: 1,
            x: 2,
            y: 3,
        }
        .to_le_bytes();
        offered[SAVE_EVENT_Y_OFFSET + 4] = 1;
        assert_eq!(WindowEvent::from_bytes(&offered), Err(Errno::BadMagic));
        let mut unaddressed = ended;
        unaddressed[8..16].copy_from_slice(&0u64.to_le_bytes());
        assert_eq!(
            WindowEvent::from_bytes(&unaddressed),
            Err(Errno::OutOfRange)
        );
    }

    #[test]
    fn every_items_offer_event_round_trips_and_carries_nothing_else() {
        let events = [
            WindowEvent::ItemsOffered {
                window_id: 9,
                drag: u32::MAX,
                serial: 4,
                x: 0,
                y: u32::MAX,
                shift: true,
            },
            WindowEvent::ItemsOffered {
                window_id: u64::MAX,
                drag: 1,
                serial: u32::MAX,
                x: 7,
                y: 8,
                shift: false,
            },
            WindowEvent::ItemsOfferEnded {
                window_id: 9,
                serial: 5,
                dropped: None,
            },
            WindowEvent::ItemsOfferEnded {
                window_id: 9,
                serial: 6,
                dropped: Some(OfferDrop {
                    x: 3,
                    y: u32::MAX,
                    operation: DropOperation::Move,
                }),
            },
        ];
        for event in events {
            assert_eq!(WindowEvent::from_bytes(&event.to_le_bytes()), Ok(event));
        }
        let offered = events[0].to_le_bytes();
        let mut shift = offered;
        shift[ITEMS_EVENT_SHIFT_OFFSET] = 2;
        assert_eq!(WindowEvent::from_bytes(&shift), Err(Errno::OutOfRange));
        let mut padded = offered;
        padded[ITEMS_EVENT_SHIFT_OFFSET + 1] = 1;
        assert_eq!(WindowEvent::from_bytes(&padded), Err(Errno::BadMagic));
        let mut past = offered;
        past[ITEMS_EVENT_DRAG_OFFSET + 4] = 1;
        assert_eq!(WindowEvent::from_bytes(&past), Err(Errno::BadMagic));
        let mut flag = events[3].to_le_bytes();
        flag[SAVE_EVENT_DROPPED_OFFSET] = 2;
        assert_eq!(WindowEvent::from_bytes(&flag), Err(Errno::OutOfRange));
        let mut refused = events[3].to_le_bytes();
        refused[OFFER_END_OPERATION_OFFSET] = 0;
        assert_eq!(
            WindowEvent::from_bytes(&refused),
            Err(Errno::OutOfRange),
            "a drop doing nothing is no drop"
        );
        let mut left = events[2].to_le_bytes();
        left[OFFER_END_OPERATION_OFFSET] = 1;
        assert_eq!(
            WindowEvent::from_bytes(&left),
            Err(Errno::BadMagic),
            "an offer that left drops nothing"
        );
        let mut saved = WindowEvent::SaveOfferEnded {
            window_id: 9,
            serial: 6,
            dropped: Some((3, 4)),
        }
        .to_le_bytes();
        saved[OFFER_END_OPERATION_OFFSET] = 1;
        assert_eq!(
            WindowEvent::from_bytes(&saved),
            Err(Errno::BadMagic),
            "a save carries no operation"
        );
    }

    #[test]
    fn a_file_offer_carries_its_drag_serial_and_point_and_nothing_else() {
        let offer = WindowEvent::FileOffered {
            window_id: 9,
            drag: u32::MAX,
            serial: u32::MAX,
            x: 0,
            y: u32::MAX,
        };
        let bytes = offer.to_le_bytes();
        assert_eq!(WindowEvent::from_bytes(&bytes), Ok(offer));
        let mut shifted = bytes;
        shifted[ITEMS_EVENT_SHIFT_OFFSET] = 1;
        assert_eq!(
            WindowEvent::from_bytes(&shifted),
            Err(Errno::BadMagic),
            "a file is placed whatever is held"
        );
        let mut past = bytes;
        past[ITEMS_EVENT_DRAG_OFFSET + 4] = 1;
        assert_eq!(WindowEvent::from_bytes(&past), Err(Errno::BadMagic));
        let mut unaddressed = bytes;
        unaddressed[8..16].copy_from_slice(&0u64.to_le_bytes());
        assert!(WindowEvent::from_bytes(&unaddressed).is_err());
    }

    #[test]
    fn a_file_read_and_a_placed_drop_round_trip_and_name_a_delegation() {
        let name = DocumentName::new("map.png").expect("a name");
        let grant = core::num::NonZeroU64::new(41).expect("a grant");
        let requests = |index| match index {
            0 => WindowRequest::OfferedFile {
                window_id: 3,
                serial: u32::MAX,
            },
            1 | 2 => WindowRequest::FileOfferAnswer {
                window_id: 3,
                serial: 5,
                places: index == 1,
            },
            3 => WindowRequest::PlaceDropped {
                window_id: u64::MAX,
                name,
                grant,
            },
            _ => WindowRequest::PlaceDropped {
                window_id: 2,
                name: DocumentName::new("").expect("no name"),
                grant,
            },
        };
        for request in (0..5).map(requests) {
            let frame = request.frame();
            assert_eq!(frame.len(), request.wire_len());
            assert_eq!(WindowRequest::from_bytes(&frame), Ok(request));
            assert!(WindowRequest::from_bytes(&frame[..frame.len() - 1]).is_err());
            let mut unaddressed = frame;
            unaddressed[8..16].copy_from_slice(&0u64.to_le_bytes());
            assert_eq!(
                WindowRequest::from_bytes(&unaddressed),
                Err(Errno::OutOfRange)
            );
        }
        let placed = WindowRequest::PlaceDropped {
            window_id: 2,
            name,
            grant,
        }
        .frame();
        let mut ungranted = placed;
        ungranted[PLACE_DROPPED_GRANT_OFFSET..][..8].copy_from_slice(&0u64.to_le_bytes());
        assert_eq!(
            WindowRequest::from_bytes(&ungranted),
            Err(Errno::OutOfRange),
            "a placed drop names a delegation"
        );
        let mut longer = placed;
        longer[PLACE_DROPPED_NAME_LEN_OFFSET] += 1;
        assert!(
            WindowRequest::from_bytes(&longer).is_err(),
            "a name longer than the frame"
        );
        let mut answer = WindowRequest::FileOfferAnswer {
            window_id: 3,
            serial: 5,
            places: true,
        }
        .frame();
        answer[WINDOW_ID_WIRE_LEN + 4] = 2;
        assert_eq!(
            WindowRequest::from_bytes(&answer),
            Err(Errno::OutOfRange),
            "an answer is one flag"
        );
    }

    #[test]
    fn an_offered_file_reply_carries_a_media_type_and_refuses_one_out_of_form() {
        let mut out = [0u8; WINDOW_OFFERED_FILE_REPLY_MAX];
        let n = encode_offered_file_reply(&mut out, Ok("image/png"));
        assert_eq!(decode_offered_file_reply(&out[..n]), Ok("image/png"));
        let longest = "t".repeat(crate::MIME_TYPE_MAX);
        let n = encode_offered_file_reply(&mut out, Ok(&longest));
        assert_eq!(decode_offered_file_reply(&out[..n]), Ok(longest.as_str()));
        let longer = alloc::format!("{longest}t");
        let n = encode_offered_file_reply(&mut out, Ok(&longer));
        assert_eq!(
            decode_offered_file_reply(&out[..n]),
            Err(Errno::OutOfRange),
            "a type no manifest could declare is never sent"
        );
        let mut past = [b't'; OFFERED_FILE_REPLY_TEXT_OFFSET + crate::MIME_TYPE_MAX + 1];
        past[..OFFERED_FILE_REPLY_TEXT_OFFSET].fill(0);
        past[OFFERED_FILE_REPLY_TEXT_OFFSET - 1] = u8::try_from(longer.len()).unwrap();
        assert_eq!(
            decode_offered_file_reply(&past),
            Err(Errno::OutOfRange),
            "nor read"
        );
        for wrong in ["", "image/ png", "image/p\u{e9}ng", "a\tb"] {
            let n = encode_offered_file_reply(&mut out, Ok(wrong));
            assert_eq!(
                decode_offered_file_reply(&out[..n]),
                Err(Errno::OutOfRange),
                "{wrong:?}"
            );
        }
        let n = encode_offered_file_reply(&mut out, Err(Errno::NotFound));
        assert_eq!(decode_offered_file_reply(&out[..n]), Err(Errno::NotFound));
        let n = encode_offered_file_reply(&mut out, Ok("image/png"));
        assert_eq!(
            decode_offered_file_reply(&out[..n - 1]),
            Err(Errno::LengthOutOfRange)
        );
        let mut control = out;
        control[OFFERED_FILE_REPLY_TEXT_OFFSET] = 0x07;
        assert_eq!(
            decode_offered_file_reply(&control[..n]),
            Err(Errno::OutOfRange)
        );
    }

    #[test]
    fn an_items_offer_answer_and_an_item_read_round_trip() {
        for request in [
            WindowRequest::ItemsOfferAnswer {
                window_id: 3,
                serial: u32::MAX,
                verdict: Some(DropOperation::Move),
            },
            WindowRequest::ItemsOfferAnswer {
                window_id: 3,
                serial: 0,
                verdict: None,
            },
            WindowRequest::OfferedItems {
                window_id: u64::MAX,
                drag: 2,
                from: u32::MAX,
            },
        ] {
            let frame = request.frame();
            assert_eq!(WindowRequest::from_bytes(&frame), Ok(request));
            assert!(WindowRequest::from_bytes(&frame[..frame.len() - 1]).is_err());
            let mut unaddressed = frame;
            unaddressed[8..16].copy_from_slice(&0u64.to_le_bytes());
            assert_eq!(
                WindowRequest::from_bytes(&unaddressed),
                Err(Errno::OutOfRange)
            );
        }
    }

    #[test]
    fn a_save_answer_is_one_flag_and_a_save_into_needs_only_a_window() {
        let answer = WindowRequest::SaveOfferAnswer {
            window_id: 9,
            serial: 1,
            accepts: true,
        };
        let mut bytes = answer.frame();
        bytes[WINDOW_ID_WIRE_LEN + 4] = 2;
        assert_eq!(WindowRequest::from_bytes(&bytes), Err(Errno::OutOfRange));
        let declined = WindowRequest::SaveInto {
            window_id: 9,
            serial: 2,
            location: 0,
        };
        let len = declined.wire_len();
        assert_eq!(WindowRequest::from_bytes(&declined.frame()), Ok(declined));
        let mut unaddressed = declined.frame();
        unaddressed[8..16].copy_from_slice(&0u64.to_le_bytes());
        assert_eq!(
            WindowRequest::from_bytes(&unaddressed),
            Err(Errno::OutOfRange)
        );
        assert_eq!(
            WindowRequest::from_bytes(&declined.frame()[..len - 1]),
            Err(Errno::BufferTooSmall)
        );
    }

    #[test]
    fn an_offered_items_page_holds_what_fits_and_refuses_a_frame_that_misstates_it() {
        let mut out = [0u8; WINDOW_OFFERED_ITEMS_REPLY_MAX];
        let id = |node| crate::fs::FileId {
            volume: [0xA5; 16],
            node,
        };
        let paths = ["/Users/ann/Desktop/a.txt", "/Users/ann/Desktop/Work"];
        let items = || {
            paths
                .iter()
                .zip(1..)
                .map(|(path, node)| OfferedItem { path, id: id(node) })
        };
        let len = encode_offered_items_reply(&mut out, Ok((5, items())));
        let page = decode_offered_items_reply(&out[..len]).expect("a page");
        assert_eq!((page.total(), page.len()), (5, 2));
        assert_eq!(
            page.iter()
                .map(|item| (item.path, item.id))
                .collect::<alloc::vec::Vec<_>>(),
            items()
                .map(|item| (item.path, item.id))
                .collect::<alloc::vec::Vec<_>>()
        );
        assert_eq!(
            decode_offered_items_reply(&out[..len - 1]),
            Err(Errno::BufferTooSmall),
            "a frame cut inside its last item"
        );
        let mut longer = out;
        longer[len] = 1;
        assert_eq!(
            decode_offered_items_reply(&longer[..=len]),
            Err(Errno::LengthOutOfRange),
            "a frame longer than what it holds"
        );

        let mut widest = "d".repeat(crate::FS_PATH_MAX - 1);
        widest.insert(0, '/');
        let wide = [widest.as_str(), widest.as_str()].map(|path| OfferedItem { path, id: id(9) });
        let len = encode_offered_items_reply(&mut out, Ok((2, wide)));
        let page = decode_offered_items_reply(&out[..len]).expect("a page");
        assert_eq!(
            page.len(),
            1,
            "the widest item fits alone, and the next waits"
        );
        assert_eq!(page.iter().next(), Some(wide[0]));

        let mut too_long = "d".repeat(crate::FS_PATH_MAX);
        too_long.insert(0, '/');
        for path in [too_long.as_str(), ""] {
            let len =
                encode_offered_items_reply(&mut out, Ok((1, [OfferedItem { path, id: id(1) }])));
            assert_eq!(
                decode_offered_items_reply(&out[..len]),
                Err(Errno::LengthOutOfRange)
            );
        }
        let len = encode_offered_items_reply(
            &mut out,
            Err::<(u32, [OfferedItem<'_>; 0]), _>(Errno::NotFound),
        );
        assert_eq!(
            decode_offered_items_reply(&out[..len]),
            Err(Errno::NotFound)
        );
        let len = encode_offered_items_reply(&mut out, Ok((0, [])));
        assert!(decode_offered_items_reply(&out[..len])
            .expect("empty")
            .is_empty());
        let len = encode_offered_items_reply(&mut out, Ok((1, items())));
        assert_eq!(
            decode_offered_items_reply(&out[..len]),
            Err(Errno::OutOfRange),
            "a page holding more than the drag carries"
        );
    }

    #[test]
    fn a_path_reply_round_trips_and_refuses_a_frame_that_misstates_it() {
        let mut out = [0u8; WINDOW_PATH_REPLY_MAX];
        let mut widest = "d".repeat(crate::FS_PATH_MAX - 1);
        widest.insert(0, '/');
        for path in ["/Users/ann/Desktop", widest.as_str()] {
            let len = encode_path_reply(&mut out, Ok(path));
            assert_eq!(decode_path_reply(&out[..len]), Ok(path));
            assert_eq!(
                decode_path_reply(&out[..len - 1]),
                Err(Errno::LengthOutOfRange)
            );
        }
        let mut too_long = "d".repeat(crate::FS_PATH_MAX);
        too_long.insert(0, '/');
        let len = encode_path_reply(&mut out, Ok(&too_long));
        assert_eq!(decode_path_reply(&out[..len]), Err(Errno::LengthOutOfRange));
        let len = encode_path_reply(&mut out, Err(Errno::NotFound));
        assert_eq!(decode_path_reply(&out[..len]), Err(Errno::NotFound));
        let len = encode_path_reply(&mut out, Ok(""));
        assert_eq!(decode_path_reply(&out[..len]), Err(Errno::OutOfRange));
        assert_eq!(decode_path_reply(&out[..3]), Err(Errno::BufferTooSmall));
    }

    #[test]
    fn a_picked_name_reply_round_trips_and_refuses_a_frame_that_misstates_it() {
        let mut out = [0u8; WINDOW_PICKED_NAME_REPLY_MAX];
        for text in ["", "notes.txt", &"n".repeat(crate::FS_NAME_MAX)] {
            let name = DocumentName::new(text).expect("a valid name");
            let len = encode_picked_name_reply(&mut out, Ok(&name));
            assert_eq!(
                len,
                PICKED_NAME_REPLY_TEXT_OFFSET + text.len(),
                "only as long as the name"
            );
            assert_eq!(decode_picked_name_reply(&out[..len]), Ok(name));
        }
        let len = encode_picked_name_reply(&mut out, Err(Errno::NotFound));
        assert_eq!(decode_picked_name_reply(&out[..len]), Err(Errno::NotFound));

        let name = DocumentName::new("notes.txt").expect("a valid name");
        let len = encode_picked_name_reply(&mut out, Ok(&name));
        assert_eq!(
            decode_picked_name_reply(&out[..len - 1]),
            Err(Errno::LengthOutOfRange)
        );
        assert_eq!(
            decode_picked_name_reply(&out[..4]),
            Err(Errno::BufferTooSmall)
        );
        out[PICKED_NAME_REPLY_TEXT_OFFSET] = 0xFF;
        assert_eq!(
            decode_picked_name_reply(&out[..len]),
            Err(Errno::OutOfRange)
        );
    }

    #[test]
    fn set_title_refuses_a_zero_id_a_malformed_title_and_an_over_long_frame() {
        let base = WindowRequest::SetTitle {
            window_id: 9,
            title: WindowTitle::new("Documents").expect("a valid title"),
        }
        .frame();
        let mut zero_id = base;
        zero_id[8..16].copy_from_slice(&0u64.to_le_bytes());
        assert_eq!(WindowRequest::from_bytes(&zero_id), Err(Errno::OutOfRange));
        // A declared length past the fixed title block.
        let mut over_len = base;
        over_len[SET_TITLE_LEN_OFFSET] = u8::try_from(WINDOW_TITLE_MAX + 1).expect("fits a u8");
        assert_eq!(
            WindowRequest::from_bytes(&over_len),
            Err(Errno::LengthOutOfRange)
        );
        // A control character and invalid UTF-8 inside the declared text.
        let mut control_char = base;
        control_char[SET_TITLE_TEXT_OFFSET] = 0x1b;
        assert_eq!(
            WindowRequest::from_bytes(&control_char),
            Err(Errno::OutOfRange)
        );
        let mut invalid_utf8 = base;
        invalid_utf8[SET_TITLE_TEXT_OFFSET] = 0xFF;
        assert_eq!(
            WindowRequest::from_bytes(&invalid_utf8),
            Err(Errno::OutOfRange)
        );
        // A dirty byte past the declared text, and past the whole block.
        let title_len = usize::from(base[SET_TITLE_LEN_OFFSET]);
        let mut dirty_title_tail = base;
        dirty_title_tail[SET_TITLE_TEXT_OFFSET + title_len] = 1;
        assert_eq!(
            WindowRequest::from_bytes(&dirty_title_tail),
            Err(Errno::BadMagic)
        );
        assert_eq!(base.len(), SET_TITLE_WIRE_LEN);
        assert_eq!(
            WindowRequest::from_bytes(&base.over_long(1)),
            Err(Errno::BadMagic)
        );
    }

    #[test]
    fn set_backdrop_blur_refuses_a_zero_id_an_over_large_radius_and_an_over_long_frame() {
        let base = WindowRequest::SetBackdropBlur {
            window_id: 9,
            radius_px: 4,
        };
        let mut zero_id = base.frame();
        zero_id[8..16].copy_from_slice(&0u64.to_le_bytes());
        assert_eq!(WindowRequest::from_bytes(&zero_id), Err(Errno::OutOfRange));
        let mut over_radius = base.frame();
        let over = WINDOW_BACKDROP_BLUR_MAX_PX + 1;
        over_radius[16..18].copy_from_slice(&over.to_le_bytes());
        assert_eq!(
            WindowRequest::from_bytes(&over_radius),
            Err(Errno::LengthOutOfRange)
        );
        assert_eq!(
            WindowRequest::from_bytes(&base.frame().over_long(1)),
            Err(Errno::BadMagic)
        );
    }

    #[test]
    fn decode_fails_closed_on_malformed_framing() {
        let good = sample_create().frame();

        assert_eq!(
            WindowRequest::from_bytes(&good.truncated()),
            Err(Errno::BufferTooSmall)
        );
        let mut bad_magic = good;
        bad_magic[0] ^= 0xFF;
        assert_eq!(WindowRequest::from_bytes(&bad_magic), Err(Errno::BadMagic));
        let mut bad_version = good;
        bad_version[4] = 9;
        assert_eq!(
            WindowRequest::from_bytes(&bad_version),
            Err(Errno::AbiVersionUnsupported)
        );
        // Neither the never-allocated zero nor a far-future operation
        // decodes: an unknown op is refused before its payload is read.
        for op in [0u8, 250] {
            let mut bad_op = good;
            bad_op[6] = op;
            assert_eq!(WindowRequest::from_bytes(&bad_op), Err(Errno::OutOfRange));
        }
    }

    #[test]
    fn create_bounds_are_enforced() {
        let encode = |frame_count: u32, width: u32, height: u32, stride: u32, format: u8| {
            let mut bytes = sample_create().frame();
            bytes[24..28].copy_from_slice(&frame_count.to_le_bytes());
            bytes[28..32].copy_from_slice(&width.to_le_bytes());
            bytes[32..36].copy_from_slice(&height.to_le_bytes());
            bytes[36..40].copy_from_slice(&stride.to_le_bytes());
            bytes[40] = format;
            WindowRequest::from_bytes(&bytes)
        };
        assert_eq!(encode(0, 320, 200, 1280, 2), Err(Errno::LengthOutOfRange));
        assert_eq!(
            encode(WINDOW_MAX_FRAMES + 1, 320, 200, 1280, 2),
            Err(Errno::LengthOutOfRange)
        );
        assert_eq!(encode(2, 0, 200, 1280, 2), Err(Errno::LengthOutOfRange));
        assert_eq!(encode(2, 320, 0, 1280, 2), Err(Errno::LengthOutOfRange));
        assert_eq!(encode(2, 320, 200, 1279, 2), Err(Errno::LengthOutOfRange));
        assert_eq!(encode(2, 320, 200, 1280, 9), Err(Errno::OutOfRange));
        assert!(encode(WINDOW_MAX_FRAMES, 320, 200, 1280, 2).is_ok());
    }

    #[test]
    fn create_carries_the_resizable_flag_and_rejects_a_dirty_flag_byte() {
        // The flag round-trips both ways.
        let resizable = sample_create_min(0, 0);
        let bytes = resizable.frame();
        assert_eq!(WindowRequest::from_bytes(&bytes), Ok(resizable));
        // The flag lives at the byte just past the title.
        assert_eq!(bytes[CREATE_SIZING_OFFSET], 1);
        assert_eq!(sample_create().frame()[CREATE_SIZING_OFFSET], 0);
        // A flag byte outside {0, 1} is refused, never coerced.
        let mut bad = sample_create().frame();
        bad[CREATE_SIZING_OFFSET] = 2;
        assert_eq!(WindowRequest::from_bytes(&bad), Err(Errno::OutOfRange));
    }

    #[test]
    fn create_carries_the_declared_minimum_client_size() {
        let request = sample_create_min(240, 160);
        let bytes = request.frame();
        assert_eq!(WindowRequest::from_bytes(&bytes), Ok(request));
        // The pair follows the resizable flag, in that order.
        assert_eq!(
            bytes[create_sizing_at(SIZING_MIN_WIDTH)..create_sizing_at(SIZING_MIN_WIDTH) + 4],
            240u32.to_le_bytes()
        );
        assert_eq!(
            bytes[create_sizing_at(SIZING_MIN_HEIGHT)..create_sizing_at(SIZING_MIN_HEIGHT) + 4],
            160u32.to_le_bytes()
        );
        // Zero declares no minimum of the app's own, per axis, and the
        // widest floor an app can state survives the round trip intact.
        for (min_w, min_h) in [(0, 0), (240, 0), (0, 160), (u32::MAX, u32::MAX)] {
            let request = sample_create_min(min_w, min_h);
            assert_eq!(WindowRequest::from_bytes(&request.frame()), Ok(request));
        }
    }

    #[test]
    fn create_carries_the_declared_maximum_client_size() {
        let request = sample_create_ranged(240, 160, 900, 700);
        let bytes = request.frame();
        assert_eq!(WindowRequest::from_bytes(&bytes), Ok(request));
        // The ceiling follows the floor, width before height.
        assert_eq!(
            bytes[create_sizing_at(SIZING_MAX_WIDTH)..create_sizing_at(SIZING_MAX_WIDTH) + 4],
            900u32.to_le_bytes()
        );
        assert_eq!(
            bytes[create_sizing_at(SIZING_MAX_HEIGHT)..create_sizing_at(SIZING_MAX_HEIGHT) + 4],
            700u32.to_le_bytes()
        );
        // Zero declares no ceiling of the app's own, per axis; a ceiling
        // equal to the floor is the window that may only be dragged to the
        // one size, which is a range and not a contradiction.
        for (max_w, max_h) in [(0, 0), (900, 0), (0, 700), (240, 160), (u32::MAX, u32::MAX)] {
            let request = sample_create_ranged(240, 160, max_w, max_h);
            assert_eq!(WindowRequest::from_bytes(&request.frame()), Ok(request));
        }
    }

    #[test]
    fn create_refuses_a_maximum_below_its_own_minimum() {
        // A ceiling under the floor names no size the window could be
        // dragged to, so neither end of the channel accepts it: the encoder
        // refuses to send one and the decoder refuses to read one.
        for (max_w, max_h) in [(239u32, 160u32), (240, 159), (1, 1)] {
            let request = sample_create_ranged(240, 160, max_w, max_h);
            let mut out = [0u8; WindowRequest::MAX_WIRE_LEN];
            assert_eq!(request.encode(&mut out), Err(Errno::OutOfRange));

            let mut bytes = sample_create_min(240, 160).frame();
            bytes[create_sizing_at(SIZING_MAX_WIDTH)..create_sizing_at(SIZING_MAX_WIDTH) + 4]
                .copy_from_slice(&max_w.to_le_bytes());
            bytes[create_sizing_at(SIZING_MAX_HEIGHT)..create_sizing_at(SIZING_MAX_HEIGHT) + 4]
                .copy_from_slice(&max_h.to_le_bytes());
            assert_eq!(WindowRequest::from_bytes(&bytes), Err(Errno::OutOfRange));
        }
    }

    #[test]
    fn a_window_is_never_restacked_against_itself_and_a_report_s_flag_is_a_flag() {
        let restack = WindowRequest::RestackWindow {
            window_id: 3,
            anchor: 4,
            place: StackPlace::Behind,
        };
        let mut frame = restack.frame();
        frame[16..24].copy_from_slice(&3u64.to_le_bytes());
        assert_eq!(WindowRequest::from_bytes(&frame), Err(Errno::OutOfRange));
        let against_itself = WindowRequest::RestackWindow {
            window_id: 3,
            anchor: 3,
            place: StackPlace::Behind,
        };
        let mut out = [0u8; WindowRequest::MAX_WIRE_LEN];
        assert_eq!(
            against_itself.encode(&mut out),
            Err(Errno::OutOfRange),
            "nor sent"
        );
        let mut frame = restack.frame();
        frame[24] = 2;
        assert_eq!(
            WindowRequest::from_bytes(&frame),
            Err(Errno::OutOfRange),
            "a place outside the two"
        );
        let mut bytes = WindowEvent::Restacked {
            window_id: 5,
            depth: 2,
            moved: false,
        }
        .to_le_bytes();
        bytes[20] = 2;
        assert!(
            WindowEvent::from_bytes(&bytes).is_err(),
            "whether it moved is a flag"
        );
    }

    #[test]
    fn restating_a_range_names_its_window_and_refuses_a_crossed_one() {
        // A board that changes size changes the range it may be dragged
        // within, so the range is restatable — on the same terms a create
        // states it, and only ever for a window that is named.
        let restated = WindowRequest::SetSizing {
            window_id: 3,
            sizing: WindowSizing::Resizable {
                min_width_px: 240,
                min_height_px: 160,
                max_width_px: 900,
                max_height_px: 700,
            },
        };
        assert_eq!(
            WindowRequest::from_bytes(&restated.frame()),
            Ok(restated),
            "a restated range survives the round trip"
        );

        let mut anonymous = restated.frame();
        anonymous[8..16].copy_from_slice(&0u64.to_le_bytes());
        assert_eq!(
            WindowRequest::from_bytes(&anonymous),
            Err(Errno::OutOfRange)
        );

        let crossed = WindowRequest::SetSizing {
            window_id: 3,
            sizing: WindowSizing::Resizable {
                min_width_px: 240,
                min_height_px: 160,
                max_width_px: 100,
                max_height_px: 700,
            },
        };
        let mut out = [0u8; WindowRequest::MAX_WIRE_LEN];
        assert_eq!(crossed.encode(&mut out), Err(Errno::OutOfRange));

        // The same block layout as a create's, so a range written by one and
        // read by the other cannot mean two different things.
        let created = sample_create_ranged(240, 160, 900, 700).frame();
        assert_eq!(
            restated.frame()[SET_SIZING_OFFSET..SET_SIZING_WIRE_LEN],
            created[CREATE_SIZING_OFFSET..CREATE_WIRE_LEN]
        );
    }

    #[test]
    fn create_refuses_a_resize_range_on_a_fixed_size_window() {
        // A window the window manager never resizes has nothing to measure
        // a floor or a ceiling against, so the contradiction is refused,
        // not ignored.
        for (offset, value) in [
            (create_sizing_at(SIZING_MIN_WIDTH), 240u32),
            (create_sizing_at(SIZING_MIN_HEIGHT), 160),
            (create_sizing_at(SIZING_MAX_WIDTH), 900),
            (create_sizing_at(SIZING_MAX_HEIGHT), 700),
        ] {
            let mut bytes = sample_create().frame();
            bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
            assert_eq!(
                WindowRequest::from_bytes(&bytes),
                Err(Errno::LengthOutOfRange)
            );
        }
        // The fixed-size window that declares nothing still opens.
        assert!(WindowRequest::from_bytes(&sample_create().frame()).is_ok());
    }

    #[test]
    fn every_sizing_an_app_can_ask_for_survives_the_round_trip() {
        // A create an app can build but the session must refuse is a launch
        // that dies with no window, so the refusable combination has to be
        // unspellable rather than merely rejected: these are every sizing
        // that exists, and each decodes back to itself.
        for sizing in [
            WindowSizing::Fixed,
            WindowSizing::Resizable {
                min_width_px: 0,
                min_height_px: 0,
                max_width_px: 0,
                max_height_px: 0,
            },
            WindowSizing::Resizable {
                min_width_px: 240,
                min_height_px: 160,
                max_width_px: 0,
                max_height_px: 0,
            },
            WindowSizing::Resizable {
                min_width_px: 0,
                min_height_px: 0,
                max_width_px: 900,
                max_height_px: 700,
            },
            WindowSizing::Resizable {
                min_width_px: 240,
                min_height_px: 160,
                max_width_px: 900,
                max_height_px: 700,
            },
            WindowSizing::Resizable {
                min_width_px: u32::MAX,
                min_height_px: u32::MAX,
                max_width_px: u32::MAX,
                max_height_px: u32::MAX,
            },
        ] {
            let request = sample_create_sized(sizing);
            assert_eq!(
                WindowRequest::from_bytes(&request.frame()),
                Ok(request),
                "{sizing:?} encodes a frame the session would refuse"
            );
        }
        // An app that states no sizing gets the window that is never
        // resized, not a resizable one with no floor.
        assert_eq!(WindowSizing::default(), WindowSizing::Fixed);
    }

    #[test]
    fn create_refuses_a_truncated_or_dirty_minimum() {
        let bytes = sample_create_min(240, 160).frame();
        // A frame cut short is refused whole, never decoded from the part
        // that arrived — including one cut inside the minimum itself.
        for short in [CREATE_WIRE_LEN - 1, create_sizing_at(SIZING_MIN_WIDTH) + 2] {
            assert_eq!(
                WindowRequest::from_bytes(&bytes[..short]),
                Err(Errno::BufferTooSmall)
            );
        }
        assert_eq!(bytes.len(), CREATE_WIRE_LEN);
        assert_eq!(
            WindowRequest::from_bytes(&bytes.over_long(1)),
            Err(Errno::BadMagic)
        );
    }

    #[test]
    fn create_refuses_a_reserved_event_endpoint() {
        let mut bytes = sample_create().frame();
        bytes[16..24].copy_from_slice(&SEATMGR_ENDPOINT.to_le_bytes());
        assert_eq!(WindowRequest::from_bytes(&bytes), Err(Errno::OutOfRange));
        let mut own = sample_create().frame();
        own[16..24].copy_from_slice(&WINDOW_ENDPOINT.to_le_bytes());
        assert_eq!(WindowRequest::from_bytes(&own), Err(Errno::OutOfRange));
    }

    #[test]
    fn create_popup_enforces_bounds_a_parent_id_an_endpoint_and_a_clean_tail() {
        let base = sample_create_popup();
        // A reserved event endpoint is refused, exactly as `Create`.
        let mut reserved_endpoint = base.frame();
        reserved_endpoint[16..24].copy_from_slice(&SEATMGR_ENDPOINT.to_le_bytes());
        assert_eq!(
            WindowRequest::from_bytes(&reserved_endpoint),
            Err(Errno::OutOfRange)
        );
        // The shared frame-layout bounds still hold: a zero/over-large
        // frame count, a zero extent, a stride too small for one scanline.
        let mut zero_frames = base.frame();
        zero_frames[24..28].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(
            WindowRequest::from_bytes(&zero_frames),
            Err(Errno::LengthOutOfRange)
        );
        let mut zero_w = base.frame();
        zero_w[28..32].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(
            WindowRequest::from_bytes(&zero_w),
            Err(Errno::LengthOutOfRange)
        );
        let mut short_stride = base.frame();
        short_stride[36..40].copy_from_slice(&639u32.to_le_bytes());
        assert_eq!(
            WindowRequest::from_bytes(&short_stride),
            Err(Errno::LengthOutOfRange)
        );
        // A zero parent window id is refused: a popup must name a real
        // window it is anchored above.
        let mut zero_parent = base.frame();
        zero_parent[super::TRANSIENT_PARENT_OFFSET..super::TRANSIENT_PARENT_OFFSET + 8]
            .copy_from_slice(&0u64.to_le_bytes());
        assert_eq!(
            WindowRequest::from_bytes(&zero_parent),
            Err(Errno::OutOfRange)
        );
        assert_eq!(base.frame().len(), CREATE_POPUP_WIRE_LEN);
        assert_eq!(
            WindowRequest::from_bytes(&base.frame().over_long(1)),
            Err(Errno::BadMagic)
        );
    }

    #[test]
    fn create_popup_carries_signed_offsets_including_negatives() {
        let request = sample_create_popup();
        let bytes = request.frame();
        // The offsets sit just past the parent id and round-trip signed.
        assert_eq!(
            i32::from_le_bytes([
                bytes[super::TRANSIENT_OFFSET_X],
                bytes[super::TRANSIENT_OFFSET_X + 1],
                bytes[super::TRANSIENT_OFFSET_X + 2],
                bytes[super::TRANSIENT_OFFSET_X + 3],
            ]),
            -12
        );
        assert_eq!(WindowRequest::from_bytes(&bytes), Ok(request));
    }

    #[test]
    fn a_dialog_round_trips_either_modality() {
        for modality in [
            super::DialogModality::Modeless,
            super::DialogModality::OwnerModal,
        ] {
            let request = sample_create_dialog(modality);
            let frame = request.frame();
            assert_eq!(frame.len(), super::CREATE_DIALOG_WIRE_LEN);
            assert_eq!(WindowRequest::from_bytes(&frame), Ok(request));
        }
    }

    #[test]
    fn a_dialog_refuses_a_reserved_endpoint_no_owner_a_bad_modality_or_title() {
        let base = sample_create_dialog(super::DialogModality::OwnerModal);
        let refused = |edit: &dyn Fn(&mut [u8])| {
            let mut frame = base.frame();
            edit(&mut frame);
            WindowRequest::from_bytes(&frame)
        };
        assert_eq!(
            refused(&|frame| frame[16..24].copy_from_slice(&SEATMGR_ENDPOINT.to_le_bytes())),
            Err(Errno::OutOfRange),
            "a reserved endpoint"
        );
        assert_eq!(
            refused(&|frame| frame[28..32].copy_from_slice(&0u32.to_le_bytes())),
            Err(Errno::LengthOutOfRange),
            "a zero extent"
        );
        let owner = super::DIALOG_OWNER_OFFSET;
        assert_eq!(
            refused(&|frame| frame[owner..owner + 8].copy_from_slice(&0u64.to_le_bytes())),
            Err(Errno::OutOfRange),
            "no owner"
        );
        assert_eq!(
            refused(&|frame| frame[super::DIALOG_MODALITY_OFFSET] = 2),
            Err(Errno::OutOfRange),
            "a modality outside the set"
        );
        let title = super::DIALOG_TITLE_LEN_OFFSET;
        assert_eq!(
            refused(&|frame| frame[title] = u8::try_from(WINDOW_TITLE_MAX + 1).expect("a byte")),
            Err(Errno::LengthOutOfRange),
            "an over-long title"
        );
    }

    #[test]
    fn an_attached_window_says_whether_it_is_framed_and_refuses_what_a_transient_refuses() {
        for framed in [false, true] {
            let request = sample_create_attached(framed);
            let frame = request.frame();
            assert_eq!(frame.len(), super::CREATE_ATTACHED_WIRE_LEN);
            assert_eq!(frame[super::ATTACHED_FRAMED_OFFSET], u8::from(framed));
            assert_eq!(WindowRequest::from_bytes(&frame), Ok(request));
        }
        let base = sample_create_attached(true);
        let refused = |edit: &dyn Fn(&mut [u8])| {
            let mut frame = base.frame();
            edit(&mut frame);
            WindowRequest::from_bytes(&frame)
        };
        assert_eq!(
            refused(&|frame| frame[super::ATTACHED_FRAMED_OFFSET] = 2),
            Err(Errno::OutOfRange),
            "a framing that is neither"
        );
        assert_eq!(
            refused(&|frame| frame[16..24].copy_from_slice(&SEATMGR_ENDPOINT.to_le_bytes())),
            Err(Errno::OutOfRange),
            "a reserved endpoint"
        );
        assert_eq!(
            refused(&|frame| frame[28..32].copy_from_slice(&0u32.to_le_bytes())),
            Err(Errno::LengthOutOfRange),
            "a zero extent"
        );
        assert_eq!(
            WindowRequest::from_bytes(&base.frame().over_long(1)),
            Err(Errno::BadMagic)
        );
    }

    #[test]
    fn a_window_on_the_desktop_is_named_by_no_parent_and_is_never_framed() {
        let bare = attached_on(AttachedOn::Desktop, false);
        let frame = bare.frame();
        let parent = super::TRANSIENT_PARENT_OFFSET;
        assert_eq!(frame[parent..parent + 8], [0; 8], "no window is named zero");
        assert_eq!(WindowRequest::from_bytes(&frame), Ok(bare));
        let mut out = [0u8; WindowRequest::MAX_WIRE_LEN];
        for refused in [
            attached_on(AttachedOn::Desktop, true),
            attached_on(AttachedOn::Window(0), false),
        ] {
            assert_eq!(refused.encode(&mut out), Err(Errno::OutOfRange), "not sent");
        }
        let mut framed = frame;
        framed[super::ATTACHED_FRAMED_OFFSET] = 1;
        assert_eq!(
            WindowRequest::from_bytes(&framed),
            Err(Errno::OutOfRange),
            "nor taken"
        );
    }

    #[test]
    fn a_window_is_placed_and_an_attached_one_by_the_layout_a_move_is_sent_in() {
        let moved = WindowRequest::MoveWindow {
            window_id: 5,
            dx: -3,
            dy: 4,
        }
        .frame();
        for place in [
            WindowRequest::PlaceWindow {
                window_id: 5,
                x: -3,
                y: 4,
            },
            WindowRequest::PlaceAttached {
                window_id: 5,
                offset_x: -3,
                offset_y: 4,
            },
        ] {
            let mut frame = place.frame();
            assert_eq!(frame.len(), moved.len());
            assert_eq!(frame[8..], moved[8..], "one operand layout for them all");
            frame[8..16].copy_from_slice(&0u64.to_le_bytes());
            assert_eq!(WindowRequest::from_bytes(&frame), Err(Errno::OutOfRange));
        }
    }

    #[test]
    fn an_attached_window_stands_no_further_from_its_parent_than_the_bound() {
        use super::{ATTACHED_OFFSET_MOST as MOST, TRANSIENT_OFFSET_X, WINDOW_PAIR_X};
        let place = |offset_x, offset_y| WindowRequest::PlaceAttached {
            window_id: 5,
            offset_x,
            offset_y,
        };
        let open = |x, y| {
            let mut request = sample_create_attached(true);
            if let WindowRequest::CreateAttached {
                ref mut offset_x,
                ref mut offset_y,
                ..
            } = request
            {
                (*offset_x, *offset_y) = (x, y);
            }
            request
        };
        for (x, y) in [(MOST, -MOST), (-MOST, MOST)] {
            for request in [place(x, y), open(x, y)] {
                assert_eq!(WindowRequest::from_bytes(&request.frame()), Ok(request));
            }
        }
        for (x, y) in [(MOST + 1, 0), (0, -MOST - 1), (i32::MIN, 0), (0, i32::MAX)] {
            let mut out = [0u8; WindowRequest::MAX_WIRE_LEN];
            for (request, at) in [
                (place(x, y), WINDOW_PAIR_X),
                (open(x, y), TRANSIENT_OFFSET_X),
            ] {
                assert_eq!(request.encode(&mut out), Err(Errno::OutOfRange), "not sent");
                let mut frame = match request {
                    WindowRequest::PlaceAttached { .. } => place(0, 0),
                    _ => open(0, 0),
                }
                .frame();
                frame[at..at + 4].copy_from_slice(&x.to_le_bytes());
                frame[at + 4..at + 8].copy_from_slice(&y.to_le_bytes());
                assert_eq!(
                    WindowRequest::from_bytes(&frame),
                    Err(Errno::OutOfRange),
                    "nor taken: {x}, {y}"
                );
            }
        }
    }

    #[test]
    fn a_tool_window_round_trips_with_and_without_a_carry_fixed_or_resizable() {
        for carry in [None, Some(0), Some(179)] {
            for sizing in [WindowSizing::Fixed, TOOL_RANGE] {
                let request = sample_create_tool(carry, sizing);
                let frame = request.frame();
                assert_eq!(frame.len(), super::CREATE_TOOL_WIRE_LEN);
                assert_eq!(WindowRequest::from_bytes(&frame), Ok(request));
            }
        }
    }

    #[test]
    fn a_tool_window_states_its_sizing_on_the_terms_a_window_does() {
        let at = super::TOOL_SIZING_OFFSET;
        let resizable = sample_create_tool(None, TOOL_RANGE).frame();
        assert_eq!(
            resizable[at..at + super::SIZING_WIRE_LEN],
            sample_create_ranged(60, 80, 400, 600).frame()[CREATE_SIZING_OFFSET..CREATE_WIRE_LEN],
            "one sizing block for every request that carries one"
        );
        let edited = |mut frame: Frame, offset: usize, value: &[u8]| {
            frame[offset..offset + value.len()].copy_from_slice(value);
            WindowRequest::from_bytes(&frame)
        };
        let fixed = sample_create_tool(None, WindowSizing::Fixed).frame();
        assert_eq!(
            edited(fixed, at, &[2]),
            Err(Errno::OutOfRange),
            "a dirty flag"
        );
        assert_eq!(
            edited(fixed, at + SIZING_MAX_WIDTH, &900u32.to_le_bytes()),
            Err(Errno::LengthOutOfRange),
            "a range on a tool window that is never resized"
        );
        assert_eq!(
            edited(resizable, at + SIZING_MAX_WIDTH, &59u32.to_le_bytes()),
            Err(Errno::OutOfRange),
            "a ceiling under its floor"
        );
        let crossed = sample_create_tool(
            None,
            WindowSizing::Resizable {
                min_width_px: 60,
                min_height_px: 80,
                max_width_px: 59,
                max_height_px: 600,
            },
        );
        let mut out = [0u8; WindowRequest::MAX_WIRE_LEN];
        assert_eq!(crossed.encode(&mut out), Err(Errno::OutOfRange), "nor sent");
    }

    #[test]
    fn a_tool_window_refuses_what_a_transient_refuses_and_a_bad_carry_or_title() {
        let base = sample_create_tool(Some(12), WindowSizing::Fixed);
        let refused = |edit: &dyn Fn(&mut [u8])| {
            let mut frame = base.frame();
            edit(&mut frame);
            WindowRequest::from_bytes(&frame)
        };
        assert_eq!(
            refused(&|frame| frame[16..24].copy_from_slice(&SEATMGR_ENDPOINT.to_le_bytes())),
            Err(Errno::OutOfRange),
            "a reserved endpoint"
        );
        assert_eq!(
            refused(&|frame| frame[28..32].copy_from_slice(&0u32.to_le_bytes())),
            Err(Errno::LengthOutOfRange),
            "a zero extent"
        );
        let parent = super::TRANSIENT_PARENT_OFFSET;
        assert_eq!(
            refused(&|frame| frame[parent..parent + 8].copy_from_slice(&0u64.to_le_bytes())),
            Err(Errno::OutOfRange),
            "no parent"
        );
        let flag = super::TOOL_CARRY_FLAG_OFFSET;
        let place = super::TOOL_CARRY_OFFSET;
        assert_eq!(refused(&|frame| frame[flag] = 2), Err(Errno::OutOfRange));
        assert_eq!(
            refused(&|frame| frame[flag] = 0),
            Err(Errno::BadMagic),
            "a place with no carry"
        );
        assert_eq!(
            refused(&|frame| frame[place..place + 4].copy_from_slice(&180u32.to_le_bytes())),
            Err(Errno::OutOfRange),
            "a place off the band"
        );
        let title = super::TOOL_TITLE_LEN_OFFSET;
        assert_eq!(
            refused(&|frame| frame[title] = u8::try_from(WINDOW_TITLE_MAX + 1).expect("a byte")),
            Err(Errno::LengthOutOfRange),
            "a title past its field"
        );
        assert_eq!(
            refused(&|frame| frame[title + 1] = 0x1b),
            Err(Errno::OutOfRange),
            "a control character"
        );
        assert_eq!(
            refused(&|frame| frame[title + 1 + 6] = b'x'),
            Err(Errno::BadMagic),
            "text past the title's length"
        );
        assert_eq!(
            WindowRequest::from_bytes(&base.frame().over_long(1)),
            Err(Errno::BadMagic)
        );
        assert_eq!(
            WindowRequest::from_bytes(&base.frame()[..super::CREATE_TOOL_WIRE_LEN - 1]),
            Err(Errno::BufferTooSmall)
        );
    }

    #[test]
    fn a_tool_move_round_trips_over_its_parent_and_elsewhere() {
        for over in [
            super::ToolOver::Parent { x: 0, y: 0 },
            super::ToolOver::Parent {
                x: 1279,
                y: u32::MAX,
            },
            super::ToolOver::Elsewhere,
        ] {
            for ended in [false, true] {
                let event = WindowEvent::ToolMoved {
                    window_id: 6,
                    over,
                    ended,
                };
                assert_eq!(WindowEvent::from_bytes(&event.to_le_bytes()), Ok(event));
                assert_eq!(event.window_id(), Some(6));
            }
        }
    }

    #[test]
    fn a_tool_move_has_one_encoding() {
        let event = WindowEvent::ToolMoved {
            window_id: 6,
            over: super::ToolOver::Elsewhere,
            ended: true,
        };
        let refused = |edit: &dyn Fn(&mut [u8; WindowEvent::WIRE_LEN])| {
            let mut frame = event.to_le_bytes();
            edit(&mut frame);
            WindowEvent::from_bytes(&frame)
        };
        let kind = super::TOOL_EVENT_KIND_OFFSET;
        let point = super::TOOL_EVENT_POINT_OFFSET;
        assert_eq!(refused(&|frame| frame[kind] = 2), Err(Errno::OutOfRange));
        assert_eq!(
            refused(&|frame| frame[point] = 1),
            Err(Errno::BadMagic),
            "a point while elsewhere"
        );
        assert_eq!(
            refused(&|frame| frame[super::TOOL_EVENT_ENDED_OFFSET] = 2),
            Err(Errno::OutOfRange)
        );
        assert_eq!(
            refused(&|frame| frame[18] = 1),
            Err(Errno::BadMagic),
            "padding"
        );
        assert_eq!(
            refused(&|frame| frame[39] = 1),
            Err(Errno::BadMagic),
            "the tail"
        );
        assert_eq!(
            refused(&|frame| frame[8..16].copy_from_slice(&0u64.to_le_bytes())),
            Err(Errno::OutOfRange),
            "no window"
        );
    }

    /// The desktop the query tests round-trip.
    fn sample_desktop() -> DesktopInfo {
        match DesktopInfo::new(1024, 768, 100, Appearance::Dark) {
            Ok(info) => info,
            Err(_) => unreachable!("a 1024x768 screen at 100% is in range"),
        }
    }

    #[test]
    fn the_desktop_query_round_trips_and_names_no_window() {
        let request = WindowRequest::Connect;
        assert_eq!(WindowRequest::from_bytes(&request.frame()), Ok(request));
        // The one request with no operands at all: its frame is the header,
        // so a smuggled window id or payload cannot ride along unread.
        assert_eq!(request.wire_len(), REQUEST_HEADER_LEN);
    }

    fn sample_ids() -> super::ObjectIds {
        super::ObjectIds::new(core::num::NonZeroU32::new(4).expect("non-zero"), 7).expect("a range")
    }

    #[test]
    fn the_connect_reply_round_trips_and_fails_closed() {
        let desktop = sample_desktop();
        let connected = super::Connected {
            desktop,
            server: server(),
            ids: sample_ids(),
        };
        assert_eq!(
            decode_connect_reply(&encode_connect_reply(Ok((desktop, sample_ids())), server())),
            Ok(connected)
        );
        assert_eq!(
            decode_connect_reply(&encode_connect_reply(
                Err(Errno::PermissionDenied),
                server()
            )),
            Err(Errno::PermissionDenied)
        );
        let good = encode_connect_reply(Ok((desktop, sample_ids())), server());
        assert_eq!(
            decode_connect_reply(&good[..WINDOW_CONNECT_REPLY_LEN - 1]),
            Err(Errno::BufferTooSmall)
        );
        // A refusal reply carries no record, and a success reply whose
        // record is blank is not a desktop: neither can be read as one.
        assert!(decode_connect_reply(&[0u8; WINDOW_CONNECT_REPLY_LEN]).is_err());
        // The record's own reserved bytes still fail closed: its second
        // reserved byte sits at offset 15 of the record, after the status.
        let mut dirty = good;
        dirty[4 + 15] = 1;
        assert_eq!(decode_connect_reply(&dirty), Err(Errno::BadMagic));
        assert_eq!(
            decode_connect_reply(&encode_connect_reply(
                Ok((desktop, sample_ids())),
                ProcId::KERNEL
            )),
            Err(Errno::OutOfRange),
            "an event stream it cannot authenticate is never accepted"
        );
        let prefix_at = WINDOW_CONNECT_REPLY_LEN - 8;
        let mut session_prefix = good;
        session_prefix[prefix_at..prefix_at + 4].fill(0);
        assert_eq!(
            decode_connect_reply(&session_prefix),
            Err(Errno::OutOfRange),
            "prefix zero is the session's own"
        );
        let mut zero_serial = good;
        zero_serial[prefix_at + 4..].fill(0);
        assert_eq!(decode_connect_reply(&zero_serial), Err(Errno::OutOfRange));
        let mut spent = sample_ids();
        spent
            .admit(super::object_id(4, u32::MAX))
            .expect("the last serial");
        assert_eq!(
            decode_connect_reply(&encode_connect_reply(Ok((desktop, spent)), server())),
            Err(Errno::NoSpace),
            "a spent range is answered as one"
        );
    }

    /// A range mints its ids in order, and admits only what it could have
    /// minted and has not: its own prefix, at or past its next serial.
    #[test]
    fn an_id_range_mints_in_order_and_admits_each_id_once() {
        let mut minted = sample_ids();
        assert_eq!(minted.mint(), Some(super::object_id(4, 7)));
        assert_eq!(minted.mint(), Some(super::object_id(4, 8)));
        let mut session = sample_ids();
        assert_eq!(session.admit(super::object_id(4, 7)), Ok(()));
        assert_eq!(
            session.admit(super::object_id(4, 7)),
            Err(Errno::OutOfRange),
            "never named twice"
        );
        assert_eq!(
            session.admit(super::object_id(4, 9)),
            Ok(()),
            "a gap is no harm"
        );
        assert_eq!(
            session.admit(super::object_id(4, 8)),
            Err(Errno::OutOfRange),
            "nor named once passed"
        );
        assert_eq!(
            session.admit(super::object_id(5, 10)),
            Err(Errno::OutOfRange),
            "another process's prefix"
        );
        assert_eq!(
            session.admit(super::object_id(4, 0)),
            Err(Errno::OutOfRange)
        );
        assert_eq!(session.admit(super::object_id(4, u32::MAX)), Ok(()));
        assert_eq!(session.next(), None, "the range is spent");
        assert_eq!(session.mint(), None);
        assert_eq!(
            super::ObjectIds::new(core::num::NonZeroU32::new(4).expect("non-zero"), 0),
            None
        );
    }

    /// Every create and open names what it creates, and the zero id names
    /// nothing, so a frame carrying it is refused before the session sees it.
    #[test]
    fn a_create_or_open_naming_the_zero_id_is_refused() {
        let surfaces: [fn() -> WindowRequest; 5] = [
            sample_create,
            sample_create_popup,
            || sample_create_tool(None, WindowSizing::Fixed),
            || sample_create_dialog(super::DialogModality::OwnerModal),
            || layer_open(64, 64),
        ];
        for make in surfaces {
            let request = make();
            let mut frame = request.frame();
            assert_eq!(WindowRequest::from_bytes(&frame), Ok(request));
            frame[super::SURFACE_ID_OFFSET..super::SURFACE_ID_OFFSET + 8].fill(0);
            assert_eq!(
                WindowRequest::from_bytes(&frame),
                Err(Errno::OutOfRange),
                "{request:?}"
            );
        }
        let mut menu = opening(&sample_menu()).frame();
        menu[super::OPEN_MENU_ID_OFFSET..super::OPEN_MENU_ID_OFFSET + 8].fill(0);
        assert_eq!(WindowRequest::from_bytes(&menu), Err(Errno::OutOfRange));
    }

    #[test]
    fn create_refuses_a_malformed_title() {
        // An over-long claimed length.
        let mut long = sample_create().frame();
        long[CREATE_TITLE_LEN_OFFSET] =
            u8::try_from(WINDOW_TITLE_MAX + 1).expect("a small test constant");
        assert_eq!(
            WindowRequest::from_bytes(&long),
            Err(Errno::LengthOutOfRange)
        );
        // Bytes past the claimed length must be zero.
        let mut dirty = sample_create().frame();
        dirty[CREATE_TITLE_TEXT_OFFSET + 10] = b'x';
        assert_eq!(WindowRequest::from_bytes(&dirty), Err(Errno::BadMagic));
        // Invalid UTF-8 inside the claimed length.
        let mut bad_utf8 = sample_create().frame();
        bad_utf8[CREATE_TITLE_TEXT_OFFSET] = 0xFF;
        assert_eq!(WindowRequest::from_bytes(&bad_utf8), Err(Errno::OutOfRange));
        // A control character inside the claimed length.
        let mut control = sample_create().frame();
        control[CREATE_TITLE_TEXT_OFFSET] = 0x1B;
        assert_eq!(WindowRequest::from_bytes(&control), Err(Errno::OutOfRange));
    }

    #[test]
    fn present_refuses_an_empty_damage_rectangle_a_zero_id_and_a_zero_serial() {
        let mut zero_width = sample_present().frame();
        zero_width[40..44].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(
            WindowRequest::from_bytes(&zero_width),
            Err(Errno::LengthOutOfRange)
        );
        let mut zero_height = sample_present().frame();
        zero_height[44..48].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(
            WindowRequest::from_bytes(&zero_height),
            Err(Errno::LengthOutOfRange)
        );
        let mut zero_id = sample_present().frame();
        zero_id[8..16].copy_from_slice(&0u64.to_le_bytes());
        assert_eq!(WindowRequest::from_bytes(&zero_id), Err(Errno::OutOfRange));
        let mut zero_serial = sample_present().frame();
        zero_serial[24..32].copy_from_slice(&0u64.to_le_bytes());
        assert_eq!(
            WindowRequest::from_bytes(&zero_serial),
            Err(Errno::OutOfRange),
            "no present is numbered nought"
        );
        let mut zero_close = WindowRequest::Close { window_id: 9 }.frame();
        zero_close[8..16].copy_from_slice(&0u64.to_le_bytes());
        assert_eq!(
            WindowRequest::from_bytes(&zero_close),
            Err(Errno::OutOfRange)
        );
    }

    /// A present names one to eight rectangles and is exactly as long as the
    /// count it states: no count, too many, or a frame cut short or padded
    /// out is refused rather than read.
    #[test]
    fn present_refuses_a_count_its_frame_does_not_carry() {
        let frame = sample_present().frame();
        for (count, refusal) in [
            (0u32, Errno::LengthOutOfRange),
            (2, Errno::BufferTooSmall),
            (9, Errno::LengthOutOfRange),
            (u32::MAX, Errno::LengthOutOfRange),
        ] {
            let mut lying = frame;
            lying[20..24].copy_from_slice(&count.to_le_bytes());
            assert_eq!(WindowRequest::from_bytes(&lying), Err(refusal), "{count}");
        }
        assert!(WindowRequest::from_bytes(&frame.over_long(0)).is_err());
        let widest = widest_present();
        assert_eq!(WindowRequest::from_bytes(&widest.frame()), Ok(widest));
    }

    /// The serving session identity the reply tests stamp.
    fn server() -> ProcId {
        ProcId::from_raw([0x5A; 16])
    }

    fn sample_key() -> KeyInput {
        KeyInput::Pressed {
            key: Some(KeyValue::Char('q')),
            modifiers: Modifiers {
                ctrl: true,
                ..Modifiers::default()
            },
            physical: PhysicalKey::from_usage(0x14).expect("a key"),
        }
    }

    #[test]
    fn a_scroll_bars_declaration_carries_only_what_it_declares() {
        let bars = WindowRequest::SetScrollBars {
            window_id: 3,
            bars: ScrollBars {
                place: ScrollBarPlace::Beside,
                vertical: Some(ScrollSpan {
                    content: 900,
                    offset: 100,
                    line: 16,
                }),
                horizontal: None,
                repeats: true,
            },
        };
        let refused = |edit: &dyn Fn(&mut [u8]), why: &str| {
            let mut frame = bars.frame();
            edit(&mut frame);
            assert_eq!(
                WindowRequest::from_bytes(&frame),
                Err(Errno::OutOfRange),
                "{why}"
            );
        };
        refused(&|frame| frame[16] = 2, "a place outside the two");
        refused(&|frame| frame[17] = 8, "an axis outside the two");
        refused(&|frame| frame[18] = 1, "a reserved byte");
        refused(
            &|frame| frame[44] = 1,
            "an axis it does not declare carrying something",
        );
        refused(
            &|frame| frame[40..44].copy_from_slice(&0u32.to_le_bytes()),
            "a line of nothing",
        );
        refused(
            &|frame| frame[32..40].copy_from_slice(&901u64.to_le_bytes()),
            "an offset past the content",
        );
        let mut frame = bars.frame();
        frame[32..40].copy_from_slice(&900u64.to_le_bytes());
        assert!(
            WindowRequest::from_bytes(&frame).is_ok(),
            "an offset at the content's end"
        );
        let unsent = |span: ScrollSpan| {
            let mut out = [0u8; WindowRequest::MAX_WIRE_LEN];
            WindowRequest::SetScrollBars {
                window_id: 3,
                bars: ScrollBars {
                    place: ScrollBarPlace::Over,
                    vertical: None,
                    horizontal: Some(span),
                    repeats: false,
                },
            }
            .encode(&mut out)
        };
        for (span, why) in [
            (
                ScrollSpan {
                    content: 900,
                    offset: 0,
                    line: 0,
                },
                "a line of nothing",
            ),
            (
                ScrollSpan {
                    content: 900,
                    offset: 901,
                    line: 16,
                },
                "an offset past the content",
            ),
        ] {
            assert_eq!(unsent(span), Err(Errno::OutOfRange), "{why} is not sent");
        }
    }

    #[test]
    fn a_furniture_declaration_names_three_things_and_nothing_else() {
        let mut frame = WindowRequest::SetFurniture {
            window_id: 3,
            furniture: WindowFurniture::ALL,
        }
        .frame();
        frame[16] = 8;
        assert_eq!(WindowRequest::from_bytes(&frame), Err(Errno::OutOfRange));
    }

    #[test]
    fn a_scroll_request_carries_an_offset_only_when_it_is_to_one() {
        for request in [
            ScrollRequest::Line { forward: false },
            ScrollRequest::Line { forward: true },
            ScrollRequest::Page { forward: false },
            ScrollRequest::Page { forward: true },
            ScrollRequest::To(0),
            ScrollRequest::To(u64::MAX),
        ] {
            for axis in [ScrollAxis::Vertical, ScrollAxis::Horizontal] {
                let event = WindowEvent::ScrollRequested {
                    window_id: 4,
                    axis,
                    request,
                };
                assert_eq!(WindowEvent::from_bytes(&event.to_le_bytes()), Ok(event));
            }
        }
        let line = WindowEvent::ScrollRequested {
            window_id: 4,
            axis: ScrollAxis::Vertical,
            request: ScrollRequest::Line { forward: true },
        }
        .to_le_bytes();
        for (at, byte, why) in [
            (16, 2, "an axis outside the two"),
            (17, 5, "a request outside the five"),
            (24, 1, "a line carrying an offset"),
            (20, 1, "a reserved byte"),
        ] {
            let mut bytes = line;
            bytes[at] = byte;
            assert!(WindowEvent::from_bytes(&bytes).is_err(), "{why}");
        }
    }

    #[test]
    fn a_move_and_a_restack_round_trip() {
        for event in [
            WindowEvent::Moved {
                window_id: 4,
                dx: i32::MIN,
                dy: 7,
                held: false,
            },
            WindowEvent::Moved {
                window_id: 4,
                dx: 0,
                dy: 0,
                held: true,
            },
            WindowEvent::Restacked {
                window_id: 4,
                depth: 0,
                moved: true,
            },
            WindowEvent::Restacked {
                window_id: 4,
                depth: u32::MAX,
                moved: false,
            },
        ] {
            let bytes = event.to_le_bytes();
            assert_eq!(WindowEvent::from_bytes(&bytes), Ok(event));
            assert_eq!(event.window_id(), Some(4));
        }
    }

    #[test]
    fn events_round_trip() {
        for event in [
            WindowEvent::PointerMotion {
                window_id: 4,
                dx: 3,
                dy: -2,
                modifiers: Modifiers::default(),
                at_ns: 17,
            },
            WindowEvent::PointerLock {
                window_id: 4,
                locked: true,
            },
            WindowEvent::Shown {
                window_id: 4,
                shown: false,
            },
            WindowEvent::Focus {
                window_id: 4,
                focused: true,
            },
            WindowEvent::Focus {
                window_id: 4,
                focused: false,
            },
            WindowEvent::Key {
                window_id: 4,
                key: sample_key(),
            },
            WindowEvent::CloseRequested { window_id: 4 },
            WindowEvent::AlternateCloseRequested { window_id: 4 },
            WindowEvent::FilePicked {
                window_id: 4,
                handle: 7,
                writable: false,
            },
            WindowEvent::FilePicked {
                window_id: 4,
                handle: 7,
                writable: true,
            },
            WindowEvent::SubtreePicked {
                window_id: 4,
                handle: 7,
                writable: false,
            },
            WindowEvent::SubtreePicked {
                window_id: 4,
                handle: u64::MAX,
                writable: true,
            },
            WindowEvent::PickCancelled { window_id: 4 },
            WindowEvent::PathPicked { window_id: 4 },
            WindowEvent::DragEnded {
                window_id: 4,
                site: DropSite::Application,
            },
            WindowEvent::DragEnded {
                window_id: 4,
                site: DropSite::Nothing,
            },
            WindowEvent::Minimized { window_id: 4 },
            WindowEvent::Resized {
                window_id: 4,
                width_px: 800,
                height_px: 600,
                state: WindowSizeState::Restored,
            },
            WindowEvent::Scrolled {
                window_id: 4,
                x: 0,
                y: 0,
                dx: 0,
                dy: 3,
                modifiers: Modifiers::default(),
            },
            WindowEvent::Scrolled {
                window_id: 4,
                x: 640,
                y: 17,
                dx: -2,
                dy: -5,
                modifiers: Modifiers {
                    ctrl: true,
                    shift: true,
                    ..Modifiers::default()
                },
            },
            WindowEvent::RedrawRequested { window_id: 4 },
            WindowEvent::ContentReleased { window_id: 4 },
        ] {
            let bytes = event.to_le_bytes();
            assert_eq!(WindowEvent::from_bytes(&bytes), Ok(event));
            assert_eq!(event.window_id(), Some(4));
        }
    }

    #[test]
    fn pointer_events_round_trip() {
        for event in [
            WindowEvent::Pointer {
                window_id: 4,
                x: 17,
                y: 23,
                action: PointerAction::Moved,
                modifiers: Modifiers::default(),
                at_ns: 1,
            },
            WindowEvent::Pointer {
                window_id: 4,
                x: 0,
                y: 0,
                action: PointerAction::Pressed(PointerButtonCode::Primary),
                modifiers: Modifiers {
                    shift: true,
                    ..Modifiers::default()
                },
                at_ns: u64::MAX,
            },
            WindowEvent::Pointer {
                window_id: 4,
                x: 1,
                y: 2,
                action: PointerAction::Released(PointerButtonCode::Middle),
                modifiers: Modifiers {
                    ctrl: true,
                    alt: true,
                    meta: true,
                    ..Modifiers::default()
                },
                at_ns: 0x0102_0304_0506_0708,
            },
            WindowEvent::Pointer {
                window_id: 4,
                x: 9,
                y: 11,
                action: PointerAction::Cancelled,
                modifiers: Modifiers::default(),
                at_ns: 0,
            },
        ] {
            let bytes = event.to_le_bytes();
            assert_eq!(WindowEvent::from_bytes(&bytes), Ok(event));
            assert_eq!(event.window_id(), Some(4));
        }
    }

    /// The two release-related events are distinct on the wire, because they
    /// ask for opposite things: one to draw, one to let go.
    #[test]
    fn a_release_is_not_a_redraw_request() {
        let released = WindowEvent::ContentReleased { window_id: 9 };
        let redraw = WindowEvent::RedrawRequested { window_id: 9 };
        assert_ne!(released.to_le_bytes(), redraw.to_le_bytes());
        assert_eq!(
            WindowEvent::from_bytes(&released.to_le_bytes()),
            Ok(released)
        );
    }

    #[test]
    fn icon_bar_events_round_trip_and_address_no_window() {
        for event in [
            WindowEvent::AppBarDefault,
            WindowEvent::AppBarMenu {
                item: AppMenuItemId::new(1).expect("a valid id"),
                revision: 0,
            },
            WindowEvent::AppBarMenu {
                item: AppMenuItemId::new(u16::MAX).expect("a valid id"),
                revision: u32::MAX,
            },
            WindowEvent::AppBarEntered {
                item: AppMenuItemId::new(7).expect("a valid id"),
                revision: 9,
            },
        ] {
            let bytes = event.to_le_bytes();
            assert_eq!(WindowEvent::from_bytes(&bytes), Ok(event));
            // The application is the subject, so there is no window to name
            // — and the wire field stays zero to say exactly that.
            assert_eq!(event.window_id(), None);
            assert_eq!(&bytes[8..16], &[0u8; 8]);
        }
    }

    #[test]
    fn an_open_requested_wake_names_the_application_not_a_window() {
        let event = WindowEvent::OpenRequested;
        let bytes = event.to_le_bytes();
        assert_eq!(WindowEvent::from_bytes(&bytes), Ok(event));
        assert_eq!(
            event.window_id(),
            None,
            "application-scoped, so it reaches an instance with no window open"
        );
        // The window field says so too, and a non-zero one is a second,
        // contradictory addressing of an event that names no window.
        assert_eq!(&bytes[8..16], &[0u8; 8]);
        let mut addressed = bytes;
        addressed[8] = 1;
        assert_eq!(
            WindowEvent::from_bytes(&addressed),
            Err(Errno::OutOfRange),
            "an application-scoped wake may not name a window"
        );
        // It carries only the wake: the reserved tail must stay zero, so a
        // path smuggled into it is refused rather than read.
        assert_eq!(&bytes[16..], &[0u8; WindowEvent::WIRE_LEN - 16]);
        let mut smuggled = bytes;
        smuggled[16] = 1;
        assert_eq!(
            WindowEvent::from_bytes(&smuggled),
            Err(Errno::BadMagic),
            "the wake has no payload; a byte in its block is a malformed frame"
        );
    }

    #[test]
    fn taking_an_open_target_names_nothing_at_all() {
        let request = WindowRequest::TakeOpenTarget;
        assert_eq!(request.wire_len(), TAKE_OPEN_TARGET_WIRE_LEN);
        let frame = request.frame();
        assert_eq!(WindowRequest::from_bytes(&frame), Ok(request));

        // The queue is the calling application's, whose identity the kernel
        // attests, so a frame carrying an operand is a smuggled field.
        let mut smuggled = [0u8; TAKE_OPEN_TARGET_WIRE_LEN + 8];
        smuggled[..TAKE_OPEN_TARGET_WIRE_LEN].copy_from_slice(&frame);
        assert_eq!(WindowRequest::from_bytes(&smuggled), Err(Errno::BadMagic));
    }

    #[test]
    fn saying_open_targets_are_taken_names_nothing_at_all() {
        let request = WindowRequest::OpenTargetsTaken;
        assert_eq!(request.wire_len(), super::OPEN_TARGETS_TAKEN_WIRE_LEN);
        let frame = request.frame();
        assert_eq!(WindowRequest::from_bytes(&frame), Ok(request));
        let pull = WindowRequest::TakeOpenTarget.frame();
        assert_ne!(
            &frame[..],
            &pull[..],
            "an operation of its own, never a pull"
        );

        let mut smuggled = [0u8; super::OPEN_TARGETS_TAKEN_WIRE_LEN + 8];
        smuggled[..super::OPEN_TARGETS_TAKEN_WIRE_LEN].copy_from_slice(&frame);
        assert_eq!(WindowRequest::from_bytes(&smuggled), Err(Errno::BadMagic));
    }

    #[test]
    fn a_hand_over_carries_a_bundle_path_and_an_optional_document() {
        let bare = WindowRequest::HandOverLaunch {
            run_path: sample_run_path(),
            target: HandOverTarget::Bare,
        };
        assert_eq!(
            bare.wire_len(),
            hand_over_wire_len("/System/Applications/view.app/Run".len(), 0),
            "a hand-over costs the path it names"
        );
        let frame = bare.frame();
        assert_eq!(WindowRequest::from_bytes(&frame), Ok(bare));

        // A document is present exactly when a handle names one, so a name
        // with no grant is a frame that does not mean what it says — and a
        // zero-length name with a grant is the legitimate unnamed document.
        let named = WindowRequest::HandOverLaunch {
            run_path: sample_run_path(),
            target: HandOverTarget::Document(HandOverDocument {
                name: DocumentName::new("holiday.png").expect("a valid name"),
                grant: core::num::NonZeroU64::new(7).expect("a handle"),
                writable: false,
            }),
        };
        let mut claims = WindowRequest::HandOverLaunch {
            run_path: sample_run_path(),
            target: HandOverTarget::Bare,
        }
        .frame();
        claims[HAND_OVER_FLAGS_OFFSET] = HAND_OVER_WRITABLE;
        assert_eq!(
            WindowRequest::from_bytes(&claims),
            Err(Errno::OutOfRange),
            "writable with no document"
        );
        let mut unknown = named.frame();
        unknown[HAND_OVER_FLAGS_OFFSET] = 8;
        assert_eq!(
            WindowRequest::from_bytes(&unknown),
            Err(Errno::OutOfRange),
            "a flag no one defined"
        );
        let mut both = named.frame();
        both[HAND_OVER_FLAGS_OFFSET] = HAND_OVER_PANE;
        assert_eq!(
            WindowRequest::from_bytes(&both),
            Err(Errno::OutOfRange),
            "a pane beside a delegation names neither"
        );
        let pane = WindowRequest::HandOverLaunch {
            run_path: sample_run_path(),
            target: HandOverTarget::Pane(PaneName::new("files").expect("a pane")),
        };
        assert_eq!(
            pane.wire_len(),
            hand_over_wire_len("/System/Applications/view.app/Run".len(), "files".len())
        );
        assert_eq!(WindowRequest::from_bytes(&pane.frame()), Ok(pane));
        let mut opened_pane = pane.frame();
        opened_pane[HAND_OVER_FLAGS_OFFSET] = HAND_OVER_PANE | HAND_OVER_WRITABLE;
        assert_eq!(
            WindowRequest::from_bytes(&opened_pane),
            Err(Errno::OutOfRange),
            "a pane is not a file to open read-write"
        );
        let mut stripped = named.frame();
        put_u64(&mut stripped, HAND_OVER_GRANT_OFFSET, 0);
        assert_eq!(
            WindowRequest::from_bytes(&stripped),
            Err(Errno::OutOfRange),
            "a named document with no delegation names nothing"
        );

        // An empty path names no bundle, and a path or name longer than its
        // bound is refused rather than truncated.
        let mut empty = bare.frame();
        put_u16(&mut empty, HAND_OVER_PATH_LEN_OFFSET, 0);
        assert_eq!(
            WindowRequest::from_bytes(&empty[..hand_over_wire_len(0, 0)]),
            Err(Errno::LengthOutOfRange)
        );
        let mut over = [0u8; HAND_OVER_MAX_WIRE_LEN];
        let len = bare.encode(&mut over).expect("the max frame holds any");
        put_u16(
            &mut over,
            HAND_OVER_PATH_LEN_OFFSET,
            u16::try_from(HAND_OVER_RUN_PATH_MAX + 1).expect("in range"),
        );
        assert_eq!(
            WindowRequest::from_bytes(&over[..len]),
            Err(Errno::LengthOutOfRange)
        );
        let mut long_name = named.frame();
        put_u16(
            &mut long_name,
            HAND_OVER_NAME_LEN_OFFSET,
            u16::try_from(crate::FS_NAME_MAX + 1).expect("in range"),
        );
        assert_eq!(
            WindowRequest::from_bytes(&long_name),
            Err(Errno::LengthOutOfRange)
        );

        // The two fields are packed, so a frame that is not exactly as long
        // as its lengths say is truncation or a smuggled field.
        assert_eq!(
            WindowRequest::from_bytes(&named.frame()[..named.wire_len() - 1]),
            Err(Errno::BufferTooSmall)
        );
    }

    #[test]
    fn a_hand_over_carries_a_risc_os_application_or_a_document_for_a_registered_one() {
        let granted = |name: &str, grant: u64, writable: bool| HandOverDocument {
            name: DocumentName::new(name).expect("a valid name"),
            grant: core::num::NonZeroU64::new(grant).expect("a handle"),
            writable,
        };
        let application = WindowRequest::HandOverLaunch {
            run_path: sample_run_path(),
            target: HandOverTarget::Application(super::HandOverApplication {
                name: super::ApplicationName::new("!Edit").expect("a valid name"),
                grant: core::num::NonZeroU64::new(9).expect("a handle"),
                writable: true,
            }),
        };
        assert_eq!(
            WindowRequest::from_bytes(&application.frame()),
            Ok(application)
        );
        let registered = WindowRequest::HandOverLaunch {
            run_path: sample_run_path(),
            target: HandOverTarget::RegisteredDocument {
                document: granted("Letter,fff", 4, false),
                application: core::num::NonZeroU32::new(17).expect("a key"),
            },
        };
        assert_eq!(
            WindowRequest::from_bytes(&registered.frame()),
            Ok(registered)
        );

        let bare = || {
            WindowRequest::HandOverLaunch {
                run_path: sample_run_path(),
                target: HandOverTarget::Bare,
            }
            .frame()
        };
        let mut keyed_folder = application.frame();
        put_u32(&mut keyed_folder, HAND_OVER_KEY_OFFSET, 3);
        let mut keyed_bare = bare();
        put_u32(&mut keyed_bare, HAND_OVER_KEY_OFFSET, 3);
        let mut ungranted_folder = bare();
        ungranted_folder[HAND_OVER_FLAGS_OFFSET] = HAND_OVER_APPLICATION;
        let mut unnamed_folder = WindowRequest::HandOverLaunch {
            run_path: sample_run_path(),
            target: HandOverTarget::Document(granted("", 9, false)),
        }
        .frame();
        unnamed_folder[HAND_OVER_FLAGS_OFFSET] |= HAND_OVER_APPLICATION;
        for (frame, why) in [
            (keyed_folder, "a folder opens with no other application"),
            (keyed_bare, "a key with nothing to open"),
            (ungranted_folder, "a folder with no grant"),
            (unnamed_folder, "a folder is named by its name"),
        ] {
            assert_eq!(
                WindowRequest::from_bytes(&frame),
                Err(Errno::OutOfRange),
                "{why}"
            );
        }
    }

    #[test]
    fn the_registry_requests_refuse_a_filetype_past_risc_os_s_a_zero_key_or_unknown_choices() {
        let query = WindowRequest::QueryRiscOsApplications {
            filetype: crate::fs::Filetype::from_low_bits(0xAFF),
        };
        assert_eq!(WindowRequest::from_bytes(&query.frame()), Ok(query));
        let mut past = query.frame();
        put_u16(&mut past, REQUEST_HEADER_LEN, 0x1000);
        assert_eq!(WindowRequest::from_bytes(&past), Err(Errno::OutOfRange));

        let seen = WindowRequest::RiscOsApplicationSeen { location: 0 }.frame();
        assert_eq!(WindowRequest::from_bytes(&seen), Err(Errno::OutOfRange));

        let application = core::num::NonZeroU32::new(2).expect("a key");
        for change in [
            RiscOsChoicesChange::default(),
            RiscOsChoicesChange {
                profile: Some(RiscOsProfile::Declared),
                machine_mode: Some(RiscOsMachineMode::Off),
                colours: None,
            },
            RiscOsChoicesChange {
                profile: None,
                machine_mode: Some(RiscOsMachineMode::On(RiscOsMachine::Archimedes)),
                colours: None,
            },
            RiscOsChoicesChange {
                profile: Some(RiscOsProfile::Bits26),
                machine_mode: None,
                colours: None,
            },
        ] {
            let remember = WindowRequest::RememberRiscOsChoices {
                application,
                change,
            };
            assert_eq!(WindowRequest::from_bytes(&remember.frame()), Ok(remember));
        }
        let frame = WindowRequest::RememberRiscOsChoices {
            application,
            change: RiscOsChoicesChange::default(),
        }
        .frame();
        for (at, value, why) in [
            (REQUEST_HEADER_LEN, 0, "a zero key"),
            (REQUEST_HEADER_LEN + 4, 3, "an unknown profile"),
            (REQUEST_HEADER_LEN + 5, 4, "an unknown machine mode"),
            (REQUEST_HEADER_LEN + 6, 4, "unknown colours"),
            (
                REQUEST_HEADER_LEN + 5,
                0xFE,
                "a byte beside the one that keeps",
            ),
        ] {
            let mut forged = frame;
            if value == 0 {
                put_u32(&mut forged, at, 0);
            } else {
                forged[at] = value;
            }
            assert_eq!(
                WindowRequest::from_bytes(&forged),
                Err(Errno::OutOfRange),
                "{why}"
            );
        }
    }

    /// A choice is the user's own but for the defaults and what an
    /// application was found to need, which runs it in machine mode all the
    /// same.
    #[test]
    fn what_an_application_was_found_to_need_is_no_choice_of_the_user_s() {
        let archimedes = RiscOsMachine::Archimedes;
        for (machine_mode, machine, made) in [
            (RiscOsMachineMode::default(), None, false),
            (
                RiscOsMachineMode::Automatic(Some(archimedes)),
                Some(archimedes),
                false,
            ),
            (RiscOsMachineMode::On(archimedes), Some(archimedes), true),
            (RiscOsMachineMode::Off, None, true),
        ] {
            assert_eq!(machine_mode.machine(), machine, "{machine_mode:?}");
            for (profile, chosen) in [
                (RiscOsProfile::Declared, made),
                (RiscOsProfile::Bits26, true),
                (RiscOsProfile::Bits32, true),
            ] {
                let choices = RiscOsChoices {
                    profile,
                    machine_mode,
                    colours: RiscOsColours::Automatic,
                };
                assert_eq!(choices.made(), chosen, "{choices:?}");
            }
        }
        for colours in [
            RiscOsColours::Sixteen,
            RiscOsColours::TwoHundredAndFiftySix,
            RiscOsColours::Millions,
        ] {
            let choices = RiscOsChoices {
                colours,
                ..RiscOsChoices::default()
            };
            assert!(choices.made(), "{colours:?}");
            assert_eq!(RiscOsChoices::from_wire(choices.to_wire()), Ok(choices));
        }
    }

    #[test]
    fn a_choices_change_makes_only_the_choices_it_names() {
        let held = RiscOsChoices {
            profile: RiscOsProfile::Bits32,
            machine_mode: RiscOsMachineMode::On(RiscOsMachine::Archimedes),
            colours: RiscOsColours::Automatic,
        };
        assert_eq!(RiscOsChoicesChange::default().applied_to(held), held);
        let machine_off = RiscOsChoicesChange {
            profile: None,
            machine_mode: Some(RiscOsMachineMode::Off),
            colours: None,
        };
        assert_eq!(
            machine_off.applied_to(held),
            RiscOsChoices {
                profile: RiscOsProfile::Bits32,
                machine_mode: RiscOsMachineMode::Off,
                colours: RiscOsColours::Automatic,
            },
            "the profile chosen since is kept"
        );
        let profile = RiscOsChoicesChange {
            profile: Some(RiscOsProfile::Declared),
            machine_mode: None,
            colours: None,
        };
        assert_eq!(
            profile.applied_to(held),
            RiscOsChoices {
                profile: RiscOsProfile::Declared,
                machine_mode: RiscOsMachineMode::On(RiscOsMachine::Archimedes),
                colours: RiscOsColours::Automatic,
            }
        );
        assert_eq!(profile.to_wire(), [0, 0xFF, 0xFF]);
        assert_eq!(machine_off.to_wire(), [0xFF, 2, 0xFF]);
        assert_eq!(
            machine_off.then(profile),
            RiscOsChoicesChange {
                profile: Some(RiscOsProfile::Declared),
                machine_mode: Some(RiscOsMachineMode::Off),
                colours: None,
            },
            "a later change keeps what it does not name of the one before"
        );
        let machine_on = RiscOsChoicesChange {
            profile: None,
            machine_mode: Some(RiscOsMachineMode::On(RiscOsMachine::Archimedes)),
            colours: None,
        };
        assert_eq!(machine_off.then(machine_on), machine_on, "and wins");
        let coloured = RiscOsChoicesChange {
            colours: Some(RiscOsColours::Sixteen),
            ..RiscOsChoicesChange::default()
        };
        assert_eq!(coloured.to_wire(), [0xFF, 0xFF, 1]);
        assert_eq!(
            machine_off.then(coloured).applied_to(held),
            RiscOsChoices {
                profile: RiscOsProfile::Bits32,
                machine_mode: RiscOsMachineMode::Off,
                colours: RiscOsColours::Sixteen,
            }
        );
        assert_eq!(
            RiscOsChoicesChange::from_wire([0xFF; RiscOsChoicesChange::WIRE_LEN]),
            Ok(RiscOsChoicesChange::default())
        );
    }

    #[test]
    fn a_registry_answer_carries_each_application_whole_and_refuses_a_forged_frame() {
        use super::{
            decode_riscos_applications_reply, decode_riscos_seen_reply,
            encode_riscos_applications_reply, encode_riscos_seen_reply, RegisteredApplication,
            RISCOS_APPLICATIONS_MAX, WINDOW_RISCOS_APPLICATIONS_REPLY_MAX,
        };
        let application = |key: u32, name: &str, icon: &str| RegisteredApplication {
            key: core::num::NonZeroU32::new(key).expect("a key"),
            name: super::ApplicationName::new(name).expect("a name"),
            icon: IconPath::new(icon).expect("a path"),
        };
        let wide = "n".repeat(crate::FS_NAME_MAX);
        let deep = "p".repeat(ICON_PATH_MAX);
        let mut many = alloc::vec![application(1, "!Edit", "/Users/ada/Home/!Edit")];
        many.push(application(u32::MAX, &wide, &deep));
        many.push(application(7, "!Draw", ""));
        many.extend(
            (9_u32..)
                .take(RISCOS_APPLICATIONS_MAX)
                .map(|key| application(key, "!X", "")),
        );
        let mut out = [0; WINDOW_RISCOS_APPLICATIONS_REPLY_MAX];
        let mut slots = [RegisteredApplication::BLANK; RISCOS_APPLICATIONS_MAX];
        let n = encode_riscos_applications_reply(&mut out, Ok(&many));
        assert_eq!(
            decode_riscos_applications_reply(&out[..n], &mut slots),
            Ok(&many[..RISCOS_APPLICATIONS_MAX]),
            "the first a reply holds, whole"
        );
        let n = encode_riscos_applications_reply(&mut out, Ok(&[]));
        assert_eq!(
            decode_riscos_applications_reply(&out[..n], &mut slots),
            Ok(&[][..])
        );
        let n = encode_riscos_applications_reply(&mut out, Err(Errno::PermissionDenied));
        assert_eq!(
            decode_riscos_applications_reply(&out[..n], &mut slots),
            Err(Errno::PermissionDenied)
        );

        let n = encode_riscos_applications_reply(&mut out, Ok(&many[..1]));
        let decode = |frame: &[u8]| {
            let mut slots = [RegisteredApplication::BLANK; RISCOS_APPLICATIONS_MAX];
            decode_riscos_applications_reply(frame, &mut slots).map(<[_]>::len)
        };
        assert_eq!(
            decode(&out[..n - 1]),
            Err(Errno::BufferTooSmall),
            "truncated"
        );
        assert_eq!(
            decode(&out[..=n]),
            Err(Errno::LengthOutOfRange),
            "a byte past"
        );
        let mut forged = out;
        forged[4] = u8::try_from(RISCOS_APPLICATIONS_MAX + 1).expect("a count");
        assert_eq!(decode(&forged[..n]), Err(Errno::OutOfRange), "too many");
        let mut forged = out;
        put_u32(&mut forged, 5, 0);
        assert_eq!(decode(&forged[..n]), Err(Errno::OutOfRange), "a zero key");
        let mut forged = out;
        forged[11] = 0xFF;
        assert!(decode(&forged[..n]).is_err(), "a name that is not text");

        let key = core::num::NonZeroU32::new(3).expect("a key");
        let choices = RiscOsChoices {
            profile: RiscOsProfile::Bits26,
            machine_mode: RiscOsMachineMode::On(RiscOsMachine::Archimedes),
            colours: RiscOsColours::Automatic,
        };
        let seen = encode_riscos_seen_reply(Ok((key, choices)));
        assert_eq!(decode_riscos_seen_reply(&seen), Ok((key, choices)));
        let refused = encode_riscos_seen_reply(Err(Errno::NotFound));
        assert_eq!(decode_riscos_seen_reply(&refused), Err(Errno::NotFound));
        assert_eq!(
            decode_riscos_seen_reply(&crate::reply::encode_status_reply(Err(
                Errno::PermissionDenied
            ))),
            Err(Errno::PermissionDenied),
            "the shared refusal frame says why"
        );
        assert_eq!(
            decode_riscos_seen_reply(&seen[..9]),
            Err(Errno::BufferTooSmall)
        );
        assert_eq!(
            decode_riscos_seen_reply(&seen[..3]),
            Err(Errno::BufferTooSmall)
        );
        let mut longer = [0u8; super::WINDOW_RISCOS_SEEN_REPLY_LEN + 1];
        longer[..super::WINDOW_RISCOS_SEEN_REPLY_LEN].copy_from_slice(&seen);
        assert_eq!(
            decode_riscos_seen_reply(&longer),
            Err(Errno::LengthOutOfRange),
            "a byte past"
        );
        let mut unknown = seen;
        unknown[8] = 7;
        assert_eq!(decode_riscos_seen_reply(&unknown), Err(Errno::OutOfRange));
    }

    #[test]
    fn a_hand_over_reply_states_reached_not_running_or_a_refusal() {
        for outcome in [
            HandOverOutcome::Reached,
            HandOverOutcome::NotRunning,
            HandOverOutcome::Started,
        ] {
            let frame = encode_hand_over_reply(Ok(outcome));
            assert_eq!(frame.len(), WINDOW_HAND_OVER_REPLY_LEN);
            assert_eq!(decode_hand_over_reply(&frame), Ok(outcome));
        }
        // A refusal is its status word, at whatever width.
        let refused = encode_hand_over_reply(Err(Errno::NotFound));
        assert_eq!(decode_hand_over_reply(&refused), Err(Errno::NotFound));
        assert_eq!(decode_hand_over_reply(&refused[..4]), Err(Errno::NotFound));
        let reached = encode_hand_over_reply(Ok(HandOverOutcome::Reached));
        assert_eq!(
            decode_hand_over_reply(&reached[..4]),
            Err(Errno::BufferTooSmall)
        );
        // An outcome outside the closed set is refused, never guessed at.
        let mut unknown = encode_hand_over_reply(Ok(HandOverOutcome::Reached));
        unknown[4] = 9;
        assert_eq!(decode_hand_over_reply(&unknown), Err(Errno::OutOfRange));
    }

    #[test]
    fn a_placed_open_target_says_where_it_was_dropped_and_nothing_else_does() {
        let mut out = [0u8; WINDOW_OPEN_TARGET_REPLY_MAX];
        let placed = OpenTarget::Placed {
            window_id: u64::MAX,
            x: 7,
            y: u32::MAX,
            name: b"map.png",
            grant: 9,
        };
        let n = encode_open_target_reply(&mut out, Ok(Some(placed)));
        assert_eq!(decode_open_target_reply(&out[..n]), Ok(Some(placed)));
        for nowhere in [
            OpenTarget::Placed {
                window_id: 0,
                x: 1,
                y: 1,
                name: b"",
                grant: 9,
            },
            OpenTarget::Placed {
                window_id: 3,
                x: 1,
                y: 1,
                name: b"",
                grant: 0,
            },
        ] {
            let n = encode_open_target_reply(&mut out, Ok(Some(nowhere)));
            assert_eq!(
                decode_open_target_reply(&out[..n]),
                Err(Errno::OutOfRange),
                "{nowhere:?}"
            );
        }
        let n = encode_open_target_reply(&mut out, Ok(Some(placed)));
        let mut forged = out;
        forged[OPEN_TARGET_REPLY_KIND_OFFSET..][..2]
            .copy_from_slice(&OPEN_TARGET_KIND_DOCUMENT.to_le_bytes());
        assert_eq!(
            decode_open_target_reply(&forged[..n]),
            Err(Errno::OutOfRange),
            "only a placed file says where it was dropped"
        );
    }

    #[test]
    fn an_application_open_target_carries_its_role_its_key_and_the_user_s_choices() {
        let mut out = [0u8; WINDOW_OPEN_TARGET_REPLY_MAX];
        let choices = [
            RiscOsChoices::default(),
            RiscOsChoices {
                profile: RiscOsProfile::Bits32,
                ..RiscOsChoices::default()
            },
            RiscOsChoices {
                profile: RiscOsProfile::Bits26,
                machine_mode: RiscOsMachineMode::On(RiscOsMachine::Archimedes),
                colours: RiscOsColours::Millions,
            },
            RiscOsChoices {
                machine_mode: RiscOsMachineMode::Off,
                colours: RiscOsColours::Sixteen,
                ..RiscOsChoices::default()
            },
            RiscOsChoices {
                machine_mode: RiscOsMachineMode::Automatic(Some(RiscOsMachine::Archimedes)),
                ..RiscOsChoices::default()
            },
        ];
        for (writable, role, key, choices) in [
            (false, RiscOsRole::Resource, None, choices[0]),
            (
                true,
                RiscOsRole::Run,
                core::num::NonZeroU32::new(u32::MAX),
                choices[1],
            ),
            (
                false,
                RiscOsRole::Claimant,
                core::num::NonZeroU32::new(3),
                choices[2],
            ),
            (true, RiscOsRole::Run, None, choices[3]),
            (true, RiscOsRole::Run, None, choices[4]),
        ] {
            let application = OpenTarget::Application {
                name: b"!Edit",
                grant: 5,
                writable,
                role,
                key,
                choices,
            };
            let n = encode_open_target_reply(&mut out, Ok(Some(application)));
            assert_eq!(decode_open_target_reply(&out[..n]), Ok(Some(application)));
        }

        let unnamed = OpenTarget::Application {
            name: b"",
            grant: 5,
            writable: false,
            role: RiscOsRole::Run,
            key: None,
            choices: RiscOsChoices::default(),
        };
        let n = encode_open_target_reply(&mut out, Ok(Some(unnamed)));
        assert_eq!(decode_open_target_reply(&out[..n]), Err(Errno::OutOfRange));

        let sound = OpenTarget::Application {
            name: b"!Zarch",
            grant: 5,
            writable: false,
            role: RiscOsRole::Run,
            key: None,
            choices: RiscOsChoices::default(),
        };
        let n = encode_open_target_reply(&mut out, Ok(Some(sound)));
        for (at, value, why) in [
            (OPEN_TARGET_REPLY_FLAGS_OFFSET, 8, "a flag outside the set"),
            (
                OPEN_TARGET_REPLY_FLAGS_OFFSET,
                OPEN_TARGET_RUN | OPEN_TARGET_CLAIMANT,
                "run and a claimant at once",
            ),
            (OPEN_TARGET_REPLY_CHOICES_OFFSET, 3, "an unknown profile"),
            (
                OPEN_TARGET_REPLY_CHOICES_OFFSET + 1,
                4,
                "an unknown machine mode",
            ),
            (OPEN_TARGET_REPLY_CHOICES_OFFSET + 2, 4, "unknown colours"),
            (OPEN_TARGET_REPLY_CHOICES_END, 1, "a byte past the choices"),
            (OPEN_TARGET_REPLY_GRANT_OFFSET, 0, "no delegation"),
        ] {
            let mut forged = out;
            if value == 0 {
                forged[at..at + 8].fill(0);
            } else {
                forged[at] = value;
            }
            assert_eq!(
                decode_open_target_reply(&forged[..n]).err(),
                Some(Errno::OutOfRange),
                "{why}"
            );
        }
    }

    #[test]
    fn an_open_target_reply_carries_a_path_a_document_or_nothing() {
        let mut out = [0u8; WINDOW_OPEN_TARGET_REPLY_MAX];

        let n = encode_open_target_reply(&mut out, Ok(None));
        assert_eq!(decode_open_target_reply(&out[..n]), Ok(None));
        assert!(
            n < 64,
            "the drained answer costs its header, not the widest path"
        );

        let path = b"Users:/ada/Documents";
        let n = encode_open_target_reply(&mut out, Ok(Some(OpenTarget::Path(path))));
        assert_eq!(
            decode_open_target_reply(&out[..n]),
            Ok(Some(OpenTarget::Path(path)))
        );

        for writable in [false, true] {
            let document = OpenTarget::Document {
                name: b"holiday.png",
                grant: 12,
                writable,
            };
            let n = encode_open_target_reply(&mut out, Ok(Some(document)));
            assert_eq!(
                decode_open_target_reply(&out[..n]),
                Ok(Some(document)),
                "writable {writable}"
            );
        }

        // A document may be unnamed — the authority is what matters — but it
        // can never name no delegation, and a path can never be empty.
        let unnamed = OpenTarget::Document {
            name: b"",
            grant: 3,
            writable: false,
        };
        let n = encode_open_target_reply(&mut out, Ok(Some(unnamed)));
        assert_eq!(decode_open_target_reply(&out[..n]), Ok(Some(unnamed)));
        let n = encode_open_target_reply(
            &mut out,
            Ok(Some(OpenTarget::Document {
                name: b"x",
                grant: 0,
                writable: true,
            })),
        );
        assert_eq!(
            decode_open_target_reply(&out[..n]),
            Err(Errno::OutOfRange),
            "a document with no delegation is nothing to open"
        );
        let n = encode_open_target_reply(&mut out, Ok(Some(OpenTarget::Path(b""))));
        assert_eq!(decode_open_target_reply(&out[..n]), Err(Errno::OutOfRange));

        // Each kind carries its own bound, and a refusal is the status frame.
        let n = encode_open_target_reply(
            &mut out,
            Ok(Some(OpenTarget::Path(&[b'p'; crate::FS_PATH_MAX]))),
        );
        assert!(decode_open_target_reply(&out[..n]).is_ok());
        let n = encode_open_target_reply(
            &mut out,
            Ok(Some(OpenTarget::Document {
                name: &[b'n'; crate::FS_NAME_MAX + 1],
                grant: 1,
                writable: false,
            })),
        );
        assert_eq!(
            decode_open_target_reply(&out[..n]),
            Err(Errno::LengthOutOfRange),
            "a name is a filesystem component, not a path"
        );
        let n = encode_open_target_reply(&mut out, Err(Errno::NotFound));
        assert_eq!(decode_open_target_reply(&out[..n]), Err(Errno::NotFound));

        // A reply claiming more text than it carries is refused rather than
        // read past, and an unknown kind is never guessed at.
        let n = encode_open_target_reply(&mut out, Ok(Some(OpenTarget::Path(path))));
        assert_eq!(
            decode_open_target_reply(&out[..n - 1]),
            Err(Errno::LengthOutOfRange)
        );
        put_u16(&mut out, 4, 9);
        assert_eq!(decode_open_target_reply(&out[..n]), Err(Errno::OutOfRange));
    }

    /// An image is a path to attach and show: it confers nothing, carries no
    /// grant, is bounded as a path is, and an empty one is not a target.
    #[test]
    fn an_image_target_round_trips_as_a_path_of_its_own_kind() {
        let mut out = [0u8; WINDOW_OPEN_TARGET_REPLY_MAX];
        let image = b"/Users/ada/Home/Workbench.adf";
        let n = encode_open_target_reply(&mut out, Ok(Some(OpenTarget::Image(image))));
        assert_eq!(
            decode_open_target_reply(&out[..n]),
            Ok(Some(OpenTarget::Image(image))),
            "never read back as the folder path of the same bytes"
        );
        let n = encode_open_target_reply(&mut out, Ok(Some(OpenTarget::Image(b""))));
        assert_eq!(decode_open_target_reply(&out[..n]), Err(Errno::OutOfRange));
        let n = encode_open_target_reply(
            &mut out,
            Ok(Some(OpenTarget::Image(&[b'p'; crate::FS_PATH_MAX + 1]))),
        );
        assert_eq!(
            decode_open_target_reply(&out[..n]),
            Err(Errno::LengthOutOfRange)
        );
        let n = encode_open_target_reply(&mut out, Ok(Some(OpenTarget::Image(image))));
        put_u64(&mut out, super::OPEN_TARGET_REPLY_GRANT_OFFSET, 7);
        assert_eq!(
            decode_open_target_reply(&out[..n]),
            Err(Errno::OutOfRange),
            "an image carries no delegation"
        );
    }

    /// A pane confers nothing and names a place, so it carries no grant
    /// and an empty one is not a target.
    #[test]
    fn a_pane_target_round_trips_and_is_bounded_to_an_identifier() {
        let mut out = [0u8; WINDOW_OPEN_TARGET_REPLY_MAX];
        let n = encode_open_target_reply(&mut out, Ok(Some(OpenTarget::Pane(b"wallpaper"))));
        assert_eq!(
            decode_open_target_reply(&out[..n]),
            Ok(Some(OpenTarget::Pane(b"wallpaper")))
        );

        let n = encode_open_target_reply(&mut out, Ok(Some(OpenTarget::Pane(b""))));
        assert_eq!(decode_open_target_reply(&out[..n]), Err(Errno::OutOfRange));

        let n = encode_open_target_reply(
            &mut out,
            Ok(Some(OpenTarget::Pane(&[b'p'; WINDOW_PANE_NAME_MAX + 1]))),
        );
        assert_eq!(
            decode_open_target_reply(&out[..n]),
            Err(Errno::LengthOutOfRange),
            "a pane name is an identifier, not a path"
        );
    }

    #[test]
    fn the_cursor_set_query_round_trips_as_a_bare_header() {
        let query = WindowRequest::QueryCursorSets;
        assert_eq!(query.wire_len(), QUERY_CURSOR_SETS_WIRE_LEN);
        assert_eq!(query.wire_len(), REQUEST_HEADER_LEN);
        assert_eq!(WindowRequest::from_bytes(&query.frame()), Ok(query));
        // No operand, so anything past the header is a field smuggled past
        // this operation's own end.
        let mut wide = [0u8; QUERY_CURSOR_SETS_WIRE_LEN + 2];
        let len = query.encode(&mut wide).expect("the header fits");
        assert_eq!(
            WindowRequest::from_bytes(&wide[..len + 2]),
            Err(Errno::BadMagic)
        );
        assert_eq!(
            WindowRequest::from_bytes(&wide[..len - 1]),
            Err(Errno::BufferTooSmall)
        );
    }

    #[test]
    fn a_cursor_set_reply_round_trips_the_whole_choice_space() {
        let mut frame = [0u8; WINDOW_CURSOR_SETS_REPLY_MAX];
        let names: [&[u8]; 2] = [b"Standard", b"High Visibility"];
        let len = encode_cursor_sets_reply(&mut frame, Ok(names));
        let answered = decode_cursor_sets_reply(&frame[..len]).expect("a well-formed reply");
        assert_eq!(answered.len(), 2);
        assert!(!answered.is_empty());
        assert!(answered.names().eq(names));

        // The frame is as long as the answer, not as long as the widest one.
        assert!(len < WINDOW_CURSOR_SETS_REPLY_MAX);
        let empty = encode_cursor_sets_reply(&mut frame, Ok(core::iter::empty::<&[u8]>()));
        let none = decode_cursor_sets_reply(&frame[..empty]).expect("an empty reply");
        assert!(none.is_empty());
        assert_eq!(none.names().count(), 0);
    }

    /// The whole choice space fits one frame by construction, so a session
    /// naming more sets or a longer name than the wire admits is
    /// contradicting its own store model — refused whole, because a chooser
    /// silently missing one of its answers is worse than an error.
    #[test]
    fn a_cursor_set_reply_refuses_what_the_wire_could_not_carry() {
        let mut frame = [0u8; WINDOW_CURSOR_SETS_REPLY_MAX];
        let over_long = [b'x'; crate::desktop::CURSOR_SET_NAME_MAX + 1];
        for bad in [b"".as_slice(), over_long.as_slice()] {
            let len = encode_cursor_sets_reply(&mut frame, Ok([bad]));
            assert_eq!(
                decode_cursor_sets_reply(&frame[..len]),
                Err(Errno::LengthOutOfRange)
            );
        }
        // More sets than the frame holds: the encoder refuses rather than
        // writing a page, since the whole space is meant to fit.
        let widest = [b'x'; crate::desktop::CURSOR_SET_NAME_MAX];
        let too_many = [widest.as_slice(); crate::desktop::CURSOR_SETS_MAX + 1];
        let len = encode_cursor_sets_reply(&mut frame, Ok(too_many));
        assert_eq!(
            decode_cursor_sets_reply(&frame[..len]),
            Err(Errno::LengthOutOfRange)
        );

        // And a count past the bound is refused on the way in, before any
        // name is read, whatever wrote it.
        let len = encode_cursor_sets_reply(&mut frame, Ok([b"Standard".as_slice()]));
        put_u16(
            &mut frame,
            NAME_LIST_COUNT_OFFSET,
            u16::try_from(crate::desktop::CURSOR_SETS_MAX + 1).expect("a small count"),
        );
        assert_eq!(
            decode_cursor_sets_reply(&frame[..len]),
            Err(Errno::LengthOutOfRange)
        );
    }

    #[test]
    fn a_refused_cursor_set_query_answers_the_shared_status_frame() {
        let mut frame = [0u8; WINDOW_CURSOR_SETS_REPLY_MAX];
        let len = encode_cursor_sets_reply(
            &mut frame,
            Err::<core::iter::Empty<&[u8]>, Errno>(Errno::NotSupported),
        );
        assert_eq!(len, 4);
        assert_eq!(
            decode_cursor_sets_reply(&frame[..len]),
            Err(Errno::NotSupported)
        );
    }

    /// A count the body cannot back would otherwise be read past, and a
    /// frame too short for its own header has no count to read at all.
    #[test]
    fn a_truncated_cursor_set_reply_is_refused_rather_than_read_past() {
        let mut frame = [0u8; WINDOW_CURSOR_SETS_REPLY_MAX];
        let len = encode_cursor_sets_reply(&mut frame, Ok([b"Standard".as_slice()]));
        assert_eq!(
            decode_cursor_sets_reply(&frame[..len - 1]),
            Err(Errno::LengthOutOfRange)
        );
        assert_eq!(
            decode_cursor_sets_reply(&frame[..NAME_LIST_NAMES_OFFSET - 1]),
            Err(Errno::BufferTooSmall)
        );
    }

    #[test]
    fn the_settings_only_requests_are_bare_headers() {
        for request in [
            WindowRequest::QueryNotifySources,
            WindowRequest::LockScreen,
            WindowRequest::TakeZoneStore,
        ] {
            assert_eq!(request.wire_len(), REQUEST_HEADER_LEN);
            assert_eq!(WindowRequest::from_bytes(&request.frame()), Ok(request));
            let mut wide = [0u8; REQUEST_HEADER_LEN + 1];
            let len = request.encode(&mut wide).expect("the header fits");
            assert_eq!(
                WindowRequest::from_bytes(&wide[..=len]),
                Err(Errno::BadMagic)
            );
        }
    }

    #[test]
    fn a_notify_source_reply_round_trips_every_remembered_source() {
        let mut frame = [0u8; WINDOW_NOTIFY_SOURCES_REPLY_MAX];
        let widest = [b'a'; crate::appinfo::BUNDLE_ID_MAX];
        let all = [widest.as_slice(); crate::notify_ipc::NOTIFY_SOURCES_MAX];
        let len = encode_notify_sources_reply(&mut frame, Ok(all));
        let answered = decode_notify_sources_reply(&frame[..len]).expect("the widest reply fits");
        assert_eq!(answered.len(), crate::notify_ipc::NOTIFY_SOURCES_MAX);
        assert!(answered.names().all(|name| name == widest.as_slice()));

        let one = encode_notify_sources_reply(&mut frame, Ok([b"os.tairix.netstack".as_slice()]));
        let answered = decode_notify_sources_reply(&frame[..one]).expect("one source");
        assert!(answered.names().eq([b"os.tairix.netstack".as_slice()]));
    }

    #[test]
    fn a_notify_source_reply_refuses_what_the_wire_could_not_carry() {
        let mut frame = [0u8; WINDOW_NOTIFY_SOURCES_REPLY_MAX];
        let over_long = [b'a'; crate::appinfo::BUNDLE_ID_MAX + 1];
        let len = encode_notify_sources_reply(&mut frame, Ok([over_long.as_slice()]));
        assert_eq!(
            decode_notify_sources_reply(&frame[..len]),
            Err(Errno::LengthOutOfRange)
        );
        let too_many = [b"a.b".as_slice(); crate::notify_ipc::NOTIFY_SOURCES_MAX + 1];
        let len = encode_notify_sources_reply(&mut frame, Ok(too_many));
        assert_eq!(
            decode_notify_sources_reply(&frame[..len]),
            Err(Errno::LengthOutOfRange)
        );
        let refused = encode_notify_sources_reply(
            &mut frame,
            Err::<core::iter::Empty<&[u8]>, Errno>(Errno::PermissionDenied),
        );
        assert_eq!(
            decode_notify_sources_reply(&frame[..refused]),
            Err(Errno::PermissionDenied)
        );
    }

    /// A name longer than the list admits is refused on the way in even
    /// when the frame could hold it, so a cursor-set reply cannot smuggle a
    /// name no set could carry.
    #[test]
    fn a_name_past_its_own_bound_is_refused_on_decode() {
        let mut frame = [0u8; WINDOW_NOTIFY_SOURCES_REPLY_MAX];
        let long = [b'a'; crate::desktop::CURSOR_SET_NAME_MAX + 1];
        let len = encode_notify_sources_reply(&mut frame, Ok([long.as_slice()]));
        assert_eq!(
            decode_cursor_sets_reply(&frame[..len]),
            Err(Errno::LengthOutOfRange)
        );
    }

    fn keep_option() -> crate::saver::SaverOption {
        crate::saver::SaverOption::new(
            crate::saver::OptionKey::new("keep").expect("a key"),
            (
                crate::bounded_text::BoundedText::new("Keep pictures").expect("a label"),
                crate::bounded_text::BoundedText::new("Each one, as a PNG.").expect("a note"),
            ),
            crate::saver::SaverOptionKind::Switch { default: true },
        )
        .expect("an option")
    }

    #[test]
    fn a_screensaver_entry_round_trips_with_its_options() {
        let query = WindowRequest::QueryScreensaver { index: 4 };
        assert_eq!(query.wire_len(), QUERY_SCREENSAVER_WIRE_LEN);
        assert_eq!(WindowRequest::from_bytes(&query.frame()), Ok(query));
        let feeds =
            crate::saver::SaverFeeds::from_bits(crate::APPINFO_FLAG_FEED_KEEP).expect("a feed");
        let entry = ScreensaverEntry::new(
            (
                "os.tairix.saver.raytrace",
                "Ray Tracer",
                "Pictures traced a pixel at a time",
            ),
            SaverOrigin::System,
            SaverStanding::Offered,
            feeds,
        );
        let mut frame = [0u8; WINDOW_SCREENSAVER_REPLY_MAX];
        let len = encode_screensaver_reply(&mut frame, Ok((9, &entry, &[keep_option()])));
        let (total, decoded) = decode_screensaver_reply(&frame[..len]).expect("decodes");
        assert_eq!(total, 9);
        assert_eq!(
            (decoded.choice, decoded.title, decoded.purpose),
            (entry.choice, entry.title, entry.purpose)
        );
        assert_eq!(
            (decoded.origin, decoded.standing, decoded.feeds),
            (entry.origin, entry.standing, feeds)
        );
        assert_eq!(
            decoded.options().collect::<alloc::vec::Vec<_>>(),
            [keep_option()]
        );
        let desktop = ScreensaverEntry::new(
            ("blank", "Blank", ""),
            SaverOrigin::Desktop,
            SaverStanding::Offered,
            crate::saver::SaverFeeds::NONE,
        );
        let len = encode_screensaver_reply(&mut frame, Ok((9, &desktop, &[])));
        assert_eq!(len, SAVER_REPLY_OPTIONS);
        assert_eq!(
            decode_screensaver_reply(&frame[..len]).map(|(_, e)| e.choice),
            Ok("blank")
        );
    }

    #[test]
    fn a_screensaver_reply_is_refused_whole_for_any_flaw() {
        let mut frame = [0u8; WINDOW_SCREENSAVER_REPLY_MAX];
        let refused = encode_screensaver_reply(&mut frame, Err(Errno::PermissionDenied));
        assert_eq!(
            decode_screensaver_reply(&frame[..refused]).map(|(total, _)| total),
            Err(Errno::PermissionDenied)
        );
        let entry = ScreensaverEntry::new(
            ("os.tairix.saver.clock", "Clock", ""),
            SaverOrigin::User,
            SaverStanding::AsksForAFeed,
            crate::saver::SaverFeeds::NONE,
        );
        let len =
            encode_screensaver_reply(&mut frame, Ok((2, &entry, &[keep_option(), keep_option()])));
        assert_eq!(
            decode_screensaver_reply(&frame[..len]).map(|(total, _)| total),
            Err(Errno::OutOfRange),
            "an option key twice"
        );
        let len = encode_screensaver_reply(&mut frame, Ok((2, &entry, &[keep_option()])));
        let good = frame;
        for (at, value, refusal) in [
            (SAVER_REPLY_ORIGIN, 9, Errno::OutOfRange),
            (SAVER_REPLY_STANDING, 0, Errno::OutOfRange),
            (SAVER_REPLY_TITLE_LEN, 0, Errno::BadMagic),
            (SAVER_REPLY_CHOICE_LEN, 65, Errno::LengthOutOfRange),
            (SAVER_REPLY_PURPOSE + 50, 1, Errno::BadMagic),
            (SAVER_REPLY_FEEDS + 3, 0x80, Errno::BadMagic),
            (SAVER_REPLY_OPTION_COUNT, 2, Errno::LengthOutOfRange),
        ] {
            let mut bad = good;
            bad[at] = value;
            assert_eq!(
                decode_screensaver_reply(&bad[..len]).map(|(total, _)| total),
                Err(refusal),
                "byte {at} set to {value}"
            );
        }
        assert_eq!(
            decode_screensaver_reply(&good[..len - 1]).map(|(total, _)| total),
            Err(Errno::LengthOutOfRange)
        );
        let long = "x".repeat(crate::appinfo::BUNDLE_TITLE_MAX + 1);
        let entry = ScreensaverEntry::new(
            ("os.tairix.x", &long, ""),
            SaverOrigin::User,
            SaverStanding::Offered,
            crate::saver::SaverFeeds::NONE,
        );
        let len = encode_screensaver_reply(&mut frame, Ok((1, &entry, &[])));
        assert_eq!(
            decode_screensaver_reply(&frame[..len]).map(|(total, _)| total),
            Err(Errno::LengthOutOfRange),
            "the session refuses an entry its own fields cannot hold"
        );
    }

    #[test]
    fn the_picture_requests_round_trip_and_refuse_what_no_request_could_name() {
        let page = WindowRequest::QueryWallpapers { from: 7 };
        assert_eq!(page.wire_len(), QUERY_WALLPAPERS_WIRE_LEN);
        assert_eq!(WindowRequest::from_bytes(&page.frame()), Ok(page));

        for subject in [PreviewSubject::Wallpaper(5), PreviewSubject::Screensaver(5)] {
            let render = WindowRequest::RenderPreview {
                window_id: 3,
                shm_handle: 0x99,
                subject,
                width: 144,
                height: 81,
            };
            assert_eq!(render.wire_len(), RENDER_PREVIEW_WIRE_LEN);
            assert_eq!(WindowRequest::from_bytes(&render.frame()), Ok(render));
        }
        let render = WindowRequest::RenderPreview {
            window_id: 3,
            shm_handle: 0x99,
            subject: PreviewSubject::Wallpaper(5),
            width: 144,
            height: 81,
        };
        // Both sides are bounded at the wire.
        for at in [RENDER_PREVIEW_SIZE_OFFSET, RENDER_PREVIEW_SIZE_OFFSET + 2] {
            for bad in [0, WINDOW_PREVIEW_MAX_SIDE + 1] {
                let mut frame = render.frame();
                put_u16(&mut frame, at, bad);
                assert_eq!(
                    WindowRequest::from_bytes(&frame),
                    Err(Errno::LengthOutOfRange),
                    "a side of {bad} at {at} was admitted"
                );
            }
        }
        // A subject is one of the closed kinds.
        for (kind, operand, refusal) in [(0, 5, Errno::OutOfRange), (3, 5, Errno::OutOfRange)] {
            let mut frame = render.frame();
            frame[RENDER_PREVIEW_SUBJECT_OFFSET] = kind;
            put_u16(&mut frame, RENDER_PREVIEW_SUBJECT_OFFSET + 2, operand);
            assert_eq!(
                WindowRequest::from_bytes(&frame),
                Err(refusal),
                "{kind}/{operand}"
            );
        }
        let mut frame = render.frame();
        frame[RENDER_PREVIEW_SUBJECT_OFFSET + 1] = 1;
        assert_eq!(WindowRequest::from_bytes(&frame), Err(Errno::BadMagic));
        // The window is named, so a zero id is refused like every other
        // window-scoped request.
        let mut frame = render.frame();
        put_u64(&mut frame, 8, 0);
        assert_eq!(WindowRequest::from_bytes(&frame), Err(Errno::OutOfRange));
        assert_eq!(
            WindowRequest::from_bytes(&render.frame().over_long(0)),
            Err(Errno::BadMagic)
        );
    }

    #[test]
    fn a_screensaver_preview_carries_exactly_its_document() {
        let text = "screensaver.saver = os.tairix.saver.starfield\nsaver.os.tairix.saver.starfield.warp = false\n";
        let preview = WindowRequest::PreviewScreensaver {
            document: PinboardDocument::new(text).expect("a document"),
        };
        let frame = preview.frame();
        assert_eq!(frame.len(), REQUEST_HEADER_LEN + 2 + text.len());
        assert_eq!(WindowRequest::from_bytes(&frame), Ok(preview));
        // The frame is as long as its length says: no shorter, no longer.
        assert_eq!(
            WindowRequest::from_bytes(&preview.frame().truncated()),
            Err(Errno::BufferTooSmall)
        );
        assert_eq!(
            WindowRequest::from_bytes(&preview.frame().over_long(b'x')),
            Err(Errno::BadMagic)
        );
        // An empty document names no screensaver, and a length past the
        // document bound is refused before anything is copied.
        let mut empty = preview.frame();
        put_u16(&mut empty, PREVIEW_SCREENSAVER_LEN_OFFSET, 0);
        assert_eq!(
            WindowRequest::from_bytes(&empty[..REQUEST_HEADER_LEN + 2]),
            Err(Errno::LengthOutOfRange)
        );
        let mut huge = preview.frame();
        put_u16(&mut huge, PREVIEW_SCREENSAVER_LEN_OFFSET, u16::MAX);
        assert_eq!(
            WindowRequest::from_bytes(&huge),
            Err(Errno::LengthOutOfRange)
        );
        // A control character is refused by the one text validator.
        let mut dirty = preview.frame();
        dirty[REQUEST_HEADER_LEN + 2] = 0x07;
        assert_eq!(WindowRequest::from_bytes(&dirty), Err(Errno::OutOfRange));
    }

    #[test]
    fn a_wallpaper_catalog_page_round_trips_and_refuses_what_it_cannot_carry() {
        let mut out = [0u8; WINDOW_WALLPAPERS_REPLY_MAX];
        let entries = [
            WallpaperEntry {
                category: b"TAIRiX",
                file: b"a.jpg",
            },
            WallpaperEntry {
                category: b"Space",
                file: b"b.png",
            },
        ];
        let n = encode_wallpapers_reply(&mut out, Ok((9, entries.iter().copied())));
        let page = decode_wallpapers_reply(&out[..n]).expect("a page");
        assert_eq!(page.total, 9);
        assert_eq!(page.len(), 2);
        for (answered, sent) in page.entries().zip(entries) {
            assert_eq!(answered, sent);
        }

        // An empty catalog is an answer, not a refusal.
        let n =
            encode_wallpapers_reply(&mut out, Ok((0, core::iter::empty::<WallpaperEntry<'_>>())));
        let page = decode_wallpapers_reply(&out[..n]).expect("a page");
        assert_eq!(page.total, 0);
        assert!(page.is_empty());

        // A refusal is the shared status frame.
        let n = encode_wallpapers_reply(
            &mut out,
            Err::<(u16, core::iter::Empty<WallpaperEntry<'_>>), Errno>(Errno::NotSupported),
        );
        assert_eq!(
            decode_wallpapers_reply(&out[..n]).err(),
            Some(Errno::NotSupported)
        );

        // A session contradicting its own catalog model is refused whole
        // rather than offering a partial one.
        let n = encode_wallpapers_reply(
            &mut out,
            Ok((
                1,
                core::iter::once(WallpaperEntry {
                    category: b"",
                    file: b"a.jpg",
                }),
            )),
        );
        assert_eq!(
            decode_wallpapers_reply(&out[..n]).err(),
            Some(Errno::LengthOutOfRange)
        );
    }

    /// A page is bounded by the frame, so a store larger than one page
    /// answers what fits and says how many there are in all.
    #[test]
    fn a_catalog_larger_than_one_page_is_truncated_and_says_so() {
        let mut out = [0u8; WINDOW_WALLPAPERS_REPLY_MAX];
        let long = core::iter::repeat_n(
            WallpaperEntry {
                category: b"TAIRiX",
                file: b"wallpaper-master.jpg",
            },
            4096,
        );
        let n = encode_wallpapers_reply(&mut out, Ok((4096, long)));
        let page = decode_wallpapers_reply(&out[..n]).expect("a page");
        assert_eq!(page.total, 4096);
        assert!(page.len() < 4096 && !page.is_empty());
        assert_eq!(page.entries().count(), page.len());
    }

    /// A frame claiming more entries or longer names than it carries is
    /// refused rather than read past.
    #[test]
    fn a_wallpaper_page_that_lies_about_its_body_is_refused() {
        let mut out = [0u8; WINDOW_WALLPAPERS_REPLY_MAX];
        let n = encode_wallpapers_reply(
            &mut out,
            Ok((
                1,
                core::iter::once(WallpaperEntry {
                    category: b"TAIRiX",
                    file: b"a.jpg",
                }),
            )),
        );
        assert_eq!(
            decode_wallpapers_reply(&out[..n - 1]).err(),
            Some(Errno::LengthOutOfRange)
        );
        // A count above the catalog's own total cannot be part of it.
        put_u16(&mut out, WALLPAPERS_REPLY_COUNT_OFFSET, 2);
        assert_eq!(
            decode_wallpapers_reply(&out[..n]).err(),
            Some(Errno::LengthOutOfRange)
        );
    }

    #[test]
    fn a_render_conclusion_round_trips_and_refuses_a_frame_no_render_produced() {
        let concluded = WindowEvent::PreviewRendered {
            window_id: 3,
            subject: PreviewSubject::Screensaver(2),
            width: 144,
            height: 81,
            outcome: PreviewOutcome::Rendered,
        };
        let frame = concluded.to_le_bytes();
        assert_eq!(WindowEvent::from_bytes(&frame), Ok(concluded));

        for outcome in [PreviewOutcome::Refused, PreviewOutcome::Unavailable] {
            let answered = WindowEvent::PreviewRendered {
                window_id: 3,
                subject: PreviewSubject::Wallpaper(5),
                width: 144,
                height: 81,
                outcome,
            };
            assert_eq!(
                WindowEvent::from_bytes(&answered.to_le_bytes()),
                Ok(answered)
            );
        }

        for at in [PREVIEW_EVENT_SIZE_OFFSET, PREVIEW_EVENT_SIZE_OFFSET + 2] {
            let mut bad = frame;
            put_u16(&mut bad, at, 0);
            assert_eq!(
                WindowEvent::from_bytes(&bad),
                Err(Errno::LengthOutOfRange),
                "a zero side is a frame no accepted request produced"
            );
        }
        let mut bad = frame;
        bad[PREVIEW_EVENT_SUBJECT_OFFSET] = 9;
        assert_eq!(WindowEvent::from_bytes(&bad), Err(Errno::OutOfRange));
        for unknown in [0, 4] {
            let mut bad = frame;
            bad[PREVIEW_EVENT_OUTCOME_OFFSET] = unknown;
            assert_eq!(WindowEvent::from_bytes(&bad), Err(Errno::OutOfRange));
        }
        let mut bad = frame;
        bad[PREVIEW_EVENT_OUTCOME_OFFSET + 1] = 1;
        assert_eq!(
            WindowEvent::from_bytes(&bad),
            Err(Errno::BadMagic),
            "a dirty reserved tail is refused"
        );
    }

    #[test]
    fn a_tooltip_declaration_round_trips_and_empty_withdraws_it() {
        let region = sample_anchor();
        let stated = WindowRequest::SetTooltip {
            window_id: 3,
            region,
            text: TooltipText::new("Copy the selection").expect("a valid tip"),
        };
        assert_eq!(stated.wire_len(), SET_TOOLTIP_WIRE_LEN);
        assert_eq!(WindowRequest::from_bytes(&stated.frame()), Ok(stated));

        let withdrawn = WindowRequest::SetTooltip {
            window_id: 3,
            region,
            text: TooltipText::new("").expect("empty withdraws"),
        };
        assert_eq!(
            WindowRequest::from_bytes(&withdrawn.frame()),
            Ok(withdrawn),
            "empty text is the withdrawal, not a malformed declaration"
        );
        assert_ne!(&*stated.frame(), &*withdrawn.frame());
    }

    #[test]
    fn a_tooltip_frame_is_refused_when_it_is_not_exactly_its_own_length() {
        let request = WindowRequest::SetTooltip {
            window_id: 3,
            region: sample_anchor(),
            text: TooltipText::new("Copy").expect("a valid tip"),
        };
        let frame = request.frame();
        assert_eq!(
            WindowRequest::from_bytes(&frame.over_long(0)),
            Err(Errno::BadMagic),
            "a trailing byte is a field smuggled past the operation's end"
        );
        assert_eq!(
            WindowRequest::from_bytes(&frame.truncated()),
            Err(Errno::BufferTooSmall)
        );
    }

    #[test]
    fn a_tooltip_refuses_a_control_character_and_an_over_long_length() {
        assert_eq!(TooltipText::new("bad\u{7}"), Err(Errno::OutOfRange));
        assert_eq!(TooltipText::new("line\nbreak"), Err(Errno::OutOfRange));
        assert_eq!(
            TooltipText::new(&"t".repeat(TOOLTIP_TEXT_MAX + 1)),
            Err(Errno::LengthOutOfRange)
        );

        // And the decode re-checks: a length prefix past the field, and a
        // control character inside a well-sized one, are both refused.
        let base = WindowRequest::SetTooltip {
            window_id: 3,
            region: sample_anchor(),
            text: TooltipText::new("ok").expect("a valid tip"),
        }
        .frame();
        let mut long = base;
        long[SET_TOOLTIP_LEN_OFFSET] = u8::try_from(TOOLTIP_TEXT_MAX).expect("fits") + 1;
        assert_eq!(
            WindowRequest::from_bytes(&long),
            Err(Errno::LengthOutOfRange)
        );
        let mut control = base;
        control[SET_TOOLTIP_TEXT_OFFSET] = 0x07;
        assert_eq!(WindowRequest::from_bytes(&control), Err(Errno::OutOfRange));
    }

    #[test]
    fn a_tooltip_region_is_checked_at_its_far_edge_like_a_menu_anchor() {
        // The one region type, so the far-edge rule is the anchor's rule.
        assert!(WindowRegion::new(i32::MAX, 0, 1, 0).is_err());
        let frame = WindowRequest::SetTooltip {
            window_id: 3,
            region: sample_anchor(),
            text: TooltipText::new("ok").expect("a valid tip"),
        }
        .frame();
        let mut overflowing = frame;
        overflowing[SET_TOOLTIP_REGION_OFFSET..SET_TOOLTIP_REGION_OFFSET + 4]
            .copy_from_slice(&i32::MAX.to_le_bytes());
        overflowing[SET_TOOLTIP_REGION_OFFSET + 8..SET_TOOLTIP_REGION_OFFSET + 12]
            .copy_from_slice(&1u32.to_le_bytes());
        assert_eq!(
            WindowRequest::from_bytes(&overflowing),
            Err(Errno::LengthOutOfRange),
            "a region whose far edge is unrepresentable is refused at decode too"
        );
    }

    #[test]
    fn an_icon_bar_event_naming_a_window_is_refused() {
        // A window id on an application-scoped event is a second,
        // contradictory addressing of it, so it is refused rather than
        // silently ignored.
        let mut named = WindowEvent::AppBarDefault.to_le_bytes();
        named[8..16].copy_from_slice(&4u64.to_le_bytes());
        assert_eq!(WindowEvent::from_bytes(&named), Err(Errno::OutOfRange));

        // A zero item id names no row and is refused, never guessed at.
        let mut zero_item = WindowEvent::AppBarMenu {
            item: AppMenuItemId::new(3).expect("a valid id"),
            revision: 1,
        }
        .to_le_bytes();
        zero_item[16..18].copy_from_slice(&0u16.to_le_bytes());
        assert_eq!(WindowEvent::from_bytes(&zero_item), Err(Errno::OutOfRange));
    }

    /// An icon-bar answer's revision follows its row, and nothing may ride
    /// past it.
    #[test]
    fn an_icon_bar_answer_carries_its_revision_and_nothing_past_it() {
        let mut bytes = WindowEvent::AppBarEntered {
            item: AppMenuItemId::new(3).expect("a valid id"),
            revision: u32::MAX,
        }
        .to_le_bytes();
        assert_eq!(read_u32(&bytes, 18), u32::MAX);
        bytes[22] = 1;
        assert_eq!(WindowEvent::from_bytes(&bytes), Err(Errno::BadMagic));
    }

    #[test]
    fn a_scroll_carries_its_place_signed_units_and_modifiers_and_fails_closed() {
        let event = WindowEvent::Scrolled {
            window_id: 9,
            x: 31,
            y: 4_000,
            dx: -7,
            dy: 11,
            modifiers: Modifiers {
                ctrl: true,
                ..Modifiers::default()
            },
        };
        let bytes = event.to_le_bytes();
        assert_eq!(WindowEvent::from_bytes(&bytes), Ok(event));
        assert_eq!(read_u32(&bytes, 16), 31);
        assert_eq!(read_i32(&bytes, 28), 11);
        // The tail past the modifiers is reserved and must be zero.
        for at in SCROLLED_MODIFIERS_OFFSET + 2..WindowEvent::WIRE_LEN {
            let mut dirty = bytes;
            dirty[at] = 1;
            assert_eq!(WindowEvent::from_bytes(&dirty), Err(Errno::BadMagic));
        }
        // A modifier bit this version does not define is refused, not dropped.
        let mut unknown = bytes;
        unknown[SCROLLED_MODIFIERS_OFFSET + 1] = 0x80;
        assert_eq!(WindowEvent::from_bytes(&unknown), Err(Errno::OutOfRange));
    }

    #[test]
    fn a_pinch_carries_its_place_phase_scale_and_modifiers_and_fails_closed() {
        let event = WindowEvent::Pinch {
            window_id: 9,
            x: 31,
            y: 4_000,
            phase: PinchPhase::Begin,
            scale: crate::touch::PINCH_SCALE_ONE,
            modifiers: Modifiers {
                ctrl: true,
                ..Modifiers::default()
            },
        };
        let bytes = event.to_le_bytes();
        assert_eq!(WindowEvent::from_bytes(&bytes), Ok(event));
        for phase in [PinchPhase::Update, PinchPhase::End, PinchPhase::Cancel] {
            let step = WindowEvent::Pinch {
                window_id: 4,
                x: 0,
                y: u32::MAX,
                phase,
                scale: 1,
                modifiers: Modifiers {
                    alt: true,
                    ..Modifiers::default()
                },
            };
            assert_eq!(WindowEvent::from_bytes(&step.to_le_bytes()), Ok(step));
        }
        let refused = |at: usize, value: u8, why: Errno| {
            let mut forged = bytes;
            forged[at] = value;
            assert_eq!(WindowEvent::from_bytes(&forged), Err(why), "byte {at}");
        };
        refused(PINCH_PHASE_OFFSET, 0, Errno::OutOfRange);
        refused(PINCH_PHASE_OFFSET, 5, Errno::OutOfRange);
        refused(PINCH_PHASE_OFFSET + 1, 1, Errno::BadMagic);
        refused(PINCH_MODIFIERS_OFFSET + 1, 0x80, Errno::OutOfRange);
        for at in PINCH_MODIFIERS_OFFSET + 2..WindowEvent::WIRE_LEN {
            refused(at, 1, Errno::BadMagic);
        }
        // No spread at all is not a scale.
        let mut flat = bytes;
        flat[24..28].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(WindowEvent::from_bytes(&flat), Err(Errno::OutOfRange));
    }

    #[test]
    fn pick_events_fail_closed_on_a_zero_handle_a_dirty_tail_or_a_bad_flag() {
        // A "picked" event must carry a redeemable (non-zero) handle.
        for picked in [
            WindowEvent::FilePicked {
                window_id: 4,
                handle: 7,
                writable: false,
            },
            WindowEvent::SubtreePicked {
                window_id: 4,
                handle: 7,
                writable: false,
            },
        ] {
            let mut zero_handle = picked.to_le_bytes();
            zero_handle[16..24].copy_from_slice(&0u64.to_le_bytes());
            assert_eq!(
                WindowEvent::from_bytes(&zero_handle),
                Err(Errno::OutOfRange)
            );
            let mut dirty = picked.to_le_bytes();
            dirty[25] = 1;
            assert_eq!(WindowEvent::from_bytes(&dirty), Err(Errno::BadMagic));
        }
        // Reserved tails must be zero for both conclusions.
        let picked = WindowEvent::FilePicked {
            window_id: 4,
            handle: 7,
            writable: true,
        }
        .to_le_bytes();
        let mut dirty = picked;
        dirty[25] = 1;
        assert_eq!(WindowEvent::from_bytes(&dirty), Err(Errno::BadMagic));
        // The writable flag has one encoding per value.
        let mut unflagged = picked;
        unflagged[24] = 2;
        assert_eq!(WindowEvent::from_bytes(&unflagged), Err(Errno::OutOfRange));
        for bare in [
            WindowEvent::PickCancelled { window_id: 4 },
            WindowEvent::PathPicked { window_id: 4 },
        ] {
            let mut dirty = bare.to_le_bytes();
            dirty[16] = 1;
            assert_eq!(WindowEvent::from_bytes(&dirty), Err(Errno::BadMagic));
        }
    }

    #[test]
    fn a_documents_folder_answer_is_a_handle_or_a_named_refusal() {
        let refusals = [
            DocumentsRefusal::NotTheirs,
            DocumentsRefusal::NotAFolder,
            DocumentsRefusal::Unavailable,
        ];
        let answers = refusals
            .map(|refusal| WindowEvent::DocumentsFolderRefused { refusal })
            .into_iter()
            .chain([WindowEvent::DocumentsFolder { handle: u64::MAX }]);
        for event in answers {
            let frame = event.to_le_bytes();
            assert_eq!(event.window_id(), None, "the application's, no window's");
            assert_eq!(WindowEvent::from_bytes(&frame), Ok(event));
            let mut addressed = frame;
            addressed[8] = 4;
            assert_eq!(WindowEvent::from_bytes(&addressed), Err(Errno::OutOfRange));
        }
        let granted = WindowEvent::DocumentsFolder { handle: 7 }.to_le_bytes();
        let mut unredeemable = granted;
        unredeemable[16..24].fill(0);
        assert_eq!(
            WindowEvent::from_bytes(&unredeemable),
            Err(Errno::OutOfRange)
        );
        let mut dirty = granted;
        dirty[24] = 1;
        assert_eq!(WindowEvent::from_bytes(&dirty), Err(Errno::BadMagic));
        let refused = WindowEvent::DocumentsFolderRefused {
            refusal: DocumentsRefusal::Unavailable,
        }
        .to_le_bytes();
        for unknown in [0, 4, 0xFF] {
            let mut unnamed = refused;
            unnamed[16] = unknown;
            assert_eq!(WindowEvent::from_bytes(&unnamed), Err(Errno::OutOfRange));
        }
        let mut trailing = refused;
        trailing[17] = 1;
        assert_eq!(WindowEvent::from_bytes(&trailing), Err(Errno::BadMagic));
        let mut longer = WindowRequest::RequestDocumentsFolder.frame().to_vec();
        longer.push(0);
        assert!(
            WindowRequest::from_bytes(&longer).is_err(),
            "the header alone"
        );
    }

    #[test]
    fn event_decode_fails_closed_on_malformed_framing() {
        let good = WindowEvent::CloseRequested { window_id: 4 }.to_le_bytes();

        assert_eq!(
            WindowEvent::from_bytes(&good[..WindowEvent::WIRE_LEN - 1]),
            Err(Errno::BufferTooSmall)
        );
        let mut bad_magic = good;
        bad_magic[0] ^= 0xFF;
        assert_eq!(WindowEvent::from_bytes(&bad_magic), Err(Errno::BadMagic));
        let mut bad_version = good;
        bad_version[4] = 9;
        assert_eq!(
            WindowEvent::from_bytes(&bad_version),
            Err(Errno::AbiVersionUnsupported)
        );
        let mut bad_kind = good;
        bad_kind[6] = 99;
        assert_eq!(WindowEvent::from_bytes(&bad_kind), Err(Errno::OutOfRange));
        let mut zero_id = good;
        zero_id[8..16].copy_from_slice(&0u64.to_le_bytes());
        assert_eq!(WindowEvent::from_bytes(&zero_id), Err(Errno::OutOfRange));
    }

    #[test]
    fn event_decode_refuses_dirty_reserved_tails() {
        let mut focus = WindowEvent::Focus {
            window_id: 4,
            focused: true,
        }
        .to_le_bytes();
        focus[17] = 1;
        assert_eq!(WindowEvent::from_bytes(&focus), Err(Errno::BadMagic));
        let mut key = WindowEvent::Key {
            window_id: 4,
            key: sample_key(),
        }
        .to_le_bytes();
        key[WindowEvent::WIRE_LEN - 1] = 1;
        assert_eq!(WindowEvent::from_bytes(&key), Err(Errno::BadMagic));
        let mut pointer = WindowEvent::Pointer {
            window_id: 4,
            x: 1,
            y: 2,
            action: PointerAction::Moved,
            modifiers: Modifiers::default(),
            at_ns: 0,
        }
        .to_le_bytes();
        pointer[30] = 1;
        assert_eq!(WindowEvent::from_bytes(&pointer), Err(Errno::BadMagic));
        let mut close = WindowEvent::CloseRequested { window_id: 4 }.to_le_bytes();
        close[16] = 1;
        assert_eq!(WindowEvent::from_bytes(&close), Err(Errno::BadMagic));
        let mut alternate = WindowEvent::AlternateCloseRequested { window_id: 4 }.to_le_bytes();
        alternate[16] = 1;
        assert_eq!(WindowEvent::from_bytes(&alternate), Err(Errno::BadMagic));
        let mut redraw = WindowEvent::RedrawRequested { window_id: 4 }.to_le_bytes();
        redraw[WindowEvent::WIRE_LEN - 1] = 1;
        assert_eq!(WindowEvent::from_bytes(&redraw), Err(Errno::BadMagic));
    }

    #[test]
    fn event_decode_refuses_inconsistent_payloads() {
        // A focus flag outside {0, 1}.
        let mut focus = WindowEvent::Focus {
            window_id: 4,
            focused: true,
        }
        .to_le_bytes();
        focus[16] = 2;
        assert_eq!(WindowEvent::from_bytes(&focus), Err(Errno::OutOfRange));
        // A malformed embedded key record (bad key magic).
        let mut key = WindowEvent::Key {
            window_id: 4,
            key: sample_key(),
        }
        .to_le_bytes();
        key[16] ^= 0xFF;
        assert_eq!(WindowEvent::from_bytes(&key), Err(Errno::BadMagic));
        // A button on a move.
        let mut moved = WindowEvent::Pointer {
            window_id: 4,
            x: 1,
            y: 2,
            action: PointerAction::Moved,
            modifiers: Modifiers::default(),
            at_ns: 0,
        }
        .to_le_bytes();
        moved[26] = 1;
        assert_eq!(WindowEvent::from_bytes(&moved), Err(Errno::OutOfRange));
        // A button on a cancel, which ends every press the window held.
        let mut cancelled = WindowEvent::Pointer {
            window_id: 4,
            x: 1,
            y: 2,
            action: PointerAction::Cancelled,
            modifiers: Modifiers::default(),
            at_ns: 0,
        }
        .to_le_bytes();
        cancelled[26] = 1;
        assert_eq!(WindowEvent::from_bytes(&cancelled), Err(Errno::OutOfRange));
        // No button on a press, and an unknown pointer action.
        let mut pressed = WindowEvent::Pointer {
            window_id: 4,
            x: 1,
            y: 2,
            action: PointerAction::Pressed(PointerButtonCode::Primary),
            modifiers: Modifiers::default(),
            at_ns: 0,
        }
        .to_le_bytes();
        pressed[26] = 0;
        assert_eq!(WindowEvent::from_bytes(&pressed), Err(Errno::OutOfRange));
        let mut bad_action = WindowEvent::Pointer {
            window_id: 4,
            x: 1,
            y: 2,
            action: PointerAction::Moved,
            modifiers: Modifiers::default(),
            at_ns: 0,
        }
        .to_le_bytes();
        bad_action[24] = 9;
        assert_eq!(WindowEvent::from_bytes(&bad_action), Err(Errno::OutOfRange));
        // A modifier bit outside the defined mask.
        let mut bad_modifiers = WindowEvent::Pointer {
            window_id: 4,
            x: 1,
            y: 2,
            action: PointerAction::Moved,
            modifiers: Modifiers::default(),
            at_ns: 0,
        }
        .to_le_bytes();
        bad_modifiers[28] = 0x80;
        assert_eq!(
            WindowEvent::from_bytes(&bad_modifiers),
            Err(Errno::OutOfRange)
        );
    }

    fn layer_open(width_px: u32, height_px: u32) -> WindowRequest {
        WindowRequest::OpenLayer {
            window_id: super::object_id(4, 6),
            shm_handle: 0x2222,
            event_endpoint: 0x77,
            frame_count: 2,
            width_px,
            height_px,
            stride_bytes: width_px * 4,
            format: DisplayFormat::Bgra8888,
            x: -12,
            y: 340,
            depth: LayerDepth::Above,
        }
    }

    #[test]
    fn open_layer_round_trips_including_a_negative_origin() {
        let request = layer_open(128, 96);
        let frame = request.frame();
        assert_eq!(frame.len(), OPEN_LAYER_WIRE_LEN);
        assert_eq!(WindowRequest::from_bytes(&frame), Ok(request));
    }

    #[test]
    fn open_layer_refuses_a_surface_wider_or_taller_than_the_bound() {
        // The decoder knows no scale, so it refuses only what no scale could
        // admit, rather than clamping; the session holds the rest to the
        // logical bound at the live scale.
        let max = DESKTOP_LAYER_MAX_SIDE_PHYSICAL;
        assert!(WindowRequest::from_bytes(&layer_open(max, max).frame()).is_ok());
        assert_eq!(
            WindowRequest::from_bytes(&layer_open(max + 1, max).frame()),
            Err(Errno::LengthOutOfRange)
        );
        assert_eq!(
            WindowRequest::from_bytes(&layer_open(max, max + 1).frame()),
            Err(Errno::LengthOutOfRange)
        );
    }

    /// A companion within the logical bound is drawn larger than it in
    /// physical pixels at a larger UI scale, and the wire carries it.
    #[test]
    fn open_layer_carries_a_surface_within_the_bound_at_a_larger_scale() {
        let at_150 = DESKTOP_LAYER_MAX_SIDE_LOGICAL * 3 / 2;
        assert!(at_150 > DESKTOP_LAYER_MAX_SIDE_LOGICAL);
        assert!(WindowRequest::from_bytes(&layer_open(at_150, at_150).frame()).is_ok());
    }

    #[test]
    fn open_layer_refuses_a_reserved_event_endpoint() {
        let WindowRequest::OpenLayer {
            window_id,
            shm_handle,
            frame_count,
            width_px,
            height_px,
            stride_bytes,
            format,
            x,
            y,
            depth,
            ..
        } = layer_open(64, 64)
        else {
            unreachable!("constructed as OpenLayer")
        };
        let hijack = WindowRequest::OpenLayer {
            window_id,
            shm_handle,
            event_endpoint: SEATMGR_ENDPOINT,
            frame_count,
            width_px,
            height_px,
            stride_bytes,
            format,
            x,
            y,
            depth,
        };
        assert_eq!(
            WindowRequest::from_bytes(&hijack.frame()),
            Err(Errno::OutOfRange)
        );
    }

    #[test]
    fn open_layer_refuses_a_depth_outside_the_closed_set() {
        let mut frame = layer_open(64, 64).frame();
        frame[LAYER_OPEN_DEPTH] = 2;
        assert_eq!(WindowRequest::from_bytes(&frame), Err(Errno::OutOfRange));
    }

    #[test]
    fn place_layer_round_trips_both_depths() {
        for depth in [LayerDepth::Below, LayerDepth::Above] {
            let request = WindowRequest::PlaceLayer {
                window_id: 9,
                x: -1,
                y: i32::MAX,
                depth,
            };
            let frame = request.frame();
            assert_eq!(frame.len(), PLACE_LAYER_WIRE_LEN);
            assert_eq!(WindowRequest::from_bytes(&frame), Ok(request));
        }
    }

    #[test]
    fn place_and_take_terrain_refuse_a_zero_window_id() {
        let mut frame = WindowRequest::PlaceLayer {
            window_id: 9,
            x: 0,
            y: 0,
            depth: LayerDepth::Below,
        }
        .frame();
        frame[8..16].fill(0);
        assert_eq!(WindowRequest::from_bytes(&frame), Err(Errno::OutOfRange));

        let mut frame = WindowRequest::TakeTerrain { window_id: 9 }.frame();
        frame[8..16].fill(0);
        assert_eq!(WindowRequest::from_bytes(&frame), Err(Errno::OutOfRange));
    }

    #[test]
    fn place_layer_refuses_a_depth_outside_the_closed_set() {
        let mut frame = WindowRequest::PlaceLayer {
            window_id: 3,
            x: 0,
            y: 0,
            depth: LayerDepth::Below,
        }
        .frame();
        frame[LAYER_PLACE_DEPTH] = 0xFF;
        assert_eq!(WindowRequest::from_bytes(&frame), Err(Errno::OutOfRange));
    }

    #[test]
    fn take_terrain_round_trips() {
        let request = WindowRequest::TakeTerrain { window_id: 4 };
        let frame = request.frame();
        assert_eq!(frame.len(), WINDOW_ID_WIRE_LEN);
        assert_eq!(WindowRequest::from_bytes(&frame), Ok(request));
    }

    #[test]
    fn layer_requests_refuse_a_short_or_over_long_frame() {
        for request in [
            layer_open(64, 64),
            WindowRequest::PlaceLayer {
                window_id: 1,
                x: 0,
                y: 0,
                depth: LayerDepth::Below,
            },
            WindowRequest::TakeTerrain { window_id: 1 },
        ] {
            let frame = request.frame();
            assert_eq!(
                WindowRequest::from_bytes(&frame.truncated()),
                Err(Errno::BufferTooSmall)
            );
            // A byte past the operation's own end is a smuggled field,
            // however innocuous its value.
            assert_eq!(
                WindowRequest::from_bytes(&frame.over_long(0)),
                Err(Errno::BadMagic)
            );
        }
    }

    #[test]
    fn terrain_and_pointer_events_round_trip() {
        for event in [
            WindowEvent::TerrainChanged {
                window_id: 7,
                generation: u64::MAX,
            },
            WindowEvent::LayerPointer {
                window_id: 7,
                x: -640,
                y: 480,
            },
        ] {
            assert_eq!(WindowEvent::from_bytes(&event.to_le_bytes()), Ok(event));
        }
    }

    /// A frame's fate round-trips, and names a present the window made, so a
    /// serial of nought, a flag that is neither, and anything in the reserved
    /// tail are refused.
    #[test]
    fn a_frame_presented_event_round_trips_and_refuses_a_zero_serial_a_bad_flag_and_a_dirty_tail() {
        for event in [
            WindowEvent::FramePresented {
                window_id: 4,
                serial: u64::MAX,
                at_ns: 1_234_567,
                shown: true,
            },
            WindowEvent::FramePresented {
                window_id: 4,
                serial: 1,
                at_ns: 0,
                shown: false,
            },
        ] {
            assert_eq!(WindowEvent::from_bytes(&event.to_le_bytes()), Ok(event));
        }
        let good = WindowEvent::FramePresented {
            window_id: 4,
            serial: 9,
            at_ns: 77,
            shown: true,
        }
        .to_le_bytes();
        let mut zero_serial = good;
        zero_serial[16..24].copy_from_slice(&0u64.to_le_bytes());
        assert_eq!(
            WindowEvent::from_bytes(&zero_serial),
            Err(Errno::OutOfRange)
        );
        let mut bad_flag = good;
        bad_flag[32] = 2;
        assert_eq!(WindowEvent::from_bytes(&bad_flag), Err(Errno::OutOfRange));
        for at in 33..WindowEvent::WIRE_LEN {
            let mut dirty = good;
            dirty[at] = 1;
            assert_eq!(
                WindowEvent::from_bytes(&dirty),
                Err(Errno::BadMagic),
                "byte {at}"
            );
        }
    }

    #[test]
    fn layer_events_refuse_a_dirty_reserved_tail_and_a_zero_window() {
        let mut frame = WindowEvent::LayerPointer {
            window_id: 7,
            x: 1,
            y: 2,
        }
        .to_le_bytes();
        frame[24] = 1;
        assert_eq!(WindowEvent::from_bytes(&frame), Err(Errno::BadMagic));

        let mut frame = WindowEvent::TerrainChanged {
            window_id: 7,
            generation: 1,
        }
        .to_le_bytes();
        frame[8..16].fill(0);
        assert_eq!(WindowEvent::from_bytes(&frame), Err(Errno::OutOfRange));
    }

    #[test]
    fn a_terrain_page_round_trips_and_keeps_its_back_to_front_order() {
        let plates = [
            TerrainPlate {
                x: 0,
                y: 0,
                width_px: 100,
                height_px: 50,
            },
            TerrainPlate {
                x: -5,
                y: 12,
                width_px: 640,
                height_px: 480,
            },
        ];
        let mut frame = [0u8; WINDOW_TERRAIN_REPLY_MAX];
        let len = encode_terrain_reply(&plates, &mut frame).expect("a two-plate answer");
        let mut out = [TerrainPlate {
            x: 0,
            y: 0,
            width_px: 1,
            height_px: 1,
        }; DESKTOP_LAYER_MAX_PLATES as usize];
        assert_eq!(
            decode_terrain_reply(&frame[..len], &mut out),
            Ok(&plates[..])
        );
    }

    #[test]
    fn an_empty_terrain_page_is_a_valid_answer() {
        let mut frame = [0u8; WINDOW_TERRAIN_REPLY_MAX];
        let len = encode_terrain_reply(&[], &mut frame).expect("a bare desktop");
        let mut out = [TerrainPlate {
            x: 0,
            y: 0,
            width_px: 1,
            height_px: 1,
        }; DESKTOP_LAYER_MAX_PLATES as usize];
        assert_eq!(decode_terrain_reply(&frame[..len], &mut out), Ok(&[][..]));
    }

    #[test]
    fn a_full_terrain_page_fits_the_declared_maximum() {
        let plate = TerrainPlate {
            x: 1,
            y: 2,
            width_px: 3,
            height_px: 4,
        };
        let plates = [plate; DESKTOP_LAYER_MAX_PLATES as usize];
        let mut frame = [0u8; WINDOW_TERRAIN_REPLY_MAX];
        let len = encode_terrain_reply(&plates, &mut frame).expect("a full page");
        assert_eq!(len, WINDOW_TERRAIN_REPLY_MAX);
    }

    #[test]
    fn encoding_more_plates_than_the_bound_is_refused() {
        let plate = TerrainPlate {
            x: 0,
            y: 0,
            width_px: 1,
            height_px: 1,
        };
        let plates = [plate; DESKTOP_LAYER_MAX_PLATES as usize + 1];
        let mut frame = [0u8; WINDOW_TERRAIN_REPLY_MAX + TerrainPlate::WIRE_LEN];
        assert_eq!(
            encode_terrain_reply(&plates, &mut frame),
            Err(Errno::LengthOutOfRange)
        );
    }

    #[test]
    fn a_plate_naming_no_area_refuses_the_whole_page() {
        let plates = [TerrainPlate {
            x: 0,
            y: 0,
            width_px: 10,
            height_px: 10,
        }];
        let mut frame = [0u8; WINDOW_TERRAIN_REPLY_MAX];
        let len = encode_terrain_reply(&plates, &mut frame).expect("one plate");
        // Zero the plate's width in place: a rectangle with no area is
        // refused, never skipped.
        put_i32(&mut frame, 8 + 8, 0);
        let mut out = [TerrainPlate {
            x: 0,
            y: 0,
            width_px: 1,
            height_px: 1,
        }; DESKTOP_LAYER_MAX_PLATES as usize];
        assert_eq!(
            decode_terrain_reply(&frame[..len], &mut out),
            Err(Errno::LengthOutOfRange)
        );
    }

    #[test]
    fn a_refusal_reaches_the_caller_rather_than_an_empty_page() {
        let frame = crate::reply::encode_status_reply(Err(Errno::PermissionDenied));
        let mut out = [TerrainPlate {
            x: 0,
            y: 0,
            width_px: 1,
            height_px: 1,
        }; DESKTOP_LAYER_MAX_PLATES as usize];
        assert_eq!(
            decode_terrain_reply(&frame, &mut out),
            Err(Errno::PermissionDenied)
        );
    }

    #[test]
    fn a_window_is_off_show_once_minimised_or_released_and_back_once_shown() {
        let window_id = 4;
        for hidden in [
            WindowEvent::Minimized { window_id },
            WindowEvent::ContentReleased { window_id },
            WindowEvent::Shown {
                window_id,
                shown: false,
            },
        ] {
            assert_eq!(hidden.on_show(), Some(false), "{hidden:?}");
        }
        for shown in [
            WindowEvent::Focus {
                window_id,
                focused: true,
            },
            WindowEvent::RedrawRequested { window_id },
            WindowEvent::Resized {
                window_id,
                width_px: 20,
                height_px: 10,
                state: WindowSizeState::Restored,
            },
            WindowEvent::Shown {
                window_id,
                shown: true,
            },
        ] {
            assert_eq!(shown.on_show(), Some(true), "{shown:?}");
        }
        for neither in [
            WindowEvent::Focus {
                window_id,
                focused: false,
            },
            WindowEvent::CloseRequested { window_id },
        ] {
            assert_eq!(neither.on_show(), None, "{neither:?}");
        }
    }
}
