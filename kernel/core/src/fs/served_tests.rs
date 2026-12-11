extern crate std;

use alloc::sync::Arc;
use core::ptr::NonNull;
use std::sync::{Arc as StdArc, Mutex};
use std::vec;
use std::vec::Vec;

use tairix_abi::driver::filesystem::{
    DirVisit, FilesystemAttrsProvider, FilesystemRead, FilesystemStats, FilesystemWrite, NodeKind,
    Unpinned, VolumeHost,
};
use tairix_abi::fsserve::{
    decode_request, encode_request, Op, ServeOffer, Span, FSSERVE_REPLY_MAX, FSSERVE_REQUEST_MAX,
    FSSERVE_WINDOW_LEN,
};
use tairix_abi::sysinfo::MountAvailability;
use tairix_abi::time::Time64;
use tairix_abi::{DriverError, DriverHandle};
use tairix_caps::CapabilitySet;
use tairix_fsserve::{Clock, ServedHost, Server, Window as ServedWindow};
use tairix_kernel_ipc::{CallEndpoint, CallEndpointLimits, EndpointId, ReceivedCall};
use tairix_kernel_sec::{ProcessId, TaskCapabilities, UserId};
use tairix_log::Sink;

use super::{shows_life, HoldCall, Liveness, ServedFs, ServerActivity, Unsettled};
use crate::fs::memfs::{RwMockFs, ADMIN_RECORD};
use crate::fs::wrapper_conformance::{
    assert_attrs_forwards, assert_read_forwards, assert_security_forwards, assert_stats_forwards,
    assert_write_forwards_keeping_its_timer, fixture,
};
use crate::sharedreg::KernelHold;
use crate::test_boot::{serve_next, HostBoot, StoppableTask};

struct NullSink;

impl Sink for NullSink {
    fn write_event(&self, _event: &tairix_log::Event<'_>) {}
}

static SINK: NullSink = NullSink;

struct TestClock;

impl Clock for TestClock {
    fn now_ns(&self) -> Option<u64> {
        None
    }

    fn wall_time(&self) -> Option<Time64> {
        None
    }
}

fn fresh_endpoint_id() -> u64 {
    static NEXT: core::sync::atomic::AtomicU64 =
        core::sync::atomic::AtomicU64::new(0xF55E_7E57_0000_0000);
    NEXT.fetch_add(1, core::sync::atomic::Ordering::Relaxed)
}

fn caps(process: u64) -> TaskCapabilities {
    TaskCapabilities::derive(
        ProcessId(process),
        UserId(0),
        CapabilitySet::empty(),
        CapabilitySet::empty(),
        &SINK,
    )
    .expect("derived")
}

fn endpoint() -> Arc<CallEndpoint> {
    let endpoint = Arc::new(
        CallEndpoint::create(
            EndpointId(fresh_endpoint_id()),
            &caps(0x7E57_0002),
            CapabilitySet::empty(),
            CapabilitySet::empty(),
            CallEndpointLimits {
                max_request: u32::try_from(FSSERVE_REQUEST_MAX).unwrap(),
                max_reply: u32::try_from(FSSERVE_REPLY_MAX).unwrap(),
                per_sender: 4,
            },
            tairix_abi::RLIMIT_INFINITY,
            &SINK,
        )
        .expect("endpoint"),
    );
    crate::callreg::register(Arc::clone(&endpoint), &SINK).expect("register");
    endpoint
}

/// The window a test leaks for the proxy and its server to share, each
/// touching a span only while the protocol gives it that span's turn.
#[derive(Clone, Copy)]
struct Window(NonNull<u8>, usize);

// SAFETY: leaked test memory alive for the process; the request/reply
// protocol alternates access to it.
unsafe impl Send for Window {}

impl Window {
    fn leak() -> Self {
        Self::leak_of(FSSERVE_WINDOW_LEN)
    }

    fn leak_of(len: usize) -> Self {
        Self(
            NonNull::new(crate::forever(vec![0u8; len].into_boxed_slice()).as_mut_ptr())
                .expect("a window"),
            len,
        )
    }

