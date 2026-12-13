//! What the served runtime takes when memory runs short. A held wait keeps
//! the room for its answer from the moment it is held, and every reply is
//! framed in place, so the runtime answers one that times out, settles or
//! finds its context lost however short of memory it is — it neither spins on
//! a timeout it cannot answer, nor leaves a landed value unanswered, nor names
//! a loss as a want of memory. A request refused for want of memory leaves
//! its client's bounds as it found them.

use std::sync::Arc;
use std::vec::Vec;

use tairix_abi::gpu::{
    decode_reply, GpuError, GpuOp, GpuRequest, GpuStatus, GPU_REGION_MIN, MAX_CLIENT_EXPORTS,
};
use tairix_abi::Duration64;
use tairix_fuzzseed::meter::{refusing_after, Metered};
use tairix_gpu::testing::{Loopback, Step};
use tairix_gpu::{AllocationDesc, BufferDesc, BufferUsage, ContextDesc, Error, Loss, Submission};

#[global_allocator]
static ALLOCATOR: Metered = Metered;

const MEMORY: u64 = 1 << 28;

/// The waits each test holds at once.
const WAITS: usize = 3;

/// A client's session: a context, a timeline, a wait on it timing out, and
/// the timeline signalled.
fn waiting_session() -> Vec<Step> {
    let loopback = Loopback::new(MEMORY, Arc::new(tairix_parallel::Serial), None).expect("served");
    {
        let client = loopback.connect(1, GPU_REGION_MIN).expect("connected");
        let context = client
            .create_context(&ContextDesc::default())
            .expect("a context");
        let timeline = context.create_timeline(0).expect("a timeline");
        assert_eq!(
            timeline.wait(1, Duration64::from_secs(1)),
            Err(Error::TimedOut)
        );
        timeline.signal(1).expect("signalled");
    }
    loopback.take_journal()
}

/// A client's session: a context, an allocation, and its memory exported.
fn exporting_session() -> Vec<Step> {
    let loopback = Loopback::new(MEMORY, Arc::new(tairix_parallel::Serial), None).expect("served");
    {
        let client = loopback.connect(1, GPU_REGION_MIN).expect("connected");
        let context = client
            .create_context(&ContextDesc::default())
            .expect("a context");
        let memory = context
            .allocate(&AllocationDesc {
                size: 4096,
                memory_type: 0,
            })
            .expect("an allocation");
        drop(memory.export().expect("an export"));
    }
    loopback.take_journal()
}

fn op(step: &Step) -> GpuOp {
    GpuRequest::decode(&step.frame).expect("a request").op
}

/// A fresh served device `steps` up to their first `upto` were sent to, each
/// answered as it was.
fn replayed_to(steps: &[Step], upto: GpuOp) -> Arc<Loopback> {
    let loopback = Loopback::new(MEMORY, Arc::new(tairix_parallel::Serial), None).expect("served");
    let grant = loopback.grant(1, GPU_REGION_MIN);
    let upto = steps
        .iter()
        .position(|step| op(step) == upto)
        .expect("sent");
    for step in &steps[..upto] {
        for (at, bytes) in &step.writes {
            loopback.write_region(grant, *at, bytes);
        }
        let served = loopback.serve(step.proc, &step.frame);
        assert_eq!(served.replies, [(served.ticket, step.reply.clone())]);
    }
    loopback
}

/// The frame of the first of `steps` sending `wanted`.
fn frame(steps: &[Step], wanted: GpuOp) -> Vec<u8> {
    steps
        .iter()
        .find(|step| op(step) == wanted)
        .map(|step| step.frame.clone())
        .expect("sent")
}

/// The waiting session replayed to its wait, and its wait and signal: frames
/// naming its timeline there too.
fn replayed() -> (Arc<Loopback>, Vec<u8>, Vec<u8>) {
    let steps = waiting_session();
    (
        replayed_to(&steps, GpuOp::Wait),
        frame(&steps, GpuOp::Wait),
        frame(&steps, GpuOp::Signal),
    )
}

/// What `replies` answered the `op` sent as `ticket`.
fn answered(replies: &[(u64, Vec<u8>)], ticket: u64, op: GpuOp) -> Result<(), GpuError> {
    let (_, reply) = replies
        .iter()
        .find(|(answered, _)| *answered == ticket)
        .expect("answered");
    match decode_reply(reply, op).expect("a reply").0 {
        GpuStatus::Ok => Ok(()),
        GpuStatus::Device(error) => Err(error),
        GpuStatus::Refused(errno) => panic!("refused: {errno:?}"),
    }
}

/// `WAITS` waits sent as `wait` and held: their tickets.
fn held(loopback: &Loopback, wait: &[u8]) -> Vec<u64> {
    let tickets = (0..WAITS).map(|_| loopback.send(1, wait)).collect();
    assert!(loopback.take_replies().is_empty(), "every wait is held");
    tickets
}

