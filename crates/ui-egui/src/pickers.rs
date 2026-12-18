//! The pickers and the small tool windows of the View and Options menus: the plugin and project
//! pickers (overlays over the whole window), the generators and effects in use, the performance
//! monitor, the toolbar list, the debugging log and the script output (drawn by `scripts.rs`).
//! Also what the menus ask of the windows that are open: closing the ones behind and tiling the
//! plugin editors.
//!
//! Which of them is open is the engine's to say (`view.tools` in `engine.inspect`, see
//! `loopcraft_engine::views`); nothing here keeps state of its own.

use egui::{Align2, Color32, Rect, Sense, Ui, pos2, vec2};
use loopcraft_engine::views::{self, Arrange, Picker, Tools};
use loopcraft_project::PluginKind;
use serde_json::{Value, json};

use crate::theme as t;
use crate::widgets::{self, LINE};
use crate::{LoopcraftApp, Panel, PluginTarget, mixer, workspace};

pub(crate) const PAD: f32 = 12.0;
/// A plugin's key in the plugin picker, and the space between two.
const CELL: egui::Vec2 = vec2(150.0, 30.0);
const GAP: f32 = 6.0;

/// The tool windows, in the order they cascade.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tool {
    Generators,
    Effects,
    Performance,
    Toolbars,
    Log,
    Scripts,
}

impl Tool {
    const ALL: [Tool; 6] = [Tool::Generators, Tool::Effects, Tool::Performance, Tool::Toolbars, Tool::Log, Tool::Scripts];

    /// The window's automation prefix and egui id.
    fn id(self) -> &'static str {
        match self {
            Tool::Generators => "generators",
            Tool::Effects => "effects",
            Tool::Performance => "performance",
            Tool::Toolbars => "toolbars",
            Tool::Log => "log",
            Tool::Scripts => "scripts",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Tool::Generators => crate::i18n::tl!("Generators in use"),
            Tool::Effects => crate::i18n::tl!("Effects in use"),
            Tool::Performance => crate::i18n::tl!("Performance monitor"),
            Tool::Toolbars => crate::i18n::tl!("Toolbars"),
            Tool::Log => crate::i18n::tl!("Debugging log"),
            Tool::Scripts => crate::i18n::tl!("Script output"),
        }
    }

    fn size(self) -> egui::Vec2 {
        match self {
            Tool::Generators | Tool::Effects => vec2(320.0, 250.0),
            Tool::Performance => vec2(340.0, 300.0),
            Tool::Toolbars => vec2(280.0, views::TOOLBARS.len() as f32 * LINE + 2.0 * PAD + 16.0),
            Tool::Log => vec2(620.0, 330.0),
            Tool::Scripts => vec2(680.0, 440.0),
        }
    }

    fn open(self, tools: &mut Tools) -> &mut bool {
        match self {
            Tool::Generators => &mut tools.generators,
            Tool::Effects => &mut tools.effects,
            Tool::Performance => &mut tools.performance,
            Tool::Toolbars => &mut tools.toolbars,
            Tool::Log => &mut tools.log,
            Tool::Scripts => &mut tools.script_output,
        }
    }

    fn egui_id(self) -> egui::Id {
        egui::Id::unique(("tool", self.id()))
    }
}

pub fn show(app: &mut LoopcraftApp, ctx: &egui::Context, workspace: Rect, frame: egui::Frame) {
    match app.session.view.tools.arrange.take() {
        Some(Arrange::CloseUnfocused) => close_unfocused(app, ctx),
        Some(Arrange::AlignEditors) => align_editors(app, ctx, workspace),
        Some(Arrange::ClosePlugins) => app.plugin_windows.clear(),
        None => {}
    }
    for (n, tool) in Tool::ALL.into_iter().enumerate() {
        if !*tool.open(&mut app.session.view.tools) {
            continue;
        }
        let at = workspace.min + vec2(36.0, 36.0) + vec2(30.0, 30.0) * n as f32;
        if !widgets::window(app, ctx, tool.egui_id(), tool.title(), at, workspace, frame, |app, ui| body(app, ui, tool)) {
            *tool.open(&mut app.session.view.tools) = false;
        }
    }
    overlay(app, ctx);
}

/// A tool window's body of `size`: a well set into the window. Returns the room inside it.
pub(crate) fn well(ui: &mut Ui, size: egui::Vec2) -> Rect {
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, egui::CornerRadius { nw: 0, ne: 0, sw: 4, se: 4 }, t::RACK());
    let panel = rect.shrink(PAD);
    widgets::sunken(p, panel, 4.0, t::INSET());
    panel.shrink(8.0)
}

fn body(app: &mut LoopcraftApp, ui: &mut Ui, tool: Tool) {
    let area = well(ui, tool.size());
    match tool {
        Tool::Generators | Tool::Effects => in_use(app, ui, area, tool),
        Tool::Performance => performance(app, ui, area),
        Tool::Toolbars => toolbars(app, ui, area),
        Tool::Log => log(app, ui, area),
        Tool::Scripts => crate::scripts::body(app, ui, area),
    }
}

/// A line that can be clicked: it lights under the pointer, and `current` marks it.
pub(crate) fn row(app: &mut LoopcraftApp, ui: &Ui, id: &str, rect: Rect, current: bool, hint: &str) -> egui::Response {
    let resp = widgets::hit(app, ui, id, rect, Sense::click(), hint);
    let p = ui.painter();
    let lit = widgets::hover(p, &resp);
    let face = rect.shrink2(vec2(0.0, 1.0));
    if current {
        p.rect_filled(face, 3.0, t::ACCENT().gamma_multiply(0.22));
        p.rect_filled(Rect::from_min_size(face.min + vec2(0.0, 2.0), vec2(2.5, face.height() - 4.0)), 1.0, t::ACCENT());
    } else if lit > 0.02 {
        p.rect_filled(face, 3.0, t::TEXT().gamma_multiply(0.09 * lit));
    }
    resp
}

