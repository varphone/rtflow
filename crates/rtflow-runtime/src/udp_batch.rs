//! Linux `sendmmsg` batching with a portable fallback.
use bytes::Bytes;
use std::io;
use std::net::SocketAddr;

/// Send up to `packets.len()` UDP datagrams to one target.
///
/// Returns the number of datagrams accepted by the kernel. A partial send is
/// possible; callers must send the remainder. On non-Linux targets this is a
/// simple sequential fallback.
#[doc(hidden)]
pub async fn send_batch(
    socket: &tokio::net::UdpSocket,
    packets: &[Bytes],
    target: SocketAddr,
) -> io::Result<usize> {
    if packets.is_empty() {
        return Ok(0);
    }
    #[cfg(target_os = "linux")]
    {
        // A burst (an IDR frame is dozens of datagrams) may exceed the
        // socket buffer: drive `sendmmsg` through the socket's readiness and
        // keep re-batching the remainder instead of degrading to one awaited
        // syscall per packet, which is what the callers used to do.
        let mut sent = 0usize;
        while sent < packets.len() {
            let Some(rest) = packets.get(sent..) else {
                break;
            };
            match sendmmsg_once(socket, rest, target) {
                Ok(count) => {
                    if count == 0 {
                        break;
                    }
                    sent = sent.saturating_add(count);
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    // `try_io` would surface WouldBlock instead of waiting, so
                    // park on readiness explicitly and retry the remainder.
                    socket.writable().await?;
                }
                Err(error) => return Err(error),
            }
        }
        Ok(sent)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let mut sent = 0;
        for packet in packets {
            socket.send_to(packet, target).await?;
            sent += 1;
        }
        Ok(sent)
    }
}

/// One `sendmmsg` call; `WouldBlock` is surfaced to `try_io` for readiness.
#[cfg(target_os = "linux")]
fn sendmmsg_once(
    socket: &tokio::net::UdpSocket,
    packets: &[Bytes],
    target: SocketAddr,
) -> io::Result<usize> {
    use nix::sys::socket::{MsgFlags, MultiHeaders, SockaddrStorage, sendmmsg};
    use std::io::IoSlice;
    use std::os::fd::AsRawFd;

    let mut headers = MultiHeaders::<SockaddrStorage>::preallocate(packets.len(), None);
    let slices = packets
        .iter()
        .map(|packet| [IoSlice::new(packet)])
        .collect::<Vec<_>>();
    let addresses = vec![Some(SockaddrStorage::from(target)); packets.len()];
    sendmmsg(
        socket.as_raw_fd(),
        &mut headers,
        slices.iter(),
        addresses,
        [],
        MsgFlags::empty(),
    )
    .map_err(|error| io::Error::from_raw_os_error(error as i32))
    .map(|results| results.count())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn batches_multiple_datagrams() {
        let receiver = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let sender = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let target = receiver.local_addr().unwrap();
        let packets = [Bytes::from_static(b"one"), Bytes::from_static(b"two")];
        let sent = send_batch(&sender, &packets, target).await.unwrap();
        assert_eq!(sent, 2);
        let mut received = Vec::new();
        for _ in 0..2 {
            let mut buffer = [0u8; 16];
            let (size, _) = tokio::time::timeout(
                std::time::Duration::from_secs(1),
                receiver.recv_from(&mut buffer),
            )
            .await
            .unwrap()
            .unwrap();
            received.push(buffer[..size].to_vec());
        }
        received.sort();
        assert_eq!(received, vec![b"one".to_vec(), b"two".to_vec()]);
    }
}
