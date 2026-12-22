//! Assembling a desktop icon set from on-disk SVG assets.
//!
//! An icon *set* is one SVG asset per [`IconKind`] (the SVG-first asset rule). The on-disk assets live under `/System/Graphics` and are
//! untrusted input: reading the bytes needs a filesystem
//! capability and is the userland desktop's job, so this crate takes the bytes
//! through an injected [`IconAssetSource`] seam — the same pattern the default
//! apps use for their VFS/shell channels — and stays `no_std` with no path of
//! its own to `/System/Graphics`.
//!
//! [`IconSet`] decodes the asset for each kind once and remembers it. A kind
//! whose asset is absent, malformed, or outside the supported SVG subset has
//! no stored icon and falls back to the [`builtin_icon`] glyph at draw time — so the set is **total**:
//! every kind always produces a glyph. An SVG asset carries its own per-layer
//! colours, so [`IconSet::icon`] tints only the built-in fallback, never an
//! authored asset.

use tairix_raster::Color;

use crate::glyph::{builtin_icon, IconKind};
use crate::vector::VectorIcon;

/// Every icon kind a set can provide an asset for.
///
/// A fixed table so a loader iterates the closed [`IconKind`] vocabulary
/// without inventing a second list of kinds.
pub const ICON_KINDS: [IconKind; core::mem::variant_count::<IconKind>()] = [
    IconKind::Network,
    IconKind::Volume,
    IconKind::Battery,
    IconKind::Bell,
    IconKind::Folder,
    IconKind::FolderOpen,
    IconKind::File,
    IconKind::AppBundle,
    IconKind::Text,
    IconKind::Image,
    IconKind::Archive,
    IconKind::Executable,
    IconKind::NavBack,
    IconKind::NavForward,
    IconKind::NavUp,
    IconKind::Refresh,
    IconKind::ViewToggle,
    IconKind::Sort,
    IconKind::NewFolder,
    IconKind::Generic,
    IconKind::Trash,
    IconKind::EmptyTrash,
    IconKind::Library,
    IconKind::User,
    IconKind::ServiceBundle,
    IconKind::TextHtml,
    IconKind::TextRust,
    IconKind::TextJava,
    IconKind::ShellScript,
    IconKind::Pdf,
    IconKind::ImagePng,
    IconKind::ImageJpeg,
    IconKind::ImageGif,
    IconKind::ImageSvg,
    IconKind::ImageSprite,
    IconKind::Disk,
    IconKind::DiskHard,
    IconKind::DiskSolidState,
    IconKind::DiskUsb,
    IconKind::Pause,
    IconKind::Resume,
    IconKind::FolderFilled,
    IconKind::ZoomIn,
    IconKind::ZoomOut,
    IconKind::ZoomFit,
    IconKind::ZoomActual,
    IconKind::RotateRight,
    IconKind::RotateLeft,
    IconKind::Mirror,
    IconKind::Info,
    IconKind::Settings,
    IconKind::Appearance,
    IconKind::Wallpaper,
    IconKind::Display,
    IconKind::LockScreen,
    IconKind::Screensaver,
    IconKind::Power,
    IconKind::Bluetooth,
    IconKind::Sound,
    IconKind::Notifications,
    IconKind::Keyboard,
    IconKind::Mouse,
    IconKind::Trackpad,
    IconKind::Touchscreen,
    IconKind::Printer,
    IconKind::Accessibility,
    IconKind::Language,
    IconKind::Sharing,
    IconKind::Users,
    IconKind::Storage,
    IconKind::Networking,
    IconKind::About,
    IconKind::Startup,
    IconKind::Caching,
    IconKind::DateTime,
    IconKind::Ethernet,
    IconKind::WiFi,
    IconKind::Dns,
    IconKind::TcpIp,
    IconKind::Theme,
    IconKind::ToolSelect,
    IconKind::ToolPencil,
    IconKind::ToolBrush,
    IconKind::ToolSpray,
    IconKind::ToolEraser,
    IconKind::ToolFill,
    IconKind::ToolEyedropper,
    IconKind::ToolLine,
    IconKind::ToolRectangle,
    IconKind::ToolEllipse,
    IconKind::PixelGrid,
    IconKind::ToolGradient,
    IconKind::ToolClone,
    IconKind::ToolText,
    IconKind::ToolPolygon,
    IconKind::ToolCrop,
    IconKind::ToolHand,
    IconKind::ToolZoom,
    IconKind::FolderBack,
    IconKind::FolderFront,
    IconKind::Audio,
    IconKind::Video,
    IconKind::SkipPrevious,
    IconKind::SkipNext,
    IconKind::Shuffle,
    IconKind::Repeat,
    IconKind::RepeatOne,
    IconKind::Microphone,
    IconKind::VolumeMuted,
    IconKind::NetworkOffline,
    IconKind::SoundDevices,
    IconKind::SoundEffects,
    IconKind::Computer,
    IconKind::Laptop,
    IconKind::Server,
    IconKind::Router,
    IconKind::NetworkSwitch,
    IconKind::Phone,
    IconKind::Nas,
    IconKind::IotDevice,
    IconKind::DeviceUnknown,
    IconKind::Subnet,
    IconKind::OsLinux,
    IconKind::OsWindows,
    IconKind::OsApple,
    IconKind::OsAndroid,
    IconKind::DiskNvme,
    IconKind::DiskSdCard,
    IconKind::DiskExternal,
    IconKind::AlertError,
    IconKind::AlertWarning,
    IconKind::AlertInformation,
    IconKind::AlertQuestion,
    IconKind::Open,
    IconKind::OpenWith,
    IconKind::NewWindow,
    IconKind::NewDocument,
    IconKind::Save,
    IconKind::SaveAs,
    IconKind::Close,
    IconKind::Quit,
    IconKind::Properties,
    IconKind::Page,
    IconKind::Edit,
    IconKind::Visible,
    IconKind::Hidden,
    IconKind::Cut,
    IconKind::Copy,
    IconKind::Paste,
    IconKind::SelectAll,
    IconKind::SelectNone,
    IconKind::Rename,
    IconKind::Duplicate,
    IconKind::Delete,
    IconKind::Remove,
    IconKind::Clear,
    IconKind::Undo,
    IconKind::Redo,
    IconKind::Indent,
    IconKind::Outdent,
    IconKind::Comment,
    IconKind::Overwrite,
    IconKind::Search,
    IconKind::Replace,
    IconKind::FindNext,
    IconKind::FindPrevious,
    IconKind::GoTo,
    IconKind::Problem,
    IconKind::ViewText,
    IconKind::ViewHex,
    IconKind::ViewData,
    IconKind::ViewCode,
    IconKind::Syntax,
    IconKind::TabWidth,
    IconKind::LineEndings,
    IconKind::FitWidth,
    IconKind::TextLarger,
    IconKind::TextSmaller,
    IconKind::TextActual,
    IconKind::RotateHalf,
    IconKind::FlipVertical,
    IconKind::Grid,
    IconKind::Panes,
    IconKind::ResetPanes,
    IconKind::Layout,
    IconKind::LargeIcons,
    IconKind::SmallIcons,
    IconKind::ListView,
    IconKind::SortByName,
    IconKind::SortByKind,
    IconKind::SortBySize,
    IconKind::Calendar,
    IconKind::ArrangeLeft,
    IconKind::ArrangeRight,
    IconKind::Shortcut,
    IconKind::Home,
    IconKind::MoveUp,
    IconKind::MoveDown,
    IconKind::Layers,
    IconKind::LayerNew,
    IconKind::LayerAbove,
    IconKind::LayerBelow,
    IconKind::LayerRaise,
    IconKind::LayerLower,
    IconKind::MergeDown,
    IconKind::Flatten,
    IconKind::Resize,
    IconKind::CanvasSize,
    IconKind::Invert,
    IconKind::ColourModel,
    IconKind::MaskAdd,
    IconKind::MaskRemove,
    IconKind::PutDown,
    IconKind::ColourPrimary,
    IconKind::ColourSecondary,
    IconKind::ColourSwap,
    IconKind::ColourReset,
    IconKind::Sliders,
    IconKind::Brightness,
    IconKind::Droplet,
    IconKind::ColourBalance,
    IconKind::Levels,
    IconKind::Curves,
    IconKind::WhiteBalance,
    IconKind::Posterise,
    IconKind::Threshold,
    IconKind::Desaturate,
    IconKind::Blur,
    IconKind::Sharpen,
    IconKind::Pixelate,
    IconKind::Noise,
    IconKind::FindEdges,
    IconKind::Pages,
    IconKind::Toolbox,
    IconKind::Activity,
    IconKind::Terminal,
    IconKind::LogOut,
    IconKind::Restart,
    IconKind::SwitchTo,
    IconKind::Gauge,
    IconKind::Logs,
    IconKind::ForceQuit,
    IconKind::RepeatOff,
    IconKind::Loudness,
    IconKind::Flag,
    IconKind::LevelEasy,
    IconKind::LevelMedium,
    IconKind::LevelHard,
    IconKind::DoorOpen,
    IconKind::Star,
    IconKind::Shield,
    IconKind::SortAscending,
    IconKind::SortDescending,
    IconKind::SortByHealth,
    IconKind::Driver,
    IconKind::Manifest,
    IconKind::ApplicationProgram,
    IconKind::CommandProgram,
    IconKind::ElfExecutable,
    IconKind::WasmModule,
    IconKind::DiskOptical,
    IconKind::BoardFan,
    IconKind::DiskFloppy,
    IconKind::RiscOsProgram,
    IconKind::RiscOsUtility,
    IconKind::RiscOsModule,
    IconKind::BasicProgram,
    IconKind::Drawing,
    IconKind::WindowTemplate,
    IconKind::Font,
    IconKind::PostScript,
    IconKind::PrintData,
    IconKind::Palette,
    IconKind::RiscOsObey,
    IconKind::RiscOsData,
    IconKind::RiscOsCommand,
    IconKind::RiscOsDesktop,
    IconKind::RiscOsSquash,
    IconKind::ArchiveZip,
    IconKind::ArchiveTar,
    IconKind::ArchiveGzip,
    IconKind::ArchiveBzip2,
    IconKind::ArchiveXz,
    IconKind::ArchiveZstd,
    IconKind::Archive7z,
    IconKind::ArchiveRar,
    IconKind::JavaArchive,
    IconKind::ArchiveSpark,
    IconKind::ArchiveArcFs,
    IconKind::TextCsv,
    IconKind::TextMakefile,
    IconKind::FileManager,
    IconKind::PopOut,
    IconKind::CaptureScreen,
    IconKind::CaptureWindow,
    IconKind::CaptureArea,
    IconKind::RecordScreen,
    IconKind::RecordWindow,
    IconKind::RecordArea,
    IconKind::StopRecording,
    IconKind::ChannelMixer,
    IconKind::Median,
    IconKind::Emboss,
    IconKind::Group,
    IconKind::Ungroup,
    IconKind::Unlock,
    IconKind::Union,
    IconKind::Difference,
    IconKind::Intersection,
    IconKind::Exclusion,
    IconKind::Nodes,
    IconKind::StrokeOutline,
    IconKind::ToolPen,
    IconKind::Wireframe,
    IconKind::Magnet,
    IconKind::Ruler,
    IconKind::Divide,
    IconKind::Outset,
    IconKind::Inset,
    IconKind::Simplify,
    IconKind::ReverseDirection,
    IconKind::Clip,
    IconKind::ReleaseClip,
    IconKind::SharingServices,
    IconKind::FileSharing,
    IconKind::NetworkShares,
    IconKind::WifiSignalWeak,
    IconKind::WifiSignalFair,
    IconKind::WifiSignalGood,
    IconKind::WifiOff,
    IconKind::WifiJoining,
    IconKind::Secured,
    IconKind::WifiDisconnected,
];

