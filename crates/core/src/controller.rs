//! The IO controller engine.
//!
//! Threads:
//! * frame receiver: DCP responses, cyclic input frames, alarms
//! * cyclic sender: output frames for every connected device + input watchdog
//! * UDP receiver: RPC responses and ApplicationReady requests from devices
//! * one short-lived thread per connect / disconnect request

use crate::blocks::{self, bt, cmd, AlarmNotification, ChannelDiag, ConnectParams, RtaPdu};
use crate::config::{DeviceConfig, IoLayout};
use crate::dcp::{self, DcpDevice, DcpPdu, SetItem};
use crate::frames::{self, data_status, frame_id, IOXS_BAD, IOXS_GOOD};
use crate::rpc::{self, opnum, ptype, RpcHeader, RPC_PORT};
use crate::uuid::{self, Uuid};
use anyhow::{anyhow, bail, Result};
use crossbeam_channel::{bounded, unbounded, Receiver, Sender};
use fieldlink_net::{format_mac, DatagramSocket, FrameLink, Mac};
use parking_lot::{Condvar, Mutex};
use std::collections::{HashMap, VecDeque};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

/// Transports + identity of the controller on the network.
pub struct Network {
    pub link: Arc<dyn FrameLink>,
    pub udp: Arc<dyn DatagramSocket>,
    pub ip: Ipv4Addr,
    pub station_name: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DeviceState {
    Offline,
    Resolving,
    Connecting,
    Parameterizing,
    WaitingAppReady,
    Running,
    Error(String),
}

impl DeviceState {
    pub fn label(&self) -> String {
        match self {
            DeviceState::Offline => "offline".into(),
            DeviceState::Resolving => "resolving (DCP)".into(),
            DeviceState::Connecting => "connecting".into(),
            DeviceState::Parameterizing => "writing parameters".into(),
            DeviceState::WaitingAppReady => "waiting for application ready".into(),
            DeviceState::Running => "running".into(),
            DeviceState::Error(e) => format!("error: {e}"),
        }
    }
    pub fn is_busy(&self) -> bool {
        matches!(
            self,
            DeviceState::Resolving | DeviceState::Connecting | DeviceState::Parameterizing | DeviceState::WaitingAppReady
        )
    }
}

/// Process image and cyclic bookkeeping of one device.
#[derive(Debug, Clone)]
pub struct IoImage {
    /// Last received input C_SDU (device -> controller).
    pub inputs: Vec<u8>,
    /// Output C_SDU sent every cycle (controller -> device).
    pub outputs: Vec<u8>,
    pub input_status: u8,
    pub input_cycle: u16,
    pub rx_frames: u64,
    pub tx_frames: u64,
    pub last_rx: Option<Instant>,
    cyclic: bool,
    device_mac: Mac,
    input_frame_id: u16,
    output_frame_id: u16,
    out_cycle: u16,
    next_send: Instant,
    started: Instant,
}

#[derive(Debug, Clone)]
struct ArInfo {
    ar_uuid: Uuid,
    session_key: u16,
    device_ip: Ipv4Addr,
    object: Uuid,
    activity: Uuid,
    seq: u32,
    device_alarm_ref: u16,
    alarm_send_seq: u16,
    alarm_last_rx: Option<u16>,
    /// Sequence number of record read / write requests.
    rw_seq: u16,
}

/// An alarm received from a device.
#[derive(Debug, Clone)]
pub struct AlarmRecord {
    /// Controller-wide sequence number (1, 2, ...).
    pub id: u64,
    /// Seconds since the controller started.
    pub t: f64,
    /// Wall-clock time of reception.
    pub wall: SystemTime,
    pub device: usize,
    pub alarm: AlarmNotification,
}

impl AlarmRecord {
    /// A copy that no longer refers to this controller's device list.
    pub fn to_entry(&self, id: u64, session: u32, station: String, module: String) -> AlarmEntry {
        AlarmEntry { id, session, wall: self.wall, t: self.t, station, module, alarm: self.alarm.clone() }
    }
}

/// An alarm kept after the controller that received it has stopped
/// (devices are named, not indexed).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AlarmEntry {
    pub id: u64,
    /// Online session the alarm was received in (1, 2, ...).
    pub session: u32,
    pub wall: SystemTime,
    /// Seconds since that session's controller started.
    pub t: f64,
    pub station: String,
    pub module: String,
    pub alarm: AlarmNotification,
}


/// Alarm history file kept next to a project: `plant.flproj` -> `plant.alarms.json`.
pub fn alarm_file_for(project: &std::path::Path) -> std::path::PathBuf {
    let stem = project.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    project.with_file_name(format!("{stem}.alarms.json"))
}

#[derive(serde::Serialize, serde::Deserialize)]
struct AlarmFile {
    format: String,
    alarms: Vec<AlarmEntry>,
}

const ALARM_FILE_FORMAT: &str = "fieldlink-alarms-1";

