use std::vec::Vec;

use tairix_abi::driver::sdio::{
    decode_facts_reply, decode_status, decode_transfer_reply, Direct, Extended, Extent, IoBatch,
    IoOp, SdioFault, SdioRequest, SDIO_BUFFER_LEN, SDIO_MAX_OPS, SDIO_MAX_REQUEST,
};
use tairix_abi::{DriverError, Errno, HwMatchKey, ProcId, PROC_ID_LEN};
use tairix_drvrt::testkit::{FakeKernel, Records};
use tairix_drvrt::Supplier;
use tairix_sdhci::host::Woke;
use tairix_sdhci::regs;

use crate::mock::{Fault, ModelHost, BASE_HZ, CIS, DEVICE, RCA, VENDOR};
use crate::sdio::{Card, Stage};
use crate::server::{CardServer, Record};

const BUDGET: u32 = 10_000;

fn open(host: ModelHost) -> Card<ModelHost> {
    Card::open(host, Some(BASE_HZ), BUDGET).expect("the card comes up")
}

fn read(function: u8, address: u32) -> Direct {
    Direct {
        function,
        address,
        write: None,
        read_back: false,
    }
}

fn bytes(function: u8, address: u32, count: u16, write: bool, offset: u32) -> Extended {
    Extended {
        function,
        address,
        write,
        increment: true,
        extent: Extent::Bytes(count),
        offset,
    }
}

#[test]
fn the_card_comes_up_named_wide_and_fast() {
    let card = open(ModelHost::new());
    let facts = card.facts();
    assert_eq!((facts.vendor, facts.device), (VENDOR, DEVICE));
    assert_eq!(facts.functions, 2);
    assert_eq!(&facts.max_block[..2], &[512, 512]);
    assert!(facts.wide_bus);
    assert!(
        facts.clock_hz <= 50_000_000 && facts.clock_hz > 25_000_000,
        "High Speed"
    );
    let host = card.engine().host();
    let model = host.card();
    assert_eq!(
        model.control0() & regs::CONTROL0_HIGH_SPEED,
        0,
        "High Speed with the enable this host mis-samples with left clear"
    );
    let indices: Vec<u8> = model.commands.iter().map(|&(index, _)| index).collect();
    assert_eq!(&indices[..2], &[52, 0], "a left card reset, then idle");
    assert!(indices.contains(&3) && indices.contains(&7));
    assert!(model.commands.contains(&(7, RCA)));
    assert_eq!(model.get(0, 0x07) & 0b11, 0b10, "the card on four lines");
    assert_eq!(model.get(0, 0x13) & 0b10, 0b10, "and in High Speed");
}

#[test]
fn a_card_that_never_powers_up_or_has_no_name_is_refused() {
    let host = ModelHost::new();
    host.card_mut().power_up_polls = u32::MAX;
    let fault = Card::open(host, Some(BASE_HZ), BUDGET).err().unwrap();
    assert_eq!(
        (fault.stage, fault.error),
        (Stage::OpCond, DriverError::TimedOut)
    );

    let host = ModelHost::new();
    host.card_mut().fault = Some(Fault::Absent);
    let fault = Card::open(host, Some(BASE_HZ), BUDGET).err().unwrap();
    assert_eq!(fault.stage, Stage::OpCond);

    let host = ModelHost::new();
    host.card_mut().without_identity();
    let fault = Card::open(host, Some(BASE_HZ), BUDGET).err().unwrap();
    assert_eq!(
        (fault.stage, fault.error),
        (Stage::Common, DriverError::Unsupported)
    );

    let fault = Card::open(ModelHost::new(), None, BUDGET).err().unwrap();
    assert_eq!(
        (fault.stage, fault.error),
        (Stage::Controller, DriverError::Unsupported),
        "no clock named and none in the capabilities"
    );
}

