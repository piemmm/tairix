//! Reset in its three forms, the sideways ROM protocol, language entry and
//! BRK.
//!
//! A power-on reset is recognised on the Model B by the System VIA's
//! interrupt enables reading clear, since BREAK does not reset that chip, and
//! on the Electron by the ULA's power-on bit; a BREAK with CTRL held, or one
//! *FX200 has asked to clear memory, is a hard reset. Power-on and hard
//! resets clear memory and restore every setting; a soft one keeps memory,
//! TIME, *TV, the user flag and the printer's ignored character.

use super::ws::{os, page2, page_d, var, vdu, vector};
use super::{keyboard, Model};
use super::{page, svia, Held, VECTOR_DEFAULTS};
use crate::machine::bbc::keyboard::Key;
use crate::machine::electron::{irq as ula_irq, sheila as ula};
use crate::machine::via::reg;
use crate::machine::SIDEWAYS_BASE;
use crate::rom::asm::{abs, byte, hi, imm, lo, zp, Acc, Addr, Asm, RTS};
use crate::rom::os::{header, rom_type, service};

/// The page the OS's high-water mark starts from.
const OSHWM_START: u8 = 0x0E;
/// The settings every reset restores after the vectors and the five
/// addresses at &236, which together fill &200 to &27F.
const SETTINGS: usize = 64;
const SETTINGS_START: u16 = 0x0240;
const _: () = assert!(SETTINGS_START as usize + SETTINGS == var::COUNTRY as usize);
const ADDRESSES: usize = 5;
const _: () = assert!(
    2 * (VECTOR_DEFAULTS.len() + ADDRESSES) + SETTINGS == (var::COUNTRY - vector::USER) as usize
);
/// The settings from &280 only a hard reset restores.
const HARD_SETTINGS: u8 = 15;
// The Electron's start-up options follow them.
const _: () = assert!(var::STARTUP_OPTIONS == var::COUNTRY + HARD_SETTINGS as u16);
/// An RTI, what an NMI finds at &D00 until a filing system claims it.
const RTI: u8 = 0x40;
/// *FX200's request that BREAK clear memory.
const BREAK_CLEARS: u8 = 0x02;
/// The startup option inverting SHIFT-BREAK.
const BOOT_INVERTED: u8 = 0x08;
// The boot shifts SHIFT's status bit down onto it.
const _: () = assert!(
    keyboard::shift_held(Model::ModelB) >= BOOT_INVERTED
        && keyboard::shift_held(Model::Electron) >= BOOT_INVERTED
);
/// The keyboard buffer code for the BREAK key, whose soft key runs after any
/// reset.
const BREAK_KEY_CODE: u8 = 0xCA;

pub fn emit(a: &mut Asm, model: Model) {
    reset(a, model);
    clear_memory(a);
    rom_scan(a, model);
    service_call(a, model);
    boot_and_enter(a, model);
    enter_language(a, model);
    error_text(a);
    defaults(a, model);
}

/// The settings from &280 a hard reset restores: the Electron's start-up
/// option byte with them, since it has no links to read it from.
const fn hard_settings(model: Model) -> u8 {
    match model {
        Model::ModelB => HARD_SETTINGS,
        Model::Electron => HARD_SETTINGS + 1,
    }
}