/// Write the alarm history. An empty history removes the file instead.
pub fn save_alarm_file(path: &std::path::Path, entries: &[AlarmEntry]) -> Result<()> {
    if entries.is_empty() {
        match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => return Ok(()),
        }
    }
    let f = AlarmFile { format: ALARM_FILE_FORMAT.into(), alarms: entries.to_vec() };
    // Write to a temporary file first so a failed write keeps the old history.
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec(&f)?)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Read the alarm history; a missing file is an empty history.
pub fn load_alarm_file(path: &std::path::Path) -> Result<Vec<AlarmEntry>> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e.into()),
    };
    let f: AlarmFile = serde_json::from_str(&text).map_err(|e| anyhow!("{}: {e}", path.display()))?;
    if f.format != ALARM_FILE_FORMAT {
        bail!("{}: unknown alarm file format '{}'", path.display(), f.format);
    }
    Ok(f.alarms)
}
/// Alarm history as CSV, one row per alarm in the given order.
pub fn alarms_csv(entries: &[AlarmEntry]) -> String {
    use crate::value::{csv_field, local_time_text};
    let mut out = String::from(
        "id,session,timestamp,time_s,device,priority,alarm_type,alarm_type_text,slot,subslot,module,module_ident,submodule_ident,specifier,sequence,usi,data_hex,details\n",
    );
    for e in entries {
        let n = &e.alarm;
        let fields = [
            e.id.to_string(),
            e.session.to_string(),
            local_time_text(e.wall, "%Y-%m-%dT%H:%M:%S%.3f%:z"),
            format!("{:.3}", e.t),
            csv_field(&e.station),
            if n.high { "high" } else { "low" }.to_string(),
            format!("0x{:04X}", n.alarm_type),
            csv_field(blocks::alarm_type_text(n.alarm_type)),
            n.slot.to_string(),
            format!("0x{:04X}", n.subslot),
            csv_field(&e.module),
            format!("0x{:08X}", n.module_ident),
            format!("0x{:08X}", n.submodule_ident),
            format!("0x{:04X}", n.specifier),
            (n.specifier & blocks::spec::SEQUENCE_MASK).to_string(),
            n.usi.map(|u| format!("0x{u:04X}")).unwrap_or_default(),
            crate::value::hex(&n.data),
            csv_field(&n.details()),
        ];
        out.push_str(&fields.join(","));
        out.push('\n');
    }
    out
}

/// A channel diagnosis that has appeared and not yet disappeared.
#[derive(Debug, Clone, PartialEq)]
pub struct ActiveDiag {
    pub slot: u16,
    pub subslot: u16,
    pub diag: ChannelDiag,
    pub since: f64,
}

/// Runtime of one configured device.
pub struct DeviceRt {
    pub index: usize,
    pub cfg: DeviceConfig,
    pub layout: IoLayout,
    state: Mutex<DeviceState>,
    io: Mutex<IoImage>,
    ar: Mutex<Option<ArInfo>>,
    app_ready: Mutex<bool>,
    app_ready_cv: Condvar,
    abort: AtomicBool,
    /// Whether the output data is marked good (IOPS) while the device is running.
    outputs_valid: AtomicBool,
    /// Whether the device has reported application ready on the current connection.
    ready: AtomicBool,
    alarms: Mutex<Vec<AlarmRecord>>,
    diags: Mutex<Vec<ActiveDiag>>,
}

impl DeviceRt {
    fn new(index: usize, cfg: DeviceConfig) -> Result<Self> {
        let layout = IoLayout::compute(&cfg)?;
        let now = Instant::now();
        let io = IoImage {
            inputs: vec![0; layout.input.data_length],
            outputs: vec![0; layout.output.data_length],
            input_status: 0,
            input_cycle: 0,
            rx_frames: 0,
            tx_frames: 0,
            last_rx: None,
            cyclic: false,
            device_mac: [0; 6],
            input_frame_id: 0,
            output_frame_id: 0,
            out_cycle: 0,
            next_send: now,
            started: now,
        };
        Ok(DeviceRt {
            index,
            cfg,
            layout,
            state: Mutex::new(DeviceState::Offline),
            io: Mutex::new(io),
            ar: Mutex::new(None),
            app_ready: Mutex::new(false),
            app_ready_cv: Condvar::new(),
            abort: AtomicBool::new(false),
            outputs_valid: AtomicBool::new(true),
            ready: AtomicBool::new(false),
            alarms: Mutex::new(Vec::new()),
            diags: Mutex::new(Vec::new()),
        })
    }

    /// Alarms received from this device, oldest first.
    pub fn alarms(&self) -> Vec<AlarmRecord> {
        self.alarms.lock().clone()
    }

    /// Channel diagnoses currently active on this device.
    pub fn active_diagnoses(&self) -> Vec<ActiveDiag> {
        self.diags.lock().clone()
    }

    pub fn clear_alarms(&self) {
        self.alarms.lock().clear();
    }

    pub fn state(&self) -> DeviceState {
        self.state.lock().clone()
    }
    fn set_state(&self, s: DeviceState) {
        *self.state.lock() = s;
    }

    /// Copy of the process image (for display).
    pub fn snapshot(&self) -> IoImage {
        self.io.lock().clone()
    }

    pub fn device_mac(&self) -> Option<Mac> {
        let io = self.io.lock();
        (io.device_mac != [0; 6]).then_some(io.device_mac)
    }

    /// Input data and IOPS of a submodule.
    pub fn input(&self, slot: u16, subslot: u16) -> Option<(Vec<u8>, u8)> {
        let o = self.layout.input.object(slot, subslot)?;
        let io = self.io.lock();
        Some((io.inputs[o.offset..o.offset + o.len].to_vec(), io.inputs[o.offset + o.len]))
    }

    /// Output data currently sent to a submodule, and the IOCS the device reports for it.
    pub fn output(&self, slot: u16, subslot: u16) -> Option<(Vec<u8>, u8)> {
        let o = self.layout.output.object(slot, subslot)?;
        let io = self.io.lock();
        let iocs = self
            .layout
            .input
            .iocs
            .iter()
            .find(|c| c.slot == slot && c.subslot == subslot)
            .map(|c| io.inputs[c.offset])
            .unwrap_or(0);
        Some((io.outputs[o.offset..o.offset + o.len].to_vec(), iocs))
    }

