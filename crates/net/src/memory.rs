//! In-memory network: a hub that forwards Ethernet frames between ports and
//! UDP datagrams between bound sockets. Used by the simulator and tests.

use crate::{DatagramSocket, FrameLink, Mac};
use crossbeam_channel::{unbounded, Receiver, RecvTimeoutError, Sender};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::io;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::Arc;
use std::time::Duration;

type Datagram = (Vec<u8>, SocketAddrV4);

#[derive(Default)]
pub struct MemoryHub {
    ports: Mutex<Vec<(Mac, Sender<Vec<u8>>)>>,
    udp: Mutex<HashMap<SocketAddrV4, Sender<Datagram>>>,
}

impl MemoryHub {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn port(self: &Arc<Self>, mac: Mac) -> Arc<MemoryPort> {
        let (tx, rx) = unbounded();
        self.ports.lock().push((mac, tx));
        Arc::new(MemoryPort { hub: self.clone(), mac, rx })
    }

    pub fn udp_socket(self: &Arc<Self>, addr: SocketAddrV4) -> Arc<MemoryUdp> {
        let (tx, rx) = unbounded();
        self.udp.lock().insert(addr, tx.clone());
        Arc::new(MemoryUdp { hub: self.clone(), addr: Mutex::new(addr), tx, rx })
    }
}

pub struct MemoryPort {
    hub: Arc<MemoryHub>,
    mac: Mac,
    rx: Receiver<Vec<u8>>,
}

impl FrameLink for MemoryPort {
    fn mac(&self) -> Mac {
        self.mac
    }
    fn send(&self, frame: &[u8]) -> io::Result<()> {
        if frame.len() < 14 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "short frame"));
        }
        let dst = &frame[0..6];
        let multicast = dst[0] & 1 == 1;
        for (m, tx) in self.hub.ports.lock().iter() {
            if *m != self.mac && (multicast || dst == m) {
                let _ = tx.send(frame.to_vec());
            }
        }
        Ok(())
    }
    fn recv(&self, timeout: Duration) -> io::Result<Option<Vec<u8>>> {
        match self.rx.recv_timeout(timeout) {
            Ok(f) => Ok(Some(f)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(io::ErrorKind::BrokenPipe.into()),
        }
    }
}

pub struct MemoryUdp {
    hub: Arc<MemoryHub>,
    addr: Mutex<SocketAddrV4>,
    tx: Sender<Datagram>,
    rx: Receiver<Datagram>,
}

impl MemoryUdp {
    /// Move the socket to a new IP address (simulated device got a new IP via DCP).
    pub fn rebind(&self, ip: Ipv4Addr) {
        let mut a = self.addr.lock();
        let mut udp = self.hub.udp.lock();
        udp.remove(&a);
        *a = SocketAddrV4::new(ip, a.port());
        udp.insert(*a, self.tx.clone());
    }
}

impl DatagramSocket for MemoryUdp {
    fn local_addr(&self) -> SocketAddrV4 {
        *self.addr.lock()
    }
    fn send_to(&self, data: &[u8], dst: SocketAddrV4) -> io::Result<()> {
        let src = *self.addr.lock();
        if let Some(tx) = self.hub.udp.lock().get(&dst) {
            let _ = tx.send((data.to_vec(), src));
        }
        Ok(())
    }
    fn recv_from(&self, timeout: Duration) -> io::Result<Option<Datagram>> {
        match self.rx.recv_timeout(timeout) {
            Ok(d) => Ok(Some(d)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(io::ErrorKind::BrokenPipe.into()),
        }
    }
}
