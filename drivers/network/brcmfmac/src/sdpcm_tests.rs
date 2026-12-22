use alloc::vec;
use alloc::vec::Vec;

use super::*;
use crate::mock::{frame, Dongle, CORES};

const SDIO_CORE: u32 = CORES[3].base;

fn bus() -> (Backplane<Dongle>, Sdpcm) {
    (Backplane::new(Dongle::new(6)), Sdpcm::new(SDIO_CORE))
}

/// Read every frame that waits, as (channel, payload).
fn read_all(bp: &mut Backplane<Dongle>, sdpcm: &mut Sdpcm) -> Vec<(Channel, Vec<u8>)> {
    let mut got = Vec::new();
    sdpcm.pending = true;
    sdpcm
        .read_frames(bp, 32, &mut |channel, payload| {
            got.push((channel, payload.to_vec()));
        })
        .unwrap();
    got
}

fn bytes(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| {
            u8::try_from(i % 256)
                .unwrap()
                .wrapping_mul(7)
                .wrapping_add(seed)
        })
        .collect()
}

#[test]
fn a_header_parses_and_its_check_guards_it() {
    assert_eq!(parse(&[0; HEADER_LEN]), Parsed::Empty);
    let mut head = [0u8; HEADER_LEN];
    head.copy_from_slice(&frame(2, &[1, 2, 3], 9, 48)[..HEADER_LEN]);
    let Parsed::Frame(header) = parse(&head) else {
        panic!("a frame");
    };
    assert_eq!(header.len, 15);
    assert_eq!(header.channel, 2);
    assert_eq!(header.next_len, 48);
    assert_eq!(header.data_offset, 12);
    assert_eq!(header.window, 9);
    head[2] ^= 1;
    assert_eq!(parse(&head), Parsed::Corrupt);
    let mut runt = [0u8; HEADER_LEN];
    runt[..4].copy_from_slice(&[8, 0, !8, 0xFF]);
    assert_eq!(parse(&runt), Parsed::Runt);
}

#[test]
fn credit_follows_the_window_and_holds_two_for_commands() {
    let (mut bp, mut sdpcm) = bus();
    assert!(sdpcm.may_send(Channel::Control), "one credit to start");
    assert!(!sdpcm.may_send(Channel::Data), "none left for data");
    bp.card().to_host.push_back(frame(1, &[0xEE], 4, 0));
    read_all(&mut bp, &mut sdpcm);
    assert!(
        sdpcm.may_send(Channel::Data),
        "five granted, three for data"
    );
    bp.card().to_host.push_back(frame(1, &[0xEE], 0x90, 0));
    read_all(&mut bp, &mut sdpcm);
    assert_eq!(sdpcm.tx_max, 1, "a window past any grant is taken for two");
}

#[test]
fn data_frames_go_together_in_one_call_as_far_as_credit_allows() {
    let (mut bp, mut sdpcm) = bus();
    bp.card().to_host.push_back(frame(1, &[0xEE], 6, 0));
    read_all(&mut bp, &mut sdpcm);
    let frames: Vec<Vec<u8>> = (0..8u8)
        .map(|n| bytes(40 + 300 * usize::from(n), n))
        .collect();
    let mut queued = frames.iter();
    let before = bp.card().batches;
    let sent = sdpcm
        .send_frames(&mut bp, Channel::Data, 2400, |out| {
            let frame = queued.next()?;
            out[..4].fill(0);
            out[4..4 + frame.len()].copy_from_slice(frame);
            Some(4 + frame.len())
        })
        .unwrap();
    assert_eq!(sent, 5, "seven granted, two kept for commands");
    assert_eq!(bp.card().batches - before, 1, "one call for all five");
    let firmware = &bp.card().firmware;
    assert_eq!(firmware.data, frames[..5], "each whole, in order");
    let seqs: Vec<u8> = bp.card().from_host.iter().map(|f| f[4]).collect();
    assert_eq!(seqs, [0xFF, 0, 1, 2, 3]);
    assert!(!sdpcm.may_send(Channel::Data));
    assert!(
        sdpcm.may_send(Channel::Control),
        "the commands' credit kept"
    );
    assert_eq!(queued.next(), Some(&frames[5]), "the rest left unsent");
}

