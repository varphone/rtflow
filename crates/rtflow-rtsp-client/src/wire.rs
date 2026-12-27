use super::*;

/// Turn a 551 response into a typed error carrying the `Unsupported` tokens.
pub(super) fn unsupported_error(method: &str, response: &Response) -> Error {
    let unsupported = response
        .headers
        .get("unsupported")
        .map(|value| {
            value
                .split(',')
                .map(str::trim)
                .filter(|token| !token.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    Error::RtspUnsupported {
        method: method.to_owned(),
        unsupported,
    }
}

pub(super) fn status_error(method: &'static str, status: u16) -> Error {
    if status == 401 || status == 403 {
        Error::Unauthorized
    } else {
        Error::RtspStatus { method, status }
    }
}

pub(super) fn unwrap_rtx(
    packet: rtflow_rtp::RtpPacket,
    track: &rtflow_media::TrackDescription,
) -> rtflow_rtp::RtpPacket {
    unwrap_rtx_config(packet, track.rtx)
}

pub(super) fn unwrap_rtx_config(
    packet: rtflow_rtp::RtpPacket,
    rtx: Option<rtflow_media::RtxConfig>,
) -> rtflow_rtp::RtpPacket {
    let Some(rtx) = rtx else {
        return packet;
    };
    if packet.header.payload_type != rtx.payload_type || packet.payload.len() < 2 {
        return packet;
    }
    let sequence = u16::from_be_bytes([
        packet.payload.first().copied().unwrap_or(0),
        packet.payload.get(1).copied().unwrap_or(0),
    ]);
    rtflow_rtp::RtpPacket {
        header: rtflow_rtp::RtpHeader {
            marker: packet.header.marker,
            payload_type: rtx.apt,
            sequence,
            timestamp: packet.header.timestamp,
            ssrc: packet.header.ssrc,
        },
        payload: packet.payload.slice(2..),
    }
}

/// Feed one packet through jitter + depacketizer reusing caller scratch
/// buffers, delivering each result via `deliver` (false = stop the loop).
/// `arrival` is the single clock reading shared by jitter, NACK and quality
/// accounting for this datagram.
pub(super) fn process_rtp_packet_at(
    packet: RtpPacket,
    arrival: std::time::Instant,
    jitter: &mut JitterBuffer,
    depacketizer: &mut Depacketizer,
    packets: &mut Vec<RtpPacket>,
    units: &mut Vec<AccessUnit>,
    deliver: &mut dyn FnMut(Result<AccessUnit>) -> bool,
) -> bool {
    jitter.push_at(packet, arrival, packets);
    deliver_packets(packets, depacketizer, units, deliver)
}

pub(super) fn process_expired_jitter(
    jitter: &mut JitterBuffer,
    depacketizer: &mut Depacketizer,
    packets: &mut Vec<RtpPacket>,
    units: &mut Vec<AccessUnit>,
    deliver: &mut dyn FnMut(Result<AccessUnit>) -> bool,
) -> bool {
    jitter.drain_expired_into(packets);
    deliver_packets(packets, depacketizer, units, deliver)
}

fn deliver_packets(
    packets: &mut Vec<RtpPacket>,
    depacketizer: &mut Depacketizer,
    units: &mut Vec<AccessUnit>,
    deliver: &mut dyn FnMut(Result<AccessUnit>) -> bool,
) -> bool {
    for packet in packets.drain(..) {
        units.clear();
        match depacketizer.push_into(packet, units) {
            Ok(()) => {
                for unit in units.drain(..) {
                    if !deliver(Ok(unit)) {
                        return false;
                    }
                }
            }
            Err(error) => {
                if !deliver(Err(error)) {
                    return false;
                }
            }
        }
    }
    true
}

pub(super) fn response_session_id(response: &Response) -> Result<String> {
    response
        .headers
        .get("session")
        .and_then(|value| value.split(';').next())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| Error::Rtsp("SETUP response has no Session".into()))
}

pub(super) fn encode_request_body(
    method: &str,
    uri: &str,
    cseq: u32,
    extra: Option<&str>,
    authorization: Option<&str>,
    body: Option<&[u8]>,
) -> Vec<u8> {
    let mut wire = format!(
        "{method} {uri} RTSP/1.0\r\nCSeq: {cseq}\r\nUser-Agent: rtflow/{}\r\n",
        env!("CARGO_PKG_VERSION")
    )
    .into_bytes();
    if let Some(value) = authorization {
        wire.extend_from_slice(b"Authorization: ");
        wire.extend_from_slice(value.as_bytes());
        wire.extend_from_slice(b"\r\n");
    }
    if let Some(value) = extra {
        wire.extend_from_slice(value.as_bytes());
    }
    wire.extend_from_slice(b"\r\n");
    if let Some(body) = body {
        wire.extend_from_slice(body);
    }
    wire
}

#[cfg(test)]
pub(super) fn encode_request(
    method: &str,
    uri: &str,
    cseq: u32,
    extra: Option<&str>,
    authorization: Option<&str>,
) -> String {
    String::from_utf8(encode_request_body(
        method,
        uri,
        cseq,
        extra,
        authorization,
        None,
    ))
    .expect("RTSP request headers are UTF-8")
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn request_with_body(
    stream: &mut ControlConnection,
    method: &str,
    uri: &str,
    cseq: u32,
    extra: Option<&str>,
    body: Option<&[u8]>,
    wait: Duration,
    credentials: Option<&Credentials>,
) -> Result<Response> {
    let mut authorization = credentials.map(basic_authorization);
    let mut response = send_request_body(
        stream,
        method,
        uri,
        cseq,
        extra,
        body,
        wait,
        authorization.as_deref(),
    )
    .await?;
    if response.status == 401
        && let (Some(credentials), Some(challenge)) =
            (credentials, response.headers.get("www-authenticate"))
    {
        let method = Method::from_str(method)?;
        let challenged = authorization_from_challenge(challenge, method, uri, credentials)?;
        if authorization.as_deref() != Some(challenged.as_str()) {
            authorization = Some(challenged);
            response = send_request_body(
                stream,
                method.as_str(),
                uri,
                cseq,
                extra,
                body,
                wait,
                authorization.as_deref(),
            )
            .await?;
        }
    }
    if response.status == 551 {
        return Err(unsupported_error(method, &response));
    }
    Ok(response)
}

pub(super) async fn request(
    stream: &mut ControlConnection,
    method: &str,
    uri: &str,
    cseq: u32,
    extra: Option<&str>,
    wait: Duration,
    credentials: Option<&Credentials>,
) -> Result<Response> {
    let mut authorization = credentials.map(basic_authorization);
    let mut response = send_request(
        stream,
        method,
        uri,
        cseq,
        extra,
        wait,
        authorization.as_deref(),
    )
    .await?;
    if response.status == 401
        && let (Some(credentials), Some(challenge)) =
            (credentials, response.headers.get("www-authenticate"))
    {
        let method = Method::from_str(method)?;
        let challenged = authorization_from_challenge(challenge, method, uri, credentials)?;
        if authorization.as_deref() != Some(challenged.as_str()) {
            authorization = Some(challenged);
            response = send_request(
                stream,
                method.as_str(),
                uri,
                cseq,
                extra,
                wait,
                authorization.as_deref(),
            )
            .await?;
        }
    }
    Ok(response)
}

pub(super) fn should_fallback_to_tcp(error: &Error) -> bool {
    match error {
        Error::Closed => true,
        Error::Io(error) => matches!(
            error.kind(),
            std::io::ErrorKind::TimedOut
                | std::io::ErrorKind::ConnectionRefused
                | std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::ConnectionAborted
        ),
        // The server refused the negotiated transport (RFC 2326 §461);
        // interleaved TCP is the standards-blessed fallback.
        Error::RtspStatus { status: 461, .. } => true,
        _ => false,
    }
}

/// Read the CSeq header of a response (if present) for pairing.
pub(super) fn candidate_headers_cseq(response: &Response) -> Option<u32> {
    response
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("cseq"))
        .and_then(|(_, value)| value.parse().ok())
}

pub(super) fn validate_response_cseq(response: &Response, cseq: u32) -> Result<()> {
    if response.headers.get("cseq").map(String::as_str) == Some(cseq.to_string().as_str()) {
        return Ok(());
    }
    // 服务端**在解析请求之前**就拒绝时会回 4xx/5xx 且不带 CSeq（典型是接入防护的
    // 503「单 IP 并发连接已达上限」）。以前这里一律报「CSeq 不匹配」，让人以为是
    // 协议错乱；把状态码与服务端给的 Reason 带出来，现场/日志能直接看出被限流了。
    if !response.headers.contains_key("cseq") && (400..=599).contains(&response.status) {
        let reason = response
            .headers
            .get("reason")
            .map(String::as_str)
            .unwrap_or("");
        return Err(Error::Rtsp(if reason.is_empty() {
            format!("服务端以 {} 拒绝连接", response.status)
        } else {
            format!("服务端以 {} 拒绝连接：{reason}", response.status)
        }));
    }
    Err(Error::Rtsp(format!(
        "RTSP 响应的 CSeq 与请求不一致（期望 {cseq}，收到 {:?}）",
        response.headers.get("cseq")
    )))
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn send_request(
    stream: &mut ControlConnection,
    method: &str,
    uri: &str,
    cseq: u32,
    extra: Option<&str>,
    wait: Duration,
    authorization: Option<&str>,
) -> Result<Response> {
    send_request_body(stream, method, uri, cseq, extra, None, wait, authorization).await
}

/// Re-queue interleaved frames captured while awaiting a response ahead of
/// any bytes that followed the response, preserving wire order for the
/// media reader (which drains `read_ahead` first via `AsyncRead`).
fn prepend_early_frames(stream: &mut ControlConnection, early: &mut bytes::BytesMut) {
    if early.is_empty() {
        return;
    }
    let mut combined = std::mem::take(early);
    combined.extend_from_slice(stream.read_ahead_mut());
    *stream.read_ahead_mut() = combined;
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn send_request_body(
    stream: &mut ControlConnection,
    method: &str,
    uri: &str,
    cseq: u32,
    extra: Option<&str>,
    body: Option<&[u8]>,
    wait: Duration,
    authorization: Option<&str>,
) -> Result<Response> {
    let wire = encode_request_body(method, uri, cseq, extra, authorization, body);
    timeout(wait, stream.write_all(&wire))
        .await
        .map_err(|_| Error::Rtsp("RTSP write timeout".into()))??;
    let mut temporary = [0u8; 4096];
    // Some servers (live555) start streaming and flush interleaved media
    // before writing the PLAY response, so `$` frames can precede the text
    // response on the wire. Demux leading frames into `early_frames` and
    // re-queue them ahead of post-response bytes on return; while a frame
    // is incomplete, wait for more transport bytes instead of parsing.
    let mut early_frames = bytes::BytesMut::new();
    loop {
        while stream.read_ahead_mut().first() == Some(&b'$') {
            let frame_len = {
                let buf = stream.read_ahead_mut();
                (buf.len() >= 4)
                    .then(|| {
                        usize::from(u16::from_be_bytes([
                            buf.get(2).copied().unwrap_or(0),
                            buf.get(3).copied().unwrap_or(0),
                        ])) + 4
                    })
                    .filter(|frame_len| buf.len() >= *frame_len)
            };
            let Some(frame_len) = frame_len else { break };
            let frame = stream.read_ahead_mut().split_to(frame_len);
            early_frames.extend_from_slice(&frame);
        }
        if stream.read_ahead_mut().first() != Some(&b'$')
            && let Some(message) = rtsp::parse(stream.read_ahead_mut(), 16 * 1024, 256 * 1024)?
        {
            match message {
                Message::Response(response) => {
                    let valid = validate_response_cseq(&response, cseq);
                    prepend_early_frames(stream, &mut early_frames);
                    valid?;
                    if response.status == 551 {
                        return Err(unsupported_error(method, &response));
                    }
                    return Ok(response);
                }
                Message::Request(request) => {
                    let cseq_header = request.headers.get("cseq").cloned().unwrap_or_default();
                    if request.method == super::Method::Redirect {
                        let location = request.headers.get("location").cloned().unwrap_or_default();
                        let reply = format!("RTSP/1.0 200 OK\r\nCSeq: {cseq_header}\r\n\r\n");
                        timeout(wait, stream.write_all(reply.as_bytes()))
                            .await
                            .map_err(|_| Error::Rtsp("RTSP write timeout".into()))??;
                        prepend_early_frames(stream, &mut early_frames);
                        return Err(if location.is_empty() {
                            Error::Rtsp("server REDIRECT without Location".into())
                        } else {
                            Error::Redirect(location)
                        });
                    }
                    // Unknown server request: answer 501 and keep waiting for
                    // the response to our own request (RFC 2326 §10.10).
                    let reply =
                        format!("RTSP/1.0 501 Not Implemented\r\nCSeq: {cseq_header}\r\n\r\n");
                    timeout(wait, stream.write_all(reply.as_bytes()))
                        .await
                        .map_err(|_| Error::Rtsp("RTSP write timeout".into()))??;
                }
                _ => {}
            }
        }
        let size = timeout(wait, stream.read_transport(&mut temporary))
            .await
            .map_err(|_| Error::Rtsp("RTSP response timeout".into()))??;
        if size == 0 {
            return Err(Error::Closed);
        }
        stream
            .read_ahead_mut()
            .extend_from_slice(temporary.get(..size).unwrap_or(&[]));
    }
}

/// Parse the `timeout=` parameter from a SETUP response Session header.
pub(super) fn response_session_timeout(response: &Response) -> Option<Duration> {
    response
        .headers
        .get("session")?
        .split(';')
        .find_map(|part| {
            let (key, value) = part.trim().split_once('=')?;
            if key.trim().eq_ignore_ascii_case("timeout") {
                value.trim().parse::<u64>().ok()
            } else {
                None
            }
        })
        .filter(|seconds| *seconds > 0)
        .map(Duration::from_secs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rtflow_media::RtxConfig;

    #[test]
    fn unwrap_rtx_restores_original_sequence_and_payload_type() {
        let packet = rtflow_rtp::RtpPacket {
            header: rtflow_rtp::RtpHeader {
                marker: true,
                payload_type: 127,
                sequence: 5,
                timestamp: 9000,
                ssrc: 99,
            },
            payload: bytes::Bytes::from_static(&[0, 100, 1, 2, 3]),
        };
        let packet = unwrap_rtx_config(packet, Some(RtxConfig::new(127, 99, 96)));
        assert_eq!(packet.header.payload_type, 96);
        assert_eq!(packet.header.sequence, 100);
        assert_eq!(packet.header.timestamp, 9000);
        assert_eq!(&packet.payload[..], &[1, 2, 3]);
    }

    #[tokio::test]
    async fn response_read_demuxes_early_interleaved_frames() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (client_io, mut server_io) = tokio::io::duplex(4096);
        let mut stream = ControlConnection::new(
            client_io,
            "127.0.0.1:5000".parse().unwrap(),
            "127.0.0.1:8554".parse().unwrap(),
        );
        let server = tokio::spawn(async move {
            let mut request = [0u8; 1024];
            let _ = server_io.read(&mut request).await;
            // live555 flushes an interleaved frame before the PLAY response.
            server_io
                .write_all(b"$\x01\x00\x02ABRTSP/1.0 200 OK\r\nCSeq: 4\r\n\r\n$\x00\x00\x02CD")
                .await
                .unwrap();
        });
        let response = send_request(
            &mut stream,
            "PLAY",
            "rtsp://127.0.0.1/media",
            4,
            None,
            Duration::from_secs(2),
            None,
        )
        .await
        .unwrap();
        server.await.unwrap();
        assert_eq!(response.status, 200);
        // Both frames survive in wire order for the media reader.
        assert_eq!(
            &stream.read_ahead_mut()[..],
            b"$\x01\x00\x02AB$\x00\x00\x02CD"
        );
    }
}
