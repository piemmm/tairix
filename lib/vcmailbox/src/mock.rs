//! Protocol-faithful mock firmware for host tests.
//!
//! QEMU does not model the `VideoCore`, so every consumer of this crate
//! proves its protocol handling against this mock instead of faking the
//! semantics ad hoc: it walks the request
//! tags, echoes the set-tag values, fills the get-tag responses from
//! its configured answers, and stamps the response codes — exactly what
//! a healthy firmware does. The real doorbell is the on-metal
//! acceptance item (`plans/PI.md` P7/P7b).
//!
//! Compiled only for this crate's own tests and for consumers that
//! enable the `mock-firmware` feature as a dev-dependency; it never
//! ships in a production image.

use crate::{
    FirmwareClock, MailboxError, MailboxTransport, RtcRegister, CODE_RESPONSE_OK,
    FIRMWARE_GPIO_BASE, PROPERTY_WORDS, SKIP_SETTING_TURBO, TAG_ALLOCATE, TAG_GET_CLOCK_RATE,
    TAG_GET_FIRMWARE_REVISION, TAG_GET_MAX_CLOCK_RATE, TAG_GET_MIN_CLOCK_RATE, TAG_GET_PHYSICAL_WH,
    TAG_GET_PITCH, TAG_GET_RTC_REG, TAG_NOTIFY_DISPLAY_DONE, TAG_RESPONSE_BIT, TAG_SET_CLOCK_RATE,
    TAG_SET_GPIO_STATE, TAG_SET_RTC_REG,
};

/// One clock the mock firmware runs.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct MockClock {
    /// The rate in Hz it runs at; zero while it is not running. Writable
    /// through the set-clock-rate tag, so a set-then-read round trip is
    /// faithful.
    pub hz: u32,
    /// The lowest rate it accepts; a request is clamped to the range.
    pub min_hz: u32,
    /// The highest rate it accepts.
    pub max_hz: u32,
    /// The granularity a request is rounded down to, as a firmware
    /// synthesising from a PLL does, so a consumer cannot assume it gets back
    /// exactly what it asked for.
    pub grain_hz: u32,
}

impl MockClock {
    /// A clock running at `hz`, accepting `min_hz..=max_hz` in steps of
    /// `grain_hz`.
    #[must_use]
    pub const fn new(hz: u32, min_hz: u32, max_hz: u32, grain_hz: u32) -> Self {
        Self {
            hz,
            min_hz,
            max_hz,
            grain_hz,
        }
    }
}

/// A mock firmware answering property messages with configured values.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct MockFirmware {
    /// Bus address the allocate tag answers with.
    pub fb_bus: u32,
    /// Buffer size in bytes the allocate tag answers with.
    pub fb_size: u32,
    /// Pitch in bytes the get-pitch tag answers with.
    pub fb_pitch: u32,
    /// Display width the display-size tag answers with.
    pub display_w: u32,
    /// Display height the display-size tag answers with.
    pub display_h: u32,
    /// Revision word the firmware-revision (liveness probe) tag answers
    /// with.
    pub firmware_revision: u32,
    /// Seconds the RTC counter holds. Writable through the set-register
    /// tag, so a consumer's write-then-read round trip is faithful.
    pub rtc_secs: u32,
    /// Millivolts the RTC's backup-cell voltage register answers with;
    /// zero models a board with no cell fitted.
    pub rtc_backup_mv: u32,
    /// The ARM core clock.
    pub arm: MockClock,
    /// The core clock the display engine runs from.
    pub core: MockClock,
    /// The GPU's clock.
    pub v3d: MockClock,
    /// The HDMI blocks' state-machine clock.
    pub m2mc: MockClock,
    /// The HDMI blocks' pixel-path clock.
    pub pixel_bvb: MockClock,
    /// The EMMC2 base clock, whose rate alone the firmware is asked.
    pub emmc2: MockClock,
    /// Whether the firmware was told the display engine's driver drives the
    /// display now.
    pub display_done: bool,
    /// How many expander lines the modelled firmware drives; a set-GPIO
    /// request for a line past them is answered with a non-zero status.
    pub gpio_lines: u8,
    /// The level of each expander line, bit `n` for line `n`, as the
    /// set-GPIO tag last left it.
    pub gpio_levels: u32,
    /// The code word the set-GPIO tag's answer carries: the documented
    /// response bit and eight bytes, or what a firmware that answers it
    /// otherwise leaves there (the Pi 4's leaves it zero).
    pub gpio_answer_code: u32,
    /// Whether the firmware knows the set-GPIO tag; an unknown tag is left
    /// unanswered, as the firmware ignores any tag it does not know.
    pub gpio_tag_known: bool,
}

