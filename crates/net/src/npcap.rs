//! Windows backend: Npcap's `wpcap.dll`, loaded dynamically so no SDK is needed
//! at build time. Npcap must be installed on the PC (https://npcap.com).

use crate::{AdapterInfo, FrameLink, Mac};
use libloading::Library;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_long, c_uint, c_void, CStr, CString};
use std::io;
use std::net::Ipv4Addr;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

#[repr(C)]
struct PcapIf {
    next: *mut PcapIf,
    name: *mut c_char,
    description: *mut c_char,
    addresses: *mut c_void,
    flags: c_uint,
}

#[repr(C)]
struct PcapPkthdr {
    tv_sec: c_long,
    tv_usec: c_long,
    caplen: c_uint,
    len: c_uint,
}

#[repr(C)]
struct BpfProgram {
    bf_len: c_uint,
    bf_insns: *mut c_void,
}

type Pcap = *mut c_void;

struct Api {
    _lib: Library,
    findalldevs: unsafe extern "C" fn(*mut *mut PcapIf, *mut c_char) -> c_int,
    freealldevs: unsafe extern "C" fn(*mut PcapIf),
    create: unsafe extern "C" fn(*const c_char, *mut c_char) -> Pcap,
    set_snaplen: unsafe extern "C" fn(Pcap, c_int) -> c_int,
    set_promisc: unsafe extern "C" fn(Pcap, c_int) -> c_int,
    set_timeout: unsafe extern "C" fn(Pcap, c_int) -> c_int,
    set_immediate_mode: unsafe extern "C" fn(Pcap, c_int) -> c_int,
    activate: unsafe extern "C" fn(Pcap) -> c_int,
    next_ex: unsafe extern "C" fn(Pcap, *mut *mut PcapPkthdr, *mut *const u8) -> c_int,
    sendpacket: unsafe extern "C" fn(Pcap, *const u8, c_int) -> c_int,
    close: unsafe extern "C" fn(Pcap),
    geterr: unsafe extern "C" fn(Pcap) -> *mut c_char,
    compile: unsafe extern "C" fn(Pcap, *mut BpfProgram, *const c_char, c_int, c_uint) -> c_int,
    setfilter: unsafe extern "C" fn(Pcap, *mut BpfProgram) -> c_int,
    freecode: unsafe extern "C" fn(*mut BpfProgram),
}

unsafe impl Send for Api {}
unsafe impl Sync for Api {}

static API: OnceLock<Result<Api, String>> = OnceLock::new();

fn api() -> io::Result<&'static Api> {
    API.get_or_init(|| unsafe { load() })
        .as_ref()
        .map_err(|e| io::Error::new(io::ErrorKind::NotFound, e.clone()))
}

unsafe fn load() -> Result<Api, String> {
    use libloading::os::windows::{Library as WinLib, LOAD_WITH_ALTERED_SEARCH_PATH};
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    let candidates = [format!("{root}\\System32\\Npcap\\wpcap.dll"), "wpcap.dll".to_string()];
    let mut lib = None;
    for c in &candidates {
        if let Ok(l) = WinLib::load_with_flags(c, LOAD_WITH_ALTERED_SEARCH_PATH) {
            lib = Some(Library::from(l));
            break;
        }
    }
    let lib = lib.ok_or_else(|| "Npcap (wpcap.dll) not found. Install Npcap from https://npcap.com".to_string())?;
    macro_rules! sym {
        ($name:literal) => {
            *lib.get(concat!($name, "\0").as_bytes()).map_err(|e| format!("{}: {e}", $name))?
        };
    }
    Ok(Api {
        findalldevs: sym!("pcap_findalldevs"),
        freealldevs: sym!("pcap_freealldevs"),
        create: sym!("pcap_create"),
        set_snaplen: sym!("pcap_set_snaplen"),
        set_promisc: sym!("pcap_set_promisc"),
        set_timeout: sym!("pcap_set_timeout"),
        set_immediate_mode: sym!("pcap_set_immediate_mode"),
        activate: sym!("pcap_activate"),
        next_ex: sym!("pcap_next_ex"),
        sendpacket: sym!("pcap_sendpacket"),
        close: sym!("pcap_close"),
        geterr: sym!("pcap_geterr"),
        compile: sym!("pcap_compile"),
        setfilter: sym!("pcap_setfilter"),
        freecode: sym!("pcap_freecode"),
        _lib: lib,
    })
}

struct OsAdapter {
    mac: Mac,
    ipv4: Option<Ipv4Addr>,
    prefix: u8,
    friendly: String,
}

/// Map adapter GUID -> MAC / IPv4 using GetAdaptersAddresses.
fn os_adapters() -> HashMap<String, OsAdapter> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_INCLUDE_PREFIX, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::Networking::WinSock::AF_INET;
    let mut map = HashMap::new();
    let mut size: u32 = 32 * 1024;
    let mut buf: Vec<u64>;
    unsafe {
        loop {
            buf = vec![0u64; size as usize / 8 + 1];
            let ret = GetAdaptersAddresses(
                AF_INET as _,
                GAA_FLAG_INCLUDE_PREFIX,
                std::ptr::null(),
                buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH,
                &mut size,
            );
            if ret == 111 {
                continue; // ERROR_BUFFER_OVERFLOW
            }
            if ret != 0 {
                return map;
            }
            break;
        }
        let mut p = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
        while !p.is_null() {
            let a = &*p;
            let guid = CStr::from_ptr(a.AdapterName as *const c_char).to_string_lossy().to_uppercase();
            let mut mac = [0u8; 6];
            if a.PhysicalAddressLength >= 6 {
                mac.copy_from_slice(&a.PhysicalAddress[..6]);
            }
            let mut ipv4 = None;
            let mut prefix = 0;
            let mut u = a.FirstUnicastAddress;
            while !u.is_null() {
                let ua = &*u;
                let sa = ua.Address.lpSockaddr as *const u8;
                if !sa.is_null() && std::ptr::read_unaligned(sa as *const u16) == AF_INET as u16 {
                    let b = std::slice::from_raw_parts(sa.add(4), 4);
                    ipv4 = Some(Ipv4Addr::new(b[0], b[1], b[2], b[3]));
                    prefix = ua.OnLinkPrefixLength;
                    break;
                }
                u = ua.Next;
            }
            let friendly = wide(a.FriendlyName);
            map.insert(guid, OsAdapter { mac, ipv4, prefix, friendly });
            p = a.Next;
        }
    }
    map
}

