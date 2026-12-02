use alloc::vec;

use super::{DebugUnit, Halt, Stepping};
use crate::bus::{Abort, Bus, Fetch, Watched, Width};
use crate::cpu::tests::{processor, r, run, Ram};
use crate::cpu::{Cpu, Stop};
use crate::profile::BIT32;
use crate::psr::Mode;
use crate::reg::Reg;

const STACK: u32 = 0x9000;

/// A call from `&8004` to a routine at `&8010` that stacks R14 and returns
/// to an endless loop at `&800C`.
fn calling() -> (Cpu, Ram) {
    let mut ram = Ram::new();
    ram.program(
        &BIT32,
        0x8000,
        &[
            (0xE3A0_0001, "MOV     R0,#1"),
            (0xEB00_0001, "BL      &00008010"),
            (0xE3A0_2003, "MOV     R2,#3"),
            (0xEAFF_FFFE, "B       &0000800C"),
            (0xE92D_4000, "STMDB   R13!,{R14}"),
            (0xE3A0_1002, "MOV     R1,#2"),
            (0xE8BD_8000, "LDMIA   R13!,{PC}"),
        ],
    );
    let mut cpu = processor(&BIT32, Mode::User, 0x8000);
    cpu.set_reg(Reg::SP, STACK);
    cpu.attach_debug();
    (cpu, ram)
}

fn unit(cpu: &mut Cpu) -> &mut DebugUnit {
    cpu.debug_mut().expect("a unit")
}

#[test]
fn a_breakpoint_stops_before_its_instruction_and_a_resume_passes_it_once() {
    let (mut cpu, mut ram) = calling();
    unit(&mut cpu).set_breakpoints(vec![0x800C, 0x8014]);
    let ran = run(&mut cpu, &mut ram, 100);
    assert_eq!(ran.stop, Stop::Halted(Halt::Breakpoint));
    assert_eq!((cpu.pc(), ran.executed), (0x8014, 3));
    assert_eq!(cpu.reg(r(1)), 0, "the instruction has not begun");
    unit(&mut cpu).resume(0x8014, Stepping::Run);
    let ran = run(&mut cpu, &mut ram, 100);
    assert_eq!(ran.stop, Stop::Halted(Halt::Breakpoint));
    assert_eq!(cpu.pc(), 0x800C);
    assert_eq!(cpu.reg(r(1)), 2);
    unit(&mut cpu).resume(0x800C, Stepping::Run);
    let ran = run(&mut cpu, &mut ram, 100);
    assert_eq!(
        (ran.stop, ran.executed, cpu.pc()),
        (Stop::Halted(Halt::Breakpoint), 1, 0x800C),
        "the loop comes back to it"
    );
}

#[test]
fn a_detached_unit_stops_nothing() {
    let (mut cpu, mut ram) = calling();
    unit(&mut cpu).set_breakpoints(vec![0x8014]);
    let detached = cpu.detach_debug().expect("the unit");
    assert!(detached.breaks_at(0x8014));
    let ran = run(&mut cpu, &mut ram, 20);
    assert_eq!(ran.stop, Stop::Budget);
    assert_eq!(cpu.reg(r(2)), 3);
}

#[test]
fn breakpoints_are_held_once_each() {
    let mut unit = DebugUnit::new();
    unit.set_breakpoints(vec![0x10, 0x8, 0x10]);
    assert!(unit.breaks_at(0x8) && unit.breaks_at(0x10) && !unit.breaks_at(0xC));
    unit.set_breakpoints(vec![]);
    assert!(!unit.breaks_at(0x8));
}

#[test]
fn a_step_runs_one_instruction_into_a_call() {
    let (mut cpu, mut ram) = calling();
    unit(&mut cpu).resume(0x8000, Stepping::Step);
    let ran = run(&mut cpu, &mut ram, 100);
    assert_eq!((ran.stop, ran.executed), (Stop::Halted(Halt::Stepped), 1));
    assert_eq!(cpu.pc(), 0x8004);
    unit(&mut cpu).resume(0x8004, Stepping::Step);
    let ran = run(&mut cpu, &mut ram, 100);
    assert_eq!((ran.stop, cpu.pc()), (Stop::Halted(Halt::Stepped), 0x8010));
    assert_eq!(unit(&mut cpu).stepping(), Stepping::Run, "a stop ends it");
}

