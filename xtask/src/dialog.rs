use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::Path;
use std::time::Duration;

// Raw RTSP dialogue probes (port of scripts/rtsp-live555-check/dialog.py,
// assert_dialog.py and auth_probe.py). Servers are started externally; this
// module only speaks RTSP/1.0 over TCP (plus raw interleaved-frame skipping)
// and records one JSON line per probe.

pub struct Conn {
    stream: TcpStream,
    buf: Vec<u8>,
    cseq: u32,
    skipped: usize,
}

pub type Resp = (u16, String, HashMap<String, String>, Vec<u8>, usize);

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

impl Conn {
    pub fn connect(host: &str, port: u16) -> Result<Conn, String> {
        let mut addrs = (host, port)
            .to_socket_addrs()
            .map_err(|e| format!("resolve {host}:{port}: {e}"))?;
        let addr = addrs
            .next()
            .ok_or_else(|| format!("resolve {host}:{port}: no addresses"))?;
        let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5))
            .map_err(|e| format!("connect {host}:{port}: {e}"))?;
        Ok(Conn {
            stream,
            buf: Vec::new(),
            cseq: 0,
            skipped: 0,
        })
    }

    fn fill(&mut self) -> Result<(), String> {
        let mut chunk = [0u8; 65536];
        let n = self.stream.read(&mut chunk).map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("EOFError: connection closed".to_string());
        }
        self.buf.extend_from_slice(&chunk[..n]);
        Ok(())
    }

    #[allow(clippy::type_complexity)]
    pub fn read_response(
        &mut self,
    ) -> Result<(u16, String, HashMap<String, String>, Vec<u8>), String> {
        self.stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .ok();
        loop {
            // Skip complete interleaved `$` frames (media may precede the
            // response, as live555 does after PLAY).
            while self.buf.first() == Some(&b'$') && self.buf.len() >= 4 {
                let flen = u16::from_be_bytes([self.buf[2], self.buf[3]]) as usize + 4;
                if self.buf.len() < flen {
                    break;
                }
                self.buf.drain(..flen);
                self.skipped += 1;
            }
            if self.buf.first() == Some(&b'$') {
                self.fill()?;
                continue;
            }
            let Some(end) = find_subslice(&self.buf, b"\r\n\r\n") else {
                if self.buf.len() > 65536 {
                    return Err("ValueError: header too large".to_string());
                }
                self.fill()?;
                continue;
            };
            let head = String::from_utf8_lossy(&self.buf[..end]).into_owned();
            let lines: Vec<&str> = head.split("\r\n").collect();
            let mut headers: HashMap<String, String> = HashMap::new();
            for line in &lines[1..] {
                if let Some((k, v)) = line.split_once(':') {
                    headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
                }
            }
            let clen: usize = headers
                .get("content-length")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            if self.buf.len() < end + 4 + clen {
                self.fill()?;
                continue;
            }
            let body: Vec<u8> = self.buf[end + 4..end + 4 + clen].to_vec();
            self.buf.drain(..end + 4 + clen);
            let first = lines.first().copied().unwrap_or_default().to_string();
            let status: u16 = first
                .split(' ')
                .nth(1)
                .and_then(|p| p.parse().ok())
                .unwrap_or(0);
            return Ok((status, first, headers, body));
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn request(
        &mut self,
        method: &str,
        url: &str,
        extra: &[String],
        body: &[u8],
        version: &str,
        cseq_opt: Option<u32>,
        content_type: Option<&str>,
    ) -> Result<Resp, String> {
        let cseq = match cseq_opt {
            Some(c) => c,
            None => {
                self.cseq += 1;
                self.cseq
            }
        };
        let mut lines: Vec<String> =
            vec![format!("{method} {url} {version}"), format!("CSeq: {cseq}")];
        lines.extend(extra.iter().cloned());
        if let Some(ct) = content_type {
            lines.push(format!("Content-Type: {ct}"));
        }
        if !body.is_empty() || content_type.is_some() {
            lines.push(format!("Content-Length: {}", body.len()));
        }
        let mut wire = lines.join("\r\n").into_bytes();
        wire.extend_from_slice(b"\r\n\r\n");
        wire.extend_from_slice(body);
        let skipped0 = self.skipped;
        self.stream.write_all(&wire).map_err(|e| e.to_string())?;
        let (status, first, headers, rbody) = self.read_response()?;
        Ok((status, first, headers, rbody, self.skipped - skipped0))
    }
}

fn emit(
    out: &mut dyn Write,
    label: &str,
    probe: &str,
    status: Option<u16>,
    note: &str,
    extra: serde_json::Value,
) {
    let mut rec = serde_json::json!({
        "target": label,
        "probe": probe,
        "status": status,
        "note": note,
    });
    if let (serde_json::Value::Object(map), serde_json::Value::Object(extra)) = (&mut rec, extra) {
        for (k, v) in extra {
            map.insert(k, v);
        }
    }
    let _ = writeln!(out, "{}", rec);
}

fn keep_headers(headers: &HashMap<String, String>, keys: &[&str]) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    for k in keys {
        if let Some(v) = headers.get(*k) {
            map.insert((*k).to_string(), serde_json::Value::String(v.clone()));
        }
    }
    serde_json::Value::Object(map)
}

