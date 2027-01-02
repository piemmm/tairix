use alloc::vec;
use alloc::vec::Vec;

use tairix_gpu::{Blend, BlendFactor, BlendOp};
use tairix_log::DiscardSink;
use tairix_sandbox::loopback::LoopbackLauncher;
use tairix_sandbox::wire::{Reader, Writer};
use tairix_sandbox::{ParserSandbox, Service, MAX_FRAME};
use tairix_spirv::{assemble, Admitted, Interpolation, Module, SpecValue, MAX_BINDINGS};

use super::wire::{
    answer, entry_bytes, put_setting, put_uniform, take_program, take_record, take_setting,
    take_uniform, MAX_ENTRY_BYTES, MAX_SETTING_BYTES, REFUSED_BUDGET, REPLY_MALFORMED,
    REPLY_PROGRAM, REPLY_REFUSED, VIEW_FIELDS,
};
use super::{believed, compile, encoded, CompileFailure, CompileService, Request, VALUE_BYTES};
use crate::admit::{self, Layout};
use crate::compile::{Refusal, Unsupported};
use crate::program::{
    Attribute, Axis, Binding, ComputeForm, Form, FragmentForm, FragmentSetting, Gives, OwnBlend,
    Pixel, Program, Record, RecordKind, Setting, Tests, Uniform, Varying, VertexForm,
    VertexSetting, ViewportTerm, MAX_VARYINGS,
};
use crate::qpu::Instruction;

type Sandbox<S> = ParserSandbox<LoopbackLauncher<S>, DiscardSink>;

/// A sandbox starting a compile worker in this process.
fn loopback() -> Sandbox<fn() -> CompileService> {
    ParserSandbox::new(
        LoopbackLauncher::new(CompileService::default as fn() -> CompileService),
        DiscardSink,
    )
}

/// Answers every request with the one reply it holds.
struct Scripted(Vec<u8>);

impl Service for Scripted {
    fn handle(&mut self, _request: &[u8]) -> Vec<u8> {
        self.0.clone()
    }
}

/// A sandbox whose every worker answers `reply`, whatever it is asked.
fn scripted(reply: Vec<u8>) -> Sandbox<impl FnMut() -> Scripted> {
    ParserSandbox::new(
        LoopbackLauncher::new(move || Scripted(reply.clone())),
        DiscardSink,
    )
}

/// A compute shader over one storage buffer of words, its workgroup
/// `SpecId 0` invocations long — sixteen unless specialized — declaring
/// `decls` and running `body` with `%i` the invocation's global x and `%p`
/// the buffer's word at `%i`.
fn kernel(capabilities: &str, decls: &str, body: &str) -> Admitted {
    let text = alloc::format!(
        r#"OpCapability Shader
{capabilities}
OpExtension "SPV_KHR_storage_buffer_storage_class"
OpMemoryModel Logical GLSL450
OpEntryPoint GLCompute %main "main" %gid %buf
OpDecorate %x SpecId 0
OpDecorate %size BuiltIn WorkgroupSize
OpDecorate %gid BuiltIn GlobalInvocationId
OpDecorate %rta ArrayStride 4
OpMemberDecorate %block 0 Offset 0
OpDecorate %block Block
OpDecorate %buf DescriptorSet 0
OpDecorate %buf Binding 0
%void = OpTypeVoid
%fn = OpTypeFunction %void
%uint = OpTypeInt 32 0
%v3 = OpTypeVector %uint 3
%pv3 = OpTypePointer Input %v3
%gid = OpVariable %pv3 Input
%rta = OpTypeRuntimeArray %uint
%block = OpTypeStruct %rta
%pblock = OpTypePointer StorageBuffer %block
%buf = OpVariable %pblock StorageBuffer
%puint = OpTypePointer StorageBuffer %uint
%zero = OpConstant %uint 0
%one = OpConstant %uint 1
%x = OpSpecConstant %uint 16
%size = OpSpecConstantComposite %v3 %x %one %one
{decls}
%main = OpFunction %void None %fn
%entry = OpLabel
%id = OpLoad %v3 %gid
%i = OpCompositeExtract %uint %id 0
%p = OpAccessChain %puint %buf %zero %i
{body}
OpReturn
OpFunctionEnd
"#
    );
    assemble::admit(&text).unwrap_or_else(|refusal| panic!("{refusal:?} in\n{text}"))
}

