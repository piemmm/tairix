//! The kernel's half of the RAM self-test: what it shows, records and stops for.
//!
//! The *engine* is architecture-neutral and lives in `tairix_kernel_mem`. The
//! [`Phase::Mem`](crate::init) boot phase has it tell all of RAM apart, before a
//! frame is handed out, and draws the one `TAIRiX <version> <RAM>MiB` identity
//! line: the machine has been shown to have that much memory, each part its own.
//! A word of every page is then proven to hold what it is given before anything of
//! the 2 MiB it lies in is used, by whoever draws from them first or, for the rest,
//! by CPUs with nothing to run (`Rest::prove_more`), so no boot waits for it.
//!
//! Where a fault is found, however late, the number is redrawn in **red** as the MiB
//! offset of the failing location, a diagnostic line states the physical address and
//! the mismatch, and every CPU is stopped — TAIRiX never runs on RAM it could not
//! trust (fail closed, fail loud).
//!
//! The colour is applied to the *number only*, never the `MiB` unit, so the
//! unit stays legible on a monochrome serial line while the figure carries
//! the pass/fail signal on a colour console.

use alloc::boxed::Box;
use alloc::sync::Arc;
use core::fmt::Write as _;

use tairix_kernel_mem::{
    ram_prove_apart, BootMemoryMap, FaultyRam, FrameAllocator, Proving, RamFault, RamProof,
    RegionKind,
};
use tairix_log::Sink;
use tairix_util::fmt::format_hex_u64;

use crate::bootinfo::KernelArch;
use crate::console::ConsoleDevice;

/// One binary mebibyte — the unit the figure is shown in.
const MIB: u64 = 1024 * 1024;

/// The identity prefix, `TAIRiX <version>`, drawn ahead of the RAM figure.
///
/// The version is the workspace crate version stamped in at compile time, so
/// the banner stays bit-reproducible (no build clock). This is the single
/// on-screen owner of the `TAIRiX <version> <RAM>MiB` line — userland `init`
/// prints only the machine-summary line beneath it, never a second copy.
const BANNER_PREFIX: &str = concat!("TAIRiX ", env!("CARGO_PKG_VERSION"));

/// Select-graphic-rendition escape for the passed/verified figure
/// (bright — "light" — green).
const SGR_PASS: &str = "\x1b[92m";
/// Select-graphic-rendition escape for a failing figure (bright red).
const SGR_FAIL: &str = "\x1b[91m";
/// Reset select-graphic-rendition back to the console default.
const SGR_RESET: &str = "\x1b[0m";

/// Capacity of a single rendered banner line.
///
/// Sized for the longest output — the two-line fault report: the coloured
/// counter, then a diagnostic naming three `0x`-prefixed 64-bit values and
/// the fixed wording. 256 bytes clears that comfortably; a formatting
/// overflow is impossible for these inputs and fails closed (the partial
/// line is dropped) rather than corrupting the console.
const LINE_MAX: usize = 256;

/// A bounded, allocation-free `core::fmt::Write` sink over a stack buffer.
///
/// Refuses (fails closed) any write past the buffer's end rather than
/// truncating mid-escape, so a colour sequence is never split.
struct Line {
    buf: [u8; LINE_MAX],
    len: usize,
}

impl Line {
    fn new() -> Self {
        Self {
            buf: [0; LINE_MAX],
            len: 0,
        }
    }

    fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

impl core::fmt::Write for Line {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let bytes = s.as_bytes();
        let end = self.len.checked_add(bytes.len()).ok_or(core::fmt::Error)?;
        if end > self.buf.len() {
            return Err(core::fmt::Error);
        }
        self.buf[self.len..end].copy_from_slice(bytes);
        self.len = end;
        Ok(())
    }
}

/// Render the identity line, `\rTAIRiX <v> <N>MiB`, its figure in light green.
fn identity_line(mib: u64) -> Line {
    let mut line = Line::new();
    let _ = writeln!(line, "\r{BANNER_PREFIX} {SGR_PASS}{mib}{SGR_RESET}MiB");
    line
}

/// Render the fault line: the failing MiB offset in red, then a diagnostic
/// line naming the physical address and the mismatch. Fail loud.
fn fault_lines(fault: RamFault) -> Line {
    let mib = fault.phys.as_u64() / MIB;
    let mut line = Line::new();
    let _ = write!(line, "\r{BANNER_PREFIX} {SGR_FAIL}{mib}{SGR_RESET}MiB");
    let mut phys = [0u8; 16];
    let mut expected = [0u8; 16];
    let mut observed = [0u8; 16];
    let _ = writeln!(
        line,
        "\nRAM self-test FAILED at physical {} (expected {}, read {}); halting.",
        format_hex_u64(fault.phys.as_u64(), &mut phys),
        format_hex_u64(fault.expected, &mut expected),
        format_hex_u64(fault.observed, &mut observed),
    );
    line
}

