//! Project model (saved as JSON) and its resolution against loaded GSDML files
//! into a concrete device configuration with a cyclic data layout.

use anyhow::{anyhow, bail, Result};
use fieldlink_gsd::{DataItem, GsdFile, ParamRecord, SubmoduleDef};
use serde::{Deserialize, Serialize};
use std::net::Ipv4Addr;
use std::path::Path;

/// Base time unit of the send clock: 31.25 µs.
pub const BASE_CLOCK_NS: u64 = 31_250;
/// Minimum C_SDU length of a cyclic frame.
pub const MIN_CSDU: usize = 40;
pub const MAX_CSDU: usize = 1440;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub name: String,
    /// Paths of GSDML files used by this project.
    #[serde(default)]
    pub gsd_files: Vec<String>,
    #[serde(default)]
    pub devices: Vec<DeviceEntry>,
    /// Name of station of this controller.
    #[serde(default = "default_ctrl_name")]
    pub controller_name: String,
    /// Trend chart signals and view settings.
    #[serde(default)]
    pub trend: TrendSettings,
}

/// A trended value, saved by name so it survives reordering of devices.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrendSignal {
    /// Name of station of the device.
    pub device: String,
    pub slot: u16,
    pub subslot: u16,
    /// Output data instead of input data.
    #[serde(default)]
    pub output: bool,
    /// Data item name.
    pub item: String,
    /// One bit of the item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bit: Option<u16>,
    /// Hidden in the chart (still recorded).
    #[serde(default)]
    pub hidden: bool,
}

