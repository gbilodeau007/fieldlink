mod alarms;
mod history;
mod params;
mod trend;
mod unsaved;

use crate::library;
use eframe::egui::{self, Color32, RichText};
use fieldlink_core::config::{DeviceConfig, DeviceEntry};
use fieldlink_core::controller::{alarm_file_for, load_alarm_file, save_alarm_file, Controller, DeviceRt, DeviceState, LogLine, Network};
use fieldlink_core::dcp::{self, DcpDevice};
use fieldlink_core::gsd::{DataItem, GsdFile};
use fieldlink_core::net::memory::MemoryHub;
use fieldlink_core::net::{self as fnet, AdapterInfo, Mac, OsUdpSocket};
use fieldlink_core::rpc::RPC_PORT;
use fieldlink_core::sim::{SimConfig, SimDevice};
use fieldlink_core::{value, Project};
use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Config,
    Io,
    Network,
    Log,
    Params,
    Alarms,
    Trend,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NetChoice {
    Simulation,
    Adapter(usize),
}

struct Online {
    ctrl: Controller,
    sims: Vec<Arc<SimDevice>>,
    label: String,
}

#[derive(Default)]
struct ScanState {
    busy: bool,
    results: Vec<DcpDevice>,
    message: String,
}

#[derive(Clone, Default)]
struct DcpEdit {
    name: String,
    ip: String,
    mask: String,
    gw: String,
}

