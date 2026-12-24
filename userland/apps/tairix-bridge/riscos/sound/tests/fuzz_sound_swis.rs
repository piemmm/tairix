//! Deterministic fuzz harness for the sound system: every SWI of `SoundDMA`,
//! `SoundChannels`, `SoundScheduler` and `SharedSound` with hostile registers —
//! channels, slots, offsets and reasons past their ranges, pointers into the
//! application space or anywhere, voice generators and handlers at any
//! address — the commands on hostile tails, and the routines guest code
//! reaches through headers: the channel handler's fill code and the voices'
//! fill entries.
//!
//! The invariants, checked after every call:
//!
//! * nothing panics, and every refusal is a value, a pointer off memory
//!   aborting as it does on RISC OS;
//! * the sound system still answers: the volume reads within its range and
//!   the scheduler counts its queue;
//! * the modules, re-initialised after a run, hold none of the RMA they took.

use std::sync::LazyLock;

use tairix_fuzzseed::Prng;
use tairix_riscos_filing::session::{command, modules_with, session, Session, Setup};
use tairix_riscos_kernel::memory::layout::APPLICATION;
use tairix_riscos_kernel::memory::Bits;
use tairix_riscos_kernel::module::Builtin;
use tairix_riscos_kernel::os::{Entry, Fail, Outcome, Regs, Target, Unwind};
use tairix_riscos_kernel::swi::chunk::{SHARED_SOUND, SOUND_CHANNELS, SOUND_DMA, SOUND_SCHEDULER};
use tairix_riscos_kernel::swi::os::{MODULE, READ_DYNAMIC_AREA};
use tairix_riscos_kernel::swi::sound::{CONFIGURE, INSTALL_VOICE, REMOVE_VOICE};
use tairix_riscos_kernel::swi::X;

/// FileSwitch's modules and the sound system's.
static MODULES: LazyLock<Vec<&'static Builtin>> =
    LazyLock::new(|| modules_with(&[&tairix_riscos_sound::MODULES]));

const SMOKE_RUNS: u64 = 4;
const CALLS: usize = 200;
/// The application slot's bytes.
const SLOT: u32 = 1 << 20;
/// Each chunk's SWIs, and one past them.
const CHUNKS: [(u32, u32); 4] = [
    (SOUND_DMA, 9),
    (SOUND_CHANNELS, 14),
    (SOUND_SCHEDULER, 9),
    (SHARED_SOUND, 16),
];
/// The sound modules, each re-initialised after a run in the ROM's order, so
/// the voice modules install their voices into a `SoundChannels` started again.
const TITLES: [&str; 7] = [
    "SoundDMA",
    "SoundChannels",
    "SoundScheduler",
    "WaveSynth",
    "StringLib",
    "Percussion",
    "SharedSound",
];
/// The commands' names, each given a hostile tail.
const COMMANDS: [&str; 13] = [
    "Volume",
    "Sound",
    "Tuning",
    "Voices",
    "ChannelVoice",
    "QSound",
    "Tempo",
    "Audio",
    "Speaker",
    "Stereo",
    "SoundGain",
    "Configure SoundDefault",
    "Configure SoundSystem",
];
/// `Sound_Volume` and `Sound_QFree`.
const VOLUME: u32 = SOUND_CHANNELS;
const QFREE: u32 = SOUND_SCHEDULER + 3;
/// The slots the built-in voices fill.
const BUILT_IN_VOICES: u32 = 9;
/// Where a built-in voice's name lies after its header: the header's eight
/// words and its six three-word stubs.
const BEFORE_NAME: u32 = 4 * (8 + 6 * 3);
/// A voice header's word giving its name's offset, and its fill entries'
/// offsets.
const NAME_OFFSET: u32 = 28;
const FILL_ENTRIES: [u32; 4] = [0, 4, 8, 12];

fn fresh() -> Session {
    session(&Setup {
        vdu: None,
        modules: MODULES.as_slice(),
        bytes: SLOT,
        keys: &[],
        disc: None,
    })
}

fn call(session: &mut Session, swi: u32, r: &[u32]) -> Result<Regs, Fail> {
    let mut regs = Regs::default();
    regs.r[..r.len()].copy_from_slice(r);
    session.kernel.os().perform(X | swi, &mut regs)?;
    Ok(regs)
}

