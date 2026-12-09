//! The audio capture fixture of the snapshot example: shared state behind the audio settings and
//! the recorder, selected by `--audio-fixture <json>`. The step methods attach it through the
//! app's `attach_*` methods, as production attaches on the step.

use loopcraft_ui_egui::LoopcraftApp;

/// Capture state shared by the fixture's output and input hosts.
#[derive(Clone)]
#[allow(dead_code)] // P3(settings-performance-w8): sp.A8
pub struct AudioFixture {}

#[allow(dead_code)] // P3(settings-performance-w8): sp.A8
impl AudioFixture {
    /// The fixture for `spec`, or `None` for a `null` spec.
    pub fn install(spec: &serde_json::Value) -> Option<Self> {
        let _ = spec;
        todo!("sp.A8")
    }

    /// Answers the step method `method` (`harness.attachAudioOutput`, `harness.attachAudioInput`,
    /// …), or `None` when it is not this fixture's.
    pub fn handle(&mut self, app: &mut LoopcraftApp, method: &str, params: &serde_json::Value) -> Option<Result<serde_json::Value, String>> {
        let _ = (app, method, params);
        todo!("sp.A8")
    }
}
