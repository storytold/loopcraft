//! The playlist's pattern-bricks area under its clip tracks. It shares the playhead, zoom, loop
//! region and time selection of the tracks above it. A row is one pattern, and a brick is a whole
//! instance of that pattern on the playlist's snap grid; the Draw, Paint, Delete and Mute tools act
//! on it as they do on clips, except that a brick stays in its own row and keeps its whole length.

use craft::behavior::divider::{Give, Segment, resize};
use craft::behavior::{Granularity, NavMove, PartKey};
use craft::time::{Tick, TimeRange};
use craft::timeline::ui::TimeAxis;
use craft::timeline::ui::cell_cursor::{self, CellMove};
use craft::timeline::ui::stack::TrackSizes;
use craft::timeline::{SnapTargets, TimeDivisions, TimeView, snap_floor, snap_time};
use craft::ui::choice::GroupStyle;
use craft::ui::contract::{Access, Common, Component, Cx, Focus as _, MeasureCx, Name, Props as _, Role, Show as _};
use craft::ui::primitives::{GridInk, GridLines, StrokeWidth, grid_lines};
use craft::ui::runtime::env::Env;
use craft::ui::runtime::focus::{ActivateKeys, KeyUse};
use craft::ui::runtime::measure;
use craft::ui::style::{Flags, FocusLook, State, StateMix, StateSet, StyleCx, resize_line_look};
use egui::{Align2, Color32, CornerRadius, FontId, Key, PointerButton, Pos2, Rect, Response, Sense, Stroke, StrokeKind, Ui, Vec2, pos2, vec2};
use loopcraft_engine::views::Tool;
use loopcraft_project::{Bars, MAX_TICK, PatternBrick, Project};
use serde_json::{Value, json};

use super::open_pattern;
use crate::{LoopcraftApp, grid, widgets};

/// The drag one press runs in the bricks area, from press to release.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Drag {
    mode: Mode,
    pattern: usize,
    /// The brick being moved, or the start the brush laid its first brick at.
    start: u32,
    /// The brick the press caught (only Move uses it).
    brick: usize,
    gesture: u64,
}

#[derive(Clone, Copy, Debug)]
enum Mode {
    /// The tick under the press: a move follows the pointer's travel from where it grabbed.
    Move {
        from: Tick,
    },
    /// A brush stroke: a brick's whole length, and the step from the first brick it last reached.
    Paint {
        step: u32,
        last: i64,
    },
    Mute {
        on: Option<bool>,
    },
}

/// The starts a Paint stroke lays for brick pattern `pattern`: a whole brick length apart from
/// `origin`, skipping a start that already holds a brick of the same pattern.
fn paint_starts(project: &Project, pattern: usize, origin: u32, step: u32, last: &mut i64, reached: i64) -> Vec<u32> {
    super::paint_places(origin, step, last, reached)
        .into_iter()
        .filter(|start| *start <= MAX_TICK && !project.bricks.iter().any(|brick| brick.pattern == pattern && brick.start == *start))
        .collect()
}

/// Where a brick dragged from `origin` goes when the pointer has moved from `from` to `now`.
/// Like a clip drag, it snaps the moved start, not the pointer, so a press does not jump it.
fn moved_start(targets: &SnapTargets, view: &TimeView, origin: u32, from: Tick, now: Tick, tolerance: f32) -> u32 {
    super::ticks(snap_time(targets, grid::at(origin) + (now - from), view, tolerance).0)
}

fn brick_span(project: &Project, view: &TimeView, left: f32, i: usize, brick: &PatternBrick) -> (f32, f32) {
    (view.x_of(grid::at(brick.start), left), view.x_of(grid::at(project.brick_end(i)), left))
}

/// The shown rectangle of a brick on a row whose top is `y`, clipped to the lane.
fn brick_rect(project: &Project, view: &TimeView, left: f32, i: usize, brick: &PatternBrick, y: f32, row_h: f32, lane: Rect) -> Rect {
    let (x0, x1) = brick_span(project, view, left, i, brick);
    Rect::from_x_y_ranges(x0.max(lane.left())..=x1.min(lane.right()), y..=(y + row_h)).intersect(lane)
}

/// The topmost brick of `pattern` at `at`, as a pointer or the keyboard cursor sees it.
fn under(project: &Project, pattern: usize, at: Tick) -> Option<usize> {
    let tick = super::ticks(at);
    project.bricks.iter().enumerate().rev().find(|(i, brick)| brick.pattern == pattern && brick.start <= tick && tick < project.brick_end(*i)).map(|(i, _)| i)
}