/// Mirror of dialog.py `rec`: emit one record; return (status, headers, body).
fn record(
    out: &mut dyn Write,
    label: &str,
    probe: &str,
    res: Result<Resp, String>,
) -> (Option<u16>, HashMap<String, String>, Vec<u8>) {
    match res {
        Ok((status, first, headers, body, skipped)) => {
            let keep = keep_headers(
                &headers,
                &[
                    "public",
                    "session",
                    "transport",
                    "range",
                    "www-authenticate",
                    "content-base",
                    "server",
                ],
            );
            emit(
                out,
                label,
                probe,
                Some(status),
                &first,
                serde_json::json!({"headers": keep, "skipped": skipped, "body_len": body.len()}),
            );
            (Some(status), headers, body)
        }
        Err(e) => {
            emit(out, label, probe, None, &e, serde_json::json!({}));
            (None, HashMap::new(), Vec::new())
        }
    }
}

pub fn track_urls(base: &str, sdp: &str, headers: &HashMap<String, String>) -> Vec<String> {
    let cbase = headers
        .get("content-base")
        .or_else(|| headers.get("content-location"))
        .map(|s| s.as_str())
        .unwrap_or(base)
        .to_string();
    let mut session_control: Option<String> = None;
    let mut urls: Vec<String> = Vec::new();
    let mut in_media = false;
    for line in sdp.split("\r\n") {
        if line.starts_with("m=") {
            in_media = true;
        } else if let Some(ctl) = line.strip_prefix("a=control:") {
            let ctl = ctl.trim();
            if !in_media {
                session_control = Some(ctl.to_string());
            } else if ctl == "*" || ctl.is_empty() {
                urls.push(cbase.clone());
            } else if ctl.contains("://") {
                urls.push(ctl.to_string());
            } else if ctl.starts_with('/') {
                let origin: Vec<&str> = cbase.splitn(4, '/').take(3).collect();
                urls.push(format!("{}{}", origin.join("/"), ctl));
            } else {
                let prefix = match &session_control {
                    Some(p) if p != "*" => p.clone(),
                    _ => String::new(),
                };
                let mid = if prefix.is_empty() {
                    String::new()
                } else {
                    format!("{prefix}/")
                };
                urls.push(format!("{}/{}{}", cbase.trim_end_matches('/'), mid, ctl));
            }
        }
    }
    urls
}

fn describe_no_cseq(c: &mut Conn, base: &str) -> Result<Resp, String> {
    let wire = format!("DESCRIBE {base} RTSP/1.0\r\nAccept: application/sdp\r\n\r\n");
    let sk0 = c.skipped;
    c.stream
        .write_all(wire.as_bytes())
        .map_err(|e| e.to_string())?;
    let (status, first, headers, body) = c.read_response()?;
    Ok((status, first, headers, body, c.skipped - sk0))
}

fn one_shot<F: FnOnce(&mut Conn) -> Result<Resp, String>>(
    host: &str,
    port: u16,
    f: F,
) -> Result<Resp, String> {
    let mut c = Conn::connect(host, port)?;

    f(&mut c)
}

