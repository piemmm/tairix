//! The Storage pane: one card per mounted volume not withheld from the
//! reader, read-only.
//!
//! Unlike every other composed pane, this one has no fixed table of
//! settables behind it — its cards are the volumes the machine turns out to
//! have, so they are built from the mount table at runtime and there is
//! nothing to write. Mounting and unmounting are the file manager's and
//! `mount`'s; a second route to them here would be two ways to do one thing.
//!
//! Every figure is derived by the one shared volume view model
//! (`tairix_procinfo::volume`), which the Switchboard's storage page and
//! `df` read too, so a volume cannot be half full on one surface and nearly
//! full on another. Nothing is derived here.
//!
//! A volume whose format tracks no capacity gets no track and no invented
//! percentage: its card says so in the row where the reading would have
//! been.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use alloc::borrow::Cow;
use alloc::format;

use tairix_abi::blkio::BlkMedium;
use tairix_abi::driver::filesystem::MountFlags;
use tairix_abi::netshare_ipc::ShareSource;
use tairix_abi::sysinfo::{MountAvailability, MountRecord, VolumeClass};
use tairix_controls::{
    stack, FieldControl, FieldGroup, FieldLayout, FieldRow, MeterValue, MetricInstrument,
    MetricTile, PressureKind, ProgressValue, StatusPill,
};
use tairix_geometry::{to_i32, Rect, Region, Scale};
use tairix_icon::{disk_icon, IconArtwork, IconRequest};
use tairix_procinfo::{
    field_lossy, medium_name, mount_name, source_kept, source_text, standing_name,
    volume_health_name, VolumeBytes,
};
use tairix_raster::Surface;
use tairix_theme::{SignalRole, Theme};
use tairix_util::size::{format_binary, SIZE_TEXT_MAX};
use tairix_util::utf8::shown;

use crate::sharing::LOOKING;

/// The label of the capacity reading: the tile's own, and the row that
/// states its absence.
const CAPACITY: &str = "Capacity";
/// The label of the mount-point row.
const MOUNTED_AT: &str = "Mounted at";
/// The label of the filesystem row.
const FILESYSTEM: &str = "Filesystem";
/// The label of the backing-device row.
const DEVICE: &str = "Device";
/// The label of the storage-medium row.
const MEDIUM: &str = "Medium";
/// The label of the availability row, spelled so it cannot be read as the
/// available *bytes* the capacity card reports.
const AVAILABILITY: &str = "Availability";

/// Every label a storage card draws, which is the pane's whole contribution
/// to the search index.
///
/// The registry's row reads this rather than restating it, so a term that
/// reaches this pane always reaches a row it actually shows.
pub(crate) const VOLUME_FACTS: &[&str] = &[
    CAPACITY,
    MOUNTED_AT,
    FILESYSTEM,
    DEVICE,
    MEDIUM,
    AVAILABILITY,
];

/// What a field states when the mount table reports nothing for it.
const NOT_REPORTED: &str = "not reported";

/// The caption of the plate saying where the reading of the volumes stands,
/// while that is not simply the list.
const VOLUMES_CAPTION: &str = "VOLUMES";
/// The row that plate holds.
const VOLUMES_LABEL: &str = "Mounted volumes";

/// One mounted volume, as this pane reads it.
///
/// Decoded from the wire record at the edge of the program, so the pane
/// itself holds owned text and the shell never touches a transport. The
/// decode is here rather than in the `Run` binary because the host build
/// compiles that binary's stub and never its body, so logic living there is
/// logic nothing tests. Every text is held as the desktop shows a name from
/// elsewhere, since whoever mounted the volume spelled it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VolumeReading {
    /// What the volume is called, as every surface names it
    /// (`tairix_procinfo::mount_name`).
    name: String,
    /// Where it is mounted.
    target: String,
    /// The driver serving it.
    fstype: String,
    /// Its backing device, which may be nothing at all for a synthetic
    /// mount, ending `…` where the table cut it.
    source: String,
    /// The share a network volume is, read from its source; `None` for any
    /// other volume.
    share: Option<ShareName>,
    /// Whether it is its owner's alone.
    private: bool,
    /// The medium it sits on, or `None` where the mount has no block
    /// backing or the table did not classify it.
    medium: Option<BlkMedium>,
    /// Whether it is still answering.
    availability: MountAvailability,
    /// What it holds, or `None` where the format tracks no fixed capacity.
    bytes: Option<VolumeBytes>,
    /// What kind of volume it is.
    class: VolumeClass,
    /// Whether it is mounted read-only.
    read_only: bool,
}

