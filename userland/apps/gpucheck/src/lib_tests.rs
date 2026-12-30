//! The work held to two software devices, which agree, and the software
//! device's render work held to what Vulkan defines for its draws; a device
//! that runs transfers alone, held to its transfers alone, and one whose first
//! queue family runs transfers alone, whose dispatches run on its second; and
//! each kind of difference found where it first is.

use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::convert::Infallible;
use core::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use tairix_abi::time::MonotonicClock;
use tairix_gpu::{
    BufferViewDesc, Commands, Depth, Device, DeviceInfo, Error, Features, FormatFeatures,
    FormatTable, Hardware, ImageDesc, ImageViewDesc, Job, JobCommand, Keep, LayoutBinding, Loss,
    MemoryProperties, MemoryRequirements, PipelineStage, QueueCapabilities, RenderStages,
    SamplerDesc, SetResource, Upkeep, DEFAULT_SUBGROUP_SIZE,
};
use tairix_shaders::SET;

use super::{
    agreement, clearing, command, compare, family, reference, work, Answer, Command, CommandError,
    Difference, ImageDifference, InPlace, Refusal, Rendered, DEFAULT_WORDS, MAX_WORDS, PAST_COUNTS,
    PINNED_SET, TRANSFERS,
};

struct Still;

impl MonotonicClock for Still {
    fn now_ns(&self) -> u64 {
        0
    }
}

pub(crate) fn software() -> Device {
    reference(DEFAULT_SUBGROUP_SIZE, Arc::new(Still)).expect("a software device")
}

pub(crate) fn expected() -> Answer {
    work(&software()).expect("the reference ran")
}

/// Memory of the test's own device, and what pays for it.
#[derive(Debug)]
struct Bytes(Mutex<Vec<u8>>, Upkeep);

/// A device running transfers on the CPU, whose sets and compute pipelines
/// are made and whose dispatches do nothing, making as many contexts as it
/// has left.
struct Transfers {
    contexts: AtomicU64,
}

impl Transfers {
    /// One making every context asked of it.
    const fn new() -> Self {
        Self::making(u64::MAX)
    }

    /// One making `contexts` contexts, then refusing for want of memory.
    const fn making(contexts: u64) -> Self {
        Self {
            contexts: AtomicU64::new(contexts),
        }
    }
}

fn index(at: u64) -> usize {
    usize::try_from(at).expect("small")
}

impl Hardware for Transfers {
    type Context = Upkeep;
    type Memory = Bytes;
    type Image = Infallible;
    type View = Infallible;
    type BufferView = Infallible;
    type Sampler = Infallible;
    type Set = ();
    type Compute = ();
    type Render = Infallible;

    fn create_context(&self, _: u64) -> Result<(Upkeep, u64), Error> {
        self.contexts
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |left| {
                left.checked_sub(1)
            })
            .map(|_| (Upkeep::default(), 0))
            .map_err(|_| Error::OutOfMemory)
    }

    fn keep(context: &mut Upkeep, upkeep: Upkeep) {
        *context = upkeep;
    }

    fn allocate(&self, _: &Arc<Upkeep>, _: u32, size: u64) -> Result<(Bytes, u64), Error> {
        Ok((
            Bytes(Mutex::new(vec![0; index(size)]), Upkeep::default()),
            0,
        ))
    }

    fn pay(memory: &mut Bytes, upkeep: Upkeep) {
        memory.1 = upkeep;
    }

    fn write(&self, memory: &Bytes, offset: u64, data: &[u8]) -> Result<(), Error> {
        let at = index(offset);
        memory.0.lock().expect("unpoisoned")[at..at + data.len()].copy_from_slice(data);
        Ok(())
    }

    fn read(&self, memory: &Bytes, offset: u64, out: &mut [u8]) -> Result<(), Error> {
        let at = index(offset);
        out.copy_from_slice(&memory.0.lock().expect("unpoisoned")[at..at + out.len()]);
        Ok(())
    }

    fn image(
        &self,
        _: &Arc<Upkeep>,
        _: &ImageDesc,
    ) -> Result<(Infallible, MemoryRequirements), Error> {
        Err(Error::Unsupported)
    }

    fn place(&self, image: &Infallible, _: &Bytes, _: u64) -> Result<(), Error> {
        match *image {}
    }

    fn view(
        &self,
        image: &Infallible,
        _: &ImageDesc,
        _: &ImageViewDesc,
    ) -> Result<Infallible, Error> {
        match *image {}
    }

    fn buffer_view(&self, _: &Bytes, _: u64, _: &BufferViewDesc) -> Result<Infallible, Error> {
        Err(Error::Unsupported)
    }

    fn sampler(&self, _: &Arc<Upkeep>, _: &SamplerDesc) -> Result<Infallible, Error> {
        Err(Error::Unsupported)
    }

    fn set(
        &self,
        _: &Arc<Upkeep>,
        _: &[LayoutBinding],
        _: &[SetResource<'_, Self>],
    ) -> Result<(), Error> {
        Ok(())
    }

    fn compute(&self, _: &Arc<Upkeep>, _: PipelineStage<'_>, _: Keep<'_>) -> Result<(), Error> {
        Ok(())
    }

    fn render(
        &self,
        _: &Arc<Upkeep>,
        _: RenderStages<'_>,
        _: Keep<'_>,
    ) -> Result<Infallible, Error> {
        Err(Error::Unsupported)
    }

    fn run(&self, job: Job<Self>) {
        for command in job.commands().iter() {
            match command {
                JobCommand::Copy { src, dst, spans } => {
                    for span in spans {
                        let mut bytes = vec![0; index(span.len)];
                        let _ = self.read(src, span.src, &mut bytes);
                        let _ = self.write(dst, span.dst, &bytes);
                    }
                }
                JobCommand::Fill {
                    dst,
                    offset,
                    size,
                    word,
                } => {
                    let bytes: Vec<u8> = (0..size / 4).flat_map(|_| word.to_le_bytes()).collect();
                    let _ = self.write(dst, offset, &bytes);
                }
                JobCommand::Update { dst, offset, data } => {
                    let _ = self.write(dst, offset, data);
                }
                JobCommand::BufferImage { image, .. }
                | JobCommand::ClearImage { image, .. }
                | JobCommand::CopyImage { src: image, .. } => match *image {},
                JobCommand::Dispatch { .. } => {}
                JobCommand::Pass {
                    targets,
                    depth_stencil,
                    ..
                } => {
                    if let Some(target) = targets.iter().next() {
                        match *target.view {}
                    }
                    if let Some(target) = depth_stencil {
                        match *target.view {}
                    }
                }
            }
        }
        job.finish(Ok(()));
    }

    fn run_bytes(_: &Arc<Upkeep>, _: Commands<'_, Self>) -> u64 {
        0
    }

    fn lost(&self, _: &Arc<Upkeep>) {}
}

