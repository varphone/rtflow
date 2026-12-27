use super::*;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// Client-side Digest nonce state.
///
/// Servers may require the nonce count of a (nonce, user) pair to advance for
/// every request and a cnonce that is unpredictable to the server. The
/// previous implementation always sent nc=1 with a cnonce derived from the
/// username/nonce/uri. Keep one bounded process-wide table keyed by
/// (realm, nonce, username): the first request picks a random cnonce, later
/// requests reuse it and increment nc.
struct ClientNonce {
    cnonce: String,
    count: u32,
}

const MAX_CLIENT_NONCES: usize = 64;

type ClientNonceKey = (String, String, String);
type ClientNonceCache = HashMap<ClientNonceKey, ClientNonce>;

fn random_cnonce() -> String {
    let mut bytes = [0u8; 16];
    if getrandom::fill(&mut bytes).is_ok() {
        use std::fmt::Write as _;
        let mut out = String::with_capacity(32);
        for byte in bytes {
            let _ = write!(out, "{byte:02x}");
        }
        out
    } else {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        format!("{nanos:032x}")
    }
}

fn next_client_nonce(realm: &str, nonce: &str, username: &str) -> (String, u32) {
    static CACHE: OnceLock<Mutex<ClientNonceCache>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let key = (realm.to_owned(), nonce.to_owned(), username.to_owned());
    if !guard.contains_key(&key)
        && guard.len() >= MAX_CLIENT_NONCES
        && let Some(oldest) = guard.keys().next().cloned()
    {
        guard.remove(&oldest);
    }
    let entry = guard.entry(key).or_insert_with(|| ClientNonce {
        cnonce: random_cnonce(),
        count: 0,
    });
    entry.count = entry.count.wrapping_add(1).max(1);
    (entry.cnonce.clone(), entry.count)
}

pub fn authorization_from_challenge(
    challenge: &str,
    method: Method,
    uri: &str,
    credentials: &Credentials,
) -> Result<String> {
    if challenge
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("Basic"))
    {
        return Ok(basic_authorization(credentials));
    }
    let value = challenge
        .get(..7)
        .filter(|prefix| prefix.eq_ignore_ascii_case("Digest "))
        .map(|_| &challenge[7..])
        .ok_or_else(|| Error::Rtsp("unsupported authentication challenge".into()))?;
    let fields = parse_fields(value)?;
    let realm = required(&fields, "realm")?;
    let nonce = required(&fields, "nonce")?;
    let algorithm = fields.get("algorithm").map(String::as_str).unwrap_or("MD5");
    if !algorithm.eq_ignore_ascii_case("MD5") && !algorithm.eq_ignore_ascii_case("SHA-256") {
        return Err(Error::Rtsp(format!(
            "unsupported Digest algorithm {algorithm}"
        )));
    }
    let digest: fn(&str) -> String = if algorithm.eq_ignore_ascii_case("SHA-256") {
        sha256_hex
    } else {
        md5_hex
    };
    let ha1 = digest(&format!(
        "{}:{realm}:{}",
        credentials.username, credentials.password
    ));
    let ha2 = digest(&format!("{}:{uri}", method.as_str()));
    let mut response = digest(&format!("{ha1}:{nonce}:{ha2}"));
    let mut suffix = String::new();
    if fields
        .get("qop")
        .is_some_and(|value| value.split(',').any(|item| item.trim() == "auth"))
    {
        let (cnonce, count) = next_client_nonce(realm, nonce, &credentials.username);
        let nc = format!("{count:08x}");
        response = digest(&format!("{ha1}:{nonce}:{nc}:{cnonce}:auth:{ha2}"));
        suffix = format!(", qop=auth, nc={nc}, cnonce=\"{cnonce}\"");
    }
    Ok(format!(
        "Digest username=\"{}\", realm=\"{realm}\", nonce=\"{nonce}\", uri=\"{uri}\", response=\"{response}\", algorithm={algorithm}{suffix}",
        credentials.username
    ))
}

pub fn verify_basic(header: &str, credentials: &Credentials) -> bool {
    let Some(value) = header.strip_prefix("Basic ") else {
        return false;
    };
    let Ok(raw) = STANDARD.decode(value.trim()) else {
        return false;
    };
    let expected = format!("{}:{}", credentials.username, credentials.password);
    constant_time_eq(&raw, expected.as_bytes())
}

