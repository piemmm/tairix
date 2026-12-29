//! Deterministic fuzz harness for the session protocol: both decoders fed
//! the bytes of sound messages changed and cut, and noise, by a side that
//! cannot trust the other, the desktop's windows and asks among them; and
//! the damage ring, credited input and the front end's model driven by a
//! hostile peer beside an honest one that opens, draws on and closes
//! windows.
//!
//! The invariants:
//!
//! * nothing panics, and every refusal is a value;
//! * whatever decodes re-encodes to the very bytes it came from;
//! * a ring refuses every record where the worker could not have put it,
//!   and both sides of an honest exchange stay alike;
//! * the front end's model believes every event of an honest session, and
//!   a hostile event it refuses changes nothing;
//! * a credit never lets more than its window be outstanding.
//!
//! Inputs are drawn from a per-run-seeded `Prng`, a number the protocol
//! limits often at either limit, so that a limit written wrong shows in the
//! smoke sweep. That sweep runs on a plain `cargo test`, and `cargo xtask
//! fuzz` extends it to a wall-clock budget.

use tairix_abi::font_ipc::FamilyKey;
use tairix_fuzzseed::Prng;
use tairix_hash::HashSeed;
use tairix_reclaim::PressureBand;
use tairix_riscos_arm::bus::{Watch, Watched, Watching};
use tairix_riscos_arm::cpu::Unmodelled;
use tairix_riscos_arm::mmu::PAGE_SIZE;
use tairix_riscos_kernel::desktop::drag::{DragLook, DragView};
use tairix_riscos_kernel::desktop::menu::{
    MenuPlateView, MenuRowMarks, MenuRowView, MenuTree, MENU_DEPTH_MOST, MENU_ROWS_MOST,
    MENU_TEXT_MOST,
};
use tairix_riscos_kernel::desktop::{
    Asked, Caret, Depth, DesktopFont, DesktopScreen, Furniture, NestedView, Under, BAR_ICONS_MOST,
    BAR_PICTURE_MOST, COORD_MOST, OPEN_MOST,
};
use tairix_riscos_kernel::input::InputEvent;
use tairix_riscos_kernel::machine::Machine;
use tairix_riscos_kernel::memory::policy::MOST_PAGES;
use tairix_riscos_kernel::memory::{Bits, Shared};
use tairix_riscos_kernel::probe::session::{
    Breakpoint, Fpa, Go, Line, Look, Reason, Registers, Request, Seen, Traced, Vfp, MOST_AFTER,
    MOST_BEFORE, MOST_MEMORY, MOST_STACK, SWI_LIMIT,
};
use tairix_riscos_kernel::relay::Side;
use tairix_riscos_kernel::swi::X;
use tairix_riscos_kernel::Choices;
use tairix_riscos_machine::boundary::{Refusal, Register, Why, KINDS};
use tairix_riscos_session::credit::{Credit, Inbox, INPUT_WINDOW};
use tairix_riscos_session::front::Front;
use tairix_riscos_session::protocol::{
    carried, BarIconShown, BarOrder, Begin, Command, Cursor, Encoded, Ending, Error, Event, Flash,
    MenuAnswered, MenuPath, MenuShown, MenuText, Nested, Platform, Said, Screen, Shape, Speaker,
    WindowShown, Zoned, BOOT, BOOT_FAILURES_MOST, CONTEXTS_MOST, LINE_MOST, MEMO_MOST, SCREEN_MOST,
    SOUND_FRAME, SPEAKER_RATE_MOST, SPEAKER_TARGET_MOST, TYPED_MOST,
};
use tairix_riscos_session::ring::{Ring, RECORD_MOST, RING_BYTES};
use tairix_riscos_vdu::display::{
    EIG_MOST, POINTER_COLOURS, POINTER_HEIGHT_MOST, POINTER_WIDTH_MOST,
};
use tairix_sandbox::wire::Writer;

const SMOKE_RUNS: u64 = 2000;

/// A number of `0..=most`, either end of it often.
fn up_to(rng: &mut Prng, most: u32) -> u32 {
    u32::try_from(rng.edge_biased_at_most(most as usize)).expect("at most a word")
}

/// A number of `1..=most`, either end of it often.
fn from_one(rng: &mut Prng, most: u32) -> u32 {
    1 + up_to(rng, most - 1)
}

/// A colour word.
fn colour(rng: &mut Prng) -> u32 {
    up_to(rng, 0xFF_FFFF)
}

/// Rows of the tallest screen: the first, and how many.
fn rows(rng: &mut Prng) -> [u32; 2] {
    let lines = from_one(rng, SCREEN_MOST);
    [up_to(rng, SCREEN_MOST - lines), lines]
}

fn input(rng: &mut Prng) -> InputEvent {
    match rng.below(10) {
        9 => InputEvent::Dragged {
            x: coord(rng),
            y: coord(rng),
            over: match rng.below(3) {
                0 => Under::Nothing,
                1 => Under::Window(rng.next_u32()),
                _ => Under::BarIcon(rng.next_u32()),
            },
            buttons: rng.next_u32() & 7,
        },
        8 => InputEvent::BarClick {
            icon: rng.next_u32(),
            button: 1 << rng.below(3),
        },
        4 => InputEvent::Over {
            window: rng.next_u32(),
            x: coord(rng),
            y: coord(rng),
            buttons: rng.next_u32() & 7,
        },
        5 => InputEvent::Typed {
            code: up_to(rng, TYPED_MOST),
        },
        6 => InputEvent::Focus {
            window: rng.next_u32(),
        },
        7 => InputEvent::Left {
            window: rng.next_u32(),
        },
        0 => InputEvent::Key(rng.next_u8()),
        1 => InputEvent::Transition {
            key: rng.next_u32() % 0x300,
            down: rng.below(2) == 0,
        },
        2 => InputEvent::Pointer {
            x: rng.next_u32().cast_signed(),
            y: rng.next_u32().cast_signed(),
            buttons: rng.next_u32() & 7,
        },
        _ => InputEvent::Motion {
            dx: rng.next_u32().cast_signed(),
            dy: rng.next_u32().cast_signed(),
            buttons: rng.next_u32() & 7,
        },
    }
}

/// A coordinate within the desktop's bound.
fn coord(rng: &mut Prng) -> i32 {
    let from_least = up_to(rng, 2 * COORD_MOST.unsigned_abs());
    from_least.cast_signed() - COORD_MOST
}

/// Edges the protocol carries: within the desktop's bound, the right way
/// round.
fn edges(rng: &mut Prng) -> [i32; 4] {
    let ([x0, x1], [y0, y1]) = ([coord(rng), coord(rng)], [coord(rng), coord(rng)]);
    [x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)]
}