/// Each invocation storing its index.
fn indexing() -> Admitted {
    kernel("", "", "OpStore %p %i")
}

/// The bindings a layout holding exactly the first entry point's holds.
fn bindings_of(admitted: &Admitted) -> Vec<Binding> {
    admitted.entry_points()[0]
        .bindings()
        .iter()
        .map(|binding| Binding {
            set: binding.set,
            number: binding.binding,
            count: binding.count,
        })
        .collect()
}

fn layout(bindings: &[Binding]) -> Layout<'_> {
    Layout {
        bindings,
        stores: &[],
        max_workgroup_bytes: 1 << 16,
        max_scratch_bytes: 1 << 20,
        push_bytes: 256,
    }
}

/// What a pipeline fixes of the entry point of `admitted` at `entry` under
/// `values`: the workgroup they give it.
fn setting(admitted: &Admitted, entry: usize, values: &[SpecValue]) -> Setting {
    let specialized = admitted.specialize(values).expect("specialized");
    Setting::Compute(
        specialized
            .workgroup_size(entry)
            .expect("a compute entry point"),
    )
}

/// The entry point of `admitted` at `entry` under `values`, asked for as a
/// pipeline fixing `setting` of it asks.
fn request<'a>(
    admitted: &'a Admitted,
    entry: usize,
    values: &'a [SpecValue],
    setting: &'a Setting,
) -> Request<'a> {
    Request {
        module: admitted,
        entry: admitted.entry_points()[entry].name(),
        values,
        setting,
    }
}

/// [`indexing`]'s entry point's setting unspecialized.
const SIXTEEN: Setting = Setting::Compute([16, 1, 1]);

/// The entry point of `admitted` at `entry` under `values`, compiled in this
/// process.
fn compiled_here(
    admitted: &Admitted,
    entry: usize,
    values: &[SpecValue],
) -> Result<Program, Refusal> {
    let specialized = admitted.specialize(values).expect("specialized");
    let size = specialized.workgroup_size(entry).expect("a size");
    let setting = Setting::Compute(size);
    let point = &admitted.entry_points()[entry];
    let lanes = crate::compile::lanes(&setting);
    let shader =
        tairix_shaderir::lower(admitted, point, &specialized, size, lanes).expect("lowered");
    crate::compile::compile(shader, point, &setting)
}

/// The honest worker's reply for `indexing`'s program, and that program.
fn honest() -> (Vec<u8>, Program) {
    let program = compiled_here(&indexing(), 0, &[]).expect("compiled");
    (answer(&program), program)
}

/// Where the form's workgroup's size lies in a reply answering a compute
/// program: past the threads, the segment and the form's stage.
const SIZE_AT: usize = 1 + 4 + 1 + 1;

/// Where a compute program's form's flags lie in it: past its size and memory.
const APART_AT: usize = SIZE_AT + 12 + 4;

/// Where the first instruction lies in a reply answering `program`: past the
/// form, the scratch, the bindings and the code's count.
fn first_word_at(program: &Program) -> usize {
    APART_AT + 1 + 4 + 4 + 12 * program.bindings.len() + 4
}

#[test]
fn every_pinned_pass_compiled_in_the_worker_is_the_one_compiled_here() {
    let mut sandbox = loopback();
    for pinned in tairix_shaders::SET {
        let admitted =
            Admitted::new(Module::decode(pinned.spirv).expect("decoded")).expect("admitted");
        let bindings = bindings_of(&admitted);
        let setting = setting(&admitted, 0, &[]);
        let program = compile(
            &mut sandbox,
            &request(&admitted, 0, &[], &setting),
            &layout(&bindings),
        )
        .unwrap_or_else(|failure| panic!("{}: {failure:?}", pinned.name));
        assert_eq!(
            Ok(program),
            compiled_here(&admitted, 0, &[]),
            "{}",
            pinned.name
        );
        assert!(sandbox.is_live(), "an honest worker is kept");
    }
}