unsafe fn wide(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut n = 0;
    while *p.add(n) != 0 {
        n += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
}

pub fn list_adapters() -> io::Result<Vec<AdapterInfo>> {
    let api = api()?;
    let os = os_adapters();
    let mut out = Vec::new();
    unsafe {
        let mut devs: *mut PcapIf = std::ptr::null_mut();
        let mut err = [0 as c_char; 512];
        if (api.findalldevs)(&mut devs, err.as_mut_ptr()) != 0 {
            let msg = CStr::from_ptr(err.as_ptr()).to_string_lossy().into_owned();
            return Err(io::Error::other(msg));
        }
        let mut d = devs;
        while !d.is_null() {
            let dev = &*d;
            let name = CStr::from_ptr(dev.name).to_string_lossy().into_owned();
            let desc = if dev.description.is_null() {
                String::new()
            } else {
                CStr::from_ptr(dev.description).to_string_lossy().into_owned()
            };
            if !name.contains("Loopback") {
                let guid = name.rsplit('_').next().unwrap_or("").to_uppercase();
                let info = os.get(&guid);
                out.push(AdapterInfo {
                    description: match info {
                        Some(i) if !i.friendly.is_empty() => format!("{} ({})", i.friendly, desc),
                        _ => desc,
                    },
                    name,
                    mac: info.map(|i| i.mac).unwrap_or_default(),
                    ipv4: info.and_then(|i| i.ipv4),
                    prefix_len: info.map(|i| i.prefix).unwrap_or(0),
                });
            }
            d = dev.next;
        }
        (api.freealldevs)(devs);
    }
    Ok(out)
}

struct Handle(Pcap);
unsafe impl Send for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        if let Ok(api) = api() {
            unsafe { (api.close)(self.0) }
        }
    }
}

pub struct NpcapLink {
    rx: Mutex<Handle>,
    tx: Mutex<Handle>,
    mac: Mac,
}

impl NpcapLink {
    pub fn open(adapter: &AdapterInfo) -> io::Result<Self> {
        let rx = open_handle(&adapter.name, Some(&adapter.mac))?;
        let tx = open_handle(&adapter.name, None)?;
        Ok(NpcapLink { rx: Mutex::new(rx), tx: Mutex::new(tx), mac: adapter.mac })
    }
}

fn last_err(api: &Api, p: Pcap) -> io::Error {
    let msg = unsafe { CStr::from_ptr((api.geterr)(p)).to_string_lossy().into_owned() };
    io::Error::other(msg)
}

fn open_handle(name: &str, filter_own: Option<&Mac>) -> io::Result<Handle> {
    let api = api()?;
    let cname = CString::new(name).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    unsafe {
        let mut err = [0 as c_char; 512];
        let p = (api.create)(cname.as_ptr(), err.as_mut_ptr());
        if p.is_null() {
            return Err(io::Error::other(CStr::from_ptr(err.as_ptr()).to_string_lossy().into_owned()));
        }
        let h = Handle(p);
        (api.set_snaplen)(p, 2048);
        (api.set_promisc)(p, 1);
        (api.set_timeout)(p, 1);
        (api.set_immediate_mode)(p, 1);
        if (api.activate)(p) < 0 {
            return Err(last_err(api, p));
        }
        if let Some(mac) = filter_own {
            let f = format!(
                "(ether proto 0x8892 or vlan) and not ether src {}",
                crate::format_mac(mac).to_lowercase()
            );
            let cf = CString::new(f).unwrap();
            let mut prog = BpfProgram { bf_len: 0, bf_insns: std::ptr::null_mut() };
            if (api.compile)(p, &mut prog, cf.as_ptr(), 1, 0xFFFF_FFFF) == 0 {
                (api.setfilter)(p, &mut prog);
                (api.freecode)(&mut prog);
            }
        }
        Ok(h)
    }
}

impl FrameLink for NpcapLink {
    fn mac(&self) -> Mac {
        self.mac
    }

    fn send(&self, frame: &[u8]) -> io::Result<()> {
        let api = api()?;
        let h = self.tx.lock();
        unsafe {
            if (api.sendpacket)(h.0, frame.as_ptr(), frame.len() as c_int) != 0 {
                return Err(last_err(api, h.0));
            }
        }
        Ok(())
    }

    fn recv(&self, timeout: Duration) -> io::Result<Option<Vec<u8>>> {
        let api = api()?;
        let h = self.rx.lock();
        let deadline = Instant::now() + timeout;
        loop {
            unsafe {
                let mut hdr: *mut PcapPkthdr = std::ptr::null_mut();
                let mut data: *const u8 = std::ptr::null();
                match (api.next_ex)(h.0, &mut hdr, &mut data) {
                    1 => {
                        let len = (*hdr).caplen as usize;
                        return Ok(Some(std::slice::from_raw_parts(data, len).to_vec()));
                    }
                    0 => {}
                    _ => return Err(last_err(api, h.0)),
                }
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
        }
    }
}
