//! Track header data for the playlist's track stack, and the commands its events run.

use craft::timeline::ui::stack::TrackEvent;
use egui::Ui;
use loopcraft_project::Project;

use crate::LoopcraftApp;

/// Owns the track names and actions that each `craft::timeline::TrackInfo` borrows.
#[allow(dead_code)] // P3(editors-w14): ed.A12
pub(super) struct TrackRows {
    names: Vec<String>,
}

/// The rows of the project's tracks; `armed` is the track armed for recording.
#[allow(dead_code)] // P3(editors-w14): ed.A12
pub(super) fn rows(project: &Project, armed: Option<usize>) -> TrackRows {
    let _ = (project, armed);
    todo!("ed.A12")
}

/// Runs the command of a track header event.
#[allow(dead_code)] // P3(editors-w14): ed.A12
pub(super) fn events(app: &mut LoopcraftApp, project: &Project, event: &TrackEvent, track: usize) {
    let _ = (app, project, event, track);
    todo!("ed.A12")
}

/// Runs the mute and lock switch edits that the stack reports as `CollectionEvent::Toggle`.
#[allow(dead_code)] // P3(editors-w14): ed.A12
pub(super) fn toggled(app: &mut LoopcraftApp, project: &Project, edit: &craft::behavior::EditEvent<craft::ui::contract::ToggleEdit<craft::timeline::TrackId>>) {
    let _ = (app, project, edit);
    todo!("ed.A12")
}

/// The track's context menu.
#[allow(dead_code)] // P3(editors-w14): ed.A12
pub(super) fn menu(app: &mut LoopcraftApp, ui: &mut Ui, project: &Project, track: usize) {
    let _ = (app, ui, project, track);
    todo!("ed.A12")
}
