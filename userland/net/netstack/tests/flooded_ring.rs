//! One pump against a receive ring its driver keeps refilling.
//!
//! A driver process harvests into the shared ring on its own interrupt while
//! the stack reads it, so the two sides run at once. This is the only place
//! that situation can be built: the stack and the driver each bind their own
//! view over one region, as two processes map one `shm` object, which takes
//! `unsafe` the stack's own crate forbids.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;

use tairix_abi::driver::net::{
    Attachment, DeviceFacts, LinkMedium, LinkState, MacAddress, McastFilter, NetOffloads,
    ETHERNET_FRAME_LEN,
};
use tairix_abi::driver::net_channel::RxFilterPolicy;
use tairix_abi::driver::net_ring::{FrameRings, RingGeometry, ServiceReport};
use tairix_abi::driver::shared::SharedBytes;
use tairix_abi::driver::BufferClass;
use tairix_abi::net_ipc::IF_NAME_LEN;
use tairix_abi::{Duration64, Errno};
use tairix_fuzzseed::region::SharedRegion;
use tairix_net::iface::RandomSource;
use tairix_netstack::{FrameService, Netstack, ServiceHint};

/// Ring geometry: sixteen slots each way, one receive queue.
const GEOMETRY: RingGeometry =
    match RingGeometry::new(16, 16, ETHERNET_FRAME_LEN, ETHERNET_FRAME_LEN, 1) {
        Ok(geometry) => geometry,
        Err(_) => panic!("valid geometry"),
    };

/// The attachment the device is on, and every frame it delivers was heard on.
const ATTACHED: u32 = 1;

#[derive(Debug)]
struct FixedRandom;

impl RandomSource for FixedRandom {
    fn fill_random(&mut self, out: &mut [u8]) {
        out.fill(0xA5);
    }
}

fn facts() -> DeviceFacts {
    DeviceFacts {
        mac: MacAddress([0x02, 0xAA, 0, 0, 0, 1]),
        medium: LinkMedium::Ethernet,
        permanent: MacAddress([0x02, 0xAA, 0, 0, 0, 1]),
        attachment: Attachment {
            generation: ATTACHED,
            ..Attachment::default()
        },
        mtu: 1500,
        link: LinkState::Up,
        offloads: NetOffloads::empty(),
        rx_queues: 1,
        max_tx_frame: ETHERNET_FRAME_LEN,
        multicast_filter: McastFilter::Unfiltered,
    }
}

fn if_name() -> [u8; IF_NAME_LEN] {
    let mut out = [0u8; IF_NAME_LEN];
    out[..4].copy_from_slice(b"eth0");
    out
}

/// The stack's side of a region a driver thread fills concurrently.
struct FloodedService {
    shared: Arc<SharedRegion>,
}

impl FrameService for FloodedService {
    fn geometry(&self) -> RingGeometry {
        GEOMETRY
    }

    fn class(&self) -> BufferClass {
        BufferClass::NonSensitive
    }

    fn region(&mut self) -> SharedBytes<'_> {
        // SAFETY: the stack is the receive ring's sole consumer and the
        // transmit ring's sole producer; the driver thread takes neither role.
        unsafe { self.shared.view() }
    }

    fn service(&mut self) -> Result<ServiceReport, Errno> {
        Ok(ServiceReport {
            link: LinkState::Up,
            attachment: ATTACHED,
            ..ServiceReport::default()
        })
    }

    fn facts(&mut self) -> Result<DeviceFacts, Errno> {
        Ok(facts())
    }

    fn receive_needs_doorbell(&self) -> bool {
        false
    }

    fn set_multicast_groups(&mut self, _groups: &[MacAddress]) -> Result<(), Errno> {
        Ok(())
    }

    fn set_rx_filter(&mut self, _policy: RxFilterPolicy) -> Result<(), Errno> {
        Ok(())
    }
}

/// Regression: a pass read a receive ring until it found it empty, so a
/// driver refilling it as fast as the stack read held the stack's loop on one
/// interface for as long as the flood lasted. Whether the driver thread runs
/// during the pass is the scheduler's choice, so the bound itself is checked
/// under every interleaving by `tairix-abi`'s loom model of
/// `FrameRing::take_pass`; this is the pump driving it end to end.
#[test]
fn one_pass_takes_at_most_a_ring_from_a_ring_its_driver_keeps_filling() {
    let shared = Arc::new(SharedRegion::zeroed(GEOMETRY.region_len()));
    let stop = Arc::new(AtomicBool::new(false));
    let flood = GEOMETRY.rx_slots() * 64;
    let driver = {
        let (shared, stop) = (Arc::clone(&shared), Arc::clone(&stop));
        thread::spawn(move || {
            // SAFETY: this thread is the receive ring's sole producer and
            // touches no other ring.
            let region = unsafe { shared.view() };
            let mut rings =
                FrameRings::bind(region, GEOMETRY, BufferClass::NonSensitive).expect("bind");
            let rx = rings.rx_ring(0).expect("rx0");
            let mut pushed = 0;
            while pushed < flood && !stop.load(Ordering::Acquire) {
                match rx.push(ATTACHED, &[0u8; 60]) {
                    Ok(()) => pushed += 1,
                    Err(_) => thread::yield_now(),
                }
            }
        })
    };
    let mut stack = Netstack::new(
        Box::new(|| Box::new(FixedRandom) as Box<dyn RandomSource>),
        Box::new(|| Box::new(|| 0u32) as Box<dyn FnMut() -> u32>),
        tairix_hash::HashSeed::from_words(0xF10E_5EED_0000_0001, 0xF10E_5EED_0000_0002),
    );
    stack
        .add_interface(if_name(), facts(), 0, Duration64::from_secs(0))
        .expect("add interface");
    let mut fs = FloodedService {
        shared: Arc::clone(&shared),
    };
    // The pass starts against a full ring its driver is waiting to refill.
    while !FrameRings::bind(fs.region(), GEOMETRY, BufferClass::NonSensitive)
        .expect("bind")
        .rx_ring(0)
        .expect("rx0")
        .is_full()
        .expect("counters")
    {
        thread::yield_now();
    }
    stack
        .service_interface(
            if_name(),
            &mut fs,
            Duration64::from_secs(1),
            ServiceHint::default(),
        )
        .expect("pump");
    stop.store(true, Ordering::Release);
    driver.join().expect("driver");
    let taken = stack.counters_records(0, 8)[0].counters.rx_frames;
    assert!(
        taken <= u64::from(GEOMETRY.rx_slots()),
        "{taken} frames in one pass"
    );
}
