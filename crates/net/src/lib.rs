//! Network transports used by the controller.
//!
//! * [`FrameLink`]: send / receive raw Ethernet frames.
//! * [`DatagramSocket`]: UDP datagrams (used for the RPC connection setup).
//!
//! Backends: Npcap (Windows, loaded at run time), AF_PACKET (Linux / Raspberry Pi)
//! and an in-memory hub ([`memory`]) for the built-in simulator and tests.

use std::io;
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::sync::Arc;
use std::time::Duration;

pub mod memory;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod npcap;

pub type Mac = [u8; 6];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterInfo {
    /// Backend device name (Npcap: `\Device\NPF_{GUID}`, Linux: `eth0`).
    pub name: String,
    pub description: String,
    pub mac: Mac,
    pub ipv4: Option<Ipv4Addr>,
    pub prefix_len: u8,
}

impl AdapterInfo {
    pub fn label(&self) -> String {
        let ip = self.ipv4.map(|i| format!("{i}/{}", self.prefix_len)).unwrap_or_else(|| "no IPv4".into());
        format!("{} [{}] {}", self.description, format_mac(&self.mac), ip)
    }
}

pub trait FrameLink: Send + Sync {
    fn mac(&self) -> Mac;
    fn send(&self, frame: &[u8]) -> io::Result<()>;
    /// Wait up to `timeout` for a frame. `Ok(None)` on timeout.
    fn recv(&self, timeout: Duration) -> io::Result<Option<Vec<u8>>>;
}

pub trait DatagramSocket: Send + Sync {
    fn local_addr(&self) -> SocketAddrV4;
    fn send_to(&self, data: &[u8], dst: SocketAddrV4) -> io::Result<()>;
    fn recv_from(&self, timeout: Duration) -> io::Result<Option<(Vec<u8>, SocketAddrV4)>>;
}

#[allow(dead_code)]
fn unsupported() -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, "raw Ethernet is not supported on this platform")
}

/// List network adapters usable for raw Ethernet.
pub fn list_adapters() -> io::Result<Vec<AdapterInfo>> {
    #[cfg(windows)]
    {
        npcap::list_adapters()
    }
    #[cfg(target_os = "linux")]
    {
        linux::list_adapters()
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        Err(unsupported())
    }
}

/// Open a raw Ethernet link on an adapter.
pub fn open_link(adapter: &AdapterInfo) -> io::Result<Arc<dyn FrameLink>> {
    #[cfg(windows)]
    {
        Ok(Arc::new(npcap::NpcapLink::open(adapter)?))
    }
    #[cfg(target_os = "linux")]
    {
        Ok(Arc::new(linux::PacketLink::open(adapter)?))
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = adapter;
        Err(unsupported())
    }
}

/// Raise the OS timer resolution to ~1 ms (Windows). No-op elsewhere.
pub fn set_fine_timer_resolution() {
    #[cfg(windows)]
    unsafe {
        windows_sys::Win32::Media::timeBeginPeriod(1);
    }
}

/// UDP socket from the operating system.
pub struct OsUdpSocket {
    sock: UdpSocket,
    addr: SocketAddrV4,
}

impl OsUdpSocket {
    pub fn bind(ip: Ipv4Addr, port: u16) -> io::Result<Self> {
        let sock = UdpSocket::bind(SocketAddrV4::new(ip, port))?;
        let addr = match sock.local_addr()? {
            std::net::SocketAddr::V4(a) => a,
            _ => SocketAddrV4::new(ip, port),
        };
        Ok(OsUdpSocket { sock, addr })
    }
}

impl DatagramSocket for OsUdpSocket {
    fn local_addr(&self) -> SocketAddrV4 {
        self.addr
    }
    fn send_to(&self, data: &[u8], dst: SocketAddrV4) -> io::Result<()> {
        self.sock.send_to(data, dst).map(|_| ())
    }
    fn recv_from(&self, timeout: Duration) -> io::Result<Option<(Vec<u8>, SocketAddrV4)>> {
        self.sock.set_read_timeout(Some(timeout.max(Duration::from_millis(1))))?;
        let mut buf = vec![0u8; 2048];
        match self.sock.recv_from(&mut buf) {
            Ok((n, std::net::SocketAddr::V4(src))) => {
                buf.truncate(n);
                Ok(Some((buf, src)))
            }
            Ok(_) => Ok(None),
            Err(e) => match e.kind() {
                // ConnectionReset: Windows reports ICMP "port unreachable" from earlier sends here.
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::ConnectionReset => Ok(None),
                _ => Err(e),
            },
        }
    }
}

pub fn format_mac(m: &Mac) -> String {
    format!("{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}", m[0], m[1], m[2], m[3], m[4], m[5])
}

pub fn parse_mac(s: &str) -> Option<Mac> {
    let parts: Vec<&str> = s.trim().split([':', '-']).collect();
    if parts.len() != 6 {
        return None;
    }
    let mut m = [0u8; 6];
    for (i, p) in parts.iter().enumerate() {
        m[i] = u8::from_str_radix(p, 16).ok()?;
    }
    Some(m)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mac_roundtrip() {
        let m = [0x00, 0x1B, 0x1C, 0xAA, 0x0F, 0xFF];
        assert_eq!(parse_mac(&format_mac(&m)), Some(m));
    }
}
