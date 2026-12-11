//! Plugin delay compensation, the Maximizer's look-ahead that needs it, and the Peak Controller.

use super::tests_more::{plugin_with, rms, sine, through};
use super::*;
use loopcraft_dsp::gain_to_db;
use loopcraft_project::{Channel, EffectSlot, Note, Plugin, PluginKind, STEP, Send, maximizer as mx, peak_controller as pk};

const RATE: u32 = 44100;
/// Five milliseconds at [`RATE`], as the Maximizer rounds them.
const AHEAD: usize = 221;

fn slot(plugin: Plugin) -> EffectSlot {
    EffectSlot { plugin, ..EffectSlot::default() }
}

/// A Maximizer that leaves what is under full scale as it is, looking `ms` ahead.
fn ahead(ms: f32) -> EffectSlot {
    slot(plugin_with(PluginKind::Maximizer, &[(mx::GAIN, 0.0), (mx::CEILING, 0.0), (mx::LOOKAHEAD, ms)]))
}

fn beats() -> Vec<Note> {
    (0..4).map(|beat| Note { start: beat * 4 * STEP, ..Note::default() }).collect()
}

/// Two samplers that play the same click on every beat, one into mixer track 1 and one into 2.
fn clicks() -> (Project, Arc<SampleBank>) {
    let mut p = Project { tempo: 120.0, ..Project::default() };
    for insert in [1, 2] {
        let plugin = Plugin { sample: "click".into(), ..Plugin::new(PluginKind::Sampler) };
        let ch = p.add_channel(Channel { plugin, insert, volume: 0.4, ..Channel::default() });
        p.patterns[0].notes.insert(p.channels[ch].id, beats());
    }
    let mut bank = SampleBank::new();
    let click = (0..64).map(|i| f32::from(u8::from(i == 8))).collect();
    bank.insert("click".into(), Arc::new(AudioBuffer { sample_rate: RATE, channels: vec![click] }));
    (p, Arc::new(bank))
}

fn offline(p: &Project, bank: &Arc<SampleBank>) -> AudioBuffer {
    render_offline(Arc::new(p.clone()), bank.clone(), RATE, PlayMode::Pattern(0), 0.25)
}

fn latency(p: &Project) -> usize {
    Renderer::new(Arc::new(p.clone()), Arc::new(SampleBank::new()), RATE as f32).latency()
}

/// The furthest two renders are apart over the bar they both hold.
fn apart(a: &AudioBuffer, b: &AudioBuffer) -> f32 {
    assert!(a.frames().min(b.frames()) >= 2 * RATE as usize, "{} {}", a.frames(), b.frames());
    a.channels.iter().zip(&b.channels).flat_map(|(a, b)| a.iter().zip(b)).fold(0.0f32, |far, (a, b)| far.max((a - b).abs()))
}

fn peak(x: &[f32]) -> f32 {
    x.iter().fold(0.0f32, |m, s| m.max(s.abs()))
}