/// Text the protocol carries: at most `most` bytes, none below a space.
fn printable(rng: &mut Prng, most: usize) -> Vec<u8> {
    (0..rng.at_most(most))
        .map(|_| b' ' + rng.next_u8() % 224)
        .collect()
}

/// A menu tree the Wimp could show, encoded: a plate or more, each but the
/// last reached on the row its child hangs from, the last a dialogue box
/// `window` where one is given.
fn menu_tree(rng: &mut Prng, window: Option<u32>) -> Vec<u8> {
    let room_most = u32::try_from(MENU_TEXT_MOST).expect("a small bound");
    let depth = 1 + rng.below(MENU_DEPTH_MOST - 1);
    let titles: Vec<Vec<u8>> = (0..depth).map(|_| printable(rng, 16)).collect();
    let texts: Vec<Vec<Vec<u8>>> = (0..depth)
        .map(|_| (0..=rng.below(4)).map(|_| printable(rng, 16)).collect())
        .collect();
    let rows: Vec<Vec<MenuRowView<'_>>> = texts
        .iter()
        .map(|plate| {
            plate
                .iter()
                .map(|text| MenuRowView {
                    text,
                    marks: MenuRowMarks::from_bits(rng.next_u8() & 0xF).expect("known"),
                    writable: (rng.below(2) == 0).then(|| up_to(rng, room_most)),
                })
                .collect()
        })
        .collect();
    let mut plates: Vec<MenuPlateView<'_>> = (0..depth)
        .map(|n| {
            let on = u32::try_from(rng.below(rows[n].len())).expect("a row");
            MenuPlateView::Rows {
                title: &titles[n],
                rows: &rows[n],
                reached: (n + 1 < depth || window.is_some() || rng.below(2) == 0).then_some(on),
            }
        })
        .collect();
    plates.extend(window.map(MenuPlateView::Window));
    let tree = MenuTree {
        serial: rng.next_u32(),
        at: [coord(rng), coord(rng)],
        from: (rng.below(2) == 0).then(|| (rng.next_u32(), rng.next_u32())),
        closing: rng.below(2) == 0,
        plates: &plates,
    };
    let mut bytes = Vec::new();
    MenuShown::encode(&tree, &mut bytes).expect("carried");
    bytes
}

/// What a front end could tell of what the user did with a menu.
fn menu_answered(rng: &mut Prng) -> MenuAnswered {
    let rows_most = u32::try_from(MENU_ROWS_MOST).expect("a small bound");
    let rows: Vec<u32> = (0..=rng.below(MENU_DEPTH_MOST))
        .map(|_| up_to(rng, rows_most - 1))
        .collect();
    let path = MenuPath::of(&rows).expect("a path");
    let serial = rng.next_u32();
    match rng.below(4) {
        0 => MenuAnswered::Chosen {
            serial,
            path,
            adjust: rng.below(2) == 0,
            text: (rng.below(2) == 0)
                .then(|| MenuText::of(&printable(rng, MENU_TEXT_MOST)).expect("text")),
        },
        1 => MenuAnswered::Reached { serial, path },
        2 => MenuAnswered::Left { serial, path },
        _ => MenuAnswered::Dismissed { serial },
    }
}

/// `rng`'s noise, of at most `most` bytes.
fn noise(rng: &mut Prng, most: usize) -> Vec<u8> {
    let length = rng.at_most(most);
    rng.noise(length)
}

/// A sound pressure band.
fn band(rng: &mut Prng) -> PressureBand {
    PressureBand::from_depth(rng.next_u8() % 5)
}

/// A sound cursor flash.
fn flash(rng: &mut Prng) -> Flash {
    [Flash::Steady, Flash::Fast, Flash::Slow][rng.below(3)]
}

/// A sound desktop font: the shipped family or the fixed-pitch one, sized or
/// not.
fn font(rng: &mut Prng) -> DesktopFont {
    DesktopFont {
        family: if rng.below(2) == 0 {
            DesktopFont::SHIPPED.family
        } else {
            FamilyKey::MONO
        },
        size: (rng.below(2) == 0)
            .then(|| u16::try_from(from_one(rng, u16::MAX.into())).expect("a size")),
    }
}

/// A sound desktop screen: every field within the bounds the protocol
/// carries.
fn desktop_screen(rng: &mut Prng) -> DesktopScreen {
    let height = from_one(rng, SCREEN_MOST);
    DesktopScreen {
        width: from_one(rng, SCREEN_MOST),
        height,
        bar: up_to(rng, height - 1),
        eig: up_to(rng, DesktopScreen::EIG_MOST),
        furniture: Furniture {
            title: up_to(rng, Furniture::MOST),
            vertical_bar: up_to(rng, Furniture::MOST),
            horizontal_bar: up_to(rng, Furniture::MOST),
            border: up_to(rng, Furniture::MOST),
        },
    }
}

/// A sound zone name: one to three components of the letters a zone name
/// takes.
fn zone_name(rng: &mut Prng) -> String {
    let parts = 1 + rng.below(3);
    let part = |rng: &mut Prng| -> String {
        (0..=rng.below(8))
            .map(|_| char::from(b'A' + rng.next_u8() % 26))
            .collect()
    };
    (0..parts).map(|_| part(rng)).collect::<Vec<_>>().join("/")
}

/// What a user may have chosen for a launch.
fn chosen(rng: &mut Prng) -> Choices {
    let depths = Depth::ALL.map(Some);
    Choices {
        profile: *rng.pick(&[None, Some(Bits::Bit26), Some(Bits::Bit32)]),
        depth: *rng.pick(&[&depths[..], &[None]].concat()),
    }
}

