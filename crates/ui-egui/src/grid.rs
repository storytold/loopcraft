//! The music grid of the timeline editors: song, pattern and sample divisions over linear ticks.

use craft::time::{Tick, TimeRange};
use craft::timeline::{Division, TimeDivisions, TimeFormat};
use loopcraft_engine::views::Snap;
use loopcraft_project::{Project, STEP};

/// The grid of a timeline: bars, beats and steps of the project's music, or seconds in the
/// sample editor.
#[allow(dead_code)] // P3(editors-w16): ed.A1
pub(crate) struct MusicGrid {
    rate: u32,
}

#[allow(dead_code)] // P3(editors-w16): ed.A1
impl MusicGrid {
    /// Song divisions per section from the project's bars.
    pub(crate) fn song(project: &Project, snap: Snap) -> Self {
        let _ = (project, snap);
        todo!("ed.A1")
    }

    /// Pattern divisions on the base meter.
    pub(crate) fn pattern(project: &Project, snap: Snap) -> Self {
        let _ = (project, snap);
        todo!("ed.A1")
    }

    /// The sample editor's divisions in seconds.
    pub(crate) fn seconds(rate: u32) -> Self {
        let _ = rate;
        todo!("ed.A1")
    }

    /// The sample editor's divisions in bars.
    pub(crate) fn sample_bars(project: &Project, rate: u32) -> Self {
        let _ = (project, rate);
        todo!("ed.A1")
    }
}

impl TimeDivisions for MusicGrid {
    fn lines(&self, range: TimeRange, points_per_second: f64, min_gap: f32) -> Vec<Division> {
        let _ = (range, points_per_second, min_gap, self.rate);
        todo!("ed.A1")
    }

    fn cell_at(&self, t: Tick) -> TimeRange {
        let _ = t;
        todo!("ed.A1")
    }

    fn major_at(&self, t: Tick) -> TimeRange {
        let _ = t;
        todo!("ed.A1")
    }
}

/// The time format of the music timelines: linear ticks, one frame one 96-PPQ tick.
#[allow(dead_code)] // P3(editors-w16): ed.A1
pub(crate) fn format() -> TimeFormat {
    todo!("ed.A1")
}

/// The framework tick of an app tick position.
#[allow(dead_code)] // P3(editors-w16): ed.A1
pub(crate) fn tick(t: f32) -> Tick {
    let _ = t;
    todo!("ed.A1")
}

/// The app tick position of a framework tick.
#[allow(dead_code)] // P3(editors-w16): ed.A1
pub(crate) fn app_tick(t: Tick) -> f32 {
    let _ = t;
    todo!("ed.A1")
}

/// The snap grid in ticks where a beat is `beat` ticks and a bar `bar`: `auto` is the calling
/// editor's own grid. (The playlist asks for each stretch of the song with its own signature.)
pub(crate) fn snap_cell(snap: Snap, auto: u32, beat: u32, bar: u32) -> u32 {
    match snap {
        Snap::Auto => auto,
        Snap::Step => STEP,
        Snap::Beat => beat,
        Snap::Bar => bar.max(1),
        Snap::None => 1,
    }
}

/// Ticks per pixel-independent helpers shared by the playlist and the piano roll.
pub(crate) fn snap(tick: f32, grid: u32) -> u32 {
    ((tick.max(0.0) / grid as f32).floor() as u32).saturating_mul(grid)
}
