//! Trend tab: pick IO values, record them in the background, chart them.

use super::App;
use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Vec2};
use fieldlink_core::controller::DeviceRt;
use fieldlink_core::gsd::DataItem;
use fieldlink_core::trend::{bit_name, SignalRef, Trend};
use fieldlink_core::value;
use std::sync::Arc;
use std::time::Duration;

const PALETTE: [Color32; 10] = [
    Color32::from_rgb(31, 119, 180),
    Color32::from_rgb(255, 127, 14),
    Color32::from_rgb(44, 160, 44),
    Color32::from_rgb(214, 39, 40),
    Color32::from_rgb(148, 103, 189),
    Color32::from_rgb(140, 86, 75),
    Color32::from_rgb(227, 119, 194),
    Color32::from_rgb(127, 127, 127),
    Color32::from_rgb(188, 189, 34),
    Color32::from_rgb(23, 190, 207),
];

const PERIODS_MS: [u64; 7] = [10, 20, 50, 100, 200, 500, 1000];
const WINDOWS_S: [f64; 7] = [5.0, 10.0, 30.0, 60.0, 300.0, 600.0, 1800.0];

/// Runtime state of the Trend tab. The signal list and the settings are
/// saved in the project (`Project::trend`); the recorder follows them.
pub(super) struct TrendView {
    pub rec: Trend,
    /// Visible time span (the project's window, changed by wheel zoom while paused).
    window: f64,
    /// End of the visible time range while paused (live: now).
    view_end: f64,
    hidden: Vec<SignalRef>,
}

impl Default for TrendView {
    fn default() -> Self {
        TrendView { rec: Trend::new(), window: 30.0, view_end: 0.0, hidden: vec![] }
    }
}

/// What one series needs for drawing (copied out of the recorder's lock).
struct Drawn {
    label: String,
    color: Color32,
    digital: bool,
    points: Vec<(f64, f64)>,
    cursor_value: Option<f64>,
    sig: SignalRef,
    visible: bool,
}

impl App {
    /// Build the recorder's signals from the project's saved list and start sampling.
    /// Data recorded earlier for the same signals is kept.
    pub(super) fn trend_go_online(&mut self) {
        let Some(o) = &self.online else { return };
        let ctrl = o.ctrl.clone();
        let devs = ctrl.devices().to_vec();
        let cfgs: Vec<_> = devs.iter().map(|d| &d.cfg).collect();
        let mut wanted = Vec::new();
        let mut missing = Vec::new();
        for s in &self.project.trend.signals {
            match SignalRef::resolve(s, &cfgs) {
                Some(r) => wanted.push((r, s.hidden)),
                None => missing.push(s.clone()),
            }
        }
        self.trend.rec.retain(|r| wanted.iter().any(|(w, _)| w == r));
        self.trend.hidden.clear();
        for (r, hidden) in wanted {
            let label = r.label(&devs[r.device].cfg.station_name);
            if hidden {
                self.trend.hidden.push(r.clone());
            }
            self.trend.rec.add(label, r);
        }
        for s in &missing {
            let bit = s.bit.map(|b| format!(" bit {b}")).unwrap_or_default();
            ctrl.log(format!(
                "trend: '{}' slot {}/{} {}{bit} is no longer in the configuration, removed from the trend",
                s.device, s.slot, s.subslot, s.item
            ));
        }
        if !missing.is_empty() {
            self.project.trend.signals.retain(|s| !missing.iter().any(|m| m.same(s)));
            self.dirty = true;
        }
        self.trend.rec.set_period(Duration::from_millis(self.project.trend.period_ms));
        self.trend.rec.attach(ctrl);
    }

    pub(super) fn trend_tab(&mut self, ui: &mut egui::Ui) {
        self.trend_toolbar(ui);
        ui.separator();
        egui::Panel::left("trend_signals").resizable(true).default_size(260.0).min_size(160.0).show(ui, |ui| {
            self.signal_picker(ui);
        });
        egui::CentralPanel::default().show(ui, |ui| self.chart_and_legend(ui));
    }

