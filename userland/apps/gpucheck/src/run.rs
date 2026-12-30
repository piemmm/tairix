//! The `Run` entry-point binary of the `gpucheck` tool.
//!
//! It lists the GPUs drivers serve, runs [`tairix_gpucheck::work`] on each
//! and on the software device, and states whether they agree; asked
//! `--present`, shows [`tairix_gpucheck::Scene`] full screen through a
//! swapchain and states whether every frame it presented was shown; asked
//! `--time`, times each of them over stated work; asked
//! `--shader`, runs the kernel a file holds the same way, WGSL compiled in a
//! sandbox worker that is this binary in its worker role. Every refusal
//! states its reason, and the step it met, on `stderr`; and what is found of a
//! GPU, or stops the check short, goes to the system log too
//! ([`tairix_gpucheck::record`]).
//!
//! On the host it is an inert stub so `cargo build --workspace`, clippy, and
//! fmt still cover the file.

#![cfg_attr(all(freestanding, feature = "program"), no_std)]
#![cfg_attr(all(freestanding, feature = "program"), no_main)]
#![deny(missing_docs)]

#[cfg(all(freestanding, feature = "program"))]
extern crate alloc;

#[cfg(all(freestanding, feature = "program"))]
mod program {
    use alloc::format;
    use alloc::string::{String, ToString};
    use alloc::sync::Arc;
    use alloc::vec;
    use alloc::vec::Vec;

    use tairix_abi::gpu::GpuDeviceDescriptor;
    use tairix_gpu::Device;
    use tairix_gpucheck::{
        agreement, command, compare, in_place, record, reference, reference_width, time, work,
        Answer, Command, Difference, InPlace, Size, Timed, USAGE,
    };
    use tairix_procinfo::{for_each_gpu_device, IpcTransport, WalkStep};
    use tairix_rt::io::{write_stderr_line, Stdout, Write};
    use tairix_rt::shm::SharedRegion;
    use tairix_rt::LogSink;

    pub(crate) const NAME: &str = "gpucheck";

    /// The region each GPU's bytes cross through: room for the work's
    /// largest transfer and its largest module, which crosses whole.
    pub(crate) const REGION: usize = 1 << 20;

    /// Refuse what was asked for `reason`, stated on `stderr`.
    pub(crate) fn refuse(reason: &str) -> i32 {
        write_stderr_line(format!("{NAME}: {reason}"));
        1
    }

    /// Stop the check short for `reason`, recorded and stated.
    pub(crate) fn fail(reason: &str) -> i32 {
        record::stopped(&LogSink, reason);
        refuse(reason)
    }

    pub(crate) fn say(line: &str) -> bool {
        Stdout.write_all(line.as_bytes()).is_ok() && Stdout.write_all(b"\n").is_ok()
    }

    /// Record and print what GPU `node` was found to do: how it agrees, or
    /// each thing it differs in. Whether it could be printed.
    pub(crate) fn tell(node: u32, found: Result<String, Vec<String>>) -> bool {
        let lines = match found {
            Ok(agrees) => {
                record::agreed(&LogSink, node, &agrees);
                vec![agrees]
            }
            Err(differs) => {
                for line in &differs {
                    record::differed(&LogSink, Some(node), line);
                }
                differs
            }
        };
        lines.iter().all(|line| say(&format!("gpu {node}: {line}")))
    }

    /// The GPUs drivers serve, or `None` where they could not be listed.
    pub(crate) fn served() -> Option<Vec<GpuDeviceDescriptor>> {
        let mut served = Vec::new();
        for_each_gpu_device(&IpcTransport, |device| {
            served
                .try_reserve(1)
                .map_err(|_| tairix_abi::Errno::OutOfMemory)?;
            served.push(*device);
            Ok(WalkStep::Continue)
        })
        .ok()?;
        Some(served)
    }

