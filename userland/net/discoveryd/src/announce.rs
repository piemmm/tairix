//! What one link announces for this computer: its host record and the service
//! instances the front publishes there (RFC 6763 §4–§9), kept consistent with
//! one another as the engine claims, renames and gives up their names.
//!
//! An instance is a unique `SRV` and `TXT` naming the host record's claimed
//! name. Its type's `PTR` to it is announced only once the engine has claimed
//! the instance name, so this host never points peers at a name another
//! responder owns; and every type announced is listed once, while any instance
//! of it stands, under the RFC 6763 §9 enumeration name.

use alloc::vec::Vec;

use tairix_abi::discovery_ipc::{ServiceTypeField, LABEL_MAX};
use tairix_abi::time::Duration64;
use tairix_inline::ArrayVec;
use tairix_net::dns::Name;
use tairix_net::dnssd::{InstanceName, ServiceInstance, ServiceType};
use tairix_net::mdns::{
    MdnsEngine, MdnsEvent, NameKind, PublishError, PublishId, RData, Service, TxtRecord,
    LOCAL_LABEL,
};
use tairix_net::IpAddr;

use crate::query::SERVICES_NAME;
use crate::wire::{HostAddresses, HOST_ADDRESSES_MAX};

/// Records an instance's name carries: its `SRV` and `TXT`.
const INSTANCE_RECORDS: usize = 2;

/// Records one publication can hold in a link's engine at once: its
/// instance's, the `NSEC` the engine adds to a unique name, its type's `PTR`
/// and its type's enumeration listing, each twice over while a withdrawn
/// generation's goodbyes are still going.
pub const RECORDS_PER_PUBLICATION: usize = 2 * (INSTANCE_RECORDS + 1 + 1 + 1);

/// Records the host record can hold in a link's engine at once: an address
/// record per address and its `NSEC`, for the live claim and two being
/// withdrawn after a rename.
pub const HOST_RECORDS: usize = 3 * (HOST_ADDRESSES_MAX + 1);

/// Why an announcement was refused: a frame no honest front sends, or an
/// engine out of room the front's own bounds should have kept it within.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Refused;

impl From<PublishError> for Refused {
    fn from(_: PublishError) -> Self {
        Self
    }
}

/// An edge in what a link announces that the front is told of, each naming
/// the front's frame it follows from.
#[derive(Clone, Debug)]
pub enum Told {
    /// A publication's instance name is claimed, under `label`.
    Live {
        /// The front's id for the publication.
        publication: u32,
        /// The publish frame that asked for it.
        claim: u64,
        /// The instance label it is claimed under.
        label: ArrayVec<u8, LABEL_MAX>,
    },
    /// A publication was given up to conflicting claims.
    Conflicted {
        /// The front's id for the publication.
        publication: u32,
        /// The publish frame that asked for it.
        claim: u64,
    },
    /// The host record was given up to conflicting claims, and every
    /// publication with it.
    HostConflicted {
        /// The host frame the record was last claimed or moved by.
        claim: u64,
    },
    /// The host record is claimed under `label`.
    HostNamed {
        /// The host frame the record was last claimed or moved by.
        claim: u64,
        /// The host label it is claimed under.
        label: ArrayVec<u8, LABEL_MAX>,
    },
}

/// The host record.
struct Host {
    /// The label the front asked for, which a conflict may since have moved
    /// the claim off.
    label: Name,
    addresses: HostAddresses,
    id: PublishId,
    /// The host frame it was last claimed or moved by.
    claim: u64,
}

/// One publication on the link.
struct Published {
    publication: u32,
    /// The publish frame that asked for it.
    claim: u64,
    service: ServiceType,
    port: u16,
    txt: TxtRecord,
    instance: PublishId,
    /// The type's `PTR` to the instance, once the instance name is claimed.
    pointer: Option<PublishId>,
}

/// One type listed under the enumeration name, and how many publications
/// list it.
struct Listed {
    service: ServiceType,
    id: PublishId,
    publications: usize,
}