    fn trend_toolbar(&mut self, ui: &mut egui::Ui) {
        let rec = &self.trend.rec;
        let mut export = false;
        ui.horizontal_wrapped(|ui| {
            let paused = rec.paused();
            let label = if paused { "▶ Run" } else { "⏸ Pause" };
            if ui.button(label).on_hover_text("Pause stops recording and lets you pan (drag) and zoom (wheel) the chart").clicked() {
                rec.set_paused(!paused);
                self.trend.view_end = rec.span().map(|s| s.1).unwrap_or(0.0);
            }
            if ui.button("Clear").on_hover_text("Delete recorded samples, keep the signals").clicked() {
                rec.clear_data();
            }
            export = ui.button("Export CSV…").clicked();
            ui.separator();
            let st = &mut self.project.trend;
            let before = st.clone();
            ui.label("Sample every");
            egui::ComboBox::from_id_salt("trend_period").selected_text(format!("{} ms", st.period_ms)).width(70.0).show_ui(ui, |ui| {
                for p in PERIODS_MS {
                    if ui.selectable_value(&mut st.period_ms, p, format!("{p} ms")).clicked() {
                        rec.set_period(Duration::from_millis(p));
                    }
                }
            });
            ui.label("Show");
            egui::ComboBox::from_id_salt("trend_window").selected_text(window_text(self.trend.window)).width(70.0).show_ui(ui, |ui| {
                for w in WINDOWS_S {
                    if ui.selectable_label(self.trend.window == w, window_text(w)).clicked() {
                        self.trend.window = w;
                        st.window_s = w;
                    }
                }
            });
            ui.separator();
            ui.checkbox(&mut st.stacked, "Stacked").on_hover_text("Each signal in its own lane with its own scale");
            if !st.stacked {
                ui.checkbox(&mut st.auto_y, "Auto scale");
                if !st.auto_y {
                    ui.label("min");
                    ui.add(egui::DragValue::new(&mut st.y_min).speed(0.1));
                    ui.label("max");
                    ui.add(egui::DragValue::new(&mut st.y_max).speed(0.1));
                }
            }
            if *st != before {
                self.dirty = true;
            }
        });
        if export {
            self.export_trend();
        }
    }

    fn export_trend(&mut self) {
        let Some(path) = rfd::FileDialog::new().add_filter("CSV", &["csv"]).set_file_name("trend.csv").save_file() else {
            return;
        };
        let csv = self.trend.rec.to_csv();
        match std::fs::write(&path, csv) {
            Ok(()) => self.msg(format!("trend exported to {}", path.display())),
            Err(e) => self.msg(format!("cannot write {}: {e}", path.display())),
        }
    }

    fn signal_picker(&mut self, ui: &mut egui::Ui) {
        ui.strong("Signals");
        let Some(o) = &self.online else {
            let saved = &self.project.trend.signals;
            if saved.is_empty() {
                ui.label(RichText::new("Go online to pick signals.").weak());
            } else {
                ui.label(RichText::new(format!("{} saved signal(s), recorded when you go online:", saved.len())).weak());
                for s in saved {
                    let bit = s.bit.map(|b| format!(" bit {b}")).unwrap_or_default();
                    let dir = if s.output { " (out)" } else { "" };
                    ui.label(format!("{}/{}.{} {}{bit}{dir}", s.device, s.slot, s.subslot, s.item));
                }
            }
            return;
        };
        let devs: Vec<Arc<DeviceRt>> = o.ctrl.devices().to_vec();
        if ui.small_button("Remove all").clicked() {
            self.trend.rec.remove_all();
            self.trend.hidden.clear();
            if !self.project.trend.signals.is_empty() {
                self.project.trend.signals.clear();
                self.dirty = true;
            }
        }
        egui::ScrollArea::vertical().id_salt("trend_pick").auto_shrink([false; 2]).show(ui, |ui| {
            for dev in &devs {
                egui::CollapsingHeader::new(&dev.cfg.station_name)
                    .id_salt(("tdev", dev.index))
                    .default_open(Some(dev.index) == self.selected || devs.len() == 1)
                    .show(ui, |ui| {
                        for slot in &dev.cfg.slots {
                            for ss in &slot.subslots {
                                if ss.inputs.is_empty() && ss.outputs.is_empty() {
                                    continue;
                                }
                                let name = if ss.name.is_empty() { &slot.name } else { &ss.name };
                                egui::CollapsingHeader::new(format!("{} / {}: {name}", slot.slot, ss.subslot))
                                    .id_salt(("tss", dev.index, slot.slot, ss.subslot))
                                    .show(ui, |ui| {
                                        for (output, items) in [(false, &ss.inputs), (true, &ss.outputs)] {
                                            if items.is_empty() {
                                                continue;
                                            }
                                            ui.label(RichText::new(if output { "Outputs" } else { "Inputs" }).weak());
                                            let mut off = 0;
                                            for item in items {
                                                let base = SignalRef {
                                                    device: dev.index,
                                                    slot: slot.slot,
                                                    subslot: ss.subslot,
                                                    output,
                                                    offset: off,
                                                    item: item.clone(),
                                                    bit: None,
                                                };
                                                off += item.length;
                                                if !value::is_numeric(item) {
                                                    continue;
                                                }
                                                self.signal_checkbox(ui, &item.name, base.clone());
                                                for bit in trendable_bits(item) {
                                                    let bn = bit_name(item, bit);
                                                    let s = SignalRef { bit: Some(bit), ..base.clone() };
                                                    ui.indent(("tb", bit), |ui| {
                                                        self.signal_checkbox(ui, &bn, s);
                                                    });
                                                }
                                            }
                                        }
                                    });
                            }
                        }
                    });
            }
        });
    }