impl VolumeReading {
    /// What `record` says about its volume; `None` for one
    /// [withheld](MountRecord::is_withheld) from this user, whose details are
    /// another user's and whose card would state absences that are not.
    #[must_use]
    pub fn of(record: &MountRecord) -> Option<Self> {
        if record.is_withheld() {
            return None;
        }
        Some(Self {
            name: mount_name(record),
            target: field_lossy(record.target_bytes()),
            fstype: field_lossy(record.fstype_bytes()),
            source: source_text(record),
            share: ShareName::of(record),
            private: record.private(),
            medium: record.medium(),
            availability: record.availability(),
            bytes: VolumeBytes::of(&record.usage()),
            class: record.class(),
            read_only: record.flags().contains(MountFlags::READ_ONLY),
        })
    }

    /// What the volume is called.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Where it is mounted.
    #[must_use]
    pub fn target(&self) -> &str {
        &self.target
    }

    /// What kind of volume it is.
    #[must_use]
    pub const fn class(&self) -> VolumeClass {
        self.class
    }

    /// Whether it is mounted read-only.
    #[must_use]
    pub const fn read_only(&self) -> bool {
        self.read_only
    }

    /// Whether it is still answering.
    #[must_use]
    pub const fn availability(&self) -> MountAvailability {
        self.availability
    }

    /// The share it is, if it is a network volume.
    #[must_use]
    pub const fn share(&self) -> Option<&ShareName> {
        self.share.as_ref()
    }

    /// Whether it is its owner's alone.
    #[must_use]
    pub const fn private(&self) -> bool {
        self.private
    }
}

/// A field's text, or the stated absence of one.
///
/// A blank slot would read as a reading of nothing, which is exactly the
/// fabrication this surface exists to avoid.
fn reading(text: &str) -> FieldControl {
    if text.is_empty() {
        return FieldControl::Unmeasured(String::from(NOT_REPORTED));
    }
    FieldControl::Reading(String::from(text))
}

/// A network volume's share and host, read from the table's spelling of its
/// source and each then shown, so the parse sees what the table holds.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShareName {
    /// The share's own name, ending `…` where the table cut the source.
    pub share: String,
    /// The host it is on, or nothing where the table cut the source before
    /// its share began.
    pub host: String,
}

impl ShareName {
    /// The share `record`'s volume is, or `None` for one that is not on the
    /// network.
    fn of(record: &MountRecord) -> Option<Self> {
        if record.class() != VolumeClass::Network {
            return None;
        }
        let spelled = String::from_utf8_lossy(source_kept(record));
        let ellipsis = if record.source_cut() { "…" } else { "" };
        // A cut prefix still names its host, and the start of its share.
        Some(match ShareSource::parse(&spelled) {
            Some(source) => {
                let host = format!("{}", source.host);
                Self {
                    share: format!("{}{ellipsis}", shown(source.share)),
                    host: match shown(&host) {
                        Cow::Owned(shown) => shown,
                        Cow::Borrowed(_) => host,
                    },
                }
            }
            None => Self {
                share: format!("{}{ellipsis}", shown(&spelled)),
                host: String::new(),
            },
        })
    }
}

/// The plate saying where the reading of the volumes stands: `control` on its
/// one row, and why, where it is not simply on its way.
fn status_plate(control: FieldControl, why: Option<&str>) -> Box<FieldGroup> {
    let row = FieldRow::new(VOLUMES_LABEL, control);
    let row = match why {
        Some(why) => row.with_description(why),
        None => row,
    };
    Box::new(FieldGroup::new(VOLUMES_CAPTION, alloc::vec![row]))
}

