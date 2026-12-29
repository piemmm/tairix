//! What the sound system's integration tests share: a session holding its
//! modules, its SWIs, and the entries of its built-in voices.

use std::sync::LazyLock;

use tairix_riscos_filing::session::{modules_with, session, Session, Setup};
use tairix_riscos_kernel::memory::Bits;
use tairix_riscos_kernel::module::Builtin;
use tairix_riscos_kernel::os::{Entry, Fail, Regs, Target};
use tairix_riscos_kernel::swi::sound::INSTALL_VOICE;
use tairix_riscos_kernel::swi::X;

/// FileSwitch's modules and the sound system's.
static MODULES: LazyLock<Vec<&'static Builtin>> =
    LazyLock::new(|| modules_with(&[&tairix_riscos_sound::MODULES]));

/// The application slot's bytes.
pub const SLOT: u32 = 1 << 20;
/// Where a built-in voice's name lies after its header: the header's eight
/// words and its six three-word stubs.
const BEFORE_NAME: u32 = 4 * (8 + 6 * 3);
/// A voice header's word giving its name's offset.
const NAME_OFFSET: u32 = 28;
/// A voice's fill entries, by their offsets in its header: a sound carrying
/// on, changed smoothly, started and stopped.
pub const FILL: u32 = 0;
pub const UPDATE: u32 = 4;
pub const GATE_ON: u32 = 8;
pub const GATE_OFF: u32 = 12;

pub fn fresh() -> Session {
    session(&Setup {
        vdu: None,
        modules: MODULES.as_slice(),
        bytes: SLOT,
        keys: &[],
        disc: None,
    })
}

pub fn call(session: &mut Session, swi: u32, r: &[u32]) -> Result<Regs, Fail> {
    let mut regs = Regs::default();
    regs.r[..r.len()].copy_from_slice(r);
    session.kernel.os().perform(X | swi, &mut regs)?;
    Ok(regs)
}

/// The header of the built-in voice in `slot`, found back from its name;
/// none where the slot holds another generator or none.
pub fn voice_header(session: &mut Session, slot: u32) -> Option<u32> {
    let name = call(session, INSTALL_VOICE, &[0, slot]).ok()?.r[0];
    let header = name.checked_sub(BEFORE_NAME)?;
    let offset = session
        .kernel
        .os()
        .read_word(header.wrapping_add(NAME_OFFSET))
        .ok()?;
    (header.wrapping_add(offset) == name).then_some(header)
}

/// `entry` of the voice whose header is at `header`, called with `regs` as
/// guest code calls it: the registers it returned.
pub fn enter(session: &mut Session, header: u32, entry: u32, mut regs: Regs) -> Result<Regs, Fail> {
    let target = Target {
        address: header + entry,
        bits: Bits::Bit32,
    };
    session
        .kernel
        .os()
        .call_stacked(target, &mut regs, Entry::Supervisor)?;
    Ok(regs)
}
