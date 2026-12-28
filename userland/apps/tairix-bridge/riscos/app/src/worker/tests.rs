use alloc::rc::Rc;
use alloc::string::String;
use core::cell::RefCell;

use tairix_hash::HashSeed;
use tairix_reclaim::pressure::Unpressured;
use tairix_riscos_kernel::clock::Moment;
use tairix_riscos_kernel::desktop::{DesktopFont, DesktopScreen};
use tairix_riscos_kernel::input::InputEvent;
use tairix_riscos_kernel::machine::Machine;
use tairix_riscos_kernel::memory::layout::{RISC_OS_5, SHARED};
use tairix_riscos_kernel::memory::policy::Ceiling;
use tairix_riscos_kernel::os::{Ending, Kernel, Model, Pulse, Regs};
use tairix_riscos_kernel::relay::{Relayed, Side};
use tairix_riscos_kernel::swi::os::MODULE;
use tairix_riscos_kernel::swi::X;
use tairix_riscos_session::protocol::Platform;

use super::*;

/// The bands a test's worker reported, in order.
#[derive(Clone, Default)]
struct Reported(Rc<RefCell<Vec<PressureBand>>>);

impl Memory for Reported {
    fn gauge(&self) -> &'static (dyn PressureGauge + 'static) {
        &Unpressured
    }

    fn report(&self, band: PressureBand) {
        self.0.borrow_mut().push(band);
    }
}

/// A host with nothing for the guest: no input, no time passing, no discs.
struct Idle;

impl Host for Idle {
    fn monotonic(&mut self) -> Moment {
        Moment::START
    }

    fn real_time(&mut self) -> u64 {
        0x58_0000_0000
    }

    fn pulse(&mut self) -> Pulse {
        Pulse::Continue
    }

    fn wait(&mut self, _: Option<Moment>, _: Ending) -> Pulse {
        Pulse::Stop
    }

    fn input(&mut self) -> Option<InputEvent> {
        None
    }

    fn relay(&mut self, _: Side, _: &[u8], _: &mut Vec<u8>, _: bool) -> Relayed {
        Relayed::Failed
    }
}

fn started(zone: Option<(Vec<u8>, String)>) -> Started {
    Started {
        ceiling: Ceiling::derive(256 << 20),
        memo_pages: 16,
        zone,
        font: DesktopFont::SHIPPED,
        screen: DesktopScreen::REFERENCE,
        pressure: PressureBand::Moderate,
        platform: Platform::Shared,
        cache_key: HashSeed::UNKEYED,
    }
}

fn worker() -> (Worker<Reported>, Reported) {
    let reported = Reported::default();
    (Worker::new(reported.clone()), reported)
}

#[test]
fn a_session_starts_with_every_crate_s_modules_together() {
    let (mut worker, reported) = worker();
    let config = worker.config(Box::new(Idle), started(None)).unwrap();
    let count: usize = MODULES.iter().map(|modules| modules.len()).sum();
    assert_eq!(config.modules.len(), count);
    assert!(Kernel::new(config).is_ok(), "the session's kernel made");
    assert_eq!(
        *reported.0.borrow(),
        [PressureBand::Moderate],
        "its start's band"
    );
}

#[test]
fn a_session_reads_the_zone_it_was_started_in() {
    let (mut worker, _) = worker();
    let store = tairix_tz::testkit::store();
    let zoned = Some((store, String::from("America/New_York")));
    let config = worker.config(Box::new(Idle), started(zoned)).unwrap();
    assert_eq!(config.zone.name(), "America/New_York");
    let config = worker.config(Box::new(Idle), started(None)).unwrap();
    assert_eq!(config.zone.name(), Zone::UTC.name(), "none: UTC");
}

#[test]
fn a_zone_the_store_does_not_hold_or_a_refused_store_is_no_session_s() {
    let (mut worker, _) = worker();
    let store = tairix_tz::testkit::store();
    let absent = Some((store.clone(), String::from("Atlantis/Capital")));
    assert_eq!(
        worker.config(Box::new(Idle), started(absent)).err(),
        Some(Unconfigured::Refused("a zone its store does not hold"))
    );
    let mut broken = store;
    broken.truncate(8);
    let refused = Some((broken, String::from("Europe/London")));
    assert_eq!(
        worker.config(Box::new(Idle), started(refused)).err(),
        Some(Unconfigured::Refused(
            "a zone store the zone reader refuses"
        ))
    );
}

