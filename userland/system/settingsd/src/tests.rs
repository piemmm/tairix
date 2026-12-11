extern crate std;

use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;

use tairix_abi::driver_store::SystemConfigFile;
use tairix_abi::origin::{CapabilitySummary, Origin, ProcId, TrustDomain};
use tairix_abi::settings_ipc::{
    decode_reply, encode_read, encode_set, Setting, SETTINGS_REPLY_MAX, SETTINGS_REQUEST_MAX,
};
use tairix_abi::{CapabilityId, Errno};
use tairix_log::field::FieldValue;
use tairix_log::{Event, EventId, Sink};
use tairix_netconfig::NetworkConfig;
use tairix_sysconfig::{Switch, SystemConfig};

use super::{events, DocumentStore, SettingsService, Wake, Woken};

const ADMIN: u32 = 1000;

/// Both layers of both documents, in memory.
#[derive(Default)]
struct Layers {
    administrator: [Option<String>; SystemConfigFile::ALL.len()],
    image: [Option<String>; SystemConfigFile::ALL.len()],
    read_refusal: Option<Errno>,
    replace_refusal: Option<Errno>,
    /// A refusal the replace answers after the new document took the
    /// layer's name, as a final sync refused does.
    landed_refusal: Option<Errno>,
    replaced: usize,
}

const fn slot(which: SystemConfigFile) -> usize {
    which.as_u8() as usize
}

impl DocumentStore for &RefCell<Layers> {
    fn read(&mut self, which: SystemConfigFile) -> Result<Option<String>, Errno> {
        let layers = self.borrow();
        if let Some(err) = layers.read_refusal {
            return Err(err);
        }
        Ok(layers.administrator[slot(which)]
            .clone()
            .or_else(|| layers.image[slot(which)].clone()))
    }

    fn replace(&mut self, which: SystemConfigFile, text: &str) -> Result<(), Errno> {
        let mut layers = self.borrow_mut();
        if let Some(err) = layers.replace_refusal {
            return Err(err);
        }
        layers.administrator[slot(which)] = Some(text.to_string());
        layers.replaced += 1;
        layers.landed_refusal.map_or(Ok(()), Err)
    }
}

/// One decision: its id, and its uid and errno fields.
type Decision = (EventId, Option<u64>, Option<i64>);

/// Every decision recorded.
#[derive(Default)]
struct Recorded(RefCell<Vec<Decision>>);

impl Sink for &Recorded {
    fn write_event(&self, event: &Event<'_>) {
        let field = |key: &str| event.fields.iter().find(|field| field.key == key);
        let uid = field("uid").and_then(|field| match field.value {
            FieldValue::UnsignedInt(uid) => Some(uid),
            _ => None,
        });
        let errno = field("errno").and_then(|field| match field.value {
            FieldValue::SignedInt(errno) => Some(errno),
            _ => None,
        });
        self.0.borrow_mut().push((event.id, uid, errno));
    }
}

fn caller(holds: bool) -> Origin {
    let mut capabilities = CapabilitySummary::EMPTY;
    if holds {
        capabilities.insert(CapabilityId::SETTINGS_WRITE);
    }
    Origin::new(
        TrustDomain::User,
        ADMIN,
        ADMIN,
        7,
        ProcId::from_raw([7; 16]),
        capabilities,
        0,
    )
}

fn change(which: SystemConfigFile, settings: &[(&str, &str)]) -> Vec<u8> {
    let settings: Vec<Setting<'_>> = settings
        .iter()
        .map(|&(name, value)| Setting::new(name, value))
        .collect();
    change_of(which, &settings)
}

