//! Shared-memory ingest configuration (`[shm]` section).
//!
//! Each `[[shm.mounts]]` entry registers a local mount backed by a memfd
//! ring that an external producer process writes to (see
//! `docs/guides/shared-memory-push.md`). Disabled mounts and a disabled
//! section register nothing.

use super::ConfigError;
use bytes::Bytes;
use rtflow::media::{MediaDescription, TrackDescription};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::Arc;

/// Top-level `[shm]` section.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct ShmSection {
    /// Master switch for all configured shm mounts.
    pub enabled: bool,
    /// Directory holding per-mount Unix sockets (empty = `state_dir/shm`).
    pub socket_dir: String,
    /// Configured shared-memory mounts.
    pub mounts: Vec<ShmMount>,
}

impl Default for ShmSection {
    fn default() -> Self {
        Self {
            enabled: true,
            socket_dir: String::new(),
            mounts: Vec::new(),
        }
    }
}

impl ShmSection {
    pub(crate) fn validate(&self) -> Result<(), ConfigError> {
        if !self.enabled {
            return Ok(());
        }
        let mut seen: HashSet<&str> = HashSet::new();
        for mount in &self.mounts {
            mount.validate()?;
            if mount.enabled && !seen.insert(mount.path.as_str()) {
                return Err(ConfigError::Invalid(format!(
                    "shm.mounts: duplicate path {}",
                    mount.path
                )));
            }
        }
        Ok(())
    }
}

/// One shared-memory mount.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct ShmMount {
    /// Mount path (e.g. `/live/cam1`).
    pub path: String,
    /// Whether this mount is registered at startup.
    pub enabled: bool,
    /// Accept the producer's handshake description as authoritative
    /// (format changes take effect on reconnect) instead of requiring it
    /// to match `tracks` below. With `false` (default) the configured
    /// tracks are authoritative and mismatched descriptions are rejected.
    pub dynamic: bool,
    /// Ring slot count (2..=1024).
    pub slots: u32,
    /// Bytes per slot including the slot header (payload capacity is
    /// `slot_size - 48`, must be a multiple of 8); total mapping is
    /// capped at 256 MiB per mount.
    pub slot_size: u32,
    /// Declared media tracks (ids are assigned in order).
    pub tracks: Vec<ShmTrack>,
}

impl Default for ShmMount {
    fn default() -> Self {
        Self {
            path: String::new(),
            enabled: true,
            dynamic: false,
            slots: 32,
            slot_size: 512 * 1024,
            tracks: Vec::new(),
        }
    }
}

/// One declared media track of an shm mount.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct ShmTrack {
    /// Codec name (`h264`, `aac`, `opus`, ...; see rtflow::shm::protocol).
    pub codec: String,
    /// RTP clock rate in Hz (90000 video, sample rate for audio).
    pub clock_rate: u32,
    /// Video width in pixels (video tracks).
    pub width: Option<u32>,
    /// Video height in pixels (video tracks).
    pub height: Option<u32>,
    /// Frame rate as `30` or `30/1` (video tracks).
    pub frame_rate: Option<String>,
    /// Audio channels (audio tracks).
    pub channels: Option<u8>,
}

fn parse_frame_rate(raw: &str) -> Option<(u32, u32)> {
    let (num, den) = match raw.split_once('/') {
        Some((n, d)) => (n.trim().parse().ok()?, d.trim().parse().ok()?),
        None => (raw.trim().parse().ok()?, 1),
    };
    if num == 0 || den == 0 {
        None
    } else {
        Some((num, den))
    }
}

impl ShmMount {
    fn validate(&self) -> Result<(), ConfigError> {
        if !self.enabled {
            return Ok(());
        }
        let bad = |msg: &str| ConfigError::Invalid(format!("shm.mounts[{}]: {msg}", self.path));
        if !self.path.starts_with('/') || self.path.len() < 2 || self.path.contains("..") {
            return Err(bad("path must be an absolute-like mount path"));
        }
        if !(2..=rtflow::shm::protocol::MAX_SLOTS).contains(&self.slots) {
            return Err(bad("slots must be in 2..=1024"));
        }
        if self.slot_size < 1024 {
            return Err(bad("slot_size must be >= 1024"));
        }
        if !self.slot_size.is_multiple_of(8) {
            return Err(bad("slot_size must be a multiple of 8"));
        }
        match rtflow::shm::protocol::ring_total_len(self.slots, self.slot_size) {
            Some(total) if (total as u64) <= rtflow::shm::protocol::MAX_MAPPING_BYTES => {}
            _ => return Err(bad("ring mapping exceeds 256MiB")),
        }
        if self.tracks.len() > rtflow::shm::protocol::MAX_TRACKS {
            return Err(bad("at most 8 tracks per mount"));
        }
        if self.tracks.is_empty() && !self.dynamic {
            return Err(bad("tracks must not be empty unless dynamic is enabled"));
        }
        for track in &self.tracks {
            if rtflow::shm::protocol::codec_from_name(&track.codec).is_none() {
                return Err(bad(&format!("unknown codec {}", track.codec)));
            }
            if track.clock_rate == 0 {
                return Err(bad("clock_rate is zero"));
            }
            if track.width == Some(0) || track.height == Some(0) {
                return Err(bad("width/height must be nonzero when set"));
            }
            if let Some(fr) = &track.frame_rate
                && parse_frame_rate(fr).is_none()
            {
                return Err(bad(&format!("invalid frame_rate {fr}")));
            }
        }
        Ok(())
    }

    /// Build the SDP-equivalent media description for this mount.
    pub fn description(&self) -> Result<MediaDescription, ConfigError> {
        self.validate()?;
        let tracks = self
            .tracks
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let codec = rtflow::shm::protocol::codec_from_name(&t.codec).ok_or_else(|| {
                    ConfigError::Invalid(format!(
                        "shm.mounts[{}]: unknown codec {}",
                        self.path, t.codec
                    ))
                })?;
                Ok(TrackDescription {
                    simulcast_id: None,
                    id: i as u8,
                    kind: rtflow::shm::protocol::kind_of_codec(codec),
                    codec,
                    clock_rate: t.clock_rate,
                    channels: t.channels,
                    payload_type: 96u8.wrapping_add(i as u8),
                    fmtp: None,
                    control: Arc::from(format!("track{i}")),
                    width: t.width,
                    height: t.height,
                    frame_rate: t.frame_rate.as_deref().and_then(parse_frame_rate),
                    direction: None,
                    ptime: None,
                    rtcp: None,
                    bandwidth_as: None,
                    rtx: None,
                    crypto: None,
                    extradata: Bytes::new(),
                })
            })
            .collect::<Result<Vec<_>, ConfigError>>()?;
        Ok(MediaDescription::new(self.path.clone(), tracks))
    }
}
