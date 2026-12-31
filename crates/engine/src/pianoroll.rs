//! Piano-roll tools: quantize, legato, chords, arpeggios, strumming, humanising, flipping, scale
//! snapping, slicing, chopping, thinning and gluing, inserting and deleting space in a channel's score, the claw machine and
//! flams, the level tools (scale levels, an LFO over
//! velocity, pan, fine pitch, filter cutoff or resonance) and the per-note switches and amounts (mute, slide, portamento, fine pitch,
//! transpose, length, and all of them at once in `note.props`). Each addresses `channel?`,
//! `pattern?` and `indexes?` (every note when omitted) like `note.edit`; `note.stamp` lays down a
//! chord or a scale run from one root. Chord and scale spellings are the textbook interval tables;
//! the random source is SplitMix64 (Steele, Lea & Flood, "Fast Splittable Pseudorandom Number
//! Generators", 2014), so a given `seed` always gives the same result. [`State`] is what the piano
//! roll's own switches are set to.

use std::collections::{BTreeMap, BTreeSet};

use loopcraft_audio::channel::{self, Event, Played, Tone};
use loopcraft_project::{
    Channel, ChannelSettings, ClipSource, MAX_PATTERN_BARS, MarkerKind, Note, PPQ, PluginKind, Project, ROOT_KEY, STEP, Target as Driven, Tick, drum_machine,
    drum_pads, sampler,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::commands::{Command, apply_note, cmd, flag, index, missing, need, notes_mut, text};
use crate::{Error, Result, Session};

macro_rules! addressed {
    ($rest:literal) => {
        concat!("channel?, pattern?, indexes? (all when omitted)", $rest)
    };
}

pub const COMMANDS: &[Command] = &[
    cmd("piano.scale", "Piano roll scale", "", "", "scale? (scale name or off), root? (0–11), draw?, midi?, typing? (snap to scale)", set_scale),
    cmd("piano.snap", "Piano roll snap", "", "", crate::arrange::SNAP_PARAMS, |s, p| crate::arrange::set_snap(&mut s.view.piano.snap, p)),
    cmd(
        "note.quantize",
        "Quantize notes",
        "",
        "",
        addressed!(
            ", grid? (ticks, default 24), strength? (0–1, default 1), tolerance? (ticks: only starts this close to their grid line move; default any), lengths? (keep-length|keep-end|snap-length|snap-end: what a note's length does as its start moves; default keep-length)"
        ),
        quantize,
    ),
    cmd("note.legato", "Legato", "", "", addressed!(""), legato),
    cmd("note.staccato", "Staccato", "", "", addressed!(", factor? (0–1, default 0.5)"), staccato),
    cmd("note.chord", "Build chords", "", "", addressed!(", kind (major|minor|dim|aug|sus2|sus4|maj7|min7|dom7|power)"), chord),
    cmd(
        "note.arpeggiate",
        "Arpeggiate",
        "",
        "",
        addressed!(", grid? (ticks, default 24), direction? (up|down|updown), range? (octaves the run climbs through, 1–4)"),
        arpeggiate,
    ),
    cmd(
        "pianoRoll.writeArpeggio",
        "Write channel arpeggio to score",
        "",
        "",
        "channel?, pattern?: the notes the channel's arpeggiator plays become the channel's written notes in the pattern, and the arpeggiator is switched off so they play once",
        write_arpeggio,
    ),
    cmd(
        "note.strum",
        "Strum",
        "",
        "",
        addressed!(", amount (ticks between chord tones; negative strums downwards), alternate? (every other chord the other way)"),
        strum,
    ),
    cmd(
        "note.randomize",
        "Randomize notes",
        "",
        "",
        addressed!(", velocity? (0–1 amount), timing? (ticks), seed? (integer, for reproducibility)"),
        |s, p| scatter(s, p, 0.0, 0.0),
    ),
    cmd(
        "note.humanize",
        "Humanize notes",
        "",
        "",
        addressed!(", velocity? (0–1 amount, default 0.08), timing? (ticks, default 4), seed? (integer, for reproducibility)"),
        |s, p| scatter(s, p, 0.08, 4.0),
    ),
    cmd(
        "note.scaleLevels",
        "Scale levels",
        "",
        "",
        addressed!(
            ", field? (velocity|pan|fine|cutoff|resonance|release, default velocity), multiply? (0–4, default 1), offset? (-1–1 of the field's range, default 0), tension? (-1–1: bends the levels up or down before they are scaled)"
        ),
        scale_levels,
    ),
    cmd(
        "note.lfo",
        "Level LFO",
        "",
        "",
        addressed!(
            ", field? (velocity|pan|fine|cutoff|resonance|release, default velocity), shape? (sine|triangle|saw|random), rate (beats a cycle, 0.0625–64), depth (0–1 of the field's range), phase? (0–1 of a cycle), center? (the level it swings around, in the field's units; each note's own when omitted), seed? (integer, for the random shape)"
        ),
        lfo,
    ),
    cmd(
        "note.thin",
        "Thin out notes",
        "",
        "",
        addressed!(", every (2–64: one note in this many goes, in time order), offset? (which one of them, default 0)"),
        thin,
    ),
    cmd(
        "note.chop",
        "Chop notes",
        "",
        "",
        addressed!(
            ", grid? (ticks, default 24: how far apart the cuts are; a note the cuts cross becomes repeated notes), gate? (0–1 of each piece that sounds, default 1), align? (note: cuts a grid step apart from each note's start, the default; score: cuts on the score's grid lines)"
        ),
        chop,
    ),
    cmd("note.flip", "Flip notes", "", "", addressed!(", axis (time|pitch)"), flip),
    cmd(
        "note.rotate",
        "Rotate notes",
        "",
        "",
        addressed!(
            ", by (ticks; negative is left), span? (ticks they go round; default the pattern's length, answered as span): a note pushed past the end comes in at the start keeping its key and length, and one starting past the span stays"
        ),
        rotate,
    ),
    cmd(
        "note.claw",
        "Claw machine",
        "",
        "",
        addressed!(
            ", period? (beats: 1, 2, 4, 8 or 16; default 1), parts? (2, 3 or 4 parts of a period, or 0 or none to cut nothing; default 4), cut? (which part goes, from 1; default the last), spread? (-1–1: time runs fast at a period's start and slow at its end, or the other way; default 0), close_up? (the gap is closed and the notes keep their lengths, instead of what is left filling the period again), keep_short? (notes squeezed under a 64th stay, a 64th long)"
        ),
        claw,
    ),
    cmd(
        "note.flam",
        "Flam",
        "",
        "",
        addressed!(
            ", ms? (-100–100) or ticks? (-96–96): how far apart the two strokes are (negative: a grace note leads the stroke, positive: a second stroke follows it; default -33 ms), early? (the strokes end where the note was instead of starting there), velocity? (0–1 of the note's, for the added stroke; default 0.66)"
        ),
        flam,
    ),
    cmd(
        "note.scale",
        "Snap to scale",
        "",
        "",
        addressed!(", root (0–11), kind (major|minor|dorian|phrygian|lydian|mixolydian|harmonic-minor|pentatonic-major|pentatonic-minor|blues)"),
        |s, p| snap_to(s, p, "root", "kind"),
    ),
    cmd(
        "note.limit",
        "Limit to scale",
        "",
        "",
        addressed!(", key (0–11), scale (as note.scale's kind): note.scale under the names the generators use"),
        |s, p| snap_to(s, p, "key", "scale"),
    ),
    cmd("note.slice", "Slice notes", "", "", addressed!(", tick"), slice),
    cmd("note.glue", "Glue notes", "", "", addressed!(""), glue),
    cmd(
        "note.stretch",
        "Stretch notes",
        "",
        "",
        addressed!(
            ", end (ticks: where the notes' phrase is to end; its gaps and lengths scale alike from its earliest start), shortest? (ticks: the least the phrase lasts, default 1)"
        ),
        stretch_phrase,
    ),
    cmd(
        "pianoRoll.insertSpace",
        "Insert space in the score",
        "",
        "",
        "channel?, pattern?, start?, end? (ticks; the piano roll's time selection when omitted), slice? (a note across start is cut there and its second part moves too; else it stays as it is): the channel's notes from start on move later by the range's length",
        insert_space,
    ),
    cmd(
        "pianoRoll.deleteSpace",
        "Delete space in the score",
        "",
        "",
        "channel?, pattern?, start?, end? (ticks; the piano roll's time selection when omitted): the channel's notes in the range go, a note across an edge loses what lies inside, and later notes move earlier to close the gap",
        delete_space,
    ),
    cmd("note.mute", "Mute notes", "", "", addressed!(", muted? (each note toggles when omitted)"), |s, p| switch(s, p, "muted", |n| &mut n.muted)),
    cmd("note.slide", "Slide notes", "", "", addressed!(", on? (each note toggles when omitted)"), |s, p| switch(s, p, "on", |n| &mut n.slide)),
    cmd("note.porta", "Portamento notes", "", "", addressed!(", on? (each note toggles when omitted)"), |s, p| switch(s, p, "on", |n| &mut n.porta)),
    cmd("note.transpose", "Transpose notes", "", "", addressed!(", semitones (shortened where the notes would leave the keyboard)"), transpose),
    cmd("note.setLength", "Set note length", "", "", addressed!(", len (ticks)"), set_length),
    cmd("note.fine", "Fine-tune notes", "", "", addressed!(", cents (-100–100)"), fine),
    cmd(
        "note.props",
        "Note properties",
        "",
        "",
        addressed!(
            ", velocity? (0–1), pan? (-1–1), fine? (cents), cutoff? and resonance? (-1–1, added to the instrument's filter knobs), release? (-1–1: the instrument's release times 2^(2×release)), start?, len? (ticks), muted?, slide?, porta?, relative? (the numbers are added to each note's own)"
        ),
        props,
    ),
    cmd(
        "note.stamp",
        "Stamp notes",
        "",
        "",
        "channel?, pattern?, start (ticks), key, len?, vel?, pan? (as note.add), kind (a chord of note.chord, or \"scale\": a run up the scale from the key), scale? (the run's, as note.scale's kind; default major)",
        stamp,
    ),
];

/// Chord kinds and the semitones their other tones sit above the root.
pub const CHORDS: &[(&str, &[u8])] = &[
    ("major", &[4, 7]),
    ("minor", &[3, 7]),
    ("dim", &[3, 6]),
    ("aug", &[4, 8]),
    ("sus2", &[2, 7]),
    ("sus4", &[5, 7]),
    ("maj7", &[4, 7, 11]),
    ("min7", &[3, 7, 10]),
    ("dom7", &[4, 7, 10]),
    ("power", &[7]),
    ("octave", &[12]),
];

/// Scale kinds and their tones as semitones above the root.
pub const SCALES: &[(&str, &[u8])] = &[
    ("major", &[0, 2, 4, 5, 7, 9, 11]),
    ("minor", &[0, 2, 3, 5, 7, 8, 10]),
    ("dorian", &[0, 2, 3, 5, 7, 9, 10]),
    ("phrygian", &[0, 1, 3, 5, 7, 8, 10]),
    ("lydian", &[0, 2, 4, 6, 7, 9, 11]),
    ("mixolydian", &[0, 2, 4, 5, 7, 9, 10]),
    ("harmonic-minor", &[0, 2, 3, 5, 7, 8, 11]),
    ("pentatonic-major", &[0, 2, 4, 7, 9]),
    ("pentatonic-minor", &[0, 3, 5, 7, 10]),
    ("blues", &[0, 3, 5, 6, 7, 10]),
];

/// Whether `key` is one of `tones` (semitones above `root`, as in [`SCALES`]).
pub fn in_scale(key: u8, root: u8, tones: &[u8]) -> bool {
    tones.contains(&((key % 12 + 12 - root % 12) % 12))
}

const MAX_TICK: i64 = loopcraft_project::MAX_TICK as i64;
/// The coarsest grid or offset a tool takes: the longest bar a time signature makes (32/1: 32
/// whole notes), so a bar snap is a grid in every signature.
pub const MAX_GRID: f64 = (loopcraft_project::PPQ * 4 * 32) as f64;
/// The most notes one command may create.
pub(crate) const MAX_NEW: usize = 16_384;
/// The most keys one arpeggio runs over, as playback takes them.
const MAX_CHORD: usize = 16;

#[derive(Clone, Copy)]
pub(crate) enum Direction {
    Up,
    Down,
    UpDown,
}

/// The ways an arpeggio runs, by name.
pub(crate) const DIRECTIONS: &[(&str, Direction)] = &[("up", Direction::Up), ("down", Direction::Down), ("updown", Direction::UpDown)];

/// `tones` (lowest first) in the order an arpeggio plays them, once through.
pub(crate) fn run_of<T: Clone>(mut tones: Vec<T>, direction: Direction) -> Vec<T> {
    match direction {
        Direction::Up => {}
        Direction::Down => tones.reverse(),
        // Up, then back down without repeating the top or bottom tone.
        Direction::UpDown => {
            let back: Vec<T> = tones.iter().rev().skip(1).take(tones.len().saturating_sub(2)).cloned().collect();
            tones.extend(back);
        }
    }
    tones
}

/// SplitMix64 (see the module notes): the same seed always gives the same numbers.
pub(crate) struct Rng(pub u64);

impl Rng {
    pub(crate) fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// The next number, mapped to -1..1.
    pub(crate) fn signed(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0
    }
}

pub(crate) fn bad(message: String) -> Error {
    Error::BadParam(message)
}

/// A number in `min..=max`; `default` when left out.
fn ranged(p: &Value, key: &str, min: f64, max: f64, default: Option<f64>) -> Result<f64> {
    let value = match p.get(key).filter(|v| !v.is_null()) {
        None => default,
        Some(v) => v.as_f64(),
    };
    value.filter(|v| (min..=max).contains(v)).ok_or_else(|| bad(format!("'{key}' must be a number from {min} to {max}")))
}

/// A named option out of `table`; `default` when left out.
fn choice<T: Copy>(p: &Value, key: &str, table: &[(&str, T)], default: Option<T>) -> Result<T> {
    let found = match p.get(key).filter(|v| !v.is_null()) {
        None => default,
        Some(_) => text(p, key).and_then(|name| table.iter().find(|(n, _)| *n == name)).map(|(_, v)| *v),
    };
    found.ok_or_else(|| bad(format!("'{key}' must be one of: {}", table.iter().map(|(n, _)| *n).collect::<Vec<_>>().join(", "))))
}

/// The addressed notes and `indexes` as sorted, distinct positions in them (every note when omitted).
fn picked<'a>(s: &'a mut Session, p: &Value) -> Result<(&'a mut Vec<Note>, Vec<usize>)> {
    let notes = notes_mut(s, p)?;
    let len = notes.len();
    let Some(list) = p.get("indexes").filter(|v| !v.is_null()) else { return Ok((notes, (0..len).collect())) };
    let mut out = list
        .as_array()
        .ok_or_else(|| bad("'indexes' must be a list of note indexes".into()))?
        .iter()
        .map(|v| crate::commands::whole(v).filter(|i| *i < len).ok_or_else(|| Error::NotFound(format!("note {v}"))))
        .collect::<Result<Vec<_>>>()?;
    out.sort_unstable();
    out.dedup();
    Ok((notes, out))
}

/// Applies `f` to each picked note and reports how many it changed.
fn change(notes: &mut [Note], indexes: &[usize], mut f: impl FnMut(&mut Note)) -> Value {
    let mut changed = 0;
    for i in indexes {
        let Some(n) = notes.get_mut(*i) else { continue };
        let before = n.clone();
        f(n);
        changed += usize::from(*n != before);
    }
    json!({"changed": changed})
}

/// Drops the notes at `gone` (sorted).
fn remove(notes: &mut Vec<Note>, gone: &[usize]) {
    let mut i = 0;
    notes.retain(|_| {
        i += 1;
        gone.binary_search(&(i - 1)).is_err()
    });
}

/// The picked notes that start together, by start tick.
fn chords(notes: &[Note], indexes: &[usize]) -> BTreeMap<u32, Vec<usize>> {
    let mut groups: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    for (i, n) in indexes.iter().filter_map(|i| Some((*i, notes.get(*i)?))) {
        groups.entry(n.start).or_default().push(i);
    }
    groups
}

fn end(n: &Note) -> i64 {
    i64::from(n.start) + i64::from(n.len)
}

fn to_tick(v: i64) -> u32 {
    v.clamp(0, MAX_TICK) as u32
}

fn to_len(v: i64) -> u32 {
    v.clamp(1, MAX_TICK) as u32
}

fn new_indexes(from: usize, notes: &[Note]) -> Vec<usize> {
    (from..notes.len()).collect()
}

fn quantize(s: &mut Session, p: &Value) -> Result<Value> {
    let grid = ranged(p, "grid", 1.0, MAX_GRID, Some(f64::from(STEP)))? as i64;
    let strength = ranged(p, "strength", 0.0, 1.0, Some(1.0))?;
    // A start further than this from its grid line stays where it is, and so does its note.
    let tolerance = ranged(p, "tolerance", 0.0, MAX_GRID, Some(MAX_GRID))? as i64;
    // `ends: true` is the older spelling of snap-end, still sent by recorded macros and scripts.
    let old = if flag(p, "ends").unwrap_or(false) { Lengths::SnapEnd } else { Lengths::KeepLength };
    let lengths = choice(p, "lengths", LENGTHS, Some(old))?;
    let snap = |v: i64| (v + grid / 2) / grid * grid;
    let pull = |v: i64, to: i64| v + ((to - v) as f64 * strength).round() as i64;
    let (notes, indexes) = picked(s, p)?;
    Ok(change(notes, &indexes, |n| {
        let (start, stop, len) = (i64::from(n.start), end(n), i64::from(n.len));
        // Closeness is to the nearest grid line, whatever line the start then goes to.
        if (snap(start) - start).abs() > tolerance {
            return;
        }
        let to = match lengths {
            // A kept end needs a start before it: the last grid line before the end, when the
            // nearest one is not.
            Lengths::KeepEnd if snap(start) >= stop => (stop - 1) / grid * grid,
            _ => snap(start),
        };
        n.start = to_tick(pull(start, to));
        // A snapped length or end aims at least one grid step past the snapped start.
        n.len = to_len(match lengths {
            Lengths::KeepLength => len,
            Lengths::KeepEnd => stop - i64::from(n.start),
            Lengths::SnapLength => pull(len, snap(len).max(grid)),
            Lengths::SnapEnd => pull(stop, snap(stop).max(to + grid)) - i64::from(n.start),
        });
    }))
}

/// What quantizing does to a note's length besides moving its start.
#[derive(Clone, Copy)]
enum Lengths {
    KeepLength,
    KeepEnd,
    SnapLength,
    SnapEnd,
}

const LENGTHS: &[(&str, Lengths)] =
    &[("keep-length", Lengths::KeepLength), ("keep-end", Lengths::KeepEnd), ("snap-length", Lengths::SnapLength), ("snap-end", Lengths::SnapEnd)];

fn legato(s: &mut Session, p: &Value) -> Result<Value> {
    let (notes, indexes) = picked(s, p)?;
    let starts: BTreeSet<u32> = indexes.iter().filter_map(|i| notes.get(*i)).map(|n| n.start).collect();
    Ok(change(notes, &indexes, |n| {
        if let Some(next) = starts.range(n.start.saturating_add(1)..).next() {
            n.len = next.saturating_sub(n.start).max(1);
        }
    }))
}

/// The `notes` (a phrase, from its earliest start to its last end) stretched to end at the tick
/// `end`: every note's start and end are scaled alike from the earliest start, so notes that met
/// still meet and the last end lands on `end`. The phrase is never shorter than `shortest`, no
/// note shorter than a tick, and nothing ends past [`loopcraft_project::MAX_TICK`].
pub fn stretched(notes: &[Note], end: Tick, shortest: Tick) -> Vec<Note> {
    let last_end = notes.iter().map(|n| n.start.saturating_add(n.len)).max();
    let (Some(anchor), Some(last)) = (notes.iter().map(|n| n.start).min(), last_end) else { return Vec::new() };
    let max = loopcraft_project::MAX_TICK;
    let room = i64::from(max.saturating_sub(anchor)).max(1);
    let span = (i64::from(end) - i64::from(anchor)).max(i64::from(shortest.max(1))).min(room);
    let ratio = span as f64 / f64::from(last.saturating_sub(anchor).max(1));
    let at = |tick: Tick| anchor.saturating_add((f64::from(tick.saturating_sub(anchor)) * ratio).round() as Tick).min(max);
    // Every start and end the notes have, in order, each placed once (so notes that met still meet)
    // where rounding puts it, but squeezed no closer than keeps each note a tick long: no later than
    // leaves every note from it room before the target, no earlier than a tick past every note to
    // it. Only a phrase with fewer ticks than notes end to end runs past the target.
    let mut ticks: Vec<Tick> = notes.iter().flat_map(|n| [n.start, n.start.saturating_add(n.len)]).collect();
    ticks.sort_unstable();
    ticks.dedup();
    let index = |tick: Tick| ticks.binary_search(&tick).unwrap_or(0);
    let (mut ends_of, mut starts_of) = (vec![Vec::new(); ticks.len()], vec![Vec::new(); ticks.len()]);
    for n in notes {
        let (from, to) = (index(n.start), index(n.start.saturating_add(n.len)));
        if from < to {
            ends_of[from].push(to);
            starts_of[to].push(from);
        }
    }
    let top = ticks.len().saturating_sub(1);
    let mut latest = vec![ticks.last().map_or(anchor, |t| at(*t)); ticks.len()];
    for i in (0..top).rev() {
        latest[i] = ends_of[i].iter().fold(latest[i + 1], |most, &to| most.min(latest[to].saturating_sub(1)));
    }
    let mut placed: Vec<Tick> = Vec::with_capacity(ticks.len());
    for (i, tick) in ticks.iter().enumerate() {
        let earliest = starts_of[i].iter().fold(placed.last().copied().unwrap_or(anchor), |least, &from| least.max(placed[from].saturating_add(1)));
        placed.push(at(*tick).min(latest[i]).max(earliest));
    }
    let place = |tick: Tick| placed.get(index(tick)).copied().unwrap_or(anchor);
    notes
        .iter()
        .map(|n| {
            let start = place(n.start);
            let len = place(n.start.saturating_add(n.len)).saturating_sub(start).clamp(1, max.saturating_sub(start).max(1));
            Note { start, len, ..n.clone() }
        })
        .collect()
}

/// The longest `shortest` a stretch takes: the longest bar a time signature makes (32/1), so the
/// bar snap of every time signature is a floor it accepts.
const MAX_SHORTEST: f64 = (PPQ * 4 * 32) as f64;

fn stretch_phrase(s: &mut Session, p: &Value) -> Result<Value> {
    let end = ranged(p, "end", 0.0, MAX_TICK as f64, None)? as Tick;
    let shortest = ranged(p, "shortest", 1.0, MAX_SHORTEST, Some(1.0))? as Tick;
    let (notes, indexes) = picked(s, p)?;
    let held: Vec<Note> = indexes.iter().filter_map(|i| notes.get(*i).cloned()).collect();
    let mut now = stretched(&held, end, shortest).into_iter();
    Ok(change(notes, &indexes, |n| {
        if let Some(to) = now.next() {
            (n.start, n.len) = (to.start, to.len);
        }
    }))
}

fn staccato(s: &mut Session, p: &Value) -> Result<Value> {
    let factor = ranged(p, "factor", 0.0, 1.0, Some(0.5))?;
    let (notes, indexes) = picked(s, p)?;
    Ok(change(notes, &indexes, |n| n.len = to_len((f64::from(n.len) * factor).round() as i64)))
}

/// The stamp that is not a chord: the tones of a scale one after the other.
pub const STAMP_RUN: &str = "scale";

/// What the stamp `kind` lays down from `root`: the root with the other tones of a chord of
/// [`CHORDS`] on top, or ([`STAMP_RUN`]) the tones of `scale` one after the other, each as long as
/// the root, up to the octave. `None` when the chord or the scale is not one we know.
pub fn stamped(kind: &str, scale: &str, root: &Note) -> Option<Vec<Note>> {
    let tone = |above: u8, nth: u32| Note {
        key: root.key.saturating_add(above).min(127),
        start: root.start.saturating_add(nth.saturating_mul(root.len)).min(loopcraft_project::MAX_TICK),
        ..root.clone()
    };
    let mut made: Vec<Note> = if kind == STAMP_RUN {
        let tones = SCALES.iter().find(|s| s.0 == scale)?.1;
        (0..).zip(tones.iter().copied().chain([12])).map(|(nth, above)| tone(above, nth)).collect()
    } else {
        let tones = CHORDS.iter().find(|c| c.0 == kind)?.1;
        [0].iter().chain(tones).map(|above| tone(*above, 0)).collect()
    };
    // At the top of the keyboard tones meet on the last key.
    made.dedup_by_key(|n| (n.key, n.start));
    Some(made)
}

fn stamp(s: &mut Session, p: &Value) -> Result<Value> {
    need(p, "start")?;
    need(p, "key")?;
    let mut root = Note::default();
    apply_note(p, &mut root);
    let chords = || CHORDS.iter().map(|c| c.0).collect::<Vec<_>>().join(", ");
    let made = stamped(text(p, "kind").unwrap_or_default(), text(p, "scale").unwrap_or("major"), &root)
        .ok_or_else(|| bad(format!("'kind' must be \"{STAMP_RUN}\" (with 'scale' as note.scale's kind) or one of: {}", chords())))?;
    let notes = notes_mut(s, p)?;
    let from = notes.len();
    notes.extend(made);
    Ok(json!({"indexes": new_indexes(from, notes)}))
}

fn chord(s: &mut Session, p: &Value) -> Result<Value> {
    let tones = choice(p, "kind", CHORDS, None)?;
    let (notes, indexes) = picked(s, p)?;
    let from = notes.len();
    for root in indexes.iter().filter_map(|i| notes.get(*i).cloned()).collect::<Vec<_>>() {
        for tone in tones {
            let key = root.key.saturating_add(*tone).min(127);
            if !notes.iter().any(|n| n.key == key && n.start == root.start) {
                notes.push(Note { key, ..root.clone() });
            }
        }
    }
    Ok(json!({"indexes": new_indexes(from, notes)}))
}

