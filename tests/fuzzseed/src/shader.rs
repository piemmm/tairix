//! Random modules for the shader harnesses, as SPIR-V text the assembler
//! admits, and mutants of a module's words: one generator, so the software
//! device and every back end compiling for hardware are fuzzed over the same
//! modules.
//!
//! A module's interface: a storage buffer `in` at set 0 binding 1, read;
//! sixteen bytes of push constants; sixteen words of private memory reached at
//! any index, and four reached only at constant ones; and, but in a vertex
//! stage, a storage buffer `out` at binding 0, read and written, each
//! invocation's [`OWN_WORDS`] its number times that many on. A compute stage
//! has 64 words of workgroup memory beside them, and each of a draw's what
//! [`Stage`] says. A module of 16-bit scalars reaches `in`, `out` and the push
//! constants as words and, past `WORDS_BEFORE_HALVES` of them, as those, each
//! invocation's own of `out` a word of two, and half of them give and take some
//! of what [`Stage`] says so. Half of all modules' buffers end in `Row`s, each
//! invocation's own of `out` the one its number names. A module's accesses reach past each
//! object's end as often as not, and it stores words a quarter of a gibibyte
//! into `out`, so a device that does not hold an access to what its pointer
//! reaches is caught writing elsewhere.

use std::fmt::Write as _;
use std::string::String;
use std::vec::Vec;

use crate::Prng;

/// The words each invocation owns, one per kind of value it ends with.
pub const OWN_WORDS: u32 = 6;

/// The words `out` and `in` begin with in a module whose 16-bit scalars or rows
/// follow them, and the 16-bit scalars of one whose rows follow those: more than
/// its invocations own of `out`, 340 of them at most.
const WORDS_BEFORE_HALVES: [u32; 2] = [2048, 128];
const HALVES_BEFORE_ROWS: [u32; 2] = [680, 64];

/// The pixels, or the vertices and instances, along each side of the square a
/// draw's invocations are numbered over, row by row.
pub const SIDE: u32 = 16;

/// What a module's invocations run as.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Stage {
    /// Workgroups of so many along x, each numbered by its global x.
    Compute(u32),
    /// A draw's vertices, numbered by their instance's row and their own
    /// column. Each reads four unsigned integers at location 0 and four signed
    /// at location 1, of 32 bits or 16, lies on its own pixel's centre a pixel
    /// wide, and gives what it ends with as four unsigned integers at location 0
    /// and two at location 1, of 32 bits or 16, flat.
    Vertex,
    /// A draw's fragments, numbered by their pixel. Each reads an unsigned
    /// integer at location 0, flat, and a float at location 1, a single or a
    /// half, and writes four of what it ends with, of 32 bits or 16, to the
    /// unsigned target at location 0: noughts where it returns early, and
    /// nothing where it is discarded.
    Fragment,
}

/// What a module may use past integer arithmetic, memory, selections, loops,
/// calls, and barriers every invocation reaches. A module of neither floats
/// nor shared writes has one output on every device.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "six independent forms a module may use, each on or off"
)]
pub struct Profile {
    /// Subgroup operations: every other module.
    pub subgroups: bool,
    /// Barriers inside selections and loops, where a divergent one leaves
    /// SPIR-V's behaviour undefined.
    pub nested_barriers: bool,
    /// Float operations, whose last bits two devices may round apart.
    pub floats: bool,
    /// Workgroup-memory stores, whose order between invocations is each
    /// device's own.
    pub shared_writes: bool,
    /// Stores to `out` and atomics on it, which a vertex stage makes none of.
    pub stores: bool,
    /// 16-bit integers, in memory and between stages, and halves where floats
    /// are: every other module.
    pub narrow: bool,
}

impl Profile {
    /// Everything the generator writes.
    pub const ALL: Self = Self {
        subgroups: true,
        nested_barriers: true,
        floats: true,
        shared_writes: true,
        stores: true,
        narrow: true,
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
    Ushort,
    Half,
}

const KINDS: [Kind; 8] = [
    Kind::Uint,
    Kind::Int,
    Kind::Float,
    Kind::Bool,
    Kind::Vec4,
    Kind::Uvec2,
    Kind::Ushort,
    Kind::Half,
];

impl Kind {
    const fn ty(self) -> &'static str {
        match self {
            Self::Uint => "%uint",
            Self::Int => "%int",
            Self::Float => "%float",
            Self::Bool => "%bool",
            Self::Vec4 => "%v4float",
            Self::Uvec2 => "%v2uint",
            Self::Ushort => "%ushort",
            Self::Half => "%half",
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
            Self::Ushort => 6,
            Self::Half => 7,
        }
    }

    /// Whether a module of `profile` declares it.
    const fn is_of(self, profile: Profile) -> bool {
        match self {
            Self::Ushort => profile.narrow,
            Self::Half => profile.narrow && profile.floats,
            _ => true,
        }
    }

    /// The kinds a module of `profile` declares.
    fn of(profile: Profile) -> impl Iterator<Item = Self> {
        KINDS.into_iter().filter(move |kind| kind.is_of(profile))
    }

    /// Whether a module of `profile` computes it: one without floats holds
    /// those it starts with alone.
    const fn is_computed(self, profile: Profile) -> bool {
        match self {
            Self::Float | Self::Vec4 => profile.floats,
            _ => self.is_of(profile),
        }
    }
}

/// What a module of 16-bit integers declares, and what one of halves does.
const NARROW_CAPABILITIES: &str = "OpCapability Int16
OpCapability StorageBuffer16BitAccess
OpCapability StoragePushConstant16
";
const HALF_CAPABILITY: &str = "OpCapability Float16\n";
const INTERFACE_CAPABILITY: &str = "OpCapability StorageInputOutput16\n";

const SUBGROUP_CAPABILITIES: &str = "OpCapability GroupNonUniform
OpCapability GroupNonUniformVote
OpCapability GroupNonUniformArithmetic
OpCapability GroupNonUniformBallot
";

/// A module's text up to its body, each `{…}` what its stage fills.
const HEADER: &str = r#"OpCapability Shader
{capabilities}%glsl = OpExtInstImport "GLSL.std.450"
OpMemoryModel Logical GLSL450
{entry}OpDecorate %in DescriptorSet 0
OpDecorate %in Binding 1
OpDecorate %push_block Block
OpMemberDecorate %push_block 0 Offset 0
OpDecorate %push_words ArrayStride 4
{laid}%void = OpTypeVoid
%fn = OpTypeFunction %void
%bool = OpTypeBool
%uint = OpTypeInt 32 0
%int = OpTypeInt 32 1
%float = OpTypeFloat 32
%v2uint = OpTypeVector %uint 2
%v3uint = OpTypeVector %uint 3
%v4uint = OpTypeVector %uint 4
%v4int = OpTypeVector %int 4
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
{constants}{memory}%word_ptr = OpTypePointer StorageBuffer %uint
%push_ptr = OpTypePointer PushConstant %push_block
%push_word = OpTypePointer PushConstant %uint
%private_t = OpTypeArray %uint %c16
%private_ptr = OpTypePointer Private %private_t
%private_word = OpTypePointer Private %uint
%held_t = OpTypeArray %uint %c4
%held_ptr = OpTypePointer Private %held_t
%held_zero = OpConstantNull %held_t
{globals}%in = OpVariable %in_ptr StorageBuffer
%push = OpVariable %push_ptr PushConstant
%private = OpVariable %private_ptr Private
%held = OpVariable %held_ptr Private %held_zero
%helper_fn = OpTypeFunction %uint %uint %uint
%seek_fn = OpTypeFunction %uint %uint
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
%seek = OpFunction %uint None %seek_fn
%sn = OpFunctionParameter %uint
%s_entry = OpLabel
%s_few = OpBitwiseAnd %uint %sn %c3
OpBranch %s_head
%s_head = OpLabel
%s_i = OpPhi %uint %c0 %s_entry %s_next %s_cont
OpLoopMerge %s_merge %s_cont None
OpBranch %s_test
%s_test = OpLabel
%s_early = OpIEqual %bool %s_i %s_few
OpSelectionMerge %s_go None
OpBranchConditional %s_early %s_ret %s_go
%s_ret = OpLabel
OpReturnValue %sn
%s_go = OpLabel
%s_at = OpAccessChain %word_ptr %in %c0 %s_i
%s_v = OpLoad %uint %s_at
%s_big = OpUGreaterThan %bool %s_v %sn
OpBranchConditional %s_big %s_merge %s_cont
%s_cont = OpLabel
%s_next = OpIAdd %uint %s_i %c1
OpBranch %s_head
%s_merge = OpLabel
%s_r = OpIAdd %uint %s_v %s_i
OpReturnValue %s_r
OpFunctionEnd
%main = OpFunction %void None %fn
%entry = OpLabel
{start}"#;

