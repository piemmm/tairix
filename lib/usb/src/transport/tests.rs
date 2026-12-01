//! Unit tests for the URB transport seam: a control-IN and an interrupt-IN
//! round-trip through the client → `drive_urb`/`frame_completion` → mock
//! engine path, and the fail-closed validation `drive_urb` applies before the
//! engine is ever touched.
//!
//! The host double is *synchronous* (an in-process call cannot wait for a
//! controller interrupt), so it maps `drive_urb`'s asynchronous `Ok(None)`
//! ("interrupt-IN report not arrived yet") to a retryable
//! [`Errno::WouldBlock`] completion. In the live HCD that same `Ok(None)`
//! holds the caller's URB call outstanding until the completion interrupt
//! fires (`plans/USB.md` §1.1).

extern crate alloc;

use alloc::rc::Rc;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::num::NonZeroU32;

use super::{
    control_permitted, drive_urb, frame_completion, on_own_endpoint, read_configuration,
    read_serial_number, ConfigurationError, Deadline, DeviceSerial, IsoSlotDone, IsoStreamShape,
    UrbCall, UrbClient, UrbDone, UrbEngine, UrbLink, UrbScope, CTRL_DATA_LEN,
};
use crate::device::SerialNumber;
use tairix_abi::reply::encode_status_reply;
use tairix_abi::usb_urb::{
    IsoGrant, IsoLayout, IsoStartParams, ReportCompletion, UrbRequest, UsbDirection, UsbRequest,
    UsbSpeed, UsbTransferType, URB_COMPLETION_LEN, USB_REPLY_MAX_LEN, USB_REQUEST_MAX_LEN,
};
use tairix_abi::{DriverError, Errno};
use tairix_inline::BitSet256;

/// The deadline every bulk and control transfer here carries, long past
/// anything a test waits.
const TIMEOUT: NonZeroU32 = NonZeroU32::MIN.saturating_add(999);

/// A clock that never moves, so a deadline from it has all of its budget left.
fn frozen_clock() -> u64 {
    0
}

/// A deadline a second away on [`frozen_clock`].
fn deadline() -> Deadline {
    Deadline::after(tairix_abi::time::NANOS_PER_SEC_U64, frozen_clock)
}

/// The scope of a node governing `interfaces` with `endpoints`.
fn scope_of(interfaces: &[u8], endpoints: u32) -> UrbScope {
    let mut set = BitSet256::new();
    for &interface in interfaces {
        set.insert(u16::from(interface));
    }
    UrbScope {
        interfaces: set,
        endpoints,
    }
}

/// A controllable [`UrbEngine`] double: a control-IN transfer copies a fixed
/// response into the caller's buffer, interrupt-IN delivers queued reports
/// once each then reports "nothing pending", and the bulk pair mirrors the
/// live engine's arm-then-reap shape (first drive arms and returns `None`,
/// a later drive completes) with a one-shot STALL knob. Records its call
/// counts so a test can prove a rejected URB never reaches it.
struct MockEngine {
    control_response: Vec<u8>,
    reports: Vec<Vec<u8>>,
    control_calls: usize,
    interrupt_calls: usize,
    /// SETUP packets delivered by completed no-data control-OUT transfers.
    no_data_setups: Vec<[u8; 8]>,
    /// Completed control-OUT data-stage transfers: SETUP + payload.
    control_out_transfers: Vec<([u8; 8], Vec<u8>)>,
    /// Queued device responses for bulk-IN, delivered one per completed TD.
    bulk_in_data: Vec<Vec<u8>>,
    /// Bytes each completed bulk-OUT TD delivered to the device.
    bulk_out_sink: Vec<Vec<u8>>,
    /// An armed bulk-IN TD's requested length, `None` when idle.
    bulk_in_armed: Option<usize>,
    /// An armed bulk-OUT TD's staged bytes, `None` when idle.
    bulk_out_armed: Option<Vec<u8>>,
    /// When set, the next reaped bulk TD STALLs (consumed once).
    stall_next_bulk: bool,
    bulk_calls: usize,
    /// The interface the mock serves.
    scope: UrbScope,
    /// The `request` each interrupt-IN poll carried, and the buffer it was
    /// handed.
    interrupt_requests: Vec<(usize, usize)>,
    /// The interface and stream operations it was asked to perform.
    operations: Vec<UsbRequest>,
    /// The URBs it was told to abandon at their deadline.
    abandoned: Vec<UrbRequest>,
    /// The endpoint addresses whose halt it was asked to clear.
    cleared: Vec<u8>,
    /// The endpoint addresses whose buffered reports it was asked to drop.
    discarded: Vec<u8>,
}

/// The interface's bulk endpoint numbers the mock serves; its interrupt-IN
/// endpoint is endpoint 3.
const BULK_IN_ENDPOINT: u8 = 1;
const BULK_OUT_ENDPOINT: u8 = 2;
const INTERRUPT_ENDPOINT: u8 = 3;

/// The instant the test doubles say an interrupt-IN report was captured at.
const REPORT_CAPTURED_NS: u64 = 0x5EED_0000_0042;

/// Device Context Indices of the mock interface's three endpoints.
const MOCK_ENDPOINTS: u32 = 1 << 3 | 1 << 4 | 1 << 7;

impl MockEngine {
    fn new() -> Self {
        Self {
            control_response: Vec::new(),
            reports: Vec::new(),
            control_calls: 0,
            interrupt_calls: 0,
            no_data_setups: Vec::new(),
            control_out_transfers: Vec::new(),
            bulk_in_data: Vec::new(),
            bulk_out_sink: Vec::new(),
            bulk_in_armed: None,
            bulk_out_armed: None,
            stall_next_bulk: false,
            bulk_calls: 0,
            scope: scope_of(&[0], MOCK_ENDPOINTS),
            interrupt_requests: Vec::new(),
            operations: Vec::new(),
            abandoned: Vec::new(),
            cleared: Vec::new(),
            discarded: Vec::new(),
        }
    }
}

impl UrbEngine for MockEngine {
    fn abandon(&mut self, urb: &UrbRequest) -> Result<(), DriverError> {
        self.abandoned.push(*urb);
        Ok(())
    }

    fn clear_halt(&mut self, endpoint: u8) -> Result<Option<()>, DriverError> {
        self.cleared.push(endpoint);
        Ok(Some(()))
    }

