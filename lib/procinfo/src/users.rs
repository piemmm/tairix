//! The shared account- and group-directory walks, and the caller's own
//! account record.
//!
//! The `USER_DIRECTORY` and `GROUP_DIRECTORY` queries serve the uid +
//! username and gid + group-name pairings (and nothing else — no
//! credential material, no membership, no grant) so a `top`/`ls -l`-style
//! display can render an id as a name. The paged walks mirror
//! [`crate::for_each_process`] and live here once rather than being copied
//! into each consumer.
//!
//! [`self_account`] is the third read: the caller's own record, resolved
//! by the service against the uid the kernel attested, so it names no
//! account and can reach no other principal's.

use alloc::vec::Vec;

use tairix_abi::sysinfo::{
    GroupDirectoryRecord, SelfAccountRecord, SysinfoQueryId, UserDirectoryRecord,
};
use tairix_abi::Errno;

use crate::list::{walk_records, ListError, WalkStep};
use crate::request::CallError;
use crate::transport::Transport;

/// Number of [`UserDirectoryRecord`]s requested per directory page.
///
/// A page bounds the reply size so the transport never has to carry every
/// account at once; [`for_each_user`] walks pages until a short page ends
/// the directory.
pub const USER_DIRECTORY_PAGE: u16 = 64;

/// Page through the account directory and hand each decoded
/// [`UserDirectoryRecord`] to `sink`.
///
/// The query is ungated (the directory is the `/etc/passwd`-class public
/// uid, login group and username); a system whose user database is not loaded
/// yields an empty directory. Records are delivered in the order the
/// service returns them.
///
/// `sink` answers [`WalkStep::Continue`] to be given the next record or
/// [`WalkStep::Stop`] to end the walk there, which is how a caller bounds
/// how much of a long or hostile directory it will accept. Stopping is an
/// ordinary success, so it stays distinguishable from a failure.
///
/// The walk **fails closed**: a reply whose length
/// is not a whole number of [`UserDirectoryRecord::WIRE_LEN`] records is
/// rejected rather than partially decoded.
///
/// # Errors
///
/// * [`ListError::Call`] — the transport failed or the reply was
///   structurally invalid.
/// * [`ListError::Sink`] — `sink` returned an error for some record; the
///   walk stops at that record.
pub fn for_each_user(
    transport: &dyn Transport,
    sink: impl FnMut(&UserDirectoryRecord) -> Result<WalkStep, Errno>,
) -> Result<(), ListError> {
    walk_records(
        transport,
        SysinfoQueryId::USER_DIRECTORY,
        UserDirectoryRecord::WIRE_LEN,
        USER_DIRECTORY_PAGE,
        UserDirectoryRecord::from_bytes,
        sink,
    )
}

/// The account name `uid` holds in the directory, or `None` when the
/// directory holds no entry for it.
///
/// The one definition of "which account is this uid?", so a tool resolving a
/// single identity re-derives neither the directory walk, the duplicate-uid
/// rule, nor the lossy name decode. The walk ends at the first matching
/// record rather than paging the rest of a directory whose answer is
/// already known, so a uid the directory lists twice keeps its first name
/// and the answer is deterministic whatever order the service returns
/// records in.
///
/// A failure is reported rather than turned into a missing name: a caller
/// that cannot reach the directory must not conclude the account does not
/// exist.
///
/// # Errors
///
/// [`ListError`] when the transport failed or a reply did not decode.
pub fn user_name(
    transport: &dyn Transport,
    uid: u32,
) -> Result<Option<alloc::string::String>, ListError> {
    first_user(transport, |record| {
        (record.uid == uid).then(|| crate::list::field_lossy(record.name_bytes()))
    })
}

