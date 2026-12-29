//! `SoundChannels` 1.43 (PRM 4, the Sound system): the channel handler, its
//! voices and their slots, each channel's control block, the volume-scaled
//! tables, tuning and pitch, and the calls that make a sound, as RISC OS
//! 5.30 answers them.
//!
//! What a guest reads lives in guest memory in its documented layout: the
//! channel handler's header, the eight control blocks, the log-scale and
//! linear-to-log tables. The voice table, whose format RISC OS leaves
//! undefined, is the module's own.

use alloc::vec::Vec;

use tairix_riscos_kernel::memory::Bits;
use tairix_riscos_kernel::module::{Asked, Builtin, Command, Refused, Services, Swis};
use tairix_riscos_kernel::msgtrans::Own;
use tairix_riscos_kernel::os::{len32, Fail, Os, Regs, Unwind, World};
use tairix_riscos_kernel::service;
use tairix_riscos_kernel::service::sound::{AUTO_OFF, AUTO_ON};
use tairix_riscos_kernel::swi::{chunk, sound, X};

use crate::command::{number, words};
use crate::config;
use crate::log::{self, FULL_VOLUME, LIN_TO_LOG_SHIFT, LOG_SCALE_ENTRIES, TABLES_LEN};
use crate::low_half;
use crate::messages::{self, BAD_CHANNEL, BAD_PARAMETERS, BAD_VOICE, BAD_VOICE_INDEX};
use crate::pitch::{self, Pitched};
use crate::voice::{entry, flag, Fill, Generator};
use crate::{dma, voices};

/// Its SWIs, in their chunk's order.
const NAMES: &[&str] = &[
    "Volume",
    "SoundLog",
    "LogScale",
    "InstallVoice",
    "RemoveVoice",
    "AttachVoice",
    "ControlPacked",
    "Tuning",
    "Pitch",
    "Control",
    "AttachNamedVoice",
    "ReadControlBlock",
    "WriteControlBlock",
];

/// The channels.
pub(crate) const CHANNELS: u32 = 8;
/// The voice slots.
const SLOTS: u32 = 32;
/// A control block's bytes.
pub(crate) const SCCB_BYTES: u32 = 256;
/// The last offset `Sound_ReadControlBlock` reads at.
const LAST_READ: u32 = 254;
/// The last offset `Sound_WriteControlBlock` writes at.
const LAST_WRITE: u32 = 254;
/// `Sound_Tuning`'s reason for automatic tuning: "AUTO".
const AUTO: u32 = 0x4F54_5541;
/// A duration that never ends: what a BBC duration of 255 becomes.
const FOREVER: u32 = 0x7FFF_FFFF;
/// The BBC duration of an endless sound.
const BBC_FOREVER: u32 = 0xFF;
/// The CMOS byte holding the default speaker, volume and channel 1's voice.
const SOUND_DEFAULT: u8 = 0x94;

/// The workspace's parts, by offset: the channel handler's header, the
/// control blocks, then the two tables.
mod layout {
    use super::{CHANNELS, SCCB_BYTES};
    use crate::log::TABLES_BYTES;

    /// The channel handler's header: fill code, overrun fix-up, the
    /// linear-to-log table, the log-scale table.
    pub(super) const HEADER: u32 = 0;
    /// The control blocks.
    pub(super) const SCCBS: u32 = 16;
    /// The log-scale table, then the linear-to-log table.
    pub(super) const TABLES: u32 = SCCBS + CHANNELS * SCCB_BYTES;
    /// What `Sound_RemoveVoice` points at for an empty slot.
    pub(super) const NO_VOICE: u32 = TABLES + TABLES_BYTES;
    /// What an install into a full table points at.
    pub(super) const NO_FREE_VOICE: u32 = NO_VOICE + TEXT_ROOM;
    /// Room for each text, its terminator included.
    pub(super) const TEXT_ROOM: u32 = 32;
    /// The whole.
    pub(super) const BYTES: u32 = NO_FREE_VOICE + TEXT_ROOM;
}

/// The routines: the channel handler's fill code and overrun fix-up.
const FILL_ROUTINE: usize = 0;
const OVERRUN_ROUTINE: usize = 1;

