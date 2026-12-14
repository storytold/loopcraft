//! Fitting sampler audio to the project tempo: a sample's own tempo is worked out from its length
//! and the number of bars it holds, and the sampler's stretch then makes it follow the project's.
//! The stretched audio itself is made here too, on a worker, so that neither the audio callback
//! nor the UI waits for it; the same worker makes the convolution reverbs' impulse responses and
//! loads the installed plugins the project plays.

use std::sync::{Arc, Mutex, PoisonError};

use loopcraft_audio::{Hosts, Impulses, Renderer, SampleBank, Stretched, ticks_to_secs};
use loopcraft_project::{PPQ, PluginKind, Project, sampler};
use serde_json::{Value, json};

use crate::commands::{Command, channel_mut, cmd, index, missing, num};
use crate::{Error, Result, Session};

pub const COMMANDS: &[Command] = &[
    cmd("sampler.fitToTempo", "Fit sample to tempo", "", "", "channel? (selected), bars? (the nearest power of two)", |s, p| set_tempo(s, p, true)),
    cmd("sampler.detectTempo", "Detect sample tempo", "", "", "channel? (selected), bars? (the nearest power of two)", |s, p| set_tempo(s, p, false)),
];

/// What the stretch worker makes next (only the newest request counts: a tempo drag asks once per
/// step), and whether one is running.
#[derive(Default)]
pub(crate) struct Restretch {
    wanted: Option<(Arc<Project>, Arc<SampleBank>)>,
    busy: bool,
}

/// Has the stretched copies and impulse responses `project` plays made and handed to `renderer`. Returns at once: the
/// work is done by a thread, or right here where there are none (the web).
pub(crate) fn restretch(queue: &Arc<Mutex<Restretch>>, renderer: &Arc<Mutex<Renderer>>, project: Arc<Project>, bank: Arc<SampleBank>) {
    {
        let mut q = queue.lock().unwrap_or_else(PoisonError::into_inner);
        q.wanted = Some((project, bank));
        if std::mem::replace(&mut q.busy, true) {
            return;
        }
    }
    let (theirs, their_renderer) = (queue.clone(), renderer.clone());
    if std::thread::Builder::new().name("stretch".into()).spawn(move || work(&theirs, &their_renderer)).is_err() {
        work(queue, renderer);
    }
}

/// Makes what is asked for until nothing is. The renderer is held only to read and to swap the
/// copies, never while one is made or freed.
fn work(queue: &Mutex<Restretch>, renderer: &Mutex<Renderer>) {
    loop {
        let (project, bank) = {
            let mut q = queue.lock().unwrap_or_else(PoisonError::into_inner);
            match q.wanted.take() {
                Some(wanted) => wanted,
                None => {
                    q.busy = false;
                    return;
                }
            }
        };
        let made = make(renderer, &project, &bank);
        commit(queue, renderer, (project, bank), made);
    }
}

/// What [`make`] made, for the renderer at `rate`.
struct Made {
    rate: f32,
    stretched: Arc<Stretched>,
    responses: Arc<Impulses>,
    hosts: Arc<Hosts>,
    staged: Option<loopcraft_audio::Staged>,
}

/// Makes what `project` plays at the renderer's rate, without holding the renderer.
fn make(renderer: &Mutex<Renderer>, project: &Arc<Project>, bank: &Arc<SampleBank>) -> Made {
    let (old, responses, loaded, rate) = {
        let r = renderer.lock().unwrap_or_else(PoisonError::into_inner);
        (r.stretched(), r.impulses(), r.hosts(), r.sample_rate())
    };
    let (stretched, responses) = (Arc::new(Stretched::build(project, bank, &old)), Arc::new(Impulses::build(project, bank, rate, &responses)));
    let fresh = !loaded.fits(project, rate);
    let hosts = if fresh { Arc::new(Hosts::build(project, rate, &loaded)) } else { loaded };
    // Plugins that were just loaded have said how late they are: the mixer's delays are planned
    // again with that, off the renderer's lock like any staging.
    let staged = fresh.then(|| renderer.lock().unwrap_or_else(PoisonError::into_inner).basis()).map(|basis| basis.stage(project.clone()));
    Made { rate, stretched, responses, hosts, staged }
}

