//! Random compute modules for the shader harnesses, as SPIR-V text the
//! assembler admits, and mutants of a module's words: one generator, so the
//! software device and every back end compiling for hardware are fuzzed over
//! the same modules.
//!
//! A module's interface: a storage buffer `out` at set 0 binding 0, read and
//! written, each invocation's [`OWN_WORDS`] its global x times that many on;
//! a storage buffer `in` at binding 1, read; sixteen bytes of push constants;
//! 64 words of workgroup memory; sixteen words of private memory reached at
//! any index, and four reached only at constant ones. Its accesses
//! reach past each object's end as often as not, and it stores words a
//! quarter of a gibibyte into `out`, so a device that does not hold an access
//! to what its pointer reaches is caught writing elsewhere.

use std::fmt::Write as _;
use std::string::String;
use std::vec::Vec;

use crate::Prng;

/// The words each invocation owns, one per kind of value it ends with.
pub const OWN_WORDS: u32 = 6;

/// What a module may use past integer arithmetic, memory, selections, loops,
/// calls, and barriers every invocation reaches. A module of neither floats
/// nor shared writes has one output on every device.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "four independent forms a module may use, each on or off"
)]
pub struct Profile {
    /// Subgroup operations.
    pub subgroups: bool,
    /// Barriers inside selections and loops, where a divergent one leaves
    /// SPIR-V's behaviour undefined.
    pub nested_barriers: bool,
    /// Float operations, whose last bits two devices may round apart.
    pub floats: bool,
    /// Workgroup-memory stores, whose order between invocations is each
    /// device's own.
    pub shared_writes: bool,
}

impl Profile {
    /// Everything the generator writes.
    pub const ALL: Self = Self {
        subgroups: true,
        nested_barriers: true,
        floats: true,
        shared_writes: true,
    };
}

/// The kinds of value a generated module computes with.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Kind {
    Uint,
    Int,
    Float,
    Bool,
    Vec4,
    Uvec2,
}

const KINDS: [Kind; 6] = [
    Kind::Uint,
    Kind::Int,
    Kind::Float,
    Kind::Bool,
    Kind::Vec4,
    Kind::Uvec2,
];

/// The kinds a module without floats computes.
const EXACT_KINDS: [Kind; 4] = [Kind::Uint, Kind::Int, Kind::Bool, Kind::Uvec2];

impl Kind {
    const fn ty(self) -> &'static str {
        match self {
            Self::Uint => "%uint",
            Self::Int => "%int",
            Self::Float => "%float",
            Self::Bool => "%bool",
            Self::Vec4 => "%v4float",
            Self::Uvec2 => "%v2uint",
        }
    }

    const fn index(self) -> usize {
        match self {
            Self::Uint => 0,
            Self::Int => 1,
            Self::Float => 2,
            Self::Bool => 3,
            Self::Vec4 => 4,
            Self::Uvec2 => 5,
        }
    }
}

const SUBGROUP_CAPABILITIES: &str = "OpCapability GroupNonUniform
OpCapability GroupNonUniformVote
OpCapability GroupNonUniformArithmetic
OpCapability GroupNonUniformBallot
";

const HEADER: &str = r#"OpCapability Shader
{subgroups}%glsl = OpExtInstImport "GLSL.std.450"
OpMemoryModel Logical GLSL450
OpEntryPoint GLCompute %main "main" %gid %lid %wid %out %in %push %shared %private %held
OpExecutionMode %main LocalSize {size} 1 1
OpDecorate %gid BuiltIn GlobalInvocationId
OpDecorate %lid BuiltIn LocalInvocationIndex
OpDecorate %wid BuiltIn WorkgroupId
OpDecorate %out DescriptorSet 0
OpDecorate %out Binding 0
OpDecorate %in DescriptorSet 0
OpDecorate %in Binding 1
OpDecorate %block Block
OpMemberDecorate %block 0 Offset 0
OpDecorate %words ArrayStride 4
OpDecorate %push_block Block
OpMemberDecorate %push_block 0 Offset 0
OpDecorate %push_words ArrayStride 4
%void = OpTypeVoid
%fn = OpTypeFunction %void
%bool = OpTypeBool
%uint = OpTypeInt 32 0
%int = OpTypeInt 32 1
%float = OpTypeFloat 32
%v2uint = OpTypeVector %uint 2
%v3uint = OpTypeVector %uint 3
%v4uint = OpTypeVector %uint 4
%v4float = OpTypeVector %float 4
%c0 = OpConstant %uint 0
%c1 = OpConstant %uint 1
%c3 = OpConstant %uint 3
%c4 = OpConstant %uint 4
%c16 = OpConstant %uint 16
%c64 = OpConstant %uint 64
%own = OpConstant %uint {own}
%far = OpConstant %uint 268435456
%subgroup = OpConstant %uint 3
%workgroup = OpConstant %uint 2
%shared_sem = OpConstant %uint 264
%true = OpConstantTrue %bool
%false = OpConstantFalse %bool
{constants}%words = OpTypeRuntimeArray %uint
%block = OpTypeStruct %words
%block_ptr = OpTypePointer StorageBuffer %block
%word_ptr = OpTypePointer StorageBuffer %uint
%push_words = OpTypeArray %uint %c4
%push_block = OpTypeStruct %push_words
%push_ptr = OpTypePointer PushConstant %push_block
%push_word = OpTypePointer PushConstant %uint
%shared_t = OpTypeArray %uint %c64
%shared_ptr = OpTypePointer Workgroup %shared_t
%shared_word = OpTypePointer Workgroup %uint
%private_t = OpTypeArray %uint %c16
%private_ptr = OpTypePointer Private %private_t
%private_word = OpTypePointer Private %uint
%held_t = OpTypeArray %uint %c4
%held_ptr = OpTypePointer Private %held_t
%held_zero = OpConstantNull %held_t
%v3_in = OpTypePointer Input %v3uint
%uint_in = OpTypePointer Input %uint
%gid = OpVariable %v3_in Input
%lid = OpVariable %uint_in Input
%wid = OpVariable %v3_in Input
%out = OpVariable %block_ptr StorageBuffer
%in = OpVariable %block_ptr StorageBuffer
%push = OpVariable %push_ptr PushConstant
%shared = OpVariable %shared_ptr Workgroup
%private = OpVariable %private_ptr Private
%held = OpVariable %held_ptr Private %held_zero
%helper_fn = OpTypeFunction %uint %uint %uint
%helper = OpFunction %uint None %helper_fn
%ha = OpFunctionParameter %uint
%hb = OpFunctionParameter %uint
%h_entry = OpLabel
%hc = OpIMul %uint %ha %hb
%hd = OpBitwiseXor %uint %hc %ha
%he = OpULessThan %bool %hd %hb
OpSelectionMerge %h_merge None
OpBranchConditional %he %h_early %h_merge
%h_early = OpLabel
OpReturnValue %hd
%h_merge = OpLabel
%hf = OpIAdd %uint %hd %c1
OpReturnValue %hf
OpFunctionEnd
%main = OpFunction %void None %fn
%entry = OpLabel
%g = OpLoad %v3uint %gid
%gx = OpCompositeExtract %uint %g 0
%lane = OpLoad %uint %lid
%w = OpLoad %v3uint %wid
%wx = OpCompositeExtract %uint %w 0
"#;