/// `name` on the leading edge of `rect` and `detail`, dimmer, on its trailing edge.
pub(crate) fn pair(p: &egui::Painter, rect: Rect, name: &str, detail: &str) {
    let rtl = crate::i18n::is_rtl();
    let detail_shown = crate::i18n::display(detail);
    if rtl {
        let (right, left) = rect.shrink2(vec2(8.0, 0.0)).split_left_right_at_fraction(0.44);
        p.with_clip_rect(right).text(right.left_center(), Align2::LEFT_CENTER, detail_shown.as_ref(), t::font(11.0), t::TEXT_DIM());
        widgets::label(p, left, name, 12.0, t::TEXT());
    } else {
        let (left, right) = rect.shrink2(vec2(8.0, 0.0)).split_left_right_at_fraction(0.56);
        widgets::label(p, left, name, 12.0, t::TEXT());
        p.with_clip_rect(right).text(right.right_center(), Align2::RIGHT_CENTER, detail_shown.as_ref(), t::font(11.0), t::TEXT_DIM());
    }
}

/// The instruments (a line per channel) or the effects (a line per slot) of the project. A click
/// opens that plugin's editor.
fn in_use(app: &mut LoopcraftApp, ui: &mut Ui, area: Rect, tool: Tool) {
    let project = app.session.project.clone();
    let lines: Vec<(PluginTarget, String, PluginKind)> = if tool == Tool::Generators {
        project.channels.iter().map(|ch| (PluginTarget::Channel(ch.id), ch.name.clone(), ch.plugin.kind)).collect()
    } else {
        let slots = |i: usize, insert: &loopcraft_project::Insert| -> Vec<(PluginTarget, String, PluginKind)> {
            let name = mixer::insert_name(&app.session, i);
            insert
                .effects
                .iter()
                .enumerate()
                .map(|(slot, fx)| {
                    (
                        PluginTarget::Effect(i, slot),
                        crate::i18n::fmt("{name}, slot {slot}", &[("name", &name), ("slot", &(slot + 1).to_string())]),
                        fx.plugin.kind,
                    )
                })
                .collect()
        };
        project.mixer.iter().enumerate().flat_map(|(i, insert)| slots(i, insert)).collect()
    };
    if lines.is_empty() {
        let none = if tool == Tool::Generators {
            crate::i18n::tl!("This project has no channels.")
        } else {
            crate::i18n::tl!("No mixer track of this project has an effect.")
        };
        widgets::label(ui.painter(), Rect::from_min_size(area.min, vec2(area.width(), LINE)), none, 12.0, t::TEXT_DIM());
        return;
    }
    let prefix = tool.id();
    widgets::list(app, ui, &format!("{prefix}.list"), area, lines.len(), |app, ui, n, line| {
        let Some((target, name, kind)) = lines.get(n) else { return };
        if row(app, ui, &format!("{prefix}.{n}"), line, app.plugin_windows.contains(target), crate::i18n::tl!("Open this plugin's editor")).clicked() {
            app.open_plugin(*target);
        }
        pair(ui.painter(), line, name, crate::i18n::t(kind.label()));
    });
}

/// How busy the audio thread is, what it is playing through, and where the effects are. Each
/// read-out is registered (`performance.load`, `.peak`, `.voices`, `.output`, `.contended`,
/// `.allocations`), so that it can be pointed at, and read by a screen reader.
fn performance(app: &mut LoopcraftApp, ui: &mut Ui, area: Rect) {
    let rtl = crate::i18n::is_rtl();
    let (load, voices, rate) = (app.heard.load, app.heard.voices, app.heard.sample_rate);
    let p = ui.painter().clone();
    let mut y = area.top();
    let mut next = |caption: &str| {
        let line = Rect::from_min_size(pos2(area.left(), y), vec2(area.width(), LINE));
        y += LINE + 4.0;
        widgets::label(&p, line, caption, 12.0, t::TEXT());
        if rtl {
            Rect::from_min_max(line.min, pos2(line.right() - 92.0, line.bottom()))
        } else {
            Rect::from_min_max(pos2(line.left() + 92.0, line.top()), line.max)
        }
    };

    // The load as a bar: green with room to spare, amber when it gets tight, red when blocks arrive late.
    let color = |load: f32| if load >= 1.0 { t::RECORD() } else { widgets::mix(t::METER_LOW(), t::METER_HIGH(), (load - 0.5) * 2.0) };
    let audio_load = crate::i18n::tl!("Audio load");
    let line = next(audio_load);
    let average = format!("{:.0}%", load.average * 100.0);
    widgets::readout(
        app,
        ui,
        "performance.load",
        line,
        audio_load,
        &average,
        crate::i18n::tl!("Audio load: the share of its time the engine takes to make the sound; the mark is the peak"),
    );
    let (bar, read_out) = if rtl {
        let (r, b) = line.split_left_right_at_x(line.left() + 48.0);
        (b, r)
    } else {
        line.split_left_right_at_x(area.right() - 48.0)
    };
    let groove = bar.shrink2(vec2(0.0, 7.0));
    widgets::sunken(&p, groove, 2.0, t::FADER_SLOT());
    let inner = groove.shrink(1.5);
    let x_of = |load: f32| inner.left() + inner.width() * load.clamp(0.0, 1.0);
    p.rect_filled(Rect::from_min_max(inner.min, pos2(x_of(load.average), inner.bottom())), 1.0, color(load.average));
    p.vline(x_of(load.peak), inner.y_range(), egui::Stroke::new(1.5, color(load.peak)));
    if rtl {
        p.text(read_out.left_center(), Align2::LEFT_CENTER, average, t::display(12.0), t::TEXT());
    } else {
        p.text(read_out.right_center(), Align2::RIGHT_CENTER, average, t::display(12.0), t::TEXT());
    }

    let block_ms = load.block as f32 * 1000.0 / rate.max(1.0);
    let output = if load.block == 0 {
        crate::i18n::fmt("{rate} Hz", &[("rate", &format!("{rate:.0}"))])
    } else {
        crate::i18n::fmt(
            "{rate} Hz, {frames} frames ({ms} ms)",
            &[("rate", &format!("{rate:.0}")), ("frames", &load.block.to_string()), ("ms", &format!("{block_ms:.1}"))],
        )
    };
    // The last two stand still on a healthy engine once it is warm: a block the callback could not
    // render because the renderer was held, and memory asked for on the render path, can each be heard.
    let read_outs = [
        (
            "peak",
            crate::i18n::tl!("Peak load"),
            format!("{:.0}%", load.peak * 100.0),
            crate::i18n::tl!("Peak load: the most a block has taken; at 100% it came late and can be heard"),
        ),
        ("voices", crate::i18n::tl!("Voices"), voices.to_string(), crate::i18n::tl!("Voices: the notes and audio clips sounding now")),
        ("output", crate::i18n::tl!("Output"), output, crate::i18n::tl!("Output: the device's sample rate and the size of the blocks it asks for")),
        (
            "contended",
            crate::i18n::tl!("Contended blocks"),
            load.contended.to_string(),
            crate::i18n::tl!("Contended blocks: blocks left silent because the engine was held; it stands still on a healthy engine"),
        ),
        (
            "allocations",
            crate::i18n::tl!("Allocation events"),
            load.allocations.to_string(),
            crate::i18n::tl!("Allocation events: memory asked for while making sound; it stands still once the engine is warm"),
        ),
    ];
    for (id, caption, value, hint) in read_outs {
        let line = next(caption);
        widgets::lcd(&p, line, &value, 12.0, t::TEXT(), Align2::LEFT_CENTER);
        widgets::readout(app, ui, &format!("performance.{id}"), line, caption, &value, hint);
    }

    let project = app.session.project.clone();
    let busy: Vec<(usize, usize)> = project.mixer.iter().enumerate().filter(|(_, m)| !m.effects.is_empty()).map(|(i, m)| (i, m.effects.len())).collect();
    let head = next(if busy.is_empty() { crate::i18n::tl!("No effects in the mixer") } else { crate::i18n::tl!("Effects by mixer track") });
    widgets::list(app, ui, "performance.list", Rect::from_min_max(pos2(area.left(), head.bottom()), area.max), busy.len(), |app, ui, n, line| {
        let Some(&(insert, count)) = busy.get(n) else { return };
        if row(app, ui, &format!("performance.insert{insert}"), line, app.session.insert == insert, crate::i18n::tl!("Select this mixer track")).clicked() {
            app.exec("mixer.select", json!({"insert": insert}));
        }
        let fx = crate::i18n::trn(count as u64, "{n} effect", "{n} effects");
        pair(ui.painter(), line, &mixer::insert_name(&app.session, insert), &fx);
    });
    // The read-outs move while nothing else does.
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(150));
}

