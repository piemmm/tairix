//! The `Run` binary of the SDIO host, autoloaded into user space by `devmgr`
//! for a discovered `brcm,bcm2835-sdhci` node.
//!
//! It maps the window, binds the line, asks the clock the node links for its
//! rate, brings the card up, binds the card's channel, publishes the card's
//! node and serves. On the host it is an inert
//! stub.

#![cfg_attr(freestanding, no_std)]
#![cfg_attr(freestanding, no_main)]
#![deny(missing_docs)]

#[cfg(freestanding)]
mod program {
    use tairix_abi::driver::sdio::{
        CardFacts, SDIO_BUFFER_LEN, SDIO_CARD_ENDPOINTS, SDIO_MAX_REPLY, SDIO_MAX_REQUEST,
    };
    use tairix_abi::driver::{sole_register_window, DeviceWake, DriverHost as _};
    use tairix_abi::hwlink::{sole_link, LinkRole};
    use tairix_abi::{
        DriverError, Errno, MmioMapError, RegisterBlock, RegisterWindow, PROC_ID_HEX_LEN,
    };
    use tairix_drv_bus_sdio_sdhci::sdio::{BringUpFault, Card, Stage};
    use tairix_drv_bus_sdio_sdhci::server::{CardServer, Record};
    use tairix_drv_bus_sdio_sdhci::{card_node, REQUIRED_CAPABILITIES};
    use tairix_drvrt::exit::{end, error, step, DriverExit};
    use tairix_drvrt::serve::{instance_field, log_event, Ended, Endpoint, Service};
    use tairix_drvrt::{Recorder, RtDriverHost, RtGrantSyscalls, RtSupplier};
    use tairix_linkclient::{ClockClient, RtLinkCall};
    use tairix_log::{EventId, Field, FieldValue, Level};
    use tairix_rt::shm::SharedRegion;
    use tairix_sdhci::host::{Note, SdhciHost, WaitEnd, Woke};
    use tairix_util::fmt::format_hex_bytes;

    const EVENT_READY: EventId = EventId(24_960);
    const EVENT_REFUSED: EventId = EventId(24_961);
    const EVENT_FAILED: EventId = EventId(24_962);
    const EVENT_RELEASED: EventId = EventId(24_963);
    const EVENT_UNANSWERED: EventId = EventId(24_964);
    const EVENT_WAIT_FAILED: EventId = EventId(24_965);

    /// Calls the card's driver may hold at once: its transfers, and the wait
    /// for the card's interrupt beside them.
    const CHANNEL_DEPTH: usize = 4;

    /// The controller over the runtime: its window, its line, the clock its
    /// timed waits run on, and the command it was last given, which a failed
    /// wait's record names.
    struct RtSdhci {
        window: RegisterWindow,
        line: u64,
        clock: tairix_rt::ClockDelay,
        command: u8,
    }

    impl RegisterBlock for RtSdhci {
        fn read32(&self, offset: usize) -> Result<u32, DriverError> {
            self.window.read32(offset)
        }

        fn write32(&self, offset: usize, value: u32) -> Result<(), DriverError> {
            self.window.write32(offset, value)
        }

        fn block_len(&self) -> usize {
            self.window.block_len()
        }
    }

    impl SdhciHost for RtSdhci {
        type Record = Note;

        fn await_irq(&mut self, budget_ns: u64) -> Woke {
            match tairix_rt::irq_wait(self.line, budget_ns) {
                0 => Woke::Fired,
                refused => match Errno::from_syscall(refused) {
                    Errno::Silenced => Woke::Silenced,
                    // A wait the kernel refuses ends the step as a silent
                    // controller would: neither is waited on again.
                    _ => Woke::TimedOut,
                },
            }
        }

        fn serviced(&mut self) {
            // Armed now rather than at the next wait, so the line it shares
            // with the root disk is not held through the delays between its
            // commands. A refusal leaves it as a wait would find it.
            let _ = tairix_rt::irq_rearm(self.line);
        }

        fn now_us(&mut self) -> u64 {
            use tairix_abi::driver::timing::Delay as _;
            self.clock.now_us()
        }

        fn delay_us(&mut self, us: u32) {
            use tairix_abi::driver::timing::Delay as _;
            self.clock.delay_us(us);
        }

