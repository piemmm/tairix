//! What is timed, held to what it says it is: each job leaves what it should on the
//! software device, over pictures small enough to read whole. How long one takes is
//! the clock's to say, and what is told of that is held to clocks of the tests' own.

use alloc::string::ToString;
use alloc::sync::Arc;
use alloc::vec;
use core::cell::RefCell;
use core::sync::atomic::{AtomicU64, Ordering};

use tairix_abi::gpu::{GpuOp, GpuRequest};
use tairix_gpu::testing::{software_limited, Loopback};
use tairix_gpu::Limits;

use super::*;
use crate::tests::transfers;
use crate::{reference, DEFAULT_SUBGROUP_SIZE};

/// A clock that never moves: no deadline passes.
struct Still;

impl MonotonicClock for Still {
    fn now_ns(&self) -> u64 {
        0
    }
}

/// A clock a whole round on at each reading.
#[derive(Default)]
struct Rounds(AtomicU64);

impl MonotonicClock for Rounds {
    fn now_ns(&self) -> u64 {
        self.0.fetch_add(ROUND_NS, Ordering::Relaxed)
    }
}

/// Pictures a few of a tiled device's tiles across, and memory a little longer.
const SMALL: Size = Size {
    picture: (64, 32),
    memory: 16 << 10,
};
/// The bytes of one.
const PICTURE: usize = 64 * 32 * 4;

fn device() -> Device {
    reference(DEFAULT_SUBGROUP_SIZE, Arc::new(Still)).expect("a software device")
}

/// `len` bytes of opaque pixels, no two near each other alike.
fn opaque(len: usize) -> Vec<u8> {
    let pixel = |at: usize| {
        let [red, green, ..] = u32::try_from(at * 151 + 7).expect("small").to_le_bytes();
        [red, green, 0x55, 0xFF]
    };
    (0..len / 4).flat_map(pixel).collect()
}

/// A bench on `device` whose memory and picture read hold [`opaque`] pixels.
fn bench(device: &Device) -> Bench {
    let bench = Bench::new(device, SMALL).expect("made");
    let [(_, read), _] = &bench.buffers;
    let [(_, from), _] = bench.pictures.as_ref().expect("pictures");
    let mut commands = bench.context.command_buffer();
    commands
        .update_buffer(read, 0, &opaque(16 << 10))
        .expect("recorded");
    commands
        .copy_buffer_to_image(read, from, &[bench.whole()])
        .expect("recorded");
    submit(&bench.context, 0, &commands).expect("run");
    bench
}

/// What `bench`'s memory and picture written hold.
fn left(bench: &Bench, device: &Device) -> (Vec<u8>, Vec<u8>) {
    let memory = usize::try_from(SMALL.memory).expect("small");
    let size = SMALL.memory + PICTURE as u64;
    let near = near(device).expect("memory");
    let (held, out) =
        buffer(&bench.context, (near, size), BufferUsage::TRANSFER_DST).expect("room");
    let [_, (_, written)] = &bench.buffers;
    let [_, (_, to)] = bench.pictures.as_ref().expect("pictures");
    let mut commands = bench.context.command_buffer();
    let all = CopyRegion {
        src_offset: 0,
        dst_offset: 0,
        size: SMALL.memory,
    };
    commands
        .copy_buffer(written, &out, &[all])
        .expect("recorded");
    let after = BufferImageCopy {
        buffer_offset: SMALL.memory,
        ..bench.whole()
    };
    commands
        .copy_image_to_buffer(to, &out, &[after])
        .expect("recorded");
    submit(&bench.context, 0, &commands).expect("run");
    let mut bytes = vec![0; memory + PICTURE];
    held.read(0, &mut bytes).expect("read");
    let picture = bytes.split_off(memory);
    (bytes, picture)
}

/// Each job does what it is told as: to all of what it is told over, and to nothing
/// else.
#[test]
fn each_job_timed_leaves_what_it_says_it_does() {
    let device = device();
    let (memory, held) = (16 << 10, opaque(16 << 10));
    let translucent = |len: usize| TRANSLUCENT.to_le_bytes().repeat(len / 4);
    for task in Task::ALL {
        let bench = bench(&device);
        let untouched = left(&bench, &device);
        bench.run((task, 0), 2).expect("run");
        let (buffer, picture) = left(&bench, &device);
        let name = task.name();
        let mut wanted = untouched;
        match task {
            Task::Least => wanted.0[..4].copy_from_slice(&translucent(4)),
            Task::Fill => wanted.0 = translucent(memory),
            Task::Copy => wanted.0.clone_from(&held),
            // An opaque surface hides what it is laid over.
            Task::Out | Task::Lay => wanted.0[..PICTURE].copy_from_slice(&held[..PICTURE]),
            Task::In | Task::Across | Task::Draw => {
                wanted.1.copy_from_slice(&held[..PICTURE]);
            }
            Task::Clear => wanted.1 = [0, 255, 0, 255].repeat(PICTURE / 4),
        }
        assert!(buffer == wanted.0, "{name}: the memory");
        assert!(picture == wanted.1, "{name}: the picture");
    }
}

/// What is laid is translucent, so the program blends rather than copies.
#[test]
fn the_surface_laid_is_blended_with_what_lies_beneath() {
    let device = device();
    let bench = Bench::new(&device, SMALL).expect("made");
    bench.run((Task::Fill, 0), 1).expect("run");
    bench.run((Task::Lay, 0), 1).expect("run");
    let (surface, _) = left(&bench, &device);
    let [red, green, blue, alpha] = [0x10, 0x20, 0x40, 0x80].map(|under: u32| {
        // Over itself at an alpha of a half, give or take the dither.
        under + under * (255 - 0x80) / 255
    });
    for pixel in surface[..PICTURE].as_chunks::<4>().0 {
        for (left, wanted) in pixel.iter().zip([red, green, blue, alpha]) {
            assert!(u32::from(*left).abs_diff(wanted) <= 1, "{pixel:?}");
        }
    }
}

