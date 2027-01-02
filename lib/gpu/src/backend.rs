//! The seam between the model and what runs a device's work.
//!
//! The model checks, charges, files and orders everything a context asks;
//! a backend is what the work runs on: the memory it reaches, the form of
//! each object it reads, and the engines its jobs run on.

use alloc::sync::Arc;
use core::fmt::Debug;

use tairix_abi::driver::clock::ClockRate;

use crate::binding::{BindSetLayoutState, Bound};
use crate::command::Op;
use crate::device::Shared;
use crate::fair::FairGuard;
use crate::hardware::ClientRegion;
use crate::image::{BufferViewDesc, ImageDesc, ImageViewDesc};
use crate::info::DeviceInfo;
use crate::memory::{Budget, Charge, Upkeep};
use crate::model::Model;
use crate::pipeline::StagePlan;
use crate::render::RenderPlan;
use crate::resource::MemoryRequirements;
use crate::sampler::SamplerDesc;
use crate::Error;

/// The clocks a device's work runs at, each where its driver knows it.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Clocks {
    /// The device's own.
    pub own: Option<ClockRate>,
    /// The one its way to memory runs at, where that is another.
    pub memory: Option<ClockRate>,
}

/// What a device's work runs on.
pub(crate) trait Backend: Sized + Send + Sync + 'static {
    /// A context as the device holds it, let go once the model's context and
    /// the last of its memory and work are, holding the charge for what the
    /// device keeps for it until the device has let that go.
    type Context: Send + Sync;
    /// A memory as the device holds it, standing for the charges paying for
    /// it until its last holder lets it go.
    type Memory: Debug + Send + Sync;
    /// An image as the device holds it: how its texels lie in its memory.
    type Image: Debug + Send + Sync;
    /// A view of an image as the device reads it.
    type View: Debug + Send + Sync;
    /// A texel buffer as the device reads it.
    type BufferView: Debug + Send + Sync;
    /// A sampler as the device samples with it.
    type Sampler: Debug + Send + Sync;
    /// A bind set's descriptors as the device reads them.
    type Set: Debug + Send + Sync;
    /// A compute pipeline's program.
    type Compute: Debug + Send + Sync;
    /// A render pipeline's programs and the tables a draw reads.
    type Render: Debug + Send + Sync;
    /// What the device keeps for its work under its lock.
    type Pool: Pool;

    /// Whether the model's deadlines need watching from outside: a backend
    /// that meters its own work ends an overrun itself.
    const WATCHED: bool;
    /// Whether each thing made of a context may wait behind another being made.
    const IN_TURN: bool;

    /// The host bytes a memory of `size` keeps beside the bytes asked for.
    fn overhead(size: u64) -> u64;

    /// The clocks the device's work runs at: its own, and the one its way to
    /// memory runs at where that is another. The default knows neither.
    fn clocks(&self) -> Clocks {
        Clocks::default()
    }

    /// A context's form on the device, for a context that may allocate
    /// `limit` bytes, and the bytes of memory the device keeps for it, which
    /// its limit pays for. Made without the device's lock: a device may be
    /// waited on for it.
    fn create_context(&self, limit: u64) -> Result<(Self::Context, u64), Error>;

    /// Hold `upkeep`, the charge for what the device keeps for `context` and
    /// the host memory sharing it, until the device has let that go: handed
    /// over once, as the model files the context.
    fn keep(context: &mut Self::Context, upkeep: Upkeep);

    /// `size` zeroed bytes of memory type `memory_type` in `context`,
    /// standing for `charges`: its bytes, then what it keeps besides, and for
    /// what `beyond` charges for any of the device's memory it takes past
    /// `size`. Made without the device's lock, which `beyond` takes.
    fn allocate(
        &self,
        context: &Arc<Self::Context>,
        memory: (u32, u64),
        charges: [Charge; 2],
        beyond: impl FnOnce(u64) -> Result<Charge, Error>,
    ) -> Result<Self::Memory, Error>;

    /// The `size` bytes of `region`, a client's own, as memory in `context` the
    /// device reads and writes where they lie: charged and made as
    /// [`Self::allocate`]'s is. Asked only of a device stating a memory type of
    /// its clients' own.
    fn map_client(
        &self,
        context: &Arc<Self::Context>,
        (region, size): (ClientRegion, u64),
        charges: [Charge; 2],
        beyond: impl FnOnce(u64) -> Result<Charge, Error>,
    ) -> Result<Self::Memory, Error> {
        let _ = (context, region, size, charges, beyond);
        Err(Error::Unsupported)
    }

    /// Work of `context` ran past its deadline, losing it, its program gone or
    /// not: a device running work it cannot stop lets the context go once that
    /// work is answered.
    fn lost(&self, context: &Arc<Self::Context>);

    /// Write `data` at `offset` from the CPU, the range proved within it.
    fn write(&self, memory: &Self::Memory, offset: u64, data: &[u8]) -> Result<(), Error>;

    /// Read `out.len()` bytes at `offset` from the CPU, the range proved
    /// within it.
    fn read(&self, memory: &Self::Memory, offset: u64, out: &mut [u8]) -> Result<(), Error>;

    /// An image in `context` of `desc`, which the device of `info` admits,
    /// and what it needs of the memory it is placed in. Made without the
    /// device's lock: a device may be waited on for it.
    fn image(
        &self,
        context: &Arc<Self::Context>,
        info: &DeviceInfo,
        desc: &ImageDesc,
    ) -> Result<(Self::Image, MemoryRequirements), Error>;

    /// Place `image` at `offset` into `memory`, where its requirements of
    /// `size` bytes were proved met, its every texel then reading zero but of
    /// one no pass keeps, which only a pass reads and clears first. Made
    /// without the device's lock.
    fn place(
        &self,
        image: &Self::Image,
        memory: &Self::Memory,
        offset: u64,
        size: u64,
    ) -> Result<(), Error>;

    /// A view of `desc` of an image of `of`, which it was proved to see.
    /// Made without the device's lock.
    fn view(
        &self,
        image: &Self::Image,
        of: &ImageDesc,
        desc: &ImageViewDesc,
    ) -> Result<Self::View, Error>;

    /// A texel buffer of `desc` at `offset` into `memory`, proved within it.
    /// Made without the device's lock.
    fn buffer_view(
        &self,
        memory: &Self::Memory,
        offset: u64,
        desc: &BufferViewDesc,
    ) -> Result<Self::BufferView, Error>;

    /// A sampler in `context` of `desc`, which the device admits. Made
    /// without the device's lock.
    fn sampler(
        &self,
        context: &Arc<Self::Context>,
        desc: &SamplerDesc,
    ) -> Result<Self::Sampler, Error>;

    /// The descriptors in `context` of `resources`, a bind set's every
    /// resource in the order of `layout`, and the host bytes they keep.
    /// Made without the device's lock: a device may be waited on for it.
    fn set(
        &self,
        context: &Arc<Self::Context>,
        layout: &BindSetLayoutState,
        resources: &[Bound<Self>],
    ) -> Result<(Self::Set, u64), Error>;

    /// A compute pipeline's program in `context` from its checked entry
    /// point, made without the device's lock, which `keep` takes to charge
    /// the context for device memory the pipeline keeps before it is made.
    fn compute(
        &self,
        context: &Arc<Self::Context>,
        info: &DeviceInfo,
        stage: &StagePlan<'_>,
        keep: impl Fn(u64) -> Result<Charge, Error>,
    ) -> Result<Prepared<Self, Self::Compute>, Error>;

    /// A render pipeline's programs and tables in `context` from its checked
    /// stages and state, made as [`Self::compute`]'s are.
    fn render(
        &self,
        context: &Arc<Self::Context>,
        info: &DeviceInfo,
        plan: &RenderPlan<'_>,
        keep: impl Fn(u64) -> Result<Charge, Error>,
    ) -> Result<Prepared<Self, Self::Render>, Error>;

    /// The bytes a job of `ops` in `context` makes as it runs, beyond what
    /// they hold queued and what the device keeps for the context already, on
    /// a device whose pool is `pool`.
    fn run_bytes(pool: &Self::Pool, context: &Arc<Self::Context>, ops: &[Op<Self>]) -> u64;

    /// Have the work the model holds ready run: `model` is the device's lock,
    /// held as the change that made it ready left it.
    fn drive(shared: &Shared<Self>, model: FairGuard<'_, Model<Self>>);
}