#[test]
fn a_step_over_runs_the_call_to_the_instruction_after_it() {
    let (mut cpu, mut ram) = calling();
    cpu.set_reg(Reg::PC, 0x8004);
    let bank = Mode::User.bank();
    unit(&mut cpu).resume(
        0x8004,
        Stepping::Until {
            pc: 0x8008,
            bank,
            sp: STACK,
        },
    );
    let ran = run(&mut cpu, &mut ram, 100);
    assert_eq!((ran.stop, ran.executed), (Stop::Halted(Halt::Stepped), 4));
    assert_eq!((cpu.pc(), cpu.reg(r(1))), (0x8008, 2));

    let (mut cpu, mut ram) = calling();
    cpu.set_reg(Reg::PC, 0x8004);
    unit(&mut cpu).resume(
        0x8004,
        Stepping::Until {
            pc: 0x8008,
            bank,
            sp: STACK + 4,
        },
    );
    let ran = run(&mut cpu, &mut ram, 100);
    assert_eq!(
        ran.stop,
        Stop::Budget,
        "a frame below the one asked for runs on"
    );
    let other = Mode::Supervisor.bank();
    let (mut cpu, mut ram) = calling();
    cpu.set_reg(Reg::PC, 0x8004);
    unit(&mut cpu).resume(
        0x8004,
        Stepping::Until {
            pc: 0x8008,
            bank: other,
            sp: 0,
        },
    );
    assert_eq!(
        run(&mut cpu, &mut ram, 100).stop,
        Stop::Budget,
        "and another mode"
    );
}

#[test]
fn a_step_out_stops_after_the_return_from_its_frame() {
    let (mut cpu, mut ram) = calling();
    let bank = Mode::User.bank();
    unit(&mut cpu).set_breakpoints(vec![0x8014]);
    assert_eq!(
        run(&mut cpu, &mut ram, 100).stop,
        Stop::Halted(Halt::Breakpoint)
    );
    let frame = cpu.reg(Reg::SP);
    assert_eq!(frame, STACK - 4);
    unit(&mut cpu).resume(0x8014, Stepping::Out { bank, sp: frame });
    let ran = run(&mut cpu, &mut ram, 100);
    assert_eq!((ran.stop, ran.executed), (Stop::Halted(Halt::Stepped), 2));
    assert_eq!(cpu.pc(), 0x8008);
}

#[test]
fn a_step_out_stops_after_an_apcs_frame_s_return() {
    let mut ram = Ram::new();
    ram.program(
        &BIT32,
        0x8000,
        &[
            (0xEB00_0001, "BL      &0000800C"),
            (0xE3A0_2003, "MOV     R2,#3"),
            (0xEAFF_FFFE, "B       &00008008"),
            (0xE1A0_C00D, "MOV     R12,R13"),
            (0xE92D_D800, "STMDB   R13!,{R11,R12,R14,PC}"),
            (0xE24C_B004, "SUB     R11,R12,#4"),
            (0xE3A0_1002, "MOV     R1,#2"),
            (0xE91B_A800, "LDMDB   R11,{R11,R13,PC}"),
        ],
    );
    let mut cpu = processor(&BIT32, Mode::User, 0x8000);
    cpu.set_reg(Reg::SP, STACK);
    cpu.attach_debug();
    unit(&mut cpu).set_breakpoints(vec![0x8018]);
    assert_eq!(
        run(&mut cpu, &mut ram, 100).stop,
        Stop::Halted(Halt::Breakpoint)
    );
    let frame = cpu.reg(Reg::SP);
    assert_eq!(frame, STACK - 16);
    let bank = Mode::User.bank();
    unit(&mut cpu).resume(0x8018, Stepping::Out { bank, sp: frame });
    let ran = run(&mut cpu, &mut ram, 100);
    assert_eq!((ran.stop, ran.executed), (Stop::Halted(Halt::Stepped), 2));
    assert_eq!((cpu.pc(), cpu.reg(Reg::SP)), (0x8004, STACK));
}

