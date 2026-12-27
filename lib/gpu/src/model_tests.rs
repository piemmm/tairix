use alloc::sync::Arc;
use alloc::vec::Vec;

use tairix_abi::Duration64;
use tairix_inline::ArrayVec;
use tairix_rt::sync::{Condvar, Mutex};

use super::{BufferKey, ContextKey, Point, Request, TimelineKey};
use crate::backend::tests::Test;
use crate::backend::{Backend, NoPool};
use crate::command::Command;
use crate::info::{
    BufferUsage, Depth, DeviceInfo, Features, FormatTable, Granularity, Limits, MemoryHeap,
    MemoryProperties, MemoryType, QueueCapabilities, QueueFamily,
};
use crate::memory::Upkeep;
use crate::room::Room;
use crate::{Error, Loss};

type Model = super::Model<Test>;
type Dispatch = super::Dispatch<Test>;

const HOST: u32 = 0;
const DEVICE_ONLY: u32 = 1;

/// One heap, a host-visible and a device-only memory type, and one transfer
/// family of `queues` queues on an engine holding `depth` jobs.
fn info(queues: u32) -> DeviceInfo {
    let mut heaps = ArrayVec::new();
    let _ = heaps.try_push(MemoryHeap {
        size: 1 << 20,
        device_local: true,
    });
    let mut memory_types = ArrayVec::new();
    let _ = memory_types.try_push(MemoryType {
        heap: 0,
        properties: MemoryProperties::HOST_VISIBLE.with(MemoryProperties::HOST_COHERENT),
    });
    let _ = memory_types.try_push(MemoryType {
        heap: 0,
        properties: MemoryProperties::DEVICE_LOCAL,
    });
    let mut queue_families = ArrayVec::new();
    let _ = queue_families.try_push(QueueFamily {
        capabilities: QueueCapabilities::TRANSFER,
        queues,
        granularity: Granularity::TEXEL,
    });
    DeviceInfo {
        heaps,
        memory_types,
        queue_families,
        limits: Limits {
            max_allocation_size: 1 << 20,
            max_job_time: Duration64::from_secs(10),
            ..crate::software::limits(1 << 20)
        },
        capabilities: ArrayVec::new(),
        spirv_version: tairix_spirv::Version::NEWEST,
        features: Features::NONE,
        formats: FormatTable::from_fn(|_| crate::FormatFeatures::NONE),
    }
}

/// [`info`]'s device over the test backend.
fn model(queues: u32, depth: usize) -> Model {
    Model::new(info(queues), &[Depth::of(depth)], NoPool).expect("a well-formed device")
}

/// [`info`]'s device over the software backend's pool.
fn software(queues: u32, depth: usize) -> super::Model<crate::software::Software> {
    let pool = crate::software::dispatch::Workspaces::new().expect("a pool");
    super::Model::new(info(queues), &[Depth::of(depth)], pool).expect("a well-formed device")
}

/// `size` bytes of `memory_type` made and filed, as a context allocates.
fn allocate(
    model: &mut Model,
    context: ContextKey,
    size: u64,
    memory_type: u32,
) -> Result<super::AllocationKey, Error> {
    let (charge, overhead) = model.charge_allocation(context, size, memory_type)?;
    let made = Test
        .allocate(
            &model.device(context)?,
            (memory_type, size),
            [charge, overhead],
            |_| Err(Error::Malformed),
        )
        .and_then(crate::shared);
    let memory = match made {
        Ok(memory) => memory,
        Err(error) => {
            model.unreserve_allocation(context);
            return Err(error);
        }
    };
    model
        .file_allocation(context, memory, memory_type, size)
        .map_err(|(error, _)| error)
}

fn buffer(model: &mut Model, context: ContextKey) -> BufferKey {
    let memory = allocate(model, context, 64, HOST).expect("memory");
    model
        .create_buffer(context, memory, 0, 64, BufferUsage::ALL)
        .expect("a buffer")
}

