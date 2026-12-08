//! A staged file's runs held against a plain byte model through writes,
//! overwrites and truncations, read back through an attachment's staging
//! file as the driver reads one.

extern crate std;

use alloc::vec;
use alloc::vec::Vec;

use tairix_abi::volume::ARCHIVE_STAGING;
use tairix_fuzzseed::Prng;

use super::{Archived, Check, Coding, Cursors, Indexed, Lead, MemberPlace, Staged, Sum};
use crate::region::Regions;
use crate::step::Mark;
use crate::test_support::{budget, budget_of, MemoryAttachment};

/// The runs are ordered, apart, of some length, within the file, and none
/// carries straight on from the one before in both the file and the
/// staging file, which a write would have merged.
fn assert_runs_in_shape(staged: &Staged) {
    let mut end = 0;
    let mut last: Option<(u64, u64, u64)> = None;
    for (&start, run) in &staged.runs {
        assert!(run.len > 0);
        assert!(start >= end, "runs overlap");
        assert!(start + run.len <= staged.len, "a run past the file's end");
        if let Some((last_start, last_at, last_len)) = last {
            assert!(
                !(last_start + last_len == start && last_at + last_len == run.at),
                "a write carrying straight on was not merged"
            );
        }
        last = Some((start, run.at, run.len));
        end = start + run.len;
    }
}

#[test]
fn staged_runs_read_back_exactly_what_a_byte_model_holds() {
    let attachment = MemoryAttachment::new(b"", true, b"archive.zip");
    let regions = Regions::new(attachment.access(), 0);
    let mut rng = Prng::new(0x5ea7_ed00);
    for _ in 0..40 {
        let mut staged = Staged::default();
        let mut model: Vec<u8> = Vec::new();
        let mut staging_end = 0u64;
        for _ in 0..60 {
            if rng.below(5) == 0 {
                let len = rng.below(3000);
                staged.truncate(len as u64);
                model.resize(len, 0);
            } else {
                let offset = rng.below(2500);
                let len = 1 + rng.below(700);
                let bytes: Vec<u8> = (0..len).map(|_| rng.next_u8()).collect();
                regions.write(ARCHIVE_STAGING, staging_end, &bytes).unwrap();
                staged
                    .wrote(offset as u64, len as u64, staging_end)
                    .unwrap();
                staging_end += len as u64;
                if model.len() < offset + len {
                    model.resize(offset + len, 0);
                }
                model[offset..offset + len].copy_from_slice(&bytes);
            }
            assert_eq!(staged.len, model.len() as u64);
            assert_runs_in_shape(&staged);
            let mut read = vec![0xAAu8; model.len() + 16];
            let got = staged.read(&regions, 0, &mut read).unwrap();
            assert_eq!(&read[..got], &model[..]);
            let from = rng.below(model.len() + 1);
            let mut piece = [0xAAu8; 37];
            let got = staged.read(&regions, from as u64, &mut piece).unwrap();
            assert_eq!(
                &piece[..got],
                &model[from..(from + piece.len()).min(model.len())]
            );
        }
    }
}

#[test]
fn a_write_that_carries_straight_on_lengthens_its_run() {
    let mut staged = Staged::default();
    staged.wrote(0, 10, 100).unwrap();
    staged.wrote(10, 5, 110).unwrap();
    assert_eq!(staged.runs.len(), 1);
    // The same place in the file, but elsewhere in the staging file.
    staged.wrote(15, 5, 500).unwrap();
    assert_eq!(staged.runs.len(), 2);
    assert_eq!(
        staged.wrote(u64::MAX, 2, 0),
        Err(tairix_abi::DriverError::LengthOutOfRange)
    );
}

/// An attachment's access, its archive's reads counted: the bytes, and the
/// lowest offset read.
struct Counted {
    inner: crate::test_support::MemoryAccess,
    bytes: core::cell::Cell<u64>,
    lowest: core::cell::Cell<u64>,
}

impl Counted {
    fn of(archive: &[u8]) -> Self {
        Self {
            inner: MemoryAttachment::new(archive, false, b"archive.zip").access(),
            bytes: core::cell::Cell::new(0),
            lowest: core::cell::Cell::new(u64::MAX),
        }
    }

