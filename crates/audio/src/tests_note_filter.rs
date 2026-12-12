//! A note's own filter cutoff and resonance: they move the filter of an instrument that has one,
//! as the note starts, and leave an instrument without a filter sounding as it did.

use super::*;
use loopcraft_project::{Channel, Clip, Note, Plugin, PluginKind, sampler as sm};

const SR: u32 = 24000;

/// A beat of `kind` (its parameters `set`) playing one note with the filter shifts `cutoff` and `resonance`.
fn render(kind: PluginKind, set: &[(usize, f32)], cutoff: f32, resonance: f32) -> Vec<f32> {
    let mut p = Project { tempo: 120.0, ..Project::default() };
    p.patterns[0].notes.clear();
    let mut plugin = Plugin::new(kind);
    plugin.sample = "noise".into();
    for (index, value) in set {
        plugin.set(*index, *value);
    }
    let ch = p.add_channel(Channel { plugin, ..Channel::default() });
    let id = p.channels[ch].id;
    p.patterns[0].notes.insert(id, vec![Note { key: 48, start: 0, len: 96, cutoff, resonance, ..Note::default() }]);
    p.clips.push(Clip { track: 0, start: 0, len: 96, offset: 0, source: ClipSource::Pattern { index: 0 }, muted: false, group: 0, audio: Default::default() });
    let mut bank = SampleBank::new();
    // A second of white noise for the sampler.
    let mut x = 1u32;
    let noise = (0..SR).map(|_| {
        x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (x >> 8) as f32 / (1u32 << 23) as f32 - 1.0
    });
    bank.insert("noise".into(), Arc::new(AudioBuffer { sample_rate: SR, channels: vec![noise.collect()] }));
    let out = render_offline(Arc::new(p), Arc::new(bank), SR, PlayMode::Song, 0.0).channels[0].clone();
    assert!(out.iter().all(|s| s.is_finite() && s.abs() <= 1.0), "{kind:?}");
    out
}

/// How much of the energy of the note's middle is in its sample-to-sample movement: its highs.
fn brightness(left: &[f32]) -> f32 {
    let part = &left[SR as usize / 8..SR as usize / 4];
    let moved: f32 = part.windows(2).map(|w| (w[1] - w[0]).powi(2)).sum();
    moved / part.iter().map(|s| s * s).sum::<f32>().max(1e-9)
}

#[test]
fn a_lower_cutoff_takes_highs_off_every_instrument_with_a_filter() {
    let filtered: [(PluginKind, &[(usize, f32)]); 5] = [
        (PluginKind::TripleOsc, &[]),
        (PluginKind::SuperSaw, &[]),
        (PluginKind::Wavetable, &[]),
        (PluginKind::BassLine, &[]),
        (PluginKind::Sampler, &[(sm::FILTER, 1.0)]),
    ];
    for (kind, set) in filtered {
        let (bright, dull) = (brightness(&render(kind, set, 0.0, 0.0)), brightness(&render(kind, set, -0.5, 0.0)));
        assert!(dull > 0.0 && dull < 0.7 * bright, "{kind:?}: {dull} {bright}");
    }
}

#[test]
fn resonance_changes_the_sound_of_a_filtered_note() {
    let set = [(loopcraft_project::osc3::CUTOFF, 0.5)];
    assert_ne!(render(PluginKind::TripleOsc, &set, 0.0, 0.0), render(PluginKind::TripleOsc, &set, 0.0, 0.9));
}

#[test]
fn instruments_without_a_filter_ignore_the_notes_filter() {
    for kind in [PluginKind::Fm, PluginKind::Pluck, PluginKind::DrumSynth] {
        assert_eq!(render(kind, &[], 0.0, 0.0), render(kind, &[], -1.0, 1.0), "{kind:?}");
    }
}