    /// Write test values into a submodule's output data at a byte offset.
    pub fn set_output(&self, slot: u16, subslot: u16, offset: usize, data: &[u8]) -> Result<()> {
        let o = self
            .layout
            .output
            .object(slot, subslot)
            .ok_or_else(|| anyhow!("slot {slot}/{subslot} has no outputs"))?;
        if offset + data.len() > o.len {
            bail!("write beyond output length ({} > {})", offset + data.len(), o.len);
        }
        let mut io = self.io.lock();
        io.outputs[o.offset + offset..o.offset + offset + data.len()].copy_from_slice(data);
        Ok(())
    }

    /// Marks the output data good (the default) or bad (IOPS), as a PLC does in STOP:
    /// with bad data the device goes to its substitute values or fault reaction instead
    /// of acting on the outputs. Inputs keep coming. Stays as set over reconnects.
    pub fn set_outputs_valid(&self, valid: bool) {
        let mut io = self.io.lock();
        self.outputs_valid.store(valid, Ordering::SeqCst);
        self.write_ioxs(&mut io);
    }

    /// Everything is marked bad until the device is `ready`.
    fn set_ready(&self, ready: bool) {
        let mut io = self.io.lock();
        self.ready.store(ready, Ordering::SeqCst);
        self.write_ioxs(&mut io);
    }

    /// Writes every IOPS (output CR data objects) and IOCS (for inputs).
    fn write_ioxs(&self, io: &mut IoImage) {
        let ready = self.ready.load(Ordering::SeqCst);
        let iocs = if ready { IOXS_GOOD } else { IOXS_BAD };
        let iops = if ready && self.outputs_valid.load(Ordering::SeqCst) { IOXS_GOOD } else { IOXS_BAD };
        for o in &self.layout.output.objects {
            io.outputs[o.offset + o.len] = iops;
        }
        for c in &self.layout.output.iocs {
            io.outputs[c.offset] = iocs;
        }
    }

    fn period(&self) -> Duration {
        Duration::from_nanos(self.cfg.cycle_ns())
    }
}

#[derive(Debug, Clone)]
pub struct LogLine {
    pub t: f64,
    pub text: String,
}

type Pending = Mutex<HashMap<(Uuid, u32), Sender<(RpcHeader, Vec<u8>)>>>;

struct Inner {
    net: Network,
    mac: Mac,
    devices: Vec<Arc<DeviceRt>>,
    running: AtomicBool,
    pending: Pending,
    dcp_tx: Sender<DcpPdu>,
    dcp_rx: Receiver<DcpPdu>,
    dcp_lock: Mutex<()>,
    log: Mutex<VecDeque<LogLine>>,
    t0: Instant,
    session: AtomicU16,
    xid: AtomicU32,
    alarm_seq: AtomicU64,
    object: Uuid,
}

const ALARM_REF: u16 = 0x0001;

impl Inner {
    fn log(&self, text: impl Into<String>) {
        let mut l = self.log.lock();
        if l.len() > 5000 {
            l.pop_front();
        }
        l.push_back(LogLine { t: self.t0.elapsed().as_secs_f64(), text: text.into() });
    }
}

/// Handle to a running controller. Cheap to clone.
#[derive(Clone)]
pub struct Controller {
    inner: Arc<Inner>,
}

impl Controller {
    pub fn start(net: Network, devices: Vec<DeviceConfig>) -> Result<Controller> {
        fieldlink_net::set_fine_timer_resolution();
        let mac = net.link.mac();
        let (dcp_tx, dcp_rx) = unbounded();
        let devs = devices
            .into_iter()
            .enumerate()
            .map(|(i, c)| DeviceRt::new(i, c).map(Arc::new))
            .collect::<Result<Vec<_>>>()?;
        let inner = Arc::new(Inner {
            mac,
            devices: devs,
            running: AtomicBool::new(true),
            pending: Mutex::new(HashMap::new()),
            dcp_tx,
            dcp_rx,
            dcp_lock: Mutex::new(()),
            log: Mutex::new(VecDeque::new()),
            t0: Instant::now(),
            session: AtomicU16::new(1),
            xid: AtomicU32::new(rand::random::<u32>() & 0x00FF_FFFF),
            alarm_seq: AtomicU64::new(0),
            object: uuid::object_uuid(1, 0x0002, 0xFFF0),
            net,
        });
        inner.log(format!(
            "controller started: MAC {} IP {} ({} devices)",
            format_mac(&mac),
            inner.net.ip,
            inner.devices.len()
        ));
        let spawn = |name: &str, f: fn(Arc<Inner>)| {
            let i = inner.clone();
            thread::Builder::new().name(name.into()).spawn(move || f(i)).map(|_| ())
        };
        spawn("fl-frame-rx", frame_rx_loop)?;
        spawn("fl-cyclic-tx", cyclic_tx_loop)?;
        spawn("fl-udp-rx", udp_rx_loop)?;
        Ok(Controller { inner })
    }

    pub fn devices(&self) -> &[Arc<DeviceRt>] {
        &self.inner.devices
    }

    pub fn mac(&self) -> Mac {
        self.inner.mac
    }

    pub fn ip(&self) -> Ipv4Addr {
        self.inner.net.ip
    }

    pub fn log_lines(&self, since: usize) -> Vec<LogLine> {
        self.inner.log.lock().iter().skip(since).cloned().collect()
    }

    pub fn log(&self, text: impl Into<String>) {
        self.inner.log(text);
    }

    /// Total number of alarms received since start (for "new alarm" badges).
    pub fn alarm_count(&self) -> u64 {
        self.inner.alarm_seq.load(Ordering::SeqCst)
    }