#[test]
fn the_values_given_reach_the_worker() {
    let admitted = indexing();
    let bindings = bindings_of(&admitted);
    let mut sandbox = loopback();
    let wide = [SpecValue { id: 0, bits: 64 }];
    let size = |program: &Program| program.compute().map(|form| form.workgroup_size);
    let program = compile(
        &mut sandbox,
        &request(&admitted, 0, &wide, &Setting::Compute([64, 1, 1])),
        &layout(&bindings),
    )
    .expect("compiled");
    assert_eq!(size(&program), Some([64, 1, 1]));
    let program = compile(
        &mut sandbox,
        &request(&admitted, 0, &[], &SIXTEEN),
        &layout(&bindings),
    )
    .expect("compiled");
    assert_eq!(size(&program), Some([16, 1, 1]));
}

/// A worker compiles no workgroup but the one its module's values give, and
/// one answering a program of another is not believed.
#[test]
fn a_program_of_another_workgroup_is_not_believed() {
    let admitted = indexing();
    let bindings = bindings_of(&admitted);
    let other = Setting::Compute([32, 1, 1]);
    let asked = request(&admitted, 0, &[], &other);
    let mut honest_worker = loopback();
    assert_eq!(
        compile(&mut honest_worker, &asked, &layout(&bindings)),
        Err(CompileFailure::RequestRefused)
    );
    let mut sandbox = scripted(honest().0);
    assert_eq!(
        compile(&mut sandbox, &asked, &layout(&bindings)),
        Err(CompileFailure::Unadmitted(admit::Refusal::Layout))
    );
    assert!(!sandbox.is_live(), "the worker that answered is retired");
}

#[test]
fn a_program_the_layout_does_not_allow_is_not_admitted() {
    let admitted = indexing();
    let mut sandbox = loopback();
    assert_eq!(
        compile(
            &mut sandbox,
            &request(&admitted, 0, &[], &SIXTEEN),
            &layout(&[])
        ),
        Err(CompileFailure::Unadmitted(admit::Refusal::Layout))
    );
    assert!(!sandbox.is_live());
}

#[test]
fn an_entry_point_of_no_such_name_or_stage_is_refused_unsent() {
    let admitted = indexing();
    let mut sandbox = loopback();
    let mut named = request(&admitted, 0, &[], &SIXTEEN);
    named.entry = "other";
    let drawn = Setting::Fragment(FragmentSetting {
        targets: [None; 4],
        halves: false,
        multisample: false,
        points: false,
        alpha_to_coverage: false,
        tests_write: true,
    });
    for asked in [named, request(&admitted, 0, &[], &drawn)] {
        assert_eq!(
            compile(&mut sandbox, &asked, &layout(&[])),
            Err(CompileFailure::EntryPoint)
        );
        assert!(!sandbox.is_live(), "no worker was started");
    }
}

#[test]
fn a_request_past_a_frame_is_refused_unsent() {
    let admitted = indexing();
    let mut sandbox = loopback();
    let values = vec![SpecValue { id: 0, bits: 0 }; MAX_FRAME / VALUE_BYTES + 1];
    let asked = Request {
        values: &values,
        ..request(&admitted, 0, &[], &SIXTEEN)
    };
    assert_eq!(
        compile(&mut sandbox, &asked, &layout(&[])),
        Err(CompileFailure::TooLarge)
    );
    assert!(!sandbox.is_live());
}