/// A sound command's bytes.
fn command(rng: &mut Prng) -> Vec<u8> {
    let bytes = noise(rng, 64);
    let line: Vec<u8> = (0..rng.at_most(LINE_MOST))
        .map(|_| b' ' + rng.next_u8() % 95)
        .collect();
    let name = zone_name(rng);
    let platform = *rng.pick(&[
        Platform::Shared,
        Platform::Bits32,
        Platform::Machine(Machine::Archimedes),
    ]);
    let ram_most = match platform.machine() {
        Some(machine) => machine.ram_pages(),
        None => u32::try_from(MOST_PAGES).expect("32-bit addresses"),
    };
    let command = match rng.below(21) {
        20 => Command::Menu(menu_answered(rng)),
        16 => Command::QuitTask {
            context: rng.next_u32(),
        },
        17 => Command::Ask(Asked::Open {
            window: rng.next_u32(),
            visible: edges(rng),
            scroll: [coord(rng), coord(rng)],
            behind: rng.next_u32(),
            serial: rng.next_u32(),
        }),
        18 => Command::Ask(Asked::Close {
            window: rng.next_u32(),
        }),
        19 => Command::Ask(Asked::Scroll {
            window: rng.next_u32(),
            x: rng.next_u32().cast_signed() % 3,
            y: rng.next_u32().cast_signed() % 3,
        }),
        15 => Command::DesktopScreen(desktop_screen(rng)),
        14 => Command::Debug(debug_request(rng)),
        13 => Command::Speaker((rng.below(2) == 0).then(|| Speaker {
            rate: from_one(rng, SPEAKER_RATE_MOST),
            target: up_to(rng, SPEAKER_TARGET_MOST),
            queued: rng.next_u32(),
            received: rng.next_u64(),
        })),
        8 => Command::Begin(Begin {
            ram_pages: up_to(rng, ram_most),
            platform,
            memo_pages: from_one(rng, MEMO_MOST),
            slot_bytes: from_one(rng, u32::MAX / PAGE_SIZE) * PAGE_SIZE,
            real_time: rng.next_u64(),
            zone: (rng.below(2) == 0).then(|| Zoned {
                store: &bytes,
                name: &name,
            }),
            keyboard: up_to(rng, 0x7F),
            font: font(rng),
            screen: desktop_screen(rng),
            pressure: band(rng),
            cache_key: HashSeed::from_words(rng.next_u64(), rng.next_u64()),
        }),
        9 => Command::Boot {
            serial: rng.next_u32(),
        },
        10 => Command::Pause {
            context: rng.next_u32(),
            paused: rng.below(2) == 0,
        },
        11 => Command::Pressure(band(rng)),
        12 => Command::Font(font(rng)),
        0 => Command::Run,
        1 => Command::Hold,
        2 => Command::Input {
            context: rng.next_u32(),
            event: input(rng),
        },
        3 => Command::Released {
            bytes: rng.next_u32(),
        },
        4 => Command::Answer {
            serial: rng.next_u32(),
            reply: &bytes,
        },
        5 => Command::Unanswered {
            serial: rng.next_u32(),
        },
        6 => Command::Launch {
            serial: rng.next_u32(),
            line: &line,
            chosen: chosen(rng),
            boots: rng.below(2) == 0,
        },
        _ => Command::Quit {
            context: rng.next_u32(),
        },
    };
    let mut w = Writer::new();
    command.encode(&mut w);
    w.finish()
}

/// A sound event's bytes.
/// What a sound event may borrow: a relay's bytes, an error's text, a boot
/// failure's line and a pointer's pixels.
struct Bodies {
    bytes: Vec<u8>,
    text: Vec<u8>,
    line: Vec<u8>,
    pixels: Vec<u8>,
    width: u32,
    height: u32,
    /// A title or a task's name.
    printed: Vec<u8>,
    /// The windows nested in a window shown.
    nested: Vec<u8>,
    /// An icon-bar icon's picture, `bar_size` pixels, each premultiplied.
    bar_pixels: Vec<u8>,
    bar_size: [u32; 2],
    /// The icons along the bar.
    bar_order: Vec<u8>,
    /// A menu tree.
    menu: Vec<u8>,
}

impl Bodies {
    fn drawn(rng: &mut Prng) -> Self {
        let bytes = noise(rng, 64);
        let text = (0..rng.at_most(64))
            .map(|_| 1 + rng.next_u8() % 255)
            .collect();
        let width = from_one(rng, POINTER_WIDTH_MOST);
        let height = from_one(rng, POINTER_HEIGHT_MOST);
        let pixels = (0..width * height)
            .map(|_| rng.next_u8() % (POINTER_COLOURS + 1))
            .collect();
        let line = noise(rng, LINE_MOST);
        let printed = printable(rng, 64);
        let rings: Vec<[i32; 4]> = (0..rng.below(4)).map(|_| edges(rng)).collect();
        let views: Vec<NestedView<'_>> = (0..rng.below(4))
            .map(|_| NestedView {
                handle: rng.next_u32(),
                in_front: rng.next_u32(),
                outline: edges(rng),
                visible: edges(rng),
                scroll: [coord(rng), coord(rng)],
                extent: [coord(rng), coord(rng), coord(rng), coord(rng)],
                furniture: rng.next_u32(),
                focused: rng.below(2) == 0,
                title: &printed,
                ring: &rings,
            })
            .collect();
        let nested = Nested::encode(&views).expect("room");
        let few = 1 + rng.next_u32() % 8;
        let bar_size = match rng.below(8) {
            0 => [0, 0],
            1 => [from_one(rng, BAR_PICTURE_MOST), few],
            2 => [few, from_one(rng, BAR_PICTURE_MOST)],
            _ => [few, 1 + rng.next_u32() % 8],
        };
        let bar_pixels = (0..bar_size[0] * bar_size[1])
            .flat_map(|_| {
                let alpha = rng.next_u8();
                let mut channel = || rng.next_u8() % alpha.saturating_add(1);
                [channel(), channel(), channel(), alpha]
            })
            .collect();
        let icons: Vec<u32> = (0..rng.below(6)).map(|_| rng.next_u32() % 2048).collect();
        let bar_order = BarOrder::encode(&icons).expect("room");
        let window = (rng.below(4) == 0).then(|| rng.next_u32());
        let menu = menu_tree(rng, window);
        Self {
            bytes,
            text,
            line,
            pixels,
            width,
            height,
            printed,
            nested,
            bar_pixels,
            bar_size,
            bar_order,
            menu,
        }
    }
}

fn event(rng: &mut Prng) -> Vec<u8> {
    let bodies = Bodies::drawn(rng);
    let seen = debug_seen(rng);
    let encoded = Encoded::of(&seen).expect("room");
    let event = match rng.below(3) {
        0 => shown_event(rng, &bodies),
        1 => told_event(rng, &bodies),
        _ => Event::Debug(debug_said(rng, encoded.answer(&seen))),
    };
    let mut w = Writer::new();
    event.encode(&mut w);
    w.finish()
}

/// A breakpoint the probe would hold.
fn breakpoint(rng: &mut Prng) -> Breakpoint {
    match rng.below(4) {
        0 => Breakpoint::Code(rng.next_u32() & !1),
        1 => {
            let length = from_one(rng, u32::MAX);
            Breakpoint::Memory(Watch {
                start: up_to(rng, u32::MAX - (length - 1)),
                length,
                watching: if rng.below(2) == 0 {
                    Watching::Writes
                } else {
                    Watching::Accesses
                },
            })
        }
        2 => {
            let either = rng.below(2) == 0;
            let number = up_to(rng, SWI_LIMIT - 1);
            Breakpoint::Swi {
                number: if either { number & !X } else { number },
                either,
            }
        }
        _ => Breakpoint::Service(rng.next_u32()),
    }
}