/// Write `bytes` to every boot console, best-effort: loop over benign short
/// writes and stop on a console that accepts nothing more or errors. The
/// counter lands on *all* consoles — the framebuffer screen and the serial
/// line alike — so neither a graphical nor a headless operator misses the
/// machine proving its own RAM. The boot proceeds whether or not the banner
/// fully lands on any console — it is diagnostic, not a gate.
fn emit(consoles: &[ConsoleDevice], bytes: &[u8]) {
    for console in consoles {
        let mut offset = 0;
        while offset < bytes.len() {
            match console.write_output(&bytes[offset..]) {
                Ok(0) | Err(_) => break,
                Ok(n) => offset += n,
            }
        }
    }
}

/// Record what the self-test proved in the end, read from the memory or only from the
/// caches over it.
///
/// RAM the direct map does not cover is left untested rather than trusted, which the
/// identity line cannot show: it gives the machine's advertised size either way. It
/// means the kernel cannot address some of its own memory by pointer — every consumer
/// that draws such a frame will fail closed — so it is recorded at `Warn` with both
/// totals rather than passing silently.
fn log_selftest(sink: &(dyn Sink + Sync), proof: RamProof, from_memory: bool) {
    use tairix_log::{Event, Field, FieldValue, Level};

    let (level, message) = if proof.unreachable == 0 {
        (Level::Info, "ram self-test covered every usable page")
    } else {
        (
            Level::Warn,
            "ram self-test left usable RAM untested: outside the direct map",
        )
    };
    tairix_log::log(
        sink,
        &Event {
            level,
            id: crate::AuditEvent::RamSelfTest.id(),
            message,
            fields: &[
                Field {
                    key: "verified_bytes",
                    value: FieldValue::UnsignedInt(proof.proven),
                },
                Field {
                    key: "unreachable_bytes",
                    value: FieldValue::UnsignedInt(proof.unreachable),
                },
                Field {
                    key: "read_from",
                    value: FieldValue::Str(if from_memory { "memory" } else { "cache" }),
                },
            ],
        },
    );
}

/// Ends the machine over RAM that does not hold what it is given.
struct Halting<A: 'static> {
    arch: Arc<A>,
    consoles: &'static [ConsoleDevice],
}

impl<A: KernelArch + 'static> FaultyRam for Halting<A> {
    fn found(&self, fault: RamFault) -> ! {
        crate::panic::halt_showing(self.arch.as_ref(), self.consoles, || {
            emit(self.consoles, fault_lines(fault).as_bytes());
        })
    }
}

/// How the RAM of a machine that passed [`begin`] is proven from then on.
pub(crate) struct Begun {
    /// What ends the machine over a fault.
    pub(crate) faulty: &'static dyn FaultyRam,
    /// What is read back comes from the memory, not a cache over it.
    pub(crate) from_memory: bool,
}

/// Tell every part of `map`'s usable RAM, none of it in use yet, apart through the
/// port's direct physical map, and draw the machine's identity line on every one of
/// `consoles` — the framebuffer screen and the serial line alike, so a headless boot
/// shows what a graphical one does. A machine with less memory than it reports ends
/// here.
///
/// A port with no direct physical map (the host/`wasm32` environment) cannot reach
/// physical RAM to test it: nothing is drawn, rather than faked, and the boot goes on.
pub(crate) fn begin<A: KernelArch + 'static>(
    arch: &Arc<A>,
    map: &BootMemoryMap,
    installed_bytes: u64,
    consoles: &'static [ConsoleDevice],
) -> Option<Begun> {
    let physmap = arch.direct_phys_map()?;
    let faulty: &'static Halting<A> = crate::forever(Box::new(Halting {
        arch: Arc::clone(arch),
        consoles,
    }));
    let from_memory = match ram_prove_apart(map, physmap) {
        Ok(from_memory) => from_memory,
        Err(fault) => faulty.found(fault),
    };
    // The installed total to the nearest MiB, as the machine is advertised; where the
    // port reported none, what there is to use.
    let bytes = if installed_bytes > 0 {
        installed_bytes
    } else {
        let usable = map
            .regions()
            .iter()
            .filter(|region| region.kind == RegionKind::Usable);
        usable.map(|region| region.length).sum()
    };
    let mib = bytes.saturating_add(MIB / 2) / MIB;
    emit(consoles, identity_line(mib).as_bytes());
    Some(Begun {
        faulty,
        from_memory,
    })
}