fn tcp_flow(
    out: &mut dyn Write,
    label: &str,
    host: &str,
    port: u16,
    base: &str,
    tracks: &[String],
) -> Result<Resp, String> {
    let mut c = Conn::connect(host, port)?;

    (|| -> Result<Resp, String> {
        c.request("OPTIONS", base, &[], b"", "RTSP/1.0", None, None)?;
        c.request(
            "DESCRIBE",
            base,
            &["Accept: application/sdp".into()],
            b"",
            "RTSP/1.0",
            None,
            None,
        )?;
        if tracks.is_empty() {
            return Err("ValueError: no tracks".to_string());
        }
        let (st, first, hd, _, _) = c.request(
            "SETUP",
            &tracks[0],
            &["Transport: RTP/AVP/TCP;unicast;interleaved=0-1".into()],
            b"",
            "RTSP/1.0",
            None,
            None,
        )?;
        let session = hd
            .get("session")
            .map(|s| s.split(';').next().unwrap_or_default().trim().to_string())
            .unwrap_or_default();
        emit(
            out,
            label,
            "setup_tcp",
            Some(st),
            &first,
            serde_json::json!({"headers": keep_headers(&hd, &["session", "transport"])}),
        );
        let extra: Vec<String> = if session.is_empty() {
            Vec::new()
        } else {
            vec![format!("Session: {session}")]
        };
        let (st, first, _hd, _b, sk) =
            c.request("PLAY", base, &extra, b"", "RTSP/1.0", None, None)?;
        emit(
            out,
            label,
            "play_tcp",
            Some(st),
            &first,
            serde_json::json!({"skipped": sk}),
        );
        let (st, first, hd, _b, sk) =
            c.request("TEARDOWN", base, &extra, b"", "RTSP/1.0", None, None)?;
        emit(
            out,
            label,
            "teardown_tcp",
            Some(st),
            &first,
            serde_json::json!({"skipped": sk}),
        );
        Ok((st, first, hd, Vec::new(), sk))
    })()
}

pub fn suite(label: &str, host: &str, port: u16, path: &str, out_path: &Path) {
    let file = std::fs::File::create(out_path).expect("create dialog jsonl");
    let mut out = std::io::BufWriter::new(file);
    let urlhost = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    let base = format!("rtsp://{urlhost}:{port}{path}");
    let acc = ["Accept: application/sdp".to_string()];
    // ---- stateless probes (fresh connection each) ----
    record(
        &mut out,
        label,
        "options_star",
        one_shot(host, port, |c| {
            c.request("OPTIONS", "*", &[], b"", "RTSP/1.0", None, None)
        }),
    );
    record(
        &mut out,
        label,
        "options_url",
        one_shot(host, port, |c| {
            c.request("OPTIONS", &base, &[], b"", "RTSP/1.0", None, None)
        }),
    );
    record(
        &mut out,
        label,
        "options_rtsp2",
        one_shot(host, port, |c| {
            c.request("OPTIONS", &base, &[], b"", "RTSP/2.0", None, None)
        }),
    );
    let (st, hd, sdp_body) = record(
        &mut out,
        label,
        "describe_agg",
        one_shot(host, port, |c| {
            c.request("DESCRIBE", &base, &acc, b"", "RTSP/1.0", None, None)
        }),
    );
    let sdp = String::from_utf8_lossy(&sdp_body).into_owned();
    let tracks: Vec<String> = if st == Some(200) {
        track_urls(&base, &sdp, &hd)
    } else {
        Vec::new()
    };
    let track0 = tracks
        .first()
        .cloned()
        .unwrap_or_else(|| format!("{base}/track1"));
    let summary: String = sdp
        .split("\r\n")
        .filter(|l| {
            [
                "m=",
                "a=control",
                "a=range",
                "a=type",
                "a=rtpmap",
                "a=fmtp",
                "a=framerate",
            ]
            .iter()
            .any(|p| l.starts_with(p))
        })
        .collect::<Vec<_>>()
        .join(" ");
    emit(
        &mut out,
        label,
        "sdp_summary",
        st,
        &summary.chars().take(600).collect::<String>(),
        serde_json::json!({}),
    );
    record(
        &mut out,
        label,
        "describe_track",
        one_shot(host, port, |c| {
            c.request("DESCRIBE", &track0, &acc, b"", "RTSP/1.0", None, None)
        }),
    );
    record(
        &mut out,
        label,
        "describe_missing",
        one_shot(host, port, |c| {
            c.request(
                "DESCRIBE",
                &format!("{base}-missing"),
                &acc,
                b"",
                "RTSP/1.0",
                None,
                None,
            )
        }),
    );
    record(
        &mut out,
        label,
        "describe_bad_accept",
        one_shot(host, port, |c| {
            c.request(
                "DESCRIBE",
                &base,
                &["Accept: application/foo".into()],
                b"",
                "RTSP/1.0",
                None,
                None,
            )
        }),
    );
    record(
        &mut out,
        label,
        "describe_rtsp2",
        one_shot(host, port, |c| {
            c.request("DESCRIBE", &base, &acc, b"", "RTSP/2.0", None, None)
        }),
    );
    record(
        &mut out,
        label,
        "describe_no_cseq",
        one_shot(host, port, |c| describe_no_cseq(c, &base)),
    );
    record(
        &mut out,
        label,
        "unknown_method",
        one_shot(host, port, |c| {
            c.request("FROBNICATE", &base, &[], b"", "RTSP/1.0", None, None)
        }),
    );
    record(
        &mut out,
        label,
        "play_without_setup",
        one_shot(host, port, |c| {
            c.request(
                "PLAY",
                &base,
                &["Session: deadbeef".into()],
                b"",
                "RTSP/1.0",
                None,
                None,
            )
        }),
    );
    record(
        &mut out,
        label,
        "setup_bad_transport_port",
        one_shot(host, port, |c| {
            c.request(
                "SETUP",
                &track0,
                &["Transport: RTP/AVP;unicast;client_port=abc-def".into()],
                b"",
                "RTSP/1.0",
                None,
                None,
            )
        }),
    );
    record(
        &mut out,
        label,
        "setup_unknown_track",
        one_shot(host, port, |c| {
            c.request(
                "SETUP",
                &format!("{base}/nosuchtrack"),
                &["Transport: RTP/AVP;unicast;client_port=41000-41001".into()],
                b"",
                "RTSP/1.0",
                None,
                None,
            )
        }),
    );
    record(
        &mut out,
        label,
        "setup_missing_transport",
        one_shot(host, port, |c| {
            c.request("SETUP", &track0, &[], b"", "RTSP/1.0", None, None)
        }),
    );
    // ---- session flow over UDP ----
    session_flow(&mut out, label, host, port, &base, &tracks);
    // ---- TCP interleaved flow (single track) ----
    let res = tcp_flow(&mut out, label, host, port, &base, &tracks);
    record(&mut out, label, "setup_tcp_interleaved_flow", res);
    let _ = out.flush();
}

