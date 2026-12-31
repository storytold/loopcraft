//! Sampler audio that follows the project tempo. A sampler with stretch on plays a copy of its
//! sample made as long as the same beats take at the project tempo, pitch-shifted (if asked) by
//! stretching it further by the pitch factor and reading it that much faster. Stretching is slow,
//! so the renderer never does it: whoever owns the renderer makes the copies ([`Stretched::build`];
//! the session does it on a worker, an offline render before its first block) and hands them over,
//! and until they arrive the renderer plays the nearest copy it has.
//!
//! The copies follow the tempo stored in the project, which is the tempo notes play at. An audio
//! clip that lies under a tempo automation clip gets a copy of its own: the part of the sample it
//! plays, stretched along the curve (each stretch of the clip takes the time the song takes
//! there), so its beats stay on the grid while the tempo moves. Such a copy is made from the curve
//! as it stands and found again by it: it is kept while the curve and the clip stay as they are.
//! An audio clip that plays its sample as it is under a tempo curve has the song's time along it
//! read the same way, so that a voice started partway through it (playback started there) starts
//! where one that played it from its start has got to.
//! shortcut: a looping or reversed sampler and a reversed clip keep the stored tempo's copy under
//! a tempo curve; unroll the loop (or mirror the curve) into the clip's copy if that is missed.
//!
//! An audio clip with a stretch of its own (`AudioProps::stretch`) plays a copy as well, whatever
//! its sampler's stretch is set to: the sample made that many times as long (on top of what the
//! sampler's own stretch makes of it), with the clip's own pitch in it, so the length holds. Such
//! a copy is found by what it was made as, so clips stretched alike share one.
//! shortcut: a clip with a stretch of its own does not follow a tempo curve (it keeps the stored
//! tempo's length); bend its copy along the curve too if that is missed.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use loopcraft_dsp::{AudioBuffer, MAX_RATIO, Quality};
use loopcraft_project::{AudioProps, CLIP_STRETCH, Clip, ClipSource, PPQ, Plugin, PluginKind, Project, Target, Tick, sampler};

use crate::{SampleBank, key_ratio, sane_tempo, span_time};

/// The ticks between two readings of the tempo along a clip, and the most a clip is read at.
const KNOT: Tick = 12;
const MAX_KNOTS: Tick = 1 << 16;

/// Relative tick and elapsed seconds at regular readings and at tempo boundaries between them.
#[derive(PartialEq)]
struct Knots {
    points: Vec<(f64, f64)>,
    start_secs_per_tick: f64,
}

/// A flat interval under automation is cached as `None`.
type Timings = HashMap<(Tick, Tick), Option<Arc<Knots>>>;

/// An audio clip under a tempo curve: which one, the frames of the sample it plays from and to,
/// the frames a tick of it holds, and the seconds of the song from its start to every [`KNOT`]
/// and to its end.
#[derive(Clone, PartialEq)]
struct Bend {
    clip: (u32, Tick, Tick, Tick),
    from: f64,
    to: f64,
    per_tick: f64,
    secs: Arc<Knots>,
}

impl Knots {
    /// Interpolate in either direction on the same piece of the tempo curve.
    fn lookup(&self, value: f64, axes: impl Fn((f64, f64)) -> (f64, f64)) -> f64 {
        let i = self.points.partition_point(|&point| axes(point).0 <= value);
        let Some(&next) = self.points.get(i) else { return self.points.last().map_or(0.0, |&p| axes(p).1) };
        let (x, y) = axes(next);
        let Some(prev) = i.checked_sub(1) else { return y };
        let (a, b) = axes(self.points[prev]);
        b + (y - b) * ((value - a) / (x - a))
    }

    fn secs_at(&self, tick: f64) -> f64 {
        self.lookup(tick, |p| p)
    }

    fn tick_at(&self, secs: f64) -> f64 {
        self.lookup(secs, |(tick, time)| (time, tick))
    }
}

/// What a copy is made as: `time` times as long and `pitch` times as high, or along a tempo curve.
#[derive(Clone, PartialEq)]
struct Recipe {
    time: f64,
    pitch: f64,
    quality: Quality,
    bend: Option<Bend>,
}

