use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

// Minimal RTMPS publish client (rustls + raw RTMP/AMF0).
//
// Connects with TLS (verification off: the test server uses a self-signed
// cert), runs the RTMP handshake, then connect/createStream/publish and
// sends one AVC sequence header plus one keyframe. Exits 0 when the server
// answers Publish.Start. This is the independent-stack client for the RTMPS
// cross-check: the ffmpeg build on the dev box cannot verify a self-signed
// cert for rtmps output, so the publish leg stays dependency-light.

#[derive(Debug)]
struct NoVerifier;

impl rustls::client::danger::ServerCertVerifier for NoVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &rustls::pki_types::CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &rustls::pki_types::CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        vec![
            rustls::SignatureScheme::ECDSA_NISTP256_SHA256,
            rustls::SignatureScheme::ECDSA_NISTP384_SHA384,
            rustls::SignatureScheme::ED25519,
            rustls::SignatureScheme::RSA_PSS_SHA256,
            rustls::SignatureScheme::RSA_PSS_SHA384,
            rustls::SignatureScheme::RSA_PSS_SHA512,
            rustls::SignatureScheme::RSA_PKCS1_SHA256,
            rustls::SignatureScheme::RSA_PKCS1_SHA384,
            rustls::SignatureScheme::RSA_PKCS1_SHA512,
        ]
    }
}

fn amf_str(s: &str) -> Vec<u8> {
    let mut out = vec![0x02];
    out.extend_from_slice(&(s.len() as u16).to_be_bytes());
    out.extend_from_slice(s.as_bytes());
    out
}

fn amf_num(x: f64) -> Vec<u8> {
    let mut out = vec![0x00];
    out.extend_from_slice(&x.to_be_bytes());
    out
}

fn amf_obj(items: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut out = vec![0x03];
    for (k, v) in items {
        out.extend_from_slice(&(k.len() as u16).to_be_bytes());
        out.extend_from_slice(k.as_bytes());
        out.extend_from_slice(v);
    }
    out.extend_from_slice(&[0, 0, 9]);
    out
}

enum AmfVal {
    Str(String),
    Num(f64),
    Null,
    Raw(Vec<u8>),
}

fn amf_values(vals: &[AmfVal]) -> Vec<u8> {
    let mut out = Vec::new();
    for v in vals {
        match v {
            AmfVal::Str(s) => out.extend_from_slice(&amf_str(s)),
            AmfVal::Num(x) => out.extend_from_slice(&amf_num(*x)),
            AmfVal::Null => out.push(0x05),
            AmfVal::Raw(b) => out.extend_from_slice(b),
        }
    }
    out
}

fn chunk(csid: u8, mtype: u8, stream_id: u32, ts: u32, payload: &[u8]) -> Vec<u8> {
    // Chunk header fmt 0: top two bits 00, low six bits chunk stream id.
    // Payloads over the 4096-byte chunk size continue with fmt 3 headers.
    let mut out = Vec::new();
    let mut first = true;
    let mut pos = 0usize;
    loop {
        if !first && pos >= payload.len() {
            break;
        }
        let end = (pos + 4096).min(payload.len());
        let part = &payload[pos..end];
        if first {
            out.push(csid & 0x3F);
            out.extend_from_slice(&(ts & 0xFF_FFFF).to_be_bytes()[1..]);
            out.extend_from_slice(&(payload.len() as u32 & 0xFF_FFFF).to_be_bytes()[1..]);
            out.push(mtype);
            out.extend_from_slice(&stream_id.to_le_bytes());
        } else {
            out.push(0xC0 | (csid & 0x3F));
        }
        out.extend_from_slice(part);
        pos = end;
        first = false;
        if pos >= payload.len() {
            break;
        }
    }
    out
}

fn read_exact<S: Read>(stream: &mut S, n: usize, buf: &mut Vec<u8>) -> std::io::Result<Vec<u8>> {
    while buf.len() < n {
        let mut tmp = [0u8; 65536];
        let read = stream.read(&mut tmp)?;
        if read == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "eof during handshake",
            ));
        }
        buf.extend_from_slice(&tmp[..read]);
    }
    let out: Vec<u8> = buf.drain(..n).collect();
    Ok(out)
}