/// A light per toolbar group: the lit ones are on the toolbar.
fn toolbars(app: &mut LoopcraftApp, ui: &mut Ui, area: Rect) {
    let rtl = crate::i18n::is_rtl();
    widgets::list(app, ui, "toolbars.list", area, views::TOOLBARS.len(), |app, ui, n, line| {
        let Some(&(id, name)) = views::TOOLBARS.get(n) else { return };
        let (lamp, text) = if rtl {
            (
                Rect::from_min_size(pos2(line.right() - LINE, line.top()), vec2(LINE, LINE)),
                Rect::from_min_max(line.min, pos2(line.right() - LINE - 6.0, line.bottom())),
            )
        } else {
            (Rect::from_min_size(line.min, vec2(LINE, LINE)), Rect::from_min_max(pos2(line.left() + LINE + 6.0, line.top()), line.max))
        };
        if widgets::led(
            app,
            ui,
            &format!("toolbars.{id}"),
            lamp,
            loopcraft_engine::prefs::toolbar_shown(id),
            crate::i18n::tl!("Show this group on the toolbar"),
        )
        .clicked()
        {
            app.exec("view.toolbars", json!({"group": id}));
        }
        widgets::label(ui.painter(), text, crate::i18n::t(name), 12.0, t::TEXT());
    });
}

/// The commands that ran last, newest first: what each was given and how it ended.
fn log(app: &mut LoopcraftApp, ui: &mut Ui, area: Rect) {
    let entries: Vec<views::LogEntry> = app.session.log().iter().rev().cloned().collect();
    let (lines, foot) = area.split_top_bottom_at_y(area.bottom() - 30.0);
    let ok = crate::i18n::tl!("ok");
    widgets::list(app, ui, "log.list", lines, entries.len(), |app, ui, n, line| {
        let Some(entry) = entries.get(n) else { return };
        let outcome = entry.error.as_deref().unwrap_or(ok);
        // The whole of a line that does not fit reads in the hint bar.
        widgets::hit(app, ui, &format!("log.{n}"), line, Sense::hover(), &format!("{} {}: {outcome}", entry.command, entry.params));
        let p = ui.painter();
        let (command, rest) = line.shrink2(vec2(6.0, 0.0)).split_left_right_at_x(line.left() + 170.0);
        let (params, result) = rest.split_left_right_at_fraction(0.5);
        let times = if entry.count > 1 { format!("{} ×{}", entry.command, entry.count) } else { entry.command.clone() };
        widgets::label(p, command.with_max_x(command.right() - 6.0), &times, 12.0, t::TEXT());
        widgets::label(p, params.with_max_x(params.right() - 8.0), &entry.params, 11.0, t::TEXT_DIM());
        widgets::label(p, result, outcome, 11.0, if entry.error.is_some() { t::RECORD() } else { t::LED() });
    });
    let failed = entries.iter().filter(|e| e.error.is_some()).count();
    let head = crate::i18n::trn(entries.len() as u64, "{n} command", "{n} commands");
    let count = crate::i18n::fmt("{commands}, {failed} failed", &[("commands", &head), ("failed", &failed.to_string())]);
    let rtl = crate::i18n::is_rtl();
    let (summary, clear) = if rtl {
        let c = Rect::from_min_max(pos2(foot.left(), foot.bottom() - 24.0), pos2(foot.left() + 88.0, foot.bottom()));
        (foot.with_min_x(c.right() + 8.0).with_min_y(foot.bottom() - 24.0), c)
    } else {
        (foot.with_min_y(foot.bottom() - 24.0), Rect::from_min_max(pos2(foot.right() - 88.0, foot.bottom() - 24.0), foot.max))
    };
    widgets::label(ui.painter(), summary, &count, 11.0, t::TEXT_DIM());
    if widgets::text_button(app, ui, "log.clear", clear, crate::i18n::tl!("Clear"), false, crate::i18n::tl!("Forget the commands listed here")) {
        app.exec("options.log", json!({"clear": true}));
    }
}