/// Queue one fill of `buffer` on `queue`, waiting for `waits` and setting
/// `signals`, to run for at most `span` nanoseconds.
fn job(
    model: &mut Model,
    context: ContextKey,
    queue: usize,
    buffer: BufferKey,
    waits: &[(TimelineKey, u64)],
    signals: &[(TimelineKey, u64)],
    span: u64,
) -> (TimelineKey, u64) {
    let commands = [Command::Fill {
        dst: buffer,
        offset: 0,
        size: 64,
        word: 0,
    }];
    model
        .submit(
            context,
            &Request {
                queue,
                buffers: &[&commands],
                waits,
                signals,
                span,
            },
            &mut Vec::new(),
        )
        .expect("admitted")
}

fn reached(
    model: &Model,
    context: ContextKey,
    (timeline, value): (TimelineKey, u64),
) -> Result<bool, Error> {
    model
        .point(context, timeline, value)
        .map(|point| matches!(point, Point::Reached))
}

/// The next job ready, taken and started.
fn take(model: &mut Model, now: u64) -> Dispatch {
    let taken = model.dispatch(&|| now).0.expect("a job ready to run");
    model.started(taken.job, taken.queue);
    taken
}

#[test]
fn an_engine_s_list_grows_by_doubling_so_a_burst_of_contexts_moves_it_few_times() {
    let mut model = model(2, 1);
    let mut rooms = Vec::new();
    for _ in 0..256 {
        let _ = model
            .create_context(None, Upkeep::default(), 0)
            .expect("a context");
        rooms.push(
            model
                .engines
                .first()
                .expect("an engine")
                .runnable
                .capacity(),
        );
    }
    rooms.dedup();
    assert!(
        rooms.len() <= 10,
        "512 places in {} sizes: {rooms:?}",
        rooms.len()
    );
    assert!(rooms.last().is_some_and(|&room| room >= 512));
}

#[test]
fn completions_of_another_context_s_lost_work_signal_nothing() {
    let mut model = model(1, 2);
    let doomed = model
        .create_context(None, Upkeep::default(), 0)
        .expect("a context");
    let mine = buffer(&mut model, doomed);
    let fence = job(&mut model, doomed, 0, mine, &[], &[], 10);
    let first = take(&mut model, 0);
    let second_fence = job(&mut model, doomed, 0, mine, &[], &[], 10);
    let second = take(&mut model, 0);
    let _ = model.complete(first.engine, first.job, Some(Loss::Fault), &|| 0);
    assert_eq!(model.status(doomed), Err(Error::Lost(Loss::Fault)));
    let woken = model.complete(second.engine, second.job, None, &|| 0);
    assert!(woken.is_empty());
    assert_eq!(
        reached(&model, doomed, fence),
        Err(Error::Lost(Loss::Fault))
    );
    assert_eq!(
        reached(&model, doomed, second_fence),
        Err(Error::Lost(Loss::Fault))
    );
}

#[test]
fn a_value_is_reached_only_once_every_signal_up_to_it_has_landed() {
    let mut model = model(2, 2);
    let context = model
        .create_context(None, Upkeep::default(), 0)
        .expect("a context");
    let target = buffer(&mut model, context);
    let timeline = model.create_timeline(context, 0).expect("a timeline");
    let fences = [
        job(&mut model, context, 0, target, &[], &[(timeline, 1)], 10),
        job(&mut model, context, 1, target, &[], &[(timeline, 2)], 10),
    ];
    // A waiter on each, so a timeline that moves has one to wake.
    let _waiters: Vec<Point> = [(timeline, 2), fences[0], fences[1]]
        .into_iter()
        .map(|(t, value)| model.point(context, t, value).expect("waited"))
        .collect();
    let first = take(&mut model, 0);
    let second = take(&mut model, 0);
    let woken = model.complete(second.engine, second.job, None, &|| 0);
    assert_eq!(model.timeline_value(context, timeline), Ok(0));
    assert_eq!(woken.len(), 1, "only the second queue's fence moved");
    let woken = model.complete(first.engine, first.job, None, &|| 0);
    assert_eq!(model.timeline_value(context, timeline), Ok(2));
    assert_eq!(woken.len(), 2);
}

