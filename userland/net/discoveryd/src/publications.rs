//! The publications clients hold, and what each link should announce for
//! them (`plans/ZEROCONF.md` Z5, Z6).
//!
//! A link announces this computer only where the stack says its posture is
//! `publish`, the computer has a host label, and the link holds an address an
//! announcement may carry: an IPv4 address, or an RFC 8981 temporary IPv6
//! one, each usable now — never a stable IPv6 address, which would make the
//! announcement a lasting identifier. A publication goes only where its owner
//! serves its port, and an ended one is kept until the decoder has been told
//! to withdraw it everywhere, so no withdrawal is lost to a full pipe.

use alloc::vec::Vec;

use tairix_abi::discovery_ipc::LABEL_MAX;
use tairix_abi::net::{SocketAddr, SocketId, SocketType};
use tairix_abi::net_ipc::{
    ip_from_parts, DiscoveryPosture, NetAddrFamily, NetAddrState, NetInterfaceStateRecord,
    IF_NAME_LEN,
};
use tairix_abi::{Errno, ProcId};
use tairix_inline::ArrayVec;
use tairix_net::dns::Name;
use tairix_net::dnssd::{InstanceName, ServiceType};
use tairix_net::mdns::{rename, NameKind, TxtRecord, MAX_PUBLISHED, MAX_RENAMES};
use tairix_net::IpAddr;

use crate::announce::{HOST_RECORDS, RECORDS_PER_PUBLICATION};
use crate::wire::HostAddresses;

/// Publications the service holds at once: as many as one link's engine
/// always has room for beside the host record, so no engine refuses one.
pub const PUBLICATIONS_MAX: usize = 16;

/// Publications one account may hold at once: a fixed containment bound, so
/// one account cannot take every slot.
pub const PUBLICATIONS_PER_ACCOUNT: usize = 4;

const _: () = assert!(HOST_RECORDS + PUBLICATIONS_MAX * RECORDS_PER_PUBLICATION <= MAX_PUBLISHED);

/// A host label (RFC 952, RFC 1123): `1..=LABEL_MAX` letters, digits and
/// inner hyphens.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostLabel(ArrayVec<u8, LABEL_MAX>);

impl HostLabel {
    /// The host label a host name's first label is, when it is one.
    #[must_use]
    pub fn of(hostname: &[u8]) -> Option<Self> {
        let label = tairix_abi::sysinfo::host_label(hostname)?;
        ArrayVec::try_from(label).ok().map(Self)
    }

    /// The label's octets.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

/// Whether `claimed` is `asked` or a label the engine moves a claim of it to
/// after conflicts (RFC 6762 §9): what an honest decoder can say a name asked
/// for under `asked` stands under.
#[must_use]
pub fn admits_rename(asked: &[u8], claimed: &[u8], kind: NameKind) -> bool {
    let Ok(mut name) = Name::from_labels(&[asked]) else {
        return false;
    };
    for _ in 0..=MAX_RENAMES {
        if name.labels().next() == Some(claimed) {
            return true;
        }
        let Ok(next) = rename(&name, kind) else {
            return false;
        };
        name = next;
    }
    false
}

/// The host record the decoder was told for one link.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostTold {
    /// Its label.
    pub label: HostLabel,
    /// Its addresses.
    pub addresses: HostAddresses,
}

impl HostTold {
    /// Whether it carries an IPv4 address, and whether an IPv6 one.
    #[must_use]
    pub fn families(&self) -> (bool, bool) {
        let addresses = self.addresses.as_slice();
        (
            addresses.iter().any(IpAddr::is_ipv4),
            addresses.iter().any(|address| !address.is_ipv4()),
        )
    }
}

/// One interface as the stack last reported it.
#[derive(Clone, Debug)]
pub struct InterfaceView {
    /// Its alias.
    pub name: [u8; IF_NAME_LEN],
    /// What discovery may do on it.
    pub posture: DiscoveryPosture,
    /// What an announcement of this computer may carry there.
    pub advertised: HostAddresses,
    /// Every address it holds, which a socket bound to one is reached on.
    pub held: HostAddresses,
}

