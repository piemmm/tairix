//! The roles a QEMU vertical's one program image runs in.
//!
//! A vertical registers its program once per role, under the role's registry
//! path and with the role's word as the second argument, and the program
//! dispatches on that word. [`roles!`] declares the roles once for both
//! halves, and refuses to compile two roles sharing a word or a path.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// Whether `a` and `b` hold the same bytes, at compile time.
#[doc(hidden)]
#[must_use]
pub const fn __same(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut at = 0;
    while at < a.len() {
        if a[at] != b[at] {
            return false;
        }
        at += 1;
    }
    true
}

/// An enum of a program's roles, each `Variant = "word" at "/registry/path"`,
/// with `ALL`, `word`, `path` and `of_word`.
///
/// ```
/// tairix_test_roles::roles! {
///     /// What the fixture runs as.
///     pub enum Role {
///         /// Starts the others.
///         Parent = "parent" at "/bin/fx-parent",
///         /// Does the work.
///         Worker = "worker" at "/bin/fx-worker",
///     }
/// }
///
/// assert_eq!(Role::of_word(b"worker"), Some(Role::Worker));
/// assert_eq!(Role::Parent.path(), "/bin/fx-parent");
/// assert_eq!(Role::ALL, &[Role::Parent, Role::Worker]);
/// ```
///
/// Two roles sharing a word do not compile:
///
/// ```compile_fail,E0080
/// tairix_test_roles::roles! {
///     enum Role {
///         Parent = "run" at "/bin/fx-parent",
///         Worker = "run" at "/bin/fx-worker",
///     }
/// }
/// ```
///
/// Nor do two sharing a path:
///
/// ```compile_fail,E0080
/// tairix_test_roles::roles! {
///     enum Role {
///         Parent = "parent" at "/bin/fx",
///         Worker = "worker" at "/bin/fx",
///     }
/// }
/// ```
#[macro_export]
macro_rules! roles {
    (
        $(#[$meta:meta])*
        $vis:vis enum $name:ident {
            $(
                $(#[$variant_meta:meta])*
                $variant:ident = $word:literal at $path:literal
            ),+ $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        $vis enum $name {
            $( $(#[$variant_meta])* $variant, )+
        }

        impl $name {
            /// Every role.
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            /// The word that selects the role: the second of its argument
            /// vector.
            #[must_use]
            pub const fn word(self) -> &'static [u8] {
                match self {
                    $( Self::$variant => $word.as_bytes(), )+
                }
            }

            /// The registry path the role is spawned by.
            #[must_use]
            pub const fn path(self) -> &'static str {
                match self {
                    $( Self::$variant => $path, )+
                }
            }

            /// The role `word` selects.
            #[must_use]
            pub fn of_word(word: &[u8]) -> ::core::option::Option<Self> {
                Self::ALL.iter().copied().find(|role| role.word() == word)
            }
        }

        const _: () = {
            let roles = $name::ALL;
            let mut at = 0;
            while at < roles.len() {
                let mut later = at + 1;
                while later < roles.len() {
                    ::core::assert!(
                        !$crate::__same(roles[at].word(), roles[later].word()),
                        "two roles share a word"
                    );
                    ::core::assert!(
                        !$crate::__same(roles[at].path().as_bytes(), roles[later].path().as_bytes()),
                        "two roles share a registry path"
                    );
                    later += 1;
                }
                at += 1;
            }
        };
    };
}

#[cfg(test)]
mod tests {
    use super::__same;

    crate::roles! {
        enum Role {
            First = "first" at "/bin/t-first",
            Second = "second" at "/bin/t-second",
        }
    }

    #[test]
    fn a_role_is_selected_by_its_own_word_and_nothing_else() {
        for &role in Role::ALL {
            assert_eq!(Role::of_word(role.word()), Some(role));
        }
        assert_eq!(Role::of_word(b"third"), None);
        assert_eq!(Role::of_word(b""), None);
        assert_eq!(Role::Second.path(), "/bin/t-second");
    }

    #[test]
    fn bytes_compare_by_length_then_content() {
        assert!(__same(b"ab", b"ab"));
        assert!(!__same(b"ab", b"abc"));
        assert!(!__same(b"ab", b"ac"));
        assert!(__same(b"", b""));
    }
}
