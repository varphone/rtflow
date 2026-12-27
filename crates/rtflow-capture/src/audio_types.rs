//! Microphone configuration types (platform independent).

use crate::g711::G711Codec;
use rtflow_core::error::{Error, Result};
use rtflow_media::{MediaDescription, TrackDescription};
use std::sync::atomic::{AtomicU64, Ordering};

/// G.711 clock rate (fixed by the codec).
pub const SAMPLE_RATE: u32 = 8_000;

/// Companding law used for the captured audio.
pub type MicrophoneCodec = G711Codec;

/// Microphone capture configuration.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MicrophoneConfig {
    /// ALSA device name (`default`, `plughw:3,0`, ...).
    pub device: String,
    /// Capture rate; G.711 is 8 kHz, the ALSA plugin handles conversion.
    pub sample_rate: u32,
    /// Channels to open (1 is enough: the stream is mixed to mono).
    pub channels: u32,
    /// G.711 law to encode to.
    pub codec: MicrophoneCodec,
    /// Packet duration in milliseconds (10/20 are the usual RTP values).
    pub packet_ms: u32,
    /// Track id inside the mount (0 for an audio-only mount; 1 when the video
    /// track already uses 0).
    pub track_id: u8,
}

impl Default for MicrophoneConfig {
    fn default() -> Self {
        Self {
            device: "default".into(),
            sample_rate: SAMPLE_RATE,
            channels: 1,
            codec: MicrophoneCodec::Alaw,
            packet_ms: 20,
            track_id: 0,
        }
    }
}

impl MicrophoneConfig {
    /// Validate before opening the device.
    pub fn validate(&self) -> Result<()> {
        if self.device.trim().is_empty() {
            return Err(Error::InvalidConfig("microphone device is empty".into()));
        }
        if self.sample_rate != SAMPLE_RATE {
            return Err(Error::InvalidConfig(format!(
                "G.711 needs {} Hz, got {}",
                SAMPLE_RATE, self.sample_rate
            )));
        }
        if !(1..=2).contains(&self.channels) {
            return Err(Error::InvalidConfig(
                "microphone channels must be 1 or 2".into(),
            ));
        }
        if !(5..=100).contains(&self.packet_ms) {
            return Err(Error::InvalidConfig(
                "microphone packet_ms must be 5..=100".into(),
            ));
        }
        Ok(())
    }

    /// Frames per RTP packet.
    pub fn frames_per_packet(&self) -> usize {
        (self.sample_rate as usize)
            .checked_mul(self.packet_ms as usize)
            .and_then(|v| v.checked_div(1000))
            .unwrap_or(0)
    }

    /// Mount description for the audio track.
    pub fn description(&self) -> MediaDescription {
        let track = TrackDescription::pcma_audio(self.track_id, SAMPLE_RATE, 1);
        MediaDescription::new("microphone", vec![track])
    }

    /// The same description, renamed for a combined camera+microphone mount.
    pub fn track(&self) -> TrackDescription {
        TrackDescription::pcma_audio(self.track_id, SAMPLE_RATE, 1)
    }
}

/// Audio capture counters.
#[derive(Debug, Default)]
pub struct MicrophoneStats {
    pub(crate) packets: AtomicU64,
    pub(crate) samples: AtomicU64,
    pub(crate) dropped: AtomicU64,
    pub(crate) errors: AtomicU64,
}

impl MicrophoneStats {
    /// Packets captured so far.
    pub fn packets(&self) -> u64 {
        self.packets.load(Ordering::Relaxed)
    }

    /// PCM frames encoded so far.
    pub fn samples(&self) -> u64 {
        self.samples.load(Ordering::Relaxed)
    }

    /// Mount-refused packets.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Device errors.
    pub fn errors(&self) -> u64 {
        self.errors.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_8khz_mono_alaw_20ms() {
        let config = MicrophoneConfig::default();
        assert_eq!(config.device, "default");
        assert_eq!(config.sample_rate, 8_000);
        assert_eq!(config.channels, 1);
        assert_eq!(config.codec, MicrophoneCodec::Alaw);
        assert_eq!(config.frames_per_packet(), 160);
        config.validate().expect("default is valid");
    }

    #[test]
    fn validates_the_configuration() {
        assert!(
            MicrophoneConfig {
                sample_rate: 44_100,
                ..MicrophoneConfig::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            MicrophoneConfig {
                channels: 3,
                ..MicrophoneConfig::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            MicrophoneConfig {
                packet_ms: 0,
                ..MicrophoneConfig::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            MicrophoneConfig {
                device: String::new(),
                ..MicrophoneConfig::default()
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn description_uses_the_alaw_track() {
        let description = MicrophoneConfig::default().description();
        assert_eq!(description.tracks[0].codec, rtflow_media::Codec::Pcma);
        assert_eq!(description.tracks[0].clock_rate, 8_000);
    }
}
