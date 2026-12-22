//! The card's `sdio-v1` channel: each call checked, run against the card and
//! answered, and the card's interrupt delivered to the wait its driver posted.
//!
//! Only the driver loaded for the card's node holds a grant of the channel,
//! so the kernel admits no one else; the first to call is watched, and its end
//! leaves the card as the next driver should find it.

use tairix_abi::driver::sdio::{
    encode_facts_reply, encode_status, encode_transfer_reply, IoOp, ReadBytes, SdioFault,
    SdioRequest, SDIO_MAX_OPS, SDIO_MAX_REPLY,
};
use tairix_abi::{DriverError, Errno, ProcId};
use tairix_drvrt::{refusal, Recorder, Supplier, SupplierHost};
use tairix_sdhci::host::SdhciHost;

use crate::sdio::Card;

/// A decision the server records.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Record {
    /// A call was refused before it ran.
    Refused {
        /// The caller, when the kernel could say.
        caller: Option<ProcId>,
        /// Why.
        reason: Errno,
    },
    /// A batch failed part-way.
    Failed {
        /// The operation that failed.
        at: u8,
        /// Why.
        error: Errno,
    },
    /// The card's driver ended, and the card was released.
    Released {
        /// The driver.
        holder: ProcId,
    },
    /// An answer found its caller gone.
    Unanswered,
}

/// The card's channel, serving its driver.
pub struct CardServer<'r, H: SdhciHost, S: SupplierHost, L: Recorder<Record>> {
    card: Card<H>,
    region: &'r mut [u8],
    links: S,
    log: L,
    /// The driver calling, once it has.
    holder: Option<ProcId>,
    /// The wait for the card's interrupt its driver posted; the interrupt is
    /// armed while one is.
    posted: Option<u64>,
}

impl<'r, H: SdhciHost, S: SupplierHost, L: Recorder<Record>> CardServer<'r, H, S, L> {
    /// Serve `card`, its transfers moving through `region`, the bytes of the
    /// region its driver is granted.
    pub fn new(card: Card<H>, region: &'r mut [u8], links: S, log: L) -> Self {
        Self {
            card,
            region,
            links,
            log,
            holder: None,
            posted: None,
        }
    }

    /// The card served.
    #[must_use]
    pub const fn card(&self) -> &Card<H> {
        &self.card
    }

    /// Answer `ticket` with `frame`, recording a caller gone.
    fn answer(&mut self, ticket: u64, frame: &[u8]) {
        if self.links.reply(ticket, frame).is_err() {
            self.log.record(Record::Unanswered);
        }
    }

    /// Answer `ticket` with `outcome`'s status alone.
    fn status(&mut self, ticket: u64, outcome: Result<(), Errno>) {
        let mut out = [0u8; SDIO_MAX_REPLY];
        let len = encode_status(&mut out, outcome).unwrap_or(0);
        self.answer(ticket, &out[..len]);
    }

    /// Refuse `ticket` for `reason`, and record it.
    fn refuse(&mut self, ticket: u64, caller: Option<ProcId>, reason: Errno) {
        self.log.record(Record::Refused { caller, reason });
        self.status(ticket, Err(reason));
    }

    /// Make `caller` the card's driver, watched so its end releases the card;
    /// another caller while it lives is refused.
    fn admit(&mut self, caller: ProcId) -> Result<(), Errno> {
        match self.holder {
            Some(holder) if holder == caller => Ok(()),
            Some(_) => Err(Errno::Busy),
            None => {
                self.links.watch(caller)?;
                self.holder = Some(caller);
                Ok(())
            }
        }
    }

    /// Run `ops` in order, the first failure ending them.
    fn run(&mut self, ops: &[IoOp]) -> Result<ReadBytes, (SdioFault, ReadBytes)> {
        let mut read = [0u8; SDIO_MAX_OPS];
        for (at, op) in ops.iter().enumerate() {
            let fault = |error: Errno| SdioFault {
                at: u8::try_from(at).unwrap_or(u8::MAX),
                error,
            };
            match self.op(op) {
                Ok(byte) => read[at] = byte,
                Err(error) => return Err((fault(error), read)),
            }
        }
        Ok(read)
    }