/// How a module's push constants are laid out, and their types and what else it
/// declares beside its buffers: of words, or of words and then 16-bit integers.
struct Laid {
    laid: &'static str,
    memory: &'static str,
}

const WORDS: Laid = Laid {
    laid: "",
    memory: "%push_words = OpTypeArray %uint %c4
%push_block = OpTypeStruct %push_words
",
};

const NARROW: Laid = Laid {
    laid: "OpMemberDecorate %push_block 1 Offset 8
OpDecorate %push_shorts ArrayStride 2
",
    memory: "%ushort = OpTypeInt 16 0
%short = OpTypeInt 16 1
%v2ushort = OpTypeVector %ushort 2
%v3ushort = OpTypeVector %ushort 3
%v4ushort = OpTypeVector %ushort 4
%v4short = OpTypeVector %short 4
%s0 = OpConstant %ushort 0
%s1 = OpConstant %ushort 1
%s2 = OpConstant %ushort 9
%s3 = OpConstant %ushort 32767
%s4 = OpConstant %ushort 32768
%s5 = OpConstant %ushort 65535
%c2 = OpConstant %uint 2
%short_ptr = OpTypePointer StorageBuffer %ushort
%push_words = OpTypeArray %uint %c2
%push_shorts = OpTypeArray %ushort %c4
%push_block = OpTypeStruct %push_words %push_shorts
%push_short = OpTypePointer PushConstant %ushort
%private_short = OpTypePointer Private %ushort
%kept_t = OpTypeArray %ushort %c4
%kept_ptr = OpTypePointer Private %kept_t
%kept_zero = OpConstantNull %kept_t
%kept = OpVariable %kept_ptr Private %kept_zero
",
};

/// What a module moves several scalars of at once: a vector of them, or an array,
/// which starts wherever one of them does.
#[derive(Copy, Clone, Debug)]
struct Row {
    /// Whether its scalars are of 16 bits.
    shorts: bool,
    scalars: usize,
    array: bool,
    /// The bytes from one to the next, and those the first starts past the least
    /// it may.
    stride: usize,
    astray: usize,
}

impl Row {
    /// One of a module that has 16-bit scalars where `narrow`.
    fn draw(rng: &mut Prng, narrow: bool) -> Self {
        let array = rng.below(2) == 0;
        let mut row = Self {
            shorts: narrow && rng.below(2) == 0,
            scalars: 2 + rng.below(if array { 7 } else { 3 }),
            array,
            stride: 0,
            astray: 0,
        };
        let (scalar, alignment) = (row.scalar_bytes(), row.alignment());
        let bytes = (row.scalars * scalar).next_multiple_of(alignment);
        row.stride = bytes + alignment * rng.below(3);
        row.astray = alignment * rng.below(4);
        row
    }

    const fn scalar_bytes(self) -> usize {
        if self.shorts {
            2
        } else {
            4
        }
    }

    const fn alignment(self) -> usize {
        match self.scalars {
            _ if self.array => self.scalar_bytes(),
            2 => 2 * self.scalar_bytes(),
            _ => 4 * self.scalar_bytes(),
        }
    }

    /// The kind of its scalars.
    const fn kind(self) -> Kind {
        if self.shorts {
            Kind::Ushort
        } else {
            Kind::Uint
        }
    }

    /// Its type's name.
    fn ty(self) -> String {
        let scalar = self.kind().ty().trim_start_matches('%');
        if self.array {
            String::from("%row_t")
        } else {
            format!("%v{}{scalar}", self.scalars)
        }
    }

    /// Its decorations and those of a buffer's array of it, and their types.
    fn declared(self) -> [String; 2] {
        let ty = self.ty();
        let mut laid = format!("OpDecorate %rows_t ArrayStride {}\n", self.stride);
        let mut types = String::new();
        if self.array {
            let _ = writeln!(
                laid,
                "OpDecorate %row_t ArrayStride {}",
                self.scalar_bytes()
            );
            let _ = writeln!(
                types,
                "%row_count = OpConstant %uint {}\n%row_t = OpTypeArray {} %row_count",
                self.scalars,
                self.kind().ty()
            );
        }
        let _ = writeln!(
            types,
            "%rows_t = OpTypeRuntimeArray {ty}\n%row_ptr = OpTypePointer StorageBuffer {ty}"
        );
        [laid, types]
    }
}

/// The constants of halves a module of them starts with.
const HALVES: &str = "%half = OpTypeFloat 16
%h0 = OpConstant %half 0.0
%h1 = OpConstant %half -0.0
%h2 = OpConstant %half 1.0
%h3 = OpConstant %half -2.5
%h4 = OpConstant %half 65504.0
%h5 = OpConstant %half 0.333
";

/// What a stage's module declares and how it starts: its entry point and
/// decorations, its own globals, and its body's first lines, which number the
/// invocation `%gx`, and give `%lane` and `%wx`, its number's parts; and the
/// lines of the last two that read otherwise where what it gives and takes is
/// integers of 16 bits, and halves.
struct Declared {
    entry: &'static str,
    globals: &'static str,
    start: &'static str,
    shorts: &'static [(&'static str, &'static str)],
    halves: &'static [(&'static str, &'static str)],
}

const COMPUTE: Declared = Declared {
    entry: r#"OpEntryPoint GLCompute %main "main" %gid %lid %wid %out %in %push %shared %private %held
OpExecutionMode %main LocalSize {size} 1 1
OpDecorate %gid BuiltIn GlobalInvocationId
OpDecorate %lid BuiltIn LocalInvocationIndex
OpDecorate %wid BuiltIn WorkgroupId
OpDecorate %out DescriptorSet 0
OpDecorate %out Binding 0
"#,
    globals: "%shared_t = OpTypeArray %uint %c64
%shared_ptr = OpTypePointer Workgroup %shared_t
%shared_word = OpTypePointer Workgroup %uint
%v3_in = OpTypePointer Input %v3uint
%uint_in = OpTypePointer Input %uint
%gid = OpVariable %v3_in Input
%lid = OpVariable %uint_in Input
%wid = OpVariable %v3_in Input
%out = OpVariable %out_ptr StorageBuffer
%shared = OpVariable %shared_ptr Workgroup
",
    start: "%g = OpLoad %v3uint %gid
%gx = OpCompositeExtract %uint %g 0
%lane = OpLoad %uint %lid
%w = OpLoad %v3uint %wid
%wx = OpCompositeExtract %uint %w 0
",
    shorts: &[],
    halves: &[],
};