#[test]
fn a_request_stops_the_next_boundary() {
    let (mut cpu, mut ram) = calling();
    unit(&mut cpu).request();
    let ran = run(&mut cpu, &mut ram, 100);
    assert_eq!((ran.stop, ran.executed), (Stop::Halted(Halt::Requested), 0));
    assert_eq!(cpu.pc(), 0x8000);
}

#[test]
fn an_interrupt_due_waits_out_a_pass_and_is_taken_after_it() {
    let (mut cpu, mut ram) = calling();
    unit(&mut cpu).set_breakpoints(vec![0x8000]);
    assert_eq!(
        run(&mut cpu, &mut ram, 10).stop,
        Stop::Halted(Halt::Breakpoint)
    );
    unit(&mut cpu).resume(0x8000, Stepping::Run);
    cpu.set_irq(true);
    let ran = run(&mut cpu, &mut ram, 1);
    assert_eq!(
        (ran.executed, cpu.pc(), cpu.reg(r(0))),
        (1, 0x8004, 1),
        "the instruction gone on from runs first"
    );
    run(&mut cpu, &mut ram, 1);
    assert_eq!(cpu.mode(), Mode::Irq, "then the interrupt is taken");
}

#[test]
fn a_step_a_stop_asked_or_a_watched_access_with_an_interrupt_due_stops_in_the_program() {
    let (mut cpu, mut ram) = calling();
    cpu.set_irq(true);
    unit(&mut cpu).resume(0x8000, Stepping::Step);
    let ran = run(&mut cpu, &mut ram, 10);
    assert_eq!(
        (ran.stop, ran.executed, cpu.pc()),
        (Stop::Halted(Halt::Stepped), 1, 0x8004)
    );

    let (mut cpu, mut ram) = calling();
    cpu.set_irq(true);
    unit(&mut cpu).request();
    let ran = run(&mut cpu, &mut ram, 10);
    assert_eq!(
        (ran.stop, cpu.pc()),
        (Stop::Halted(Halt::Requested), 0x8000)
    );

    let (mut cpu, mut ram) = calling();
    let mut bus = Watching {
        ram: &mut ram,
        from: STACK - 4,
        seen: None,
    };
    assert_eq!(cpu.run(&mut bus, 3).stop, Stop::Budget, "to the store");
    cpu.set_irq(true);
    let ran = cpu.run(&mut bus, 10);
    assert!(matches!(ran.stop, Stop::Halted(Halt::Watched(_))));
    assert_eq!(cpu.pc(), 0x8014, "after the store, not in the interrupt");
}

#[test]
fn a_return_judged_with_an_interrupt_due_still_ends_a_step_out() {
    let (mut cpu, mut ram) = calling();
    unit(&mut cpu).set_breakpoints(vec![0x8014]);
    run(&mut cpu, &mut ram, 100);
    let frame = cpu.reg(Reg::SP);
    let bank = Mode::User.bank();
    unit(&mut cpu).resume(0x8014, Stepping::Out { bank, sp: frame });
    assert_eq!(run(&mut cpu, &mut ram, 2).stop, Stop::Budget, "returned");
    cpu.set_irq(true);
    let ran = run(&mut cpu, &mut ram, 10);
    assert_eq!((ran.stop, cpu.pc()), (Stop::Halted(Halt::Stepped), 0x8008));
}

#[test]
fn a_parked_step_goes_with_its_code_and_ends_there() {
    let (mut cpu, mut ram) = calling();
    unit(&mut cpu).resume(0x8000, Stepping::Step);
    assert_eq!(run(&mut cpu, &mut ram, 1).stop, Stop::Budget, "begun");
    let thread = unit(&mut cpu).park();
    assert_eq!(unit(&mut cpu).stepping(), Stepping::Run);
    cpu.set_reg(Reg::PC, 0x800C);
    assert_eq!(
        run(&mut cpu, &mut ram, 5).stop,
        Stop::Budget,
        "other code runs unstepped"
    );
    cpu.set_reg(Reg::PC, 0x8004);
    unit(&mut cpu).unpark(thread);
    let ran = run(&mut cpu, &mut ram, 10);
    assert_eq!(
        (ran.stop, ran.executed, cpu.pc()),
        (Stop::Halted(Halt::Stepped), 0, 0x8004)
    );
}