fn reset(a: &mut Asm, model: Model) {
    a.here("reset");
    a.lda(imm(RTI));
    a.sta(abs(page_d::NMI));
    a.sei();
    a.cld();
    a.ldx(imm(0xFF));
    a.txs();
    match model {
        Model::ModelB => {
            // The System VIA keeps its enables through BREAK.
            a.lda(abs(svia(reg::IER)));
            a.asl(Acc);
            a.ldx(imm(1));
            a.tay();
            a.beq("reset_typed");
        }
        Model::Electron => {
            // Set only by power coming on; this read clears it.
            a.lda(abs(ula::STATUS));
            a.and(imm(ula_irq::POWER_ON));
            a.ldx(imm(1));
            a.tay();
            a.bne("reset_typed");
        }
    }
    a.ldx(imm(Key::CTRL.number()));
    a.jsr("key_down");
    a.bmi("reset_hard");
    a.lda(abs(var::BREAK_EFFECT));
    a.and(imm(BREAK_CLEARS));
    a.bne("reset_hard");
    a.ldx(imm(0));
    a.beq("reset_typed");
    a.here("reset_hard");
    a.ldx(imm(2));
    a.here("reset_typed");
    a.txa();
    a.beq("reset_kept");
    a.jsr("clear_memory");
    a.here("reset_kept");
    // Every reset restores the vectors and the settings up to &27F; a hard
    // one restores the rest of the page too.
    a.ldy(imm(lo(var::COUNTRY - vector::USER - 1)));
    a.here("reset_vectors");
    a.lda(abs("vector_defaults").y());
    a.sta(abs(vector::USER).y());
    a.dey();
    a.bpl("reset_vectors");
    a.txa();
    a.beq("reset_settings_done");
    a.ldy(imm(hard_settings(model) - 1));
    a.here("reset_hard_settings");
    a.lda(abs("hard_defaults").y());
    a.sta(abs(var::COUNTRY).y());
    a.dey();
    a.bpl("reset_hard_settings");
    a.here("reset_settings_done");
    a.stx(abs(var::LAST_BREAK));
    a.jsr("hardware_init");
    let filled = page2::filled(model);
    a.ldx(imm(byte(usize::from(0x0300 - filled - 1))));
    a.lda(imm(0xFF));
    a.here("reset_filled");
    a.sta(abs(filled).x());
    a.dex();
    a.bpl("reset_filled");
    if model == Model::Electron {
        a.lda(imm(0));
        a.sta(abs(page2::ELECTRON.adc_last));
        a.sta(abs(page2::ELECTRON.first_repeat));
        for (at, value) in (keyboard::ELECTRON_SCAN..).zip(keyboard::ELECTRON_SCAN_RESET) {
            a.lda(imm(value));
            a.sta(abs(at));
        }
    }
    a.jsr("rom_scan");
    a.jsr("buffers_flush_all");
    a.jsr("cfs_init");
    a.jsr("sound_init");
    a.jsr("vdu_init");
    a.lda(imm(BREAK_KEY_CODE));
    a.ldx(imm(0));
    a.jsr("buffer_insert");
    a.cli();
    a.clc();
    a.jsr("break_intercept");
    a.jsr("print_banner");
    a.sec();
    a.jsr("break_intercept");
    a.jmp("boot_and_enter");
    a.whole(|a| banner(a, model));
}

/// The BREAK intercept *FX247 sets, and the machine's name.
fn banner(a: &mut Asm, model: Model) {
    // *FX247–249's code, if it is a JMP, is called before the banner with C
    // clear and after it with C set.
    a.here("break_intercept");
    a.lda(abs(var::BREAK_INTERCEPT));
    a.eor(imm(0x4C));
    a.bne("break_intercept_none");
    a.jmp(abs(var::BREAK_INTERCEPT));
    a.here("break_intercept_none");
    a.rts();

    // The machine's name, unless *FX215 has turned it off; after a hard reset
    // the Model B's memory too, and the bell. The Model B's backspace is the
    // original's.
    a.here("print_banner");
    a.bit(abs(var::STARTUP));
    a.bpl(RTS);
    let (name, memory) = match model {
        Model::ModelB => ("\nOpenMOS Micro ", "32K\x07"),
        Model::Electron => ("\nOpenMOS Electron", "\x07"),
    };
    a.call_with_text("print_inline", &[name]);
    a.lda(abs(var::LAST_BREAK));
    a.beq("print_banner_soft");
    a.call_with_text("print_inline", &[memory]);
    a.here("print_banner_soft");
    if model == Model::ModelB {
        a.lda(imm(0x08));
        a.jsr("oswrch");
    }
    a.here("osnewl_twice");
    a.jsr("osnewl");
    a.jmp("osnewl");
}

