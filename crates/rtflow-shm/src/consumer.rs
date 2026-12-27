//! Consumer side: server-owned ring reading and the mount ingest loop that
//! turns committed slots into `AccessUnit`s for a `LocalPublisher`.

use crate::ShmError;
use crate::protocol::*;
use crate::ring::SlotFrame;
use rtflow_media::{AccessUnit, MediaDescription};
use std::time::Duration;

/// Server-side ring consumer (one producer session).
#[cfg(target_os = "linux")]
pub struct ShmConsumer {
    reader: crate::ring::RingReader,
    data_ev: tokio::io::unix::AsyncFd<std::os::fd::OwnedFd>,
    space_ev: std::os::fd::OwnedFd,
}

#[cfg(target_os = "linux")]
impl ShmConsumer {
    /// Build a consumer from the three ring fds and the total mapping length.
    pub fn from_fds(
        memfd: std::os::fd::OwnedFd,
        data_ev: std::os::fd::OwnedFd,
        space_ev: std::os::fd::OwnedFd,
        total_len: usize,
    ) -> Result<Self, ShmError> {
        let map = crate::ring::Mapping::from_fd(memfd, total_len)?;
        if map.read_u32(RH_MAGIC) != RING_MAGIC || map.read_u32(RH_VERSION) != RING_VERSION {
            return Err(ShmError::Handshake(-101));
        }
        #[allow(deprecated)] // eventfd is nonblocking; register() is unsafe for the same fd
        let data_ev = tokio::io::unix::AsyncFd::new(data_ev)?;
        Ok(Self {
            reader: crate::ring::RingReader::new(map),
            data_ev,
            space_ev,
        })
    }

    /// Wait until the producer signals new data (or an error occurs).
    pub async fn wait_readable(&mut self) -> Result<(), ShmError> {
        use std::os::fd::AsRawFd;
        loop {
            let mut guard = self.data_ev.readable().await.map_err(ShmError::from)?;
            let mut buf = [0u8; 8];
            match guard.try_io(|inner| {
                let n = unsafe {
                    libc::read(
                        inner.get_ref().as_raw_fd(),
                        buf.as_mut_ptr() as *mut libc::c_void,
                        8,
                    )
                };
                if n == 8 {
                    Ok(())
                } else {
                    Err(std::io::Error::last_os_error())
                }
            }) {
                Ok(Ok(())) => {
                    guard.clear_ready();
                    return Ok(());
                }
                Ok(Err(e)) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
                Ok(Err(e)) => return Err(e.into()),
                Err(_) => continue,
            }
        }
    }

    /// Pop the next committed frame, if any (signals space afterwards).
    pub fn poll_frame(&mut self) -> Option<SlotFrame> {
        let frame = self.reader.poll_frame()?;
        write_eventfd(&self.space_ev, 1);
        Some(frame)
    }

    /// Count a frame rejected after reading (bad codec/track/length).
    pub fn note_invalid(&self) {
        self.reader.note_invalid();
    }
}

#[cfg(target_os = "linux")]
fn write_eventfd(fd: &std::os::fd::OwnedFd, value: u64) {
    use std::os::fd::AsRawFd;
    let buf = value.to_le_bytes();
    unsafe { libc::write(fd.as_raw_fd(), buf.as_ptr() as *const libc::c_void, 8) };
}

/// Consumer stub for non-Linux targets.
#[cfg(not(target_os = "linux"))]
pub struct ShmConsumer {}

#[cfg(not(target_os = "linux"))]
impl ShmConsumer {
    /// Poll one frame (always `None` off Linux).
    pub fn poll_frame(&mut self) -> Option<SlotFrame> {
        None
    }

    /// Wait for data (always `Unsupported` off Linux).
    pub async fn wait_readable(&mut self) -> Result<(), ShmError> {
        Err(ShmError::Unsupported)
    }

    /// Count a rejected frame (no-op off Linux).
    pub fn note_invalid(&self) {}
}

