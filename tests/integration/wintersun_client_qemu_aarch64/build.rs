//! Build script: the aarch64 `virt` vertical build, its tree describing the
//! RAM the runner gives the guest.

fn main() {
    tairix_itest_harness::aarch64_virt_guest_build_with_ram(
        1,
        tairix_test_board_wire::WINTERSUN_CLIENT_RAM_MIB,
    );
}
