use super::*;
use std::net::SocketAddr;

#[cfg(test)]
pub(super) use super::description::h265_parameter_sets_from_hvcc;
pub(super) use super::description::{apply_metadata, sync_description};

#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_command(
    cmd: &RtmpCommand,
    state: &mut SessionState,
    mounts: &Arc<MountRegistry>,
    config: &RtmpSessionConfig,
    msg_stream_id: &mut u32,
    tx: &mpsc::Sender<RtmpMessage>,
    subscriber_task: &mut Option<tokio::task::JoinHandle<()>>,
    cancel: &CancellationToken,
    peer: Option<SocketAddr>,
    #[cfg(feature = "metrics")] metrics: &Option<Arc<rtflow_core::metrics::MetricsRegistry>>,
) -> Option<Vec<RtmpMessage>> {
    match cmd {
        RtmpCommand::Connect {
            transaction_id,
            app,
            ..
        } => {
            let app = if app.is_empty() {
                config.default_app.clone()
            } else {
                app.clone()
            };

            *state = SessionState::Connected { app: app.clone() };

            // Send protocol control messages + connect result
            let mut responses = Vec::new();

            // Set chunk size
            responses.push(set_chunk_size_message(config.chunk_size));

            // Window ack size
            responses.push(window_ack_size_message(config.window_ack_size));

            // Set peer bandwidth
            responses.push(set_peer_bandwidth_message(config.window_ack_size, 2));

            // Connect result on chunk stream 3, msg stream 0
            let result_payload = command::connect_result(*transaction_id);
            responses.push(RtmpMessage {
                chunk_stream_id: 3,
                timestamp: 0,
                msg_type: MessageType::CommandAmf0 as u8,
                msg_stream_id: 0,
                payload: result_payload,
            });

            info!("RTMP: connect app={app}");
            Some(responses)
        }

        RtmpCommand::CreateStream { transaction_id } => {
            let stream_id = *msg_stream_id;
            *msg_stream_id = msg_stream_id.wrapping_add(1);

            let result_payload = command::create_stream_result(*transaction_id, stream_id as f64);
            Some(vec![RtmpMessage {
                chunk_stream_id: 3,
                timestamp: 0,
                msg_type: MessageType::CommandAmf0 as u8,
                msg_stream_id: 0,
                payload: result_payload,
            }])
        }

        RtmpCommand::ReleaseStream { transaction_id, .. }
        | RtmpCommand::Fcpublish { transaction_id, .. } => {
            // FMS-era housekeeping commands: acknowledge them with a null
            // _result, otherwise strict SDKs wait on the transaction forever.
            Some(vec![RtmpMessage {
                chunk_stream_id: 5,
                timestamp: 0,
                msg_type: MessageType::CommandAmf0 as u8,
                msg_stream_id: 1,
                payload: command::null_result(*transaction_id),
            }])
        }

        RtmpCommand::Publish {
            transaction_id,
            stream_name,
            ..
        } => {
            let app = match &*state {
                SessionState::Connected { app } => app.clone(),
                _ => {
                    warn!("RTMP: publish before connect");
                    return Some(vec![RtmpMessage {
                        chunk_stream_id: 5,
                        timestamp: 0,
                        msg_type: MessageType::CommandAmf0 as u8,
                        msg_stream_id: 1,
                        payload: command::error_response(
                            *transaction_id,
                            "NetStream.Publish.Failed",
                            "Not connected. Send connect first.",
                        ),
                    }]);
                }
            };

            let (stream_name, token_value) = match config.token.as_ref() {
                Some(token) => super::authz::split_stream_token(stream_name, token),
                None => (stream_name.as_str(), None),
            };
            if let Err(message) =
                super::authz::authorize_publish(config, &app, stream_name, token_value, peer).await
            {
                warn!("RTMP: publish denied for /{app}/{stream_name}: {message}");
                let error_payload = command::error_response(
                    *transaction_id,
                    "NetStream.Publish.Denied",
                    &format!("Authentication failed: {message}."),
                );
                return Some(vec![RtmpMessage {
                    chunk_stream_id: 5,
                    timestamp: 0,
                    msg_type: MessageType::CommandAmf0 as u8,
                    msg_stream_id: 1,
                    payload: error_payload,
                }]);
            }
            // Query parameters carry credentials/tokens; they must never
            // become part of the mount name or show up in discovery/HLS.
            let stream_base = stream_name
                .split_once('?')
                .map(|(name, _)| name)
                .unwrap_or(stream_name);
            let mount_path = format!("/{app}/{stream_base}");
            info!("RTMP: publish {mount_path}");

            // Create a publisher mount with a placeholder description.
            // The actual tracks will be determined from sequence headers.
            let description = MediaDescription {
                session_name: stream_base.into(),
                tracks: Vec::new(),
                connection: None,
            };

            let mount_config = MountConfig::Publisher {
                description,
                allow_replace_after_disconnect: true,
            };

            // Register or get existing mount
            let (mount_handle, registered_here) = match mounts.get_handle(&mount_path) {
                Some(handle) => (handle, false),
                None => {
                    // We need to register via a server-like API.
                    // For now, create directly in the registry.
                    match mounts.register(mount_path.clone().into(), mount_config) {
                        Ok(handle) => (handle, true),
                        Err(e) => {
                            warn!("RTMP: failed to register mount {mount_path}: {e}");
                            let error_payload = command::error_response(
                                *transaction_id,
                                "NetStream.Publish.BadName",
                                &format!("Failed to create mount: {e}"),
                            );
                            return Some(vec![RtmpMessage {
                                chunk_stream_id: 5,
                                timestamp: 0,
                                msg_type: MessageType::CommandAmf0 as u8,
                                msg_stream_id: 1,
                                payload: error_payload,
                            }]);
                        }
                    }
                }
            };

            let publisher = match mount_handle.publisher() {
                Ok(pub_) => pub_,
                Err(e) => {
                    warn!("RTMP: failed to get publisher for {mount_path}: {e}");
                    let error_payload = command::error_response(
                        *transaction_id,
                        "NetStream.Publish.BadName",
                        &format!("Stream already published: {e}"),
                    );
                    return Some(vec![RtmpMessage {
                        chunk_stream_id: 5,
                        timestamp: 0,
                        msg_type: MessageType::CommandAmf0 as u8,
                        msg_stream_id: 1,
                        payload: error_payload,
                    }]);
                }
            };

            #[cfg(feature = "metrics")]
            if let Some(metrics) = &metrics {
                use std::sync::atomic::Ordering;
                metrics
                    .rtmp_publishers_active
                    .fetch_add(1, Ordering::Relaxed);
            }
            #[cfg(feature = "metrics")]
            let _session_metrics = RtmpSessionMetrics {
                metrics: metrics.clone(),
                is_publisher: true,
            };

            *state = SessionState::Publishing {
                app,
                stream_name: stream_name.to_string(),
                publisher,
                mount_handle,
                registered_here,
                video_seq_header: None,
                audio_seq_header: None,
                video_codec: None,
                has_video: false,
                has_audio: false,
                width: None,
                height: None,
                frame_rate: None,
                audio_sample_rate: None,
                audio_channels: None,
                audio_codec: None,
                base_timestamp: None,
                drop_streak: 0,
            };

            // StreamBegin user control
            let mut responses = vec![user_control_message(0, 1)]; // StreamBegin, stream 1

            // onStatus: NetStream.Publish.Start
            let status_payload = command::on_status(
                "status",
                "NetStream.Publish.Start",
                &format!("{stream_name} is now published."),
            );
            responses.push(RtmpMessage {
                chunk_stream_id: 5,
                timestamp: 0,
                msg_type: MessageType::CommandAmf0 as u8,
                msg_stream_id: 1,
                payload: status_payload,
            });

            Some(responses)
        }

        RtmpCommand::Play {
            transaction_id,
            stream_name,
            ..
        } => {
            let app = match &*state {
                SessionState::Connected { app } => app.clone(),
                _ => {
                    warn!("RTMP: play before connect");
                    return Some(vec![RtmpMessage {
                        chunk_stream_id: 5,
                        timestamp: 0,
                        msg_type: MessageType::CommandAmf0 as u8,
                        msg_stream_id: 1,
                        payload: command::error_response(
                            *transaction_id,
                            "NetStream.Play.Failed",
                            "Not connected. Send connect first.",
                        ),
                    }]);
                }
            };

            let (stream_name, token_value) = match config.token.as_ref() {
                Some(token) => super::authz::split_stream_token(stream_name, token),
                None => (stream_name.as_str(), None),
            };
            if let Err(message) =
                super::authz::authorize_play(config, &app, stream_name, token_value, peer).await
            {
                warn!("RTMP: play denied for /{app}/{stream_name}: {message}");
                let error_payload = command::error_response(
                    *transaction_id,
                    "NetStream.Play.Denied",
                    &format!("Authentication failed: {message}."),
                );
                return Some(vec![RtmpMessage {
                    chunk_stream_id: 5,
                    timestamp: 0,
                    msg_type: MessageType::CommandAmf0 as u8,
                    msg_stream_id: 1,
                    payload: error_payload,
                }]);
            }
            let stream_base = stream_name
                .split_once('?')
                .map(|(name, _)| name)
                .unwrap_or(stream_name);
            let mount_path = format!("/{app}/{stream_base}");
            info!("RTMP: play {mount_path}");

            let mount_handle = match mounts.get_handle(&mount_path) {
                Some(handle) => handle,
                None => {
                    let error_payload = command::error_response(
                        *transaction_id,
                        "NetStream.Play.StreamNotFound",
                        &format!("No such stream: {mount_path}"),
                    );
                    return Some(vec![RtmpMessage {
                        chunk_stream_id: 5,
                        timestamp: 0,
                        msg_type: MessageType::CommandAmf0 as u8,
                        msg_stream_id: 1,
                        payload: error_payload,
                    }]);
                }
            };

            #[cfg(feature = "metrics")]
            if let Some(metrics) = &metrics {
                use std::sync::atomic::Ordering;
                metrics.rtmp_players_active.fetch_add(1, Ordering::Relaxed);
            }
            #[cfg(feature = "metrics")]
            let _session_metrics = RtmpSessionMetrics {
                metrics: metrics.clone(),
                is_publisher: false,
            };

            let paused = Arc::new(std::sync::atomic::AtomicBool::new(false));
            *state = SessionState::Playing {
                app,
                stream_name: stream_name.to_string(),
                mount_handle: mount_handle.clone(),
                paused: paused.clone(),
            };

            // StreamBegin
            let mut responses = vec![user_control_message(0, 1)];

            // onStatus: NetStream.Play.Reset
            let reset_payload = command::on_status(
                "status",
                "NetStream.Play.Reset",
                &format!("Playing and resetting {stream_name}."),
            );
            responses.push(RtmpMessage {
                chunk_stream_id: 5,
                timestamp: 0,
                msg_type: MessageType::CommandAmf0 as u8,
                msg_stream_id: 1,
                payload: reset_payload,
            });

            // onStatus: NetStream.Play.Start
            let start_payload = command::on_status(
                "status",
                "NetStream.Play.Start",
                &format!("Started playing {stream_name}."),
            );
            responses.push(RtmpMessage {
                chunk_stream_id: 5,
                timestamp: 0,
                msg_type: MessageType::CommandAmf0 as u8,
                msg_stream_id: 1,
                payload: start_payload,
            });

            // Spawn subscriber task that forwards frames as FLV tags
            let cancel_clone = cancel.clone();
            let tx_clone = tx.clone();
            let handle = mount_handle.clone();
            let description = mount_handle.description();

            let meta_payload = command::on_metadata_for(&description, 0.0);
            let paused_task = paused.clone();

            let task = tokio::spawn(async move {
                // Send onMetaData for the mount's actual codecs/parameters.
                let _ = tx_clone
                    .send(RtmpMessage {
                        chunk_stream_id: 4,
                        timestamp: 0,
                        msg_type: MessageType::DataAmf0 as u8,
                        msg_stream_id: 1,
                        payload: meta_payload,
                    })
                    .await;

                // Subscribe with startup cache (GOP cache for fast start)
                let (mut rx, startup) = handle.subscribe_with_startup();
                // Skip broadcast replays of frames the startup snapshot
                // already delivered.
                let startup_keys = rtflow_mount::startup_dedup_keys(&startup);

                // Send cached sequence headers (AVC/HEVC/AAC config) before the
                // GOP so the player can initialize its decoder immediately
                // (previously play never emitted sequence headers at all).
                {
                    // Copy headers out under the lock; the MutexGuard is not
                    // Send and must not live across the send().await below.
                    let cached: Vec<(u8, Bytes, Codec)> = {
                        let headers = handle
                            .mount()
                            .rtmp_seq_headers
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        headers
                            .iter()
                            .filter_map(|(track_id, header)| {
                                handle
                                    .mount()
                                    .codec_by_track
                                    .read()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                                    [*track_id as usize]
                                    .map(|codec| (*track_id, header.clone(), codec))
                            })
                            .collect()
                    };
                    for (track_id, header, codec) in cached {
                        let kind = match codec {
                            rtflow_media::Codec::Aac
                            | rtflow_media::Codec::Pcma
                            | rtflow_media::Codec::Pcmu
                            | rtflow_media::Codec::Opus => rtflow_media::MediaKind::Audio,
                            _ => rtflow_media::MediaKind::Video,
                        };
                        let unit = AccessUnit {
                            nal_offsets: None,
                            track_id,
                            codec,
                            pts: Duration::ZERO,
                            dts: None,
                            rtp_timestamp: 0,
                            is_keyframe: true,
                            data: header,
                        };
                        let (msg_type, payload) = if kind == rtflow_media::MediaKind::Video {
                            (MessageType::Video as u8, flv::build_video_tag(&unit, true))
                        } else {
                            (MessageType::Audio as u8, flv::build_audio_tag(&unit, true))
                        };
                        let _ = tx_clone
                            .send(RtmpMessage {
                                chunk_stream_id: 5,
                                timestamp: 0,
                                msg_type,
                                msg_stream_id: 1,
                                payload,
                            })
                            .await;
                    }
                }
                // Send startup frames (sequence headers + cached GOP)
                let mut base_ts: Option<u32> = None;
                for unit in &startup {
                    // FLV tag timestamp is the DTS (decode order); PTS goes
                    // into the tag's composite-time offset. Using PTS for
                    // both double-counts the offset on B-frame streams.
                    let ts = unit.dts.unwrap_or(unit.pts).as_millis() as u32;
                    let base = *base_ts.get_or_insert(ts);
                    let rel_ts = ts.wrapping_sub(base);

                    let (msg_type, payload) = if unit.kind() == MediaKind::Video {
                        (
                            MessageType::Video as u8,
                            flv::build_video_tag_cached(
                                unit,
                                false,
                                &handle.mount().derived_payloads,
                            ),
                        )
                    } else {
                        (MessageType::Audio as u8, flv::build_audio_tag(unit, false))
                    };

                    if payload.is_empty() {
                        continue;
                    }
                    let _ = tx_clone
                        .send(RtmpMessage {
                            chunk_stream_id: if unit.kind() == MediaKind::Video {
                                6
                            } else {
                                7
                            },
                            timestamp: rel_ts,
                            msg_type,
                            msg_stream_id: 1,
                            payload,
                        })
                        .await;
                }

                // Forward live frames
                let mut awaiting_key = false;
                loop {
                    tokio::select! {
                        _ = cancel_clone.cancelled() => break,
                        result = rx.recv() => {
                            match result {
                                Ok(unit) => {
                                    if startup_keys.contains(&(unit.track_id, unit.rtp_timestamp)) {
                                        continue;
                                    }
                                    if paused_task.load(std::sync::atomic::Ordering::Relaxed) {
                                        // Live stream paused: drop frames instead of
                                        // building an unbounded backlog; resume waits
                                        // for the next keyframe.
                                        awaiting_key = true;
                                        continue;
                                    }
                                    if awaiting_key && unit.kind() == MediaKind::Video {
                                        if !unit.is_keyframe {
                                            continue;
                                        }
                                        awaiting_key = false;
                                    }
                                    let ts = unit.dts.unwrap_or(unit.pts).as_millis() as u32;
                                    let base = *base_ts.get_or_insert(ts);
                                    let rel_ts = ts.wrapping_sub(base);

                                    let (msg_type, payload) = if unit.kind() == MediaKind::Video {
                                        (
                                            MessageType::Video as u8,
                                            flv::build_video_tag_cached(
                                                &unit,
                                                false,
                                                &handle.mount().derived_payloads,
                                            ),
                                        )
                                    } else {
                                        (MessageType::Audio as u8, flv::build_audio_tag(&unit, false))
                                    };

                                    if payload.is_empty() {
                                        continue;
                                    }
                                    if tx_clone.send(RtmpMessage {
                                        chunk_stream_id: if unit.kind() == MediaKind::Video { 6 } else { 7 },
                                        timestamp: rel_ts,
                                        msg_type,
                                        msg_stream_id: 1,
                                        payload,
                                    }).await.is_err() {
                                        break; // client disconnected
                                    }
                                }
                                Err(rtflow_mount::FrameRecvError::Lagged(_)) => {
                                    awaiting_key = true;
                                    continue;
                                }
                                Err(_) => break,
                            }
                        }
                    }
                }
            });
            *subscriber_task = Some(task);

            Some(responses)
        }

        RtmpCommand::Pause {
            transaction_id,
            pause,
        } => {
            if let SessionState::Playing { paused, .. } = &*state {
                paused.store(*pause, std::sync::atomic::Ordering::Relaxed);
                let (code, description) = if *pause {
                    ("NetStream.Pause.Notify", "Playback paused.")
                } else {
                    ("NetStream.Unpause.Notify", "Playback resumed.")
                };
                Some(vec![RtmpMessage {
                    chunk_stream_id: 5,
                    timestamp: 0,
                    msg_type: MessageType::CommandAmf0 as u8,
                    msg_stream_id: 1,
                    payload: command::on_status("status", code, description),
                }])
            } else {
                Some(vec![RtmpMessage {
                    chunk_stream_id: 5,
                    timestamp: 0,
                    msg_type: MessageType::CommandAmf0 as u8,
                    msg_stream_id: 1,
                    payload: command::error_response(
                        *transaction_id,
                        "NetStream.Pause.Failed",
                        "Not playing.",
                    ),
                }])
            }
        }

        RtmpCommand::Seek { transaction_id, .. } => {
            let (code, description) = if matches!(&*state, SessionState::Playing { .. }) {
                (
                    "NetStream.Seek.Failed",
                    "Seeking is not supported on live streams.",
                )
            } else {
                ("NetStream.Seek.Failed", "Not playing.")
            };
            Some(vec![RtmpMessage {
                chunk_stream_id: 5,
                timestamp: 0,
                msg_type: MessageType::CommandAmf0 as u8,
                msg_stream_id: 1,
                payload: command::error_response(*transaction_id, code, description),
            }])
        }

        RtmpCommand::DeleteStream { transaction_id, .. }
        | RtmpCommand::CloseStream { transaction_id, .. } => {
            // A player that calls deleteStream/closeStream expects media to
            // stop; previously playback continued until TCP disconnect.
            if let Some(task) = subscriber_task.take() {
                task.abort();
            }
            if let SessionState::Playing { app, .. } = state {
                *state = SessionState::Connected { app: app.clone() };
            }
            Some(vec![RtmpMessage {
                chunk_stream_id: 5,
                timestamp: 0,
                msg_type: MessageType::CommandAmf0 as u8,
                msg_stream_id: 1,
                payload: command::null_result(*transaction_id),
            }])
        }

        RtmpCommand::MetaData { data, .. } => {
            if let Some(data) = data {
                apply_metadata(state, data);
            }
            None
        }

        RtmpCommand::GetStreamLength { transaction_id, .. } => {
            // Return 0 for live streams
            let result = command::null_result(*transaction_id);
            Some(vec![RtmpMessage {
                chunk_stream_id: 3,
                timestamp: 0,
                msg_type: MessageType::CommandAmf0 as u8,
                msg_stream_id: 0,
                payload: result,
            }])
        }

        RtmpCommand::Generic { name, .. } => {
            debug!("RTMP: unhandled command: {name}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::h265_parameter_sets_from_hvcc;

    #[test]
    fn h265_hvcc_parameters_round_trip() {
        let vps = [0x40u8, 0x01, 0x0c];
        let sps = [0x42u8; 20];
        let pps = [0x44u8, 0x01];
        let hvcc = rtflow_media::bitstream::build_hevc_config_record(&vps, &sps, &pps)
            .expect("valid hvcC");
        let (parsed_vps, parsed_sps, parsed_pps) =
            h265_parameter_sets_from_hvcc(&hvcc).expect("parameters");
        assert_eq!(parsed_vps, vps);
        assert_eq!(parsed_sps, sps);
        assert_eq!(parsed_pps, pps);
    }
}