/// The grid commands' action when the bricks area has focus: like the clip grid they act on the
/// selection when there is one, else on the brick under the cursor. Moves keep the brick's
/// distance from its cell's start, because they step its actual start rather than snapping it
/// again; the selection stays with the brick when it goes behind another.
pub(super) fn key_action(app: &mut LoopcraftApp, project: &Project, id: &str, step: u32) {
    let (at, row) = app.playlist.bricks_cursor;
    let tick = super::ticks(at);
    let selected = app.playlist.bricks_selected.filter(|i| project.bricks.get(*i).is_some());
    match id {
        "playlist.cursorPlace" => {
            // On a brick it is selected, as a clip is; on empty space a brick is placed and
            // nothing is selected.
            let target = under(project, row, at);
            app.playlist.bricks_selected = target;
            if target.is_none() {
                let _ = app.brick_command("playlist.addBrick", json!({"pattern": row, "start": tick}));
            }
        }
        "playlist.cursorDelete" => {
            let target = selected.or_else(|| under(project, row, at));
            app.playlist.bricks_selected = None;
            if let Some(i) = target {
                let _ = app.brick_command("playlist.removeBricks", json!({"bricks": [i]}));
            }
        }
        "playlist.cursorEarlier" | "playlist.cursorLater" => {
            let delta = i64::from(step) * if id.ends_with("Earlier") { -1 } else { 1 };
            if let Some(i) = selected.or_else(|| under(project, row, at))
                && let Some(brick) = project.bricks.get(i)
            {
                let target = (i64::from(brick.start) + delta).clamp(0, i64::from(MAX_TICK)) as u32;
                if target != brick.start
                    && let Some(out) = app.brick_command("playlist.moveBrick", json!({"brick": i, "start": target, "snap": false}))
                {
                    let start = out.get("start").and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok()).unwrap_or(target);
                    let moved = i64::from(start) - i64::from(brick.start);
                    let to = (i64::from(tick) + moved).clamp(0, i64::from(MAX_TICK)) as u32;
                    app.playlist.bricks_cursor = (grid::at(to), row);
                }
            } else {
                let to = (i64::from(tick) + delta).clamp(0, i64::from(MAX_TICK)) as u32;
                app.playlist.bricks_cursor = (grid::at(to), row);
            }
        }
        _ => {}
    }
}

fn place_words(bars: &Bars, at: Tick) -> String {
    let tick = super::ticks(at);
    let section = bars.at(tick);
    let place = section.bar_of(tick).saturating_mul(section.len).saturating_add(section.offset(tick));
    crate::readout::beat_place(place, section.beat, section.len)
}

/// The bricks area's focus stop and accessible list. It owns no painting or pointer handling of
/// its own: the lane beside it draws with the shared time-grid and paint helpers, and the pointer
/// gestures stay in [`show`]. Being a component gives the cursor its keyboard focus, the panel's
/// command chain and one accessible node per visible brick.
#[derive(craft::ui::contract::Component)]
#[component(unregistered)]
struct BricksSurface<'a> {
    #[common]
    common: Common,
    project: &'a Project,
    bars: Bars,
    cursor: &'a mut (Tick, usize),
    focused: &'a mut bool,
    ringed: &'a mut bool,
    selected: Option<usize>,
    divisions: &'a dyn TimeDivisions,
    rows: usize,
    view: TimeView,
    scroll: f32,
    row_h: f32,
    header: f32,
}

impl BricksSurface<'_> {
    fn spoken(&self) -> String {
        let (at, row) = *self.cursor;
        if self.rows == 0 {
            return "no patterns".to_owned();
        }
        let row = row.min(self.rows - 1);
        let name = self.project.patterns.get(row).map_or("Pattern", |pattern| pattern.name.as_str());
        format!("{name}, {}", place_words(&self.bars, at))
    }
}

