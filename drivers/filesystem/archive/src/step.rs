//! A compressed stream decoded a block at a time, each block's start a place
//! it can be resumed from: one stepper for each coding, shared by a member's
//! cursor and a compressed archive's one stream.

use alloc::vec::Vec;

use tairix_abi::DriverError;
use tairix_compress::bzip2;
use tairix_compress::gzip;
use tairix_compress::inflate::{self, Checkpoint, Inflater, Progress};
use tairix_fsserve::VolumeAccess;

use crate::data::Heap;
use crate::region::{ByteInput, Input, Regions};

/// A DEFLATE decoder a place can be taken of: a member's own, or a gzip
/// member's.
pub(crate) trait Deflating {
    fn is_finished(&self) -> bool;
    fn at_block_start(&self) -> bool;
    fn checkpoint(&self, checkpoint: &mut Checkpoint) -> bool;
    fn inflate(&mut self, src: &[u8], dst: &mut [u8]) -> Result<Progress, inflate::Error>;
    fn inflate_by_block(&mut self, src: &[u8], dst: &mut [u8]) -> Result<Progress, inflate::Error>;
}

impl Deflating for Inflater {
    fn is_finished(&self) -> bool {
        Self::is_finished(self)
    }
    fn at_block_start(&self) -> bool {
        Self::at_block_start(self)
    }
    fn checkpoint(&self, checkpoint: &mut Checkpoint) -> bool {
        Self::checkpoint(self, checkpoint)
    }
    fn inflate(&mut self, src: &[u8], dst: &mut [u8]) -> Result<Progress, inflate::Error> {
        Self::inflate(self, src, dst)
    }
    fn inflate_by_block(&mut self, src: &[u8], dst: &mut [u8]) -> Result<Progress, inflate::Error> {
        Self::inflate_by_block(self, src, dst)
    }
}

impl Deflating for gzip::Member {
    fn is_finished(&self) -> bool {
        Self::is_finished(self)
    }
    fn at_block_start(&self) -> bool {
        Self::at_block_start(self)
    }
    fn checkpoint(&self, checkpoint: &mut Checkpoint) -> bool {
        Self::checkpoint(self, checkpoint)
    }
    fn inflate(&mut self, src: &[u8], dst: &mut [u8]) -> Result<Progress, inflate::Error> {
        Self::inflate(self, src, dst)
    }
    fn inflate_by_block(&mut self, src: &[u8], dst: &mut [u8]) -> Result<Progress, inflate::Error> {
        Self::inflate_by_block(self, src, dst)
    }
}

/// A block start a stream resumes from inside its coding.
pub(crate) enum Mark {
    /// A deflate block's: the stream resumes at `at` of the archive from
    /// `checkpoint`.
    Deflate {
        at: u64,
        checkpoint: Heap<Checkpoint>,
    },
    /// A bzip2 block's, its magic at bit `bit` of the archive, in a stream of
    /// `level`.
    Bzip2 { bit: u64, level: u8 },
}

impl Mark {
    /// The bytes it holds beyond itself: a deflate block's window.
    pub(crate) const fn held(&self) -> usize {
        match self {
            Self::Deflate { .. } => core::mem::size_of::<Checkpoint>(),
            Self::Bzip2 { .. } => 0,
        }
    }
}

/// Decode into `out` from what `input` holds, answering the bytes produced —
/// none once the stream has ended — and, where `wants` one, the deflate block
/// start it stood at before them. A place is an aid, so one there is no room
/// for is not taken.
///
/// # Errors
///
/// [`DriverError::MediumError`] for a stream the archive's bytes end before,
/// or one that does not decode.
pub(crate) fn deflate<D: Deflating, A: VolumeAccess>(
    decoder: &mut D,
    input: &mut Input,
    regions: &Regions<A>,
    out: &mut [u8],
    wants: bool,
) -> Result<(usize, Option<Mark>), DriverError> {
    let mut taken = None;
    loop {
        if decoder.is_finished() {
            return Ok((0, taken));
        }
        if wants && taken.is_none() && decoder.at_block_start() {
            if let Ok(mut checkpoint) = Heap::new(Checkpoint::default()) {
                if checkpoint
                    .get()
                    .is_ok_and(|checkpoint| decoder.checkpoint(checkpoint))
                {
                    taken = Some(Mark::Deflate {
                        at: input.position(),
                        checkpoint,
                    });
                }
            }
        }
        let src = input.fill(regions)?;
        if src.is_empty() {
            return Err(DriverError::MediumError);
        }
        // Wanting a place, stop at the next block start to take it there.
        let progress = if wants && taken.is_none() {
            decoder.inflate_by_block(src, out)
        } else {
            decoder.inflate(src, out)
        }
        .map_err(|_| DriverError::MediumError)?;
        input.consume(progress.consumed);
        if progress.produced > 0 || progress.finished {
            return Ok((progress.produced, taken));
        }
    }
}

