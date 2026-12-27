//! Bounded RTSP/1.0 framing primitives.
use bytes::{Buf, BytesMut};
use rtflow_core::error::{Error, Result};
use std::{collections::BTreeMap, str::FromStr};
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Method {
    Options,
    Describe,
    Announce,
    Setup,
    Play,
    Pause,
    Record,
    Teardown,
    GetParameter,
    SetParameter,
    Redirect,
    Unsupported,
}
impl Method {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Options => "OPTIONS",
            Self::Describe => "DESCRIBE",
            Self::Announce => "ANNOUNCE",
            Self::Setup => "SETUP",
            Self::Play => "PLAY",
            Self::Pause => "PAUSE",
            Self::Record => "RECORD",
            Self::Teardown => "TEARDOWN",
            Self::GetParameter => "GET_PARAMETER",
            Self::SetParameter => "SET_PARAMETER",
            Self::Redirect => "REDIRECT",
            Self::Unsupported => "UNSUPPORTED",
        }
    }
}
impl FromStr for Method {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self> {
        match s {
            "OPTIONS" => Ok(Self::Options),
            "DESCRIBE" => Ok(Self::Describe),
            "ANNOUNCE" => Ok(Self::Announce),
            "SETUP" => Ok(Self::Setup),
            "PLAY" => Ok(Self::Play),
            "PAUSE" => Ok(Self::Pause),
            "RECORD" => Ok(Self::Record),
            "TEARDOWN" => Ok(Self::Teardown),
            "GET_PARAMETER" => Ok(Self::GetParameter),
            "SET_PARAMETER" => Ok(Self::SetParameter),
            "REDIRECT" => Ok(Self::Redirect),
            _ => Ok(Self::Unsupported),
        }
    }
}
#[derive(Clone, Debug)]
pub struct Request {
    pub method: Method,
    pub uri: String,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}