#[test]
fn a_batch_s_room_spreads_frames_over_calls() {
    let (mut bp, mut sdpcm) = bus();
    bp.card().to_host.push_back(frame(1, &[0xEE], 50, 0));
    read_all(&mut bp, &mut sdpcm);
    let mut left = 40u8;
    let before = bp.card().batches;
    let sent = sdpcm
        .send_frames(&mut bp, Channel::Data, 64, |out| {
            left = left.checked_sub(1)?;
            out[..64].fill(left);
            Some(64)
        })
        .unwrap();
    assert_eq!(sent, 40);
    let calls = bp.card().batches - before;
    assert!((3..40).contains(&calls), "{calls} calls");
    assert_eq!(bp.card().firmware.data.len(), 40);
}

#[test]
fn nothing_to_send_makes_no_call() {
    let (mut bp, mut sdpcm) = bus();
    bp.card().to_host.push_back(frame(1, &[0xEE], 8, 0));
    read_all(&mut bp, &mut sdpcm);
    let before = bp.card().batches;
    assert_eq!(
        sdpcm.send_frames(&mut bp, Channel::Data, 64, |_| None),
        Ok(0)
    );
    assert_eq!(bp.card().batches, before);
}

#[test]
fn frames_are_read_whole_whatever_their_length() {
    let (mut bp, mut sdpcm) = bus();
    let small = bytes(30, 1);
    let middle = bytes(200, 2);
    let large = bytes(1000, 3);
    for (channel, payload) in [(1, &small), (2, &middle), (0, &large)] {
        bp.card().to_host.push_back(frame(channel, payload, 8, 0));
    }
    let got = read_all(&mut bp, &mut sdpcm);
    assert_eq!(
        got,
        vec![
            (Channel::Event, small),
            (Channel::Data, middle),
            (Channel::Control, large),
        ]
    );
    assert!(!sdpcm.pending(), "the empty tag says nothing waits");
}

#[test]
fn an_announced_length_reads_a_frame_in_one_call() {
    let (mut bp, mut sdpcm) = bus();
    let second = bytes(300, 4);
    let announced = (HEADER_LEN + second.len()).next_multiple_of(16);
    bp.card().to_host.push_back(frame(1, &[1], 8, announced));
    bp.card().to_host.push_back(frame(2, &second, 8, 0));
    sdpcm.pending = true;
    let mut got = Vec::new();
    sdpcm
        .read_frames(&mut bp, 1, &mut |_, payload| got.push(payload.to_vec()))
        .unwrap();
    let before = bp.card().batches;
    sdpcm
        .read_frames(&mut bp, 1, &mut |_, payload| got.push(payload.to_vec()))
        .unwrap();
    assert_eq!(bp.card().batches - before, 1);
    assert_eq!(got, vec![vec![1], second]);
}

#[test]
fn a_superframe_is_delivered_frame_by_frame() {
    let (mut bp, mut sdpcm) = bus();
    let first = frame(1, &bytes(40, 5), 8, 0);
    let second = frame(2, &bytes(100, 6), 8, 0);
    let first_slot = HEADER_LEN + first.len();
    let total = (first_slot + second.len()).next_multiple_of(usize::from(F2_BLOCK));
    let lengths = [
        u16::try_from(first_slot).unwrap(),
        u16::try_from(total - first_slot).unwrap(),
    ];
    let mut descriptor = Vec::new();
    for len in lengths {
        descriptor.extend_from_slice(&len.to_le_bytes());
    }
    let mut head = frame(3, &descriptor, 8, 0);
    head[5] |= 0x80;
    bp.card().to_host.push_back(head);
    let mut superframe = frame(3, &[], 8, 0);
    let super_len = u16::try_from(first_slot + second.len()).unwrap();
    superframe[..2].copy_from_slice(&super_len.to_le_bytes());
    superframe[2..4].copy_from_slice(&(!super_len).to_le_bytes());
    superframe.extend_from_slice(&first);
    superframe.extend_from_slice(&second);
    superframe.resize(total, 0);
    bp.card().to_host.push_back(superframe);
    let got = read_all(&mut bp, &mut sdpcm);
    assert_eq!(
        got,
        vec![
            (Channel::Event, bytes(40, 5)),
            (Channel::Data, bytes(100, 6))
        ]
    );
    assert!(
        sdpcm.glom.is_empty() && sdpcm.glom.capacity() >= 2,
        "the descriptor's storage is kept for the next"
    );
}