/// `SoundChannels`.
pub(crate) static SOUND_CHANNELS: Builtin = Builtin {
    title: "SoundChannels",
    help_name: None,
    help_suffix: None,
    bridge: false,
    swis: Some(Swis {
        chunk: chunk::SOUND_CHANNELS,
        prefix: "Sound",
        names: NAMES,
        handler: perform,
    }),
    services: Some(Services {
        numbers: &[service::SOUND],
        handler: on_service,
    }),
    commands: &[
        Command::new(
            "ChannelVoice",
            (2, 2),
            "*ChannelVoice attaches a voice, by its number or its name, to a sound channel.",
            Some("Syntax: *ChannelVoice <channel> <voice index>|<voice name>"),
            channel_voice,
        ),
        Command::configure(
            "SoundDefault",
            "SoundDefault <speaker> <volume> <voice>",
            sound_default,
        ),
        Command::new(
            "Sound",
            (4, 4),
            "*Sound makes a sound on a channel at once.",
            Some("Syntax: *Sound <channel> <amplitude> <pitch> <duration>"),
            make_sound,
        ),
        Command::new(
            "Tuning",
            (1, 2),
            "*Tuning moves the sound system's tuning by 1/4096ths of an octave, 0 restoring the default, or turns automatic tuning on or off.",
            Some("Syntax: *Tuning <change> | auto on|off"),
            tuning_command,
        ),
        Command::new(
            "Voices",
            (0, 0),
            "*Voices lists the installed voices and the channels each is attached to.",
            Some("Syntax: *Voices"),
            list_voices,
        ),
        Command::new(
            "Volume",
            (1, 1),
            "*Volume sets the sound system's overall volume, 1 to 127.",
            Some("Syntax: *Volume <1-127>"),
            volume_command,
        ),
    ],
    init: Some(init),
    finalise: Some(finalise),
    start: None,
    routines: &[fill_routine, overrun_routine],
    leaves_frames: false,
    vectors: &[],
    resources: &[],
    code: None,
};

/// A voice in a slot.
#[derive(Clone, Copy)]
struct Voice {
    generator: Generator,
    /// Its header's address.
    address: u32,
    /// Its name in the local language: a block of the module's.
    local: u32,
}

/// What the module keeps.
pub(crate) struct Channels {
    workspace: u32,
    volume: u8,
    tuning: u16,
    automatic: bool,
    voices: [Option<Voice>; SLOTS as usize],
    own: Own,
}

fn own(world: &mut World) -> Option<&mut Own> {
    world.extension::<Channels>().map(|state| &mut state.own)
}

/// The error `error` raises, in the sound system's words.
fn raise(os: &mut Os<'_>, error: tairix_riscos_kernel::error::Error) -> Fail {
    os.own_error(own, error, &[])
}

/// The module's state read through `read`, or what it gives without one.
fn read<T>(os: &mut Os<'_>, read: impl FnOnce(&Channels) -> T) -> Option<T> {
    os.extension::<Channels>().map(|state| read(state))
}

/// The module's state changed through `change`.
fn change<T>(os: &mut Os<'_>, change: impl FnOnce(&mut Channels) -> T) -> Option<T> {
    os.extension::<Channels>().map(change)
}

/// The workspace, or the error of a module with none.
fn workspace(os: &mut Os<'_>) -> Result<u32, Fail> {
    read(os, |state| state.workspace).ok_or_else(|| os.no_memory())
}

/// Channel `channel`'s control block, from 1.
fn sccb(workspace: u32, channel: u32) -> u32 {
    workspace + layout::SCCBS + (channel - 1) * SCCB_BYTES
}

/// The channel handler's header, while the module is live: what `SoundDMA`
/// recognises as its own.
pub(crate) fn header(os: &mut Os<'_>) -> Option<u32> {
    read(os, |state| state.workspace + layout::HEADER)
}

/// The system's volume, which the voices scale by.
pub(crate) fn system_volume(os: &mut Os<'_>) -> u8 {
    read(os, |state| state.volume).unwrap_or(FULL_VOLUME)
}

/// The volume the configured default gives: three bits, 18 a step from 1.
const fn default_volume(cmos: u8) -> u8 {
    ((cmos >> 4) & 7) * 18 + 1
}

/// The voice the configured default attaches to channel 1.
const fn default_voice(cmos: u8) -> u8 {
    (cmos & 0xF) + 1
}

fn init(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let workspace = os.rma_claim(layout::BYTES + messages::FILE.room())?;
    os.write_word(regs.r[12], workspace)?;
    os.fill(workspace, layout::BYTES, 0)?;
    let own = messages::FILE.place(os, workspace + layout::BYTES)?;
    let defaults = os.read_cmos(SOUND_DEFAULT)?;
    let volume = default_volume(defaults);
    let config = dma::config(os);
    let fill = os
        .routine_of(&SOUND_CHANNELS, FILL_ROUTINE)
        .ok_or_else(|| os.no_memory())?;
    let overrun = os
        .routine_of(&SOUND_CHANNELS, OVERRUN_ROUTINE)
        .ok_or_else(|| os.no_memory())?;
    let tables = workspace + layout::TABLES;
    os.write_words(
        workspace + layout::HEADER,
        &[fill, overrun, tables + u32::from(LOG_SCALE_ENTRIES), tables],
    )?;
    os.write_bytes(sccb(workspace, 1) + 1, &[default_voice(defaults)])?;
    os.hold_extension(Channels {
        workspace,
        volume,
        tuning: config.rate().tuning,
        automatic: true,
        voices: [None; SLOTS as usize],
        own,
    })?;
    write_tables(os, volume)?;
    let room = usize::try_from(layout::TEXT_ROOM - 1).unwrap_or(0);
    for (token, at) in [
        ("NoVoice", layout::NO_VOICE),
        ("NoFreeVoice", layout::NO_FREE_VOICE),
    ] {
        let text = os.own_text(self::own, token, &[])?;
        let shown = &text[..text.len().min(room)];
        os.write_bytes(workspace + at, shown)?;
        // An RMA block holds whatever it held before.
        os.write_byte(workspace + at + len32(shown.len()), 0)?;
    }
    register(os, workspace + layout::HEADER)?;
    crate::issue_sound(os, &[service::sound::CHANNELS_STARTING])
}

