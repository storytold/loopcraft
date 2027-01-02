//! Live piano-roll audition. The engine chooses the crossed and held notes.
//! This module spaces their attacks on the renderer's clock. The ordinary
//! live-key path still handles plugins, channel settings and note-off.

use super::{LiveKey, LiveSource, MAX_VOICES, Played, Renderer, channel, scrub_voice};
use loopcraft_project::{Channel, Note, PluginKind};

/// How long an isolated passing note and its highlight last.
pub const SCRUB_PREVIEW_SECS: f32 = 0.060;
const SCRUB_SPACING: f32 = 0.008;
const SCRUB_HORIZON: f32 = 0.048;

/// Leave a gap for the attack that follows, even in a compressed sweep.
fn scrub_gate(step: usize) -> usize {
    step.saturating_sub((step / 4).max(1)).max(1)
}

impl Renderer {
    pub fn is_scrubbing(&self) -> bool {
        self.scrub_until.is_some()
    }

    /// End scrub voices except the notes in `keep` (sorted by index) on the
    /// same instrument. Playing the same key on another input is independent.
    pub fn keep_scrub(&mut self, id: u32, keep: &[usize]) {
        let left = |held| matches!(held, Some(LiveKey { channel, source: LiveSource::Scrub(index) }) if channel != id || keep.binary_search(&index).is_err());
        self.finish_scrub(id, left);
    }

    fn finish_scrub(&mut self, id: u32, left: impl Fn(Option<LiveKey>) -> bool + Copy) {
        if let Some(next) = self.scrub_until.filter(|&end| end >= self.elapsed) {
            self.pass_unheard(id, left, next);
        }
        self.let_go(left);
    }

    /// The pointer can leave its last destination before the callback plays it.
    /// Shorten the original attack in place. Its echoes still go away on release.
    fn pass_unheard(&mut self, id: u32, left: impl Fn(Option<LiveKey>) -> bool, next: u64) {
        let limit = self.elapsed.saturating_add(self.scrub_frames(SCRUB_HORIZON) as u64);
        let spacing = self.scrub_frames(SCRUB_SPACING) as u64;
        let mut until = next;
        let mut pass = |owner: &mut Option<LiveKey>, gate: &mut f64, frame: u64, unit: f64| {
            let Some(key) = owner else { return };
            if key.channel != id || !left(Some(*key)) {
                return;
            }
            let end = if matches!(key.source, LiveSource::Ringing(_)) { next } else { limit };
            let step = spacing.min(end.saturating_sub(frame));
            key.source = LiveSource::Crossed;
            *gate = gate.min(scrub_gate(step as usize) as f64 * unit);
            until = until.max(frame.saturating_add(step));
        };
        for p in self.pending.iter_mut().filter(|p| !p.started && p.on == 0.) {
            pass(&mut p.played, &mut p.gate, self.elapsed, 1.);
        }
        for v in self.voices.iter_mut().filter(|v| v.onset && v.delay == 0) {
            pass(&mut v.played, &mut v.gate, self.elapsed, 1.);
        }
        for g in self.gates.iter_mut().filter(|g| g.on == 0.) {
            pass(&mut g.played, &mut g.off, self.elapsed, 1.);
        }
        if self.waiting.iter().any(|w| w.event.at == 0. && left(w.played)) {
            // A heap has no mutable iterator. Reuse its storage and ordering keys.
            let mut queued = std::mem::take(&mut self.waiting).into_vec();
            for w in queued.iter_mut().filter(|w| w.event.at == 0.) {
                pass(&mut w.played, &mut w.event.len, w.frame, w.tps);
            }
            self.waiting = queued.into();
        }
        self.scrub_until = Some(until);
    }

    fn scrub_frames(&self, seconds: f32) -> usize {
        (self.sample_rate * seconds).round().max(1.) as usize
    }

    /// Include brief notes and anything queued for a later block. Other
    /// sources on the same instrument keep their own release keys.
    pub fn stop_scrub(&mut self) {
        self.scrub_until = None;
        self.let_go(scrub_voice);
    }