const VERTEX: Declared = Declared {
    entry: r#"OpEntryPoint Vertex %main "main" %vertex %instance %attr0 %attr1 %position %size %final0 %final1 %in %push %private %held
OpDecorate %vertex BuiltIn VertexIndex
OpDecorate %instance BuiltIn InstanceIndex
OpDecorate %attr0 Location 0
OpDecorate %attr1 Location 1
OpDecorate %position BuiltIn Position
OpDecorate %size BuiltIn PointSize
OpDecorate %final0 Location 0
OpDecorate %final0 Flat
OpDecorate %final1 Location 1
OpDecorate %final1 Flat
"#,
    globals: "%int_in = OpTypePointer Input %int
%v4u_in = OpTypePointer Input %v4uint
%v4i_in = OpTypePointer Input %v4int
%v4f_out = OpTypePointer Output %v4float
%float_out = OpTypePointer Output %float
%v4u_out = OpTypePointer Output %v4uint
%v2u_out = OpTypePointer Output %v2uint
%vertex = OpVariable %int_in Input
%instance = OpVariable %int_in Input
%attr0 = OpVariable %v4u_in Input
%attr1 = OpVariable %v4i_in Input
%position = OpVariable %v4f_out Output
%size = OpVariable %float_out Output
%final0 = OpVariable %v4u_out Output
%final1 = OpVariable %v2u_out Output
%pixel = OpConstant %float 0.125
%first = OpConstant %float -0.9375
%zero4 = OpConstantNull %v4uint
%zero2 = OpConstantNull %v2uint
",
    start: "%vi = OpLoad %int %vertex
%lane = OpBitcast %uint %vi
%ii = OpLoad %int %instance
%wx = OpBitcast %uint %ii
%rows = OpIMul %uint %wx %c16
%gx = OpIAdd %uint %rows %lane
%across = OpConvertUToF %float %lane
%down = OpConvertUToF %float %wx
%x0 = OpFMul %float %across %pixel
%y0 = OpFMul %float %down %pixel
%x1 = OpFAdd %float %x0 %first
%y1 = OpFAdd %float %y0 %first
%placed = OpCompositeConstruct %v4float %x1 %y1 %f0 %f3
OpStore %position %placed
OpStore %size %f3
OpStore %final0 %zero4
OpStore %final1 %zero2
%a0 = OpLoad %v4uint %attr0
%a00 = OpCompositeExtract %uint %a0 0
%a03 = OpCompositeExtract %uint %a0 3
%a1 = OpLoad %v4int %attr1
%a11 = OpCompositeExtract %int %a1 1
%a12 = OpCompositeExtract %int %a1 2
",
    shorts: &[
        ("Input %v4int\n", "Input %v4short\n"),
        ("Output %v2uint\n", "Output %v2ushort\n"),
        ("OpConstantNull %v2uint\n", "OpConstantNull %v2ushort\n"),
        (
            "%a1 = OpLoad %v4int %attr1\n",
            "%as = OpLoad %v4short %attr1\n%a1 = OpSConvert %v4int %as\n",
        ),
    ],
    halves: &[],
};

const FRAGMENT: Declared = Declared {
    entry: r#"OpEntryPoint Fragment %main "main" %coord %flat %slope %colour %out %in %push %private %held
OpExecutionMode %main OriginUpperLeft
{early}OpDecorate %coord BuiltIn FragCoord
OpDecorate %flat Location 0
OpDecorate %flat Flat
OpDecorate %slope Location 1
OpDecorate %colour Location 0
OpDecorate %out DescriptorSet 0
OpDecorate %out Binding 0
"#,
    globals: "%v4f_in = OpTypePointer Input %v4float
%uint_in = OpTypePointer Input %uint
%float_in = OpTypePointer Input %float
%v4u_out = OpTypePointer Output %v4uint
%coord = OpVariable %v4f_in Input
%flat = OpVariable %uint_in Input
%slope = OpVariable %float_in Input
%colour = OpVariable %v4u_out Output
%out = OpVariable %out_ptr StorageBuffer
%zero4 = OpConstantNull %v4uint
",
    start: "%at = OpLoad %v4float %coord
%px = OpCompositeExtract %float %at 0
%py = OpCompositeExtract %float %at 1
%lane = OpConvertFToU %uint %px
%wx = OpConvertFToU %uint %py
%rows = OpIMul %uint %wx %c16
%gx = OpIAdd %uint %rows %lane
OpStore %colour %zero4
%tint = OpLoad %uint %flat
%rise = OpLoad %float %slope
",
    shorts: &[
        ("Output %v4uint\n", "Output %v4ushort\n"),
        ("OpConstantNull %v4uint\n", "OpConstantNull %v4ushort\n"),
    ],
    halves: &[
        ("Input %float\n", "Input %half\n"),
        (
            "%rise = OpLoad %float %slope\n",
            "%risen = OpLoad %half %slope\n%rise = OpFConvert %float %risen\n",
        ),
    ],
};

impl Stage {
    const fn declared(self) -> &'static Declared {
        match self {
            Self::Compute(_) => &COMPUTE,
            Self::Vertex => &VERTEX,
            Self::Fragment => &FRAGMENT,
        }
    }
}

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
/// The operations of 16-bit integers whose result is as wide, signed or not:
/// each takes and gives the unsigned.
const SHORT_BINARY: [&str; 14] = [
    "OpIAdd",
    "OpISub",
    "OpIMul",
    "OpUDiv",
    "OpUMod",
    "OpSDiv",
    "OpSRem",
    "OpSMod",
    "OpBitwiseAnd",
    "OpBitwiseOr",
    "OpBitwiseXor",
    "OpShiftLeftLogical",
    "OpShiftRightLogical",
    "OpShiftRightArithmetic",
];
const SHORT_GLSL_BINARY: [&str; 4] = ["UMin", "UMax", "SMin", "SMax"];
const SHORT_COMPARISONS: [&str; 6] = [
    "OpIEqual",
    "OpINotEqual",
    "OpULessThan",
    "OpUGreaterThanEqual",
    "OpSLessThan",
    "OpSGreaterThanEqual",
];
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

/// A construct being written that what is within it may leave for its end, or a loop's for
/// its next turn.
enum Around {
    /// A switch: its merge, and the last value of each kind and the block of each that leaves.
    Switch { merge: String, left: Vec<Arm> },
    /// A loop: its next turn and its merge, and the value each that leaves for either carries
    /// there, and its block.
    Loop {
        next: String,
        merge: String,
        continued: Vec<(String, String)>,
        broke: Vec<(String, String)>,
        /// Whether it has been tested: none leaves it before, since what is worked out until
        /// then is read past it, and one going round again untested might do so for ever.
        tested: bool,
    },
}

/// The last value of each kind where a construct is left for its merge, and the block that is.
type Arm = ([String; KINDS.len()], String);