fn wait_for<S: Read>(stream: &mut S, buf: &mut Vec<u8>, marker: &[u8], timeout_secs: u64) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_secs(timeout_secs);
    let mut tmp = [0u8; 65536];
    while std::time::Instant::now() < deadline {
        if buf.windows(marker.len()).any(|w| w == marker) {
            return true;
        }
        match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&tmp[..n]),
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(_) => break,
        }
    }
    buf.windows(marker.len()).any(|w| w == marker)
}

fn avc_seq_header(sps: &[u8], pps: &[u8]) -> Vec<u8> {
    let mut out = vec![
        0x17, 0x00, 0x00, 0x00, 0x00, 0x01, sps[1], sps[2], sps[3], 0xFF, 0xE1,
    ];
    out.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    out.extend_from_slice(sps);
    out.push(0x01);
    out.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    out.extend_from_slice(pps);
    out
}

fn generate_keyframe() -> Option<(Vec<u8>, Vec<u8>, Vec<u8>)> {
    // One real IDR access unit (plus SPS/PPS) from lavfi via libx264.
    // Media generation delegates to ffmpeg; TLS/RTMP transport stays in-process.
    let ffmpeg = std::env::var("FFMPEG_BIN")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| {
            let bundled = std::env::var_os("HOME")
                .map(|h| Path::new(&h).join(".local/opt/ffmpeg/ffmpeg"))
                .unwrap_or_default();
            if bundled.exists() {
                bundled.to_string_lossy().into_owned()
            } else {
                "ffmpeg".to_string()
            }
        });
    let output = Command::new(&ffmpeg)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=320x180:rate=25",
            "-frames:v",
            "1",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-pix_fmt",
            "yuv420p",
            "-f",
            "h264",
            "-",
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let raw = output.stdout;
    let mut nals: Vec<&[u8]> = Vec::new();
    let mut i = 0usize;
    while i + 3 <= raw.len() {
        let (start, sc) = if raw[i..].starts_with(&[0, 0, 0, 1]) {
            (i, 4)
        } else if raw[i..].starts_with(&[0, 0, 1]) {
            (i, 3)
        } else {
            i += 1;
            continue;
        };
        let mut k = start + sc;
        while k + 3 <= raw.len()
            && !(raw[k..].starts_with(&[0, 0, 0, 1]) || raw[k..].starts_with(&[0, 0, 1]))
        {
            k += 1;
        }
        nals.push(&raw[start + sc..k]);
        i = k;
    }
    let sps = nals
        .iter()
        .find(|n| !n.is_empty() && n[0] & 0x1F == 7)?
        .to_vec();
    let pps = nals
        .iter()
        .find(|n| !n.is_empty() && n[0] & 0x1F == 8)?
        .to_vec();
    let mut idr = Vec::new();
    for n in nals.iter().filter(|n| !n.is_empty() && n[0] & 0x1F == 5) {
        idr.extend_from_slice(&(n.len() as u32).to_be_bytes());
        idr.extend_from_slice(n);
    }
    let mut frame = vec![0x17, 0x01, 0x00, 0x00, 0x00];
    frame.extend_from_slice(&idr);
    Some((sps, pps, frame))
}

