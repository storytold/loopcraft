//! The project picker body the picker host shows.

use egui::Ui;
use serde_json::Value;

use crate::LoopcraftApp;

/// The project picker body the picker host shows; the command of the project picked, when one is.
#[allow(dead_code)] // P3(shell-w9): sh.A13
pub(crate) fn body(app: &mut LoopcraftApp, ui: &mut Ui, query: &str) -> Option<(&'static str, Value)> {
    let _ = (app, ui, query);
    todo!("sh.A13")
}
