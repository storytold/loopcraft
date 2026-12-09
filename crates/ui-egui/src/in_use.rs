//! The plugins in use, as a tool window body.

use egui::Ui;

use crate::LoopcraftApp;
use crate::pickers;

/// The in-use tool body.
#[allow(dead_code)] // P3(rack-mixer-w10): rm.A9
pub(crate) fn body(app: &mut LoopcraftApp, ui: &mut Ui, tool: pickers::Tool) {
    let _ = (app, ui, tool);
    todo!("rm.A9")
}
