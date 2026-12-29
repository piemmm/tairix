//! `StringLib`'s and Percussion's voices called through their headers as
//! `SoundChannels` calls them, held to what genuine RISC OS 5.30 was recorded
//! sounding: each note's samples by their digest, taken as signed linear
//! values, in the order the notes were recorded, since a voice's phase is
//! left where one note ends for the next.

mod common;

use common::{call, enter, fresh, voice_header, FILL, GATE_OFF, GATE_ON, UPDATE};
use tairix_riscos_filing::session::Session;
use tairix_riscos_kernel::memory::layout::APPLICATION;
use tairix_riscos_kernel::os::Regs;
use tairix_riscos_kernel::swi::sound::CONFIGURE;

/// What a voice answers: sounding still, or stopped.
const ACTIVE: u32 = 8;
const STOPPED: u32 = 2;
/// The control block's words: the amplitude's, the pitch's, the duration's.
const AMPLITUDE: u32 = 0;
const PITCH: u32 = 4;
const DURATION: u32 = 12;

/// Where the control block and the buffer are.
const BLOCK: u32 = APPLICATION + 0x1000;
const BUFFER: u32 = APPLICATION + 0x2000;
/// What a buffer holds before a voice fills it, so a sample it leaves shows.
const LEFT: u8 = 0x55;

/// Middle C's phase step at 48 µs.
const MIDDLE_C: u32 = 822;

/// A logarithmic sample as a signed linear value.
fn linear(sample: u8) -> i16 {
    let chord = sample >> 5;
    let magnitude = ((16 + i16::from((sample >> 1) & 15)) << chord) - 16;
    if sample & 1 == 0 {
        magnitude
    } else {
        -magnitude
    }
}

/// A channel sounded a buffer at a time.
struct Channel {
    session: Session,
    samples: usize,
    heard: Vec<i16>,
}

impl Channel {
    fn new(samples: u32, period: u32) -> Self {
        let mut session = fresh();
        call(&mut session, CONFIGURE, &[1, samples, period, 0, 0]).expect("configured");
        Self {
            session,
            samples: samples as usize,
            heard: Vec::new(),
        }
    }

    fn set(&mut self, word: u32, value: u32) {
        let mut os = self.session.kernel.os();
        os.write_word(BLOCK + word, value).expect("the block");
    }

    /// A buffer filled by `entry` of the voice in `slot`: whether it sounds
    /// on.
    fn enter(&mut self, slot: u32, entry: u32) -> bool {
        let header = voice_header(&mut self.session, slot).expect("a voice");
        let mut buffer = vec![LEFT; self.samples];
        let end = BUFFER + u32::try_from(self.samples).expect("a buffer");
        {
            let mut os = self.session.kernel.os();
            os.write_bytes(BUFFER, &buffer).expect("the buffer");
        }
        let mut regs = Regs::default();
        regs.r[9..13].copy_from_slice(&[BLOCK, end, 1, BUFFER]);
        let answered = enter(&mut self.session, header, entry, regs)
            .expect("returned")
            .r[0];
        let mut os = self.session.kernel.os();
        os.read_bytes(BUFFER, &mut buffer).expect("the buffer");
        self.heard.extend(buffer.iter().map(|&code| linear(code)));
        match answered {
            ACTIVE => true,
            STOPPED => false,
            other => panic!("{other:#X} answered"),
        }
    }

    /// The voice in `slot` started: a buffer of silence.
    fn start(&mut self, slot: u32, amplitude: u32, step: u32, buffers: u32) {
        self.set(AMPLITUDE, amplitude);
        self.set(PITCH, step);
        self.set(DURATION, buffers);
        let before = self.heard.len();
        assert!(self.enter(slot, GATE_ON), "a note starts sounding");
        assert_eq!(self.heard[before..], vec![0; self.samples], "in silence");
    }

    /// The voice left to sound for `buffers`, or to its note's end.
    fn carry_on(&mut self, slot: u32, buffers: Option<u32>) {
        for _ in 0..buffers.unwrap_or(u32::MAX) {
            if !self.enter(slot, FILL) {
                assert_eq!(buffers, None, "stopped early");
                return;
            }
        }
    }

