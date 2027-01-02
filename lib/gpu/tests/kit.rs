//! What `tairix_gpu::kit` makes a program's drawing by, driven as a program does: on the
//! software device, its stages written in `tairix_spirv::write`.

use std::sync::Arc;

use tairix_gpu::kit::{flat, level_copy, whole, Drawing, Frames, Kit, Staged};
use tairix_gpu::testing::software;
use tairix_gpu::{
    ClearValue, ColourAttachment, ColourTarget, ContextDesc, Error, Filter, Format, ImageUsage,
    Load, Pass, Resource, SamplerDesc,
};
use tairix_parallel::Serial;
use tairix_spirv::write::{Flat, Real, Shader};
use tairix_spirv::{block, SpecValue};

block! {
    /// What the fragments are told.
    struct Told, ToldView {
        /// What the picture's colour is taken times.
        tint: [f32; 4],
    }
}

/// The switch that has the picture's colours the other way about.
const TURNED: u32 = 1;

const SIZE: (u32, u32) = (8, 4);

const TARGET: ColourTarget = ColourTarget::new(Format::Rgba8Unorm, None);

fn kit() -> Kit {
    let device = software(1 << 28, Arc::new(Serial), None).expect("a device");
    let context = Arc::new(
        device
            .create_context(&ContextDesc::default())
            .expect("a context"),
    );
    Kit::new(&device, &context).expect("a kit")
}

/// A triangle that covers every pixel, its fragments those of a picture bound at 2.
fn stages() -> [Vec<u8>; 2] {
    let mut vertex = Shader::vertex();
    let (index, position) = (vertex.vertex_index(), vertex.position());
    let place = vertex.output::<Real, 2>(0);
    let vertex = vertex.main(|s| {
        let index = s.read(index);
        let x = index.is(1).either(3.0, -1.0);
        let y = index.is(2).either(3.0, -1.0);
        s.write(position, s.vec2(x, y).with(0.0).with(1.0));
        s.write(place, s.vec2(x, y) * 0.5 + 0.5);
    });
    let mut fragment = Shader::fragment().pushed::<Told>();
    let place = fragment.input::<Real, 2>(0);
    let colour = fragment.output::<Real, 4>(0);
    let picture = fragment.texture::<Flat>(2);
    let turned = fragment.switch(TURNED);
    let fragment = fragment.main(|s| {
        let held = s.sample(picture, s.read(place)) * s.pushed::<Told>().tint();
        let about = held.zw().with_pair(held.xy());
        s.write(colour, s.on(turned).pick(about, held));
    });
    [vertex, fragment].map(|stage| stage.expect("written").into_bytes())
}

/// A program draws the picture it is bound, by what it is pushed and as its switches were
/// set when it was made; and what it drew is read back.
#[test]
fn a_program_draws_what_it_is_given() {
    let kit = kit();
    let [vertex, fragment] = stages();
    let on = [SpecValue {
        id: TURNED,
        bits: 1,
    }];
    let plain = Drawing::new(&vertex, Some(&fragment), Some(TARGET));
    let turned = Drawing {
        switches: [&[], &on],
        ..plain
    };

    let mut desc = flat((2, 1), Format::Rgba8Unorm);
    desc.usage = ImageUsage::SAMPLED.with(ImageUsage::TRANSFER_DST);
    let picture = kit.picture(&desc).expect("a picture");
    let nearest = SamplerDesc {
        mag_filter: Filter::Nearest,
        min_filter: Filter::Nearest,
        mipmap_filter: Filter::Nearest,
        ..SamplerDesc::LINEAR
    };
    let sampler = kit.context().create_sampler(&nearest).expect("a sampler");
    let mut onto = flat(SIZE, Format::Rgba8Unorm);
    onto.usage = ImageUsage::COLOR_ATTACHMENT.with(ImageUsage::TRANSFER_SRC);
    let canvas = kit.picture(&onto).expect("a canvas");

    let mut frames = Frames::new(&kit).expect("frames");
    for (drawing, wanted) in [
        (plain, [[200, 100, 50, 255], [10, 20, 30, 255]]),
        (turned, [[50, 255, 200, 100], [30, 255, 10, 20]]),
    ] {
        let program = kit.program(&drawing).expect("a program");
        let bound = [(2, Resource::ImageSampler(picture.view(), &sampler))];
        let set = program.bind(&kit, &bound).expect("bound");
        let done = frames.done().expect("running");
        let at = frames.free(&kit, done).expect("a turn");
        let turn = frames.turn(at).expect("it");
        turn.staged.begin();
        turn.staged.align(256).expect("room");
        let texels = [[100u8, 50, 25, 255], [5, 10, 15, 255]].map(u32::from_le_bytes);
        turn.staged.words(texels).expect("room");
        turn.commands.clear();
        let near = turn.staged.write(&kit).expect("written");
        let copy = level_copy(&desc, (0, 0), (0, 4));
        turn.commands
            .copy_buffer_to_image(near, picture.image(), &[copy])
            .expect("copied");
        let pass = Pass {
            colour: &[ColourAttachment {
                view: canvas.view(),
                resolve: None,
                load: Load::Clear(ClearValue::Float([0.0; 4])),
            }],
            depth_stencil: None,
            area: whole(SIZE),
        };
        let push = Told {
            tint: [2.0, 2.0, 2.0, 1.0],
        }
        .bytes();
        turn.commands
            .render_pass(&pass, |drawer| {
                drawer.draw(&program.over(SIZE, (&[&set], &push), &[]), 0..3, 0..1)
            })
            .expect("drawn");
        frames.queue(&kit, at).expect("queued");
        frames.finish(&kit).expect("done");
        let held = kit.read(canvas.image(), &onto, 4).expect("read back");
        for (at, pixel) in held.as_chunks::<4>().0.iter().enumerate() {
            let side = usize::from(at % SIZE.0 as usize >= SIZE.0 as usize / 2);
            assert_eq!(*pixel, wanted[side], "{at}");
        }
    }
}

