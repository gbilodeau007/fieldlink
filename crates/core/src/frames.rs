//! Ethernet framing for the real-time EtherType 0x8892.

use fieldlink_net::Mac;

pub const ETHERTYPE_RT: u16 = 0x8892;
pub const ETHERTYPE_VLAN: u16 = 0x8100;
/// Multicast address for DCP identify requests.
pub const DCP_MULTICAST: Mac = [0x01, 0x0E, 0xCF, 0x00, 0x00, 0x00];

pub mod frame_id {
    pub const DCP_HELLO: u16 = 0xFEFC;
    pub const DCP_GET_SET: u16 = 0xFEFD;
    pub const DCP_IDENTIFY_REQ: u16 = 0xFEFE;
    pub const DCP_IDENTIFY_RES: u16 = 0xFEFF;
    pub const ALARM_HIGH: u16 = 0xFC01;
    pub const ALARM_LOW: u16 = 0xFE01;
}

/// Cyclic DataStatus bits.
pub mod data_status {
    pub const STATE_PRIMARY: u8 = 0x01;
    pub const DATA_VALID: u8 = 0x04;
    pub const PROVIDER_RUN: u8 = 0x10;
    pub const STATION_OK: u8 = 0x20;
    /// Normal value: primary, valid, run, no problem.
    pub const GOOD: u8 = STATE_PRIMARY | DATA_VALID | PROVIDER_RUN | STATION_OK;
}

/// IOPS / IOCS value "GOOD".
pub const IOXS_GOOD: u8 = 0x80;
pub const IOXS_BAD: u8 = 0x00;

pub struct RtFrame<'a> {
    pub dst: Mac,
    pub src: Mac,
    pub frame_id: u16,
    /// Bytes after the FrameID.
    pub payload: &'a [u8],
}

/// Parse an Ethernet frame carrying EtherType 0x8892 (optionally VLAN tagged).
pub fn parse(buf: &[u8]) -> Option<RtFrame<'_>> {
    if buf.len() < 16 {
        return None;
    }
    let mut dst = [0u8; 6];
    let mut src = [0u8; 6];
    dst.copy_from_slice(&buf[0..6]);
    src.copy_from_slice(&buf[6..12]);
    let mut off = 12;
    let mut et = u16::from_be_bytes([buf[off], buf[off + 1]]);
    if et == ETHERTYPE_VLAN {
        off += 4;
        if buf.len() < off + 4 {
            return None;
        }
        et = u16::from_be_bytes([buf[off], buf[off + 1]]);
    }
    if et != ETHERTYPE_RT {
        return None;
    }
    off += 2;
    let frame_id = u16::from_be_bytes([buf[off], buf[off + 1]]);
    Some(RtFrame { dst, src, frame_id, payload: &buf[off + 2..] })
}

/// Build an untagged frame, padded to the 60-byte Ethernet minimum.
pub fn build(dst: &Mac, src: &Mac, frame_id: u16, payload: &[u8]) -> Vec<u8> {
    let mut f = Vec::with_capacity(16 + payload.len());
    f.extend_from_slice(dst);
    f.extend_from_slice(src);
    f.extend_from_slice(&ETHERTYPE_RT.to_be_bytes());
    f.extend_from_slice(&frame_id.to_be_bytes());
    f.extend_from_slice(payload);
    if f.len() < 60 {
        f.resize(60, 0);
    }
    f
}

/// Build a cyclic data frame: C_SDU + CycleCounter + DataStatus + TransferStatus.
pub fn build_cyclic(dst: &Mac, src: &Mac, frame_id: u16, c_sdu: &[u8], cycle: u16, status: u8) -> Vec<u8> {
    let mut p = Vec::with_capacity(c_sdu.len() + 4);
    p.extend_from_slice(c_sdu);
    p.extend_from_slice(&cycle.to_be_bytes());
    p.push(status);
    p.push(0);
    build(dst, src, frame_id, &p)
}

/// Split a cyclic payload into (C_SDU, cycle counter, data status, transfer status).
/// `data_len` is the C_SDU length negotiated at connect time.
pub fn split_cyclic(payload: &[u8], data_len: usize) -> Option<(&[u8], u16, u8, u8)> {
    if payload.len() < data_len + 4 {
        return None;
    }
    let t = &payload[data_len..];
    Some((&payload[..data_len], u16::from_be_bytes([t[0], t[1]]), t[2], t[3]))
}
