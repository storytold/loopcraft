//! Waveforms, envelopes, spectra and the equaliser, on the framework's plot components.

use egui::{Rect, Ui};
use loopcraft_dsp::AudioBuffer;
use loopcraft_project::Plugin;

use crate::LoopcraftApp;
use crate::plugin::Place;

/// The (low, high) peak of each of `columns` columns of `buf`.
#[allow(dead_code)] // P3(rack-mixer-w9): rm.A7
pub(crate) fn peak_columns(buf: &AudioBuffer, columns: usize) -> Vec<(f32, f32)> {
    let _ = (buf, columns);
    todo!("rm.A7")
}

/// Paints `peaks` as a waveform in `rect`, mirrored or not.
#[allow(dead_code)] // P3(rack-mixer-w9): rm.A7
pub(crate) fn waveform_from(cx: &craft::ui::primitives::ContentPainterCx<'_>, rect: Rect, peaks: &[(f32, f32)], mirrored: bool) {
    let _ = (cx, rect, peaks, mirrored);
    todo!("rm.A7")
}

/// The sampler's sample well.
#[allow(dead_code)] // P3(rack-mixer-w9): rm.A7
pub(crate) fn sample_well(app: &mut LoopcraftApp, ui: &mut Ui, target: Place, plugin: &Plugin, tag: &str) {
    let _ = (app, ui, target, plugin, tag);
    todo!("rm.A7")
}

/// A drum pad's sample well.
#[allow(dead_code)] // P3(rack-mixer-w9): rm.A7
pub(crate) fn pad_well(app: &mut LoopcraftApp, ui: &mut Ui, target: Place, plugin: &Plugin, tag: &str) {
    let _ = (app, ui, target, plugin, tag);
    todo!("rm.A7")
}

/// An envelope's plot.
#[allow(dead_code)] // P3(rack-mixer-w9): rm.A7
pub(crate) fn envelope(app: &mut LoopcraftApp, ui: &mut Ui, target: Place, plugin: &Plugin, tag: &str) {
    let _ = (app, ui, target, plugin, tag);
    todo!("rm.A7")
}

/// An analyser's spectrum.
#[allow(dead_code)] // P3(rack-mixer-w9): rm.A7
pub(crate) fn spectrum(app: &mut LoopcraftApp, ui: &mut Ui, target: Place, plugin: &Plugin, tag: &str) {
    let _ = (app, ui, target, plugin, tag);
    todo!("rm.A7")
}

/// The parametric equaliser's response plot.
#[allow(dead_code)] // P3(rack-mixer-w9): rm.A7
pub(crate) fn equalizer(app: &mut LoopcraftApp, ui: &mut Ui, target: Place, plugin: &Plugin, tag: &str) {
    let _ = (app, ui, target, plugin, tag);
    todo!("rm.A7")
}