/// A turn is taken again only once the frame it was taken for is done, and its memory given
/// back no sooner.
#[test]
fn a_turn_is_its_frame_s_until_that_is_done() {
    let kit = kit();
    let mut frames = Frames::new(&kit).expect("frames");
    assert_eq!((frames.next(), frames.done()), (1, Ok(0)));
    let first = frames.free(&kit, 0).expect("a turn");
    frames.queue(&kit, first).expect("queued");
    assert_eq!(frames.next(), 2);
    let second = frames.free(&kit, 0).expect("another");
    assert_ne!(second, first, "the first may still be drawn from");
    assert_eq!(frames.free(&kit, 1), Ok(first));
    frames.queue(&kit, second).expect("queued");
    frames.leave(&kit, 1).expect("the first at least");
    assert!(frames.done().expect("running") >= 1);
    frames.finish(&kit).expect("both");
    assert_eq!(frames.done(), Ok(2));
    frames.give_back(2);
    assert_eq!(frames.queue(&kit, 9), Err(Error::Stale));
    assert_eq!(frames.next(), 3, "what is refused is no frame");
}

/// Bytes are gathered one after another, each run where it was told to begin; and the memory
/// they are written to is kept until they outgrow it.
#[test]
fn staged_bytes_lie_where_they_were_told() {
    let kit = kit();
    let mut staged = Staged::default();
    assert!(staged.is_empty());
    staged.words([1, 2, 3]).expect("room");
    staged.align(16).expect("room");
    assert_eq!(staged.len(), 16);
    staged.room(4).expect("room").copy_from_slice(&[9; 4]);
    assert_eq!(staged.len(), 20);
    let size = staged.write(&kit).expect("written").size();
    assert!(size >= 20);
    staged.begin();
    assert_eq!(staged.len(), 0);
    staged.words(0..32).expect("room");
    assert_eq!(staged.write(&kit).expect("written").size(), size, "kept");
    staged
        .room(usize::try_from(size).expect("small"))
        .expect("room");
    assert!(staged.write(&kit).expect("written").size() > size);
}

/// A module the validator refuses makes no program, and one that reads nothing is bound
/// nothing.
#[test]
fn what_is_no_module_or_reads_nothing_is_refused() {
    let kit = kit();
    let [vertex, _] = stages();
    let broken = Drawing::new(&vertex[..40], None, Some(TARGET));
    assert_eq!(kit.program(&broken).err(), Some(Error::Malformed));
    let mut fragment = Shader::fragment();
    let colour = fragment.output::<Real, 4>(0);
    let fragment = fragment
        .main(|s| s.write(colour, s.reals([1.0; 4])))
        .expect("written");
    let program = kit.program(&Drawing::new(
        &vertex,
        Some(fragment.module().bytes()),
        Some(TARGET),
    ));
    let program = program.expect("a program");
    assert_eq!(program.bind(&kit, &[]).err(), Some(Error::Bindings));
}