    /// Every GPU a driver serves: at least one, or the status having none, or no
    /// list of them, ends the command with.
    pub(crate) fn every_gpu() -> Result<Vec<GpuDeviceDescriptor>, i32> {
        match served() {
            None => Err(fail("the served GPUs could not be listed")),
            Some(served) if served.is_empty() => Err(fail("no GPU is served")),
            Some(served) => Ok(served),
        }
    }

    /// What the software device left that a GPU was last held to, and how wide
    /// its subgroups were.
    pub(crate) struct Reference<T>(Option<(u32, T)>);

    impl<T> Reference<T> {
        /// None yet.
        pub(crate) const NONE: Self = Self(None);

        /// What the software device `device` is held to left, as `left` runs it
        /// where the last was not as wide; or the status its refusal ends the
        /// command with.
        pub(crate) fn of(
            &mut self,
            device: &Device,
            left: impl FnOnce(&Device) -> Result<T, i32>,
        ) -> Result<&T, i32> {
            let width = reference_width(device.info());
            let last = self.0.take().filter(|&(held, _)| held == width);
            let held = if let Some(held) = last {
                held
            } else {
                let reference = reference(width, Arc::new(tairix_rt::ClockDelay))
                    .map_err(|_| fail("the software device could not be made"))?;
                (width, left(&reference)?)
            };
            Ok(&self.0.insert(held).1)
        }
    }

    /// Program entry point: what the command line asks, its exit status.
    fn main() -> i32 {
        // This binary re-spawned as its own sandbox worker compiles WGSL and
        // does nothing else.
        if tairix_sandbox::rt::worker_role() {
            let mut service = tairix_sandbox::wgsl::WgslService;
            return tairix_sandbox::rt::serve_stdio(&mut service).exit_code();
        }
        let Some(arguments) = tairix_help::arguments(NAME) else {
            return tairix_help::MISUSE;
        };
        match command(&arguments) {
            Ok(Command::Check) => check(),
            Ok(Command::Present) => crate::present::run(),
            Ok(Command::Time) => timings(),
            Ok(Command::Shader { file, words }) => crate::kernel::run(file, words),
            Ok(Command::Help) => tairix_help::print_own_short_help(NAME, Some(USAGE)),
            Err(err) => {
                tairix_help::report_misuse(NAME, &err);
                tairix_help::MISUSE
            }
        }
    }

    /// `0` once every served GPU agreed with the software device, `1` where
    /// one differed, none was served, or they could not be listed.
    fn check() -> i32 {
        let served = match every_gpu() {
            Ok(served) => served,
            Err(status) => return status,
        };
        let mut reference = Reference::NONE;
        let mut agreed = true;
        for gpu in &served {
            let said = match Device::connect(gpu.endpoint, REGION) {
                Err(why) => Err(vec![format!("could not be reached: {why}")]),
                Ok(device) => {
                    let expected = reference.of(&device, |reference| {
                        work(reference).map_err(|refused| {
                            fail(&format!("the software device refused {refused}"))
                        })
                    });
                    match expected {
                        Ok(expected) => held(&device, expected),
                        Err(status) => return status,
                    }
                }
            };
            agreed &= said.is_ok();
            if !tell(gpu.node, said) {
                return fail("standard output refused the answer");
            }
        }
        i32::from(!agreed)
    }

    /// `0` once every served GPU was timed at all it states it can run, `1` where
    /// one refused some of it or could not be reached, none was served, or they
    /// could not be listed.
    fn timings() -> i32 {
        let served = match every_gpu() {
            Ok(served) => served,
            Err(status) => return status,
        };
        let mut status = 0;
        for gpu in &served {
            let mut said = true;
            let mut tell = |line: &str| {
                record::timed(&LogSink, gpu.node, line);
                said &= say(&format!("gpu {}: {line}", gpu.node));
            };
            let timed = Device::connect(gpu.endpoint, REGION)
                .map_err(|why| format!("could not be reached: {why}"))
                .and_then(|device| {
                    let took = |timed: &Timed| tell(&timed.to_string());
                    time(&device, &tairix_rt::ClockDelay, Size::SCREEN, took)
                        .map_err(|refused| format!("refused {refused}"))
                });
            match timed {
                Ok(untimed) if untimed.is_empty() => {}
                Ok(untimed) => tell(&format!("not timed at {}", untimed.join(", "))),
                Err(why) => status = fail(&format!("gpu {}: {why}", gpu.node)),
            }
            if !said {
                return fail("standard output refused the answer");
            }
        }
        status
    }

