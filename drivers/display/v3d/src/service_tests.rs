use alloc::vec;
use alloc::vec::Vec;

use tairix_log::DiscardSink;
use tairix_sandbox::loopback::LoopbackLauncher;
use tairix_sandbox::wire::{Reader, Writer};
use tairix_sandbox::{ParserSandbox, Service, MAX_FRAME};
use tairix_spirv::{assemble, Admitted, Module, SpecValue, MAX_BINDINGS};

use super::{
    answer, believed, compile, encoded, entry_bytes, put_uniform, take_program, take_record,
    take_uniform, CompileFailure, CompileService, Request, MAX_ENTRY_BYTES, REFUSED_BUDGET,
    REPLY_MALFORMED, REPLY_PROGRAM, REPLY_REFUSED, VALUE_BYTES, VIEW_FIELDS,
};
use crate::admit::{self, Layout};
use crate::compile::{Refusal, Unsupported};
use crate::program::{Axis, Binding, Program, Record, RecordKind, Uniform};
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
        max_workgroup_bytes: 1 << 16,
        max_scratch_bytes: 1 << 20,
        push_bytes: 256,
    }
}

/// The entry point of `admitted` at `entry` under `values`, asked for as a
/// pipeline asks: its workgroup the one `values` give it.
fn request<'a>(admitted: &'a Admitted, entry: usize, values: &'a [SpecValue]) -> Request<'a> {
    let specialized = admitted.specialize(values).expect("specialized");
    Request {
        module: admitted,
        entry: admitted.entry_points()[entry].name(),
        values,
        workgroup: specialized
            .workgroup_size(entry)
            .expect("a compute entry point"),
    }
}

/// The entry point of `admitted` at `entry` under `values`, compiled in this
/// process.
fn compiled_here(
    admitted: &Admitted,
    entry: usize,
    values: &[SpecValue],
) -> Result<Program, Refusal> {
    let specialized = admitted.specialize(values).expect("specialized");
    let size = specialized.workgroup_size(entry).expect("a size");
    let shader = tairix_shaderir::lower(
        admitted,
        &admitted.entry_points()[entry],
        &specialized,
        size,
        crate::compile::lanes(size),
    )
    .expect("lowered");
    crate::compile::compile(shader)
}

/// The honest worker's reply for `indexing`'s program, and that program.
fn honest() -> (Vec<u8>, Program) {
    let program = compiled_here(&indexing(), 0, &[]).expect("compiled");
    (answer(&program), program)
}

/// Where the first instruction lies in a reply answering `program`: past the
/// fixed fields, the bindings and the code's count.
fn first_word_at(program: &Program) -> usize {
    1 + 4 + 1 + 12 + 4 + 4 + 4 + 12 * program.bindings.len() + 4
}