    fn hold(self) -> KernelHold {
        KernelHold::for_test(self.0, self.1)
    }
}

impl ServedWindow for Window {
    fn span(&mut self, span: Span) -> Option<&mut [u8]> {
        let range = span.range();
        if range.end > self.1 {
            return None;
        }
        // SAFETY: the range lies within the `self.1` bytes leaked for the
        // process, and the proxy leaves a call's span alone while the call is
        // in service, using only other lanes' spans, so this borrow of it is
        // the only one in use.
        Some(unsafe {
            core::slice::from_raw_parts_mut(self.0.as_ptr().add(range.start), range.len())
        })
    }
}

/// How the test server answers: honestly through `lib/fsserve`, or with a
/// reply a tamper rewrites.
type Tamper = std::boxed::Box<dyn FnMut(Op, &mut [u8], &mut usize) + Send>;

/// A served volume under test: the proxy, its server task, and what the
/// server saw.
struct Served {
    fs: ServedFs,
    endpoint: Arc<CallEndpoint>,
    activity: Arc<ServerActivity>,
    seen: StdArc<Mutex<Vec<Op>>>,
    server: Option<StoppableTask>,
    /// The driver and window a server not yet started will serve.
    waiting: Option<(RwMockFs, Window)>,
}

impl Served {
    fn new(inner: RwMockFs, tamper: Option<Tamper>) -> Self {
        Self::build(inner, tamper, FSSERVE_REPLY_MAX)
    }

    fn honest(inner: RwMockFs) -> Self {
        Self::new(inner, None)
    }

    /// An honest server whose replies hold at most `reply_len` bytes, so a
    /// listing spans batches without the protocol's whole bound of entries.
    fn replying_within(inner: RwMockFs, reply_len: usize) -> Self {
        Self::build(inner, None, reply_len)
    }

    fn build(inner: RwMockFs, tamper: Option<Tamper>, reply_len: usize) -> Self {
        let mut served = Self::stopped(inner);
        served.start(tamper, reply_len);
        served
    }

    /// A volume whose server has not started, so nothing answers its calls,
    /// on a boot the calling thread becomes the first task of.
    fn stopped(mut inner: RwMockFs) -> Self {
        let _boot = HostBoot::claim();
        let endpoint = endpoint();
        let window = Window::leak();
        let offer = ServeOffer {
            root: inner.root(),
            name_matching: inner.name_matching(),
            node_identity: inner.node_identity(),
            attrs: inner.attrs_fs().is_some(),
            title: true,
            title_apart: false,
            write_refusal: None,
            format: tairix_abi::volume::FormatName::Ext4,
        };
        let activity = Arc::new(ServerActivity::default());
        let fs = ServedFs::new(&endpoint, window.hold(), offer, &activity, &SINK).expect("a proxy");
        Self {
            fs,
            endpoint,
            activity,
            seen: StdArc::new(Mutex::new(Vec::new())),
            server: None,
            waiting: Some((inner, window)),
        }
    }

    /// Start the server, each reply rewritten by `tamper` and held to
    /// `reply_len` bytes.
    fn start(&mut self, tamper: Option<Tamper>, reply_len: usize) {
        let (inner, window) = self.waiting.take().expect("a server not yet started");
        let endpoint = Arc::clone(&self.endpoint);
        let seen = StdArc::clone(&self.seen);
        self.server = Some(serve(endpoint, window, inner, tamper, seen, reply_len));
    }

