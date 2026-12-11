//! NT status codes (MS-ERREF §2.3): what a server answers a request with.

/// An NT status.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct NtStatus(u32);

impl NtStatus {
    /// The request succeeded.
    pub const SUCCESS: Self = Self(0x0000_0000);
    /// An interim response: the final one follows asynchronously.
    pub const PENDING: Self = Self(0x0000_0103);
    /// A watch ended because its directory's open was closed.
    pub const NOTIFY_CLEANUP: Self = Self(0x0000_010b);
    /// A change notification overflowed: re-read the whole directory.
    pub const NOTIFY_ENUM_DIR: Self = Self(0x0000_010c);
    /// Success, with more data than the response held.
    pub const BUFFER_OVERFLOW: Self = Self(0x8000_0005);
    /// A directory enumeration has no more entries.
    pub const NO_MORE_FILES: Self = Self(0x8000_0006);
    /// The request failed: a lease acknowledged when no break of it waits.
    pub const UNSUCCESSFUL: Self = Self(0xc000_0001);
    /// The buffer is too small for the class's fixed part.
    pub const INFO_LENGTH_MISMATCH: Self = Self(0xc000_0004);
    /// Authentication needs another round.
    pub const MORE_PROCESSING_REQUIRED: Self = Self(0xc000_0016);
    /// The request is not implemented.
    pub const NOT_IMPLEMENTED: Self = Self(0xc000_0002);
    /// The information class is not one the server knows.
    pub const INVALID_INFO_CLASS: Self = Self(0xc000_0003);
    /// The handle is not open.
    pub const INVALID_HANDLE: Self = Self(0xc000_0008);
    /// A parameter is invalid.
    pub const INVALID_PARAMETER: Self = Self(0xc000_000d);
    /// No such file.
    pub const NO_SUCH_FILE: Self = Self(0xc000_000f);
    /// The device does not perform this request.
    pub const INVALID_DEVICE_REQUEST: Self = Self(0xc000_0010);
    /// A read started at or past the end of the file.
    pub const END_OF_FILE: Self = Self(0xc000_0011);
    /// Access is denied.
    pub const ACCESS_DENIED: Self = Self(0xc000_0022);
    /// The buffer is too small for what is asked; its size is named.
    pub const BUFFER_TOO_SMALL: Self = Self(0xc000_0023);
    /// The object is of another type than the request needs.
    pub const OBJECT_TYPE_MISMATCH: Self = Self(0xc000_0024);
    /// The name is not valid on the server.
    pub const OBJECT_NAME_INVALID: Self = Self(0xc000_0033);
    /// The named object does not exist.
    pub const OBJECT_NAME_NOT_FOUND: Self = Self(0xc000_0034);
    /// The named object already exists.
    pub const OBJECT_NAME_COLLISION: Self = Self(0xc000_0035);
    /// A directory in the path does not exist.
    pub const OBJECT_PATH_NOT_FOUND: Self = Self(0xc000_003a);
    /// The path's syntax is bad.
    pub const OBJECT_PATH_SYNTAX_BAD: Self = Self(0xc000_003b);
    /// Another open's sharing mode excludes this one.
    pub const SHARING_VIOLATION: Self = Self(0xc000_0043);
    /// A byte-range lock conflicts.
    pub const FILE_LOCK_CONFLICT: Self = Self(0xc000_0054);
    /// A lock that may not wait conflicts with one held.
    pub const LOCK_NOT_GRANTED: Self = Self(0xc000_0055);
    /// The file is being deleted.
    pub const DELETE_PENDING: Self = Self(0xc000_0056);
    /// The request needs a right no client is given.
    pub const PRIVILEGE_NOT_HELD: Self = Self(0xc000_0061);
    /// No such user.
    pub const NO_SUCH_USER: Self = Self(0xc000_0064);
    /// The password is wrong.
    pub const WRONG_PASSWORD: Self = Self(0xc000_006a);
    /// The user name or password is wrong.
    pub const LOGON_FAILURE: Self = Self(0xc000_006d);
    /// An account restriction refused the logon.
    pub const ACCOUNT_RESTRICTION: Self = Self(0xc000_006e);
    /// The account may not sign in at this hour.
    pub const INVALID_LOGON_HOURS: Self = Self(0xc000_006f);
    /// The account may not sign in from this workstation.
    pub const INVALID_WORKSTATION: Self = Self(0xc000_0070);
    /// The password has expired.
    pub const PASSWORD_EXPIRED: Self = Self(0xc000_0071);
    /// The account is disabled.
    pub const ACCOUNT_DISABLED: Self = Self(0xc000_0072);
    /// An unlock names a range this open did not lock.
    pub const RANGE_NOT_LOCKED: Self = Self(0xc000_007e);
    /// The disk is full.
    pub const DISK_FULL: Self = Self(0xc000_007f);
    /// The server lacks the resources to complete the request.
    pub const INSUFFICIENT_RESOURCES: Self = Self(0xc000_009a);
    /// The medium is write-protected.
    pub const MEDIA_WRITE_PROTECTED: Self = Self(0xc000_00a2);
    /// The request timed out on the server.
    pub const IO_TIMEOUT: Self = Self(0xc000_00b5);
    /// A directory was named where a file is needed.
    pub const FILE_IS_A_DIRECTORY: Self = Self(0xc000_00ba);
    /// The request is not supported.
    pub const NOT_SUPPORTED: Self = Self(0xc000_00bb);
    /// The share was deleted while connected.
    pub const NETWORK_NAME_DELETED: Self = Self(0xc000_00c9);
    /// The account may not use the share.
    pub const NETWORK_ACCESS_DENIED: Self = Self(0xc000_00ca);
    /// No share by that name.
    pub const BAD_NETWORK_NAME: Self = Self(0xc000_00cc);
    /// The server takes no more of this kind of request.
    pub const REQUEST_NOT_ACCEPTED: Self = Self(0xc000_00d0);
    /// A rename crosses devices.
    pub const NOT_SAME_DEVICE: Self = Self(0xc000_00d4);
    /// A read of a pipe with nothing written to it.
    pub const PIPE_EMPTY: Self = Self(0xc000_00d9);
    /// A break acknowledgement answers no break.
    pub const INVALID_OPLOCK_PROTOCOL: Self = Self(0xc000_00e3);
    /// The directory is not empty.
    pub const DIRECTORY_NOT_EMPTY: Self = Self(0xc000_0101);
    /// A file was named where a directory is needed.
    pub const NOT_A_DIRECTORY: Self = Self(0xc000_0103);
    /// The name is too long.
    pub const NAME_TOO_LONG: Self = Self(0xc000_0106);
    /// The session holds as many opens as it may.
    pub const TOO_MANY_OPENED_FILES: Self = Self(0xc000_011f);
    /// The request was cancelled.
    pub const CANCELLED: Self = Self(0xc000_0120);
    /// The file cannot be deleted.
    pub const CANNOT_DELETE: Self = Self(0xc000_0121);
    /// The handle was closed.
    pub const FILE_CLOSED: Self = Self(0xc000_0128);
    /// The client's clock is too far from the domain controller's.
    pub const TIME_DIFFERENCE_AT_DC: Self = Self(0xc000_0133);
    /// The storage beneath failed.
    pub const IO_DEVICE_ERROR: Self = Self(0xc000_0185);
    /// The account has expired.
    pub const ACCOUNT_EXPIRED: Self = Self(0xc000_0193);
    /// A DFS request to a server that serves no DFS.
    pub const FS_DRIVER_REQUIRED: Self = Self(0xc000_019c);
    /// A lock's range runs past the end of the offsets.
    pub const INVALID_LOCK_RANGE: Self = Self(0xc000_01a1);
    /// The session was deleted on the server.
    pub const USER_SESSION_DELETED: Self = Self(0xc000_0203);
    /// The server lacks the resources for another session.
    pub const INSUFF_SERVER_RESOURCES: Self = Self(0xc000_0205);
    /// A file has as many names as its format allows.
    pub const TOO_MANY_LINKS: Self = Self(0xc000_0265);
    /// The password must be changed before the account signs in.
    pub const PASSWORD_MUST_CHANGE: Self = Self(0xc000_0224);
    /// The object was not found.
    pub const NOT_FOUND: Self = Self(0xc000_0225);
    /// The account is locked out.
    pub const ACCOUNT_LOCKED_OUT: Self = Self(0xc000_0234);
    /// The path is served by another server: a DFS referral is needed.
    pub const PATH_NOT_COVERED: Self = Self(0xc000_0257);
    /// The object is not a reparse point.
    pub const NOT_A_REPARSE_POINT: Self = Self(0xc000_0275);
    /// The session's credentials have expired.
    pub const NETWORK_SESSION_EXPIRED: Self = Self(0xc000_035c);

    /// The status of raw code `code`.
    #[must_use]
    pub const fn from_code(code: u32) -> Self {
        Self(code)
    }

    /// The raw code.
    #[must_use]
    pub const fn code(self) -> u32 {
        self.0
    }

    /// Whether the severity is an error (`0b11`), as opposed to success,
    /// information or a warning.
    #[must_use]
    pub const fn is_error(self) -> bool {
        self.0 >> 30 == 0b11
    }
}
