//! Host pins for every side-channel mechanism the port declares applied.
//!
//! The entry and return paths are naked assembly no host test can run, so
//! each mechanism is checked against the sources they are built from: a
//! profile that says `Applied` fails here while any path lacks the code.
//! The needles live in this file, never in an inspected one, so a needle
//! cannot match itself.

extern crate std;

use std::collections::BTreeSet;
use std::format;
use std::string::String;
use std::vec::Vec;

use super::SideChannel;
use crate::interrupts::stub_align_tests::{
    literal, macro_instructions, reached_by, stub, template_macros, Reached,
};
use tairix_fuzzseed::asm::{invocations, template_instructions};

/// Every source of the port that carries assembly.
pub(crate) const ASM_SOURCES: &[(&str, &str)] = &[
    ("apic.rs", include_str!("apic.rs")),
    ("apic_timer.rs", include_str!("apic_timer.rs")),
    ("backtrace.rs", include_str!("backtrace.rs")),
    ("context.rs", include_str!("context.rs")),
    ("context_hal.rs", include_str!("context_hal.rs")),
    ("exceptions.rs", include_str!("exceptions.rs")),
    ("fault.rs", include_str!("fault.rs")),
    ("fpu.rs", include_str!("fpu.rs")),
    ("gdt.rs", include_str!("gdt.rs")),
    ("interrupts.rs", include_str!("interrupts.rs")),
    ("irq.rs", include_str!("irq.rs")),
    ("irqmask.rs", include_str!("irqmask.rs")),
    ("kernel_root.rs", include_str!("paging/kernel_root.rs")),
    ("lib.rs", include_str!("lib.rs")),
    ("msr.rs", include_str!("msr.rs")),
    ("paging.rs", include_str!("paging.rs")),
    ("percpu.rs", include_str!("percpu.rs")),
    ("pio.rs", include_str!("pio.rs")),
    ("preempt.rs", include_str!("preempt.rs")),
    ("protection.rs", include_str!("protection.rs")),
    ("qemu_exit.rs", include_str!("qemu_exit.rs")),
    ("reset.rs", include_str!("reset.rs")),
    ("serial.rs", include_str!("serial.rs")),
    ("sidechannel.rs", include_str!("sidechannel.rs")),
    ("smp.rs", include_str!("smp.rs")),
    ("syscall_entry.rs", include_str!("syscall_entry.rs")),
    ("takeover.rs", include_str!("takeover.rs")),
    ("tlb_shootdown.rs", include_str!("tlb_shootdown.rs")),
    ("tsc.rs", include_str!("tsc.rs")),
    ("uaccess.rs", include_str!("uaccess.rs")),
    ("userentry.rs", include_str!("userentry.rs")),
    ("xstate.rs", include_str!("xstate.rs")),
    ("ap_trampoline.s", include_str!("ap_trampoline.s")),
    ("boot.s", include_str!("boot.s")),
    ("context.s", include_str!("context.s")),
    ("external_irq.s", include_str!("external_irq.s")),
    ("takeover.s", include_str!("takeover.s")),
];

/// One line of assembly, whitespace-normalised and without its comment, or
/// `None` for a line holding none.
pub(crate) fn assembly_line(line: &str) -> Option<String> {
    let code = line.split('#').next()?.split("//").next()?;
    let text = code.split_whitespace().collect::<Vec<_>>().join(" ");
    (!text.is_empty()).then_some(text)
}

/// The instructions of `source`, whitespace-normalised: every non-comment
/// line of an assembly source; of a Rust one, every string-literal line and
/// every line of a raw string, the form a `global_asm!` template spells
/// assembly in.
pub(crate) fn instructions(name: &str, source: &str) -> Vec<String> {
    if tairix_fuzzseed::sources::is_assembly(name) {
        return source.lines().filter_map(assembly_line).collect();
    }
    let mut out = Vec::new();
    let mut raw = false;
    for line in source.lines() {
        if raw {
            let (content, closed) = line
                .find("\"#")
                .map_or((line, false), |end| (&line[..end], true));
            out.extend(assembly_line(content));
            raw = !closed;
            continue;
        }
        let code = line.split("//").next().unwrap_or("");
        if let Some(open) = code.find("r#\"") {
            let rest = &line[open + 3..];
            if let Some(end) = rest.find("\"#") {
                out.extend(assembly_line(&rest[..end]));
            } else {
                out.extend(assembly_line(rest));
                raw = true;
            }
        } else {
            out.extend(literal(line));
        }
    }
    out
}

