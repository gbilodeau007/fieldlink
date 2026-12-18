//! Encoders / decoders for the connection-management blocks carried in RPC
//! arguments (connect, write, control, release, alarms). All big endian.

use crate::codec::{blocks, R, W};
use crate::config::{DeviceConfig, IoLayout};
use crate::uuid::Uuid;
use anyhow::{bail, Result};
use fieldlink_net::Mac;

pub mod bt {
    pub const ALARM_HIGH: u16 = 0x0001;
    pub const ALARM_LOW: u16 = 0x0002;
    pub const WRITE_REQ: u16 = 0x0008;
    pub const AR_REQ: u16 = 0x0101;
    pub const IOCR_REQ: u16 = 0x0102;
    pub const ALARM_CR_REQ: u16 = 0x0103;
    pub const EXPECTED_SUB_REQ: u16 = 0x0104;
    pub const PRM_END_REQ: u16 = 0x0110;
    pub const APP_READY_REQ: u16 = 0x0112;
    pub const RELEASE_REQ: u16 = 0x0114;
    pub const ALARM_ACK_HIGH: u16 = 0x8001;
    pub const ALARM_ACK_LOW: u16 = 0x8002;
    pub const WRITE_RES: u16 = 0x8008;
    pub const AR_RES: u16 = 0x8101;
    pub const IOCR_RES: u16 = 0x8102;
    pub const ALARM_CR_RES: u16 = 0x8103;
    pub const MODULE_DIFF: u16 = 0x8104;
    pub const PRM_END_RES: u16 = 0x8110;
    pub const APP_READY_RES: u16 = 0x8112;
    pub const RELEASE_RES: u16 = 0x8114;
}

pub mod cmd {
    pub const PRM_END: u16 = 0x0001;
    pub const APPLICATION_READY: u16 = 0x0002;
    pub const RELEASE: u16 = 0x0004;
    pub const DONE: u16 = 0x0008;
}

pub const AR_TYPE_IOCAR_SINGLE: u16 = 0x0001;
pub const IOCR_INPUT: u16 = 1;
pub const IOCR_OUTPUT: u16 = 2;
pub const API_0: u32 = 0;

/// Parameters for building a connect request.
pub struct ConnectParams<'a> {
    pub ar_uuid: Uuid,
    pub session_key: u16,
    pub controller_mac: Mac,
    pub controller_object: Uuid,
    pub controller_name: &'a str,
    pub cfg: &'a DeviceConfig,
    pub layout: &'a IoLayout,
    pub input_frame_id: u16,
    pub output_frame_id: u16,
    pub alarm_ref: u16,
}