    /// What `device` writes into this program's own memory held to what it was
    /// to, and the work run on it held to `expected`: how it agrees, or each of
    /// its differences.
    fn held(device: &Device, expected: &Answer) -> Result<String, Vec<String>> {
        let mut found = Vec::new();
        let written = in_place(device, SharedRegion::create);
        match &written {
            Ok(InPlace::Wrong { at, reads, held }) => {
                let (at, reads, held) = (*at, *reads, *held);
                found.push(Difference::InPlace { at, reads, held });
            }
            Ok(_) => {}
            Err(refused) => found.push(Difference::Refused(refused.clone())),
        }
        let answered = work(device);
        match &answered {
            Ok(answered) => found.extend(compare(answered, expected)),
            Err(refused) => found.push(Difference::Refused(refused.clone())),
        }
        match (answered, written) {
            (Ok(answered), Ok(written)) if found.is_empty() => Ok(agreement(&answered, written)),
            _ => Err(found.iter().map(ToString::to_string).collect()),
        }
    }

    tairix_rt::entry!(main);
}

/// `gpucheck --present`: the scene shown full screen through a swapchain,
/// paced by each frame's fate, until `Escape` or a close.
#[cfg(all(freestanding, feature = "program"))]
mod present {
    use alloc::format;
    use alloc::rc::Rc;
    use alloc::string::String;
    use alloc::sync::Arc;
    use core::cell::Cell;

    use tairix_abi::driver::display::{DamageList, DamageRect, DisplayFormat};
    use tairix_abi::input::{KeyInput, KeyValue, NamedKeyCode};
    use tairix_abi::window_ipc::{WindowEvent, WindowSizeState, WindowSizing};
    use tairix_abi::Errno;
    use tairix_gpu::{Context, ContextDesc, Device, Queue, Submission};
    use tairix_gpucheck::{clearing, memory_for, record, software, Scene};
    use tairix_window::app::{self, RtWindowTransport, SessionRegions, Wake};
    use tairix_window::swapchain::{Canvas, PresentMode, Refused, Swapchain, Waits, WindowSpec};
    use tairix_window::{
        EventDrain, EventError, EventMailbox, EventSource, Parked, WindowClient, WindowEvents,
    };

    use crate::program::{fail, say, served, NAME, REGION};

    /// The token the swapchain's fill wake fires under.
    const FILL_TOKEN: u64 = app::FIRST_APP_TOKEN;
    /// The window's title.
    const TITLE: &str = "GPU check";
    /// The window's frames' encoding.
    const FRAMES: DisplayFormat = DisplayFormat::Bgra8888;
    /// The window manager may make anything of the window's size.
    const ANY_SIZE: WindowSizing = WindowSizing::Resizable {
        min_width_px: 0,
        min_height_px: 0,
        max_width_px: 0,
        max_height_px: 0,
    };

    type Client = WindowClient<RtWindowTransport>;
    type Chain = Swapchain<SessionRegions>;

    /// The park: the event mailbox, and the swapchain's fill wake, which ends
    /// the wait for the loop to take the fill in.
    struct Source {
        mailbox: EventMailbox,
        set: u64,
        /// Set when the wait reported the fill wake, cleared when the loop
        /// takes it.
        filled: Rc<Cell<bool>>,
    }

