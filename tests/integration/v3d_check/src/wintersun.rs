//! `WinterSun`'s frames drawn on the V3D over its GPU model, and held to the software
//! device's: the game's own passes as the driver's compiler makes them, through a frame's
//! every draw.

use std::sync::Arc;

use tairix_drv_display_v3d::gpu_model::Model;
use tairix_gpu::testing::software;
use tairix_gpu::Device;
use tairix_reclaim::Unpressured;
use tairix_wintersun_app::camera::{Tilt, Zoom};
use tairix_wintersun_app::frame::{Describer, Stopped};
use tairix_wintersun_app::gpu::Engine;
use tairix_wintersun_app::quality::{Detail, RenderScale};
use tairix_wintersun_app::reference::{cache, Shot, World};
use tairix_wintersun_app::view::Viewport;
use tairix_wintersun_figure::motion::Set;

use crate::canvas::{apart, colours, Canvas, FORMAT, RUNNER, SIZE};
use crate::tests::{on_the_v3d, Kept};

/// The reference scene seen along the ground, to the sky, as `device` draws it: every
/// pixel's bytes.
fn drawn(device: &Device) -> Vec<u8> {
    let canvas = Canvas::new(device, SIZE);
    let mut engine = Engine::new((device, &canvas.context), FORMAT).expect("an engine");
    engine.fit(engine.passes().targets(SIZE, SIZE).expect("targets"));
    let view = Viewport::new(SIZE.0, SIZE.1, RenderScale::ONE).expect("a view");
    let mut world = World::generate(&RUNNER).expect("the reference realm");
    let set = Set::new().expect("the motions");
    let clips = set.clips().expect("the clips");
    let shot = Shot {
        view: &view,
        zoom: Zoom::DEFAULT,
        tilt: Tilt::LOWEST,
        detail: Detail::FINEST,
    };
    let mut tiles = cache(&Unpressured);
    world
        .scene(&clips, shot, &RUNNER, |scene| {
            let mut describer = Describer::new();
            let frame = describer.describe_whole(&view, scene, &RUNNER, &Stopped)?;
            while !engine
                .draw(&frame, &mut tiles, canvas.picture.view())
                .expect("drawn")
            {}
            Ok(())
        })
        .expect("the scene");

    canvas.read()
}

/// The V3D draws the game's frame as the software device does: four pixels in five to the
/// bit, and all but one in thirty within two codes, among which are those a logarithm the
/// hardware approximates has read their material a level finer or coarser.
#[test]
fn wintersun_s_frame_on_the_v3d_s_model_agrees_with_the_software_device() {
    let (model, kept) = (Model::new(), Kept::default());
    let v3d = on_the_v3d(&model, &kept, drawn);
    let device = software(1 << 31, Arc::new(RUNNER), None).expect("the software device");
    let expected = drawn(&device);
    let apart = apart(&v3d, &expected);
    let past = |codes: u8| apart.iter().filter(|&&apart| apart > codes).count();
    let (inexact, off) = (past(0), past(2));
    assert!(
        inexact * 5 <= apart.len() && off * 30 <= apart.len(),
        "of {} pixels {inexact} differ, {off} by more than two codes",
        apart.len()
    );
    let colours = colours(&expected);
    assert!(colours > 1000, "{colours} colours are no scene");
}