/// Zero every page of RAM but the stack, keeping X; then put back the NMI's
/// RTI and set the soft keys out empty.
fn clear_memory(a: &mut Asm) {
    a.here("clear_memory");
    a.lda(imm(0));
    a.tay();
    a.here("clear_low_pages");
    a.sta(abs(0x0000).y());
    a.sta(abs(0x0200).y());
    a.sta(abs(0x0300).y());
    a.iny();
    a.bne("clear_low_pages");
    a.lda(imm(0x04));
    a.sta(zp(0x01));
    a.lda(imm(0));
    a.here("clear_pages");
    a.sta(zp(0x00).ind_y());
    a.iny();
    a.bne("clear_pages");
    a.inc(zp(0x01));
    a.bit(zp(0x01));
    a.bpl("clear_pages");
    a.lda(imm(RTI));
    a.sta(abs(page_d::NMI));
    a.jmp("key_reset");
}

/// Build the ROM type table: a ROM is one whose copyright pointer finds
/// "\0(C)" and whose image no higher slot holds; BASIC is the highest with no
/// service entry. Then the ROMs' workspace claims.
fn rom_scan(a: &mut Asm, model: Model) {
    let p2 = page2::layout(model);
    a.here("rom_scan");
    a.lda(imm(0xFF));
    a.sta(abs(var::BASIC_ROM));
    a.ldx(imm(15));
    a.here("rom_scan_next");
    page(a, model, Held::X);
    a.ldy(abs(header::COPYRIGHT));
    a.ldx(imm(0));
    a.here("rom_scan_copyright");
    a.lda(abs(SIDEWAYS_BASE).y());
    a.cmp(abs("copyright_signature").x());
    a.bne("rom_scan_none");
    a.iny();
    a.inx();
    a.cpx(imm(4));
    a.bne("rom_scan_copyright");
    a.jsr("rom_twin");
    a.bcc("rom_scan_none");
    a.ldx(zp(os::ROM));
    a.lda(abs(header::TYPE));
    a.sta(abs(p2.rom_types).x());
    a.bmi("rom_scan_done");
    a.ldy(abs(var::BASIC_ROM));
    a.bpl("rom_scan_done");
    a.stx(abs(var::BASIC_ROM));
    a.bmi("rom_scan_done");
    a.here("rom_scan_none");
    a.ldx(zp(os::ROM));
    a.lda(imm(0));
    a.sta(abs(p2.rom_types).x());
    a.here("rom_scan_done");
    a.dex();
    a.bpl("rom_scan_next");
    // Then absolute and private workspace above &0E00, the high-water mark
    // after.
    a.lda(imm(service::ABSOLUTE_WORKSPACE));
    a.ldy(imm(OSHWM_START));
    a.jsr("service_call");
    a.lda(imm(service::PRIVATE_WORKSPACE));
    a.jsr("service_call");
    a.sty(abs(var::PRIMARY_OSHWM));
    a.sty(abs(var::OSHWM));
    a.rts();
    a.later(|a| {
        a.here("copyright_signature");
        a.bytes(b"\0(C)");
    });
}

