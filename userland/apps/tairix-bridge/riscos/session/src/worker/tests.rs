//! The session's start: taken whole however many reads bring it.

use alloc::vec::Vec;

use tairix_sandbox::wire::Writer;

use super::*;
use crate::protocol::Begin;

/// A port lending the start only on its second read, the first bringing part
/// of it, as a pipe may; closed after.
struct Split {
    begin: Vec<u8>,
    reads: u32,
}

impl WorkerPort for Split {
    fn recv<R>(
        &mut self,
        wait: Option<u64>,
        take: impl FnOnce(&[u8]) -> R,
    ) -> Result<Waited<R>, ProtoError> {
        assert_eq!(wait, None, "the start is waited for for ever");
        self.reads += 1;
        Ok(match self.reads {
            1 => Waited::Nothing,
            2 => Waited::Frame(take(&self.begin)),
            _ => Waited::Closed,
        })
    }

    fn queue(&mut self, _: &[u8]) -> Result<(), ProtoError> {
        Ok(())
    }

    fn flush(&mut self) -> Result<(), ProtoError> {
        Ok(())
    }

    fn now(&self) -> u64 {
        0
    }
}

#[test]
fn a_start_brought_in_parts_begins_the_session() {
    let mut w = Writer::new();
    Command::Begin(Begin {
        ram_pages: Ceiling::derive(64 << 20).pages(),
        memo_pages: 16,
        slot_bytes: 0x8_0000,
        real_time: 0,
        zone: None,
        keyboard: 1,
        font: DesktopFont::SHIPPED,
        screen: DesktopScreen::REFERENCE,
        pressure: PressureBand::Normal,
        platform: Platform::Shared,
        cache_key: HashSeed::from_words(1, 2),
    })
    .encode(&mut w);
    let mut port = Split {
        begin: w.finish(),
        reads: 0,
    };
    let begun = match begun(&mut port) {
        Ok(begun) => begun,
        Err(end) => panic!("ended: {end:?}"),
    };
    assert_eq!(begun.started.cache_key, HashSeed::from_words(1, 2));
    assert_eq!(port.reads, 2, "waited again for the rest");
}
