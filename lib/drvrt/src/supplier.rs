//! A link supplier's view of the kernel about the call it is serving
//! (`plans/SUPPLIERS.md` SL1), behind a host-testable seam.
//!
//! A supplier believes a request its caller quotes only once the kernel
//! confirms the caller holds it, and releases what a caller held when the
//! caller ends. [`RtSupplier`] forwards each question to `tairix_rt`, so every
//! supplier asks it the one way.

use tairix_abi::hwtree::HwResource;
use tairix_abi::waitset::WaitSetOp;
use tairix_abi::{DriverError, Errno, ProcId};

/// What a link supplier asks the kernel about the call it is serving.
pub trait SupplierHost {
    /// The instance whose call `ticket` is in service.
    ///
    /// # Errors
    ///
    /// The kernel's refusal, for a call no longer in service.
    fn caller(&self, ticket: u64) -> Result<ProcId, Errno>;

    /// Whether that caller holds a grant covering `record`.
    ///
    /// # Errors
    ///
    /// The kernel's refusal, other than the answer "no".
    fn caller_holds(&self, ticket: u64, record: &HwResource) -> Result<bool, Errno>;

    /// Answer the call `ticket` with `frame`.
    ///
    /// # Errors
    ///
    /// The kernel's refusal; a caller that has ended cannot be answered.
    fn reply(&mut self, ticket: u64, frame: &[u8]) -> Result<(), Errno>;

    /// Be told when `peer` ends. Idempotent.
    ///
    /// # Errors
    ///
    /// [`Errno::NotFound`] when it already has.
    fn watch(&mut self, peer: ProcId) -> Result<(), Errno>;

    /// Stop being told when `peer` ends.
    fn unwatch(&mut self, peer: ProcId);
}

/// Where a supplier's decisions of kind `R` go: the system log in a driver,
/// a list a test reads back.
pub trait Recorder<R> {
    /// Record `record`.
    fn record(&mut self, record: R);
}

/// The errno a link protocol's reply carries for a refusal from the hardware
/// a supplier drives: what the hardware cannot do is not supported, and what
/// another holder has is busy.
#[must_use]
pub const fn refusal(err: DriverError) -> Errno {
    match err {
        DriverError::Unsupported => Errno::NotSupported,
        DriverError::Busy => Errno::Busy,
        other => other.as_errno(),
    }
}

/// A link supplier, as the loop serving its endpoint drives it.
pub trait Supplier {
    /// Serve the call `ticket` carrying `frame`, answering it now or once
    /// what it waits on happens.
    fn serve(&mut self, ticket: u64, frame: &[u8]);

    /// Drop everything `peer` held; it has ended.
    fn peer_exited(&mut self, peer: ProcId);

    /// Service the device's event source at `index` of those the loop waits
    /// on: an interrupt line, or the answer to a call the supplier posted.
    ///
    /// # Errors
    ///
    /// The fault that ends the service.
    fn woke(&mut self, _index: usize) -> Result<(), DriverError> {
        Ok(())
    }

    /// The kernel silenced the device of the interrupt line at `index`, a line
    /// it shares with a device the kernel drives: turn the device's interrupt
    /// on again and service it. Only a node the kernel can silence is ever
    /// told.
    ///
    /// # Errors
    ///
    /// The fault that ends the service; by default the supplier cannot turn
    /// its device on again, and ends.
    fn silenced(&mut self, _index: usize) -> Result<(), DriverError> {
        Err(DriverError::DeviceFault)
    }

    /// When, in microseconds on the monotonic clock
    /// [`Delay::now_us`](tairix_abi::Delay::now_us) reads, the supplier is
    /// next due [`Supplier::expired`]; [`None`] while it awaits nothing.
    fn deadline_us(&self) -> Option<u64> {
        None
    }

    /// Its deadline came. It moves the deadline on or clears it: one left
    /// passed comes again at once.
    ///
    /// # Errors
    ///
    /// The fault that ends the service.
    fn expired(&mut self) -> Result<(), DriverError> {
        Ok(())
    }

