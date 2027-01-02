//! Ergonomic userland I/O over the `abi-v1` descriptor table.
//!
//! This is the TAIRiX counterpart of `std::io`: one fd-generic
//! [`Read`]/[`Write`] trait pair, the buffering ([`BufReader`], [`BufWriter`])
//! and formatting built on them, and the four well-known standard streams
//! ([`Stdin`], [`Stdout`], [`Stderr`], [`StdInfo`]). It is a pure-Rust layer
//! over the existing `stream_read` / `stream_write` traps: it adds **no**
//! syscall, capability, or `lib/abi` type, and reaches no authority a program
//! does not already hold — an I/O object only ever names a descriptor the
//! kernel already gave the process, never a device.
//!
//! # One vocabulary, no duplication
//!
//! Every text program in TAIRiX moves bytes through this one definition, so no
//! program re-implements the short-write loop or "read until newline" logic.
//! The standard streams and any pipe / tty / file / resource-reference fd a
//! sibling subsystem later opens are read and written through the **same**
//! traits: a [`Stream`] over an arbitrary fd shares the identical code path as
//! [`Stdout`].
//!
//! # Not the opener
//!
//! Obtaining a *new* fd (opening a file under a capability, resolving a
//! resource reference) is a capability-bearing operation owned by the
//! filesystem and resource-reference subsystems, not this layer. This module
//! constructs only the four inherited standard streams on its own; any other
//! fd is *handed in* by the owning subsystem's open/resolve call. It therefore
//! exposes no `open`/`resolve` and cannot widen authority.
//!
//! There is deliberately no *owning* stream handle here: [`crate::File`] is
//! the one owning descriptor handle, whatever its backing (a path, a resource
//! reference, a pipe end, a pty end) — the close trap releases any of them —
//! and it implements these same traits. A second owning fd type alongside it
//! would be the duplication this layer exists to prevent. [`Stream`] is the
//! *borrowed* view, for a descriptor whose lifetime someone else owns.
//!
//! # Fail closed, fail loud
//!
//! No path panics or uses `unwrap`/`expect`. A short read or write is a value
//! the provided helpers loop over, and a formatting failure surfaces as
//! [`Error::Fmt`]. A kernel refusal is surfaced as [`Error::Os`] carrying the
//! kernel's own [`Errno`] — never folded into a zero-length read, which would
//! make a revoked capability, a broken pipe, or a faulted buffer
//! indistinguishable from clean end-of-input and let a consumer silently
//! truncate what it read. `Ok(0)` from a read means end-of-input and nothing
//! else.

use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::{Errno, InputMode, STDERR, STDIN, STDINFO, STDOUT};
use tairix_util::secret::{SecretRefusal, WipedBuf};
use tairix_vt::line::{LineEditor, LineFeed};

/// The error type for this layer. Small and fail-closed; `abi-v1` is not
/// frozen, so it is extended in place as real callers need distinctions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// The kernel refused the transfer, carrying the [`Errno`] it refused
    /// with — a descriptor that is not open in the requested direction, a
    /// missing capability, a broken pipe, a faulted buffer, an elapsed read
    /// bound. Surfaced rather than folded into a zero-length read so a
    /// failure can never be mistaken for end-of-input.
    Os(Errno),
    /// A [`Write::write`] reported zero bytes accepted while bytes still
    /// remained to be written, so [`Write::write_all`] cannot make progress.
    /// Reported rather than looped forever (fail closed).
    WriteZero,
    /// A line read by [`BufReader::read_line`] was not valid UTF-8.
    InvalidUtf8,
    /// A [`Read::read_exact`] hit end-of-input before filling the buffer.
    UnexpectedEof,
    /// A [`core::fmt`] formatting implementation returned an error while
    /// rendering into a stream (surfaced instead of panicking).
    Fmt,
}

impl Error {
    /// The kernel [`Errno`] this error carries, or `None` for one this layer
    /// raised on its own bookkeeping ([`WriteZero`](Error::WriteZero),
    /// [`UnexpectedEof`](Error::UnexpectedEof), [`InvalidUtf8`](Error::InvalidUtf8),
    /// [`Fmt`](Error::Fmt)).
    #[must_use]
    pub const fn errno(self) -> Option<Errno> {
        match self {
            Self::Os(errno) => Some(errno),
            _ => None,
        }
    }

    /// This error as a kernel [`Errno`], for an interface that speaks the
    /// kernel's vocabulary rather than this layer's.
    ///
    /// A kernel refusal keeps its own code, so *why* the transfer failed
    /// survives the conversion — that is the whole point of carrying it. A
    /// descriptor that accepts none of a write is a backing that has stopped
    /// taking well-formed work, which is [`Errno::DeviceFault`]. The
    /// conditions this layer raises on its own bookkeeping have no kernel
    /// code and report [`Errno::NotImplemented`] rather than borrowing an
    /// unrelated one that would tell the caller something untrue about the
    /// kernel.
    #[must_use]
    pub const fn as_errno(self) -> Errno {
        match self {
            Self::Os(errno) => errno,
            Self::WriteZero => Errno::DeviceFault,
            Self::InvalidUtf8 | Self::UnexpectedEof | Self::Fmt => Errno::NotImplemented,
        }
    }
}

impl From<Errno> for Error {
    fn from(errno: Errno) -> Self {
        Self::Os(errno)
    }
}

/// The result type for this layer.
pub type Result<T> = core::result::Result<T, Error>;

/// A source of bytes read from a stream descriptor.
///
/// Implementors provide only the primitive [`read`](Read::read); the looping
/// helpers ([`read_exact`](Read::read_exact)) are provided so callers never
/// re-implement the short-read loop.
pub trait Read {
    /// Read some bytes into `buf`, returning how many were read.
    ///
    /// A return of `0` means end-of-input and nothing else; a failure is an
    /// [`Error::Os`] carrying the kernel's own code. A short read (fewer than
    /// `buf.len()`) is normal; the caller loops.
    ///
    /// # Errors
    ///
    /// Whatever the underlying source reports — for a descriptor-backed
    /// source, [`Error::Os`] with the kernel's [`Errno`].
    fn read(&mut self, buf: &mut [u8]) -> Result<usize>;

    /// Read until `buf` is full or the input ends, returning how many bytes
    /// were placed in it.
    ///
    /// **The** short-read loop: [`read_exact`](Read::read_exact) and every
    /// positional file helper are expressed over this one definition, so no
    /// caller re-implements it.
    ///
    /// # Errors
    ///
    /// The first failure the underlying [`read`](Read::read) reports; the
    /// bytes already placed in `buf` are then not reported, so a caller that
    /// needs a partial result reads in smaller steps.
    fn read_fill(&mut self, buf: &mut [u8]) -> Result<usize> {
        let mut done = 0;
        while done < buf.len() {
            let n = self.read(&mut buf[done..])?;
            if n == 0 {
                break;
            }
            // Clamp against the remaining room: a source that over-reports
            // cannot be allowed to run the cursor past the buffer.
            done += n.min(buf.len() - done);
        }
        Ok(done)
    }