/// The open picker: the whole window dims and a panel in the middle lists what can be picked,
/// narrowed by its search box. A pick, Esc or a click beside the panel closes it.
fn overlay(app: &mut LoopcraftApp, ctx: &egui::Context) {
    let Some(picker) = app.session.view.tools.picker else { return };
    let full = ctx.content_rect();
    let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    egui::Area::new(egui::Id::unique("picker")).order(egui::Order::Foreground).fixed_pos(full.min).show(ctx, |ui| {
        ui.allocate_exact_size(full.size(), Sense::hover());
        close |= widgets::hit(app, ui, "picker.backdrop", full, Sense::click(), crate::i18n::tl!("Click beside the picker to close it (Esc)")).clicked();
        let p = ui.painter().clone();
        p.rect_filled(full, 0.0, Color32::from_black_alpha(150));
        let panel = Rect::from_center_size(full.center(), vec2((full.width() - 80.0).clamp(320.0, 980.0), (full.height() - 100.0).clamp(240.0, 560.0)));
        // The panel takes the clicks that land on it, so only the dimmed part closes.
        ui.interact(panel, egui::Id::unique("picker.panel"), Sense::CLICK);
        for (grow, alpha) in [(6.0, 18), (3.0, 30), (1.0, 46)] {
            p.rect_filled(panel.expand(grow).translate(vec2(0.0, 3.0)), 5.0 + grow, Color32::from_black_alpha(alpha));
        }
        p.rect_filled(panel, 5.0, t::RACK());
        p.rect_stroke(panel, 5.0, t::line(t::BORDER()), egui::StrokeKind::Inside);
        let inner = panel.shrink(PAD);

        let rtl = crate::i18n::is_rtl();
        let (head, rest) = inner.split_top_bottom_at_y(inner.top() + 26.0);
        let title = if picker == Picker::Plugin { crate::i18n::tl!("Plugin picker") } else { crate::i18n::tl!("Project picker") };
        let title_shown = crate::i18n::display(title).into_owned();
        let well = if rtl {
            p.text(head.right_center(), Align2::RIGHT_CENTER, title_shown, t::display(t::TITLE), t::TEXT());
            Rect::from_min_max(head.min, pos2(head.left() + 260.0, head.bottom()))
        } else {
            p.text(head.left_center(), Align2::LEFT_CENTER, title_shown, t::display(t::TITLE), t::TEXT());
            Rect::from_min_max(pos2(head.right() - 260.0, head.top()), head.max)
        };
        widgets::sunken(&p, well, 3.0, t::INSET_DARK());
        let field = well.shrink2(vec2(8.0, 0.0));
        let mut typed = ui.new_child(egui::UiBuilder::new().max_rect(field).layout(if rtl {
            egui::Layout::right_to_left(egui::Align::Center)
        } else {
            egui::Layout::left_to_right(egui::Align::Center)
        }));
        let edit = crate::i18n::singleline_edit(
            &mut typed,
            &mut app.session.view.tools.search,
            crate::i18n::SingleLineEdit {
                desired_width: field.width(),
                font: Some(t::font(13.0)),
                text_color: Some(t::TEXT()),
                hint_text: crate::i18n::tl!("Search…"),
                frame: false,
                margin: vec2(0.0, 0.0),
                horizontal_align: if rtl { egui::Align::Max } else { egui::Align::Min },
                char_limit: views::MAX_SEARCH,
                ..Default::default()
            },
        );
        app.register("picker.search", edit.rect);
        // The caret stays in the search box: a picker is typed into, then clicked.
        if !edit.has_focus() {
            edit.request_focus();
        }

        let well = rest.with_min_y(rest.top() + 8.0);
        widgets::sunken(&p, well, 4.0, t::INSET());
        let query = app.session.view.tools.search.trim().to_lowercase();
        let picked = match picker {
            Picker::Plugin => plugins(app, ui, well.shrink(10.0), &query),
            Picker::Project => project(app, ui, well.shrink(10.0), &query),
        };
        if let Some((command, params)) = picked {
            app.exec(command, params);
            close = true;
        }
    });
    if close {
        app.session.view.tools.picker = None;
    }
}