#[test]
fn memory_made_for_a_context_released_meanwhile_is_refused_and_given_back() {
    let mut model = model(1, 1);
    let context = model
        .create_context(None, Upkeep::default(), 0)
        .expect("a context");
    let (charge, overhead) = model.charge_allocation(context, 64, HOST).expect("charged");
    let memory = crate::shared(
        Test.allocate(
            &model.device(context).expect("live"),
            (HOST, 64),
            [charge, overhead],
            |_| Err(Error::Malformed),
        )
        .expect("made"),
    )
    .expect("shared");
    // Released while its memory is made, without the device's lock.
    drop(model.destroy_context(context));
    assert_eq!(
        model.charge_beyond(context, HOST, 1).err(),
        Some(Error::Destroyed),
        "nothing more is charged to it"
    );
    let held = model.work_heap_taken();
    let (error, refused) = model
        .file_allocation(context, memory, HOST, 64)
        .expect_err("refused");
    assert_eq!(error, Error::Destroyed);
    assert_eq!(
        alloc::sync::Arc::strong_count(&refused),
        1,
        "handed back, the last of it, to go without the device's lock"
    );
    assert_eq!(held, model.work_heap_taken(), "charged until it goes");
    drop(refused);
    assert_eq!(
        held - model.work_heap_taken(),
        64 + Test::overhead(64) + super::context_budget_bytes(model.heaps.len()),
        "the memory, and the budget it alone still held"
    );
}

#[test]
fn a_timeline_no_one_waits_on_wakes_no_one_as_it_moves() {
    let mut model = model(1, 1);
    let context = model
        .create_context(None, Upkeep::default(), 0)
        .expect("a context");
    let target = buffer(&mut model, context);
    let _ = job(&mut model, context, 0, target, &[], &[], 10);
    let unwatched = take(&mut model, 0);
    assert!(
        model
            .complete(unwatched.engine, unwatched.job, None, &|| 0)
            .is_empty(),
        "no waiter, so no wake to make"
    );
    let (fence, value) = job(&mut model, context, 0, target, &[], &[], 10);
    let _waiter = model.point(context, fence, value).expect("waited");
    let watched = take(&mut model, 0);
    assert_eq!(
        model
            .complete(watched.engine, watched.job, None, &|| 0)
            .len(),
        1
    );
}

#[test]
fn an_engine_serves_the_queues_ready_for_it_in_turn() {
    let mut model = model(1, 1);
    let one = model
        .create_context(None, Upkeep::default(), 0)
        .expect("a context");
    let two = model
        .create_context(None, Upkeep::default(), 0)
        .expect("a context");
    let (a, b) = (buffer(&mut model, one), buffer(&mut model, two));
    let a_jobs = [
        job(&mut model, one, 0, a, &[], &[], 10),
        job(&mut model, one, 0, a, &[], &[], 10),
    ];
    let b_jobs = [
        job(&mut model, two, 0, b, &[], &[], 10),
        job(&mut model, two, 0, b, &[], &[], 10),
    ];
    let mut order = Vec::new();
    while let Some(dispatch) = model.dispatch(&|| 0).0 {
        let _ = model.complete(dispatch.engine, dispatch.job, None, &|| 0);
        let ran_one = a_jobs
            .iter()
            .filter(|&&f| reached(&model, one, f) == Ok(true))
            .count();
        let ran_two = b_jobs
            .iter()
            .filter(|&&f| reached(&model, two, f) == Ok(true))
            .count();
        order.push((ran_one, ran_two));
    }
    assert_eq!(order, [(1, 0), (1, 1), (2, 1), (2, 2)]);
}

#[test]
fn a_queue_s_next_job_waits_its_turn_however_much_room_its_engine_has() {
    let mut model = model(1, 4);
    let context = model
        .create_context(None, Upkeep::default(), 0)
        .expect("a context");
    let target = buffer(&mut model, context);
    let gate = model.create_timeline(context, 0).expect("a timeline");
    let _ = job(&mut model, context, 0, target, &[(gate, 1)], &[], 10);
    let _ = job(&mut model, context, 0, target, &[], &[], 10);
    assert!(
        model.dispatch(&|| 0).0.is_none(),
        "the first job is not ready"
    );
    let _ = model.signal(context, gate, 1).expect("advances");
    let first = model.dispatch(&|| 0).0.expect("ready");
    assert!(
        model.dispatch(&|| 0).0.is_none(),
        "the first is still being started"
    );
    model.started(first.job, first.queue);
    let second = take(&mut model, 0);
    assert_ne!(first.job, second.job);
    assert!(model.dispatch(&|| 0).0.is_none());
}

