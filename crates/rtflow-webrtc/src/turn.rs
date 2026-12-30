//! Minimal UDP TURN relay (RFC 8656): binding, allocate, refresh,
//! create-permission, channel-bind and indication/channel-data
//! relaying with long-term credential authentication
//! (MESSAGE-INTEGRITY via HMAC-SHA1). IPv4 UDP only; TURN over
//! TCP/TLS is not implemented (front with a TCP proxy or coturn
//! where needed). This gives WebRTC sessions a relay path without
//! an external TURN deployment.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::{BufMut, BytesMut};
use hmac::{Hmac, Mac};
use rtflow_core::error::{Error, Result};
use sha1::Sha1;
use tokio::net::UdpSocket;

type HmacSha1 = Hmac<Sha1>;

const STUN_COOKIE: u32 = 0x2112_A442;
const CLASS_REQUEST: u16 = 0x0000;
const CLASS_INDICATION: u16 = 0x0010;
const CLASS_SUCCESS: u16 = 0x0100;
const CLASS_ERROR: u16 = 0x0110;

const METHOD_BINDING: u16 = 0x001;
const METHOD_ALLOCATE: u16 = 0x003;
const METHOD_REFRESH: u16 = 0x004;
const METHOD_SEND: u16 = 0x006;
const METHOD_DATA: u16 = 0x007;
const METHOD_CREATE_PERMISSION: u16 = 0x008;
const METHOD_CHANNEL_BIND: u16 = 0x009;

const ATTR_USERNAME: u16 = 0x0006;
const ATTR_MESSAGE_INTEGRITY: u16 = 0x0008;
const ATTR_ERROR_CODE: u16 = 0x0009;
const ATTR_CHANNEL_NUMBER: u16 = 0x000C;
const ATTR_LIFETIME: u16 = 0x000D;
const ATTR_XOR_PEER_ADDRESS: u16 = 0x0012;
const ATTR_DATA: u16 = 0x0013;
const ATTR_REALM: u16 = 0x0014;
const ATTR_NONCE: u16 = 0x0015;
const ATTR_XOR_RELAYED_ADDRESS: u16 = 0x0016;
const ATTR_REQUESTED_TRANSPORT: u16 = 0x0019;
const ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;

const ALLOC_LIFETIME: u32 = 600;
const MAX_LIFETIME: u32 = 3600;
const PERMISSION_LIFETIME: Duration = Duration::from_secs(300);
const CHANNEL_LIFETIME: Duration = Duration::from_secs(600);
const NONCE_LIFETIME: Duration = Duration::from_secs(1800);
const MAX_MESSAGE: usize = 2048;

/// Configuration for the built-in TURN relay.
#[derive(Clone, Debug)]
pub struct TurnServerConfig {
    pub listen: SocketAddr,
    /// Address advertised to clients as the relay address when it
    /// differs from the listen address (e.g. listen on 0.0.0.0).
    pub public_addr: Option<SocketAddr>,
    pub realm: String,
    pub username: String,
    pub password: String,
}

struct Allocation {
    relay: Arc<UdpSocket>,
    relay_addr: SocketAddr,
    permissions: Mutex<HashMap<IpAddr, Instant>>,
    channels: Mutex<HashMap<u16, (SocketAddr, Instant)>>,
    expiry: Mutex<Instant>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl Allocation {
    fn expired(&self) -> bool {
        self.expiry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .saturating_duration_since(Instant::now())
            .is_zero()
    }

    fn has_permission(&self, ip: IpAddr) -> bool {
        let permissions = self
            .permissions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        permissions
            .get(&ip)
            .is_some_and(|deadline| *deadline > Instant::now())
    }
}

struct TurnServer {
    config: TurnServerConfig,
    socket: Arc<UdpSocket>,
    allocations: Arc<Mutex<HashMap<SocketAddr, Arc<Allocation>>>>,
    nonces: Arc<Mutex<HashMap<String, Instant>>>,
}

/// Bind the TURN listener and spawn its serve loop. Returns the
/// bound address and the task handle (abort to stop).
pub async fn bind_turn_server(
    config: TurnServerConfig,
) -> Result<(SocketAddr, tokio::task::JoinHandle<()>)> {
    let socket = UdpSocket::bind(config.listen)
        .await
        .map_err(|error| Error::Media(format!("TURN bind {}: {error}", config.listen)))?;
    let addr = socket
        .local_addr()
        .map_err(|error| Error::Media(format!("TURN local addr: {error}")))?;
    let server = Arc::new(TurnServer {
        config,
        socket: Arc::new(socket),
        allocations: Arc::new(Mutex::new(HashMap::new())),
        nonces: Arc::new(Mutex::new(HashMap::new())),
    });
    let task = tokio::spawn(async move {
        server.run().await;
    });
    Ok((addr, task))
}

fn deadline_after(duration: Duration) -> Instant {
    Instant::now()
        .checked_add(duration)
        .unwrap_or_else(Instant::now)
}

fn random_bytes(len: usize) -> Vec<u8> {
    let mut buf = vec![0u8; len];
    if let Ok(mut file) = std::fs::File::open("/dev/urandom") {
        use std::io::Read;
        let _ = file.read_exact(&mut buf);
    }
    if buf.iter().all(|byte| *byte == 0) {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos() as u64);
        let mut state = nanos ^ 0x9E37_79B9_7F4A_7C15;
        for byte in buf.iter_mut() {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            *byte = (state >> 32) as u8;
        }
    }
    buf
}

