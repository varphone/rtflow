use super::verify::md5_hex;
use super::*;

fn credentials() -> Credentials {
    Credentials {
        username: "u".into(),
        password: "p".into(),
    }
}

#[test]
fn nonce_status_distinguishes_expired_from_invalid() {
    let manager = DigestNonceManager::new(vec![7u8; 32], Duration::from_secs(30), 64).unwrap();
    let nonce = manager.issue();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    use super::digest::NonceStatus;
    assert_eq!(manager.check(&nonce), NonceStatus::Valid);
    assert_eq!(manager.check_at(&nonce, now + 31), NonceStatus::Expired);
    assert_eq!(manager.check_at("not-a-nonce", now), NonceStatus::Invalid);
}

#[test]
fn basic() {
    let credentials = credentials();
    assert_eq!(basic_authorization(&credentials), "Basic dTpw");
    assert!(verify_basic("Basic dTpw", &credentials));
}

#[test]
fn digest() {
    assert_eq!(md5_hex(""), "d41d8cd98f00b204e9800998ecf8427e");
    let credentials = credentials();
    let header = authorization_from_challenge(
        "Digest realm=\"r\", nonce=\"n\"",
        Method::Options,
        "/x",
        &credentials,
    )
    .unwrap();
    assert!(verify_digest(&header, Method::Options, &credentials, "r").unwrap());
    let bad = Credentials {
        username: "u".into(),
        password: "bad".into(),
    };
    assert!(!verify_digest(&header, Method::Options, &bad, "r").unwrap());
}

#[test]
fn digest_qop_auth() {
    let credentials = credentials();
    let header = authorization_from_challenge(
        "Digest realm=\"r\", nonce=\"n\", qop=\"auth,auth-int\"",
        Method::Describe,
        "rtsp://localhost/x",
        &credentials,
    )
    .unwrap();
    assert!(verify_digest(&header, Method::Describe, &credentials, "r").unwrap());
}

#[test]
fn signed_nonce_expires_and_detects_tampering() {
    let manager = DigestNonceManager::new(
        b"0123456789abcdef0123456789abcdef".to_vec(),
        Duration::from_secs(30),
        8,
    )
    .unwrap();
    let nonce = manager.issue_at(100);
    assert!(manager.validate_at(&nonce, 100));
    assert!(manager.validate_at(&nonce, 130));
    assert!(!manager.validate_at(&nonce, 131));
    let mut tampered = nonce.into_bytes();
    tampered[20] = if tampered[20] == b'a' { b'b' } else { b'a' };
    assert!(!manager.validate_at(std::str::from_utf8(&tampered).unwrap(), 100));
}

#[test]
fn managed_digest_rejects_replayed_nonce_count() {
    let credentials = credentials();
    let manager = DigestNonceManager::new(
        b"0123456789abcdef0123456789abcdef".to_vec(),
        Duration::from_secs(30),
        8,
    )
    .unwrap();
    let nonce = manager.issue();
    let challenge = format!("Digest realm=\"r\", nonce=\"{nonce}\", algorithm=MD5, qop=\"auth\"");
    let header = authorization_from_challenge(
        &challenge,
        Method::Describe,
        "rtsp://example/live",
        &credentials,
    )
    .unwrap();
    assert!(verify_digest_managed(&header, Method::Describe, &credentials, "r", &manager).unwrap());
    assert!(
        !verify_digest_managed(&header, Method::Describe, &credentials, "r", &manager).unwrap()
    );
}

#[test]
fn credentials_debug_redacts_password() {
    let rendered = format!("{:?}", credentials());
    assert!(rendered.contains("[REDACTED]"));
    assert!(!rendered.contains("password: \"p\""));
}

fn ha1(credentials: &Credentials, realm: &str) -> String {
    md5_hex(&format!(
        "{}:{realm}:{}",
        credentials.username, credentials.password
    ))
}

/// 生成一个 qop=auth 的 Authorization 头（凭据侧只用 HA1，模拟设备账号表）。
fn header_with_ha1(
    ha1: &str,
    realm: &str,
    nonce: &str,
    uri: &str,
    method: &str,
    nc: u32,
) -> String {
    let qop = "auth";
    let cnonce = "c0ffee";
    let nc = format!("{nc:08x}");
    let ha2 = md5_hex(&format!("{method}:{uri}"));
    let response = md5_hex(&format!("{ha1}:{nonce}:{nc}:{cnonce}:{qop}:{ha2}"));
    format!(
        r#"Digest username="u", realm="{realm}", nonce="{nonce}", uri="{uri}", response="{response}", algorithm=MD5, qop={qop}, nc={nc}, cnonce="{cnonce}""#
    )
}

fn test_manager() -> DigestNonceManager {
    DigestNonceManager::new(
        b"0123456789abcdef0123456789abcdef".to_vec(),
        Duration::from_secs(30),
        8,
    )
    .unwrap()
}

#[test]
fn managed_ha1_digest_accepts_the_right_response() {
    let credentials = credentials();
    let manager = test_manager();
    let nonce = manager.issue();
    let header = header_with_ha1(&ha1(&credentials, "r"), "r", &nonce, "/ISAPI/x", "GET", 1);
    assert_eq!(
        verify_digest_managed_ha1(
            &header,
            "GET",
            &ha1(&credentials, "r"),
            "r",
            "/ISAPI/x",
            &manager
        )
        .unwrap(),
        DigestStatus::Valid
    );
    // 换一个 nonce-count 更小的请求（重放/回退）必须拒绝
    let replay = header_with_ha1(&ha1(&credentials, "r"), "r", &nonce, "/ISAPI/x", "GET", 1);
    assert_eq!(
        verify_digest_managed_ha1(
            &replay,
            "GET",
            &ha1(&credentials, "r"),
            "r",
            "/ISAPI/x",
            &manager
        )
        .unwrap(),
        DigestStatus::Invalid,
        "同一 nonce/cnonce 的 nc 不能回退"
    );
}