fn finalise(os: &mut Os<'_>, _regs: &mut Regs) -> Result<(), Fail> {
    crate::issue_sound(os, &[service::sound::CHANNELS_DYING])?;
    if let Some(header) = header(os) {
        dma::forget_channel_handler(os, header);
    }
    let locals: Vec<u32> = read(os, |state| {
        state
            .voices
            .iter()
            .flatten()
            .map(|voice| voice.local)
            .collect()
    })
    .unwrap_or_default();
    for local in locals {
        free_quietly(os, local);
    }
    os.close_own(own)?;
    os.release_extension::<Channels>();
    Ok(())
}

/// `block`, a block of the module's, given back; one RISC OS refuses is
/// left where it is.
fn free_quietly(os: &mut Os<'_>, block: u32) {
    if block != 0 {
        let _ = os.rma_free(block);
    }
}

/// The channel handler at `header` registered with `SoundDMA`.
fn register(os: &mut Os<'_>, header: u32) -> Result<(), Fail> {
    let mut regs = Regs::default();
    regs.r[3] = header;
    tairix_riscos_kernel::os::quietly(os.perform(X | sound::CONFIGURE, &mut regs))
        .map_err(Fail::Unwind)
}

fn on_service(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Unwind> {
    match regs.r[0] {
        service::sound::DMA_STARTING => {
            if let Some(header) = header(os) {
                tairix_riscos_kernel::os::quietly(register(os, header))?;
            }
        }
        service::sound::CONFIG_CHANGING => retune(os),
        _ => {}
    }
    Ok(())
}

/// The tuning brought to the sample rate, while automatic tuning keeps it.
fn retune(os: &mut Os<'_>) {
    let tuning = dma::config(os).rate().tuning;
    change(os, |state| {
        if state.automatic {
            state.tuning = tuning;
        }
    });
}

/// The two tables written at `volume`.
fn write_tables(os: &mut Os<'_>, volume: u8) -> Result<(), Fail> {
    let workspace = workspace(os)?;
    let mut tables =
        tairix_util::fallible::boxed_array::<u8, TABLES_LEN>(0).ok_or_else(|| os.no_memory())?;
    log::tables(volume, &mut tables);
    os.write_bytes(workspace + layout::TABLES, tables.as_slice())
}

fn perform(os: &mut Os<'_>, offset: u32, regs: &mut Regs) -> Result<(), Fail> {
    match offset {
        0 => volume(os, regs),
        1 => sound_log(os, regs),
        2 => log_scale(os, regs),
        3 => install_voice(os, regs),
        4 => remove_voice(os, regs),
        5 => attach_voice(os, regs),
        6 => control_packed(os, regs),
        7 => tuning(os, regs),
        8 => pitch_swi(os, regs),
        9 => control(os, regs),
        10 => attach_named_voice(os, regs),
        11 => read_control_block(os, regs),
        12 => write_control_block(os, regs),
        _ => Err(os.no_such_swi(chunk::SOUND_CHANNELS + offset)),
    }
}

/// `Sound_Volume`: R0's low seven bits the volume, none of them reading it.
fn volume(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let wanted = (regs.r[0] & 0x7F) as u8;
    let previous = read(os, |state| state.volume).ok_or_else(|| os.no_memory())?;
    if wanted != 0 && wanted != previous {
        change(os, |state| state.volume = wanted);
        write_tables(os, wanted)?;
    }
    regs.r[0] = u32::from(previous);
    Ok(())
}

/// `Sound_SoundLog`: R0's linear value as the guest's table holds it.
fn sound_log(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let workspace = workspace(os)?;
    let index = regs.r[0] >> LIN_TO_LOG_SHIFT;
    let entry = workspace + layout::TABLES + u32::from(LOG_SCALE_ENTRIES) + index;
    regs.r[0] = u32::from(os.read_byte(entry)?);
    Ok(())
}

/// `Sound_LogScale`: R0's logarithm scaled as the guest's table holds it.
fn log_scale(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let workspace = workspace(os)?;
    regs.r[0] = u32::from(os.read_byte(workspace + layout::TABLES + (regs.r[0] & 0xFF))?);
    Ok(())
}

/// The name of the voice whose header is at `generator`.
fn name_of(os: &mut Os<'_>, generator: u32) -> Result<u32, Fail> {
    let offset = os.read_word(generator.wrapping_add(entry::NAME))?;
    Ok(generator.wrapping_add(offset))
}

/// The first empty slot, from 1.
fn free_slot(os: &mut Os<'_>) -> Option<u32> {
    read(os, |state| state.voices.iter().position(Option::is_none))
        .flatten()
        .map(|index| len32(index) + 1)
}

/// The slot the generator whose header is at `address` is in, from 1.
pub(crate) fn slot_of(os: &mut Os<'_>, address: u32) -> Option<u32> {
    read(os, |state| {
        state
            .voices
            .iter()
            .position(|voice| voice.is_some_and(|voice| voice.address == address))
    })
    .flatten()
    .map(|index| len32(index) + 1)
}

/// The voice in `slot`, from 1.
fn voice_in(os: &mut Os<'_>, slot: u32) -> Option<Voice> {
    let index = usize::try_from(slot.checked_sub(1)?).ok()?;
    read(os, |state| state.voices.get(index).copied().flatten()).flatten()
}

/// The generator at `address` as `SoundChannels` calls it: a built-in
/// voice's Rust, or the guest's code under `bits`.
fn generator_at(os: &mut Os<'_>, address: u32, bits: Bits) -> Generator {
    voices::builtin_at(os, address).map_or(Generator::Guest { address, bits }, Generator::Builtin)
}

/// `generator` installed at `slot` (0 the first empty), its local name
/// `local` (0 its own): the slot, or the text that says why not.
fn install(
    os: &mut Os<'_>,
    generator: u32,
    slot: u32,
    local: u32,
) -> Result<Result<u32, u32>, Fail> {
    let slot = if slot == 0 {
        match free_slot(os) {
            Some(slot) => slot,
            None => return Ok(Err(no_free_text(os)?)),
        }
    } else {
        slot
    };
    if !(1..=SLOTS).contains(&slot) {
        return Err(raise(os, BAD_VOICE_INDEX));
    }
    if let Some(voice) = voice_in(os, slot) {
        return Ok(Err(name_of(os, voice.address)?));
    }
    let name = if local == 0 {
        name_of(os, generator)?
    } else {
        local
    };
    let (text, _) = os.read_until(name, 255, |b| b < b' ')?;
    let block = os.rma_claim_with(&[text.as_slice(), &[0]].concat())?;
    let bits = os.caller_bits();
    let generator = Voice {
        generator: generator_at(os, generator, bits),
        address: generator,
        local: block,
    };
    let index = (slot - 1) as usize;
    change(os, |state| state.voices[index] = Some(generator));
    Ok(Ok(slot))
}

/// The text a full voice table gives, in the module's words.
fn no_free_text(os: &mut Os<'_>) -> Result<u32, Fail> {
    let workspace = workspace(os)?;
    Ok(workspace + layout::NO_FREE_VOICE)
}

/// The text an empty slot gives, in the module's words.
fn no_voice_text(os: &mut Os<'_>) -> Result<u32, Fail> {
    let workspace = workspace(os)?;
    Ok(workspace + layout::NO_VOICE)
}

/// `Sound_InstallVoice`: by R0, a generator installed, a slot's names read,
/// or a local name changed.
fn install_voice(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    match regs.r[0] {
        0 => {
            if regs.r[1] == 0 {
                regs.r[1] = free_slot(os).unwrap_or(0);
                return Ok(());
            }
            if !(1..=SLOTS).contains(&regs.r[1]) {
                return Err(raise(os, BAD_VOICE_INDEX));
            }
            regs.r[0] = match voice_in(os, regs.r[1]) {
                Some(voice) => name_of(os, voice.address)?,
                None => 0,
            };
        }
        1 => match install(os, regs.r[2], regs.r[1], regs.r[3])? {
            Ok(slot) => regs.r[1] = slot,
            Err(text) => [regs.r[1], regs.r[2]] = [0, text],
        },
        2 => {
            if !(1..=SLOTS).contains(&regs.r[1]) {
                return Err(raise(os, BAD_VOICE_INDEX));
            }
            [regs.r[2], regs.r[3]] = match voice_in(os, regs.r[1]) {
                Some(voice) => [name_of(os, voice.address)?, voice.local],
                None => [0, 0],
            };
        }
        3 => rename(os, regs.r[1], regs.r[3])?,
        generator => match install(os, generator, regs.r[1], 0)? {
            Ok(slot) => {
                regs.r[0] = 0;
                regs.r[1] = slot;
            }
            Err(text) => [regs.r[0], regs.r[1]] = [text, 0],
        },
    }
    Ok(())
}

/// The local name of the voice in `slot` made `name`'s text.
fn rename(os: &mut Os<'_>, slot: u32, name: u32) -> Result<(), Fail> {
    if !(1..=SLOTS).contains(&slot) {
        return Err(raise(os, BAD_VOICE_INDEX));
    }
    let Some(voice) = voice_in(os, slot) else {
        return Ok(());
    };
    let (text, _) = os.read_until(name, 255, |b| b < b' ')?;
    let block = os.rma_claim_with(&[text.as_slice(), &[0]].concat())?;
    free_quietly(os, voice.local);
    let index = (slot - 1) as usize;
    change(os, |state| {
        if let Some(voice) = state.voices[index].as_mut() {
            voice.local = block;
        }
    });
    Ok(())
}

/// `Sound_RemoveVoice`: R1's voice removed, R0 its name.
fn remove_voice(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let slot = regs.r[1];
    if !(1..=SLOTS).contains(&slot) {
        return Err(raise(os, BAD_VOICE_INDEX));
    }
    match voice_in(os, slot) {
        Some(voice) => {
            regs.r[0] = name_of(os, voice.address)?;
            free_quietly(os, voice.local);
            change(os, |state| state.voices[(slot - 1) as usize] = None);
        }
        None => regs.r[0] = no_voice_text(os)?,
    }
    Ok(())
}

/// The slot channel `channel` has attached, from its control block.
fn attached(os: &mut Os<'_>, channel: u32) -> Result<u32, Fail> {
    let workspace = workspace(os)?;
    Ok(u32::from(os.read_byte(sccb(workspace, channel) + 1)?))
}

/// `slot`'s voice attached to `channel`, the one before let go of: the
/// slot before, or the refusal of a voice that will not take it. The new
/// voice starts silent, what the channel was sounding or about to dropped.
fn attach(os: &mut Os<'_>, channel: u32, slot: u32) -> Result<u32, Fail> {
    let workspace = workspace(os)?;
    let block = sccb(workspace, channel);
    let previous = attached(os, channel)?;
    if let Some(voice) = voice_in(os, previous) {
        voice.generator.free(os, channel - 1)?;
    }
    os.write_byte(block + 1, 0)?;
    if let Some(voice) = voice_in(os, slot) {
        if !voice.generator.instantiate(os, channel - 1)? {
            return Err(raise(os, BAD_VOICE));
        }
        os.write_byte(block + 3, flag::STOPPED)?;
    }
    let slot = u8::try_from(slot).map_err(|_| raise(os, BAD_VOICE))?;
    os.write_byte(block + 1, slot)?;
    Ok(previous)
}

/// `Sound_AttachVoice`: R1's slot attached to R0's channel, R1 the slot
/// before; a slot there is none of leaves the channel with no voice.
fn attach_voice(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let channel = regs.r[0];
    if !(1..=CHANNELS).contains(&channel) {
        return Err(raise(os, BAD_CHANNEL));
    }
    if regs.r[1] > SLOTS {
        regs.r[1] = 0;
        attach(os, channel, 0)?;
        return Err(raise(os, BAD_VOICE));
    }
    regs.r[1] = attach(os, channel, regs.r[1])?;
    Ok(())
}

/// The slot of the voice named `name`, exactly.
fn slot_named(os: &mut Os<'_>, name: &[u8]) -> Result<Option<u32>, Fail> {
    let installed: Vec<(u32, u32)> = read(os, |state| {
        state
            .voices
            .iter()
            .enumerate()
            .filter_map(|(index, voice)| voice.map(|voice| (len32(index) + 1, voice.address)))
            .collect()
    })
    .unwrap_or_default();
    for (slot, address) in installed {
        let at = name_of(os, address)?;
        let (text, _) = os.read_until(at, 255, |b| b < b' ')?;
        if text == name {
            return Ok(Some(slot));
        }
    }
    Ok(None)
}

/// `Sound_AttachNamedVoice`: the voice R1 names attached to R0's channel.
fn attach_named_voice(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let channel = regs.r[0];
    if !(1..=CHANNELS).contains(&channel) {
        return Err(raise(os, BAD_CHANNEL));
    }
    let (name, _) = os.read_until(regs.r[1], 255, |b| b < b' ')?;
    let slot = slot_named(os, &name)?.ok_or_else(|| raise(os, BAD_VOICE))?;
    attach(os, channel, slot)?;
    Ok(())
}

/// The amplitude, gate and flags R1 of `Sound_Control` asks for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Amplitude {
    level: u8,
    flags: u8,
}

