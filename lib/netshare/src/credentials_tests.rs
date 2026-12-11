use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::RefCell;

use tairix_abi::driver::filesystem::NodeTimes;
use tairix_abi::fs::{FileId, FileKind, FileStat};
use tairix_abi::secret::Secret;
use tairix_abi::Errno;
use tairix_util::secret::{SecretRefusal, WipedBuf};

use super::{
    account, admissible, filed_password, parse, sign_in, split_account, AccountError, Asked,
    CredentialsError, CredentialsFileError, FileCredentials, SignInError, SignInSeam,
    CREDENTIALS_FILE_MAX,
};

const OWNER: u32 = 1000;

fn stat(kind: FileKind, mode: u32, uid: u32) -> FileStat {
    FileStat {
        kind,
        acl: false,
        nlink: 1,
        size: 0,
        allocated: 0,
        mode,
        uid,
        gid: uid,
        id: FileId::NONE,
        times: NodeTimes::default(),
        content_gen: 0,
    }
}

fn exposed<'a>(filed: &FileCredentials<'a>) -> Option<&'a str> {
    filed.password.map(Secret::expose)
}

#[test]
fn only_a_file_of_the_callers_own_no_one_else_may_reach_is_read() {
    assert_eq!(
        admissible(&stat(FileKind::Regular, 0o600, OWNER), OWNER),
        Ok(())
    );
    assert_eq!(
        admissible(&stat(FileKind::Regular, 0o400, OWNER), OWNER),
        Ok(())
    );
    for mode in [0o640, 0o604, 0o620, 0o602, 0o610, 0o601, 0o666, 0o777] {
        assert_eq!(
            admissible(&stat(FileKind::Regular, mode, OWNER), OWNER),
            Err(CredentialsError::Exposed),
            "{mode:o}"
        );
    }
    assert_eq!(
        admissible(&stat(FileKind::Regular, 0o600, OWNER + 1), OWNER),
        Err(CredentialsError::Exposed),
        "another's file, however private"
    );
    let listed = FileStat {
        acl: true,
        ..stat(FileKind::Regular, 0o600, OWNER)
    };
    assert_eq!(
        admissible(&listed, OWNER),
        Err(CredentialsError::Exposed),
        "an access-control list may open what its mode keeps"
    );
    for kind in [FileKind::Directory, FileKind::Symlink] {
        assert_eq!(
            admissible(&stat(kind, 0o600, OWNER), OWNER),
            Err(CredentialsError::NotAFile)
        );
    }
}

#[test]
fn a_credentials_file_names_its_account_and_password() {
    let filed = parse(b"username=ada\ndomain=OFFICE\npassword=s3cret\n").expect("file");
    assert_eq!(filed.user, Some("ada"));
    assert_eq!(filed.domain, Some("OFFICE"));
    assert_eq!(exposed(&filed), Some("s3cret"));

    let filed = parse(b"# kept by ada\r\n\r\n  Username = ada \r\n\tpassword\t=\tpass word\r\n")
        .expect("Samba's spacing, CRLF lines, a comment and a blank line");
    assert_eq!(filed.user, Some("ada"), "a key in any case");
    assert_eq!(filed.domain, None);
    assert_eq!(exposed(&filed), Some("pass word"));
    for spaced in [
        &b"password=word \n"[..],
        b"password=word\t\r\n",
        b"password =  word\n",
        b"password=\t\tword\n",
    ] {
        assert_eq!(
            parse(spaced).map(|filed| exposed(&filed).map(str::len)),
            Err(CredentialsError::PasswordSpaced(1)),
            "a password with space around it is never cut or kept on a guess"
        );
    }
    let filed = parse(b"password= word").expect("one space after = separates");
    assert_eq!(exposed(&filed), Some("word"));

    let filed = parse(b"password=a=b#c").expect("only the first = divides");
    assert_eq!(exposed(&filed), Some("a=b#c"));

    let filed = parse(b"username=OFFICE\\ada").expect("a DOMAIN\\user");
    assert_eq!(filed.user, Some("OFFICE\\ada"));

    assert_eq!(parse(b""), Ok(FileCredentials::default()));
    let filed = parse(b"password=").expect("an empty password is one");
    assert_eq!(exposed(&filed), Some(""));
}

