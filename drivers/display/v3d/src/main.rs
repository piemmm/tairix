//! The `Run` program of the Raspberry Pi 4's GPU, the V3D 4.2: autoloaded by
//! `devmgr` against the V3D's node once the firmware's clocks serve, it
//! brings the GPU out of the reset the kernel holds it in and serves it on
//! its node's channel for the life of the process, its jobs run by an engine
//! thread woken by its interrupt that paces its clock to its work.
//!
//! On the host it is an inert stub so the workspace build, clippy and fmt
//! still cover the file.

#![cfg_attr(freestanding, no_std)]
#![cfg_attr(freestanding, no_main)]
#![deny(missing_docs)]

#[cfg(freestanding)]
mod program {
    extern crate alloc;

    use alloc::sync::Arc;

    use tairix_abi::gpu::{
        GPU_CHANNEL_ENDPOINTS, GPU_MAX_REPLY, GPU_MAX_REQUEST, GPU_NODE_COMPATIBLE,
    };
    use tairix_abi::hwlink::LinkRole;
    use tairix_abi::hwtree::{HwDeviceClass, HwResourceKind};
    use tairix_abi::{CapabilityId, DriverError, Errno};
    use tairix_drv_display_v3d::engine::{Engine, Record, ResetCause};
    use tairix_drv_display_v3d::rt::{drive, RtClock, RtPlatform, Watch};
    use tairix_drv_display_v3d::{open, CORE_WINDOW, HUB_WINDOW, REQUIRED_CAPABILITIES};
    use tairix_drvrt::exit::{end, error, step, DriverExit};
    use tairix_drvrt::serve::{log_event, publish_channel, DeviceChannel};
    use tairix_drvrt::{GrantSyscalls, Recorder, RtDriverHost, RtGrantSyscalls, WindowGrant};
    use tairix_gpu::{Device, RuntimeThreads, MAX_SERVE_WORKERS};
    use tairix_linkclient::{ClockClient, RtLinkCall};
    use tairix_log::{EventId, Field, FieldValue, Level};
    use tairix_rt::sync::WorkerWake;
    use tairix_rt::ClockDelay;

    const RESET: EventId = EventId(24_950);
    const RESET_FAILED: EventId = EventId(24_951);
    const END_DEFERRED: EventId = EventId(24_952);
    const SERVED: EventId = EventId(24_953);
    const CLOCK_REFUSED: EventId = EventId(24_954);

    /// Calls one GPU client may hold at once: its threads each waiting on
    /// one.
    const CALL_DEPTH: usize = 8;

    /// The system log, as the engine records to it.
    struct Log;

    impl Recorder<Record> for Log {
        fn record(&mut self, record: Record) {
            let reason = |reason: DriverError| Field {
                key: "reason",
                value: FieldValue::Error(reason.as_errno()),
            };
            match record {
                Record::Reset { why } => log_event(
                    Level::Warn,
                    RESET,
                    "gpu: reset",
                    &[Field {
                        key: "why",
                        value: FieldValue::Str(match why {
                            ResetCause::Overran => "a job overran its deadline",
                            ResetCause::Fault => "the GPU answered what no job asks",
                            ResetCause::Stopped => "the kernel stopped its traffic",
                            ResetCause::CacheStuck => "a cache did not clean",
                            ResetCause::Unswitched => {
                                "the kernel would not switch from a domain to end"
                            }
                        }),
                    }],
                ),
                Record::ResetFailed { reason: why } => log_event(
                    Level::Error,
                    RESET_FAILED,
                    "gpu: the reset failed; jobs fail until one answers",
                    &[reason(why)],
                ),
                Record::EndDeferred { reason: why } => log_event(
                    Level::Warn,
                    END_DEFERRED,
                    "gpu: a context's end waits for the next reset",
                    &[reason(why)],
                ),
                Record::ClockRefused { reason: why } => log_event(
                    Level::Warn,
                    CLOCK_REFUSED,
                    "gpu: its clock would not change; it runs at the rate it has",
                    &[reason(why)],
                ),
            }
        }
    }

    /// What the node granted the driver: its windows, its `Dma` grant, its
    /// clock and its interrupt.
    struct Granted {
        hub: WindowGrant<RtGrantSyscalls>,
        core: WindowGrant<RtGrantSyscalls>,
        dma: u64,
        clock: RtClock,
        irq: u64,
    }

