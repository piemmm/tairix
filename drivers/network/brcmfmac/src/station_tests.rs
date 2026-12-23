use alloc::vec;
use alloc::vec::Vec;

use super::*;

fn channel(band: Band, number: u8) -> Channel {
    Channel::new(band, number).unwrap()
}

/// A BSS description of the firmware's layout carrying `ies`.
pub fn bss(bssid: [u8; 6], spec: u16, rssi: i16, ies: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; BSS_FIXED];
    out[..4].copy_from_slice(&109u32.to_le_bytes());
    let length = u32::try_from(BSS_FIXED + ies.len()).unwrap();
    out[4..8].copy_from_slice(&length.to_le_bytes());
    out[8..14].copy_from_slice(&bssid);
    out[14..16].copy_from_slice(&100u16.to_le_bytes());
    out[16..18].copy_from_slice(&0x0411u16.to_le_bytes());
    out[72..74].copy_from_slice(&spec.to_le_bytes());
    out[78..80].copy_from_slice(&rssi.to_le_bytes());
    out[116..118].copy_from_slice(&128u16.to_le_bytes());
    out[120..124].copy_from_slice(&u32::try_from(ies.len()).unwrap().to_le_bytes());
    out.extend_from_slice(ies);
    out
}

/// An escan result event's data carrying one BSS.
pub fn result(bss: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; ESCAN_RESULT_FIXED];
    out[..4].copy_from_slice(
        &u32::try_from(ESCAN_RESULT_FIXED + bss.len())
            .unwrap()
            .to_le_bytes(),
    );
    out[4..8].copy_from_slice(&109u32.to_le_bytes());
    out[10..12].copy_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(bss);
    out
}

#[test]
fn a_20_mhz_channel_round_trips_in_both_layouts() {
    for io in [IoType::Ac, IoType::N] {
        for ch in [
            channel(Band::Ghz2_4, 1),
            channel(Band::Ghz2_4, 13),
            channel(Band::Ghz5, 36),
            channel(Band::Ghz5, 165),
        ] {
            let spec = chanspec(io, ch);
            assert_eq!(
                decode_chanspec(io, spec),
                Some(Spec {
                    channel: ch,
                    width: ChannelWidth::Mhz20
                })
            );
        }
    }
    assert_eq!(chanspec(IoType::Ac, channel(Band::Ghz2_4, 6)), 0x1006);
    assert_eq!(chanspec(IoType::Ac, channel(Band::Ghz5, 149)), 0xD095);
    assert_eq!(chanspec(IoType::N, channel(Band::Ghz2_4, 6)), 0x2B06);
    assert_eq!(chanspec(IoType::N, channel(Band::Ghz5, 36)), 0x1B24);
}

#[test]
fn a_wide_chanspec_names_its_control_channel() {
    let at = |spec| decode_chanspec(IoType::Ac, spec).map(|s| (s.channel.number(), s.width));
    assert_eq!(at(0xD826), Some((36, ChannelWidth::Mhz40)), "40 MHz, lower");
    assert_eq!(at(0xD926), Some((40, ChannelWidth::Mhz40)), "40 MHz, upper");
    assert_eq!(
        at(0xE32A),
        Some((48, ChannelWidth::Mhz80)),
        "80 MHz, fourth"
    );
    assert_eq!(at(0x4006), None, "a band the radio lacks");
    assert_eq!(at(0xC006 | 0x0800), None, "a width it does not run");
    assert_eq!(IoType::from_version(1), IoType::N);
    assert_eq!(IoType::from_version(2), IoType::Ac);
}