#[test]
fn what_is_played_together_sounds_together_whatever_looks_ahead_on_its_way() {
    let (plain, bank) = clicks();
    let reference = offline(&plain, &bank);
    let top = peak(&reference.channels[0]);
    // The two clicks land on one sample: four beats, a few samples each, and nothing between.
    let lit = |out: &AudioBuffer| out.channels[0].iter().filter(|s| s.abs() > top * 0.05).count();
    assert!(top > 0.5 && lit(&reference) <= 16, "{top} {}", lit(&reference));
    assert_eq!((latency(&plain), pdc::Plan::of(&plain, RATE as f32) == pdc::Plan::default()), (0, true));

    type Edit = fn(&mut Project);
    let cases: [(&str, usize, Edit); 5] = [
        ("one of the two tracks", AHEAD, |p| p.mixer[1].effects = vec![ahead(5.0)]),
        ("the master", AHEAD, |p| p.mixer[0].effects = vec![ahead(5.0)]),
        ("two in one chain, and the master", 3 * AHEAD, |p| {
            p.mixer[2].effects = vec![ahead(5.0), ahead(5.0)];
            p.mixer[0].effects = vec![ahead(5.0)];
        }),
        ("a send into a track that looks ahead too, beside a shorter way", 2 * AHEAD, |p| {
            p.mixer[1].effects = vec![ahead(5.0)];
            (p.mixer[1].to_master, p.mixer[1].sends) = (false, vec![Send { to: 3, level: 1.0, sidechain: false }]);
            p.mixer[3].effects = vec![ahead(5.0)];
            p.mixer[2].effects = vec![ahead(2.0)];
        }),
        ("an effect that is switched off delays nothing", 0, |p| p.mixer[1].effects = vec![EffectSlot { enabled: false, ..ahead(5.0) }]),
    ];
    for (what, late, edit) in cases {
        let mut p = plain.clone();
        edit(&mut p);
        assert_eq!(latency(&p), late, "{what}");
        // The export starts where it does without the delay, and the clicks are still one click.
        let out = offline(&p, &bank);
        assert!(apart(&out, &reference) < 1e-6 && lit(&out) == lit(&reference), "{what}: {} apart, {} lit", apart(&out, &reference), lit(&out));
        // A bounce of a span is cut the same way, and is as long as the span.
        let (span, body) = render_span(Arc::new(p), bank.clone(), RATE, PlayMode::Pattern(0), None, 0.0);
        assert!(body == 2 * RATE as usize && span.frames() >= body && apart(&span, &reference) < 1e-6, "{what}: a span of {body}");
    }
}

#[test]
fn a_sidechain_key_stays_with_what_it_ducks() {
    // A kick heard nowhere keys a compressor on a pad's track, as in the sidechain test.
    let mut p = Project { tempo: 120.0, ..Project::default() };
    let kick = p.channels[0].id;
    p.patterns[0].notes.insert(kick, beats());
    let pad = p.add_channel(Channel { plugin: Plugin::new(PluginKind::TripleOsc), insert: 2, ..Channel::default() });
    p.patterns[0].notes.insert(p.channels[pad].id, vec![Note { len: 16 * STEP, ..Note::default() }]);
    p.mixer[2].effects = vec![slot(plugin_with(PluginKind::Compressor, &[(0, -16.0), (1, 20.0), (2, 1.0), (3, 40.0), (5, 1.0)]))];
    let bank = Arc::new(SampleBank::new());
    let alone = offline(&p, &bank);
    (p.mixer[1].to_master, p.mixer[1].sends) = (false, vec![Send { to: 2, level: 1.0, sidechain: true }]);
    let ducked = offline(&p, &bank);
    assert!(apart(&ducked, &alone) > 0.05, "the key ducks the pad");
    // The key comes late, or the pad does (after its compressor), or both by different amounts:
    // the pad is ducked where it was.
    for (key, pad) in [(5.0, 0.0), (0.0, 5.0), (5.0, 2.0), (2.0, 5.0)] {
        let mut late = p.clone();
        late.mixer[1].effects = vec![ahead(key)];
        late.mixer[2].effects.push(ahead(pad));
        assert!(latency(&late) > 0);
        assert!(apart(&offline(&late, &bank), &ducked) < 1e-5, "key {key} ms, pad {pad} ms: {}", apart(&offline(&late, &bank), &ducked));
    }
}

#[test]
fn the_metronome_waits_with_the_mix_and_the_delays_are_staged_not_made_in_a_block() {
    let (mut p, bank) = clicks();
    let first_click = |p: &Project| {
        let mut r = Renderer::new(Arc::new(p.clone()), Arc::new(SampleBank::new()), RATE as f32);
        r.metronome = true;
        r.play();
        let mut block = [0.0f32; 2048];
        r.render(&mut block);
        block.iter().position(|s| *s != 0.0).unwrap() / 2
    };
    let early = first_click(&p);
    p.mixer[0].effects = vec![ahead(5.0)];
    p.mixer[1].effects = vec![ahead(5.0)];
    assert_eq!(first_click(&p), early + 2 * AHEAD);

    // Looping, warm: nothing is allocated, nor when the delays change under it, which is staged.
    let mut r = Renderer::new(Arc::new(p.clone()), bank, RATE as f32);
    r.play();
    let mut block = [0.0f32; 512];
    let mut play = |r: &mut Renderer| (0..800).for_each(|_| r.render(&mut block));
    play(&mut r);
    let warm = r.load.allocations;
    play(&mut r);
    p.mixer[1].effects = vec![ahead(10.0), ahead(1.0)];
    p.mixer[2].sends = vec![Send { to: 1, level: 0.5, sidechain: false }];
    r.set_project(Arc::new(p.clone()));
    play(&mut r);
    assert_eq!((r.load.allocations, r.latency()), (warm, AHEAD + 441 + 44));
    // Back to no delay at all: the renderer is the one it was before effects looked ahead.
    p.mixer.iter_mut().for_each(|insert| insert.effects.clear());
    r.set_project(Arc::new(p));
    play(&mut r);
    assert_eq!((r.load.allocations, r.latency()), (warm, 0));
}