/// The test's device: the software device's description narrowed to
/// transfers, its one memory type host-visible.
pub(crate) fn transfers() -> Device {
    let reference = software();
    let mut info: DeviceInfo = reference.info().clone();
    info.capabilities.clear();
    info.features = Features::NONE;
    info.formats = FormatTable::from_fn(|_| FormatFeatures::NONE);
    for family in &mut info.queue_families {
        family.capabilities = QueueCapabilities::TRANSFER;
    }
    assert!(info.memory_types[0]
        .properties
        .contains(MemoryProperties::HOST_VISIBLE));
    Device::hardware(Transfers::new(), info, &[Depth::of(1)], Arc::new(Still)).expect("a device")
}

/// A device whose first queue family runs transfers alone and whose second
/// runs every kind of work, stating no format's use beside copying it.
fn transferring_first() -> Device {
    transferring_first_on(Transfers::new())
}

/// [`transferring_first`] over `hardware`.
fn transferring_first_on(hardware: Transfers) -> Device {
    let mut info: DeviceInfo = software().info().clone();
    info.formats = FormatTable::from_fn(|_| FormatFeatures::NONE);
    let every = info.queue_families[0];
    info.queue_families.clear();
    for capabilities in [QueueCapabilities::TRANSFER, QueueCapabilities::ALL] {
        let mut family = every;
        family.capabilities = capabilities;
        info.queue_families
            .try_push(family)
            .expect("room for two families");
    }
    Device::hardware(hardware, info, &[Depth::of(1); 2], Arc::new(Still)).expect("a device")
}

#[test]
fn a_clear_is_never_given_a_family_that_transfers_nothing() {
    let mut info: DeviceInfo = software().info().clone();
    let every = info.queue_families[0];
    info.queue_families.clear();
    for capabilities in [QueueCapabilities::COMPUTE, QueueCapabilities::ALL] {
        let mut family = every;
        family.capabilities = capabilities;
        info.queue_families
            .try_push(family)
            .expect("room for two families");
    }
    let device = Device::hardware(Transfers::new(), info, &[Depth::of(1); 2], Arc::new(Still))
        .expect("a device");
    assert_eq!(clearing(&device), Ok(1));
}

#[test]
fn each_step_runs_on_the_first_queue_family_stating_its_work() {
    let device = transferring_first();
    assert_eq!(family(&device, QueueCapabilities::TRANSFER), Ok(0));
    assert_eq!(family(&device, QueueCapabilities::COMPUTE), Ok(1));
    assert_eq!(family(&device, QueueCapabilities::GRAPHICS), Ok(1));
    assert_eq!(
        family(&transfers(), QueueCapabilities::COMPUTE),
        Err(Error::Unsupported)
    );
    let answer = work(&device).expect("every dispatch is submitted to the second family");
    let families: Vec<u32> = answer.transfers.iter().map(|left| left.family).collect();
    assert_eq!(
        families,
        [0, 1],
        "the transfers run on every family stating them"
    );
    let passes = answer.passes.as_ref().expect("the second family computes");
    for (pinned, left) in SET.iter().zip(passes) {
        let sample = (pinned.sample)().expect("a sample");
        assert_eq!(*left, sample.buffers, "{} ran, doing nothing", pinned.name);
    }
    assert_eq!((answer.images, answer.render), (None, None));
    assert_eq!(answer.past_counts, Some(Ok(())));
}

