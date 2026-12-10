//! What the desk bar keeps of the engine from frame to frame: the load well's readings of the audio
//! thread's load, the memory the app held when it last looked, and whether the well shows the
//! voices and rates instead of the load. All of it is read off the audio thread, from the snapshot
//! of the renderer a frame takes anyway; `desk.rs` draws it.

/// The readings the load graph keeps, one column each, and how far apart they are taken.
pub const READINGS: usize = 30;
const EVERY_SECS: f64 = 0.5;
/// Above this share of its time the audio thread is close to dropping out: the warning tone.
pub const WARN: f32 = 0.8;

/// What the load well keeps from frame to frame.
pub(crate) struct LoadMeter {
    /// The last readings of the load, oldest first.
    readings: Vec<f32>,
    /// When the last was taken (on egui's clock), and the memory the app held then, in MB.
    taken: f64,
    memory: Option<f64>,
    /// The well shows the voices, the sample rate and the frame rate instead of the load.
    pub details: bool,
}

impl Default for LoadMeter {
    fn default() -> Self {
        LoadMeter { readings: Vec::with_capacity(READINGS), taken: f64::NEG_INFINITY, memory: None, details: false }
    }
}

impl LoadMeter {
    /// Keeps `load` as the newest reading; the oldest goes once there are [`READINGS`].
    pub fn push(&mut self, load: f32) {
        if self.readings.len() == READINGS {
            self.readings.remove(0);
        }
        self.readings.push(load);
    }

    /// Takes a reading of `load`, and of the memory, when [`EVERY_SECS`] have passed since the last.
    /// A second pass of a frame reads the same `now`, so it takes no second reading.
    pub(crate) fn sample(&mut self, now: f64, load: f32) {
        if now - self.taken >= EVERY_SECS {
            self.taken = now;
            self.push(load);
            self.memory = loopcraft_engine::memory_mb();
        }
    }

    /// The last readings, oldest first: what the load graph draws.
    pub fn readings(&self) -> &[f32] {
        &self.readings
    }

    /// The memory the app held at the last reading, in MB; `None` where the platform does not say.
    pub(crate) fn memory(&self) -> Option<f64> {
        self.memory
    }
}

/// A master pitch as it reads: `+35 cents`, `-700 cents`, `0 cents`.
pub(crate) fn cents(cents: f32) -> String {
    if cents == 0.0 { "0 cents".into() } else { format!("{cents:+.0} cents") }
}

#[cfg(test)]
mod tests {
    use egui::vec2;
    use loopcraft_engine::Session;
    use serde_json::json;

    use crate::rig::Rig;

    #[test]
    fn the_master_pitch_knob_tunes_by_drag_and_resets_on_a_double_click() {
        let mut rig = Rig::with(Session::default(), 0.25);
        let before = rig.value("transport.masterPitch");
        let knob = rig.rect("transport.masterPitch");
        rig.drag(knob.center(), knob.center() - vec2(0.0, 35.0));
        let up = rig.app().session.project.master_pitch;
        assert!(up > 0.0 && up == up.round(), "a drag up tunes up, in whole cents: {up}");
        assert_ne!(rig.value("transport.masterPitch"), before, "the dial reads the new pitch");
        // The whole drag is one undo step.
        rig.run("edit.undo", json!({}));
        assert_eq!((rig.app().session.project.master_pitch, rig.app().session.can_undo()), (0.0, false));
        rig.run("edit.redo", json!({}));
        assert_eq!(rig.app().session.project.master_pitch, up);
        // The reset is the dial's middle, which is no pitch at all.
        rig.double_click("transport.masterPitch");
        assert_eq!(rig.app().session.project.master_pitch, 0.0);
    }
}