/// A source of on-disk SVG icon assets, one per [`IconKind`].
///
/// The desktop implements this over the filesystem (reading
/// `/System/Graphics`), tests over an in-memory table. The seam keeps the
/// asset bytes — and the capability needed to read them — out of this
/// `no_std` library.
pub trait IconAssetSource {
    /// The SVG bytes of the asset for `kind`, or `None` when the set provides
    /// no asset for that kind (so the built-in glyph is used).
    fn asset(&self, kind: IconKind) -> Option<&[u8]>;
}

/// A resolved icon set: the decoded SVG glyph for each [`IconKind`] that the
/// source supplied, with a built-in fallback for the rest.
///
/// Stored as one slot per kind, indexed by [`IconKind::index`], so every kind
/// always resolves and [`icon`](Self::icon) is total — and adding a kind is a
/// new [`ICON_KINDS`] entry, never a new field here.
#[derive(Clone, Debug, PartialEq)]
pub struct IconSet {
    icons: [Option<VectorIcon>; ICON_KINDS.len()],
}

impl IconSet {
    /// The all-built-in set: every kind falls back to its [`builtin_icon`]
    /// glyph, so the desktop has a complete icon set before any on-disk asset
    /// is loaded. Swapping a loaded set in later is
    /// [`from_assets`](Self::from_assets).
    #[must_use]
    pub const fn builtin() -> Self {
        Self {
            icons: [const { None }; ICON_KINDS.len()],
        }
    }