#[test]
fn a_refusal_is_answered_and_the_worker_kept() {
    let admitted = kernel(
        "OpCapability Int64",
        "%ulong = OpTypeInt 64 0",
        "%w = OpUConvert %ulong %i\n%s = OpIAdd %ulong %w %w\n%n = OpUConvert %uint %s\nOpStore %p %n",
    );
    let bindings = bindings_of(&admitted);
    let mut sandbox = loopback();
    assert_eq!(
        compile(
            &mut sandbox,
            &request(&admitted, 0, &[], &SIXTEEN),
            &layout(&bindings)
        ),
        Err(CompileFailure::Refused(Refusal::Unsupported(
            Unsupported::Wide
        )))
    );
    assert!(sandbox.is_live(), "a refusal is the worker's to answer");
}

#[test]
fn a_reply_that_cannot_be_believed_retires_its_worker() {
    let (reply, program) = honest();
    let word = first_word_at(&program);
    assert!(
        Instruction::decode(u64::MAX).is_err(),
        "no instruction is all ones"
    );
    let with = |at: core::ops::Range<usize>, bytes: &[u8]| {
        let mut tampered = reply.clone();
        tampered[at].copy_from_slice(bytes);
        tampered
    };
    let mut trailing = reply.clone();
    trailing.push(0);
    let mut crowded = program.clone();
    crowded.bindings = vec![program.bindings[0]; MAX_BINDINGS + 1];
    let cases: [(Vec<u8>, CompileFailure); 14] = [
        (answer(&crowded), CompileFailure::ReplyMalformed),
        (Vec::new(), CompileFailure::ReplyMalformed),
        (vec![9], CompileFailure::ReplyMalformed),
        (vec![REPLY_REFUSED, 99], CompileFailure::ReplyMalformed),
        (
            vec![REPLY_REFUSED, REFUSED_BUDGET, 0],
            CompileFailure::ReplyMalformed,
        ),
        (vec![REPLY_MALFORMED], CompileFailure::RequestRefused),
        (trailing, CompileFailure::ReplyMalformed),
        (
            with(1..5, &3u32.to_le_bytes()),
            CompileFailure::ReplyMalformed,
        ),
        (with(5..6, &[2]), CompileFailure::ReplyMalformed),
        (with(6..7, &[9]), CompileFailure::ReplyMalformed),
        (
            with(SIZE_AT..SIZE_AT + 4, &32u32.to_le_bytes()),
            CompileFailure::Unadmitted(admit::Refusal::Layout),
        ),
        (
            with(APART_AT..APART_AT + 1, &[2]),
            CompileFailure::ReplyMalformed,
        ),
        (
            with(word - 4..word, &u32::MAX.to_le_bytes()),
            CompileFailure::ReplyMalformed,
        ),
        (
            with(word..word + 8, &u64::MAX.to_le_bytes()),
            CompileFailure::Unadmitted(admit::Refusal::Decode(0)),
        ),
    ];
    let admitted = indexing();
    let bindings = bindings_of(&admitted);
    for (reply, failure) in cases {
        let mut sandbox = scripted(reply);
        assert_eq!(
            compile(
                &mut sandbox,
                &request(&admitted, 0, &[], &SIXTEEN),
                &layout(&bindings)
            ),
            Err(failure)
        );
        assert!(!sandbox.is_live(), "{failure:?} retires the worker");
    }
}

#[test]
fn an_honest_refusal_keeps_its_worker() {
    let admitted = indexing();
    let mut sandbox = scripted(vec![REPLY_REFUSED, REFUSED_BUDGET]);
    assert_eq!(
        compile(
            &mut sandbox,
            &request(&admitted, 0, &[], &SIXTEEN),
            &layout(&[])
        ),
        Err(CompileFailure::Refused(Refusal::Budget))
    );
    assert!(sandbox.is_live());
}

#[test]
fn every_shortened_reply_is_malformed() {
    let (reply, _) = honest();
    let admitted = indexing();
    let bindings = bindings_of(&admitted);
    for len in 0..reply.len() {
        assert_eq!(
            believed(&reply[..len], &SIXTEEN, &layout(&bindings)),
            Err(CompileFailure::ReplyMalformed),
            "{len} bytes"
        );
    }
    assert!(believed(&reply, &SIXTEEN, &layout(&bindings)).is_ok());
}