    /// The node's grants, or the status the driver ends with.
    fn granted(host: &RtDriverHost<RtGrantSyscalls>) -> Result<Granted, i32> {
        let (Some(hub), Some(core)) = (
            host.window_grant(HUB_WINDOW, RtGrantSyscalls),
            host.window_grant(CORE_WINDOW, RtGrantSyscalls),
        ) else {
            return Err(end(
                DriverExit::NoResources,
                &[step("gpu: the node names no hub and core windows")],
            ));
        };
        let Some(dma) = host
            .resources()
            .find(|resource| resource.kind() == Some(HwResourceKind::Dma))
            .and_then(|resource| host.grant_handle(resource))
        else {
            return Err(end(
                DriverExit::NoResources,
                &[step("gpu: the node names no DMA grant to make contexts of")],
            ));
        };
        let Some(link) = host
            .resources()
            .filter_map(|resource| resource.link_request().ok())
            .find(|link| link.role() == LinkRole::Clock)
        else {
            return Err(end(
                DriverExit::NoResources,
                &[step("gpu: the node names no clock")],
            ));
        };
        let clock = RtClock::new(ClockClient::new(RtLinkCall::new(link.endpoint()), link));
        if let Err(refused) = host.bind_irq() {
            return Err(end(
                DriverExit::BringupFailed,
                &[
                    step("gpu: its interrupt could not be bound"),
                    error(refused),
                ],
            ));
        }
        let Some(irq) = host.irq_handle() else {
            return Err(end(
                DriverExit::BringupFailed,
                &[step("gpu: its interrupt bound but minted no handle")],
            ));
        };
        Ok(Granted {
            hub,
            core,
            dma,
            clock,
            irq,
        })
    }

    /// Serve `device` on its node's channel, `engine` driving the GPU from a
    /// thread of its own, answering the status the driver ends with.
    fn serve(device: &Device, engine: Engine<RtPlatform, Log>, irq: u64) -> i32 {
        let watch = match Watch::new(engine.platform(), irq) {
            Ok(watch) => watch,
            Err(refused) => {
                return end(
                    DriverExit::BringupFailed,
                    &[
                        step("gpu: the engine's wait could not be made"),
                        error(refused),
                    ],
                )
            }
        };
        let channel = DeviceChannel {
            block: GPU_CHANNEL_ENDPOINTS,
            gate: CapabilityId::GPU,
            max_request: GPU_MAX_REQUEST,
            max_reply: GPU_MAX_REPLY,
            per_sender: CALL_DEPTH,
        };
        let channel = match channel.bind() {
            Ok(channel) => channel,
            Err(refused) => {
                return end(
                    DriverExit::NoService,
                    &[
                        step("gpu: its channel could not be bound"),
                        error(DriverError::from_errno(refused)),
                    ],
                )
            }
        };
        let endpoint = channel.endpoint();
        let started = tairix_rt::thread::Thread::spawn(move || {
            let why = drive(engine, watch);
            // With no engine every job only waits out its deadline.
            tairix_rt::exit(end(
                DriverExit::ServeFailed,
                &[step("gpu: the engine could wait no more"), error(why)],
            ));
        });
        if let Err(refused) = started {
            return end(
                DriverExit::BringupFailed,
                &[
                    step("gpu: the engine's thread could not start"),
                    error(DriverError::from_errno(refused)),
                ],
            );
        }
        if let Err(refused) = publish_channel(
            HwDeviceClass::Accelerator,
            GPU_NODE_COMPATIBLE,
            endpoint,
            &[],
        ) {
            return end(
                DriverExit::NoService,
                &[
                    step("gpu: its channel could not be published"),
                    error(DriverError::from_errno(refused)),
                ],
            );
        }
        log_event(Level::Info, SERVED, "gpu: served", &[]);
        let why: Errno = tairix_gpu::serve(device, endpoint, &RuntimeThreads, MAX_SERVE_WORKERS);
        drop(channel);
        end(
            DriverExit::ServeFailed,
            &[
                step("gpu: the service ended"),
                error(DriverError::from_errno(why)),
            ],
        )
    }

    /// Program entry point; on success it never returns.
    fn main() -> i32 {
        let caps = REQUIRED_CAPABILITIES.iter().copied().collect();
        let Ok(host) = RtDriverHost::from_grants_query(caps, RtGrantSyscalls, None) else {
            return end(
                DriverExit::NoHost,
                &[step(
                    "gpu: the driver host could not be built from the delivered grants",
                )],
            );
        };
        let Granted {
            hub,
            core,
            dma,
            clock,
            irq,
        } = match granted(&host) {
            Ok(granted) => granted,
            Err(status) => return status,
        };
        let Some(facts) = RtGrantSyscalls.boot_facts() else {
            return end(
                DriverExit::BringupFailed,
                &[step("gpu: the machine's memory is unknown")],
            );
        };
        let wake = WorkerWake::create();
        if !wake.is_armed() {
            return end(
                DriverExit::BringupFailed,
                &[step("gpu: the engine's wake could not be made")],
            );
        }
        let platform = RtPlatform::new(dma, hub, core, clock, wake);
        match open(
            platform,
            Log,
            facts.memory_bytes,
            Arc::new(ClockDelay::new()),
        ) {
            Ok((device, engine)) => serve(&device, engine, irq),
            Err(refused) => end(
                DriverExit::BringupFailed,
                &[step(refused.step), error(refused.reason)],
            ),
        }
    }

    tairix_rt::entry!(main);
}

#[cfg(not(freestanding))]
fn main() {}
