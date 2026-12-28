use super::*;

fn mount_path(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix("/llhls/")?;
    if let Some(mount) = rest.strip_suffix("/index.m3u8") {
        return Some((mount, "index"));
    }
    if let Some(mount) = rest.strip_suffix("/init.m4s") {
        return Some((mount, "init"));
    }
    if let Some(mount) = rest.strip_suffix("/media.m3u8") {
        return Some((mount, "playlist"));
    }
    if let Some(mount) = rest.strip_suffix("/subs.m3u8") {
        return Some((mount, "subs"));
    }
    let (mount, file) = rest.rsplit_once('/')?;
    if file.starts_with("subs-") && file.ends_with(".vtt") {
        return Some((mount, "subs_segment"));
    }
    if file.starts_with("part-") && file.ends_with(".m4s") {
        return Some((mount, "part"));
    }
    if file.ends_with(".m4s") {
        return Some((mount, "segment"));
    }
    None
}

pub fn create_ll_hls_handler(manager: Arc<LlHlsLiveManager>) -> Handler {
    Arc::new(move |req, mut writer| {
        let manager = manager.clone();
        Box::pin(async move {
            let Some((mount_path, kind)) = mount_path(&req.path).map(|(m, k)| (m.to_owned(), k))
            else {
                writer.write_body(404, "text/plain", b"Not Found").await?;
                return Ok(writer);
            };
            let registry_path = format!("/{mount_path}");
            let Some(mount) = manager.registry.get_handle(&registry_path) else {
                writer
                    .write_body(404, "text/plain", b"Mount not found")
                    .await?;
                return Ok(writer);
            };
            let channel = manager.channel(&registry_path);
            LlHlsLiveManager::touch(&channel);
            manager.start(mount, channel.clone());
            // 有字幕轨时 index.m3u8 发主列表（媒体在 media.m3u8）；
            // 无字幕轨时保持旧行为：index.m3u8 直接是媒体列表。
            let kind = if kind == "index" && manager.has_subtitles(&channel) {
                "master"
            } else if kind == "index" {
                "playlist"
            } else {
                kind
            };
            match kind {
                "playlist" => {
                    // 这里**不能**用 tokio::time::timeout 等切片器就绪：实测在该运行
                    // 上下文里定时器不推进，handler 会一直挂着（客户端 0 字节直到超时）。
                    // 没数据就立刻 503，让播放器按自己的节奏重试（与 C 版行为一致）。
                    // LL-HLS 阻塞重载：_HLS_msn=<分片号>&_HLS_part=<part 序号>。
                    // 客户端请求"下一块"，服务端等它产出再回（最多 2 s），减少空轮询。
                    {
                        let want_msn = req
                            .query
                            .iter()
                            .find(|(k, _)| k.as_str() == "_HLS_msn")
                            .and_then(|(_, v)| v.parse::<u32>().ok());
                        let want_part = req
                            .query
                            .iter()
                            .find(|(k, _)| k.as_str() == "_HLS_part")
                            .and_then(|(_, v)| v.parse::<u32>().ok());
                        if let Some(msn) = want_msn {
                            let deadline = tokio::time::Instant::now()
                                .checked_add(std::time::Duration::from_millis(2000))
                                .unwrap_or_else(tokio::time::Instant::now);
                            let is_ready = || {
                                let state = channel
                                    .state
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                state.segments.contains_key(&msn)
                                    || match want_part {
                                        Some(idx) => state.parts.contains_key(&(msn, idx)),
                                        None => state.parts.keys().any(|(m, _)| *m == msn),
                                    }
                                    || state
                                        .segments
                                        .keys()
                                        .next_back()
                                        .is_some_and(|last| msn < *last)
                            };
                            loop {
                                if is_ready() {
                                    break;
                                }
                                let left =
                                    deadline.saturating_duration_since(tokio::time::Instant::now());
                                if left.is_zero() {
                                    break;
                                }
                                // Enable the waiter before re-checking so a part
                                // produced between the check and the await cannot
                                // be missed; wait for the whole remaining budget
                                // instead of re-polling every 100 ms.
                                let notified = channel.ready.notified();
                                tokio::pin!(notified);
                                let _ = notified.as_mut().enable();
                                if is_ready() {
                                    break;
                                }
                                let _ = tokio::time::timeout(left, notified).await;
                            }
                        }
                    }
                    let query = req
                        .query
                        .iter()
                        .map(|(k, v)| format!("{k}={v}"))
                        .collect::<Vec<_>>()
                        .join("&");
                    let body = manager.playlist(&channel, &query);
                    // 还没有任何分片/part（进程刚起、或热重配清过窗口）：回 503 + Retry-After，
                    // 播放器会自己重试。空播放列表会让 hls.js 报 levelEmptyError 并卡死。
                    if !body.contains("#EXTINF:") && !body.contains("#EXT-X-PART:") {
                        writer
                            .write_headers(
                                503,
                                &[
                                    ("Retry-After", "1"),
                                    ("Content-Length", "0"),
                                    ("Connection", "keep-alive"),
                                ],
                            )
                            .await?;
                        return Ok(writer);
                    }
                    writer
                        .write_headers(
                            200,
                            &[
                                ("Content-Type", "application/vnd.apple.mpegurl"),
                                ("Content-Length", &body.len().to_string()),
                                ("Cache-Control", "no-cache"),
                                ("Access-Control-Allow-Origin", "*"),
                                ("Connection", "keep-alive"),
                            ],
                        )
                        .await?;
                    writer.write_raw(body.as_bytes()).await?;
                }
                "master" => {
                    let query = req
                        .query
                        .iter()
                        .map(|(k, v)| format!("{k}={v}"))
                        .collect::<Vec<_>>()
                        .join("&");
                    let body = manager.master_playlist(&query);
                    writer
                        .write_headers(
                            200,
                            &[
                                ("Content-Type", "application/vnd.apple.mpegurl"),
                                ("Content-Length", &body.len().to_string()),
                                ("Cache-Control", "no-cache"),
                                ("Access-Control-Allow-Origin", "*"),
                                ("Connection", "keep-alive"),
                            ],
                        )
                        .await?;
                    writer.write_raw(body.as_bytes()).await?;
                }
                "subs" => {
                    let query = req
                        .query
                        .iter()
                        .map(|(k, v)| format!("{k}={v}"))
                        .collect::<Vec<_>>()
                        .join("&");
                    let body = manager.subs_playlist(&channel, &query);
                    writer
                        .write_headers(
                            200,
                            &[
                                ("Content-Type", "application/vnd.apple.mpegurl"),
                                ("Content-Length", &body.len().to_string()),
                                ("Cache-Control", "no-cache"),
                                ("Access-Control-Allow-Origin", "*"),
                                ("Connection", "keep-alive"),
                            ],
                        )
                        .await?;
                    writer.write_raw(body.as_bytes()).await?;
                }
                "subs_segment" => {
                    let seq = req
                        .path
                        .rsplit('/')
                        .next()
                        .and_then(|f| f.strip_prefix("subs-"))
                        .and_then(|f| f.strip_suffix(".vtt"))
                        .and_then(|v| v.parse::<u32>().ok());
                    let bytes = seq.and_then(|seq| manager.subs_segment(&channel, seq));
                    let Some(bytes) = bytes else {
                        writer
                            .write_body(404, "text/plain", b"Subtitle segment not found")
                            .await?;
                        return Ok(writer);
                    };
                    writer
                        .write_headers(
                            200,
                            &[
                                ("Content-Type", "text/vtt"),
                                ("Content-Length", &bytes.len().to_string()),
                                ("Cache-Control", "no-store"),
                                ("Access-Control-Allow-Origin", "*"),
                            ],
                        )
                        .await?;
                    writer.write_raw(&bytes).await?;
                }
                "init" => {
                    let init = {
                        channel
                            .state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .init
                            .clone()
                    };
                    if init.is_empty() {
                        writer.write_body(404, "text/plain", b"No init").await?;
                        return Ok(writer);
                    }
                    writer
                        .write_headers(
                            200,
                            &[
                                ("Content-Type", "video/mp4"),
                                ("Content-Length", &init.len().to_string()),
                                ("Cache-Control", "no-store"),
                                ("Access-Control-Allow-Origin", "*"),
                            ],
                        )
                        .await?;
                    writer.write_raw(&init).await?;
                }
                "part" => {
                    let file = req.path.rsplit('/').next().unwrap_or("");
                    let mut it = file.trim_end_matches(".m4s").split('-');
                    let _ = it.next();
                    let msn = it
                        .next()
                        .and_then(|v| v.parse::<u32>().ok())
                        .unwrap_or(u32::MAX);
                    let idx = it
                        .next()
                        .and_then(|v| v.parse::<u32>().ok())
                        .unwrap_or(u32::MAX);
                    let bytes = {
                        channel
                            .state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .parts
                            .get(&(msn, idx))
                            .map(|part| part.bytes.clone())
                    };
                    let Some(bytes) = bytes else {
                        writer
                            .write_body(404, "text/plain", b"Part not found")
                            .await?;
                        return Ok(writer);
                    };
                    writer
                        .write_headers(
                            200,
                            &[
                                ("Content-Type", "video/iso.segment"),
                                ("Content-Length", &bytes.len().to_string()),
                                ("Cache-Control", "no-store"),
                                ("Access-Control-Allow-Origin", "*"),
                            ],
                        )
                        .await?;
                    writer.write_raw(&bytes).await?;
                }
                "segment" => {
                    let seq = req
                        .path
                        .rsplit('/')
                        .next()
                        .and_then(|f| f.strip_suffix(".m4s"))
                        .and_then(|v| v.parse::<u32>().ok())
                        .unwrap_or(u32::MAX);
                    let bytes = {
                        channel
                            .state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .segments
                            .get(&seq)
                            .map(|(bytes, _)| bytes.clone())
                    };
                    let Some(bytes) = bytes else {
                        writer
                            .write_body(404, "text/plain", b"Segment not found")
                            .await?;
                        return Ok(writer);
                    };
                    writer
                        .write_headers(
                            200,
                            &[
                                ("Content-Type", "video/iso.segment"),
                                ("Content-Length", &bytes.len().to_string()),
                                ("Cache-Control", "no-store"),
                                ("Access-Control-Allow-Origin", "*"),
                            ],
                        )
                        .await?;
                    writer.write_raw(&bytes).await?;
                }
                _ => {
                    writer.write_body(404, "text/plain", b"Not Found").await?;
                }
            }
            Ok(writer)
        })
    })
}