#[test]
fn an_active_scan_probes_everyone_and_each_name() {
    let hidden = Ssid::new(b"attic").unwrap();
    let specs = [0x1001, 0x1006, 0xD024];
    let v1 = escan(false, true, &[hidden], &specs, 0x1234).unwrap();
    assert_eq!(&v1[..8], &[1, 0, 0, 0, 1, 0, 0x34, 0x12]);
    let params = &v1[8..];
    assert_eq!(params[42], 2, "any BSS");
    assert_eq!(params[43], 0, "active");
    assert_eq!(&params[60..64], &(2u32 << 16 | 3).to_le_bytes());
    assert_eq!(&params[64..70], &[0x01, 0x10, 0x06, 0x10, 0x24, 0xD0]);
    let ssids = &params[72..];
    assert_eq!(&ssids[..4], &[0; 4], "the wildcard first");
    assert_eq!(&ssids[36..40], &5u32.to_le_bytes());
    assert_eq!(&ssids[40..45], b"attic");
    assert_eq!(v1.len(), 8 + 72 + 2 * 36);
    let v2 = escan(true, false, &[], &[], 7).unwrap();
    assert_eq!(&v2[8..12], &[2, 0, 72, 0], "version and length");
    assert_eq!(&v2[8 + 48..8 + 52], &1u32.to_le_bytes(), "passive");
    assert_eq!(&v2[8 + 68..8 + 72], &[0; 4], "every channel, no SSID");
    assert_eq!(
        escan(false, true, &[], &[0; MAX_SCAN_CHANNELS + 1], 1),
        Err(Errno::LengthOutOfRange)
    );
}

#[test]
fn a_scan_result_is_believed_only_within_its_own_lengths() {
    let ies = [0u8, 4, b'h', b'o', b'm', b'e'];
    let good = bss([2, 0, 0, 0, 0, 1], 0x1006, -48, &ies);
    let heard = escan_result(IoType::Ac, &result(&good)).unwrap();
    assert_eq!(heard.bssid, [2, 0, 0, 0, 0, 1]);
    assert_eq!(heard.channel, channel(Band::Ghz2_4, 6));
    assert_eq!(heard.signal_dbm, -48);
    assert_eq!((heard.beacon_interval, heard.capability), (100, 0x0411));
    assert_eq!(heard.ies, ies);

    let mut long_ies = good.clone();
    long_ies[120..124].copy_from_slice(&7u32.to_le_bytes());
    assert_eq!(
        escan_result(IoType::Ac, &result(&long_ies)),
        None,
        "elements past the BSS"
    );
    let mut long_ssid = good.clone();
    long_ssid[18] = 33;
    assert_eq!(escan_result(IoType::Ac, &result(&long_ssid)), None);
    let mut two = result(&good);
    two[10] = 2;
    assert_eq!(escan_result(IoType::Ac, &two), None, "one BSS per result");
    let mut short = result(&good);
    short.truncate(short.len() - 1);
    assert_eq!(
        escan_result(IoType::Ac, &short),
        None,
        "a buffer past its event"
    );
    let loud = bss([2; 6], 0x1006, 300, &[]);
    assert_eq!(
        escan_result(IoType::Ac, &result(&loud)).unwrap().signal_dbm,
        i8::MAX
    );
}

#[test]
fn a_join_names_the_network_the_ap_and_its_channel() {
    let ssid = Ssid::new(b"home").unwrap();
    let value = join(&ssid, [2, 0x57, 0x32, 0, 0, 1], 0x1006);
    assert_eq!(&value[..8], &[4, 0, 0, 0, b'h', b'o', b'm', b'e']);
    assert_eq!(value[36], 0xFF);
    assert_eq!(&value[56..62], &[2, 0x57, 0x32, 0, 0, 1]);
    assert_eq!(&value[64..70], &[1, 0, 0, 0, 0x06, 0x10]);
}

#[test]
fn each_security_path_sets_the_firmware_words() {
    let wpa2 = security(
        Some(Akm::Psk),
        Some(Cipher::Ccmp128),
        Some(Cipher::Ccmp128),
        Mfp::Capable,
        &JoinAuth::Open,
    )
    .unwrap();
    assert_eq!(
        wpa2,
        Security {
            wpa_auth: 0x80,
            auth: 0,
            wsec: 4,
            mfp: 1
        }
    );
    let sha256 = security(
        Some(Akm::PskSha256),
        Some(Cipher::Ccmp128),
        Some(Cipher::Ccmp128),
        Mfp::Required,
        &JoinAuth::Open,
    )
    .unwrap();
    assert_eq!(sha256.wpa_auth, 0x8000);
    let sae = security(
        Some(Akm::Sae),
        Some(Cipher::Ccmp128),
        Some(Cipher::Ccmp128),
        Mfp::Required,
        &JoinAuth::SaeHost,
    )
    .unwrap();
    assert_eq!(
        sae,
        Security {
            wpa_auth: 0x4_0000,
            auth: 3,
            wsec: 4,
            mfp: 2
        }
    );
    let open = security(None, None, None, Mfp::Disabled, &JoinAuth::Open).unwrap();
    assert_eq!(
        open,
        Security {
            wpa_auth: 0,
            auth: 0,
            wsec: 0,
            mfp: 0
        }
    );
    assert_eq!(
        security(
            Some(Akm::Psk),
            Some(Cipher::Gcmp256),
            Some(Cipher::Ccmp128),
            Mfp::Disabled,
            &JoinAuth::Open
        ),
        Err(Errno::NotSupported)
    );
    assert_eq!(
        security(
            Some(Akm::Sae),
            Some(Cipher::Ccmp128),
            Some(Cipher::Ccmp128),
            Mfp::Required,
            &JoinAuth::SaeOffload { password: b"pw" }
        ),
        Err(Errno::NotSupported),
        "no pinned firmware runs SAE itself"
    );
}

