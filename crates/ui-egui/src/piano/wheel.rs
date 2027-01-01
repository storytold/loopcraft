//! Turn the active note control without letting the same wheel turn scroll
//! or zoom the underlying roll. Hit-test against the last completed paint.
use super::*;

enum Target {
    Note(usize, Pos2),
    Keys(f32),
}

pub(super) struct Turn {
    within: (usize, usize),
    index: usize,
    pointer: Pos2,
    group: Vec<usize>,
    lane: Lane,
    revision: u64,
    last: f64,
    remainder: f32,
    drag: String,
}

impl Turn {
    fn current(&self, app: &LoopcraftApp) -> bool {
        self.within == (app.session.channel, app.session.pattern)
            && self.revision == app.session.revision
            && self.lane == app.piano.lane
            && app.now - self.last <= 0.4
    }
}

impl LoopcraftApp {
    pub(super) fn hovered_note(&self, ctx: &egui::Context) -> Option<usize> {
        match self.wheel_target(ctx, ctx.pointer_hover_pos()?)? {
            Target::Note(index, _) => Some(index),
            Target::Keys(_) => None,
        }
    }

    /// Keep normal panel navigation on empty space, on ghosts and under other windows.
    fn wheel_target(&self, ctx: &egui::Context, pointer: Pos2) -> Option<Target> {
        let (channel, pattern) = (self.session.channel, self.session.pattern);
        let grid = self.piano.painted.as_ref()?;
        if self.piano.selected_in != (channel, pattern) || grid.revision != self.session.revision || ctx.layer_id_at(pointer) != Some(grid.layer) {
            return None;
        }
        let point = ctx.layer_transform_from_global(grid.layer).map_or(pointer, |map| map * pointer);
        let bounds = grid.bounds;
        if !self.piano.grid_clip.contains(point) || !bounds.x_range().contains(point.x) {
            return None;
        }
        let id = self.session.project.channels.get(channel)?.id;
        let notes = shown(&self.session.project, pattern, id).map_or(&[][..], Vec::as_slice);
        if let Some(lane) = grid.lane.filter(|y| y.contains(point.y)) {
            // Follow the lane's normal hit policy. At a shared onset prefer a
            // selected note, then the handle nearest the pointer.
            let stems = notes.iter().enumerate().filter_map(|(i, n)| {
                let x = grid.axis.x_of(at(n.start), bounds.left());
                let dx = (point.x - x).abs();
                let y = lane.max - lane.span() * self.piano.lane_scale.position(self.piano.lane.frac(n));
                (bounds.x_range().contains(x) && dx <= grid.reach).then_some((i, dx, (point.y - y).abs()))
            });
            let dx = stems.clone().map(|(_, dx, _)| dx).min_by(f32::total_cmp)?;
            let selected: HashSet<_> = self.piano.selected.iter().copied().collect();
            // A wheel turn moves a handle out from under the pointer. Keep
            // editing it until the pointer moves or the turn ends.
            let pinned = self.piano.turn.as_ref().filter(|t| t.current(self) && t.pointer == point).map(|t| t.index);
            return stems
                .filter(|(_, x, _)| *x <= dx + 0.5)
                .min_by(|a, b| {
                    let rank = |i| (selected.contains(&i), pinned == Some(i));
                    rank(b.0).cmp(&rank(a.0)).then_with(|| a.2.total_cmp(&b.2))
                })
                .map(|(i, ..)| Target::Note(i, point));
        }
        if !bounds.contains(point) {
            return None;
        }
        let (key, _) = grid.rows.iter().find(|(_, y)| y.contains(point.y))?;
        let tick = grid.axis.tick_at(point.x, bounds.left());
        let note = notes.iter().rposition(|n| n.key == *key && at(n.start) <= tick && tick < at(n.start.saturating_add(n.len)));
        Some(note.map_or(Target::Keys(point.y - bounds.top()), |i| Target::Note(i, point)))
    }