fn arpeggiate(s: &mut Session, p: &Value) -> Result<Value> {
    let grid = ranged(p, "grid", 1.0, MAX_GRID, Some(f64::from(STEP)))? as u32;
    let direction = choice(p, "direction", DIRECTIONS, Some(Direction::Up))?;
    let range = ranged(p, "range", 1.0, 4.0, Some(1.0))? as u8;
    let (notes, indexes) = picked(s, p)?;
    let (mut run, mut gone) = (Vec::new(), Vec::new());
    for (start, group) in chords(notes, &indexes) {
        // The chord, and again an octave up for each further octave of the range that fits the keyboard.
        let octaves =
            |n: &Note| (0..range).filter_map(|up| Some(Note { key: n.key.checked_add(12 * up).filter(|key| *key <= 127)?, ..n.clone() })).collect::<Vec<_>>();
        let mut tones: Vec<Note> = group.iter().filter_map(|i| notes.get(*i)).flat_map(octaves).collect();
        tones.sort_by_key(|n| n.key);
        tones.dedup_by_key(|n| n.key);
        if tones.len() < 2 {
            continue;
        }
        let tones = run_of(tones, direction);
        let span = group.iter().filter_map(|i| notes.get(*i)).map(|n| n.len).max().unwrap_or(grid).max(1);
        let steps = span.div_ceil(grid);
        if run.len().saturating_add(steps as usize) > MAX_NEW {
            return Err(bad(format!("'grid' {grid} would make more than {MAX_NEW} notes; use a coarser grid")));
        }
        for (step, tone) in (0..steps).zip(tones.iter().cycle()) {
            let at = step * grid;
            run.push(Note { start: start.saturating_add(at).min(loopcraft_project::MAX_TICK), len: grid.min(span.saturating_sub(at)).max(1), ..tone.clone() });
        }
        gone.extend(group);
    }
    gone.sort_unstable();
    remove(notes, &gone);
    let from = notes.len();
    notes.extend(run);
    Ok(json!({"indexes": new_indexes(from, notes), "removed": gone.len()}))
}

/// The sounding notes of `notes` by start, each group in stored order: on a channel with an
/// arpeggio the first of a group plays it over the keys of the group, as playback has it.
fn onsets(notes: &[Note]) -> BTreeMap<Tick, Vec<&Note>> {
    let mut groups: BTreeMap<Tick, Vec<&Note>> = BTreeMap::new();
    for n in notes.iter().filter(|n| !n.muted && !n.slide) {
        groups.entry(n.start).or_default().push(n);
    }
    groups
}

/// The chord an arpeggio started by the first note of `group` runs over, lowest key first.
fn chord_of(group: &[&Note]) -> Vec<Tone> {
    let mut chord: Vec<Tone> = group.iter().take(MAX_CHORD).map(|n| tone(n)).collect();
    Tone::order(&mut chord);
    chord
}

fn tone(n: &Note) -> Tone {
    Tone { key: n.key, cutoff: n.cutoff, resonance: n.resonance, release: n.release, porta: n.porta }
}

/// `n`, written for channel `id`, as playback gives it to its channel.
fn played(n: &Note, id: u32) -> Played {
    Played {
        key: n.key,
        vel: n.vel,
        pan: n.pan,
        fine: n.fine.clamp(-100.0, 100.0) / 100.0,
        cutoff: n.cutoff,
        resonance: n.resonance,
        release: n.release,
        len: f64::from(n.len.max(1)),
        seed: n.start.wrapping_mul(131).wrapping_add(id),
        porta: n.porta,
    }
}

/// Attacks in the same group share voices or choke one another on this instrument.
fn competing_group(c: &Channel, key: u8) -> Option<u8> {
    if c.settings.max_voices() > 0 || c.settings.mono() || c.settings.porta() > 0.0 {
        Some(0) // All voices compete, regardless of key.
    } else if c.plugin.kind == PluginKind::DrumPads {
        drum_pads::pad_of(key).map(|pad| c.plugin.get(pad * drum_pads::STRIDE + drum_pads::CHOKE) as u8).filter(|&g| g != 0)
    } else if c.plugin.kind == PluginKind::DrumMachine {
        let piece = (i32::from(key) - i32::from(ROOT_KEY)).rem_euclid(drum_machine::PIECES.len() as i32);
        matches!(piece, 2 | 3).then_some(1) // Closed and open hats share a choke group.
    } else {
        None
    }
}

#[derive(Default)]
struct Heard {
    attacks: Vec<(f64, Event)>,
    slides: Vec<f64>,
    block_dependent_order: bool,
}

/// The attacks of the placed scores in playback order. Placements arrive in stored clip order,
/// with their song origin and the local ticks from which the clip schedules notes.
fn heard<'a>(
    channels: &[Channel],
    ch: usize,
    placements: impl IntoIterator<Item = (&'a [Note], f64, std::ops::Range<f64>)>,
    swing: f64,
    ms: f64,
    limit: usize,
    cut_resume: Option<bool>,
) -> Result<Heard> {
    let Some(live) = channels.get(ch) else { return Ok(Heard::default()) };
    let too_many = || {
        let check = if cut_resume.is_some() { "cut" } else { "overlapping clip" };
        bad(format!("{check} validation exceeds the limit of {MAX_NEW} notes or attacks"))
    };
    let mut slides = Vec::new();
    let mut resumed_chord = Vec::new();
    let (mut out, mut events) = (Vec::new(), Vec::with_capacity(channel::MAX_EVENTS));
    for (notes, origin, range) in placements {
        if limit != usize::MAX && notes.len() > MAX_NEW {
            return Err(too_many());
        }
        let mut groups = (live.settings.arp() != 0).then(|| onsets(notes));
        for n in notes.iter().filter(|n| !n.muted) {
            let at = channel::start(live, n.start, swing, ms);
            let placement = channel::placement_tick(live, n.start, at);
            let entry = placement < range.start && at < range.end && !n.slide && cut_resume.is_some_and(|resume| resume || at >= range.start);
            if !entry && !range.contains(&placement) {
                continue;
            }
            if n.slide {
                if limit != usize::MAX && slides.len() == MAX_NEW {
                    return Err(too_many());
                }
                slides.push(origin + at);
                continue;
            }
            events.clear();
            if entry {
                let into = (range.start - at).max(0.0);
                channel::written(channels, ch, (notes, n), into, &mut resumed_chord, tone, |index, instrument, chord, remaining| {
                    channel::own(instrument, index, &played(n, live.id), chord, remaining, &mut events);
                });
            } else {
                let chord = if let Some(groups) = &mut groups {
                    let Some(group) = groups.remove(&n.start) else { continue };
                    chord_of(&group)
                } else {
                    Vec::new()
                };
                channel::expand(channels, ch, &played(n, live.id), &chord, &mut events);
            }
            if out.len() + events.len() > limit {
                return Err(too_many());
            }
            let at = if entry { at.max(range.start) } else { at };
            events.sort_unstable_by(|a, b| a.at.total_cmp(&b.at));
            for &e in &events {
                let group = channels.get(e.channel).and_then(|c| competing_group(c, e.key));
                out.push((origin + (at + e.at), e, group, origin + placement));
            }
        }
    }
    // Stable sorting keeps score order within each group of competing attacks.
    out.sort_by(|(at, a, group_a, _), (bt, b, group_b, _)| {
        a.channel
            .cmp(&b.channel)
            .then(at.total_cmp(bt))
            .then(group_a.cmp(group_b))
            .then_with(|| if group_a.is_none() { a.key.cmp(&b.key) } else { std::cmp::Ordering::Equal })
    });
    // Separate blocks queue triggers by placement. A shared block queues them in score order.
    // If those orders disagree, which voice survives depends on the block boundary.
    let block_dependent_order = out.windows(2).any(|pair| {
        matches!(pair,
        [(at, a, Some(group_a), first), (bt, b, Some(group_b), next)]
            if a.channel == b.channel && at == bt && group_a == group_b && first > next)
    });
    slides.sort_by(f64::total_cmp);
    Ok(Heard { attacks: out.into_iter().map(|(at, e, _, _)| (at, e)).collect(), slides, block_dependent_order })
}

fn gate_affects_attacks(c: &Channel) -> bool {
    c.settings.max_voices() > 0 || (c.settings.mono() && c.settings.porta() > 0.0)
}

/// Whether the first event starts strictly after the second in both schedules, or in neither.
/// Each pair contains a trigger tick and its offset (frames for the first event, ticks for the second).
fn same_frame_side(
    ticks_per_frame: f64,
    (trigger, offset): (f64, f64),
    (other, offset_b): (f64, f64),
    (next, delay): (f64, f64),
    (next_b, delay_b): (f64, f64),
) -> bool {
    let frame = |tick: f64| (tick / ticks_per_frame).floor();
    // A trigger's offset is truncated relative to the audio block. With a non-binary
    // tick interval an integral frame can land either side of that boundary.
    // A generated delay, in contrast, is truncated once relative to its trigger.
    let exact_grid = ticks_per_frame.log2().fract() == 0.0;
    let margin = |trigger| if exact_grid || trigger == 0.0 { 0.0 } else { 1.0 };
    let gap = offset - frame(delay);
    let gap_b = offset_b - frame(delay_b);
    if trigger == other && next == next_b && gap == gap_b {
        return true;
    }
    let bounds = |t, n, gap| {
        let distance = frame(t) - frame(n) + gap;
        let error = if t == n { 0.0 } else { margin(t) + margin(n) };
        (distance - error, distance + error)
    };
    let (low, high) = bounds(trigger, next, gap);
    let (low_b, high_b) = bounds(other, next_b, gap_b);
    (low > 0.0 && low_b > 0.0) || (high <= 0.0 && high_b <= 0.0)
}

/// Whether two lists of [`heard`] notes sound alike: the same notes on the same ticks, each as long
/// to within what a written length (whole ticks, scaled by its channel's Length) can be.
fn alike(channels: &[Channel], ch: usize, a: &Heard, b: &Heard, ticks_per_frame: f64) -> bool {
    let bare = |e: &Event| Event { at: 0.0, len: 0.0, ..*e };
    let frame = |tick: f64| (tick / ticks_per_frame).floor();
    !a.block_dependent_order
        && !b.block_dependent_order
        && a.attacks.len() == b.attacks.len()
        && a.attacks.iter().zip(&b.attacks).enumerate().all(|(i, ((at, x), (bt, y)))| {
            let step = channels.get(x.channel).map_or(1.0, |c| f64::from(c.settings.gate()));
            if at.round() != bt.round() || (x.len - y.len).abs() > step / 2.0 + 1e-6 || bare(x) != bare(y) {
                return false;
            }
            let (trigger, written_trigger) = (at - x.at, bt - y.at);
            let (on, written_on) = (frame(x.at), frame(y.at));
            if let Some(channel) = channels.get(x.channel)
                && let Some(group) = competing_group(channel, x.key)
            {
                // For coincident attacks heard() gives queue order. The first attack wins
                // only if its trigger plus step delay puts it on a strictly later frame.
                for ((t, e), (u, f)) in
                    a.attacks[i + 1..].iter().zip(&b.attacks[i + 1..]).take_while(|((t, e), (u, _))| e.channel == x.channel && (t == at || u == bt))
                {
                    if competing_group(channel, e.key) == Some(group)
                        && (t != at
                            || u != bt
                            || !same_frame_side(ticks_per_frame, (trigger, on), (written_trigger, written_on), (t - e.at, e.at), (u - f.at, f.at)))
                    {
                        return false;
                    }
                }
            }
            let (end, written_end) = (on + x.len / ticks_per_frame, written_on + y.len / ticks_per_frame);
            // Only events near the boundary can switch sides. Allow for the truncation
            // of both trigger and delay, and the half-tick rounding of a written onset.
            let window = |t: f64, u: f64| {
                let pad = 4.0 * ticks_per_frame + 1.0;
                (t.min(u) - pad)..=(t.max(u) + pad)
            };
            if x.channel == ch && !a.slides.is_empty() {
                for (len, written_len, offset, written_offset) in [(0.0, 0.0, on, written_on), (x.len, y.len, end, written_end)] {
                    let range = window(at + len, bt + written_len);
                    let first = a.slides.partition_point(|t| t < range.start());
                    if a.slides
                        .iter()
                        .skip(first)
                        .take_while(|t| *t <= range.end())
                        .any(|&t| !same_frame_side(ticks_per_frame, (trigger, offset), (written_trigger, written_offset), (t, 0.0), (t, 0.0)))
                    {
                        return false;
                    }
                }
            }
            if channels.get(x.channel).is_some_and(gate_affects_attacks) {
                let range = window(at + x.len, bt + y.len);
                let later = &a.attacks[i + 1..];
                let first = later.partition_point(|(t, e)| e.channel == x.channel && t < range.start());
                for (j, (t, e)) in later.iter().enumerate().skip(first).take_while(|(_, (t, e))| e.channel == x.channel && t <= range.end()) {
                    let (u, f) = &b.attacks[i + 1 + j];
                    if !same_frame_side(ticks_per_frame, (trigger, end), (written_trigger, written_end), (t - e.at, e.at), (u - f.at, f.at)) {
                        return false;
                    }
                }
            }
            true
        })
}

/// Whether a note of `c` sounds different from another seed, as it is set or as automation or a
/// controller can set it: the Granular's grains, or a Sampler's random start, detune or note-own random LFO.
fn draws_at_random(project: &Project, c: &Channel) -> bool {
    let p = &c.plugin;
    let links = project.mixer.iter().flat_map(|insert| &insert.effects).filter_map(|slot| slot.link.as_ref());
    let moved: Vec<usize> = links
        .chain(project.automation.iter().map(|curve| &curve.target))
        .filter_map(|t| match *t {
            Driven::ChannelParam { channel, param } if channel == c.id => Some(param),
            _ => None,
        })
        .collect();
    let set = |i: usize, on: bool| on || moved.contains(&i);
    match p.kind {
        PluginKind::Granular => true,
        PluginKind::Sampler => {
            set(sampler::RANDOM_START, p.get(sampler::RANDOM_START) != 0.0)
                || set(sampler::DETUNE, p.get(sampler::DETUNE) != 0.0)
                || (set(sampler::LFO_SHAPE, p.get(sampler::LFO_SHAPE) >= 4.0) && set(sampler::LFO_RUN, p.get(sampler::LFO_RUN) < 0.5))
        }
        _ => false,
    }
}

/// Compare each trigger independently: its chord emits at most MAX_EVENTS with the arp on.
fn unchanged_without_arp(on: &[Channel], off: &[Channel], ch: usize, id: u32, notes: &[Note]) -> bool {
    let mut before = Vec::with_capacity(channel::MAX_EVENTS);
    let mut after = Vec::with_capacity(channel::MAX_EVENTS);
    let mut one = Vec::with_capacity(channel::MAX_EVENTS);
    onsets(notes).values().all(|group| {
        let Some(first) = group.first() else { return true };
        before.clear();
        after.clear();
        channel::expand(on, ch, &played(first, id), &chord_of(group), &mut before);
        for n in group {
            one.clear();
            channel::expand(off, ch, &played(n, id), &[], &mut one);
            if after.len() + one.len() > before.len() {
                return false;
            }
            after.append(&mut one);
        }
        let order = |a: &Event, b: &Event| a.channel.cmp(&b.channel).then(a.at.total_cmp(&b.at)).then(a.key.cmp(&b.key));
        before.sort_by(order);
        after.sort_by(order);
        before == after
    })
}