/// The loudness of the BBC's quietest amplitude, and what each of its fifteen
/// steps adds.
const BBC_QUIETEST: u8 = 67;
const BBC_STEP: u8 = 4;

/// `Sound_Control`'s R1 read, as RISC OS 5.30 reads its low half: none where
/// it is no amplitude. The BBC's −15 to −1 are read by their low four bits,
/// anywhere in the last 256.
const fn amplitude(r1: u32) -> Option<Amplitude> {
    let half = low_half(r1);
    let [low, _] = half.to_le_bytes();
    let (level, gate) = match half {
        0 | 0x100..=0x17F => (low, flag::KILL),
        0x180..=0x1FF => (low & 0x7F, flag::INITIALISE),
        0xFF00.. => (
            BBC_QUIETEST + BBC_STEP * (low.wrapping_neg() & 0xF),
            flag::KILL,
        ),
        _ => return None,
    };
    let quiet = if level == 0 { flag::QUIET } else { 0 };
    Some(Amplitude {
        level,
        flags: gate | quiet,
    })
}

/// `value`'s low 32 bits, as a parameter is passed in a register: a
/// negative one as its two's complement.
const fn low_word(value: i64) -> u32 {
    let [b0, b1, b2, b3, ..] = value.to_le_bytes();
    u32::from_le_bytes([b0, b1, b2, b3])
}