/// The RAM the boot does not wait for.
pub(crate) struct Rest {
    frames: &'static FrameAllocator,
    from_memory: bool,
    log_sink: &'static (dyn Sink + Sync),
}

impl Rest {
    /// What is left to prove of `frames`' RAM, and `log_sink` to record it in once it
    /// all is.
    pub(crate) const fn new(
        frames: &'static FrameAllocator,
        from_memory: bool,
        log_sink: &'static (dyn Sink + Sync),
    ) -> Self {
        Self {
            frames,
            from_memory,
            log_sink,
        }
    }

    /// Prove a little more, for a CPU with nothing to run, answering whether there was
    /// any left to.
    pub(crate) fn prove_more(&self) -> bool {
        match self.frames.prove_next() {
            Proving::Proved => true,
            Proving::Done(proof) => {
                log_selftest(self.log_sink, proof, self.from_memory);
                false
            }
            Proving::Nothing => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_sink::TestSink;
    use crate::AuditEvent;
    use tairix_kernel_mem::{MemoryRegion, PhysAddr, SimPhysMap, PAGE_SIZE};

    fn text(line: &Line) -> &str {
        core::str::from_utf8(line.as_bytes()).expect("ascii banner")
    }

    #[test]
    fn the_identity_line_colours_the_number_alone_light_green_and_closes() {
        let line = identity_line(256);
        let s = text(&line);
        assert!(s.starts_with(&std::format!("\r{BANNER_PREFIX} ")));
        assert!(s.ends_with(&std::format!("{SGR_PASS}256{SGR_RESET}MiB\n")));
    }

    #[test]
    fn fault_line_shows_the_failing_mib_in_red_and_states_the_address() {
        let fault = RamFault {
            phys: PhysAddr::new(3 * MIB + 0x40),
            expected: 0xAAAA_AAAA_AAAA_AAAA,
            observed: 0x8AAA_AAAA_AAAA_AAAA,
        };
        let line = fault_lines(fault);
        let s = text(&line);
        // The failing location is 3 MiB, shown in red.
        assert!(s.contains(&std::format!("{SGR_FAIL}3{SGR_RESET}MiB")));
        assert!(s.contains("RAM self-test FAILED"));
        assert!(s.contains("halting"));
    }

    /// Nothing is recorded of RAM still being proven, and all of it once it has been,
    /// with where what was read back came from; after that there is nothing to do.
    #[test]
    fn the_ram_is_recorded_once_all_of_it_is_proven() {
        const FRAMES: usize = 1100;
        let base = PhysAddr::new(2 * MIB);
        let ram: &'static SimPhysMap =
            crate::forever(Box::new(SimPhysMap::new(base, FRAMES * PAGE_SIZE)));
        let mut map = BootMemoryMap::new();
        map.push(MemoryRegion {
            start: base,
            length: (FRAMES * PAGE_SIZE) as u64,
            kind: RegionKind::Usable,
        });
        let halting: &'static Halting<crate::test_arch::TestArch> =
            crate::forever(Box::new(Halting {
                arch: Arc::new(crate::test_arch::TestArch::with_cpus(1)),
                consoles: &[],
            }));
        let frames =
            FrameAllocator::with_dma_reaches_carved(&map, &[], ram, halting).expect("RAM enough");
        let sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let rest = Rest::new(crate::forever(Box::new(frames)), true, sink);

        for section in 0..3 {
            assert!(rest.prove_more(), "section {section}");
            assert!(sink.snapshot().is_empty());
        }
        assert!(!rest.prove_more());
        assert!(!rest.prove_more());
        let recorded = sink.snapshot();
        let [record] = &recorded[..] else {
            panic!("recorded {} times", recorded.len());
        };
        assert_eq!(record.id, AuditEvent::RamSelfTest.id());
        let field = |key: &str| {
            let found = record.fields.iter().find(|(name, _)| name == key);
            found.map(|(_, value)| value.as_str())
        };
        let bytes = std::format!("{}", FRAMES * PAGE_SIZE);
        assert_eq!(field("verified_bytes"), Some(bytes.as_str()));
        assert_eq!(field("unreachable_bytes"), Some("0"));
        assert_eq!(field("read_from"), Some("memory"));
    }

    #[test]
    fn emit_to_no_console_is_a_silent_no_op() {
        // Simply must not panic when there are no consoles.
        emit(&[], b"ignored");
    }
}