/// A sound request of the session's debugger.
fn debug_request(rng: &mut Prng) -> Request {
    let count =
        |rng: &mut Prng, most: u8| u8::try_from(up_to(rng, most.into())).expect("at most a byte");
    match rng.below(7) {
        0 => Request::Attach,
        1 => Request::Detach,
        2 => Request::Add(breakpoint(rng)),
        3 => Request::Remove(breakpoint(rng)),
        4 => Request::Break,
        5 => Request::Go([Go::Continue, Go::Step, Go::Over, Go::Out][rng.below(4)]),
        _ => Request::Look(Look {
            number: rng.next_u32(),
            code: rng.next_u32(),
            thumb: rng.below(2) == 0,
            lines: (count(rng, MOST_BEFORE), count(rng, MOST_AFTER)),
            memory: rng.next_u32(),
            bytes: u16::try_from(up_to(rng, MOST_MEMORY.into())).expect("a size"),
            stack: count(rng, MOST_STACK),
        }),
    }
}

/// A sound look's answer: consecutive printable lines, and lists within
/// their bounds.
fn debug_seen(rng: &mut Prng) -> Seen {
    let count = rng.at_most(8);
    let mut address = rng.next_u32() & !1;
    let lines = (0..count)
        .map(|_| {
            let length = if rng.below(2) == 0 { 2 } else { 4 };
            let line = Line {
                address,
                length,
                encoding: rng.next_u32(),
                text: (0..rng.at_most(40))
                    .map(|_| b' ' + rng.next_u8() % 95)
                    .collect(),
            };
            address = address.wrapping_add(u32::from(length));
            line
        })
        .collect();
    Seen {
        number: rng.next_u32(),
        before: u8::try_from(rng.at_most(count)).expect("few"),
        lines,
        memory: noise(rng, 64),
        stack: (0..rng.at_most(8)).map(|_| rng.next_u32()).collect(),
        trace: (0..rng.at_most(4))
            .map(|_| Traced {
                service: rng.below(2) == 0,
                number: rng.next_u32(),
                caller: rng.next_u32(),
                r: [
                    rng.next_u32(),
                    rng.next_u32(),
                    rng.next_u32(),
                    rng.next_u32(),
                ],
            })
            .collect(),
        fpa: (rng.below(2) == 0).then(|| Fpa {
            fpsr: rng.next_u32(),
            f: [[rng.next_u32(), rng.next_u32(), rng.next_u32()]; 8],
        }),
        vfp: (rng.below(2) == 0).then(|| Vfp {
            fpscr: rng.next_u32(),
            d: [rng.next_u64(); 32],
        }),
    }
}

/// A sound report of the session's debugger.
fn debug_said<'a>(rng: &mut Prng, answer: tairix_riscos_session::protocol::Answer<'a>) -> Said<'a> {
    let set = breakpoint(rng);
    match rng.below(6) {
        0 => Said::Seen(answer),
        1 => Said::Detached,
        5 => Said::Taken(rng.next_u32()),
        n => Said::Stopped {
            reason: match n {
                2 => Reason::Breakpoint(set),
                3 => Reason::Watched(Watched {
                    address: rng.next_u32(),
                    length: 1 + rng.next_u32() % 8,
                    write: rng.below(2) == 0,
                }),
                _ => [Reason::Stepped, Reason::Requested][rng.below(2)],
            },
            registers: Registers {
                r: [rng.next_u32(); 16],
                cpsr: rng.next_u32(),
                spsr: (rng.below(2) == 0).then(|| rng.next_u32()),
            },
        },
    }
}

/// A sound event of a screen's.
fn shown_event<'a>(rng: &mut Prng, bodies: &'a Bodies) -> Event<'a> {
    match rng.below(7) {
        0 => Event::Cursor {
            context: rng.next_u32(),
            cursor: (rng.below(2) == 0).then(|| {
                let bottom = up_to(rng, SCREEN_MOST - 1);
                Cursor {
                    x: up_to(rng, SCREEN_MOST - 1),
                    y: up_to(rng, SCREEN_MOST - 1),
                    width: from_one(rng, SCREEN_MOST),
                    top: up_to(rng, bottom),
                    bottom,
                    flash: flash(rng),
                }
            }),
        },
        1 => Event::Pointer {
            context: rng.next_u32(),
            shape: (rng.below(2) == 0).then(|| Shape {
                width: bodies.width,
                height: bodies.height,
                active: (rng.next_u8(), rng.next_u8()),
                colours: [0; 3].map(|_| colour(rng)),
                pixels: &bodies.pixels,
            }),
        },
        2 => Event::PointerAt {
            context: rng.next_u32(),
            x: rng.next_u32().cast_signed(),
            y: rng.next_u32().cast_signed(),
        },
        3 => Event::PointerSet {
            context: rng.next_u32(),
        },
        4 => Event::Screen {
            context: rng.next_u32(),
            screen: Screen {
                width: from_one(rng, SCREEN_MOST),
                height: from_one(rng, SCREEN_MOST),
                x_eig: up_to(rng, EIG_MOST),
                y_eig: up_to(rng, EIG_MOST),
                border: colour(rng),
                blanked: rng.below(2) == 0,
            },
        },
        5 => Event::Hourglass {
            context: rng.next_u32(),
            shown: rng.below(2) == 0,
        },
        _ => {
            let [first, lines] = rows(rng);
            Event::Damage {
                context: rng.next_u32(),
                first,
                lines,
                offset: rng.next_u32(),
            }
        }
    }
}

/// A drag of any look, its places anywhere on the desktop.
fn drag_view<'a>(rng: &mut Prng, bodies: &'a Bodies) -> DragView<'a> {
    DragView {
        window: rng.next_u32(),
        from: [coord(rng), coord(rng)],
        corners: [[coord(rng), coord(rng)], [coord(rng), coord(rng)]],
        pulled: rng.below(2) == 0,
        bounds: edges(rng),
        look: match rng.below(4) {
            0 => DragLook::Unseen,
            1 => DragLook::Band { within: None },
            2 => DragLook::Band {
                within: Some(edges(rng)),
            },
            _ if bodies.bar_pixels.is_empty() => DragLook::Unseen,
            _ => DragLook::Picture {
                size: bodies.bar_size,
                pixels: &bodies.bar_pixels,
            },
        },
    }
}

