//! The File settings tool window: search folders, backups and where files go.

use std::sync::Arc;

use egui::Ui;

use crate::LoopcraftApp;

/// The File settings tool-window body: `Location` rows, number fields with formatted text,
/// search folders and backups lists.
#[allow(dead_code)] // P3(browser-w7): br.A10
pub(crate) fn body(app: &mut LoopcraftApp, ui: &mut Ui) {
    let _ = (app, ui);
    todo!("br.A10")
}

/// The backup list, read again when it is a second old by `app.now` while the window shows: disk
/// state polled at production's rate.
#[derive(Default)]
#[allow(dead_code)] // P3(browser-w7): br.A11
pub(crate) struct State {
    read: f64,
    list: Arc<Vec<loopcraft_engine::workspace::Backup>>,
}