    fn discard_reports(&mut self, endpoint: u8) -> Result<(), DriverError> {
        self.discarded.push(endpoint);
        Ok(())
    }

    fn control_in(
        &mut self,
        _setup: [u8; 8],
        data: &mut [u8],
    ) -> Result<Option<usize>, DriverError> {
        self.control_calls += 1;
        let n = self.control_response.len().min(data.len());
        data[..n].copy_from_slice(&self.control_response[..n]);
        Ok(Some(n))
    }

    fn control_no_data(&mut self, setup: [u8; 8]) -> Result<Option<()>, DriverError> {
        self.no_data_setups.push(setup);
        Ok(Some(()))
    }

    fn control_out(&mut self, setup: [u8; 8], data: &[u8]) -> Result<Option<()>, DriverError> {
        self.control_out_transfers.push((setup, data.to_vec()));
        Ok(Some(()))
    }

    fn scope(&self) -> Option<UrbScope> {
        Some(self.scope)
    }

    fn interrupt_in(
        &mut self,
        endpoint: u8,
        request: usize,
        data: &mut [u8],
    ) -> Result<Option<ReportCompletion>, DriverError> {
        if endpoint != INTERRUPT_ENDPOINT {
            return Err(DriverError::OutOfRange);
        }
        self.interrupt_calls += 1;
        self.interrupt_requests.push((request, data.len()));
        if self.reports.is_empty() {
            return Ok(None);
        }
        let report = self.reports.remove(0);
        let n = report.len().min(data.len());
        data[..n].copy_from_slice(&report[..n]);
        Ok(Some(ReportCompletion {
            transferred: u32::try_from(n).map_err(|_| DriverError::LengthOutOfRange)?,
            captured_ns: REPORT_CAPTURED_NS,
        }))
    }

    fn bulk_in(&mut self, endpoint: u8, data: &mut [u8]) -> Result<Option<usize>, DriverError> {
        self.bulk_calls += 1;
        if endpoint != BULK_IN_ENDPOINT {
            return Err(DriverError::OutOfRange);
        }
        if self.bulk_in_armed.is_none() {
            self.bulk_in_armed = Some(data.len());
            return Ok(None);
        }
        self.bulk_in_armed = None;
        if self.stall_next_bulk {
            self.stall_next_bulk = false;
            return Err(DriverError::EndpointStalled);
        }
        if self.bulk_in_data.is_empty() {
            return Ok(None);
        }
        let response = self.bulk_in_data.remove(0);
        let n = response.len().min(data.len());
        data[..n].copy_from_slice(&response[..n]);
        Ok(Some(n))
    }

    fn bulk_out(&mut self, endpoint: u8, data: &[u8]) -> Result<Option<usize>, DriverError> {
        self.bulk_calls += 1;
        if endpoint != BULK_OUT_ENDPOINT {
            return Err(DriverError::OutOfRange);
        }
        if self.bulk_out_armed.is_none() {
            self.bulk_out_armed = Some(data.to_vec());
            return Ok(None);
        }
        let staged = self.bulk_out_armed.take().unwrap_or_default();
        if self.stall_next_bulk {
            self.stall_next_bulk = false;
            return Err(DriverError::EndpointStalled);
        }
        let n = staged.len();
        self.bulk_out_sink.push(staged);
        Ok(Some(n))
    }

    fn set_interface(&mut self, interface: u8, alternate: u8) -> Result<Option<()>, DriverError> {
        self.operations.push(UsbRequest::SetInterface {
            interface,
            alternate,
        });
        if self.scope.governs(interface) {
            Ok(Some(()))
        } else {
            Err(DriverError::NotFound)
        }
    }

    fn claim_interface(&mut self, interface: u8) -> Result<(), DriverError> {
        self.operations
            .push(UsbRequest::ClaimInterface { interface });
        self.scope.interfaces.insert(u16::from(interface));
        Ok(())
    }

    fn iso_queue(&mut self, endpoint: u8, slot: u16, _region: &[u8]) -> Result<(), DriverError> {
        self.operations
            .push(UsbRequest::IsoQueue { endpoint, slot });
        Ok(())
    }

    fn iso_stop(&mut self, endpoint: u8) -> Result<Option<()>, DriverError> {
        self.operations.push(UsbRequest::IsoStop { endpoint });
        Err(DriverError::NotFound)
    }
}

/// An in-process [`UrbCall`] that routes a URB straight through
/// [`drive_urb`]/[`frame_completion`] over a shared buffer — the host stand-in
/// for the kernel IPC call the class driver issues. The shared buffer is the
/// single memory both sides see.
struct DirectCall {
    engine: Rc<RefCell<MockEngine>>,
    buffer: Rc<RefCell<Vec<u8>>>,
}

impl UrbCall for DirectCall {
    fn call(&mut self, request: &[u8], reply: &mut [u8]) -> Result<usize, Errno> {
        let mut buffer = self.buffer.borrow_mut();
        let mut engine = self.engine.borrow_mut();
        let status = |result: Result<(), DriverError>, reply: &mut [u8]| {
            let frame = encode_status_reply(result.map_err(DriverError::as_errno));
            reply[..frame.len()].copy_from_slice(&frame);
            Ok(frame.len())
        };
        match UsbRequest::decode(request) {
            // The synchronous host double surfaces a not-yet-ready
            // interrupt-IN (`Ok(None)`) as the retryable `WouldBlock`; the
            // live HCD instead holds the call outstanding until its
            // completion interrupt.
            Ok(UsbRequest::Transfer(urb)) => {
                let result = match drive_urb(&urb, &mut buffer, &mut *engine) {
                    Ok(Some(transferred)) => Ok(transferred),
                    Ok(None) => Err(Errno::WouldBlock),
                    Err(err) => Err(err),
                };
                frame_completion(reply, result)
            }
            Ok(UsbRequest::SetInterface {
                interface,
                alternate,
            }) => status(
                engine.set_interface(interface, alternate).map(|_| ()),
                reply,
            ),
            Ok(UsbRequest::ClaimInterface { interface }) => {
                status(engine.claim_interface(interface), reply)
            }
            Ok(UsbRequest::IsoQueue { endpoint, slot }) => {
                status(engine.iso_queue(endpoint, slot, &buffer), reply)
            }
            Ok(UsbRequest::IsoStop { endpoint }) => {
                status(engine.iso_stop(endpoint).map(|_| ()), reply)
            }
            Ok(UsbRequest::IsoStart(_)) => status(Err(DriverError::Unsupported), reply),
            Ok(UsbRequest::ClearHalt { endpoint }) => {
                let frame = encode_status_reply(
                    on_own_endpoint(endpoint, &mut *engine, UrbEngine::clear_halt).map(|_| ()),
                );
                reply[..frame.len()].copy_from_slice(&frame);
                Ok(frame.len())
            }
            Ok(UsbRequest::DiscardReports { endpoint }) => {
                let frame = encode_status_reply(on_own_endpoint(
                    endpoint,
                    &mut *engine,
                    UrbEngine::discard_reports,
                ));
                reply[..frame.len()].copy_from_slice(&frame);
                Ok(frame.len())
            }
            Err(err) => frame_completion(reply, Err(err)),
        }
    }
}