/// C clear if a higher slot holds the paged ROM's image, which is then not
/// counted: as MOS 1.20 and Electron OS 1.00 are observed to, two images are
/// the same where their first &400 bytes and as many more as the higher
/// slot's number agree, whether or not that slot is counted itself. The
/// slots are switched at the paging register alone, &F4 keeping this ROM's
/// number, so each byte costs a few cycles where every reset of an Electron
/// compares its two copies of BASIC. The paged ROM is kept; X and Y are
/// lost.
pub(super) fn emit_twin(a: &mut Asm, model: Model) {
    use crate::machine::bbc::sheila::ROMSEL;
    use crate::machine::electron::FREE_ROM;
    const POINTER: u16 = os::RFS_POINTER;
    // One of the keyboard's and BASIC's numbers may only be left for another
    // of 8–15, and any may be left from 12.
    let page_x = |a: &mut Asm| match model {
        Model::ModelB => a.stx(abs(ROMSEL)),
        Model::Electron => {
            a.lda(imm(FREE_ROM));
            a.sta(abs(ula::PAGING));
            a.stx(abs(ula::PAGING));
        }
    };
    let page_back = |a: &mut Asm| match model {
        Model::ModelB => {
            a.lda(zp(os::ROM));
            a.sta(abs(ROMSEL));
        }
        Model::Electron => {
            a.lda(imm(FREE_ROM));
            a.sta(abs(ula::PAGING));
            a.lda(zp(os::ROM));
            a.sta(abs(ula::PAGING));
        }
    };
    a.here("rom_twin");
    a.ldx(zp(os::ROM));
    a.ldy(imm(0));
    a.here("rom_twin_next");
    a.inx();
    a.cpx(imm(16));
    a.bcs(RTS);
    // Compared from the last byte down, the pointer &400 above the slot.
    a.stx(zp(POINTER));
    a.lda(imm(hi(SIDEWAYS_BASE + 0x400)));
    a.sta(zp(POINTER + 1));
    a.here("rom_twin_byte");
    a.lda(zp(POINTER));
    a.bne("rom_twin_low");
    a.dec(zp(POINTER + 1));
    a.here("rom_twin_low");
    a.dec(zp(POINTER));
    a.bit(zp(POINTER + 1));
    a.bpl("rom_twin_found");
    page_x(a);
    a.lda(zp(POINTER).ind_y());
    a.pha();
    page_back(a);
    a.pla();
    a.cmp(zp(POINTER).ind_y());
    a.beq("rom_twin_byte");
    a.bne("rom_twin_next");
    a.here("rom_twin_found");
    a.clc();
    a.rts();
}

/// Offer service call A, with Y its parameter, to each ROM with a service
/// entry from 15 down until one claims it by returning A zero. Returns A
/// and X zero if claimed and &FF if not, as MOS 1.20 does, Y as the ROMs
/// leave it; the ROM paged in is kept.
fn service_call(a: &mut Asm, model: Model) {
    let p2 = page2::layout(model);
    a.here("service_call");
    a.tax();
    a.lda(zp(os::ROM));
    a.pha();
    a.txa();
    a.ldx(imm(15));
    a.here("service_next");
    a.pha();
    // A ROM's type has its top bit set for a service entry.
    a.lda(abs(p2.rom_types).x());
    a.bpl("service_skip");
    page(a, model, Held::X);
    a.pla();
    a.jsr(header::SERVICE);
    a.tax();
    a.beq("service_done");
    a.ldx(zp(os::ROM));
    a.pha();
    a.here("service_skip");
    a.pla();
    a.dex();
    a.bpl("service_next");
    // X is zero from a claim, or &FF from the last ROM.
    a.here("service_done");
    a.pla();
    page(a, model, Held::A);
    a.txa();
    a.rts();
}

/// Offer the boot, which a filing system ROM takes; unclaimed, SHIFT-BREAK
/// runs !BOOT from the ROM filing system. Then enter the language.
fn boot_and_enter(a: &mut Asm, model: Model) {
    let p2 = page2::layout(model);
    a.here("boot_and_enter");
    // The boot reads SHIFT from the keyboard status, recording SHIFT and
    // CTRL there as the original OSes do, with the tick held off.
    a.php();
    a.sei();
    a.jsr("keyboard_status");
    a.plp();
    a.lda(abs(var::KEYBOARD_STATUS));
    for _ in BOOT_INVERTED.trailing_zeros()..keyboard::shift_held(model).trailing_zeros() {
        a.lsr(Acc);
    }
    a.eor(abs(var::STARTUP_OPTIONS));
    a.and(imm(BOOT_INVERTED));
    // Y is zero to boot.
    a.tay();
    a.lda(imm(service::AUTO_BOOT));
    a.jsr("service_call");
    a.beq("boot_done");
    a.tya();
    a.bne("boot_done");
    a.jsr("boot_from_rom");
    a.here("boot_done");
    a.lda(abs(var::LAST_BREAK));
    a.beq("enter_kept_language");
    a.ldx(imm(15));
    a.here("find_language");
    a.lda(abs(p2.rom_types).x());
    a.and(imm(rom_type::LANGUAGE));
    a.bne("enter_found_language");
    a.dex();
    a.bpl("find_language");
    a.error(0, b"Language?");
    a.here("enter_found_language");
    a.stx(abs(var::LANGUAGE));
    a.here("enter_kept_language");
    a.ldx(abs(var::LANGUAGE));
    a.fall_into("enter_language");
}

