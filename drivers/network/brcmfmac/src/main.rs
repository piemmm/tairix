//! The `Run` binary of the CYW43455/CYW43456 radio driver, autoloaded into
//! user space by `devmgr` for the radio's SDIO card.
//!
//! It maps the region the card's host shares, reads the card's identity,
//! brings the radio up on the firmware its bundle carries, and serves the
//! radio's frames and control, woken by the card's interrupt. On the host it
//! is an inert stub.

#![cfg_attr(freestanding, no_std)]
#![cfg_attr(freestanding, no_main)]
#![deny(missing_docs)]

#[cfg(freestanding)]
mod program {
    extern crate alloc;

    use alloc::vec::Vec;

    use tairix_abi::driver::firmware::FirmwarePin;
    use tairix_abi::driver::net::Net as _;
    use tairix_abi::driver::sdio::{
        decode_facts_reply, decode_status, decode_transfer_reply, IoBatch, IoOp, ReadBytes,
        SdioRequest, SDIO_BUFFER_LEN, SDIO_CARD_ENDPOINTS, SDIO_MAX_REPLY, SDIO_MAX_REQUEST,
    };
    use tairix_abi::driver::DeviceWake;
    use tairix_abi::hwtree::HwResourceKind;
    use tairix_abi::time::NO_TIMEOUT_NS;
    use tairix_abi::waitset::{WaitSetOp, WaitSourceKind};
    use tairix_abi::{DriverError, DriverHost as _, Errno};
    use tairix_drv_network_brcmfmac::backplane::F2;
    use tairix_drv_network_brcmfmac::bringup::{bring_up, BringUpError, Cause, Loaded, Step};
    use tairix_drv_network_brcmfmac::card::Card;
    use tairix_drv_network_brcmfmac::chip::ChipError;
    use tairix_drv_network_brcmfmac::device::{Asked, DeviceError};
    use tairix_drv_network_brcmfmac::{firmware, REQUIRED_CAPABILITIES};
    use tairix_drvrt::exit::{end, error, step, DriverExit};
    use tairix_drvrt::serve::log_event;
    use tairix_drvrt::{RtDriverHost, RtGrantSyscalls};
    use tairix_log::{EventId, Field, FieldValue, Level};
    use tairix_rt::ClockDelay;

    /// Diagnostic event id: the radio is up on its firmware.
    const EVENT_UP: EventId = EventId(24_970);
    /// Diagnostic event id: something it can do without was refused.
    const EVENT_REFUSED: EventId = EventId(24_971);

    /// The wait-set token the card's interrupt arrives under.
    const INTERRUPT: u64 = 1;

    /// The card over its host's `sdio-v1` channel: transfers as blocking
    /// calls, the interrupt as a posted wait the radio's loop and its own
    /// bounded waits both watch.
    struct RtCard {
        endpoint: u64,
        region: &'static mut [u8],
        /// A wait set holding only the interrupt's answer, for waits inside
        /// one of the radio's operations.
        set: u64,
        posted: Option<u64>,
    }

    impl RtCard {
        /// Ask the card's host `request`, answering its reply's length in
        /// `reply`.
        fn call(&self, request: &SdioRequest, reply: &mut [u8]) -> Result<usize, Errno> {
            let mut frame = [0u8; SDIO_MAX_REQUEST];
            let len = request.encode(&mut frame)?;
            tairix_rt::ipc_call(self.endpoint, &frame[..len], reply).map_err(Errno::from_syscall)
        }

        fn status(&self, request: &SdioRequest) -> Result<(), Errno> {
            let mut reply = [0u8; SDIO_MAX_REPLY];
            let len = self.call(request, &mut reply)?;
            decode_status(&reply[..len])
        }
    }

    impl Card for RtCard {
        fn transfer(&mut self, ops: &[IoOp]) -> Result<ReadBytes, Errno> {
            let batch = IoBatch::new(ops)?;
            let mut reply = [0u8; SDIO_MAX_REPLY];
            let len = self.call(&SdioRequest::Transfer(batch), &mut reply)?;
            decode_transfer_reply(&reply[..len])?.map_err(|(fault, _)| fault.error)
        }

        fn enable_function(&mut self, function: u8, enable: bool) -> Result<(), Errno> {
            self.status(&SdioRequest::EnableFunction { function, enable })
        }

        fn set_block_size(&mut self, function: u8, size: u16) -> Result<(), Errno> {
            self.status(&SdioRequest::SetBlockSize { function, size })
        }