/// What a pipeline needs of its device's pool.
pub(crate) type Need<B> = <<B as Backend>::Pool as Pool>::Need;

/// What a device's pool lacks of a need, to be made without its lock.
pub(crate) type Plan<B> = <<B as Backend>::Pool as Pool>::Plan;

/// What a device's pool made or let go, to be installed or dropped without
/// its lock.
pub(crate) type Grown<B> = <<B as Backend>::Pool as Pool>::Grown;

/// What a live pipeline holds of its device's pool.
pub(crate) type Hold<B> = <<B as Backend>::Pool as Pool>::Hold;

/// What a running job borrows of its device's pool.
pub(crate) type Lease<B> = <<B as Backend>::Pool as Pool>::Lease;

/// A pipeline's form as its backend made it, what it needs of the pool, and
/// the host bytes it keeps besides its working memory.
pub(crate) struct Prepared<B: Backend, P> {
    pub(crate) form: P,
    pub(crate) need: Need<B>,
    pub(crate) held: u64,
}

/// What a backend keeps for the work it runs, under the device's lock:
/// memory pipelines reserve when made and their jobs borrow as they run.
pub(crate) trait Pool: Send + Sized {
    /// What a pipeline needs of the pool.
    type Need: Copy + Default + Send + Sync;
    /// What a live pipeline holds of the pool.
    type Hold: Send + Sync;
    /// What the pool lacks of a need, to be made without the device's lock.
    type Plan: Send;
    /// What a plan made, or what the pool let go, to be dropped or installed
    /// without the device's lock.
    type Grown: Send + Default;
    /// What a running job borrows of the pool.
    type Lease: Send;