    /// Alarms of all devices, oldest first.
    pub fn alarms(&self) -> Vec<AlarmRecord> {
        let mut all: Vec<AlarmRecord> = self.inner.devices.iter().flat_map(|d| d.alarms()).collect();
        all.sort_by_key(|a| a.id);
        all
    }

    /// Alarms of all devices with an id above `after`, oldest first.
    pub fn alarms_since(&self, after: u64) -> Vec<AlarmRecord> {
        let mut all: Vec<AlarmRecord> =
            self.inner.devices.iter().flat_map(|d| d.alarms.lock().iter().filter(|a| a.id > after).cloned().collect::<Vec<_>>()).collect();
        all.sort_by_key(|a| a.id);
        all
    }

    /// Clear the alarm history (active diagnoses are kept).
    pub fn clear_alarms(&self) {
        for d in &self.inner.devices {
            d.clear_alarms();
        }
    }

    /// Start connecting a device in the background.
    pub fn connect(&self, index: usize) {
        let Some(dev) = self.inner.devices.get(index).cloned() else { return };
        if dev.state().is_busy() || dev.state() == DeviceState::Running {
            return;
        }
        dev.abort.store(false, Ordering::SeqCst);
        dev.set_state(DeviceState::Resolving);
        let inner = self.inner.clone();
        thread::spawn(move || {
            if let Err(e) = run_connect(&inner, &dev) {
                stop_cyclic(&dev);
                *dev.ar.lock() = None;
                if dev.abort.load(Ordering::SeqCst) {
                    dev.set_state(DeviceState::Offline);
                } else {
                    inner.log(format!("[{}] connect failed: {e:#}", dev.cfg.station_name));
                    dev.set_state(DeviceState::Error(format!("{e:#}")));
                }
            }
        });
    }

    /// Release the connection to a device (blocking up to ~2 s).
    pub fn disconnect(&self, index: usize) {
        if let Some(dev) = self.inner.devices.get(index).cloned() {
            release(&self.inner, &dev);
        }
    }

    pub fn connect_all(&self) {
        for i in 0..self.inner.devices.len() {
            self.connect(i);
        }
    }

    /// Release all connections and stop the threads.
    pub fn stop(&self) {
        for d in self.inner.devices.clone() {
            release(&self.inner, &d);
        }
        self.inner.running.store(false, Ordering::SeqCst);
        self.inner.log("controller stopped");
    }

    /// DCP identify. `name = None` finds all devices.
    pub fn dcp_identify(&self, name: Option<&str>, wait: Duration) -> Result<Vec<DcpDevice>> {
        dcp_identify(&self.inner, name, wait, false)
    }

    pub fn dcp_set(&self, mac: Mac, items: &[SetItem]) -> Result<()> {
        dcp_set(&self.inner, mac, items)
    }

    /// Write a parameter record to a running device (blocking, up to ~6 s).
    pub fn write_record(&self, index: usize, slot: u16, subslot: u16, rec_index: u16, data: &[u8]) -> Result<()> {
        let dev = self.inner.devices.get(index).ok_or_else(|| anyhow!("no device {index}"))?;
        if dev.state() != DeviceState::Running {
            bail!("'{}' is not running", dev.cfg.station_name);
        }
        write_record(&self.inner, dev, slot, subslot, rec_index, data)
    }
}

// ---------------------------------------------------------------------------
// DCP client
// ---------------------------------------------------------------------------

fn dcp_identify(inner: &Inner, name: Option<&str>, wait: Duration, first_only: bool) -> Result<Vec<DcpDevice>> {
    let _g = inner.dcp_lock.lock();
    while inner.dcp_rx.try_recv().is_ok() {}
    let xid = inner.xid.fetch_add(1, Ordering::SeqCst);
    inner.net.link.send(&dcp::identify_request(&inner.mac, xid, name))?;
    let deadline = Instant::now() + wait;
    let mut found: Vec<DcpDevice> = Vec::new();
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        match inner.dcp_rx.recv_timeout(left) {
            Ok(pdu) => {
                if pdu.xid == xid && pdu.service_id == dcp::SVC_IDENTIFY && pdu.service_type == dcp::TYPE_RESPONSE_OK {
                    let d = dcp::device_from_identify(&pdu);
                    if !found.iter().any(|f| f.mac == d.mac) {
                        found.push(d);
                    }
                    if first_only {
                        break;
                    }
                }
            }
            Err(_) => break,
        }
    }
    Ok(found)
}

fn dcp_set(inner: &Inner, mac: Mac, items: &[SetItem]) -> Result<()> {
    let _g = inner.dcp_lock.lock();
    while inner.dcp_rx.try_recv().is_ok() {}
    let xid = inner.xid.fetch_add(1, Ordering::SeqCst);
    inner.net.link.send(&dcp::set_request(&mac, &inner.mac, xid, items))?;
    let deadline = Instant::now() + Duration::from_secs(3);
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        let Ok(pdu) = inner.dcp_rx.recv_timeout(left) else { break };
        if pdu.xid == xid && pdu.src == mac && pdu.service_id == dcp::SVC_SET {
            let errs = dcp::set_response_errors(&pdu);
            if let Some((o, s, e)) = errs.first() {
                bail!("DCP set refused (option {o}/{s}): {}", dcp::set_error_text(*e));
            }
            return Ok(());
        }
    }
    bail!("no DCP set response from {}", format_mac(&mac))
}

// ---------------------------------------------------------------------------
// RPC client
// ---------------------------------------------------------------------------

