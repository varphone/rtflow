//! Encoded file sources and container demuxers.
//!
//! The file layer only demuxes and normalizes encoded access units. It never
//! decodes or transcodes, so the live-source RTP path remains unchanged.

#![deny(clippy::indexing_slicing, clippy::arithmetic_side_effects)]
mod bitstream;
#[cfg(feature = "mkv")]
mod matroska;
#[cfg(feature = "mp4")]
mod mp4;
mod mpeg_ts;
mod raw;
mod source;
mod vod;

pub use rtflow_media::demux::{DemuxedSample, Demuxer};
pub use source::{
    ContainerFormat, FilePlayback, FileSource, FileSourceOptions, LoopMode, PlaybackStats,
    RawFormat,
};
pub use vod::FileVodSource;