#[test]
fn managed_ha1_digest_binds_uri_and_realm() {
    let credentials = credentials();
    let manager = test_manager();
    let nonce = manager.issue();
    let header = header_with_ha1(&ha1(&credentials, "r"), "r", &nonce, "/ISAPI/a", "GET", 1);
    // 同一个头挪到别的路径：HA2 不匹配
    assert_eq!(
        verify_digest_managed_ha1(
            &header,
            "GET",
            &ha1(&credentials, "r"),
            "r",
            "/ISAPI/b",
            &manager
        )
        .unwrap(),
        DigestStatus::Invalid
    );
    // realm 不对
    assert_eq!(
        verify_digest_managed_ha1(
            &header,
            "GET",
            &ha1(&credentials, "r"),
            "other",
            "/ISAPI/a",
            &manager
        )
        .unwrap(),
        DigestStatus::Invalid
    );
}

#[test]
fn managed_ha1_digest_reports_stale_nonce() {
    let credentials = credentials();
    let manager = test_manager();
    let nonce = manager.issue_at(super::verify::unix_seconds().saturating_sub(60));
    let header = header_with_ha1(&ha1(&credentials, "r"), "r", &nonce, "/ISAPI/x", "GET", 1);
    assert_eq!(
        verify_digest_managed_ha1(
            &header,
            "GET",
            &ha1(&credentials, "r"),
            "r",
            "/ISAPI/x",
            &manager
        )
        .unwrap(),
        DigestStatus::StaleNonce
    );
}

#[test]
fn digest_nonce_count_advances_with_a_random_cnonce() {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT_USER: AtomicU32 = AtomicU32::new(1);
    let credentials = Credentials {
        username: format!("u{}", NEXT_USER.fetch_add(1, Ordering::Relaxed)),
        password: "p".into(),
    };
    let manager = test_manager();
    let nonce_a = manager.issue();
    let challenge_a =
        format!("Digest realm=\"r\", nonce=\"{nonce_a}\", algorithm=MD5, qop=\"auth\"");
    let first = authorization_from_challenge(
        &challenge_a,
        Method::Describe,
        "rtsp://example/x",
        &credentials,
    )
    .unwrap();
    let second = authorization_from_challenge(
        &challenge_a,
        Method::Describe,
        "rtsp://example/x",
        &credentials,
    )
    .unwrap();
    assert_ne!(first, second);
    // Both headers must be accepted, which requires an increasing nonce count
    // for the same (nonce, user, cnonce).
    assert!(verify_digest_managed(&first, Method::Describe, &credentials, "r", &manager).unwrap());
    assert!(verify_digest_managed(&second, Method::Describe, &credentials, "r", &manager).unwrap());
    let nc = |header: &str| {
        header
            .split("nc=")
            .nth(1)
            .and_then(|rest| rest.split(',').next())
            .unwrap()
            .trim()
            .to_owned()
    };
    assert_eq!(nc(&first), "00000001");
    assert_eq!(nc(&second), "00000002");
    let cnonce = |header: &str| {
        header
            .split("cnonce=\"")
            .nth(1)
            .and_then(|rest| rest.split('"').next())
            .unwrap()
            .to_owned()
    };
    // A new nonce starts a fresh, unpredictable cnonce.
    let nonce_b = manager.issue();
    let challenge_b =
        format!("Digest realm=\"r\", nonce=\"{nonce_b}\", algorithm=MD5, qop=\"auth\"");
    let other = authorization_from_challenge(
        &challenge_b,
        Method::Describe,
        "rtsp://example/x",
        &credentials,
    )
    .unwrap();
    assert_ne!(cnonce(&first), cnonce(&other));
    assert_eq!(nc(&other), "00000001");
    assert!(verify_digest_managed(&other, Method::Describe, &credentials, "r", &manager).unwrap());
}

#[test]
fn managed_digest_authenticator_reports_stale_nonce() {
    let authenticator =
        ManagedDigestAuthenticator::new(credentials(), "r", vec![7u8; 32], Duration::from_secs(30))
            .unwrap();
    let manager = authenticator.nonce_manager();
    let nonce = manager.issue_at(0);
    let challenge = format!("Digest realm=\"r\", nonce=\"{nonce}\", algorithm=MD5, qop=\"auth\"");
    let header = authorization_from_challenge(
        &challenge,
        Method::Options,
        "rtsp://localhost/x",
        &credentials(),
    )
    .unwrap();
    let request = AuthRequest {
        method: Method::Options,
        path: "rtsp://localhost/x",
        peer_addr: "127.0.0.1:1234".parse().unwrap(),
        role: AccessRole::Read,
        authorization: Some(&header),
        token: None,
    };
    match futures::executor::block_on(authenticator.authorize(request)) {
        AuthDecision::DigestChallenge { stale, .. } => assert!(stale),
        other => panic!("expected stale Digest challenge, got {other:?}"),
    }
}
