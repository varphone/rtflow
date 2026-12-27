//! Producer side: connect to a server shm mount, receive the ring fds,
//! and push encoded access units into shared memory.

use crate::ShmError;
use crate::protocol::*;
use crate::ring::PushFrame;
use std::time::Duration;

/// Outcome of one [`ShmProducer::push`] call.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum PushOutcome {
    /// Frame committed to the ring (seq assigned).
    Accepted,
    /// Ring full; frame dropped (producer_seq not advanced).
    DroppedFull,
    /// Frame larger than one slot's payload capacity; dropped.
    DroppedTooLarge,
}

/// Options for [`ShmProducer::connect_with_options`].
#[derive(Clone, Copy, Debug)]
pub struct ConnectOptions {
    /// Socket timeout applied to the handshake request/reply exchange.
    pub handshake_timeout: Duration,
}

impl Default for ConnectOptions {
    fn default() -> Self {
        Self {
            handshake_timeout: Duration::from_secs(10),
        }
    }
}

/// Connected shm producer: owns the ring mapping and both eventfds.
#[cfg(target_os = "linux")]
pub struct ShmProducer {
    writer: crate::ring::RingWriter,
    data_ev: std::os::fd::OwnedFd,
    space_ev: std::os::fd::OwnedFd,
    _sock: std::os::unix::net::UnixStream,
}

#[cfg(target_os = "linux")]
impl ShmProducer {
    /// Connect to the server socket for `mount_path` and take over the ring.
    ///
    /// Blocks until the handshake reply (and fds) arrive; callers should use
    /// a connect timeout around this on application threads if needed (the
    /// socket itself is given a 10s read/write timeout for the handshake).
    pub fn connect(socket_path: &std::path::Path, mount_path: &str) -> Result<Self, ShmError> {
        Self::connect_inner(socket_path, mount_path, None, &ConnectOptions::default())
    }

    /// Connect and declare the stream's media description (codec, clock,
    /// dimensions, frame rate, channels per track) in the handshake.
    ///
    /// On mounts the server configured as `dynamic`, this description
    /// becomes the mount's current description for the session (format
    /// changes = disconnect and reconnect with a new description). On
    /// static mounts the server checks it against the configured tracks
    /// and rejects mismatches with `Handshake(STATUS_MISMATCH)`.
    pub fn connect_with_description(
        socket_path: &std::path::Path,
        mount_path: &str,
        description: &rtflow_media::MediaDescription,
    ) -> Result<Self, ShmError> {
        Self::connect_inner(
            socket_path,
            mount_path,
            Some(description),
            &ConnectOptions::default(),
        )
    }

    /// Connect with explicit options (e.g. a shorter handshake timeout).
    pub fn connect_with_options(
        socket_path: &std::path::Path,
        mount_path: &str,
        description: Option<&rtflow_media::MediaDescription>,
        options: &ConnectOptions,
    ) -> Result<Self, ShmError> {
        Self::connect_inner(socket_path, mount_path, description, options)
    }