#[test]
fn lines_that_never_come_out_of_reset_fail_on_the_controller() {
    let host = ModelHost::new();
    host.card_mut().fault = Some(Fault::HeldLineReset);
    let fault = Card::open(host, Some(BASE_HZ), BUDGET).err().unwrap();
    assert_eq!(
        (fault.stage, fault.error),
        (Stage::Controller, DriverError::DeviceFault),
        "the controller is to blame, not the card it never reached"
    );
}

#[test]
fn registers_and_runs_of_bytes_move_through_the_data_port() {
    let mut card = open(ModelHost::new());
    card.engine().host().card_mut().set(1, 0x1_000A, 0x43);
    assert_eq!(card.direct(&read(1, 0x1_000A)), Ok(0x43));
    let write = Direct {
        function: 1,
        address: 0x1_000B,
        write: Some(0x99),
        read_back: true,
    };
    assert_eq!(card.direct(&write), Ok(0x99));

    let mut data = [1u8, 2, 3, 4, 5, 6];
    card.extended(&bytes(2, 0x100, 6, true, 0), &mut data)
        .unwrap();
    let mut back = [0u8; 6];
    card.extended(&bytes(2, 0x100, 6, false, 0), &mut back)
        .unwrap();
    assert_eq!(back, data, "a partial last word both ways");

    assert_eq!(
        card.extended(&bytes(2, 0x100, 6, false, 0), &mut [0u8; 5]),
        Err(DriverError::LengthOutOfRange)
    );
    card.engine().host().card_mut().error_on_index = Some(52);
    assert_eq!(
        card.direct(&read(1, 0)),
        Err(DriverError::DeviceFault),
        "the R5 general error"
    );
}

/// Regression: the controller loses a register write that reaches it within
/// two SD clock cycles of the last, and the card was brought up with writes
/// back to back.
#[test]
fn no_register_access_overtakes_the_write_before_it() {
    let mut card = open(ModelHost::new());
    card.enable_function(2, true).unwrap();
    card.set_block_size(2, 64).unwrap();
    let blocks = Extended {
        extent: Extent::Blocks(2),
        ..bytes(2, 0x200, 0, true, 0)
    };
    card.extended(&blocks, &mut [0x5A; 128]).unwrap();
    let back = Extended {
        write: false,
        ..blocks
    };
    card.extended(&back, &mut [0; 128]).unwrap();
    card.arm_interrupt().unwrap();
    assert_eq!(card.take_interrupt(), Ok(false));
    card.release();
    assert_eq!(card.engine().host().card().early, [0usize; 0]);
}

/// Regression: a command the card missed held the command line, and every one
/// after it failed on the line rather than going out.
#[test]
fn a_command_the_card_missed_does_not_hold_up_the_next() {
    let mut card = open(ModelHost::new());
    card.engine().host().card_mut().set(1, 0x10, 0x43);
    card.engine().host().card_mut().miss_index = Some(52);
    assert_eq!(card.direct(&read(1, 0x10)), Err(DriverError::TimedOut));
    assert_eq!(card.direct(&read(1, 0x10)), Ok(0x43));
}

/// Regression: the walk read a card's every tuple before it believed any, so
/// a card with more of its vendor's own than the walk's bound never came up.
#[test]
fn a_card_with_a_long_chain_of_vendor_tuples_comes_up() {
    let host = ModelHost::new();
    let mut cis = std::vec![0x20, 0x04];
    cis.extend_from_slice(&VENDOR.to_le_bytes());
    cis.extend_from_slice(&DEVICE.to_le_bytes());
    cis.extend_from_slice(&[0x22, 0x04, 0x00, 0x40, 0x00, 0x32]);
    cis.extend([0x80, 0x01, 0x00].repeat(400));
    cis.push(0xFF);
    // Clear of the functions' own.
    let at = CIS + 0x1000;
    host.card_mut().put(0, at, &cis);
    host.card_mut().put(0, 0x09, &at.to_le_bytes()[..3]);
    let facts = open(host).facts();
    assert_eq!((facts.vendor, facts.device), (VENDOR, DEVICE));
}