/// Hands what was made to the renderer and names its plugins the live ones, unless the renderer
/// changed rate meanwhile (the output device opened again at another, and loaded the plugins
/// again for it): then all of it was made for the rate before, and `wanted` is asked for again.
fn commit(queue: &Mutex<Restretch>, renderer: &Mutex<Renderer>, wanted: (Arc<Project>, Arc<SampleBank>), made: Made) {
    let hosts = made.hosts.clone();
    let _replaced = {
        let mut r = renderer.lock().unwrap_or_else(PoisonError::into_inner);
        if r.sample_rate() != made.rate {
            drop(r);
            // A newer request, if one came meanwhile, is the one that counts.
            queue.lock().unwrap_or_else(PoisonError::into_inner).wanted.get_or_insert(wanted);
            return;
        }
        let unstaged = made.staged.map(|staged| r.install(staged));
        (r.set_stretched(made.stretched), r.set_impulses(made.responses), r.set_hosts(made.hosts), unstaged)
    };
    loopcraft_audio::hosted::set_live(&hosts);
}

/// The slowest tempo a sample is given: the slowest a project plays at.
const MIN_TEMPO: f64 = 10.0;

/// Sets the sampler's tempo to the one at which its play region is `bars` bars long, and with
/// `stretch` turns its stretch on.
fn set_tempo(s: &mut Session, p: &Value, stretch: bool) -> Result<Value> {
    let i = index(p, "channel", s.channel)?;
    let plugin = &s.project.channels.get(i).ok_or_else(|| missing("channel", i))?.plugin;
    let audio = s.sample(&plugin.sample).filter(|_| plugin.kind == PluginKind::Sampler);
    let audio = audio.ok_or_else(|| Error::BadParam(format!("channel {i} is not a sampler with a loaded sample")))?;
    let ((start, end), _) = sampler::regions(plugin);
    let secs = f64::from(end - start) * audio.frames() as f64 / f64::from(audio.sample_rate);
    if !(secs.is_finite() && secs > 0.0) {
        return Err(Error::BadParam(format!("the sample of channel {i} is empty")));
    }
    let bar = s.project.bar_ticks();
    let bars = match num(p, "bars") {
        Some(bars) if bars.is_finite() && bars > 0.0 => bars,
        Some(_) => return Err(Error::BadParam("'bars' must be above 0".into())),
        // The power of two nearest to the bars it takes at the project tempo.
        None => 2f64.powf((secs / ticks_to_secs(&s.project, bar)).log2().round()),
    };
    let bpm = bars * f64::from(bar) / f64::from(PPQ) * 60.0 / secs;
    let max = f64::from(plugin.kind.params().get(sampler::TEMPO).map_or(0.0, |d| d.max));
    if !(MIN_TEMPO..=max).contains(&bpm) {
        return Err(Error::BadParam(format!("{bars} bars in {secs:.2} s is {bpm:.0} BPM, outside {MIN_TEMPO}–{max}")));
    }
    let plugin = &mut channel_mut(s, p)?.plugin;
    plugin.set(sampler::TEMPO, bpm as f32);
    if stretch {
        plugin.set(sampler::STRETCH, 1.0);
    }
    Ok(json!({"channel": i, "bars": bars, "bpm": plugin.get(sampler::TEMPO), "stretch": plugin.get(sampler::STRETCH) >= 0.5}))
}

#[cfg(test)]
mod tests {
    use loopcraft_dsp::AudioBuffer;

    use super::*;