#[test]
fn keys_are_installed_by_kind() {
    let key = [0x11u8; 16];
    let pairwise = KeyParams {
        kind: KeyKind::Pairwise,
        index: 0,
        cipher: Cipher::Ccmp128,
        rsc: [0; 8],
        key: &key,
    };
    let mut value = [0xA5u8; WSEC_KEY_LEN];
    wsec_key(&pairwise, [2, 0, 0, 0, 0, 1], &mut value).unwrap();
    assert_eq!(&value[4..8], &16u32.to_le_bytes());
    assert_eq!(&value[8..24], &key);
    assert_eq!(&value[112..116], &4u32.to_le_bytes(), "AES");
    assert_eq!(&value[116..120], &[0; 4], "not primary");
    assert_eq!(&value[156..162], &[2, 0, 0, 0, 0, 1], "the AP's");
    let rsc = [1, 2, 3, 4, 5, 6, 0, 0];
    let group = KeyParams {
        kind: KeyKind::Group,
        index: 1,
        cipher: Cipher::Ccmp128,
        rsc,
        key: &key,
    };
    wsec_key(&group, [2, 0, 0, 0, 0, 1], &mut value).unwrap();
    assert_eq!(&value[..4], &1u32.to_le_bytes());
    assert_eq!(&value[116..120], &2u32.to_le_bytes(), "primary");
    assert_eq!(&value[132..136], &1u32.to_le_bytes(), "its counter given");
    assert_eq!(&value[140..144], &[3, 4, 5, 6]);
    assert_eq!(&value[144..146], &[1, 2]);
    assert_eq!(&value[156..162], &[0; 6]);
    let gcmp = KeyParams {
        kind: KeyKind::Pairwise,
        index: 0,
        cipher: Cipher::Gcmp128,
        rsc: [0; 8],
        key: &key,
    };
    assert_eq!(
        wsec_key(&gcmp, [0; 6], &mut value),
        Err(Errno::NotSupported)
    );
}

#[test]
fn the_sae_relay_frames_are_built_and_checked() {
    let frame = auth_frame([2, 0, 0, 0, 0, 1], 36, 7, b"commit").unwrap();
    assert_eq!(&frame[4..8], &4000u32.to_le_bytes());
    assert_eq!(&frame[8..12], &[6, 0, 0xB0, 0]);
    assert_eq!(&frame[12..14], &36u16.to_le_bytes());
    assert_eq!(&frame[14..26], &[2, 0, 0, 0, 0, 1, 2, 0, 0, 0, 0, 1]);
    assert_eq!(&frame[28..32], &7u32.to_le_bytes());
    assert_eq!(&frame[32..], b"commit");

    let ssid = Ssid::new(b"office").unwrap();
    let ok = auth_status([2, 0, 0, 0, 0, 1], &ssid, 0, &[9; 16]);
    assert_eq!(&ok[..2], &4u16.to_le_bytes());
    assert_eq!(
        &ok[8..18],
        &[6, 0, 0, 0, b'o', b'f', b'f', b'i', b'c', b'e']
    );
    assert_eq!(&ok[44..60], &[9; 16]);
    assert_eq!(
        &auth_status([0; 6], &ssid, 1, &[0; 16])[..2],
        &3u16.to_le_bytes()
    );

    assert_eq!(auth_request(&ok), Some([2, 0, 0, 0, 0, 1]));
    assert_eq!(auth_request(&ok[..59]), None);
    // Regression: a frame was dropped unless the header the firmware left on it
    // read as an authentication's, which the vendor's driver never relies on.
    let mut rx = vec![0u8; 16 + 24];
    rx.extend_from_slice(b"confirm");
    assert_eq!(auth_frame_body(&rx), Some(b"confirm".as_slice()));
    assert_eq!(auth_frame_body(&rx[..16 + 23]), None, "no whole header");
}