    impl EventDrain for Source {
        fn try_next(&mut self, event: &mut [u8; WindowEvent::WIRE_LEN]) -> Result<bool, Errno> {
            self.mailbox.try_next(event)
        }
    }

    impl EventSource for Source {
        fn park(&mut self) -> Result<Parked, Errno> {
            match app::park(self.set)? {
                Wake::App(FILL_TOKEN) => {
                    self.filled.set(true);
                    Ok(Parked::Interrupted)
                }
                Wake::Event
                | Wake::App(_)
                | Wake::PressureChanged
                | Wake::PressureUnchanged
                | Wake::DesktopChanged => Ok(Parked::Served),
            }
        }
    }

    /// The device the scene is drawn on and what it is called: the first GPU
    /// a driver serves, else the software device, sized for `screen`.
    fn device(screen: (u32, u32)) -> Result<(Device, String), String> {
        let served = served().ok_or_else(|| String::from("the served GPUs could not be listed"))?;
        if let Some(gpu) = served.first() {
            let device = Device::connect(gpu.endpoint, REGION)
                .map_err(|why| format!("gpu {} could not be reached: {why}", gpu.node))?;
            return Ok((device, format!("gpu {}", gpu.node)));
        }
        let device = software(memory_for(screen), Arc::new(tairix_rt::ClockDelay))
            .map_err(|why| format!("the software device could not be made: {why}"))?;
        Ok((device, String::from("the software device")))
    }

    /// The first queue of `context`'s device that clears and copies, as the
    /// scene is recorded.
    fn clearing_queue(device: &Device, context: &Context) -> Result<Queue, String> {
        let family = clearing(device)
            .map_err(|_| String::from("the device has no queue that clears and copies"))?;
        context
            .queue(family, 0)
            .map_err(|why| format!("the device gave no queue: {why}"))
    }

    /// What became of the frames presented.
    #[derive(Default)]
    struct Tally {
        presented: u64,
        /// Those the device wrote in the window's own memory, or the display's.
        in_place: u64,
        /// Those of the display's own frames, which it showed where they lie.
        lent: u64,
        shown: u64,
        unseen: u64,
    }

    impl Tally {
        /// Note a frame of `chain` presented.
        fn present(&mut self, chain: &Chain) {
            self.presented += 1;
            self.in_place += u64::from(chain.writes_in_place());
            self.lent += u64::from(chain.shown_in_place());
        }

        /// Every frame presented was shown, each answered on its own.
        const fn all_shown(&self) -> bool {
            self.presented > 0 && self.unseen == 0 && self.shown == self.presented
        }

        /// Every frame presented was written in place.
        const fn all_in_place(&self) -> bool {
            self.presented > 0 && self.in_place == self.presented
        }
    }

    /// The drawing: the device, its context and queue, and the scene at the
    /// window's extent once the window covers the screen.
    struct Drawing {
        device: Device,
        context: Arc<Context>,
        queue: Queue,
        /// The size at which the window covers the screen, once it is told it
        /// does.
        covering: Option<(u32, u32)>,
        /// Whether its frames have been of that size, so they may go.
        begun: bool,
        scene: Option<Scene>,
        /// Whether the swapchain's picture holds the scene.
        drawn: bool,
    }

