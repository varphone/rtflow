//! ALSA microphone capture (Linux).
//!
//! PCM from the device is compressed to G.711 (A-law by default), so the audio
//! rides along with the video through RTSP, FLV, HLS and MPEG-TS with no
//! transcoding and no extra buffering stage.

use crate::audio_types::{MicrophoneConfig, MicrophoneStats};
use alsa::pcm::{Access, Format as AlsaFormat, HwParams, PCM};
use alsa::{Direction, Error as AlsaError, ValueOr};
use bytes::Bytes;
use rtflow_core::error::{Error, Result};
use rtflow_media::AccessUnit;
use rtflow_mount::{LocalPublisher, PushResult};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::Duration,
};

/// A running microphone capture task.
pub struct MicrophoneTask {
    config: MicrophoneConfig,
    stats: Arc<MicrophoneStats>,
    cancel: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl MicrophoneTask {
    /// Configuration in use.
    pub fn config(&self) -> &MicrophoneConfig {
        &self.config
    }

    /// Packets captured so far.
    pub fn packets(&self) -> u64 {
        self.stats.packets()
    }

    /// Frames the mount refused.
    pub fn dropped(&self) -> u64 {
        self.stats.dropped()
    }

    /// Stop capturing and release the device.
    pub fn shutdown(mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for MicrophoneTask {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Local microphone source.
pub struct MicrophoneSource;

impl MicrophoneSource {
    /// Open the device and start pushing G.711 packets into the publisher.
    pub fn spawn(publisher: LocalPublisher, config: MicrophoneConfig) -> Result<MicrophoneTask> {
        Self::spawn_with_origin(publisher, config, std::time::Instant::now())
    }

    /// Like [`spawn`](Self::spawn) but packet PTS are measured from `origin`.
    ///
    /// Pass the same origin to a [`CameraSource`](crate::CameraSource) so
    /// audio and video share one clock.
    pub fn spawn_with_origin(
        publisher: LocalPublisher,
        config: MicrophoneConfig,
        origin: std::time::Instant,
    ) -> Result<MicrophoneTask> {
        config.validate()?;
        let cancel = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(MicrophoneStats::default());
        let (ready_tx, ready_rx) = mpsc::channel::<Result<()>>();
        let thread_cancel = Arc::clone(&cancel);
        let thread_stats = Arc::clone(&stats);
        let thread_config = config.clone();
        let handle = std::thread::Builder::new()
            .name("rtflow-mic".into())
            .spawn(move || {
                run_capture(
                    thread_config,
                    publisher,
                    thread_cancel,
                    thread_stats,
                    ready_tx,
                    origin,
                );
            })
            .map_err(|error| Error::Media(format!("cannot start microphone thread: {error}")))?;

        match ready_rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                cancel.store(true, Ordering::Relaxed);
                let _ = handle.join();
                return Err(error);
            }
            Err(_) => {
                cancel.store(true, Ordering::Relaxed);
                return Err(Error::Media(
                    "microphone did not become ready in time".into(),
                ));
            }
        }
        Ok(MicrophoneTask {
            config,
            stats,
            cancel,
            handle: Some(handle),
        })
    }
}

fn open_capture(config: &MicrophoneConfig) -> Result<PCM> {
    let pcm = PCM::new(config.device.as_str(), Direction::Capture, false).map_err(alsa_error)?;
    {
        let hwp = HwParams::any(&pcm).map_err(alsa_error)?;
        hwp.set_channels(config.channels).map_err(alsa_error)?;
        hwp.set_rate(config.sample_rate, ValueOr::Nearest)
            .map_err(alsa_error)?;
        hwp.set_format(AlsaFormat::s16()).map_err(alsa_error)?;
        hwp.set_access(Access::RWInterleaved).map_err(alsa_error)?;
        // One period per packet: each read returns one RTP payload, which keeps
        // latency low and the cancel check between reads responsive.
        let frames = config.frames_per_packet() as alsa::pcm::Frames;
        hwp.set_period_size_near(frames, ValueOr::Nearest)
            .map_err(alsa_error)?;
        pcm.hw_params(&hwp).map_err(alsa_error)?;
    }
    pcm.start().map_err(alsa_error)?;
    Ok(pcm)
}

fn alsa_error(error: AlsaError) -> Error {
    Error::Media(format!("ALSA: {error}"))
}

fn run_capture(
    config: MicrophoneConfig,
    publisher: LocalPublisher,
    cancel: Arc<AtomicBool>,
    stats: Arc<MicrophoneStats>,
    ready: mpsc::Sender<Result<()>>,
    origin: std::time::Instant,
) {
    let pcm = match open_capture(&config) {
        Ok(pcm) => pcm,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    let input = match pcm.io_i16() {
        Ok(input) => input,
        Err(error) => {
            let _ = ready.send(Err(alsa_error(error)));
            return;
        }
    };
    if ready.send(Ok(())).is_err() {
        return;
    }
    tracing::info!(
        device = %config.device,
        rate = config.sample_rate,
        channels = config.channels,
        codec = config.codec.as_str(),
        packet_ms = config.packet_ms,
        "microphone capture started"
    );

    let frames_per_packet = config.frames_per_packet();
    let mut samples = vec![
        0i16;
        frames_per_packet
            .checked_mul(config.channels as usize)
            .unwrap_or(0)
    ];
    let mut mono: Vec<i16> = Vec::with_capacity(frames_per_packet);
    let mut encoded: Vec<u8> = Vec::with_capacity(frames_per_packet);
    let mut rtp_timestamp: u32 = 0;

    while !cancel.load(Ordering::Relaxed) {
        let read = match input.readi(&mut samples) {
            Ok(read) => read,
            Err(error) => {
                stats.errors.fetch_add(1, Ordering::Relaxed);
                tracing::warn!(error = %error, "microphone read failed");
                continue;
            }
        };
        if read == 0 {
            continue;
        }
        let frames = read.checked_div(config.channels as usize).unwrap_or(0);
        if frames == 0 {
            continue;
        }
        encoded.clear();
        if config.channels == 1 {
            config.codec.encode(&samples[..frames], &mut encoded);
        } else {
            mono.clear();
            for frame in samples[..read].chunks_exact(config.channels as usize) {
                let sum: i32 = frame.iter().map(|sample| i32::from(*sample)).sum();
                mono.push(sum.checked_div(config.channels as i32).unwrap_or(0) as i16);
            }
            config.codec.encode(&mono, &mut encoded);
        }

        let unit = AccessUnit {
            track_id: config.track_id,
            codec: config.codec.codec(),
            pts: crate::clock::pts_since(origin, std::time::Instant::now()),
            dts: None,
            rtp_timestamp,
            is_keyframe: true,
            data: Bytes::copy_from_slice(&encoded),
            nal_offsets: None,
        };
        match publisher.try_push(unit) {
            Ok(PushResult::Accepted) => {}
            Ok(_) => {
                stats.dropped.fetch_add(1, Ordering::Relaxed);
            }
            Err(error) => {
                stats.dropped.fetch_add(1, Ordering::Relaxed);
                tracing::trace!(error = %error, "microphone packet rejected by mount");
            }
        }
        stats.packets.fetch_add(1, Ordering::Relaxed);
        stats.samples.fetch_add(frames as u64, Ordering::Relaxed);
        rtp_timestamp = rtp_timestamp.wrapping_add(frames as u32);
    }
    tracing::info!("microphone capture stopped");
}
