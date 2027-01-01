//! Live piano-roll audition. The engine chooses the crossed and held notes.
//! This module spaces their attacks on the renderer's clock. The ordinary
//! live-key path still handles plugins, channel settings and note-off.

use super::{LiveKey, LiveSource, Played, Renderer, scrub_voice};
use loopcraft_project::Note;

/// How long an isolated passing note and its highlight last.
pub const SCRUB_PREVIEW_SECS: f32 = 0.060;
const SCRUB_SPACING: f32 = 0.008;
const SCRUB_HORIZON: f32 = 0.048;

/// Leave a gap for the attack that follows, even in a compressed sweep.
fn scrub_gate(step: usize) -> usize {
    step.saturating_sub((step / 4).max(1)).max(1)
}

impl Renderer {
    /// End scrub voices except the notes in `keep` (sorted by index) on the
    /// same instrument. Playing the same key on another input is independent.
    pub fn keep_scrub(&mut self, id: u32, keep: &[usize]) {
        let left = |held| matches!(held, Some(LiveKey { channel, source: LiveSource::Scrub(index) }) if channel != id || keep.binary_search(&index).is_err());
        self.finish_scrub(id, left);
    }

    fn finish_scrub(&mut self, id: u32, left: impl Fn(Option<LiveKey>) -> bool + Copy) {
        if self.scrub_until >= self.elapsed {
            self.pass_unheard(id, left);
        }
        self.let_go(left);
    }

    /// The pointer can leave its last destination before the callback plays it.
    /// Shorten the original attack in place. Its echoes still go away on release.
    fn pass_unheard(&mut self, id: u32, left: impl Fn(Option<LiveKey>) -> bool) {
        let limit = self.elapsed.saturating_add(self.scrub_frames(SCRUB_HORIZON) as u64);
        let spacing = self.scrub_frames(SCRUB_SPACING) as u64;
        let next = self.scrub_until;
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
        self.scrub_until = until;
    }

    fn scrub_frames(&self, seconds: f32) -> usize {
        (self.sample_rate * seconds).round().max(1.) as usize
    }

    /// Include brief notes and anything queued for a later block. Other
    /// sources on the same instrument keep their own release keys.
    pub fn stop_scrub(&mut self) {
        self.scrub_until = 0;
        self.let_go(scrub_voice);
    }

    /// The crossed notes come in travel order, grouped by distance from
    /// the previous pointer. Start each group on a separate audio frame,
    /// then sustain the new notes under the pointer. Return the number
    /// of crossed notes that fit before the destination.
    pub fn scrub_on<'a>(&mut self, channel: usize, crossed: &[(u32, &Note)], notes: impl Iterator<Item = (usize, &'a Note)> + Clone) -> usize {
        let Some(id) = self.project.channels.get(channel).map(|ch| ch.id) else { return 0 };
        // Spend at most half the remaining time on each jump. Never move
        // back across attacks already queued by a previous pointer update.
        let first = self.scrub_until.saturating_sub(self.elapsed) as usize;
        let room = self.scrub_frames(SCRUB_HORIZON).saturating_sub(first);
        let mut groups = 0;
        let mut count = 0;
        for chord in crossed.chunk_by(|a, b| a.0 == b.0).take(room) {
            groups += 1;
            count += chord.len();
        }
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
        let linger = self.scrub_frames(SCRUB_PREVIEW_SECS);
        if self.scrub_until != 0 && self.elapsed < self.scrub_until.saturating_add(linger as u64) {
            let repeated = |held| {
                matches!(held, Some(LiveKey { channel, source: LiveSource::Ringing(key) })
                if channel == id && last.get(usize::from(key)).is_some_and(Option::is_some))
            };
            self.finish_scrub(id, repeated);
        }
        self.scrub_until = self.elapsed.saturating_add(arrival as u64);
        let tps = self.ticks_per_sample(self.block_tempo());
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
        self.hold_live(channel, taps.chain(held));
        count
    }
}
