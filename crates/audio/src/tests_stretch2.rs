//! Stretched audio clips under a tempo curve: their beats stay on the grid, and the copy made
//! along the curve is kept until the curve or the clip changes. And the convolution reverb: a new
//! response is gone over to without a step, and the mix leaves the tail to ring out.

use super::tests::biggest_step;
use super::tests_more::rms;
use super::*;
use loopcraft_project::{AutoPoint, AutomationClip, Channel, Clip, EffectSlot, PPQ, Plugin, PluginKind, TEMPO_RANGE, convolution as cv, sampler};

const SR: u32 = 48000;
/// The sample: a click on each of eight beats at 100 BPM, at 24 kHz.
const BEATS: u32 = 8;
const BEAT_FRAMES: usize = 14400;

fn clip(track: usize, start: u32, len: u32, source: ClipSource) -> Clip {
    Clip { track, start, len, offset: 0, source, muted: false, group: 0, audio: Default::default() }
}

/// A song at 130 BPM with the click sample as an audio clip from its start, stretched to tempo at
/// `quality`, and, given one, a tempo curve along the clip from the first to the second BPM.
fn song(quality: f32, ramp: Option<(f32, f32)>) -> (Project, Arc<SampleBank>) {
    let mut p = Project::default();
    let mut plugin = Plugin { sample: "clicks".into(), ..Plugin::new(PluginKind::Sampler) };
    for (param, value) in [(sampler::STRETCH, 1.0), (sampler::TEMPO, 100.0), (sampler::QUALITY, quality)] {
        assert!(plugin.set(param, value));
    }
    let ch = p.add_channel(Channel { plugin, volume: 1.0, ..Channel::default() }).unwrap();
    p.clips.push(clip(0, 0, BEATS * PPQ, ClipSource::Audio { channel: p.channels[ch].id }));
    if let Some((from, to)) = ramp {
        let value = |bpm: f32| (bpm - TEMPO_RANGE.0) / (TEMPO_RANGE.1 - TEMPO_RANGE.0);
        let points = vec![AutoPoint::at(0, value(from)), AutoPoint::at(BEATS * PPQ, value(to))];
        p.automation.push(AutomationClip { target: Target::Tempo, points, ..AutomationClip::default() });
        p.clips.push(clip(1, 0, BEATS * PPQ, ClipSource::Automation { index: 0 }));
    }
    let mut clicks = vec![0.0f32; BEATS as usize * BEAT_FRAMES];
    for beat in 0..BEATS as usize {
        for (i, s) in clicks.iter_mut().skip(beat * BEAT_FRAMES).take(48).enumerate() {
            *s = if i % 2 == 0 { 0.8 } else { -0.8 };
        }
    }
    let mut bank = SampleBank::new();
    bank.insert("clicks".into(), Arc::new(AudioBuffer { sample_rate: 24000, channels: vec![clicks] }));
    (p, Arc::new(bank))
}

/// Where the clicks of a render start, in seconds: the first loud frame after 50 ms of quiet.
fn clicks(out: &AudioBuffer) -> Vec<f64> {
    let (mut found, mut quiet) = (Vec::new(), usize::MAX);
    for (i, s) in out.channels[0].iter().enumerate() {
        if s.abs() > 0.1 {
            if quiet > out.sample_rate as usize / 20 {
                found.push(i as f64 / f64::from(out.sample_rate));
            }
            quiet = 0;
        } else {
            quiet = quiet.saturating_add(1);
        }
    }
    found
}

/// The copy the song's audio clip plays under its tempo curve, if it has one.
fn copy(stretched: &Stretched, p: &Project) -> Option<Arc<AudioBuffer>> {
    let clip = p.clips.first()?;
    let ClipSource::Audio { channel } = clip.source else { return None };
    stretched.clip(channel, clip, 0.0).map(|(audio, _)| audio.clone())
}

/// The song played once through `r`, as an offline render plays it.
fn played(mut r: Renderer) -> AudioBuffer {
    (r.mode, r.looping) = (PlayMode::Song, false);
    r.play();
    let (mut out, mut block) = (AudioBuffer { sample_rate: SR, channels: vec![Vec::new()] }, [0.0f32; 2048]);
    while r.playing {
        r.render(&mut block);
        out.channels[0].extend(block.as_chunks::<2>().0.iter().map(|f| f[0]));
    }
    out
}