impl Recipe {
    fn make(&self, source: &AudioBuffer) -> AudioBuffer {
        let mut audio = match &self.bend {
            None => loopcraft_dsp::stretch(source, self.time * self.pitch, self.quality),
            Some(bend) => {
                // The clip ends where the sample's region does, if that comes first.
                let ticks = f64::from(bend.clip.2).min((bend.to - bend.from) / bend.per_tick).max(0.0);
                let rate = f64::from(source.sample_rate) * self.pitch;
                let len = ((bend.secs.secs_at(ticks) * rate) as usize).min(source.frames().saturating_mul(MAX_RATIO as usize));
                loopcraft_dsp::warp(source, len, self.quality, |frame| bend.from + bend.secs.tick_at(frame / rate) * bend.per_tick)
            }
        };
        // Read `pitch` times as fast: that is the resampling, done by the voice as it plays.
        audio.sample_rate = (f64::from(audio.sample_rate) * self.pitch).round() as u32;
        audio
    }
}

/// The quality the sampler stretches at.
fn quality(p: &Plugin) -> Quality {
    if p.get(sampler::QUALITY) >= 0.5 { Quality::Rhythmic } else { Quality::Tonal }
}

/// The sampler's own tempo (0 when unknown), its pitch as a factor and its quality, while its stretch is on.
fn stretching(p: &Plugin) -> Option<(f64, f64, Quality)> {
    let on = p.kind == PluginKind::Sampler && p.get(sampler::STRETCH) >= 0.5;
    on.then(|| (f64::from(p.get(sampler::TEMPO)), f64::from(key_ratio(p.get(sampler::PITCH))), quality(p)))
}

/// How a clip with a stretch of its own plays the plugin's sample at `tempo`: what the sampler
/// makes of it, as many times as long again and at the clip's pitch. `None` for a clip without one.
fn own(p: &Plugin, audio: &AudioProps, tempo: f32) -> Option<Recipe> {
    if p.kind != PluginKind::Sampler || !audio.stretched() {
        return None;
    }
    let (time, pitch) = factors(p, tempo).map_or((1.0, 1.0), |whole| (whole.time, whole.pitch));
    let stretch = f64::from(audio.stretch.clamp(CLIP_STRETCH.0, CLIP_STRETCH.1));
    Some(Recipe { time: time * stretch, pitch: pitch * audio.pitch(), quality: quality(p), bend: None })
}

/// How the plugin's sample is to play at `tempo`; `None` when it plays as it is.
fn factors(p: &Plugin, tempo: f32) -> Option<Recipe> {
    let (own, pitch, quality) = stretching(p)?;
    let time = if own > 0.0 { own / f64::from(tempo) } else { 1.0 };
    (time != 1.0 || pitch != 1.0).then_some(Recipe { time, pitch, quality, bend: None })
}