/// The increment R2 of `Sound_Control` asks for under `tuning`.
const fn increment(r2: u32, tuning: u16) -> u16 {
    if r2 < 0x100 {
        low_half(pitch::worked_out(pitch::from_bbc(r2.to_le_bytes()[0]), tuning) >> 16)
    } else if r2 < pitch::DIRECT {
        match pitch::increment(r2, tuning) {
            Pitched::Increment(increment) | Pitched::Overflowed(increment) => {
                low_half(increment >> 16)
            }
            Pitched::Kept => low_half(r2),
        }
    } else {
        low_half(r2)
    }
}

/// `Sound_Control`: channel R0's amplitude, pitch and duration set, its
/// gate opened, changed smoothly or closed; an unknown channel or amplitude
/// ignored.
fn control(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let channel = regs.r[0];
    if !(1..=CHANNELS).contains(&channel) {
        return Ok(());
    }
    let Some(asked) = amplitude(regs.r[1]) else {
        return Ok(());
    };
    let Some((workspace, tuning, automatic)) =
        read(os, |state| (state.workspace, state.tuning, state.automatic))
    else {
        return Ok(());
    };
    let block = sccb(workspace, channel);
    let flags = os.read_byte(block + 3)?;
    os.write_byte(block, asked.level)?;
    os.write_byte(block + 3, (flags & 0x1F) | asked.flags)?;
    let pitch = os.read_word(block + 4)?;
    os.write_word(
        block + 4,
        (pitch & 0xFFFF_0000) | u32::from(increment(regs.r[2], tuning)),
    )?;
    let units = regs.r[3];
    if units != 0 {
        let buffers = if units == BBC_FOREVER {
            FOREVER
        } else {
            config::buffers(units, dma::config(os).duration_step(automatic))
        };
        os.write_word(block + 12, buffers)?;
    }
    dma::wake(os);
    Ok(())
}

