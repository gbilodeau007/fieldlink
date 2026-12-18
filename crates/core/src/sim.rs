//! Built-in simulated IO device, for testing the controller and the IDE without
//! hardware. It answers DCP, accepts any configuration in the connect request,
//! acknowledges record writes, sends ApplicationReady after PrmEnd and exchanges
//! cyclic data.
//!
//! Input data = the output data received from the controller ("loopback"),
//! followed by a running counter where the inputs are longer than the outputs.

use crate::blocks::{self, bt, cmd, spec, AlarmNotification, ChannelDiag, ConnectReq, RtaPdu};
use crate::dcp::{self, opt, sub};
use crate::frames::{self, data_status, frame_id, IOXS_GOOD};
use crate::rpc::{self, opnum, ptype, RpcHeader, RPC_PORT};
use crate::uuid::{self, Uuid};
use fieldlink_net::memory::MemoryUdp;
use fieldlink_net::{DatagramSocket, FrameLink, Mac};
use parking_lot::Mutex;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct SimConfig {
    pub station_name: String,
    pub ip: Ipv4Addr,
    pub netmask: Ipv4Addr,
    pub vendor_id: u16,
    pub device_id: u16,
    pub type_name: String,
    /// Device instance: the RPC object UUID must carry it, else requests are rejected
    /// with "unknown interface" like real devices do.
    pub instance: u16,
    /// Report the instance in DCP identify responses (not all devices do).
    pub report_instance: bool,
}

struct SimAr {
    req: ConnectReq,
    controller_ip: Ipv4Addr,
    input_frame_id: u16,
    output_frame_id: u16,
    input_len: usize,
    output_len: usize,
    period: Duration,
    /// (offset, len) of input data objects.
    in_objects: Vec<(usize, usize)>,
    in_iocs: Vec<usize>,
    /// (offset, len) of output data objects.
    out_objects: Vec<(usize, usize)>,
    outputs: Vec<u8>,
    counter: u32,
    cycle: u16,
    last_out: Instant,
    app_ready_acked: bool,
    alarm_send_seq: u16,
    alarm_last_rx: u16,
    alarm_seq_nr: u16,
    /// Active channel diagnoses: (slot, subslot, channel, error type).
    diags: Vec<(u16, u16, u16, u16)>,
}

struct State {
    cfg: SimConfig,
    gateway: Ipv4Addr,
    ar: Option<SimAr>,
    log: Vec<String>,
}

pub struct SimDevice {
    link: Arc<dyn FrameLink>,
    udp: Arc<MemoryUdp>,
    mac: Mac,
    state: Mutex<State>,
    running: AtomicBool,
}

impl SimDevice {
    pub fn spawn(link: Arc<dyn FrameLink>, udp: Arc<MemoryUdp>, cfg: SimConfig) -> Arc<SimDevice> {
        let mac = link.mac();
        let d = Arc::new(SimDevice {
            link,
            udp,
            mac,
            state: Mutex::new(State { cfg, gateway: Ipv4Addr::UNSPECIFIED, ar: None, log: vec![] }),
            running: AtomicBool::new(true),
        });
        for f in [frame_loop as fn(Arc<SimDevice>), udp_loop, cyclic_loop] {
            let d2 = d.clone();
            thread::spawn(move || f(d2));
        }
        d
    }