#[test]
fn the_worker_answers_a_request_it_cannot_read_as_malformed() {
    let admitted = indexing();
    let good = encoded(&request(&admitted, 0, &[], &SIXTEEN), 0).expect("encoded");
    let mut trailing = good.clone();
    trailing.push(0);
    let mut no_entry = good.clone();
    no_entry[1..5].copy_from_slice(&1u32.to_le_bytes());
    // The setting, a stage and three axes, then the values' count and the
    // module's length.
    let mut stageless = good.clone();
    stageless[5] = 3;
    let mut counted = good.clone();
    counted[18..22].copy_from_slice(&u32::MAX.to_le_bytes());
    let mut not_spirv = good.clone();
    let module_at = 26;
    not_spirv[module_at..module_at + 4].copy_from_slice(&0u32.to_le_bytes());
    let unknown = [SpecValue { id: 7, bits: 1 }];
    let unknown_value = encoded(
        &Request {
            values: &unknown,
            ..request(&admitted, 0, &[], &SIXTEEN)
        },
        0,
    )
    .expect("encoded");
    for junk in [
        Vec::new(),
        vec![super::OP_COMPILE],
        vec![2],
        trailing,
        no_entry,
        stageless,
        counted,
        not_spirv,
        unknown_value,
    ] {
        assert_eq!(CompileService.handle(&junk), vec![REPLY_MALFORMED]);
    }
    let answered = CompileService.handle(&good);
    assert_eq!(answered, honest().0);
}

#[test]
fn a_program_past_a_frame_is_refused_by_the_worker() {
    let (_, mut program) = honest();
    program.code = vec![0; MAX_FRAME / 8 + 1];
    assert_eq!(answer(&program), vec![REPLY_REFUSED, REFUSED_BUDGET]);
}

/// A reach of `bytes` within a binding's element.
const fn within(bytes: u32) -> Uniform {
    Uniform::Within {
        binding: 1,
        element: 0x00aa_bbcc,
        byte: u32::MAX,
        bytes,
    }
}

#[test]
fn every_uniform_entry_is_answered_as_it_is() {
    let entries = [
        Uniform::Constant(0xdead_beef),
        Uniform::Push(12),
        Uniform::PushAddress,
        Uniform::PushRange,
        Uniform::Address {
            binding: 3,
            element: u32::MAX,
        },
        Uniform::Range {
            binding: u32::MAX,
            element: 5,
        },
        Uniform::Workgroups(Axis::X),
        Uniform::Workgroups(Axis::Y),
        Uniform::Workgroups(Axis::Z),
        Uniform::WorkgroupBase(Axis::X),
        Uniform::WorkgroupBase(Axis::Y),
        Uniform::WorkgroupBase(Axis::Z),
        Uniform::WorkgroupMemory,
        Uniform::Scratch,
        Uniform::ScratchStride,
        Uniform::Discard,
        Uniform::Texture {
            record: u32::MAX,
            words: 0b1111,
        },
        Uniform::Sampler {
            record: 7,
            halves: false,
            quads: false,
        },
        Uniform::Sampler {
            record: 8,
            halves: false,
            quads: true,
        },
        Uniform::Sampler {
            record: 9,
            halves: true,
            quads: false,
        },
        Uniform::Sampler {
            record: u32::MAX,
            halves: true,
            quads: true,
        },
        Uniform::VertexBase,
        Uniform::InstanceBase,
        Uniform::Attribute(15),
        Uniform::AttributeLast(u32::MAX),
        Uniform::Zeros,
        Uniform::BoundOnBlocks,
        Uniform::Viewport(ViewportTerm::XScale),
        Uniform::Viewport(ViewportTerm::YScale),
        Uniform::Viewport(ViewportTerm::ZScale),
        Uniform::Viewport(ViewportTerm::ZOffset),
        Uniform::BlendConstant {
            channel: 3,
            normalised: false,
        },
        Uniform::BlendConstant {
            channel: 0,
            normalised: true,
        },
    ];
    let views = VIEW_FIELDS.map(|field| Uniform::View {
        binding: 2,
        element: u32::MAX,
        field,
    });
    let withins = [2, 4, 8, 12, 16].map(within);
    let mut last = 0;
    for uniform in entries.into_iter().chain(views).chain(withins) {
        let mut w = Writer::refusable();
        put_uniform(&mut w, uniform);
        let bytes = w.finish().expect("room");
        assert_eq!(bytes.len(), entry_bytes(uniform));
        assert!(bytes.len() <= MAX_ENTRY_BYTES);
        last = last.max(bytes[0]);
        let mut r = Reader::new(&bytes);
        assert_eq!(take_uniform(&mut r), Ok(uniform));
        assert!(r.is_exhausted());
    }
    let past = [last + 1];
    let mut r = Reader::new(&past);
    assert!(
        take_uniform(&mut r).is_err(),
        "no entry is numbered past the last"
    );
}