pub struct App {
    catalog: Vec<GsdFile>,
    project: Project,
    project_path: Option<PathBuf>,
    dirty: bool,
    adapters: Vec<AdapterInfo>,
    adapter_error: Option<String>,
    net_choice: NetChoice,
    online: Option<Online>,
    selected: Option<usize>,
    catalog_pick: Option<(String, String)>,
    tab: Tab,
    test_values: HashMap<(usize, u16, u16, usize), String>,
    raw_values: HashMap<(usize, u16, u16), String>,
    scan: Arc<Mutex<ScanState>>,
    dcp_edits: HashMap<Mac, DcpEdit>,
    messages: Vec<String>,
    ctrl_log: Vec<LogLine>,
    /// Number of controller log lines already copied into `ctrl_log`.
    ctrl_log_seen: usize,
    /// Action waiting for the "save changes?" answer.
    pending: Option<unsaved::Pending>,
    /// The user confirmed quitting: let the window close.
    allow_close: bool,
    ctx: egui::Context,
    recent: crate::recent::Recent,
    history: history::History,
    /// Projects handed over by later FieldLink starts (double-clicked files).
    instance: Option<(crate::instance::Inbox, crate::instance::Listener)>,
    status: String,
    show_about: bool,
    /// Alarm history kept across online sessions.
    alarm_log: alarms::AlarmLog,
    alarm_only_selected: bool,
    sim_form: alarms::SimAlarmForm,
    trend: trend::TrendView,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let mut errors = Vec::new();
        let catalog = library::load_all(&mut errors);
        let (adapters, adapter_error) = match fnet::list_adapters() {
            Ok(a) => (a, None),
            Err(e) => (vec![], Some(e.to_string())),
        };
        let mut app = App {
            catalog,
            project: Project::default(),
            project_path: None,
            dirty: false,
            adapters,
            adapter_error,
            net_choice: NetChoice::Simulation,
            online: None,
            selected: None,
            catalog_pick: None,
            tab: Tab::Config,
            test_values: HashMap::new(),
            raw_values: HashMap::new(),
            scan: Arc::new(Mutex::new(ScanState::default())),
            dcp_edits: HashMap::new(),
            messages: errors,
            ctrl_log: vec![],
            ctrl_log_seen: 0,
            pending: None,
            allow_close: false,
            ctx: cc.egui_ctx.clone(),
            recent: crate::recent::Recent::load(library::data_dir().join("recent.json")),
            history: history::History::new(&Project::default(), None),
            instance: None,
            status: "Ready".into(),
            show_about: false,
            alarm_log: alarms::AlarmLog::default(),
            alarm_only_selected: false,
            sim_form: alarms::SimAlarmForm::default(),
            trend: trend::TrendView::default(),
        };
        app.msg(format!("GSDML library: {}", library::library_dir().display()));
        app
    }

    fn msg(&mut self, m: impl Into<String>) {
        let m = m.into();
        self.status = m.clone();
        self.messages.push(m);
    }

    fn gsd(&self, file: &str) -> Option<&GsdFile> {
        self.catalog.iter().find(|g| g.file_name == file)
    }

    // ------------------------------------------------------------------ actions

    fn import_gsd(&mut self) {
        let Some(paths) = rfd::FileDialog::new().add_filter("GSDML", &["xml", "XML"]).pick_files() else { return };
        for p in paths {
            match library::import(&p) {
                Ok(g) => {
                    self.msg(format!("imported {} ({} DAPs, {} modules)", g.file_name, g.daps.len(), g.modules.len()));
                    self.catalog.retain(|x| x.file_name != g.file_name);
                    self.catalog.push(g);
                }
                Err(e) => self.msg(format!("import failed: {e}")),
            }
        }
    }

    fn new_project(&mut self) {
        if self.online.is_some() {
            return;
        }
        self.project = Project::default();
        self.alarms_load(vec![]);
        self.trend_load_project();
        self.project_path = None;
        self.selected = None;
        self.dirty = false;
        self.history_reset();
    }

    fn open_project(&mut self) {
        if self.online.is_some() {
            return;
        }
        let Some(p) = rfd::FileDialog::new().add_filter("FieldLink project", &["flproj", "json"]).pick_file() else {
            return;
        };
        self.open_project_path(p);
    }


    pub fn set_instance(&mut self, instance: Option<(crate::instance::Inbox, crate::instance::Listener)>) {
        self.instance = instance;
    }

    /// A project double-clicked while this window runs: come to the front and open it.
    fn handed_off(&mut self, ctx: &egui::Context) {
        let Some((inbox, _)) = &self.instance else { return };
        let Some(p) = inbox.lock().unwrap().drain(..).last() else { return };
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        if self.online.is_some() {
            self.msg(format!("go offline to open {}", p.display()));
        } else if self.project_path.as_deref() == Some(p.as_path()) && !self.dirty {
            self.msg(format!("{} is already open", p.display()));
        } else {
            self.request(unsaved::Pending::OpenRecent(p));
        }
    }
    /// Open a project file (also used for a file passed on the command line).
    pub fn open_project_path(&mut self, p: PathBuf) {
        if self.online.is_some() {
            return;
        }
        if !p.exists() {
            self.msg(format!("open failed: {} no longer exists; removed from the recent projects", p.display()));
            self.recent_update(|r| r.remove(&p));
            return;
        }
        match Project::load(&p) {
            Ok(pr) => {
                for d in &pr.devices {
                    if self.gsd(&d.gsd).is_none() {
                        self.msg(format!("warning: GSDML '{}' for '{}' is not in the library", d.gsd, d.station_name));
                    }
                }
                self.project = pr;
                match load_alarm_file(&alarm_file_for(&p)) {
                    Ok(alarms) => self.alarms_load(alarms),
                    Err(e) => {
                        self.alarms_load(vec![]);
                        self.msg(format!("warning: alarm history not loaded: {e:#}"));
                    }
                }
                self.trend_load_project();
                self.project_path = Some(p.clone());
                self.selected = if self.project.devices.is_empty() { None } else { Some(0) };
                self.dirty = false;
                self.history_reset();
                self.msg(format!("opened {}", p.display()));
                self.recent_update(|r| r.add(&p));
            }
            Err(e) => self.msg(format!("open failed: {e:#}")),
        }
    }

    fn save_project(&mut self, save_as: bool) {
        let path = match (&self.project_path, save_as) {
            (Some(p), false) => p.clone(),
            _ => match rfd::FileDialog::new()
                .add_filter("FieldLink project", &["flproj"])
                .set_file_name(format!("{}.flproj", self.project.name))
                .save_file()
            {
                Some(p) => p,
                None => return,
            },
        };
        let mut files: Vec<String> = self.project.devices.iter().map(|d| d.gsd.clone()).collect();
        files.sort();
        files.dedup();
        self.project.gsd_files = files;
        match self.project.save(&path) {
            Ok(()) => {
                // New alarms keep arriving while online: take them in before writing.
                self.pull_alarms();
                let alarm_path = alarm_file_for(&path);
                match save_alarm_file(&alarm_path, self.alarm_entries()) {
                    Ok(()) => {
                        let n = self.alarm_entries().len();
                        let alarms = if n == 0 { String::new() } else { format!(" and {n} alarm(s) to {}", alarm_path.display()) };
                        self.msg(format!("saved {}{alarms}", path.display()));
                        self.recent_update(|r| r.add(&path));
                        self.dirty = false;
                    }
                    Err(e) => self.msg(format!("project saved, but the alarm history was not: {e:#}")),
                }
                self.project_path = Some(path);
            }
            Err(e) => self.msg(format!("save failed: {e:#}")),
        }
    }

    fn add_device(&mut self) {
        let Some((file, dap_id)) = self.catalog_pick.clone() else { return };
        let Some(g) = self.gsd(&file) else { return };
        let n = self.project.devices.len();
        let base = g.dap(&dap_id).map(|d| d.dns_name.clone()).filter(|s| !s.is_empty()).unwrap_or_else(|| "io-device".into());
        let mut name = format!("{base}-{}", n + 1);
        while self.project.devices.iter().any(|d| d.station_name == name) {
            name.push('x');
        }
        let ip = Ipv4Addr::new(192, 168, 0, 10 + n as u8);
        let e = DeviceEntry::new(g, &dap_id, &name, ip);
        self.project.devices.push(e);
        self.selected = Some(n);
        self.tab = Tab::Config;
        self.dirty = true;
    }

    fn go_online(&mut self) {
        let mut cfgs = Vec::new();
        for e in &self.project.devices {
            match DeviceConfig::resolve(e, &self.catalog) {
                Ok(c) => cfgs.push(c),
                Err(err) => {
                    self.msg(format!("cannot go online: {err:#}"));
                    return;
                }
            }
        }
        let ctrl_name = self.project.controller_name.clone();
        let result = match self.net_choice {
            NetChoice::Simulation => {
                let hub = MemoryHub::new();
                let ip = cfgs.first().map(|c| same_subnet_host(c.ip)).unwrap_or(Ipv4Addr::new(192, 168, 0, 1));
                let mut sims = Vec::new();
                for (i, c) in cfgs.iter().enumerate() {
                    sims.push(SimDevice::spawn(
                        hub.port([0x02, 0, 0, 0, 0x10, i as u8 + 1]),
                        hub.udp_socket(SocketAddrV4::new(c.ip, RPC_PORT)),
                        SimConfig {
                            station_name: c.station_name.clone(),
                            ip: c.ip,
                            netmask: c.netmask,
                            vendor_id: c.vendor_id,
                            device_id: c.device_id,
                            type_name: c.type_name.clone(),
                            instance: 1,
                            report_instance: true,
                        },
                    ));
                }
                Controller::start(
                    Network {
                        link: hub.port([0x02, 0, 0, 0, 0, 1]),
                        udp: hub.udp_socket(SocketAddrV4::new(ip, RPC_PORT)),
                        ip,
                        station_name: ctrl_name,
                    },
                    cfgs,
                )
                .map(|ctrl| Online { ctrl, sims, label: "Simulation".into() })
            }
            NetChoice::Adapter(i) => {
                let Some(a) = self.adapters.get(i).cloned() else { return };
                let Some(ip) = a.ipv4 else {
                    self.msg("the selected adapter has no IPv4 address; configure one in Windows network settings");
                    return;
                };
                (|| {
                    let link = fnet::open_link(&a)?;
                    let udp = OsUdpSocket::bind(ip, RPC_PORT)
                        .map_err(|e| anyhow::anyhow!("cannot open UDP port {RPC_PORT} on {ip}: {e}"))?;
                    let ctrl = Controller::start(Network { link, udp: Arc::new(udp), ip, station_name: ctrl_name }, cfgs)?;
                    Ok::<_, anyhow::Error>(Online { ctrl, sims: vec![], label: a.description.clone() })
                })()
            }
        };
        match result {
            Ok(o) => {
                for d in o.ctrl.devices() {
                    if !in_subnet(d.cfg.ip, o.ctrl.ip(), d.cfg.netmask) {
                        o.ctrl.log(format!(
                            "warning: device '{}' IP {} is not in the controller's subnet ({})",
                            d.cfg.station_name,
                            d.cfg.ip,
                            o.ctrl.ip()
                        ));
                    }
                }
                self.msg(format!("online via {}", o.label));
                self.ctrl_log.clear();
                self.ctrl_log_seen = 0;
                self.alarms_go_online();
                self.online = Some(o);
                self.trend_go_online();
                self.tab = Tab::Io;
            }
            Err(e) => self.msg(format!("cannot go online: {e:#}")),
        }
    }

    fn go_offline(&mut self) {
        // Keep the alarms this controller received before it goes away.
        self.pull_alarms();
        if let Some(o) = self.online.take() {
            let ctrl = o.ctrl.clone();
            let sims = o.sims.clone();
            std::thread::spawn(move || {
                ctrl.stop();
                for s in sims {
                    s.stop();
                }
            });
            self.trend.rec.detach();
            self.msg("offline");
        }
    }

    fn start_scan(&mut self) {
        let Some(o) = &self.online else { return };
        let ctrl = o.ctrl.clone();
        let scan = self.scan.clone();
        {
            let mut s = scan.lock().unwrap();
            if s.busy {
                return;
            }
            s.busy = true;
            s.message = "scanning…".into();
        }
        std::thread::spawn(move || {
            let r = ctrl.dcp_identify(None, Duration::from_millis(1500));
            let mut s = scan.lock().unwrap();
            s.busy = false;
            match r {
                Ok(list) => {
                    s.message = format!("{} device(s) found", list.len());
                    s.results = list;
                }
                Err(e) => s.message = format!("scan failed: {e}"),
            }
        });
    }

    fn dcp_action(&self, mac: Mac, items: Vec<dcp::SetItem>, what: String) {
        let Some(o) = &self.online else { return };
        let ctrl = o.ctrl.clone();
        let scan = self.scan.clone();
        std::thread::spawn(move || {
            let r = ctrl.dcp_set(mac, &items);
            let text = match r {
                Ok(()) => format!("{what}: OK"),
                Err(e) => format!("{what}: {e}"),
            };
            ctrl.log(format!("{} {text}", fnet::format_mac(&mac)));
            scan.lock().unwrap().message = text;
        });
    }

    // ------------------------------------------------------------------ UI


    /// File shortcuts: Ctrl+N, Ctrl+O, Ctrl+S, Ctrl+Shift+S (Cmd on macOS).
    fn shortcuts(&mut self, ctx: &egui::Context) {
        if self.pending.is_some() {
            return; // the "save changes?" dialog has the keyboard
        }
        // Most specific first: Ctrl+S also matches Ctrl+Shift+S.
        let (save_as, save, open, new) = ctx.input_mut(|i| {
            (
                i.consume_shortcut(&SC_SAVE_AS),
                i.consume_shortcut(&SC_SAVE),
                i.consume_shortcut(&SC_OPEN),
                i.consume_shortcut(&SC_NEW),
            )
        });
        // In a text field Ctrl+Z / Ctrl+Y undo the typing there instead.
        if !ctx.egui_wants_keyboard_input() {
            let (redo, undo) = ctx.input_mut(|i| {
                let redo = i.consume_shortcut(&SC_REDO_ALT) | i.consume_shortcut(&SC_REDO);
                (redo, i.consume_shortcut(&SC_UNDO))
            });
            if redo {
                self.redo();
            } else if undo {
                self.undo();
            }
        }
        let offline = self.online.is_none();
        if save_as {
            self.save_project(true);
        } else if save {
            self.save_project(false);
        } else if open && offline {
            self.request(unsaved::Pending::OpenProject);
        } else if new && offline {
            self.request(unsaved::Pending::NewProject);
        }
    }

    fn recent_menu(&mut self, ui: &mut egui::Ui) {
        let mut open = None;
        let current = self.project_path.as_deref();
        for (i, p) in self.recent.projects.iter().enumerate() {
            let name = p.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string());
            let folder = p.parent().map(|d| d.display().to_string()).unwrap_or_default();
            let mut text = RichText::new(format!("{}  {name}", i + 1));
            if current == Some(p.as_path()) {
                text = text.strong();
            }
            let b = egui::Button::new(text).shortcut_text(RichText::new(short_folder(&folder)).weak());
            if ui.add(b).on_hover_text(p.display().to_string()).clicked() {
                open = Some(p.clone());
                ui.close();
            }
        }
        ui.separator();
        if ui.button("Clear list").clicked() {
            self.recent_update(|r| r.clear());
            ui.close();
        }
        if let Some(p) = open {
            self.request(unsaved::Pending::OpenRecent(p));
        }
    }

    /// Change the recent projects list; a failure to write it is only logged.
    fn recent_update(&mut self, f: impl FnOnce(&mut crate::recent::Recent) -> anyhow::Result<()>) {
        if let Err(e) = f(&mut self.recent) {
            self.msg(format!("warning: recent projects list not saved: {e:#}"));
        }
    }
    fn menu(&mut self, ui: &mut egui::Ui) {
        egui::MenuBar::new().ui(ui, |ui| {
            let offline = self.online.is_none();
            ui.menu_button("File", |ui| {
                let ctx = ui.ctx().clone();
                let sc = |s: &egui::KeyboardShortcut| ctx.format_shortcut(s);
                if ui.add_enabled(offline, egui::Button::new("New project").shortcut_text(sc(&SC_NEW))).clicked() {
                    self.request(unsaved::Pending::NewProject);
                    ui.close();
                }
                if ui.add_enabled(offline, egui::Button::new("Open project…").shortcut_text(sc(&SC_OPEN))).clicked() {
                    self.request(unsaved::Pending::OpenProject);
                    ui.close();
                }
                ui.add_enabled_ui(offline && !self.recent.projects.is_empty(), |ui| {
                    ui.menu_button("Open recent", |ui| self.recent_menu(ui));
                });
                if ui.add(egui::Button::new("Save project").shortcut_text(sc(&SC_SAVE))).clicked() {
                    self.save_project(false);
                    ui.close();
                }
                if ui.add(egui::Button::new("Save project as…").shortcut_text(sc(&SC_SAVE_AS))).clicked() {
                    self.save_project(true);
                    ui.close();
                }
                ui.separator();
                if ui.button("Quit").clicked() {
                    self.request(unsaved::Pending::Quit);
                    ui.close();
                }
            });
            ui.menu_button("Edit", |ui| {
                let ctx = ui.ctx().clone();
                let sc = |s: &egui::KeyboardShortcut| ctx.format_shortcut(s);
                if ui.add_enabled(self.can_undo(), egui::Button::new("Undo").shortcut_text(sc(&SC_UNDO))).clicked() {
                    self.undo();
                    ui.close();
                }
                if ui.add_enabled(self.can_redo(), egui::Button::new("Redo").shortcut_text(sc(&SC_REDO))).clicked() {
                    self.redo();
                    ui.close();
                }
            });
            ui.menu_button("Catalog", |ui| {
                if ui.button("Import GSDML…").clicked() {
                    self.import_gsd();
                    ui.close();
                }
                if ui.button("Reload library").clicked() {
                    let mut errs = vec![];
                    self.catalog = library::load_all(&mut errs);
                    for e in errs {
                        self.msg(e);
                    }
                    ui.close();
                }
                if ui.button("Open library folder").clicked() {
                    let dir = library::library_dir();
                    let _ = std::fs::create_dir_all(&dir);
                    #[cfg(windows)]
                    let _ = std::process::Command::new("explorer").arg(&dir).spawn();
                    #[cfg(not(windows))]
                    let _ = std::process::Command::new("xdg-open").arg(&dir).spawn();
                    ui.close();
                }
            });
            ui.menu_button("Help", |ui| {
                if ui.button("About").clicked() {
                    self.show_about = true;
                    ui.close();
                }
            });
        });
    }

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("Network:");
            let label = match self.net_choice {
                NetChoice::Simulation => "Simulation (built-in test devices)".to_string(),
                NetChoice::Adapter(i) => self.adapters.get(i).map(|a| a.label()).unwrap_or_default(),
            };
            ui.add_enabled_ui(self.online.is_none(), |ui| {
                egui::ComboBox::from_id_salt("net")
                    .selected_text(label)
                    .width(460.0)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.net_choice, NetChoice::Simulation, "Simulation (built-in test devices)");
                        for (i, a) in self.adapters.iter().enumerate() {
                            ui.selectable_value(&mut self.net_choice, NetChoice::Adapter(i), a.label());
                        }
                    });
                if ui.button("⟳").on_hover_text("Refresh adapters").clicked() {
                    match fnet::list_adapters() {
                        Ok(a) => {
                            self.adapters = a;
                            self.adapter_error = None;
                        }
                        Err(e) => self.adapter_error = Some(e.to_string()),
                    }
                    self.net_choice = NetChoice::Simulation;
                }
            });
            if self.online.is_none() {
                if ui.button(RichText::new("▶ Go online").strong()).clicked() {
                    self.go_online();
                }
            } else {
                if ui.button("■ Go offline").clicked() {
                    self.go_offline();
                }
                if let Some(o) = &self.online {
                    if ui.button("Connect all").clicked() {
                        o.ctrl.connect_all();
                    }
                }
                ui.label(RichText::new("ONLINE").color(Color32::from_rgb(40, 170, 60)).strong());
            }
        });
        if let Some(e) = &self.adapter_error {
            ui.label(RichText::new(format!("Raw Ethernet unavailable: {e}")).color(Color32::from_rgb(200, 120, 0)).small());
        }
    }

    fn left_panel(&mut self, ui: &mut egui::Ui) {
        ui.heading("Project");
        let mut pname = self.project.name.clone();
        ui.horizontal(|ui| {
            ui.label("Name");
            if ui.text_edit_singleline(&mut pname).changed() {
                self.dirty = true;
            }
        });
        self.project.name = pname;
        ui.add_space(4.0);
        let mut remove = None;
        for (i, d) in self.project.devices.iter().enumerate() {
            let state = self.online.as_ref().and_then(|o| o.ctrl.devices().get(i)).map(|r| r.state());
            let (dot, col) = state_dot(state.as_ref());
            let has_diag = self.device_has_diag(i);
            ui.horizontal(|ui| {
                ui.label(RichText::new(dot).color(col));
                if has_diag {
                    ui.label(RichText::new("⚠").color(Color32::from_rgb(220, 70, 60))).on_hover_text("Active diagnosis, see the Alarms tab");
                }
                if ui.selectable_label(self.selected == Some(i), format!("{}  ({})", d.station_name, d.ip)).clicked() {
                    self.selected = Some(i);
                }
                if self.online.is_none() && ui.small_button("✖").on_hover_text("Remove device").clicked() {
                    remove = Some(i);
                }
            });
        }
        if let Some(i) = remove {
            self.project.devices.remove(i);
            self.selected = None;
            self.dirty = true;
        }
        let can_add = self.online.is_none() && self.catalog_pick.is_some();
        if ui
            .add_enabled(can_add, egui::Button::new("➕ Add device"))
            .on_disabled_hover_text("Select a device access point (DAP) in the catalog below, offline")
            .clicked()
        {
            self.add_device();
        }
        ui.separator();
        ui.heading("Catalog");
        egui::ScrollArea::vertical().id_salt("catalog").show(ui, |ui| {
            let mut insert: Option<String> = None;
            for g in &self.catalog {
                egui::CollapsingHeader::new(format!("{} — {}", g.vendor_name, g.family))
                    .id_salt(&g.file_name)
                    .show(ui, |ui| {
                        ui.label(RichText::new(&g.file_name).small().weak());
                        ui.label(RichText::new(format!("Vendor 0x{:04X}  Device 0x{:04X}", g.vendor_id, g.device_id)).small());
                        for dap in &g.daps {
                            let picked = self.catalog_pick.as_ref() == Some(&(g.file_name.clone(), dap.id.clone()));
                            if ui
                                .selectable_label(picked, format!("◆ {}", dap.name))
                                .on_hover_text(format!("{}\nDAP {} ident 0x{:08X}", dap.info, dap.id, dap.module_ident))
                                .clicked()
                            {
                                self.catalog_pick = Some((g.file_name.clone(), dap.id.clone()));
                            }
                        }
                        egui::CollapsingHeader::new(format!("Modules ({})", g.modules.len())).id_salt((&g.file_name, "m")).show(
                            ui,
                            |ui| {
                                for m in &g.modules {
                                    let r = ui
                                        .selectable_label(false, format!("▫ {}  [I{} O{}]", m.name, m.input_len(), m.output_len()))
                                        .on_hover_text(format!(
                                            "{}\nident 0x{:08X}\nClick to plug into the first free slot of the selected device",
                                            m.info, m.module_ident
                                        ));
                                    if r.clicked() {
                                        insert = Some(m.id.clone());
                                    }
                                }
                            },
                        );
                    });
            }
            if let Some(mid) = insert {
                self.plug_first_free(&mid);
            }
        });
    }

    fn plug_first_free(&mut self, module_id: &str) {
        if self.online.is_some() {
            return;
        }
        let Some(i) = self.selected else { return };
        let Some(e) = self.project.devices.get(i) else { return };
        let Some(g) = self.gsd(&e.gsd) else { return };
        let Some(dap) = g.dap(&e.dap_id) else { return };
        if !g.modules.iter().any(|m| m.id == module_id) {
            self.msg("module belongs to a different GSDML file than the selected device");
            return;
        }
        let allowed = dap.module_ref(module_id).map(|r| r.allowed_in_slots.clone()).unwrap_or_default();
        let free = dap.physical_slots.iter().copied().find(|s| {
            *s != dap.fixed_in_slot
                && !e.slots.iter().any(|x| x.slot == *s)
                && (allowed.is_empty() || allowed.contains(s))
        });
        match free {
            Some(s) => {
                let g = g.clone();
                self.project.devices[i].plug_module(&g, s, Some(module_id));
                self.dirty = true;
            }
            None => self.msg("no free slot allows this module"),
        }
    }

    fn config_tab(&mut self, ui: &mut egui::Ui) {
        let Some(i) = self.selected.filter(|i| *i < self.project.devices.len()) else {
            ui.label("Select a device in the project, or pick a DAP in the catalog and press “Add device”.");
            ui.add_space(8.0);
            ui.label("Tip: the built-in “FieldLink Sim” device works with the Simulation network, no hardware needed.");
            return;
        };
        let editable = self.online.is_none();
        let gsd = self.gsd(&self.project.devices[i].gsd).cloned();
        let old_name = self.project.devices[i].station_name.clone();
        let e = &mut self.project.devices[i];
        let mut changed = false;
        ui.add_enabled_ui(editable, |ui| {
            egui::Grid::new("devcfg").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                ui.label("Name of station");
                let r = ui.text_edit_singleline(&mut e.station_name);
                changed |= r.changed();
                if let Err(err) = dcp::validate_station_name(&e.station_name) {
                    r.on_hover_text(err.clone());
                    ui.end_row();
                    ui.label("");
                    ui.label(RichText::new(err).color(Color32::RED).small());
                }
                ui.end_row();
                changed |= ip_field(ui, "IP address", &mut e.ip);
                changed |= ip_field(ui, "Subnet mask", &mut e.netmask);
                changed |= ip_field(ui, "Gateway", &mut e.gateway);
                ui.label("Cycle time");
                ui.horizontal(|ui| {
                    egui::ComboBox::from_id_salt("rr").selected_text(format!("{:.3} ms", e.cycle_time_ms())).show_ui(ui, |ui| {
                        for rr in [1u16, 2, 4, 8, 16, 32, 64, 128, 256, 512] {
                            let ms = e.send_clock_factor as f64 * rr as f64 * 0.03125;
                            changed |= ui.selectable_value(&mut e.reduction_ratio, rr, format!("{ms:.3} ms (ratio {rr})")).changed();
                        }
                    });
                    ui.label(RichText::new("≥ 8 ms recommended on Windows").small().weak());
                });
                ui.end_row();
                ui.label("Watchdog factor");
                changed |= ui.add(egui::DragValue::new(&mut e.watchdog_factor).range(3..=255)).changed();
                ui.end_row();
                ui.label("GSDML");
                ui.label(&e.gsd);
                ui.end_row();
            });
        });
        ui.separator();
        let Some(g) = gsd else {
            ui.colored_label(Color32::RED, format!("GSDML file '{}' is not loaded. Import it via Catalog ▸ Import GSDML.", e.gsd));
            return;
        };
        let Some(dap) = g.dap(&e.dap_id).cloned() else {
            ui.colored_label(Color32::RED, format!("DAP '{}' not found", e.dap_id));
            return;
        };
        ui.heading("Modules");
        let mut total_in = 0;
        let mut total_out = 0;
        egui::ScrollArea::vertical().id_salt("slots").show(ui, |ui| {
            egui::Grid::new("slots").striped(true).num_columns(5).spacing([16.0, 4.0]).show(ui, |ui| {
                ui.strong("Slot");
                ui.strong("Module");
                ui.strong("Ident");
                ui.strong("In");
                ui.strong("Out");
                ui.end_row();
                ui.label(dap.fixed_in_slot.to_string());
                ui.label(format!("{} (DAP)", dap.name));
                ui.label(format!("0x{:08X}", dap.module_ident));
                ui.label("-");
                ui.label("-");
                ui.end_row();
                for &slot in dap.physical_slots.iter().filter(|s| **s != dap.fixed_in_slot) {
                    let cur = e.slots.iter().find(|s| s.slot == slot).map(|s| s.module_id.clone());
                    let fixed = cur
                        .as_ref()
                        .and_then(|m| dap.module_ref(m))
                        .map(|r| r.fixed_in_slots.contains(&slot))
                        .unwrap_or(false);
                    let mut sel = cur.clone();
                    ui.label(slot.to_string());
                    let cur_name = cur
                        .as_ref()
                        .and_then(|m| g.module(m))
                        .map(|m| m.name.clone())
                        .unwrap_or_else(|| "(empty)".into());
                    ui.add_enabled_ui(editable && !fixed, |ui| {
                        egui::ComboBox::from_id_salt(("slot", slot)).selected_text(cur_name).width(260.0).show_ui(ui, |ui| {
                            ui.selectable_value(&mut sel, None, "(empty)");
                            for m in &g.modules {
                                let ok = match dap.module_ref(&m.id) {
                                    Some(r) => r.allowed_in_slots.is_empty() || r.allowed_in_slots.contains(&slot),
                                    None => dap.useable_modules.is_empty(),
                                };
                                if ok {
                                    ui.selectable_value(&mut sel, Some(m.id.clone()), &m.name);
                                }
                            }
                        });
                    });
                    let plugged = e.slots.iter().find(|s| s.slot == slot).cloned();
                    match (cur.as_ref().and_then(|m| g.module(m)), &plugged) {
                        (Some(m), Some(p)) => {
                            let subs = e.slot_submodules(&g, p);
                            let (i, o) = subs.iter().fold((0, 0), |(i, o), s| (i + s.input_len(), o + s.output_len()));
                            ui.label(format!("0x{:08X}", m.module_ident));
                            ui.label(i.to_string());
                            ui.label(o.to_string());
                            total_in += i;
                            total_out += o;
                        }
                        _ => {
                            ui.label("");
                            ui.label("");
                            ui.label("");
                        }
                    }
                    ui.end_row();

                    // Selectable subslots of the module (e.g. drive telegrams).
                    if let (Some(m), true) = (cur.as_ref().and_then(|m| g.module(m)), sel == cur) {
                        for ss in m.selectable_subslots() {
                            let cur_sub = e.submodule_in(slot, ss).map(str::to_string);
                            let mut sel_sub = cur_sub.clone();
                            let def = cur_sub.as_deref().and_then(|id| g.submodule(id));
                            ui.label("");
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(format!("↳ subslot {ss}")).weak());
                                let name = def.map(|d| d.name.clone()).unwrap_or_else(|| "(empty)".into());
                                ui.add_enabled_ui(editable, |ui| {
                                    egui::ComboBox::from_id_salt(("subslot", slot, ss)).selected_text(name).width(260.0).show_ui(
                                        ui,
                                        |ui| {
                                            ui.selectable_value(&mut sel_sub, None, "(empty)");
                                            for id in m.allowed_in(ss) {
                                                let Some(d) = g.submodule(id) else { continue };
                                                let label = format!("{}  [I{} O{}]", d.name, d.input_len(), d.output_len());
                                                if d.profisafe {
                                                    // F-parameters (PROFIsafe) are not supported.
                                                    ui.add_enabled(false, egui::Button::selectable(false, label))
                                                        .on_disabled_hover_text("PROFIsafe telegrams are not supported");
                                                } else {
                                                    ui.selectable_value(&mut sel_sub, Some(id.to_string()), label);
                                                }
                                            }
                                        },
                                    );
                                });
                            });
                            match def {
                                Some(d) => {
                                    ui.label(format!("0x{:08X}", d.ident));
                                    ui.label(d.input_len().to_string());
                                    ui.label(d.output_len().to_string());
                                }
                                None => {
                                    ui.label("");
                                    ui.label("");
                                    ui.label("");
                                }
                            }
                            ui.end_row();
                            if sel_sub != cur_sub {
                                e.plug_submodule(slot, ss, sel_sub.as_deref());
                                changed = true;
                            }
                        }
                    }
                    if sel != cur {
                        e.plug_module(&g, slot, sel.as_deref());
                        changed = true;
                    }
                }
            });
            ui.add_space(6.0);
            ui.label(format!("Total IO data: {total_in} bytes in, {total_out} bytes out"));
        });
        if changed {
            // Parameter edits of a module that was swapped out no longer apply.
            self.project.devices[i].prune_records(&g);
            // Saved trend signals refer to the device by name.
            let new_name = self.project.devices[i].station_name.clone();
            if new_name != old_name {
                self.project.trend.rename_device(&old_name, &new_name);
            }
            self.dirty = true;
        }
    }

    fn io_tab(&mut self, ui: &mut egui::Ui) {
        let Some(o) = &self.online else {
            ui.label("Go online (toolbar) to connect devices and see their IO data.");
            return;
        };
        let devs: Vec<Arc<DeviceRt>> = o.ctrl.devices().to_vec();
        let ctrl = o.ctrl.clone();
        let Some(i) = self.selected.filter(|i| *i < devs.len()) else {
            ui.label("Select a device in the project list.");
            return;
        };
        let dev = devs[i].clone();
        let state = dev.state();
        let snap = dev.snapshot();
        ui.horizontal(|ui| {
            ui.heading(&dev.cfg.station_name);
            let (dot, col) = state_dot(Some(&state));
            ui.label(RichText::new(format!("{dot} {}", state.label())).color(col).strong());
        });
        ui.horizontal(|ui| {
            let busy = state.is_busy();
            if ui.add_enabled(!busy && state != DeviceState::Running, egui::Button::new("Connect")).clicked() {
                ctrl.connect(i);
            }
            if ui.add_enabled(state != DeviceState::Offline, egui::Button::new("Disconnect")).clicked() {
                let c = ctrl.clone();
                std::thread::spawn(move || c.disconnect(i));
            }
            ui.separator();
            ui.label(format!(
                "IP {}   MAC {}   cycle {:.3} ms   rx {}   tx {}   cycle counter {}   data status 0x{:02X}",
                dev.cfg.ip,
                dev.device_mac().map(|m| fnet::format_mac(&m)).unwrap_or_else(|| "-".into()),
                dev.cfg.cycle_ns() as f64 / 1e6,
                snap.rx_frames,
                snap.tx_frames,
                snap.input_cycle,
                snap.input_status
            ));
        });
        ui.separator();
        let running = state == DeviceState::Running;
        egui::ScrollArea::vertical().id_salt("io").show(ui, |ui| {
            for slot in &dev.cfg.slots {
                for ss in &slot.subslots {
                    if ss.input_len == 0 && ss.output_len == 0 {
                        continue;
                    }
                    let title = format!(
                        "Slot {} / subslot {}: {}",
                        slot.slot,
                        ss.subslot,
                        if ss.name.is_empty() { &slot.name } else { &ss.name }
                    );
                    egui::CollapsingHeader::new(title).id_salt(("io", i, slot.slot, ss.subslot)).default_open(true).show(ui, |ui| {
                        if let Some((data, iops)) = dev.input(slot.slot, ss.subslot) {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Inputs   IOPS").strong());
                                ui.label(ioxs(iops));
                            });
                            egui::Grid::new(("in", i, slot.slot, ss.subslot)).striped(true).num_columns(4).spacing([16.0, 2.0]).show(
                                ui,
                                |ui| {
                                    let mut off = 0;
                                    for item in &ss.inputs {
                                        let b = data.get(off..off + item.length).unwrap_or(&[]);
                                        ui.label(&item.name);
                                        ui.label(RichText::new(&item.gsd_type).weak());
                                        ui.label(RichText::new(value::format(item, b)).monospace().strong());
                                        ui.label(RichText::new(value::hex(b)).monospace().weak());
                                        ui.end_row();
                                        if item.use_as_bits && item.length == 1 {
                                            ui.label("");
                                            ui.label("");
                                            bits_view(ui, item, b.first().copied().unwrap_or(0));
                                            ui.end_row();
                                        }
                                        off += item.length;
                                    }
                                },
                            );
                        }
                        if let Some((data, iocs)) = dev.output(slot.slot, ss.subslot) {
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Outputs   IOCS from device").strong());
                                ui.label(ioxs(iocs));
                            });
                            self.outputs_grid(ui, &dev, i, slot.slot, ss.subslot, &ss.outputs, &data, running);
                        }
                    });
                }
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn outputs_grid(
        &mut self,
        ui: &mut egui::Ui,
        dev: &DeviceRt,
        di: usize,
        slot: u16,
        subslot: u16,
        items: &[DataItem],
        data: &[u8],
        running: bool,
    ) {
        let mut err = None;
        egui::Grid::new(("out", di, slot, subslot)).striped(true).num_columns(5).spacing([16.0, 2.0]).show(ui, |ui| {
            let mut off = 0;
            for (k, item) in items.iter().enumerate() {
                let b = data.get(off..off + item.length).unwrap_or(&[]).to_vec();
                ui.label(&item.name);
                ui.label(RichText::new(&item.gsd_type).weak());
                ui.label(RichText::new(value::format(item, &b)).monospace().strong());
                let key = (di, slot, subslot, k);
                let text = self.test_values.entry(key).or_insert_with(|| value::format(item, &b).split(' ').next().unwrap_or("").to_string());
                let resp = ui.add(egui::TextEdit::singleline(text).desired_width(120.0).hint_text("test value"));
                let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if ui.button("Send").clicked() || enter {
                    match value::parse(item, text) {
                        Ok(bytes) => {
                            if let Err(e) = dev.set_output(slot, subslot, off, &bytes) {
                                err = Some(e.to_string());
                            }
                        }
                        Err(e) => err = Some(format!("{}: {e}", item.name)),
                    }
                }
                ui.end_row();
                if item.use_as_bits && item.length == 1 {
                    ui.label("");
                    ui.label("");
                    let mut v = b.first().copied().unwrap_or(0);
                    if bits_edit(ui, item, &mut v) {
                        let _ = dev.set_output(slot, subslot, off, &[v]);
                    }
                    ui.end_row();
                }
                off += item.length;
            }
            let rkey = (di, slot, subslot);
            ui.label("Raw (hex)");
            ui.label("");
            ui.label(RichText::new(value::hex(data)).monospace().weak());
            let raw = self.raw_values.entry(rkey).or_default();
            ui.add(egui::TextEdit::singleline(raw).desired_width(120.0).hint_text("01 02 …"));
            if ui.button("Send").clicked() {
                match value::parse_hex(raw) {
                    Ok(bytes) => {
                        if let Err(e) = dev.set_output(slot, subslot, 0, &bytes) {
                            err = Some(e.to_string());
                        }
                    }
                    Err(e) => err = Some(e.to_string()),
                }
            }
            ui.end_row();
        });
        if !running {
            ui.label(RichText::new("Values are stored and sent once the device is running.").small().weak());
        }
        if let Some(e) = err {
            self.msg(e);
        }
    }

    fn network_tab(&mut self, ui: &mut egui::Ui) {
        if self.online.is_none() {
            ui.label("Go online to scan the network (DCP), assign names and IP addresses.");
            return;
        }
        let (busy, message, results) = {
            let s = self.scan.lock().unwrap();
            (s.busy, s.message.clone(), s.results.clone())
        };
        ui.horizontal(|ui| {
            if ui.add_enabled(!busy, egui::Button::new("🔍 Scan network")).clicked() {
                self.start_scan();
            }
            ui.label(message);
        });
        ui.separator();
        let sel = self.selected.and_then(|i| self.project.devices.get(i)).cloned();
        let mut actions: Vec<(Mac, Vec<dcp::SetItem>, String)> = vec![];
        egui::ScrollArea::both().id_salt("scan").show(ui, |ui| {
            egui::Grid::new("scan").striped(true).num_columns(6).spacing([12.0, 6.0]).show(ui, |ui| {
                for h in ["MAC", "Name of station", "IP / mask / gateway", "Vendor / device", "Type", "Actions"] {
                    ui.strong(h);
                }
                ui.end_row();
                for d in &results {
                    let ed = self.dcp_edits.entry(d.mac).or_insert_with(|| DcpEdit {
                        name: d.name.clone(),
                        ip: d.ip.to_string(),
                        mask: d.netmask.to_string(),
                        gw: d.gateway.to_string(),
                    });
                    ui.label(RichText::new(fnet::format_mac(&d.mac)).monospace());
                    ui.vertical(|ui| {
                        ui.label(if d.name.is_empty() { "(no name)".to_string() } else { d.name.clone() });
                        ui.horizontal(|ui| {
                            ui.add(egui::TextEdit::singleline(&mut ed.name).desired_width(150.0));
                            if ui.button("Set name").clicked() {
                                match dcp::validate_station_name(&ed.name) {
                                    Ok(()) => actions.push((d.mac, vec![dcp::set_name(&ed.name, true)], format!("set name '{}'", ed.name))),
                                    Err(e) => actions.push((d.mac, vec![], format!("invalid name: {e}"))),
                                }
                            }
                        });
                    });
                    ui.vertical(|ui| {
                        ui.label(format!("{} / {} / {}", d.ip, d.netmask, d.gateway));
                        ui.horizontal(|ui| {
                            ui.add(egui::TextEdit::singleline(&mut ed.ip).desired_width(95.0));
                            ui.add(egui::TextEdit::singleline(&mut ed.mask).desired_width(95.0));
                            ui.add(egui::TextEdit::singleline(&mut ed.gw).desired_width(95.0));
                            if ui.button("Set IP").clicked() {
                                match (ed.ip.parse(), ed.mask.parse(), ed.gw.parse()) {
                                    (Ok(ip), Ok(m), Ok(g)) => {
                                        actions.push((d.mac, vec![dcp::set_ip(ip, m, g, true)], format!("set IP {ip}")))
                                    }
                                    _ => actions.push((d.mac, vec![], "invalid IP address".into())),
                                }
                            }
                        });
                    });
                    ui.label(format!("0x{:04X} / 0x{:04X}", d.vendor_id, d.device_id));
                    ui.label(&d.type_of_station);
                    ui.vertical(|ui| {
                        if ui.button("Blink").clicked() {
                            actions.push((d.mac, vec![dcp::signal()], "blink".into()));
                        }
                        if let Some(s) = &sel {
                            if ui
                                .button("Assign selected")
                                .on_hover_text(format!("Set name '{}' and IP {} from the selected project device", s.station_name, s.ip))
                                .clicked()
                            {
                                actions.push((
                                    d.mac,
                                    vec![dcp::set_name(&s.station_name, true), dcp::set_ip(s.ip, s.netmask, s.gateway, true)],
                                    format!("assign '{}' / {}", s.station_name, s.ip),
                                ));
                            }
                        }
                    });
                    ui.end_row();
                }
            });
        });
        for (mac, items, what) in actions {
            if items.is_empty() {
                self.scan.lock().unwrap().message = what;
            } else {
                self.dcp_action(mac, items, what);
            }
        }
    }

    fn log_tab(&mut self, ui: &mut egui::Ui) {
        if let Some(o) = &self.online {
            let new = o.ctrl.log_lines(self.ctrl_log_seen);
            self.ctrl_log_seen += new.len();
            self.ctrl_log.extend(new);
            for s in &o.sims {
                for l in s.take_log() {
                    self.ctrl_log.push(LogLine { t: f64::NAN, text: format!("(sim {}) {l}", s.station_name()) });
                }
            }
        }
        ui.horizontal(|ui| {
            if ui.button("Clear").clicked() {
                self.messages.clear();
            }
            ui.label(RichText::new("Controller and IDE messages").weak());
        });
        egui::ScrollArea::vertical().id_salt("log").stick_to_bottom(true).auto_shrink([false; 2]).show(ui, |ui| {
            for m in &self.messages {
                ui.label(RichText::new(format!("[ide] {m}")).monospace().weak());
            }
            for l in &self.ctrl_log {
                let t = if l.t.is_nan() { "        ".into() } else { format!("{:8.3}", l.t) };
                let col = if l.text.contains("error") || l.text.contains("failed") || l.text.contains("watchdog") {
                    Color32::from_rgb(220, 70, 60)
                } else if l.text.contains("warning") || l.text.contains("diff") {
                    Color32::from_rgb(210, 150, 0)
                } else {
                    ui.visuals().text_color()
                };
                ui.label(RichText::new(format!("{t}  {}", l.text)).monospace().color(col));
            }
        });
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.check_close_request(&ctx);
        self.handed_off(&ctx);
        self.shortcuts(&ctx);
        if self.online.is_some() {
            ctx.request_repaint_after(Duration::from_millis(100));
            // Keep the controller log and alarms buffered even when their tabs are hidden.
            self.pull_alarms();
            if let Some(o) = &self.online {
                let new = o.ctrl.log_lines(self.ctrl_log_seen);
                self.ctrl_log_seen += new.len();
                if let Some(last) = new.last() {
                    self.status = last.text.clone();
                }
                self.ctrl_log.extend(new);
            }
        }
        let title = format!(
            "FieldLink IDE — {}{}",
            self.project.name,
            if self.dirty { " *" } else { "" }
        );
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));

        egui::Panel::top("menu").show(ui, |ui| {
            self.menu(ui);
            self.toolbar(ui);
        });
        egui::Panel::bottom("status").show(ui, |ui| {
            ui.label(RichText::new(&self.status).small());
        });
        egui::Panel::left("left").resizable(true).default_size(300.0).show(ui, |ui| {
            self.left_panel(ui);
        });
        egui::CentralPanel::default().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.tab, Tab::Config, "⚙ Configuration");
                ui.selectable_value(&mut self.tab, Tab::Params, "Parameters");
                ui.selectable_value(&mut self.tab, Tab::Io, "⇄ IO data");
                ui.selectable_value(&mut self.tab, Tab::Trend, "Trend");
                let unseen = self.unseen_alarms();
                let label = if unseen > 0 && self.tab != Tab::Alarms {
                    RichText::new(format!("Alarms ({unseen} new)")).color(Color32::from_rgb(220, 70, 60)).strong()
                } else {
                    RichText::new("Alarms")
                };
                ui.selectable_value(&mut self.tab, Tab::Alarms, label);
                ui.selectable_value(&mut self.tab, Tab::Network, "Network (DCP)");
                ui.selectable_value(&mut self.tab, Tab::Log, "📜 Log");
            });
            ui.separator();
            match self.tab {
                Tab::Config => self.config_tab(ui),
                Tab::Params => self.params_tab(ui),
                Tab::Alarms => self.alarms_tab(ui),
                Tab::Trend => self.trend_tab(ui),
                Tab::Io => self.io_tab(ui),
                Tab::Network => self.network_tab(ui),
                Tab::Log => self.log_tab(ui),
            }
        });

        self.unsaved_dialog(&ctx);
        self.history_track(&ctx);
        if self.show_about {
            egui::Window::new("About FieldLink IDE").open(&mut self.show_about).collapsible(false).show(&ctx, |ui| {
                ui.label(format!("FieldLink IDE {}", env!("CARGO_PKG_VERSION")));
                ui.label("IO controller and configuration tool for real-time Ethernet devices described by GSDML.");
                #[cfg(windows)]
                ui.label("Raw Ethernet on Windows requires Npcap (npcap.com).");
                #[cfg(target_os = "linux")]
                ui.label("Raw Ethernet on Linux needs the CAP_NET_RAW capability (set by the .deb package).");
            });
        }
    }

    fn on_exit(&mut self) {
        self.trend.rec.detach();
        if let Some(o) = self.online.take() {
            o.ctrl.stop();
            for s in o.sims {
                s.stop();
            }
        }
    }
}