        fn region(&mut self) -> &mut [u8] {
            self.region
        }

        fn await_interrupt(&mut self, timeout_us: u32) -> Result<bool, Errno> {
            self.arm_interrupt()?;
            let deadline = tairix_rt::clock_get().saturating_add(u64::from(timeout_us) * 1_000);
            loop {
                if self.take_interrupt()? {
                    return Ok(true);
                }
                let now = tairix_rt::clock_get();
                if now >= deadline {
                    return Ok(false);
                }
                // A wake with nothing to reap is waited out for the time left.
                tairix_rt::waitset_wait(self.set, deadline - now)?;
            }
        }

        fn arm_interrupt(&mut self) -> Result<(), Errno> {
            if self.posted.is_some() {
                return Ok(());
            }
            let mut frame = [0u8; SDIO_MAX_REQUEST];
            let len = SdioRequest::AwaitInterrupt.encode(&mut frame)?;
            let ticket = tairix_rt::call_post(self.endpoint, &frame[..len], NO_TIMEOUT_NS)
                .map_err(Errno::from_syscall)?;
            self.posted = Some(ticket);
            Ok(())
        }

        fn take_interrupt(&mut self) -> Result<bool, Errno> {
            let Some(ticket) = self.posted else {
                return Ok(false);
            };
            let mut reply = [0u8; SDIO_MAX_REPLY];
            match tairix_rt::call_reap(self.endpoint, ticket, &mut reply) {
                Ok(len) => {
                    self.posted = None;
                    decode_status(&reply[..len]).map(|()| true)
                }
                Err(raw) => match Errno::from_syscall(raw) {
                    Errno::WouldBlock => Ok(false),
                    errno => {
                        self.posted = None;
                        Err(errno)
                    }
                },
            }
        }
    }

    /// The card's channel and the region its transfers move through.
    fn card(host: &RtDriverHost<RtGrantSyscalls>) -> Result<RtCard, i32> {
        let endpoint = host
            .resources()
            .filter(|resource| resource.kind() == Some(HwResourceKind::Endpoint))
            .map(tairix_abi::HwResource::base)
            .find(|&id| SDIO_CARD_ENDPOINTS.contains(id))
            .ok_or_else(|| {
                end(
                    DriverExit::NoResources,
                    &[step("brcmfmac: the node grants no card channel")],
                )
            })?;
        let region = host.shared_buffer(SDIO_BUFFER_LEN).map_err(|err| {
            end(
                DriverExit::NoResources,
                &[
                    step("brcmfmac: the card's region could not be mapped"),
                    error(err),
                ],
            )
        })?;
        let set = u64::try_from(tairix_rt::waitset_create()).map_err(|_| {
            end(
                DriverExit::NoService,
                &[step(
                    "brcmfmac: the interrupt's wait set could not be created",
                )],
            )
        })?;
        if tairix_rt::waitset_ctl(
            set,
            WaitSetOp::Add,
            WaitSourceKind::CallReply,
            endpoint,
            INTERRUPT,
        ) != 0
        {
            return Err(end(
                DriverExit::NoService,
                &[step(
                    "brcmfmac: the card's interrupt could not join the wait set",
                )],
            ));
        }
        Ok(RtCard {
            endpoint,
            region,
            set,
            posted: None,
        })
    }

    /// The firmware for chip revision `revision`, each file held to its pin.
    fn load(host: &RtDriverHost<RtGrantSyscalls>, revision: u8) -> Result<Loaded, Errno> {
        let set = firmware::for_revision(revision).ok_or(Errno::NotSupported)?;
        let read = |pin: &FirmwarePin| -> Result<Vec<u8>, Errno> {
            host.read_firmware(pin).map_err(DriverError::as_errno)
        };
        Ok(Loaded {
            image: read(&set.image)?,
            nvram: read(&set.nvram)?,
            clm: read(&set.clm)?,
        })
    }