/// `Sound_ControlPacked`: `Sound_Control` with its four values packed two
/// to a register.
fn control_packed(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let mut unpacked = Regs::default();
    unpacked.r[..4].copy_from_slice(&[
        regs.r[0] & 0xFFFF,
        regs.r[0] >> 16,
        regs.r[1] & 0xFFFF,
        regs.r[1] >> 16,
    ]);
    control(os, &mut unpacked)
}

/// `Sound_Tuning`: the tuning set or read, or automatic tuning turned on,
/// off or read.
fn tuning(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let (tuning, automatic) =
        read(os, |state| (state.tuning, state.automatic)).ok_or_else(|| os.no_memory())?;
    if regs.r[0] == AUTO {
        let before = if automatic { AUTO_ON } else { AUTO_OFF };
        let after = match regs.r[1] {
            AUTO_OFF => AUTO_OFF,
            AUTO_ON => AUTO_ON,
            _ => before,
        };
        regs.r[0] = after;
        regs.r[1] = before;
        if after != before {
            change(os, |state| state.automatic = after == AUTO_ON);
            if after == AUTO_ON {
                retune(os);
            }
            let mut notice = Regs::default();
            notice.r[..3].copy_from_slice(&[service::sound::AUTO_TUNING, service::SOUND, after]);
            os.service(&mut notice)?;
        }
        return Ok(());
    }
    if regs.r[0] != 0 && !automatic {
        let set = (regs.r[0] & 0xFFFF) as u16;
        change(os, |state| state.tuning = set);
    }
    regs.r[0] = u32::from(tuning);
    Ok(())
}

/// `Sound_Pitch`: R0's pitch as the increment it plays at.
fn pitch_swi(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let tuning = read(os, |state| state.tuning).ok_or_else(|| os.no_memory())?;
    match pitch::increment(regs.r[0], tuning) {
        Pitched::Increment(increment) => regs.r[0] = increment,
        Pitched::Kept => {}
        Pitched::Overflowed(increment) => return Err(Fail::Error(increment)),
    }
    Ok(())
}

/// A word of a control block as an ARMv4 core loads it: the aligned word,
/// rotated to the byte asked for.
fn rotated_word(os: &mut Os<'_>, address: u32) -> Result<u32, Fail> {
    let word = os.read_word(address & !3)?;
    Ok(word.rotate_right(8 * (address & 3)))
}

/// `Sound_ReadControlBlock`: the word at R1 of channel R0's block, R0
/// nought where either is out of range.
fn read_control_block(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let (channel, offset) = (regs.r[0], regs.r[1]);
    if !(1..=CHANNELS).contains(&channel) || offset > LAST_READ {
        regs.r[0] = 0;
        return Ok(());
    }
    let workspace = workspace(os)?;
    regs.r[2] = rotated_word(os, sccb(workspace, channel) + offset)?;
    Ok(())
}