    fn connect_inner(
        socket_path: &std::path::Path,
        mount_path: &str,
        description: Option<&rtflow_media::MediaDescription>,
        options: &ConnectOptions,
    ) -> Result<Self, ShmError> {
        use crate::unix::{get_u32, put_u32, recv_fds, send_fds};
        use std::io::{Read as _, Write as _};
        validate_connect_args(mount_path, description)?;
        let mut sock = std::os::unix::net::UnixStream::connect(socket_path)?;
        sock.set_read_timeout(Some(options.handshake_timeout))?;
        sock.set_write_timeout(Some(options.handshake_timeout))?;
        let mut req = [0u8; 16];
        put_u32(&mut req, 0, HANDSHAKE_MAGIC);
        put_u32(&mut req, 4, RING_VERSION);
        put_u32(&mut req, 8, mount_path.len() as u32);
        if description.is_some() {
            put_u32(&mut req, 12, HANDSHAKE_FLAG_DESCRIBE);
        }
        send_fds(&sock, &req, &[])?;
        sock.write_all(mount_path.as_bytes())?;
        if let Some(description) = description {
            let tracks: Vec<crate::protocol::TrackDesc> = description
                .tracks
                .iter()
                .map(|t| crate::protocol::TrackDesc {
                    track_id: t.id,
                    codec: t.codec,
                    clock_rate: t.clock_rate,
                    width: t.width,
                    height: t.height,
                    frame_rate: t.frame_rate,
                    channels: t.channels,
                })
                .collect();
            sock.write_all(&crate::protocol::encode_describe_blob(&tracks))?;
        }
        let mut buf = [0u8; 64];
        let (n, fds) = recv_fds(&sock, &mut buf)?;
        if n < 24 {
            // The ancillary segment normally arrives whole; top up a
            // short first read with plain reads for the remaining bytes.
            let Some(rest) = buf.get_mut(n..24) else {
                return Err(ShmError::Handshake(STATUS_BAD_REPLY));
            };
            sock.read_exact(rest)?;
        }
        if get_u32(&buf, 0) != HANDSHAKE_MAGIC {
            return Err(ShmError::Handshake(STATUS_BAD_REPLY));
        }
        let status = get_u32(&buf, 8) as i32;
        if status != STATUS_OK {
            return Err(ShmError::Handshake(status));
        }
        if fds.len() != 3 {
            return Err(ShmError::Closed);
        }
        let slot_count = get_u32(&buf, 12);
        let slot_size = get_u32(&buf, 16);
        let header_size = get_u32(&buf, 20);
        validate_ring_geometry(slot_count, slot_size, header_size)
            .map_err(|_| ShmError::Handshake(STATUS_BAD_REPLY))?;
        let total =
            ring_total_len(slot_count, slot_size).ok_or(ShmError::Handshake(STATUS_BAD_REPLY))?;
        let mut it = fds.into_iter();
        let (memfd, data_ev, space_ev) = match (it.next(), it.next(), it.next()) {
            (Some(memfd), Some(data_ev), Some(space_ev)) => (memfd, data_ev, space_ev),
            _ => return Err(ShmError::Closed),
        };
        // Mapping::from_fd re-validates magic/version/geometry/length
        // against the shared header itself (STATUS_BAD_RING on mismatch).
        let map = crate::ring::Mapping::from_fd(memfd, total)?;
        Ok(Self {
            writer: crate::ring::RingWriter::new(map),
            data_ev,
            space_ev,
            _sock: sock,
        })
    }

    /// Commit one frame; signals the consumer via the data eventfd.
    pub fn push(&mut self, frame: &PushFrame<'_>) -> Result<PushOutcome, ShmError> {
        let outcome = self.writer.push(frame);
        if outcome == PushOutcome::Accepted {
            write_eventfd(&self.data_ev, 1)?;
        }
        Ok(outcome)
    }

    /// Push, waiting for consumer space while the ring is full.
    ///
    /// Retries [`push`](Self::push) after each space signal until the frame
    /// is accepted, proves too large, the deadline passes (`DroppedFull`
    /// is returned), or an IO error occurs. `None` waits forever.
    /// Note the frame may already be committed if the signalling write
    /// after a successful ring push itself fails.
    pub fn push_wait(
        &mut self,
        frame: &PushFrame<'_>,
        timeout: Option<Duration>,
    ) -> Result<PushOutcome, ShmError> {
        // checked_add: an absurd timeout becomes "no deadline" instead
        // of overflowing Instant arithmetic.
        let deadline = timeout.and_then(|t| std::time::Instant::now().checked_add(t));
        loop {
            match self.push(frame)? {
                PushOutcome::Accepted => return Ok(PushOutcome::Accepted),
                PushOutcome::DroppedTooLarge => return Ok(PushOutcome::DroppedTooLarge),
                PushOutcome::DroppedFull => {}
            }
            let remaining = match deadline {
                Some(at) => match at.checked_duration_since(std::time::Instant::now()) {
                    Some(left) => Some(left),
                    None => return Ok(PushOutcome::DroppedFull),
                },
                None => None,
            };
            self.wait_space(remaining)?;
        }
    }

    /// Snapshot of the shared ring counters (drops, sequences, heartbeat).
    pub fn stats(&self) -> crate::ring::RingStats {
        self.writer.stats()
    }

    /// Payload capacity of one ring slot in bytes.
    pub fn slot_capacity(&self) -> usize {
        self.writer.capacity()
    }

