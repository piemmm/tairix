//! What each of the crate's verticals asks of a record.

use tairix_itest_witness::{field_str, names_bundle};
use tairix_log::Event;
use tairix_test_riscos_qemu_aarch64::BRIDGE_APP_NAME;

/// Whether `event`, an `APP_LOADED`, is the load of the bridge's bundle.
pub fn is_load(event: &Event<'_>) -> bool {
    field_str(event, "bundle").is_some_and(|bundle| {
        names_bundle(
            bundle,
            tairix_abi::SYSTEM_APPLICATION_STORE,
            BRIDGE_APP_NAME,
        )
    })
}