impl Component for BricksSurface<'_> {
    const ROLE: Role = Role::LIST;
    const SHOWS_LABEL: bool = false;
    const STOPS: bool = true;
    const PARTS: bool = false;
    const OVERLAYS: bool = false;
    type Style = GroupStyle;
    type Output = Response;

    fn style(_: &StyleCx<'_>, _: BricksSurfaceStyleKey) -> GroupStyle {
        GroupStyle::default()
    }

    fn measure(&mut self, _: &MeasureCx<'_, Self>) -> Vec2 {
        Vec2::ZERO
    }

    fn sense(&self) -> craft::behavior::Sense {
        craft::behavior::Sense::PRESS | craft::behavior::Sense::FOCUS | craft::behavior::Sense::TAKE_FOCUS
    }

    fn keys(&self) -> KeyUse {
        Self::KEYS.with_activate(ActivateKeys::Neither).with_submits().with_moves()
    }

    fn update(&mut self, cx: &mut Cx<'_, Self>) {
        if self.rows == 0 {
            return;
        }
        let rows: Vec<usize> = (0..self.rows).collect();
        let (mut at, mut row) = *self.cursor;
        // The clip grid's cursor moves: Alt with an arrow stays for the host's command that moves
        // the brick, and a page keeps one row of overlap as the track stack does.
        let moves = |mv: NavMove, mods: craft::behavior::MoveMods| match mv {
            // Alt with Up/Down has no brick action (a brick cannot leave its pattern row), so take
            // those moves here and do nothing: they must not fall through to focus navigation.
            NavMove::Up | NavMove::Down if mods.fine => true,
            NavMove::Back | NavMove::Forward | NavMove::Up | NavMove::Down => !mods.fine,
            NavMove::PageUp | NavMove::PageDown | NavMove::Start | NavMove::End => true,
            _ => false,
        };
        while let Some((mv, mods)) = cx.intents().take_move_where(moves) {
            if mods.fine && matches!(mv, NavMove::Up | NavMove::Down) {
                continue;
            }
            let major = mods.by != Granularity::Unit || mods.lead;
            let step = match (mv, major) {
                (NavMove::Back, false) => CellMove::Prev,
                (NavMove::Back, true) => CellMove::PrevMajor,
                (NavMove::Forward, false) => CellMove::Next,
                (NavMove::Forward, true) => CellMove::NextMajor,
                (NavMove::Up, _) => CellMove::Up,
                (NavMove::Down, _) => CellMove::Down,
                (NavMove::Start | NavMove::End, _) => {
                    row = if mv == NavMove::Start { rows.first().copied() } else { rows.last().copied() }.unwrap_or(row);
                    continue;
                }
                (NavMove::PageUp | NavMove::PageDown, _) => {
                    let page = ((cx.content_rect.height() / self.row_h) as usize).saturating_sub(1).max(1);
                    let current = rows.iter().position(|candidate| *candidate == row).unwrap_or(0);
                    let target =
                        if mv == NavMove::PageUp { current.saturating_sub(page) } else { current.saturating_add(page).min(rows.len().saturating_sub(1)) };
                    row = rows.get(target).copied().unwrap_or(row);
                    continue;
                }
                _ => continue,
            };
            (at, row) = cell_cursor::step(at, row, step, self.divisions, &rows);
        }
        *self.cursor = (at, row);
    }

    fn access(&self, access: &mut Access, cx: &Cx<'_, Self>) {
        let rect = cx.rect;
        let left = rect.left() + self.header;
        let lane = Rect::from_min_max(pos2(left, rect.top()), rect.max);
        let first = (self.scroll / self.row_h).floor().max(0.0) as usize;
        let last = ((self.scroll + rect.height()) / self.row_h).ceil().max(0.0) as usize + 1;
        let shown = self.rows.min(last);
        for (i, brick) in self.project.bricks.iter().enumerate() {
            if brick.pattern < first || brick.pattern >= shown {
                continue;
            }
            let y = rect.top() + brick.pattern as f32 * self.row_h - self.scroll;
            let bounds = brick_rect(self.project, &self.view, left, i, brick, y, self.row_h, lane);
            if bounds.width() <= 0.5 {
                continue;
            }
            let node = access.node(PartKey::new("brick").at(i as u64), Role::LIST_ITEM);
            node.full_key(format!("playlist.patternBricks.brick{i}"));
            let pattern = self.project.patterns.get(brick.pattern).map_or("Pattern", |pattern| pattern.name.as_str());
            let place = place_words(&self.bars, grid::at(brick.start));
            node.name = Name::Text(format!("{pattern}, {place}, brick {}", i + 1));
            node.value("whole pattern".to_owned());
            node.description = brick.muted.then(|| "Muted".to_owned());
            let selected = Some(i) == self.selected;
            node.selected = Some(selected);
            node.flags = if selected { Flags::SELECTED } else { Flags::empty() };
            node.bounds(bounds);
        }
    }

    fn value_text(&self, _: &Cx<'_, Self>) -> Option<String> {
        Some(self.spoken())
    }

    fn finish(self, cx: Cx<'_, Self>) -> Response {
        *self.focused = cx.is_focused();
        *self.ringed = cx.focus_visible();
        cx.response.clone()
    }
}

fn reveal_bricks_cursor(app: &mut LoopcraftApp, rect: Rect, left: f32, row_h: f32, rows: usize, divisions: &dyn TimeDivisions) {
    if rows == 0 || rect.width() <= 0.0 || rect.height() <= 0.0 {
        return;
    }
    let (tick, row) = app.playlist.bricks_cursor;
    let row = row.min(rows - 1);
    let view = app.playlist.view;
    let span = view.time_at(rect.right() - left, 0.0) - view.start;
    let end = tick + divisions.cell_at(tick).duration;
    let view = &mut app.playlist.view;
    view.start = view.start.max(end - span).min(tick).max(Tick::ZERO);
    let top = row as f32 * row_h;
    let height = rect.height();
    let max_scroll = (rows as f32 * row_h - height).max(0.0);
    app.playlist.bricks_scroll = app.playlist.bricks_scroll.max(top + row_h - height).min(top).clamp(0.0, max_scroll);
    app.playlist.bricks_cursor.1 = row;
}

fn brick_at(project: &Project, pattern: usize, view: &TimeView, left: f32, x: f32) -> Option<usize> {
    project
        .bricks
        .iter()
        .enumerate()
        .rev()
        .find(|(i, brick)| {
            brick.pattern == pattern && {
                let (start, end) = brick_span(project, view, left, *i, brick);
                x >= start && x < end
            }
        })
        .map(|(i, _)| i)
}