/// Integer and float operations by their spelling, each over operands of
/// its result's kind.
const UINT_BINARY: [&str; 11] = [
    "OpIAdd",
    "OpISub",
    "OpIMul",
    "OpUDiv",
    "OpUMod",
    "OpBitwiseAnd",
    "OpBitwiseOr",
    "OpBitwiseXor",
    "OpShiftLeftLogical",
    "OpShiftRightLogical",
    "OpShiftRightArithmetic",
];
const INT_BINARY: [&str; 6] = ["OpIAdd", "OpISub", "OpIMul", "OpSDiv", "OpSRem", "OpSMod"];
const FLOAT_BINARY: [&str; 6] = ["OpFAdd", "OpFSub", "OpFMul", "OpFDiv", "OpFRem", "OpFMod"];
const UINT_GLSL: [&str; 3] = ["FindUMsb", "FindILsb", "FindSMsb"];
const UINT_GLSL_BINARY: [&str; 2] = ["UMin", "UMax"];
const INT_GLSL: [&str; 2] = ["SAbs", "SSign"];
const INT_GLSL_BINARY: [&str; 2] = ["SMin", "SMax"];
const FLOAT_GLSL: [&str; 17] = [
    "Sin",
    "Cos",
    "Tanh",
    "Asin",
    "Exp",
    "Log",
    "Exp2",
    "Log2",
    "Sqrt",
    "InverseSqrt",
    "Floor",
    "Ceil",
    "Fract",
    "FAbs",
    "FSign",
    "Round",
    "RoundEven",
];
const FLOAT_GLSL_BINARY: [&str; 5] = ["FMin", "FMax", "Pow", "Atan2", "Step"];
const FLOAT_GLSL_TERNARY: [&str; 4] = ["FClamp", "FMix", "Fma", "SmoothStep"];
/// Comparisons, the integer ones first.
const COMPARISONS: [(&str, Kind); 8] = [
    ("OpIEqual", Kind::Uint),
    ("OpINotEqual", Kind::Int),
    ("OpULessThan", Kind::Uint),
    ("OpSGreaterThanEqual", Kind::Int),
    ("OpFOrdLessThan", Kind::Float),
    ("OpFUnordEqual", Kind::Float),
    ("OpFOrdGreaterThanEqual", Kind::Float),
    ("OpFUnordNotEqual", Kind::Float),
];
const INTEGER_COMPARISONS: usize = 4;
/// The atomics of one operand, by their spelling.
const ATOMIC_BINARY: [&str; 10] = [
    "OpAtomicExchange",
    "OpAtomicIAdd",
    "OpAtomicISub",
    "OpAtomicSMin",
    "OpAtomicUMin",
    "OpAtomicSMax",
    "OpAtomicUMax",
    "OpAtomicAnd",
    "OpAtomicOr",
    "OpAtomicXor",
];

/// A module being generated: its text, a fresh name for each value, and the
/// values in scope, by kind.
struct Generator<'r> {
    rng: &'r mut Prng,
    profile: Profile,
    text: String,
    next: u32,
    scope: [Vec<String>; 6],
    /// The label of the block instructions are being written into.
    block: String,
    budget: u32,
    /// Whether some invocations may have returned while others run on, past
    /// which a barrier would wait for invocations that never reach it.
    parted: bool,
}

