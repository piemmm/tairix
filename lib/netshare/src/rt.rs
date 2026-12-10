//! The production transport — the network-share service's endpoint, called
//! through the kernel — and the sign-in a program makes on its terminal.
//!
//! This module is compiled only for a freestanding userland program that
//! opts into the `program` feature.

use tairix_abi::netshare_ipc::NETSHARE_ENDPOINT;
use tairix_abi::{Errno, OpenFlags};
use tairix_util::secret::{SecretRefusal, WipedBuf};

use alloc::string::String;

use tairix_procinfo::{self_account, CallError, IpcTransport};

use crate::credentials::{
    admissible, CredentialsError, CredentialsFileError, SignInSeam, CREDENTIALS_FILE_MAX,
};
use crate::Transport;

/// The network-share service's endpoint, called directly.
pub struct RtTransport;

impl Transport for RtTransport {
    fn call(&mut self, request: &[u8], reply: &mut [u8]) -> Result<usize, Errno> {
        tairix_rt::ipc_call(NETSHARE_ENDPOINT, request, reply).map_err(Errno::from_syscall)
    }
}

/// The sign-in a program makes on the terminal it was started on: the
/// credentials file read from the filesystem, the caller's own account read
/// from the account directory, and the password asked for with echo off.
pub struct RtSignIn;

impl SignInSeam for RtSignIn {
    fn credentials_file(&self, path: &str) -> Result<WipedBuf, CredentialsFileError> {
        read_credentials_file(path)
    }

    fn own_name(&self) -> Result<Option<String>, Errno> {
        let own = self_account(&IpcTransport).map_err(CallError::errno)?;
        Ok(own.and_then(|record| {
            core::str::from_utf8(record.name_bytes())
                .ok()
                .map(String::from)
        }))
    }

    fn password(&self, prompt: &str) -> Result<WipedBuf, SecretRefusal> {
        tairix_rt::io::ask_secret(prompt)
    }
}

/// The credentials file `path` names, read for the caller the kernel attests
/// into a buffer erased when it drops. The file is judged as it was opened, so
/// it cannot be swapped for another between the check and the read.
///
/// # Errors
///
/// [`CredentialsFileError::Unattested`] for a caller the kernel would not
/// attest; [`CredentialsFileError::Io`] for its refusal to open, examine or
/// read the file; [`CredentialsFileError::Refused`] for a file [`admissible`]
/// refuses, or one longer than [`CREDENTIALS_FILE_MAX`].
fn read_credentials_file(path: &str) -> Result<WipedBuf, CredentialsFileError> {
    let uid = tairix_rt::self_origin()
        .map_err(|raw| CredentialsFileError::Unattested(Errno::from_syscall(raw)))?
        .uid();
    let io = |raw: i64| CredentialsFileError::Io(Errno::from_syscall(raw));
    let file = tairix_rt::File::open(path.as_bytes(), OpenFlags::READ).map_err(io)?;
    admissible(&file.stat().map_err(io)?, uid).map_err(CredentialsFileError::Refused)?;
    let room = CREDENTIALS_FILE_MAX + 1;
    let mut text =
        WipedBuf::with_capacity(room).map_err(|_| CredentialsFileError::Io(Errno::OutOfMemory))?;
    let slot = text
        .extend_zeroed(room)
        .ok_or(CredentialsFileError::Io(Errno::OutOfMemory))?;
    let read = file.read_at(0, slot).map_err(io)?;
    if read > CREDENTIALS_FILE_MAX {
        return Err(CredentialsFileError::Refused(CredentialsError::TooLong));
    }
    text.truncate(read);
    Ok(text)
}