/// The screen rectangles of the bricks in the project's stacking order, for a sweep.
fn brick_rects(project: &Project, view: &TimeView, left: f32, rect: Rect, scroll: f32, row_h: f32, lane: Rect) -> Vec<Rect> {
    project
        .bricks
        .iter()
        .enumerate()
        .map(|(i, brick)| {
            let y = rect.top() + brick.pattern as f32 * row_h - scroll;
            let shown = brick_rect(project, view, left, i, brick, y, row_h, lane);
            if shown.width() > 0.5 { shown } else { Rect::NOTHING }
        })
        .collect()
}

fn row_at(y: f32, top: f32, scroll: f32, row_h: f32, rows: usize) -> Option<usize> {
    let row = ((y + scroll - top) / row_h).floor();
    (row >= 0.0 && row < rows as f32).then_some(row as usize)
}

fn drag_params(mut params: Value, token: &str) -> Value {
    params["drag"] = json!(token);
    params
}

/// Draws the bricks area and runs its pointer gestures. `header` is the width of the track
/// headers above, so the two lanes share one time axis and one left edge.
pub(super) fn show(
    app: &mut LoopcraftApp,
    ui: &mut Ui,
    project: &Project,
    view: &TimeView,
    header: f32,
    tool: Tool,
    playhead: Option<Tick>,
    ppt: f32,
    targets: &SnapTargets,
    total_height: f32,
    divisions: &dyn TimeDivisions,
) {
    let env = Env::of(ui);
    let tokens = &env.tokens;
    let ppp = ui.ctx().pixels_per_point();
    let row_h = (tokens.size.control.sm + 4.0).max(16.0);
    let to_egui = |rgba: craft::theme::Rgba| Color32::from(craft::theme::Srgba::from(rgba));
    let lane_bg = to_egui(tokens.color.surface.lane);
    let panel_bg = to_egui(tokens.color.surface.panel);
    let line = to_egui(tokens.color.line.divider);
    let border = to_egui(tokens.color.line.border);
    let ink = to_egui(tokens.color.text.normal);
    let muted_ink = to_egui(tokens.color.text.muted);
    let accent = to_egui(tokens.color.accent.indicator);
    let selected = to_egui(tokens.color.state.selected);
    let loop_fill = accent.gamma_multiply(0.12);
    let select_fill = ink.gamma_multiply(0.08);

    // The clip lane uses this token as its snap reach and the same hairline stroke as its outline.
    let snap_reach = tokens.size.hit.target;
    let brick_edge = StrokeWidth::Hairline.points(tokens, ppp);
    let selected_edge = StrokeWidth::Medium.points(tokens, ppp);
    let handle_h = snap_reach;
    let least_tracks = TrackSizes::of(tokens).least * 2.0;
    let least_bricks = handle_h + row_h * 2.0;
    let most_bricks = (total_height - least_tracks).max(least_bricks);
    let default_height = handle_h + row_h * 5.0;
    let chosen_height = app.playlist.bricks_height.unwrap_or(default_height).clamp(least_bricks, most_bricks);

    // Craft measures a container's footer before its real pass. Reserve the room in both, but only
    // claim the widget in the real pass: an interactive ID seen twice in one pass draws egui's ID-clash
    // warning over the area whenever the layout changes (enabling the bricks or restoring the window).
    let (_, area) = ui.allocate_space(vec2(ui.available_width(), chosen_height));
    if !measure::effect(ui.ctx(), "playlist::bricks") {
        return;
    }
    let handle_rect = Rect::from_min_max(area.left_top(), pos2(area.right(), area.top() + handle_h));
    let rect = Rect::from_min_max(pos2(area.left(), area.top() + handle_h), area.max);
    let handle = ui.interact(handle_rect, ui.scope_id().with("playlist.patternBricks.resize"), Sense::click_and_drag());
    handle.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Splitter, true, "Resize pattern bricks"));
    let adjust = |delta: f32| {
        if delta == 0.0 {
            return None;
        }
        let track = (total_height - chosen_height).max(least_tracks);
        let row = [Segment::new(track, least_tracks, f32::INFINITY), Segment::new(chosen_height, least_bricks, f32::INFINITY)];
        resize(&row, 0, track + delta, Give::Pair).get(1).map(|height| height.clamp(least_bricks, most_bricks))
    };
    if handle.dragged() {
        if let Some(height) = adjust(handle.drag_delta().y) {
            app.playlist.bricks_height = Some(height);
        }
    }
    if handle.has_focus() {
        let step = ui.input(|i| {
            let (up, down) = (i.key_pressed(Key::ArrowUp), i.key_pressed(Key::ArrowDown));
            if up == down {
                0.0
            } else if down {
                row_h
            } else {
                -row_h
            }
        });
        if let Some(height) = adjust(step) {
            app.playlist.bricks_height = Some(height);
        }
    }
    if handle.clicked() || handle.dragged() {
        handle.request_focus();
    }
    if handle.hovered() || handle.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
    }
    let resize_look = resize_line_look(tokens);
    let handle_state = StateSet::new(
        State::Rest,
        Flags::empty(),
        StateMix::new(if handle.hovered() || handle.dragged() { 1.0 } else { 0.0 }, if handle.dragged() { 1.0 } else { 0.0 }, 0.0),
    );
    let (handle_width, handle_color) = if handle.hovered() || handle.dragged() {
        (handle_state.resolve(&resize_look.width), handle_state.resolve(&resize_look.line).egui())
    } else if handle.has_focus() {
        (resize_look.focus_width, resize_look.focus.egui())
    } else {
        (handle_state.resolve(&resize_look.width), handle_state.resolve(&resize_look.line).egui())
    };
    let painter = ui.painter().with_clip_rect(area);
    painter.rect_filled(area, 0.0, panel_bg);
    painter.line_segment([pos2(area.left(), area.top()), pos2(area.right(), area.top())], Stroke::new(handle_width, handle_color));
    if rect.width() <= header || rect.height() <= row_h * 0.5 {
        app.playlist.bricks_focused = false;
        app.playlist.bricks_ringed = false;
        return;
    }
    let left = rect.left() + header;
    let lane = Rect::from_min_max(pos2(left, rect.top()), rect.max);
    let rows = project.patterns.len();
    let content = rows as f32 * row_h;
    let max_scroll = (content - rect.height()).max(0.0);
    let mut scroll = app.playlist.bricks_scroll.clamp(0.0, max_scroll);
    app.playlist.bricks_cursor.1 = app.playlist.bricks_cursor.1.min(rows.saturating_sub(1));
    let cursor_before = app.playlist.bricks_cursor;
    let was_focused = app.playlist.bricks_focused;
    let mut focused = false;
    let mut ringed = false;
    let response = {
        let cursor = &mut app.playlist.bricks_cursor;
        BricksSurface {
            common: Common::new(),
            project,
            bars: project.bars(),
            cursor,
            focused: &mut focused,
            ringed: &mut ringed,
            selected: app.playlist.bricks_selected,
            divisions,
            rows,
            view: *view,
            scroll,
            row_h,
            header,
        }
        .label("Pattern bricks")
        .automation_key("playlist.patternBricks")
        .tooltip("Arrow keys move the cursor, Enter selects or places a brick, Delete removes the selected brick or the brick under the cursor, Alt+Left/Right moves it, and the line above resizes this area")
        .show_at(ui, rect)
    };
    app.playlist.bricks_focused = focused;
    app.playlist.bricks_ringed = ringed;
    if focused && (app.playlist.bricks_cursor != cursor_before || !was_focused) {
        reveal_bricks_cursor(app, rect, left, row_h, rows, divisions);
        scroll = app.playlist.bricks_scroll;
    }
    if response.hovered() {
        let wheel = ui.input(|i| i.smooth_scroll_delta.y);
        if wheel != 0.0 {
            scroll = (scroll - wheel).clamp(0.0, max_scroll);
            app.playlist.bricks_scroll = scroll;
        }
    }
    app.playlist.bricks_scroll = scroll;

    painter.rect_filled(lane, 0.0, lane_bg);
    // The loop region and time selection, as under the clip tracks above.
    let bands = app
        .session
        .loop_range
        .map(|(from, to)| (from, to, loop_fill))
        .into_iter()
        .chain(app.session.view.arrange.time.map(|(from, to)| (from, to, select_fill)));
    for (from, to, fill) in bands {
        let (x0, x1) = (view.x_of(grid::at(from), left), view.x_of(grid::at(to), left));
        let shown = Rect::from_x_y_ranges(x0.max(lane.left())..=x1.min(lane.right()), rect.y_range());
        if shown.width() > 0.0 {
            painter.rect_filled(shown, 0.0, fill);
        }
    }

    let first = (scroll / row_h).floor().max(0.0) as usize;
    let last = ((scroll + rect.height()) / row_h).ceil().max(0.0) as usize + 1;
    let shown = rows.min(last);
    for row in first..shown {
        let Some(pattern) = project.patterns.get(row) else { continue };
        let y = rect.top() + row as f32 * row_h - scroll;
        let row_rect = Rect::from_min_size(pos2(rect.left(), y), vec2(rect.width(), row_h));
        let head = Rect::from_min_size(row_rect.min, vec2(header, row_h));
        painter.rect_filled(head, 0.0, panel_bg);
        if !row.is_multiple_of(2) {
            painter.rect_filled(Rect::from_min_max(pos2(left, y), pos2(rect.right(), y + row_h)), 0.0, lane_bg.gamma_multiply(0.55));
        }
        if row == app.session.pattern {
            painter.rect_filled(head, 0.0, selected);
            painter.rect_filled(Rect::from_min_size(head.min, vec2(2.0, row_h)), 0.0, accent);
        }
        let swatch = Rect::from_min_size(pos2(head.left() + 7.0, y + (row_h - 8.0) * 0.5), vec2(8.0, 8.0));
        let [r, g, b] = pattern.color;
        painter.rect_filled(swatch, 2.0, Color32::from_rgb(r, g, b));
        let name = painter.layout_no_wrap(
            pattern.name.clone(),
            FontId::proportional((row_h * 0.58).max(10.0)),
            if row == app.session.pattern { ink } else { muted_ink },
        );
        let name_pos = pos2(head.left() + 21.0, y + row_h * 0.5 - name.size().y * 0.5);
        painter.with_clip_rect(head.shrink2(vec2(4.0, 0.0))).galley(name_pos, name, ink);
    }
    // Row separators go over the alternating lane tints, but under the bricks: a brick's own
    // hairline takes over on its edge, while the line still names the lane across empty space.
    for row in first..shown {
        let y = rect.top() + row as f32 * row_h - scroll;
        painter.line_segment([pos2(rect.left(), y + row_h), pos2(rect.right(), y + row_h)], Stroke::new(1.0, line));
    }
    // The same snap grid the clip lanes draw, from the same divisions and theme.
    painter.line_segment([pos2(left, rect.top()), pos2(left, rect.bottom())], Stroke::new(1.0, line));
    let mut grid = GridLines::screen(lane, Vec2::ZERO, lane, ppp);
    let visible = TimeRange::from_bounds(view.time_at(lane.left(), left), view.time_at(lane.right(), left));
    for grid_line in divisions.lines(visible, view.points_per_second, tokens.space.gap.inline, f32::INFINITY) {
        let x = view.x_of(grid_line.at, left);
        if (lane.left()..=lane.right()).contains(&x) {
            if grid_line.level == 0 {
                grid.x.major.push(f64::from(x));
            } else {
                grid.x.minor.push(f64::from(x));
            }
        }
    }
    painter.extend(grid_lines(&tokens, &grid, &GridInk::new(), ppp, lane));
    // Bricks themselves: solid in their pattern's colour, muted dimmed and marked. One pass over
    // the bricks keeps their project order (the stacking order) and avoids scanning every brick
    // once per visible row.
    for (i, brick) in project.bricks.iter().enumerate() {
        if brick.pattern < first || brick.pattern >= shown {
            continue;
        }
        let Some(pattern) = project.patterns.get(brick.pattern) else { continue };
        let y = rect.top() + brick.pattern as f32 * row_h - scroll;
        let [r, g, b] = pattern.color;
        let fill = Color32::from_rgb(r, g, b);
        let body = brick_rect(project, view, left, i, brick, y, row_h, lane);
        if body.width() <= 0.5 {
            continue;
        }
        painter.rect_filled(body, CornerRadius::ZERO, if brick.muted { fill.gamma_multiply(0.35) } else { fill });
        painter.rect_stroke(body, CornerRadius::ZERO, Stroke::new(brick_edge, border), StrokeKind::Inside);
        if brick.muted {
            let at = pos2(body.center().x, body.center().y);
            painter.text(at, Align2::CENTER_CENTER, "M", FontId::proportional(row_h * 0.55), muted_ink);
        }
    }
    // The selection draws over the bricks, so a selected brick behind another still reads as the
    // one the keyboard will move.
    if let Some(i) = app.playlist.bricks_selected
        && let Some(brick) = project.bricks.get(i)
        && brick.pattern >= first
        && brick.pattern < shown
    {
        let y = rect.top() + brick.pattern as f32 * row_h - scroll;
        let body = brick_rect(project, view, left, i, brick, y, row_h, lane);
        if body.width() > 0.5 {
            painter.rect_stroke(body, CornerRadius::ZERO, Stroke::new(selected_edge, ink), StrokeKind::Inside);
        }
    }
    if let Some(at) = playhead {
        let x = view.x_of(at, left);
        if x >= lane.left() && x <= lane.right() {
            painter.line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], Stroke::new(1.5, accent));
        }
    }
    if ringed {
        let (at, row) = app.playlist.bricks_cursor;
        let y = rect.top() + row as f32 * row_h - scroll;
        let band = Rect::from_min_max(pos2(left, y.max(rect.top())), pos2(lane.right(), (y + row_h).min(rect.bottom())));
        if band.height() > 0.0 {
            let axis = TimeAxis::new(*view, grid::format(), grid::at(MAX_TICK));
            if let Some(cell) = cell_cursor::outline(divisions, &axis, at, band) {
                let look = FocusLook::new(Stroke::new(tokens.stroke.focus, to_egui(tokens.color.line.focus)), 0.0);
                painter.extend(cell_cursor::outline_shapes(&look, cell, ppp));
            }
        }
    }

    // Pointer gestures. Draw/Paint move a brick they press and place on empty space; Delete
    // sweeps bricks away; Mute toggles the first brick it meets and paints that state on; the
    // right button always deletes, in every row, as it does on clips.
    let pointer = response.interact_pointer_pos();
    let primary = ui.input(|i| i.pointer.button_pressed(PointerButton::Primary));
    let primary_down = ui.input(|i| i.pointer.button_down(PointerButton::Primary));
    if !primary_down {
        app.playlist.brick_drag = None;
    }
    // Erasing reuses the clips' sweep: a secondary click removes the topmost brick, while a drag
    // (or Delete's primary button) sweeps the bricks its path crosses, under one gesture key.
    let mut lane_response = response.clone();
    lane_response.interact_rect = lane;
    let erase_buttons: &[PointerButton] = if tool == Tool::Delete { &[PointerButton::Secondary, PointerButton::Primary] } else { &[PointerButton::Secondary] };
    for press in widgets::Sweep::presses_on(ui, &lane_response, erase_buttons) {
        app.playlist.brick_gesture = app.playlist.brick_gesture.wrapping_add(1);
        let key = format!("bricks-erase-{}", app.playlist.brick_gesture);
        app.playlist.brick_sweep.press(ui, press, key);
    }
    let (sweeps, clicked, right) = app.playlist.brick_sweep.take(ui, &lane_response, app.gesture_escape);
    for sweep in sweeps {
        let rects = brick_rects(&app.session.project, view, left, rect, scroll, row_h, lane);
        let gone = widgets::swept_over(ui.ctx(), response.layer_id, &sweep.path, &rects);
        if !gone.is_empty() {
            app.playlist.bricks_selected = None;
            let _ = app.brick_command("playlist.removeBricks", drag_params(json!({"bricks": gone}), &sweep.key));
        }
    }
    let erase_click = |app: &mut LoopcraftApp, at: Pos2| {
        let Some(row) = row_at(at.y, rect.top(), scroll, row_h, rows) else { return };
        let Some(index) = brick_at(&app.session.project, row, view, left, at.x) else { return };
        app.playlist.bricks_selected = None;
        let _ = app.brick_command("playlist.removeBricks", json!({"bricks": [index]}));
    };
    if let Some(at) = right {
        erase_click(app, at);
    }
    if tool == Tool::Delete
        && let Some(at) = clicked
    {
        erase_click(app, at);
    }
    let token = |gesture: u64| format!("playlist.bricks-{gesture}");
    if let Some(pos) = pointer.filter(|pos| rect.contains(*pos)) {
        let in_lane = pos.x >= left;
        let row = row_at(pos.y, rect.top(), scroll, row_h, rows);
        if primary {
            response.request_focus();
        }
        if in_lane
            && (primary || right.is_some())
            && let Some(row) = row
        {
            app.playlist.bricks_cursor = (divisions.cell_at(view_tick(view, left, pos.x)).start, row);
        }
        if primary && in_lane {
            let Some(row) = row else { return };
            match tool {
                Tool::Draw | Tool::Paint => {
                    let from = view_tick(view, left, pos.x);
                    if let Some(index) = brick_at(project, row, view, left, pos.x) {
                        app.playlist.bricks_selected = Some(index);
                        app.playlist.brick_gesture = app.playlist.brick_gesture.wrapping_add(1);
                        let gesture = app.playlist.brick_gesture;
                        let Some(brick) = project.bricks.get(index) else { return };
                        app.playlist.brick_drag = Some(Drag { mode: Mode::Move { from }, pattern: row, start: brick.start, brick: index, gesture });
                        let _ = app.exec("pattern.select", json!({"pattern": row}));
                    } else {
                        // Place on the leftmost grid line, as a clip lane does on the same targets.
                        app.playlist.bricks_selected = None;
                        let start = super::ticks(snap_floor(targets, from));
                        app.playlist.brick_gesture = app.playlist.brick_gesture.wrapping_add(1);
                        let gesture = app.playlist.brick_gesture;
                        let mode = if tool == Tool::Paint { Mode::Paint { step: project.pattern_len(row).max(1), last: 0 } } else { Mode::Move { from } };
                        let added = app.brick_command("playlist.addBrick", drag_params(json!({"pattern": row, "start": start, "zoom": ppt}), &token(gesture)));
                        let brick = added.and_then(|out| out.get("brick").and_then(Value::as_u64)).and_then(|i| usize::try_from(i).ok());
                        if let Some(brick) = brick {
                            app.playlist.brick_drag = Some(Drag { mode, pattern: row, start, brick, gesture });
                        }
                    }
                }
                Tool::Delete => {}
                Tool::Mute => {
                    app.playlist.brick_gesture = app.playlist.brick_gesture.wrapping_add(1);
                    let gesture = app.playlist.brick_gesture;
                    app.playlist.brick_drag = Some(Drag { mode: Mode::Mute { on: None }, pattern: row, start: 0, brick: 0, gesture });
                    mute_at(app, project, view, left, pos, row, None, Some(&token(gesture)));
                }
                Tool::Select | Tool::Slice => {
                    app.playlist.bricks_selected = brick_at(project, row, view, left, pos.x);
                    let _ = app.exec("pattern.select", json!({"pattern": row}));
                }
            }
        }
    }
    if let Some(drag) = app.playlist.brick_drag {
        let live = if drag.gesture == app.playlist.brick_gesture { primary_down } else { false };
        if live {
            if let Some(pos) = pointer {
                let x = pos.x.clamp(lane.left(), lane.right());
                match drag.mode {
                    Mode::Move { from } => {
                        let target = moved_start(targets, view, drag.start, from, view_tick(view, left, x), snap_reach);
                        if project.bricks.get(drag.brick).is_some_and(|b| b.pattern == drag.pattern && b.start != target) {
                            let _ = app.brick_command(
                                "playlist.moveBrick",
                                drag_params(json!({"brick": drag.brick, "start": target, "zoom": ppt}), &token(drag.gesture)),
                            );
                        }
                    }
                    Mode::Paint { step, mut last } => {
                        let pointer = view_tick(view, left, x);
                        let origin = grid::at(drag.start);
                        let reached = (pointer.0 - origin.0).div_euclid(grid::at(step).0);
                        for start in paint_starts(project, drag.pattern, drag.start, step, &mut last, reached) {
                            let _ = app.brick_command(
                                "playlist.addBrick",
                                drag_params(json!({"pattern": drag.pattern, "start": start, "zoom": ppt}), &token(drag.gesture)),
                            );
                        }
                        if let Some(held) = app.playlist.brick_drag.as_mut()
                            && let Mode::Paint { last: held_last, .. } = &mut held.mode
                        {
                            *held_last = last;
                        }
                    }
                    Mode::Mute { on } => {
                        if let Some(row) = row_at(pos.y, rect.top(), scroll, row_h, rows) {
                            let desired = on.or_else(|| brick_at(project, row, view, left, pos.x).and_then(|i| project.bricks.get(i)).map(|b| !b.muted));
                            mute_at(app, project, view, left, pos, row, desired, Some(&token(drag.gesture)));
                            if let Some(current) = app.playlist.brick_drag.as_mut()
                                && let Mode::Mute { on: state } = &mut current.mode
                            {
                                *state = desired;
                            }
                        }
                    }
                }
            }
        } else {
            app.playlist.brick_drag = None;
        }
    }
    // Header clicks pick the pattern; a double-click opens it for editing.
    if response.double_clicked()
        && let Some(pos) = pointer.filter(|pos| pos.x < left)
        && let Some(row) = row_at(pos.y, rect.top(), scroll, row_h, rows)
    {
        open_pattern(app, project, row, None);
    } else if response.clicked()
        && let Some(pos) = pointer.filter(|pos| pos.x < left)
        && let Some(row) = row_at(pos.y, rect.top(), scroll, row_h, rows)
    {
        let _ = app.exec("pattern.select", json!({"pattern": row}));
    }
}

