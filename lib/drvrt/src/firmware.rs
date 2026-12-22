//! A driver's firmware, read whole from the kernel's driver store and held
//! to the pin the driver's own crate carries, so a store or image serving
//! any other file is refused (`plans/WIRELESS.md` W18).

use alloc::vec::Vec;

use tairix_abi::driver::firmware::{
    decode_read_reply, FirmwarePin, FirmwareRead, DRIVER_FIRMWARE_ENDPOINT, FIRMWARE_CHUNK_MAX,
    FIRMWARE_FILE_MAX, FIRMWARE_MAX_REPLY, FIRMWARE_MAX_REQUEST,
};
use tairix_abi::{DriverError, Errno};

use crate::host::service_refusal;
use crate::syscalls::GrantSyscalls;

/// Read the firmware file `pin` names, whole: [`RtDriverHost::read_firmware`].
///
/// [`RtDriverHost::read_firmware`]: crate::RtDriverHost::read_firmware
pub(crate) fn read<S: GrantSyscalls>(
    syscalls: &S,
    pin: &FirmwarePin,
) -> Result<Vec<u8>, DriverError> {
    if pin.size == 0 || pin.size > FIRMWARE_FILE_MAX {
        return Err(DriverError::LengthOutOfRange);
    }
    let size = pin.size as usize;
    let mut file = Vec::new();
    file.try_reserve_exact(size)
        .map_err(|_| DriverError::OutOfMemory)?;
    let mut reply = Vec::new();
    reply
        .try_reserve_exact(FIRMWARE_MAX_REPLY)
        .map_err(|_| DriverError::OutOfMemory)?;
    reply.resize(FIRMWARE_MAX_REPLY, 0);
    let mut request = [0u8; FIRMWARE_MAX_REQUEST];
    while file.len() < size {
        let len = (size - file.len()).min(FIRMWARE_CHUNK_MAX as usize);
        let read = FirmwareRead {
            name: pin.name,
            offset: u32::try_from(file.len()).map_err(|_| DriverError::LengthOutOfRange)?,
            len: u32::try_from(len).map_err(|_| DriverError::LengthOutOfRange)?,
        };
        let request_len = read
            .encode(&mut request)
            .map_err(|_| DriverError::BadMagic)?;
        let answer = call(syscalls, &request[..request_len], &mut reply)?;
        let (whole, bytes) = decode_read_reply(answer).map_err(service_refusal)?;
        if whole != pin.size {
            return Err(DriverError::SignatureInvalid);
        }
        if bytes.len() != len {
            return Err(DriverError::BadMagic);
        }
        file.extend_from_slice(bytes);
    }
    if tairix_crypto::sha256(&file) != pin.sha256 {
        return Err(DriverError::SignatureInvalid);
    }
    Ok(file)
}

/// Post one read to the firmware endpoint, answering the reply's bytes.
fn call<'r, S: GrantSyscalls>(
    syscalls: &S,
    request: &[u8],
    reply: &'r mut [u8],
) -> Result<&'r [u8], DriverError> {
    let ret = syscalls.ipc_call(DRIVER_FIRMWARE_ENDPOINT, request, reply);
    match usize::try_from(ret) {
        Ok(len) => Ok(&reply[..len.min(reply.len())]),
        Err(_) => {
            Err(Errno::try_from_syscall(ret).map_or(DriverError::DeviceFault, service_refusal))
        }
    }
}