    pub fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
    }

    pub fn station_name(&self) -> String {
        self.state.lock().cfg.station_name.clone()
    }

    pub fn is_connected(&self) -> bool {
        self.state.lock().ar.as_ref().map(|a| a.app_ready_acked).unwrap_or(false)
    }

    /// Last output C_SDU received from the controller.
    pub fn outputs(&self) -> Vec<u8> {
        self.state.lock().ar.as_ref().map(|a| a.outputs.clone()).unwrap_or_default()
    }

    pub fn take_log(&self) -> Vec<String> {
        std::mem::take(&mut self.state.lock().log)
    }

    /// Send an alarm to the connected controller.
    pub fn raise_alarm(&self, a: &SimAlarm) -> Result<(), String> {
        let mut st = self.state.lock();
        let ar = st.ar.as_mut().filter(|ar| ar.app_ready_acked).ok_or("device is not connected")?;
        let exp = ar
            .req
            .expected
            .iter()
            .find(|e| e.slot == a.slot && e.subslot == a.subslot)
            .ok_or_else(|| format!("slot {}/{} is not configured", a.slot, a.subslot))?
            .clone();
        let mut specifier = ar.alarm_seq_nr & spec::SEQUENCE_MASK;
        ar.alarm_seq_nr = (ar.alarm_seq_nr + 1) & spec::SEQUENCE_MASK;
        let (alarm_type, usi, data) = match a.channel_diag {
            Some((channel, error_type, appears)) => {
                let key = (a.slot, a.subslot, channel, error_type);
                ar.diags.retain(|d| *d != key);
                if appears {
                    ar.diags.push(key);
                }
                let diag = ChannelDiag {
                    channel,
                    // specifier appears (1) / disappears (2), direction input (1)
                    properties: (if appears { 1 } else { 2 }) << 11 | 1 << 13,
                    error_type,
                    ext_error_type: None,
                    ext_add_value: None,
                };
                specifier |= spec::CHANNEL_DIAGNOSIS;
                (if appears { 0x0001 } else { 0x000C }, Some(blocks::usi::CHANNEL_DIAGNOSIS), diag.encode())
            }
            None => (a.alarm_type, a.manufacturer_data.as_ref().map(|_| 0x0001), a.manufacturer_data.clone().unwrap_or_default()),
        };
        if ar.diags.iter().any(|d| d.0 == a.slot && d.1 == a.subslot) {
            specifier |= spec::SUBMODULE_DIAG_STATE;
        }
        if !ar.diags.is_empty() {
            specifier |= spec::AR_DIAG_STATE;
        }
        let n = AlarmNotification {
            high: a.high,
            alarm_type,
            api: exp.api,
            slot: a.slot,
            subslot: a.subslot,
            module_ident: exp.module_ident,
            submodule_ident: exp.ident,
            specifier,
            usi,
            data,
        };
        ar.alarm_send_seq = ar.alarm_send_seq.wrapping_add(1) & 0x7FFF;
        let pdu = RtaPdu {
            dst_ref: ar.req.controller_alarm_ref,
            src_ref: SIM_ALARM_REF,
            pdu_type: blocks::rta::DATA,
            add_flags: 0x11,
            send_seq: ar.alarm_send_seq,
            ack_seq: ar.alarm_last_rx,
            data: n.encode(),
        };
        let fid = if a.high { frame_id::ALARM_HIGH } else { frame_id::ALARM_LOW };
        let frame = frames::build(&ar.req.controller_mac, &self.mac, fid, &pdu.encode());
        st.log.push(format!("alarm 0x{alarm_type:04X} sent for {}/{}", a.slot, a.subslot));
        drop(st);
        self.link.send(&frame).map_err(|e| e.to_string())
    }
}

/// Our alarm endpoint reference (sent as LocalAlarmReference in the connect response).
const SIM_ALARM_REF: u16 = 0x0003;

/// An alarm for [`SimDevice::raise_alarm`].
#[derive(Debug, Clone)]
pub struct SimAlarm {
    pub high: bool,
    /// Used when `channel_diag` is None (e.g. 0x0002 process alarm).
    pub alarm_type: u16,
    pub slot: u16,
    pub subslot: u16,
    /// (channel, error type, appears): sends a diagnosis / diagnosis-disappears alarm.
    pub channel_diag: Option<(u16, u16, bool)>,
    /// Manufacturer data (sent with USI 0x0001) for non-diagnosis alarms.
    pub manufacturer_data: Option<Vec<u8>>,
}