    fn step_text(step: Step) -> &'static str {
        match step {
            Step::Card => "brcmfmac: the card's functions could not be set up",
            Step::Clock => "brcmfmac: the chip's clock did not come",
            Step::Chip => "brcmfmac: the chip could not be recognised",
            Step::Load => "brcmfmac: the firmware could not be read",
            Step::Download => "brcmfmac: the firmware could not be written",
            Step::Start => "brcmfmac: the processor could not be started",
            Step::Settings => "brcmfmac: the firmware refused its settings",
            Step::Address => "brcmfmac: no randomness for a fallback address",
        }
    }

    fn cause_error(cause: Cause) -> DriverError {
        match cause {
            Cause::Card(errno) | Cause::Chip(ChipError::Bus(errno)) | Cause::Randomness(errno) => {
                DriverError::from_errno(errno)
            }
            Cause::Chip(ChipError::Unsupported { .. }) => DriverError::Unsupported,
            Cause::ClockTimeout => DriverError::TimedOut,
            Cause::Nvram(_) => DriverError::BadMagic,
            Cause::Firmware(failure) => DriverError::from_errno(failure.errno()),
            Cause::Chip(_) | Cause::Verify => DriverError::DeviceFault,
        }
    }

    /// End for `failure`: a chip this driver does not run is another's, and
    /// anything else a radio that would not come up.
    fn refused(failure: BringUpError) -> i32 {
        let BringUpError {
            step: failed,
            cause,
            asked,
        } = failure;
        if let Cause::Chip(ChipError::Unsupported { id, revision }) = cause {
            return end(
                DriverExit::Declined,
                &[
                    step("brcmfmac: the card's chip is not one this driver runs"),
                    number("chip", u64::from(id)),
                    number("revision", u64::from(revision)),
                ],
            );
        }
        let why = match cause {
            Cause::Firmware(DeviceError::Firmware(code)) => Field {
                key: "code",
                value: FieldValue::SignedInt(i64::from(code)),
            },
            _ => error(cause_error(cause)),
        };
        let named = Field {
            key: "cause",
            value: FieldValue::Str(cause.name()),
        };
        let step = step(step_text(failed));
        match asked {
            Some(asked) => end(
                DriverExit::BringupFailed,
                &[step, named, why, asked_field(asked)],
            ),
            None => end(DriverExit::BringupFailed, &[step, named, why]),
        }
    }

    fn asked_field(asked: Asked) -> Field<'static> {
        match asked {
            Asked::Command(cmd) => number("command", u64::from(cmd)),
            Asked::Variable(name) => Field {
                key: "variable",
                value: FieldValue::Str(name),
            },
        }
    }

    fn number(key: &'static str, value: u64) -> Field<'static> {
        Field {
            key,
            value: FieldValue::UnsignedInt(value),
        }
    }

    fn run() -> Result<i32, i32> {
        let caps = REQUIRED_CAPABILITIES.iter().copied().collect();
        let host = RtDriverHost::from_grants_query(caps, RtGrantSyscalls, None)
            .map_err(|_| end(DriverExit::NoHost, &[]))?;
        let card = card(&host)?;
        let endpoint = card.endpoint;
        let mut reply = [0u8; SDIO_MAX_REPLY];
        let facts = card
            .call(&SdioRequest::Facts, &mut reply)
            .and_then(|len| decode_facts_reply(&reply[..len]))
            .map_err(|errno| {
                end(
                    DriverExit::BringupFailed,
                    &[
                        step("brcmfmac: the card's host did not describe it"),
                        error(DriverError::from_errno(errno)),
                    ],
                )
            })?;
        if facts.functions < F2 {
            return Err(end(
                DriverExit::Declined,
                &[step("brcmfmac: the card has no frame function")],
            ));
        }
        let machine = host.machine();
        let up = bring_up(
            card,
            ClockDelay::new(),
            tairix_drvrt::local_link_address,
            machine.as_ref(),
            |revision| load(&host, revision),
        )
        .map_err(refused)?;
        log_event(
            Level::Info,
            EVENT_UP,
            "brcmfmac: the radio is up on its firmware",
            &[Field {
                key: "firmware",
                value: FieldValue::Str(&up.version),
            }],
        );
        for refusal in &up.refused {
            log_event(
                Level::Info,
                EVENT_REFUSED,
                "brcmfmac: the firmware refused what the radio does without",
                &[
                    asked_field(refusal.asked),
                    Field {
                        key: "code",
                        value: FieldValue::SignedInt(i64::from(refusal.code)),
                    },
                ],
            );
        }
        let mut radio = up.radio;
        // Arm the card's interrupt before the loop first waits on it.
        radio.ack_interrupt();
        Ok(tairix_wlanchan::serve_radio(
            radio,
            DeviceWake::CallReply(endpoint),
        ))
    }

    fn main() -> i32 {
        match run() {
            Ok(code) | Err(code) => code,
        }
    }

    tairix_rt::entry!(main);
}

#[cfg(not(freestanding))]
fn main() {}