/// The highest level of `x` between its samples, as the loudness meter reads true peak.
fn true_peak(x: &[f32]) -> f32 {
    let mut between = meter::TruePeak::default();
    x.iter().fold(0.0f32, |top, s| top.max(between.push(*s)).max(s.abs()))
}

/// What of `x` is not its sine at `hz`, over that sine: `x` must hold whole periods of it.
fn distortion(x: &[f32], hz: f32) -> f32 {
    let wave = |i: usize| (std::f64::consts::TAU * f64::from(hz) * i as f64 / f64::from(RATE)).sin_cos();
    let (sin, cos) = x.iter().enumerate().fold((0.0, 0.0), |(sin, cos), (i, s)| (sin + f64::from(*s) * wave(i).0, cos + f64::from(*s) * wave(i).1));
    let (sin, cos) = (2.0 * sin / x.len() as f64, 2.0 * cos / x.len() as f64);
    let rest: Vec<f32> = x.iter().enumerate().map(|(i, s)| (f64::from(*s) - sin * wave(i).0 - cos * wave(i).1) as f32).collect();
    rms(&rest) / (sin.hypot(cos) as f32 * std::f32::consts::FRAC_1_SQRT_2)
}

/// A full-scale tone at two fifths of the rate, set so that no sample falls near a crest: the
/// samples top out half a dB under its amplitude, 1, which is its true peak.
fn crests_between(frames: usize) -> Vec<f32> {
    let phase = std::f32::consts::FRAC_PI_2 + std::f32::consts::PI / 10.0;
    (0..frames).map(|i| (std::f32::consts::TAU * 0.4 * (i % 5) as f32 + phase).sin()).collect()
}

#[test]
fn true_peak_reads_the_crests_a_bright_tone_hides_between_its_samples() {
    let tone = crests_between(4410);
    // Read once the interpolator holds nothing but the tone: it rings for its first samples.
    let mut between = meter::TruePeak::default();
    for s in &tone[..64] {
        between.push(*s);
    }
    let read = tone[64..].iter().fold(0.0f32, |top, s| top.max(between.push(*s)));
    let sampled = peak(&tone);
    assert!(sampled < 0.96, "the samples miss the crests: {sampled}");
    assert!(read > sampled * 1.03 && read < 1.05, "{read} for samples up to {sampled}");
}

#[test]
fn a_maximizer_holds_a_bright_tone_under_its_ceiling_wherever_its_samples_fall() {
    let tone = crests_between(88200);
    for ceiling in [-0.3, -1.0, -6.0] {
        for ms in [0.0, 5.0] {
            let out = through(plugin_with(PluginKind::Maximizer, &[(mx::GAIN, 6.0), (mx::CEILING, ceiling), (mx::LOOKAHEAD, ms)]), &tone);
            // Settled, the gain holds still and out comes the tone, whose crest is its RMS times
            // the square root of two, measured without any interpolator.
            let crest = rms(&out[44100..]) * std::f32::consts::SQRT_2;
            assert!(crest <= db_to_gain(ceiling) * 1.003, "{ceiling} dB, {ms} ms: a crest at {} dB", gain_to_db(crest));
            assert!(crest > db_to_gain(ceiling) * 0.9, "and it gets near the ceiling: {} dB", gain_to_db(crest));
        }
    }
}

