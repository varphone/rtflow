use super::request::{HttpRequest, Method};
use super::response::ResponseWriter;
use rtflow_core::error::Result;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use tokio::net::tcp::OwnedWriteHalf;

/// Shared write half of an accepted HTTP connection.
///
/// The TLS variant only exists with the `tls` feature; handlers stay generic
/// over the writer so no media code needs to know which transport it serves.
pub enum ConnWriter {
    Tcp(OwnedWriteHalf),
    #[cfg(feature = "tls")]
    Tls(tokio::io::WriteHalf<tokio_rustls::server::TlsStream<tokio::net::TcpStream>>),
}

impl ConnWriter {
    #[cfg(not(feature = "tls"))]
    pub fn tcp(writer: OwnedWriteHalf) -> Self {
        Self::Tcp(writer)
    }

    #[cfg(feature = "tls")]
    pub fn tcp(writer: OwnedWriteHalf) -> Self {
        Self::Tcp(writer)
    }
}

impl tokio::io::AsyncWrite for ConnWriter {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        match self.get_mut() {
            Self::Tcp(writer) => std::pin::Pin::new(writer).poll_write(cx, buf),
            #[cfg(feature = "tls")]
            Self::Tls(writer) => std::pin::Pin::new(writer).poll_write(cx, buf),
        }
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Tcp(writer) => std::pin::Pin::new(writer).poll_flush(cx),
            #[cfg(feature = "tls")]
            Self::Tls(writer) => std::pin::Pin::new(writer).poll_flush(cx),
        }
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Tcp(writer) => std::pin::Pin::new(writer).poll_shutdown(cx),
            #[cfg(feature = "tls")]
            Self::Tls(writer) => std::pin::Pin::new(writer).poll_shutdown(cx),
        }
    }
}

pub type Handler = Arc<
    dyn Fn(
            HttpRequest,
            ResponseWriter<ConnWriter>,
        ) -> Pin<Box<dyn Future<Output = Result<ResponseWriter<ConnWriter>>> + Send>>
        + Send
        + Sync,
>;

pub struct Route {
    pub method: Method,
    pub pattern: PathPattern,
    pub handler: Handler,
}

pub struct Router {
    routes: Vec<Route>,
    not_found: Handler,
    method_not_allowed: Handler,
}

impl Default for Router {
    fn default() -> Self {
        Self::new()
    }
}

impl Router {
    pub fn new() -> Self {
        Self {
            routes: Vec::new(),
            not_found: Arc::new(|_req, mut writer| {
                Box::pin(async move {
                    writer.write_body(404, "text/plain", b"Not Found").await?;
                    Ok(writer)
                })
            }),
            method_not_allowed: Arc::new(|_req, mut writer| {
                Box::pin(async move {
                    // Content-Length + Connection: close are mandatory: an
                    // HTTP/1.1 client would otherwise wait for the body to
                    // end until its own timeout.
                    writer
                        .write_headers(
                            405,
                            &[
                                ("Allow", "GET, HEAD, OPTIONS"),
                                ("Content-Length", "18"),
                                ("Connection", "close"),
                            ],
                        )
                        .await?;
                    writer.write_raw(b"Method Not Allowed").await?;
                    Ok(writer)
                })
            }),
        }
    }

    pub fn add(&mut self, method: Method, pattern: &str, handler: Handler) {
        self.routes.push(Route {
            method,
            pattern: PathPattern::new(pattern),
            handler,
        });
    }

    pub(crate) fn route(&self, method: &Method, path: &str) -> (&Handler, Vec<String>) {
        let mut path_match = false;
        for route in &self.routes {
            if route.pattern.matches(path).is_some() {
                path_match = true;
            }
            if &route.method != method {
                continue;
            }
            if let Some(params) = route.pattern.matches(path) {
                return (&route.handler, params);
            }
        }
        if path_match {
            (&self.method_not_allowed, Vec::new())
        } else {
            (&self.not_found, Vec::new())
        }
    }
}

pub struct PathPattern {
    segments: Vec<PatternSegment>,
}

enum PatternSegment {
    Literal(String),
    #[allow(dead_code)]
    Param(String),
    /// A segment with a prefix and suffix around a parameter, e.g. `segment_{seq}.m4s`.
    ParamWithAffixes {
        prefix: String,
        suffix: String,
    },
    Wildcard,
}

impl PathPattern {
    pub fn new(pattern: &str) -> Self {
        let segments = pattern
            .split('/')
            .filter(|s| !s.is_empty())
            .map(|s| {
                if s == "*" {
                    PatternSegment::Wildcard
                } else if s.starts_with('{') && s.ends_with('}') {
                    PatternSegment::Param(s[1..s.len().saturating_sub(1)].to_string())
                } else if let Some(brace_start) = s.find('{') {
                    if let Some(brace_end) = s[brace_start..].find('}') {
                        let prefix = s[..brace_start].to_string();
                        let suffix = s[brace_start.saturating_add(brace_end).saturating_add(1)..]
                            .to_string();
                        PatternSegment::ParamWithAffixes { prefix, suffix }
                    } else {
                        PatternSegment::Literal(s.to_string())
                    }
                } else {
                    PatternSegment::Literal(s.to_string())
                }
            })
            .collect();
        Self { segments }
    }

    fn matches(&self, path: &str) -> Option<Vec<String>> {
        let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        if parts.len() != self.segments.len() {
            if let Some(PatternSegment::Wildcard) = self.segments.last() {
                if parts.len() < self.segments.len().saturating_sub(1) {
                    return None;
                }
            } else {
                return None;
            }
        }

        let mut params = Vec::new();
        for (i, seg) in self.segments.iter().enumerate() {
            match seg {
                PatternSegment::Literal(lit) => {
                    if parts.get(i).is_none_or(|part| *part != lit.as_str()) {
                        return None;
                    }
                }
                PatternSegment::Param(_) => {
                    params.push(parts.get(i)?.to_string());
                }
                PatternSegment::ParamWithAffixes { prefix, suffix } => {
                    let part = parts.get(i).copied()?;
                    if !part.starts_with(prefix.as_str()) || !part.ends_with(suffix.as_str()) {
                        return None;
                    }
                    let value_end = part.len().checked_sub(suffix.len()).unwrap_or(usize::MAX);
                    let value = part.get(prefix.len()..value_end)?;
                    params.push(value.to_string());
                }
                PatternSegment::Wildcard => {
                    break;
                }
            }
        }
        Some(params)
    }
}