    /// Keep a room member armed, through `member`, on exactly the message
    /// ports the supplier holds a message for that had no room — `member`
    /// adds or deletes the one for a port, answering whether it took — and
    /// answer whether it holds one that waits on a pause instead: one the
    /// kernel had no memory for, or whose port's room could not be watched.
    /// The loop offers that again through [`Supplier::room`] once the pause
    /// has run. Called before every wait.
    fn rooms(&mut self, _member: &mut dyn FnMut(WaitSetOp, u64) -> bool) -> bool {
        false
    }

    /// Room came in a port [`Supplier::rooms`] armed, or its pause ran: offer
    /// again what is held.
    fn room(&mut self) {}
}

/// The kernel, as the supplier serving one endpoint sees it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct RtSupplier {
    endpoint: u64,
}

impl RtSupplier {
    /// The supplier serving `endpoint`.
    #[must_use]
    pub const fn new(endpoint: u64) -> Self {
        Self { endpoint }
    }

    /// The endpoint it serves.
    #[must_use]
    pub const fn endpoint(&self) -> u64 {
        self.endpoint
    }
}

impl SupplierHost for RtSupplier {
    fn caller(&self, ticket: u64) -> Result<ProcId, Errno> {
        tairix_rt::peer_origin(self.endpoint, ticket).map(|origin| origin.proc_id())
    }

    fn caller_holds(&self, ticket: u64, record: &HwResource) -> Result<bool, Errno> {
        match Errno::syscall_result(tairix_rt::call_peer_holds(self.endpoint, ticket, record)) {
            Ok(_) => Ok(true),
            Err(Errno::PermissionDenied) => Ok(false),
            Err(reason) => Err(reason),
        }
    }

    fn reply(&mut self, ticket: u64, frame: &[u8]) -> Result<(), Errno> {
        Errno::syscall_result(tairix_rt::call_reply(self.endpoint, ticket, frame)).map(|_| ())
    }

    fn watch(&mut self, peer: ProcId) -> Result<(), Errno> {
        tairix_rt::peer_watch(peer)
    }

    fn unwatch(&mut self, peer: ProcId) {
        // A watch that already fired has nothing left to remove.
        let _ = tairix_rt::peer_unwatch(peer);
    }
}

/// What a supplier's deadline asks of the loop serving it.
#[cfg(any(test, target_os = "none"))]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum Timer {
    /// It has come.
    Due,
    /// Wait this many nanoseconds at most.
    Wait(u64),
}

/// What `deadline_us` asks of the loop at `now_us`.
#[cfg(any(test, target_os = "none"))]
pub(crate) fn timer(deadline_us: Option<u64>, now_us: u64) -> Timer {
    match deadline_us {
        Some(at) if at <= now_us => Timer::Due,
        Some(at) => Timer::Wait((at - now_us).saturating_mul(tairix_abi::time::NANOS_PER_MICRO)),
        None => Timer::Wait(tairix_abi::time::NO_TIMEOUT_NS),
    }
}

/// Why a supplier could not be told of its silenced devices, as the loop
/// serving it ends for it.
#[cfg(any(test, target_os = "none"))]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum Untold {
    /// Asking a line faulted.
    WaitFaulted,
    /// The supplier could not service what it was told.
    EventFaulted,
}

/// Tell `supplier` of each interrupt line among `wakes` whose device the
/// kernel silenced, and of a fire one holds besides, asking each through
/// `take`, `irq_wait` with no wait: a wait set says only that some member's
/// device was silenced.
#[cfg(any(test, target_os = "none"))]
pub(crate) fn tell_silenced<S: Supplier + ?Sized>(
    wakes: &[tairix_abi::driver::DeviceWake],
    supplier: &mut S,
    mut take: impl FnMut(u64) -> i64,
) -> Result<(), Untold> {
    for (index, wake) in wakes.iter().enumerate() {
        let tairix_abi::driver::DeviceWake::Irq(handle) = *wake else {
            continue;
        };
        let told = match take(handle) {
            0 => supplier.woke(index),
            ret => match Errno::from_syscall(ret) {
                Errno::Silenced => supplier.silenced(index),
                Errno::TimedOut => Ok(()),
                _ => return Err(Untold::WaitFaulted),
            },
        };
        told.map_err(|_| Untold::EventFaulted)?;
    }
    Ok(())
}

