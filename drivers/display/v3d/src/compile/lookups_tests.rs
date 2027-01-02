use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

use tairix_fuzzseed::Prng;
use tairix_gpu::testing::compute::SoftwareGpu;
use tairix_shaderir::ir::{Inst, Op2};

use super::{gathered, MAX_NAMED};
use crate::compile::tests::{compiled_from, dispatch, held_to_software, lowered, switches, wgsl};
use crate::compile::{compile_as, WAYS};
use crate::program::{Threads, LANES};

/// A stage whose every lane, the `i`th, runs `body` over words written to `to` and others
/// read of `a` and `b`.
fn stage(body: &str) -> String {
    format!(
        "@group(0) @binding(0) var<storage, read_write> to: array<u32>;
@group(0) @binding(1) var<storage, read> a: array<u32>;
@group(0) @binding(2) var<storage, read> b: array<u32>;
@compute @workgroup_size(16) fn main(@builtin(local_invocation_index) i: u32) {{ {body} }}"
    )
}

/// The switches of `body`'s stage, which leaves what the software device does.
fn waits(body: &str) -> usize {
    let source = stage(body);
    let program = compiled_from(&wgsl(&source));
    let gpu = SoftwareGpu::new(LANES).expect("a software device");
    let mut rng = Prng::new(0x10_0c5);
    let mut words = |count: usize| (0..count).map(|_| rng.next_u32()).collect::<Vec<u32>>();
    let buffers = [words(64), words(16), words(16)];
    held_to_software(&gpu, (&program, wgsl(&source)), (&buffers, &[]), [1; 3]);
    switches(&program)
}

/// Loads that want nothing of one another are waited for together, whatever is made of one
/// before the next is asked for; one whose place another brings is waited for after it.
#[test]
fn loads_that_want_nothing_of_one_another_share_a_wait() {
    let one = waits("to[i] = a[i] * 3u;");
    let apart = waits("let x = a[i] * 3u; let y = x ^ 5u; let z = b[i] + y; to[i] = z * x;");
    let chained = waits("let x = a[i] & 15u; let y = x ^ 5u; let z = b[x] + y; to[i] = z * x;");
    assert_eq!(apart, one);
    assert!(chained > apart, "{chained} {apart}");
}

/// Loads whose places and answers together would take more registers than four threads
/// have are asked for each as it is come to, or together at two threads, whichever is
/// sooner done; and past two threads' as they are come to, with nothing spilled. Each way
/// a program is tried in leaves what the software device does.
#[test]
fn loads_past_the_registers_are_asked_for_apart() {
    // `held` words each made of the one before, `count` loads whose places are made of the
    // last, and the words then wanted from the last to the first.
    let loads = |held: u32, count: u32| {
        let mut body = String::from("var w0 = b[i]; var sum = 0u;");
        for k in 1..held {
            let _ = write!(body, "let w{k} = (w{} ^ {k}u) + i;", k - 1);
        }
        let last = held - 1;
        for k in 0..count {
            let _ = write!(body, "sum += a[(w{last} * {}u) & 15u] ^ {k}u;", 3 + 2 * k);
        }
        for k in (0..held).rev() {
            let _ = write!(body, "sum = (sum ^ w{k}) + {k}u;");
        }
        body + "to[i] = sum;"
    };
    let gpu = SoftwareGpu::new(LANES).expect("a software device");
    let mut rng = Prng::new(0x10_0c5);
    for (held, count, threads) in [
        (1, 4, Threads::Four),
        (1, 30, Threads::Two),
        (26, 5, Threads::Four),
        (1, 80, Threads::Four),
        (40, 8, Threads::Two),
        (40, 30, Threads::Two),
    ] {
        let source = stage(&loads(held, count));
        let module = wgsl(&source);
        let buffers = [64, 16, 16].map(|words| (0..words).map(|_| rng.next_u32()).collect());
        let chosen = compiled_from(&module);
        assert_eq!(chosen.threads, threads, "{held} held, {count} loads");
        assert_eq!(chosen.scratch_bytes, 0, "{held} held, {count} loads");
        let setting = dispatch(&module);
        let ways = (0..WAYS).filter_map(|way| {
            let (shader, point) = lowered(&module, &setting);
            compile_as(way, shader, point, &setting).expect("a way")
        });
        for program in ways.chain([chosen]) {
            let of = (&program, wgsl(&source));
            held_to_software(&gpu, of, (&buffers, &[]), [1; 3]);
        }
    }
}

/// What a load's place is made of goes before what waits for nothing and no load wants.
#[test]
fn what_a_load_is_made_of_goes_first() {
    let source = stage("let q = i * i * 7u; let x = a[(i ^ 9u) & 15u]; to[i] = (x ^ b[i]) + q;");
    let module = wgsl(&source);
    let (shader, _) = lowered(&module, &dispatch(&module));
    let blocks = gathered(&shader).expect("gathered");
    let mut insts = blocks.iter().flatten();
    let made = |op: Op2| move |inst: &Inst| matches!(inst, Inst::Map2 { op: of, .. } if *of == op);
    assert!(insts.any(made(Op2::BitAnd)), "the place");
    assert!(insts.any(made(Op2::IMul)), "and then the product");
}

/// A run naming more words than are gone over is left as it was.
#[test]
fn a_run_of_more_words_than_are_gone_over_keeps_its_order() {
    let run = |copies: usize| {
        let body = format!(
            "let x = a[i]; let y = b[i]; {} to[i] = x + y;",
            "p = q; ".repeat(copies)
        );
        let source = format!(
            "var<private> p: array<u32, 1024>; var<private> q: array<u32, 1024>;\n{}",
            stage(&body)
        );
        let module = wgsl(&source);
        let (shader, _) = lowered(&module, &dispatch(&module));
        gathered(&shader).expect("gathered").concat().len()
    };
    assert!(run(1) > 0, "two loads in a run");
    // Each copy reads as many words as it writes.
    assert_eq!(run(MAX_NAMED / 2048), 0);
}

/// What is written keeps its place among what reads it: a buffer's word, and a lane's own
/// at places known and not.
#[test]
fn a_load_keeps_its_side_of_a_write() {
    waits("let x = to[i]; to[i] = x + 1u; let y = to[i]; to[i + 16u] = x * y + a[y & 15u];");
    waits(
        "var own: array<u32, 4>; own[1] = a[i]; let y = own[1] + b[i]; own[1] = y * 3u;
         own[y & 3u] += 7u; to[i] = own[1] + own[i & 3u] + a[own[1] & 15u];",
    );
}
