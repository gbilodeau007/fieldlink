//! Alarms view: active channel diagnoses, alarm history and (in simulation)
//! a form to make a simulated device raise alarms.

use super::App;
use eframe::egui::{self, Color32, RichText};
use fieldlink_core::blocks::{self, ChannelDiag};
use fieldlink_core::controller::{alarms_csv, AlarmEntry, DeviceRt};
use fieldlink_core::sim::SimAlarm;
use fieldlink_core::value;
use std::sync::Arc;

const RED: Color32 = Color32::from_rgb(220, 70, 60);
const AMBER: Color32 = Color32::from_rgb(210, 150, 0);
const GREEN: Color32 = Color32::from_rgb(40, 170, 60);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SimKind {
    DiagAppears,
    DiagDisappears,
    Process,
}

pub(super) struct SimAlarmForm {
    sub: usize,
    kind: SimKind,
    channel: u16,
    error_type: u16,
    high: bool,
    data: String,
}

impl Default for SimAlarmForm {
    fn default() -> Self {
        SimAlarmForm { sub: 0, kind: SimKind::DiagAppears, channel: 0, error_type: 0x0006, high: false, data: "01 02".into() }
    }
}

const ERROR_TYPES: [u16; 12] = [0x0001, 0x0002, 0x0003, 0x0004, 0x0005, 0x0006, 0x0007, 0x0008, 0x0009, 0x0011, 0x0013, 0x001A];

/// Most alarms kept in the IDE's history; the oldest are dropped first.
const MAX_LOG: usize = 10_000;

/// Alarm history kept by the IDE across online sessions (the controller's own
/// history ends when it stops).
#[derive(Default)]
pub(super) struct AlarmLog {
    /// Oldest first.
    entries: Vec<AlarmEntry>,
    /// Last id given to an entry.
    last_id: u64,
    /// Current (or last) online session, 1-based.
    session: u32,
    /// Last controller alarm id copied in this session.
    taken: u64,
    /// Last entry id shown in the Alarms tab.
    seen: u64,
}

impl App {
    /// Number of alarms not yet seen in the Alarms tab.
    pub(super) fn unseen_alarms(&self) -> u64 {
        self.alarm_log.last_id - self.alarm_log.seen
    }

    /// Replace the history (project opened or new). Numbering continues after it.
    pub(super) fn alarms_load(&mut self, entries: Vec<AlarmEntry>) {
        let last_id = entries.iter().map(|e| e.id).max().unwrap_or(0);
        let session = entries.iter().map(|e| e.session).max().unwrap_or(0);
        self.alarm_log = AlarmLog { entries, last_id, session, taken: 0, seen: last_id };
    }

    pub(super) fn alarm_entries(&self) -> &[AlarmEntry] {
        &self.alarm_log.entries
    }

    /// A new controller starts counting its alarms from 1.
    pub(super) fn alarms_go_online(&mut self) {
        self.alarm_log.session += 1;
        self.alarm_log.taken = 0;
    }

    /// Copy alarms the controller received since the last call into the history.
    pub(super) fn pull_alarms(&mut self) {
        let Some(o) = &self.online else { return };
        let new = o.ctrl.alarms_since(self.alarm_log.taken);
        if new.is_empty() {
            return;
        }
        let devs = o.ctrl.devices();
        // The history is saved with the project.
        self.dirty = true;
        let log = &mut self.alarm_log;
        for a in new {
            log.taken = a.id;
            log.last_id += 1;
            let dev = &devs[a.device];
            log.entries.push(a.to_entry(log.last_id, log.session, dev.cfg.station_name.clone(), module_name(dev, a.alarm.slot)));
        }
        if log.entries.len() > MAX_LOG {
            let drop = log.entries.len() - MAX_LOG;
            log.entries.drain(..drop);
        }
    }

    pub(super) fn device_has_diag(&self, i: usize) -> bool {
        self.online
            .as_ref()
            .and_then(|o| o.ctrl.devices().get(i))
            .map(|d| !d.active_diagnoses().is_empty())
            .unwrap_or(false)
    }

