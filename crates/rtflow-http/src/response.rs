use rtflow_core::error::{Error, Result};
use std::io::IoSlice;
use std::pin::Pin;
use std::time::Duration;
use tokio::io::{AsyncWrite, AsyncWriteExt};

pub struct ResponseWriter<W: AsyncWrite + Unpin> {
    inner: W,
    headers_written: bool,
    connection_close: bool,
    /// Per-write deadline; `None` disables the guard (R22: a frozen peer
    /// must not pin a connection slot forever).
    write_timeout: Option<Duration>,
    /// Reusable deadline timer reset per write, instead of registering a
    /// fresh `timeout` future (timer-wheel entry) on every write call.
    write_sleep: Option<Pin<Box<tokio::time::Sleep>>>,
    /// Bytes written since the last egress flush. The admission guard's
    /// counter is process-wide, so reporting one atomic per write makes every
    /// streaming connection contend on the same cache line.
    egress: u64,
}

/// Flush accumulated egress bytes at this size.
const EGRESS_FLUSH_BYTES: u64 = 64 * 1024;

/// 每个响应都带的浏览器安全头（handler 自己写了同名头就以它为准）。
///
/// * nosniff：禁止浏览器把 JSON/文本当脚本或样式执行；
/// * DENY：设备网页不允许被别的站点用 iframe 嵌入（防点击劫持）；
/// * no-referrer：跳转到外部链接时不泄露设备地址与查询串里的 token。
const SECURITY_HEADERS: &[(&str, &str)] = &[
    ("X-Content-Type-Options", "nosniff"),
    ("X-Frame-Options", "DENY"),
    ("Referrer-Policy", "no-referrer"),
];

impl<W: AsyncWrite + Unpin> ResponseWriter<W> {
    pub fn new(writer: W) -> Self {
        Self {
            inner: writer,
            headers_written: false,
            connection_close: false,
            write_timeout: None,
            write_sleep: None,
            egress: 0,
        }
    }

