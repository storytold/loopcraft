//! A Shift press adds notes only when released. The shared roll draws the
//! proposed notes, including their levels, from the same data used for the drop.
use super::*;
use craft::behavior::CursorIcon;
use loopcraft_engine::pianoroll::{shift_copies, stamped};

enum Source {
    Copy { index: usize, indexes: Vec<usize> },
    Draw { root: Note, stamp: String, scale: &'static str },
}

pub(super) struct Draft {
    origin: Pos2,
    within: (usize, usize, Tool, u64),
    source: Source,
    moved: bool,
    preview: Vec<Note>,
}

impl Draft {
    fn target(app: &LoopcraftApp) -> (usize, usize, Tool, u64) {
        (app.session.channel, app.session.pattern, app.session.view.piano.tool, app.session.revision)
    }

    pub(super) fn live(&self, app: &LoopcraftApp) -> bool {
        !app.session.view.piano.scrub && self.within == Self::target(app)
    }

    pub(super) fn copy(app: &LoopcraftApp, origin: Pos2, index: usize) -> Self {
        let mut indexes = app.piano.group(index);
        indexes.sort_unstable();
        Self::new(app, origin, Source::Copy { index, indexes })
    }

    pub(super) fn draw(app: &LoopcraftApp, origin: Pos2, start: u32, key: u8) -> Self {
        let set = &app.session.view.piano;
        let root = Note { start, len: app.piano.note_len, key: snapped_key(set, key), slide: set.slide, porta: set.porta, color: set.color, ..Note::default() };
        let scale = set.highlighted().map_or("major", |(name, _)| name);
        Self::new(app, origin, Source::Draw { root, stamp: set.stamp.clone(), scale })
    }

    fn new(app: &LoopcraftApp, origin: Pos2, source: Source) -> Self {
        Self { origin, within: Self::target(app), source, moved: false, preview: Vec::new() }
    }

    pub(super) fn preview(&self) -> &[Note] {
        &self.preview
    }

    pub(super) fn readout(&self) -> Option<(&'static str, &Note, usize)> {
        match &self.source {
            Source::Draw { .. } => Some(("Draw", self.preview.first()?, self.preview.len())),
            Source::Copy { index, indexes } => Some(("Copy", self.preview.get(indexes.binary_search(index).ok()?)?, self.preview.len())),
        }
    }

    pub(super) fn selects(&self) -> bool {
        match &self.source {
            Source::Copy { .. } => !self.preview.is_empty(),
            Source::Draw { stamp, .. } => !stamp.is_empty(),
        }
    }

    pub(super) fn cursor(&self) -> CursorIcon {
        match self.source {
            Source::Copy { .. } => CursorIcon::Copy,
            Source::Draw { .. } => CursorIcon::ResizeHorizontal,
        }
    }

    /// Return the sounding pitch and, for a copy, the source of its velocity.
    pub(super) fn follow(&mut self, app: &LoopcraftApp, notes: &[Note], ctx: &egui::Context, pos: Pos2, mods: egui::Modifiers) -> Option<(u8, Option<u64>)> {
        let grid = app.piano.painted.as_ref()?;
        let cell = if mods.alt { 1 } else { snap_step(app, app.session.project.bar_ticks()).max(1) };
        let nearest = |tick: f32| grid::snap(tick + cell as f32 * 0.5, cell).min(MAX_TICK);
        let slop = ctx.options(|o| o.input_options.max_click_dist);
        let dx = (pos.x - self.origin.x) / app.piano.px_per_tick();
        self.preview.clear();
        match &self.source {
            Source::Draw { root, stamp, scale } => {
                self.moved |= (pos.x - self.origin.x).abs() > slop;
                let mut note = root.clone();
                if self.moved {
                    let end = nearest(grid.tick(pos.x));
                    note.len = end.saturating_sub(root.start).max(cell);
                }
                if stamp.is_empty() {
                    self.preview.push(note);
                } else {
                    self.preview = stamped(stamp, scale, &note)?;
                }
                Some((root.key, None))
            }
            Source::Copy { index, indexes } => {
                let grabbed = notes.get(*index)?;
                self.moved |= self.origin.distance(pos) > slop;
                if !self.moved {
                    return Some((grabbed.key, Some(*index as u64)));
                }
                let start = if mods.command || dx.abs() < 0.5 { grabbed.start } else { nearest(grabbed.start as f32 + dx) };
                let key = if mods.shift { grabbed.key } else { snapped_key(&app.session.view.piano, grid.key(pos.y)?) };
                self.preview.extend(indexes.iter().filter_map(|&i| notes.get(i).cloned()));
                shift_copies(&mut self.preview, i64::from(start) - i64::from(grabbed.start), i64::from(key) - i64::from(grabbed.key));
                let copy = self.preview.get(indexes.binary_search(index).ok()?)?;
                let pitch = copy.key;
                if copy == grabbed {
                    self.preview.clear();
                }
                Some((pitch, Some(*index as u64)))
            }
        }
    }

    pub(super) fn finish(self, app: &mut LoopcraftApp, notes: &[Note]) {
        let channel = app.session.channel;
        match self.source {
            Source::Copy { index, indexes } => {
                if !self.moved {
                    app.piano.selected = app.piano.pressed(index, true);
                } else if let (Some(source), Some(copy)) = (indexes.first().and_then(|&i| notes.get(i)), self.preview.first()) {
                    let params = json!({"channel":channel, "indexes": indexes,
                        "dstart": i64::from(copy.start) - i64::from(source.start), "dkey": i64::from(copy.key) - i64::from(source.key)});
                    if let Some(added) = app.exec("note.duplicate", params) {
                        app.piano.select(indexes_of(&added), &app.session.project);
                    }
                }
            }
            Source::Draw { root, stamp, scale } => {
                let Some(note) = self.preview.first() else { return };
                let mut params = draw_params(channel, root.start, root.key, note.len, root.slide, root.porta, root.color);
                let command = if stamp.is_empty() {
                    "note.add"
                } else {
                    (params["kind"], params["scale"]) = (json!(stamp), json!(scale));
                    "note.stamp"
                };
                if let Some(added) = app.exec(command, params) {
                    app.piano.note_len = note.len;
                    app.piano.select(indexes_of(&added), &app.session.project);
                }
            }
        }
    }
}