#[test]
fn a_maximizer_that_looks_ahead_holds_the_peaks_between_the_samples_and_distorts_less() {
    let maximizer = |ms: f32, gain: f32, ceiling: f32, input: &[f32]| {
        through(plugin_with(PluginKind::Maximizer, &[(mx::GAIN, gain), (mx::CEILING, ceiling), (mx::LOOKAHEAD, ms)]), input)
    };
    // The signals of the test without look-ahead.
    let mut noise = loopcraft_dsp::Noise(12345);
    let white: Vec<f32> = (0..88200).map(|_| noise.next()).collect();
    let bursts: Vec<f32> = sine(1000.0, 1.0, 88200).iter().enumerate().map(|(i, s)| if (i / 4410) % 2 == 0 { *s } else { 0.0 }).collect();
    let clicks: Vec<f32> = (0..44100).map(|i| if i % 1000 == 0 { 1.0 } else { 0.0 }).collect();
    let between: Vec<f32> = (0..44100).map(|i| (std::f32::consts::TAU * ((i % 4) as f32 / 4.0 + 0.125)).sin()).collect();
    let mut passed = 0;
    for ceiling in [0.0, -0.3, -6.0, -12.0] {
        let top = db_to_gain(ceiling);
        for gain in [0.0, 12.0, 24.0] {
            for input in [&white, &bursts, &clicks, &sine(40.0, 1.0, 44100), &between] {
                for ms in [1.0, 5.0, 20.0] {
                    let out = maximizer(ms, gain, ceiling, input);
                    assert!(out.iter().all(|s| s.is_finite()) && peak(&out) <= top, "{gain} dB into {ceiling} dB, {ms} ms: {}", peak(&out));
                    // (The gain still moves a little under the interpolator's twelve samples: two hundredths of a dB.)
                    assert!(true_peak(&out) <= top * db_to_gain(0.02), "{gain} dB into {ceiling} dB, {ms} ms: a true peak of {} over {top}", true_peak(&out));
                    assert!(peak(&out) > top * 0.5, "and it gets there: {}", peak(&out));
                }
                // Without, what it only sees six samples late has passed by then.
                passed += usize::from(true_peak(&maximizer(0.0, gain, ceiling, input)) > top * 1.01);
            }
        }
    }
    assert!(passed >= 30, "{passed}");

    // What is under the ceiling comes out as it went in, at its gain, as late as the look-ahead.
    let quiet = sine(440.0, 0.1, 44100);
    let lifted = maximizer(5.0, 6.0, -0.3, &quiet);
    assert!(lifted[..AHEAD].iter().all(|s| *s == 0.0));
    assert!(lifted[AHEAD..].iter().zip(&quiet).all(|(a, b)| (a - b * db_to_gain(6.0)).abs() < 1e-6));
    // The dry part of a slot's mix is as late as the wet: the two never comb.
    let half = EffectSlot { mix: 0.5, ..ahead(5.0) };
    let mut chain = fx::FxChain::new(std::slice::from_ref(&half), RATE as f32);
    let (mut l, mut r) = (quiet.clone(), quiet.clone());
    chain.process(std::slice::from_ref(&half), &mut l, &mut r, &Default::default(), &Impulses::default(), RATE as f32, 120.0);
    assert!(l[AHEAD..].iter().zip(&quiet).all(|(a, b)| (a - b).abs() < 1e-6));

    // A sine pushed 12 dB into the ceiling: the gain glides where it stepped, and less of what
    // comes out is not the sine. Lower still with more to look ahead by.
    // Most where the release lets the gain move inside a period; high up there was little to begin with.
    for (hz, of) in [(50.0, 0.7), (100.0, 0.7), (441.0, 0.7), (2205.0, 1.0)] {
        let pushed = |ms: f32| distortion(&maximizer(ms, 12.0, -0.3, &sine(hz, 1.0, 88200))[44100..], hz);
        let (stepped, glided, further) = (pushed(0.0), pushed(5.0), pushed(20.0));
        assert!(glided < stepped * of && further <= glided * 1.05, "{hz} Hz: {stepped} without, {glided} with 5 ms, {further} with 20 ms");
    }
}