    /// One operation, answering the byte it read.
    fn op(&mut self, op: &IoOp) -> Result<u8, Errno> {
        if op.function() > self.card.facts().functions {
            return Err(Errno::OutOfRange);
        }
        match op {
            IoOp::Direct(direct) => self.card.direct(direct).map_err(refusal),
            IoOp::Extended(extended) => {
                let len = self.card.extent_len(extended).map_err(refusal)?;
                let start = extended.offset as usize;
                let bytes = start
                    .checked_add(len)
                    .and_then(|end| self.region.get_mut(start..end))
                    .ok_or(Errno::LengthOutOfRange)?;
                self.card
                    .extended(extended, bytes)
                    .map(|()| 0)
                    .map_err(refusal)
            }
        }
    }

    /// Post the wait for the card's interrupt and arm it.
    fn await_interrupt(&mut self, ticket: u64) {
        if self.posted.is_some() {
            return self.refuse(ticket, self.holder, Errno::Busy);
        }
        match self.card.arm_interrupt() {
            Ok(()) => self.posted = Some(ticket),
            Err(error) => self.refuse(ticket, self.holder, refusal(error)),
        }
    }

    /// Answer the posted wait when the card's interrupt has fired: seen on
    /// the line between calls, or caught while a call's own commands waited.
    fn deliver(&mut self) -> Result<(), DriverError> {
        if self.posted.is_none() || !self.card.take_interrupt()? {
            return Ok(());
        }
        if let Some(ticket) = self.posted.take() {
            self.status(ticket, Ok(()));
        }
        Ok(())
    }
}

impl<H: SdhciHost, S: SupplierHost, L: Recorder<Record>> Supplier for CardServer<'_, H, S, L> {
    fn serve(&mut self, ticket: u64, frame: &[u8]) {
        let caller = match self.links.caller(ticket) {
            Ok(caller) => caller,
            Err(reason) => return self.refuse(ticket, None, reason),
        };
        if let Err(reason) = self.admit(caller) {
            return self.refuse(ticket, Some(caller), reason);
        }
        let request = match SdioRequest::decode(frame) {
            Ok(request) => request,
            Err(reason) => return self.refuse(ticket, Some(caller), reason),
        };
        match request {
            SdioRequest::Facts => {
                let mut out = [0u8; SDIO_MAX_REPLY];
                let len = encode_facts_reply(&mut out, &self.card.facts()).unwrap_or(0);
                self.answer(ticket, &out[..len]);
            }
            SdioRequest::Transfer(batch) => {
                let outcome = self.run(batch.ops());
                if let Err((fault, _)) = outcome {
                    self.log.record(Record::Failed {
                        at: fault.at,
                        error: fault.error,
                    });
                }
                let mut out = [0u8; SDIO_MAX_REPLY];
                let framed = match &outcome {
                    Ok(read) => encode_transfer_reply(&mut out, Ok(read)),
                    Err((fault, read)) => encode_transfer_reply(&mut out, Err((*fault, read))),
                };
                let len = framed.unwrap_or(0);
                self.answer(ticket, &out[..len]);
            }
            SdioRequest::EnableFunction { function, enable } => {
                let outcome = self.card.enable_function(function, enable).map_err(refusal);
                self.status(ticket, outcome);
            }
            SdioRequest::SetBlockSize { function, size } => {
                let outcome = self.card.set_block_size(function, size).map_err(refusal);
                self.status(ticket, outcome);
            }
            SdioRequest::AwaitInterrupt => self.await_interrupt(ticket),
        }
        // A controller that cannot be read is no reason to fail the call
        // answered; the next wake reads it again.
        let _ = self.deliver();
    }

    fn peer_exited(&mut self, peer: ProcId) {
        if self.holder != Some(peer) {
            return;
        }
        self.holder = None;
        self.posted = None;
        self.card.release();
        // What it moved — key material among it — is no next driver's.
        self.region.fill(0);
        self.links.unwatch(peer);
        self.log.record(Record::Released { holder: peer });
    }

    fn woke(&mut self, _index: usize) -> Result<(), DriverError> {
        if self.posted.is_none() {
            // Nothing is armed: whatever the controller holds is stale.
            self.card.take_interrupt().map(drop)
        } else {
            self.deliver()
        }
    }

    fn silenced(&mut self, index: usize) -> Result<(), DriverError> {
        self.card.restore()?;
        self.woke(index)
    }
}