    /// Build an icon set from an [`IconAssetSource`], decoding each kind's SVG
    /// asset once. A kind whose asset is missing, malformed, or outside the
    /// supported subset is left unset and falls back to its built-in glyph in
    /// [`icon`](Self::icon).
    #[must_use]
    pub fn from_assets<S: IconAssetSource + ?Sized>(
        source: &S,
        fonts: &mut dyn tairix_svg::font::FontProvider,
    ) -> Self {
        let mut set = Self::builtin();
        for kind in ICON_KINDS {
            set.icons[kind.index()] = decoded(source, kind, fonts);
        }
        set
    }

    /// The icon for `kind`: the loaded SVG asset if the set supplied one, else
    /// the built-in glyph tinted with `tint`.
    ///
    /// Total — every kind always produces a glyph. The `tint` colours only a
    /// built-in fallback; an authored SVG asset keeps its own colours.
    #[must_use]
    pub fn icon(&self, kind: IconKind, tint: Color) -> VectorIcon {
        self.loaded(kind)
            .cloned()
            .unwrap_or_else(|| builtin_icon(kind, tint))
    }

    /// Whether `kind` resolved to an authored SVG asset (rather than the
    /// built-in fallback).
    #[must_use]
    pub fn is_loaded(&self, kind: IconKind) -> bool {
        self.loaded(kind).is_some()
    }

    /// The decoded SVG icon stored for `kind`, if any.
    fn loaded(&self, kind: IconKind) -> Option<&VectorIcon> {
        self.icons[kind.index()].as_ref()
    }
}

impl Default for IconSet {
    /// The all-built-in set (see [`builtin`](Self::builtin)).
    fn default() -> Self {
        Self::builtin()
    }
}

/// Decode the asset for `kind`, or `None` when the source has no asset for it
/// or the bytes do not decode (so the built-in glyph is used).
fn decoded<S: IconAssetSource + ?Sized>(
    source: &S,
    kind: IconKind,
    fonts: &mut dyn tairix_svg::font::FontProvider,
) -> Option<VectorIcon> {
    source
        .asset(kind)
        .and_then(|bytes| crate::svg::decode(bytes, fonts).ok())
}