    fn signal_checkbox(&mut self, ui: &mut egui::Ui, text: &str, sig: SignalRef) {
        let mut on = self.trend.rec.contains(&sig);
        if ui.checkbox(&mut on, text).changed() {
            if on {
                self.add_signal(sig);
            } else {
                self.remove_signal(&sig);
            }
        }
    }

    fn chart_and_legend(&mut self, ui: &mut egui::Ui) {
        let tv = &mut self.trend;
        let st = &self.project.trend;
        let paused = tv.rec.paused();
        let n = tv.rec.with_series(|s| s.len());
        if n == 0 {
            ui.label("Tick signals on the left to start a trend.");
            return;
        }
        if !paused {
            tv.view_end = tv.rec.span().map(|s| s.1).unwrap_or_else(|| tv.rec.now()).max(tv.window);
        }
        let legend_h = 26.0 + 22.0 * n as f32;
        let size = Vec2::new(ui.available_width(), (ui.available_height() - legend_h).max(160.0));
        let (resp, painter) = ui.allocate_painter(size, Sense::click_and_drag());
        let full = resp.rect;
        let plot = Rect::from_min_max(full.min + Vec2::new(58.0, 8.0), full.max - Vec2::new(10.0, 24.0));

        // Pointer over the plot (also while dragging).
        let pointer = ui.ctx().pointer_hover_pos().filter(|p| plot.contains(*p));
        // Pan / zoom while paused.
        if paused {
            if resp.dragged() {
                tv.view_end -= resp.drag_delta().x as f64 / plot.width() as f64 * tv.window;
            }
            if pointer.is_some() {
                let scroll = ui.input(|i| i.smooth_scroll_delta.y);
                if scroll != 0.0 {
                    tv.window = (tv.window * (1.0 - scroll as f64 / 400.0)).clamp(0.05, 7200.0);
                }
            }
        }
        let t1 = tv.view_end;
        let t0 = t1 - tv.window;
        let cursor_t = pointer.map(|p| t0 + ((p.x - plot.left()) / plot.width()) as f64 * tv.window);

        let buckets = plot.width().max(1.0) as usize;
        let hidden = tv.hidden.clone();
        let series: Vec<Drawn> = tv.rec.with_series(|ss| {
            ss.iter()
                .enumerate()
                .map(|(k, s)| Drawn {
                    label: s.label.clone(),
                    color: PALETTE[k % PALETTE.len()],
                    digital: s.sig.is_digital(),
                    points: s.decimated(t0, t1, buckets),
                    cursor_value: s.value_at(cursor_t.unwrap_or(f64::INFINITY)),
                    visible: !hidden.contains(&s.sig),
                    sig: s.sig.clone(),
                })
                .collect()
        });

        let vis = ui.visuals();
        let (bg, grid, text) = (vis.extreme_bg_color, vis.widgets.noninteractive.bg_stroke.color, vis.text_color());
        painter.rect_filled(plot, 2.0, bg);
        let font = FontId::monospace(11.0);
        let x_of = |t: f64| plot.left() + ((t - t0) / tv.window) as f32 * plot.width();

        // Time grid.
        let step = nice_step(tv.window / 8.0);
        let mut t = (t0 / step).ceil() * step;
        while t <= t1 {
            let x = x_of(t);
            painter.line_segment([Pos2::new(x, plot.top()), Pos2::new(x, plot.bottom())], Stroke::new(1.0, grid));
            painter.text(Pos2::new(x, plot.bottom() + 4.0), Align2::CENTER_TOP, time_text(t, step), font.clone(), text);
            t += step;
        }

        let visible: Vec<&Drawn> = series.iter().filter(|s| s.visible).collect();
        let lanes: Vec<(Rect, Vec<&Drawn>)> = if st.stacked && !visible.is_empty() {
            let h = plot.height() / visible.len() as f32;
            visible
                .iter()
                .enumerate()
                .map(|(k, s)| {
                    let top = plot.top() + h * k as f32;
                    (Rect::from_min_max(Pos2::new(plot.left(), top + 3.0), Pos2::new(plot.right(), top + h - 3.0)), vec![*s])
                })
                .collect()
        } else {
            vec![(plot.shrink2(Vec2::new(0.0, 4.0)), visible.clone())]
        };

        for (k, (lane, ss)) in lanes.iter().enumerate() {
            let (lo, hi) = if !st.stacked && !st.auto_y {
                (st.y_min, st.y_max.max(st.y_min + 1e-9))
            } else {
                y_range(ss)
            };
            let y_of = |v: f64| lane.bottom() - ((v - lo) / (hi - lo)) as f32 * lane.height();
            if st.stacked && k > 0 {
                painter.line_segment([Pos2::new(plot.left(), lane.top() - 3.0), Pos2::new(plot.right(), lane.top() - 3.0)], Stroke::new(1.0, text.gamma_multiply(0.4)));
            }
            // Value grid.
            let ticks = if st.stacked { 2.0 } else { 6.0 };
            let ystep = nice_step((hi - lo) / ticks);
            let mut v = (lo / ystep).ceil() * ystep;
            while v <= hi + ystep * 1e-6 {
                let y = y_of(v);
                painter.line_segment([Pos2::new(plot.left(), y), Pos2::new(plot.right(), y)], Stroke::new(1.0, grid));
                let col = if st.stacked { ss[0].color } else { text };
                painter.text(Pos2::new(plot.left() - 4.0, y), Align2::RIGHT_CENTER, num_text(v, ystep), font.clone(), col);
                v += ystep;
            }
            let clip = painter.with_clip_rect(plot);
            for s in ss {
                for run in s.points.split(|p| p.1.is_nan()) {
                    let mut pts: Vec<Pos2> = Vec::with_capacity(run.len() * 2);
                    for (j, p) in run.iter().enumerate() {
                        let pos = Pos2::new(x_of(p.0), y_of(p.1));
                        if s.digital && j > 0 {
                            pts.push(Pos2::new(pos.x, pts.last().unwrap().y));
                        }
                        pts.push(pos);
                    }
                    match pts.len() {
                        0 => {}
                        1 => {
                            clip.circle_filled(pts[0], 1.5, s.color);
                        }
                        _ => {
                            clip.line(pts, Stroke::new(1.5, s.color));
                        }
                    }
                }
            }
        }
        painter.rect_stroke(plot, 2.0, Stroke::new(1.0, grid), StrokeKind::Inside);
        if let Some(ct) = cursor_t {
            let x = x_of(ct);
            painter.line_segment([Pos2::new(x, plot.top()), Pos2::new(x, plot.bottom())], Stroke::new(1.0, text.gamma_multiply(0.6)));
            painter.text(Pos2::new(x + 4.0, plot.bottom() - 2.0), Align2::LEFT_BOTTOM, time_text(ct, 0.001), font.clone(), text);
        }
        if paused {
            painter.text(plot.right_top() + Vec2::new(-6.0, 4.0), Align2::RIGHT_TOP, "PAUSED: drag to pan, wheel to zoom", font, text);
        }

        // Legend.
        let mut remove = None;
        let mut toggle = None;
        egui::Grid::new("trend_legend").num_columns(4).spacing([12.0, 2.0]).show(ui, |ui| {
            ui.label("");
            ui.strong("Signal");
            ui.strong(if cursor_t.is_some() { "At cursor" } else { "Latest" });
            ui.label("");
            ui.end_row();
            for s in &series {
                let mut on = s.visible;
                let (r, _) = ui.allocate_exact_size(Vec2::new(28.0, 14.0), Sense::hover());
                ui.painter().line_segment([r.left_center(), r.right_center()], Stroke::new(3.0, if on { s.color } else { Color32::GRAY }));
                if ui.checkbox(&mut on, &s.label).changed() {
                    toggle = Some(s.sig.clone());
                }
                let v = if cursor_t.is_some() { s.cursor_value } else { s.points.iter().rev().find(|p| !p.1.is_nan()).map(|p| p.1) };
                ui.label(RichText::new(v.map(|v| format_value(v, s.digital)).unwrap_or_else(|| "-".into())).monospace().strong());
                if ui.small_button("✕").on_hover_text("Remove from trend").clicked() {
                    remove = Some(s.sig.clone());
                }
                ui.end_row();
            }
        });
        if !paused && tv.rec.is_attached() {
            ui.ctx().request_repaint_after(Duration::from_millis(50));
        }
        if let Some(sig) = toggle {
            let hide = !tv.hidden.contains(&sig);
            if hide {
                tv.hidden.push(sig.clone());
            } else {
                tv.hidden.retain(|h| *h != sig);
            }
            if let Some(i) = self.saved_index(&sig) {
                self.project.trend.signals[i].hidden = hide;
                self.dirty = true;
            }
        }
        if let Some(sig) = remove {
            self.remove_signal(&sig);
        }
    }