impl Generator<'_> {
    fn fresh(&mut self, stem: &str) -> String {
        self.next += 1;
        format!("%{stem}{}", self.next)
    }

    fn some(&mut self, kind: Kind) -> String {
        let values = &self.scope[kind.index()];
        values[self.rng.below(values.len())].clone()
    }

    fn line(&mut self, line: &str) {
        self.text.push_str(line);
        self.text.push('\n');
    }

    /// Define a value of `kind` as `rest` computes it.
    fn define(&mut self, kind: Kind, rest: &str) -> String {
        let name = self.fresh("v");
        self.line(&format!("{name} = {rest}"));
        self.scope[kind.index()].push(name.clone());
        name
    }

    fn value(&mut self, kind: Kind) {
        let ty = kind.ty();
        let rest = match kind {
            Kind::Uint => self.uint(ty),
            Kind::Int => self.int(ty),
            Kind::Float => self.float(ty),
            Kind::Bool => self.boolean(ty),
            Kind::Vec4 => self.vec4(ty),
            Kind::Uvec2 => self.uvec2(ty),
        };
        self.define(kind, &rest);
    }

    /// An unsigned integer computed from what is in scope.
    fn uint(&mut self, ty: &str) -> String {
        match self.rng.below(9) {
            0..=2 => {
                let op = *self.rng.pick(&UINT_BINARY);
                format!(
                    "{op} {ty} {} {}",
                    self.some(Kind::Uint),
                    self.some(Kind::Uint)
                )
            }
            3 => format!(
                "OpExtInst {ty} %glsl {} {}",
                self.rng.pick(&UINT_GLSL),
                self.some(Kind::Uint)
            ),
            4 => {
                let op = *self.rng.pick(&UINT_GLSL_BINARY);
                format!(
                    "OpExtInst {ty} %glsl {op} {} {}",
                    self.some(Kind::Uint),
                    self.some(Kind::Uint)
                )
            }
            5 if self.profile.floats => {
                format!("OpConvertFToU {ty} {}", self.some(Kind::Float))
            }
            6 => {
                let from = *self.rng.pick(&[Kind::Int, Kind::Float]);
                let from = if self.profile.floats { from } else { Kind::Int };
                format!("OpBitcast {ty} {}", self.some(from))
            }
            7 => format!(
                "OpSelect {ty} {} {} {}",
                self.some(Kind::Bool),
                self.some(Kind::Uint),
                self.some(Kind::Uint)
            ),
            _ => format!(
                "OpCompositeExtract {ty} {} {}",
                self.some(Kind::Uvec2),
                self.rng.below(2)
            ),
        }
    }

    /// A signed integer computed from what is in scope.
    fn int(&mut self, ty: &str) -> String {
        match self.rng.below(6) {
            0..=2 => {
                let op = *self.rng.pick(&INT_BINARY);
                format!(
                    "{op} {ty} {} {}",
                    self.some(Kind::Int),
                    self.some(Kind::Int)
                )
            }
            3 => format!(
                "OpExtInst {ty} %glsl {} {}",
                self.rng.pick(&INT_GLSL),
                self.some(Kind::Int)
            ),
            4 => {
                let op = *self.rng.pick(&INT_GLSL_BINARY);
                format!(
                    "OpExtInst {ty} %glsl {op} {} {}",
                    self.some(Kind::Int),
                    self.some(Kind::Int)
                )
            }
            _ => match self.rng.below(2) {
                0 if self.profile.floats => {
                    format!("OpConvertFToS {ty} {}", self.some(Kind::Float))
                }
                _ => format!("OpBitcast {ty} {}", self.some(Kind::Uint)),
            },
        }
    }

    /// A float computed from what is in scope.
    fn float(&mut self, ty: &str) -> String {
        match self.rng.below(10) {
            0..=2 => {
                let op = *self.rng.pick(&FLOAT_BINARY);
                format!(
                    "{op} {ty} {} {}",
                    self.some(Kind::Float),
                    self.some(Kind::Float)
                )
            }
            3 => format!(
                "OpExtInst {ty} %glsl {} {}",
                self.rng.pick(&FLOAT_GLSL),
                self.some(Kind::Float)
            ),
            4 => {
                let op = *self.rng.pick(&FLOAT_GLSL_BINARY);
                format!(
                    "OpExtInst {ty} %glsl {op} {} {}",
                    self.some(Kind::Float),
                    self.some(Kind::Float)
                )
            }
            5 => {
                let op = *self.rng.pick(&FLOAT_GLSL_TERNARY);
                format!(
                    "OpExtInst {ty} %glsl {op} {} {} {}",
                    self.some(Kind::Float),
                    self.some(Kind::Float),
                    self.some(Kind::Float)
                )
            }
            6 => match self.rng.below(3) {
                0 => format!("OpConvertUToF {ty} {}", self.some(Kind::Uint)),
                1 => format!("OpConvertSToF {ty} {}", self.some(Kind::Int)),
                _ => format!("OpBitcast {ty} {}", self.some(Kind::Uint)),
            },
            7 => format!(
                "OpDot {ty} {} {}",
                self.some(Kind::Vec4),
                self.some(Kind::Vec4)
            ),
            8 => format!(
                "OpVectorExtractDynamic {ty} {} {}",
                self.some(Kind::Vec4),
                self.some(Kind::Uint)
            ),
            _ => format!(
                "OpExtInst {ty} %glsl Ldexp {} {}",
                self.some(Kind::Float),
                self.some(Kind::Int)
            ),
        }
    }

    /// A Boolean computed from what is in scope.
    fn boolean(&mut self, ty: &str) -> String {
        match self.rng.below(5) {
            0..=2 => {
                let held = if self.profile.floats {
                    COMPARISONS.len()
                } else {
                    INTEGER_COMPARISONS
                };
                let (op, of) = *self.rng.pick(&COMPARISONS[..held]);
                format!("{op} {ty} {} {}", self.some(of), self.some(of))
            }
            3 if self.profile.floats => format!(
                "{} {ty} {}",
                self.rng.pick(&["OpIsNan", "OpIsInf"]),
                self.some(Kind::Float)
            ),
            _ => format!(
                "{} {ty} {} {}",
                self.rng
                    .pick(&["OpLogicalAnd", "OpLogicalOr", "OpLogicalNotEqual"]),
                self.some(Kind::Bool),
                self.some(Kind::Bool)
            ),
        }
    }

    /// A vector of four floats computed from what is in scope.
    fn vec4(&mut self, ty: &str) -> String {
        match self.rng.below(5) {
            0 => format!(
                "OpCompositeConstruct {ty} {} {} {} {}",
                self.some(Kind::Float),
                self.some(Kind::Float),
                self.some(Kind::Float),
                self.some(Kind::Float)
            ),
            1 => format!(
                "OpVectorTimesScalar {ty} {} {}",
                self.some(Kind::Vec4),
                self.some(Kind::Float)
            ),
            2 => format!(
                "OpFAdd {ty} {} {}",
                self.some(Kind::Vec4),
                self.some(Kind::Vec4)
            ),
            3 => {
                let lanes: Vec<String> = (0..4)
                    .map(|_| {
                        if self.rng.below(5) == 0 {
                            String::from("4294967295")
                        } else {
                            self.rng.below(8).to_string()
                        }
                    })
                    .collect();
                format!(
                    "OpVectorShuffle {ty} {} {} {}",
                    self.some(Kind::Vec4),
                    self.some(Kind::Vec4),
                    lanes.join(" ")
                )
            }
            _ => format!(
                "OpVectorInsertDynamic {ty} {} {} {}",
                self.some(Kind::Vec4),
                self.some(Kind::Float),
                self.some(Kind::Uint)
            ),
        }
    }

    /// A pair of unsigned integers computed from what is in scope.
    fn uvec2(&mut self, ty: &str) -> String {
        match self.rng.below(2) {
            0 => format!(
                "OpCompositeConstruct {ty} {} {}",
                self.some(Kind::Uint),
                self.some(Kind::Uint)
            ),
            _ => format!(
                "OpIAdd {ty} {} {}",
                self.some(Kind::Uvec2),
                self.some(Kind::Uvec2)
            ),
        }
    }

    /// An index from the data: a value of the run, since a constant index
    /// past a fixed array is refused.
    fn index(&mut self) -> String {
        let constant = self.some(Kind::Uint);
        let index = self.fresh("index");
        self.line(&format!(
            "{index} = OpBitwiseXor %uint {constant} %dynamic_zero"
        ));
        index
    }

    /// A word of `in`, past its end as often as not, loaded.
    fn load_in(&mut self) -> String {
        let index = self.index();
        let pointer = self.fresh("p");
        self.line(&format!(
            "{pointer} = OpAccessChain %word_ptr %in %c0 {index}"
        ));
        self.define(Kind::Uint, &format!("OpLoad %uint {pointer}"))
    }

    /// A value in scope, or a word loaded just before the use it is for,
    /// which a device must have collected before computing on it.
    fn operand(&mut self) -> String {
        if self.rng.below(2) == 0 {
            self.load_in()
        } else {
            self.some(Kind::Uint)
        }
    }

    /// Reads and writes of memory at indexes from the data, past each
    /// object's end as often as not, or at a constant one.
    fn memory(&mut self) {
        let pointer = self.fresh("p");
        match self.rng.below(5) {
            0 => {
                self.load_in();
            }
            1 => {
                let index = self.index();
                self.line(&format!(
                    "{pointer} = OpAccessChain %push_word %push %c0 {index}"
                ));
                self.define(Kind::Uint, &format!("OpLoad %uint {pointer}"));
            }
            2 => {
                let index = self.index();
                self.line(&format!(
                    "{pointer} = OpAccessChain %private_word %private {index}"
                ));
                let stored = self.some(Kind::Uint);
                self.line(&format!("OpStore {pointer} {stored}"));
                self.define(Kind::Uint, &format!("OpLoad %uint {pointer}"));
            }
            3 => {
                // Only ever a constant index, so a device may keep it in
                // registers.
                let word = *self.rng.pick(&["%c0", "%c1", "%c3"]);
                self.line(&format!(
                    "{pointer} = OpAccessChain %private_word %held {word}"
                ));
                if self.rng.below(2) == 0 {
                    let stored = self.operand();
                    self.line(&format!("OpStore {pointer} {stored}"));
                }
                self.define(Kind::Uint, &format!("OpLoad %uint {pointer}"));
            }
            _ => {
                let index = self.index();
                self.line(&format!(
                    "{pointer} = OpAccessChain %shared_word %shared {index}"
                ));
                if self.rng.below(2) == 0 && self.profile.shared_writes {
                    let stored = self.some(Kind::Uint);
                    self.line(&format!("OpStore {pointer} {stored}"));
                }
                self.define(Kind::Uint, &format!("OpLoad %uint {pointer}"));
            }
        }
    }

    fn subgroup(&mut self) {
        let rest = match self.rng.below(7) {
            0 => format!(
                "OpGroupNonUniformIAdd %uint %subgroup {} {}",
                self.rng.pick(&["Reduce", "InclusiveScan", "ExclusiveScan"]),
                self.some(Kind::Uint)
            ),
            1 => format!(
                "OpGroupNonUniformUMax %uint %subgroup Reduce {}",
                self.some(Kind::Uint)
            ),
            2 => format!(
                "OpGroupNonUniformBroadcastFirst %uint %subgroup {}",
                self.some(Kind::Uint)
            ),
            3 => format!(
                "OpGroupNonUniformBroadcast %uint %subgroup {} %c3",
                self.some(Kind::Uint)
            ),
            4 => {
                let ballot = self.fresh("ballot");
                let held = self.some(Kind::Bool);
                self.line(&format!(
                    "{ballot} = OpGroupNonUniformBallot %v4uint %subgroup {held}"
                ));
                format!("OpGroupNonUniformBallotBitCount %uint %subgroup Reduce {ballot}")
            }
            5 => {
                let vote = self.fresh("vote");
                let held = self.some(Kind::Bool);
                let op = *self
                    .rng
                    .pick(&["OpGroupNonUniformAll", "OpGroupNonUniformAny"]);
                self.line(&format!("{vote} = {op} %bool %subgroup {held}"));
                format!("OpSelect %uint {vote} %c1 %c0")
            }
            _ if !self.profile.floats => format!(
                "OpGroupNonUniformIAdd %uint %subgroup Reduce {}",
                self.some(Kind::Uint)
            ),
            _ => {
                let sum = self.fresh("fsum");
                let held = self.some(Kind::Float);
                self.line(&format!(
                    "{sum} = OpGroupNonUniformFAdd %float %subgroup Reduce {held}"
                ));
                format!("OpBitcast %uint {sum}")
            }
        };
        self.define(Kind::Uint, &rest);
    }

    /// The last value of each kind in scope.
    fn latest(&self) -> [String; 6] {
        core::array::from_fn(|k| self.scope[k].last().cloned().unwrap_or_default())
    }

    fn selection(&mut self, depth: u32) {
        let condition = self.some(Kind::Bool);
        let (then, other, merge) = (self.fresh("then"), self.fresh("else"), self.fresh("merge"));
        self.line(&format!(
            "OpSelectionMerge {merge} None\nOpBranchConditional {condition} {then} {other}"
        ));
        self.arms(depth, &[then, other], &merge);
    }

    /// A switch over two bits of a value: up to three cases and the default,
    /// or a switch whose every case is its merge.
    fn switch(&mut self, depth: u32) {
        let picked = self.some(Kind::Uint);
        let selector = self.fresh("selector");
        self.line(&format!("{selector} = OpBitwiseAnd %uint {picked} %c3"));
        let merge = self.fresh("merge");
        let cases = self.rng.below(4);
        if cases == 0 {
            let from = self.block.clone();
            self.line(&format!(
                "OpSelectionMerge {merge} None\nOpSwitch {selector} {merge} 0 {merge}\n{merge} = OpLabel"
            ));
            self.block.clone_from(&merge);
            for kind in KINDS {
                let held = self.scope[kind.index()].last().cloned().unwrap_or_default();
                let name = self.fresh("phi");
                let _ = writeln!(self.text, "{name} = OpPhi {} {held} {from}", kind.ty());
                self.scope[kind.index()].push(name);
            }
            return;
        }
        let labels: Vec<String> = (0..=cases).map(|_| self.fresh("case")).collect();
        let mut text = format!(
            "OpSelectionMerge {merge} None\nOpSwitch {selector} {}",
            labels[cases]
        );
        for (literal, label) in labels[..cases].iter().enumerate() {
            let _ = write!(text, " {literal} {label}");
        }
        self.line(&text);
        self.arms(depth, &labels, &merge);
    }

    /// Each of `labels` a construct's arm, every arm then branching to
    /// `merge`, where a phi of each kind takes each arm's last value.
    fn arms(&mut self, depth: u32, labels: &[String], merge: &str) {
        let saved: [usize; 6] = core::array::from_fn(|k| self.scope[k].len());
        let mut arms = Vec::new();
        for label in labels {
            self.line(&format!("{label} = OpLabel"));
            self.block.clone_from(label);
            self.body(depth + 1);
            arms.push((self.latest(), self.block.clone()));
            self.line(&format!("OpBranch {merge}"));
            for (k, values) in self.scope.iter_mut().enumerate() {
                values.truncate(saved[k]);
            }
        }
        self.line(&format!("{merge} = OpLabel"));
        self.block = merge.into();
        for kind in KINDS {
            let k = kind.index();
            let name = self.fresh("phi");
            let mut line = format!("{name} = OpPhi {}", kind.ty());
            for (values, from) in &arms {
                let _ = write!(line, " {} {from}", values[k]);
            }
            self.line(&line);
            self.scope[k].push(name);
        }
    }

    /// Invocations a value picks returned early, a store of their own
    /// first where another value says; at the top level, a condition on the
    /// push constants returns every invocation or none.
    fn early_return(&mut self, depth: u32) {
        let condition = if depth == 0 && self.rng.below(2) == 0 {
            let word = self.rng.below(4);
            let bound = if self.rng.below(2) == 0 {
                format!("%u{}", self.rng.below(UINT_CONSTANTS))
            } else {
                format!("%push{}", self.rng.below(4))
            };
            let name = self.fresh("whole");
            self.line(&format!("{name} = OpULessThan %bool %push{word} {bound}"));
            name
        } else {
            self.parted = true;
            self.some(Kind::Bool)
        };
        let (leave, stay) = (self.fresh("leave"), self.fresh("stay"));
        self.line(&format!(
            "OpSelectionMerge {stay} None\nOpBranchConditional {condition} {leave} {stay}\n{leave} = OpLabel"
        ));
        if self.rng.below(2) == 0 {
            self.store_own();
        }
        self.line(&format!("OpReturn\n{stay} = OpLabel"));
        self.block = stay;
    }

    /// A loop of as many iterations as a value says, at most sixteen,
    /// carrying a sum of what its body computes, and breaking early where a
    /// value says to.
    fn iteration(&mut self, depth: u32) {
        let bound = self.some(Kind::Uint);
        let trips = self.define(
            Kind::Uint,
            &format!("OpExtInst %uint %glsl UMin {bound} %c16"),
        );
        let start = self.some(Kind::Uint);
        let (head, check, body, next, merge) = (
            self.fresh("head"),
            self.fresh("check"),
            self.fresh("body"),
            self.fresh("cont"),
            self.fresh("merge"),
        );
        let (i, sum, i_next, sum_next) = (
            self.fresh("count"),
            self.fresh("sum"),
            self.fresh("count"),
            self.fresh("sum"),
        );
        let before = self.block.clone();
        self.line(&format!("OpBranch {head}\n{head} = OpLabel"));
        self.line(&format!("{i} = OpPhi %uint %c0 {before} {i_next} {next}\n{sum} = OpPhi %uint {start} {before} {sum_next} {next}"));
        self.line(&format!(
            "OpLoopMerge {merge} {next} None\nOpBranch {check}\n{check} = OpLabel"
        ));
        let go = self.fresh("go");
        self.line(&format!("{go} = OpULessThan %bool {i} {trips}\nOpBranchConditional {go} {body} {merge}\n{body} = OpLabel"));
        let saved: [usize; 6] = core::array::from_fn(|k| self.scope[k].len());
        self.scope[Kind::Uint.index()].extend([i.clone(), sum.clone()]);
        self.block = body;
        self.body(depth + 1);
        // Lanes a value picks skip the rest of the turn, with the sum a value
        // carries to the continue target.
        let continued = (self.rng.below(3) == 0).then(|| {
            let (skip, kept) = (self.some(Kind::Bool), self.some(Kind::Uint));
            let (rest, from) = (self.fresh("rest"), self.block.clone());
            self.line(&format!("OpSelectionMerge {rest} None\nOpBranchConditional {skip} {next} {rest}\n{rest} = OpLabel"));
            self.block = rest;
            self.body(depth + 1);
            (kept, from)
        });
        // Lanes a value picks leave the loop, each with a value of its own.
        let broke = (self.rng.below(3) == 0).then(|| {
            let (leave, taken) = (self.some(Kind::Bool), self.some(Kind::Uint));
            let (stay, from) = (self.fresh("stay"), self.block.clone());
            self.line(&format!("OpSelectionMerge {stay} None\nOpBranchConditional {leave} {merge} {stay}\n{stay} = OpLabel"));
            self.block = stay;
            (taken, from)
        });
        let carried = self.some(Kind::Uint);
        let (end, last) = (self.fresh("sum"), self.block.clone());
        self.line(&format!(
            "{end} = OpIAdd %uint {sum} {carried}\nOpBranch {next}\n{next} = OpLabel"
        ));
        match continued {
            Some((kept, from)) => {
                self.line(&format!(
                    "{sum_next} = OpPhi %uint {kept} {from} {end} {last}"
                ));
            }
            None => self.line(&format!("{sum_next} = OpCopyObject %uint {end}")),
        }
        self.line(&format!(
            "{i_next} = OpIAdd %uint {i} %c1\nOpBranch {head}\n{merge} = OpLabel"
        ));
        for (k, values) in self.scope.iter_mut().enumerate() {
            values.truncate(saved[k]);
        }
        self.block.clone_from(&merge);
        self.scope[Kind::Uint.index()].extend([i, sum.clone()]);
        if let Some((taken, from)) = broke {
            let left = self.fresh("left");
            self.line(&format!(
                "{left} = OpPhi %uint {sum} {check} {taken} {from}"
            ));
            self.scope[Kind::Uint.index()].push(left);
        }
    }

    /// A loop of one block, tested at its bottom, of straight-line work: its
    /// values outlive it.
    fn bottom_tested(&mut self) {
        let bound = self.some(Kind::Uint);
        let trips = self.define(
            Kind::Uint,
            &format!("OpExtInst %uint %glsl UMin {bound} %c16"),
        );
        let start = self.some(Kind::Uint);
        let (turn, merge) = (self.fresh("turn"), self.fresh("merge"));
        let (i, sum, i_next, sum_next) = (
            self.fresh("count"),
            self.fresh("sum"),
            self.fresh("count"),
            self.fresh("sum"),
        );
        let before = self.block.clone();
        self.line(&format!("OpBranch {turn}\n{turn} = OpLabel"));
        self.line(&format!("{i} = OpPhi %uint %c0 {before} {i_next} {turn}\n{sum} = OpPhi %uint {start} {before} {sum_next} {turn}"));
        self.block.clone_from(&turn);
        self.scope[Kind::Uint.index()].extend([i.clone(), sum.clone()]);
        for _ in 0..=self.rng.below(4) {
            self.straight();
        }
        let carried = self.some(Kind::Uint);
        let more = self.fresh("more");
        self.line(&format!("{sum_next} = OpIAdd %uint {sum} {carried}\n{i_next} = OpIAdd %uint {i} %c1\n{more} = OpULessThan %bool {i_next} {trips}\nOpLoopMerge {merge} {turn} None\nOpBranchConditional {more} {turn} {merge}\n{merge} = OpLabel"));
        self.block = merge;
        self.scope[Kind::Uint.index()].extend([i_next, sum_next]);
    }

    /// One statement of straight-line work: a value, an access, a call, a
    /// store or a sum added to memory.
    fn straight(&mut self) {
        match self.rng.below(9) {
            0..=4 => {
                let kind = if self.profile.floats {
                    *self.rng.pick(&KINDS)
                } else {
                    *self.rng.pick(&EXACT_KINDS)
                };
                self.value(kind);
            }
            5 => self.memory(),
            6 => {
                let (a, b) = (self.some(Kind::Uint), self.some(Kind::Uint));
                self.define(Kind::Uint, &format!("OpFunctionCall %uint %helper {a} {b}"));
            }
            7 => self.atomic_own(),
            _ => self.store_own(),
        }
    }

    fn body(&mut self, depth: u32) {
        let items = if depth == 0 {
            8 + self.rng.below(24)
        } else {
            1 + self.rng.below(8)
        };
        for _ in 0..items {
            if self.budget == 0 {
                return;
            }
            self.budget -= 1;
            match self.rng.below(24) {
                0..=13 => self.straight(),
                14 if self.profile.subgroups => self.subgroup(),
                15 if depth < 3 => self.selection(depth),
                16 if depth < 2 => self.iteration(depth),
                17 if (depth == 0 || self.profile.nested_barriers) && !self.parted => {
                    self.line("OpControlBarrier %workgroup %workgroup %shared_sem");
                }
                18 if depth < 3 => self.switch(depth),
                19 if depth < 2 => self.bottom_tested(),
                20 => self.early_return(depth),
                _ => self.store_own(),
            }
        }
    }

    /// The module closed: the last value of each kind stored as a word of
    /// the invocation's own.
    fn finish(mut self) -> String {
        let finals = self.latest();
        for (word, (kind, value)) in KINDS.iter().zip(&finals).enumerate() {
            let cast = self.fresh("w");
            match kind {
                Kind::Uint => self.line(&format!("{cast} = OpCopyObject %uint {value}")),
                Kind::Int | Kind::Float => self.line(&format!("{cast} = OpBitcast %uint {value}")),
                Kind::Bool => self.line(&format!("{cast} = OpSelect %uint {value} %c1 %c0")),
                Kind::Vec4 => {
                    let part = self.fresh("w");
                    self.line(&format!("{part} = OpCompositeExtract %float {value} 1\n{cast} = OpBitcast %uint {part}"));
                }
                Kind::Uvec2 => self.line(&format!("{cast} = OpCompositeExtract %uint {value} 1")),
            }
            let (slot, at) = (self.fresh("slot"), self.fresh("at"));
            self.line(&format!(
                "{slot} = OpIAdd %uint %base %k{word}\n{at} = OpAccessChain %word_ptr %out %c0 {slot}\nOpStore {at} {cast}"
            ));
        }
        self.line("OpReturn\nOpFunctionEnd");
        self.text
    }

    /// One word of this invocation's own, or one past the output range.
    fn store_own(&mut self) {
        let at = self.own_word();
        let value = self.some(Kind::Uint);
        self.line(&format!("OpStore {at} {value}"));
    }

    /// An atomic on one word of this invocation's own, or one past the
    /// output range, which no other invocation reaches: what it held is a
    /// value of the run.
    fn atomic_own(&mut self) {
        let at = self.own_word();
        let value = self.operand();
        let rest = match self.rng.below(5) {
            0 => format!(
                "{} %uint {at} %c1 %c0",
                self.rng.pick(&["OpAtomicIIncrement", "OpAtomicIDecrement"])
            ),
            1 => format!(
                "OpAtomicCompareExchange %uint {at} %c1 %c0 %c0 {value} {}",
                self.some(Kind::Uint)
            ),
            2 => {
                self.line(&format!("OpAtomicStore {at} %c1 %c0 {value}"));
                format!("OpAtomicLoad %uint {at} %c1 %c0")
            }
            _ => format!(
                "{} %uint {at} %c1 %c0 {value}",
                self.rng.pick(&ATOMIC_BINARY)
            ),
        };
        self.define(Kind::Uint, &rest);
    }

    /// A pointer to one word of this invocation's own, or one past the
    /// output range.
    fn own_word(&mut self) -> String {
        let slot = self.fresh("slot");
        let word = self.rng.below(OWN_WORDS as usize);
        let base = if self.rng.below(4) == 0 {
            "%far"
        } else {
            "%base"
        };
        let at = self.fresh("at");
        self.line(&format!(
            "{slot} = OpIAdd %uint {base} %k{word}\n{at} = OpAccessChain %word_ptr %out %c0 {slot}"
        ));
        at
    }
}