#[cfg(test)]
thread_local! {
    /// How many clips this test thread has read the tempo along ([`Tempo::knots`]).
    pub(crate) static READ: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The tempo clips that play (none muted, nor on a muted track) as a project of their own, which
/// the song's tempo is read off, and the ticks between which that tempo is a straight line.
/// Copies are made and timings read along it; while it stays the same, so do they.
#[derive(Default, PartialEq)]
struct Tempo {
    project: Project,
    edges: Vec<f64>,
}

impl Tempo {
    fn of(project: &Project) -> Tempo {
        let mut automation = Vec::new();
        let plays = |clip: &&Clip| !clip.muted && !project.tracks.get(clip.track).is_some_and(|t| t.muted);
        let clips = project.clips.iter().filter(plays).filter_map(|clip| {
            let ClipSource::Automation { index } = clip.source else { return None };
            automation.push(project.automation.get(index).filter(|auto| auto.target == Target::Tempo)?.clone());
            Some(Clip { track: 0, source: ClipSource::Automation { index: automation.len() - 1 }, ..clip.clone() })
        });
        let clips = clips.collect();
        let project = Project { tempo: project.tempo, tracks: Vec::new(), automation, clips, ..Project::default() };
        let mut edges = crate::tempo_edges(&project);
        edges.sort_by(f64::total_cmp);
        edges.dedup();
        Tempo { project, edges }
    }

    fn overlaps(&self, clip: &Clip) -> bool {
        clip.len.div_ceil(KNOT) <= MAX_KNOTS && self.project.clips.iter().any(|c| c.start < clip.end() && clip.start < c.end())
    }

    /// Read cumulative time at each regular knot and each tempo edge inside the interval.
    fn knots(&self, clip: &Clip) -> Option<Arc<Knots>> {
        #[cfg(test)]
        READ.with(|n| n.set(n.get() + 1));
        let (start, stored) = (f64::from(clip.start), f64::from(sane_tempo(self.project.tempo)));
        let mut points = vec![(0.0, 0.0)];
        let (mut from, mut secs, mut moved) = (start, 0.0, false);
        let mut edges = self.edges[self.edges.partition_point(|e| *e <= start)..].iter().copied().peekable();
        for knot in 1..=clip.len.div_ceil(KNOT) {
            let end = start + f64::from(clip.len.min(knot * KNOT));
            loop {
                let to = edges.next_if(|e| *e <= end).unwrap_or(end);
                let time = span_time(&self.project, from, to);
                moved |= (time * stored / (to - from) - 1.0).abs() > 1e-9;
                secs += time * 60.0 / f64::from(PPQ);
                points.push((to - start, secs));
                from = to;
                if to == end {
                    break;
                }
            }
        }
        moved.then(|| Arc::new(Knots { points, start_secs_per_tick: 60.0 / (f64::from(crate::tempo_at(&self.project, start)) * f64::from(PPQ)) }))
    }

    fn timings(&self, project: &Project, old: &Stretched) -> Timings {
        let mut made = Timings::new();
        if self.project.clips.is_empty() {
            return made;
        }
        let cached = (self == &old.2).then_some(&old.1);
        for clip in &project.clips {
            let ClipSource::Audio { channel } = clip.source else { continue };
            let Some(ch) = project.channels.iter().find(|ch| ch.id == channel) else { continue };
            if forwards(clip, &ch.plugin) && self.overlaps(clip) {
                let key = (clip.start, clip.len);
                made.entry(key).or_insert_with(|| cached.and_then(|map| map.get(&key)).cloned().unwrap_or_else(|| self.knots(clip)));
            }
        }
        made
    }
}

/// Whether `clip` of a channel playing `p` plays only forwards, once through.
fn forwards(clip: &Clip, p: &Plugin) -> bool {
    p.get(sampler::LOOP) < 0.5 && p.get(sampler::REVERSE) < 0.5 && !clip.audio.reversed
}

/// How `clip` of a channel playing `p` is to play its sample along `tempo` (read as
/// [`Tempo::knots`] reads it); `None` where the tempo is the stored one from end to end, or the
/// sampler does not follow it.
fn bent(knots: impl FnOnce() -> Option<Arc<Knots>>, clip: &Clip, channel: u32, p: &Plugin, source: &AudioBuffer) -> Option<Recipe> {
    let (own, pitch, quality) = stretching(p).filter(|(own, ..)| *own > 0.0)?;
    if !forwards(clip, p) || clip.audio.stretched() {
        return None;
    }
    let secs = knots()?;
    let ((lo, hi), _) = sampler::regions(p);
    let (frames, per_tick) = (source.frames() as f64, f64::from(source.sample_rate) * 60.0 / (own * f64::from(PPQ)));
    let (from, to) = (f64::from(lo) * frames + f64::from(clip.offset) * per_tick, f64::from(hi) * frames);
    let bend = Bend { clip: (channel, clip.start, clip.len, clip.offset), from, to, per_tick, secs };
    Some(Recipe { time: 1.0, pitch, quality, bend: Some(bend) })
}

/// The copies this project plays from its sample bank.
fn wanted<'a>(project: &'a Project, bank: &'a SampleBank, timings: &'a Timings) -> impl Iterator<Item = (&'a Arc<AudioBuffer>, Recipe)> {
    let stored = sane_tempo(project.tempo);
    let whole = project.channels.iter().filter_map(move |ch| Some((bank.get(&ch.plugin.sample)?, factors(&ch.plugin, stored)?)));
    let clips = project.clips.iter().filter_map(move |clip| {
        let ClipSource::Audio { channel } = clip.source else { return None };
        let plugin = &project.channels.iter().find(|ch| ch.id == channel)?.plugin;
        let source = bank.get(&plugin.sample)?;
        Some((source, bent(|| timings.get(&(clip.start, clip.len))?.clone(), clip, channel, plugin, source).or_else(|| own(plugin, &clip.audio, stored))?))
    });
    whole.chain(clips)
}

