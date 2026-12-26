use super::Mp4SegmentWriter;
use super::*;
use bytes::Bytes;
use rtflow_core::error::Result;
use rtflow_media::Muxer;
use std::time::Duration;

/// [`Muxer`] adapter over [`Mp4SegmentWriter`]: fragmented-MP4 segment
/// files written through the generic media output interface.
pub struct Mp4Muxer {
    inner: Mp4SegmentWriter,
}

impl Mp4Muxer {
    pub fn create(
        directory: &Path,
        description: &MediaDescription,
        start_pts: Duration,
        max_pending_bytes: u64,
    ) -> Result<Self> {
        Ok(Self {
            inner: Mp4SegmentWriter::create(directory, description, start_pts, max_pending_bytes)?,
        })
    }
}

impl Muxer for Mp4Muxer {
    fn description(&self) -> &MediaDescription {
        &self.inner.description
    }

    fn write_unit(&mut self, unit: &AccessUnit) -> Result<()> {
        self.inner.write_unit(unit)
    }

    fn finish(self: Box<Self>) -> Result<Bytes> {
        let this = *self;
        this.inner.finalize(false)?;
        Ok(Bytes::new())
    }
}