    /// Enforce a per-write deadline (see `crate::HttpConfig::response_timeout`).
    pub fn with_write_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.write_timeout = timeout;
        if timeout.is_some() {
            self.write_sleep = Some(Box::pin(tokio::time::sleep(Duration::from_secs(3600))));
        }
        self
    }

    /// Reset per-response state so the same writer can serve the next
    /// request on a keep-alive connection.
    pub fn reset(&mut self) {
        self.headers_written = false;
        self.connection_close = false;
    }

    /// Write with the configured deadline (R22).
    async fn write_all_with_timeout(&mut self, buf: &[u8]) -> Result<()> {
        self.write_vectored_with_timeout(&mut [IoSlice::new(buf)], buf.len())
            .await
    }

    async fn write_vectored_with_timeout(
        &mut self,
        slices: &mut [IoSlice<'_>],
        total: usize,
    ) -> Result<()> {
        match self.write_timeout {
            Some(timeout) => {
                let deadline = tokio::time::Instant::now().checked_add(timeout);
                match (self.write_sleep.as_mut(), deadline) {
                    (Some(sleep), Some(deadline)) => {
                        sleep.as_mut().reset(deadline);
                        let inner = &mut self.inner;
                        let write_fut = write_all_slices(inner, slices);
                        tokio::pin!(write_fut);
                        let result = tokio::select! {
                            biased;
                            result = &mut write_fut => result,
                            _ = &mut *sleep => {
                                return Err(Error::Http("response write timed out".into()));
                            }
                        };
                        result?;
                    }
                    // Timer slot missing or deadline overflowed: write
                    // without a timeout instead of panicking.
                    _ => write_all_slices(&mut self.inner, slices).await?,
                }
            }
            None => write_all_slices(&mut self.inner, slices).await?,
        }
        // 出口码率统计：HLS 分片、HTTP-FLV、网页/API 响应都从这里出去，
        // 统一在这里记账（与 C 版的 guard_note_egress 对齐）。
        self.record_egress(total);
        Ok(())
    }

    fn record_egress(&mut self, bytes: usize) {
        self.egress = self
            .egress
            .saturating_add(u64::try_from(bytes).unwrap_or(u64::MAX));
        if self.egress >= EGRESS_FLUSH_BYTES {
            self.flush_egress();
        }
    }

    fn flush_egress(&mut self) {
        if self.egress > 0 {
            rtflow_security::guard::global().note_egress(self.egress);
            self.egress = 0;
        }
    }

    /// Whether the response indicated the connection should be closed.
    pub fn should_close(&self) -> bool {
        self.connection_close
    }

    pub async fn write_headers(&mut self, status: u16, headers: &[(&str, &str)]) -> Result<()> {
        if self.headers_written {
            return Err(Error::Http("HTTP response headers already written".into()));
        }
        let reason = status_reason(status);
        let mut buf = format!("HTTP/1.1 {} {}\r\n", status, reason);
        // RFC 7231 §7.1.1.2: a server SHOULD send Date. Use the same
        // IMF-fixdate helper (and therefore the same UTC instant) as the RTSP
        // Date header: the device clock stores local time, so a handler cannot
        // just format the system clock. A handler that sets its own Date wins.
        let has_date = headers
            .iter()
            .any(|(key, _)| key.eq_ignore_ascii_case("date"));
        if !has_date {
            buf.push_str("Date: ");
            buf.push_str(&rtflow_rtsp::http_date());
            buf.push_str("\r\n");
        }
        for (key, value) in headers {
            if key.eq_ignore_ascii_case("connection") && value.eq_ignore_ascii_case("close") {
                self.connection_close = true;
            }
            buf.push_str(key);
            buf.push_str(": ");
            buf.push_str(value);
            buf.push_str("\r\n");
        }
        for (key, value) in SECURITY_HEADERS {
            if headers
                .iter()
                .any(|(existing, _)| existing.eq_ignore_ascii_case(key))
            {
                continue;
            }
            buf.push_str(key);
            buf.push_str(": ");
            buf.push_str(value);
            buf.push_str("\r\n");
        }
        buf.push_str("\r\n");
        self.write_all_with_timeout(buf.as_bytes()).await?;
        self.headers_written = true;
        Ok(())
    }

    pub async fn write_chunked_headers(
        &mut self,
        content_type: &str,
        extra_headers: &[(&str, &str)],
    ) -> Result<()> {
        let mut headers = vec![
            ("Transfer-Encoding", "chunked"),
            ("Content-Type", content_type),
            ("Cache-Control", "no-cache, no-store"),
            ("Connection", "keep-alive"),
        ];
        for (k, v) in extra_headers {
            headers.push((k, v));
        }
        self.write_headers(200, &headers).await
    }

    pub async fn write_chunk(&mut self, data: &[u8]) -> Result<()> {
        if !self.headers_written {
            return Err(Error::Http("HTTP chunk written before headers".into()));
        }
        if data.is_empty() {
            return Ok(());
        }
        // Hex length into a stack buffer (no per-chunk String allocation),
        // then one vectored write under a single deadline.
        let mut header_buf = [0u8; 24];
        {
            let mut digits = [0u8; 16];
            let mut value = data.len();
            let mut nd = 0usize;
            loop {
                let digit = (value & 0xf) as u8;
                if let Some(slot) = digits.get_mut(15usize.saturating_sub(nd)) {
                    *slot = if digit < 10 {
                        b'0'.saturating_add(digit)
                    } else {
                        b'a'.saturating_add(digit).saturating_sub(10)
                    };
                }
                nd = nd.saturating_add(1);
                value >>= 4;
                if value == 0 {
                    break;
                }
            }
            if let (Some(dst), Some(src)) = (
                header_buf.get_mut(..nd),
                digits.get(16usize.saturating_sub(nd)..),
            ) && src.len() == nd
            {
                dst.copy_from_slice(src);
            }
            if let Some(byte) = header_buf.get_mut(nd) {
                *byte = b'\r';
            }
            if let Some(byte) = header_buf.get_mut(nd.saturating_add(1)) {
                *byte = b'\n';
            }
        }
        let header_len = {
            let mut len = 0usize;
            let mut value = data.len();
            loop {
                len = len.saturating_add(1);
                value >>= 4;
                if value == 0 {
                    break;
                }
            }
            len.saturating_add(2)
        };
        let mut slices = [
            IoSlice::new(header_buf.get(..header_len).unwrap_or(&[])),
            IoSlice::new(data),
            IoSlice::new(b"\r\n"),
        ];
        self.write_vectored_with_timeout(
            &mut slices,
            header_len.saturating_add(data.len()).saturating_add(2),
        )
        .await
    }

    /// Write raw bytes directly to the stream (no chunked framing).
    /// Use with `Transfer-Encoding: none` / `Connection: close` for streaming.
    pub async fn write_raw(&mut self, data: &[u8]) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        self.write_all_with_timeout(data).await?;
        Ok(())
    }

    pub async fn write_body(&mut self, status: u16, content_type: &str, body: &[u8]) -> Result<()> {
        let content_length = body.len().to_string();
        let headers = vec![
            ("Content-Type", content_type),
            ("Content-Length", content_length.as_str()),
            ("Cache-Control", "no-cache"),
            ("Connection", "close"),
            // HLS playlists and other bodies are consumed cross-origin by
            // browser players (hls.js etc).
            ("Access-Control-Allow-Origin", "*"),
        ];
        self.write_headers(status, &headers).await?;
        self.write_all_with_timeout(body).await?;
        Ok(())
    }

    pub async fn write_json(&mut self, status: u16, json: &str) -> Result<()> {
        self.write_body(status, "application/json", json.as_bytes())
            .await
    }

    pub async fn flush(&mut self) -> Result<()> {
        self.flush_egress();
        self.inner.flush().await.map_err(Error::from)
    }

    pub fn into_inner(mut self) -> W {
        self.flush_egress();
        self.inner
    }
}