/// Serve one URB directly (no client), returning the decoded completion. Used
/// by the fail-closed tests, which assert on the in-band errno.
fn serve_one(urb: &UrbRequest, buffer_len: usize, engine: &mut MockEngine) -> Result<u32, Errno> {
    let mut buffer = vec![0u8; buffer_len];
    let mut reply = [0u8; USB_REPLY_MAX_LEN];
    let result = match drive_urb(urb, &mut buffer, engine) {
        Ok(Some(transferred)) => Ok(transferred),
        Ok(None) => Err(Errno::WouldBlock),
        Err(err) => Err(err),
    };
    let len = frame_completion(&mut reply, result).expect("frames a reply");
    tairix_abi::usb_urb::decode_completion(&reply[..len])
}

#[test]
fn control_in_round_trips_through_the_client() {
    let engine = Rc::new(RefCell::new(MockEngine::new()));
    let descriptor = vec![0x12, 0x01, 0x00, 0x02, 0x00, 0x00, 0x00, 0x40];
    engine.borrow_mut().control_response = descriptor.clone();
    let buffer = Rc::new(RefCell::new(vec![0u8; 64]));

    let mut client = UrbClient::new(DirectCall {
        engine: engine.clone(),
        buffer: buffer.clone(),
    });

    // A GET_DESCRIPTOR(device) SETUP packet for its first eight bytes.
    let setup = [0x80, 0x06, 0x00, 0x01, 0x00, 0x00, 0x08, 0x00];
    let transferred = client
        .control_in(setup, 8, TIMEOUT)
        .expect("control-IN completes");
    assert_eq!(transferred, 8);
    // The device's bytes landed in the shared buffer the class driver reads.
    assert_eq!(&buffer.borrow()[..8], &descriptor[..]);
    assert_eq!(engine.borrow().control_calls, 1);
}

#[test]
fn interrupt_in_round_trips_and_then_reports_would_block() {
    let engine = Rc::new(RefCell::new(MockEngine::new()));
    let report = vec![0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00];
    engine.borrow_mut().reports = vec![report.clone()];
    let buffer = Rc::new(RefCell::new(vec![0u8; 8]));

    let mut client = UrbClient::new(DirectCall {
        engine: engine.clone(),
        buffer: buffer.clone(),
    });

    // The first poll delivers the queued report, and when it was captured.
    let delivered = client
        .interrupt_in(INTERRUPT_ENDPOINT, 8, None)
        .expect("interrupt-IN completes");
    assert_eq!(
        delivered,
        ReportCompletion {
            transferred: 8,
            captured_ns: REPORT_CAPTURED_NS
        }
    );
    assert_eq!(&buffer.borrow()[..8], &report[..]);

    // With nothing pending, a non-blocking poll fails closed with the
    // retryable `WouldBlock` rather than fabricating a report.
    assert_eq!(
        client.interrupt_in(INTERRUPT_ENDPOINT, 8, None),
        Err(Errno::WouldBlock)
    );
    assert_eq!(engine.borrow().interrupt_calls, 2);
}

#[test]
fn an_interrupt_poll_names_its_length_and_receives_the_whole_buffer() {
    let mut engine = MockEngine::new();
    engine.reports = vec![vec![7; 40]];
    let urb = UrbRequest {
        endpoint: INTERRUPT_ENDPOINT,
        transfer_type: UsbTransferType::Interrupt,
        direction: UsbDirection::In,
        length: 9,
        setup: [0; 8],
        timeout_ms: None,
    };
    assert_eq!(
        serve_one(&urb, 64, &mut engine),
        Ok(40),
        "a report may outrun the request"
    );
    assert_eq!(engine.interrupt_requests, [(9, 64)]);
}

#[test]
fn an_interrupt_poll_on_another_interfaces_endpoint_is_refused() {
    let mut engine = MockEngine::new();
    for endpoint in [4, 2] {
        let urb = UrbRequest {
            endpoint,
            transfer_type: UsbTransferType::Interrupt,
            direction: UsbDirection::In,
            length: 8,
            setup: [0; 8],
            timeout_ms: None,
        };
        assert_eq!(
            serve_one(&urb, 8, &mut engine),
            Err(Errno::OutOfRange),
            "endpoint {endpoint}"
        );
    }
    assert_eq!(engine.interrupt_calls, 0);
}

/// A control-IN URB carrying `setup` for its own `wLength`.
fn control(setup: [u8; 8]) -> UrbRequest {
    let length = u32::from(u16::from_le_bytes([setup[6], setup[7]]));
    UrbRequest {
        endpoint: 0,
        transfer_type: UsbTransferType::Control,
        direction: if setup[0] & 0x80 != 0 {
            UsbDirection::In
        } else {
            UsbDirection::Out
        },
        length,
        setup,
        timeout_ms: None,
    }
}

