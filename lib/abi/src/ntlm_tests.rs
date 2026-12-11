extern crate alloc;

use super::{
    NtlmVerified, NtlmVerifyRequest, NTLM_BLOB_MAX, NTLM_DOMAIN_MAX, NTLM_TARGET_MAX,
    NTLM_USER_MAX, NTLM_VERIFIED_MAX, NTLM_VERIFY_REQUEST_MAX,
};
use crate::account::MAX_SUPPLEMENTARY_GIDS;
use crate::Errno;

fn request<'a>(user: &'a [u8], domain: &'a [u8], blob: &'a [u8]) -> NtlmVerifyRequest<'a> {
    NtlmVerifyRequest {
        user,
        domain,
        server_challenge: [1, 2, 3, 4, 5, 6, 7, 8],
        proof: [0x5a; 16],
        blob,
    }
}

#[test]
fn a_request_round_trips_whole() {
    let blob = [0x11u8; 64];
    for domain in [&b""[..], b"D\0O\0M\0"] {
        let original = request(b"a\0d\0a\0", domain, &blob);
        let mut buf = [0u8; NTLM_VERIFY_REQUEST_MAX];
        let len = original.encode(&mut buf).expect("encodes");
        assert_eq!(NtlmVerifyRequest::decode(&buf[..len]), Ok(original));
        assert_eq!(
            NtlmVerifyRequest::decode(&buf[..len - 1]),
            Err(Errno::LengthOutOfRange),
            "a length that is not its own"
        );
    }
}

#[test]
fn a_request_past_any_bound_or_of_half_a_character_is_refused() {
    let long_user = [b'a'; NTLM_USER_MAX + 2];
    let long_domain = [b'd'; NTLM_DOMAIN_MAX + 2];
    let long_blob = [0u8; NTLM_BLOB_MAX + 1];
    let mut buf = [0u8; 2 * NTLM_VERIFY_REQUEST_MAX];
    for bad in [
        request(b"", b"", &[1]),
        request(b"a", b"", &[1]),
        request(&long_user, b"", &[1]),
        request(b"a\0", b"d", &[1]),
        request(b"a\0", &long_domain, &[1]),
        request(b"a\0", b"", &[]),
        request(b"a\0", b"", &long_blob),
    ] {
        assert_eq!(
            bad.encode(&mut buf),
            Err(Errno::LengthOutOfRange),
            "{bad:?}"
        );
    }
    let good = request(b"a\0", b"", &[1]);
    let len = good.encode(&mut buf).expect("encodes");
    let mut wrong = buf;
    wrong[0] ^= 1;
    assert_eq!(
        NtlmVerifyRequest::decode(&wrong[..len]),
        Err(Errno::BadMagic)
    );
    let mut wrong = buf;
    wrong[4] = 2;
    assert_eq!(
        NtlmVerifyRequest::decode(&wrong[..len]),
        Err(Errno::AbiVersionUnsupported)
    );
    let mut odd = buf;
    odd[6] = 1;
    odd[10] = 2;
    assert_eq!(
        NtlmVerifyRequest::decode(&odd[..len]),
        Err(Errno::LengthOutOfRange)
    );
}

#[test]
fn an_answer_round_trips_with_and_without_a_target() {
    for target in [None, Some(&b"c\0i\0f\0s\0/\0h\0"[..])] {
        let original = NtlmVerified::new((1000, 1000, &[100, 101]), [7; 16], target).expect("fits");
        let mut buf = [0u8; NTLM_VERIFIED_MAX];
        let len = original.encode(&mut buf).expect("encodes");
        let decoded = NtlmVerified::decode(&buf[..len]).expect("decodes");
        assert_eq!(decoded, original);
        assert_eq!(decoded.groups(), [100, 101]);
        assert_eq!(decoded.target_name(), target);
        assert_eq!(
            NtlmVerified::decode(&buf[..len - 1]),
            Err(Errno::LengthOutOfRange)
        );
    }
    let shown = alloc::format!(
        "{:?}",
        NtlmVerified::new((1, 1, &[]), [9; 16], None).unwrap()
    );
    assert!(
        !shown.contains('9'),
        "the session key is never shown: {shown}"
    );
}

#[test]
fn an_answer_past_its_bounds_is_refused() {
    let groups = [0u32; MAX_SUPPLEMENTARY_GIDS + 1];
    assert!(NtlmVerified::new((1, 1, &groups), [0; 16], None).is_err());
    let target = [0u8; NTLM_TARGET_MAX + 1];
    assert!(NtlmVerified::new((1, 1, &[]), [0; 16], Some(&target)).is_err());
}
