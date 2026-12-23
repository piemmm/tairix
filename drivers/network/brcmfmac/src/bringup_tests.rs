use alloc::vec::Vec;

use super::*;
use crate::mock::{CountingDelay, Dongle, CORES, RAMBASE, RAMSIZE};
use crate::proto::{GET_VAR, SET_VAR};

pub const ADDRESS: [u8; 6] = [0xdc, 0xa6, 0x32, 1, 2, 3];
pub const FALLBACK: [u8; 6] = [0x06, 0, 0, 0, 0, 9];

/// The chanspecs the scripted firmware lists: 1, 6, 11, 36, and 52 behind
/// radar detection.
const SPECS: [u32; 5] = [0x1001, 0x1006, 0x100B, 0xD024, 0xD034];

/// A dongle whose firmware answers a bring-up as the CYW43455's does.
pub fn scripted() -> Dongle {
    let mut dongle = Dongle::new(6);
    let firmware = &mut dongle.firmware;
    firmware
        .vars
        .insert("cur_etheraddr".into(), ADDRESS.to_vec());
    firmware.vars.insert(
        "ver".into(),
        b"wl0: Aug 29 2023 01:51:02 version 7.45.265 (28bca26 CY) FWID 01-b677b91b\n".to_vec(),
    );
    firmware.vars.insert(
        "cap".into(),
        b"ap sta wme 802.11d 802.11h mfp sae_ext fbt ".to_vec(),
    );
    firmware
        .vars
        .insert("country".into(), b"XZ\0\0\0\0\0\0XZ\0\0".to_vec());
    let mut specs = u32::try_from(SPECS.len()).unwrap().to_le_bytes().to_vec();
    for spec in SPECS {
        specs.extend_from_slice(&spec.to_le_bytes());
        let flags: u32 = if spec == 0xD034 { 0x08 } else { 0 };
        firmware.var_params.insert(
            ("per_chan_info".into(), spec.to_le_bytes().to_vec()),
            flags.to_le_bytes().to_vec(),
        );
    }
    firmware.vars.insert("chanspecs".into(), specs);
    firmware
        .answers
        .insert(crate::proto::cmd::GET_VERSION, 2u32.to_le_bytes().to_vec());
    firmware
        .refuse_vars
        .insert("scan_ver".into(), crate::proto::bcme::UNSUPPORTED);
    firmware
        .refuse_vars
        .insert("sup_wpa".into(), crate::proto::bcme::UNSUPPORTED);
    dongle
}

pub fn image() -> Vec<u8> {
    let mut image: Vec<u8> = (0..5003u32)
        .map(|i| u8::try_from(i * 13 % 256).unwrap())
        .collect();
    image[..4].copy_from_slice(&0xEA00_0012u32.to_le_bytes());
    image
}

pub fn loaded() -> Loaded {
    Loaded {
        image: image(),
        nvram: b"boardrev=0x1304\nsromrev=11\n".to_vec(),
        clm: (0..3000u32).map(|i| u8::try_from(i % 7).unwrap()).collect(),
    }
}

pub fn up(dongle: Dongle) -> Result<Up<Dongle, CountingDelay>, BringUpError> {
    bring_up(
        dongle,
        CountingDelay::default(),
        || Ok(MacAddress::new(FALLBACK)),
        None,
        |revision| {
            assert_eq!(revision, 6, "the firmware is chosen by the chip's revision");
            Ok(loaded())
        },
    )
}