/// A sampler's second flag is its last, and no access moves six bytes.
#[test]
fn a_uniform_entry_saying_what_none_does_is_refused() {
    let mut w = Writer::refusable();
    let sampler = Uniform::Sampler {
        record: 1,
        halves: true,
        quads: true,
    };
    put_uniform(&mut w, sampler);
    let mut bytes = w.finish().expect("room");
    let flags = bytes.last_mut().expect("flags");
    *flags += 1;
    assert!(take_uniform(&mut Reader::new(&bytes)).is_err());
    let mut w = Writer::refusable();
    put_uniform(&mut w, within(6));
    let bytes = w.finish().expect("room");
    assert!(take_uniform(&mut Reader::new(&bytes)).is_err());
}

/// A program's state records are answered as they are, and a record of no
/// kind is malformed.
#[test]
fn every_state_record_is_answered_as_it_is() {
    let (_, mut program) = honest();
    program.records = [
        RecordKind::Sampled,
        RecordKind::Texels,
        RecordKind::Compared,
        RecordKind::Sampler,
    ]
    .into_iter()
    .zip(0u32..)
    .map(|(kind, k)| Record {
        binding: k,
        element: u32::MAX - k,
        kind,
    })
    .collect();
    let reply = answer(&program);
    assert_eq!(reply[0], REPLY_PROGRAM);
    let mut r = Reader::new(&reply[1..]);
    assert_eq!(take_program(&mut r).ok(), Some(program));
    let unknown = [0, 0, 0, 0, 0, 0, 0, 0, 4];
    assert!(take_record(&mut Reader::new(&unknown)).is_err());
}

/// The most a pipeline fixes of a vertex stage: every attribute and varying
/// there may be, each unlike the last.
fn crowded_vertices() -> VertexSetting {
    let attributes = (0..tairix_gpu::MAX_VERTEX_ATTRIBUTES)
        .map(|k| Attribute {
            location: k,
            format: tairix_gpu::Format::ALL[k as usize % tairix_gpu::Format::ALL.len()],
            stride: 1 << (k % 12),
            instanced: k % 2 == 1,
            aligned: k % 3 == 0,
            phase: u8::try_from(k % 16).expect("in a block"),
        })
        .collect();
    VertexSetting {
        attributes,
        points: true,
        gives: Gives::Shaded(
            (0..MAX_VARYINGS)
                .map(|k| (k / 4, u8::try_from(k % 4).expect("a component")))
                .collect(),
        ),
    }
}