/// The channel's arpeggiator played out into its score in the pattern, and switched off so the
/// written notes play once. The channel's other settings (transpose, length, echoes, layers…) are
/// left to play the written notes; when they would not play them as they played the arpeggio
/// (a key range, a layer, the cap on echoes, swing), nothing changes and the error says so.
fn write_arpeggio(s: &mut Session, p: &Value) -> Result<Value> {
    let (ch, pattern) = (index(p, "channel", s.channel)?, index(p, "pattern", s.pattern)?);
    // Playback has already scheduled the steps of a chord it started, which the written notes would play again.
    if s.with_renderer(|r| r.playing) {
        return Err(bad("stop playback to write the arpeggio: the steps it is playing would sound twice".into()));
    }
    let project = &s.project;
    let live = project.channels.get(ch).ok_or_else(|| missing("channel", ch))?;
    let score = project.patterns.get(pattern).ok_or_else(|| missing("pattern", pattern))?.notes.get(&live.id).map_or(&[][..], Vec::as_slice);
    let set = &live.settings;
    if set.arp() == 0 {
        return Err(bad(format!("channel {ch} has no arpeggio to write: its arpeggiator is off")));
    }
    // Arp goes off for every note the channel is given: a parent channel's would play differently, and
    // automated settings play the arpeggio differently in the song than the stored ones write it.
    if project.channels.iter().any(|c| c.settings.layer.contains(&live.id)) {
        return Err(bad(format!("channel {ch} is layered under another channel, whose notes its arpeggiator also plays")));
    }
    // A mixer controller moves the tempo or the channel's settings in pattern mode too, as no curve shows.
    let links = || project.mixer.iter().flat_map(|insert| &insert.effects).filter_map(|slot| slot.link.as_ref());
    let driven = |t: &Driven| matches!(*t, Driven::Tempo) || matches!(*t, Driven::ChannelSetting { channel, .. } if channel == live.id);
    if links().any(driven) {
        return Err(bad(format!("a mixer controller drives the tempo or channel {ch}'s settings, which would play its arpeggio differently")));
    }
    let swing = f64::from(project.swing.clamp(0.0, 1.0)) * f64::from(STEP) / 3.0;
    let ms = f64::from(project.tempo) * f64::from(PPQ) / 60_000.0;
    // The arpeggiator alone, over the length the channel gives a note; the length is taken back off
    // what it writes, as the channel scales the written notes when they play.
    let arp = ChannelSettings {
        arp: set.arp,
        arp_range: set.arp_range,
        arp_rate: set.arp_rate,
        arp_gate: set.arp_gate,
        arp_repeat: set.arp_repeat,
        gate: set.gate,
        ..ChannelSettings::default()
    };
    let (gate, late, shift) = (f64::from(set.gate()), swing * f64::from(set.swing()), f64::from(set.offset()) * ms);
    let alone = [Channel { settings: arp, ..Channel::default() }];
    let mut written: Vec<Note> = score.iter().filter(|n| n.muted || n.slide).cloned().collect();
    let kept = written.len();
    // (each chord's start, and the written notes of its arpeggio)
    let mut chords: Vec<(Tick, std::ops::Range<usize>)> = Vec::new();
    let mut events = Vec::with_capacity(channel::MAX_EVENTS);
    for group in onsets(score).values() {
        let Some(n) = group.first() else { continue };
        let from = written.len();
        events.clear();
        channel::expand(&alone, 0, &played(n, live.id), &chord_of(group), &mut events);
        let trigger = channel::start(live, n.start, swing, ms);
        for e in &events {
            // The arpeggio swings with its first note, a written note on its own: one that lands on an
            // off-beat sixteenth is written that much earlier.
            let target = trigger + e.at;
            let miss = |w: Tick| (channel::start(live, w, swing, ms) - target).abs();
            let start = [target - shift, target - shift - late].map(|t| to_tick(t.round() as i64)).into_iter().min_by(|a, b| miss(*a).total_cmp(&miss(*b)));
            written.push(Note {
                start: start.unwrap_or(n.start),
                len: to_len((e.len / gate).round() as i64),
                key: e.key,
                cutoff: e.cutoff,
                resonance: e.resonance,
                release: e.release,
                porta: e.porta,
                ..(*n).clone()
            });
        }
        chords.push((n.start, from..written.len()));
        if written.len() - kept > MAX_NEW {
            return Err(bad(format!("the arpeggio would make more than {MAX_NEW} notes")));
        }
    }
    let pattern_attacks = |channels: &[Channel], notes: &[Note], ms| heard(channels, ch, [(notes, 0.0, 0.0..f64::INFINITY)], swing, ms, usize::MAX, None);
    let before = pattern_attacks(&project.channels, score, ms)?;
    if before.attacks.is_empty() {
        return Err(bad(format!("channel {ch} plays nothing in pattern {pattern} for its arpeggiator to write")));
    }
    // An arpeggio's steps draw their randomness from their chord's note, written notes from their own.
    if before.attacks.iter().any(|(_, e)| project.channels.get(e.channel).is_some_and(|c| draws_at_random(project, c))) {
        return Err(bad(format!("channel {ch}'s instrument draws each note's sound at random, which written notes would draw differently")));
    }
    let mut off = project.channels.clone();
    if let Some(c) = off.get_mut(ch) {
        c.settings.arp = 0.0;
    }
    // Clip ends stop scheduling notes, but a gate already sounding can reach the next clip,
    // even across a gap. Keep the latest release whose rounding could affect voice stealing, a glide or a slide.
    let mut gate_end = 0.0_f64;
    let rate = f64::from(s.with_renderer(|r| r.sample_rate()));
    let ticks_per_frame = |ms: f64| ms * 1000.0 / rate;
    let slides = project.patterns.iter().filter_map(|p| p.notes.get(&live.id)).flatten().any(|n| n.slide && !n.muted);
    let mut same_pattern = |before: &Heard, after: &Heard, ms| {
        if !alike(&off, ch, before, after, ticks_per_frame(ms)) {
            return false;
        }
        for ((at, a), (bt, b)) in before.attacks.iter().zip(&after.attacks) {
            let gate_matters = (slides && a.channel == ch) || off.get(a.channel).is_some_and(gate_affects_attacks);
            if gate_matters && (at != bt || a.at != b.at || a.len != b.len) {
                // An attack can be scheduled up to two frames early (trigger plus step delay).
                gate_end = gate_end.max((at + a.len).max(bt + b.len) + 2.0 * ticks_per_frame(ms));
            }
        }
        true
    };
    if !same_pattern(&before, &pattern_attacks(&off, &written, ms)?, ms) {
        return Err(bad(format!(
            "channel {ch}'s arpeggio cannot be written as notes that play the same: its key range, layers, echoes, swing or attack order would play them differently"
        )));
    }
    // Shift is in milliseconds. A score that compensates for a start clamped at tick zero
    // at full speed may play late when the same shift covers half as many ticks.
    let competing_voices = before.attacks.iter().any(|(_, e)| off.get(e.channel).is_some_and(gate_affects_attacks));
    let sounding: BTreeSet<_> = before.attacks.iter().map(|(_, e)| e.channel).collect();
    let mut cut_channels = BTreeSet::new();
    for &source in &sounding {
        // Direct rows use channel_audible below; expansion applies the separate mute rule to layered children.
        for (peer, _) in off.iter().enumerate().filter(|(_, c)| !c.muted || c.solo) {
            if channel::cuts(&off, source, peer) || channel::cuts(&off, peer, source) {
                cut_channels.extend([source, peer]);
            }
        }
    }
    let half_ms = (set.offset() != 0.0 || slides || competing_voices || !cut_channels.is_empty()).then_some(ms * 0.5);
    if let Some(ms) = half_ms
        && !same_pattern(&pattern_attacks(&project.channels, score, ms)?, &pattern_attacks(&off, &written, ms)?, ms)
    {
        return Err(bad(format!("channel {ch}'s written arpeggio would play differently at half speed")));
    }
    // Arp is the channel's own: its notes in the other patterns, left as they are, must play exactly as
    // they do without it.
    let elsewhere = project.patterns.iter().enumerate().filter(|(i, _)| *i != pattern).filter_map(|(_, pat)| pat.notes.get(&live.id));
    if elsewhere.into_iter().any(|other| !unchanged_without_arp(&project.channels, &off, ch, live.id, other)) {
        return Err(bad(format!("channel {ch}'s arpeggiator also plays its notes in other patterns, which switching it off would change")));
    }
    // A chord plays its whole arpeggio when it plays (swing and time shift applied) inside the pattern's
    // loop or the part of a playlist clip of it the song plays; a written note only when it does. Every
    // step must be on the same side as its chord.
    let (old_len, bar) = (project.pattern_len(pattern), project.bar_ticks().max(1));
    let split = |(a, b): (Tick, Tick), cutoff: Option<Tick>, ms| {
        let range = f64::from(a)..f64::from(b);
        let inside = |t: Tick| {
            let onset = channel::start(live, t, swing, ms);
            // A positively delayed chord can schedule its entire run before the clip ends.
            let placed = range.contains(&channel::placement_tick(live, t, onset));
            (placed, range.contains(&onset) || (placed && cutoff.is_none_or(|end| onset < f64::from(end))))
        };
        chords.iter().any(|(at, steps)| written.get(steps.clone()).unwrap_or_default().iter().any(|n| inside(n.start) != inside(*at)))
    };
    let split_error = || bad(format!("channel {ch}'s arpeggio runs past the end of pattern {pattern}'s loop or into or out of a playlist clip of it"));
    let speeds = || std::iter::once(ms).chain(half_ms);
    // A cut applies only when its target started strictly earlier. Include notes from
    // other rack rows and pattern clips, whose triggers do not move with the written steps.
    let peer_timing = |target: &Driven| match *target {
        Driven::ChannelSetting { channel, setting }
            if channel != live.id && ChannelSettings::FIELDS.get(setting).is_some_and(|f| f.desc.id == "offset" || (f.desc.id == "swing" && swing > 0.0)) =>
        {
            Some(channel)
        }
        _ => None,
    };
    let linked: Vec<_> = links().filter_map(peer_timing).map(|id| (id, 0, Tick::MAX)).collect();
    struct AudioVoice {
        row: usize,
        start: f64,
        onset: f64,
        end: f64,
    }
    let check_cuts = |placements: &[(usize, f64, std::ops::Range<f64>)], audio: &[AudioVoice], timing: &[(u32, Tick, Tick)], ms| -> Result<()> {
        let mut attacks = Vec::new();
        let mut automated = Vec::new();
        let tpf = ticks_per_frame(ms);
        let block = f64::from(crate::prefs::MAX_BUFFER) * tpf;
        for (index, origin, range) in placements {
            let Some(pat) = project.patterns.get(*index) else { continue };
            for (&id, notes) in &pat.notes {
                let Some(row) = off.iter().position(|c| c.id == id) else { continue };
                // Playback skips a muted or unsoloed row before triggering its notes.
                if !project.channel_audible(row) || (!cut_channels.contains(&row) && off[row].settings.layer.is_empty()) {
                    continue;
                }
                // A peer's automated Shift or Swing can move an otherwise trimmed attack into the clip.
                // Bound the scheduling tick and the resulting onset separately for delayed arp and echo steps.
                if timing.iter().any(|&(channel, ..)| channel == id) {
                    let offset = ChannelSettings::FIELDS.iter().find(|f| f.desc.id == "offset").map_or(0.0, |f| f64::from(f.desc.max - f.desc.min));
                    let reach = offset * ms + swing;
                    let remaining = MAX_NEW - attacks.len() - automated.len();
                    let all = heard(&off, row, [(notes.as_slice(), *origin, 0.0..f64::INFINITY)], swing, ms, remaining, Some(false))?;
                    for (at, e) in all.attacks {
                        let trigger = at - e.at;
                        let lo = (trigger - reach).max(origin + range.start);
                        let hi = (trigger + reach).min(origin + range.end);
                        if lo <= hi && timing.iter().any(|&(channel, start, end)| channel == id && lo < f64::from(end) + block && hi >= f64::from(start)) {
                            automated.push((e.channel, at - reach, at + reach));
                        }
                    }
                }
                let remaining = MAX_NEW - attacks.len() - automated.len();
                let placed = |channels: &[Channel], notes: &[Note]| {
                    heard(channels, row, [(notes, *origin, range.clone())], swing, ms, remaining, Some(project.play_cut_notes))
                };
                let original = placed(&project.channels, notes)?;
                let changed = if *index == pattern && row == ch { Some(placed(&off, &written)?) } else { None };
                let after = changed.as_ref().unwrap_or(&original);
                if original.attacks.len() != after.attacks.len() {
                    return Err(split_error());
                }
                for ((at, e), (bt, f)) in original.attacks.iter().zip(&after.attacks) {
                    if e.channel != f.channel {
                        return Err(split_error());
                    }
                    if cut_channels.contains(&e.channel) {
                        attacks.push((*at, e.channel, (at - e.at, e.at), (bt - f.at, f.at)));
                    }
                }
            }
        }
        attacks.sort_by(|a, b| a.0.total_cmp(&b.0));
        let frames = |(trigger, delay): (f64, f64)| (trigger, (delay / tpf).floor());
        // Each onset can round by one tick and truncate its trigger and step delay.
        let pad = 2.0 + 4.0 * tpf;
        for (i, &(at, source, original, written)) in attacks.iter().enumerate() {
            if original == written {
                continue;
            }
            if automated
                .iter()
                .any(|&(peer, lo, hi)| at + pad >= lo && at - pad <= hi && (channel::cuts(&off, source, peer) || channel::cuts(&off, peer, source)))
            {
                return Err(bad(format!("writing channel {ch}'s arpeggio could change a cut while another channel's timing is automated")));
            }
            // Audio voices are queued by the clip, independently of pattern notes. A moved attack
            // can see a clip that was not queued at the chord, including one queued in its block.
            let first = at.min(written.0 + written.1) - pad;
            let last = at.max(written.0 + written.1);
            if audio.iter().any(|v| {
                (v.end >= first && v.start <= last + pad && channel::cuts(&off, source, v.row))
                    || (v.onset >= first && v.start <= last + block && channel::cuts(&off, v.row, source))
            }) {
                return Err(bad(format!("writing channel {ch}'s arpeggio could change a cut involving an audio clip")));
            }
            let first = attacks.partition_point(|e| e.0 < at - pad);
            for (j, &(_, peer, peer_original, peer_written)) in attacks.iter().enumerate().skip(first).take_while(|(_, e)| e.0 <= at + pad) {
                if i != j
                    && ((channel::cuts(&off, source, peer) && !same_frame_side(tpf, frames(original), frames(written), peer_original, peer_written))
                        || (channel::cuts(&off, peer, source) && !same_frame_side(tpf, frames(peer_original), frames(peer_written), original, written)))
                {
                    return Err(bad(format!("writing channel {ch}'s arpeggio could change which notes its cut group stops")));
                }
            }
        }
        Ok(())
    };
    if !cut_channels.is_empty() {
        for ms in speeds() {
            check_cuts(&[(pattern, 0.0, 0.0..f64::INFINITY)], &[], &linked, ms)?;
        }
    }
    if speeds().any(|ms| split((0, old_len), Some(old_len), ms)) {
        return Err(split_error());
    }
    let competing = slides || before.attacks.iter().any(|(_, e)| off.get(e.channel).and_then(|c| competing_group(c, e.key)).is_some());
    let active = (&project.clips, &project.markers, &project.tracks, &project.track_groups);
    let others =
        project.arrangements.iter().enumerate().filter(|(i, _)| *i != project.arrangement).map(|(_, a)| (&a.clips, &a.markers, &a.tracks, &a.track_groups));
    for (clips, markers, tracks, groups) in std::iter::once(active).chain(others) {
        let end = markers
            .iter()
            .filter(|m| m.kind == MarkerKind::End && m.tick > 0)
            .map(|m| m.tick)
            .min()
            .unwrap_or_else(|| clips.iter().map(|c| c.end()).max().unwrap_or(0));
        let loops =
            markers.iter().filter(|m| m.kind == MarkerKind::Loop).map(|m| (markers.iter().map(|o| o.tick).filter(|t| *t < m.tick).max().unwrap_or(0), m.tick));
        // Playback can enter a loop from the song start before repeating from the loop start.
        // At song end scheduled attacks play out in the tail. A transport cut also checks their onsets.
        let mut windows: Vec<_> =
            std::iter::once((0, end, false)).chain(s.loop_range.into_iter().chain(loops).flat_map(|(a, b)| [(0, b, true), (a, b, true)])).collect();
        let playback_end = windows.iter().map(|&(_, b, _)| b).max().unwrap_or(end);
        // Jump, Skip, Pause and Stop markers leave the song where they act and land it elsewhere:
        // no arpeggio may cross either point, including inside a loop that plays past End.
        let bars = project.bars_for(markers);
        let next = |t: Tick| markers.iter().map(|o| o.tick).filter(|o| *o > t).min().unwrap_or(end);
        let cuts = markers.iter().flat_map(|m| match m.kind {
            MarkerKind::Jump => [project.jumps.next(&bars, f64::from(m.tick)) as Tick, m.to],
            MarkerKind::Skip => [m.tick, next(m.tick)],
            MarkerKind::Pause | MarkerKind::Stop => [m.tick; 2],
            _ => [0; 2],
        });
        windows.extend(cuts.filter(|c| (1..=playback_end).contains(c)).flat_map(|c| [(0, c, true), (c, playback_end, playback_end != end)]));
        let audible = |c: &&loopcraft_project::Clip| !c.muted && loopcraft_project::track_audible(tracks, groups, c.track);
        if !cut_channels.is_empty() {
            let placed: Vec<_> = clips
                .iter()
                .filter(audible)
                .filter(|c| c.len > 0 && c.start < playback_end)
                .filter_map(|clip| {
                    let ClipSource::Pattern { index } = clip.source else { return None };
                    let origin = f64::from(clip.start) - f64::from(clip.offset);
                    Some((index, origin, f64::from(clip.offset)..f64::from(clip.end().min(playback_end)) - origin))
                })
                .collect();
            if placed.iter().any(|(index, ..)| *index == pattern) {
                let mut audio = Vec::new();
                let mut timing = linked.clone();
                for c in clips.iter().filter(audible).filter(|c| c.len > 0 && c.start < playback_end) {
                    match c.source {
                        ClipSource::Audio { channel } => {
                            if let Some(row) = off.iter().position(|o| o.id == channel)
                                && cut_channels.contains(&row)
                                && project.channel_audible(row)
                            {
                                let plugin = &off[row].plugin;
                                let seconds = |param| {
                                    let driven = |t: &Driven| matches!(*t, Driven::ChannelParam { channel: id, param: i } if id == channel && i == param);
                                    if plugin.kind == PluginKind::Sampler && !links().chain(project.automation.iter().map(|a| &a.target)).any(driven) {
                                        f64::from(plugin.get(param))
                                    } else {
                                        f64::INFINITY
                                    }
                                };
                                let delay = seconds(sampler::ENV_DELAY) * 1000.0 * ms;
                                // Both sampler amplitude envelopes end within twice the release time
                                // (the exponential falls below 1e-4). Include its delayed attack too.
                                let release = 2.0 * seconds(sampler::RELEASE).max(0.001) * 1000.0 * ms;
                                let start = f64::from(c.start);
                                audio.push(AudioVoice { row, start, onset: start + delay, end: f64::from(c.end()) + delay + release });
                            }
                        }
                        ClipSource::Automation { index } => {
                            if let Some(channel) = project.automation.get(index).and_then(|a| peer_timing(&a.target)) {
                                timing.push((channel, c.start, c.end().min(playback_end)));
                            }
                        }
                        _ => {}
                    }
                }
                for ms in speeds() {
                    check_cuts(&placed, &audio, &timing, ms)?;
                }
            }
        }
        // Check clips together while their attacks can compete or a rounded gate can
        // still hold a voice at the next clip's first attack.
        let mut placements = Vec::new();
        for (i, clip) in clips.iter().enumerate().filter(|(_, c)| competing && audible(c) && c.len > 0 && c.start < playback_end) {
            if let ClipSource::Pattern { index } = clip.source
                && let Some(notes) = project.patterns.get(index).and_then(|pat| pat.notes.get(&live.id))
                && !notes.is_empty()
            {
                placements.push((i, clip, index, notes.as_slice()));
            }
        }
        placements.sort_by_key(|(_, clip, ..)| clip.start);
        let mut remaining = placements.as_mut_slice();
        let sounding_end = |clip: &loopcraft_project::Clip, index| {
            let end = f64::from(clip.end());
            if index == pattern { end.max(f64::from(clip.start) - f64::from(clip.offset) + gate_end) } else { end }
        };
        while let Some(&(_, first, index, _)) = remaining.first() {
            let mut end = sounding_end(first, index);
            let mut count = 1;
            for &(_, clip, index, _) in remaining.iter().skip(1) {
                if f64::from(clip.start) >= end {
                    break;
                }
                end = end.max(sounding_end(clip, index));
                count += 1;
            }
            let (overlap, rest) = remaining.split_at_mut(count);
            remaining = rest;
            if overlap.len() < 2 || !overlap.iter().any(|&(_, _, index, _)| index == pattern) {
                continue;
            }
            overlap.sort_by_key(|&(i, ..)| i);
            let attacks = |channels: &[Channel], write: bool, ms| {
                let placed = overlap.iter().map(|&(_, clip, index, notes)| {
                    let origin = f64::from(clip.start) - f64::from(clip.offset);
                    let range = f64::from(clip.offset)..f64::from(clip.end().min(playback_end)) - origin;
                    (if write && index == pattern { &written[..] } else { notes }, origin, range)
                });
                heard(channels, ch, placed, swing, ms, MAX_NEW, None)
            };
            for ms in speeds() {
                if !alike(&off, ch, &attacks(&project.channels, false, ms)?, &attacks(&off, true, ms)?, ticks_per_frame(ms)) {
                    return Err(bad(format!("channel {ch}'s arpeggio would play differently across pattern clips")));
                }
            }
        }
        // Between consecutive clip edges the same settings are automated. Overlapping curves for
        // one setting extend its active interval, but contribute the same conservative range.
        let mut edges: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for c in clips.iter().filter(audible) {
            let ClipSource::Automation { index } = c.source else { continue };
            let Some(curve) = project.automation.get(index) else { continue };
            let target = &curve.target;
            let field = match *target {
                Driven::ChannelSetting { channel, setting } if channel == live.id => {
                    let Some(field) = ChannelSettings::FIELDS.get(setting) else { continue };
                    // Swing Mix scales the project's swing: with none it moves nothing.
                    if field.desc.id == "swing" && swing == 0.0 {
                        continue;
                    }
                    Some(&field.desc)
                }
                Driven::Tempo => None,
                _ => continue,
            };
            edges.entry(c.start).or_default().push((c.end(), target, field));
            edges.entry(c.end()).or_default();
        }
        let mut sounding = BTreeMap::new();
        let mut spans = Vec::new();
        let mut edges = edges.into_iter().peekable();
        while let Some((lo, starts)) = edges.next() {
            let Some(&(hi, _)) = edges.peek() else { break };
            if lo >= playback_end {
                break;
            }
            for (end, target, field) in starts {
                let active = sounding.entry(field.map(|d| d.id)).or_insert((end, target, field));
                active.0 = active.0.max(end);
            }
            sounding.retain(|_, (end, _, _)| *end > lo);
            if sounding.is_empty() {
                continue;
            }
            let (mut offsets, mut tempos) = ((f64::from(set.offset()), f64::from(set.offset())), (f64::from(project.tempo), f64::from(project.tempo)));
            let (mut swing_range, mut longest) = ((late, late), gate);
            for &(_, target, field) in sounding.values() {
                match field {
                    Some(desc) if desc.id == "offset" => offsets = (offsets.0.min(f64::from(desc.min)), offsets.1.max(f64::from(desc.max))),
                    Some(desc) if desc.id == "swing" => swing_range = (0.0, swing),
                    Some(desc) if desc.id == "gate" => longest = longest.max(f64::from(desc.max)),
                    None => {
                        if let Some(scale) = project.automation_scale(target) {
                            tempos = (tempos.0.min(f64::from(scale.min.min(scale.max))), tempos.1.max(f64::from(scale.min.max(scale.max))));
                        }
                    }
                    _ => {}
                }
            }
            let shifts = [offsets.0 * tempos.0, offsets.0 * tempos.1, offsets.1 * tempos.0, offsets.1 * tempos.1].map(|t| t * f64::from(PPQ) / 60_000.0);
            let shifted = (shifts.into_iter().fold(f64::INFINITY, f64::min), shifts.into_iter().fold(f64::NEG_INFINITY, f64::max));
            // Automation is read where each audio block starts, so its values last up to a block past its end.
            // shortcut: a device default buffer longer than the largest settable one is not covered, pass the opened block size if that matters.
            let block = f64::from(crate::prefs::MAX_BUFFER) / f64::from(crate::prefs::MIN_RATE) * tempos.1 * f64::from(PPQ) / 60.0;
            spans.push((lo, hi.min(playback_end).saturating_add(block.ceil() as Tick), swing_range, shifted, longest));
        }
        for clip in clips.iter().filter(audible) {
            let ClipSource::Pattern { index } = clip.source else { continue };
            if index == pattern
                && windows.iter().any(|&(a, b, cuts_tail)| {
                    let (lo, hi) = (a.max(clip.start), b.min(clip.end()));
                    if lo >= hi {
                        return false;
                    }
                    if project.play_cut_notes && lo == clip.start && clip.offset > 0 {
                        let mut chord = Vec::with_capacity(MAX_CHORD);
                        let cut = speeds().any(|ms| {
                            score.iter().chain(&written).filter(|n| !n.slide && !n.muted).any(|n| {
                                let into = f64::from(clip.offset) - channel::start(live, n.start, swing, ms);
                                let mut held = false;
                                if into > 0.0 {
                                    channel::written(&project.channels, ch, (std::slice::from_ref(n), n), into, &mut chord, tone, |_, _, _, _| held = true);
                                }
                                held
                            })
                        });
                        if cut {
                            return true;
                        }
                    }
                    let local = |tick: Tick| (tick - clip.start).saturating_add(clip.offset);
                    speeds().any(|ms| split((local(lo), local(hi)), cuts_tail.then(|| local(b)), ms))
                })
            {
                return Err(split_error());
            }
            let origin = f64::from(clip.start) - f64::from(clip.offset);
            let notes = project.patterns.get(index).and_then(|p| p.notes.get(&live.id)).map_or(&[][..], Vec::as_slice);
            // In this pattern's clips the written steps replace the chords, and automation can move them too.
            let steps: &[Note] = if index == pattern { &written } else { &[] };
            for &(lo, hi, swing_range, shifted, longest) in spans.iter().take_while(|&&(start, ..)| start < clip.end()) {
                let (lo, hi) = (lo.max(clip.start), hi.min(clip.end()));
                if lo >= hi {
                    continue;
                }
                if notes.iter().chain(steps).filter(|n| !n.muted && !n.slide).any(|n| {
                    // With a positive Shift ms the renderer reads settings at the written tick.
                    if shifted.1 > 0.0 && (f64::from(lo)..f64::from(hi)).contains(&(origin + f64::from(n.start))) {
                        return true;
                    }
                    // The isolated arp has neutral channel timing, so apply each possible shift before clamping.
                    let onset = |swing, shift: f64| origin + (channel::start(&alone[0], n.start, swing, 0.0) + shift).max(0.0);
                    let (a, b) = (onset(swing_range.0, shifted.0), onset(swing_range.1, shifted.1));
                    // A note cut off by the clip's start plays its rest when cut-off notes play.
                    (b >= f64::from(clip.start) || project.play_cut_notes) && a < f64::from(hi) && b + f64::from(n.len.max(1)) * longest > f64::from(lo)
                }) {
                    return Err(bad(format!("tempo or channel settings are automated while channel {ch}'s arpeggio plays in the song")));
                }
            }
        }
    }
    let (removed, made) = (score.len() - kept, (kept..written.len()).collect::<Vec<_>>());
    *notes_mut(s, p)? = written;
    // A pattern that follows its notes keeps the loop its arpeggio had.
    if s.project.pattern_len(pattern) != old_len {
        let bars = old_len / bar;
        if bars > MAX_PATTERN_BARS {
            return Err(bad(format!("pattern {pattern} would change length: it is longer than {MAX_PATTERN_BARS} bars")));
        }
        if let Some(pat) = s.edit().patterns.get_mut(pattern) {
            pat.bars = bars;
        }
    }
    if let Some(live) = s.edit().channels.get_mut(ch) {
        live.settings.arp = 0.0;
    }
    Ok(json!({"indexes": made, "removed": removed}))
}

fn strum(s: &mut Session, p: &Value) -> Result<Value> {
    let amount = ranged(p, "amount", -MAX_GRID, MAX_GRID, None)? as i64;
    let alternate = on_or_off(p, "alternate")?.unwrap_or(false);
    let (notes, indexes) = picked(s, p)?;
    let mut changed = 0;
    // Lone notes are no chords: they neither move nor count towards the alternation.
    for (nth, mut group) in chords(notes, &indexes).into_values().filter(|g| g.len() > 1).enumerate() {
        group.sort_by_key(|i| notes.get(*i).map(|n| n.key));
        if (amount < 0) != (alternate && !nth.is_multiple_of(2)) {
            group.reverse();
        }
        for (step, i) in (0i64..).zip(group) {
            let Some(n) = notes.get_mut(i) else { continue };
            // Later tones start later but end where they did, so none can pass its own end.
            let shift = (step * amount.abs()).clamp(0, (i64::from(n.len) - 1).max(0)) as u32;
            n.start = n.start.saturating_add(shift).min(loopcraft_project::MAX_TICK);
            n.len = n.len.saturating_sub(shift).max(1);
            changed += usize::from(shift > 0);
        }
    }
    Ok(json!({"changed": changed}))
}

/// The random source a command asked for by `seed`. Without one each call differs, yet a replayed
/// session still gives the same notes.
fn seeded(s: &Session, p: &Value) -> Result<Rng> {
    Ok(Rng(match p.get("seed").filter(|v| !v.is_null()) {
        None => s.revision,
        Some(v) => v.as_u64().or_else(|| v.as_i64().map(|v| v as u64)).ok_or_else(|| bad("'seed' must be an integer".into()))?,
    }))
}

/// Randomize and humanize: velocities and starts stray by up to `velocity` and `timing`, which
/// default to what the command is for.
fn scatter(s: &mut Session, p: &Value, velocity: f64, timing: f64) -> Result<Value> {
    let velocity = ranged(p, "velocity", 0.0, 1.0, Some(velocity))? as f32;
    let timing = ranged(p, "timing", 0.0, MAX_GRID, Some(timing))?;
    let mut random = seeded(s, p)?;
    let (notes, indexes) = picked(s, p)?;
    Ok(change(notes, &indexes, |n| {
        n.vel = (n.vel + random.signed() as f32 * velocity).clamp(0.0, 1.0);
        n.start = to_tick(i64::from(n.start) + (random.signed() * timing).round() as i64);
    }))
}

fn flip(s: &mut Session, p: &Value) -> Result<Value> {
    let in_time = choice(p, "axis", &[("time", true), ("pitch", false)], None)?;
    let (notes, indexes) = picked(s, p)?;
    let of = |f: fn(&Note) -> i64, max: bool| {
        let values = indexes.iter().filter_map(|i| notes.get(*i)).map(f);
        if max { values.max() } else { values.min() }.unwrap_or(0)
    };
    let sum = if in_time { of(|n| i64::from(n.start), false) + of(end, true) } else { of(|n| i64::from(n.key), false) + of(|n| i64::from(n.key), true) };
    Ok(change(notes, &indexes, |n| {
        if in_time {
            n.start = to_tick(sum - end(n));
        } else {
            n.key = (sum - i64::from(n.key)).clamp(0, 127) as u8;
        }
    }))
}

/// Moves the picked notes `by` ticks round the first `span` ticks of the pattern, by default its
/// length as it plays. A note that starts past the span is not in the loop and stays where it is.
/// The span is answered: a rotation may change an automatic length (a note brought round from the
/// last bar), so a run of rotations passes the first one's span on to stay reversible.
fn rotate(s: &mut Session, p: &Value) -> Result<Value> {
    let by = ranged(p, "by", -(MAX_TICK as f64), MAX_TICK as f64, None)? as i64;
    let length = f64::from(s.project.pattern_len(index(p, "pattern", s.pattern)?));
    let span = ranged(p, "span", 1.0, MAX_TICK as f64, Some(length))? as i64;
    let (notes, indexes) = picked(s, p)?;
    let mut out = change(notes, &indexes, |n| {
        if i64::from(n.start) < span {
            n.start = to_tick((i64::from(n.start) + by).rem_euclid(span));
        }
    });
    out["span"] = json!(span);
    Ok(out)
}

/// The key of the scale nearest to `key`; the lower one when two are equally near.
pub fn nearest_in_scale(key: u8, root: u8, tones: &[u8]) -> u8 {
    let at = i16::from(key);
    let fits = |k: &i16| u8::try_from(*k).is_ok_and(|k| k <= 127 && in_scale(k, root, tones));
    (0..=6).flat_map(|d| [at - d, at + d]).find(fits).map_or(key, |k| k as u8)
}

/// Moves the picked notes onto the scale that the parameters `root` and `kind` name.
fn snap_to(s: &mut Session, p: &Value, root: &str, kind: &str) -> Result<Value> {
    let root = ranged(p, root, 0.0, 11.0, None)? as u8;
    let tones = choice(p, kind, SCALES, None)?;
    let (notes, indexes) = picked(s, p)?;
    Ok(change(notes, &indexes, |n| n.key = nearest_in_scale(n.key, root, tones)))
}

/// A level every note has: the least and the most it takes, and where the note keeps it.
type Level = (f32, f32, fn(&mut Note) -> &mut f32);

/// The levels by the names the lane and its tools know them by; the first is the default.
const LEVELS: &[(&str, Level)] = &[
    ("velocity", (0.0, 1.0, |n| &mut n.vel)),
    ("pan", (-1.0, 1.0, |n| &mut n.pan)),
    ("fine", (-100.0, 100.0, |n| &mut n.fine)),
    ("cutoff", (-1.0, 1.0, |n| &mut n.cutoff)),
    ("resonance", (-1.0, 1.0, |n| &mut n.resonance)),
    ("release", (-1.0, 1.0, |n| &mut n.release)),
];

fn level(p: &Value) -> Result<Level> {
    choice(p, "field", LEVELS, LEVELS.first().map(|named| named.1))
}

fn scale_levels(s: &mut Session, p: &Value) -> Result<Value> {
    let (min, max, of) = level(p)?;
    let multiply = ranged(p, "multiply", 0.0, 4.0, Some(1.0))? as f32;
    let offset = ranged(p, "offset", -1.0, 1.0, Some(0.0))? as f32;
    // Levels are bent as fractions of the range: tension above 0 lifts the quiet ones, below 0 holds them down.
    let bend = 4f32.powf(-ranged(p, "tension", -1.0, 1.0, Some(0.0))? as f32);
    let (notes, indexes) = picked(s, p)?;
    Ok(change(notes, &indexes, |n| {
        let level = of(n);
        let part = (*level / max).clamp(-1.0, 1.0);
        *level = ((part.abs().powf(bend).copysign(part) * multiply + offset) * max).clamp(min, max);
    }))
}

#[derive(Clone, Copy)]
enum Shape {
    Sine,
    Triangle,
    Saw,
    Random,
}

/// The LFO's shapes by name; all but the random one start at the centre, rising.
pub const SHAPES: &[&str] = &["sine", "triangle", "saw", "random"];

fn lfo(s: &mut Session, p: &Value) -> Result<Value> {
    const BY_NAME: [Shape; 4] = [Shape::Sine, Shape::Triangle, Shape::Saw, Shape::Random];
    let (min, max, of) = level(p)?;
    let shapes: Vec<(&str, Shape)> = SHAPES.iter().copied().zip(BY_NAME).collect();
    let shape = choice(p, "shape", &shapes, Some(Shape::Sine))?;
    let cycle = ranged(p, "rate", 1.0 / 16.0, 64.0, None)? * f64::from(PPQ);
    let depth = ranged(p, "depth", 0.0, 1.0, None)?;
    let phase = ranged(p, "phase", 0.0, 1.0, Some(0.0))?;
    let center = match p.get("center").filter(|v| !v.is_null()) {
        None => None,
        Some(_) => Some(ranged(p, "center", f64::from(min), f64::from(max), None)? as f32),
    };
    let mut random = seeded(s, p)?;
    let (notes, indexes) = picked(s, p)?;
    // The cycle starts with the first of the picked notes.
    let origin = indexes.iter().filter_map(|i| notes.get(*i)).map(|n| n.start).min().unwrap_or(0);
    Ok(change(notes, &indexes, |n| {
        let turn = (f64::from(n.start.saturating_sub(origin)) / cycle + phase).fract();
        let wave = match shape {
            Shape::Sine => (turn * std::f64::consts::TAU).sin(),
            Shape::Triangle => 4.0 * ((turn + 0.75).fract() - 0.5).abs() - 1.0,
            Shape::Saw => 2.0 * (turn + 0.5).fract() - 1.0,
            Shape::Random => random.signed(),
        };
        let level = of(n);
        *level = (center.unwrap_or(*level) + (wave * depth) as f32 * max).clamp(min, max);
    }))
}

fn thin(s: &mut Session, p: &Value) -> Result<Value> {
    let every = ranged(p, "every", 2.0, 64.0, None)? as usize;
    let offset = ranged(p, "offset", 0.0, 63.0, Some(0.0))? as usize % every;
    let (notes, mut indexes) = picked(s, p)?;
    indexes.sort_by_key(|i| notes.get(*i).map(|n| (n.start, n.key)));
    let mut gone: Vec<usize> = indexes.into_iter().skip(offset).step_by(every).collect();
    gone.sort_unstable();
    remove(notes, &gone);
    Ok(json!({"removed": gone.len()}))
}