/// Alarm frames from the controller: acknowledge its AlarmAck.
fn sim_alarm_frame(d: &SimDevice, fid: u16, payload: &[u8]) {
    let Ok(pdu) = RtaPdu::parse(payload) else { return };
    if pdu.pdu_type & 0x0F != 0x01 {
        return;
    }
    let mut st = d.state.lock();
    let Some(ar) = st.ar.as_mut() else { return };
    ar.alarm_last_rx = pdu.send_seq;
    let ack = RtaPdu {
        dst_ref: pdu.src_ref,
        src_ref: SIM_ALARM_REF,
        pdu_type: blocks::rta::ACK,
        add_flags: 0x01,
        send_seq: ar.alarm_send_seq,
        ack_seq: pdu.send_seq,
        data: vec![],
    };
    let frame = frames::build(&ar.req.controller_mac, &d.mac, fid, &ack.encode());
    let what = if pdu.data.len() >= 2 { u16::from_be_bytes([pdu.data[0], pdu.data[1]]) } else { 0 };
    st.log.push(format!("alarm ack received (block 0x{what:04X})"));
    drop(st);
    let _ = d.link.send(&frame);
}

fn frame_loop(d: Arc<SimDevice>) {
    while d.running.load(Ordering::Relaxed) {
        let Ok(Some(f)) = d.link.recv(Duration::from_millis(20)) else { continue };
        let Some(rt) = frames::parse(&f) else { continue };
        match rt.frame_id {
            frame_id::DCP_IDENTIFY_REQ => {
                if let Some(p) = dcp::parse(&rt) {
                    dcp_identify(&d, &p);
                }
            }
            frame_id::DCP_GET_SET if rt.dst == d.mac => {
                if let Some(p) = dcp::parse(&rt) {
                    dcp_set(&d, &p);
                }
            }
            frame_id::ALARM_HIGH | frame_id::ALARM_LOW => sim_alarm_frame(&d, rt.frame_id, rt.payload),
            fid => {
                let mut st = d.state.lock();
                if let Some(ar) = st.ar.as_mut() {
                    if fid == ar.output_frame_id && rt.src == ar.req.controller_mac {
                        if let Some((sdu, _, _, _)) = frames::split_cyclic(rt.payload, ar.output_len) {
                            ar.outputs.copy_from_slice(sdu);
                            ar.last_out = Instant::now();
                        }
                    }
                }
            }
        }
    }
}

fn dcp_identify(d: &SimDevice, p: &dcp::DcpPdu) {
    let st = d.state.lock();
    let matches = p.blocks.iter().all(|b| match (b.option, b.suboption) {
        (opt::ALL, _) => true,
        (opt::DEVICE, sub::DEV_NAME) => b.data == st.cfg.station_name.as_bytes(),
        _ => false,
    });
    if !matches {
        return;
    }
    let mut blocks = Vec::new();
    let mut push = |o: u8, s: u8, v: &[u8]| {
        let mut data = vec![0u8, 0u8]; // BlockInfo
        data.extend_from_slice(v);
        blocks.push(o);
        blocks.push(s);
        blocks.extend_from_slice(&(data.len() as u16).to_be_bytes());
        blocks.extend_from_slice(&data);
        if data.len() % 2 == 1 {
            blocks.push(0);
        }
    };
    push(opt::DEVICE, sub::DEV_VENDOR, st.cfg.type_name.as_bytes());
    push(opt::DEVICE, sub::DEV_NAME, st.cfg.station_name.as_bytes());
    let mut id = st.cfg.vendor_id.to_be_bytes().to_vec();
    id.extend_from_slice(&st.cfg.device_id.to_be_bytes());
    push(opt::DEVICE, sub::DEV_ID, &id);
    push(opt::DEVICE, sub::DEV_ROLE, &[0x01, 0x00]);
    if st.cfg.report_instance {
        push(opt::DEVICE, sub::DEV_INSTANCE, &st.cfg.instance.to_be_bytes());
    }
    let mut ip = st.cfg.ip.octets().to_vec();
    ip.extend_from_slice(&st.cfg.netmask.octets());
    ip.extend_from_slice(&st.gateway.octets());
    push(opt::IP, sub::IP_PARAM, &ip);
    let mut payload = vec![dcp::SVC_IDENTIFY, dcp::TYPE_RESPONSE_OK];
    payload.extend_from_slice(&p.xid.to_be_bytes());
    payload.extend_from_slice(&0u16.to_be_bytes());
    payload.extend_from_slice(&(blocks.len() as u16).to_be_bytes());
    payload.extend_from_slice(&blocks);
    let _ = d.link.send(&frames::build(&p.src, &d.mac, frame_id::DCP_IDENTIFY_RES, &payload));
}