/// How far the worst of the eight clicks of a render is from its beat of `p`, in seconds.
fn off_the_grid(out: &AudioBuffer, p: &Project) -> f64 {
    let found = clicks(out);
    assert_eq!(found.len(), BEATS as usize, "{found:?}");
    (0..BEATS).zip(&found).map(|(beat, at)| (at - song_secs(p, f64::from(beat * PPQ))).abs()).fold(0.0, f64::max)
}

#[test]
fn a_stretched_clip_under_a_tempo_ramp_lands_every_beat_on_the_grid() {
    // A tonal stretch puts a click anywhere within the reach of its search (half a 20 ms hop), ramp or none.
    for (quality, within) in [(1.0, 0.001), (0.0, 0.02)] {
        let (p, bank) = song(quality, Some((60.0, 120.0)));
        let off = off_the_grid(&render_offline(Arc::new(p.clone()), bank.clone(), SR, PlayMode::Song, 0.0), &p);
        println!("quality {quality}: the worst click is {:.3} ms off its beat", off * 1000.0);
        assert!(off < within, "quality {quality}: {off} s off");

        // With only the stored tempo's copy to play, as it was: the clicks run away from the beats.
        let mut r = Renderer::new(Arc::new(p.clone()), bank.clone(), SR as f32);
        r.set_stretched(Arc::new(Stretched::build(&song(quality, None).0, &bank, &Stretched::default())));
        assert!(copy(&r.stretched, &p).is_none());
        let before = off_the_grid(&played(r), &p);
        println!("quality {quality}: left at the stored tempo it was {:.0} ms off", before * 1000.0);
        assert!(before > 0.5, "{before}");
    }
}

#[test]
fn a_clip_at_a_steady_tempo_plays_the_copy_it_always_did() {
    // No tempo curve, and one that ends where the clip starts: the clip has no copy of its own.
    let (steady, bank) = song(0.0, None);
    let made = Stretched::build(&steady, &bank, &Stretched::default());
    assert!(copy(&made, &steady).is_none() && made.fits(&steady, &bank));
    let out = render_offline(Arc::new(steady.clone()), bank.clone(), SR, PlayMode::Song, 0.0);
    println!("steady, tonal: the worst click is {:.3} ms off its beat", off_the_grid(&out, &steady) * 1000.0);
    assert!(off_the_grid(&out, &steady) < 0.02);

    let (mut apart, _) = song(0.0, Some((60.0, 120.0)));
    apart.clips[0].start = BEATS * PPQ;
    let made = Stretched::build(&apart, &bank, &Stretched::default());
    assert!(copy(&made, &apart).is_none() && made.fits(&apart, &bank) && made.fits(&steady, &bank));
    // So what it plays after the ramp is the steady song, sample for sample.
    let late = render_offline(Arc::new(apart.clone()), bank, SR, PlayMode::Song, 0.0);
    let first = |x: &AudioBuffer| x.channels[0].iter().position(|s| s.abs() > 0.1).unwrap();
    let (from, was) = (first(&late), first(&out));
    assert!(late.channels[0][from..from + 3 * SR as usize] == out.channels[0][was..was + 3 * SR as usize]);
}

