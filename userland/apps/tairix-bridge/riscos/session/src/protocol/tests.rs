//! The protocol: every message encoding to bytes that decode to it, and
//! every payload outside its bounds refused.

use alloc::vec;
use alloc::vec::Vec;

use tairix_riscos_machine::boundary::KINDS;

use super::*;

fn command_bytes(command: &Command<'_>) -> Vec<u8> {
    let mut w = Writer::new();
    command.encode(&mut w);
    w.finish()
}

fn event_bytes(event: &Event<'_>) -> Vec<u8> {
    let mut w = Writer::new();
    event.encode(&mut w);
    w.finish()
}

const SCREEN: Screen = Screen {
    width: 640,
    height: 480,
    x_eig: 1,
    y_eig: 1,
    border: 0x00_FF_00,
    blanked: false,
};

/// A start with no zone of its own.
fn begin() -> Begin<'static> {
    Begin {
        ram_pages: 0x4000,
        memo_pages: 16,
        slot_bytes: 0x8_0000,
        real_time: 0x58_0000_0000,
        zone: None,
        keyboard: 48,
        font: DesktopFont::SHIPPED,
        screen: DesktopScreen::REFERENCE,
        pressure: PressureBand::Mild,
        platform: Platform::Shared,
        cache_key: HashSeed::from_words(0x0123_4567_89AB_CDEF, 0xFEDC_BA98_7654_3210),
    }
}

fn begin_bytes(begin: Begin<'_>) -> Vec<u8> {
    command_bytes(&Command::Begin(begin))
}

#[test]
fn every_command_decodes_to_itself() {
    let reply = vec![7; RELAY_MOST];
    let line = vec![b'a'; LINE_MOST];
    let store = vec![3; 300];
    let sized = DesktopFont {
        family: FamilyKey::MONO,
        size: Some(16 * 12),
    };
    for command in [
        Command::Begin(begin()),
        Command::Begin(Begin {
            zone: Some(Zoned {
                store: &store,
                name: "Europe/London",
            }),
            font: sized,
            screen: largest_screen(),
            pressure: PressureBand::Critical,
            ram_pages: u32::try_from(MOST_PAGES).unwrap_or(u32::MAX),
            memo_pages: MEMO_MOST,
            ..begin()
        }),
        Command::Boot { serial: 7 },
        Command::Pause {
            context: 2,
            paused: true,
        },
        Command::Pause {
            context: 2,
            paused: false,
        },
        Command::Pressure(PressureBand::Severe),
        Command::Font(sized),
        Command::Font(DesktopFont::SHIPPED),
        Command::DesktopScreen(DesktopScreen::REFERENCE),
        Command::DesktopScreen(largest_screen()),
        Command::Speaker(None),
        Command::Speaker(Some(Speaker {
            rate: 48_000,
            target: 2_048,
            queued: 17,
            received: u64::MAX,
        })),
        Command::Speaker(Some(Speaker {
            rate: SPEAKER_RATE_MOST,
            target: SPEAKER_TARGET_MOST,
            queued: u32::MAX,
            received: 0,
        })),
        Command::Run,
        Command::Hold,
        Command::Released { bytes: 1 << 20 },
        Command::Answer {
            serial: 9,
            reply: &reply,
        },
        Command::Answer {
            serial: 9,
            reply: &[],
        },
        Command::Unanswered { serial: 2 },
        Command::Launch {
            serial: 5,
            line: &line,
            chosen: Choices::NONE,
            boots: true,
        },
        Command::Quit { context: 4 },
        Command::QuitTask { context: 5 },
    ] {
        let bytes = command_bytes(&command);
        assert_eq!(Command::decode(&bytes), Ok(command), "{command:?}");
    }
}

#[test]
fn every_input_and_window_command_decodes_to_itself() {
    for command in [
        Command::Input {
            context: 3,
            event: InputEvent::Key(0x8F),
        },
        Command::Input {
            context: 0,
            event: InputEvent::Transition {
                key: 0x2F,
                down: true,
            },
        },
        Command::Input {
            context: 1,
            event: InputEvent::Pointer {
                x: -1,
                y: 1024,
                buttons: 0b101,
            },
        },
        Command::Input {
            context: 1,
            event: InputEvent::Motion {
                dx: 4,
                dy: -4,
                buttons: 0,
            },
        },
        Command::Ask(Asked::Scroll {
            window: 9,
            x: 0,
            y: -2,
        }),
        Command::Ask(Asked::Scroll {
            window: 9,
            x: 1,
            y: 0,
        }),
    ] {
        let bytes = command_bytes(&command);
        assert_eq!(Command::decode(&bytes), Ok(command), "{command:?}");
    }
}

#[test]
fn a_scroll_is_a_line_or_a_page_either_way_and_nothing_more() {
    for (x, y) in [(3, 0), (0, -3), (i32::MIN, 0)] {
        let bytes = command_bytes(&Command::Ask(Asked::Scroll { window: 9, x, y }));
        assert_eq!(
            Command::decode(&bytes),
            Err(WireError::Malformed),
            "{x} {y}"
        );
    }
}

#[test]
fn a_launch_says_whether_it_runs_a_boot_and_nothing_else() {
    for boots in [false, true] {
        let launch = Command::Launch {
            serial: 6,
            line: b"Run HostFS::!Edit.$.!Edit.!Boot",
            chosen: Choices::NONE,
            boots,
        };
        assert_eq!(Command::decode(&command_bytes(&launch)), Ok(launch));
    }
    let mut bytes = command_bytes(&Command::Launch {
        serial: 5,
        line: b"Go",
        chosen: Choices::NONE,
        boots: false,
    });
    // After its tag and serial.
    bytes[5] = 2;
    assert_eq!(Command::decode(&bytes), Err(WireError::Malformed));
}

