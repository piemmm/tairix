//! Selects the barrier instruction `tairix-dma-barrier` compiles in:
//! `dma_barrier_native` and `dma_barrier_native_<arch>` on a native Tier-1
//! target; anywhere else the no-op host fallback compiles.

fn main() {
    tairix_buildcfg::emit_native_arch("dma_barrier_native");
}