pub fn verify_digest(
    header: &str,
    method: Method,
    credentials: &Credentials,
    realm: &str,
) -> Result<bool> {
    let Some(value) = header.strip_prefix("Digest ") else {
        return Ok(false);
    };
    let fields = parse_fields(value)?;
    let username = required(&fields, "username")?;
    let nonce = required(&fields, "nonce")?;
    let uri = required(&fields, "uri")?;
    let response = required(&fields, "response")?;
    if !constant_time_eq(username.as_bytes(), credentials.username.as_bytes())
        || !fields
            .get("realm")
            .is_some_and(|value| constant_time_eq(value.as_bytes(), realm.as_bytes()))
    {
        return Ok(false);
    }
    let algorithm = fields.get("algorithm").map(String::as_str).unwrap_or("MD5");
    let digest: fn(&str) -> String = if algorithm.eq_ignore_ascii_case("SHA-256") {
        sha256_hex
    } else {
        md5_hex
    };
    let ha1 = digest(&format!(
        "{}:{realm}:{}",
        credentials.username, credentials.password
    ));
    let ha2 = digest(&format!("{}:{uri}", method.as_str()));
    let expected = if let (Some(qop), Some(nc), Some(cnonce)) =
        (fields.get("qop"), fields.get("nc"), fields.get("cnonce"))
    {
        digest(&format!("{ha1}:{nonce}:{nc}:{cnonce}:{qop}:{ha2}"))
    } else {
        digest(&format!("{ha1}:{nonce}:{ha2}"))
    };
    Ok(constant_time_eq(
        expected.as_bytes(),
        response.to_ascii_lowercase().as_bytes(),
    ))
}

/// Digest verification outcome. `StaleNonce` means the credentials were
/// correct but the nonce expired, which the server should answer with
/// `401 stale=true` so the client retries instead of giving up.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum DigestStatus {
    Valid,
    StaleNonce,
    Invalid,
}

pub fn verify_digest_managed(
    header: &str,
    method: Method,
    credentials: &Credentials,
    realm: &str,
    nonces: &DigestNonceManager,
) -> Result<bool> {
    Ok(
        verify_digest_managed_status(header, method, credentials, realm, nonces)?
            == DigestStatus::Valid,
    )
}

pub fn verify_digest_managed_status(
    header: &str,
    method: Method,
    credentials: &Credentials,
    realm: &str,
    nonces: &DigestNonceManager,
) -> Result<DigestStatus> {
    if !verify_digest(header, method, credentials, realm)? {
        return Ok(DigestStatus::Invalid);
    }
    let Some(value) = header.strip_prefix("Digest ") else {
        return Ok(DigestStatus::Invalid);
    };
    let fields = parse_fields(value)?;
    let nonce = required(&fields, "nonce")?;
    let username = required(&fields, "username")?;
    let qop = required(&fields, "qop")?;
    let nonce_count = required(&fields, "nc")?;
    let cnonce = required(&fields, "cnonce")?;
    if qop != "auth" {
        return Ok(DigestStatus::Invalid);
    }
    match nonces.check(nonce) {
        super::digest::NonceStatus::Valid => {}
        super::digest::NonceStatus::Expired => return Ok(DigestStatus::StaleNonce),
        super::digest::NonceStatus::Invalid => return Ok(DigestStatus::Invalid),
    }
    let nonce_count = u32::from_str_radix(nonce_count, 16)
        .map_err(|_| Error::Rtsp("invalid Digest nonce count".into()))?;
    if nonce_count == 0 {
        return Ok(DigestStatus::Invalid);
    }
    if !nonces.record_nonce_count(nonce, username, cnonce, nonce_count) {
        return Ok(DigestStatus::Invalid);
    }
    Ok(DigestStatus::Valid)
}

/// 与 `verify_digest_managed_status` 同语义，但凭据侧只给 **HA1**。
///
/// 设备上的账号表只存 `MD5(user:realm:password)`（明文口令不落盘），HTTP/ISAPI
/// 的 Digest 校验因此拿不到明文；这里直接用 HA1 算响应，其余校验（realm、
/// 请求 URI、nonce 有效期、nonce-count 不回退）与 RTSP 侧完全一致。
///
/// `request_uri` 是服务端实际的请求路径（不含 scheme/host）。客户端头里的
/// `uri` 去掉 query 后必须与它一致，否则 `Invalid` —— 否则同一个响应值可以被
/// 挪到别的接口上重放。
pub fn verify_digest_managed_ha1(
    header: &str,
    method: &str,
    ha1: &str,
    realm: &str,
    request_uri: &str,
    nonces: &DigestNonceManager,
) -> Result<DigestStatus> {
    let Some(value) = header.strip_prefix("Digest ") else {
        return Ok(DigestStatus::Invalid);
    };
    let fields = parse_fields(value)?;
    let realm_got = required(&fields, "realm")?;
    let nonce = required(&fields, "nonce")?;
    let uri = required(&fields, "uri")?;
    let response = required(&fields, "response")?;
    required(&fields, "username")?;
    if !constant_time_eq(realm_got.as_bytes(), realm.as_bytes()) {
        return Ok(DigestStatus::Invalid);
    }
    let uri_path = uri.split('?').next().unwrap_or(uri);
    let request_path = request_uri.split('?').next().unwrap_or(request_uri);
    if !constant_time_eq(uri_path.as_bytes(), request_path.as_bytes()) {
        return Ok(DigestStatus::Invalid);
    }
    // HA1 = MD5(user:realm:password)；算法只支持 MD5（账号表就是 MD5 摘要）。
    let algorithm = fields.get("algorithm").map(String::as_str).unwrap_or("MD5");
    if !algorithm.eq_ignore_ascii_case("MD5") {
        return Ok(DigestStatus::Invalid);
    }
    let ha2 = md5_hex(&format!("{method}:{uri}"));
    let qop = fields.get("qop").map(String::as_str).unwrap_or_default();
    let expected = if qop.is_empty() {
        md5_hex(&format!("{ha1}:{nonce}:{ha2}"))
    } else {
        if !qop.eq_ignore_ascii_case("auth") {
            return Ok(DigestStatus::Invalid);
        }
        let nonce_count = required(&fields, "nc")?;
        let cnonce = required(&fields, "cnonce")?;
        md5_hex(&format!("{ha1}:{nonce}:{nonce_count}:{cnonce}:{qop}:{ha2}"))
    };
    if !constant_time_eq(
        expected.as_bytes(),
        response.to_ascii_lowercase().as_bytes(),
    ) {
        return Ok(DigestStatus::Invalid);
    }
    match nonces.check(nonce) {
        super::digest::NonceStatus::Valid => {}
        super::digest::NonceStatus::Expired => return Ok(DigestStatus::StaleNonce),
        super::digest::NonceStatus::Invalid => return Ok(DigestStatus::Invalid),
    }
    if !qop.is_empty() {
        let username = required(&fields, "username")?;
        let nonce_count = required(&fields, "nc")?;
        let cnonce = required(&fields, "cnonce")?;
        let Ok(nonce_count) = u32::from_str_radix(nonce_count, 16) else {
            return Ok(DigestStatus::Invalid);
        };
        if nonce_count == 0 || !nonces.record_nonce_count(nonce, username, cnonce, nonce_count) {
            return Ok(DigestStatus::Invalid);
        }
    }
    Ok(DigestStatus::Valid)
}