/// Every instrument and effect on offer as a key, by category, the favourites first, then the
/// plugins installed on the computer. Returns the command that adds the one clicked.
fn plugins(app: &mut LoopcraftApp, ui: &mut Ui, area: Rect, query: &str) -> Option<(&'static str, Value)> {
    let track = mixer::insert_name(&app.session, app.session.insert);
    let columns = (((area.width() - 10.0 + GAP) / (CELL.x + GAP)) as usize).max(1);
    let mut picked = None;
    // The keyboard stays in the search box: Enter takes the first plugin listed (and is used up:
    // the window that opens is not to take it too).
    let mut first = None;
    let offered = loopcraft_engine::workspace::visible_kinds();
    // The installed plugins on offer, the favourites first, each with its place in the full list.
    let installed = loopcraft_engine::hosting::offered();
    let insert = app.session.insert;
    // Each section: its title, its lamp, and its keys (automation id, label, hint, command and what it is given).
    type Key = (String, String, String, &'static str, Value);
    let mut sections: Vec<(&str, Color32, Vec<Key>)> = Vec::new();
    for (title, generators, command, lamp) in
        [(crate::i18n::tl!("Instruments"), true, "channel.add", t::LED()), (crate::i18n::tl!("Effects"), false, "mixer.addEffect", t::ACCENT())]
    {
        let keys = offered
            .iter()
            .filter(|k| {
                k.is_generator() == generators && (k.label().to_lowercase().contains(query) || crate::i18n::t(k.label()).to_lowercase().contains(query))
            })
            .map(|kind| {
                let kind_name = crate::i18n::t(kind.label());
                let hint = if generators {
                    crate::i18n::fmt("Add {plugin} as a channel", &[("plugin", kind_name)])
                } else {
                    crate::i18n::fmt("Add {plugin} to the selected mixer track ({track})", &[("plugin", kind_name), ("track", &track)])
                };
                (format!("picker.plugin.{}", kind.id()), workspace::kind_label(*kind).into_owned(), hint, command, json!({"kind": kind.id()}))
            });
        sections.push((title, lamp, keys.collect()));
    }
    for (title, instruments, lamp) in [(crate::i18n::tl!("Installed instruments"), true, t::LED()), (crate::i18n::tl!("Installed effects"), false, t::ACCENT())]
    {
        let keys =
            installed.iter().filter(|(_, f)| f.instrument == instruments && (f.name.to_lowercase().contains(query) || f.vendor.to_lowercase().contains(query)));
        let keys = keys.map(|&(n, ref f)| {
            let hint = if f.vendor.is_empty() {
                if instruments {
                    crate::i18n::fmt("Add {name} ({format}) as a channel", &[("name", &f.name), ("format", f.format.label())])
                } else {
                    crate::i18n::fmt(
                        "Add {name} ({format}) to the selected mixer track ({track})",
                        &[("name", &f.name), ("format", f.format.label()), ("track", &track)],
                    )
                }
            } else if instruments {
                crate::i18n::fmt("Add {name} by {vendor} ({format}) as a channel", &[("name", &f.name), ("vendor", &f.vendor), ("format", f.format.label())])
            } else {
                crate::i18n::fmt(
                    "Add {name} by {vendor} ({format}) to the selected mixer track ({track})",
                    &[("name", &f.name), ("vendor", &f.vendor), ("format", f.format.label()), ("track", &track)],
                )
            };
            (format!("picker.installed.{n}"), f.name.clone(), hint, "plugin.addInstalled", json!({"plugin": n, "insert": insert}))
        });
        sections.push((title, lamp, keys.collect()));
    }
    let rtl = crate::i18n::is_rtl();
    let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(area).id_salt("picker.plugins"));
    ui.set_clip_rect(area);
    egui::ScrollArea::vertical().auto_shrink(false).show(&mut ui, |ui| {
        let mut found = false;
        for (title, lamp, keys) in sections {
            let Some((_, _, _, command, params)) = keys.first() else { continue };
            first.get_or_insert((*command, params.clone()));
            found = true;
            let rows = keys.len().div_ceil(columns);
            let (block, _) = ui.allocate_exact_size(vec2(ui.available_width(), LINE + rows as f32 * (CELL.y + GAP) + 8.0), Sense::hover());
            let p = ui.painter();
            let head_shown = crate::i18n::display(&title.to_uppercase()).into_owned();
            if rtl {
                p.text(block.right_top() + vec2(-2.0, LINE / 2.0), Align2::RIGHT_CENTER, head_shown, t::display(11.5), t::TEXT_DIM());
            } else {
                p.text(block.left_top() + vec2(2.0, LINE / 2.0), Align2::LEFT_CENTER, head_shown, t::display(11.5), t::TEXT_DIM());
            }
            for (n, (id, label, hint, command, params)) in keys.into_iter().enumerate() {
                let col = n % columns;
                let row = n / columns;
                let x = if rtl { block.right() - CELL.x - col as f32 * (CELL.x + GAP) } else { block.left() + col as f32 * (CELL.x + GAP) };
                let at = pos2(x, block.top() + LINE + row as f32 * (CELL.y + GAP));
                let cell = Rect::from_min_size(at, CELL);
                if !ui.is_rect_visible(cell) {
                    continue;
                }
                let resp = widgets::hit(app, ui, &id, cell, Sense::click(), &hint);
                widgets::button_face(p, cell, &resp, t::BUTTON(), false);
                let down = vec2(0.0, if resp.is_pointer_button_down_on() { 1.0 } else { 0.0 });
                if rtl {
                    widgets::light(p, cell.right_center() + vec2(-13.0, 0.0) + down, 3.0, lamp, true);
                    widgets::label(p, Rect::from_min_max(cell.min + vec2(6.0, 0.0), cell.max - vec2(26.0, 0.0)).translate(down), &label, 12.5, t::TEXT());
                } else {
                    widgets::light(p, cell.left_center() + vec2(13.0, 0.0) + down, 3.0, lamp, true);
                    widgets::label(p, Rect::from_min_max(cell.min + vec2(26.0, 0.0), cell.max - vec2(6.0, 0.0)).translate(down), &label, 12.5, t::TEXT());
                }
                if resp.clicked() {
                    picked = Some((command, params));
                }
            }
        }
        if !found {
            let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), LINE), Sense::hover());
            app.register("picker.none", line);
            widgets::label(ui.painter(), line, crate::i18n::tl!("No instrument or effect has that in its name."), 12.0, t::TEXT_DIM());
        }
    });
    picked.or_else(|| first.filter(|_| ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter))))
}