impl InterfaceView {
    /// The view `record` reports.
    #[must_use]
    pub fn of(record: &NetInterfaceStateRecord) -> Self {
        let mut advertised = HostAddresses::default();
        let mut held = HostAddresses::default();
        let count = usize::from(record.addr_count).min(record.addrs.len());
        for addr in &record.addrs[..count] {
            let address = ip_from_parts(addr.family, addr.addr);
            held.push(address);
            let usable = addr.state == NetAddrState::Preferred;
            let carried = match addr.family {
                NetAddrFamily::V4 => true,
                NetAddrFamily::V6 => addr.temporary,
            };
            if usable && carried {
                advertised.push(address);
            }
        }
        Self {
            name: record.name,
            posture: record.discovery,
            advertised,
            held,
        }
    }
}

/// What the decoder was told of one publication on one link, and where it
/// stands there.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OnLink {
    /// The link.
    pub link: [u8; IF_NAME_LEN],
    /// Where it stands.
    pub standing: Announcement,
    /// The publish frame that asked for it there.
    pub claim: u64,
    /// The host frame of the link's record it was asked for under.
    pub host: u64,
    /// The instance label it is claimed under, once [`Announcement::Live`].
    pub label: ArrayVec<u8, LABEL_MAX>,
}

/// Where one publication stands on one link, as the decoder was told.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Announcement {
    /// Announcing it was asked for; the decoder has not yet claimed its
    /// name.
    Asked,
    /// Its name is claimed: it answers there.
    Live,
    /// Given up there to conflicting claims, and not asked for again until
    /// the link or the decoder starts over.
    Conflicted,
}

/// A socket serving a publication's port, and the watch on it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Serving {
    /// The watch.
    pub watch: SocketId,
    /// Where the socket is bound.
    pub local: SocketAddr,
}

impl Serving {
    /// Whether a peer on a link holding `held` reaches it: it is bound to no
    /// particular address, or to one the link holds.
    #[must_use]
    pub fn reached_from(&self, held: &HostAddresses) -> bool {
        self.local.addr == [0; 16]
            || held
                .as_slice()
                .contains(&ip_from_parts(self.local.family, self.local.addr))
    }
}

/// One publication a client holds.
pub struct Publication {
    /// The session it was made in.
    pub session: u32,
    /// Its request id there.
    pub request: u32,
    /// The process it is held for.
    pub owner: ProcId,
    /// The account it is charged to.
    pub account: u32,
    /// Its name on the decoder wire, never reused.
    pub wire: u32,
    /// Its type.
    pub service: ServiceType,
    /// Its instance label.
    pub instance: InstanceName,
    /// The port it is reached on.
    pub port: u16,
    /// What it says of itself.
    pub txt: TxtRecord,
    /// The sockets serving its port, one per family its owner serves it in.
    pub serving: ArrayVec<Serving, 2>,
    /// Ended: it is kept only while a link it was asked onto is owed its
    /// withdrawal, and every link it stands on is one.
    ended: bool,
    /// What the decoder was told of it on each link it was asked onto.
    links: Vec<OnLink>,
}

impl Publication {
    /// What the decoder was told of it on `link`, when it was asked onto it.
    #[must_use]
    pub fn on(&self, link: &[u8; IF_NAME_LEN]) -> Option<&OnLink> {
        self.links.iter().find(|on| on.link == *link)
    }

    /// Record what the decoder was told of it on `on.link`.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfMemory`] when a link it never stood on cannot be added.
    pub fn set(&mut self, on: OnLink) -> Result<(), Errno> {
        if let Some(entry) = self.links.iter_mut().find(|held| held.link == on.link) {
            *entry = on;
            return Ok(());
        }
        self.links.try_reserve(1).map_err(|_| Errno::OutOfMemory)?;
        self.links.push(on);
        Ok(())
    }

    /// Forget what it stood as on `link`, returning that.
    pub fn forget(&mut self, link: &[u8; IF_NAME_LEN]) -> Option<OnLink> {
        let index = self.links.iter().position(|on| on.link == *link)?;
        Some(self.links.swap_remove(index))
    }
}

/// One watch on a socket serving publications, shared by every publication
/// its owner holds on that socket.
#[derive(Copy, Clone, Debug)]
struct Watched {
    serving: Serving,
    owner: ProcId,
    kind: SocketType,
    /// Publications using it.
    users: u32,
}

/// Every publication, live or ended and still owed a withdrawal.
///
/// Ending one never fails: an ended publication keeps the links it stands on
/// as the withdrawals it is owed, so the decoder is told of each however
/// short memory is, and an ended publication answers no request and no
/// report from the moment it ends.
#[derive(Default)]
pub struct Publications {
    held: Vec<Publication>,
    next_wire: u32,
    watched: Vec<Watched>,
}

