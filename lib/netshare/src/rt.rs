//! The production transport — the network-share service's endpoint, called
//! through the kernel — and the sign-in a program makes on its terminal.
//!
//! This module is compiled only for a freestanding userland program that
//! opts into the `program` feature.

use tairix_abi::netshare_ipc::NETSHARE_ENDPOINT;
use tairix_abi::Errno;
use tairix_util::secret::{SecretFileRefusal, SecretRefusal, WipedBuf};

use alloc::string::String;

use tairix_procinfo::{self_account, CallError, IpcTransport};

use crate::credentials::{SignInSeam, CREDENTIALS_FILE_MAX};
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
    fn credentials_file(&self, path: &str) -> Result<WipedBuf, SecretFileRefusal> {
        tairix_rt::read_secret_file(path, CREDENTIALS_FILE_MAX)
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