/// The least work is asked for again only once the last is done, so that what each
/// takes is all it costs; anything else is asked for a round at once.
#[test]
fn the_least_work_is_asked_for_one_at_a_time() {
    let served = Loopback::new(1 << 24, Arc::new(tairix_parallel::Serial), None).expect("served");
    let device = served.connect(1, 1 << 20).expect("connected");
    let bench = Bench::new(&device, SMALL).expect("made");
    for task in Task::ALL {
        served.take_journal();
        bench.run((task, 0), 4).expect("run");
        let sent = served.take_journal();
        let asked = sent.iter().filter(|step| {
            GpuRequest::decode(&step.frame).is_ok_and(|request| request.op == GpuOp::Submit)
        });
        let wanted = if task == Task::Least { 4 } else { 1 };
        assert_eq!(asked.count(), wanted, "{}", task.name());
    }
}

/// A guest that runs the command reads each time told by its name.
#[test]
fn what_is_told_is_what_a_guest_is_held_to() {
    let told = |task| Timed {
        task,
        size: Size::SCREEN,
        ns: 1,
    };
    let lines: Vec<_> = Task::ALL
        .iter()
        .map(|&task| alloc::format!("gpu 4: {}", told(task)))
        .collect();
    let answer = lines.join("\n");
    assert!(
        tairix_test_shadercheck::times_everything(&answer),
        "{answer}"
    );
}

/// A device that runs everything is timed at everything, in order; one that moves
/// memory alone at that, the rest named.
#[test]
fn a_device_is_timed_at_all_it_states_it_runs() {
    let told = RefCell::new(Vec::new());
    let timed = |device: &Device| {
        told.borrow_mut().clear();
        let untimed = time(device, &Rounds::default(), SMALL, |timed| {
            assert_eq!((timed.size, timed.ns), (SMALL, ROUND_NS));
            told.borrow_mut().push(timed.task);
        });
        (untimed.expect("timed"), told.borrow().clone())
    };
    assert_eq!(timed(&device()), (vec![], Task::ALL.to_vec()));

    let (moves, rest) = Task::ALL.split_at(3);
    let named = rest.iter().map(|task| task.name()).collect();
    assert_eq!(timed(&transfers()), (named, moves.to_vec()));
}

#[test]
fn a_device_with_no_room_for_the_pictures_is_said_to_refuse_them() {
    let limits = Limits {
        max_image_dimension_2d: 32,
        ..device().info().limits
    };
    let small = software_limited(1 << 24, Arc::new(tairix_parallel::Serial), limits);
    let refused = time(&small.expect("made"), &Still, SMALL, |_| {});
    let refused = refused
        .expect_err("a picture wider than any image")
        .to_string();
    assert!(refused.starts_with(MADE), "{refused}");
}

/// Rounds grow until one lasts long enough to be timed or holds the most one may;
/// those are left out, and the middle one of the rest is told.
#[test]
fn the_time_told_is_the_middle_of_rounds_that_last() {
    let each = 3 * NANOS_PER_MILLI;
    let mut counts = Vec::new();
    let took = settled(|count| {
        counts.push(count);
        Ok(u64::from(count) * each)
    });
    assert_eq!(took, Ok(each));
    assert_eq!(counts, [1, 2, 4, 8, 16, 32, 32, 32, 32, 32, 32]);

    counts.clear();
    let took = settled(|count| {
        counts.push(count);
        Ok(u64::from(count) * 7)
    });
    assert_eq!((took, counts.last()), (Ok(7), Some(&MOST)));

    // Slow while its clocks rise, and once more when something else ran.
    let mut rounds = [900, 80, 60, 300, 61, 59]
        .map(|ms| ms * NANOS_PER_MILLI)
        .into_iter();
    let took = settled(|count| {
        assert_eq!(count, 1);
        rounds.next().ok_or(Error::Stale)
    });
    assert_eq!(took, Ok(61 * NANOS_PER_MILLI));
    assert_eq!(settled(|_| Err(Error::TooLarge)), Err(Error::TooLarge));
}

#[test]
fn a_time_is_told_with_what_it_is_of_and_the_rate_that_is() {
    let told = |task, size, ns| Timed { task, size, ns }.to_string();
    let screen = Size::SCREEN;
    for (task, ns, wanted) in [
        (Task::Least, 612_499, "the least work there is: 0.612 ms"),
        (Task::Fill, 1_000_000, "memory filled, 8 MiB: 1.000 ms, 8.3 GB/s"),
        (
            Task::Out,
            3_024_500,
            "a picture copied out to memory, 1920x1080: 3.025 ms, 2.7 GB/s",
        ),
        (
            Task::Clear,
            44_400_000,
            "a picture cleared, 1920x1080: 44.400 ms, 0.1 GB/s",
        ),
        (
            Task::Lay,
            12_000_000,
            "a translucent surface laid over another, 1920x1080: 12.000 ms, 172 million pixels a second",
        ),
    ] {
        assert_eq!(told(task, screen, ns), wanted);
    }
    assert_eq!(
        told(Task::Copy, SMALL, 0),
        "memory copied, 16 KiB: 0.000 ms, 16384.0 GB/s"
    );
}