/// What one link announces.
pub struct Announced {
    /// `local`, the domain every name here is in.
    local: Name,
    /// The RFC 6763 §9 enumeration name.
    services: Name,
    host: Option<Host>,
    /// The host record was given up and no host frame has come since: the
    /// front, not yet told, may still ask for publications on it.
    given_up: bool,
    published: Vec<Published>,
    listed: Vec<Listed>,
}

impl Announced {
    /// A link announcing nothing yet.
    ///
    /// # Errors
    ///
    /// [`Refused`] when the fixed names do not encode, which they always do.
    pub fn new() -> Result<Self, Refused> {
        Ok(Self {
            local: Name::from_labels(&[LOCAL_LABEL]).map_err(|_| Refused)?,
            services: Name::encode(SERVICES_NAME).map_err(|_| Refused)?,
            host: None,
            given_up: false,
            published: Vec::new(),
            listed: Vec::new(),
        })
    }

    /// Announce `label` in `local` reached at `addresses`, as the front's
    /// host frame `claim` asks, telling `told` the name the record stands
    /// under; nothing for this computer when `addresses` is empty. A new label
    /// is a new claim, the old one's goodbyes sent; new addresses under the
    /// same label are an update of the claim (RFC 6762 §8.4).
    ///
    /// # Errors
    ///
    /// [`Refused`] for a label that is no host label, or an engine refusal.
    #[allow(
        clippy::too_many_arguments,
        reason = "the engine and time it runs at, the frame's three fields, then its outputs"
    )]
    pub fn set_host(
        &mut self,
        engine: &mut MdnsEngine,
        now: Duration64,
        claim: u64,
        label: &[u8],
        addresses: HostAddresses,
        rng: &mut dyn FnMut() -> u32,
        told: &mut dyn FnMut(Told),
    ) -> Result<(), Refused> {
        self.given_up = false;
        if addresses.is_empty() {
            self.retire(engine, now);
            return Ok(());
        }
        let name = host_name(label, &self.local)?;
        let records = address_records(&addresses);
        match &mut self.host {
            Some(host) if host.label == name => {
                if host.addresses != addresses {
                    engine.update(now, host.id, &records)?;
                    host.addresses = addresses;
                }
                host.claim = claim;
            }
            _ => {
                let id = engine.publish(now, name, NameKind::Host, true, &records, rng)?;
                if let Some(old) = self.host.replace(Host {
                    label: name,
                    addresses,
                    id,
                    claim,
                }) {
                    engine.withdraw(now, old.id);
                }
                self.retarget(engine, now)?;
            }
        }
        self.tell_host_named(engine, told)
    }

    /// Announce an instance of `service` labelled `instance`, reached on
    /// `port` at the host record, as the front's publish frame `claim` asks.
    /// One asked for on a host record given up is made nowhere: the front
    /// asked before it heard, and asks again under its next claim.
    ///
    /// # Errors
    ///
    /// [`Refused`] with no host record never given up, for a publication
    /// already announced, for a type, label or `TXT` outside the DNS-SD
    /// grammar, or an engine refusal.
    #[allow(
        clippy::too_many_arguments,
        reason = "the engine and time it runs at, then each field of the publication"
    )]
    pub fn publish(
        &mut self,
        engine: &mut MdnsEngine,
        now: Duration64,
        (publication, claim): (u32, u64),
        service: ServiceTypeField<'_>,
        instance: &[u8],
        port: u16,
        txt: &[u8],
        rng: &mut dyn FnMut() -> u32,
    ) -> Result<(), Refused> {
        let Some(host) = &self.host else {
            return if self.given_up { Ok(()) } else { Err(Refused) };
        };
        let target = engine.name_of(host.id).ok_or(Refused)?;
        if self.find(publication).is_some() {
            return Err(Refused);
        }
        let service = ServiceType::new(service.name, service.transport).map_err(|_| Refused)?;
        let label = InstanceName::new(instance).map_err(|_| Refused)?;
        let name = ServiceInstance::new(label, service, self.local)
            .and_then(|instance| instance.to_name())
            .map_err(|_| Refused)?;
        let txt = TxtRecord::new(txt).map_err(|_| Refused)?;
        self.published.try_reserve(1).map_err(|_| Refused)?;
        let records = instance_records(port, &target, &txt);
        let instance = engine.publish(now, name, NameKind::Instance, true, &records, rng)?;
        self.published.push(Published {
            publication,
            claim,
            service,
            port,
            txt,
            instance,
            pointer: None,
        });
        Ok(())
    }

    /// Withdraw a publication, goodbyes sent. One already given up is gone.
    pub fn withdraw(&mut self, engine: &mut MdnsEngine, now: Duration64, publication: u32) {
        let Some(index) = self.find(publication) else {
            return;
        };
        let published = self.published.swap_remove(index);
        engine.withdraw(now, published.instance);
        self.unpoint(engine, now, &published);
    }

    /// Withdraw everything, goodbyes sent.
    pub fn retire(&mut self, engine: &mut MdnsEngine, now: Duration64) {
        self.withdraw_publications(engine, now);
        if let Some(host) = self.host.take() {
            engine.withdraw(now, host.id);
        }
    }

    /// Withdraw every publication, whose instances name a host record about
    /// to go.
    fn withdraw_publications(&mut self, engine: &mut MdnsEngine, now: Duration64) {
        while let Some(published) = self.published.pop() {
            engine.withdraw(now, published.instance);
            self.unpoint(engine, now, &published);
        }
    }

    /// Follow one engine edge, telling `told` what the front must know.
    ///
    /// # Errors
    ///
    /// [`Refused`] when the engine refuses a record an edge calls for.
    pub fn on_event(
        &mut self,
        engine: &mut MdnsEngine,
        now: Duration64,
        event: MdnsEvent,
        rng: &mut dyn FnMut() -> u32,
        told: &mut dyn FnMut(Told),
    ) -> Result<(), Refused> {
        match event {
            MdnsEvent::Established { id } => {
                let Some(index) = self.published.iter().position(|p| p.instance == id) else {
                    return Ok(());
                };
                let name = engine.name_of(id).ok_or(Refused)?;
                if self.published[index].pointer.is_none() {
                    self.point(engine, now, index, &name, rng)?;
                }
                let published = &self.published[index];
                told(Told::Live {
                    publication: published.publication,
                    claim: published.claim,
                    label: first_label(&name)?,
                });
            }
            MdnsEvent::Renamed { id } => {
                if self.host.as_ref().is_some_and(|host| host.id == id) {
                    self.retarget(engine, now)?;
                    self.tell_host_named(engine, told)?;
                } else if let Some(published) = self.published.iter().find(|p| p.instance == id) {
                    if let (Some(pointer), Some(name)) = (published.pointer, engine.name_of(id)) {
                        engine.update(now, pointer, &[RData::Ptr(name)])?;
                    }
                }
            }
            MdnsEvent::ConflictBudgetExhausted { id } => {
                if let Some(host) = self.host.take_if(|host| host.id == id) {
                    self.given_up = true;
                    self.withdraw_publications(engine, now);
                    told(Told::HostConflicted { claim: host.claim });
                } else if let Some(index) = self.published.iter().position(|p| p.instance == id) {
                    let published = self.published.swap_remove(index);
                    self.unpoint(engine, now, &published);
                    told(Told::Conflicted {
                        publication: published.publication,
                        claim: published.claim,
                    });
                }
            }
        }
        Ok(())
    }

    /// Tell `told` the name the host record stands under.
    fn tell_host_named(
        &self,
        engine: &MdnsEngine,
        told: &mut dyn FnMut(Told),
    ) -> Result<(), Refused> {
        let Some(host) = &self.host else {
            return Ok(());
        };
        let name = engine.name_of(host.id).ok_or(Refused)?;
        told(Told::HostNamed {
            claim: host.claim,
            label: first_label(&name)?,
        });
        Ok(())
    }

    fn find(&self, publication: u32) -> Option<usize> {
        self.published
            .iter()
            .position(|p| p.publication == publication)
    }

    /// Point the type of the publication at `index` at its claimed instance
    /// `name`, listing the type if it is the first of its kind here.
    fn point(
        &mut self,
        engine: &mut MdnsEngine,
        now: Duration64,
        index: usize,
        name: &Name,
        rng: &mut dyn FnMut() -> u32,
    ) -> Result<(), Refused> {
        let service = self.published[index].service;
        let type_name = service.to_name(&self.local).map_err(|_| Refused)?;
        if let Some(listed) = self.listed.iter_mut().find(|l| l.service == service) {
            listed.publications += 1;
        } else {
            self.listed.try_reserve(1).map_err(|_| Refused)?;
            let id = engine.publish(
                now,
                self.services,
                NameKind::Instance,
                false,
                &[RData::Ptr(type_name)],
                rng,
            )?;
            self.listed.push(Listed {
                service,
                id,
                publications: 1,
            });
        }
        let pointer = engine.publish(
            now,
            type_name,
            NameKind::Instance,
            false,
            &[RData::Ptr(*name)],
            rng,
        )?;
        self.published[index].pointer = Some(pointer);
        Ok(())
    }

    /// Withdraw a gone publication's `PTR`, and its type's listing with the
    /// last of its kind.
    fn unpoint(&mut self, engine: &mut MdnsEngine, now: Duration64, published: &Published) {
        let Some(pointer) = published.pointer else {
            return;
        };
        engine.withdraw(now, pointer);
        let Some(index) = self
            .listed
            .iter()
            .position(|l| l.service == published.service)
        else {
            return;
        };
        let listed = &mut self.listed[index];
        listed.publications -= 1;
        if listed.publications == 0 {
            engine.withdraw(now, listed.id);
            self.listed.swap_remove(index);
        }
    }

    /// Point every instance's `SRV` at the host record's claimed name.
    fn retarget(&mut self, engine: &mut MdnsEngine, now: Duration64) -> Result<(), Refused> {
        let Some(target) = self.host.as_ref().and_then(|host| engine.name_of(host.id)) else {
            return Ok(());
        };
        for published in &self.published {
            let records = instance_records(published.port, &target, &published.txt);
            engine.update(now, published.instance, &records)?;
        }
        Ok(())
    }
}