/// What the render work's first three passes leave by Vulkan's rules: the
/// colour target, the tags, the stencil and the float target, each a plane
/// of 16 × 16 read back in turn.
fn passes_by_the_rules() -> Vec<u8> {
    const SIDE: u32 = 16;
    let (mut colours, mut tags, mut stencils, mut floats) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for y in 0..SIDE {
        for x in 0..SIDE {
            let inside = |[left, top, right, bottom]: [u32; 4]| {
                (left..right).contains(&x) && (top..bottom).contains(&y)
            };
            let place = y * SIDE + x;
            // The first pass's area ends a row short of its images.
            let (mut colour, mut tag, mut stencil) = ([255u8; 4], 9, 2u8);
            if y < SIDE - 1 {
                (colour, tag, stencil) = ([0, 0, 0, 255], 7, 0);
                let (first, second) = (inside([2, 2, 10, 10]), inside([6, 6, 14, 14]));
                if first {
                    (colour, tag, stencil) = ([255, 0, 0, 255], place, 5);
                } else if second {
                    (colour, tag, stencil) = ([0, 0, 255, 255], 256 + place, 5);
                }
                if first && second {
                    // Behind the first: counted up.
                    stencil = 6;
                }
                // The mirrored rectangle at [8, 1, 12, 5] is culled.
                if inside([0, 8, 4, 11]) || inside([10, 0, 16, 4]) {
                    if stencil == 0 {
                        (colour, tag, stencil) = ([0, 255, 0, 255], 3 * 256 + place, 1);
                    } else {
                        stencil = !stencil;
                    }
                }
                if inside([1, 12, 9, 15]) {
                    for (channel, added) in colour.iter_mut().zip([0, 255, 255, 0]) {
                        *channel = channel.saturating_add(added);
                    }
                }
            }
            if inside([12, 0, 16, 4]) {
                (colour[0], colour[3]) = (255, 0);
            }
            if inside([14, 5, 16, 9]) {
                colour = [0, 255, 255, 255];
            }
            if inside([0, 0, 2, 4]) || inside([14, 10, 16, 14]) {
                colour = [255, 255, 0, 255];
            }
            let corner = [0, SIDE - 1].contains(&x) && [0, SIDE - 1].contains(&y);
            let float: f32 = if [3, 11].contains(&x) && [11, 13].contains(&y) {
                0.25
            } else if corner {
                -2.5
            } else if y == 7 {
                0.75
            } else {
                -1.0
            };
            colours.extend(colour);
            tags.extend(tag.to_le_bytes());
            stencils.push(stencil);
            floats.extend(float.to_le_bytes());
        }
    }
    [colours, tags, stencils, floats].concat()
}

/// What the draw from a record naming its first instance leaves by Vulkan's
/// rules: that instance's rectangle at 1, 1 three by two in 8 × 8.
fn first_instance_by_the_rules() -> Vec<u8> {
    (0..8u8)
        .flat_map(|y| {
            (0..8u8).flat_map(move |x| {
                if (1..4).contains(&x) && (1..3).contains(&y) {
                    [255, 0, 255, 255]
                } else {
                    [0; 4]
                }
            })
        })
        .collect()
}

/// What the four-sample pass resolves to by Vulkan's rules, as half floats:
/// in each pixel of 8 × 8, a quarter of the colour (1, 0, 0.5, 1) for each of
/// the standard sample positions the mask names that lies within 2.5 × 6.5
/// of the corner.
fn resolved_by_the_rules() -> Vec<u8> {
    const STANDARD: [(f32, f32); 4] = [
        (0.375, 0.125),
        (0.875, 0.375),
        (0.125, 0.625),
        (0.625, 0.875),
    ];
    const MASK: u32 = 0b0111;
    let mut bytes = Vec::new();
    for y in 0..8u8 {
        for x in 0..8u8 {
            let covered = (0..)
                .zip(STANDARD)
                .filter(|&(sample, (across, down))| {
                    MASK & 1 << sample != 0
                        && f32::from(x) + across < 2.5
                        && f32::from(y) + down < 6.5
                })
                .count();
            // Nought to three quarters, and half of each.
            let quarters: [u16; 4] = [0, 0x3400, 0x3800, 0x3a00];
            let eighths: [u16; 4] = [0, 0x3000, 0x3400, 0x3600];
            let channels = [quarters[covered], 0, eighths[covered], quarters[covered]];
            bytes.extend(channels.iter().flat_map(|channel| channel.to_le_bytes()));
        }
    }
    bytes
}

#[test]
fn the_render_work_leaves_what_vulkan_defines_for_its_draws() {
    let Some(Rendered {
        passes,
        resolved,
        first_instance,
        states_first_instance,
        // Their own tests hold them to the rules.
        pictures: _,
        refused,
    }) = expected().render
    else {
        panic!("the software device states every use the render work makes");
    };
    assert_eq!(refused, [], "every part of its pictures drawn");
    let rules = passes_by_the_rules();
    assert_eq!(passes.len(), rules.len());
    if let Some(at) = passes
        .iter()
        .zip(&rules)
        .position(|(left, held)| left != held)
    {
        panic!(
            "byte {at} of the passes reads {} where the rules leave {}",
            passes[at], rules[at]
        );
    }
    assert_eq!(resolved, Some(resolved_by_the_rules()));
    assert!(states_first_instance);
    assert_eq!(first_instance, Ok(first_instance_by_the_rules()));
}

/// A part of the pictures a device refused is said beside what it drew of every
/// other, each still held to the reference.
#[test]
fn a_part_of_the_pictures_refused_hides_nothing_of_the_rest() {
    let expected = expected();
    let mut answered = expected.clone();
    let render = answered.render.as_mut().expect("drawn");
    let refusal = Refusal {
        step: "the stores' pictures",
        family: None,
        why: Error::Lost(Loss::Overran),
    };
    render.refused.push(refusal.clone());
    render.pictures.pop();
    let first = render.pictures.first_mut().expect("a picture");
    first.bytes[0] ^= 1;
    let found = compare(&answered, &expected);
    let [Difference::Picture { of, .. }, refused] = found.as_slice() else {
        panic!("a picture and a refusal, not {found:?}");
    };
    assert_eq!(*of, expected.render.as_ref().expect("drawn").pictures[0].of);
    assert_eq!(*refused, Difference::Refused(refusal));
}

/// A part of the pictures the reference itself refused is said: a device whose
/// pictures nothing was held to agrees to nothing.
#[test]
fn a_part_of_the_pictures_the_reference_refused_is_not_passed_over() {
    let answered = expected();
    let mut expected = answered.clone();
    let render = expected.render.as_mut().expect("drawn");
    let refusal = Refusal {
        step: "the stores' pictures",
        family: None,
        why: Error::OutOfMemory,
    };
    render.refused.push(refusal.clone());
    render.pictures.pop();
    assert_eq!(compare(&answered, &expected), [Difference::Unheld(refusal)]);
}