/// The RMA in use, the message files MessageTrans keeps aside.
fn rma_used(session: &mut Session) -> u32 {
    let free = call(session, MODULE, &[5]).expect("described").r[3];
    let used = call(session, READ_DYNAMIC_AREA, &[1]).expect("the RMA").r[1] - free;
    let files = session.kernel.os().message_files().expect("the files");
    used - files.iter().map(|&(_, bytes)| bytes).sum::<u32>()
}

/// A hostile register: small, a reason's neighbour, an address in the slot,
/// or anything.
fn hostile(rng: &mut Prng) -> u32 {
    match rng.below(6) {
        0 => rng.next_u32() % 64,
        1 => rng.next_u32() % 0x300,
        2 => APPLICATION + rng.next_u32() % SLOT,
        3 => u32::MAX - rng.next_u32() % 4,
        4 => 0x4F54_5541,
        _ => rng.next_u32(),
    }
}

/// A command tail of hostile words.
fn tail(rng: &mut Prng) -> String {
    (0..rng.below(7))
        .map(|_| match rng.below(5) {
            0 => format!("{}", rng.next_u32() % 300),
            1 => format!("&{:X}", rng.next_u32()),
            2 => format!("-{}", rng.next_u32() % 300),
            3 => String::from(["on", "OFF", "auto", "x", "16bit", "8bit"][rng.below(6)]),
            _ => format!("{}", rng.next_u32()),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The sound system answers as it must after any call.
fn answering(session: &mut Session) {
    let volume = call(session, VOLUME, &[0]).expect("the volume read").r[0];
    assert!((1..=127).contains(&volume), "{volume}");
    let free = call(session, QFREE, &[]).expect("the queue counted").r[0].cast_signed();
    assert!((-331..=111).contains(&free), "{free}");
}

/// The header of the built-in voice in `slot`, found back from its name;
/// none where the slot holds another generator or none.
fn voice_header(session: &mut Session, slot: u32) -> Option<u32> {
    let name = call(session, INSTALL_VOICE, &[0, slot]).ok()?.r[0];
    let header = name.checked_sub(BEFORE_NAME)?;
    let offset = session
        .kernel
        .os()
        .read_word(header.wrapping_add(NAME_OFFSET))
        .ok()?;
    (header.wrapping_add(offset) == name).then_some(header)
}

/// The channel handler's fill code: its header's first word.
fn channel_fill(session: &mut Session) -> Option<u32> {
    let header = call(session, CONFIGURE, &[0; 5]).ok()?.r[3];
    session.kernel.os().read_word(header).ok()
}

/// What guest code reaches besides the SWIs, called with `registers`: the
/// channel handler's fill code, or a fill entry of a built-in voice's header,
/// which returns by popping its return address.
fn routine(session: &mut Session, rng: &mut Prng, registers: &[u32]) -> Result<(), Fail> {
    let mut regs = Regs::default();
    regs.r[..registers.len()].copy_from_slice(registers);
    if rng.below(2) == 0 {
        let Some(address) = channel_fill(session) else {
            return Ok(());
        };
        let target = Target {
            address,
            bits: Bits::Bit32,
        };
        session
            .kernel
            .os()
            .call(target, &mut regs, Entry::Supervisor)
            .map_err(Fail::Unwind)?;
    } else {
        let slot = 1 + rng.next_u32() % BUILT_IN_VOICES;
        let Some(header) = voice_header(session, slot) else {
            return Ok(());
        };
        let target = Target {
            address: header + FILL_ENTRIES[rng.below(FILL_ENTRIES.len())],
            bits: Bits::Bit32,
        };
        session
            .kernel
            .os()
            .call_stacked(target, &mut regs, Entry::Supervisor)?;
    }
    Ok(())
}

fn run(rng: &mut Prng) {
    let mut session = fresh();
    let held = rma_used(&mut session);
    for _ in 0..CALLS {
        // A command one call in eight, a routine one in nine, a SWI otherwise.
        let draw = rng.below(72);
        if draw < 9 {
            let line = format!("{} {}", COMMANDS[rng.below(COMMANDS.len())], tail(rng));
            let os = &mut session.kernel.os();
            let _ = command(os, &line);
        } else if draw < 17 {
            let registers: Vec<u32> = (0..13).map(|_| hostile(rng)).collect();
            match routine(&mut session, rng, &registers) {
                Ok(())
                | Err(Fail::Error(_) | Fail::Unwind(Unwind::Transfer | Unwind::Abort(_))) => {}
                Err(Fail::Unwind(unwind)) => panic!("a routine with {registers:X?}: {unwind:?}"),
            }
        } else {
            let (chunk, swis) = CHUNKS[rng.below(CHUNKS.len())];
            let swi = chunk + rng.next_u32() % swis;
            let registers: Vec<u32> = (0..8).map(|_| hostile(rng)).collect();
            // A pointer off memory aborts, as it does on RISC OS.
            match call(&mut session, swi, &registers) {
                Ok(_) | Err(Fail::Error(_) | Fail::Unwind(Unwind::Transfer | Unwind::Abort(_))) => {
                }
                Err(Fail::Unwind(unwind)) => panic!("{swi:#X} {registers:X?} unwound: {unwind:?}"),
            }
        }
        answering(&mut session);
    }
    for title in TITLES {
        let os = &mut session.kernel.os();
        command(os, &format!("RMReInit {title}")).expect("re-initialised");
    }
    answering(&mut session);
    assert_eq!(rma_used(&mut session), held, "the RMA they took given back");
}

#[test]
fn hostile_sound_calls_are_answered_as_values_and_give_their_rma_back() {
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "hostile_sound_calls_are_answered_as_values_and_give_their_rma_back",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let mut runs = 0u64;
    loop {
        match deadline {
            Some(_) if !tairix_fuzzseed::within_budget(deadline) => break,
            None if runs >= SMOKE_RUNS => break,
            _ => {}
        }
        run(&mut rng);
        runs += 1;
    }
}

#[test]
fn re_initialising_the_sound_modules_holds_what_they_held() {
    let mut session = fresh();
    let held = rma_used(&mut session);
    for title in TITLES {
        let os = &mut session.kernel.os();
        command(os, &format!("RMReInit {title}")).expect("re-initialised");
    }
    assert_eq!(rma_used(&mut session), held);
    answering(&mut session);
}

/// Which of the first twelve slots hold a voice.
fn filled(session: &mut Session) -> Vec<bool> {
    (1..=12)
        .map(|slot| call(session, SOUND_CHANNELS + 3, &[2, slot]).is_ok_and(|regs| regs.r[2] != 0))
        .collect()
}

#[test]
fn soundchannels_started_again_has_lost_its_voices_as_recorded() {
    let mut session = fresh();
    assert_eq!(
        filled(&mut session),
        [[true; 9].as_slice(), &[false; 3]].concat()
    );
    for (title, voices) in [("SoundChannels", 0), ("WaveSynth", 1), ("SoundDMA", 1)] {
        let os = &mut session.kernel.os();
        command(os, &format!("RMReInit {title}")).expect("re-initialised");
        let expected: Vec<bool> = (0..12).map(|slot| slot < voices).collect();
        assert_eq!(filled(&mut session), expected, "after {title}");
    }
}

#[test]
fn a_voice_asked_to_fill_no_channel_writes_nothing() {
    let mut session = fresh();
    let header = voice_header(&mut session, 1).expect("WaveSynth's voice");
    let mut regs = Regs::default();
    regs.r[9..13].copy_from_slice(&[APPLICATION, APPLICATION + 0x100, 0, APPLICATION]);
    let target = Target {
        address: header,
        bits: Bits::Bit32,
    };
    session
        .kernel
        .os()
        .call_stacked(target, &mut regs, Entry::Supervisor)
        .expect("returned");
    answering(&mut session);
}

#[test]
fn the_channel_handler_filling_from_the_top_of_memory_wraps_its_channels() {
    let mut session = fresh();
    let address = channel_fill(&mut session).expect("the fill code");
    let mut regs = Regs::default();
    regs.r[10..13].copy_from_slice(&[u32::MAX, 8, u32::MAX]);
    let target = Target {
        address,
        bits: Bits::Bit32,
    };
    let filled = session
        .kernel
        .os()
        .call(target, &mut regs, Entry::Supervisor);
    assert!(
        matches!(filled, Ok(_) | Err(Unwind::Transfer)),
        "{filled:?}"
    );
    answering(&mut session);
}

/// The text at `address`, to its terminator.
fn text_at(session: &mut Session, address: u32) -> String {
    let (bytes, _) = session
        .kernel
        .os()
        .read_until(address, 64, |b| b == 0)
        .expect("a text");
    String::from_utf8(bytes).expect("ASCII")
}

#[test]
fn a_full_voice_table_and_an_empty_slot_each_say_why() {
    let mut session = fresh();
    let generator = voice_header(&mut session, 1).expect("WaveSynth's voice");
    let refused = (0..32)
        .map(|_| call(&mut session, INSTALL_VOICE, &[1, 0, generator, 0]).expect("answered"))
        .find(|regs| regs.r[1] == 0)
        .expect("the table fills");
    assert_eq!(
        text_at(&mut session, refused.r[2]),
        "Every voice slot is taken"
    );
    let removed = call(&mut session, REMOVE_VOICE, &[0, 32]).expect("removed");
    let empty = call(&mut session, REMOVE_VOICE, &[0, 32]).expect("answered");
    assert_ne!(removed.r[0], empty.r[0]);
    assert_eq!(text_at(&mut session, empty.r[0]), "(no voice)");
}

/// A channel handler that works in Supervisor mode, interrupts enabled
/// where `enabling`, for longer than the host's word, as handlers doing
/// lengthy work do, so the clock's interrupt comes inside it: R3's words
/// count its depth, the depth it found on entry where that was not none, and
/// its calls.
const fn working_handler(enabling: bool) -> [u32; 23] {
    [
        0xE92D_4000, // STMFD R13!, {R14}
        0xE59F_304C, // LDR R3, the counters' address
        0xE593_4000, // LDR R4, [R3]
        0xE284_5001, // ADD R5, R4, #1
        0xE583_5000, // STR R5, [R3]
        0xE354_0000, // CMP R4, #0
        0x1583_4004, // STRNE R4, [R3, #4]
        0xE593_6008, // LDR R6, [R3, #8]
        0xE286_6001, // ADD R6, R6, #1
        0xE583_6008, // STR R6, [R3, #8]
        0xE10F_0000, // MRS R0, CPSR
        if enabling {
            0xE3C0_109F // BIC R1, R0, #&9F: the mode and I cleared
        } else {
            0xE3C0_101F // BIC R1, R0, #&1F: the mode cleared
        },
        0xE381_1013, // ORR R1, R1, #&13: Supervisor mode
        0xE121_F001, // MSR CPSR_c, R1
        0xE3A0_2809, // MOV R2, #&90000
        0xE252_2001, // SUBS R2, R2, #1
        0x1AFF_FFFD, // BNE back to the SUBS
        0xE121_F000, // MSR CPSR_c, R0
        0xE593_4000, // LDR R4, [R3]
        0xE244_4001, // SUB R4, R4, #1
        0xE583_4000, // STR R4, [R3]
        0xE8BD_8000, // LDMFD R13!, {PC}
        COUNTERS,
    ]
}
/// Where the handler's block, code and counters are, and where a program
/// spins.
const HANDLER_BLOCK: u32 = APPLICATION + 0x8000;
const HANDLER_CODE: u32 = HANDLER_BLOCK + 0x100;
const COUNTERS: u32 = APPLICATION + 0xA000;
const SPINNING: u32 = APPLICATION + 0xB000;

/// The counters after buffers fell due for two centiseconds over a program
/// spinning, [`working_handler`] filling them.
fn fills_with(enabling: bool) -> [u32; 3] {
    let mut session = fresh();
    {
        let mut os = session.kernel.os();
        os.write_words(HANDLER_BLOCK, &[HANDLER_CODE])
            .expect("the block");
        os.write_words(HANDLER_CODE, &working_handler(enabling))
            .expect("the code");
        os.write_words(COUNTERS, &[0; 3]).expect("the counters");
        os.write_words(SPINNING, &[0xEAFF_FFFE]).expect("B .");
    }
    call(&mut session, CONFIGURE, &[1, 0, 0, HANDLER_BLOCK, 0]).expect("configured");
    let entered = session
        .kernel
        .os()
        .enter_application(Bits::Bit32, SPINNING, |_| {});
    assert!(
        matches!(entered, Fail::Unwind(Unwind::Transfer)),
        "{entered:?}"
    );
    session.pass_time(2);
    assert_eq!(session.run(1 << 23), Outcome::Budget);
    answering(&mut session);
    let mut counters = [0; 3];
    session
        .kernel
        .os()
        .read_words(COUNTERS, &mut counters)
        .expect("read");
    counters
}

#[test]
fn a_buffer_whose_handler_enables_interrupts_is_not_filled_again_inside_its_fill() {
    let [depth, nested, calls] = fills_with(true);
    assert!(calls >= 1, "the handler was called");
    assert_eq!(nested, 0, "and never inside itself");
    assert_eq!(depth, 0);
    assert_eq!(
        calls,
        fills_with(false)[2],
        "the buffers due each filled once, as with interrupts left disabled"
    );
}
