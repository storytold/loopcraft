//! Clip lane data for one track, and the commands its events run.

use craft::time::Tick;
use craft::timeline::ui::stack::TrackEvent;
use egui::Ui;
use loopcraft_project::Project;

use crate::LoopcraftApp;
use crate::autocurve;

/// Owns the clip infos, names, handles and automation lines that the lane borrows.
#[allow(dead_code)] // P3(editors-w15): ed.A13
pub(super) struct ClipLaneData {
    lines: Vec<autocurve::Line>,
}

#[allow(dead_code)] // P3(editors-w15): ed.A13
impl ClipLaneData {
    /// The clips of the lane, borrowed per call.
    pub(super) fn clips(&self) -> Vec<craft::timeline::ClipInfo<'_>> {
        todo!("ed.A13")
    }

    /// The value line of `clip`, if it has one.
    pub(super) fn line_of(&self, clip: craft::timeline::ClipId) -> Option<craft::timeline::ValueLineInfo<'_>> {
        let _ = clip;
        todo!("ed.A13")
    }

    /// What the lane paints inside each clip.
    pub(super) fn content(&self) -> craft::timeline::ui::ClipContent<'_> {
        todo!("ed.A13")
    }
}

/// The lane data of `track`.
#[allow(dead_code)] // P3(editors-w15): ed.A13
pub(super) fn lane_data(app: &mut LoopcraftApp, project: &Project, track: usize) -> ClipLaneData {
    let _ = (app, project, track);
    todo!("ed.A13")
}

/// Runs the commands of a track event on its clip lane.
#[allow(dead_code)] // P3(editors-w15): ed.A13
pub(super) fn events(app: &mut LoopcraftApp, project: &Project, event: &TrackEvent, track: usize) {
    let _ = (app, project, event, track);
    todo!("ed.A13")
}

/// The clip's context menu, opened at `at`.
#[allow(dead_code)] // P3(editors-w15): ed.A13
pub(super) fn menu(app: &mut LoopcraftApp, ui: &mut Ui, project: &Project, clip: usize, at: Tick) {
    let _ = (app, ui, project, clip, at);
    todo!("ed.A13")
}