/// A desktop event's: a Wimp window shown with what is nested in it, gone or
/// drawn on, a drag, a task named, a screen out of sight or a command window
/// titled.
fn desktop_event<'a>(rng: &mut Prng, bodies: &'a Bodies) -> Event<'a> {
    match rng.below(13) {
        11 => Event::Drag(drag_view(rng, bodies)),
        12 => Event::DragGone,
        9 => Event::Menu {
            context: rng.next_u32(),
            shown: MenuShown::of(&bodies.menu).expect("encoded"),
        },
        10 => Event::MenuGone,
        6 => Event::BarIcon {
            context: rng.next_u32(),
            icon: rng.next_u32() % 2048,
            shown: BarIconShown {
                label: &bodies.printed,
                size: bodies.bar_size,
                pixels: &bodies.bar_pixels,
            },
        },
        7 => Event::BarIconGone {
            icon: rng.next_u32() % 2048,
        },
        8 => Event::BarOrder(BarOrder::encoded(&bodies.bar_order)),
        0 => Event::Window {
            context: rng.next_u32(),
            window: rng.next_u32(),
            shown: WindowShown {
                visible: edges(rng),
                scroll: [coord(rng), coord(rng)],
                extent: [coord(rng), coord(rng), coord(rng), coord(rng)],
                least: [coord(rng), coord(rng)],
                furniture: rng.next_u32(),
                bordered: rng.below(2) == 0,
                title: &bodies.printed,
                pixels: [from_one(rng, SCREEN_MOST), from_one(rng, SCREEN_MOST)],
                in_front: rng.next_u32(),
                caret: (rng.below(2) == 0).then(|| Caret {
                    at: [coord(rng), coord(rng), coord(rng)],
                    ink: colour(rng),
                }),
                answered: rng.next_u32(),
                nested: Nested::of(&bodies.nested).expect("encoded"),
            },
        },
        1 => Event::WindowGone {
            window: rng.next_u32(),
        },
        2 => {
            let [first, lines] = rows(rng);
            Event::WindowDamage {
                window: rng.next_u32(),
                first,
                lines,
                offset: rng.next_u32(),
            }
        }
        3 => Event::Task {
            context: rng.next_u32(),
            name: (rng.below(2) == 0).then_some(&bodies.printed[..]),
        },
        4 => Event::Unshown {
            context: rng.next_u32(),
        },
        _ => Event::Titled {
            context: rng.next_u32(),
            title: &bodies.printed,
        },
    }
}

/// A sound event of anything but a screen's.
fn told_event<'a>(rng: &mut Prng, bodies: &'a Bodies) -> Event<'a> {
    let (bytes, text, line) = (&bodies.bytes, &bodies.text, &bodies.line);
    match rng.below(17) {
        11..=16 => desktop_event(rng, bodies),
        9 => {
            let whole = bytes.len() - bytes.len() % SOUND_FRAME;
            if whole == 0 {
                Event::Silent
            } else {
                Event::Sound {
                    frames: &bytes[..whole],
                }
            }
        }
        10 => Event::Silent,
        0 => Event::Own {
            context: rng.next_u32(),
            slot: rng.next_u32(),
            screen: rng.next_u32(),
        },
        1 => Event::Shared(Shared {
            system_heap: rng.next_u32(),
            rma: rng.next_u32(),
            sprites: rng.next_u32(),
            font_cache: rng.next_u32(),
            ram_disc: rng.next_u32(),
            made: rng.next_u32(),
            free: rng.next_u32(),
        }),
        2 => Event::BootFailed {
            context: rng.next_u32(),
            line,
            error: Error {
                number: rng.next_u32(),
                text,
            },
        },
        3 => Event::BootOmitted {
            context: rng.next_u32(),
            count: rng.next_u32(),
        },
        4 => Event::Credit {
            context: rng.next_u32(),
            applied: rng.next_u32(),
        },
        5 if rng.below(2) == 0 => Event::Started {
            context: rng.next_u32(),
            line: carried(line),
        },
        5 => Event::Launched {
            serial: rng.next_u32(),
            context: rng.next_u32(),
        },
        6 => Event::Refused {
            serial: rng.next_u32(),
            error: (rng.below(2) == 0).then(|| Error {
                number: rng.next_u32(),
                text,
            }),
        },
        7 => Event::Relay {
            serial: rng.next_u32(),
            context: rng.next_u32(),
            parked: rng.below(2) == 0,
            side: [Side::Files, Side::Fonts, Side::Desktop][rng.below(3)],
            request: bytes,
        },
        _ => Event::Ended {
            context: rng.next_u32(),
            ending: ending(rng, text),
        },
    }
}

/// A sound ending of a context, its error's text `text`.
fn ending<'a>(rng: &mut Prng, text: &'a [u8]) -> Ending<'a> {
    match rng.below(8) {
        0 => Ending::Exit {
            code: rng.next_u32(),
        },
        1 => Ending::Error(Error {
            number: rng.next_u32(),
            text,
        }),
        2 => Ending::Reset {
            hard: rng.below(2) == 0,
        },
        3 => Ending::Unmodelled(Unmodelled::Access {
            address: rng.next_u32(),
            write: rng.below(2) == 0,
        }),
        4 => {
            let kind = *rng.pick(&KINDS);
            let numbers = kind.numbers();
            let number = numbers.start + rng.next_u8() % (numbers.end - numbers.start);
            Ending::Boundary {
                refusal: Refusal {
                    register: Register::checked(kind, number).expect("one of its kind"),
                    address: rng.next_u32(),
                    write: rng.below(2) == 0,
                    why: *rng.pick(&[
                        Why::NotModelled,
                        Why::RasterEffect,
                        Why::NotMachineMode,
                        Why::DesktopPlaced,
                    ]),
                },
                bits26: rng.below(2) == 0,
            }
        }
        5 => Ending::Fault,
        6 => Ending::Unmodelled(Unmodelled::System {
            register: rng.next_u32().to_le_bytes(),
            write: rng.below(2) == 0,
        }),
        _ => Ending::Quit,
    }
}

/// `pristine` changed, cut or replaced by noise.
fn hostile(rng: &mut Prng, pristine: &[u8]) -> Vec<u8> {
    match rng.below(4) {
        0 => pristine.to_vec(),
        1 => rng.mutated(pristine),
        2 => pristine[..rng.at_most(pristine.len())].to_vec(),
        _ => noise(rng, 32),
    }
}

fn reencodes_command(bytes: &[u8]) {
    if let Ok(command) = Command::decode(bytes) {
        let mut w = Writer::new();
        command.encode(&mut w);
        assert_eq!(w.finish(), bytes, "{command:?}");
    }
}

fn reencodes_event(bytes: &[u8]) {
    if let Ok(event) = Event::decode(bytes) {
        let mut w = Writer::new();
        event.encode(&mut w);
        assert_eq!(w.finish(), bytes, "{event:?}");
    }
}

/// The frames the sweep found decoding to what re-encodes otherwise.
#[test]
fn the_frames_fuzzing_found_have_one_encoding() {
    // A debugger's stop whose absent SPSR still carried a word.
    let mut stop = vec![19, 1, 3];
    for _ in 0..16 {
        stop.extend_from_slice(&[203, 210, 233, 226]);
    }
    stop.extend_from_slice(&[85, 142, 110, 245, 0, 0, 255, 0, 0]);
    assert!(Event::decode(&stop).is_err());
    reencodes_event(&stop);
}