#[test]
fn the_copy_along_a_curve_is_made_once_and_again_when_the_curve_or_the_clip_moves() {
    let (mut p, bank) = song(1.0, Some((60.0, 120.0)));
    let mut r = Renderer::new(Arc::new(p.clone()), bank.clone(), SR as f32);
    let first = copy(&r.stretched, &p).unwrap();
    // As long as the ramp from 60 to 120 BPM takes: 8 beats over ln 2 beats a second.
    let secs = first.frames() as f64 / f64::from(first.sample_rate);
    assert!((secs - 8.0 * std::f64::consts::LN_2).abs() < 0.01 && (secs - song_secs(&p, 768.0)).abs() < 0.001, "{secs}");
    // Blocks go by, and a rebuild for the same project: the same audio, nothing stretched again.
    r.mode = PlayMode::Song;
    r.play();
    let mut block = [0.0f32; 512];
    for _ in 0..40 {
        r.render(&mut block);
    }
    assert!(Arc::ptr_eq(&first, &copy(&r.stretched, &p).unwrap()) && r.stretched().fits(&p, &bank) && r.load.allocations == 0);
    r.set_stretched(Arc::new(Stretched::build(&p, &bank, &r.stretched())));
    assert!(Arc::ptr_eq(&first, &copy(&r.stretched, &p).unwrap()));

    // The curve changes: the renderer plays the old copy until it is handed the new one.
    p.automation[0].points[1].value += 0.05;
    r.set_project(Arc::new(p.clone()));
    assert!(Arc::ptr_eq(&first, &copy(&r.stretched, &p).unwrap()) && !r.stretched().fits(&p, &bank));
    r.set_stretched(Arc::new(Stretched::build(&p, &bank, &r.stretched())));
    let second = copy(&r.stretched, &p).unwrap();
    assert!(!Arc::ptr_eq(&first, &second) && second.frames() < first.frames() && r.stretched().fits(&p, &bank));

    // The clip moves along the curve, or is trimmed: another copy. The pitch goes into it too.
    p.clips[0].start = PPQ;
    let moved = Stretched::build(&p, &bank, &r.stretched());
    assert!(!r.stretched().fits(&p, &bank) && !Arc::ptr_eq(&second, &copy(&moved, &p).unwrap()));
    p.clips[0].offset = PPQ;
    assert!(!moved.fits(&p, &bank));
    p.channels.last_mut().unwrap().plugin.set(sampler::PITCH, 12.0);
    let high = copy(&Stretched::build(&p, &bank, &moved), &p).unwrap();
    assert_eq!(high.sample_rate, 48000, "an octave up is read twice as fast");

    // What cannot follow a curve keeps the stored tempo's copy; hostile clips are survived.
    for (param, value) in [(sampler::LOOP, 1.0), (sampler::REVERSE, 1.0), (sampler::TEMPO, 0.0), (sampler::STRETCH, 0.0)] {
        let mut q = p.clone();
        q.channels.last_mut().unwrap().plugin.set(param, value);
        assert!(copy(&Stretched::build(&q, &bank, &Stretched::default()), &q).is_none(), "{param}");
    }
    for (start, len, offset) in [(0, 0, 0), (0, u32::MAX, 0), (u32::MAX, u32::MAX, u32::MAX), (700, 5, u32::MAX)] {
        let mut q = p.clone();
        (q.clips[0].start, q.clips[0].len, q.clips[0].offset) = (start, len, offset);
        let made = Stretched::build(&q, &bank, &Stretched::default());
        assert!(made.fits(&q, &bank) && copy(&made, &q).is_none_or(|audio| audio.frames() <= 16 * 8 * BEAT_FRAMES));
    }
}

// ---- the convolution reverb's responses and mix ----

const RATE: f32 = 44100.0;
/// How long the reverb takes to go from one response to another, in frames.
const FADE: usize = 2205;

/// A project whose first insert holds a convolution reverb, fully wet unless `set` says otherwise.
fn reverberant(set: &[(usize, f32)]) -> Project {
    let mut plugin = Plugin::new(PluginKind::Convolution);
    for &(param, value) in [(cv::MIX, 1.0)].iter().chain(set) {
        assert!(plugin.set(param, value));
    }
    let mut p = Project::default();
    p.mixer[1].effects = vec![EffectSlot { plugin, ..EffectSlot::default() }];
    p
}

/// A second of a low tone and half a second of nothing through the reverb of `before`, and from
/// frame `swap` on through that of `after`, in blocks of 500: the left side.
fn reverberated(before: (&Project, &Impulses), after: (&Project, &Impulses), swap: usize) -> Vec<f32> {
    let tone = |i: usize| if i < 44100 { 0.5 * (std::f32::consts::TAU * 110.0 * i as f32 / RATE).sin() } else { 0.0 };
    let (mut l, mut r): (Vec<f32>, Vec<f32>) = ((0..66000).map(tone).collect(), (0..66000).map(tone).collect());
    let mut chain = fx::FxChain::default();
    for (block, (l, r)) in l.chunks_mut(500).zip(r.chunks_mut(500)).enumerate() {
        let (project, impulses) = if block * 500 < swap { before } else { after };
        chain.process(&project.mixer[1].effects, l, r, &Default::default(), impulses, RATE, 120.0);
    }
    l
}

