use alloc::vec;
use alloc::vec::Vec;

use tairix_riscos_kernel::desktop::{Under, COORD_MOST};
use tairix_riscos_kernel::input::buttons::SELECT;
use tairix_riscos_kernel::input::InputEvent;

use super::*;
use crate::protocol::{Command, Event, DESKTOP};

const VIEW: DragView<'static> = DragView {
    window: 0x2015_1099,
    from: [100, 150],
    corners: [[90, 125], [-140, 155]],
    pulled: true,
    bounds: [-COORD_MOST, -3, 260, COORD_MOST],
    look: DragLook::Unseen,
};

fn bytes_of(view: &DragView<'_>) -> Vec<u8> {
    let mut w = Writer::new();
    Event::Drag(*view).encode(&mut w);
    w.finish()
}

fn pictured(size: [u32; 2], pixels: &[u8]) -> DragView<'_> {
    DragView {
        look: DragLook::Picture { size, pixels },
        ..VIEW
    }
}

#[test]
fn a_drag_of_each_look_decodes_to_itself() {
    let row = vec![0xFF; DRAG_PICTURE_MOST as usize * 4];
    for view in [
        VIEW,
        DragView {
            pulled: false,
            look: DragLook::Band { within: None },
            ..VIEW
        },
        DragView {
            look: DragLook::Band {
                within: Some([0, 0, 0, 0]),
            },
            ..VIEW
        },
        pictured([2, 1], &[1, 2, 3, 3, 0, 0, 0, 0]),
        pictured([DRAG_PICTURE_MOST, 1], &row),
        pictured([1, DRAG_PICTURE_MOST], &row),
    ] {
        let bytes = bytes_of(&view);
        assert_eq!(Event::decode(&bytes), Ok(Event::Drag(view)));
        for short in [bytes.len() - 1, bytes.len() / 2, 1] {
            assert!(Event::decode(&bytes[..short]).is_err(), "cut to {short}");
        }
    }
    let mut w = Writer::new();
    Event::DragGone.encode(&mut w);
    assert_eq!(Event::decode(&w.finish()), Ok(Event::DragGone));
}

#[test]
fn a_drag_out_of_its_bounds_is_refused() {
    let row = vec![0xFF; (DRAG_PICTURE_MOST as usize + 1) * 4];
    for (what, view) in [
        (
            "a place past the desktop's",
            DragView {
                from: [COORD_MOST + 1, 0],
                ..VIEW
            },
        ),
        (
            "a corner past the desktop's",
            DragView {
                corners: [[0, 0], [0, i32::MIN]],
                ..VIEW
            },
        ),
        (
            "bounds the wrong way round",
            DragView {
                bounds: [1, 0, 0, 0],
                ..VIEW
            },
        ),
        (
            "a band shown within nothing",
            DragView {
                look: DragLook::Band {
                    within: Some([0, 1, 0, 0]),
                },
                ..VIEW
            },
        ),
        ("no picture", pictured([0, 1], &[])),
        (
            "a picture past the desktop's",
            pictured([DRAG_PICTURE_MOST + 1, 1], &row),
        ),
        (
            "a colour past its alpha",
            pictured([1, 1], &[0x81, 0, 0, 0x80]),
        ),
    ] {
        assert_eq!(
            Event::decode(&bytes_of(&view)),
            Err(WireError::Malformed),
            "{what}"
        );
    }
}

#[test]
fn a_drag_s_pointer_is_given_over_whatever_of_the_session_s_it_is() {
    let given = |x, over| Command::Input {
        context: DESKTOP,
        event: InputEvent::Dragged {
            x,
            y: -7,
            over,
            buttons: SELECT,
        },
    };
    let bytes = |command: &Command<'_>| {
        let mut w = Writer::new();
        command.encode(&mut w);
        w.finish()
    };
    for over in [
        Under::Nothing,
        Under::Window(0x2015_1099),
        Under::BarIcon(3),
    ] {
        let command = given(COORD_MOST, over);
        assert_eq!(Command::decode(&bytes(&command)), Ok(command));
    }
    let past = given(COORD_MOST + 1, Under::Nothing);
    assert_eq!(Command::decode(&bytes(&past)), Err(WireError::Malformed));
}
