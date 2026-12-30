//! Embedded admin SPA assets (Vite + React + TypeScript build output).
//! Rebuild with `npm --prefix crates/rtflow-admin/ui run build` after
//! touching any source under crates/rtflow-admin/ui/src.
use rtflow_http::{Handler, ResponseWriter};
use std::hash::{Hash, Hasher};
use std::sync::Arc;

pub(super) struct Asset {
    pub path: &'static str,
    pub bytes: &'static [u8],
    pub content_type: &'static str,
}

macro_rules! asset {
    ($path:literal, $file:literal, $mime:literal) => {
        Asset {
            path: $path,
            bytes: include_bytes!($file),
            content_type: $mime,
        }
    };
}

pub(super) const INDEX_HTML: &str = include_str!("../assets/dist/index.html");
pub(super) const ASSETS: &[Asset] = &[
    asset!(
        "app.css",
        "../assets/dist/assets/app.css",
        "text/css; charset=utf-8"
    ),
    asset!(
        "app.js",
        "../assets/dist/assets/app.js",
        "text/javascript; charset=utf-8"
    ),
    asset!(
        "hls.min.js",
        "../assets/dist/hls.min.js",
        "text/javascript; charset=utf-8"
    ),
    asset!(
        "dash.all.min.js",
        "../assets/dist/dash.all.min.js",
        "text/javascript; charset=utf-8"
    ),
    asset!(
        "hls.js.LICENSE.txt",
        "../assets/dist/hls.js.LICENSE.txt",
        "text/plain; charset=utf-8"
    ),
    asset!(
        "dash.all.min.js.LICENSE.txt",
        "../assets/dist/dash.all.min.js.LICENSE.txt",
        "text/plain; charset=utf-8"
    ),
];
pub(super) fn handler(
    asset: &'static [u8],
    content_type: &'static str,
    cache_control: &'static str,
) -> Handler {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    asset.hash(&mut hasher);
    let etag = format!("\"{:x}\"", hasher.finish());
    Arc::new(move |req, mut writer: ResponseWriter<_>| {
        let etag = etag.clone();
        Box::pin(async move {
            if req.header("if-none-match").map(str::trim) == Some(etag.as_str()) {
                writer
                    .write_headers(
                        304,
                        &[
                            ("ETag", etag.as_str()),
                            ("Cache-Control", cache_control),
                            ("X-Content-Type-Options", "nosniff"),
                            ("Content-Length", "0"),
                            ("Connection", "close"),
                        ],
                    )
                    .await?;
                writer.flush().await?;
                return Ok(writer);
            }
            let length = asset.len().to_string();
            writer
                .write_headers(
                    200,
                    &[
                        ("Content-Type", content_type),
                        ("Content-Length", length.as_str()),
                        ("Cache-Control", cache_control),
                        ("ETag", etag.as_str()),
                        ("X-Content-Type-Options", "nosniff"),
                        ("Connection", "close"),
                    ],
                )
                .await?;
            writer.write_raw(asset).await?;
            writer.flush().await?;
            Ok(writer)
        })
    })
}
