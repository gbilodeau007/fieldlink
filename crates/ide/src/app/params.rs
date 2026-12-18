//! Parameter editor: edit the fields (`<Ref>`) of a submodule's parameter
//! records. Values are stored in the project and written at connect time, or
//! immediately with "Write to device" while the device is running.

use super::App;
use eframe::egui::{self, Color32, RichText};
use fieldlink_core::controller::DeviceState;
use fieldlink_core::gsd::{self, ParamRecord, ParamRef, SubmoduleDef};
use fieldlink_core::value;

const MODIFIED: Color32 = Color32::from_rgb(40, 120, 220);

impl App {
    pub(super) fn params_tab(&mut self, ui: &mut egui::Ui) {
        let Some(i) = self.selected.filter(|i| *i < self.project.devices.len()) else {
            ui.label("Select a device in the project.");
            return;
        };
        let Some(g) = self.gsd(&self.project.devices[i].gsd).cloned() else {
            ui.colored_label(Color32::RED, "GSDML file of this device is not loaded.");
            return;
        };
        let subs: Vec<(u16, String, SubmoduleDef)> = self.project.devices[i]
            .submodules(&g)
            .into_iter()
            .filter(|(_, _, s)| !s.records.is_empty())
            .map(|(slot, m, s)| (slot, m, s.clone()))
            .collect();
        let running = self
            .online
            .as_ref()
            .and_then(|o| o.ctrl.devices().get(i))
            .map(|d| d.state() == DeviceState::Running)
            .unwrap_or(false);

        ui.horizontal(|ui| {
            ui.heading(format!("Parameters — {}", self.project.devices[i].station_name));
            let n = self.project.devices[i].records.len();
            if n > 0 {
                ui.label(RichText::new(format!("{n} record(s) changed")).color(MODIFIED));
                if ui.button("Reset all to defaults").clicked() {
                    self.project.devices[i].records.clear();
                    self.dirty = true;
                }
            }
        });
        ui.label(
            RichText::new(if self.online.is_some() {
                "Changes are written at the next connect, or now with “Write to device” while the device is running."
            } else {
                "Changes are saved in the project and written to the device when it connects."
            })
            .small()
            .weak(),
        );
        ui.separator();
        if subs.is_empty() {
            ui.label("The plugged modules have no parameter records.");
            return;
        }

        let mut writes: Vec<(u16, u16, u16, Vec<u8>)> = vec![];
        egui::ScrollArea::vertical().id_salt("params").auto_shrink([false; 2]).show(ui, |ui| {
            for (slot, module_id, sub) in &subs {
                let title = format!("Slot {slot} / subslot {}: {}", sub.subslot, sub.name);
                egui::CollapsingHeader::new(title).id_salt(("prm", i, *slot, sub.subslot)).default_open(true).show(ui, |ui| {
                    for rec in &sub.records {
                        let entry = &mut self.project.devices[i];
                        let mut data = entry.record_data(*slot, module_id, sub.subslot, rec);
                        let modified = entry.is_record_modified(*slot, module_id, sub.subslot, rec.index);
                        let mut reset = false;
                        ui.horizontal(|ui| {
                            let name = if rec.name.is_empty() { "Record".to_string() } else { rec.name.clone() };
                            ui.label(RichText::new(format!("{name}  (index {}, {} bytes)", rec.index, rec.length)).strong());
                            if modified {
                                ui.label(RichText::new("modified").color(MODIFIED).small());
                                if ui.small_button("Reset").clicked() {
                                    reset = true;
                                }
                            }
                            if ui
                                .add_enabled(running, egui::Button::new("Write to device").small())
                                .on_disabled_hover_text("Connect the device first")
                                .clicked()
                            {
                                writes.push((*slot, sub.subslot, rec.index, data.clone()));
                            }
                        });
                        let changed = record_grid(ui, (i, *slot, sub.subslot, rec.index), rec, &mut data);
                        ui.label(RichText::new(format!("Data: {}", value::hex(&data))).monospace().small().weak());
                        ui.add_space(6.0);
                        if reset {
                            entry.set_record_data(*slot, module_id, sub.subslot, rec, rec.default_bytes());
                            self.dirty = true;
                        } else if changed {
                            entry.set_record_data(*slot, module_id, sub.subslot, rec, data);
                            self.dirty = true;
                        }
                    }
                });
            }
        });

        if let Some(o) = &self.online {
            for (slot, subslot, index, data) in writes {
                let ctrl = o.ctrl.clone();
                std::thread::spawn(move || {
                    if let Err(e) = ctrl.write_record(i, slot, subslot, index, &data) {
                        ctrl.log(format!("write failed: {e:#}"));
                    }
                });
            }
        }
    }
}