#[test]
fn the_radio_comes_up_running_its_firmware_with_its_settings_made() {
    let mut up = up(scripted()).expect("the scripted radio comes up");
    assert!(up.version.contains("7.45.265"));
    let dongle = up.radio.device_mut().backplane().card();
    assert_eq!(dongle.block_sizes[1..3], [64, 512]);
    assert!(dongle.enabled[1] && dongle.enabled[2]);
    let image = image();
    let start = 0;
    assert_eq!(
        &dongle.ram()[start..image.len()],
        &image[..],
        "the image at the RAM base"
    );
    let nvram = crate::nvram::image(&loaded().nvram).unwrap();
    let top = RAMSIZE as usize;
    assert_eq!(
        &dongle.ram()[top - nvram.len()..top],
        &nvram[..],
        "the NVRAM at the top"
    );
    assert_eq!(
        dongle.word(0),
        0xEA00_0012,
        "the vector where the processor fetches it"
    );
    assert_eq!(
        dongle.word(CORES[2].wrap + 0x408),
        0x01,
        "the processor running"
    );
    assert_eq!(dongle.cccr(0x04), 0x07, "the card's interrupts enabled");
    assert_eq!(
        dongle.cccr(0xF1) & 0x02,
        0x02,
        "a card reset resets the chip too"
    );
    assert_eq!(dongle.f1(0x10008), 0x60, "the 43455's deeper watermark");
    assert_eq!(
        dongle.word(CORES[3].base + 0x24),
        0x2000_00F0,
        "the host's interrupts"
    );
    assert_eq!(
        dongle.word(CORES[3].base + 0x48),
        4 << 16,
        "the protocol version announced"
    );
    let firmware = &dongle.firmware;
    let clm = firmware.sets_of("clmload");
    assert_eq!(clm.len(), 3);
    let flags: Vec<u16> = clm
        .iter()
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    assert_eq!(flags, [0x1002, 0x1000, 0x1004]);
    assert_eq!(
        u32::from_le_bytes([clm[2][4], clm[2][5], clm[2][6], clm[2][7]]),
        200
    );
    let events = firmware.last_set("event_msgs_ext").unwrap();
    assert_eq!(&events[..4], &[1, 3, 25, 0]);
    assert_eq!(
        firmware.last_set("roam_off"),
        Some(1u32.to_le_bytes().to_vec()),
        "the host roams"
    );
    assert!(firmware
        .commands
        .iter()
        .any(|c| c.cmd == crate::proto::cmd::UP));

    let facts = up.radio.facts();
    assert_eq!(*facts.permanent.as_octets(), ADDRESS);
    assert!(facts.sae_host && facts.mfp && !facts.scan_v2);
    assert_eq!(facts.country, *b"XZ");
    let channels: Vec<(u8, bool)> = facts
        .channels
        .as_slice()
        .iter()
        .map(|c| {
            (
                c.channel.number(),
                c.flags
                    .contains(tairix_abi::driver::wlan_channel::ChannelFlags::RADAR),
            )
        })
        .collect();
    assert_eq!(
        channels,
        [(1, false), (6, false), (11, false), (36, false), (52, true)]
    );
}

/// The board file's template, or an address naming no one interface — the
/// unspecified one or a group's — is no address of the board's own.
#[test]
fn a_board_without_an_address_runs_at_the_fallback() {
    let unspecified = [0u8; 6];
    let group = [0x01, 0x00, 0x5e, 0, 0, 1];
    for reported in [TEMPLATE_ADDRESS, unspecified, group] {
        let mut dongle = scripted();
        dongle
            .firmware
            .vars
            .insert("cur_etheraddr".into(), reported.to_vec());
        let mut up = up(dongle).unwrap();
        assert_eq!(
            *up.radio.facts().permanent.as_octets(),
            FALLBACK,
            "{reported:x?}"
        );
        let dongle = up.radio.device_mut().backplane().card();
        assert_eq!(
            dongle
                .firmware
                .commands
                .iter()
                .filter(|c| c.cmd == SET_VAR && c.name.as_deref() == Some("cur_etheraddr"))
                .count(),
            1
        );
    }
}

#[test]
fn the_fallback_is_drawn_only_for_a_board_without_an_address() {
    let drawn = core::cell::Cell::new(0);
    let draw = || {
        drawn.set(drawn.get() + 1);
        Ok(MacAddress::new(FALLBACK))
    };
    let up = bring_up(scripted(), CountingDelay::default(), draw, None, |_| {
        Ok(loaded())
    })
    .expect("up");
    assert_eq!(*up.radio.facts().permanent.as_octets(), ADDRESS);
    assert_eq!(drawn.get(), 0, "its own address needs no randomness");
}

#[test]
fn a_board_without_an_address_and_no_randomness_fails_the_bring_up() {
    let mut dongle = scripted();
    dongle
        .firmware
        .vars
        .insert("cur_etheraddr".into(), TEMPLATE_ADDRESS.to_vec());
    let failed = bring_up(
        dongle,
        CountingDelay::default(),
        || Err(Errno::EntropyNotReady),
        None,
        |_| Ok(loaded()),
    )
    .err()
    .expect("refused");
    assert_eq!(
        (failed.step, failed.cause),
        (Step::Address, Cause::Randomness(Errno::EntropyNotReady))
    );
}

#[test]
fn firmware_that_does_not_read_back_is_never_run() {
    let mut dongle = scripted();
    dongle.corrupt_ram = true;
    let failed = up(dongle).err().unwrap();
    assert_eq!(failed, BringUpError::new(Step::Download, Cause::Verify));
}

