//! Every move compiles through one sandbox, takes no memory the GPU writes,
//! and lies on a line of its own past the one before.

use tairix_shaders::texels::SET;

use super::Moves;
use crate::gpu_model::Model;
use crate::info::LINE_BYTES;
use crate::platform::Platform;

#[test]
fn every_move_compiles_through_one_sandbox_onto_lines_of_its_own() {
    let model = Model::new();
    let moves = Moves::compile(&mut model.compile_sandbox(), 4).expect("every move compiles");
    assert_eq!(model.counts().compiles, 1, "one worker compiled them all");
    let mut end = 0;
    for texels in SET {
        let laid = moves.laid(texels.moves).expect("laid");
        let (read, work) = laid.extent();
        assert_eq!(work, 0, "{}", texels.name);
        assert!(read > end, "{} past the one before", texels.name);
        end = read.next_multiple_of(u64::from(LINE_BYTES));
    }
    assert_eq!(moves.bytes(), end);
}
