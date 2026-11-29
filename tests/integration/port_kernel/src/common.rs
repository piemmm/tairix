//! What every port shares: the console, the finisher and the macros a kernel
//! invokes.

use core::sync::atomic::{AtomicBool, Ordering};

use tairix_itest_finisher::FailurePoint;
use tairix_log::{log, Event, EventId, Field, FieldValue, Level};

use crate::{exit_failure, exit_success, park, SERIAL_SINK};

#[doc(hidden)]
pub use tairix_kalloc as __kalloc;
pub use tairix_kalloc::{BOOT_HEAP_BYTES, HEAP_BYTES};

/// A vertical's own progress note.
pub const NOTED: EventId = EventId(40_000);
/// The vertical passed.
pub const PASSED: EventId = EventId(40_001);
/// The vertical failed; its finisher code is the `code` field.
pub const FAILED: EventId = EventId(40_002);

/// One page-aligned 4 KiB page of memory, as a vertical maps it.
#[repr(C, align(4096))]
pub struct Frame(pub [u8; 4096]);

/// An address inside every port's lower translation regime, clear of every
/// window a port maps for itself: where a vertical maps a test page.
pub const TEST_PAGE_VA: u64 = 64 << 30;

/// Set by the run's first report: a CPU deciding another verdict at the same
/// time must not contradict it.
static REPORTED: AtomicBool = AtomicBool::new(false);

/// Claim the run's one report, or park this CPU for good if another has it.
fn claim_report() {
    if REPORTED.swap(true, Ordering::AcqRel) {
        park()
    }
}

/// `message` on the serial console.
pub fn note(message: &'static str) {
    tairix_log::info(&SERIAL_SINK, NOTED, message);
}

/// The vertical passed: `message` said, then the board's success finisher.
/// A verdict another CPU reported first stands, and this CPU parks.
pub fn pass(message: &'static str) -> ! {
    claim_report();
    tairix_log::info(&SERIAL_SINK, PASSED, message);
    exit_success()
}

/// The vertical failed at `point`: its description and code said, then the
/// board's failure finisher, which carries the code where the board can.
pub fn fail(point: impl FailurePoint) -> ! {
    fail_fields(point, None)
}

/// [`fail`], saying beside the code what the vertical saw there.
pub fn fail_with(point: impl FailurePoint, observed: Field<'_>) -> ! {
    fail_fields(point, Some(observed))
}

fn fail_fields(point: impl FailurePoint, observed: Option<Field<'_>>) -> ! {
    claim_report();
    let code = point.code();
    let code = Field {
        key: "code",
        value: FieldValue::UnsignedInt(u64::from(code.get())),
    };
    let both;
    let fields: &[Field<'_>] = match observed {
        Some(observed) => {
            both = [code, observed];
            &both
        }
        None => core::slice::from_ref(&code),
    };
    log(
        &SERIAL_SINK,
        &Event {
            level: Level::Error,
            id: FAILED,
            message: point.describe(),
            fields,
        },
    );
    exit_failure(point.code())
}

/// [`pass`] with `passed`, or [`fail`] at `outcome`'s failure.
pub fn finish<F: FailurePoint>(passed: &'static str, outcome: Result<(), F>) -> ! {
    match outcome {
        Ok(()) => pass(passed),
        Err(point) => fail(point),
    }
}

/// `kernel_main` with this port's entry ABI, handing what the boot trampoline
/// passed to `$run`, a `fn(Boot) -> !`.
#[macro_export]
macro_rules! entry {
    ($run:path) => {
        $crate::__port_entry!($run);
    };
}

/// A `#[panic_handler]` reporting through the port's serial console, for a
/// kernel that links nothing behind the port.
#[macro_export]
macro_rules! serial_panic {
    () => {
        #[panic_handler]
        fn panic(info: &::core::panic::PanicInfo<'_>) -> ! {
            $crate::__serial_panic(info)
        }
    };
}

/// The global allocator `ALLOCATOR` over the `$bytes`-byte arena `HEAP`,
/// names a kernel reaches the allocator it registers by. `$bytes` is
/// `tairix_kalloc`'s `HEAP_BYTES` for a kernel that installs no heap source,
/// `BOOT_HEAP_BYTES` for one that boots the production kernel, which grows its
/// heap.
#[macro_export]
macro_rules! heap {
    ($bytes:expr) => {
        $crate::__port_heap!($bytes);
    };
}

#[cfg(not(itest_riscv64))]
#[doc(hidden)]
#[macro_export]
macro_rules! __port_heap {
    ($bytes:expr) => {
        static HEAP: $crate::__kalloc::Arena<{ $bytes }> = $crate::__kalloc::Arena::ZERO;

        // SAFETY: the arena outlives the binary and the allocator is its only
        // user.
        #[global_allocator]
        static ALLOCATOR: $crate::__kalloc::FreeListAllocator =
            unsafe { $crate::__kalloc::FreeListAllocator::new(HEAP.as_mut_ptr(), $bytes) };
    };
}
