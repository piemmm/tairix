//! The account system's files on the root volume, named once.

use tairix_abi::driver::filesystem::{NodeKind, NodeSecurity};

/// The record of a file holding a secret of the system's: owner-only and owned
/// by the system user, whose ceiling is empty, so only the kernel's own reader
/// opens it.
pub const SYSTEM_SECRET_FILE: NodeSecurity = NodeSecurity::new(0o600, 0, 0);

/// The record of a system file every principal may read and only the system
/// user writes.
pub const SYSTEM_FILE: NodeSecurity = NodeSecurity::created(NodeKind::RegularFile, 0, 0);

macro_rules! security_files {
    ($($(#[$doc:meta])* $file:ident => $name:literal, $record:expr;)*) => {
        /// One of the account system's files, beneath `/System/Security` on the
        /// root volume: what the image authors, the kernel reads at unlock and
        /// the account engine rewrites.
        #[derive(Copy, Clone, Debug, Eq, PartialEq)]
        pub enum SecurityFile {
            $($(#[$doc])* $file,)*
        }

        impl SecurityFile {
            /// Every file, in the order a commit that narrows the NT-hash
            /// store writes them.
            pub const ALL: &'static [Self] = &[$(Self::$file,)*];

            /// Its name within `/System/Security`.
            #[must_use]
            pub const fn name(self) -> &'static str {
                match self {
                    $(Self::$file => $name,)*
                }
            }

            /// Its absolute path on the root volume.
            #[must_use]
            pub const fn path(self) -> &'static str {
                match self {
                    $(Self::$file => concat!("/System/Security/", $name),)*
                }
            }

            /// The security record it is written with, whoever writes it.
            #[must_use]
            pub const fn record(self) -> NodeSecurity {
                match self {
                    $(Self::$file => $record,)*
                }
            }
        }
    };
}

security_files! {
    /// The NT hashes of the accounts SMB sign-in is on for.
    Ntlm => "Ntlm", SYSTEM_SECRET_FILE;
    /// The user database, its password records among it.
    Users => "Users", SYSTEM_SECRET_FILE;
    /// The group registry, which holds no secret.
    Groups => "Groups", SYSTEM_FILE;
}

#[cfg(test)]
mod tests {
    use super::SecurityFile;

    #[test]
    fn each_file_lies_in_the_security_directory_under_its_own_name() {
        for file in SecurityFile::ALL {
            let (dir, name) = file.path().rsplit_once('/').expect("absolute");
            assert_eq!(dir, "/System/Security");
            assert_eq!(name, file.name());
        }
        assert_eq!(
            SecurityFile::ALL,
            &[
                SecurityFile::Ntlm,
                SecurityFile::Users,
                SecurityFile::Groups
            ],
            "the store first, so a crash mid-commit never leaves it the wider"
        );
    }

    #[test]
    fn a_file_holding_a_secret_is_the_system_users_alone() {
        for file in [SecurityFile::Ntlm, SecurityFile::Users] {
            let record = file.record();
            assert_eq!(
                (record.mode, record.uid, record.gid),
                (0o600, 0, 0),
                "{file:?}"
            );
        }
        let groups = SecurityFile::Groups.record();
        assert_eq!(
            (groups.mode & 0o222, groups.uid),
            (0o200, 0),
            "the system user writes it"
        );
    }
}
