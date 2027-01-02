//! The playlist's pattern-bricks area: whole instances of a pattern, one row per pattern, on the
//! same song time line as the clip tracks. A brick starts on the playlist's snap grid and lasts as
//! long as its pattern, and bricks of the same pattern may overlap.

use std::collections::BTreeMap;

use loopcraft_project::{Clip, ClipSource, MAX_TICK, PatternBrick, Track};
use serde_json::{Value, json};

use crate::arrange::MAX_TRACKS;
use crate::commands::{Command, cmd, flag, index, missing, need_index, tick};
use crate::views::Snap;
use crate::{Error, Result, Session};

pub const COMMANDS: &[Command] = &[
    cmd(
        "playlist.addBrick",
        "Add pattern brick",
        "",
        "",
        "pattern? (its row; the selected pattern when omitted), start (ticks, snapped to the playlist's grid line at or before it, as a clip is placed), snap? (true; false keeps the exact start), zoom? (points a tick for the Line snap), muted? (default false)",
        add,
    ),
    cmd(
        "playlist.moveBrick",
        "Move pattern brick",
        "",
        "",
        "brick (index), start (ticks, snapped to the playlist's grid), snap? (true; false keeps the exact start), zoom? (points a tick for the Line snap)",
        move_brick,
    ),
    cmd("playlist.removeBricks", "Delete pattern bricks", "", "", "bricks (indexes)", remove),
    cmd("playlist.muteBricks", "Mute pattern bricks", "", "", "bricks (indexes), muted? (true or false; toggles when omitted)", mute),
    cmd(
        "playlist.turnBricksIntoClips",
        "Turn pattern bricks into clips",
        "Patterns/Turn pattern bricks into clips",
        "",
        "Puts each pattern's bricks on an empty playlist track of its own, whole, then removes the bricks",
        turn_into_clips,
    ),
];

fn grid_lines(s: &Session, p: &Value, requested: u32) -> Result<(u32, u32)> {
    let mode = s.view.arrange.snap.unwrap_or(s.view.snap);
    let zoom = match p.get("zoom") {
        None | Some(Value::Null) => None,
        Some(_) => Some(
            p.get("zoom")
                .and_then(Value::as_f64)
                .filter(|zoom| zoom.is_finite() && *zoom > 0.0)
                .ok_or_else(|| Error::BadParam("'zoom' (points a tick) must be above 0".into()))?,
        ),
    };
    let requested = requested.min(MAX_TICK);
    Ok(s.project
        .bars()
        .grid_lines(requested, |section| mode.cell(zoom.map_or(section.beat, |zoom| Snap::playlist_line(zoom as f32, section)), section.beat, section.len)))
}

/// The line nearest `requested`, as a moved brick follows the pointer.
fn snapped(s: &Session, p: &Value, requested: u32) -> Result<u32> {
    let (before, after) = grid_lines(s, p, requested)?;
    let requested = requested.min(MAX_TICK);
    Ok(if requested - before < after - requested || after > MAX_TICK { before } else { after })
}

/// The line at or before `requested`, as placing a clip or brick picks the cell holding the pointer.
fn placed(s: &Session, p: &Value, requested: u32) -> Result<u32> {
    Ok(grid_lines(s, p, requested)?.0)
}

fn listed(s: &Session, p: &Value) -> Result<Vec<usize>> {
    let list = p.get("bricks").and_then(Value::as_array).ok_or_else(|| Error::BadParam("'bricks' (a list of brick indexes) is required".into()))?;
    let mut indexes = Vec::with_capacity(list.len());
    for value in list {
        let i =
            value.as_u64().and_then(|n| usize::try_from(n).ok()).ok_or_else(|| Error::BadParam("'bricks' must be a list of non-negative integers".into()))?;
        if i >= s.project.bricks.len() {
            return Err(missing("brick", i));
        }
        indexes.push(i);
    }
    indexes.sort_unstable();
    indexes.dedup();
    Ok(indexes)
}

fn add(s: &mut Session, p: &Value) -> Result<Value> {
    let pattern = index(p, "pattern", s.pattern)?;
    if pattern >= s.project.patterns.len() {
        return Err(missing("pattern", pattern));
    }
    let requested = tick(p, "start").ok_or_else(|| Error::BadParam("'start' (ticks) is required".into()))?;
    let start = if flag(p, "snap")?.unwrap_or(true) { placed(s, p, requested)? } else { requested.min(MAX_TICK) };
    let muted = flag(p, "muted")?.unwrap_or(false);
    let project = s.edit();
    if let Some(i) = project.bricks.iter().position(|brick| brick.pattern == pattern && brick.start == start) {
        return Ok(json!({"brick": i, "start": start}));
    }
    if project.bricks.len() >= loopcraft_project::MAX_BRICKS {
        return Err(Error::BadParam("the arrangement already holds the most pattern bricks it can".into()));
    }
    let brick = project.bricks.len();
    project.bricks.push(PatternBrick { pattern, start, muted });
    Ok(json!({"brick": brick, "start": start}))
}