fn dcp_set(d: &SimDevice, p: &dcp::DcpPdu) {
    let mut resp = Vec::new();
    {
        let mut st = d.state.lock();
        for b in &p.blocks {
            let v = b.data.get(2..).unwrap_or(&[]);
            let err = match (b.option, b.suboption) {
                (opt::DEVICE, sub::DEV_NAME) => {
                    st.cfg.station_name = String::from_utf8_lossy(v).into_owned();
                    let m = format!("name set to '{}'", st.cfg.station_name);
                    st.log.push(m);
                    0
                }
                (opt::IP, sub::IP_PARAM) if v.len() >= 12 => {
                    st.cfg.ip = Ipv4Addr::new(v[0], v[1], v[2], v[3]);
                    st.cfg.netmask = Ipv4Addr::new(v[4], v[5], v[6], v[7]);
                    st.gateway = Ipv4Addr::new(v[8], v[9], v[10], v[11]);
                    d.udp.rebind(st.cfg.ip);
                    let m = format!("IP set to {}", st.cfg.ip);
                    st.log.push(m);
                    0
                }
                (opt::CONTROL, sub::CTRL_SIGNAL) => {
                    st.log.push("signal (blink) requested".into());
                    0
                }
                (opt::CONTROL, _) => 0,
                _ => 1,
            };
            resp.extend_from_slice(&[opt::CONTROL, sub::CTRL_RESPONSE, 0, 3, b.option, b.suboption, err, 0]);
        }
    }
    let mut payload = vec![dcp::SVC_SET, dcp::TYPE_RESPONSE_OK];
    payload.extend_from_slice(&p.xid.to_be_bytes());
    payload.extend_from_slice(&0u16.to_be_bytes());
    payload.extend_from_slice(&(resp.len() as u16).to_be_bytes());
    payload.extend_from_slice(&resp);
    let _ = d.link.send(&frames::build(&p.src, &d.mac, frame_id::DCP_GET_SET, &payload));
}

fn udp_loop(d: Arc<SimDevice>) {
    while d.running.load(Ordering::Relaxed) {
        let Ok(Some((pkt, src))) = d.udp.recv_from(Duration::from_millis(50)) else { continue };
        let Ok((h, body)) = RpcHeader::decode(&pkt) else { continue };
        if h.ptype == ptype::RESPONSE {
            // Response to our ApplicationReady.
            if let Some(ar) = d.state.lock().ar.as_mut() {
                ar.app_ready_acked = true;
            }
            continue;
        }
        if h.ptype != ptype::REQUEST || h.interface != uuid::DEVICE_INTERFACE {
            continue;
        }
        let object = {
            let st = d.state.lock();
            uuid::object_uuid(st.cfg.instance, st.cfg.device_id, st.cfg.vendor_id)
        };
        if h.object != object {
            let mut st = d.state.lock();
            st.log.push(format!("RPC to unknown object {} rejected", h.object));
            drop(st);
            let code = rpc::nca::UNKNOWN_INTERFACE;
            let body = if h.little_endian() { code.to_le_bytes() } else { code.to_be_bytes() };
            let _ = d.udp.send_to(&RpcHeader::response_to(&h, ptype::REJECT).encode(&body), src);
            continue;
        }
        let le = h.little_endian();
        let Ok((args_max, args)) = rpc::parse_ndr_request(body, le) else { continue };
        let (status, out, after) = handle_request(&d, h.opnum, args, *src.ip());
        let resp = RpcHeader::response_to(&h, ptype::RESPONSE).encode(&rpc::ndr_response(status, args_max, &out, le));
        let _ = d.udp.send_to(&resp, src);
        if let Some(f) = after {
            f(&d);
        }
    }
}

