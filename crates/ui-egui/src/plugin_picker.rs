//! The plugin picker overlay.

use egui::Ui;
use serde_json::Value;

use crate::LoopcraftApp;

/// The plugin picker's body: takes the trimmed, lower-cased search and returns the command of the
/// plugin picked.
#[allow(dead_code)] // P3(rack-mixer-w10): rm.A9
pub(crate) fn show(app: &mut LoopcraftApp, ui: &mut Ui, query: &str) -> Option<(&'static str, Value)> {
    let _ = (app, ui, query);
    todo!("rm.A9")
}
