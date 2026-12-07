use alloc::vec;

use super::*;

fn ok_cancel() -> ErrorBox {
    ErrorBox {
        category: Category::Question,
        bare_title: false,
        task: b"SciCalc".to_vec(),
        message: b"Quit without saving?".to_vec(),
        buttons: vec![b"OK".to_vec(), b"Cancel".to_vec(), b"Save".to_vec()],
        default: Some(0),
        cancel: Some(1),
    }
}

#[test]
fn a_box_crosses_whole() {
    let mut bytes = Vec::new();
    assert!(ok_cancel().encode(&mut bytes));
    assert_eq!(ErrorBox::decode(&bytes), Some(ok_cancel()));
}

#[test]
fn a_box_is_written_into_exactly_the_room_it_holds() {
    let mut bytes = Vec::new();
    assert!(ok_cancel().encode(&mut bytes));
    assert_eq!(bytes.capacity(), bytes.len(), "nothing grown past it");
}

#[test]
fn every_short_or_long_reading_of_a_box_is_refused() {
    let mut bytes = Vec::new();
    assert!(ok_cancel().encode(&mut bytes));
    for end in 0..bytes.len() {
        assert_eq!(ErrorBox::decode(&bytes[..end]), None, "{end} bytes");
    }
    bytes.push(0);
    assert_eq!(ErrorBox::decode(&bytes), None, "a byte too many");
}

#[test]
fn a_box_breaking_a_bound_neither_crosses_nor_is_read() {
    let broken = [
        ErrorBox {
            buttons: Vec::new(),
            default: None,
            cancel: None,
            ..ok_cancel()
        },
        ErrorBox {
            default: Some(3),
            ..ok_cancel()
        },
        ErrorBox {
            cancel: Some(0),
            ..ok_cancel()
        },
        ErrorBox {
            message: vec![b'x'; MESSAGE_MOST + 1],
            ..ok_cancel()
        },
        ErrorBox {
            task: vec![b'x'; crate::desktop::TASK_NAME_MOST + 1],
            ..ok_cancel()
        },
        ErrorBox {
            buttons: vec![Vec::new()],
            default: None,
            cancel: None,
            ..ok_cancel()
        },
        ErrorBox {
            buttons: vec![b"B".to_vec(); BUTTONS_MOST + 1],
            ..ok_cancel()
        },
    ];
    for broken in broken {
        let mut bytes = Vec::new();
        assert!(!broken.encode(&mut bytes), "{broken:?}");
        assert!(bytes.is_empty());
    }
    let mut bytes = Vec::new();
    assert!(ok_cancel().encode(&mut bytes));
    bytes[0] = 9;
    assert_eq!(ErrorBox::decode(&bytes), None, "no such category");
    bytes[0] = 0;
    bytes[1] = 2;
    assert_eq!(ErrorBox::decode(&bytes), None, "no such flag");
}

#[test]
fn any_bytes_are_read_as_a_box_or_refused_and_a_box_read_crosses_again() {
    let mut rng = tairix_fuzzseed::Prng::new(tairix_fuzzseed::start(
        "any_bytes_are_read_as_a_box_or_refused_and_a_box_read_crosses_again",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let mut seed = Vec::new();
    assert!(ok_cancel().encode(&mut seed));
    for _ in 0..20_000 {
        let mut bytes = if rng.below(2) == 0 {
            seed.clone()
        } else {
            vec![0; rng.below(64)]
        };
        for _ in 0..=rng.below(4) {
            if !bytes.is_empty() {
                let at = rng.below(bytes.len());
                bytes[at] = u8::try_from(rng.below(256)).unwrap_or(0);
            }
        }
        if let Some(read) = ErrorBox::decode(&bytes) {
            let mut again = Vec::new();
            assert!(read.encode(&mut again));
            assert_eq!(again, bytes, "one box, one reading");
        }
    }
}