#[test]
fn a_class_driver_may_read_the_device_and_drive_its_own_interface() {
    let scope = scope_of(&[2], MOCK_ENDPOINTS);
    let permitted = |setup: [u8; 8]| {
        let urb = control(setup);
        control_permitted(setup, urb.direction, urb.length, scope)
    };
    // Device, configuration and string descriptors; device and own endpoint status.
    assert!(permitted([0x80, 0x06, 0x00, 0x02, 0x00, 0x00, 0x22, 0x00]));
    assert!(permitted([0x80, 0x06, 0x02, 0x03, 0x09, 0x04, 0xFF, 0x00]));
    assert!(permitted([0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00]));
    assert!(permitted([0x82, 0x00, 0x00, 0x00, 0x83, 0x00, 0x02, 0x00]));
    // The HID report descriptor, and HID class requests, on its own interface.
    assert!(permitted([0x81, 0x06, 0x00, 0x22, 0x02, 0x00, 0x40, 0x01]));
    assert!(permitted([0x21, 0x0B, 0x01, 0x00, 0x02, 0x00, 0x00, 0x00]));
    assert!(permitted([0xA1, 0x01, 0x05, 0x03, 0x02, 0x00, 0x03, 0x00]));
    assert!(permitted([0x21, 0x09, 0x03, 0x03, 0x02, 0x00, 0x02, 0x00]));
    // A vendor request to its own interface.
    assert!(permitted([0xC1, 0x01, 0x00, 0x00, 0x02, 0x00, 0x04, 0x00]));
}

#[test]
fn a_class_driver_may_not_change_the_device_or_reach_a_sibling() {
    let scope = scope_of(&[2], MOCK_ENDPOINTS);
    let refused = [
        // SET_CONFIGURATION, SET_ADDRESS, SET_FEATURE(remote wakeup), SET_DESCRIPTOR.
        [0x00, 0x09, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00],
        [0x00, 0x05, 0x07, 0x00, 0x00, 0x00, 0x00, 0x00],
        [0x00, 0x03, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00],
        [0x00, 0x07, 0x00, 0x01, 0x00, 0x00, 0x12, 0x00],
        // SET_INTERFACE and SET_FEATURE on its own interface.
        [0x01, 0x0B, 0x01, 0x00, 0x02, 0x00, 0x00, 0x00],
        [0x01, 0x03, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00],
        // CLEAR_FEATURE(halt) on its own endpoint: halt recovery is the host's.
        [0x02, 0x01, 0x00, 0x00, 0x83, 0x00, 0x00, 0x00],
        // A sibling interface's report descriptor and class request.
        [0x81, 0x06, 0x00, 0x22, 0x01, 0x00, 0x40, 0x00],
        [0x21, 0x0B, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00],
        // A sibling's endpoint, a class or vendor request to the device, a
        // reserved request type.
        [0x82, 0x00, 0x00, 0x00, 0x85, 0x00, 0x02, 0x00],
        [0x20, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00],
        [0xC0, 0x01, 0x00, 0x00, 0x02, 0x00, 0x04, 0x00],
        [0xE1, 0x01, 0x00, 0x00, 0x02, 0x00, 0x04, 0x00],
    ];
    for setup in refused {
        let urb = control(setup);
        assert!(
            !control_permitted(setup, urb.direction, urb.length, scope),
            "{setup:02x?}"
        );
    }
}

#[test]
fn a_control_request_must_state_the_urbs_own_data_stage() {
    let scope = scope_of(&[0], MOCK_ENDPOINTS);
    let setup = [0x80, 0x06, 0x00, 0x01, 0x00, 0x00, 0x12, 0x00];
    assert!(control_permitted(setup, UsbDirection::In, 18, scope));
    assert!(
        !control_permitted(setup, UsbDirection::In, 8, scope),
        "a shorter URB"
    );
    assert!(
        !control_permitted(setup, UsbDirection::Out, 18, scope),
        "a reversed direction"
    );
}

#[test]
fn a_refused_control_request_never_reaches_the_engine() {
    let mut engine = MockEngine::new();
    let urb = control([0x00, 0x09, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00]);
    assert_eq!(
        serve_one(&urb, 8, &mut engine),
        Err(Errno::PermissionDenied)
    );
    assert!(engine.no_data_setups.is_empty());
    let urb = control([0x81, 0x06, 0x00, 0x22, 0x05, 0x00, 0x08, 0x00]);
    assert_eq!(
        serve_one(&urb, 8, &mut engine),
        Err(Errno::PermissionDenied)
    );
    assert_eq!(engine.control_calls, 0);
}

#[test]
fn rejects_oversize_length_before_the_engine() {
    let mut engine = MockEngine::new();
    let urb = UrbRequest {
        endpoint: 1,
        transfer_type: UsbTransferType::Interrupt,
        direction: UsbDirection::In,
        // One byte past the 8-byte shared buffer.
        length: 9,
        setup: [0; 8],
        timeout_ms: None,
    };
    assert_eq!(
        serve_one(&urb, 8, &mut engine),
        Err(Errno::LengthOutOfRange)
    );
    // The transfer never reached the engine.
    assert_eq!(engine.interrupt_calls, 0);
}

#[test]
fn rejects_interrupt_on_the_control_endpoint() {
    let mut engine = MockEngine::new();
    let urb = UrbRequest {
        endpoint: 0,
        transfer_type: UsbTransferType::Interrupt,
        direction: UsbDirection::In,
        length: 8,
        setup: [0; 8],
        timeout_ms: None,
    };
    assert_eq!(serve_one(&urb, 8, &mut engine), Err(Errno::OutOfRange));
    assert_eq!(engine.interrupt_calls, 0);
}

#[test]
fn rejects_control_on_a_device_endpoint() {
    let mut engine = MockEngine::new();
    let urb = UrbRequest {
        endpoint: 3,
        transfer_type: UsbTransferType::Control,
        direction: UsbDirection::In,
        length: 8,
        setup: [0; 8],
        timeout_ms: None,
    };
    assert_eq!(serve_one(&urb, 8, &mut engine), Err(Errno::OutOfRange));
    assert_eq!(engine.control_calls, 0);
}