#[test]
fn a_draw_naming_its_first_instance_is_held_to_what_the_device_states() {
    let expected = expected();
    let with = |states: bool, answer: Result<Vec<u8>, Error>| {
        let mut answered = expected.clone();
        if let Some(render) = answered.render.as_mut() {
            (render.states_first_instance, render.first_instance) = (states, answer);
        }
        compare(&answered, &expected)
    };
    let lost = Err(Error::Lost(Loss::Fault));
    assert_eq!(with(false, lost.clone()), [], "lost, stating none");
    assert_eq!(
        with(false, Ok(first_instance_by_the_rules())),
        [Difference::FirstInstanceAnswer {
            device: Ok(()),
            expected: Err(Error::Lost(Loss::Fault)),
        }],
        "drawn, stating none"
    );
    assert_eq!(
        with(true, lost),
        [Difference::FirstInstanceAnswer {
            device: Err(Error::Lost(Loss::Fault)),
            expected: Ok(()),
        }],
        "lost, stating them"
    );
    let mut drawn = first_instance_by_the_rules();
    drawn[13] ^= 0x10;
    let [Difference::FirstInstance {
        at,
        device,
        reference,
    }] = with(true, Ok(drawn))[..]
    else {
        panic!("a byte the draw left");
    };
    assert_eq!((at, device ^ reference), (13, 0x10));
}

#[test]
fn the_work_leaves_its_pattern_its_fill_and_both_copied_back() {
    let answer = expected();
    let [only] = answer.transfers.as_slice() else {
        panic!("the reference's one family runs the transfers");
    };
    let bytes = &only.bytes;
    assert_eq!(&bytes[..4096], super::pattern(4096).as_slice());
    assert_eq!(&bytes[4096..4100], &0x5a5a_a5a5_u32.to_le_bytes());
    // Copied out at 400 and back from 0, so the copy begins 400 bytes of
    // zeroes before the pattern.
    let back = 16 << 10;
    assert!(bytes[back..back + 400].iter().all(|&byte| byte == 0));
    assert_eq!(
        &bytes[back + 400..back + 400 + 4096],
        super::pattern(4096).as_slice()
    );
    assert!(only.refused.is_some(), "a fill past its buffer is refused");
}

/// A device whose first queue family runs every kind of work and whose
/// second is a copy engine, stating no format's use beside copying it.
fn copying_beside() -> Device {
    let mut info: DeviceInfo = software().info().clone();
    info.formats = FormatTable::from_fn(|_| FormatFeatures::NONE);
    let mut engine = info.queue_families[0];
    engine.capabilities = QueueCapabilities::TRANSFER;
    info.queue_families
        .try_push(engine)
        .expect("room for a copy engine");
    Device::hardware(Transfers::new(), info, &[Depth::of(1); 2], Arc::new(Still)).expect("a device")
}

#[test]
fn the_transfers_run_on_every_family_stating_them_each_held_to_the_reference() {
    let answer = work(&copying_beside()).expect("the work ran");
    let held = &expected().transfers[0];
    let families: Vec<u32> = answer.transfers.iter().map(|left| left.family).collect();
    assert_eq!(families, [0, 1], "the copy engine among them");
    for left in &answer.transfers {
        assert_eq!(
            (&left.bytes, left.refused),
            (&held.bytes, held.refused),
            "family {}",
            left.family
        );
    }
    let mut copied = answer.clone();
    copied.transfers[1].bytes[9] ^= 2;
    let reference = Answer {
        transfers: alloc::vec![held.clone()],
        ..answer
    };
    assert_eq!(
        compare(&copied, &reference),
        [Difference::Byte {
            family: 1,
            at: 9,
            device: held.bytes[9] ^ 2,
            reference: held.bytes[9],
        }],
        "the copy engine's difference names it"
    );
}

#[test]
fn the_work_runs_every_pinned_pass_and_loses_a_context_past_the_device_s_counts() {
    let answer = expected();
    let passes = answer.passes.as_ref().expect("the reference computes");
    assert_eq!(passes.len(), SET.len());
    for (pinned, left) in SET.iter().zip(passes) {
        let sample = (pinned.sample)().expect("a sample");
        let lengths: Vec<usize> = left.iter().map(Vec::len).collect();
        let given: Vec<usize> = sample.buffers.iter().map(Vec::len).collect();
        assert_eq!(lengths, given, "{}", pinned.name);
        assert_ne!(*left, sample.buffers, "{} ran", pinned.name);
    }
    assert_eq!(answer.past_counts, Some(Err(Error::Lost(Loss::Fault))));
}

/// The words `bytes` hold, in order.
fn words(bytes: &[u8]) -> Vec<u32> {
    let (words, rest) = bytes.as_chunks::<4>();
    assert!(rest.is_empty());
    words.iter().map(|word| u32::from_le_bytes(*word)).collect()
}

