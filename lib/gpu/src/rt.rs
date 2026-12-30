//! The served device over the kernel's IPC: the serve loop a GPU's driver
//! runs on its channel, and [`Device::connect`], a client's way to it.

use alloc::boxed::Box;
use alloc::sync::Arc;

use tairix_abi::gpu::{
    encode_stats_reply, GpuUsage, GPU_MAX_REQUEST, GPU_REGION_MAX, GPU_REGION_MIN,
    GPU_STATS_REQUEST,
};
use tairix_abi::time::NO_TIMEOUT_NS;
use tairix_abi::{Errno, ProcId, ShareTerms, WaitSetOp, WaitSourceKind};
use tairix_rt::shm::{MappedGrant, SharedRegion};
use tairix_rt::sync::{Mutex, WorkerWake};
use tairix_rt::ServedCall;

use crate::device::Device;
use crate::remote::{Link, Remote};
use crate::serve::{Channel, Region, Server};
use crate::software::Spawn;
use crate::wire::ops::ExportToken;
use crate::Error;

/// The most workers a serve loop runs requests on, whatever the processors:
/// a containment bound on the threads one driver keeps.
pub const MAX_SERVE_WORKERS: usize = 8;

// The largest region must carry the largest module, which crosses whole.
const _: () = assert!(GPU_REGION_MAX >= tairix_spirv::MAX_MODULE_BYTES);

const ENDPOINT_TOKEN: u64 = 1;
const PEER_EXIT_TOKEN: u64 = 2;
const WAKE_TOKEN: u64 = 3;
const STATS_TOKEN: u64 = 4;

/// The kernel's channel, as the runtime serves it.
struct RtChannel {
    endpoint: u64,
    stats: u64,
    wake: WorkerWake,
}

/// A client's region, mapped from its grant, its length kept beside the
/// mapping a copy holds.
struct RtRegion {
    len: usize,
    grant: Mutex<MappedGrant>,
}

impl Region for RtRegion {
    fn len(&self) -> usize {
        self.len
    }

    fn read(&self, at: usize, out: &mut [u8]) {
        let grant = self.grant.lock();
        if let Some(bytes) = grant.bytes().get(at..at.saturating_add(out.len())) {
            out.copy_from_slice(bytes);
        }
    }

    fn write(&self, at: usize, data: &[u8]) {
        let mut grant = self.grant.lock();
        if let Some(bytes) = grant.bytes_mut().get_mut(at..at.saturating_add(data.len())) {
            bytes.copy_from_slice(data);
        }
    }

