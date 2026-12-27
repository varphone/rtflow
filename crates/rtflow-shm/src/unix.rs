//! Unix-socket handshake and fd passing (SCM_RIGHTS) for ring setup.
//! Linux-only module (compiled only on `target_os = linux`).

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;

/// Send one message plus ancillary fds over a Unix stream socket.
pub(crate) fn send_fds(stream: &UnixStream, payload: &[u8], fds: &[RawFd]) -> io::Result<()> {
    let mut sent = 0usize;
    while sent < payload.len() {
        let Some(rest) = payload.get(sent..) else {
            break;
        };
        if rest.is_empty() {
            break;
        }
        let mut iov = libc::iovec {
            iov_base: rest.as_ptr() as *mut libc::c_void,
            iov_len: rest.len(),
        };
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        let mut control =
            vec![0u8; unsafe { libc::CMSG_SPACE(std::mem::size_of_val(fds) as u32) } as usize];
        if !fds.is_empty() && sent == 0 {
            msg.msg_control = control.as_mut_ptr() as *mut libc::c_void;
            msg.msg_controllen = control.len();
            let cmsg = unsafe { libc::CMSG_FIRSTHDR(&msg) };
            unsafe {
                (*cmsg).cmsg_level = libc::SOL_SOCKET;
                (*cmsg).cmsg_type = libc::SCM_RIGHTS;
                (*cmsg).cmsg_len = libc::CMSG_LEN(std::mem::size_of_val(fds) as u32) as usize;
                let data = libc::CMSG_DATA(cmsg) as *mut RawFd;
                std::ptr::copy_nonoverlapping(fds.as_ptr(), data, fds.len());
            }
        }
        let n = unsafe { libc::sendmsg(stream.as_raw_fd(), &msg, 0) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(err);
        }
        sent = sent.saturating_add(n as usize);
    }
    Ok(())
}

/// Receive one message plus any ancillary fds (single recvmsg call).
///
/// Returns (bytes read, received fds). On stream sockets the ancillary
/// data forms a barrier, so one call returns the sender's whole message
/// segment when the buffer is large enough — callers size the buffer for
/// exactly one handshake frame.
pub(crate) fn recv_fds(stream: &UnixStream, buf: &mut [u8]) -> io::Result<(usize, Vec<OwnedFd>)> {
    let mut iov = libc::iovec {
        iov_base: buf.as_mut_ptr() as *mut libc::c_void,
        iov_len: buf.len(),
    };
    let mut control = vec![
        0u8;
        unsafe { libc::CMSG_SPACE((8usize.saturating_mul(std::mem::size_of::<RawFd>())) as u32) }
            as usize
    ];
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr() as *mut libc::c_void;
    msg.msg_controllen = control.len();
    let n = loop {
        let n = unsafe { libc::recvmsg(stream.as_raw_fd(), &mut msg, 0) };
        if n >= 0 {
            break n;
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::EINTR) {
            return Err(err);
        }
    };
    let truncated = msg.msg_flags & libc::MSG_CTRUNC != 0;
    let mut fds = Vec::new();
    let mut cmsg = unsafe { libc::CMSG_FIRSTHDR(&msg) };
    while !cmsg.is_null() {
        let hdr = unsafe { &*cmsg };
        if hdr.cmsg_level == libc::SOL_SOCKET && hdr.cmsg_type == libc::SCM_RIGHTS {
            let data_len =
                (hdr.cmsg_len as usize).saturating_sub(unsafe { libc::CMSG_LEN(0) } as usize);
            let count = data_len
                .checked_div(std::mem::size_of::<RawFd>())
                .unwrap_or(0);
            let data = unsafe { libc::CMSG_DATA(hdr) as *const RawFd };
            for i in 0..count {
                let fd = unsafe { *data.add(i) };
                fds.push(unsafe { OwnedFd::from_raw_fd(fd) });
            }
            break;
        }
        cmsg = unsafe { libc::CMSG_NXTHDR(&msg, hdr) };
    }
    if truncated {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "ancillary fd data truncated",
        ));
    }
    Ok((n as usize, fds))
}

/// Write a little-endian u32 into a handshake buffer (no-op if the
/// target range is outside the buffer; callers pass exact offsets).
pub(crate) fn put_u32(buf: &mut [u8], off: usize, v: u32) {
    if let Some(dst) = buf.get_mut(off..).and_then(|rest| rest.get_mut(..4)) {
        dst.copy_from_slice(&v.to_le_bytes());
    }
}

/// Read a little-endian u32 from a handshake buffer (0 if out of range).
pub(crate) fn get_u32(buf: &[u8], off: usize) -> u32 {
    buf.get(off..)
        .and_then(|rest| rest.get(..4))
        .and_then(|bytes| bytes.try_into().ok())
        .map(u32::from_le_bytes)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    #[test]
    fn u32_accessors_out_of_range_do_not_panic() {
        assert_eq!(get_u32(&[1, 2], 100), 0);
        assert_eq!(get_u32(&[1, 2, 3, 4], usize::MAX), 0);
        let mut buf = [0u8; 4];
        put_u32(&mut buf, 100, 0xFFFF_FFFF);
        put_u32(&mut buf, usize::MAX, 0xFFFF_FFFF);
        assert_eq!(buf, [0, 0, 0, 0]);
        put_u32(&mut buf, 0, 0x1122_3344);
        assert_eq!(get_u32(&buf, 0), 0x1122_3344);
    }

    #[test]
    fn fds_roundtrip() {
        let dir = std::env::temp_dir().join(format!("rtflow-shm-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let client = UnixStream::connect(&path).unwrap();
        let (server, _) = listener.accept().unwrap();
        let ev = crate::ring::make_eventfd().unwrap();
        send_fds(&client, b"hello", &[ev.as_raw_fd()]).unwrap();
        let mut buf = [0u8; 64];
        let (n, fds) = recv_fds(&server, &mut buf).unwrap();
        assert_eq!(&buf[..n], b"hello");
        assert_eq!(fds.len(), 1);
        assert!(fds[0].as_raw_fd() >= 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