#[test]
fn the_image_work_leaves_its_copies_clears_and_what_its_dispatch_wrote() {
    let images = expected()
        .images
        .expect("the software device states every use the work makes");
    // Two colour images of 160 bytes, a depth plane, two stencil layers, then
    // the dispatch's words, its stored texels and its marks.
    let (colour, rest) = images.bytes.split_at(320);
    let (depth, rest) = rest.split_at(64);
    let (stencil, rest) = rest.split_at(32);
    let (written, rest) = rest.split_at(192);
    let (stored, marks) = rest.split_at(64);
    assert_eq!(marks.len(), 64);
    let second_level = &colour[160 + 128..];
    assert!(
        second_level
            .chunks(4)
            .all(|texel| texel == [255, 0, 255, 0]),
        "the clear, as unsigned normalised bytes: {second_level:?}"
    );
    let ramp: Vec<f32> = (0u8..16)
        .map(|at| f32::from(at % 5) * 0.2 + 0.125)
        .collect();
    let copied: Vec<f32> = words(depth).into_iter().map(f32::from_bits).collect();
    assert_eq!(copied, ramp, "the depths copied in");
    assert_eq!(stencil, [[9u8; 16], [3u8; 16]].concat().as_slice());
    let expected_words: Vec<u32> = (0u32..16)
        .flat_map(|at| {
            let column = f32::from(u8::try_from(at % 4).expect("small")) / 4.0;
            let compared = u32::from(column <= ramp[at as usize]);
            [at * at + 3, at * 7 + 1, compared]
        })
        .collect();
    assert_eq!(words(written), expected_words, "fetched, sampled, compared");
    let fetched_back: Vec<u32> = (0u32..16).map(|at| at * at + 3 + 100).collect();
    assert_eq!(words(stored), fetched_back);
    let marked: Vec<u32> = (0u32..16).map(|at| at + 1000).collect();
    assert_eq!(words(marks), marked);
}

#[test]
fn a_device_stating_less_than_the_image_work_uses_is_not_held_to_it() {
    let expected = expected();
    let mut stating_less = expected.clone();
    stating_less.images = None;
    assert_eq!(compare(&stating_less, &expected), []);
    let mut differing = expected.clone();
    if let Some(images) = differing.images.as_mut() {
        images.bytes[200] ^= 4;
    }
    differing.past_counts = Some(Ok(()));
    let [Difference::Image(ImageDifference::Byte {
        at,
        device,
        reference,
    }), Difference::PastCounts { .. }] = compare(&differing, &expected)[..]
    else {
        panic!("an image byte, and then the counts");
    };
    assert_eq!((at, device ^ reference), (200, 4));
}

#[test]
fn a_device_drawing_less_than_the_render_work_uses_is_not_held_to_it() {
    let expected = expected();
    let mut drawing_nothing = expected.clone();
    drawing_nothing.render = None;
    assert_eq!(compare(&drawing_nothing, &expected), []);
    let mut one_sample = expected.clone();
    if let Some(render) = one_sample.render.as_mut() {
        render.resolved = None;
    }
    assert_eq!(compare(&one_sample, &expected), []);

    let mut resolving = expected.clone();
    if let Some(resolved) = resolving
        .render
        .as_mut()
        .and_then(|render| render.resolved.as_mut())
    {
        resolved[9] ^= 2;
    }
    resolving.past_counts = Some(Ok(()));
    let [Difference::Resolved {
        at,
        device,
        reference,
    }, Difference::PastCounts { .. }] = compare(&resolving, &expected)[..]
    else {
        panic!("a resolved byte, and then the counts");
    };
    assert_eq!((at, device ^ reference), (9, 2));
    let mut drawing = resolving.clone();
    if let Some(render) = drawing.render.as_mut() {
        render.passes[700] ^= 8;
    }
    let [Difference::Render {
        at,
        device,
        reference,
    }, Difference::Resolved { .. }, Difference::PastCounts { .. }] =
        compare(&drawing, &expected)[..]
    else {
        panic!("a byte of the passes, and then of the resolved samples");
    };
    assert_eq!((at, device ^ reference), (700, 8));
    if let Some(images) = drawing.images.as_mut() {
        images.bytes[0] ^= 1;
    }
    assert!(
        matches!(
            compare(&drawing, &expected)[..],
            [
                Difference::Image(ImageDifference::Byte { at: 0, .. }),
                Difference::Render { .. },
                Difference::Resolved { .. },
                Difference::PastCounts { .. },
            ]
        ),
        "an image byte, before the render work"
    );
}

#[test]
fn two_devices_running_the_work_alike_agree() {
    let answered = work(&software()).expect("the device ran");
    assert_eq!(compare(&answered, &expected()), []);
}

/// A device serving transfers alone is held to them and to nothing it
/// cannot run.
#[test]
fn a_device_running_transfers_alone_is_held_to_its_transfers() {
    let answer = work(&transfers()).expect("its transfers ran");
    assert_eq!(answer.passes, None);
    assert_eq!(answer.images, None);
    assert_eq!(answer.render, None);
    assert_eq!(answer.past_counts, None);
    let expected = expected();
    assert_eq!(compare(&answer, &expected), []);
    let mut wrong = answer;
    wrong.transfers[0].bytes[8] ^= 1;
    assert!(matches!(
        compare(&wrong, &expected)[..],
        [Difference::Byte { at: 8, .. }]
    ));
}

/// The pinned set's context refused is the set's refusal, not its first
/// pass's: one context for each family's transfers is made, and none more.
#[test]
fn a_context_the_pinned_set_is_refused_is_named_for_the_set() {
    let device = transferring_first_on(Transfers::making(2));
    assert_eq!(
        work(&device).err(),
        Some(Refusal {
            step: PINNED_SET,
            family: None,
            why: Error::OutOfMemory,
        })
    );
}

