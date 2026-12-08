//! The icon bar as the desktop shows it: each icon drawn at its task's poll
//! into a picture whose coverage is its sprite's mask, its text its label,
//! listed left to right along the bar; and a click on its slot given its
//! task as `Mouse_Click` on window -2 as the icon's button type reports it.

mod common;

use common::{
    bar_click as click, bar_icon, bar_session, bar_session_of, drained_with, swi, BLOCK,
    NULLS_MASKED,
};
use tairix_fscopy::fixture::Tree;
use tairix_riscos_filing::session::{command, Session};
use tairix_riscos_kernel::input::buttons::{ADJUST, MENU, SELECT};
use tairix_riscos_kernel::swi::wimp;

const RIGHT: u32 = u32::MAX;
const LEFT: u32 = u32::MAX - 1;
const MOUSE_CLICK: u32 = 6;
/// Where a test keeps an icon's indirected text.
const TEXT: u32 = 0xA800;
const OPAQUE_BLACK: u32 = 0xFF00_0000;
const OPAQUE_WHITE: u32 = 0xFFFF_FFFF;
const CLEAR: u32 = 0;

/// An icon's twelve bytes of data holding `text`.
fn inline(text: &[u8]) -> [u32; 3] {
    let mut bytes = [0; 12];
    bytes[..text.len()].copy_from_slice(text);
    core::array::from_fn(|n| {
        u32::from_le_bytes([
            bytes[4 * n],
            bytes[4 * n + 1],
            bytes[4 * n + 2],
            bytes[4 * n + 3],
        ])
    })
}

/// An icon as the desktop is shown it: its number, label, size and pixels.
type ShownIcon = (u32, Vec<u8>, [u32; 2], Vec<u32>);

/// What the desktop is shown of the bar, left to right.
fn shown(s: &mut Session) -> Vec<ShownIcon> {
    let mut os = s.kernel.os();
    let desktop = os.wimp_desktop().expect("the Wimp's desktop");
    let mut each = Vec::new();
    (desktop.bar)(&mut os, &mut |view| {
        each.push((
            view.icon,
            view.label.to_vec(),
            view.size,
            view.pixels.to_vec(),
        ));
    });
    each
}

fn generation(s: &mut Session) -> u64 {
    let mut os = s.kernel.os();
    let desktop = os.wimp_desktop().expect("the Wimp's desktop");
    (desktop.bar_generation)(&mut os)
}

/// The `Mouse_Click`s polls give before they would wait.
fn clicks(s: &mut Session) -> Vec<[u32; 5]> {
    drained_with(s, NULLS_MASKED)
        .into_iter()
        .filter(|(reason, _)| *reason == MOUSE_CLICK)
        .map(|(_, words)| words[..5].try_into().expect("five words"))
        .collect()
}

/// A sprite file of one 4 by 2 mode 28 sprite named `probe`, its pixels
/// colours 0 and 255, black and white, a mask hiding three of them.
fn probe_sprite() -> Vec<u8> {
    let mut file = Vec::new();
    for word in [1u32, 16, 16 + 60, 60] {
        file.extend_from_slice(&word.to_le_bytes());
    }
    file.extend_from_slice(b"probe\0\0\0\0\0\0\0");
    for word in [0u32, 1, 0, 31, 44, 52, 28] {
        file.extend_from_slice(&word.to_le_bytes());
    }
    file.extend_from_slice(&[0, 255, 0, 255, 255, 255, 0, 0]);
    file.extend_from_slice(&[255, 255, 0, 0, 255, 255, 255, 0]);
    file
}

#[test]
fn an_icon_s_picture_is_its_sprite_its_mask_clear() {
    let tree = Tree::new()
        .dir("/disc")
        .file("/disc/Probe,ff9", &probe_sprite());
    let mut s = bar_session_of(Some(&tree));
    command(&mut s.kernel.os(), "IconSprites HostFS:$.Probe").expect("merged");
    let icon = bar_icon(&mut s, RIGHT, 0x3002, inline(b"probe"), (8, 4));
    assert!(shown(&mut s).is_empty(), "drawn only at its task's poll");
    let before = generation(&mut s);
    drained_with(&mut s, NULLS_MASKED);
    assert_ne!(generation(&mut s), before);
    assert_eq!(
        shown(&mut s),
        [(
            icon,
            Vec::new(),
            [4, 2],
            vec![
                OPAQUE_BLACK,
                OPAQUE_WHITE,
                CLEAR,
                CLEAR,
                OPAQUE_WHITE,
                OPAQUE_WHITE,
                OPAQUE_BLACK,
                CLEAR
            ]
        )],
        "the top row first, each pixel premultiplied"
    );
}

#[test]
fn a_text_icon_s_label_is_its_text_and_the_bar_is_listed_left_to_right() {
    let mut s = bar_session();
    s.kernel
        .os()
        .write_terminated(TEXT, b"HardDisc4", 13, 16)
        .expect("its text");
    let right = bar_icon(&mut s, RIGHT, 0x0700_3101, [TEXT, u32::MAX, 16], (100, 40));
    let left = bar_icon(&mut s, LEFT, 0x0700_3001, inline(b"Apps"), (100, 40));
    drained_with(&mut s, NULLS_MASKED);
    let listed: Vec<(u32, Vec<u8>)> = shown(&mut s)
        .into_iter()
        .map(|(icon, label, ..)| (icon, label))
        .collect();
    assert_eq!(
        listed,
        [(left, b"Apps".to_vec()), (right, b"HardDisc4".to_vec())]
    );
    s.kernel
        .os()
        .write_words(BLOCK, &[RIGHT, right])
        .expect("the block");
    swi(&mut s, wimp::DELETE_ICON, &[0, BLOCK]).expect("deleted");
    assert_eq!(shown(&mut s).len(), 1, "gone at once");
}