/// The unsigned constants `%u0` on, every one the same in every invocation.
const UINT_CONSTANTS: usize = 12;

/// A random module of `profile`, its workgroups `size` invocations.
#[must_use]
pub fn generate(rng: &mut Prng, size: u32, profile: Profile) -> String {
    let mut constants = String::new();
    let mut uints = Vec::new();
    let values: [u32; UINT_CONSTANTS] = [
        0,
        2,
        7,
        31,
        32,
        33,
        255,
        0x7fff_ffff,
        0x8000_0000,
        u32::MAX,
        rng.next_u32(),
        rng.next_u32(),
    ];
    for (n, value) in values.iter().enumerate() {
        let _ = writeln!(constants, "%u{n} = OpConstant %uint {value}");
        uints.push(format!("%u{n}"));
    }
    let mut ints = Vec::new();
    for (n, value) in [0i32, 1, -1, i32::MIN, i32::MAX, -7].iter().enumerate() {
        let _ = writeln!(constants, "%i{n} = OpConstant %int {value}");
        ints.push(format!("%i{n}"));
    }
    let mut floats = Vec::new();
    for (n, value) in [
        "0.0", "-0.0", "0.5", "1.0", "-1.5", "3.25", "1e30", "-1e-30", "65504.0",
    ]
    .iter()
    .enumerate()
    {
        let _ = writeln!(constants, "%f{n} = OpConstant %float {value}");
        floats.push(format!("%f{n}"));
    }
    for word in 0..OWN_WORDS {
        let _ = writeln!(constants, "%k{word} = OpConstant %uint {word}");
    }
    let _ = writeln!(
        constants,
        "%inf_bits = OpConstant %uint {}\n%nan_bits = OpConstant %uint {}",
        f32::INFINITY.to_bits(),
        f32::NAN.to_bits() | 1 << 31
    );
    let subgroups = if profile.subgroups {
        SUBGROUP_CAPABILITIES
    } else {
        ""
    };
    let mut text = HEADER
        .replace("{subgroups}", subgroups)
        .replace("{size}", &size.to_string())
        .replace("{own}", &OWN_WORDS.to_string())
        .replace("{constants}", &constants);
    // Infinities, NaNs and subnormals reach the floats through their bits.
    text.push_str("%dynamic_zero = OpISub %uint %lane %lane\n%base = OpIMul %uint %gx %own\n%inf = OpBitcast %float %inf_bits\n%nan = OpBitcast %float %nan_bits\n%tiny = OpBitcast %float %c1\n");
    text.push_str("%v4a = OpCompositeConstruct %v4float %f3 %nan %f2 %tiny\n%u2a = OpCompositeConstruct %v2uint %lane %gx\n");
    floats.extend(["%inf".into(), "%nan".into(), "%tiny".into()]);
    uints.extend(["%gx".into(), "%lane".into(), "%base".into(), "%wx".into()]);
    for word in 0..4 {
        let _ = writeln!(
            text,
            "%push_at{word} = OpAccessChain %push_word %push %c0 %k{word}\n%push{word} = OpLoad %uint %push_at{word}"
        );
        uints.push(format!("%push{word}"));
    }
    let mut generator = Generator {
        rng,
        profile,
        text,
        next: 0,
        scope: [
            uints,
            ints,
            floats,
            vec!["%true".into(), "%false".into()],
            vec!["%v4a".into()],
            vec!["%u2a".into()],
        ],
        block: String::from("%entry"),
        budget: 160,
        parted: false,
    };
    generator.body(0);
    generator.finish()
}

/// `module`'s bytes with a few of its words past the header changed.
#[must_use]
pub fn mutant(rng: &mut Prng, module: &[u8]) -> Vec<u8> {
    let mut words: Vec<u32> = module
        .as_chunks::<4>()
        .0
        .iter()
        .map(|w| u32::from_le_bytes(*w))
        .collect();
    mutate(rng, &mut words);
    words.iter().flat_map(|w| w.to_le_bytes()).collect()
}

fn mutate(rng: &mut Prng, words: &mut [u32]) {
    for _ in 0..=rng.below(3) {
        let at = 5 + rng.below(words.len() - 5);
        match rng.below(4) {
            0 => words[at] ^= 1 << rng.below(32),
            1 => {
                let any = rng.next_u32();
                words[at] = *rng.pick(&[0, 1, 2, 3, 4, 31, 32, 64, 0x8000_0000, u32::MAX, any]);
            }
            2 => {
                let other = 5 + rng.below(words.len() - 5);
                words.swap(at, other);
            }
            _ => words[at] = words[at].wrapping_add(1),
        }
    }
}