/// A password past what any sign-in carries refuses the file by its line,
/// rather than reaching the service and coming back as a bad host or share.
#[test]
fn an_over_long_password_refuses_the_file_by_its_line() {
    use tairix_abi::account::MAX_PASSWORD_LEN;
    let longest = alloc::format!("username=ada\npassword={}\n", "p".repeat(MAX_PASSWORD_LEN));
    let filed = parse(longest.as_bytes()).expect("the longest password is taken");
    assert_eq!(exposed(&filed).map(str::len), Some(MAX_PASSWORD_LEN));
    let longer = alloc::format!(
        "username=ada\npassword={}\n",
        "p".repeat(MAX_PASSWORD_LEN + 1)
    );
    assert_eq!(
        parse(longer.as_bytes()).map(|filed| exposed(&filed).map(str::len)),
        Err(CredentialsError::PasswordTooLong(2))
    );
}

#[test]
fn a_line_out_of_shape_refuses_the_whole_file_by_its_number() {
    assert_eq!(
        parse(b"username=ada\npassword"),
        Err(CredentialsError::Line(2))
    );
    assert_eq!(parse(b"\n\nuser=ada"), Err(CredentialsError::Line(3)));
    assert_eq!(parse(b"=ada"), Err(CredentialsError::Line(1)));
    assert_eq!(
        parse(b"password=one\npassword=two"),
        Err(CredentialsError::Line(2)),
        "a key named twice"
    );
    assert_eq!(
        parse(b"domain=A\r\n# a\r\ndomain=A"),
        Err(CredentialsError::Line(3))
    );
    assert_eq!(parse(b"username=ada\xff"), Err(CredentialsError::NotText));
}

#[test]
fn a_refused_file_is_reported_without_its_text() {
    let refused = parse(b"password=hunter2 oops\nsecret").expect_err("refused");
    let said = refused.to_string();
    assert!(said.contains("line 2"), "{said}");
    assert!(
        !said.contains("hunter2") && !said.contains("secret"),
        "{said}"
    );
    assert!(CredentialsError::TooLong
        .to_string()
        .contains(&format!("{CREDENTIALS_FILE_MAX}")));
    assert!(CredentialsError::Exposed.to_string().contains("0600"));
}

#[test]
fn an_account_is_split_where_windows_writes_its_domain() {
    assert_eq!(split_account("ada"), (None, "ada"));
    assert_eq!(split_account("OFFICE\\ada"), (Some("OFFICE"), "ada"));
    assert_eq!(split_account("OFFICE/ada"), (Some("OFFICE"), "ada"));
    assert_eq!(split_account("\\ada"), (Some(""), "ada"));
    assert_eq!(split_account("A\\b\\c"), (Some("A"), "b\\c"));
}

#[test]
fn the_user_named_wins_then_the_files_then_the_callers_own() {
    let filed = FileCredentials {
        user: Some("filed"),
        domain: Some("FILED"),
        password: None,
    };
    let none = FileCredentials::default();
    assert_eq!(
        account(Some("ada"), None, &filed, Some("own")),
        Ok(("ada", "FILED"))
    );
    assert_eq!(
        account(None, None, &filed, Some("own")),
        Ok(("filed", "FILED"))
    );
    assert_eq!(account(None, None, &none, Some("own")), Ok(("own", "")));
    assert_eq!(account(None, None, &none, None), Err(AccountError::NoUser));
}