    fn ops(&self) -> Vec<Op> {
        self.seen.lock().unwrap().clone()
    }
}

impl Drop for Served {
    fn drop(&mut self) {
        drop(self.endpoint.destroy(&SINK));
        if let Some(server) = self.server.take() {
            server.stop();
        }
    }
}

/// Serve `inner` over `endpoint` through `lib/fsserve` from a task of the
/// calling thread's boot until it is stopped or the endpoint goes: each reply
/// held to `reply_len` bytes and rewritten by `tamper`, and the op of every
/// call recorded in `seen`.
fn serve(
    endpoint: Arc<CallEndpoint>,
    mut window: Window,
    inner: RwMockFs,
    mut tamper: Option<Tamper>,
    seen: StdArc<Mutex<Vec<Op>>>,
    reply_len: usize,
) -> StoppableTask {
    HostBoot::current().spawn_until_stopped(move |stopped| {
        let host = ServedHost::new(TestClock);
        let mut server = Server::new(inner, &host).expect("a server");
        let mut out = vec![0u8; reply_len];
        let mut answer = |call: &ReceivedCall, out: &mut [u8]| {
            let op = decode_request(&call.request).map(|(_, r)| r.op());
            if let Ok(op) = op {
                seen.lock().unwrap().push(op);
            }
            let mut len = server.answer(&call.request, &mut window, out);
            if let (Some(tamper), Ok(op)) = (tamper.as_mut(), op) {
                tamper(op, out, &mut len);
            }
            len
        };
        while serve_next(&endpoint, &mut out, &SINK, stopped, &mut answer).is_ok() {}
    })
}

#[test]
fn the_proxy_forwards_the_whole_driver_surface() {
    let mut served = Served::honest(fixture());
    assert_read_forwards(&mut served.fs);
    assert_write_forwards_keeping_its_timer(&mut served.fs);
    assert_security_forwards(&mut served.fs);
    assert_stats_forwards(&mut served.fs);
    assert_attrs_forwards(&mut served.fs);
    crate::fs::wrapper_conformance::assert_label_forwards(&mut served.fs);
}

#[test]
fn lanes_carry_calls_at_once_each_through_its_own_span() {
    use tairix_abi::fsserve::{Lanes, Request};
    let boot = HostBoot::claim();
    let lanes = Lanes::new(2, 64 * 1024).unwrap();
    let mut inner = RwMockFs::new();
    let root = inner.root();
    let offer = ServeOffer {
        root,
        name_matching: inner.name_matching(),
        node_identity: inner.node_identity(),
        attrs: inner.attrs_fs().is_some(),
        title: true,
        title_apart: false,
        write_refusal: None,
        format: tairix_abi::volume::FormatName::Smb3,
    };
    let endpoint = endpoint();
    let window = Window::leak_of(lanes.window_len());
    let activity = Arc::new(ServerActivity::default());
    let mut proxies = ServedFs::lanes(
        &endpoint,
        &Arc::new(window.hold()),
        lanes,
        offer,
        &activity,
        &Arc::new(super::ServedState::default()),
        &SINK,
    )
    .expect("the lanes");
    assert_eq!(proxies.len(), 2);
    let spans = StdArc::new(Mutex::new(Vec::new()));
    let server = {
        let endpoint = Arc::clone(&endpoint);
        let spans = StdArc::clone(&spans);
        let mut window = window;
        boot.spawn_until_stopped(move |stopped| {
            let host = ServedHost::new(TestClock);
            let mut server = Server::new(inner, &host).expect("a server");
            let mut out = vec![0u8; FSSERVE_REPLY_MAX];
            let mut answer = |call: &ReceivedCall, out: &mut [u8]| {
                if let Ok((_, request)) = decode_request(&call.request) {
                    if let Some(span) = request.span() {
                        spans.lock().unwrap().push(span.offset());
                    }
                    assert!(!matches!(request, Request::Release { .. }));
                }
                server.answer(&call.request, &mut window, out)
            };
            while serve_next(&endpoint, &mut out, &SINK, stopped, &mut answer).is_ok() {}
        })
    };
    let workers: Vec<_> = proxies
        .drain(..)
        .enumerate()
        .map(|(index, mut fs)| {
            boot.spawn(move || {
                let name = std::format!("lane-{index}");
                let file = fs
                    .create(root, name.as_bytes(), NodeKind::RegularFile, &ADMIN_RECORD)
                    .unwrap();
                let len = 64 * 1024 * 3 + 5;
                let shift = u8::try_from(index).unwrap();
                let mut body = (0..251u8)
                    .map(|b| b.wrapping_add(shift))
                    .collect::<Vec<u8>>()
                    .repeat(len / 251 + 1);
                body.truncate(len);
                assert_eq!(fs.write_at(file, 0, &body), Ok(len));
                let mut back = vec![0u8; len];
                assert_eq!(fs.read_at(file, 0, &mut back), Ok(len));
                assert_eq!(back, body, "lane {index} read back what it wrote");
            })
        })
        .collect();
    for worker in workers {
        worker.join();
    }
    drop(endpoint.destroy(&SINK));
    server.stop();
    let spans = spans.lock().unwrap();
    assert!(spans.iter().all(|at| *at == 0 || *at == 64 * 1024));
    assert!(spans.contains(&0) && spans.contains(&(64 * 1024)));
}

#[test]
fn lanes_are_held_to_the_window_they_divide() {
    use tairix_abi::fsserve::Lanes;
    let lanes = Lanes::new(4, 64 * 1024).unwrap();
    let inner = RwMockFs::new();
    let offer = ServeOffer {
        root: inner.root(),
        name_matching: inner.name_matching(),
        node_identity: inner.node_identity(),
        attrs: false,
        title: false,
        title_apart: false,
        write_refusal: None,
        format: tairix_abi::volume::FormatName::Smb3,
    };
    let built = ServedFs::lanes(
        &endpoint(),
        &Arc::new(Window::leak_of(2 * 64 * 1024).hold()),
        lanes,
        offer,
        &Arc::new(ServerActivity::default()),
        &Arc::new(super::ServedState::default()),
        &SINK,
    );
    assert_eq!(built.err(), Some(tairix_abi::Errno::LengthOutOfRange));
}

#[test]
fn file_data_larger_than_the_window_crosses_in_several_calls() {
    let mut served = Served::honest(RwMockFs::new());
    let root = served.fs.root();
    let file = served
        .fs
        .create(root, b"big", NodeKind::RegularFile, &ADMIN_RECORD)
        .unwrap();
    let len = FSSERVE_WINDOW_LEN * 2 + 77;
    // A prime period, so a chunk landing at the wrong offset reads wrong;
    // repeated by doubling copies, as a byte at a time it is minutes
    // interpreted.
    let mut body = (0..251u8).collect::<Vec<u8>>().repeat(len / 251 + 1);
    body.truncate(len);
    assert_eq!(served.fs.write_at(file, 0, &body), Ok(body.len()));
    let mut back = vec![0u8; body.len() + 10];
    assert_eq!(served.fs.read_at(file, 0, &mut back), Ok(body.len()));
    assert_eq!(&back[..body.len()], &body[..]);
    let writes = served.ops().iter().filter(|op| **op == Op::WriteAt).count();
    assert_eq!(writes, 3, "a window's worth per call");
    // Reading from past the end is end of file at once.
    assert_eq!(
        served
            .fs
            .read_at(file, body.len() as u64 + 1, &mut back[..16]),
        Ok(0)
    );
}

#[test]
fn a_listing_spanning_batches_is_handed_over_once_and_resumes_where_it_stopped() {
    let mut inner = RwMockFs::new();
    let root = inner.root();
    let mut names: Vec<Vec<u8>> = (0..40)
        .map(|n| std::format!("listed-entry-{n:03}").into_bytes())
        .collect();
    for name in &names {
        inner
            .create(root, name, NodeKind::RegularFile, &ADMIN_RECORD)
            .unwrap();
    }
    names.sort();
    // A reply a fraction of the protocol's bound spans batches with a few
    // dozen entries rather than the bound's worth.
    let mut served = Served::replying_within(inner, 2048);
    let mut seen = Vec::new();
    served
        .fs
        .read_dir(root, 0, &[], &mut |_, name| {
            seen.push(name.to_vec());
            DirVisit::Take
        })
        .unwrap();
    seen.sort();
    assert_eq!(seen, names);
    let batches = served.ops().iter().filter(|op| **op == Op::ReadDir).count();
    assert!(batches >= 3, "the listing spans several replies");
    // Equal entries pack every reply but the last alike, so fewer replies
    // than entries puts two or more in the first: a stop after one is
    // mid-batch.
    assert!(batches < names.len(), "a reply holds several entries");
    let mut first = Vec::new();
    let mut at = 0;
    let mut after = Vec::new();
    served
        .fs
        .read_dir(root, 0, &[], &mut |entry, name| {
            if !first.is_empty() {
                return DirVisit::Stop;
            }
            first.push(name.to_vec());
            at = entry.next_cursor;
            after = name.to_vec();
            DirVisit::Take
        })
        .unwrap();
    let mut rest = Vec::new();
    served
        .fs
        .read_dir(root, at, &after, &mut |_, name| {
            rest.push(name.to_vec());
            DirVisit::Take
        })
        .unwrap();
    first.extend(rest);
    first.sort();
    assert_eq!(first, names, "each entry exactly once across the stop");
}

#[test]
fn a_malformed_reply_fails_the_call_and_degrades_the_volume_until_a_clean_one() {
    fn garble_stats(op: Op, out: &mut [u8], len: &mut usize) {
        if op == Op::Stats {
            out[*len - 1] ^= 0xFF;
            *len -= 3;
        }
    }
    let mut served = Served::new(RwMockFs::new(), Some(std::boxed::Box::new(garble_stats)));
    let state = served.fs.state();
    assert_eq!(served.fs.stats(), Err(DriverError::DeviceFault));
    assert_eq!(state.availability(), MountAvailability::Degraded);
    let root = served.fs.root();
    assert!(served.fs.node_info(root).is_ok());
    assert_eq!(state.availability(), MountAvailability::Available);
}

#[test]
fn a_listing_that_never_advances_is_refused() {
    // The first batch is answered as continuing, and every later one is a
    // replay of it: resuming after its entry yields that entry again.
    let mut first: Option<Vec<u8>> = None;
    let stuck = move |op: Op, out: &mut [u8], len: &mut usize| {
        if op != Op::ReadDir {
            return;
        }
        match &first {
            None => {
                let trailer = *len - 5;
                out[trailer] = 0;
                first = Some(out[..*len].to_vec());
            }
            Some(replay) => {
                out[..replay.len()].copy_from_slice(replay);
                *len = replay.len();
            }
        }
    };
    let mut inner = RwMockFs::new();
    let root = inner.root();
    inner
        .create(root, b"only", NodeKind::RegularFile, &ADMIN_RECORD)
        .unwrap();
    let mut served = Served::new(inner, Some(std::boxed::Box::new(stuck)));
    let mut taken = 0;
    let listed = served.fs.read_dir(root, 0, &[], &mut |_, _| {
        taken += 1;
        DirVisit::Take
    });
    // The first batch hands over its entry and asks for more from after it;
    // the second resumes from that same entry, which is no progress.
    assert_eq!(listed, Err(DriverError::DeviceFault));
    assert_eq!(taken, 2);
}

#[test]
fn a_quarantined_window_is_released_before_file_data_moves_again() {
    let mut served = Served::honest(RwMockFs::new());
    let root = served.fs.root();
    let file = served
        .fs
        .create(root, b"f", NodeKind::RegularFile, &ADMIN_RECORD)
        .unwrap();
    served.fs.write_at(file, 0, b"data").unwrap();
    served.fs.quarantined = true;
    // A call that moves no data needs no release.
    served.fs.node_info(file).unwrap();
    assert!(served.fs.quarantined);
    let mut back = [0u8; 4];
    assert_eq!(served.fs.read_at(file, 0, &mut back), Ok(4));
    assert!(!served.fs.quarantined);
    let ops = served.ops();
    let tail = &ops[ops.len() - 3..];
    assert_eq!(tail, &[Op::NodeInfo, Op::Release, Op::ReadAt]);
    served.fs.quarantined = true;
    served.fs.write_at(file, 0, b"atad").unwrap();
    let ops = served.ops();
    assert_eq!(&ops[ops.len() - 2..], &[Op::Release, Op::WriteAt]);
}

#[test]
fn a_driver_whose_endpoint_is_gone_reads_as_an_offline_device() {
    let mut served = Served::honest(RwMockFs::new());
    drop(served.endpoint.destroy(&SINK));
    let root = served.fs.root();
    assert_eq!(served.fs.node_info(root), Err(DriverError::DeviceOffline));
}

#[test]
fn the_drivers_reported_state_reaches_the_kernel() {
    struct Reserve(Mutex<Vec<bool>>);
    impl VolumeHost for Reserve {
        fn now_ns(&self) -> Option<u64> {
            None
        }
        fn wall_time(&self) -> Option<Time64> {
            None
        }
        fn writeback_due(&self, _: DriverHandle, _: Option<u64>) {
            panic!("a served volume never reports a commit deadline to the kernel");
        }
        fn reserve_crossed(&self, _: DriverHandle, in_reserve: bool) {
            self.0.lock().unwrap().push(in_reserve);
        }
    }
    fn reserve_and_unpublished(_: Op, out: &mut [u8], _: &mut usize) {
        out[3] = 0b11;
    }
    let host: &'static Reserve =
        crate::forever(std::boxed::Box::new(Reserve(Mutex::new(Vec::new()))));
    let mut served = Served::new(
        RwMockFs::new(),
        Some(std::boxed::Box::new(reserve_and_unpublished)),
    );
    served
        .fs
        .set_volume_host(DriverHandle::from_raw(5).unwrap(), host);
    let state = served.fs.state();
    assert!(!state.holds_unpublished());
    served.fs.flush().unwrap();
    assert!(state.holds_unpublished());
    served.fs.flush().unwrap();
    assert_eq!(
        *host.0.lock().unwrap(),
        vec![true],
        "told once, on the edge"
    );
}

#[test]
fn a_driver_shows_life_inside_a_transfer_or_by_finishing_one() {
    assert!(shows_life(Some(3), None), "inside a transfer");
    assert!(shows_life(None, Some(3)), "finished the one it was in");
    assert!(shows_life(Some(3), Some(4)), "finished one in between");
    assert!(!shows_life(Some(3), Some(3)), "nothing since");
}

#[test]
fn activity_counts_a_transfer_once_it_ends() {
    let activity = ServerActivity::default();
    let before = activity.mark();
    let guard = activity.enter();
    assert_eq!(activity.mark(), None);
    drop(guard);
    assert!(shows_life(before, activity.mark()));
}

#[test]
fn a_server_with_no_volume_grant_shows_life_by_saying_so() {
    let activity = ServerActivity::default();
    let before = activity.mark();
    assert!(!shows_life(before, activity.mark()), "nothing yet");
    activity.touch();
    assert!(shows_life(before, activity.mark()));
}

#[test]
fn every_offer_is_named_afresh() {
    let first = super::mint_offer().expect("an id");
    let second = super::mint_offer().expect("another");
    assert!(second > first, "never reused in a boot");
}

/// Post `call` as the proxy does and leave it unsettled under `liveness`, as
/// a kill or a stall of its caller would.
fn abandon(fs: &mut ServedFs, call: HoldCall, liveness: Liveness) {
    let len = encode_request(&call.request(), fs.class, &mut fs.frame).expect("encodes");
    let ticket = fs.post(len, HostBoot::current().task()).expect("posts");
    fs.unsettled = Some(Unsettled::Asked {
        ticket,
        call,
        liveness,
    });
}

/// A pin abandoned unanswered is waited out before the next call, and the
/// hold it was granted, which no descriptor owns, is let go: the node's count
/// is the kernel's own again.
#[test]
fn an_abandoned_pin_is_waited_out_and_a_hold_it_was_granted_let_go() {
    let mut served = Served::honest(RwMockFs::new());
    let root = served.fs.root();
    let file = served
        .fs
        .create(root, b"f", NodeKind::RegularFile, &ADMIN_RECORD)
        .unwrap();
    abandon(&mut served.fs, HoldCall::Pin(file), Liveness::from(None, 0));
    served.fs.node_info(file).unwrap();
    let ops = served.ops();
    assert_eq!(&ops[ops.len() - 3..], &[Op::Pin, Op::Unpin, Op::NodeInfo]);
    assert!(served.fs.unsettled.is_none());
    let held = served.fs.pin(file).unwrap();
    assert_eq!(
        served.fs.unpin(held),
        Ok(Unpinned::Released),
        "one hold, not two"
    );
}

/// A release abandoned unanswered is waited out too, and owes nothing.
#[test]
fn an_abandoned_release_is_waited_out_and_owes_nothing() {
    let mut served = Served::honest(RwMockFs::new());
    let root = served.fs.root();
    let file = served
        .fs
        .create(root, b"f", NodeKind::RegularFile, &ADMIN_RECORD)
        .unwrap();
    let held = served.fs.pin(file).unwrap();
    abandon(
        &mut served.fs,
        HoldCall::Unpin(held),
        Liveness::from(None, 0),
    );
    served.fs.node_info(file).unwrap();
    let ops = served.ops();
    assert_eq!(&ops[ops.len() - 2..], &[Op::Unpin, Op::NodeInfo]);
    assert_eq!(
        served.fs.unpin(held),
        Err(DriverError::NotFound),
        "the release landed"
    );
}

/// A kill abandons the wait on a call on the driver's holds as on any other,
/// without withdrawing it: the call after settles it, letting go of the pin
/// the driver granted once its caller was gone.
#[test]
fn a_kill_abandons_a_hold_call_that_the_next_call_settles() {
    let _kills = crate::procsignal::running_kill_test_lock();
    let mut served = Served::stopped(RwMockFs::new());
    let task = HostBoot::current().task();
    let root = served.fs.root();
    crate::procsignal::clear_kill_gate(task);
    crate::procsignal::install_gate(task, ProcessId(task)).expect("a gate installs");
    let death = crate::procsignal::DeferredTeardown::Exit {
        process: ProcessId(task),
        status: 137,
    };
    let claims = crate::procsignal::claimed_kills(None, death, None);
    assert_eq!(claims.len(), 1);
    assert_eq!(served.fs.pin(root), Err(DriverError::Interrupted));
    assert!(matches!(
        served.fs.unsettled,
        Some(Unsettled::Asked {
            call: HoldCall::Pin(_),
            ..
        })
    ));
    crate::procsignal::clear_kill_gate(task);
    served.start(None, FSSERVE_REPLY_MAX);
    served.fs.node_info(root).unwrap();
    assert_eq!(served.ops(), [Op::Pin, Op::Unpin, Op::NodeInfo]);
    let held = served.fs.pin(root).unwrap();
    assert_eq!(
        served.fs.unpin(held),
        Ok(Unpinned::Released),
        "one hold, not two"
    );
}

/// A hold call whose driver is found stopped fails every later call at once,
/// unposted, recording the stall once, until the driver shows life and
/// answers it.
#[test]
fn a_stalled_hold_call_fails_later_calls_at_once_until_it_is_answered() {
    let mut served = Served::stopped(RwMockFs::new());
    let root = served.fs.root();
    let stopped = Liveness::from(served.activity.mark(), 0);
    let judged = Liveness {
        judged_at: 0,
        ..stopped
    };
    abandon(&mut served.fs, HoldCall::Pin(root), judged);
    for _ in 0..2 {
        assert_eq!(served.fs.node_info(root), Err(DriverError::TimedOut));
    }
    assert!(matches!(
        served.fs.unsettled,
        Some(Unsettled::Asked { liveness, .. }) if liveness.recorded
    ));
    assert_eq!(
        served.fs.state().availability(),
        MountAvailability::Degraded
    );
    assert_eq!(
        served.endpoint.outstanding(),
        1,
        "nothing after the pin was posted"
    );
    served.start(None, FSSERVE_REPLY_MAX);
    drop(served.activity.enter());
    served.fs.node_info(root).unwrap();
    assert_eq!(served.ops(), [Op::Pin, Op::Unpin, Op::NodeInfo]);
}

/// A release that never reached the driver answers busy, so its registration
/// keeps it, and a pin owed back stays owed until it can be sent.
/// A call whose caller no scheduler can park is refused, rather than left to
/// spin: with no scheduler it posts nothing, and with a park that fails it
/// withdraws the call and quarantines the window the driver may still write.
#[test]
fn a_call_no_scheduler_can_park_fails_closed_and_withdraws() {
    let mut served = Served::stopped(RwMockFs::new());
    let root = served.fs.root();
    let boot = HostBoot::current();
    let refused = std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let _unparkable = boot.enter_unparkable();
                served.fs.node_info(root).err()
            })
            .join()
            .unwrap()
    });
    assert_eq!(refused, Some(DriverError::NotImplemented));
    assert_eq!(served.endpoint.outstanding(), 0, "the call was withdrawn");
    assert!(
        served.fs.quarantined,
        "the driver may still write its window"
    );
    let unscheduled = std::thread::scope(|scope| {
        scope
            .spawn(|| served.fs.node_info(root).err())
            .join()
            .unwrap()
    });
    assert_eq!(unscheduled, Some(DriverError::NotImplemented));
    assert_eq!(served.endpoint.outstanding(), 0, "nothing was posted");
}