    /// Read exactly `buf.len()` bytes, looping over short reads.
    ///
    /// # Errors
    ///
    /// [`Error::UnexpectedEof`] if end-of-input is reached before `buf` is
    /// filled (fail closed, never an infinite loop), or the first failure
    /// [`read_fill`](Read::read_fill) reports.
    fn read_exact(&mut self, buf: &mut [u8]) -> Result<()> {
        if self.read_fill(buf)? == buf.len() {
            Ok(())
        } else {
            Err(Error::UnexpectedEof)
        }
    }
}

/// A sink for bytes written to a stream descriptor.
///
/// Implementors provide only the primitive [`write`](Write::write) (and
/// optionally [`flush`](Write::flush)); the looping [`write_all`](Write::write_all)
/// and the [`write_fmt`](Write::write_fmt) formatting bridge are provided so
/// callers never re-implement the short-write loop.
pub trait Write {
    /// Write some bytes from `buf`, returning how many were accepted.
    ///
    /// A short write (fewer than `buf.len()`) is normal; the caller loops. A
    /// return of `0` with bytes still pending is turned into
    /// [`Error::WriteZero`] by [`write_all`](Write::write_all) rather than
    /// spinning.
    fn write(&mut self, buf: &[u8]) -> Result<usize>;

    /// Flush any buffered bytes to the underlying stream. The unbuffered
    /// streams write straight through, so the default is a no-op.
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }

    /// Write as much of `buf` as the sink accepts, returning how many bytes
    /// it took — stopping early if a write makes no progress, so a stalled
    /// sink never loops forever.
    ///
    /// **The** short-write loop, the counterpart of
    /// [`read_fill`](Read::read_fill): [`write_all`](Write::write_all) and
    /// every positional file helper are expressed over this one definition.
    ///
    /// # Errors
    ///
    /// The first failure the underlying [`write`](Write::write) reports.
    fn write_drain(&mut self, buf: &[u8]) -> Result<usize> {
        let mut done = 0;
        while done < buf.len() {
            let n = self.write(&buf[done..])?;
            if n == 0 {
                break;
            }
            // Clamp against the bytes still pending: a sink that over-reports
            // cannot be allowed to run the cursor past the buffer.
            done += n.min(buf.len() - done);
        }
        Ok(done)
    }

    /// Write all of `buf`, looping over short writes.
    ///
    /// # Errors
    ///
    /// [`Error::WriteZero`] if the stream stops accepting bytes before `buf`
    /// is fully written (fail closed, never an infinite loop), or the first
    /// failure [`write_drain`](Write::write_drain) reports.
    fn write_all(&mut self, buf: &[u8]) -> Result<()> {
        if self.write_drain(buf)? == buf.len() {
            Ok(())
        } else {
            Err(Error::WriteZero)
        }
    }

    /// Write formatted output (`write!` / `writeln!` support).
    ///
    /// # Errors
    ///
    /// [`Error::Fmt`] if a `Display`/`Debug` implementation fails or the
    /// underlying [`write_all`](Write::write_all) does.
    fn write_fmt(&mut self, args: core::fmt::Arguments<'_>) -> Result<()> {
        let mut adapter = FmtAdapter {
            inner: self,
            error: None,
        };
        match core::fmt::write(&mut adapter, args) {
            Ok(()) => Ok(()),
            Err(_) => Err(adapter.error.unwrap_or(Error::Fmt)),
        }
    }
}

/// Bridges [`core::fmt::Write`] onto a [`Write`], capturing the first I/O
/// error so a formatting failure surfaces as a typed [`Error`] rather than the
/// opaque [`core::fmt::Error`].
struct FmtAdapter<'a, W: Write + ?Sized> {
    inner: &'a mut W,
    error: Option<Error>,
}

impl<W: Write + ?Sized> core::fmt::Write for FmtAdapter<'_, W> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        match self.inner.write_all(s.as_bytes()) {
            Ok(()) => Ok(()),
            Err(e) => {
                self.error = Some(e);
                Err(core::fmt::Error)
            }
        }
    }
}

/// An fd-generic, **borrowed** view of a stream descriptor.
///
/// A `Stream` names a descriptor the process already owns (a standard stream,
/// or a file / pipe / tty / resource-reference fd a spawner wired in or a
/// subsystem opened) and moves bytes over the shared `stream_read` /
/// `stream_write` primitives — the identical code path the standard streams
/// use. It does **not** own or close the fd: that is [`crate::File`]'s job,
/// the one owning descriptor handle. Constructing a `Stream` grants no
/// authority: the kernel resolves the fd against the caller's descriptor
/// table on every call and rejects one the process does not hold.
#[derive(Debug, Clone, Copy)]
pub struct Stream {
    fd: u32,
}

impl Stream {
    /// View descriptor `fd` as a stream. Borrowed: the caller (or the
    /// subsystem that opened `fd`) remains responsible for its lifetime.
    #[must_use]
    pub const fn new(fd: u32) -> Self {
        Self { fd }
    }

    /// The descriptor this stream names.
    #[must_use]
    pub const fn fd(self) -> u32 {
        self.fd
    }

    /// Read some bytes into `buf`, waiting at most `timeout_ns` nanoseconds
    /// for input (`0` waits indefinitely, exactly as [`Read::read`] does).
    ///
    /// The bounded companion of [`Read::read`]: a full-screen program parks
    /// on its input and still refreshes a clock or status figure on a
    /// cadence, instead of busy-polling for it.
    ///
    /// # Errors
    ///
    /// [`Error::Os`] with [`Errno::TimedOut`] when the bound elapsed with no
    /// input, or whatever else the kernel refused with — a timed-out refresh
    /// tick is therefore distinguishable from a dead console.
    pub fn read_timeout(&mut self, buf: &mut [u8], timeout_ns: u64) -> Result<usize> {
        crate::stream_read_result(self.fd, buf, timeout_ns).map_err(Error::Os)
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        self.read_timeout(buf, 0)
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        crate::stream_write_result(self.fd, buf).map_err(Error::Os)
    }
}

/// Standard input (fd 0): the program's primary text input.
#[derive(Debug, Clone, Copy, Default)]
pub struct Stdin;

/// Standard output (fd 1): the program's primary data output.
#[derive(Debug, Clone, Copy, Default)]
pub struct Stdout;

/// Standard error (fd 2): errors, warnings, and diagnostics.
#[derive(Debug, Clone, Copy, Default)]
pub struct Stderr;

/// The standard information stream (fd 3): optional, ignorable structured
/// advisory metadata. Writes are best-effort and must never affect
/// correctness, so its [`Write`] never reports a short write or an error.
#[derive(Debug, Clone, Copy, Default)]
pub struct StdInfo;

impl Stdin {
    /// Standard input as a [`Stream`], for the descriptor-level operations
    /// the [`Read`] trait does not carry.
    #[must_use]
    pub const fn stream(self) -> Stream {
        Stream::new(STDIN)
    }

    /// Read some bytes from standard input, waiting at most `timeout_ns`
    /// nanoseconds — see [`Stream::read_timeout`].
    ///
    /// # Errors
    ///
    /// [`Error::Os`] with [`Errno::TimedOut`] when the bound elapsed with no
    /// input, or whatever else the kernel refused with.
    pub fn read_timeout(&mut self, buf: &mut [u8], timeout_ns: u64) -> Result<usize> {
        self.stream().read_timeout(buf, timeout_ns)
    }
}

