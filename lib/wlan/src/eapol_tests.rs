use alloc::vec::Vec;

use super::{
    info, kde, key_data, set_mic, EapolError, KdeSelector, KeyDataItem, KeyFrame, KeyFrameSpec,
    KEY_FRAME_MIN,
};
use crate::ie::{self, id, IeError};

fn spec(data: &[u8]) -> KeyFrameSpec<'_> {
    KeyFrameSpec {
        info: 2 | info::PAIRWISE | info::ACK,
        key_len: 16,
        replay: 0x0102_0304_0506_0708,
        nonce: [0xa5; 32],
        rsc: [1, 2, 3, 4, 5, 6, 7, 8],
        data,
    }
}

#[test]
fn a_built_frame_parses_back_field_for_field() {
    let mut frame = spec(&[0xdd, 0]).build().unwrap();
    set_mic(&mut frame, &[0x3c; 16]);
    let parsed = KeyFrame::parse(&frame).unwrap();
    assert_eq!(parsed.info, 2 | info::PAIRWISE | info::ACK);
    assert_eq!(parsed.version(), 2);
    assert!(parsed.has(info::PAIRWISE | info::ACK) && !parsed.has(info::MIC));
    assert_eq!(parsed.key_len, 16);
    assert_eq!(parsed.replay, 0x0102_0304_0506_0708);
    assert_eq!(parsed.nonce, [0xa5; 32]);
    assert_eq!(parsed.rsc, [1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(parsed.mic, [0x3c; 16]);
    assert_eq!(parsed.data, &[0xdd, 0]);
    // Where 802.11-2020 Figure 12-32 places each field.
    assert_eq!(frame[4], 2, "RSN descriptor");
    assert_eq!(
        &frame[5..7],
        &(2 | info::PAIRWISE | info::ACK).to_be_bytes()
    );
    assert_eq!(&frame[7..9], &16u16.to_be_bytes());
    assert_eq!(&frame[9..17], &0x0102_0304_0506_0708u64.to_be_bytes());
    assert_eq!(&frame[17..49], &[0xa5; 32]);
    assert_eq!(&frame[49..65], &[0; 16], "the IV");
    assert_eq!(&frame[65..73], &[1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(&frame[81..97], &[0x3c; 16]);
    assert_eq!(&frame[97..99], &2u16.to_be_bytes());
    assert_eq!(&frame[99..], &[0xdd, 0]);
    let zeroed = parsed.mic_input().concat();
    assert_eq!(zeroed.len(), frame.len());
    assert!(zeroed[81..97].iter().all(|&b| b == 0));
    assert_eq!((&zeroed[..81], &zeroed[97..]), (&frame[..81], &frame[97..]));
}

#[test]
fn padding_past_the_body_is_ignored_and_short_frames_refused() {
    let mut frame = spec(&[]).build().unwrap();
    frame.extend_from_slice(&[0; 20]);
    assert_eq!(KeyFrame::parse(&frame).unwrap().raw.len(), KEY_FRAME_MIN);
    assert_eq!(
        KeyFrame::parse(&frame[..KEY_FRAME_MIN - 1]),
        Err(EapolError::Truncated)
    );
    let mut lying = spec(&[1, 2, 3]).build().unwrap();
    lying[98] = 50;
    assert_eq!(KeyFrame::parse(&lying), Err(EapolError::Truncated));
    let mut long_body = spec(&[]).build().unwrap();
    long_body[3] = 0xff;
    assert_eq!(KeyFrame::parse(&long_body), Err(EapolError::Truncated));
}

#[test]
fn only_an_rsn_key_frame_is_read() {
    let frame = spec(&[]).build().unwrap();
    for (offset, value) in [(0, 0), (0, 4), (1, 0), (4, 254)] {
        let mut bad = frame.clone();
        bad[offset] = value;
        assert_eq!(
            KeyFrame::parse(&bad),
            Err(EapolError::NotKey),
            "{offset}={value}"
        );
    }
}

#[test]
fn key_data_walks_elements_and_kdes_and_stops_at_padding() {
    let mut data = Vec::new();
    ie::push(&mut data, id::RSN, &[1, 0]).unwrap();
    data.extend_from_slice(&[0xdd, 8, 0x00, 0x0f, 0xac, 1, 1, 0, 0xee, 0xee]);
    data.extend_from_slice(&[0xdd, 4, 0x00, 0x50, 0xf2, 2]);
    data.extend_from_slice(&[0xdd, 0, 0, 0]);
    let items = key_data(&data).unwrap();
    assert_eq!(items.len(), 3);
    assert!(matches!(items[0], KeyDataItem::Element(element) if element.id == id::RSN));
    assert_eq!(
        items[1],
        KeyDataItem::Kde {
            selector: kde::GTK,
            data: &[1, 0, 0xee, 0xee]
        }
    );
    let microsoft = KdeSelector {
        oui: [0x00, 0x50, 0xf2],
        kind: 2,
    };
    assert_eq!(
        items[2],
        KeyDataItem::Kde {
            selector: microsoft,
            data: &[]
        },
        "every vendor element in key data is a KDE"
    );
    assert_eq!(
        key_data(&[0xdd]).unwrap().len(),
        0,
        "a single padding octet"
    );
    assert!(key_data(&[]).unwrap().is_empty());
    assert!(key_data(&[0x30]).is_err());
    assert!(key_data(&[0x30, 9, 1]).is_err());
    assert_eq!(
        key_data(&[0xdd, 3, 0x00, 0x0f, 0xac]),
        Err(EapolError::KeyData(IeError::Malformed(0xdd))),
        "a KDE too short for its selector"
    );
}

#[test]
fn the_kde_selectors_are_the_specifications_bytes() {
    let transition_disable = [0xdd, 5, 0x50, 0x6f, 0x9a, 0x20, 0x01];
    assert_eq!(
        key_data(&transition_disable).unwrap(),
        [KeyDataItem::Kde {
            selector: kde::TRANSITION_DISABLE,
            data: &[0x01]
        }]
    );
    let ieee_type_32 = [0xdd, 5, 0x00, 0x0f, 0xac, 0x20, 0x01];
    assert_ne!(
        key_data(&ieee_type_32).unwrap()[0],
        KeyDataItem::Kde {
            selector: kde::TRANSITION_DISABLE,
            data: &[0x01]
        },
        "an IEEE data type 32 is not the Wi-Fi Alliance's indication"
    );
    let igtk = [0xdd, 6, 0x00, 0x0f, 0xac, 0x09, 4, 0];
    assert!(matches!(
        key_data(&igtk).unwrap()[0],
        KeyDataItem::Kde { selector, .. } if selector == kde::IGTK
    ));
}

#[test]
fn oversize_key_data_is_refused_when_built() {
    let data = alloc::vec![0u8; super::MAX_KEY_DATA + 1];
    assert_eq!(spec(&data).build(), Err(EapolError::Truncated));
}
