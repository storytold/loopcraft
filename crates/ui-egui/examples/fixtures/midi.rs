//! The MIDI fixture of the snapshot example: shared state behind the MIDI input and output
//! hosts, selected by `--midi-fixture <json>`. The step methods attach it through the app's
//! `attach_*` methods, as production attaches on the step.

use loopcraft_ui_egui::LoopcraftApp;

/// MIDI port state shared by the fixture's input and output hosts.
#[derive(Clone)]
#[allow(dead_code)] // P3(settings-performance-w8): sp.A8
pub struct MidiFixture {}

#[allow(dead_code)] // P3(settings-performance-w8): sp.A8
impl MidiFixture {
    /// The fixture for `spec`, or `None` for a `null` spec.
    pub fn install(spec: &serde_json::Value) -> Option<Self> {
        let _ = spec;
        todo!("sp.A8")
    }

    /// Answers the step method `method` (`harness.attachMidiInput`, `harness.attachMidiOutput`),
    /// or `None` when it is not this fixture's.
    pub fn handle(&mut self, app: &mut LoopcraftApp, method: &str, params: &serde_json::Value) -> Option<Result<serde_json::Value, String>> {
        let _ = (app, method, params);
        todo!("sp.A8")
    }
}