/// The record the account directory lists under `name`, or `None` when it
/// lists none.
///
/// The one definition of "which account does this name mean?" a tool naming
/// an owner resolves it by. The walk ends at the first record of the name, so
/// a name listed twice keeps its first entry, whatever order the service
/// answers in; a failure is reported, never taken for an absent name.
///
/// # Errors
///
/// [`ListError`] when the transport failed or a reply did not decode.
pub fn user_named(
    transport: &dyn Transport,
    name: &str,
) -> Result<Option<UserDirectoryRecord>, ListError> {
    first_user(transport, |record| {
        (record.name_bytes() == name.as_bytes()).then_some(*record)
    })
}

/// What `pick` takes from the first account record it takes anything from,
/// the walk ending there.
///
/// # Errors
///
/// [`ListError`] when the transport failed or a reply did not decode.
pub fn first_user<T>(
    transport: &dyn Transport,
    pick: impl FnMut(&UserDirectoryRecord) -> Option<T>,
) -> Result<Option<T>, ListError> {
    first_picked(|sink| for_each_user(transport, sink), pick)
}

/// Collect the whole account directory into an owned `(uid, name)` list,
/// decoding each name lossily for display.
///
/// The convenience form both `top`'s `USER` column and any future
/// `ls -l`-style owner column consume: a transport failure yields an empty
/// map (the callers degrade to numeric uids — the honest answer), never a
/// fabricated name.
#[must_use]
pub fn user_names(transport: &dyn Transport) -> Vec<(u32, alloc::string::String)> {
    let mut names = Vec::new();
    let walked = for_each_user(transport, |record| {
        names.push((record.uid, crate::list::field_lossy(record.name_bytes())));
        Ok(WalkStep::Continue)
    });
    if walked.is_err() {
        return Vec::new();
    }
    names
}

/// Number of [`GroupDirectoryRecord`]s requested per directory page.
///
/// The group sibling of [`USER_DIRECTORY_PAGE`], and the same figure: the
/// two records are the same size and the two directories are walked the
/// same way, so one page size serves both.
pub const GROUP_DIRECTORY_PAGE: u16 = USER_DIRECTORY_PAGE;

/// Page through the group directory and hand each decoded
/// [`GroupDirectoryRecord`] to `sink`.
///
/// The group counterpart of [`for_each_user`], on identical terms: the
/// query is ungated (a gid-to-name pairing is public), a system whose
/// group registry is not loaded yields the compiled-in system groups
/// alone, and the walk fails closed on a reply that is not a whole number
/// of records.
///
/// # Errors
///
/// * [`ListError::Call`] — the transport failed or the reply was
///   structurally invalid.
/// * [`ListError::Sink`] — `sink` returned an error for some record; the
///   walk stops at that record.
pub fn for_each_group(
    transport: &dyn Transport,
    sink: impl FnMut(&GroupDirectoryRecord) -> Result<WalkStep, Errno>,
) -> Result<(), ListError> {
    walk_records(
        transport,
        SysinfoQueryId::GROUP_DIRECTORY,
        GroupDirectoryRecord::WIRE_LEN,
        GROUP_DIRECTORY_PAGE,
        GroupDirectoryRecord::from_bytes,
        sink,
    )
}

/// The record the group directory lists under `name`, or `None` when it lists
/// none: the group form of [`user_named`], on the same terms.
///
/// # Errors
///
/// [`ListError`] when the transport failed or a reply did not decode.
pub fn group_named(
    transport: &dyn Transport,
    name: &str,
) -> Result<Option<GroupDirectoryRecord>, ListError> {
    first_group(transport, |record| {
        (record.name_bytes() == name.as_bytes()).then_some(*record)
    })
}

/// What `pick` takes from the first group record it takes anything from: the
/// group form of [`first_user`].
///
/// # Errors
///
/// [`ListError`] when the transport failed or a reply did not decode.
pub fn first_group<T>(
    transport: &dyn Transport,
    pick: impl FnMut(&GroupDirectoryRecord) -> Option<T>,
) -> Result<Option<T>, ListError> {
    first_picked(|sink| for_each_group(transport, sink), pick)
}