fn session_flow(
    out: &mut dyn Write,
    label: &str,
    host: &str,
    port: u16,
    base: &str,
    tracks: &[String],
) {
    let acc = ["Accept: application/sdp".to_string()];
    let run = |out: &mut dyn Write| -> Result<(), String> {
        let mut c = Conn::connect(host, port)?;
        c.request("OPTIONS", base, &[], b"", "RTSP/1.0", None, None)?;
        c.request("DESCRIBE", base, &acc, b"", "RTSP/1.0", None, None)?;
        let mut session: Option<String> = None;
        for (i, turl) in tracks.iter().enumerate() {
            let portpair = 41000 + (i as u32) * 2;
            let (st, first, hd, _, _) = c.request(
                "SETUP",
                turl,
                &[format!(
                    "Transport: RTP/AVP;unicast;client_port={portpair}-{}",
                    portpair + 1
                )],
                b"",
                "RTSP/1.0",
                None,
                None,
            )?;
            emit(
                out,
                label,
                &format!("setup_track{i}"),
                Some(st),
                &first,
                serde_json::json!({"headers": keep_headers(&hd, &["session", "transport"])}),
            );
            if let Some(s) = hd.get("session") {
                session = Some(s.split(';').next().unwrap_or_default().trim().to_string());
            }
        }
        if let Some(session) = &session {
            let shead = [format!("Session: {session}")];
            let (st, first, hd, _, sk) =
                c.request("PLAY", base, &shead, b"", "RTSP/1.0", None, None)?;
            emit(
                out,
                label,
                "play_agg",
                Some(st),
                &first,
                serde_json::json!({"headers": keep_headers(&hd, &["range", "session"]), "skipped": sk}),
            );
            let (st, first, _, _, _) =
                c.request("GET_PARAMETER", base, &shead, b"", "RTSP/1.0", None, None)?;
            emit(
                out,
                label,
                "get_parameter_session",
                Some(st),
                &first,
                serde_json::json!({}),
            );
            let (st, first, _, body, _) =
                c.request("GET_PARAMETER", base, &[], b"", "RTSP/1.0", None, None)?;
            emit(
                out,
                label,
                "get_parameter_nosession",
                Some(st),
                &first,
                serde_json::json!({"body": String::from_utf8_lossy(&body[..body.len().min(60)]).into_owned()}),
            );
            let (st, first, _, _, _) = c.request(
                "SET_PARAMETER",
                base,
                &shead,
                b"x-test: 1\r\n",
                "RTSP/1.0",
                None,
                Some("text/parameters"),
            )?;
            emit(
                out,
                label,
                "set_parameter",
                Some(st),
                &first,
                serde_json::json!({}),
            );
            let (st, first, _, _, _) =
                c.request("PAUSE", base, &shead, b"", "RTSP/1.0", None, None)?;
            emit(out, label, "pause", Some(st), &first, serde_json::json!({}));
            for (name, rng) in [
                ("play_now", "npt=now-"),
                ("play_bounded", "npt=0.000-3.000"),
                ("play_seek5", "npt=5-"),
                ("play_clock_past", "clock=20200101T000000Z-"),
            ] {
                let extra = [format!("Session: {session}"), format!("Range: {rng}")];
                let (st, first, hd, _, _) =
                    c.request("PLAY", base, &extra, b"", "RTSP/1.0", None, None)?;
                emit(
                    out,
                    label,
                    name,
                    Some(st),
                    &first,
                    serde_json::json!({"headers": keep_headers(&hd, &["range"])}),
                );
            }
            let (st, first, _, _, _) =
                c.request("TEARDOWN", base, &shead, b"", "RTSP/1.0", None, None)?;
            emit(
                out,
                label,
                "teardown",
                Some(st),
                &first,
                serde_json::json!({}),
            );
        }
        Ok(())
    };
    if let Err(e) = run(out) {
        emit(
            out,
            label,
            "session_flow_error",
            None,
            &e,
            serde_json::json!({}),
        );
    }
}