#[test]
fn whatever_decodes_reencodes_to_its_own_bytes() {
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "whatever_decodes_reencodes_to_its_own_bytes",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let mut runs = 0u64;
    loop {
        match deadline {
            Some(_) if !tairix_fuzzseed::within_budget(deadline) => break,
            None if runs >= SMOKE_RUNS => break,
            _ => {}
        }
        let sound = command(&mut rng);
        assert!(
            Command::decode(&sound).is_ok(),
            "a sound command decodes: {sound:?}"
        );
        reencodes_command(&hostile(&mut rng, &sound));
        let sound = event(&mut rng);
        assert!(
            Event::decode(&sound).is_ok(),
            "a sound event decodes: {sound:?}"
        );
        reencodes_event(&hostile(&mut rng, &sound));
        runs += 1;
    }
}

#[test]
fn a_ring_believes_only_records_the_worker_could_have_put() {
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "a_ring_believes_only_records_the_worker_could_have_put",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let mut runs = 0u64;
    loop {
        match deadline {
            Some(_) if !tairix_fuzzseed::within_budget(deadline) => break,
            None if runs >= SMOKE_RUNS / 10 => break,
            _ => {}
        }
        let (mut worker, mut front) = (Ring::new(), Ring::new());
        let mut unreleased = std::collections::VecDeque::new();
        for _ in 0..200 {
            if rng.below(3) == 0 {
                let before = front;
                let offset = up_to(&mut rng, RING_BYTES);
                let bytes = up_to(&mut rng, RECORD_MOST + 1);
                let honest = worker.place(bytes);
                match front.accept(offset, bytes) {
                    Ok(placed) => {
                        assert_eq!(Some(placed), honest, "only where it could go");
                        front = before;
                    }
                    Err(_) => assert_eq!(front, before, "nothing moved"),
                }
            }
            let bytes = from_one(&mut rng, RECORD_MOST);
            if let Some(placed) = worker.place(bytes) {
                worker.take(placed);
                assert_eq!(front.accept(placed.offset, placed.bytes), Ok(placed));
                unreleased.push_back(placed.released());
            } else if let Some(oldest) = unreleased.pop_front() {
                front.release(oldest).expect("held");
                worker.release(oldest).expect("held");
            }
            assert_eq!(front, worker, "both sides alike");
            assert!(worker.held() <= RING_BYTES);
        }
        runs += 1;
    }
}

/// A context the honest worker made, as the harness keeps it.
struct Made {
    context: u32,
    screen: Option<Screen>,
    sent: u32,
    applied: u32,
    /// For the boot's, the failures told and whether the rest were counted.
    boot: Option<(usize, bool)>,
}

/// A pointer two pixels square, each of its colours once.
const POINTER: [u8; 4] = [0, 1, 2, 3];

/// The harness's own record of an honest session, from which it makes the
/// events a worker could have sent.
#[derive(Default)]
struct Honest {
    asked: Vec<u32>,
    /// The boot's launch, once asked.
    boot: Option<u32>,
    made: u32,
    running: Vec<Made>,
    /// The relays unanswered: each one's serial, its context, and whether
    /// that context is parked on it.
    relays: Vec<(u32, u32, bool)>,
    next_relay: u32,
    ring: Ring,
    unreleased: std::collections::VecDeque<u32>,
    /// The Wimp windows shown, each with its task's context.
    windows: Vec<(u32, u32)>,
    next_window: u32,
    /// The icon-bar icons shown, each with its task's context, and their
    /// order as last told.
    bar: Vec<(u32, u32)>,
    bar_order: Vec<u8>,
    /// The context of the task whose menu tree is told, and the tree.
    menu: Option<u32>,
    menu_tree: Vec<u8>,
    /// The window of the drag told.
    drag: Option<u32>,
}

/// An honest icon-bar icon's picture: two by one, opaque white and clear.
const BAR_PIXELS: [u8; 8] = [0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0, 0];

/// A Wimp window's surface's size: small, so that its records are many.
const WINDOW_PIXELS: [u32; 2] = [8, 6];

/// An honest Wimp window as it stands.
fn honest_window() -> WindowShown<'static> {
    WindowShown {
        visible: [0, 0, 16, 12],
        scroll: [0, 0],
        extent: [0, -12, 16, 0],
        least: [0, 0],
        furniture: 0,
        bordered: false,
        title: b"",
        pixels: WINDOW_PIXELS,
        in_front: u32::MAX,
        caret: None,
        answered: 0,
        nested: Nested::default(),
    }
}

/// A small screen, so that records are many and the ring wraps.
const SMALL: Screen = Screen {
    width: 64,
    height: 48,
    x_eig: 1,
    y_eig: 1,
    border: 0,
    blanked: false,
};