fn chop(s: &mut Session, p: &Value) -> Result<Value> {
    let grid = ranged(p, "grid", 1.0, MAX_GRID, Some(f64::from(STEP)))? as u32;
    let gate = ranged(p, "gate", 0.0, 1.0, Some(1.0))?;
    let sounding = |len: u32| to_len((f64::from(len) * gate).round() as i64);
    let score = choice(p, "align", &[("note", false), ("score", true)], Some(false))?;
    let (notes, indexes) = picked(s, p)?;
    let from = notes.len();
    for i in indexes {
        let Some(whole) = notes.get(i).cloned() else { continue };
        let end = whole.start.saturating_add(whole.len);
        // The first cut: a grid line of the score, or a grid step past the note's own start.
        let first = if score { (whole.start / grid).saturating_add(1).saturating_mul(grid) } else { whole.start.saturating_add(grid) };
        // Only cuts a note may start at count; past the last one the final piece keeps the rest.
        let cuts_end = end.min(TICK_END + 1);
        if first >= cuts_end {
            continue;
        }
        let pieces = (cuts_end - first).div_ceil(grid) + 1;
        if (notes.len() - from).saturating_add(pieces as usize) > MAX_NEW {
            return Err(bad(format!("'grid' {grid} would make more than {MAX_NEW} notes; use a coarser grid")));
        }
        let bound = |nth: u32| match nth {
            0 => whole.start,
            _ if nth == pieces => end,
            _ => first + (nth - 1) * grid,
        };
        // The first piece is the note itself, so it keeps its place among the others.
        let piece = |nth: u32| Note { start: bound(nth), len: sounding(bound(nth + 1) - bound(nth)), ..whole.clone() };
        if let Some(n) = notes.get_mut(i) {
            *n = piece(0);
        }
        notes.extend((1..pieces).map(piece));
    }
    Ok(json!({"indexes": new_indexes(from, notes)}))
}

/// The last tick a note may lie at.
const TICK_END: u32 = loopcraft_project::MAX_TICK;

/// Where the fraction `s` (0..1) of a period lands under a time spread of `t` (-1..1): above 0 the
/// period runs fast at its start and slow at its end, its start `(1 + 101^t) / 2` times as fast;
/// below 0 the same, mirrored in time. 0 leaves it.
fn spread(s: f64, t: f64) -> f64 {
    if t.abs() < 1e-9 {
        return s;
    }
    let rate = (1.0 + 101f64.powf(t.abs())) / 2.0;
    let bend = |s: f64| (1.0 - rate.powf(-s)) / (1.0 - 1.0 / rate);
    if t > 0.0 { bend(s) } else { 1.0 - bend(1.0 - s) }
}

/// The claw machine: one part of every period is cut out and the gap closed (or what is left
/// stretched back over the whole period), then time is bent inside each period. A note that lay
/// wholly in the cut goes; one squeezed shorter than a 64th goes too, unless `keep_short`.
fn claw(s: &mut Session, p: &Value) -> Result<Value> {
    let beats = named_number(p, "period", 1.0)?;
    if ![1.0, 2.0, 4.0, 8.0, 16.0].contains(&beats) {
        return Err(bad("'period' must be 1, 2, 4, 8 or 16 beats".into()));
    }
    let parts = named_number(p, "parts", 4.0)?;
    if ![0.0, 2.0, 3.0, 4.0].contains(&parts) {
        return Err(bad("'parts' must be 2, 3 or 4, or 0 to cut nothing".into()));
    }
    let nth = ranged(p, "cut", 1.0, parts.max(1.0), Some(parts.max(1.0)))?.round();
    let cut = (parts > 0.0).then_some((nth as u32, parts as u32));
    let bend = ranged(p, "spread", -1.0, 1.0, Some(0.0))?;
    let (stretch, drop_short) = (!flag(p, "close_up").unwrap_or(false), !flag(p, "keep_short").unwrap_or(false));
    let period = beats * f64::from(PPQ);
    let (from, width) = cut.map_or((0.0, 0.0), |(k, n)| (period * f64::from(k - 1) / f64::from(n), period / f64::from(n)));
    let left = period - width;
    // A tick's place once the cut is closed.
    let kept = |x: f64| {
        let (whole, part) = ((x / period).floor(), x - (x / period).floor() * period);
        whole * left
            + if part <= from {
                part
            } else if part <= from + width {
                from
            } else {
                part - width
            }
    };
    let to = |x: f64| {
        let y = if stretch && left > 0.0 { kept(x) * period / left } else { kept(x) };
        let whole = (y / period).floor();
        (whole * period + period * spread(y / period - whole, bend)).round_ties_even().clamp(0.0, f64::from(TICK_END)) as u32
    };
    let shortest = PPQ / 16;
    let (notes, indexes) = picked(s, p)?;
    let mut gone = vec![false; notes.len()];
    for i in indexes {
        let (Some(n), Some(goes)) = (notes.get_mut(i), gone.get_mut(i)) else { continue };
        let (start, stop) = (f64::from(n.start), f64::from(n.start) + f64::from(n.len));
        if kept(stop) - kept(start) < 1e-9 {
            *goes = true;
            continue;
        }
        let (a, b) = (to(start), to(stop));
        let len = b.saturating_sub(a);
        if len < shortest && drop_short {
            *goes = true;
            continue;
        }
        (n.start, n.len) = (a, len.max(shortest));
    }
    let before = notes.len();
    let mut at = 0;
    notes.retain(|_| {
        at += 1;
        !gone.get(at - 1).copied().unwrap_or(false)
    });
    Ok(json!({"removed": before - notes.len()}))
}

/// A whole number given as a number or as the text of one (a dialog's choice, where "none" is 0);
/// `default` when left out.
fn named_number(p: &Value, key: &str, default: f64) -> Result<f64> {
    match p.get(key) {
        Some(Value::String(named)) if named == "none" => Ok(0.0),
        Some(Value::String(named)) => named.parse::<f64>().map_err(|_| bad(format!("'{key}' must be a number"))),
        _ => ranged(p, key, 0.0, 64.0, Some(default)),
    }
}

/// Flams: each note gets a second stroke, `ticks` apart, at `velocity` of its own. Leading
/// (negative), the added stroke is a grace note on the note's start and the note itself moves
/// later; following (positive), the note stays and the stroke comes after it. `early` moves the
/// pair the other way, so that the later stroke falls where the note was.
fn flam(s: &mut Session, p: &Value) -> Result<Value> {
    let ticks = match (p.get("ticks").filter(|v| !v.is_null()), p.get("ms").filter(|v| !v.is_null())) {
        (Some(_), Some(_)) => return Err(bad("give 'ms' or 'ticks', not both".into())),
        (Some(_), None) => ranged(p, "ticks", -f64::from(PPQ), f64::from(PPQ), None)?,
        (None, _) => ranged(p, "ms", -100.0, 100.0, Some(-33.0))? * f64::from(s.project.tempo) * f64::from(PPQ) / 60_000.0,
    }
    .round() as i64;
    let early = flag(p, "early").unwrap_or(false);
    let share = ranged(p, "velocity", 0.0, 1.0, Some(0.66))? as f32;
    let (notes, indexes) = picked(s, p)?;
    if ticks == 0 {
        return Ok(json!({"indexes": []}));
    }
    if indexes.len() > MAX_NEW {
        return Err(bad(format!("a flam adds a note to each of the {} notes, more than {MAX_NEW}", indexes.len())));
    }
    let apart = ticks.unsigned_abs().min(u64::from(TICK_END)) as u32;
    let from = notes.len();
    for i in indexes {
        let Some(n) = notes.get_mut(i) else { continue };
        let at = n.start;
        let stroke = Note { vel: (n.vel * share).clamp(0.0, 1.0), ..n.clone() };
        let added = match (ticks < 0, early) {
            // A grace note on the beat, the stroke after it.
            (true, false) => {
                n.start = at.saturating_add(apart).min(TICK_END);
                Note { len: apart, ..stroke }
            }
            // A grace note before the beat, the stroke on it; nothing before the pattern's start.
            (true, true) if at == 0 => continue,
            (true, true) => {
                let lead = at.saturating_sub(apart);
                Note { start: lead, len: at - lead, ..stroke }
            }
            // The stroke on the beat, a second after it.
            (false, false) => Note { start: at.saturating_add(apart).min(TICK_END), ..stroke },
            // The stroke early, the second on the beat.
            (false, true) => {
                n.start = at.saturating_sub(apart);
                stroke
            }
        };
        notes.push(added);
    }
    Ok(json!({"indexes": new_indexes(from, notes)}))
}

fn slice(s: &mut Session, p: &Value) -> Result<Value> {
    let at = ranged(p, "tick", 0.0, MAX_TICK as f64, None)? as u32;
    let (notes, indexes) = picked(s, p)?;
    let from = notes.len();
    for i in indexes {
        let Some(n) = notes.get_mut(i) else { continue };
        let stop = n.start.saturating_add(n.len);
        if n.start < at && at < stop {
            n.len = at - n.start;
            let tail = Note { start: at, len: stop - at, ..n.clone() };
            notes.push(tail);
        }
    }
    Ok(json!({"indexes": new_indexes(from, notes)}))
}

fn glue(s: &mut Session, p: &Value) -> Result<Value> {
    let (notes, mut indexes) = picked(s, p)?;
    indexes.sort_by_key(|i| notes.get(*i).map(|n| (n.key, n.start)));
    let (mut gone, mut head) = (Vec::new(), None::<usize>);
    for i in indexes {
        let Some(n) = notes.get(i).cloned() else { continue };
        match head.and_then(|h| notes.get_mut(h)) {
            Some(h) if h.key == n.key && i64::from(n.start) <= end(h) => {
                h.len = to_len(end(h).max(end(&n)) - i64::from(h.start));
                gone.push(i);
            }
            _ => head = Some(i),
        }
    }
    gone.sort_unstable();
    remove(notes, &gone);
    Ok(json!({"removed": gone.len()}))
}

/// The range a time edit of the score works on: the one it is given, else the time selection.
fn time_range(s: &Session, p: &Value) -> Result<(Tick, Tick)> {
    let none = || bad("no time is selected: select some on the piano roll's ruler or pass 'start' and 'end' (ticks)".into());
    crate::arrange::range(p)?.or(s.view.piano.range).ok_or_else(none)
}

/// Opens a gap the length of the range at its start in one channel's notes; the other channels
/// of the pattern keep their timing.
fn insert_space(s: &mut Session, p: &Value) -> Result<Value> {
    let (from, to) = time_range(s, p)?;
    let slice = flag(p, "slice").unwrap_or(false);
    let later = |t: u32| to_tick(i64::from(t) + i64::from(to - from));
    let notes = notes_mut(s, p)?;
    let mut tails = Vec::new();
    for n in notes.iter_mut() {
        let stop = n.start.saturating_add(n.len);
        if n.start >= from {
            n.start = later(n.start);
        } else if slice && stop > from {
            n.len = from - n.start;
            tails.push(Note { start: later(from), len: stop - from, ..n.clone() });
        }
    }
    let made = notes.len();
    notes.extend(tails);
    Ok(json!({"start": from, "end": to, "indexes": new_indexes(made, notes)}))
}

/// Takes the range out of one channel's notes and closes the gap; the other channels of the
/// pattern keep their timing.
fn delete_space(s: &mut Session, p: &Value) -> Result<Value> {
    let (from, to) = time_range(s, p)?;
    // Where a moment of the score lands once the range is gone.
    let land = |t: u32| if t <= from { t } else { t.saturating_sub(to - from).max(from) };
    let notes = notes_mut(s, p)?;
    let before = notes.len();
    notes.retain_mut(|n| {
        let stop = n.start.saturating_add(n.len);
        let inside = from <= n.start && n.start < to && stop <= to;
        (n.start, n.len) = (land(n.start), land(stop) - land(n.start));
        !inside
    });
    let removed = before - notes.len();
    s.view.piano.range = None;
    Ok(json!({"start": from, "end": to, "removed": removed}))
}

/// A switch parameter: on, off, or left out.
fn on_or_off(p: &Value, key: &str) -> Result<Option<bool>> {
    match p.get(key).filter(|v| !v.is_null()) {
        None => Ok(None),
        Some(v) => v.as_bool().map(Some).ok_or_else(|| bad(format!("'{key}' must be true or false"))),
    }
}

/// Sets one switch of the picked notes to `key`, or flips each when that is left out.
fn switch(s: &mut Session, p: &Value, key: &str, of: fn(&mut Note) -> &mut bool) -> Result<Value> {
    let to = on_or_off(p, key)?;
    let (notes, indexes) = picked(s, p)?;
    Ok(change(notes, &indexes, |n| {
        let on = of(n);
        *on = to.unwrap_or(!*on);
    }))
}

fn transpose(s: &mut Session, p: &Value) -> Result<Value> {
    let semitones = ranged(p, "semitones", -127.0, 127.0, None)? as i64;
    let (notes, indexes) = picked(s, p)?;
    // Every note moves by the same amount, so chords keep their shape at the keyboard's ends.
    let keys = || indexes.iter().filter_map(|i| notes.get(*i)).map(|n| i64::from(n.key));
    let by = semitones.clamp(-keys().min().unwrap_or(0), 127 - keys().max().unwrap_or(127));
    Ok(change(notes, &indexes, |n| n.key = (i64::from(n.key) + by).clamp(0, 127) as u8))
}

fn set_length(s: &mut Session, p: &Value) -> Result<Value> {
    let len = ranged(p, "len", 1.0, MAX_TICK as f64, None)? as u32;
    let (notes, indexes) = picked(s, p)?;
    Ok(change(notes, &indexes, |n| n.len = len))
}

fn fine(s: &mut Session, p: &Value) -> Result<Value> {
    let cents = ranged(p, "cents", -100.0, 100.0, None)? as f32;
    let (notes, indexes) = picked(s, p)?;
    Ok(change(notes, &indexes, |n| n.fine = cents))
}

fn props(s: &mut Session, p: &Value) -> Result<Value> {
    let relative = flag(p, "relative").unwrap_or(false);
    // A number that was given: a value in `min..=max`, or with `relative` a change that large at most.
    let given = |key: &str, min: f64, max: f64| match p.get(key).filter(|v| !v.is_null()) {
        None => Ok(None),
        Some(_) if relative => ranged(p, key, min - max, max - min, None).map(Some),
        Some(_) => ranged(p, key, min, max, None).map(Some),
    };
    let levels = LEVELS.iter().map(|(key, (min, max, of))| Ok((given(key, f64::from(*min), f64::from(*max))?, *min, *max, *of))).collect::<Result<Vec<_>>>()?;
    let (start, len) = (given("start", 0.0, MAX_TICK as f64)?, given("len", 1.0, MAX_TICK as f64)?);
    let (muted, slide, porta) = (on_or_off(p, "muted")?, on_or_off(p, "slide")?, on_or_off(p, "porta")?);
    let (notes, indexes) = picked(s, p)?;
    Ok(change(notes, &indexes, |n| {
        for (value, min, max, of) in &levels {
            let level = of(n);
            if let Some(value) = value {
                *level = (if relative { *level } else { 0.0 } + *value as f32).clamp(*min, *max);
            }
        }
        let from = |own: u32| if relative { i64::from(own) } else { 0 };
        if let Some(start) = start {
            n.start = to_tick(from(n.start) + start as i64);
        }
        if let Some(len) = len {
            n.len = to_len(from(n.len) + len as i64);
        }
        (n.muted, n.slide, n.porta) = (muted.unwrap_or(n.muted), slide.unwrap_or(n.slide), porta.unwrap_or(n.porta));
    }))
}

fn set_scale(s: &mut Session, p: &Value) -> Result<Value> {
    let piano = &mut s.view.piano;
    let root = index(p, "root", usize::from(piano.root))?;
    if root >= 12 {
        return Err(bad("'root' must be between 0 and 11".into()));
    }
    let scale = match p.get("scale") {
        None => piano.scale.as_str(),
        Some(v) => match v.as_str() {
            Some("off") => "",
            Some(name) if SCALES.iter().any(|s| s.0 == name) => name,
            _ => return Err(bad("unknown piano roll scale".into())),
        },
    };
    let switches = (
        on_or_off(p, "draw")?.unwrap_or(piano.snap_to_scale),
        on_or_off(p, "midi")?.unwrap_or(piano.snap_midi),
        on_or_off(p, "typing")?.unwrap_or(piano.snap_typing),
    );
    (piano.root, piano.scale) = (root as u8, scale.to_owned());
    (piano.snap_to_scale, piano.snap_midi, piano.snap_typing) = switches;
    Ok(json!(piano))
}

/// A physical keyboard, or a note control on screen. MIDI channels are zero-based. Only the
/// keyboards snap to the scale.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputSource {
    Typing,
    Midi(std::sync::Arc<str>, u8),
    /// The touch controller's keys.
    Touch,
    /// A drum kit's pads.
    Pad,
}

impl InputSource {
    pub(crate) fn from_params(p: &Value) -> Result<Option<Self>> {
        match p.get("source").map(Value::as_str) {
            None => Ok(None),
            Some(Some("typing")) => Ok(Some(Self::Typing)),
            Some(Some("midi")) => {
                let channel = index(p, "midiChannel", 0)?;
                if channel > 15 {
                    return Err(bad("midiChannel must be between 0 and 15".into()));
                }
                let port = match p.get("port") {
                    None => "",
                    Some(v) => v.as_str().ok_or_else(|| bad("port must be a string".into()))?,
                };
                Ok(Some(Self::Midi(port.into(), channel as u8)))
            }
            _ => Err(bad("source must be midi or typing".into())),
        }
    }
}

/// A physical key keeps its sounding pitch until release, even when the highlighted scale changes.
#[derive(Default)]
pub struct InputKeys(Vec<(InputSource, u8, u8)>);

impl InputKeys {
    pub(crate) fn sounding_count(&self) -> usize {
        self.0.iter().map(|k| k.2).collect::<BTreeSet<_>>().len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn sounding(&self, source: &InputSource, key: u8) -> Option<u8> {
        self.0.iter().find(|(s, k, _)| s == source && *k == key).map(|k| k.2)
    }

    /// Only the first press and the last release of a shared pitch need to reach the instrument.
    pub fn event(&mut self, piano: &State, source: InputSource, key: u8, on: bool) -> Option<u8> {
        let down = self.0.iter().position(|(s, k, _)| *s == source && *k == key);
        if !on {
            let note = self.0.swap_remove(down?).2;
            return (!self.0.iter().any(|k| k.2 == note)).then_some(note);
        }
        if down.is_some() {
            return None;
        }
        let snap = match source {
            InputSource::Typing => piano.snap_typing,
            InputSource::Midi(..) => piano.snap_midi,
            InputSource::Touch | InputSource::Pad => false,
        };
        let note = piano.highlighted().filter(|_| snap).map_or(key, |(_, tones)| nearest_in_scale(key, piano.root, tones));
        let sounding = self.0.iter().any(|k| k.2 == note);
        self.0.push((source, key, note));
        (!sounding).then_some(note)
    }
}

/// The shortest and the tallest a key row of the piano roll gets, in points.
pub const KEY_HEIGHTS: std::ops::RangeInclusive<f32> = 8.0..=28.0;

/// What the piano roll is set to beyond its notes. Serde data, as the rest of [`crate::View`] is,
/// so `inspect` shows it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    /// What the draw tool stamps from the clicked key: a chord of [`CHORDS`] or [`STAMP_RUN`];
    /// empty for single notes.
    pub stamp: String,
    /// Notes drawn and moved land on the highlighted scale.
    pub snap_to_scale: bool,
    /// Notes played on a MIDI keyboard sound and record on the highlighted scale.
    pub snap_midi: bool,
    /// Notes played on the typing keyboard sound and record on the highlighted scale.
    pub snap_typing: bool,
    /// Ghost notes cannot be grabbed. Unlocked, a click on one edits its channel.
    pub ghost_lock: bool,
    /// Notes are filled by how hard they are played.
    pub velocity_shade: bool,
    /// Height of a key row, in [`KEY_HEIGHTS`].
    pub key_height: f32,
    /// Inclusive bounds fitted to the keyboard and grid, or None for free scrolling.
    pub keyboard_range: Option<(u8, u8)>,
    /// The time selection (start, end) in ticks: what the tools and Select all keep to.
    pub range: Option<(Tick, Tick)>,
    /// The tool dialog: closed, or open on these settings.
    pub dialog: Option<Dialog>,
    /// What the pointer does on the grid.
    pub tool: crate::views::Tool,
    /// The highlighted scale, by its name in [`SCALES`]; empty for none.
    pub scale: String,
    /// The highlighted scale's root, 0 (C) to 11 (B).
    pub root: u8,
    /// Whether the pattern's other channels show behind the grid.
    pub ghosts: bool,
    /// The notes the draw and paint tools lay down are slide notes ([`Note::slide`]).
    pub slide: bool,
    /// The notes the draw and paint tools lay down are portamento notes ([`Note::porta`]).
    pub porta: bool,
    /// What notes snap to here; `None` follows the toolbar's snap ([`crate::View::snap`]).
    pub snap: Option<crate::views::Snap>,
}

impl Default for State {
    fn default() -> Self {
        State {
            stamp: String::new(),
            snap_to_scale: false,
            snap_midi: false,
            snap_typing: false,
            ghost_lock: true,
            velocity_shade: true,
            key_height: 13.0,
            keyboard_range: None,
            range: None,
            dialog: None,
            tool: crate::views::Tool::default(),
            scale: String::new(),
            root: 0,
            ghosts: true,
            slide: false,
            porta: false,
            snap: None,
        }
    }
}

impl State {
    /// The highlighted scale as its name and tones; `None` when off.
    pub fn highlighted(&self) -> Option<(&'static str, &'static [u8])> {
        SCALES.iter().find(|scale| scale.0 == self.scale).copied()
    }
}

/// A piano-roll tool's dialog: which tool (the interface's name for it), and the parameters its
/// command will be run with.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Dialog {
    pub tool: String,
    pub params: serde_json::Map<String, Value>,
    /// The notes the dialog was opened on, for Properties: its Apply acts on them, whatever is
    /// selected or shown by then, and the dialog closes once anything edits the project
    /// ([`Target`]). `None` for the tools, which act on what the piano roll's tools act on when
    /// applied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on: Option<Target>,
}

/// Some of one channel's notes in one pattern, by place, as they were when picked.
///
/// Notes have no identity but their place and value, and a command can remove notes and add
/// others just like them: a rack fill run twice leaves the project as it was, which the history
/// counts as no change at all. So these are the notes picked only while nothing has edited the
/// project since: no command has taken it to edit (whatever it left), no step of history has been
/// taken and no other project opened, and the row (their channel's notes in their pattern) is as
/// it was. Selecting notes, a channel or a pattern, and the view, edit no project.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Target {
    /// The channel, by id: the same channel however the rack is reordered.
    pub channel: u32,
    pub pattern: usize,
    /// The notes' indexes in the row.
    pub indexes: Vec<usize>,
    /// The row as it was when they were picked, which the interface checks each frame.
    pub row: Vec<Note>,
    /// Set once the row may hold other notes, however alike: by any command that took the project
    /// to edit ([`follow`]), a step of history and another project ([`forget`]).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub gone: bool,
}

impl Target {
    /// The channel's place in the rack while the row is as it was; `None` once it may hold
    /// other notes ([`Target::gone`]) or is other than it was (or its channel or pattern is gone).
    pub fn live(&self, project: &loopcraft_project::Project) -> Option<usize> {
        if self.gone || !self.kept(project) {
            return None;
        }
        project.channels.iter().position(|c| c.id == self.channel)
    }

    /// Whether its channel is there and the row is as it was, each index in it.
    fn kept(&self, project: &loopcraft_project::Project) -> bool {
        let row = project.patterns.get(self.pattern).and_then(|p| p.notes.get(&self.channel)).map_or(&[][..], Vec::as_slice);
        project.channels.iter().any(|c| c.id == self.channel) && row == self.row.as_slice() && self.indexes.iter().all(|i| *i < row.len())
    }

    /// The notes' indexes, as a note command takes them.
    pub fn indexes(&self) -> Vec<usize> {
        self.indexes.clone()
    }
}

/// The open Properties dialog's notes, if it has any.
fn target(s: &mut Session) -> Option<&mut Target> {
    s.view.piano.dialog.as_mut().and_then(|dialog| dialog.on.as_mut())
}

/// After each command that took the project to edit, whether or not it left it as it was: an
/// open Properties dialog's notes ([`Target`]) may be other notes now, however alike.
pub(crate) fn follow(s: &mut Session) {
    if let Some(on) = target(s) {
        on.gone = true;
    }
}