fn rpc_call(inner: &Inner, ip: Ipv4Addr, object: Uuid, activity: Uuid, seq: u32, op: u16, args: &[u8]) -> Result<Vec<u8>> {
    let hdr = RpcHeader::request(object, uuid::DEVICE_INTERFACE, activity, seq, op);
    let pkt = hdr.encode(&rpc::ndr_request(args, true));
    if pkt.len() > 1464 {
        bail!("RPC request too large ({} bytes); fragmentation is not supported yet", pkt.len());
    }
    let (tx, rx) = bounded(8);
    inner.pending.lock().insert((activity, seq), tx);
    let dst = SocketAddrV4::new(ip, RPC_PORT);
    let result = (|| {
        for _attempt in 0..3 {
            inner.net.udp.send_to(&pkt, dst)?;
            let deadline = Instant::now() + Duration::from_millis(2000);
            while let Some(left) = deadline.checked_duration_since(Instant::now()) {
                let Ok((h, body)) = rx.recv_timeout(left) else { break };
                match h.ptype {
                    ptype::RESPONSE => {
                        let (status, a) = rpc::parse_ndr_response(&body, h.little_endian())?;
                        if status != [0; 4] {
                            bail!("{}", rpc::status_text(status));
                        }
                        return Ok(a.to_vec());
                    }
                    ptype::FAULT | ptype::REJECT => {
                        return Err(rpc::RpcReject::from_body(h.ptype == ptype::FAULT, &body, h.little_endian()).into());
                    }
                    ptype::WORKING => {}
                    _ => {}
                }
            }
        }
        bail!("no RPC response from {ip}")
    })();
    inner.pending.lock().remove(&(activity, seq));
    result
}

fn call_dev(inner: &Inner, dev: &DeviceRt, op: u16, args: &[u8]) -> Result<Vec<u8>> {
    let (ip, object, activity, seq) = {
        let mut ar = dev.ar.lock();
        let a = ar.as_mut().ok_or_else(|| anyhow!("no connection"))?;
        a.seq += 1;
        (a.device_ip, a.object, a.activity, a.seq)
    };
    rpc_call(inner, ip, object, activity, seq, op, args)
}

// ---------------------------------------------------------------------------
// Connection sequence
// ---------------------------------------------------------------------------

fn check_abort(dev: &DeviceRt) -> Result<()> {
    if dev.abort.load(Ordering::SeqCst) {
        bail!("aborted");
    }
    Ok(())
}

/// Object UUID instances to try for a connect: the DCP-reported one first, then 1 and 0.
fn connect_instances(reported: Option<u16>) -> Vec<u16> {
    let mut v: Vec<u16> = reported.into_iter().collect();
    for i in [1, 0] {
        if !v.contains(&i) {
            v.push(i);
        }
    }
    v
}

fn is_unknown_interface(e: &anyhow::Error) -> bool {
    e.downcast_ref::<rpc::RpcReject>().is_some_and(|r| r.code == rpc::nca::UNKNOWN_INTERFACE)
}

