//! Host pins that every boot entry is unsafe to call: each trusts what the
//! trampoline hands it — a tree or boot record address, the boot CPU, masked
//! interrupts — which no other caller can vouch for. The entries cannot run on
//! the host, so their sources are read; the needles live here, where none can
//! match itself.

const MAIN: &str = include_str!("main.rs");
const X86_64_BOOT: &str = include_str!("x86_64/boot.rs");
const TRAMPOLINES: [(&str, &str); 3] = [
    ("x86_64", include_str!("../../arch/x86_64/src/entry.rs")),
    ("aarch64", include_str!("../../arch/aarch64/src/entry.rs")),
    ("riscv64", include_str!("../../arch/riscv64/src/entry.rs")),
];

#[test]
fn every_kernel_main_is_unsafe_to_call() {
    let entries = MAIN
        .matches("pub unsafe extern \"C\" fn kernel_main(")
        .count();
    assert_eq!(entries, 3, "one per freestanding port");
    assert!(!MAIN.contains("pub extern \"C\" fn"));
}

#[test]
fn the_x86_64_boot_and_its_bring_up_are_unsafe_to_call() {
    for name in ["boot", "boot_with_init", "bring_up_bsp"] {
        assert!(
            X86_64_BOOT.contains(&std::format!("pub unsafe fn {name}(")),
            "{name}"
        );
        assert!(
            !X86_64_BOOT.contains(&std::format!("pub fn {name}(")),
            "{name}"
        );
    }
}

#[test]
fn every_trampolines_rust_entry_is_unsafe_to_call() {
    for (port, entry) in TRAMPOLINES {
        let needle = std::format!("pub unsafe extern \"C\" fn tairix_arch_{port}_main(");
        assert!(entry.contains(&needle), "{port}");
        assert!(!entry.contains("pub extern \"C\" fn"), "{port}");
    }
}

/// Every source of the freestanding ports that exports a symbol for its
/// assembly to call.
const EXPORTING: [(&str, &str); 21] = [
    (
        "aarch64/src/entry.rs",
        include_str!("../../arch/aarch64/src/entry.rs"),
    ),
    (
        "aarch64/src/exceptions.rs",
        include_str!("../../arch/aarch64/src/exceptions.rs"),
    ),
    (
        "aarch64/src/smp.rs",
        include_str!("../../arch/aarch64/src/smp.rs"),
    ),
    (
        "aarch64/src/takeover.rs",
        include_str!("../../arch/aarch64/src/takeover.rs"),
    ),
    (
        "riscv64/src/entry.rs",
        include_str!("../../arch/riscv64/src/entry.rs"),
    ),
    (
        "riscv64/src/smp.rs",
        include_str!("../../arch/riscv64/src/smp.rs"),
    ),
    (
        "riscv64/src/takeover.rs",
        include_str!("../../arch/riscv64/src/takeover.rs"),
    ),
    (
        "riscv64/src/trap.rs",
        include_str!("../../arch/riscv64/src/trap.rs"),
    ),
    (
        "x86_64/src/entry.rs",
        include_str!("../../arch/x86_64/src/entry.rs"),
    ),
    (
        "x86_64/src/exceptions.rs",
        include_str!("../../arch/x86_64/src/exceptions.rs"),
    ),
    (
        "x86_64/src/fault.rs",
        include_str!("../../arch/x86_64/src/fault.rs"),
    ),
    (
        "x86_64/src/fpu.rs",
        include_str!("../../arch/x86_64/src/fpu.rs"),
    ),
    (
        "x86_64/src/interrupts.rs",
        include_str!("../../arch/x86_64/src/interrupts.rs"),
    ),
    (
        "x86_64/src/irq.rs",
        include_str!("../../arch/x86_64/src/irq.rs"),
    ),
    (
        "x86_64/src/lib.rs",
        include_str!("../../arch/x86_64/src/lib.rs"),
    ),
    (
        "x86_64/src/preempt.rs",
        include_str!("../../arch/x86_64/src/preempt.rs"),
    ),
    (
        "x86_64/src/smp.rs",
        include_str!("../../arch/x86_64/src/smp.rs"),
    ),
    (
        "x86_64/src/syscall_entry.rs",
        include_str!("../../arch/x86_64/src/syscall_entry.rs"),
    ),
    (
        "x86_64/src/takeover.rs",
        include_str!("../../arch/x86_64/src/takeover.rs"),
    ),
    (
        "x86_64/src/tlb_shootdown.rs",
        include_str!("../../arch/x86_64/src/tlb_shootdown.rs"),
    ),
    (
        "x86_64/src/xstate.rs",
        include_str!("../../arch/x86_64/src/xstate.rs"),
    ),
];

#[test]
fn every_function_the_ports_export_is_unsafe_to_call() {
    for (file, source) in EXPORTING {
        let lines: std::vec::Vec<&str> = source.lines().collect();
        for (at, line) in lines.iter().enumerate() {
            if line.trim() != "#[no_mangle]" {
                continue;
            }
            let item = lines[at + 1..]
                .iter()
                .find(|item| !item.trim_start().starts_with("#["))
                .copied()
                .unwrap_or_default();
            if item.contains("fn ") {
                assert!(item.contains("unsafe "), "{file}:{}: {item}", at + 2);
            }
        }
    }
}