#[test]
fn memory_the_cpu_cannot_reach_is_refused_to_it() {
    let mut model = model(1, 1);
    let context = model
        .create_context(None, Upkeep::default(), 0)
        .expect("a context");
    let device_only = allocate(&mut model, context, 64, DEVICE_ONLY).expect("memory");
    let host = allocate(&mut model, context, 64, HOST).expect("memory");
    assert!(matches!(
        model.host_memory(context, device_only),
        Err(Error::NotHostVisible)
    ));
    assert!(model.host_memory(context, host).is_ok());
}

#[test]
fn a_released_timeline_stays_while_queued_work_holds_it() {
    let mut model = model(1, 1);
    let context = model
        .create_context(None, Upkeep::default(), 0)
        .expect("a context");
    let target = buffer(&mut model, context);
    let timeline = model.create_timeline(context, 0).expect("a timeline");
    let _ = job(&mut model, context, 0, target, &[], &[(timeline, 3)], 10);
    model.destroy_timeline(context, timeline);
    assert_eq!(model.timeline_value(context, timeline), Ok(0));
    let running = take(&mut model, 0);
    let _ = model.complete(running.engine, running.job, None, &|| 0);
    assert_eq!(model.timeline_value(context, timeline), Err(Error::Stale));
}

/// Every timeline and context the model told of, in turn.
#[derive(Default)]
struct Told(Mutex<Vec<(ContextKey, Option<TimelineKey>)>>);

impl super::Watch for Told {
    fn moved(&self, context: ContextKey, timeline: Option<TimelineKey>) {
        self.0.lock().push((context, timeline));
    }

    fn sooner(&self) {
        panic!("an unwatched backend's jobs keep no deadline to be told of");
    }
}

/// Whether a thread parked on `wake` is roused by `rouse`, run once it is
/// parked, rather than left to its timeout.
fn rouses(wake: &Condvar, rouse: impl FnOnce()) -> bool {
    let parked = Mutex::new(false);
    let ready = Condvar::new();
    std::thread::scope(|scope| {
        let waiter = scope.spawn(|| {
            let mut held = parked.lock();
            *held = true;
            ready.notify_all();
            !wake
                .wait_timeout(held, Duration64::from_secs(60))
                .1
                .timed_out()
        });
        let mut held = parked.lock();
        while !*held {
            held = ready.wait(held);
        }
        // The waiter let `parked` go only by parking on `wake`.
        rouse();
        drop(held);
        waiter.join().expect("the waiter")
    })
}

#[test]
fn a_timeline_let_go_rouses_its_waiters_and_tells_its_watcher() {
    let mut model = model(1, 1);
    let told = Arc::new(Told::default());
    model.watch(Arc::clone(&told) as Arc<dyn super::Watch>);
    let context = model
        .create_context(None, Upkeep::default(), 0)
        .expect("a context");
    let target = buffer(&mut model, context);
    let waited = |model: &Model, timeline| {
        let Ok(Point::Pending(wake)) = model.point(context, timeline, 9) else {
            panic!("a wait not yet met");
        };
        wake
    };
    let idle = model.create_timeline(context, 0).expect("a timeline");
    let wake = waited(&model, idle);
    assert!(rouses(&wake, || drop(
        model.destroy_timeline(context, idle)
    )));
    // Held by work waiting on a value it already reached, so only its going
    // rouses its waiter.
    let held = model.create_timeline(context, 5).expect("a timeline");
    let (fence, _) = job(&mut model, context, 0, target, &[(held, 3)], &[], 10);
    let wake = waited(&model, held);
    assert!(
        model.destroy_timeline(context, held).is_none(),
        "work holds it"
    );
    let running = take(&mut model, 0);
    assert!(rouses(&wake, || drop(model.complete(
        running.engine,
        running.job,
        None,
        &|| 0
    ))));
    assert_eq!(
        *told.0.lock(),
        [
            (context, Some(idle)),
            (context, Some(fence)),
            (context, Some(held))
        ]
    );
}

