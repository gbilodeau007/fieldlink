//! Linux backend (PC Linux and Raspberry Pi): AF_PACKET raw sockets.
//! Needs root or the CAP_NET_RAW capability.

use crate::{AdapterInfo, FrameLink, Mac};
use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::io;
use std::net::Ipv4Addr;
use std::time::Duration;

const ETH_P_ALL: u16 = 0x0003;
const PACKET_OUTGOING: u8 = 4;

pub fn list_adapters() -> io::Result<Vec<AdapterInfo>> {
    let mut map: BTreeMap<String, AdapterInfo> = BTreeMap::new();
    unsafe {
        let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut ifap) != 0 {
            return Err(io::Error::last_os_error());
        }
        let mut p = ifap;
        while !p.is_null() {
            let ifa = &*p;
            p = ifa.ifa_next;
            if ifa.ifa_addr.is_null() {
                continue;
            }
            let name = CStr::from_ptr(ifa.ifa_name).to_string_lossy().into_owned();
            if name == "lo" {
                continue;
            }
            let e = map.entry(name.clone()).or_insert_with(|| AdapterInfo {
                name: name.clone(),
                description: name.clone(),
                mac: [0; 6],
                ipv4: None,
                prefix_len: 0,
            });
            match (*ifa.ifa_addr).sa_family as i32 {
                libc::AF_PACKET => {
                    let ll = &*(ifa.ifa_addr as *const libc::sockaddr_ll);
                    e.mac.copy_from_slice(&ll.sll_addr[..6]);
                }
                libc::AF_INET => {
                    let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                    e.ipv4 = Some(Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr)));
                    if !ifa.ifa_netmask.is_null() {
                        let m = &*(ifa.ifa_netmask as *const libc::sockaddr_in);
                        e.prefix_len = u32::from_be(m.sin_addr.s_addr).count_ones() as u8;
                    }
                }
                _ => {}
            }
        }
        libc::freeifaddrs(ifap);
    }
    Ok(map.into_values().collect())
}

pub struct PacketLink {
    fd: i32,
    ifindex: i32,
    mac: Mac,
}

impl PacketLink {
    pub fn open(adapter: &AdapterInfo) -> io::Result<Self> {
        let cname = CString::new(adapter.name.clone()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        unsafe {
            let ifindex = libc::if_nametoindex(cname.as_ptr()) as i32;
            if ifindex == 0 {
                return Err(io::Error::last_os_error());
            }
            let fd = libc::socket(libc::AF_PACKET, libc::SOCK_RAW, ETH_P_ALL.to_be() as i32);
            if fd < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::PermissionDenied {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        permission_hint(),
                    ));
                }
                return Err(e);
            }
            let mut sll: libc::sockaddr_ll = std::mem::zeroed();
            sll.sll_family = libc::AF_PACKET as u16;
            sll.sll_protocol = ETH_P_ALL.to_be();
            sll.sll_ifindex = ifindex;
            if libc::bind(
                fd,
                &sll as *const _ as *const libc::sockaddr,
                std::mem::size_of::<libc::sockaddr_ll>() as u32,
            ) != 0
            {
                let e = io::Error::last_os_error();
                libc::close(fd);
                return Err(e);
            }
            Ok(PacketLink { fd, ifindex, mac: adapter.mac })
        }
    }
}

impl Drop for PacketLink {
    fn drop(&mut self) {
        unsafe {
            libc::close(self.fd);
        }
    }
}

impl FrameLink for PacketLink {
    fn mac(&self) -> Mac {
        self.mac
    }

    fn send(&self, frame: &[u8]) -> io::Result<()> {
        unsafe {
            let mut sll: libc::sockaddr_ll = std::mem::zeroed();
            sll.sll_family = libc::AF_PACKET as u16;
            sll.sll_ifindex = self.ifindex;
            sll.sll_halen = 6;
            sll.sll_addr[..6].copy_from_slice(&frame[..6]);
            let r = libc::sendto(
                self.fd,
                frame.as_ptr() as *const libc::c_void,
                frame.len(),
                0,
                &sll as *const _ as *const libc::sockaddr,
                std::mem::size_of::<libc::sockaddr_ll>() as u32,
            );
            if r < 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }

    fn recv(&self, timeout: Duration) -> io::Result<Option<Vec<u8>>> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            let mut pfd = libc::pollfd { fd: self.fd, events: libc::POLLIN, revents: 0 };
            let r = unsafe { libc::poll(&mut pfd, 1, left.as_millis().max(1) as i32) };
            if r < 0 {
                return Err(io::Error::last_os_error());
            }
            if r == 0 {
                return Ok(None);
            }
            let mut buf = vec![0u8; 2048];
            let mut sll: libc::sockaddr_ll = unsafe { std::mem::zeroed() };
            let mut sl = std::mem::size_of::<libc::sockaddr_ll>() as u32;
            let n = unsafe {
                libc::recvfrom(
                    self.fd,
                    buf.as_mut_ptr() as *mut libc::c_void,
                    buf.len(),
                    0,
                    &mut sll as *mut _ as *mut libc::sockaddr,
                    &mut sl,
                )
            };
            if n < 0 {
                return Err(io::Error::last_os_error());
            }
            buf.truncate(n as usize);
            if sll.sll_pkttype == PACKET_OUTGOING || buf.len() < 14 {
                continue;
            }
            let et = u16::from_be_bytes([buf[12], buf[13]]);
            if et == 0x8892 || et == 0x8100 {
                return Ok(Some(buf));
            }
            if std::time::Instant::now() >= deadline {
                return Ok(None);
            }
        }
    }
}

/// What to do when raw sockets are refused.
fn permission_hint() -> String {
    let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_else(|_| "fieldlink".into());
    format!(
        "raw Ethernet needs the CAP_NET_RAW capability. Grant it once with:\n  sudo setcap cap_net_raw+ep {exe}\n(the .deb package does this when it installs), or run as root."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Send a frame on the loopback interface and receive it back. Needs CAP_NET_RAW,
    /// so it is ignored by default; CI runs it as root.
    #[test]
    #[ignore = "needs CAP_NET_RAW (run as root)"]
    fn loopback_frame_roundtrip() {
        let lo = AdapterInfo { name: "lo".into(), description: "lo".into(), mac: [0; 6], ipv4: None, prefix_len: 0 };
        let link = PacketLink::open(&lo).expect("open AF_PACKET on lo");
        let mut frame = vec![0u8; 60];
        frame[..6].copy_from_slice(&[0, 0, 0, 0, 0, 0]);
        frame[6..12].copy_from_slice(&[2, 0, 0, 0, 0, 1]);
        frame[12..14].copy_from_slice(&0x8892u16.to_be_bytes());
        frame[14..18].copy_from_slice(&[0xFE, 0xFE, 0xA5, 0x5A]);
        link.send(&frame).unwrap();
        let t = std::time::Instant::now();
        let mut got = None;
        while t.elapsed() < Duration::from_secs(3) {
            if let Some(f) = link.recv(Duration::from_millis(200)).unwrap() {
                if f.get(14..18) == Some(&[0xFE, 0xFE, 0xA5, 0x5A]) {
                    got = Some(f);
                    break;
                }
            }
        }
        assert_eq!(got.as_deref().map(|f| &f[..18]), Some(&frame[..18]));
    }

    #[test]
    fn lists_adapters_without_privileges() {
        // getifaddrs needs no privileges; loopback is filtered out.
        let list = list_adapters().unwrap();
        assert!(list.iter().all(|a| a.name != "lo"));
    }
}
