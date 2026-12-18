//! FieldLink IDE: load GSDML files, configure IO devices, go online (real
//! network adapter or built-in simulation), display input data and send test
//! output values.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod icon_art;
mod instance;
mod library;
mod recent;

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("FieldLink IDE")
            // Linux: matches fieldlink.desktop, so the taskbar shows its name and icon.
            .with_app_id("fieldlink")
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([900.0, 560.0])
            .with_icon(std::sync::Arc::new(eframe::egui::IconData {
                rgba: icon_art::render(64),
                width: 64,
                height: 64,
            })),
        ..Default::default()
    };
    // A project file given on the command line (double-click on a .flproj file).
    let open = std::env::args_os().nth(1).map(std::path::PathBuf::from);
    // FieldLink already running: let its window open the project.
    if let Some(p) = &open {
        if instance::hand_off(p) {
            return Ok(());
        }
    }
    eframe::run_native(
        "FieldLink IDE",
        options,
        Box::new(move |cc| {
            let mut app = app::App::new(cc);
            app.set_instance(instance::serve(cc.egui_ctx.clone()));
            if let Some(p) = open {
                app.open_project_path(p);
            }
            Ok(Box::new(app))
        }),
    )
}