    /// Name of station of a recorded signal's device.
    fn station_of(&self, sig: &SignalRef) -> Option<String> {
        match &self.online {
            Some(o) => o.ctrl.devices().get(sig.device).map(|d| d.cfg.station_name.clone()),
            None => self.project.devices.get(sig.device).map(|d| d.station_name.clone()),
        }
    }

    fn saved_index(&self, sig: &SignalRef) -> Option<usize> {
        self.project.trend.position(&sig.to_saved(&self.station_of(sig)?))
    }

    fn add_signal(&mut self, sig: SignalRef) {
        let Some(station) = self.station_of(&sig) else { return };
        self.trend.rec.add(sig.label(&station), sig.clone());
        let saved = sig.to_saved(&station);
        if self.project.trend.position(&saved).is_none() {
            self.project.trend.signals.push(saved);
            self.dirty = true;
        }
    }

    fn remove_signal(&mut self, sig: &SignalRef) {
        if let Some(i) = self.saved_index(sig) {
            self.project.trend.signals.remove(i);
            self.dirty = true;
        }
        self.trend.rec.remove(sig);
        self.trend.hidden.retain(|h| h != sig);
    }

    /// Take the view settings from the project (after open / new).
    pub(super) fn trend_load_project(&mut self) {
        self.trend.rec.remove_all();
        self.trend.hidden.clear();
        self.trend.window = self.project.trend.window_s;
        self.trend.rec.set_period(Duration::from_millis(self.project.trend.period_ms));
    }
}