#[test]
fn what_never_reached_the_driver_is_kept_to_be_sent() {
    let mut served = Served::honest(RwMockFs::new());
    let root = served.fs.root();
    let file = served
        .fs
        .create(root, b"f", NodeKind::RegularFile, &ADMIN_RECORD)
        .unwrap();
    let held = served.fs.pin(file).unwrap();
    drop(served.endpoint.destroy(&SINK));
    assert_eq!(served.fs.unpin(held), Err(DriverError::Busy));
    served.fs.unsettled = Some(Unsettled::Owed(held));
    assert_eq!(served.fs.node_info(file), Err(DriverError::DeviceOffline));
    assert!(matches!(served.fs.unsettled, Some(Unsettled::Owed(owed)) if owed == held));
}

#[test]
fn a_served_volume_reads_at_the_worse_of_its_standing_and_its_conduct() {
    let state = super::ServedState::default();
    assert_eq!(state.availability(), MountAvailability::Available);
    let generation = || {
        crate::notice::generation(
            tairix_abi::NoticeTopic::Mounts,
            &crate::seat::NULL_SEAT_REGISTRY,
        )
    };
    let before = generation();
    state.set_standing(tairix_abi::netattach::Standing::Reconnecting);
    assert_eq!(state.availability(), MountAvailability::Recovering);
    assert!(
        generation() > before,
        "a listing following the mount table is told"
    );
    state.set_degraded(true);
    assert_eq!(
        state.availability(),
        MountAvailability::Recovering,
        "a reconnecting server outranks a stalled reply"
    );
    state.set_standing(tairix_abi::netattach::Standing::Reconnected);
    assert_eq!(state.availability(), MountAvailability::Degraded);
    state.set_standing(tairix_abi::netattach::Standing::Unreachable);
    assert_eq!(state.availability(), MountAvailability::Unreachable);
}

