//! DCP: discovery and basic configuration (identify, set name / IP, signal).

use crate::frames::{self, frame_id, RtFrame, DCP_MULTICAST};
use fieldlink_net::Mac;
use serde::{Deserialize, Serialize};
use std::net::Ipv4Addr;

pub const SVC_GET: u8 = 3;
pub const SVC_SET: u8 = 4;
pub const SVC_IDENTIFY: u8 = 5;
pub const SVC_HELLO: u8 = 6;
pub const TYPE_REQUEST: u8 = 0;
pub const TYPE_RESPONSE_OK: u8 = 1;

pub mod opt {
    pub const IP: u8 = 0x01;
    pub const DEVICE: u8 = 0x02;
    pub const CONTROL: u8 = 0x05;
    pub const ALL: u8 = 0xFF;
}
pub mod sub {
    pub const IP_MAC: u8 = 0x01;
    pub const IP_PARAM: u8 = 0x02;
    pub const DEV_VENDOR: u8 = 0x01;
    pub const DEV_NAME: u8 = 0x02;
    pub const DEV_ID: u8 = 0x03;
    pub const DEV_ROLE: u8 = 0x04;
    pub const DEV_OPTIONS: u8 = 0x05;
    pub const DEV_INSTANCE: u8 = 0x07;
    pub const CTRL_START: u8 = 0x01;
    pub const CTRL_STOP: u8 = 0x02;
    pub const CTRL_SIGNAL: u8 = 0x03;
    pub const CTRL_RESPONSE: u8 = 0x04;
    pub const CTRL_FACTORY_RESET: u8 = 0x05;
}

/// A device found by an identify request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DcpDevice {
    pub mac: Mac,
    pub name: String,
    pub type_of_station: String,
    pub vendor_id: u16,
    pub device_id: u16,
    pub ip: Ipv4Addr,
    pub netmask: Ipv4Addr,
    pub gateway: Ipv4Addr,
    pub role: u8,
    /// DeviceInstance (DCP option 2/7), part of the RPC object UUID. None = not reported.
    #[serde(default)]
    pub instance: Option<u16>,
}