// ---- assert_dialog (port of assert_dialog.py) ----

const COMMON: [(&str, i64); 20] = [
    ("options_star", 200),
    ("options_url", 200),
    ("describe_agg", 200),
    ("describe_track", 404),
    ("describe_missing", 404),
    ("describe_no_cseq", 400),
    ("play_without_setup", 454),
    ("setup_unknown_track", 404),
    ("setup_missing_transport", 461),
    ("setup_track0", 200),
    ("play_agg", 200),
    ("get_parameter_session", 200),
    ("set_parameter", 200),
    ("pause", 200),
    ("play_now", 200),
    ("play_bounded", 200),
    ("teardown", 200),
    ("setup_tcp", 200),
    ("play_tcp", 200),
    ("teardown_tcp", 200),
];

const RTFLOW_ONLY: [(&str, i64); 8] = [
    ("options_rtsp2", 505),
    ("describe_rtsp2", 505),
    ("describe_bad_accept", 406),
    ("unknown_method", 501),
    ("setup_bad_transport_port", 461),
    ("get_parameter_nosession", 200),
    ("play_seek5", 457),
    ("play_clock_past", 457),
];

const LIVE555_ONLY: [(&str, i64); 8] = [
    ("options_rtsp2", 200),
    ("describe_rtsp2", 200),
    ("describe_bad_accept", 200),
    ("unknown_method", 405),
    ("setup_bad_transport_port", 200),
    ("get_parameter_nosession", 454),
    ("play_seek5", 200),
    ("play_clock_past", 200),
];

fn load_jsonl(path: &Path) -> HashMap<String, serde_json::Value> {
    let mut out: HashMap<String, serde_json::Value> = HashMap::new();
    if let Ok(text) = std::fs::read_to_string(path) {
        for line in text.lines() {
            if line.trim().is_empty() {
                continue;
            }
            if let Ok(rec) = serde_json::from_str::<serde_json::Value>(line)
                && let Some(probe) = rec.get("probe").and_then(|v| v.as_str())
            {
                out.insert(probe.to_string(), rec);
            }
        }
    }
    out
}