#[test]
fn the_domain_named_wins_then_the_accounts_then_the_files() {
    let filed = FileCredentials {
        user: None,
        domain: Some("FILED"),
        password: None,
    };
    assert_eq!(
        account(Some("ada"), Some("ASKED"), &filed, None),
        Ok(("ada", "ASKED"))
    );
    assert_eq!(
        account(Some("OFFICE\\ada"), None, &filed, None),
        Ok(("ada", "OFFICE"))
    );
    assert_eq!(
        account(Some("OFFICE\\ada"), Some("office"), &filed, None),
        Ok(("ada", "office")),
        "one domain, however it is cased"
    );
    assert_eq!(
        account(Some("OFFICE\\ada"), Some("HOME"), &filed, None),
        Err(AccountError::Domains)
    );
    let named_in_file = FileCredentials {
        user: Some("OFFICE\\ada"),
        domain: Some("FILED"),
        password: None,
    };
    assert_eq!(
        account(None, None, &named_in_file, None),
        Ok(("ada", "OFFICE")),
        "the account's own domain before the file's domain line"
    );
}

#[test]
fn the_files_password_is_offered_only_for_the_files_own_account() {
    let filed = FileCredentials {
        user: Some("OFFICE\\bob"),
        domain: None,
        password: Some(Secret::new("filed")),
    };
    let offered = |account| filed_password(&filed, account).map(Secret::expose);
    assert_eq!(offered(("bob", "OFFICE")), Some("filed"));
    assert_eq!(
        offered(("BOB", "office")),
        Some("filed"),
        "the same account, however it is cased"
    );
    assert_eq!(
        offered(("bob", "")),
        Some("filed"),
        "its user, the domain left unstated"
    );
    assert_eq!(
        offered(("bob", "HOME")),
        None,
        "its user in another domain is another account"
    );
    assert_eq!(
        offered(("carol", "OFFICE")),
        None,
        "never another account's"
    );
    let anyone = FileCredentials {
        user: None,
        ..filed
    };
    assert_eq!(
        filed_password(&anyone, ("carol", "")).map(Secret::expose),
        Some("filed"),
        "a file naming no account offers its password for the one named"
    );
    assert_eq!(
        filed_password(&FileCredentials::default(), ("bob", "")),
        None
    );
}

#[test]
fn a_file_stating_only_a_domain_offers_its_password_in_that_domain_alone() {
    let filed = FileCredentials {
        user: None,
        domain: Some("CORP"),
        password: Some(Secret::new("filed")),
    };
    let offered = |account| filed_password(&filed, account).map(Secret::expose);
    assert_eq!(offered(("alice", "corp")), Some("filed"));
    assert_eq!(
        offered(("alice", "")),
        Some("filed"),
        "the sign-in stating no domain"
    );
    assert_eq!(
        offered(("alice", "EVIL")),
        None,
        "another domain's account is another account"
    );
}

#[test]
fn a_username_holding_a_password_refuses_the_file() {
    assert_eq!(
        parse(b"\nusername=ada%hunter2\n"),
        Err(CredentialsError::PasswordInName(2))
    );
    let said = CredentialsError::PasswordInName(2).to_string();
    assert!(
        said.contains("line 2") && !said.contains("hunter2"),
        "{said}"
    );
}

/// A program's sign-in: the file it holds, its own account name, and what
/// its terminal answers, each seen asked for.
struct Seam {
    file: Result<Vec<u8>, CredentialsFileError>,
    own: Result<Option<String>, Errno>,
    typed: Result<Vec<u8>, SecretRefusal>,
    asked: RefCell<Vec<String>>,
}

impl Seam {
    fn typing(typed: &[u8]) -> Self {
        Self {
            file: Err(CredentialsFileError::Io(Errno::NotFound)),
            own: Ok(Some(String::from("ada"))),
            typed: Ok(typed.to_vec()),
            asked: RefCell::new(Vec::new()),
        }
    }

    fn filing(file: &[u8]) -> Self {
        Self {
            file: Ok(file.to_vec()),
            ..Self::typing(b"typed")
        }
    }
}

impl SignInSeam for Seam {
    fn credentials_file(&self, path: &str) -> Result<WipedBuf, CredentialsFileError> {
        self.asked.borrow_mut().push(format!("file {path}"));
        self.file.clone().map(WipedBuf::new)
    }

    fn own_name(&self) -> Result<Option<String>, Errno> {
        self.asked.borrow_mut().push(String::from("own name"));
        self.own.clone()
    }