impl Read for Stdin {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        Stream::new(STDIN).read(buf)
    }
}

impl Write for Stdout {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        Stream::new(STDOUT).write(buf)
    }
}

impl Write for Stderr {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        Stream::new(STDERR).write(buf)
    }
}

impl Write for StdInfo {
    /// Emit `buf` to fd 3 best-effort and report it fully consumed regardless
    /// of how many bytes the kernel accepted, or whether it refused at all.
    /// fd 3 is ignorable by contract (there may be no consumer), so it must
    /// never surface a short write that would stall [`Write::write_all`] or
    /// an error a program depends on — the one deliberate exception to this
    /// layer's fail-loud rule.
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        let _ = Stream::new(STDINFO).write(buf);
        Ok(buf.len())
    }
}

/// A refused write keeps the kernel's own reason. An advisory record goes to
/// fd 3, whichever stream carries it.
impl tairix_util::output::Output for Stdout {
    fn write_all(&self, bytes: &[u8]) -> core::result::Result<(), Errno> {
        Write::write_all(&mut Self, bytes).map_err(Error::as_errno)
    }

    fn info(&self, record: &[u8]) {
        let _ = Write::write_all(&mut StdInfo, record);
    }

    /// The kernel attests a size only for a console whose grid it knows, so a
    /// pipe, a file or a byte-stream console is no terminal.
    fn at_terminal(&self) -> bool {
        crate::terminal_size(STDOUT).is_ok()
    }
}

/// As for [`Stdout`].
impl tairix_util::output::Output for Stderr {
    fn write_all(&self, bytes: &[u8]) -> core::result::Result<(), Errno> {
        Write::write_all(&mut Self, bytes).map_err(Error::as_errno)
    }

    fn info(&self, record: &[u8]) {
        let _ = Write::write_all(&mut StdInfo, record);
    }

    fn at_terminal(&self) -> bool {
        crate::terminal_size(STDERR).is_ok()
    }
}

/// Write `line` and a trailing newline to standard error (fd 2), best-effort.
///
/// A tool routes a diagnostic (a usage banner, a failed-query message) here so
/// it never contaminates the standard-output data stream. Shared by every
/// command app's `Run` binary, never re-derived per tool. The line is formatted
/// on the stack and written with its ending in one write when it fits
/// [`DEFAULT_BUF_CAPACITY`], so a line built from many parts costs one syscall,
/// not one a part. Best-effort: a stream that accepts no more bytes ends the
/// write rather than spinning, so the fail-closed result is discarded.
pub fn write_stderr_line(line: impl core::fmt::Display) {
    let mut err: BufWriter<Stderr> = BufWriter::new(Stderr);
    let _ = writeln!(err, "{line}");
    let _ = err.flush();
}

/// Write `line` and a trailing newline to standard output (fd 1), as
/// [`write_stderr_line`] does to standard error.
///
/// # Errors
///
/// The stream's refusal, which a program run for what it prints fails for.
pub fn write_stdout_line(line: impl core::fmt::Display) -> core::result::Result<(), Errno> {
    let mut out: BufWriter<Stdout> = BufWriter::new(Stdout);
    writeln!(out, "{line}")
        .and_then(|()| out.flush())
        .map_err(Error::as_errno)
}

/// How an edited line ended.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum LineEnd {
    /// A line terminator ended it.
    Terminator,
    /// The input ended first.
    EndOfInput,
}

/// Read one line from `input` into `buf` as the read line discipline's buffer
/// half edits it ([`LineEditor`]): erases applied and the terminator not
/// stored, so what is kept is what the console showed. It is read a byte at a
/// time and always through its terminator, so no part of it is left for the
/// next reader to take as a line of its own. Answers the line's length and
/// how it ended.
///
/// # Errors
///
/// [`Errno::LengthOutOfRange`] for a line longer than `buf`, never
/// truncated; the read's own refusal. What was read stays in `buf`.
pub fn read_edited_line(
    input: &mut impl Read,
    buf: &mut [u8],
) -> core::result::Result<(usize, LineEnd), Errno> {
    let mut editor = LineEditor::new();
    let mut len = 0;
    loop {
        let Some(byte) = next_byte(input)? else {
            return Ok((len, LineEnd::EndOfInput));
        };
        match editor.push(buf, &mut len, byte) {
            LineFeed::Pending | LineFeed::Escape => {}
            LineFeed::Complete => return Ok((len, LineEnd::Terminator)),
            LineFeed::TooLong => {
                while let Some(byte) = next_byte(input)? {
                    if byte == tairix_vt::control::CR || byte == tairix_vt::control::LF {
                        break;
                    }
                }
                return Err(Errno::LengthOutOfRange);
            }
        }
    }
}

/// The next byte `input` holds, or `None` at its end.
fn next_byte(input: &mut impl Read) -> core::result::Result<Option<u8>, Errno> {
    let mut byte = [0u8; 1];
    match input.read(&mut byte) {
        Ok(0) => Ok(None),
        Ok(_) => Ok(Some(byte[0])),
        Err(err) => Err(err.as_errno()),
    }
}

/// Read a secret — a password — as one edited line from standard input with
/// the console's echo off, asking with `prompt` on standard error only once
/// echo is off, so nothing typed after it shows is echoed; then end on
/// standard error the line the user's unechoed Return left open. Nothing is
/// read, and no prompt shown, unless echo could be turned off, and a line the
/// input ended before its terminator is refused.
///
/// # Errors
///
/// [`SecretRefusal`]; a refused read leaves `buf` erased.
pub fn read_secret(prompt: &str, buf: &mut [u8]) -> core::result::Result<usize, SecretRefusal> {
    let toggled = crate::set_input_mode(InputMode::Secret);
    if toggled < 0 {
        return Err(SecretRefusal::NoTerminal(Errno::from_syscall(toggled)));
    }
    let _ = Write::write_all(&mut Stderr, prompt.as_bytes());
    let read = read_edited_line(&mut Stdin, buf);
    // Restoring the interactive default cannot expose what was read.
    let _ = crate::set_input_mode(InputMode::Cooked);
    let _ = Write::write_all(&mut Stderr, b"\n");
    let refusal = match read {
        Ok((len, LineEnd::Terminator)) => return Ok(len),
        Ok((_, LineEnd::EndOfInput)) => SecretRefusal::Ended,
        Err(Errno::LengthOutOfRange) => SecretRefusal::TooLong,
        Err(errno) => SecretRefusal::Unread(errno),
    };
    tairix_util::secret::wipe(buf);
    Err(refusal)
}

/// Read a password of at most
/// [`MAX_PASSWORD_LEN`](tairix_abi::account::MAX_PASSWORD_LEN) bytes as
/// [`read_secret`] does, asking with `prompt` on standard error so
/// redirected output carries none of it, into a buffer erased when it drops.
///
/// # Errors
///
/// As [`read_secret`].
pub fn ask_secret(prompt: &str) -> core::result::Result<WipedBuf, SecretRefusal> {
    let most = tairix_abi::account::MAX_PASSWORD_LEN;
    let mut secret = WipedBuf::with_capacity(most).map_err(|_| SecretRefusal::OutOfMemory)?;
    let slot = secret
        .extend_zeroed(most)
        .ok_or(SecretRefusal::OutOfMemory)?;
    let len = read_secret(prompt, slot)?;
    secret.truncate(len);
    Ok(secret)
}