impl Honest {
    /// An event a worker could send now, its record moved on by it: none
    /// where there is nothing to make one of.
    /// A launch asked answered: refused, or made.
    fn answer_launch(&mut self, rng: &mut Prng) -> Event<'static> {
        let serial = self.asked.swap_remove(rng.below(self.asked.len()));
        if rng.below(4) == 0 {
            return Event::Refused {
                serial,
                error: None,
            };
        }
        self.made += 1;
        self.running.push(Made {
            context: self.made,
            screen: None,
            sent: 0,
            applied: 0,
            boot: (self.boot == Some(serial)).then_some((0, false)),
        });
        Event::Launched {
            serial,
            context: self.made,
        }
    }

    /// A context the guest started, made.
    fn start(&mut self) -> Event<'static> {
        self.made += 1;
        self.running.push(Made {
            context: self.made,
            screen: None,
            sent: 0,
            applied: 0,
            boot: None,
        });
        Event::Started {
            context: self.made,
            line: b"Run Child",
        }
    }

    /// A cursor within running context `at`'s screen, where it has one.
    fn cursor(&self, at: usize, rng: &mut Prng) -> Option<Event<'static>> {
        let screen = self.running[at].screen?;
        let width = 1 + rng.next_u32() % screen.width;
        let x = rng.next_u32() % (screen.width - width + 1);
        let bottom = rng.next_u32() % screen.height;
        let y = rng.next_u32() % (screen.height - bottom);
        Some(Event::Cursor {
            context: self.running[at].context,
            cursor: Some(Cursor {
                x,
                y,
                width,
                top: rng.next_u32() % (bottom + 1),
                bottom,
                flash: flash(rng),
            }),
        })
    }

    /// A pointer's shape or place over running context `at`'s screen, or
    /// its hourglass, where it has one.
    fn pointer(&self, at: usize, rng: &mut Prng) -> Option<Event<'static>> {
        self.running[at].screen?;
        let context = self.running[at].context;
        Some(match rng.below(3) {
            0 => Event::Pointer {
                context,
                shape: Some(Shape {
                    width: 2,
                    height: 2,
                    active: (rng.next_u8(), rng.next_u8()),
                    colours: [0xFF_FFFF, 0, 0x80_8080],
                    pixels: &POINTER,
                }),
            },
            1 => Event::PointerAt {
                context,
                x: rng.next_u32().cast_signed(),
                y: rng.next_u32().cast_signed(),
            },
            _ => Event::Hourglass {
                context,
                shown: rng.below(2) == 0,
            },
        })
    }

    /// A Wimp window of running context `at`'s shown or restated, gone, or
    /// drawn on: none where an honest worker could not tell it now.
    fn window(&mut self, at: usize, rng: &mut Prng) -> Option<Event<'_>> {
        let context = self.running[at].context;
        match rng.below(3) {
            0 if self.windows.len() < OPEN_MOST => {
                self.next_window += 1;
                let window = self.next_window;
                self.windows.push((window, context));
                Some(Event::Window {
                    context,
                    window,
                    shown: honest_window(),
                })
            }
            1 if !self.windows.is_empty() => {
                let at = rng.below(self.windows.len());
                Some(self.window_gone(at))
            }
            2 if !self.windows.is_empty() => {
                let (window, _) = self.windows[rng.below(self.windows.len())];
                let [width, height] = WINDOW_PIXELS;
                let lines = 1 + rng.next_u32() % height;
                let first = rng.next_u32() % (height - lines + 1);
                let placed = self.ring.place(lines * width * 4)?;
                self.ring.take(placed);
                self.unreleased.push_back(placed.released());
                Some(Event::WindowDamage {
                    window,
                    first,
                    lines,
                    offset: placed.offset,
                })
            }
            _ => None,
        }
    }

    /// The window shown at `at` gone: a drag told from it goes first.
    fn window_gone(&mut self, at: usize) -> Event<'static> {
        let (window, _) = self.windows[at];
        if self.drag.take_if(|&mut from| from == window).is_some() {
            return Event::DragGone;
        }
        self.windows.swap_remove(at);
        Event::WindowGone { window }
    }

    /// A drag begun from a window shown, or the one told gone.
    fn drag(&mut self, rng: &mut Prng) -> Option<Event<'_>> {
        if self.drag.is_some() && rng.below(2) == 0 {
            self.drag = None;
            return Some(Event::DragGone);
        }
        if self.windows.is_empty() {
            return None;
        }
        let (window, _) = self.windows[rng.below(self.windows.len())];
        self.drag = Some(window);
        Some(Event::Drag(DragView {
            window,
            from: [1, 1],
            corners: [[0, 0], [4, 4]],
            pulled: false,
            bounds: [0, 0, 8, 6],
            look: DragLook::Band { within: None },
        }))
    }

    /// A boot failure of running context `at`'s, where it runs the boot and
    /// its report may hold one more.
    fn boot_report(&mut self, at: usize, rng: &mut Prng) -> Option<Event<'static>> {
        let context = self.running[at].context;
        let (told, omitted) = self.running[at].boot.as_mut()?;
        if *omitted {
            return None;
        }
        if *told < BOOT_FAILURES_MOST && rng.below(4) != 0 {
            *told += 1;
            return Some(Event::BootFailed {
                context,
                line: b"Run Boot:Choices.Boot.PreDesk.Thing",
                error: Error {
                    number: 0xD6,
                    text: b"Not found",
                },
            });
        }
        *omitted = true;
        Some(Event::BootOmitted {
            context,
            count: rng.next_u32(),
        })
    }

    /// An icon-bar icon of running context `at`'s shown or drawn again,
    /// one gone, or the bar's order told: none where an honest worker could
    /// not tell it now.
    fn bar_icon(&mut self, at: usize, rng: &mut Prng) -> Option<Event<'_>> {
        let context = self.running[at].context;
        let shown = BarIconShown {
            label: b"Disc",
            size: [2, 1],
            pixels: &BAR_PIXELS,
        };
        match rng.below(4) {
            0 if self.bar.len() < BAR_ICONS_MOST => {
                let numbers = 0..u32::try_from(BAR_ICONS_MOST).ok()?;
                let icon = numbers
                    .into_iter()
                    .find(|n| self.bar.iter().all(|&(icon, _)| icon != *n))?;
                self.bar.push((icon, context));
                Some(Event::BarIcon {
                    context,
                    icon,
                    shown,
                })
            }
            1 if !self.bar.is_empty() => {
                let (icon, context) = self.bar[rng.below(self.bar.len())];
                Some(Event::BarIcon {
                    context,
                    icon,
                    shown,
                })
            }
            2 if !self.bar.is_empty() => {
                let (icon, _) = self.bar.swap_remove(rng.below(self.bar.len()));
                Some(Event::BarIconGone { icon })
            }
            3 => {
                let mut icons: Vec<u32> = self.bar.iter().map(|&(icon, _)| icon).collect();
                for at in (1..icons.len()).rev() {
                    icons.swap(at, rng.below(at + 1));
                }
                self.bar_order = BarOrder::encode(&icons)?;
                Some(Event::BarOrder(BarOrder::encoded(&self.bar_order)))
            }
            _ => None,
        }
    }

    /// A menu tree of running context `at`'s told, showing a window shown
    /// at times, or the tree told gone.
    fn menu(&mut self, at: usize, rng: &mut Prng) -> Event<'_> {
        if self.menu.is_some() && rng.below(2) == 0 {
            self.menu = None;
            return Event::MenuGone;
        }
        let window = (!self.windows.is_empty() && rng.below(2) == 0)
            .then(|| self.windows[rng.below(self.windows.len())].0);
        self.menu_tree = menu_tree(rng, window);
        self.menu = Some(self.running[at].context);
        Event::Menu {
            context: self.running[at].context,
            shown: MenuShown::of(&self.menu_tree).expect("encoded"),
        }
    }

    fn event(&mut self, rng: &mut Prng) -> Option<Event<'_>> {
        if !self.asked.is_empty() && rng.below(3) == 0 {
            return Some(self.answer_launch(rng));
        }
        if !self.running.is_empty() && self.running.len() < CONTEXTS_MOST && rng.below(8) == 0 {
            return Some(self.start());
        }
        if self.running.is_empty() {
            return self.relay(BOOT, false);
        }
        let at = rng.below(self.running.len());
        let context = self.running[at].context;
        match rng.below(15) {
            14 => self.drag(rng),
            13 => Some(self.menu(at, rng)),
            12 => self.bar_icon(at, rng),
            10 | 11 => self.window(at, rng),
            6 => self.cursor(at, rng),
            7 => self.pointer(at, rng),
            8 => Some(match rng.below(3) {
                0 => Event::PointerSet { context },
                1 => Event::Own {
                    context,
                    slot: rng.next_u32(),
                    screen: rng.next_u32(),
                },
                _ => Event::Shared(Shared::default()),
            }),
            9 => self.boot_report(at, rng),
            0 => {
                self.running[at].screen = Some(SMALL);
                Some(Event::Screen {
                    context,
                    screen: SMALL,
                })
            }
            1 => {
                let made = &mut self.running[at];
                let more = u32::try_from(rng.at_most((made.sent - made.applied) as usize)).ok()?;
                made.applied += more;
                Some(Event::Credit {
                    context,
                    applied: made.applied,
                })
            }
            2 | 3 => {
                let screen = self.running[at].screen?;
                let lines = 1 + rng.next_u32() % screen.height;
                let first = rng.next_u32() % (screen.height - lines + 1);
                let placed = self.ring.place(lines * screen.width * 4)?;
                self.ring.take(placed);
                self.unreleased.push_back(placed.released());
                Some(Event::Damage {
                    context,
                    first,
                    lines,
                    offset: placed.offset,
                })
            }
            4 => self.relay(context, rng.below(2) == 0),
            _ => {
                // A context's windows, icon-bar icons and menu go before its
                // end is told.
                if self.menu == Some(context) {
                    self.menu = None;
                    return Some(Event::MenuGone);
                }
                if let Some(at) = self.windows.iter().position(|&(_, of)| of == context) {
                    return Some(self.window_gone(at));
                }
                if let Some(at) = self.bar.iter().position(|&(_, of)| of == context) {
                    let (icon, _) = self.bar.swap_remove(at);
                    return Some(Event::BarIconGone { icon });
                }
                self.running.swap_remove(at);
                Some(Event::Ended {
                    context,
                    ending: Ending::Quit,
                })
            }
        }
    }

    /// A relay for `context`, parked on where `parked`: none where an honest
    /// worker could not make it now — a second one parked on for the
    /// context, or one waited for in place while another is.
    fn relay(&mut self, context: u32, parked: bool) -> Option<Event<'static>> {
        let blocked = self.relays.iter().any(|&(_, other, other_parked)| {
            other_parked == parked && (!parked || other == context)
        });
        if blocked {
            return None;
        }
        let serial = self.next_relay;
        self.next_relay += 1;
        self.relays.push((serial, context, parked));
        Some(Event::Relay {
            serial,
            context,
            parked,
            side: Side::Files,
            request: b"request",
        })
    }
}