/// One volume's card: the plate of facts it is identified by, and the
/// capacity reading beneath it.
///
/// Both plates are one scrolled unit, so a volume's capacity can never be
/// on screen without the volume it belongs to.
struct VolumeCard {
    /// The volume's facts, captioned with its name and badged with its
    /// banded health.
    facts: FieldGroup,
    /// Its capacity, or `None` where the format tracks none — in which case
    /// the facts carry the stated absence instead of a bar of nothing.
    capacity: Option<MetricTile>,
}

impl VolumeCard {
    /// The card `volume` draws.
    fn of(volume: &VolumeReading) -> Self {
        let health = volume.availability.health();
        let mut rows = alloc::vec![
            FieldRow::new(MOUNTED_AT, reading(&volume.target)),
            FieldRow::new(FILESYSTEM, reading(&volume.fstype)),
            FieldRow::new(DEVICE, reading(&volume.source)),
            FieldRow::new(MEDIUM, reading(medium_name(volume.medium))),
            FieldRow::new(
                AVAILABILITY,
                reading(standing_name(volume.availability, volume.class))
            ),
        ];
        if volume.bytes.is_none() {
            rows.push(FieldRow::new(
                CAPACITY,
                FieldControl::Unmeasured(String::from("this format tracks no fixed capacity")),
            ));
        }
        Self {
            facts: FieldGroup::new(volume.name.clone(), rows).with_badge(
                StatusPill::new(volume_health_name(health))
                    .with_tone(SignalRole::for_volume_health(health)),
            ),
            capacity: volume
                .bytes
                .map(|bytes| capacity_tile(bytes, volume.medium)),
        }
    }

    /// The height the whole card needs at `width`, which its facts' wrapped
    /// descriptions depend on.
    fn measured_height(&self, width: u32, scale: Scale, theme: &Theme) -> u32 {
        let column = self.facts.slot_column(width, scale, theme);
        let facts = self.facts.measured_height(width, column, scale, theme);
        match &self.capacity {
            Some(tile) => facts
                .saturating_add(stack::gap(scale, theme))
                .saturating_add(tile.measured_height(scale, theme)),
            None => facts,
        }
    }

    /// Draw the card into `surface` filling `bounds`.
    fn render(
        &self,
        surface: &mut Surface,
        bounds: Rect,
        scale: Scale,
        theme: &Theme,
        artwork: &mut dyn IconArtwork,
    ) {
        let column = self.facts.slot_column(bounds.width, scale, theme);
        let facts_h = self
            .facts
            .measured_height(bounds.width, column, scale, theme);
        let plate = Rect::new(bounds.left(), bounds.top(), bounds.width, facts_h);
        self.facts
            .render(surface, FieldLayout::new(plate, column), scale, theme);
        let Some(tile) = &self.capacity else {
            return;
        };
        let below = facts_h.saturating_add(stack::gap(scale, theme));
        let Some(height) = bounds.height.checked_sub(below) else {
            return;
        };
        let rect = Rect::new(
            bounds.left(),
            bounds.top().saturating_add(to_i32(below)),
            bounds.width,
            height,
        );
        // Resolved at the side the tile actually draws it at, so what the
        // cache holds is what appears.
        let picture = tile.icon().and_then(|kind| {
            artwork.artwork(IconRequest::kind(kind), tile.icon_side(rect, scale, theme))
        });
        tile.render(surface, rect, scale, theme, picture);
    }
}

