use super::*;

/// Send buffer for the SRT socket. The receive side uses
/// `SrtConfig::recv_buffer_size`, which had no reader before: the kernel
/// default (~208 KiB) is under 100 ms at 20 Mbit/s and bursts were dropped.
const SEND_BUFFER_SIZE: usize = 4 * 1024 * 1024;

/// Bind a non-blocking UDP socket with explicit kernel buffer sizes.
fn bind_socket(addr: SocketAddr, recv: usize) -> std::io::Result<UdpSocket> {
    let domain = if addr.is_ipv4() {
        socket2::Domain::IPV4
    } else {
        socket2::Domain::IPV6
    };
    let raw = socket2::Socket::new(domain, socket2::Type::DGRAM, Some(socket2::Protocol::UDP))?;
    // Best effort: values above `net.core.rmem_max`/`wmem_max` are clamped by
    // the kernel; a clamp must not break startup.
    let _ = raw.set_recv_buffer_size(recv);
    let _ = raw.set_send_buffer_size(SEND_BUFFER_SIZE);
    raw.set_nonblocking(true)?;
    raw.bind(&addr.into())?;
    UdpSocket::from_std(raw.into())
}

/// Receive buffer requested when the caller uses the plain [`SrtServer::bind`].
const DEFAULT_RECEIVE_BUFFER_SIZE: usize = 4 * 1024 * 1024;

async fn bind_with_defaults(addr: impl tokio::net::ToSocketAddrs) -> Result<UdpSocket> {
    let addr = tokio::net::lookup_host(addr)
        .await
        .map_err(|e| Error::Srt(format!("resolve: {e}")))?
        .next()
        .ok_or_else(|| Error::Srt("bind: no address".into()))?;
    bind_socket(addr, DEFAULT_RECEIVE_BUFFER_SIZE)
        .map_err(|e| Error::Srt(format!("bind {addr}: {e}")))
}

impl SrtServer {
    /// Bind an SRT server to the given address.
    pub async fn bind(
        addr: impl tokio::net::ToSocketAddrs,
        mounts: Arc<MountRegistry>,
    ) -> Result<Self> {
        let socket = bind_with_defaults(&addr).await?;

        let local_addr = socket.local_addr().ok();
        info!("SRT server listening on {:?}", local_addr);

        Ok(Self {
            socket: Arc::new(socket),
            mounts,
            config: SrtConfig::default(),
            cancel: CancellationToken::new(),
            pending_cookies: std::sync::Mutex::new(HashMap::new()),
            stats: Arc::new(std::sync::RwLock::new(Vec::new())),
        })
    }

    /// Create an SRT server with full configuration.
    pub async fn with_config(config: SrtConfig, mounts: Arc<MountRegistry>) -> Result<Self> {
        let socket = bind_socket(config.bind_addr, config.recv_buffer_size)
            .map_err(|e| Error::Srt(format!("bind {}: {e}", config.bind_addr)))?;

        info!("SRT server listening on {}", config.bind_addr);

        Ok(Self {
            socket: Arc::new(socket),
            mounts,
            config,
            cancel: CancellationToken::new(),
            pending_cookies: std::sync::Mutex::new(HashMap::new()),
            stats: Arc::new(std::sync::RwLock::new(Vec::new())),
        })
    }

    /// Snapshot handle for live connection statistics.
    pub fn stats_handle(&self) -> Arc<std::sync::RwLock<Vec<SrtConnectionStats>>> {
        self.stats.clone()
    }

    /// Current connection statistics snapshot.
    pub fn stats(&self) -> Vec<SrtConnectionStats> {
        self.stats
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Get the local address the server is bound to.
    pub fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.socket.local_addr()
    }

    /// Get a cancellation token for graceful shutdown.
    pub fn cancellation_token(&self) -> CancellationToken {
        self.cancel.clone()
    }

    /// Run the server receive loop until cancelled.
    pub async fn run(self) -> Result<()> {
        let mut buf = bytes::BytesMut::with_capacity(2048);
        let mut connections: HashMap<SocketAddr, SrtConnection> = HashMap::new();
        let mut next_socket_id: u32 = 1;
        let mut ack_seq_counter: u32 = 1;
        let mut tick_interval = tokio::time::interval(Duration::from_millis(10));

        loop {
            // Keep room for one full datagram: after split_to() the buffer
            // is short by the previous packet length, so this re-grows only
            // that many zero bytes. The payload handed to SrtPacket is a
            // shared view (Bytes), so once a packet is still referenced the
            // buffer reallocates via CoW — but the datagram itself is never
            // memcpy'd a second time.
            buf.resize(2048, 0);
            tokio::select! {
                _ = self.cancel.cancelled() => {
                    info!("SRT server shutting down");
                    break;
                }
                _ = tick_interval.tick() => {
                    // Periodic maintenance: ACK, NAK, timeout
                    self.maintenance(&mut connections, &mut ack_seq_counter).await;
                }
                result = self.socket.recv_from(&mut buf) => {
                    let (n, peer) = match result {
                        Ok(r) => r,
                        Err(e) => {
                            warn!("SRT recv error: {e}");
                            continue;
                        }
                    };

                    // Take ownership of the received bytes without a copy;
                    // parse_packet_borrowed turns the payload into a shared
                    // view, so the datagram is memcpy'd exactly once (UDP
                    // kernel → user space).
                    let data = buf.split_to(n).freeze();
                    let Some(srt_packet) = parse_packet_borrowed(data) else {
                        debug!("SRT: failed to parse packet from {peer}");
                        continue;
                    };

                    match srt_packet {
                        SrtPacket::Control(ctrl) => {
                            self.handle_control(
                                &ctrl,
                                peer,
                                &mut connections,
                                &mut next_socket_id,
                            ).await;
                        }
                        SrtPacket::Data(data_pkt) => {
                            self.handle_data(
                                &data_pkt,
                                peer,
                                &mut connections,
                            ).await;
                        }
                    }
                }
            }
        }

        Ok(())
    }

    /// Shutdown the server.
    pub fn shutdown(&self) {
        self.cancel.cancel();
    }
}