fn fmt_got(v: Option<&serde_json::Value>) -> String {
    match v {
        Some(serde_json::Value::Number(n)) => n.to_string(),
        Some(_) => "None".to_string(),
        None => "None".to_string(),
    }
}

/// Write the assertion report to `out_path`; return (exit_code, report_text).
#[allow(clippy::type_complexity)]
pub fn assert_dialogs(l5mkv: &Path, l5264: &Path, rtflow: &Path, out_path: &Path) -> (i32, String) {
    type Recs = HashMap<String, serde_json::Value>;
    let targets: Vec<(&str, &[(&str, i64)], Recs)> = vec![
        ("live555-mkv", &LIVE555_ONLY, load_jsonl(l5mkv)),
        ("live555-264", &LIVE555_ONLY, load_jsonl(l5264)),
        ("rtflow", &RTFLOW_ONLY, load_jsonl(rtflow)),
    ];
    let mut failures = 0i32;
    let mut checks = 0i32;
    let mut report: Vec<String> = Vec::new();
    fn expect(
        report: &mut Vec<String>,
        failures: &mut i32,
        checks: &mut i32,
        target: &str,
        recs: &Recs,
        probe: &str,
        want: i64,
    ) {
        *checks += 1;
        let got_val = recs.get(probe).and_then(|r| r.get("status"));
        let got = got_val.and_then(|v| v.as_i64());
        let ok = got == Some(want);
        if !ok {
            *failures += 1;
        }
        report.push(format!(
            "{} {target} {probe} want={want} got={}",
            if ok { "PASS" } else { "FAIL" },
            fmt_got(got_val)
        ));
    }
    for (name, specific, recs) in &targets {
        for (probe, want) in COMMON {
            expect(
                &mut report,
                &mut failures,
                &mut checks,
                name,
                recs,
                probe,
                want,
            );
        }
        for &(probe, want) in *specific {
            expect(
                &mut report,
                &mut failures,
                &mut checks,
                name,
                recs,
                probe,
                want,
            );
        }
    }
    // live555 flushes interleaved media before its PLAY response (its own
    // client demuxes it); rtflow answers first. Pin both facts.
    checks += 1;
    let l5_skip = targets[0]
        .2
        .get("play_tcp")
        .and_then(|r| r.get("skipped"))
        .and_then(|v| v.as_i64());
    if l5_skip.map(|n| n >= 1).unwrap_or(false) {
        report.push(format!(
            "PASS live555-mkv play_tcp skipped>=1 got={}",
            l5_skip.unwrap()
        ));
    } else {
        failures += 1;
        report.push(format!(
            "FAIL live555-mkv play_tcp skipped>=1 got={}",
            fmt_got(targets[0].2.get("play_tcp").and_then(|r| r.get("skipped")))
        ));
    }
    checks += 1;
    let rt_skip = targets[2]
        .2
        .get("play_tcp")
        .and_then(|r| r.get("skipped"))
        .and_then(|v| v.as_i64());
    if rt_skip == Some(0) {
        report.push("PASS rtflow play_tcp skipped==0 got=0".to_string());
    } else {
        failures += 1;
        report.push(format!(
            "FAIL rtflow play_tcp skipped==0 got={}",
            fmt_got(targets[2].2.get("play_tcp").and_then(|r| r.get("skipped")))
        ));
    }
    report.push(format!("DIALOG_ASSERT checks={checks} failures={failures}"));
    let text = report.join("\n") + "\n";
    let _ = std::fs::write(out_path, &text);
    (if failures == 0 { 0 } else { 1 }, text)
}

// ---- auth probe (port of auth_probe.py) ----