/// What `pick` takes from the first record `walk` delivers that it takes
/// anything from, the walk stopped there.
fn first_picked<R, T>(
    walk: impl FnOnce(&mut dyn FnMut(&R) -> Result<WalkStep, Errno>) -> Result<(), ListError>,
    mut pick: impl FnMut(&R) -> Option<T>,
) -> Result<Option<T>, ListError> {
    let mut found = None;
    walk(&mut |record| {
        found = pick(record);
        Ok(if found.is_some() {
            WalkStep::Stop
        } else {
            WalkStep::Continue
        })
    })?;
    Ok(found)
}

/// Collect the whole group directory into an owned `(gid, name)` list,
/// decoding each name lossily for display.
///
/// The group form of [`user_names`], and degrades the same way: a
/// transport failure yields an empty map rather than a fabricated name, so
/// a caller renders numeric gids — the honest answer.
#[must_use]
pub fn group_names(transport: &dyn Transport) -> Vec<(u32, alloc::string::String)> {
    let mut names = Vec::new();
    let walked = for_each_group(transport, |record| {
        names.push((record.gid, crate::list::field_lossy(record.name_bytes())));
        Ok(WalkStep::Continue)
    });
    if walked.is_err() {
        return Vec::new();
    }
    names
}

/// Read the caller's **own** account record: its name, display name, home,
/// shell, primary group, and memberships.
///
/// Ungated and self-scoped — the service resolves the record against the
/// uid the kernel attested on the request, never one this call names, so
/// there is no parameter for whose account to read. `Ok(None)` is an
/// account no database holds, which a caller renders as unknown rather
/// than as a failure.
///
/// The record carries no capability grant ceiling, no account state, and
/// no password material: reading another account's fields is the
/// `CAP_USER_ADMIN` listing's job and has no path here.
///
/// # Errors
///
/// [`CallError`] when the transport failed, and
/// [`CallError::Service`] carrying [`Errno::BadMagic`] when the reply was
/// not a whole record (fail closed — never a partial decode).
pub fn self_account(transport: &dyn Transport) -> Result<Option<SelfAccountRecord>, CallError> {
    let reply = crate::request::call(transport, SysinfoQueryId::SELF_ACCOUNT, &[])?;
    if reply.is_empty() {
        return Ok(None);
    }
    SelfAccountRecord::from_bytes(&reply)
        .map(Some)
        .map_err(|_| CallError::Service(Errno::BadMagic))
}

#[cfg(test)]
mod tests {
    use super::{
        first_group, first_user, for_each_group, for_each_user, group_named, group_names,
        self_account, user_name, user_named, user_names, WalkStep, GROUP_DIRECTORY_PAGE,
        USER_DIRECTORY_PAGE,
    };
    use crate::list::ListError;
    use crate::request::CallError;
    use crate::testing::PagedFixture;
    use crate::transport::Transport;
    use alloc::vec::Vec;
    use core::cell::RefCell;
    use tairix_abi::sysinfo::{
        GroupDirectoryRecord, SelfAccountRecord, SysinfoQueryId, SysinfoRequestHeader,
        UserDirectoryRecord,
    };
    use tairix_abi::Errno;

    fn users(records: &[UserDirectoryRecord]) -> PagedFixture {
        PagedFixture::new(records.iter().map(|r| r.to_le_bytes().to_vec()))
    }

    fn record(uid: u32, name: &[u8]) -> UserDirectoryRecord {
        UserDirectoryRecord::new(uid, uid, name).expect("record")
    }