/// `Sound_WriteControlBlock`: R2 stored at R1 of channel R0's block as an
/// ARMv4 core stores it, R2 the word before.
fn write_control_block(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let (channel, offset) = (regs.r[0], regs.r[1]);
    if !(1..=CHANNELS).contains(&channel) || offset > LAST_WRITE {
        regs.r[0] = 0;
        return Ok(());
    }
    let workspace = workspace(os)?;
    let address = sccb(workspace, channel) + offset;
    let before = rotated_word(os, address)?;
    os.write_word(address & !3, regs.r[2])?;
    regs.r[2] = before;
    dma::wake(os);
    Ok(())
}

/// Whether any of the first `channels` channels sounds or has a change
/// pending, so the next buffer cannot be skipped.
pub(crate) fn sounding(os: &mut Os<'_>, channels: u8) -> bool {
    let Some(workspace) = read(os, |state| state.workspace) else {
        return false;
    };
    (1..=u32::from(channels)).any(|channel| {
        os.read_byte(sccb(workspace, channel) + 3)
            .is_ok_and(|flags| flags != 0)
    })
}

/// The channel handler's fill code, as `SoundDMA` calls it: R4 the buffer's
/// length, R6 the configuration word, R8 the period, R10 to R12 the
/// buffer, each channel filled by its voice or silenced.
///
/// # Errors
///
/// What a voice meets.
pub(crate) fn fill(os: &mut Os<'_>, regs: &Regs) -> Result<(), Fail> {
    let workspace = workspace(os)?;
    let channels = regs.r[11].clamp(1, CHANNELS);
    for channel in 1..=channels {
        let block = sccb(workspace, channel);
        let word = os.read_word(block)?;
        let [_, slot, _, flags] = word.to_le_bytes();
        let call = |entry| Fill {
            entry,
            config: regs.r[6],
            channel: channel - 1,
            period: regs.r[8],
            sccb: block,
            end: regs.r[10],
            step: channels,
            start: regs.r[12].wrapping_add(channel - 1),
        };
        let voice = voice_in(os, u32::from(slot));
        let next = match (voice, flags) {
            (_, 0) => {
                silence(os, &call(entry::FILL))?;
                continue;
            }
            (None, _) => {
                silence(os, &call(entry::FILL))?;
                0
            }
            (Some(voice), _) if flags & flag::QUIET != 0 => {
                let returned = voice.generator.fill(os, &call(entry::GATE_OFF))?;
                (flags & !flag::QUIET) | returned
            }
            (Some(voice), _) if flags & flag::KILL != 0 => {
                voice.generator.fill(os, &call(entry::GATE_ON))?
            }
            (Some(voice), _) if flags & flag::INITIALISE != 0 => {
                voice.generator.fill(os, &call(entry::UPDATE))?
            }
            (Some(voice), _) if flags & (flag::ACTIVE | flag::FILL) != 0 => {
                voice.generator.fill(os, &call(entry::FILL))?
            }
            (Some(_), _) => {
                silence(os, &call(entry::FILL))?;
                flags.saturating_sub(1) & flag::FLUSH
            }
        };
        os.write_byte(block + 3, next)?;
    }
    Ok(())
}

/// The channel `fill` names silenced for the buffer.
fn silence(os: &mut Os<'_>, fill: &Fill) -> Result<(), Fail> {
    let quiet = [0; config::BUFFER_BYTES as usize];
    let samples = voices::samples(fill).min(quiet.len());
    voices::write(os, fill, &quiet[..samples])
}

/// The fill code's entry, for guest code that calls it through the
/// header.
fn fill_routine(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    fill(os, regs)
}

/// The overrun fix-up, which RISC OS no longer calls: it does nothing.
#[expect(clippy::unnecessary_wraps, reason = "a routine's signature")]
fn overrun_routine(_os: &mut Os<'_>, _regs: &mut Regs) -> Result<(), Fail> {
    Ok(())
}

/// `*ChannelVoice`: a voice, by number or name, attached to a channel.
fn channel_voice(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let words = words(os, regs.r[0], 2)?;
    let channel = words
        .first()
        .and_then(|word| number(word))
        .ok_or_else(|| raise(os, BAD_PARAMETERS))?;
    let channel = u32::try_from(channel)
        .ok()
        .filter(|channel| (1..=CHANNELS).contains(channel));
    let channel = channel.ok_or_else(|| raise(os, BAD_CHANNEL))?;
    let voice = words.get(1).cloned().unwrap_or_default();
    let slot = match number(&voice) {
        Some(slot) => u32::try_from(slot).ok().filter(|&slot| slot <= SLOTS),
        None => slot_named(os, &voice)?,
    };
    let slot = slot.ok_or_else(|| raise(os, BAD_VOICE))?;
    attach(os, channel, slot)?;
    Ok(())
}

/// `*Sound`: a sound made at once.
fn make_sound(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let words = words(os, regs.r[0], 4)?;
    let mut values = [0u32; 4];
    for (slot, word) in values.iter_mut().zip(&words) {
        let value = number(word).ok_or_else(|| raise(os, BAD_PARAMETERS))?;
        *slot = low_word(value);
    }
    if !(1..=CHANNELS).contains(&values[0]) {
        return Err(raise(os, BAD_CHANNEL));
    }
    let mut control_regs = Regs::default();
    control_regs.r[..4].copy_from_slice(&values);
    control(os, &mut control_regs)
}