    impl Drawing {
        /// Draw the scene into the swapchain's picture where it does not hold
        /// it, and present the whole of it, where a frame may go, answering
        /// whether the frame was presented here rather than once filled.
        fn present(
            &mut self,
            client: &mut Client,
            chain: &mut Chain,
        ) -> Result<Option<bool>, String> {
            let mode = chain.mode();
            let extent = (mode.width_px, mode.height_px);
            // The scene goes up only once the window covers the screen, so no
            // frame of it is shown at another size first.
            self.begun |= self.covering == Some(extent);
            if !self.begun {
                return Ok(None);
            }
            let Some(Canvas { image, fresh }) = chain.acquire(client) else {
                return Ok(None);
            };
            if fresh {
                self.scene = None;
                self.drawn = false;
            }
            if self.scene.is_none() {
                let laid = Scene::new(&self.device, &self.context, extent, image.desc().format)
                    .map_err(|why| format!("the scene could not be laid out: {why}"))?;
                self.scene = Some(laid);
            }
            let Some(scene) = &self.scene else {
                return Ok(None);
            };
            if !self.drawn {
                let mut commands = self.context.command_buffer();
                scene
                    .record(&mut commands, image)
                    .and_then(|()| {
                        self.queue
                            .submit(&Submission {
                                command_buffers: &[&commands],
                                waits: &[],
                                signals: &[],
                                deadline: tairix_gpucheck::DEADLINE,
                            })
                            .map(drop)
                            .map_err(|refused| refused.error)
                    })
                    .map_err(|why| format!("the scene could not be drawn: {why}"))?;
                self.drawn = true;
            }
            let whole = DamageList::new(&[DamageRect {
                x: 0,
                y: 0,
                width_px: extent.0,
                height_px: extent.1,
            }])
            .map_err(|why| format!("the frame could not be named: {why}"))?;
            match chain.present(client, &self.queue, whole) {
                Ok(presented) => Ok(Some(presented)),
                Err(Refused::Window(Errno::WouldBlock)) => Ok(None),
                Err(refused) => Err(format!("a frame could not be presented: {refused}")),
            }
        }
    }

    /// Whether `key` is `Escape` going down.
    fn escape(key: &KeyInput) -> bool {
        matches!(
            key,
            KeyInput::Pressed {
                key: Some(KeyValue::Named(NamedKeyCode::Escape)),
                ..
            }
        )
    }

    /// What the loop does once an event is taken in.
    enum Next {
        Carry,
        Stop,
    }

    /// Take `event` in.
    fn take(
        event: &WindowEvent,
        (chain, drawing): (&mut Chain, &mut Drawing),
        tally: &mut Tally,
    ) -> Result<Next, String> {
        let window = chain.window();
        match *event {
            WindowEvent::FramePresented { shown, .. } => {
                if !chain.event(event) {
                    return Ok(Next::Carry);
                }
                if shown {
                    tally.shown += 1;
                } else {
                    tally.unseen += 1;
                }
            }
            WindowEvent::FramesOffered { .. } | WindowEvent::FramesTaken { .. } => {
                chain.event(event);
            }
            WindowEvent::Resized {
                window_id,
                width_px,
                height_px,
                state,
            } if window_id == window => {
                chain
                    .resize((width_px, height_px))
                    .map_err(|refused| format!("the window could not be resized: {refused}"))?;
                if state == WindowSizeState::Fullscreen {
                    drawing.covering = Some((width_px, height_px));
                }
            }
            WindowEvent::ContentReleased { window_id } if window_id == window => {
                chain.release();
            }
            WindowEvent::RedrawRequested { window_id } if window_id == window => {
                chain.reattach();
                drawing.drawn = false;
            }
            WindowEvent::Key { window_id, ref key } if window_id == window && escape(key) => {
                return Ok(Next::Stop);
            }
            WindowEvent::CloseRequested { window_id } if window_id == window => {
                return Ok(Next::Stop);
            }
            _ => app::release_carried(event),
        }
        Ok(Next::Carry)
    }

    /// The window open and asked full screen, the swapchain filling it, the
    /// events it is driven by, the drawing and the device's name.
    struct Opened {
        chain: Chain,
        events: WindowEvents<Source>,
        /// Whether the wait reported the fill wake since the loop last looked.
        filled: Rc<Cell<bool>>,
        drawing: Drawing,
        on: String,
    }