    #[test]
    fn walk_yields_every_record_and_pages_until_short() {
        let mut records = Vec::new();
        for uid in 0..=u32::from(USER_DIRECTORY_PAGE) {
            records.push(record(uid, b"u"));
        }
        let fixture = users(&records);
        let seen = RefCell::new(0usize);
        for_each_user(&fixture, |_| {
            *seen.borrow_mut() += 1;
            Ok(WalkStep::Continue)
        })
        .expect("ok");
        assert_eq!(*seen.borrow(), usize::from(USER_DIRECTORY_PAGE) + 1);
        // A full page plus a short page: two requests.
        assert_eq!(
            fixture.seen.borrow().as_slice(),
            &[SysinfoQueryId::USER_DIRECTORY; 2]
        );
    }

    #[test]
    fn malformed_reply_fails_closed() {
        let mut fixture = users(&[record(0, b"root")]);
        fixture.reply = Some(alloc::vec![0u8; UserDirectoryRecord::WIRE_LEN + 1]);
        let outcome = for_each_user(&fixture, |_| Ok(WalkStep::Continue));
        assert_eq!(
            outcome,
            Err(ListError::Call(CallError::Service(Errno::BadMagic)))
        );
    }

    /// A transport that always fails, standing in for a broken service.
    struct Failing;

    impl Transport for Failing {
        fn query(&self, _request: &[u8]) -> Result<Vec<u8>, Errno> {
            Err(Errno::NotFound)
        }
    }

    #[test]
    fn user_names_collects_pairs_and_degrades_to_empty_on_failure() {
        let fixture = users(&[record(0, b"root"), record(1000, b"alice")]);
        let names = user_names(&fixture);
        assert_eq!(names.len(), 2);
        assert_eq!(names[0].0, 0);
        assert_eq!(names[0].1, "root");
        assert_eq!(names[1].1, "alice");

        assert!(user_names(&Failing).is_empty());
    }

    #[test]
    fn user_name_resolves_listed_uid_and_reports_absent_and_failure() {
        let fixture = users(&[record(0, b"root"), record(1000, b"alice")]);
        assert_eq!(
            user_name(&fixture, 1000).expect("ok").as_deref(),
            Some("alice")
        );
        assert_eq!(user_name(&fixture, 0).expect("ok").as_deref(), Some("root"));
        assert_eq!(user_name(&fixture, 4242).expect("ok"), None);
        assert_eq!(
            user_name(&Failing, 0),
            Err(ListError::Call(CallError::Service(Errno::NotFound)))
        );
    }

    fn groups(records: &[GroupDirectoryRecord]) -> PagedFixture {
        PagedFixture::new(records.iter().map(|r| r.to_le_bytes().to_vec()))
    }

    /// A `sysinfod` stand-in answering the self-account read, with a record
    /// or with none.
    struct AccountFixture(Option<SelfAccountRecord>);

    impl Transport for AccountFixture {
        fn query(&self, request: &[u8]) -> Result<Vec<u8>, Errno> {
            let header = SysinfoRequestHeader::from_bytes(request)?;
            assert_eq!(header.query, SysinfoQueryId::SELF_ACCOUNT);
            Ok(self
                .0
                .map(|record| record.to_le_bytes().to_vec())
                .unwrap_or_default())
        }
    }

    fn group(gid: u32, name: &[u8]) -> GroupDirectoryRecord {
        GroupDirectoryRecord::new(gid, name).expect("record")
    }

    fn fixture_account() -> SelfAccountRecord {
        SelfAccountRecord::new(
            1000,
            1000,
            &[100],
            tairix_abi::sysinfo::SelfAccountText {
                name: b"alice",
                display_name: b"Alice Liddell",
                home: b"/Users/alice",
                shell: b"/System/Commands/elsh.app/Run",
            },
        )
        .expect("record")
    }