#[test]
fn the_software_device_states_the_precision_its_coordinates_keep() {
    let limits = crate::software::limits(1 << 20);
    let widest = limits.max_image_dimension_2d;
    // Powers of two, so held exactly.
    let step = |below: f32, above: f32| f64::from(above - below);
    let finest = |bits: u32| (1.0 / f64::from(1u32 << bits)).to_bits();
    let last_texel = step(1.0f32.next_down(), 1.0) * f64::from(widest);
    assert_eq!(
        last_texel.to_bits(),
        finest(limits.sub_texel_precision_bits)
    );
    let level = f32::from(u16::try_from(widest.ilog2()).expect("a level's index"));
    assert_eq!(
        step(level, level.next_up()).to_bits(),
        finest(limits.mipmap_precision_bits)
    );
}

/// What makes a valid description refused, and the change making it so.
type Refused = (&'static str, fn(&mut DeviceInfo));

#[test]
fn a_description_no_context_could_be_served_by_is_refused() {
    let valid = || {
        let model = model(1, 1);
        model.info().clone()
    };
    let refused: [Refused; 19] = [
        ("a memory type in no heap", |info| {
            if let Some(kind) = info.memory_types.as_mut_slice().first_mut() {
                kind.heap = 4;
            }
        }),
        ("a family of no queues", |info| {
            if let Some(family) = info.queue_families.as_mut_slice().first_mut() {
                family.queues = 0;
            }
        }),
        ("a family of more queues than one holds", |info| {
            if let Some(family) = info.queue_families.as_mut_slice().first_mut() {
                family.queues = crate::MAX_QUEUES_PER_FAMILY + 1;
            }
        }),
        ("a buffer alignment of no power of two", |info| {
            info.limits.buffer_alignment = 24;
        }),
        ("no time a job may run", |info| {
            info.limits.max_job_time = Duration64::ZERO;
        }),
        ("more colour targets than a pass records", |info| {
            info.limits.max_color_attachments =
                u32::try_from(crate::MAX_PASS_ATTACHMENTS).expect("small") + 1;
        }),
        ("more vertex buffers than a draw binds", |info| {
            info.limits.max_vertex_input_bindings =
                u32::try_from(crate::MAX_DRAW_VERTEX_BUFFERS).expect("small") + 1;
        }),
        ("more vertex attributes than a pipeline records", |info| {
            info.limits.max_vertex_input_attributes = crate::MAX_VERTEX_ATTRIBUTES + 1;
        }),
        ("viewport bounds the wrong way round", |info| {
            info.limits.viewport_bounds_range = [1, -1];
        }),
        ("no indirect draw records", |info| {
            info.limits.max_draw_indirect_count = 0;
        }),
        ("a storage size alignment of no power of two", |info| {
            info.limits.storage_buffer_size_alignment = 3;
        }),
        ("SPIR-V past the newest version", |info| {
            info.spirv_version = tairix_spirv::Version { major: 2, minor: 0 };
        }),
        ("SPIR-V before the oldest version", |info| {
            info.spirv_version = tairix_spirv::Version { major: 1, minor: 2 };
        }),
        ("a sampler bias past any device's", |info| {
            info.limits.max_sampler_lod_bias = crate::MAX_LOD_BIAS + 1;
        }),
        ("filter weights coarser than Vulkan's floor", |info| {
            info.limits.sub_texel_precision_bits = crate::MIN_FILTER_PRECISION_BITS - 1;
        }),
        ("levels weighed coarser than Vulkan's floor", |info| {
            info.limits.mipmap_precision_bits = crate::MIN_FILTER_PRECISION_BITS - 1;
        }),
        ("filter weights finer than a word holds", |info| {
            info.limits.sub_texel_precision_bits = crate::MAX_FILTER_PRECISION_BITS + 1;
        }),
        ("levels weighed finer than a word holds", |info| {
            info.limits.mipmap_precision_bits = crate::MAX_FILTER_PRECISION_BITS + 1;
        }),
        ("a use a format's encoding cannot mean", |info| {
            info.formats = crate::FormatTable::from_fn(|format| {
                if format == crate::Format::Rgba8UnormSrgb {
                    crate::FormatFeatures::STORAGE
                } else {
                    format.features()
                }
            });
        }),
    ];
    for (what, change) in refused {
        let mut info = valid();
        change(&mut info);
        assert!(
            matches!(
                Model::new(info, &[Depth::of(1)], NoPool),
                Err(Error::Malformed)
            ),
            "{what}"
        );
    }
    assert!(matches!(
        Model::new(valid(), &[], NoPool),
        Err(Error::Malformed)
    ));
    assert!(matches!(
        Model::new(valid(), &[Depth::of(0)], NoPool),
        Err(Error::Malformed)
    ));
}

#[test]
fn a_released_context_s_running_work_is_let_finish_and_discarded() {
    let mut model = model(1, 1);
    let gone = model
        .create_context(None, Upkeep::default(), 0)
        .expect("a context");
    let staying = model
        .create_context(None, Upkeep::default(), 0)
        .expect("a context");
    let (a, b) = (buffer(&mut model, gone), buffer(&mut model, staying));
    let _ = job(&mut model, gone, 0, a, &[], &[], 10);
    let _ = job(&mut model, gone, 0, a, &[], &[], 10);
    let kept = job(&mut model, staying, 0, b, &[], &[], 10);
    let running = take(&mut model, 0);
    model.destroy_context(gone);
    assert!(model
        .complete(running.engine, running.job, None, &|| 0)
        .is_empty());
    assert_eq!(model.status(gone), Err(Error::Destroyed));
    let next = take(&mut model, 0);
    let _ = model.complete(next.engine, next.job, None, &|| 0);
    assert_eq!(reached(&model, staying, kept), Ok(true));
    assert!(
        model.dispatch(&|| 0).0.is_none(),
        "the released context's queued job went with it"
    );
}

#[test]
fn work_a_queue_s_family_does_not_run_is_refused() {
    let mut model = model(1, 1);
    let mut families = ArrayVec::new();
    let _ = families.try_push(QueueFamily {
        capabilities: QueueCapabilities::COMPUTE,
        queues: 1,
        granularity: Granularity::TEXEL,
    });
    let info = DeviceInfo {
        queue_families: families,
        ..model.info().clone()
    };
    model = Model::new(info, &[Depth::of(1)], NoPool).expect("a well-formed device");
    let context = model
        .create_context(None, Upkeep::default(), 0)
        .expect("a context");
    let target = buffer(&mut model, context);
    let fill = [Command::Fill {
        dst: target,
        offset: 0,
        size: 4,
        word: 0,
    }];
    let request = Request {
        queue: 0,
        buffers: &[&fill],
        waits: &[],
        signals: &[],
        span: 1_000,
    };
    assert_eq!(
        model.submit(context, &request, &mut Vec::new()).err(),
        Some(crate::SubmitError {
            command: Some(0),
            error: Error::Unsupported
        })
    );
}

#[test]
fn a_timeline_s_pending_signals_are_charged_for_their_room_and_give_it_back_as_they_land() {
    let mut model = model(1, 1);
    let context = model
        .create_context(None, Upkeep::default(), 0)
        .expect("a context");
    let target = buffer(&mut model, context);
    let gate = model.create_timeline(context, 0).expect("a gate");
    let timeline = model.create_timeline(context, 0).expect("a timeline");
    let room = |model: &Model| {
        model
            .contexts
            .get(context)
            .expect("live")
            .timelines
            .get(timeline)
            .expect("held")
            .pending
            .room_bytes()
    };
    let before = model.memory_taken(context).expect("live").objects;
    for value in 1..=512 {
        let _ = job(
            &mut model,
            context,
            0,
            target,
            &[(gate, 1)],
            &[(timeline, value)],
            10,
        );
    }
    let burst = room(&model);
    assert!(burst >= 512 * size_of::<super::Pending>() as u64);
    assert!(model.memory_taken(context).expect("live").objects >= before + burst);
    let _ = model.signal(context, gate, 1).expect("opened");
    while let Some(dispatch) = model.dispatch(&|| 0).0 {
        let _ = model.complete(dispatch.engine, dispatch.job, None, &|| 0);
    }
    assert_eq!(model.timeline_value(context, timeline), Ok(512));
    assert!(
        room(&model) * 32 <= burst,
        "{} of a burst's {burst} kept once every signal landed",
        room(&model)
    );
}

#[test]
fn work_a_lost_context_drops_lets_go_of_the_timelines_it_held() {
    let mut model = model(1, 1);
    let context = model
        .create_context(None, Upkeep::default(), 0)
        .expect("a context");
    let target = buffer(&mut model, context);
    let timeline = model.create_timeline(context, 0).expect("a timeline");
    let _ = job(&mut model, context, 0, target, &[], &[(timeline, 1)], 10);
    let _ = job(&mut model, context, 0, target, &[], &[(timeline, 2)], 10);
    let first = take(&mut model, 0);
    let _ = model.complete(first.engine, first.job, Some(Loss::Fault), &|| 0);
    let held = |model: &Model| {
        model
            .contexts
            .get(context)
            .expect("kept")
            .timelines
            .get(timeline)
            .map(|t| t.holds)
    };
    assert_eq!(held(&model), Some(0));
    model.destroy_timeline(context, timeline);
    assert_eq!(held(&model), None, "let go at once");
}

#[test]
fn an_engine_has_room_to_list_every_queue_of_every_context_it_serves() {
    let mut model = model(3, 1);
    let contexts: Vec<ContextKey> = (0..7)
        .map(|_| {
            model
                .create_context(None, Upkeep::default(), 0)
                .expect("a context")
        })
        .collect();
    let engine = model.engines.first().expect("an engine");
    assert_eq!(engine.queues, 21);
    assert!(engine.runnable.capacity() >= 21);
    for &context in &contexts[..3] {
        model.destroy_context(context);
    }
    assert_eq!(model.engines.first().expect("an engine").queues, 12);
}

#[test]
fn the_room_a_burst_of_contexts_made_stays_charged_to_the_heap_and_small() {
    let mut model = model(2, 1);
    let base = model.work_heap_taken();
    let burst = |model: &mut Model| {
        let keys: Vec<ContextKey> = (0..256)
            .map(|_| {
                model
                    .create_context(None, Upkeep::default(), 0)
                    .expect("a context")
            })
            .collect();
        for key in keys {
            model.destroy_context(key);
        }
        model.work_heap_taken() - base
    };
    let kept = burst(&mut model);
    assert!(kept >= 256 * 8, "every slot charged: {kept}");
    assert!(
        kept <= 256 * 32 + 256,
        "each slot small, the lists given back: {kept}"
    );
    let runnable = model
        .engines
        .first()
        .expect("an engine")
        .runnable
        .capacity();
    assert!(
        runnable <= 4,
        "the engine's list fits the queues it serves: {runnable}"
    );
    assert_eq!(burst(&mut model), kept, "a second burst reuses the room");
}

#[test]
fn a_pipeline_refused_at_its_limit_still_looks_at_the_working_memory() {
    let mut model = software(1, 1);
    let rich = model
        .create_context(Some(u64::MAX), Upkeep::default(), 0)
        .expect("a context");
    let own = {
        let probe = model
            .create_context(Some(u64::MAX), Upkeep::default(), 0)
            .expect("a probe");
        let used = model.memory_taken(probe).expect("live").total();
        drop(model.destroy_context(probe));
        used
    };
    // Room for its own state and nothing past it.
    let poor = model
        .create_context(Some(own), Upkeep::default(), 0)
        .expect("a context");
    let need = crate::software::dispatch::Need {
        words: 1 << 12,
        masks: 1,
    };
    let (plan, released) = model.plan_pool(rich, need, 0);
    drop(released);
    let (hold, grown) = plan.expect("planned").make().expect("made");
    drop(model.install_pool(grown));
    let taken = model.work_heap_taken();
    // Its pipeline's last holder gone where nothing looks at the pool.
    drop(hold);
    let (planned, released) = model.plan_pipeline((poor, crate::pipeline::computes), need, 0);
    assert_eq!(planned.err(), Some(Error::OverLimit));
    drop(released);
    assert!(
        model.work_heap_taken() < taken,
        "the set no pipeline holds let go at the look"
    );
}

#[test]
fn a_context_is_made_from_working_memory_no_pipeline_holds_before_the_heap_refuses() {
    let mut model = software(1, 1);
    let context = model
        .create_context(Some(u64::MAX), Upkeep::default(), 0)
        .expect("a context");
    let need = crate::software::dispatch::Need {
        words: 1 << 17,
        masks: 1,
    };
    let (plan, released) = model.plan_pool(context, need, 0);
    drop(released);
    let (hold, grown) = plan.expect("planned").make().expect("made");
    drop(model.install_pool(grown));
    // All the heap but what the filler's own entry takes and a little, less
    // than a context's state.
    let free = (1 << 20) - model.work_heap_taken();
    let (charge, overhead) = model
        .charge_allocation(context, free - 512, HOST)
        .expect("charged");
    let memory = crate::software::memory::Memory::zeroed(free - 512, charge, overhead)
        .and_then(crate::shared)
        .expect("made");
    let _filler = model
        .file_allocation(context, memory, HOST, free - 512)
        .map_err(|(error, _)| error)
        .expect("the heap but a little");
    assert!((1 << 20) - model.work_heap_taken() < 512);
    // The hold goes with nothing looking at the pool after it.
    drop(hold);
    assert!(
        model.create_context(None, Upkeep::default(), 0).is_ok(),
        "the working memory no pipeline holds went back first"
    );
}

#[test]
fn allocations_charged_together_each_have_their_tables_room_before_any_memory_is_made() {
    let mut model = model(1, 1);
    let taken = |model: &Model, context| model.memory_taken(context).expect("live").total();
    // An unlimited context's cost of three allocations, and of a fourth's
    // charges, its table having room for it.
    let probe = model
        .create_context(None, Upkeep::default(), 0)
        .expect("a context");
    for _ in 0..3 {
        allocate(&mut model, probe, 64, HOST).expect("memory");
    }
    let three = taken(&model, probe);
    let charged = model.charge_allocation(probe, 64, HOST).expect("charged");
    let one = taken(&model, probe) - three;
    drop(charged);
    model.unreserve_allocation(probe);
    // Room for two allocations' charges, not for those and the table's
    // growth the second needs once the first's entry is kept.
    let tight = model
        .create_context(Some(three + 2 * one), Upkeep::default(), 0)
        .expect("a context");
    for _ in 0..3 {
        allocate(&mut model, tight, 64, HOST).expect("memory");
    }
    assert_eq!(taken(&model, tight), three);
    let _first = model.charge_allocation(tight, 64, HOST).expect("charged");
    assert_eq!(
        model.charge_allocation(tight, 64, HOST).err(),
        Some(Error::OverLimit),
        "the second refused before its memory is made"
    );
}

#[test]
fn a_refused_submission_leaves_its_resolved_commands_with_the_caller() {
    let mut model = model(1, 1);
    let probe = model
        .create_context(None, Upkeep::default(), 0)
        .expect("a context");
    let _ = buffer(&mut model, probe);
    let used = model.memory_taken(probe).expect("live").total();
    // No room for any job past its buffer.
    let tight = model
        .create_context(Some(used), Upkeep::default(), 0)
        .expect("a context");
    let target = buffer(&mut model, tight);
    let fill = || Command::Fill {
        dst: target,
        offset: 0,
        size: 64,
        word: 0,
    };
    let fills = [fill(), fill()];
    let request = Request {
        queue: 0,
        buffers: &[&fills],
        waits: &[],
        signals: &[],
        span: 1_000,
    };
    let mut resolved = Vec::new();
    assert_eq!(
        model.submit(tight, &request, &mut resolved).err(),
        Some(crate::SubmitError::from(Error::OverLimit))
    );
    assert_eq!(
        resolved.len(),
        2,
        "every command resolved, to be let go without the device's lock"
    );
}