#[derive(Clone, Debug)]
pub struct Response {
    pub status: u16,
    pub reason: String,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

impl Request {
    /// Case-insensitive header lookup (parsed keys are lower-case).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

impl Response {
    /// Case-insensitive header lookup (parsed keys are lower-case).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum Message {
    Request(Request),
    Response(Response),
}
/// Peek the RTSP version token from a complete first line.
///
/// The parser only speaks RTSP/1.0; a server uses this to answer 505 (RTSP
/// Version Not Supported) instead of failing the whole connection when a
/// newer client shows up.
pub fn peek_version(input: &[u8]) -> Option<String> {
    let line_end = input.windows(2).position(|window| window == b"\r\n")?;
    let line = std::str::from_utf8(input.get(..line_end)?).ok()?;
    let parts: Vec<&str> = line.split_whitespace().collect();
    let version = if parts.first()?.starts_with("RTSP/") {
        parts.first()?
    } else {
        parts.get(2)?
    };
    Some((*version).to_string())
}
pub fn parse(input: &mut BytesMut, max_header: usize, max_body: usize) -> Result<Option<Message>> {
    let Some(pos) = input.windows(4).position(|w| w == b"\r\n\r\n") else {
        if input.len() > max_header {
            return Err(Error::Limit("RTSP header"));
        }
        return Ok(None);
    };
    let end = pos.saturating_add(4);
    if end > max_header {
        return Err(Error::Limit("RTSP header"));
    }
    let header_slice = input
        .get(..pos)
        .ok_or_else(|| Error::Rtsp("header is not UTF-8".into()))?;
    let text =
        std::str::from_utf8(header_slice).map_err(|_| Error::Rtsp("header is not UTF-8".into()))?;
    let mut lines = text.split("\r\n");
    let start = lines
        .next()
        .ok_or_else(|| Error::Rtsp("empty message".into()))?
        .to_owned();
    let mut headers = BTreeMap::new();
    for line in lines {
        let (k, v) = line
            .split_once(':')
            .ok_or_else(|| Error::Rtsp("malformed header".into()))?;
        let key = k.trim();
        if key.is_empty()
            || !key
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            || headers
                .insert(key.to_ascii_lowercase(), v.trim().to_owned())
                .is_some()
        {
            return Err(Error::Rtsp("duplicate or malformed header".into()));
        }
    }
    let len = headers
        .get("content-length")
        .map(|v| {
            v.parse::<usize>()
                .map_err(|_| Error::Rtsp("bad Content-Length".into()))
        })
        .transpose()?
        .unwrap_or(0);
    if len > max_body {
        return Err(Error::Limit("RTSP body"));
    }
    let Some(total) = end.checked_add(len) else {
        return Err(Error::Rtsp("bad Content-Length".into()));
    };
    if input.len() < total {
        return Ok(None);
    }
    let Some(body_slice) = input.get(end..total) else {
        return Ok(None);
    };
    let body = body_slice.to_vec();
    input.advance(total);
    let p: Vec<_> = start.split_whitespace().collect();
    if p.first() == Some(&"RTSP/1.0") {
        if p.len() < 3 {
            return Err(Error::Rtsp("bad status line".into()));
        }
        let status = p
            .get(1)
            .ok_or_else(|| Error::Rtsp("bad status".into()))?
            .parse()
            .map_err(|_| Error::Rtsp("bad status".into()))?;
        Ok(Some(Message::Response(Response {
            status,
            reason: p.get(2..).unwrap_or(&[]).join(" "),
            headers,
            body,
        })))
    } else {
        if p.len() != 3 || p.get(2) != Some(&"RTSP/1.0") {
            return Err(Error::Rtsp("bad request line".into()));
        }
        Ok(Some(Message::Request(Request {
            method: p
                .first()
                .copied()
                .ok_or_else(|| Error::Rtsp("bad request line".into()))?
                .parse()?,
            uri: p
                .get(1)
                .copied()
                .ok_or_else(|| Error::Rtsp("bad request line".into()))?
                .into(),
            headers,
            body,
        })))
    }
}
/// Process-wide correction from the device clock to UTC, in seconds.
///
/// Embedded boards keep *local* time in the system clock: there is no tzdata
/// and `settimeofday` is called with `utc + offset`. The RFC 2326 `Date`
/// header must be UTC, so the offset has to be subtracted here. One process
/// serves one clock, so the correction is process-global — the same shape as
/// the C server's `util_tz_offset()`; the RTSP server fills it from
/// `ServerConfig::utc_offset_secs` when it binds.
static UTC_OFFSET_SECS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

/// Set the process-wide local-to-UTC correction (seconds east of UTC).
pub fn set_utc_offset_secs(offset: i64) {
    UTC_OFFSET_SECS.store(offset, std::sync::atomic::Ordering::Relaxed);
}

/// Current process-wide local-to-UTC correction (seconds east of UTC).
pub fn utc_offset_secs() -> i64 {
    UTC_OFFSET_SECS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Current time as an IMF-fixdate (RFC 7231 §7.1.1.2), e.g.
/// `Sun, 06 Nov 1994 08:49:37 GMT`.
///
/// Shared by the RTSP `Date` header (RFC 2326 §12.18) and the HTTP `Date`
/// header so both always answer with the same UTC instant: the device clock
/// stores local time, so the process-wide correction (see
/// [`set_utc_offset_secs`]) is subtracted every time this is called — a
/// runtime timezone change is visible immediately, for existing sessions too.
pub fn http_date() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    http_date_utc(secs, utc_offset_secs())
}

/// RFC 1123 date for a device-clock timestamp, shifted by `offset` to UTC.
fn http_date_utc(secs: u64, offset: i64) -> String {
    // The device clock runs at `utc + offset`; a negative offset (west of
    // UTC) means UTC is *ahead* of the device clock.
    let secs = if offset >= 0 {
        secs.saturating_sub(offset.unsigned_abs())
    } else {
        secs.saturating_add(offset.unsigned_abs())
    };
    http_date_at(secs)
}

fn http_date_at(secs: u64) -> String {
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let rem = secs % 86_400;
    let (year, month, day) = civil_from_days(days);
    // 1970-01-01 was a Thursday.
    const WEEKDAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let weekday = WEEKDAYS
        .get(usize::try_from(days.rem_euclid(7)).unwrap_or(0))
        .copied()
        .unwrap_or("Thu");
    let month = MONTHS
        .get(usize::try_from(month.saturating_sub(1)).unwrap_or(0))
        .copied()
        .unwrap_or("Jan");
    format!(
        "{weekday}, {day:02} {month} {year:04} {:02}:{:02}:{:02} GMT",
        rem / 3_600,
        (rem % 3_600) / 60,
        rem % 60
    )
}

/// Proleptic Gregorian date from days since 1970-01-01 (Howard Hinnant).
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days.saturating_add(719_468);
    let era = (if z >= 0 { z } else { z.saturating_sub(146_096) })
        .checked_div(146_097)
        .unwrap_or(0);
    let doe = z.saturating_sub(era.saturating_mul(146_097));
    let yoe = doe
        .saturating_sub(doe.checked_div(1_460).unwrap_or(0))
        .saturating_add(doe.checked_div(36_524).unwrap_or(0))
        .saturating_sub(doe.checked_div(146_096).unwrap_or(0))
        .checked_div(365)
        .unwrap_or(0);
    let year = yoe.saturating_add(era.saturating_mul(400));
    let doy = doe.saturating_sub(
        yoe.saturating_mul(365)
            .saturating_add(yoe.checked_div(4).unwrap_or(0))
            .saturating_sub(yoe.checked_div(100).unwrap_or(0)),
    );
    let mp = doy
        .saturating_mul(5)
        .saturating_add(2)
        .checked_div(153)
        .unwrap_or(0);
    let day = doy
        .saturating_sub(
            mp.saturating_mul(153)
                .saturating_add(2)
                .checked_div(5)
                .unwrap_or(0),
        )
        .saturating_add(1);
    let month = if mp < 10 {
        mp.saturating_add(3)
    } else {
        mp.saturating_sub(9)
    };
    (
        if month <= 2 {
            year.saturating_add(1)
        } else {
            year
        },
        month,
        day,
    )
}
pub fn encode_response(r: &Response) -> Vec<u8> {
    let mut out = format!("RTSP/1.0 {} {}\r\n", r.status, r.reason);
    // RFC 2326 §12.18: a server that knows the date SHOULD include it; the
    // Server header identifies the implementation (informational, and never
    // overriding a value the caller already set).
    let mut headers = r.headers.clone();
    headers.entry("date".into()).or_insert_with(http_date);
    headers
        .entry("server".into())
        .or_insert_with(|| format!("rtflow/{}", env!("CARGO_PKG_VERSION")));
    for (k, v) in &headers {
        out.push_str(k);
        out.push_str(": ");
        out.push_str(v);
        out.push_str("\r\n")
    }
    if !r.body.is_empty() && !r.headers.contains_key("content-length") {
        out.push_str(&format!("content-length: {}\r\n", r.body.len()))
    }
    out.push_str("\r\n");
    let mut b = out.into_bytes();
    b.extend_from_slice(&r.body);
    b
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn http_date_matches_rfc1123() {
        assert_eq!(
            super::http_date_at(1_796_472_000),
            "Sat, 05 Dec 2026 12:00:00 GMT"
        );
    }

    #[test]
    fn http_date_applies_utc_offset() {
        // The device clock stores local time (UTC+8): 20:00 local is 12:00 UTC.
        assert_eq!(
            super::http_date_utc(1_796_472_000 + 28_800, 28_800),
            "Sat, 05 Dec 2026 12:00:00 GMT"
        );
        assert_eq!(
            super::http_date_utc(1_796_472_000, 0),
            "Sat, 05 Dec 2026 12:00:00 GMT"
        );
        // West of UTC: local 09:00 is 12:00 UTC.
        assert_eq!(
            super::http_date_utc(1_796_472_000, -10_800),
            "Sat, 05 Dec 2026 15:00:00 GMT"
        );
    }

    #[test]
    fn enforces_header_and_body_limits() {
        let mut header = BytesMut::from(&b"OPTIONS rtsp://x/a RTSP/1.0\r\nLong: 123456789\r\n"[..]);
        assert!(matches!(
            parse(&mut header, 16, 16),
            Err(Error::Limit("RTSP header"))
        ));

        let mut body =
            BytesMut::from(&b"ANNOUNCE rtsp://x/a RTSP/1.0\r\nContent-Length: 5\r\n\r\n12345"[..]);
        assert!(matches!(
            parse(&mut body, 1024, 4),
            Err(Error::Limit("RTSP body"))
        ));
    }

    #[test]
    fn rejects_malformed_content_length_without_consuming_partial_data() {
        let wire = b"ANNOUNCE rtsp://x/a RTSP/1.0\r\nContent-Length: nope\r\n\r\n";
        let mut input = BytesMut::from(&wire[..]);
        assert!(parse(&mut input, 1024, 1024).is_err());
        assert_eq!(&input[..], wire);
    }

    #[test]
    fn rejects_duplicate_headers_and_preserves_input() {
        let wire = b"OPTIONS rtsp://x/a RTSP/1.0\r\nCSeq: 1\r\nCSeq: 2\r\n\r\n";
        let mut input = BytesMut::from(&wire[..]);
        assert!(parse(&mut input, 1024, 1024).is_err());
        assert_eq!(&input[..], wire);
    }

    #[test]
    fn preserves_unknown_methods_for_a_501_response() {
        let mut input = BytesMut::from("FROBNICATE rtsp://x/a RTSP/1.0\r\nCSeq: 1\r\n\r\n");
        let Some(Message::Request(request)) = parse(&mut input, 1024, 1024).unwrap() else {
            panic!("expected request");
        };
        assert_eq!(request.method, Method::Unsupported);
    }

    #[test]
    fn incremental() {
        let mut b = BytesMut::from("OPTIONS rtsp://x/a RTSP/1.0\r\nCSeq: 1\r\n\r\n");
        assert!(matches!(
            parse(&mut b, 1000, 1).unwrap(),
            Some(Message::Request(_))
        ));
        assert!(b.is_empty())
    }

    #[test]
    fn truncations_and_mutations_never_panic() {
        let wire: &[u8] = b"DESCRIBE rtsp://host/live RTSP/1.0\r\nCSeq: 42\r\nAccept: application/sdp\r\nContent-Length: 5\r\n\r\n12345";
        for len in 0..=wire.len() {
            let mut input = BytesMut::from(&wire[..len]);
            let _ = parse(&mut input, 1024, 1024);
        }
        // Interleaved-frame prefix truncations too.
        let mut framed = vec![0x24u8, 0, 0xFF, 0xFF];
        framed.extend_from_slice(wire);
        for len in 0..=framed.len() {
            let mut input = BytesMut::from(&framed[..len]);
            let _ = parse(&mut input, 1024, 1024);
        }
        for pos in 0..wire.len() {
            for xor in [0xFFu8, 0x20, 0x01] {
                let mut mutated = wire.to_vec();
                mutated[pos] ^= xor;
                let mut input = BytesMut::from(mutated.as_slice());
                let _ = parse(&mut input, 1024, 1024);
            }
        }
    }
}