fn move_brick(s: &mut Session, p: &Value) -> Result<Value> {
    let i = need_index(p, "brick")?;
    let mut brick = s.project.bricks.get(i).cloned().ok_or_else(|| missing("brick", i))?;
    let requested = tick(p, "start").ok_or_else(|| Error::BadParam("'start' (ticks) is required".into()))?;
    let start = if flag(p, "snap")?.unwrap_or(true) { snapped(s, p, requested)? } else { requested.min(MAX_TICK) };
    let project = s.edit();
    brick.start = start;
    if let Some(slot) = project.bricks.get_mut(i) {
        *slot = brick;
    }
    Ok(json!({"brick": i, "start": start}))
}

fn remove(s: &mut Session, p: &Value) -> Result<Value> {
    let indexes = listed(s, p)?;
    if indexes.is_empty() {
        return Ok(json!({"removed": 0}));
    }
    let bricks = &mut s.edit().bricks;
    let before = bricks.len();
    for i in indexes.into_iter().rev() {
        if i < bricks.len() {
            bricks.remove(i);
        }
    }
    Ok(json!({"removed": before - bricks.len()}))
}

fn mute(s: &mut Session, p: &Value) -> Result<Value> {
    let indexes = listed(s, p)?;
    if indexes.is_empty() {
        return Ok(json!({"muted": false}));
    }
    let wanted = flag(p, "muted")?;
    let bricks = &mut s.edit().bricks;
    for i in indexes {
        if let Some(brick) = bricks.get_mut(i) {
            brick.muted = wanted.unwrap_or(!brick.muted);
        }
    }
    Ok(json!({"muted": wanted.unwrap_or(false)}))
}