/// OSBYTE 142's work: page in language ROM X, print its title, and enter it
/// with A = 1. MOS 1.20 enters it with interrupts disabled, for the language
/// to enable them, so a language that never does fails here as it would
/// there.
fn enter_language(a: &mut Asm, model: Model) {
    a.here("enter_language");
    a.stx(abs(var::LANGUAGE));
    page(a, model, Held::X);
    // The error pointer left at the language's copyright, so REPORT before
    // any error gives it, as MOS 1.20 does.
    a.lda(abs(header::COPYRIGHT));
    a.sta(zp(os::ERROR));
    a.lda(imm(hi(SIDEWAYS_BASE)));
    a.sta(zp(os::ERROR + 1));
    a.ldy(imm(0));
    a.here("enter_title");
    a.lda(abs(header::TITLE).y());
    a.beq("enter_titled");
    a.jsr("oswrch");
    a.iny();
    a.bne("enter_title");
    a.here("enter_titled");
    a.jsr("osnewl_twice");
    a.ldx(imm(0xFF));
    a.txs();
    // The Electron's OS is not observed against its original, so it keeps
    // the interrupts its entry had enabled.
    if model == Model::Electron {
        a.cli();
    } else {
        a.sei();
    }
    a.lda(imm(1));
    a.jmp(abs(header::LANGUAGE));
}

/// The last error's message.
fn error_text(a: &mut Asm) {
    a.here("error_text");
    a.ldy(imm(1));
    a.here("error_text_next");
    a.lda(zp(os::ERROR).ind_y());
    a.beq(RTS);
    a.jsr("oswrch");
    a.iny();
    a.bne("error_text_next");
    a.rts();
}

/// BRKV's default: with no language to take it, an error's message is
/// printed and the machine stops with the cursor after it, as MOS 1.20's
/// does.
pub(super) fn brk_default(a: &mut Asm) {
    a.here("brk_default");
    a.jsr("error_text");
    let halt = a.here_local();
    a.jmp(halt);
}

/// Where MOS 1.20 keeps the vectors' defaults, which software copies to page
/// 2 itself.
pub(super) const VECTOR_DEFAULTS_AT: u16 = 0xD940;

/// The Model B's `vector_defaults` at MOS 1.20's address.
pub(super) fn pin_vector_defaults(a: &mut Asm) {
    a.pin(VECTOR_DEFAULTS_AT, |a| vector_defaults(a, Model::ModelB));
}

/// Where MOS 1.20's reset entry lies: software reads its address from &FFFC
/// to know the OS by.
pub(super) const ENTRY: u16 = 0xD9CD;

/// The Model B's reset entry at MOS 1.20's address.
pub(super) fn pin_entry(a: &mut Asm) {
    a.pin(ENTRY, |a| a.jmp("reset"));
}

/// The vectors' defaults, then the OSBYTE settings to &27F, every reset
/// restores.
fn vector_defaults(a: &mut Asm, model: Model) {
    let p2 = page2::layout(model);
    a.here("vector_defaults");
    for (routine, address) in VECTOR_DEFAULTS {
        match model {
            Model::ModelB => a.word(address),
            Model::Electron => a.word(routine),
        }
    }
    // &236: the addresses of the variables, the extended vectors, the ROM
    // table, the keyboard table and the VDU variables.
    let addresses: [Addr; ADDRESSES] = [
        var::BASE.into(),
        page_d::EXTENDED_VECTORS.into(),
        p2.rom_types.into(),
        super::keyboard::key_table(),
        vdu::GRAPHICS_WINDOW.into(),
    ];
    for address in addresses {
        a.word(address);
    }
    a.bytes(&settings(model));
}

/// The Electron's `vector_defaults` wherever they fit, and on either model
/// `hard_defaults`, &280 on, which hard resets alone restore.
fn defaults(a: &mut Asm, model: Model) {
    if model == Model::Electron {
        a.later(|a| vector_defaults(a, Model::Electron));
    }
    a.later(move |a| {
        a.here("hard_defaults");
        a.bytes(&hard(model));
    });
}