#[test]
fn block_mode_waits_for_a_block_size_the_function_and_host_take() {
    let mut card = open(ModelHost::new());
    let blocks = Extended {
        extent: Extent::Blocks(2),
        ..bytes(2, 0x200, 0, false, 0)
    };
    assert_eq!(card.extent_len(&blocks), Err(DriverError::Unsupported));
    assert_eq!(card.set_block_size(2, 1024), Err(DriverError::OutOfRange));
    assert_eq!(card.set_block_size(3, 64), Err(DriverError::OutOfRange));
    card.set_block_size(2, 64).unwrap();
    assert_eq!(card.engine().host().card().get(0, 0x210), 64);
    assert_eq!(card.extent_len(&blocks), Ok(128));
    let mut data: Vec<u8> = (0..128u8).collect();
    let write = Extended {
        write: true,
        ..blocks
    };
    card.extended(&write, &mut data).unwrap();
    let mut back = std::vec![0u8; 128];
    card.extended(&blocks, &mut back).unwrap();
    assert_eq!(back, data);
}

/// Regression: an operation the commands' fields could not carry was cut to
/// another function or register, and a byte count of zero panicked.
#[test]
fn an_operation_the_commands_cannot_carry_is_refused() {
    let mut card = open(ModelHost::new());
    assert_eq!(
        card.direct(&read(3, 0)),
        Err(DriverError::OutOfRange),
        "two functions"
    );
    assert_eq!(
        card.direct(&read(1, 0x2_0000)),
        Err(DriverError::OutOfRange)
    );
    let mut none = [0u8; 0];
    assert_eq!(
        card.extended(&bytes(1, 0x100, 0, false, 0), &mut none),
        Err(DriverError::OutOfRange),
        "no bytes"
    );
    let mut wide = [0u8; 65];
    assert_eq!(
        card.extended(&bytes(0, 0x1000, 65, false, 0), &mut wide),
        Err(DriverError::OutOfRange),
        "past function 0's 64-byte blocks"
    );
    let mut many = [0u8; 513];
    assert_eq!(
        card.extended(&bytes(1, 0x100, 513, false, 0), &mut many),
        Err(DriverError::OutOfRange)
    );
    card.set_block_size(2, 64).unwrap();
    let no_blocks = Extended {
        extent: Extent::Blocks(0),
        ..bytes(2, 0x200, 0, false, 0)
    };
    assert_eq!(
        card.extended(&no_blocks, &mut none),
        Err(DriverError::OutOfRange)
    );
}

/// Regression: a block size whose second byte the card refused was kept as
/// set, though the register held half of the new size.
#[test]
fn a_block_size_left_half_written_is_forgotten() {
    let mut card = open(ModelHost::new());
    card.set_block_size(2, 32).unwrap();
    card.engine().host().card_mut().refuse_write_at = Some(0x211);
    assert_eq!(card.set_block_size(2, 0x140), Err(DriverError::DeviceFault));
    let blocks = Extended {
        extent: Extent::Blocks(1),
        ..bytes(2, 0x200, 0, false, 0)
    };
    assert_eq!(card.extent_len(&blocks), Err(DriverError::Unsupported));
}

#[test]
fn an_enabled_function_is_waited_for_and_one_that_never_readies_times_out() {
    let mut card = open(ModelHost::new());
    card.enable_function(1, true).unwrap();
    assert_eq!(card.engine().host().card().get(0, 0x02), 0b10);
    card.engine().host().card_mut().fault = Some(Fault::StuckFunction);
    assert_eq!(card.enable_function(2, true), Err(DriverError::TimedOut));
    card.enable_function(1, false).unwrap();
    assert_eq!(card.enable_function(3, true), Err(DriverError::OutOfRange));
}