/// A module being generated: its text, a fresh name for each value, and the
/// values in scope, by kind.
struct Generator<'r> {
    rng: &'r mut Prng,
    stage: Stage,
    profile: Profile,
    text: String,
    next: u32,
    scope: [Vec<String>; KINDS.len()],
    /// The label of the block instructions are being written into.
    block: String,
    /// The constructs about it that it may leave, the innermost last.
    around: Vec<Around>,
    budget: u32,
    /// Whether some invocations may have returned while others run on, past
    /// which a barrier would wait for invocations that never reach it.
    parted: bool,
    /// Whether its stage gives and takes 16-bit integers, and halves.
    passes_shorts: bool,
    /// What its buffers end in, if anything past what they hold a scalar of.
    row: Option<Row>,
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
        if self.profile.narrow && self.rng.below(4) == 0 {
            if let Some(rest) = self.widened(kind) {
                self.define(kind, &rest);
                return;
            }
        }
        let rest = match kind {
            Kind::Uint => self.uint(ty),
            Kind::Int => self.int(ty),
            Kind::Float => self.float(ty),
            Kind::Bool => self.boolean(ty),
            Kind::Vec4 => self.vec4(ty),
            Kind::Uvec2 => self.uvec2(ty),
            Kind::Ushort => self.ushort(ty),
            Kind::Half => self.half(ty),
        };
        self.define(kind, &rest);
    }

    /// A value of a kind no wider than a word computed from 16-bit ones in
    /// scope, where one is.
    fn widened(&mut self, kind: Kind) -> Option<String> {
        let short = self.some(Kind::Ushort);
        let halves = Kind::Half.is_of(self.profile) && self.rng.below(2) == 0;
        Some(match kind {
            Kind::Uint if self.rng.below(3) == 0 => {
                let other = self.some(Kind::Ushort);
                let pair = self.fresh("pair");
                self.line(&format!(
                    "{pair} = OpCompositeConstruct %v2ushort {short} {other}"
                ));
                format!("OpBitcast %uint {pair}")
            }
            Kind::Uint if halves => format!("OpConvertFToU %uint {}", self.some(Kind::Half)),
            Kind::Uint => format!("OpUConvert %uint {short}"),
            Kind::Int => format!("OpSConvert %int {short}"),
            Kind::Float if halves => format!("OpFConvert %float {}", self.some(Kind::Half)),
            Kind::Float => format!("OpConvertSToF %float {short}"),
            Kind::Bool if halves => format!(
                "OpFOrdLessThan %bool {} {}",
                self.some(Kind::Half),
                self.some(Kind::Half)
            ),
            Kind::Bool => {
                let op = *self.rng.pick(&SHORT_COMPARISONS);
                format!("{op} %bool {short} {}", self.some(Kind::Ushort))
            }
            Kind::Vec4 | Kind::Uvec2 | Kind::Ushort | Kind::Half => return None,
        })
    }

    /// A 16-bit integer computed from what is in scope.
    fn ushort(&mut self, ty: &str) -> String {
        let (a, b) = (self.some(Kind::Ushort), self.some(Kind::Ushort));
        match self.rng.below(12) {
            0..=4 => format!("{} {ty} {a} {b}", self.rng.pick(&SHORT_BINARY)),
            5 => format!(
                "OpExtInst {ty} %glsl {} {a} {b}",
                self.rng.pick(&SHORT_GLSL_BINARY)
            ),
            6 if self.rng.below(2) == 0 => {
                format!("{} {ty} {a}", self.rng.pick(&["OpNot", "OpSNegate"]))
            }
            6 => format!("OpExtInst {ty} %glsl {} {a}", self.rng.pick(&INT_GLSL)),
            7 => format!("OpSelect {ty} {} {a} {b}", self.some(Kind::Bool)),
            8 if self.profile.floats => {
                let (op, from) = *self.rng.pick(&[
                    ("OpBitcast", Kind::Half),
                    ("OpConvertFToU", Kind::Half),
                    ("OpConvertFToS", Kind::Float),
                ]);
                format!("{op} {ty} {}", self.some(from))
            }
            9 => {
                let pair = self.fresh("pair");
                let word = self.some(Kind::Uint);
                self.line(&format!("{pair} = OpBitcast %v2ushort {word}"));
                format!("OpCompositeExtract {ty} {pair} {}", self.rng.below(2))
            }
            10 => format!("OpShiftLeftLogical {ty} {a} {}", self.some(Kind::Uint)),
            _ => format!("OpUConvert {ty} {}", self.some(Kind::Uint)),
        }
    }

    /// A half computed from what is in scope.
    fn half(&mut self, ty: &str) -> String {
        let (a, b) = (self.some(Kind::Half), self.some(Kind::Half));
        match self.rng.below(10) {
            0..=3 => format!("{} {ty} {a} {b}", self.rng.pick(&FLOAT_BINARY)),
            4 => format!("OpExtInst {ty} %glsl {} {a}", self.rng.pick(&FLOAT_GLSL)),
            5 => format!(
                "OpExtInst {ty} %glsl {} {a} {b}",
                self.rng.pick(&FLOAT_GLSL_BINARY)
            ),
            6 => format!(
                "OpExtInst {ty} %glsl {} {a} {b} {}",
                self.rng.pick(&FLOAT_GLSL_TERNARY),
                self.some(Kind::Half)
            ),
            7 => format!("OpBitcast {ty} {}", self.some(Kind::Ushort)),
            8 => format!("OpConvertSToF {ty} {}", self.some(Kind::Ushort)),
            _ => format!("OpFConvert {ty} {}", self.some(Kind::Float)),
        }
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

    /// Reads and writes of 16-bit integers in memory: `in`'s, `out`'s own two
    /// of an invocation, the push constants' and a lane's own.
    fn narrow_memory(&mut self) {
        let pointer = self.fresh("p");
        match self.rng.below(5) {
            0 | 1 => {
                let index = self.index();
                self.line(&format!(
                    "{pointer} = OpAccessChain %short_ptr %in %c1 {index}"
                ));
                self.define(Kind::Ushort, &format!("OpLoad %ushort {pointer}"));
            }
            2 => {
                let index = if self.rng.below(2) == 0 {
                    self.index()
                } else {
                    (*self.rng.pick(&["%c0", "%c1", "%c3"])).into()
                };
                self.line(&format!(
                    "{pointer} = OpAccessChain %push_short %push %c1 {index}"
                ));
                self.define(Kind::Ushort, &format!("OpLoad %ushort {pointer}"));
            }
            3 => {
                let index = if self.rng.below(2) == 0 {
                    self.index()
                } else {
                    (*self.rng.pick(&["%c0", "%c1", "%c3"])).into()
                };
                self.line(&format!(
                    "{pointer} = OpAccessChain %private_short %kept {index}"
                ));
                let stored = self.some(Kind::Ushort);
                self.line(&format!("OpStore {pointer} {stored}"));
                self.define(Kind::Ushort, &format!("OpLoad %ushort {pointer}"));
            }
            _ if self.profile.stores => {
                let (twice, slot) = (self.fresh("twice"), self.fresh("slot"));
                let which = *self.rng.pick(&["%c0", "%c1", "%far"]);
                self.line(&format!(
                    "{twice} = OpIMul %uint %gx %c2\n{slot} = OpIAdd %uint {twice} {which}\n{pointer} = OpAccessChain %short_ptr %out %c1 {slot}"
                ));
                let stored = self.some(Kind::Ushort);
                self.line(&format!("OpStore {pointer} {stored}"));
                self.define(Kind::Ushort, &format!("OpLoad %ushort {pointer}"));
            }
            _ => {}
        }
    }

    /// A row of `in` or the invocation's own of `out` loaded whole, some of its
    /// scalars taken, and a row, that one or another, stored whole.
    fn row_memory(&mut self, row: Row) {
        let member = if self.profile.narrow { "%c2" } else { "%c1" };
        let (ty, kind) = (row.ty(), row.kind());
        let pointer = self.fresh("p");
        if self.profile.stores && self.rng.below(3) == 0 {
            let slot = self.own_row();
            self.line(&format!(
                "{pointer} = OpAccessChain %row_ptr %out {member} {slot}"
            ));
        } else {
            let index = self.index();
            self.line(&format!(
                "{pointer} = OpAccessChain %row_ptr %in {member} {index}"
            ));
        }
        let loaded = self.fresh("row");
        self.line(&format!("{loaded} = OpLoad {ty} {pointer}"));
        for _ in 0..=self.rng.below(row.scalars) {
            let at = self.rng.below(row.scalars);
            self.define(
                kind,
                &format!("OpCompositeExtract {} {loaded} {at}", kind.ty()),
            );
        }
        if !self.profile.stores || self.rng.below(3) == 0 {
            return;
        }
        let stored = if self.rng.below(3) == 0 {
            loaded
        } else {
            let scalars: Vec<String> = (0..row.scalars).map(|_| self.some(kind)).collect();
            let made = self.fresh("row");
            self.line(&format!(
                "{made} = OpCompositeConstruct {ty} {}",
                scalars.join(" ")
            ));
            made
        };
        let (slot, pointer) = (self.own_row(), self.fresh("p"));
        self.line(&format!(
            "{pointer} = OpAccessChain %row_ptr %out {member} {slot}\nOpStore {pointer} {stored}"
        ));
    }

    /// The number of this invocation's own row of `out`, or one past the output
    /// range.
    fn own_row(&mut self) -> String {
        let slot = self.fresh("slot");
        let from = *self.rng.pick(&["%c0", "%c0", "%c0", "%far"]);
        self.line(&format!("{slot} = OpIAdd %uint %gx {from}"));
        slot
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
        if let Some(row) = self.row.filter(|_| self.rng.below(2) == 0) {
            return self.row_memory(row);
        }
        if self.profile.narrow && self.rng.below(2) == 0 {
            return self.narrow_memory();
        }
        let pointer = self.fresh("p");
        // Only a compute stage has workgroup memory.
        let held = if matches!(self.stage, Stage::Compute(_)) {
            5
        } else {
            4
        };
        match self.rng.below(held) {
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

    /// What a subgroup's running lanes compute together: which of them is the
    /// first, what they vote or cast, a lane's value given the rest, or a fold
    /// of them.
    fn subgroup(&mut self) {
        match self.rng.below(8) {
            0 => {
                let elected = "OpGroupNonUniformElect %bool %subgroup";
                self.define(Kind::Bool, elected);
            }
            1 => {
                let vote = *self.rng.pick(&["All", "Any"]);
                let held = self.some(Kind::Bool);
                let voted = format!("OpGroupNonUniform{vote} %bool %subgroup {held}");
                self.define(Kind::Bool, &voted);
            }
            2 => {
                let of = self.shown();
                let value = self.some(of);
                let alike = format!("OpGroupNonUniformAllEqual %bool %subgroup {value}");
                self.define(Kind::Bool, &alike);
            }
            3 => {
                let of = self.shown();
                let (ty, value) = (of.ty(), self.some(of));
                let first = format!("OpGroupNonUniformBroadcastFirst {ty} %subgroup {value}");
                // Lanes that may not run, and one past the narrower subgroups.
                let named = *self.rng.pick(&["%c0", "%c1", "%c3", "%c4", "%c16"]);
                let given = if self.rng.below(2) == 0 {
                    first
                } else {
                    format!("OpGroupNonUniformBroadcast {ty} %subgroup {value} {named}")
                };
                self.define(of, &given);
            }
            4 => self.ballot(),
            _ => self.fold(),
        }
    }

    /// A kind a subgroup's lanes may be shown: any of 32 bits.
    fn shown(&mut self) -> Kind {
        let held = [Kind::Uint, Kind::Int, Kind::Bool, Kind::Uvec2];
        let floats = [Kind::Float, Kind::Vec4];
        if self.profile.floats && self.rng.below(3) == 0 {
            *self.rng.pick(&floats)
        } else {
            *self.rng.pick(&held)
        }
    }

    /// A ballot, of its lanes' votes or of four words of each lane's own, and
    /// what one reading makes of it.
    fn ballot(&mut self) {
        let ballot = self.fresh("ballot");
        let cast = if self.rng.below(4) == 0 {
            let words: [String; 4] = core::array::from_fn(|_| self.some(Kind::Uint));
            format!("OpCompositeConstruct %v4uint {}", words.join(" "))
        } else {
            let held = self.some(Kind::Bool);
            format!("OpGroupNonUniformBallot %v4uint %subgroup {held}")
        };
        self.line(&format!("{ballot} = {cast}"));
        let (kind, read) = match self.rng.below(5) {
            0 => (
                Kind::Bool,
                format!("InverseBallot %bool %subgroup {ballot}"),
            ),
            1 => {
                let at = self.index();
                let bit = format!("BallotBitExtract %bool %subgroup {ballot} {at}");
                (Kind::Bool, bit)
            }
            2 => {
                let scan = self.scan();
                let count = format!("BallotBitCount %uint %subgroup {scan} {ballot}");
                (Kind::Uint, count)
            }
            find => {
                let end = if find == 3 { "LSB" } else { "MSB" };
                let found = format!("BallotFind{end} %uint %subgroup {ballot}");
                (Kind::Uint, found)
            }
        };
        self.define(kind, &format!("OpGroupNonUniform{read}"));
    }

    fn scan(&mut self) -> &'static str {
        self.rng.pick(&["Reduce", "InclusiveScan", "ExclusiveScan"])
    }

    fn fold(&mut self) {
        let words: &[&str] = &[
            "IAdd",
            "IMul",
            "UMin",
            "UMax",
            "BitwiseAnd",
            "BitwiseOr",
            "BitwiseXor",
        ];
        let logical: &[&str] = &["LogicalAnd", "LogicalOr", "LogicalXor"];
        let floats: &[&str] = &["FAdd", "FMul", "FMin", "FMax"];
        let folded = [
            (Kind::Uint, words),
            (Kind::Uint, words),
            (Kind::Uvec2, words),
            (Kind::Int, &["SMin", "SMax", "IAdd"]),
            (Kind::Bool, logical),
            (Kind::Float, floats),
            (Kind::Vec4, floats),
        ];
        let real = if self.profile.floats { 0 } else { 2 };
        let (kind, folds) = folded[self.rng.below(folded.len() - real)];
        let fold = *self.rng.pick(folds);
        let (scan, value) = (self.scan(), self.some(kind));
        let ty = kind.ty();
        let folded = format!("OpGroupNonUniform{fold} {ty} %subgroup {scan} {value}");
        self.define(kind, &folded);
    }

    /// The last value of each kind in scope.
    fn latest(&self) -> [String; KINDS.len()] {
        core::array::from_fn(|k| self.scope[k].last().cloned().unwrap_or_default())
    }

    fn selection(&mut self, depth: u32) {
        let condition = self.some(Kind::Bool);
        let (then, other, merge) = (self.fresh("then"), self.fresh("else"), self.fresh("merge"));
        self.line(&format!(
            "OpSelectionMerge {merge} None\nOpBranchConditional {condition} {then} {other}"
        ));
        let arms = self.arms(depth, &[then, other], &merge);
        self.merged(&merge, &arms);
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
            for kind in Kind::of(self.profile) {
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
        self.around.push(Around::Switch {
            merge: merge.clone(),
            left: Vec::new(),
        });
        let mut arms = self.arms(depth, &labels, &merge);
        if let Some(Around::Switch { left, .. }) = self.around.pop() {
            arms.extend(left);
        }
        self.merged(&merge, &arms);
    }

    /// Each of `labels` a construct's arm, every arm then branching to
    /// `merge` with what is answered of it.
    fn arms(&mut self, depth: u32, labels: &[String], merge: &str) -> Vec<Arm> {
        let saved = self.scope.each_ref().map(Vec::len);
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
        arms
    }

    /// `merge`, where a phi of each kind takes the last value of each of `arms`.
    fn merged(&mut self, merge: &str, arms: &[Arm]) {
        self.line(&format!("{merge} = OpLabel"));
        self.block = merge.into();
        for kind in Kind::of(self.profile) {
            let k = kind.index();
            let name = self.fresh("phi");
            let mut line = format!("{name} = OpPhi {}", kind.ty());
            for (values, from) in arms {
                let _ = write!(line, " {} {from}", values[k]);
            }
            self.line(&line);
            self.scope[k].push(name);
        }
    }

    /// Invocations a value picks, or every one or none, leaving a construct about them from
    /// within others: the innermost switch or loop for its end, or the innermost loop for its
    /// next turn.
    fn leave(&mut self) {
        let Some(innermost) = self.around.len().checked_sub(1) else {
            return;
        };
        let looped = |around: &Around| matches!(around, Around::Loop { .. });
        let turned = self.around.iter().rposition(looped);
        let (at, on) = match turned.filter(|_| self.rng.below(2) == 0) {
            Some(at) => (at, true),
            None => (innermost, false),
        };
        if matches!(self.around[at], Around::Loop { tested: false, .. }) {
            return;
        }
        let condition = if self.rng.below(3) == 0 {
            let (word, bound) = (self.rng.below(4), self.rng.below(4));
            let name = self.fresh("whole");
            self.line(&format!(
                "{name} = OpULessThan %bool %push{word} %push{bound}"
            ));
            name
        } else {
            self.some(Kind::Bool)
        };
        let (stay, from) = (self.fresh("stay"), self.block.clone());
        let (carried, values) = (self.some(Kind::Uint), self.latest());
        let label = match &mut self.around[at] {
            Around::Switch { merge, left } => {
                left.push((values, from));
                merge.clone()
            }
            Around::Loop {
                next, continued, ..
            } if on => {
                continued.push((carried, from));
                next.clone()
            }
            Around::Loop { merge, broke, .. } => {
                broke.push((carried, from));
                merge.clone()
            }
        };
        self.line(&format!("OpSelectionMerge {stay} None\nOpBranchConditional {condition} {label} {stay}\n{stay} = OpLabel"));
        self.block = stay;
    }

    /// What a whole number of the data changes by across its quad of pixels,
    /// which every device computes alike, where every one of the quad runs.
    fn quad(&mut self) {
        let value = self.some(Kind::Uint);
        let (low, real, rate) = (self.fresh("low"), self.fresh("real"), self.fresh("rate"));
        let op = *self.rng.pick(&["OpDPdx", "OpDPdy", "OpFwidth"]);
        // `%u6` leaves few enough bits that a single holds each difference.
        self.line(&format!(
            "{low} = OpBitwiseAnd %uint {value} %u6\n{real} = OpConvertUToF %float {low}\n{rate} = {op} %float {real}"
        ));
        self.define(Kind::Int, &format!("OpConvertFToS %int {rate}"));
    }

    /// Invocations a value picks returned early, or fragments discarded, a
    /// store of their own first where another value says; at the top level, a
    /// condition on the push constants picks every invocation or none.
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
        let ending = if self.stage == Stage::Fragment && self.rng.below(2) == 0 {
            "OpKill"
        } else {
            "OpReturn"
        };
        self.line(&format!("{ending}\n{stay} = OpLabel"));
        self.block = stay;
    }

    /// A loop of as many iterations as a value says, at most sixteen,
    /// carrying a sum of what its body computes, and breaking early where a
    /// value says to; tested at its top or past some of its work, whose values
    /// outlive it.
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
        self.scope[Kind::Uint.index()].extend([i.clone(), sum.clone()]);
        self.block = check;
        self.around.push(Around::Loop {
            next: next.clone(),
            merge: merge.clone(),
            continued: Vec::new(),
            broke: Vec::new(),
            tested: false,
        });
        if self.rng.below(2) == 0 {
            for _ in 0..=self.rng.below(4) {
                if depth < 2 && self.rng.below(4) == 0 {
                    self.selection(depth + 1);
                } else {
                    self.straight();
                }
            }
        }
        let (go, check) = (self.fresh("go"), self.block.clone());
        self.line(&format!("{go} = OpULessThan %bool {i} {trips}\nOpBranchConditional {go} {body} {merge}\n{body} = OpLabel"));
        let saved = self.scope.each_ref().map(Vec::len);
        self.block = body;
        if let Some(Around::Loop { tested, .. }) = self.around.last_mut() {
            *tested = true;
        }
        self.body(depth + 1);
        // Lanes leaving the rest of the turn, or the loop, from no other construct.
        if self.rng.below(2) == 0 {
            self.leave();
            self.body(depth + 1);
        }
        let (continued, broke) = match self.around.pop() {
            Some(Around::Loop {
                continued, broke, ..
            }) => (continued, broke),
            _ => (Vec::new(), Vec::new()),
        };
        let carried = self.some(Kind::Uint);
        let (end, last) = (self.fresh("sum"), self.block.clone());
        self.line(&format!(
            "{end} = OpIAdd %uint {sum} {carried}\nOpBranch {next}\n{next} = OpLabel"
        ));
        if continued.is_empty() {
            self.line(&format!("{sum_next} = OpCopyObject %uint {end}"));
        } else {
            let mut line = format!("{sum_next} = OpPhi %uint {end} {last}");
            for (kept, from) in &continued {
                let _ = write!(line, " {kept} {from}");
            }
            self.line(&line);
        }
        self.line(&format!(
            "{i_next} = OpIAdd %uint {i} %c1\nOpBranch {head}\n{merge} = OpLabel"
        ));
        for (k, values) in self.scope.iter_mut().enumerate() {
            values.truncate(saved[k]);
        }
        self.block.clone_from(&merge);
        if !broke.is_empty() {
            let left = self.fresh("left");
            let mut line = format!("{left} = OpPhi %uint {sum} {check}");
            for (taken, from) in &broke {
                let _ = write!(line, " {taken} {from}");
            }
            self.line(&line);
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
                let computed = KINDS.map(|kind| (kind, kind.is_computed(self.profile)));
                let count = computed.iter().filter(|(_, computed)| *computed).count();
                let chosen = self.rng.below(count);
                let mut computed = computed.into_iter().filter(|(_, computed)| *computed);
                if let Some((kind, _)) = computed.nth(chosen) {
                    self.value(kind);
                }
            }
            5 => self.memory(),
            6 => {
                let (a, b) = (self.some(Kind::Uint), self.some(Kind::Uint));
                let call = if self.rng.below(3) == 0 {
                    format!("%seek {a}")
                } else {
                    format!("%helper {a} {b}")
                };
                self.define(Kind::Uint, &format!("OpFunctionCall %uint {call}"));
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
                14 | 21 | 22 if self.profile.subgroups => self.subgroup(),
                15 if depth < 3 => self.selection(depth),
                16 if depth < 2 => self.iteration(depth),
                17 => self.together(depth),
                18 if depth < 3 => self.switch(depth),
                19 if depth < 2 => self.bottom_tested(),
                20 => self.early_return(depth),
                23 => self.leave(),
                _ => self.store_own(),
            }
        }
    }

    /// What only invocations running together do: a workgroup's wait at a
    /// barrier, and a quad's pixels are subtracted.
    fn together(&mut self, depth: u32) {
        if self.parted {
            return;
        }
        match self.stage {
            Stage::Compute(_) if depth == 0 || self.profile.nested_barriers => {
                self.line("OpControlBarrier %workgroup %workgroup %shared_sem");
            }
            Stage::Fragment if depth == 0 => self.quad(),
            _ => {}
        }
    }

    /// The module closed: the last value of each kind a word of the
    /// invocation's own, stored or given as its stage gives it.
    fn finish(mut self) -> String {
        // Half of a draw's stages end on what they give alone, one value of it worked out
        // last, a rate across its quad or a float, whichever word that is.
        let given = !matches!(self.stage, Stage::Compute(_)) && self.rng.below(2) == 0;
        if given {
            match self.stage {
                Stage::Fragment if !self.parted && self.rng.below(2) == 0 => self.quad(),
                _ if self.profile.floats => self.value(Kind::Float),
                _ => {}
            }
        }
        let finals = self.latest();
        let mut words = Vec::new();
        // A 16-bit value ends in the word of the kind it is a narrower of.
        let narrower = |kind: Kind| {
            let kind = match kind {
                Kind::Uint => Kind::Ushort,
                Kind::Float => Kind::Half,
                _ => return None,
            };
            kind.is_of(self.profile)
                .then(|| (kind, finals[kind.index()].clone()))
        };
        let narrow = KINDS.map(narrower);
        for ((kind, value), narrow) in KINDS.iter().zip(&finals).zip(narrow) {
            let cast = self.fresh("w");
            match kind {
                Kind::Ushort | Kind::Half => continue,
                Kind::Uint => self.line(&format!("{cast} = OpCopyObject %uint {value}")),
                Kind::Int | Kind::Float => self.line(&format!("{cast} = OpBitcast %uint {value}")),
                Kind::Bool => self.line(&format!("{cast} = OpSelect %uint {value} %c1 %c0")),
                Kind::Vec4 => {
                    let part = self.fresh("w");
                    self.line(&format!("{part} = OpCompositeExtract %float {value} 1\n{cast} = OpBitcast %uint {part}"));
                }
                Kind::Uvec2 => self.line(&format!("{cast} = OpCompositeExtract %uint {value} 1")),
            }
            let Some((kind, value)) = narrow else {
                words.push(cast);
                continue;
            };
            let (bits, wide, both) = (self.fresh("w"), self.fresh("w"), self.fresh("w"));
            let op = if kind == Kind::Half {
                "OpBitcast"
            } else {
                "OpCopyObject"
            };
            self.line(&format!(
                "{bits} = {op} %ushort {value}\n{wide} = OpUConvert %uint {bits}\n{both} = OpBitwiseXor %uint {cast} {wide}"
            ));
            words.push(both);
        }
        if given {
            let by = self.rng.below(words.len());
            words.rotate_left(by);
        }
        let (four, two) = (words[..4].join(" "), words[4..].join(" "));
        match self.stage {
            Stage::Compute(_) => {}
            Stage::Vertex => {
                let last = if self.passes_shorts {
                    "%short1 = OpUConvert %v2ushort %all1\nOpStore %final1 %short1"
                } else {
                    "OpStore %final1 %all1"
                };
                self.line(&format!(
                    "%all0 = OpCompositeConstruct %v4uint {four}\nOpStore %final0 %all0\n%all1 = OpCompositeConstruct %v2uint {two}\n{last}"
                ));
            }
            Stage::Fragment => {
                let last = if self.passes_shorts {
                    "%shorts4 = OpUConvert %v4ushort %all\nOpStore %colour %shorts4"
                } else {
                    "OpStore %colour %all"
                };
                self.line(&format!(
                    "%all = OpCompositeConstruct %v4uint {four}\n{last}"
                ));
            }
        }
        if self.profile.stores && !given {
            for (word, cast) in words.iter().enumerate() {
                let (slot, at) = (self.fresh("slot"), self.fresh("at"));
                self.line(&format!(
                    "{slot} = OpIAdd %uint %base %k{word}\n{at} = OpAccessChain %word_ptr %out %c0 {slot}\nOpStore {at} {cast}"
                ));
            }
        }
        self.line("OpReturn\nOpFunctionEnd");
        self.text
    }

    /// One word of this invocation's own, or one past the output range.
    fn store_own(&mut self) {
        if !self.profile.stores {
            return;
        }
        let at = self.own_word();
        let value = self.some(Kind::Uint);
        self.line(&format!("OpStore {at} {value}"));
    }

    /// An atomic on one word of this invocation's own, or one past the
    /// output range, which no other invocation reaches: what it held is a
    /// value of the run.
    fn atomic_own(&mut self) {
        if !self.profile.stores {
            return;
        }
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

/// The constants of a module, and those of each scalar kind in scope from its
/// start: unsigned, signed and float.
struct Constants {
    text: String,
    uints: Vec<String>,
    ints: Vec<String>,
    floats: Vec<String>,
}

impl Constants {
    fn draw(rng: &mut Prng) -> Self {
        let mut text = String::new();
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
            let _ = writeln!(text, "%u{n} = OpConstant %uint {value}");
            uints.push(format!("%u{n}"));
        }
        let mut ints = Vec::new();
        for (n, value) in [0i32, 1, -1, i32::MIN, i32::MAX, -7].iter().enumerate() {
            let _ = writeln!(text, "%i{n} = OpConstant %int {value}");
            ints.push(format!("%i{n}"));
        }
        let mut floats = Vec::new();
        for (n, value) in [
            "0.0", "-0.0", "0.5", "1.0", "-1.5", "3.25", "1e30", "-1e-30", "65504.0",
        ]
        .iter()
        .enumerate()
        {
            let _ = writeln!(text, "%f{n} = OpConstant %float {value}");
            floats.push(format!("%f{n}"));
        }
        for word in 0..OWN_WORDS {
            let _ = writeln!(text, "%k{word} = OpConstant %uint {word}");
        }
        let _ = writeln!(
            text,
            "%inf_bits = OpConstant %uint {}\n%nan_bits = OpConstant %uint {}",
            f32::INFINITY.to_bits(),
            f32::NAN.to_bits() | 1 << 31
        );
        Self {
            text,
            uints,
            ints,
            floats,
        }
    }
}