/// Drive `write_vectored` until every slice is written (tokio's
/// `AsyncWriteExt` has no `write_all_vectored`). Partial writes advance an
/// (index, skip) cursor; the rebuilt first-slice Vec is only allocated on
/// the partial-write slow path.
async fn write_all_slices<W>(inner: &mut W, parts: &mut [IoSlice<'_>]) -> std::io::Result<()>
where
    W: AsyncWrite + Unpin,
{
    let mut index = 0usize;
    let mut skip = 0usize;
    while index < parts.len() {
        let n = if skip == 0 {
            inner
                .write_vectored(parts.get(index..).unwrap_or(&[]))
                .await?
        } else {
            let mut effective: Vec<IoSlice<'_>> =
                Vec::with_capacity(parts.len().saturating_sub(index));
            effective.push(IoSlice::new(
                parts
                    .get(index)
                    .and_then(|part| part.get(skip..))
                    .unwrap_or(&[]),
            ));
            effective.extend_from_slice(parts.get(index.saturating_add(1)..).unwrap_or(&[]));
            inner.write_vectored(&effective).await?
        };
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "failed to write whole buffer",
            ));
        }
        let mut remaining = n;
        while remaining > 0 && index < parts.len() {
            let available = parts
                .get(index)
                .map_or(0, |part| part.len().saturating_sub(skip));
            if remaining < available {
                skip = skip.saturating_add(remaining);
                remaining = 0;
            } else {
                remaining = remaining.saturating_sub(available);
                index = index.saturating_add(1);
                skip = 0;
            }
        }
    }
    Ok(())
}