/// Every return-to-user instruction in the port, as `(source, index)` into
/// that source's [`instructions`].
fn user_returns() -> Vec<(&'static str, Vec<String>, usize)> {
    let mut out = Vec::new();
    for &(name, source) in ASM_SOURCES {
        let lines = instructions(name, source);
        let sites: Vec<usize> = lines
            .iter()
            .enumerate()
            .filter(|(_, i)| matches!(i.as_str(), "iretq" | "sysretq"))
            .map(|(at, _)| at)
            .collect();
        for at in sites {
            out.push((name, lines.clone(), at));
        }
    }
    out
}

/// Every source of the port that carries assembly is in [`ASM_SOURCES`], so no
/// entry or return path escapes the scans that read it.
#[test]
fn every_source_carrying_assembly_is_inspected() {
    let root = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/src"));
    assert_eq!(
        tairix_fuzzseed::sources::unlisted_assembly(root, ASM_SOURCES).expect("the port's sources"),
        Vec::<String>::new(),
        "each carries assembly but is not inspected"
    );
}

/// The kernel reaches user memory only through the direct map, so nothing
/// opens a user page to it under SMAP: no source spells `stac`.
#[test]
fn no_source_opens_user_pages_to_the_kernel() {
    let root = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/src"));
    for source in tairix_fuzzseed::sources::crate_sources(root).expect("the port's sources") {
        let opens = instructions(source.name(), source.text())
            .iter()
            .any(|instruction| mnemonic_is(instruction, "stac"));
        assert!(!opens, "{} sets RFLAGS.AC", source.relative());
    }
}

/// Whether `instruction`'s mnemonic is `name`.
fn mnemonic_is(instruction: &str, name: &str) -> bool {
    instruction.split_whitespace().next() == Some(name)
}

#[test]
fn the_scan_finds_each_known_return_to_user() {
    let found: BTreeSet<(&str, String)> = user_returns()
        .into_iter()
        .map(|(name, lines, at)| (name, lines[at].clone()))
        .collect();
    for known in [
        ("sidechannel.rs", "iretq"),
        ("syscall_entry.rs", "sysretq"),
        ("userentry.rs", "iretq"),
    ] {
        assert!(
            found.contains(&(known.0, String::from(known.1))),
            "no `{}` found in {}",
            known.1,
            known.0
        );
    }
}

/// Each return that reaches ring 3 swaps the user's GS base back in and then
/// clears the buffers, the clear its last instruction: unconditionally
/// before a return that always reaches ring 3, and behind the saved `CS`
/// test in the template every interrupt stub returns through.
#[test]
fn every_return_to_user_restores_its_gs_base_and_clears_the_buffers_last() {
    if !SideChannel::declared_profile()
        .user_return_buffer_clear
        .is_applied()
    {
        return;
    }
    for (name, lines, at) in user_returns() {
        let (path, label) = match lines[..at].split_last() {
            Some((label, rest)) if label.ends_with(':') => {
                (rest, Some(label.trim_end_matches(':')))
            }
            _ => (&lines[..at], None),
        };
        let [.., swap, clear] = path else {
            panic!("{name}: a return with too little before it");
        };
        assert!(
            clear.starts_with("verw ") && clear.contains("{verw_sel}"),
            "{name}: `{}` returns to user without clearing the buffers last",
            lines[at]
        );
        assert_eq!(
            swap.as_str(),
            "swapgs",
            "{name}: `{}` returns to user under this CPU's GS base",
            lines[at]
        );
        if let Some(label) = label {
            let [.., test, jump, _, _] = path else {
                panic!("{name}: a branch with nothing to decide it");
            };
            assert_eq!(
                jump,
                &format!("jz {label}f"),
                "{name}: only a return to ring 0 may skip the swap and the clear"
            );
            assert_eq!(
                test, "testb $3, 8(%rsp)",
                "{name}: the branch tests the saved CS"
            );
        }
    }
}