/// What a pipeline fixes of a stage reaches the worker as it was, and in no
/// more than the bytes a request is made room for; a setting of no such stage,
/// flag, format or pixel, or listing past its bounds, is malformed.
#[test]
fn every_setting_is_asked_as_it_is() {
    let fragments = |targets, multisample, points, alpha_to_coverage| {
        Setting::Fragment(FragmentSetting {
            targets,
            halves: points,
            multisample,
            points,
            alpha_to_coverage,
            tests_write: points,
        })
    };
    let halves = |four| Some(Pixel::Halves { four });
    let words = |n| Some(Pixel::Words(n));
    let place = VertexSetting {
        gives: Gives::Place,
        points: false,
        attributes: Vec::new(),
    };
    let blended = |blend, normalised, channels| {
        Some(Pixel::Blended(OwnBlend {
            blend,
            normalised,
            channels,
        }))
    };
    let unlike = Blend {
        source_color: BlendFactor::SourceAlphaSaturate,
        destination_color: BlendFactor::Zero,
        color: BlendOp::Max,
        source_alpha: BlendFactor::OneMinusConstantAlpha,
        destination_alpha: BlendFactor::DestinationColor,
        alpha: BlendOp::ReverseSubtract,
    };
    let settings = [
        Setting::Compute([3, 5, 7]),
        Setting::Vertex(crowded_vertices()),
        Setting::Vertex(place),
        fragments([halves(true), None, words(1), words(4)], false, true, false),
        fragments([halves(false), words(2), words(3), None], true, false, true),
        fragments(
            [
                None,
                blended(unlike, false, 3),
                blended(Blend::OVER, true, 4),
                words(1),
            ],
            true,
            false,
            false,
        ),
    ];
    let written = |setting: &Setting| {
        let mut w = Writer::refusable();
        put_setting(&mut w, setting);
        w.finish().expect("room")
    };
    for setting in &settings {
        let bytes = written(setting);
        assert!(bytes.len() <= MAX_SETTING_BYTES, "{setting:?}");
        let mut r = Reader::new(&bytes);
        assert_eq!(take_setting(&mut r).ok().as_ref(), Some(setting));
        assert!(r.is_exhausted());
        for len in 0..bytes.len() {
            assert!(take_setting(&mut Reader::new(&bytes[..len])).is_err());
        }
    }
    assert_eq!(written(&settings[1]).len(), MAX_SETTING_BYTES);
    let refused = |setting: &Setting, at: usize, byte: u8| {
        let mut bytes = written(setting);
        bytes[at] = byte;
        assert!(
            take_setting(&mut Reader::new(&bytes)).is_err(),
            "byte {at} as {byte} of {setting:?}"
        );
    };
    refused(&settings[0], 0, 3);
    refused(&settings[1], 1, 1 << 2);
    // The first attribute's format, flags and place in a block, past the count and
    // location.
    refused(&settings[1], 10, 48);
    refused(&settings[1], 15, 1 << 2);
    refused(&settings[1], 16, 16);
    refused(&settings[3], 1, 1 << 5);
    refused(&settings[3], 2, 8);
    // The second target's blend: a factor, an operation, whether it is
    // normalised and how many channels its texels keep, past what each may be.
    refused(&settings[5], 4, 15);
    refused(&settings[5], 8, 5);
    refused(&settings[5], 10, 3);
    refused(&settings[5], 11, 0);
    refused(&settings[5], 11, 5);
    // A place gives no varying.
    refused(&settings[1], 1, 1);
}