fn turn_into_clips(s: &mut Session, _: &Value) -> Result<Value> {
    if s.project.bricks.is_empty() {
        return Err(Error::BadParam("the playlist has no pattern bricks to turn into clips".into()));
    }
    // What each brick lasts is decided before the clips are made.
    let rows: BTreeMap<usize, Vec<(u32, u32, bool)>> = {
        let project = &s.project;
        let mut rows: BTreeMap<usize, Vec<(u32, u32, bool)>> = BTreeMap::new();
        for (i, brick) in project.bricks.iter().enumerate() {
            let end = project.brick_end(i);
            rows.entry(brick.pattern).or_default().push((brick.start, end.saturating_sub(brick.start).max(1), brick.muted));
        }
        rows
    };
    let project = s.edit();
    let mut next_track = project.clips.iter().map(|clip| clip.track.saturating_add(1)).max().unwrap_or(0);
    let mut made_clips = Vec::new();
    let mut made_tracks = Vec::new();
    for (pattern, row) in rows {
        while next_track < project.tracks.len() && project.clips.iter().any(|clip| clip.track == next_track) {
            next_track += 1;
        }
        if next_track >= project.tracks.len() {
            if project.tracks.len() >= MAX_TRACKS {
                return Err(Error::BadParam("the playlist has no empty track for another pattern".into()));
            }
            project.tracks.push(Track::default());
        }
        let Some(track) = project.tracks.get_mut(next_track) else { continue };
        if let Some(pattern) = project.patterns.get(pattern) {
            track.name.clone_from(&pattern.name);
            track.color = pattern.color;
        }
        for (start, len, muted) in row {
            let clip =
                Clip { track: next_track, start, len, offset: 0, source: ClipSource::Pattern { index: pattern }, muted, group: 0, audio: Default::default() };
            made_clips.push(project.clips.len());
            project.clips.push(clip);
        }
        made_tracks.push(next_track);
        next_track += 1;
    }
    project.bricks.clear();
    Ok(json!({"clips": made_clips, "tracks": made_tracks}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(s: &mut Session, id: &str, p: Value) -> Value {
        s.execute(id, &p).unwrap_or_else(|e| panic!("{id} {p}: {e}"))
    }

    #[test]
    fn a_brick_snaps_to_the_bar_and_lasts_as_long_as_its_pattern() {
        let mut s = Session::default();
        run(&mut s, "pattern.length", json!({"bars": 2}));
        let out = run(&mut s, "playlist.addBrick", json!({"pattern": 0, "start": 40}));
        assert_eq!(out["start"], 0);
        assert_eq!(s.project.brick_end(0), s.project.pattern_len(0));
        // A brick lasts its whole pattern even when another one of its pattern comes before its end.
        run(&mut s, "playlist.addBrick", json!({"pattern": 0, "start": 384}));
        assert_eq!(s.project.brick_end(0), s.project.pattern_len(0));
        assert_eq!(s.project.brick_end(1), 384 + s.project.pattern_len(0));
        // Clicking the same place again changes nothing.
        let once = std::sync::Arc::clone(&s.project);
        run(&mut s, "playlist.addBrick", json!({"pattern": 0, "start": 384}));
        assert!(std::sync::Arc::ptr_eq(&once, &s.project));
    }

    #[test]
    fn a_brick_follows_the_playlist_grid() {
        let mut s = Session::default();
        run(&mut s, "playlist.snap", json!({"snap": "halfbeat"}));
        // Placing takes the cell holding the pointer, as placing a clip does; moving goes to the
        // nearest line, as moving a clip does.
        assert_eq!(run(&mut s, "playlist.addBrick", json!({"pattern": 0, "start": 40}))["start"], 0);
        assert_eq!(run(&mut s, "playlist.moveBrick", json!({"brick": 0, "start": 100}))["start"], 96);
        // Line follows the playlist zoom, like the clip grid.
        run(&mut s, "playlist.snap", json!({"snap": null}));
        let added = run(&mut s, "playlist.addBrick", json!({"pattern": 0, "start": 1000, "zoom": 1.0}));
        assert_eq!(added["start"], 996);
        // A keyboard nudge keeps a brick's place inside its cell, so its commands ask for the exact start.
        run(&mut s, "playlist.snap", json!({"snap": "bar"}));
        let off_grid = run(&mut s, "playlist.addBrick", json!({"pattern": 0, "start": 40, "snap": false}));
        assert_eq!(off_grid["start"], 40);
        let moved = run(&mut s, "playlist.moveBrick", json!({"brick": off_grid["brick"], "start": 136, "snap": false}));
        assert_eq!((moved["start"].as_u64(), s.project.bricks.len()), (Some(136), 3));
    }

    #[test]
    fn moving_and_deleting_bricks_keeps_them_on_their_pattern_row() {
        let mut s = Session::default();
        run(&mut s, "playlist.addBrick", json!({"pattern": 0, "start": 0}));
        run(&mut s, "playlist.addBrick", json!({"pattern": 0, "start": 768}));
        // A brick dragged onto another one of its pattern overlaps it.
        let moved = run(&mut s, "playlist.moveBrick", json!({"brick": 0, "start": 768}));
        assert_eq!(moved["start"], 768);
        assert_eq!(s.project.bricks.iter().map(|b| b.start).collect::<Vec<_>>(), [768, 768]);
        run(&mut s, "playlist.removeBricks", json!({"bricks": [0]}));
        assert_eq!(s.project.bricks.iter().map(|b| b.start).collect::<Vec<_>>(), [768]);
        assert!((*s.project).clone().sanitise().is_empty());
    }

    #[test]
    fn a_brick_keeps_its_stacking_order_when_added_or_moved() {
        let mut s = Session::default();
        run(&mut s, "playlist.addBrick", json!({"pattern": 0, "start": 0}));
        run(&mut s, "playlist.addBrick", json!({"pattern": 0, "start": 768}));
        // A later brick paints above an earlier one even when it starts before it.
        run(&mut s, "playlist.addBrick", json!({"pattern": 0, "start": 384}));
        assert_eq!(s.project.bricks.iter().map(|b| b.start).collect::<Vec<_>>(), [0, 768, 384]);
        // Moving a brick keeps its place in the stacking order, as moving a clip does.
        let moved = run(&mut s, "playlist.moveBrick", json!({"brick": 0, "start": 1536}));
        assert_eq!(moved["brick"], 0);
        assert_eq!(s.project.bricks.iter().map(|b| b.start).collect::<Vec<_>>(), [1536, 768, 384]);
        assert!((*s.project).clone().sanitise().is_empty());
    }

    #[test]
    fn turning_bricks_into_clips_keeps_their_timing_and_mute() {
        let mut s = Session::default();
        run(&mut s, "playlist.addBrick", json!({"pattern": 0, "start": 0}));
        let second = run(&mut s, "playlist.addBrick", json!({"pattern": 0, "start": 768}))["brick"].as_u64().unwrap_or_default() as usize;
        run(&mut s, "playlist.muteBricks", json!({"bricks": [second], "muted": true}));
        let out = run(&mut s, "playlist.turnBricksIntoClips", json!({}));
        assert!(s.project.bricks.is_empty());
        assert_eq!(s.project.clips.iter().map(|c| (c.start, c.len, c.muted)).collect::<Vec<_>>(), [(0, 384, false), (768, 384, true)]);
        assert_eq!(out["clips"].as_array().map(Vec::len), Some(2));
        assert!(s.project.clips.iter().all(|c| c.source == ClipSource::Pattern { index: 0 }));
        assert!((*s.project).clone().sanitise().is_empty());

        let mut empty = Session::default();
        assert!(empty.execute("playlist.turnBricksIntoClips", &json!({})).is_err());
        assert!(Session::default().project.bricks.is_empty());
    }
}