        fn trace(&mut self, record: Note) {
            let (register, wanted, value, end) = match record {
                Note::Command { index, .. } => {
                    self.command = index;
                    return;
                }
                Note::WaitFailed {
                    register,
                    wanted,
                    value,
                    end,
                    ..
                } => (register, wanted, value, end),
                _ => return,
            };
            let ended = match end {
                WaitEnd::Error => "controller",
                WaitEnd::Silent => "silent",
                WaitEnd::Budget => "budget",
            };
            let number = |key, value| Field {
                key,
                value: FieldValue::UnsignedInt(value),
            };
            // The detail beside a failure's own record, and expected of the reset
            // a card fresh from power-up does not answer.
            log_event(
                Level::Info,
                EVENT_WAIT_FAILED,
                "sdio: a controller wait ended without what it wanted",
                &[
                    number("command", u64::from(self.command)),
                    number("register", register as u64),
                    number("wanted", u64::from(wanted)),
                    number("value", u64::from(value)),
                    Field {
                        key: "end",
                        value: FieldValue::Str(ended),
                    },
                ],
            );
        }
    }

    /// The channel's decisions, on the system log.
    struct Log;

    impl Recorder<Record> for Log {
        fn record(&mut self, record: Record) {
            let mut hex = [0u8; PROC_ID_HEX_LEN];
            match record {
                Record::Refused { caller, reason } => {
                    let reason = Field {
                        key: "reason",
                        value: FieldValue::Error(reason),
                    };
                    match caller {
                        Some(caller) => log_event(
                            Level::Warn,
                            EVENT_REFUSED,
                            "sdio: a channel call was refused",
                            &[instance_field("caller", caller, &mut hex), reason],
                        ),
                        None => log_event(
                            Level::Warn,
                            EVENT_REFUSED,
                            "sdio: a channel call was refused",
                            &[reason],
                        ),
                    }
                }
                Record::Failed { at, error } => log_event(
                    Level::Warn,
                    EVENT_FAILED,
                    "sdio: a batch failed part-way",
                    &[
                        Field {
                            key: "at",
                            value: FieldValue::UnsignedInt(u64::from(at)),
                        },
                        Field {
                            key: "error",
                            value: FieldValue::Error(error),
                        },
                    ],
                ),
                Record::Released { holder } => log_event(
                    Level::Info,
                    EVENT_RELEASED,
                    "sdio: the card's driver ended and the card was released",
                    &[instance_field("holder", holder, &mut hex)],
                ),
                Record::Unanswered => log_event(
                    Level::Info,
                    EVENT_UNANSWERED,
                    "sdio: an answer found its caller gone",
                    &[],
                ),
            }
        }
    }