fn status_reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        206 => "Partial Content",
        301 => "Moved Permanently",
        302 => "Found",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        416 => "Range Not Satisfiable",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn render(headers: &[(&str, &str)]) -> String {
        let mut writer = ResponseWriter::new(Vec::new());
        writer.write_headers(200, headers).await.expect("headers");
        String::from_utf8_lossy(&writer.into_inner()).into_owned()
    }

    #[tokio::test]
    async fn every_response_carries_security_headers() {
        let text = render(&[]).await;
        assert!(
            text.contains("X-Content-Type-Options: nosniff\r\n"),
            "{text}"
        );
        assert!(text.contains("X-Frame-Options: DENY\r\n"), "{text}");
        assert!(text.contains("Referrer-Policy: no-referrer\r\n"), "{text}");
    }

    /// RFC 7231 §7.1.1.2: every response carries Date, formatted from the
    /// runtime UTC correction (the device clock stores local time). One test
    /// covers both offsets: the correction is process-wide, so two tests would
    /// race with each other.
    #[tokio::test]
    async fn every_response_carries_a_utc_date_header() {
        fn unix_now() -> i64 {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs() as i64
        }
        /// Unix seconds from an IMF-fixdate (`Sat, 05 Dec 2026 12:00:00 GMT`).
        fn parse(value: &str) -> i64 {
            const MONTHS: [&str; 12] = [
                "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
            ];
            let mut parts = value.split_whitespace();
            parts.next().expect("weekday");
            let day: i64 = parts.next().expect("day").parse().expect("day number");
            let month_name = parts.next().expect("month").to_string();
            let month = MONTHS
                .iter()
                .position(|name| *name == month_name)
                .expect("month name") as i64
                + 1;
            let year: i64 = parts.next().expect("year").parse().expect("year number");
            let clock: Vec<i64> = parts
                .next()
                .expect("time")
                .split(':')
                .map(|field| field.parse().expect("hms"))
                .collect();
            assert_eq!(parts.next(), Some("GMT"), "Date must say GMT: {value}");
            // Howard Hinnant's days_from_civil.
            let year = if month <= 2 { year - 1 } else { year };
            let era = if year >= 0 { year } else { year - 399 } / 400;
            let yoe = year - era * 400;
            let mp = if month > 2 { month - 3 } else { month + 9 };
            let doy = (153 * mp + 2) / 5 + day - 1;
            let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
            (era * 146_097 + doe - 719_468) * 86_400 + clock[0] * 3_600 + clock[1] * 60 + clock[2]
        }

        let date_of = |text: &str| {
            text.lines()
                .find_map(|line| line.strip_prefix("Date: "))
                .expect("Date header")
                .to_string()
        };

        rtflow_rtsp::set_utc_offset_secs(0);
        let text = render(&[]).await;
        let drift = (parse(&date_of(&text)) - unix_now()).abs();
        assert!(drift <= 2, "offset 0: Date is {drift}s off UTC: {text}");

        // Device clock = UTC+8: the header must still be UTC, so it is 8h
        // behind the system clock.
        rtflow_rtsp::set_utc_offset_secs(8 * 3_600);
        let text = render(&[]).await;
        let drift = (parse(&date_of(&text)) - (unix_now() - 8 * 3_600)).abs();
        assert!(drift <= 2, "offset +8h: Date is {drift}s off UTC: {text}");
        rtflow_rtsp::set_utc_offset_secs(0);
    }

    #[tokio::test]
    async fn handler_supplied_header_wins_and_is_not_duplicated() {
        let text = render(&[("X-Frame-Options", "SAMEORIGIN")]).await;
        assert_eq!(text.matches("X-Frame-Options").count(), 1, "{text}");
        assert!(text.contains("X-Frame-Options: SAMEORIGIN\r\n"), "{text}");
        assert!(
            text.contains("X-Content-Type-Options: nosniff\r\n"),
            "{text}"
        );
    }
}