/// The project's patterns, channels and mixer tracks, a column each. Returns the command that
/// selects the one clicked.
fn project(app: &mut LoopcraftApp, ui: &mut Ui, area: Rect, query: &str) -> Option<(&'static str, Value)> {
    let project = app.session.project.clone();
    let has = |name: &str| name.to_lowercase().contains(query);
    // Each line: its index in the project, its name and its colour.
    let patterns = project.patterns.iter().enumerate().filter(|(_, pat)| has(&pat.name)).map(|(i, pat)| (i, pat.name.clone(), pat.color)).collect();
    let channels = project.channels.iter().enumerate().filter(|(_, ch)| has(&ch.name)).map(|(i, ch)| (i, ch.name.clone(), ch.color)).collect();
    let tracks = (0..project.mixer.len()).map(|i| (i, mixer::insert_name(&app.session, i))).filter(|(_, name)| has(name));
    let tracks = tracks.map(|(i, name)| (i, name, project.mixer.get(i).map_or_else(Default::default, |m| m.color))).collect();
    let columns: [(&str, &'static str, &'static str, usize, Vec<(usize, String, loopcraft_project::Rgb)>); 3] = [
        (crate::i18n::tl!("Patterns"), "pattern.select", "pattern", app.session.pattern, patterns),
        (crate::i18n::tl!("Channels"), "channel.select", "channel", app.session.channel, channels),
        (crate::i18n::tl!("Mixer tracks"), "mixer.select", "insert", app.session.insert, tracks),
    ];
    let width = (area.width() + PAD) / columns.len() as f32;
    let rtl = crate::i18n::is_rtl();
    let count = columns.len();
    let mut picked = None;
    for (n, (title, command, key, current, lines)) in columns.into_iter().enumerate() {
        let slot = if rtl { count - 1 - n } else { n };
        let column = Rect::from_min_size(area.min + vec2(width * slot as f32, 0.0), vec2(width - PAD, area.height()));
        let head_shown = crate::i18n::display(&title.to_uppercase()).into_owned();
        if rtl {
            ui.painter().text(column.right_top() + vec2(-2.0, LINE / 2.0), Align2::RIGHT_CENTER, head_shown, t::display(11.5), t::TEXT_DIM());
        } else {
            ui.painter().text(column.left_top() + vec2(2.0, LINE / 2.0), Align2::LEFT_CENTER, head_shown, t::display(11.5), t::TEXT_DIM());
        }
        widgets::list(app, ui, &format!("picker.{key}s"), column.with_min_y(column.top() + LINE), lines.len(), |app, ui, n, line| {
            let Some((index, name, color)) = lines.get(n) else { return };
            if row(app, ui, &format!("picker.{key}{index}"), line, *index == current, crate::i18n::tl!("Select it")).clicked() {
                picked = Some((command, json!({key: index})));
            }
            let p = ui.painter();
            if rtl {
                p.rect_filled(Rect::from_center_size(line.right_center() + vec2(-13.0, 0.0), vec2(8.0, 8.0)), 2.0, t::rgb_of(*color));
                widgets::label(p, Rect::from_min_max(line.min, line.max - vec2(26.0, 0.0)), name, 12.5, t::TEXT());
            } else {
                p.rect_filled(Rect::from_center_size(line.left_center() + vec2(13.0, 0.0), vec2(8.0, 8.0)), 2.0, t::rgb_of(*color));
                widgets::label(p, Rect::from_min_max(line.min + vec2(26.0, 0.0), line.max), name, 12.5, t::TEXT());
            }
        });
    }
    picked
}

/// A window that floats over the workspace.
enum Floating {
    Plugin(PluginTarget),
    Panel(Panel),
    Settings,
    Tool(Tool),
    Workspace,
}

use crate::plugin::window_id as editor_id;

/// View ▸ Close all unfocused windows: every floating window goes but the one in front. Docked
/// panels are part of the desk and stay.
fn close_unfocused(app: &mut LoopcraftApp, ctx: &egui::Context) {
    let mut open: Vec<(egui::Id, Floating)> = app.plugin_windows.iter().map(|target| (editor_id(*target), Floating::Plugin(*target))).collect();
    open.extend(Panel::ALL.into_iter().filter(|p| *app.floating(*p) && *app.panel_open(*p)).map(|p| (egui::Id::unique(("float", p.id())), Floating::Panel(p))));
    open.extend(app.session.view.settings.map(|_| (egui::Id::unique("settings"), Floating::Settings)));
    open.extend(app.session.view.workspace.map(|window| (workspace::egui_id(window), Floating::Workspace)));
    open.extend(Tool::ALL.into_iter().filter(|tool| *tool.open(&mut app.session.view.tools)).map(|tool| (tool.egui_id(), Floating::Tool(tool))));
    // egui keeps its layers back to front.
    let order: Vec<egui::Id> = ctx.memory(|m| m.layer_ids().map(|layer| layer.id).collect());
    let depth = |id: &egui::Id| order.iter().position(|layer| layer == id);
    let front = open.iter().filter_map(|(id, _)| depth(id)).max();
    for (_, window) in open.into_iter().filter(|(id, _)| depth(id) != front) {
        match window {
            Floating::Plugin(target) => app.plugin_windows.retain(|w| *w != target),
            Floating::Panel(panel) => *app.panel_open(panel) = false,
            Floating::Settings => app.session.view.settings = None,
            Floating::Tool(tool) => *tool.open(&mut app.session.view.tools) = false,
            Floating::Workspace => app.session.view.workspace = None,
        }
    }
}

