//! The playlist header strip: its tool buttons and the pattern picker.

use egui::Ui;
use loopcraft_project::Project;

use super::Tool;
use crate::LoopcraftApp;

/// Each tool with its automation name and hint.
pub(super) const TOOLS: [(Tool, &str, &str); 6] = [
    (Tool::Draw, "draw", "Draw: click to place the selected pattern, drag a clip to move it or an edge to resize"),
    (Tool::Paint, "paint", "Paint: drag to lay copies of the selected pattern end to end along a track"),
    (Tool::Delete, "delete", "Delete: click or drag over clips to remove them"),
    (Tool::Mute, "mute", "Mute: click a clip to mute or unmute it"),
    (Tool::Slice, "slice", "Slice: click a clip to cut it in two at the grid"),
    (Tool::Select, "select", "Select: drag a box around clips, click one to pick it, drag the selection to move it"),
];

/// The tool buttons.
#[allow(dead_code)] // P3(editors-w14): ed.A11
pub(super) fn tools(app: &mut LoopcraftApp, ui: &mut Ui) {
    let _ = (app, ui);
    todo!("ed.A11")
}

/// The pattern picker.
#[allow(dead_code)] // P3(editors-w14): ed.A11
pub(super) fn picker(app: &mut LoopcraftApp, ui: &mut Ui, project: &Project) {
    let _ = (app, ui, project);
    todo!("ed.A11")
}