pub fn connect_request(p: &ConnectParams) -> Vec<u8> {
    let mut w = W::new();
    // ARBlockReq
    w.block(bt::AR_REQ, |w| {
        w.u16(AR_TYPE_IOCAR_SINGLE)
            .uuid(&p.ar_uuid)
            .u16(p.session_key)
            .bytes(&p.controller_mac)
            .uuid(&p.controller_object)
            // ARProperties: state active, parameterization server = CM initiator, legacy startup
            .u32(0x0000_0011)
            .u16(600) // CMInitiatorActivityTimeoutFactor (x100 ms)
            .u16(0x8892) // CMInitiatorUDPRTPort
            .u16(p.controller_name.len() as u16)
            .bytes(p.controller_name.as_bytes());
    });
    // IOCRBlockReq: input then output
    for (iocr_type, reference, cr, frame_id) in [
        (IOCR_INPUT, 1u16, &p.layout.input, p.input_frame_id),
        (IOCR_OUTPUT, 2u16, &p.layout.output, p.output_frame_id),
    ] {
        w.block(bt::IOCR_REQ, |w| {
            w.u16(iocr_type)
                .u16(reference)
                .u16(0x8892) // LT
                .u32(p.cfg.rt_class as u32) // IOCRProperties
                .u16(cr.data_length as u16)
                .u16(frame_id)
                .u16(p.cfg.send_clock_factor)
                .u16(p.cfg.reduction_ratio)
                .u16(1) // phase
                .u16(0) // sequence
                .u32(0xFFFF_FFFF) // frame send offset: best effort
                .u16(p.cfg.watchdog_factor)
                .u16(p.cfg.watchdog_factor) // data hold factor
                .u16(0xC000) // IOCRTagHeader: priority 6, VLAN 0
                .bytes(&[0; 6]) // multicast MAC
                ;
            // Objects grouped by API (e.g. 0 for the DAP, 0x3A00 for drive telegrams).
            let mut apis: Vec<u32> = cr.objects.iter().map(|o| o.api).chain(cr.iocs.iter().map(|c| c.api)).collect();
            apis.sort();
            apis.dedup();
            w.u16(apis.len() as u16);
            for api in apis {
                let objs: Vec<_> = cr.objects.iter().filter(|o| o.api == api).collect();
                w.u32(api).u16(objs.len() as u16);
                for o in objs {
                    w.u16(o.slot).u16(o.subslot).u16(o.offset as u16);
                }
                let iocs: Vec<_> = cr.iocs.iter().filter(|c| c.api == api).collect();
                w.u16(iocs.len() as u16);
                for c in iocs {
                    w.u16(c.slot).u16(c.subslot).u16(c.offset as u16);
                }
            }
        });
    }
    // ExpectedSubmoduleBlockReq: one per slot and API (a slot whose submodules
    // belong to several APIs is listed once per API).
    for slot in &p.cfg.slots {
        let mut apis: Vec<u32> = slot.subslots.iter().map(|s| s.api).collect();
        apis.sort();
        apis.dedup();
        if apis.is_empty() {
            apis.push(API_0);
        }
        for api in apis {
        let subs: Vec<_> = slot.subslots.iter().filter(|s| s.api == api).collect();
        w.block(bt::EXPECTED_SUB_REQ, |w| {
            w.u16(1) // number of APIs
                .u32(api)
                .u16(slot.slot)
                .u32(slot.module_ident)
                .u16(0) // module properties
                .u16(subs.len() as u16);
            for ss in &subs {
                w.u16(ss.subslot).u32(ss.ident).u16(ss.io_type());
                match ss.io_type() {
                    0 => {
                        w.u16(1).u16(0).u8(1).u8(1);
                    }
                    1 => {
                        w.u16(1).u16(ss.input_len as u16).u8(1).u8(1);
                    }
                    2 => {
                        w.u16(2).u16(ss.output_len as u16).u8(1).u8(1);
                    }
                    _ => {
                        w.u16(1).u16(ss.input_len as u16).u8(1).u8(1);
                        w.u16(2).u16(ss.output_len as u16).u8(1).u8(1);
                    }
                }
            }
        });
        }
    }
    // AlarmCRBlockReq
    w.block(bt::ALARM_CR_REQ, |w| {
        w.u16(1) // AlarmCRType
            .u16(0x8892)
            .u32(0) // properties
            .u16(1) // RTA timeout factor (x100 ms)
            .u16(3) // RTA retries
            .u16(p.alarm_ref)
            .u16(200) // max alarm data length
            .u16(0xC000)
            .u16(0xA000);
    });
    w.buf
}

#[derive(Debug, Clone, Default)]
pub struct ConnectResult {
    pub ar_uuid: Uuid,
    pub session_key: u16,
    pub device_mac: Mac,
    pub input_frame_id: Option<u16>,
    pub output_frame_id: Option<u16>,
    pub device_alarm_ref: u16,
    /// Human readable module-diff entries (configuration mismatches).
    pub diffs: Vec<String>,
}