#[test]
fn the_desktop_s_input_decodes_to_itself() {
    let window = 0x2015_1099;
    for event in [
        InputEvent::Over {
            window,
            x: -3,
            y: 70,
            buttons: 0b100,
        },
        InputEvent::Typed { code: TYPED_MOST },
        InputEvent::Focus { window: u32::MAX },
        InputEvent::Left { window },
    ] {
        let input = Command::Input {
            context: DESKTOP,
            event,
        };
        assert_eq!(Command::decode(&command_bytes(&input)), Ok(input));
    }
}

#[test]
fn a_key_typed_into_the_desktop_names_no_code_past_the_wimp_s() {
    let mut bytes = command_bytes(&Command::Input {
        context: DESKTOP,
        event: InputEvent::Typed { code: TYPED_MOST },
    });
    let code = bytes.len() - 4;
    bytes[code..].copy_from_slice(&(TYPED_MOST + 1).to_le_bytes());
    assert_eq!(Command::decode(&bytes), Err(WireError::Malformed));
}

#[test]
fn a_launch_carries_what_the_user_chose_and_names_nothing_outside_the_sets() {
    let profiles = [None, Some(Bits::Bit26), Some(Bits::Bit32)];
    for profile in profiles {
        for depth in Depth::ALL.map(Some).into_iter().chain([None]) {
            let launch = Command::Launch {
                serial: 6,
                line: b"Run HostFS::!Edit.$.!Edit.!Run",
                chosen: Choices { profile, depth },
                boots: false,
            };
            assert_eq!(Command::decode(&command_bytes(&launch)), Ok(launch));
        }
    }
    let launch = command_bytes(&Command::Launch {
        serial: 5,
        line: b"Go",
        chosen: Choices::NONE,
        boots: false,
    });
    let line = launch.len() - b"Go".len() - BYTES_PREFIX;
    for (at, first_unknown, choice) in [(line - 2, 3, "profile"), (line - 1, 4, "depth")] {
        for unknown in [first_unknown, 26, 32, 0xFF] {
            let mut bytes = launch.clone();
            bytes[at] = unknown;
            assert_eq!(
                Command::decode(&bytes),
                Err(WireError::Malformed),
                "{choice} {unknown}"
            );
        }
    }
}

#[test]
fn every_event_decodes_to_itself() {
    let request = vec![1; RELAY_MOST];
    let text = vec![b'e'; tairix_riscos_kernel::error::TEXT];
    for event in [
        Event::Credit {
            context: 2,
            applied: u32::MAX,
        },
        Event::Launched {
            serial: 1,
            context: 6,
        },
        Event::Refused {
            serial: 1,
            error: Some(Error {
                number: 0x1E6,
                text: b"Unknown command",
            }),
        },
        Event::Refused {
            serial: 1,
            error: None,
        },
        Event::Relay {
            serial: 3,
            context: 0,
            parked: false,
            side: Side::Files,
            request: &request,
        },
        Event::Relay {
            serial: 4,
            context: 2,
            parked: true,
            side: Side::Fonts,
            request: b"glyph",
        },
        Event::Relay {
            serial: 5,
            context: 2,
            parked: true,
            side: Side::Desktop,
            request: b"box",
        },
        Event::Ended {
            context: 1,
            ending: Ending::Exit { code: 7 },
        },
        Event::Ended {
            context: 1,
            ending: Ending::Error(Error {
                number: 0x11,
                text: &text,
            }),
        },
        Event::Ended {
            context: 1,
            ending: Ending::Fault,
        },
        Event::Ended {
            context: 1,
            ending: Ending::Reset { hard: true },
        },
        Event::Ended {
            context: 1,
            ending: Ending::Unmodelled(Unmodelled::System {
                register: [0, 1, 0, 2],
                write: true,
            }),
        },
        Event::Ended {
            context: 1,
            ending: Ending::Quit,
        },
        Event::Own {
            context: 1,
            slot: 0x8_0000,
            screen: 0x5_0000,
        },
        Event::Shared(Shared {
            system_heap: 1,
            rma: 2,
            sprites: 3,
            font_cache: 4,
            ram_disc: 5,
            made: 6,
            free: u32::MAX,
        }),
    ] {
        let bytes = event_bytes(&event);
        assert_eq!(Event::decode(&bytes), Ok(event), "{event:?}");
    }
}

#[test]
fn every_boot_and_sound_event_decodes_to_itself() {
    let line = vec![0x7F; LINE_MOST];
    let sound: Vec<u8> = (0..SOUND_MOST).map(|n| n.to_le_bytes()[0]).collect();
    for event in [
        Event::BootFailed {
            context: 1,
            line: &line,
            error: Error {
                number: 0xD6,
                text: b"Not found",
            },
        },
        Event::BootOmitted {
            context: 1,
            count: 3,
        },
        Event::Sound { frames: &sound },
        Event::Sound {
            frames: &sound[..SOUND_FRAME],
        },
        Event::Silent,
    ] {
        let bytes = event_bytes(&event);
        assert_eq!(Event::decode(&bytes), Ok(event), "{event:?}");
    }
}

