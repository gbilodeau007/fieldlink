//! "Save changes?" before an action that would discard unsaved project changes.

use super::App;
use eframe::egui::{self, RichText};

/// An action waiting for the user to decide about unsaved changes.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) enum Pending {
    NewProject,
    OpenProject,
    OpenRecent(std::path::PathBuf),
    Quit,
}

impl Pending {
    fn verb(&self) -> &'static str {
        match self {
            Pending::NewProject => "starting a new project",
            Pending::OpenProject | Pending::OpenRecent(_) => "opening another project",
            Pending::Quit => "quitting",
        }
    }
}

impl App {
    /// Run `p` now, or ask first when the project has unsaved changes.
    pub(super) fn request(&mut self, p: Pending) {
        if self.dirty {
            self.pending = Some(p);
        } else {
            self.run_pending(p);
        }
    }

    fn run_pending(&mut self, p: Pending) {
        match p {
            Pending::NewProject => self.new_project(),
            Pending::OpenProject => self.open_project(),
            Pending::OpenRecent(path) => self.open_project_path(path),
            Pending::Quit => {
                self.allow_close = true;
                self.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    /// Catch the window's close button: ask first if there are unsaved changes.
    pub(super) fn check_close_request(&mut self, ctx: &egui::Context) {
        if ctx.input(|i| i.viewport().close_requested()) && !self.allow_close && self.dirty {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.pending = Some(Pending::Quit);
        }
    }

    pub(super) fn unsaved_dialog(&mut self, ctx: &egui::Context) {
        let Some(p) = self.pending.clone() else { return };
        let name = match &self.project_path {
            Some(path) => path.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default(),
            None => self.project.name.clone(),
        };
        let mut choice = None;
        let resp = egui::Modal::new(egui::Id::unique("unsaved_changes")).show(ctx, |ui| {
            ui.set_max_width(420.0);
            ui.heading(format!("Save changes to “{name}”?"));
            ui.add_space(4.0);
            ui.label(format!(
                "The project has unsaved changes (configuration, parameters, trend signals or alarm history). \
                 They are lost when {} without saving.",
                p.verb()
            ));
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui.button(RichText::new("Save").strong()).clicked() {
                    choice = Some(Choice::Save);
                }
                if ui.button("Don't save").clicked() {
                    choice = Some(Choice::Discard);
                }
                if ui.button("Cancel").clicked() {
                    choice = Some(Choice::Cancel);
                }
            });
        });
        if choice.is_none() && (resp.should_close() || ctx.input(|i| i.key_pressed(egui::Key::Escape))) {
            choice = Some(Choice::Cancel);
        }
        match choice {
            None => {}
            Some(Choice::Cancel) => self.pending = None,
            Some(Choice::Discard) => {
                self.pending = None;
                self.run_pending(p);
            }
            Some(Choice::Save) => {
                self.pending = None;
                self.save_project(false);
                // Still dirty: the save dialog was cancelled or the save failed.
                if !self.dirty {
                    self.run_pending(p);
                }
            }
        }
    }
}

enum Choice {
    Save,
    Discard,
    Cancel,
}