/// Convert a raw slot into an `AccessUnit` for `description`, or `None`
/// when the slot's track/codec does not match (counted by the caller).
#[cfg(target_os = "linux")]
fn slot_to_unit(frame: &SlotFrame, description: &MediaDescription) -> Option<AccessUnit> {
    let codec = crate::protocol::wire_to_codec(frame.codec_wire)?;
    let track = description.tracks.iter().find(|t| t.id == frame.track_id)?;
    if track.codec != codec {
        return None;
    }
    let rtp_ts = if frame.rtp_ts != 0 {
        frame.rtp_ts
    } else {
        ((frame.pts_ns as u128 * track.clock_rate as u128) / 1_000_000_000) as u32
    };
    Some(AccessUnit {
        track_id: frame.track_id,
        codec,
        pts: Duration::from_nanos(frame.pts_ns),
        dts: frame
            .dts_ns
            .filter(|v| *v >= 0)
            .map(|v| Duration::from_nanos(v as u64)),
        rtp_timestamp: rtp_ts,
        is_keyframe: frame.keyframe,
        data: frame.payload.clone(),
        nal_offsets: None,
    })
}

/// Parameters for [`serve_publisher`].
#[cfg(target_os = "linux")]
pub struct ServePublisherParams {
    /// Unix socket path to bind for producer handshakes.
    pub socket_path: std::path::PathBuf,
    /// Mount path a producer must claim in its handshake.
    pub mount_path: String,
    /// Ring slot count (see `protocol` ring layout limits).
    pub slots: u32,
    /// Bytes per ring slot, including the slot header.
    pub slot_size: u32,
    /// Handle of the mount sessions publish into.
    pub handle: rtflow_mount::MountHandle,
    /// Configured (static) description; authoritative unless `dynamic`
    /// and the producer declares its own description.
    pub description: MediaDescription,
    /// Accept the producer's handshake description as authoritative for
    /// the session (format changes take effect on reconnect).
    pub dynamic: bool,
    /// Cancels the accept loop and any live session when fired.
    pub cancel: tokio_util::sync::CancellationToken,
}

/// Serve one shm mount: bind the socket, create the ring, then loop
/// accepting producer sessions until `cancel` fires. Only one producer
/// session is active at a time; later connects get a BUSY handshake reply.
/// Each session's frames are pushed into the mount via `handle`; in
/// `dynamic` mode the producer's handshake description replaces the
/// mount description for the session, otherwise it must match it.
/// Disconnects simply return to accepting.
#[cfg(target_os = "linux")]
pub async fn serve_publisher(params: ServePublisherParams) -> Result<(), ShmError> {
    let ServePublisherParams {
        socket_path,
        mount_path,
        slots,
        slot_size,
        handle,
        description,
        dynamic,
        cancel,
    } = params;
    if let Some(parent) = socket_path.parent() {
        std::fs::create_dir_all(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
    }
    let _ = std::fs::remove_file(&socket_path);
    let listener = tokio::net::UnixListener::bind(&socket_path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600));
    }
    let (_ring_map, data_ev, space_ev) = crate::ring::Mapping::create(slots, slot_size)?;
    let total = crate::ring::total_len(slots, slot_size);
    let memfd_for_pass = _ring_map.fd.try_clone()?;
    let busy = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    loop {
        let (stream, _) = tokio::select! {
            _ = cancel.cancelled() => break,
            accepted = listener.accept() => match accepted { Ok(v) => v, Err(_) => continue },
        };
        if busy.swap(true, std::sync::atomic::Ordering::AcqRel) {
            reply_status(stream, STATUS_BUSY, slots, slot_size);
            continue;
        }
        let session_cancel = cancel.child_token();
        let busy_flag = busy.clone();
        let memfd2 = memfd_for_pass.try_clone()?;
        let data_ev2 = data_ev.try_clone()?;
        let space_ev2 = space_ev.try_clone()?;
        let handle2 = handle.clone();
        let desc2 = description.clone();
        let path2 = mount_path.clone();
        tokio::spawn(async move {
            let _guard = BusyGuard(busy_flag);
            let publisher = match handle2.publisher() {
                Ok(p) => p,
                Err(e) => {
                    tracing::warn!(mount = %path2, error = %e, "shm mount publisher unavailable");
                    return;
                }
            };
            if let Err(e) = run_session(SessionParams {
                stream,
                memfd: &memfd2,
                data_ev: &data_ev2,
                space_ev: &space_ev2,
                total_len: total,
                slots,
                slot_size,
                publisher: &publisher,
                description: &desc2,
                mount_path: &path2,
                handle: &handle2,
                dynamic,
                session_cancel,
            })
            .await
            {
                tracing::warn!(mount = %path2, error = %e, "shm producer session ended with error");
            }
        });
    }
    let _ = std::fs::remove_file(&socket_path);
    Ok(())
}

#[cfg(target_os = "linux")]
struct BusyGuard(std::sync::Arc<std::sync::atomic::AtomicBool>);