    /// A session at 130 BPM whose selected channel is a sampler holding `secs` seconds of audio.
    fn session(secs: f32) -> Session {
        let mut s = Session::default();
        s.add_sample("loop", AudioBuffer { sample_rate: 8000, channels: vec![vec![0.25; (secs * 8000.0) as usize]] });
        s.execute("channel.add", &json!({"kind": "sampler", "sample": "loop"})).unwrap();
        s
    }

    fn params(s: &Session) -> (f32, f32) {
        let plugin = &s.project.channels[s.channel].plugin;
        (plugin.get(sampler::TEMPO), plugin.get(sampler::STRETCH))
    }

    #[test]
    fn a_sample_is_fitted_to_the_bars_it_most_likely_holds() {
        // Four seconds are 2.17 bars at 130 BPM: two bars, so the loop was played at 120.
        let mut s = session(4.0);
        let out = s.execute("sampler.fitToTempo", &json!({})).unwrap();
        assert_eq!((out["bars"].as_f64(), out["bpm"].as_f64(), out["stretch"].as_bool()), (Some(2.0), Some(120.0), Some(true)));
        assert_eq!(params(&s), (120.0, 1.0));
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(params(&s), (0.0, 0.0), "one undo step");

        assert_eq!(s.execute("sampler.fitToTempo", &json!({"bars": 4})).unwrap()["bpm"], 240.0);
        assert_eq!(s.execute("sampler.fitToTempo", &json!({"bars": 0.5, "channel": s.channel})).unwrap()["bpm"], 30.0);
        // Half of the sample is half as many bars.
        s.execute("channel.param", &json!({"param": "end", "value": 0.5})).unwrap();
        assert_eq!(s.execute("sampler.fitToTempo", &json!({})).unwrap()["bars"], 1.0);
        assert_eq!(params(&s), (120.0, 1.0));
        // Three-four time has three beats to the bar.
        std::sync::Arc::make_mut(&mut s.project).beats_per_bar = 3;
        assert_eq!(s.execute("sampler.fitToTempo", &json!({"bars": 2})).unwrap()["bpm"], 180.0);
    }

