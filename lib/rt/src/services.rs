//! A client's half of service activation, as [`crate::servicenotice`] is a
//! service's own: having an on-demand service up
//! (`plans/NEW-SERVICEMANAGER.md`).

use tairix_abi::service_control::{
    decode_reply, ServiceActivationOp, ServiceActivationRequest, REPLY_LEN, REQUEST_LEN,
    SERVICE_ACTIVATION_ENDPOINT,
};
use tairix_abi::Errno;

/// Take an interest in the service `name`, starting it where it is not up, and
/// wait until it is ready. The interest keeps the service up, and is this
/// process's until it is let go ([`disconnect`]) or the process ends.
///
/// # Errors
///
/// The manager's refusal: [`Errno::NotFound`] for a service it does not know,
/// [`Errno::PermissionDenied`] for one this process may not use, or why it could
/// not be started. Otherwise the error the call itself failed with.
pub fn connect(name: &str) -> Result<(), Errno> {
    ask(ServiceActivationOp::Connect, name, call_manager)
}

/// Let go of the interest [`connect`] took in the service `name`. One nobody
/// else is interested in stays up for its idle linger.
///
/// # Errors
///
/// As [`connect`].
pub fn disconnect(name: &str) -> Result<(), Errno> {
    ask(ServiceActivationOp::Disconnect, name, call_manager)
}

fn call_manager(request: &[u8], reply: &mut [u8]) -> Result<usize, i64> {
    crate::ipc_call(SERVICE_ACTIVATION_ENDPOINT, request, reply)
}

fn ask(
    op: ServiceActivationOp,
    name: &str,
    call: impl FnOnce(&[u8], &mut [u8]) -> Result<usize, i64>,
) -> Result<(), Errno> {
    let mut request = [0u8; REQUEST_LEN];
    let len = ServiceActivationRequest { op, name }.encode(&mut request)?;
    let mut reply = [0u8; REPLY_LEN];
    let answered = call(&request[..len], &mut reply).map_err(Errno::from_syscall)?;
    decode_reply(&reply[..answered]).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tairix_abi::service_control::{encode_error_reply, encode_reply};
    use tairix_abi::ServiceState;
    use tairix_abi_trap::seam;

    #[test]
    fn an_interest_names_its_service_and_the_managers_answer_is_told() {
        for op in [
            ServiceActivationOp::Connect,
            ServiceActivationOp::Disconnect,
        ] {
            let asked = ServiceActivationRequest { op, name: "fontd" };
            let ready = ask(op, "fontd", |request, reply| {
                assert_eq!(ServiceActivationRequest::decode(request), Ok(asked));
                encode_reply(reply, ServiceState::Running).map_err(|_| 0)
            });
            assert_eq!(ready, Ok(()));
            let refused = ask(op, "fontd", |_, reply| {
                encode_error_reply(reply, Errno::PermissionDenied).map_err(|_| 0)
            });
            assert_eq!(refused, Err(Errno::PermissionDenied));
        }
    }

    #[test]
    fn the_manager_is_asked_and_a_call_that_fails_is_told() {
        for ask in [connect, disconnect] {
            let (_, args) = seam::capture(seam::refusal(Errno::NotFound), || {
                assert_eq!(ask("fontd"), Err(Errno::NotFound));
            });
            assert_eq!(args[0], SERVICE_ACTIVATION_ENDPOINT);
        }
    }
}