// ---------------------------------------------------------------------- helpers

fn ip_field(ui: &mut egui::Ui, label: &str, ip: &mut Ipv4Addr) -> bool {
    ui.label(label);
    let id = ui.scope_id().with(label);
    let mut text: String = ui.data_mut(|d| d.get_temp::<String>(id)).unwrap_or_else(|| ip.to_string());
    let r = ui.add(egui::TextEdit::singleline(&mut text).desired_width(140.0));
    let mut changed = false;
    if r.changed() {
        if let Ok(v) = text.parse() {
            if v != *ip {
                *ip = v;
                changed = true;
            }
        }
    }
    if !r.has_focus() {
        text = ip.to_string();
    }
    ui.data_mut(|d| d.insert_temp(id, text));
    ui.end_row();
    changed
}

fn ioxs(v: u8) -> RichText {
    if v & 0x80 != 0 {
        RichText::new("GOOD").color(Color32::from_rgb(40, 170, 60))
    } else {
        RichText::new(format!("BAD (0x{v:02X})")).color(Color32::from_rgb(220, 70, 60))
    }
}

fn state_dot(s: Option<&DeviceState>) -> (&'static str, Color32) {
    match s {
        Some(DeviceState::Running) => ("●", Color32::from_rgb(40, 170, 60)),
        Some(DeviceState::Error(_)) => ("●", Color32::from_rgb(220, 70, 60)),
        Some(s) if s.is_busy() => ("●", Color32::from_rgb(230, 170, 0)),
        _ => ("○", Color32::GRAY),
    }
}