    fn lend(
        &self,
        at: usize,
        len: usize,
        copy: &mut dyn FnMut(&[u8]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let grant = self.grant.lock();
        let end = at.checked_add(len).ok_or(Error::OutOfRange)?;
        copy(grant.bytes().get(at..end).ok_or(Error::OutOfRange)?)
    }

    fn lend_mut(
        &self,
        at: usize,
        len: usize,
        copy: &mut dyn FnMut(&mut [u8]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let mut grant = self.grant.lock();
        let end = at.checked_add(len).ok_or(Error::OutOfRange)?;
        copy(
            grant
                .bytes_mut()
                .get_mut(at..end)
                .ok_or(Error::OutOfRange)?,
        )
    }
}

impl Channel for RtChannel {
    fn reply(&self, ticket: u64, frame: &[u8]) {
        // A caller gone meanwhile had its call withdrawn: no one to answer.
        let _ = tairix_rt::call_reply(self.endpoint, ticket, frame);
    }

    fn tell(&self, ticket: u64, usage: Result<GpuUsage, Errno>) {
        let _ = tairix_rt::call_reply(self.stats, ticket, &encode_stats_reply(usage));
    }

    fn map(
        &self,
        client: ProcId,
        grant: u64,
        least: usize,
        most: usize,
    ) -> Result<Arc<dyn Region>, Errno> {
        let mapped = MappedGrant::map(client, grant, least, most)?;
        crate::shared(RtRegion {
            len: mapped.len(),
            grant: Mutex::new(mapped),
        })
        .map(|region| region as Arc<dyn Region>)
        .map_err(|_| Errno::OutOfMemory)
    }

    fn watch(&self, client: ProcId) -> Result<(), Errno> {
        tairix_rt::peer_watch(client)
    }

    fn unwatch(&self, client: ProcId) {
        let _ = tairix_rt::peer_unwatch(client);
    }

    fn token(&self) -> Result<ExportToken, Errno> {
        let mut token = ExportToken::default();
        tairix_rt::random_fill(&mut token)?;
        Ok(token)
    }

    fn wake(&self) {
        self.wake.nudge();
    }
}

/// Serve `device` on `endpoint`, a GPU's device channel its driver bound, and
/// what it does on `stats`, its statistics endpoint, for the life of the
/// process: requests run on as many as `workers` threads `threads` starts, at
/// most [`MAX_SERVE_WORKERS`].
///
/// # Errors
///
/// Why the loop could not go on: a device not in this process, a wake or
/// wait set the kernel refused, or a channel lost.
pub fn serve(
    device: &Device,
    (endpoint, stats): (u64, u64),
    threads: &dyn Spawn,
    workers: usize,
) -> Errno {
    let Some(local) = device.served.clone() else {
        return Errno::NotSupported;
    };
    let wake = WorkerWake::create();
    let Some(read) = wake.read_end() else {
        return Errno::OutOfMemory;
    };
    let set = match Errno::syscall_result(tairix_rt::waitset_create()) {
        Ok(set) => set,
        Err(errno) => return errno,
    };
    for (kind, id, token) in [
        (WaitSourceKind::Endpoint, endpoint, ENDPOINT_TOKEN),
        (WaitSourceKind::Endpoint, stats, STATS_TOKEN),
        (WaitSourceKind::PeerExit, 0, PEER_EXIT_TOKEN),
        (WaitSourceKind::Stream, u64::from(read), WAKE_TOKEN),
    ] {
        let joined = tairix_rt::waitset_ctl(set, WaitSetOp::Add, kind, id, token);
        if joined != 0 {
            return Errno::from_syscall(joined);
        }
    }
    let channel = Arc::new(RtChannel {
        endpoint,
        stats,
        wake,
    });
    let server = Server::new(local, Arc::clone(&channel) as Arc<dyn Channel>);
    let workers = server.start_workers(threads, workers.min(MAX_SERVE_WORKERS));
    run(&server, &mut RtKernel { set, channel }, workers)
}

/// What the serve loop takes from the kernel.
trait Kernel {
    /// The token of the source ready next in turn, waiting as long as
    /// `timeout` for one: `None` once it passes.
    fn wait(&mut self, timeout: u64) -> Result<Option<u64>, Errno>;
    /// One call queued on the channel, its request read into `request`.
    fn receive(&mut self, request: &mut [u8]) -> Result<Option<ServedCall>, Errno>;
    /// Who made the call `ticket`, attested while it is in service.
    fn caller(&mut self, ticket: u64) -> Result<ProcId, Errno>;
    /// The oldest exit of a client watched.
    fn exited(&mut self) -> Option<ProcId>;
    /// Take the runtime's wake.
    fn woken(&mut self);
    /// One question queued on the statistics endpoint, one that asks for
    /// anything else refused here.
    fn asked(&mut self) -> Result<Option<u64>, Errno>;
}

/// The kernel's own wait set and channel.
struct RtKernel {
    set: u64,
    channel: Arc<RtChannel>,
}

impl Kernel for RtKernel {
    fn wait(&mut self, timeout: u64) -> Result<Option<u64>, Errno> {
        tairix_rt::waitset_wait(self.set, timeout)
    }

    fn receive(&mut self, request: &mut [u8]) -> Result<Option<ServedCall>, Errno> {
        tairix_rt::call_recv_ready(self.channel.endpoint, request)
    }

    fn caller(&mut self, ticket: u64) -> Result<ProcId, Errno> {
        tairix_rt::peer_origin(self.channel.endpoint, ticket).map(|origin| origin.proc_id())
    }

    fn exited(&mut self) -> Option<ProcId> {
        tairix_rt::peer_exit_take().ok()
    }

    fn woken(&mut self) {
        self.channel.wake.drain();
    }

    fn asked(&mut self) -> Result<Option<u64>, Errno> {
        let mut request = [0u8; GPU_STATS_REQUEST.len()];
        let Some(call) = tairix_rt::call_recv_ready(self.channel.stats, &mut request)? else {
            return Ok(None);
        };
        if request.get(..call.len) == Some(&GPU_STATS_REQUEST[..]) {
            return Ok(Some(call.ticket));
        }
        self.channel.tell(call.ticket, Err(Errno::BadMagic));
        Ok(None)
    }
}

/// Serve on `kernel` until its channel is lost, one source a turn: the wait
/// hands its ready sources out in turn, and the soonest deadline is looked at
/// before each wait, so no stream of calls holds back an exit, a wake, a
/// question of the device's statistics or the watchdog.
fn run(server: &Server, kernel: &mut impl Kernel, workers: usize) -> Errno {
    let mut request = [0u8; GPU_MAX_REQUEST];
    loop {
        let timeout = server.before_wait().unwrap_or(NO_TIMEOUT_NS);
        let token = match kernel.wait(timeout) {
            Ok(Some(token)) => token,
            Ok(None) => continue,
            Err(errno) => return errno,
        };
        match token {
            ENDPOINT_TOKEN => {
                let call = match kernel.receive(&mut request) {
                    Ok(Some(call)) => call,
                    Ok(None) => continue,
                    Err(errno) => return errno,
                };
                let frame = request.get(..call.len).unwrap_or(&[]);
                // Read while the call is in service, before anything else.
                match kernel.caller(call.ticket) {
                    Ok(caller) => server.serve(call.ticket, caller, frame, workers),
                    Err(errno) => server.refuse_call(call.ticket, errno),
                }
            }
            PEER_EXIT_TOKEN => {
                while let Some(peer) = kernel.exited() {
                    server.client_exited(peer, None, workers);
                }
            }
            STATS_TOKEN => match kernel.asked() {
                Ok(Some(ticket)) => server.tell(ticket, workers),
                Ok(None) => {}
                Err(errno) => return errno,
            },
            _ => {
                kernel.woken();
                server.moved();
            }
        }
    }
}

/// A client's channel to a served device, and its region.
struct RtLink {
    endpoint: u64,
    region: Mutex<SharedRegion>,
    len: usize,
}

impl Link for RtLink {
    fn call(&self, request: &[u8], reply: &mut [u8]) -> Result<usize, Errno> {
        tairix_rt::ipc_call(self.endpoint, request, reply).map_err(Errno::from_syscall)
    }

    fn region_len(&self) -> usize {
        self.len
    }

    fn write_region(&self, at: usize, data: &[u8]) {
        let mut region = self.region.lock();
        if let Some(bytes) = region
            .bytes_mut()
            .get_mut(at..at.saturating_add(data.len()))
        {
            bytes.copy_from_slice(data);
        }
    }

    fn read_region(&self, at: usize, out: &mut [u8]) {
        let region = self.region.lock();
        if let Some(bytes) = region.bytes().get(at..at.saturating_add(out.len())) {
            out.copy_from_slice(bytes);
        }
    }

    fn grant(&self, region: u64, terms: ShareTerms) -> Result<u64, Errno> {
        let grant = tairix_rt::shm_grant(region, self.endpoint, terms);
        u64::try_from(grant)
            .ok()
            .filter(|&grant| grant >= 1)
            .ok_or_else(|| Errno::from_syscall(grant))
    }
}

impl Device {
    /// The device a driver serves on `endpoint`, a channel
    /// [`GPU_DEVICES`](tairix_abi::sysinfo::SysinfoQueryId::GPU_DEVICES)
    /// lists, reached through a region of `region_bytes` the device copies
    /// its bytes through: between [`GPU_REGION_MIN`] and [`GPU_REGION_MAX`],
    /// and as large as the largest module this client makes a pipeline of,
    /// which crosses whole.
    ///
    /// # Errors
    ///
    /// [`Errno::LengthOutOfRange`] for a region outside those bounds,
    /// [`Errno::PermissionDenied`] for a caller without the capability the
    /// channel demands, and the channel's or the region's refusal otherwise.
    pub fn connect(endpoint: u64, region_bytes: usize) -> Result<Self, Errno> {
        if !(GPU_REGION_MIN..=GPU_REGION_MAX).contains(&region_bytes) {
            return Err(Errno::LengthOutOfRange);
        }
        let region = SharedRegion::create(region_bytes).ok_or(Errno::OutOfMemory)?;
        let grant = tairix_rt::shm_grant(region.id(), endpoint, ShareTerms::Open);
        let grant = u64::try_from(grant).map_err(|_| Errno::from_syscall(grant))?;
        let link = RtLink {
            endpoint,
            len: region.bytes().len(),
            region: Mutex::new(region),
        };
        let remote = Remote::open(Box::new(link), grant)?;
        Ok(Self {
            host: crate::shared(remote).map_err(|_| Errno::OutOfMemory)?,
            served: None,
        })
    }
}

#[cfg(test)]
#[path = "rt_tests.rs"]
mod tests;