#[test]
fn a_descriptor_is_believed_only_when_shaped() {
    let mut lengths = vec![9];
    descriptor(&[24, 0, 12, 0], &mut lengths);
    assert_eq!(lengths, [24, 12]);
    for malformed in [
        &[][..],
        &[24, 0, 12][..],
        &[23, 0, 12, 0][..],
        &[24, 0, 11, 0][..],
    ] {
        descriptor(malformed, &mut lengths);
        assert!(lengths.is_empty(), "{malformed:?}");
    }
}

/// Regression: a descriptor whose lengths did not sum to whole blocks was
/// refused, though the firmware leaves the last subframe's read to round up
/// to the block, and its superframe was lost.
#[test]
fn a_superframe_whose_lengths_end_short_of_a_block_is_read_to_the_block() {
    let (mut bp, mut sdpcm) = bus();
    let first = frame(1, &bytes(40, 5), 8, 0);
    let second = frame(2, &bytes(100, 6), 8, 0);
    let first_slot = HEADER_LEN + first.len();
    let lengths = [
        u16::try_from(first_slot).unwrap(),
        u16::try_from(second.len()).unwrap(),
    ];
    let mut descriptor = Vec::new();
    for len in lengths {
        descriptor.extend_from_slice(&len.to_le_bytes());
    }
    let mut head = frame(3, &descriptor, 8, 0);
    head[5] |= 0x80;
    bp.card().to_host.push_back(head);
    let mut superframe = frame(3, &[], 8, 0);
    let super_len = u16::try_from(first_slot + second.len()).unwrap();
    superframe[..2].copy_from_slice(&super_len.to_le_bytes());
    superframe[2..4].copy_from_slice(&(!super_len).to_le_bytes());
    superframe.extend_from_slice(&first);
    superframe.extend_from_slice(&second);
    superframe.resize(
        usize::from(super_len).next_multiple_of(usize::from(F2_BLOCK)),
        0,
    );
    bp.card().to_host.push_back(superframe);
    let got = read_all(&mut bp, &mut sdpcm);
    assert_eq!(
        got,
        vec![
            (Channel::Event, bytes(40, 5)),
            (Channel::Data, bytes(100, 6))
        ]
    );
}

#[test]
fn a_corrupt_frame_is_terminated_and_skipped() {
    let (mut bp, mut sdpcm) = bus();
    let mut bad = frame(2, &bytes(20, 7), 8, 0);
    bad[3] ^= 0x10;
    bp.card().to_host.push_back(bad);
    bp.card().to_host.push_back(frame(1, &[9], 8, 0));
    let got = read_all(&mut bp, &mut sdpcm);
    assert_eq!(bp.card().f1(0x1000D), 0x01, "the read was terminated");
    assert_eq!(got, vec![(Channel::Event, vec![9])]);
}

/// Regression: a terminated read whose byte count never emptied was taken
/// as drained, and reading went on over a bus the radio no longer drove.
#[test]
fn a_terminate_whose_count_never_drains_fails_the_read() {
    let (mut bp, mut sdpcm) = bus();
    let mut bad = frame(2, &bytes(20, 7), 8, 0);
    bad[3] ^= 0x10;
    bp.card().to_host.push_back(bad);
    bp.card().set_f1(0x1001B, 1);
    sdpcm.pending = true;
    assert!(sdpcm.read_frames(&mut bp, 4, &mut |_, _| {}).is_err());
}

/// Regression: one transfer the bus failed failed the radio, though a CRC
/// error now and then is an SDIO bus at speed.
#[test]
fn a_read_the_bus_fails_is_refused_so_it_comes_again() {
    let (mut bp, mut sdpcm) = bus();
    bp.card().to_host.push_back(frame(1, &[9], 8, 0));
    bp.card().failing = 1;
    sdpcm.pending = true;
    assert!(sdpcm.read_frames(&mut bp, 4, &mut |_, _| {}).is_ok());
    assert_eq!(
        bp.card().word(SDIO_CORE + regs::TOSBMAILBOX),
        0x01,
        "refused, so the processor sends it again"
    );
}