#[test]
fn every_screen_s_event_decodes_to_itself() {
    let pixels = [0, 1, 2, 3, 0, 1];
    for event in [
        Event::Screen {
            context: 0,
            screen: SCREEN,
        },
        Event::Damage {
            context: 0,
            first: 10,
            lines: 470,
            offset: 0x40,
        },
        Event::Cursor {
            context: 1,
            cursor: Some(CURSOR),
        },
        Event::Cursor {
            context: 1,
            cursor: None,
        },
        Event::Pointer {
            context: 1,
            shape: Some(shape(&pixels)),
        },
        Event::Pointer {
            context: 1,
            shape: None,
        },
        Event::PointerAt {
            context: 1,
            x: -5,
            y: i32::MAX,
        },
        Event::PointerSet { context: 1 },
        Event::Hourglass {
            context: 1,
            shown: true,
        },
        Event::Hourglass {
            context: u32::MAX,
            shown: false,
        },
    ] {
        let bytes = event_bytes(&event);
        assert_eq!(Event::decode(&bytes), Ok(event), "{event:?}");
    }
}

#[test]
fn a_window_shown_decodes_to_itself_bordered_or_not_and_its_size_is_bounded() {
    let shown = WindowShown {
        visible: [100, -200, 740, 280],
        scroll: [0, -64],
        extent: [0, -1000, 1280, 0],
        least: [164, 118],
        furniture: (1 << 5) | (1 << 8) | (0x7F << 24),
        bordered: false,
        title: b"Pane",
        pixels: [320, 240],
        in_front: u32::MAX,
        caret: Some(Caret {
            at: [120, -40, 40],
            ink: 0x00_FF_00,
        }),
        answered: 3,
        nested: Nested::default(),
    };
    let rings = [[100, 400, 140, 440], [100, 200, 108, 400]];
    let views = [tairix_riscos_kernel::desktop::NestedView {
        handle: 0x55,
        in_front: 0x56,
        outline: [100, 200, 400, 440],
        visible: [108, 208, 360, 400],
        scroll: [0, -16],
        extent: [0, -800, 600, 0],
        furniture: 0x7F << 24,
        focused: true,
        title: b"Child",
        ring: &rings,
    }];
    let encoded = Nested::encode(&views).expect("memory");
    let nested = Nested::of(&encoded).expect("its own encoding decodes");
    let child = nested.iter().next().expect("one window");
    assert_eq!(
        (
            child.handle,
            child.in_front,
            child.title,
            child.ring(),
            child.focused
        ),
        (0x55, 0x56, b"Child".as_slice(), rings.as_slice(), true)
    );
    for shown in [
        shown,
        WindowShown {
            bordered: true,
            caret: None,
            nested,
            ..shown
        },
    ] {
        let event = Event::Window {
            context: 4,
            window: 0x1234,
            shown,
        };
        let bytes = event_bytes(&event);
        assert_eq!(Event::decode(&bytes), Ok(event), "{event:?}");
    }
    let empty = Event::Window {
        context: 4,
        window: 1,
        shown: WindowShown {
            pixels: [0, 240],
            ..shown
        },
    };
    assert_eq!(
        Event::decode(&event_bytes(&empty)),
        Err(WireError::Malformed)
    );
}

#[test]
fn geometry_past_the_desktop_s_bound_or_the_wrong_way_round_is_neither_taken_nor_sent() {
    use tairix_riscos_kernel::desktop::COORD_MOST;
    let shown = WindowShown {
        visible: [0, 0, 640, 480],
        scroll: [0, 0],
        extent: [-COORD_MOST, -COORD_MOST, COORD_MOST, COORD_MOST],
        least: [164, 118],
        furniture: 0,
        bordered: true,
        title: b"",
        pixels: [320, 240],
        in_front: u32::MAX,
        caret: Some(Caret {
            at: [COORD_MOST, -COORD_MOST, 40],
            ink: 0,
        }),
        answered: 0,
        nested: Nested::default(),
    };
    let decodes = |shown: WindowShown<'_>| {
        Event::decode(&event_bytes(&Event::Window {
            context: 1,
            window: 2,
            shown,
        }))
        .is_ok()
    };
    assert!(shown.is_carried() && decodes(shown), "at the bound");
    for wrong in [
        WindowShown {
            visible: [640, 0, 0, 480],
            ..shown
        },
        WindowShown {
            visible: [0, 0, 640, COORD_MOST + 1],
            ..shown
        },
        WindowShown {
            scroll: [i32::MIN, 0],
            ..shown
        },
        WindowShown {
            extent: [0, 0, i32::MAX, 0],
            ..shown
        },
        WindowShown {
            least: [0, COORD_MOST + 1],
            ..shown
        },
        WindowShown {
            caret: Some(Caret {
                at: [0, -COORD_MOST - 1, 40],
                ink: 0,
            }),
            ..shown
        },
    ] {
        assert!(!wrong.is_carried(), "not sent: {wrong:?}");
        assert!(!decodes(wrong), "nor taken: {wrong:?}");
    }
    let view = |outline| tairix_riscos_kernel::desktop::NestedView {
        handle: 3,
        in_front: u32::MAX,
        outline,
        visible: [4, 4, 60, 60],
        scroll: [0, 0],
        extent: [0, -100, 100, 0],
        furniture: 0,
        focused: false,
        title: b"",
        ring: &[],
    };
    let carried = Nested::encode(&[view([0, 0, 64, 64]), view([64, 0, 0, 64])]).expect("memory");
    assert_eq!(
        Nested::of(&carried).expect("decodes").iter().count(),
        1,
        "the window the wrong way round left out"
    );
    let over = |x| Command::Input {
        context: 1,
        event: InputEvent::Over {
            window: 2,
            x,
            y: 0,
            buttons: 0,
        },
    };
    let taken = |command: &Command<'_>| Command::decode(&command_bytes(command)).is_ok();
    assert!(taken(&over(COORD_MOST)));
    assert!(!taken(&over(i32::MIN)), "a pointer past the bound");
}