/// Default fixed capacity of a [`BufReader`] / [`BufWriter`] buffer, in bytes.
pub const DEFAULT_BUF_CAPACITY: usize = 4096;

/// A bounded, allocation-free [`core::fmt::Write`] sink over a fixed inline
/// buffer.
///
/// Formatting past the buffer's end truncates at a UTF-8 character boundary
/// rather than allocating, failing, or tearing a scalar, so a caller with a
/// fixed byte budget can format safely where the heap may be unavailable.
/// The runtime's panic handler formats its report through this: a panic may
/// itself be an out-of-memory condition, so that path must never allocate.
pub struct FixedFmtBuf<const CAP: usize> {
    bytes: [u8; CAP],
    len: usize,
}

impl<const CAP: usize> FixedFmtBuf<CAP> {
    /// An empty buffer.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            bytes: [0; CAP],
            len: 0,
        }
    }

    /// The bytes formatted so far (always valid UTF-8).
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }

    /// End the text with a line break, giving up its last character for one
    /// when the buffer is full, so a truncated report still ends its line.
    pub fn end_line(&mut self) {
        if CAP == 0 {
            return;
        }
        if self.len == CAP {
            let last = (0..self.len)
                .rev()
                .find(|&at| self.bytes[at] & 0xC0 != 0x80)
                .unwrap_or(0);
            self.len = last;
        }
        self.bytes[self.len] = b'\n';
        self.len += 1;
    }
}

impl<const CAP: usize> Default for FixedFmtBuf<CAP> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const CAP: usize> core::fmt::Write for FixedFmtBuf<CAP> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let room = CAP.saturating_sub(self.len);
        let take = s.floor_char_boundary(room);
        self.bytes[self.len..self.len + take].copy_from_slice(&s.as_bytes()[..take]);
        self.len += take;
        Ok(())
    }
}

/// A [`Write`] that coalesces many small writes into a single underlying write.
///
/// The buffer is a fixed-capacity inline array (`CAP` bytes, no heap
/// allocation), so a program emitting output byte-by-byte does not issue one
/// syscall per byte. Buffered bytes are flushed when the buffer fills, on an
/// explicit [`flush`](Write::flush), and best-effort on drop. A write larger
/// than the buffer bypasses it and goes straight to the inner stream.
#[derive(Debug)]
pub struct BufWriter<W: Write, const CAP: usize = DEFAULT_BUF_CAPACITY> {
    inner: W,
    buf: [u8; CAP],
    len: usize,
}

impl<W: Write, const CAP: usize> BufWriter<W, CAP> {
    /// Wrap `inner` with a fixed-capacity write buffer.
    pub fn new(inner: W) -> Self {
        Self {
            inner,
            buf: [0; CAP],
            len: 0,
        }
    }

    /// A shared reference to the wrapped stream (does not flush).
    pub fn get_ref(&self) -> &W {
        &self.inner
    }

    /// Write the buffered bytes to the inner stream and empty the buffer.
    fn flush_buf(&mut self) -> Result<()> {
        if self.len > 0 {
            self.inner.write_all(&self.buf[..self.len])?;
            self.len = 0;
        }
        Ok(())
    }
}

impl<W: Write, const CAP: usize> Write for BufWriter<W, CAP> {
    fn write(&mut self, data: &[u8]) -> Result<usize> {
        if self.len + data.len() > CAP {
            self.flush_buf()?;
        }
        if data.len() >= CAP {
            // Too large to buffer usefully: write straight through so a bulk
            // write is not split across buffer-sized syscalls.
            self.inner.write(data)
        } else {
            let end = self.len + data.len();
            self.buf[self.len..end].copy_from_slice(data);
            self.len = end;
            Ok(data.len())
        }
    }

    fn flush(&mut self) -> Result<()> {
        self.flush_buf()?;
        self.inner.flush()
    }
}

impl<W: Write, const CAP: usize> Drop for BufWriter<W, CAP> {
    fn drop(&mut self) {
        // Best-effort: a program that cares about the outcome calls `flush`
        // explicitly and handles the error. A drop-time failure has nowhere to
        // be reported, so it is dropped rather than panicking (fail closed).
        let _ = self.flush_buf();
    }
}

/// A [`Read`] that buffers the underlying stream so a reader is not one syscall
/// per byte, and offers line-oriented reading for a REPL.
///
/// The buffer is a fixed-capacity inline array (`CAP` bytes, no heap
/// allocation for the buffer itself); [`read_until`](BufReader::read_until) and
/// [`read_line`](BufReader::read_line) accumulate into a caller-provided
/// growable buffer.
#[derive(Debug)]
pub struct BufReader<R: Read, const CAP: usize = DEFAULT_BUF_CAPACITY> {
    inner: R,
    buf: [u8; CAP],
    pos: usize,
    cap: usize,
}

impl<R: Read, const CAP: usize> BufReader<R, CAP> {
    /// Wrap `inner` with a fixed-capacity read buffer.
    pub fn new(inner: R) -> Self {
        Self {
            inner,
            buf: [0; CAP],
            pos: 0,
            cap: 0,
        }
    }

    /// Return the buffered bytes, refilling from the inner stream if empty.
    ///
    /// An empty returned slice means end-of-input.
    fn fill_buf(&mut self) -> Result<&[u8]> {
        if self.pos >= self.cap {
            self.cap = self.inner.read(&mut self.buf)?;
            self.pos = 0;
        }
        Ok(&self.buf[self.pos..self.cap])
    }

    /// Mark `amt` buffered bytes as consumed.
    fn consume(&mut self, amt: usize) {
        self.pos = (self.pos + amt).min(self.cap);
    }

    /// Read bytes up to and including the first `delim` into `out`, returning
    /// the number of bytes appended. Stops early at end-of-input, in which
    /// case the returned count reflects the bytes read before it (and may not
    /// end with `delim`). Returns `0` only at end-of-input with nothing read.
    ///
    /// # Errors
    ///
    /// Propagates a [`Read::read`] error from the inner stream.
    pub fn read_until(&mut self, delim: u8, out: &mut Vec<u8>) -> Result<usize> {
        let mut total = 0;
        loop {
            let (done, used) = {
                let available = self.fill_buf()?;
                if available.is_empty() {
                    return Ok(total);
                }
                if let Some(i) = available.iter().position(|&b| b == delim) {
                    out.extend_from_slice(&available[..=i]);
                    (true, i + 1)
                } else {
                    out.extend_from_slice(available);
                    (false, available.len())
                }
            };
            self.consume(used);
            total += used;
            if done {
                return Ok(total);
            }
        }
    }