#[test]
fn rejects_illegal_direction() {
    let mut engine = MockEngine::new();
    // An interrupt-OUT is not a boot-report transfer; refuse it.
    let interrupt_out = UrbRequest {
        endpoint: 1,
        transfer_type: UsbTransferType::Interrupt,
        direction: UsbDirection::Out,
        length: 8,
        setup: [0; 8],
        timeout_ms: None,
    };
    assert_eq!(
        serve_one(&interrupt_out, 8, &mut engine),
        Err(Errno::OutOfRange)
    );
    assert_eq!(engine.interrupt_calls, 0);

    // A control-OUT data stage on a device endpoint is illegal (control
    // transfers are the endpoint-0 protocol).
    let control_out_bad_endpoint = UrbRequest {
        endpoint: 1,
        transfer_type: UsbTransferType::Control,
        direction: UsbDirection::Out,
        length: 8,
        setup: [0; 8],
        timeout_ms: None,
    };
    assert_eq!(
        serve_one(&control_out_bad_endpoint, 8, &mut engine),
        Err(Errno::OutOfRange)
    );
    assert_eq!(engine.control_calls, 0);
    assert!(engine.no_data_setups.is_empty());
    assert!(engine.control_out_transfers.is_empty());
}

#[test]
fn control_out_data_stage_delivers_the_shared_buffers_bytes() {
    // The CBI ADSC path: a control-OUT whose data stage carries the shared
    // buffer's bytes to the engine, completing with the full length.
    let mut engine = MockEngine::new();
    engine.scope = scope_of(&[1], MOCK_ENDPOINTS);
    let setup = [0x21, 0x00, 0, 0, 1, 0, 12, 0];
    let request = UrbRequest {
        endpoint: 0,
        transfer_type: UsbTransferType::Control,
        direction: UsbDirection::Out,
        length: 12,
        setup,
        timeout_ms: None,
    };
    let mut data = [0u8; 12];
    data[0] = 0x28;
    let outcome = drive_urb(&request, &mut data, &mut engine).expect("served");
    assert_eq!(outcome, Some(UrbDone::Moved(12)));
    assert_eq!(engine.control_out_transfers.len(), 1);
    let (seen_setup, seen_data) = &engine.control_out_transfers[0];
    assert_eq!(seen_setup, &setup);
    assert_eq!(seen_data.as_slice(), &data[..]);
}