/// What is drawn of a module before its body: what it runs as, what it may use,
/// whether what its stage gives and takes is of 16 bits, and what its buffers end
/// in rows of.
struct Module {
    stage: Stage,
    profile: Profile,
    passes_shorts: bool,
    row: Option<Row>,
}

impl Module {
    fn draw(rng: &mut Prng, stage: Stage, profile: Profile) -> Self {
        let narrow = profile.narrow && rng.below(2) == 0;
        let subgroups = profile.subgroups && rng.below(2) == 0;
        Self {
            stage,
            profile: Profile {
                subgroups,
                stores: profile.stores && stage != Stage::Vertex,
                narrow,
                ..profile
            },
            passes_shorts: narrow && !matches!(stage, Stage::Compute(_)) && rng.below(2) == 0,
            row: (rng.below(2) == 0).then(|| Row::draw(rng, narrow)),
        }
    }

    /// How its buffers are laid out, and their types: of words, then its 16-bit
    /// scalars, then its rows, each it has, the last to the buffer's end.
    fn buffers(&self) -> [String; 2] {
        let [mut laid, mut types] = self.row.map(Row::declared).unwrap_or_default();
        let counts = WORDS_BEFORE_HALVES.into_iter().zip(HALVES_BEFORE_ROWS);
        for (buffer, (words, halves)) in ["out", "in"].into_iter().zip(counts) {
            let mut members = Vec::new();
            let mut at = 0;
            let scalars = [
                ("words", "%uint", 4, words, true),
                ("shorts", "%ushort", 2, halves, self.profile.narrow),
            ];
            for (name, scalar, bytes, count, held) in scalars {
                if !held {
                    continue;
                }
                let array = format!("%{buffer}_{name}");
                let _ = writeln!(laid, "OpDecorate {array} ArrayStride {bytes}");
                let last = self.row.is_none() && (name == "shorts" || !self.profile.narrow);
                let _ = if last {
                    writeln!(types, "{array} = OpTypeRuntimeArray {scalar}")
                } else {
                    writeln!(
                        types,
                        "{array}_count = OpConstant %uint {count}\n{array} = OpTypeArray {scalar} {array}_count"
                    )
                };
                members.push((array, at));
                at += count as usize * bytes;
            }
            if let Some(row) = self.row {
                let first = at.next_multiple_of(row.alignment()) + row.astray;
                members.push((String::from("%rows_t"), first));
            }
            let _ = write!(types, "%{buffer}_block = OpTypeStruct");
            for (k, (member, at)) in members.iter().enumerate() {
                let _ = writeln!(laid, "OpMemberDecorate %{buffer}_block {k} Offset {at}");
                let _ = write!(types, " {member}");
            }
            let _ = writeln!(laid, "OpDecorate %{buffer}_block Block");
            let _ = writeln!(
                types,
                "\n%{buffer}_ptr = OpTypePointer StorageBuffer %{buffer}_block"
            );
        }
        [laid, types]
    }

