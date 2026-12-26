//! Instructions shown in the notation of Mesa's V3D disassembler.

use core::fmt::{self, Write};

use super::{
    Alu, Branch, BranchCond, Cond, CondField, Dest, Flags, Input, Instruction, Magic, MsfIgnore,
    Mux, Pack, Push, ReadB, Signals, Slot, Target, UniformTarget, Unpack, Update,
};

/// The column the multiply operation starts at.
const MUL_COLUMN: usize = 30;
/// The column the signals start at.
const SIGNAL_COLUMN: usize = 60;

/// Every signal, in the order the notation shows them.
const SIGNAL_NAMES: [(Signals, &str); 12] = [
    (Signals::THRSW, "thrsw"),
    (Signals::LDVARY, "ldvary"),
    (Signals::LDTMU, "ldtmu"),
    (Signals::LDTLB, "ldtlb"),
    (Signals::LDTLBU, "ldtlbu"),
    (Signals::LDUNIF, "ldunif"),
    (Signals::LDUNIFRF, "ldunifrf"),
    (Signals::LDUNIFA, "ldunifa"),
    (Signals::LDUNIFARF, "ldunifarf"),
    (Signals::WRTMUC, "wrtmuc"),
    (Signals::UCB, "ucb"),
    (Signals::ROT, "rot"),
];

/// A formatter that knows its column, all output being ASCII.
struct Line<'a, 'b> {
    out: &'a mut fmt::Formatter<'b>,
    column: usize,
}

impl Write for Line<'_, '_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        self.column += text.len();
        self.out.write_str(text)
    }
}

impl Line<'_, '_> {
    fn pad_to(&mut self, column: usize) -> fmt::Result {
        while self.column < column {
            self.write_char(' ')?;
        }
        Ok(())
    }
}

impl fmt::Display for Instruction {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut line = Line { out, column: 0 };
        match self {
            Self::Alu(alu) => alu.show(&mut line),
            Self::Branch(branch) => branch.show(&mut line),
        }
    }
}

impl Alu {
    fn show(&self, line: &mut Line<'_, '_>) -> fmt::Result {
        let flags = match self.cond {
            CondField::Flags(flags) => flags,
            CondField::SignalDest(_) => Flags::NONE,
        };
        write!(
            line,
            "{}{}{}{} ",
            self.add.op.name(),
            cond_name(flags.add_cond),
            push_name(flags.add_push),
            update_name(flags.add_update)
        )?;
        self.operands(line, &self.add)?;
        line.pad_to(MUL_COLUMN)?;
        write!(
            line,
            "; {}{}{}{}",
            self.mul.op.name(),
            cond_name(flags.mul_cond),
            push_name(flags.mul_push),
            update_name(flags.mul_update)
        )?;
        if self.mul.dest.is_some() || self.mul.a.is_some() {
            line.write_char(' ')?;
            self.operands(line, &self.mul)?;
        }
        self.show_signals(line)
    }

    fn operands<Op>(&self, line: &mut Line<'_, '_>, slot: &Slot<Op>) -> fmt::Result {
        let mut separator = "";
        if let Some(dest) = slot.dest {
            write!(line, "{}{}", DestName(dest), pack_name(slot.pack))?;
            separator = ", ";
        }
        for input in [slot.a, slot.b].into_iter().flatten() {
            line.write_str(separator)?;
            self.show_input(line, input)?;
            separator = ", ";
        }
        Ok(())
    }

    fn show_input(&self, line: &mut Line<'_, '_>, input: Input) -> fmt::Result {
        match (input.mux, self.raddr_b) {
            (Mux::A, _) => write!(line, "rf{}", self.raddr_a.index())?,
            (Mux::B, ReadB::Reg(reg)) => write!(line, "rf{}", reg.index())?,
            // No word holds an operand read there: a model may.
            (Mux::B, ReadB::Rotate(_)) => line.write_char('?')?,
            (Mux::B, ReadB::Imm(imm)) => {
                let value = imm.value().cast_signed();
                if (-16..=15).contains(&value) {
                    write!(line, "{value}")?;
                } else {
                    write!(line, "0x{:08x}", imm.value())?;
                }
            }
            (accumulator, _) => write!(line, "r{}", accumulator.code())?,
        }
        line.write_str(unpack_name(input.unpack))
    }

    fn show_signals(&self, line: &mut Line<'_, '_>) -> fmt::Result {
        let mut padded = false;
        for (signal, name) in SIGNAL_NAMES {
            if !self.signals.contains(signal) {
                continue;
            }
            if !padded {
                line.pad_to(SIGNAL_COLUMN)?;
                padded = true;
            }
            write!(line, "; {name}")?;
            if let (true, CondField::SignalDest(dest)) = (signal.writes(), self.cond) {
                write!(line, ".{}", DestName(dest))?;
            }
            if let (Signals::ROT, ReadB::Rotate(rotation)) = (signal, self.raddr_b) {
                match rotation.lanes() {
                    Some(lanes) => write!(line, ".{lanes}")?,
                    None => line.write_str(".r5")?,
                }
            }
        }
        Ok(())
    }
}