    /// What was heard since the last time, the silent buffers at its end
    /// dropped: how many buffers, and their digest.
    fn recorded(&mut self) -> (usize, u32) {
        let mut heard = std::mem::take(&mut self.heard);
        while heard.len() >= self.samples
            && heard[heard.len() - self.samples..].iter().all(|&s| s == 0)
        {
            heard.truncate(heard.len() - self.samples);
        }
        let bytes: Vec<u8> = heard.iter().flat_map(|s| s.to_le_bytes()).collect();
        (heard.len() / self.samples, tairix_crc32::checksum(&bytes))
    }
}

/// Notes recorded one after another at a buffer length and a sample period:
/// each its slot, phase step, amplitude and buffers, and what was heard.
type Notes = (u32, u32, &'static [(u32, u32, u32, u32, (usize, u32))]);

const RECORDED: &[Notes] = &[
    // The strings at sixteen amplitudes.
    (
        208,
        48,
        &[
            (5, 822, 100, 50, (50, 0x2F4F_0A38)),
            (2, 822, 64, 50, (50, 0xCBA1_7507)),
            (5, 822, 96, 50, (50, 0x638C_BA58)),
            (2, 822, 96, 50, (50, 0xBAF2_C6E6)),
            (5, 822, 48, 50, (50, 0x23FB_B0C3)),
            (2, 822, 48, 50, (50, 0xFD23_29D2)),
            (5, 822, 80, 50, (50, 0xA6FD_B82E)),
            (2, 822, 80, 50, (50, 0xD567_C83D)),
        ],
    ),
    (
        208,
        48,
        &[
            (5, 822, 112, 50, (50, 0xC2C2_9F69)),
            (2, 822, 112, 50, (50, 0x747F_0CEB)),
            (5, 822, 32, 50, (50, 0x1832_DAD8)),
            (2, 822, 32, 50, (50, 0xBBBE_2AEE)),
            (5, 822, 16, 50, (50, 0x77B8_703F)),
            (2, 822, 16, 50, (50, 0x9B54_5B59)),
            (5, 822, 1, 50, (50, 0x35CA_7ED3)),
            (2, 822, 1, 50, (50, 0x6BB0_8FBA)),
        ],
    ),
    (
        208,
        48,
        &[
            (5, 822, 90, 50, (50, 0x5511_0BC7)),
            (2, 822, 90, 50, (50, 0x4A2A_A414)),
            (5, 822, 120, 50, (50, 0x7380_E7F1)),
            (2, 822, 120, 50, (50, 0x712B_0C9C)),
            (5, 822, 126, 50, (50, 0xB28E_1AA5)),
            (2, 822, 126, 50, (50, 0x38BF_F8B5)),
            (5, 822, 30, 50, (50, 0x80B5_12F7)),
            (2, 822, 30, 50, (50, 0x7CB7_6EB7)),
        ],
    ),
    (
        208,
        48,
        &[
            (5, 822, 104, 50, (50, 0xCDAE_42E4)),
            (2, 822, 104, 50, (50, 0xCCE0_B1B3)),
            (5, 822, 72, 50, (50, 0x20EB_3B0E)),
            (2, 822, 72, 50, (50, 0xC9E9_6661)),
            (5, 822, 65, 50, (50, 0x76C7_D870)),
            (2, 822, 65, 50, (50, 0xCBB8_63AA)),
            (5, 822, 127, 50, (50, 0xAB70_4419)),
            (2, 822, 127, 50, (50, 0x9A2C_C9EB)),
        ],
    ),
    // The drums, at the amplitudes tried of each.
    (
        208,
        48,
        &[
            (6, 0, 127, 50, (50, 0x043F_18AA)),
            (7, 0, 64, 50, (50, 0x39B8_4A89)),
            (8, 0, 100, 50, (50, 0x4FC4_1C02)),
            (9, 0, 127, 50, (50, 0x523A_3359)),
        ],
    ),
    // Lengths of one to eight units at a buffer of 40 ms, a string's and a
    // drum's.
    (
        416,
        96,
        &[
            (5, 1644, 127, 1, (1, 0xBF39_0C22)),
            (5, 1644, 127, 2, (2, 0xF9CC_0593)),
            (5, 1644, 127, 3, (3, 0xA5A0_4067)),
            (5, 1644, 127, 5, (5, 0x0C72_EFA2)),
            (5, 1644, 127, 6, (6, 0xA49C_736D)),
            (5, 1644, 127, 7, (7, 0xEF65_B8E1)),
            (5, 1644, 127, 8, (8, 0x20AB_1B91)),
            (5, 1644, 127, 10, (10, 0x7D51_49C5)),
        ],
    ),
    (
        416,
        96,
        &[
            (9, 0, 127, 1, (1, 0xA886_546D)),
            (9, 0, 127, 2, (2, 0xAA30_1ABF)),
            (9, 0, 127, 3, (3, 0x6E44_0DBE)),
            (9, 0, 127, 5, (5, 0xBDB1_543E)),
            (9, 0, 127, 6, (6, 0x44A9_249F)),
            (9, 0, 127, 7, (7, 0xBF70_64BF)),
            (9, 0, 127, 8, (8, 0x049E_4E20)),
            (9, 0, 127, 10, (10, 0x03A1_2E7B)),
        ],
    ),
    // The other sample rates: the drums' phase and every clock keep time.
    (
        208,
        24,
        &[
            (6, 0, 127, 200, (200, 0xC2CD_F6E0)),
            (6, 0, 127, 100, (100, 0xC0A6_A9D5)),
            (6, 0, 127, 100, (100, 0x0B6F_0DB9)),
        ],
    ),
    (
        800,
        32,
        &[
            (9, 0, 127, 1, (1, 0x1EBD_7BFB)),
            (9, 0, 127, 3, (3, 0x545E_6D45)),
            (9, 0, 127, 5, (5, 0xA422_C3C7)),
            (9, 0, 127, 7, (7, 0x1A91_7366)),
            (9, 0, 127, 9, (10, 0x09B7_FD80)),
            (9, 0, 127, 11, (12, 0x50C5_84F0)),
            (9, 0, 127, 13, (14, 0xA864_FF19)),
            (9, 0, 127, 15, (16, 0x85C9_AFD2)),
        ],
    ),
    (432, 40, &[(9, 0, 127, 11, (11, 0x1806_0732))]),
    (336, 45, &[(9, 0, 127, 22, (22, 0x7780_7684))]),
    (448, 48, &[(9, 0, 127, 20, (20, 0x35AA_5731))]),
    (
        208,
        64,
        &[
            (6, 0, 127, 75, (75, 0x8B85_303F)),
            (6, 0, 127, 37, (38, 0x6DC1_8AFC)),
            (6, 0, 127, 37, (38, 0x413B_2C39)),
        ],
    ),
    (
        32,
        64,
        &[
            (9, 0, 127, 24, (22, 0x3B5E_CAF1)),
            (9, 0, 127, 48, (47, 0x8E21_CF04)),
            (9, 0, 127, 73, (71, 0x01A5_31CA)),
            (9, 0, 127, 97, (96, 0x08F6_E473)),
            (9, 0, 127, 122, (120, 0xF580_9EAD)),
            (9, 0, 127, 146, (144, 0x5D18_578B)),
            (9, 0, 127, 170, (169, 0x6075_BE30)),
            (9, 0, 127, 195, (193, 0x092E_2D6A)),
        ],
    ),
    (
        208,
        96,
        &[
            (9, 0, 127, 50, (50, 0x4556_FBF6)),
            (9, 0, 127, 25, (25, 0xD7F1_FE12)),
            (9, 0, 127, 25, (25, 0xA63A_3229)),
        ],
    ),
    (400, 128, &[(9, 0, 127, 4, (4, 0x381B_7030))]),
];

#[test]
fn every_note_is_the_recording_sample_for_sample() {
    for &(samples, period, notes) in RECORDED {
        let mut channel = Channel::new(samples, period);
        for (index, &(slot, step, amplitude, buffers, heard)) in notes.iter().enumerate() {
            channel.start(slot, amplitude, step, buffers);
            channel.heard.clear();
            channel.carry_on(slot, None);
            assert_eq!(
                channel.recorded(),
                heard,
                "note {index}: voice {slot} at {amplitude}, {samples} samples of {period} µs"
            );
        }
    }
}

/// What was asked of a sounding voice, one way after another.
enum Change {
    /// A smooth change: its phase step and its buffers.
    Smooth(u32, u32),
    /// A gate off, then the silent note RISC OS starts after one.
    Off,
    /// Another note: its amplitude, phase step and buffers.
    Note(u32, u32, u32),
    /// A smooth change to an amplitude of nought: a gate off first.
    Paused,
}

/// What was heard of each of three voices, where the recording holds it.
type Heard = Option<[(usize, u32); 3]>;

/// The buffers a new note was asked to last, where there was one; the buffers
/// it had sounded when it was changed, or all of them; the change; and what
/// was heard.
type Changed = (Option<u32>, Option<u32>, Option<Change>, Heard);

/// The changes recorded, in their order.
const CHANGES: [Changed; 11] = [
    (
        Some(100),
        Some(29),
        Some(Change::Smooth(977, 100)),
        Some([(129, 0x4DB8_4534), (129, 0x5956_FF49), (129, 0x7C2A_EE0E)]),
    ),
    (
        Some(100),
        Some(29),
        Some(Change::Off),
        Some([(29, 0x398E_448D), (29, 0xEA4A_6F0A), (29, 0xDF07_B2BE)]),
    ),
    (
        Some(100),
        Some(29),
        Some(Change::Note(100, 1162, 50)),
        Some([(80, 0x9A02_A50E), (80, 0x62D2_189E), (80, 0x5896_1E24)]),
    ),
    (
        Some(0x020F_FFFA),
        Some(150),
        Some(Change::Off),
        Some([(150, 0xA4E8_6163), (150, 0x8460_9C3D), (150, 0xAFBA_0159)]),
    ),
    (
        Some(5),
        None,
        None,
        Some([(5, 0x7320_3ADE), (5, 0x703E_335F), (5, 0xE467_6BFF)]),
    ),
    // Changed after its note had ended: the string goes on from where it lay.
    (
        None,
        Some(0),
        Some(Change::Smooth(822, 50)),
        Some([(50, 0xBDEF_F8DB), (50, 0xC483_0D07), (50, 0x620F_E325)]),
    ),
    // The recording moved the volume while a buffer was filling.
    (Some(100), None, None, None),
    (
        Some(100),
        Some(29),
        Some(Change::Smooth(382, 100)),
        Some([(129, 0x0204_698A), (129, 0xDE5F_9877), (129, 0xD462_21E1)]),
    ),
    (
        Some(50),
        None,
        None,
        Some([(50, 0xDA6B_BBFE), (50, 0x5557_4FF2), (50, 0x15DA_DB54)]),
    ),
    (
        Some(100),
        Some(29),
        Some(Change::Paused),
        Some([(101, 0x8FB0_0238), (101, 0x9997_24BF), (101, 0xD4FA_55FA)]),
    ),
    (
        Some(100),
        Some(29),
        Some(Change::Smooth(822, 10)),
        Some([(39, 0xD16D_28D2), (39, 0x8AC2_1BC3), (39, 0xB1A0_3115)]),
    ),
];

#[test]
fn a_note_changed_or_stopped_part_way_is_the_recording() {
    for (which, slot) in [2, 5, 8].into_iter().enumerate() {
        let mut channel = Channel::new(208, 48);
        for (index, (buffers, sounded, change, heard)) in CHANGES.iter().enumerate() {
            if let Some(buffers) = buffers {
                channel.start(slot, 127, MIDDLE_C, *buffers);
                channel.heard.clear();
                channel.carry_on(slot, *sounded);
            }
            match change {
                None => {}
                Some(Change::Smooth(step, buffers)) => {
                    channel.set(PITCH, *step);
                    channel.set(DURATION, *buffers);
                    assert!(channel.enter(slot, UPDATE));
                    channel.carry_on(slot, None);
                }
                Some(Change::Off) => {
                    assert!(!channel.enter(slot, GATE_OFF));
                    channel.set(AMPLITUDE, 0);
                    assert!(channel.enter(slot, GATE_ON));
                    channel.carry_on(slot, None);
                }
                Some(Change::Note(amplitude, step, buffers)) => {
                    channel.start(slot, *amplitude, *step, *buffers);
                    channel.carry_on(slot, None);
                }
                Some(Change::Paused) => {
                    channel.set(DURATION, 100);
                    assert!(!channel.enter(slot, GATE_OFF));
                    channel.set(AMPLITUDE, 0);
                    assert!(channel.enter(slot, UPDATE));
                    channel.carry_on(slot, None);
                }
            }
            let sounded = channel.recorded();
            if let Some(heard) = heard {
                assert_eq!(sounded, heard[which], "change {index}, voice {slot}");
            }
        }
    }
}