#[test]
fn waits_timing_out_are_answered_with_no_memory_to_spare() {
    let (loopback, wait, _) = replayed();
    let tickets = held(&loopback, &wait);
    loopback.hold_replies(WAITS).expect("room for the replies");
    assert!(
        refusing_after(0, || loopback.fall_due()),
        "the waits fell due"
    );
    let replies = loopback.take_replies();
    for ticket in tickets {
        assert_eq!(
            answered(&replies, ticket, GpuOp::Wait),
            Err(GpuError::TimedOut)
        );
    }
    assert!(!loopback.fall_due(), "nothing is left to fall due");
}

#[test]
fn waits_a_signal_settles_are_answered_with_no_memory_to_spare() {
    let (loopback, wait, signal) = replayed();
    let tickets = held(&loopback, &wait);
    let signalled = loopback.send(1, &signal);
    let replies = loopback.take_replies();
    assert_eq!(replies.len(), 1, "the signal answered, its waits not yet");
    assert_eq!(replies[0].0, signalled);
    loopback.hold_replies(WAITS).expect("room for the replies");
    refusing_after(0, || loopback.look());
    let replies = loopback.take_replies();
    for ticket in tickets {
        assert_eq!(answered(&replies, ticket, GpuOp::Wait), Ok(()));
    }
    assert!(!loopback.fall_due(), "no wait is left to time out");
}

#[test]
fn a_wait_whose_answer_has_no_room_is_refused_and_never_held() {
    let (loopback, wait, _) = replayed();
    loopback.hold_replies(1).expect("room for the reply");
    let ticket = refusing_after(0, || loopback.send(1, &wait));
    assert_eq!(
        answered(&loopback.take_replies(), ticket, GpuOp::Wait),
        Err(GpuError::OutOfMemory)
    );
    assert!(!loopback.fall_due(), "no wait is held");
}

#[test]
fn a_wait_on_a_lost_context_is_answered_lost_with_no_memory_to_spare() {
    const SIZE: u64 = 1 << 20;
    let loopback = Loopback::new(MEMORY, Arc::new(tairix_parallel::Serial), None).expect("served");
    let client = loopback.connect(1, GPU_REGION_MIN).expect("connected");
    let context = client
        .create_context(&ContextDesc::default())
        .expect("a context");
    let timeline = context.create_timeline(0).expect("a timeline");
    let memory = context
        .allocate(&AllocationDesc {
            size: SIZE,
            memory_type: 0,
        })
        .expect("an allocation");
    let buffer = context
        .create_buffer(
            &memory,
            &BufferDesc {
                offset: 0,
                size: SIZE,
                usage: BufferUsage::ALL,
            },
        )
        .expect("a buffer");
    let mut commands = context.command_buffer();
    commands.fill_buffer(&buffer, 0, SIZE, 1).expect("recorded");
    commands.fill_buffer(&buffer, 0, 64, 2).expect("recorded");
    let queue = context.queue(0, 0).expect("the transfer queue");
    // Every reading of the clock passes the deadline, so the second fill
    // finds the first has overrun it.
    loopback.step_clock(2_000_000_000);
    let _fence = queue
        .submit(&Submission {
            command_buffers: &[&commands],
            waits: &[],
            signals: &[],
            deadline: Duration64::from_secs(1),
        })
        .expect("admitted");
    loopback.step_clock(0);
    let lost = Err(Error::Lost(Loss::Overran));
    assert_eq!(timeline.wait(1, Duration64::from_secs(1)), lost);
    let wait = loopback
        .take_journal()
        .into_iter()
        .rfind(|step| op(step) == GpuOp::Wait)
        .expect("the wait sent")
        .frame;
    loopback.hold_replies(1).expect("room for the reply");
    let ticket = refusing_after(0, || loopback.send(1, &wait));
    let replies = loopback.take_replies();
    assert_eq!(answered(&replies, ticket, GpuOp::Wait), Err(GpuError::Lost));
}

#[test]
fn an_export_refused_for_memory_leaves_its_client_every_export_it_had() {
    let steps = exporting_session();
    let loopback = replayed_to(&steps, GpuOp::Export);
    let export = frame(&steps, GpuOp::Export);
    let mut granted = 0;
    // Refused at each of its requests for memory in turn, until one is filed.
    let filed = loop {
        loopback.hold_replies(1).expect("room for the reply");
        let ticket = refusing_after(granted, || loopback.send(1, &export));
        match answered(&loopback.take_replies(), ticket, GpuOp::Export) {
            Err(GpuError::OutOfMemory) => granted += 1,
            answer => break answer,
        }
    };
    assert_eq!(filed, Ok(()));
    let exported = || {
        let served = loopback.serve(1, &export);
        answered(&served.replies, served.ticket, GpuOp::Export)
    };
    for _ in 1..MAX_CLIENT_EXPORTS {
        assert_eq!(exported(), Ok(()));
    }
    assert_eq!(exported(), Err(GpuError::TooMany));
}