fn change_of(which: SystemConfigFile, settings: &[Setting<'_>]) -> Vec<u8> {
    let mut out = vec![0u8; SETTINGS_REQUEST_MAX];
    let len = encode_set(which, settings, &mut out).expect("the change encodes");
    out.truncate(len);
    out
}

fn read(which: SystemConfigFile) -> Vec<u8> {
    let mut out = vec![0u8; 16];
    let len = encode_read(which, &mut out).expect("the read encodes");
    out.truncate(len);
    out
}

/// Serve `request` as `from`, answering the reply frame.
fn serve(layers: &RefCell<Layers>, log: &Recorded, from: &Origin, request: &[u8]) -> Vec<u8> {
    let mut service = SettingsService::new(layers, log);
    let mut reply = vec![0u8; SETTINGS_REPLY_MAX];
    let len = service.serve(from, request, &mut reply);
    reply.truncate(len);
    reply
}

fn machine(layers: &RefCell<Layers>) -> SystemConfig {
    let text = layers.borrow().administrator[slot(SystemConfigFile::System)]
        .clone()
        .expect("the administrator's layer was written");
    SystemConfig::parse(&text).expect("the service writes what its engine reads")
}

const SHIPPED_NETWORK: &str = "\
wan.kind ethernet
wan.match.node 0xfd580000
wan.ipv4.method dhcp
vwan.kind ethernet
vwan.match.mac 52:54:00:00:00:01
vwan.ipv4.method dhcp
";

#[test]
fn a_change_lands_in_the_administrator_s_layer_rendered_by_its_engine() {
    let layers = RefCell::new(Layers::default());
    let log = Recorded::default();
    let reply = serve(
        &layers,
        &log,
        &caller(true),
        &change(
            SystemConfigFile::System,
            &[("time.network", "off"), ("time.zone", "Europe/London")],
        ),
    );
    let config = machine(&layers);
    assert_eq!(
        decode_reply(&reply),
        Ok(
            layers.borrow().administrator[slot(SystemConfigFile::System)]
                .as_deref()
                .expect("written")
        ),
        "a change is answered with the document it wrote"
    );
    assert_eq!(config.time_network, Switch::Off);
    assert_eq!(
        config
            .time_zone
            .as_ref()
            .map(tairix_abi::zone::ZoneName::as_str),
        Some("Europe/London")
    );
    let mut expected = SystemConfig::default();
    expected
        .set(tairix_sysconfig::Key::TimeNetwork, "off")
        .expect("on or off");
    expected
        .set(tairix_sysconfig::Key::TimeZone, "Europe/London")
        .expect("a zone name");
    assert_eq!(
        layers.borrow().administrator[slot(SystemConfigFile::System)].as_deref(),
        Some(expected.render().as_str())
    );
    assert_eq!(
        *log.0.borrow(),
        [(events::CHANGE_APPLIED, Some(u64::from(ADMIN)), Some(0))]
    );
}

#[test]
fn the_first_change_starts_from_the_image_s_document_and_keeps_it() {
    // Without the image's layer as its base, one changed key would replace
    // every interface the image shipped.
    let layers = RefCell::new(Layers::default());
    layers.borrow_mut().image[slot(SystemConfigFile::Network)] = Some(SHIPPED_NETWORK.to_string());
    let reply = serve(
        &layers,
        &Recorded::default(),
        &caller(true),
        &change(SystemConfigFile::Network, &[("wan.mtu", "1400")]),
    );
    assert_eq!(decode_reply(&reply).map(drop), Ok(()));
    let written = layers.borrow().administrator[slot(SystemConfigFile::Network)]
        .clone()
        .expect("written");
    let config = NetworkConfig::parse(&written).expect("parses");
    assert_eq!(config.interfaces().len(), 2);
    let wan = config.interface("wan").expect("kept");
    assert_eq!(wan.match_node, Some(0xfd58_0000));
    assert_eq!(
        wan.render_value(tairix_netconfig::IfaceKey::Mtu).as_deref(),
        Some("1400")
    );
    assert!(
        config.interface("vwan").is_some(),
        "the image's other interface stands"
    );
    assert_eq!(
        layers.borrow().image[slot(SystemConfigFile::Network)].as_deref(),
        Some(SHIPPED_NETWORK),
        "the image's layer is never written"
    );
}

#[test]
fn a_change_spanning_keys_is_checked_whole_and_the_empty_value_clears() {
    let layers = RefCell::new(Layers::default());
    layers.borrow_mut().administrator[slot(SystemConfigFile::Network)] = Some(
        "wan.match.mac 52:54:00:12:34:56\nwan.ipv4.method static\n\
         wan.ipv4.address 192.168.1.10/24\nwan.ipv4.gateway 192.168.1.1\n"
            .to_string(),
    );
    let log = Recorded::default();
    let reply = serve(
        &layers,
        &log,
        &caller(true),
        &change(
            SystemConfigFile::Network,
            &[
                ("wan.ipv4.method", "dhcp"),
                ("wan.ipv4.address", ""),
                ("wan.ipv4.gateway", ""),
            ],
        ),
    );
    assert_eq!(decode_reply(&reply).map(drop), Ok(()));
    let written = layers.borrow().administrator[slot(SystemConfigFile::Network)]
        .clone()
        .expect("written");
    let wan = NetworkConfig::parse(&written)
        .expect("parses")
        .interface("wan")
        .cloned()
        .expect("kept");
    assert_eq!(wan.ipv4_method(), tairix_netconfig::Ipv4Method::Dhcp);
    assert_eq!(
        wan.render_value(tairix_netconfig::IfaceKey::Ipv4Address),
        None
    );

    // Half of that change alone is a document the engine refuses.
    let refused = serve(
        &layers,
        &log,
        &caller(true),
        &change(SystemConfigFile::Network, &[("wan.ipv4.method", "static")]),
    );
    assert_eq!(decode_reply(&refused), Err(Errno::OutOfRange));
}

#[test]
fn any_refused_setting_writes_nothing_at_all() {
    for (which, settings, errno) in [
        (
            SystemConfigFile::System,
            &[("time.network", "off"), ("time.network.maybe", "on")][..],
            Errno::NotFound,
        ),
        (
            SystemConfigFile::System,
            &[("time.network", "off"), ("cache.all", "sometimes")][..],
            Errno::OutOfRange,
        ),
        (
            SystemConfigFile::System,
            &[("time.network", "off"), ("time.network", "on")][..],
            Errno::AlreadyExists,
        ),
        (
            SystemConfigFile::Network,
            &[("wan.kind", "ethernet"), ("wan.colour", "blue")][..],
            Errno::NotFound,
        ),
        (
            SystemConfigFile::Network,
            &[("time.network", "off")][..],
            Errno::NotFound,
        ),
    ] {
        let layers = RefCell::new(Layers::default());
        let log = Recorded::default();
        let reply = serve(&layers, &log, &caller(true), &change(which, settings));
        assert_eq!(decode_reply(&reply), Err(errno), "{settings:?}");
        assert_eq!(layers.borrow().replaced, 0, "{settings:?}");
        assert_eq!(
            *log.0.borrow(),
            [(
                events::CHANGE_REFUSED,
                Some(u64::from(ADMIN)),
                Some(i64::from(errno.as_i32()))
            )]
        );
    }
}

#[test]
fn a_document_the_engine_cannot_read_is_never_changed() {
    let layers = RefCell::new(Layers::default());
    layers.borrow_mut().administrator[slot(SystemConfigFile::System)] =
        Some("time.network sometimes\n".to_string());
    let reply = serve(
        &layers,
        &Recorded::default(),
        &caller(true),
        &change(SystemConfigFile::System, &[("time.zone", "default")]),
    );
    assert_eq!(decode_reply(&reply), Err(Errno::BadMagic));
    assert_eq!(layers.borrow().replaced, 0);
}

#[test]
fn a_layer_that_cannot_be_read_or_written_is_reported() {
    let layers = RefCell::new(Layers::default());
    layers.borrow_mut().read_refusal = Some(Errno::PermissionDenied);
    let reply = serve(
        &layers,
        &Recorded::default(),
        &caller(true),
        &change(SystemConfigFile::System, &[("time.network", "off")]),
    );
    assert_eq!(decode_reply(&reply), Err(Errno::PermissionDenied));

    let layers = RefCell::new(Layers::default());
    layers.borrow_mut().replace_refusal = Some(Errno::NoSpace);
    let reply = serve(
        &layers,
        &Recorded::default(),
        &caller(true),
        &change(SystemConfigFile::System, &[("time.network", "off")]),
    );
    assert_eq!(decode_reply(&reply), Err(Errno::NoSpace));
}

#[test]
fn a_read_answers_the_document_as_it_stands_and_is_recorded() {
    let layers = RefCell::new(Layers::default());
    let log = Recorded::default();
    let neither = serve(
        &layers,
        &log,
        &caller(true),
        &read(SystemConfigFile::Network),
    );
    assert_eq!(decode_reply(&neither), Ok(""));

    layers.borrow_mut().image[slot(SystemConfigFile::Network)] = Some(SHIPPED_NETWORK.to_string());
    let image = serve(
        &layers,
        &log,
        &caller(true),
        &read(SystemConfigFile::Network),
    );
    assert_eq!(decode_reply(&image), Ok(SHIPPED_NETWORK));

    layers.borrow_mut().administrator[slot(SystemConfigFile::Network)] =
        Some("lan.mtu 1500\n".to_string());
    let administrator = serve(
        &layers,
        &log,
        &caller(true),
        &read(SystemConfigFile::Network),
    );
    assert_eq!(decode_reply(&administrator), Ok("lan.mtu 1500\n"));
    assert!(log
        .0
        .borrow()
        .iter()
        .all(|(id, uid, _)| *id == events::READ_ANSWERED && *uid == Some(u64::from(ADMIN))));

    layers.borrow_mut().read_refusal = Some(Errno::MediumError);
    let refused = serve(
        &layers,
        &log,
        &caller(true),
        &read(SystemConfigFile::Network),
    );
    assert_eq!(decode_reply(&refused), Err(Errno::MediumError));
    assert_eq!(
        log.0.borrow().last().map(|(id, ..)| *id),
        Some(events::READ_REFUSED)
    );
}

#[test]
fn a_caller_not_holding_the_capability_is_refused_whatever_it_asks() {
    let layers = RefCell::new(Layers::default());
    layers.borrow_mut().image[slot(SystemConfigFile::Network)] = Some(SHIPPED_NETWORK.to_string());
    let log = Recorded::default();
    for request in [
        read(SystemConfigFile::Network),
        change(SystemConfigFile::System, &[("time.network", "off")]),
    ] {
        let reply = serve(&layers, &log, &caller(false), &request);
        assert_eq!(decode_reply(&reply), Err(Errno::PermissionDenied));
    }
    assert_eq!(layers.borrow().replaced, 0);
    assert!(log
        .0
        .borrow()
        .iter()
        .all(|(id, ..)| *id == events::REQUEST_REFUSED));
}

#[test]
fn a_malformed_request_is_refused_and_recorded() {
    let layers = RefCell::new(Layers::default());
    let log = Recorded::default();
    let mut request = change(SystemConfigFile::System, &[("time.network", "off")]);
    request[0] ^= 1;
    let reply = serve(&layers, &log, &caller(true), &request);
    assert_eq!(decode_reply(&reply), Err(Errno::BadMagic));
    assert_eq!(layers.borrow().replaced, 0);
    assert_eq!(
        *log.0.borrow(),
        [(
            events::REQUEST_REFUSED,
            Some(u64::from(ADMIN)),
            Some(i64::from(Errno::BadMagic.as_i32()))
        )]
    );
}

#[test]
fn the_document_bounds_are_the_engines_own() {
    assert_eq!(
        SystemConfigFile::System.max_len(),
        tairix_sysconfig::MAX_CONFIG_LEN
    );
    assert_eq!(
        SystemConfigFile::Network.max_len(),
        tairix_netconfig::MAX_CONFIG_LEN
    );
    assert_eq!(
        SystemConfigFile::Sharing.max_len(),
        tairix_shareconfig::MAX_CONFIG_LEN
    );
}

/// A share is added whole, renamed against what stands, and removed by
/// clearing its keys; a value staged against an old one is refused.
#[test]
fn the_shares_document_is_changed_through_its_engine() {
    let layers = RefCell::new(Layers::default());
    let log = Recorded::default();
    let ask = |settings: &[Setting<'_>]| {
        let reply = serve(
            &layers,
            &log,
            &caller(true),
            &change_of(SystemConfigFile::Sharing, settings),
        );
        decode_reply(&reply).map(String::from)
    };
    let shares = |document: &str| {
        tairix_shareconfig::SharesConfig::parse(document).expect("the service writes its render")
    };
    let added = ask(&[
        Setting::new("share.photos.name", "Family Photos"),
        Setting::new("share.photos.path", "/Users/ada/Pictures"),
        Setting::new("share.photos.group.100", "ro"),
    ])
    .expect("a whole share is added");
    assert_eq!(
        shares(&added)
            .share_named("family photos")
            .map(tairix_shareconfig::Share::path),
        Some("/Users/ada/Pictures")
    );
    assert_eq!(layers.borrow().replaced, 1);

    // Half a share, a name another share has, and a key outside the grammar
    // are each refused whole, writing nothing.
    assert_eq!(
        ask(&[Setting::new("share.music.name", "Music")]),
        Err(Errno::OutOfRange)
    );
    assert_eq!(
        ask(&[
            Setting::new("share.other.name", "FAMILY PHOTOS"),
            Setting::new("share.other.path", "/Users/ada/Other"),
        ]),
        Err(Errno::AlreadyExists)
    );
    assert_eq!(
        ask(&[Setting::new("share.Photos.name", "x")]),
        Err(Errno::NotFound)
    );
    assert_eq!(layers.borrow().replaced, 1);

    assert_eq!(
        ask(&[Setting::new("share.photos.name", "Photos").expecting("Pictures")]),
        Err(Errno::Stale)
    );
    assert!(ask(&[Setting::new("share.photos.name", "Photos").expecting("Family Photos")]).is_ok());
    let removed = ask(&[
        Setting::new("share.photos.name", ""),
        Setting::new("share.photos.path", ""),
        Setting::new("share.photos.group.100", "").expecting("ro"),
    ])
    .expect("clearing every key removes the share");
    assert!(shares(&removed).shares().is_empty());
}

/// The mount table is followed for the service's whole life: the volume
/// holding the administrator's layer arriving is a move, and so is its
/// leaving once every document was readable.
#[test]
fn the_administrators_volume_arriving_or_leaving_is_a_move() {
    let layers = RefCell::new(Layers {
        image: [Some(String::from("cache.all on\n")), None, None],
        read_refusal: Some(Errno::NotImplemented),
        ..Layers::default()
    });
    let log = Recorded::default();
    let mut service = SettingsService::new(&layers, &log);
    let mut queue = Queue::of(0, &[], Ok(caller(true)));
    let (mut into, mut reply) = (vec![0; SETTINGS_REQUEST_MAX], vec![0; SETTINGS_REPLY_MAX]);
    let mut woken = |service: &mut SettingsService<_, _>, wake| {
        service.woken(wake, &mut queue, &mut into, &mut reply)
    };
    assert!(service.moved(), "the first reading");
    assert_eq!(woken(&mut service, Wake::Mounts), Woken::Unmoved);
    layers.borrow_mut().read_refusal = None;
    assert_eq!(
        woken(&mut service, Wake::Mounts),
        Woken::Moved,
        "it arrived"
    );
    layers.borrow_mut().administrator[slot(SystemConfigFile::System)] =
        Some(String::from("cache.all off\n"));
    assert_eq!(woken(&mut service, Wake::Mounts), Woken::Moved);
    assert_eq!(
        woken(&mut service, Wake::Calls),
        Woken::Unmoved,
        "a wake with no call writes nothing, so reads nothing again"
    );
    layers.borrow_mut().administrator[slot(SystemConfigFile::System)] = None;
    assert_eq!(
        woken(&mut service, Wake::Mounts),
        Woken::Moved,
        "every document readable, its volume leaving is still a move"
    );
    assert_eq!(woken(&mut service, Wake::Mounts), Woken::Unmoved);
}

/// A call that writes a document is a move once its wake is over; a
/// rendezvous that stopped receiving stops the service.
#[test]
fn a_wake_whose_calls_wrote_a_document_is_a_move() {
    let layers = RefCell::new(Layers::default());
    let log = Recorded::default();
    let mut service = SettingsService::new(&layers, &log);
    assert!(service.moved());
    let request = change(SystemConfigFile::System, &[("cache.all", "off")]);
    let mut queue = Queue::of(1, &request, Ok(caller(true)));
    let (mut into, mut reply) = (vec![0; SETTINGS_REQUEST_MAX], vec![0; SETTINGS_REPLY_MAX]);
    assert_eq!(
        service.woken(Wake::Calls, &mut queue, &mut into, &mut reply),
        Woken::Moved
    );
    queue.stopped = true;
    assert_eq!(
        service.woken(Wake::Calls, &mut queue, &mut into, &mut reply),
        Woken::Stopped
    );
}

/// A change made against a value another has since moved is refused whole,
/// writing nothing; made against what stands, it is applied.
#[test]
fn a_change_against_a_value_since_moved_is_refused_whole() {
    let layers = RefCell::new(Layers {
        administrator: [Some(String::from("smb.dialect.floor 3.1.1\n")), None, None],
        ..Layers::default()
    });
    let log = Recorded::default();
    let against = |held| {
        change_of(
            SystemConfigFile::System,
            &[
                Setting::new("smb.dialect.floor", "3.0").expecting(held),
                Setting::new("time.network", "off"),
            ],
        )
    };
    let stale = serve(&layers, &log, &caller(true), &against("3.0.2"));
    assert_eq!(decode_reply(&stale), Err(Errno::Stale));
    assert_eq!(layers.borrow().replaced, 0, "nothing written");
    let applied = serve(&layers, &log, &caller(true), &against("3.1.1"));
    let document = decode_reply(&applied).expect("applied");
    assert!(document.contains("smb.dialect.floor 3.0"), "{document}");
}

/// A network setting the document does not hold is expected as the empty
/// value, the spelling that clears one.
#[test]
fn an_unset_network_setting_is_expected_as_empty() {
    let layers = RefCell::new(Layers::default());
    layers.borrow_mut().image[slot(SystemConfigFile::Network)] = Some(SHIPPED_NETWORK.to_string());
    let log = Recorded::default();
    let mtu = |held| {
        change_of(
            SystemConfigFile::Network,
            &[Setting::new("wan.mtu", "1400").expecting(held)],
        )
    };
    let stale = serve(&layers, &log, &caller(true), &mtu("1500"));
    assert_eq!(decode_reply(&stale), Err(Errno::Stale));
    let applied = serve(&layers, &log, &caller(true), &mtu(""));
    assert!(decode_reply(&applied)
        .expect("applied")
        .contains("wan.mtu 1400"));
}

/// A replace refused at its final sync has already landed: the caller is told
/// of the refusal, and the followers are still told the document moved.
#[test]
fn a_write_refused_after_it_landed_is_still_announced() {
    let layers = RefCell::new(Layers {
        landed_refusal: Some(Errno::DeviceFault),
        ..Layers::default()
    });
    let log = Recorded::default();
    let mut service = SettingsService::new(&layers, &log);
    assert!(service.moved());
    let mut reply = vec![0u8; SETTINGS_REPLY_MAX];
    let len = service.serve(
        &caller(true),
        &change(SystemConfigFile::System, &[("smb.dialect.floor", "3.1.1")]),
        &mut reply,
    );
    assert_eq!(decode_reply(&reply[..len]), Err(Errno::DeviceFault));
    assert!(service.written(), "what landed is compared again");
    assert!(service.moved(), "and is a move");
}

/// A change to what the document already holds renders the same text, which
/// is answered without replacing the file or announcing a move.
#[test]
fn a_change_to_what_already_stands_writes_nothing() {
    let layers = RefCell::new(Layers::default());
    let log = Recorded::default();
    let mut service = SettingsService::new(&layers, &log);
    let floor = change(SystemConfigFile::System, &[("smb.dialect.floor", "3.1.1")]);
    let mut reply = vec![0u8; SETTINGS_REPLY_MAX];
    let first = service.serve(&caller(true), &floor, &mut reply);
    let written = decode_reply(&reply[..first]).map(String::from);
    assert_eq!(layers.borrow().replaced, 1);
    assert!(service.moved());
    let again = service.serve(&caller(true), &floor, &mut reply);
    assert_eq!(decode_reply(&reply[..again]).map(String::from), written);
    assert_eq!(layers.borrow().replaced, 1, "nothing replaced");
    assert!(!service.written());
}

#[test]
fn the_documents_moving_is_told_once_however_they_moved() {
    let layers = RefCell::new(Layers {
        image: [Some(String::from("cache.all on\n")), None, None],
        ..Layers::default()
    });
    let log = Recorded::default();
    let mut service = SettingsService::new(&layers, &log);
    assert!(
        service.moved(),
        "nothing a follower read before is vouched for"
    );
    assert!(!service.moved(), "and nothing has moved since");

    let mut reply = vec![0u8; SETTINGS_REPLY_MAX];
    let _ = service.serve(
        &caller(true),
        &change(SystemConfigFile::System, &[("smb.dialect.floor", "3.1.1")]),
        &mut reply,
    );
    assert!(service.written(), "a change is written");
    assert!(service.moved(), "a change written is a move");
    assert!(!service.written(), "and the reading answered it");
    let _ = service.serve(&caller(true), &read(SystemConfigFile::System), &mut reply);
    assert!(!service.written(), "a read writes nothing");
    assert!(!service.moved(), "a read is not");

    // The volume holding the administrator's layer arriving: what the
    // documents hold changes under the service without its writing anything.
    layers.borrow_mut().administrator[slot(SystemConfigFile::Network)] =
        Some(String::from(SHIPPED_NETWORK));
    assert!(service.moved());
    layers.borrow_mut().read_refusal = Some(Errno::MediumError);
    assert!(
        service.moved(),
        "a document that cannot be read has moved too"
    );
    assert!(!service.moved());
}

/// A rendezvous holding `waiting` calls of one request from callers the
/// kernel attests as `attested`, recording every answer.
struct Queue {
    waiting: std::collections::VecDeque<(u64, Vec<u8>)>,
    attested: Result<Origin, Errno>,
    stopped: bool,
    answered: Vec<(u64, Vec<u8>)>,
}

impl Queue {
    fn of(calls: usize, request: &[u8], attested: Result<Origin, Errno>) -> Self {
        Self {
            waiting: (0..calls)
                .map(|ticket| (ticket as u64, request.to_vec()))
                .collect(),
            attested,
            stopped: false,
            answered: Vec::new(),
        }
    }
}

impl super::Rendezvous for Queue {
    fn next(&mut self, request: &mut [u8]) -> Result<Option<super::Waiting>, Errno> {
        if self.stopped {
            return Err(Errno::NotFound);
        }
        Ok(self.waiting.pop_front().map(|(ticket, bytes)| {
            request[..bytes.len()].copy_from_slice(&bytes);
            super::Waiting {
                ticket,
                len: bytes.len(),
            }
        }))
    }

    fn origin(&self, _: u64) -> Result<Origin, Errno> {
        self.attested
    }

    fn answer(&mut self, ticket: u64, reply: &[u8]) {
        self.answered.push((ticket, reply.to_vec()));
    }
}

/// One wake answers at most [`CALLS_PER_WAKE`](super::CALLS_PER_WAKE) calls,
/// the rest left waiting for the next, each answered as `serve` answers it.
#[test]
fn a_wake_answers_a_bounded_batch_and_leaves_the_rest_waiting() {
    let layers = RefCell::new(Layers::default());
    let log = Recorded::default();
    let mut service = SettingsService::new(&layers, &log);
    let request = read(SystemConfigFile::System);
    let mut queue = Queue::of(super::CALLS_PER_WAKE + 3, &request, Ok(caller(true)));
    let (mut into, mut reply) = (vec![0; SETTINGS_REQUEST_MAX], vec![0; SETTINGS_REPLY_MAX]);
    assert!(service.answer_calls(&mut queue, &mut into, &mut reply));
    assert_eq!(queue.answered.len(), super::CALLS_PER_WAKE);
    assert_eq!(queue.waiting.len(), 3, "the rest keep the rendezvous ready");
    let expected = serve(&layers, &log, &caller(true), &request);
    assert!(queue.answered.iter().all(|(_, answer)| *answer == expected));
    assert!(service.answer_calls(&mut queue, &mut into, &mut reply));
    assert_eq!(queue.answered.len(), super::CALLS_PER_WAKE + 3);
    assert!(
        service.answer_calls(&mut queue, &mut into, &mut reply),
        "none waiting"
    );
}

/// A caller the kernel will not attest is refused and recorded, and the
/// calls behind it still answered; a rendezvous that stops receiving ends
/// the service's serving, recorded.
#[test]
fn an_unattested_call_is_refused_and_a_dead_rendezvous_is_reported() {
    let layers = RefCell::new(Layers::default());
    let log = Recorded::default();
    let mut service = SettingsService::new(&layers, &log);
    let mut queue = Queue::of(2, &read(SystemConfigFile::System), Err(Errno::Stale));
    let (mut into, mut reply) = (vec![0; SETTINGS_REQUEST_MAX], vec![0; SETTINGS_REPLY_MAX]);
    assert!(service.answer_calls(&mut queue, &mut into, &mut reply));
    let refused = tairix_abi::reply::encode_status_reply(Err(Errno::PermissionDenied));
    assert_eq!(
        queue.answered,
        [(0, refused.to_vec()), (1, refused.to_vec())],
        "each refused, none skipped"
    );
    assert_eq!(
        log.0
            .borrow()
            .iter()
            .filter(|(id, ..)| *id == events::ORIGIN_UNREADABLE)
            .count(),
        2
    );
    queue.stopped = true;
    assert!(!service.answer_calls(&mut queue, &mut into, &mut reply));
    assert!(log
        .0
        .borrow()
        .iter()
        .any(|(id, ..)| *id == events::SERVICE_UNAVAILABLE));
}