fn long_term_key(username: &str, realm: &str, password: &str) -> [u8; 16] {
    use md5::Digest;
    let material = format!("{username}:{realm}:{password}");
    let digest = md5::Md5::digest(material.as_bytes());
    let mut key = [0u8; 16];
    key.copy_from_slice(&digest);
    key
}

fn hmac_sha1(key: &[u8], data: &[u8]) -> [u8; 20] {
    // HMAC accepts any key length (short keys are zero-padded, long keys
    // hashed), so new_from_slice cannot fail in practice; on the
    // unreachable error path return a zero MAC, which fails closed on
    // both the signing (peers reject) and verifying (mismatch) paths.
    let Ok(mut mac) = HmacSha1::new_from_slice(key) else {
        return [0u8; 20];
    };
    mac.update(data);
    let result = mac.finalize().into_bytes();
    let mut out = [0u8; 20];
    out.copy_from_slice(&result);
    out
}

fn xor_encode_addr(addr: SocketAddr, txn: &[u8; 12]) -> Option<Vec<u8>> {
    let SocketAddr::V4(v4) = addr else {
        return None;
    };
    let _ = txn;
    let mut out = Vec::with_capacity(8);
    out.push(0);
    out.push(1);
    out.extend_from_slice(&((v4.port()) ^ 0x2112).to_be_bytes());
    out.extend_from_slice(&(u32::from(*v4.ip()) ^ STUN_COOKIE).to_be_bytes());
    Some(out)
}

fn xor_decode_addr(value: &[u8], txn: &[u8; 12]) -> Option<SocketAddr> {
    let _ = txn;
    if value.len() < 8 || value.get(1) != Some(&1) {
        return None;
    }
    let port_bytes: [u8; 2] = value.get(2..4)?.try_into().ok()?;
    let ip_bytes: [u8; 4] = value.get(4..8)?.try_into().ok()?;
    let port = u16::from_be_bytes(port_bytes) ^ 0x2112;
    let ip = std::net::Ipv4Addr::from(u32::from_be_bytes(ip_bytes) ^ STUN_COOKIE);
    Some(SocketAddr::new(IpAddr::V4(ip), port))
}

struct StunMessage<'a> {
    msg_type: u16,
    txn: [u8; 12],
    attrs: Vec<(u16, &'a [u8])>,
    raw: &'a [u8],
}

fn parse_stun(data: &[u8]) -> Option<StunMessage<'_>> {
    if data.len() < 20 || data.first().map_or(0, |byte| byte >> 6) != 0 {
        return None;
    }
    let msg_type = u16::from_be_bytes([data.first().copied()?, *data.get(1)?]);
    let length = usize::from(u16::from_be_bytes([*data.get(2)?, *data.get(3)?]));
    if u32::from_be_bytes([*data.get(4)?, *data.get(5)?, *data.get(6)?, *data.get(7)?])
        != STUN_COOKIE
    {
        return None;
    }
    let total = length.saturating_add(20);
    if total > data.len() {
        return None;
    }
    let mut txn = [0u8; 12];
    txn.copy_from_slice(data.get(8..20)?);
    let mut attrs = Vec::new();
    let mut pos = 20usize;
    while pos.saturating_add(4) <= total {
        let atype = u16::from_be_bytes([*data.get(pos)?, *data.get(pos.saturating_add(1))?]);
        let alen = usize::from(u16::from_be_bytes([
            *data.get(pos.saturating_add(2))?,
            *data.get(pos.saturating_add(3))?,
        ]));
        let vstart = pos.saturating_add(4);
        let vend = vstart.saturating_add(alen);
        if vend > total {
            return None;
        }
        attrs.push((atype, data.get(vstart..vend)?));
        pos = vend.saturating_add((4usize).saturating_sub(alen % 4) % 4);
    }
    Some(StunMessage {
        msg_type,
        txn,
        attrs,
        raw: data,
    })
}

