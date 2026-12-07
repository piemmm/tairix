//! The worker's half of a session (`plans/RISCOS-EMULATOR.md` §15.1): the
//! kernel made from what the front end started it with — every module the
//! session has, the VDU drivers, the zone, the desktop font, the pressure
//! gauge, the key its caches hash under, its platform's layout, and in
//! machine mode the machine's chips, their absence otherwise — and the
//! machine's pressure handed on as it moves.

use alloc::boxed::Box;
use alloc::vec::Vec;

use tairix_log::DiscardSink;
use tairix_reclaim::{PressureBand, PressureGauge};
use tairix_riscos_kernel::module::Builtin;
use tairix_riscos_kernel::os::{Config, Host};
use tairix_riscos_session::protocol::Platform;
use tairix_riscos_session::worker::{Session, Started, Unconfigured};
use tairix_tz::Zone;

/// Every crate's built-in modules, in the order the session has them.
static MODULES: [&[&Builtin]; 8] = [
    &tairix_riscos_filing::MODULES,
    &tairix_riscos_vdu::MODULES,
    &tairix_riscos_draw::MODULES,
    &tairix_riscos_font::MODULES,
    &tairix_riscos_basic::MODULES,
    &tairix_riscos_clib::MODULES,
    &tairix_riscos_sound::MODULES,
    &tairix_riscos_wimp::MODULES,
];

/// Where the session's caches record what they decide: nowhere, as a
/// canonical sandbox has no log of its own.
static DISCARD: DiscardSink = DiscardSink;

/// The machine's memory pressure as the worker's process reads and reports
/// it.
pub trait Memory {
    /// The gauge the session's caches read.
    fn gauge(&self) -> &'static (dyn PressureGauge + 'static);

    /// The machine's pressure is now `band`.
    fn report(&self, band: PressureBand);
}

/// The worker's session.
pub struct Worker<M> {
    memory: M,
}

impl<M: Memory> Worker<M> {
    /// The session of a worker whose pressure is `memory`'s.
    pub const fn new(memory: M) -> Self {
        Self { memory }
    }
}

/// Every module of [`MODULES`], kept for the worker's life, which is its
/// session's: none where there is no memory for the list.
fn modules() -> Option<&'static [&'static Builtin]> {
    let mut all = Vec::new();
    all.try_reserve_exact(MODULES.iter().map(|modules| modules.len()).sum())
        .ok()?;
    all.extend(MODULES.iter().flat_map(|modules| modules.iter().copied()));
    Some(Vec::leak(all))
}

/// The zone `name` of `store`, the store kept for the worker's life.
fn zone(store: Vec<u8>, name: &str) -> Result<Zone<'static>, Unconfigured> {
    let info = tairix_tz::keep(store)
        .map_err(|_| Unconfigured::Refused("a zone store the zone reader refuses"))?;
    info.zone(name)
        .ok_or(Unconfigured::Refused("a zone its store does not hold"))
}

impl<M: Memory> Session for Worker<M> {
    fn config(&mut self, host: Box<dyn Host>, started: Started) -> Result<Config, Unconfigured> {
        let zone = match started.zone {
            Some((store, name)) => zone(store, &name)?,
            None => Zone::UTC,
        };
        self.memory.report(started.pressure);
        // RISC OS 5's layout admits no 26-bit code, so no access of its
        // programs is one machine mode could answer: they abort as there.
        let chips = match started.platform {
            Platform::Bits32 => None,
            platform => Some(
                tairix_riscos_machine::chips(platform.machine()).ok_or(Unconfigured::NoMemory)?,
            ),
        };
        Ok(Config {
            model: started.platform.model(started.ceiling),
            memo_pages: started.memo_pages,
            host,
            vdu: Some(tairix_riscos_vdu::DRIVERS),
            modules: modules().ok_or(Unconfigured::NoMemory)?,
            zone,
            desktop_font: started.font,
            desktop_screen: started.screen,
            pressure: self.memory.gauge(),
            log: &DISCARD,
            cache_key: started.cache_key,
            show: None,
            chips,
        })
    }

    fn pressure(&mut self, band: PressureBand) {
        self.memory.report(band);
    }
}

#[cfg(test)]
mod tests;