fn bit_name(item: &DataItem, bit: u16) -> String {
    fieldlink_core::trend::bit_name(item, bit)
}

fn bits_view(ui: &mut egui::Ui, item: &DataItem, v: u8) {
    ui.horizontal(|ui| {
        for bit in (0..8).rev() {
            let on = v & (1 << bit) != 0;
            ui.label(RichText::new(if on { "■" } else { "□" }).color(if on { Color32::from_rgb(40, 170, 60) } else { Color32::GRAY }))
                .on_hover_text(bit_name(item, bit));
        }
    });
}

fn bits_edit(ui: &mut egui::Ui, item: &DataItem, v: &mut u8) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        for bit in (0..8).rev() {
            let mut on = *v & (1 << bit) != 0;
            if ui.checkbox(&mut on, "").on_hover_text(bit_name(item, bit)).changed() {
                if on {
                    *v |= 1 << bit;
                } else {
                    *v &= !(1 << bit);
                }
                changed = true;
            }
        }
    });
    changed
}

fn in_subnet(a: Ipv4Addr, b: Ipv4Addr, mask: Ipv4Addr) -> bool {
    let m = u32::from(mask);
    u32::from(a) & m == u32::from(b) & m
}

/// Host .1 in the device's /24 for the simulated controller.
fn same_subnet_host(ip: Ipv4Addr) -> Ipv4Addr {
    let o = ip.octets();
    let host = if o[3] == 1 { 254 } else { 1 };
    Ipv4Addr::new(o[0], o[1], o[2], host)
}