#[test]
fn a_click_on_a_slot_is_reported_as_its_icon_s_button_type_asks() {
    let mut s = bar_session();
    let click_type = bar_icon(&mut s, RIGHT, 0x3002, [0; 3], (68, 68));
    let release = bar_icon(&mut s, RIGHT, 0x4002, [0; 3], (68, 68));
    let double = bar_icon(&mut s, RIGHT, 0x5002, [0; 3], (68, 68));
    let shaded = bar_icon(&mut s, RIGHT, 0x0040_3002, [0; 3], (68, 68));
    drained_with(&mut s, NULLS_MASKED);
    for button in [SELECT, ADJUST, MENU] {
        click(&mut s, click_type, button);
    }
    assert_eq!(
        clicks(&mut s),
        [
            [1228, 58, SELECT, LEFT, click_type],
            [1228, 58, ADJUST, LEFT, click_type],
            [1228, 58, MENU, LEFT, click_type],
        ],
        "on window -2 at the icon's middle on the screen"
    );
    click(&mut s, release, SELECT);
    click(&mut s, double, SELECT);
    click(&mut s, shaded, SELECT);
    click(&mut s, shaded, MENU);
    click(&mut s, 99, SELECT);
    click(&mut s, click_type, SELECT | MENU);
    let given: Vec<(u32, u32)> = clicks(&mut s).iter().map(|c| (c[4], c[2])).collect();
    assert_eq!(
        given,
        [(release, SELECT), (shaded, MENU)],
        "a release icon on its release; no single click for a double icon; Menu alone on a shaded one"
    );
}

#[test]
fn a_radio_icon_on_the_bar_is_chosen_by_its_click_and_drawn_again() {
    let mut s = bar_session();
    let radio = bar_icon(&mut s, RIGHT, 0xB002, [0; 3], (68, 68));
    drained_with(&mut s, NULLS_MASKED);
    let before = generation(&mut s);
    click(&mut s, radio, SELECT);
    s.kernel
        .os()
        .write_words(BLOCK, &[RIGHT, radio])
        .expect("the block");
    swi(&mut s, wimp::GET_ICON_STATE, &[0, BLOCK]).expect("read");
    let flags = s.kernel.os().read_word(BLOCK + 24).expect("its flags");
    assert_eq!(flags & 1 << 21, 1 << 21, "selected");
    assert_eq!(clicks(&mut s), [[1228, 58, SELECT, LEFT, radio]]);
    assert_ne!(generation(&mut s), before, "drawn again at its poll");
}

/// An icon whose text its task's memory no longer holds is not drawn again
/// at each of its task's polls: the abort reading it is taken once, and the
/// icon shows as nothing.
#[test]
fn an_icon_its_task_cannot_draw_aborts_one_poll_not_every_poll() {
    use tairix_riscos_kernel::swi::os::DYNAMIC_AREA;
    let mut s = bar_session();
    let made = swi(
        &mut s,
        DYNAMIC_AREA,
        &[0, u32::MAX, 4096, u32::MAX, 0, 4096, 0, 0, 0],
    )
    .expect("an area");
    let (area, base) = (made.r[1], made.r[3]);
    s.kernel
        .os()
        .write_terminated(base, b"HardDisc4", 13, 16)
        .expect("its text");
    let icon = bar_icon(&mut s, RIGHT, 0x0700_3101, [base, u32::MAX, 16], (100, 40));
    drained_with(&mut s, NULLS_MASKED);
    swi(&mut s, DYNAMIC_AREA, &[1, area]).expect("removed");
    s.kernel
        .os()
        .write_words(BLOCK, &[RIGHT, icon, 1 << 21, 0])
        .expect("the block");
    swi(&mut s, wimp::SET_ICON_STATE, &[0, BLOCK]).expect("drawn again");
    let poll = |s: &mut Session| {
        let mut regs = tairix_riscos_kernel::os::Regs::default();
        regs.r[..2].copy_from_slice(&[NULLS_MASKED, BLOCK]);
        s.kernel
            .os()
            .perform(tairix_riscos_kernel::swi::X | wimp::POLL, &mut regs)
    };
    assert!(
        matches!(
            poll(&mut s),
            Err(tairix_riscos_kernel::os::Fail::Unwind(
                tairix_riscos_kernel::os::Unwind::Transfer
            ))
        ),
        "the abort is taken"
    );
    assert!(
        !matches!(
            poll(&mut s),
            Err(tairix_riscos_kernel::os::Fail::Unwind(
                tairix_riscos_kernel::os::Unwind::Transfer
            ))
        ),
        "once"
    );
    assert_eq!(
        shown(&mut s)
            .iter()
            .find(|(shown, ..)| *shown == icon)
            .map(|(.., size, _)| *size),
        Some([0, 0]),
        "it shows as nothing"
    );
}