#[test]
fn a_refused_regulatory_blob_fails_the_bring_up() {
    let mut dongle = scripted();
    dongle.firmware.refuse_vars.insert("clmload".into(), -1);
    let failed = up(dongle).err().unwrap();
    assert_eq!(
        failed,
        BringUpError {
            step: Step::Settings,
            cause: Cause::Firmware(DeviceError::Firmware(-1)),
            asked: Some(Asked::Variable("clmload")),
        },
        "the failure names what was asked"
    );
    assert_eq!(failed.cause.name(), "firmware refused");
}

/// Regression: a refusal of anything but one code of a setting the vendor's
/// own driver does without kept the radio down.
#[test]
fn what_the_radio_does_without_is_refused_in_the_record_and_not_fatal() {
    const BAD_ARG: i32 = -2;
    let mut dongle = scripted();
    let without = ["txbf", "arpoe", "cap", "event_msgs_ext", "per_chan_info"];
    for name in without {
        dongle.firmware.refuse_vars.insert(name.into(), BAD_ARG);
    }
    dongle
        .firmware
        .refuse_cmds
        .insert(crate::proto::cmd::UP, BAD_ARG);
    let mut up = up(dongle).expect("it comes up without them");
    let noted: Vec<Asked> = up
        .refused
        .iter()
        .filter(|refusal| refusal.code == BAD_ARG)
        .map(|refusal| refusal.asked)
        .collect();
    assert_eq!(
        noted,
        [
            Asked::Variable("txbf"),
            Asked::Variable("arpoe"),
            Asked::Variable("cap"),
            Asked::Command(crate::proto::cmd::UP),
        ]
    );
    let facts = up.radio.facts();
    assert!(!facts.sae_host && !facts.mfp, "it claims nothing unsaid");
    assert_eq!(facts.channels.as_slice().len(), SPECS.len());
    for channel in facts.channels.as_slice() {
        assert!(
            channel
                .flags
                .contains(tairix_abi::driver::wlan_channel::ChannelFlags::PASSIVE),
            "a channel it says nothing of is only listened on"
        );
    }
    let dongle = up.radio.device_mut().backplane().card();
    assert!(
        dongle.firmware.last_set("event_msgs").is_some(),
        "the classic mask in place of the extended"
    );
}

#[test]
fn the_stack_answers_for_itself_with_the_firmware_s_offloads_off() {
    let mut up = up(scripted()).unwrap();
    let dongle = up.radio.device_mut().backplane().card();
    for offload in ["arp_ol", "arpoe", "ndoe", "toe"] {
        assert_eq!(
            dongle.firmware.last_set(offload),
            Some(vec![0; 4]),
            "{offload}"
        );
    }
}

#[test]
fn a_board_file_that_sets_nothing_fails_loading() {
    let failed = bring_up(
        scripted(),
        CountingDelay::default(),
        || Ok(MacAddress::new(FALLBACK)),
        None,
        |_| {
            Ok(Loaded {
                nvram: b"# nothing\n".to_vec(),
                ..loaded()
            })
        },
    )
    .err()
    .unwrap();
    assert_eq!(
        failed,
        BringUpError::new(Step::Load, Cause::Nvram(NvramError::Empty))
    );
}

#[test]
fn another_chip_fails_recognition() {
    let mut dongle = scripted();
    dongle.set_word(crate::chip::ENUM_BASE, 0x1000_4330);
    assert_eq!(up(dongle).err().unwrap().step, Step::Chip);
}

#[test]
fn the_radio_takes_only_the_events_it_acts_on() {
    let mut up = up(scripted()).unwrap();
    let dongle = up.radio.device_mut().backplane().card();
    let mask = dongle.firmware.last_set("event_msgs_ext").unwrap();
    let taken: Vec<u32> = (0..event::COUNT)
        .filter(|&code| mask[4 + code as usize / 8] & 1 << (code % 8) != 0)
        .collect();
    assert_eq!(
        taken,
        [
            event::SET_SSID,
            event::AUTH,
            event::DEAUTH,
            event::DEAUTH_IND,
            event::ASSOC,
            event::REASSOC,
            event::DISASSOC_IND,
            event::LINK,
            event::RSSI,
            event::ESCAN_RESULT,
            event::EXT_AUTH_REQ,
            event::EXT_AUTH_FRAME_RX,
        ]
    );
}

#[test]
fn firmware_without_the_extended_mask_takes_the_classic_one() {
    let mut dongle = scripted();
    dongle
        .firmware
        .refuse_vars
        .insert("event_msgs_ext".into(), crate::proto::bcme::UNSUPPORTED);
    let mut up = up(dongle).unwrap();
    let dongle = up.radio.device_mut().backplane().card();
    assert_eq!(
        dongle.firmware.last_set("event_msgs").map(|m| m.len()),
        Some(16)
    );
    let _ = (GET_VAR, RAMBASE);
}