const SC_NEW: egui::KeyboardShortcut = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::N);
const SC_OPEN: egui::KeyboardShortcut = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::O);
const SC_SAVE: egui::KeyboardShortcut = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::S);
const SC_SAVE_AS: egui::KeyboardShortcut =
    egui::KeyboardShortcut::new(egui::Modifiers::COMMAND.plus(egui::Modifiers::SHIFT), egui::Key::S);

/// Folder for the recent projects menu, shortened to its last parts.
fn short_folder(folder: &str) -> String {
    const MAX: usize = 40;
    if folder.chars().count() <= MAX {
        return folder.to_string();
    }
    let tail: String = folder.chars().rev().take(MAX - 1).collect::<Vec<_>>().into_iter().rev().collect();
    // Start at a separator so no folder name is cut.
    let tail = match tail.find(['\\', '/']) {
        Some(i) => &tail[i..],
        None => &tail[..],
    };
    format!("…{tail}")
}
const SC_UNDO: egui::KeyboardShortcut = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::Z);
const SC_REDO: egui::KeyboardShortcut = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::Y);
const SC_REDO_ALT: egui::KeyboardShortcut =
    egui::KeyboardShortcut::new(egui::Modifiers::COMMAND.plus(egui::Modifiers::SHIFT), egui::Key::Z);