#[cfg(target_os = "linux")]
impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::Release);
    }
}

#[cfg(target_os = "linux")]
fn reply_status(stream: tokio::net::UnixStream, status: i32, slots: u32, slot_size: u32) {
    use std::os::fd::{AsRawFd, FromRawFd as _};
    let mut resp = [0u8; 24];
    crate::unix::put_u32(&mut resp, 0, HANDSHAKE_MAGIC);
    crate::unix::put_u32(&mut resp, 4, RING_VERSION);
    crate::unix::put_u32(&mut resp, 8, status as u32);
    crate::unix::put_u32(&mut resp, 12, slots);
    crate::unix::put_u32(&mut resp, 16, slot_size);
    crate::unix::put_u32(&mut resp, 20, HEADER_SIZE);
    let raw = stream.as_raw_fd();
    let std_stream = unsafe { std::os::unix::net::UnixStream::from_raw_fd(raw) };
    let _ = crate::unix::send_fds(&std_stream, &resp, &[]);
    std::mem::forget(std_stream);
}
#[cfg(target_os = "linux")]
struct SessionParams<'a> {
    stream: tokio::net::UnixStream,
    memfd: &'a std::os::fd::OwnedFd,
    data_ev: &'a std::os::fd::OwnedFd,
    space_ev: &'a std::os::fd::OwnedFd,
    total_len: usize,
    slots: u32,
    slot_size: u32,
    publisher: &'a rtflow_mount::LocalPublisher,
    description: &'a MediaDescription,
    mount_path: &'a str,
    handle: &'a rtflow_mount::MountHandle,
    dynamic: bool,
    session_cancel: tokio_util::sync::CancellationToken,
}

