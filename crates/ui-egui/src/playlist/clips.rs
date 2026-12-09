//! Clip lane data for one track, and the commands its events run.

use craft::time::Tick;
use craft::timeline::ui::ClipLaneEvents;
use egui::Ui;
use loopcraft_project::Project;

use crate::LoopcraftApp;
use crate::autocurve;

/// Owns the clip infos, names, handles and automation lines that the lane borrows.
#[allow(dead_code)] // P3(editors-w15): ed.A13
pub(super) struct ClipLaneData {
    lines: Vec<autocurve::Line>,
}

/// The lane data of `track`.
#[allow(dead_code)] // P3(editors-w15): ed.A13
pub(super) fn lane_data(app: &mut LoopcraftApp, project: &Project, track: usize) -> ClipLaneData {
    let _ = (app, project, track);
    todo!("ed.A13")
}

/// Runs the commands of the lane's events.
#[allow(dead_code)] // P3(editors-w15): ed.A13
pub(super) fn events(app: &mut LoopcraftApp, project: &Project, events: &ClipLaneEvents, track: usize) {
    let _ = (app, project, events, track);
    todo!("ed.A13")
}

/// The clip's context menu, opened at `at`.
#[allow(dead_code)] // P3(editors-w15): ed.A13
pub(super) fn menu(app: &mut LoopcraftApp, ui: &mut Ui, project: &Project, clip: usize, at: Tick) {
    let _ = (app, ui, project, clip, at);
    todo!("ed.A13")
}