    fn capabilities(&self) -> String {
        [
            (self.profile.subgroups, SUBGROUP_CAPABILITIES),
            (self.profile.narrow, NARROW_CAPABILITIES),
            (Kind::Half.is_of(self.profile), HALF_CAPABILITY),
            (self.passes_shorts, INTERFACE_CAPABILITY),
        ]
        .iter()
        .filter(|(declared, _)| *declared)
        .map(|(_, text)| *text)
        .collect()
    }

    /// Its stage's own globals and its body's first lines, of what it gives and
    /// takes.
    fn own(&self) -> [String; 2] {
        let declared = self.stage.declared();
        let halves = self.passes_shorts && Kind::Half.is_of(self.profile);
        let mut own = [declared.globals, declared.start].map(String::from);
        for (lines, read) in [
            (declared.shorts, self.passes_shorts),
            (declared.halves, halves),
        ] {
            for (from, to) in lines.iter().filter(|_| read) {
                own = own.map(|text| text.replacen(from, to, 1));
            }
        }
        own
    }

    /// Its text up to its body, declaring `constants`.
    fn header(&self, rng: &mut Prng, constants: &str) -> String {
        let own = if self.profile.narrow { &NARROW } else { &WORDS };
        let [laid, types] = self.buffers();
        let size = match self.stage {
            Stage::Compute(size) => size.to_string(),
            Stage::Vertex | Stage::Fragment => String::new(),
        };
        let early = if self.stage == Stage::Fragment && rng.below(4) == 0 {
            "OpExecutionMode %main EarlyFragmentTests\n"
        } else {
            ""
        };
        // A module of 16-bit integers keeps some in a lane's own memory.
        let kept = if self.profile.narrow {
            "%private %held %kept"
        } else {
            "%private %held"
        };
        let entry = self.stage.declared().entry;
        let [globals, start] = self.own();
        let halves = if Kind::Half.is_of(self.profile) {
            HALVES
        } else {
            ""
        };
        HEADER
            .replace("{entry}", &entry.replacen("%private %held", kept, 1))
            .replace("{globals}", &globals)
            .replace("{start}", &start)
            .replace("{laid}", &format!("{}{laid}", own.laid))
            .replace("{memory}", &format!("{}{types}{halves}", own.memory))
            .replace("{capabilities}", &self.capabilities())
            .replace("{size}", &size)
            .replace("{early}", early)
            .replace("{own}", &OWN_WORDS.to_string())
            .replace("{constants}", constants)
    }

