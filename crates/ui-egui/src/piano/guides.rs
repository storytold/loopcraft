//! Non-interactive guides over the existing roll. Use the same axis, note
//! lengths and lane values as the grid, including any pending drag.
use super::*;
use craft::theme::Opacity;
use egui::{Color32, Stroke};

fn thin(ui: &Ui) -> f32 {
    let scale = ui.ctx().pixels_per_point();
    (Env::of(ui).tokens.stroke.thin * scale).round().max(1.) / scale
}

/// Leave room for the whole handle at both limits. Only compress the
/// outer bands, preserving the ordinary positions and bipolar centre.
#[derive(Clone, Copy, Default)]
pub(super) struct LaneScale {
    inset: f32,
}

impl LaneScale {
    pub(super) fn new(ui: &Ui) -> Self {
        let size = &Env::of(ui).tokens.size;
        let margin = size.handle.sm / 2. + 1.5 * thin(ui) + 1. / ui.ctx().pixels_per_point();
        Self { inset: (margin / size.plot.lane.max(1.)).min(0.25) }
    }

    pub(super) fn position(self, level: f32) -> f32 {
        let level = level.clamp(0., 1.);
        if level < self.inset * 2. {
            self.inset + level / 2.
        } else if level > 1. - self.inset * 2. {
            1. - self.inset - (1. - level) / 2.
        } else {
            level
        }
    }

    pub(super) fn level(self, position: f32) -> f32 {
        if position < self.inset * 2. {
            ((position - self.inset) * 2.).max(0.)
        } else if position > 1. - self.inset * 2. {
            (1. - (1. - self.inset - position) * 2.).min(1.)
        } else {
            position
        }
    }
}

pub(super) fn selection_box(ui: &Ui, grid: Rect, band: Rect) {
    // Match the Select tool. The timeline's solid box would hide the notes.
    let env = Env::of(ui);
    let ink = Color32::from(Srgba::from(env.tokens.color.overlay.marquee));
    let edge = Stroke::new(env.tokens.stroke.thin, ink);
    ui.painter().with_clip_rect(grid).rect(band, 0., ink.linear_multiply(Opacity::TINT), edge, egui::StrokeKind::Inside);
}