/// The most a `*Tuning` change moves the tuning.
const MOST_TUNING_CHANGE: i64 = 16_383;

/// `*Tuning`: the tuning moved, restored, or automatic tuning turned on or
/// off.
fn tuning_command(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let words = words(os, regs.r[0], 2)?;
    let mut tuning_regs = Regs::default();
    match words.as_slice() {
        [auto, state] if auto.eq_ignore_ascii_case(b"auto") => {
            tuning_regs.r[0] = AUTO;
            tuning_regs.r[1] = if state.eq_ignore_ascii_case(b"on") {
                AUTO_ON
            } else if state.eq_ignore_ascii_case(b"off") {
                AUTO_OFF
            } else {
                return Err(raise(os, BAD_PARAMETERS));
            };
            tuning(os, &mut tuning_regs)
        }
        [change] => {
            let change = number(change)
                .filter(|change| change.abs() <= MOST_TUNING_CHANGE)
                .ok_or_else(|| raise(os, BAD_PARAMETERS))?;
            let current = read(os, |state| state.tuning).ok_or_else(|| os.no_memory())?;
            let wanted = if change == 0 {
                config::DEFAULT_TUNING
            } else {
                low_half(low_word(i64::from(current) + change))
            };
            tuning_regs.r[0] = u32::from(wanted);
            tuning(os, &mut tuning_regs)
        }
        _ => Err(raise(os, BAD_PARAMETERS)),
    }
}

/// `*Voices`: each voice, the channels attached to it and its slot.
fn list_voices(os: &mut Os<'_>, _regs: &mut Regs) -> Result<(), Fail> {
    let heading = os.own_text(own, "VoicesHeading", &[])?;
    os.write_line(&heading)?;
    let mut attached_slots = [0u32; CHANNELS as usize];
    for (channel, slot) in (1..=CHANNELS).zip(attached_slots.iter_mut()) {
        *slot = attached(os, channel)?;
    }
    for slot in 1..=SLOTS {
        let Some(voice) = voice_in(os, slot) else {
            continue;
        };
        let mut line = Vec::new();
        for (channel, &on) in (1u8..).zip(&attached_slots) {
            line.push(if on == slot { b'0' + channel } else { b' ' });
        }
        let number = alloc::format!("{slot:>4}   ");
        line.extend_from_slice(number.as_bytes());
        let at = name_of(os, voice.address)?;
        let (name, _) = os.read_until(at, 255, |b| b < b' ')?;
        line.extend_from_slice(&name);
        os.write_line(&line)?;
    }
    let map = os.own_text(own, "VoicesMap", &[])?;
    os.write_line(&map)
}

/// `*Volume`: the overall volume set.
fn volume_command(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let words = words(os, regs.r[0], 1)?;
    let wanted = words
        .first()
        .and_then(|word| number(word))
        .and_then(|volume| u32::try_from(volume).ok())
        .filter(|volume| (1..=u32::from(FULL_VOLUME)).contains(volume))
        .ok_or_else(|| raise(os, BAD_PARAMETERS))?;
    let mut volume_regs = Regs::default();
    volume_regs.r[0] = wanted;
    volume(os, &mut volume_regs)
}

/// The most each field of `*Configure SoundDefault` takes.
const MOST_SPEAKER: u8 = 2;
const MOST_DEFAULT_VOLUME: u8 = 7;
const MOST_DEFAULT_VOICE: u8 = 16;

/// `*Configure SoundDefault`: the configured speaker, volume and channel
/// 1's voice.
fn sound_default(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    match Asked::of(regs.r[0]) {
        Asked::Syntax => os.write_line(b"SoundDefault <speaker> <volume> <voice>"),
        Asked::Status => {
            let cmos = os.read_cmos(SOUND_DEFAULT)?;
            let value = alloc::format!("{} {} {}", cmos >> 7, (cmos >> 4) & 7, default_voice(cmos));
            os.write_status(b"SoundDefault", value.as_bytes(), b"\n\r")
        }
        Asked::Set(tail) => {
            let words = words(os, tail, 3)?;
            if words.len() < 3 {
                return Err(Refused::NumberNeeded.fail());
            }
            let mut fields = [0u8; 3];
            for (field, word) in fields.iter_mut().zip(&words) {
                let value = number(word).ok_or(Refused::NumberNeeded.fail())?;
                *field = u8::try_from(value).map_err(|_| Refused::TooBig.fail())?;
            }
            let [speaker, volume, voice] = fields;
            if !(0..=MOST_SPEAKER).contains(&speaker)
                || !(0..=MOST_DEFAULT_VOLUME).contains(&volume)
                || !(1..=MOST_DEFAULT_VOICE).contains(&voice)
            {
                return Err(Refused::TooBig.fail());
            }
            let cmos = (u8::from(speaker != 0) << 7) | (volume << 4) | (voice - 1);
            os.write_cmos(SOUND_DEFAULT, cmos)
        }
    }
}

#[cfg(test)]
mod tests;