    /// The archive bytes read, and the lowest offset read, since last asked.
    fn taken(&self) -> (u64, u64) {
        (self.bytes.replace(0), self.lowest.replace(u64::MAX))
    }
}

impl tairix_fsserve::VolumeAccess for &Counted {
    fn read(&self, lba: u64, buf: &mut [u8]) -> Result<(), tairix_abi::Errno> {
        self.inner.read(lba, buf)
    }

    fn write(&self, lba: u64, buf: &[u8]) -> Result<(), tairix_abi::Errno> {
        self.inner.write(lba, buf)
    }

    fn ctl(
        &self,
        ctl: &tairix_abi::volume::VolumeCtl,
    ) -> Result<Option<tairix_abi::volume::VolumeInfo>, tairix_abi::Errno> {
        self.inner.ctl(ctl)
    }

    fn region_read(
        &self,
        region: u8,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize, tairix_abi::Errno> {
        let got = self.inner.region_read(region, offset, buf)?;
        if region == tairix_abi::volume::ARCHIVE_REGION {
            self.bytes.set(self.bytes.get() + got as u64);
            self.lowest.set(self.lowest.get().min(offset));
        }
        Ok(got)
    }

    fn region_write(&self, region: u8, offset: u64, buf: &[u8]) -> Result<(), tairix_abi::Errno> {
        self.inner.region_write(region, offset, buf)
    }
}

/// `plain`, packed whole as one member's bytes from the archive's start,
/// its check `check`.
fn member(plain: &[u8], coding: fn(&[u8]) -> (Coding, Vec<u8>), check: u32) -> (Archived, Vec<u8>) {
    let (coding, packed) = coding(plain);
    let archived = Archived {
        at: 0,
        lead: Lead::None,
        len: plain.len() as u64,
        coding,
        check: Check::Crc32(check),
    };
    (archived, packed)
}

fn deflated(plain: &[u8]) -> (Coding, Vec<u8>) {
    let packed = tairix_test_archive_image::deflate(plain).unwrap();
    let coding = Coding::Deflate {
        packed: packed.len() as u64,
    };
    (coding, packed)
}

fn bzipped(plain: &[u8]) -> (Coding, Vec<u8>) {
    let packed = tairix_test_archive_image::bzip2(plain, 1).unwrap();
    let coding = Coding::Bzip2 {
        packed: packed.len() as u64,
    };
    (coding, packed)
}

/// Read `len` bytes at `at` of the member `archived` through `cursors`.
fn read_at(
    cursors: &mut Cursors,
    regions: &Regions<&Counted>,
    archived: &Archived,
    (at, len): (u64, usize),
) -> Result<Vec<u8>, tairix_abi::DriverError> {
    let mut buf = vec![0u8; len];
    let got = cursors.read(regions, (7, 1), archived, at, &mut buf)?;
    buf.truncate(got);
    Ok(buf)
}

/// Read `member` from its end first, so every place is noted, then at
/// offsets back and forth: each read is the member's bytes there, and none
/// decodes from further back than the place before it — less than a third
/// of the archive for a member four of the decoder's spans long.
fn reads_anywhere_from_its_places(plain: &[u8], coding: fn(&[u8]) -> (Coding, Vec<u8>)) {
    let (archived, packed) = member(plain, coding, tairix_crc32::checksum(plain));
    let access = Counted::of(&packed);
    let regions = Regions::new(&access, packed.len() as u64);
    let mut cursors = Cursors::new(budget());
    let end = plain.len() as u64;
    assert_eq!(
        read_at(&mut cursors, &regions, &archived, (end - 100, 100)).unwrap(),
        &plain[plain.len() - 100..]
    );
    access.taken();
    let mut rng = Prng::new(0x0ff5_e7ed);
    for _ in 0..24 {
        let at = rng.below(plain.len() - 4096);
        let got = read_at(&mut cursors, &regions, &archived, (at as u64, 4096)).unwrap();
        assert_eq!(got, &plain[at..at + 4096], "at {at}");
        let (bytes, _) = access.taken();
        assert!(
            bytes < packed.len() as u64 / 3,
            "a read at {at} decoded {bytes} of {} archive bytes",
            packed.len()
        );
    }
}

#[test]
fn a_long_deflated_member_reads_anywhere_from_the_block_starts_it_passed() {
    reads_anywhere_from_its_places(&crate::test_support::prose(16 << 20), deflated);
}

#[test]
fn a_long_bzip2_member_reads_anywhere_from_its_blocks() {
    reads_anywhere_from_its_places(&crate::test_support::prose(3 << 20), bzipped);
}

#[test]
fn a_read_resumed_from_a_place_is_held_to_the_members_check_at_its_end() {
    let plain = crate::test_support::prose(12 << 20);
    let sum = tairix_crc32::checksum(&plain);
    let end = plain.len() as u64;
    for (check, holds) in [(sum, true), (sum ^ 1, false)] {
        let (archived, packed) = member(&plain, deflated, check);
        let access = Counted::of(&packed);
        let regions = Regions::new(&access, packed.len() as u64);
        let mut cursors = Cursors::new(budget());
        // Through to the end once, noting every place.
        let whole = read_at(&mut cursors, &regions, &archived, (0, plain.len()));
        assert_eq!(whole.is_ok(), holds);
        // Then to the end again, from the place nearest before it.
        access.taken();
        let tail = read_at(&mut cursors, &regions, &archived, (end - 10, 10));
        let (_, lowest) = access.taken();
        assert!(lowest > 0, "the tail resumed from a place");
        match tail {
            Ok(tail) => {
                assert!(holds, "a member failing its check is refused at its end");
                assert_eq!(tail, &plain[plain.len() - 10..]);
            }
            Err(why) => {
                assert!(!holds, "a member holding its check reads to its end");
                assert_eq!(why, tairix_abi::DriverError::MediumError);
            }
        }
        // Short of its end a member is read however its check comes out.
        let middle = read_at(&mut cursors, &regions, &archived, (end / 2, 10)).unwrap();
        assert_eq!(middle, &plain[plain.len() / 2..plain.len() / 2 + 10]);
    }
}

/// The places the indexes `cursors` keeps hold beyond their members'
/// starts, in the order the indexes were made.
fn held(cursors: &Cursors) -> Vec<usize> {
    cursors.indexes.iter().map(Indexed::held).collect()
}

/// Note `place` of the member whose places are kept at `at`.
fn note(cursors: &mut Cursors, at: usize, place: MemberPlace) {
    let budget = cursors.budget();
    budget.note(&mut cursors.indexes, at, place);
}

/// A bzip2 block's place, `decoded` bytes into its member.
fn block(decoded: u64) -> MemberPlace {
    MemberPlace {
        decoded,
        sum: Sum::None,
        from: Some(Mark::Bzip2 {
            bit: decoded * 8,
            level: 1,
        }),
    }
}

/// What the cursors' places take.
fn bytes(cursors: &Cursors) -> usize {
    cursors
        .indexes
        .iter()
        .map(|indexed| indexed.places.bytes())
        .sum()
}

#[test]
fn places_across_members_are_held_to_the_archives_share_thinning_the_fullest_first() {
    const PLACE: usize = core::mem::size_of::<MemberPlace>();
    // Room for 16000 places: two lists of 8192 do not fit, one of 8192 and
    // two of 4096 do not either.
    let mut cursors = Cursors::new(budget_of(16 * 16_000 * PLACE));
    assert_eq!(cursors.budget().ceiling(), 16_000 * PLACE);
    let bzip2 = coded(Coding::Bzip2 { packed: 1 });
    let first = cursors.indexed((1, 0), &bzip2, 1).unwrap();
    let second = cursors.indexed((2, 0), &bzip2, 2).unwrap();
    for decoded in 1..=5000 {
        note(&mut cursors, first, block(decoded));
    }
    assert_eq!(held(&cursors), [5000, 0]);
    // The fuller member is the one read last, so it is not for being the
    // one read longest ago that it gives way.
    assert_eq!(cursors.indexed((1, 0), &bzip2, 3), Some(first));
    for decoded in 1..=4096 {
        note(&mut cursors, second, block(decoded * 1000));
        assert!(bytes(&cursors) <= cursors.budget().ceiling());
    }
    assert_eq!(held(&cursors), [2500, 4096], "the fullest gave way first");
    for decoded in 4097..=12_000 {
        note(&mut cursors, second, block(decoded * 1000));
        assert!(bytes(&cursors) <= cursors.budget().ceiling());
    }
    let [one, two] = held(&cursors)[..] else {
        panic!("two indexes")
    };
    assert!(
        one > 0 && two > 0,
        "each member keeps a share: {one}, {two}"
    );
    assert!(
        cursors.indexes[first].places.nearest(2999).unwrap().decoded > 0,
        "the places left still lead into the member"
    );
}

/// Pressure that takes derived state leaves each member its start and no
/// decoder, and a read once it passes resumes from places again.
#[test]
fn pressure_lets_every_place_and_decoder_go_until_it_passes() {
    static GAUGE: tairix_reclaim::ReportedPressure = tairix_reclaim::ReportedPressure::unknown();
    GAUGE.report(tairix_reclaim::PressureBand::Normal);
    let plain = crate::test_support::prose(9 << 20);
    let (archived, packed) = member(&plain, deflated, tairix_crc32::checksum(&plain));
    let access = Counted::of(&packed);
    let regions = Regions::new(&access, packed.len() as u64);
    let budget = crate::places::PlaceBudget::new(tairix_fsserve::WritebackBudget {
        backing: 1 << 30,
        gauge: &GAUGE,
    });
    let mut cursors = Cursors::new(budget);
    let mut buf = vec![0u8; 4096];
    let end = plain.len() as u64 - 4096;
    assert_eq!(
        cursors.read(&regions, (7, 1), &archived, end, &mut buf),
        Ok(4096)
    );
    assert!(held(&cursors)[0] > 0, "the read noted places");
    assert_eq!(cursors.slots.len(), 1);
    cursors.relieve();
    assert!(held(&cursors)[0] > 0, "nothing given back unpressed");
    GAUGE.report(tairix_reclaim::PressureBand::Moderate);
    cursors.relieve();
    assert_eq!(held(&cursors), [0], "only the member's start is kept");
    assert!(cursors.slots.is_empty(), "and no decoder");
    assert_eq!(
        bytes(&cursors),
        core::mem::size_of::<MemberPlace>(),
        "the start's room alone"
    );
    // A read under the pressure decodes from the start, copying no window
    // for a place it could not keep.
    assert_eq!(
        cursors.read(&regions, (7, 1), &archived, 0, &mut buf),
        Ok(4096)
    );
    let (read, metering) = tairix_fuzzseed::meter::metered(|| {
        cursors.read(&regions, (7, 1), &archived, end, &mut buf)
    });
    assert_eq!(read, Ok(4096));
    assert_eq!(&buf[..], &plain[plain.len() - 4096..]);
    assert_eq!(metering.allocations, 0, "no place was taken");
    assert_eq!(held(&cursors), [0]);
    GAUGE.report(tairix_reclaim::PressureBand::Normal);
    cursors.relieve();
    cursors.slots.clear();
    assert_eq!(
        cursors.read(&regions, (7, 1), &archived, 0, &mut buf),
        Ok(4096)
    );
    assert_eq!(
        cursors.read(&regions, (7, 1), &archived, end, &mut buf),
        Ok(4096)
    );
    assert!(
        held(&cursors)[0] > 0,
        "places are noted again once it passes"
    );
}

#[test]
fn an_arc_member_has_no_places_and_a_forgotten_member_none_left() {
    let arc = Archived {
        at: 0,
        lead: Lead::None,
        len: 10,
        coding: Coding::Arc {
            packed: 10,
            skip: 0,
            method: tairix_compress::arc::Method::Packed,
        },
        check: Check::None,
    };
    let mut cursors = Cursors::new(budget());
    assert_eq!(cursors.indexed((1, 0), &arc, 1), None);
    let deflate = Archived {
        coding: Coding::Deflate { packed: 1 },
        ..arc
    };
    assert!(cursors.indexed((1, 0), &deflate, 2).is_some());
    cursors.forget(1);
    assert!(cursors.indexes.is_empty());
}

#[test]
fn a_member_read_in_turn_with_others_keeps_its_cursor() {
    // Members shorter than a span, so a lost cursor is a decode from the start.
    let plain = crate::test_support::prose(1 << 20);
    let (archived, packed) = member(&plain, deflated, tairix_crc32::checksum(&plain));
    let access = Counted::of(&packed);
    let regions = Regions::new(&access, packed.len() as u64);
    let mut cursors = Cursors::new(budget());
    let chunk = 64 << 10;
    let read = |cursors: &mut Cursors, node: u64, at: usize| {
        let mut buf = vec![0u8; chunk];
        let got = cursors
            .read(&regions, (node, 1), &archived, at as u64, &mut buf)
            .unwrap();
        assert_eq!(&buf[..got], &plain[at..at + chunk]);
    };
    for node in 1..=super::CURSORS as u64 {
        read(&mut cursors, node, 0);
    }
    read(&mut cursors, 1, chunk);
    // One more member takes the slot of the one read longest ago: not the
    // first, read again since.
    read(&mut cursors, 99, 0);
    access.taken();
    read(&mut cursors, 1, 2 * chunk);
    let (bytes, lowest) = access.taken();
    assert!(
        lowest > 0 && bytes < packed.len() as u64 / 4,
        "the first member's cursor carried on: {bytes} bytes read from {lowest}"
    );
}

fn coded(coding: Coding) -> Archived {
    Archived {
        at: 0,
        lead: Lead::None,
        len: u64::MAX,
        coding,
        check: Check::None,
    }
}

/// Places noted for one coding resume nothing of a member of another read
/// under the same key, as one link's read after another's is: the index is
/// made afresh for the coding read.
#[test]
fn an_index_of_another_coding_under_a_members_key_is_made_afresh() {
    let mut cursors = Cursors::new(budget());
    let bzip2 = coded(Coding::Bzip2 { packed: 1 });
    let at = cursors.indexed((0, 0), &bzip2, 1).unwrap();
    for block in 1..=10 {
        let place = MemberPlace {
            decoded: block * 1000,
            sum: Sum::None,
            from: Some(Mark::Bzip2 {
                bit: block * 8000,
                level: 1,
            }),
        };
        note(&mut cursors, at, place);
    }
    let deflate = coded(Coding::Deflate { packed: 1 });
    let again = cursors.indexed((0, 0), &deflate, 2).unwrap();
    assert_eq!(cursors.indexes.len(), 1, "made in the old one's place");
    assert!(cursors.indexes[again].windowed);
    assert_eq!(cursors.indexes[again].held(), 0, "none of the bzip2 places");
}

/// A member holding places outlives any number of members holding none:
/// room is made by dropping an index that holds nothing first.
#[test]
fn an_index_holding_places_outlasts_those_holding_none() {
    let mut cursors = Cursors::new(budget());
    let bzip2 = coded(Coding::Bzip2 { packed: 1 });
    let disc = cursors.indexed((1, 0), &bzip2, 1).unwrap();
    let place = MemberPlace {
        decoded: 5000,
        sum: Sum::None,
        from: Some(Mark::Bzip2 {
            bit: 40_000,
            level: 1,
        }),
    };
    note(&mut cursors, disc, place);
    for (n, node) in (2..2 + 2 * super::INDEXED as u64).enumerate() {
        cursors.indexed((node, 0), &bzip2, 2 + n as u64).unwrap();
    }
    assert!(
        cursors
            .indexes
            .iter()
            .any(|indexed| indexed.node == 1 && indexed.held() == 1),
        "the member with a place kept it"
    );
}

/// A place the heap has no room to note is not noted, and the read it was
/// noted for goes on, its cursor with it.
#[test]
fn a_place_without_room_fails_no_read() {
    let plain = crate::test_support::prose(9 << 20);
    let (archived, packed) = member(&plain, deflated, tairix_crc32::checksum(&plain));
    let access = Counted::of(&packed);
    let regions = Regions::new(&access, packed.len() as u64);
    let mut cursors = Cursors::new(budget());
    let mut buf = vec![0u8; 4096];
    // The cursor made with room, its read on to the end made with none.
    assert_eq!(
        cursors.read(&regions, (7, 1), &archived, 0, &mut buf),
        Ok(4096)
    );
    let at = plain.len() as u64 - 4096;
    let got = tairix_fuzzseed::meter::refusing_after(0, || {
        cursors.read(&regions, (7, 1), &archived, at, &mut buf)
    });
    assert_eq!(got, Ok(4096));
    assert_eq!(&buf[..], &plain[plain.len() - 4096..]);
    assert_eq!(held(&cursors), [0], "no place was noted");
    assert_eq!(cursors.slots.len(), 1, "the cursor read on");
}