#[test]
fn a_convolution_reverb_goes_over_to_another_response_without_a_step() {
    let (hall, plate) = (reverberant(&[(cv::IMPULSE, 1.0), (cv::DECAY, 2.0)]), reverberant(&[(cv::IMPULSE, 2.0), (cv::DECAY, 0.6), (cv::SIZE, 0.9)]));
    let first = Impulses::build(&hall, &SampleBank::new(), RATE, &Impulses::default());
    let second = Impulses::build(&plate, &SampleBank::new(), RATE, &first);
    let none = SampleBank::new();
    assert!(second.fits(&plate, &none) && !second.fits(&hall, &none));
    let (old, new) = (reverberated((&hall, &first), (&hall, &first), 0), reverberated((&plate, &second), (&plate, &second), 0));
    // Under the tone, and in its tail at the block where the two responses are furthest apart.
    let apart = |swap: &usize| (new[*swap] - old[*swap - 1]).abs();
    let in_the_tail = (45000..55000).step_by(500).max_by(|a, b| apart(a).total_cmp(&apart(b))).unwrap();
    for swap in [30000, in_the_tail] {
        let out = reverberated((&hall, &first), (&plate, &second), swap);
        // Both responses play while the one fades into the other, each as if it had played all along.
        let want = |n: usize| old[n] + (new[n] - old[n]) * ((n as f32 - swap as f32) / FADE as f32).clamp(0.0, 1.0);
        let wrong = (0..out.len()).map(|n| (out[n] - want(n)).abs()).fold(0.0, f32::max);
        assert!(out[..swap] == old[..swap] && out[swap + FADE + 500..] == new[swap + FADE + 500..] && wrong < 1e-4, "at {swap}: {wrong}");
        // No step from one sample to the next is larger than the two responses make by themselves
        // there, where switching at once would have jumped by a good part of the signal's level.
        let around = swap - 500..swap + FADE + 500;
        let level = out[around.clone()].iter().fold(0.0f32, |m, s| m.max(s.abs()));
        let (step, own) = (biggest_step(&out[around.clone()]), biggest_step(&old[around.clone()]).max(biggest_step(&new[around])));
        let switched = apart(&swap);
        println!("swap at {swap}: biggest step {step} at a level of {level} (the responses' own {own}); switched at once {switched}");
        assert!(step <= own * 1.05 && step < level * 0.1 && switched > 3.0 * step, "at {swap}: {step}, {own}, {level}, {switched}");
    }
    // A third response asked for while a fade is under way waits its turn, and nothing breaks.
    let short = reverberant(&[(cv::DECAY, 0.3)]);
    let third = Impulses::build(&short, &SampleBank::new(), RATE, &second);
    let mut chain = fx::FxChain::default();
    let (mut l, mut r) = (vec![0.25f32; 9000], vec![0.25f32; 9000]);
    for (block, (l, r)) in l.chunks_mut(300).zip(r.chunks_mut(300)).enumerate() {
        let (project, impulses) = [(&hall, &first), (&plate, &second), (&short, &third)][block % 3];
        chain.process(&project.mixer[1].effects, l, r, &Default::default(), impulses, RATE, 120.0);
    }
    assert!(l.iter().chain(&r).all(|s| s.is_finite() && s.abs() < 4.0) && biggest_step(&l[600..]) < 0.25, "{}", biggest_step(&l[600..]));
}

#[test]
fn the_tail_of_a_convolution_reverb_rings_out_when_only_its_mix_is_turned_down() {
    let (wet, dry) = (reverberant(&[(cv::IMPULSE, 1.0), (cv::DECAY, 2.0)]), reverberant(&[(cv::IMPULSE, 1.0), (cv::DECAY, 2.0), (cv::MIX, 0.0)]));
    let impulses = Impulses::build(&wet, &SampleBank::new(), RATE, &Impulses::default());
    assert!(impulses.fits(&dry, &SampleBank::new()), "the mix asks for no other response");
    let rings = reverberated((&wet, &impulses), (&wet, &impulses), 0);
    // The mix goes to nothing a little after the tone has ended: what is in the reverb still comes out.
    let out = reverberated((&wet, &impulses), (&dry, &impulses), 46000);
    assert!(out == rings && rms(&out[46000..56000]) > 0.01, "{}", rms(&out[46000..56000]));
    // And nothing new goes in: with the mix down from the start it is the dry signal alone.
    let none = reverberated((&dry, &impulses), (&dry, &impulses), 0);
    assert!(rms(&none[..44100]) > 0.3 && none[44100..].iter().all(|s| *s == 0.0));
}