/// After a step of history or another project: an open Properties dialog's places may hold other
/// notes now.
pub(crate) fn forget(s: &mut Session) {
    if let Some(on) = target(s) {
        on.gone = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_listing_names_every_level_a_note_command_takes() {
        let params = |id: &str| crate::COMMANDS.iter().find(|c| c.id == id).map_or("", |c| c.params);
        // The level tools take every level by name; adding and changing a note take each but the
        // velocity (`vel`) and the fine pitch (`note.fine`) by its own name.
        for (name, _) in LEVELS {
            for id in ["note.scaleLevels", "note.lfo", "note.props"] {
                assert!(params(id).contains(name), "{id} does not name {name}");
            }
            for id in ["note.add", "note.set"].iter().filter(|_| !matches!(*name, "velocity" | "fine")) {
                assert!(params(id).contains(&format!("{name}?")), "{id} does not name {name}");
            }
        }
    }

    #[test]
    fn a_target_is_live_while_its_row_is_as_it_was_and_follows_its_channel_in_the_rack() {
        let s = session(&[(0, 96, 60), (192, 96, 64)]);
        let id = s.project.channels[0].id;
        let on = Target { channel: id, pattern: 0, indexes: vec![1], row: s.project.patterns[0].notes[&id].clone(), gone: false };
        assert_eq!((on.live(&s.project), on.indexes()), (Some(0), vec![1]));
        // Its channel moved down the rack: where the channel is now.
        let moved = || {
            let mut s = session(&[(0, 96, 60), (192, 96, 64)]);
            run(&mut s, "channel.moveDown", json!({"channel": 0}));
            s
        };
        assert_eq!(on.live(&moved().project), Some(1));
        // Its note changed, another note changed, a note added or deleted, or its channel gone.
        for (id, p) in [
            ("note.props", json!({"channel": 1, "indexes": [1], "velocity": 0.5})),
            ("note.props", json!({"channel": 1, "indexes": [0], "velocity": 0.5})),
            ("note.add", json!({"channel": 1, "start": 384, "key": 67})),
            ("note.remove", json!({"channel": 1, "index": 0})),
            ("channel.remove", json!({"channel": 1})),
        ] {
            let mut changed = moved();
            run(&mut changed, id, p.clone());
            assert_eq!(on.live(&changed.project), None, "after {id} {p}");
        }
        assert_eq!(Target { pattern: 9, ..on }.live(&s.project), None, "a pattern that is not there");
    }

    /// A one-bar pattern whose selected channel has its first four rack steps on (or, `filled`,
    /// is filled each 4 steps), with an open Properties dialog on the first note.
    fn rack_with_properties(filled: bool) -> Session {
        let mut s = Session::default();
        if filled {
            run(&mut s, "channel.fillSteps", json!({"every": 4}));
        } else {
            for step in 0..4 {
                run(&mut s, "channel.step", json!({"step": step, "on": true}));
            }
        }
        let id = s.project.channels[s.channel].id;
        let on = Target { channel: id, pattern: 0, indexes: vec![0], row: s.project.patterns[0].notes[&id].clone(), gone: false };
        s.view.piano.dialog = Some(Dialog { tool: "props".into(), params: serde_json::Map::new(), on: Some(on) });
        s
    }

    /// The open Properties dialog's notes.
    fn properties(s: &Session) -> Option<Target> {
        s.view.piano.dialog.as_ref().and_then(|d| d.on.clone())
    }

    #[test]
    fn properties_notes_are_gone_once_anything_edits_the_project() {
        let opened = |filled: bool, steps: &[(&str, Value)]| {
            let mut s = rack_with_properties(filled);
            for (id, p) in steps {
                run(&mut s, id, p.clone());
            }
            let on = properties(&s).unwrap_or_default();
            (on.gone, on.live(&s.project))
        };
        // The row filled each 4 steps again: the fill removes its notes and adds them again just as
        // they were, which leaves the project as it was and makes no step of history.
        let mut s = rack_with_properties(true);
        let (before, steps) = (s.project.clone(), s.history().0.len());
        run(&mut s, "channel.fillSteps", json!({"every": 4}));
        assert!(*before == *s.project && s.history().0.len() == steps, "the fill again changes nothing anyone can see");
        assert_eq!(opened(true, &[("channel.fillSteps", json!({"every": 4}))]), (true, None), "yet the notes may be others");
        // Each of these may leave notes alike in its places, or edits the project elsewhere:
        // - Fill each 4 steps over the four steps (the first new note just like its note);
        // - its note deleted after a note alike was added before it (the copy slides into place);
        // - a note deleted and put back, in two commands;
        // - its pattern deleted after a clone of it took the place after it, or a pattern put before it;
        // - a step back in history, or forward;
        // - another note of the row, another channel's notes, or the mixer edited.
        for steps in [
            vec![("channel.fillSteps", json!({"every": 4}))],
            vec![("note.add", json!({"start": 0, "key": 60})), ("note.remove", json!({"index": 0}))],
            vec![("note.remove", json!({"index": 3})), ("channel.step", json!({"step": 3, "on": true}))],
            vec![("pattern.clone", json!({"pattern": 0})), ("pattern.remove", json!({"pattern": 0}))],
            vec![("pattern.insert", json!({"pattern": 0}))],
            vec![("edit.undo", json!({}))],
            vec![("edit.undo", json!({})), ("edit.redo", json!({}))],
            vec![("note.props", json!({"indexes": [2], "velocity": 0.5}))],
            vec![("note.add", json!({"channel": 1, "start": 0, "key": 60}))],
            vec![("mixer.set", json!({"insert": 1, "volume": 0.5}))],
        ] {
            assert_eq!(opened(false, &steps), (true, None), "after {steps:?}");
        }
        // Another channel or pattern selected: no project edited, its notes stay live.
        assert_eq!(opened(false, &[("channel.select", json!({"channel": 1}))]), (false, Some(0)));
        assert_eq!(opened(false, &[("pattern.select", json!({"pattern": 0}))]), (false, Some(0)));
    }

    #[test]
    fn no_command_that_edits_the_project_leaves_properties_open_on_its_notes() {
        // Every command that takes no file, device or plugin, run with each of a few common
        // parameter sets on a fresh rack row with Properties open: wherever it edited the project
        // or stepped the history, the dialog's notes are gone.
        let offline = |id: &str| {
            !["file.", "help.", "browser.", "script.", "audio.", "plugin.", "preset.", "options.", "sampler.", "slicer.", "job."]
                .iter()
                .any(|prefix| id.starts_with(prefix))
        };
        let params = [
            json!({}),
            json!({"every": 4}),
            json!({"index": 0}),
            json!({"indexes": [1]}),
            json!({"step": 1}),
            json!({"pattern": 0}),
            json!({"to": 1}),
            json!({"delta": 1}),
            json!({"start": 0, "key": 60}),
        ];
        let mut edited = BTreeSet::new();
        for c in crate::COMMANDS.iter().filter(|c| offline(c.id)) {
            for (filled, p) in [false, true].into_iter().flat_map(|filled| params.iter().map(move |p| (filled, p))) {
                let mut s = rack_with_properties(filled);
                let (before, revision) = (s.project.clone(), s.revision);
                let Ok(out) = s.execute(c.id, p) else { continue };
                let Some(on) = properties(&s) else { continue };
                let stepped = matches!(c.id, "edit.undo" | "edit.redo") && out["changed"] == true;
                if !std::sync::Arc::ptr_eq(&before, &s.project) || s.revision != revision || stepped {
                    edited.insert(c.id);
                    assert!(on.gone && on.live(&s.project).is_none(), "{} {p} edited the project but left Properties on its notes", c.id);
                }
            }
        }
        for id in ["channel.fillSteps", "channel.step", "note.add", "note.remove", "note.props", "note.glue", "pianoRoll.moveRight", "record.pass", "edit.undo"]
        {
            assert!(edited.contains(id), "{id} did not edit the project: {edited:?}");
        }
    }

    /// A session whose selected channel holds `notes` as (start, len, key).
    fn session(notes: &[(u32, u32, u8)]) -> Session {
        let mut s = Session::default();
        for (start, len, key) in notes {
            s.execute("note.add", &json!({"start": start, "len": len, "key": key})).unwrap();
        }
        s
    }

    fn run(s: &mut Session, id: &str, p: Value) -> Value {
        s.execute(id, &p).unwrap_or_else(|e| panic!("{id} {p}: {e}"))
    }

    /// The notes as (start, len, key), in stored order.
    fn notes(s: &Session) -> Vec<(u32, u32, u8)> {
        let id = s.project.channels[s.channel].id;
        s.project.patterns[s.pattern].notes.get(&id).map(|ns| ns.iter().map(|n| (n.start, n.len, n.key)).collect()).unwrap_or_default()
    }

    #[test]
    fn quantize_moves_starts_by_strength_and_can_fix_ends() {
        let mut s = session(&[(10, 20, 60), (40, 5, 62)]);
        assert_eq!(run(&mut s, "note.quantize", json!({"strength": 0.5}))["changed"], 2);
        assert_eq!(notes(&s), [(5, 20, 60), (44, 5, 62)]);
        run(&mut s, "note.quantize", json!({"indexes": [1], "lengths": "snap-end"}));
        assert_eq!(notes(&s), [(5, 20, 60), (48, 24, 62)]);
        run(&mut s, "note.quantize", json!({"grid": 96}));
        assert_eq!(notes(&s), [(0, 20, 60), (96, 24, 62)]);
        run(&mut s, "edit.undo", json!({}));
        assert_eq!(notes(&s), [(5, 20, 60), (48, 24, 62)]);
    }

    #[test]
    fn quantize_moves_only_starts_within_the_tolerance() {
        let mut s = session(&[(23, 10, 60), (40, 10, 62)]);
        assert_eq!(run(&mut s, "note.quantize", json!({"tolerance": 3, "lengths": "snap-length"}))["changed"], 1);
        assert_eq!(notes(&s), [(24, 24, 60), (40, 10, 62)]);
        run(&mut s, "edit.undo", json!({}));
        assert_eq!(notes(&s), [(23, 10, 60), (40, 10, 62)]);
        // Tolerance asks how close a start must be; strength still says how far it goes.
        let mut s = session(&[(22, 10, 60)]);
        run(&mut s, "note.quantize", json!({"tolerance": 3, "strength": 0.5}));
        assert_eq!(notes(&s), [(23, 10, 60)]);
        // No tolerance leaves every note alone but those already on the grid.
        let mut s = session(&[(24, 10, 60), (25, 10, 62)]);
        assert_eq!(run(&mut s, "note.quantize", json!({"tolerance": 0}))["changed"], 0);
        // A kept end that sends the start back to an earlier line still asks how close the
        // nearest line is.
        let mut s = session(&[(23, 1, 60)]);
        run(&mut s, "note.quantize", json!({"tolerance": 3, "lengths": "keep-end"}));
        assert_eq!(notes(&s), [(0, 24, 60)]);
    }

    #[test]
    fn quantize_keeps_or_snaps_a_notes_length_or_end_and_undo_restores_it() {
        for (lengths, len) in [("keep-length", 27), ("keep-end", 37), ("snap-length", 24), ("snap-end", 48)] {
            let mut s = session(&[(10, 27, 60)]);
            run(&mut s, "note.quantize", json!({"lengths": lengths}));
            assert_eq!(notes(&s), [(0, len, 60)], "{lengths}");
            run(&mut s, "edit.undo", json!({}));
            assert_eq!(notes(&s), [(10, 27, 60)], "{lengths}");
        }
        // Half strength goes half way for the length too; a short note snaps to a whole step.
        let mut s = session(&[(10, 27, 60), (30, 5, 62)]);
        run(&mut s, "note.quantize", json!({"lengths": "snap-length", "strength": 0.5}));
        assert_eq!(notes(&s), [(5, 25, 60), (27, 15, 62)]);
        // A kept end stays put even when the nearest grid line lies past it: the start goes to
        // the last line before the end instead.
        let mut s = session(&[(13, 2, 60)]);
        run(&mut s, "note.quantize", json!({"grid": 48, "lengths": "keep-end"}));
        assert_eq!(notes(&s), [(0, 15, 60)]);
        let mut s = session(&[(40, 2, 60)]);
        run(&mut s, "note.quantize", json!({"lengths": "keep-end"}));
        assert_eq!(notes(&s), [(24, 18, 60)]);
        run(&mut s, "edit.undo", json!({}));
        assert_eq!(notes(&s), [(40, 2, 60)]);
        // The older `ends: true` still snaps the end; an explicit mode wins over it.
        let mut s = session(&[(10, 27, 60)]);
        run(&mut s, "note.quantize", json!({"ends": true}));
        assert_eq!(notes(&s), [(0, 48, 60)]);
        let mut s = session(&[(10, 27, 60)]);
        run(&mut s, "note.quantize", json!({"ends": true, "lengths": "keep-end"}));
        assert_eq!(notes(&s), [(0, 37, 60)]);
    }

    #[test]
    fn legato_reaches_the_next_start_and_staccato_shortens() {
        let mut s = session(&[(0, 10, 60), (0, 10, 64), (48, 10, 62), (96, 10, 60)]);
        assert_eq!(run(&mut s, "note.legato", json!({}))["changed"], 3);
        assert_eq!(notes(&s), [(0, 48, 60), (0, 48, 64), (48, 48, 62), (96, 10, 60)]);
        run(&mut s, "note.staccato", json!({"indexes": [0]}));
        run(&mut s, "note.staccato", json!({"indexes": [3], "factor": 0}));
        assert_eq!(notes(&s), [(0, 24, 60), (0, 48, 64), (48, 48, 62), (96, 1, 60)]);
    }

    #[test]
    fn chord_adds_tones_once_and_stays_in_range() {
        let mut s = session(&[(0, 24, 60), (48, 24, 125)]);
        assert_eq!(run(&mut s, "note.chord", json!({"kind": "min7", "indexes": [0]}))["indexes"], json!([2, 3, 4]));
        assert_eq!(notes(&s)[2..], [(0, 24, 63), (0, 24, 67), (0, 24, 70)]);
        // The tones are there already: nothing is added twice.
        assert_eq!(run(&mut s, "note.chord", json!({"kind": "min7", "indexes": [0]}))["indexes"], json!([]));
        // 125 + 4 and 125 + 7 both clamp to 127: one note.
        assert_eq!(run(&mut s, "note.chord", json!({"kind": "major", "indexes": [1]}))["indexes"], json!([5]));
        assert_eq!(notes(&s)[5], (48, 24, 127));
    }

    #[test]
    fn arpeggiate_runs_across_the_chord() {
        let chord = [(0, 96, 60), (0, 96, 64), (0, 96, 67), (200, 24, 50)];
        let mut s = session(&chord);
        let r = run(&mut s, "note.arpeggiate", json!({}));
        assert_eq!((r["removed"].clone(), r["indexes"].clone()), (json!(3), json!([1, 2, 3, 4])));
        assert_eq!(notes(&s), [(200, 24, 50), (0, 24, 60), (24, 24, 64), (48, 24, 67), (72, 24, 60)]);
        let mut s = session(&chord);
        run(&mut s, "note.arpeggiate", json!({"direction": "updown", "grid": 20}));
        assert_eq!(notes(&s)[1..], [(0, 20, 60), (20, 20, 64), (40, 20, 67), (60, 20, 64), (80, 16, 60)]);
        let mut s = session(&chord);
        run(&mut s, "note.arpeggiate", json!({"direction": "down", "grid": 48}));
        assert_eq!(notes(&s)[1..], [(0, 48, 67), (48, 48, 64)]);
    }

    #[test]
    fn write_arpeggio_plays_the_channel_arpeggio_out_once() {
        // A held triad and a lone note on an ascending arpeggio, a step a note, each held half its step.
        let written = [(0, 96, 60), (0, 96, 64), (0, 96, 67), (192, 24, 50)];
        let mut s = session(&written);
        assert!(matches!(s.execute("pianoRoll.writeArpeggio", &json!({})), Err(Error::BadParam(_))), "no arpeggio to write");
        run(&mut s, "channel.settings", json!({"arp": "up", "arp_gate": 0.5}));
        let r = run(&mut s, "pianoRoll.writeArpeggio", json!({}));
        assert_eq!((r["indexes"].clone(), r["removed"].clone()), (json!([0, 1, 2, 3, 4]), json!(4)));
        assert_eq!(notes(&s), [(0, 12, 60), (24, 12, 64), (48, 12, 67), (72, 12, 60), (192, 12, 50)]);
        assert_eq!(s.project.channels[s.channel].settings.arp(), 0, "the arpeggiator is off, so the notes play once");
        run(&mut s, "edit.undo", json!({}));
        assert_eq!((notes(&s), s.project.channels[s.channel].settings.arp()), (written.to_vec(), 1), "one undo step brings back the chord and the arpeggiator");

        // Whatever else the channel does, the written notes of a pitched channel sound as the arpeggio did
        // (to the tick: a length scaled by the channel is written in whole ticks).
        let dir = std::env::temp_dir().join(format!("loopcraft-write-arpeggio-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("heard.mid").to_str().unwrap().to_string();
        let heard = |s: &mut Session| {
            run(s, "file.exportMidi", json!({"path": path, "what": "pattern", "expand": true}));
            std::fs::read(&path).unwrap()
        };
        // A swung chord on an off-beat sixteenth swings its whole arpeggio: the written notes start where it played.
        let swung = [(24, 96, 60), (24, 96, 64), (24, 96, 67)];
        for (score, settings, swing) in [
            (&written[..], json!({"arp": "down", "arp_range": 2, "arp_rate": "1/2 step", "arp_repeat": 2}), 0.0),
            (&written[..], json!({"arp": "random", "gate": 0.5, "echoes": 2, "coarse": 5}), 0.0),
            (&written[..], json!({"arp": "up-down", "gate": 2, "arp_gate": 0.5}), 0.0),
            (&swung[..], json!({"arp": "up", "arp_rate": "1/2 step"}), 1.0),
        ] {
            let mut s = pitched(score, settings.clone());
            s.edit().swing = swing;
            let before = heard(&mut s);
            run(&mut s, "pianoRoll.writeArpeggio", json!({}));
            assert_eq!(heard(&mut s), before, "{settings}");
            if swing > 0.0 {
                assert_eq!(notes(&s)[..3], [(32, 10, 60), (44, 10, 64), (56, 10, 67)], "written where they played");
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();

        // A two-bar chord whose arpeggio rings for one bar: the pattern still loops over both.
        let long = [(0, 768, 60), (0, 768, 64), (0, 768, 67)];
        let mut s = pitched(&long, json!({"arp": "up", "gate": 0.5, "arp_gate": 0.5}));
        assert_eq!(s.project.pattern_len(s.pattern), 768);
        // (A playlist clip of the whole pattern plays the chord and every step alike.)
        run(&mut s, "playlist.addClip", json!({"start": 0}));
        run(&mut s, "pianoRoll.writeArpeggio", json!({}));
        assert_eq!((notes(&s).len(), s.project.pattern_len(s.pattern), s.project.patterns[s.pattern].bars), (16, 768, 2));
        run(&mut s, "edit.undo", json!({}));
        let p = &s.project;
        assert_eq!((notes(&s), p.patterns[s.pattern].bars, p.channels[s.channel].settings.arp()), (long.to_vec(), 0, 1));
    }

    /// A session whose selected channel is a pluck that holds `notes` as (start, len, key), with these channel settings.
    fn pitched(notes: &[(u32, u32, u8)], settings: Value) -> Session {
        let mut s = Session::default();
        run(&mut s, "channel.add", json!({"kind": "pluck"}));
        for (start, len, key) in notes {
            run(&mut s, "note.add", json!({"start": start, "len": len, "key": key}));
        }
        run(&mut s, "channel.settings", settings);
        s
    }

    fn render_arpeggio(s: &Session, mode: loopcraft_audio::PlayMode, block_frames: usize) -> Vec<f32> {
        render_arpeggio_at(s, mode, block_frames, 24576.0, 40 * 128)
    }

    fn render_arpeggio_at(s: &Session, mode: loopcraft_audio::PlayMode, block_frames: usize, rate: f32, frames: usize) -> Vec<f32> {
        let mut renderer = loopcraft_audio::Renderer::new(s.project.clone(), s.bank(), rate);
        renderer.mode = mode;
        renderer.looping = false;
        renderer.play();
        let mut samples = vec![0.0; frames * 2];
        for block in samples.chunks_mut(block_frames * 2) {
            renderer.render(block);
        }
        samples
    }

    fn set_choking_pads(s: &mut Session) {
        let mut kit = loopcraft_project::Plugin::new(PluginKind::DrumPads);
        for (key, name, level) in [(64, "low", -0.25), (72, "high", 0.25)] {
            let pad = drum_pads::pad_of(key).unwrap();
            assert!(kit.set_pad(pad, name));
            assert!(kit.set(pad * drum_pads::STRIDE + drum_pads::CHOKE, 1.0));
            s.add_sample(name, loopcraft_dsp::AudioBuffer { sample_rate: 24576, channels: vec![vec![level; 4096]] });
        }
        let ch = s.channel;
        s.edit().channels[ch].plugin = kit;
    }

    #[test]
    fn write_arpeggio_preserves_the_voice_shared_by_overlapping_clips() {
        let mut s = pitched(&[(0, 48, 60), (0, 48, 64), (0, 48, 67)], json!({"max_voices": 1, "arp": "up", "arp_gate": 1}));
        s.edit().tempo = 120.0;
        s.with_renderer(|r| r.set_sample_rate(24576.0));
        run(&mut s, "playlist.addClip", json!({"start": 24, "track": 1}));
        run(&mut s, "playlist.addClip", json!({"start": 0, "track": 0}));
        let render = |s: &Session| render_arpeggio(s, loopcraft_audio::PlayMode::Song, 128);
        let before = render(&s);
        assert!(before[24 * 256..].iter().any(|x| x.abs() > 0.001));
        let project = s.project.clone();
        assert!(matches!(s.execute("pianoRoll.writeArpeggio", &json!({})), Err(Error::BadParam(_))));
        assert_eq!(*s.project, *project);
        assert_eq!(render(&s), before);

        // The clips still overlap when the later one starts a tick later, but their attacks are distinct.
        run(&mut s, "playlist.setClip", json!({"clip": 0, "start": 25}));
        let before = render(&s);
        run(&mut s, "pianoRoll.writeArpeggio", json!({}));
        assert_eq!(render(&s), before);
    }

    #[test]
    fn write_arpeggio_bounds_overlapping_clips_with_max_poly() {
        let mut s = pitched(&[(0, 768, 60), (0, 768, 64)], json!({"arp": "up", "max_voices": 1}));
        run(&mut s, "playlist.addClip", json!({"start": 0}));
        let clip = s.project.clips[0].clone();
        s.edit().clips.extend(std::iter::repeat_n(clip, 999));
        let project = s.project.clone();
        assert!(matches!(s.execute("pianoRoll.writeArpeggio", &json!({})), Err(Error::BadParam(msg)) if msg.contains("overlapping clip validation exceeds")));
        assert_eq!(*s.project, *project);
    }

    #[test]
    fn write_arpeggio_preserves_the_fresh_attack_in_an_adjacent_clip() {
        let mut s = pitched(&[(0, 26, 60), (0, 26, 64), (0, 26, 67)], json!({"arp": "up", "arp_gate": 1, "gate": 1.3, "mono": 1, "porta": 50}));
        s.edit().tempo = 120.0;
        s.with_renderer(|r| r.set_sample_rate(24576.0));
        for start in [0, 34] {
            run(&mut s, "playlist.addClip", json!({"start": start, "len": 34}));
        }
        let render = |s: &Session| render_arpeggio(s, loopcraft_audio::PlayMode::Song, 128);
        // The E ends at 33.8 ticks. Its rounded written gate would hold it until 34.4,
        // turning the second clip's fresh C into a glide, even across a short clip gap.
        for len in [34, 33] {
            run(&mut s, "playlist.setClip", json!({"clip": 0, "len": len}));
            let before = render(&s);
            assert!(before[34 * 256..].iter().any(|x| x.abs() > 0.001));
            let project = s.project.clone();
            assert!(matches!(s.execute("pianoRoll.writeArpeggio", &json!({})), Err(Error::BadParam(_))));
            assert_eq!(*s.project, *project);
            assert_eq!(render(&s), before);
        }
        run(&mut s, "playlist.setClip", json!({"clip": 1, "start": 35}));
        run(&mut s, "pianoRoll.writeArpeggio", json!({}));
    }

    #[test]
    fn write_arpeggio_preserves_a_fresh_attack_on_a_fractional_frame() {
        let mut s = pitched(&[(0, 31, 60), (0, 31, 64), (0, 31, 67)], json!({"arp": "up", "arp_gate": 0.98, "gate": 1.25, "mono": 1, "porta": 50}));
        s.edit().tempo = 120.0;
        s.with_renderer(|r| r.set_sample_rate(44100.0));
        for start in [0, 39] {
            run(&mut s, "playlist.addClip", json!({"start": start, "len": 39}));
        }
        let render = |s: &Session| render_arpeggio_at(s, loopcraft_audio::PlayMode::Song, 128, 44100.0, 11025);
        let project = s.project.clone();
        let before = render(&s);
        assert!(before[8957 * 2..].iter().any(|x| x.abs() > 0.001));
        assert!(matches!(s.execute("pianoRoll.writeArpeggio", &json!({})), Err(Error::BadParam(_))));
        assert_eq!(*s.project, *project);
        assert_eq!(render(&s), before);
    }

    #[test]
    fn write_arpeggio_preserves_a_fresh_attack_inside_a_block() {
        let s = pitched(&[(0, 96, 60), (0, 96, 64), (0, 96, 67)], json!({"arp": "up", "arp_gate": 1, "mono": 1, "porta": 50}));
        // The generated E starts at frame 6000. Scheduling its written tick inside
        // the block starting at 5888 truncates its offset to 111 frames.
        assert_pattern_write_refused(s, 6000);
    }

    #[test]
    fn write_arpeggio_preserves_the_voice_at_a_coincident_attack() {
        let s = pitched(&[(0, 96, 60), (0, 96, 64), (0, 96, 67), (24, 24, 72)], json!({"arp": "up", "arp_gate": 0.5, "max_voices": 1}));
        // The generated E steals note 72 one frame after it starts. Writing the E
        // would queue both at frame 5999, where note 72 would steal the E instead.
        assert_pattern_write_refused(s, 6000);
    }

    fn cut_peer() -> Session {
        let mut s = pitched(&[(0, 96, 60), (0, 96, 64), (0, 96, 67)], json!({"arp": "up", "arp_gate": 0.5, "cut": 1}));
        let arp = s.channel;
        run(&mut s, "channel.add", json!({"kind": "pluck"}));
        run(&mut s, "channel.settings", json!({"cut_by": 1}));
        run(&mut s, "note.add", json!({"key": 72, "start": 24, "len": 96}));
        run(&mut s, "channel.select", json!({"channel": arp}));
        s
    }

    #[test]
    fn write_arpeggio_preserves_cuts_between_channels() {
        // E cuts the second Pluck one frame after it starts. Simultaneous attacks would let it ring.
        assert_pattern_write_refused(cut_peer(), 6000);
    }

    #[test]
    fn write_arpeggio_ignores_a_muted_cut_group_peer() {
        let mut s = cut_peer();
        let arp = s.channel;
        let peer = arp + 1;
        s.edit().channels[peer].muted = true;
        s.edit().tempo = 120.0;
        s.with_renderer(|r| r.set_sample_rate(48000.0));
        run(&mut s, "pianoRoll.writeArpeggio", json!({"channel": arp}));
        run(&mut s, "edit.undo", json!({}));
        s.edit().channels[arp].solo = true;
        s.edit().channels[peer].solo = true;
        assert_pattern_write_refused(s, 6000);
    }

    #[test]
    fn write_arpeggio_preserves_cuts_with_automated_peer_shift() {
        let mut s = cut_peer();
        let peer = s.channel + 1;
        let id = s.project.channels[peer].id;
        s.edit().tempo = 120.0;
        s.with_renderer(|r| r.set_sample_rate(48000.0));
        run(&mut s, "channel.settings", json!({"channel": peer, "offset": 100}));
        run(&mut s, "playlist.addClip", json!({"start": 0}));
        run(&mut s, "automation.add", json!({"target": {"type": "channel-setting", "channel": id, "setting": "offset"}, "points": [[0, 0.5]], "place": true}));
        let project = s.project.clone();
        let render = |s: &Session| render_arpeggio_at(s, loopcraft_audio::PlayMode::Song, 128, 48000.0, 7024);
        let before = render(&s);
        assert!(before[6000 * 2..].iter().any(|x| x.abs() > 0.001));
        assert!(matches!(s.execute("pianoRoll.writeArpeggio", &json!({})), Err(Error::BadParam(_))));
        assert_eq!(*s.project, *project);
        assert_eq!(render(&s), before);
    }

    #[test]
    fn write_arpeggio_preserves_cuts_with_controller_driven_peer_shift() {
        use loopcraft_project::peak_controller as pk;
        let mut s = cut_peer();
        let peer = s.channel + 1;
        let id = s.project.channels[peer].id;
        run(&mut s, "channel.settings", json!({"channel": peer, "offset": 100}));
        run(&mut s, "mixer.addEffect", json!({"insert": 1, "kind": "peak-controller"}));
        let slot = s.project.mixer[1].effects.len() - 1;
        for (param, value) in [(pk::BASE, 0.5), (pk::AMOUNT, 0.0)] {
            s.edit().mixer[1].effects[slot].plugin.set(param, value);
        }
        run(&mut s, "mixer.linkEffect", json!({"insert": 1, "slot": slot, "target": {"type": "channel-setting", "channel": id, "setting": "offset"}}));
        assert_pattern_write_refused(s, 6000);
    }

    #[test]
    fn write_arpeggio_bounds_repeated_placement_cut_checks() {
        let mut s = pitched(&[(0, 768, 60), (0, 768, 64)], json!({"arp": "up", "cut": 1, "cut_by": 1}));
        run(&mut s, "playlist.addClip", json!({"start": 0}));
        let clip = s.project.clips[0].clone();
        s.edit().clips.extend((1..1000).map(|i| loopcraft_project::Clip { start: i * 768, ..clip.clone() }));
        let project = s.project.clone();
        assert!(matches!(s.execute("pianoRoll.writeArpeggio", &json!({})), Err(Error::BadParam(msg)) if msg.contains("cut validation exceeds")));
        assert_eq!(*s.project, *project);
    }

    #[test]
    fn write_arpeggio_preserves_drum_machine_hat_chokes() {
        let mut s = pitched(&[(0, 96, 60), (0, 96, 62), (0, 96, 64), (24, 24, 63)], json!({"arp": "up"}));
        let ch = s.channel;
        s.edit().channels[ch].plugin = loopcraft_project::Plugin::new(PluginKind::DrumMachine);
        assert_pattern_write_refused(s, 6000);
    }

    #[test]
    fn write_arpeggio_preserves_a_channel_cutting_itself() {
        let s = pitched(&[(0, 96, 60), (0, 96, 64), (0, 96, 67), (24, 12, 72)], json!({"arp": "up", "arp_gate": 0.5, "cut": 1, "cut_by": 1}));
        // E cuts the tick-24 note one frame after it starts. Simultaneous attacks would let it ring.
        assert_pattern_write_refused(s, 6000);
    }

    #[test]
    fn write_arpeggio_preserves_cuts_of_audio_clips() {
        let mut s = pitched(&[(0, 96, 60), (0, 96, 64), (0, 96, 67)], json!({"arp": "up", "arp_gate": 0.5, "cut": 1, "offset": 1}));
        s.edit().tempo = 120.0;
        s.with_renderer(|r| r.set_sample_rate(48000.0));
        let arp = s.channel;
        let write = json!({"channel": arp, "pattern": s.pattern});
        run(&mut s, "playlist.addClip", json!({"start": 0}));
        s.add_sample("held", loopcraft_dsp::AudioBuffer { sample_rate: 48000, channels: vec![vec![0.25; 48000]] });
        run(&mut s, "channel.add", json!({"kind": "sampler"}));
        run(&mut s, "channel.settings", json!({"cut_by": 1}));
        let sampler = s.channel;
        s.edit().channels[sampler].plugin.sample = "held".into();
        let source = ClipSource::Audio { channel: s.project.channels[sampler].id };
        s.edit().clips.push(loopcraft_project::Clip { track: 1, start: 24, len: 96, offset: 0, source, muted: false, group: 0, audio: Default::default() });
        let render = |s: &Session| render_arpeggio_at(s, loopcraft_audio::PlayMode::Song, 128, 48000.0, 7024);
        let before = render(&s);
        assert!(before[6000 * 2..].iter().any(|x| x.abs() > 0.001));
        let project = s.project.clone();
        assert!(matches!(s.execute("pianoRoll.writeArpeggio", &write), Err(Error::BadParam(_))));
        assert_eq!(*s.project, *project);
        assert_eq!(render(&s), before);

        // A muted sampler starts no voice to cut.
        s.edit().channels[sampler].muted = true;
        run(&mut s, "pianoRoll.writeArpeggio", write.clone());
        run(&mut s, "edit.undo", json!({}));
        s.edit().channels[sampler].muted = false;
        // The sample and its release finish between the unchanged C and the first moved E.
        s.edit().channels[arp].settings.offset = 0.0;
        s.edit().clips[1].start = 4;
        s.edit().clips[1].len = 6;
        s.edit().channels[sampler].plugin.set(sampler::RELEASE, 1.0);
        let project = s.project.clone();
        assert!(matches!(s.execute("pianoRoll.writeArpeggio", &write), Err(Error::BadParam(_))));
        assert_eq!(*s.project, *project);
        s.edit().channels[sampler].plugin.set(sampler::RELEASE, 0.03);
        let between_attacks = |s: &Session| render_arpeggio_at(s, loopcraft_audio::PlayMode::Song, 128, 48000.0, 5900);
        let before = between_attacks(&s);
        s.edit().channels[sampler].muted = true;
        assert_ne!(between_attacks(&s), before);
        s.edit().channels[sampler].muted = false;
        run(&mut s, "pianoRoll.writeArpeggio", write.clone());
        assert_eq!(between_attacks(&s), before);
        run(&mut s, "edit.undo", json!({}));
        s.edit().channels[arp].settings.offset = 1.0;
        s.edit().clips[1].len = 96;
        s.edit().clips[1].start = 768;
        let tail = |s: &Session| render_arpeggio_at(s, loopcraft_audio::PlayMode::Song, 128, 48000.0, 864 * 250).split_off(768 * 250 * 2);
        let before = tail(&s);
        assert!(before[before.len() / 2..].iter().any(|x| x.abs() > 0.001));
        run(&mut s, "pianoRoll.writeArpeggio", write);
        assert_eq!(tail(&s), before);
    }

    #[test]
    fn write_arpeggio_preserves_cuts_across_pattern_clips() {
        let mut s = pitched(&[(0, 96, 60), (0, 96, 64), (0, 96, 67)], json!({"arp": "up", "arp_gate": 0.5, "cut": 1}));
        s.edit().tempo = 120.0;
        s.with_renderer(|r| r.set_sample_rate(48000.0));
        let write = json!({"channel": s.channel, "pattern": s.pattern});
        run(&mut s, "playlist.addClip", json!({"start": 0}));
        run(&mut s, "pattern.add", json!({}));
        run(&mut s, "channel.add", json!({"kind": "pluck"}));
        run(&mut s, "channel.settings", json!({"cut_by": 1}));
        run(&mut s, "note.add", json!({"key": 72, "start": 0, "len": 96}));
        run(&mut s, "playlist.addClip", json!({"start": 24, "track": 1}));
        let render = |s: &Session| render_arpeggio_at(s, loopcraft_audio::PlayMode::Song, 128, 48000.0, 7024);
        for (offset, resume) in [(0, false), (12, true)] {
            s.edit().clips[1].offset = offset;
            s.edit().play_cut_notes = resume;
            let before = render(&s);
            assert!(before[6000 * 2..].iter().any(|x| x.abs() > 0.001));
            let project = s.project.clone();
            assert!(matches!(s.execute("pianoRoll.writeArpeggio", &write), Err(Error::BadParam(_))));
            assert_eq!(*s.project, *project);
            assert_eq!(render(&s), before);
        }

        // One tick earlier, the second Pluck is already sounding in either schedule.
        run(&mut s, "playlist.setClip", json!({"clip": 1, "start": 23}));
        run(&mut s, "pianoRoll.writeArpeggio", write);
    }

    #[test]
    fn write_arpeggio_preserves_held_voices_at_the_polyphony_limit() {
        let s =
            pitched(&[(0, 10, 60), (0, 10, 64), (0, 10, 67), (20, 6, 55), (33, 6, 72)], json!({"arp": "up", "arp_gate": 0.8, "gate": 3.2, "max_voices": 2}));
        // The E releases at tick 32. Rounding its gate would steal G3 at tick 33.
        assert_pattern_write_refused(s, 8250);
    }

    fn assert_pattern_write_refused(mut s: Session, attack_frame: usize) {
        s.edit().tempo = 120.0;
        s.with_renderer(|r| r.set_sample_rate(48000.0));
        let mode = loopcraft_audio::PlayMode::Pattern(s.pattern);
        let render = |s: &Session| render_arpeggio_at(s, mode, 128, 48000.0, attack_frame + 1024);
        let before = render(&s);
        assert!(before[attack_frame * 2..].iter().any(|x| x.abs() > 0.001));
        let project = s.project.clone();
        assert!(matches!(s.execute("pianoRoll.writeArpeggio", &json!({})), Err(Error::BadParam(_))));
        assert_eq!(*s.project, *project);
        assert_eq!(render(&s), before);
    }

    #[test]
    fn write_arpeggio_preserves_the_voice_bent_by_a_slide() {
        let mut s = pitched(&[(0, 10, 60), (0, 10, 64), (0, 10, 67)], json!({"arp": "up", "arp_gate": 0.99, "gate": 3.2}));
        s.edit().tempo = 120.0;
        let mode = loopcraft_audio::PlayMode::Pattern(s.pattern);
        let without_slide = render_arpeggio(&s, mode, 128);
        run(&mut s, "note.add", json!({"start": 23, "len": 1, "key": 72, "slide": true}));
        let project = s.project.clone();
        let before = render_arpeggio(&s, mode, 128);
        assert!(before[23 * 256..] != without_slide[23 * 256..], "the original C bends at tick 23");
        assert!(matches!(s.execute("pianoRoll.writeArpeggio", &json!({})), Err(Error::BadParam(_))));
        assert_eq!(*s.project, *project);
        assert_eq!(render_arpeggio(&s, mode, 128), before);

        // Both versions still hold C at tick 20.
        run(&mut s, "edit.undo", json!({}));
        run(&mut s, "note.add", json!({"start": 20, "len": 1, "key": 72, "slide": true}));
        run(&mut s, "pianoRoll.writeArpeggio", json!({}));
    }

    #[test]
    fn write_arpeggio_preserves_pad_order_within_a_block() {
        let mut s = pitched(&[(6, 6, 72), (0, 12, 60), (0, 12, 64), (0, 12, 67)], json!({"arp": "up", "arp_rate": "1/4 step", "arp_gate": 1}));
        s.edit().tempo = 120.0;
        set_choking_pads(&mut s);
        let mode = loopcraft_audio::PlayMode::Pattern(s.pattern);
        let before = render_arpeggio(&s, mode, 1024);
        assert!(before[9 * 256] < -0.001, "pad 64 rings after choking pad 72");
        let project = s.project.clone();
        assert!(matches!(s.execute("pianoRoll.writeArpeggio", &json!({})), Err(Error::BadParam(_))));
        assert_eq!(*s.project, *project);
        assert_eq!(render_arpeggio(&s, mode, 1024), before);
    }

    #[test]
    fn write_arpeggio_preserves_coincident_attacks_and_delayed_clip_tails() {
        use loopcraft_audio::PlayMode;
        // At 120 BPM each block covers one tick.
        let render = |s: &Session, mode| render_arpeggio(s, mode, 128);
        let mut s =
            pitched(&[(24, 6, 72), (26, 12, 60), (26, 12, 64), (26, 12, 67)], json!({"max_voices": 1, "arp": "up", "arp_rate": "1/4 step", "arp_gate": 1}));
        s.edit().tempo = 120.0;
        s.edit().swing = 1.0;
        let mode = PlayMode::Pattern(s.pattern);
        let before = render(&s, mode);
        assert!(before[32 * 256..].iter().any(|x| x.abs() > 0.001));
        let project = s.project.clone();
        assert!(matches!(s.execute("pianoRoll.writeArpeggio", &json!({})), Err(Error::BadParam(_))));
        assert_eq!(*s.project, *project);
        assert_eq!(render(&s, mode)[32 * 256..], before[32 * 256..], "the pitch left on the only voice");

        run(&mut s, "channel.settings", json!({"max_voices": 0}));
        set_choking_pads(&mut s);
        let before = render(&s, mode);
        assert!(before[35 * 256] > 0.001, "pad 72 rings after choking pad 64");
        let project = s.project.clone();
        assert!(matches!(s.execute("pianoRoll.writeArpeggio", &json!({})), Err(Error::BadParam(_))));
        assert_eq!(*s.project, *project);
        assert_eq!(render(&s, mode), before);
        run(&mut s, "pads.set", json!({"pad": 12, "choke": 2}));
        let before = render(&s, mode);
        run(&mut s, "pianoRoll.writeArpeggio", json!({}));
        assert_eq!(render(&s, mode), before, "independent choke groups");

        let mut s = pitched(&[(0, 12, 60), (0, 12, 64), (0, 12, 67)], json!({"arp": "up", "arp_rate": "1/4 step", "arp_gate": 1, "offset": 50}));
        s.edit().tempo = 120.0;
        run(&mut s, "playlist.addClip", json!({"start": 0, "len": 6}));
        assert!(matches!(s.execute("pianoRoll.writeArpeggio", &json!({})), Err(Error::BadParam(_))));
        run(&mut s, "playlist.setClip", json!({"clip": 0, "len": 12}));
        let before = render(&s, PlayMode::Song);
        assert!(before[16 * 256..].iter().any(|x| x.abs() > 0.001));
        run(&mut s, "pianoRoll.writeArpeggio", json!({}));
        assert_eq!(notes(&s), [(0, 6, 60), (6, 6, 64)]);
        assert_eq!(render(&s, PlayMode::Song), before);
    }

    #[test]
    fn write_arpeggio_changes_nothing_it_cannot_write_as_it_plays() {
        let triad = [(0, 96, 60), (0, 96, 64), (0, 96, 67)];
        let refused = |s: &mut Session, why: &str| {
            let (before, steps) = (s.project.clone(), s.undo.len());
            assert!(matches!(s.execute("pianoRoll.writeArpeggio", &json!({})), Err(Error::BadParam(_))), "{why}");
            assert!(*s.project == *before && s.undo.len() == steps, "{why}: nothing changes");
        };
        refused(&mut pitched(&triad, json!({"arp": "up", "key_high": 64})), "the arpeggio plays the top key a written note could not");
        let mut s = pitched(&triad, json!({"arp": "up"}));
        let arp = s.channel;
        run(&mut s, "channel.layer", json!({"channel": arp, "children": [0]}));
        refused(&mut s, "a layer is given the held chord, not each step");
        refused(&mut pitched(&[(0, 192, 60), (0, 192, 64), (0, 192, 67)], json!({"arp": "up", "echoes": 16})), "one note makes so many echoes at most");
        // Each 23.76-tick step ends before the next; written as 10 ticks scaled by 2.5 it would still sound,
        // and a mono channel with portamento would glide into the next step instead of striking it.
        let held = |porta: f32| pitched(&triad, json!({"arp": "up", "arp_gate": 0.99, "gate": 2.5, "mono": 1, "porta": porta}));
        refused(&mut held(50.0), "a rounded step would glide into the next");
        run(&mut held(0.0), "pianoRoll.writeArpeggio", json!({}));
        // A step draws its randomness from its chord's note, a written note from its own start.
        let instrument = |kind, set: &[(usize, f32)]| {
            let mut s = pitched(&triad, json!({"arp": "up"}));
            let c = s.channel;
            let mut plugin = loopcraft_project::Plugin::new(kind);
            for &(i, v) in set {
                plugin.set(i, v);
            }
            s.edit().channels[c].plugin = plugin;
            s
        };
        use loopcraft_project::{PluginKind as K, sampler as sm};
        refused(&mut instrument(K::Sampler, &[(sm::RANDOM_START, 0.5)]), "a sampler's random start");
        refused(&mut instrument(K::Sampler, &[(sm::LFO_SHAPE, 4.0), (sm::LFO_PITCH, 1.0)]), "a sampler's random LFO");
        refused(&mut instrument(K::Granular, &[]), "the Granular's grains");
        let mut s = instrument(K::Sampler, &[]);
        let id = s.project.channels[s.channel].id;
        s.edit().automation.push(loopcraft_project::AutomationClip { target: Driven::ChannelParam { channel: id, param: sm::DETUNE }, ..Default::default() });
        refused(&mut s, "a sampler's automated detune");
        run(&mut instrument(K::Sampler, &[(sm::LFO_SHAPE, 4.0), (sm::LFO_RUN, 1.0)]), "pianoRoll.writeArpeggio", json!({}));
        let mut s = pitched(&triad, json!({"arp": "up"}));
        s.edit().swing = 1.0;
        refused(&mut s, "a written step on an off-beat sixteenth would be swung");
        // A parent channel's notes play the child's arpeggio too: it would lose it.
        let mut s = pitched(&triad, json!({"arp": "up"}));
        let child = s.channel;
        run(&mut s, "channel.layer", json!({"channel": 0, "children": [child]}));
        refused(&mut s, "a parent layer");
        // Automated settings play the arpeggio differently in the song than the stored ones write it.
        let mut s = pitched(&triad, json!({"arp": "up"}));
        let id = s.project.channels[s.channel].id;
        run(&mut s, "playlist.addClip", json!({"start": 0}));
        run(&mut s, "automation.add", json!({"target": {"type": "channel-setting", "channel": id, "setting": "gate"}, "place": true}));
        refused(&mut s, "automated Length");
        // Both attacks sound past the trim. The original chord schedules both at tick 0,
        // but the second written step reads Fine at tick 6.
        let mut s = pitched(&[(0, 12, 60), (0, 12, 64), (0, 12, 67)], json!({"arp": "up", "arp_rate": "1/4 step", "offset": 100}));
        s.edit().tempo = 120.0;
        let id = s.project.channels[s.channel].id;
        run(&mut s, "transport.mode", json!({"mode": "song"}));
        run(&mut s, "playlist.addClip", json!({"start": 0, "len": 9}));
        let fine = json!({"target": {"type": "channel-setting", "channel": id, "setting": "fine"}, "points": [[0, 1.0]], "place": true});
        let curve = run(&mut s, "automation.add", fine)["clip"].as_u64().unwrap() as usize;
        run(&mut s, "playlist.setClip", json!({"clip": curve, "start": 3, "len": 48}));
        refused(&mut s, "Fine changes between the placement ticks of delayed steps");
        run(&mut s, "playlist.setClip", json!({"clip": curve, "start": 7}));
        run(&mut s, "pianoRoll.writeArpeggio", json!({}));
        let mut s = pitched(&triad, json!({"arp": "up", "offset": 100}));
        s.edit().tempo = 120.0;
        let id = s.project.channels[s.channel].id;
        run(&mut s, "playlist.addClip", json!({"start": 0}));
        let shift = run(
            &mut s,
            "automation.add",
            json!({
                "target": {"type": "channel-setting", "channel": id, "setting": "offset"}, "points": [[0, 0.5]], "place": true
            }),
        )["clip"]
            .as_u64()
            .unwrap() as usize;
        s.edit().clips[shift].len = 12;
        refused(&mut s, "automation moves the chord inside the shift clip");
        // The trimmed clip skips the chord, but automated Shift ms would move the last written step into it.
        let mut s = pitched(&triad, json!({"arp": "up"}));
        s.edit().tempo = 120.0;
        let id = s.project.channels[s.channel].id;
        run(&mut s, "playlist.addClip", json!({"start": 0}));
        run(&mut s, "playlist.setClip", json!({"clip": 0, "offset": 84, "len": 96}));
        let shift = run(
            &mut s,
            "automation.add",
            json!({"target": {"type": "channel-setting", "channel": id, "setting": "offset"}, "points": [[0, 1.0]], "place": true}),
        )["clip"]
            .as_u64()
            .unwrap() as usize;
        s.edit().clips[shift].len = 12;
        refused(&mut s, "automation shifts a written step into the trimmed clip");
        // Tempo and Shift ms curves together move the last written step into the trimmed clip; neither does alone.
        let mut s = pitched(&triad, json!({"arp": "up"}));
        s.edit().tempo = 120.0;
        let id = s.project.channels[s.channel].id;
        run(&mut s, "playlist.addClip", json!({"start": 0}));
        run(&mut s, "playlist.setClip", json!({"clip": 0, "offset": 104, "len": 96}));
        for target in [json!({"type": "tempo"}), json!({"type": "channel-setting", "channel": id, "setting": "offset"})] {
            let curve = run(&mut s, "automation.add", json!({"target": target, "points": [[0, 1.0]], "place": true}))["clip"].as_u64().unwrap() as usize;
            s.edit().clips[curve].len = 12;
        }
        refused(&mut s, "tempo and Shift ms automated together");
        // Automated Length resumes the chord a trimmed clip cuts, which the shorter written steps would not.
        let mut s = pitched(&triad, json!({"arp": "up"}));
        let id = s.project.channels[s.channel].id;
        run(&mut s, "playlist.addClip", json!({"start": 0}));
        run(&mut s, "playlist.setClip", json!({"clip": 0, "offset": 120, "len": 96}));
        run(&mut s, "options.playCutNotes", json!({"on": true}));
        let length = json!({"target": {"type": "channel-setting", "channel": id, "setting": "gate"}, "points": [[0, 0.5]], "place": true});
        let curve = run(&mut s, "automation.add", length)["clip"].as_u64().unwrap() as usize;
        s.edit().clips[curve].len = 12;
        refused(&mut s, "automated Length resumes the cut chord");
        // The 192-tick stretched chord reaches the trim only with the extra shift (19.2 ticks) or swing (8 ticks).
        for (timing, start, trim, after) in [("offset", 0, 200, 212), ("swing", 24, 220, 224)] {
            // A timing curve touching the end of Length, or outside the pattern clip, cannot extend its chord.
            for (offset, timing_at, safe) in [(trim, 0, false), (after, 0, true), (trim, 12, true), (trim, 384, true)] {
                let mut s = pitched(&[(start, 48, 60), (start, 48, 64), (start, 48, 67)], json!({"arp": "up", "swing": 0}));
                s.edit().tempo = 120.0;
                s.edit().swing = 1.0;
                let id = s.project.channels[s.channel].id;
                run(&mut s, "playlist.addClip", json!({"start": 0}));
                run(&mut s, "playlist.setClip", json!({"clip": 0, "offset": offset, "len": 96}));
                run(&mut s, "options.playCutNotes", json!({"on": true}));
                for (setting, at) in [("gate", 0), (timing, timing_at)] {
                    let curve = run(
                        &mut s,
                        "automation.add",
                        json!({"target": {"type": "channel-setting", "channel": id, "setting": setting}, "points": [[0, 1.0]], "place": true}),
                    )["clip"]
                        .as_u64()
                        .unwrap() as usize;
                    run(&mut s, "playlist.setClip", json!({"clip": curve, "start": at, "len": 12}));
                }
                if safe {
                    run(&mut s, "pianoRoll.writeArpeggio", json!({}));
                } else {
                    refused(&mut s, timing);
                }
            }
        }
        // Automation ending at the clip's start still plays in the audio block that crosses it.
        let mut s = pitched(&[(24, 48, 60), (24, 48, 64), (24, 48, 67)], json!({"arp": "up", "swing": 0}));
        s.edit().tempo = 120.0;
        s.edit().swing = 1.0;
        let id = s.project.channels[s.channel].id;
        run(&mut s, "playlist.addClip", json!({"start": 12}));
        run(&mut s, "playlist.setClip", json!({"clip": 0, "offset": 220, "len": 96}));
        run(&mut s, "options.playCutNotes", json!({"on": true}));
        for (setting, len) in [("gate", 24), ("swing", 12)] {
            let curve = json!({"target": {"type": "channel-setting", "channel": id, "setting": setting}, "points": [[0, 1.0]], "place": true});
            let curve = run(&mut s, "automation.add", curve)["clip"].as_u64().unwrap() as usize;
            run(&mut s, "playlist.setClip", json!({"clip": curve, "start": 0, "len": len}));
        }
        refused(&mut s, "Length and Swing Mix read by the block that crosses the clip's start");
        // Without project swing, a Swing Mix curve just before the clip moves nothing.
        let mut s = pitched(&triad, json!({"arp": "up"}));
        s.edit().swing = 0.0;
        let id = s.project.channels[s.channel].id;
        run(&mut s, "playlist.addClip", json!({"start": 192}));
        let curve = json!({"target": {"type": "channel-setting", "channel": id, "setting": "swing"}, "points": [[0, 1.0]], "place": true});
        let curve = run(&mut s, "automation.add", curve)["clip"].as_u64().unwrap() as usize;
        run(&mut s, "playlist.setClip", json!({"clip": curve, "start": 0, "len": 96}));
        run(&mut s, "pianoRoll.writeArpeggio", json!({}));
        // A Skip marker passes over the chord, but not the steps after the next marker.
        let mut s = pitched(&[(24, 96, 60), (24, 96, 64), (24, 96, 67)], json!({"arp": "up"}));
        run(&mut s, "playlist.addClip", json!({"start": 0}));
        for (tick, kind) in [(12, MarkerKind::Skip), (48, MarkerKind::Plain)] {
            s.edit().markers.push(loopcraft_project::Marker { tick, kind, ..Default::default() });
        }
        refused(&mut s, "a Skip marker skips the chord but not its written steps");
        // The song loop plays past End, where the Skip still acts.
        let mut s = pitched(&[(48, 96, 60), (48, 96, 64), (48, 96, 67)], json!({"arp": "up"}));
        run(&mut s, "playlist.addClip", json!({"start": 0}));
        for (tick, kind) in [(12, MarkerKind::End), (24, MarkerKind::Skip), (72, MarkerKind::Plain)] {
            s.edit().markers.push(loopcraft_project::Marker { tick, kind, ..Default::default() });
        }
        s.loop_range = Some((0, 192));
        refused(&mut s, "a Skip in the song loop past End skips the chord but not its written steps");
        // Playback has scheduled the steps of the chord it started.
        let mut s = pitched(&triad, json!({"arp": "up"}));
        s.with_renderer(|r| r.playing = true);
        refused(&mut s, "playing");
        s.with_renderer(|r| r.playing = false);
        run(&mut s, "pianoRoll.writeArpeggio", json!({}));
        // A Peak Controller drives Length in pattern mode too, with no curve to show it.
        let mut s = pitched(&triad, json!({"arp": "up"}));
        let id = s.project.channels[s.channel].id;
        run(&mut s, "mixer.addEffect", json!({"insert": 1, "kind": "peak-controller"}));
        let slot = s.project.mixer[1].effects.len() - 1;
        run(&mut s, "mixer.linkEffect", json!({"insert": 1, "slot": slot, "target": {"type": "channel-setting", "channel": id, "setting": "gate"}}));
        refused(&mut s, "a controller-driven Length");
        // A chord the key range leaves silent has no arpeggio to write.
        refused(&mut pitched(&triad, json!({"arp": "up", "key_low": 72, "key_high": 84})), "a silent chord");
        // A clip that starts inside the arpeggio skips its chord but would play its later steps.
        let mut s = pitched(&triad, json!({"arp": "up"}));
        run(&mut s, "playlist.addClip", json!({"start": 0}));
        run(&mut s, "playlist.setClip", json!({"clip": 0, "offset": 24, "len": 360}));
        refused(&mut s, "a trimmed clip");
        s.edit().clips[0].offset = 92;
        run(&mut s, "options.playCutNotes", json!({"on": true}));
        refused(&mut s, "the clip resumes four ticks of the chord after the last written step ends");
        run(&mut s, "options.playCutNotes", json!({"on": false}));
        run(&mut s, "pianoRoll.writeArpeggio", json!({}));
        // Shifted 50 ms late, the last step would start after a Stop at the end of the clip.
        let mut s = pitched(&triad, json!({"arp": "up", "offset": 50}));
        s.edit().tempo = 120.0;
        run(&mut s, "playlist.addClip", json!({"start": 0}));
        run(&mut s, "playlist.setClip", json!({"clip": 0, "len": 76}));
        run(&mut s, "marker.add", json!({"tick": 76, "kind": "stop"}));
        refused(&mut s, "a shifted step past Stop");
        let mut s = pitched(&[(84, 96, 60), (84, 96, 64), (84, 96, 67)], json!({"arp": "up", "offset": 100}));
        s.edit().tempo = 120.0;
        run(&mut s, "transport.mode", json!({"mode": "song"}));
        run(&mut s, "playlist.addClip", json!({"start": 0, "len": 96}));
        refused(&mut s, "only the delayed chord's first written step belongs to the clip");
        run(&mut s, "playlist.setClip", json!({"clip": 0, "len": 92}));
        refused(&mut s, "the chord still belongs to the clip when all attacks fall outside at both speeds");
        run(&mut s, "playlist.setClip", json!({"clip": 0, "len": 192}));
        run(&mut s, "pianoRoll.writeArpeggio", json!({}));
        let mut s = pitched(&triad, json!({"arp": "up", "offset": -100}));
        s.edit().tempo = 120.0;
        for half in [true, false] {
            run(&mut s, "transport.halfSpeed", json!({"on": half}));
            refused(&mut s, "a written start compensating for the clamped chord would play late at half speed");
        }
        // The same chord in another pattern would lose its arpeggio.
        let mut s = pitched(&triad, json!({"arp": "up"}));
        run(&mut s, "pattern.clone", json!({}));
        refused(&mut s, "another pattern's arpeggio");
        let id = s.project.channels[s.channel].id;
        let other = s.edit().patterns[0].notes.get_mut(&id).unwrap();
        other.extend((1..20_000).map(|i| Note { start: i * STEP, len: STEP * 128, ..Note::default() }));
        refused(&mut s, "the first chord already differs in a large imported score");
        // A tempo curve times written steps differently from an arpeggio timed from its chord.
        let mut s = pitched(&triad, json!({"arp": "up"}));
        run(&mut s, "playlist.addClip", json!({"start": 0}));
        let ramp = json!({"target": {"type": "tempo"}, "points": [[0, 0.2], [96, 0.8]], "place": true});
        let tempo = run(&mut s, "automation.add", ramp.clone())["clip"].as_u64().unwrap() as usize;
        refused(&mut s, "an automated tempo");
        // A muted tempo clip changes nothing: the arpeggio is written.
        s.edit().clips[tempo].muted = true;
        run(&mut s, "pianoRoll.writeArpeggio", json!({}));
        assert_eq!(s.project.channels[s.channel].settings.arp(), 0, "written under a muted tempo curve");
        // The alternate arrangement plays its ramp even though that track is muted in the active one.
        let mut s = pitched(&triad, json!({"arp": "up"}));
        run(&mut s, "arrangement.add", json!({}));
        run(&mut s, "playlist.addClip", json!({"start": 192}));
        let tempo = run(&mut s, "automation.add", ramp)["clip"].as_u64().unwrap() as usize;
        s.edit().clips[tempo].start = 192;
        let track = s.project.clips[tempo].track;
        run(&mut s, "arrangement.select", json!({"arrangement": 0}));
        s.edit().tracks[track].muted = true;
        refused(&mut s, "the alternate arrangement's tempo ramp");
        // At the end of the chord the ramp still overlaps the pattern clip, but only during a rest.
        s.edit().arrangements[1].clips[tempo].start += 96;
        run(&mut s, "pianoRoll.writeArpeggio", json!({}));
        // A loop of the song inside the clip never plays the chord, but would play the written steps after it.
        let mut s = pitched(&triad, json!({"arp": "up"}));
        run(&mut s, "playlist.addClip", json!({"start": 0}));
        s.loop_range = Some((24, 96));
        refused(&mut s, "a song loop inside the arpeggio");
        s.loop_range = Some((60, 70));
        refused(&mut s, "the first pass into a loop ends before the last attack");
        s.loop_range = None;
        run(&mut s, "arrangement.clone", json!({}));
        run(&mut s, "marker.add", json!({"tick": 24}));
        run(&mut s, "marker.add", json!({"tick": 96, "kind": "loop"}));
        run(&mut s, "arrangement.select", json!({"arrangement": 0}));
        refused(&mut s, "the alternate arrangement loops back into the arpeggio");
        let mut s = pitched(&[(96, 96, 60), (96, 96, 64), (96, 96, 67)], json!({"arp": "up"}));
        run(&mut s, "playlist.addClip", json!({"start": 0}));
        run(&mut s, "marker.add", json!({"tick": 96, "kind": "end"}));
        s.loop_range = Some((100, 170));
        refused(&mut s, "the song loop plays past End and repeats without the chord");
        // A note of another pattern keeps the length the arpeggio gave it, to the fraction of a tick.
        let mut s = Session::default();
        run(&mut s, "channel.add", json!({"kind": "pluck"}));
        run(&mut s, "note.add", json!({"start": 0, "len": 6, "key": 60}));
        run(&mut s, "pattern.add", json!({}));
        for (start, len, key) in triad {
            run(&mut s, "note.add", json!({"start": start, "len": len, "key": key}));
        }
        run(&mut s, "channel.settings", json!({"arp": "up", "gate": 4, "arp_gate": 0.92}));
        refused(&mut s, "another pattern's note length");
        // A chord near the end of a pattern set to one bar rings past its loop; written steps there never play.
        let mut s = pitched(&[(336, 96, 60), (336, 96, 64), (336, 96, 67)], json!({"arp": "up"}));
        let at = s.pattern;
        s.edit().patterns[at].bars = 1;
        refused(&mut s, "past the loop");
        // Nothing to write leaves the arpeggiator on for the patterns that use it.
        let mut s = pitched(&triad, json!({"arp": "up"}));
        run(&mut s, "note.mute", json!({"muted": true}));
        refused(&mut s, "only muted notes");
        run(&mut s, "pattern.add", json!({}));
        refused(&mut s, "an empty pattern");
    }

    #[test]
    fn stretch_scales_a_phrase_from_its_earliest_start_in_one_step() {
        let source = [(24, 12, 60), (72, 24, 64), (192, 24, 67)];
        let mut s = session(&source);
        let (steps, revision) = (s.history().0.len(), s.revision);
        assert_eq!(run(&mut s, "note.stretch", json!({"indexes": [1, 0], "end": 168}))["changed"], 2);
        assert_eq!(notes(&s), [(24, 24, 60), (120, 48, 64), (192, 24, 67)], "twice as long from 24; the note left out stays");
        assert_eq!((s.history().0.len() - steps, s.revision - revision), (1, 1), "one undo step, one update");
        run(&mut s, "edit.undo", json!({}));
        assert_eq!(notes(&s), source);
        // Squeezed, the phrase stops at the shortest asked for; bad ends are refused.
        run(&mut s, "note.stretch", json!({"indexes": [0, 1], "end": 0, "shortest": 24}));
        assert_eq!(notes(&s)[..2], [(24, 4, 60), (40, 8, 64)]);
        for bad in [json!({}), json!({"end": -1}), json!({"end": 96, "shortest": 0}), json!({"end": 96, "indexes": [9]})] {
            assert!(s.execute("note.stretch", &bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_squeezed_phrase_keeps_its_last_note_inside_the_target() {
        // Rounding brings both ends of the last note to 24: the boundary they share moves back a tick.
        let source = [(0, 95, 60), (95, 1, 64)];
        let mut s = session(&source);
        run(&mut s, "note.stretch", json!({"end": 24, "shortest": 24}));
        assert_eq!(notes(&s), [(0, 23, 60), (23, 1, 64)], "still adjacent, ending on 24");
        run(&mut s, "edit.undo", json!({}));
        assert_eq!(notes(&s), source);
        // Two starts a tick apart round together: the note that ends at the second still meets it.
        let source = [(0, 4, 60), (4, 92, 64), (5, 91, 67)];
        let mut s = session(&source);
        run(&mut s, "note.stretch", json!({"end": 24, "shortest": 24}));
        assert_eq!(notes(&s), [(0, 1, 60), (1, 23, 64), (1, 23, 67)]);
        run(&mut s, "edit.undo", json!({}));
        assert_eq!(notes(&s), source);
    }

    #[test]
    fn a_bar_of_the_longest_time_signature_is_a_floor_a_stretch_takes() {
        let mut s = session(&[(0, 24, 60), (24, 24, 64)]);
        run(&mut s, "pattern.timeSignature", json!({"name": "32/1"}));
        let bar = s.project.bar_ticks();
        run(&mut s, "note.stretch", json!({"end": 0, "shortest": bar}));
        assert_eq!(notes(&s), [(0, bar / 2, 60), (bar / 2, bar / 2, 64)]);
        assert!(s.execute("note.stretch", &json!({"end": 0, "shortest": bar + 1})).is_err(), "longer than the longest bar");
    }

    #[test]
    fn stretched_notes_that_met_still_meet_and_the_phrase_ends_on_the_target() {
        let note = |start, len| Note { start, len, ..Note::default() };
        let places = |notes: &[Note], end, shortest| stretched(notes, end, shortest).iter().map(|n| (n.start, n.len)).collect::<Vec<_>>();
        // 0..32 made 0..48: the shared boundary at 7 goes to 11 for both notes.
        assert_eq!(places(&[note(0, 7), note(7, 25)], 48, 24), [(0, 11), (11, 37)]);
        let phrase = [note(72, 24), note(24, 12)];
        assert_eq!(places(&phrase, 168, 24), [(120, 48), (24, 24)]);
        assert_eq!(places(&phrase, 60, 24), [(48, 12), (24, 6)]);
        // No note is shorter than a tick; one note alone is resized from its start; nothing ends past the last tick.
        assert_eq!(places(&[note(0, 96), note(95, 1)], 1, 1), [(0, 1), (0, 1)], "two notes in one tick share it");
        assert_eq!(places(&phrase[1..], 72, 24), [(24, 48)]);
        assert_eq!(places(&phrase[1..], u32::MAX, 24), [(24, loopcraft_project::MAX_TICK - 24)]);
        assert!(stretched(&[], 96, 24).is_empty());
    }

    #[test]
    fn strum_staggers_a_chord_and_keeps_its_end() {
        let mut s = session(&[(0, 96, 67), (0, 96, 60), (0, 4, 64)]);
        assert_eq!(run(&mut s, "note.strum", json!({"amount": 6}))["changed"], 2);
        assert_eq!(notes(&s), [(12, 84, 67), (0, 96, 60), (3, 1, 64)]);
        let mut s = session(&[(0, 96, 67), (0, 96, 60)]);
        run(&mut s, "note.strum", json!({"amount": -10}));
        assert_eq!(notes(&s), [(0, 96, 67), (10, 86, 60)]);
    }

    #[test]
    fn strum_alternates_chords_past_lone_notes_and_undoes() {
        let source = [(0, 96, 60), (0, 96, 64), (0, 96, 67), (96, 48, 72), (192, 96, 60), (192, 96, 64), (192, 96, 67), (384, 96, 62), (384, 96, 65)];
        let mut s = session(&source);
        assert_eq!(run(&mut s, "note.strum", json!({"amount": 6, "alternate": true}))["changed"], 5);
        // Up, the lone note stays, down, then up again.
        let strummed = [(0, 96, 60), (6, 90, 64), (12, 84, 67), (96, 48, 72), (204, 84, 60), (198, 90, 64), (192, 96, 67), (384, 96, 62), (390, 90, 65)];
        assert_eq!(notes(&s), strummed);
        run(&mut s, "edit.undo", json!({}));
        assert_eq!(notes(&s), source, "the attacks are together again");
        // A negative amount starts downwards.
        run(&mut s, "note.strum", json!({"amount": -6, "alternate": true}));
        assert_eq!(notes(&s)[..3], [(12, 84, 60), (6, 90, 64), (0, 96, 67)]);
        assert_eq!(notes(&s)[4..7], [(192, 96, 60), (198, 90, 64), (204, 84, 67)]);
    }

    #[test]
    fn randomize_is_reproducible_and_bounded() {
        let source = [(96, 24, 60), (192, 24, 62), (288, 24, 64)];
        let (mut a, mut b, mut c) = (session(&source), session(&source), session(&source));
        let p = json!({"velocity": 0.5, "timing": 10, "seed": 7});
        assert_eq!(run(&mut a, "note.randomize", p.clone())["changed"], 3);
        run(&mut b, "note.randomize", p);
        run(&mut c, "note.randomize", json!({"velocity": 0.5, "timing": 10, "seed": -8}));
        assert_eq!(a.project, b.project);
        assert_ne!(a.project, c.project);
        let id = a.project.channels[a.channel].id;
        for (n, (start, ..)) in a.project.patterns[0].notes[&id].iter().zip(source) {
            assert!(n.start.abs_diff(start) <= 10 && (0.0..=1.0).contains(&n.vel));
        }
        // No amounts: nothing moves.
        assert_eq!(run(&mut a, "note.randomize", json!({}))["changed"], 0);
    }

    #[test]
    fn rotate_wraps_round_the_score_and_back() {
        let mut s = session(&[(0, 48, 60), (336, 48, 64)]);
        run(&mut s, "note.rotate", json!({"by": 48}));
        assert_eq!(notes(&s), [(48, 48, 60), (0, 48, 64)]);
        run(&mut s, "note.rotate", json!({"by": -48}));
        assert_eq!(notes(&s), [(0, 48, 60), (336, 48, 64)]);
        // An automatic two-bar length becomes one as the last note comes round: passing the
        // answered span on keeps going round two bars, and left undoes right.
        let mut s = session(&[(0, 48, 60), (720, 48, 64)]);
        let span = run(&mut s, "note.rotate", json!({"by": 48}))["span"].clone();
        assert_eq!((notes(&s), span.clone()), (vec![(48, 48, 60), (0, 48, 64)], json!(768)));
        run(&mut s, "note.rotate", json!({"by": -48, "span": span}));
        assert_eq!(notes(&s), [(0, 48, 60), (720, 48, 64)]);
        // A set length is the span, whatever starts later (here on another channel, and on this
        // one, which stays put); only the selection moves, one undo step.
        let mut s = session(&[(0, 24, 60), (96, 24, 62), (500, 24, 64)]);
        run(&mut s, "note.add", json!({"channel": 1, "start": 1000, "key": 60}));
        run(&mut s, "pattern.length", json!({"bars": 1}));
        let undo = s.undo.len();
        let out = run(&mut s, "note.rotate", json!({"indexes": [1, 2], "by": -192}));
        assert_eq!((notes(&s), s.undo.len(), out), (vec![(0, 24, 60), (288, 24, 62), (500, 24, 64)], undo + 1, json!({"changed": 1, "span": 384})));
        assert!(s.execute("note.rotate", &json!({})).is_err() && s.execute("note.rotate", &json!({"by": 24, "indexes": [9]})).is_err());
        assert!(s.execute("note.rotate", &json!({"by": 24, "span": 0})).is_err());
    }

    #[test]
    fn flip_mirrors_in_time_and_pitch() {
        let mut s = session(&[(0, 24, 60), (48, 48, 64), (96, 24, 67)]);
        run(&mut s, "note.flip", json!({"axis": "time"}));
        assert_eq!(notes(&s), [(96, 24, 60), (24, 48, 64), (0, 24, 67)]);
        run(&mut s, "note.flip", json!({"axis": "pitch"}));
        assert_eq!(notes(&s), [(96, 24, 67), (24, 48, 63), (0, 24, 60)]);
    }

    #[test]
    fn scale_snaps_to_the_nearest_tone() {
        let mut s = session(&[(0, 24, 61), (0, 24, 64), (0, 24, 66), (0, 24, 127), (0, 24, 0)]);
        // C major: C#→C, E stays, F#→F (the lower of two equally near), 127 (G) stays.
        assert_eq!(run(&mut s, "note.scale", json!({"root": 0, "kind": "major"}))["changed"], 2);
        assert_eq!(notes(&s).iter().map(|n| n.2).collect::<Vec<_>>(), [60, 64, 65, 127, 0]);
        // D pentatonic minor (D F G A C): the bottom C stays, and nothing leaves 0..=127.
        run(&mut s, "note.scale", json!({"root": 2, "kind": "pentatonic-minor"}));
        assert_eq!(notes(&s).iter().map(|n| n.2).collect::<Vec<_>>(), [60, 65, 65, 127, 0]);
        assert!(in_scale(62, 2, SCALES[8].1) && !in_scale(61, 2, SCALES[8].1));
    }

    #[test]
    fn slice_cuts_spanning_notes_and_glue_joins_them_again() {
        let source = [(0, 96, 60), (48, 96, 64), (96, 24, 60), (200, 24, 60)];
        let mut s = session(&source);
        assert_eq!(run(&mut s, "note.slice", json!({"tick": 72}))["indexes"], json!([4, 5]));
        assert_eq!(notes(&s), [(0, 72, 60), (48, 24, 64), (96, 24, 60), (200, 24, 60), (72, 24, 60), (72, 72, 64)]);
        // On an edge or outside: nothing to cut.
        assert_eq!(run(&mut s, "note.slice", json!({"tick": 72}))["indexes"], json!([]));
        assert_eq!(run(&mut s, "note.glue", json!({}))["removed"], 3);
        assert_eq!(notes(&s), [(0, 120, 60), (48, 96, 64), (200, 24, 60)]);
    }

    /// The stored notes of the selected channel.
    fn stored(s: &Session) -> &[Note] {
        &s.project.patterns[s.pattern].notes[&s.project.channels[s.channel].id]
    }

    #[test]
    fn mute_and_slide_flip_each_note_or_set_them_all() {
        let mut s = session(&[(0, 24, 60), (24, 24, 62), (48, 24, 64)]);
        let muted = |s: &Session| stored(s).iter().map(|n| n.muted).collect::<Vec<_>>();
        assert_eq!(run(&mut s, "note.mute", json!({"indexes": [1]}))["changed"], 1);
        assert_eq!(muted(&s), [false, true, false]);
        run(&mut s, "note.mute", json!({}));
        assert_eq!(muted(&s), [true, false, true]);
        assert_eq!(run(&mut s, "note.mute", json!({"muted": true}))["changed"], 1);
        assert_eq!(run(&mut s, "note.mute", json!({"muted": false, "indexes": [0, 2]}))["changed"], 2);
        assert_eq!(muted(&s), [false, true, false]);
        run(&mut s, "note.slide", json!({"indexes": [2]}));
        assert_eq!(run(&mut s, "note.slide", json!({"on": true}))["changed"], 2);
        run(&mut s, "note.slide", json!({"indexes": [0]}));
        assert_eq!(stored(&s).iter().map(|n| n.slide).collect::<Vec<_>>(), [false, true, true]);
        // The switches travel with a note through the tools that copy it.
        run(&mut s, "note.slice", json!({"tick": 36}));
        assert!(stored(&s)[3].muted && stored(&s)[3].slide);
    }

    #[test]
    fn portamento_flips_each_note_or_sets_them_all_and_is_copied_pasted_and_undone() {
        let mut s = session(&[(0, 24, 60), (24, 24, 62), (48, 24, 64)]);
        let porta = |s: &Session| stored(s).iter().map(|n| n.porta).collect::<Vec<_>>();
        assert_eq!(run(&mut s, "note.porta", json!({"indexes": [1]}))["changed"], 1);
        assert_eq!(porta(&s), [false, true, false]);
        run(&mut s, "note.porta", json!({}));
        assert_eq!(porta(&s), [true, false, true]);
        assert_eq!(run(&mut s, "note.porta", json!({"on": false, "indexes": [0, 1]}))["changed"], 1);
        assert_eq!(porta(&s), [false, false, true]);
        run(&mut s, "edit.undo", json!({}));
        assert_eq!(porta(&s), [true, false, true], "an undo step like any other");
        assert!(stored(&s).iter().all(|n| !n.slide), "apart from slide");
        // Copied and pasted with the note, and by the tools that copy a note.
        run(&mut s, "edit.copy", json!({"indexes": [2]}));
        run(&mut s, "edit.paste", json!({"start": 96}));
        assert!(stored(&s)[3].porta && stored(&s)[3].start == 96);
        run(&mut s, "note.slice", json!({"tick": 108, "indexes": [3]}));
        assert!(stored(&s)[4].porta);
        // Laid down so by the draw tool's switch, a note or a stamp; changed as any other property.
        let added = run(&mut s, "note.add", json!({"start": 192, "key": 60, "porta": true}))["index"].as_u64().unwrap_or(0) as usize;
        assert!(stored(&s)[added].porta);
        run(&mut s, "note.set", json!({"index": added, "porta": false}));
        assert!(!stored(&s)[added].porta);
        // The draw tool's other switch lays down slide notes the same way.
        let slide = run(&mut s, "note.add", json!({"start": 240, "key": 64, "slide": true}))["index"].as_u64().unwrap_or(0) as usize;
        assert!(stored(&s)[slide].slide && !stored(&s)[slide].porta);
        let chord = run(&mut s, "note.stamp", json!({"start": 288, "key": 60, "kind": "major", "porta": true}));
        let made: Vec<usize> = chord["indexes"].as_array().into_iter().flatten().filter_map(|i| i.as_u64()).map(|i| i as usize).collect();
        assert!(made.len() == 3 && made.iter().all(|i| stored(&s)[*i].porta));
    }

    #[test]
    fn transpose_moves_every_note_alike_and_stops_at_the_keyboard_ends() {
        let mut s = session(&[(0, 24, 60), (0, 24, 64), (0, 24, 120)]);
        assert_eq!(run(&mut s, "note.transpose", json!({"semitones": -12, "indexes": [0, 1]}))["changed"], 2);
        assert_eq!(notes(&s).iter().map(|n| n.2).collect::<Vec<_>>(), [48, 52, 120]);
        // An octave does not fit under the top key: the chord goes as far as it can, in shape.
        run(&mut s, "note.transpose", json!({"semitones": 12}));
        assert_eq!(notes(&s).iter().map(|n| n.2).collect::<Vec<_>>(), [55, 59, 127]);
        assert_eq!(run(&mut s, "note.transpose", json!({"semitones": 1}))["changed"], 0);
        run(&mut s, "note.transpose", json!({"semitones": -127}));
        assert_eq!(notes(&s).iter().map(|n| n.2).collect::<Vec<_>>(), [0, 4, 72]);
    }

    #[test]
    fn set_length_and_fine_give_the_picked_notes_one_value() {
        let mut s = session(&[(0, 24, 60), (24, 10, 62)]);
        assert_eq!(run(&mut s, "note.setLength", json!({"len": 24}))["changed"], 1);
        run(&mut s, "note.setLength", json!({"len": 5, "indexes": [0]}));
        assert_eq!(notes(&s), [(0, 5, 60), (24, 24, 62)]);
        run(&mut s, "note.fine", json!({"cents": -37.5, "indexes": [1]}));
        assert_eq!(stored(&s).iter().map(|n| n.fine).collect::<Vec<_>>(), [0.0, -37.5]);
        // A drag is one undo step.
        for cents in [10, 20, 30] {
            run(&mut s, "note.fine", json!({"cents": cents, "indexes": [0], "drag": "lane#1"}));
        }
        run(&mut s, "edit.undo", json!({}));
        assert_eq!(stored(&s)[0].fine, 0.0);
    }

    #[test]
    fn notes_saved_before_the_new_properties_load_with_them_off() {
        let old: Note = serde_json::from_value(json!({"start": 48, "len": 24, "key": 64, "vel": 0.5, "pan": -0.25})).unwrap();
        assert_eq!(
            old,
            Note {
                start: 48,
                len: 24,
                key: 64,
                vel: 0.5,
                pan: -0.25,
                fine: 0.0,
                cutoff: 0.0,
                resonance: 0.0,
                release: 0.0,
                muted: false,
                slide: false,
                porta: false
            }
        );
    }

    #[test]
    fn empty_selections_and_empty_patterns_change_nothing() {
        let params = |extra: Value| {
            let mut p = json!({"snap": "step", "kind": "major", "amount": 6, "axis": "time", "root": 0, "tick": 10, "velocity": 1, "timing": 9, "semitones": 3, "len": 7, "cents": 5, "every": 2, "rate": 1, "depth": 0.5, "key": 0, "scale": "major", "end": 96, "by": 24});
            p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            p
        };
        for id in ["pianoRoll.insertSpace", "pianoRoll.deleteSpace"] {
            let mut empty = Session::default();
            run(&mut empty, id, json!({"start": 96, "end": 192}));
            assert!(notes(&empty).is_empty(), "{id}");
        }
        // Note tools work on indexes, except the stamp, which only adds.
        for c in COMMANDS.iter().filter(|c| c.id.starts_with("note.") && c.id != "note.stamp") {
            let mut empty = Session::default();
            run(&mut empty, c.id, params(json!({})));
            assert!(notes(&empty).is_empty(), "{}", c.id);
            let mut s = session(&[(5, 30, 61), (5, 30, 66)]);
            let before = s.project.clone();
            run(&mut s, c.id, params(json!({"indexes": []})));
            assert_eq!(s.project, before, "{}", c.id);
        }
    }

    #[test]
    fn the_claw_machine_cuts_a_part_of_every_period_and_closes_the_gap() {
        // Sixteen steps over four beats, a key each.
        let steps: Vec<(u32, u32, u8)> = (0..16).map(|i| (i * STEP, STEP, 60 + i as u8)).collect();
        let keys = |s: &Session| notes(s).iter().map(|n| n.2).collect::<Vec<_>>();
        // The last quarter of each beat goes, and the rest is stretched over the beat: steps of a third of a beat.
        let mut s = session(&steps);
        assert_eq!(run(&mut s, "note.claw", json!({}))["removed"], 4);
        assert_eq!(keys(&s), (60..76).filter(|k| (k - 60) % 4 != 3).collect::<Vec<_>>());
        assert_eq!(notes(&s)[..3], [(0, 32, 60), (32, 32, 61), (64, 32, 62)]);
        // Without stretching the gap is closed and the steps keep their length.
        let mut s = session(&steps);
        run(&mut s, "note.claw", json!({"close_up": true, "cut": 2}));
        assert_eq!(notes(&s)[..3], [(0, 24, 60), (24, 24, 62), (48, 24, 63)]);
        // Nothing cut: the notes stay where they are.
        let mut s = session(&steps);
        run(&mut s, "note.claw", json!({"parts": "none"}));
        assert_eq!(notes(&s), steps);
        // Thirds of two beats, the middle one cut: the two steps wholly inside it go, in each period;
        // those it only overlaps stay, shortened.
        let mut s = session(&steps);
        run(&mut s, "note.claw", json!({"period": "2", "parts": 3, "cut": 2}));
        assert_eq!(keys(&s), (60..76).filter(|k| ![63, 64, 71, 72].contains(k)).collect::<Vec<_>>());
        // A spread bends time inside the beat but keeps its ends.
        let mut s = session(&steps);
        run(&mut s, "note.claw", json!({"parts": 0, "spread": 0.5}));
        let starts: Vec<u32> = notes(&s).iter().map(|n| n.0).collect();
        assert_eq!((starts[0], starts[4]), (0, 96));
        assert!(starts[1] > 24 && starts[2] > 48, "runs fast at the beat's start: {starts:?}");
        assert!(s.execute("note.claw", &json!({"period": 3})).is_err());
        assert!(s.execute("note.claw", &json!({"parts": 5})).is_err());
        assert!(s.execute("note.claw", &json!({"parts": 3, "cut": 4})).is_err());
    }

    #[test]
    fn a_flam_adds_a_grace_note_or_a_second_stroke_at_a_share_of_the_velocity() {
        let shown = |s: &Session| {
            let id = s.project.channels[s.channel].id;
            let mut v: Vec<(u32, u32, u8, u32)> =
                s.project.patterns[s.pattern].notes[&id].iter().map(|n| (n.start, n.len, n.key, (n.vel * 100.0).round() as u32)).collect();
            v.sort_unstable();
            v
        };
        let mut s = session(&[(96, 96, 60)]);
        s.execute("note.props", &json!({"velocity": 1.0})).unwrap();
        // A grace note 8 ticks long on the beat, the stroke after it.
        run(&mut s, "note.flam", json!({"ticks": -8, "velocity": 0.5}));
        assert_eq!(shown(&s), [(96, 8, 60, 50), (104, 96, 60, 100)]);
        // Early: the grace note before the beat, the stroke on it.
        let mut s = session(&[(96, 96, 60)]);
        s.execute("note.props", &json!({"velocity": 1.0})).unwrap();
        run(&mut s, "note.flam", json!({"ticks": -8, "early": true, "velocity": 0.5}));
        assert_eq!(shown(&s), [(88, 8, 60, 50), (96, 96, 60, 100)]);
        // A second stroke a step later, and one a step early.
        let mut s = session(&[(96, 96, 60)]);
        s.execute("note.props", &json!({"velocity": 1.0})).unwrap();
        run(&mut s, "note.flam", json!({"ticks": 24, "velocity": 0.5}));
        assert_eq!(shown(&s), [(96, 96, 60, 100), (120, 96, 60, 50)]);
        let mut s = session(&[(96, 96, 60)]);
        s.execute("note.props", &json!({"velocity": 1.0})).unwrap();
        run(&mut s, "note.flam", json!({"ticks": 24, "early": true, "velocity": 0.5}));
        assert_eq!(shown(&s), [(72, 96, 60, 100), (96, 96, 60, 50)]);
        // In milliseconds at the tempo: 100 ms at 150 BPM is 24 ticks.
        let mut s = session(&[(96, 96, 60)]);
        s.execute("transport.tempo", &json!({"bpm": 150})).unwrap();
        run(&mut s, "note.flam", json!({"ms": 100}));
        assert_eq!(notes(&s), [(96, 96, 60), (120, 96, 60)]);
        assert!(s.execute("note.flam", &json!({"ms": 10, "ticks": 4})).is_err());
    }

    #[test]
    fn bad_input_is_refused_and_changes_nothing() {
        let mut s = session(&[(0, 24, 60), (0, 24, 64)]);
        let before = s.project.clone();
        for (id, p) in [
            ("note.quantize", json!({"grid": 0})),
            ("note.quantize", json!({"grid": "wide"})),
            ("note.quantize", json!({"strength": 1.5})),
            ("note.quantize", json!({"lengths": "ends"})),
            ("note.quantize", json!({"lengths": true})),
            ("note.quantize", json!({"indexes": [2]})),
            ("note.quantize", json!({"indexes": 0})),
            ("note.quantize", json!({"channel": 99})),
            ("note.legato", json!({"pattern": 99})),
            ("note.legato", json!({"indexes": [-1]})),
            ("note.staccato", json!({"factor": 2})),
            ("note.chord", json!({})),
            ("note.chord", json!({"kind": "jazz"})),
            ("note.arpeggiate", json!({"direction": "sideways"})),
            ("note.arpeggiate", json!({"grid": 1e9})),
            ("note.strum", json!({})),
            ("note.strum", json!({"amount": 1e9})),
            ("note.strum", json!({"amount": 6, "alternate": "yes"})),
            ("note.randomize", json!({"velocity": -1})),
            ("note.randomize", json!({"seed": 1.5})),
            ("note.flip", json!({})),
            ("note.flip", json!({"axis": "diagonal"})),
            ("note.scale", json!({"root": 12, "kind": "major"})),
            ("note.scale", json!({"root": 0})),
            ("note.scale", json!({"root": 0, "kind": 3})),
            ("note.slice", json!({})),
            ("note.slice", json!({"tick": -1})),
            ("note.glue", json!({"indexes": ["a"]})),
            ("note.mute", json!({"muted": 1})),
            ("note.mute", json!({"indexes": [9]})),
            ("note.slide", json!({"on": "yes"})),
            ("note.porta", json!({"on": "yes"})),
            ("note.props", json!({"porta": 1})),
            ("note.transpose", json!({})),
            ("note.transpose", json!({"semitones": 128})),
            ("note.setLength", json!({})),
            ("note.setLength", json!({"len": 0})),
            ("note.fine", json!({})),
            ("note.fine", json!({"cents": 101})),
            ("note.arpeggiate", json!({"range": 5})),
            ("note.humanize", json!({"timing": -1})),
            ("note.scaleLevels", json!({"field": "key"})),
            ("note.scaleLevels", json!({"multiply": 5})),
            ("note.lfo", json!({})),
            ("note.lfo", json!({"rate": 0, "depth": 1})),
            ("note.lfo", json!({"rate": 1, "depth": 1, "shape": "square"})),
            ("note.lfo", json!({"rate": 1, "depth": 1, "field": "pan", "center": 2})),
            ("note.thin", json!({})),
            ("note.thin", json!({"every": 1})),
            ("note.chop", json!({"grid": 0})),
            ("note.chop", json!({"gate": 2})),
            ("note.limit", json!({"key": 0})),
            ("note.props", json!({"velocity": 2})),
            ("note.props", json!({"muted": 1})),
            ("note.props", json!({"relative": true, "pan": 3})),
            ("note.stamp", json!({"start": 0, "key": 60})),
            ("note.stamp", json!({"key": 60, "kind": "major"})),
            ("note.stamp", json!({"start": 0, "key": 60, "kind": "jazz"})),
            ("note.stamp", json!({"start": 0, "key": 60, "kind": "scale", "scale": "jazz"})),
        ] {
            let failure = s.execute(id, &p).expect_err(&format!("{id} {p} should fail"));
            assert!(matches!(failure, Error::BadParam(_) | Error::NotFound(_)), "{id} {p}: {failure}");
            assert_eq!(s.project, before, "{id} {p}");
        }
    }

    fn close(a: &[f32], b: &[f32]) -> bool {
        a.len() == b.len() && a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-4)
    }

    fn levels(s: &Session, of: fn(&Note) -> f32) -> Vec<f32> {
        stored(s).iter().map(of).collect()
    }

    #[test]
    fn humanize_is_reproducible_and_strays_a_little_by_default() {
        let source = [(96, 24, 60), (192, 24, 62), (288, 24, 64)];
        let (mut a, mut b, mut c) = (session(&source), session(&source), session(&source));
        assert_eq!(run(&mut a, "note.humanize", json!({"seed": 3}))["changed"], 3);
        run(&mut b, "note.humanize", json!({"seed": 3}));
        run(&mut c, "note.humanize", json!({"seed": 4}));
        assert_eq!(a.project, b.project);
        assert_ne!(a.project, c.project);
        for (n, (start, ..)) in stored(&a).iter().zip(source) {
            assert!(n.start.abs_diff(start) <= 4 && (n.vel - Note::default().vel).abs() <= 0.0801 && (0.0..=1.0).contains(&n.vel));
        }
        assert_eq!(run(&mut a, "note.humanize", json!({"velocity": 0, "timing": 0}))["changed"], 0);
    }

    #[test]
    fn scale_levels_multiplies_offsets_and_bends_inside_the_range() {
        let mut s = session(&[(0, 24, 60), (24, 24, 62)]);
        run(&mut s, "note.props", json!({"velocity": 0.25, "pan": -0.5, "indexes": [0]}));
        run(&mut s, "note.props", json!({"velocity": 0.8, "pan": 0.5, "indexes": [1]}));
        assert_eq!(run(&mut s, "note.scaleLevels", json!({"multiply": 2}))["changed"], 2);
        assert!(close(&levels(&s, |n| n.vel), &[0.5, 1.0]), "the loud one stops at full");
        run(&mut s, "note.scaleLevels", json!({"offset": -0.25}));
        assert!(close(&levels(&s, |n| n.vel), &[0.25, 0.75]));
        run(&mut s, "note.scaleLevels", json!({"field": "pan", "multiply": 0.5, "offset": 0.25}));
        assert!(close(&levels(&s, |n| n.pan), &[0.0, 0.5]));
        // Tension lifts quiet levels (the fourth root at 1) or holds them down (the fourth power at -1).
        run(&mut s, "note.scaleLevels", json!({"tension": 1, "indexes": [0]}));
        run(&mut s, "note.scaleLevels", json!({"tension": -1, "indexes": [1]}));
        assert!(close(&levels(&s, |n| n.vel), &[0.25f32.powf(0.25), 0.75f32.powi(4)]));
        // A bent pan keeps its side, and no amount leaves the range.
        run(&mut s, "note.props", json!({"pan": -0.25}));
        run(&mut s, "note.scaleLevels", json!({"field": "pan", "tension": 1, "multiply": 4, "offset": -1}));
        assert_eq!(levels(&s, |n| n.pan), [-1.0, -1.0]);
    }

    #[test]
    fn the_lfo_writes_its_shape_along_the_notes() {
        // Four notes a quarter of a one-beat cycle apart.
        let mut s = session(&[(0, 24, 60), (24, 24, 60), (48, 24, 60), (72, 24, 60)]);
        let mut pans = |p: Value| {
            let mut params = json!({"field": "pan", "rate": 1, "center": 0});
            params.as_object_mut().unwrap().extend(p.as_object().unwrap().clone());
            run(&mut s, "note.lfo", params);
            levels(&s, |n| n.pan)
        };
        assert!(close(&pans(json!({"depth": 0.5})), &[0.0, 0.5, 0.0, -0.5]));
        assert!(close(&pans(json!({"depth": 1, "shape": "triangle"})), &[0.0, 1.0, 0.0, -1.0]));
        assert!(close(&pans(json!({"depth": 1, "shape": "saw"})), &[0.0, 0.5, -1.0, -0.5]));
        assert!(close(&pans(json!({"depth": 1, "phase": 0.25})), &[1.0, 0.0, -1.0, 0.0]));
        assert!(close(&pans(json!({"depth": 1, "rate": 2, "indexes": [1, 3]})), &[1.0, 0.0, -1.0, 1.0]), "the cycle starts with the first picked note");
        // Without a centre the shape is added to what each note has, and stops at the range's ends.
        let own = Note::default().vel;
        run(&mut s, "note.lfo", json!({"rate": 1, "depth": 1}));
        assert!(close(&levels(&s, |n| n.vel), &[own, 1.0, own, 0.0]));
        // The random shape is the seed's, whoever asks.
        let random = |seed: i64| {
            let mut s = session(&[(0, 24, 60), (24, 24, 60), (48, 24, 60)]);
            assert_eq!(run(&mut s, "note.lfo", json!({"field": "fine", "shape": "random", "rate": 1, "depth": 1, "seed": seed}))["changed"], 3);
            levels(&s, |n| n.fine)
        };
        assert!(random(5) == random(5) && random(5) != random(6) && random(5).iter().all(|cents| (-100.0..=100.0).contains(cents)));
    }

    #[test]
    fn thin_drops_every_nth_note_in_time_order() {
        let mut s = session(&[(72, 24, 60), (0, 24, 60), (24, 24, 62), (48, 24, 64), (96, 24, 65)]);
        assert_eq!(run(&mut s, "note.thin", json!({"every": 2}))["removed"], 3);
        assert_eq!(notes(&s), [(72, 24, 60), (24, 24, 62)]);
        assert_eq!(run(&mut s, "note.thin", json!({"every": 2, "offset": 1}))["removed"], 1);
        assert_eq!(notes(&s), [(24, 24, 62)]);
        // An offset past the group counts round it.
        assert_eq!(run(&mut s, "note.thin", json!({"every": 3, "offset": 5}))["removed"], 0);
    }

    #[test]
    fn chop_repeats_long_notes_on_the_grid_and_refuses_to_flood() {
        let mut s = session(&[(10, 60, 60), (200, 24, 62)]);
        assert_eq!(run(&mut s, "note.chop", json!({}))["indexes"], json!([2, 3]));
        assert_eq!(notes(&s), [(10, 24, 60), (200, 24, 62), (34, 24, 60), (58, 12, 60)]);
        run(&mut s, "edit.undo", json!({}));
        run(&mut s, "note.chop", json!({"grid": 30, "gate": 0.5, "indexes": [0]}));
        assert_eq!(notes(&s), [(10, 15, 60), (200, 24, 62), (40, 15, 60)]);
        // A gate of nothing still leaves notes that sound.
        run(&mut s, "note.chop", json!({"grid": 12, "gate": 0, "indexes": [1]}));
        assert_eq!(notes(&s)[1], (200, 1, 62));
        let mut s = session(&[(0, u32::MAX / 2, 60)]);
        assert!(matches!(s.execute("note.chop", &json!({"grid": 1})), Err(Error::BadParam(_))));
        assert_eq!(notes(&s).len(), 1);
    }

    #[test]
    fn chop_cuts_on_the_score_grid_or_from_each_notes_start() {
        let id = |s: &Session| s.project.channels[s.channel].id;
        let velocity = |s: &Session| s.project.patterns[s.pattern].notes[&id(s)].iter().map(|n| n.vel).collect::<Vec<_>>();
        let mut s = session(&[(10, 60, 60)]);
        let (channel, pattern) = (id(&s), s.pattern);
        if let Some(n) = s.edit().patterns[pattern].notes.get_mut(&channel).and_then(|ns| ns.first_mut()) {
            n.vel = 0.5;
        }
        run(&mut s, "note.chop", json!({"align": "score"}));
        assert_eq!(notes(&s), [(10, 14, 60), (24, 24, 60), (48, 22, 60)]);
        assert_eq!(velocity(&s), [0.5; 3]);
        run(&mut s, "edit.undo", json!({}));
        run(&mut s, "note.chop", json!({"align": "note"}));
        assert_eq!(notes(&s), [(10, 24, 60), (34, 24, 60), (58, 12, 60)]);
        assert_eq!(velocity(&s), [0.5; 3]);
        // A short note that crosses a grid line is cut on the score's grid; one inside a step is left.
        let mut s = session(&[(20, 10, 60), (0, 24, 62)]);
        assert_eq!(run(&mut s, "note.chop", json!({"align": "score"}))["indexes"], json!([2]));
        assert_eq!(notes(&s), [(20, 4, 60), (0, 24, 62), (24, 6, 60)]);
        assert!(matches!(s.execute("note.chop", &json!({"align": "bar"})), Err(Error::BadParam(_))));
        // Cuts past the last tick a note may start at are left out; the last piece keeps the rest.
        let last = loopcraft_project::MAX_TICK;
        for align in ["score", "note"] {
            let mut s = session(&[(last - 1, 20, 60)]);
            run(&mut s, "note.chop", json!({"align": align}));
            assert_eq!(notes(&s), [(last - 1, 20, 60)], "{align}");
        }
        let mut s = session(&[(last - 30, 60, 60)]);
        run(&mut s, "note.chop", json!({"align": "score"}));
        assert_eq!(notes(&s), [(last - 30, 23, 60), (last - 7, 37, 60)]);
    }

    #[test]
    fn limit_is_scale_snapping_by_the_generators_names() {
        let source = [(0, 24, 61), (0, 24, 66), (0, 24, 127)];
        let (mut a, mut b) = (session(&source), session(&source));
        assert_eq!(run(&mut a, "note.limit", json!({"key": 0, "scale": "major"}))["changed"], 2);
        run(&mut b, "note.scale", json!({"root": 0, "kind": "major"}));
        assert_eq!(a.project, b.project);
        assert_eq!((nearest_in_scale(61, 0, SCALES[0].1), nearest_in_scale(127, 1, SCALES[8].1), nearest_in_scale(0, 1, SCALES[8].1)), (60, 126, 1));
    }

    #[test]
    fn props_set_everything_at_once_or_change_it_by_an_amount() {
        let mut s = session(&[(0, 24, 60), (48, 24, 62)]);
        let all = json!({"velocity": 0.5, "pan": -0.25, "fine": 30, "cutoff": -0.5, "resonance": 0.25, "release": -0.75, "start": 12, "len": 36, "muted": true, "slide": true, "porta": true, "indexes": [0]});
        assert_eq!(run(&mut s, "note.props", all)["changed"], 1);
        assert_eq!(
            stored(&s)[0],
            Note {
                start: 12,
                len: 36,
                key: 60,
                vel: 0.5,
                pan: -0.25,
                fine: 30.0,
                cutoff: -0.5,
                resonance: 0.25,
                release: -0.75,
                muted: true,
                slide: true,
                porta: true
            }
        );
        // Relative filter changes stop at the ends of their range.
        run(&mut s, "note.props", json!({"relative": true, "cutoff": -2, "resonance": 1, "release": 2, "indexes": [0]}));
        assert_eq!((stored(&s)[0].cutoff, stored(&s)[0].resonance, stored(&s)[0].release), (-1.0, 1.0, 1.0));
        run(&mut s, "edit.undo", json!({}));
        assert_eq!(run(&mut s, "note.props", json!({"relative": true, "velocity": 0.75, "start": -30, "len": -100, "fine": -50}))["changed"], 2);
        assert_eq!((notes(&s), levels(&s, |n| n.fine), stored(&s)[0].vel), (vec![(0, 1, 60), (18, 1, 62)], vec![-20.0, -50.0], 1.0));
        assert!(stored(&s)[0].muted && !stored(&s)[1].muted, "what was not given stays");
        run(&mut s, "edit.undo", json!({}));
        assert_eq!(notes(&s), [(12, 36, 60), (48, 24, 62)], "one step to undo");
        assert_eq!(run(&mut s, "note.props", json!({}))["changed"], 0);
    }

    #[test]
    fn stamp_lays_down_a_chord_or_a_scale_run_as_one_step() {
        let mut s = Session::default();
        assert_eq!(run(&mut s, "note.stamp", json!({"start": 0, "key": 60, "len": 24, "kind": "dom7"}))["indexes"], json!([0, 1, 2, 3]));
        assert_eq!(notes(&s), [(0, 24, 60), (0, 24, 64), (0, 24, 67), (0, 24, 70)]);
        run(&mut s, "note.stamp", json!({"start": 96, "key": 62, "len": 12, "kind": "scale", "scale": "pentatonic-minor"}));
        assert_eq!(notes(&s)[4..], [(96, 12, 62), (108, 12, 65), (120, 12, 67), (132, 12, 69), (144, 12, 72), (156, 12, 74)]);
        run(&mut s, "edit.undo", json!({}));
        assert_eq!(notes(&s).len(), 4);
        // At the top of the keyboard the tones that do not fit meet on the last key.
        assert_eq!(run(&mut s, "note.stamp", json!({"start": 0, "key": 126, "kind": "major"}))["indexes"], json!([4, 5]));
        assert_eq!(stamped("octave", "", &Note::default()).map(|made| made.len()), Some(2));
        assert!(stamped("scale", "major", &Note::default()).is_some_and(|run| run.len() == 8) && stamped("", "major", &Note::default()).is_none());
    }

    #[test]
    fn arpeggiate_climbs_through_the_octaves_of_its_range() {
        let mut s = session(&[(0, 96, 60), (0, 96, 64)]);
        run(&mut s, "note.arpeggiate", json!({"range": 2}));
        assert_eq!(notes(&s), [(0, 24, 60), (24, 24, 64), (48, 24, 72), (72, 24, 76)]);
        // Octaves that would leave the keyboard are left out.
        let mut s = session(&[(0, 48, 110), (0, 48, 120)]);
        run(&mut s, "note.arpeggiate", json!({"range": 4, "grid": 12}));
        assert_eq!(notes(&s).iter().map(|n| n.2).collect::<Vec<_>>(), [110, 120, 122, 110]);
    }

    #[test]
    fn closing_all_windows_closes_the_tool_dialog_and_keeps_the_switches() {
        let mut s = Session::default();
        s.view.piano = State { stamp: "major".into(), key_height: 20.0, dialog: Some(Dialog::default()), ..State::default() };
        run(&mut s, "view.closeAll", json!({}));
        assert_eq!(s.view.piano, State { stamp: "major".into(), key_height: 20.0, ..State::default() });
        assert_eq!(s.inspect()["view"]["piano"]["stamp"], "major", "inspect shows them");
    }

    #[test]
    fn inserting_and_deleting_space_moves_one_channels_score() {
        let mut s = session(&[(0, 192, 60), (192, 24, 64), (48, 24, 67)]);
        let mine = s.channel;
        let other = run(&mut s, "channel.add", json!({"kind": "pluck"}))["channel"].as_u64().unwrap() as usize;
        run(&mut s, "note.add", json!({"channel": other, "start": 192, "len": 24, "key": 50}));
        s.channel = mine;
        let theirs = |s: &Session| s.project.patterns[0].notes[&s.project.channels[other].id].clone();
        let (before, kept) = (s.project.clone(), theirs(&s));
        // One beat selected through the sustained note: its second half and what follows move a beat later.
        s.view.piano.range = Some((96, 192));
        assert_eq!(run(&mut s, "pianoRoll.insertSpace", json!({"slice": true}))["indexes"], json!([3]));
        assert_eq!(notes(&s), [(0, 96, 60), (288, 24, 64), (48, 24, 67), (192, 96, 60)]);
        assert_eq!((theirs(&s), s.view.piano.range), (kept.clone(), Some((96, 192))), "other channels keep their timing");
        // The empty beat goes and the gap closes.
        assert_eq!(run(&mut s, "pianoRoll.deleteSpace", json!({}))["removed"], 0);
        assert_eq!(notes(&s), [(0, 96, 60), (192, 24, 64), (48, 24, 67), (96, 96, 60)]);
        assert_eq!((theirs(&s), s.view.piano.range), (kept, None));
        run(&mut s, "edit.undo", json!({}));
        run(&mut s, "edit.undo", json!({}));
        assert_eq!(s.project, before, "one undo step each");
        // Without slicing, a note across the start stays as it is.
        run(&mut s, "pianoRoll.insertSpace", json!({"start": 96, "end": 120}));
        assert_eq!(notes(&s), [(0, 192, 60), (216, 24, 64), (48, 24, 67)]);
    }

    #[test]
    fn malformed_time_edits_preserve_the_selected_beat_and_history() {
        let mut s = session(&[(96, 24, 60)]);
        s.view.piano.range = Some((96, 192));
        let before = s.project.clone();
        let history = s.history();
        for id in ["pianoRoll.insertSpace", "pianoRoll.deleteSpace"] {
            for params in [json!({"start": "288", "end": "384"}), json!({"start": null}), json!({"end": false})] {
                assert!(matches!(s.execute(id, &params), Err(Error::BadParam(_))), "{id} {params}");
                assert_eq!(s.project, before);
                assert_eq!(s.view.piano.range, Some((96, 192)));
                assert_eq!(s.history(), history);
            }
        }
    }

    #[test]
    fn deleting_space_cuts_the_notes_across_its_edges() {
        let mut s = session(&[(0, 96, 60), (40, 10, 62), (30, 40, 64), (60, 40, 65), (100, 4, 67), (55, 10, 69)]);
        // 50–80 goes, with the note inside it; the notes across its edges lose what lay inside.
        assert_eq!(run(&mut s, "pianoRoll.deleteSpace", json!({"start": 50, "end": 80}))["removed"], 1);
        assert_eq!(notes(&s), [(0, 66, 60), (40, 10, 62), (30, 20, 64), (50, 20, 65), (70, 4, 67)]);
        assert_eq!(run(&mut s, "pianoRoll.deleteSpace", json!({"start": 39, "end": 50}))["removed"], 1);
        assert_eq!(notes(&s), [(0, 55, 60), (30, 9, 64), (39, 20, 65), (59, 4, 67)]);
        for bad in [json!({}), json!({"start": 10}), json!({"start": 20, "end": 20}), json!({"start": 30, "end": 10})] {
            for id in ["pianoRoll.insertSpace", "pianoRoll.deleteSpace"] {
                assert!(matches!(s.execute(id, &bad), Err(Error::BadParam(_))), "{id} {bad}");
            }
        }
        // Nothing lands past the end of time.
        let end = loopcraft_project::MAX_TICK;
        run(&mut s, "pianoRoll.insertSpace", json!({"start": 0, "end": end}));
        assert!(notes(&s).iter().all(|n| n.0 == end));
    }

    #[test]
    fn arpeggiate_refuses_to_flood_the_pattern() {
        let mut s = session(&[(0, u32::MAX / 2, 60), (0, 24, 64)]);
        assert!(matches!(s.execute("note.arpeggiate", &json!({"grid": 1})), Err(Error::BadParam(_))));
        assert_eq!(notes(&s).len(), 2);
    }
}