type After = Option<Box<dyn FnOnce(&Arc<SimDevice>)>>;

fn handle_request(d: &Arc<SimDevice>, op: u16, args: &[u8], from: Ipv4Addr) -> ([u8; 4], Vec<u8>, After) {
    let err = |c: u8| ([c, 0x81, 0x40, 0x00], vec![], None);
    match op {
        opnum::CONNECT => {
            let Ok(req) = blocks::parse_connect_request(args) else { return err(0xDB) };
            let input = req.iocrs.iter().find(|i| i.iocr_type == blocks::IOCR_INPUT).cloned();
            let output = req.iocrs.iter().find(|i| i.iocr_type == blocks::IOCR_OUTPUT).cloned();
            let (Some(input), Some(output)) = (input, output) else { return err(0xDB) };
            let len_of = |slot: u16, ss: u16, inp: bool| {
                req.expected
                    .iter()
                    .find(|e| e.slot == slot && e.subslot == ss)
                    .map(|e| if inp { e.input_len } else { e.output_len } as usize)
                    .unwrap_or(0)
            };
            let in_objects = input.objects.iter().map(|&(s, ss, off)| (off as usize, len_of(s, ss, true))).collect();
            let out_objects = output.objects.iter().map(|&(s, ss, off)| (off as usize, len_of(s, ss, false))).collect();
            let period = Duration::from_nanos(
                input.send_clock_factor as u64 * input.reduction_ratio.max(1) as u64 * crate::config::BASE_CLOCK_NS,
            );
            let out_fid = 0x8100 + (d.mac[5] as u16);
            let res = blocks::connect_response(&req, &d.mac, input.frame_id, out_fid, SIM_ALARM_REF);
            let mut st = d.state.lock();
            st.log.push(format!("connect from {} ({} submodules)", req.controller_name, req.expected.len()));
            for e in &req.expected {
                st.log.push(format!(
                    "expected {}/{} api 0x{:04X} ident 0x{:08X} in {} out {}",
                    e.slot, e.subslot, e.api, e.ident, e.input_len, e.output_len
                ));
            }
            st.ar = Some(SimAr {
                controller_ip: from,
                input_frame_id: input.frame_id,
                output_frame_id: out_fid,
                input_len: input.data_length as usize,
                output_len: output.data_length as usize,
                period,
                in_objects,
                in_iocs: input.iocs.iter().map(|c| c.2 as usize).collect(),
                out_objects,
                outputs: vec![0; output.data_length as usize],
                counter: 0,
                cycle: 0,
                last_out: Instant::now(),
                app_ready_acked: false,
                alarm_send_seq: 0xFFFF,
                alarm_last_rx: 0xFFFE,
                alarm_seq_nr: 0,
                diags: vec![],
                req,
            });
            ([0; 4], res, None)
        }
        opnum::WRITE => {
            let Ok(w) = blocks::parse_write_request(args) else { return err(0xDF) };
            d.state.lock().log.push(format!("record {} written to {}/{}: {:02X?}", w.index, w.slot, w.subslot, w.data));
            ([0; 4], blocks::write_response(&w, [0; 4]), None)
        }
        opnum::CONTROL => {
            let Ok(c) = blocks::parse_control(args) else { return err(0xDD) };
            let res = blocks::control_block(c.block_type | 0x8000, &c.ar_uuid, c.session_key, cmd::DONE);
            if c.block_type == bt::PRM_END_REQ {
                ([0; 4], res, Some(Box::new(|d: &Arc<SimDevice>| send_app_ready(d.clone()))))
            } else {
                ([0; 4], res, None)
            }
        }
        opnum::RELEASE => {
            let Ok(c) = blocks::parse_control(args) else { return err(0xDC) };
            let mut st = d.state.lock();
            st.ar = None;
            st.log.push("released".into());
            ([0; 4], blocks::control_block(bt::RELEASE_RES, &c.ar_uuid, c.session_key, cmd::DONE), None)
        }
        _ => err(0xDE),
    }
}