impl TrendSignal {
    /// Same signal, ignoring the display flag.
    pub fn same(&self, o: &TrendSignal) -> bool {
        self.device == o.device
            && self.slot == o.slot
            && self.subslot == o.subslot
            && self.output == o.output
            && self.item == o.item
            && self.bit == o.bit
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TrendSettings {
    pub signals: Vec<TrendSignal>,
    pub period_ms: u64,
    /// Visible time span in seconds.
    pub window_s: f64,
    pub stacked: bool,
    pub auto_y: bool,
    pub y_min: f64,
    pub y_max: f64,
}

impl Default for TrendSettings {
    fn default() -> Self {
        TrendSettings { signals: vec![], period_ms: 50, window_s: 30.0, stacked: false, auto_y: true, y_min: 0.0, y_max: 100.0 }
    }
}

impl TrendSettings {
    pub fn position(&self, s: &TrendSignal) -> Option<usize> {
        self.signals.iter().position(|x| x.same(s))
    }

    /// Follow a device rename.
    pub fn rename_device(&mut self, old: &str, new: &str) {
        for s in self.signals.iter_mut().filter(|s| s.device == old) {
            s.device = new.to_string();
        }
    }
}

fn default_ctrl_name() -> String {
    "fieldlink-controller".into()
}

impl Default for Project {
    fn default() -> Self {
        Project {
            name: "New project".into(),
            gsd_files: vec![],
            devices: vec![],
            controller_name: default_ctrl_name(),
            trend: TrendSettings::default(),
        }
    }
}

impl Project {
    pub fn load(path: &Path) -> Result<Project> {
        Ok(serde_json::from_str(&std::fs::read_to_string(path)?)?)
    }
    pub fn save(&self, path: &Path) -> Result<()> {
        std::fs::write(path, serde_json::to_string_pretty(self)?)?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SlotEntry {
    pub slot: u16,
    pub module_id: String,
    /// Submodules chosen for the module's selectable subslots (e.g. drive telegrams).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subslots: Vec<SubslotEntry>,
}

impl SlotEntry {
    pub fn new(slot: u16, module_id: impl Into<String>) -> SlotEntry {
        SlotEntry { slot, module_id: module_id.into(), subslots: vec![] }
    }
}

/// A submodule plugged into a selectable subslot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubslotEntry {
    pub subslot: u16,
    pub submodule_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeviceEntry {
    pub station_name: String,
    pub ip: Ipv4Addr,
    pub netmask: Ipv4Addr,
    pub gateway: Ipv4Addr,
    /// File name of the GSDML file.
    pub gsd: String,
    pub dap_id: String,
    #[serde(default)]
    pub slots: Vec<SlotEntry>,
    /// Send clock factor (x 31.25 µs). 32 = 1 ms.
    #[serde(default = "d_scf")]
    pub send_clock_factor: u16,
    /// Cycle = send clock x reduction ratio.
    #[serde(default = "d_rr")]
    pub reduction_ratio: u16,
    /// Number of missed cycles before the connection is dropped.
    #[serde(default = "d_wdf")]
    pub watchdog_factor: u16,
    /// IOCRProperties RT class (2 = standard RT).
    #[serde(default = "d_rtc")]
    pub rt_class: u8,
    /// Parameter records changed from their GSDML defaults.
    #[serde(default)]
    pub records: Vec<RecordOverride>,
}

/// User-edited content of one parameter record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordOverride {
    pub slot: u16,
    pub subslot: u16,
    pub index: u16,
    /// Module the record belongs to; the override is ignored if the slot holds another module.
    pub module_id: String,
    pub data: Vec<u8>,
}

fn d_scf() -> u16 {
    32
}
fn d_rr() -> u16 {
    32
}
fn d_wdf() -> u16 {
    10
}
fn d_rtc() -> u8 {
    2
}

/// Default submodule choices of a module (UsedInSubslots), if the GSDML names any.
pub fn default_subslots(gsd: &GsdFile, module_id: &str) -> Vec<SubslotEntry> {
    let Some(m) = gsd.module(module_id) else { return vec![] };
    let mut v = Vec::new();
    for r in &m.selectable {
        for &ss in &r.used_in_subslots {
            if !v.iter().any(|e: &SubslotEntry| e.subslot == ss) {
                v.push(SubslotEntry { subslot: ss, submodule_id: r.target.clone() });
            }
        }
    }
    v.sort_by_key(|e| e.subslot);
    v
}

impl DeviceEntry {
    pub fn new(gsd: &GsdFile, dap_id: &str, station_name: &str, ip: Ipv4Addr) -> DeviceEntry {
        let mut e = DeviceEntry {
            station_name: station_name.into(),
            ip,
            netmask: Ipv4Addr::new(255, 255, 255, 0),
            gateway: Ipv4Addr::UNSPECIFIED,
            gsd: gsd.file_name.clone(),
            dap_id: dap_id.into(),
            slots: vec![],
            send_clock_factor: d_scf(),
            reduction_ratio: d_rr(),
            watchdog_factor: d_wdf(),
            rt_class: d_rtc(),
            records: vec![],
        };
        // Pre-plug modules that are fixed in a slot.
        if let Some(dap) = gsd.dap(dap_id) {
            for r in &dap.useable_modules {
                for &s in r.fixed_in_slots.iter().chain(r.used_in_slots.iter()) {
                    if !e.slots.iter().any(|x| x.slot == s) {
                        e.slots.push(SlotEntry { slot: s, module_id: r.target.clone(), subslots: default_subslots(gsd, &r.target) });
                    }
                }
            }
            e.slots.sort_by_key(|s| s.slot);
        }
        e
    }

    pub fn cycle_time_ms(&self) -> f64 {
        (self.send_clock_factor as u64 * self.reduction_ratio as u64 * BASE_CLOCK_NS) as f64 / 1e6
    }

    /// Module id in a slot (the DAP id for the DAP slot).
    pub fn module_in(&self, gsd: &GsdFile, slot: u16) -> Option<String> {
        let dap = gsd.dap(&self.dap_id)?;
        if slot == dap.fixed_in_slot {
            return Some(dap.id.clone());
        }
        self.slots.iter().find(|s| s.slot == slot).map(|s| s.module_id.clone())
    }

    /// Plug a module into a slot (None = empty it), with its default submodules.
    pub fn plug_module(&mut self, gsd: &GsdFile, slot: u16, module_id: Option<&str>) {
        self.slots.retain(|s| s.slot != slot);
        if let Some(m) = module_id {
            self.slots.push(SlotEntry { slot, module_id: m.into(), subslots: default_subslots(gsd, m) });
            self.slots.sort_by_key(|s| s.slot);
        }
        self.prune_records(gsd);
    }

    /// Choose the submodule of a selectable subslot (None = leave it empty). Parameter
    /// edits of the submodule it replaces are dropped.
    pub fn plug_submodule(&mut self, slot: u16, subslot: u16, submodule_id: Option<&str>) {
        let Some(e) = self.slots.iter_mut().find(|s| s.slot == slot) else { return };
        e.subslots.retain(|s| s.subslot != subslot);
        if let Some(id) = submodule_id {
            e.subslots.push(SubslotEntry { subslot, submodule_id: id.into() });
            e.subslots.sort_by_key(|s| s.subslot);
        }
        self.records.retain(|o| !(o.slot == slot && o.subslot == subslot));
    }

    /// Submodule chosen for a selectable subslot.
    pub fn submodule_in(&self, slot: u16, subslot: u16) -> Option<&str> {
        let e = self.slots.iter().find(|s| s.slot == slot)?;
        e.subslots.iter().find(|s| s.subslot == subslot).map(|s| s.submodule_id.as_str())
    }

    /// Submodules of a plugged module: the fixed ones plus the chosen ones, by subslot.
    pub fn slot_submodules(&self, gsd: &GsdFile, e: &SlotEntry) -> Vec<SubmoduleDef> {
        let Some(m) = gsd.module(&e.module_id) else { return vec![] };
        let mut subs = m.submodules.clone();
        for c in &e.subslots {
            // Only submodules the module allows in that subslot, and not over a fixed one.
            if !m.allowed_in(c.subslot).contains(&c.submodule_id.as_str()) || subs.iter().any(|s| s.subslot == c.subslot) {
                continue;
            }
            if let Some(def) = gsd.submodule(&c.submodule_id) {
                let mut d = def.clone();
                d.subslot = c.subslot;
                subs.push(d);
            }
        }
        subs.sort_by_key(|s| s.subslot);
        subs
    }

    /// All plugged submodules with their GSDML definitions: (slot, module id, submodule).
    pub fn submodules(&self, gsd: &GsdFile) -> Vec<(u16, String, SubmoduleDef)> {
        let mut out = Vec::new();
        let Some(dap) = gsd.dap(&self.dap_id) else { return out };
        for s in &dap.submodules {
            out.push((dap.fixed_in_slot, dap.id.clone(), s.clone()));
        }
        let mut slots = self.slots.clone();
        slots.sort_by_key(|s| s.slot);
        for e in slots.iter().filter(|e| e.slot != dap.fixed_in_slot) {
            for s in self.slot_submodules(gsd, e) {
                out.push((e.slot, e.module_id.clone(), s));
            }
        }
        out
    }

    /// Effective content of a record: the user's override if valid, else the GSDML default.
    pub fn record_data(&self, slot: u16, module_id: &str, subslot: u16, rec: &ParamRecord) -> Vec<u8> {
        self.override_for(slot, module_id, subslot, rec.index)
            .filter(|o| o.data.len() == rec.length)
            .map(|o| o.data.clone())
            .unwrap_or_else(|| rec.default_bytes())
    }

    fn override_for(&self, slot: u16, module_id: &str, subslot: u16, index: u16) -> Option<&RecordOverride> {
        self.records
            .iter()
            .find(|o| o.slot == slot && o.subslot == subslot && o.index == index && o.module_id == module_id)
    }

    /// Store record content; an override equal to the default is removed.
    pub fn set_record_data(&mut self, slot: u16, module_id: &str, subslot: u16, rec: &ParamRecord, data: Vec<u8>) {
        self.records
            .retain(|o| !(o.slot == slot && o.subslot == subslot && o.index == rec.index));
        if data != rec.default_bytes() {
            self.records.push(RecordOverride { slot, subslot, index: rec.index, module_id: module_id.into(), data });
        }
    }

    /// Drop overrides that no longer match the plugged module of their slot.
    pub fn prune_records(&mut self, gsd: &GsdFile) {
        let keep: Vec<bool> =
            self.records.iter().map(|o| self.module_in(gsd, o.slot).as_deref() == Some(o.module_id.as_str())).collect();
        let mut it = keep.into_iter();
        self.records.retain(|_| it.next().unwrap_or(false));
    }

    pub fn is_record_modified(&self, slot: u16, module_id: &str, subslot: u16, index: u16) -> bool {
        self.override_for(slot, module_id, subslot, index).is_some()
    }
}

/// A submodule with resolved data lengths and records.
#[derive(Debug, Clone)]
pub struct SubslotCfg {
    pub subslot: u16,
    pub api: u32,
    pub ident: u32,
    pub name: String,
    pub inputs: Vec<DataItem>,
    pub outputs: Vec<DataItem>,
    pub input_len: usize,
    pub output_len: usize,
    /// Parameter records to write at startup: (index, data).
    pub records: Vec<(u16, Vec<u8>)>,
}

impl SubslotCfg {
    fn from_def(d: &SubmoduleDef, e: &DeviceEntry, slot: u16, module_id: &str) -> Self {
        SubslotCfg {
            subslot: d.subslot,
            api: d.api,
            ident: d.ident,
            name: d.name.clone(),
            inputs: d.inputs.clone(),
            outputs: d.outputs.clone(),
            input_len: d.input_len(),
            output_len: d.output_len(),
            records: d.records.iter().map(|r| (r.index, e.record_data(slot, module_id, d.subslot, r))).collect(),
        }
    }
    /// Submodule type for SubmoduleProperties: 0 none, 1 input, 2 output, 3 both.
    pub fn io_type(&self) -> u16 {
        match (self.input_len > 0, self.output_len > 0) {
            (false, false) => 0,
            (true, false) => 1,
            (false, true) => 2,
            (true, true) => 3,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SlotCfg {
    pub slot: u16,
    pub module_ident: u32,
    pub name: String,
    pub subslots: Vec<SubslotCfg>,
}

/// Fully resolved configuration of one IO device.
#[derive(Debug, Clone)]
pub struct DeviceConfig {
    pub station_name: String,
    pub ip: Ipv4Addr,
    pub netmask: Ipv4Addr,
    pub gateway: Ipv4Addr,
    pub vendor_id: u16,
    pub device_id: u16,
    pub type_name: String,
    pub send_clock_factor: u16,
    pub reduction_ratio: u16,
    pub watchdog_factor: u16,
    pub rt_class: u8,
    pub slots: Vec<SlotCfg>,
}

impl DeviceConfig {
    pub fn resolve(e: &DeviceEntry, catalog: &[GsdFile]) -> Result<DeviceConfig> {
        let gsd = catalog
            .iter()
            .find(|g| g.file_name == e.gsd)
            .ok_or_else(|| anyhow!("GSDML file '{}' is not loaded", e.gsd))?;
        let dap = gsd.dap(&e.dap_id).ok_or_else(|| anyhow!("DAP '{}' not found in {}", e.dap_id, e.gsd))?;
        let mut slots = vec![SlotCfg {
            slot: dap.fixed_in_slot,
            module_ident: dap.module_ident,
            name: dap.name.clone(),
            subslots: dap.submodules.iter().map(|d| SubslotCfg::from_def(d, e, dap.fixed_in_slot, &dap.id)).collect(),
        }];
        let mut entries = e.slots.clone();
        entries.sort_by_key(|s| s.slot);
        for s in &entries {
            if s.slot == dap.fixed_in_slot {
                continue;
            }
            let m = gsd
                .module(&s.module_id)
                .ok_or_else(|| anyhow!("module '{}' (slot {}) not found in {}", s.module_id, s.slot, e.gsd))?;
            slots.push(SlotCfg {
                slot: s.slot,
                module_ident: m.module_ident,
                name: m.name.clone(),
                subslots: {
                    let subs = e.slot_submodules(gsd, s);
                    if let Some(f) = subs.iter().find(|d| d.profisafe) {
                        bail!("slot {} subslot {}: {} is a PROFIsafe submodule, which is not supported", s.slot, f.subslot, f.name);
                    }
                    subs.iter().map(|d| SubslotCfg::from_def(d, e, s.slot, &m.id)).collect()
                },
            });
        }
        Ok(DeviceConfig {
            station_name: e.station_name.clone(),
            ip: e.ip,
            netmask: e.netmask,
            gateway: e.gateway,
            vendor_id: gsd.vendor_id,
            device_id: gsd.device_id,
            type_name: dap.name.clone(),
            send_clock_factor: e.send_clock_factor.max(1),
            reduction_ratio: e.reduction_ratio.max(1),
            watchdog_factor: e.watchdog_factor.max(3),
            rt_class: e.rt_class,
            slots,
        })
    }

    pub fn cycle_ns(&self) -> u64 {
        self.send_clock_factor as u64 * self.reduction_ratio as u64 * BASE_CLOCK_NS
    }

    pub fn subslots(&self) -> impl Iterator<Item = (&SlotCfg, &SubslotCfg)> {
        self.slots.iter().flat_map(|s| s.subslots.iter().map(move |ss| (s, ss)))
    }

    pub fn find(&self, slot: u16, subslot: u16) -> Option<&SubslotCfg> {
        self.slots.iter().find(|s| s.slot == slot)?.subslots.iter().find(|s| s.subslot == subslot)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DataObj {
    pub api: u32,
    pub slot: u16,
    pub subslot: u16,
    pub offset: usize,
    /// Data length (excluding the trailing IOPS byte).
    pub len: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IocsObj {
    pub api: u32,
    pub slot: u16,
    pub subslot: u16,
    pub offset: usize,
}

/// Layout of one direction's C_SDU.
#[derive(Debug, Clone, Default)]
pub struct CrLayout {
    pub data_length: usize,
    pub objects: Vec<DataObj>,
    pub iocs: Vec<IocsObj>,
}

impl CrLayout {
    pub fn object(&self, slot: u16, subslot: u16) -> Option<&DataObj> {
        self.objects.iter().find(|o| o.slot == slot && o.subslot == subslot)
    }
}

/// Input = device -> controller, output = controller -> device.
#[derive(Debug, Clone, Default)]
pub struct IoLayout {
    pub input: CrLayout,
    pub output: CrLayout,
}

impl IoLayout {
    pub fn compute(cfg: &DeviceConfig) -> Result<IoLayout> {
        let mut input = CrLayout::default();
        let mut output = CrLayout::default();
        let mut off = 0;
        // Input CR: input data (and data-less submodules), then IOCS for outputs.
        for (s, ss) in cfg.subslots() {
            if ss.input_len > 0 || ss.output_len == 0 {
                input.objects.push(DataObj { api: ss.api, slot: s.slot, subslot: ss.subslot, offset: off, len: ss.input_len });
                off += ss.input_len + 1;
            }
        }
        for (s, ss) in cfg.subslots() {
            if ss.output_len > 0 {
                input.iocs.push(IocsObj { api: ss.api, slot: s.slot, subslot: ss.subslot, offset: off });
                off += 1;
            }
        }
        input.data_length = off.max(MIN_CSDU);

        off = 0;
        for (s, ss) in cfg.subslots() {
            if ss.output_len > 0 {
                output.objects.push(DataObj { api: ss.api, slot: s.slot, subslot: ss.subslot, offset: off, len: ss.output_len });
                off += ss.output_len + 1;
            }
        }
        for o in &input.objects {
            output.iocs.push(IocsObj { api: o.api, slot: o.slot, subslot: o.subslot, offset: off });
            off += 1;
        }
        output.data_length = off.max(MIN_CSDU);

        if input.data_length > MAX_CSDU || output.data_length > MAX_CSDU {
            return Err(anyhow!(
                "cyclic data too large (in {} / out {} bytes, max {MAX_CSDU})",
                input.data_length,
                output.data_length
            ));
        }
        Ok(IoLayout { input, output })
    }
}