/// What a new publication carries.
pub struct Admitted {
    /// The session it is made in.
    pub session: u32,
    /// Its request id there.
    pub request: u32,
    /// The process it is held for.
    pub owner: ProcId,
    /// The account it is charged to.
    pub account: u32,
    /// Its type.
    pub service: ServiceType,
    /// Its instance label.
    pub instance: InstanceName,
    /// Its port.
    pub port: u16,
    /// Its `TXT`.
    pub txt: TxtRecord,
    /// The sockets serving its port.
    pub serving: ArrayVec<Serving, 2>,
}

impl Publications {
    /// Whether the service, or `account`, holds as many as it may. An ended
    /// publication counts until its withdrawals are sent, since the engines
    /// hold its records until then.
    #[must_use]
    pub fn full_for(&self, account: u32) -> bool {
        self.held.len() >= PUBLICATIONS_MAX
            || self.held.iter().filter(|p| p.account == account).count() >= PUBLICATIONS_PER_ACCOUNT
    }

    /// Hold a new publication, returning its wire id.
    ///
    /// # Errors
    ///
    /// [`Errno::LimitExceeded`] past a bound and [`Errno::OutOfMemory`] when
    /// the table cannot grow.
    pub fn admit(&mut self, admitted: Admitted) -> Result<u32, Errno> {
        if self.full_for(admitted.account) {
            return Err(Errno::LimitExceeded);
        }
        self.held.try_reserve(1).map_err(|_| Errno::OutOfMemory)?;
        let wire = self.next_wire;
        self.next_wire = self.next_wire.checked_add(1).ok_or(Errno::LimitExceeded)?;
        self.held.push(Publication {
            session: admitted.session,
            request: admitted.request,
            owner: admitted.owner,
            account: admitted.account,
            wire,
            service: admitted.service,
            instance: admitted.instance,
            port: admitted.port,
            txt: admitted.txt,
            serving: admitted.serving,
            ended: false,
            links: Vec::new(),
        });
        Ok(wire)
    }

    /// Whether `wire` names a publication ever made: one that was, and has
    /// ended, is reported on only by a decoder that has not caught up.
    #[must_use]
    pub fn issued(&self, wire: u32) -> bool {
        wire < self.next_wire
    }

    /// The live publication at `index`.
    #[must_use]
    pub fn get(&self, index: usize) -> Option<&Publication> {
        self.held.get(index).filter(|p| !p.ended)
    }

    /// The live publication at `index`, to change.
    pub fn get_mut(&mut self, index: usize) -> Option<&mut Publication> {
        self.held.get_mut(index).filter(|p| !p.ended)
    }

    /// How many are held, ended ones included: the bound on every index.
    #[must_use]
    pub fn len(&self) -> usize {
        self.held.len()
    }