/// Prints what the pitch shifter and the stretches cost:
/// `cargo test --release -p loopcraft-audio sound_cost -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement, not a check"]
fn sound_cost() {
    use std::time::Instant;
    let input: Vec<f32> = (0..10 * 44100).map(|i| 0.4 * (i as f32 * 0.05).sin() + 0.2 * (i as f32 * 0.31).sin()).collect();
    for (semitones, window) in [(0.0, 50.0), (12.0, 50.0), (-12.0, 20.0), (7.0, 100.0)] {
        let mut plugin = Plugin::new(PluginKind::PitchShifter);
        plugin.set(loopcraft_project::pitch_shifter::SEMITONES, semitones);
        plugin.set(loopcraft_project::pitch_shifter::WINDOW, window);
        let slot = [EffectSlot { plugin, ..EffectSlot::default() }];
        let (mut l, mut r, mut chain, mut worst) = (input.clone(), input.clone(), fx::FxChain::default(), 0.0f64);
        let start = Instant::now();
        for (l, r) in l.chunks_mut(64).zip(r.chunks_mut(64)) {
            let block = Instant::now();
            chain.process(&slot, l, r, &Default::default(), &Impulses::default(), RATE, 120.0);
            worst = worst.max(block.elapsed().as_secs_f64());
        }
        let share = start.elapsed().as_secs_f64() * 10.0;
        println!("pitch shifter {semitones:+} at {window} ms: {share:.2}% of real time, the slowest 64-frame block {:.0} us", worst * 1e6);
    }
    let sound = AudioBuffer { sample_rate: 44100, channels: vec![input.clone(), input] };
    for quality in [loopcraft_dsp::Quality::Tonal, loopcraft_dsp::Quality::Rhythmic] {
        let start = Instant::now();
        let out = loopcraft_dsp::stretch(&sound, 1.5, quality);
        println!("{quality:?} stretch of 10 s of stereo by 1.5: {:.0} ms for {} frames", start.elapsed().as_secs_f64() * 1000.0, out.frames());
    }
    let (p, bank) = song(1.0, Some((60.0, 120.0)));
    let start = Instant::now();
    let made = Stretched::build(&p, &bank, &Stretched::default());
    let (build, start) = (start.elapsed(), Instant::now());
    assert!(made.fits(&p, &bank));
    println!("a 4.8 s clip along a ramp: made in {:.1} ms, checked in {:.3} ms", build.as_secs_f64() * 1000.0, start.elapsed().as_secs_f64() * 1000.0);
    // The reverb while it goes from one response to another, over and over, against one that stays.
    let (hall, plate) = (reverberant(&[(cv::DECAY, 4.0)]), reverberant(&[(cv::DECAY, 3.9)]));
    let first = Impulses::build(&hall, &SampleBank::new(), RATE, &Impulses::default());
    let second = Impulses::build(&plate, &SampleBank::new(), RATE, &first);
    for fading in [false, true] {
        let (mut l, mut r, mut chain, mut worst) = (sound.channels[0].clone(), sound.channels[0].clone(), fx::FxChain::default(), 0.0f64);
        let start = Instant::now();
        for (block, (l, r)) in l.chunks_mut(64).zip(r.chunks_mut(64)).enumerate() {
            let (project, impulses) = if fading && block / 40 % 2 == 1 { (&plate, &second) } else { (&hall, &first) };
            let one = Instant::now();
            chain.process(&project.mixer[1].effects, l, r, &Default::default(), impulses, RATE, 120.0);
            worst = worst.max(one.elapsed().as_secs_f64());
        }
        let share = start.elapsed().as_secs_f64() * 10.0;
        println!("4 s reverb, fading all the time {fading}: {share:.2}% of real time, the slowest 64-frame block {:.0} us", worst * 1e6);
    }
}