    /// Intercept before egui turns Ctrl+wheel into zoom, preserving each event's
    /// own pointer and modifiers even when the window batches several turns.
    pub(crate) fn note_wheel(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        if !self.session.view.piano_roll
            || self.piano.grid_bounds.is_none()
            || self.piano.visible_offset.is_none()
            || !raw.focused
            || !raw.events.iter().any(|e| matches!(e, egui::Event::MouseWheel { modifiers, .. } if modifiers.alt))
            || self.dialogs.shows_modal()
            || widgets::menu_or_modal_open(ctx)
            || ctx.input(|i| i.pointer.any_down())
        {
            return;
        }
        // Keyboard commands run later in the pass. A subsequent turn must
        // wait for an earlier edit (especially Undo) to reach the grid.
        let mut keyed = false;
        if let Some(at) = raw.events.iter().position(|event| {
            keyed |= matches!(event, egui::Event::Key { pressed: true, .. });
            keyed && matches!(event, egui::Event::MouseWheel { modifiers, .. } if modifiers.alt)
        }) {
            self.waiting_input.splice(..0, raw.events.drain(at..));
        }
        let line = ctx.options(|o| o.input_options.line_scroll_speed).max(1.);
        let mut pointer = ctx.pointer_hover_pos();
        let mut pressed = false;
        raw.events.retain(|event| {
            match event {
                egui::Event::PointerMoved(at) => pointer = Some(*at),
                egui::Event::PointerGone => pointer = None,
                egui::Event::PointerButton { .. } => pressed = true,
                egui::Event::MouseWheel { modifiers, delta, unit, .. }
                    if !pressed && modifiers.alt && !modifiers.shift && delta.y.is_finite() && delta.y != 0. =>
                {
                    if let Some(target) = pointer.and_then(|at| self.wheel_target(ctx, at)) {
                        let notches = match unit {
                            egui::MouseWheelUnit::Line => delta.y,
                            egui::MouseWheelUnit::Point => delta.y / line,
                            egui::MouseWheelUnit::Page => delta.y.signum(),
                        };
                        let fine = modifiers.command || modifiers.ctrl;
                        match target {
                            Target::Note(index, at) => self.turn_note_level(ctx, index, at, notches, fine),
                            Target::Keys(y) if fine => self.zoom_keys(y, notches),
                            Target::Keys(_) => return true,
                        }
                        return false;
                    }
                }
                _ => {}
            }
            true
        });
    }

    /// On bare rows Ctrl+Alt controls their height. Keep the pitch under the pointer.
    fn zoom_keys(&mut self, y: f32, notches: f32) {
        let Some(bounds) = self.piano.grid_bounds else { return };
        let set = &mut self.session.view.piano;
        let (top, height) = match set.keyboard_range.take() {
            Some((lo, hi)) => (f32::from(hi), bounds.height() / (f32::from(hi.saturating_sub(lo)) + 1.)),
            None => (self.piano.top_key, set.key_height),
        };
        let next = (height * KEY_ZOOM.powf(notches)).clamp(*KEY_HEIGHTS.start(), *KEY_HEIGHTS.end());
        self.piano.top_key = (top - y / height.max(f32::EPSILON) + y / next).clamp(0., 127.);
        set.key_height = next;
    }

    fn turn_note_level(&mut self, ctx: &egui::Context, index: usize, pointer: Pos2, notches: f32, fine: bool) {
        let lane = self.piano.lane;
        let group = self.piano.group(index);
        let within = (self.session.channel, self.session.pattern);
        let mut turn = self.piano.turn.take().filter(|t| t.current(self) && t.index == index && t.group == group).unwrap_or_else(|| {
            self.piano.stroke = self.piano.stroke.wrapping_add(1);
            Turn {
                within,
                index,
                pointer,
                group,
                lane,
                revision: self.session.revision,
                last: self.now,
                remainder: 0.,
                drag: format!("wheel:{}", self.piano.stroke),
            }
        });
        turn.pointer = pointer;
        turn.last = self.now;
        // A smooth device can send many small fractions of a line. Carry them
        // in percent (or cents), so a short turn never vanishes to rounding.
        let units = turn.remainder + notches.clamp(-200., 200.) * if fine { 1. } else { 5. };
        turn.remainder = units.fract();
        if units.trunc() != 0. {
            let by = units.trunc() * if lane == Lane::Fine { 1. } else { 0.01 };
            let limit = match lane {
                Lane::Velocity => 1.,
                Lane::Fine => 200.,
                _ => 2.,
            };
            let name = lane.names().1;
            let channel = self.session.channel;
            let params = json!({"channel":channel,"indexes":turn.group,"drag":turn.drag,"relative":true,name:by.clamp(-limit,limit)});
            if self.exec("note.props", params).is_none() {
                return;
            }
            turn.revision = self.session.revision;
            if let Some(grid) = &mut self.piano.painted {
                grid.revision = turn.revision;
            }
            let project = &self.session.project;
            self.piano.held.keep(project);
            if let Some(n) = project.channels.get(channel).and_then(|ch| shown(project, self.session.pattern, ch.id)).and_then(|notes| notes.get(index)) {
                announce(ctx, format!("{}   {}{}", key_name(n.key), lane.reading(n), group_size(turn.group.len())), Politeness::Polite);
            }
        }
        self.piano.turn = Some(turn);
    }
}