#[derive(Clone)]
struct Entry {
    source: Arc<AudioBuffer>,
    recipe: Recipe,
    audio: Arc<AudioBuffer>,
}

impl Entry {
    fn is(&self, (source, recipe): &(&Arc<AudioBuffer>, Recipe)) -> bool {
        Arc::ptr_eq(&self.source, source) && self.recipe == *recipe
    }
}

/// The stretched copies of a project's samples: by sample, length, pitch and quality (a sampler
/// that follows the tempo, and an audio clip with a stretch of its own), and for an audio clip
/// under a tempo curve by the clip and the curve. With them, the song's time along each audio clip
/// that plays its sample as it is under a tempo curve ([`Stretched::timing`]), and the tempo they
/// were all read along.
#[derive(Default)]
pub struct Stretched(Vec<Entry>, Timings, Tempo);

impl Stretched {
    /// How audio `clip` plays its channel's sample: the copy a stretch makes of it and whether it
    /// is the clip's own along a tempo curve. `None` when the clip plays the sample as it is.
    fn recipe(project: &Project, bank: &SampleBank, clip: &Clip) -> Option<(Arc<AudioBuffer>, Recipe, bool)> {
        let ClipSource::Audio { channel } = clip.source else { return None };
        let plugin = &project.channels.iter().find(|ch| ch.id == channel)?.plugin;
        let source = bank.get(&plugin.sample)?;
        if let Some(recipe) = bent(
            || {
                let tempo = Tempo::of(project);
                tempo.overlaps(clip).then(|| tempo.knots(clip)).flatten()
            },
            clip,
            channel,
            plugin,
            source,
        ) {
            return Some((source.clone(), recipe, true));
        }
        let tempo = sane_tempo(project.tempo);
        let recipe = own(plugin, &clip.audio, tempo).or_else(|| factors(plugin, tempo))?;
        Some((source.clone(), recipe, false))
    }

    /// The stretched copy audio `clip` plays of its channel's sample, made here as [`Stretched::build`]
    /// makes it, and whether it is the clip's own along a tempo curve (which begins where the clip
    /// does in the sampler's region, and holds only what the clip plays). `None` when the clip
    /// plays the sample as it is. As slow as [`Stretched::build`] for one copy.
    pub fn of_clip(project: &Project, bank: &SampleBank, clip: &Clip) -> Option<(AudioBuffer, bool)> {
        let (source, recipe, along) = Self::recipe(project, bank, clip)?;
        Some((recipe.make(&source), along))
    }

    /// A number for how [`Stretched::of_clip`] makes the copy of `clip` (the stretch, the pitch,
    /// the quality and, along a tempo curve, the song's time at every point it reads the curve at):
    /// the same exactly while that copy would come out the same. `None` when the clip plays its
    /// sample as it is.
    pub fn recipe_of_clip(project: &Project, bank: &SampleBank, clip: &Clip) -> Option<u64> {
        let (_, recipe, along) = Self::recipe(project, bank, clip)?;
        let mut hasher = DefaultHasher::new();
        let mut numbers = vec![recipe.time, recipe.pitch, f64::from(u8::from(recipe.quality == Quality::Rhythmic)), f64::from(u8::from(along))];
        if let Some(bend) = &recipe.bend {
            numbers.extend([f64::from(bend.clip.0), f64::from(bend.clip.1), f64::from(bend.clip.2), f64::from(bend.clip.3), bend.from, bend.to, bend.per_tick]);
            numbers.extend(bend.secs.points.iter().flat_map(|&(tick, time)| [tick, time]));
        }
        numbers.iter().for_each(|n| n.to_bits().hash(&mut hasher));
        Some(hasher.finish())
    }

