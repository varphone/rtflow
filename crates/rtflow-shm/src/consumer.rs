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
    ///
    /// Must be called within a Tokio runtime (the data eventfd is
    /// registered with it). `data_ev` is switched to non-blocking mode,
    /// as required for readiness registration; server-supplied eventfds
    /// already are. The mapping's header magic/version/geometry are
    /// validated and cached by `Mapping::from_fd`.
    pub fn from_fds(
        memfd: std::os::fd::OwnedFd,
        data_ev: std::os::fd::OwnedFd,
        space_ev: std::os::fd::OwnedFd,
        total_len: usize,
    ) -> Result<Self, ShmError> {
        let map = crate::ring::Mapping::from_fd(memfd, total_len)?;
        set_nonblocking(&data_ev)?;
        // SAFETY: register_with_interest requires a non-blocking fd that
        // is not registered elsewhere. set_nonblocking establishes the
        // former; this consumer solely owns the duplicated data_ev (the
        // server registers its own separate duplicate), satisfying the
        // latter.
        let registered = match unsafe {
            tokio::io::unix::AsyncFd::register_with_interest(data_ev, tokio::io::Interest::READABLE)
        } {
            Ok(v) => v,
            Err(e) => {
                let (_, io_err) = e.into_parts();
                return Err(io_err.into());
            }
        };
        Ok(Self {
            reader: crate::ring::RingReader::new(map),
            data_ev: registered,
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

    /// Snapshot of the shared ring counters.
    pub fn stats(&self) -> crate::ring::RingStats {
        self.reader.stats()
    }
}

#[cfg(target_os = "linux")]
fn set_nonblocking(fd: &std::os::fd::OwnedFd) -> Result<(), ShmError> {
    use std::os::fd::AsRawFd;
    let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
    if flags < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    if flags & libc::O_NONBLOCK == 0
        && unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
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

    /// Ring counters snapshot (all zero off Linux).
    pub fn stats(&self) -> crate::ring::RingStats {
        crate::ring::RingStats::default()
    }
}

/// Convert a raw slot into an `AccessUnit` for `description`, or `None`
/// when the slot's track/codec does not match (counted by the caller).
/// Negative producer dts values have no `Duration` representation and
/// are dropped to `None` (pts is still carried through).
#[cfg(target_os = "linux")]
fn slot_to_unit(frame: SlotFrame, description: &MediaDescription) -> Option<AccessUnit> {
    let codec = crate::protocol::wire_to_codec(frame.codec_wire)?;
    let track = description.tracks.iter().find(|t| t.id == frame.track_id)?;
    if track.codec != codec {
        return None;
    }
    let rtp_ts = if frame.rtp_ts != 0 {
        frame.rtp_ts
    } else {
        ((frame.pts_ns as u128)
            .checked_mul(track.clock_rate as u128)
            .and_then(|v| v.checked_div(1_000_000_000))
            .unwrap_or(0)) as u32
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
        data: frame.payload,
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

#[cfg(target_os = "linux")]
impl ServePublisherParams {
    /// Create parameters with default ring sizing (32 slots x 512 KiB,
    /// static mode, fresh cancellation token).
    pub fn new(
        socket_path: std::path::PathBuf,
        mount_path: String,
        handle: rtflow_mount::MountHandle,
        description: MediaDescription,
    ) -> Self {
        Self {
            socket_path,
            mount_path,
            slots: 32,
            slot_size: 512 * 1024,
            handle,
            description,
            dynamic: false,
            cancel: tokio_util::sync::CancellationToken::new(),
        }
    }

    /// Set ring geometry (slot count and per-slot bytes including header).
    pub fn with_slots(mut self, slots: u32, slot_size: u32) -> Self {
        self.slots = slots;
        self.slot_size = slot_size;
        self
    }

    /// Set whether producer handshake descriptions are authoritative.
    pub fn with_dynamic(mut self, dynamic: bool) -> Self {
        self.dynamic = dynamic;
        self
    }

    /// Set the cancellation token. Required to retain cancellation
    /// control: the token created by `new` is not accessible afterwards.
    pub fn with_cancel(mut self, cancel: tokio_util::sync::CancellationToken) -> Self {
        self.cancel = cancel;
        self
    }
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
    if socket_path.as_os_str().len() > 107 {
        return Err(ShmError::InvalidArgument(
            "socket path exceeds 107 bytes (sun_path limit)",
        ));
    }
    if let Some(parent) = socket_path.parent() {
        let created = !parent.exists();
        std::fs::create_dir_all(parent)?;
        #[cfg(unix)]
        if created {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
    }
    if socket_path.exists() {
        // A live listener owns this path: refuse to unlink it from under
        // the running instance. A stale socket file (connect refused)
        // is removed so a restarted server can bind again.
        if std::os::unix::net::UnixStream::connect(&socket_path).is_ok() {
            return Err(ShmError::InvalidArgument(
                "shm socket already in use by a live listener",
            ));
        }
        let _ = std::fs::remove_file(&socket_path);
    }
    let listener = tokio::net::UnixListener::bind(&socket_path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600));
    }
    let (_ring_map, data_ev, space_ev) =
        crate::ring::Mapping::create_named(slots, slot_size, &mount_path)?;
    let total = crate::ring::total_len(slots, slot_size);
    let memfd_for_pass = _ring_map.fd.try_clone()?;
    let busy = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut sessions: Vec<tokio::task::JoinHandle<()>> = Vec::new();
    loop {
        sessions.retain(|task| !task.is_finished());
        let (stream, _) = tokio::select! {
            _ = cancel.cancelled() => break,
            accepted = listener.accept() => match accepted {
                Ok(v) => v,
                Err(e) => {
                    tracing::warn!(mount = %mount_path, error = %e, "shm accept failed; backing off");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            },
        };
        if busy.swap(true, std::sync::atomic::Ordering::AcqRel) {
            reply_status(stream, STATUS_BUSY, slots, slot_size);
            continue;
        }
        let session_cancel = cancel.child_token();
        let busy_flag = busy.clone();
        let clones = (|| -> Result<_, ShmError> {
            Ok((
                memfd_for_pass.try_clone()?,
                data_ev.try_clone()?,
                space_ev.try_clone()?,
            ))
        })();
        let (memfd2, data_ev2, space_ev2) = match clones {
            Ok(v) => v,
            Err(e) => {
                busy.store(false, std::sync::atomic::Ordering::Release);
                tracing::warn!(mount = %mount_path, error = %e, "shm session fd clone failed");
                continue;
            }
        };
        let handle2 = handle.clone();
        let desc2 = description.clone();
        let path2 = mount_path.clone();
        sessions.push(tokio::spawn(async move {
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
        }));
    }
    // Sessions hold child tokens and end on their own; abort+await so a
    // stuck handshake cannot outlive the serve loop during shutdown.
    for task in &sessions {
        task.abort();
    }
    for task in sessions {
        let _ = task.await;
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
fn build_response(status: i32, slots: u32, slot_size: u32) -> [u8; 24] {
    let mut resp = [0u8; 24];
    crate::unix::put_u32(&mut resp, 0, HANDSHAKE_MAGIC);
    crate::unix::put_u32(&mut resp, 4, RING_VERSION);
    crate::unix::put_u32(&mut resp, 8, status as u32);
    crate::unix::put_u32(&mut resp, 12, slots);
    crate::unix::put_u32(&mut resp, 16, slot_size);
    crate::unix::put_u32(&mut resp, 20, HEADER_SIZE);
    resp
}

#[cfg(target_os = "linux")]
fn send_handshake_reply(
    raw_fd: std::os::fd::RawFd,
    status: i32,
    slots: u32,
    slot_size: u32,
    fds: &[std::os::fd::RawFd],
) -> Result<(), ShmError> {
    use std::os::fd::FromRawFd as _;
    let resp = build_response(status, slots, slot_size);
    // sendmsg on the raw fd: split halves share the same socket.
    let std_stream = unsafe { std::os::unix::net::UnixStream::from_raw_fd(raw_fd) };
    let result = crate::unix::send_fds(&std_stream, &resp, fds);
    std::mem::forget(std_stream);
    result.map_err(ShmError::from)
}

#[cfg(target_os = "linux")]
fn reply_status(stream: tokio::net::UnixStream, status: i32, slots: u32, slot_size: u32) {
    use std::os::fd::AsRawFd;
    let _ = send_handshake_reply(stream.as_raw_fd(), status, slots, slot_size, &[]);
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
    use crate::unix::get_u32;
    use std::os::fd::AsRawFd;
    use tokio::io::AsyncReadExt as _;
    let raw_fd = stream.as_raw_fd();
    // Best-effort status reply for malformed requests, so a protocol-
    // speaking producer fails fast instead of waiting out its timeout.
    let reply_err = |status: i32| -> ShmError {
        let _ = send_handshake_reply(raw_fd, status, slots, slot_size, &[]);
        ShmError::Handshake(status)
    };
    let (mut read_half, _write_half) = tokio::io::split(stream);
    // Handshake request: 16-byte header + mount path bytes.
    let mut head = [0u8; 16];
    match tokio::time::timeout(Duration::from_secs(5), read_half.read_exact(&mut head)).await {
        Ok(Ok(_)) => {}
        _ => return Err(reply_err(STATUS_BAD_REQUEST)),
    }
    if get_u32(&head, 0) != HANDSHAKE_MAGIC {
        return Err(reply_err(STATUS_BAD_REQUEST));
    }
    if get_u32(&head, 4) != RING_VERSION {
        return Err(reply_err(STATUS_BAD_VERSION));
    }
    let path_len = get_u32(&head, 8) as usize;
    if path_len == 0 || path_len > 1024 {
        return Err(reply_err(STATUS_BAD_REQUEST));
    }
    let mut path_buf = vec![0u8; path_len];
    match tokio::time::timeout(Duration::from_secs(5), read_half.read_exact(&mut path_buf)).await {
        Ok(Ok(_)) => {}
        _ => return Err(reply_err(STATUS_BAD_REQUEST)),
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
    if status == STATUS_OK && dynamic && !described && description.tracks.is_empty() {
        tracing::warn!(mount = %mount_path, "shm session without handshake description on dynamic mount with no configured tracks; frames will be rejected");
    }
    if status == STATUS_OK
        && dynamic
        && described
        && handle.update_description(effective.clone()).is_err()
    {
        status = STATUS_MISMATCH;
    }
    if status == STATUS_OK {
        send_handshake_reply(
            raw_fd,
            status,
            slots,
            slot_size,
            &[memfd.as_raw_fd(), data_ev.as_raw_fd(), space_ev.as_raw_fd()],
        )?;
    } else {
        send_handshake_reply(raw_fd, status, slots, slot_size, &[])?;
    }
    if status != STATUS_OK {
        return Err(ShmError::Handshake(status));
    }
    // EOF watcher: producer never writes after the handshake, so any read
    // completion on the socket means the session is over.
    let eof_cancel = session_cancel.clone();
    let mut eof_read = read_half;
    tokio::spawn(async move {
        let mut byte = [0u8; 1];
        // Also end when the session itself ends, so the read half (and
        // socket) is released instead of leaking until the peer closes.
        tokio::select! {
            _ = eof_read.read(&mut byte) => {}
            _ = eof_cancel.cancelled() => {}
        }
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
            r = consumer.wait_readable() => {
                if let Err(e) = r {
                    tracing::warn!(mount = %mount_path, error = %e, "shm data wait failed; ending session");
                    break;
                }
            }
        }
        loop {
            let Some(frame) = consumer.poll_frame() else {
                break;
            };
            match slot_to_unit(frame, &effective) {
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
    let count = u16::from_le_bytes([
        head.first().copied().unwrap_or(0),
        head.get(1).copied().unwrap_or(0),
    ]) as usize;
    if count == 0 || count > crate::protocol::MAX_TRACKS {
        return None;
    }
    let mut blob =
        vec![0u8; 4usize.saturating_add(count.saturating_mul(crate::protocol::TRACK_DESC_SIZE))];
    if let Some(dst) = blob.get_mut(..4) {
        dst.copy_from_slice(&head);
    }
    let rest = blob.get_mut(4..)?;
    tokio::time::timeout(Duration::from_secs(5), read_half.read_exact(rest))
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
            simulcast_id: None,
            id: t.track_id,
            kind: crate::protocol::kind_of_codec(t.codec),
            codec: t.codec,
            clock_rate: t.clock_rate,
            channels: t.channels,
            payload_type: 96u8.wrapping_add(i as u8),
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