/// Checking whether the copies fit is done after every command: in a long playlist of long audio
/// clips it reads the tempo only where a tempo curve lies, and only off the tempo clips.
#[test]
fn checking_the_copies_of_a_long_playlist_is_quick() {
    let (mut p, mut bank) = (Project::default(), SampleBank::new());
    bank.insert("long".into(), Arc::new(AudioBuffer { sample_rate: 8000, channels: vec![vec![0.0; 8000]] }));
    let plugin = Plugin { sample: "long".into(), ..Plugin::new(PluginKind::Sampler) };
    let ch = p.add_channel(Channel { plugin, ..Channel::default() }).unwrap();
    let channel = p.channels[ch].id;
    // Sixteen four-minute audio clips at 120 BPM among 400 clips.
    let minutes = 4 * 120 * PPQ;
    for k in 0..400u32 {
        let source = if k % 25 == 0 { ClipSource::Audio { channel } } else { ClipSource::Pattern { index: 0 } };
        p.clips.push(clip((k % 20) as usize, k * PPQ, if k % 25 == 0 { minutes } else { PPQ }, source));
    }
    let bank = Arc::new(bank);
    let read = || crate::stretch::READ.with(std::cell::Cell::get);
    let build = |p: &Project, expected| {
        let before = read();
        let made = Stretched::build(p, &bank, &Stretched::default());
        assert!(made.fits(p, &bank));
        assert_eq!(read() - before, expected);
        made
    };
    let made = build(&p, 0);
    let timed_at = |made: &Stretched, p: &Project, k: usize| made.timing(&p.clips[k], &p.channels[ch].plugin, 10.0).is_some();
    assert!(!timed_at(&made, &p, 0));
    // A bar of tempo curve under one of them: only that one is read along it.
    let points = vec![AutoPoint::at(0, 0.2), AutoPoint::at(4 * PPQ, 0.3)];
    p.automation.push(AutomationClip { target: Target::Tempo, points, ..AutomationClip::default() });
    p.clips.push(clip(21, 0, 4 * PPQ, ClipSource::Automation { index: 0 }));
    let made = build(&p, 1);
    assert!(timed_at(&made, &p, 0) && !timed_at(&made, &p, 25));

    // A tempo curve over the whole song, muted (or on a muted track), is not read along at all.
    let song = 400 * PPQ + minutes;
    p.clips.push(Clip { muted: true, ..clip(22, 0, song, ClipSource::Automation { index: 0 }) });
    let made = build(&p, 1);
    assert!(!timed_at(&made, &p, 25));
    // Playing, it bends all sixteen, each read once.
    p.clips.last_mut().unwrap().muted = false;
    let before = read();
    let made = build(&p, 16);
    assert!((0..16).all(|k| timed_at(&made, &p, k * 25)) && read() == before + 16);
    // An edit elsewhere has none read again: not to check the copies, nor to make them anew.
    p.clips[1].start += PPQ;
    p.tracks[3].muted = true;
    let again = Stretched::build(&p, &bank, &made);
    assert!(made.fits(&p, &bank) && again.fits(&p, &bank) && read() == before + 16);
    // A change to the curve has them all read again.
    p.automation[0].points[1] = AutoPoint::at(4 * PPQ, 0.4);
    assert!(!again.fits(&p, &bank) && read() == before + 32);
    // The default tempo lane is flat at the stored tempo. Its negative lookups are cached too.
    let level = p.automation_level(&Target::Tempo).unwrap();
    p.automation[0].points = vec![AutoPoint::at(0, level), AutoPoint::at(song, level)];
    let flat = build(&p, 16);
    assert!((0..16).all(|k| !timed_at(&flat, &p, k * 25)));
    let before = read();
    p.clips[1].start += PPQ;
    assert!(flat.fits(&p, &bank));
    assert!(Stretched::build(&p, &bank, &flat).fits(&p, &bank));
    assert_eq!(read(), before);
}

/// An audio clip that plays its sample as it is, played from partway through after the tempo
/// steps down a few ticks into one of its readings, is as far into the sample as when played from
/// its start.
#[test]
fn a_clip_played_from_after_a_tempo_step_is_where_playing_through_got_to() {
    let (mut p, bank) = song(0.0, None);
    p.channels.iter_mut().filter(|c| c.plugin.sample == "clicks").for_each(|c| _ = c.plugin.set(sampler::STRETCH, 0.0));
    // From 130 BPM down to 60 four ticks into the reading from 96 to 108.
    let slow = (60.0 - TEMPO_RANGE.0) / (TEMPO_RANGE.1 - TEMPO_RANGE.0);
    let points = vec![AutoPoint::at(0, slow), AutoPoint::at(BEATS * PPQ - 100, slow)];
    p.automation.push(AutomationClip { target: Target::Tempo, points, ..AutomationClip::default() });
    p.clips.push(clip(1, 100, BEATS * PPQ - 100, ClipSource::Automation { index: 0 }));
    p.clips[0].offset = PPQ;
    let p = Arc::new(p);
    let through = clicks(&render_offline(p.clone(), bank.clone(), SR, PlayMode::Song, 0.0));
    for from in [98, 102, 3 * PPQ] {
        let later = clicks(&render_span(p.clone(), bank.clone(), SR, PlayMode::Song, Some((from, BEATS * PPQ)), 0.0).0);
        let since = song_secs(&p, f64::from(from));
        let due: Vec<f64> = through.iter().map(|at| at - since).filter(|at| *at > 0.05).collect();
        assert!(due.len() >= 3 && due.len() == later.len(), "{due:?} {later:?}");
        let off = due.iter().zip(&later).map(|(a, b)| (a - b).abs()).fold(0.0, f64::max);
        assert!(off < 0.001, "played from tick {from}, the clicks are {off} s off: {due:?} {later:?}");
    }
}