    /// Whether these are exactly the copies `project` plays: nothing to make and nothing to drop.
    pub fn fits(&self, project: &Project, bank: &SampleBank) -> bool {
        let tempo = Tempo::of(project);
        let timings = tempo.timings(project, self);
        let wanted: Vec<_> = wanted(project, bank, &timings).collect();
        let copies = wanted.iter().all(|w| self.0.iter().any(|e| e.is(w))) && self.0.iter().all(|e| wanted.iter().any(|w| e.is(w)));
        copies && self.1 == timings && (timings.is_empty() || tempo == self.2)
    }

    /// The copies `project` plays: those of `old` that still serve, the others made here. This is
    /// the slow part (seconds for a long sample), so never call it holding the renderer lock.
    pub fn build(project: &Project, bank: &SampleBank, old: &Stretched) -> Stretched {
        let tempo = Tempo::of(project);
        let timings = tempo.timings(project, old);
        let mut made = Stretched(Vec::new(), timings, tempo);
        for wanted in wanted(project, bank, &made.1) {
            if made.0.iter().any(|e| e.is(&wanted)) {
                continue;
            }
            let kept = old.0.iter().find(|e| e.is(&wanted)).cloned();
            let (source, recipe) = wanted;
            made.0.push(kept.unwrap_or_else(|| Entry { source: source.clone(), audio: Arc::new(recipe.make(source)), recipe }));
        }
        made
    }

    /// The copy `plugin` plays at `tempo`: while that one is still being made, the nearest in
    /// length and pitch made from the same sample; `None` when the sample plays as it is.
    pub(crate) fn get(&self, plugin: &Plugin, bank: &SampleBank, tempo: f32) -> Option<&Arc<AudioBuffer>> {
        self.nearest(factors(plugin, tempo)?, bank.get(&plugin.sample)?)
    }

    /// The copy a clip with the stretch and pitch of `audio` plays of `plugin`'s sample, as
    /// [`Stretched::get`] finds the sampler's; `None` for a clip with no stretch of its own.
    pub(crate) fn own(&self, plugin: &Plugin, bank: &SampleBank, audio: &AudioProps, tempo: f32) -> Option<&Arc<AudioBuffer>> {
        self.nearest(own(plugin, audio, tempo)?, bank.get(&plugin.sample)?)
    }

    fn nearest(&self, wanted: Recipe, source: &Arc<AudioBuffer>) -> Option<&Arc<AudioBuffer>> {
        let other = |e: &Entry| f64::from(u8::from(e.recipe.quality != wanted.quality));
        let off = |e: &Entry| (e.recipe.time - wanted.time).abs() + (e.recipe.pitch - wanted.pitch).abs() + other(e);
        let whole = self.0.iter().filter(|e| e.recipe.bend.is_none() && Arc::ptr_eq(&e.source, source));
        whole.min_by(|a, b| off(a).total_cmp(&off(b))).map(|e| &e.audio)
    }

    /// The copy `clip` of `channel` plays under its tempo curve, and the seconds of it that have
    /// gone by at `tick` of the clip; `None` when the clip plays what any note of its channel does.
    /// While the copy for a curve just changed is still being made, this is the old curve's.
    pub(crate) fn clip(&self, channel: u32, clip: &Clip, tick: f64) -> Option<(&Arc<AudioBuffer>, f64)> {
        let bends = self.0.iter().filter_map(|e| Some((&e.audio, e.recipe.bend.as_ref()?)));
        let (audio, bend) = bends.into_iter().find(|(_, bend)| bend.clip == (channel, clip.start, clip.len, clip.offset))?;
        Some((audio, bend.secs.secs_at(tick)))
    }

    /// Position in a fixed copy or sample, including the initial trim at the clip's starting tempo.
    pub(crate) fn timing(&self, clip: &Clip, plugin: &Plugin, tick: f64) -> Option<f64> {
        let knots = self.1.get(&(clip.start, clip.len))?.as_ref()?;
        if !forwards(clip, plugin) {
            return None;
        }
        Some(f64::from(clip.offset) * knots.start_secs_per_tick + knots.secs_at(tick))
    }
}