/// Regression: a batch's room was sized by the largest frame's operations,
/// though a shorter frame can take more, so a frame was taken before the
/// batch had room for it.
#[test]
fn a_batch_has_room_for_any_frame_up_to_the_largest() {
    use crate::backplane::{frame_ops, frame_ops_at_most};
    let block = usize::from(F2_BLOCK);
    assert!(
        frame_ops(2 * block) < frame_ops(2 * block - 4),
        "a shorter frame can take more"
    );
    for most in (4..=4 * block).step_by(4) {
        let bound = frame_ops_at_most(most);
        assert!(
            (4..=most).step_by(4).all(|len| frame_ops(len) <= bound),
            "{most}"
        );
    }
}

/// Send one 64-byte data frame.
fn send_one(bp: &mut Backplane<Dongle>, sdpcm: &mut Sdpcm) -> Result<usize, Errno> {
    let mut one = Some(());
    sdpcm.send_frames(bp, Channel::Data, 64, |out| {
        one.take()?;
        out[..64].fill(1);
        Some(64)
    })
}

#[test]
fn a_batch_the_bus_fails_is_dropped_until_failures_run_on() {
    let (mut bp, mut sdpcm) = bus();
    bp.card().to_host.push_back(frame(1, &[0xEE], 50, 0));
    read_all(&mut bp, &mut sdpcm);
    bp.card().failing = 1;
    assert_eq!(send_one(&mut bp, &mut sdpcm), Ok(0), "dropped");
    assert_eq!(
        send_one(&mut bp, &mut sdpcm),
        Ok(1),
        "one that goes starts the count again"
    );
    for _ in 1..TRANSFER_FAILURES_MAX {
        bp.card().failing = 1;
        assert_eq!(send_one(&mut bp, &mut sdpcm), Ok(0));
    }
    bp.card().failing = 1;
    assert!(send_one(&mut bp, &mut sdpcm).is_err(), "the bus failed");
    let seqs: Vec<u8> = bp.card().from_host.iter().map(|f| f[4]).collect();
    assert_eq!(seqs, [0xFF], "a dropped batch spends no sequence");
}

#[test]
fn a_frame_unlike_its_announcement_is_refused_until_the_processor_handles_it() {
    let (mut bp, mut sdpcm) = bus();
    bp.card().to_host.push_back(frame(1, &[1], 8, 64));
    bp.card().to_host.push_back(frame(2, &bytes(200, 8), 8, 0));
    let got = read_all(&mut bp, &mut sdpcm);
    assert_eq!(got.len(), 1);
    assert_eq!(
        bp.card().word(SDIO_CORE + regs::TOSBMAILBOX),
        0x01,
        "refused"
    );
    assert!(
        !sdpcm.pending(),
        "nothing is read until the refusal is handled"
    );
    bp.card()
        .set_word(SDIO_CORE + regs::INTSTATUS, int::HOST_INT);
    bp.card()
        .set_word(SDIO_CORE + regs::TOHOSTMAILBOXDATA, 0x01);
    sdpcm.take_interrupt(&mut bp).unwrap();
    assert!(sdpcm.pending());
}

#[test]
fn ending_a_read_costs_one_call_once_its_counters_drain() {
    let (mut bp, mut sdpcm) = bus();
    let mut corrupt = frame(1, &[1, 2, 3], 8, 0);
    corrupt[2] ^= 1;
    bp.card().to_host.push_back(corrupt);
    sdpcm.pending = true;
    let before = bp.card().batches;
    sdpcm.read_frames(&mut bp, 1, &mut |_, _| {}).unwrap();
    assert_eq!(bp.card().batches - before, 2, "the read, then its end");
    assert_eq!(bp.card().f1(0x1000D), 0x01, "the read ended");
}

#[test]
fn counters_that_never_drain_end_in_a_bounded_wait() {
    let (mut bp, _) = bus();
    bp.card().set_f1(terminate::WFRAMEBC[0], 1);
    let before = bp.card().batches;
    assert_eq!(Sdpcm::terminate_write(&mut bp), Err(Errno::TimedOut));
    assert_eq!(bp.card().batches - before, terminate::POLLS);
}