/// The capacity card for a volume whose format reports one: how much of the
/// medium is gone, what is left, and the track showing the share.
///
/// The share is of the whole medium, which is what a capacity bar means — a
/// `df`-style `Use%` asks a different question and divides by what a caller
/// may allocate, so the two are never each other's default.
fn capacity_tile(bytes: VolumeBytes, medium: Option<BlkMedium>) -> MetricTile {
    let mut used = [0u8; SIZE_TEXT_MAX];
    let mut total = [0u8; SIZE_TEXT_MAX];
    let mut available = [0u8; SIZE_TEXT_MAX];
    let value = alloc::format!(
        "{} of {}",
        format_binary(bytes.used(), &mut used),
        format_binary(bytes.total, &mut total)
    );
    let track = MeterValue::Measured(ProgressValue::new(bytes.used_permille()));
    MetricTile::new(CAPACITY, value, PressureKind::Disk)
        .with_icon(disk_icon(medium))
        .with_detail(alloc::format!(
            "{} available",
            format_binary(bytes.available, &mut available)
        ))
        .with_instrument(MetricInstrument::Track(track))
}

/// The Storage pane's body: one card per mounted volume not withheld from the
/// reader, beneath a plate saying where the reading stands while the list is
/// on its way, could not be read, or could not be read again.
///
/// Read-only throughout, so it routes no input: the pane's keyboard is its
/// scrollbar's, exactly as a pane that states an absence. A walk that failed
/// is asked for again on its own schedule.
pub struct Readings {
    /// Boxed: drawn only while the list is not simply shown.
    status: Option<Box<FieldGroup>>,
    cards: Vec<VolumeCard>,
}

impl Readings {
    /// What the pane draws of `volumes`, as a walk last read them to its end,
    /// `None` while none has, and `refused` whether the latest walk failed.
    #[must_use]
    pub fn new(volumes: Option<&[VolumeReading]>, refused: bool) -> Self {
        let status = match (volumes, refused) {
            (None, false) => Some(status_plate(
                FieldControl::Unmeasured(String::from(LOOKING)),
                None,
            )),
            (None, true) => Some(status_plate(
                FieldControl::Unmeasured(String::from("not read")),
                Some("The list of mounted volumes could not be read. It is asked for again shortly."),
            )),
            (Some(_), true) => Some(status_plate(
                FieldControl::Unmeasured(String::from("as last read")),
                Some("The list could not be refreshed, so the volumes below are as it was last read."),
            )),
            (Some(_), false) => None,
        };
        Self {
            status,
            cards: volumes
                .unwrap_or_default()
                .iter()
                .map(VolumeCard::of)
                .collect(),
        }
    }

    /// How many volumes are shown.
    #[must_use]
    pub fn len(&self) -> usize {
        self.cards.len()
    }