#[allow(deprecated)]
pub fn run(host: &str, port: u16, stream: &str) -> i32 {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let config = rustls::ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(std::sync::Arc::new(NoVerifier))
        .with_no_client_auth();
    let server_name =
        rustls::pki_types::ServerName::try_from("localhost").expect("localhost server name");
    let mut addrs = match (host, port).to_socket_addrs() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("resolve {host}:{port}: {e}");
            return 1;
        }
    };
    let addr = match addrs.next() {
        Some(a) => a,
        None => {
            eprintln!("resolve {host}:{port}: no addresses");
            return 1;
        }
    };
    let tcp = match TcpStream::connect_timeout(&addr, Duration::from_secs(10)) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("connect {host}:{port}: {e}");
            return 1;
        }
    };
    let conn = match rustls::ClientConnection::new(std::sync::Arc::new(config), server_name) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("tls config: {e}");
            return 1;
        }
    };
    let mut sock = rustls::StreamOwned::new(conn, tcp);
    let mut buf: Vec<u8> = Vec::new();
    // C0 + C1: version 3, timestamp, zero, random.
    let mut c1: Vec<u8> = Vec::with_capacity(1536);
    c1.extend_from_slice(&0u32.to_be_bytes());
    c1.extend_from_slice(&[0u8; 4]);
    for _ in 0..5 {
        c1.extend(0..=255u8);
    }
    c1.extend(0..248u8);
    debug_assert_eq!(c1.len(), 1536);
    if let Err(e) = sock.write_all(&[0x03]).and_then(|_| sock.write_all(&c1)) {
        eprintln!("handshake write: {e}");
        return 1;
    }
    let s01 = match read_exact(&mut sock, 1537, &mut buf) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("handshake read: {e}");
            return 1;
        }
    };
    let s1 = &s01[1..];
    if sock.write_all(s1).is_err() {
        eprintln!("FAIL write C2");
        return 1;
    }
    if read_exact(&mut sock, 1536, &mut buf).is_err() {
        eprintln!("FAIL short S2");
        return 1;
    }
    println!("RTMPS handshake ok");
    let tc_url = format!("rtmps://{host}:{port}/live");
    let connect = amf_values(&[
        AmfVal::Str("connect".into()),
        AmfVal::Num(1.0),
        AmfVal::Raw(amf_obj(&[
            ("app", amf_str("live")),
            ("tcUrl", amf_str(&tc_url)),
        ])),
    ]);
    if sock.write_all(&chunk(3, 20, 0, 0, &connect)).is_err() {
        return 1;
    }
    if !wait_for(&mut sock, &mut buf, b"_result", 8) {
        println!("FAIL no connect _result");
        return 1;
    }
    let create = amf_values(&[
        AmfVal::Str("createStream".into()),
        AmfVal::Num(2.0),
        AmfVal::Null,
    ]);
    if sock.write_all(&chunk(3, 20, 0, 0, &create)).is_err() {
        return 1;
    }
    if !wait_for(&mut sock, &mut buf, b"_result", 8) {
        println!("FAIL no createStream _result");
        return 1;
    }
    let publish = amf_values(&[
        AmfVal::Str("publish".into()),
        AmfVal::Num(3.0),
        AmfVal::Null,
        AmfVal::Str(stream.to_string()),
        AmfVal::Str("live".into()),
    ]);
    if sock.write_all(&chunk(3, 20, 0, 0, &publish)).is_err() {
        return 1;
    }
    if !wait_for(&mut sock, &mut buf, b"Publish.Start", 8) {
        println!("FAIL no Publish.Start");
        return 1;
    }
    println!("RTMPS publish started");
    // Negotiate 4096-byte chunks (protocol control stream 2, type 1);
    // receivers default to 128 and would desync on our larger chunks.
    if sock
        .write_all(&chunk(2, 1, 0, 0, &4096u32.to_be_bytes()))
        .is_err()
    {
        return 1;
    }
    let Some((sps, pps, frame)) = generate_keyframe() else {
        eprintln!("FAIL generate keyframe");
        return 1;
    };
    if sock
        .write_all(&chunk(6, 9, 1, 0, &avc_seq_header(&sps, &pps)))
        .is_err()
    {
        return 1;
    }
    println!("RTMPS sending real keyframes at 5 fps until killed");
    // Keep sending while the caller pulls the mount over RTSP; the
    // caller kills this process when its check finishes.
    let mut ts: u32 = 0;
    loop {
        if let Err(e) = sock.write_all(&chunk(6, 9, 1, ts, &frame)) {
            println!("RTMPS send loop ended: {e}");
            return 1;
        }
        ts = ts.wrapping_add(200);
        std::thread::sleep(Duration::from_millis(200));
    }
}