pub fn parse_connect_response(args: &[u8]) -> Result<ConnectResult> {
    let mut res = ConnectResult::default();
    let mut have_ar = false;
    for b in blocks(args)? {
        let mut r = R::new(b.content);
        match b.block_type {
            bt::AR_RES => {
                r.u16()?;
                res.ar_uuid = r.uuid()?;
                res.session_key = r.u16()?;
                res.device_mac = r.mac()?;
                have_ar = true;
            }
            bt::IOCR_RES => {
                let t = r.u16()?;
                r.u16()?;
                let fid = r.u16()?;
                match t {
                    IOCR_INPUT => res.input_frame_id = Some(fid),
                    IOCR_OUTPUT => res.output_frame_id = Some(fid),
                    _ => {}
                }
            }
            bt::ALARM_CR_RES => {
                r.u16()?;
                res.device_alarm_ref = r.u16()?;
            }
            bt::MODULE_DIFF => {
                let napi = r.u16()?;
                for _ in 0..napi {
                    let _api = r.u32()?;
                    let nmod = r.u16()?;
                    for _ in 0..nmod {
                        let slot = r.u16()?;
                        let ident = r.u32()?;
                        let state = r.u16()?;
                        let nsub = r.u16()?;
                        let st = match state {
                            0 => "no module",
                            1 => "wrong module",
                            2 => "proper module",
                            3 => "substitute module",
                            _ => "?",
                        };
                        if state != 2 {
                            res.diffs.push(format!("slot {slot}: {st} (actual ident 0x{ident:08X})"));
                        }
                        for _ in 0..nsub {
                            let ss = r.u16()?;
                            let sident = r.u32()?;
                            let sstate = r.u16()?;
                            if sstate != 0 && (sstate & 0x0007) != 0x0007 && state == 2 {
                                res.diffs.push(format!(
                                    "slot {slot} subslot 0x{ss:04X}: state 0x{sstate:04X} (actual ident 0x{sident:08X})"
                                ));
                            } else if state != 2 {
                                res.diffs.push(format!("  subslot 0x{ss:04X}: state 0x{sstate:04X} ident 0x{sident:08X}"));
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    if !have_ar {
        bail!("connect response without ARBlockRes");
    }
    Ok(res)
}

/// Single record write request (IODWriteReqHeader + data).
pub fn write_request(seq: u16, ar_uuid: &Uuid, api: u32, slot: u16, subslot: u16, index: u16, data: &[u8]) -> Vec<u8> {
    let mut w = W::new();
    w.block(bt::WRITE_REQ, |w| {
        w.u16(seq)
            .uuid(ar_uuid)
            .u32(api)
            .u16(slot)
            .u16(subslot)
            .zeros(2)
            .u16(index)
            .u32(data.len() as u32)
            .zeros(24);
    });
    w.bytes(data);
    w.buf
}

/// Checks the status inside an IODWriteResHeader.
pub fn parse_write_response(args: &[u8]) -> Result<[u8; 4]> {
    let bl = blocks(args)?;
    let b = bl.iter().find(|b| b.block_type == bt::WRITE_RES);
    let Some(b) = b else { bail!("write response without IODWriteResHeader") };
    let mut r = R::new(b.content);
    r.skip(2 + 16 + 4 + 2 + 2 + 2 + 2 + 4 + 2 + 2)?;
    let s = r.take(4)?;
    Ok([s[0], s[1], s[2], s[3]])
}

/// Control-type block: PrmEnd, ApplicationReady, Release and their responses.
pub fn control_block(block_type: u16, ar_uuid: &Uuid, session_key: u16, command: u16) -> Vec<u8> {
    let mut w = W::new();
    w.block(block_type, |w| {
        w.zeros(2).uuid(ar_uuid).u16(session_key).zeros(2).u16(command).u16(0);
    });
    w.buf
}

#[derive(Debug, Clone)]
pub struct ControlInfo {
    pub block_type: u16,
    pub ar_uuid: Uuid,
    pub session_key: u16,
    pub command: u16,
}

pub fn parse_control(args: &[u8]) -> Result<ControlInfo> {
    let bl = blocks(args)?;
    let Some(b) = bl.first() else { bail!("empty control request") };
    let mut r = R::new(b.content);
    r.skip(2)?;
    let ar_uuid = r.uuid()?;
    let session_key = r.u16()?;
    r.skip(2)?;
    let command = r.u16()?;
    Ok(ControlInfo { block_type: b.block_type, ar_uuid, session_key, command })
}

// ---------------------------------------------------------------------------
// Request decoders (used by the simulated device and by tests)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct IocrReq {
    pub iocr_type: u16,
    pub reference: u16,
    pub properties: u32,
    pub data_length: u16,
    pub frame_id: u16,
    pub send_clock_factor: u16,
    pub reduction_ratio: u16,
    pub watchdog_factor: u16,
    pub objects: Vec<(u16, u16, u16)>,
    pub iocs: Vec<(u16, u16, u16)>,
}

#[derive(Debug, Clone, Default)]
pub struct ExpectedSub {
    pub api: u32,
    pub slot: u16,
    pub module_ident: u32,
    pub subslot: u16,
    pub ident: u32,
    pub input_len: u16,
    pub output_len: u16,
}

#[derive(Debug, Clone, Default)]
pub struct ConnectReq {
    pub ar_uuid: Uuid,
    pub session_key: u16,
    pub controller_mac: Mac,
    pub controller_name: String,
    pub iocrs: Vec<IocrReq>,
    pub expected: Vec<ExpectedSub>,
    pub controller_alarm_ref: u16,
}

pub fn parse_connect_request(args: &[u8]) -> Result<ConnectReq> {
    let mut c = ConnectReq::default();
    for b in blocks(args)? {
        let mut r = R::new(b.content);
        match b.block_type {
            bt::AR_REQ => {
                r.u16()?;
                c.ar_uuid = r.uuid()?;
                c.session_key = r.u16()?;
                c.controller_mac = r.mac()?;
                r.uuid()?;
                r.u32()?;
                r.u16()?;
                r.u16()?;
                let n = r.u16()? as usize;
                c.controller_name = String::from_utf8_lossy(r.take(n)?).into_owned();
            }
            bt::IOCR_REQ => {
                let mut i = IocrReq { iocr_type: r.u16()?, reference: r.u16()?, ..Default::default() };
                r.u16()?;
                i.properties = r.u32()?;
                i.data_length = r.u16()?;
                i.frame_id = r.u16()?;
                i.send_clock_factor = r.u16()?;
                i.reduction_ratio = r.u16()?;
                r.u16()?;
                r.u16()?;
                r.u32()?;
                i.watchdog_factor = r.u16()?;
                r.u16()?;
                r.u16()?;
                r.mac()?;
                let napi = r.u16()?;
                for _ in 0..napi {
                    r.u32()?;
                    let n = r.u16()?;
                    for _ in 0..n {
                        i.objects.push((r.u16()?, r.u16()?, r.u16()?));
                    }
                    let n = r.u16()?;
                    for _ in 0..n {
                        i.iocs.push((r.u16()?, r.u16()?, r.u16()?));
                    }
                }
                c.iocrs.push(i);
            }
            bt::EXPECTED_SUB_REQ => {
                let napi = r.u16()?;
                for _ in 0..napi {
                    let api = r.u32()?;
                    let slot = r.u16()?;
                    let module_ident = r.u32()?;
                    r.u16()?;
                    let nsub = r.u16()?;
                    for _ in 0..nsub {
                        let mut e = ExpectedSub { api, slot, module_ident, subslot: r.u16()?, ident: r.u32()?, ..Default::default() };
                        let props = r.u16()?;
                        let ndesc = if props & 3 == 3 { 2 } else { 1 };
                        for _ in 0..ndesc {
                            let dir = r.u16()?;
                            let len = r.u16()?;
                            r.u8()?;
                            r.u8()?;
                            if dir == 1 {
                                e.input_len = len;
                            } else {
                                e.output_len = len;
                            }
                        }
                        c.expected.push(e);
                    }
                }
            }
            bt::ALARM_CR_REQ => {
                r.skip(2 + 2 + 4 + 2 + 2)?;
                c.controller_alarm_ref = r.u16()?;
            }
            _ => {}
        }
    }
    if c.ar_uuid == Uuid::NIL {
        bail!("connect request without ARBlockReq");
    }
    Ok(c)
}

pub fn connect_response(
    req: &ConnectReq,
    device_mac: &Mac,
    input_frame_id: u16,
    output_frame_id: u16,
    alarm_ref: u16,
) -> Vec<u8> {
    let mut w = W::new();
    w.block(bt::AR_RES, |w| {
        w.u16(AR_TYPE_IOCAR_SINGLE).uuid(&req.ar_uuid).u16(req.session_key).bytes(device_mac).u16(0x8892);
    });
    for (t, r, f) in [(IOCR_INPUT, 1, input_frame_id), (IOCR_OUTPUT, 2, output_frame_id)] {
        w.block(bt::IOCR_RES, |w| {
            w.u16(t).u16(r).u16(f);
        });
    }
    w.block(bt::ALARM_CR_RES, |w| {
        w.u16(1).u16(alarm_ref).u16(200);
    });
    w.buf
}

#[derive(Debug, Clone)]
pub struct WriteReq {
    pub seq: u16,
    pub ar_uuid: Uuid,
    pub api: u32,
    pub slot: u16,
    pub subslot: u16,
    pub index: u16,
    pub data: Vec<u8>,
}

pub fn parse_write_request(args: &[u8]) -> Result<WriteReq> {
    let mut r = R::new(args);
    let t = r.u16()?;
    if t != bt::WRITE_REQ {
        bail!("not a write request (block 0x{t:04X})");
    }
    r.u16()?;
    r.skip(2)?;
    let seq = r.u16()?;
    let ar_uuid = r.uuid()?;
    let api = r.u32()?;
    let slot = r.u16()?;
    let subslot = r.u16()?;
    r.skip(2)?;
    let index = r.u16()?;
    let len = r.u32()? as usize;
    r.skip(24)?;
    let data = r.take(len)?.to_vec();
    Ok(WriteReq { seq, ar_uuid, api, slot, subslot, index, data })
}

pub fn write_response(req: &WriteReq, status: [u8; 4]) -> Vec<u8> {
    let mut w = W::new();
    w.block(bt::WRITE_RES, |w| {
        w.u16(req.seq)
            .uuid(&req.ar_uuid)
            .u32(req.api)
            .u16(req.slot)
            .u16(req.subslot)
            .zeros(2)
            .u16(req.index)
            .u32(req.data.len() as u32)
            .u16(0)
            .u16(0)
            .bytes(&status)
            .zeros(16);
    });
    w.buf
}

// ---------------------------------------------------------------------------
// Alarms (acyclic real-time, RTA)
// ---------------------------------------------------------------------------

pub mod rta {
    pub const DATA: u8 = 0x11;
    pub const NACK: u8 = 0x12;
    pub const ACK: u8 = 0x13;
    pub const ERR: u8 = 0x14;
}

#[derive(Debug, Clone)]
pub struct RtaPdu {
    pub dst_ref: u16,
    pub src_ref: u16,
    pub pdu_type: u8,
    pub add_flags: u8,
    pub send_seq: u16,
    pub ack_seq: u16,
    pub data: Vec<u8>,
}

impl RtaPdu {
    pub fn parse(p: &[u8]) -> Result<RtaPdu> {
        let mut r = R::new(p);
        let dst_ref = r.u16()?;
        let src_ref = r.u16()?;
        let pdu_type = r.u8()?;
        let add_flags = r.u8()?;
        let send_seq = r.u16()?;
        let ack_seq = r.u16()?;
        let len = r.u16()? as usize;
        let data = r.take(len.min(r.remaining()))?.to_vec();
        Ok(RtaPdu { dst_ref, src_ref, pdu_type, add_flags, send_seq, ack_seq, data })
    }
    pub fn encode(&self) -> Vec<u8> {
        let mut w = W::new();
        w.u16(self.dst_ref)
            .u16(self.src_ref)
            .u8(self.pdu_type)
            .u8(self.add_flags)
            .u16(self.send_seq)
            .u16(self.ack_seq)
            .u16(self.data.len() as u16)
            .bytes(&self.data);
        w.buf
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AlarmNotification {
    pub high: bool,
    pub alarm_type: u16,
    /// API of the submodule that raised the alarm (echoed in the acknowledgement).
    #[serde(default)]
    pub api: u32,
    pub slot: u16,
    pub subslot: u16,
    pub module_ident: u32,
    pub submodule_ident: u32,
    pub specifier: u16,
    /// User structure identifier of the alarm item, if present.
    pub usi: Option<u16>,
    /// Alarm item data following the USI.
    pub data: Vec<u8>,
}

/// User structure identifiers with standard meaning.
pub mod usi {
    pub const CHANNEL_DIAGNOSIS: u16 = 0x8000;
    pub const MULTIPLE: u16 = 0x8001;
    pub const EXT_CHANNEL_DIAGNOSIS: u16 = 0x8002;
    pub const QUALIFIED_CHANNEL_DIAGNOSIS: u16 = 0x8003;
    pub const MAINTENANCE: u16 = 0x8100;
}

/// AlarmSpecifier bits.
pub mod spec {
    pub const SEQUENCE_MASK: u16 = 0x07FF;
    pub const CHANNEL_DIAGNOSIS: u16 = 0x0800;
    pub const MANUFACTURER_DIAGNOSIS: u16 = 0x1000;
    pub const SUBMODULE_DIAG_STATE: u16 = 0x2000;
    pub const AR_DIAG_STATE: u16 = 0x8000;
}

/// One entry of (extended / qualified) channel diagnosis.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelDiag {
    /// 0x8000 = the whole submodule.
    pub channel: u16,
    pub properties: u16,
    pub error_type: u16,
    pub ext_error_type: Option<u16>,
    pub ext_add_value: Option<u32>,
}

impl ChannelDiag {
    /// 0 = all subsequent, 1 = appears, 2 = disappears, 3 = disappears but other remain.
    pub fn specifier(&self) -> u8 {
        ((self.properties >> 11) & 0x3) as u8
    }
    /// 0 = fault, 1 = maintenance required, 2 = maintenance demanded, 3 = qualified.
    pub fn maintenance(&self) -> u8 {
        ((self.properties >> 9) & 0x3) as u8
    }
    /// 1 = input, 2 = output, 3 = in/out, 0 = manufacturer specific.
    pub fn direction(&self) -> u8 {
        ((self.properties >> 13) & 0x7) as u8
    }
    pub fn encode(&self) -> Vec<u8> {
        let mut w = W::new();
        w.u16(self.channel).u16(self.properties).u16(self.error_type);
        if let Some(e) = self.ext_error_type {
            w.u16(e).u32(self.ext_add_value.unwrap_or(0));
        }
        w.buf
    }
}

impl AlarmNotification {
    /// Decoded channel diagnosis entries (empty for other alarm data).
    pub fn channel_diags(&self) -> Vec<ChannelDiag> {
        let size = match self.usi {
            Some(usi::CHANNEL_DIAGNOSIS) => 6,
            Some(usi::EXT_CHANNEL_DIAGNOSIS) => 12,
            Some(usi::QUALIFIED_CHANNEL_DIAGNOSIS) => 16,
            _ => return vec![],
        };
        self.data
            .chunks_exact(size)
            .map(|c| ChannelDiag {
                channel: u16::from_be_bytes([c[0], c[1]]),
                properties: u16::from_be_bytes([c[2], c[3]]),
                error_type: u16::from_be_bytes([c[4], c[5]]),
                ext_error_type: (size >= 12).then(|| u16::from_be_bytes([c[6], c[7]])),
                ext_add_value: (size >= 12).then(|| u32::from_be_bytes([c[8], c[9], c[10], c[11]])),
            })
            .collect()
    }

    /// Encode as an AlarmNotification block (used by the simulator).
    pub fn encode(&self) -> Vec<u8> {
        let mut w = W::new();
        w.block(if self.high { bt::ALARM_HIGH } else { bt::ALARM_LOW }, |w| {
            w.u16(self.alarm_type)
                .u32(self.api)
                .u16(self.slot)
                .u16(self.subslot)
                .u32(self.module_ident)
                .u32(self.submodule_ident)
                .u16(self.specifier);
            if let Some(u) = self.usi {
                w.u16(u).bytes(&self.data);
            }
        });
        w.buf
    }
}

pub fn parse_alarm_notification(data: &[u8]) -> Result<AlarmNotification> {
    let mut r = R::new(data);
    let t = r.u16()?;
    if t != bt::ALARM_HIGH && t != bt::ALARM_LOW {
        bail!("not an alarm notification (0x{t:04X})");
    }
    let len = r.u16()? as usize;
    let end = (4 + len).min(data.len());
    r.skip(2)?;
    let alarm_type = r.u16()?;
    let api = r.u32()?;
    let mut n = AlarmNotification {
        high: t == bt::ALARM_HIGH,
        alarm_type,
        api,
        slot: r.u16()?,
        subslot: r.u16()?,
        module_ident: r.u32()?,
        submodule_ident: r.u32()?,
        specifier: r.u16()?,
        usi: None,
        data: vec![],
    };
    if end >= r.pos + 2 {
        n.usi = Some(r.u16()?);
        n.data = data[r.pos..end].to_vec();
    }
    Ok(n)
}


impl ChannelDiag {
    /// "3 in", "submodule out", ...
    pub fn channel_text(&self) -> String {
        let dir = match self.direction() {
            1 => " in",
            2 => " out",
            3 => " in/out",
            _ => "",
        };
        if self.channel == 0x8000 {
            format!("submodule{dir}")
        } else {
            format!("{}{dir}", self.channel)
        }
    }
}

impl AlarmNotification {
    /// Human-readable alarm item: decoded channel diagnoses, else USI and data in hex.
    pub fn details(&self) -> String {
        let diags = self.channel_diags();
        if !diags.is_empty() {
            return diags
                .iter()
                .map(|d| {
                    let what = match d.specifier() {
                        1 => "appears",
                        2 => "disappears",
                        3 => "disappears (others remain)",
                        _ => "all disappear",
                    };
                    format!("ch {}: {} ({what})", d.channel_text(), channel_error_text(d.error_type))
                })
                .collect::<Vec<_>>()
                .join("; ");
        }
        match self.usi {
            Some(u) if self.data.is_empty() => format!("USI 0x{u:04X}"),
            Some(u) => format!("USI 0x{u:04X}: {}", crate::value::hex(&self.data)),
            None => String::new(),
        }
    }
}
/// Text for standard channel error types.
pub fn channel_error_text(t: u16) -> String {
    match t {
        0x0000 => "reserved / unknown error".into(),
        0x0001 => "short circuit".into(),
        0x0002 => "undervoltage".into(),
        0x0003 => "overvoltage".into(),
        0x0004 => "overload".into(),
        0x0005 => "overtemperature".into(),
        0x0006 => "line break".into(),
        0x0007 => "upper limit value exceeded".into(),
        0x0008 => "lower limit value exceeded".into(),
        0x0009 => "error".into(),
        0x000A => "simulation active".into(),
        0x000F => "parameter missing".into(),
        0x0010 => "parameterization fault".into(),
        0x0011 => "power supply fault".into(),
        0x0012 => "fuse blown / open".into(),
        0x0013 => "communication fault".into(),
        0x0014 => "ground fault".into(),
        0x0015 => "reference point lost".into(),
        0x0016 => "process event lost / sampling error".into(),
        0x0017 => "threshold warning".into(),
        0x0018 => "output disabled".into(),
        0x0019 => "safety event".into(),
        0x001A => "external fault".into(),
        0x001F => "temporary fault".into(),
        0x0100..=0x7FFF => format!("manufacturer specific 0x{t:04X}"),
        _ => format!("error type 0x{t:04X}"),
    }
}

pub fn alarm_ack(n: &AlarmNotification) -> Vec<u8> {
    let mut w = W::new();
    w.block(if n.high { bt::ALARM_ACK_HIGH } else { bt::ALARM_ACK_LOW }, |w| {
        w.u16(n.alarm_type).u32(n.api).u16(n.slot).u16(n.subslot).u16(n.specifier).u32(0);
    });
    w.buf
}

pub fn alarm_type_text(t: u16) -> &'static str {
    match t {
        0x0001 => "diagnosis",
        0x0002 => "process",
        0x0003 => "pull",
        0x0004 => "plug",
        0x0005 => "status",
        0x0006 => "update",
        0x0007 => "redundancy",
        0x0008 => "controlled by supervisor",
        0x0009 => "released",
        0x000A => "plug wrong submodule",
        0x000B => "return of submodule",
        0x000C => "diagnosis disappears",
        0x000D => "multicast communication mismatch",
        0x000E => "port data change",
        0x000F => "sync data changed",
        0x0010 => "isochronous mode problem",
        0x0011 => "network component problem",
        0x0012 => "time data changed",
        0x001E => "upload and retrieval",
        0x001F => "pull module",
        _ => "other",
    }
}