    /// Whether none is held, ended ones included.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.held.is_empty()
    }

    /// The index of the first live publication.
    #[must_use]
    pub fn first_live(&self) -> Option<usize> {
        self.held.iter().position(|p| !p.ended)
    }

    /// The index of request `request` of `session`, when it is a live
    /// publication.
    #[must_use]
    pub fn find(&self, session: u32, request: u32) -> Option<usize> {
        self.held
            .iter()
            .position(|p| !p.ended && p.session == session && p.request == request)
    }

    /// The index of the live publication named `wire` on the decoder wire.
    #[must_use]
    pub fn by_wire(&self, wire: u32) -> Option<usize> {
        self.held.iter().position(|p| !p.ended && p.wire == wire)
    }

    /// The index of the live publication watching `watch`.
    #[must_use]
    pub fn by_watch(&self, watch: SocketId) -> Option<usize> {
        self.held
            .iter()
            .position(|p| !p.ended && p.serving.iter().any(|e| e.watch == watch))
    }

    /// End the live publication at `index`: it is owed a withdrawal from
    /// every link it was asked onto and not given up on, and is dropped once
    /// none is owed. Its watches are given up, returning each no publication
    /// uses any longer, for the caller to end.
    pub fn end(&mut self, index: usize) -> ArrayVec<SocketId, 2> {
        let mut unused = ArrayVec::new();
        let Some(publication) = self.held.get_mut(index).filter(|p| !p.ended) else {
            return unused;
        };
        publication.ended = true;
        publication
            .links
            .retain(|on| on.standing != Announcement::Conflicted);
        let serving = core::mem::take(&mut publication.serving);
        for socket in &serving {
            if self.release_watch(socket.watch) {
                let _ = unused.try_push(socket.watch);
            }
        }
        self.tidy();
        unused
    }

    /// A watch `owner`'s publications already hold on its `kind` socket on
    /// `port` in `family`, taken for one more of them.
    pub fn share_watch(
        &mut self,
        owner: ProcId,
        family: NetAddrFamily,
        port: u16,
        kind: SocketType,
    ) -> Option<Serving> {
        let watched = self.watched.iter_mut().find(|w| {
            w.owner == owner
                && w.kind == kind
                && w.serving.local.family == family
                && w.serving.local.port == port
        })?;
        watched.users = watched.users.checked_add(1)?;
        Some(watched.serving)
    }

    /// Hold a watch just made on `owner`'s `kind` socket, for one
    /// publication.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfMemory`] when the table cannot grow.
    pub fn add_watch(
        &mut self,
        owner: ProcId,
        kind: SocketType,
        serving: Serving,
    ) -> Result<(), Errno> {
        self.watched
            .try_reserve(1)
            .map_err(|_| Errno::OutOfMemory)?;
        self.watched.push(Watched {
            serving,
            owner,
            kind,
            users: 1,
        });
        Ok(())
    }

    /// One publication stops using `watch`: whether none uses it any
    /// longer, so the caller ends it.
    pub fn release_watch(&mut self, watch: SocketId) -> bool {
        let Some(index) = self.watched.iter().position(|w| w.serving.watch == watch) else {
            return false;
        };
        let watched = &mut self.watched[index];
        watched.users = watched.users.saturating_sub(1);
        if watched.users > 0 {
            return false;
        }
        self.watched.swap_remove(index);
        true
    }

    /// The socket `watch` watched is gone: whether it was held, so every
    /// publication using it gives it up.
    pub fn forget_watch(&mut self, watch: SocketId) -> bool {
        let Some(index) = self.watched.iter().position(|w| w.serving.watch == watch) else {
            return false;
        };
        self.watched.swap_remove(index);
        true
    }

    /// A withdrawal an ended publication is owed: its link and wire id.
    #[must_use]
    pub fn next_owed(&self) -> Option<([u8; IF_NAME_LEN], u32)> {
        self.held
            .iter()
            .filter(|p| p.ended)
            .find_map(|p| p.links.first().map(|on| (on.link, p.wire)))
    }

    /// The withdrawal [`Self::next_owed`] named was sent.
    pub fn owed_sent(&mut self) {
        if let Some(publication) = self
            .held
            .iter_mut()
            .find(|p| p.ended && !p.links.is_empty())
        {
            publication.links.swap_remove(0);
        }
        self.tidy();
    }

    /// The decoder dropped everything it announced on `link`: forget where
    /// each publication stood there, handing every live one and its former
    /// standing to `each`. An ended one is owed nothing there any longer.
    pub fn forget_link(
        &mut self,
        link: &[u8; IF_NAME_LEN],
        each: &mut dyn FnMut(&Publication, Announcement),
    ) {
        self.forget_host(link, u64::MAX, each);
    }

    /// The decoder gave up the record host frame `host` claimed on `link`:
    /// every publication asked for there under it, or under an earlier
    /// frame, went with it — handed to `each` with its former standing when
    /// live, owed nothing there any longer when ended.
    pub fn forget_host(
        &mut self,
        link: &[u8; IF_NAME_LEN],
        host: u64,
        each: &mut dyn FnMut(&Publication, Announcement),
    ) {
        for publication in &mut self.held {
            let Some(index) = publication
                .links
                .iter()
                .position(|on| on.link == *link && on.host <= host)
            else {
                continue;
            };
            let was = publication.links.swap_remove(index);
            if !publication.ended {
                each(publication, was.standing);
            }
        }
        self.tidy();
    }

    /// The decoder is gone and its engines with it: every ended publication
    /// is dropped, and every live one stands nowhere, each link it stood on
    /// handed to `each` with its former standing.
    pub fn forget_decoder(
        &mut self,
        each: &mut dyn FnMut(&Publication, [u8; IF_NAME_LEN], Announcement),
    ) {
        self.held.retain(|p| !p.ended);
        for publication in &mut self.held {
            let links = core::mem::take(&mut publication.links);
            for on in links {
                each(publication, on.link, on.standing);
            }
        }
    }

    /// Drop every ended publication owed nothing.
    fn tidy(&mut self) {
        self.held.retain(|p| !p.ended || !p.links.is_empty());
    }
}

#[cfg(test)]
#[path = "publications_tests.rs"]
mod tests;