    /// Block until the consumer signals free space (or `timeout` elapses).
    ///
    /// Returns true when at least one space signal was consumed. Simple
    /// producers may skip this and just drop frames on `DroppedFull`.
    pub fn wait_space(&self, timeout: Option<Duration>) -> Result<bool, ShmError> {
        use std::os::fd::AsRawFd;
        // checked_add: an absurd timeout becomes "no deadline" instead
        // of overflowing Instant arithmetic.
        let deadline = timeout.and_then(|t| std::time::Instant::now().checked_add(t));
        loop {
            let mut pfd = libc::pollfd {
                fd: self.space_ev.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let ms = match deadline {
                Some(at) => match at.checked_duration_since(std::time::Instant::now()) {
                    Some(left) => left.as_millis().min(i32::MAX as u128) as i32,
                    None => return Ok(false),
                },
                None => -1,
            };
            let n = unsafe { libc::poll(&mut pfd, 1, ms) };
            if n < 0 {
                let e = std::io::Error::last_os_error();
                if e.kind() == std::io::ErrorKind::Interrupted {
                    continue; // recompute remaining time against the deadline
                }
                return Err(e.into());
            }
            if n == 0 {
                return Ok(false);
            }
            let mut v = [0u8; 8];
            let read = unsafe {
                libc::read(
                    self.space_ev.as_raw_fd(),
                    v.as_mut_ptr() as *mut libc::c_void,
                    8,
                )
            };
            return Ok(read == 8);
        }
    }
}

#[cfg(target_os = "linux")]
impl std::fmt::Debug for ShmProducer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShmProducer").finish_non_exhaustive()
    }
}

#[cfg(target_os = "linux")]
fn validate_connect_args(
    mount_path: &str,
    description: Option<&rtflow_media::MediaDescription>,
) -> Result<(), ShmError> {
    if mount_path.is_empty() || mount_path.len() > 1024 {
        return Err(ShmError::InvalidArgument(
            "mount path length must be in 1..=1024",
        ));
    }
    if let Some(description) = description {
        if description.tracks.is_empty() || description.tracks.len() > MAX_TRACKS {
            return Err(ShmError::InvalidArgument(
                "described track count must be in 1..=8",
            ));
        }
        for (i, track) in description.tracks.iter().enumerate() {
            if track.clock_rate == 0 {
                return Err(ShmError::InvalidArgument("track clock_rate is zero"));
            }
            if codec_to_wire(track.codec) == 0 {
                return Err(ShmError::InvalidArgument("track codec has no wire id"));
            }
            if description.tracks.iter().take(i).any(|t| t.id == track.id) {
                return Err(ShmError::InvalidArgument(
                    "duplicate track id in description",
                ));
            }
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn write_eventfd(fd: &std::os::fd::OwnedFd, value: u64) -> Result<(), ShmError> {
    use std::os::fd::AsRawFd;
    let buf = value.to_le_bytes();
    let n = unsafe { libc::write(fd.as_raw_fd(), buf.as_ptr() as *const libc::c_void, 8) };
    if n == 8 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error().into())
    }
}

/// Producer stub for non-Linux targets: every operation is `Unsupported`.
#[cfg(not(target_os = "linux"))]
#[derive(Debug)]
pub struct ShmProducer {}

#[cfg(not(target_os = "linux"))]
impl ShmProducer {
    /// Connect to a server shm socket (always `Unsupported` off Linux).
    pub fn connect(_socket_path: &std::path::Path, _mount_path: &str) -> Result<Self, ShmError> {
        Err(ShmError::Unsupported)
    }

    /// Connect with a declared description (always `Unsupported` off Linux).
    pub fn connect_with_description(
        _socket_path: &std::path::Path,
        _mount_path: &str,
        _description: &rtflow_media::MediaDescription,
    ) -> Result<Self, ShmError> {
        Err(ShmError::Unsupported)
    }

    /// Connect with options (always `Unsupported` off Linux).
    pub fn connect_with_options(
        _socket_path: &std::path::Path,
        _mount_path: &str,
        _description: Option<&rtflow_media::MediaDescription>,
        _options: &ConnectOptions,
    ) -> Result<Self, ShmError> {
        Err(ShmError::Unsupported)
    }

    /// Push one frame (always `Unsupported` off Linux).
    pub fn push(&mut self, _frame: &PushFrame<'_>) -> Result<PushOutcome, ShmError> {
        Err(ShmError::Unsupported)
    }

    /// Push with waiting (always `Unsupported` off Linux).
    pub fn push_wait(
        &mut self,
        _frame: &PushFrame<'_>,
        _timeout: Option<Duration>,
    ) -> Result<PushOutcome, ShmError> {
        Err(ShmError::Unsupported)
    }

    /// Ring counters snapshot (all zero off Linux).
    pub fn stats(&self) -> crate::ring::RingStats {
        crate::ring::RingStats::default()
    }

    /// Slot payload capacity (0 off Linux).
    pub fn slot_capacity(&self) -> usize {
        0
    }

    /// Wait for consumer space signal (always `Unsupported` off Linux).
    pub fn wait_space(&self, _timeout: Option<Duration>) -> Result<bool, ShmError> {
        Err(ShmError::Unsupported)
    }
}
