//! The plugin-scanner fixture of the snapshot example: scanner state, the found and skipped list,
//! a loader per entry (live, failed or stopped) and the answer of `open_editor`. Selected by
//! `--plugin-fixture <json>` and attached with `attach_plugin_host`.

use loopcraft_ui_egui::PluginHost;

/// The host the fixture describes, or `None` for a `null` spec.
#[allow(dead_code)] // P3(rack-mixer-w10): rm.A11
pub fn install(spec: &serde_json::Value) -> Option<Box<dyn PluginHost>> {
    let _ = spec;
    todo!("rm.A11")
}