#[test]
fn each_part_s_difference_is_found_where_it_first_is() {
    let expected = expected();
    let mut byte = expected.clone();
    byte.transfers[0].bytes[16 << 10] ^= 1;
    byte.passes.as_mut().expect("passes")[3][0][5] ^= 1;
    let [Difference::Byte {
        family,
        at,
        device,
        reference,
    }, Difference::Pass { name, at: 5, .. }] = compare(&byte, &expected)[..]
    else {
        panic!("a byte of the transfers, and then a pass's word");
    };
    assert_eq!((family, at, device ^ reference), (0, 16 << 10, 1));
    assert_eq!(name, SET[3].name);

    let mut refusal = expected.clone();
    refusal.transfers[0].refused = None;
    assert!(matches!(
        compare(&refusal, &expected)[..],
        [Difference::Refusal {
            family: 0,
            device: None,
            ..
        }]
    ));

    let mut word = expected.clone();
    let last = SET.len() - 1;
    word.passes.as_mut().expect("passes")[last][1][1] ^= 0x100;
    word.past_counts = Some(Ok(()));
    let [Difference::Pass {
        name,
        binding,
        at,
        device,
        reference,
    }, Difference::PastCounts { .. }] = compare(&word, &expected)[..]
    else {
        panic!("a pass's word, and then the counts");
    };
    assert_eq!((name, binding, at), (SET[last].name, 1, 1));
    assert_eq!(device ^ reference, 0x100);

    let mut ran = expected.clone();
    ran.past_counts = Some(Ok(()));
    assert_eq!(
        compare(&ran, &expected),
        [Difference::PastCounts {
            device: Some(Ok(())),
            reference: expected.past_counts,
        }]
    );
    let mut unbounded = expected.clone();
    unbounded.past_counts = None;
    assert_eq!(
        compare(&unbounded, &expected),
        [],
        "a device no count is past is not held to it"
    );
}

/// The image work `answer` holds, to change.
fn images(answer: &mut Answer) -> &mut super::Images {
    answer.images.as_mut().expect("the image work")
}

/// What the image work left of `format`'s fetched texels or filtered
/// samples among `parts`, to change.
fn words_of(
    parts: &mut [(tairix_gpu::Format, Vec<u32>)],
    format: tairix_gpu::Format,
) -> &mut [u32] {
    parts
        .iter_mut()
        .find(|(each, _)| *each == format)
        .map(|(_, words)| words.as_mut_slice())
        .expect("a format the software device samples and filters")
}

#[test]
fn each_shape_fetched_texel_comparison_and_filtered_sample_is_held_where_it_first_differs() {
    use tairix_gpu::Format::{Depth16Unorm, Depth32Float, R8Unorm, Rgba8Unorm};
    let expected = expected();

    // Shape 2's first level is two layers of 64 by 64 four-byte texels, and
    // its second level's first layer 32 by 32.
    let mut shape = expected.clone();
    images(&mut shape).shapes[2][64 * 64 * 4 * 2 + 32 * 32 * 4 + 5] ^= 2;
    assert!(
        matches!(
            compare(&shape, &expected)[..],
            [Difference::Image(ImageDifference::Shape {
                shape: 2,
                level: 1,
                layer: 1,
                at: 5,
                ..
            })]
        ),
        "{:?}",
        compare(&shape, &expected)
    );

    let mut fetched = expected.clone();
    words_of(&mut images(&mut fetched).fetched, R8Unorm)[3 * 4 + 1] ^= 1;
    assert!(matches!(
        compare(&fetched, &expected)[..],
        [Difference::Image(ImageDifference::Fetched {
            format: R8Unorm,
            texel: 3,
            channel: 1,
            ..
        })]
    ));
    let mut depth = expected.clone();
    words_of(&mut images(&mut depth).fetched, Depth32Float)[2 * 4 + 1] ^= 1;
    assert_eq!(
        compare(&depth, &expected),
        [],
        "a depth's other channels are the device's"
    );
    words_of(&mut images(&mut depth).fetched, Depth32Float)[2 * 4] ^= 1;
    assert!(matches!(
        compare(&depth, &expected)[..],
        [Difference::Image(ImageDifference::Fetched {
            format: Depth32Float,
            texel: 2,
            channel: 0,
            ..
        })]
    ));
    let mut compared = expected.clone();
    words_of(&mut images(&mut compared).compared, Depth16Unorm)[2 * 2 + 1] = 0;
    assert!(matches!(
        compare(&compared, &expected)[..],
        [Difference::Image(ImageDifference::Compared {
            format: Depth16Unorm,
            texel: 2,
            above: true,
            device: 0,
            ..
        })]
    ));
    let mut fewer = expected.clone();
    images(&mut fewer)
        .fetched
        .retain(|(format, _)| *format != R8Unorm);
    images(&mut fewer).filtered.clear();
    assert_eq!(
        compare(&fewer, &expected),
        [],
        "a device sampling fewer formats is held to those it samples"
    );

    let precision = images(&mut expected.clone()).precision;
    let allowed = crate::images::filtered(Rgba8Unorm)
        .expect("a filtered format")
        .allowed(2, precision);
    let sample = |nudge: f32| {
        let mut answer = expected.clone();
        let word = &mut words_of(&mut images(&mut answer).filtered, Rgba8Unorm)[5 * 4 + 2];
        *word = (f32::from_bits(*word) + nudge).to_bits();
        compare(&answer, &expected)
    };
    #[expect(
        clippy::cast_possible_truncation,
        reason = "an allowance well within a single"
    )]
    let allowed = allowed as f32;
    assert_eq!(sample(allowed / 2.0), []);
    assert!(matches!(
        sample(allowed * 2.0)[..],
        [Difference::Image(ImageDifference::Filtered {
            format: Rgba8Unorm,
            sample: 5,
            channel: 2,
            ..
        })]
    ));
    assert!(matches!(
        sample(f32::NAN)[..],
        [Difference::Image(ImageDifference::Filtered {
            sample: 5,
            ..
        })]
    ));
}

