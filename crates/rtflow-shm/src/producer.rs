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
        Self::connect_inner(socket_path, mount_path, None)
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
        Self::connect_inner(socket_path, mount_path, Some(description))
    }

    fn connect_inner(
        socket_path: &std::path::Path,
        mount_path: &str,
        description: Option<&rtflow_media::MediaDescription>,
    ) -> Result<Self, ShmError> {
        use crate::unix::{get_u32, put_u32, recv_fds, send_fds};
        use std::io::Write;
        let mut sock = std::os::unix::net::UnixStream::connect(socket_path)?;
        sock.set_read_timeout(Some(Duration::from_secs(10)))?;
        sock.set_write_timeout(Some(Duration::from_secs(10)))?;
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
        if n < 24 || get_u32(&buf, 0) != HANDSHAKE_MAGIC {
            return Err(ShmError::Handshake(-100));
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
        let total = header_size as usize + slot_count as usize * slot_size as usize;
        let mut it = fds.into_iter();
        let (memfd, data_ev, space_ev) =
            (it.next().unwrap(), it.next().unwrap(), it.next().unwrap());
        let map = crate::ring::Mapping::from_fd(memfd, total)?;
        if map.read_u32(RH_MAGIC) != RING_MAGIC || map.read_u32(RH_VERSION) != RING_VERSION {
            return Err(ShmError::Handshake(-101));
        }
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

    /// Block until the consumer signals free space (or `timeout` elapses).
    ///
    /// Returns true when at least one space signal was consumed. Simple
    /// producers may skip this and just drop frames on `DroppedFull`.
    pub fn wait_space(&self, timeout: Option<Duration>) -> Result<bool, ShmError> {
        use std::os::fd::AsRawFd;
        let mut pfd = libc::pollfd {
            fd: self.space_ev.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ms = timeout.map(|d| d.as_millis() as i32).unwrap_or(-1);
        let n = unsafe { libc::poll(&mut pfd, 1, ms) };
        if n < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                return Ok(false);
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
        Ok(read == 8)
    }
}

#[cfg(target_os = "linux")]
impl std::fmt::Debug for ShmProducer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShmProducer").finish_non_exhaustive()
    }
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

    /// Push one frame (always `Unsupported` off Linux).
    pub fn push(&mut self, _frame: &PushFrame<'_>) -> Result<PushOutcome, ShmError> {
        Err(ShmError::Unsupported)
    }

    /// Wait for consumer space signal (always `Unsupported` off Linux).
    pub fn wait_space(&self, _timeout: Option<Duration>) -> Result<bool, ShmError> {
        Err(ShmError::Unsupported)
    }
}