/// A bzip2 decoder and where its blocks stand in the archive.
pub(crate) struct Bunzip {
    decoder: Heap<bzip2::Decoder<Vec<u32>>>,
    in_block: bool,
    /// The archive bit the decoder's own count is counted from.
    origin_bit: u64,
    /// The stream's level, nought before its header is read.
    level: u8,
}

/// What one step of a [`Bunzip`] came to.
pub(crate) enum BunzipStep {
    /// Bytes decoded into the buffer.
    Decoded(usize),
    /// A block began, its magic at bit `bit` of the archive, in a stream of
    /// `level`: a place.
    Began { bit: u64, level: u8 },
    /// No stream is in progress: the one decoded ended, or none has begun.
    Ended,
}

impl Bunzip {
    /// A decoder of `work` symbols whose count begins at bit `origin_bit` of
    /// the archive, before a stream's header.
    pub(crate) fn at_head(origin_bit: u64, work: usize) -> Result<Self, DriverError> {
        Ok(Self {
            decoder: Self::decoder(work)?,
            in_block: false,
            origin_bit,
            level: 0,
        })
    }

    /// A decoder of `work` symbols standing at the block whose magic is at
    /// bit `bit` of the archive, in a stream of `level`.
    pub(crate) fn at_block(level: u8, bit: u64, work: usize) -> Result<Self, DriverError> {
        let mut decoder = Self::decoder(work)?;
        let skip = u8::try_from(bit % 8).map_err(|_| DriverError::DeviceFault)?;
        decoder
            .get()?
            .resume(level, skip)
            .map_err(|_| DriverError::DeviceFault)?;
        // A resumed decoder counts its bits from the block's magic.
        Ok(Self {
            decoder,
            in_block: false,
            origin_bit: bit,
            level,
        })
    }

    fn decoder(work: usize) -> Result<Heap<bzip2::Decoder<Vec<u32>>>, DriverError> {
        let work = tairix_util::fallible::filled(work, 0u32).ok_or(DriverError::OutOfMemory)?;
        Heap::new(bzip2::Decoder::new(work))
    }

    /// The stream whose header `input` stands at begun.
    ///
    /// # Errors
    ///
    /// `refused` for a header that is none, or the fault reading it met.
    pub(crate) fn begin<A: VolumeAccess>(
        &mut self,
        regions: &Regions<A>,
        input: &mut Input,
        refused: DriverError,
    ) -> Result<(), DriverError> {
        let mut bytes = ByteInput::new(input, regions);
        self.level = self
            .decoder
            .get()?
            .begin(&mut bytes)
            .map_err(|_| bytes.fault_or(refused))?;
        Ok(())
    }

    /// Decode into `out` until bytes come, a block begins, or the stream
    /// ends.
    ///
    /// # Errors
    ///
    /// [`DriverError::MediumError`] for a stream that does not decode.
    pub(crate) fn step<A: VolumeAccess>(
        &mut self,
        regions: &Regions<A>,
        input: &mut Input,
        out: &mut [u8],
    ) -> Result<BunzipStep, DriverError> {
        let decoder = self.decoder.get()?;
        if self.in_block {
            let got = decoder.read(out).map_err(|_| DriverError::MediumError)?;
            if got > 0 {
                return Ok(BunzipStep::Decoded(got));
            }
            self.in_block = false;
        }
        if self.level == 0 || decoder.ended() {
            return Ok(BunzipStep::Ended);
        }
        let mut bytes = ByteInput::new(input, regions);
        match decoder.next_block(&mut bytes) {
            Ok(bzip2::Next::Block { at }) => {
                self.in_block = true;
                let bit = self
                    .origin_bit
                    .checked_add(at)
                    .ok_or(DriverError::MediumError)?;
                Ok(BunzipStep::Began {
                    bit,
                    level: self.level,
                })
            }
            Ok(bzip2::Next::End) => Ok(BunzipStep::Ended),
            Err(_) => Err(bytes.fault_or(DriverError::MediumError)),
        }
    }
}