pub(super) fn paint(ui: &Ui, roll: &View, (ruler, end): (Rect, Tick), notes: &[PianoNote], selection: &[u64], hovered: Option<usize>, channel: Rgba) {
    let Some(grid) = &roll.painted else { return };
    let env = Env::of(ui);
    let t = &env.tokens;
    let foreground = Color32::from(Srgba::from(t.color.text.normal));
    let background = Color32::from(Srgba::from(t.color.surface.canvas));
    let x = |tick| grid.axis.x_of(tick, grid.bounds.left());
    let visible = grid.bounds.intersect(roll.grid_clip);
    let surface = ui.painter().with_clip_rect(visible);
    let row = |key| grid.rows.iter().find_map(|&(k, y)| (k == key).then_some(y));
    let scale = ui.ctx().pixels_per_point();
    let thin = thin(ui);
    let aligned = |point: f32| ((point - thin * 0.5) * scale).round() / scale;

    // The end flag points into the last bar, leaving the next bar number free.
    let flag = pos2(x(end), ruler.top());
    if visible.x_range().contains(flag.x) {
        let accent = Color32::from(Srgba::from(t.color.accent.indicator));
        let size = t.size.icon.glyph_sm.min(ruler.height());
        ui.painter().with_clip_rect(ruler.intersect(ui.clip_rect())).add(egui::Shape::convex_polygon(
            vec![flag, flag + vec2(0., size), flag + vec2(-size, size * 0.5)],
            accent,
            Stroke::NONE,
        ));
    }
    if let Some(press) = &roll.edge_press {
        for &i in press.trimming() {
            let Some(note) = notes.get(i) else { continue };
            let Some(y) = row(note.key) else { continue };
            let height = (y.span() * 0.6).min(t.size.handle.md);
            let grip = Rect::from_center_size(pos2(x(note.start), y.center()), vec2(t.stroke.medium, height));
            surface.rect_filled(grip.expand(thin), thin, background);
            surface.rect_filled(grip, thin, foreground);
        }
    }

    if let Some(y) = grid.lane {
        let lane = Rect::from_x_y_ranges(grid.bounds.x_range(), y);
        let clip = lane.intersect(roll.grid_clip);
        let painter = ui.painter().with_clip_rect(clip);
        let selected: HashSet<_> = selection.iter().copied().collect();
        let radius = t.size.handle.sm / 2.;
        let mut handles = Vec::new();
        for note in notes {
            let start = x(note.start);
            let end = x(note.start + note.len);
            if start > clip.right() || end < clip.left() {
                continue;
            }
            let level = lane.bottom() - lane.height() * note.level;
            let picked = selected.contains(&note.id);
            let index = note.id as usize;
            let sounding = roll.scrubbing.as_ref().is_some_and(|s| s.indexes.binary_search(&index).is_ok());
            let active = picked || sounding || hovered == Some(index);
            let tint = Color32::from(Srgba::from(note_color(note.color_group, channel)));
            let ink = if active { foreground } else { tint.linear_multiply(Opacity::DISABLED) };
            // Leave a gap between neighbours. A duration is still visible
            // when the onset has scrolled out from under the keyboard.
            let from = (start + radius + thin).max(clip.left());
            let to = (end - t.space.gap.tight).min(clip.right());
            if to > from && !note.muted {
                painter.rect_filled(Rect::from_min_size(pos2(from, aligned(level)), vec2(to - from, thin)), 0., ink);
            }
            if lane.x_range().contains(start) {
                handles.push((pos2(start, level), tint, note.muted, active));
            }
        }
        // No line should run through the neighbouring handle. Highlight
        // the target even when several notes start in the same column.
        for (head, tint, muted, active) in handles {
            if !muted {
                painter.circle_filled(head, radius, tint);
            }
            if active {
                painter.circle_stroke(head, radius + thin, Stroke::new(thin, foreground));
            }
        }
    }

    if let Some(play) = &roll.scrubbing {
        let tick = at(play.tick);
        let pos = x(tick);
        if !visible.x_range().contains(pos) {
            return;
        }
        // Pass the line behind the note faces so it never cuts a pitch
        // label in two. Underline just the voices we can actually hear.
        let mut occupied = [false; 128];
        for note in notes {
            if note.start <= tick
                && tick < note.start + note.len
                && let Some(on) = occupied.get_mut(usize::from(note.key))
            {
                *on = true;
            }
        }
        for &i in &play.indexes {
            let Some(note) = notes.get(i) else { continue };
            let Some(y) = row(note.key) else { continue };
            let (start, end) = (x(note.start), x(note.start + note.len));
            // Reserve the bottom sixth, including the dark separator. Do
            // not draw into the label or spill onto the next pitch.
            let pixel = 1. / scale;
            let bottom = (y.max * scale).round() * pixel;
            let height = (y.span() * scale / 6.).floor().max(1.).min((t.stroke.medium * scale).round() + 1.) * pixel;
            let band = Rect::from_min_max(pos2(start, bottom - height), pos2(end, bottom));
            if height > pixel {
                surface.rect_filled(band, 0., background);
            }
            surface.rect_filled(band.with_min_y(bottom - (height - pixel).max(pixel)), 0., foreground);
        }
        let left = aligned(pos);
        let center = left + thin * 0.5;
        let line = |from: f32, to: f32| {
            if from < to {
                surface.rect_filled(Rect::from_min_max(pos2(left, from), pos2(left + thin, to)), 0., foreground);
            }
        };
        let mut top = visible.top();
        for &(key, y) in grid.rows.iter().rev() {
            if occupied.get(usize::from(key)) == Some(&true) {
                line(top, y.min);
                top = top.max(y.max);
            }
        }
        line(top, visible.bottom());
        let size = t.size.handle.sm.min(ruler.height() * 0.5);
        let clip = visible.with_min_y(ruler.top()).intersect(ui.clip_rect());
        let painter = ui.painter().with_clip_rect(clip);
        let tip = pos2(center, ruler.bottom());
        painter.add(egui::Shape::convex_polygon(vec![tip - vec2(size, size), tip + vec2(size, -size), tip], foreground, Stroke::NONE));
    }
}