    fn password(&self, prompt: &str) -> Result<WipedBuf, SecretRefusal> {
        self.asked.borrow_mut().push(format!("prompt {prompt}"));
        self.typed.clone().map(WipedBuf::new)
    }
}

/// What `sign_in` hands a request for each of `places`, owned for the test
/// to look at.
fn signed_for(
    seam: &Seam,
    asked: &Asked<'_>,
    places: &[&str],
) -> Result<Vec<(String, String, String)>, SignInError> {
    sign_in(seam, asked, |signer| {
        places
            .iter()
            .map(|place| {
                signer.credentials(place).map(|credentials| {
                    (
                        String::from(credentials.user),
                        String::from(credentials.domain),
                        String::from(credentials.password.expose()),
                    )
                })
            })
            .collect()
    })
}

/// What `sign_in` hands its one request.
fn signed(seam: &Seam, asked: &Asked<'_>) -> Result<(String, String, String), SignInError> {
    signed_for(seam, asked, &["//office/photos"]).map(|mut each| each.remove(0))
}

fn owned(user: &str, domain: &str, password: &str) -> (String, String, String) {
    (
        String::from(user),
        String::from(domain),
        String::from(password),
    )
}

#[test]
fn a_sign_in_asks_the_callers_own_account_and_a_password_for_it() {
    let seam = Seam::typing(b"typed");
    assert_eq!(
        signed(&seam, &Asked::default()),
        Ok(owned("ada", "", "typed"))
    );
    assert_eq!(
        *seam.asked.borrow(),
        ["own name", "prompt Password for ada on //office/photos: "]
    );
}

#[test]
fn a_credentials_file_signs_in_its_own_account_without_a_prompt() {
    let seam = Seam::filing(b"username=OFFICE\\bob\npassword=filed\n");
    let asked = Asked {
        file: Some("/Users/ada/.smb"),
        ..Asked::default()
    };
    assert_eq!(signed(&seam, &asked), Ok(owned("bob", "OFFICE", "filed")));
    assert_eq!(
        *seam.asked.borrow(),
        ["file /Users/ada/.smb"],
        "no own name and no prompt"
    );
    let seam = Seam::filing(b"username=bob\npassword=filed\n");
    let elsewhere = Asked {
        user: Some("carol"),
        ..asked
    };
    assert_eq!(
        signed(&seam, &elsewhere),
        Ok(owned("carol", "", "typed")),
        "another account named is asked its own password"
    );
    let seam = Seam::filing(b"username=bob\ndomain=OFFICE\npassword=filed\n");
    let spelled = Asked {
        user: Some("office\\Bob"),
        ..asked
    };
    assert_eq!(
        signed(&seam, &spelled),
        Ok(owned("Bob", "office", "filed")),
        "the file's own account, however the command line spells it"
    );
}