/// A kick on mixer track 1 that is heard nowhere (its Peak Controller mutes it) and a held pad
/// on track 2, whose level the controller drives when it is linked.
fn pumped(link: Option<Target>) -> Project {
    let mut p = Project { tempo: 120.0, ..Project::default() };
    let kick = p.channels[0].id;
    p.patterns[0].notes.insert(kick, beats());
    let pad = p.add_channel(Channel { plugin: Plugin::new(PluginKind::TripleOsc), insert: 2, ..Channel::default() });
    p.patterns[0].notes.insert(p.channels[pad].id, vec![Note { len: 16 * STEP, ..Note::default() }]);
    let follower = plugin_with(PluginKind::PeakController, &[(pk::ATTACK, 1.0), (pk::RELEASE, 60.0), (pk::BASE, 0.8), (pk::AMOUNT, -1.0), (pk::MUTE, 1.0)]);
    p.mixer[1].effects = vec![EffectSlot { link, ..slot(follower) }];
    p
}

#[test]
fn a_peak_controller_ducks_another_track_on_every_hit_and_lets_it_back_up() {
    let bank = Arc::new(SampleBank::new());
    let energy = |out: &AudioBuffer, from: f64, to: f64| out.channels[0][(from * 44100.0) as usize..(to * 44100.0) as usize].iter().map(|s| s * s).sum::<f32>();
    let alone = offline(&pumped(None), &bank);
    assert!(energy(&alone, 0.02, 0.07) > 0.1, "unlinked, the pad plays untouched and the kick is muted");
    // No compressor, no automation clip, pattern mode: the controller alone moves the fader.
    let project = pumped(Some(Target::InsertVolume { insert: 2 }));
    assert!(project.clips.is_empty() && project.automation.is_empty());
    let ducked = offline(&project, &bank);
    for beat in 0..4 {
        let t = f64::from(beat) * 0.5;
        assert!(energy(&ducked, t + 0.02, t + 0.07) * 4.0 < energy(&alone, t + 0.02, t + 0.07), "ducked on beat {beat}");
        let (back, was) = (energy(&ducked, t + 0.44, t + 0.49), energy(&alone, t + 0.44, t + 0.49));
        assert!(back > was * 0.7 && back < was * 1.01, "back up before beat {}: {back} of {was}", beat + 1);
    }
    // The project itself is not written to, and a bounce is the same twice.
    assert_eq!(project.mixer[2].volume, 1.0);
    assert_eq!(fingerprint(&ducked), fingerprint(&offline(&project, &bank)));

    // Its amount turned the other way, the hits lift what the base holds down.
    let mut lifted = project.clone();
    for (param, value) in [(pk::BASE, 0.2), (pk::AMOUNT, 1.0)] {
        lifted.mixer[1].effects[0].plugin.set(param, value);
    }
    let lifted = offline(&lifted, &bank);
    assert!(energy(&lifted, 0.02, 0.07) > energy(&lifted, 0.44, 0.49) * 4.0);
    // Switched off, or with its target gone, it drives nothing; unmuted, the kick passes as it came.
    for unlinked in
        [|p: &mut Project| p.mixer[1].effects[0].enabled = false, |p: &mut Project| p.mixer[1].effects[0].link = Some(Target::InsertVolume { insert: 99 })]
    {
        let mut p = project.clone();
        unlinked(&mut p);
        let out = offline(&p, &bank);
        assert!(energy(&out, 0.02, 0.07) >= energy(&alone, 0.02, 0.07));
    }
    let mut heard = pumped(None);
    heard.mixer[1].effects[0].plugin.set(pk::MUTE, 0.0);
    let mut bare = heard.clone();
    bare.mixer[1].effects.clear();
    assert_eq!(fingerprint(&offline(&heard, &bank)), fingerprint(&offline(&bare, &bank)));

    // The live output: one block behind the hit, never allocating once warm.
    let mut r = Renderer::new(Arc::new(project), bank, RATE as f32);
    r.play();
    let mut block = [0.0f32; 512];
    let mut play = |r: &mut Renderer| (0..400).for_each(|_| r.render(&mut block));
    play(&mut r);
    let warm = r.load.allocations;
    play(&mut r);
    assert_eq!(r.load.allocations, warm);
}