impl MockFirmware {
    /// A healthy firmware: a 640×480×32bpp surface at `0x1000_0000`
    /// physical under the `0xC000_0000` L2-cached alias (pitch 2560),
    /// with a 1920×1080 display attached, an RTC holding
    /// 2026-01-01T00:00:00Z on a fitted backup cell, the ARM clock at its
    /// floor, the core clock at its boot rate, the GPU's clock at its floor,
    /// the HDMI state-machine clock unset (as a board booted with no monitor
    /// leaves it), the EMMC2 base clock at 100 MHz, and eight expander lines,
    /// all low.
    #[must_use]
    pub const fn healthy() -> Self {
        Self {
            fb_bus: 0xD000_0000,
            fb_size: 2560 * 480,
            fb_pitch: 2560,
            display_w: 1920,
            display_h: 1080,
            firmware_revision: 0x0123_4567,
            rtc_secs: 1_767_225_600,
            rtc_backup_mv: 3000,
            arm: MockClock::new(600_000_000, 600_000_000, 1_500_000_000, 2_000_000),
            core: MockClock::new(500_000_000, 250_000_000, 550_000_000, 1_000_000),
            v3d: MockClock::new(250_000_000, 250_000_000, 500_000_000, 1_000_000),
            m2mc: MockClock::new(0, 25_000_000, 600_000_000, 1_000_000),
            pixel_bvb: MockClock::new(75_000_000, 75_000_000, 300_000_000, 75_000_000),
            emmc2: MockClock::new(100_000_000, 0, 0, 1),
            display_done: false,
            gpio_lines: 8,
            gpio_levels: 0,
            gpio_answer_code: TAG_RESPONSE_BIT | 8,
            gpio_tag_known: true,
        }
    }

    /// Whether expander `line` is driven high.
    #[must_use]
    pub const fn gpio_high(&self, line: u8) -> bool {
        line < 32 && self.gpio_levels & (1 << line) != 0
    }

    /// Answer one property message in place, as a healthy firmware
    /// would: every tag gains its response bit, the get tags carry the
    /// configured values, and a set-register tag mutates the modelled
    /// register so a write-then-read round trip is faithful.
    pub fn respond(&mut self, message: &mut [u32; PROPERTY_WORDS]) {
        let mut at = 2;
        while at + 3 <= PROPERTY_WORDS {
            let tag = message[at];
            if tag == 0 {
                break;
            }
            let buf_words = (message[at + 1] / 4) as usize;
            let resp_len = match tag {
                TAG_ALLOCATE => {
                    message[at + 3] = self.fb_bus;
                    message[at + 4] = self.fb_size;
                    8
                }
                TAG_GET_PITCH => {
                    message[at + 3] = self.fb_pitch;
                    4
                }
                TAG_GET_PHYSICAL_WH => {
                    message[at + 3] = self.display_w;
                    message[at + 4] = self.display_h;
                    8
                }
                TAG_GET_FIRMWARE_REVISION => {
                    message[at + 3] = self.firmware_revision;
                    4
                }
                TAG_NOTIFY_DISPLAY_DONE => {
                    self.display_done = true;
                    0
                }
                // The RTC register tags echo the selector and carry the
                // value in the second word; an unmodelled selector is
                // answered zero, which is what a firmware that knows the
                // tag but not the register does.
                TAG_GET_RTC_REG => {
                    message[at + 4] = self.rtc_register(message[at + 3]);
                    8
                }
                TAG_SET_RTC_REG => {
                    self.set_rtc_register(message[at + 3], message[at + 4]);
                    8
                }
                // The clock-rate tags echo the selector and carry the rate
                // in the second word; an unmodelled clock is answered zero,
                // which is how the firmware spells "no such clock".
                TAG_GET_CLOCK_RATE | TAG_GET_MIN_CLOCK_RATE | TAG_GET_MAX_CLOCK_RATE => {
                    message[at + 4] = self.clock_rate(tag, message[at + 3]);
                    8
                }
                TAG_SET_GPIO_STATE if !self.gpio_tag_known => {
                    at += 3 + buf_words;
                    continue;
                }
                TAG_SET_GPIO_STATE => {
                    message[at + 3] = self.set_gpio(message[at + 3], message[at + 4]);
                    message[at + 2] = self.gpio_answer_code;
                    at += 3 + buf_words;
                    continue;
                }
                TAG_SET_CLOCK_RATE => {
                    // The documented request is three words; one that
                    // declares a shorter value buffer supplies no turbo word,
                    // which reads as the firmware's default of *setting*
                    // turbo.
                    let skip_turbo = buf_words >= 3 && message[at + 5] == SKIP_SETTING_TURBO;
                    message[at + 4] =
                        self.set_clock_rate(message[at + 3], message[at + 4], skip_turbo);
                    8
                }
                // Set-tags echo their request values unchanged.
                _ => message[at + 1],
            };
            message[at + 2] = TAG_RESPONSE_BIT | resp_len;
            at += 3 + buf_words;
        }
        message[1] = CODE_RESPONSE_OK;
    }

