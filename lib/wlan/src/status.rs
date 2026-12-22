//! The 802.11 status and reason codes the engine acts on (802.11-2020
//! Tables 9-49 and 9-50).

/// Status: success.
pub const SUCCESS: u16 = 0;
/// Status: unspecified failure.
pub const UNSPECIFIED_FAILURE: u16 = 1;
/// Status: the challenge failed — SAE's answer to a confirm that does not
/// verify.
pub const CHALLENGE_FAIL: u16 = 15;
/// Status: the PMKID is not one the AP holds.
pub const INVALID_PMKID: u16 = 53;
/// Status: SAE needs the anti-clogging token the frame carries.
pub const ANTI_CLOGGING_TOKEN_REQUIRED: u16 = 76;
/// Status: the SAE group is not supported.
pub const FINITE_CYCLIC_GROUP_NOT_SUPPORTED: u16 = 77;
/// Status (in an SAE commit): hash-to-element is in use.
pub const SAE_HASH_TO_ELEMENT: u16 = 126;

/// Reason: unspecified.
pub const REASON_UNSPECIFIED: u16 = 1;
/// Reason: the station is leaving.
pub const REASON_DEAUTH_LEAVING: u16 = 3;
/// Reason: the 4-way handshake timed out.
pub const REASON_4WAY_TIMEOUT: u16 = 15;
/// Reason: an element in the 4-way handshake differs from the beacon's.
pub const REASON_IE_IN_4WAY_DIFFERS: u16 = 17;