#[test]
fn nested_windows_past_their_bounds_or_with_bytes_to_spare_are_refused() {
    let ring = [[0, 0, 8, 8]; RING_MOST + 1];
    let view = |ring| tairix_riscos_kernel::desktop::NestedView {
        handle: 1,
        in_front: u32::MAX,
        outline: [0, 0, 8, 8],
        visible: [0, 0, 8, 8],
        scroll: [0, 0],
        extent: [0, 0, 8, 8],
        furniture: 0,
        focused: false,
        title: b"",
        ring,
    };
    let clipped = Nested::encode(&[view(&ring)]).expect("memory");
    let decoded = Nested::of(&clipped).expect("clipped to its bound");
    assert_eq!(
        decoded.iter().next().map(|child| child.ring().len()),
        Some(RING_MOST)
    );
    let many = vec![view(&ring[..1]); NESTED_MOST + 3];
    let encoded = Nested::encode(&many).expect("memory");
    assert_eq!(
        Nested::of(&encoded).expect("decodes").iter().count(),
        NESTED_MOST
    );
    let mut long = encoded.clone();
    long.push(0);
    assert_eq!(
        Nested::of(&long),
        Err(WireError::Malformed),
        "a byte to spare"
    );
    let mut over = encoded;
    over[0] = u8::try_from(NESTED_MOST + 1).expect("a byte");
    assert_eq!(
        Nested::of(&over),
        Err(WireError::Malformed),
        "past the count"
    );
    assert_eq!(
        Nested::of(&[0]),
        Err(WireError::Malformed),
        "a count of none"
    );
    assert_eq!(Nested::of(&[]).map(|nested| nested.iter().count()), Ok(0));
}

#[test]
fn a_started_context_and_a_task_decode_to_themselves_and_out_of_bounds_are_refused() {
    for event in [
        Event::Started {
            context: 7,
            line: b"Run Child",
        },
        Event::Task {
            context: 7,
            name: Some(b"SciCalc"),
        },
        Event::Task {
            context: 7,
            name: None,
        },
    ] {
        let bytes = event_bytes(&event);
        assert_eq!(Event::decode(&bytes), Ok(event), "{event:?}");
    }
    let long_line = vec![b'a'; LINE_MOST + 1];
    for event in [
        Event::Started {
            context: 2,
            line: &long_line,
        },
        Event::Started {
            context: 2,
            line: b"Run\rx",
        },
        Event::Task {
            context: 2,
            name: Some(b"Sci\tCalc"),
        },
        Event::Task {
            context: 2,
            name: Some(&[b'n'; TASK_NAME_MOST + 1]),
        },
    ] {
        let bytes = event_bytes(&event);
        assert!(Event::decode(&bytes).is_err(), "{event:?}");
    }
}

/// Guest text as the Wimp reads it ends only at a byte below a space, so
/// every other byte — RISC OS's delete among them, and its top half — is one
/// of its characters and decodes; a byte below a space never does.
#[test]
fn guest_text_of_any_byte_from_a_space_up_decodes_and_one_below_is_refused() {
    let every: Vec<u8> = (b' '..=0xFF).collect();
    let (name, title, label) = (
        &every[..TASK_NAME_MOST],
        &every[..],
        &every[..BAR_LABEL_MOST],
    );
    for event in [
        Event::Task {
            context: 2,
            name: Some(name),
        },
        Event::Titled { context: 2, title },
    ] {
        assert_eq!(Event::decode(&event_bytes(&event)), Ok(event), "{event:?}");
    }
    let delete = bar_icon_bytes(b"Disc\x7F4", [2, 1], &WHITE_THEN_CLEAR);
    assert!(Event::decode(&delete).is_ok(), "a label with delete");
    assert!(Event::decode(&bar_icon_bytes(label, [0, 0], &[])).is_ok());
    for below in [0, 0x1F] {
        let text = [b'a', below];
        let refused = [
            event_bytes(&Event::Task {
                context: 2,
                name: Some(&text),
            }),
            bar_icon_bytes(&text, [0, 0], &[]),
        ];
        for bytes in refused {
            assert_eq!(Event::decode(&bytes), Err(WireError::Malformed), "{below}");
        }
    }
}

#[test]
fn a_screen_out_of_sight_and_a_command_window_s_title_decode_to_themselves() {
    let longest = [b't'; COMMAND_TITLE_MOST];
    for event in [
        Event::Unshown { context: 7 },
        Event::Titled {
            context: 1,
            title: b"Catalogue",
        },
        Event::Titled {
            context: 1,
            title: b"",
        },
        Event::Titled {
            context: 1,
            title: &longest,
        },
    ] {
        let bytes = event_bytes(&event);
        assert_eq!(Event::decode(&bytes), Ok(event), "{event:?}");
    }
    let too_long = [b't'; COMMAND_TITLE_MOST + 1];
    for event in [
        Event::Titled {
            context: 2,
            title: b"Cat\nalogue",
        },
        Event::Titled {
            context: 2,
            title: &too_long,
        },
    ] {
        let bytes = event_bytes(&event);
        assert_eq!(
            Event::decode(&bytes),
            Err(WireError::Malformed),
            "{event:?}"
        );
    }
}