#[test]
fn every_return_to_user_is_followed_by_a_speculation_trap() {
    if !SideChannel::declared_profile()
        .user_return_speculation_barrier
        .is_applied()
    {
        return;
    }
    for (name, lines, at) in user_returns() {
        assert_eq!(
            lines.get(at + 1).map(String::as_str),
            Some("int3"),
            "{name}: straight-line speculation runs on past `{}`",
            lines[at]
        );
    }
}

/// Each general-purpose register spelling, with the register it names.
const GPRS: &[(&str, &str)] = &[
    ("rax", "rax"),
    ("eax", "rax"),
    ("rbx", "rbx"),
    ("ebx", "rbx"),
    ("rcx", "rcx"),
    ("ecx", "rcx"),
    ("rdx", "rdx"),
    ("edx", "rdx"),
    ("rsi", "rsi"),
    ("esi", "rsi"),
    ("rdi", "rdi"),
    ("edi", "rdi"),
    ("rbp", "rbp"),
    ("ebp", "rbp"),
    ("r8", "r8"),
    ("r8d", "r8"),
    ("r9", "r9"),
    ("r9d", "r9"),
    ("r10", "r10"),
    ("r10d", "r10"),
    ("r11", "r11"),
    ("r11d", "r11"),
    ("r12", "r12"),
    ("r12d", "r12"),
    ("r13", "r13"),
    ("r13d", "r13"),
    ("r14", "r14"),
    ("r14d", "r14"),
    ("r15", "r15"),
    ("r15d", "r15"),
];

/// The System V AMD64 integer argument registers.
const SYSV_ARGUMENTS: [&str; 6] = ["rdi", "rsi", "rdx", "rcx", "r8", "r9"];

/// The general-purpose register an AT&T operand names, if it names one.
fn gpr(operand: &str) -> Option<&'static str> {
    let name = operand.trim_end_matches(',').strip_prefix('%')?;
    GPRS.iter()
        .find(|(spelling, _)| *spelling == name)
        .map(|(_, register)| *register)
}

/// Between a stub's last register save and its dispatcher call: the
/// registers it zeroes, and the ones it loads an argument into.
fn zeroed_and_passed(body: &[String]) -> (BTreeSet<&'static str>, BTreeSet<&'static str>) {
    let call = body
        .iter()
        .position(|i| i.starts_with("call {"))
        .expect("a dispatcher call");
    let last_save = body[..call]
        .iter()
        .rposition(|i| i.starts_with("pushq "))
        .expect("register saves before the call");
    let mut zeroed = BTreeSet::new();
    let mut passed = BTreeSet::new();
    for instruction in &body[last_save + 1..call] {
        let words: Vec<&str> = instruction.split(' ').collect();
        match words.as_slice() {
            ["xorl", a, b] if gpr(a).is_some() && gpr(a) == gpr(b) => {
                zeroed.extend(gpr(a));
            }
            ["movq" | "mov" | "leaq", _, destination] => passed.extend(gpr(destination)),
            _ => {}
        }
    }
    (zeroed, passed)
}

/// Once a stub has saved the interrupted registers, every one it does not
/// pass an argument in is zeroed before Rust runs, and it passes arguments
/// only in argument registers — so no value the user chose rides into the
/// kernel in a register a speculative gadget could consume.
#[test]
fn every_entry_stub_zeroes_what_it_saved_before_rust_runs() {
    if !SideChannel::declared_profile()
        .user_entry_hardening
        .is_applied()
    {
        return;
    }
    let all: BTreeSet<&str> = GPRS.iter().map(|(_, register)| *register).collect();
    for anchor in reached_by(Reached::Syscall).chain(reached_by(Reached::Gate)) {
        let (zeroed, passed) = zeroed_and_passed(&stub(anchor, &[]));
        assert!(
            passed.iter().all(|r| SYSV_ARGUMENTS.contains(r)),
            "{anchor}: passes {passed:?}, not only argument registers"
        );
        assert!(
            zeroed.is_disjoint(&passed),
            "{anchor}: zeroes an argument it passes"
        );
        let covered: BTreeSet<&str> = zeroed.union(&passed).copied().collect();
        assert_eq!(
            covered,
            all,
            "{anchor}: leaves {:?} holding interrupted values",
            all.difference(&covered).collect::<Vec<_>>()
        );
    }
}