fn send_app_ready(d: Arc<SimDevice>) {
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(50));
        let (pkt, dst) = {
            let st = d.state.lock();
            let Some(ar) = st.ar.as_ref() else { return };
            let args = blocks::control_block(bt::APP_READY_REQ, &ar.req.ar_uuid, ar.req.session_key, cmd::APPLICATION_READY);
            let h = RpcHeader::request(
                uuid::object_uuid(st.cfg.instance, st.cfg.device_id, st.cfg.vendor_id),
                uuid::CONTROLLER_INTERFACE,
                Uuid::random(),
                0,
                opnum::CONTROL,
            );
            (h.encode(&rpc::ndr_request(&args, true)), SocketAddrV4::new(ar.controller_ip, RPC_PORT))
        };
        for _ in 0..5 {
            let _ = d.udp.send_to(&pkt, dst);
            thread::sleep(Duration::from_millis(500));
            if d.state.lock().ar.as_ref().map(|a| a.app_ready_acked).unwrap_or(true) {
                return;
            }
        }
    });
}

fn cyclic_loop(d: Arc<SimDevice>) {
    let mut next = Instant::now();
    while d.running.load(Ordering::Relaxed) {
        let mut frame = None;
        let mut period = Duration::from_millis(10);
        {
            let mut st = d.state.lock();
            if let Some(ar) = st.ar.as_mut() {
                period = ar.period;
                if ar.app_ready_acked && ar.last_out.elapsed() > Duration::from_secs(3) {
                    st.log.push("output watchdog expired, connection dropped".into());
                    st.ar = None;
                } else {
                    ar.counter = ar.counter.wrapping_add(1);
                    ar.cycle = ar.cycle.wrapping_add(32);
                    // Loopback stream: all output data bytes, then a counter.
                    let mut stream: Vec<u8> = ar.out_objects.iter().flat_map(|&(o, l)| ar.outputs[o..o + l].to_vec()).collect();
                    let mut c = ar.counter;
                    for _ in 0..64 {
                        stream.extend_from_slice(&c.to_be_bytes());
                        c = c.wrapping_add(1);
                    }
                    let mut sdu = vec![0u8; ar.input_len];
                    let mut pos = 0;
                    for &(o, l) in &ar.in_objects {
                        for i in 0..l {
                            sdu[o + i] = stream.get(pos).copied().unwrap_or(0);
                            pos += 1;
                        }
                        sdu[o + l] = IOXS_GOOD;
                    }
                    for &o in &ar.in_iocs {
                        sdu[o] = IOXS_GOOD;
                    }
                    frame = Some(frames::build_cyclic(
                        &ar.req.controller_mac,
                        &d.mac,
                        ar.input_frame_id,
                        &sdu,
                        ar.cycle,
                        data_status::GOOD,
                    ));
                }
            }
        }
        if let Some(f) = frame {
            let _ = d.link.send(&f);
        }
        next += period;
        let now = Instant::now();
        if next < now {
            next = now + period;
        }
        thread::sleep(next - now);
    }
}