#[test]
fn a_speaker_out_of_bounds_is_refused() {
    let at = |rate, target| {
        command_bytes(&Command::Speaker(Some(Speaker {
            rate,
            target,
            queued: 0,
            received: 0,
        })))
    };
    for bytes in [
        at(0, 0),
        at(SPEAKER_RATE_MOST + 1, 0),
        at(48_000, SPEAKER_TARGET_MOST + 1),
    ] {
        assert_eq!(Command::decode(&bytes), Err(WireError::Malformed));
    }
    let mut flag = command_bytes(&Command::Speaker(None));
    *flag.last_mut().expect("its flag") = 2;
    assert_eq!(Command::decode(&flag), Err(WireError::Malformed));
}

#[test]
fn sound_of_no_whole_frame_or_past_its_bound_is_refused() {
    for frames in [&[][..], &[0; SOUND_FRAME + 1], &[0; 3]] {
        let bytes = event_bytes(&Event::Sound { frames });
        assert_eq!(
            Event::decode(&bytes),
            Err(WireError::Malformed),
            "{}",
            frames.len()
        );
    }
    let too_much = vec![0; SOUND_MOST + SOUND_FRAME];
    let bytes = event_bytes(&Event::Sound { frames: &too_much });
    assert!(Event::decode(&bytes).is_err());
}

const CURSOR: Cursor = Cursor {
    x: 8,
    y: 16,
    width: 8,
    top: 6,
    bottom: 7,
    flash: Flash::Slow,
};

/// A pointer shape three pixels across and two down over `pixels`.
fn shape(pixels: &[u8]) -> Shape<'_> {
    Shape {
        width: 3,
        height: 2,
        active: (1, 0),
        colours: [0xFF_FFFF, 0, 0x12_3456],
        pixels,
    }
}

#[test]
fn a_start_outside_its_bounds_is_refused() {
    let empty = begin_bytes(Begin {
        slot_bytes: 0,
        ..begin()
    });
    let part_page = begin_bytes(Begin {
        slot_bytes: 0x8_0000 + 1,
        ..begin()
    });
    let too_much = begin_bytes(Begin {
        ram_pages: u32::try_from(MOST_PAGES + 1).unwrap_or(u32::MAX),
        ..begin()
    });
    let no_memo = begin_bytes(Begin {
        memo_pages: 0,
        ..begin()
    });
    let many_memo = begin_bytes(Begin {
        memo_pages: MEMO_MOST + 1,
        ..begin()
    });
    let keyboard = begin_bytes(Begin {
        keyboard: 0x80,
        ..begin()
    });
    let store = [0; 4];
    let unnamed = begin_bytes(Begin {
        zone: Some(Zoned {
            store: &store,
            name: "Europe//London",
        }),
        ..begin()
    });
    let past_the_machine = begin_bytes(Begin {
        platform: Platform::Machine(Machine::Archimedes),
        ram_pages: Machine::Archimedes.ram_pages() + 1,
        ..begin()
    });
    for bytes in [
        empty,
        part_page,
        too_much,
        no_memo,
        many_memo,
        keyboard,
        unnamed,
        past_the_machine,
    ] {
        assert_eq!(Command::decode(&bytes), Err(WireError::Malformed));
    }
    let mut platform = begin_bytes(begin());
    let at = platform.len() - 1 - HashSeed::LEN;
    platform[at] = 3;
    assert_eq!(Command::decode(&platform), Err(WireError::Malformed));
    let mut band = begin_bytes(begin());
    let at = band.len() - 2 - HashSeed::LEN;
    band[at] = 5;
    assert_eq!(Command::decode(&band), Err(WireError::Malformed));
    let mut family = begin_bytes(begin());
    let at = family.len() - 2 - screen_bytes() - 2 - FONT_FAMILY_KEY_LEN - HashSeed::LEN;
    family[at] = b'!';
    assert_eq!(Command::decode(&family), Err(WireError::Malformed));
    for screen in screens_out_of_bounds() {
        let bytes = begin_bytes(Begin { screen, ..begin() });
        assert_eq!(Command::decode(&bytes), Err(WireError::Malformed));
    }
}

/// A desktop screen at every bound the protocol carries.
fn largest_screen() -> DesktopScreen {
    DesktopScreen {
        width: SCREEN_MOST,
        height: SCREEN_MOST,
        bar: SCREEN_MOST - 1,
        eig: DesktopScreen::EIG_MOST,
        furniture: Furniture {
            title: Furniture::MOST,
            vertical_bar: Furniture::MOST,
            horizontal_bar: Furniture::MOST,
            border: 0,
        },
    }
}

/// Desktop screens each one past a bound.
fn screens_out_of_bounds() -> [DesktopScreen; 8] {
    let reference = DesktopScreen::REFERENCE;
    let furniture = |change: fn(&mut Furniture)| {
        let mut furniture = reference.furniture;
        change(&mut furniture);
        DesktopScreen {
            furniture,
            ..reference
        }
    };
    [
        DesktopScreen {
            width: 0,
            ..reference
        },
        DesktopScreen {
            height: SCREEN_MOST + 1,
            ..reference
        },
        DesktopScreen {
            bar: reference.height,
            ..reference
        },
        DesktopScreen {
            eig: DesktopScreen::EIG_MOST + 1,
            ..reference
        },
        furniture(|f| f.title = Furniture::MOST + 1),
        furniture(|f| f.vertical_bar = Furniture::MOST + 1),
        furniture(|f| f.horizontal_bar = Furniture::MOST + 1),
        furniture(|f| f.border = Furniture::MOST + 1),
    ]
}