/// One step of the front end's own, made on both models alike.
fn front_end_acts(rng: &mut Prng, honest: &mut Honest, fronts: [&mut Front; 2]) {
    let [main, twin] = fronts;
    match rng.below(5) {
        3 if !honest.running.is_empty() => {
            let context = honest.running[rng.below(honest.running.len())].context;
            assert_eq!(main.quit(context), twin.quit(context));
        }
        0 => {
            let line = if rng.below(8) == 0 {
                &b"Bad\rline"[..]
            } else {
                b"BASIC"
            };
            let serial = main.launch(line);
            assert_eq!(twin.launch(line), serial);
            honest.asked.extend(serial);
        }
        1 if !honest.running.is_empty() => {
            let at = rng.below(honest.running.len());
            let made = &mut honest.running[at];
            let sent = main.input(made.context);
            assert_eq!(twin.input(made.context), sent);
            made.sent += u32::from(sent);
        }
        2 if !honest.relays.is_empty() => {
            let (serial, ..) = honest.relays.swap_remove(rng.below(honest.relays.len()));
            assert!(main.answer(serial) && twin.answer(serial), "asked");
        }
        4 if honest.boot.is_none() => {
            let serial = main.boot();
            assert_eq!(twin.boot(), serial);
            assert_eq!(main.boot(), None, "one boot a session");
            assert_eq!(twin.boot(), None);
            honest.asked.extend(serial);
            honest.boot = serial;
        }
        _ => {
            if let Some(oldest) = honest.unreleased.pop_front() {
                assert!(main.release(oldest) && twin.release(oldest), "held");
                honest.ring.release(oldest).expect("held");
            }
        }
    }
}

#[test]
fn the_front_believes_what_the_worker_could_have_sent_and_nothing_else() {
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "the_front_believes_what_the_worker_could_have_sent_and_nothing_else",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let mut runs = 0u64;
    loop {
        match deadline {
            Some(_) if !tairix_fuzzseed::within_budget(deadline) => break,
            None if runs >= SMOKE_RUNS / 10 => break,
            _ => {}
        }
        let (mut main, mut twin) = (Front::new().expect("room"), Front::new().expect("room"));
        let mut honest = Honest::default();
        // Until a hostile event happens to be believed, the record and the
        // models agree, and every honest event is believed.
        let mut trusting = true;
        for _ in 0..300 {
            match rng.below(4) {
                0 => front_end_acts(&mut rng, &mut honest, [&mut main, &mut twin]),
                1 if trusting => {
                    if let Some(event) = honest.event(&mut rng) {
                        let believed = main.believe(&event);
                        assert!(believed.is_ok(), "{event:?}: {believed:?}");
                        assert_eq!(twin.believe(&event), believed);
                    }
                }
                _ => {
                    let sound = event(&mut rng);
                    let bytes = hostile(&mut rng, &sound);
                    if let Ok(event) = Event::decode(&bytes) {
                        if let Ok(placed) = main.believe(&event) {
                            assert_eq!(twin.believe(&event), Ok(placed));
                            trusting = false;
                        }
                    }
                }
            }
            assert_eq!(main, twin, "a refused event changed nothing");
        }
        runs += 1;
    }
}

#[test]
fn no_more_than_a_window_is_ever_outstanding() {
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "no_more_than_a_window_is_ever_outstanding",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let mut runs = 0u64;
    loop {
        match deadline {
            Some(_) if !tairix_fuzzseed::within_budget(deadline) => break,
            None if runs >= SMOKE_RUNS / 10 => break,
            _ => {}
        }
        let (mut credit, mut inbox) = (Credit::new(), Inbox::new().expect("room"));
        for _ in 0..500 {
            match rng.below(3) {
                0 => {
                    if credit.send().is_ok() {
                        inbox.receive(input(&mut rng)).expect("within the window");
                    }
                }
                1 => {
                    inbox.take();
                    credit.taken(inbox.applied()).expect("as the inbox counts");
                }
                _ => {
                    let before = credit;
                    if credit.taken(rng.next_u32()).is_err() {
                        assert_eq!(credit, before, "nothing moved");
                    } else {
                        credit = before;
                    }
                }
            }
            assert!(credit.outstanding() <= INPUT_WINDOW);
        }
        runs += 1;
    }
}