    /// The step the bring-up failed at, as its exit states it.
    const fn stage_step(stage: Stage) -> &'static str {
        match stage {
            Stage::Controller => "sdio: the controller did not come up",
            Stage::OpCond => "sdio: the card did not power up",
            Stage::Address => "sdio: the card published no address",
            Stage::Select => "sdio: the card could not be selected",
            Stage::Common => "sdio: the card's common registers could not be read",
            Stage::Function => "sdio: a function's registers could not be read",
            Stage::BusWidth => "sdio: the 4-bit bus could not be set",
            Stage::Speed => "sdio: the bus clock could not be set",
        }
    }

    /// The rate of the clock the node links, which the SD clock is divided
    /// from; `None` where it links none. One left stopped divides to nothing,
    /// so it ends the driver.
    fn base_clock(host: &RtDriverHost<RtGrantSyscalls>) -> Result<Option<u32>, i32> {
        let Some(link) = sole_link(host.resources(), LinkRole::Clock) else {
            return Ok(None);
        };
        let state = ClockClient::new(RtLinkCall::new(link.endpoint()), link)
            .describe()
            .map_err(|errno| {
                end(
                    DriverExit::BringupFailed,
                    &[
                        step("sdio: the clock the node links could not be described"),
                        error(DriverError::from_errno(errno)),
                    ],
                )
            })?;
        match u32::try_from(state.hz) {
            Ok(hz) if hz != 0 => Ok(Some(hz)),
            _ => Err(end(
                DriverExit::BringupFailed,
                &[
                    step("sdio: the clock the node links runs at no rate to divide from"),
                    Field {
                        key: "hz",
                        value: FieldValue::UnsignedInt(state.hz),
                    },
                ],
            )),
        }
    }

    /// The controller the node describes, its window mapped and its line
    /// bound, with the rate the SD clock is divided from.
    fn controller(host: &RtDriverHost<RtGrantSyscalls>) -> Result<(RtSdhci, Option<u32>), i32> {
        let (base, len) = sole_register_window(host.resources()).map_err(|_| {
            end(
                DriverExit::NoResources,
                &[step("sdio: the node names no single register window")],
            )
        })?;
        let window = host
            .mmio_mapper()
            .ok_or(DriverError::Unsupported)
            .and_then(|mapper| {
                mapper
                    .map_window(base, len)
                    .map_err(MmioMapError::as_driver_error)
            })
            .map_err(|err| {
                end(
                    DriverExit::BringupFailed,
                    &[step("sdio: the register window would not map"), error(err)],
                )
            })?;
        host.bind_irq().map_err(|err| {
            end(
                DriverExit::BringupFailed,
                &[
                    step("sdio: the interrupt line could not be bound"),
                    error(err),
                ],
            )
        })?;
        let line = host.irq_handle().ok_or_else(|| {
            end(
                DriverExit::BringupFailed,
                &[step("sdio: the interrupt line has no handle")],
            )
        })?;
        let rate = base_clock(host)?;
        let controller = RtSdhci {
            window,
            line,
            clock: tairix_rt::ClockDelay::new(),
            command: 0,
        };
        Ok((controller, rate))
    }

    /// Publish the card's node, naming the channel `endpoint` and the region
    /// `region_id`, and settle this driver's own node.
    fn publish(facts: &CardFacts, endpoint: u64, region_id: u64) -> Result<(), i32> {
        let node = card_node(facts, endpoint, region_id).map_err(|err| {
            end(
                DriverExit::NoService,
                &[step("sdio: the card's node could not be built"), error(err)],
            )
        })?;
        Errno::syscall_result(tairix_rt::hw_emit_node(&node)).map_err(|errno| {
            end(
                DriverExit::NoService,
                &[
                    step("sdio: the card's node could not be published"),
                    error(DriverError::from_errno(errno)),
                ],
            )
        })?;
        // Settled once the card is published, so the boot waits on it; a
        // refused settle leaves the device manager to wait out its bound.
        let _ = tairix_rt::hw_node_settle();
        Ok(())
    }

    fn run() -> Result<i32, i32> {
        let caps = REQUIRED_CAPABILITIES.iter().copied().collect();
        let host = RtDriverHost::from_grants_query(caps, RtGrantSyscalls, None)
            .map_err(|_| end(DriverExit::NoHost, &[]))?;
        let (controller, rate) = controller(&host)?;
        let line = controller.line;
        let card = Card::open(controller, rate, tairix_sdhci::engine::DEFAULT_POLL_BUDGET)
            .map_err(|BringUpFault { stage, error: err }| {
                end(
                    DriverExit::BringupFailed,
                    &[step(stage_step(stage)), error(err)],
                )
            })?;
        let facts = card.facts();
        let mut region = SharedRegion::create(SDIO_BUFFER_LEN).ok_or_else(|| {
            end(
                DriverExit::NoService,
                &[step("sdio: the channel's region could not be made")],
            )
        })?;
        let endpoint = tairix_rt::hw_self_node()
            .map(|node| SDIO_CARD_ENDPOINTS.endpoint(node.node()))
            .map_err(|errno| {
                end(
                    DriverExit::NoService,
                    &[
                        step("sdio: this driver's node is unknown"),
                        error(DriverError::from_errno(errno)),
                    ],
                )
            })?;
        let mut request = [0u8; SDIO_MAX_REQUEST];
        let wakes = [DeviceWake::Irq(line)];
        let service = Service::bind(
            Endpoint {
                id: endpoint,
                request: &mut request,
                max_reply: SDIO_MAX_REPLY,
                per_sender: CHANNEL_DEPTH,
            },
            &wakes,
        )
        .map_err(Ended::end)?;
        publish(&facts, endpoint, region.id())?;
        let (mut vendor, mut device) = ([0u8; 4], [0u8; 4]);
        log_event(
            Level::Info,
            EVENT_READY,
            "sdio: card published and served",
            &[
                Field {
                    key: "vendor_hex",
                    value: FieldValue::Str(format_hex_bytes(
                        &facts.vendor.to_be_bytes(),
                        &mut vendor,
                    )),
                },
                Field {
                    key: "device_hex",
                    value: FieldValue::Str(format_hex_bytes(
                        &facts.device.to_be_bytes(),
                        &mut device,
                    )),
                },
                Field {
                    key: "clock_hz",
                    value: FieldValue::UnsignedInt(u64::from(facts.clock_hz)),
                },
            ],
        );
        let mut server = CardServer::new(card, region.bytes_mut(), RtSupplier::new(endpoint), Log);
        Ok(service.run(&mut server).end())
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