    #[test]
    fn a_tempo_change_restretches_off_the_renderer_and_the_newest_tempo_wins() {
        let mut s = session(4.0);
        s.execute("sampler.fitToTempo", &json!({})).unwrap();
        // The copy the renderer plays for the selected channel, once the worker has caught up with the project.
        let settled = |s: &Session| {
            for _ in 0..2000 {
                let stretched = s.with_renderer(|r| r.stretched());
                if stretched.fits(&s.project, &s.bank()) {
                    return stretched;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            panic!("the stretched audio never arrived");
        };
        assert!(!settled(&s).fits(&Project::default(), &s.bank()), "130 BPM asks for a copy of the 120 BPM loop");
        // A drag: every step asks, none waits, and what is left at the end is the last tempo's copy alone.
        for bpm in [100, 90, 80, 70, 60] {
            s.execute("transport.tempo", &json!({"bpm": bpm, "drag": "tempo"})).unwrap();
        }
        let project = s.project.clone();
        assert!(settled(&s).fits(&project, &s.bank()));
        s.execute("transport.tempo", &json!({"bpm": 120})).unwrap();
        assert!(settled(&s).fits(&Project::default(), &s.bank()), "at its own tempo the sample plays as it is");
    }

    #[test]
    fn a_convolution_reverb_gets_its_impulse_response_from_the_worker() {
        let mut s = Session::default();
        assert!(s.with_renderer(|r| r.impulses()).fits(&s.project, &s.bank()), "nothing to make without a reverb");
        s.execute("mixer.addEffect", &json!({"insert": 1, "kind": "convolution"})).unwrap();
        let slot = s.project.mixer[1].effects.len() - 1;
        // A drag on the decay: every step asks, and what is left at the end is the last value's response alone.
        for decay in [1.0, 2.0, 3.0] {
            s.execute("mixer.effect", &json!({"insert": 1, "slot": slot, "param": "decay", "value": decay, "drag": "decay"})).unwrap();
        }
        let arrived = (0..2000).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(5));
            s.with_renderer(|r| r.impulses()).fits(&s.project, &s.bank())
        });
        assert!(arrived, "the impulse response never arrived");
        s.execute("mixer.removeEffect", &json!({"insert": 1, "slot": slot})).unwrap();
        assert!((0..2000).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(5));
            s.with_renderer(|r| r.impulses()).fits(&Project::default(), &s.bank())
        }));
    }

    #[test]
    fn detecting_the_tempo_leaves_the_stretch_as_it_is() {
        let mut s = session(0.5);
        let out = s.execute("sampler.detectTempo", &json!({})).unwrap();
        assert_eq!((out["bars"].as_f64(), out["stretch"].as_bool(), params(&s)), (Some(0.25), Some(false), (120.0, 0.0)));
        s.execute("sampler.fitToTempo", &json!({})).unwrap();
        assert_eq!(s.execute("sampler.detectTempo", &json!({"bars": 0.5})).unwrap()["stretch"], true);
        assert_eq!(params(&s), (240.0, 1.0));
    }

    #[test]
    fn what_cannot_be_fitted_is_an_error_and_changes_nothing() {
        let mut s = session(4.0);
        s.add_sample("silent", AudioBuffer { sample_rate: 0, channels: vec![vec![0.0; 8]] });
        s.add_sample("empty", AudioBuffer::default());
        for sample in ["silent", "empty", "missing"] {
            s.execute("channel.add", &json!({"kind": "sampler", "sample": sample})).unwrap();
        }
        let (before, sampler) = (s.project.clone(), s.channel - 3);
        for bad in [
            json!({"channel": 0}),
            json!({"channel": 99}),
            json!({"channel": -1}),
            json!({"channel": sampler + 1}),
            json!({"channel": sampler + 2}),
            json!({"channel": sampler + 3}),
            json!({"channel": sampler, "bars": 0}),
            json!({"channel": sampler, "bars": -2}),
            json!({"channel": sampler, "bars": 1e300}),
            json!({"channel": sampler, "bars": 0.01}),
            json!({"channel": sampler, "bars": 64}),
        ] {
            for id in ["sampler.fitToTempo", "sampler.detectTempo"] {
                assert!(s.execute(id, &bad).is_err(), "{id} {bad}");
            }
        }
        assert!(std::sync::Arc::ptr_eq(&before, &s.project));
    }

    #[test]
    fn what_was_made_for_the_rate_before_the_output_changed_is_made_again_for_the_new_one() {
        let (project, bank) = (Arc::new(Project::default()), Arc::new(SampleBank::new()));
        let renderer = Mutex::new(Renderer::new(project.clone(), bank.clone(), 44100.0));
        let queue = Mutex::new(Restretch::default());
        // The worker makes what a command asks for at 44.1 kHz...
        let made = make(&renderer, &project, &bank);
        // ...while the output device opens at 48 kHz, its plugins loaded again for it...
        {
            let mut r = renderer.lock().unwrap();
            let staged = r.basis().retune(48000.0);
            drop(r.install(staged));
        }
        let opened = renderer.lock().unwrap().hosts();
        // ...so what it made, for 44.1 kHz, is not handed over: the request goes again.
        commit(&queue, &renderer, (project.clone(), bank.clone()), made);
        assert!(Arc::ptr_eq(&renderer.lock().unwrap().hosts(), &opened), "the plugins stay those loaded at 48 kHz");
        assert!(queue.lock().unwrap().wanted.is_some());
        work(&queue, &renderer);
        let r = renderer.lock().unwrap();
        assert!(queue.lock().unwrap().wanted.is_none() && r.hosts().rate() == 48000.0 && r.impulses().rate() == 48000.0);
    }
}