#[test]
fn the_card_node_names_it_and_carries_its_channel_and_region() {
    let card = open(ModelHost::new());
    let node = crate::card_node(&card.facts(), 0x5344_0000_0000_0009, 77).unwrap();
    assert!(node
        .match_keys()
        .iter()
        .any(|key| HwMatchKey::sdio(VENDOR, DEVICE).matches(key)));
    assert_eq!(node.resources().len(), 2);
}

// --- The channel -------------------------------------------------------------

const DRIVER: ProcId = ProcId::from_raw([7; PROC_ID_LEN]);
const OTHER: ProcId = ProcId::from_raw([8; PROC_ID_LEN]);

struct Rig {
    kernel: FakeKernel,
    records: Records<Record>,
}

fn call(
    server: &mut CardServer<'_, ModelHost, FakeKernel, Records<Record>>,
    rig: &Rig,
    caller: ProcId,
    request: &SdioRequest,
) -> Vec<u8> {
    let mut frame = [0u8; SDIO_MAX_REQUEST];
    let len = request.encode(&mut frame).unwrap();
    let ticket = rig.kernel.call(caller);
    server.serve(ticket, &frame[..len]);
    rig.kernel.answer(ticket).expect("answered")
}

fn rig() -> Rig {
    Rig {
        kernel: FakeKernel::new(),
        records: Records::default(),
    }
}

/// The shared region after `DRIVER` reads 16 bytes of 0xA5 into it, and then
/// ends when `exits`.
fn region_after_a_read(exits: bool) -> Vec<u8> {
    let rig = rig();
    let mut region = std::vec![0u8; SDIO_BUFFER_LEN];
    let card = open(ModelHost::new());
    for at in 0..16 {
        card.engine().host().card_mut().set(1, 0x100 + at, 0xA5);
    }
    let mut server = CardServer::new(card, &mut region, rig.kernel.clone(), rig.records.clone());
    let batch = IoBatch::new(&[IoOp::Extended(bytes(1, 0x100, 16, false, 0))]).unwrap();
    let reply = call(&mut server, &rig, DRIVER, &SdioRequest::Transfer(batch));
    assert!(decode_transfer_reply(&reply).unwrap().is_ok());
    if exits {
        server.peer_exited(DRIVER);
    }
    drop(server);
    region
}

/// Regression: what a driver left in the shared region, key material among
/// it, was there for the next driver to read.
#[test]
fn the_region_is_wiped_when_its_driver_ends() {
    assert_eq!(region_after_a_read(false)[..16], [0xA5; 16]);
    assert!(region_after_a_read(true).iter().all(|&byte| byte == 0));
}

#[test]
fn the_channel_states_the_card_and_runs_a_batch_until_it_fails() {
    let rig = rig();
    let mut region = std::vec![0u8; SDIO_BUFFER_LEN];
    let card = open(ModelHost::new());
    card.engine().host().card_mut().set(1, 0x10, 0x11);
    let mut server = CardServer::new(card, &mut region, rig.kernel.clone(), rig.records.clone());

    let facts = decode_facts_reply(&call(&mut server, &rig, DRIVER, &SdioRequest::Facts)).unwrap();
    assert_eq!((facts.vendor, facts.device), (VENDOR, DEVICE));
    assert_eq!(
        rig.kernel.watched(),
        [DRIVER],
        "its end will release the card"
    );

    let batch = IoBatch::new(&[
        IoOp::Direct(read(1, 0x10)),
        IoOp::Extended(bytes(1, 0x10, 1, false, 100)),
        IoOp::Extended(Extended {
            extent: Extent::Blocks(1),
            ..bytes(1, 0x10, 0, false, 0)
        }),
        IoOp::Direct(read(1, 0x10)),
    ])
    .unwrap();
    let reply = call(&mut server, &rig, DRIVER, &SdioRequest::Transfer(batch));
    let Ok(Err((SdioFault { at, error }, _))) = decode_transfer_reply(&reply) else {
        panic!("the batch fails");
    };
    assert_eq!((at, error), (2, Errno::NotSupported), "no block size yet");
    assert!(rig.records.all().contains(&Record::Failed {
        at: 2,
        error: Errno::NotSupported
    }));
    drop(server);
    assert_eq!(region[100], 0x11, "the operations before it ran");
}