    /// Whether the machine reported no mounted volume at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.cards.is_empty()
    }

    /// The physical height the column needs, stacked `width` pixels wide.
    #[must_use]
    pub fn measured_height(&self, width: u32, scale: Scale, theme: &Theme) -> u32 {
        let plate = stack::plate_width(width, scale, theme);
        stack::height(
            (0..self.plates()).map(|index| self.plate_height(index, plate, scale, theme)),
            scale,
            theme,
        )
    }

    /// How many plates the column stacks: the status plate, then the cards.
    fn plates(&self) -> usize {
        usize::from(self.status.is_some()) + self.cards.len()
    }

    /// The card plate `index` of the column is, `None` for the status plate.
    fn card_at(&self, index: usize) -> Option<usize> {
        index.checked_sub(usize::from(self.status.is_some()))
    }

    /// The height plate `index` needs at `plate` wide.
    fn plate_height(&self, index: usize, plate: u32, scale: Scale, theme: &Theme) -> u32 {
        match (self.card_at(index), &self.status) {
            (Some(card), _) => self
                .cards
                .get(card)
                .map_or(0, |card| card.measured_height(plate, scale, theme)),
            (None, Some(status)) => {
                let column = status.slot_column(plate, scale, theme);
                status.measured_height(plate, column, scale, theme)
            }
            (None, None) => 0,
        }
    }

    /// Take `new` in place of `old`, the readings the cards were drawn from,
    /// where only what some cards state moved, reporting into `drew` where
    /// each moved card is placed down `bounds`; `false`, changing nothing,
    /// where a volume came or went or a card would change height, which lays
    /// the column out again.
    pub(crate) fn restate(
        &mut self,
        (old, new): (&[VolumeReading], &[VolumeReading]),
        bounds: Rect,
        (scale, theme): (Scale, &Theme),
        drew: &mut Region,
    ) -> bool {
        if self.status.is_some() || old.len() != self.cards.len() || new.len() != self.cards.len() {
            return false;
        }
        let plate = stack::plate_width(bounds.width, scale, theme);
        let mut moved = Vec::new();
        for (index, (was, now)) in old.iter().zip(new).enumerate() {
            if was == now {
                continue;
            }
            let card = VolumeCard::of(now);
            let height = |card: &VolumeCard| card.measured_height(plate, scale, theme);
            if self.cards.get(index).map(height) != Some(height(&card)) {
                return false;
            }
            moved.push((index, card));
        }
        if moved.is_empty() {
            return true;
        }
        let placed = self.placed(bounds, scale, theme);
        for (index, card) in moved {
            if let (Some(slot), Some(&(_, rect))) = (self.cards.get_mut(index), placed.get(index)) {
                *slot = card;
                drew.add(rect);
            }
        }
        true
    }

    /// Draw the column into `surface` stacked down `bounds`.
    pub fn render(
        &self,
        surface: &mut Surface,
        bounds: Rect,
        scale: Scale,
        theme: &Theme,
        artwork: &mut dyn IconArtwork,
    ) {
        for (index, rect) in self.stacked(bounds, scale, theme) {
            match (self.card_at(index), &self.status) {
                (Some(card), _) => {
                    if let Some(card) = self.cards.get(card) {
                        card.render(surface, rect, scale, theme, artwork);
                    }
                }
                (None, Some(status)) => {
                    let column = status.slot_column(rect.width, scale, theme);
                    status.render(surface, FieldLayout::new(rect, column), scale, theme);
                }
                (None, None) => {}
            }
        }
    }

    /// Where each plate of the column is placed down `bounds`, at its natural
    /// size.
    fn stacked(&self, bounds: Rect, scale: Scale, theme: &Theme) -> Vec<(usize, Rect)> {
        let plate = stack::plate_width(bounds.width, scale, theme);
        stack::place(bounds, self.plates(), scale, theme, |index| {
            self.plate_height(index, plate, scale, theme)
        })
    }

    /// Where each card is placed down `bounds`, indexed by card.
    fn placed(&self, bounds: Rect, scale: Scale, theme: &Theme) -> Vec<(usize, Rect)> {
        self.stacked(bounds, scale, theme)
            .into_iter()
            .filter_map(|(index, rect)| Some((self.card_at(index)?, rect)))
            .collect()
    }

    /// The rows of the plate saying where the reading stands, for a test.
    #[cfg(test)]
    pub(crate) fn status_rows(&self) -> Option<&[FieldRow]> {
        Some(self.status.as_ref()?.rows())
    }

    /// Where each card is placed down `bounds`, for a test that asks what a
    /// column lays out.
    #[cfg(test)]
    pub(crate) fn placed_for_test(
        &self,
        bounds: Rect,
        scale: Scale,
        theme: &Theme,
    ) -> Vec<(usize, Rect)> {
        self.placed(bounds, scale, theme)
    }

    /// The caption of card `index`, for a test that asks what a volume's
    /// plate is headed with.
    #[cfg(test)]
    pub(crate) fn caption(&self, index: usize) -> Option<&str> {
        Some(self.cards.get(index)?.facts.caption())
    }

    /// The rows of card `index`, for a test that asks what a volume states.
    #[cfg(test)]
    pub(crate) fn rows(&self, index: usize) -> Option<&[FieldRow]> {
        Some(self.cards.get(index)?.facts.rows())
    }

    /// Card `index`'s health capsule.
    #[cfg(test)]
    pub(crate) fn pill(&self, index: usize) -> Option<&StatusPill> {
        self.cards.get(index)?.facts.badge()
    }

    /// Card `index`'s capacity tile, or `None` where the volume reports no
    /// capacity.
    #[cfg(test)]
    pub(crate) fn capacity(&self, index: usize) -> Option<&MetricTile> {
        self.cards.get(index)?.capacity.as_ref()
    }
}