/// What a program runs as is answered as it is, whatever its stage.
#[test]
fn every_form_is_answered_as_it_is() {
    let (_, program) = honest();
    let varying = |k: u32, interpolation, centroid| Varying {
        location: k / 4,
        component: u8::try_from(k % 4).expect("a component"),
        interpolation,
        centroid,
    };
    let kinds = [
        (Interpolation::Smooth, false),
        (Interpolation::Smooth, true),
        (Interpolation::NoPerspective, false),
        (Interpolation::NoPerspective, true),
        (Interpolation::Flat, false),
    ];
    let fragments = |varyings: u32, tests, flag: bool| {
        Form::Fragment(FragmentForm {
            varyings: (0..varyings)
                .map(|k| {
                    let (interpolation, centroid) = kinds[k as usize % kinds.len()];
                    varying(k, interpolation, centroid)
                })
                .collect(),
            point_place: flag,
            centre_w: !flag,
            quads: flag,
            tests,
        })
    };
    let forms = [
        Form::Compute(ComputeForm {
            workgroup_size: [1, 2, 3],
            workgroup_bytes: 64,
            apart: false,
        }),
        Form::Compute(ComputeForm {
            workgroup_size: [1, 2, 3],
            workgroup_bytes: 0,
            apart: true,
        }),
        Form::Vertex(VertexForm::default()),
        Form::Vertex(VertexForm {
            instance: true,
            vertex: false,
        }),
        Form::Vertex(VertexForm {
            instance: false,
            vertex: true,
        }),
        fragments(0, Tests::Early, false),
        fragments(1, Tests::First, true),
        fragments(7, Tests::Late { own: false }, true),
        fragments(MAX_VARYINGS, Tests::Late { own: true }, false),
    ];
    for form in forms {
        let program = Program {
            form,
            ..program.clone()
        };
        let reply = answer(&program);
        assert_eq!(reply[0], REPLY_PROGRAM);
        let mut r = Reader::new(&reply[1..]);
        assert_eq!(take_program(&mut r).ok(), Some(program));
        assert!(r.is_exhausted());
    }
}

/// Two entry points, each storing its own multiple of the invocation's index,
/// in workgroups of their own sizes.
const TWO_ENTRIES: &str = r#"OpCapability Shader
OpExtension "SPV_KHR_storage_buffer_storage_class"
OpMemoryModel Logical GLSL450
OpEntryPoint GLCompute %first "first" %gid %buf
OpEntryPoint GLCompute %second "second" %gid %buf
OpExecutionMode %first LocalSize 16 1 1
OpExecutionMode %second LocalSize 32 1 1
OpDecorate %gid BuiltIn GlobalInvocationId
OpDecorate %rta ArrayStride 4
OpMemberDecorate %block 0 Offset 0
OpDecorate %block Block
OpDecorate %buf DescriptorSet 0
OpDecorate %buf Binding 0
%void = OpTypeVoid
%fn = OpTypeFunction %void
%uint = OpTypeInt 32 0
%v3 = OpTypeVector %uint 3
%pv3 = OpTypePointer Input %v3
%gid = OpVariable %pv3 Input
%rta = OpTypeRuntimeArray %uint
%block = OpTypeStruct %rta
%pblock = OpTypePointer StorageBuffer %block
%buf = OpVariable %pblock StorageBuffer
%puint = OpTypePointer StorageBuffer %uint
%zero = OpConstant %uint 0
%three = OpConstant %uint 3
%first = OpFunction %void None %fn
%a = OpLabel
%ida = OpLoad %v3 %gid
%ia = OpCompositeExtract %uint %ida 0
%pa = OpAccessChain %puint %buf %zero %ia
OpStore %pa %ia
OpReturn
OpFunctionEnd
%second = OpFunction %void None %fn
%b = OpLabel
%idb = OpLoad %v3 %gid
%ib = OpCompositeExtract %uint %idb 0
%tb = OpIMul %uint %ib %three
%pb = OpAccessChain %puint %buf %zero %ib
OpStore %pb %tb
OpReturn
OpFunctionEnd
"#;

#[test]
fn the_entry_point_named_is_the_one_compiled() {
    let admitted = assemble::admit(TWO_ENTRIES).expect("admitted");
    let bindings = bindings_of(&admitted);
    let mut sandbox = loopback();
    for (entry, name) in ["first", "second"].into_iter().enumerate() {
        let setting = setting(&admitted, entry, &[]);
        let asked = Request {
            entry: name,
            ..request(&admitted, entry, &[], &setting)
        };
        let program = compile(&mut sandbox, &asked, &layout(&bindings)).expect("compiled");
        assert_eq!(Ok(program), compiled_here(&admitted, entry, &[]), "{name}");
    }
}
