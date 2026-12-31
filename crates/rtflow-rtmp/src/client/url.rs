use rtflow_core::error::{Error, Result};

/// Parsed rtmp:// URL pieces.
#[derive(Debug, Clone)]
pub struct RtmpUrl {
    pub host: String,
    pub port: u16,
    pub app: String,
    pub stream_key: String,
    pub tc_url: String,
}

pub fn parse_rtmp_url(url: &str) -> Result<RtmpUrl> {
    let rest = url.strip_prefix("rtmp://").ok_or_else(|| {
        Error::Media(format!(
            "unsupported RTMP URL (rtmps client unsupported): {url}"
        ))
    })?;
    let (authority, path) = match rest.split_once('/') {
        Some((authority, path)) => (authority, path),
        None => (rest, ""),
    };
    if authority.is_empty() {
        return Err(Error::Media(format!("missing RTMP host in URL: {url}")));
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() && port.parse::<u16>().is_ok() => {
            (host.to_string(), port.parse::<u16>().unwrap_or(1935))
        }
        _ => (authority.to_string(), 1935u16),
    };
    let mut segments = path.splitn(2, '/');
    let app = segments.next().unwrap_or("").to_string();
    let stream_key = segments
        .next()
        .unwrap_or("")
        .trim_start_matches('/')
        .to_string();
    if app.is_empty() {
        return Err(Error::Media(format!("missing RTMP app in URL: {url}")));
    }
    if stream_key.is_empty() {
        return Err(Error::Media(format!(
            "missing RTMP stream key in URL: {url}"
        )));
    }
    let tc_url = format!("rtmp://{host}:{port}/{app}");
    Ok(RtmpUrl {
        host,
        port,
        app,
        stream_key,
        tc_url,
    })
}
