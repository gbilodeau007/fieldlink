//! Undo / redo of project edits, by snapshots of the whole project.
//!
//! A change is recorded at the end of a frame once no text field has the keyboard
//! and no drag is going on, so typing a name or dragging a value is one step.

use super::App;
use eframe::egui;
use fieldlink_core::config::Project;

const MAX_STEPS: usize = 100;

#[derive(Clone)]
struct Snapshot {
    project: Project,
    selected: Option<usize>,
}

pub(super) struct History {
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    /// The project as of the last recorded step.
    base: Snapshot,
}

impl History {
    pub(super) fn new(project: &Project, selected: Option<usize>) -> Self {
        History { undo: vec![], redo: vec![], base: Snapshot { project: project.clone(), selected } }
    }
}

impl App {
    /// Forget the history (new or opened project).
    pub(super) fn history_reset(&mut self) {
        self.history = History::new(&self.project, self.selected);
    }

    pub(super) fn can_undo(&self) -> bool {
        self.online.is_none() && (!self.history.undo.is_empty() || self.history.base.project != self.project)
    }

    pub(super) fn can_redo(&self) -> bool {
        self.online.is_none() && !self.history.redo.is_empty() && self.history.base.project == self.project
    }

    /// Called at the end of every frame.
    pub(super) fn history_track(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() || ctx.egui_is_using_pointer() {
            return; // still typing or dragging: record it as one step when done
        }
        self.history_commit();
    }

    fn history_commit(&mut self) {
        if self.history.base.project == self.project {
            // Keep the selection of the base current, for when it is restored.
            self.history.base.selected = self.selected;
            return;
        }
        let new = Snapshot { project: self.project.clone(), selected: self.selected };
        let old = std::mem::replace(&mut self.history.base, new);
        self.history.undo.push(old);
        if self.history.undo.len() > MAX_STEPS {
            self.history.undo.remove(0);
        }
        self.history.redo.clear();
    }

    pub(super) fn undo(&mut self) {
        if self.online.is_some() {
            return;
        }
        // An edit still in progress (e.g. a focused text field) is a step of its own.
        self.history_commit();
        let Some(prev) = self.history.undo.pop() else { return };
        let cur = std::mem::replace(&mut self.history.base, prev);
        self.history.redo.push(cur);
        self.history_apply();
    }

    pub(super) fn redo(&mut self) {
        if self.online.is_some() {
            return;
        }
        // A new edit since the undo clears the redo steps.
        self.history_commit();
        let Some(next) = self.history.redo.pop() else { return };
        let cur = std::mem::replace(&mut self.history.base, next);
        self.history.undo.push(cur);
        self.history_apply();
    }

    fn history_apply(&mut self) {
        let s = self.history.base.clone();
        self.project = s.project;
        self.selected = s.selected.filter(|&i| i < self.project.devices.len());
        if self.selected.is_none() && !self.project.devices.is_empty() {
            self.selected = Some(0);
        }
        self.trend_load_project();
        self.dirty = true;
        // Drop focus so a text field does not write its old text back.
        self.ctx.memory_mut(|m| {
            if let Some(id) = m.focused() {
                m.surrender_focus(id);
            }
        });
    }
}