/// The OSBYTE settings from &240 every reset restores.
fn settings(model: Model) -> [u8; SETTINGS] {
    let mut settings: [u8; SETTINGS] = [
        // &240: CFS timeout, input, keyboard semaphore, OSHWMs, RS423 mode,
        // fonts, CFS/RFS, the ULA copies, BRK ROM, BASIC, ADC channel,
        // highest channel, conversion type, RS423 use.
        0x00,
        0x00,
        0x00,
        OSHWM_START,
        OSHWM_START,
        0x01,
        0x00,
        0x00,
        0x00,
        0x00,
        0x00,
        0xFF,
        0x04,
        0x04,
        0x00,
        0xFF,
        // &250: 6850 control, flash count and durations, repeat delay and
        // period, EXEC and SPOOL, BREAK effect, Econet, keyboard status,
        // handshake extent, suppression, cassette/RS423, Econet calls.
        0x56,
        0x19,
        0x19,
        0x19,
        0x32,
        0x08,
        0x00,
        0x00,
        0x00,
        0x00,
        0x20,
        0x09,
        0x00,
        0x00,
        0x00,
        0x00,
        // &260: Econet OSWRCH, speech, sound, the BELL, startup options,
        // soft key length, paged lines, VDU queue, TAB, ESCAPE, the input
        // code zones.
        0x00,
        0x50,
        0x00,
        0x03,
        0x90,
        0x64,
        0x06,
        0x81,
        0x00,
        0x00,
        0x00,
        0x09,
        0x1B,
        0x01,
        0xD0,
        0xE0,
        // &270: the last input zone, the function key zones, ESCAPE action
        // and effects, the IRQ masks, Tube, speech, output streams, cursor
        // editing.
        0xF0,
        0x01,
        0x80,
        0x90,
        0x00,
        0x00,
        0x00,
        0xFF,
        0xFF,
        0xFF,
        0x00,
        0x00,
        0x00,
        0x00,
        0x00,
        0x00,
    ];
    if model == Model::Electron {
        for (variable, value) in [
            // The keyboard is scanned every tick while this is set.
            (var::KEYBOARD_SEMAPHORE, 0xFF),
            (var::ULA_ENABLES, ula_irq::RTC | ula_irq::DISPLAY_END),
            // CAPS LOCK on, FUNC, SHIFT and CTRL up.
            (var::KEYBOARD_STATUS, 0x00),
            (var::EXTERNAL_SOUND, 0x00),
            // No RS423 or 6850 of its own; &E7 as Electron OS 1.00 leaves it,
            // and &E9 its soft key pointer, at the soft keys' start.
            (var::RS423_MODE, 0x00),
            (var::ACIA_CONTROL, 0x00),
            (var::USER_VIA_MASK, 0x3B),
            (page2::ELECTRON.soft_key_pointer, keyboard::KEY_EMPTY),
            // FUNC with a letter types its keyword, as FUNC with a digit its
            // soft key.
            (var::KEY_ZONES + 1, 0x01),
            (var::KEY_ZONES + 2, 0x01),
        ] {
            settings[usize::from(variable - SETTINGS_START)] = value;
        }
    }
    settings
}

/// The settings from &280 a hard reset alone restores: country, user flag,
/// serial ULA, timer switch, soft key consistency, printer, printer ignore,
/// BREAK intercept, two spare, language, last BREAK and RAM; on the Electron,
/// `&FE07`'s copy in the serial ULA's place, the counter listening to the
/// cassette, mode 0, the motor off and the light dark, and the start-up
/// options after them.
fn hard(model: Model) -> alloc::vec::Vec<u8> {
    const HARD: [u8; HARD_SETTINGS as usize] = [
        0x00, 0x00, 0x64, 0x05, 0x00, 0x01, 0x0A, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80,
    ];
    let mut hard = HARD.to_vec();
    if model == Model::Electron {
        for variable in [var::ULA_CONTROL_COPY, var::PRINTER, var::RAM] {
            hard[usize::from(variable - var::COUNTRY)] = 0x00;
        }
        hard.push(0xFF);
    }
    hard
}