/// The bytes a desktop screen takes on the wire.
fn screen_bytes() -> usize {
    command_bytes(&Command::DesktopScreen(DesktopScreen::REFERENCE)).len() - 1
}

#[test]
fn a_desktop_screen_outside_its_bounds_is_refused() {
    for screen in screens_out_of_bounds() {
        let bytes = command_bytes(&Command::DesktopScreen(screen));
        assert_eq!(
            Command::decode(&bytes),
            Err(WireError::Malformed),
            "{screen:?}"
        );
    }
}

#[test]
fn a_stop_at_the_boundary_names_a_register_of_its_kind_and_a_known_reason() {
    let refusal = Refusal {
        register: Register::checked(Kind::Palette, 15).unwrap(),
        address: 0x0340_0000,
        write: true,
        why: Why::RasterEffect,
    };
    let ended = |refusal| Event::Ended {
        context: 1,
        ending: Ending::Boundary {
            refusal,
            bits26: false,
        },
    };
    for event in [
        Event::Ended {
            context: 1,
            ending: Ending::Unmodelled(Unmodelled::Access {
                address: 0x0380_0000,
                write: false,
            }),
        },
        Event::Ended {
            context: 1,
            ending: Ending::Boundary {
                refusal: Refusal {
                    register: Register::checked(Kind::TimerGo, 3).unwrap(),
                    address: 0x0320_0078,
                    write: true,
                    why: Why::NotMachineMode,
                },
                bits26: true,
            },
        },
    ] {
        assert_eq!(Event::decode(&event_bytes(&event)), Ok(event), "{event:?}");
    }
    for why in [
        Why::NotModelled,
        Why::RasterEffect,
        Why::NotMachineMode,
        Why::DesktopPlaced,
    ] {
        let event = ended(Refusal { why, ..refusal });
        assert_eq!(Event::decode(&event_bytes(&event)), Ok(event), "{why:?}");
    }
    let bytes = event_bytes(&ended(refusal));
    // The ending's tag, kind, number, address, write and why, then bits26.
    let number = bytes.len() - 1 - 1 - 1 - 4 - 1;
    let mut past_its_kind = bytes.clone();
    past_its_kind[number] = 16;
    let mut no_kind = bytes.clone();
    no_kind[number - 1] = u8::try_from(KINDS.len()).unwrap();
    let mut no_reason = bytes;
    let why = no_reason.len() - 2;
    no_reason[why] = 4;
    for bytes in [past_its_kind, no_kind, no_reason] {
        assert_eq!(Event::decode(&bytes), Err(WireError::Malformed));
    }
}

#[test]
fn a_start_carries_its_platform_and_a_machine_s_its_ram() {
    let start = Begin {
        platform: Platform::Machine(Machine::Archimedes),
        ram_pages: Machine::Archimedes.ram_pages(),
        ..begin()
    };
    let bytes = begin_bytes(start);
    assert_eq!(Command::decode(&bytes), Ok(Command::Begin(start)));
    let wide = Begin {
        platform: Platform::Bits32,
        ..begin()
    };
    assert_eq!(
        Command::decode(&begin_bytes(wide)),
        Ok(Command::Begin(wide))
    );
}

/// The front end's draw keys the session's caches, so a start carries its
/// key's two words last, and one cut short anywhere in them is refused.
#[test]
fn a_start_carries_its_cache_key_and_one_cut_short_in_it_is_refused() {
    let start = begin();
    let bytes = begin_bytes(start);
    let (k0, k1) = start.cache_key.words();
    let mut words = k0.to_le_bytes().to_vec();
    words.extend_from_slice(&k1.to_le_bytes());
    assert!(bytes.ends_with(&words), "its two words, in order, last");
    assert_eq!(Command::decode(&bytes), Ok(Command::Begin(start)));
    for cut in bytes.len() - HashSeed::LEN..bytes.len() {
        assert_eq!(
            Command::decode(&bytes[..cut]),
            Err(WireError::Truncated),
            "cut at {cut}"
        );
    }
}

#[test]
fn what_is_drawn_over_a_screen_outside_its_bounds_is_refused() {
    let pixels = [0, 1, 2, 3, 0, 1];
    let bright = [0, 1, 4, 3, 0, 1];
    let short = [0, 1, 2];
    let wide = vec![0; (POINTER_WIDTH_MOST + 1) as usize];
    for event in [
        Event::Cursor {
            context: 1,
            cursor: Some(Cursor { width: 0, ..CURSOR }),
        },
        Event::Cursor {
            context: 1,
            cursor: Some(Cursor {
                top: 8,
                bottom: 7,
                ..CURSOR
            }),
        },
        Event::Cursor {
            context: 1,
            cursor: Some(Cursor {
                x: SCREEN_MOST,
                ..CURSOR
            }),
        },
        Event::Pointer {
            context: 1,
            shape: Some(shape(&bright)),
        },
        Event::Pointer {
            context: 1,
            shape: Some(shape(&short)),
        },
        Event::Pointer {
            context: 1,
            shape: Some(Shape {
                width: POINTER_WIDTH_MOST + 1,
                height: 1,
                pixels: &wide,
                ..shape(&pixels)
            }),
        },
        Event::Pointer {
            context: 1,
            shape: Some(Shape {
                height: 0,
                pixels: &[],
                ..shape(&pixels)
            }),
        },
        Event::Pointer {
            context: 1,
            shape: Some(Shape {
                colours: [0x100_0000, 0, 0],
                ..shape(&pixels)
            }),
        },
    ] {
        assert!(Event::decode(&event_bytes(&event)).is_err(), "{event:?}");
    }
}

