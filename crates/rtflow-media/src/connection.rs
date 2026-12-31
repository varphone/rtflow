//! SDP connection-info value type (`c=` line).
//!
//! Multicast checks use `IpAddr::is_multicast`; joining a multicast group lives in
//! the `rtflow-multicast` crate.

use std::net::IpAddr;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SdpConnection {
    pub addr_type: String,
    pub address: IpAddr,
    pub ttl: Option<u8>,
    /// RTP port advertised by the SDP `m=` line (multicast).
    pub port: Option<u16>,
}

impl SdpConnection {
    pub fn is_multicast(&self) -> bool {
        self.address.is_multicast()
    }
}