/// Every way into the kernel runs Rust on this CPU's own GS block: the
/// `syscall` entry swaps first, and each gate-entered stub swaps before it
/// first calls Rust on a decision — the saved `CS` where it returns, the GS
/// base where it diverges — fenced where the paths join, so no `gs:` access
/// runs under a mispredicted one.
#[test]
fn every_entry_takes_this_cpus_gs_block_before_rust_runs() {
    if !SideChannel::declared_profile()
        .user_entry_hardening
        .is_applied()
    {
        return;
    }
    for anchor in reached_by(Reached::Syscall) {
        let body = stub(anchor, &[]);
        assert_eq!(
            body.first().map(String::as_str),
            Some("swapgs"),
            "{anchor}: the entry runs under the user's GS base"
        );
    }
    for anchor in reached_by(Reached::Gate) {
        let body = stub(anchor, &[]);
        let call = body
            .iter()
            .position(|i| i.starts_with("call {"))
            .unwrap_or_else(|| panic!("{anchor}: no call into Rust"));
        let swap = body[..call]
            .iter()
            .position(|i| i == "swapgs")
            .unwrap_or_else(|| panic!("{anchor}: Rust runs under the interrupted GS base"));
        let jump = &body[swap - 1];
        let label = jump
            .strip_prefix("jz ")
            .or_else(|| jump.strip_prefix("js "))
            .and_then(|target| target.strip_suffix('f'))
            .unwrap_or_else(|| panic!("{anchor}: the swap follows no decision"));
        assert_eq!(
            body[swap + 1],
            format!("{label}:"),
            "{anchor}: the paths join"
        );
        assert_eq!(
            body[swap + 2],
            "lfence",
            "{anchor}: the decision is unfenced"
        );
        let decided_by: Vec<&str> = if jump.starts_with("jz ") {
            std::vec!["testb $3, {entry_cs}(%rsp)"]
        } else {
            std::vec!["movl ${gs_base}, %ecx", "rdmsr", "testl %edx, %edx"]
        };
        assert_eq!(
            &body[swap - 1 - decided_by.len()..swap - 1],
            &decided_by[..],
            "{anchor}: the swap is decided by neither the saved CS nor the GS base"
        );
    }
}

/// A `swapgs` stands only where the privilege changes: first in the
/// `syscall` entry, behind an entry stub's decision, or just before a return
/// to ring 3 clears the buffers. One anywhere else would leave ring 0 on the
/// user's GS base.
#[test]
fn every_gs_swap_sits_at_a_ring_boundary() {
    let mut runs: Vec<(String, Vec<String>)> = Vec::new();
    for &(name, source) in ASM_SOURCES {
        if tairix_fuzzseed::sources::is_assembly(name) {
            runs.push((String::from(name), instructions(name, source)));
            continue;
        }
        for kind in ["asm", "naked_asm", "global_asm"] {
            for block in invocations(source, kind) {
                runs.push((format!("{name}: {kind}!"), template_instructions(block)));
            }
        }
    }
    for template in template_macros() {
        runs.push((format!("{template}!"), macro_instructions(template)));
    }
    let mut swaps = 0;
    for (name, lines) in &runs {
        for (at, _) in lines.iter().enumerate().filter(|(_, i)| *i == "swapgs") {
            swaps += 1;
            let next = lines.get(at + 1).map_or("", String::as_str);
            let after = lines.get(at + 2).map_or("", String::as_str);
            let entry = next == "movq %rsp, %gs:{user_rsp}";
            let decided = at > 0
                && (lines[at - 1].starts_with("jz ") || lines[at - 1].starts_with("js "))
                && next.ends_with(':')
                && after == "lfence";
            let returning = next.starts_with("verw ");
            assert!(
                entry || decided || returning,
                "{name}: a `swapgs` before `{next}` is at no ring boundary"
            );
        }
    }
    assert!(swaps >= 6, "the scan found only {swaps} swaps");
}