fn find_attr<'a>(msg: &StunMessage<'a>, attr_type: u16) -> Option<&'a [u8]> {
    msg.attrs
        .iter()
        .find(|(kind, _)| *kind == attr_type)
        .map(|(_, value)| *value)
}

fn build_message(
    msg_type: u16,
    txn: &[u8; 12],
    attrs: &[(u16, &[u8])],
    integrity_key: Option<&[u8; 16]>,
) -> Vec<u8> {
    let mut body = BytesMut::new();
    for (kind, value) in attrs {
        body.put_u16(*kind);
        body.put_u16(u16::try_from(value.len()).unwrap_or(u16::MAX));
        body.put_slice(value);
        let pad = (4usize).saturating_sub(value.len() % 4) % 4;
        body.put_slice([0u8; 3].get(..pad).unwrap_or(&[]));
    }
    let mut out = BytesMut::new();
    let integrity_len = if integrity_key.is_some() { 24 } else { 0 };
    let total_len = body.len().saturating_add(integrity_len);
    out.put_u16(msg_type);
    out.put_u16(u16::try_from(total_len).unwrap_or(u16::MAX));
    out.put_u32(STUN_COOKIE);
    out.put_slice(txn);
    out.put_slice(&body);
    if let Some(key) = integrity_key {
        let mac = hmac_sha1(key, &out);
        out.put_u16(ATTR_MESSAGE_INTEGRITY);
        out.put_u16(20);
        out.put_slice(&mac);
    }
    out.to_vec()
}

fn verify_integrity(msg: &StunMessage<'_>, key: &[u8; 16]) -> bool {
    // Locate the MESSAGE-INTEGRITY attribute offset in the raw message.
    let mut pos = 20usize;
    let total = msg.raw.len();
    while pos.saturating_add(4) <= total {
        let Some(&type_hi) = msg.raw.get(pos) else {
            return false;
        };
        let Some(&type_lo) = msg.raw.get(pos.saturating_add(1)) else {
            return false;
        };
        let atype = u16::from_be_bytes([type_hi, type_lo]);
        let alen = usize::from(u16::from_be_bytes([
            msg.raw.get(pos.saturating_add(2)).copied().unwrap_or(0),
            msg.raw.get(pos.saturating_add(3)).copied().unwrap_or(0),
        ]));
        if atype == ATTR_MESSAGE_INTEGRITY {
            let Some(expected) = msg.raw.get(pos.saturating_add(4)..pos.saturating_add(24)) else {
                return false;
            };
            let mut adjusted = msg.raw.get(..pos).unwrap_or(&[]).to_vec();
            let adjusted_len = pos.saturating_sub(20).saturating_add(24);
            if let Some(len_bytes) = adjusted.get_mut(2..4) {
                len_bytes.copy_from_slice(
                    &u16::try_from(adjusted_len)
                        .unwrap_or(u16::MAX)
                        .to_be_bytes(),
                );
            }
            return hmac_sha1(key, &adjusted).as_slice() == expected;
        }
        pos = pos
            .saturating_add(4)
            .saturating_add(alen)
            .saturating_add((4usize).saturating_sub(alen % 4) % 4);
    }
    false
}

