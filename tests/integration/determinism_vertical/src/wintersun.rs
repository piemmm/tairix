//! `WinterSun`'s cross-target claims.

use tairix_itest_port_kernel::note;
use tairix_wintersun_app::digest as client;
use tairix_wintersun_app::error::ClientError;
use tairix_wintersun_figure::digest as figure;
use tairix_wintersun_figure::FigureError;
use tairix_wintersun_rules::digest as rules;
use tairix_wintersun_rules::error::RulesError;
use tairix_wintersun_world::digest as world;
use tairix_wintersun_world::error::WorldError;

use crate::vertical::Claim;

/// The figure engine's reference grid: every figure's rings, strips, planting,
/// gait and quality numbers, and a designer's preview.
pub struct Figure;

impl Claim for Figure {
    const WORKLOAD: &'static str = "figure determinism: drawing the reference grid";
    const DIGEST: u64 = figure::REFERENCE_DIGEST;
    type Refusal = FigureError;

    fn fold() -> Result<u64, FigureError> {
        figure::reference()
    }
}

/// The authoritative simulation's scripted session, folded tick by tick.
pub struct Rules;

impl Claim for Rules {
    const WORKLOAD: &'static str = "rules determinism: playing the scripted session";
    const DIGEST: u64 = rules::REFERENCE_DIGEST;
    type Refusal = RulesError;

    fn fold() -> Result<u64, RulesError> {
        rules::reference_run()
    }
}

/// The world generator's reference realm, then its probe chunks and far
/// patches.
pub struct World;

impl Claim for World {
    const WORKLOAD: &'static str = "world determinism: generating the reference realm";
    const DIGEST: u64 = world::REFERENCE_DIGEST;
    type Refusal = WorldError;

    fn fold() -> Result<u64, WorldError> {
        let mut folding = world::Folding::new(world::reference_params());
        loop {
            if let Some(produced) = folding.step()? {
                return Ok(produced);
            }
            // Said per stage: the runner allows each stage its own silence budget.
            note("world determinism: a stage folded");
        }
    }
}

/// The client's two composited reference frames, the ground art's own digest
/// folded in after them.
pub struct ClientFrame;

impl Claim for ClientFrame {
    const WORKLOAD: &'static str = "client frame: drawing the reference frames";
    const DIGEST: u64 = client::REFERENCE_DIGEST;
    type Refusal = ClientError;

    fn fold() -> Result<u64, ClientError> {
        client::reference()
    }
}