impl Default for DcpDevice {
    fn default() -> Self {
        DcpDevice {
            mac: [0; 6],
            name: String::new(),
            type_of_station: String::new(),
            vendor_id: 0,
            device_id: 0,
            ip: Ipv4Addr::UNSPECIFIED,
            netmask: Ipv4Addr::UNSPECIFIED,
            gateway: Ipv4Addr::UNSPECIFIED,
            role: 0,
            instance: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DcpBlock {
    pub option: u8,
    pub suboption: u8,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct DcpPdu {
    pub src: Mac,
    pub dst: Mac,
    pub frame_id: u16,
    pub service_id: u8,
    pub service_type: u8,
    pub xid: u32,
    pub response_delay: u16,
    pub blocks: Vec<DcpBlock>,
}

fn header(service_id: u8, service_type: u8, xid: u32, delay: u16, blocks: &[u8]) -> Vec<u8> {
    let mut p = Vec::with_capacity(10 + blocks.len());
    p.push(service_id);
    p.push(service_type);
    p.extend_from_slice(&xid.to_be_bytes());
    p.extend_from_slice(&delay.to_be_bytes());
    p.extend_from_slice(&(blocks.len() as u16).to_be_bytes());
    p.extend_from_slice(blocks);
    p
}

fn push_block(out: &mut Vec<u8>, option: u8, suboption: u8, data: &[u8]) {
    out.push(option);
    out.push(suboption);
    out.extend_from_slice(&(data.len() as u16).to_be_bytes());
    out.extend_from_slice(data);
    if data.len() % 2 == 1 {
        out.push(0);
    }
}

/// Identify request, either for all devices or for one name of station.
pub fn identify_request(src: &Mac, xid: u32, name: Option<&str>) -> Vec<u8> {
    let mut b = Vec::new();
    match name {
        Some(n) => push_block(&mut b, opt::DEVICE, sub::DEV_NAME, n.as_bytes()),
        None => push_block(&mut b, opt::ALL, 0xFF, &[]),
    }
    // Response delay factor 1: devices answer within ~10 ms.
    frames::build(&DCP_MULTICAST, src, frame_id::DCP_IDENTIFY_REQ, &header(SVC_IDENTIFY, TYPE_REQUEST, xid, 1, &b))
}

/// One "set" item: option, suboption, qualifier (1 = permanent), value.
pub struct SetItem {
    pub option: u8,
    pub suboption: u8,
    pub qualifier: u16,
    pub value: Vec<u8>,
}

pub fn set_name(name: &str, permanent: bool) -> SetItem {
    SetItem { option: opt::DEVICE, suboption: sub::DEV_NAME, qualifier: permanent as u16, value: name.as_bytes().to_vec() }
}

pub fn set_ip(ip: Ipv4Addr, mask: Ipv4Addr, gw: Ipv4Addr, permanent: bool) -> SetItem {
    let mut v = Vec::with_capacity(12);
    v.extend_from_slice(&ip.octets());
    v.extend_from_slice(&mask.octets());
    v.extend_from_slice(&gw.octets());
    SetItem { option: opt::IP, suboption: sub::IP_PARAM, qualifier: permanent as u16, value: v }
}

/// Flash the device's signal LED.
pub fn signal() -> SetItem {
    SetItem { option: opt::CONTROL, suboption: sub::CTRL_SIGNAL, qualifier: 0, value: vec![0x01, 0x00] }
}

pub fn factory_reset() -> SetItem {
    SetItem { option: opt::CONTROL, suboption: sub::CTRL_FACTORY_RESET, qualifier: 0, value: vec![] }
}

pub fn set_request(dst: &Mac, src: &Mac, xid: u32, items: &[SetItem]) -> Vec<u8> {
    let mut b = Vec::new();
    for it in items {
        let mut d = it.qualifier.to_be_bytes().to_vec();
        d.extend_from_slice(&it.value);
        push_block(&mut b, it.option, it.suboption, &d);
    }
    frames::build(dst, src, frame_id::DCP_GET_SET, &header(SVC_SET, TYPE_REQUEST, xid, 0, &b))
}

pub fn parse(f: &RtFrame) -> Option<DcpPdu> {
    let p = f.payload;
    if p.len() < 10 {
        return None;
    }
    let service_id = p[0];
    let service_type = p[1];
    let xid = u32::from_be_bytes([p[2], p[3], p[4], p[5]]);
    let response_delay = u16::from_be_bytes([p[6], p[7]]);
    let len = u16::from_be_bytes([p[8], p[9]]) as usize;
    let data = p.get(10..10 + len)?;
    let mut blocks = Vec::new();
    let mut i = 0;
    while i + 4 <= data.len() {
        let option = data[i];
        let suboption = data[i + 1];
        let bl = u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
        let start = i + 4;
        let end = (start + bl).min(data.len());
        blocks.push(DcpBlock { option, suboption, data: data[start..end].to_vec() });
        i = start + bl + (bl % 2);
    }
    Some(DcpPdu { src: f.src, dst: f.dst, frame_id: f.frame_id, service_id, service_type, xid, response_delay, blocks })
}

fn ip_at(b: &[u8], off: usize) -> Ipv4Addr {
    b.get(off..off + 4).map(|s| Ipv4Addr::new(s[0], s[1], s[2], s[3])).unwrap_or(Ipv4Addr::UNSPECIFIED)
}

/// Decode an identify response. Each block starts with a 2-byte BlockInfo.
pub fn device_from_identify(pdu: &DcpPdu) -> DcpDevice {
    let mut d = DcpDevice { mac: pdu.src, ..Default::default() };
    for b in &pdu.blocks {
        let v = b.data.get(2..).unwrap_or(&[]);
        match (b.option, b.suboption) {
            (opt::DEVICE, sub::DEV_NAME) => d.name = String::from_utf8_lossy(v).into_owned(),
            (opt::DEVICE, sub::DEV_VENDOR) => d.type_of_station = String::from_utf8_lossy(v).into_owned(),
            (opt::DEVICE, sub::DEV_ID) if v.len() >= 4 => {
                d.vendor_id = u16::from_be_bytes([v[0], v[1]]);
                d.device_id = u16::from_be_bytes([v[2], v[3]]);
            }
            (opt::DEVICE, sub::DEV_ROLE) if !v.is_empty() => d.role = v[0],
            (opt::DEVICE, sub::DEV_INSTANCE) if v.len() >= 2 => d.instance = Some(u16::from_be_bytes([v[0], v[1]])),
            (opt::IP, sub::IP_PARAM) => {
                d.ip = ip_at(v, 0);
                d.netmask = ip_at(v, 4);
                d.gateway = ip_at(v, 8);
            }
            _ => {}
        }
    }
    d
}

/// Errors reported in a set response: (option, suboption, error code). Empty = all OK.
pub fn set_response_errors(pdu: &DcpPdu) -> Vec<(u8, u8, u8)> {
    pdu.blocks
        .iter()
        .filter(|b| b.option == opt::CONTROL && b.suboption == sub::CTRL_RESPONSE && b.data.len() >= 3)
        .filter(|b| b.data[2] != 0)
        .map(|b| (b.data[0], b.data[1], b.data[2]))
        .collect()
}

pub fn set_error_text(code: u8) -> &'static str {
    match code {
        0 => "ok",
        1 => "option not supported",
        2 => "suboption not supported or no data set",
        3 => "suboption not set",
        4 => "resource error",
        5 => "set not possible by local reasons",
        6 => "in operation, set not possible",
        _ => "unknown error",
    }
}

/// Station names must follow DNS rules (lower case letters, digits, '-', '.').
pub fn validate_station_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 240 {
        return Err("name must be 1..240 characters".into());
    }
    for label in name.split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err("each label must be 1..63 characters".into());
        }
        if label.starts_with('-') || label.ends_with('-') {
            return Err("labels must not start or end with '-'".into());
        }
        if !label.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') {
            return Err("only a-z, 0-9, '-' and '.' are allowed".into());
        }
    }
    if name.parse::<Ipv4Addr>().is_ok() {
        return Err("name must not look like an IP address".into());
    }
    if name.starts_with("port-") {
        return Err("name must not start with 'port-'".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn identify_roundtrip() {
        let src = [2, 0, 0, 0, 0, 1];
        let f = identify_request(&src, 7, Some("dev-1"));
        let rt = frames::parse(&f).unwrap();
        assert_eq!(rt.frame_id, frame_id::DCP_IDENTIFY_REQ);
        let pdu = parse(&rt).unwrap();
        assert_eq!(pdu.xid, 7);
        assert_eq!(pdu.blocks[0].data, b"dev-1");
    }
    #[test]
    fn names() {
        assert!(validate_station_name("io-device-1").is_ok());
        assert!(validate_station_name("IO").is_err());
        assert!(validate_station_name("1.2.3.4").is_err());
    }
}