#[test]
fn every_pinned_pass_compiled_in_the_worker_is_the_one_compiled_here() {
    let mut sandbox = loopback();
    for pinned in tairix_shaders::SET {
        let admitted =
            Admitted::new(Module::decode(pinned.spirv).expect("decoded")).expect("admitted");
        let bindings = bindings_of(&admitted);
        let program = compile(
            &mut sandbox,
            &request(&admitted, 0, &[]),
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
    let program = compile(
        &mut sandbox,
        &request(&admitted, 0, &wide),
        &layout(&bindings),
    )
    .expect("compiled");
    assert_eq!(program.workgroup_size, [64, 1, 1]);
    let program = compile(
        &mut sandbox,
        &request(&admitted, 0, &[]),
        &layout(&bindings),
    )
    .expect("compiled");
    assert_eq!(program.workgroup_size, [16, 1, 1]);
}

#[test]
fn a_program_of_another_workgroup_is_not_believed() {
    let admitted = indexing();
    let bindings = bindings_of(&admitted);
    let mut sandbox = loopback();
    let mut asked = request(&admitted, 0, &[]);
    asked.workgroup = [32, 1, 1];
    assert_eq!(
        compile(&mut sandbox, &asked, &layout(&bindings)),
        Err(CompileFailure::ReplyMalformed)
    );
    assert!(!sandbox.is_live(), "the worker that answered is retired");
}

#[test]
fn a_program_the_layout_does_not_allow_is_not_admitted() {
    let admitted = indexing();
    let mut sandbox = loopback();
    assert_eq!(
        compile(&mut sandbox, &request(&admitted, 0, &[]), &layout(&[])),
        Err(CompileFailure::Unadmitted(admit::Refusal::Layout))
    );
    assert!(!sandbox.is_live());
}

#[test]
fn an_entry_point_of_no_such_name_is_refused_unsent() {
    let admitted = indexing();
    let mut sandbox = loopback();
    let mut asked = request(&admitted, 0, &[]);
    asked.entry = "other";
    assert_eq!(
        compile(&mut sandbox, &asked, &layout(&[])),
        Err(CompileFailure::EntryPoint)
    );
    assert!(!sandbox.is_live(), "no worker was started");
}

#[test]
fn a_request_past_a_frame_is_refused_unsent() {
    let admitted = indexing();
    let mut sandbox = loopback();
    let values = vec![SpecValue { id: 0, bits: 0 }; MAX_FRAME / VALUE_BYTES + 1];
    let asked = Request {
        values: &values,
        ..request(&admitted, 0, &[])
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
            &request(&admitted, 0, &[]),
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
    let cases: [(Vec<u8>, CompileFailure); 12] = [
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
        (
            with(6..10, &32u32.to_le_bytes()),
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
                &request(&admitted, 0, &[]),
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
        compile(&mut sandbox, &request(&admitted, 0, &[]), &layout(&[])),
        Err(CompileFailure::Refused(Refusal::Budget))
    );
    assert!(sandbox.is_live());
}

#[test]
fn every_shortened_reply_is_malformed() {
    let (reply, _) = honest();
    let admitted = indexing();
    let bindings = bindings_of(&admitted);
    let asked = request(&admitted, 0, &[]);
    for len in 0..reply.len() {
        assert_eq!(
            believed(&reply[..len], &asked, &layout(&bindings)),
            Err(CompileFailure::ReplyMalformed),
            "{len} bytes"
        );
    }
    assert!(believed(&reply, &asked, &layout(&bindings)).is_ok());
}

#[test]
fn the_worker_answers_a_request_it_cannot_read_as_malformed() {
    let admitted = indexing();
    let good = encoded(&request(&admitted, 0, &[]), 0).expect("encoded");
    let mut trailing = good.clone();
    trailing.push(0);
    let mut no_entry = good.clone();
    no_entry[1..5].copy_from_slice(&1u32.to_le_bytes());
    let mut counted = good.clone();
    counted[5..9].copy_from_slice(&u32::MAX.to_le_bytes());
    let mut not_spirv = good.clone();
    let module_at = 13;
    not_spirv[module_at..module_at + 4].copy_from_slice(&0u32.to_le_bytes());
    let unknown = [SpecValue { id: 7, bits: 1 }];
    let unknown_value = encoded(
        &Request {
            values: &unknown,
            ..request(&admitted, 0, &[])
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
            channels: 0b1111,
        },
        Uniform::Sampler { record: 7 },
    ];
    let views = VIEW_FIELDS.map(|field| Uniform::View {
        binding: 2,
        element: u32::MAX,
        field,
    });
    let mut last = 0;
    for uniform in entries.into_iter().chain(views) {
        let mut w = Writer::new();
        put_uniform(&mut w, uniform);
        let bytes = w.finish();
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
    assert_eq!(take_program(&mut r), Ok(program));
    let unknown = [0, 0, 0, 0, 0, 0, 0, 0, 4];
    assert!(take_record(&mut Reader::new(&unknown)).is_err());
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
        let asked = Request {
            entry: name,
            ..request(&admitted, entry, &[])
        };
        let program = compile(&mut sandbox, &asked, &layout(&bindings)).expect("compiled");
        assert_eq!(Ok(program), compiled_here(&admitted, entry, &[]), "{name}");
    }
}
