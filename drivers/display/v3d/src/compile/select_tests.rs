//! What selecting a shader takes is bounded before any of it is laid out.

use alloc::format;

use super::super::survey::tests::surveyed;
use super::machine_blocks;
use crate::compile::{Refusal, MAX_SELECTED};

/// A store of a whole array is a few words of a shader and as many scalars as the array
/// holds, so stores are looked through no further than a program of them could be selected.
#[test]
fn stores_of_more_than_a_program_makes_are_refused_unexpanded() {
    const LENGTH: usize = 1 << 16;
    let most = 2 * MAX_SELECTED / LENGTH;
    for (stores, refused) in [(most, false), (most + 1, true)] {
        let text = format!(
            r#"OpCapability Shader
OpExtension "SPV_KHR_storage_buffer_storage_class"
OpMemoryModel Logical GLSL450
OpEntryPoint GLCompute %main "main" %held
OpExecutionMode %main LocalSize 16 1 1
OpDecorate %array ArrayStride 4
OpMemberDecorate %block 0 Offset 0
OpDecorate %block Block
OpDecorate %held DescriptorSet 0
OpDecorate %held Binding 0
%void = OpTypeVoid
%fn = OpTypeFunction %void
%uint = OpTypeInt 32 0
%zero = OpConstant %uint 0
%length = OpConstant %uint {LENGTH}
%array = OpTypeArray %uint %length
%block = OpTypeStruct %array
%pblock = OpTypePointer StorageBuffer %block
%parray = OpTypePointer StorageBuffer %array
%held = OpVariable %pblock StorageBuffer
%null = OpConstantNull %array
%main = OpFunction %void None %fn
%entry = OpLabel
%whole = OpAccessChain %parray %held %zero
{}OpReturn
OpFunctionEnd
"#,
            "OpStore %whole %null\n".repeat(stores)
        );
        surveyed(&text, |survey| {
            let survey = survey.expect("surveyed");
            let blocks = machine_blocks(&survey, 4).map(drop);
            let expected = if refused {
                Err(Refusal::Budget)
            } else {
                Ok(())
            };
            assert_eq!(blocks, expected, "{stores} stores");
        });
    }
}