    /// Connect, open the window on the device the scene is drawn on, and ask
    /// for full screen.
    fn open(client: &mut Client) -> Result<Opened, String> {
        let info = client
            .connect()
            .map_err(|err| format!("the desktop refused the connect ({err})"))?;
        let screen = (info.screen_width_px(), info.screen_height_px());
        let binding = app::bind_event_mailbox().map_err(|err| format!("{err}"))?;
        let (device, on) = device(screen)?;
        let context = device
            .create_context(&ContextDesc::default())
            .map(Arc::new)
            .map_err(|why| format!("the device gave no context: {why}"))?;
        let queue = clearing_queue(&device, &context)?;
        let spec = WindowSpec {
            event_endpoint: binding.endpoint(),
            title: TITLE,
            sizing: ANY_SIZE,
            size: ((screen.0 / 2).max(1), (screen.1 / 2).max(1)),
            format: FRAMES,
        };
        let waits = Waits {
            name: NAME,
            set: binding.set(),
            token: FILL_TOKEN,
        };
        let chain = Swapchain::open(
            client,
            (&device, &context),
            (&spec, PresentMode::Fifo, waits),
        )
        .map_err(|refused| format!("the window could not be opened: {refused}"))?;
        client
            .set_size_state(chain.window(), WindowSizeState::Fullscreen)
            .map_err(|err| format!("full screen could not be asked for ({err})"))?;
        let server = client
            .session()
            .ok_or_else(|| String::from("the desktop did not identify itself"))?;
        let filled = Rc::new(Cell::new(false));
        let events = WindowEvents::new(Source {
            mailbox: EventMailbox::new(binding.endpoint(), server),
            set: binding.set(),
            filled: Rc::clone(&filled),
        });
        Ok(Opened {
            chain,
            events,
            filled,
            drawing: Drawing {
                device,
                context,
                queue,
                covering: None,
                begun: false,
                scene: None,
                drawn: false,
            },
            on,
        })
    }

    /// Present the scene each frame the pacing allows until `Escape` or a
    /// close, then wait for the last frame's fate: what became of them all.
    fn show(client: &mut Client, opened: &mut Opened) -> Result<Tally, String> {
        let Opened {
            chain,
            events,
            filled,
            drawing,
            ..
        } = opened;
        let mut tally = Tally::default();
        let mut stopping = false;
        loop {
            let mut waited = events.wait(client);
            loop {
                match waited {
                    Ok(Some(event)) => {
                        if let Next::Stop = take(&event, (chain, drawing), &mut tally)? {
                            stopping = true;
                        }
                    }
                    Ok(None) => break,
                    Err(EventError::Undecodable(_)) => {}
                    Err(EventError::Mailbox(err)) => {
                        return Err(format!("the event channel was lost ({err})"));
                    }
                    Err(EventError::Refused(refused)) => {
                        return Err(format!("the desktop refused the window: {refused}"));
                    }
                }
                waited = events.try_wait(client);
            }
            // Each is a frame given back, which the swapchain now hands out.
            while client.take_answer().is_some() {}
            let presented = chain
                .service(client, filled.replace(false))
                .map_err(|refused| format!("a frame could not be filled: {refused}"))?;
            if presented {
                tally.present(chain);
            }
            if stopping {
                if chain.idle() {
                    return Ok(tally);
                }
            } else {
                while let Some(presented) = drawing.present(client, chain)? {
                    if presented {
                        tally.present(chain);
                    }
                }
            }
        }
    }