impl TurnServer {
    async fn run(self: &Arc<Self>) {
        let mut buf = vec![0u8; MAX_MESSAGE];
        loop {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(1)) => {
                    self.prune_expired();
                }
                received = self.socket.recv_from(&mut buf) => {
                    match received {
                        Ok((len, src)) => {
                            let packet = buf.get(..len).unwrap_or(&[]).to_vec();
                            self.handle_packet(src, &packet).await;
                        }
                        Err(_) => continue,
                    }
                }
            }
        }
    }

    fn prune_expired(&self) {
        let mut allocations = self
            .allocations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let expired: Vec<SocketAddr> = allocations
            .iter()
            .filter(|(_, allocation)| allocation.expired())
            .map(|(addr, _)| *addr)
            .collect();
        for addr in expired {
            if let Some(allocation) = allocations.remove(&addr)
                && let Some(task) = allocation
                    .task
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take()
            {
                task.abort();
            }
        }
        let mut nonces = self
            .nonces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = Instant::now();
        nonces.retain(|_, deadline| *deadline > now);
    }

    fn issue_nonce(&self) -> String {
        let bytes = random_bytes(16);
        let nonce = bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let mut nonces = self
            .nonces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        nonces.insert(nonce.clone(), deadline_after(NONCE_LIFETIME));
        nonce
    }

    fn nonce_valid(&self, nonce: &str) -> bool {
        let nonces = self
            .nonces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        nonces
            .get(nonce)
            .is_some_and(|deadline| *deadline > Instant::now())
    }

    fn error_response(
        &self,
        msg: &StunMessage<'_>,
        method: u16,
        code: u16,
        reason: &str,
        with_auth_challenge: bool,
        integrity_key: Option<&[u8; 16]>,
    ) -> Vec<u8> {
        let mut attrs: Vec<(u16, Vec<u8>)> = Vec::new();
        let mut code_value = Vec::with_capacity(4usize.saturating_add(reason.len()));
        code_value.extend_from_slice(&[0, 0, (code >> 8) as u8, code as u8]);
        code_value.extend_from_slice(reason.as_bytes());
        attrs.push((ATTR_ERROR_CODE, code_value));
        let nonce_string;
        if with_auth_challenge {
            nonce_string = self.issue_nonce();
            attrs.push((ATTR_REALM, self.config.realm.as_bytes().to_vec()));
            attrs.push((ATTR_NONCE, nonce_string.as_bytes().to_vec()));
        }
        let owned: Vec<(u16, &[u8])> = attrs
            .iter()
            .map(|(kind, value)| (*kind, value.as_slice()))
            .collect();
        build_message(method | CLASS_ERROR, &msg.txn, &owned, integrity_key)
    }

    fn authenticate(
        &self,
        msg: &StunMessage<'_>,
        method: u16,
    ) -> std::result::Result<String, Vec<u8>> {
        let username = find_attr(msg, ATTR_USERNAME)
            .and_then(|value| std::str::from_utf8(value).ok())
            .unwrap_or("");
        let realm = find_attr(msg, ATTR_REALM)
            .and_then(|value| std::str::from_utf8(value).ok())
            .unwrap_or("");
        let nonce = find_attr(msg, ATTR_NONCE)
            .and_then(|value| std::str::from_utf8(value).ok())
            .unwrap_or("");
        if username.is_empty()
            || realm != self.config.realm
            || nonce.is_empty()
            || !self.nonce_valid(nonce)
        {
            return Err(self.error_response(msg, method, 0x0401, "Unauthorized", true, None));
        }
        if username != self.config.username {
            return Err(self.error_response(msg, method, 0x0403, "Forbidden", false, None));
        }
        let key = long_term_key(username, realm, &self.config.password);
        if find_attr(msg, ATTR_MESSAGE_INTEGRITY).is_none() || !verify_integrity(msg, &key) {
            return Err(self.error_response(msg, method, 0x0403, "Forbidden", false, None));
        }
        Ok(username.to_string())
    }

    fn allocation_for(&self, src: SocketAddr) -> Option<Arc<Allocation>> {
        let allocations = self
            .allocations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        allocations.get(&src).cloned()
    }

    async fn handle_packet(&self, src: SocketAddr, packet: &[u8]) {
        if packet.len() >= 4 && packet.first().is_some_and(|byte| byte & 0xC0 == 0x40) {
            self.handle_channel_data(src, packet).await;
            return;
        }
        let Some(msg) = parse_stun(packet) else {
            return;
        };
        if msg.msg_type & CLASS_ERROR != 0 || msg.msg_type & CLASS_SUCCESS != 0 {
            return;
        }
        let method = msg.msg_type & 0x0FFF;
        let class = msg.msg_type & 0x0110;
        if class == CLASS_INDICATION {
            if method == METHOD_SEND {
                self.handle_send_indication(src, &msg).await;
            }
            return;
        }
        if class != CLASS_REQUEST {
            return;
        }
        let response = match method {
            METHOD_BINDING => self.handle_binding(src, &msg),
            METHOD_ALLOCATE => self.handle_allocate(src, &msg).await,
            METHOD_REFRESH => self.handle_refresh(src, &msg),
            METHOD_CREATE_PERMISSION => self.handle_create_permission(src, &msg),
            METHOD_CHANNEL_BIND => self.handle_channel_bind(src, &msg),
            _ => Some(self.error_response(&msg, method, 0x0400, "Bad Request", false, None)),
        };
        if let Some(bytes) = response {
            let _ = self.socket.send_to(&bytes, src).await;
        }
    }

    fn handle_binding(&self, src: SocketAddr, msg: &StunMessage<'_>) -> Option<Vec<u8>> {
        let mapped = xor_encode_addr(src, &msg.txn)?;
        let attrs: [(u16, &[u8]); 1] = [(ATTR_XOR_MAPPED_ADDRESS, mapped.as_slice())];
        Some(build_message(
            METHOD_BINDING | CLASS_SUCCESS,
            &msg.txn,
            &attrs,
            None,
        ))
    }

    async fn handle_allocate(&self, src: SocketAddr, msg: &StunMessage<'_>) -> Option<Vec<u8>> {
        let username = match self.authenticate(msg, METHOD_ALLOCATE) {
            Ok(username) => username,
            Err(bytes) => return Some(bytes),
        };
        let key = long_term_key(&username, &self.config.realm, &self.config.password);
        let transport = find_attr(msg, ATTR_REQUESTED_TRANSPORT)
            .and_then(|value| value.first().copied())
            .unwrap_or(0);
        if transport != 17 {
            return Some(self.error_response(
                msg,
                METHOD_ALLOCATE,
                0x0400,
                "Bad Request",
                false,
                Some(&key),
            ));
        }
        if let Some(existing) = self.allocation_for(src) {
            if !existing.expired() {
                let mapped = xor_encode_addr(src, &msg.txn)?;
                let relayed = xor_encode_addr(existing.relay_addr, &msg.txn)?;
                return Some(self.success_response(msg, &key, &relayed, &mapped));
            }
            self.remove_allocation(src);
        }
        let relay = UdpSocket::bind((self.config.listen.ip(), 0)).await.ok()?;
        let relay_local = relay.local_addr().ok()?;
        let relay_addr = match self.config.public_addr {
            Some(public) => SocketAddr::new(public.ip(), relay_local.port()),
            None => relay_local,
        };
        let allocation = Arc::new(Allocation {
            relay: Arc::new(relay),
            relay_addr,
            permissions: Mutex::new(HashMap::new()),
            channels: Mutex::new(HashMap::new()),
            expiry: Mutex::new(deadline_after(Duration::from_secs(u64::from(
                ALLOC_LIFETIME,
            )))),
            task: Mutex::new(None),
        });
        let task = spawn_relay_task(
            self.socket.clone(),
            src,
            allocation.clone(),
            allocation.relay.clone(),
        );
        *allocation
            .task
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(task);
        self.allocations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(src, allocation.clone());
        let mapped = xor_encode_addr(src, &msg.txn)?;
        let relayed = xor_encode_addr(relay_addr, &msg.txn)?;
        Some(self.success_response(msg, &key, &relayed, &mapped))
    }

    fn success_response(
        &self,
        msg: &StunMessage<'_>,
        key: &[u8; 16],
        relayed: &[u8],
        mapped: &[u8],
    ) -> Vec<u8> {
        let lifetime = ALLOC_LIFETIME.to_be_bytes();
        let attrs: [(u16, &[u8]); 3] = [
            (ATTR_XOR_RELAYED_ADDRESS, relayed),
            (ATTR_XOR_MAPPED_ADDRESS, mapped),
            (ATTR_LIFETIME, lifetime.as_slice()),
        ];
        build_message(METHOD_ALLOCATE | CLASS_SUCCESS, &msg.txn, &attrs, Some(key))
    }

    fn remove_allocation(&self, src: SocketAddr) {
        let removed = self
            .allocations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&src);
        if let Some(allocation) = removed
            && let Some(task) = allocation
                .task
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
        {
            task.abort();
        }
    }

    fn handle_refresh(&self, src: SocketAddr, msg: &StunMessage<'_>) -> Option<Vec<u8>> {
        let username = match self.authenticate(msg, METHOD_REFRESH) {
            Ok(username) => username,
            Err(bytes) => return Some(bytes),
        };
        let key = long_term_key(&username, &self.config.realm, &self.config.password);
        let Some(allocation) = self.allocation_for(src) else {
            return Some(self.error_response(
                msg,
                METHOD_REFRESH,
                0x0425,
                "Allocation Mismatch",
                false,
                Some(&key),
            ));
        };
        let requested = find_attr(msg, ATTR_LIFETIME)
            .and_then(|value| <[u8; 4]>::try_from(value).ok())
            .map_or(ALLOC_LIFETIME, u32::from_be_bytes);
        let granted = requested.min(MAX_LIFETIME);
        if granted == 0 {
            self.remove_allocation(src);
        } else if let Ok(mut expiry) = allocation.expiry.lock() {
            *expiry = deadline_after(Duration::from_secs(u64::from(granted)));
        }
        let lifetime = granted.to_be_bytes();
        let attrs: [(u16, &[u8]); 1] = [(ATTR_LIFETIME, lifetime.as_slice())];
        Some(build_message(
            METHOD_REFRESH | CLASS_SUCCESS,
            &msg.txn,
            &attrs,
            Some(&key),
        ))
    }

    fn handle_create_permission(&self, src: SocketAddr, msg: &StunMessage<'_>) -> Option<Vec<u8>> {
        let username = match self.authenticate(msg, METHOD_CREATE_PERMISSION) {
            Ok(username) => username,
            Err(bytes) => return Some(bytes),
        };
        let key = long_term_key(&username, &self.config.realm, &self.config.password);
        let Some(allocation) = self.allocation_for(src) else {
            return Some(self.error_response(
                msg,
                METHOD_CREATE_PERMISSION,
                0x0425,
                "Allocation Mismatch",
                false,
                Some(&key),
            ));
        };
        let Some(peer) = find_attr(msg, ATTR_XOR_PEER_ADDRESS)
            .and_then(|value| xor_decode_addr(value, &msg.txn))
        else {
            return Some(self.error_response(
                msg,
                METHOD_CREATE_PERMISSION,
                0x0400,
                "Bad Request",
                false,
                Some(&key),
            ));
        };
        if let Ok(mut permissions) = allocation.permissions.lock() {
            permissions.insert(peer.ip(), deadline_after(PERMISSION_LIFETIME));
        }
        Some(build_message(
            METHOD_CREATE_PERMISSION | CLASS_SUCCESS,
            &msg.txn,
            &[],
            Some(&key),
        ))
    }

    fn handle_channel_bind(&self, src: SocketAddr, msg: &StunMessage<'_>) -> Option<Vec<u8>> {
        let username = match self.authenticate(msg, METHOD_CHANNEL_BIND) {
            Ok(username) => username,
            Err(bytes) => return Some(bytes),
        };
        let key = long_term_key(&username, &self.config.realm, &self.config.password);
        let Some(allocation) = self.allocation_for(src) else {
            return Some(self.error_response(
                msg,
                METHOD_CHANNEL_BIND,
                0x0425,
                "Allocation Mismatch",
                false,
                Some(&key),
            ));
        };
        let channel = find_attr(msg, ATTR_CHANNEL_NUMBER)
            .and_then(|value| value.get(..2))
            .map_or(0, |bytes| {
                u16::from_be_bytes([
                    bytes.first().copied().unwrap_or(0),
                    bytes.get(1).copied().unwrap_or(0),
                ])
            });
        let peer = find_attr(msg, ATTR_XOR_PEER_ADDRESS)
            .and_then(|value| xor_decode_addr(value, &msg.txn));
        let (Some(peer), true) = (peer, (0x4000..=0x7FFE).contains(&channel)) else {
            return Some(self.error_response(
                msg,
                METHOD_CHANNEL_BIND,
                0x0400,
                "Bad Request",
                false,
                Some(&key),
            ));
        };
        if let Ok(mut channels) = allocation.channels.lock() {
            channels.insert(channel, (peer, deadline_after(CHANNEL_LIFETIME)));
        }
        if let Ok(mut permissions) = allocation.permissions.lock() {
            permissions.insert(peer.ip(), deadline_after(PERMISSION_LIFETIME));
        }
        Some(build_message(
            METHOD_CHANNEL_BIND | CLASS_SUCCESS,
            &msg.txn,
            &[],
            Some(&key),
        ))
    }

    async fn handle_send_indication(&self, src: SocketAddr, msg: &StunMessage<'_>) {
        let Some(allocation) = self.allocation_for(src) else {
            return;
        };
        let Some(peer) = find_attr(msg, ATTR_XOR_PEER_ADDRESS)
            .and_then(|value| xor_decode_addr(value, &msg.txn))
        else {
            return;
        };
        if !allocation.has_permission(peer.ip()) {
            return;
        }
        let Some(data) = find_attr(msg, ATTR_DATA) else {
            return;
        };
        let _ = allocation.relay.send_to(data, peer).await;
    }

    async fn handle_channel_data(&self, src: SocketAddr, packet: &[u8]) {
        if packet.len() < 4 {
            return;
        }
        let channel = u16::from_be_bytes([
            packet.first().copied().unwrap_or(0),
            packet.get(1).copied().unwrap_or(0),
        ]);
        let Some(allocation) = self.allocation_for(src) else {
            return;
        };
        let peer = {
            let channels = allocation
                .channels
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            channels
                .get(&channel)
                .filter(|(_, deadline)| *deadline > Instant::now())
                .map(|(peer, _)| *peer)
        };
        if let Some(peer) = peer {
            let _ = allocation
                .relay
                .send_to(packet.get(4..).unwrap_or(&[]), peer)
                .await;
        }
    }
}