#[test]
fn a_call_the_protocol_or_the_region_refuses_runs_nothing() {
    let rig = rig();
    let mut region = std::vec![0u8; SDIO_BUFFER_LEN];
    let mut server = CardServer::new(
        open(ModelHost::new()),
        &mut region,
        rig.kernel.clone(),
        rig.records.clone(),
    );
    // A bus setting of function 0 is the host's.
    let mut frame = [0u8; SDIO_MAX_REQUEST];
    let ok = IoBatch::new(&[IoOp::Direct(read(0, 0x07))]).unwrap();
    let len = SdioRequest::Transfer(ok).encode(&mut frame).unwrap();
    frame[12 + 2] = 1;
    frame[12 + 3] = 0x02;
    let ticket = rig.kernel.call(DRIVER);
    server.serve(ticket, &frame[..len]);
    assert_eq!(
        decode_status(&rig.kernel.answer(ticket).unwrap()),
        Err(Errno::PermissionDenied)
    );

    let near_end = u32::try_from(SDIO_BUFFER_LEN - 4).unwrap();
    assert_eq!(
        IoBatch::new(&[IoOp::Extended(bytes(1, 0, 512, false, near_end))]),
        Err(Errno::LengthOutOfRange),
        "bytes past the region are refused before they are sent"
    );
    assert_eq!(
        decode_status(&call(
            &mut server,
            &rig,
            DRIVER,
            &SdioRequest::SetBlockSize {
                function: 1,
                size: 512
            }
        )),
        Ok(())
    );
    let blocks_past = IoBatch::new(&[IoOp::Extended(Extended {
        extent: Extent::Blocks(2),
        ..bytes(1, 0, 1, false, near_end)
    })])
    .unwrap();
    let reply = call(
        &mut server,
        &rig,
        DRIVER,
        &SdioRequest::Transfer(blocks_past),
    );
    assert_eq!(
        decode_transfer_reply(&reply),
        Ok(Err((
            SdioFault {
                at: 0,
                error: Errno::LengthOutOfRange
            },
            [0; SDIO_MAX_OPS]
        ))),
        "blocks the function's size carries past the region, the host refuses"
    );
    let beyond = IoBatch::new(&[IoOp::Direct(read(3, 0))]).unwrap();
    let reply = call(&mut server, &rig, DRIVER, &SdioRequest::Transfer(beyond));
    assert_eq!(
        decode_transfer_reply(&reply),
        Ok(Err((
            SdioFault {
                at: 0,
                error: Errno::OutOfRange
            },
            [0; SDIO_MAX_OPS]
        ))),
        "a function the card lacks"
    );
    assert_eq!(
        decode_status(&call(&mut server, &rig, OTHER, &SdioRequest::Facts)),
        Err(Errno::Busy),
        "one driver at a time"
    );
}