fn run_connect(inner: &Inner, dev: &DeviceRt) -> Result<()> {
    let cfg = &dev.cfg;
    let name = cfg.station_name.as_str();
    inner.log(format!("[{name}] resolving station name via DCP"));
    dev.set_state(DeviceState::Resolving);

    // 1. Find the device by name of station.
    let mut found = None;
    for _ in 0..3 {
        check_abort(dev)?;
        let r = dcp_identify(inner, Some(name), Duration::from_millis(1000), true)?;
        if let Some(d) = r.into_iter().find(|d| d.name == name) {
            found = Some(d);
            break;
        }
    }
    let found = found.ok_or_else(|| anyhow!("no device named '{name}' answered (DCP). Assign the name in the Network tab."))?;
    inner.log(format!(
        "[{name}] found at {} IP {} (vendor 0x{:04X} device 0x{:04X}, instance {})",
        format_mac(&found.mac),
        found.ip,
        found.vendor_id,
        found.device_id,
        found.instance.map_or("not reported".to_string(), |i| i.to_string())
    ));
    if found.vendor_id != cfg.vendor_id || found.device_id != cfg.device_id {
        inner.log(format!(
            "[{name}] warning: device reports ID 0x{:04X}/0x{:04X}, GSDML expects 0x{:04X}/0x{:04X}",
            found.vendor_id, found.device_id, cfg.vendor_id, cfg.device_id
        ));
    }

    // 2. Assign the configured IP address if it differs.
    if found.ip != cfg.ip || found.netmask != cfg.netmask {
        inner.log(format!("[{name}] setting IP {} / {}", cfg.ip, cfg.netmask));
        dcp_set(inner, found.mac, &[dcp::set_ip(cfg.ip, cfg.netmask, cfg.gateway, false)])?;
        thread::sleep(Duration::from_millis(300));
    }
    check_abort(dev)?;

    // 3. Connect.
    // The RPC object UUID carries the device instance. Use the one the device
    // reported over DCP; devices that report none usually use 1, some 0. A device
    // rejects a wrong one with "unknown interface", so try the others then.
    let instances = connect_instances(found.instance);
    dev.set_state(DeviceState::Connecting);
    let ar_uuid = Uuid::random();
    let session_key = inner.session.fetch_add(1, Ordering::SeqCst);
    *dev.ar.lock() = Some(ArInfo {
        ar_uuid,
        session_key,
        device_ip: cfg.ip,
        object: uuid::object_uuid(instances[0], found.device_id, found.vendor_id),
        activity: Uuid::random(),
        seq: 0,
        device_alarm_ref: 0,
        alarm_send_seq: 0xFFFF,
        alarm_last_rx: None,
        rw_seq: 0,
    });
    *dev.app_ready.lock() = false;
    dev.diags.lock().clear();
    let in_fid = 0x8001 + 2 * dev.index as u16;
    let out_fid = 0x8000 + 2 * dev.index as u16;
    let req = blocks::connect_request(&ConnectParams {
        ar_uuid,
        session_key,
        controller_mac: inner.mac,
        controller_object: inner.object,
        controller_name: &inner.net.station_name,
        cfg,
        layout: &dev.layout,
        input_frame_id: in_fid,
        output_frame_id: out_fid,
        alarm_ref: ALARM_REF,
    });
    inner.log(format!(
        "[{name}] connect: {} slots, input {} B, output {} B, cycle {:.3} ms",
        cfg.slots.len(),
        dev.layout.input.data_length,
        dev.layout.output.data_length,
        cfg.cycle_ns() as f64 / 1e6
    ));
    let mut connected = None;
    for (i, &inst) in instances.iter().enumerate() {
        if let Some(a) = dev.ar.lock().as_mut() {
            a.object = uuid::object_uuid(inst, found.device_id, found.vendor_id);
            a.activity = Uuid::random();
            a.seq = 0;
        }
        match call_dev(inner, dev, opnum::CONNECT, &req) {
            Ok(r) => {
                connected = Some(r);
                break;
            }
            Err(e) if i + 1 < instances.len() && is_unknown_interface(&e) => {
                inner.log(format!("[{name}] device rejected RPC object instance {inst}, trying {}", instances[i + 1]));
                check_abort(dev)?;
            }
            Err(e) => return Err(e),
        }
    }
    let res_args = connected.ok_or_else(|| anyhow!("connect failed"))?;
    let res = blocks::parse_connect_response(&res_args)?;
    for d in &res.diffs {
        inner.log(format!("[{name}] module diff: {d}"));
    }
    if let Some(a) = dev.ar.lock().as_mut() {
        a.device_alarm_ref = res.device_alarm_ref;
    }
    let device_mac = if res.device_mac != [0; 6] { res.device_mac } else { found.mac };
    let in_fid = res.input_frame_id.unwrap_or(in_fid);
    let out_fid = res.output_frame_id.unwrap_or(out_fid);
    inner.log(format!("[{name}] connected, frame IDs in 0x{in_fid:04X} out 0x{out_fid:04X}"));

    // 4. Start cyclic output (IOPS bad until application ready).
    dev.set_ready(false);
    {
        let mut io = dev.io.lock();
        let now = Instant::now();
        io.device_mac = device_mac;
        io.input_frame_id = in_fid;
        io.output_frame_id = out_fid;
        io.last_rx = None;
        io.started = now;
        io.next_send = now;
        io.cyclic = true;
    }

    // 5. Parameter records.
    dev.set_state(DeviceState::Parameterizing);
    for (slot, ss) in cfg.subslots() {
        for (index, data) in &ss.records {
            check_abort(dev)?;
            write_record(inner, dev, slot.slot, ss.subslot, *index, data)?;
        }
    }

    // 6. End of parameterization.
    check_abort(dev)?;
    let r = call_dev(inner, dev, opnum::CONTROL, &blocks::control_block(bt::PRM_END_REQ, &ar_uuid, session_key, cmd::PRM_END))?;
    let c = blocks::parse_control(&r)?;
    if c.block_type != bt::PRM_END_RES {
        bail!("unexpected PrmEnd response block 0x{:04X}", c.block_type);
    }
    inner.log(format!("[{name}] parameterization done, waiting for application ready"));

    // 7. Wait for the device's ApplicationReady request.
    dev.set_state(DeviceState::WaitingAppReady);
    let deadline = Instant::now() + Duration::from_secs(30);
    {
        let mut ready = dev.app_ready.lock();
        while !*ready {
            check_abort(dev)?;
            if dev.app_ready_cv.wait_until(&mut ready, Instant::now() + Duration::from_millis(200)).timed_out()
                && Instant::now() > deadline
            {
                bail!("device did not send application ready within 30 s (check firewall for UDP port 34964)");
            }
        }
    }
    dev.set_ready(true);
    dev.set_state(DeviceState::Running);
    inner.log(format!("[{name}] RUNNING"));
    Ok(())
}

fn write_record(inner: &Inner, dev: &DeviceRt, slot: u16, subslot: u16, index: u16, data: &[u8]) -> Result<()> {
    let (ar, seq) = {
        let mut g = dev.ar.lock();
        let a = g.as_mut().ok_or_else(|| anyhow!("no connection"))?;
        let s = a.rw_seq;
        a.rw_seq = a.rw_seq.wrapping_add(1);
        (a.ar_uuid, s)
    };
    let api = dev.cfg.find(slot, subslot).map_or(blocks::API_0, |s| s.api);
    let w = blocks::write_request(seq, &ar, api, slot, subslot, index, data);
    let r = call_dev(inner, dev, opnum::WRITE, &w)
        .map_err(|e| anyhow!("write record {index} to slot {slot}/0x{subslot:04X}: {e}"))?;
    let st = blocks::parse_write_response(&r)?;
    if st != [0; 4] {
        bail!("write record {index} to slot {slot}/0x{subslot:04X}: {}", rpc::status_text(st));
    }
    inner.log(format!(
        "[{}] wrote record {index} ({} B) to slot {slot}/0x{subslot:04X}: {}",
        dev.cfg.station_name,
        data.len(),
        crate::value::hex(data)
    ));
    Ok(())
}

fn stop_cyclic(dev: &DeviceRt) {
    dev.io.lock().cyclic = false;
}