fn spawn_relay_task(
    client_socket: Arc<UdpSocket>,
    client_addr: SocketAddr,
    allocation: Arc<Allocation>,
    relay: Arc<UdpSocket>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut buf = vec![0u8; MAX_MESSAGE];
        let mut txn_counter: u64 = 0;
        loop {
            let Ok((len, peer)) = relay.recv_from(&mut buf).await else {
                break;
            };
            let data = buf.get(..len).unwrap_or(&[]);
            let channel = {
                let channels = allocation
                    .channels
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let now = Instant::now();
                channels
                    .iter()
                    .find(|(_, (bound, deadline))| *bound == peer && *deadline > now)
                    .map(|(number, _)| *number)
            };
            if let Some(number) = channel {
                let mut packet = BytesMut::new();
                packet.put_u16(number);
                packet.put_u16(u16::try_from(data.len()).unwrap_or(u16::MAX));
                packet.put_slice(data);
                let _ = client_socket.send_to(&packet, client_addr).await;
            } else {
                txn_counter = txn_counter.wrapping_add(1);
                let mut txn = [0u8; 12];
                txn[..8].copy_from_slice(&txn_counter.to_be_bytes());
                let Some(peer_value) = xor_encode_addr(peer, &txn) else {
                    continue;
                };
                let attrs: [(u16, &[u8]); 2] = [
                    (ATTR_XOR_PEER_ADDRESS, peer_value.as_slice()),
                    (ATTR_DATA, data),
                ];
                let packet = build_message(METHOD_DATA | CLASS_INDICATION, &txn, &attrs, None);
                let _ = client_socket.send_to(&packet, client_addr).await;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_config(listen: SocketAddr) -> TurnServerConfig {
        TurnServerConfig {
            listen,
            public_addr: None,
            realm: "rtflow".to_string(),
            username: "user".to_string(),
            password: "secret".to_string(),
        }
    }

    fn attr_value<'a>(attrs: &[(u16, &'a [u8])], kind: u16) -> Option<&'a [u8]> {
        attrs.iter().find(|(k, _)| *k == kind).map(|(_, v)| *v)
    }

    #[tokio::test]
    async fn full_allocate_and_channel_relay_flow() {
        let (addr, task) = bind_turn_server(test_config("127.0.0.1:0".parse().unwrap()))
            .await
            .unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let peer_addr = peer.local_addr().unwrap();
        let key = long_term_key("user", "rtflow", "secret");

        // Binding request.
        let txn = [7u8; 12];
        let req = build_message(METHOD_BINDING | CLASS_REQUEST, &txn, &[], None);
        client.send_to(&req, addr).await.unwrap();
        let mut buf = [0u8; 2048];
        let (n, _) = client.recv_from(&mut buf).await.unwrap();
        let resp = parse_stun(&buf[..n]).unwrap();
        assert_eq!(resp.msg_type, METHOD_BINDING | CLASS_SUCCESS);
        let mapped = xor_decode_addr(
            attr_value(&resp.attrs, ATTR_XOR_MAPPED_ADDRESS).unwrap(),
            &resp.txn,
        )
        .unwrap();
        assert_eq!(mapped, client.local_addr().unwrap());

        // Allocate without auth -> 401 with realm/nonce.
        let req = build_message(METHOD_ALLOCATE | CLASS_REQUEST, &txn, &[], None);
        client.send_to(&req, addr).await.unwrap();
        let (n, _) = client.recv_from(&mut buf).await.unwrap();
        let resp = parse_stun(&buf[..n]).unwrap();
        assert_eq!(resp.msg_type, METHOD_ALLOCATE | CLASS_ERROR);
        let nonce = std::str::from_utf8(attr_value(&resp.attrs, ATTR_NONCE).unwrap())
            .unwrap()
            .to_string();

        // Authenticated allocate.
        let transport: [u8; 1] = [17];
        let attrs: [(u16, &[u8]); 4] = [
            (ATTR_USERNAME, b"user"),
            (ATTR_REALM, b"rtflow"),
            (ATTR_NONCE, nonce.as_bytes()),
            (ATTR_REQUESTED_TRANSPORT, transport.as_slice()),
        ];
        let req = build_message(METHOD_ALLOCATE | CLASS_REQUEST, &txn, &attrs, Some(&key));
        client.send_to(&req, addr).await.unwrap();
        let (n, _) = client.recv_from(&mut buf).await.unwrap();
        let resp = parse_stun(&buf[..n]).unwrap();
        assert_eq!(resp.msg_type, METHOD_ALLOCATE | CLASS_SUCCESS);
        assert!(attr_value(&resp.attrs, ATTR_XOR_RELAYED_ADDRESS).is_some());

        // Wrong password -> 403.
        let wrong = long_term_key("user", "rtflow", "wrong");
        let req = build_message(METHOD_ALLOCATE | CLASS_REQUEST, &txn, &attrs, Some(&wrong));
        client.send_to(&req, addr).await.unwrap();
        let (n, _) = client.recv_from(&mut buf).await.unwrap();
        let resp = parse_stun(&buf[..n]).unwrap();
        assert_eq!(resp.msg_type, METHOD_ALLOCATE | CLASS_ERROR);

        // Channel bind to the peer socket.
        let peer_value = xor_encode_addr(peer_addr, &txn).unwrap();
        let channel_value = 0x4000u16.to_be_bytes();
        let bind_attrs: [(u16, &[u8]); 5] = [
            (ATTR_USERNAME, b"user"),
            (ATTR_REALM, b"rtflow"),
            (ATTR_NONCE, nonce.as_bytes()),
            (ATTR_CHANNEL_NUMBER, channel_value.as_slice()),
            (ATTR_XOR_PEER_ADDRESS, peer_value.as_slice()),
        ];
        let req = build_message(
            METHOD_CHANNEL_BIND | CLASS_REQUEST,
            &txn,
            &bind_attrs,
            Some(&key),
        );
        client.send_to(&req, addr).await.unwrap();
        let (n, _) = client.recv_from(&mut buf).await.unwrap();
        let resp = parse_stun(&buf[..n]).unwrap();
        assert_eq!(resp.msg_type, METHOD_CHANNEL_BIND | CLASS_SUCCESS);

        // ChannelData from client is relayed to the peer.
        let mut channel_data = Vec::new();
        channel_data.extend_from_slice(&0x4000u16.to_be_bytes());
        channel_data.extend_from_slice(&5u16.to_be_bytes());
        channel_data.extend_from_slice(b"hello");
        client.send_to(&channel_data, addr).await.unwrap();
        let (n, from) = tokio::time::timeout(Duration::from_secs(3), peer.recv_from(&mut buf))
            .await
            .expect("peer receives relayed data")
            .unwrap();
        assert_eq!(&buf[..n], b"hello");
        assert!(from.ip().is_loopback());

        // Peer reply comes back as ChannelData.
        peer.send_to(b"world", from).await.unwrap();
        let (n, _) = tokio::time::timeout(Duration::from_secs(3), client.recv_from(&mut buf))
            .await
            .expect("client receives channel data")
            .unwrap();
        assert_eq!(buf.first(), Some(&0x40));
        assert_eq!(&buf[4..n], b"world");

        task.abort();
    }
}