/// `label.local`, `label` a host label (RFC 952, RFC 1123): letters, digits
/// and inner hyphens.
fn host_name(label: &[u8], local: &Name) -> Result<Name, Refused> {
    if tairix_abi::sysinfo::host_label(label) != Some(label) {
        return Err(Refused);
    }
    let local = local.labels().next().ok_or(Refused)?;
    Name::from_labels(&[label, local]).map_err(|_| Refused)
}

/// The `A` and `AAAA` records naming `addresses`.
fn address_records(addresses: &HostAddresses) -> ArrayVec<RData, HOST_ADDRESSES_MAX> {
    let mut records = ArrayVec::new();
    for &address in addresses.as_slice() {
        let record = match address {
            IpAddr::V4(v4) => RData::A(v4),
            IpAddr::V6(v6) => RData::Aaaa(v6),
        };
        // Never full: the record holds as many addresses as there is room for.
        let _ = records.try_push(record);
    }
    records
}

/// `name`'s first label, which every name here has.
fn first_label(name: &Name) -> Result<ArrayVec<u8, LABEL_MAX>, Refused> {
    name.labels()
        .next()
        .and_then(|label| ArrayVec::try_from(label).ok())
        .ok_or(Refused)
}

/// An instance's `SRV` naming `target` and its `TXT`.
fn instance_records(port: u16, target: &Name, txt: &TxtRecord) -> [RData; INSTANCE_RECORDS] {
    [
        RData::Srv(Service {
            priority: 0,
            weight: 0,
            port,
            target: *target,
        }),
        RData::Txt(*txt),
    ]
}

#[cfg(test)]
#[path = "announce_tests.rs"]
mod tests;
