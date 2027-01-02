//! Momentary audition of the sounding notes at one time in the score.
//! Own the whole press, including its release if Alt comes up first.
use super::*;
use craft::behavior::{CursorIcon, CursorPriority};

pub(super) struct Audition {
    within: (usize, usize, u64, Tool, bool),
    source: Input,
    frame: u64,
    pub tick: u32,
    pub keys: Vec<u8>,
    pub indexes: Vec<usize>,
    settle: Option<f64>,
}

impl Audition {
    pub(super) fn pitches(&self) -> String {
        if self.keys.is_empty() { "Rest".to_owned() } else { self.keys.iter().map(|&k| key_name(k)).collect::<Vec<_>>().join("  ") }
    }
}

#[derive(Clone, Copy)]
enum Input {
    Pointer { button: PointerButton, origin: f32, solo: Option<usize> },
    Keyboard { until: f64 },
}

fn target(app: &LoopcraftApp) -> (usize, usize, u64, Tool, bool) {
    let (s, piano) = (&app.session, &app.session.view.piano);
    (s.channel, s.pattern, s.revision, piano.tool, piano.scrub)
}

fn play(app: &mut LoopcraftApp, ui: &Ui, notes: &[Note], input: Input, tick: u32, index: Option<usize>) {
    let Some(reply) = app.exec("pianoRoll.scrub", json!({"tick":tick, "index":index})) else {
        app.stop_scrub();
        return;
    };
    let indexes = indexes_of(&reply);
    let mut keys: Vec<_> = indexes.iter().filter_map(|&i| notes.get(i).map(|n| n.key)).collect();
    keys.sort_unstable();
    keys.dedup();
    let settle = (reply["crossed"] == true).then_some(app.now + f64::from(loopcraft_audio::SCRUB_PREVIEW_SECS));
    let current = Audition { within: target(app), source: input, frame: ui.ctx().cumulative_frame_nr(), tick, keys, indexes, settle };
    if matches!(input, Input::Keyboard { .. }) {
        announce(ui.ctx(), current.pitches(), Politeness::Polite);
    }
    app.piano.scrubbing = Some(current);
    ui.ctx().request_repaint();
}

pub(super) fn keyboard(app: &mut LoopcraftApp, ui: &Ui, notes: &[Note]) {
    let tick = ticks(app.piano.cursor.0);
    play(app, ui, notes, Input::Keyboard { until: app.now + 0.18 }, tick, None);
}

/// The ruler, lit keys and pitch readout must show the same moment in the
/// score that the instrument is playing, even on consecutive move events.
pub(super) fn advance(app: &mut LoopcraftApp, ui: &Ui, notes: &[Note]) {
    let Some(current) = &app.piano.scrubbing else { return };
    if !app.session.is_scrubbing() {
        app.piano.scrubbing = None;
        return;
    }
    let Input::Pointer { button, origin, solo } = current.source else { return };
    if current.within != target(app) || app.gesture_escape || current.frame == ui.ctx().cumulative_frame_nr() {
        return;
    }
    let Some(grid) = &app.piano.painted else { return };
    let slop = ui.ctx().options(|o| o.input_options.max_click_dist);
    let mut turns = Vec::new();
    ui.input(|i| {
        let Some(pos) = i.pointer.interact_pos().filter(|_| i.focused && i.pointer.button_down(button)) else { return };
        let moves = i.raw.events.iter().filter_map(|e| match e {
            egui::Event::PointerMoved(pos) => Some(pos.x),
            _ => None,
        });
        let (mut previous, mut at) = (current.tick, current.tick);
        let mut single = solo.is_some();
        for x in moves.chain([pos.x]) {
            // Keep the press as the start of the sweep until the click becomes a drag.
            if single && (x - origin).abs() <= slop {
                continue;
            }
            single = false;
            let tick = grid.tick(x).clamp(0., MAX_TICK as f32) as u32;
            if tick == at {
                continue;
            }
            // The engine hears everything along a straight run. Preserve
            // its turning points even when the cursor ends where it began.
            if previous != at && (at > previous) != (tick > at) {
                turns.push(at);
            }
            (previous, at) = (at, tick);
        }
        if !single && (!turns.is_empty() || at != current.tick || solo.is_some() || current.settle.is_some_and(|until| app.now >= until)) {
            turns.push(at);
        }
    });
    for tick in turns {
        play(app, ui, notes, Input::Pointer { button, origin, solo: None }, tick, None);
        if app.piano.scrubbing.is_none() {
            break;
        }
    }
}

pub(super) fn pointer(
    app: &mut LoopcraftApp,
    ui: &Ui,
    resp: &egui::Response,
    notes: &[Note],
    note_rect: impl Fn(&Note) -> Rect,
    tick_of: impl Fn(f32) -> f32,
) -> bool {
    let set = &app.session.view.piano;
    if set.scrub && resp.hovered() && ui.input(|i| i.pointer.hover_pos().is_some_and(|p| resp.interact_rect.contains(p))) {
        craft::ui::runtime::cursor::request(ui.ctx(), CursorIcon::Crosshair.into(), CursorPriority::Part);
    }
    let tick = |x: f32| tick_of(x).clamp(0., MAX_TICK as f32) as u32;
    let press = widgets::Sweep::presses_on(ui, resp, &[PointerButton::Primary, PointerButton::Secondary]).into_iter().find(|press| {
        !press.modifiers.command
            && match press.button {
                PointerButton::Primary => set.scrub,
                PointerButton::Secondary => set.scrub || (set.tool == Tool::Draw && press.modifiers.alt),
                _ => false,
            }
    });
    if let Some(press) = press {
        let solo = (press.button == PointerButton::Primary).then(|| notes.iter().rposition(|n| note_rect(n).contains(press.at))).flatten();
        let source = Input::Pointer { button: press.button, origin: press.at.x, solo };
        resp.request_focus();
        // The other button can still own a resize or a sounding preview.
        // Its eventual release belongs to the scrub, so end that edit now.
        app.cancel_roll_drag();
        play(app, ui, notes, source, tick(press.at.x), solo);
    }
    let Some(current) = &app.piano.scrubbing else { return press.is_some() };
    let Input::Pointer { button, .. } = current.source else { return false };
    if current.within != target(app) || app.gesture_escape || ui.input(|i| !i.focused || !i.pointer.button_down(button)) {
        app.stop_scrub();
        return true;
    }
    craft::ui::runtime::cursor::request(ui.ctx(), CursorIcon::Crosshair.into(), CursorPriority::Drag);
    true
}

impl LoopcraftApp {
    pub(crate) fn stop_scrub(&mut self) {
        if self.piano.scrubbing.take().is_some() && self.session.is_scrubbing() {
            self.exec("pianoRoll.scrub", json!({"stop":true}));
        }
    }
}

/// A hidden or closed roll never sees its button come back up.
pub(super) fn release(app: &mut LoopcraftApp, ui: &Ui) {
    let Some(scrub) = &app.piano.scrubbing else { return };
    let (ended, wake) = match scrub.source {
        Input::Pointer { button, .. } => (ui.input(|i| !i.pointer.button_down(button)), scrub.settle),
        Input::Keyboard { until } => (app.now >= until || !app.piano.on_grid, Some(until)),
    };
    if ended || app.gesture_escape || !app.session.view.piano_roll || app.piano.grid_bounds.is_none() || scrub.within != target(app) || ui.input(|i| !i.focused)
    {
        app.stop_scrub();
        ui.ctx().request_repaint();
    } else if let Some(at) = wake {
        ui.ctx().request_repaint_after_secs((at - app.now).max(0.) as f32);
    }
}
