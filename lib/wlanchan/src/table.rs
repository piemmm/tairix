//! The BSSes a radio has heard, as the wireless service pages them.
//!
//! The table is bounded by the channel's own [`BSS_TABLE_MAX`], so a flood
//! of forged beacons can never grow the driver: when it is full the BSS
//! heard longest ago gives way. A BSS heard again replaces its own entry.
//! Entries keep the order they were first heard in, so a walk paging through
//! the table neither skips nor repeats one.

use alloc::vec::Vec;

use tairix_abi::driver::net::MacAddress;
use tairix_abi::driver::wlan_channel::{BssRecord, ResultsWriter, BSS_TABLE_MAX, MAX_BSS_IES};
use tairix_abi::time::{NANOS_PER_MILLI, NANOS_PER_SEC_U64};
use tairix_abi::wlan::Channel;
use tairix_abi::Errno;

/// How long a BSS not heard again stays in the table.
pub const BSS_MAX_AGE_NS: u64 = 120 * NANOS_PER_SEC_U64;

struct Entry {
    bssid: MacAddress,
    channel: Channel,
    signal_dbm: i8,
    beacon_interval: u16,
    capability: u16,
    heard_ns: u64,
    ies: Vec<u8>,
}

/// The BSSes a radio has heard.
#[derive(Default)]
pub struct BssTable {
    entries: Vec<Entry>,
}

impl BssTable {
    /// Record `record` heard at `now_ns`, replacing what was held for its
    /// BSS; when the table is full, the BSS heard longest ago gives way.
    ///
    /// # Errors
    ///
    /// [`Errno::LengthOutOfRange`] for elements past [`MAX_BSS_IES`]: the
    /// record is not taken.
    pub fn heard(&mut self, record: &BssRecord<'_>, now_ns: u64) -> Result<(), Errno> {
        if record.ies.len() > MAX_BSS_IES {
            return Err(Errno::LengthOutOfRange);
        }
        let heard_ns = now_ns.saturating_sub(u64::from(record.age_ms) * NANOS_PER_MILLI);
        if let Some(held) = self
            .entries
            .iter_mut()
            .find(|held| held.bssid == record.bssid)
        {
            held.channel = record.channel;
            held.signal_dbm = record.signal_dbm;
            held.beacon_interval = record.beacon_interval;
            held.capability = record.capability;
            held.heard_ns = heard_ns;
            held.ies.clear();
            held.ies.extend_from_slice(record.ies);
            return Ok(());
        }
        if self.entries.len() == BSS_TABLE_MAX {
            if let Some(stalest) =
                (0..self.entries.len()).min_by_key(|&at| self.entries[at].heard_ns)
            {
                self.entries.remove(stalest);
            }
        }
        self.entries.push(Entry {
            bssid: record.bssid,
            channel: record.channel,
            signal_dbm: record.signal_dbm,
            beacon_interval: record.beacon_interval,
            capability: record.capability,
            heard_ns,
            ies: record.ies.to_vec(),
        });
        Ok(())
    }

    /// Drop every BSS not heard within [`BSS_MAX_AGE_NS`] of `now_ns`.
    pub fn expire(&mut self, now_ns: u64) {
        self.entries
            .retain(|entry| now_ns.saturating_sub(entry.heard_ns) <= BSS_MAX_AGE_NS);
    }

    /// Forget every BSS: the radio turned off.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// How many BSSes it holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether it holds none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Encode the page of at most `limit` records from `offset` into `out`,
    /// each aged as of `now_ns`, answering the reply's length.
    ///
    /// # Errors
    ///
    /// [`Errno::BufferTooSmall`] for an `out` too short for the reply's head.
    pub fn page(
        &self,
        offset: u16,
        limit: u16,
        now_ns: u64,
        out: &mut [u8],
    ) -> Result<usize, Errno> {
        // The table never holds more than BSS_TABLE_MAX entries.
        let total = u16::try_from(self.entries.len()).map_err(|_| Errno::LengthOutOfRange)?;
        let mut writer = ResultsWriter::new(out, total)?;
        for entry in self
            .entries
            .iter()
            .skip(usize::from(offset))
            .take(usize::from(limit))
        {
            let age_ms = now_ns.saturating_sub(entry.heard_ns) / NANOS_PER_MILLI;
            let record = BssRecord {
                bssid: entry.bssid,
                channel: entry.channel,
                signal_dbm: entry.signal_dbm,
                beacon_interval: entry.beacon_interval,
                capability: entry.capability,
                age_ms: u32::try_from(age_ms).unwrap_or(u32::MAX),
                ies: &entry.ies,
            };
            if !writer.fits(&record) {
                break;
            }
            writer.push(&record)?;
        }
        Ok(writer.finish())
    }
}

#[cfg(test)]
#[path = "table_tests.rs"]
mod tests;
