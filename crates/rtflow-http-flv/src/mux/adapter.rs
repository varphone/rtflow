use super::FlvMuxer;
use bytes::{Bytes, BytesMut};
use rtflow_core::error::Result;
use rtflow_media::{AccessUnit, MediaDescription, Muxer};

/// [`Muxer`] adapter over the pull-style [`FlvMuxer`]: encoded tags are
/// buffered and drained via `take_output`/`finish`, with the FLV file
/// header emitted once at the first drain. Sequence headers are built by
/// `FlvMuxer::encode` from in-band parameter sets on keyframes; the HTTP
/// handler path additionally seeds them from fmtp via
/// `configure_sequence_headers`.
pub struct FlvMuxerAdapter {
    inner: FlvMuxer,
    description: MediaDescription,
    pending: BytesMut,
    header_written: bool,
}

impl FlvMuxerAdapter {
    pub fn new(description: &MediaDescription) -> Self {
        Self {
            inner: FlvMuxer::new(description),
            description: description.clone(),
            pending: BytesMut::new(),
            header_written: false,
        }
    }

    fn ensure_header(&mut self) {
        if !self.header_written {
            self.pending.extend_from_slice(&self.inner.flv_header());
            self.header_written = true;
        }
    }
}

impl Muxer for FlvMuxerAdapter {
    fn description(&self) -> &MediaDescription {
        &self.description
    }

    fn write_unit(&mut self, unit: &AccessUnit) -> Result<()> {
        self.ensure_header();
        let tags = self.inner.encode(unit);
        self.pending.extend_from_slice(&tags);
        Ok(())
    }

    fn take_output(&mut self) -> Bytes {
        self.ensure_header();
        self.pending.split_to(self.pending.len()).freeze()
    }

    fn finish(self: Box<Self>) -> Result<Bytes> {
        let mut this = *self;
        this.ensure_header();
        Ok(this.pending.split_to(this.pending.len()).freeze())
    }
}