#[test]
fn sending_spends_credit_and_pads_with_zeros() {
    let (mut bp, mut sdpcm) = bus();
    bp.card().region()[..64].fill(0xAB);
    sdpcm
        .send(&mut bp, Channel::Control, 5, false, |body| {
            body.copy_from_slice(b"hello");
            Ok(())
        })
        .unwrap();
    let sent = bp.card().from_host.pop().expect("a frame");
    assert_eq!(sent.len(), 20, "rounded to a word");
    assert_eq!(&sent[..4], &[17, 0, !17, 0xFF]);
    assert_eq!(sent[4], 0xFF, "the first sequence number");
    assert_eq!(sent[5], 0, "the control channel");
    assert_eq!(sent[7], 12, "the payload follows the header");
    assert_eq!(&sent[12..17], b"hello");
    assert!(
        sent[17..].iter().all(|&b| b == 0),
        "padding carries nothing"
    );
    assert_eq!(
        sdpcm.send(&mut bp, Channel::Control, 1, false, |_| Ok(())),
        Err(Errno::WouldBlock),
        "the one credit is spent"
    );
}

#[test]
fn a_frame_carrying_a_secret_leaves_nothing_in_the_region() {
    let (mut bp, mut sdpcm) = bus();
    sdpcm
        .send(&mut bp, Channel::Control, 16, true, |body| {
            body.fill(0x5A);
            Ok(())
        })
        .unwrap();
    assert!(bp.card().region()[..28].iter().all(|&b| b == 0));
    assert!(bp.card().from_host[0][12..28].iter().all(|&b| b == 0x5A));
}

/// Regression: a send whose transfer failed, and whose terminate failed
/// after it, returned with the secret still in the region.
#[test]
fn a_secret_leaves_the_region_however_its_send_fails() {
    let (mut bp, mut sdpcm) = bus();
    bp.card().failing = 2;
    assert!(sdpcm
        .send(&mut bp, Channel::Control, 16, true, |body| {
            body.fill(0x5A);
            Ok(())
        })
        .is_err());
    assert!(bp.card().region()[..28].iter().all(|&b| b == 0));
}

#[test]
fn the_interrupt_is_acknowledged_and_says_frames_wait() {
    let (mut bp, mut sdpcm) = bus();
    bp.card()
        .set_word(SDIO_CORE + regs::INTSTATUS, int::FRAME_IND | 0x100);
    sdpcm.take_interrupt(&mut bp).unwrap();
    assert!(sdpcm.pending());
    assert_eq!(
        bp.card().word(SDIO_CORE + regs::INTSTATUS),
        0x100,
        "only what the host takes is cleared"
    );
}

#[test]
fn the_mailbox_reports_a_halt_another_version_and_flow_control() {
    let (mut bp, mut sdpcm) = bus();
    let mailbox_word = |bp: &mut Backplane<Dongle>, word: u32| {
        bp.card()
            .set_word(SDIO_CORE + regs::INTSTATUS, int::HOST_INT);
        bp.card()
            .set_word(SDIO_CORE + regs::TOHOSTMAILBOXDATA, word);
    };
    mailbox_word(&mut bp, 0x10);
    assert_eq!(sdpcm.take_interrupt(&mut bp), Err(BusError::Halted));
    mailbox_word(&mut bp, 0x02 | 3 << 16);
    assert_eq!(sdpcm.take_interrupt(&mut bp), Err(BusError::Version(3)));
    mailbox_word(&mut bp, 0x02 | 4 << 16);
    sdpcm.take_interrupt(&mut bp).unwrap();
    assert_eq!(
        bp.card().word(SDIO_CORE + regs::TOSBMAILBOX),
        0x02,
        "acknowledged"
    );
    bp.card().to_host.push_back(frame(1, &[1], 8, 0));
    read_all(&mut bp, &mut sdpcm);
    assert!(sdpcm.may_send(Channel::Data));
    mailbox_word(&mut bp, 0x04 | 0x04 << 24);
    sdpcm.take_interrupt(&mut bp).unwrap();
    assert!(!sdpcm.may_send(Channel::Data), "best effort is held off");
    assert!(sdpcm.may_send(Channel::Control), "commands never are");
}