/// Edit the visible fields of one record. Returns true if `data` changed.
fn record_grid(ui: &mut egui::Ui, id: (usize, u16, u16, u16), rec: &ParamRecord, data: &mut [u8]) -> bool {
    let mut changed = false;
    let refs: Vec<&ParamRef> = rec.refs.iter().filter(|r| r.visible).collect();
    if refs.is_empty() {
        ui.label(RichText::new("No editable fields (fixed content).").small().weak());
        return false;
    }
    egui::Grid::new(("rec", id)).striped(true).num_columns(4).spacing([16.0, 4.0]).show(ui, |ui| {
        for (k, r) in refs.iter().enumerate() {
            let cur = gsd::read_ref(data, r);
            let is_default = cur == r.default();
            let name = if r.name.is_empty() { format!("byte {}", r.byte_offset) } else { r.name.clone() };
            ui.label(if is_default { RichText::new(name) } else { RichText::new(name).color(MODIFIED) });
            let mut v = cur;
            ui.add_enabled_ui(r.changeable, |ui| {
                ref_editor(ui, (id, k), r, &mut v);
            });
            ui.label(RichText::new(format!("default {}", fmt_value(r, r.default()))).small().weak());
            let hint = match r.check(v) {
                Err(e) => RichText::new(e.to_string()).small().color(Color32::from_rgb(220, 70, 60)),
                Ok(()) if !r.allowed_values.is_empty() && r.value_items.is_empty() => {
                    RichText::new(format!("allowed {}", r.allowed_values)).small().weak()
                }
                Ok(()) => RichText::new(type_hint(r)).small().weak(),
            };
            ui.label(hint);
            ui.end_row();
            if v != cur {
                gsd::write_ref(data, r, v);
                changed = true;
            }
        }
    });
    changed
}

fn ref_editor(ui: &mut egui::Ui, id: impl egui::AsIdSalt, r: &ParamRef, v: &mut f64) {
    if !r.value_items.is_empty() {
        let text = r
            .value_items
            .iter()
            .find(|i| i.value == *v)
            .map(|i| i.text.clone())
            .unwrap_or_else(|| format!("(value {})", fmt_value(r, *v)));
        egui::ComboBox::from_id_salt(id).selected_text(text).width(200.0).show_ui(ui, |ui| {
            for item in &r.value_items {
                ui.selectable_value(v, item.value, format!("{}  [{}]", item.text, fmt_value(r, item.value)));
            }
        });
    } else if r.is_bit() {
        let mut on = *v != 0.0;
        if ui.checkbox(&mut on, "").changed() {
            *v = if on { 1.0 } else { 0.0 };
        }
    } else {
        let (mut lo, mut hi) = r.type_range();
        let allowed = r.allowed_ranges();
        if !allowed.is_empty() {
            lo = allowed.iter().map(|a| a.0).fold(f64::MAX, f64::min);
            hi = allowed.iter().map(|a| a.1).fold(f64::MIN, f64::max);
        }
        let mut dv = egui::DragValue::new(v).range(lo..=hi);
        dv = if r.is_float() { dv.speed(0.01).max_decimals(6) } else { dv.speed(1.0).max_decimals(0) };
        ui.add_sized([120.0, 18.0], dv);
    }
}

fn fmt_value(r: &ParamRef, v: f64) -> String {
    if r.is_float() {
        format!("{v}")
    } else {
        format!("{}", v as i64)
    }
}

fn type_hint(r: &ParamRef) -> String {
    match r.gsd_type.as_str() {
        "Bit" => format!("bit {} of byte {}", r.bit_offset, r.byte_offset),
        "BitArea" => format!("bits {}..{} of byte {}", r.bit_offset, r.bit_offset + r.bit_length - 1, r.byte_offset),
        t => format!("{t} at byte {}", r.byte_offset),
    }
}