    /// `0` once every frame presented, from the first full-screen one to
    /// `Escape` or a close, was shown; `1` where one was not, or a step was
    /// refused.
    pub(crate) fn run() -> i32 {
        let mut client = WindowClient::new(RtWindowTransport);
        let mut opened = match open(&mut client) {
            Ok(opened) => opened,
            Err(reason) => return fail(&reason),
        };
        let tally = match show(&mut client, &mut opened) {
            Ok(tally) => tally,
            Err(reason) => return fail(&reason),
        };
        // The verdict stands on the frames already answered.
        let _ = client.close(opened.chain.window());
        let on = &opened.on;
        let lent = if tally.lent > 0 {
            format!(", {} where they were drawn", tally.lent)
        } else {
            String::new()
        };
        let (presented, shown) = (tally.presented, tally.shown);
        let verdict = if tally.all_shown() {
            format!("{presented} frames presented on {on}, every one shown{lent}")
        } else {
            format!("{presented} frames presented on {on}, {shown} shown{lent}")
        };
        let sink = &tairix_rt::LogSink;
        let kept = (tally.all_shown(), tally.all_in_place(), tally.lent);
        record::presented(sink, kept, &verdict);
        if !say(&verdict) {
            return fail("standard output refused the answer");
        }
        i32::from(!tally.all_shown())
    }
}

/// `gpucheck --shader`: the kernel a file holds, run on every served GPU and
/// on the software device.
#[cfg(all(freestanding, feature = "program"))]
mod kernel {
    use alloc::format;
    use alloc::string::{String, ToString};
    use alloc::vec;

    use tairix_gpu::Device;
    use tairix_gpucheck::{
        compare_kernel, lost, marked_at, run_kernel, Kernel, Outcome, Source, MAX_FILE_BYTES,
    };
    use tairix_rt::io::write_stderr_line;
    use tairix_sandbox::host::ParserSandbox;
    use tairix_sandbox::rt::RtLauncher;
    use tairix_sandbox::wgsl::{compile, CompileFailure, Fault, WORKER_MEMORY};
    use tairix_wgsl::{Diagnostic, Severity};

    use crate::program::{every_gpu, fail, refuse, tell, Reference, REGION};

    /// What the marker a neighbour's memory holds always carries, so no word
    /// of a kernel's starting buffer could be it.
    const MARKED: u32 = 1 << 31;

    /// `0` once every served GPU agreed with the software device on the
    /// kernel `file` holds, run over `words`; `1` where one differed, the
    /// kernel was refused, or the run could not be made.
    pub(crate) fn run(file: &str, words: u32) -> i32 {
        let kernel = match read(file) {
            Ok(kernel) => kernel,
            Err(status) => return status,
        };
        let mut drawn = [0u8; 4];
        if tairix_rt::random_fill(&mut drawn).is_err() {
            return fail("no random marker could be drawn");
        }
        let marker = u32::from_le_bytes(drawn) | MARKED;
        let served = match every_gpu() {
            Ok(served) => served,
            Err(status) => return status,
        };
        let mut reference = Reference::NONE;
        let mut agreed = true;
        for gpu in &served {
            let found = match Device::connect(gpu.endpoint, REGION) {
                Err(why) => Err(format!("could not be reached: {why}")),
                Ok(device) => {
                    let expected = reference.of(&device, |reference| {
                        left_by(reference, &kernel, words, marker)
                    });
                    let expected = match expected {
                        Ok(expected) => expected,
                        Err(status) => return status,
                    };
                    match run_kernel(&device, &kernel, (words, marker)) {
                        Err(refused) => Err(format!("refused {refused}")),
                        Ok(answered) => compare_kernel(&answered, expected, marker)
                            .map(|()| agreement(&answered))
                            .map_err(|difference| difference.to_string()),
                    }
                }
            };
            agreed &= found.is_ok();
            if !tell(gpu.node, found.map_err(|differs| vec![differs])) {
                return fail("standard output refused the answer");
            }
        }
        i32::from(!agreed)
    }