#[cfg(target_os = "linux")]
async fn run_session(params: SessionParams<'_>) -> Result<(), ShmError> {
    let SessionParams {
        stream,
        memfd,
        data_ev,
        space_ev,
        total_len,
        slots,
        slot_size,
        publisher,
        description,
        mount_path,
        handle,
        dynamic,
        session_cancel,
    } = params;
    use crate::unix::{get_u32, put_u32, send_fds};
    use std::os::fd::{AsRawFd, FromRawFd as _};
    use tokio::io::AsyncReadExt as _;
    let raw_fd = stream.as_raw_fd();
    let (mut read_half, _write_half) = tokio::io::split(stream);
    // Handshake request: 16-byte header + mount path bytes.
    let mut head = [0u8; 16];
    match tokio::time::timeout(Duration::from_secs(5), read_half.read_exact(&mut head)).await {
        Ok(Ok(_)) => {}
        _ => return Err(ShmError::Handshake(-102)),
    }
    if get_u32(&head, 0) != HANDSHAKE_MAGIC {
        return Err(ShmError::Handshake(-102));
    }
    if get_u32(&head, 4) != RING_VERSION {
        return Err(ShmError::Handshake(STATUS_BAD_VERSION));
    }
    let path_len = get_u32(&head, 8) as usize;
    if path_len == 0 || path_len > 1024 {
        return Err(ShmError::Handshake(-102));
    }
    let mut path_buf = vec![0u8; path_len];
    match tokio::time::timeout(Duration::from_secs(5), read_half.read_exact(&mut path_buf)).await {
        Ok(Ok(_)) => {}
        _ => return Err(ShmError::Handshake(-102)),
    }
    let claimed = String::from_utf8_lossy(&path_buf).into_owned();
    let mut status = if claimed == mount_path {
        STATUS_OK
    } else {
        STATUS_NO_MOUNT
    };
    let mut effective = description.clone();
    let mut described = false;
    if status == STATUS_OK && get_u32(&head, 12) & HANDSHAKE_FLAG_DESCRIBE != 0 {
        described = true;
        match read_describe_blob(&mut read_half).await {
            Some(tracks) if dynamic => {
                effective = description_from_tracks(mount_path, &tracks);
            }
            Some(tracks) if descriptions_match(description, &tracks) => {}
            _ => status = STATUS_MISMATCH,
        }
    }
    if status == STATUS_OK
        && dynamic
        && described
        && handle.update_description(effective.clone()).is_err()
    {
        status = STATUS_MISMATCH;
    }
    let mut resp = [0u8; 24];
    put_u32(&mut resp, 0, HANDSHAKE_MAGIC);
    put_u32(&mut resp, 4, RING_VERSION);
    put_u32(&mut resp, 8, status as u32);
    put_u32(&mut resp, 12, slots);
    put_u32(&mut resp, 16, slot_size);
    put_u32(&mut resp, 20, HEADER_SIZE);
    // sendmsg on the raw fd: the split halves share the same socket.
    let std_stream = unsafe { std::os::unix::net::UnixStream::from_raw_fd(raw_fd) };
    let send_result = if status == STATUS_OK {
        send_fds(
            &std_stream,
            &resp,
            &[memfd.as_raw_fd(), data_ev.as_raw_fd(), space_ev.as_raw_fd()],
        )
    } else {
        send_fds(&std_stream, &resp, &[])
    };
    std::mem::forget(std_stream);
    send_result?;
    if status != STATUS_OK {
        return Err(ShmError::Handshake(status));
    }
    // EOF watcher: producer never writes after the handshake, so any read
    // completion on the socket means the session is over.
    let eof_cancel = session_cancel.clone();
    let mut eof_read = read_half;
    tokio::spawn(async move {
        let mut byte = [0u8; 1];
        let _ = eof_read.read(&mut byte).await;
        eof_cancel.cancel();
    });
    let mut consumer = ShmConsumer::from_fds(
        memfd.try_clone()?,
        data_ev.try_clone()?,
        space_ev.try_clone()?,
        total_len,
    )?;
    loop {
        tokio::select! {
            _ = session_cancel.cancelled() => break,
            r = consumer.wait_readable() => { if r.is_err() { break; } }
        }
        loop {
            let Some(frame) = consumer.poll_frame() else {
                break;
            };
            match slot_to_unit(&frame, &effective) {
                Some(unit) => {
                    if let Err(e) = publisher.try_push(unit) {
                        consumer.note_invalid();
                        tracing::debug!(mount = %mount_path, error = %e, "shm frame rejected by mount");
                    }
                }
                None => consumer.note_invalid(),
            }
        }
        if session_cancel.is_cancelled() {
            break;
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
async fn read_describe_blob(
    read_half: &mut tokio::io::ReadHalf<tokio::net::UnixStream>,
) -> Option<Vec<crate::protocol::TrackDesc>> {
    use tokio::io::AsyncReadExt as _;
    let mut head = [0u8; 4];
    tokio::time::timeout(Duration::from_secs(5), read_half.read_exact(&mut head))
        .await
        .ok()?
        .ok()?;
    let count = u16::from_le_bytes([head[0], head[1]]) as usize;
    if count == 0 || count > crate::protocol::MAX_TRACKS {
        return None;
    }
    let mut blob = vec![0u8; 4 + count * crate::protocol::TRACK_DESC_SIZE];
    blob[..4].copy_from_slice(&head);
    tokio::time::timeout(Duration::from_secs(5), read_half.read_exact(&mut blob[4..]))
        .await
        .ok()?
        .ok()?;
    crate::protocol::decode_describe_blob(&blob)
}

#[cfg(target_os = "linux")]
fn description_from_tracks(
    mount_path: &str,
    tracks: &[crate::protocol::TrackDesc],
) -> MediaDescription {
    let built = tracks
        .iter()
        .enumerate()
        .map(|(i, t)| rtflow_media::TrackDescription {
            id: t.track_id,
            kind: crate::protocol::kind_of_codec(t.codec),
            codec: t.codec,
            clock_rate: t.clock_rate,
            channels: t.channels,
            payload_type: 96 + i as u8,
            fmtp: None,
            control: std::sync::Arc::from(format!("track{}", t.track_id)),
            width: t.width,
            height: t.height,
            frame_rate: t.frame_rate,
            direction: None,
            ptime: None,
            rtcp: None,
            bandwidth_as: None,
            rtx: None,
            crypto: None,
            extradata: bytes::Bytes::new(),
        })
        .collect();
    MediaDescription::new(mount_path, built)
}

#[cfg(target_os = "linux")]
fn descriptions_match(config: &MediaDescription, tracks: &[crate::protocol::TrackDesc]) -> bool {
    if config.tracks.len() != tracks.len() {
        return false;
    }
    config.tracks.iter().zip(tracks).all(|(c, t)| {
        c.id == t.track_id
            && c.codec == t.codec
            && c.clock_rate == t.clock_rate
            && (c.width.is_none() || t.width.is_none() || c.width == t.width)
            && (c.height.is_none() || t.height.is_none() || c.height == t.height)
            && (c.channels.is_none() || t.channels.is_none() || c.channels == t.channels)
    })
}
