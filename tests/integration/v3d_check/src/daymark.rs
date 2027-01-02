//! Daymark's frames drawn on the V3D over its GPU model, and held to the software device's:
//! every program of the demo's as the driver's compiler makes it, by day and by night.

use std::sync::Arc;

use tairix_daymark::gpu::Engine;
use tairix_daymark::journey::Moment;
use tairix_daymark::scene::{Fineness, Frame, Scene, Stock, Wanted};
use tairix_drv_display_v3d::gpu_model::Model;
use tairix_gpu::testing::software;
use tairix_gpu::Device;

use crate::canvas::{apart, colours, Canvas, FORMAT, RUNNER, SIZE};
use crate::tests::{on_the_v3d, Kept};

/// The moments drawn, every program of the demo's in one or another: past the rocks by day,
/// among the turf with the sun low, and under the lamp.
const MOMENTS: [f64; 3] = [30.0, 44.0, 77.0];

/// Each of them as `device` draws it: every pixel's bytes.
fn drawn(device: &Device, scene: &Scene, stock: &Stock) -> Vec<Vec<u8>> {
    let canvas = Canvas::new(device, SIZE);
    let mut engine = Engine::new((device, &canvas.context), FORMAT, stock).expect("an engine");
    engine.fit(engine.passes().targets(SIZE).expect("targets"));
    let mut frame = Frame::default();
    let mut shown = |at| {
        // As it is drawn in passing, so its sea is smeared by how far the eye has come.
        let moment = Moment::at(at).since(1.0 / 60.0);
        scene
            .work_out(&moment, &Wanted::whole(SIZE), &mut frame, &RUNNER)
            .expect("worked out");
        let onto = (canvas.picture.view(), SIZE);
        engine.draw(&frame, onto, None).expect("drawn");
        canvas.read()
    };
    MOMENTS.into_iter().map(&mut shown).collect()
}

/// The V3D draws them as the software device does: two pixels in three to the bit, the texels
/// of most pictures returned to it as halves; and all but one in fifty within two codes, among
/// which are those an edge crosses, and the grains of turf and stone a logarithm the hardware
/// approximates has read a level finer or coarser.
#[test]
fn daymark_s_frames_on_the_v3d_s_model_agree_with_the_software_device() {
    let (scene, stock) = Scene::new(Fineness::SHOWN, &RUNNER, &mut |_| ()).expect("the scene");
    let (model, kept) = (Model::new(), Kept::default());
    let v3d = on_the_v3d(&model, &kept, |v3d| drawn(v3d, &scene, &stock));
    let device = software(1 << 31, Arc::new(RUNNER), None).expect("the software device");
    let expected = drawn(&device, &scene, &stock);
    for ((at, v3d), expected) in MOMENTS.into_iter().zip(&v3d).zip(&expected) {
        let apart = apart(v3d, expected);
        let past = |codes: u8| apart.iter().filter(|&&apart| apart > codes).count();
        let (inexact, off, far) = (past(0), past(2), past(24));
        assert!(
            inexact * 3 <= apart.len() && off * 50 <= apart.len() && far * 500 <= apart.len(),
            "at {at} s, of {} pixels {inexact} differ, {off} by more than two codes and {far} \
             by more than twenty-four",
            apart.len()
        );
        let colours = colours(expected);
        assert!(colours > 1000, "at {at} s, {colours} colours are no scene");
    }
}