    pub(super) fn alarms_tab(&mut self, ui: &mut egui::Ui) {
        self.pull_alarms();
        self.alarm_log.seen = self.alarm_log.last_id;
        let ctrl = self.online.as_ref().map(|o| o.ctrl.clone());
        let is_sim = self.online.as_ref().is_some_and(|o| !o.sims.is_empty());
        let devs: Vec<Arc<DeviceRt>> = ctrl.as_ref().map(|c| c.devices().to_vec()).unwrap_or_default();
        // Filter by name: the history outlives the controller's device list.
        let only: Option<String> = self
            .alarm_only_selected
            .then_some(self.selected)
            .flatten()
            .and_then(|i| self.project.devices.get(i))
            .map(|d| d.station_name.clone());
        let shown = |station: &str| only.as_deref().is_none_or(|o| o == station);

        let mut export = false;
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.alarm_only_selected, "Only the selected device");
            export = ui
                .button("Export CSV…")
                .on_hover_text("Save the alarm history shown below (oldest first)")
                .clicked();
            if ui.button("Clear history").on_hover_text("Active diagnoses are kept").clicked() {
                if !self.alarm_log.entries.is_empty() {
                    self.alarm_log.entries.clear();
                    self.dirty = true;
                }
                if let Some(c) = &ctrl {
                    c.clear_alarms();
                }
            }
            if ctrl.is_none() {
                ui.label(RichText::new("Offline: showing the alarms received so far. Go online to receive new ones.").weak());
            }
        });
        ui.separator();
        if export {
            let entries: Vec<AlarmEntry> = self.alarm_log.entries.iter().filter(|a| shown(&a.station)).cloned().collect();
            self.export_alarms(&entries);
        }

        egui::ScrollArea::vertical().id_salt("alarms").auto_shrink([false; 2]).show(ui, |ui| {
            // ---- active diagnoses (only known while online)
            if ctrl.is_some() {
                let active: Vec<(usize, fieldlink_core::controller::ActiveDiag)> = devs
                    .iter()
                    .filter(|d| shown(&d.cfg.station_name))
                    .flat_map(|d| d.active_diagnoses().into_iter().map(move |a| (d.index, a)))
                    .collect();
                ui.horizontal(|ui| {
                    ui.heading("Active diagnoses");
                    if active.is_empty() {
                        ui.label(RichText::new("none").color(GREEN));
                    } else {
                        ui.label(RichText::new(active.len().to_string()).color(RED).strong());
                    }
                });
                if !active.is_empty() {
                    egui::Grid::new("diag").striped(true).num_columns(7).spacing([16.0, 4.0]).show(ui, |ui| {
                        for h in ["Device", "Slot / subslot", "Module", "Channel", "Error", "Kind", "Since"] {
                            ui.strong(h);
                        }
                        ui.end_row();
                        for (i, a) in &active {
                            let dev = &devs[*i];
                            ui.label(&dev.cfg.station_name);
                            ui.label(format!("{} / 0x{:04X}", a.slot, a.subslot));
                            ui.label(module_name(dev, a.slot));
                            ui.label(a.diag.channel_text());
                            ui.label(RichText::new(blocks::channel_error_text(a.diag.error_type)).color(RED).strong());
                            ui.label(maintenance_text(&a.diag));
                            ui.label(format!("{:.3} s", a.since));
                            ui.end_row();
                        }
                    });
                }
                ui.add_space(10.0);
            }

            // ---- history
            let history: Vec<&AlarmEntry> = self.alarm_log.entries.iter().filter(|a| shown(&a.station)).rev().collect();
            ui.horizontal(|ui| {
                ui.heading("Alarm history");
                ui.label(RichText::new(format!("{} (newest first)", history.len())).weak());
            });
            if history.is_empty() {
                ui.label(RichText::new("No alarms received.").weak());
            } else {
                let current = self.alarm_log.session;
                egui::Grid::new("hist").striped(true).num_columns(7).spacing([16.0, 4.0]).show(ui, |ui| {
                    for h in ["#", "Time", "Device", "Priority", "Type", "Slot / subslot", "Details"] {
                        ui.strong(h);
                    }
                    ui.end_row();
                    for a in &history {
                        let n = &a.alarm;
                        ui.label(a.id.to_string());
                        let time = RichText::new(value::local_time_text(a.wall, "%H:%M:%S%.3f"));
                        let time = if a.session == current && ctrl.is_some() { time } else { time.weak() };
                        ui.label(time).on_hover_text(format!(
                            "{}\nonline session {}, {:.3} s after going online",
                            value::local_time_text(a.wall, "%Y-%m-%d %H:%M:%S%.3f"),
                            a.session,
                            a.t
                        ));
                        ui.label(&a.station);
                        ui.label(if n.high { RichText::new("high").color(AMBER) } else { RichText::new("low") });
                        ui.label(RichText::new(blocks::alarm_type_text(n.alarm_type)).color(type_color(n.alarm_type)))
                            .on_hover_text(format!("alarm type 0x{:04X}", n.alarm_type));
                        ui.label(format!("{} / 0x{:04X}", n.slot, n.subslot)).on_hover_text(format!(
                            "{}\nmodule ident 0x{:08X}\nsubmodule ident 0x{:08X}\nspecifier 0x{:04X}",
                            a.module, n.module_ident, n.submodule_ident, n.specifier
                        ));
                        ui.label(n.details());
                        ui.end_row();
                    }
                });
            }

            // ---- simulation
            if is_sim {
                ui.add_space(10.0);
                ui.separator();
                self.sim_alarm_form(ui, &devs);
            }
        });
    }

    fn export_alarms(&mut self, entries: &[AlarmEntry]) {
        if entries.is_empty() {
            self.msg("no alarms to export");
            return;
        }
        let Some(path) = rfd::FileDialog::new().add_filter("CSV", &["csv"]).set_file_name("alarms.csv").save_file() else {
            return;
        };
        match std::fs::write(&path, alarms_csv(entries)) {
            Ok(()) => self.msg(format!("{} alarm(s) exported to {}", entries.len(), path.display())),
            Err(e) => self.msg(format!("cannot write {}: {e}", path.display())),
        }
    }

    fn sim_alarm_form(&mut self, ui: &mut egui::Ui, devs: &[Arc<DeviceRt>]) {
        ui.heading("Simulate an alarm");
        let Some(i) = self.selected.filter(|i| *i < devs.len()) else {
            ui.label("Select a device in the project list.");
            return;
        };
        let dev = &devs[i];
        let subs: Vec<(u16, u16, String)> = dev
            .cfg
            .slots
            .iter()
            .filter(|s| s.slot != 0)
            .flat_map(|s| s.subslots.iter().map(move |ss| (s.slot, ss.subslot, s.name.clone())))
            .collect();
        if subs.is_empty() {
            ui.label("The selected device has no modules plugged.");
            return;
        }
        let f = &mut self.sim_form;
        f.sub = f.sub.min(subs.len() - 1);
        let mut send = false;
        egui::Grid::new("simalarm").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
            ui.label("Device");
            ui.label(&dev.cfg.station_name);
            ui.end_row();
            ui.label("Submodule");
            let (s, ss, name) = &subs[f.sub];
            egui::ComboBox::from_id_salt("simsub").selected_text(format!("slot {s} / {ss}: {name}")).width(260.0).show_ui(ui, |ui| {
                for (k, (s, ss, name)) in subs.iter().enumerate() {
                    ui.selectable_value(&mut f.sub, k, format!("slot {s} / {ss}: {name}"));
                }
            });
            ui.end_row();
            ui.label("Alarm");
            ui.horizontal(|ui| {
                ui.radio_value(&mut f.kind, SimKind::DiagAppears, "Diagnosis appears");
                ui.radio_value(&mut f.kind, SimKind::DiagDisappears, "Diagnosis disappears");
                ui.radio_value(&mut f.kind, SimKind::Process, "Process alarm");
            });
            ui.end_row();
            if f.kind == SimKind::Process {
                ui.label("Data (hex)");
                ui.text_edit_singleline(&mut f.data);
                ui.end_row();
            } else {
                ui.label("Channel");
                ui.add(egui::DragValue::new(&mut f.channel).range(0..=0x8000));
                ui.end_row();
                ui.label("Error");
                egui::ComboBox::from_id_salt("simerr").selected_text(blocks::channel_error_text(f.error_type)).show_ui(ui, |ui| {
                    for t in ERROR_TYPES {
                        ui.selectable_value(&mut f.error_type, t, blocks::channel_error_text(t));
                    }
                });
                ui.end_row();
            }
            ui.label("Priority");
            ui.checkbox(&mut f.high, "high");
            ui.end_row();
            ui.label("");
            send = ui.button("Send alarm").clicked();
            ui.end_row();
        });
        if send {
            let (slot, subslot, _) = subs[f.sub];
            let mut a = SimAlarm { high: f.high, alarm_type: 0x0002, slot, subslot, channel_diag: None, manufacturer_data: None };
            match f.kind {
                SimKind::DiagAppears => a.channel_diag = Some((f.channel, f.error_type, true)),
                SimKind::DiagDisappears => a.channel_diag = Some((f.channel, f.error_type, false)),
                SimKind::Process => match value::parse_hex(&f.data) {
                    Ok(d) => a.manufacturer_data = Some(d),
                    Err(e) => {
                        self.msg(format!("alarm data: {e}"));
                        return;
                    }
                },
            }
            let sim = self.online.as_ref().and_then(|o| o.sims.get(i)).cloned();
            match sim.map(|s| s.raise_alarm(&a)) {
                Some(Ok(())) => {}
                Some(Err(e)) => self.msg(format!("simulated alarm: {e}")),
                None => self.msg("no simulated device for this entry"),
            }
        }
    }
}

fn module_name(dev: &DeviceRt, slot: u16) -> String {
    dev.cfg.slots.iter().find(|s| s.slot == slot).map(|s| s.name.clone()).unwrap_or_else(|| "?".into())
}


fn maintenance_text(d: &ChannelDiag) -> &'static str {
    match d.maintenance() {
        0 => "fault",
        1 => "maintenance required",
        2 => "maintenance demanded",
        _ => "qualified",
    }
}

fn type_color(t: u16) -> Color32 {
    match t {
        0x0001 | 0x0003 | 0x000A | 0x001F => RED,
        0x000C | 0x0004 | 0x000B => GREEN,
        0x0002 => AMBER,
        _ => Color32::GRAY,
    }
}

