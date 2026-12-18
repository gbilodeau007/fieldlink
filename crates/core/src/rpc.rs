//! Connectionless DCE/RPC over UDP (port 34964), used for connection setup,
//! record writes and control requests.

use crate::uuid::Uuid;
use anyhow::{bail, Result};

pub const RPC_PORT: u16 = 0x8894;

pub mod ptype {
    pub const REQUEST: u8 = 0;
    pub const PING: u8 = 1;
    pub const RESPONSE: u8 = 2;
    pub const FAULT: u8 = 3;
    pub const WORKING: u8 = 4;
    pub const NOCALL: u8 = 5;
    pub const REJECT: u8 = 6;
    pub const ACK: u8 = 7;
}

pub mod opnum {
    pub const CONNECT: u16 = 0;
    pub const RELEASE: u16 = 1;
    pub const READ: u16 = 2;
    pub const WRITE: u16 = 3;
    pub const CONTROL: u16 = 4;
}

pub const FLAG_LAST_FRAG: u8 = 0x02;
pub const FLAG_NO_FACK: u8 = 0x08;
pub const FLAG_IDEMPOTENT: u8 = 0x20;

/// Maximum argument size we announce for responses.
pub const ARGS_MAXIMUM: u32 = 16384;

#[derive(Debug, Clone)]
pub struct RpcHeader {
    pub ptype: u8,
    pub flags1: u8,
    pub flags2: u8,
    /// Data representation; drep[0] & 0x10 = little endian.
    pub drep: [u8; 3],
    pub object: Uuid,
    pub interface: Uuid,
    pub activity: Uuid,
    pub server_boot: u32,
    pub interface_version: u32,
    pub seq: u32,
    pub opnum: u16,
    pub fragment_num: u16,
}

impl RpcHeader {
    pub fn request(object: Uuid, interface: Uuid, activity: Uuid, seq: u32, opnum: u16) -> Self {
        RpcHeader {
            ptype: ptype::REQUEST,
            flags1: FLAG_IDEMPOTENT,
            flags2: 0,
            drep: [0x10, 0, 0],
            object,
            interface,
            activity,
            server_boot: 0,
            interface_version: 1,
            seq,
            opnum,
            fragment_num: 0,
        }
    }

    /// Header for the response to `req`.
    pub fn response_to(req: &RpcHeader, ptype: u8) -> Self {
        RpcHeader { ptype, flags1: FLAG_LAST_FRAG | FLAG_NO_FACK, flags2: 0, ..req.clone() }
    }

    pub fn little_endian(&self) -> bool {
        self.drep[0] & 0x10 != 0
    }

    pub fn encode(&self, body: &[u8]) -> Vec<u8> {
        let le = self.little_endian();
        let u16b = |v: u16| if le { v.to_le_bytes() } else { v.to_be_bytes() };
        let u32b = |v: u32| if le { v.to_le_bytes() } else { v.to_be_bytes() };
        let uuid = |u: &Uuid| if le { u.to_le_wire() } else { u.0 };
        let mut o = Vec::with_capacity(80 + body.len());
        o.push(4); // version
        o.push(self.ptype);
        o.push(self.flags1);
        o.push(self.flags2);
        o.extend_from_slice(&self.drep);
        o.push(0); // serial high
        o.extend_from_slice(&uuid(&self.object));
        o.extend_from_slice(&uuid(&self.interface));
        o.extend_from_slice(&uuid(&self.activity));
        o.extend_from_slice(&u32b(self.server_boot));
        o.extend_from_slice(&u32b(self.interface_version));
        o.extend_from_slice(&u32b(self.seq));
        o.extend_from_slice(&u16b(self.opnum));
        o.extend_from_slice(&u16b(0xFFFF)); // interface hint
        o.extend_from_slice(&u16b(0xFFFF)); // activity hint
        o.extend_from_slice(&u16b(body.len() as u16));
        o.extend_from_slice(&u16b(self.fragment_num));
        o.push(0); // auth protocol
        o.push(0); // serial low
        o.extend_from_slice(body);
        o
    }