#[test]
fn a_payload_with_bytes_left_over_or_cut_short_is_refused() {
    let mut bytes = command_bytes(&Command::Quit { context: 1 });
    bytes.push(0);
    assert_eq!(Command::decode(&bytes), Err(WireError::Malformed));
    let bytes = event_bytes(&Event::Credit {
        context: 1,
        applied: 2,
    });
    for cut in 0..bytes.len() {
        assert!(Event::decode(&bytes[..cut]).is_err(), "cut at {cut}");
    }
    assert!(Command::decode(&[]).is_err());
    assert_eq!(Command::decode(&[0]), Err(WireError::Malformed));
    assert_eq!(Event::decode(&[0xFF]), Err(WireError::Malformed));
}

#[test]
fn a_line_is_carried_to_its_first_control_character_and_its_bound() {
    assert_eq!(carried(b"Run Child"), b"Run Child");
    assert_eq!(carried(b"Run\rChild"), b"Run");
    assert_eq!(carried(b"Run\x7FChild"), b"Run");
    assert_eq!(carried(b""), b"");
    let long = vec![b'a'; LINE_MOST + 9];
    assert_eq!(carried(&long), &long[..LINE_MOST]);
    assert!(carries(carried(b"Run\tChild")));
}

#[test]
fn fields_outside_their_bounds_are_refused() {
    let long_reply = vec![0; RELAY_MOST + 1];
    let long_line = vec![b'a'; LINE_MOST + 1];
    for command in [
        Command::Answer {
            serial: 1,
            reply: &long_reply,
        },
        Command::Launch {
            serial: 1,
            line: &long_line,
            chosen: Choices::NONE,
            boots: false,
        },
        Command::Launch {
            serial: 1,
            line: b"Run\rx",
            chosen: Choices::NONE,
            boots: false,
        },
        Command::Input {
            context: 1,
            event: InputEvent::Pointer {
                x: 0,
                y: 0,
                buttons: 8,
            },
        },
    ] {
        assert!(
            Command::decode(&command_bytes(&command)).is_err(),
            "{command:?}"
        );
    }
    let long_text = vec![b'e'; tairix_riscos_kernel::error::TEXT + 1];
    for event in [
        Event::Screen {
            context: 0,
            screen: Screen { width: 0, ..SCREEN },
        },
        Event::Screen {
            context: 0,
            screen: Screen {
                height: SCREEN_MOST + 1,
                ..SCREEN
            },
        },
        Event::Screen {
            context: 0,
            screen: Screen { x_eig: 4, ..SCREEN },
        },
        Event::Screen {
            context: 0,
            screen: Screen {
                border: 0x100_0000,
                ..SCREEN
            },
        },
        Event::Damage {
            context: 0,
            first: 0,
            lines: 0,
            offset: 0,
        },
        Event::Damage {
            context: 0,
            first: SCREEN_MOST,
            lines: 1,
            offset: 0,
        },
        Event::Ended {
            context: 0,
            ending: Ending::Error(Error {
                number: 1,
                text: &long_text,
            }),
        },
        Event::Ended {
            context: 0,
            ending: Ending::Error(Error {
                number: 1,
                text: b"a\0b",
            }),
        },
        Event::Refused {
            serial: 1,
            error: Some(Error {
                number: 1,
                text: &long_text,
            }),
        },
    ] {
        assert!(Event::decode(&event_bytes(&event)).is_err(), "{event:?}");
    }
}

#[test]
fn the_largest_start_is_the_largest_payload_and_a_relay_fits_it() {
    let store = vec![b'z'; ZONE_STORE_MOST];
    let name = "A".repeat(ZONE_NAME_MAX);
    let start = Command::Begin(Begin {
        zone: Some(Zoned {
            store: &store,
            name: &name,
        }),
        ..begin()
    });
    assert_eq!(command_bytes(&start).len(), PAYLOAD_MOST);
    let most = vec![b'x'; RELAY_MOST];
    let relay = Event::Relay {
        serial: u32::MAX,
        context: u32::MAX,
        parked: true,
        side: Side::Fonts,
        request: &most,
    };
    assert!(event_bytes(&relay).len() <= PAYLOAD_MOST);
    let answer = Command::Answer {
        serial: u32::MAX,
        reply: &most,
    };
    assert!(command_bytes(&answer).len() <= PAYLOAD_MOST);
    let line = vec![b'x'; LINE_MOST];
    let launch = Command::Launch {
        serial: u32::MAX,
        line: &line,
        chosen: Choices {
            profile: Some(Bits::Bit32),
            depth: Some(Depth::Bits8),
        },
        boots: false,
    };
    assert!(command_bytes(&launch).len() <= PAYLOAD_MOST);
}

#[test]
fn a_line_with_a_control_character_or_too_long_is_not_carried() {
    assert!(carries(b"Run HostFS::Disc.$.!Edit"));
    assert!(carries(&[b'x'; LINE_MOST]));
    assert!(!carries(&[b'x'; LINE_MOST + 1]));
    for control in [0, b'\r', b'\n', 0x1F, 0x7F] {
        assert!(!carries(&[b'a', control, b'b']), "{control:#X}");
    }
}

#[test]
fn a_flag_is_nought_or_one_and_nothing_else() {
    let mut bytes = event_bytes(&Event::Ended {
        context: 0,
        ending: Ending::Reset { hard: false },
    });
    *bytes.last_mut().expect("its flag") = 2;
    assert_eq!(Event::decode(&bytes), Err(WireError::Malformed));
}