/// A channel of fixed point is held to reading as its own code, every other
/// channel to the bit.
#[test]
fn a_fixed_point_channel_is_read_as_its_own_code_and_every_other_to_the_bit() {
    use tairix_gpu::Format::{R8Uint, R8Unorm};
    let expected = expected();
    let nudged = |format, change: &dyn Fn(u32) -> u32| {
        let mut answer = expected.clone();
        let words = words_of(&mut images(&mut answer).fetched, format);
        // A texel whose first channel reads more than a tenth as a single.
        let at = words
            .iter()
            .step_by(4)
            .position(|&word| f32::from_bits(word) > 0.1)
            .unwrap_or(0)
            * 4;
        words[at] = change(words[at]);
        compare(&answer, &expected)
    };
    assert_eq!(nudged(R8Unorm, &|word| word + 1), [], "a place apart");
    let next_code = |word: u32| (f32::from_bits(word) + 1.0 / 255.0).to_bits();
    assert!(matches!(
        nudged(R8Unorm, &next_code)[..],
        [Difference::Image(ImageDifference::Fetched {
            format: R8Unorm,
            channel: 0,
            ..
        })]
    ));
    assert!(matches!(
        nudged(R8Uint, &|word| word ^ 1)[..],
        [Difference::Image(ImageDifference::Fetched {
            format: R8Uint,
            ..
        })]
    ));
}

#[test]
fn an_agreement_names_what_the_device_was_not_held_to() {
    let expected = expected();
    assert_eq!(
        agreement(&expected, InPlace::Right),
        "agrees with the software device"
    );
    for unheld in [InPlace::Unstated, InPlace::Unmapped] {
        assert_eq!(
            agreement(&expected, unheld),
            "agrees with the software device; not held to the copies into this program's own memory"
        );
    }
    let mut less = expected.clone();
    less.images = None;
    less.corpus[0].left = None;
    assert_eq!(
        agreement(&less, InPlace::Right),
        alloc::format!(
            "agrees with the software device; not held to the image work, {}",
            less.corpus[0].family
        )
    );
    let mut least = expected.clone();
    least.passes = None;
    least.images = None;
    least.render = None;
    least.past_counts = None;
    assert_eq!(
        super::unheld(&least),
        [PINNED_SET, "the image work", "the render work", PAST_COUNTS]
    );
}

#[test]
fn a_refusal_names_its_step_and_a_transfer_difference_its_queue_family() {
    let refused = expected().transfers[0].refused;
    let text = alloc::format!(
        "{}",
        Difference::Refusal {
            family: 1,
            device: None,
            reference: refused,
        }
    );
    assert!(
        text.starts_with(
            "on queue family 1, a fill past its buffer was run where the software device's was refused ("
        ),
        "{text}"
    );
    let byte = Difference::Byte {
        family: 0,
        at: 7,
        device: 1,
        reference: 0x10,
    };
    assert_eq!(
        alloc::format!("{byte}"),
        "on queue family 0, byte 7 reads 0x01 where the software device left 0x10"
    );
    let step = Difference::Refused(Refusal {
        step: PAST_COUNTS,
        family: None,
        why: Error::Unsupported,
    });
    assert!(
        alloc::format!("{step}").starts_with("refused a dispatch past the device's counts: "),
        "{step}"
    );
    let unheld = Difference::Unheld(Refusal {
        step: "the stores' pictures",
        family: None,
        why: Error::OutOfMemory,
    });
    assert!(
        alloc::format!("{unheld}").starts_with(
            "could not be held to all of the work: the software device refused the stores' pictures: "
        ),
        "{unheld}"
    );
    let on_family = Refusal {
        step: TRANSFERS,
        family: Some(1),
        why: Error::Unsupported,
    };
    assert!(
        alloc::format!("{on_family}").starts_with("the transfers on queue family 1: "),
        "{on_family}"
    );
}

#[test]
fn a_difference_reads_as_what_each_device_did() {
    let pass = Difference::Pass {
        name: "fill",
        binding: 0,
        at: 9,
        device: 0x8040_2010,
        reference: 0x8040_2011,
    };
    assert_eq!(
        alloc::format!("{pass}"),
        "the fill pass left 0x80402010 at word 9 of binding 0 where the software device left 0x80402011"
    );
    let counts = Difference::PastCounts {
        device: Some(Ok(())),
        reference: Some(Err(Error::Lost(Loss::Fault))),
    };
    assert!(
        alloc::format!("{counts}").starts_with(
            "a dispatch past the device's counts was run where the software device's was answered ("
        ),
        "{counts}"
    );
    let render = Difference::Render {
        at: 12,
        device: 0x33,
        reference: 0x99,
    };
    assert_eq!(
        alloc::format!("{render}"),
        "byte 12 of the render work reads 0x33 where the software device left 0x99"
    );
    let resolved = Difference::Resolved {
        at: 0,
        device: 0x66,
        reference: 0x33,
    };
    assert_eq!(
        alloc::format!("{resolved}"),
        "byte 0 of the resolved samples reads 0x66 where the software device left 0x33"
    );
    let first = Difference::FirstInstance {
        at: 5,
        device: 0,
        reference: 0x33,
    };
    assert_eq!(
        alloc::format!("{first}"),
        "byte 5 of the draw naming its first instance reads 0x00 where the software device left 0x33"
    );
    let answered = Difference::FirstInstanceAnswer {
        device: Ok(()),
        expected: Err(Error::Lost(Loss::Fault)),
    };
    let text = alloc::format!("{answered}");
    assert!(
        text.starts_with("a draw naming its first instance was run where it must be answered ("),
        "{text}"
    );
}