#[test]
fn control_no_data_round_trips_through_the_client() {
    let engine = Rc::new(RefCell::new(MockEngine::new()));
    let buffer = Rc::new(RefCell::new(vec![0u8; 8]));

    let mut client = UrbClient::new(DirectCall {
        engine: engine.clone(),
        buffer,
    });

    // A BOT Bulk-Only Mass Storage Reset SETUP packet.
    let setup = [0x21, 0xFF, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
    client
        .control_no_data(setup, TIMEOUT)
        .expect("no-data control-OUT completes");
    // The engine received exactly the SETUP packet, once.
    assert_eq!(engine.borrow().no_data_setups, vec![setup]);
    assert_eq!(engine.borrow().control_calls, 0);
}

#[test]
fn bulk_in_round_trips_through_the_client() {
    let engine = Rc::new(RefCell::new(MockEngine::new()));
    let payload = vec![0xA5u8; 16];
    engine.borrow_mut().bulk_in_data = vec![payload.clone()];
    let buffer = Rc::new(RefCell::new(vec![0u8; 16]));

    let mut client = UrbClient::new(DirectCall {
        engine: engine.clone(),
        buffer: buffer.clone(),
    });

    // The first drive arms the TD (the synchronous double surfaces the held
    // URB as the retryable `WouldBlock`); the re-drive reaps its completion.
    assert_eq!(
        client.bulk_in(BULK_IN_ENDPOINT, 16, TIMEOUT),
        Err(Errno::WouldBlock)
    );
    let transferred = client
        .bulk_in(BULK_IN_ENDPOINT, 16, TIMEOUT)
        .expect("bulk-IN completes");
    assert_eq!(transferred, 16);
    assert_eq!(&buffer.borrow()[..16], &payload[..]);
}

#[test]
fn bulk_out_round_trips_through_the_client() {
    let engine = Rc::new(RefCell::new(MockEngine::new()));
    let buffer = Rc::new(RefCell::new(vec![0x5Au8; 12]));

    let mut client = UrbClient::new(DirectCall {
        engine: engine.clone(),
        buffer: buffer.clone(),
    });

    assert_eq!(
        client.bulk_out(BULK_OUT_ENDPOINT, 12, TIMEOUT),
        Err(Errno::WouldBlock)
    );
    let transferred = client
        .bulk_out(BULK_OUT_ENDPOINT, 12, TIMEOUT)
        .expect("bulk-OUT completes");
    assert_eq!(transferred, 12);
    // The device received exactly the shared buffer's bytes.
    assert_eq!(engine.borrow().bulk_out_sink, vec![vec![0x5Au8; 12]]);
}

#[test]
fn rejects_bulk_on_the_control_endpoint() {
    let mut engine = MockEngine::new();
    let urb = UrbRequest {
        endpoint: 0,
        transfer_type: UsbTransferType::Bulk,
        direction: UsbDirection::In,
        length: 8,
        setup: [0; 8],
        timeout_ms: Some(TIMEOUT),
    };
    assert_eq!(serve_one(&urb, 8, &mut engine), Err(Errno::OutOfRange));
    assert_eq!(engine.bulk_calls, 0);
}

#[test]
fn a_wrong_bulk_endpoint_fails_closed_in_band() {
    // The engine owns the interface's endpoint map; a bulk URB naming an
    // endpoint that is not the configured one in that direction is refused
    // and the refusal framed in band.
    let mut engine = MockEngine::new();
    let urb = UrbRequest {
        endpoint: 7,
        transfer_type: UsbTransferType::Bulk,
        direction: UsbDirection::In,
        length: 8,
        setup: [0; 8],
        timeout_ms: Some(TIMEOUT),
    };
    assert_eq!(serve_one(&urb, 8, &mut engine), Err(Errno::OutOfRange));
}

#[test]
fn a_stalled_bulk_transfer_surfaces_endpoint_stalled_in_band() {
    let engine = Rc::new(RefCell::new(MockEngine::new()));
    engine.borrow_mut().stall_next_bulk = true;
    let buffer = Rc::new(RefCell::new(vec![0u8; 8]));

    let mut client = UrbClient::new(DirectCall {
        engine: engine.clone(),
        buffer,
    });

    // Arm, then reap the STALL: the completion carries the distinct
    // `EndpointStalled` so a class driver can run its own (BOT) recovery.
    assert_eq!(
        client.bulk_in(BULK_IN_ENDPOINT, 8, TIMEOUT),
        Err(Errno::WouldBlock)
    );
    assert_eq!(
        client.bulk_in(BULK_IN_ENDPOINT, 8, TIMEOUT),
        Err(Errno::EndpointStalled)
    );
}

#[test]
fn malformed_request_is_framed_in_band() {
    // A truncated request never reaches the engine and is answered with a
    // status-framed error completion the client decodes.
    let engine = Rc::new(RefCell::new(MockEngine::new()));
    let mut call = DirectCall {
        engine: engine.clone(),
        buffer: Rc::new(RefCell::new(vec![0u8; 8])),
    };
    let mut frame = [0u8; USB_REQUEST_MAX_LEN];
    let n = UsbRequest::Transfer(control([0x80, 0x06, 0, 1, 0, 0, 8, 0]))
        .encode(&mut frame)
        .expect("encodes");
    let mut reply = [0u8; URB_COMPLETION_LEN];
    let len = call.call(&frame[..n - 1], &mut reply).expect("answered");
    assert_eq!(
        tairix_abi::usb_urb::decode_completion(&reply[..len]),
        Err(Errno::LengthOutOfRange)
    );
    assert_eq!(engine.borrow().control_calls, 0);
    assert_eq!(engine.borrow().interrupt_calls, 0);
}

/// A [`UrbCall`] answering each URB from a script, recording what it was sent.
struct ScriptedCall {
    replies: Vec<Result<u32, Errno>>,
    sent: Rc<RefCell<Vec<UrbRequest>>>,
}

impl UrbCall for ScriptedCall {
    fn call(&mut self, request: &[u8], reply: &mut [u8]) -> Result<usize, Errno> {
        let Ok(UsbRequest::Transfer(urb)) = UsbRequest::decode(request) else {
            panic!("a well-formed URB");
        };
        self.sent.borrow_mut().push(urb);
        let result = if self.replies.is_empty() {
            Err(Errno::WouldBlock)
        } else {
            self.replies.remove(0)
        };
        // As the HCD frames them: an interrupt transfer delivers a report.
        let done = result.map(|transferred| match urb.transfer_type {
            UsbTransferType::Interrupt => UrbDone::Report(ReportCompletion {
                transferred,
                captured_ns: REPORT_CAPTURED_NS,
            }),
            UsbTransferType::Control | UsbTransferType::Bulk => UrbDone::Moved(transferred),
        });
        frame_completion(reply, done)
    }
}

/// A link over `shm` whose URBs complete with `replies`, and what it sends.
fn scripted_link(
    shm: &mut [u8],
    replies: Vec<Result<u32, Errno>>,
) -> (UrbLink<'_, ScriptedCall>, Rc<RefCell<Vec<UrbRequest>>>) {
    let sent = Rc::new(RefCell::new(Vec::new()));
    let call = ScriptedCall {
        replies,
        sent: sent.clone(),
    };
    (UrbLink::new(UrbClient::new(call), shm), sent)
}

#[test]
fn a_link_copies_out_what_a_control_read_delivered() {
    let mut shm: Vec<u8> = (1..=32).collect();
    let (mut link, sent) = scripted_link(&mut shm, vec![Ok(6)]);
    let mut data = [0u8; 8];
    assert_eq!(
        link.control_in([0x80, 0x06, 0, 1, 0, 0, 8, 0], &mut data, TIMEOUT),
        Ok(6)
    );
    assert_eq!(data, [1, 2, 3, 4, 5, 6, 0, 0]);
    assert_eq!(sent.borrow()[0].length, 8);
    assert_eq!(
        sent.borrow()[0].timeout_ms,
        Some(TIMEOUT),
        "the budget rides the URB"
    );
    let mut long = [0u8; 33];
    assert_eq!(
        link.control_in([0x80, 0x06, 0, 1, 0, 0, 33, 0], &mut long, TIMEOUT),
        Err(Errno::LengthOutOfRange)
    );
}

#[test]
fn a_link_stages_a_control_writes_data_before_it_sends_it() {
    let mut shm = vec![0u8; 16];
    let (mut link, sent) = scripted_link(&mut shm, vec![Ok(3)]);
    assert_eq!(
        link.control_out([0x21, 0x09, 0, 3, 0, 0, 3, 0], &[7, 8, 9], TIMEOUT),
        Ok(())
    );
    assert_eq!(sent.borrow()[0].length, 3);
    drop(link);
    assert_eq!(shm[..3], [7, 8, 9]);
}

#[test]
fn a_link_takes_a_report_longer_than_it_asked_for_but_never_truncates_one() {
    let mut shm = vec![5u8; 64];
    let (mut link, sent) = scripted_link(&mut shm, vec![Ok(20), Ok(20)]);
    let mut short = [0u8; 8];
    assert_eq!(
        link.interrupt_in(INTERRUPT_ENDPOINT, 8, &mut short, None),
        Err(Errno::BufferTooSmall)
    );
    let mut room = [0u8; 32];
    assert_eq!(
        link.interrupt_in(INTERRUPT_ENDPOINT, 8, &mut room, None),
        Ok(ReportCompletion {
            transferred: 20,
            captured_ns: REPORT_CAPTURED_NS
        })
    );
    assert_eq!(room[..20], [5; 20]);
    assert!(sent.borrow().iter().all(|urb| urb.length == 8));
}

#[test]
fn a_link_splits_a_bulk_read_into_buffer_sized_urbs_and_stops_at_a_short_one() {
    let mut shm = vec![9u8; 16];
    let (mut link, sent) = scripted_link(&mut shm, vec![Ok(16), Ok(16), Ok(5)]);
    let mut data = [0u8; 64];
    assert_eq!(
        link.bulk_in(BULK_IN_ENDPOINT, &mut data, deadline()),
        Ok(37)
    );
    assert_eq!(
        sent.borrow().len(),
        3,
        "the short third chunk ends the transfer"
    );
    assert!(sent.borrow().iter().all(|urb| urb.length == 16));
}

#[test]
fn each_urb_of_a_split_transfer_is_bounded_by_what_its_deadline_has_left() {
    let mut shm = vec![9u8; 16];
    let (mut link, sent) = scripted_link(&mut shm, vec![Ok(16), Ok(16), Ok(5)]);
    let mut data = [0u8; 64];
    link.bulk_in(BULK_IN_ENDPOINT, &mut data, deadline())
        .expect("the read completes");
    assert!(sent
        .borrow()
        .iter()
        .all(|urb| urb.timeout_ms == NonZeroU32::new(1000)));

    // A deadline already past refuses the transfer before any URB is sent.
    let (mut link, sent) = scripted_link(&mut shm, vec![Ok(16)]);
    let expired = Deadline::after(0, frozen_clock);
    assert_eq!(
        link.bulk_out(BULK_OUT_ENDPOINT, &data[..8], expired),
        Err(Errno::TimedOut)
    );
    assert!(sent.borrow().is_empty());
}

#[test]
fn a_deadline_rounds_a_sliver_up_and_has_nothing_left_once_reached() {
    assert_eq!(
        Deadline::after(1, frozen_clock).remaining_ms(),
        NonZeroU32::new(1)
    );
    assert_eq!(
        Deadline::after(2_500_000, frozen_clock).remaining_ms(),
        NonZeroU32::new(3)
    );
    assert_eq!(Deadline::after(0, frozen_clock).remaining_ms(), None);
    assert_eq!(
        Deadline::after(u64::MAX, frozen_clock).remaining_ms(),
        NonZeroU32::new(u32::MAX),
        "a deadline beyond the wire's reach is bounded by it"
    );
}

#[test]
fn a_clear_halt_or_report_discard_reaches_only_the_interfaces_own_endpoints() {
    let engine = Rc::new(RefCell::new(MockEngine::new()));
    let buffer = Rc::new(RefCell::new(vec![0u8; 8]));
    let mut client = UrbClient::new(DirectCall {
        engine: Rc::clone(&engine),
        buffer: Rc::clone(&buffer),
    });
    assert_eq!(client.clear_halt(0x81), Ok(()));
    assert_eq!(client.clear_halt(0x02), Ok(()));
    assert_eq!(client.discard_reports(0x83), Ok(()));
    for refused in [0x85, 0x87] {
        assert_eq!(
            client.clear_halt(refused),
            Err(Errno::PermissionDenied),
            "another interface's endpoint"
        );
        assert_eq!(
            client.discard_reports(refused),
            Err(Errno::PermissionDenied)
        );
    }
    let engine = engine.borrow();
    assert_eq!(
        engine.cleared,
        [0x81, 0x02],
        "a refusal never reaches the engine"
    );
    assert_eq!(engine.discarded, [0x83]);
}

#[test]
fn an_interrupt_poll_naming_a_bulk_endpoint_reads_nothing() {
    // Bulk-IN endpoint 1 is the interface's own (DCI 3), but it is not the
    // interrupt endpoint, so the poll is refused rather than served from it.
    let mut engine = MockEngine::new();
    let urb = UrbRequest {
        endpoint: BULK_IN_ENDPOINT,
        transfer_type: UsbTransferType::Interrupt,
        direction: UsbDirection::In,
        length: 8,
        setup: [0; 8],
        timeout_ms: None,
    };
    assert_eq!(serve_one(&urb, 8, &mut engine), Err(Errno::OutOfRange));
    assert_eq!(engine.interrupt_calls, 0);
}

#[test]
fn a_claimed_interface_and_its_streaming_endpoint_are_the_nodes_to_drive() {
    // The node serves interface 0 and claimed interface 1, whose selected
    // setting brought isochronous OUT endpoint 1 (DCI 2).
    let scope = scope_of(&[0, 1], 1 << 2);
    let permitted = |setup: [u8; 8]| {
        let urb = control(setup);
        control_permitted(setup, urb.direction, urb.length, scope)
    };
    // UAC1 SET_CUR(sampling frequency) to the streaming endpoint, and a
    // class request to an entity of the claimed interface.
    assert!(permitted([0x22, 0x01, 0x00, 0x01, 0x01, 0x00, 0x03, 0x00]));
    assert!(permitted([0x21, 0x01, 0x00, 0x01, 0x01, 0x05, 0x02, 0x00]));
    assert!(permitted([0x81, 0x0A, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00]));
    // Selecting a setting is the host's, on any interface.
    assert!(!permitted([0x01, 0x0B, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00]));
    // An interface the node did not claim.
    assert!(!permitted([0x21, 0x01, 0x00, 0x01, 0x02, 0x05, 0x02, 0x00]));
}

#[test]
fn interface_and_stream_operations_round_trip_through_the_client() {
    let engine = Rc::new(RefCell::new(MockEngine::new()));
    let mut client = UrbClient::new(DirectCall {
        engine: engine.clone(),
        buffer: Rc::new(RefCell::new(vec![0u8; 8])),
    });
    assert_eq!(client.claim_interface(1), Ok(()));
    assert_eq!(client.set_interface(1, 1), Ok(()));
    assert_eq!(client.set_interface(4, 1), Err(Errno::NotFound));
    assert_eq!(client.iso_queue(0x01, 3), Ok(()));
    assert_eq!(client.iso_stop(0x01), Err(Errno::NotFound));
    assert_eq!(
        engine.borrow().operations,
        [
            UsbRequest::ClaimInterface { interface: 1 },
            UsbRequest::SetInterface {
                interface: 1,
                alternate: 1
            },
            UsbRequest::SetInterface {
                interface: 4,
                alternate: 1
            },
            UsbRequest::IsoQueue {
                endpoint: 0x01,
                slot: 3
            },
            UsbRequest::IsoStop { endpoint: 0x01 },
        ]
    );
}

/// A [`UrbCall`] answering every request with one fixed reply.
struct CannedCall(Vec<u8>);

impl UrbCall for CannedCall {
    fn call(&mut self, _request: &[u8], reply: &mut [u8]) -> Result<usize, Errno> {
        reply[..self.0.len()].copy_from_slice(&self.0);
        Ok(self.0.len())
    }
}

#[test]
fn a_started_stream_answers_its_grant_or_the_refusal() {
    let layout = IsoLayout::new(4, 8, 192).expect("a valid layout");
    let params = IsoStartParams {
        endpoint: 0x01,
        layout,
    };
    let grant = IsoGrant {
        region_grant: 9,
        grantor: tairix_abi::ProcId::from_raw([0x40; tairix_abi::PROC_ID_LEN]),
        notify: tairix_abi::usb_urb::iso_notify_endpoint_for(41, 0x01),
        interval_microframes: 8,
        speed: UsbSpeed::Full,
        stream: core::num::NonZeroU32::MIN,
    };
    let mut client = UrbClient::new(CannedCall(grant.encode().to_vec()));
    assert_eq!(client.iso_start(params), Ok(grant));
    let refusal = encode_status_reply(Err(Errno::NoBandwidth));
    let mut client = UrbClient::new(CannedCall(refusal.to_vec()));
    assert_eq!(client.iso_start(params), Err(Errno::NoBandwidth));
}

#[test]
fn an_engine_serving_no_streams_refuses_every_stream_operation() {
    let mut engine = MockEngine::new();
    let layout = IsoLayout::new(2, 1, 8).expect("a valid layout");
    assert_eq!(
        engine.iso_start(0x01, layout),
        Err::<IsoStreamShape, _>(DriverError::Unsupported)
    );
    assert_eq!(
        engine.iso_take(0x01, &mut [0; 8]),
        Err::<Option<IsoSlotDone>, _>(DriverError::Unsupported)
    );
}

/// A device answering control-IN reads from `config`, at most `deliver`
/// bytes at a time, recording each `wLength` it was asked for.
fn configuration_reads(
    config: &[u8],
    deliver: usize,
) -> (Result<Vec<u8>, ConfigurationError>, Vec<u16>) {
    let mut asked = Vec::new();
    let result = read_configuration(&mut |setup, data| {
        asked.push(u16::from_le_bytes([setup[6], setup[7]]));
        assert_eq!(&setup[..4], &[0x80, 0x06, 0x00, 0x02]);
        let n = data.len().min(config.len()).min(deliver);
        data[..n].copy_from_slice(&config[..n]);
        Ok(n)
    });
    (result, asked)
}

fn configuration_of(total: usize) -> Vec<u8> {
    let mut config = vec![0u8; total];
    config[..9].copy_from_slice(&[9, 0x02, 0, 0, 1, 1, 0, 0x80, 50]);
    let stated = u16::try_from(total).expect("fits").to_le_bytes();
    config[2..4].copy_from_slice(&stated);
    config
}

#[test]
fn a_configuration_is_read_header_first_then_exactly_its_stated_total() {
    let config = configuration_of(41);
    let (read, asked) = configuration_reads(&config, usize::MAX);
    assert_eq!(read, Ok(config));
    assert_eq!(asked, [9, 41]);
}

#[test]
fn a_configuration_too_long_short_delivered_or_malformed_is_refused() {
    let (read, asked) = configuration_reads(&configuration_of(CTRL_DATA_LEN + 1), usize::MAX);
    assert_eq!(read, Err(ConfigurationError::Malformed));
    assert_eq!(asked, [9], "a stream past one data stage is never fetched");
    let (read, _) = configuration_reads(&configuration_of(41), 40);
    assert_eq!(read, Err(ConfigurationError::Malformed), "delivered short");
    let (read, _) = configuration_reads(&configuration_of(41)[..8], usize::MAX);
    assert_eq!(read, Err(ConfigurationError::Malformed), "a short header");
    let mut mistyped = configuration_of(41);
    mistyped[1] = 0x04;
    assert_eq!(
        configuration_reads(&mistyped, usize::MAX).0,
        Err(ConfigurationError::Malformed)
    );
    let refused = read_configuration(&mut |_, _| Err(Errno::NotFound));
    assert_eq!(refused, Err(ConfigurationError::Transfer(Errno::NotFound)));
}

/// The serial number the scripted storage device spells.
const SERIAL: [u16; 4] = [0x0041, 0x0030, 0x0031, 0x0046];

/// What a serial read answers, and each request's descriptor type and index.
type SerialRead = (Result<Option<DeviceSerial>, Errno>, Vec<(u8, u8)>);

/// What a storage device naming serial string `index`, spelled `serial`,
/// answers to the serial read, and each request's descriptor type and index.
fn serial_reads(index: u8, serial: &[u8]) -> SerialRead {
    let mut device = [0u8; 18];
    device[..2].copy_from_slice(&[18, 0x01]);
    device[8..12].copy_from_slice(&[0x81, 0x07, 0x81, 0x55]);
    device[16] = index;
    device[17] = 1;
    let langids = [4u8, 0x03, 0x09, 0x04];
    let mut asked = Vec::new();
    let result = read_serial_number(&mut |setup, data| {
        asked.push((setup[3], setup[2]));
        let answer: &[u8] = match (setup[3], setup[2]) {
            (0x01, _) => &device,
            (0x03, 0) => &langids,
            _ => serial,
        };
        let n = data.len().min(answer.len());
        data[..n].copy_from_slice(&answer[..n]);
        Ok(n)
    });
    (result, asked)
}

/// A string descriptor spelling `units`.
fn string_of(units: &[u16]) -> Vec<u8> {
    let mut string = vec![u8::try_from(2 + 2 * units.len()).expect("short"), 0x03];
    for unit in units {
        string.extend_from_slice(&unit.to_le_bytes());
    }
    string
}

#[test]
fn a_serial_is_read_from_the_string_its_descriptor_names_in_the_first_language() {
    let (read, asked) = serial_reads(3, &string_of(&SERIAL));
    assert_eq!(
        read,
        Ok(Some(DeviceSerial {
            vendor_id: 0x0781,
            product_id: 0x5581,
            serial: SerialNumber::new(&SERIAL).expect("a serial"),
        }))
    );
    assert_eq!(
        asked,
        [(0x01, 0), (0x03, 0), (0x03, 0), (0x03, 3), (0x03, 3)]
    );
}

#[test]
fn a_device_naming_no_serial_or_babbling_one_reads_none() {
    let (read, asked) = serial_reads(0, &string_of(&SERIAL));
    assert_eq!(read, Ok(None));
    assert_eq!(
        asked,
        [(0x01, 0)],
        "no string is asked of a device naming none"
    );
    let mut odd = string_of(&SERIAL);
    odd[0] = 9;
    assert_eq!(serial_reads(3, &odd).0, Ok(None), "a header no string has");
    assert_eq!(
        serial_reads(3, &string_of(&[])).0,
        Ok(None),
        "an empty serial"
    );
    let refused = read_serial_number(&mut |_, _| Err(Errno::NotFound));
    assert_eq!(refused, Err(Errno::NotFound));
}