    pub fn decode(buf: &[u8]) -> Result<(RpcHeader, &[u8])> {
        if buf.len() < 80 || buf[0] != 4 {
            bail!("not an RPC packet");
        }
        let drep = [buf[4], buf[5], buf[6]];
        let le = drep[0] & 0x10 != 0;
        let u16at = |o: usize| {
            let b = [buf[o], buf[o + 1]];
            if le { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) }
        };
        let u32at = |o: usize| {
            let b = [buf[o], buf[o + 1], buf[o + 2], buf[o + 3]];
            if le { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) }
        };
        let uuid = |o: usize| {
            if le {
                Uuid::from_le_wire(&buf[o..o + 16])
            } else {
                let mut u = [0u8; 16];
                u.copy_from_slice(&buf[o..o + 16]);
                Uuid(u)
            }
        };
        let frag_len = u16at(74) as usize;
        let body = buf.get(80..80 + frag_len).unwrap_or(&buf[80..]);
        Ok((
            RpcHeader {
                ptype: buf[1],
                flags1: buf[2],
                flags2: buf[3],
                drep,
                object: uuid(8),
                interface: uuid(24),
                activity: uuid(40),
                server_boot: u32at(56),
                interface_version: u32at(60),
                seq: u32at(64),
                opnum: u16at(68),
                fragment_num: u16at(76),
            },
            body,
        ))
    }
}

fn u32_drep(v: u32, le: bool) -> [u8; 4] {
    if le { v.to_le_bytes() } else { v.to_be_bytes() }
}

fn read_u32(b: &[u8], o: usize, le: bool) -> u32 {
    let a = [b[o], b[o + 1], b[o + 2], b[o + 3]];
    if le { u32::from_le_bytes(a) } else { u32::from_be_bytes(a) }
}

/// NDR request body: ArgsMaximum, ArgsLength, MaxCount, Offset, ActualCount, data.
pub fn ndr_request(args: &[u8], le: bool) -> Vec<u8> {
    let mut o = Vec::with_capacity(20 + args.len());
    o.extend_from_slice(&u32_drep(ARGS_MAXIMUM, le));
    o.extend_from_slice(&u32_drep(args.len() as u32, le));
    o.extend_from_slice(&u32_drep(ARGS_MAXIMUM, le));
    o.extend_from_slice(&u32_drep(0, le));
    o.extend_from_slice(&u32_drep(args.len() as u32, le));
    o.extend_from_slice(args);
    o
}

/// Returns (ArgsMaximum, args).
pub fn parse_ndr_request(body: &[u8], le: bool) -> Result<(u32, &[u8])> {
    if body.len() < 20 {
        bail!("short NDR request");
    }
    let max = read_u32(body, 0, le);
    let len = read_u32(body, 4, le) as usize;
    let args = body.get(20..20 + len).unwrap_or(&body[20..]);
    Ok((max, args))
}

/// NDR response body: status, ArgsLength, MaxCount, Offset, ActualCount, data.
pub fn ndr_response(status: [u8; 4], args_max: u32, args: &[u8], le: bool) -> Vec<u8> {
    let mut o = Vec::with_capacity(20 + args.len());
    o.extend_from_slice(&status);
    o.extend_from_slice(&u32_drep(args.len() as u32, le));
    o.extend_from_slice(&u32_drep(args_max, le));
    o.extend_from_slice(&u32_drep(0, le));
    o.extend_from_slice(&u32_drep(args.len() as u32, le));
    o.extend_from_slice(args);
    o
}

/// Returns (status, args).
pub fn parse_ndr_response(body: &[u8], le: bool) -> Result<([u8; 4], &[u8])> {
    if body.len() < 20 {
        bail!("short NDR response");
    }
    let status = [body[0], body[1], body[2], body[3]];
    let len = read_u32(body, 4, le) as usize;
    let args = body.get(20..20 + len).unwrap_or(&body[20..]);
    Ok((status, args))
}