#[test]
fn an_ending_is_the_program_s() {
    assert_eq!(
        Ending::of(Ended::Exit { code: 3 }, b""),
        Ending::Exit { code: 3 }
    );
    assert_eq!(
        Ending::of(
            Ended::Error {
                number: 0x11,
                block: 0x8000
            },
            b"Escape"
        ),
        Ending::Error(Error {
            number: 0x11,
            text: b"Escape"
        })
    );
    assert_eq!(
        Ending::of(
            Ended::Reset {
                hard: false,
                reverse_boot: true
            },
            b""
        ),
        Ending::Reset { hard: false }
    );
    assert_eq!(Ending::of(Ended::Fault, b""), Ending::Fault);
}

/// Icon-bar icon 3's event: 2 by 1, opaque white then clear.
fn bar_icon_bytes(label: &[u8], size: [u32; 2], pixels: &[u8]) -> Vec<u8> {
    event_bytes(&Event::BarIcon {
        context: 1,
        icon: 3,
        shown: BarIconShown {
            label,
            size,
            pixels,
        },
    })
}

const WHITE_THEN_CLEAR: [u8; 8] = [0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0, 0];

#[test]
fn the_bar_s_events_and_its_click_decode_to_themselves() {
    let shown = Event::BarIcon {
        context: 2,
        icon: 5,
        shown: BarIconShown {
            label: b"HardDisc4",
            size: [2, 1],
            pixels: &WHITE_THEN_CLEAR,
        },
    };
    let encoded = BarOrder::encode(&[5, 0, 9]).expect("room");
    let order = Event::BarOrder(BarOrder::encoded(&encoded));
    for event in [
        shown,
        Event::BarIconGone { icon: 5 },
        order,
        Event::BarOrder(BarOrder::default()),
    ] {
        assert_eq!(Event::decode(&event_bytes(&event)), Ok(event));
    }
    let order_bytes = event_bytes(&order);
    let Ok(Event::BarOrder(decoded)) = Event::decode(&order_bytes) else {
        panic!("an order");
    };
    assert_eq!(decoded.icons().collect::<Vec<_>>(), [5, 0, 9]);
    for button in [buttons::SELECT, buttons::MENU, buttons::ADJUST] {
        let click = Command::Input {
            context: DESKTOP,
            event: InputEvent::BarClick { icon: 7, button },
        };
        assert_eq!(Command::decode(&command_bytes(&click)), Ok(click));
    }
}

#[test]
fn a_bar_click_of_no_button_or_several_is_refused() {
    for button in [0, buttons::SELECT | buttons::MENU, 8] {
        let mut bytes = command_bytes(&Command::Input {
            context: DESKTOP,
            event: InputEvent::BarClick { icon: 7, button: 1 },
        });
        let at = bytes.len() - 4;
        bytes[at..].copy_from_slice(&u32::to_le_bytes(button));
        assert_eq!(
            Command::decode(&bytes),
            Err(WireError::Malformed),
            "{button}"
        );
    }
}

#[test]
fn an_icon_s_picture_past_its_bound_or_not_premultiplied_is_refused() {
    assert!(
        Event::decode(&bar_icon_bytes(b"", [0, 0], &[])).is_ok(),
        "no picture"
    );
    let most = BAR_PICTURE_MOST;
    let row = vec![0; (most * 4) as usize];
    assert!(Event::decode(&bar_icon_bytes(b"", [most, 1], &row)).is_ok());
    let past = vec![0; ((most + 1) * 4) as usize];
    for (size, pixels) in [
        ([most + 1, 1], &past[..]),
        ([0, 1], &[][..]),
        ([1, 0], &[][..]),
    ] {
        assert_eq!(
            Event::decode(&bar_icon_bytes(b"", size, pixels)),
            Err(WireError::Malformed),
            "{size:?}"
        );
    }
    let mut coloured_past_alpha = WHITE_THEN_CLEAR;
    coloured_past_alpha[4] = 1;
    assert_eq!(
        Event::decode(&bar_icon_bytes(b"", [2, 1], &coloured_past_alpha)),
        Err(WireError::Malformed)
    );
    assert_eq!(
        Event::decode(&bar_icon_bytes(b"Hard\rDisc", [2, 1], &WHITE_THEN_CLEAR)),
        Err(WireError::Malformed),
        "a control character in its label"
    );
    let long = vec![b'a'; BAR_LABEL_MOST + 1];
    assert_eq!(
        Event::decode(&bar_icon_bytes(&long, [2, 1], &WHITE_THEN_CLEAR)),
        Err(WireError::Malformed)
    );
    let mut short = bar_icon_bytes(b"", [2, 1], &WHITE_THEN_CLEAR);
    short.pop();
    assert!(Event::decode(&short).is_err(), "a pixel short");
}

#[test]
fn a_bar_s_order_of_more_icons_than_it_holds_is_refused() {
    let most: Vec<u32> = (0..u32::try_from(BAR_ICONS_MOST).expect("small")).collect();
    let encoded = BarOrder::encode(&most).expect("room");
    let bytes = event_bytes(&Event::BarOrder(BarOrder::encoded(&encoded)));
    assert!(Event::decode(&bytes).is_ok());
    assert!(BarOrder::encode(&[0; BAR_ICONS_MOST + 1]).is_none());
    let mut past = bytes.clone();
    past[1..5].copy_from_slice(&u32::to_le_bytes(
        u32::try_from(BAR_ICONS_MOST + 1).expect("small"),
    ));
    past.extend_from_slice(&[0; 4]);
    assert_eq!(Event::decode(&past), Err(WireError::Malformed));
}