#[test]
fn a_step_gone_on_from_within_an_instruction_ends_at_the_next_boundary() {
    let (mut cpu, mut ram) = calling();
    unit(&mut cpu).go_on(Stepping::Step);
    let ran = run(&mut cpu, &mut ram, 10);
    assert_eq!(
        (ran.stop, ran.executed, cpu.pc()),
        (Stop::Halted(Halt::Stepped), 0, 0x8000)
    );
}

#[test]
fn a_release_lets_a_step_and_a_request_go_but_still_passes_its_breakpoint() {
    let (mut cpu, mut ram) = calling();
    unit(&mut cpu).set_breakpoints(vec![0x8000]);
    let unit = unit(&mut cpu);
    unit.resume(0x8000, Stepping::Step);
    unit.request();
    unit.release();
    assert_eq!(unit.stepping(), Stepping::Run);
    let ran = run(&mut cpu, &mut ram, 20);
    assert_eq!(
        ran.stop,
        Stop::Budget,
        "neither stops, nor the breakpoint passed"
    );
}

/// A bus that sees every store at or above `from`.
struct Watching<'a> {
    ram: &'a mut Ram,
    from: u32,
    seen: Option<Watched>,
}

impl Bus for Watching<'_> {
    fn fetch(&mut self, address: u32, privileged: bool) -> Result<Fetch, Abort> {
        self.ram.fetch(address, privileged)
    }

    fn read(&mut self, address: u32, width: Width, privileged: bool) -> Result<u32, Abort> {
        self.ram.read(address, width, privileged)
    }

    fn write(
        &mut self,
        address: u32,
        width: Width,
        value: u32,
        privileged: bool,
    ) -> Result<(), Abort> {
        if address >= self.from {
            self.seen.get_or_insert(Watched {
                address,
                length: width.bytes(),
                write: true,
            });
        }
        self.ram.write(address, width, value, privileged)
    }

    fn watched(&mut self) -> Option<Watched> {
        self.seen.take()
    }
}

#[test]
fn a_watched_access_stops_the_boundary_after_it() {
    let (mut cpu, mut ram) = calling();
    let mut bus = Watching {
        ram: &mut ram,
        from: STACK - 4,
        seen: None,
    };
    let ran = cpu.run(&mut bus, 100);
    let stacked = Watched {
        address: STACK - 4,
        length: 4,
        write: true,
    };
    assert_eq!(ran.stop, Stop::Halted(Halt::Watched(stacked)));
    assert_eq!((cpu.pc(), ran.executed), (0x8014, 3), "after the store");
    unit(&mut cpu).resume(0x8014, Stepping::Run);
    assert_eq!(cpu.run(&mut bus, 20).stop, Stop::Budget, "seen once");
}

#[test]
fn returns_move_r14_to_the_pc_or_load_it_from_a_frame() {
    use crate::a32::decode;
    let returning = |word: u32| decode(word, BIT32.isa).is_some_and(|i| super::returns(&i));
    assert!(returning(0xE1A0_F00E), "MOV PC,R14");
    assert!(returning(0xE12F_FF1E), "BX R14");
    assert!(returning(0xE8BD_8000), "LDMIA R13!,{{PC}}");
    assert!(returning(0xE49D_F004), "LDR PC,[R13],#4");
    assert!(returning(0xE91B_A800), "LDMDB R11,{{R11,R13,PC}}");
    assert!(!returning(0xE1A0_F001), "MOV PC,R1");
    assert!(!returning(0xE890_8000), "LDMIA R0,{{PC}}");
    assert!(!returning(0xE91B_2800), "LDMDB R11,{{R11,R13}}");
    assert!(!returning(0xE3A0_0001), "MOV R0,#1");
}