    /// The crossed notes come in travel order, grouped by distance from
    /// the previous pointer. Start each group on a separate audio frame,
    /// then sustain the new notes under the pointer. Return the number
    /// of crossed notes that fit before the destination.
    pub fn scrub_on<'a>(&mut self, channel: usize, crossed: &[(u32, &Note)], notes: impl Iterator<Item = (usize, &'a Note)> + Clone) -> usize {
        self.with_live_channels(|r, channels, tps| r.queue_scrub(channels, channel, tps, crossed, notes))
    }

    /// Count whole chords that fit, leaving space for the sounding notes.
    /// The plugin queue only drains after a whole block has been scheduled.
    fn passing_chords<'a>(
        &mut self,
        channels: &[Channel],
        channel: usize,
        tps: f64,
        crossed: &[(u32, &Note)],
        notes: impl Iterator<Item = (usize, &'a Note)>,
        room: usize,
    ) -> (usize, usize) {
        if crossed.is_empty() || room == 0 {
            return (0, 0);
        }
        let Some(id) = channels.get(channel).map(|ch| ch.id) else { return (0, 0) };
        let mut uses_plugins = false;
        channel::layers(channels, channel, |_, ch| uses_plugins |= ch.plugin.kind == PluginKind::HostedInstrument);
        let hosted = |i: usize| channels.get(i).is_some_and(|ch| ch.plugin.kind == PluginKind::HostedInstrument);
        let deadline = self.elapsed.saturating_add(self.scrub_frames(SCRUB_HORIZON) as u64);
        let longest = self.scrub_frames(SCRUB_PREVIEW_SECS) as f64 * tps;
        let mut cost = |n: &Note, len: f64| {
            self.events.clear();
            let note = Played { len, ..Played::written(n, id) };
            channel::expand(channels, channel, &note, &self.chord, &mut self.events);
            self.events.iter().filter(|e| hosted(e.channel) && e.at < len).count()
        };
        // Reserve at least half for a landing in a subsequent pointer update.
        // If the landing is known, include every layer in its first frame.
        let mut slots = if uses_plugins {
            let queued = self.waiting.iter().filter(|w| w.frame <= deadline && hosted(w.event.channel)).count();
            let landing = notes.fold(0usize, |n, (_, note)| n.saturating_add(cost(note, tps)));
            MAX_VOICES.saturating_sub(self.pending.len()).saturating_sub(queued).saturating_sub(landing.max(MAX_VOICES / 2))
        } else {
            MAX_VOICES
        };
        let mut groups = 0;
        let mut count = 0;
        'chords: for chord in crossed.chunk_by(|a, b| a.0 == b.0).take(room) {
            if uses_plugins {
                for &(_, n) in chord {
                    let Some(left) = slots.checked_sub(cost(n, longest)) else { break 'chords };
                    slots = left;
                }
            }
            groups += 1;
            count += chord.len();
        }
        (groups, count)
    }

    fn queue_scrub<'a>(
        &mut self,
        channels: &[Channel],
        channel: usize,
        tps: f64,
        crossed: &[(u32, &Note)],
        notes: impl Iterator<Item = (usize, &'a Note)> + Clone,
    ) -> usize {
        let Some(id) = channels.get(channel).map(|ch| ch.id) else { return 0 };
        // Spend at most half the remaining time on each jump. Never move
        // back across attacks already queued by a previous pointer update.
        let first = self.scrub_until.unwrap_or_default().saturating_sub(self.elapsed) as usize;
        let room = self.scrub_frames(SCRUB_HORIZON).saturating_sub(first);
        let linger = self.scrub_frames(SCRUB_PREVIEW_SECS);
        let (groups, count) = self.passing_chords(channels, channel, tps, crossed, notes.clone(), room);
        let crossed = crossed.get(..count).unwrap_or_default();
        let step = (room / 2 / groups.max(1)).clamp(1, self.scrub_frames(SCRUB_SPACING));
        let arrival = first.saturating_add(step.saturating_mul(groups));
        // Leave a gap before re-striking the same pitch. A lone passing
        // note has time to speak even if the pointer lands on a rest.
        let mut last = [None; 128];
        for (index, (_, n)) in crossed.iter().enumerate() {
            if let Some(slot) = last.get_mut(usize::from(n.key)) {
                *slot = Some(index);
            }
        }
        for (_, n) in notes.clone() {
            if let Some(slot) = last.get_mut(usize::from(n.key)) {
                *slot = Some(crossed.len()); // the destination follows all the taps
            }
        }
        if self.scrub_until.is_some_and(|end| self.elapsed < end.saturating_add(linger as u64)) {
            let repeated = |held| {
                matches!(held, Some(LiveKey { channel, source: LiveSource::Ringing(key) })
                if channel == id && last.get(usize::from(key)).is_some_and(Option::is_some))
            };
            self.finish_scrub(id, repeated);
        }
        self.scrub_until = Some(self.elapsed.saturating_add(arrival as u64));
        let mut at = first;
        let mut previous = None;
        let taps = crossed.iter().enumerate().map(|(index, &(distance, n))| {
            if previous.replace(distance).is_some_and(|p| p != distance) {
                at = at.saturating_add(step);
            }
            let (gate, source) = if last.get(usize::from(n.key)) == Some(&Some(index)) {
                (linger.saturating_sub(at).max(1), LiveSource::Ringing(n.key))
            } else {
                (scrub_gate(step), LiveSource::Crossed)
            };
            let note = Played { len: gate as f64 * tps, ..Played::written(n, id) };
            (note, LiveKey { channel: id, source }, at)
        });
        let held = notes.map(|(index, n)| {
            let note = Played { len: f64::INFINITY, ..Played::written(n, id) };
            (note, LiveKey { channel: id, source: LiveSource::Scrub(index) }, arrival)
        });
        self.hold_live(channels, channel, tps, taps.chain(held));
        count
    }
}