    #[test]
    fn group_walk_pages_until_short_and_collects_pairs() {
        let mut records = Vec::new();
        for gid in 0..=u32::from(GROUP_DIRECTORY_PAGE) {
            records.push(group(gid, b"g"));
        }
        let fixture = groups(&records);
        let seen = RefCell::new(0usize);
        for_each_group(&fixture, |_| {
            *seen.borrow_mut() += 1;
            Ok(WalkStep::Continue)
        })
        .expect("ok");
        assert_eq!(*seen.borrow(), usize::from(GROUP_DIRECTORY_PAGE) + 1);

        let fixture = groups(&[group(0, b"system"), group(100, b"storage")]);
        let names = group_names(&fixture);
        assert_eq!(names.len(), 2);
        assert_eq!(names[1], (100, alloc::string::String::from("storage")));
        // A transport failure degrades to numeric gids, never a fabricated
        // name.
        assert!(group_names(&Failing).is_empty());
    }

    #[test]
    fn the_self_account_read_answers_a_record_an_absence_and_a_failure_apart() {
        let fixture = AccountFixture(Some(fixture_account()));
        let record = self_account(&fixture).expect("ok").expect("a record");
        assert_eq!(record.name_bytes(), b"alice");
        assert_eq!(record.supplementary_gids(), &[100]);

        // No record is `None`, distinguishable from a failure.
        let empty = AccountFixture(None);
        assert_eq!(self_account(&empty).expect("ok"), None);
        assert_eq!(
            self_account(&Failing),
            Err(CallError::Service(Errno::NotFound))
        );
    }

    #[test]
    fn a_truncated_self_account_reply_fails_closed() {
        /// A service whose reply is one byte short of a whole record.
        struct Truncating;
        impl Transport for Truncating {
            fn query(&self, _request: &[u8]) -> Result<Vec<u8>, Errno> {
                Ok(alloc::vec![0u8; SelfAccountRecord::WIRE_LEN - 1])
            }
        }
        assert_eq!(
            self_account(&Truncating),
            Err(CallError::Service(Errno::BadMagic))
        );
    }

    #[test]
    fn a_name_means_the_first_record_listed_under_it() {
        let fixture = users(&[record(7, b"ada"), record(8, b"ada"), record(9, b"bob")]);
        assert_eq!(
            user_named(&fixture, "ada").expect("ok").map(|r| r.uid),
            Some(7)
        );
        assert_eq!(
            user_named(&fixture, "bob").expect("ok").map(|r| r.uid),
            Some(9)
        );
        assert_eq!(
            user_named(&fixture, "ad").expect("ok"),
            None,
            "never a prefix"
        );
        assert_eq!(
            user_named(&Failing, "ada"),
            Err(ListError::Call(CallError::Service(Errno::NotFound))),
            "a failure is never an absent name"
        );
        let fixture = groups(&[group(100, b"storage"), group(101, b"storage")]);
        assert_eq!(
            group_named(&fixture, "storage").expect("ok").map(|r| r.gid),
            Some(100)
        );
        assert_eq!(group_named(&fixture, "audio").expect("ok"), None);
        assert!(group_named(&Failing, "storage").is_err());
    }

    #[test]
    fn a_pick_ends_the_walk_at_the_first_record_it_takes() {
        let mut records = Vec::new();
        for uid in 0..=u32::from(USER_DIRECTORY_PAGE) {
            records.push(record(uid, b"u"));
        }
        let fixture = users(&records);
        assert_eq!(
            first_user(&fixture, |record| (record.uid == 3).then_some(record.uid)),
            Ok(Some(3))
        );
        assert_eq!(
            fixture.seen.borrow().len(),
            1,
            "the walk stops in the first page"
        );
        let fixture = groups(&[group(0, b"system"), group(100, b"storage")]);
        assert_eq!(
            first_group(&fixture, |record| (record.gid > 0).then_some(record.gid)),
            Ok(Some(100))
        );
        assert_eq!(first_group(&fixture, |_| None::<u32>), Ok(None));
    }

    #[test]
    fn user_name_keeps_the_first_of_a_duplicated_uid() {
        let fixture = users(&[record(7, b"first"), record(7, b"second")]);
        assert_eq!(
            user_name(&fixture, 7).expect("ok").as_deref(),
            Some("first")
        );
    }
}