    /// The larger of two needs, part by part.
    fn wider(a: Self::Need, b: Self::Need) -> Self::Need;

    /// Fit the pool to the pipelines still alive, answering what it let go.
    fn prune(&mut self) -> Self::Grown;

    /// Room for a pipeline needing `need`, which charges its context's
    /// `budget` and the `heap` `besides` bytes beside: the claim charged,
    /// and what the pool lacks of it, to be made; and what the pool let go.
    fn plan(
        &mut self,
        need: Self::Need,
        besides: (&Arc<Budget>, u64),
        heap: &Arc<Budget>,
    ) -> (Result<Self::Plan, Error>, Self::Grown);

    /// What `plan` lacked, made, and the pipeline's hold it was planned for.
    fn make(plan: Self::Plan) -> Result<(Self::Hold, Self::Grown), Error>;

    /// Install what a plan made, answering what the pool let go.
    fn install(&mut self, grown: Self::Grown) -> Self::Grown;

    /// Lend what a job needing `need` runs in.
    fn take(&mut self, need: Self::Need) -> Self::Lease;

    /// Take back what a job ran in, answering what the pool let go.
    fn give(&mut self, lease: Self::Lease) -> [Self::Grown; 2];
}

/// The pool of a backend that keeps none.
pub(crate) struct NoPool;

impl Pool for NoPool {
    type Need = ();
    type Hold = ();
    type Plan = ();
    type Grown = ();
    type Lease = ();

    fn wider((): (), (): ()) {}

    fn prune(&mut self) {}

    fn plan(&mut self, (): (), _: (&Arc<Budget>, u64), _: &Arc<Budget>) -> (Result<(), Error>, ()) {
        (Ok(()), ())
    }

    fn make((): ()) -> Result<((), ()), Error> {
        Ok(((), ()))
    }

    fn install(&mut self, (): ()) {}

    fn take(&mut self, (): ()) {}

    fn give(&mut self, (): ()) -> [(); 2] {
        [(), ()]
    }
}

#[cfg(test)]
#[path = "backend_tests.rs"]
pub(crate) mod tests;