#[test]
fn a_sign_in_that_cannot_be_settled_hands_nothing_on() {
    let file = Asked {
        file: Some("/Users/ada/.smb"),
        ..Asked::default()
    };
    let cases: [(Seam, Asked<'_>, SignInError); 6] = [
        (
            Seam {
                file: Err(CredentialsFileError::Refused(CredentialsError::Exposed)),
                ..Seam::typing(b"typed")
            },
            file,
            SignInError::File {
                file: String::from("/Users/ada/.smb"),
                why: CredentialsFileError::Refused(CredentialsError::Exposed),
            },
        ),
        (
            Seam::filing(b"password\n"),
            file,
            SignInError::File {
                file: String::from("/Users/ada/.smb"),
                why: CredentialsFileError::Refused(CredentialsError::Line(1)),
            },
        ),
        (
            Seam {
                own: Ok(None),
                ..Seam::typing(b"typed")
            },
            Asked::default(),
            SignInError::NoUser,
        ),
        (
            Seam {
                own: Err(Errno::TimedOut),
                ..Seam::typing(b"typed")
            },
            Asked::default(),
            SignInError::Directory(Errno::TimedOut),
        ),
        (
            Seam::typing(b"typed"),
            Asked {
                user: Some("OFFICE\\ada"),
                domain: Some("HOME"),
                file: None,
            },
            SignInError::Domains,
        ),
        (
            Seam {
                typed: Err(SecretRefusal::Ended),
                ..Seam::typing(b"typed")
            },
            Asked::default(),
            SignInError::NoPassword(SecretRefusal::Ended),
        ),
    ];
    for (seam, asked, refused) in cases {
        let mut handed = false;
        let outcome = sign_in(&seam, &asked, |signer| {
            signer.credentials("//office/photos")?;
            handed = true;
            Ok::<(), SignInError>(())
        });
        assert!(!handed, "{refused:?}");
        assert_eq!(outcome, Err(refused));
    }
    assert_eq!(
        signed(&Seam::typing(b"\xff"), &Asked::default()),
        Err(SignInError::NoPassword(SecretRefusal::NotText)),
        "a password that is not text"
    );
}

/// An account the protocol would refuse is refused before any password is
/// asked for, so no one types a secret for nothing.
#[test]
fn an_account_the_protocol_refuses_is_refused_before_any_password() {
    use super::{account, AccountError};
    let filed = FileCredentials::default();
    let long = "a".repeat(tairix_abi::netshare_ipc::ACCOUNT_NAME_MAX + 1);
    for (user, domain) in [
        (Some("OFFICE\\"), None),
        (Some("ada\u{1b}[2J"), None),
        (Some("ada"), Some("DOM\u{7}")),
        (Some(long.as_str()), None),
    ] {
        assert_eq!(
            account(user, domain, &filed, None),
            Err(AccountError::Unusable),
            "{user:?} {domain:?}"
        );
    }
    assert_eq!(account(Some("ada"), None, &filed, None), Ok(("ada", "")));
}

/// Each place a password is typed for is named at its own prompt, so no
/// server is sent a response to a password typed for another; a file's
/// password is read once and offered to every place.
#[test]
fn each_place_is_asked_its_own_password_unless_the_file_holds_one() {
    let seam = Seam::typing(b"typed");
    let places = ["//office/photos", "//home/music"];
    assert_eq!(
        signed_for(&seam, &Asked::default(), &places),
        Ok(alloc::vec![
            owned("ada", "", "typed"),
            owned("ada", "", "typed")
        ])
    );
    assert_eq!(
        *seam.asked.borrow(),
        [
            "own name",
            "prompt Password for ada on //office/photos: ",
            "prompt Password for ada on //home/music: ",
        ]
    );
    let seam = Seam::filing(b"username=bob\npassword=filed\n");
    let asked = Asked {
        file: Some("/Users/ada/.smb"),
        ..Asked::default()
    };
    assert_eq!(
        signed_for(&seam, &asked, &places),
        Ok(alloc::vec![
            owned("bob", "", "filed"),
            owned("bob", "", "filed")
        ])
    );
    assert_eq!(*seam.asked.borrow(), ["file /Users/ada/.smb"]);
}

/// Every share command words a refusal the same way, naming the file and
/// never a password, with no full stop of its own.
#[test]
fn a_sign_in_refusal_is_worded_once() {
    let said = |why: SignInError| why.to_string();
    assert_eq!(
        said(SignInError::File {
            file: String::from("my creds"),
            why: CredentialsFileError::Refused(CredentialsError::Exposed),
        }),
        "credentials file 'my creds': it must be your own, and readable and writable by no \
         one else (mode 0600)"
    );
    assert_eq!(
        said(SignInError::File {
            file: String::from("/Users/ada/.smb"),
            why: CredentialsFileError::Unattested(Errno::PermissionDenied),
        }),
        format!(
            "credentials file /Users/ada/.smb: it could not be checked as yours: {}",
            Errno::PermissionDenied
        )
    );
    for why in [
        SignInError::NoUser,
        SignInError::Domains,
        SignInError::Directory(Errno::TimedOut),
        SignInError::NoPassword(SecretRefusal::Ended),
        SignInError::Unusable,
    ] {
        let said = said(why);
        assert!(!said.is_empty() && !said.ends_with('.'), "{said}");
    }
}