fn release(inner: &Inner, dev: &DeviceRt) {
    dev.abort.store(true, Ordering::SeqCst);
    dev.app_ready_cv.notify_all();
    let ar = dev.ar.lock().clone();
    if let Some(a) = ar {
        if dev.io.lock().cyclic {
            let blk = blocks::control_block(bt::RELEASE_REQ, &a.ar_uuid, a.session_key, cmd::RELEASE);
            match call_dev(inner, dev, opnum::RELEASE, &blk) {
                Ok(_) => inner.log(format!("[{}] released", dev.cfg.station_name)),
                Err(e) => inner.log(format!("[{}] release: {e}", dev.cfg.station_name)),
            }
        }
    }
    stop_cyclic(dev);
    *dev.ar.lock() = None;
    dev.set_state(DeviceState::Offline);
}

// ---------------------------------------------------------------------------
// Threads
// ---------------------------------------------------------------------------

fn frame_rx_loop(inner: Arc<Inner>) {
    while inner.running.load(Ordering::Relaxed) {
        let frame = match inner.net.link.recv(Duration::from_millis(20)) {
            Ok(Some(f)) => f,
            Ok(None) => continue,
            Err(e) => {
                inner.log(format!("receive error: {e}"));
                thread::sleep(Duration::from_millis(200));
                continue;
            }
        };
        let Some(rt) = frames::parse(&frame) else { continue };
        if rt.src == inner.mac {
            continue;
        }
        match rt.frame_id {
            frame_id::DCP_IDENTIFY_RES | frame_id::DCP_GET_SET => {
                if rt.dst == inner.mac {
                    if let Some(p) = dcp::parse(&rt) {
                        let _ = inner.dcp_tx.send(p);
                    }
                }
            }
            frame_id::DCP_IDENTIFY_REQ | frame_id::DCP_HELLO => {}
            frame_id::ALARM_HIGH | frame_id::ALARM_LOW => handle_alarm(&inner, rt.src, rt.frame_id, rt.payload),
            fid if (0x0100..0xFC00).contains(&fid) => {
                for dev in &inner.devices {
                    let mut io = dev.io.lock();
                    if io.cyclic && io.device_mac == rt.src && io.input_frame_id == fid {
                        let n = io.inputs.len();
                        if let Some((sdu, cycle, status, _)) = frames::split_cyclic(rt.payload, n) {
                            io.inputs.copy_from_slice(sdu);
                            io.input_cycle = cycle;
                            io.input_status = status;
                            io.rx_frames += 1;
                            io.last_rx = Some(Instant::now());
                        }
                        break;
                    }
                }
            }
            _ => {}
        }
    }
}

fn handle_alarm(inner: &Inner, src: Mac, fid: u16, payload: &[u8]) {
    let Some(dev) = inner.devices.iter().find(|d| {
        let io = d.io.lock();
        io.device_mac == src && io.cyclic
    }) else {
        return;
    };
    let Ok(pdu) = RtaPdu::parse(payload) else { return };
    let name = &dev.cfg.station_name;
    match pdu.pdu_type & 0x0F {
        0x01 => {
            let (dst_ref, my_seq, duplicate) = {
                let mut ar = dev.ar.lock();
                let Some(a) = ar.as_mut() else { return };
                let dup = a.alarm_last_rx == Some(pdu.send_seq);
                a.alarm_last_rx = Some(pdu.send_seq);
                (if a.device_alarm_ref != 0 { a.device_alarm_ref } else { pdu.src_ref }, a.alarm_send_seq, dup)
            };
            let ack = RtaPdu { dst_ref, src_ref: ALARM_REF, pdu_type: blocks::rta::ACK, add_flags: 0x01, send_seq: my_seq, ack_seq: pdu.send_seq, data: vec![] };
            let _ = inner.net.link.send(&frames::build(&src, &inner.mac, fid, &ack.encode()));
            if duplicate {
                return;
            }
            match blocks::parse_alarm_notification(&pdu.data) {
                Ok(n) => {
                    inner.log(format!(
                        "[{name}] alarm: {} (0x{:04X}) slot {} subslot 0x{:04X}",
                        blocks::alarm_type_text(n.alarm_type),
                        n.alarm_type,
                        n.slot,
                        n.subslot
                    ));
                    record_alarm(inner, dev, &n);
                    let seq = {
                        let mut ar = dev.ar.lock();
                        let Some(a) = ar.as_mut() else { return };
                        a.alarm_send_seq = a.alarm_send_seq.wrapping_add(1) & 0x7FFF;
                        a.alarm_send_seq
                    };
                    let data = RtaPdu {
                        dst_ref,
                        src_ref: ALARM_REF,
                        pdu_type: blocks::rta::DATA,
                        add_flags: 0x11,
                        send_seq: seq,
                        ack_seq: pdu.send_seq,
                        data: blocks::alarm_ack(&n),
                    };
                    let _ = inner.net.link.send(&frames::build(&src, &inner.mac, fid, &data.encode()));
                }
                Err(e) => inner.log(format!("[{name}] alarm data not understood: {e}")),
            }
        }
        0x04 => inner.log(format!("[{name}] alarm channel error from device: {}", crate::value::hex(&pdu.data))),
        _ => {}
    }
}

const MAX_ALARMS: usize = 1000;