#[test]
fn an_image_difference_reads_as_what_each_device_did() {
    let said = |difference| alloc::format!("{}", Difference::Image(difference));
    assert_eq!(
        said(ImageDifference::Byte {
            at: 3,
            device: 0xff,
            reference: 0,
        }),
        "byte 3 of the image work reads 0xff where the software device left 0x00"
    );
    assert_eq!(
        said(ImageDifference::Shape {
            shape: 2,
            level: 1,
            layer: 1,
            at: 5,
            device: 1,
            reference: 3,
        }),
        "byte 5 of layer 1 of level 1 of the 64x64x1 R32Uint image reads 0x01 where the software device left 0x03"
    );
    assert_eq!(
        said(ImageDifference::Fetched {
            format: tairix_gpu::Format::R8Unorm,
            texel: 3,
            channel: 1,
            device: 0x3f80_0000,
            reference: 0,
        }),
        "channel 1 of texel 3 fetched from the R8Unorm image reads 0x3f800000 where the software device fetched 0x00000000"
    );
    assert_eq!(
        said(ImageDifference::Compared {
            format: tairix_gpu::Format::Depth16Unorm,
            texel: 4,
            above: false,
            device: 0,
            reference: 1.0f32.to_bits(),
        }),
        "texel 4 of the Depth16Unorm image compared with a reference just below its depth answers 0 where the software device answered 1"
    );
    assert_eq!(
        said(ImageDifference::Filtered {
            format: tairix_gpu::Format::Rgba8Unorm,
            sample: 5,
            channel: 2,
            device: 0.5f32.to_bits(),
            reference: 0.25f32.to_bits(),
            allowed: 0.125f64.to_bits(),
        }),
        "channel 2 of filtered sample 5 of the Rgba8Unorm image reads 0.5 where the software device's 0.25 allows 0.125 either way"
    );
}

/// Every locale's document names the switches the parser accepts: the
/// tokens are language-neutral, so each translation carries them as the
/// canonical one does. Read from the bundle's own on-disk `Help/` tree.
#[test]
fn help_documents_the_parser_switches() {
    let help_root = alloc::format!("{}/Help", env!("CARGO_MANIFEST_DIR"));
    for locale in tairix_help::REQUIRED_LOCALES {
        let path = alloc::format!("{help_root}/{locale}/gpucheck.md");
        let text =
            std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("read {path}: {err}"));
        for switch in [
            "`-h, -?`",
            "`--present`",
            "`--time`",
            "`--shader FILE`",
            "`--words N`",
        ] {
            assert!(
                text.contains(switch),
                "{locale}/gpucheck.md must document {switch}"
            );
        }
    }
}

#[test]
fn the_command_line_takes_present_time_and_the_help_switches_and_nothing_else() {
    assert_eq!(command(&[]), Ok(Command::Check));
    assert_eq!(command(&["--present"]), Ok(Command::Present));
    assert_eq!(command(&["--pres"]), Ok(Command::Present), "abbreviated");
    assert_eq!(command(&["--time"]), Ok(Command::Time));
    for help in ["-h", "-?", "--help"] {
        assert_eq!(command(&[help]), Ok(Command::Help), "{help}");
        assert_eq!(command(&["--present", help]), Ok(Command::Help), "{help}");
        assert_eq!(command(&[help, "now"]), Ok(Command::Help), "{help}");
    }
    for refused in [&["-x"][..], &["--present=yes"], &["--check"]] {
        assert!(
            matches!(command(refused), Err(CommandError::Option(_))),
            "{refused:?}"
        );
    }
    assert_eq!(
        command(&["--present", "now"])
            .map_err(|refused| alloc::string::ToString::to_string(&refused)),
        Err(alloc::string::String::from("extra operand 'now'"))
    );
}

#[test]
fn the_command_line_takes_a_kernel_and_the_length_of_its_buffer() {
    let shader = |file, words| Ok(Command::Shader { file, words });
    assert_eq!(
        command(&["--shader", "k.wgsl"]),
        shader("k.wgsl", DEFAULT_WORDS)
    );
    assert_eq!(
        command(&["--shader=k.spv", "--words", "64"]),
        shader("k.spv", 64)
    );
    assert_eq!(
        command(&["--words=1", "--shader", "a", "--shader", "b"]),
        shader("b", 1),
        "the last kernel named"
    );
    let most = alloc::format!("{MAX_WORDS}");
    assert_eq!(
        command(&["--shader", "k", "--words", &most]),
        shader("k", MAX_WORDS)
    );
    let past = alloc::format!("{}", MAX_WORDS + 1);
    for count in ["0", "-1", "x", "1.5", "", past.as_str()] {
        assert_eq!(
            command(&["--shader", "k", "--words", count]),
            Err(CommandError::Words(count.into())),
            "{count:?}"
        );
    }
    assert_eq!(
        command(&["--words", "4"]),
        Err(CommandError::WordsWithoutShader)
    );
    for (both, one, other) in [
        (&["--present", "--shader", "k"][..], "--present", "--shader"),
        (&["--shader", "k", "--time"], "--time", "--shader"),
        (&["--time", "--present"], "--present", "--time"),
        (
            &["--time", "--present", "--words", "4"],
            "--present",
            "--time",
        ),
    ] {
        let refused = command(both).expect_err("one thing at a time");
        assert_eq!(refused, CommandError::Exclusive(one, other), "{both:?}");
        assert_eq!(
            alloc::string::ToString::to_string(&refused),
            alloc::format!("{one} and {other} exclude each other")
        );
    }
    assert_eq!(
        command(&["--time", "--words", "4"]),
        Err(CommandError::WordsWithoutShader)
    );
    assert!(matches!(
        command(&["--shader"]),
        Err(CommandError::Option(_))
    ));
    assert!(matches!(
        command(&["--shader", "k", "extra"]),
        Err(CommandError::ExtraOperand(_))
    ));
}