/// DCE/RPC reject and fault status codes (nca_s_*).
pub mod nca {
    pub const COMM_FAILURE: u32 = 0x1C01_0001;
    pub const OP_RANGE_ERROR: u32 = 0x1C01_0002;
    pub const UNKNOWN_INTERFACE: u32 = 0x1C01_0003;
    pub const WRONG_BOOT_TIME: u32 = 0x1C01_0006;
    pub const YOU_CRASHED: u32 = 0x1C01_0009;
    pub const PROTOCOL_ERROR: u32 = 0x1C01_000B;
    pub const OUT_ARGS_TOO_BIG: u32 = 0x1C01_0013;
    pub const SERVER_TOO_BUSY: u32 = 0x1C01_0014;
    pub const UNSUPPORTED_TYPE: u32 = 0x1C01_0017;
}

/// An RPC reject or fault from the peer, before any IO-level processing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RpcReject {
    pub fault: bool,
    pub code: u32,
}

impl RpcReject {
    /// Decode the 4-byte status of a reject/fault body (in the packet's byte order).
    pub fn from_body(fault: bool, body: &[u8], le: bool) -> Self {
        let code = if body.len() >= 4 { read_u32(body, 0, le) } else { 0 };
        RpcReject { fault, code }
    }
}

impl std::fmt::Display for RpcReject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let what = match self.code {
            nca::COMM_FAILURE => "communication failure",
            nca::OP_RANGE_ERROR => "operation not supported",
            nca::UNKNOWN_INTERFACE => "unknown interface: the device does not accept this RPC object/interface UUID",
            nca::WRONG_BOOT_TIME => "wrong server boot time",
            nca::YOU_CRASHED => "device lost the call state",
            nca::PROTOCOL_ERROR => "RPC protocol error",
            nca::OUT_ARGS_TOO_BIG => "response too large",
            nca::SERVER_TOO_BUSY => "device too busy",
            nca::UNSUPPORTED_TYPE => "unsupported packet type",
            _ => "unknown status",
        };
        write!(f, "RPC {} 0x{:08X} ({what})", if self.fault { "fault" } else { "reject" }, self.code)
    }
}

impl std::error::Error for RpcReject {}

/// Human readable error status (ErrorCode, ErrorDecode, ErrorCode1, ErrorCode2).
pub fn status_text(s: [u8; 4]) -> String {
    if s == [0; 4] {
        return "OK".into();
    }
    let svc = match s[0] {
        0xDB => "connect",
        0xDC => "release",
        0xDD => "control",
        0xDE => "read",
        0xDF => "write",
        _ => "?",
    };
    let block = match (s[1], s[2]) {
        (0x81, 0x01) => " (ARBlockReq)",
        (0x81, 0x02) => " (IOCRBlockReq)",
        (0x81, 0x03) => " (ExpectedSubmoduleBlockReq)",
        (0x81, 0x04) => " (AlarmCRBlockReq)",
        (0x81, 0x05) => " (PrmServerBlockReq)",
        (0x81, 0x08) => " (ARRPCBlockReq)",
        (0x81, 0x14) => " (IODReleaseBlock)",
        (0x81, 0x40) => " (RMPM: protocol/state)",
        (0x81, 0x3D) => " (CMRPC: resource / state)",
        (0x80, 0xA9) => " (write: invalid index)",
        (0x80, 0xB0) => " (write: invalid index)",
        (0x80, 0xB1) => " (write: write length error)",
        (0x80, 0xB2) => " (write: invalid slot/subslot)",
        (0x80, 0xB6) => " (write: access denied)",
        (0x80, 0xB8) => " (write: invalid parameter)",
        _ => "",
    };
    format!("{svc} error {:02X} {:02X} {:02X} {:02X}{block}", s[0], s[1], s[2], s[3])
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn header_roundtrip() {
        for drep in [[0x10, 0, 0], [0x00, 0, 0]] {
            let mut h = RpcHeader::request(Uuid::random(), crate::uuid::DEVICE_INTERFACE, Uuid::random(), 5, 3);
            h.drep = drep;
            let pkt = h.encode(&[1, 2, 3]);
            let (d, body) = RpcHeader::decode(&pkt).unwrap();
            assert_eq!(d.object, h.object);
            assert_eq!(d.interface, h.interface);
            assert_eq!(d.seq, 5);
            assert_eq!(d.opnum, 3);
            assert_eq!(body, &[1, 2, 3]);
        }
    }
}