/// Add an alarm to the device's history and update its active diagnoses.
fn record_alarm(inner: &Inner, dev: &DeviceRt, n: &AlarmNotification) {
    let t = inner.t0.elapsed().as_secs_f64();
    let id = inner.alarm_seq.fetch_add(1, Ordering::SeqCst) + 1;
    {
        let mut a = dev.alarms.lock();
        if a.len() >= MAX_ALARMS {
            a.remove(0);
        }
        a.push(AlarmRecord { id, t, wall: SystemTime::now(), device: dev.index, alarm: n.clone() });
    }
    let mut d = dev.diags.lock();
    match n.alarm_type {
        // pull module: everything in the slot is gone
        0x001F => d.retain(|x| x.slot != n.slot),
        // pull submodule
        0x0003 => d.retain(|x| !(x.slot == n.slot && x.subslot == n.subslot)),
        _ => {}
    }
    for c in n.channel_diags() {
        let same = |x: &ActiveDiag| {
            x.slot == n.slot && x.subslot == n.subslot && x.diag.channel == c.channel && x.diag.error_type == c.error_type
        };
        match c.specifier() {
            1 => {
                if !d.iter().any(same) {
                    d.push(ActiveDiag { slot: n.slot, subslot: n.subslot, diag: c.clone(), since: t });
                }
            }
            2 | 3 => d.retain(|x| !same(x)),
            _ => d.retain(|x| !(x.slot == n.slot && x.subslot == n.subslot)),
        }
    }
    // The device tells us when the submodule has no diagnosis left.
    if n.specifier & blocks::spec::SUBMODULE_DIAG_STATE == 0 {
        d.retain(|x| !(x.slot == n.slot && x.subslot == n.subslot));
    }
}

fn cyclic_tx_loop(inner: Arc<Inner>) {
    while inner.running.load(Ordering::Relaxed) {
        let now = Instant::now();
        let mut wake = now + Duration::from_millis(5);
        for dev in &inner.devices {
            let mut frame = None;
            let mut watchdog = None;
            {
                let mut io = dev.io.lock();
                if !io.cyclic {
                    continue;
                }
                let period = dev.period();
                if now >= io.next_send {
                    io.out_cycle = io.out_cycle.wrapping_add(dev.cfg.send_clock_factor.wrapping_mul(dev.cfg.reduction_ratio));
                    frame = Some(frames::build_cyclic(
                        &io.device_mac,
                        &inner.mac,
                        io.output_frame_id,
                        &io.outputs,
                        io.out_cycle,
                        data_status::GOOD,
                    ));
                    io.tx_frames += 1;
                    io.next_send += period;
                    if io.next_send < now {
                        io.next_send = now + period;
                    }
                }
                wake = wake.min(io.next_send);
                // Input watchdog, with margin for desktop-OS scheduling jitter.
                let limit = period * dev.cfg.watchdog_factor as u32 * 2 + Duration::from_millis(250);
                match io.last_rx {
                    Some(t) if now.duration_since(t) > limit => watchdog = Some("input watchdog expired (device stopped sending)"),
                    None if now.duration_since(io.started) > Duration::from_secs(10) => {
                        watchdog = Some("no input frames received from device")
                    }
                    _ => {}
                }
                if watchdog.is_some() {
                    io.cyclic = false;
                }
            }
            if let Some(f) = frame {
                let _ = inner.net.link.send(&f);
            }
            if let Some(w) = watchdog {
                inner.log(format!("[{}] {w}", dev.cfg.station_name));
                dev.abort.store(true, Ordering::SeqCst);
                *dev.ar.lock() = None;
                dev.set_state(DeviceState::Error(w.into()));
            }
        }
        let now = Instant::now();
        if wake > now {
            thread::sleep(wake - now);
        }
    }
}

fn udp_rx_loop(inner: Arc<Inner>) {
    while inner.running.load(Ordering::Relaxed) {
        let (pkt, src) = match inner.net.udp.recv_from(Duration::from_millis(50)) {
            Ok(Some(x)) => x,
            Ok(None) => continue,
            Err(e) => {
                inner.log(format!("UDP receive error: {e}"));
                thread::sleep(Duration::from_millis(200));
                continue;
            }
        };
        let Ok((h, body)) = RpcHeader::decode(&pkt) else { continue };
        match h.ptype {
            ptype::REQUEST => handle_rpc_request(&inner, &h, body, src),
            ptype::PING => {}
            _ => {
                if let Some(tx) = inner.pending.lock().get(&(h.activity, h.seq)) {
                    let _ = tx.send((h.clone(), body.to_vec()));
                }
            }
        }
    }
}

/// Requests sent by devices to the controller (ApplicationReady).
fn handle_rpc_request(inner: &Inner, h: &RpcHeader, body: &[u8], src: SocketAddrV4) {
    if h.interface != uuid::CONTROLLER_INTERFACE || h.opnum != opnum::CONTROL {
        inner.log(format!("ignoring RPC request opnum {} from {src}", h.opnum));
        return;
    }
    let le = h.little_endian();
    let Ok((args_max, args)) = rpc::parse_ndr_request(body, le) else { return };
    let Ok(c) = blocks::parse_control(args) else { return };
    let dev = inner.devices.iter().find(|d| d.ar.lock().as_ref().map(|a| a.ar_uuid) == Some(c.ar_uuid));
    let res_block = blocks::control_block(c.block_type | 0x8000, &c.ar_uuid, c.session_key, cmd::DONE);
    let resp = RpcHeader::response_to(h, ptype::RESPONSE).encode(&rpc::ndr_response([0; 4], args_max, &res_block, le));
    let _ = inner.net.udp.send_to(&resp, src);
    match dev {
        Some(d) if c.block_type == bt::APP_READY_REQ => {
            let mut r = d.app_ready.lock();
            if !*r {
                inner.log(format!("[{}] application ready received", d.cfg.station_name));
            }
            *r = true;
            d.app_ready_cv.notify_all();
        }
        Some(d) => inner.log(format!("[{}] control request block 0x{:04X} acknowledged", d.cfg.station_name, c.block_type)),
        None => inner.log(format!("control request for unknown AR {} from {src}", c.ar_uuid)),
    }
}
