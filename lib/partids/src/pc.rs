//! The PC's legacy parts, which the firmware's tables leave implicit and the
//! port describes under their device-tree names.

identities! {
    /// The CMOS real-time clock behind I/O ports `0x70`–`0x71`.
    CMOS_RTC_COMPATIBLE = b"motorola,mc146818";
}

/// The ports of I/O space the CMOS clock's index/data pair occupies: what the
/// port grants, and the least its driver can address the chip through.
pub const CMOS_RTC_PORTS: u16 = 2;