/// Bits offered for trending: named bits, or every bit of a bit-field byte.
fn trendable_bits(item: &DataItem) -> Vec<u16> {
    if !item.bits.is_empty() {
        item.bits.iter().map(|b| b.bit_offset).collect()
    } else if item.use_as_bits {
        (0..(item.length * 8) as u16).collect()
    } else {
        vec![]
    }
}

fn y_range(ss: &[&Drawn]) -> (f64, f64) {
    if ss.iter().all(|s| s.digital) {
        return (-0.15, 1.15);
    }
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for s in ss {
        for p in &s.points {
            if !p.1.is_nan() {
                lo = lo.min(p.1);
                hi = hi.max(p.1);
            }
        }
    }
    if !lo.is_finite() {
        return (0.0, 1.0);
    }
    if hi - lo < 1e-9 {
        let d = if lo.abs() > 1.0 { lo.abs() * 0.05 } else { 1.0 };
        return (lo - d, hi + d);
    }
    let pad = (hi - lo) * 0.05;
    (lo - pad, hi + pad)
}

/// 1, 2 or 5 times a power of ten, close to `raw`.
fn nice_step(raw: f64) -> f64 {
    if !(raw > 0.0) || !raw.is_finite() {
        return 1.0;
    }
    let p = 10f64.powf(raw.log10().floor());
    let m = raw / p;
    p * if m < 1.5 {
        1.0
    } else if m < 3.5 {
        2.0
    } else if m < 7.5 {
        5.0
    } else {
        10.0
    }
}

fn decimals(step: f64) -> usize {
    if step >= 1.0 {
        0
    } else {
        (-step.log10().floor()) as usize
    }
}

fn num_text(v: f64, step: f64) -> String {
    let v = if v.abs() < step * 1e-6 { 0.0 } else { v };
    if v.abs() >= 1e6 {
        format!("{v:.2e}")
    } else {
        format!("{v:.*}", decimals(step))
    }
}

/// Time since recording started: "12.5 s" or "3:05" for longer windows.
fn time_text(t: f64, step: f64) -> String {
    if step >= 1.0 && t >= 60.0 {
        format!("{}:{:02}", (t / 60.0).floor() as u64, (t % 60.0).floor() as u64)
    } else {
        format!("{t:.*} s", decimals(step).min(3))
    }
}

fn window_text(w: f64) -> String {
    if w >= 60.0 {
        format!("{} min", w / 60.0)
    } else {
        format!("{w} s")
    }
}

fn format_value(v: f64, digital: bool) -> String {
    if digital || v.fract() == 0.0 {
        format!("{v}")
    } else {
        format!("{v:.4}")
    }
}
