//! The driver served from user space (`plans/FSSERVE.md` FSS5): the node
//! it binds and how it opens the volume that node's grant names.

use alloc::sync::Arc;

use tairix_abi::driver::block::Block;
use tairix_abi::driver::DriverBindKey;
use tairix_abi::volume::{FormatName, VolumeFsType};
use tairix_abi::DriverError;
use tairix_fsserve::{Opened, ServedFormat, WritebackBudget};
use tairix_reclaim::PinnedAccounting;

use crate::{IntegrityLog, Keying, ARXFS};

/// The node this driver binds: a volume the kernel attached as ARXFS.
pub const BIND_KEYS: &[DriverBindKey] = &[tairix_fsserve::bind_key(VolumeFsType::ARXFS)];

/// ARXFS, served.
pub struct Served;

impl ServedFormat for Served {
    type Fs<B: Block> = ARXFS<B>;

    fn open<B: Block>(
        volume: B,
        read_only: bool,
        budget: WritebackBudget,
        log: &'static (dyn tairix_fsserve::Sink + Sync),
    ) -> Result<Opened<ARXFS<B>>, DriverError> {
        // A removable volume is served plaintext: an encrypted one refuses
        // the open with a typed error, and the kernel never guesses a key.
        let mut fs = if read_only {
            ARXFS::open_read_only(volume, Keying::Plaintext)?
        } else {
            let mut fs = ARXFS::open(volume, Keying::Plaintext)?;
            fs.bound_writeback(
                budget.backing,
                budget.gauge,
                Arc::new(PinnedAccounting::new()),
            )?;
            fs
        };
        fs.set_integrity_log(IntegrityLog::new(log));
        Ok(Opened {
            fs,
            format: FormatName::Arxfs,
            write_refusal: None,
            title_apart: false,
        })
    }
}