    /// The modelled value of RTC register `selector`.
    fn rtc_register(&self, selector: u32) -> u32 {
        if selector == RtcRegister::Time.as_u32() {
            self.rtc_secs
        } else if selector == RtcRegister::BackupVolts.as_u32() {
            self.rtc_backup_mv
        } else {
            0
        }
    }

    /// Store `value` into RTC register `selector`, ignoring a selector the
    /// mock does not model (as a firmware ignores an unknown register).
    fn set_rtc_register(&mut self, selector: u32, value: u32) {
        if selector == RtcRegister::Time.as_u32() {
            self.rtc_secs = value;
        } else if selector == RtcRegister::BackupVolts.as_u32() {
            self.rtc_backup_mv = value;
        }
    }

    /// Drive firmware GPIO `gpio` to `level`, answering the status word the
    /// firmware writes back: zero when it drove the line, otherwise non-zero.
    fn set_gpio(&mut self, gpio: u32, level: u32) -> u32 {
        let line = gpio.wrapping_sub(FIRMWARE_GPIO_BASE);
        if gpio < FIRMWARE_GPIO_BASE || line >= u32::from(self.gpio_lines) || line >= 32 {
            return 1;
        }
        if level != 0 {
            self.gpio_levels |= 1 << line;
        } else {
            self.gpio_levels &= !(1 << line);
        }
        0
    }

    /// The modelled clock `selector` names, if any.
    fn clock(&mut self, selector: u32) -> Option<&mut MockClock> {
        [
            (FirmwareClock::Arm, &mut self.arm),
            (FirmwareClock::Core, &mut self.core),
            (FirmwareClock::V3d, &mut self.v3d),
            (FirmwareClock::M2mc, &mut self.m2mc),
            (FirmwareClock::PixelBvb, &mut self.pixel_bvb),
            (FirmwareClock::Emmc2, &mut self.emmc2),
        ]
        .into_iter()
        .find_map(|(clock, modelled)| (clock.as_u32() == selector).then_some(modelled))
    }

    /// The modelled rate `tag` reports for clock `selector`; zero, how the
    /// firmware spells "no such clock", for one it does not model.
    fn clock_rate(&mut self, tag: u32, selector: u32) -> u32 {
        self.clock(selector).map_or(0, |clock| match tag {
            TAG_GET_MIN_CLOCK_RATE => clock.min_hz,
            TAG_GET_MAX_CLOCK_RATE => clock.max_hz,
            _ => clock.hz,
        })
    }

    /// Apply `rate_hz` to clock `selector`, returning the rate the modelled
    /// firmware actually adopted: clamped to its range and rounded down to its
    /// grain. An unmodelled clock adopts nothing and answers zero.
    ///
    /// `skip_turbo` carries the request's third word. Without it the firmware
    /// performs the turbo transition the word exists to inhibit, which takes
    /// the part to its turbo operating point whatever rate was asked for — the
    /// on-metal defect of a Pi that would not clock down. Modelling it is what
    /// lets a caller that under-declares the request fail here rather than
    /// only on real silicon.
    fn set_clock_rate(&mut self, selector: u32, rate_hz: u32, skip_turbo: bool) -> u32 {
        let Some(clock) = self.clock(selector) else {
            return 0;
        };
        let wanted = if skip_turbo { rate_hz } else { clock.max_hz };
        let clamped = wanted.clamp(clock.min_hz, clock.max_hz);
        let grain = clock.grain_hz.max(1);
        clock.hz = (clamped / grain) * grain;
        clock.hz
    }
}

impl MailboxTransport for MockFirmware {
    fn exchange(&mut self, message: &mut [u32; PROPERTY_WORDS]) -> Result<(), MailboxError> {
        self.respond(message);
        Ok(())
    }
}