pub(super) fn required<'a>(fields: &'a BTreeMap<String, String>, key: &str) -> Result<&'a String> {
    fields
        .get(key)
        .ok_or_else(|| Error::Rtsp(format!("Digest missing {key}")))
}

pub(super) fn parse_fields(value: &str) -> Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    let mut start = 0;
    let mut quoted = false;
    let bytes = value.as_bytes();
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b'"' {
            quoted = !quoted;
        } else if *byte == b',' && !quoted {
            insert_field(&mut out, &value[start..index])?;
            start = index.saturating_add(1);
        }
    }
    if quoted {
        return Err(Error::Rtsp("unterminated Digest quote".into()));
    }
    insert_field(&mut out, &value[start..])?;
    Ok(out)
}

pub(super) fn insert_field(out: &mut BTreeMap<String, String>, item: &str) -> Result<()> {
    let (key, value) = item
        .trim()
        .split_once('=')
        .ok_or_else(|| Error::Rtsp("malformed authentication field".into()))?;
    out.insert(
        key.trim().to_ascii_lowercase(),
        value.trim().trim_matches('"').to_owned(),
    );
    Ok(())
}

pub(super) fn sha256_hex(value: &str) -> String {
    use sha2::Digest;
    let digest = sha2::Sha256::digest(value.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(super) fn md5_hex(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = Md5::digest(value.as_bytes());
    let mut encoded = String::with_capacity(digest.len().checked_mul(2).unwrap_or(0));
    for &byte in digest.iter() {
        encoded.push(char::from(
            HEX.get(usize::from(byte >> 4)).copied().unwrap_or(b'0'),
        ));
        encoded.push(char::from(
            HEX.get(usize::from(byte & 0x0f)).copied().unwrap_or(b'0'),
        ));
    }
    encoded
}

pub(super) fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len() && bool::from(left.ct_eq(right))
}

pub(super) fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs()
}

pub(super) fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    const BLOCK_SIZE: usize = 64;
    let mut normalized = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let digest = Sha256::digest(key);
        if let Some(dst) = normalized.get_mut(..32)
            && dst.len() == digest.len()
        {
            dst.copy_from_slice(&digest);
        }
    } else if let Some(dst) = normalized.get_mut(..key.len())
        && dst.len() == key.len()
    {
        dst.copy_from_slice(key);
    }
    let mut inner_pad = [0x36; BLOCK_SIZE];
    let mut outer_pad = [0x5c; BLOCK_SIZE];
    for ((inner, outer), &key_byte) in inner_pad
        .iter_mut()
        .zip(outer_pad.iter_mut())
        .zip(normalized.iter())
    {
        *inner ^= key_byte;
        *outer ^= key_byte;
    }
    let mut inner = Sha256::new();
    ShaDigest::update(&mut inner, inner_pad);
    ShaDigest::update(&mut inner, data);
    let inner = ShaDigest::finalize(inner);
    let mut outer = Sha256::new();
    ShaDigest::update(&mut outer, outer_pad);
    ShaDigest::update(&mut outer, inner);
    let digest = ShaDigest::finalize(outer);
    let mut output = [0u8; 32];
    output.copy_from_slice(&digest);
    output
}