    /// Each word of its push constants loaded at the end of `text`, the last
    /// two as 16-bit integers where it has them: the words' names.
    fn pushed(&self, text: &mut String) -> impl Iterator<Item = String> {
        let words = if self.profile.narrow { 2 } else { 4 };
        for word in 0..4 {
            let _ = if word < words {
                writeln!(
                    text,
                    "%push_at{word} = OpAccessChain %push_word %push %c0 %k{word}\n%push{word} = OpLoad %uint %push_at{word}"
                )
            } else {
                writeln!(
                    text,
                    "%push_at{word} = OpAccessChain %push_short %push %c1 %k{word}\n%push_as{word} = OpLoad %ushort %push_at{word}\n%push{word} = OpUConvert %uint %push_as{word}"
                )
            };
        }
        (0..4).map(|word| format!("%push{word}"))
    }

    /// The six constants of `kind`, named from `stem`, where it has any.
    fn numbered(&self, stem: &str, kind: Kind) -> Vec<String> {
        if kind.is_of(self.profile) {
            (0..6).map(|n| format!("%{stem}{n}")).collect()
        } else {
            Vec::new()
        }
    }
}

/// A random module of `stage` and `profile`: of a vertex stage's, one that
/// stores nothing.
#[must_use]
pub fn generate(rng: &mut Prng, stage: Stage, profile: Profile) -> String {
    let module = Module::draw(rng, stage, profile);
    let Constants {
        text: constants,
        mut uints,
        mut ints,
        mut floats,
    } = Constants::draw(rng);
    let mut text = module.header(rng, &constants);
    // Infinities, NaNs and subnormals reach the floats through their bits.
    text.push_str("%dynamic_zero = OpISub %uint %lane %lane\n%base = OpIMul %uint %gx %own\n%inf = OpBitcast %float %inf_bits\n%nan = OpBitcast %float %nan_bits\n%tiny = OpBitcast %float %c1\n");
    text.push_str("%v4a = OpCompositeConstruct %v4float %f3 %nan %f2 %tiny\n%u2a = OpCompositeConstruct %v2uint %lane %gx\n");
    floats.extend(["%inf".into(), "%nan".into(), "%tiny".into()]);
    uints.extend(["%gx".into(), "%lane".into(), "%base".into(), "%wx".into()]);
    match stage {
        Stage::Compute(_) => {}
        Stage::Vertex => {
            uints.extend(["%a00".into(), "%a03".into()]);
            ints.extend(["%a11".into(), "%a12".into()]);
        }
        Stage::Fragment => {
            uints.push("%tint".into());
            floats.push("%rise".into());
        }
    }
    uints.extend(module.pushed(&mut text));
    let mut generator = Generator {
        rng,
        stage,
        profile: module.profile,
        text,
        next: 0,
        scope: [
            uints,
            ints,
            floats,
            vec!["%true".into(), "%false".into()],
            vec!["%v4a".into()],
            vec!["%u2a".into()],
            module.numbered("s", Kind::Ushort),
            module.numbered("h", Kind::Half),
        ],
        block: String::from("%entry"),
        around: Vec::new(),
        budget: 160,
        parted: false,
        passes_shorts: module.passes_shorts,
        row: module.row,
    };
    generator.body(0);
    generator.finish()
}

/// The generated fragment stage `text`, giving the words of its colour as floats: none of
/// one giving 16-bit integers.
#[must_use]
pub fn in_floats(text: &str) -> Option<String> {
    [
        (
            "%v4u_out = OpTypePointer Output %v4uint\n",
            "%v4u_out = OpTypePointer Output %v4float\n",
        ),
        (
            "OpStore %colour %zero4\n",
            "%none = OpBitcast %v4float %zero4\nOpStore %colour %none\n",
        ),
        (
            "OpStore %colour %all\n",
            "%singles = OpBitcast %v4float %all\nOpStore %colour %singles\n",
        ),
    ]
    .into_iter()
    .try_fold(String::from(text), |text, (from, to)| {
        text.contains(from).then(|| text.replace(from, to))
    })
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