#[test]
fn the_cards_interrupt_answers_the_posted_wait_or_the_next_one() {
    let rig = rig();
    let mut region = std::vec![0u8; SDIO_BUFFER_LEN];
    let mut server = CardServer::new(
        open(ModelHost::new()),
        &mut region,
        rig.kernel.clone(),
        rig.records.clone(),
    );
    let mut frame = [0u8; SDIO_MAX_REQUEST];
    let len = SdioRequest::AwaitInterrupt.encode(&mut frame).unwrap();
    let posted = rig.kernel.call(DRIVER);
    server.serve(posted, &frame[..len]);
    assert!(rig.kernel.answer(posted).is_none(), "held");
    let armed = server.card().engine().host().card().irpt_en;
    assert_eq!(armed & regs::INT_CARD, regs::INT_CARD);
    assert_eq!(
        decode_status(&call(
            &mut server,
            &rig,
            DRIVER,
            &SdioRequest::AwaitInterrupt
        )),
        Err(Errno::Busy),
        "one wait at a time"
    );

    server.card().engine().host().card_mut().card_asserts = true;
    server.woke(0).unwrap();
    assert_eq!(decode_status(&rig.kernel.answer(posted).unwrap()), Ok(()));
    let masked = server.card().engine().host().card().irpt_en;
    assert_eq!(masked & regs::INT_CARD, 0, "masked until the next wait");
    server.woke(0).unwrap();

    // Still asserting, the card is answered as soon as it is armed again.
    let again = rig.kernel.call(DRIVER);
    server.serve(again, &frame[..len]);
    assert_eq!(decode_status(&rig.kernel.answer(again).unwrap()), Ok(()));

    // Serviced, it does not fire again when armed: the controller latched it,
    // and masking it is what clears that. Then caught while a call's own
    // command waited, it answers the wait after that call.
    server.card().engine().host().card_mut().card_asserts = false;
    let next = rig.kernel.call(DRIVER);
    server.serve(next, &frame[..len]);
    assert!(rig.kernel.answer(next).is_none(), "armed again, held");
    server.card().engine().host().card_mut().card_asserts = true;
    let batch = IoBatch::new(&[IoOp::Direct(read(1, 0))]).unwrap();
    let reply = call(&mut server, &rig, DRIVER, &SdioRequest::Transfer(batch));
    assert!(decode_transfer_reply(&reply).unwrap().is_ok());
    assert_eq!(decode_status(&rig.kernel.answer(next).unwrap()), Ok(()));
}

#[test]
fn a_silence_is_undone_and_the_drivers_end_releases_the_card() {
    let rig = rig();
    let mut region = std::vec![0u8; SDIO_BUFFER_LEN];
    let mut server = CardServer::new(
        open(ModelHost::new()),
        &mut region,
        rig.kernel.clone(),
        rig.records.clone(),
    );
    let enables = server.card().engine().signal_enables();
    server.card().engine().host().card_mut().irpt_en = 0;
    server.silenced(0).unwrap();
    assert_eq!(server.card().engine().host().card().irpt_en, enables);

    // A silence met during a command's wait is undone there.
    server.card().engine().host().card_mut().next_wake = Some(Woke::Silenced);
    let batch = IoBatch::new(&[IoOp::Direct(read(1, 0))]).unwrap();
    let reply = call(&mut server, &rig, DRIVER, &SdioRequest::Transfer(batch));
    assert!(decode_transfer_reply(&reply).unwrap().is_ok());
    assert_eq!(server.card().engine().host().card().irpt_en, enables);

    let enable = SdioRequest::EnableFunction {
        function: 1,
        enable: true,
    };
    assert_eq!(
        decode_status(&call(&mut server, &rig, DRIVER, &enable)),
        Ok(())
    );
    server.card().engine().host().card_mut().set(0, 0x04, 0x07);
    let mut frame = [0u8; SDIO_MAX_REQUEST];
    let len = SdioRequest::AwaitInterrupt.encode(&mut frame).unwrap();
    let posted = rig.kernel.call(DRIVER);
    server.serve(posted, &frame[..len]);

    server.peer_exited(DRIVER);
    let model = server.card().engine().host().card();
    assert_eq!(model.get(0, 0x02), 0, "functions disabled");
    assert_eq!(model.get(0, 0x04), 0, "and their interrupts");
    assert!(rig
        .records
        .all()
        .contains(&Record::Released { holder: DRIVER }));
    drop(model);
    let fresh = rig.kernel.call(OTHER);
    server.serve(fresh, &frame[..len]);
    assert!(
        rig.kernel.answer(fresh).is_none(),
        "a new driver's wait is held, not refused"
    );
}
