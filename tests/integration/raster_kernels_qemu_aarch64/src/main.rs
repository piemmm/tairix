//! The compositor's per-pixel kernels on the aarch64 `virt` board, a claim run
//! by the determinism vertical (`tests/integration/determinism_vertical`). The
//! host suite holds the portable and SSE2 kernels to
//! `tairix_raster::accel::CONFORMANCE_DIGEST` but cannot execute NEON: here
//! every family must take its NEON candidate and the fixed workload must fold
//! to the same constant.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_cpuops::{CpuFeature, CpuFeatureSet, DecisionReason};
    use tairix_itest_port_kernel::Boot;
    use tairix_raster::accel::{conformance_digest, resolve, CONFORMANCE_DIGEST};
    use tairix_test_determinism_vertical::{run, Claim};

    tairix_itest_port_kernel::heap!(tairix_itest_port_kernel::HEAP_BYTES);
    tairix_itest_port_kernel::serial_panic!();
    tairix_itest_port_kernel::entry!(main);

    /// The blend, blur and scan families, resolved against Advanced SIMD, which
    /// every core this target runs on has.
    struct Kernels;

    impl Claim for Kernels {
        const WORKLOAD: &'static str = "raster kernels: resolving against Advanced SIMD";
        const DIGEST: u64 = CONFORMANCE_DIGEST;
        /// The family that did not take its candidate by priority, and the reason
        /// it took what it did: `None` when it had resolved before the run.
        type Refusal = (&'static str, Option<DecisionReason>);

        fn fold() -> Result<u64, Self::Refusal> {
            let decisions = resolve(CpuFeatureSet::new().with(CpuFeature::Asimd));
            let families = [
                ("blend", decisions.blend),
                ("blur", decisions.blur),
                ("scan", decisions.scan),
            ];
            for (family, decision) in families {
                let reason = decision.map(|decision| decision.reason);
                // Priority takes a candidate only once it has passed its self-verify.
                if reason != Some(DecisionReason::Priority) {
                    return Err((family, reason));
                }
            }
            Ok(conformance_digest())
        }
    }

    fn main(_boot: Boot) -> ! {
        run::<Kernels>()
    }
}

#[cfg(not(itest_aarch64))]
fn main() {}