fn view_tick(view: &TimeView, left: f32, x: f32) -> Tick {
    view.time_at(x, left)
}

fn mute_at(app: &mut LoopcraftApp, project: &Project, view: &TimeView, left: f32, pos: Pos2, row: usize, on: Option<bool>, token: Option<&str>) {
    let Some(index) = brick_at(project, row, view, left, pos.x) else { return };
    let Some(brick) = project.bricks.get(index) else { return };
    let wanted = on.unwrap_or(!brick.muted);
    if brick.muted != wanted {
        let params = token.map_or_else(|| json!({"bricks": [index], "muted": wanted}), |token| drag_params(json!({"bricks": [index], "muted": wanted}), token));
        let _ = app.brick_command("playlist.muteBricks", params);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use loopcraft_engine::views::Snap;
    use loopcraft_project::PatternBrick;
    use std::sync::Arc;

    #[test]
    fn a_brush_lays_a_brick_length_apart_and_skips_a_start_that_holds_one() {
        let mut project = Project::default();
        project.patterns[0].bars = 2;
        let step = project.pattern_len(0);
        project.bricks.push(PatternBrick { pattern: 0, start: step, muted: false });
        let mut last = 0;
        assert_eq!(paint_starts(&project, 0, 0, step, &mut last, 2), [step * 2]);
        assert_eq!(last, 2);
    }

    #[test]
    fn the_last_brick_in_the_stacking_order_is_the_one_under_the_pointer() {
        let mut project = Project::default();
        project.patterns[0].bars = 2;
        project.bricks.push(PatternBrick { pattern: 0, start: 0, muted: false });
        project.bricks.push(PatternBrick { pattern: 0, start: 384, muted: false });
        let view = TimeView::new(Tick::ZERO, 100.0);
        // Tick 500 lies in both overlapping bricks; the later one receives the click.
        assert_eq!(brick_at(&project, 0, &view, 0.0, view.x_of(grid::at(500), 0.0)), Some(1));
    }

    #[test]
    fn a_press_does_not_move_a_brick_before_the_pointer_does() {
        let project = Project::default();
        let mut targets = SnapTargets::new();
        targets.grid(Arc::new(grid::MusicGrid::song(&project, Snap::HalfBeat, 1.0)));
        let view = TimeView::new(Tick::ZERO, 100.0);
        let start = 288;
        let from = grid::at(330);
        assert_eq!(moved_start(&targets, &view, start, from, from, 0.0), start);
        assert_eq!(moved_start(&targets, &view, start, from, from + grid::at(48), 0.0), start + 48);
    }
}