/// Only what the mount table reads wakes its followers: a change the worse
/// reading hides, or one that changes nothing, is not news.
#[test]
fn a_served_volume_announces_only_what_its_listing_shows() {
    use tairix_abi::netattach::Standing;
    let state = super::ServedState::default();
    let standing = |to| move |listing: super::Listing| listing.with_standing(to);
    let conduct = |bad| move |listing: super::Listing| listing.with_degraded(bad);
    assert!(
        !state.relist(standing(Standing::Reconnected)),
        "reached already"
    );
    assert!(state.relist(standing(Standing::Unreachable)));
    assert!(
        !state.relist(conduct(true)),
        "a stalled reply hides behind an unreachable server"
    );
    assert!(!state.relist(conduct(true)), "degraded already");
    assert!(
        state.relist(standing(Standing::Reconnected)),
        "reached again, the stall shows"
    );
    assert_eq!(state.availability(), MountAvailability::Degraded);
    assert!(state.relist(conduct(false)));
    assert_eq!(state.availability(), MountAvailability::Available);
}

/// A volume offered and not yet in the mount table tells its followers
/// nothing of how it stands; once listed, a move is news, and what it moved
/// through meanwhile is what the table then reads.
///
/// Regression: a standing reported on an offer no table listed woke every
/// follower of the mount table for nothing.
#[test]
fn a_volume_not_yet_listed_tells_no_follower() {
    use tairix_abi::netattach::Standing;
    let state = super::ServedState::unlisted();
    let standing = |to| move |listing: super::Listing| listing.with_standing(to);
    assert!(
        !state.relist(standing(Standing::Unreachable)),
        "no one to tell"
    );
    assert_eq!(state.availability(), MountAvailability::Unreachable);
    state.list();
    assert_eq!(state.availability(), MountAvailability::Unreachable, "kept");
    assert!(
        state.relist(standing(Standing::Reconnected)),
        "listed, it is news"
    );
}

/// Every word the listing can hold reads as a standing, the one no writer
/// spells reading as the worst.
#[test]
fn a_listing_word_no_writer_spells_reads_as_unreachable() {
    let listing = super::Listing(super::Listing::STANDING);
    assert_eq!(listing.availability(), MountAvailability::Unreachable);
}