    /// What `kernel` left on the software device `reference`, run over `words`
    /// beside a neighbour's memory holding `marker`; or the status a refusal
    /// ends the command with.
    fn left_by(
        reference: &Device,
        kernel: &Kernel,
        words: u32,
        marker: u32,
    ) -> Result<Outcome, i32> {
        let left = run_kernel(reference, kernel, (words, marker))
            .map_err(|refused| fail(&format!("the software device refused {refused}")))?;
        let refused = match &left {
            Outcome::Refused(why) => format!("the software device refused the kernel: {why}"),
            Outcome::Lost { serves: false, .. } => {
                String::from("the software device served nothing after losing the kernel")
            }
            Outcome::Unanswered => String::from("the software device never answered the kernel"),
            Outcome::Ran(words) => match marked_at(words, marker) {
                Some(at) => {
                    format!("word {at} on the software device holds its neighbour's marker")
                }
                None => return Ok(left),
            },
            Outcome::Lost { .. } => return Ok(left),
        };
        Err(fail(&refused))
    }

    /// How a GPU that answered as the software device did is said to agree.
    fn agreement(answered: &Outcome) -> String {
        match answered {
            Outcome::Lost { loss, .. } => format!(
                "agrees with the software device: each lost the kernel as {}, and served on",
                lost(*loss)
            ),
            Outcome::Ran(_) | Outcome::Refused(_) | Outcome::Unanswered => {
                String::from("agrees with the software device")
            }
        }
    }

    /// The kernel `file` holds, admitted; or the status its refusal ends the
    /// command with, the refusal stated.
    fn read(file: &str) -> Result<Kernel, i32> {
        let bytes =
            tairix_rt::read_path_to_end(file.as_bytes(), MAX_FILE_BYTES).map_err(|raw| {
                let why = tairix_abi::Errno::from_syscall(raw);
                refuse(&format!("{file}: {why}"))
            })?;
        if bytes.len() > MAX_FILE_BYTES {
            return Err(refuse(&format!("{file}: longer than any kernel may be")));
        }
        match Source::of(&bytes) {
            None => Err(refuse(&format!(
                "{file}: neither a SPIR-V module nor WGSL source"
            ))),
            Some(Source::Spirv(module)) => {
                Kernel::decode(module).map_err(|refused| refuse(&format!("{file}: {refused}")))
            }
            Some(Source::Wgsl(source)) => compiled(file, source),
        }
    }

    /// The WGSL kernel `source` compiled in a sandbox worker and admitted
    /// here, every warning and note stated; or the status its refusal ends
    /// the command with.
    fn compiled(file: &str, source: &str) -> Result<Kernel, i32> {
        let mut sandbox =
            ParserSandbox::new(RtLauncher::own_binary(WORKER_MEMORY), tairix_rt::LogSink);
        let compiled = compile(&mut sandbox, source, &[]).map_err(|failure| match failure {
            CompileFailure::Source(error) => {
                state(file, &error);
                1
            }
            CompileFailure::TooLarge => refuse(&format!("{file}: longer than WGSL source may be")),
            CompileFailure::Sandbox(why) => {
                fail(&format!("{file}: the compiler's sandbox failed: {why}"))
            }
            CompileFailure::Fault(Fault::OutOfMemory) | CompileFailure::NoMemory => {
                fail(&format!("{file}: the compile ran out of memory"))
            }
            CompileFailure::Fault(Fault::Internal | Fault::MalformedRequest)
            | CompileFailure::ReplyMalformed => fail(&format!("{file}: the compiler failed")),
        })?;
        for diagnostic in &compiled.diagnostics {
            state(file, diagnostic);
        }
        Kernel::new(compiled.module).map_err(|refused| refuse(&format!("{file}: {refused}")))
    }

    /// `diagnostic` stated on `stderr` at its place in `file`.
    fn state(file: &str, diagnostic: &Diagnostic) {
        let severity = match diagnostic.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Info => "note",
        };
        write_stderr_line(format!(
            "{file}:{}:{}: {severity}: {}",
            diagnostic.line, diagnostic.column, diagnostic.message
        ));
    }
}

// On the host the program's real entry is not compiled, so this inert `main`
// keeps the crate building under the host tooling.
#[cfg(not(all(freestanding, feature = "program")))]
fn main() {}