#[cfg(test)]
mod silenced_tests {
    use super::{tell_silenced, Supplier, Untold};
    use alloc::vec::Vec;
    use tairix_abi::driver::DeviceWake;
    use tairix_abi::{DriverError, Errno, ProcId};

    #[derive(Default)]
    struct Told {
        woke: Vec<usize>,
        silenced: Vec<usize>,
        refuse: bool,
    }

    impl Supplier for Told {
        fn serve(&mut self, _ticket: u64, _frame: &[u8]) {}

        fn peer_exited(&mut self, _peer: ProcId) {}

        fn woke(&mut self, index: usize) -> Result<(), DriverError> {
            self.woke.push(index);
            Ok(())
        }

        fn silenced(&mut self, index: usize) -> Result<(), DriverError> {
            self.silenced.push(index);
            if self.refuse {
                return Err(DriverError::DeviceFault);
            }
            Ok(())
        }
    }

    #[test]
    fn each_line_is_asked_and_a_silence_or_a_fire_reaches_the_supplier() {
        let wakes = [
            DeviceWake::Irq(10),
            DeviceWake::Port(3),
            DeviceWake::Irq(11),
            DeviceWake::Irq(12),
        ];
        let mut asked = Vec::new();
        let mut told = Told::default();
        let answer = tell_silenced(&wakes, &mut told, |handle| {
            asked.push(handle);
            match handle {
                10 => Errno::Silenced.to_syscall(),
                11 => 0,
                _ => Errno::TimedOut.to_syscall(),
            }
        });
        assert_eq!(answer, Ok(()));
        assert_eq!(asked, [10, 11, 12], "only the interrupt lines are asked");
        assert_eq!(told.silenced, [0]);
        assert_eq!(told.woke, [2], "a fire taken in asking is serviced");
    }

    #[test]
    fn a_line_that_faults_or_a_supplier_that_cannot_recover_ends_the_service() {
        let wakes = [DeviceWake::Irq(10)];
        let mut told = Told::default();
        assert_eq!(
            tell_silenced(&wakes, &mut told, |_| Errno::DeviceFault.to_syscall()),
            Err(Untold::WaitFaulted)
        );
        let mut told = Told {
            refuse: true,
            ..Told::default()
        };
        assert_eq!(
            tell_silenced(&wakes, &mut told, |_| Errno::Silenced.to_syscall()),
            Err(Untold::EventFaulted)
        );
    }

    #[test]
    fn a_supplier_that_never_said_it_could_recover_is_ended() {
        struct Plain;
        impl Supplier for Plain {
            fn serve(&mut self, _ticket: u64, _frame: &[u8]) {}
            fn peer_exited(&mut self, _peer: ProcId) {}
        }
        assert_eq!(
            tell_silenced(&[DeviceWake::Irq(10)], &mut Plain, |_| {
                Errno::Silenced.to_syscall()
            }),
            Err(Untold::EventFaulted)
        );
    }
}

#[cfg(test)]
mod timer_tests {
    use super::{timer, Timer};
    use tairix_abi::time::NO_TIMEOUT_NS;

    #[test]
    fn a_deadline_comes_at_its_instant_and_is_waited_for_until_then() {
        assert_eq!(timer(None, 5), Timer::Wait(NO_TIMEOUT_NS));
        assert_eq!(timer(Some(5), 5), Timer::Due);
        assert_eq!(timer(Some(4), 5), Timer::Due, "a deadline passed");
        assert_eq!(timer(Some(1_005), 5), Timer::Wait(1_000_000));
        assert_eq!(timer(Some(u64::MAX), 0), Timer::Wait(u64::MAX));
    }
}