#[test]
fn a_machine_mode_session_is_made_in_its_machine_s_layout_with_its_chips() {
    let (mut worker, _) = worker();
    let machine = Started {
        ceiling: Ceiling::of_pages(Machine::Archimedes.ram_pages()).unwrap(),
        platform: Platform::Machine(Machine::Archimedes),
        ..started(None)
    };
    let config = worker.config(Box::new(Idle), machine).unwrap();
    assert!(matches!(config.model, Model::Machine(Machine::Archimedes)));
    let mut kernel = Kernel::new(config).expect("the machine's kernel made");
    assert_eq!(kernel.os().release_answers(), Machine::Archimedes.release());
    let config = worker.config(Box::new(Idle), started(None)).unwrap();
    assert!(
        core::ptr::eq(config.model.layout(), &raw const SHARED),
        "outside machine mode"
    );
    assert!(config.chips.is_some(), "the chips' absence");
    let wide = Started {
        platform: Platform::Bits32,
        ..started(None)
    };
    let config = worker.config(Box::new(Idle), wide).unwrap();
    assert!(
        core::ptr::eq(config.model.layout(), &raw const RISC_OS_5),
        "a 32-bit program's own"
    );
    assert!(matches!(config.model, Model::RiscOs5 { .. }));
    assert!(
        config.chips.is_none(),
        "a 32-bit program's stray access aborts, no machine mode to offer it"
    );
    assert!(Kernel::new(config).is_ok());
}

/// The titles of the ROM modules `kernel` left dormant at reset, as
/// `OS_Module` 20 lists them.
fn dormant(kernel: &mut Kernel) -> Vec<String> {
    let mut os = kernel.os();
    let mut dormant = Vec::new();
    let mut regs = Regs::default();
    regs.r[2] = u32::MAX;
    loop {
        regs.r[0] = 20;
        if os.perform(X | MODULE, &mut regs).is_err() {
            return dormant;
        }
        if regs.r[4] == 0 {
            let mut title = [0u8; 64];
            os.read_bytes(regs.r[3], &mut title).unwrap();
            let end = title.iter().position(|&b| b == 0).unwrap();
            dormant.push(String::from_utf8(title[..end].to_vec()).unwrap());
        }
    }
}

/// Each layout a session is made in has room for every module's areas, so
/// every module starts at reset but RamFS, which waits for its empty RAM
/// disc to be given room.
#[test]
fn every_module_starts_at_reset_in_each_layout() {
    let machine = Started {
        ceiling: Ceiling::of_pages(Machine::Archimedes.ram_pages()).unwrap(),
        platform: Platform::Machine(Machine::Archimedes),
        ..started(None)
    };
    let wide = Started {
        platform: Platform::Bits32,
        ..started(None)
    };
    for started in [started(None), wide, machine] {
        let platform = started.platform;
        let (mut worker, _) = worker();
        let config = worker.config(Box::new(Idle), started).unwrap();
        let mut kernel = Kernel::new(config).unwrap();
        assert_eq!(dormant(&mut kernel), ["RamFS"], "{platform:?}");
    }
}

#[test]
fn the_machine_s_pressure_is_handed_on() {
    let (mut worker, reported) = worker();
    worker.pressure(PressureBand::Critical);
    assert_eq!(*reported.0.borrow(), [PressureBand::Critical]);
}

/// A session's caches are keyed as its front end began it, the worker
/// drawing no key of its own.
#[test]
fn a_session_s_caches_are_keyed_as_its_front_end_began_it() {
    let (mut worker, _) = worker();
    let key = HashSeed::from_words(0x5441_4952_6958_0001, 0x5441_4952_6958_0002);
    let keyed = Started {
        cache_key: key,
        ..started(None)
    };
    let config = worker.config(Box::new(Idle), keyed).unwrap();
    assert_eq!(config.cache_key.words(), key.words());
}