impl Branch {
    fn show(&self, line: &mut Line<'_, '_>) -> fmt::Result {
        let cond = match self.cond {
            BranchCond::Always => "",
            BranchCond::A0 => ".a0",
            BranchCond::Na0 => ".na0",
            BranchCond::AllA => ".alla",
            BranchCond::AnyNa => ".anyna",
            BranchCond::AnyA => ".anya",
            BranchCond::AllNa => ".allna",
        };
        let ignore = match self.ignore {
            MsfIgnore::None => "",
            MsfIgnore::Lane => "p",
            MsfIgnore::Quad => "q",
        };
        let uniform = if self.uniforms.is_some() { "u" } else { "" };
        write!(line, "b{uniform}{cond}{ignore}  ")?;
        match self.target {
            Target::Absolute(address) => write!(line, "zero_addr+0x{address:08x}")?,
            Target::Relative(offset) => write!(line, "{offset}")?,
            Target::LinkReg => line.write_str("lri")?,
            Target::Reg(reg) => write!(line, "rf{}", reg.index())?,
        }
        match self.uniforms {
            None => Ok(()),
            Some(UniformTarget::Absolute) => line.write_str(", a:unif"),
            Some(UniformTarget::Relative) => line.write_str(", r:unif"),
            Some(UniformTarget::LinkReg) => line.write_str(", lri"),
            Some(UniformTarget::Reg(reg)) => write!(line, ", rf{}", reg.index()),
        }
    }
}

/// A destination as the notation spells it.
struct DestName(Dest);

impl fmt::Display for DestName {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Dest::Reg(reg) => write!(out, "rf{}", reg.index()),
            Dest::Magic(magic) => out.write_str(magic_name(magic)),
        }
    }
}

const fn magic_name(magic: Magic) -> &'static str {
    match magic {
        Magic::R0 => "r0",
        Magic::R1 => "r1",
        Magic::R2 => "r2",
        Magic::R3 => "r3",
        Magic::R4 => "r4",
        Magic::R5 => "r5",
        Magic::Nop => "-",
        Magic::Tlb => "tlb",
        Magic::Tlbu => "tlbu",
        Magic::Unifa => "unifa",
        Magic::Tmul => "tmul",
        Magic::Tmud => "tmud",
        Magic::Tmua => "tmua",
        Magic::Tmuau => "tmuau",
        Magic::Vpm => "vpm",
        Magic::Vpmu => "vpmu",
        Magic::Sync => "sync",
        Magic::Syncu => "syncu",
        Magic::Syncb => "syncb",
        Magic::Recip => "recip",
        Magic::Rsqrt => "rsqrt",
        Magic::Exp => "exp",
        Magic::Log => "log",
        Magic::Sin => "sin",
        Magic::Rsqrt2 => "rsqrt2",
        Magic::Tmuc => "tmuc",
        Magic::Tmus => "tmus",
        Magic::Tmut => "tmut",
        Magic::Tmur => "tmur",
        Magic::Tmui => "tmui",
        Magic::Tmub => "tmub",
        Magic::Tmudref => "tmudref",
        Magic::Tmuoff => "tmuoff",
        Magic::Tmuscm => "tmuscm",
        Magic::Tmusf => "tmusf",
        Magic::Tmuslod => "tmuslod",
        Magic::Tmuhs => "tmuhs",
        Magic::Tmuhscm => "tmuhscm",
        Magic::Tmuhsf => "tmuhsf",
        Magic::Tmuhslod => "tmuhslod",
        Magic::R5rep => "r5rep",
    }
}

const fn cond_name(cond: Cond) -> &'static str {
    match cond {
        Cond::Always => "",
        Cond::IfA => ".ifa",
        Cond::IfB => ".ifb",
        Cond::IfNa => ".ifna",
        Cond::IfNb => ".ifnb",
    }
}

const fn push_name(push: Push) -> &'static str {
    match push {
        Push::None => "",
        Push::Z => ".pushz",
        Push::N => ".pushn",
        Push::C => ".pushc",
    }
}

const fn update_name(update: Update) -> &'static str {
    match update {
        Update::None => "",
        Update::AndZ => ".andz",
        Update::AndNz => ".andnz",
        Update::NorNz => ".nornz",
        Update::NorZ => ".norz",
        Update::AndN => ".andn",
        Update::AndNn => ".andnn",
        Update::NorNn => ".nornn",
        Update::NorN => ".norn",
        Update::AndC => ".andc",
        Update::AndNc => ".andnc",
        Update::NorNc => ".nornc",
        Update::NorC => ".norc",
    }
}

const fn pack_name(pack: Pack) -> &'static str {
    match pack {
        Pack::None => "",
        Pack::L => ".l",
        Pack::H => ".h",
    }
}

const fn unpack_name(unpack: Unpack) -> &'static str {
    match unpack {
        Unpack::None => "",
        Unpack::Abs => ".abs",
        Unpack::L => ".l",
        Unpack::H => ".h",
        Unpack::Ff => ".ff",
        Unpack::Ll => ".ll",
        Unpack::Hh => ".hh",
        Unpack::Swp => ".swp",
    }
}