/// Regression: any answer at all was taken for the v2 layout.
#[test]
fn the_scan_layout_is_the_version_the_firmware_states() {
    assert!(takes_scan_v2(&[1, 0, 6, 0, 2, 0]), "the major version");
    assert!(takes_scan_v2(&[2, 0, 6, 0, 0, 0]), "or its own without one");
    assert!(!takes_scan_v2(&[1, 0, 6, 0, 3, 0]));
    assert!(!takes_scan_v2(&[]), "refused");
}

#[test]
fn the_channel_list_keeps_each_20_mhz_channel_once() {
    let mut value = 5u32.to_le_bytes().to_vec();
    for spec in [0x1001u32, 0x1006, 0xD024, 0xD826, 0x1006] {
        value.extend_from_slice(&spec.to_le_bytes());
    }
    let list = channels(IoType::Ac, &value);
    assert_eq!(
        list.iter().map(|(_, ch)| ch.number()).collect::<Vec<_>>(),
        [1, 6, 36],
        "the 40 MHz spec and the repeat dropped"
    );
    assert!(channels(IoType::Ac, &384u32.to_le_bytes()).is_empty());
    assert!(channel_flags(&0x08u32.to_le_bytes()).contains(ChannelFlags::RADAR));
    assert!(channel_flags(&0x08u32.to_le_bytes()).contains(ChannelFlags::PASSIVE));
    assert!(channel_flags(&0x20u32.to_le_bytes()).contains(ChannelFlags::PASSIVE));
    assert_eq!(channel_flags(&[]), ChannelFlags::empty());
}

#[test]
fn capabilities_are_whole_tokens() {
    let cap = b"ap sta wme 802.11d mfp sae_ext fbt \0garbage";
    assert!(has_capability(cap, "mfp"));
    assert!(has_capability(cap, "sae_ext"));
    assert!(
        !has_capability(cap, "sae"),
        "a token's prefix is not the token"
    );
    assert!(!has_capability(cap, "garbage"), "nothing past the NUL");
}

#[test]
fn the_small_values_carry_their_fields() {
    assert_eq!(
        scb_val(3, [1, 2, 3, 4, 5, 6]),
        [3, 0, 0, 0, 1, 2, 3, 4, 5, 6, 0, 0]
    );
    let thresholds = rssi_event(-80, -60);
    assert_eq!(
        &thresholds[4..8],
        &[3, (-80i8).to_le_bytes()[0], (-60i8).to_le_bytes()[0], 127]
    );
    assert_eq!(rssi_event(127, 127)[5..7], [125, 126]);
    assert_eq!(
        country(*b"GB"),
        [b'G', b'B', 0, 0, 0, 0, 0, 0, b'G', b'B', 0, 0]
    );
    assert_eq!(decode_country(b"US\0\0\x05\0\0\0Q1\0\0"), Some(*b"US"));
    // Regression: the first two letters of a longer string named a country.
    assert_eq!(decode_country(b"ALL\0\0\0\0\0ALL\0"), None);
    assert_eq!(decode_country(b"u1\0\0\0\0\0\0\0\0\0\0"), None);
    let mut info = vec![0u8; 80];
    info[0] = 4;
    info[8..12].copy_from_slice(&0x4000u32.to_le_bytes());
    info[68..72].copy_from_slice(&866_700u32.to_le_bytes());
    info[72..76].copy_from_slice(&780_000u32.to_le_bytes());
    assert_eq!(sta_rates(&info), Some((866_700, 780_000)));
    info[68..72].copy_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(sta_rates(&info), Some((0, 780_000)), "not known yet");
    info[8] = 0;
    info[9] = 0;
    assert_eq!(sta_rates(&info), None, "no statistics kept");
    assert_eq!(assoc_request_len(&[40, 1, 0, 0, 9, 0, 0, 0]), Some(296));
    assert_eq!(assoc_request_len(&[40, 0, 0]), None);
}