    /// Read one `\n`-terminated line into `out`, returning the number of bytes
    /// appended (including the newline). Returns `0` at end-of-input.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidUtf8`] if the line is not valid UTF-8, or a
    /// [`Read::read`] error from the inner stream.
    pub fn read_line(&mut self, out: &mut String) -> Result<usize> {
        let mut bytes = Vec::new();
        let n = self.read_until(b'\n', &mut bytes)?;
        match core::str::from_utf8(&bytes) {
            Ok(text) => {
                out.push_str(text);
                Ok(n)
            }
            Err(_) => Err(Error::InvalidUtf8),
        }
    }

    /// Consume the reader, yielding an iterator over its `\n`-separated lines.
    ///
    /// Each yielded line has its trailing `\n` (and a preceding `\r`, if any)
    /// stripped. Iteration ends at end-of-input; a read or decode error is
    /// yielded once as an [`Err`] item.
    pub fn lines(self) -> Lines<R, CAP> {
        Lines { reader: self }
    }
}

impl<R: Read, const CAP: usize> Read for BufReader<R, CAP> {
    fn read(&mut self, out: &mut [u8]) -> Result<usize> {
        let available = self.fill_buf()?;
        let n = available.len().min(out.len());
        out[..n].copy_from_slice(&available[..n]);
        self.consume(n);
        Ok(n)
    }
}

/// Iterator over the lines of a [`BufReader`], created by
/// [`BufReader::lines`].
#[derive(Debug)]
pub struct Lines<R: Read, const CAP: usize = DEFAULT_BUF_CAPACITY> {
    reader: BufReader<R, CAP>,
}

impl<R: Read, const CAP: usize> Iterator for Lines<R, CAP> {
    type Item = Result<String>;

