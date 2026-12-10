//! The plugin picker overlay.

use egui::Ui;
use serde_json::Value;

use crate::LoopcraftApp;

/// The plugin picker's body: the `IconPicker` filters its own search field, and the command of
/// the plugin picked comes back.
#[allow(dead_code)] // P3(rack-mixer-w10): rm.A9
pub(crate) fn show(app: &mut LoopcraftApp, ui: &mut Ui) -> Option<(&'static str, Value)> {
    let _ = (app, ui);
    todo!("rm.A9")
}
