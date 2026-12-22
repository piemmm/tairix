//! The reconciliation every channel hand-off shares: a ledger of what a
//! service was handed, by the key each hand-off is tracked under; letting go
//! what went and handing over what came; and a refusal kept for the next pass
//! rather than lost.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use tairix_abi::Errno;
use tairix_log::{log, Event, EventId, Field, FieldValue, Level, Sink};

/// What one service was handed, by key, and whether the last pass left a
/// hand-off undone.
#[derive(Debug)]
pub struct Ledger<K, R> {
    held: BTreeMap<K, R>,
    deferred: bool,
}

impl<K, R> Default for Ledger<K, R> {
    fn default() -> Self {
        Self {
            held: BTreeMap::new(),
            deferred: false,
        }
    }
}

impl<K: Ord + Copy, R: Copy> Ledger<K, R> {
    /// Forget every hand-off, so each live channel is offered again: a
    /// service that restarted holds none of them, and one that did not
    /// answers a repeat as before.
    pub fn reoffer(&mut self) {
        self.held.clear();
        self.deferred = true;
    }

    /// Whether the last pass left a hand-off undone.
    ///
    /// A service becoming reachable is not a hardware-tree mutation, so a
    /// caller that parks for one would never retry it.
    #[must_use]
    pub fn has_deferred_work(&self) -> bool {
        self.deferred
    }

    /// What was handed over under `key`.
    #[must_use]
    pub fn get(&self, key: K) -> Option<&R> {
        self.held.get(&key)
    }

    /// Everything handed over.
    pub fn records(&self) -> impl Iterator<Item = &R> {
        self.held.values()
    }

    /// Start a pass: nothing is left undone yet.
    pub(crate) fn begin(&mut self) {
        self.deferred = false;
    }

    /// Leave work for the next pass that no hand-off recorded.
    pub(crate) fn defer(&mut self) {
        self.deferred = true;
    }

    /// Let go each hand-off `stale` picks, through `release`. One released,
    /// or already gone from the service ([`Errno::NotFound`]), leaves the
    /// ledger and is told to `released`; any other refusal stays to be
    /// retried and is told to `refused`.
    pub(crate) fn release(
        &mut self,
        stale: impl Fn(K, &R) -> bool,
        mut release: impl FnMut(K, &R) -> Result<(), Errno>,
        mut released: impl FnMut(K, &R),
        mut refused: impl FnMut(K, &R, Errno),
    ) {
        let gone: Vec<(K, R)> = self
            .held
            .iter()
            .filter(|&(&key, record)| stale(key, record))
            .map(|(&key, &record)| (key, record))
            .collect();
        for (key, record) in gone {
            match release(key, &record) {
                Ok(()) | Err(Errno::NotFound) => {
                    self.held.remove(&key);
                    released(key, &record);
                }
                Err(err) => {
                    self.deferred = true;
                    refused(key, &record, err);
                }
            }
        }
    }

    /// Hand over under `key` through `bind`: what the service took is
    /// recorded, and a refusal is left for the next pass.
    ///
    /// # Errors
    ///
    /// The service's refusal, as `bind` reports it.
    pub(crate) fn hand_over(
        &mut self,
        key: K,
        bind: impl FnOnce() -> Result<R, Errno>,
    ) -> Result<R, Errno> {
        let outcome = bind();
        match outcome {
            Ok(record) => {
                self.held.insert(key, record);
            }
            Err(_) => self.deferred = true,
        }
        outcome
    }
}

/// Log one hand-off decision about `subject`, naming where its device sits
/// when that is known, and on a refusal what the service said: a failure
/// recorded without its cause reports nothing.
pub(crate) fn audit(
    sink: &dyn Sink,
    id: EventId,
    level: Level,
    message: &'static str,
    subject: Field<'_>,
    place: Option<Field<'_>>,
    error: Option<Errno>,
) {
    let error = error.map(|err| Field {
        key: "error",
        value: FieldValue::Error(err),
    });
    let mut fields = [subject; 3];
    let mut len = 1;
    for field in [place, error].into_iter().flatten() {
        fields[len] = field;
        len += 1;
    }
    log(
        sink,
        &Event {
            level,
            id,
            message,
            fields: &fields[..len],
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testsink::RecordingSink;

    #[test]
    fn a_refused_release_stays_for_the_next_pass_and_a_gone_one_leaves() {
        let mut ledger: Ledger<u32, u8> = Ledger::default();
        for key in 1..=3 {
            assert_eq!(ledger.hand_over(key, || Ok(0)), Ok(0));
        }
        let mut released = Vec::new();
        let mut refused = Vec::new();
        ledger.begin();
        ledger.release(
            |key, _| key != 2,
            |key, _| match key {
                1 => Ok(()),
                _ => Err(Errno::Busy),
            },
            |key, _| released.push(key),
            |key, _, err| refused.push((key, err)),
        );
        assert_eq!(released, [1]);
        assert_eq!(refused, [(3, Errno::Busy)]);
        assert!(ledger.has_deferred_work());
        assert!(ledger.get(1).is_none() && ledger.get(2).is_some() && ledger.get(3).is_some());

        ledger.begin();
        ledger.release(
            |key, _| key == 3,
            |_, _| Err(Errno::NotFound),
            |_, _| {},
            |_, _, _| {},
        );
        assert!(ledger.get(3).is_none(), "already gone from the service");
        assert!(!ledger.has_deferred_work());
    }

    #[test]
    fn a_refused_hand_over_records_nothing_and_is_owed() {
        let mut ledger: Ledger<u32, u8> = Ledger::default();
        assert_eq!(
            ledger.hand_over(7, || Err(Errno::NotSupported)),
            Err(Errno::NotSupported)
        );
        assert!(ledger.get(7).is_none());
        assert!(ledger.has_deferred_work());
        ledger.reoffer();
        assert!(ledger.records().next().is_none());
        assert!(ledger.has_deferred_work(), "everything is offered again");
    }

    #[test]
    fn an_audit_names_its_subject_its_place_and_a_refusal() {
        let sink = RecordingSink::new();
        let subject = Field {
            key: "iface",
            value: FieldValue::Str("wlan0"),
        };
        let place = Field {
            key: "node",
            value: FieldValue::UnsignedInt(5),
        };
        audit(
            &sink,
            EventId(1),
            Level::Warn,
            "m",
            subject,
            Some(place),
            Some(Errno::Busy),
        );
        audit(&sink, EventId(2), Level::Info, "m", subject, None, None);
        assert_eq!(sink.field_of(1, "iface").as_deref(), Some("wlan0"));
        assert_eq!(sink.field_of(1, "node").as_deref(), Some("5"));
        assert!(sink.field_of(1, "error").is_some());
        assert_eq!(sink.field_of(2, "iface").as_deref(), Some("wlan0"));
        assert!(sink.field_of(2, "node").is_none() && sink.field_of(2, "error").is_none());
    }
}