fn md5_hex(input: &str) -> String {
    use md5::Digest;
    let mut h = md5::Md5::new();
    h.update(input.as_bytes());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn exchange(req_lines: &[String]) -> String {
    let mut addrs = match ("127.0.0.1", 8554u16).to_socket_addrs() {
        Ok(a) => a,
        Err(_) => return String::new(),
    };
    let Some(addr) = addrs.next() else {
        return String::new();
    };
    let Ok(mut s) = TcpStream::connect_timeout(&addr, Duration::from_secs(5)) else {
        return String::new();
    };
    let wire = req_lines.join("\r\n") + "\r\n\r\n";
    if s.write_all(wire.as_bytes()).is_err() {
        return String::new();
    }
    s.set_read_timeout(Some(Duration::from_secs(3))).ok();
    let mut data: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 65536];
    loop {
        if find_subslice(&data, b"\r\n\r\n").is_some() {
            break;
        }
        match s.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => data.extend_from_slice(&chunk[..n]),
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(&data).into_owned()
}

fn first_line(text: &str) -> &str {
    text.split("\r\n").next().unwrap_or_default()
}

/// Return the four auth-probe lines (CHALLENGE / WWW-Authenticate /
/// AUTHENTICATED / WRONG-PASSWORD), trailing newline included.
pub fn auth_probe() -> String {
    let uri = "rtsp://127.0.0.1:8554/live/bench";
    let resp = exchange(&[
        format!("DESCRIBE {uri} RTSP/1.0"),
        "CSeq: 1".into(),
        "Accept: application/sdp".into(),
    ]);
    let mut out = format!("CHALLENGE: {}\n", first_line(&resp));
    let digest_part: Option<String> = resp.find("Digest ").map(|i| {
        let rest = &resp[i + 7..];
        rest.split("\r\n").next().unwrap_or_default().to_string()
    });
    match &digest_part {
        Some(params_text) => out.push_str(&format!("WWW-Authenticate: Digest {params_text}\n")),
        None => {
            out.push_str("WWW-Authenticate: NONE\n");
            return out;
        }
    }
    let params_text = digest_part.unwrap();
    let mut params: HashMap<String, String> = HashMap::new();
    {
        let bytes: Vec<char> = params_text.chars().collect();
        let mut i = 0usize;
        while i < bytes.len() {
            while i < bytes.len() && !(bytes[i].is_alphanumeric() || bytes[i] == '_') {
                i += 1;
            }
            let start = i;
            while i < bytes.len() && (bytes[i].is_alphanumeric() || bytes[i] == '_') {
                i += 1;
            }
            let key: String = bytes[start..i].iter().collect();
            if key.is_empty() || i >= bytes.len() || bytes[i] != '=' {
                continue;
            }
            i += 1;
            if i >= bytes.len() || bytes[i] != '"' {
                continue;
            }
            i += 1;
            let vstart = i;
            while i < bytes.len() && bytes[i] != '"' {
                i += 1;
            }
            let value: String = bytes[vstart..i].iter().collect();
            if i < bytes.len() {
                i += 1;
            }
            params.insert(key, value);
        }
    }
    let realm = params.get("realm").cloned().unwrap_or_default();
    let nonce = params.get("nonce").cloned().unwrap_or_default();
    let qop = params
        .get("qop")
        .cloned()
        .unwrap_or_else(|| "auth".to_string());
    let (user, pw) = ("alice", "secret");
    let ha1 = md5_hex(&format!("{user}:{realm}:{pw}"));
    let ha2 = md5_hex(&format!("DESCRIBE:{uri}"));
    let (nc, cnonce) = ("00000001", "0a4f113b");
    let (response, auth) = if qop == "auth" {
        let response = md5_hex(&format!("{ha1}:{nonce}:{nc}:{cnonce}:{qop}:{ha2}"));
        let auth = format!(
            "Digest username=\"{user}\", realm=\"{realm}\", nonce=\"{nonce}\", uri=\"{uri}\", response=\"{response}\", nc={nc}, cnonce=\"{cnonce}\", qop={qop}"
        );
        (response, auth)
    } else {
        let response = md5_hex(&format!("{ha1}:{nonce}:{ha2}"));
        let auth = format!(
            "Digest username=\"{user}\", realm=\"{realm}\", nonce=\"{nonce}\", uri=\"{uri}\", response=\"{response}\""
        );
        (response, auth)
    };
    let resp2 = exchange(&[
        format!("DESCRIBE {uri} RTSP/1.0"),
        "CSeq: 2".into(),
        "Accept: application/sdp".into(),
        format!("Authorization: {auth}"),
    ]);
    out.push_str(&format!("AUTHENTICATED: {}\n", first_line(&resp2)));
    let wrong = auth.replace(&response, &"0".repeat(32));
    let resp3 = exchange(&[
        format!("DESCRIBE {uri} RTSP/1.0"),
        "CSeq: 3".into(),
        format!("Authorization: {wrong}"),
    ]);
    out.push_str(&format!("WRONG-PASSWORD: {}\n", first_line(&resp3)));
    out
}