/// View ▸ Align all channel editors: the open plugin editors side by side from the workspace's
/// top left corner, in rows, each in a cell the size of the largest.
fn align_editors(app: &LoopcraftApp, ctx: &egui::Context, workspace: Rect) {
    let editors: Vec<(egui::Id, egui::Vec2)> =
        app.plugin_windows.iter().map(|target| editor_id(*target)).filter_map(|id| Some((id, ctx.memory(|m| m.area_rect(id))?.size()))).collect();
    let cell = editors.iter().fold(egui::Vec2::ZERO, |cell, (_, size)| cell.max(*size)) + vec2(GAP, GAP);
    let columns = (((workspace.width() - GAP) / cell.x.max(1.0)) as usize).max(1);
    for (n, (id, size)) in editors.into_iter().enumerate() {
        let at = workspace.min + vec2(GAP, GAP) + vec2((n % columns) as f32 * cell.x, (n / columns) as f32 * cell.y);
        // shortcut: only the code that shows an egui window can place it, and the editors are
        // shown in `plugin.rs`. An empty area under the window's own id and of its size leaves
        // the new place in egui's memory, where the window finds it on the next frame. Have
        // `plugin::show_windows` take its places from the app if this ever gets in the way.
        egui::Area::new(id).current_pos(at).show(ctx, |ui| ui.allocate_space(size));
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use loopcraft_engine::Session;

    fn harness() -> egui_kittest::Harness<'static, LoopcraftApp> {
        // Without the browser: what a command asks of it (`tools.browserFind`) waits process-wide
        // for the first browser to draw, and the browser's own test must be the one to take it.
        let mut session = Session::default();
        session.view.browser = false;
        crate::rig::tiled(&mut session);
        let mut h = egui_kittest::Harness::builder().with_size(vec2(1400.0, 860.0)).build_eframe(|_| LoopcraftApp::new(session));
        h.run_steps(3);
        h
    }

    /// A click at `at`, whole within one frame. Another test may change the interface scale at
    /// any moment (the preferences are process-wide): egui resolves a frame's input against the
    /// frame before it, the one the place was read from, so the click lands whatever happens.
    fn click_at(h: &mut egui_kittest::Harness<'_, LoopcraftApp>, at: egui::Pos2) {
        h.event(egui::Event::PointerMoved(at));
        for pressed in [true, false] {
            h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
        }
        h.run_steps(3);
    }

    fn click(h: &mut egui_kittest::Harness<'_, LoopcraftApp>, id: &str) {
        let at = h.state().widgets.iter().rev().find(|(w, _)| w == id).unwrap_or_else(|| panic!("no control '{id}' on screen")).1.center();
        click_at(h, at);
    }

    fn run(h: &mut egui_kittest::Harness<'_, LoopcraftApp>, id: &str, p: Value) {
        h.state_mut().session.execute(id, &p).unwrap_or_else(|e| panic!("{id} {p}: {e}"));
        h.run_steps(3);
    }

    /// The installed plugins the tests see, the same in each (they share the list): Keys first,
    /// then more pads than a menu has room for.
    pub(crate) fn installed() {
        use loopcraft_engine::hosting::{Found, set_installed};
        let found = |n: usize, name: String| Found {
            format: loopcraft_project::Format::Clap,
            path: format!("c:/plugins/maker{n}.clap"),
            id: format!("maker.{n}"),
            name,
            vendor: "Maker".into(),
            instrument: true,
        };
        set_installed(std::iter::once(found(0, "Keys".into())).chain((1..60).map(|n| found(n, format!("Pad {n}")))).collect());
    }

    #[test]
    fn an_installed_plugin_is_picked_like_a_built_in_one_and_its_window_offers_its_editor() {
        installed();
        let mut h = harness();
        run(&mut h, "view.pluginPicker", json!({"search": "keys"}));
        click(&mut h, "picker.installed.0");
        let session = &h.state().session;
        let added = session.project.channels.last().unwrap();
        assert_eq!((added.plugin.kind, added.plugin.name(), session.view.tools.picker), (PluginKind::HostedInstrument, "Keys", None));
        // Its window opened on what it is; this build loads no plugins, and says so when asked for the editor.
        let button = h.state().last_widgets.iter().find(|(id, _)| id.starts_with("plugin.") && id.ends_with(".editor")).map(|(id, _)| id.clone()).unwrap();
        click(&mut h, &button);
        assert!(h.state().status.contains("not loaded"), "{}", h.state().status);
    }

    #[test]
    fn an_installed_plugins_window_makes_an_automation_clip_of_a_parameter_picked_there() {
        use loopcraft_audio::hosted::{self, Loader, Note, Param, Transport};
        use loopcraft_project::{ClipSource, Target};
        /// A plugin of more parameters than a menu has room for (from 100 on), the second of
        /// which automation cannot drive.
        struct Knobs;
        impl hosted::Plugin for Knobs {
            fn process(&mut self, _: &[Note], _: &Transport, _: &mut [f32], _: &mut [f32]) {}
            fn params(&self) -> Vec<Param> {
                let param = |id, name: &str, automatable| Param {
                    id,
                    name: name.into(),
                    min: 0.0,
                    max: 10.0,
                    default: 2.5,
                    normal_default: 0.25,
                    steps: 0,
                    automatable,
                };
                let more = (100..160).map(|id| param(id, "Knob", true));
                [param(3, "Cutoff", true), param(8, "Meter", false), param(12, "Drive", true)].into_iter().chain(more).collect()
            }
        }
        struct Stand;
        impl Loader for Stand {
            fn load(&self, _: &loopcraft_project::Hosted, _: &[u8], _: f32, _: usize) -> Result<Box<dyn hosted::Plugin>, String> {
                Ok(Box::new(Knobs))
            }
        }
        // The only test of this process that loads plugins: the others see none loaded, as before.
        hosted::set_loader(Box::new(Stand));
        installed();
        let mut session = Session::default();
        session.view.browser = false;
        let mut rig = crate::rig::Rig::with(session, 0.25);
        rig.run("plugin.addInstalled", json!({"plugin": 0}));
        let id = rig.app().session.project.channels.last().unwrap().id;
        rig.h.state_mut().open_plugin(PluginTarget::Channel(id));
        // Its parameters are listed once its copy is loaded, by another thread.
        let channel = rig.app().session.project.channels.len() - 1;
        let automate = format!("plugin.Channel({channel}).automate");
        for _ in 0..500 {
            rig.frames(1);
            if rig.has(&automate) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        // The second listed is Drive: Meter is left out.
        rig.click(&automate);
        rig.click(&format!("{automate}.1"));
        let project = &rig.app().session.project;
        let curve = project.automation.last().unwrap();
        assert_eq!((curve.name.as_str(), &curve.target), ("Keys Drive", &Target::ChannelPluginParam { channel: id, id: 12 }));
        assert!(curve.points.iter().all(|point| point.value == 0.25), "it starts at the parameter's default: {:?}", curve.points);
        let index = project.automation.len() - 1;
        assert!(project.clips.iter().any(|clip| clip.source == ClipSource::Automation { index }), "and lies on the playlist");
        // The last of a list longer than the menu has room for is scrolled to, and picked.
        rig.click(&automate);
        let last = format!("{automate}.61");
        assert!(rig.rect(&last).top() - rig.rect(&format!("{automate}.0")).top() > 320.0, "the list runs past the menu's room");
        rig.click(&last);
        let project = &rig.app().session.project;
        assert_eq!(project.automation.last().unwrap().target, Target::ChannelPluginParam { channel: id, id: 159 });
        let index = project.automation.len() - 1;
        assert!(project.clips.iter().any(|clip| clip.source == ClipSource::Automation { index }), "and lies on the playlist");
    }

    #[test]
    fn the_add_menus_offer_installed_instruments() {
        installed();
        let mut session = Session::default();
        session.view.browser = false;
        let mut rig = crate::rig::Rig::with(session, 0.25);
        // The last of a list longer than the menu has room for lies past its end, and is scrolled
        // to before it is clicked.
        for (menu, entry, name) in [("rack.add", "rack.add.menu.installed.0", "Keys"), ("menu.add", "menu.add.installed.59", "Pad 59")] {
            let channels = rig.app().session.project.channels.len();
            rig.click(menu);
            if name == "Pad 59" {
                let (first, last) = (rig.rect("menu.add.installed.0"), rig.rect(entry));
                assert!(last.top() - first.top() > 320.0, "the list runs past the menu's room");
            }
            rig.click(entry);
            let project = &rig.app().session.project;
            let added = project.channels.last().unwrap();
            assert_eq!((project.channels.len(), added.plugin.kind, added.plugin.name()), (channels + 1, PluginKind::HostedInstrument, name), "{menu}");
            rig.key("Escape");
        }
    }

    #[test]
    fn the_pickers_add_plugins_select_things_and_close() {
        let mut h = harness();
        let channels = h.state().session.project.channels.len();

        // Typing narrows the picker and plays nothing; a click on an instrument adds it and closes.
        run(&mut h, "view.pluginPicker", json!({}));
        h.event(egui::Event::Text("plu".into()));
        h.key_down(egui::Key::Z);
        h.run_steps(3);
        h.key_up(egui::Key::Z);
        assert_eq!(h.state().session.view.tools.search, "plu");
        assert!(h.state().held.is_empty(), "no note while the search box has the caret");
        let keys: Vec<&str> = h.state().last_widgets.iter().map(|(id, _)| id.as_str()).filter(|id| id.starts_with("picker.plugin.")).collect();
        assert_eq!(keys, ["picker.plugin.pluck"]);
        click(&mut h, "picker.plugin.pluck");
        let session = &h.state().session;
        assert_eq!(
            (session.project.channels.len(), session.project.channels[channels].plugin.kind, session.view.tools.picker),
            (channels + 1, PluginKind::Pluck, None)
        );

        // An effect goes to the selected mixer track.
        run(&mut h, "mixer.select", json!({"insert": 3}));
        run(&mut h, "view.pluginPicker", json!({}));
        click(&mut h, "picker.plugin.delay");
        assert_eq!(h.state().session.project.mixer[3].effects.len(), 1);
        // A search that finds nothing says so; Esc closes.
        run(&mut h, "view.pluginPicker", json!({"search": "zzzz"}));
        assert!(h.state().last_widgets.iter().any(|(id, _)| id == "picker.none"));
        h.key_press(egui::Key::Escape);
        h.run_steps(3);
        assert_eq!(h.state().session.view.tools.picker, None);

        // The project picker selects; a click beside the panel closes without picking.
        run(&mut h, "pattern.add", json!({}));
        run(&mut h, "pattern.select", json!({"pattern": 0}));
        run(&mut h, "view.projectPicker", json!({}));
        click(&mut h, "picker.pattern1");
        assert_eq!((h.state().session.pattern, h.state().session.view.tools.picker), (1, None));
        run(&mut h, "view.projectPicker", json!({}));
        click(&mut h, "picker.insert7");
        assert_eq!(h.state().session.insert, 7);
        run(&mut h, "view.projectPicker", json!({}));
        click(&mut h, "picker.channel2");
        assert_eq!(h.state().session.channel, 2);
        run(&mut h, "view.projectPicker", json!({}));
        click_at(&mut h, pos2(20.0, 400.0));
        assert_eq!((h.state().session.channel, h.state().session.view.tools.picker), (2, None));
    }

    #[test]
    fn tool_windows_open_plugin_editors_and_the_menus_arrange_them() {
        let mut h = harness();
        run(&mut h, "mixer.addEffect", json!({"insert": 1, "kind": "reverb"}));
        run(&mut h, "view.generatorsInUse", json!({}));
        click(&mut h, "generators.0");
        click(&mut h, "generators.2");
        run(&mut h, "view.effectsInUse", json!({}));
        click(&mut h, "effects.0");
        // (Channels by id: the first and the third of the new project are 1 and 3.)
        let editors = [PluginTarget::Channel(1), PluginTarget::Channel(3), PluginTarget::Effect(1, 0)];
        assert_eq!(h.state().plugin_windows, editors);

        // Aligned, the editors stand side by side from the workspace's corner, none over another.
        let rects = |h: &egui_kittest::Harness<'_, LoopcraftApp>| editors.map(|target| h.ctx.memory(|m| m.area_rect(editor_id(target))).unwrap());
        run(&mut h, "view.alignEditors", json!({}));
        let [a, b, c] = rects(&h);
        assert!(a.top() == b.top() && a.right() <= b.left() && !c.intersects(a) && !c.intersects(b), "{a:?} {b:?} {c:?}");
        assert_eq!(h.state().plugin_windows, editors);

        // The window in front (the effect's editor, opened last) is the one that stays.
        run(&mut h, "view.performanceMonitor", json!({}));
        run(&mut h, "options.audio", json!({}));
        h.ctx.move_to_top(egui::LayerId::new(egui::Order::Middle, editor_id(editors[2])));
        h.run_steps(1);
        run(&mut h, "view.closeUnfocused", json!({}));
        let app = h.state();
        assert_eq!((app.plugin_windows.as_slice(), &app.session.view.tools, app.session.view.settings), (&editors[2..], &Tools::default(), None));
        assert!(app.session.view.playlist && app.session.view.mixer, "docked panels stay");

        // The editors close however the command arrives: here the way the control channel runs it.
        run(&mut h, "view.closePlugins", json!({}));
        assert!(h.state().plugin_windows.is_empty());
    }

    #[test]
    fn the_log_and_the_monitor_show_what_the_engine_holds() {
        let mut h = harness();
        run(&mut h, "transport.tempo", json!({"bpm": 99}));
        let _ = h.state_mut().session.execute("channel.select", &json!({"channel": 99}));
        run(&mut h, "options.log", json!({}));
        run(&mut h, "view.performanceMonitor", json!({}));
        h.state_mut().session.with_renderer(|r| r.took(0.02, 480));
        h.run_steps(3);
        let ids: Vec<&str> = h.state().last_widgets.iter().map(|(id, _)| id.as_str()).collect();
        assert!(["log.0", "log.2", "log.clear", "performance.list"].iter().all(|id| *id == "performance.list" || ids.contains(id)), "{ids:?}");
        click(&mut h, "log.clear");
        assert_eq!(h.state().session.log().len(), 1, "only the clearing itself is left");
    }
}