    fn next(&mut self) -> Option<Self::Item> {
        let mut line = String::new();
        match self.reader.read_line(&mut line) {
            Ok(0) => None,
            Ok(_) => {
                if line.ends_with('\n') {
                    line.pop();
                    if line.ends_with('\r') {
                        line.pop();
                    }
                }
                Some(Ok(line))
            }
            Err(e) => Some(Err(e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::fmt;
    use tairix_abi_trap::seam;
    use tairix_abi_trap::seam::refusal;

    /// A [`Write`] that records everything written but accepts at most `max`
    /// bytes per call, so the short-write loop in [`Write::write_all`] is
    /// exercised. `max == 0` models a stalled sink (drives [`Error::WriteZero`]).
    struct ChunkWriter {
        data: Vec<u8>,
        max: usize,
    }

    impl ChunkWriter {
        fn new(max: usize) -> Self {
            Self {
                data: Vec::new(),
                max,
            }
        }
    }

    impl Write for ChunkWriter {
        fn write(&mut self, buf: &[u8]) -> Result<usize> {
            let n = buf.len().min(self.max);
            self.data.extend_from_slice(&buf[..n]);
            Ok(n)
        }
    }

    /// A [`Read`] that yields at most `max` bytes per call, so the short-read
    /// loop in [`Read::read_exact`] and the accumulation in
    /// [`BufReader::read_until`] are exercised.
    struct ChunkReader {
        data: Vec<u8>,
        pos: usize,
        max: usize,
    }

    impl ChunkReader {
        fn new(data: &[u8], max: usize) -> Self {
            Self {
                data: data.to_vec(),
                pos: 0,
                max,
            }
        }
    }

    impl Read for ChunkReader {
        fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
            let remaining = &self.data[self.pos..];
            let n = remaining.len().min(buf.len()).min(self.max);
            buf[..n].copy_from_slice(&remaining[..n]);
            self.pos += n;
            Ok(n)
        }
    }

    /// A [`Write`] that records into a caller-visible shared buffer, so a
    /// `BufWriter`'s drop-time flush can be observed after the writer it owns
    /// has itself been dropped.
    struct SharedWriter {
        data: alloc::rc::Rc<core::cell::RefCell<Vec<u8>>>,
    }

    impl Write for SharedWriter {
        fn write(&mut self, buf: &[u8]) -> Result<usize> {
            self.data.borrow_mut().extend_from_slice(buf);
            Ok(buf.len())
        }
    }

    /// A `Display` that always fails, to prove a formatting error surfaces as
    /// [`Error::Fmt`] rather than a panic.
    struct FailingDisplay;

    impl fmt::Display for FailingDisplay {
        fn fmt(&self, _f: &mut fmt::Formatter<'_>) -> fmt::Result {
            Err(fmt::Error)
        }
    }

    /// A [`Read`] that refuses every read with `errno`.
    struct RefusingReader(Errno);

    impl Read for RefusingReader {
        fn read(&mut self, _buf: &mut [u8]) -> Result<usize> {
            Err(Error::Os(self.0))
        }
    }

    #[test]
    fn an_edited_line_keeps_what_the_console_showed() {
        let mut input = ChunkReader::new(b"abc\x08d\x1b[3~e\x7f\x7fx\rnext", 8);
        let mut buf = [0xAAu8; 8];
        assert_eq!(
            read_edited_line(&mut input, &mut buf),
            Ok((2, LineEnd::Terminator))
        );
        assert_eq!(&buf[..2], b"ax");
        assert_eq!(buf[2], 0, "an erased byte is not kept");
        assert_eq!(input.pos, 14, "nothing past the line is taken");

        let mut input = ChunkReader::new(b"ab\n", 8);
        assert_eq!(
            read_edited_line(&mut input, &mut buf),
            Ok((2, LineEnd::Terminator))
        );
    }

    #[test]
    fn an_edited_line_the_input_ended_says_so() {
        let mut buf = [0u8; 8];
        let mut input = ChunkReader::new(b"ab", 8);
        assert_eq!(
            read_edited_line(&mut input, &mut buf),
            Ok((2, LineEnd::EndOfInput))
        );
        let mut input = ChunkReader::new(b"", 8);
        assert_eq!(
            read_edited_line(&mut input, &mut buf),
            Ok((0, LineEnd::EndOfInput))
        );
    }

    #[test]
    fn an_edited_line_longer_than_its_buffer_is_refused_never_cut() {
        let mut buf = [0u8; 3];
        let mut input = ChunkReader::new(b"abc\n", 8);
        assert_eq!(
            read_edited_line(&mut input, &mut buf),
            Ok((3, LineEnd::Terminator)),
            "a line that fills the buffer exactly fits"
        );
        let mut input = ChunkReader::new(b"abc\x08d\n", 8);
        assert_eq!(
            read_edited_line(&mut input, &mut buf),
            Ok((3, LineEnd::Terminator)),
            "an erase makes room"
        );
        assert_eq!(&buf, b"abd");
        let mut input = ChunkReader::new(b"abcdefg\rok\n", 8);
        assert_eq!(
            read_edited_line(&mut input, &mut buf),
            Err(Errno::LengthOutOfRange)
        );
        assert_eq!(input.pos, 8, "read through its terminator, and no further");
        assert_eq!(
            read_edited_line(&mut input, &mut buf),
            Ok((2, LineEnd::Terminator)),
            "nothing of it is left to read as a line of its own"
        );
        assert_eq!(&buf[..2], b"ok");
        let mut input = ChunkReader::new(b"abcdefg", 8);
        assert_eq!(
            read_edited_line(&mut input, &mut buf),
            Err(Errno::LengthOutOfRange),
            "the input ending inside it still refuses it"
        );
    }

    #[test]
    fn an_edited_line_surfaces_the_read_refusal() {
        let mut buf = [0u8; 4];
        assert_eq!(
            read_edited_line(&mut RefusingReader(Errno::PermissionDenied), &mut buf),
            Err(Errno::PermissionDenied)
        );
    }

    fn input_mode(mode: InputMode) -> u64 {
        u64::from(mode.as_u32())
    }

    #[test]
    fn a_secret_is_never_read_unless_echo_is_off() {
        seam::arm_script(&[refusal(Errno::PermissionDenied)], 0);
        let mut buf = [0u8; 4];
        assert_eq!(
            read_secret("", &mut buf),
            Err(SecretRefusal::NoTerminal(Errno::PermissionDenied))
        );
        let calls = seam::calls();
        assert_eq!(calls.len(), 1, "nothing is read: {calls:?}");
        assert_eq!(calls[0].0, crate::NUM_STREAM_INPUT_MODE);
        assert_eq!(calls[0].1[0], u64::from(STDIN));
        assert_eq!(calls[0].1[1], input_mode(InputMode::Secret));
    }

    /// The traps a secret read issues after its last read: echo restored,
    /// then the unechoed line ended on standard error.
    fn assert_console_restored(calls: &[seam::Trap]) {
        let [.., restore, newline] = calls else {
            panic!("too few traps: {calls:?}");
        };
        assert_eq!(restore.0, crate::NUM_STREAM_INPUT_MODE);
        assert_eq!(restore.1[1], input_mode(InputMode::Cooked));
        assert_eq!(newline.0, crate::NUM_STREAM_WRITE);
        assert_eq!(newline.1[0], u64::from(STDERR));
        assert_eq!(newline.1[2], 1);
    }

    #[test]
    fn a_secret_the_input_ended_is_refused_and_erased() {
        // Two bytes are read, then the input ends before any Return.
        seam::arm_script(&[0, 1, 1, 0, 0, 1], 0);
        let mut buf = [0xAAu8; 4];
        assert_eq!(read_secret("", &mut buf), Err(SecretRefusal::Ended));
        assert_eq!(buf, [0; 4]);
        let calls = seam::calls();
        assert_eq!(calls.len(), 6, "{calls:?}");
        assert_eq!(calls[0].1[1], input_mode(InputMode::Secret));
        assert!(
            calls[1..4]
                .iter()
                .all(|(number, args)| *number == crate::NUM_STREAM_READ
                    && args[0] == u64::from(STDIN))
        );
        assert_console_restored(&calls);
    }

    #[test]
    fn a_refused_secret_read_still_restores_the_console() {
        seam::arm_script(&[0, refusal(Errno::PermissionDenied), 0, 1], 0);
        let mut buf = [0xAAu8; 4];
        assert_eq!(
            read_secret("", &mut buf),
            Err(SecretRefusal::Unread(Errno::PermissionDenied))
        );
        assert_eq!(buf, [0; 4]);
        let calls = seam::calls();
        assert_eq!(calls.len(), 4, "{calls:?}");
        assert_console_restored(&calls);
    }

    #[test]
    fn a_secret_longer_than_its_buffer_is_refused_and_erased() {
        seam::arm_script(&[0, 1, 1, 1, 0, 1], 0);
        let mut buf = [0xAAu8; 2];
        assert_eq!(read_secret("", &mut buf), Err(SecretRefusal::TooLong));
        assert_eq!(buf, [0; 2]);
        assert_console_restored(&seam::calls());
    }

    #[test]
    fn no_secret_is_asked_for_where_echo_cannot_go_off() {
        seam::arm_script(&[refusal(Errno::PermissionDenied)], 0);
        assert_eq!(
            ask_secret("Password: ").map(|secret| secret.len()),
            Err(SecretRefusal::NoTerminal(Errno::PermissionDenied))
        );
        let calls = seam::calls();
        assert_eq!(
            calls.len(),
            1,
            "no prompt for a secret never read: {calls:?}"
        );
        assert_eq!(calls[0].0, crate::NUM_STREAM_INPUT_MODE);
    }

    #[test]
    fn the_prompt_shows_on_standard_error_once_echo_is_off() {
        let prompt = "Password: ";
        seam::arm_script(&[0, prompt.len() as u64, 0, 0, 1], 0);
        assert_eq!(
            ask_secret(prompt).map(|secret| secret.len()),
            Err(SecretRefusal::Ended)
        );
        let calls = seam::calls();
        assert_eq!(calls[0].0, crate::NUM_STREAM_INPUT_MODE);
        assert_eq!(calls[0].1[1], input_mode(InputMode::Secret));
        assert_eq!(calls[1].0, crate::NUM_STREAM_WRITE);
        assert_eq!(calls[1].1[0], u64::from(STDERR));
        assert_eq!(calls[1].1[2], prompt.len() as u64);
    }

    #[test]
    fn write_all_loops_over_short_writes_to_full_length() {
        let mut w = ChunkWriter::new(3);
        w.write_all(b"hello world").expect("write_all completes");
        assert_eq!(w.data, b"hello world");
    }

    #[test]
    fn write_all_fails_closed_when_the_sink_stalls() {
        let mut w = ChunkWriter::new(0);
        assert_eq!(w.write_all(b"x"), Err(Error::WriteZero));
    }

    #[test]
    fn read_exact_loops_over_short_reads() {
        let mut r = ChunkReader::new(b"abcd", 2);
        let mut buf = [0u8; 4];
        r.read_exact(&mut buf).expect("read_exact fills the buffer");
        assert_eq!(&buf, b"abcd");
    }

    #[test]
    fn read_exact_reports_unexpected_eof() {
        let mut r = ChunkReader::new(b"ab", 2);
        let mut buf = [0u8; 4];
        assert_eq!(r.read_exact(&mut buf), Err(Error::UnexpectedEof));
    }

    #[test]
    fn write_fmt_renders_formatted_output() {
        let mut w = ChunkWriter::new(usize::MAX);
        write!(w, "{}+{}={}", 2, 2, 4).expect("formatting succeeds");
        assert_eq!(w.data, b"2+2=4");
    }

    #[test]
    fn write_fmt_surfaces_a_formatting_error_as_fmt() {
        let mut w = ChunkWriter::new(usize::MAX);
        let failing = FailingDisplay;
        assert_eq!(write!(w, "{failing}"), Err(Error::Fmt));
    }

    #[test]
    fn bufwriter_coalesces_until_flush() {
        let mut bw = BufWriter::<_, 8>::new(ChunkWriter::new(usize::MAX));
        bw.write_all(b"abc").expect("buffered");
        bw.write_all(b"de").expect("buffered");
        assert!(bw.get_ref().data.is_empty(), "nothing reaches the sink yet");
        bw.flush().expect("flush drains the buffer");
        assert_eq!(bw.get_ref().data, b"abcde");
    }

    #[test]
    fn bufwriter_flushes_when_a_write_would_overflow_the_buffer() {
        let mut bw = BufWriter::<_, 4>::new(ChunkWriter::new(usize::MAX));
        bw.write_all(b"abc").expect("buffered below capacity");
        assert!(bw.get_ref().data.is_empty());
        bw.write_all(b"de")
            .expect("overflow flushes the buffer then buffers");
        assert_eq!(bw.get_ref().data, b"abc");
        bw.flush().expect("flush");
        assert_eq!(bw.get_ref().data, b"abcde");
    }

    #[test]
    fn bufwriter_passes_an_oversized_write_through_untorn() {
        let mut bw = BufWriter::<_, 4>::new(ChunkWriter::new(usize::MAX));
        bw.write_all(b"abcdef").expect("bulk write");
        assert_eq!(bw.get_ref().data, b"abcdef");
    }

    #[test]
    fn bufwriter_flushes_on_drop() {
        let sink = alloc::rc::Rc::new(core::cell::RefCell::new(Vec::new()));
        {
            let mut bw = BufWriter::<_, 16>::new(SharedWriter { data: sink.clone() });
            bw.write_all(b"tail").expect("buffered");
            // No explicit flush: Drop must drain the buffer.
        }
        assert_eq!(*sink.borrow(), b"tail");
    }

    #[test]
    fn bufreader_read_line_accumulates_across_short_reads() {
        let mut r = BufReader::<_, 4>::new(ChunkReader::new(b"line1\nline2\n", 3));
        let mut line = String::new();
        assert_eq!(r.read_line(&mut line).expect("first line"), 6);
        assert_eq!(line, "line1\n");
        line.clear();
        assert_eq!(r.read_line(&mut line).expect("second line"), 6);
        assert_eq!(line, "line2\n");
        line.clear();
        assert_eq!(r.read_line(&mut line).expect("eof"), 0);
        assert!(line.is_empty());
    }

    #[test]
    fn bufreader_lines_strips_terminators() {
        let r = BufReader::<_, 4>::new(ChunkReader::new(b"a\r\nb\nc", 8));
        let lines: Vec<String> = r.lines().map(|l| l.expect("line")).collect();
        assert_eq!(lines, ["a", "b", "c"]);
    }

    #[test]
    fn bufreader_read_line_rejects_invalid_utf8() {
        let mut r = BufReader::<_, 8>::new(ChunkReader::new(b"\xff\n", 8));
        let mut line = String::new();
        assert_eq!(r.read_line(&mut line), Err(Error::InvalidUtf8));
    }

    /// A line to standard output goes whole in one call, its ending with it, and a stream
    /// that takes none of it is told of.
    #[test]
    fn a_line_printed_goes_whole_or_says_why() {
        seam::arm_script(&[6, refusal(Errno::NoSpace)], 0);
        assert_eq!(write_stdout_line(format_args!("{}{}", "hel", "lo")), Ok(()));
        let (number, args) = seam::last_call().expect("one trap");
        assert_eq!(number, crate::NUM_STREAM_WRITE);
        assert_eq!((args[0], args[2]), (STDOUT.into(), 6));
        assert_eq!(write_stdout_line("more"), Err(Errno::NoSpace));
    }

    #[test]
    fn stdout_and_a_plain_stream_share_one_write_path() {
        // Standard output marshals STREAM_WRITE with fd 1.
        seam::arm(6);
        assert_eq!(Stdout.write(b"hello\n").expect("write"), 6);
        let (number, args) = seam::last_call().expect("one trap");
        assert_eq!(number, crate::NUM_STREAM_WRITE);
        assert_eq!(args[0], u64::from(STDOUT));

        // A `Stream` over an arbitrary fd takes the identical path with its fd.
        seam::arm(4);
        assert_eq!(Stream::new(7).write(b"data").expect("write"), 4);
        let (number, args) = seam::last_call().expect("one trap");
        assert_eq!(number, crate::NUM_STREAM_WRITE);
        assert_eq!(args[0], 7);
    }

    #[test]
    fn a_stderr_line_is_one_write() {
        seam::arm(1 << 16);
        write_stderr_line("app: a reason");
        let calls = seam::calls();
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert_eq!(calls[0].0, crate::NUM_STREAM_WRITE);
        assert_eq!(calls[0].1[0], u64::from(STDERR));
        assert_eq!(calls[0].1[2], 14);
    }

    #[test]
    fn a_formatted_stderr_line_is_one_write() {
        seam::arm(1 << 16);
        write_stderr_line(format_args!(
            "{}: {}{}",
            "app",
            "a",
            char::REPLACEMENT_CHARACTER
        ));
        let calls = seam::calls();
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert_eq!(calls[0].1[2], 10);
    }

    #[test]
    fn standard_output_is_a_terminal_only_when_the_kernel_attests_one() {
        seam::arm(refusal(Errno::NotImplemented));
        assert!(!tairix_util::output::Output::at_terminal(&Stdout));
        let (number, args) = seam::last_call().expect("one trap");
        assert_eq!(number, crate::NUM_TERMINAL_SIZE);
        assert_eq!(args[0], u64::from(STDOUT));
    }

    #[test]
    fn stderr_marshals_fd_two() {
        seam::arm(3);
        assert_eq!(Stderr.write(b"err").expect("write"), 3);
        let (number, args) = seam::last_call().expect("one trap");
        assert_eq!(number, crate::NUM_STREAM_WRITE);
        assert_eq!(args[0], u64::from(STDERR));
    }

    #[test]
    fn write_all_reports_a_refusal_by_its_kernel_code_not_write_zero() {
        // Regression test: a refused write (`-errno`, e.g. a missing
        // `CAP_CONSOLE_WRITE`) reaches the caller as that code. Reporting
        // `WriteZero` would say "the sink stopped accepting bytes" for what
        // is really "you were not allowed to write at all", and the raw
        // negative register must never become a huge count that slices out
        // of bounds — which once turned a panic report into a panic storm.
        let neg = refusal(Errno::PermissionDenied);
        seam::arm(neg);
        assert_eq!(
            Stderr.write_all(b"report"),
            Err(Error::Os(Errno::PermissionDenied))
        );

        // A sink that genuinely accepts nothing — no refusal, just no room —
        // is the case `WriteZero` names.
        seam::arm(0);
        assert_eq!(Stderr.write_all(b"report"), Err(Error::WriteZero));

        // A positive count larger than the written buffer (a buggy or
        // cross-delivered kernel count) is clamped to the buffer length, so
        // the loop completes instead of panicking.
        seam::arm(93);
        Stderr
            .write_all(b"tail")
            .expect("a clamped over-count completes the write loop");
    }

    #[test]
    fn a_read_refusal_is_never_mistaken_for_end_of_input() {
        // The defect this layer exists to prevent: a consumer looping on
        // `read` until it returns zero would treat a revoked capability or a
        // faulted buffer as a complete, clean input and silently truncate
        // what it processed.
        let neg = refusal(Errno::NotFound);
        seam::arm(neg);
        let mut buf = [0u8; 8];
        assert_eq!(Stdin.read(&mut buf), Err(Error::Os(Errno::NotFound)));
        assert_eq!(
            Stdin.read_exact(&mut buf),
            Err(Error::Os(Errno::NotFound)),
            "the fill loop propagates the refusal rather than reporting a short read"
        );

        // A genuine end-of-input is still an honest zero, and `read_exact`
        // still calls that out as an unexpected end.
        seam::arm(0);
        assert_eq!(Stdin.read(&mut buf), Ok(0));
        assert_eq!(Stdin.read_exact(&mut buf), Err(Error::UnexpectedEof));
    }

    #[test]
    fn read_fill_and_write_drain_report_the_partial_transfer() {
        // The two loops every other helper is built on: they stop at the end
        // of input / a stalled sink and report how much moved, rather than
        // erroring — that is what lets the positional file helpers reuse them.
        seam::arm(0);
        let mut buf = [0u8; 4];
        assert_eq!(Stdin.read_fill(&mut buf), Ok(0));
        assert_eq!(Stdout.write_drain(b"data"), Ok(0));

        // A source that fills the buffer in one step needs no second call.
        seam::arm(4);
        assert_eq!(Stdin.read_fill(&mut buf), Ok(4));
        assert_eq!(Stdout.write_drain(b"data"), Ok(4));
    }

    #[test]
    fn a_bounded_read_marshals_its_timeout_and_surfaces_the_elapsed_bound() {
        seam::arm(2);
        let mut buf = [0u8; 8];
        assert_eq!(Stdin.read_timeout(&mut buf, 1_000), Ok(2));
        let (number, args) = seam::last_call().expect("one trap");
        assert_eq!(number, crate::NUM_STREAM_READ);
        assert_eq!(args[0], u64::from(STDIN));
        assert_eq!(args[3], 1_000);

        // An elapsed bound is distinguishable from a dead console.
        let neg = refusal(Errno::TimedOut);
        seam::arm(neg);
        assert_eq!(
            Stdin.read_timeout(&mut buf, 1_000),
            Err(Error::Os(Errno::TimedOut))
        );
    }

    #[test]
    fn an_ordinary_descriptor_takes_the_identical_trap_path_as_stdout() {
        // One vocabulary: a `Stream` over a file / pipe / pty descriptor
        // issues the same trap, with the same shape, as the standard streams.
        seam::arm(3);
        assert_eq!(Stream::new(11).write(b"abc"), Ok(3));
        let (number, args) = seam::last_call().expect("one trap");
        assert_eq!(number, crate::NUM_STREAM_WRITE);
        assert_eq!(args[0], 11);

        seam::arm(3);
        let mut buf = [0u8; 3];
        assert_eq!(Stream::new(11).read(&mut buf), Ok(3));
        let (number, args) = seam::last_call().expect("one trap");
        assert_eq!(number, crate::NUM_STREAM_READ);
        assert_eq!(args[0], 11);
    }

    #[test]
    fn stdin_reads_through_the_shared_read_path() {
        seam::arm(3);
        let mut buf = [0u8; 8];
        assert_eq!(Stdin.read(&mut buf).expect("read"), 3);
        let (number, args) = seam::last_call().expect("one trap");
        assert_eq!(number, crate::NUM_STREAM_READ);
        assert_eq!(args[0], u64::from(STDIN));
    }

    #[test]
    fn stdinfo_is_best_effort_and_never_a_short_write() {
        // The kernel accepts zero bytes (no consumer attached), yet the write
        // reports the buffer fully consumed so `write_all` never stalls.
        seam::arm(0);
        assert_eq!(StdInfo.write(b"info").expect("write"), 4);
        StdInfo
            .write_all(b"advisory")
            .expect("write_all never stalls on fd 3");
        let (number, args) = seam::last_call().expect("one trap");
        assert_eq!(number, crate::NUM_STREAM_WRITE);
        assert_eq!(args[0], u64::from(STDINFO));
    }

    #[test]
    fn an_engines_refused_write_keeps_the_kernels_reason() {
        use tairix_util::output::Output;
        let streams: [(&dyn Output, u32); 2] = [(&Stdout, STDOUT), (&Stderr, STDERR)];
        for (stream, fd) in streams {
            seam::arm(refusal(Errno::BrokenPipe));
            assert_eq!(stream.write_all(b"row\n"), Err(Errno::BrokenPipe));
            let (number, args) = seam::last_call().expect("one trap");
            assert_eq!((number, args[0]), (crate::NUM_STREAM_WRITE, u64::from(fd)));

            seam::arm(0);
            assert_eq!(
                stream.write_all(b"row\n"),
                Err(Errno::DeviceFault),
                "a stream that takes nothing has stopped taking work"
            );

            seam::arm(4);
            assert_eq!(stream.write_all(b"row\n"), Ok(()));
        }
    }

    #[test]
    fn an_engines_advisory_record_goes_to_fd_3_from_either_stream_and_never_fails() {
        use tairix_util::output::Output;
        let streams: [&dyn Output; 2] = [&Stdout, &Stderr];
        for stream in streams {
            seam::arm(refusal(Errno::NotFound));
            stream.info(b"{}\n");
            let (number, args) = seam::last_call().expect("one trap");
            assert_eq!(
                (number, args[0]),
                (crate::NUM_STREAM_WRITE, u64::from(STDINFO))
            );
        }
    }

    #[test]
    fn fixed_fmt_buf_formats_within_its_budget() {
        use fmt::Write as _;
        let mut buf = FixedFmtBuf::<32>::new();
        let (message, line) = ("boom", 7);
        write!(buf, "panic: {message} at main.rs:{line}").expect("infallible");
        assert_eq!(buf.as_bytes(), b"panic: boom at main.rs:7");
    }

    #[test]
    fn fixed_fmt_buf_truncates_at_capacity_without_failing() {
        use fmt::Write as _;
        let mut buf = FixedFmtBuf::<8>::new();
        // The overflow is truncated, never an error: the panic path must not
        // turn a long report into a second failure.
        write!(buf, "0123456789").expect("infallible");
        assert_eq!(buf.as_bytes(), b"01234567");
        // A full buffer keeps accepting (and dropping) further writes.
        write!(buf, "more").expect("infallible");
        assert_eq!(buf.as_bytes(), b"01234567");
    }

    #[test]
    fn fixed_fmt_buf_truncates_on_a_character_boundary() {
        use fmt::Write as _;
        // "éé" is four bytes; a 3-byte budget must keep one whole scalar and
        // drop the torn one, so the report stays valid UTF-8.
        let mut buf = FixedFmtBuf::<3>::new();
        write!(buf, "éé").expect("infallible");
        assert_eq!(buf.as_bytes(), "é".as_bytes());
        assert!(core::str::from_utf8(buf.as_bytes()).is_ok());
    }

    /// A report that fills its buffer still ends its line, its last whole
    /// character giving way to the break.
    #[test]
    fn a_full_report_still_ends_its_line() {
        use fmt::Write as _;
        let mut buf = FixedFmtBuf::<4>::new();
        write!(buf, "ab").expect("infallible");
        buf.end_line();
        assert_eq!(buf.as_bytes(), b"ab\n");
        let mut full = FixedFmtBuf::<4>::new();
        write!(full, "abé").expect("infallible");
        full.end_line();
        assert_eq!(
            full.as_bytes(),
            b"ab\n",
            "the whole of the last character goes"
        );
        let mut exact = FixedFmtBuf::<4>::new();
        write!(exact, "abcd").expect("infallible");
        exact.end_line();
        assert_eq!(exact.as_bytes(), b"abc\n");
        assert!(core::str::from_utf8(full.as_bytes()).is_ok());
    }
}
